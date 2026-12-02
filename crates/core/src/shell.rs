//! 系统桌面集成辅助（例如安全调用系统默认浏览器打开 HTTP/HTTPS 链接与本地目录）。

use std::path::Path;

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

/// 校验本地目录路径安全（非空且不含控制字符）。
pub fn validate_local_directory_path(path: &Path) -> Result<String> {
    let raw = path.to_string_lossy().trim().to_string();
    if raw.is_empty() {
        bail!("本地目录路径为空");
    }
    if raw.chars().any(|ch| ch.is_control()) {
        bail!("本地目录路径包含非法控制字符");
    }
    Ok(raw)
}

/// 在系统默认浏览器中安全打开外部链接。
pub fn open_external_url(url: &str) -> Result<()> {
    let safe_url = validate_external_url(url)?;

    #[cfg(target_os = "windows")]
    {
        open_with_shell_execute(&safe_url, "调用系统浏览器打开链接失败")
    }

    #[cfg(not(target_os = "windows"))]
    {
        let _ = safe_url;
        bail!("当前平台暂未实现系统浏览器打开")
    }
}

/// 若本地目录不存在则自动创建，并在系统文件管理器中打开该目录。
pub fn open_local_directory(path: &Path) -> Result<()> {
    let safe_dir = validate_local_directory_path(path)?;
    std::fs::create_dir_all(path)?;

    #[cfg(target_os = "windows")]
    {
        open_with_shell_execute(&safe_dir, "打开本地目录失败")
    }

    #[cfg(not(target_os = "windows"))]
    {
        let _ = safe_dir;
        bail!("当前平台暂未实现本地目录打开")
    }
}

#[cfg(target_os = "windows")]
fn open_with_shell_execute(target: &str, err_prefix: &str) -> Result<()> {
    use windows::Win32::UI::Shell::ShellExecuteW;
    use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
    use windows_core::{PCWSTR, w};

    let mut wide: Vec<u16> = target.encode_utf16().chain(std::iter::once(0)).collect();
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
    let _ = &mut wide;
    if (ret.0 as isize) <= 32 {
        bail!("{err_prefix}（错误码 {}）", ret.0 as isize);
    }
    Ok(())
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

    #[test]
    fn validates_local_directory_path_safety() {
        assert!(validate_local_directory_path(Path::new("")).is_err());
        assert!(validate_local_directory_path(Path::new("C:\\logs\nfoo")).is_err());
        assert_eq!(
            validate_local_directory_path(Path::new("C:\\Users\\test\\logs")).unwrap(),
            "C:\\Users\\test\\logs"
        );
    }
}
