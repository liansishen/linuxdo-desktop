//! 编辑器高复用纯函数：安全引用生成、文件扩展名提取、占位符安全替换、净字数统计、模板比对与图片压缩。
//!
//! 全部能力均为无副作用纯函数，供 `workspace.rs` 与其他界面模块调用，并附带完整单元测试。

#![allow(dead_code)]

use std::io::Cursor;

use image::{
    DynamicImage, ImageFormat, Rgb, RgbImage,
    codecs::{jpeg::JpegEncoder, png::PngDecoder, webp::WebPDecoder},
    imageops::FilterType,
};

const MAX_UPLOAD_IMAGE_DIMENSION: u32 = 1920;
const UPLOADING_PLACEHOLDER_PREFIX: &str = "<!-- uploading:";
const UPLOADING_PLACEHOLDER_SUFFIX: &str = "-->";

fn clamp_char_boundary(text: &str, idx: usize) -> usize {
    let mut cur = idx.min(text.len());
    while cur > 0 && !text.is_char_boundary(cur) {
        cur -= 1;
    }
    cur
}

fn escape_quote_header_attr(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut pending_space = false;
    for ch in raw.trim().chars() {
        match ch {
            '\r' | '\n' | '\t' => {
                if !out.is_empty() && !out.ends_with(' ') {
                    pending_space = true;
                }
            }
            c if c.is_control() => {}
            '\\' => {
                if pending_space {
                    out.push(' ');
                    pending_space = false;
                }
                out.push_str("\\\\");
            }
            '"' => {
                if pending_space {
                    out.push(' ');
                    pending_space = false;
                }
                out.push_str("\\\"");
            }
            ' ' => {
                if pending_space {
                    continue;
                }
                out.push(' ');
            }
            c => {
                if pending_space {
                    out.push(' ');
                    pending_space = false;
                }
                out.push(c);
            }
        }
    }
    out.trim().to_string()
}

fn detect_fence_open(trimmed_line: &str) -> Option<(u8, usize)> {
    let first = trimmed_line.as_bytes().first().copied()?;
    if first != b'`' && first != b'~' {
        return None;
    }
    let count = trimmed_line.bytes().take_while(|&b| b == first).count();
    if count < 3 {
        return None;
    }
    let info = &trimmed_line[count..];
    // CommonMark：反引号围栏的 info string 不能再包含反引号（否则为行内代码）
    if first == b'`' && info.contains('`') {
        return None;
    }
    Some((first, count))
}

fn is_fence_close(trimmed_line: &str, fence_char: u8, min_len: usize) -> bool {
    let count = trimmed_line.bytes().take_while(|&b| b == fence_char).count();
    count >= min_len && trimmed_line[count..].trim().is_empty()
}

fn is_partial_fence_close(trimmed_line: &str, fence_char: u8, min_len: usize) -> bool {
    let count = trimmed_line.bytes().take_while(|&b| b == fence_char).count();
    count > 0 && count < min_len && count == trimmed_line.len()
}

fn has_closing_fence_ahead(rest: &str, fence_char: u8, min_len: usize) -> bool {
    rest.lines()
        .any(|line| is_fence_close(line.trim_start(), fence_char, min_len))
}

/// 解析位于 `s` 开头的 `[quote]` / `[quote=...]` 标签，返回完整标签字节长度。
fn parse_quote_open_tag(s: &str) -> Option<usize> {
    let bytes = s.as_bytes();
    if bytes.len() < 7 || !bytes[..6].eq_ignore_ascii_case(b"[quote") {
        return None;
    }
    let next = bytes[6];
    if next != b']' && next != b'=' && !next.is_ascii_whitespace() {
        return None;
    }
    if next == b']' {
        return Some(7);
    }

    let mut i = 7;
    let mut in_quote: Option<u8> = None;
    let mut escaped = false;
    while i < bytes.len() {
        let b = bytes[i];
        if escaped {
            escaped = false;
            i += 1;
            continue;
        }
        if let Some(q) = in_quote {
            if b == b'\\' {
                escaped = true;
            } else if b == q {
                in_quote = None;
            }
            i += 1;
            continue;
        }
        match b {
            b'"' | b'\'' => {
                in_quote = Some(b);
                i += 1;
            }
            b']' => return Some(i + 1),
            b'\n' | b'\r' => return None,
            _ => {
                i += 1;
            }
        }
    }
    None
}

/// 解析位于 `s` 开头的 `[/quote]` 标签，返回完整标签字节长度。
fn parse_quote_close_tag(s: &str) -> Option<usize> {
    let bytes = s.as_bytes();
    if bytes.len() < 8 || !bytes[..7].eq_ignore_ascii_case(b"[/quote") {
        return None;
    }
    let mut i = 7;
    while i < bytes.len() && bytes[i].is_ascii_whitespace() {
        if bytes[i] == b'\n' || bytes[i] == b'\r' {
            return None;
        }
        i += 1;
    }
    if i < bytes.len() && bytes[i] == b']' {
        Some(i + 1)
    } else {
        None
    }
}

/// 判断 `s` 是否是被截断在半途的尾部 `[quote...` 或 `[/quote...` 残片。
fn is_incomplete_trailing_quote_tag(s: &str) -> bool {
    let bytes = s.as_bytes();
    if bytes.is_empty() || bytes[0] != b'[' || s.contains('\n') || s.contains('\r') {
        return false;
    }
    if bytes.len() <= 7 {
        let prefix = s.to_ascii_lowercase();
        return "[quote".starts_with(&prefix) || "[/quote".starts_with(&prefix);
    }
    if bytes[..6].eq_ignore_ascii_case(b"[quote") {
        return matches!(bytes[6], b'=' | b' ' | b'\t') && parse_quote_open_tag(s).is_none();
    }
    if bytes[..7].eq_ignore_ascii_case(b"[/quote") {
        return bytes[7..].iter().all(|b| b.is_ascii_whitespace());
    }
    false
}

/// 扫描行内代码反引号跨度（仅当当前行内存在等长闭合反引号时返回整体字节长度）。
fn scan_inline_code_span(s: &str) -> Option<usize> {
    let bytes = s.as_bytes();
    let ticks = bytes.iter().take_while(|&&b| b == b'`').count();
    if ticks == 0 {
        return None;
    }
    let mut i = ticks;
    while i < bytes.len() {
        if bytes[i] == b'`' {
            let run = bytes[i..].iter().take_while(|&&b| b == b'`').count();
            if run == ticks {
                return Some(i + run);
            }
            i += run;
        } else {
            i += 1;
        }
    }
    None
}

/// 构建安全合法的 Discourse `[quote="..."]...[/quote]` 引用块。
///
/// - 对 quote 头中的 `\`、`"` 与换行/控制字符做安全转义与清洗，防止属性注入或提前闭合；
/// - 当 `full == true` 时附带 `full:true` 属性；
/// - 按 Unicode 字符数 `max_chars` 安全截断（绝不切碎 UTF-8），自动清理尾部残缺 `[quote` 片段与残缺闭合围栏；
/// - 追踪代码块围栏（```` ``` ```` / `~~~`）与嵌套 `[quote]...[/quote]` 标签，自动补齐未闭合语法并过滤会提前破坏外层标签的多余 `[/quote]`。
pub(crate) fn build_safe_discourse_quote(
    username: &str,
    post_number: u32,
    topic_id: u64,
    content: &str,
    max_chars: usize,
    full: bool,
) -> String {
    let safe_user = escape_quote_header_attr(username);
    let header = if full {
        format!("[quote=\"{safe_user}, post:{post_number}, topic:{topic_id}, full:true\"]")
    } else {
        format!("[quote=\"{safe_user}, post:{post_number}, topic:{topic_id}\"]")
    };

    let normalized = content.replace("\r\n", "\n").replace('\r', "\n");
    let trimmed = normalized.trim();
    if max_chars == 0 || trimmed.is_empty() {
        return format!("{header}\n\n[/quote]\n\n");
    }

    let cut_byte = match trimmed.char_indices().nth(max_chars) {
        Some((idx, _)) => idx,
        None => trimmed.len(),
    };
    let was_truncated = cut_byte < trimmed.len();
    let slice = &trimmed[..cut_byte];

    let mut out = String::with_capacity(slice.len() + 32);
    let mut fence: Option<(u8, usize)> = None;
    let mut quote_depth = 0usize;

    let mut line_iter = slice.split_inclusive('\n').peekable();
    while let Some(raw_line) = line_iter.next() {
        let is_last_line = line_iter.peek().is_none();
        let has_nl = raw_line.ends_with('\n');
        let line_body = raw_line.strip_suffix('\n').unwrap_or(raw_line);
        let trimmed_start = line_body.trim_start();

        if let Some((f_ch, f_len)) = fence {
            if is_fence_close(trimmed_start, f_ch, f_len) {
                fence = None;
                out.push_str(raw_line);
                continue;
            }
            // 仅当截断确实发生在当前行内部（!has_nl）且原文本该行是合法闭合围栏时，丢弃半截行以由补齐逻辑输出完整围栏
            if was_truncated
                && is_last_line
                && !has_nl
                && is_partial_fence_close(trimmed_start, f_ch, f_len)
            {
                let line_start = cut_byte - raw_line.len();
                let orig_line = trimmed[line_start..].lines().next().unwrap_or("");
                if is_fence_close(orig_line.trim_start(), f_ch, f_len) {
                    break;
                }
            }
            out.push_str(raw_line);
            continue;
        }

        if let Some((f_ch, f_len)) = detect_fence_open(trimmed_start) {
            fence = Some((f_ch, f_len));
            out.push_str(raw_line);
            continue;
        }

        let mut i = 0usize;
        while i < line_body.len() {
            let rest = &line_body[i..];
            if rest.starts_with('`') {
                if let Some(span_len) = scan_inline_code_span(rest) {
                    out.push_str(&rest[..span_len]);
                    i += span_len;
                    continue;
                }
                let ticks = rest.bytes().take_while(|&b| b == b'`').count();
                out.push_str(&rest[..ticks]);
                i += ticks;
                continue;
            }

            if rest.starts_with('[') {
                if let Some(tag_len) = parse_quote_open_tag(rest) {
                    quote_depth += 1;
                    out.push_str(&rest[..tag_len]);
                    i += tag_len;
                    continue;
                }
                if let Some(tag_len) = parse_quote_close_tag(rest) {
                    if quote_depth > 0 {
                        quote_depth -= 1;
                        out.push_str(&rest[..tag_len]);
                    }
                    // quote_depth == 0 时丢弃多余 `[/quote]`，防止提前破坏外层引用块
                    i += tag_len;
                    continue;
                }
                if was_truncated && is_last_line && is_incomplete_trailing_quote_tag(rest) {
                    break;
                }
            }

            if let Some(ch) = rest.chars().next() {
                out.push(ch);
                i += ch.len_utf8();
            } else {
                break;
            }
        }

        if has_nl {
            out.push('\n');
        }
    }

    while out.ends_with('\n') {
        out.pop();
    }

    // 必须按栈序先闭合内层代码围栏，再闭合内层 `[quote]`，否则 `[/quote]` 会被代码围栏吞没
    if let Some((f_ch, f_len)) = fence {
        if !out.is_empty() {
            out.push('\n');
        }
        for _ in 0..f_len {
            out.push(f_ch as char);
        }
    }

    for _ in 0..quote_depth {
        if !out.is_empty() {
            out.push('\n');
        }
        out.push_str("[/quote]");
    }

    format!("{header}\n{out}\n[/quote]\n\n")
}

/// 安全提取文件名真实扩展名（转小写）。
///
/// 修复 `rsplit('.')` 对无扩展名文件（如 `"png"`）及点文件（如 `".gitignore"`）的误判：
/// 仅当剥离目录后存在非空主干（且非纯 `.`）及非空无空白扩展名时才返回 `Some(ext)`。
pub(crate) fn extract_file_extension(filename: &str) -> Option<String> {
    let trimmed = filename.trim();
    if trimmed.is_empty() {
        return None;
    }
    let base = trimmed.rsplit(['/', '\\']).next().unwrap_or(trimmed).trim();
    if base.is_empty() || base == "." || base == ".." {
        return None;
    }
    let dot_idx = base.rfind('.')?;
    let stem = &base[..dot_idx];
    let ext = &base[dot_idx + 1..];
    if stem.is_empty() || stem.chars().all(|c| c == '.') {
        return None;
    }
    if ext.is_empty() || ext.chars().any(char::is_whitespace) {
        return None;
    }
    Some(ext.to_ascii_lowercase())
}

/// 安全替换正文中的上传占位符，并同步重算 UTF-8 字符边界安全的字节光标位置。
///
/// - 若占位符不存在或为空，返回 `None`；
/// - 优先匹配 `{placeholder}\r\n` 与 `{placeholder}\n`（当 `replacement` 为空时连带移除多余换行）；
/// - 保证返回的 `new_cursor` 严格满足 `new_body.is_char_boundary(new_cursor) && new_cursor <= new_body.len()`。
pub(crate) fn replace_placeholder_safely(
    body: &str,
    placeholder: &str,
    replacement: &str,
    cursor_byte_offset: usize,
) -> Option<(String, usize)> {
    if placeholder.is_empty() {
        return None;
    }

    let target_crlf = format!("{placeholder}\r\n");
    let target_lf = format!("{placeholder}\n");

    let (match_idx, match_len, rep_owned) = if let Some(idx) = body.find(&target_crlf) {
        if replacement.is_empty() {
            (idx, target_crlf.len(), String::new())
        } else {
            (idx, target_crlf.len(), format!("{replacement}\r\n"))
        }
    } else if let Some(idx) = body.find(&target_lf) {
        if replacement.is_empty() {
            (idx, target_lf.len(), String::new())
        } else {
            (idx, target_lf.len(), format!("{replacement}\n"))
        }
    } else {
        let idx = body.find(placeholder)?;
        (idx, placeholder.len(), replacement.to_string())
    };

    let old_cursor = clamp_char_boundary(body, cursor_byte_offset);
    let mut new_body = String::with_capacity(body.len() - match_len + rep_owned.len());
    new_body.push_str(&body[..match_idx]);
    new_body.push_str(&rep_owned);
    new_body.push_str(&body[match_idx + match_len..]);

    let raw_new_cursor = if old_cursor <= match_idx {
        old_cursor
    } else if old_cursor <= match_idx + match_len {
        match_idx + rep_owned.len()
    } else {
        match_idx + rep_owned.len() + (old_cursor - (match_idx + match_len))
    };
    let safe_cursor = clamp_char_boundary(&new_body, raw_new_cursor);

    Some((new_body, safe_cursor))
}

fn find_uploading_placeholder_span(raw: &str, from: usize) -> Option<(usize, usize)> {
    let rel_start = raw[from..].find(UPLOADING_PLACEHOLDER_PREFIX)?;
    let start = from + rel_start;
    let after_prefix = start + UPLOADING_PLACEHOLDER_PREFIX.len();
    let line_end = raw[after_prefix..]
        .find(['\n', '\r'])
        .map_or(raw.len(), |idx| after_prefix + idx);
    let rel_end = raw[after_prefix..line_end].find(UPLOADING_PLACEHOLDER_SUFFIX)?;
    let end = after_prefix + rel_end + UPLOADING_PLACEHOLDER_SUFFIX.len();
    Some((start, end))
}

/// 判断文本中是否仍包含未完成的 `<!-- uploading:... -->` 占位符。
pub(crate) fn has_uploading_placeholder(raw: &str) -> bool {
    find_uploading_placeholder_span(raw, 0).is_some()
}

/// 安全移除文本中全部 `<!-- uploading:... -->` 占位符并整理占位符独占行或双空格残留。
pub(crate) fn strip_uploading_placeholders(raw: &str) -> String {
    let mut buf = raw.to_string();
    while let Some((span_start, span_end)) = find_uploading_placeholder_span(&buf, 0) {
        let line_start = buf[..span_start].rfind('\n').map_or(0, |idx| idx + 1);
        let line_end = buf[span_end..]
            .find('\n')
            .map_or(buf.len(), |idx| span_end + idx);
        let before_only_ws = buf[line_start..span_start]
            .chars()
            .all(|c| c == ' ' || c == '\t');
        let after_only_ws = buf[span_end..line_end]
            .chars()
            .all(|c| c == ' ' || c == '\t' || c == '\r');

        if before_only_ws && after_only_ws {
            if line_end < buf.len() {
                buf.replace_range(line_start..line_end + 1, "");
            } else if line_start > 0 {
                let mut remove_start = line_start - 1;
                if remove_start > 0 && buf.as_bytes()[remove_start - 1] == b'\r' {
                    remove_start -= 1;
                }
                buf.replace_range(remove_start..line_end, "");
            } else {
                buf.replace_range(line_start..line_end, "");
            }
        } else {
            let prev_space = span_start > line_start && buf.as_bytes()[span_start - 1] == b' ';
            let next_space = span_end < line_end && buf.as_bytes()[span_end] == b' ';
            let at_line_tail = buf[span_end..line_end]
                .chars()
                .all(|c| c == '\r' || c == ' ' || c == '\t');

            if prev_space && next_space {
                buf.replace_range(span_start..span_end + 1, "");
            } else if prev_space && at_line_tail {
                buf.replace_range(span_start - 1..span_end, "");
            } else {
                buf.replace_range(span_start..span_end, "");
            }
        }
    }
    buf
}

fn strip_nested_quote_blocks(raw: &str) -> String {
    let bytes = raw.as_bytes();
    let mut stack: Vec<usize> = Vec::new();
    let mut closed_ranges: Vec<(usize, usize)> = Vec::new();
    let mut top_fence: Option<(u8, usize)> = None;
    let mut inner_fence: Option<(u8, usize)> = None;
    let mut i = 0usize;
    let mut at_line_start = true;

    while i < bytes.len() {
        if at_line_start {
            let line_end = raw[i..].find('\n').map_or(bytes.len(), |idx| i + idx);
            let line = raw[i..line_end].strip_suffix('\r').unwrap_or(&raw[i..line_end]);
            let trimmed = line.trim_start();

            if stack.is_empty() {
                if let Some((fc, flen)) = top_fence {
                    if is_fence_close(trimmed, fc, flen) {
                        top_fence = None;
                    }
                    i = if line_end < bytes.len() { line_end + 1 } else { line_end };
                    at_line_start = true;
                    continue;
                }
                if let Some((fc, flen)) = detect_fence_open(trimmed) {
                    top_fence = Some((fc, flen));
                    i = if line_end < bytes.len() { line_end + 1 } else { line_end };
                    at_line_start = true;
                    continue;
                }
            } else {
                if let Some((fc, flen)) = inner_fence {
                    if is_fence_close(trimmed, fc, flen) {
                        inner_fence = None;
                    }
                    i = if line_end < bytes.len() { line_end + 1 } else { line_end };
                    at_line_start = true;
                    continue;
                }
                if let Some((fc, flen)) = detect_fence_open(trimmed) {
                    let ahead = if line_end < bytes.len() {
                        &raw[line_end + 1..]
                    } else {
                        ""
                    };
                    // 仅当 quote 内围栏在后文有合法闭合时才忽略其中标签，防止未闭合围栏吞掉 `[/quote]`
                    if has_closing_fence_ahead(ahead, fc, flen) {
                        inner_fence = Some((fc, flen));
                        i = if line_end < bytes.len() { line_end + 1 } else { line_end };
                        at_line_start = true;
                        continue;
                    }
                }
            }
            at_line_start = false;
        }

        if bytes[i] == b'\n' {
            at_line_start = true;
            i += 1;
            continue;
        }

        let rest = &raw[i..];
        if bytes[i] == b'`' && stack.is_empty() {
            let line_end = rest.find('\n').unwrap_or(rest.len());
            if let Some(span_len) = scan_inline_code_span(&rest[..line_end]) {
                i += span_len;
                continue;
            }
            let ticks = rest.bytes().take_while(|&b| b == b'`').count();
            i += ticks;
            continue;
        }

        if bytes[i] == b'[' {
            if let Some(tag_len) = parse_quote_open_tag(rest) {
                stack.push(i);
                i += tag_len;
                continue;
            }
            if let Some(tag_len) = parse_quote_close_tag(rest) {
                if let Some(start) = stack.pop() {
                    closed_ranges.push((start, i + tag_len));
                }
                i += tag_len;
                continue;
            }
        }

        if let Some(ch) = rest.chars().next() {
            i += ch.len_utf8();
        } else {
            break;
        }
    }

    if closed_ranges.is_empty() {
        return raw.to_string();
    }

    closed_ranges.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| b.1.cmp(&a.1)));
    let mut merged: Vec<(usize, usize)> = Vec::new();
    for (s, e) in closed_ranges {
        if let Some(last) = merged.last_mut()
            && s <= last.1
        {
            if e > last.1 {
                last.1 = e;
            }
            continue;
        }
        merged.push((s, e));
    }

    let mut out = String::with_capacity(raw.len());
    let mut cursor = 0usize;
    for (s, e) in merged {
        if s > cursor {
            out.push_str(&raw[cursor..s]);
        }
        cursor = e;
    }
    if cursor < raw.len() {
        out.push_str(&raw[cursor..]);
    }
    out
}

/// 统计帖子有效净字符数：剥离嵌套 `[quote...]...[/quote]` 块与 `<!-- uploading:... -->` 占位符后按 `trim().chars().count()` 计算。
pub(crate) fn effective_post_char_count(raw: &str) -> usize {
    let without_quotes = strip_nested_quote_blocks(raw);
    let without_placeholders = strip_uploading_placeholders(&without_quotes);
    without_placeholders.trim().chars().count()
}

fn normalize_newlines_and_trim(s: &str) -> String {
    s.replace("\r\n", "\n").replace('\r', "\n").trim().to_string()
}

/// 归一化换行符（`\r\n` / `\r` -> `\n`）并 `trim()` 后，判断当前正文是否仍与套用的分类模板完全一致。
pub(crate) fn is_unmodified_topic_template(body: &str, applied_template: Option<&str>) -> bool {
    let Some(tpl) = applied_template else {
        return false;
    };
    let norm_tpl = normalize_newlines_and_trim(tpl);
    if norm_tpl.is_empty() {
        return false;
    }
    normalize_newlines_and_trim(body) == norm_tpl
}

fn dynamic_image_to_opaque_rgb8(img: DynamicImage) -> RgbImage {
    match img {
        DynamicImage::ImageRgb8(rgb) => rgb,
        DynamicImage::ImageLuma8(_) | DynamicImage::ImageLuma16(_) | DynamicImage::ImageRgb16(_) => {
            img.to_rgb8()
        }
        other => {
            let rgba = other.to_rgba8();
            let (w, h) = rgba.dimensions();
            let mut rgb = RgbImage::new(w, h);
            for (x, y, px) in rgba.enumerate_pixels() {
                let [r, g, b, a] = px.0;
                if a == 255 {
                    rgb.put_pixel(x, y, Rgb([r, g, b]));
                } else if a == 0 {
                    rgb.put_pixel(x, y, Rgb([255, 255, 255]));
                } else {
                    let alpha = u16::from(a);
                    let inv = 255 - alpha;
                    let out_r = ((u16::from(r) * alpha + 255 * inv) / 255) as u8;
                    let out_g = ((u16::from(g) * alpha + 255 * inv) / 255) as u8;
                    let out_b = ((u16::from(b) * alpha + 255 * inv) / 255) as u8;
                    rgb.put_pixel(x, y, Rgb([out_r, out_g, out_b]));
                }
            }
            rgb
        }
    }
}

fn rename_to_jpeg_filename(filename: &str) -> String {
    let trimmed = filename.trim();
    if trimmed.is_empty() {
        return "image.jpg".to_string();
    }
    if let Some(ext) = extract_file_extension(trimmed) {
        if ext == "jpg" || ext == "jpeg" {
            return trimmed.to_string();
        }
        if let Some(dot_idx) = trimmed.rfind('.') {
            return format!("{}.jpg", &trimmed[..dot_idx]);
        }
    }
    format!("{trimmed}.jpg")
}

fn finish_decode_if_exceeds<D: image::ImageDecoder>(
    decoder: D,
    raw_len: usize,
    max_bytes: Option<usize>,
) -> Option<DynamicImage> {
    let (w, h) = decoder.dimensions();
    let exceeds_dim = w > MAX_UPLOAD_IMAGE_DIMENSION || h > MAX_UPLOAD_IMAGE_DIMENSION;
    let exceeds_size = max_bytes.is_some_and(|limit| raw_len > limit);
    if !exceeds_dim && !exceeds_size {
        return None;
    }
    DynamicImage::from_decoder(decoder).ok()
}

fn decode_static_image_if_needs_compression(
    bytes: &[u8],
    fmt: ImageFormat,
    max_bytes: Option<usize>,
) -> Option<DynamicImage> {
    match fmt {
        ImageFormat::Png => {
            let decoder = PngDecoder::new(Cursor::new(bytes)).ok()?;
            if decoder.is_apng().unwrap_or(false) {
                return None;
            }
            finish_decode_if_exceeds(decoder, bytes.len(), max_bytes)
        }
        ImageFormat::WebP => {
            let decoder = WebPDecoder::new(Cursor::new(bytes)).ok()?;
            if decoder.has_animation() {
                return None;
            }
            finish_decode_if_exceeds(decoder, bytes.len(), max_bytes)
        }
        ImageFormat::Jpeg => {
            let decoder = image::ImageReader::with_format(Cursor::new(bytes), ImageFormat::Jpeg)
                .into_decoder()
                .ok()?;
            finish_decode_if_exceeds(decoder, bytes.len(), max_bytes)
        }
        _ => None,
    }
}

/// 若图片超过 `1920px` 或超过 `max_kb`，对非动图 PNG / JPEG / WebP 执行等比缩放与 JPEG 压缩。
///
/// 仅当压缩成功且新字节数严格小于原始字节数时采用，返回 `(新文件名, "image/jpeg", 新字节, true)`；
/// 对动图（GIF / APNG / 动图 WebP）、不支持格式或压缩后未变小的情况原样返回 `(filename, content_type, bytes, false)`。
pub(crate) fn maybe_compress_image_bytes(
    filename: &str,
    content_type: &str,
    bytes: Vec<u8>,
    max_kb: Option<u64>,
) -> (String, String, Vec<u8>, bool) {
    let ext = extract_file_extension(filename);
    let ct_lower = content_type.trim().to_ascii_lowercase();
    if ext.as_deref() == Some("gif")
        || ext.as_deref() == Some("svg")
        || ct_lower == "image/gif"
        || ct_lower == "image/svg+xml"
        || bytes.is_empty()
    {
        return (filename.to_string(), content_type.to_string(), bytes, false);
    }

    let Ok(detected_fmt) = image::guess_format(&bytes) else {
        return (filename.to_string(), content_type.to_string(), bytes, false);
    };

    let max_bytes = max_kb
        .filter(|&kb| kb > 0)
        .map(|kb| (kb as usize).saturating_mul(1024));

    let Some(decoded_img) = decode_static_image_if_needs_compression(&bytes, detected_fmt, max_bytes)
    else {
        return (filename.to_string(), content_type.to_string(), bytes, false);
    };

    let (w, h) = (decoded_img.width(), decoded_img.height());
    let resized = if w > MAX_UPLOAD_IMAGE_DIMENSION || h > MAX_UPLOAD_IMAGE_DIMENSION {
        decoded_img.resize(
            MAX_UPLOAD_IMAGE_DIMENSION,
            MAX_UPLOAD_IMAGE_DIMENSION,
            FilterType::Triangle,
        )
    } else {
        decoded_img
    };

    let rgb = dynamic_image_to_opaque_rgb8(resized);
    let qualities: &[u8] = if max_bytes.is_some() {
        &[85, 75, 65, 50]
    } else {
        &[85]
    };

    let mut best: Option<Vec<u8>> = None;
    for &q in qualities {
        let mut buf = Vec::new();
        let mut encoder = JpegEncoder::new_with_quality(&mut buf, q);
        if encoder.encode_image(&rgb).is_ok() {
            let fits = max_bytes.is_none_or(|limit| buf.len() <= limit);
            if best.as_ref().is_none_or(|prev| buf.len() < prev.len()) {
                best = Some(buf);
            }
            if fits {
                break;
            }
        }
    }

    let Some(compressed) = best else {
        return (filename.to_string(), content_type.to_string(), bytes, false);
    };
    if compressed.len() >= bytes.len() {
        return (filename.to_string(), content_type.to_string(), bytes, false);
    }

    (
        rename_to_jpeg_filename(filename),
        "image/jpeg".to_string(),
        compressed,
        true,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::{ImageBuffer, Rgba, RgbaImage, codecs::gif::GifEncoder, Frame};

    #[test]
    fn quote_escapes_header_attrs_and_supports_full_flag() {
        let q1 = build_safe_discourse_quote(
            "alice\"evil\\user\r\nline2",
            12,
            345,
            "正文内容",
            240,
            false,
        );
        assert!(q1.starts_with(
            "[quote=\"alice\\\"evil\\\\user line2, post:12, topic:345\"]\n正文内容\n[/quote]\n\n"
        ));

        let q2 = build_safe_discourse_quote("bob", 1, 99, "完整引文", 240, true);
        assert_eq!(
            q2,
            "[quote=\"bob, post:1, topic:99, full:true\"]\n完整引文\n[/quote]\n\n"
        );
    }

    #[test]
    fn quote_truncates_utf8_and_closes_code_fences_and_nested_quotes() {
        // UTF-8 多字节字符 + 未闭合反引号代码块
        let content = "你好世界\n```rust\nfn main() {\n    println!(\"你好\");\n}\n```";
        let q = build_safe_discourse_quote("alice", 1, 2, content, 20, false);
        assert!(q.contains("```rust\n"));
        assert_eq!(q.matches("```").count(), 2);
        assert_eq!(q.matches("[/quote]").count(), 1);

        // 波浪线围栏 + 嵌套 quote
        let nested = "[quote=\"bob, post:2, topic:2\"]\n~~~py\nprint(\"[/quote]\")\n~~~\n[/quote]";
        let q_nested = build_safe_discourse_quote("alice", 5, 2, nested, 46, false);
        assert!(q_nested.contains("~~~py"));
        assert!(q_nested.contains("\n~~~\n[/quote]\n[/quote]"));
        assert_eq!(q_nested.matches("[quote").count(), 2);
        assert_eq!(q_nested.matches("[/quote]").count(), 2);

        // 过滤多余的 `[/quote]`，防止提前破坏外层引用块
        let malicious = "前置 [/quote] 后置";
        let q_mal = build_safe_discourse_quote("mallory", 3, 7, malicious, 200, false);
        assert_eq!(q_mal.matches("[quote").count(), 1);
        assert_eq!(q_mal.matches("[/quote]").count(), 1);
        assert!(q_mal.contains("前置  后置"));
    }

    #[test]
    fn quote_drops_truncated_half_bbcode_and_partial_closing_fence() {
        let content = "前缀\n[quote=\"bob, post:2, topic:1\"]\n正文\n[/quote]";
        let cut_mid_tag = "前缀\n[quote=\"bob".chars().count();
        let q = build_safe_discourse_quote("alice", 1, 1, content, cut_mid_tag, false);
        assert!(!q.contains("[quote=\"bob"));
        assert_eq!(q.matches("[quote").count(), 1);
        assert_eq!(q.matches("[/quote]").count(), 1);

        let fence_content = "```rust\nlet a = 1;\n```";
        let cut_mid_close = "```rust\nlet a = 1;\n``".chars().count();
        let q_fence = build_safe_discourse_quote("alice", 1, 1, fence_content, cut_mid_close, false);
        assert_eq!(
            q_fence,
            "[quote=\"alice, post:1, topic:1\"]\n```rust\nlet a = 1;\n```\n[/quote]\n\n"
        );

        // 单行闭合 ```inline``` 不应被误判为未闭合代码块
        let inline_code = "使用 ```inline``` 代码后";
        let q_inline = build_safe_discourse_quote("alice", 2, 1, inline_code, 100, false);
        assert_eq!(q_inline.matches("```").count(), 2);

        // 四反引号围栏内包含三反引号不应提前闭合
        let four_ticks = "````md\n```\ncode\n```\n";
        let q_four = build_safe_discourse_quote("alice", 3, 1, four_ticks, 100, false);
        assert!(q_four.ends_with("\n````\n[/quote]\n\n"));

        // 截断恰好落在换行符后（has_nl == true）且包含全角空格缩进时绝不发生 UTF-8 边界 panic 或偏移错位
        let fullwidth_indent = "```\n\u{3000}``\nhello";
        let q_fw = build_safe_discourse_quote("alice", 4, 1, fullwidth_indent, 8, false);
        assert_eq!(
            q_fw,
            "[quote=\"alice, post:4, topic:1\"]\n```\n\u{3000}``\n```\n[/quote]\n\n"
        );

        let ascii_nl_cut = "```\n``\nhello";
        let q_ascii_nl = build_safe_discourse_quote("alice", 5, 1, ascii_nl_cut, 7, false);
        assert_eq!(
            q_ascii_nl,
            "[quote=\"alice, post:5, topic:1\"]\n```\n``\n```\n[/quote]\n\n"
        );

        // 带全角空格缩进且确实在闭合围栏行中被截断时，仍能安全清理半截行并补齐完整围栏
        let fw_real_close = "```\n\u{3000}```\nhello";
        let q_fw_real = build_safe_discourse_quote("alice", 6, 1, fw_real_close, 7, false);
        assert_eq!(
            q_fw_real,
            "[quote=\"alice, post:6, topic:1\"]\n```\n```\n[/quote]\n\n"
        );
    }

    #[test]
    fn extract_file_extension_rejects_bare_names_and_dotfiles() {
        assert_eq!(extract_file_extension("png"), None);
        assert_eq!(extract_file_extension(".gitignore"), None);
        assert_eq!(extract_file_extension(".env"), None);
        assert_eq!(extract_file_extension(".."), None);
        assert_eq!(extract_file_extension("."), None);
        assert_eq!(extract_file_extension("..txt"), None);
        assert_eq!(extract_file_extension("file."), None);
        assert_eq!(extract_file_extension("dir.png/readme"), None);
        assert_eq!(extract_file_extension("dir.png\\readme"), None);
        assert_eq!(extract_file_extension("photo.PNG"), Some("png".to_string()));
        assert_eq!(extract_file_extension("a..png"), Some("png".to_string()));
        assert_eq!(
            extract_file_extension("archive.tar.GZ "),
            Some("gz".to_string())
        );
        assert_eq!(
            extract_file_extension(".config.json"),
            Some("json".to_string())
        );
    }

    #[test]
    fn placeholder_helpers_preserve_utf8_cursor_and_clean_up_drafts() {
        let body = "你好世界\n<!-- uploading:1:图.png -->\n结尾🎉文字";
        let placeholder = "<!-- uploading:1:图.png -->";
        // 光标位于结尾 🎉 之后的“文字”之间
        let cursor_after_emoji = body.find("文字").unwrap();
        let (new_body, new_cursor) =
            replace_placeholder_safely(body, placeholder, "![图|10x10](upload://abc)", cursor_after_emoji)
                .unwrap();
        assert_eq!(
            new_body,
            "你好世界\n![图|10x10](upload://abc)\n结尾🎉文字"
        );
        assert!(new_body.is_char_boundary(new_cursor));
        assert_eq!(&new_body[new_cursor..], "文字");

        // 光标落在多字节占位符中间时自动落到替换文本末尾（严格位于字符边界）
        let mid_placeholder_cursor = body.find("图").unwrap() + 1; // 故意传入非边界偏移
        let (cleared, cleared_cursor) =
            replace_placeholder_safely(body, placeholder, "", mid_placeholder_cursor).unwrap();
        assert_eq!(cleared, "你好世界\n结尾🎉文字");
        assert!(cleared.is_char_boundary(cleared_cursor));
        assert_eq!(&cleared[cleared_cursor..], "结尾🎉文字");

        // 剥离与检测占位符
        let raw_draft = "第一段\n<!-- uploading:1:a.png -->\n第二段 <!-- uploading:2:b.png --> 第三段\n<!-- uploading:3:c.png -->";
        assert!(has_uploading_placeholder(raw_draft));
        let stripped = strip_uploading_placeholders(raw_draft);
        assert!(!has_uploading_placeholder(&stripped));
        assert_eq!(stripped, "第一段\n第二段 第三段");
        assert!(!has_uploading_placeholder("普通文本 <!-- normal -->"));
        // 未闭合占位符不跨行吞噬正文
        let broken = "<!-- uploading:1:unclosed\n保留正文\n<!-- normal -->";
        assert!(!has_uploading_placeholder(broken));
        assert_eq!(strip_uploading_placeholders(broken), broken);
        assert!(replace_placeholder_safely(body, "", "x", 0).is_none());
        assert!(replace_placeholder_safely(body, "<!-- missing -->", "x", 0).is_none());
    }

    #[test]
    fn effective_post_char_count_strips_nested_quotes_and_placeholders() {
        let raw = concat!(
            "[QUOTE=\"alice, post:1, topic:2\"]\n",
            "被引用内容\n",
            "[quote=\"bob, post:0, topic:2\"]\n",
            "更深层引用\n",
            "[/quote]\n",
            "[/quote]\n\n",
            "<!-- uploading:1:pic.png -->\n",
            "  你好123  "
        );
        assert_eq!(effective_post_char_count(raw), 5);

        // 仅引用与占位符时净字数为 0
        let empty_effective = "[quote=\"a\"]\n很长很长的引用内容\n[/quote]\n<!-- uploading:9:x.jpg -->\n  ";
        assert_eq!(effective_post_char_count(empty_effective), 0);

        // 顶层代码块内的 [quote] 文本应计入有效字符
        let code_example = "```bbcode\n[quote]ex[/quote]\n```";
        assert_eq!(effective_post_char_count(code_example), code_example.chars().count());

        // 引用块内部包含已闭合代码块且内含 [/quote] 示例时仍完整剥离外层引用
        let quote_with_code = "[quote=\"a\"]\n```js\nconst s = \"[/quote]\";\n```\n[/quote]\n实打实";
        assert_eq!(effective_post_char_count(quote_with_code), 3);
    }

    #[test]
    fn topic_template_comparison_normalizes_crlf_and_whitespace() {
        assert!(is_unmodified_topic_template(
            "## 问题\n\n描述内容\n",
            Some("  ## 问题\r\n\r\n描述内容\r\n  "),
        ));
        assert!(!is_unmodified_topic_template(
            "## 问题\n\n已补充我的说明",
            Some("## 问题\r\n\r\n描述内容"),
        ));
        assert!(!is_unmodified_topic_template("内容", None));
        assert!(!is_unmodified_topic_template("", Some("   \r\n ")));
    }

    #[test]
    fn compress_image_resizes_oversized_png_and_skips_gif_and_small_png() {
        // 1. 小尺寸无超限 PNG 原样返回
        let small_rgba = RgbaImage::from_fn(32, 32, |x, y| {
            Rgba([(x * 7) as u8, (y * 7) as u8, 120, 255])
        });
        let mut small_png = Vec::new();
        DynamicImage::ImageRgba8(small_rgba)
            .write_to(&mut Cursor::new(&mut small_png), ImageFormat::Png)
            .unwrap();
        let orig_small_len = small_png.len();
        let (name1, mime1, bytes1, changed1) =
            maybe_compress_image_bytes("small.png", "image/png", small_png, Some(512));
        assert!(!changed1);
        assert_eq!(name1, "small.png");
        assert_eq!(mime1, "image/png");
        assert_eq!(bytes1.len(), orig_small_len);

        // 2. 超 1920px 的带噪点大图 PNG 缩放并压缩为更小的 JPEG（含透明通道白底合成）
        let big_rgba = RgbaImage::from_fn(2200, 1200, |x, y| {
            let v = ((x.wrapping_mul(17) ^ y.wrapping_mul(31)) & 0xff) as u8;
            let a = if x < 100 { 0 } else { 255 };
            Rgba([v, v.wrapping_add(40), v.wrapping_add(90), a])
        });
        let mut big_png = Vec::new();
        DynamicImage::ImageRgba8(big_rgba)
            .write_to(&mut Cursor::new(&mut big_png), ImageFormat::Png)
            .unwrap();
        let orig_big_len = big_png.len();
        let (name2, mime2, bytes2, changed2) =
            maybe_compress_image_bytes("screenshot.PNG", "image/png", big_png, None);
        assert!(changed2);
        assert_eq!(name2, "screenshot.jpg");
        assert_eq!(mime2, "image/jpeg");
        assert!(bytes2.len() < orig_big_len);
        let decoded = image::load_from_memory(&bytes2).unwrap();
        assert!(decoded.width() <= 1920 && decoded.height() <= 1920);
        assert_eq!(decoded.width(), 1920);
        // 透明区域应合成为白底而非黑底
        let top_left = decoded.to_rgb8().get_pixel(0, 0).0;
        assert!(top_left[0] > 240 && top_left[1] > 240 && top_left[2] > 240);

        // 2b. 未超 1920px 但超过 max_kb 的 PNG 也应压缩为 JPEG
        let noisy_mid = RgbaImage::from_fn(400, 400, |x, y| {
            let v = ((x.wrapping_mul(29) ^ y.wrapping_mul(53)) & 0xff) as u8;
            Rgba([v, v.wrapping_add(70), v.wrapping_add(130), 255])
        });
        let mut mid_png = Vec::new();
        DynamicImage::ImageRgba8(noisy_mid)
            .write_to(&mut Cursor::new(&mut mid_png), ImageFormat::Png)
            .unwrap();
        let orig_mid_len = mid_png.len();
        assert!(orig_mid_len > 20 * 1024);
        let (name_mid, mime_mid, bytes_mid, changed_mid) =
            maybe_compress_image_bytes("mid.png", "image/png", mid_png, Some(20));
        assert!(changed_mid);
        assert_eq!(name_mid, "mid.jpg");
        assert_eq!(mime_mid, "image/jpeg");
        assert!(bytes_mid.len() < orig_mid_len);

        // 2c. 超 1920px 的 JPEG 保持 .jpg 后缀与 image/jpeg 并缩小尺寸
        let big_rgb = RgbImage::from_fn(2100, 1050, |x, y| {
            let v = ((x.wrapping_mul(13) ^ y.wrapping_mul(23)) & 0xff) as u8;
            Rgb([v, v.wrapping_add(50), v.wrapping_add(110)])
        });
        let mut big_jpg = Vec::new();
        JpegEncoder::new_with_quality(&mut big_jpg, 98)
            .encode_image(&big_rgb)
            .unwrap();
        let orig_jpg_len = big_jpg.len();
        let (name_jpg, mime_jpg, bytes_jpg, changed_jpg) =
            maybe_compress_image_bytes("photo.jpg", "image/jpeg", big_jpg, None);
        assert!(changed_jpg);
        assert_eq!(name_jpg, "photo.jpg");
        assert_eq!(mime_jpg, "image/jpeg");
        assert!(bytes_jpg.len() < orig_jpg_len);
        let decoded_jpg = image::load_from_memory(&bytes_jpg).unwrap();
        assert_eq!(decoded_jpg.width(), 1920);
        assert_eq!(decoded_jpg.height(), 960);

        // 2d. 超 1920px 的静态平滑渐变 WebP 缩放并转为更小的 JPEG
        let big_webp_rgb = RgbImage::from_fn(2000, 1000, |x, y| {
            let r = ((x * 255) / 2000) as u8;
            let g = ((y * 255) / 1000) as u8;
            let b = (((x + y) / 12) & 0xff) as u8;
            Rgb([r, g, b])
        });
        let mut big_webp = Vec::new();
        DynamicImage::ImageRgb8(big_webp_rgb)
            .write_to(&mut Cursor::new(&mut big_webp), ImageFormat::WebP)
            .unwrap();
        let orig_webp_len = big_webp.len();
        let (name_webp, mime_webp, bytes_webp, changed_webp) =
            maybe_compress_image_bytes("pic.webp", "image/webp", big_webp, None);
        assert!(changed_webp);
        assert_eq!(name_webp, "pic.jpg");
        assert_eq!(mime_webp, "image/jpeg");
        assert!(bytes_webp.len() < orig_webp_len);
        let decoded_webp = image::load_from_memory(&bytes_webp).unwrap();
        assert_eq!(decoded_webp.width(), 1920);
        assert_eq!(decoded_webp.height(), 960);

        // 2e. 若压缩成 JPEG 后体积反而更大（如极简纯色大图 PNG），应保留原图并返回 false
        let solid_png_rgba = RgbaImage::from_pixel(2000, 2000, Rgba([12, 34, 56, 255]));
        let mut solid_png = Vec::new();
        DynamicImage::ImageRgba8(solid_png_rgba)
            .write_to(&mut Cursor::new(&mut solid_png), ImageFormat::Png)
            .unwrap();
        let orig_solid_len = solid_png.len();
        let (name_solid, mime_solid, bytes_solid, changed_solid) =
            maybe_compress_image_bytes("solid.png", "image/png", solid_png, None);
        assert!(!changed_solid);
        assert_eq!(name_solid, "solid.png");
        assert_eq!(mime_solid, "image/png");
        assert_eq!(bytes_solid.len(), orig_solid_len);

        // 3. GIF 动图原样跳过
        let mut gif_bytes = Vec::new();
        {
            let mut enc = GifEncoder::new(&mut gif_bytes);
            let f1 = Frame::new(ImageBuffer::from_pixel(10, 10, Rgba([255, 0, 0, 255])));
            let f2 = Frame::new(ImageBuffer::from_pixel(10, 10, Rgba([0, 255, 0, 255])));
            enc.encode_frames([f1, f2]).unwrap();
        }
        let orig_gif_len = gif_bytes.len();
        let (name3, mime3, bytes3, changed3) =
            maybe_compress_image_bytes("anim.gif", "image/gif", gif_bytes, Some(0));
        assert!(!changed3);
        assert_eq!(name3, "anim.gif");
        assert_eq!(mime3, "image/gif");
        assert_eq!(bytes3.len(), orig_gif_len);

        // 4. 非图片数据原样返回
        let (name4, mime4, bytes4, changed4) =
            maybe_compress_image_bytes("notes.txt", "text/plain", b"hello".to_vec(), Some(1));
        assert!(!changed4);
        assert_eq!(name4, "notes.txt");
        assert_eq!(mime4, "text/plain");
        assert_eq!(bytes4, b"hello");
    }
}
