//! Windows 原生系统桌面弹窗（WinRT Toast）、AUMID 注册与当前用户开始菜单快捷方式维护。

use std::path::{Path, PathBuf};

use anyhow::{Result, bail};

/// 注册到当前用户的 Application User Model ID，与安装包开始菜单快捷方式保持严格一致。
pub const APP_USER_MODEL_ID: &str = "LinuxDo.Desktop";

/// 应用通知在 Windows 注册表与系统设置中的展示名称。
pub const APP_DISPLAY_NAME: &str = "Linux.do Desktop";

/// 当前用户开始菜单 Programs 目录下的快捷方式文件名（与 Inno Setup `[Icons]` 一致）。
pub const START_MENU_SHORTCUT_FILENAME: &str = "Linux.do Desktop.lnk";

/// 普通无具体目标 Toast 使用的默认协议激活回拉 URI（避免无 COM LocalServer 时 `foreground` 失效）。
pub const DEFAULT_TOAST_LAUNCH_URI: &str = "linuxdo-desktop://notifications?site=linuxdo";

/// Win32 经典协议激活 Toast 在 Windows 动作中心（Action Center）留存所需的固定 stub Activator CLSID。
///
/// 须与 `packaging/windows/linuxdo-desktop.iss` 中 `[Icons]` 的 `AppUserModelToastActivatorCLSID` 保持严格一致；
/// 所有 Toast XML 继续保持 `activationType="protocol"` 走 URL 协议回拉，不注册无 LocalServer 的 COM 类。
pub const TOAST_ACTIVATOR_CLSID: &str = "{D4A7C21E-9B45-4F8A-8E13-7B2C9A4F6D18}";

/// 已解析的开始菜单快捷方式（`.lnk`）元数据快照。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StartMenuShortcutMetadata {
    /// 快捷方式指向的可执行文件路径。
    pub target_path: Option<PathBuf>,
    /// 快捷方式属性存储中写入的 `System.AppUserModel.ID`。
    pub app_user_model_id: Option<String>,
    /// 快捷方式属性存储中写入的 `System.AppUserModel.ToastActivatorCLSID`（标准格式如 `{...}`）。
    pub toast_activator_clsid: Option<String>,
}

/// 开始菜单快捷方式维护策略判定结果。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StartMenuShortcutDecision {
    /// 目标快捷方式不存在，需新建。
    Create,
    /// 目标快捷方式缺失/失效/AUMID 或 stub ToastActivatorCLSID 不一致/或由可接管的便携副本切换而来，需更新。
    Update,
    /// 现有快捷方式指向仍有效的安装版可执行文件，但仅缺少或不匹配 AUMID / ToastActivatorCLSID；
    /// 当前运行便携版时应原地保留原目标路径，仅补写或修正属性存储。
    UpdatePropertiesInPlace,
    /// 已指向有效可执行文件且 AUMID 与 stub CLSID 均合规（或为有效的安装版目录且当前运行便携版），保留现有不争抢。
    KeepExisting,
}

/// 实际执行开始菜单快捷方式维护后的结果。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StartMenuShortcutAction {
    /// 新建了 `.lnk` 快捷方式。
    Created,
    /// 更新修复了 `.lnk` 快捷方式。
    Updated,
    /// 保留了现有 `.lnk` 快捷方式（零磁盘写入）。
    KeptExisting,
}

fn normalize_comparable_path(path: &Path) -> String {
    let raw = path.to_string_lossy();
    let trimmed = raw.trim();
    let without_verbatim = trimmed
        .strip_prefix(r"\\?\UNC\")
        .map(|rest| format!(r"\\{rest}"))
        .or_else(|| trimmed.strip_prefix(r"\\?\").map(str::to_string))
        .unwrap_or_else(|| trimmed.to_string());
    let slashes_fixed = without_verbatim.replace('/', r"\");
    // 保留盘符根目录（如 `C:\`）与 UNC 根，其余剥除末尾反斜杠
    if slashes_fixed.len() > 3 && slashes_fixed.ends_with('\\') {
        slashes_fixed.trim_end_matches('\\').to_string()
    } else {
        slashes_fixed
    }
}

/// 在不区分大小写及斜杠差异的前提下判断两个 Windows 路径是否指向同一位置。
pub(crate) fn paths_equivalent(a: &Path, b: &Path) -> bool {
    let na = normalize_comparable_path(a);
    let nb = normalize_comparable_path(b);
    !na.is_empty() && na.eq_ignore_ascii_case(&nb)
}

/// 判断快捷方式中的 `ToastActivatorCLSID` 是否与固定 stub CLSID 常量一致（忽略大小写与外围大括号差异）。
pub fn is_expected_toast_activator_clsid(raw: &str) -> bool {
    fn strip_braces(s: &str) -> &str {
        let trimmed = s.trim();
        trimmed
            .strip_prefix('{')
            .and_then(|inner| inner.strip_suffix('}'))
            .unwrap_or(trimmed)
    }

    let expected = strip_braces(TOAST_ACTIVATOR_CLSID);
    let actual = strip_braces(raw);
    !actual.is_empty() && actual.eq_ignore_ascii_case(expected)
}

/// 根据已有快捷方式状态与安装/便携所有权规则，决策是否需要创建、更新、原地修补属性或保留开始菜单快捷方式。
pub fn decide_start_menu_shortcut_action(
    existing: Option<&StartMenuShortcutMetadata>,
    current_exe: &Path,
    existing_target_exists: bool,
    existing_target_is_installed: bool,
    current_exe_is_installed: bool,
) -> StartMenuShortcutDecision {
    let Some(meta) = existing else {
        return StartMenuShortcutDecision::Create;
    };

    let Some(existing_target) = meta.target_path.as_deref() else {
        return StartMenuShortcutDecision::Update;
    };
    if !existing_target_exists {
        return StartMenuShortcutDecision::Update;
    }

    let aumid_matches = meta
        .app_user_model_id
        .as_deref()
        .is_some_and(|id| id == APP_USER_MODEL_ID);
    let clsid_matches = meta
        .toast_activator_clsid
        .as_deref()
        .is_some_and(is_expected_toast_activator_clsid);

    if paths_equivalent(existing_target, current_exe) {
        return if aumid_matches && clsid_matches {
            StartMenuShortcutDecision::KeepExisting
        } else {
            StartMenuShortcutDecision::Update
        };
    }

    // 先判断原目标归属：若现有快捷方式指向仍有效的安装版目录且当前运行便携版，
    // 合规时保持不争抢，缺损 AUMID/CLSID 时原地保留原安装版目标并仅修补属性，严禁改指便携路径。
    if existing_target_is_installed && !current_exe_is_installed {
        if aumid_matches && clsid_matches {
            StartMenuShortcutDecision::KeepExisting
        } else {
            StartMenuShortcutDecision::UpdatePropertiesInPlace
        }
    } else {
        StartMenuShortcutDecision::Update
    }
}

/// 返回当前用户的 HKCU AUMID 注册表子键路径。
pub fn aumid_registry_subkey() -> String {
    format!(r"Software\Classes\AppUserModelId\{APP_USER_MODEL_ID}")
}

/// 构造 `HKCU\Software\Classes\AppUserModelId\LinuxDo.Desktop` 所需的基础键值集合。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AumidRegistryFields {
    pub subkey: String,
    pub display_name: &'static str,
    pub icon_uri: Option<String>,
    pub show_in_settings: u32,
}

/// 生成供注册表写入与校验的 AUMID 元数据字段。
pub fn build_aumid_registration_fields(exe_path: Option<&Path>) -> AumidRegistryFields {
    let icon_uri = exe_path.and_then(|path| {
        let raw = path.to_string_lossy();
        let trimmed = raw.trim();
        if trimmed.is_empty() || trimmed.chars().any(|c| c.is_control()) {
            None
        } else {
            Some(trimmed.to_string())
        }
    });

    AumidRegistryFields {
        subkey: aumid_registry_subkey(),
        display_name: APP_DISPLAY_NAME,
        icon_uri,
        show_in_settings: 1,
    }
}

/// 判断字符是否属于 XML 1.0 禁止的非空白控制字符。
fn is_invalid_xml_control(ch: char) -> bool {
    matches!(
        ch as u32,
        0x00..=0x08 | 0x0B | 0x0C | 0x0E..=0x1F
    )
}

/// 对 Toast XML 文本做严格安全转义，避免尖括号、引号或非法控制字符破坏 XML 结构。
pub fn escape_xml_text(input: &str) -> String {
    let mut escaped = String::with_capacity(input.len());
    for ch in input.chars() {
        if is_invalid_xml_control(ch) {
            continue;
        }
        match ch {
            '&' => escaped.push_str("&amp;"),
            '<' => escaped.push_str("&lt;"),
            '>' => escaped.push_str("&gt;"),
            '"' => escaped.push_str("&quot;"),
            '\'' => escaped.push_str("&apos;"),
            _ => escaped.push(ch),
        }
    }
    escaped
}

fn build_toast_xml_inner(title: &str, body: &str, launch_uri: Option<&str>) -> String {
    let clean_title = title.trim();
    let safe_title = if clean_title.is_empty() {
        APP_DISPLAY_NAME.to_string()
    } else {
        escape_xml_text(clean_title)
    };
    let safe_body = escape_xml_text(body.trim());

    let clean_launch = launch_uri
        .map(|u| {
            u.trim()
                .chars()
                .filter(|c| !c.is_control())
                .collect::<String>()
        })
        .filter(|u| !u.is_empty());

    let effective_launch = clean_launch.unwrap_or_else(|| DEFAULT_TOAST_LAUNCH_URI.to_string());
    let escaped_uri = escape_xml_text(&effective_launch);
    format!(
        "<toast activationType=\"protocol\" launch=\"{escaped_uri}\"><visual><binding template=\"ToastGeneric\"><text>{safe_title}</text><text>{safe_body}</text></binding></visual></toast>"
    )
}

/// 构造默认协议激活回拉的 Windows Toast 通知 XML 负载（统一使用 `activationType="protocol"`）。
pub fn build_toast_xml(title: &str, body: &str) -> String {
    build_toast_xml_inner(title, body, None)
}

/// 构造通过深链协议激活的 Windows Toast 通知 XML 负载（`activationType="protocol"`，并对 URI 做严格 XML 转义）。
pub fn build_protocol_toast_xml(title: &str, body: &str, launch_uri: &str) -> String {
    build_toast_xml_inner(title, body, Some(launch_uri))
}

/// 返回当前用户开始菜单 `Programs` 下的默认快捷方式路径（`Linux.do Desktop.lnk`）。
pub fn default_start_menu_shortcut_path() -> Result<PathBuf> {
    #[cfg(windows)]
    {
        Ok(windows_impl::user_start_menu_programs_dir()?.join(START_MENU_SHORTCUT_FILENAME))
    }

    #[cfg(not(windows))]
    {
        Ok(crate::paths::app_data_dir().join(START_MENU_SHORTCUT_FILENAME))
    }
}

/// 读取指定 `.lnk` 快捷方式的目标路径与 AUMID 属性（不存在时返回 `Ok(None)`）。
pub fn read_start_menu_shortcut_metadata(
    shortcut_path: &Path,
) -> Result<Option<StartMenuShortcutMetadata>> {
    #[cfg(windows)]
    {
        windows_impl::read_shortcut_metadata(shortcut_path)
    }

    #[cfg(not(windows))]
    {
        let _ = shortcut_path;
        Ok(None)
    }
}

/// 按需在当前用户开始菜单维护指向 `exe_path`（默认当前可执行文件）的快捷方式。
pub fn ensure_start_menu_shortcut(exe_path: Option<&Path>) -> Result<StartMenuShortcutAction> {
    #[cfg(windows)]
    {
        let owned_exe;
        let resolved_exe = match exe_path {
            Some(path) => path,
            None => {
                owned_exe = std::env::current_exe()?;
                owned_exe.as_path()
            }
        };
        let shortcut_path = default_start_menu_shortcut_path()?;
        ensure_start_menu_shortcut_at(&shortcut_path, resolved_exe)
    }

    #[cfg(not(windows))]
    {
        let _ = exe_path;
        Ok(StartMenuShortcutAction::KeptExisting)
    }
}

/// 在指定路径按需写入或更新指向 `exe_path` 的开始菜单 `.lnk` 快捷方式（含所有权与安装版保护判定）。
pub fn ensure_start_menu_shortcut_at(
    shortcut_path: &Path,
    exe_path: &Path,
) -> Result<StartMenuShortcutAction> {
    let exe_str = exe_path.to_string_lossy();
    let trimmed = exe_str.trim();
    if trimmed.is_empty() || trimmed.chars().any(|c| c.is_control()) {
        bail!("可执行文件路径非法，拒绝创建开始菜单快捷方式");
    }

    #[cfg(windows)]
    {
        windows_impl::ensure_shortcut_at(shortcut_path, exe_path)
    }

    #[cfg(not(windows))]
    {
        let _ = (shortcut_path, exe_path);
        Ok(StartMenuShortcutAction::KeptExisting)
    }
}

/// 为当前进程显式绑定 Application User Model ID，并在实际运行环境按需初始化 AUMID 注册与开始菜单快捷方式。
pub fn init_process_app_user_model_id() -> Result<()> {
    #[cfg(windows)]
    {
        windows_impl::set_process_aumid_impl()?;
        #[cfg(not(test))]
        {
            if let Err(err) = windows_impl::ensure_aumid_registered() {
                tracing::warn!("启动时注册 HKCU AUMID 元数据失败: {err:#}");
            }
            if let Err(err) = windows_impl::ensure_start_menu_shortcut_current() {
                tracing::warn!("启动时维护开始菜单快捷方式失败: {err:#}");
            }
        }
        Ok(())
    }

    #[cfg(not(windows))]
    {
        Ok(())
    }
}

/// 弹出一条常规前台激活的 Windows 原生桌面系统通知（推荐在后台阻塞线程调用）。
pub fn send_windows_toast(title: &str, body: &str) -> Result<()> {
    send_windows_toast_with_launch(title, body, None)
}

/// 兼容旧函数名：弹出一条 Windows 原生桌面系统通知。
pub fn show_windows_toast(title: &str, body: &str) -> Result<()> {
    send_windows_toast(title, body)
}

/// 弹出一条 Windows 原生桌面系统通知；若提供 `launch_uri`，将校验其合法性并以协议激活方式绑定点击跳转目标。
///
/// 应在后台阻塞线程（例如 `spawn_blocking`）中调用，避免与 UI STA 线程模型的 COM/WinRT 状态冲突。
pub fn send_windows_toast_with_launch(
    title: &str,
    body: &str,
    launch_uri: Option<&str>,
) -> Result<()> {
    let validated_launch = match launch_uri {
        Some(raw) => {
            let trimmed = raw.trim();
            if trimmed.is_empty() {
                bail!("Toast 协议跳转 URI 不能为空");
            }
            let _ = crate::deeplink::parse_deeplink_command(trimmed)?;
            Some(trimmed)
        }
        None => None,
    };

    #[cfg(windows)]
    {
        windows_impl::show_toast_impl(title, body, validated_launch)
    }

    #[cfg(not(windows))]
    {
        let _ = (title, body, validated_launch);
        Ok(())
    }
}

#[cfg(windows)]
mod windows_impl {
    use std::{
        path::{Path, PathBuf},
        sync::{
            Mutex,
            atomic::{AtomicBool, Ordering},
        },
    };

    use anyhow::{Result, anyhow};
    use windows::Data::Xml::Dom::XmlDocument;
    use windows::UI::Notifications::{ToastNotification, ToastNotificationManager};
    use windows::Win32::Foundation::{ERROR_SUCCESS, S_FALSE, S_OK};
    use windows::Win32::Storage::EnhancedStorage::{
        PKEY_AppUserModel_ID, PKEY_AppUserModel_ToastActivatorCLSID,
    };
    use windows::Win32::Storage::FileSystem::WIN32_FIND_DATAW;
    use windows::Win32::System::Com::StructuredStorage::{PROPVARIANT, PropVariantClear};
    use windows::Win32::System::Com::{
        CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx,
        CoTaskMemAlloc, CoTaskMemFree, CoUninitialize, IPersistFile, STGM_READ, STGM_READWRITE,
    };
    use windows::Win32::System::Registry::{
        HKEY, HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, KEY_READ, KEY_WRITE, REG_DWORD,
        REG_OPTION_NON_VOLATILE, REG_SZ, RegCloseKey, RegCreateKeyExW, RegOpenKeyExW,
        RegQueryValueExW, RegSetValueExW,
    };
    use windows::Win32::System::Variant::{VT_CLSID, VT_EMPTY, VT_LPWSTR};
    use windows::Win32::System::WinRT::{RO_INIT_MULTITHREADED, RoInitialize, RoUninitialize};
    use windows::Win32::UI::Shell::PropertiesSystem::IPropertyStore;
    use windows::Win32::UI::Shell::{
        FOLDERID_Programs, IShellLinkW, KNOWN_FOLDER_FLAG, SHGetKnownFolderPath,
        SetCurrentProcessExplicitAppUserModelID, ShellLink,
    };
    use windows_core::{GUID, HRESULT, HSTRING, Interface, PCWSTR, PWSTR};

    use super::{
        APP_DISPLAY_NAME, APP_USER_MODEL_ID, StartMenuShortcutAction, StartMenuShortcutDecision,
        StartMenuShortcutMetadata, build_aumid_registration_fields, build_protocol_toast_xml,
        build_toast_xml, decide_start_menu_shortcut_action, paths_equivalent,
    };

    const RPC_E_CHANGED_MODE_HR: HRESULT = HRESULT(0x80010106_u32 as i32);
    const INNO_UNINSTALL_SUBKEY: &str =
        r"Software\Microsoft\Windows\CurrentVersion\Uninstall\{8E9B3C4E-6F21-4B59-9B07-2E1A93D1C0B4}_is1";
    pub(super) const TOAST_ACTIVATOR_GUID: GUID =
        GUID::from_u128(0xD4A7C21E_9B45_4F8A_8E13_7B2C9A4F6D18);

    struct RegKeyGuard(HKEY);

    impl Drop for RegKeyGuard {
        fn drop(&mut self) {
            if !self.0.is_invalid() {
                // SAFETY: `self.0` 由 `RegCreateKeyExW`/`RegOpenKeyExW` 成功打开并由本守卫独占管理。
                unsafe {
                    let _ = RegCloseKey(self.0);
                }
            }
        }
    }

    struct WinRtInitGuard(bool);

    impl Drop for WinRtInitGuard {
        fn drop(&mut self) {
            if self.0 {
                // SAFETY: 仅当本次调用 `RoInitialize` 成功返回时配对调用 `RoUninitialize`。
                unsafe {
                    RoUninitialize();
                }
            }
        }
    }

    struct ComInitGuard(bool);

    impl ComInitGuard {
        fn init() -> Result<Self> {
            // SAFETY: 传入 `None` 与标准 STA 标志初始化当前线程 COM 套间；
            // `S_OK`/`S_FALSE` 均递增引用计数须配对释放，`RPC_E_CHANGED_MODE` 表示已处于兼容套间且不可释放。
            let hr = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
            if hr == S_OK || hr == S_FALSE {
                Ok(Self(true))
            } else if hr == RPC_E_CHANGED_MODE_HR {
                Ok(Self(false))
            } else {
                Err(anyhow!("初始化 Windows COM 套间失败: {hr:?}"))
            }
        }
    }

    impl Drop for ComInitGuard {
        fn drop(&mut self) {
            if self.0 {
                // SAFETY: 仅在 `CoInitializeEx` 返回 `S_OK`/`S_FALSE` 时配对调用。
                unsafe {
                    CoUninitialize();
                }
            }
        }
    }

    struct OwnedPropVariant(PROPVARIANT);

    impl OwnedPropVariant {
        fn from_str(value: &str) -> Result<Self> {
            let wide = to_wide_null(value);
            let byte_len = wide
                .len()
                .checked_mul(std::mem::size_of::<u16>())
                .ok_or_else(|| anyhow!("PROPVARIANT 字符串长度溢出"))?;
            // SAFETY: 申请与 `wide` 字节长度匹配的 COM 任务堆内存，后续交由 `PropVariantClear` 释放。
            let ptr = unsafe { CoTaskMemAlloc(byte_len) } as *mut u16;
            if ptr.is_null() {
                return Err(anyhow!("分配 COM 字符串内存失败"));
            }
            // SAFETY: `ptr` 与 `wide` 不重叠且具有足够容量的 u16 元素。
            unsafe {
                std::ptr::copy_nonoverlapping(wide.as_ptr(), ptr, wide.len());
            }
            let mut prop = PROPVARIANT::default();
            // SAFETY: 初始化零填 `PROPVARIANT` 为 `VT_LPWSTR` 并接管 COM 堆缓冲区。
            unsafe {
                let inner = &mut *prop.Anonymous.Anonymous;
                inner.vt = VT_LPWSTR;
                inner.Anonymous.pwszVal = PWSTR(ptr);
            }
            Ok(Self(prop))
        }

        fn from_guid(guid: &GUID) -> Result<Self> {
            let byte_len = std::mem::size_of::<GUID>();
            // SAFETY: 申请与 `GUID` 尺寸匹配的 COM 任务堆内存，后续交由 `PropVariantClear` 调用 `CoTaskMemFree` 释放。
            let ptr = unsafe { CoTaskMemAlloc(byte_len) } as *mut GUID;
            if ptr.is_null() {
                return Err(anyhow!("分配 COM GUID 内存失败"));
            }
            // SAFETY: `ptr` 对齐且可写 1 个 `GUID` 值。
            unsafe {
                std::ptr::write(ptr, *guid);
            }
            let mut prop = PROPVARIANT::default();
            // SAFETY: 初始化零填 `PROPVARIANT` 为 `VT_CLSID` 并接管 COM 堆缓冲区。
            unsafe {
                let inner = &mut *prop.Anonymous.Anonymous;
                inner.vt = VT_CLSID;
                inner.Anonymous.puuid = ptr;
            }
            Ok(Self(prop))
        }
    }

    impl Drop for OwnedPropVariant {
        fn drop(&mut self) {
            // SAFETY: 释放由 `OwnedPropVariant` 或 `IPropertyStore::GetValue` 持有的有效 `PROPVARIANT`。
            unsafe {
                let _ = PropVariantClear(&mut self.0);
            }
        }
    }

    fn to_wide_null(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }

    pub(super) fn user_start_menu_programs_dir() -> Result<PathBuf> {
        // SAFETY: 使用标准 `FOLDERID_Programs` 获取当前用户开始菜单 Programs 目录。
        let pwstr = unsafe { SHGetKnownFolderPath(&FOLDERID_Programs, KNOWN_FOLDER_FLAG(0), None) }
            .map_err(|e| anyhow!("获取当前用户开始菜单目录失败: {e}"))?;
        struct CoTaskPwstrGuard(PWSTR);
        impl Drop for CoTaskPwstrGuard {
            fn drop(&mut self) {
                if !self.0.is_null() {
                    // SAFETY: 释放 `SHGetKnownFolderPath` 返回的 COM 字符串内存。
                    unsafe {
                        CoTaskMemFree(Some(self.0.as_ptr().cast()));
                    }
                }
            }
        }
        let _guard = CoTaskPwstrGuard(pwstr);
        // SAFETY: `pwstr` 为 `SHGetKnownFolderPath` 返回的以 NUL 结尾宽字符串。
        let path_str = unsafe { pwstr.to_string() }
            .map_err(|e| anyhow!("解码开始菜单目录路径失败: {e}"))?;
        Ok(PathBuf::from(path_str))
    }

    fn read_reg_sz(root: HKEY, subkey: &str, value_name: &str) -> Option<String> {
        let subkey_w = to_wide_null(subkey);
        let mut hkey = HKEY::default();
        // SAFETY: 查询已知只读注册表项，失败则返回 `None`。
        let open_err = unsafe {
            RegOpenKeyExW(
                root,
                PCWSTR(subkey_w.as_ptr()),
                Some(0),
                KEY_READ,
                &mut hkey,
            )
        };
        if open_err != ERROR_SUCCESS {
            return None;
        }
        let _guard = RegKeyGuard(hkey);

        let name_w = to_wide_null(value_name);
        let mut reg_type = REG_SZ;
        let mut byte_len = 0u32;
        // SAFETY: 第一次查询所需缓冲区字节长度。
        let size_err = unsafe {
            RegQueryValueExW(
                hkey,
                PCWSTR(name_w.as_ptr()),
                None,
                Some(&mut reg_type),
                None,
                Some(&mut byte_len),
            )
        };
        if size_err != ERROR_SUCCESS || reg_type != REG_SZ || byte_len == 0 {
            return None;
        }

        let u16_len = (byte_len as usize).div_ceil(std::mem::size_of::<u16>());
        let mut buf = vec![0u16; u16_len];
        // SAFETY: 按查询到的字节长度读取注册表宽字符串值。
        let read_err = unsafe {
            RegQueryValueExW(
                hkey,
                PCWSTR(name_w.as_ptr()),
                None,
                Some(&mut reg_type),
                Some(buf.as_mut_ptr().cast::<u8>()),
                Some(&mut byte_len),
            )
        };
        if read_err != ERROR_SUCCESS {
            return None;
        }
        let nul_pos = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
        let text = String::from_utf16_lossy(&buf[..nul_pos]).trim().to_string();
        if text.is_empty() { None } else { Some(text) }
    }

    fn is_installed_app_exe(exe_path: &Path) -> bool {
        let Some(parent) = exe_path.parent() else {
            return false;
        };
        if parent.join("unins000.exe").is_file() || parent.join("unins001.exe").is_file() {
            return true;
        }

        for root in [HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE] {
            if let Some(install_dir) = read_reg_sz(root, INNO_UNINSTALL_SUBKEY, "InstallLocation")
                && paths_equivalent(parent, Path::new(&install_dir))
            {
                return true;
            }
        }
        false
    }

    pub(super) fn read_shortcut_metadata(
        shortcut_path: &Path,
    ) -> Result<Option<StartMenuShortcutMetadata>> {
        if !shortcut_path.exists() {
            return Ok(None);
        }
        let _com = ComInitGuard::init()?;

        // SAFETY: `ShellLink` 为标准 Windows 外壳 COM 类；当前线程已初始化 COM。
        let shell_link: IShellLinkW =
            unsafe { CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER) }
                .map_err(|e| anyhow!("创建 ShellLink COM 实例失败: {e}"))?;
        let persist: IPersistFile = shell_link
            .cast()
            .map_err(|e| anyhow!("获取 IPersistFile 接口失败: {e}"))?;
        let lnk_w = to_wide_null(&shortcut_path.to_string_lossy());
        // SAFETY: 传入有效 NUL 结尾路径以只读模式加载 `.lnk` 文件。
        unsafe { persist.Load(PCWSTR(lnk_w.as_ptr()), STGM_READ) }
            .map_err(|e| anyhow!("加载开始菜单快捷方式失败: {e}"))?;

        let mut target_buf = vec![0u16; 4096];
        let mut find_data = WIN32_FIND_DATAW::default();
        // SAFETY: 缓冲区与 `WIN32_FIND_DATAW` 均有效且可写。
        unsafe { shell_link.GetPath(&mut target_buf, &mut find_data, 0) }
            .map_err(|e| anyhow!("读取快捷方式目标路径失败: {e}"))?;
        let nul_pos = target_buf
            .iter()
            .position(|&c| c == 0)
            .unwrap_or(target_buf.len());
        let target_str = String::from_utf16_lossy(&target_buf[..nul_pos])
            .trim()
            .to_string();
        let target_path = if target_str.is_empty() {
            None
        } else {
            Some(PathBuf::from(target_str))
        };

        let prop_store: IPropertyStore = shell_link
            .cast()
            .map_err(|e| anyhow!("获取快捷方式 IPropertyStore 接口失败: {e}"))?;

        // SAFETY: 读取 `PKEY_AppUserModel_ID`，返回值交由 `OwnedPropVariant` 守卫释放。
        let aumid_prop = OwnedPropVariant(
            unsafe { prop_store.GetValue(&PKEY_AppUserModel_ID) }
                .map_err(|e| anyhow!("读取快捷方式 AUMID 属性失败: {e}"))?,
        );
        // SAFETY: 仅读取已通过 `GetValue` 初始化的 `PROPVARIANT` 标签与字符串指针。
        let app_user_model_id = unsafe {
            let inner = &*aumid_prop.0.Anonymous.Anonymous;
            if inner.vt == VT_LPWSTR && !inner.Anonymous.pwszVal.is_null() {
                inner
                    .Anonymous
                    .pwszVal
                    .to_string()
                    .ok()
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty())
            } else {
                None
            }
        };

        // SAFETY: 读取 `PKEY_AppUserModel_ToastActivatorCLSID` 核验 stub CLSID。
        let clsid_prop = OwnedPropVariant(
            unsafe { prop_store.GetValue(&PKEY_AppUserModel_ToastActivatorCLSID) }
                .map_err(|e| anyhow!("读取快捷方式 ToastActivatorCLSID 属性失败: {e}"))?,
        );
        // SAFETY: 仅在 `vt == VT_CLSID` 且 `puuid` 非空时解引用 `GUID`，避免非预期变体类型导致未定义读取。
        let toast_activator_clsid = unsafe {
            let inner = &*clsid_prop.0.Anonymous.Anonymous;
            if inner.vt == VT_EMPTY {
                None
            } else if inner.vt == VT_CLSID && !inner.Anonymous.puuid.is_null() {
                let guid = *inner.Anonymous.puuid;
                Some(format!("{{{guid:?}}}"))
            } else {
                Some(format!("<invalid-vt:{}>", inner.vt.0))
            }
        };

        Ok(Some(StartMenuShortcutMetadata {
            target_path,
            app_user_model_id,
            toast_activator_clsid,
        }))
    }

    fn set_shortcut_aumid_and_clsid(shell_link: &IShellLinkW) -> Result<()> {
        let prop_store: IPropertyStore = shell_link
            .cast()
            .map_err(|e| anyhow!("获取快捷方式 IPropertyStore 接口失败: {e}"))?;
        let aumid_prop = OwnedPropVariant::from_str(APP_USER_MODEL_ID)?;
        let clsid_prop = OwnedPropVariant::from_guid(&TOAST_ACTIVATOR_GUID)?;
        // SAFETY: 写入合法 `System.AppUserModel.ID` 与固定 stub `System.AppUserModel.ToastActivatorCLSID` 并提交属性存储。
        unsafe {
            prop_store
                .SetValue(&PKEY_AppUserModel_ID, &aumid_prop.0)
                .map_err(|e| anyhow!("写入快捷方式 AUMID 属性失败: {e}"))?;
            prop_store
                .SetValue(&PKEY_AppUserModel_ToastActivatorCLSID, &clsid_prop.0)
                .map_err(|e| anyhow!("写入快捷方式 ToastActivatorCLSID 属性失败: {e}"))?;
            prop_store
                .Commit()
                .map_err(|e| anyhow!("提交快捷方式属性存储失败: {e}"))?;
        }
        Ok(())
    }

    fn write_shortcut_at(shortcut_path: &Path, exe_path: &Path) -> Result<()> {
        if let Some(parent) = shortcut_path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let _com = ComInitGuard::init()?;

        // SAFETY: `ShellLink` 为标准 Windows 外壳 COM 类；当前线程已初始化 COM。
        let shell_link: IShellLinkW =
            unsafe { CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER) }
                .map_err(|e| anyhow!("创建 ShellLink COM 实例失败: {e}"))?;

        let exe_w = to_wide_null(&exe_path.to_string_lossy());
        let desc_w = to_wide_null(APP_DISPLAY_NAME);
        // SAFETY: 写入 `.lnk` 目标路径、图标位置与描述。
        unsafe {
            shell_link
                .SetPath(PCWSTR(exe_w.as_ptr()))
                .map_err(|e| anyhow!("设置快捷方式目标路径失败: {e}"))?;
            shell_link
                .SetIconLocation(PCWSTR(exe_w.as_ptr()), 0)
                .map_err(|e| anyhow!("设置快捷方式图标路径失败: {e}"))?;
            shell_link
                .SetDescription(PCWSTR(desc_w.as_ptr()))
                .map_err(|e| anyhow!("设置快捷方式描述失败: {e}"))?;
            if let Some(work_dir) = exe_path.parent() {
                let dir_w = to_wide_null(&work_dir.to_string_lossy());
                shell_link
                    .SetWorkingDirectory(PCWSTR(dir_w.as_ptr()))
                    .map_err(|e| anyhow!("设置快捷方式工作目录失败: {e}"))?;
            }
        }

        set_shortcut_aumid_and_clsid(&shell_link)?;

        let persist: IPersistFile = shell_link
            .cast()
            .map_err(|e| anyhow!("获取 IPersistFile 接口失败: {e}"))?;
        let lnk_w = to_wide_null(&shortcut_path.to_string_lossy());
        // SAFETY: 将 `.lnk` 原子保存至目标路径。
        unsafe { persist.Save(PCWSTR(lnk_w.as_ptr()), true) }
            .map_err(|e| anyhow!("保存开始菜单快捷方式失败: {e}"))?;

        Ok(())
    }

    fn repair_shortcut_properties_in_place(shortcut_path: &Path) -> Result<()> {
        let _com = ComInitGuard::init()?;

        // SAFETY: `ShellLink` 为标准 Windows 外壳 COM 类；当前线程已初始化 COM。
        let shell_link: IShellLinkW =
            unsafe { CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER) }
                .map_err(|e| anyhow!("创建 ShellLink COM 实例失败: {e}"))?;
        let persist: IPersistFile = shell_link
            .cast()
            .map_err(|e| anyhow!("获取 IPersistFile 接口失败: {e}"))?;
        let lnk_w = to_wide_null(&shortcut_path.to_string_lossy());
        // SAFETY: 以读写模式加载既有 `.lnk`，保留原有 TargetPath/图标/工作目录，仅修补属性存储。
        unsafe { persist.Load(PCWSTR(lnk_w.as_ptr()), STGM_READWRITE) }
            .map_err(|e| anyhow!("加载待修补属性的开始菜单快捷方式失败: {e}"))?;

        set_shortcut_aumid_and_clsid(&shell_link)?;

        // SAFETY: 原地保存修补后的快捷方式文件。
        unsafe { persist.Save(PCWSTR(lnk_w.as_ptr()), true) }
            .map_err(|e| anyhow!("保存原地修补后的开始菜单快捷方式失败: {e}"))?;

        Ok(())
    }

    #[cfg(test)]
    pub(super) fn write_legacy_shortcut_for_test(
        shortcut_path: &Path,
        exe_path: &Path,
        aumid: Option<&str>,
        clsid: Option<GUID>,
    ) -> Result<()> {
        if let Some(parent) = shortcut_path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let _com = ComInitGuard::init()?;
        let shell_link: IShellLinkW =
            unsafe { CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER) }
                .map_err(|e| anyhow!("创建测试 ShellLink COM 实例失败: {e}"))?;

        let exe_w = to_wide_null(&exe_path.to_string_lossy());
        let desc_w = to_wide_null(APP_DISPLAY_NAME);
        unsafe {
            shell_link.SetPath(PCWSTR(exe_w.as_ptr()))?;
            shell_link.SetIconLocation(PCWSTR(exe_w.as_ptr()), 0)?;
            shell_link.SetDescription(PCWSTR(desc_w.as_ptr()))?;
            if let Some(work_dir) = exe_path.parent() {
                let dir_w = to_wide_null(&work_dir.to_string_lossy());
                shell_link.SetWorkingDirectory(PCWSTR(dir_w.as_ptr()))?;
            }
        }

        let prop_store: IPropertyStore = shell_link.cast()?;
        if let Some(id) = aumid {
            let aumid_prop = OwnedPropVariant::from_str(id)?;
            unsafe {
                prop_store.SetValue(&PKEY_AppUserModel_ID, &aumid_prop.0)?;
            }
        }
        if let Some(guid) = clsid {
            let clsid_prop = OwnedPropVariant::from_guid(&guid)?;
            unsafe {
                prop_store.SetValue(&PKEY_AppUserModel_ToastActivatorCLSID, &clsid_prop.0)?;
            }
        }
        unsafe {
            prop_store.Commit()?;
        }

        let persist: IPersistFile = shell_link.cast()?;
        let lnk_w = to_wide_null(&shortcut_path.to_string_lossy());
        unsafe { persist.Save(PCWSTR(lnk_w.as_ptr()), true) }?;
        Ok(())
    }

    pub(super) fn ensure_shortcut_at(
        shortcut_path: &Path,
        exe_path: &Path,
    ) -> Result<StartMenuShortcutAction> {
        let _coord_guard = crate::deeplink::acquire_registry_coord_guard()?;
        ensure_shortcut_at_locked(shortcut_path, exe_path)
    }

    #[cfg(test)]
    pub(super) fn ensure_shortcut_at_with_coord_for_test(
        shortcut_path: &Path,
        exe_path: &Path,
        lock_path: &Path,
        timeout_ms: u32,
    ) -> Result<StartMenuShortcutAction> {
        let _coord_guard =
            crate::deeplink::acquire_registry_coord_guard_with(lock_path, timeout_ms)?;
        ensure_shortcut_at_locked(shortcut_path, exe_path)
    }

    fn ensure_shortcut_at_locked(
        shortcut_path: &Path,
        exe_path: &Path,
    ) -> Result<StartMenuShortcutAction> {
        let existing = read_shortcut_metadata(shortcut_path).ok().flatten();
        let existing_target_exists = existing
            .as_ref()
            .and_then(|m| m.target_path.as_deref())
            .is_some_and(Path::is_file);
        let existing_target_is_installed = existing
            .as_ref()
            .and_then(|m| m.target_path.as_deref())
            .filter(|_| existing_target_exists)
            .is_some_and(is_installed_app_exe);
        let current_exe_is_installed = is_installed_app_exe(exe_path);

        let decision = decide_start_menu_shortcut_action(
            existing.as_ref(),
            exe_path,
            existing_target_exists,
            existing_target_is_installed,
            current_exe_is_installed,
        );

        match decision {
            StartMenuShortcutDecision::Create => {
                write_shortcut_at(shortcut_path, exe_path)?;
                Ok(StartMenuShortcutAction::Created)
            }
            StartMenuShortcutDecision::Update => {
                write_shortcut_at(shortcut_path, exe_path)?;
                Ok(StartMenuShortcutAction::Updated)
            }
            StartMenuShortcutDecision::UpdatePropertiesInPlace => {
                repair_shortcut_properties_in_place(shortcut_path)?;
                Ok(StartMenuShortcutAction::Updated)
            }
            StartMenuShortcutDecision::KeepExisting => Ok(StartMenuShortcutAction::KeptExisting),
        }
    }

    #[cfg(not(test))]
    pub(super) fn ensure_start_menu_shortcut_current() -> Result<StartMenuShortcutAction> {
        let exe_path = std::env::current_exe()?;
        let shortcut_path =
            user_start_menu_programs_dir()?.join(super::START_MENU_SHORTCUT_FILENAME);
        ensure_shortcut_at(&shortcut_path, &exe_path)
    }

    fn set_reg_sz(key: HKEY, name: &str, value: &str) -> std::result::Result<(), String> {
        let name_w = to_wide_null(name);
        let value_w = to_wide_null(value);
        // SAFETY: 连续 u16 缓冲区按字节长度安全切片，用于写入 REG_SZ 注册表值。
        let value_bytes = unsafe {
            std::slice::from_raw_parts(
                value_w.as_ptr().cast::<u8>(),
                value_w.len() * std::mem::size_of::<u16>(),
            )
        };
        // SAFETY: `key` 与宽字符串缓冲区在本作用域内保持有效。
        let set_err = unsafe {
            RegSetValueExW(
                key,
                PCWSTR(name_w.as_ptr()),
                Some(0),
                REG_SZ,
                Some(value_bytes),
            )
        };
        if set_err != ERROR_SUCCESS {
            return Err(format!("写入 AUMID {name} 失败: {:?}", set_err));
        }
        Ok(())
    }

    fn set_reg_dword(key: HKEY, name: &str, value: u32) -> std::result::Result<(), String> {
        let name_w = to_wide_null(name);
        let bytes = value.to_le_bytes();
        // SAFETY: `key` 与 4 字节 DWORD 缓冲区在本作用域内保持有效。
        let set_err = unsafe {
            RegSetValueExW(
                key,
                PCWSTR(name_w.as_ptr()),
                Some(0),
                REG_DWORD,
                Some(&bytes),
            )
        };
        if set_err != ERROR_SUCCESS {
            return Err(format!("写入 AUMID {name} 失败: {:?}", set_err));
        }
        Ok(())
    }

    pub(super) fn set_process_aumid_impl() -> Result<()> {
        let aumid_w = to_wide_null(APP_USER_MODEL_ID);
        // SAFETY: 传入有效以 NUL 结尾的宽字符串指针。
        unsafe { SetCurrentProcessExplicitAppUserModelID(PCWSTR(aumid_w.as_ptr())) }
            .map_err(|e| anyhow!("设置进程显式 AUMID 失败: {e}"))?;
        Ok(())
    }

    pub(super) fn ensure_aumid_registered() -> Result<()> {
        static REGISTERED: AtomicBool = AtomicBool::new(false);
        static INIT_LOCK: Mutex<()> = Mutex::new(());

        if REGISTERED.load(Ordering::Acquire) {
            return Ok(());
        }

        let _process_guard = INIT_LOCK
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if REGISTERED.load(Ordering::Acquire) {
            return Ok(());
        }

        let _coord_guard = crate::deeplink::acquire_registry_coord_guard()?;
        let exe_path = std::env::current_exe().ok();
        let fields = build_aumid_registration_fields(exe_path.as_deref());
        let subkey = to_wide_null(&fields.subkey);
        let mut key = HKEY::default();
        // SAFETY: 传入有效以 NUL 结尾的宽字符串指针和有效 `HKEY` 输出指针。
        let open_err = unsafe {
            RegCreateKeyExW(
                HKEY_CURRENT_USER,
                PCWSTR(subkey.as_ptr()),
                Some(0),
                PCWSTR::null(),
                REG_OPTION_NON_VOLATILE,
                KEY_WRITE,
                None,
                &mut key,
                None,
            )
        };
        if open_err != ERROR_SUCCESS {
            return Err(anyhow!("注册 AUMID 注册表键失败: {:?}", open_err));
        }
        let _guard = RegKeyGuard(key);

        set_reg_sz(key, "DisplayName", fields.display_name)
            .map_err(|e| anyhow!("{e}"))?;
        if let Some(icon_uri) = fields.icon_uri.as_deref() {
            set_reg_sz(key, "IconUri", icon_uri).map_err(|e| anyhow!("{e}"))?;
        }
        let _ = set_reg_dword(key, "ShowInSettings", fields.show_in_settings);

        REGISTERED.store(true, Ordering::Release);
        Ok(())
    }

    fn ensure_protocols_registered_for_portable() -> Result<()> {
        static PROTOCOLS_REGISTERED: AtomicBool = AtomicBool::new(false);
        static INIT_LOCK: Mutex<()> = Mutex::new(());

        if PROTOCOLS_REGISTERED.load(Ordering::Acquire) {
            return Ok(());
        }

        let _process_guard = INIT_LOCK
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if PROTOCOLS_REGISTERED.load(Ordering::Acquire) {
            return Ok(());
        }

        let exe_path = std::env::current_exe()?;
        crate::deeplink::register_hkcu_protocol(&exe_path)?;
        PROTOCOLS_REGISTERED.store(true, Ordering::Release);
        Ok(())
    }

    pub(super) fn show_toast_impl(
        title: &str,
        body: &str,
        launch_uri: Option<&str>,
    ) -> Result<()> {
        ensure_aumid_registered()?;
        #[cfg(not(test))]
        if let Err(err) = ensure_start_menu_shortcut_current() {
            tracing::warn!("推送 Toast 前维护开始菜单快捷方式失败: {err:#}");
        }
        // 所有 Toast 统一采用协议激活（含无具体目标时的默认回拉协议），确保动作中心延迟点击可用
        if let Err(err) = ensure_protocols_registered_for_portable() {
            tracing::warn!("推送 Toast 前注册 HKCU 协议失败: {err:#}");
        }

        let initialized_here = match unsafe { RoInitialize(RO_INIT_MULTITHREADED) } {
            Ok(()) => true,
            Err(err) if err.code() == RPC_E_CHANGED_MODE_HR => false,
            Err(err) => return Err(anyhow!("初始化 WinRT 运行时失败: {err}")),
        };
        let _rt_guard = WinRtInitGuard(initialized_here);

        let xml = match launch_uri {
            Some(uri) => build_protocol_toast_xml(title, body, uri),
            None => build_toast_xml(title, body),
        };
        let doc = XmlDocument::new().map_err(|e| anyhow!("创建 XmlDocument 失败: {e}"))?;
        doc.LoadXml(&HSTRING::from(xml))
            .map_err(|e| anyhow!("加载 Toast XML 失败: {e}"))?;

        let toast = ToastNotification::CreateToastNotification(&doc)
            .map_err(|e| anyhow!("创建 ToastNotification 失败: {e}"))?;
        let notifier =
            ToastNotificationManager::CreateToastNotifierWithId(&HSTRING::from(APP_USER_MODEL_ID))
                .map_err(|e| anyhow!("创建 ToastNotifier 失败: {e}"))?;
        notifier
            .Show(&toast)
            .map_err(|e| anyhow!("显示 Windows Toast 通知失败: {e}"))?;

        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use crate::{ForumSite, deeplink::build_notification_deeplink};

    use super::{
        APP_DISPLAY_NAME, APP_USER_MODEL_ID, DEFAULT_TOAST_LAUNCH_URI,
        StartMenuShortcutAction, StartMenuShortcutDecision, StartMenuShortcutMetadata,
        TOAST_ACTIVATOR_CLSID, aumid_registry_subkey, build_aumid_registration_fields,
        build_protocol_toast_xml, build_toast_xml, decide_start_menu_shortcut_action,
        ensure_start_menu_shortcut_at, escape_xml_text, is_expected_toast_activator_clsid,
        read_start_menu_shortcut_metadata, send_windows_toast_with_launch,
    };

    #[test]
    fn escape_xml_special_chars() {
        let raw = "A & B <tag attr=\"1\" alt='2'>\u{0000}\u{0007}";
        assert_eq!(
            escape_xml_text(raw),
            "A &amp; B &lt;tag attr=&quot;1&quot; alt=&apos;2&apos;&gt;"
        );
    }

    #[test]
    fn build_toast_xml_handles_empty_title_uses_protocol_fallback_and_escapes_body() {
        let xml = build_toast_xml("   ", "收到来自 <user> & \"bot\" 的回复");
        assert!(xml.contains("<text>Linux.do Desktop</text>"));
        assert!(xml.contains("收到来自 &lt;user&gt; &amp; &quot;bot&quot; 的回复"));
        assert!(xml.starts_with(&format!(
            "<toast activationType=\"protocol\" launch=\"{DEFAULT_TOAST_LAUNCH_URI}\">"
        )));
        assert!(xml.ends_with("</toast>"));
    }

    #[test]
    fn build_protocol_toast_xml_escapes_launch_uri_and_content() {
        let deeplink =
            build_notification_deeplink(ForumSite::LinuxDo, Some(1024), Some(5), Some(888), Some(9))
                .unwrap();
        let xml = build_protocol_toast_xml("新回复提醒", "包含 & < > 符号", &deeplink);
        assert!(xml.starts_with(
            "<toast activationType=\"protocol\" launch=\"linuxdo-desktop://open?site=linuxdo&amp;topic_id=1024&amp;post_number=5&amp;notification_id=888&amp;account_user_id=9\">"
        ));
        assert!(xml.contains("<text>新回复提醒</text>"));
        assert!(xml.contains("<text>包含 &amp; &lt; &gt; 符号</text>"));
        assert!(xml.ends_with("</toast>"));

        // 引号与控制字符必须被安全转义或剥离
        let tricky = "linuxdo-desktop://open?site=linuxdo&\"evil\"='<x>\0\n'";
        let tricky_xml = build_protocol_toast_xml("T", "B", tricky);
        assert!(!tricky_xml.contains('\0'));
        assert!(!tricky_xml.contains('\n'));
        assert!(tricky_xml.contains("&quot;evil&quot;=&apos;&lt;x&gt;&apos;"));

        // 空 launch_uri 回退到默认协议激活回拉，防止产生无 CLSID 的 foreground 通知
        let fallback_xml = build_protocol_toast_xml("标题", "正文", "   ");
        assert!(fallback_xml.starts_with(&format!(
            "<toast activationType=\"protocol\" launch=\"{DEFAULT_TOAST_LAUNCH_URI}\">"
        )));
    }

    #[test]
    fn start_menu_shortcut_ownership_decision_matrix() {
        let portable_exe = Path::new(r"D:\Portable\LinuxDo\linuxdo-desktop.exe");
        let other_portable_exe = Path::new(r"D:\Portable2\LinuxDo\linuxdo-desktop.exe");
        let installed_exe =
            Path::new(r"C:\Users\alice\AppData\Local\Programs\Linux.do Desktop\linuxdo-desktop.exe");

        // 1. 不存在 -> 新建
        assert_eq!(
            decide_start_menu_shortcut_action(None, portable_exe, false, false, false),
            StartMenuShortcutDecision::Create
        );

        // 2. 缺失或错误的 AUMID -> 更新
        let bad_aumid = StartMenuShortcutMetadata {
            target_path: Some(portable_exe.to_path_buf()),
            app_user_model_id: Some("Other.App".to_string()),
            toast_activator_clsid: Some(TOAST_ACTIVATOR_CLSID.to_string()),
        };
        assert_eq!(
            decide_start_menu_shortcut_action(Some(&bad_aumid), portable_exe, true, false, false),
            StartMenuShortcutDecision::Update
        );

        // 3. 缺失或错误的 ToastActivatorCLSID -> 补全/更新为固定 stub CLSID
        let missing_clsid = StartMenuShortcutMetadata {
            target_path: Some(portable_exe.to_path_buf()),
            app_user_model_id: Some(APP_USER_MODEL_ID.to_string()),
            toast_activator_clsid: None,
        };
        assert_eq!(
            decide_start_menu_shortcut_action(Some(&missing_clsid), portable_exe, true, false, false),
            StartMenuShortcutDecision::Update
        );
        let wrong_clsid = StartMenuShortcutMetadata {
            target_path: Some(portable_exe.to_path_buf()),
            app_user_model_id: Some(APP_USER_MODEL_ID.to_string()),
            toast_activator_clsid: Some("{00000000-0000-0000-0000-000000000000}".to_string()),
        };
        assert_eq!(
            decide_start_menu_shortcut_action(Some(&wrong_clsid), portable_exe, true, false, false),
            StartMenuShortcutDecision::Update
        );

        // 4. 快捷方式指向有效安装版且 AUMID 与 stub CLSID 均合规：便携版不争抢，安装版同路径也保持
        let installed_meta = StartMenuShortcutMetadata {
            target_path: Some(installed_exe.to_path_buf()),
            app_user_model_id: Some(APP_USER_MODEL_ID.to_string()),
            toast_activator_clsid: Some(TOAST_ACTIVATOR_CLSID.to_string()),
        };
        assert_eq!(
            decide_start_menu_shortcut_action(
                Some(&installed_meta),
                portable_exe,
                true,
                true,
                false
            ),
            StartMenuShortcutDecision::KeepExisting
        );
        assert_eq!(
            decide_start_menu_shortcut_action(
                Some(&installed_meta),
                installed_exe,
                true,
                true,
                true
            ),
            StartMenuShortcutDecision::KeepExisting
        );

        // 5. 原安装版已被删（失效断链）-> 便携版必须接管修复
        assert_eq!(
            decide_start_menu_shortcut_action(
                Some(&installed_meta),
                portable_exe,
                false,
                false,
                false
            ),
            StartMenuShortcutDecision::Update
        );

        // 6. 旧便携版换到新便携版目录 -> 更新指向新便携版
        let old_portable_meta = StartMenuShortcutMetadata {
            target_path: Some(other_portable_exe.to_path_buf()),
            app_user_model_id: Some(APP_USER_MODEL_ID.to_string()),
            toast_activator_clsid: Some(TOAST_ACTIVATOR_CLSID.to_string()),
        };
        assert_eq!(
            decide_start_menu_shortcut_action(
                Some(&old_portable_meta),
                portable_exe,
                true,
                false,
                false
            ),
            StartMenuShortcutDecision::Update
        );

        // 7. 有效安装版 .lnk 缺或不匹配 ToastActivatorCLSID/AUMID，当前运行便携版 -> 必须原地修补属性而不覆盖目标
        let installed_missing_clsid = StartMenuShortcutMetadata {
            target_path: Some(installed_exe.to_path_buf()),
            app_user_model_id: Some(APP_USER_MODEL_ID.to_string()),
            toast_activator_clsid: None,
        };
        assert_eq!(
            decide_start_menu_shortcut_action(
                Some(&installed_missing_clsid),
                portable_exe,
                true,
                true,
                false
            ),
            StartMenuShortcutDecision::UpdatePropertiesInPlace
        );

        let installed_wrong_clsid = StartMenuShortcutMetadata {
            target_path: Some(installed_exe.to_path_buf()),
            app_user_model_id: Some(APP_USER_MODEL_ID.to_string()),
            toast_activator_clsid: Some("{11111111-1111-1111-1111-111111111111}".to_string()),
        };
        assert_eq!(
            decide_start_menu_shortcut_action(
                Some(&installed_wrong_clsid),
                portable_exe,
                true,
                true,
                false
            ),
            StartMenuShortcutDecision::UpdatePropertiesInPlace
        );

        // 若安装版自身升级或同目录修复缺 CLSID，则走 Update（目标仍为安装版）
        assert_eq!(
            decide_start_menu_shortcut_action(
                Some(&installed_missing_clsid),
                installed_exe,
                true,
                true,
                true
            ),
            StartMenuShortcutDecision::Update
        );

        // 若旧安装版已失效断链且缺 CLSID，便携版接管修复为自身
        assert_eq!(
            decide_start_menu_shortcut_action(
                Some(&installed_missing_clsid),
                portable_exe,
                false,
                false,
                false
            ),
            StartMenuShortcutDecision::Update
        );
    }

    #[cfg(windows)]
    #[test]
    fn windows_portable_repairs_clsid_in_place_without_overwriting_installed_target() {
        let base_dir =
            crate::paths::app_data_dir().join(format!("test-lnk-inplace-{}", uuid::Uuid::new_v4()));
        let lnk_path = base_dir.join("Programs").join("Linux.do Desktop.lnk");
        let installed_dir = base_dir.join("InstalledApp");
        let portable_dir = base_dir.join("PortableApp");
        std::fs::create_dir_all(&installed_dir).unwrap();
        std::fs::create_dir_all(&portable_dir).unwrap();

        let installed_exe = installed_dir.join("linuxdo-desktop.exe");
        let uninstaller = installed_dir.join("unins000.exe");
        let portable_exe = portable_dir.join("linuxdo-desktop.exe");
        std::fs::write(&installed_exe, b"stub-installed").unwrap();
        std::fs::write(&uninstaller, b"stub-unins").unwrap();
        std::fs::write(&portable_exe, b"stub-portable").unwrap();

        // 1. 构造只带 AUMID、缺少 ToastActivatorCLSID 的旧安装版快捷方式
        super::windows_impl::write_legacy_shortcut_for_test(
            &lnk_path,
            &installed_exe,
            Some(APP_USER_MODEL_ID),
            None,
        )
        .expect("写入旧版安装快捷方式不应失败");

        let before = read_start_menu_shortcut_metadata(&lnk_path).unwrap().unwrap();
        assert!(before.toast_activator_clsid.is_none());
        assert!(
            before
                .target_path
                .as_deref()
                .is_some_and(|p| super::paths_equivalent(p, &installed_exe))
        );

        // 2. 便携版运行并检查快捷方式：必须原地补写 CLSID 并保留安装版 TargetPath
        let action = ensure_start_menu_shortcut_at(&lnk_path, &portable_exe)
            .expect("便携版原地补写快捷方式 CLSID 不应失败");
        assert_eq!(action, StartMenuShortcutAction::Updated);

        let after = read_start_menu_shortcut_metadata(&lnk_path).unwrap().unwrap();
        assert_eq!(after.app_user_model_id.as_deref(), Some(APP_USER_MODEL_ID));
        assert_eq!(
            after.toast_activator_clsid.as_deref(),
            Some(TOAST_ACTIVATOR_CLSID)
        );
        assert!(
            after
                .target_path
                .as_deref()
                .is_some_and(|p| super::paths_equivalent(p, &installed_exe)),
            "便携版补写 CLSID 时严禁把有效安装版目标覆写成便携 EXE，实际目标: {:?}",
            after.target_path
        );

        // 3. 再次由便携版触发必须幂等保留
        assert_eq!(
            ensure_start_menu_shortcut_at(&lnk_path, &portable_exe).unwrap(),
            StartMenuShortcutAction::KeptExisting
        );

        // 4. 若安装版快捷方式携带错误 CLSID，便携版同样仅原地修复 CLSID 而不改动目标
        let wrong_guid = windows_core::GUID::from_u128(0x11111111_2222_3333_4444_555555555555);
        super::windows_impl::write_legacy_shortcut_for_test(
            &lnk_path,
            &installed_exe,
            Some(APP_USER_MODEL_ID),
            Some(wrong_guid),
        )
        .unwrap();
        assert_eq!(
            ensure_start_menu_shortcut_at(&lnk_path, &portable_exe).unwrap(),
            StartMenuShortcutAction::Updated
        );
        let after_fix = read_start_menu_shortcut_metadata(&lnk_path).unwrap().unwrap();
        assert_eq!(
            after_fix.toast_activator_clsid.as_deref(),
            Some(TOAST_ACTIVATOR_CLSID)
        );
        assert!(
            after_fix
                .target_path
                .as_deref()
                .is_some_and(|p| super::paths_equivalent(p, &installed_exe))
        );

        let _ = std::fs::remove_dir_all(&base_dir);
    }

    #[cfg(windows)]
    #[test]
    fn windows_creates_and_respects_start_menu_shortcut_ownership() {
        let parsed_guid = windows_core::GUID::try_from(
            TOAST_ACTIVATOR_CLSID
                .trim_start_matches('{')
                .trim_end_matches('}'),
        )
        .expect("固定 stub CLSID 必须是合法 GUID");
        assert_eq!(parsed_guid, super::windows_impl::TOAST_ACTIVATOR_GUID);
        assert_eq!(
            format!("{{{:?}}}", super::windows_impl::TOAST_ACTIVATOR_GUID),
            TOAST_ACTIVATOR_CLSID
        );
        assert!(is_expected_toast_activator_clsid(TOAST_ACTIVATOR_CLSID));
        assert!(is_expected_toast_activator_clsid(
            &TOAST_ACTIVATOR_CLSID.to_ascii_lowercase()
        ));
        assert!(!is_expected_toast_activator_clsid("<invalid-vt:31>"));

        let base_dir =
            crate::paths::app_data_dir().join(format!("test-lnk-{}", uuid::Uuid::new_v4()));
        let lnk_path = base_dir.join("Programs").join("Linux.do Desktop.lnk");
        let installed_dir = base_dir.join("InstalledApp");
        let portable_dir = base_dir.join("PortableApp");
        std::fs::create_dir_all(&installed_dir).unwrap();
        std::fs::create_dir_all(&portable_dir).unwrap();

        let installed_exe = installed_dir.join("linuxdo-desktop.exe");
        let uninstaller = installed_dir.join("unins000.exe");
        let portable_exe = portable_dir.join("linuxdo-desktop.exe");
        std::fs::write(&installed_exe, b"stub-installed").unwrap();
        std::fs::write(&uninstaller, b"stub-unins").unwrap();
        std::fs::write(&portable_exe, b"stub-portable").unwrap();

        // 1. 首次从安装版目录生成快捷方式，携带正确 AUMID 与固定 stub ToastActivatorCLSID
        let first_action = ensure_start_menu_shortcut_at(&lnk_path, &installed_exe)
            .expect("创建快捷方式不应失败");
        assert_eq!(first_action, StartMenuShortcutAction::Created);

        let meta = read_start_menu_shortcut_metadata(&lnk_path)
            .expect("读取快捷方式不应失败")
            .expect("快捷方式应已存在");
        assert_eq!(meta.app_user_model_id.as_deref(), Some(APP_USER_MODEL_ID));
        assert_eq!(
            meta.toast_activator_clsid.as_deref(),
            Some(TOAST_ACTIVATOR_CLSID)
        );
        assert!(
            meta.target_path
                .as_deref()
                .is_some_and(|p| super::paths_equivalent(p, &installed_exe))
        );

        // 2. 安装版再次启动幂等保留
        assert_eq!(
            ensure_start_menu_shortcut_at(&lnk_path, &installed_exe).unwrap(),
            StartMenuShortcutAction::KeptExisting
        );

        // 3. 便携版运行时若安装版仍有效且 AUMID/CLSID 合规，避免争抢覆盖
        assert_eq!(
            ensure_start_menu_shortcut_at(&lnk_path, &portable_exe).unwrap(),
            StartMenuShortcutAction::KeptExisting
        );
        let after_portable_meta = read_start_menu_shortcut_metadata(&lnk_path).unwrap().unwrap();
        assert!(
            after_portable_meta
                .target_path
                .as_deref()
                .is_some_and(|p| super::paths_equivalent(p, &installed_exe))
        );

        // 4. 模拟安装版被卸载移除后，便携版自动修复快捷方式指向自身并保持同一 stub CLSID
        std::fs::remove_file(&installed_exe).unwrap();
        assert_eq!(
            ensure_start_menu_shortcut_at(&lnk_path, &portable_exe).unwrap(),
            StartMenuShortcutAction::Updated
        );
        let repaired_meta = read_start_menu_shortcut_metadata(&lnk_path).unwrap().unwrap();
        assert_eq!(
            repaired_meta.app_user_model_id.as_deref(),
            Some(APP_USER_MODEL_ID)
        );
        assert_eq!(
            repaired_meta.toast_activator_clsid.as_deref(),
            Some(TOAST_ACTIVATOR_CLSID)
        );
        assert!(
            repaired_meta
                .target_path
                .as_deref()
                .is_some_and(|p| super::paths_equivalent(p, &portable_exe))
        );

        let _ = std::fs::remove_dir_all(&base_dir);
    }

    #[test]
    fn app_user_model_id_and_registry_metadata_match_spec() {
        assert_eq!(APP_USER_MODEL_ID, "LinuxDo.Desktop");
        assert_eq!(
            aumid_registry_subkey(),
            r"Software\Classes\AppUserModelId\LinuxDo.Desktop"
        );

        let fields = build_aumid_registration_fields(Some(Path::new(
            r"C:\Program Files\Linux.do Desktop\linuxdo-desktop.exe",
        )));
        assert_eq!(fields.subkey, r"Software\Classes\AppUserModelId\LinuxDo.Desktop");
        assert_eq!(fields.display_name, APP_DISPLAY_NAME);
        assert_eq!(
            fields.icon_uri.as_deref(),
            Some(r"C:\Program Files\Linux.do Desktop\linuxdo-desktop.exe")
        );
        assert_eq!(fields.show_in_settings, 1);

        let empty_fields = build_aumid_registration_fields(Some(Path::new("   ")));
        assert!(empty_fields.icon_uri.is_none());
    }

    #[test]
    fn send_windows_toast_with_launch_rejects_invalid_launch_uri() {
        assert!(send_windows_toast_with_launch("T", "B", Some("")).is_err());
        assert!(send_windows_toast_with_launch("T", "B", Some("https://linux.do")).is_err());
        assert!(
            send_windows_toast_with_launch("T", "B", Some("linuxdo-desktop://open?site=unknown"))
                .is_err()
        );
        assert!(
            send_windows_toast_with_launch(
                "T",
                "B",
                Some("linuxdo-desktop://open?site=linuxdo&post_number=3")
            )
            .is_err()
        );
    }

    #[cfg(windows)]
    #[test]
    fn windows_ensure_shortcut_returns_err_without_writing_when_coord_lock_times_out() {
        let base_dir = crate::paths::app_data_dir()
            .join(format!("test-lnk-coord-timeout-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&base_dir).unwrap();
        let lnk_path = base_dir.join("Programs").join("Linux.do Desktop.lnk");
        let exe_path = base_dir.join("linuxdo-desktop.exe");
        std::fs::write(&exe_path, b"stub-exe").unwrap();

        let lock_path = base_dir
            .join("LinuxDoDesktop")
            .join("registry-coord.v1.lock");
        let holder = crate::deeplink::acquire_registry_coord_guard_with(&lock_path, 2000)
            .expect("测试持锁必须成功");

        let lnk_c = lnk_path.clone();
        let exe_c = exe_path.clone();
        let lock_c = lock_path.clone();
        let res = std::thread::spawn(move || {
            super::windows_impl::ensure_shortcut_at_with_coord_for_test(
                &lnk_c,
                &exe_c,
                &lock_c,
                45,
            )
        })
        .join()
        .unwrap();

        assert!(res.is_err(), "协调文件锁超时失败时必须返回 Err 而不是无锁强写");
        assert!(
            !lnk_path.exists(),
            "获取协调文件锁失败时严禁创建或改写开始菜单快捷方式"
        );

        drop(holder);
        // 持锁者释放后，同一协调锁路径上的快捷方式维护应恢复成功
        let action = super::windows_impl::ensure_shortcut_at_with_coord_for_test(
            &lnk_path,
            &exe_path,
            &lock_path,
            2000,
        )
        .expect("释锁后快捷方式维护应正常获取协调锁并成功");
        assert_eq!(action, StartMenuShortcutAction::Created);
        assert!(lnk_path.exists());

        let _ = std::fs::remove_dir_all(&base_dir);
    }
}
