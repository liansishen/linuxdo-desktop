//! 全局异步请求并发与滑动窗口速率限制调度器（支持按目标作用域隔离与冷却准入统一管控）。

use std::{
    cmp::Ordering,
    collections::{BinaryHeap, HashMap, HashSet, VecDeque},
    fmt,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering as AtomicOrdering},
    },
    time::{Duration, Instant},
};

use chrono::{SecondsFormat, Utc};
use tokio::sync::oneshot;
use tracing::debug;

use crate::error::DiscourseError;

/// 默认最大并发请求数（对应 CFluxDo 均衡预设）。
pub const DEFAULT_MAX_CONCURRENT: u32 = 3;
/// 默认滑动窗口内最大请求数（对应 CFluxDo 均衡预设）。
pub const DEFAULT_MAX_PER_WINDOW: u32 = 6;
/// 默认滑动窗口时长（秒）。
pub const DEFAULT_WINDOW_SECONDS: u32 = 3;
/// 权威独立 CDN 媒体作用域默认并发上限（支持 HTTP/2 多路复用快速加载头像与静态图片）。
pub const DEFAULT_CDN_MEDIA_MAX_CONCURRENT: u32 = 8;
/// 权威独立 CDN 媒体作用域的默认窗口请求上限（配合 3 秒滑窗约 16 req/s）。
pub const DEFAULT_CDN_MEDIA_MAX_PER_WINDOW: u32 = 48;
/// 权威独立 CDN 媒体作用域默认滑动窗口时长（秒）。
pub const DEFAULT_CDN_MEDIA_WINDOW_SECONDS: u32 = 3;
/// 命中 429 真限流且无 Retry-After 时的默认退避时长（秒）。
const DEFAULT_RATE_LIMIT_BACKOFF_SECS: u64 = 15;
/// 服务端显式返回 `Retry-After` 时的最高安全护栏（秒），防止异常头溢出。
pub const MAX_RETRY_AFTER_SECS: u64 = 3600;
/// Cloudflare 挑战型 429（速率限制规则质询）分级冷却档位（秒）。
const CF_RATE_CHALLENGE_STEPS_SECS: [u64; 4] = [60, 90, 180, 300];
/// 挑战型 429 连续无撞击后重置阶梯档位的时间窗（秒）。
const CF_RATE_STREAK_RESET_SECS: u64 = 600;
/// 挑战型 429 冷却结束后，受影响作用域维持低速恢复期的时长（秒）。
const CF_RATE_RECOVERY_SECS: u64 = 20;
/// 普通 429 退避结束后，受影响作用域维持低速恢复期的时长（秒）。
const NORMAL_RATE_RECOVERY_SECS: u64 = 15;

/// 请求调度作用域：主站 API 与直连资源归 `Main`，同源公开头像归 `MainAvatar` 独立桶（与 `Main` 共享风控冷却），其余生态子站与独立主机按 host 分桶隔离。
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum RateLimitScope {
    /// 当前社区主站（主站 API、直连主站媒体与同源 MessageBus 共享）。
    Main,
    /// 当前社区主站同源公开头像（独立 8/24 并发滑动窗口，并与 `Main` 共享过盾与 429 风控冷却）。
    MainAvatar,
    /// 独立目标主机作用域（按规范化小写 host 隔离，如 `credit.linux.do`、`ping.ldstatic.com`）。
    Host(String),
}

/// 判断给定 URL 路径是否属于公开可高并发的头像媒体路径（显式排除任何受保护/私密上传路径）。
pub fn is_avatar_media_path(url: &str) -> bool {
    let trimmed = url.trim();
    if trimmed.is_empty() {
        return false;
    }
    let lower_path = url::Url::parse(trimmed)
        .ok()
        .map(|u| u.path().to_ascii_lowercase())
        .unwrap_or_else(|| {
            trimmed
                .split(['?', '#'])
                .next()
                .unwrap_or(trimmed)
                .to_ascii_lowercase()
        });
    if lower_path.contains("/uploads/secure-uploads/")
        || lower_path.contains("/secure-media-uploads/")
        || lower_path.contains("/secure-uploads/")
    {
        return false;
    }
    lower_path.contains("/user_avatar/")
        || lower_path.contains("/letter_avatar_proxy/")
        || lower_path.contains("/letter_avatar/")
        || lower_path.contains("/external_avatar/")
}

impl RateLimitScope {
    /// 根据请求 URL 与主站 `base_url` 归类目标限流作用域。
    pub fn from_url(target_url: &str, main_base_url: &str) -> Self {
        let Some(target_host) = normalize_scope_host(target_url) else {
            return Self::Main;
        };
        let Some(main_host) = normalize_scope_host(main_base_url) else {
            return Self::Main;
        };
        if target_host == main_host {
            if is_avatar_media_path(target_url) {
                Self::MainAvatar
            } else {
                Self::Main
            }
        } else {
            Self::Host(target_host)
        }
    }

    /// 返回用于日志观测的规范化作用域名称。
    pub fn label(&self) -> &str {
        match self {
            Self::Main => "main",
            Self::MainAvatar => "main-avatar",
            Self::Host(host) => host.as_str(),
        }
    }
}

impl fmt::Display for RateLimitScope {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.label())
    }
}

/// 统一域名拒止与限流作用域的规范化主机名（小写、去尾点、统一 IPv6 方括号包裹）。
pub fn canonical_host_for_deny_and_scope(raw_host: &str) -> String {
    let trimmed = raw_host.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    let clean_ipv6 = trimmed
        .strip_prefix('[')
        .and_then(|s| s.strip_suffix(']'))
        .unwrap_or(trimmed);
    let no_dot = clean_ipv6.trim_end_matches('.');
    if let Ok(ip) = no_dot.parse::<std::net::IpAddr>() {
        match ip {
            std::net::IpAddr::V6(v6) => format!("[{v6}]"),
            std::net::IpAddr::V4(v4) => v4.to_string(),
        }
    } else {
        no_dot.to_ascii_lowercase()
    }
}

fn normalize_scope_host(raw_url: &str) -> Option<String> {
    url::Url::parse(raw_url.trim())
        .ok()
        .and_then(|u| {
            u.host_str()
                .map(canonical_host_for_deny_and_scope)
        })
        .filter(|h| !h.is_empty())
}

fn ceil_remaining_secs(until: Instant, now: Instant) -> u64 {
    let dur = until.saturating_duration_since(now);
    let secs = dur.as_secs().saturating_add(u64::from(dur.subsec_nanos() > 0));
    secs.max(1)
}

fn recovery_spacing(remaining: Duration) -> Duration {
    if remaining > Duration::from_secs(12) {
        Duration::from_millis(1200)
    } else if remaining > Duration::from_secs(6) {
        Duration::from_millis(1000)
    } else {
        Duration::from_millis(400)
    }
}

/// 请求调度参数配置（支持用户热更新）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RateLimitConfig {
    pub max_concurrent: u32,
    pub max_per_window: u32,
    pub window_seconds: u32,
}

impl Default for RateLimitConfig {
    fn default() -> Self {
        Self {
            max_concurrent: DEFAULT_MAX_CONCURRENT,
            max_per_window: DEFAULT_MAX_PER_WINDOW,
            window_seconds: DEFAULT_WINDOW_SECONDS,
        }
    }
}

impl RateLimitConfig {
    /// 权威独立 CDN 媒体作用域的默认高吞吐限流配置。
    pub const fn cdn_media_default() -> Self {
        Self {
            max_concurrent: DEFAULT_CDN_MEDIA_MAX_CONCURRENT,
            max_per_window: DEFAULT_CDN_MEDIA_MAX_PER_WINDOW,
            window_seconds: DEFAULT_CDN_MEDIA_WINDOW_SECONDS,
        }
    }

    /// 按安全上下界规范化参数（1..=10 并发，2..=30 次/窗口，1..=10 秒窗口）。
    pub fn normalized(self) -> Self {
        Self {
            max_concurrent: self.max_concurrent.clamp(1, 10),
            max_per_window: self.max_per_window.clamp(2, 30),
            window_seconds: self.window_seconds.clamp(1, 10),
        }
    }
}

/// 请求调度优先级（数值越小优先级越高）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum RequestPriority {
    /// 用户主动写操作（发帖、回复、点赞、收藏、举报等）。
    High = 0,
    /// 普通可读数据请求（列表、详情、通知、搜索、个人资料等）。
    Normal = 1,
    /// 后台静默请求（阅读进度上报、自动保存草稿、后台轮询等）。
    Low = 2,
}

struct Waiter {
    priority: RequestPriority,
    seq: u64,
    enqueued_at: Instant,
    recovery_cleared: bool,
    tx: oneshot::Sender<Result<SchedulerPermit, DiscourseError>>,
}

impl PartialEq for Waiter {
    fn eq(&self, other: &Self) -> bool {
        self.priority == other.priority && self.seq == other.seq
    }
}

impl Eq for Waiter {}

impl PartialOrd for Waiter {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for Waiter {
    fn cmp(&self, other: &Self) -> Ordering {
        // BinaryHeap 为大顶堆，反转比较使高优先级(较小 enum 值)与较小 seq 先出队
        other
            .priority
            .cmp(&self.priority)
            .then_with(|| other.seq.cmp(&self.seq))
    }
}

#[derive(Default)]
struct ScopeState {
    running: usize,
    seq: u64,
    timestamps: VecDeque<Instant>,
    waiters: BinaryHeap<Waiter>,
    bg_backoff_until: Option<Instant>,
    bg_backoff_has_retry_after: bool,
    cf_rate_streak: u32,
    cf_rate_last_at: Option<Instant>,
    cf_rate_until: Option<Instant>,
    cf_rate_recovery_until: Option<Instant>,
    next_recovery_slot: Option<Instant>,
    next_wake_gen: u64,
    next_wake_at: Option<Instant>,
}

struct SchedulerInner {
    config: RateLimitConfig,
    scopes: HashMap<RateLimitScope, ScopeState>,
    cdn_media_hosts: HashSet<String>,
    reset_epoch: u64,
    physical_running_by_host: HashMap<String, usize>,
}

/// 逐跳 HTTP 请求持有的物理 Host 占槽守卫（在该跳终态正文消费分类完毕，或 3xx 应用层显式放弃正文并 `drop(resp)` 后释放）。
pub struct PhysicalHostSlotGuard {
    scheduler: Arc<RequestScheduler>,
    canonical_host: String,
    armed: bool,
}

impl PhysicalHostSlotGuard {
    pub fn canonical_host(&self) -> &str {
        &self.canonical_host
    }
}

impl Drop for PhysicalHostSlotGuard {
    fn drop(&mut self) {
        if self.armed && !self.canonical_host.is_empty() {
            let mut guard = self.scheduler.inner.lock().expect("调度器锁被污染");
            if let Some(count) = guard.physical_running_by_host.get_mut(&self.canonical_host) {
                *count = count.saturating_sub(1);
                if *count == 0 {
                    guard.physical_running_by_host.remove(&self.canonical_host);
                }
            }
        }
    }
}

enum Admission {
    Allow,
    RecoveryDelay {
        wait: Duration,
        slot: Instant,
        spacing: Duration,
    },
    Reject(DiscourseError),
}

/// 并发槽位守护凭证（Drop 时自动归还所属作用域槽位并触发后续调度，具备 Cancel-Safety）。
pub struct SchedulerPermit {
    scheduler: Arc<RequestScheduler>,
    scope: RateLimitScope,
    waited: Duration,
    granted_at_unix_ms: i64,
    armed: bool,
}

impl SchedulerPermit {
    /// 该许可所属的目标限流作用域。
    pub fn scope(&self) -> &RateLimitScope {
        &self.scope
    }

    /// 申请该许可的实际排队/等待耗时（毫秒）。
    pub fn wait_ms(&self) -> u64 {
        self.waited.as_millis() as u64
    }

    /// 发放许可时的 UTC Unix 毫秒时间戳。
    pub fn granted_at_unix_ms(&self) -> i64 {
        self.granted_at_unix_ms
    }
}

impl Drop for SchedulerPermit {
    fn drop(&mut self) {
        if self.armed {
            self.scheduler.release(&self.scope);
        }
    }
}

/// 按目标作用域隔离的优先级 + 滑动窗口速率限制调度器。
pub struct RequestScheduler {
    inner: Mutex<SchedulerInner>,
    cf_verifying: AtomicBool,
}

impl RequestScheduler {
    /// 创建使用指定配置的调度器实例。
    pub fn new(config: RateLimitConfig) -> Arc<Self> {
        let mut scopes = HashMap::new();
        scopes.insert(RateLimitScope::Main, ScopeState::default());
        Arc::new(Self {
            inner: Mutex::new(SchedulerInner {
                config: config.normalized(),
                scopes,
                cdn_media_hosts: HashSet::new(),
                reset_epoch: 1,
                physical_running_by_host: HashMap::new(),
            }),
            cf_verifying: AtomicBool::new(false),
        })
    }

    /// 返回当前切站重置代次，供在途请求做“同门切站原子发布”校验，防止旧站滞后 429 污染新站。
    pub fn reset_epoch(&self) -> u64 {
        self.inner.lock().expect("调度器锁被污染").reset_epoch
    }

    /// 为单个 HTTP 跳次登记物理 Host 占槽（独立于 `record_direct_request_for_scope` 时间窗计数）。
    pub fn enter_physical_host_slot(self: &Arc<Self>, raw_host: &str) -> PhysicalHostSlotGuard {
        let canonical_host = canonical_host_for_deny_and_scope(raw_host);
        if !canonical_host.is_empty() {
            let mut guard = self.inner.lock().expect("调度器锁被污染");
            *guard
                .physical_running_by_host
                .entry(canonical_host.clone())
                .or_insert(0) += 1;
        }
        PhysicalHostSlotGuard {
            scheduler: Arc::clone(self),
            canonical_host,
            armed: true,
        }
    }

    /// 查询指定规范化主机的当前物理在途请求数。
    pub fn physical_running_count_for_host(&self, raw_host: &str) -> usize {
        let canonical = canonical_host_for_deny_and_scope(raw_host);
        self.inner
            .lock()
            .expect("调度器锁被污染")
            .physical_running_by_host
            .get(&canonical)
            .copied()
            .unwrap_or(0)
    }

    /// 热更新调度参数，若额度放宽则立即尝试唤醒各作用域等待请求。
    pub fn update_config(self: &Arc<Self>, config: RateLimitConfig) {
        let scopes: Vec<RateLimitScope> = {
            let mut guard = self.inner.lock().expect("调度器锁被污染");
            guard.config = config.normalized();
            for state in guard.scopes.values_mut() {
                state.next_wake_at = None;
                state.next_wake_gen = state.next_wake_gen.wrapping_add(1);
            }
            guard.scopes.keys().cloned().collect()
        };
        for scope in scopes {
            self.pump_scope(&scope);
        }
    }

    /// 返回当前生效的规范化限流配置。
    pub fn config(&self) -> RateLimitConfig {
        self.inner.lock().expect("调度器锁被污染").config
    }

    fn effective_config_locked(inner: &SchedulerInner, scope: &RateLimitScope) -> RateLimitConfig {
        match scope {
            RateLimitScope::MainAvatar => RateLimitConfig::cdn_media_default(),
            RateLimitScope::Host(host) if inner.cdn_media_hosts.contains(host) => {
                RateLimitConfig::cdn_media_default()
            }
            _ => inner.config,
        }
    }

    fn cooldown_scope(scope: &RateLimitScope) -> &RateLimitScope {
        match scope {
            RateLimitScope::MainAvatar => &RateLimitScope::Main,
            other => other,
        }
    }

    /// 返回指定作用域当前实际生效的限流配置（权威非主站 CDN 域适用独立媒体档位）。
    pub fn effective_config_for_scope(&self, scope: &RateLimitScope) -> RateLimitConfig {
        let guard = self.inner.lock().expect("调度器锁被污染");
        Self::effective_config_locked(&guard, scope)
    }

    /// 注册权威非主站静态 CDN 主机集合，并立即唤醒对应已排队作用域按新限流档位调度。
    pub fn set_cdn_media_hosts<I, S>(self: &Arc<Self>, hosts: I)
    where
        I: IntoIterator<Item = S>,
        S: AsRef<str>,
    {
        let next_set: HashSet<String> = hosts
            .into_iter()
            .map(|h| canonical_host_for_deny_and_scope(h.as_ref()))
            .filter(|h| !h.is_empty())
            .collect();
        let scopes_to_pump: Vec<RateLimitScope> = {
            let mut guard = self.inner.lock().expect("调度器锁被污染");
            if guard.cdn_media_hosts == next_set {
                return;
            }
            guard.cdn_media_hosts = next_set;
            guard
                .scopes
                .keys()
                .filter(|s| matches!(s, RateLimitScope::Host(_)))
                .cloned()
                .collect()
        };
        for scope in scopes_to_pump {
            self.pump_scope(&scope);
        }
    }

    /// 标记是否处于 Cloudflare 验证中（期间暂停主站与同源头像低优先级后台请求并清退排队中的 `Low`）。
    pub fn set_cf_verifying(&self, verifying: bool) {
        self.cf_verifying.store(verifying, AtomicOrdering::Release);
        if verifying {
            let now = Instant::now();
            let mut guard = self.inner.lock().expect("调度器锁被污染");
            Self::drain_rejected_waiters_for_scope_locked(&mut guard, &RateLimitScope::Main, true, now);
            Self::drain_rejected_waiters_for_scope_locked(
                &mut guard,
                &RateLimitScope::MainAvatar,
                true,
                now,
            );
        }
    }

    /// 查询当前是否正处于 Cloudflare 验证中。
    pub fn is_cf_verifying(&self) -> bool {
        self.cf_verifying.load(AtomicOrdering::Acquire)
    }

    fn scope_cf_verifying(&self, scope: &RateLimitScope) -> bool {
        matches!(scope, RateLimitScope::Main | RateLimitScope::MainAvatar)
            && self.cf_verifying.load(AtomicOrdering::Acquire)
    }

    /// 查询主站作用域当前是否处于过盾验证或 429 限流冷却期内。
    pub fn is_cf_or_rate_limited(&self) -> bool {
        self.is_cf_or_rate_limited_for_scope(&RateLimitScope::Main)
    }

    /// 查询指定作用域当前是否处于（主站过盾验证或）429 限流冷却期内。
    pub fn is_cf_or_rate_limited_for_scope(&self, scope: &RateLimitScope) -> bool {
        if self.scope_cf_verifying(scope) {
            return true;
        }
        let now = Instant::now();
        let mut guard = self.inner.lock().expect("调度器锁被污染");
        let Some(state) = guard.scopes.get_mut(Self::cooldown_scope(scope)) else {
            return false;
        };
        Self::cleanup_expired_locked(state, now);
        state.cf_rate_until.is_some() || state.bg_backoff_until.is_some()
    }

    /// 切换社区站点时清空所有作用域的冷却、退避与验证阻塞状态，并推进 `reset_epoch` 拦截在途滞后 429。
    pub fn reset_rate_limit_state(&self) {
        self.cf_verifying.store(false, AtomicOrdering::Release);
        let mut guard = self.inner.lock().expect("调度器锁被污染");
        guard.reset_epoch = guard.reset_epoch.saturating_add(1);
        guard.cdn_media_hosts.clear();
        for state in guard.scopes.values_mut() {
            state.bg_backoff_until = None;
            state.bg_backoff_has_retry_after = false;
            state.cf_rate_streak = 0;
            state.cf_rate_last_at = None;
            state.cf_rate_until = None;
            state.cf_rate_recovery_until = None;
            state.next_recovery_slot = None;
            state.timestamps.clear();
            state.next_wake_at = None;
            state.next_wake_gen = state.next_wake_gen.wrapping_add(1);
        }
    }

    /// 清除指定作用域的 Cloudflare 429 与普通 429 冷却状态并唤醒等待队列（不推进 `reset_epoch`、不清空 `cdn_media_hosts`、不影响其他独立作用域）。
    pub fn clear_cf_rate_challenge_cooldown_for_scope(
        self: &Arc<Self>,
        scope: &RateLimitScope,
    ) {
        let cd_scope = Self::cooldown_scope(scope).clone();
        let touched = {
            let mut guard = self.inner.lock().expect("调度器锁被污染");
            if let Some(state) = guard.scopes.get_mut(&cd_scope) {
                state.cf_rate_until = None;
                state.bg_backoff_until = None;
                state.bg_backoff_has_retry_after = false;
                state.cf_rate_streak = 0;
                state.cf_rate_last_at = None;
                state.cf_rate_recovery_until = None;
                state.next_recovery_slot = None;
                state.next_wake_at = None;
                state.next_wake_gen = state.next_wake_gen.wrapping_add(1);
                true
            } else {
                false
            }
        };
        if touched {
            self.pump_scope(&cd_scope);
            if cd_scope == RateLimitScope::Main {
                self.pump_scope(&RateLimitScope::MainAvatar);
            }
        }
    }

    /// 记录一次主站 429 普通限流响应。
    pub fn report_rate_limited(&self, retry_after_secs: Option<u64>) {
        let _ = self.report_rate_limited_for_scope(&RateLimitScope::Main, retry_after_secs);
    }

    /// 记录一次指定作用域的 429 普通限流响应（仅在 `reset_epoch == expected_reset_epoch` 时生效）。
    pub fn report_rate_limited_for_scope_in_epoch(
        &self,
        scope: &RateLimitScope,
        retry_after_secs: Option<u64>,
        expected_reset_epoch: u64,
    ) -> Option<Duration> {
        self.report_rate_limited_for_scope_inner(scope, retry_after_secs, Some(expected_reset_epoch))
    }

    /// 记录一次指定作用域的 429 普通限流响应，延长（或开启）对应冷却窗并同步清退受阻排队请求。
    pub fn report_rate_limited_for_scope(
        &self,
        scope: &RateLimitScope,
        retry_after_secs: Option<u64>,
    ) -> Duration {
        self.report_rate_limited_for_scope_inner(scope, retry_after_secs, None)
            .unwrap_or(Duration::ZERO)
    }

    fn report_rate_limited_for_scope_inner(
        &self,
        scope: &RateLimitScope,
        retry_after_secs: Option<u64>,
        expected_reset_epoch: Option<u64>,
    ) -> Option<Duration> {
        let now = Instant::now();
        let has_server_retry_after = retry_after_secs.is_some();
        let secs = retry_after_secs
            .unwrap_or(DEFAULT_RATE_LIMIT_BACKOFF_SECS)
            .clamp(1, MAX_RETRY_AFTER_SECS);
        let candidate_until = now + Duration::from_secs(secs);
        let cd_scope = Self::cooldown_scope(scope).clone();
        let cf_verifying = self.scope_cf_verifying(&cd_scope);

        let mut guard = self.inner.lock().expect("调度器锁被污染");
        if expected_reset_epoch.is_some_and(|exp| guard.reset_epoch != exp) {
            return None;
        }
        let wait_dur = {
            let state = guard.scopes.entry(cd_scope.clone()).or_default();
            Self::cleanup_expired_locked(state, now);

            let mut effective_until = candidate_until;
            if let Some(prev) = state.bg_backoff_until {
                if candidate_until > prev {
                    state.bg_backoff_until = Some(candidate_until);
                } else {
                    effective_until = prev;
                }
                if has_server_retry_after {
                    state.bg_backoff_has_retry_after = true;
                }
            } else {
                state.bg_backoff_until = Some(candidate_until);
                state.bg_backoff_has_retry_after = has_server_retry_after;
            }

            if let Some(cf_until) = state.cf_rate_until
                && cf_until > effective_until
            {
                effective_until = cf_until;
            }

            let rec_until = effective_until + Duration::from_secs(NORMAL_RATE_RECOVERY_SECS);
            if state
                .cf_rate_recovery_until
                .is_none_or(|prev| rec_until > prev)
            {
                state.cf_rate_recovery_until = Some(rec_until);
                state.next_recovery_slot = None;
            }

            effective_until.saturating_duration_since(now)
        };

        Self::drain_rejected_waiters_for_scope_locked(&mut guard, &cd_scope, cf_verifying, now);
        if cd_scope == RateLimitScope::Main {
            let avatar_cf = self.scope_cf_verifying(&RateLimitScope::MainAvatar);
            Self::drain_rejected_waiters_for_scope_locked(
                &mut guard,
                &RateLimitScope::MainAvatar,
                avatar_cf,
                now,
            );
        }
        Some(wait_dur)
    }

    /// 记录一次主站 Cloudflare 挑战型 429（速率质询）。
    pub fn report_cf_rate_challenge(&self, retry_after_secs: Option<u64>) -> Duration {
        self.report_cf_rate_challenge_for_scope(&RateLimitScope::Main, retry_after_secs)
    }

    /// 记录一次指定作用域 Cloudflare 挑战型 429（仅在 `reset_epoch == expected_reset_epoch` 时生效）。
    pub fn report_cf_rate_challenge_for_scope_in_epoch(
        &self,
        scope: &RateLimitScope,
        retry_after_secs: Option<u64>,
        expected_reset_epoch: u64,
    ) -> Option<Duration> {
        self.report_cf_rate_challenge_for_scope_inner(
            scope,
            retry_after_secs,
            Some(expected_reset_epoch),
        )
    }

    /// 记录一次指定作用域 Cloudflare 挑战型 429：进入分级冷却并同步清退等待队列。
    ///
    /// 若当前已在活跃冷却窗口内：不递增 `cf_rate_streak`（不升档）；若服务端本次给出的等待
    /// 截止时间晚于当前 `until`，则延长同一冷却窗口 `until` 并顺延 `recovery_until`。
    pub fn report_cf_rate_challenge_for_scope(
        &self,
        scope: &RateLimitScope,
        retry_after_secs: Option<u64>,
    ) -> Duration {
        self.report_cf_rate_challenge_for_scope_inner(scope, retry_after_secs, None)
            .unwrap_or(Duration::ZERO)
    }

    fn report_cf_rate_challenge_for_scope_inner(
        &self,
        scope: &RateLimitScope,
        retry_after_secs: Option<u64>,
        expected_reset_epoch: Option<u64>,
    ) -> Option<Duration> {
        let now = Instant::now();
        let server_secs = retry_after_secs.map(|s| s.clamp(1, MAX_RETRY_AFTER_SECS));
        let cd_scope = Self::cooldown_scope(scope).clone();
        let cf_verifying = self.scope_cf_verifying(&cd_scope);

        let mut guard = self.inner.lock().expect("调度器锁被污染");
        if expected_reset_epoch.is_some_and(|exp| guard.reset_epoch != exp) {
            return None;
        }
        let wait_dur = {
            let state = guard.scopes.entry(cd_scope.clone()).or_default();
            Self::cleanup_expired_locked(state, now);

            if let Some(cur_until) = state.cf_rate_until {
                let mut final_until = cur_until;
                if let Some(secs) = server_secs {
                    let candidate_until = now + Duration::from_secs(secs);
                    if candidate_until > cur_until {
                        final_until = candidate_until;
                        state.cf_rate_until = Some(candidate_until);
                        state.cf_rate_recovery_until =
                            Some(candidate_until + Duration::from_secs(CF_RATE_RECOVERY_SECS));
                        state.next_recovery_slot = None;
                        state.cf_rate_last_at = Some(now);
                        if state
                            .bg_backoff_until
                            .is_none_or(|prev| candidate_until > prev)
                        {
                            state.bg_backoff_until = Some(candidate_until);
                        }
                    }
                }
                final_until.saturating_duration_since(now)
            } else {
                if state.cf_rate_last_at.is_some_and(|last| {
                    now.saturating_duration_since(last).as_secs() >= CF_RATE_STREAK_RESET_SECS
                }) {
                    state.cf_rate_streak = 0;
                }

                let idx = (state.cf_rate_streak as usize).min(CF_RATE_CHALLENGE_STEPS_SECS.len() - 1);
                let base = CF_RATE_CHALLENGE_STEPS_SECS[idx];
                let secs = match server_secs {
                    Some(s) => s.max(base).min(MAX_RETRY_AFTER_SECS),
                    None => base,
                };
                let wait = Duration::from_secs(secs);
                let until = now + wait;

                state.cf_rate_streak = state.cf_rate_streak.saturating_add(1);
                state.cf_rate_last_at = Some(now);
                state.cf_rate_until = Some(until);
                state.cf_rate_recovery_until =
                    Some(until + Duration::from_secs(CF_RATE_RECOVERY_SECS));
                state.next_recovery_slot = None;
                if state.bg_backoff_until.is_none_or(|prev| until > prev) {
                    state.bg_backoff_until = Some(until);
                }
                wait
            }
        };

        Self::drain_rejected_waiters_for_scope_locked(&mut guard, &cd_scope, cf_verifying, now);
        if cd_scope == RateLimitScope::Main {
            let avatar_cf = self.scope_cf_verifying(&RateLimitScope::MainAvatar);
            Self::drain_rejected_waiters_for_scope_locked(
                &mut guard,
                &RateLimitScope::MainAvatar,
                avatar_cf,
                now,
            );
        }
        Some(wait_dur)
    }

    #[cfg(test)]
    pub(crate) fn force_enter_recovery_for_test(
        &self,
        scope: &RateLimitScope,
        recovery_secs: u64,
    ) {
        let now = Instant::now();
        let expired = now - Duration::from_secs(1);
        let mut guard = self.inner.lock().expect("调度器锁被污染");
        let state = guard
            .scopes
            .entry(Self::cooldown_scope(scope).clone())
            .or_default();
        state.cf_rate_until = Some(expired);
        state.bg_backoff_until = Some(expired);
        state.bg_backoff_has_retry_after = false;
        state.cf_rate_recovery_until = Some(now + Duration::from_secs(recovery_secs));
        state.next_recovery_slot = None;
    }

    /// 返回主站当前挑战型 429 剩余冷却时长；无冷却或已过期则返回 `Duration::ZERO`。
    pub fn cf_rate_challenge_remaining(&self) -> Duration {
        self.cf_rate_challenge_remaining_for_scope(&RateLimitScope::Main)
    }

    /// 返回指定作用域当前挑战型 429 剩余冷却时长；无冷却或已过期则返回 `Duration::ZERO`。
    pub fn cf_rate_challenge_remaining_for_scope(&self, scope: &RateLimitScope) -> Duration {
        let now = Instant::now();
        let mut guard = self.inner.lock().expect("调度器锁被污染");
        let Some(state) = guard.scopes.get_mut(Self::cooldown_scope(scope)) else {
            return Duration::ZERO;
        };
        Self::cleanup_expired_locked(state, now);
        state
            .cf_rate_until
            .map_or(Duration::ZERO, |until| until.saturating_duration_since(now))
    }

    /// 返回指定作用域当前普通 HTTP 429 与挑战型 429 剩余冷却时长的最大值；无冷却则返回 `Duration::ZERO`。
    pub fn rate_limit_remaining_for_scope(&self, scope: &RateLimitScope) -> Duration {
        let now = Instant::now();
        let mut guard = self.inner.lock().expect("调度器锁被污染");
        let Some(state) = guard.scopes.get_mut(Self::cooldown_scope(scope)) else {
            return Duration::ZERO;
        };
        Self::cleanup_expired_locked(state, now);
        let cf_rem = state
            .cf_rate_until
            .map_or(Duration::ZERO, |u| u.saturating_duration_since(now));
        let bg_rem = state
            .bg_backoff_until
            .map_or(Duration::ZERO, |u| u.saturating_duration_since(now));
        cf_rem.max(bg_rem)
    }

    /// 记录一次未走调度队列的直发请求（主站作用域），使其计入共享滑动窗口预算。
    pub fn record_direct_request(&self) {
        self.record_direct_request_for_scope(&RateLimitScope::Main);
    }

    /// 记录一次指定作用域的直发请求，使其计入对应作用域滑动窗口预算。
    pub fn record_direct_request_for_scope(&self, scope: &RateLimitScope) {
        let now = Instant::now();
        let mut guard = self.inner.lock().expect("调度器锁被污染");
        let window_seconds = Self::effective_config_locked(&guard, scope).window_seconds;
        let state = guard.scopes.entry(scope.clone()).or_default();
        Self::evict_expired(state, window_seconds, now);
        state.timestamps.push_back(now);
    }

    /// 供直发路径（`refresh_csrf_token`、`redeem_otp`、媒体前置）在发包前统一检查目标作用域冷却准入。
    pub fn check_direct_admission_for_scope(
        &self,
        scope: &RateLimitScope,
        priority: RequestPriority,
    ) -> Result<(), DiscourseError> {
        let cf_verifying = self.scope_cf_verifying(scope);
        let now = Instant::now();
        let mut guard = self.inner.lock().expect("调度器锁被污染");
        match Self::inspect_admission_for_scope_locked(&mut guard, scope, cf_verifying, priority, true, now)
        {
            Admission::Reject(err) => Err(err),
            Admission::Allow | Admission::RecoveryDelay { .. } => Ok(()),
        }
    }

    /// 申请必须直连主站的媒体资源调度许可；在过盾、429 冷却或冷却后低速恢复期内直接让路拒绝。
    pub async fn acquire_media_permit(
        self: &Arc<Self>,
    ) -> Result<SchedulerPermit, DiscourseError> {
        self.acquire_media_permit_for_scope(RateLimitScope::Main)
            .await
    }

    /// 申请指定作用域媒体资源调度许可；在过盾、429 冷却或冷却后低速恢复期内直接让路拒绝。
    pub async fn acquire_media_permit_for_scope(
        self: &Arc<Self>,
        scope: RateLimitScope,
    ) -> Result<SchedulerPermit, DiscourseError> {
        self.acquire_media_permit_for_scope_with_priority(scope, RequestPriority::Low)
            .await
    }

    /// 按指定排队优先级申请指定作用域媒体资源调度许可（准入预检仍严格以 `Low` 让路保护过盾与冷却恢复）。
    pub async fn acquire_media_permit_for_scope_with_priority(
        self: &Arc<Self>,
        scope: RateLimitScope,
        priority: RequestPriority,
    ) -> Result<SchedulerPermit, DiscourseError> {
        let cf_verifying = self.scope_cf_verifying(&scope);
        {
            let now = Instant::now();
            let mut guard = self.inner.lock().expect("调度器锁被污染");
            match Self::inspect_admission_for_scope_locked(
                &mut guard,
                &scope,
                cf_verifying,
                RequestPriority::Low,
                false,
                now,
            ) {
                Admission::Reject(err) => return Err(err),
                Admission::RecoveryDelay { .. } => {
                    if let Some(cd_state) = guard.scopes.get(Self::cooldown_scope(&scope))
                        && let Some(rec_until) = cd_state.cf_rate_recovery_until
                    {
                        return Err(DiscourseError::RateLimited {
                            retry_after_secs: Some(ceil_remaining_secs(rec_until, now)),
                        });
                    }
                }
                Admission::Allow => {}
            }
        }
        self.acquire_for_scope(scope, priority).await
    }

    /// 请求并等待发放主站作用域调度许可。
    pub async fn acquire(
        self: &Arc<Self>,
        priority: RequestPriority,
    ) -> Result<SchedulerPermit, DiscourseError> {
        self.acquire_for_scope(RateLimitScope::Main, priority).await
    }

    /// 请求并等待发放指定作用域调度许可（冷却准入、恢复期节流与优先级排队统一执行）。
    pub async fn acquire_for_scope(
        self: &Arc<Self>,
        scope: RateLimitScope,
        priority: RequestPriority,
    ) -> Result<SchedulerPermit, DiscourseError> {
        enum AcquireStep {
            Permit(SchedulerPermit),
            Sleep(Duration),
            Queued(oneshot::Receiver<Result<SchedulerPermit, DiscourseError>>),
        }

        let started_at = Instant::now();
        let mut recovery_cleared = false;

        let rx = loop {
            let cf_verifying = self.scope_cf_verifying(&scope);
            let step = {
                let now = Instant::now();
                let mut guard = self.inner.lock().expect("调度器锁被污染");
                let config = Self::effective_config_locked(&guard, &scope);

                match Self::inspect_admission_for_scope_locked(
                    &mut guard,
                    &scope,
                    cf_verifying,
                    priority,
                    recovery_cleared,
                    now,
                ) {
                    Admission::Reject(err) => return Err(err),
                    Admission::RecoveryDelay {
                        wait,
                        slot,
                        spacing,
                    } => {
                        let cd_scope = Self::cooldown_scope(&scope).clone();
                        guard
                            .scopes
                            .entry(cd_scope)
                            .or_default()
                            .next_recovery_slot = Some(slot + spacing);
                        recovery_cleared = true;
                        if !wait.is_zero() {
                            AcquireStep::Sleep(wait)
                        } else {
                            let state = guard.scopes.entry(scope.clone()).or_default();
                            match Self::try_immediate_or_enqueue_locked(
                                self,
                                &scope,
                                state,
                                config,
                                priority,
                                started_at,
                                recovery_cleared,
                                now,
                            ) {
                                Ok(permit) => AcquireStep::Permit(permit),
                                Err(rx) => AcquireStep::Queued(rx),
                            }
                        }
                    }
                    Admission::Allow => {
                        let state = guard.scopes.entry(scope.clone()).or_default();
                        match Self::try_immediate_or_enqueue_locked(
                            self,
                            &scope,
                            state,
                            config,
                            priority,
                            started_at,
                            recovery_cleared,
                            now,
                        ) {
                            Ok(permit) => AcquireStep::Permit(permit),
                            Err(rx) => AcquireStep::Queued(rx),
                        }
                    }
                }
            };

            match step {
                AcquireStep::Permit(permit) => return Ok(permit),
                AcquireStep::Sleep(wait) => {
                    tokio::time::sleep(wait).await;
                }
                AcquireStep::Queued(rx) => break rx,
            }
        };

        self.pump_scope(&scope);

        match rx.await {
            Ok(result) => result,
            Err(_) => Err(DiscourseError::Network(
                "请求调度器已关闭或取消".to_string(),
            )),
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn try_immediate_or_enqueue_locked(
        sched: &Arc<Self>,
        scope: &RateLimitScope,
        state: &mut ScopeState,
        config: RateLimitConfig,
        priority: RequestPriority,
        started_at: Instant,
        recovery_cleared: bool,
        now: Instant,
    ) -> Result<SchedulerPermit, oneshot::Receiver<Result<SchedulerPermit, DiscourseError>>> {
        Self::evict_expired(state, config.window_seconds, now);
        let max_concurrent = config.max_concurrent as usize;
        let max_per_window = config.max_per_window as usize;

        if state.waiters.is_empty()
            && state.running < max_concurrent
            && state.timestamps.len() < max_per_window
        {
            state.running += 1;
            state.timestamps.push_back(now);
            let granted_at_utc = Utc::now();
            let waited = Instant::now().saturating_duration_since(started_at);
            let permit = SchedulerPermit {
                scheduler: Arc::clone(sched),
                scope: scope.clone(),
                waited,
                granted_at_unix_ms: granted_at_utc.timestamp_millis(),
                armed: true,
            };
            debug!(
                scope = %scope.label(),
                ?priority,
                permit_wait_ms = permit.wait_ms(),
                granted_at = %granted_at_utc.to_rfc3339_opts(SecondsFormat::Millis, true),
                "已立即发放请求调度许可"
            );
            return Ok(permit);
        }

        let (tx, rx) = oneshot::channel();
        let seq = state.seq;
        state.seq = state.seq.wrapping_add(1);
        state.waiters.push(Waiter {
            priority,
            seq,
            enqueued_at: started_at,
            recovery_cleared,
            tx,
        });
        Err(rx)
    }

    fn cleanup_expired_locked(state: &mut ScopeState, now: Instant) {
        if state.cf_rate_until.is_some_and(|until| now >= until) {
            state.cf_rate_until = None;
        }
        if state.bg_backoff_until.is_some_and(|until| now >= until) {
            state.bg_backoff_until = None;
            state.bg_backoff_has_retry_after = false;
        }
        if state
            .cf_rate_recovery_until
            .is_some_and(|until| now >= until)
        {
            state.cf_rate_recovery_until = None;
            state.next_recovery_slot = None;
        }
    }

    /// 统一准入判断逻辑（被立即放行、`pump` 出队放行、冷却清退及直发校验共同复用）。
    fn inspect_admission_locked(
        state: &mut ScopeState,
        cf_verifying: bool,
        priority: RequestPriority,
        recovery_cleared: bool,
        now: Instant,
    ) -> Admission {
        Self::cleanup_expired_locked(state, now);

        // 1. 挑战型 429 冷却期内：Low / Normal / High 全部拒绝
        if let Some(until) = state.cf_rate_until {
            return Admission::Reject(DiscourseError::RateLimited {
                retry_after_secs: Some(ceil_remaining_secs(until, now)),
            });
        }

        // 2. 普通 429 退避期内：Low / Normal 阻断；携带明确服务端 Retry-After 时 High 也阻断
        if let Some(until) = state.bg_backoff_until
            && (priority != RequestPriority::High || state.bg_backoff_has_retry_after)
        {
            return Admission::Reject(DiscourseError::RateLimited {
                retry_after_secs: Some(ceil_remaining_secs(until, now)),
            });
        }

        // 3. 主站过盾中：暂停 Low 后台流量
        if cf_verifying && priority == RequestPriority::Low {
            return Admission::Reject(DiscourseError::RateLimited {
                retry_after_secs: Some(5),
            });
        }

        // 4. 冷却结束后的低速恢复期：非 High 请求按逐步放开的节奏分配槽位
        if !recovery_cleared
            && priority != RequestPriority::High
            && let Some(rec_until) = state.cf_rate_recovery_until
        {
            let rem = rec_until.saturating_duration_since(now);
            let spacing = recovery_spacing(rem);
            let slot = state.next_recovery_slot.map_or(now, |prev| prev.max(now));
            let wait = slot.saturating_duration_since(now);
            return Admission::RecoveryDelay {
                wait,
                slot,
                spacing,
            };
        }

        Admission::Allow
    }

    fn inspect_admission_for_scope_locked(
        inner: &mut SchedulerInner,
        scope: &RateLimitScope,
        cf_verifying: bool,
        priority: RequestPriority,
        recovery_cleared: bool,
        now: Instant,
    ) -> Admission {
        let cd_scope = Self::cooldown_scope(scope).clone();
        if let Some(cd_state) = inner.scopes.get_mut(&cd_scope) {
            Self::inspect_admission_locked(cd_state, cf_verifying, priority, recovery_cleared, now)
        } else if cf_verifying && priority == RequestPriority::Low {
            Admission::Reject(DiscourseError::RateLimited {
                retry_after_secs: Some(5),
            })
        } else {
            Admission::Allow
        }
    }

    fn drain_rejected_waiters_for_scope_locked(
        inner: &mut SchedulerInner,
        scope: &RateLimitScope,
        cf_verifying: bool,
        now: Instant,
    ) {
        let drained = {
            let Some(state) = inner.scopes.get_mut(scope) else {
                return;
            };
            if state.waiters.is_empty() {
                return;
            }
            std::mem::take(&mut state.waiters)
        };
        let mut kept = Vec::new();
        for w in drained {
            if w.tx.is_closed() {
                continue;
            }
            match Self::inspect_admission_for_scope_locked(
                inner,
                scope,
                cf_verifying,
                w.priority,
                w.recovery_cleared,
                now,
            ) {
                Admission::Reject(err) => {
                    let _ = w.tx.send(Err(err));
                }
                Admission::Allow | Admission::RecoveryDelay { .. } => {
                    kept.push(w);
                }
            }
        }
        if !kept.is_empty()
            && let Some(state) = inner.scopes.get_mut(scope)
        {
            for w in kept {
                state.waiters.push(w);
            }
        }
    }

    fn release(self: &Arc<Self>, scope: &RateLimitScope) {
        {
            let mut guard = self.inner.lock().expect("调度器锁被污染");
            if let Some(state) = guard.scopes.get_mut(scope) {
                state.running = state.running.saturating_sub(1);
            }
        }
        self.pump_scope(scope);
    }

    fn evict_expired(state: &mut ScopeState, window_seconds: u32, now: Instant) {
        let window = Duration::from_secs(u64::from(window_seconds));
        while let Some(&front) = state.timestamps.front() {
            if now.saturating_duration_since(front) >= window {
                state.timestamps.pop_front();
            } else {
                break;
            }
        }
    }

    fn pump_scope(self: &Arc<Self>, scope: &RateLimitScope) {
        let schedule_wake: Option<(Instant, u64)>;
        let cf_verifying = self.scope_cf_verifying(scope);

        {
            let now = Instant::now();
            let mut guard = self.inner.lock().expect("调度器锁被污染");
            let config = Self::effective_config_locked(&guard, scope);
            if let Some(state) = guard.scopes.get_mut(scope) {
                Self::evict_expired(state, config.window_seconds, now);
            } else {
                return;
            }

            let max_concurrent = config.max_concurrent as usize;
            let max_per_window = config.max_per_window as usize;
            let window = Duration::from_secs(u64::from(config.window_seconds));
            let mut wake_needed: Option<Instant> = None;

            loop {
                let next_waiter_meta = {
                    let Some(state) = guard.scopes.get_mut(scope) else {
                        break;
                    };
                    loop {
                        match state.waiters.peek() {
                            Some(top) if top.tx.is_closed() => {
                                state.waiters.pop();
                            }
                            Some(top) => break Some((top.priority, top.recovery_cleared)),
                            None => break None,
                        }
                    }
                };
                let Some((top_priority, top_recovery_cleared)) = next_waiter_meta else {
                    break;
                };

                let admission = Self::inspect_admission_for_scope_locked(
                    &mut guard,
                    scope,
                    cf_verifying,
                    top_priority,
                    top_recovery_cleared,
                    now,
                );

                let pending_recovery_slot = match admission {
                    Admission::Reject(err) => {
                        if let Some(state) = guard.scopes.get_mut(scope)
                            && let Some(waiter) = state.waiters.pop()
                        {
                            let _ = waiter.tx.send(Err(err));
                        }
                        continue;
                    }
                    Admission::RecoveryDelay {
                        wait,
                        slot,
                        spacing,
                    } => {
                        if !wait.is_zero() {
                            wake_needed = Some(
                                wake_needed.map_or(slot, |prev| prev.min(slot)),
                            );
                            break;
                        }
                        Some(slot + spacing)
                    }
                    Admission::Allow => None,
                };

                let capacity_wait = {
                    let Some(state) = guard.scopes.get(scope) else {
                        break;
                    };
                    if state.running >= max_concurrent {
                        Some(None)
                    } else if state.timestamps.len() >= max_per_window {
                        let candidate = state
                            .timestamps
                            .front()
                            .map(|&oldest| oldest + window + Duration::from_millis(2));
                        Some(candidate)
                    } else {
                        None
                    }
                };
                if let Some(candidate_opt) = capacity_wait {
                    if let Some(candidate) = candidate_opt {
                        wake_needed =
                            Some(wake_needed.map_or(candidate, |prev| prev.min(candidate)));
                    }
                    break;
                }

                if let Some(next_slot) = pending_recovery_slot {
                    let cd_scope = Self::cooldown_scope(scope).clone();
                    guard
                        .scopes
                        .entry(cd_scope)
                        .or_default()
                        .next_recovery_slot = Some(next_slot);
                }

                let Some(state) = guard.scopes.get_mut(scope) else {
                    break;
                };
                let waiter = state.waiters.pop().expect("peek 后 waiter 必存在");
                state.running += 1;
                let granted_at_utc = Utc::now();
                let waited = Instant::now().saturating_duration_since(waiter.enqueued_at);
                let permit_wait_ms = waited.as_millis() as u64;
                let permit = SchedulerPermit {
                    scheduler: Arc::clone(self),
                    scope: scope.clone(),
                    waited,
                    granted_at_unix_ms: granted_at_utc.timestamp_millis(),
                    armed: true,
                };
                match waiter.tx.send(Ok(permit)) {
                    Ok(()) => {
                        state.timestamps.push_back(now);
                        debug!(
                            scope = %scope.label(),
                            priority = ?top_priority,
                            permit_wait_ms,
                            granted_at = %granted_at_utc.to_rfc3339_opts(SecondsFormat::Millis, true),
                            "已从等待队列发放请求调度许可"
                        );
                    }
                    Err(Ok(mut rejected)) => {
                        rejected.armed = false;
                        state.running = state.running.saturating_sub(1);
                    }
                    Err(Err(_)) => {
                        state.running = state.running.saturating_sub(1);
                    }
                }
            }

            schedule_wake = if let Some(target_at) = wake_needed {
                if let Some(state) = guard.scopes.get_mut(scope) {
                    let need_new = match state.next_wake_at {
                        None => true,
                        Some(prev) => prev <= now || target_at < prev,
                    };
                    if need_new {
                        state.next_wake_at = Some(target_at);
                        state.next_wake_gen = state.next_wake_gen.wrapping_add(1);
                        Some((target_at, state.next_wake_gen))
                    } else {
                        None
                    }
                } else {
                    None
                }
            } else {
                None
            };
        }

        if let Some((wake_at, gen_id)) = schedule_wake
            && let Ok(rt) = tokio::runtime::Handle::try_current()
        {
            let sched = Arc::clone(self);
            let scope_clone = scope.clone();
            rt.spawn(async move {
                tokio::time::sleep_until(tokio::time::Instant::from_std(wake_at)).await;
                {
                    let mut guard = sched.inner.lock().expect("调度器锁被污染");
                    if let Some(state) = guard.scopes.get_mut(&scope_clone)
                        && state.next_wake_gen == gen_id
                    {
                        state.next_wake_at = None;
                    }
                }
                sched.pump_scope(&scope_clone);
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };
    use std::time::{Duration, Instant};

    use tokio::sync::Mutex as AsyncMutex;

    use super::{
        DEFAULT_CDN_MEDIA_MAX_CONCURRENT, RateLimitConfig, RateLimitScope, RequestPriority,
        RequestScheduler, is_avatar_media_path,
    };
    use crate::error::DiscourseError;

    #[test]
    fn normalizes_rate_limit_config_bounds() {
        let low = RateLimitConfig {
            max_concurrent: 0,
            max_per_window: 1,
            window_seconds: 0,
        }
        .normalized();
        assert_eq!(
            low,
            RateLimitConfig {
                max_concurrent: 1,
                max_per_window: 2,
                window_seconds: 1,
            }
        );

        let high = RateLimitConfig {
            max_concurrent: 99,
            max_per_window: 99,
            window_seconds: 99,
        }
        .normalized();
        assert_eq!(
            high,
            RateLimitConfig {
                max_concurrent: 10,
                max_per_window: 30,
                window_seconds: 10,
            }
        );
    }

    #[test]
    fn enforces_max_concurrent_and_priority_order() {
        let rt = tokio::runtime::Runtime::new().unwrap();
        rt.block_on(async {
            let sched = RequestScheduler::new(RateLimitConfig {
                max_concurrent: 1,
                max_per_window: 20,
                window_seconds: 2,
            });

            let hold = sched.acquire(RequestPriority::Normal).await.expect("首槽位");
            let order = Arc::new(AsyncMutex::new(Vec::<&'static str>::new()));

            let s1 = Arc::clone(&sched);
            let o1 = Arc::clone(&order);
            let t_low = tokio::spawn(async move {
                let _p = s1.acquire(RequestPriority::Low).await.unwrap();
                o1.lock().await.push("low");
            });

            tokio::time::sleep(Duration::from_millis(15)).await;

            let s2 = Arc::clone(&sched);
            let o2 = Arc::clone(&order);
            let t_high = tokio::spawn(async move {
                let _p = s2.acquire(RequestPriority::High).await.unwrap();
                o2.lock().await.push("high");
            });

            tokio::time::sleep(Duration::from_millis(15)).await;
            drop(hold);

            t_low.await.unwrap();
            t_high.await.unwrap();
            assert_eq!(*order.lock().await, vec!["high", "low"]);
        });
    }

    #[test]
    fn sliding_window_paces_burst_requests_and_supports_hot_update() {
        let rt = tokio::runtime::Runtime::new().unwrap();
        rt.block_on(async {
            let sched = RequestScheduler::new(RateLimitConfig {
                max_concurrent: 5,
                max_per_window: 2,
                window_seconds: 1,
            });

            let start = Instant::now();
            let active = Arc::new(AtomicUsize::new(0));
            let max_seen = Arc::new(AtomicUsize::new(0));

            let mut handles = Vec::new();
            for _ in 0..3 {
                let s = Arc::clone(&sched);
                let active_c = Arc::clone(&active);
                let max_c = Arc::clone(&max_seen);
                handles.push(tokio::spawn(async move {
                    let _p = s.acquire(RequestPriority::Normal).await.unwrap();
                    let cur = active_c.fetch_add(1, Ordering::SeqCst) + 1;
                    max_c.fetch_max(cur, Ordering::SeqCst);
                    tokio::time::sleep(Duration::from_millis(20)).await;
                    active_c.fetch_sub(1, Ordering::SeqCst);
                }));
            }
            for h in handles {
                h.await.unwrap();
            }
            assert!(start.elapsed() >= Duration::from_millis(850));
            assert!(max_seen.load(Ordering::SeqCst) <= 2);

            sched.update_config(RateLimitConfig {
                max_concurrent: 6,
                max_per_window: 15,
                window_seconds: 3,
            });
            assert_eq!(sched.config().max_per_window, 15);
        });
    }

    #[test]
    fn low_and_normal_skip_during_rate_limit_backoff_while_high_honors_retry_after() {
        let rt = tokio::runtime::Runtime::new().unwrap();
        rt.block_on(async {
            let sched = RequestScheduler::new(RateLimitConfig::default());
            sched.set_cf_verifying(true);
            assert!(matches!(
                sched.acquire(RequestPriority::Low).await,
                Err(DiscourseError::RateLimited { .. })
            ));
            let high = sched
                .acquire(RequestPriority::High)
                .await
                .expect("过盾验证期间 High 不受阻塞");
            drop(high);
            sched.set_cf_verifying(false);

            // 无 Retry-After 的普通 429：Low 与 Normal 均被阻断
            sched.report_rate_limited(None);
            assert!(sched.is_cf_or_rate_limited());
            assert!(matches!(
                sched.acquire(RequestPriority::Low).await,
                Err(DiscourseError::RateLimited { .. })
            ));
            assert!(matches!(
                sched.acquire(RequestPriority::Normal).await,
                Err(DiscourseError::RateLimited { .. })
            ));

            // 携带明确服务端 Retry-After 的普通 429：High 也受冷却阻断且移除 180s 过低截断
            sched.report_rate_limited(Some(420));
            assert!(matches!(
                sched.acquire(RequestPriority::High).await,
                Err(DiscourseError::RateLimited {
                    retry_after_secs: Some(rem)
                }) if rem > 300 && rem <= 420
            ));
        });
    }

    #[test]
    fn cf_rate_challenge_extends_active_window_without_escalating_streak() {
        let rt = tokio::runtime::Runtime::new().unwrap();
        rt.block_on(async {
            let sched = RequestScheduler::new(RateLimitConfig::default());

            // 首次命中挑战型 429 -> 60s 冷却并冻结 Low/Normal/High 全部优先级
            let w1 = sched.report_cf_rate_challenge(None);
            assert_eq!(w1, Duration::from_secs(60));
            assert!(sched.cf_rate_challenge_remaining() > Duration::ZERO);
            assert!(sched.is_cf_or_rate_limited());
            assert!(matches!(
                sched.acquire(RequestPriority::Low).await,
                Err(DiscourseError::RateLimited { .. })
            ));
            assert!(matches!(
                sched.acquire(RequestPriority::Normal).await,
                Err(DiscourseError::RateLimited { .. })
            ));
            assert!(matches!(
                sched.acquire(RequestPriority::High).await,
                Err(DiscourseError::RateLimited { .. })
            ));

            // 活跃窗口内再次触发且未要求等待更久（None / 30s）-> 不升档、不延长
            let w_same = sched.report_cf_rate_challenge(Some(30));
            assert!(w_same <= Duration::from_secs(60));
            assert_eq!(
                sched.inner.lock().unwrap().scopes[&RateLimitScope::Main].cf_rate_streak,
                1
            );

            // 活跃 60s 冷却窗内再收到更长的 Retry-After: 420 -> 延长同一冷却窗口，且 streak 仍为 1 不升档
            let w_ext = sched.report_cf_rate_challenge(Some(420));
            assert!(w_ext > Duration::from_secs(300));
            assert!(w_ext <= Duration::from_secs(420));
            {
                let guard = sched.inner.lock().unwrap();
                let st = &guard.scopes[&RateLimitScope::Main];
                assert_eq!(st.cf_rate_streak, 1);
                assert!(st.cf_rate_recovery_until > st.cf_rate_until);
            }

            // 模拟首轮冷却过期后再次触发 -> 升级到 90s（streak 升至 2）
            {
                let mut guard = sched.inner.lock().unwrap();
                let st = guard.scopes.get_mut(&RateLimitScope::Main).unwrap();
                let expired = Instant::now() - Duration::from_secs(1);
                st.cf_rate_until = Some(expired);
                st.bg_backoff_until = Some(expired);
                st.cf_rate_recovery_until = Some(expired);
            }
            assert_eq!(sched.cf_rate_challenge_remaining(), Duration::ZERO);
            let w2 = sched.report_cf_rate_challenge(None);
            assert_eq!(w2, Duration::from_secs(90));
            assert_eq!(
                sched.inner.lock().unwrap().scopes[&RateLimitScope::Main].cf_rate_streak,
                2
            );
        });
    }

    #[test]
    fn media_permit_rejects_backoff_and_recovery_spaces_low_requests() {
        let rt = tokio::runtime::Runtime::new().unwrap();
        rt.block_on(async {
            let sched = RequestScheduler::new(RateLimitConfig {
                max_concurrent: 4,
                max_per_window: 2,
                window_seconds: 1,
            });

            // 1. 直发请求也计入滑窗，超出 max_per_window=2 后下一次 acquire 须等待滑窗推进
            sched.record_direct_request();
            sched.record_direct_request();
            let direct_wait_start = Instant::now();
            let _p = sched.acquire(RequestPriority::Normal).await.unwrap();
            assert!(direct_wait_start.elapsed() >= Duration::from_millis(850));

            // 2. 触发挑战型 429 后，media permit 与 Low 均立即被拒
            let _ = sched.report_cf_rate_challenge(None);
            assert!(matches!(
                sched.acquire_media_permit().await,
                Err(DiscourseError::RateLimited { .. })
            ));

            // 3. 模拟冷却刚刚到期（处于低速恢复期）：media 仍拒绝；连续 2 个 Low 间隔约 1s
            {
                let mut guard = sched.inner.lock().unwrap();
                let st = guard.scopes.get_mut(&RateLimitScope::Main).unwrap();
                let expired = Instant::now() - Duration::from_millis(10);
                st.cf_rate_until = Some(expired);
                st.bg_backoff_until = Some(expired);
                st.cf_rate_recovery_until = Some(Instant::now() + Duration::from_secs(10));
                st.next_recovery_slot = None;
                st.timestamps.clear();
            }
            assert!(matches!(
                sched.acquire_media_permit().await,
                Err(DiscourseError::RateLimited { .. })
            ));
            let t0 = Instant::now();
            let _l1 = sched.acquire(RequestPriority::Low).await.unwrap();
            let _l2 = sched.acquire(RequestPriority::Low).await.unwrap();
            assert!(t0.elapsed() >= Duration::from_millis(850));
        });
    }

    #[test]
    fn queued_waiters_are_evicted_immediately_and_pump_never_leaks_on_429() {
        let rt = tokio::runtime::Runtime::new().unwrap();
        rt.block_on(async {
            let sched = RequestScheduler::new(RateLimitConfig {
                max_concurrent: 1,
                max_per_window: 20,
                window_seconds: 2,
            });

            let hold = sched.acquire(RequestPriority::High).await.unwrap();

            let s_low = Arc::clone(&sched);
            let h_low = tokio::spawn(async move { s_low.acquire(RequestPriority::Low).await });
            let s_norm = Arc::clone(&sched);
            let h_norm =
                tokio::spawn(async move { s_norm.acquire(RequestPriority::Normal).await });
            let s_high = Arc::clone(&sched);
            let h_high = tokio::spawn(async move { s_high.acquire(RequestPriority::High).await });

            // 等 3 个 waiter 全部进入队列
            tokio::time::sleep(Duration::from_millis(30)).await;
            assert_eq!(
                sched.inner.lock().unwrap().scopes[&RateLimitScope::Main]
                    .waiters
                    .len(),
                3
            );

            // 在途期间触发挑战型 429 -> 队列中 Low/Normal/High 必须立即被清退返回准确的 RateLimited
            let _ = sched.report_cf_rate_challenge(Some(75));
            drop(hold);

            let res_low = h_low.await.unwrap();
            let res_norm = h_norm.await.unwrap();
            let res_high = h_high.await.unwrap();

            assert!(matches!(
                res_low,
                Err(DiscourseError::RateLimited {
                    retry_after_secs: Some(s)
                }) if (70..=75).contains(&s)
            ));
            assert!(matches!(
                res_norm,
                Err(DiscourseError::RateLimited {
                    retry_after_secs: Some(s)
                }) if (70..=75).contains(&s)
            ));
            assert!(matches!(
                res_high,
                Err(DiscourseError::RateLimited {
                    retry_after_secs: Some(s)
                }) if (70..=75).contains(&s)
            ));

            // 模拟再有一个手动滞留 waiter 时，pump() 出队前也必须复核冷却，绝不漏放
            {
                let (tx, rx) = tokio::sync::oneshot::channel();
                {
                    let mut guard = sched.inner.lock().unwrap();
                    let st = guard.scopes.get_mut(&RateLimitScope::Main).unwrap();
                    st.waiters.push(super::Waiter {
                        priority: RequestPriority::Normal,
                        seq: 999,
                        enqueued_at: Instant::now(),
                        recovery_cleared: false,
                        tx,
                    });
                }
                sched.pump_scope(&RateLimitScope::Main);
                assert!(matches!(
                    rx.await.unwrap(),
                    Err(DiscourseError::RateLimited {
                        retry_after_secs: Some(s)
                    }) if s >= 1
                ));
            }
        });
    }

    #[test]
    fn isolates_rate_limits_across_target_scopes() {
        let rt = tokio::runtime::Runtime::new().unwrap();
        rt.block_on(async {
            let sched = RequestScheduler::new(RateLimitConfig::default());

            let main = RateLimitScope::from_url("https://linux.do/latest.json", "https://linux.do");
            let same_origin_bus =
                RateLimitScope::from_url("https://linux.do/message-bus/abc/poll", "https://linux.do");
            let credit = RateLimitScope::from_url(
                "https://credit.linux.do/api/v1/oauth/user-info",
                "https://linux.do",
            );
            let ping = RateLimitScope::from_url(
                "https://ping.ldstatic.com/message-bus/abc/poll",
                "https://linux.do",
            );

            assert_eq!(main, RateLimitScope::Main);
            assert_eq!(same_origin_bus, RateLimitScope::Main);
            assert_eq!(credit, RateLimitScope::Host("credit.linux.do".to_string()));
            assert_eq!(ping, RateLimitScope::Host("ping.ldstatic.com".to_string()));

            // credit.linux.do 触发挑战型 429，不误伤 Main 和 ping.ldstatic.com
            let _ = sched.report_cf_rate_challenge_for_scope(&credit, Some(60));
            assert!(sched.is_cf_or_rate_limited_for_scope(&credit));
            assert!(!sched.is_cf_or_rate_limited());
            assert!(!sched.is_cf_or_rate_limited_for_scope(&ping));

            assert!(matches!(
                sched
                    .acquire_for_scope(credit.clone(), RequestPriority::Normal)
                    .await,
                Err(DiscourseError::RateLimited { .. })
            ));
            let _main_ok = sched
                .acquire_for_scope(RateLimitScope::Main, RequestPriority::Normal)
                .await
                .expect("credit 429 不得误伤主站");
            let _ping_ok = sched
                .acquire_for_scope(ping.clone(), RequestPriority::Low)
                .await
                .expect("credit 429 不得误伤 ping.ldstatic.com");

            // 反过来：Main 触发 429 冷却也不得误伤 credit 与 ping
            let _ = sched.report_cf_rate_challenge(Some(60));
            assert!(sched.is_cf_or_rate_limited());
            let _ping_still_ok = sched
                .acquire_for_scope(ping, RequestPriority::Low)
                .await
                .expect("主站 429 不得误伤独立长轮询域名");
        });
    }

    #[test]
    fn reset_epoch_rejects_stale_rate_reports_and_physical_host_slots_are_isolated() {
        let sched = RequestScheduler::new(RateLimitConfig::default());
        let e1 = sched.reset_epoch();
        sched.reset_rate_limit_state();
        let e2 = sched.reset_epoch();
        assert!(e2 > e1);

        // 旧站滞后上报必须被拦截，零污染新站冷却与剩余时长
        assert!(sched
            .report_rate_limited_for_scope_in_epoch(&RateLimitScope::Main, Some(120), e1)
            .is_none());
        assert!(sched
            .report_cf_rate_challenge_for_scope_in_epoch(&RateLimitScope::Main, Some(120), e1)
            .is_none());
        assert_eq!(sched.rate_limit_remaining_for_scope(&RateLimitScope::Main), Duration::ZERO);

        // 新 epoch 普通 429 上报也体现在 rate_limit_remaining_for_scope 中
        let rem = sched
            .report_rate_limited_for_scope_in_epoch(&RateLimitScope::Main, Some(25), e2)
            .unwrap();
        assert!(rem >= Duration::from_secs(20));
        assert!(
            sched.rate_limit_remaining_for_scope(&RateLimitScope::Main)
                >= Duration::from_secs(20)
        );

        // record_direct_request_for_scope 不占物理 host 槽；enter_physical_host_slot 精确占槽并在 Drop 归还
        sched.record_direct_request_for_scope(&RateLimitScope::Host("cdn.linux.do".to_string()));
        assert_eq!(sched.physical_running_count_for_host("CDN.LINUX.DO."), 0);
        {
            let _guard = sched.enter_physical_host_slot("CDN.LINUX.DO.");
            assert_eq!(sched.physical_running_count_for_host("cdn.linux.do"), 1);
        }
        assert_eq!(sched.physical_running_count_for_host("cdn.linux.do"), 0);
    }

    #[test]
    fn cdn_media_host_uses_dedicated_rate_limit_and_prioritizes_avatars_without_affecting_main_or_eco()
    {
        use std::sync::Mutex;

        use super::DEFAULT_CDN_MEDIA_MAX_CONCURRENT;

        let rt = tokio::runtime::Runtime::new().unwrap();
        rt.block_on(async {
            let generic_cfg = RateLimitConfig {
                max_concurrent: 2,
                max_per_window: 2,
                window_seconds: 3,
            };
            let sched = RequestScheduler::new(generic_cfg);
            let cdn_scope = RateLimitScope::Host("cdn.ldstatic.com".to_string());
            let eco_scope = RateLimitScope::Host("credit.linux.do".to_string());

            sched.set_cdn_media_hosts(["https-unused", "CDN.LDSTATIC.COM."]);
            assert_eq!(
                sched.effective_config_for_scope(&cdn_scope),
                RateLimitConfig::cdn_media_default()
            );
            assert_eq!(sched.effective_config_for_scope(&RateLimitScope::Main), generic_cfg);
            assert_eq!(sched.effective_config_for_scope(&eco_scope), generic_cfg);

            // 1. CDN 媒体作用域不受通用 (2, 2, 3) 阻塞，可直接占满 DEFAULT_CDN_MEDIA_MAX_CONCURRENT (8)
            let mut cdn_permits = Vec::new();
            for _ in 0..DEFAULT_CDN_MEDIA_MAX_CONCURRENT {
                cdn_permits.push(
                    sched
                        .acquire_media_permit_for_scope_with_priority(
                            cdn_scope.clone(),
                            RequestPriority::Normal,
                        )
                        .await
                        .expect("CDN 媒体域应放行至独立并发上限"),
                );
            }
            assert_eq!(cdn_permits.len(), DEFAULT_CDN_MEDIA_MAX_CONCURRENT as usize);

            // 2. 主站与生态子站严格维持 (2, 2, 3) 不受 CDN 放宽影响
            let _m1 = sched.acquire(RequestPriority::Normal).await.unwrap();
            let _m2 = sched.acquire(RequestPriority::Normal).await.unwrap();
            let main_blocked = tokio::time::timeout(
                Duration::from_millis(40),
                sched.acquire(RequestPriority::High),
            )
            .await;
            assert!(main_blocked.is_err(), "主站第 3 个并发必须受通用上限限制");
            let _e1 = sched.acquire_for_scope(eco_scope.clone(), RequestPriority::Normal).await.unwrap();
            let _e2 = sched.acquire_for_scope(eco_scope.clone(), RequestPriority::Normal).await.unwrap();
            let eco_blocked = tokio::time::timeout(
                Duration::from_millis(40),
                sched.acquire_for_scope(eco_scope, RequestPriority::High),
            )
            .await;
            assert!(eco_blocked.is_err(), "生态子站必须维持通用限流");

            // 3. CDN 作用域满载排队时 Normal（头像）先于先入队的 Low（普通图）出队
            let order = Arc::new(Mutex::new(Vec::<&'static str>::new()));
            let sched_low = Arc::clone(&sched);
            let cdn_low = cdn_scope.clone();
            let order_low = Arc::clone(&order);
            let low_task = tokio::spawn(async move {
                let _p = sched_low
                    .acquire_media_permit_for_scope_with_priority(cdn_low, RequestPriority::Low)
                    .await
                    .unwrap();
                order_low.lock().unwrap().push("low");
            });
            tokio::time::sleep(Duration::from_millis(15)).await;

            let sched_norm = Arc::clone(&sched);
            let cdn_norm = cdn_scope.clone();
            let order_norm = Arc::clone(&order);
            let norm_task = tokio::spawn(async move {
                let _p = sched_norm
                    .acquire_media_permit_for_scope_with_priority(cdn_norm, RequestPriority::Normal)
                    .await
                    .unwrap();
                order_norm.lock().unwrap().push("normal");
            });
            tokio::time::sleep(Duration::from_millis(15)).await;

            // 先释放 1 个槽位让更高优先级出队，短暂等待其落盘记录后再释放剩余槽位
            cdn_permits.pop();
            tokio::time::sleep(Duration::from_millis(25)).await;
            cdn_permits.clear();
            low_task.await.unwrap();
            norm_task.await.unwrap();
            assert_eq!(*order.lock().unwrap(), vec!["normal", "low"]);

            // 4. CDN 域触发 429 冷却仅隔离该域，绝不污染主站
            drop(_m1);
            drop(_m2);
            let _ = sched.report_rate_limited_for_scope(&cdn_scope, Some(30));
            assert!(sched.is_cf_or_rate_limited_for_scope(&cdn_scope));
            assert!(!sched.is_cf_or_rate_limited());

            // 5. 切站重置清空 cdn_media_hosts 后 CDN 域立即回落通用配置
            sched.reset_rate_limit_state();
            assert_eq!(sched.effective_config_for_scope(&cdn_scope), generic_cfg);
        });
    }

    #[test]
    fn main_avatar_scope_classification_and_secure_path_exclusion() {
        let base = "https://idcflare.com";
        assert_eq!(
            RateLimitScope::from_url("https://idcflare.com/user_avatar/idcflare.com/neo/96/1.png", base),
            RateLimitScope::MainAvatar
        );
        assert_eq!(
            RateLimitScope::from_url(
                "https://idcflare.com/letter_avatar_proxy/v4/letter/a/8c91f0/96.png",
                base
            ),
            RateLimitScope::MainAvatar
        );
        assert_eq!(
            RateLimitScope::from_url("https://idcflare.com/letter_avatar/neo/96/1.png", base),
            RateLimitScope::MainAvatar
        );
        assert_eq!(
            RateLimitScope::from_url("https://idcflare.com/external_avatar/x/96.png", base),
            RateLimitScope::MainAvatar
        );
        assert_eq!(RateLimitScope::MainAvatar.label(), "main-avatar");

        // query / fragment 伪装及受保护上传路径必须排除
        assert!(!is_avatar_media_path(
            "https://idcflare.com/latest.json?ref=/user_avatar/a/96/1.png"
        ));
        assert!(!is_avatar_media_path(
            "https://idcflare.com/t/topic/1#user_avatar/"
        ));
        assert!(!is_avatar_media_path(
            "https://idcflare.com/uploads/secure-uploads/user_avatar/secret.png"
        ));
        assert!(!is_avatar_media_path(
            "https://idcflare.com/secure-uploads/letter_avatar/secret.png"
        ));
        assert_eq!(
            RateLimitScope::from_url(
                "https://idcflare.com/uploads/secure-uploads/user_avatar/secret.png",
                base
            ),
            RateLimitScope::Main
        );
        assert_eq!(
            RateLimitScope::from_url("https://idcflare.com/uploads/default/original/4X/a.png", base),
            RateLimitScope::Main
        );
        assert_eq!(
            RateLimitScope::from_url("https://idcflare.com/latest.json?ref=/user_avatar/1.png", base),
            RateLimitScope::Main
        );

        let sched = RequestScheduler::new(RateLimitConfig {
            max_concurrent: 2,
            max_per_window: 3,
            window_seconds: 3,
        });
        assert_eq!(
            sched.effective_config_for_scope(&RateLimitScope::MainAvatar),
            RateLimitConfig::cdn_media_default()
        );
    }

    #[test]
    fn main_avatar_bucket_does_not_starve_main_api_and_shares_cooldown() {
        let rt = tokio::runtime::Runtime::new().unwrap();
        rt.block_on(async {
            let generic_cfg = RateLimitConfig {
                max_concurrent: 1,
                max_per_window: 2,
                window_seconds: 3,
            };
            let sched = RequestScheduler::new(generic_cfg);

            // 1. 主站满载 (max_concurrent = 1) 时，MainAvatar 仍能独立拿满 8 个并发，且不阻塞主站
            let main_permit = sched.acquire(RequestPriority::Normal).await.unwrap();
            let main_blocked = tokio::time::timeout(
                Duration::from_millis(35),
                sched.acquire(RequestPriority::High),
            )
            .await;
            assert!(main_blocked.is_err(), "主站第 2 个并发应被限制");

            let mut avatar_permits = Vec::new();
            for _ in 0..DEFAULT_CDN_MEDIA_MAX_CONCURRENT {
                let p = tokio::time::timeout(
                    Duration::from_millis(50),
                    sched.acquire_media_permit_for_scope(RateLimitScope::MainAvatar),
                )
                .await
                .expect("MainAvatar 不应受 Main 槽位或 1 并发上限阻塞")
                .expect("未限流期应发放 MainAvatar 许可");
                avatar_permits.push(p);
            }
            assert_eq!(
                avatar_permits.len(),
                DEFAULT_CDN_MEDIA_MAX_CONCURRENT as usize
            );

            // 2. MainAvatar 队列满载入队后，开启 CF 验证同步清退 MainAvatar 排队者并拦截新申请
            let queued_avatar = {
                let sched_q = Arc::clone(&sched);
                tokio::spawn(async move {
                    sched_q
                        .acquire_media_permit_for_scope(RateLimitScope::MainAvatar)
                        .await
                })
            };
            tokio::time::sleep(Duration::from_millis(20)).await;
            sched.set_cf_verifying(true);
            assert!(sched.is_cf_or_rate_limited_for_scope(&RateLimitScope::MainAvatar));
            let queued_res = tokio::time::timeout(Duration::from_millis(80), queued_avatar)
                .await
                .expect("过盾开启应立即清退排队中的 MainAvatar 请求")
                .unwrap();
            assert!(matches!(queued_res, Err(DiscourseError::RateLimited { .. })));

            let new_during_cf = sched
                .acquire_media_permit_for_scope(RateLimitScope::MainAvatar)
                .await;
            assert!(matches!(new_during_cf, Err(DiscourseError::RateLimited { .. })));

            avatar_permits.clear();
            drop(main_permit);
            sched.set_cf_verifying(false);
            sched.reset_rate_limit_state();

            // 3. Main 触发普通 429 时 MainAvatar 同步让路
            sched.report_rate_limited(Some(20));
            assert!(sched.is_cf_or_rate_limited_for_scope(&RateLimitScope::MainAvatar));
            let rejected_avatar = sched
                .acquire_media_permit_for_scope(RateLimitScope::MainAvatar)
                .await;
            assert!(matches!(rejected_avatar, Err(DiscourseError::RateLimited { .. })));

            // 4. MainAvatar 上报 CF 挑战型 429 时与 Main 双向共享冷却且仅计一次 streak 升档
            sched.reset_rate_limit_state();
            let wait_dur = sched.report_cf_rate_challenge_for_scope(&RateLimitScope::MainAvatar, None);
            assert!(wait_dur >= Duration::from_secs(60));
            assert!(sched.is_cf_or_rate_limited());
            assert!(sched.cf_rate_challenge_remaining() >= Duration::from_secs(55));
            assert!(sched.cf_rate_challenge_remaining_for_scope(&RateLimitScope::MainAvatar) >= Duration::from_secs(55));
            let _ = sched.report_cf_rate_challenge(None);
            let streak = sched
                .inner
                .lock()
                .unwrap()
                .scopes
                .get(&RateLimitScope::Main)
                .map(|s| s.cf_rate_streak)
                .unwrap_or(0);
            assert_eq!(streak, 1, "同一活跃窗口内跨 MainAvatar/Main 不得重复递增 streak");
        });
    }

    #[test]
    fn clear_cf_rate_challenge_cooldown_only_resets_target_scope_and_shared_avatar() {
        let rt = tokio::runtime::Runtime::new().unwrap();
        rt.block_on(async {
            let sched = RequestScheduler::new(RateLimitConfig::default());
            sched.set_cdn_media_hosts(["cdn.ldstatic.com"]);
            let epoch_before = sched.reset_epoch();
            let credit = RateLimitScope::Host("credit.linux.do".to_string());

            let _ = sched.report_cf_rate_challenge_for_scope(&RateLimitScope::Main, Some(60));
            let _ = sched.report_cf_rate_challenge_for_scope(&credit, Some(60));

            assert!(sched.is_cf_or_rate_limited_for_scope(&RateLimitScope::Main));
            assert!(sched.is_cf_or_rate_limited_for_scope(&RateLimitScope::MainAvatar));
            assert!(sched.is_cf_or_rate_limited_for_scope(&credit));

            sched.clear_cf_rate_challenge_cooldown_for_scope(&RateLimitScope::Main);

            assert_eq!(sched.reset_epoch(), epoch_before);
            assert_eq!(
                sched.effective_config_for_scope(&RateLimitScope::Host(
                    "cdn.ldstatic.com".to_string()
                )),
                RateLimitConfig::cdn_media_default()
            );
            assert!(!sched.is_cf_or_rate_limited_for_scope(&RateLimitScope::Main));
            assert!(!sched.is_cf_or_rate_limited_for_scope(&RateLimitScope::MainAvatar));
            assert_eq!(
                sched.cf_rate_challenge_remaining_for_scope(&RateLimitScope::Main),
                Duration::ZERO
            );
            assert_eq!(
                sched.cf_rate_challenge_remaining_for_scope(&RateLimitScope::MainAvatar),
                Duration::ZERO
            );
            let streak = sched
                .inner
                .lock()
                .unwrap()
                .scopes
                .get(&RateLimitScope::Main)
                .map(|s| s.cf_rate_streak)
                .unwrap_or(99);
            assert_eq!(streak, 0);

            let p_main = sched
                .acquire(RequestPriority::Normal)
                .await
                .expect("清理冷却后 Main 应立即恢复放行");
            let p_avatar = sched
                .acquire_media_permit_for_scope(RateLimitScope::MainAvatar)
                .await
                .expect("清理冷却后 MainAvatar 应立即恢复放行");
            drop(p_main);
            drop(p_avatar);

            assert!(
                sched.is_cf_or_rate_limited_for_scope(&credit),
                "其他独立 Host 作用域的冷却状态必须完整保留"
            );
            assert!(sched.cf_rate_challenge_remaining_for_scope(&credit) > Duration::ZERO);
        });
    }
}
