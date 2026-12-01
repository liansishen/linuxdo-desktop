//! 系统桌面集成辅助（例如安全调用系统默认浏览器打开 HTTP/HTTPS 链接）。

use anyhow::{Result, bail};

/// 仅允许 `http://` 或 `https://` 协议通过系统外壳打开，拒绝 `file://`、`javascript:` 等危险协议。
pub fn validate_external_url(raw: &str) -> Result<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        bail!("外部链接为空");
    }
    if trimmed.chars().any(|ch| ch.is_control()) {
        bail!("外部链接包含非法控制字符");
    }
    let lower = trimmed.to_ascii_lowercase();
    if !lower.starts_with("http://") && !lower.starts_with("https://") {
        bail!("仅支持打开 http:// 或 https:// 链接");
    }
    Ok(trimmed.to_string())
}

/// 在系统默认浏览器中安全打开外部链接。
pub fn open_external_url(url: &str) -> Result<()> {
    let safe_url = validate_external_url(url)?;

    #[cfg(target_os = "windows")]
    {
        use windows::Win32::UI::Shell::ShellExecuteW;
        use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
        use windows_core::{PCWSTR, w};

        let mut wide: Vec<u16> = safe_url.encode_utf16().chain(std::iter::once(0)).collect();
        let ret = unsafe {
            ShellExecuteW(
                None,
                w!("open"),
                PCWSTR::from_raw(wide.as_ptr()),
                PCWSTR::null(),
                PCWSTR::null(),
                SW_SHOWNORMAL,
            )
        };
        // 确保宽字符串在 FFI 返回前保持有效，同时避免编译器误报 unused_mut
        let _ = &mut wide;
        if (ret.0 as isize) <= 32 {
            bail!("调用系统浏览器打开链接失败（错误码 {}）", ret.0 as isize);
        }
        Ok(())
    }

    #[cfg(not(target_os = "windows"))]
    {
        let _ = safe_url;
        bail!("当前平台暂未实现系统浏览器打开")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_http_and_https_urls_only() {
        assert_eq!(
            validate_external_url(" https://linux.do/t/topic/1 ").unwrap(),
            "https://linux.do/t/topic/1"
        );
        assert!(validate_external_url("http://example.com").is_ok());
        assert!(validate_external_url("file:///C:/Windows/win.ini").is_err());
        assert!(validate_external_url("javascript:alert(1)").is_err());
        assert!(validate_external_url("https://linux.do/\nfoo").is_err());
        assert!(validate_external_url("   ").is_err());
    }
}
