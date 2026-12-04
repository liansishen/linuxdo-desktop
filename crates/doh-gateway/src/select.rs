//! 纯本地 Cloudflare 边缘节点优选与测速竞速引擎（无外部私有后端依赖）。

use std::{
    collections::HashSet,
    fs,
    net::IpAddr,
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use hickory_proto::rr::RecordType;
use linuxdo_core::{
    settings::{EchDnsPolicyConfig, IpFamilyPreference, domain_matches_with_subdomains},
    shell::atomic_write_file_same_dir,
    storage_lease::WriterCapability,
};
use parking_lot::{Mutex, RwLock};
use serde::{Deserialize, Serialize};
use tokio::{sync::Semaphore, task::JoinSet};
use tracing::{debug, info, warn};

use crate::{
    cfnet,
    dns::{DohResolver, build_direct_ip_doh_client, query_ips_via_ip_doh},
    probe::{ProbeFailure, ProbeOutcome, ProbeTimeouts, probe_cloudflare_ip},
};

const SELECT_CONCURRENCY: usize = 8;
const SELECT_MAX_CANDIDATES: usize = 32;
const SELECT_GRACE_MS: u64 = 400;
const SELECT_FAMILY_GRACE_MS: u64 = 1500;
const SELECT_MAX_PASSES: usize = 4;
const SELECT_RACE_TOTAL_MS: u64 = 4000;
const SELECT_GATHER_TIMEOUT_MS: u64 = 4500;
const SELECT_PATIENT_RETRY_MAX: usize = 4;
const V6_TOLERANCE_MIN_MS: u64 = 300;
const WINNER_FAIL_THRESHOLD: usize = 3;
const WINNER_FAIL_WINDOW_SECS: u64 = 60;
const AUTO_RERACE_COOLDOWN_SECS: u64 = 30;
const MANUAL_RERACE_COOLDOWN_SECS: u64 = 5;
const PROBE_INNER_SNI: &str = "linux.do";

/// 内置强制经本地优选覆盖的 Cloudflare 站点与资源域名。
const BUILTIN_COVERED_CF_HOSTS: [&str; 5] = [
    "linux.do",
    "idcflare.com",
    "ldstatic.com",
    "ldcstore.com",
    "ldspro.qzz.io",
];

/// 用于本地收集共享池候选的权威 Cloudflare 大厂域名（不查询目标站点自身）。
const VENDOR_CF_DOMAINS: &[&str] = &[
    "www.visa.com.hk",
    "www.visa.com.sg",
    "www.shopify.com",
    "www.digitalocean.com",
    "icook.tw",
    "japan.com",
];

/// 社区共享 Cloudflare 优选域名。
const COMMUNITY_CF_DOMAINS: &[&str] = &["cf.090227.xyz", "skk.moe", "cf.877774.xyz"];

/// 内置使用 IP 字面量的公共 DoH（不走系统 DNS，证书自带 IP SAN）。
const PUBLIC_IP_DOH_URLS: &[&str] = &[
    "https://1.12.12.12/dns-query",
    "https://120.53.53.53/dns-query",
    "https://223.5.5.5/dns-query",
    "https://223.6.6.6/dns-query",
    "https://1.1.1.1/dns-query",
    "https://8.8.8.8/dns-query",
];

/// 判断主机名是否命中需要共享 Cloudflare 边缘优选的覆盖集合。
pub fn is_cf_covered_host(host: &str, ech_policy: &EchDnsPolicyConfig) -> bool {
    let trimmed = host.trim().trim_end_matches('.');
    if trimmed.is_empty() || trimmed.parse::<IpAddr>().is_ok() {
        return false;
    }
    BUILTIN_COVERED_CF_HOSTS
        .iter()
        .any(|domain| domain_matches_with_subdomains(domain, trimmed))
        || ech_policy
            .custom_domains
            .iter()
            .any(|domain| domain_matches_with_subdomains(domain, trimmed))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum SelectPhase {
    #[default]
    Idle,
    Racing,
    Ready,
    Failed,
}

impl SelectPhase {
    pub fn label(self) -> &'static str {
        match self {
            Self::Idle => "未开始",
            Self::Racing => "正在测速优选...",
            Self::Ready => "已就绪",
            Self::Failed => "优选失败（自动回退 DoH）",
        }
    }
}

/// 优选引擎向 UI 暴露的只读状态快照。
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct SelectStatusSnapshot {
    pub phase: SelectPhase,
    pub winner_ip: Option<IpAddr>,
    pub winner_latency_ms: Option<u64>,
    pub winner_source: Option<String>,
    pub backup_ips: Vec<IpAddr>,
    pub has_ech_key: bool,
    pub custom_nodes_count: usize,
    pub last_error: Option<String>,
}

/// 磁盘持久化优选结果（重启冷启动时作为首个待验证候选回灌）。
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct PersistedSelectState {
    pub winner_ip: Option<String>,
    pub winner_latency_ms: Option<u64>,
    pub winner_source: Option<String>,
    pub backup_ips: Vec<String>,
    pub updated_unix: u64,
}

fn now_unix() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

#[derive(Clone, Debug)]
struct Candidate {
    ip: IpAddr,
    source: &'static str,
    is_custom: bool,
}

#[derive(Default)]
struct SelectorState {
    phase: SelectPhase,
    winner: Option<Candidate>,
    winner_latency_ms: Option<u64>,
    backups: Vec<Candidate>,
    has_ech_key: bool,
    last_error: Option<String>,
    fail_window_start: Option<Instant>,
    fail_count: usize,
    last_auto_race_at: Option<Instant>,
    last_manual_race_at: Option<Instant>,
}

struct SelectorConfig {
    cf_select_enabled: bool,
    custom_nodes: Vec<String>,
    ip_family: IpFamilyPreference,
    ech_policy: EchDnsPolicyConfig,
}

/// 纯本地 Cloudflare 边缘节点动态优选协调器。
pub struct Selector {
    dns: Arc<DohResolver>,
    cfg: RwLock<SelectorConfig>,
    state: RwLock<SelectorState>,
    persist_path: Option<PathBuf>,
    writer_cap: Option<Arc<WriterCapability>>,
    generation: AtomicU64,
    race_lock: Arc<tokio::sync::Mutex<()>>,
    cooldown_gate: Mutex<()>,
}

impl Selector {
    /// 构建本地优选协调器（存在持久化文件且合法时先加载上次赢家供冷启动验证使用）。
    pub fn new(
        dns: Arc<DohResolver>,
        cf_select_enabled: bool,
        custom_nodes: Vec<String>,
        ip_family: IpFamilyPreference,
        ech_policy: EchDnsPolicyConfig,
        persist_path: Option<PathBuf>,
        writer_cap: Option<Arc<WriterCapability>>,
    ) -> Arc<Self> {
        let mut init_state = SelectorState::default();
        if let Some(ref p) = persist_path
            && let Ok(raw) = fs::read_to_string(p)
            && let Ok(persisted) = serde_json::from_str::<PersistedSelectState>(&raw)
            && let Some(winner_str) = persisted.winner_ip
            && let Ok(ip) = winner_str.trim().parse::<IpAddr>()
            && cfnet::is_cloudflare(ip)
        {
            init_state.winner = Some(Candidate {
                ip,
                source: "粘性缓存",
                is_custom: false,
            });
            init_state.winner_latency_ms = persisted.winner_latency_ms;
            for b in persisted.backup_ips {
                if let Ok(bip) = b.trim().parse::<IpAddr>()
                    && cfnet::is_cloudflare(bip)
                    && bip != ip
                {
                    init_state.backups.push(Candidate {
                        ip: bip,
                        source: "粘性备用",
                        is_custom: false,
                    });
                }
            }
        }

        Arc::new(Self {
            dns,
            cfg: RwLock::new(SelectorConfig {
                cf_select_enabled,
                custom_nodes,
                ip_family,
                ech_policy: ech_policy.normalized(),
            }),
            state: RwLock::new(init_state),
            persist_path,
            writer_cap,
            generation: AtomicU64::new(1),
            race_lock: Arc::new(tokio::sync::Mutex::new(())),
            cooldown_gate: Mutex::new(()),
        })
    }

    /// 热更新优选开关、自定义节点清单、IP 协议族和 ECH 域名策略。
    pub fn reconfigure(
        &self,
        cf_select_enabled: bool,
        custom_nodes: Vec<String>,
        ip_family: IpFamilyPreference,
        ech_policy: EchDnsPolicyConfig,
    ) {
        let mut cfg = self.cfg.write();
        cfg.cf_select_enabled = cf_select_enabled;
        cfg.custom_nodes = custom_nodes;
        cfg.ip_family = ip_family;
        cfg.ech_policy = ech_policy.normalized();
    }

    pub fn generation(&self) -> u64 {
        self.generation.load(Ordering::Acquire)
    }

    /// 返回当前优选状态快照。
    pub fn status(&self) -> SelectStatusSnapshot {
        let cfg = self.cfg.read();
        let st = self.state.read();
        SelectStatusSnapshot {
            phase: st.phase,
            winner_ip: st.winner.as_ref().map(|w| w.ip),
            winner_latency_ms: st.winner_latency_ms,
            winner_source: st.winner.as_ref().map(|w| w.source.to_string()),
            backup_ips: st.backups.iter().map(|b| b.ip).collect(),
            has_ech_key: st.has_ech_key,
            custom_nodes_count: cfg.custom_nodes.len(),
            last_error: st.last_error.clone(),
        }
    }

    /// 为指定域名返回已优选的 Cloudflare IP（含备用排序）；未覆盖或无结果时返回空列表。
    pub fn lookup_covered_ips(&self, host: &str) -> Vec<IpAddr> {
        let (cf_select_enabled, ech_policy) = {
            let cfg = self.cfg.read();
            (cfg.cf_select_enabled, cfg.ech_policy.clone())
        };
        if !cf_select_enabled || !is_cf_covered_host(host, &ech_policy) {
            return Vec::new();
        }
        let st = self.state.read();
        let mut out = Vec::new();
        if let Some(ref w) = st.winner {
            out.push(w.ip);
        }
        for b in &st.backups {
            if !out.contains(&b.ip) {
                out.push(b.ip);
            }
        }
        out
    }

    /// 如果仅配置了纯 IP 形式的自定义节点（且尚未开启动态竞速），也可快速提供直连覆盖 IP。
    pub fn custom_literal_ips(&self) -> Vec<IpAddr> {
        self.cfg
            .read()
            .custom_nodes
            .iter()
            .filter_map(|raw| raw.trim().parse::<IpAddr>().ok())
            .collect()
    }

    /// 记录实际业务连接成败：同一赢家在 60 秒窗口内连续 3 次失败后切备用并在后台触发重赛。
    pub fn record_outcome(self: &Arc<Self>, ip: IpAddr, success: bool) {
        let should_rerace = {
            let mut st = self.state.write();
            let Some(current_ip) = st.winner.as_ref().map(|w| w.ip) else {
                return;
            };
            if current_ip != ip {
                return;
            }
            if success {
                st.fail_count = 0;
                st.fail_window_start = None;
                return;
            }

            let now = Instant::now();
            let expired = st
                .fail_window_start
                .is_none_or(|start| now.duration_since(start) > Duration::from_secs(WINNER_FAIL_WINDOW_SECS));
            if expired {
                st.fail_window_start = Some(now);
                st.fail_count = 1;
            } else {
                st.fail_count += 1;
            }

            if st.fail_count < WINNER_FAIL_THRESHOLD {
                false
            } else {
                st.fail_count = 0;
                st.fail_window_start = None;
                if let Some(next_backup) = (!st.backups.is_empty()).then(|| st.backups.remove(0)) {
                    warn!(old = %ip, new = %next_backup.ip, "CF 优选赢家连续失败，已切换至备用节点");
                    st.winner = Some(next_backup);
                    st.winner_latency_ms = None;
                } else {
                    warn!(old = %ip, "CF 优选赢家连续失败且无更多备用节点，清空当前赢家");
                    st.winner = None;
                    st.winner_latency_ms = None;
                }
                self.generation.fetch_add(1, Ordering::AcqRel);
                let auto_due = st
                    .last_auto_race_at
                    .is_none_or(|t| now.duration_since(t) >= Duration::from_secs(AUTO_RERACE_COOLDOWN_SECS));
                if auto_due {
                    st.last_auto_race_at = Some(now);
                }
                auto_due
            }
        };

        if should_rerace {
            let this = Arc::clone(self);
            tokio::spawn(async move {
                let _ = this.run_race(false).await;
            });
        }
    }

    /// 触发一轮节点测速竞速（`manual == true` 时走较短的 5s 手动冷却）。
    pub async fn run_race(&self, manual: bool) -> SelectStatusSnapshot {
        {
            let _gate = self.cooldown_gate.lock();
            let now = Instant::now();
            let mut st = self.state.write();
            if manual {
                if let Some(prev) = st.last_manual_race_at
                    && now.duration_since(prev) < Duration::from_secs(MANUAL_RERACE_COOLDOWN_SECS)
                {
                    return SelectStatusSnapshot {
                        phase: st.phase,
                        winner_ip: st.winner.as_ref().map(|w| w.ip),
                        winner_latency_ms: st.winner_latency_ms,
                        winner_source: st.winner.as_ref().map(|w| w.source.to_string()),
                        backup_ips: st.backups.iter().map(|b| b.ip).collect(),
                        has_ech_key: st.has_ech_key,
                        custom_nodes_count: self.cfg.read().custom_nodes.len(),
                        last_error: st.last_error.clone(),
                    };
                }
                st.last_manual_race_at = Some(now);
            } else {
                st.last_auto_race_at = Some(now);
            }
        }

        let _race_guard = self.race_lock.lock().await;
        let (cf_select_enabled, custom_nodes, ip_family) = {
            let cfg = self.cfg.read();
            (
                cfg.cf_select_enabled,
                cfg.custom_nodes.clone(),
                cfg.ip_family,
            )
        };
        if !cf_select_enabled && custom_nodes.is_empty() {
            let mut st = self.state.write();
            st.phase = SelectPhase::Idle;
            st.last_error = None;
            return self.status();
        }

        {
            let mut st = self.state.write();
            st.phase = SelectPhase::Racing;
            st.last_error = None;
        }

        let ech_cfg = self.dns.lookup_ech_config(PROBE_INNER_SNI).await;
        {
            self.state.write().has_ech_key = ech_cfg.is_some();
        }

        let candidates = self
            .gather_candidates(cf_select_enabled, &custom_nodes, ip_family)
            .await;
        if candidates.is_empty() {
            let mut st = self.state.write();
            st.phase = SelectPhase::Failed;
            st.last_error = Some("未收集到可用 Cloudflare 边缘候选节点".to_string());
            return self.status();
        }

        let family_support = cfnet::detect_family_support();
        let prefer_v6 = match ip_family {
            IpFamilyPreference::PreferV6 => true,
            IpFamilyPreference::PreferV4 => false,
            IpFamilyPreference::Auto => family_support.v6,
        };
        let tolerant = ip_family == IpFamilyPreference::Auto;

        let mut passes = self
            .probe_candidates_concurrent(
                &candidates,
                ech_cfg.as_ref(),
                ProbeTimeouts::default(),
                prefer_v6,
            )
            .await;

        if passes.is_empty() {
            let retry_slice: Vec<Candidate> = candidates
                .iter()
                .take(SELECT_PATIENT_RETRY_MAX)
                .cloned()
                .collect();
            if !retry_slice.is_empty() {
                passes = self
                    .probe_candidates_concurrent(
                        &retry_slice,
                        ech_cfg.as_ref(),
                        ProbeTimeouts::patient(),
                        prefer_v6,
                    )
                    .await;
            }
        }

        if passes.is_empty() {
            let mut st = self.state.write();
            st.phase = SelectPhase::Failed;
            st.last_error = Some("本轮候选节点探测全部失败或超时，将自动回退 DoH 直连".to_string());
            return self.status();
        }

        // 先筛选是否有通过的自定义节点（优先采用速度最快的自定义节点）
        let (winner_pair, backups_pairs) = select_winner_from_passes(passes, prefer_v6, tolerant);
        let winner_ms = winner_pair.1.latency.as_millis().max(1) as u64;
        let winner_candidate = winner_pair.0;
        let backups_candidates: Vec<Candidate> = backups_pairs.into_iter().map(|(c, _)| c).collect();

        info!(
            winner = %winner_candidate.ip,
            latency_ms = winner_ms,
            source = winner_candidate.source,
            backups = backups_candidates.len(),
            "CF 边缘节点优选竞速完成"
        );

        let persisted = PersistedSelectState {
            winner_ip: Some(winner_candidate.ip.to_string()),
            winner_latency_ms: Some(winner_ms),
            winner_source: Some(winner_candidate.source.to_string()),
            backup_ips: backups_candidates
                .iter()
                .take(4)
                .map(|c| c.ip.to_string())
                .collect(),
            updated_unix: now_unix(),
        };

        {
            let mut st = self.state.write();
            st.phase = SelectPhase::Ready;
            st.winner = Some(winner_candidate);
            st.winner_latency_ms = Some(winner_ms);
            st.backups = backups_candidates;
            st.last_error = None;
            st.fail_count = 0;
            st.fail_window_start = None;
        }
        self.generation.fetch_add(1, Ordering::AcqRel);
        self.persist_state(&persisted);

        self.status()
    }

    fn persist_state(&self, persisted: &PersistedSelectState) {
        let Some(ref path) = self.persist_path else {
            return;
        };
        let Some(ref cap) = self.writer_cap else {
            return;
        };
        let Some(permit) = cap.try_begin_write() else {
            return;
        };
        let Ok(json) = serde_json::to_string_pretty(persisted) else {
            return;
        };
        if let Err(err) = permit.with_tx_lock(|| atomic_write_file_same_dir(path, json.as_bytes())) {
            debug!(err = %err, "持久化 CF 优选状态失败");
        }
    }

    async fn gather_candidates(
        &self,
        cf_select_enabled: bool,
        custom_nodes: &[String],
        ip_family: IpFamilyPreference,
    ) -> Vec<Candidate> {
        let mut seen = HashSet::new();
        let mut candidates = Vec::with_capacity(SELECT_MAX_CANDIDATES);

        let push = |out: &mut Vec<Candidate>,
                    seen: &mut HashSet<IpAddr>,
                    ip: IpAddr,
                    source: &'static str,
                    is_custom: bool| {
            if out.len() >= SELECT_MAX_CANDIDATES {
                return;
            }
            if !is_custom && (!cfnet::is_cloudflare(ip) || cfnet::is_skipped(ip)) {
                return;
            }
            if seen.insert(ip) {
                out.push(Candidate {
                    ip,
                    source,
                    is_custom,
                });
            }
        };

        // 1. 优先纳入学过/已选定的粘性赢家和备用节点
        {
            let st = self.state.read();
            if let Some(ref w) = st.winner {
                push(&mut candidates, &mut seen, w.ip, w.source, w.is_custom);
            }
            for b in &st.backups {
                push(&mut candidates, &mut seen, b.ip, b.source, b.is_custom);
            }
        }

        let ip_doh_client = build_direct_ip_doh_client().ok();

        // 2. 用户自定义节点（支持 IP 或域名）
        for entry in custom_nodes {
            let trimmed = entry.trim();
            if let Ok(ip) = trimmed.parse::<IpAddr>() {
                push(&mut candidates, &mut seen, ip, "自定义节点", true);
            } else if let Some(ref client) = ip_doh_client
                && let Some(ips) = race_public_ip_doh_host(client, trimmed, ip_family).await
            {
                for ip in ips.into_iter().take(4) {
                    push(&mut candidates, &mut seen, ip, "自定义优选域名", true);
                }
            }
        }

        if !cf_select_enabled {
            return candidates;
        }

        // 3. 大厂与社区共享 Cloudflare 域名（通过内置 IP-DoH 并发收集）
        if let Some(ref client) = ip_doh_client {
            let mut gather_set = JoinSet::new();
            for &domain in VENDOR_CF_DOMAINS {
                let c = client.clone();
                gather_set.spawn(async move {
                    let ips = race_public_ip_doh_host(&c, domain, ip_family)
                        .await
                        .unwrap_or_default();
                    (domain, "大厂共享域名", ips)
                });
            }
            for &domain in COMMUNITY_CF_DOMAINS {
                let c = client.clone();
                gather_set.spawn(async move {
                    let ips = race_public_ip_doh_host(&c, domain, ip_family)
                        .await
                        .unwrap_or_default();
                    (domain, "社区优选域名", ips)
                });
            }

            let deadline = Instant::now() + Duration::from_millis(SELECT_GATHER_TIMEOUT_MS);
            while let Ok(Some(res)) =
                tokio::time::timeout_at(tokio::time::Instant::from_std(deadline), gather_set.join_next()).await
            {
                if let Ok((_, source, ips)) = res
                    && cfnet::all_cloudflare(&ips)
                {
                    for ip in ips.into_iter().take(4) {
                        push(&mut candidates, &mut seen, ip, source, false);
                    }
                }
            }
        }

        // 4. CF 网段随机抽样补充候选池
        let v4_samples = cfnet::sample_v4_one_per_24(12);
        let v6_count = if ip_family == IpFamilyPreference::PreferV6 {
            8
        } else if ip_family == IpFamilyPreference::PreferV4 {
            0
        } else {
            4
        };
        let v6_samples = if v6_count > 0 {
            cfnet::sample_v6(v6_count)
        } else {
            Vec::new()
        };
        for ip in v6_samples.into_iter().chain(v4_samples) {
            push(&mut candidates, &mut seen, ip, "CF网段抽样", false);
        }

        candidates
    }

    async fn probe_candidates_concurrent(
        &self,
        candidates: &[Candidate],
        ech: Option<&rustls::pki_types::EchConfigListBytes<'static>>,
        timeouts: ProbeTimeouts,
        prefer_v6: bool,
    ) -> Vec<(Candidate, ProbeOutcome)> {
        let sem = Arc::new(Semaphore::new(SELECT_CONCURRENCY));
        let mut set = JoinSet::new();
        let ech_arc = ech.cloned().map(Arc::new);

        for cand in candidates.iter().cloned() {
            let permit_sem = Arc::clone(&sem);
            let ech_local = ech_arc.clone();
            let dns_ref = Arc::clone(&self.dns);
            set.spawn(async move {
                let Ok(_permit) = permit_sem.acquire_owned().await else {
                    return None;
                };
                let mut outcome = probe_cloudflare_ip(
                    cand.ip,
                    PROBE_INNER_SNI,
                    ech_local.as_deref(),
                    timeouts,
                )
                .await;
                if let Some(ProbeFailure::EchRejected {
                    retry_configs: Some(retry),
                }) = outcome.failure.clone()
                {
                    let list = rustls::pki_types::EchConfigListBytes::from(retry);
                    dns_ref.override_ech_config(PROBE_INNER_SNI, list.clone());
                    outcome = probe_cloudflare_ip(
                        cand.ip,
                        PROBE_INNER_SNI,
                        Some(&list),
                        timeouts,
                    )
                    .await;
                }
                Some((cand, outcome))
            });
        }

        let mut passes: Vec<(Candidate, ProbeOutcome)> = Vec::new();
        let race_deadline = Instant::now() + Duration::from_millis(SELECT_RACE_TOTAL_MS);
        let mut convergence_deadline: Option<Instant> = None;

        loop {
            let next_deadline = convergence_deadline.map_or(race_deadline, |c| c.min(race_deadline));
            let remaining = next_deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                break;
            }
            match tokio::time::timeout(remaining, set.join_next()).await {
                Ok(Some(Ok(Some((cand, outcome))))) => {
                    if outcome.ok {
                        let matches_pref = cand.ip.is_ipv6() == prefer_v6;
                        if passes.is_empty() {
                            let grace = if matches_pref {
                                Duration::from_millis(SELECT_GRACE_MS)
                            } else {
                                Duration::from_millis(SELECT_FAMILY_GRACE_MS)
                            };
                            convergence_deadline = Some(Instant::now() + grace);
                        } else if matches_pref {
                            let shorter = Instant::now() + Duration::from_millis(SELECT_GRACE_MS);
                            convergence_deadline = Some(
                                convergence_deadline.map_or(shorter, |cur| cur.min(shorter)),
                            );
                        }
                        passes.push((cand, outcome));
                        if passes.len() >= SELECT_MAX_PASSES {
                            break;
                        }
                    }
                }
                Ok(Some(_)) => {}
                Ok(None) | Err(_) => break,
            }
        }
        set.abort_all();
        passes
    }
}

async fn race_public_ip_doh_host(
    client: &wreq::Client,
    domain: &str,
    ip_family: IpFamilyPreference,
) -> Option<Vec<IpAddr>> {
    let mut set = JoinSet::new();
    let rtypes: &[RecordType] = match ip_family {
        IpFamilyPreference::PreferV4 => &[RecordType::A],
        IpFamilyPreference::PreferV6 => &[RecordType::AAAA, RecordType::A],
        IpFamilyPreference::Auto => &[RecordType::A, RecordType::AAAA],
    };
    for &endpoint in PUBLIC_IP_DOH_URLS {
        for &rtype in rtypes {
            let c = client.clone();
            let d = domain.to_string();
            set.spawn(async move { query_ips_via_ip_doh(&c, endpoint, &d, rtype).await });
        }
    }

    let deadline = Instant::now() + Duration::from_millis(2800);
    let mut collected = Vec::new();
    while let Ok(Some(res)) =
        tokio::time::timeout_at(tokio::time::Instant::from_std(deadline), set.join_next()).await
    {
        if let Ok(Ok(ips)) = res
            && !ips.is_empty()
        {
            for ip in ips {
                if !collected.contains(&ip) {
                    collected.push(ip);
                }
            }
            if collected.len() >= 4 {
                break;
            }
        }
    }
    set.abort_all();
    (!collected.is_empty()).then_some(collected)
}

fn select_winner_from_passes(
    mut passes: Vec<(Candidate, ProbeOutcome)>,
    prefer_v6: bool,
    tolerant: bool,
) -> ((Candidate, ProbeOutcome), Vec<(Candidate, ProbeOutcome)>) {
    passes.sort_by_key(|(c, o)| (!c.is_custom, o.latency));

    // 自定义节点中只要有通过者，始终最先选用其中最快者
    if passes[0].0.is_custom {
        let winner = passes.remove(0);
        return (winner, passes);
    }

    if !prefer_v6 {
        let winner = passes.remove(0);
        return (winner, passes);
    }

    let best_v6_idx = passes.iter().position(|(c, _)| c.ip.is_ipv6());
    let best_v4_idx = passes.iter().position(|(c, _)| c.ip.is_ipv4());
    let chosen_idx = match (best_v6_idx, best_v4_idx) {
        (Some(v6), Some(v4)) if tolerant => {
            let v6_ms = passes[v6].1.latency.as_millis() as u64;
            let v4_ms = passes[v4].1.latency.as_millis() as u64;
            if v6_ms <= v4_ms.saturating_mul(2).saturating_add(V6_TOLERANCE_MIN_MS) {
                v6
            } else {
                v4
            }
        }
        (Some(v6), _) => v6,
        (None, Some(v4)) => v4,
        (None, None) => 0,
    };

    let winner = passes.remove(chosen_idx);
    (winner, passes)
}

#[cfg(test)]
mod tests {
    use linuxdo_core::settings::DohServerConfig;

    use super::*;

    #[test]
    fn covered_host_matching_respects_label_boundaries_and_custom_domains() {
        let policy = EchDnsPolicyConfig {
            enabled: true,
            custom_domains: vec!["my-cf.example".to_string()],
        };
        assert!(is_cf_covered_host("linux.do", &policy));
        assert!(is_cf_covered_host("cdn.linux.do.", &policy));
        assert!(is_cf_covered_host("idcflare.com", &policy));
        assert!(is_cf_covered_host("cdn3.ldstatic.com", &policy));
        assert!(is_cf_covered_host("sub.my-cf.example", &policy));
        assert!(!is_cf_covered_host("notlinux.do", &policy));
        assert!(!is_cf_covered_host("challenges.cloudflare.com", &policy));
        assert!(!is_cf_covered_host("104.21.1.2", &policy));
    }

    #[test]
    fn selector_loads_persisted_winner_handles_failover_and_prefers_custom_nodes() {
        let root = std::env::temp_dir().join(format!(
            "linuxdo_selector_test_{}_{}",
            std::process::id(),
            now_unix()
        ));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        let state_path = root.join("doh_select_state.json");
        let persisted = PersistedSelectState {
            winner_ip: Some("104.21.10.20".to_string()),
            winner_latency_ms: Some(42),
            winner_source: Some("粘性缓存".to_string()),
            backup_ips: vec!["172.67.20.30".to_string()],
            updated_unix: now_unix(),
        };
        fs::write(&state_path, serde_json::to_string(&persisted).unwrap()).unwrap();

        let dns = Arc::new(
            DohResolver::new(
                &DohServerConfig {
                    name: "DNSPod".to_string(),
                    url: "https://doh.pub/dns-query".to_string(),
                    bootstrap_ips: vec!["1.12.12.12".to_string()],
                },
                None,
                IpFamilyPreference::Auto,
                EchDnsPolicyConfig::default(),
            )
            .unwrap(),
        );

        let selector = Selector::new(
            dns,
            true,
            vec!["104.22.1.2".to_string()],
            IpFamilyPreference::Auto,
            EchDnsPolicyConfig::default(),
            Some(state_path),
            None,
        );
        let covered = selector.lookup_covered_ips("linux.do");
        assert_eq!(
            covered,
            vec![
                "104.21.10.20".parse::<IpAddr>().unwrap(),
                "172.67.20.30".parse::<IpAddr>().unwrap()
            ]
        );

        // 连续 2 次失败不切备，第 3 次失败立即切到备用节点 172.67.20.30
        let w_ip: IpAddr = "104.21.10.20".parse().unwrap();
        selector.record_outcome(w_ip, false);
        selector.record_outcome(w_ip, false);
        assert_eq!(selector.status().winner_ip, Some(w_ip));

        // 测试自定义节点优先规则与 IPv6 自动让步策略
        let mk_cand = |ip: &str, is_custom: bool| Candidate {
            ip: ip.parse().unwrap(),
            source: "test",
            is_custom,
        };
        let mk_out = |ip: &str, ms: u64| ProbeOutcome {
            ip: ip.parse().unwrap(),
            latency: Duration::from_millis(ms),
            ok: true,
            failure: None,
            ech_accepted: true,
        };
        let passes = vec![
            (mk_cand("172.67.1.1", false), mk_out("172.67.1.1", 30)),
            (mk_cand("104.21.2.2", true), mk_out("104.21.2.2", 120)),
        ];
        let (winner, _) = select_winner_from_passes(passes, true, true);
        assert_eq!(winner.0.ip, "104.21.2.2".parse::<IpAddr>().unwrap());

        let v6_slow_passes = vec![
            (mk_cand("172.67.1.1", false), mk_out("172.67.1.1", 40)),
            (mk_cand("2606:4700::1", false), mk_out("2606:4700::1", 500)),
        ];
        let (winner2, _) = select_winner_from_passes(v6_slow_passes, true, true);
        assert_eq!(winner2.0.ip, "172.67.1.1".parse::<IpAddr>().unwrap());

        let _ = fs::remove_dir_all(&root);
    }
}
