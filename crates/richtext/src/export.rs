//! 话题导出为 Markdown 与自包含离线 HTML 的纯函数渲染引擎。

use std::collections::{HashMap, HashSet};

use base64::{Engine as _, engine::general_purpose::STANDARD as BASE64_STANDARD};
use url::Url;

use crate::html::{
    absolutize_attr, decode_basic_entities, extract_attr, strip_common_html_noise,
};

/// 导出文档格式。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum TopicExportFormat {
    #[default]
    Markdown,
    Html,
    Pdf,
}

impl TopicExportFormat {
    pub fn extension(self) -> &'static str {
        match self {
            Self::Markdown => "md",
            Self::Html => "html",
            Self::Pdf => "pdf",
        }
    }

    pub fn display_name(self) -> &'static str {
        match self {
            Self::Markdown => "Markdown",
            Self::Html => "HTML",
            Self::Pdf => "PDF",
        }
    }
}

/// 导出楼层范围。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum TopicExportScope {
    #[default]
    FirstPostOnly,
    OpOnly,
    LoadedPosts,
    AllPosts,
}

/// 导出话题级元数据快照。
#[derive(Debug, Clone, Default)]
pub struct TopicExportMeta {
    pub topic_id: u64,
    pub title: String,
    pub slug: String,
    pub site_base_url: String,
    pub category_name: Option<String>,
    pub tags: Vec<String>,
    pub author_username: Option<String>,
    pub created_at: String,
    pub exported_at_iso: String,
}

impl TopicExportMeta {
    /// 生成话题规范 Web URL（兼容不同站点域名）。
    pub fn topic_url(&self) -> String {
        let base = self.site_base_url.trim_end_matches('/');
        let slug = self.slug.trim().trim_matches('/');
        if slug.is_empty() {
            format!("{base}/t/{}", self.topic_id)
        } else {
            format!("{base}/t/{slug}/{}", self.topic_id)
        }
    }
}

/// 导出所需的单楼层输入快照。
#[derive(Debug, Clone, Default)]
pub struct ExportPostInput {
    pub id: u64,
    pub post_number: u32,
    pub username: String,
    pub display_name: Option<String>,
    pub created_at: String,
    pub updated_at: String,
    pub reply_to_post_number: Option<u32>,
    pub reply_to_username: Option<String>,
    pub like_count: u32,
    pub cooked: String,
    pub raw: Option<String>,
}

/// 导出渲染可选项。
#[derive(Debug, Clone)]
pub struct TopicExportOptions {
    pub include_frontmatter: bool,
    pub html_embed_images: bool,
    pub html_dark_auto: bool,
    pub pdf_embed_images: bool,
}

impl Default for TopicExportOptions {
    fn default() -> Self {
        Self {
            include_frontmatter: false,
            html_embed_images: false,
            html_dark_auto: true,
            pdf_embed_images: true,
        }
    }
}

/// 离线内嵌到 HTML 的图片资源（已经过 MIME 魔数校验）。
#[derive(Debug, Clone)]
pub struct EmbeddedImageAsset {
    pub mime: String,
    pub bytes: Vec<u8>,
}

/// Markdown 导出统计。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct MarkdownRenderStats {
    pub raw_posts: usize,
    pub fallback_posts: usize,
}

/// HTML 导出结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HtmlRenderOutput {
    pub html: String,
    pub embedded_image_count: usize,
}

const WINDOWS_RESERVED_NAMES: &[&str] = &[
    "CON", "PRN", "AUX", "NUL", "COM1", "COM2", "COM3", "COM4", "COM5", "COM6", "COM7", "COM8",
    "COM9", "LPT1", "LPT2", "LPT3", "LPT4", "LPT5", "LPT6", "LPT7", "LPT8", "LPT9",
];

/// 按 UTF-8 字符安全清理并截断导出文件名，防范 Windows 非法字符、尾随点/空格与保留设备名。
pub fn sanitize_export_filename(title: &str, topic_id: u64, ext: &str) -> String {
    let mut normalized = String::with_capacity(title.len());
    let mut prev_sep = true;
    for ch in title.chars() {
        let is_bad = ch.is_control()
            || matches!(
                ch,
                '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*'
            );
        if is_bad || ch.is_whitespace() || ch == '_' {
            if !prev_sep {
                normalized.push('_');
                prev_sep = true;
            }
        } else {
            normalized.push(ch);
            prev_sep = false;
        }
    }

    let trimmed = normalized
        .trim_matches(|c: char| c == '_' || c == '.' || c.is_whitespace())
        .chars()
        .take(50)
        .collect::<String>();
    let stem = trimmed.trim_matches(|c: char| c == '_' || c == '.' || c.is_whitespace());

    let stem_upper = stem.to_ascii_uppercase();
    let stem_base = stem_upper.split('.').next().unwrap_or("");
    let final_stem = if stem.is_empty() || WINDOWS_RESERVED_NAMES.contains(&stem_base) {
        format!("topic_{topic_id}")
    } else {
        stem.to_string()
    };

    let clean_ext = ext.trim().trim_start_matches('.').to_ascii_lowercase();
    if clean_ext.is_empty() {
        final_stem
    } else {
        format!("{final_stem}.{clean_ext}")
    }
}

/// 转义 HTML 文本与属性值中的 5 个特殊字符。
pub fn escape_html_text(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for ch in input.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            _ => out.push(ch),
        }
    }
    out
}

fn quote_yaml_scalar(value: &str) -> String {
    let mut out = String::with_capacity(value.len() + 2);
    out.push('"');
    for ch in value.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if c.is_control() => {}
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

fn resolve_base_and_scheme(base_url: &str) -> (&str, String) {
    let base = base_url.trim_end_matches('/');
    let scheme = Url::parse(base)
        .ok()
        .map(|u| u.scheme().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "https".to_string());
    (base, scheme)
}

/// 专供标准浏览器离线 HTML 导出：清洗噪声节点并补全相对路径，保留完整 Discourse 语义标签。
pub fn prepare_cooked_html_for_export(cooked: &str, base_url: &str) -> String {
    let (base, scheme) = resolve_base_and_scheme(base_url);
    let mut html = strip_common_html_noise(cooked);
    html = absolutize_attr(&html, "src", base, &scheme);
    html = absolutize_attr(&html, "href", base, &scheme);
    html = absolutize_attr(&html, "data-download-href", base, &scheme);
    html
}

/// 从待导出帖子列表中提取所有可离线内嵌的 `http://` / `https://` 图片 URL（保持首次出现顺序并去重）。
pub fn extract_html_embeddable_image_urls(
    posts: &[ExportPostInput],
    base_url: &str,
) -> Vec<String> {
    let mut seen = HashSet::new();
    let mut urls = Vec::new();
    for post in posts {
        let prepared = prepare_cooked_html_for_export(&post.cooked, base_url);
        let lower = prepared.to_ascii_lowercase();
        let mut cursor = 0usize;
        while let Some((start, end)) = find_next_img_tag(&lower, cursor) {
            let attrs = extract_tag_inner_attrs(&prepared[start..end]);
            if let Some(src) = extract_attr(attrs, "src") {
                let trimmed = src.trim();
                let lower_src = trimmed.to_ascii_lowercase();
                if (lower_src.starts_with("http://") || lower_src.starts_with("https://"))
                    && seen.insert(trimmed.to_string())
                {
                    urls.push(trimmed.to_string());
                }
            }
            cursor = end;
        }
    }
    urls
}

/// 将单楼 HTML 正文做结构化 Markdown 转换（用作缺失 `raw` 时的无截断降级方案）。
pub fn cooked_html_to_markdown(cooked: &str, base_url: &str) -> String {
    if cooked.trim().is_empty() {
        return String::new();
    }
    let prepared = prepare_cooked_html_for_export(cooked, base_url);

    // 1. 先抽离 <pre><code> 代码块为占位符，避免后续标签/实体替换破坏代码正文
    let mut code_blocks: Vec<String> = Vec::new();
    let mut text = extract_pre_code_blocks(&prepared, &mut code_blocks);

    // 2. 转换 <table> 为 GFM Markdown 表格
    text = convert_html_tables(&text);

    // 3. 转换 <aside class="quote"> 与 <blockquote>
    text = convert_blockquotes(&text);

    // 4. 转换标题、分割线、列表、链接、图片与行内语义标签
    text = convert_heading_tags(&text);
    text = convert_anchor_tags(&text);
    text = convert_img_tags_to_markdown(&text);
    text = convert_inline_formatting_tags(&text);

    // 5. 移除剩余 HTML 标签并解码 HTML 实体
    text = strip_remaining_html_tags(&text);
    text = decode_basic_entities(&text);

    // 6. 还原围栏代码块占位符
    for (idx, block) in code_blocks.iter().enumerate() {
        let token = format!("\u{E000}CODEBLOCK_{idx}\u{E001}");
        text = text.replace(&token, block);
    }

    // 7. 规范化换行并压缩多余空行
    collapse_excess_blank_lines(&text)
}

/// 从 Markdown 文本中提取所有 `upload://...` 短链（去重且保留首次出现顺序，自动跳过围栏代码块与行内代码）。
pub fn extract_markdown_upload_short_urls(markdown: &str) -> Vec<String> {
    if !markdown.contains("upload://") {
        return Vec::new();
    }
    let mut urls = Vec::new();
    let mut seen = HashSet::new();
    let mut fence: Option<(u8, usize)> = None;

    for line in markdown.split_inclusive('\n') {
        let line_no_eol = line.trim_end_matches(['\r', '\n']);
        if let Some((fch, flen)) = fence {
            if is_closing_fence_line(line_no_eol, fch, flen) {
                fence = None;
            }
            continue;
        }
        if let Some(opening) = parse_opening_fence_line(line_no_eol) {
            fence = Some(opening);
            continue;
        }
        scan_line_upload_urls(line_no_eol, |short_url| {
            if seen.insert(short_url.to_string()) {
                urls.push(short_url.to_string());
            }
            None
        });
    }
    urls
}

/// 仅在非代码区间内将 Markdown 中的 `upload://...` 短链替换为已解析的直链 HTTP(S) URL。
/// 自动跳过 `/uploads/short-url/` 跳转路径与非法协议，避免写入会触发安全校验的链接。
pub fn rewrite_markdown_upload_urls(
    markdown: &str,
    resolved: &HashMap<String, String>,
) -> String {
    if resolved.is_empty() || !markdown.contains("upload://") {
        return markdown.to_string();
    }
    let mut out = String::with_capacity(markdown.len());
    let mut fence: Option<(u8, usize)> = None;

    for line in markdown.split_inclusive('\n') {
        let eol_start = line.trim_end_matches(['\r', '\n']).len();
        let line_no_eol = &line[..eol_start];
        let eol = &line[eol_start..];
        if let Some((fch, flen)) = fence {
            out.push_str(line);
            if is_closing_fence_line(line_no_eol, fch, flen) {
                fence = None;
            }
            continue;
        }
        if let Some(opening) = parse_opening_fence_line(line_no_eol) {
            out.push_str(line);
            fence = Some(opening);
            continue;
        }
        let rewritten = scan_line_upload_urls(line_no_eol, |short_url| {
            resolved
                .get(short_url)
                .map(String::as_str)
                .filter(|u| is_direct_http_image_url(u))
        });
        out.push_str(&rewritten);
        out.push_str(eol);
    }
    out
}

/// 优先从同楼层 `cooked` HTML 中零网络解析 `upload://...` 对应的真实 CDN 图片直链。
/// 优先选用 `lightbox` 原图链接，其次回退 `img[src]` 与 Base62->SHA-1 路径匹配；排除 `/uploads/short-url/`。
pub fn resolve_upload_urls_from_cooked(
    markdown: &str,
    cooked: &str,
    base_url: &str,
) -> HashMap<String, String> {
    let mut resolved = HashMap::new();
    if !markdown.contains("upload://") || cooked.trim().is_empty() {
        return resolved;
    }
    let short_urls = extract_markdown_upload_short_urls(markdown);
    if short_urls.is_empty() {
        return resolved;
    }

    let prepared = prepare_cooked_html_for_export(cooked, base_url);
    let mut base62_to_url: HashMap<String, String> = HashMap::new();
    let mut sha1_to_url: HashMap<String, (u8, String)> = HashMap::new();

    // 1. 优先从 <a class="lightbox" href="..."> 提取其内部图片的 data-base62-sha1 -> 原图直链
    let mut a_cursor = 0usize;
    while let Some((start, inner_start, inner_end, end)) =
        find_paired_tag_block(&prepared, "a", a_cursor)
    {
        let a_attrs = extract_tag_inner_attrs(&prepared[start..inner_start]);
        if attrs_has_css_class(a_attrs, "lightbox")
            && let Some(raw_href) = extract_attr(a_attrs, "href")
        {
            let href = decode_basic_entities(raw_href.trim());
            if is_direct_http_image_url(&href) {
                let inner = &prepared[inner_start..inner_end];
                let inner_lower = inner.to_ascii_lowercase();
                let mut img_cursor = 0usize;
                while let Some((img_s, img_e)) = find_next_img_tag(&inner_lower, img_cursor) {
                    let img_attrs = extract_tag_inner_attrs(&inner[img_s..img_e]);
                    if let Some(key) = extract_attr(img_attrs, "data-base62-sha1") {
                        let key = key.trim();
                        if !key.is_empty() {
                            base62_to_url
                                .entry(key.to_string())
                                .or_insert_with(|| href.clone());
                        }
                    }
                    img_cursor = img_e;
                }
            }
        }
        a_cursor = end;
    }

    // 2. 补充扫描所有 <img> 的 data-base62-sha1 -> src（不覆盖已有的 lightbox 原图）
    let prepared_lower = prepared.to_ascii_lowercase();
    let mut img_cursor = 0usize;
    while let Some((img_s, img_e)) = find_next_img_tag(&prepared_lower, img_cursor) {
        let img_attrs = extract_tag_inner_attrs(&prepared[img_s..img_e]);
        if let (Some(key), Some(raw_src)) = (
            extract_attr(img_attrs, "data-base62-sha1"),
            extract_attr(img_attrs, "src"),
        ) {
            let key = key.trim();
            let src = decode_basic_entities(raw_src.trim());
            if !key.is_empty() && is_direct_http_image_url(&src) {
                base62_to_url.entry(key.to_string()).or_insert(src);
            }
        }
        img_cursor = img_e;
    }

    // 3. 扫描所有 HTML 标签的 href / src / data-download-href，建立 40 位 hex SHA-1 -> 最优直链映射
    collect_sha1_urls_from_html(&prepared, &mut sha1_to_url);

    for short_url in short_urls {
        let Some(body) = short_url.strip_prefix("upload://") else {
            continue;
        };
        let base62_key = body.split('.').next().unwrap_or("").trim();
        if base62_key.is_empty() {
            continue;
        }
        if let Some(url) = base62_to_url.get(base62_key) {
            resolved.insert(short_url, url.clone());
            continue;
        }
        if let Some(sha1_hex) = decode_discourse_base62_to_sha1_hex(base62_key)
            && let Some((_, url)) = sha1_to_url.get(&sha1_hex)
        {
            resolved.insert(short_url, url.clone());
        }
    }
    resolved
}

/// 收集帖子列表中所有在同楼 `cooked` 内未能解析的剩余 `upload://...` 短链（去重且保序）。
pub fn collect_unresolved_markdown_upload_urls(
    posts: &[ExportPostInput],
    base_url: &str,
) -> Vec<String> {
    let mut missing = Vec::new();
    let mut seen = HashSet::new();
    for post in posts {
        let Some(raw) = post.raw.as_deref().map(str::trim).filter(|s| !s.is_empty()) else {
            continue;
        };
        if !raw.contains("upload://") {
            continue;
        }
        let found_in_post = resolve_upload_urls_from_cooked(raw, &post.cooked, base_url);
        for short_url in extract_markdown_upload_short_urls(raw) {
            if !found_in_post.contains_key(&short_url) && seen.insert(short_url.clone()) {
                missing.push(short_url);
            }
        }
    }
    missing
}

fn is_direct_http_image_url(url: &str) -> bool {
    let trimmed = url.trim();
    let lower = trimmed.to_ascii_lowercase();
    (lower.starts_with("http://") || lower.starts_with("https://"))
        && !lower.contains("/uploads/short-url/")
}

fn parse_opening_fence_line(line: &str) -> Option<(u8, usize)> {
    let bytes = line.as_bytes();
    let mut indent = 0usize;
    while indent < bytes.len() && bytes[indent] == b' ' {
        indent += 1;
    }
    if indent > 3 || indent >= bytes.len() {
        return None;
    }
    let ch = bytes[indent];
    if ch != b'`' && ch != b'~' {
        return None;
    }
    let mut count = 0usize;
    while indent + count < bytes.len() && bytes[indent + count] == ch {
        count += 1;
    }
    if count < 3 {
        return None;
    }
    if ch == b'`' && bytes[indent + count..].contains(&b'`') {
        return None;
    }
    Some((ch, count))
}

fn is_closing_fence_line(line: &str, ch: u8, min_len: usize) -> bool {
    let bytes = line.as_bytes();
    let mut indent = 0usize;
    while indent < bytes.len() && bytes[indent] == b' ' {
        indent += 1;
    }
    if indent > 3 || indent >= bytes.len() || bytes[indent] != ch {
        return false;
    }
    let mut count = 0usize;
    while indent + count < bytes.len() && bytes[indent + count] == ch {
        count += 1;
    }
    if count < min_len {
        return false;
    }
    bytes[indent + count..].iter().all(|b| b.is_ascii_whitespace())
}

fn find_inline_code_close(bytes: &[u8], from: usize, tick_len: usize) -> Option<usize> {
    let mut pos = from;
    while pos < bytes.len() {
        if bytes[pos] == b'`' {
            let mut run = 0usize;
            while pos + run < bytes.len() && bytes[pos + run] == b'`' {
                run += 1;
            }
            if run == tick_len {
                return Some(pos + run);
            }
            pos += run;
        } else {
            pos += 1;
        }
    }
    None
}

fn scan_line_upload_urls<'a>(
    line: &'a str,
    mut on_match: impl FnMut(&str) -> Option<&'a str>,
) -> String {
    let bytes = line.as_bytes();
    let mut out = String::with_capacity(line.len());
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'`' {
            let mut tick_len = 0usize;
            while i + tick_len < bytes.len() && bytes[i + tick_len] == b'`' {
                tick_len += 1;
            }
            if let Some(close_end) = find_inline_code_close(bytes, i + tick_len, tick_len) {
                out.push_str(&line[i..close_end]);
                i = close_end;
            } else {
                out.push_str(&line[i..i + tick_len]);
                i += tick_len;
            }
            continue;
        }
        if bytes[i..].starts_with(b"upload://") {
            let prefix_end = i + "upload://".len();
            let mut end = prefix_end;
            while end < bytes.len() {
                let b = bytes[end];
                if b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_') {
                    end += 1;
                } else {
                    break;
                }
            }
            while end > prefix_end && bytes[end - 1] == b'.' {
                end -= 1;
            }
            if end > prefix_end {
                let candidate = &line[i..end];
                if let Some(replacement) = on_match(candidate) {
                    out.push_str(replacement);
                } else {
                    out.push_str(candidate);
                }
                i = end;
                continue;
            }
        }
        let ch = line[i..].chars().next().unwrap_or('\0');
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

fn decode_discourse_base62_to_sha1_hex(encoded: &str) -> Option<String> {
    if encoded.is_empty() || encoded.len() > 32 {
        return None;
    }
    let mut bytes = [0u8; 20];
    for ch in encoded.bytes() {
        let digit: u16 = match ch {
            b'0'..=b'9' => (ch - b'0') as u16,
            b'a'..=b'z' => (ch - b'a' + 10) as u16,
            b'A'..=b'Z' => (ch - b'A' + 36) as u16,
            _ => return None,
        };
        let mut carry = digit;
        for slot in bytes.iter_mut().rev() {
            let val = (*slot as u16) * 62 + carry;
            *slot = (val & 0xff) as u8;
            carry = val >> 8;
        }
        if carry != 0 {
            return None;
        }
    }
    use std::fmt::Write as _;
    let mut hex = String::with_capacity(40);
    for b in bytes {
        let _ = write!(&mut hex, "{b:02x}");
    }
    Some(hex)
}

pub(crate) fn attrs_has_css_class(attrs: &str, target: &str) -> bool {
    extract_attr(attrs, "class").is_some_and(|classes| {
        classes
            .split_ascii_whitespace()
            .any(|c| c.eq_ignore_ascii_case(target))
    })
}

fn collect_sha1_urls_from_html(html: &str, out: &mut HashMap<String, (u8, String)>) {
    let bytes = html.as_bytes();
    let mut cursor = 0usize;
    while cursor < bytes.len() {
        let Some(rel) = html[cursor..].find('<') else {
            break;
        };
        let start = cursor + rel;
        let next = bytes.get(start + 1).copied();
        if !matches!(next, Some(b) if b.is_ascii_alphabetic()) {
            cursor = start + 1;
            continue;
        }
        let Some(end_rel) = find_tag_close_angle(&html[start..]) else {
            break;
        };
        let end = start + end_rel + 1;
        let attrs = extract_tag_inner_attrs(&html[start..end]);
        for attr_name in ["href", "src", "data-download-href"] {
            if let Some(raw_val) = extract_attr(attrs, attr_name) {
                let url = decode_basic_entities(raw_val.trim());
                if !is_direct_http_image_url(&url) {
                    continue;
                }
                let prio = url_sha1_priority(&url);
                for sha1 in extract_sha1_from_url_path(&url) {
                    match out.get_mut(&sha1) {
                        Some((best_prio, best_url)) if prio > *best_prio => {
                            *best_prio = prio;
                            *best_url = url.clone();
                        }
                        Some(_) => {}
                        None => {
                            out.insert(sha1, (prio, url.clone()));
                        }
                    }
                }
            }
        }
        cursor = end;
    }
}

fn url_sha1_priority(url: &str) -> u8 {
    let lower = url.to_ascii_lowercase();
    if lower.contains("/original/") {
        3
    } else if lower.contains("/optimized/") {
        1
    } else {
        2
    }
}

fn extract_sha1_from_url_path(url: &str) -> Vec<String> {
    let path = Url::parse(url)
        .map(|u| u.path().to_string())
        .unwrap_or_else(|_| {
            url.split(['?', '#'])
                .next()
                .unwrap_or(url)
                .to_string()
        });
    let lower = path.to_ascii_lowercase();
    let bytes = lower.as_bytes();
    let mut found = Vec::new();
    let mut i = 0usize;
    while i + 40 <= bytes.len() {
        let prev_is_hex = i > 0 && bytes[i - 1].is_ascii_hexdigit();
        let next_is_hex = i + 40 < bytes.len() && bytes[i + 40].is_ascii_hexdigit();
        if !prev_is_hex
            && !next_is_hex
            && bytes[i..i + 40].iter().all(|b| b.is_ascii_hexdigit())
        {
            found.push(lower[i..i + 40].to_string());
            i += 40;
            continue;
        }
        i += 1;
    }
    found
}

const MD_FENCE_PREFIX: &str = "\u{E002}MD_FENCE_";
const MD_INLINE_PREFIX: &str = "\u{E002}MD_INLINE_";
const MD_PLACEHOLDER_SUFFIX: &str = "\u{E003}";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum BbcodeTag {
    Details,
    Quote,
    Spoiler,
    Center,
    Left,
    Right,
    Wrap,
}

impl BbcodeTag {
    fn from_name(name: &str) -> Option<Self> {
        if name.eq_ignore_ascii_case("details") {
            Some(Self::Details)
        } else if name.eq_ignore_ascii_case("quote") {
            Some(Self::Quote)
        } else if name.eq_ignore_ascii_case("spoiler") {
            Some(Self::Spoiler)
        } else if name.eq_ignore_ascii_case("center") {
            Some(Self::Center)
        } else if name.eq_ignore_ascii_case("left") {
            Some(Self::Left)
        } else if name.eq_ignore_ascii_case("right") {
            Some(Self::Right)
        } else if name.eq_ignore_ascii_case("wrap") {
            Some(Self::Wrap)
        } else {
            None
        }
    }

    fn allows_arg(self) -> bool {
        matches!(self, Self::Details | Self::Quote | Self::Wrap)
    }
}

struct ParsedBbcodeOpen<'a> {
    tag: BbcodeTag,
    arg: Option<&'a str>,
    end: usize,
}

/// 将 Discourse Markdown 中的常见 BBCode 标签规范化为标准 Markdown / HTML。
/// 自动跳过围栏代码块与行内代码；未发生任何有效改写时原样返回输入。
pub fn normalize_discourse_markdown_bbcode(markdown: &str) -> String {
    if !markdown.contains('[') {
        return markdown.to_string();
    }
    let normalized = markdown.replace("\r\n", "\n").replace('\r', "\n");
    let (masked, fences, inlines) = mask_markdown_code_spans(&normalized);
    let mut changed = false;
    let rewritten = rewrite_bbcode_segments(&masked, &mut changed);
    if !changed {
        return markdown.to_string();
    }
    let collapsed = collapse_bbcode_blank_lines(&rewritten);
    unmask_markdown_code_spans(&collapsed, &fences, &inlines)
}

fn mask_markdown_code_spans(input: &str) -> (String, Vec<String>, Vec<String>) {
    let mut masked = String::with_capacity(input.len());
    let mut fences: Vec<String> = Vec::new();
    let mut inlines: Vec<String> = Vec::new();
    let mut active_fence: Option<(u8, usize, String)> = None;

    for line in input.split_inclusive('\n') {
        let eol_start = line.trim_end_matches('\n').len();
        let line_no_eol = &line[..eol_start];
        let eol = &line[eol_start..];

        if let Some((fch, flen, mut buf)) = active_fence.take() {
            buf.push_str(line);
            if is_closing_fence_line(line_no_eol, fch, flen) {
                let stored = buf.strip_suffix('\n').unwrap_or(&buf).to_string();
                let had_eol = buf.ends_with('\n');
                let idx = fences.len();
                fences.push(stored);
                masked.push_str(MD_FENCE_PREFIX);
                masked.push_str(&idx.to_string());
                masked.push_str(MD_PLACEHOLDER_SUFFIX);
                if had_eol {
                    masked.push('\n');
                }
            } else {
                active_fence = Some((fch, flen, buf));
            }
            continue;
        }

        if let Some((fch, flen)) = parse_opening_fence_line(line_no_eol) {
            active_fence = Some((fch, flen, line.to_string()));
            continue;
        }

        masked.push_str(&mask_line_inline_code(line_no_eol, &mut inlines));
        masked.push_str(eol);
    }

    if let Some((_, _, buf)) = active_fence {
        let stored = buf.strip_suffix('\n').unwrap_or(&buf).to_string();
        let had_eol = buf.ends_with('\n');
        let idx = fences.len();
        fences.push(stored);
        masked.push_str(MD_FENCE_PREFIX);
        masked.push_str(&idx.to_string());
        masked.push_str(MD_PLACEHOLDER_SUFFIX);
        if had_eol {
            masked.push('\n');
        }
    }

    (masked, fences, inlines)
}

fn mask_line_inline_code(line: &str, inlines: &mut Vec<String>) -> String {
    if !line.contains('`') {
        return line.to_string();
    }
    let bytes = line.as_bytes();
    let mut out = String::with_capacity(line.len());
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'`' {
            let mut tick_len = 0usize;
            while i + tick_len < bytes.len() && bytes[i + tick_len] == b'`' {
                tick_len += 1;
            }
            if let Some(close_end) = find_inline_code_close(bytes, i + tick_len, tick_len) {
                let idx = inlines.len();
                inlines.push(line[i..close_end].to_string());
                out.push_str(MD_INLINE_PREFIX);
                out.push_str(&idx.to_string());
                out.push_str(MD_PLACEHOLDER_SUFFIX);
                i = close_end;
            } else {
                out.push_str(&line[i..i + tick_len]);
                i += tick_len;
            }
            continue;
        }
        let ch = line[i..].chars().next().unwrap_or('\0');
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

fn parse_bbcode_open_tag(input: &str, start: usize) -> Option<ParsedBbcodeOpen<'_>> {
    let bytes = input.as_bytes();
    if bytes.get(start) != Some(&b'[') {
        return None;
    }
    let mut pos = start + 1;
    while pos < bytes.len() && bytes[pos].is_ascii_alphabetic() {
        pos += 1;
    }
    if pos == start + 1 {
        return None;
    }
    let tag = BbcodeTag::from_name(&input[start + 1..pos])?;
    let next = *bytes.get(pos)?;
    if next == b']' {
        return Some(ParsedBbcodeOpen {
            tag,
            arg: None,
            end: pos + 1,
        });
    }
    if next == b'=' {
        if !tag.allows_arg() {
            return None;
        }
        let (arg, end) = scan_bbcode_arg(input, pos + 1)?;
        return Some(ParsedBbcodeOpen {
            tag,
            arg: Some(arg),
            end,
        });
    }
    if next == b' ' || next == b'\t' {
        while pos < bytes.len() && (bytes[pos] == b' ' || bytes[pos] == b'\t') {
            pos += 1;
        }
        if bytes.get(pos) == Some(&b']') {
            return Some(ParsedBbcodeOpen {
                tag,
                arg: None,
                end: pos + 1,
            });
        }
        if !tag.allows_arg() {
            return None;
        }
        let (arg, end) = scan_bbcode_arg(input, pos)?;
        return Some(ParsedBbcodeOpen {
            tag,
            arg: Some(arg.trim()),
            end,
        });
    }
    None
}

fn scan_bbcode_arg(input: &str, arg_start: usize) -> Option<(&str, usize)> {
    let bytes = input.as_bytes();
    let mut pos = arg_start;
    let mut quote: Option<u8> = None;
    while pos < bytes.len() {
        let b = bytes[pos];
        if b == b'\n' || b == b'\r' {
            return None;
        }
        match quote {
            Some(q) if b == q => quote = None,
            Some(_) => {}
            None if b == b'"' || b == b'\'' => quote = Some(b),
            None if b == b']' => return Some((&input[arg_start..pos], pos + 1)),
            None => {}
        }
        pos += 1;
    }
    None
}

fn parse_bbcode_close_tag(input: &str, start: usize, expected: BbcodeTag) -> Option<usize> {
    let bytes = input.as_bytes();
    if bytes.get(start) != Some(&b'[') || bytes.get(start + 1) != Some(&b'/') {
        return None;
    }
    let mut pos = start + 2;
    while pos < bytes.len() && bytes[pos].is_ascii_alphabetic() {
        pos += 1;
    }
    if pos == start + 2 || BbcodeTag::from_name(&input[start + 2..pos]) != Some(expected) {
        return None;
    }
    while pos < bytes.len() && (bytes[pos] == b' ' || bytes[pos] == b'\t') {
        pos += 1;
    }
    if bytes.get(pos) == Some(&b']') {
        Some(pos + 1)
    } else {
        None
    }
}

fn find_matching_bbcode_close(
    input: &str,
    tag: BbcodeTag,
    from: usize,
) -> Option<(usize, usize)> {
    let mut depth = 1usize;
    let mut cursor = from;
    while let Some(rel) = input[cursor..].find('[') {
        let pos = cursor + rel;
        if let Some(close_end) = parse_bbcode_close_tag(input, pos, tag) {
            depth -= 1;
            if depth == 0 {
                return Some((pos, close_end));
            }
            cursor = close_end;
            continue;
        }
        if let Some(nested) = parse_bbcode_open_tag(input, pos)
            && nested.tag == tag
        {
            depth += 1;
            cursor = nested.end;
            continue;
        }
        cursor = pos + 1;
    }
    None
}

fn strip_matching_quotes(s: &str) -> &str {
    let trimmed = s.trim();
    if trimmed.len() >= 2
        && ((trimmed.starts_with('"') && trimmed.ends_with('"'))
            || (trimmed.starts_with('\'') && trimmed.ends_with('\'')))
    {
        trimmed[1..trimmed.len() - 1].trim()
    } else {
        trimmed
    }
}

fn is_inline_bbcode_span(input: &str, open_start: usize, close_end: usize, inner: &str) -> bool {
    let left_has_content = input[..open_start]
        .rsplit('\n')
        .next()
        .is_some_and(|l| !l.trim().is_empty());
    let right_has_content = input[close_end..]
        .split('\n')
        .next()
        .is_some_and(|r| !r.trim().is_empty());
    (left_has_content || right_has_content)
        && !inner.contains('\n')
        && !inner.contains(MD_FENCE_PREFIX)
}

fn is_visually_empty_bbcode_inner(s: &str) -> bool {
    if s.contains('\u{E002}') {
        return false;
    }
    let lower = s.to_ascii_lowercase();
    if ["<img", "<video", "<audio", "<iframe", "<svg", "<hr"]
        .iter()
        .any(|tag| lower.contains(tag))
    {
        return false;
    }
    strip_remaining_html_tags(s).trim().is_empty()
}

fn push_block_fragment(out: &mut String, block: &str) {
    let trailing_ws_len = out.len() - out.trim_end_matches([' ', '\t']).len();
    let before_ws = &out[..out.len() - trailing_ws_len];
    if !before_ws.is_empty() {
        if trailing_ws_len > 0 && before_ws.ends_with('\n') {
            out.truncate(before_ws.len());
        }
        let trailing_newlines = out.bytes().rev().take_while(|&b| b == b'\n').count();
        if trailing_newlines == 0 {
            out.push_str("\n\n");
        } else if trailing_newlines == 1 {
            out.push('\n');
        }
    } else if trailing_ws_len > 0 {
        out.clear();
    }
    out.push_str(block);
    out.push_str("\n\n");
}

fn rewrite_bbcode_segments(input: &str, changed: &mut bool) -> String {
    let mut out = String::with_capacity(input.len());
    let mut cursor = 0usize;

    while let Some(rel) = input[cursor..].find('[') {
        let open_start = cursor + rel;
        out.push_str(&input[cursor..open_start]);

        let Some(open) = parse_bbcode_open_tag(input, open_start) else {
            out.push('[');
            cursor = open_start + 1;
            continue;
        };
        let Some((inner_end, close_end)) =
            find_matching_bbcode_close(input, open.tag, open.end)
        else {
            out.push_str(&input[open_start..open.end]);
            cursor = open.end;
            continue;
        };

        *changed = true;
        let raw_inner = &input[open.end..inner_end];
        let mut inner_changed = false;
        let inner = rewrite_bbcode_segments(raw_inner, &mut inner_changed);
        let inner_trimmed = inner.trim();

        match open.tag {
            BbcodeTag::Details => {
                let raw_title = open.arg.map(strip_matching_quotes).unwrap_or("");
                let title = if raw_title.is_empty() {
                    "详细信息"
                } else {
                    raw_title
                };
                let summary = escape_html_text(title);
                let block = if inner_trimmed.is_empty() {
                    format!("<details>\n<summary>{summary}</summary>\n</details>")
                } else {
                    format!("<details>\n<summary>{summary}</summary>\n\n{inner_trimmed}\n\n</details>")
                };
                push_block_fragment(&mut out, &block);
            }
            BbcodeTag::Quote => {
                let author = open
                    .arg
                    .map(strip_matching_quotes)
                    .and_then(|s| s.split(',').next())
                    .map(str::trim)
                    .filter(|s| !s.is_empty() && !s.contains(':'))
                    .map(|s| s.trim_start_matches('@').trim())
                    .filter(|s| !s.is_empty());
                if author.is_some() || !inner_trimmed.is_empty() {
                    let mut quoted = String::new();
                    if let Some(user) = author {
                        quoted.push_str(&format!("> **@{user}**:"));
                        if !inner_trimmed.is_empty() {
                            quoted.push_str("\n>\n");
                        }
                    }
                    if !inner_trimmed.is_empty() {
                        for (idx, line) in inner_trimmed.split('\n').enumerate() {
                            if idx > 0 {
                                quoted.push('\n');
                            }
                            if line.trim().is_empty() {
                                quoted.push('>');
                            } else {
                                quoted.push_str("> ");
                                quoted.push_str(line);
                            }
                        }
                    }
                    push_block_fragment(&mut out, &quoted);
                }
            }
            BbcodeTag::Spoiler => {
                if !is_visually_empty_bbcode_inner(&inner) {
                    if is_inline_bbcode_span(input, open_start, close_end, &inner) {
                        out.push_str(&format!(
                            "<span class=\"spoiler\" title=\"隐藏内容\">{inner_trimmed}</span>"
                        ));
                    } else {
                        let block = format!(
                            "<details>\n<summary>隐藏内容</summary>\n\n{inner_trimmed}\n\n</details>"
                        );
                        push_block_fragment(&mut out, &block);
                    }
                }
            }
            BbcodeTag::Center | BbcodeTag::Left | BbcodeTag::Right | BbcodeTag::Wrap => {
                if !is_visually_empty_bbcode_inner(&inner) {
                    if is_inline_bbcode_span(input, open_start, close_end, &inner) {
                        out.push_str(inner_trimmed);
                    } else {
                        push_block_fragment(&mut out, inner_trimmed);
                    }
                }
            }
        }
        cursor = close_end;
    }

    out.push_str(&input[cursor..]);
    out
}

fn collapse_bbcode_blank_lines(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut pending_blank = false;
    for line in input.split('\n') {
        if line.trim().is_empty() {
            if !out.is_empty() {
                pending_blank = true;
            }
        } else {
            if !out.is_empty() {
                out.push('\n');
                if pending_blank {
                    out.push('\n');
                }
            }
            pending_blank = false;
            out.push_str(line);
        }
    }
    out
}

fn parse_placeholder_index(token: &str, prefix: &str, suffix: &str) -> Option<usize> {
    let num = token.strip_prefix(prefix)?.strip_suffix(suffix)?;
    if num.is_empty() || !num.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    num.parse().ok()
}

fn replace_indexed_placeholders(
    input: &str,
    prefix: &str,
    suffix: &str,
    values: &[String],
) -> String {
    let mut out = String::with_capacity(input.len());
    let mut cursor = 0usize;
    while let Some(rel) = input[cursor..].find(prefix) {
        let start = cursor + rel;
        out.push_str(&input[cursor..start]);
        let num_start = start + prefix.len();
        if let Some(end_rel) = input[num_start..].find(suffix) {
            let num_end = num_start + end_rel;
            let num_str = &input[num_start..num_end];
            if !num_str.is_empty()
                && num_str.bytes().all(|b| b.is_ascii_digit())
                && let Ok(idx) = num_str.parse::<usize>()
                && let Some(val) = values.get(idx)
            {
                out.push_str(val);
                cursor = num_end + suffix.len();
                continue;
            }
        }
        out.push_str(prefix);
        cursor = num_start;
    }
    out.push_str(&input[cursor..]);
    out
}

fn unmask_markdown_code_spans(input: &str, fences: &[String], inlines: &[String]) -> String {
    let after_fences = if !input.contains(MD_FENCE_PREFIX) {
        input.to_string()
    } else {
        let mut buf = String::with_capacity(input.len());
        let mut first_line = true;
        for line in input.split('\n') {
            if !first_line {
                buf.push('\n');
            }
            first_line = false;

            let prefix_len = line
                .bytes()
                .take_while(|&b| b == b'>' || b == b' ')
                .count();
            let prefix = &line[..prefix_len];
            let rest = line[prefix_len..].trim_end();
            if let Some(idx) =
                parse_placeholder_index(rest, MD_FENCE_PREFIX, MD_PLACEHOLDER_SUFFIX)
                && let Some(fence) = fences.get(idx)
            {
                for (f_idx, fence_line) in fence.split('\n').enumerate() {
                    if f_idx > 0 {
                        buf.push('\n');
                    }
                    if prefix.is_empty() {
                        buf.push_str(fence_line);
                    } else if fence_line.is_empty() {
                        buf.push_str(prefix.trim_end());
                    } else {
                        buf.push_str(prefix);
                        buf.push_str(fence_line);
                    }
                }
                continue;
            }

            if line.contains(MD_FENCE_PREFIX) {
                buf.push_str(&replace_indexed_placeholders(
                    line,
                    MD_FENCE_PREFIX,
                    MD_PLACEHOLDER_SUFFIX,
                    fences,
                ));
            } else {
                buf.push_str(line);
            }
        }
        buf
    };

    if !after_fences.contains(MD_INLINE_PREFIX) {
        after_fences
    } else {
        replace_indexed_placeholders(
            &after_fences,
            MD_INLINE_PREFIX,
            MD_PLACEHOLDER_SUFFIX,
            inlines,
        )
    }
}

/// 渲染单楼正文 Markdown（使用同楼 `cooked` 与可选补查表将 `upload://` 还原为真实 CDN 直链，并对 BBCode 做规范化）。
/// 返回值第二项为 `true` 表示使用了原始 `raw`，`false` 表示走了 HTML 结构化降级。
pub fn render_single_post_markdown_with_uploads(
    post: &ExportPostInput,
    base_url: &str,
    extra_upload_urls: &HashMap<String, String>,
) -> (String, bool) {
    if let Some(raw) = post.raw.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        let rewritten = if raw.contains("upload://") {
            let mut merged = resolve_upload_urls_from_cooked(raw, &post.cooked, base_url);
            for (k, v) in extra_upload_urls {
                if is_direct_http_image_url(v) {
                    merged.entry(k.clone()).or_insert_with(|| v.clone());
                }
            }
            rewrite_markdown_upload_urls(raw, &merged)
        } else {
            raw.to_string()
        };
        (normalize_discourse_markdown_bbcode(&rewritten), true)
    } else {
        (cooked_html_to_markdown(&post.cooked, base_url), false)
    }
}

/// 渲染单楼正文 Markdown；返回值第二项为 `true` 表示使用了原始 `raw`，`false` 表示走了 HTML 结构化降级。
pub fn render_single_post_markdown(post: &ExportPostInput, base_url: &str) -> (String, bool) {
    render_single_post_markdown_with_uploads(post, base_url, &HashMap::new())
}

/// 将整个话题渲染为 Markdown 文档（支持附加 `upload://` 补查映射表）并返回 `raw` / 降级统计。
pub fn render_topic_markdown_with_uploads(
    meta: &TopicExportMeta,
    posts: &[ExportPostInput],
    opts: &TopicExportOptions,
    extra_upload_urls: &HashMap<String, String>,
) -> (String, MarkdownRenderStats) {
    let mut ordered: Vec<&ExportPostInput> = posts.iter().collect();
    ordered.sort_by_key(|p| (p.post_number, p.id));

    let mut out = String::new();
    let topic_url = meta.topic_url();

    if opts.include_frontmatter {
        out.push_str("---\n");
        out.push_str(&format!("title: {}\n", quote_yaml_scalar(&meta.title)));
        out.push_str(&format!("topic_id: {}\n", meta.topic_id));
        out.push_str(&format!("source: {}\n", quote_yaml_scalar(&topic_url)));
        if let Some(author) = meta.author_username.as_deref().filter(|s| !s.trim().is_empty()) {
            out.push_str(&format!("author: {}\n", quote_yaml_scalar(author)));
        }
        if let Some(cat) = meta.category_name.as_deref().filter(|s| !s.trim().is_empty()) {
            out.push_str(&format!("category: {}\n", quote_yaml_scalar(cat)));
        }
        if !meta.tags.is_empty() {
            out.push_str("tags:\n");
            for tag in &meta.tags {
                let t = tag.trim();
                if !t.is_empty() {
                    out.push_str(&format!("  - {}\n", quote_yaml_scalar(t)));
                }
            }
        }
        if !meta.exported_at_iso.trim().is_empty() {
            out.push_str(&format!(
                "exported_at: {}\n",
                quote_yaml_scalar(&meta.exported_at_iso)
            ));
        }
        out.push_str("---\n\n");
    }

    out.push_str(&format!("# {}\n\n", meta.title.trim()));
    out.push_str(&format!("> 来源: {topic_url}\n"));
    let mut header_meta_parts = Vec::new();
    if let Some(cat) = meta.category_name.as_deref().filter(|s| !s.trim().is_empty()) {
        header_meta_parts.push(format!("分类: {cat}"));
    }
    if !meta.tags.is_empty() {
        let tag_list = meta
            .tags
            .iter()
            .map(|t| format!("#{t}"))
            .collect::<Vec<_>>()
            .join(" ");
        header_meta_parts.push(format!("标签: {tag_list}"));
    }
    if !meta.exported_at_iso.trim().is_empty() {
        header_meta_parts.push(format!("导出时间: {}", meta.exported_at_iso.trim()));
    }
    if !header_meta_parts.is_empty() {
        out.push_str(&format!("> {}\n", header_meta_parts.join(" · ")));
    }
    out.push_str("\n---\n\n");

    let mut stats = MarkdownRenderStats::default();
    for post in ordered {
        let (body, used_raw) =
            render_single_post_markdown_with_uploads(post, &meta.site_base_url, extra_upload_urls);
        if used_raw {
            stats.raw_posts += 1;
        } else {
            stats.fallback_posts += 1;
        }

        let display_suffix = post
            .display_name
            .as_deref()
            .map(str::trim)
            .filter(|n| !n.is_empty() && !n.eq_ignore_ascii_case(post.username.trim()))
            .map(|n| format!(" ({n})"))
            .unwrap_or_default();
        out.push_str(&format!(
            "## #{} @{}{}\n\n",
            post.post_number,
            post.username.trim(),
            display_suffix
        ));

        let mut post_meta_parts = Vec::new();
        if !post.created_at.trim().is_empty() {
            post_meta_parts.push(format!("发布于 {}", post.created_at.trim()));
        }
        if let Some(reply_no) = post.reply_to_post_number {
            if let Some(reply_user) = post
                .reply_to_username
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                post_meta_parts.push(format!("回复 #{reply_no} @{reply_user}"));
            } else {
                post_meta_parts.push(format!("回复 #{reply_no}"));
            }
        }
        if post.like_count > 0 {
            post_meta_parts.push(format!("点赞 {}", post.like_count));
        }
        if !post_meta_parts.is_empty() {
            out.push_str(&format!("> {}\n\n", post_meta_parts.join(" · ")));
        }

        if !body.is_empty() {
            out.push_str(&body);
            out.push_str("\n\n");
        }
        out.push_str("---\n\n");
    }

    (out, stats)
}

/// 将整个话题渲染为 Markdown 文档并返回 `raw` / 降级统计。
pub fn render_topic_markdown(
    meta: &TopicExportMeta,
    posts: &[ExportPostInput],
    opts: &TopicExportOptions,
) -> (String, MarkdownRenderStats) {
    render_topic_markdown_with_uploads(meta, posts, opts, &HashMap::new())
}

/// 将整个话题渲染为自包含 HTML5 文档；开启 `html_embed_images` 时自动将命中图片替换为 Data URI 并移除 `srcset`。
pub fn render_topic_html(
    meta: &TopicExportMeta,
    posts: &[ExportPostInput],
    opts: &TopicExportOptions,
    embedded_images: &HashMap<String, EmbeddedImageAsset>,
) -> HtmlRenderOutput {
    let mut ordered: Vec<&ExportPostInput> = posts.iter().collect();
    ordered.sort_by_key(|p| (p.post_number, p.id));

    let topic_url = meta.topic_url();
    let mut embedded_used_urls: HashSet<String> = HashSet::new();

    let mut out = String::new();
    out.push_str("<!DOCTYPE html>\n<html lang=\"zh-CN\">\n<head>\n");
    out.push_str("<meta charset=\"UTF-8\">\n");
    out.push_str("<meta name=\"viewport\" content=\"width=device-width, initial-scale=1.0\">\n");
    out.push_str(&format!(
        "<title>{}</title>\n<style>\n",
        escape_html_text(meta.title.trim())
    ));
    out.push_str(BASE_EXPORT_HTML_STYLES);
    if opts.html_dark_auto {
        out.push_str(DARK_AUTO_EXPORT_HTML_STYLES);
    }
    out.push_str("</style>\n</head>\n<body>\n");

    out.push_str("<header>\n");
    out.push_str(&format!("<h1>{}</h1>\n", escape_html_text(meta.title.trim())));
    out.push_str(&format!(
        "<p class=\"source\">来源: <a href=\"{url}\" target=\"_blank\" rel=\"noopener noreferrer\">{url}</a></p>\n",
        url = escape_html_text(&topic_url)
    ));

    let has_chips = meta
        .category_name
        .as_deref()
        .is_some_and(|s| !s.trim().is_empty())
        || !meta.tags.is_empty()
        || !meta.exported_at_iso.trim().is_empty();
    if has_chips {
        out.push_str("<div class=\"meta-row\">");
        if let Some(cat) = meta.category_name.as_deref().filter(|s| !s.trim().is_empty()) {
            out.push_str(&format!(
                "<span class=\"chip chip-category\">{}</span>",
                escape_html_text(cat)
            ));
        }
        for tag in &meta.tags {
            let t = tag.trim();
            if !t.is_empty() {
                out.push_str(&format!(
                    "<span class=\"chip chip-tag\">#{}</span>",
                    escape_html_text(t)
                ));
            }
        }
        if !meta.exported_at_iso.trim().is_empty() {
            out.push_str(&format!(
                "<span class=\"meta-time\">导出时间: {}</span>",
                escape_html_text(meta.exported_at_iso.trim())
            ));
        }
        out.push_str("</div>\n");
    }
    out.push_str("</header>\n");

    for post in ordered {
        let mut body_html = prepare_cooked_html_for_export(&post.cooked, &meta.site_base_url);
        if opts.html_embed_images && !embedded_images.is_empty() {
            body_html =
                embed_images_in_html(&body_html, embedded_images, &mut embedded_used_urls);
        }

        out.push_str("<article class=\"post\">\n");
        out.push_str("<div class=\"post-header\">");
        out.push_str(&format!(
            "<span class=\"post-number\">#{}</span>",
            post.post_number
        ));
        let display_label = match post
            .display_name
            .as_deref()
            .map(str::trim)
            .filter(|n| !n.is_empty() && !n.eq_ignore_ascii_case(post.username.trim()))
        {
            Some(display) => format!("{} (@{})", display, post.username.trim()),
            None => format!("@{}", post.username.trim()),
        };
        out.push_str(&format!(
            "<span class=\"username\">{}</span>",
            escape_html_text(&display_label)
        ));
        if let Some(reply_no) = post.reply_to_post_number {
            let reply_text = match post
                .reply_to_username
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                Some(u) => format!("回复 #{reply_no} @{u}"),
                None => format!("回复 #{reply_no}"),
            };
            out.push_str(&format!(
                "<span class=\"reply-badge\">{}</span>",
                escape_html_text(&reply_text)
            ));
        }
        if !post.created_at.trim().is_empty() {
            out.push_str(&format!(
                "<span class=\"post-time\">{}</span>",
                escape_html_text(post.created_at.trim())
            ));
        }
        out.push_str("</div>\n");
        out.push_str("<div class=\"post-content\">\n");
        out.push_str(&body_html);
        out.push_str("\n</div>\n</article>\n");
    }

    out.push_str("</body>\n</html>\n");
    HtmlRenderOutput {
        html: out,
        embedded_image_count: embedded_used_urls.len(),
    }
}

pub(crate) fn find_next_img_tag(lower: &str, from: usize) -> Option<(usize, usize)> {
    let mut scan = from;
    while let Some(rel) = lower[scan..].find("<img") {
        let start = scan + rel;
        let next = lower.as_bytes().get(start + 4).copied();
        let valid_boundary = matches!(next, Some(b' ' | b'\t' | b'\r' | b'\n' | b'/' | b'>'));
        if valid_boundary {
            let end_rel = find_tag_close_angle(&lower[start..])?;
            return Some((start, start + end_rel + 1));
        }
        scan = start + 4;
    }
    None
}

pub(crate) fn find_tag_close_angle(slice: &str) -> Option<usize> {
    let mut quote: Option<u8> = None;
    for (idx, b) in slice.bytes().enumerate() {
        match quote {
            Some(q) if b == q => quote = None,
            Some(_) => {}
            None if b == b'"' || b == b'\'' => quote = Some(b),
            None if b == b'>' => return Some(idx),
            None => {}
        }
    }
    None
}

pub(crate) fn extract_tag_inner_attrs(tag_slice: &str) -> &str {
    let trimmed = tag_slice.strip_suffix('>').unwrap_or(tag_slice);
    let trimmed = trimmed.strip_suffix('/').unwrap_or(trimmed);
    if let Some(ws_pos) = trimmed.find(|c: char| c.is_ascii_whitespace()) {
        &trimmed[ws_pos..]
    } else {
        ""
    }
}

fn embed_images_in_html(
    html: &str,
    assets: &HashMap<String, EmbeddedImageAsset>,
    used_urls: &mut HashSet<String>,
) -> String {
    let lower = html.to_ascii_lowercase();
    let mut out = String::with_capacity(html.len());
    let mut cursor = 0usize;
    while let Some((start, end)) = find_next_img_tag(&lower, cursor) {
        out.push_str(&html[cursor..start]);
        let tag = &html[start..end];
        let attrs = extract_tag_inner_attrs(tag);
        if let Some(src) = extract_attr(attrs, "src")
            && let Some(asset) = assets.get(src.trim())
        {
            let b64 = BASE64_STANDARD.encode(&asset.bytes);
            let data_uri = format!("data:{};base64,{b64}", asset.mime);
            let rewritten = rewrite_img_tag_src_and_strip_srcset(tag, &data_uri);
            used_urls.insert(src.trim().to_string());
            out.push_str(&rewritten);
        } else {
            out.push_str(tag);
        }
        cursor = end;
    }
    out.push_str(&html[cursor..]);
    out
}

/// 在单个 `<img ...>` 标签内重写 `src` 属性为 Data URI，并移除 `srcset` / `data-orig-src` 防止离线回退联网请求。
fn rewrite_img_tag_src_and_strip_srcset(tag: &str, data_uri: &str) -> String {
    let self_closing = tag.trim_end().ends_with("/>");
    let inner = extract_tag_inner_attrs(tag);
    let attrs = parse_html_attributes(inner);
    let mut out = String::with_capacity(tag.len() + data_uri.len());
    out.push_str("<img");
    let mut wrote_src = false;
    for (name, value) in attrs {
        let lower = name.to_ascii_lowercase();
        if lower == "srcset" {
            continue;
        }
        if lower == "src" {
            out.push_str(&format!(" src=\"{data_uri}\""));
            wrote_src = true;
            continue;
        }
        match value {
            Some(v) => out.push_str(&format!(" {name}=\"{v}\"")),
            None => out.push_str(&format!(" {name}")),
        }
    }
    if !wrote_src {
        out.push_str(&format!(" src=\"{data_uri}\""));
    }
    if self_closing {
        out.push_str(" />");
    } else {
        out.push('>');
    }
    out
}

fn parse_html_attributes(attrs: &str) -> Vec<(&str, Option<&str>)> {
    let bytes = attrs.as_bytes();
    let len = bytes.len();
    let mut i = 0usize;
    let mut out = Vec::new();
    while i < len {
        while i < len && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= len {
            break;
        }
        let name_start = i;
        while i < len && !bytes[i].is_ascii_whitespace() && bytes[i] != b'=' {
            i += 1;
        }
        let name = &attrs[name_start..i];
        while i < len && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i < len && bytes[i] == b'=' {
            i += 1;
            while i < len && bytes[i].is_ascii_whitespace() {
                i += 1;
            }
            if i < len && (bytes[i] == b'"' || bytes[i] == b'\'') {
                let quote = bytes[i];
                i += 1;
                let val_start = i;
                while i < len && bytes[i] != quote {
                    i += 1;
                }
                let val = &attrs[val_start..i];
                if i < len {
                    i += 1;
                }
                out.push((name, Some(val)));
            } else {
                let val_start = i;
                while i < len && !bytes[i].is_ascii_whitespace() {
                    i += 1;
                }
                out.push((name, Some(&attrs[val_start..i])));
            }
        } else {
            out.push((name, None));
        }
    }
    out
}

pub(crate) fn find_paired_tag_block(input: &str, tag: &str, from: usize) -> Option<(usize, usize, usize, usize)> {
    let lower = input.to_ascii_lowercase();
    let open_prefix = format!("<{tag}");
    let close_pat = format!("</{tag}>");
    let mut scan = from;
    while let Some(rel) = lower[scan..].find(&open_prefix) {
        let start = scan + rel;
        let boundary = lower.as_bytes().get(start + open_prefix.len()).copied();
        if !matches!(boundary, Some(b' ' | b'\t' | b'\r' | b'\n' | b'>')) {
            scan = start + open_prefix.len();
            continue;
        }
        let open_end_rel = find_tag_close_angle(&lower[start..])?;
        let inner_start = start + open_end_rel + 1;

        // 简单嵌套深度追踪
        let mut depth = 1usize;
        let mut inner_scan = inner_start;
        while inner_scan < lower.len() {
            let next_open = find_next_open_tag(&lower, tag, inner_scan);
            let next_close = lower[inner_scan..].find(&close_pat).map(|p| inner_scan + p);
            match (next_open, next_close) {
                (Some(o), Some(c)) if o < c => {
                    depth += 1;
                    inner_scan = o + open_prefix.len();
                }
                (_, Some(c)) => {
                    depth -= 1;
                    if depth == 0 {
                        return Some((start, inner_start, c, c + close_pat.len()));
                    }
                    inner_scan = c + close_pat.len();
                }
                _ => return None,
            }
        }
        return None;
    }
    None
}

fn find_next_open_tag(lower: &str, tag: &str, from: usize) -> Option<usize> {
    let prefix = format!("<{tag}");
    let mut scan = from;
    while let Some(rel) = lower[scan..].find(&prefix) {
        let pos = scan + rel;
        let next = lower.as_bytes().get(pos + prefix.len()).copied();
        if matches!(next, Some(b' ' | b'\t' | b'\r' | b'\n' | b'>')) {
            return Some(pos);
        }
        scan = pos + prefix.len();
    }
    None
}

fn extract_code_lang(attrs: &str) -> String {
    let Some(class_val) = extract_attr(attrs, "class") else {
        return String::new();
    };
    for tok in class_val.split_whitespace() {
        if let Some(lang) = tok
            .strip_prefix("lang-")
            .or_else(|| tok.strip_prefix("language-"))
        {
            let clean = lang.trim();
            if !clean.is_empty() && !clean.eq_ignore_ascii_case("auto") {
                return clean.to_string();
            }
        }
    }
    String::new()
}

fn build_code_fence(code: &str, lang: &str) -> String {
    let mut max_run = 0usize;
    let mut cur_run = 0usize;
    for ch in code.chars() {
        if ch == '`' {
            cur_run += 1;
            max_run = max_run.max(cur_run);
        } else {
            cur_run = 0;
        }
    }
    let fence = "`".repeat((max_run + 1).max(3));
    let trimmed_code = code.trim_end_matches('\n');
    format!("\n\n{fence}{lang}\n{trimmed_code}\n{fence}\n\n")
}

fn extract_pre_code_blocks(input: &str, blocks: &mut Vec<String>) -> String {
    let mut out = String::with_capacity(input.len());
    let mut cursor = 0usize;
    while let Some((start, inner_start, inner_end, end)) = find_paired_tag_block(input, "pre", cursor)
    {
        out.push_str(&input[cursor..start]);
        let pre_attrs = extract_tag_inner_attrs(&input[start..inner_start]);
        let inner = &input[inner_start..inner_end];
        let (lang, raw_code_html) =
            if let Some((cs, ci_s, ci_e, _ce)) = find_paired_tag_block(inner, "code", 0) {
                let c_attrs = extract_tag_inner_attrs(&inner[cs..ci_s]);
                let detected = extract_code_lang(c_attrs);
                let detected = if detected.is_empty() {
                    extract_code_lang(pre_attrs)
                } else {
                    detected
                };
                (detected, &inner[ci_s..ci_e])
            } else {
                (extract_code_lang(pre_attrs), inner)
            };
        let code_plain = decode_basic_entities(&strip_remaining_html_tags(raw_code_html));
        let idx = blocks.len();
        blocks.push(build_code_fence(&code_plain, &lang));
        out.push_str(&format!("\u{E000}CODEBLOCK_{idx}\u{E001}"));
        cursor = end;
    }
    out.push_str(&input[cursor..]);
    out
}

fn convert_html_tables(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut cursor = 0usize;
    while let Some((start, inner_start, inner_end, end)) =
        find_paired_tag_block(input, "table", cursor)
    {
        out.push_str(&input[cursor..start]);
        let table_inner = &input[inner_start..inner_end];
        let mut rows: Vec<Vec<String>> = Vec::new();
        let mut r_cursor = 0usize;
        while let Some((_rs, ri_s, ri_e, r_end)) = find_paired_tag_block(table_inner, "tr", r_cursor)
        {
            let row_html = &table_inner[ri_s..ri_e];
            let mut cells = Vec::new();
            let mut c_cursor = 0usize;
            loop {
                let next_th = find_paired_tag_block(row_html, "th", c_cursor);
                let next_td = find_paired_tag_block(row_html, "td", c_cursor);
                let picked = match (next_th, next_td) {
                    (Some(a), Some(b)) => Some(if a.0 <= b.0 { a } else { b }),
                    (Some(a), None) => Some(a),
                    (None, Some(b)) => Some(b),
                    (None, None) => None,
                };
                let Some((_cs, ci_s, ci_e, c_end)) = picked else {
                    break;
                };
                let cell_raw = &row_html[ci_s..ci_e];
                let cell_md = decode_basic_entities(&strip_remaining_html_tags(
                    &convert_inline_formatting_tags(&convert_img_tags_to_markdown(
                        &convert_anchor_tags(cell_raw),
                    )),
                ))
                .replace(['\r', '\n'], " ")
                .replace('|', "\\|")
                .trim()
                .to_string();
                cells.push(cell_md);
                c_cursor = c_end;
            }
            if !cells.is_empty() {
                rows.push(cells);
            }
            r_cursor = r_end;
        }
        if !rows.is_empty() {
            let col_count = rows.iter().map(Vec::len).max().unwrap_or(1);
            out.push_str("\n\n");
            for (r_idx, row) in rows.iter().enumerate() {
                let mut padded = row.clone();
                padded.resize(col_count, String::new());
                out.push_str(&format!("| {} |\n", padded.join(" | ")));
                if r_idx == 0 {
                    let sep = vec!["---"; col_count].join(" | ");
                    out.push_str(&format!("| {sep} |\n"));
                }
            }
            out.push('\n');
        }
        cursor = end;
    }
    out.push_str(&input[cursor..]);
    out
}

fn convert_blockquotes(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut cursor = 0usize;
    while let Some((start, inner_start, inner_end, end)) =
        find_paired_tag_block(input, "blockquote", cursor)
    {
        out.push_str(&input[cursor..start]);
        let inner = &input[inner_start..inner_end];
        let inner_md = collapse_excess_blank_lines(&strip_remaining_html_tags(
            &convert_inline_formatting_tags(&convert_img_tags_to_markdown(
                &convert_anchor_tags(&convert_heading_tags(inner)),
            )),
        ));
        if !inner_md.is_empty() {
            out.push_str("\n\n");
            for line in inner_md.lines() {
                if line.trim().is_empty() {
                    out.push_str(">\n");
                } else {
                    out.push_str(&format!("> {line}\n"));
                }
            }
            out.push('\n');
        }
        cursor = end;
    }
    out.push_str(&input[cursor..]);
    out
}

fn convert_heading_tags(input: &str) -> String {
    let mut text = input.to_string();
    for level in (1..=6).rev() {
        let tag = format!("h{level}");
        let hashes = "#".repeat(level);
        let mut out = String::with_capacity(text.len());
        let mut cursor = 0usize;
        while let Some((start, inner_start, inner_end, end)) =
            find_paired_tag_block(&text, &tag, cursor)
        {
            out.push_str(&text[cursor..start]);
            let inner = text[inner_start..inner_end].trim();
            out.push_str(&format!("\n\n{hashes} {inner}\n\n"));
            cursor = end;
        }
        out.push_str(&text[cursor..]);
        text = out;
    }
    text
}

fn convert_anchor_tags(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut cursor = 0usize;
    while let Some((start, inner_start, inner_end, end)) =
        find_paired_tag_block(input, "a", cursor)
    {
        out.push_str(&input[cursor..start]);
        let attrs = extract_tag_inner_attrs(&input[start..inner_start]);
        let inner = &input[inner_start..inner_end];
        if let Some(href) = extract_attr(attrs, "href") {
            let href = href.trim();
            let label = inner.trim();
            if label.is_empty() {
                out.push_str(href);
            } else {
                out.push_str(&format!("[{label}]({href})"));
            }
        } else {
            out.push_str(inner);
        }
        cursor = end;
    }
    out.push_str(&input[cursor..]);
    out
}

fn convert_img_tags_to_markdown(input: &str) -> String {
    let lower = input.to_ascii_lowercase();
    let mut out = String::with_capacity(input.len());
    let mut cursor = 0usize;
    while let Some((start, end)) = find_next_img_tag(&lower, cursor) {
        out.push_str(&input[cursor..start]);
        let tag = &input[start..end];
        let attrs = extract_tag_inner_attrs(tag);
        let alt = extract_attr(attrs, "alt").unwrap_or_default();
        if let Some(src) = extract_attr(attrs, "src") {
            if extract_attr(attrs, "class").is_some_and(|c| c.contains("emoji")) && !alt.is_empty() {
                out.push_str(&alt);
            } else {
                out.push_str(&format!("![{alt}]({})", src.trim()));
            }
        } else if !alt.is_empty() {
            out.push_str(&alt);
        }
        cursor = end;
    }
    out.push_str(&input[cursor..]);
    out
}

fn convert_inline_formatting_tags(input: &str) -> String {
    let mut text = input.to_string();
    // 行内 code
    text = wrap_paired_tag(&text, "code", "`", "`");
    text = wrap_paired_tag(&text, "strong", "**", "**");
    text = wrap_paired_tag(&text, "b", "**", "**");
    text = wrap_paired_tag(&text, "em", "*", "*");
    text = wrap_paired_tag(&text, "i", "*", "*");
    text = wrap_paired_tag(&text, "del", "~~", "~~");
    text = wrap_paired_tag(&text, "s", "~~", "~~");

    // 列表、分割线与段落换行
    text = replace_tag_case_insensitive(&text, "br", "\n");
    text = replace_tag_case_insensitive(&text, "hr", "\n\n---\n\n");
    text = replace_open_tag_case_insensitive(&text, "li", "\n- ");
    text = replace_close_tag_case_insensitive(&text, "li", "");
    text = replace_open_tag_case_insensitive(&text, "ul", "\n");
    text = replace_close_tag_case_insensitive(&text, "ul", "\n\n");
    text = replace_open_tag_case_insensitive(&text, "ol", "\n");
    text = replace_close_tag_case_insensitive(&text, "ol", "\n\n");
    text = replace_open_tag_case_insensitive(&text, "p", "\n");
    text = replace_close_tag_case_insensitive(&text, "p", "\n\n");
    text
}

fn wrap_paired_tag(input: &str, tag: &str, prefix: &str, suffix: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut cursor = 0usize;
    while let Some((start, inner_start, inner_end, end)) =
        find_paired_tag_block(input, tag, cursor)
    {
        out.push_str(&input[cursor..start]);
        let inner = &input[inner_start..inner_end];
        if !inner.is_empty() {
            out.push_str(prefix);
            out.push_str(inner);
            out.push_str(suffix);
        }
        cursor = end;
    }
    out.push_str(&input[cursor..]);
    out
}

fn replace_tag_case_insensitive(input: &str, tag: &str, replacement: &str) -> String {
    let lower = input.to_ascii_lowercase();
    let prefix = format!("<{tag}");
    let mut out = String::with_capacity(input.len());
    let mut cursor = 0usize;
    while let Some(rel) = lower[cursor..].find(&prefix) {
        let start = cursor + rel;
        let next = lower.as_bytes().get(start + prefix.len()).copied();
        if matches!(next, Some(b' ' | b'\t' | b'\r' | b'\n' | b'/' | b'>'))
            && let Some(end_rel) = find_tag_close_angle(&lower[start..])
        {
            out.push_str(&input[cursor..start]);
            out.push_str(replacement);
            cursor = start + end_rel + 1;
            continue;
        }
        let end = start + prefix.len();
        out.push_str(&input[cursor..end]);
        cursor = end;
    }
    out.push_str(&input[cursor..]);
    out
}

fn replace_open_tag_case_insensitive(input: &str, tag: &str, replacement: &str) -> String {
    let lower = input.to_ascii_lowercase();
    let prefix = format!("<{tag}");
    let mut out = String::with_capacity(input.len());
    let mut cursor = 0usize;
    while let Some(rel) = lower[cursor..].find(&prefix) {
        let start = cursor + rel;
        let next = lower.as_bytes().get(start + prefix.len()).copied();
        if matches!(next, Some(b' ' | b'\t' | b'\r' | b'\n' | b'>'))
            && let Some(end_rel) = find_tag_close_angle(&lower[start..])
        {
            out.push_str(&input[cursor..start]);
            out.push_str(replacement);
            cursor = start + end_rel + 1;
            continue;
        }
        let end = start + prefix.len();
        out.push_str(&input[cursor..end]);
        cursor = end;
    }
    out.push_str(&input[cursor..]);
    out
}

fn replace_close_tag_case_insensitive(input: &str, tag: &str, replacement: &str) -> String {
    let lower = input.to_ascii_lowercase();
    let pat = format!("</{tag}>");
    let mut out = String::with_capacity(input.len());
    let mut cursor = 0usize;
    while let Some(rel) = lower[cursor..].find(&pat) {
        let start = cursor + rel;
        out.push_str(&input[cursor..start]);
        out.push_str(replacement);
        cursor = start + pat.len();
    }
    out.push_str(&input[cursor..]);
    out
}

pub(crate) fn strip_remaining_html_tags(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut chars = input.char_indices().peekable();
    while let Some((_, ch)) = chars.next() {
        if ch == '<' {
            let mut closed = false;
            let mut quote: Option<char> = None;
            for (_, inner) in chars.by_ref() {
                match quote {
                    Some(q) if inner == q => quote = None,
                    Some(_) => {}
                    None if inner == '"' || inner == '\'' => quote = Some(inner),
                    None if inner == '>' => {
                        closed = true;
                        break;
                    }
                    None => {}
                }
            }
            if !closed {
                out.push('<');
            }
        } else {
            out.push(ch);
        }
    }
    out
}

pub(crate) fn collapse_excess_blank_lines(input: &str) -> String {
    let normalized = input.replace("\r\n", "\n").replace('\r', "\n");
    let mut out = String::with_capacity(normalized.len());
    let mut blank_run = 0usize;
    for line in normalized.lines() {
        if line.trim().is_empty() {
            blank_run += 1;
            if blank_run <= 1 && !out.is_empty() {
                out.push('\n');
            }
        } else {
            blank_run = 0;
            out.push_str(line.trim_end());
            out.push('\n');
        }
    }
    out.trim().to_string()
}

const BASE_EXPORT_HTML_STYLES: &str = r#"
:root {
  --primary: #222222;
  --primary-medium: #64748b;
  --primary-low: #d4dce3;
  --primary-very-low: #f1f5f9;
  --secondary: #ffffff;
  --tertiary: #0969da;
  --tertiary-low: #e6f0ff;
  --highlight: #fff3a3;
  --del-bg: #ffeef0;
  --ins-bg: #e6ffed;
}
* { box-sizing: border-box; }
body {
  font-family: -apple-system, BlinkMacSystemFont, 'Segoe UI', Roboto, 'Helvetica Neue', Arial, 'Noto Sans SC', 'PingFang SC', 'Microsoft YaHei', sans-serif;
  max-width: 840px;
  margin: 0 auto;
  padding: 28px 24px 56px;
  line-height: 1.65;
  color: var(--primary);
  background: var(--secondary);
}
header {
  margin-bottom: 28px;
  padding-bottom: 18px;
  border-bottom: 1px solid var(--primary-low);
}
h1 { font-size: 1.6rem; margin: 0 0 10px; line-height: 1.35; }
.source { margin: 0; color: var(--primary-medium); font-size: 0.875rem; word-break: break-all; }
.source a { color: var(--tertiary); text-decoration: none; }
.source a:hover { text-decoration: underline; }
.meta-row { display: flex; flex-wrap: wrap; align-items: center; gap: 8px; margin-top: 12px; }
.chip {
  display: inline-block;
  padding: 2px 10px;
  border-radius: 999px;
  font-size: 0.75rem;
  border: 1px solid var(--primary-low);
  background: var(--primary-very-low);
  color: var(--primary);
}
.chip-category { background: var(--tertiary-low); color: var(--tertiary); border-color: transparent; font-weight: 600; }
.meta-time { color: var(--primary-medium); font-size: 0.78rem; }
.post { margin-bottom: 28px; padding-bottom: 20px; border-bottom: 1px solid var(--primary-low); }
.post:last-child { border-bottom: none; }
.post-header { margin-bottom: 12px; display: flex; flex-wrap: wrap; align-items: center; gap: 8px; }
.post-number {
  display: inline-block;
  padding: 2px 8px;
  background: var(--tertiary-low);
  color: var(--tertiary);
  border-radius: 5px;
  font-size: 0.75rem;
  font-weight: 700;
}
.username { color: var(--primary); font-size: 0.88rem; font-weight: 600; }
.reply-badge {
  font-size: 0.75rem;
  color: var(--primary-medium);
  background: var(--primary-very-low);
  padding: 1px 7px;
  border-radius: 4px;
}
.post-time { margin-left: auto; color: var(--primary-medium); font-size: 0.78rem; }
.post-content { font-size: 0.95rem; line-height: 1.65; overflow-wrap: break-word; }
.post-content > *:first-child { margin-top: 0; }
.post-content > *:last-child { margin-bottom: 0; }
.post-content h1, .post-content h2, .post-content h3, .post-content h4, .post-content h5, .post-content h6 {
  margin: 1.4rem 0 0.6rem;
  line-height: 1.35;
}
.post-content a { color: var(--tertiary); text-decoration: none; overflow-wrap: break-word; }
.post-content a:hover { text-decoration: underline; }
.post-content img { max-width: 100%; height: auto; border-radius: 6px; }
.post-content img.emoji { width: 1.25em; height: 1.25em; vertical-align: text-bottom; border-radius: 0; }
.post-content code {
  background: var(--primary-very-low);
  padding: 2px 5px;
  border-radius: 4px;
  font-family: 'Cascadia Mono', 'SF Mono', Consolas, Menlo, monospace;
  font-size: 0.875em;
}
.post-content pre {
  background: var(--primary-very-low);
  padding: 14px;
  border-radius: 8px;
  overflow-x: auto;
  border: 1px solid var(--primary-low);
  margin: 1em 0;
}
.post-content pre code { display: block; padding: 0; background: none; white-space: pre; line-height: 1.5; }
.hljs-comment, .hljs-doctag, .hljs-meta { color: #6a737d; font-style: italic; }
.hljs-keyword, .hljs-subst { color: #d73a49; }
.hljs-number { color: #005cc5; }
.hljs-string, .hljs-template-tag, .hljs-template-variable { color: #032f62; }
.hljs-title { color: #6f42c1; }
.hljs-name { color: #22863a; }
.hljs-attr { color: #005cc5; }
.hljs-variable { color: #e36209; }
.hljs-deletion { background: var(--del-bg); color: #b31d28; }
.hljs-addition { background: var(--ins-bg); color: #22863a; }
.post-content blockquote {
  margin: 1em 0;
  padding: 0.75em 1em;
  border-left: 4px solid var(--primary-low);
  background: var(--primary-very-low);
  border-radius: 0 6px 6px 0;
}
aside.quote { margin: 1em 0; background: var(--primary-very-low); border-radius: 8px; overflow: hidden; border: 1px solid var(--primary-low); }
aside.quote .title { padding: 8px 12px; background: var(--primary-low); font-size: 0.875rem; display: flex; align-items: center; gap: 6px; }
aside.quote .title img.avatar { width: 20px; height: 20px; border-radius: 50%; }
aside.quote blockquote { margin: 0; padding: 12px; border-left: none; background: none; }
.post-content ul, .post-content ol { margin: 1em 0; padding-left: 1.8em; }
.post-content li { margin: 0.25em 0; }
.post-content table { width: 100%; border-collapse: collapse; margin: 1em 0; font-size: 0.9rem; }
.post-content thead th { text-align: left; padding: 8px; border-bottom: 2px solid var(--primary-low); }
.post-content tbody td { padding: 8px; border-bottom: 1px solid var(--primary-low); }
.post-content hr { border: none; border-top: 1px solid var(--primary-low); margin: 1.5em 0; }
.post-content mark { background: var(--highlight); padding: 0 2px; }
.post-content del { background: var(--del-bg); text-decoration: line-through; }
.post-content ins { background: var(--ins-bg); text-decoration: underline; }
a.mention, a.mention-group { background: var(--primary-very-low); padding: 2px 6px; border-radius: 8px; font-size: 0.92em; }
kbd {
  border: 1px solid var(--primary-low);
  border-bottom-width: 2px;
  background: var(--primary-very-low);
  border-radius: 4px;
  padding: 1px 6px;
  font-size: 0.86em;
}
details { margin: 1em 0; padding: 0.6em 0.9em; background: var(--primary-very-low); border-radius: 8px; border: 1px solid var(--primary-low); }
details summary { cursor: pointer; font-weight: 600; }
.poll, .onebox { margin: 1em 0; padding: 12px; border: 1px solid var(--primary-low); border-radius: 8px; background: var(--primary-very-low); }
@media (max-width: 600px) {
  body { padding: 14px; }
  .post-time { margin-left: 0; width: 100%; }
  .post-content table { display: block; overflow-x: auto; }
}
@media print {
  body { max-width: none; padding: 0; background: #fff; color: #000; }
  .source a::after, .post-content a::after { content: " (" attr(href) ")"; font-size: 0.78em; color: #555; }
  .post-content pre { white-space: pre-wrap; max-height: none; }
}
"#;

const DARK_AUTO_EXPORT_HTML_STYLES: &str = r#"
@media (prefers-color-scheme: dark) {
  :root {
    --primary: #e6edf3;
    --primary-medium: #9198a1;
    --primary-low: #30363d;
    --primary-very-low: #161b22;
    --secondary: #0d1117;
    --tertiary: #58a6ff;
    --tertiary-low: #13233a;
    --highlight: #5a4a00;
    --del-bg: #3d1d22;
    --ins-bg: #153520;
  }
  .hljs-comment, .hljs-doctag, .hljs-meta { color: #8b949e; }
  .hljs-keyword, .hljs-subst { color: #ff7b72; }
  .hljs-number { color: #79c0ff; }
  .hljs-string, .hljs-template-tag, .hljs-template-variable { color: #a5d6ff; }
  .hljs-title { color: #d2a8ff; }
  .hljs-name { color: #7ee787; }
  .hljs-attr { color: #79c0ff; }
  .hljs-variable { color: #ffa657; }
  .hljs-deletion { color: #ffa198; }
  .hljs-addition { color: #7ee787; }
}
"#;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sanitize_export_filename_handles_unicode_illegal_chars_and_reserved_names() {
        assert_eq!(
            sanitize_export_filename("Rust / GPUI: 讨论? *最佳实践*", 12, "md"),
            "Rust_GPUI_讨论_最佳实践.md"
        );
        assert_eq!(sanitize_export_filename("CON", 99, "html"), "topic_99.html");
        assert_eq!(sanitize_export_filename("nul.txt", 7, "md"), "topic_7.md");
        assert_eq!(sanitize_export_filename("   ...  ", 42, ".MD"), "topic_42.md");

        let long_cjk = "测试超长中文标题".repeat(12);
        let out = sanitize_export_filename(&long_cjk, 1, "md");
        assert!(out.ends_with(".md"));
        assert!(out.strip_suffix(".md").unwrap().chars().count() <= 50);
    }

    #[test]
    fn cooked_html_to_markdown_preserves_structure_code_fences_links_images_and_tables() {
        let html = r#"
<div class="meta"><span>noise</span></div>
<h2>标题二</h2>
<p>查看 <a href="/t/demo/10">链接</a> 与 <strong>加粗</strong> 和 <code>x &lt; 1</code></p>
<p><img src="//cdn.ldstatic.com/a.png" alt="配图"></p>
<pre><code class="lang-rust">fn main() {
    let s = "```nested```";
}</code></pre>
<blockquote><p>引用内容</p></blockquote>
<table><thead><tr><th>列A</th><th>列B</th></tr></thead><tbody><tr><td>1</td><td>a|b</td></tr></tbody></table>
"#;
        let md = cooked_html_to_markdown(html, "https://linux.do");
        assert!(md.contains("## 标题二"), "{md}");
        assert!(md.contains("[链接](https://linux.do/t/demo/10)"), "{md}");
        assert!(md.contains("**加粗**"), "{md}");
        assert!(md.contains("`x < 1`"), "{md}");
        assert!(md.contains("![配图](https://cdn.ldstatic.com/a.png)"), "{md}");
        assert!(md.contains("````rust"), "应自动使用 4 个反引号包裹嵌套围栏:\n{md}");
        assert!(md.contains("> 引用内容"), "{md}");
        assert!(md.contains("| 列A | 列B |"), "{md}");
        assert!(md.contains("| 1 | a\\|b |"), "{md}");
        assert!(!md.contains("noise"), "{md}");
    }

    #[test]
    fn render_topic_markdown_prefers_raw_falls_back_cleanly_and_escapes_frontmatter() {
        let meta = TopicExportMeta {
            topic_id: 100,
            title: "含 \"引号\" 的标题".into(),
            slug: "quoted-title".into(),
            site_base_url: "https://idcflare.com".into(),
            category_name: Some("开发调优".into()),
            tags: vec!["rust".into(), "gpui".into()],
            author_username: Some("alice".into()),
            created_at: "2026-12-20 00:00".into(),
            exported_at_iso: "2026-12-20 00:10".into(),
        };
        let posts = vec![
            ExportPostInput {
                id: 2,
                post_number: 2,
                username: "bob".into(),
                display_name: Some("Bob".into()),
                created_at: "2026-12-20 00:05".into(),
                reply_to_post_number: Some(1),
                reply_to_username: Some("alice".into()),
                cooked: "<p>降级 <strong>内容</strong></p>".into(),
                raw: None,
                ..Default::default()
            },
            ExportPostInput {
                id: 1,
                post_number: 1,
                username: "alice".into(),
                created_at: "2026-12-20 00:00".into(),
                cooked: "<p>ignored</p>".into(),
                raw: Some("原始 **Markdown**".into()),
                ..Default::default()
            },
        ];
        let opts = TopicExportOptions {
            include_frontmatter: true,
            ..Default::default()
        };
        let (md, stats) = render_topic_markdown(&meta, &posts, &opts);
        assert_eq!(stats.raw_posts, 1);
        assert_eq!(stats.fallback_posts, 1);
        assert!(md.contains("title: \"含 \\\"引号\\\" 的标题\""), "{md}");
        assert!(md.contains("source: \"https://idcflare.com/t/quoted-title/100\""), "{md}");
        let pos1 = md.find("## #1 @alice").unwrap();
        let pos2 = md.find("## #2 @bob").unwrap();
        assert!(pos1 < pos2, "必须按楼层号升序输出");
        assert!(md.contains("原始 **Markdown**"));
        assert!(md.contains("降级 **内容**"));
    }

    #[test]
    fn render_topic_html_escapes_meta_absolutizes_urls_embeds_base64_and_strips_srcset() {
        let meta = TopicExportMeta {
            topic_id: 200,
            title: "<script>alert(1)</script> 测试".into(),
            slug: "xss-test".into(),
            site_base_url: "https://linux.do".into(),
            category_name: Some("杂谈".into()),
            tags: vec!["tag&1".into()],
            exported_at_iso: "2026-12-20 00:10".into(),
            ..Default::default()
        };
        let posts = vec![ExportPostInput {
            id: 1,
            post_number: 1,
            username: "alice".into(),
            cooked: r#"<p><img src="/uploads/demo.png" srcset="/uploads/demo_2x.png 2x" alt="图"></p><p><a href="/t/other/1">站内链接</a></p>"#.into(),
            ..Default::default()
        }];
        let mut assets = HashMap::new();
        assets.insert(
            "https://linux.do/uploads/demo.png".to_string(),
            EmbeddedImageAsset {
                mime: "image/png".into(),
                bytes: vec![1, 2, 3, 4],
            },
        );
        let opts = TopicExportOptions {
            html_embed_images: true,
            html_dark_auto: true,
            ..Default::default()
        };
        let urls = extract_html_embeddable_image_urls(&posts, &meta.site_base_url);
        assert_eq!(urls, vec!["https://linux.do/uploads/demo.png"]);

        let rendered = render_topic_html(&meta, &posts, &opts, &assets);
        assert_eq!(rendered.embedded_image_count, 1);
        assert!(rendered.html.contains("&lt;script&gt;alert(1)&lt;/script&gt;"));
        assert!(!rendered.html.contains("<script>alert(1)</script>"));
        assert!(rendered.html.contains("data:image/png;base64,AQIDBA=="));
        assert!(!rendered.html.contains("srcset="), "内嵌图片后必须剥离 srcset");
        assert!(rendered.html.contains("href=\"https://linux.do/t/other/1\""));
        assert!(rendered.html.contains("prefers-color-scheme: dark"));
    }

    #[test]
    fn upload_short_urls_resolve_from_cooked_base62_and_sha1_and_skip_code_blocks() {
        // 真实 SHA-1 与 Discourse Base62 编码测试（1 字节 0x01 => "1"）
        assert_eq!(
            decode_discourse_base62_to_sha1_hex("1").as_deref(),
            Some("0000000000000000000000000000000000000001")
        );
        // 大小写敏感验证：'a' = 10, 'A' = 36
        assert_eq!(
            decode_discourse_base62_to_sha1_hex("a").as_deref(),
            Some("000000000000000000000000000000000000000a")
        );
        assert_eq!(
            decode_discourse_base62_to_sha1_hex("A").as_deref(),
            Some("0000000000000000000000000000000000000024")
        );

        let sha1_key = "vDdjvSeQQfOVGqb7CphQcMU5f3C";
        let sha1_hex = decode_discourse_base62_to_sha1_hex(sha1_key).unwrap();
        assert_eq!(sha1_hex.len(), 40);

        let cooked = format!(
            r#"
<p><div class="lightbox-wrapper"><a class="lightbox" href="https://cdn3.ldstatic.com/original/4X/a/b/lightbox_orig.png"><img src="https://cdn3.ldstatic.com/optimized/4X/a/b/lightbox_opt.png" data-base62-sha1="lbKey123"></a></div></p>
<p><img src="https://cdn3.ldstatic.com/optimized/4X/1/2/{sha1_hex}_2_492x500.jpeg"></p>
<p><a href="https://cdn3.ldstatic.com/original/4X/1/2/{sha1_hex}.jpeg">原图</a></p>
<p><img src="https://linux.do/uploads/short-url/blockedKey.png" data-base62-sha1="blockedKey"></p>
"#
        );
        let raw = r#"
原图1 ![a|100x100](upload://lbKey123.png)
原图2 ![b](upload://vDdjvSeQQfOVGqb7CphQcMU5f3C.jpeg)
禁止跳转 ![c](upload://blockedKey.png)
补查图 ![d](upload://lookupKey.webp)
行内代码 `upload://lbKey123.png` 不应替换。

```markdown
![code](upload://lbKey123.png)
```

~~~text
![tilde](upload://vDdjvSeQQfOVGqb7CphQcMU5f3C.jpeg)
~~~
"#;

        let extracted = extract_markdown_upload_short_urls(raw);
        assert_eq!(
            extracted,
            vec![
                "upload://lbKey123.png".to_string(),
                "upload://vDdjvSeQQfOVGqb7CphQcMU5f3C.jpeg".to_string(),
                "upload://blockedKey.png".to_string(),
                "upload://lookupKey.webp".to_string(),
            ]
        );

        let post = ExportPostInput {
            id: 1,
            post_number: 1,
            username: "alice".into(),
            cooked,
            raw: Some(raw.into()),
            ..Default::default()
        };

        let unresolved = collect_unresolved_markdown_upload_urls(std::slice::from_ref(&post), "https://linux.do");
        assert_eq!(
            unresolved,
            vec![
                "upload://blockedKey.png".to_string(),
                "upload://lookupKey.webp".to_string(),
            ]
        );

        let mut extra = HashMap::new();
        extra.insert(
            "upload://lookupKey.webp".to_string(),
            "https://cdn3.ldstatic.com/original/4X/9/9/lookup.webp".to_string(),
        );
        extra.insert(
            "upload://blockedKey.png".to_string(),
            "https://linux.do/uploads/short-url/blockedKey.png".to_string(),
        );

        let meta = TopicExportMeta {
            topic_id: 3392369,
            title: "测试图片直链".into(),
            slug: "test-cdn".into(),
            site_base_url: "https://linux.do".into(),
            ..Default::default()
        };
        let (md, stats) = render_topic_markdown_with_uploads(
            &meta,
            &[post],
            &TopicExportOptions::default(),
            &extra,
        );
        assert_eq!(stats.raw_posts, 1);
        assert_eq!(stats.fallback_posts, 0);
        assert!(
            md.contains("![a|100x100](https://cdn3.ldstatic.com/original/4X/a/b/lightbox_orig.png)"),
            "{md}"
        );
        assert!(
            md.contains(&format!(
                "![b](https://cdn3.ldstatic.com/original/4X/1/2/{sha1_hex}.jpeg)"
            )),
            "{md}"
        );
        assert!(
            md.contains("![d](https://cdn3.ldstatic.com/original/4X/9/9/lookup.webp)"),
            "{md}"
        );
        assert!(
            md.contains("![c](upload://blockedKey.png)"),
            "short-url 跳转不应被误写为直链:\n{md}"
        );
        assert!(md.contains("`upload://lbKey123.png`"), "{md}");
        assert!(md.contains("![code](upload://lbKey123.png)"), "{md}");
        assert!(
            md.contains("![tilde](upload://vDdjvSeQQfOVGqb7CphQcMU5f3C.jpeg)"),
            "{md}"
        );
    }

    #[test]
    fn normalize_discourse_markdown_bbcode_converts_tags_drops_empty_center_and_skips_code() {
        let input = r#"前文内容  

[center]
<small>图注：E2176M CPUBenchMark详细参数</small> 
[/center]

[center]
<small></small> 
[/center]

[details="配置单（价格截止2026-12-19）"]
CPU：Intel E-2176M 258
[/details]

[details="含 <tag> & [2026]"]
[details="内层"]
嵌套正文
[/details]
[/details]

[details]
无标题默认折叠
[/details]

[quote="alice, post:1, topic:10"]
引用说明

```rust
let s = "[center]keep[/center]";

let y = 2;
```
[/quote]

[spoiler]
块级隐藏内容
[/spoiler]

剧透：[spoiler]彩蛋[/spoiler]结束

[wrap=center]
包裹正文
[/wrap]

行内代码 `[center]demo[/center]` 与链接 [center](https://example.com)

未闭合 [details="broken"]正文

```markdown
[details="code"]
[center]keep[/center]
[/details]
```

~~~text
[spoiler]tilde[/spoiler]
~~~"#;

        let normalized = normalize_discourse_markdown_bbcode(input);

        // 保留行尾双空格硬换行
        assert!(normalized.contains("前文内容  \n"), "{normalized}");
        // 真实样本 [center] 图注剥离标签保留内容
        assert!(
            normalized.contains("\n\n<small>图注：E2176M CPUBenchMark详细参数</small>\n\n"),
            "{normalized}"
        );
        // 空 [center]<small></small>[/center] 整块移除且无 3+ 连续空行
        assert!(!normalized.contains("<small></small>"), "{normalized}");
        assert!(!normalized.contains("\n\n\n"), "{normalized}");
        // 真实样本 [details] 转换
        assert!(
            normalized.contains(
                "<details>\n<summary>配置单（价格截止2026-12-19）</summary>\n\nCPU：Intel E-2176M 258\n\n</details>"
            ),
            "{normalized}"
        );
        // 引号内 ] 与 HTML 转义 + 同名嵌套
        assert!(
            normalized.contains("<summary>含 &lt;tag&gt; &amp; [2026]</summary>"),
            "{normalized}"
        );
        assert!(
            normalized.contains("<details>\n<summary>内层</summary>\n\n嵌套正文\n\n</details>"),
            "{normalized}"
        );
        // 无参数 [details] 使用默认标题
        assert!(
            normalized.contains("<details>\n<summary>详细信息</summary>\n\n无标题默认折叠\n\n</details>"),
            "{normalized}"
        );
        // [quote] 转换且围栏代码块每行带 > 前缀、空行写 >、代码内 BBCode 原样保留
        assert!(
            normalized.contains(
                "> **@alice**:\n>\n> 引用说明\n>\n> ```rust\n> let s = \"[center]keep[/center]\";\n>\n> let y = 2;\n> ```"
            ),
            "{normalized}"
        );
        // 块级与行内 [spoiler]
        assert!(
            normalized.contains("<details>\n<summary>隐藏内容</summary>\n\n块级隐藏内容\n\n</details>"),
            "{normalized}"
        );
        assert!(
            normalized.contains("剧透：<span class=\"spoiler\" title=\"隐藏内容\">彩蛋</span>结束"),
            "{normalized}"
        );
        // [wrap=...] 剥离外层标签
        assert!(normalized.contains("\n\n包裹正文\n\n"), "{normalized}");
        assert!(!normalized.contains("[wrap="), "{normalized}");
        // 行内代码、普通链接、未闭合标签与围栏代码块原样保留
        assert!(normalized.contains("`[center]demo[/center]`"), "{normalized}");
        assert!(normalized.contains("[center](https://example.com)"), "{normalized}");
        assert!(normalized.contains("未闭合 [details=\"broken\"]正文"), "{normalized}");
        assert!(
            normalized.contains("```markdown\n[details=\"code\"]\n[center]keep[/center]\n[/details]\n```"),
            "{normalized}"
        );
        assert!(
            normalized.contains("~~~text\n[spoiler]tilde[/spoiler]\n~~~"),
            "{normalized}"
        );
        // 未发生改写时原样返回（包含 CRLF）
        let untouched = "普通文本\r\n[普通括号]\r\n`[center]code[/center]`\r\n";
        assert_eq!(normalize_discourse_markdown_bbcode(untouched), untouched);
    }

    #[test]
    fn render_topic_markdown_with_uploads_applies_cdn_and_bbcode_normalization() {
        let cooked = r#"<p><img src="https://cdn3.ldstatic.com/original/4X/a/b/demo.png" data-base62-sha1="demoKey1"></p>"#;
        let raw = r#"[details="图集"]
![图](upload://demoKey1.png)

[center]
<small>图注：示例</small>
[/center]
[/details]"#;
        let post = ExportPostInput {
            id: 1,
            post_number: 1,
            username: "alice".into(),
            cooked: cooked.into(),
            raw: Some(raw.into()),
            ..Default::default()
        };
        let meta = TopicExportMeta {
            topic_id: 1001,
            title: "BBCode 与 CDN 联合测试".into(),
            slug: "bbcode-cdn".into(),
            site_base_url: "https://linux.do".into(),
            ..Default::default()
        };
        let (md, stats) = render_topic_markdown_with_uploads(
            &meta,
            &[post],
            &TopicExportOptions::default(),
            &HashMap::new(),
        );
        assert_eq!(stats.raw_posts, 1);
        assert_eq!(stats.fallback_posts, 0);
        assert!(
            md.contains(
                "<details>\n<summary>图集</summary>\n\n![图](https://cdn3.ldstatic.com/original/4X/a/b/demo.png)\n\n<small>图注：示例</small>\n\n</details>"
            ),
            "{md}"
        );
        assert!(!md.contains("[details="), "{md}");
        assert!(!md.contains("[center]"), "{md}");
    }
}
