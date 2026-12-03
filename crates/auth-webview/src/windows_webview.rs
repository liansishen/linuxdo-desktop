//! Windows 原生 Win32 + WebView2 独立弹窗实现。

use std::{
    cell::RefCell,
    mem,
    path::Path,
    rc::Rc,
    sync::{
        Arc, Once,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    time::{Duration, Instant},
};

use anyhow::{Context as _, Result};
use linuxdo_core::credentials::StoredCookie;
use tracing::{debug, info, warn};
use webview2_com::{
    CoreWebView2EnvironmentOptions, CreateCoreWebView2ControllerCompletedHandler,
    CreateCoreWebView2EnvironmentCompletedHandler, GetCookiesCompletedHandler,
    Microsoft::Web::WebView2::Win32::*, NavigationCompletedEventHandler,
    NewWindowRequestedEventHandler, take_pwstr,
};
use windows::{
    Win32::{
        Foundation::{E_POINTER, HINSTANCE, HWND, LPARAM, LRESULT, RECT, WPARAM},
        Globalization::GetUserDefaultLocaleName,
        Graphics::Gdi::UpdateWindow,
        System::{
            Com::{COINIT_APARTMENTTHREADED, CoInitializeEx, CoUninitialize},
            LibraryLoader::GetModuleHandleW,
        },
        UI::{
            HiDpi::GetDpiForWindow,
            Input::KeyboardAndMouse::SetFocus,
            WindowsAndMessaging::{
                CW_USEDEFAULT, CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW,
                GWLP_USERDATA, GetClientRect, GetMessageW, GetSystemMetrics, GetWindowLongPtrW,
                HICON, IDC_ARROW, IMAGE_ICON, KillTimer, LR_DEFAULTSIZE, LR_SHARED, LoadCursorW,
                LoadImageW, MSG, PostQuitMessage, RegisterClassW, SM_CXSCREEN, SM_CYSCREEN,
                SW_SHOW, SetTimer, SetWindowLongPtrW, SetWindowTextW, ShowWindow, TranslateMessage,
                WINDOW_EX_STYLE, WM_CLOSE, WM_DESTROY, WM_SIZE, WM_TIMER, WNDCLASSW,
                WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_OVERLAPPEDWINDOW, WS_POPUP,
            },
        },
    },
};
use windows_core::{Interface as _, PCWSTR, PWSTR, w};

use crate::{
    AuthMode, AuthResult, CF_SILENT_CANCELLED_PREFIX, CF_SILENT_TIMEOUT_PREFIX, extract_url_origin,
    find_cookie_value, has_usable_manual_cookies, normalize_webview_proxy_arg,
    should_finish_cf_challenge, should_finish_login, target_url_for_mode,
};

const WINDOW_CLASS_NAME: PCWSTR = w!("LinuxdoWebView2AuthWindow");
const AUTH_POLL_TIMER_ID: usize = 1;
const AUTH_POLL_INTERVAL_MS: u32 = 1200;
const CF_SILENT_POLL_INTERVAL_MS: u32 = 800;

static REGISTER_CLASS: Once = Once::new();

/// COM 生命周期守卫，确保退出 STA 线程前配对调用 `CoUninitialize`。
struct ComGuard;

impl ComGuard {
    fn init_sta() -> Result<Self> {
        unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) }
            .ok()
            .context("初始化 WebView2 STA COM 套件失败")?;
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

struct PopupState {
    hwnd: HWND,
    site_origin: String,
    cookie_scope_origin: String,
    mode: AuthMode,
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
    started_at: Instant,
    silent_timeout: Option<Duration>,
    nav_token: i64,
    new_window_token: i64,
}

impl PopupState {
    fn maybe_abort_silent(state_rc: &Rc<RefCell<Self>>) -> bool {
        let mut s = state_rc.borrow_mut();
        if s.finished.is_some() {
            return true;
        }
        if !s.mode.is_silent_hidden() {
            return false;
        }
        let err_opt = if s.cancel.load(Ordering::Relaxed) {
            Some(anyhow::anyhow!("{CF_SILENT_CANCELLED_PREFIX} 用户已中断自动过盾"))
        } else if s
            .silent_timeout
            .is_some_and(|limit| s.started_at.elapsed() >= limit)
        {
            Some(anyhow::anyhow!(
                "{CF_SILENT_TIMEOUT_PREFIX} 后台静默过盾超时，需要手动人机验证"
            ))
        } else {
            None
        };
        let Some(err) = err_opt else {
            return false;
        };
        s.finished = Some(Err(err));
        let hwnd = s.hwnd;
        drop(s);
        unsafe {
            let _ = KillTimer(Some(hwnd), AUTH_POLL_TIMER_ID);
            let _ = DestroyWindow(hwnd);
        }
        true
    }

    fn inspect_and_maybe_finish(state_rc: &Rc<RefCell<Self>>, manual_close: bool) {
        if Self::maybe_abort_silent(state_rc) {
            return;
        }
        let (webview, cookie_scope_origin, is_web_browser) = {
            let mut s = state_rc.borrow_mut();
            let is_web_browser = matches!(s.mode, AuthMode::WebBrowser { .. });
            let is_html_viewer = matches!(s.mode, AuthMode::HtmlViewer { .. });
            if s.finished.is_some()
                || is_html_viewer
                || (is_web_browser && !manual_close)
            {
                return;
            }
            if s.sampling_in_flight {
                return;
            }
            s.sampling_in_flight = true;
            (s.webview.clone(), s.cookie_scope_origin.clone(), is_web_browser)
        };

        let Ok(webview2) = webview.cast::<ICoreWebView2_2>() else {
            let mut s = state_rc.borrow_mut();
            s.sampling_in_flight = false;
            if manual_close {
                s.finished = if is_web_browser {
                    Some(Ok(AuthResult {
                        site_origin: s.site_origin.clone(),
                        user_agent: s.user_agent.clone(),
                        cookies: Vec::new(),
                        completed_automatically: false,
                        cf_clearance_refreshed: false,
                        accept_language: Some(s.accept_language.clone()),
                    }))
                } else {
                    Some(Err(anyhow::anyhow!("获取 WebView2 CookieManager 接口失败")))
                };
                let hwnd = s.hwnd;
                drop(s);
                unsafe {
                    let _ = DestroyWindow(hwnd);
                }
            }
            return;
        };

        let Ok(cookie_mgr) = (unsafe { webview2.CookieManager() }) else {
            let mut s = state_rc.borrow_mut();
            s.sampling_in_flight = false;
            if manual_close {
                s.finished = if is_web_browser {
                    Some(Ok(AuthResult {
                        site_origin: s.site_origin.clone(),
                        user_agent: s.user_agent.clone(),
                        cookies: Vec::new(),
                        completed_automatically: false,
                        cf_clearance_refreshed: false,
                        accept_language: Some(s.accept_language.clone()),
                    }))
                } else {
                    Some(Err(anyhow::anyhow!("获取 WebView2 CookieManager 失败")))
                };
                let hwnd = s.hwnd;
                drop(s);
                unsafe {
                    let _ = DestroyWindow(hwnd);
                }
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
            let cookies = if error_code.is_ok() {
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

            let curr_url = read_webview_source(&s.webview);
            let curr_title = read_webview_title(&s.webview);

            let auto_done = match &s.mode {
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
            };

            let curr_cf = find_cookie_value(&cookies, "cf_clearance");
            let cf_clearance_refreshed =
                curr_cf.is_some() && s.initial_cf.as_deref() != curr_cf;

            if auto_done {
                info!(
                    url = %curr_url,
                    title = %curr_title,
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
                if matches!(s.mode, AuthMode::WebBrowser { .. }) {
                    info!(
                        cookie_count = cookies.len(),
                        "内置浏览器已同步全部站点 Cookie"
                    );
                }
                let result = if matches!(s.mode, AuthMode::WebBrowser { .. })
                    || has_usable_manual_cookies(&cookies)
                {
                    Ok(AuthResult {
                        site_origin: s.site_origin.clone(),
                        user_agent: s.user_agent.clone(),
                        cookies,
                        completed_automatically: false,
                        cf_clearance_refreshed,
                        accept_language: Some(s.accept_language.clone()),
                    })
                } else {
                    Err(anyhow::anyhow!("用户关闭了 WebView2 窗口且未获取到有效 Cookie"))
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
            if manual_close {
                s.finished = if is_web_browser {
                    Some(Ok(AuthResult {
                        site_origin: s.site_origin.clone(),
                        user_agent: s.user_agent.clone(),
                        cookies: Vec::new(),
                        completed_automatically: false,
                        cf_clearance_refreshed: false,
                        accept_language: Some(s.accept_language.clone()),
                    }))
                } else {
                    Some(Err(anyhow::anyhow!("读取 WebView2 Cookie 失败: {err}")))
                };
                let hwnd = s.hwnd;
                drop(s);
                unsafe {
                    let _ = DestroyWindow(hwnd);
                }
            }
        }
    }
}

pub(crate) fn run_webview_auth_win32(
    site_origin: &str,
    mode: AuthMode,
    user_data_dir: &Path,
    proxy_url: Option<&str>,
    injected_cookies: &[StoredCookie],
    cancel: Arc<AtomicBool>,
) -> Result<AuthResult> {
    let _com = ComGuard::init_sta()?;
    std::fs::create_dir_all(user_data_dir).context("创建 WebView2 用户数据目录失败")?;

    register_window_class();
    let hwnd = create_auth_window(&mode)?;

    let user_data_str = user_data_dir.to_string_lossy().to_string();
    let environment = create_environment(&user_data_str, proxy_url)?;
    let controller = create_controller(&environment, hwnd)?;
    let webview = unsafe { controller.CoreWebView2() }.context("获取 CoreWebView2 实例失败")?;

    sync_controller_bounds(hwnd, &controller);
    unsafe {
        let _ = controller.SetIsVisible(true);
    }

    let user_agent = read_user_agent(&webview).unwrap_or_else(|| {
        "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36 Edg/131.0.0.0".to_string()
    });
    let accept_language = detect_system_accept_language();

    let nav_target_url = target_url_for_mode(site_origin, &mode);
    let normalized_site_origin = site_origin.trim_end_matches('/').to_string();
    let cookie_scope_origin = if mode.is_cf_challenge() {
        extract_url_origin(&nav_target_url).unwrap_or_else(|| normalized_site_origin.clone())
    } else {
        normalized_site_origin.clone()
    };

    // 过盾模式下先清除 WebView2 内旧 `cf_clearance`，促使 Cloudflare 重新签发新通行凭据；
    // 随后对过盾/浏览模式预注入当前有效会话与生态 Cookie，让弹窗内天然保持已登录状态。
    if mode.is_cf_challenge() {
        let existing =
            read_initial_cookies_blocking(&webview, &cookie_scope_origin).unwrap_or_default();
        clear_cf_clearance_cookie(&webview, &cookie_scope_origin, &existing);
    }
    if !injected_cookies.is_empty()
        && matches!(
            mode,
            AuthMode::CfChallenge { .. }
                | AuthMode::CfChallengeSilent { .. }
                | AuthMode::WebBrowser { .. }
        )
    {
        inject_cookies_into_webview(&webview, site_origin, injected_cookies);
    }

    // 顺序屏障：确保前面清理/注入的 Cookie 已落地后再读取初始基线并触发导航
    let (_initial_cookies, initial_t, initial_cf) = match &mode {
        AuthMode::HtmlViewer { .. } => (Vec::new(), None, None),
        AuthMode::WebBrowser { .. } => {
            let _ = read_initial_cookies_blocking(&webview, site_origin);
            (Vec::new(), None, None)
        }
        _ => {
            let cookies =
                read_initial_cookies_blocking(&webview, &cookie_scope_origin).unwrap_or_default();
            let init_t = find_cookie_value(&cookies, "_t").map(str::to_string);
            let init_cf = find_cookie_value(&cookies, "cf_clearance").map(str::to_string);
            if mode.is_cf_challenge() {
                debug!(
                    scope_origin = %cookie_scope_origin,
                    cleared_cf = init_cf.is_none(),
                    has_login_token = init_t.is_some(),
                    "过盾前 WebView2 Cookie 预置与顺序屏障完成"
                );
            }
            (cookies, init_t, init_cf)
        }
    };
    let silent_timeout = match &mode {
        AuthMode::CfChallengeSilent { timeout_secs, .. } => {
            Some(Duration::from_secs((*timeout_secs).clamp(4, 30)))
        }
        _ => None,
    };

    let state = Rc::new(RefCell::new(PopupState {
        hwnd,
        site_origin: normalized_site_origin,
        cookie_scope_origin,
        mode: mode.clone(),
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
        cancel,
        started_at: Instant::now(),
        silent_timeout,
        nav_token: 0,
        new_window_token: 0,
    }));

    // 将窗口关联指针存入 GWLP_USERDATA
    let raw_ptr = Rc::into_raw(state.clone());
    unsafe {
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, raw_ptr as isize);
    }

    // 绑定导航完成回调
    let nav_weak = Rc::downgrade(&state);
    let nav_handler = NavigationCompletedEventHandler::create(Box::new(move |_sender, _args| {
        if let Some(state_rc) = nav_weak.upgrade() {
            if PopupState::maybe_abort_silent(&state_rc) {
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
    let mut nav_token = 0_i64;
    unsafe {
        webview
            .add_NavigationCompleted(&nav_handler, &mut nav_token)
            .context("注册 NavigationCompleted 回调失败")?;
    }
    state.borrow_mut().nav_token = nav_token;

    // 承接登录页内第三方 OAuth 等发起的新窗口请求，在当前 WebView2 会话内直接跳转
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
                    let wide = to_wide_null(trimmed);
                    let _ = unsafe { nw_webview.Navigate(PCWSTR::from_raw(wide.as_ptr())) };
                }
            }
            Ok(())
        }));
    let mut new_window_token = 0_i64;
    unsafe {
        webview
            .add_NewWindowRequested(&new_window_handler, &mut new_window_token)
            .context("注册 NewWindowRequested 回调失败")?;
    }
    state.borrow_mut().new_window_token = new_window_token;

    // 启动仅存活于弹窗生命周期的轮询定时器（检测挑战页 JS 自动写 Cookie 与超时/取消控制）
    if !matches!(
        mode,
        AuthMode::WebBrowser { .. } | AuthMode::HtmlViewer { .. }
    ) {
        let poll_ms = if mode.is_silent_hidden() {
            CF_SILENT_POLL_INTERVAL_MS
        } else {
            AUTH_POLL_INTERVAL_MS
        };
        unsafe {
            let _ = SetTimer(Some(hwnd), AUTH_POLL_TIMER_ID, poll_ms, None);
        }
    }

    match &mode {
        AuthMode::HtmlViewer { html, .. } => {
            let html_wide = to_wide_null(html);
            unsafe {
                webview
                    .NavigateToString(PCWSTR::from_raw(html_wide.as_ptr()))
                    .context("加载 WebView2 HTML 内容失败")?;
            }
        }
        _ => {
            let url_wide = to_wide_null(&nav_target_url);
            unsafe {
                webview
                    .Navigate(PCWSTR::from_raw(url_wide.as_ptr()))
                    .context("导航至目标页面失败")?;
            }
        }
    }
    unsafe {
        if !mode.is_silent_hidden() {
            let _ = ShowWindow(hwnd, SW_SHOW);
            let _ = UpdateWindow(hwnd);
            let _ = SetFocus(Some(hwnd));
        }
    }

    let mut msg = MSG::default();
    loop {
        let ret = unsafe { GetMessageW(&mut msg, None, 0, 0).0 };
        if ret == -1 {
            return Err(windows::core::Error::from_thread().into());
        }
        if ret == 0 {
            break;
        }
        unsafe {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }

    let result = {
        let mut guard = state.borrow_mut();
        guard.finished.take()
    };
    result.unwrap_or_else(|| Err(anyhow::anyhow!("WebView2 认证窗口已退出")))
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
    .context("创建 Win32 WebView2 容器窗口失败")?;

    // 按当前显示器 DPI 缩放并定位窗口（静默过盾放置于离屏坐标避免闪烁和遮挡）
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

fn create_environment(user_data_dir: &str, proxy_url: Option<&str>) -> Result<ICoreWebView2Environment> {
    let (tx, rx) = mpsc::channel();
    let dir_wide = to_wide_null(user_data_dir);
    let proxy_arg = proxy_url.and_then(normalize_webview_proxy_arg);
    if let Some(ref arg) = proxy_arg {
        info!(proxy_arg = %arg, "WebView2 将应用自定义网络代理");
    }
    let env_options: Option<ICoreWebView2EnvironmentOptions> = proxy_arg.map(|arg| {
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
    .map_err(|err| anyhow::anyhow!("创建 WebView2 Environment 失败: {err}"))?;

    let env = rx
        .recv()
        .context("接收 WebView2 Environment 结果失败")?
        .context("WebView2 Environment 初始化失败（请确认已安装 WebView2 Runtime）")?;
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
    .map_err(|err| anyhow::anyhow!("创建 WebView2 Controller 失败: {err}"))?;

    let controller = rx
        .recv()
        .context("接收 WebView2 Controller 结果失败")?
        .context("WebView2 Controller 初始化失败")?;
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
        // 超过 9999-12-31T23:59:59Z 的极大异常值钳位到安全上限，防止整型溢出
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
        WM_CLOSE => {
            if let Some(state_rc) = borrow_window_state(hwnd) {
                let (is_html_viewer, is_web_browser) = {
                    let s = state_rc.borrow();
                    (
                        matches!(s.mode, AuthMode::HtmlViewer { .. }),
                        matches!(s.mode, AuthMode::WebBrowser { .. }),
                    )
                };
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

                let should_trigger_capture = {
                    let mut s = state_rc.borrow_mut();
                    if s.finished.is_some() {
                        false
                    } else if s.closing {
                        // 第二次点关闭时强制销毁窗口，避免卡死；WebBrowser 仍正常结束浏览
                        s.finished = if is_web_browser {
                            Some(Ok(AuthResult {
                                site_origin: s.site_origin.clone(),
                                user_agent: s.user_agent.clone(),
                                cookies: Vec::new(),
                                completed_automatically: false,
                                cf_clearance_refreshed: false,
                                accept_language: Some(s.accept_language.clone()),
                            }))
                        } else {
                            Some(Err(anyhow::anyhow!("用户关闭了 WebView2 窗口")))
                        };
                        false
                    } else {
                        s.closing = true;
                        true
                    }
                };
                unsafe {
                    let _ = KillTimer(Some(hwnd), AUTH_POLL_TIMER_ID);
                }
                if should_trigger_capture {
                    PopupState::inspect_and_maybe_finish(&state_rc, true);
                } else {
                    unsafe {
                        let _ = DestroyWindow(hwnd);
                    }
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
                    let s = state_rc.borrow();
                    unsafe {
                        let _ = KillTimer(Some(hwnd), AUTH_POLL_TIMER_ID);
                        let _ = s.webview.remove_NavigationCompleted(s.nav_token);
                        let _ = s.webview.remove_NewWindowRequested(s.new_window_token);
                        let _ = s.controller.Close();
                    }
                }
                drop(state_rc);
            }
            unsafe {
                PostQuitMessage(0);
            }
            LRESULT(0)
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, w_param, l_param) },
    }
}

#[cfg(test)]
mod tests {
    use super::webview_cookie_expires_at;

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
}
