//! Windows 原生系统桌面弹窗（WinRT Toast）与 AUMID 注册封装。

use std::path::Path;

use anyhow::{Result, bail};

/// 注册到当前用户的 Application User Model ID，与安装包开始菜单快捷方式保持严格一致。
pub const APP_USER_MODEL_ID: &str = "LinuxDo.Desktop";

/// 应用通知在 Windows 注册表与系统设置中的展示名称。
pub const APP_DISPLAY_NAME: &str = "Linux.do Desktop";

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

    match clean_launch {
        Some(uri) => {
            let escaped_uri = escape_xml_text(&uri);
            format!(
                "<toast activationType=\"protocol\" launch=\"{escaped_uri}\"><visual><binding template=\"ToastGeneric\"><text>{safe_title}</text><text>{safe_body}</text></binding></visual></toast>"
            )
        }
        None => format!(
            "<toast activationType=\"foreground\"><visual><binding template=\"ToastGeneric\"><text>{safe_title}</text><text>{safe_body}</text></binding></visual></toast>"
        ),
    }
}

/// 构造常规前台激活的 Windows Toast 通知 XML 负载。
pub fn build_toast_xml(title: &str, body: &str) -> String {
    build_toast_xml_inner(title, body, None)
}

/// 构造通过深链协议激活的 Windows Toast 通知 XML 负载（`activationType="protocol"`，并对 URI 做严格 XML 转义）。
pub fn build_protocol_toast_xml(title: &str, body: &str, launch_uri: &str) -> String {
    build_toast_xml_inner(title, body, Some(launch_uri))
}

/// 为当前进程显式绑定 Application User Model ID（建议在主线程创建首个窗口前调用）。
pub fn init_process_app_user_model_id() -> Result<()> {
    #[cfg(windows)]
    {
        windows_impl::set_process_aumid_impl()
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
    use std::sync::OnceLock;

    use anyhow::{Result, anyhow};
    use windows::Data::Xml::Dom::XmlDocument;
    use windows::UI::Notifications::{ToastNotification, ToastNotificationManager};
    use windows::Win32::Foundation::ERROR_SUCCESS;
    use windows::Win32::System::Registry::{
        HKEY, HKEY_CURRENT_USER, KEY_WRITE, REG_DWORD, REG_OPTION_NON_VOLATILE, REG_SZ,
        RegCloseKey, RegCreateKeyExW, RegSetValueExW,
    };
    use windows::Win32::System::WinRT::{RO_INIT_MULTITHREADED, RoInitialize, RoUninitialize};
    use windows::Win32::UI::Shell::SetCurrentProcessExplicitAppUserModelID;
    use windows_core::{HRESULT, HSTRING, PCWSTR};

    use super::{
        APP_USER_MODEL_ID, build_aumid_registration_fields, build_protocol_toast_xml,
        build_toast_xml,
    };

    const RPC_E_CHANGED_MODE_HR: HRESULT = HRESULT(0x80010106_u32 as i32);

    struct RegKeyGuard(HKEY);

    impl Drop for RegKeyGuard {
        fn drop(&mut self) {
            if !self.0.is_invalid() {
                // SAFETY: `self.0` 由 `RegCreateKeyExW` 成功创建并由本守卫独占管理。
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

    fn to_wide_null(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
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

    fn ensure_aumid_registered() -> Result<()> {
        static REGISTERED: OnceLock<std::result::Result<(), String>> = OnceLock::new();
        let res = REGISTERED.get_or_init(|| {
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
                return Err(format!("注册 AUMID 注册表键失败: {:?}", open_err));
            }
            let _guard = RegKeyGuard(key);

            set_reg_sz(key, "DisplayName", fields.display_name)?;
            if let Some(icon_uri) = fields.icon_uri.as_deref() {
                set_reg_sz(key, "IconUri", icon_uri)?;
            }
            let _ = set_reg_dword(key, "ShowInSettings", fields.show_in_settings);
            Ok(())
        });

        match res {
            Ok(()) => Ok(()),
            Err(err) => Err(anyhow!("{err}")),
        }
    }

    fn ensure_protocols_registered_for_portable() {
        static PROTOCOLS_REGISTERED: OnceLock<()> = OnceLock::new();
        PROTOCOLS_REGISTERED.get_or_init(|| {
            if let Ok(exe_path) = std::env::current_exe() {
                let _ = crate::deeplink::register_hkcu_protocol(&exe_path);
            }
        });
    }

    pub(super) fn show_toast_impl(
        title: &str,
        body: &str,
        launch_uri: Option<&str>,
    ) -> Result<()> {
        ensure_aumid_registered()?;
        if launch_uri.is_some() {
            // 便携版直接点击 Toast 协议激活时依赖 HKCU 协议已指向当前可执行文件
            ensure_protocols_registered_for_portable();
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
        APP_DISPLAY_NAME, APP_USER_MODEL_ID, aumid_registry_subkey,
        build_aumid_registration_fields, build_protocol_toast_xml, build_toast_xml,
        escape_xml_text, send_windows_toast_with_launch,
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
    fn build_toast_xml_handles_empty_title_and_escapes_body() {
        let xml = build_toast_xml("   ", "收到来自 <user> & \"bot\" 的回复");
        assert!(xml.contains("<text>Linux.do Desktop</text>"));
        assert!(xml.contains("收到来自 &lt;user&gt; &amp; &quot;bot&quot; 的回复"));
        assert!(xml.starts_with("<toast activationType=\"foreground\">"));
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

        // 空 launch_uri 回退到 foreground，防止无效空属性
        let fallback_xml = build_protocol_toast_xml("标题", "正文", "   ");
        assert!(fallback_xml.starts_with("<toast activationType=\"foreground\">"));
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
}
