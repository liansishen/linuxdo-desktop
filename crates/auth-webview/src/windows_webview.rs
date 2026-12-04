//! Windows 原生 Win32 + WebView2 独立 STA 弹窗与两阶段 UDF 释放实现。

use std::{
    cell::{Cell, RefCell},
    mem,
    os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle},
    path::Path,
    rc::Rc,
    sync::{
        Arc, Once,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    time::{Duration, Instant},
};

use anyhow::Result;
use linuxdo_core::{
    credentials::StoredCookie,
    storage_lease::{
        DefaultUdfReleaseHooks, UdfReleasePermit, UdfReleaseTestHooks, UdfReleaseTicket,
        allocate_non_overlapping_udf_dir, next_udf_launch_nonce,
        run_udf_release_worker_with_hooks, update_udf_running_with_permit,
        write_udf_opening_with_permit,
    },
};
use tokio::sync::oneshot;
use tracing::{debug, info, warn};
use webview2_com::{
    BrowserProcessExitedEventHandler, CoreWebView2EnvironmentOptions,
    CreateCoreWebView2ControllerCompletedHandler,
    CreateCoreWebView2EnvironmentCompletedHandler, GetCookiesCompletedHandler,
    Microsoft::Web::WebView2::Win32::*, NavigationCompletedEventHandler,
    NavigationStartingEventHandler, NewWindowRequestedEventHandler, take_pwstr,
};
use windows::{
    Win32::{
        Foundation::{
            E_POINTER, FILETIME, HANDLE, HINSTANCE, HWND, LPARAM, LRESULT, RECT, WAIT_EVENT,
            WAIT_FAILED, WAIT_OBJECT_0, WAIT_TIMEOUT, WPARAM,
        },
        Globalization::GetUserDefaultLocaleName,
        Graphics::Gdi::UpdateWindow,
        System::{
            Com::{COINIT_APARTMENTTHREADED, CoInitializeEx, CoUninitialize},
            LibraryLoader::GetModuleHandleW,
            Threading::{
                CreateEventW, GetProcessTimes, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
                SetEvent,
            },
        },
        UI::{
            HiDpi::GetDpiForWindow,
            Input::KeyboardAndMouse::SetFocus,
            WindowsAndMessaging::{
                CW_USEDEFAULT, CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW,
                GWLP_USERDATA, GetClientRect, GetMessageW, GetSystemMetrics, GetWindowLongPtrW,
                HICON, HWND_MESSAGE, IDC_ARROW, IMAGE_ICON, KillTimer, LR_DEFAULTSIZE, LR_SHARED,
                LoadCursorW, LoadImageW, MSG, MWMO_INPUTAVAILABLE, MsgWaitForMultipleObjectsEx,
                PM_REMOVE, PeekMessageW, PostMessageW, PostQuitMessage, QS_ALLINPUT,
                RegisterClassW, SM_CXSCREEN, SM_CYSCREEN, SW_SHOW, SetTimer, SetWindowLongPtrW,
                SetWindowTextW, ShowWindow, TranslateMessage, WINDOW_EX_STYLE, WM_APP, WM_CLOSE,
                WM_DESTROY, WM_NULL, WM_SIZE, WM_TIMER, WNDCLASSW, WS_EX_NOACTIVATE,
                WS_EX_TOOLWINDOW, WS_OVERLAPPEDWINDOW, WS_POPUP,
            },
        },
    },
};
use windows_core::{Interface as _, PCWSTR, PWSTR, w};

use crate::{
    AuthMode, AuthResult, AuthWebviewError, CF_SILENT_CANCELLED_PREFIX, EcoWebviewGate,
    StaRegistryRegistration, WebBrowserCapturePolicy, WebviewSessionConfig, WebviewStaTag,
    evaluate_manual_close_capture_result, extract_url_origin, find_cookie_value,
    build_webview_browser_arguments, should_finish_cf_challenge, should_finish_login,
    target_url_for_mode,
};

const WINDOW_CLASS_NAME: PCWSTR = w!("LinuxdoWebView2AuthWindow");
const STA_MSG_WINDOW_CLASS_NAME: PCWSTR = w!("LinuxdoWebView2StaMessageWindow");
const AUTH_POLL_TIMER_ID: usize = 1;
const AUTH_POLL_INTERVAL_MS: u32 = 1200;
const CF_SILENT_POLL_INTERVAL_MS: u32 = 800;
const PHASE_B_RELEASE_BUDGET: Duration = Duration::from_millis(1500);

/// 外部强制取消消息（停机退场、切号/登出/401 撤销或生态槽失效），物理隔离用户手动 `WM_CLOSE`。
pub(crate) const WM_APP_FORCE_CANCEL: u32 = WM_APP + 101;
/// Phase B 辅助唤醒消息（仅匹配当前 `(sta_instance_id, launch_nonce)` 且回查 `ticket.is_terminal()`）。
const WM_APP_UDF_RELEASE_DONE: u32 = WM_APP + 102;

static REGISTER_CLASS: Once = Once::new();
static REGISTER_STA_MSG_CLASS: Once = Once::new();

/// 向独立 STA 宿主窗口发送非阻塞强制取消消息（绝不使用 `SendMessageW`）。
pub(crate) fn post_force_cancel_message(hwnd_raw: isize) {
    if hwnd_raw == 0 {
        return;
    }
    let hwnd = HWND(hwnd_raw as *mut core::ffi::c_void);
    unsafe {
        let _ = PostMessageW(Some(hwnd), WM_APP_FORCE_CANCEL, WPARAM(0), LPARAM(0));
    }
}

/// COM 生命周期守卫，确保退出 STA 线程前配对调用 `CoUninitialize`。
struct ComGuard;

impl ComGuard {
    fn init_sta() -> Result<Self> {
        unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) }
            .ok()
            .map_err(|err| {
                anyhow::Error::new(AuthWebviewError::InitFailed {
                    reason: format!("初始化 WebView2 STA COM 套件失败: {err}"),
                })
            })?;
        Ok(Self)
    }
}

impl Drop for ComGuard {
    fn drop(&mut self) {
        unsafe {
            CoUninitialize();
        }
    }
}

/// Phase A 一次性结果交付目标：支持独立 OS STA 的 `oneshot` 通道或同线程兼容槽。
enum ResultDelivery {
    Oneshot(Option<oneshot::Sender<Result<AuthResult>>>),
    SyncSlot(Rc<RefCell<Option<Result<AuthResult>>>>),
}

impl ResultDelivery {
    fn send_once(&mut self, result: Result<AuthResult>) {
        match self {
            Self::Oneshot(slot) => {
                if let Some(tx) = slot.take() {
                    let _ = tx.send(result);
                }
            }
            Self::SyncSlot(slot) => {
                let mut g = slot.borrow_mut();
                if g.is_none() {
                    *g = Some(result);
                }
            }
        }
    }
}

/// 贯穿 UI 宿主窗口与独立 STA 消息泵之间的阶段协调状态（零跨线程竞争）。
struct PhaseShared {
    phase_a_done: Cell<bool>,
    runtime_exited: Cell<bool>,
    expected_browser_pid: Cell<Option<u32>>,
    sta_instance_id: u64,
    launch_nonce: u64,
    sta_msg_hwnd: HWND,
}

impl PhaseShared {
    fn new(sta_instance_id: u64, launch_nonce: u64, sta_msg_hwnd: HWND) -> Rc<Self> {
        Rc::new(Self {
            phase_a_done: Cell::new(false),
            runtime_exited: Cell::new(false),
            expected_browser_pid: Cell::new(None),
            sta_instance_id,
            launch_nonce,
            sta_msg_hwnd,
        })
    }
}

fn is_gate_authority_valid(eco_gate: &Option<Arc<EcoWebviewGate>>) -> bool {
    eco_gate.as_ref().is_none_or(|g| g.is_authority_valid())
}

fn check_gate_navigation(eco_gate: &Option<Arc<EcoWebviewGate>>, uri: &str) -> bool {
    eco_gate
        .as_ref()
        .is_none_or(|g| g.check_navigation(uri).is_ok())
}

struct PopupState {
    hwnd: HWND,
    site_origin: String,
    cookie_scope_origin: String,
    mode: AuthMode,
    capture_policy: WebBrowserCapturePolicy,
    controller: ICoreWebView2Controller,
    webview: ICoreWebView2,
    user_agent: String,
    accept_language: String,
    initial_t: Option<String>,
    initial_cf: Option<String>,
    navigations_completed: u32,
    sampling_in_flight: bool,
    closing: bool,
    finished: Option<Result<AuthResult>>,
    cancel: Arc<AtomicBool>,
    eco_gate: Option<Arc<EcoWebviewGate>>,
    started_at: Instant,
    silent_timeout: Option<Duration>,
    nav_starting_token: i64,
    nav_completed_token: i64,
    new_window_token: i64,
    delivery: ResultDelivery,
    phase_shared: Rc<PhaseShared>,
}

impl PopupState {
    fn mark_cancelled_and_destroy(state_rc: &Rc<RefCell<Self>>, reason: impl Into<String>) {
        let reason_str = reason.into();
        let hwnd = {
            let mut s = state_rc.borrow_mut();
            if s.finished.is_none() {
                let err = if s.mode.is_silent_hidden()
                    && !reason_str.contains(CF_SILENT_CANCELLED_PREFIX)
                {
                    AuthWebviewError::Cancelled {
                        reason: format!("{CF_SILENT_CANCELLED_PREFIX} {reason_str}"),
                    }
                } else {
                    AuthWebviewError::Cancelled { reason: reason_str }
                };
                s.finished = Some(Err(anyhow::Error::new(err)));
            }
            s.hwnd
        };
        unsafe {
            let _ = KillTimer(Some(hwnd), AUTH_POLL_TIMER_ID);
            let _ = DestroyWindow(hwnd);
        }
    }

    fn maybe_abort_external_or_silent(state_rc: &Rc<RefCell<Self>>) -> bool {
        enum AbortAction {
            AlreadyFinished,
            Cancelled(String),
            SilentTimedOut(u64),
            Continue,
        }

        let action = {
            let s = state_rc.borrow();
            if s.finished.is_some() {
                AbortAction::AlreadyFinished
            } else if s.cancel.load(Ordering::Acquire) {
                AbortAction::Cancelled("外部请求取消 WebView2 会话".to_string())
            } else if !is_gate_authority_valid(&s.eco_gate) {
                AbortAction::Cancelled("主站会话或生态槽权威已失效".to_string())
            } else if s.mode.is_silent_hidden()
                && s.silent_timeout
                    .is_some_and(|limit| s.started_at.elapsed() >= limit)
            {
                let timeout_secs = match s.mode {
                    AuthMode::CfChallengeSilent { timeout_secs, .. } => timeout_secs,
                    _ => 15,
                };
                AbortAction::SilentTimedOut(timeout_secs)
            } else {
                AbortAction::Continue
            }
        };

        match action {
            AbortAction::AlreadyFinished => true,
            AbortAction::Cancelled(reason) => {
                Self::mark_cancelled_and_destroy(state_rc, reason);
                true
            }
            AbortAction::SilentTimedOut(timeout_secs) => {
                let hwnd = {
                    let mut s = state_rc.borrow_mut();
                    if s.finished.is_none() {
                        s.finished =
                            Some(Err(anyhow::Error::new(AuthWebviewError::SilentTimeout {
                                timeout_secs,
                            })));
                    }
                    s.hwnd
                };
                unsafe {
                    let _ = KillTimer(Some(hwnd), AUTH_POLL_TIMER_ID);
                    let _ = DestroyWindow(hwnd);
                }
                true
            }
            AbortAction::Continue => false,
        }
    }

    fn finish_with_manual_close_failure(state_rc: &Rc<RefCell<Self>>, cookie_read_ok: bool) {
        let hwnd = {
            let mut s = state_rc.borrow_mut();
            s.sampling_in_flight = false;
            if s.finished.is_none() {
                match evaluate_manual_close_capture_result(
                    &s.mode,
                    &s.capture_policy,
                    &[],
                    cookie_read_ok,
                ) {
                    Ok(()) => {
                        s.finished = Some(Ok(AuthResult {
                            site_origin: s.site_origin.clone(),
                            user_agent: s.user_agent.clone(),
                            cookies: Vec::new(),
                            completed_automatically: false,
                            cf_clearance_refreshed: false,
                            accept_language: Some(s.accept_language.clone()),
                        }));
                    }
                    Err(err) => {
                        s.finished = Some(Err(anyhow::Error::new(err)));
                    }
                }
            }
            s.hwnd
        };
        unsafe {
            let _ = KillTimer(Some(hwnd), AUTH_POLL_TIMER_ID);
            let _ = DestroyWindow(hwnd);
        }
    }

    fn inspect_and_maybe_finish(state_rc: &Rc<RefCell<Self>>, manual_close: bool) {
        if Self::maybe_abort_external_or_silent(state_rc) {
            return;
        }
        let (webview, cookie_scope_origin, is_web_browser, should_run_poll) = {
            let mut s = state_rc.borrow_mut();
            let is_web_browser = matches!(s.mode, AuthMode::WebBrowser { .. });
            let is_html_viewer = matches!(s.mode, AuthMode::HtmlViewer { .. });
            if s.finished.is_some() || is_html_viewer || (is_web_browser && !manual_close) {
                return;
            }
            if s.sampling_in_flight {
                // 若首次 WM_CLOSE 恰遇已在途的自动采样，保持 s.closing = true 即可；
                // 待正在飞的 GetCookies 回调返回后自动在 `if manual_close || s.closing` 分支收敛。
                return;
            }
            s.sampling_in_flight = true;
            (
                s.webview.clone(),
                s.cookie_scope_origin.clone(),
                is_web_browser,
                true,
            )
        };
        if !should_run_poll {
            return;
        }

        let Ok(webview2) = webview.cast::<ICoreWebView2_2>() else {
            let mut s = state_rc.borrow_mut();
            s.sampling_in_flight = false;
            if manual_close || s.closing {
                drop(s);
                Self::finish_with_manual_close_failure(state_rc, false);
            }
            return;
        };

        let Ok(cookie_mgr) = (unsafe { webview2.CookieManager() }) else {
            let mut s = state_rc.borrow_mut();
            s.sampling_in_flight = false;
            if manual_close || s.closing {
                drop(s);
                Self::finish_with_manual_close_failure(state_rc, false);
            }
            return;
        };

        let state_weak = Rc::downgrade(state_rc);
        let origin_wide_opt = if is_web_browser {
            // 传入 NULL URI 导出当前 WebView2 Profile 下的全部站点 Cookie（含 Connect 与子站 OAuth Cookie）
            None
        } else {
            Some(to_wide_null(&cookie_scope_origin))
        };
        let fallback_domain = {
            let host = extract_host(&cookie_scope_origin);
            if host.is_empty() {
                ".linux.do".to_string()
            } else {
                format!(".{host}")
            }
        };
        let handler = GetCookiesCompletedHandler::create(Box::new(move |error_code, list| {
            let Some(state_rc) = state_weak.upgrade() else {
                return Ok(());
            };
            let cookie_read_ok = error_code.is_ok();
            let cookies = if cookie_read_ok {
                list.map(|l| read_cookie_list(&l, &fallback_domain))
                    .unwrap_or_default()
            } else {
                Vec::new()
            };

            let mut s = state_rc.borrow_mut();
            s.sampling_in_flight = false;
            if s.finished.is_some() {
                return Ok(());
            }
            if s.cancel.load(Ordering::Acquire) || !is_gate_authority_valid(&s.eco_gate) {
                drop(s);
                Self::mark_cancelled_and_destroy(
                    &state_rc,
                    "采样期间会话权威已变更或收到强制取消信号",
                );
                return Ok(());
            }

            let curr_url = read_webview_source(&s.webview);
            if !curr_url.is_empty() && !check_gate_navigation(&s.eco_gate, &curr_url) {
                drop(s);
                Self::mark_cancelled_and_destroy(&state_rc, "当前页面 URL 未通过生态导航门禁");
                return Ok(());
            }
            let curr_title = read_webview_title(&s.webview);

            let auto_done = if cookie_read_ok {
                match &s.mode {
                    AuthMode::Login => should_finish_login(
                        s.initial_t.as_deref(),
                        &cookies,
                        &curr_url,
                        &curr_title,
                        &s.site_origin,
                        s.navigations_completed,
                    ),
                    AuthMode::CfChallenge { .. } | AuthMode::CfChallengeSilent { .. } => {
                        should_finish_cf_challenge(
                            s.initial_cf.as_deref(),
                            &cookies,
                            &curr_url,
                            &curr_title,
                            &s.site_origin,
                            s.navigations_completed,
                        )
                    }
                    AuthMode::WebBrowser { .. } | AuthMode::HtmlViewer { .. } => false,
                }
            } else {
                false
            };

            let curr_cf = find_cookie_value(&cookies, "cf_clearance");
            let cf_clearance_refreshed =
                curr_cf.is_some() && s.initial_cf.as_deref() != curr_cf;

            if auto_done {
                info!(
                    url = %curr_url,
                    cookie_count = cookies.len(),
                    has_cf = curr_cf.is_some(),
                    cf_refreshed = cf_clearance_refreshed,
                    navigations = s.navigations_completed,
                    "WebView2 认证/过盾已自动完成"
                );
                let result = AuthResult {
                    site_origin: s.site_origin.clone(),
                    user_agent: s.user_agent.clone(),
                    cookies,
                    completed_automatically: true,
                    cf_clearance_refreshed,
                    accept_language: Some(s.accept_language.clone()),
                };
                s.finished = Some(Ok(result));
                let hwnd = s.hwnd;
                drop(s);
                unsafe {
                    let _ = KillTimer(Some(hwnd), AUTH_POLL_TIMER_ID);
                    let _ = DestroyWindow(hwnd);
                }
                return Ok(());
            }

            if manual_close || s.closing {
                let result = match evaluate_manual_close_capture_result(
                    &s.mode,
                    &s.capture_policy,
                    &cookies,
                    cookie_read_ok,
                ) {
                    Ok(()) => {
                        if matches!(s.mode, AuthMode::WebBrowser { .. }) {
                            info!(
                                cookie_count = cookies.len(),
                                has_cf_clearance = curr_cf.is_some(),
                                cf_refreshed = cf_clearance_refreshed,
                                "内置浏览器已同步最终 Cookie 快照"
                            );
                        }
                        Ok(AuthResult {
                            site_origin: s.site_origin.clone(),
                            user_agent: s.user_agent.clone(),
                            cookies,
                            completed_automatically: false,
                            cf_clearance_refreshed,
                            accept_language: Some(s.accept_language.clone()),
                        })
                    }
                    Err(err) => Err(anyhow::Error::new(err)),
                };
                s.finished = Some(result);
                let hwnd = s.hwnd;
                drop(s);
                unsafe {
                    let _ = KillTimer(Some(hwnd), AUTH_POLL_TIMER_ID);
                    let _ = DestroyWindow(hwnd);
                }
            }

            Ok(())
        }));

        let origin_pcwstr = origin_wide_opt
            .as_ref()
            .map(|w| PCWSTR::from_raw(w.as_ptr()))
            .unwrap_or(PCWSTR::null());
        if let Err(err) = unsafe { cookie_mgr.GetCookies(origin_pcwstr, &handler) } {
            warn!("调用 GetCookies 失败: {err:?}");
            let mut s = state_rc.borrow_mut();
            s.sampling_in_flight = false;
            if manual_close || s.closing {
                drop(s);
                Self::finish_with_manual_close_failure(state_rc, false);
            }
        }
    }
}

/// 兼容旧签名的同线程同步启动入口（无共享租约/登记表/生态门禁，仅用于尚在迁移期的旧调用）。
pub(crate) fn run_webview_auth_win32(
    site_origin: &str,
    mode: AuthMode,
    user_data_dir: &Path,
    proxy_url: Option<&str>,
    injected_cookies: &[StoredCookie],
    cancel: Arc<AtomicBool>,
) -> Result<AuthResult> {
    let config = WebviewSessionConfig {
        site_origin: site_origin.to_string(),
        mode,
        capture_policy: WebBrowserCapturePolicy::BrowseOnly,
        base_udf_dir: user_data_dir.to_path_buf(),
        writer_capability: None,
        proxy_url: proxy_url.map(str::to_string),
        ignore_cert_spki_list: None,
        initial_cookies: injected_cookies.to_vec(),
        cancel,
        cooldown_delay: Duration::ZERO,
        eco_gate: None,
        registry: None,
        sta_tag: WebviewStaTag::HtmlPreview,
    };
    let dummy_reg = StaRegistryRegistration::dummy(1);
    let slot = Rc::new(RefCell::new(None));
    let delivery = ResultDelivery::SyncSlot(Rc::clone(&slot));
    run_webview_sta_core(config, 1, &dummy_reg, delivery);
    slot.borrow_mut()
        .take()
        .unwrap_or_else(|| Err(anyhow::Error::new(AuthWebviewError::InitFailed {
            reason: "WebView2 认证窗口未产出结果即退出".to_string(),
        })))
}

/// 独立 OS STA 线程运行入口：Phase A 一次性经 `oneshot` 立即交付，Phase B 在线程内自驱收尾。
pub(crate) fn run_webview_sta_session_win32(
    config: WebviewSessionConfig,
    sta_instance_id: u64,
    registration: &StaRegistryRegistration,
    result_tx: oneshot::Sender<Result<AuthResult>>,
) {
    let delivery = ResultDelivery::Oneshot(Some(result_tx));
    run_webview_sta_core(config, sta_instance_id, registration, delivery);
}

fn wait_cooldown_cancellable(config: &WebviewSessionConfig) -> bool {
    if config.cooldown_delay.is_zero() {
        return true;
    }
    let deadline = Instant::now() + config.cooldown_delay;
    loop {
        if config.cancel.load(Ordering::Acquire) || !is_gate_authority_valid(&config.eco_gate) {
            return false;
        }
        let rem = deadline.saturating_duration_since(Instant::now());
        if rem.is_zero() {
            return true;
        }
        std::thread::sleep(rem.min(Duration::from_millis(25)));
    }
}

fn run_webview_sta_core(
    config: WebviewSessionConfig,
    sta_instance_id: u64,
    registration: &StaRegistryRegistration,
    mut delivery: ResultDelivery,
) {
    if !wait_cooldown_cancellable(&config) {
        delivery.send_once(Err(anyhow::Error::new(AuthWebviewError::Cancelled {
            reason: "启动前等待期内已被取消或权威失效".to_string(),
        })));
        return;
    }

    if !is_gate_authority_valid(&config.eco_gate) {
        delivery.send_once(Err(anyhow::Error::new(AuthWebviewError::Cancelled {
            reason: "主站会话或生态槽权威已失效".to_string(),
        })));
        return;
    }

    // 1. 若配置了共享用户写能力句柄，先取得长期 STA 租约并写入 Opening 占位（绝不在无租约下改写共享 UDF）
    let (sta_lease_hold, effective_udf_dir, launch_nonce, mut release_permit) =
        match config.writer_capability.as_ref() {
            Some(cap) => {
                let Some(lease_hold) = cap.try_acquire_sta_lease() else {
                    delivery.send_once(Err(anyhow::Error::new(
                        AuthWebviewError::LeaseUnavailable {
                            reason: "写者能力已退役，拒绝打开共享 WebView2 UDF".to_string(),
                        },
                    )));
                    return;
                };
                let (udf_dir, nonce) = match cap.try_begin_write() {
                    Some(permit) => {
                        let dir = allocate_non_overlapping_udf_dir(
                            &config.base_udf_dir,
                            permit.udf_registry_dir(),
                        );
                        let nonce = next_udf_launch_nonce();
                        if let Err(err) = write_udf_opening_with_permit(&permit, &dir, nonce) {
                            delivery.send_once(Err(anyhow::Error::new(
                                AuthWebviewError::InitFailed {
                                    reason: format!("写入 WebView2 UDF Opening 占位失败: {err}"),
                                },
                            )));
                            return;
                        }
                        (dir, nonce)
                    }
                    None => {
                        delivery.send_once(Err(anyhow::Error::new(
                            AuthWebviewError::LeaseUnavailable {
                                reason: "写者能力在初始化前夕已退役".to_string(),
                            },
                        )));
                        return;
                    }
                };
                let rel_permit = lease_hold.issue_release_permit(udf_dir.clone(), nonce);
                (Some(lease_hold), udf_dir, nonce, Some(rel_permit))
            }
            None => (
                None,
                config.base_udf_dir.clone(),
                next_udf_launch_nonce(),
                None,
            ),
        };

    // 以下作用域保证全部 COM / HWND / ComGuard 在 drop(sta_lease_hold) 之前完成释放
    {
        let _com = match ComGuard::init_sta() {
            Ok(g) => g,
            Err(err) => {
                delivery.send_once(Err(err));
                return;
            }
        };

        if let Err(err) = std::fs::create_dir_all(&effective_udf_dir) {
            delivery.send_once(Err(anyhow::Error::new(AuthWebviewError::InitFailed {
                reason: format!("创建 WebView2 用户数据目录失败: {err}"),
            })));
            return;
        }

        register_window_class();
        register_sta_msg_window_class();

        let sta_msg_hwnd = match create_sta_msg_window() {
            Ok(h) => h,
            Err(err) => {
                delivery.send_once(Err(err));
                return;
            }
        };
        let hwnd = match create_auth_window(&config.mode) {
            Ok(h) => h,
            Err(err) => {
                unsafe {
                    let _ = DestroyWindow(sta_msg_hwnd);
                }
                delivery.send_once(Err(err));
                return;
            }
        };
        registration.attach_hwnd(hwnd.0 as isize, &config.cancel);

        let user_data_str = effective_udf_dir.to_string_lossy().to_string();
        let environment = match create_environment(
            &user_data_str,
            config.proxy_url.as_deref(),
            config.ignore_cert_spki_list.as_deref(),
        ) {
            Ok(env) => env,
            Err(err) => {
                unsafe {
                    let _ = DestroyWindow(hwnd);
                    let _ = DestroyWindow(sta_msg_hwnd);
                }
                delivery.send_once(Err(err));
                return;
            }
        };

        let phase_shared = PhaseShared::new(sta_instance_id, launch_nonce, sta_msg_hwnd);
        let env5_sub = subscribe_browser_process_exited(&environment, Rc::clone(&phase_shared));

        let controller = match create_controller(&environment, hwnd) {
            Ok(c) => c,
            Err(err) => {
                cleanup_sta_environment(env5_sub, environment, sta_msg_hwnd);
                unsafe {
                    let _ = DestroyWindow(hwnd);
                }
                delivery.send_once(Err(err));
                return;
            }
        };
        let webview = match unsafe { controller.CoreWebView2() } {
            Ok(w) => w,
            Err(err) => {
                unsafe {
                    let _ = controller.Close();
                }
                drop(controller);
                cleanup_sta_environment(env5_sub, environment, sta_msg_hwnd);
                unsafe {
                    let _ = DestroyWindow(hwnd);
                }
                delivery.send_once(Err(anyhow::Error::new(AuthWebviewError::InitFailed {
                    reason: format!("获取 CoreWebView2 实例失败: {err}"),
                })));
                return;
            }
        };

        // 读取真实浏览器主进程 PID 并推进 Opening -> Running
        let browser_pid = read_browser_process_id(&webview);
        if let Some(pid) = browser_pid {
            phase_shared.expected_browser_pid.set(Some(pid));
            if let Some(ref cap) = config.writer_capability {
                if let Some(permit) = cap.try_begin_write() {
                    let start_time = read_process_creation_time_filetime(pid);
                    if let Err(err) = update_udf_running_with_permit(
                        &permit,
                        &effective_udf_dir,
                        launch_nonce,
                        pid,
                        start_time,
                    ) {
                        warn!(error = %err, "推进 WebView2 UDF 状态至 Running 失败，终止本次会话");
                        config.cancel.store(true, Ordering::Release);
                    }
                } else {
                    config.cancel.store(true, Ordering::Release);
                }
            }
        } else {
            warn!("未能读取 CoreWebView2 BrowserProcessId");
        }

        sync_controller_bounds(hwnd, &controller);
        unsafe {
            let _ = controller.SetIsVisible(true);
        }

        let user_agent = read_user_agent(&webview).unwrap_or_else(|| {
            "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36 Edg/131.0.0.0".to_string()
        });
        let accept_language = detect_system_accept_language();

        let nav_target_url = target_url_for_mode(&config.site_origin, &config.mode);
        let normalized_site_origin = config.site_origin.trim_end_matches('/').to_string();
        let cookie_scope_origin = if config.mode.is_cf_challenge() {
            extract_url_origin(&nav_target_url)
                .unwrap_or_else(|| normalized_site_origin.clone())
        } else {
            normalized_site_origin.clone()
        };

        if config.mode.is_cf_challenge() {
            let existing =
                read_initial_cookies_blocking(&webview, &cookie_scope_origin).unwrap_or_default();
            clear_cf_clearance_cookie(&webview, &cookie_scope_origin, &existing);
        }
        if !config.initial_cookies.is_empty()
            && matches!(
                config.mode,
                AuthMode::CfChallenge { .. }
                    | AuthMode::CfChallengeSilent { .. }
                    | AuthMode::WebBrowser { .. }
            )
        {
            inject_cookies_into_webview(&webview, &config.site_origin, &config.initial_cookies);
        }

        let (_initial_cookies, initial_t, initial_cf) = match &config.mode {
            AuthMode::HtmlViewer { .. } => (Vec::new(), None, None),
            AuthMode::WebBrowser { .. } => {
                let _ = read_initial_cookies_blocking(&webview, &config.site_origin);
                (Vec::new(), None, None)
            }
            _ => {
                let cookies = read_initial_cookies_blocking(&webview, &cookie_scope_origin)
                    .unwrap_or_default();
                let init_t = find_cookie_value(&cookies, "_t").map(str::to_string);
                let init_cf = find_cookie_value(&cookies, "cf_clearance").map(str::to_string);
                (cookies, init_t, init_cf)
            }
        };
        let silent_timeout = match &config.mode {
            AuthMode::CfChallengeSilent { timeout_secs, .. } => {
                Some(Duration::from_secs((*timeout_secs).clamp(4, 30)))
            }
            _ => None,
        };

        let mode_clone = config.mode.clone();
        let eco_gate_clone = config.eco_gate.clone();
        let cancel_clone = Arc::clone(&config.cancel);

        let state = Rc::new(RefCell::new(PopupState {
            hwnd,
            site_origin: normalized_site_origin,
            cookie_scope_origin,
            mode: config.mode,
            capture_policy: config.capture_policy,
            controller,
            webview: webview.clone(),
            user_agent,
            accept_language,
            initial_t,
            initial_cf,
            navigations_completed: 0,
            sampling_in_flight: false,
            closing: false,
            finished: None,
            cancel: config.cancel,
            eco_gate: config.eco_gate,
            started_at: Instant::now(),
            silent_timeout,
            nav_starting_token: 0,
            nav_completed_token: 0,
            new_window_token: 0,
            delivery,
            phase_shared: Rc::clone(&phase_shared),
        }));

        let raw_ptr = Rc::into_raw(state.clone());
        unsafe {
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, raw_ptr as isize);
        }

        // 绑定 NavigationStarting：拦截失效/非白名单导航跳转
        let nav_start_weak = Rc::downgrade(&state);
        let nav_starting_handler = NavigationStartingEventHandler::create(Box::new(move |_sender, args| {
            let Some(args) = args else {
                return Ok(());
            };
            let Some(state_rc) = nav_start_weak.upgrade() else {
                let _ = unsafe { args.SetCancel(true) };
                return Ok(());
            };
            let mut uri_pw = PWSTR::null();
            let target_uri = if unsafe { args.Uri(&mut uri_pw) }.is_ok() {
                take_pwstr(uri_pw)
            } else {
                String::new()
            };
            let allowed = {
                let s = state_rc.borrow();
                !s.cancel.load(Ordering::Acquire) && check_gate_navigation(&s.eco_gate, &target_uri)
            };
            if !allowed {
                let _ = unsafe { args.SetCancel(true) };
                state_rc.borrow().cancel.store(true, Ordering::Release);
                post_force_cancel_message(hwnd.0 as isize);
            }
            Ok(())
        }));
        let mut nav_starting_token = 0_i64;
        if let Err(err) = unsafe { webview.add_NavigationStarting(&nav_starting_handler, &mut nav_starting_token) } {
            PopupState::mark_cancelled_and_destroy(&state, format!("注册 NavigationStarting 失败: {err}"));
        } else {
            state.borrow_mut().nav_starting_token = nav_starting_token;
        }

        // 绑定 NavigationCompleted 回调
        let nav_weak = Rc::downgrade(&state);
        let nav_handler = NavigationCompletedEventHandler::create(Box::new(move |_sender, _args| {
            if let Some(state_rc) = nav_weak.upgrade() {
                if PopupState::maybe_abort_external_or_silent(&state_rc) {
                    return Ok(());
                }
                {
                    let mut s = state_rc.borrow_mut();
                    s.navigations_completed = s.navigations_completed.saturating_add(1);
                }
                PopupState::inspect_and_maybe_finish(&state_rc, false);
            }
            Ok(())
        }));
        let mut nav_completed_token = 0_i64;
        if let Err(err) = unsafe { webview.add_NavigationCompleted(&nav_handler, &mut nav_completed_token) } {
            PopupState::mark_cancelled_and_destroy(&state, format!("注册 NavigationCompleted 失败: {err}"));
        } else {
            state.borrow_mut().nav_completed_token = nav_completed_token;
        }

        // 绑定 NewWindowRequested：核验门禁与宿主白名单后再决定是否在当前窗口承接导航
        let nw_state_weak = Rc::downgrade(&state);
        let nw_webview = webview.clone();
        let new_window_handler =
            NewWindowRequestedEventHandler::create(Box::new(move |_sender, args| {
                let Some(args) = args else {
                    return Ok(());
                };
                let mut uri_pw = PWSTR::null();
                if unsafe { args.Uri(&mut uri_pw) }.is_ok() {
                    let target_uri = take_pwstr(uri_pw);
                    let trimmed = target_uri.trim();
                    let lower = trimmed.to_ascii_lowercase();
                    if lower.starts_with("http://") || lower.starts_with("https://") {
                        let _ = unsafe { args.SetHandled(true) };
                        let allowed = nw_state_weak.upgrade().is_some_and(|st| {
                            let s = st.borrow();
                            !s.cancel.load(Ordering::Acquire)
                                && check_gate_navigation(&s.eco_gate, trimmed)
                        });
                        if allowed {
                            let wide = to_wide_null(trimmed);
                            let _ = unsafe { nw_webview.Navigate(PCWSTR::from_raw(wide.as_ptr())) };
                        } else if let Some(st) = nw_state_weak.upgrade() {
                            st.borrow().cancel.store(true, Ordering::Release);
                            post_force_cancel_message(hwnd.0 as isize);
                        }
                    }
                }
                Ok(())
            }));
        let mut new_window_token = 0_i64;
        if let Err(err) = unsafe { webview.add_NewWindowRequested(&new_window_handler, &mut new_window_token) } {
            PopupState::mark_cancelled_and_destroy(&state, format!("注册 NewWindowRequested 失败: {err}"));
        } else {
            state.borrow_mut().new_window_token = new_window_token;
        }

        if !matches!(
            mode_clone,
            AuthMode::WebBrowser { .. } | AuthMode::HtmlViewer { .. }
        ) {
            let poll_ms = if mode_clone.is_silent_hidden() {
                CF_SILENT_POLL_INTERVAL_MS
            } else {
                AUTH_POLL_INTERVAL_MS
            };
            unsafe {
                let _ = SetTimer(Some(hwnd), AUTH_POLL_TIMER_ID, poll_ms, None);
            }
        }

        // 释放局部 COM 强引用：此后仅 PopupState 与事件处理器持有 webview
        drop(webview);

        // 初始导航前最后一刻再次验证 cancel_flag 与 EcoWebviewGate
        let initial_allowed = !cancel_clone.load(Ordering::Acquire)
            && match &mode_clone {
                AuthMode::HtmlViewer { .. } => is_gate_authority_valid(&eco_gate_clone),
                _ => check_gate_navigation(&eco_gate_clone, &nav_target_url),
            };

        if !initial_allowed {
            PopupState::mark_cancelled_and_destroy(&state, "初始导航前会话或生态槽门禁校验未通过");
        } else {
            let nav_res = match &mode_clone {
                AuthMode::HtmlViewer { html, .. } => {
                    let html_wide = to_wide_null(html);
                    unsafe {
                        state
                            .borrow()
                            .webview
                            .NavigateToString(PCWSTR::from_raw(html_wide.as_ptr()))
                    }
                }
                _ => {
                    let url_wide = to_wide_null(&nav_target_url);
                    unsafe {
                        state
                            .borrow()
                            .webview
                            .Navigate(PCWSTR::from_raw(url_wide.as_ptr()))
                    }
                }
            };
            if let Err(err) = nav_res {
                let hwnd_now = {
                    let mut s = state.borrow_mut();
                    if s.finished.is_none() {
                        s.finished = Some(Err(anyhow::Error::new(AuthWebviewError::InitFailed {
                            reason: format!("WebView2 初始导航失败: {err}"),
                        })));
                    }
                    s.hwnd
                };
                unsafe {
                    let _ = DestroyWindow(hwnd_now);
                }
            } else if !mode_clone.is_silent_hidden() {
                unsafe {
                    let _ = ShowWindow(hwnd, SW_SHOW);
                    let _ = UpdateWindow(hwnd);
                    let _ = SetFocus(Some(hwnd));
                }
            }
        }

        // 在进入消息循环前 drop 掉外层对 `state` 的强引用；窗口生命周期只由 GWLP_USERDATA + COM weak 维护，
        // 一旦 WM_DESTROY 运行，PopupState 与 Controller/WebView2 引用立即归零释放。
        drop(state);

        // Phase A：保持 Win32 STA 消息泵运转直到 UI 宿主窗口完成关闭与结果交付
        let mut msg = MSG::default();
        while !phase_shared.phase_a_done.get() {
            let ret = unsafe { GetMessageW(&mut msg, None, 0, 0).0 };
            if ret <= 0 {
                break;
            }
            unsafe {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
            if !phase_shared.phase_a_done.get()
                && (cancel_clone.load(Ordering::Acquire) || !is_gate_authority_valid(&eco_gate_clone))
            {
                post_force_cancel_message(hwnd.0 as isize);
            }
        }

        // Phase B：等待真实匹配的 BrowserProcessExited 事件证明 Runtime 释放 UDF 后，再走有界收尾写协议
        if let (Some(_env5), Some(permit)) = (env5_sub.as_ref(), release_permit.take())
            && phase_shared.expected_browser_pid.get().is_some()
        {
            while !phase_shared.runtime_exited.get() {
                let ret = unsafe { GetMessageW(&mut msg, None, 0, 0).0 };
                if ret <= 0 {
                    break;
                }
                unsafe {
                    let _ = TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                }
            }
            if phase_shared.runtime_exited.get() {
                let _ = drive_phase_b_release_wait_with_hooks(
                    sta_instance_id,
                    permit,
                    PHASE_B_RELEASE_BUDGET,
                    Some(sta_msg_hwnd),
                    Box::new(|| Box::new(DefaultUdfReleaseHooks)),
                    |_, _| {},
                );
            } else {
                warn!("STA 消息循环在未收到匹配 BrowserProcessExited 前终止，保留 UDF 为 Unknown");
                drop(permit);
            }
        }

        // 收尾清理：先退订并释放 Environment5 -> 销毁隐藏消息窗口 -> STA 线程自己发出并排空 PostQuitMessage(0)
        cleanup_sta_environment(env5_sub, environment, sta_msg_hwnd);
        unsafe {
            PostQuitMessage(0);
            let mut drain_msg = MSG::default();
            while PeekMessageW(&mut drain_msg, None, 0, 0, PM_REMOVE).as_bool() {}
        }
    }

    // 最终在此释放 STA 长期租约持有证，确保全部 COM 对象与 ComGuard 已彻底销毁
    drop(sta_lease_hold);
}

fn subscribe_browser_process_exited(
    environment: &ICoreWebView2Environment,
    phase_shared: Rc<PhaseShared>,
) -> Option<(ICoreWebView2Environment5, i64)> {
    let env5: ICoreWebView2Environment5 = match environment.cast() {
        Ok(e) => e,
        Err(err) => {
            warn!(error = %err, "当前 WebView2 Runtime 不支持 ICoreWebView2Environment5");
            return None;
        }
    };
    let weak_phase = Rc::downgrade(&phase_shared);
    let handler = BrowserProcessExitedEventHandler::create(Box::new(move |_sender, args| {
        let Some(shared) = weak_phase.upgrade() else {
            return Ok(());
        };
        let exited_pid = args
            .and_then(|a| {
                let mut pid = 0_u32;
                unsafe { a.BrowserProcessId(&mut pid) }.ok().map(|()| pid)
            });
        let expected_pid = shared.expected_browser_pid.get();
        if let (Some(exp), Some(actual)) = (expected_pid, exited_pid)
            && exp == actual
        {
            shared.runtime_exited.set(true);
            unsafe {
                let _ = PostMessageW(
                    Some(shared.sta_msg_hwnd),
                    WM_APP_UDF_RELEASE_DONE,
                    WPARAM(shared.sta_instance_id as usize),
                    LPARAM(shared.launch_nonce as isize),
                );
            }
        } else {
            debug!(
                expected_pid = ?expected_pid,
                exited_pid = ?exited_pid,
                "收到与当前期望 PID 不匹配的 BrowserProcessExited 事件，已忽略"
            );
        }
        Ok(())
    }));
    let mut token = 0_i64;
    match unsafe { env5.add_BrowserProcessExited(&handler, &mut token) } {
        Ok(()) => Some((env5, token)),
        Err(err) => {
            warn!(error = %err, "订阅 BrowserProcessExited 事件失败");
            None
        }
    }
}

fn cleanup_sta_environment(
    env5_sub: Option<(ICoreWebView2Environment5, i64)>,
    environment: ICoreWebView2Environment,
    sta_msg_hwnd: HWND,
) {
    if let Some((env5, token)) = env5_sub {
        unsafe {
            let _ = env5.remove_BrowserProcessExited(token);
        }
        drop(env5);
    }
    drop(environment);
    unsafe {
        let _ = DestroyWindow(sta_msg_hwnd);
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PhaseBWaitExitReason {
    EventSignaledTerminal,
    TerminalBetweenMessages,
    MatchedMessageTerminal,
    DeadlineElapsed,
    MsgWaitFailed,
    CreateEventFailed,
    SpawnWorkerFailed,
}

pub(crate) type BeforeSetEventHook = Box<dyn FnOnce(&UdfReleaseTicket) + Send>;

#[derive(Default)]
pub(crate) struct PhaseBTestControl {
    pub before_worker_exec: Option<Box<dyn FnOnce() + Send>>,
    pub before_set_event: Option<BeforeSetEventHook>,
    pub override_wait_handle: Option<isize>,
}

/// Phase B `Arc<OwnedHandle>` 事件句柄 + `MsgWaitForMultipleObjectsEx` 等待收尾核心。
pub(crate) fn drive_phase_b_release_wait_with_hooks(
    sta_instance_id: u64,
    permit: UdfReleasePermit,
    budget: Duration,
    _sta_msg_hwnd: Option<HWND>,
    hooks_factory: Box<dyn FnOnce() -> Box<dyn UdfReleaseTestHooks + Send> + Send>,
    before_wait_hook: impl FnOnce(&Arc<OwnedHandle>, &Arc<UdfReleaseTicket>),
) -> PhaseBWaitExitReason {
    drive_phase_b_release_wait_controlled(
        sta_instance_id,
        permit,
        budget,
        _sta_msg_hwnd,
        hooks_factory,
        before_wait_hook,
        PhaseBTestControl::default(),
    )
}

pub(crate) fn drive_phase_b_release_wait_controlled(
    sta_instance_id: u64,
    permit: UdfReleasePermit,
    budget: Duration,
    _sta_msg_hwnd: Option<HWND>,
    hooks_factory: Box<dyn FnOnce() -> Box<dyn UdfReleaseTestHooks + Send> + Send>,
    before_wait_hook: impl FnOnce(&Arc<OwnedHandle>, &Arc<UdfReleaseTicket>),
    test_control: PhaseBTestControl,
) -> PhaseBWaitExitReason {
    let launch_nonce = permit.launch_nonce();
    let Ok(raw_event) = (unsafe { CreateEventW(None, true, false, None) }) else {
        warn!(
            udf_dir = %permit.udf_dir().display(),
            launch_nonce,
            "创建 Phase B 收尾事件句柄失败，保留 UDF 为 Unknown"
        );
        return PhaseBWaitExitReason::CreateEventFailed;
    };
    let sta_event = Arc::new(unsafe { OwnedHandle::from_raw_handle(raw_event.0) });
    let deadline = Instant::now() + budget;
    let ticket = UdfReleaseTicket::new(sta_instance_id, launch_nonce, deadline);

    let worker_event = Arc::clone(&sta_event);
    let worker_ticket = Arc::clone(&ticket);
    let before_worker_exec = test_control.before_worker_exec;
    let before_set_event = test_control.before_set_event;
    let spawn_res = std::thread::Builder::new()
        .name(format!("linuxdo-udf-release-{sta_instance_id}"))
        .spawn(move || {
            if let Some(hook) = before_worker_exec {
                hook();
            }
            let mut hooks = hooks_factory();
            let event_for_signal = worker_event;
            let _outcome = run_udf_release_worker_with_hooks(
                permit,
                &worker_ticket,
                hooks.as_mut(),
                || {
                    if let Some(pause) = before_set_event {
                        pause(&worker_ticket);
                    }
                    let _ = unsafe { SetEvent(HANDLE(event_for_signal.as_raw_handle())) };
                },
            );
        });

    if let Err(err) = spawn_res {
        warn!(error = %err, "启动 UDF Released 收尾线程失败，立即取消并保持 Unknown");
        let _ = ticket.cancel_by_sta_deadline();
        return PhaseBWaitExitReason::SpawnWorkerFailed;
    }

    before_wait_hook(&sta_event, &ticket);

    let event_handle = match test_control.override_wait_handle {
        Some(raw) => HANDLE(raw as *mut core::ffi::c_void),
        None => HANDLE(sta_event.as_raw_handle()),
    };
    let exit_reason = loop {
        if ticket.is_terminal() {
            break PhaseBWaitExitReason::EventSignaledTerminal;
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            break PhaseBWaitExitReason::DeadlineElapsed;
        }
        let timeout_ms = u32::try_from(remaining.as_millis()).unwrap_or(u32::MAX);
        let wait_res: WAIT_EVENT = unsafe {
            MsgWaitForMultipleObjectsEx(
                Some(&[event_handle]),
                timeout_ms,
                QS_ALLINPUT,
                MWMO_INPUTAVAILABLE,
            )
        };

        if wait_res == WAIT_OBJECT_0 {
            if ticket.is_terminal() {
                break PhaseBWaitExitReason::EventSignaledTerminal;
            }
            continue;
        }
        if wait_res == WAIT_TIMEOUT {
            break PhaseBWaitExitReason::DeadlineElapsed;
        }
        if wait_res == WAIT_FAILED {
            break PhaseBWaitExitReason::MsgWaitFailed;
        }

        // 处理到达的窗口/线程消息，且每处理一条就复查 ticket 终态与单调 deadline 防止消息洪泛饿死
        let mut msg = MSG::default();
        let mut inner_break = None;
        while unsafe { PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() } {
            if msg.message == WM_APP_UDF_RELEASE_DONE {
                let msg_sta = msg.wParam.0 as u64;
                let msg_nonce = msg.lParam.0 as u64;
                if msg_sta == sta_instance_id && msg_nonce == launch_nonce && ticket.is_terminal() {
                    inner_break = Some(PhaseBWaitExitReason::MatchedMessageTerminal);
                    break;
                }
                // 过期或错投消息直接丢弃，不误终结等待
                continue;
            }
            unsafe {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
            if ticket.is_terminal() {
                inner_break = Some(PhaseBWaitExitReason::TerminalBetweenMessages);
                break;
            }
            if Instant::now() >= deadline {
                inner_break = Some(PhaseBWaitExitReason::DeadlineElapsed);
                break;
            }
        }
        if let Some(reason) = inner_break {
            break reason;
        }
    };

    // 取消尚未进入 Writing 的 Queued/Preparing 票据；若已进入 Writing 则不改其态，由 worker 持句柄独立完成或进程结束回收
    let _ = ticket.cancel_by_sta_deadline();
    drop(sta_event);
    exit_reason
}

fn read_browser_process_id(webview: &ICoreWebView2) -> Option<u32> {
    let mut pid = 0_u32;
    unsafe { webview.BrowserProcessId(&mut pid) }
        .ok()
        .filter(|()| pid != 0)
        .map(|()| pid)
}

fn read_process_creation_time_filetime(pid: u32) -> Option<u64> {
    if pid == 0 {
        return None;
    }
    let raw_handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) }.ok()?;
    let owned = unsafe { OwnedHandle::from_raw_handle(raw_handle.0) };
    let mut creation = FILETIME::default();
    let mut exit = FILETIME::default();
    let mut kernel = FILETIME::default();
    let mut user = FILETIME::default();
    unsafe {
        GetProcessTimes(
            HANDLE(owned.as_raw_handle()),
            &mut creation,
            &mut exit,
            &mut kernel,
            &mut user,
        )
    }
    .ok()?;
    Some((u64::from(creation.dwHighDateTime) << 32) | u64::from(creation.dwLowDateTime))
}

fn load_exe_icon(hinstance: HINSTANCE) -> HICON {
    unsafe {
        LoadImageW(
            Some(hinstance),
            PCWSTR(1 as _),
            IMAGE_ICON,
            0,
            0,
            LR_DEFAULTSIZE | LR_SHARED,
        )
    }
    .map(|handle| HICON(handle.0))
    .unwrap_or_default()
}

fn register_window_class() {
    REGISTER_CLASS.call_once(|| {
        let hinstance = unsafe { GetModuleHandleW(None) }
            .ok()
            .map(|m| HINSTANCE(m.0))
            .unwrap_or_default();
        let cursor = unsafe { LoadCursorW(None, IDC_ARROW) }.unwrap_or_default();
        let icon = load_exe_icon(hinstance);
        let wc = WNDCLASSW {
            lpfnWndProc: Some(auth_window_proc),
            hInstance: hinstance,
            hIcon: icon,
            hCursor: cursor,
            lpszClassName: WINDOW_CLASS_NAME,
            ..Default::default()
        };
        unsafe {
            RegisterClassW(&wc);
        }
    });
}

fn register_sta_msg_window_class() {
    REGISTER_STA_MSG_CLASS.call_once(|| {
        let hinstance = unsafe { GetModuleHandleW(None) }
            .ok()
            .map(|m| HINSTANCE(m.0))
            .unwrap_or_default();
        let wc = WNDCLASSW {
            lpfnWndProc: Some(sta_msg_window_proc),
            hInstance: hinstance,
            lpszClassName: STA_MSG_WINDOW_CLASS_NAME,
            ..Default::default()
        };
        unsafe {
            RegisterClassW(&wc);
        }
    });
}

extern "system" fn sta_msg_window_proc(
    hwnd: HWND,
    msg: u32,
    w_param: WPARAM,
    l_param: LPARAM,
) -> LRESULT {
    unsafe { DefWindowProcW(hwnd, msg, w_param, l_param) }
}

fn create_sta_msg_window() -> Result<HWND> {
    let hinstance = unsafe { GetModuleHandleW(None) }
        .ok()
        .map(|m| HINSTANCE(m.0));
    unsafe {
        CreateWindowExW(
            Default::default(),
            STA_MSG_WINDOW_CLASS_NAME,
            PCWSTR::null(),
            Default::default(),
            0,
            0,
            0,
            0,
            Some(HWND_MESSAGE),
            None,
            hinstance,
            None,
        )
    }
    .map_err(|err| {
        anyhow::Error::new(AuthWebviewError::InitFailed {
            reason: format!("创建 WebView2 STA 隐藏消息窗口失败: {err}"),
        })
    })
}

fn create_auth_window(mode: &AuthMode) -> Result<HWND> {
    let hinstance = unsafe { GetModuleHandleW(None) }
        .ok()
        .map(|m| HINSTANCE(m.0));
    let title: String = match mode {
        AuthMode::Login => "Linux.do 登录验证（完成后自动关闭）".to_string(),
        AuthMode::CfChallenge { .. } => "Linux.do Cloudflare 安全校验（通过后自动关闭）".to_string(),
        AuthMode::CfChallengeSilent { .. } => "Linux.do 安全检测中...".to_string(),
        AuthMode::WebBrowser { title, .. } => {
            if title.trim().is_empty() {
                "内置浏览器 - Linux.do Desktop".to_string()
            } else {
                format!("{title} - 内置浏览器")
            }
        }
        AuthMode::HtmlViewer { title, .. } => {
            if title.trim().is_empty() {
                "内容预览 - Linux.do Desktop".to_string()
            } else {
                format!("{title} - Linux.do Desktop")
            }
        }
    };
    let title_wide = to_wide_null(&title);
    let silent = mode.is_silent_hidden();
    let ex_style: WINDOW_EX_STYLE = if silent {
        WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE
    } else {
        Default::default()
    };
    let style = if silent {
        WS_POPUP
    } else {
        WS_OVERLAPPEDWINDOW
    };

    let hwnd = unsafe {
        CreateWindowExW(
            ex_style,
            WINDOW_CLASS_NAME,
            PCWSTR::from_raw(title_wide.as_ptr()),
            style,
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            1080,
            760,
            None,
            None,
            hinstance,
            None,
        )
    }
    .map_err(|err| {
        anyhow::Error::new(AuthWebviewError::InitFailed {
            reason: format!("创建 Win32 WebView2 容器窗口失败: {err}"),
        })
    })?;

    let dpi = unsafe { GetDpiForWindow(hwnd) }.max(96);
    let width = ((1080_u32 * dpi) / 96) as i32;
    let height = ((760_u32 * dpi) / 96) as i32;
    let (x, y) = if silent {
        (-32000, -32000)
    } else {
        let screen_w = unsafe { GetSystemMetrics(SM_CXSCREEN) }.max(width);
        let screen_h = unsafe { GetSystemMetrics(SM_CYSCREEN) }.max(height);
        ((screen_w - width) / 2, (screen_h - height) / 2)
    };

    unsafe {
        let _ = windows::Win32::UI::WindowsAndMessaging::SetWindowPos(
            hwnd,
            None,
            x,
            y,
            width,
            height,
            windows::Win32::UI::WindowsAndMessaging::SWP_NOZORDER
                | windows::Win32::UI::WindowsAndMessaging::SWP_NOACTIVATE,
        );
        let _ = SetWindowTextW(hwnd, PCWSTR::from_raw(title_wide.as_ptr()));
    }

    Ok(hwnd)
}

fn create_environment(
    user_data_dir: &str,
    proxy_url: Option<&str>,
    spki_list: Option<&str>,
) -> Result<ICoreWebView2Environment> {
    let (tx, rx) = mpsc::channel();
    let dir_wide = to_wide_null(user_data_dir);
    let browser_args = build_webview_browser_arguments(proxy_url, spki_list);
    if let Some(ref arg) = browser_args {
        info!(browser_args = %arg, "WebView2 将应用网络传输参数");
    }
    let env_options: Option<ICoreWebView2EnvironmentOptions> = browser_args.map(|arg| {
        let opts = CoreWebView2EnvironmentOptions::default();
        unsafe {
            opts.set_additional_browser_arguments(arg);
        }
        opts.into()
    });

    CreateCoreWebView2EnvironmentCompletedHandler::wait_for_async_operation(
        Box::new(move |handler| unsafe {
            CreateCoreWebView2EnvironmentWithOptions(
                PCWSTR::null(),
                PCWSTR::from_raw(dir_wide.as_ptr()),
                env_options.as_ref(),
                &handler,
            )
            .map_err(webview2_com::Error::WindowsError)
        }),
        Box::new(move |error_code, env| {
            error_code?;
            tx.send(env.ok_or_else(|| windows::core::Error::from(E_POINTER)))
                .ok();
            Ok(())
        }),
    )
    .map_err(|err| {
        anyhow::Error::new(AuthWebviewError::InitFailed {
            reason: format!("创建 WebView2 Environment 失败: {err}"),
        })
    })?;

    let env = rx
        .recv()
        .map_err(|err| {
            anyhow::Error::new(AuthWebviewError::InitFailed {
                reason: format!("接收 WebView2 Environment 结果失败: {err}"),
            })
        })?
        .map_err(|err| {
            anyhow::Error::new(AuthWebviewError::InitFailed {
                reason: format!(
                    "WebView2 Environment 初始化失败（请确认已安装 WebView2 Runtime）: {err}"
                ),
            })
        })?;
    Ok(env)
}

fn create_controller(
    environment: &ICoreWebView2Environment,
    hwnd: HWND,
) -> Result<ICoreWebView2Controller> {
    let (tx, rx) = mpsc::channel();
    let env = environment.clone();

    CreateCoreWebView2ControllerCompletedHandler::wait_for_async_operation(
        Box::new(move |handler| unsafe {
            env.CreateCoreWebView2Controller(hwnd, &handler)
                .map_err(webview2_com::Error::WindowsError)
        }),
        Box::new(move |error_code, controller| {
            error_code?;
            tx.send(controller.ok_or_else(|| windows::core::Error::from(E_POINTER)))
                .ok();
            Ok(())
        }),
    )
    .map_err(|err| {
        anyhow::Error::new(AuthWebviewError::InitFailed {
            reason: format!("创建 WebView2 Controller 失败: {err}"),
        })
    })?;

    let controller = rx
        .recv()
        .map_err(|err| {
            anyhow::Error::new(AuthWebviewError::InitFailed {
                reason: format!("接收 WebView2 Controller 结果失败: {err}"),
            })
        })?
        .map_err(|err| {
            anyhow::Error::new(AuthWebviewError::InitFailed {
                reason: format!("WebView2 Controller 初始化失败: {err}"),
            })
        })?;
    Ok(controller)
}

fn sync_controller_bounds(hwnd: HWND, controller: &ICoreWebView2Controller) {
    let mut rect = RECT::default();
    unsafe {
        if GetClientRect(hwnd, &mut rect).is_ok() {
            let _ = controller.SetBounds(rect);
        }
    }
}

fn read_user_agent(webview: &ICoreWebView2) -> Option<String> {
    let settings = unsafe { webview.Settings() }.ok()?;
    let settings2: ICoreWebView2Settings2 = settings.cast().ok()?;
    let mut ua = PWSTR::null();
    unsafe { settings2.UserAgent(&mut ua) }.ok()?;
    let result = take_pwstr(ua);
    if result.is_empty() {
        None
    } else {
        Some(result)
    }
}

fn detect_system_accept_language() -> String {
    let mut buf = [0_u16; 85];
    let len = unsafe { GetUserDefaultLocaleName(&mut buf) };
    if len > 1 {
        let raw = String::from_utf16_lossy(&buf[..(len as usize - 1)]);
        let locale = raw.trim().replace('_', "-");
        if !locale.is_empty() {
            let lang = locale.split('-').next().unwrap_or("");
            if lang.eq_ignore_ascii_case("en") {
                return if locale.eq_ignore_ascii_case("en-US") {
                    "en-US,en;q=0.9".to_string()
                } else {
                    format!("{locale},en-US;q=0.9,en;q=0.8")
                };
            }
            if !lang.is_empty() {
                return format!("{locale},{lang};q=0.9,en-US;q=0.8,en;q=0.7");
            }
        }
    }
    "zh-CN,zh;q=0.9,en;q=0.8".to_string()
}

fn read_webview_source(webview: &ICoreWebView2) -> String {
    let mut uri = PWSTR::null();
    if unsafe { webview.Source(&mut uri) }.is_ok() {
        take_pwstr(uri)
    } else {
        String::new()
    }
}

fn read_webview_title(webview: &ICoreWebView2) -> String {
    let mut title = PWSTR::null();
    if unsafe { webview.DocumentTitle(&mut title) }.is_ok() {
        take_pwstr(title)
    } else {
        String::new()
    }
}

fn read_initial_cookies_blocking(
    webview: &ICoreWebView2,
    site_origin: &str,
) -> Result<Vec<StoredCookie>> {
    let webview2: ICoreWebView2_2 = webview.cast()?;
    let cookie_mgr = unsafe { webview2.CookieManager() }?;
    let origin_wide = to_wide_null(site_origin);
    let fallback_domain = {
        let host = extract_host(site_origin);
        if host.is_empty() {
            ".linux.do".to_string()
        } else {
            format!(".{host}")
        }
    };
    let (tx, rx) = mpsc::channel();

    GetCookiesCompletedHandler::wait_for_async_operation(
        Box::new(move |handler| unsafe {
            cookie_mgr
                .GetCookies(PCWSTR::from_raw(origin_wide.as_ptr()), &handler)
                .map_err(webview2_com::Error::WindowsError)
        }),
        Box::new(move |error_code, list| {
            error_code?;
            let cookies = list
                .map(|l| read_cookie_list(&l, &fallback_domain))
                .unwrap_or_default();
            let _ = tx.send(cookies);
            Ok(())
        }),
    )
    .map_err(|err| anyhow::anyhow!("读取初始 WebView2 Cookie 失败: {err}"))?;

    Ok(rx.recv().unwrap_or_default())
}

fn extract_host(origin: &str) -> &str {
    let without_scheme = origin
        .split_once("://")
        .map(|(_, rest)| rest)
        .unwrap_or(origin);
    let authority = without_scheme.split('/').next().unwrap_or("");
    authority.split(':').next().unwrap_or("").trim()
}

/// 仅清除旧 `cf_clearance` Cookie，促使 Cloudflare 稳定发起新挑战而不影响 `_t` 登录态。
fn clear_cf_clearance_cookie(
    webview: &ICoreWebView2,
    site_origin: &str,
    existing_cookies: &[StoredCookie],
) {
    let Ok(webview2) = webview.cast::<ICoreWebView2_2>() else {
        return;
    };
    let Ok(cookie_mgr) = (unsafe { webview2.CookieManager() }) else {
        return;
    };

    let name_wide = to_wide_null("cf_clearance");
    let origin_wide = to_wide_null(site_origin);
    if let Err(err) = unsafe {
        cookie_mgr.DeleteCookies(
            PCWSTR::from_raw(name_wide.as_ptr()),
            PCWSTR::from_raw(origin_wide.as_ptr()),
        )
    } {
        debug!("清理 WebView2 按 URI 维度 cf_clearance 忽略返回: {err:?}");
    }

    let host = extract_host(site_origin);
    let mut targets: Vec<(String, String)> = existing_cookies
        .iter()
        .filter(|c| c.name.eq_ignore_ascii_case("cf_clearance"))
        .map(|c| {
            let domain = if c.domain.trim().is_empty() {
                host.to_string()
            } else {
                c.domain.trim().to_string()
            };
            let path = if c.path.trim().is_empty() {
                "/".to_string()
            } else {
                c.path.trim().to_string()
            };
            (domain, path)
        })
        .collect();
    if !host.is_empty() {
        for domain in [format!(".{host}"), host.to_string()] {
            let pair = (domain, "/".to_string());
            if !targets.contains(&pair) {
                targets.push(pair);
            }
        }
    }
    for (domain, path) in targets {
        let domain_wide = to_wide_null(&domain);
        let path_wide = to_wide_null(&path);
        if let Err(err) = unsafe {
            cookie_mgr.DeleteCookiesWithDomainAndPath(
                PCWSTR::from_raw(name_wide.as_ptr()),
                PCWSTR::from_raw(domain_wide.as_ptr()),
                PCWSTR::from_raw(path_wide.as_ptr()),
            )
        } {
            debug!(domain = %domain, path = %path, "清理 WebView2 旧 cf_clearance 忽略返回: {err:?}");
        }
    }
}

fn current_unix_timestamp_secs() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .ok()
        .and_then(|d| i64::try_from(d.as_secs()).ok())
        .unwrap_or(0)
}

fn webview_cookie_expires_at(is_session: bool, expires: f64) -> Option<i64> {
    if is_session || !expires.is_finite() || expires <= 0.0 {
        return None;
    }
    let floored = expires.floor();
    if floored <= 0.0 {
        return None;
    }
    if floored >= 253_402_300_800.0 {
        Some(253_402_300_799)
    } else {
        Some(floored as i64)
    }
}

/// 将内存会话中的非 CF 过盾 Cookie 预注入到 WebView2 CookieManager，始终保持 `cf_clearance` 从 WebView2 单向流出。
fn inject_cookies_into_webview(
    webview: &ICoreWebView2,
    site_origin: &str,
    cookies: &[StoredCookie],
) {
    if cookies.is_empty() {
        return;
    }
    let Ok(webview2) = webview.cast::<ICoreWebView2_2>() else {
        return;
    };
    let Ok(cookie_mgr) = (unsafe { webview2.CookieManager() }) else {
        return;
    };

    let now_unix = current_unix_timestamp_secs();
    let fallback_host = extract_host(site_origin);
    let mut injected = 0_usize;
    for c in cookies {
        if c.name.trim().is_empty() || c.value.is_empty() {
            continue;
        }
        if c.expires_at_unix.is_some_and(|exp| exp <= now_unix) {
            continue;
        }
        let lower_name = c.name.trim().to_ascii_lowercase();
        if lower_name == "cf_clearance" || lower_name.starts_with("cf_chl_") {
            continue;
        }
        let domain = if c.domain.trim().is_empty() {
            fallback_host.to_string()
        } else {
            c.domain.trim().to_string()
        };
        if domain.is_empty() {
            continue;
        }
        let path = if c.path.trim().is_empty() {
            "/".to_string()
        } else {
            c.path.trim().to_string()
        };

        let name_w = to_wide_null(c.name.trim());
        let val_w = to_wide_null(&c.value);
        let dom_w = to_wide_null(&domain);
        let path_w = to_wide_null(&path);

        let Ok(cookie) = (unsafe {
            cookie_mgr.CreateCookie(
                PCWSTR::from_raw(name_w.as_ptr()),
                PCWSTR::from_raw(val_w.as_ptr()),
                PCWSTR::from_raw(dom_w.as_ptr()),
                PCWSTR::from_raw(path_w.as_ptr()),
            )
        }) else {
            continue;
        };
        let _ = unsafe { cookie.SetIsSecure(c.secure) };
        let _ = unsafe { cookie.SetIsHttpOnly(c.http_only) };
        if let Some(exp) = c.expires_at_unix {
            let _ = unsafe { cookie.SetExpires(exp as f64) };
        }
        if unsafe { cookie_mgr.AddOrUpdateCookie(&cookie) }.is_ok() {
            injected += 1;
        }
    }
    debug!(
        injected,
        cf_one_way_only = true,
        "已向 WebView2 CookieManager 预注入会话 Cookie（跳过 cf_clearance）"
    );
}

fn read_cookie_list(list: &ICoreWebView2CookieList, fallback_domain: &str) -> Vec<StoredCookie> {
    let mut count = 0_u32;
    if unsafe { list.Count(&mut count) }.is_err() {
        return Vec::new();
    }

    let mut out = Vec::with_capacity(count as usize);
    for idx in 0..count {
        let Ok(cookie) = (unsafe { list.GetValueAtIndex(idx) }) else {
            continue;
        };

        let mut name_pw = PWSTR::null();
        let mut value_pw = PWSTR::null();
        let mut domain_pw = PWSTR::null();
        let mut path_pw = PWSTR::null();
        let mut secure = windows_core::BOOL(0);
        let mut http_only = windows_core::BOOL(0);
        let mut is_session = windows_core::BOOL(1);
        let mut expires = -1.0_f64;

        if unsafe { cookie.Name(&mut name_pw) }.is_err()
            || unsafe { cookie.Value(&mut value_pw) }.is_err()
        {
            continue;
        }
        let _ = unsafe { cookie.Domain(&mut domain_pw) };
        let _ = unsafe { cookie.Path(&mut path_pw) };
        let _ = unsafe { cookie.IsSecure(&mut secure) };
        let _ = unsafe { cookie.IsHttpOnly(&mut http_only) };
        let is_session_ok = unsafe { cookie.IsSession(&mut is_session) }.is_ok();
        let expires_ok = unsafe { cookie.Expires(&mut expires) }.is_ok();

        let name = take_pwstr(name_pw);
        let value = take_pwstr(value_pw);
        let domain = take_pwstr(domain_pw);
        let path = take_pwstr(path_pw);

        if name.is_empty() {
            continue;
        }

        let expires_at_unix = if is_session_ok && expires_ok {
            webview_cookie_expires_at(is_session.as_bool(), expires)
        } else {
            None
        };

        out.push(StoredCookie {
            name,
            value,
            domain: if domain.is_empty() {
                fallback_domain.to_string()
            } else {
                domain
            },
            path: if path.is_empty() {
                "/".to_string()
            } else {
                path
            },
            secure: secure.as_bool(),
            http_only: http_only.as_bool(),
            expires_at_unix,
        });
    }
    out
}

fn to_wide_null(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

fn borrow_window_state(hwnd: HWND) -> Option<Rc<RefCell<PopupState>>> {
    let ptr = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *const RefCell<PopupState>;
    if ptr.is_null() {
        return None;
    }
    let rc = unsafe { Rc::from_raw(ptr) };
    let cloned = rc.clone();
    mem::forget(rc);
    Some(cloned)
}

extern "system" fn auth_window_proc(
    hwnd: HWND,
    msg: u32,
    w_param: WPARAM,
    l_param: LPARAM,
) -> LRESULT {
    match msg {
        WM_SIZE => {
            if let Some(state_rc) = borrow_window_state(hwnd) {
                let s = state_rc.borrow();
                sync_controller_bounds(hwnd, &s.controller);
            }
            LRESULT(0)
        }
        WM_TIMER => {
            if w_param.0 == AUTH_POLL_TIMER_ID
                && let Some(state_rc) = borrow_window_state(hwnd)
            {
                PopupState::inspect_and_maybe_finish(&state_rc, false);
            }
            LRESULT(0)
        }
        WM_APP_FORCE_CANCEL => {
            if let Some(state_rc) = borrow_window_state(hwnd) {
                PopupState::mark_cancelled_and_destroy(
                    &state_rc,
                    "收到强制取消消息（停机、切号、撤销或门禁失效）",
                );
            } else {
                unsafe {
                    let _ = DestroyWindow(hwnd);
                }
            }
            LRESULT(0)
        }
        WM_CLOSE => {
            if let Some(state_rc) = borrow_window_state(hwnd) {
                let (is_html_viewer, is_browse_only, force_cancelled) = {
                    let s = state_rc.borrow();
                    (
                        matches!(s.mode, AuthMode::HtmlViewer { .. }),
                        matches!(s.mode, AuthMode::WebBrowser { .. })
                            && matches!(s.capture_policy, WebBrowserCapturePolicy::BrowseOnly),
                        s.cancel.load(Ordering::Acquire) || !is_gate_authority_valid(&s.eco_gate),
                    )
                };
                if force_cancelled {
                    PopupState::mark_cancelled_and_destroy(
                        &state_rc,
                        "关窗前检测到强制取消或权威失效",
                    );
                    return LRESULT(0);
                }
                if is_html_viewer {
                    {
                        let mut s = state_rc.borrow_mut();
                        if s.finished.is_none() {
                            s.finished = Some(Ok(AuthResult {
                                site_origin: s.site_origin.clone(),
                                user_agent: s.user_agent.clone(),
                                cookies: Vec::new(),
                                completed_automatically: false,
                                cf_clearance_refreshed: false,
                                accept_language: Some(s.accept_language.clone()),
                            }));
                        }
                    }
                    unsafe {
                        let _ = DestroyWindow(hwnd);
                    }
                    return LRESULT(0);
                }

                let action = {
                    let mut s = state_rc.borrow_mut();
                    if s.finished.is_some() {
                        0_u8 // 直接 DestroyWindow
                    } else if s.closing {
                        // 二次关闭防卡死兜底：仅纯 BrowseOnly 允许空成功结束；其余认证/生态模式一律取消 Err
                        s.finished = if is_browse_only {
                            Some(Ok(AuthResult {
                                site_origin: s.site_origin.clone(),
                                user_agent: s.user_agent.clone(),
                                cookies: Vec::new(),
                                completed_automatically: false,
                                cf_clearance_refreshed: false,
                                accept_language: Some(s.accept_language.clone()),
                            }))
                        } else {
                            Some(Err(anyhow::Error::new(AuthWebviewError::Cancelled {
                                reason: "用户再次点击关闭强制终止了 WebView2 窗口".to_string(),
                            })))
                        };
                        0_u8
                    } else {
                        s.closing = true;
                        if s.sampling_in_flight {
                            // 等待已在途的 GetCookies 回调返回并凭借 s.closing == true 完成最终采样封口
                            1_u8
                        } else {
                            2_u8
                        }
                    }
                };
                unsafe {
                    let _ = KillTimer(Some(hwnd), AUTH_POLL_TIMER_ID);
                }
                match action {
                    0 => unsafe {
                        let _ = DestroyWindow(hwnd);
                    },
                    1 => {}
                    _ => PopupState::inspect_and_maybe_finish(&state_rc, true),
                }
            } else {
                unsafe {
                    let _ = DestroyWindow(hwnd);
                }
            }
            LRESULT(0)
        }
        WM_DESTROY => {
            let ptr =
                unsafe { SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0) } as *const RefCell<PopupState>;
            if !ptr.is_null() {
                let state_rc = unsafe { Rc::from_raw(ptr) };
                {
                    let mut s = state_rc.borrow_mut();
                    unsafe {
                        let _ = KillTimer(Some(hwnd), AUTH_POLL_TIMER_ID);
                        if s.nav_starting_token != 0 {
                            let _ = s.webview.remove_NavigationStarting(s.nav_starting_token);
                            s.nav_starting_token = 0;
                        }
                        if s.nav_completed_token != 0 {
                            let _ = s.webview.remove_NavigationCompleted(s.nav_completed_token);
                            s.nav_completed_token = 0;
                        }
                        if s.new_window_token != 0 {
                            let _ = s.webview.remove_NewWindowRequested(s.new_window_token);
                            s.new_window_token = 0;
                        }
                        let _ = s.controller.Close();
                    }
                    let final_result = s.finished.take().unwrap_or_else(|| {
                        if s.cancel.load(Ordering::Acquire) || !is_gate_authority_valid(&s.eco_gate)
                        {
                            Err(anyhow::Error::new(AuthWebviewError::Cancelled {
                                reason: "WebView2 窗口销毁时会话已取消".to_string(),
                            }))
                        } else {
                            Err(anyhow::Error::new(AuthWebviewError::Cancelled {
                                reason: "WebView2 窗口已提前销毁".to_string(),
                            }))
                        }
                    });
                    // Phase A 立即通过一次性通道交付结果；绝对不在 UI WM_DESTROY 调用 PostQuitMessage(0)！
                    s.delivery.send_once(final_result);
                    s.phase_shared.phase_a_done.set(true);
                    let sta_msg_hwnd = s.phase_shared.sta_msg_hwnd;
                    unsafe {
                        let _ = PostMessageW(Some(sta_msg_hwnd), WM_NULL, WPARAM(0), LPARAM(0));
                    }
                }
                drop(state_rc);
            }
            LRESULT(0)
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, w_param, l_param) },
    }
}

#[cfg(test)]
mod tests {
    use std::{
        path::PathBuf,
        sync::{Condvar, Mutex},
    };

    use linuxdo_core::storage_lease::{
        UdfRecord, UdfRecordState, WriterCapability, classify_udf_dir_for_takeover,
        write_udf_opening_with_permit,
    };
    use uuid::Uuid;
    use windows::Win32::System::Threading::{GetCurrentThreadId, WaitForSingleObject};
    use windows::Win32::UI::WindowsAndMessaging::PostThreadMessageW;

    use super::*;

    struct TempRootGuard(PathBuf);
    impl TempRootGuard {
        fn new(prefix: &str) -> Self {
            let dir = std::env::temp_dir().join(format!("{prefix}_{}", Uuid::new_v4().simple()));
            std::fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }
        fn path(&self) -> &Path {
            &self.0
        }
    }
    impl Drop for TempRootGuard {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[derive(Default)]
    struct GateSignal {
        ready: Mutex<bool>,
        cv: Condvar,
    }

    impl GateSignal {
        fn new() -> Arc<Self> {
            Arc::new(Self::default())
        }
        fn signal(&self) {
            let mut g = self.ready.lock().unwrap();
            *g = true;
            self.cv.notify_all();
        }
        fn wait(&self) {
            let mut g = self.ready.lock().unwrap();
            while !*g {
                g = self.cv.wait(g).unwrap();
            }
        }
    }

    #[test]
    fn converts_webview2_cookie_expiry_safely() {
        assert_eq!(webview_cookie_expires_at(true, 1_800_000_000.0), None);
        assert_eq!(webview_cookie_expires_at(false, -1.0), None);
        assert_eq!(webview_cookie_expires_at(false, 0.0), None);
        assert_eq!(webview_cookie_expires_at(false, 0.5), None);
        assert_eq!(webview_cookie_expires_at(false, f64::NAN), None);
        assert_eq!(webview_cookie_expires_at(false, f64::INFINITY), None);
        assert_eq!(
            webview_cookie_expires_at(false, 1_800_000_123.75),
            Some(1_800_000_123)
        );
    }

    #[test]
    fn phase_b_owned_handle_three_breakpoints_never_signal_new_sta_event() {
        let root = TempRootGuard::new("wv_phase_b_3bp");
        let cap = WriterCapability::try_acquire(root.path(), Duration::from_secs(1))
            .unwrap()
            .expect("lease");
        let lease_hold = cap.try_acquire_sta_lease().expect("sta lease");

        // 断点 (a): worker 派发后尚未调度，STA 因 deadline 超时先退场并立即创建 event_B，随后放行 worker 执行 SetEvent
        {
            let udf_a = root.path().join("udf_bp_a");
            let nonce_a = 1001_u64;
            {
                let p = cap.try_begin_write().unwrap();
                write_udf_opening_with_permit(&p, &udf_a, nonce_a).unwrap();
            }
            let permit_a = lease_hold.issue_release_permit(udf_a.clone(), nonce_a);

            let worker_spawned = GateSignal::new();
            let release_worker = GateSignal::new();
            let ws2 = Arc::clone(&worker_spawned);
            let ws3 = Arc::clone(&worker_spawned);
            let rw2 = Arc::clone(&release_worker);

            let exit_a = drive_phase_b_release_wait_controlled(
                1,
                permit_a,
                Duration::from_millis(60),
                None,
                Box::new(|| Box::new(DefaultUdfReleaseHooks)),
                move |_, _| {
                    ws3.wait();
                },
                PhaseBTestControl {
                    before_worker_exec: Some(Box::new(move || {
                        ws2.signal();
                        rw2.wait();
                    })),
                    ..Default::default()
                },
            );
            assert_eq!(exit_a, PhaseBWaitExitReason::DeadlineElapsed);

            let raw_b = unsafe { CreateEventW(None, true, false, None) }.unwrap();
            let event_b = Arc::new(unsafe { OwnedHandle::from_raw_handle(raw_b.0) });

            release_worker.signal();
            std::thread::sleep(Duration::from_millis(40));

            let wait_b = unsafe { WaitForSingleObject(HANDLE(event_b.as_raw_handle()), 0) };
            assert_eq!(wait_b, WAIT_TIMEOUT, "worker A 绝不能误触发 STA B 的 event_B");
            assert!(
                !classify_udf_dir_for_takeover(cap.udf_registry_dir(), &udf_a).is_reusable(),
                "超 deadline 尚未调度时禁止写 Released，保持 Unknown"
            );
        }

        // 断点 (b): worker 已将票据置 Done 但在 SetEvent 前暂停；STA 检测到 ticket.is_terminal() 先退场并创建 event_B2，随后放行 SetEvent
        {
            let udf_b = root.path().join("udf_bp_b");
            let nonce_b = 1002_u64;
            {
                let p = cap.try_begin_write().unwrap();
                write_udf_opening_with_permit(&p, &udf_b, nonce_b).unwrap();
            }
            let permit_b = lease_hold.issue_release_permit(udf_b.clone(), nonce_b);

            let done_paused = GateSignal::new();
            let release_set_event = GateSignal::new();
            let dp2 = Arc::clone(&done_paused);
            let dp3 = Arc::clone(&done_paused);
            let rse2 = Arc::clone(&release_set_event);

            let exit_b = drive_phase_b_release_wait_controlled(
                2,
                permit_b,
                Duration::from_secs(2),
                None,
                Box::new(|| Box::new(DefaultUdfReleaseHooks)),
                move |_ev, ticket| {
                    dp3.wait();
                    assert!(ticket.is_done());
                },
                PhaseBTestControl {
                    before_set_event: Some(Box::new(move |ticket| {
                        assert!(ticket.is_done());
                        dp2.signal();
                        rse2.wait();
                    })),
                    ..Default::default()
                },
            );
            assert_eq!(exit_b, PhaseBWaitExitReason::EventSignaledTerminal);

            let raw_b2 = unsafe { CreateEventW(None, true, false, None) }.unwrap();
            let event_b2 = Arc::new(unsafe { OwnedHandle::from_raw_handle(raw_b2.0) });

            release_set_event.signal();
            std::thread::sleep(Duration::from_millis(40));

            let wait_b2 = unsafe { WaitForSingleObject(HANDLE(event_b2.as_raw_handle()), 0) };
            assert_eq!(wait_b2, WAIT_TIMEOUT, "晚到的 SetEvent 绝不能唤醒新事件 event_B2");
            assert!(classify_udf_dir_for_takeover(cap.udf_registry_dir(), &udf_b).is_reusable());
        }

        // 断点 (c): worker 卡死在写盘 IO 后返回并在 SetEvent 前暂停，STA 因 WAIT_FAILED 先退场并创建 event_C，随后恢复并调用原 SetEvent
        {
            let udf_c = root.path().join("udf_bp_c");
            let nonce_c = 1003_u64;
            {
                let p = cap.try_begin_write().unwrap();
                write_udf_opening_with_permit(&p, &udf_c, nonce_c).unwrap();
            }
            let permit_c = lease_hold.issue_release_permit(udf_c.clone(), nonce_c);

            let io_entered = GateSignal::new();
            let io_release = GateSignal::new();
            let io_entered2 = Arc::clone(&io_entered);
            let io_entered3 = Arc::clone(&io_entered);
            let io_release2 = Arc::clone(&io_release);
            let set_ev_paused = GateSignal::new();
            let set_ev_release = GateSignal::new();
            let sep2 = Arc::clone(&set_ev_paused);
            let ser2 = Arc::clone(&set_ev_release);

            struct StuckIoHooks {
                entered: Arc<GateSignal>,
                release: Arc<GateSignal>,
            }
            impl UdfReleaseTestHooks for StuckIoHooks {
                fn write_released_record(
                    &mut self,
                    registry_dir: &Path,
                    record: &UdfRecord,
                ) -> Result<()> {
                    self.entered.signal();
                    self.release.wait();
                    DefaultUdfReleaseHooks.write_released_record(registry_dir, record)
                }
            }

            let exit_c = drive_phase_b_release_wait_controlled(
                3,
                permit_c,
                Duration::from_secs(2),
                None,
                Box::new(move || {
                    Box::new(StuckIoHooks {
                        entered: io_entered2,
                        release: io_release2,
                    })
                }),
                move |_, _| {
                    io_entered3.wait();
                },
                PhaseBTestControl {
                    before_set_event: Some(Box::new(move |_ticket| {
                        sep2.signal();
                        ser2.wait();
                    })),
                    // 传入 INVALID_HANDLE_VALUE 触发真实 Win32 WAIT_FAILED 路径让 STA A 先退场
                    override_wait_handle: Some(-1),
                    ..Default::default()
                },
            );
            assert_eq!(exit_c, PhaseBWaitExitReason::MsgWaitFailed);

            let raw_c = unsafe { CreateEventW(None, true, false, None) }.unwrap();
            let event_c = Arc::new(unsafe { OwnedHandle::from_raw_handle(raw_c.0) });

            io_release.signal();
            set_ev_paused.wait();
            set_ev_release.signal();
            std::thread::sleep(Duration::from_millis(40));

            let wait_c = unsafe { WaitForSingleObject(HANDLE(event_c.as_raw_handle()), 0) };
            assert_eq!(wait_c, WAIT_TIMEOUT, "WAIT_FAILED 退场后原 worker SetEvent 绝不触及 event_C");
        }

        drop(lease_hold);
        let _ = std::mem::size_of::<UdfRecordState>();
    }

    #[test]
    fn phase_b_msg_wait_is_not_starved_by_high_frequency_messages_and_ignores_stale_done() {
        let root = TempRootGuard::new("wv_phase_b_flood");
        let cap = WriterCapability::try_acquire(root.path(), Duration::from_secs(1))
            .unwrap()
            .expect("lease");
        let lease_hold = cap.try_acquire_sta_lease().expect("sta lease");
        let udf_dir = root.path().join("udf_flood");
        let launch_nonce = 2026_u64;
        {
            let p = cap.try_begin_write().unwrap();
            write_udf_opening_with_permit(&p, &udf_dir, launch_nonce).unwrap();
        }
        let permit = lease_hold.issue_release_permit(udf_dir.clone(), launch_nonce);

        let worker_entered = GateSignal::new();
        let worker_release = GateSignal::new();
        let we2 = Arc::clone(&worker_entered);
        let wr2 = Arc::clone(&worker_release);

        struct HoldWorkerHooks {
            entered: Arc<GateSignal>,
            release: Arc<GateSignal>,
        }
        impl UdfReleaseTestHooks for HoldWorkerHooks {
            fn after_nonce_verified_before_writing_cas(&mut self) {
                self.entered.signal();
                self.release.wait();
            }
        }

        let sta_tid = unsafe { GetCurrentThreadId() };
        let stop_flood = Arc::new(AtomicBool::new(false));
        let stop_flood_bg = Arc::clone(&stop_flood);
        let flood_thread = std::thread::spawn(move || {
            let mut n = 0_usize;
            while !stop_flood_bg.load(Ordering::Relaxed) {
                n += 1;
                // 同时混合投递错误 sta_instance_id / 错误 nonce 的假 DONE 消息与普通 WM_APP 消息洪流
                unsafe {
                    let _ = PostThreadMessageW(
                        sta_tid,
                        WM_APP_UDF_RELEASE_DONE,
                        WPARAM(999),
                        LPARAM(launch_nonce as isize),
                    );
                    let _ = PostThreadMessageW(
                        sta_tid,
                        WM_APP_UDF_RELEASE_DONE,
                        WPARAM(77),
                        LPARAM(88888),
                    );
                    let _ = PostThreadMessageW(sta_tid, WM_APP + 200, WPARAM(n), LPARAM(0));
                }
                std::thread::sleep(Duration::from_millis(2));
            }
        });

        let started = Instant::now();
        let exit = drive_phase_b_release_wait_with_hooks(
            77,
            permit,
            Duration::from_millis(120),
            None,
            Box::new(move || {
                Box::new(HoldWorkerHooks {
                    entered: we2,
                    release: wr2,
                })
            }),
            |_, _| {},
        );
        let elapsed = started.elapsed();
        stop_flood.store(true, Ordering::Relaxed);
        worker_release.signal();
        let _ = flood_thread.join();

        assert_eq!(exit, PhaseBWaitExitReason::DeadlineElapsed);
        assert!(
            elapsed < Duration::from_millis(700),
            "高频消息洪流下 MsgWaitForMultipleObjectsEx 必须在有界时间内退出，实际={elapsed:?}"
        );
        assert!(!classify_udf_dir_for_takeover(cap.udf_registry_dir(), &udf_dir).is_reusable());
    }
}
