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

/// 将 RGBA 像素排列为 Windows `CF_DIB` 标准 40 字节 `BITMAPINFOHEADER` + 自底向上 BGRA 数据。
pub fn build_dib_bytes(width: u32, height: u32, rgba_pixels: &[u8]) -> Result<Vec<u8>> {
    if width == 0 || height == 0 {
        bail!("图片尺寸无效（宽高必须大于 0）");
    }
    let expected = (width as usize)
        .checked_mul(height as usize)
        .and_then(|px| px.checked_mul(4))
        .ok_or_else(|| anyhow::anyhow!("图片像素缓冲区大小溢出"))?;
    if rgba_pixels.len() != expected {
        bail!(
            "RGBA 像素长度不匹配：期望 {expected} 字节，实际 {} 字节",
            rgba_pixels.len()
        );
    }

    let row_bytes = (width as usize) * 4;
    let img_size = u32::try_from(expected).map_err(|_| anyhow::anyhow!("图片过大，超出 DIB 上限"))?;
    let mut dib = Vec::with_capacity(40 + expected);

    // 40 字节 BITMAPINFOHEADER（biHeight 为正数代表标准 bottom-up 扫描序）
    dib.extend_from_slice(&40u32.to_le_bytes());
    dib.extend_from_slice(&(width as i32).to_le_bytes());
    dib.extend_from_slice(&(height as i32).to_le_bytes());
    dib.extend_from_slice(&1u16.to_le_bytes()); // biPlanes
    dib.extend_from_slice(&32u16.to_le_bytes()); // biBitCount
    dib.extend_from_slice(&0u32.to_le_bytes()); // biCompression = BI_RGB
    dib.extend_from_slice(&img_size.to_le_bytes()); // biSizeImage
    dib.extend_from_slice(&0i32.to_le_bytes());
    dib.extend_from_slice(&0i32.to_le_bytes());
    dib.extend_from_slice(&0u32.to_le_bytes());
    dib.extend_from_slice(&0u32.to_le_bytes());

    for y in (0..height as usize).rev() {
        let row = &rgba_pixels[y * row_bytes..(y + 1) * row_bytes];
        for px in row.as_chunks::<4>().0 {
            dib.push(px[2]); // B
            dib.push(px[1]); // G
            dib.push(px[0]); // R
            dib.push(px[3]); // A
        }
    }

    Ok(dib)
}

/// 将图片双格式（`CF_DIB` 位图 + `"PNG"` 格式）写入系统剪贴板。
pub fn write_image_to_system_clipboard(
    png_bytes: &[u8],
    width: u32,
    height: u32,
    rgba_pixels: &[u8],
) -> Result<()> {
    let dib = build_dib_bytes(width, height, rgba_pixels)?;

    #[cfg(target_os = "windows")]
    {
        write_clipboard_dib_and_png(&dib, png_bytes)
    }

    #[cfg(not(target_os = "windows"))]
    {
        let _ = (dib, png_bytes);
        bail!("当前平台暂不支持写入图片位图到系统剪贴板")
    }
}

#[cfg(target_os = "windows")]
fn write_clipboard_dib_and_png(dib: &[u8], png_bytes: &[u8]) -> Result<()> {
    use windows::Win32::{
        Foundation::{GlobalFree, HANDLE},
        System::{
            DataExchange::{
                CloseClipboard, EmptyClipboard, OpenClipboard, RegisterClipboardFormatW,
                SetClipboardData,
            },
            Memory::{GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalUnlock},
            Ole::CF_DIB,
        },
    };
    use windows_core::w;

    struct ClipboardGuard;
    impl Drop for ClipboardGuard {
        fn drop(&mut self) {
            unsafe {
                let _ = CloseClipboard();
            }
        }
    }

    fn put_format(format_id: u32, bytes: &[u8]) -> Result<()> {
        if bytes.is_empty() {
            return Ok(());
        }
        unsafe {
            let hglobal = GlobalAlloc(GMEM_MOVEABLE, bytes.len())
                .map_err(|e| anyhow::anyhow!("分配剪贴板内存失败: {e}"))?;
            let ptr = GlobalLock(hglobal);
            if ptr.is_null() {
                let _ = GlobalFree(Some(hglobal));
                bail!("锁定剪贴板内存失败");
            }
            std::ptr::copy_nonoverlapping(bytes.as_ptr(), ptr.cast::<u8>(), bytes.len());
            let _ = GlobalUnlock(hglobal);
            if let Err(e) = SetClipboardData(format_id, Some(HANDLE(hglobal.0))) {
                let _ = GlobalFree(Some(hglobal));
                bail!("写入剪贴板数据失败: {e}");
            }
        }
        Ok(())
    }

    unsafe {
        OpenClipboard(None).map_err(|e| anyhow::anyhow!("打开系统剪贴板失败: {e}"))?;
    }
    let _guard = ClipboardGuard;
    unsafe {
        EmptyClipboard().map_err(|e| anyhow::anyhow!("清空剪贴板失败: {e}"))?;
    }
    put_format(u32::from(CF_DIB.0), dib)?;

    if !png_bytes.is_empty() {
        let png_fmt = unsafe { RegisterClipboardFormatW(w!("PNG")) };
        if png_fmt != 0 {
            let _ = put_format(png_fmt, png_bytes);
        }
    }
    Ok(())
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

    #[test]
    fn builds_valid_bottom_up_dib_bytes() {
        // 2x2 RGBA 图像：顶行 [红, 绿]，底行 [蓝, 白]
        let rgba = [
            255, 0, 0, 255, 0, 255, 0, 128, // row 0 (top)
            0, 0, 255, 255, 255, 255, 255, 255, // row 1 (bottom)
        ];
        let dib = build_dib_bytes(2, 2, &rgba).unwrap();
        assert_eq!(dib.len(), 40 + 16);
        assert_eq!(u32::from_le_bytes(dib[0..4].try_into().unwrap()), 40);
        assert_eq!(i32::from_le_bytes(dib[4..8].try_into().unwrap()), 2);
        assert_eq!(i32::from_le_bytes(dib[8..12].try_into().unwrap()), 2);
        // DIB 起始像素应为原图底行 BGRA：蓝 [255, 0, 0, 255]，白 [255, 255, 255, 255]
        assert_eq!(&dib[40..48], &[255, 0, 0, 255, 255, 255, 255, 255]);
        // DIB 第二行应为原图顶行 BGRA：红 [0, 0, 255, 255]，绿 [0, 255, 0, 128]
        assert_eq!(&dib[48..56], &[0, 0, 255, 255, 0, 255, 0, 128]);
        assert!(build_dib_bytes(0, 2, &rgba).is_err());
        assert!(build_dib_bytes(2, 2, &[0u8; 4]).is_err());
    }
}
