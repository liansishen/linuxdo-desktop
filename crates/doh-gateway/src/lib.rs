//! `linuxdo-doh-gateway`：DoH 加密 DNS 解析、纯本地 Cloudflare 节点优选、
//! 真 ECH（aws-lc-rs / rustls）反 SNI 阻断与回环 MITM/隧道网关协调器。

pub mod cert;
pub mod cfnet;
pub mod dns;
pub mod ech;
pub mod error;
pub mod probe;
pub mod proxy;
pub mod select;

use std::{
    net::IpAddr,
    path::PathBuf,
    sync::Arc,
};

use linuxdo_core::{
    settings::{DohRunMode, DohServerConfig, DohSettings},
    storage_lease::{StorageWriteMode, WriterCapability},
};
use parking_lot::RwLock;
use tokio::task::JoinHandle;
use tracing::{info, warn};
use wreq::dns::{Addrs, Name as WreqDnsName, Resolve, Resolving};

pub use cert::{DeviceCa, compute_spki_sha256_base64};
pub use dns::{DnsCacheRecordView, DnsCacheSnapshot, DohResolver, test_doh_server_latency};
pub use error::{DohGatewayError, Result};
pub use proxy::DohProxyServer;
pub use select::{SelectPhase, SelectStatusSnapshot, Selector, is_cf_covered_host};

/// 供 `wreq::ClientBuilder::dns_resolver` 注入的第一期纯 DoH 解析器适配器（无本地代理、无 MITM）。
pub struct DohWreqResolver {
    dns: Arc<DohResolver>,
    selector: Arc<Selector>,
}

impl Resolve for DohWreqResolver {
    fn resolve(&self, name: WreqDnsName) -> Resolving {
        let host = name.as_str().trim().trim_end_matches('.').to_string();
        let dns = Arc::clone(&self.dns);
        let selector = Arc::clone(&self.selector);
        Box::pin(async move {
            let mut ips = selector.lookup_covered_ips(&host);
            if ips.is_empty() && is_cf_covered_host(&host, &dns.ech_policy()) {
                for custom_ip in selector.custom_literal_ips() {
                    if !custom_ip.is_loopback() && !ips.contains(&custom_ip) {
                        ips.push(custom_ip);
                    }
                }
            }
            match dns.lookup_ips(&host).await {
                Ok(doh_ips) => {
                    for ip in doh_ips {
                        if !ips.contains(&ip) {
                            ips.push(ip);
                        }
                    }
                }
                Err(err) if ips.is_empty() => {
                    let boxed: Box<dyn std::error::Error + Send + Sync> = Box::new(err);
                    return Err(boxed);
                }
                Err(_) => {}
            }
            let addrs: Vec<std::net::SocketAddr> = ips
                .into_iter()
                .map(|ip: IpAddr| std::net::SocketAddr::new(ip, 0))
                .collect();
            Ok(Box::new(addrs.into_iter()) as Addrs)
        })
    }
}

/// DoH / ECH 网关当前真实生效运行状态。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DohActiveState {
    Off,
    YieldedToCustomProxy,
    DohOnly,
    GatewayRunning,
    GatewayFailed(String),
}

impl DohActiveState {
    pub fn label(&self) -> String {
        match self {
            Self::Off => "未启用（跟随系统 DNS）".to_string(),
            Self::YieldedToCustomProxy => "已为自定义代理自动让路".to_string(),
            Self::DohOnly => "仅 DoH 加密解析已就绪".to_string(),
            Self::GatewayRunning => "DoH + ECH 加速网关运行中".to_string(),
            Self::GatewayFailed(err) => format!("DoH + ECH 网关启动失败：{err}"),
        }
    }
}

/// 暴露给桌面设置页与连接状态栏的完整快照。
#[derive(Clone, Debug)]
pub struct DohRuntimeStatus {
    pub requested_mode: DohRunMode,
    pub active_state: DohActiveState,
    pub proxy_url: Option<String>,
    pub ca_spki_sha256: Option<String>,
    pub select_status: SelectStatusSnapshot,
    pub effective_server_name: String,
    pub effective_server_url: String,
    pub ech_server_url: Option<String>,
}

struct RuntimeInner {
    requested_mode: DohRunMode,
    custom_proxy_active: bool,
    active_state: DohActiveState,
    dns: Arc<DohResolver>,
    selector: Arc<Selector>,
    device_ca: Option<Arc<DeviceCa>>,
    proxy_server: Option<DohProxyServer>,
    effective_server_name: String,
    effective_server_url: String,
    ech_server_url: Option<String>,
    ca_dir: Option<PathBuf>,
    writer_cap: Option<Arc<WriterCapability>>,
    race_task: Option<JoinHandle<()>>,
}

/// 进程级 DoH / ECH / CF 优选协调管理器，负责配置热切换、连接失效与资源清理。
pub struct DohRuntimeManager {
    inner: RwLock<RuntimeInner>,
    apply_lock: tokio::sync::Mutex<()>,
}

impl DohRuntimeManager {
    /// 创建运行时协调器（启动期不立即阻塞网络请求）。
    pub fn new(
        initial: &DohSettings,
        storage_write_mode: &StorageWriteMode,
        ca_dir: Option<PathBuf>,
        select_state_path: Option<PathBuf>,
    ) -> Result<Arc<Self>> {
        let norm = initial.normalized();
        let primary = norm.effective_server();
        let ech_srv = norm
            .ech_server_url
            .as_deref()
            .and_then(|u| norm.find_server(u));
        let dns = Arc::new(DohResolver::new(
            &primary,
            ech_srv.as_ref(),
            norm.ip_family,
            norm.ech_dns_policy.clone(),
        )?);

        let writer_cap = match storage_write_mode {
            StorageWriteMode::ExclusiveWriter(cap) => Some(Arc::clone(cap)),
            StorageWriteMode::ReadOnlyDegraded { .. } => None,
        };
        let selector = Selector::new(
            Arc::clone(&dns),
            norm.cf_select_enabled,
            norm.custom_nodes.clone(),
            norm.ip_family,
            norm.ech_dns_policy.clone(),
            select_state_path,
            writer_cap.clone(),
        );

        Ok(Arc::new(Self {
            inner: RwLock::new(RuntimeInner {
                requested_mode: norm.mode,
                custom_proxy_active: false,
                active_state: DohActiveState::Off,
                dns,
                selector,
                device_ca: None,
                proxy_server: None,
                effective_server_name: primary.name,
                effective_server_url: primary.url,
                ech_server_url: ech_srv.map(|s| s.url),
                ca_dir,
                writer_cap,
                race_task: None,
            }),
            apply_lock: tokio::sync::Mutex::new(()),
        }))
    }

    /// 热应用用户最新的 DoH / ECH 设置和自定义代理让路状态。
    pub async fn apply_settings(
        &self,
        settings: &DohSettings,
        custom_proxy_active: bool,
    ) -> DohRuntimeStatus {
        let _lock = self.apply_lock.lock().await;
        let norm = settings.normalized();
        let primary = norm.effective_server();
        let ech_srv = norm
            .ech_server_url
            .as_deref()
            .and_then(|u| norm.find_server(u));

        let (dns, selector, ca_dir, writer_cap) = {
            let guard = self.inner.read();
            (
                Arc::clone(&guard.dns),
                Arc::clone(&guard.selector),
                guard.ca_dir.clone(),
                guard.writer_cap.clone(),
            )
        };

        if let Err(err) = dns.reconfigure(
            &primary,
            ech_srv.as_ref(),
            norm.ip_family,
            norm.ech_dns_policy.clone(),
        ) {
            warn!(err = %err, "更新 DoH 解析器配置失败");
        }
        selector.reconfigure(
            norm.cf_select_enabled,
            norm.custom_nodes.clone(),
            norm.ip_family,
            norm.ech_dns_policy.clone(),
        );

        if custom_proxy_active || norm.mode == DohRunMode::Off {
            self.stop_proxy_server_internal();
            let active_state = if custom_proxy_active && norm.mode != DohRunMode::Off {
                DohActiveState::YieldedToCustomProxy
            } else {
                DohActiveState::Off
            };
            let mut guard = self.inner.write();
            guard.requested_mode = norm.mode;
            guard.custom_proxy_active = custom_proxy_active;
            guard.active_state = active_state;
            guard.effective_server_name = primary.name;
            guard.effective_server_url = primary.url;
            guard.ech_server_url = ech_srv.map(|s| s.url);
            return self.status_from_guard(&guard);
        }

        if norm.mode == DohRunMode::DohOnly {
            self.stop_proxy_server_internal();
            let need_race = norm.cf_select_enabled || !norm.custom_nodes.is_empty();
            {
                let mut guard = self.inner.write();
                guard.requested_mode = norm.mode;
                guard.custom_proxy_active = false;
                guard.active_state = DohActiveState::DohOnly;
                guard.effective_server_name = primary.name;
                guard.effective_server_url = primary.url;
                guard.ech_server_url = ech_srv.map(|s| s.url);
                if let Some(handle) = guard.race_task.take() {
                    handle.abort();
                }
                if need_race && guard.selector.status().winner_ip.is_none() {
                    let sel = Arc::clone(&guard.selector);
                    guard.race_task = Some(tokio::spawn(async move {
                        let _ = sel.run_race(false).await;
                    }));
                }
            }
            return self.status();
        }

        // DohRunMode::DohEchGateway
        let existing_ca = self.inner.read().device_ca.clone();
        let ca_res = match existing_ca {
            Some(ca) => Ok(ca),
            None => {
                let permit = writer_cap
                    .as_deref()
                    .and_then(|cap| cap.try_begin_write());
                cert::load_or_generate_device_ca(ca_dir.as_deref(), permit.as_ref()).map(Arc::new)
            }
        };

        let ca = match ca_res {
            Ok(ca) => ca,
            Err(err) => {
                let msg = format!("初始化设备本地 CA 失败: {err}");
                let mut guard = self.inner.write();
                guard.requested_mode = norm.mode;
                guard.custom_proxy_active = false;
                guard.active_state = DohActiveState::GatewayFailed(msg);
                return self.status_from_guard(&guard);
            }
        };

        let already_running = self.inner.read().proxy_server.is_some();
        if already_running {
            let mut guard = self.inner.write();
            if let Some(ref srv) = guard.proxy_server {
                srv.invalidate_connections();
            }
            guard.requested_mode = norm.mode;
            guard.custom_proxy_active = false;
            guard.device_ca = Some(ca);
            guard.active_state = DohActiveState::GatewayRunning;
            guard.effective_server_name = primary.name;
            guard.effective_server_url = primary.url;
            guard.ech_server_url = ech_srv.map(|s| s.url);
            if norm.cf_select_enabled || !norm.custom_nodes.is_empty() {
                if let Some(h) = guard.race_task.take() {
                    h.abort();
                }
                let sel = Arc::clone(&guard.selector);
                guard.race_task = Some(tokio::spawn(async move {
                    let _ = sel.run_race(false).await;
                }));
            }
            return self.status_from_guard(&guard);
        }

        let cert_mgr = match cert::CertManager::from_device_ca(&ca, true) {
            Ok(mgr) => Arc::new(mgr),
            Err(err) => {
                let msg = format!("初始化证书签发器失败: {err}");
                let mut guard = self.inner.write();
                guard.requested_mode = norm.mode;
                guard.custom_proxy_active = false;
                guard.active_state = DohActiveState::GatewayFailed(msg);
                return self.status_from_guard(&guard);
            }
        };

        let connector = ech::DohTlsConnector::new(Arc::clone(&dns), Arc::clone(&selector), true);
        match DohProxyServer::bind_and_start(connector, cert_mgr) {
            Ok(server) => {
                info!(url = %server.proxy_url(), "已启动 DoH + ECH 本地网关");
                let mut guard = self.inner.write();
                guard.requested_mode = norm.mode;
                guard.custom_proxy_active = false;
                guard.device_ca = Some(ca);
                guard.proxy_server = Some(server);
                guard.active_state = DohActiveState::GatewayRunning;
                guard.effective_server_name = primary.name;
                guard.effective_server_url = primary.url;
                guard.ech_server_url = ech_srv.map(|s| s.url);
                if norm.cf_select_enabled || !norm.custom_nodes.is_empty() {
                    if let Some(h) = guard.race_task.take() {
                        h.abort();
                    }
                    let sel = Arc::clone(&guard.selector);
                    guard.race_task = Some(tokio::spawn(async move {
                        let _ = sel.run_race(false).await;
                    }));
                }
                self.status_from_guard(&guard)
            }
            Err(err) => {
                let msg = format!("启动本地代理网关失败: {err}");
                let mut guard = self.inner.write();
                guard.requested_mode = norm.mode;
                guard.custom_proxy_active = false;
                guard.active_state = DohActiveState::GatewayFailed(msg);
                self.status_from_guard(&guard)
            }
        }
    }

    fn stop_proxy_server_internal(&self) {
        let mut guard = self.inner.write();
        if let Some(handle) = guard.race_task.take() {
            handle.abort();
        }
        if let Some(srv) = guard.proxy_server.take() {
            srv.shutdown();
        }
    }

    /// 强行重启本地网关（用于端口冲突重试或恢复异常状态）。
    pub async fn restart_gateway(
        &self,
        settings: &DohSettings,
        custom_proxy_active: bool,
    ) -> DohRuntimeStatus {
        self.stop_proxy_server_internal();
        self.apply_settings(settings, custom_proxy_active).await
    }

    fn status_from_guard(&self, guard: &RuntimeInner) -> DohRuntimeStatus {
        let proxy_url = guard.proxy_server.as_ref().map(DohProxyServer::proxy_url);
        let ca_spki_sha256 = guard
            .device_ca
            .as_ref()
            .map(|ca| ca.spki_sha256_base64.clone());
        DohRuntimeStatus {
            requested_mode: guard.requested_mode,
            active_state: guard.active_state.clone(),
            proxy_url,
            ca_spki_sha256,
            select_status: guard.selector.status(),
            effective_server_name: guard.effective_server_name.clone(),
            effective_server_url: guard.effective_server_url.clone(),
            ech_server_url: guard.ech_server_url.clone(),
        }
    }

    pub fn status(&self) -> DohRuntimeStatus {
        let guard = self.inner.read();
        self.status_from_guard(&guard)
    }

    /// 若当前已就绪纯 DoH 解析器，返回供 `wreq` 注入的 `Resolve` 实现。
    pub fn wreq_resolver(&self) -> Option<Arc<dyn Resolve>> {
        let guard = self.inner.read();
        if guard.active_state == DohActiveState::DohOnly {
            Some(Arc::new(DohWreqResolver {
                dns: Arc::clone(&guard.dns),
                selector: Arc::clone(&guard.selector),
            }))
        } else {
            None
        }
    }

    /// 若当前处于 `DohEchGateway` 运行态，返回本地回环代理 URL、设备 CA PEM 与 SPKI 摘要。
    pub fn gateway_credentials(&self) -> Option<(String, String, String)> {
        let guard = self.inner.read();
        if guard.active_state != DohActiveState::GatewayRunning {
            return None;
        }
        let srv = guard.proxy_server.as_ref()?;
        let ca = guard.device_ca.as_ref()?;
        Some((
            srv.proxy_url(),
            ca.cert_pem.clone(),
            ca.spki_sha256_base64.clone(),
        ))
    }

    pub fn dns_cache_snapshot(&self) -> DnsCacheSnapshot {
        self.inner.read().dns.cache_snapshot()
    }

    pub fn clear_dns_cache(&self) -> DnsCacheSnapshot {
        let dns = Arc::clone(&self.inner.read().dns);
        dns.clear_cache();
        dns.cache_snapshot()
    }

    pub async fn force_refresh_dns_cache(&self, extra_hosts: &[String]) -> (usize, DnsCacheSnapshot) {
        let dns = Arc::clone(&self.inner.read().dns);
        let count = dns.force_refresh_hosts(extra_hosts).await;
        (count, dns.cache_snapshot())
    }

    pub async fn test_server_latency(&self, server: &DohServerConfig, test_host: &str) -> Result<u64> {
        test_doh_server_latency(server, test_host).await
    }

    pub async fn trigger_cf_rerace(&self) -> SelectStatusSnapshot {
        let selector = Arc::clone(&self.inner.read().selector);
        let status = selector.run_race(true).await;
        if let Some(ref srv) = self.inner.read().proxy_server {
            srv.invalidate_connections();
        }
        status
    }

    pub fn shutdown(&self) {
        self.stop_proxy_server_internal();
    }
}

impl Drop for DohRuntimeManager {
    fn drop(&mut self) {
        self.shutdown();
    }
}
