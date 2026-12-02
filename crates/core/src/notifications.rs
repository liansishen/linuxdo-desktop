//! Windows 原生系统桌面弹窗（WinRT Toast）封装。

use anyhow::Result;

/// 注册到当前用户的 Application User Model ID，用于无安装快捷方式时触发系统 Toast。
pub const APP_USER_MODEL_ID: &str = "Linuxdo.Desktop";

/// 对 Toast XML 文本做最小安全转义，避免尖括号或引号破坏 XML 结构。
pub fn escape_xml_text(input: &str) -> String {
    let mut escaped = String::with_capacity(input.len());
    for ch in input.chars() {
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

/// 构造 Windows Toast 通知 XML 负载。
pub fn build_toast_xml(title: &str, body: &str) -> String {
    let clean_title = title.trim();
    let safe_title = if clean_title.is_empty() {
        "Linux.do Desktop".to_string()
    } else {
        escape_xml_text(clean_title)
    };
    let safe_body = escape_xml_text(body.trim());

    format!(
        "<toast activationType=\"foreground\"><visual><binding template=\"ToastGeneric\"><text>{safe_title}</text><text>{safe_body}</text></binding></visual></toast>"
    )
}

/// 弹出一条 Windows 原生桌面系统通知。
///
/// 应在后台阻塞线程（例如 `spawn_blocking`）中调用，避免与 UI STA 线程模型的 COM/WinRT 状态冲突。
pub fn show_windows_toast(title: &str, body: &str) -> Result<()> {
    #[cfg(windows)]
    {
        windows_impl::show_toast_impl(title, body)
    }

    #[cfg(not(windows))]
    {
        let _ = (title, body);
        Ok(())
    }
}

#[cfg(windows)]
mod windows_impl {
    use anyhow::{Result, anyhow};
    use std::sync::OnceLock;
    use windows::Data::Xml::Dom::XmlDocument;
    use windows::UI::Notifications::{ToastNotification, ToastNotificationManager};
    use windows::Win32::Foundation::ERROR_SUCCESS;
    use windows::Win32::System::Registry::{
        HKEY, HKEY_CURRENT_USER, KEY_WRITE, REG_OPTION_NON_VOLATILE, REG_SZ, RegCloseKey,
        RegCreateKeyExW, RegSetValueExW,
    };
    use windows::Win32::System::WinRT::{RO_INIT_MULTITHREADED, RoInitialize, RoUninitialize};
    use windows_core::{HRESULT, HSTRING, PCWSTR};

    use super::{APP_USER_MODEL_ID, build_toast_xml};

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

    fn ensure_aumid_registered() -> Result<()> {
        static REGISTERED: OnceLock<std::result::Result<(), String>> = OnceLock::new();
        let res = REGISTERED.get_or_init(|| {
            let subkey = to_wide_null(&format!(
                "Software\\Classes\\AppUserModelId\\{APP_USER_MODEL_ID}"
            ));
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

            let display_name = to_wide_null("DisplayName");
            let display_value = to_wide_null("Linux.do Desktop");
            // SAFETY: 连续 u16 缓冲区按字节长度安全切片，用于写入 REG_SZ 注册表值。
            let value_bytes = unsafe {
                std::slice::from_raw_parts(
                    display_value.as_ptr().cast::<u8>(),
                    display_value.len() * std::mem::size_of::<u16>(),
                )
            };
            // SAFETY: `key` 与宽字符串缓冲区在本作用域内保持有效。
            let set_err = unsafe {
                RegSetValueExW(
                    key,
                    PCWSTR(display_name.as_ptr()),
                    Some(0),
                    REG_SZ,
                    Some(value_bytes),
                )
            };
            if set_err != ERROR_SUCCESS {
                return Err(format!("写入 AUMID DisplayName 失败: {:?}", set_err));
            }
            Ok(())
        });

        match res {
            Ok(()) => Ok(()),
            Err(err) => Err(anyhow!("{err}")),
        }
    }

    pub(super) fn show_toast_impl(title: &str, body: &str) -> Result<()> {
        ensure_aumid_registered()?;

        let initialized_here = match unsafe { RoInitialize(RO_INIT_MULTITHREADED) } {
            Ok(()) => true,
            Err(err) if err.code() == RPC_E_CHANGED_MODE_HR => false,
            Err(err) => return Err(anyhow!("初始化 WinRT 运行时失败: {err}")),
        };
        let _rt_guard = WinRtInitGuard(initialized_here);

        let xml = build_toast_xml(title, body);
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
    use super::{build_toast_xml, escape_xml_text};

    #[test]
    fn escape_xml_special_chars() {
        let raw = r#"A & B <tag attr="1" alt='2'>"#;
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
        assert!(xml.starts_with("<toast "));
        assert!(xml.ends_with("</toast>"));
    }
}
