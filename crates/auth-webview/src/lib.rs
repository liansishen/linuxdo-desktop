//! WebView2 独立弹窗认证与 Cloudflare 过盾模块。
//!
//! 弹窗在按需触发时创建独立 Win32 STA 线程与原生 WebView2 窗口，完成登录或过盾后
//! 提取全量 Cookie（含 `HttpOnly`）与浏览器一致的 User-Agent，随后立即关闭销毁
//! WebView2 进程以维持平时零浏览器内存与 GPU 占用。

pub mod browser_oauth;
#[cfg(target_os = "windows")]
mod windows_webview;

pub use browser_oauth::{BrowserOAuthPayload, BrowserOAuthSession};

use std::{
    collections::HashMap,
    fmt,
    path::{Path, PathBuf},
    sync::{
        Arc, Condvar, Mutex, RwLock,
        atomic::{AtomicBool, AtomicIsize, AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};

use anyhow::Result;
use linuxdo_core::{
    credentials::{
        PersistedEcoService, StoredCookie, has_exact_eco_auth_cookie, is_essential_cookie_name,
    },
    site::ForumSite,
    storage_lease::WriterCapability,
};
use serde::{Deserialize, Serialize};
use tokio::sync::oneshot;

/// 后台静默过盾超时错误前缀，供上层准确识别并转为手动验证提示。
pub const CF_SILENT_TIMEOUT_PREFIX: &str = "CF_SILENT_TIMEOUT:";
/// 后台静默过盾被外部取消错误前缀。
pub const CF_SILENT_CANCELLED_PREFIX: &str = "CF_SILENT_CANCELLED:";

/// 弹窗认证/浏览模式。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum AuthMode {
    /// 打开登录页完成账号登录并采集会话。
    Login,
    /// 打开目标地址完成 Cloudflare 人机或 JS 挑战并采集 `cf_clearance`（可见窗口）。
    CfChallenge { target_url: String },
    /// 后台隐藏离屏 WebView2 静默尝试过盾（仅非交互验证，超时自动销毁）。
    CfChallengeSilent {
        target_url: String,
        timeout_secs: u64,
    },
    /// 内置 WebView2 轻量网页浏览窗口（不自动关闭，用户关窗后返回）。
    WebBrowser { url: String, title: String },
    /// 离线/自包含 HTML 内容预览窗口（供 Mermaid / KaTeX / 音视频播放按需使用，关窗即释放）。
    HtmlViewer { html: String, title: String },
}

impl AuthMode {
    /// 是否属于过 CF 盾挑战模式（包含手动可见和后台静默）。
    pub fn is_cf_challenge(&self) -> bool {
        matches!(
            self,
            Self::CfChallenge { .. } | Self::CfChallengeSilent { .. }
        )
    }

    /// 是否为隐藏静默运行模式（不显示窗口、不抢占焦点）。
    pub fn is_silent_hidden(&self) -> bool {
        matches!(self, Self::CfChallengeSilent { .. })
    }
}

/// 结构化 WebView2 认证/浏览错误类型，用于精准区分用户强制取消与运行时启动失败。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AuthWebviewError {
    /// 外部强制取消（`WM_APP_FORCE_CANCEL`）、停机退场、切号/登出/401 撤销或二次强制关窗。
    Cancelled { reason: String },
    /// 后台静默过盾在预设秒数内未通过。
    SilentTimeout { timeout_secs: u64 },
    /// 认证捕获或生态授权捕获关窗时读取 Cookie 出错或缺少必需官方认证 Cookie。
    CaptureEmptyOrIncomplete { reason: String },
    /// 共享写者租约已退役或处于只读降级模式，禁止打开共享 UDF。
    LeaseUnavailable { reason: String },
    /// WebView2 运行时或窗口创建失败（唯一允许外链浏览回退系统浏览器的场景）。
    InitFailed { reason: String },
}

impl fmt::Display for AuthWebviewError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Cancelled { reason } => write!(f, "WebView2 会话已取消: {reason}"),
            Self::SilentTimeout { timeout_secs } => {
                write!(f, "{CF_SILENT_TIMEOUT_PREFIX} 后台静默过盾超时 ({timeout_secs}s)")
            }
            Self::CaptureEmptyOrIncomplete { reason } => write!(f, "{reason}"),
            Self::LeaseUnavailable { reason } => write!(f, "共享用户数据目录不可用: {reason}"),
            Self::InitFailed { reason } => write!(f, "WebView2 启动或运行失败: {reason}"),
        }
    }
}

impl std::error::Error for AuthWebviewError {}

/// 判断错误是否源于主动/强制取消（`AuthWebviewError::Cancelled` 或静默过盾取消前缀）。
pub fn is_auth_webview_cancelled_err(err: &anyhow::Error) -> bool {
    err.chain().any(|cause| {
        matches!(
            cause.downcast_ref::<AuthWebviewError>(),
            Some(AuthWebviewError::Cancelled { .. })
        )
    }) || err.to_string().contains(CF_SILENT_CANCELLED_PREFIX)
}

/// 判断错误是否源于静默过盾超时未通过。
pub fn is_cf_silent_timeout_err(err: &anyhow::Error) -> bool {
    err.chain().any(|cause| {
        matches!(
            cause.downcast_ref::<AuthWebviewError>(),
            Some(AuthWebviewError::SilentTimeout { .. })
        )
    }) || err.to_string().contains(CF_SILENT_TIMEOUT_PREFIX)
}

/// 判断错误是否源于静默过盾被主动取消。
pub fn is_cf_silent_cancelled_err(err: &anyhow::Error) -> bool {
    is_auth_webview_cancelled_err(err)
}

/// 显式隔离「普通内置浏览」与「生态授权 Cookie 捕获」在关窗采样上的完成契约。
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum WebBrowserCapturePolicy {
    /// 纯内置浏览（例如外链浏览）：无错关闭时允许空 Cookie 列表正常返回 `Ok(AuthResult)`；
    /// 外部或用户强制取消则返回 `AuthWebviewError::Cancelled`（绝不误调系统浏览器回退）。
    #[default]
    BrowseOnly,
    /// 生态服务授权捕获（Credit / CDK）：严禁空成功，遇到 `HRESULT` 错误或缺少目标服务
    /// 精确 wire 官方认证 Cookie 一律返回 `Err(AuthWebviewError::CaptureEmptyOrIncomplete)`。
    EcoAuthCapture {
        target_service: PersistedEcoService,
    },
}

/// 统一判定用户主动关窗后的最终 Cookie 采样是否合法可提交。
pub fn evaluate_manual_close_capture_result(
    mode: &AuthMode,
    capture_policy: &WebBrowserCapturePolicy,
    cookies: &[StoredCookie],
    cookie_read_ok: bool,
) -> std::result::Result<(), AuthWebviewError> {
    match mode {
        AuthMode::HtmlViewer { .. } => Ok(()),
        AuthMode::WebBrowser { .. } => match capture_policy {
            WebBrowserCapturePolicy::BrowseOnly => {
                if cookie_read_ok {
                    Ok(())
                } else {
                    Err(AuthWebviewError::CaptureEmptyOrIncomplete {
                        reason: "读取内置浏览器 Cookie 失败".to_string(),
                    })
                }
            }
            WebBrowserCapturePolicy::EcoAuthCapture { target_service } => {
                if cookie_read_ok && has_exact_eco_auth_cookie(*target_service, cookies) {
                    Ok(())
                } else if !cookie_read_ok {
                    Err(AuthWebviewError::CaptureEmptyOrIncomplete {
                        reason: format!(
                            "读取 {} 生态授权 Cookie 失败，已拒绝写入",
                            target_service.slug()
                        ),
                    })
                } else {
                    Err(AuthWebviewError::CaptureEmptyOrIncomplete {
                        reason: format!(
                            "未检测到 {} 的有效官方认证 Cookie，已放弃覆写",
                            target_service.slug()
                        ),
                    })
                }
            }
        },
        AuthMode::Login | AuthMode::CfChallenge { .. } | AuthMode::CfChallengeSilent { .. } => {
            if cookie_read_ok && has_usable_manual_cookies(cookies) {
                Ok(())
            } else if !cookie_read_ok {
                Err(AuthWebviewError::CaptureEmptyOrIncomplete {
                    reason: "读取 WebView2 会话 Cookie 失败".to_string(),
                })
            } else {
                Err(AuthWebviewError::CaptureEmptyOrIncomplete {
                    reason: "用户关闭了 WebView2 窗口且未获取到有效 Cookie".to_string(),
                })
            }
        }
    }
}

/// 认证窗口返回的结果快照（手动实现脱敏 `Debug`，严禁输出任何 Cookie 值）。
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AuthResult {
    pub site_origin: String,
    pub user_agent: String,
    pub cookies: Vec<StoredCookie>,
    pub completed_automatically: bool,
    /// 本次过盾是否实际采集到与初始快照不同的全新 `cf_clearance`。
    #[serde(default)]
    pub cf_clearance_refreshed: bool,
    /// 与 WebView2 环境匹配的 `Accept-Language` 请求头（如 `ja-JP,ja;q=0.9,en;q=0.8`）。
    #[serde(default)]
    pub accept_language: Option<String>,
}

impl fmt::Debug for AuthResult {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AuthResult")
            .field("site_origin", &self.site_origin)
            .field("user_agent", &self.user_agent)
            .field("cookie_count", &self.cookies.len())
            .field("completed_automatically", &self.completed_automatically)
            .field("cf_clearance_refreshed", &self.cf_clearance_refreshed)
            .field("accept_language", &self.accept_language)
            .finish()
    }
}

/// 主站当前会话权威快照，供 WebView2 STA 同步验证切站/切号/登出/停机。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SessionAuthoritySnapshot {
    pub active_site: ForumSite,
    pub site_switch_gen: u64,
    pub session_epoch: u64,
    pub active_uid: Option<u64>,
    pub retired: bool,
}

impl SessionAuthoritySnapshot {
    pub fn initial(active_site: ForumSite) -> Self {
        Self {
            active_site,
            site_switch_gen: 0,
            session_epoch: 1,
            active_uid: None,
            retired: false,
        }
    }
}

/// 可跨线程共享读取的主站会话权威镜像句柄。
#[derive(Debug, Clone)]
pub struct SessionAuthorityHandle(Arc<RwLock<SessionAuthoritySnapshot>>);

impl SessionAuthorityHandle {
    pub fn new(initial: SessionAuthoritySnapshot) -> Self {
        Self(Arc::new(RwLock::new(initial)))
    }

    pub fn snapshot(&self) -> SessionAuthoritySnapshot {
        match self.0.read() {
            Ok(g) => *g,
            Err(poisoned) => *poisoned.into_inner(),
        }
    }

    pub fn update(&self, next: SessionAuthoritySnapshot) {
        let mut g = match self.0.write() {
            Ok(g) => g,
            Err(poisoned) => poisoned.into_inner(),
        };
        if !g.retired {
            *g = next;
        }
    }

    pub fn mark_retired(&self) {
        let mut g = match self.0.write() {
            Ok(g) => g,
            Err(poisoned) => poisoned.into_inner(),
        };
        g.retired = true;
    }
}

pub type SlotValidityFn = Arc<dyn Fn(&str, u64, u64, u64) -> bool + Send + Sync>;
pub type TokenValidityFn = Arc<dyn Fn(u64) -> bool + Send + Sync>;

/// 生态 WebView2 窗口绑定的槽位或临时操作令牌维度。
#[derive(Clone)]
pub enum EcoGateSlotScope {
    PersistentSlot {
        expected_slot_instance_id: String,
        expected_profile_epoch: u64,
        expected_owner_uid: u64,
        expected_revoke_or_reset_epoch: u64,
        check_slot_valid: SlotValidityFn,
    },
    ConnectTemp {
        connect_op_token: u64,
        check_token_valid: TokenValidityFn,
    },
    ExplicitReconnect {
        reconnect_op_token: u64,
        check_token_valid: TokenValidityFn,
    },
}

/// 双维度 WebView2 全导航及结果回流门禁（绑定主站会话 + 生态槽/操作令牌 + 宿主白名单）。
#[derive(Clone)]
pub struct EcoWebviewGate {
    pub session_authority: SessionAuthorityHandle,
    pub expected_site: ForumSite,
    pub expected_site_switch_gen: u64,
    pub expected_session_epoch: u64,
    pub expected_uid: u64,
    pub slot_scope: EcoGateSlotScope,
    pub allowed_hosts: Vec<String>,
}

impl EcoWebviewGate {
    /// 判断双维度权威当前是否仍完全合法（未退役、主站未切换/未重登、槽未被撤销/重建）。
    pub fn is_authority_valid(&self) -> bool {
        let snap = self.session_authority.snapshot();
        if snap.retired
            || snap.active_site != self.expected_site
            || snap.site_switch_gen != self.expected_site_switch_gen
            || snap.session_epoch != self.expected_session_epoch
            || snap.active_uid != Some(self.expected_uid)
        {
            return false;
        }
        match &self.slot_scope {
            EcoGateSlotScope::PersistentSlot {
                expected_slot_instance_id,
                expected_profile_epoch,
                expected_owner_uid,
                expected_revoke_or_reset_epoch,
                check_slot_valid,
            } => {
                *expected_owner_uid == self.expected_uid
                    && (check_slot_valid)(
                        expected_slot_instance_id,
                        *expected_profile_epoch,
                        *expected_owner_uid,
                        *expected_revoke_or_reset_epoch,
                    )
            }
            EcoGateSlotScope::ConnectTemp {
                connect_op_token,
                check_token_valid,
            }
            | EcoGateSlotScope::ExplicitReconnect {
                reconnect_op_token: connect_op_token,
                check_token_valid,
            } => (check_token_valid)(*connect_op_token),
        }
    }

    /// 核验 WebView2 初始导航 / 重导航 / `NewWindowRequested` 是否允许加载目标 URI。
    pub fn check_navigation(&self, uri: &str) -> std::result::Result<(), String> {
        if !self.is_authority_valid() {
            return Err("主站会话或生态槽位权威已失效，拒绝 WebView2 导航".to_string());
        }
        let trimmed = uri.trim();
        if trimmed.eq_ignore_ascii_case("about:blank") {
            return Ok(());
        }
        let parsed = url::Url::parse(trimmed)
            .map_err(|_| "WebView2 导航目标 URL 非法".to_string())?;
        let scheme = parsed.scheme().to_ascii_lowercase();
        if !matches!(scheme.as_str(), "http" | "https") {
            return Err(format!("禁止生态 WebView2 加载非 HTTP(S) 协议: {scheme}"));
        }
        if !parsed.username().is_empty() || parsed.password().is_some() {
            return Err("禁止生态 WebView2 加载包含凭据段的 URL".to_string());
        }
        let host = parsed
            .host_str()
            .map(|h| h.trim().trim_end_matches('.').to_ascii_lowercase())
            .filter(|h| !h.is_empty())
            .ok_or_else(|| "生态 WebView2 导航目标缺少有效主机名".to_string())?;
        if host_matches_whitelist(&host, &self.allowed_hosts) {
            Ok(())
        } else {
            Err(format!("宿主 {host} 不在生态 WebView2 授权白名单内"))
        }
    }
}

pub fn host_matches_whitelist(host: &str, allowed_hosts: &[String]) -> bool {
    let clean_host = host.trim().trim_start_matches('.').trim_end_matches('.').to_ascii_lowercase();
    if clean_host.is_empty() {
        return false;
    }
    allowed_hosts.iter().any(|allowed| {
        let a = allowed
            .trim()
            .trim_start_matches('.')
            .trim_end_matches('.')
            .to_ascii_lowercase();
        !a.is_empty() && (clean_host == a || clean_host.ends_with(&format!(".{a}")))
    })
}

/// 标记 STA WebView2 会话用途，支持定向取消（撤销/切号/停机精准匹配）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WebviewStaTag {
    MainAuth {
        site: ForumSite,
    },
    ExternalBrowser {
        site: ForumSite,
    },
    HtmlPreview,
    EcoSession {
        service: Option<PersistedEcoService>,
        owner_uid: u64,
        slot_instance_id: Option<String>,
        profile_epoch: u64,
        session_epoch: u64,
        op_token: u64,
    },
}

struct StaRegistryEntry {
    tag: WebviewStaTag,
    cancel_flag: Arc<AtomicBool>,
    hwnd_raw: Arc<AtomicIsize>,
}

/// 全局共享 WebView2 STA 线程登记表，支持定向取消、停机全量取消与有界退出等待。
#[derive(Default)]
pub struct WebviewStaRegistry {
    next_id: AtomicU64,
    entries: Mutex<HashMap<u64, StaRegistryEntry>>,
    changed_cv: Condvar,
}

impl WebviewStaRegistry {
    pub fn new() -> Arc<Self> {
        Arc::new(Self::default())
    }

    fn allocate_and_register(
        self: &Arc<Self>,
        tag: WebviewStaTag,
        cancel_flag: Arc<AtomicBool>,
    ) -> StaRegistryRegistration {
        let sta_instance_id = self.next_id.fetch_add(1, Ordering::Relaxed).wrapping_add(1).max(1);
        let hwnd_raw = Arc::new(AtomicIsize::new(0));
        if let Ok(mut g) = self.entries.lock() {
            g.insert(
                sta_instance_id,
                StaRegistryEntry {
                    tag,
                    cancel_flag,
                    hwnd_raw: Arc::clone(&hwnd_raw),
                },
            );
        }
        StaRegistryRegistration {
            registry: Some(Arc::clone(self)),
            sta_instance_id,
            hwnd_raw,
        }
    }

    pub fn active_count(&self) -> usize {
        self.entries.lock().map(|g| g.len()).unwrap_or(0)
    }

    /// 先置位取消标志，再对所有已挂载 UI HWND 投递非阻塞 `WM_APP_FORCE_CANCEL`。
    pub fn force_cancel_all(&self) {
        self.force_cancel_matching(|_| true);
    }

    /// 对匹配给定条件的 STA 实例精准置位取消标志并投递 `WM_APP_FORCE_CANCEL`。
    pub fn force_cancel_matching(&self, pred: impl Fn(&WebviewStaTag) -> bool) {
        let targets: Vec<isize> = {
            let Ok(g) = self.entries.lock() else {
                return;
            };
            g.values()
                .filter(|entry| pred(&entry.tag))
                .map(|entry| {
                    entry.cancel_flag.store(true, Ordering::Release);
                    entry.hwnd_raw.load(Ordering::Acquire)
                })
                .collect()
        };
        for hwnd in targets {
            if hwnd != 0 {
                post_force_cancel_to_hwnd(hwnd);
            }
        }
    }

    /// 在指定 `sta_instance_id` 上取消，用于单次句柄 `force_cancel()`。
    pub fn force_cancel_id(&self, sta_instance_id: u64) {
        let target_hwnd = {
            let Ok(g) = self.entries.lock() else {
                return;
            };
            g.get(&sta_instance_id).map(|entry| {
                entry.cancel_flag.store(true, Ordering::Release);
                entry.hwnd_raw.load(Ordering::Acquire)
            })
        };
        if let Some(hwnd) = target_hwnd
            && hwnd != 0
        {
            post_force_cancel_to_hwnd(hwnd);
        }
    }

    /// 有界等待全部已登记 STA 线程退出（含 Phase B 释放 `StaLeaseHold`）；绝不强杀或提前释放租约。
    pub fn wait_all_exited_bounded(&self, timeout: Duration) -> bool {
        let deadline = Instant::now() + timeout;
        let mut guard = match self.entries.lock() {
            Ok(g) => g,
            Err(poisoned) => poisoned.into_inner(),
        };
        while !guard.is_empty() {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return false;
            }
            let (next_guard, wait_res) = match self.changed_cv.wait_timeout(guard, remaining) {
                Ok(pair) => pair,
                Err(poisoned) => poisoned.into_inner(),
            };
            guard = next_guard;
            if wait_res.timed_out() && !guard.is_empty() {
                return false;
            }
        }
        true
    }
}

pub(crate) struct StaRegistryRegistration {
    registry: Option<Arc<WebviewStaRegistry>>,
    sta_instance_id: u64,
    hwnd_raw: Arc<AtomicIsize>,
}

impl StaRegistryRegistration {
    pub(crate) fn dummy(sta_instance_id: u64) -> Self {
        Self {
            registry: None,
            sta_instance_id,
            hwnd_raw: Arc::new(AtomicIsize::new(0)),
        }
    }

    pub(crate) fn sta_instance_id(&self) -> u64 {
        self.sta_instance_id
    }

    pub(crate) fn attach_hwnd(&self, hwnd_raw: isize, cancel_flag: &AtomicBool) {
        self.hwnd_raw.store(hwnd_raw, Ordering::Release);
        if cancel_flag.load(Ordering::Acquire) && hwnd_raw != 0 {
            post_force_cancel_to_hwnd(hwnd_raw);
        }
    }
}

impl Drop for StaRegistryRegistration {
    fn drop(&mut self) {
        self.hwnd_raw.store(0, Ordering::Release);
        if let Some(ref reg) = self.registry {
            if let Ok(mut g) = reg.entries.lock() {
                g.remove(&self.sta_instance_id);
            }
            reg.changed_cv.notify_all();
        }
    }
}

fn post_force_cancel_to_hwnd(hwnd_raw: isize) {
    #[cfg(target_os = "windows")]
    windows_webview::post_force_cancel_message(hwnd_raw);
    #[cfg(not(target_os = "windows"))]
    let _ = hwnd_raw;
}

/// 独立 OS STA WebView2 会话完整启动配置。
pub struct WebviewSessionConfig {
    pub site_origin: String,
    pub mode: AuthMode,
    pub capture_policy: WebBrowserCapturePolicy,
    pub base_udf_dir: PathBuf,
    pub writer_capability: Option<Arc<WriterCapability>>,
    pub proxy_url: Option<String>,
    pub ignore_cert_spki_list: Option<String>,
    pub initial_cookies: Vec<StoredCookie>,
    pub cancel: Arc<AtomicBool>,
    pub cooldown_delay: Duration,
    pub eco_gate: Option<Arc<EcoWebviewGate>>,
    pub registry: Option<Arc<WebviewStaRegistry>>,
    pub sta_tag: WebviewStaTag,
}

/// 独立 OS STA 会话句柄：通过一次性 `oneshot` 接收 Phase A 结果，Phase B 由 STA 线程自驱完成。
pub struct WebviewStaSessionHandle {
    pub sta_instance_id: u64,
    pub cancel_flag: Arc<AtomicBool>,
    pub result_rx: oneshot::Receiver<Result<AuthResult>>,
    registry: Option<Arc<WebviewStaRegistry>>,
}

impl WebviewStaSessionHandle {
    pub fn force_cancel(&self) {
        self.cancel_flag.store(true, Ordering::Release);
        if let Some(ref reg) = self.registry {
            reg.force_cancel_id(self.sta_instance_id);
        }
    }
}

/// 在独立 OS STA 线程中启动共享 UDF WebView2 会话（彻底脱离 Tokio `spawn_blocking` 池）。
pub fn spawn_webview_sta_session(config: WebviewSessionConfig) -> Result<WebviewStaSessionHandle> {
    let cancel_flag = Arc::clone(&config.cancel);
    let registry_opt = config.registry.clone();
    let registration = match &config.registry {
        Some(reg) => reg.allocate_and_register(config.sta_tag.clone(), Arc::clone(&cancel_flag)),
        None => StaRegistryRegistration::dummy(1),
    };
    let sta_instance_id = registration.sta_instance_id();
    let (result_tx, result_rx) = oneshot::channel();

    let spawn_res = std::thread::Builder::new()
        .name(format!("linuxdo-webview-sta-{sta_instance_id}"))
        .spawn(move || {
            let _registration = registration;
            #[cfg(target_os = "windows")]
            windows_webview::run_webview_sta_session_win32(
                config,
                sta_instance_id,
                &_registration,
                result_tx,
            );

            #[cfg(not(target_os = "windows"))]
            {
                let _ = (&config, result_tx.send(Err(AuthWebviewError::InitFailed {
                    reason: "WebView2 独立弹窗仅支持 Windows 平台".to_string(),
                }.into())));
            }
        });

    if let Err(err) = spawn_res {
        return Err(AuthWebviewError::InitFailed {
            reason: format!("启动 WebView2 独立 STA 线程失败: {err}"),
        }
        .into());
    }

    Ok(WebviewStaSessionHandle {
        sta_instance_id,
        cancel_flag,
        result_rx,
        registry: registry_opt,
    })
}

/// 返回站点默认的 Cloudflare 安全校验网页入口（`/challenge`）。
pub fn default_cf_challenge_url(site_origin: &str) -> String {
    format!("{}/challenge", site_origin.trim_end_matches('/'))
}

/// 提取 `http`/`https` URL 的归一化 Origin（`scheme://host[:port]`）。
pub fn extract_url_origin(raw_url: &str) -> Option<String> {
    let parsed = url::Url::parse(raw_url.trim()).ok()?;
    let scheme = parsed.scheme().to_ascii_lowercase();
    if !matches!(scheme.as_str(), "http" | "https") {
        return None;
    }
    let host = parsed.host_str()?.trim().to_ascii_lowercase();
    if host.is_empty() {
        return None;
    }
    match parsed.port() {
        Some(port) => Some(format!("{scheme}://{host}:{port}")),
        None => Some(format!("{scheme}://{host}")),
    }
}

/// 判定候选 URL 是否与 `site_origin` 同源或属于其严格同根域子域（如 `connect.linux.do` 属于 `linux.do`）。
pub fn is_same_origin_or_subdomain(site_origin: &str, candidate_url: &str) -> bool {
    let Ok(base) = url::Url::parse(site_origin.trim()) else {
        return false;
    };
    let Ok(cand) = url::Url::parse(candidate_url.trim()) else {
        return false;
    };
    let base_scheme = base.scheme().to_ascii_lowercase();
    if !matches!(base_scheme.as_str(), "http" | "https")
        || !cand.scheme().eq_ignore_ascii_case(&base_scheme)
    {
        return false;
    }
    let Some(base_host) = base.host_str().map(str::to_ascii_lowercase) else {
        return false;
    };
    let Some(cand_host) = cand.host_str().map(str::to_ascii_lowercase) else {
        return false;
    };
    if base_host.is_empty() || cand_host.is_empty() || cand_host.starts_with('.') {
        return false;
    }
    if cand.port_or_known_default() != base.port_or_known_default() {
        return false;
    }
    cand_host == base_host || cand_host.ends_with(&format!(".{base_host}"))
}

/// 判断目标 URL 路径是否指向 `.json` 接口端点。
fn is_json_endpoint_url(url: &str) -> bool {
    let path = extract_url_path(url);
    path.trim_end_matches('/')
        .to_ascii_lowercase()
        .ends_with(".json")
}

/// 根据认证模式推导弹窗初始导航目标 URL。
///
/// 在过盾模式下，若调用方误传入 `.json` API 地址、空串或非同源地址，将自动归一化为
/// 站点 `/challenge` 网页入口，避免 WebView2 打开纯 JSON 接口文本。
pub fn target_url_for_mode(site_origin: &str, mode: &AuthMode) -> String {
    let origin = site_origin.trim_end_matches('/');
    match mode {
        AuthMode::Login => format!("{origin}/login"),
        AuthMode::CfChallenge { target_url } | AuthMode::CfChallengeSilent { target_url, .. } => {
            normalize_cf_challenge_url(origin, target_url)
        }
        AuthMode::WebBrowser { url, .. } => {
            let trimmed = url.trim();
            if trimmed.starts_with("http://") || trimmed.starts_with("https://") {
                trimmed.to_string()
            } else if trimmed.starts_with('/') && !trimmed.starts_with("//") {
                format!("{origin}{trimmed}")
            } else {
                origin.to_string()
            }
        }
        AuthMode::HtmlViewer { .. } => "about:blank".to_string(),
    }
}

fn normalize_cf_challenge_url(origin: &str, target_url: &str) -> String {
    let trimmed = target_url.trim();
    if trimmed.is_empty() || is_json_endpoint_url(trimmed) {
        return default_cf_challenge_url(origin);
    }
    if trimmed.starts_with("http://") || trimmed.starts_with("https://") {
        if is_same_origin_or_subdomain(origin, trimmed) {
            trimmed.to_string()
        } else {
            default_cf_challenge_url(origin)
        }
    } else if trimmed.starts_with('/') && !trimmed.starts_with("//") {
        format!("{origin}{trimmed}")
    } else {
        default_cf_challenge_url(origin)
    }
}

/// 查找 Cookie 列表中指定名称的最新值（不区分大小写）。
pub fn find_cookie_value<'a>(cookies: &'a [StoredCookie], name: &str) -> Option<&'a str> {
    cookies
        .iter()
        .rev()
        .find(|c| c.name.eq_ignore_ascii_case(name) && !c.value.is_empty())
        .map(|c| c.value.as_str())
}

/// 判定是否为 Cloudflare 挑战、人机拦截或 429 限流错误占位页标题。
pub fn is_challenge_page_title(title: &str) -> bool {
    let lower = title.trim().to_ascii_lowercase();
    lower.contains("just a moment")
        || lower.contains("attention required")
        || lower.contains("checking your browser")
        || lower.contains("verify you are human")
        || lower.contains("security check")
        || lower.contains("access denied")
        || lower.contains("error 1015")
        || lower.contains("too many requests")
        || lower.contains("429")
        || title.contains("请稍候")
}

/// 提取 URL 路径部分（以 `/` 开头，不含 query/fragment）。
fn extract_url_path(url: &str) -> String {
    let without_scheme = url
        .split_once("://")
        .map(|(_, rest)| rest)
        .unwrap_or(url);
    let path_and_query = match without_scheme.find('/') {
        Some(idx) => &without_scheme[idx..],
        None => "/",
    };
    path_and_query
        .split(['?', '#'])
        .next()
        .unwrap_or("/")
        .to_string()
}

/// 判定登录模式是否已自动完成。
pub fn should_finish_login(
    initial_t: Option<&str>,
    current_cookies: &[StoredCookie],
    current_url: &str,
    current_title: &str,
    site_origin: &str,
    navigations_completed: u32,
) -> bool {
    let Some(curr_t) = find_cookie_value(current_cookies, "_t") else {
        return false;
    };
    if is_challenge_page_title(current_title) {
        return false;
    }
    if initial_t != Some(curr_t) {
        return true;
    }
    if navigations_completed == 0 {
        return false;
    }
    let origin = site_origin.trim_end_matches('/');
    if !current_url.starts_with(origin) {
        return false;
    }
    let path = extract_url_path(current_url).to_ascii_lowercase();
    !path.starts_with("/login") && !path.starts_with("/session") && !path.starts_with("/challenge")
}

/// 判定过盾模式是否已自动完成。
///
/// 必须确认为非挑战/非报错页、处于站点同源页面、且采集到了不同于初始值的全新 `cf_clearance`，
/// 防止未实际签发新通行证时凭借旧 Cookie 或 404/限流页 1 秒误判过盾成功。
pub fn should_finish_cf_challenge(
    initial_cf: Option<&str>,
    current_cookies: &[StoredCookie],
    current_url: &str,
    current_title: &str,
    site_origin: &str,
    navigations_completed: u32,
) -> bool {
    if is_challenge_page_title(current_title) {
        return false;
    }
    let Some(curr_cf) = find_cookie_value(current_cookies, "cf_clearance") else {
        return false;
    };
    let origin = site_origin.trim_end_matches('/');
    let same_scope = is_same_origin_or_subdomain(origin, current_url);
    if navigations_completed == 0 && !same_scope {
        return false;
    }
    initial_cf != Some(curr_cf) && same_scope
}

/// 判定用户手动关闭窗口时抓取到的 Cookie 是否足以构成有效会话。
pub fn has_usable_manual_cookies(cookies: &[StoredCookie]) -> bool {
    cookies
        .iter()
        .any(|c| !c.value.is_empty() && (is_essential_cookie_name(&c.name) || c.name == "_t"))
        || !cookies.is_empty()
}

/// 解析用户手动粘贴的 Cookie 请求头字符串（如 `_t=abc; cf_clearance=def`）作为兜底导入方案。
pub fn parse_manual_cookie_header(raw: &str, domain: &str) -> Vec<StoredCookie> {
    let cleaned_domain = domain.trim().trim_start_matches('.');
    let normalized_domain = if cleaned_domain.is_empty() {
        "linux.do".to_string()
    } else {
        format!(".{cleaned_domain}")
    };

    let header_body = raw
        .trim()
        .strip_prefix("Cookie:")
        .or_else(|| raw.trim().strip_prefix("cookie:"))
        .unwrap_or(raw.trim());

    let mut result = Vec::new();
    for pair in header_body.split(';') {
        let trimmed = pair.trim();
        let Some((name, value)) = trimmed.split_once('=') else {
            continue;
        };
        let name = name.trim();
        let value = value.trim();
        if name.is_empty() || value.is_empty() {
            continue;
        }
        result.push(StoredCookie {
            name: name.to_string(),
            value: value.to_string(),
            domain: normalized_domain.clone(),
            path: "/".to_string(),
            secure: true,
            http_only: true,
            expires_at_unix: None,
        });
    }
    result
}

/// 将用户配置的代理 URL 规范化为 WebView2/Chromium `--proxy-server` 参数。
///
/// Chromium 命令行代理参数识别 `http://`、`https://`、`socks4://`、`socks5://`（将 `socks5h`
/// 归一为 `socks5`，`socks4a` 归一为 `socks4`；WebView2 对 `socks5://` 默认由代理解析域名）。
/// 会自动剥离 URL 中的认证信息，避免在进程命令行中明文暴露口令。
pub fn normalize_webview_proxy_arg(proxy_url: &str) -> Option<String> {
    let trimmed = proxy_url.trim();
    if trimmed.is_empty() || trimmed.chars().any(|c| c.is_whitespace() || c == '"' || c == '\'') {
        return None;
    }
    let parsed = url::Url::parse(trimmed).ok()?;
    let scheme = match parsed.scheme().to_ascii_lowercase().as_str() {
        "http" => "http",
        "https" => "https",
        "socks5" | "socks5h" => "socks5",
        "socks4" | "socks4a" => "socks4",
        _ => return None,
    };
    let host = parsed.host_str()?.trim();
    if host.is_empty() || host.chars().any(|c| c.is_whitespace() || c == '"' || c == ';') {
        return None;
    }
    let port = parsed.port_or_known_default().or(match scheme {
        "socks5" | "socks4" => Some(1080),
        _ => None,
    })?;
    Some(format!("--proxy-server={scheme}://{host}:{port}"))
}

/// 严格校验并规范化 Chromium `--ignore-certificate-errors-spki-list` 参数值。
///
/// 仅接受以逗号分隔的 44 字节标准 Base64 SHA-256 SPKI 摘要（`A-Z a-z 0-9 + /` 共 43 位加末尾 `=`），
/// 严禁空白、引号、`-` 等命令行注入字符。
pub fn normalize_webview_spki_arg(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let mut entries = Vec::new();
    for item in trimmed.split(',') {
        let token = item.trim();
        let bytes = token.as_bytes();
        if bytes.len() != 44 || bytes[43] != b'=' {
            return None;
        }
        if !bytes[..43]
            .iter()
            .all(|b| b.is_ascii_alphanumeric() || *b == b'+' || *b == b'/')
        {
            return None;
        }
        entries.push(token);
    }
    if entries.is_empty() {
        None
    } else {
        Some(format!(
            "--ignore-certificate-errors-spki-list={}",
            entries.join(",")
        ))
    }
}

/// 统一组装 WebView2 启动所需的网络代理与设备 CA SPKI 白名单浏览器参数。
pub fn build_webview_browser_arguments(
    proxy_url: Option<&str>,
    spki_list: Option<&str>,
) -> Option<String> {
    let mut args = Vec::with_capacity(2);
    if let Some(proxy_arg) = proxy_url.and_then(normalize_webview_proxy_arg) {
        args.push(proxy_arg);
    }
    if let Some(spki_arg) = spki_list.and_then(normalize_webview_spki_arg) {
        args.push(spki_arg);
    }
    if args.is_empty() {
        None
    } else {
        Some(args.join(" "))
    }
}

/// 打开独立原生 WebView2 弹窗完成登录或过盾。
///
/// 本函数会在当前线程运行 Win32 消息循环直到认证成功或用户关闭窗口，
/// 调用方应通过 `std::thread::spawn` 在独立线程中执行，避免阻塞 GPUI 主渲染线程。
pub fn run_webview_auth(
    site_origin: &str,
    mode: AuthMode,
    user_data_dir: &Path,
) -> Result<AuthResult> {
    run_webview_auth_cancellable_with_proxy(
        site_origin,
        mode,
        user_data_dir,
        None,
        Arc::new(AtomicBool::new(false)),
    )
}

/// 支持外部通过原子标志随时取消的 WebView2 会话执行入口（主要用于后台静默过盾）。
pub fn run_webview_auth_cancellable(
    site_origin: &str,
    mode: AuthMode,
    user_data_dir: &Path,
    cancel: Arc<AtomicBool>,
) -> Result<AuthResult> {
    run_webview_auth_cancellable_with_proxy(site_origin, mode, user_data_dir, None, cancel)
}

/// 支持透传自定义代理地址与外部取消信号的 WebView2 会话执行入口。
pub fn run_webview_auth_cancellable_with_proxy(
    site_origin: &str,
    mode: AuthMode,
    user_data_dir: &Path,
    proxy_url: Option<&str>,
    cancel: Arc<AtomicBool>,
) -> Result<AuthResult> {
    run_webview_auth_with_cookies(site_origin, mode, user_data_dir, proxy_url, &[], cancel)
}

/// 支持预注入主站/生态 Cookie、自定义代理与取消信号的 WebView2 会话执行入口。
pub fn run_webview_auth_with_cookies(
    site_origin: &str,
    mode: AuthMode,
    user_data_dir: &Path,
    proxy_url: Option<&str>,
    initial_cookies: &[StoredCookie],
    cancel: Arc<AtomicBool>,
) -> Result<AuthResult> {
    #[cfg(target_os = "windows")]
    {
        windows_webview::run_webview_auth_win32(
            site_origin,
            mode,
            user_data_dir,
            proxy_url,
            initial_cookies,
            cancel,
        )
    }

    #[cfg(not(target_os = "windows"))]
    {
        let _ = (
            site_origin,
            mode,
            user_data_dir,
            proxy_url,
            initial_cookies,
            cancel,
        );
        anyhow::bail!("WebView2 认证弹窗仅支持 Windows 平台")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cookie(name: &str, value: &str) -> StoredCookie {
        StoredCookie {
            name: name.to_string(),
            value: value.to_string(),
            domain: ".linux.do".to_string(),
            path: "/".to_string(),
            secure: true,
            http_only: true,
            expires_at_unix: None,
        }
    }

    #[test]
    fn parses_manual_cookie_header_properly() {
        let parsed = parse_manual_cookie_header(
            "Cookie: _t=token123; cf_clearance=cf_val=with_eq; empty=; bad",
            "linux.do",
        );
        assert_eq!(parsed.len(), 2);
        assert_eq!(parsed[0].name, "_t");
        assert_eq!(parsed[0].value, "token123");
        assert_eq!(parsed[0].domain, ".linux.do");
        assert_eq!(parsed[1].name, "cf_clearance");
        assert_eq!(parsed[1].value, "cf_val=with_eq");
    }

    #[test]
    fn detects_login_and_cf_completion_states() {
        let with_t = vec![cookie("_t", "new_tok")];
        assert!(should_finish_login(
            None,
            &with_t,
            "https://linux.do/login",
            "登录 - LINUX DO",
            "https://linux.do",
            0,
        ));
        assert!(!should_finish_login(
            Some("old_tok"),
            &[cookie("_t", "old_tok")],
            "https://linux.do/login",
            "登录 - LINUX DO",
            "https://linux.do",
            1,
        ));
        assert!(should_finish_login(
            Some("old_tok"),
            &[cookie("_t", "old_tok")],
            "https://linux.do/latest",
            "LINUX DO",
            "https://linux.do",
            1,
        ));

        let with_cf = vec![cookie("cf_clearance", "cf_123")];
        assert!(!should_finish_cf_challenge(
            None,
            &with_cf,
            "https://linux.do/",
            "Just a moment...",
            "https://linux.do",
            1,
        ));
        assert!(!should_finish_cf_challenge(
            None,
            &with_cf,
            "https://linux.do/challenge",
            "Too Many Requests",
            "https://linux.do",
            1,
        ));
        assert!(!should_finish_cf_challenge(
            None,
            &with_cf,
            "https://linux.do/challenge",
            "Error 1015 - Rate limited",
            "https://linux.do",
            1,
        ));
        // 未刷新出新 cf_clearance 时（即便完成导航且不是挑战标题）绝不误判为成功
        assert!(!should_finish_cf_challenge(
            Some("old_cf"),
            &[cookie("cf_clearance", "old_cf")],
            "https://linux.do/challenge",
            "Page not found",
            "https://linux.do",
            1,
        ));
        assert!(should_finish_cf_challenge(
            Some("old_cf"),
            &[cookie("cf_clearance", "new_cf")],
            "https://linux.do/",
            "LINUX DO - 新的理想型社区",
            "https://linux.do",
            1,
        ));
    }

    #[test]
    fn builds_mode_target_urls() {
        assert_eq!(
            target_url_for_mode("https://linux.do/", &AuthMode::Login),
            "https://linux.do/login"
        );
        assert_eq!(
            target_url_for_mode(
                "https://linux.do",
                &AuthMode::CfChallenge {
                    target_url: "/latest.json".to_string()
                }
            ),
            "https://linux.do/challenge"
        );
        assert_eq!(
            target_url_for_mode(
                "https://linux.do",
                &AuthMode::CfChallenge {
                    target_url: "https://linux.do/t/3282217.json?track_visit=true".to_string()
                }
            ),
            "https://linux.do/challenge"
        );
        assert_eq!(
            target_url_for_mode(
                "https://linux.do",
                &AuthMode::CfChallenge {
                    target_url: String::new()
                }
            ),
            "https://linux.do/challenge"
        );
        assert_eq!(
            target_url_for_mode(
                "https://linux.do",
                &AuthMode::CfChallenge {
                    target_url: "/challenge".to_string()
                }
            ),
            "https://linux.do/challenge"
        );
        assert_eq!(
            target_url_for_mode(
                "https://linux.do",
                &AuthMode::CfChallenge {
                    target_url: "https://linux.do/".to_string()
                }
            ),
            "https://linux.do/"
        );
        assert_eq!(
            target_url_for_mode(
                "https://linux.do",
                &AuthMode::CfChallengeSilent {
                    target_url: "/latest.json".to_string(),
                    timeout_secs: 12,
                }
            ),
            "https://linux.do/challenge"
        );
        assert_eq!(
            target_url_for_mode(
                "https://linux.do",
                &AuthMode::WebBrowser {
                    url: "https://github.com/rust-lang/rust".to_string(),
                    title: "Rust".to_string(),
                }
            ),
            "https://github.com/rust-lang/rust"
        );
        assert_eq!(
            target_url_for_mode(
                "https://linux.do",
                &AuthMode::HtmlViewer {
                    html: "<h1>Hi</h1>".to_string(),
                    title: "Preview".to_string(),
                }
            ),
            "about:blank"
        );
        assert!(is_cf_silent_timeout_err(&anyhow::anyhow!(
            "{CF_SILENT_TIMEOUT_PREFIX} 12s"
        )));
        assert!(is_cf_silent_cancelled_err(&anyhow::anyhow!(
            "{CF_SILENT_CANCELLED_PREFIX} user"
        )));
    }

    #[test]
    fn allows_subdomain_cf_challenge_and_rejects_spoofed_domains() {
        assert_eq!(
            extract_url_origin("https://Connect.Linux.Do/oauth2/authorize?a=1").as_deref(),
            Some("https://connect.linux.do")
        );
        assert!(is_same_origin_or_subdomain(
            "https://linux.do",
            "https://connect.linux.do/"
        ));
        assert!(!is_same_origin_or_subdomain(
            "https://linux.do",
            "https://evil-linux.do/"
        ));
        assert!(!is_same_origin_or_subdomain(
            "https://linux.do",
            "https://idcflare.com/"
        ));

        assert_eq!(
            target_url_for_mode(
                "https://linux.do",
                &AuthMode::CfChallenge {
                    target_url: "https://connect.linux.do/".to_string(),
                }
            ),
            "https://connect.linux.do/"
        );
        assert_eq!(
            target_url_for_mode(
                "https://linux.do",
                &AuthMode::CfChallenge {
                    target_url: "https://connect.linux.do/api.json".to_string(),
                }
            ),
            "https://linux.do/challenge"
        );
        assert_eq!(
            target_url_for_mode(
                "https://linux.do",
                &AuthMode::CfChallenge {
                    target_url: "https://evil-linux.do/".to_string(),
                }
            ),
            "https://linux.do/challenge"
        );
        assert_eq!(
            target_url_for_mode(
                "https://linux.do",
                &AuthMode::CfChallenge {
                    target_url: "https://example.com/".to_string(),
                }
            ),
            "https://linux.do/challenge"
        );

        let sub_cf = vec![StoredCookie {
            name: "cf_clearance".to_string(),
            value: "sub_new_cf".to_string(),
            domain: ".connect.linux.do".to_string(),
            path: "/".to_string(),
            secure: true,
            http_only: true,
            expires_at_unix: None,
        }];
        assert!(should_finish_cf_challenge(
            Some("old_cf"),
            &sub_cf,
            "https://connect.linux.do/",
            "LINUX DO Connect",
            "https://linux.do",
            1,
        ));
        assert!(!should_finish_cf_challenge(
            Some("sub_new_cf"),
            &sub_cf,
            "https://connect.linux.do/",
            "LINUX DO Connect",
            "https://linux.do",
            1,
        ));
        assert!(!should_finish_cf_challenge(
            Some("old_cf"),
            &sub_cf,
            "https://evil-linux.do/",
            "Other",
            "https://linux.do",
            1,
        ));
    }

    #[test]
    fn normalizes_proxy_args_for_webview2() {
        assert_eq!(
            normalize_webview_proxy_arg("socks5h://127.0.0.1:1080").as_deref(),
            Some("--proxy-server=socks5://127.0.0.1:1080")
        );
        assert_eq!(
            normalize_webview_proxy_arg("  socks5://127.0.0.1 ").as_deref(),
            Some("--proxy-server=socks5://127.0.0.1:1080")
        );
        assert_eq!(
            normalize_webview_proxy_arg("http://user:secret@127.0.0.1:7890/").as_deref(),
            Some("--proxy-server=http://127.0.0.1:7890")
        );
        assert_eq!(
            normalize_webview_proxy_arg("socks5h://[::1]:1080").as_deref(),
            Some("--proxy-server=socks5://[::1]:1080")
        );
        assert_eq!(normalize_webview_proxy_arg(""), None);
        assert_eq!(normalize_webview_proxy_arg("ftp://127.0.0.1:21"), None);
        assert_eq!(
            normalize_webview_proxy_arg("http://127.0.0.1:7890 --bad"),
            None
        );
    }

    #[test]
    fn normalizes_spki_list_and_builds_browser_arguments() {
        let valid_spki = "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=";
        assert_eq!(
            normalize_webview_spki_arg(valid_spki).as_deref(),
            Some("--ignore-certificate-errors-spki-list=AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=")
        );
        assert_eq!(
            normalize_webview_spki_arg(&format!("{valid_spki}, {valid_spki}")).as_deref(),
            Some("--ignore-certificate-errors-spki-list=AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=,AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=")
        );
        // 拒绝命令行注入、错误长度或非法字符
        assert_eq!(normalize_webview_spki_arg(""), None);
        assert_eq!(
            normalize_webview_spki_arg("AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA= --no-sandbox"),
            None
        );
        assert_eq!(
            normalize_webview_spki_arg("AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=="),
            None
        );
        assert_eq!(
            normalize_webview_spki_arg("AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA-AA="),
            None
        );

        assert_eq!(
            build_webview_browser_arguments(Some("http://127.0.0.1:9000"), Some(valid_spki))
                .as_deref(),
            Some("--proxy-server=http://127.0.0.1:9000 --ignore-certificate-errors-spki-list=AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=")
        );
        assert_eq!(build_webview_browser_arguments(None, None), None);
    }

    #[test]
    fn auth_result_debug_redacts_cookie_values() {
        let result = AuthResult {
            site_origin: "https://linux.do".to_string(),
            user_agent: "TestUA/1.0".to_string(),
            cookies: vec![StoredCookie {
                name: "_t".to_string(),
                value: "SECRET_RAW_TOKEN_VALUE_XYZ".to_string(),
                domain: ".linux.do".to_string(),
                path: "/".to_string(),
                secure: true,
                http_only: true,
                expires_at_unix: None,
            }],
            completed_automatically: true,
            cf_clearance_refreshed: false,
            accept_language: Some("zh-CN".to_string()),
        };
        let dbg = format!("{result:?}");
        assert!(dbg.contains("cookie_count: 1"));
        assert!(!dbg.contains("SECRET_RAW_TOKEN_VALUE_XYZ"));
    }

    #[test]
    fn manual_close_capture_policy_enforces_browse_only_vs_eco_auth() {
        let browse_mode = AuthMode::WebBrowser {
            url: "https://credit.linux.do".to_string(),
            title: "Test".to_string(),
        };
        assert!(
            evaluate_manual_close_capture_result(
                &browse_mode,
                &WebBrowserCapturePolicy::BrowseOnly,
                &[],
                true,
            )
            .is_ok()
        );
        assert!(matches!(
            evaluate_manual_close_capture_result(
                &browse_mode,
                &WebBrowserCapturePolicy::BrowseOnly,
                &[],
                false,
            ),
            Err(AuthWebviewError::CaptureEmptyOrIncomplete { .. })
        ));

        let credit_policy = WebBrowserCapturePolicy::EcoAuthCapture {
            target_service: PersistedEcoService::Credit,
        };
        assert!(matches!(
            evaluate_manual_close_capture_result(&browse_mode, &credit_policy, &[], true),
            Err(AuthWebviewError::CaptureEmptyOrIncomplete { .. })
        ));
        let wrong_cookie = StoredCookie {
            name: "_t".to_string(),
            value: "forum_only".to_string(),
            domain: ".linux.do".to_string(),
            path: "/".to_string(),
            secure: true,
            http_only: true,
            expires_at_unix: None,
        };
        assert!(matches!(
            evaluate_manual_close_capture_result(
                &browse_mode,
                &credit_policy,
                &[wrong_cookie],
                true,
            ),
            Err(AuthWebviewError::CaptureEmptyOrIncomplete { .. })
        ));
        let valid_credit = StoredCookie {
            name: linuxdo_core::credentials::EXACT_CREDIT_WIRE_AUTH_COOKIES[0].to_string(),
            value: "credit_sess_1".to_string(),
            domain: "credit.linux.do".to_string(),
            path: "/".to_string(),
            secure: true,
            http_only: true,
            expires_at_unix: None,
        };
        assert!(
            evaluate_manual_close_capture_result(
                &browse_mode,
                &credit_policy,
                std::slice::from_ref(&valid_credit),
                true,
            )
            .is_ok()
        );
        assert!(matches!(
            evaluate_manual_close_capture_result(
                &browse_mode,
                &credit_policy,
                &[valid_credit],
                false,
            ),
            Err(AuthWebviewError::CaptureEmptyOrIncomplete { .. })
        ));

        let cancel_err = anyhow::Error::new(AuthWebviewError::Cancelled {
            reason: "forced".to_string(),
        });
        assert!(is_auth_webview_cancelled_err(&cancel_err));
        let init_err = anyhow::Error::new(AuthWebviewError::InitFailed {
            reason: "missing runtime".to_string(),
        });
        assert!(!is_auth_webview_cancelled_err(&init_err));
    }

    #[test]
    fn eco_webview_gate_enforces_session_slot_and_host_whitelist() {
        let auth_handle = SessionAuthorityHandle::new(SessionAuthoritySnapshot {
            active_site: ForumSite::LinuxDo,
            site_switch_gen: 2,
            session_epoch: 5,
            active_uid: Some(42),
            retired: false,
        });
        let slot_alive = Arc::new(AtomicBool::new(true));
        let slot_alive_cb = Arc::clone(&slot_alive);
        let gate = EcoWebviewGate {
            session_authority: auth_handle.clone(),
            expected_site: ForumSite::LinuxDo,
            expected_site_switch_gen: 2,
            expected_session_epoch: 5,
            expected_uid: 42,
            slot_scope: EcoGateSlotScope::PersistentSlot {
                expected_slot_instance_id: "slot-1".to_string(),
                expected_profile_epoch: 1,
                expected_owner_uid: 42,
                expected_revoke_or_reset_epoch: 0,
                check_slot_valid: Arc::new(move |id, pe, uid, rev| {
                    slot_alive_cb.load(Ordering::Acquire)
                        && id == "slot-1"
                        && pe == 1
                        && uid == 42
                        && rev == 0
                }),
            },
            allowed_hosts: vec![
                "linux.do".to_string(),
                "connect.linux.do".to_string(),
                "credit.linux.do".to_string(),
            ],
        };

        assert!(gate.check_navigation("https://credit.linux.do/home").is_ok());
        assert!(gate.check_navigation("https://connect.linux.do/oauth2/authorize").is_ok());
        assert!(gate.check_navigation("about:blank").is_ok());
        assert!(gate.check_navigation("https://evil-linux.do/phish").is_err());
        assert!(gate.check_navigation("file:///C:/Windows/win.ini").is_err());

        // 槽被撤销立即拦截
        slot_alive.store(false, Ordering::Release);
        assert!(gate.check_navigation("https://credit.linux.do/home").is_err());
        slot_alive.store(true, Ordering::Release);
        assert!(gate.check_navigation("https://credit.linux.do/home").is_ok());

        // 同 UID 重新登录推进 session_epoch 立即拦截
        auth_handle.update(SessionAuthoritySnapshot {
            active_site: ForumSite::LinuxDo,
            site_switch_gen: 2,
            session_epoch: 6,
            active_uid: Some(42),
            retired: false,
        });
        assert!(gate.check_navigation("https://credit.linux.do/home").is_err());

        // 恢复 session_epoch 后停机退役也拦截
        let gate_retired = EcoWebviewGate {
            expected_session_epoch: 6,
            ..gate
        };
        assert!(gate_retired.check_navigation("https://credit.linux.do/").is_ok());
        auth_handle.mark_retired();
        assert!(gate_retired.check_navigation("https://credit.linux.do/").is_err());
    }

    #[test]
    fn webview_sta_registry_cancels_matching_and_waits_bounded() {
        let reg = WebviewStaRegistry::new();
        let cancel_a = Arc::new(AtomicBool::new(false));
        let cancel_b = Arc::new(AtomicBool::new(false));
        let ra = reg.allocate_and_register(
            WebviewStaTag::EcoSession {
                service: Some(PersistedEcoService::Credit),
                owner_uid: 100,
                slot_instance_id: Some("s1".into()),
                profile_epoch: 1,
                session_epoch: 1,
                op_token: 1,
            },
            Arc::clone(&cancel_a),
        );
        let rb = reg.allocate_and_register(
            WebviewStaTag::ExternalBrowser {
                site: ForumSite::LinuxDo,
            },
            Arc::clone(&cancel_b),
        );
        assert_eq!(reg.active_count(), 2);

        reg.force_cancel_matching(|tag| {
            matches!(
                tag,
                WebviewStaTag::EcoSession {
                    owner_uid: 100,
                    ..
                }
            )
        });
        assert!(cancel_a.load(Ordering::Acquire));
        assert!(!cancel_b.load(Ordering::Acquire));
        assert!(!reg.wait_all_exited_bounded(Duration::from_millis(30)));

        drop(ra);
        drop(rb);
        assert!(reg.wait_all_exited_bounded(Duration::from_millis(200)));
        assert_eq!(reg.active_count(), 0);
    }
}
