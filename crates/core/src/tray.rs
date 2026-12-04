//! Windows 原生系统托盘（`Shell_NotifyIconW`）、托盘右键菜单与主窗口显隐控制。

use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, Ordering},
};

use anyhow::Result;

/// 托盘触发的控制指令。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrayCommand {
    ShowWindow,
    ToggleTheme,
    Quit,
}

const CMD_SHOW_WINDOW: u32 = 1001;
const CMD_TOGGLE_THEME: u32 = 1002;
const CMD_QUIT: u32 = 1003;

/// 将 Win32 菜单命令 ID 映射为强类型 `TrayCommand`。
pub fn command_from_menu_id(id: u32) -> Option<TrayCommand> {
    match id {
        CMD_SHOW_WINDOW => Some(TrayCommand::ShowWindow),
        CMD_TOGGLE_THEME => Some(TrayCommand::ToggleTheme),
        CMD_QUIT => Some(TrayCommand::Quit),
        _ => None,
    }
}

/// 托盘后台线程生命周期守卫；`Drop` 时清理托盘图标并安全结束消息循环线程。
pub struct TrayHandle {
    #[cfg(target_os = "windows")]
    lifecycle: Arc<Mutex<win_impl::TrayLifecycleState>>,
    stopped: Arc<AtomicBool>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl Drop for TrayHandle {
    fn drop(&mut self) {
        self.stopped.store(true, Ordering::SeqCst);
        #[cfg(target_os = "windows")]
        {
            let raw = if let Ok(mut guard) = self.lifecycle.lock() {
                guard.stopped = true;
                std::mem::replace(&mut guard.hwnd, 0)
            } else {
                0
            };
            if raw != 0 {
                win_impl::post_close_tray_window(raw);
            }
        }
        if let Some(handle) = self.thread.take() {
            let _ = handle.join();
        }
    }
}

/// 启动桌面系统托盘图标与右键菜单（独立消息线程，不阻塞 UI 主线程）。
pub fn start_system_tray(
    tooltip: &str,
    on_command: impl Fn(TrayCommand) + Send + 'static,
) -> Result<TrayHandle> {
    #[cfg(target_os = "windows")]
    {
        win_impl::spawn_tray_thread(tooltip.to_string(), Box::new(on_command))
    }

    #[cfg(not(target_os = "windows"))]
    {
        let _ = (tooltip, on_command);
        anyhow::bail!("当前平台暂未实现系统托盘")
    }
}

/// 枚举当前进程的顶层可见窗口并提取主窗口 `HWND`（转换为 `isize` 存储）。
pub fn find_current_process_main_window() -> Option<isize> {
    #[cfg(target_os = "windows")]
    {
        win_impl::find_main_window_hwnd()
    }

    #[cfg(not(target_os = "windows"))]
    {
        None
    }
}

/// 通过 `HWND` 隐藏指定主窗口（用于最小化到系统托盘）。
pub fn hide_window_by_hwnd(hwnd: isize) {
    #[cfg(target_os = "windows")]
    win_impl::hide_window(hwnd);

    #[cfg(not(target_os = "windows"))]
    let _ = hwnd;
}

/// 通过 `HWND` 恢复并前置显示主窗口。
pub fn show_and_restore_window_by_hwnd(hwnd: isize) {
    #[cfg(target_os = "windows")]
    win_impl::show_and_restore_window(hwnd);

    #[cfg(not(target_os = "windows"))]
    let _ = hwnd;
}

#[cfg(target_os = "windows")]
mod win_impl {
    use std::{
        ffi::c_void,
        mem,
        sync::{
            Arc, Mutex, Once,
            atomic::{AtomicBool, Ordering},
        },
    };

    use anyhow::Result;
    use tracing::warn;
    use windows::{
        Win32::{
            Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, POINT, WPARAM},
            System::{
                LibraryLoader::GetModuleHandleW,
                Threading::GetCurrentProcessId,
            },
            UI::{
                Shell::{
                    NIF_ICON, NIF_MESSAGE, NIF_TIP, NIM_ADD, NIM_DELETE, NOTIFYICONDATAW,
                    Shell_NotifyIconW,
                },
                WindowsAndMessaging::{
                    AppendMenuW, CreatePopupMenu, CreateWindowExW, DefWindowProcW, DestroyMenu,
                    DestroyWindow, DispatchMessageW, EnumWindows, GW_OWNER, GWL_EXSTYLE,
                    GWLP_USERDATA, GetClassNameW, GetCursorPos, GetMessageW, GetWindow,
                    GetWindowLongPtrW, GetWindowLongW, GetWindowThreadProcessId, HICON,
                    IDI_APPLICATION, IMAGE_ICON, IsIconic, IsWindow, IsWindowVisible,
                    LR_DEFAULTCOLOR, LoadIconW, LoadImageW, MF_SEPARATOR, MF_STRING, MSG,
                    PostMessageW, PostQuitMessage, RegisterClassW, RegisterWindowMessageW,
                    SW_HIDE, SW_RESTORE, SW_SHOW, SetForegroundWindow, SetWindowLongPtrW,
                    ShowWindow, TPM_NONOTIFY, TPM_RETURNCMD, TPM_RIGHTBUTTON, TrackPopupMenu,
                    TranslateMessage, WM_APP, WM_CLOSE, WM_CONTEXTMENU, WM_DESTROY,
                    WM_LBUTTONDBLCLK, WM_LBUTTONUP, WM_NCDESTROY, WM_NULL, WM_RBUTTONUP,
                    WNDCLASSW, WS_EX_TOOLWINDOW, WS_OVERLAPPEDWINDOW,
                },
            },
        },
    };
    use windows_core::{BOOL, PCWSTR, w};

    use super::{
        CMD_QUIT, CMD_SHOW_WINDOW, CMD_TOGGLE_THEME, TrayCommand, TrayHandle,
        command_from_menu_id,
    };

    const TRAY_CLASS_NAME: PCWSTR = w!("LinuxdoDesktopTrayMessageWindow");
    const TRAY_CLASS_STR: &str = "LinuxdoDesktopTrayMessageWindow";
    const WM_TRAY_CALLBACK: u32 = WM_APP + 42;
    const TRAY_ICON_ID: u32 = 1;

    static REGISTER_TRAY_CLASS: Once = Once::new();

    #[derive(Default)]
    pub(super) struct TrayLifecycleState {
        pub hwnd: isize,
        pub stopped: bool,
    }

    struct TrayThreadState {
        callback: Box<dyn Fn(TrayCommand) + Send>,
        taskbar_created_msg: u32,
        nid: NOTIFYICONDATAW,
        tooltip: String,
        hicon: HICON,
    }

    fn load_tray_icon() -> HICON {
        unsafe {
            let hmod = GetModuleHandleW(None).unwrap_or_default();
            if let Ok(handle) = LoadImageW(
                Some(HINSTANCE(hmod.0)),
                PCWSTR(std::ptr::without_provenance::<u16>(1)),
                IMAGE_ICON,
                16,
                16,
                LR_DEFAULTCOLOR,
            ) && !handle.is_invalid()
            {
                return HICON(handle.0);
            }
            LoadIconW(None, IDI_APPLICATION).unwrap_or_default()
        }
    }

    fn make_nid(hwnd: HWND, hicon: HICON, tooltip: &str) -> NOTIFYICONDATAW {
        let mut nid = NOTIFYICONDATAW {
            cbSize: mem::size_of::<NOTIFYICONDATAW>() as u32,
            hWnd: hwnd,
            uID: TRAY_ICON_ID,
            uFlags: NIF_MESSAGE | NIF_ICON | NIF_TIP,
            uCallbackMessage: WM_TRAY_CALLBACK,
            hIcon: hicon,
            ..Default::default()
        };
        let tip_utf16: Vec<u16> = tooltip.encode_utf16().collect();
        let copy_len = tip_utf16.len().min(nid.szTip.len().saturating_sub(1));
        nid.szTip[..copy_len].copy_from_slice(&tip_utf16[..copy_len]);
        nid
    }

    fn show_context_menu(hwnd: HWND, on_command: &(dyn Fn(TrayCommand) + Send)) {
        unsafe {
            let Ok(hmenu) = CreatePopupMenu() else {
                return;
            };
            let _ = AppendMenuW(
                hmenu,
                MF_STRING,
                CMD_SHOW_WINDOW as usize,
                w!("显示 Linux.do Desktop"),
            );
            let _ = AppendMenuW(
                hmenu,
                MF_STRING,
                CMD_TOGGLE_THEME as usize,
                w!("切换深浅主题"),
            );
            let _ = AppendMenuW(hmenu, MF_SEPARATOR, 0, PCWSTR::null());
            let _ = AppendMenuW(hmenu, MF_STRING, CMD_QUIT as usize, w!("退出程序"));

            let mut pt = POINT::default();
            let _ = GetCursorPos(&mut pt);
            let _ = SetForegroundWindow(hwnd);
            let picked = TrackPopupMenu(
                hmenu,
                TPM_RIGHTBUTTON | TPM_RETURNCMD | TPM_NONOTIFY,
                pt.x,
                pt.y,
                None,
                hwnd,
                None,
            );
            let _ = PostMessageW(Some(hwnd), WM_NULL, WPARAM(0), LPARAM(0));
            let _ = DestroyMenu(hmenu);

            if picked.0 > 0
                && let Some(cmd) = command_from_menu_id(picked.0 as u32)
            {
                on_command(cmd);
            }
        }
    }

    unsafe extern "system" fn tray_wnd_proc(
        hwnd: HWND,
        msg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        let state_ptr = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *mut TrayThreadState;
        if !state_ptr.is_null() {
            let state = unsafe { &mut *state_ptr };
            if state.taskbar_created_msg != 0 && msg == state.taskbar_created_msg {
                state.nid = make_nid(hwnd, state.hicon, &state.tooltip);
                let _ = unsafe { Shell_NotifyIconW(NIM_ADD, &state.nid) };
                return LRESULT(0);
            }
            if msg == WM_TRAY_CALLBACK {
                let mouse_event = (lparam.0 as u32) & 0xFFFF;
                match mouse_event {
                    WM_LBUTTONUP | WM_LBUTTONDBLCLK => {
                        (state.callback)(TrayCommand::ShowWindow);
                    }
                    WM_RBUTTONUP | WM_CONTEXTMENU => {
                        show_context_menu(hwnd, state.callback.as_ref());
                    }
                    _ => {}
                }
                return LRESULT(0);
            }
            if msg == WM_CLOSE {
                let _ = unsafe { Shell_NotifyIconW(NIM_DELETE, &state.nid) };
                let _ = unsafe { DestroyWindow(hwnd) };
                return LRESULT(0);
            }
            if msg == WM_DESTROY {
                let _ = unsafe { Shell_NotifyIconW(NIM_DELETE, &state.nid) };
                unsafe { PostQuitMessage(0) };
                return LRESULT(0);
            }
            if msg == WM_NCDESTROY {
                unsafe { SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0) };
                let _ = unsafe { Box::from_raw(state_ptr) };
                return unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) };
            }
        }
        if msg == WM_DESTROY {
            unsafe { PostQuitMessage(0) };
            return LRESULT(0);
        }
        unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
    }

    fn ensure_tray_window_class(hinstance: HINSTANCE) {
        REGISTER_TRAY_CLASS.call_once(|| unsafe {
            let wc = WNDCLASSW {
                lpfnWndProc: Some(tray_wnd_proc),
                hInstance: hinstance,
                lpszClassName: TRAY_CLASS_NAME,
                hIcon: LoadIconW(None, IDI_APPLICATION).unwrap_or_default(),
                hCursor: LoadIconW(None, IDI_APPLICATION)
                    .map(|h| windows::Win32::UI::WindowsAndMessaging::HCURSOR(h.0))
                    .unwrap_or_default(),
                ..Default::default()
            };
            RegisterClassW(&wc);
        });
    }

    pub(super) fn spawn_tray_thread(
        tooltip: String,
        on_command: Box<dyn Fn(TrayCommand) + Send + 'static>,
    ) -> Result<TrayHandle> {
        let lifecycle = Arc::new(Mutex::new(TrayLifecycleState::default()));
        let stopped = Arc::new(AtomicBool::new(false));

        let lifecycle_for_thread = Arc::clone(&lifecycle);
        let stopped_for_thread = Arc::clone(&stopped);
        let thread = std::thread::Builder::new()
            .name("linuxdo-tray".to_string())
            .spawn(move || unsafe {
                if lifecycle_for_thread.lock().is_ok_and(|g| g.stopped)
                    || stopped_for_thread.load(Ordering::Acquire)
                {
                    return;
                }

                let hmod = GetModuleHandleW(None).unwrap_or_default();
                let hinstance = HINSTANCE(hmod.0);
                ensure_tray_window_class(hinstance);

                let hwnd = match CreateWindowExW(
                    Default::default(),
                    TRAY_CLASS_NAME,
                    w!("Linux.do Desktop Tray"),
                    WS_OVERLAPPEDWINDOW,
                    0,
                    0,
                    0,
                    0,
                    None,
                    None,
                    Some(hinstance),
                    None,
                ) {
                    Ok(h) if !h.is_invalid() => h,
                    Ok(_) => {
                        warn!("创建托盘消息窗口返回无效句柄");
                        return;
                    }
                    Err(err) => {
                        warn!("创建托盘消息窗口失败: {err}");
                        return;
                    }
                };

                let taskbar_created_msg = RegisterWindowMessageW(w!("TaskbarCreated"));
                let hicon = load_tray_icon();
                let nid = make_nid(hwnd, hicon, &tooltip);

                let boxed = Box::new(TrayThreadState {
                    callback: on_command,
                    taskbar_created_msg,
                    nid,
                    tooltip,
                    hicon,
                });
                let state_ptr = Box::into_raw(boxed);
                SetWindowLongPtrW(hwnd, GWLP_USERDATA, state_ptr as isize);

                let added = Shell_NotifyIconW(NIM_ADD, &(*state_ptr).nid).as_bool();
                if !added {
                    warn!("Shell_NotifyIconW(NIM_ADD) 返回 false，将在消息循环继续");
                }

                let should_abort = {
                    match lifecycle_for_thread.lock() {
                        Ok(mut guard) => {
                            if guard.stopped || stopped_for_thread.load(Ordering::Acquire) {
                                true
                            } else {
                                guard.hwnd = hwnd.0 as isize;
                                false
                            }
                        }
                        Err(_) => true,
                    }
                };
                if should_abort {
                    let _ = Shell_NotifyIconW(NIM_DELETE, &(*state_ptr).nid);
                    let _ = DestroyWindow(hwnd);
                    return;
                }

                let mut msg = MSG::default();
                while !stopped_for_thread.load(Ordering::Relaxed)
                    && GetMessageW(&mut msg, None, 0, 0).as_bool()
                {
                    let _ = TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                }
            })?;

        Ok(TrayHandle {
            lifecycle,
            stopped,
            thread: Some(thread),
        })
    }

    pub(super) fn post_close_tray_window(raw_hwnd: isize) {
        let hwnd = HWND(raw_hwnd as *mut c_void);
        unsafe {
            if IsWindow(Some(hwnd)).as_bool() {
                let _ = PostMessageW(Some(hwnd), WM_CLOSE, WPARAM(0), LPARAM(0));
            }
        }
    }

    struct EnumMainWinCtx {
        pid: u32,
        visible_found: Option<isize>,
        hidden_found: Option<isize>,
    }

    unsafe fn is_current_process_window(hwnd: HWND) -> bool {
        if !unsafe { IsWindow(Some(hwnd)) }.as_bool() {
            return false;
        }
        let mut owner_pid = 0u32;
        unsafe { GetWindowThreadProcessId(hwnd, Some(&mut owner_pid)) };
        owner_pid != 0 && owner_pid == unsafe { GetCurrentProcessId() }
    }

    unsafe extern "system" fn enum_main_win_proc(hwnd: HWND, lparam: LPARAM) -> BOOL {
        let ctx = unsafe { &mut *(lparam.0 as *mut EnumMainWinCtx) };
        let mut owner_pid = 0u32;
        unsafe { GetWindowThreadProcessId(hwnd, Some(&mut owner_pid)) };
        if owner_pid != ctx.pid {
            return BOOL(1);
        }
        let mut cls_buf = [0u16; 128];
        let cls_len = unsafe { GetClassNameW(hwnd, &mut cls_buf) };
        if cls_len > 0 {
            let cls = String::from_utf16_lossy(&cls_buf[..cls_len as usize]);
            if cls == TRAY_CLASS_STR {
                return BOOL(1);
            }
        }
        // 跳过带所有者或 WS_EX_TOOLWINDOW 的辅助窗口（例如 WebView2 子弹窗），防止托盘隐藏后误命中
        if unsafe { GetWindow(hwnd, GW_OWNER) }
            .ok()
            .is_some_and(|owner| !owner.is_invalid())
        {
            return BOOL(1);
        }
        let ex_style = unsafe { GetWindowLongW(hwnd, GWL_EXSTYLE) } as u32;
        if (ex_style & WS_EX_TOOLWINDOW.0) != 0 {
            return BOOL(1);
        }
        if unsafe { IsWindowVisible(hwnd) }.as_bool() {
            ctx.visible_found = Some(hwnd.0 as isize);
            return BOOL(0);
        }
        if ctx.hidden_found.is_none() {
            ctx.hidden_found = Some(hwnd.0 as isize);
        }
        BOOL(1)
    }

    pub(super) fn find_main_window_hwnd() -> Option<isize> {
        let mut ctx = EnumMainWinCtx {
            pid: unsafe { GetCurrentProcessId() },
            visible_found: None,
            hidden_found: None,
        };
        let ptr = (&mut ctx as *mut EnumMainWinCtx) as isize;
        let _ = unsafe { EnumWindows(Some(enum_main_win_proc), LPARAM(ptr)) };
        ctx.visible_found.or(ctx.hidden_found)
    }

    pub(super) fn hide_window(raw_hwnd: isize) {
        let hwnd = HWND(raw_hwnd as *mut c_void);
        unsafe {
            if is_current_process_window(hwnd) {
                let _ = ShowWindow(hwnd, SW_HIDE);
            }
        }
    }

    pub(super) fn show_and_restore_window(raw_hwnd: isize) {
        let hwnd = HWND(raw_hwnd as *mut c_void);
        unsafe {
            if is_current_process_window(hwnd) {
                let _ = ShowWindow(hwnd, SW_SHOW);
                if IsIconic(hwnd).as_bool() {
                    let _ = ShowWindow(hwnd, SW_RESTORE);
                }
                let _ = SetForegroundWindow(hwnd);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn maps_tray_menu_command_ids_accurately() {
        assert_eq!(command_from_menu_id(CMD_SHOW_WINDOW), Some(TrayCommand::ShowWindow));
        assert_eq!(command_from_menu_id(CMD_TOGGLE_THEME), Some(TrayCommand::ToggleTheme));
        assert_eq!(command_from_menu_id(CMD_QUIT), Some(TrayCommand::Quit));
        assert_eq!(command_from_menu_id(0), None);
        assert_eq!(command_from_menu_id(9999), None);
    }

    #[cfg(target_os = "windows")]
    #[test]
    fn start_and_immediate_drop_tray_never_blocks_or_deadlocks() {
        let start = std::time::Instant::now();
        let handle = start_system_tray("Linux.do Desktop Test Tray", |_| {}).unwrap();
        assert!(
            start.elapsed() < std::time::Duration::from_millis(500),
            "start_system_tray 不应阻塞调用线程，实际耗时 {:?}",
            start.elapsed()
        );
        drop(handle);
    }
}
