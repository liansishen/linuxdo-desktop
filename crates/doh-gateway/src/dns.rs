//! DoH（DNS over HTTPS）异步解析器、EDNS(0) Padding 报文编解码、Bootstrap 直连与本地缓存诊断。

use std::{
    collections::{HashMap, HashSet},
    error::Error as StdError,
    io,
    net::{IpAddr, SocketAddr},
    sync::Arc,
    time::{Duration, Instant},
};

use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use hickory_proto::{
    op::{Edns, Message, Query},
    rr::{
        Name, RData, RecordType,
        rdata::{
            HTTPS,
            opt::EdnsOption,
            svcb::{SvcParamKey, SvcParamValue},
        },
    },
};
use linuxdo_core::settings::{
    CLOUDFLARE_ECH_QUERY_NAME, DohServerConfig, EchDnsPolicyConfig, IpFamilyPreference,
    domain_matches_with_subdomains,
};
use parking_lot::{Mutex, RwLock};
use rustls::pki_types::EchConfigListBytes;
use serde::{Deserialize, Serialize};
use tokio::sync::Notify;
use url::Url;
use wreq::{
    Client, StatusCode,
    dns::{Addrs, Name as WreqDnsName, Resolve, Resolving},
    header::{ACCEPT, CONTENT_TYPE, USER_AGENT},
};

use crate::{
    cfnet,
    error::{DohGatewayError, Result},
};

const DNS_QUERY_PAD_BLOCK: usize = 128;
const MAX_CACHE_ENTRIES: usize = 1000;
const MIN_TTL_SECS: u64 = 60;
const MAX_TTL_SECS: u64 = 1800;
const ECH_NEGATIVE_TTL_SECS: u64 = 60;
const ECH_ERROR_NEGATIVE_TTL_SECS: u64 = 15;
pub(crate) const ECH_RETRY_OVERRIDE_TTL_SECS: u64 = 6 * 3600;
const DOH_PRIMARY_CONNECT_TIMEOUT_SECS: u64 = 3;
const DOH_BOOTSTRAP_CONNECT_TIMEOUT_SECS: u64 = 4;
const DOH_BOOTSTRAP_PREFER_SECS: u64 = 600;
const DOH_FAILURES_BEFORE_COOLDOWN: u32 = 4;
const DOH_COOLDOWN_SECS: u64 = 30;
const INFLIGHT_WAIT_TIMEOUT_SECS: u64 = 15;
const DOH_USER_AGENT: &str = "okhttp/4.12.0";
const SHARED_ECH_FALLBACK_HOST: &str = "linux.do";

/// 本地 DNS 缓存单条主机快照（供设置页可视化展示）。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DnsCacheRecordView {
    pub host: String,
    pub ips: Vec<String>,
    pub has_ech: bool,
    pub ttl_remaining_secs: u64,
    pub source: String,
}

/// 本地 DNS 缓存聚合统计快照。
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DnsCacheSnapshot {
    pub entry_count: usize,
    pub ech_entry_count: usize,
    pub records: Vec<DnsCacheRecordView>,
}

/// 补齐 TLS `ECHConfigList` 最外层的 2 字节大端长度前缀（`rustls::client::EchConfig::new` 必须有此前缀）。
pub(crate) fn ensure_ech_config_list_len_prefix(bytes: Vec<u8>) -> Vec<u8> {
    if bytes.len() >= 2 {
        let declared = u16::from_be_bytes([bytes[0], bytes[1]]) as usize;
        if declared == bytes.len().saturating_sub(2) {
            return bytes;
        }
    }
    if bytes.len() <= u16::MAX as usize {
        let mut out = Vec::with_capacity(bytes.len() + 2);
        out.extend_from_slice(&(bytes.len() as u16).to_be_bytes());
        out.extend_from_slice(&bytes);
        out
    } else {
        bytes
    }
}

/// 构造 RFC 8484 查询报文，使用 EDNS(0) Padding（RFC 7830 Option 12）填充至 128 字节整数倍。
pub(crate) fn encode_dns_query(domain: &str, record_type: RecordType) -> Result<Vec<u8>> {
    let trimmed = domain.trim().trim_end_matches('.');
    let fqdn = format!("{trimmed}.");
    let name = fqdn
        .parse::<Name>()
        .map_err(|e| DohGatewayError::Dns(format!("无效域名 {domain}: {e}")))?;

    let mut request = Message::new();
    request.add_query(Query::query(name, record_type));
    request.set_recursion_desired(true);

    let mut edns = Edns::new();
    edns.set_version(0);
    edns.set_max_payload(1232);
    *request.extensions_mut() = Some(edns);

    let unpadded_len = request
        .to_vec()
        .map_err(|e| DohGatewayError::Dns(format!("编码 DNS 查询失败: {e}")))?
        .len();
    let pad = (DNS_QUERY_PAD_BLOCK - (unpadded_len + 4) % DNS_QUERY_PAD_BLOCK) % DNS_QUERY_PAD_BLOCK;
    if let Some(ext) = request.extensions_mut().as_mut() {
        ext.options_mut()
            .insert(EdnsOption::Unknown(12, vec![0; pad]));
    }
    request
        .to_vec()
        .map_err(|e| DohGatewayError::Dns(format!("编码 DNS 填充查询失败: {e}")))
}

/// 从 wire 响应解码 `A` / `AAAA` 记录与钳位后的 TTL。
pub(crate) fn decode_ips_response(raw: &[u8]) -> Result<(Vec<IpAddr>, Duration)> {
    let msg = Message::from_vec(raw)
        .map_err(|e| DohGatewayError::Dns(format!("解码 DNS 响应失败: {e}")))?;
    let mut ips = Vec::new();
    let mut min_ttl: Option<u64> = None;
    for rec in msg.answers() {
        let Some(rdata) = rec.data() else {
            continue;
        };
        let ip_opt = match rdata {
            RData::A(a) => Some(IpAddr::V4(a.0)),
            RData::AAAA(aaaa) => Some(IpAddr::V6(aaaa.0)),
            _ => None,
        };
        if let Some(ip) = ip_opt {
            if !ips.contains(&ip) {
                ips.push(ip);
            }
            let ttl = u64::from(rec.ttl());
            min_ttl = Some(min_ttl.map_or(ttl, |cur| cur.min(ttl)));
        }
    }
    let clamped_secs = min_ttl
        .unwrap_or(MIN_TTL_SECS)
        .clamp(MIN_TTL_SECS, MAX_TTL_SECS);
    Ok((ips, Duration::from_secs(clamped_secs)))
}

#[derive(Default)]
pub(crate) struct HttpsRecordData {
    pub ech_config: Option<EchConfigListBytes<'static>>,
    pub ttl: Duration,
}

fn extract_from_https(https: &HTTPS) -> Option<EchConfigListBytes<'static>> {
    for (key, value) in https.0.svc_params() {
        if *key == SvcParamKey::EchConfig
            && let SvcParamValue::EchConfig(ech) = value
            && !ech.0.is_empty()
        {
            let prefixed = ensure_ech_config_list_len_prefix(ech.0.clone());
            return Some(EchConfigListBytes::from(prefixed));
        }
    }
    None
}

/// 从 wire 响应解码 `HTTPS` 记录中的 `echconfig`。
pub(crate) fn decode_https_ech_response(raw: &[u8]) -> Result<HttpsRecordData> {
    let msg = Message::from_vec(raw)
        .map_err(|e| DohGatewayError::Dns(format!("解码 HTTPS DNS 响应失败: {e}")))?;
    let mut ech_config = None;
    let mut min_ttl: Option<u64> = None;
    for rec in msg.answers() {
        if let Some(RData::HTTPS(https)) = rec.data() {
            if ech_config.is_none() {
                ech_config = extract_from_https(https);
            }
            let ttl = u64::from(rec.ttl());
            min_ttl = Some(min_ttl.map_or(ttl, |cur| cur.min(ttl)));
        }
    }
    let ttl_secs = min_ttl
        .unwrap_or(ECH_NEGATIVE_TTL_SECS)
        .clamp(MIN_TTL_SECS, MAX_TTL_SECS);
    Ok(HttpsRecordData {
        ech_config,
        ttl: Duration::from_secs(ttl_secs),
    })
}

/// 专用于 DoH 服务器 Bootstrap IP 的静态 DNS 解析器（绕过系统 DNS 防“鸡生蛋”死锁）。
struct BootstrapStaticResolver {
    target_host: String,
    ips: Vec<IpAddr>,
}

impl Resolve for BootstrapStaticResolver {
    fn resolve(&self, name: WreqDnsName) -> Resolving {
        let requested = name.as_str().trim_end_matches('.').to_ascii_lowercase();
        let addrs: Vec<SocketAddr> = if requested == self.target_host {
            self.ips.iter().map(|ip| SocketAddr::new(*ip, 0)).collect()
        } else {
            Vec::new()
        };
        Box::pin(async move {
            if addrs.is_empty() {
                let err: Box<dyn StdError + Send + Sync> = Box::new(io::Error::new(
                    io::ErrorKind::NotFound,
                    format!("bootstrap resolver does not cover {requested}"),
                ));
                Err(err)
            } else {
                Ok(Box::new(addrs.into_iter()) as Addrs)
            }
        })
    }
}

#[derive(Default)]
struct UpstreamHealth {
    prefer_bootstrap_until: Option<Instant>,
    consecutive_failures: u32,
    cooldown_until: Option<Instant>,
    get_only: bool,
}

/// 单个 DoH 服务器传输客户端（支持系统 DNS + Bootstrap IP 自动切备、POST/GET 自动降级、连续失败熔断）。
#[derive(Clone)]
pub(crate) struct DohUpstream {
    url: String,
    primary_client: Client,
    bootstrap_client: Option<Client>,
    health: Arc<Mutex<UpstreamHealth>>,
}

impl DohUpstream {
    pub(crate) fn from_server(cfg: &DohServerConfig) -> Result<Self> {
        let parsed = Url::parse(cfg.url.trim())
            .map_err(|e| DohGatewayError::Config(format!("DoH URL 无效 {}: {e}", cfg.url)))?;
        if parsed.scheme() != "https" {
            return Err(DohGatewayError::Config(format!(
                "DoH URL 必须使用 https:// 协议: {}",
                cfg.url
            )));
        }
        let host = parsed
            .host_str()
            .ok_or_else(|| DohGatewayError::Config("DoH URL 缺少主机名".to_string()))?
            .trim_end_matches('.')
            .to_ascii_lowercase();

        let primary_client = Client::builder()
            .connect_timeout(Duration::from_secs(DOH_PRIMARY_CONNECT_TIMEOUT_SECS))
            .timeout(Duration::from_secs(6))
            .build()
            .map_err(|e| DohGatewayError::Dns(format!("构造 DoH HTTP 客户端失败: {e}")))?;

        let bootstrap_ips: Vec<IpAddr> = cfg
            .bootstrap_ips
            .iter()
            .filter_map(|s| s.trim().parse::<IpAddr>().ok())
            .collect();
        let bootstrap_client = if host.parse::<IpAddr>().is_ok() || bootstrap_ips.is_empty() {
            None
        } else {
            let resolver = Arc::new(BootstrapStaticResolver {
                target_host: host,
                ips: bootstrap_ips,
            });
            Client::builder()
                .dns_resolver(resolver)
                .connect_timeout(Duration::from_secs(DOH_BOOTSTRAP_CONNECT_TIMEOUT_SECS))
                .timeout(Duration::from_secs(6))
                .build()
                .ok()
        };

        Ok(Self {
            url: parsed.to_string(),
            primary_client,
            bootstrap_client,
            health: Arc::new(Mutex::new(UpstreamHealth::default())),
        })
    }

    pub(crate) fn url(&self) -> &str {
        &self.url
    }

    async fn send_once(&self, client: &Client, wire: &[u8], use_get: bool) -> Result<Vec<u8>> {
        let resp = if use_get {
            let b64 = URL_SAFE_NO_PAD.encode(wire);
            let mut url = Url::parse(&self.url)
                .map_err(|e| DohGatewayError::Dns(format!("无效 DoH URL: {e}")))?;
            url.query_pairs_mut().append_pair("dns", &b64);
            client
                .get(url.as_str())
                .header(ACCEPT, "application/dns-message")
                .header(USER_AGENT, DOH_USER_AGENT)
                .send()
                .await
                .map_err(|e| DohGatewayError::Dns(format!("DoH GET 请求失败: {e}")))?
        } else {
            client
                .post(&self.url)
                .header(CONTENT_TYPE, "application/dns-message")
                .header(ACCEPT, "application/dns-message")
                .header(USER_AGENT, DOH_USER_AGENT)
                .body(wire.to_vec())
                .send()
                .await
                .map_err(|e| DohGatewayError::Dns(format!("DoH POST 请求失败: {e}")))?
        };

        let status = resp.status();
        if !use_get
            && (status == StatusCode::METHOD_NOT_ALLOWED
                || status == StatusCode::UNSUPPORTED_MEDIA_TYPE)
        {
            self.health.lock().get_only = true;
            return Box::pin(self.send_once(client, wire, true)).await;
        }
        if !status.is_success() {
            return Err(DohGatewayError::Dns(format!(
                "DoH 服务器 {} 返回状态 {}",
                self.url,
                status.as_u16()
            )));
        }
        let body = resp
            .bytes()
            .await
            .map_err(|e| DohGatewayError::Dns(format!("读取 DoH 响应体失败: {e}")))?;
        Ok(body.to_vec())
    }

    /// 执行单次 wire DoH 查询（带冷却熔断和 Bootstrap 自动切换）。
    pub(crate) async fn query_wire(&self, wire: &[u8]) -> Result<Vec<u8>> {
        let (in_cooldown, prefer_bootstrap, get_only) = {
            let mut h = self.health.lock();
            let now = Instant::now();
            if let Some(until) = h.cooldown_until {
                if now < until {
                    return Err(DohGatewayError::Dns(format!(
                        "DoH 服务器 {} 连续失败冷却中",
                        self.url
                    )));
                }
                h.cooldown_until = None;
                h.consecutive_failures = 0;
            }
            let prefer_boot = h.prefer_bootstrap_until.is_some_and(|until| now < until);
            (false, prefer_boot, h.get_only)
        };
        let _ = in_cooldown;

        let res = if prefer_bootstrap {
            if let Some(ref boot) = self.bootstrap_client {
                match self.send_once(boot, wire, get_only).await {
                    Ok(bytes) => Ok(bytes),
                    Err(_) => self.send_once(&self.primary_client, wire, get_only).await,
                }
            } else {
                self.send_once(&self.primary_client, wire, get_only).await
            }
        } else {
            match self.send_once(&self.primary_client, wire, get_only).await {
                Ok(bytes) => Ok(bytes),
                Err(primary_err) => {
                    if let Some(ref boot) = self.bootstrap_client {
                        match self.send_once(boot, wire, get_only).await {
                            Ok(bytes) => {
                                self.health.lock().prefer_bootstrap_until =
                                    Some(Instant::now() + Duration::from_secs(DOH_BOOTSTRAP_PREFER_SECS));
                                Ok(bytes)
                            }
                            Err(_) => Err(primary_err),
                        }
                    } else {
                        Err(primary_err)
                    }
                }
            }
        };

        match res {
            Ok(bytes) => {
                let mut h = self.health.lock();
                h.consecutive_failures = 0;
                h.cooldown_until = None;
                Ok(bytes)
            }
            Err(err) => {
                let mut h = self.health.lock();
                h.consecutive_failures = h.consecutive_failures.saturating_add(1);
                if h.consecutive_failures >= DOH_FAILURES_BEFORE_COOLDOWN {
                    h.cooldown_until =
                        Some(Instant::now() + Duration::from_secs(DOH_COOLDOWN_SECS));
                }
                Err(err)
            }
        }
    }
}

#[derive(Clone)]
struct CachedIpEntry {
    ips: Vec<IpAddr>,
    expires_at: Instant,
    source: &'static str,
}

#[derive(Clone)]
struct CachedEchEntry {
    config: Option<EchConfigListBytes<'static>>,
    expires_at: Instant,
    from_retry: bool,
}

struct InFlightSlot {
    notify: Notify,
    done: Mutex<bool>,
}

impl InFlightSlot {
    fn new() -> Self {
        Self {
            notify: Notify::new(),
            done: Mutex::new(false),
        }
    }

    fn finish(&self) {
        *self.done.lock() = true;
        self.notify.notify_waiters();
    }

    async fn wait(&self) {
        if *self.done.lock() {
            return;
        }
        let _ = tokio::time::timeout(
            Duration::from_secs(INFLIGHT_WAIT_TIMEOUT_SECS),
            self.notify.notified(),
        )
        .await;
    }
}

struct InFlightGuard {
    key: String,
    slot: Arc<InFlightSlot>,
    map: Arc<Mutex<HashMap<String, Arc<InFlightSlot>>>>,
}

impl Drop for InFlightGuard {
    fn drop(&mut self) {
        self.map.lock().remove(&self.key);
        self.slot.finish();
    }
}

enum SingleFlightRole {
    Leader(InFlightGuard),
    Follower(Arc<InFlightSlot>),
}

fn acquire_single_flight(
    map: &Arc<Mutex<HashMap<String, Arc<InFlightSlot>>>>,
    key: &str,
) -> SingleFlightRole {
    let mut guard = map.lock();
    if let Some(existing) = guard.get(key) {
        return SingleFlightRole::Follower(Arc::clone(existing));
    }
    let slot = Arc::new(InFlightSlot::new());
    guard.insert(key.to_string(), Arc::clone(&slot));
    SingleFlightRole::Leader(InFlightGuard {
        key: key.to_string(),
        slot,
        map: Arc::clone(map),
    })
}

/// 线程安全、支持运行期热切换配置的 DoH 解析器与缓存管理器。
pub struct DohResolver {
    primary_upstream: RwLock<Arc<DohUpstream>>,
    ech_upstream: RwLock<Option<Arc<DohUpstream>>>,
    ip_family: RwLock<IpFamilyPreference>,
    ech_policy: RwLock<EchDnsPolicyConfig>,
    ip_cache: RwLock<HashMap<String, CachedIpEntry>>,
    ech_cache: RwLock<HashMap<String, CachedEchEntry>>,
    inflight_ip: Arc<Mutex<HashMap<String, Arc<InFlightSlot>>>>,
    inflight_ech: Arc<Mutex<HashMap<String, Arc<InFlightSlot>>>>,
}

impl DohResolver {
    /// 根据服务器配置、独立 ECH 服务器（可选）、IP 协议族和 ECH 入口策略构造解析器。
    pub fn new(
        primary_server: &DohServerConfig,
        ech_server: Option<&DohServerConfig>,
        ip_family: IpFamilyPreference,
        ech_policy: EchDnsPolicyConfig,
    ) -> Result<Self> {
        let primary = Arc::new(DohUpstream::from_server(primary_server)?);
        let ech = match ech_server {
            Some(srv) if srv.url.trim() != primary_server.url.trim() => {
                Some(Arc::new(DohUpstream::from_server(srv)?))
            }
            _ => None,
        };
        Ok(Self {
            primary_upstream: RwLock::new(primary),
            ech_upstream: RwLock::new(ech),
            ip_family: RwLock::new(ip_family),
            ech_policy: RwLock::new(ech_policy.normalized()),
            ip_cache: RwLock::new(HashMap::new()),
            ech_cache: RwLock::new(HashMap::new()),
            inflight_ip: Arc::new(Mutex::new(HashMap::new())),
            inflight_ech: Arc::new(Mutex::new(HashMap::new())),
        })
    }

    /// 热更新解析器配置（服务器变更时自动清理旧缓存避免陈旧结果）。
    pub fn reconfigure(
        &self,
        primary_server: &DohServerConfig,
        ech_server: Option<&DohServerConfig>,
        ip_family: IpFamilyPreference,
        ech_policy: EchDnsPolicyConfig,
    ) -> Result<()> {
        let new_primary = Arc::new(DohUpstream::from_server(primary_server)?);
        let new_ech = match ech_server {
            Some(srv) if srv.url.trim() != primary_server.url.trim() => {
                Some(Arc::new(DohUpstream::from_server(srv)?))
            }
            _ => None,
        };
        let norm_policy = ech_policy.normalized();
        let prev_primary_url = self.primary_upstream.read().url().to_string();
        let prev_ech_url = self
            .ech_upstream
            .read()
            .as_ref()
            .map(|u| u.url().to_string());
        let next_ech_url = new_ech.as_ref().map(|u| u.url().to_string());
        let policy_changed = *self.ech_policy.read() != norm_policy;

        *self.primary_upstream.write() = new_primary;
        *self.ech_upstream.write() = new_ech;
        *self.ip_family.write() = ip_family;
        *self.ech_policy.write() = norm_policy;

        if prev_primary_url != primary_server.url.trim() {
            self.ip_cache.write().clear();
        }
        if prev_ech_url != next_ech_url || policy_changed {
            self.ech_cache.write().clear();
        }
        Ok(())
    }

    pub fn ip_family(&self) -> IpFamilyPreference {
        *self.ip_family.read()
    }

    pub fn ech_policy(&self) -> EchDnsPolicyConfig {
        self.ech_policy.read().clone()
    }

    fn normalize_host(host: &str) -> String {
        host.trim().trim_end_matches('.').to_ascii_lowercase()
    }

    /// 根据 `IpFamilyPreference` 与本机地址族能力排列 IP 列表。
    pub fn sort_ips_by_preference(&self, mut ips: Vec<IpAddr>) -> Vec<IpAddr> {
        let pref = *self.ip_family.read();
        let prefer_v6 = match pref {
            IpFamilyPreference::PreferV6 => true,
            IpFamilyPreference::PreferV4 => false,
            IpFamilyPreference::Auto => cfnet::detect_family_support().v6,
        };
        ips.sort_by_key(|ip| match (prefer_v6, ip.is_ipv6()) {
            (true, true) | (false, false) => 0u8,
            _ => 1u8,
        });
        ips
    }

    /// 异步解析目标主机名（优先读缓存 -> Single-Flight DoH -> 投毒校验 -> 回退系统 DNS）。
    pub async fn lookup_ips(&self, host: &str) -> Result<Vec<IpAddr>> {
        let key = Self::normalize_host(host);
        if key.is_empty() {
            return Err(DohGatewayError::Dns("空域名无法解析".to_string()));
        }
        if let Ok(ip) = key.parse::<IpAddr>() {
            return Ok(vec![ip]);
        }

        if let Some(entry) = self.read_valid_ip_cache(&key) {
            return Ok(self.sort_ips_by_preference(entry.ips));
        }

        for _attempt in 0..3 {
            match acquire_single_flight(&self.inflight_ip, &key) {
                SingleFlightRole::Follower(slot) => {
                    slot.wait().await;
                    if let Some(entry) = self.read_valid_ip_cache(&key) {
                        return Ok(self.sort_ips_by_preference(entry.ips));
                    }
                }
                SingleFlightRole::Leader(_guard) => {
                    if let Some(entry) = self.read_valid_ip_cache(&key) {
                        return Ok(self.sort_ips_by_preference(entry.ips));
                    }
                    let upstream = Arc::clone(&self.primary_upstream.read());
                    let is_cf_covered = self.ech_policy.read().covers_host(&key)
                        || domain_matches_with_subdomains(CLOUDFLARE_ECH_QUERY_NAME, &key);
                    let res = self.query_ips_uncached(&upstream, &key, is_cf_covered).await;
                    return res.map(|ips| self.sort_ips_by_preference(ips));
                }
            }
        }

        let upstream = Arc::clone(&self.primary_upstream.read());
        let is_cf_covered = self.ech_policy.read().covers_host(&key);
        let ips = self.query_ips_uncached(&upstream, &key, is_cf_covered).await?;
        Ok(self.sort_ips_by_preference(ips))
    }

    fn read_valid_ip_cache(&self, key: &str) -> Option<CachedIpEntry> {
        let now = Instant::now();
        let guard = self.ip_cache.read();
        let entry = guard.get(key)?;
        if entry.expires_at > now && !entry.ips.is_empty() {
            Some(entry.clone())
        } else {
            None
        }
    }

    async fn query_ips_uncached(
        &self,
        upstream: &DohUpstream,
        host: &str,
        require_cf_ips: bool,
    ) -> Result<Vec<IpAddr>> {
        let q4 = encode_dns_query(host, RecordType::A);
        let q6 = encode_dns_query(host, RecordType::AAAA);
        let mut combined = Vec::new();
        let mut min_ttl = Duration::from_secs(MAX_TTL_SECS);
        let mut doh_error: Option<DohGatewayError> = None;

        let (r4, r6) = tokio::join!(
            async {
                match q4 {
                    Ok(w) => upstream.query_wire(&w).await.and_then(|b| decode_ips_response(&b)),
                    Err(e) => Err(e),
                }
            },
            async {
                match q6 {
                    Ok(w) => upstream.query_wire(&w).await.and_then(|b| decode_ips_response(&b)),
                    Err(e) => Err(e),
                }
            }
        );

        for r in [r4, r6] {
            match r {
                Ok((ips, ttl)) => {
                    for ip in ips {
                        if !combined.contains(&ip) {
                            combined.push(ip);
                        }
                    }
                    min_ttl = min_ttl.min(ttl);
                }
                Err(e) => {
                    if doh_error.is_none() {
                        doh_error = Some(e);
                    }
                }
            }
        }

        if require_cf_ips && !combined.is_empty() && !cfnet::all_cloudflare(&combined) {
            tracing::warn!(host, ?combined, "DoH 返回非 Cloudflare IP，疑似污染已拦截");
            combined.retain(|ip| cfnet::is_cloudflare(*ip));
        }

        let (final_ips, ttl, source) = if !combined.is_empty() {
            (combined, min_ttl, "DoH")
        } else {
            // DoH 无答案或失败冷却时，平滑回退到系统 DNS 避免中断可用网络
            let sys_res = tokio::net::lookup_host((host, 443))
                .await
                .map(|iter| iter.map(|sa| sa.ip()).collect::<Vec<_>>());
            match sys_res {
                Ok(mut sys_ips) if !sys_ips.is_empty() => {
                    sys_ips.sort_by_key(|ip| u8::from(ip.is_ipv6()));
                    sys_ips.dedup();
                    (sys_ips, Duration::from_secs(MIN_TTL_SECS), "系统DNS兜底")
                }
                _ => {
                    return Err(doh_error.unwrap_or_else(|| {
                        DohGatewayError::Dns(format!("未解析到 {host} 的可用 IP"))
                    }));
                }
            }
        };

        self.insert_ip_cache(
            host,
            CachedIpEntry {
                ips: final_ips.clone(),
                expires_at: Instant::now() + ttl,
                source,
            },
        );
        Ok(final_ips)
    }

    fn insert_ip_cache(&self, key: &str, entry: CachedIpEntry) {
        let mut guard = self.ip_cache.write();
        if guard.len() >= MAX_CACHE_ENTRIES {
            let now = Instant::now();
            guard.retain(|_, v| v.expires_at > now);
            if guard.len() >= MAX_CACHE_ENTRIES
                && let Some(first_key) = guard.keys().next().cloned()
            {
                guard.remove(&first_key);
            }
        }
        guard.insert(key.to_string(), entry);
    }

    /// 异步获取目标主机的 `ECHConfigList`（遵循 `EchDnsPolicyConfig` 与共享 `linux.do` ECH 回退）。
    pub async fn lookup_ech_config(&self, host: &str) -> Option<EchConfigListBytes<'static>> {
        let key = Self::normalize_host(host);
        if key.is_empty() || key.parse::<IpAddr>().is_ok() {
            return None;
        }
        if let Some(cached) = self.read_valid_ech_cache(&key) {
            return cached;
        }

        let policy = self.ech_policy.read().clone();
        let query_domain = policy.query_name(&key).to_ascii_lowercase();
        let cfg = self.lookup_ech_single_flight(&query_domain).await;
        if let Some(found) = cfg {
            return Some(found);
        }

        // 若目标是 Cloudflare 覆盖域名自身（如开启但公共入口异常，或策略被关但目标站点仍共享 CF ECH 钥匙），
        // 且本身不是 linux.do 时，尝试借用 linux.do 的已缓存/实时 ECH 配置。
        if policy.covers_host(&key) && key != SHARED_ECH_FALLBACK_HOST {
            let fallback_query = policy.query_name(SHARED_ECH_FALLBACK_HOST).to_ascii_lowercase();
            if fallback_query != query_domain {
                return self.lookup_ech_single_flight(&fallback_query).await;
            }
        }
        None
    }

    fn read_valid_ech_cache(&self, key: &str) -> Option<Option<EchConfigListBytes<'static>>> {
        let now = Instant::now();
        let guard = self.ech_cache.read();
        let entry = guard.get(key)?;
        if entry.expires_at > now {
            Some(entry.config.clone())
        } else {
            None
        }
    }

    async fn lookup_ech_single_flight(
        &self,
        query_domain: &str,
    ) -> Option<EchConfigListBytes<'static>> {
        if let Some(cached) = self.read_valid_ech_cache(query_domain) {
            return cached;
        }
        for _ in 0..3 {
            match acquire_single_flight(&self.inflight_ech, query_domain) {
                SingleFlightRole::Follower(slot) => {
                    slot.wait().await;
                    if let Some(cached) = self.read_valid_ech_cache(query_domain) {
                        return cached;
                    }
                }
                SingleFlightRole::Leader(_guard) => {
                    if let Some(cached) = self.read_valid_ech_cache(query_domain) {
                        return cached;
                    }
                    let upstream = self
                        .ech_upstream
                        .read()
                        .clone()
                        .unwrap_or_else(|| Arc::clone(&self.primary_upstream.read()));
                    let wire = encode_dns_query(query_domain, RecordType::HTTPS).ok()?;
                    match upstream.query_wire(&wire).await.and_then(|b| decode_https_ech_response(&b)) {
                        Ok(data) => {
                            let ttl = if data.ech_config.is_some() {
                                data.ttl
                            } else {
                                Duration::from_secs(ECH_NEGATIVE_TTL_SECS)
                            };
                            self.insert_ech_cache(
                                query_domain,
                                CachedEchEntry {
                                    config: data.ech_config.clone(),
                                    expires_at: Instant::now() + ttl,
                                    from_retry: false,
                                },
                            );
                            return data.ech_config;
                        }
                        Err(_) => {
                            self.insert_ech_cache(
                                query_domain,
                                CachedEchEntry {
                                    config: None,
                                    expires_at: Instant::now()
                                        + Duration::from_secs(ECH_ERROR_NEGATIVE_TTL_SECS),
                                    from_retry: false,
                                },
                            );
                            return None;
                        }
                    }
                }
            }
        }
        None
    }

    fn insert_ech_cache(&self, key: &str, entry: CachedEchEntry) {
        let mut guard = self.ech_cache.write();
        if let Some(existing) = guard.get(key)
            && existing.from_retry
            && !entry.from_retry
            && existing.expires_at > Instant::now()
        {
            return;
        }
        if guard.len() >= MAX_CACHE_ENTRIES {
            let now = Instant::now();
            guard.retain(|_, v| v.expires_at > now);
        }
        guard.insert(key.to_string(), entry);
    }

    /// 收到 TLS 服务端 `retry_configs` 时强覆盖目标与公共入口域的 ECH 配置缓存。
    pub fn override_ech_config(&self, host: &str, configs: EchConfigListBytes<'static>) {
        let key = Self::normalize_host(host);
        let policy = self.ech_policy.read().clone();
        let query_domain = policy.query_name(&key).to_ascii_lowercase();
        let entry = CachedEchEntry {
            config: Some(configs),
            expires_at: Instant::now() + Duration::from_secs(ECH_RETRY_OVERRIDE_TTL_SECS),
            from_retry: true,
        };
        let mut guard = self.ech_cache.write();
        guard.insert(key, entry.clone());
        if query_domain != SHARED_ECH_FALLBACK_HOST {
            guard.insert(query_domain, entry);
        } else {
            guard.insert(SHARED_ECH_FALLBACK_HOST.to_string(), entry);
        }
    }

    /// 返回当前本地 DNS 缓存聚合快照。
    pub fn cache_snapshot(&self) -> DnsCacheSnapshot {
        let now = Instant::now();
        let policy = self.ech_policy.read().clone();
        let ip_guard = self.ip_cache.read();
        let ech_guard = self.ech_cache.read();

        let mut ech_hosts: HashSet<String> = HashSet::new();
        for (k, v) in ech_guard.iter() {
            if v.expires_at > now && v.config.is_some() {
                ech_hosts.insert(k.clone());
            }
        }

        let mut records = Vec::new();
        for (host, entry) in ip_guard.iter() {
            if entry.expires_at <= now {
                continue;
            }
            let mapped = policy.query_name(host).to_ascii_lowercase();
            let has_ech = ech_hosts.contains(host) || ech_hosts.contains(&mapped);
            records.push(DnsCacheRecordView {
                host: host.clone(),
                ips: entry.ips.iter().map(ToString::to_string).collect(),
                has_ech,
                ttl_remaining_secs: entry.expires_at.saturating_duration_since(now).as_secs(),
                source: entry.source.to_string(),
            });
        }
        records.sort_by(|a, b| a.host.cmp(&b.host));

        DnsCacheSnapshot {
            entry_count: records.len(),
            ech_entry_count: ech_hosts.len(),
            records,
        }
    }

    /// 清空全部内存 DNS 与 ECH 缓存。
    pub fn clear_cache(&self) {
        self.ip_cache.write().clear();
        self.ech_cache.write().clear();
    }

    /// 强刷指定及当前缓存中的所有主机 DNS 与 ECH 记录，返回成功刷新的主机数量。
    pub async fn force_refresh_hosts(&self, extra_hosts: &[String]) -> usize {
        let mut targets: Vec<String> = {
            let mut set: HashSet<String> = self.ip_cache.read().keys().cloned().collect();
            for h in extra_hosts {
                let norm = Self::normalize_host(h);
                if !norm.is_empty() {
                    set.insert(norm);
                }
            }
            set.into_iter().collect()
        };
        targets.sort();
        self.clear_cache();

        let mut refreshed = 0usize;
        for host in targets {
            if self.lookup_ips(&host).await.is_ok() {
                let _ = self.lookup_ech_config(&host).await;
                refreshed += 1;
            }
        }
        refreshed
    }

    #[cfg(test)]
    pub(crate) fn insert_test_ip(&self, host: &str, ip: IpAddr) {
        self.insert_ip_cache(
            &Self::normalize_host(host),
            CachedIpEntry {
                ips: vec![ip],
                expires_at: Instant::now() + Duration::from_secs(300),
                source: "测试注入",
            },
        );
    }
}

/// 实测单个 DoH 服务器的响应耗时（毫秒）。
pub async fn test_doh_server_latency(server: &DohServerConfig, test_host: &str) -> Result<u64> {
    let upstream = DohUpstream::from_server(server)?;
    let wire = encode_dns_query(test_host, RecordType::A)?;
    let started = Instant::now();
    let resp = upstream.query_wire(&wire).await?;
    let (ips, _) = decode_ips_response(&resp)?;
    if ips.is_empty() {
        return Err(DohGatewayError::Dns(format!(
            "DoH 服务器 {} 未返回任何 {test_host} 解析结果",
            server.url
        )));
    }
    Ok(started.elapsed().as_millis().max(1) as u64)
}

/// 生成供外部短探测共用的 `wreq::Client`（不经任何网关，直连公共 IP-DoH）。
pub(crate) fn build_direct_ip_doh_client() -> Result<Client> {
    Client::builder()
        .connect_timeout(Duration::from_millis(2500))
        .timeout(Duration::from_millis(3000))
        .build()
        .map_err(|e| DohGatewayError::Dns(format!("初始化公共 DoH 客户端失败: {e}")))
}

/// 通过直接 IP DoH URL 查询域名 IPv4/IPv6 地址（不走系统 DNS，供 CF 本地候选收集共用）。
pub(crate) async fn query_ips_via_ip_doh(
    client: &Client,
    ip_doh_url: &str,
    domain: &str,
    record_type: RecordType,
) -> Result<Vec<IpAddr>> {
    let wire = encode_dns_query(domain, record_type)?;
    let resp = client
        .post(ip_doh_url)
        .header(CONTENT_TYPE, "application/dns-message")
        .header(ACCEPT, "application/dns-message")
        .header(USER_AGENT, DOH_USER_AGENT)
        .body(wire)
        .send()
        .await
        .map_err(|e| DohGatewayError::Dns(format!("IP DoH 请求 {ip_doh_url} 失败: {e}")))?;
    if !resp.status().is_success() {
        return Err(DohGatewayError::Dns(format!(
            "IP DoH {ip_doh_url} 返回 HTTP {}",
            resp.status().as_u16()
        )));
    }
    let body = resp
        .bytes()
        .await
        .map_err(|e| DohGatewayError::Dns(format!("读取 IP DoH 响应失败: {e}")))?;
    let (ips, _) = decode_ips_response(&body)?;
    Ok(ips)
}

#[cfg(test)]
mod tests {
    use std::net::Ipv4Addr;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use hickory_proto::op::MessageType;
    use hickory_proto::rr::{Record, rdata::A};
    use rcgen::{CertificateParams, KeyPair, SanType};
    use rustls::ServerConfig;
    use tokio::net::{TcpListener, TcpStream};
    use tokio_rustls::TlsAcceptor;
    use wreq::tls::trust::CertStore;

    use crate::cert::aws_lc_provider;

    use super::*;

    #[test]
    fn encodes_padded_dns_queries_to_128_byte_multiples() {
        for domain in ["linux.do", "idcflare.com", "cloudflare-ech.com", "a.b.c"] {
            for rtype in [RecordType::A, RecordType::AAAA, RecordType::HTTPS] {
                let wire = encode_dns_query(domain, rtype).unwrap();
                assert_eq!(wire.len() % DNS_QUERY_PAD_BLOCK, 0, "domain={domain}");
                let parsed = Message::from_vec(&wire).unwrap();
                assert!(parsed.recursion_desired());
                assert_eq!(parsed.queries()[0].query_type(), rtype);
            }
        }
    }

    #[test]
    fn ech_length_prefix_helper_handles_unprefixed_and_prefixed_payloads() {
        let raw = vec![0xfe, 0x0d, 0x00, 0x10];
        let prefixed = ensure_ech_config_list_len_prefix(raw.clone());
        assert_eq!(prefixed, vec![0x00, 0x04, 0xfe, 0x0d, 0x00, 0x10]);
        // 已带长度前缀的幂等性
        assert_eq!(ensure_ech_config_list_len_prefix(prefixed.clone()), prefixed);
    }

    #[tokio::test]
    async fn bootstrap_resolver_returns_configured_ips_only_for_target() {
        let resolver = BootstrapStaticResolver {
            target_host: "dns.example.test".to_string(),
            ips: vec![IpAddr::V4(Ipv4Addr::new(1, 12, 12, 12))],
        };
        let hit: Vec<SocketAddr> = resolver
            .resolve(WreqDnsName::from("dns.example.test"))
            .await
            .unwrap()
            .collect();
        assert_eq!(hit, vec![SocketAddr::new(IpAddr::V4(Ipv4Addr::new(1, 12, 12, 12)), 0)]);
        assert!(resolver.resolve(WreqDnsName::from("other.test")).await.is_err());
    }

    #[tokio::test]
    async fn wire_decode_single_flight_and_cache_work_end_to_end() {
        let server = DohServerConfig {
            name: "Local".to_string(),
            url: "https://dns.test.invalid/dns-query".to_string(),
            bootstrap_ips: vec!["127.0.0.1".to_string()],
        };
        let resolver = Arc::new(
            DohResolver::new(
                &server,
                None,
                IpFamilyPreference::PreferV4,
                EchDnsPolicyConfig::default(),
            )
            .unwrap(),
        );

        // 模拟本地 wire 响应构造与解码验证（跳过真实 HTTPS 服务器 CA 信任需求，在单元测试内直接校验解码与缓存）
        let mut resp = Message::new();
        resp.set_message_type(MessageType::Response);
        resp.add_answer(Record::from_rdata(
            "linux.do.".parse().unwrap(),
            300,
            RData::A(A(Ipv4Addr::new(104, 21, 5, 6))),
        ));
        let wire = resp.to_vec().unwrap();
        let (ips, ttl) = decode_ips_response(&wire).unwrap();
        assert_eq!(ips, vec![IpAddr::V4(Ipv4Addr::new(104, 21, 5, 6))]);
        assert_eq!(ttl, Duration::from_secs(300));

        resolver.insert_ip_cache(
            "linux.do",
            CachedIpEntry {
                ips: ips.clone(),
                expires_at: Instant::now() + Duration::from_secs(120),
                source: "DoH",
            },
        );
        resolver.override_ech_config("linux.do", EchConfigListBytes::from(vec![0, 2, 1, 2]));

        let resolved = resolver.lookup_ips("linux.do").await.unwrap();
        assert_eq!(resolved, ips);
        let snap = resolver.cache_snapshot();
        assert_eq!(snap.entry_count, 1);
        assert!(snap.records[0].has_ech);

        // 验证 Single-Flight 对相同 key 的并发去重互斥逻辑
        let sf_map = Arc::new(Mutex::new(HashMap::new()));
        let counter = Arc::new(AtomicUsize::new(0));
        let mut handles = Vec::new();
        for _ in 0..8 {
            let m = Arc::clone(&sf_map);
            let c = Arc::clone(&counter);
            handles.push(tokio::spawn(async move {
                match acquire_single_flight(&m, "same-host") {
                    SingleFlightRole::Leader(_guard) => {
                        tokio::time::sleep(Duration::from_millis(25)).await;
                        c.fetch_add(1, Ordering::SeqCst);
                    }
                    SingleFlightRole::Follower(slot) => {
                        slot.wait().await;
                    }
                }
            }));
        }
        for h in handles {
            h.await.unwrap();
        }
        assert_eq!(counter.load(Ordering::SeqCst), 1);

        // 校验本地 HTTPS DoH 服务：首次 POST 返回 405 Method Not Allowed，客户端自动记住并降级为 GET ?dns=...
        let key_pair = KeyPair::generate().unwrap();
        let mut params = CertificateParams::new(vec!["127.0.0.1".to_string()]).unwrap();
        params.subject_alt_names = vec![SanType::IpAddress(IpAddr::V4(Ipv4Addr::LOCALHOST))];
        let cert = params.self_signed(&key_pair).unwrap();
        let cert_pem = cert.pem();
        let server_cfg = ServerConfig::builder_with_provider(aws_lc_provider())
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_no_client_auth()
            .with_single_cert(
                vec![rustls::pki_types::CertificateDer::from(cert.der().to_vec())],
                rustls::pki_types::PrivateKeyDer::Pkcs8(
                    rustls::pki_types::PrivatePkcs8KeyDer::from(key_pair.serialize_der()),
                ),
            )
            .unwrap();
        let acceptor = TlsAcceptor::from(Arc::new(server_cfg));
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();

        let post_hits = Arc::new(AtomicUsize::new(0));
        let get_hits = Arc::new(AtomicUsize::new(0));
        let post_hits_srv = Arc::clone(&post_hits);
        let get_hits_srv = Arc::clone(&get_hits);

        let srv_handle = tokio::spawn(async move {
            use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
            for _ in 0..3 {
                let Ok((tcp, _)) = listener.accept().await else {
                    break;
                };
                let acceptor = acceptor.clone();
                let post_hits_srv = Arc::clone(&post_hits_srv);
                let get_hits_srv = Arc::clone(&get_hits_srv);
                tokio::spawn(async move {
                    let Ok(mut tls) = acceptor.accept(tcp).await else {
                        return;
                    };
                    let mut buf = [0u8; 4096];
                    let n = tls.read(&mut buf).await.unwrap_or(0);
                    let req = String::from_utf8_lossy(&buf[..n]);
                    if req.starts_with("POST ") {
                        post_hits_srv.fetch_add(1, Ordering::SeqCst);
                        let resp_bytes = b"HTTP/1.1 405 Method Not Allowed\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
                        let _ = tls.write_all(resp_bytes).await;
                    } else if req.starts_with("GET ") {
                        get_hits_srv.fetch_add(1, Ordering::SeqCst);
                        let mut dns_msg = Message::new();
                        dns_msg.set_message_type(MessageType::Response);
                        dns_msg.add_answer(Record::from_rdata(
                            "linux.do.".parse().unwrap(),
                            180,
                            RData::A(A(Ipv4Addr::new(104, 21, 9, 10))),
                        ));
                        let body = dns_msg.to_vec().unwrap();
                        let header = format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: application/dns-message\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                            body.len()
                        );
                        let _ = tls.write_all(header.as_bytes()).await;
                        let _ = tls.write_all(&body).await;
                    }
                    let _ = tls.shutdown().await;
                });
            }
        });

        let cert_store = CertStore::from_pem_certs([cert_pem.as_bytes()]).unwrap();
        let test_client = Client::builder()
            .tls_cert_store(cert_store)
            .connect_timeout(Duration::from_secs(2))
            .timeout(Duration::from_secs(3))
            .build()
            .unwrap();
        let upstream = DohUpstream {
            url: format!("https://127.0.0.1:{}/dns-query", addr.port()),
            primary_client: test_client,
            bootstrap_client: None,
            health: Arc::new(Mutex::new(UpstreamHealth::default())),
        };

        let query = encode_dns_query("linux.do", RecordType::A).unwrap();
        // 第一次调用：POST 收到 405 -> 自动切换为 GET 并成功获取 A 记录
        let wire1 = upstream.query_wire(&query).await.unwrap();
        let (ips1, _) = decode_ips_response(&wire1).unwrap();
        assert_eq!(ips1, vec![IpAddr::V4(Ipv4Addr::new(104, 21, 9, 10))]);
        assert!(upstream.health.lock().get_only);
        // 第二次调用：已记住 get_only，直接走 GET，不再发 POST
        let wire2 = upstream.query_wire(&query).await.unwrap();
        let (ips2, _) = decode_ips_response(&wire2).unwrap();
        assert_eq!(ips2, ips1);
        assert_eq!(post_hits.load(Ordering::SeqCst), 1);
        assert_eq!(get_hits.load(Ordering::SeqCst), 2);
        let _ = srv_handle.await;

        let _ = TcpStream::connect(addr).await;
    }
}
