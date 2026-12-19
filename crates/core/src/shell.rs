//! 系统桌面集成辅助（例如安全调用系统默认浏览器打开 HTTP/HTTPS 链接与本地目录）。

use std::path::Path;

use anyhow::{Context, Result, bail};
use tracing::warn;
use uuid::Uuid;

/// 在目标文件同一父目录下创建 `.linuxdo-save-{uuid}.tmp` 写入并同步后，原子替换目标文件；失败时清理临时文件。
pub fn atomic_write_file_same_dir(dst: &Path, bytes: &[u8]) -> Result<()> {
    use std::io::Write as _;

    if dst.file_name().is_none() {
        bail!("目标文件路径缺少文件名，无法执行同目录原子写入: {}", dst.display());
    }
    let parent = dst
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    std::fs::create_dir_all(parent)
        .with_context(|| format!("创建目标父目录失败: {}", parent.display()))?;

    let tmp = parent.join(format!(".linuxdo-save-{}.tmp", Uuid::new_v4().simple()));
    {
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&tmp)
            .with_context(|| format!("创建同目录临时文件失败: {}", tmp.display()))?;
        if let Err(err) = file.write_all(bytes).and_then(|()| file.sync_all()) {
            drop(file);
            let _ = std::fs::remove_file(&tmp);
            return Err(err).with_context(|| format!("写入或同步临时文件失败: {}", tmp.display()));
        }
    }

    if let Err(err) = replace_file_atomic(&tmp, dst) {
        let _ = std::fs::remove_file(&tmp);
        return Err(err);
    }
    Ok(())
}

#[cfg(target_os = "windows")]
fn map_windows_no_replace_error(err: windows_core::Error, dst: &Path) -> anyhow::Error {
    let raw = err.code().0 as u32;
    let win32_code = if (raw & 0xFFFF_0000) == 0x8007_0000 {
        (raw & 0xFFFF) as i32
    } else {
        raw as i32
    };
    if win32_code == 80 || win32_code == 183 {
        let io_err = std::io::Error::new(
            std::io::ErrorKind::AlreadyExists,
            format!("目标文件已存在，拒绝覆盖: {}", dst.display()),
        );
        anyhow::Error::new(io_err).context(format!(
            "无覆盖原子移动失败 (MoveFileExW, win32={win32_code}): {}",
            dst.display()
        ))
    } else {
        anyhow::Error::new(std::io::Error::from_raw_os_error(win32_code)).context(format!(
            "无覆盖原子移动失败 (MoveFileExW, win32={win32_code}): {}",
            dst.display()
        ))
    }
}

/// 原子且绝不覆盖既有目标文件的移动原语（Windows 下调用不带 `MOVEFILE_REPLACE_EXISTING` 的 `MoveFileExW`）。
#[cfg(target_os = "windows")]
pub fn move_file_no_replace_atomic(tmp: &Path, dst: &Path) -> Result<()> {
    use std::os::windows::ffi::OsStrExt as _;
    use windows::Win32::Storage::FileSystem::{MOVEFILE_WRITE_THROUGH, MoveFileExW};
    use windows_core::PCWSTR;

    let src_wide: Vec<u16> = tmp
        .as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    let dst_wide: Vec<u16> = dst
        .as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    unsafe {
        MoveFileExW(
            PCWSTR::from_raw(src_wide.as_ptr()),
            PCWSTR::from_raw(dst_wide.as_ptr()),
            MOVEFILE_WRITE_THROUGH,
        )
    }
    .map_err(|err| map_windows_no_replace_error(err, dst))?;
    Ok(())
}

/// 非 Windows 平台若无内核级原子无替换移动原语，诚实返回 `Unsupported`（绝不退化为 `exists() + rename()`）。
#[cfg(not(target_os = "windows"))]
pub fn move_file_no_replace_atomic(_tmp: &Path, dst: &Path) -> Result<()> {
    let io_err = std::io::Error::new(
        std::io::ErrorKind::Unsupported,
        format!("当前平台不支持无覆盖原子移动原语: {}", dst.display()),
    );
    Err(anyhow::Error::new(io_err))
}

/// 无覆盖同目录原子创建新文件：写入独立临时文件并 `sync_all` 后优先 `hard_link` 发布（成功即视为已发布），
/// 不支持硬链接时回退 `move_file_no_replace_atomic`；目标已存在返回保留 `AlreadyExists` 的错误。
pub fn atomic_create_new_file_same_dir(dst: &Path, bytes: &[u8]) -> Result<()> {
    atomic_create_new_file_same_dir_with_hooks(
        dst,
        bytes,
        |src, target| std::fs::hard_link(src, target),
        |src| std::fs::remove_file(src),
    )
}

fn is_anyhow_io_kind(err: &anyhow::Error, kind: std::io::ErrorKind) -> bool {
    err.chain()
        .any(|cause| cause.downcast_ref::<std::io::Error>().is_some_and(|io| io.kind() == kind))
}

fn atomic_create_new_file_same_dir_with_hooks(
    dst: &Path,
    bytes: &[u8],
    hard_link_fn: impl FnOnce(&Path, &Path) -> std::io::Result<()>,
    remove_tmp_fn: impl FnOnce(&Path) -> std::io::Result<()>,
) -> Result<()> {
    use std::io::Write as _;

    let Some(file_name) = dst.file_name().and_then(|n| n.to_str()) else {
        bail!("目标文件路径缺少有效文件名，无法无覆盖原子创建: {}", dst.display());
    };
    let parent = dst
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    std::fs::create_dir_all(parent)
        .with_context(|| format!("创建目标父目录失败: {}", parent.display()))?;

    let (tmp, mut file) = loop {
        let candidate = parent.join(format!(".{file_name}.{}.tmp", Uuid::new_v4().simple()));
        match std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&candidate)
        {
            Ok(f) => break (candidate, f),
            Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(err) => {
                return Err(err)
                    .with_context(|| format!("创建无覆盖临时文件失败: {}", candidate.display()));
            }
        }
    };

    if let Err(err) = file.write_all(bytes).and_then(|()| file.sync_all()) {
        drop(file);
        let _ = std::fs::remove_file(&tmp);
        return Err(err).with_context(|| format!("写入或同步临时文件失败: {}", tmp.display()));
    }
    drop(file);

    match hard_link_fn(&tmp, dst) {
        Ok(()) => {
            if let Err(rm_err) = remove_tmp_fn(&tmp) {
                warn!(
                    tmp = %tmp.display(),
                    dst = %dst.display(),
                    err = %rm_err,
                    "目标文件已通过 hard_link 发布成功，清理临时文件失败仅记日志"
                );
            }
            Ok(())
        }
        Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => {
            let _ = std::fs::remove_file(&tmp);
            Err(anyhow::Error::new(err)
                .context(format!("目标文件已存在，拒绝无覆盖发布: {}", dst.display())))
        }
        Err(link_err) => {
            if link_err.kind() == std::io::ErrorKind::Unsupported
                || !dst.exists()
            {
                match move_file_no_replace_atomic(&tmp, dst) {
                    Ok(()) => Ok(()),
                    Err(move_err) => {
                        let _ = std::fs::remove_file(&tmp);
                        if is_anyhow_io_kind(&move_err, std::io::ErrorKind::AlreadyExists) {
                            return Err(move_err);
                        }
                        Err(move_err.context(format!(
                            "hard_link 回退 move_file_no_replace_atomic 失败 (link_err={link_err}): {}",
                            dst.display()
                        )))
                    }
                }
            } else {
                let _ = std::fs::remove_file(&tmp);
                Err(anyhow::Error::new(link_err)
                    .context(format!("无覆盖发布目标文件失败: {}", dst.display())))
            }
        }
    }
}

#[cfg(target_os = "windows")]
fn replace_file_atomic(tmp: &Path, dst: &Path) -> Result<()> {
    use std::os::windows::ffi::OsStrExt as _;
    use windows::Win32::Storage::FileSystem::{
        MOVEFILE_REPLACE_EXISTING, MOVEFILE_WRITE_THROUGH, MoveFileExW,
    };
    use windows_core::PCWSTR;

    let src_wide: Vec<u16> = tmp
        .as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    let dst_wide: Vec<u16> = dst
        .as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    unsafe {
        MoveFileExW(
            PCWSTR::from_raw(src_wide.as_ptr()),
            PCWSTR::from_raw(dst_wide.as_ptr()),
            MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH,
        )
    }
    .with_context(|| format!("原子替换目标文件失败 (MoveFileExW): {}", dst.display()))?;
    Ok(())
}

#[cfg(not(target_os = "windows"))]
fn replace_file_atomic(tmp: &Path, dst: &Path) -> Result<()> {
    std::fs::rename(tmp, dst)
        .with_context(|| format!("原子替换目标文件失败: {}", dst.display()))?;
    Ok(())
}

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

/// 校验本地导出文件路径安全（非空、不含控制字符、文件存在且扩展名在 `.md`/`.html`/`.htm`/`.pdf` 白名单内）。
pub fn validate_local_export_file_path(path: &Path) -> Result<String> {
    let raw = path.to_string_lossy().trim().to_string();
    if raw.is_empty() {
        bail!("导出文件路径为空");
    }
    if raw.chars().any(|ch| ch.is_control()) {
        bail!("导出文件路径包含非法控制字符");
    }
    let ext = path
        .extension()
        .and_then(|s| s.to_str())
        .map(str::to_ascii_lowercase)
        .unwrap_or_default();
    if !matches!(ext.as_str(), "md" | "html" | "htm" | "pdf") {
        bail!("仅支持打开 .md、.html、.htm 或 .pdf 导出文件");
    }
    if !path.is_file() {
        bail!("导出文件已不存在或已被移动: {}", path.display());
    }
    Ok(raw)
}

/// 使用系统默认应用安全打开本地导出文件（仅限 `.md`/`.html`/`.htm`/`.pdf`）。
pub fn open_local_export_file(path: &Path) -> Result<()> {
    let safe_path = validate_local_export_file_path(path)?;

    #[cfg(target_os = "windows")]
    {
        open_with_shell_execute(&safe_path, "打开导出文件失败")
    }

    #[cfg(not(target_os = "windows"))]
    {
        let _ = safe_path;
        bail!("当前平台暂未实现导出文件打开")
    }
}

/// 在系统文件管理器中选中并定位本地文件；若文件已不存在但父目录存在，则打开父目录。
pub fn reveal_local_file(path: &Path) -> Result<()> {
    let raw = path.to_string_lossy().trim().to_string();
    if raw.is_empty() {
        bail!("文件路径为空");
    }
    if raw.chars().any(|ch| ch.is_control()) || raw.contains('"') {
        bail!("文件路径包含非法字符");
    }

    #[cfg(target_os = "windows")]
    {
        if path.is_file() {
            std::process::Command::new("explorer.exe")
                .arg(format!("/select,{raw}"))
                .spawn()
                .with_context(|| format!("调用资源管理器定位文件失败: {raw}"))?;
            return Ok(());
        }
        if let Some(parent) = path.parent().filter(|p| p.is_dir()) {
            return open_local_directory(parent);
        }
        bail!("目标文件及其父目录均不存在: {}", path.display())
    }

    #[cfg(not(target_os = "windows"))]
    {
        let _ = raw;
        bail!("当前平台暂未实现文件定位")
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

/// 在提交门外预先制备的系统剪贴板双格式图像载荷，支持失败或取消时通过 `Drop` 纯净释放。
#[derive(Debug, Clone)]
pub struct PreparedClipboardImage {
    dib: Vec<u8>,
    png: Vec<u8>,
}

impl PreparedClipboardImage {
    /// 基于 RGBA 像素和编码好的 PNG 字节在门外预备双格式数据。
    pub fn from_rgba_and_png(
        png_bytes: &[u8],
        width: u32,
        height: u32,
        rgba_pixels: &[u8],
    ) -> Result<Self> {
        let dib = build_dib_bytes(width, height, rgba_pixels)?;
        Ok(Self {
            dib,
            png: png_bytes.to_vec(),
        })
    }

    pub fn dib_len(&self) -> usize {
        self.dib.len()
    }

    pub fn png_len(&self) -> usize {
        self.png.len()
    }
}

/// 剪贴板双格式（`CF_DIB` 与 `"PNG"`）提交结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClipboardWriteOutcome {
    pub dib_written: bool,
    pub png_written: bool,
    pub dib_error: Option<String>,
    pub png_error: Option<String>,
}

impl ClipboardWriteOutcome {
    /// 若请求了 PNG 且 DIB/PNG 均写入成功，或未传 PNG 且 DIB 成功，则返回 `true`。
    pub fn is_fully_written(&self, png_expected: bool) -> bool {
        self.dib_written && (!png_expected || self.png_written)
    }

    /// 当至少有一种格式写入失败时返回明确的可展示错误说明，绝不静默吞错。
    pub fn partial_failure_message(&self, png_expected: bool) -> Option<String> {
        let mut failures = Vec::new();
        if !self.dib_written {
            failures.push(format!(
                "CF_DIB 写入失败: {}",
                self.dib_error.as_deref().unwrap_or("未知错误")
            ));
        }
        if png_expected && !self.png_written {
            failures.push(format!(
                "PNG 格式写入失败: {}",
                self.png_error.as_deref().unwrap_or("未知错误")
            ));
        }
        if failures.is_empty() {
            None
        } else {
            Some(failures.join("；"))
        }
    }
}

fn evaluate_dual_format_clipboard_write(
    dib_res: Result<()>,
    png_res: Option<Result<()>>,
) -> Result<ClipboardWriteOutcome> {
    let (dib_written, dib_error) = match dib_res {
        Ok(()) => (true, None),
        Err(err) => (false, Some(err.to_string())),
    };
    let (png_written, png_error) = match png_res {
        None => (false, None),
        Some(Ok(())) => (true, None),
        Some(Err(err)) => (false, Some(err.to_string())),
    };
    if !dib_written && !png_written {
        let detail = [dib_error.as_deref(), png_error.as_deref()]
            .into_iter()
            .flatten()
            .collect::<Vec<_>>()
            .join("；");
        bail!(
            "{}",
            if detail.is_empty() {
                "剪贴板双格式均未能写入".to_string()
            } else {
                detail
            }
        );
    }
    Ok(ClipboardWriteOutcome {
        dib_written,
        png_written,
        dib_error,
        png_error,
    })
}

/// 门外第一阶段：预先准备双格式位图/PNG 剪贴板负载（零剪贴板触达）。
pub fn prepare_image_for_system_clipboard(
    png_bytes: &[u8],
    width: u32,
    height: u32,
    rgba_pixels: &[u8],
) -> Result<PreparedClipboardImage> {
    PreparedClipboardImage::from_rgba_and_png(png_bytes, width, height, rgba_pixels)
}

/// 门后第二阶段：将已制备的双格式负载逐一移交所有权至系统剪贴板并显式报告部分失败。
pub fn commit_prepared_clipboard_image(
    prepared: PreparedClipboardImage,
) -> Result<ClipboardWriteOutcome> {
    #[cfg(target_os = "windows")]
    {
        write_clipboard_dib_and_png(&prepared.dib, &prepared.png)
    }

    #[cfg(not(target_os = "windows"))]
    {
        drop(prepared);
        bail!("当前平台暂不支持写入图片位图到系统剪贴板")
    }
}

/// 将图片双格式（`CF_DIB` 位图 + `"PNG"` 格式）写入系统剪贴板。
pub fn write_image_to_system_clipboard(
    png_bytes: &[u8],
    width: u32,
    height: u32,
    rgba_pixels: &[u8],
) -> Result<()> {
    let png_expected = !png_bytes.is_empty();
    let prepared = prepare_image_for_system_clipboard(png_bytes, width, height, rgba_pixels)?;
    let outcome = commit_prepared_clipboard_image(prepared)?;
    if !outcome.dib_written {
        bail!(
            "{}",
            outcome
                .partial_failure_message(png_expected)
                .unwrap_or_else(|| "写入剪贴板 CF_DIB 失败".to_string())
        );
    }
    if let Some(partial) = outcome.partial_failure_message(png_expected) {
        bail!("剪贴板图片部分格式写入失败: {partial}");
    }
    Ok(())
}

#[cfg(target_os = "windows")]
fn write_clipboard_dib_and_png(dib: &[u8], png_bytes: &[u8]) -> Result<ClipboardWriteOutcome> {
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
            bail!("剪贴板格式字节为空");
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
    let dib_res = put_format(u32::from(CF_DIB.0), dib);

    let png_res = if !png_bytes.is_empty() {
        let png_fmt = unsafe { RegisterClipboardFormatW(w!("PNG")) };
        if png_fmt == 0 {
            Some(Err(anyhow::anyhow!("注册剪贴板 PNG 格式失败")))
        } else {
            Some(put_format(png_fmt, png_bytes))
        }
    } else {
        None
    };
    evaluate_dual_format_clipboard_write(dib_res, png_res)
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

/// 规整 AI 截图文本排版，清理多余空行并将无序列表前缀美化为圆点。
fn normalize_ai_card_text(raw: &str, max_chars: usize) -> String {
    let mut lines = Vec::new();
    let mut prev_blank = false;
    for raw_line in raw.replace("\r\n", "\n").lines() {
        let trimmed_end = raw_line.trim_end();
        let trimmed = trimmed_end.trim();
        if trimmed.is_empty() {
            if !prev_blank && !lines.is_empty() {
                lines.push(String::new());
            }
            prev_blank = true;
            continue;
        }
        prev_blank = false;
        if let Some(rest) = trimmed_end.strip_prefix("- ") {
            lines.push(format!("• {rest}"));
        } else if let Some(rest) = trimmed_end.strip_prefix("* ") {
            lines.push(format!("• {rest}"));
        } else {
            lines.push(trimmed_end.to_string());
        }
    }
    while lines.last().is_some_and(|l| l.is_empty()) {
        lines.pop();
    }
    let joined = lines.join("\r\n");
    let count = joined.chars().count();
    if count <= max_chars {
        joined
    } else {
        let mut clipped: String = joined.chars().take(max_chars).collect();
        clipped.push_str("\r\n…（内容较长，完整内容可在 AI 助手面板查看）");
        clipped
    }
}

/// 将 AI 回复卡片渲染为 RGBA8888 像素缓冲区 `(width, height, rgba_bytes)`。
/// 仅供上层编码为 PNG 并作为图片上传到回复框（禁止将 AI 文本直接插入编辑器）。
pub fn render_ai_reply_card_rgba(
    title: &str,
    question: Option<&str>,
    reply_markdown: &str,
    dark_mode: bool,
) -> Result<(u32, u32, Vec<u8>)> {
    #[cfg(windows)]
    {
        render_ai_reply_card_rgba_win32(title, question, reply_markdown, dark_mode)
    }
    #[cfg(not(windows))]
    {
        let _ = (title, question, reply_markdown);
        let (w, h) = (760u32, 240u32);
        let fill: [u8; 4] = if dark_mode {
            [24, 32, 48, 255]
        } else {
            [255, 255, 255, 255]
        };
        let mut rgba = Vec::with_capacity((w * h * 4) as usize);
        for _ in 0..(w * h) {
            rgba.extend_from_slice(&fill);
        }
        Ok((w, h, rgba))
    }
}

#[cfg(windows)]
fn render_ai_reply_card_rgba_win32(
    title: &str,
    question: Option<&str>,
    reply_markdown: &str,
    dark_mode: bool,
) -> Result<(u32, u32, Vec<u8>)> {
    use std::ffi::c_void;
    use windows::Win32::{
        Foundation::{COLORREF, RECT},
        Graphics::Gdi::{
            BI_RGB, BITMAPINFO, BITMAPINFOHEADER, CLEARTYPE_QUALITY, CLIP_DEFAULT_PRECIS,
            CreateCompatibleDC, CreateDIBSection, CreateFontW, CreateSolidBrush, DEFAULT_CHARSET,
            DEFAULT_PITCH, DIB_RGB_COLORS, DT_CALCRECT, DT_EDITCONTROL, DT_NOPREFIX,
            DT_WORDBREAK, DeleteDC, DeleteObject, DrawTextW, FillRect, GdiFlush, HBITMAP,
            HBRUSH, HDC, HFONT, HGDIOBJ, OUT_DEFAULT_PRECIS, SelectObject, SetBkMode,
            SetTextColor, TRANSPARENT,
        },
    };

    const fn rgb_ref(r: u8, g: u8, b: u8) -> COLORREF {
        COLORREF((r as u32) | ((g as u32) << 8) | ((b as u32) << 16))
    }

    struct DcGuard(HDC);
    impl Drop for DcGuard {
        fn drop(&mut self) {
            if !self.0.is_invalid() {
                unsafe {
                    let _ = DeleteDC(self.0);
                }
            }
        }
    }

    struct FontGuard(HFONT);
    impl Drop for FontGuard {
        fn drop(&mut self) {
            if !self.0.is_invalid() {
                unsafe {
                    let _ = DeleteObject(self.0.into());
                }
            }
        }
    }

    struct BitmapGuard(HBITMAP);
    impl Drop for BitmapGuard {
        fn drop(&mut self) {
            if !self.0.is_invalid() {
                unsafe {
                    let _ = DeleteObject(self.0.into());
                }
            }
        }
    }

    fn create_font(px: i32, weight: i32) -> HFONT {
        unsafe {
            CreateFontW(
                -px,
                0,
                0,
                0,
                weight,
                0,
                0,
                0,
                DEFAULT_CHARSET,
                OUT_DEFAULT_PRECIS,
                CLIP_DEFAULT_PRECIS,
                CLEARTYPE_QUALITY,
                DEFAULT_PITCH.0 as u32,
                windows_core::w!("Microsoft YaHei UI"),
            )
        }
    }

    fn measure_text(hdc: HDC, font: HFONT, text: &str, max_width: i32) -> i32 {
        if text.trim().is_empty() {
            return 0;
        }
        let mut units: Vec<u16> = text.encode_utf16().collect();
        let mut rc = RECT {
            left: 0,
            top: 0,
            right: max_width.max(120),
            bottom: 0,
        };
        unsafe {
            let prev = SelectObject(hdc, font.into());
            DrawTextW(
                hdc,
                &mut units,
                &mut rc,
                DT_CALCRECT | DT_WORDBREAK | DT_NOPREFIX | DT_EDITCONTROL,
            );
            let _ = SelectObject(hdc, prev);
        }
        (rc.bottom - rc.top).max(20)
    }

    fn draw_text(hdc: HDC, font: HFONT, text: &str, mut rc: RECT, color: COLORREF) {
        if text.trim().is_empty() {
            return;
        }
        let mut units: Vec<u16> = text.encode_utf16().collect();
        unsafe {
            let prev = SelectObject(hdc, font.into());
            let _ = SetTextColor(hdc, color);
            DrawTextW(
                hdc,
                &mut units,
                &mut rc,
                DT_WORDBREAK | DT_NOPREFIX | DT_EDITCONTROL,
            );
            let _ = SelectObject(hdc, prev);
        }
    }

    fn fill_rect(hdc: HDC, rc: RECT, color: COLORREF) {
        unsafe {
            let brush: HBRUSH = CreateSolidBrush(color);
            if !brush.is_invalid() {
                let _ = FillRect(hdc, &rc, brush);
                let _ = DeleteObject(brush.into());
            }
        }
    }

    let card_width = 760i32;
    let outer_pad = 16i32;
    let inner_pad = 24i32;
    let content_width = card_width - outer_pad * 2 - inner_pad * 2;

    let clean_title = if title.trim().is_empty() {
        "AI 助手回复".to_string()
    } else {
        normalize_ai_card_text(title, 120)
    };
    let clean_question = question
        .map(|q| normalize_ai_card_text(q, 320))
        .filter(|q| !q.is_empty());
    let clean_body = {
        let s = normalize_ai_card_text(reply_markdown, 6000);
        if s.is_empty() {
            "（无内容）".to_string()
        } else {
            s
        }
    };

    let dc = DcGuard(unsafe { CreateCompatibleDC(None) });
    if dc.0.is_invalid() {
        bail!("创建 GDI 兼容设备上下文失败");
    }

    let title_font = FontGuard(create_font(18, 700));
    let question_font = FontGuard(create_font(14, 400));
    let body_font = FontGuard(create_font(15, 400));
    let meta_font = FontGuard(create_font(12, 400));

    let title_h = measure_text(dc.0, title_font.0, &clean_title, content_width).max(26);
    let q_h = clean_question
        .as_deref()
        .map(|q| measure_text(dc.0, question_font.0, q, content_width - 20))
        .unwrap_or(0);
    let body_h = measure_text(dc.0, body_font.0, &clean_body, content_width).max(32);

    let q_block_h = if q_h > 0 { q_h + 20 + 12 } else { 0 };
    let total_inner_h =
        inner_pad + title_h + 12 + 1 + 14 + q_block_h + body_h + 18 + 20 + inner_pad;
    let total_height = (outer_pad * 2 + total_inner_h).clamp(180, 2600);

    let bmi = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: card_width,
            biHeight: -total_height,
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        },
        ..Default::default()
    };

    let mut bits_ptr: *mut c_void = std::ptr::null_mut();
    let dib = BitmapGuard(unsafe {
        CreateDIBSection(
            Some(dc.0),
            &bmi,
            DIB_RGB_COLORS,
            &mut bits_ptr,
            None,
            0,
        )
        .map_err(|e| anyhow::anyhow!("创建 AI 回复截图位图失败: {e}"))?
    });
    if bits_ptr.is_null() {
        bail!("创建 AI 回复截图位图缓冲区为空");
    }

    let prev_bmp: HGDIOBJ = unsafe { SelectObject(dc.0, dib.0.into()) };
    unsafe {
        let _ = SetBkMode(dc.0, TRANSPARENT);
    }

    let (outer_bg, border_bg, card_bg, accent, q_bg, q_fg, title_fg, body_fg, meta_fg) =
        if dark_mode {
            (
                rgb_ref(15, 23, 42),
                rgb_ref(51, 65, 85),
                rgb_ref(24, 32, 48),
                rgb_ref(56, 189, 248),
                rgb_ref(30, 41, 59),
                rgb_ref(147, 197, 253),
                rgb_ref(241, 245, 249),
                rgb_ref(226, 232, 240),
                rgb_ref(148, 163, 184),
            )
        } else {
            (
                rgb_ref(241, 245, 249),
                rgb_ref(203, 213, 225),
                rgb_ref(255, 255, 255),
                rgb_ref(37, 99, 235),
                rgb_ref(239, 246, 255),
                rgb_ref(30, 64, 175),
                rgb_ref(15, 23, 42),
                rgb_ref(30, 41, 59),
                rgb_ref(100, 116, 139),
            )
        };

    // 1. 外层画布底色、1px 卡片边框、内部卡片底色与顶部强调条
    fill_rect(
        dc.0,
        RECT {
            left: 0,
            top: 0,
            right: card_width,
            bottom: total_height,
        },
        outer_bg,
    );
    fill_rect(
        dc.0,
        RECT {
            left: outer_pad - 1,
            top: outer_pad - 1,
            right: card_width - outer_pad + 1,
            bottom: total_height - outer_pad + 1,
        },
        border_bg,
    );
    fill_rect(
        dc.0,
        RECT {
            left: outer_pad,
            top: outer_pad,
            right: card_width - outer_pad,
            bottom: total_height - outer_pad,
        },
        card_bg,
    );
    fill_rect(
        dc.0,
        RECT {
            left: outer_pad,
            top: outer_pad,
            right: card_width - outer_pad,
            bottom: outer_pad + 4,
        },
        accent,
    );

    let x0 = outer_pad + inner_pad;
    let x1 = card_width - outer_pad - inner_pad;
    let mut y = outer_pad + inner_pad;

    draw_text(
        dc.0,
        title_font.0,
        &clean_title,
        RECT {
            left: x0,
            top: y,
            right: x1,
            bottom: y + title_h + 4,
        },
        title_fg,
    );
    y += title_h + 12;

    fill_rect(
        dc.0,
        RECT {
            left: x0,
            top: y,
            right: x1,
            bottom: y + 1,
        },
        border_bg,
    );
    y += 15;

    if let Some(q_text) = clean_question.as_deref() {
        let q_box_bottom = y + q_h + 20;
        fill_rect(
            dc.0,
            RECT {
                left: x0,
                top: y,
                right: x1,
                bottom: q_box_bottom,
            },
            q_bg,
        );
        fill_rect(
            dc.0,
            RECT {
                left: x0,
                top: y,
                right: x0 + 3,
                bottom: q_box_bottom,
            },
            accent,
        );
        draw_text(
            dc.0,
            question_font.0,
            q_text,
            RECT {
                left: x0 + 12,
                top: y + 10,
                right: x1 - 8,
                bottom: q_box_bottom - 8,
            },
            q_fg,
        );
        y = q_box_bottom + 12;
    }

    let footer_top = total_height - outer_pad - inner_pad - 20;
    let body_bottom = (footer_top - 10).max(y + 32);
    draw_text(
        dc.0,
        body_font.0,
        &clean_body,
        RECT {
            left: x0,
            top: y,
            right: x1,
            bottom: body_bottom,
        },
        body_fg,
    );

    draw_text(
        dc.0,
        meta_font.0,
        "LINUX DO · AI 助手生成截图",
        RECT {
            left: x0,
            top: footer_top,
            right: x1,
            bottom: footer_top + 20,
        },
        meta_fg,
    );

    unsafe {
        let _ = GdiFlush();
        let _ = SelectObject(dc.0, prev_bmp);
    }

    let pixel_count = (card_width as usize) * (total_height as usize);
    let bgra = unsafe { std::slice::from_raw_parts(bits_ptr as *const u8, pixel_count * 4) };
    let mut rgba = vec![0u8; pixel_count * 4];
    // Win32 DrawTextW 会在 32 位 DIB 的 alpha 字节写入 0，必须强制归 255 确保 PNG 完全不透明。
    for (src, dst) in bgra
        .as_chunks::<4>()
        .0
        .iter()
        .zip(rgba.as_chunks_mut::<4>().0.iter_mut())
    {
        dst[0] = src[2];
        dst[1] = src[1];
        dst[2] = src[0];
        dst[3] = 255;
    }

    Ok((card_width as u32, total_height as u32, rgba))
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

    #[test]
    fn renders_ai_reply_card_with_opaque_rgba_pixels() {
        let (w, h, rgba) = render_ai_reply_card_rgba(
            "AI 总结与解答",
            Some("如何排查 302 重定向？"),
            "1. 检查默认 Redirect 策略\n- 使用控制跳转跟踪 Location\n- 保存各域 Cookie",
            false,
        )
        .expect("应成功渲染 AI 回复卡片");
        assert!(w >= 700 && h >= 180);
        assert_eq!(rgba.len(), (w * h * 4) as usize);
        assert!(rgba.as_chunks::<4>().0.iter().all(|px| px[3] == 255));

        let (dw, dh, dark_rgba) = render_ai_reply_card_rgba(
            "AI 翻译",
            None,
            "Hello world",
            true,
        )
        .expect("暗色主题卡片应正常渲染");
        assert_eq!(dw, w);
        assert!(dh >= 180);
        assert!(dark_rgba.as_chunks::<4>().0.iter().all(|px| px[3] == 255));
        assert_ne!(&rgba[0..16], &dark_rgba[0..16]);
    }

    #[test]
    fn atomic_write_file_same_dir_replaces_existing_and_cleans_tmp_on_failure() {
        let dir = std::env::temp_dir().join(format!(
            "linuxdo_atomic_write_{}",
            Uuid::new_v4().simple()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let target = dir.join("sample.png");

        atomic_write_file_same_dir(&target, b"first-bytes").unwrap();
        assert_eq!(std::fs::read(&target).unwrap(), b"first-bytes");

        atomic_write_file_same_dir(&target, b"replaced-bytes").unwrap();
        assert_eq!(std::fs::read(&target).unwrap(), b"replaced-bytes");

        // 确认无残留 .tmp 文件
        let leftovers: Vec<_> = std::fs::read_dir(&dir)
            .unwrap()
            .filter_map(|e| e.ok())
            .filter(|e| e.file_name().to_string_lossy().ends_with(".tmp"))
            .collect();
        assert!(leftovers.is_empty());

        // 若目标是个已存在目录，MoveFileExW / rename 必须失败且同目录临时文件被立即清理
        let blocking_dir = dir.join("occupied_dir");
        std::fs::create_dir_all(&blocking_dir).unwrap();
        assert!(atomic_write_file_same_dir(&blocking_dir, b"wont-land").is_err());
        let leftovers_after_fail: Vec<_> = std::fs::read_dir(&dir)
            .unwrap()
            .filter_map(|e| e.ok())
            .filter(|e| e.file_name().to_string_lossy().ends_with(".tmp"))
            .collect();
        assert!(leftovers_after_fail.is_empty());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn clipboard_dual_format_reports_partial_and_total_failures_explicitly() {
        let prepared =
            prepare_image_for_system_clipboard(b"PNG", 1, 1, &[255, 0, 0, 255]).unwrap();
        assert_eq!(prepared.dib_len(), 44);
        assert_eq!(prepared.png_len(), 3);

        let full = evaluate_dual_format_clipboard_write(Ok(()), Some(Ok(()))).unwrap();
        assert!(full.is_fully_written(true));
        assert!(full.partial_failure_message(true).is_none());

        let partial =
            evaluate_dual_format_clipboard_write(Ok(()), Some(Err(anyhow::anyhow!("PNG拒绝"))))
                .unwrap();
        assert!(partial.dib_written);
        assert!(!partial.png_written);
        assert!(!partial.is_fully_written(true));
        let msg = partial.partial_failure_message(true).unwrap();
        assert!(msg.contains("PNG"));

        let total = evaluate_dual_format_clipboard_write(
            Err(anyhow::anyhow!("DIB失败")),
            Some(Err(anyhow::anyhow!("PNG失败"))),
        );
        assert!(total.is_err());
    }

    #[test]
    fn move_file_no_replace_atomic_preserves_existing_target_on_collision() {
        let dir = std::env::temp_dir().join(format!(
            "linuxdo_no_replace_{}",
            Uuid::new_v4().simple()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let existing = dir.join("foo.zip");
        std::fs::write(&existing, b"existing-zip").unwrap();
        let tmp = dir.join(".tmp_upload.part");
        std::fs::write(&tmp, b"new-zip").unwrap();

        let err = move_file_no_replace_atomic(&tmp, &existing).unwrap_err();
        assert!(
            is_anyhow_io_kind(&err, std::io::ErrorKind::AlreadyExists),
            "collision must surface AlreadyExists, got: {err:#}"
        );
        assert_eq!(std::fs::read(&existing).unwrap(), b"existing-zip");
        assert!(tmp.exists(), "collision must leave source untouched for caller retry");

        let fallback_dst = dir.join("foo (1).zip");
        move_file_no_replace_atomic(&tmp, &fallback_dst).unwrap();
        assert_eq!(std::fs::read(&fallback_dst).unwrap(), b"new-zip");
        assert!(!tmp.exists());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn atomic_create_new_file_same_dir_rejects_overwrite_and_tolerates_tmp_cleanup_failure() {
        let dir = std::env::temp_dir().join(format!(
            "linuxdo_create_new_wal_{}",
            Uuid::new_v4().simple()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let dst = dir.join("wal_item.json");

        atomic_create_new_file_same_dir(&dst, b"first-wal").unwrap();
        assert_eq!(std::fs::read(&dst).unwrap(), b"first-wal");

        let collision = atomic_create_new_file_same_dir(&dst, b"second-wal").unwrap_err();
        assert!(is_anyhow_io_kind(&collision, std::io::ErrorKind::AlreadyExists));
        assert_eq!(std::fs::read(&dst).unwrap(), b"first-wal");

        let dst2 = dir.join("wal_cleanup_warn.json");
        atomic_create_new_file_same_dir_with_hooks(
            &dst2,
            b"published-despite-rm-err",
            |s, d| std::fs::hard_link(s, d),
            |_| Err(std::io::Error::new(std::io::ErrorKind::PermissionDenied, "locked tmp")),
        )
        .expect("hard_link 已成功时删除 tmp 失败应视为发布成功");
        assert_eq!(std::fs::read(&dst2).unwrap(), b"published-despite-rm-err");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn validate_local_export_file_path_enforces_whitelist_and_existence() {
        let dir = std::env::temp_dir().join(format!(
            "linuxdo_export_path_check_{}",
            Uuid::new_v4().simple()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let md = dir.join("topic.md");
        let html = dir.join("topic.html");
        let pdf = dir.join("topic.pdf");
        let exe = dir.join("bad.exe");
        let missing = dir.join("missing.md");
        std::fs::write(&md, b"# ok").unwrap();
        std::fs::write(&html, b"<html></html>").unwrap();
        std::fs::write(&pdf, b"%PDF-1.7").unwrap();
        std::fs::write(&exe, b"MZ").unwrap();

        assert!(validate_local_export_file_path(&md).is_ok());
        assert!(validate_local_export_file_path(&html).is_ok());
        assert!(validate_local_export_file_path(&pdf).is_ok());
        assert!(validate_local_export_file_path(&exe).is_err());
        assert!(validate_local_export_file_path(&missing).is_err());
        assert!(validate_local_export_file_path(Path::new("bad\npath.md")).is_err());

        let _ = std::fs::remove_dir_all(&dir);
    }
}
