//! Discourse `cooked` HTML 清洗预处理、图片抽取、目录提取与站内链接识别。

use std::collections::HashSet;

use serde::{Deserialize, Serialize};
use url::Url;

use crate::TocEntry;

/// 帖子正文中的有效图片元数据（缩略图地址、灯箱高清原图地址与替代文本）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PostImage {
    pub src: String,
    pub full_url: String,
    pub alt: String,
}

/// 从帖子正文提取出的代码块（含可选语言标识与原始源码文本）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CodeBlock {
    pub language: Option<String>,
    pub code: String,
}

/// 从 Discourse `<aside class="quote">` 解析出的结构化引用卡片模型。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct QuoteCardBlock {
    pub username: String,
    pub display_name: Option<String>,
    pub avatar_url: Option<String>,
    pub title_text: Option<String>,
    pub title_href: Option<String>,
    pub topic_id: Option<u64>,
    pub post_number: Option<u32>,
    pub category_name: Option<String>,
    pub category_color: Option<String>,
    pub body_html: String,
}

/// 从 Discourse `<details>` 块解析出的可折叠详情模型。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DetailsBlock {
    pub summary: String,
    pub body_html: String,
    pub default_open: bool,
}

/// 从 Discourse `<div class="spoiler">` 解析出的点击揭晓剧透块。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SpoilerBlock {
    pub body_html: String,
}

/// 从 Discourse `<div class="poll">` 解析出的投票占位块。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PollBlock {
    pub poll_name: String,
    pub title: Option<String>,
    pub fallback_options: Vec<String>,
}

/// 从 Discourse `<pre><code class="language-mermaid">` / `<div class="mermaid">` 解析出的 Mermaid 图表块。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MermaidBlock {
    pub diagram_type: String,
    pub source: String,
}

/// 从 Discourse `<div class="math">` 或块级 `$$...$$` 解析出的 LaTeX 公式块。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MathBlock {
    pub latex: String,
    pub unicode_preview: String,
}

/// 媒体或附件块类别。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum MediaBlockKind {
    Video,
    Audio,
    Attachment,
}

/// 从 `<video>` / `<audio>` / `<a class="attachment">` 提取的原生媒体与附件块。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MediaBlock {
    pub kind: MediaBlockKind,
    pub url: String,
    pub title: String,
    pub size_label: Option<String>,
    pub poster_url: Option<String>,
}

/// 帖子正文结构化渲染单元：普通 HTML 正文段或原生交互块。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum PostContentBlock {
    Html(String),
    QuoteCard(QuoteCardBlock),
    Details(DetailsBlock),
    Spoiler(SpoilerBlock),
    Poll(PollBlock),
    Code(CodeBlock),
    Mermaid(MermaidBlock),
    Math(MathBlock),
    Media(MediaBlock),
}

pub(crate) fn strip_common_html_noise(cooked: &str) -> String {
    let mut html = strip_tag_block_with_predicate(cooked, "svg", |_| true);
    html = strip_tag_block_with_predicate(&html, "div", |attrs| {
        attrs_has_class(attrs, "meta")
            || attrs_has_class(attrs, "lightbox-wrapper-actions")
            || attrs_has_class(attrs, "quote-controls")
    });
    html = strip_tag_block_with_predicate(&html, "span", |attrs| {
        attrs_has_class(attrs, "badge-notification") || attrs_has_class(attrs, "informations")
    });
    html
}

fn preprocess_discourse_html_fragment(fragment: &str, base: &str, scheme: &str) -> String {
    let mut html = normalize_details_blocks(fragment);
    html = normalize_spoiler_blocks(&html);
    html = normalize_inline_math_spans(&html);
    html = normalize_onebox_asides(&html);
    html = normalize_poll_blocks(&html);
    html = normalize_quote_asides(&html);
    html = absolutize_attr(&html, "src", base, scheme);
    html = absolutize_attr(&html, "href", base, scheme);
    html = normalize_inline_emojis(&html);
    html
}

/// 清洗并规范化 Discourse 服务端下发的 `cooked` HTML，以适配原生 `TextView::html` 渲染：
/// 1. 将 `<details>`、`<div class="spoiler">` / `<span class="spoiled">`、`<aside class="onebox">` 与 `<div class="poll">` 规整为清晰易读的原生区块；
/// 2. 剔除 Lightbox 冗余 `<div class="meta">...</div>`、`<svg ...>...</svg>` 与 `<span class="badge-notification...">...</span>` 装饰节点；
/// 3. 将 `<aside class="quote">...</aside>` 规整为清晰的引用结构；
/// 4. 将站内相对路径 `/...` 与协议相对路径 `//...` 补全为绝对 URL，并将 `<img class="emoji">` 包裹为行内元素防换行。
pub fn preprocess_discourse_html(cooked: &str, base_url: &str) -> String {
    let base = base_url.trim_end_matches('/');
    let scheme = Url::parse(base)
        .ok()
        .map(|u| u.scheme().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "https".to_string());

    let stripped = strip_common_html_noise(cooked);
    preprocess_discourse_html_fragment(&stripped, base, &scheme)
}

/// 将帖子正文拆分为顺序渲染块（普通 HTML 块、引用卡片、折叠、剧透、投票、代码块、Mermaid、LaTeX 公式、音视频/附件）。
pub fn parse_discourse_content_blocks(cooked: &str, base_url: &str) -> Vec<PostContentBlock> {
    if cooked.trim().is_empty() {
        return Vec::new();
    }

    let base = base_url.trim_end_matches('/');
    let scheme = Url::parse(base)
        .ok()
        .map(|u| u.scheme().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "https".to_string());

    let stripped = strip_common_html_noise(cooked);
    let lower = stripped.to_ascii_lowercase();
    let mut blocks = Vec::new();
    let mut cursor = 0usize;

    while cursor < stripped.len() {
        let Some(matched) = find_next_structured_block(&stripped, &lower, cursor) else {
            break;
        };

        let before = &stripped[cursor..matched.pos];
        if !before.trim().is_empty() {
            push_html_and_display_math_blocks(&mut blocks, before, base, &scheme);
        }

        let inner = &stripped[matched.open_end..matched.close_pos];
        let raw_outer = &stripped[matched.pos..matched.after_close];
        match matched.kind {
            StructuredBlockKind::Quote => {
                let quote_card = parse_single_quote_aside(matched.attrs, inner, base, &scheme);
                blocks.push(PostContentBlock::QuoteCard(quote_card));
            }
            StructuredBlockKind::Details => {
                let details = parse_single_details_block(matched.attrs, inner, base, &scheme);
                blocks.push(PostContentBlock::Details(details));
            }
            StructuredBlockKind::Spoiler => {
                let body_html = preprocess_discourse_html_fragment(inner, base, &scheme);
                if !body_html.trim().is_empty() {
                    blocks.push(PostContentBlock::Spoiler(SpoilerBlock { body_html }));
                }
            }
            StructuredBlockKind::Poll => {
                let poll = parse_single_poll_block(matched.attrs, inner);
                blocks.push(PostContentBlock::Poll(poll));
            }
            StructuredBlockKind::MermaidDiv => {
                let source = decode_basic_entities(&strip_tags_preserve_whitespace(inner))
                    .replace("\r\n", "\n")
                    .trim_matches('\n')
                    .to_string();
                if !source.trim().is_empty() {
                    let diagram_type = detect_mermaid_diagram_type(&source);
                    blocks.push(PostContentBlock::Mermaid(MermaidBlock {
                        diagram_type,
                        source,
                    }));
                }
            }
            StructuredBlockKind::Pre => {
                if let Some(code_block) = parse_single_code_block(matched.attrs, inner) {
                    if code_block
                        .language
                        .as_deref()
                        .is_some_and(|l| l.eq_ignore_ascii_case("mermaid"))
                    {
                        let diagram_type = detect_mermaid_diagram_type(&code_block.code);
                        blocks.push(PostContentBlock::Mermaid(MermaidBlock {
                            diagram_type,
                            source: code_block.code,
                        }));
                    } else {
                        blocks.push(PostContentBlock::Code(code_block));
                    }
                }
            }
            StructuredBlockKind::MathDiv => {
                let latex = extract_latex_from_math_inner(inner);
                if !latex.is_empty() {
                    let unicode_preview = render_latex_to_unicode(&latex);
                    blocks.push(PostContentBlock::Math(MathBlock {
                        latex,
                        unicode_preview,
                    }));
                }
            }
            StructuredBlockKind::Video => {
                if let Some(media) =
                    parse_media_tag_block(MediaBlockKind::Video, matched.attrs, inner, base, &scheme)
                {
                    blocks.push(PostContentBlock::Media(media));
                } else {
                    push_html_and_display_math_blocks(&mut blocks, raw_outer, base, &scheme);
                }
            }
            StructuredBlockKind::Audio => {
                if let Some(media) =
                    parse_media_tag_block(MediaBlockKind::Audio, matched.attrs, inner, base, &scheme)
                {
                    blocks.push(PostContentBlock::Media(media));
                } else {
                    push_html_and_display_math_blocks(&mut blocks, raw_outer, base, &scheme);
                }
            }
            StructuredBlockKind::Attachment => {
                if let Some(media) = parse_attachment_block(matched.attrs, inner, base, &scheme) {
                    blocks.push(PostContentBlock::Media(media));
                } else {
                    push_html_and_display_math_blocks(&mut blocks, raw_outer, base, &scheme);
                }
            }
        }
        cursor = matched.after_close;
    }

    let tail = &stripped[cursor..];
    if !tail.trim().is_empty() {
        push_html_and_display_math_blocks(&mut blocks, tail, base, &scheme);
    }

    if blocks.is_empty() {
        let fallback = preprocess_discourse_html_fragment(&stripped, base, &scheme);
        if !fallback.trim().is_empty() {
            blocks.push(PostContentBlock::Html(fallback));
        }
    }

    blocks
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum StructuredBlockKind {
    Quote,
    Details,
    Spoiler,
    Poll,
    MermaidDiv,
    Pre,
    MathDiv,
    Video,
    Audio,
    Attachment,
}

struct MatchedStructuredBlock<'a> {
    kind: StructuredBlockKind,
    pos: usize,
    attrs: &'a str,
    open_end: usize,
    close_pos: usize,
    after_close: usize,
}

fn find_next_matching_tag_block<'a>(
    input: &'a str,
    lower: &str,
    cursor: usize,
    tag: &str,
    kind: StructuredBlockKind,
    predicate: impl Fn(&str) -> bool,
) -> Option<MatchedStructuredBlock<'a>> {
    let mut search = cursor;
    while let Some(pos) = find_tag_start(lower, search, tag) {
        let (attrs, open_end) = read_open_tag(input, pos, tag)?;
        if predicate(attrs) {
            let (close_pos, after_close) = find_matching_close_end(input, lower, open_end, tag);
            return Some(MatchedStructuredBlock {
                kind,
                pos,
                attrs,
                open_end,
                close_pos,
                after_close,
            });
        }
        search = open_end;
    }
    None
}

fn find_next_structured_block<'a>(
    input: &'a str,
    lower: &str,
    cursor: usize,
) -> Option<MatchedStructuredBlock<'a>> {
    let candidates = [
        find_next_matching_tag_block(input, lower, cursor, "aside", StructuredBlockKind::Quote, |a| {
            attrs_has_class(a, "quote")
        }),
        find_next_matching_tag_block(
            input,
            lower,
            cursor,
            "details",
            StructuredBlockKind::Details,
            |_| true,
        ),
        find_next_matching_tag_block(
            input,
            lower,
            cursor,
            "div",
            StructuredBlockKind::Spoiler,
            |a| attrs_has_class(a, "spoiler"),
        ),
        find_next_matching_tag_block(input, lower, cursor, "div", StructuredBlockKind::Poll, |a| {
            attrs_has_class(a, "poll")
        }),
        find_next_matching_tag_block(
            input,
            lower,
            cursor,
            "div",
            StructuredBlockKind::MermaidDiv,
            |a| attrs_has_class(a, "mermaid"),
        ),
        find_next_matching_tag_block(
            input,
            lower,
            cursor,
            "div",
            StructuredBlockKind::MathDiv,
            |a| attrs_has_class(a, "math"),
        ),
        find_next_matching_tag_block(input, lower, cursor, "pre", StructuredBlockKind::Pre, |_| {
            true
        }),
        find_next_matching_tag_block(
            input,
            lower,
            cursor,
            "video",
            StructuredBlockKind::Video,
            |_| true,
        ),
        find_next_matching_tag_block(
            input,
            lower,
            cursor,
            "audio",
            StructuredBlockKind::Audio,
            |_| true,
        ),
        find_next_matching_tag_block(
            input,
            lower,
            cursor,
            "a",
            StructuredBlockKind::Attachment,
            |a| attrs_has_class(a, "attachment"),
        ),
    ];
    candidates.into_iter().flatten().min_by_key(|m| m.pos)
}

/// 提取帖子正文中的图片列表（自动过滤头像、表情与站点 favicon，优先使用 lightbox 原图链接）。
pub fn extract_post_images(cooked: &str, base_url: &str) -> Vec<PostImage> {
    let base = base_url.trim_end_matches('/');
    let scheme = Url::parse(base)
        .ok()
        .map(|u| u.scheme().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "https".to_string());

    let lower = cooked.to_ascii_lowercase();
    let mut cursor = 0usize;
    let mut seen = HashSet::new();
    let mut images = Vec::new();

    while cursor < cooked.len() {
        let next_a = find_tag_start(&lower, cursor, "a");
        let next_img = find_tag_start(&lower, cursor, "img");

        match (next_a, next_img) {
            (Some(a_pos), Some(img_pos)) if a_pos < img_pos => {
                cursor = consume_anchor_for_images(
                    cooked,
                    &lower,
                    a_pos,
                    base,
                    &scheme,
                    &mut seen,
                    &mut images,
                );
            }
            (Some(a_pos), None) => {
                cursor = consume_anchor_for_images(
                    cooked,
                    &lower,
                    a_pos,
                    base,
                    &scheme,
                    &mut seen,
                    &mut images,
                );
            }
            (_, Some(img_pos)) => {
                if let Some((attrs, end_pos)) = read_open_tag(cooked, img_pos, "img") {
                    if let Some(src_raw) = extract_attr(attrs, "src")
                        && !is_decorative_image(attrs, &src_raw)
                    {
                        let src = resolve_url(&src_raw, base, &scheme);
                        if !src.is_empty() && seen.insert(src.clone()) {
                            let alt = extract_attr(attrs, "alt").unwrap_or_default();
                            images.push(PostImage {
                                full_url: src.clone(),
                                src,
                                alt,
                            });
                        }
                    }
                    cursor = end_pos;
                } else {
                    break;
                }
            }
            _ => break,
        }
    }

    images
}

/// 从 Discourse `cooked` HTML 提取标题大纲（跳过 `<aside class="quote">` 引用他人回复中的标题）。
pub fn extract_html_toc(cooked: &str) -> Vec<TocEntry> {
    let without_quotes =
        strip_tag_block_with_predicate(cooked, "aside", |attrs| attrs_has_class(attrs, "quote"));
    let lower = without_quotes.to_ascii_lowercase();
    let mut cursor = 0usize;
    let mut entries = Vec::new();

    while cursor < without_quotes.len() {
        let Some(rel) = lower[cursor..].find("<h") else {
            break;
        };
        let pos = cursor + rel;
        let bytes = lower.as_bytes();
        let Some(&level_byte) = bytes.get(pos + 2) else {
            break;
        };
        if !matches!(level_byte, b'1'..=b'6') {
            cursor = pos + 2;
            continue;
        }
        let next_byte = bytes.get(pos + 3).copied();
        if !matches!(next_byte, Some(b'>' | b' ' | b'\t' | b'\r' | b'\n')) {
            cursor = pos + 3;
            continue;
        }
        let Some(rel_end) = without_quotes[pos + 3..].find('>') else {
            break;
        };
        let open_end = pos + 3 + rel_end + 1;
        let close_tag = format!("</h{}>", level_byte as char);
        let Some(rel_close) = lower[open_end..].find(&close_tag) else {
            cursor = open_end;
            continue;
        };
        let close_pos = open_end + rel_close;
        let inner = &without_quotes[open_end..close_pos];
        let title = collapse_whitespace(&decode_basic_entities(&strip_all_tags(inner)));
        if !title.is_empty() {
            entries.push(TocEntry {
                level: level_byte - b'0',
                title,
            });
        }
        cursor = close_pos + close_tag.len();
    }

    entries
}

/// 从 Discourse `cooked` HTML 提取所有代码块（`<pre><code>...</code></pre>`），保留原始缩进与换行。
pub fn extract_code_blocks(cooked: &str) -> Vec<CodeBlock> {
    let lower = cooked.to_ascii_lowercase();
    let mut cursor = 0usize;
    let mut blocks = Vec::new();

    while cursor < cooked.len() {
        let Some(pre_pos) = find_tag_start(&lower, cursor, "pre") else {
            break;
        };
        let Some((pre_attrs, pre_open_end)) = read_open_tag(cooked, pre_pos, "pre") else {
            cursor = pre_pos + 4;
            continue;
        };
        let (pre_close_pos, after_pre) =
            find_matching_close_end(cooked, &lower, pre_open_end, "pre");
        let pre_inner = &cooked[pre_open_end..pre_close_pos];
        let pre_inner_lower = pre_inner.to_ascii_lowercase();

        let (code_attrs, code_raw) = if let Some(code_pos) = find_tag_start(&pre_inner_lower, 0, "code")
            && let Some((attrs, code_open_end)) = read_open_tag(pre_inner, code_pos, "code")
        {
            let (code_close_pos, _) =
                find_matching_close_end(pre_inner, &pre_inner_lower, code_open_end, "code");
            (Some(attrs), &pre_inner[code_open_end..code_close_pos])
        } else {
            (None, pre_inner)
        };

        let language = code_attrs
            .and_then(extract_code_language)
            .or_else(|| extract_code_language(pre_attrs));
        let cleaned = decode_basic_entities(&strip_tags_preserve_whitespace(code_raw));
        let normalized = cleaned.replace("\r\n", "\n");
        let code = normalized.trim_matches('\n').to_string();
        if !code.trim().is_empty() {
            blocks.push(CodeBlock { language, code });
        }

        cursor = after_pre;
    }

    blocks
}

fn extract_code_language(attrs: &str) -> Option<String> {
    let class_str = extract_attr(attrs, "class")?;
    for token in class_str.split_whitespace() {
        let lower = token.to_ascii_lowercase();
        let lang = lower
            .strip_prefix("language-")
            .or_else(|| lower.strip_prefix("lang-"));
        if let Some(name) = lang
            && !matches!(name, "" | "auto" | "nohighlight" | "plaintext")
        {
            return Some(name.to_string());
        }
    }
    None
}

fn strip_tags_preserve_whitespace(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut in_tag = false;
    for ch in input.chars() {
        match ch {
            '<' => in_tag = true,
            '>' => in_tag = false,
            _ if !in_tag => out.push(ch),
            _ => {}
        }
    }
    out
}

/// 识别论坛站内话题链接（`/t/{slug}/{id}`、`/t/{slug}/{id}/{post_number}`、`/t/{id}` 等），
/// 返回 `(topic_id, post_number)`；非目标站点或非话题链接返回 `None`。
pub fn extract_internal_topic_id(raw_url: &str, base_url: &str) -> Option<(u64, Option<u32>)> {
    let trimmed = raw_url.trim();
    if trimmed.is_empty() {
        return None;
    }

    let base = Url::parse(base_url.trim_end_matches('/')).ok()?;
    let resolved = if trimmed.starts_with("//") {
        Url::parse(&format!("{}:{}", base.scheme(), trimmed)).ok()?
    } else if trimmed.starts_with('/') {
        base.join(trimmed).ok()?
    } else if trimmed.starts_with("http://") || trimmed.starts_with("https://") {
        Url::parse(trimmed).ok()?
    } else {
        return None;
    };

    let same_host = match (resolved.host_str(), base.host_str()) {
        (Some(a), Some(b)) => a.eq_ignore_ascii_case(b),
        _ => false,
    };
    if !same_host {
        return None;
    }

    let segments: Vec<&str> = resolved
        .path_segments()
        .map(|s| s.filter(|seg| !seg.is_empty()).collect())
        .unwrap_or_default();

    if segments.first().copied() != Some("t") {
        return None;
    }

    match segments.get(1..) {
        Some([id_str]) => {
            let topic_id = id_str.parse::<u64>().ok()?;
            Some((topic_id, None))
        }
        Some([second, third, ..]) => {
            if let Ok(topic_id) = second.parse::<u64>() {
                let post_no = third.parse::<u32>().ok().filter(|&n| n > 0);
                Some((topic_id, post_no))
            } else if let Ok(topic_id) = third.parse::<u64>() {
                let post_no = segments
                    .get(3)
                    .and_then(|s| s.parse::<u32>().ok())
                    .filter(|&n| n > 0);
                Some((topic_id, post_no))
            } else {
                None
            }
        }
        _ => None,
    }
}

fn attrs_has_class(attrs: &str, class_name: &str) -> bool {
    let lower_attrs = attrs.to_ascii_lowercase();
    let needle = class_name.to_ascii_lowercase();
    for quote in ['"', '\''] {
        let key = format!("class={quote}");
        if let Some(start) = lower_attrs.find(&key) {
            let after = &lower_attrs[start + key.len()..];
            if let Some(end) = after.find(quote) {
                let classes = &after[..end];
                if classes.split_whitespace().any(|c| c == needle) {
                    return true;
                }
            }
        }
    }
    false
}

/// 从标签属性串中读取 `attr="..."` 或 `attr='...'` 值（解码常见实体）。
pub(crate) fn extract_attr(attrs: &str, attr_name: &str) -> Option<String> {
    let lower_attrs = attrs.to_ascii_lowercase();
    let needle = attr_name.to_ascii_lowercase();
    for quote in ['"', '\''] {
        let key = format!("{needle}={quote}");
        let mut search_start = 0usize;
        while let Some(rel) = lower_attrs[search_start..].find(&key) {
            let pos = search_start + rel;
            let valid_boundary = pos == 0
                || lower_attrs
                    .as_bytes()
                    .get(pos - 1)
                    .is_some_and(|b| b.is_ascii_whitespace());
            let val_start = pos + key.len();
            if valid_boundary
                && let Some(rel_end) = lower_attrs[val_start..].find(quote)
            {
                let raw = attrs[val_start..val_start + rel_end].trim();
                if !raw.is_empty() {
                    return Some(decode_basic_entities(raw));
                }
            }
            search_start = val_start;
        }
    }
    None
}

fn find_tag_start(lower: &str, from: usize, tag: &str) -> Option<usize> {
    let prefix = format!("<{tag}");
    let mut scan = from;
    while let Some(rel) = lower[scan..].find(&prefix) {
        let pos = scan + rel;
        let next = lower.as_bytes().get(pos + prefix.len()).copied();
        if matches!(next, Some(b'>' | b' ' | b'\t' | b'\r' | b'\n' | b'/')) {
            return Some(pos);
        }
        scan = pos + prefix.len();
    }
    None
}

fn read_open_tag<'a>(input: &'a str, tag_pos: usize, tag: &str) -> Option<(&'a str, usize)> {
    let after_name = tag_pos + 1 + tag.len();
    let rel_end = input[after_name..].find('>')?;
    let tag_end = after_name + rel_end;
    Some((&input[after_name..tag_end], tag_end + 1))
}

fn find_matching_close_end(input: &str, lower: &str, open_end: usize, tag: &str) -> (usize, usize) {
    let open_prefix = format!("<{tag}");
    let close_tag = format!("</{tag}>");
    let mut scan = open_end;
    let mut depth = 1usize;

    while scan < input.len() && depth > 0 {
        let next_open = find_tag_start(lower, scan, tag);
        let next_close = lower[scan..].find(&close_tag).map(|idx| scan + idx);
        match (next_open, next_close) {
            (Some(op), Some(cl)) if op < cl => {
                let op_after = op + open_prefix.len();
                if let Some(rel_end) = input[op_after..].find('>') {
                    let op_end = op_after + rel_end;
                    if !input[op_after..op_end].trim_end().ends_with('/') {
                        depth += 1;
                    }
                    scan = op_end + 1;
                } else {
                    scan = op_after;
                }
            }
            (_, Some(cl)) => {
                depth -= 1;
                if depth == 0 {
                    return (cl, cl + close_tag.len());
                }
                scan = cl + close_tag.len();
            }
            _ => return (input.len(), input.len()),
        }
    }

    (input.len(), input.len())
}

fn consume_anchor_for_images(
    cooked: &str,
    lower: &str,
    a_pos: usize,
    base: &str,
    scheme: &str,
    seen: &mut HashSet<String>,
    images: &mut Vec<PostImage>,
) -> usize {
    let Some((a_attrs, open_end)) = read_open_tag(cooked, a_pos, "a") else {
        return cooked.len();
    };
    if !attrs_has_class(a_attrs, "lightbox") {
        return open_end;
    }

    let (close_pos, after_close) = find_matching_close_end(cooked, lower, open_end, "a");
    let inner = &cooked[open_end..close_pos];
    let inner_lower = &lower[open_end..close_pos];
    let href = extract_attr(a_attrs, "href").map(|u| resolve_url(&u, base, scheme));

    let mut img_src: Option<String> = None;
    let mut img_alt = String::new();
    let mut decorative = false;
    if let Some(img_pos) = find_tag_start(inner_lower, 0, "img")
        && let Some((img_attrs, _)) = read_open_tag(inner, img_pos, "img")
        && let Some(raw_src) = extract_attr(img_attrs, "src")
    {
        decorative = is_decorative_image(img_attrs, &raw_src);
        img_src = Some(resolve_url(&raw_src, base, scheme));
        img_alt = extract_attr(img_attrs, "alt").unwrap_or_default();
    }

    if !decorative {
        let full_url = href.clone().or_else(|| img_src.clone()).unwrap_or_default();
        let thumb = img_src.unwrap_or_else(|| full_url.clone());
        if !full_url.is_empty() && seen.insert(full_url.clone()) {
            images.push(PostImage {
                src: thumb,
                full_url,
                alt: img_alt,
            });
        }
    }

    after_close
}

fn is_decorative_image(attrs: &str, src: &str) -> bool {
    if attrs_has_class(attrs, "emoji")
        || attrs_has_class(attrs, "avatar")
        || attrs_has_class(attrs, "favicon")
        || attrs_has_class(attrs, "site-icon")
        || attrs_has_class(attrs, "onebox-avatar")
        || attrs_has_class(attrs, "thumbnail")
    {
        return true;
    }
    let lower_src = src.to_ascii_lowercase();
    lower_src.contains("/images/emoji/")
        || lower_src.contains("/user_avatar/")
        || lower_src.contains("/letter_avatar")
        || lower_src.ends_with("transparent.png")
}

fn resolve_url(raw: &str, base: &str, scheme: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.starts_with("//") {
        format!("{scheme}:{trimmed}")
    } else if trimmed.starts_with('/') {
        format!("{base}{trimmed}")
    } else {
        trimmed.to_string()
    }
}

fn strip_all_tags(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut in_tag = false;
    for ch in input.chars() {
        match ch {
            '<' => in_tag = true,
            '>' => {
                in_tag = false;
                out.push(' ');
            }
            _ if !in_tag => out.push(ch),
            _ => {}
        }
    }
    out
}

pub(crate) fn decode_basic_entities(input: &str) -> String {
    input
        .replace("&amp;", "&")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&apos;", "'")
        .replace("&nbsp;", " ")
}

fn collapse_whitespace(input: &str) -> String {
    input.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// 按嵌套层级移除满足 `predicate` 的 `<tag ...>...</tag>` 块，避免破坏其余 HTML。
fn strip_tag_block_with_predicate<F>(input: &str, tag: &str, predicate: F) -> String
where
    F: Fn(&str) -> bool,
{
    transform_tag_block_with_predicate(input, tag, predicate, |_, _| String::new())
}

/// 按嵌套层级查找满足 `predicate` 的 `<tag ...>...</tag>` 块并用 `transformer(attrs, inner)` 替换。
fn transform_tag_block_with_predicate<P, F>(
    input: &str,
    tag: &str,
    predicate: P,
    transformer: F,
) -> String
where
    P: Fn(&str) -> bool,
    F: Fn(&str, &str) -> String,
{
    let open_prefix = format!("<{tag}");
    let lower = input.to_ascii_lowercase();
    let mut out = String::with_capacity(input.len());
    let mut cursor = 0;

    while cursor < input.len() {
        let Some(rel_open) = lower[cursor..].find(&open_prefix) else {
            out.push_str(&input[cursor..]);
            break;
        };
        let open_pos = cursor + rel_open;
        let after_name = open_pos + open_prefix.len();
        let next_byte = input.as_bytes().get(after_name).copied();
        if !matches!(next_byte, Some(b'>' | b' ' | b'\t' | b'\r' | b'\n' | b'/')) {
            out.push_str(&input[cursor..after_name]);
            cursor = after_name;
            continue;
        }

        let Some(rel_tag_end) = input[after_name..].find('>') else {
            out.push_str(&input[cursor..]);
            break;
        };
        let tag_end = after_name + rel_tag_end;
        let attrs = &input[after_name..tag_end];
        let self_closing = attrs.trim_end().ends_with('/');

        if !predicate(attrs) {
            out.push_str(&input[cursor..=tag_end]);
            cursor = tag_end + 1;
            continue;
        }

        out.push_str(&input[cursor..open_pos]);
        let is_void_tag = matches!(
            tag.to_ascii_lowercase().as_str(),
            "img" | "br" | "hr" | "input" | "meta" | "link"
        );
        if self_closing || is_void_tag {
            out.push_str(&transformer(attrs, ""));
            cursor = tag_end + 1;
            continue;
        }

        let (close_start, after_close) = find_matching_close_end(input, &lower, tag_end + 1, tag);
        let inner = &input[tag_end + 1..close_start];
        out.push_str(&transformer(attrs, inner));
        cursor = after_close;
    }

    out
}

/// 将 `<details><summary>标题</summary>正文</details>` 转为清晰的折叠引述块。
fn normalize_details_blocks(input: &str) -> String {
    transform_tag_block_with_predicate(
        input,
        "details",
        |_| true,
        |_, inner| {
            let lower = inner.to_ascii_lowercase();
            let (summary_text, body_html) = if let Some(s_pos) = find_tag_start(&lower, 0, "summary")
                && let Some((_, s_open_end)) = read_open_tag(inner, s_pos, "summary")
            {
                let (s_close, s_after) =
                    find_matching_close_end(inner, &lower, s_open_end, "summary");
                let title = collapse_whitespace(&strip_all_tags(&inner[s_open_end..s_close]));
                let mut rest = String::with_capacity(inner.len());
                rest.push_str(&inner[..s_pos]);
                rest.push_str(&inner[s_after..]);
                (title, normalize_details_blocks(&rest))
            } else {
                ("展开详情".to_string(), normalize_details_blocks(inner))
            };
            let title = if summary_text.is_empty() {
                "展开详情".to_string()
            } else {
                summary_text
            };
            format!("<blockquote><p><strong>▶ {title}</strong></p>{body_html}</blockquote>")
        },
    )
}

/// 将 Discourse 剧透块与行内剧透标记为带明示标签的可读内容。
fn normalize_spoiler_blocks(input: &str) -> String {
    let block_done = transform_tag_block_with_predicate(
        input,
        "div",
        |attrs| attrs_has_class(attrs, "spoiler"),
        |_, inner| {
            let nested = normalize_spoiler_blocks(inner);
            format!("<blockquote><p><strong>【剧透折叠内容】</strong></p>{nested}</blockquote>")
        },
    );
    transform_tag_block_with_predicate(
        &block_done,
        "span",
        |attrs| attrs_has_class(attrs, "spoiled") || attrs_has_class(attrs, "spoiler"),
        |_, inner| format!("<span>【剧透：{inner}】</span>"),
    )
}

/// 将 `<aside class="onebox ...">` 外部链接预览卡片规整为清爽的原生引用块。
fn normalize_onebox_asides(input: &str) -> String {
    transform_tag_block_with_predicate(
        input,
        "aside",
        |attrs| attrs_has_class(attrs, "onebox"),
        |attrs, inner| {
            let onebox_url = extract_attr(attrs, "data-onebox-src");
            let body = strip_tag_block_with_predicate(inner, "header", |_| true);
            let search_scope = if body.trim().is_empty() {
                inner
            } else {
                body.as_str()
            };
            let lower = search_scope.to_ascii_lowercase();
            let mut first_href: Option<String> = None;
            let mut first_title = String::new();
            let mut scan = 0usize;
            while let Some(a_pos) = find_tag_start(&lower, scan, "a") {
                let Some((a_attrs, open_end)) = read_open_tag(search_scope, a_pos, "a") else {
                    break;
                };
                let (close_pos, after_close) =
                    find_matching_close_end(search_scope, &lower, open_end, "a");
                let text = collapse_whitespace(&strip_all_tags(&search_scope[open_end..close_pos]));
                if !text.is_empty() && let Some(href) = extract_attr(a_attrs, "href") {
                    first_href = Some(href);
                    first_title = text;
                    break;
                }
                scan = after_close;
            }

            let target_href = first_href.or(onebox_url);
            let clean_body = collapse_whitespace(&strip_all_tags(&body));
            match target_href {
                Some(href) => {
                    let label = if first_title.is_empty() {
                        href.clone()
                    } else {
                        first_title
                    };
                    let extra = if clean_body.is_empty() || clean_body == label {
                        String::new()
                    } else {
                        format!("<p>{clean_body}</p>")
                    };
                    format!(
                        "<blockquote><p><strong>🔗 链接卡片：</strong><a href=\"{href}\">{label}</a></p>{extra}</blockquote>"
                    )
                }
                None => format!("<blockquote><p><strong>🔗 链接卡片</strong></p><p>{clean_body}</p></blockquote>"),
            }
        },
    )
}

/// 将 `<div class="poll" ...>` 投票块规整为选项清单并附加说明提示。
fn normalize_poll_blocks(input: &str) -> String {
    transform_tag_block_with_predicate(
        input,
        "div",
        |attrs| attrs_has_class(attrs, "poll"),
        |_, inner| {
            let lower = inner.to_ascii_lowercase();
            let mut options = Vec::new();
            let mut scan = 0usize;
            while let Some(li_pos) = find_tag_start(&lower, scan, "li") {
                let Some((_, open_end)) = read_open_tag(inner, li_pos, "li") else {
                    break;
                };
                let (close_pos, after_close) =
                    find_matching_close_end(inner, &lower, open_end, "li");
                let opt_text = collapse_whitespace(&strip_all_tags(&inner[open_end..close_pos]));
                if !opt_text.is_empty() {
                    options.push(format!("<li>{opt_text}</li>"));
                }
                scan = after_close;
            }

            if options.is_empty() {
                let fallback = collapse_whitespace(&strip_all_tags(inner));
                format!(
                    "<blockquote><p><strong>📊 话题投票（网页端或阶段 3 支持投票）</strong></p><p>{fallback}</p></blockquote>"
                )
            } else {
                format!(
                    "<blockquote><p><strong>📊 话题投票（网页端或阶段 3 支持投票）</strong></p><ul>{}</ul></blockquote>",
                    options.join("")
                )
            }
        },
    )
}

/// 将 Discourse `<aside class="quote">...</aside>` 中的 `<div class="title">...</div>` 规整化，
/// 避免纯文本引用头部与头像图标导致排版杂乱。
fn normalize_quote_asides(input: &str) -> String {
    let mut out = strip_tag_block_with_predicate(input, "img", |attrs| {
        attrs_has_class(attrs, "avatar")
    });
    out = out
        .replace("<aside ", "<div ")
        .replace("<aside>", "<div>")
        .replace("</aside>", "</div>");
    out
}

fn escape_html_attr(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for ch in raw.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '"' => out.push_str("&quot;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            _ => out.push(ch),
        }
    }
    out
}

fn is_inline_emoji_img(attrs: &str) -> bool {
    if attrs_has_class(attrs, "avatar")
        || attrs_has_class(attrs, "favicon")
        || attrs_has_class(attrs, "site-icon")
        || attrs_has_class(attrs, "onebox-avatar")
        || attrs_has_class(attrs, "thumbnail")
    {
        return false;
    }
    if attrs_has_class(attrs, "emoji") {
        return true;
    }
    extract_attr(attrs, "src").is_some_and(|src| {
        let lower = src.to_ascii_lowercase();
        lower.contains("/images/emoji/") || lower.contains("/emoji/")
    })
}

/// 将 `<img class="emoji">` 包裹为行内 `<span><img ... width="20" height="20"></span>`，
/// 防止 `gpui-base` HTML 解析器把段落中的裸 `<img>` 切分成独立段落导致 emoji 后强制换行。
fn normalize_inline_emojis(input: &str) -> String {
    transform_tag_block_with_predicate(input, "img", is_inline_emoji_img, |attrs, _| {
        let Some(src) = extract_attr(attrs, "src") else {
            return String::new();
        };
        let alt = extract_attr(attrs, "alt").unwrap_or_default();
        let size = if attrs_has_class(attrs, "only-emoji") {
            32
        } else {
            20
        };
        let safe_src = escape_html_attr(&src);
        let safe_alt = escape_html_attr(&alt);
        format!(
            r#"<span><img src="{safe_src}" alt="{safe_alt}" class="emoji" width="{size}" height="{size}"></span>"#
        )
    })
}

fn extract_css_custom_prop(style: &str, prop_name: &str) -> Option<String> {
    let lower = style.to_ascii_lowercase();
    let needle = prop_name.to_ascii_lowercase();
    for decl in lower.split(';').zip(style.split(';')) {
        let (decl_l, decl_raw) = decl;
        let trimmed_l = decl_l.trim_start();
        if trimmed_l.starts_with(&needle)
            && let Some(colon_pos) = decl_raw.find(':')
        {
            let val = decl_raw[colon_pos + 1..].trim();
            if !val.is_empty() {
                return Some(val.to_string());
            }
        }
    }
    None
}

fn find_first_anchor(html: &str, base: &str, scheme: &str) -> Option<(String, Option<String>)> {
    let lower = html.to_ascii_lowercase();
    let mut scan = 0usize;
    while let Some(a_pos) = find_tag_start(&lower, scan, "a") {
        let (a_attrs, open_end) = read_open_tag(html, a_pos, "a")?;
        let (close_pos, after_close) = find_matching_close_end(html, &lower, open_end, "a");
        let text = collapse_whitespace(&decode_basic_entities(&strip_all_tags(
            &html[open_end..close_pos],
        )));
        let href = extract_attr(a_attrs, "href")
            .map(|u| resolve_url(&u, base, scheme))
            .filter(|u| !u.is_empty());
        if !text.is_empty() || href.is_some() {
            return Some((text, href));
        }
        scan = after_close;
    }
    None
}

fn extract_div_inner_by_class(html: &str, class_name: &str) -> Option<String> {
    let lower = html.to_ascii_lowercase();
    let mut scan = 0usize;
    while let Some(pos) = find_tag_start(&lower, scan, "div") {
        let (attrs, open_end) = read_open_tag(html, pos, "div")?;
        let (close_pos, _) = find_matching_close_end(html, &lower, open_end, "div");
        if attrs_has_class(attrs, class_name) {
            return Some(html[open_end..close_pos].to_string());
        }
        scan = open_end;
    }
    None
}

fn parse_single_quote_aside(
    attrs: &str,
    inner: &str,
    base: &str,
    scheme: &str,
) -> QuoteCardBlock {
    let mut username = extract_attr(attrs, "data-username")
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_default();
    let display_name = extract_attr(attrs, "data-display-name")
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    let topic_id = extract_attr(attrs, "data-topic").and_then(|v| v.trim().parse::<u64>().ok());
    let post_number = extract_attr(attrs, "data-post")
        .and_then(|v| v.trim().parse::<u32>().ok())
        .filter(|&n| n > 0);

    let lower = inner.to_ascii_lowercase();
    let (bq_range, bq_inner) = if let Some(bq_pos) = find_tag_start(&lower, 0, "blockquote")
        && let Some((_, open_end)) = read_open_tag(inner, bq_pos, "blockquote")
    {
        let (close_pos, _) = find_matching_close_end(inner, &lower, open_end, "blockquote");
        (Some(bq_pos), inner[open_end..close_pos].to_string())
    } else {
        (None, String::new())
    };

    let title_section = extract_div_inner_by_class(inner, "title").unwrap_or_else(|| {
        let end = bq_range.unwrap_or(inner.len());
        inner[..end].to_string()
    });
    let title_lower = title_section.to_ascii_lowercase();

    // 1. 解析头像 URL
    let mut avatar_url: Option<String> = None;
    let mut img_scan = 0usize;
    while let Some(img_pos) = find_tag_start(&title_lower, img_scan, "img") {
        let Some((img_attrs, img_end)) = read_open_tag(&title_section, img_pos, "img") else {
            break;
        };
        if let Some(src_raw) = extract_attr(img_attrs, "src") {
            let resolved = resolve_url(&src_raw, base, scheme).replace("{size}", "48");
            if !resolved.is_empty() && !resolved.ends_with("transparent.png") {
                avatar_url = Some(resolved);
                break;
            }
        }
        img_scan = img_end;
    }

    // 2. 解析分类徽章（名称与颜色）
    let mut category_name: Option<String> = None;
    let mut category_color: Option<String> = None;
    for tag in ["a", "span"] {
        if category_name.is_some() {
            break;
        }
        let mut cat_scan = 0usize;
        while let Some(pos) = find_tag_start(&title_lower, cat_scan, tag) {
            let Some((cat_attrs, open_end)) = read_open_tag(&title_section, pos, tag) else {
                break;
            };
            let (close_pos, _) =
                find_matching_close_end(&title_section, &title_lower, open_end, tag);
            if attrs_has_class(cat_attrs, "badge-category__wrapper") {
                let cat_inner = &title_section[open_end..close_pos];
                let cat_text =
                    collapse_whitespace(&decode_basic_entities(&strip_all_tags(cat_inner)));
                if !cat_text.is_empty() {
                    category_name = Some(cat_text);
                }
                let mut span_scan = 0usize;
                let cat_inner_lower = cat_inner.to_ascii_lowercase();
                while let Some(sp_pos) = find_tag_start(&cat_inner_lower, span_scan, "span") {
                    if let Some((sp_attrs, sp_end)) = read_open_tag(cat_inner, sp_pos, "span") {
                        if let Some(style) = extract_attr(sp_attrs, "style")
                            && let Some(hex) =
                                extract_css_custom_prop(&style, "--category-badge-color")
                        {
                            category_color = Some(hex);
                            break;
                        }
                        span_scan = sp_end;
                    } else {
                        break;
                    }
                }
                break;
            }
            cat_scan = open_end;
        }
    }

    // 3. 解析话题标题与链接（剥离分类徽章避免误提取分类链接）
    let title_without_cat = {
        let step1 = strip_tag_block_with_predicate(&title_section, "a", |a| {
            attrs_has_class(a, "badge-category__wrapper")
        });
        strip_tag_block_with_predicate(&step1, "span", |a| {
            attrs_has_class(a, "badge-category__wrapper")
        })
    };

    let (title_text, title_href) =
        if let Some(text_box) = extract_div_inner_by_class(&title_without_cat, "quote-title__text-content") {
            if let Some((txt, href)) = find_first_anchor(&text_box, base, scheme) {
                (
                    (!txt.is_empty()).then_some(txt),
                    href,
                )
            } else {
                let plain = collapse_whitespace(&decode_basic_entities(&strip_all_tags(&text_box)));
                ((!plain.is_empty()).then_some(plain), None)
            }
        } else if let Some((txt, href)) = find_first_anchor(&title_without_cat, base, scheme) {
            ((!txt.is_empty()).then_some(txt), href)
        } else {
            (None, None)
        };

    // 4. 若 data-username 缺失且无跨帖标题，尝试从纯文本头部提取“username:”兜底
    if username.is_empty() && title_text.is_none() {
        let title_plain =
            strip_tag_block_with_predicate(&title_without_cat, "div", |a| {
                attrs_has_class(a, "quote-title__text-content")
            });
        let candidate = collapse_whitespace(&decode_basic_entities(&strip_all_tags(&title_plain)))
            .trim_end_matches([':', '：'])
            .trim()
            .to_string();
        if !candidate.is_empty() {
            username = candidate;
        }
    }

    // 5. 清洗引文正文（缺失 <blockquote> 时剥离 .title 后回退）
    let body_raw = if !bq_inner.trim().is_empty() {
        bq_inner
    } else {
        strip_tag_block_with_predicate(inner, "div", |a| attrs_has_class(a, "title"))
    };
    let body_html = preprocess_discourse_html_fragment(&body_raw, base, scheme);

    QuoteCardBlock {
        username,
        display_name,
        avatar_url,
        title_text,
        title_href,
        topic_id,
        post_number,
        category_name,
        category_color,
        body_html,
    }
}

fn has_open_boolean_attr(attrs: &str) -> bool {
    let bytes = attrs.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= bytes.len() {
            break;
        }
        let name_start = i;
        while i < bytes.len() && !bytes[i].is_ascii_whitespace() && bytes[i] != b'=' {
            i += 1;
        }
        let name = attrs[name_start..i].trim();
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        let mut val: Option<&str> = None;
        if i < bytes.len() && bytes[i] == b'=' {
            i += 1;
            while i < bytes.len() && bytes[i].is_ascii_whitespace() {
                i += 1;
            }
            if i < bytes.len() && (bytes[i] == b'"' || bytes[i] == b'\'') {
                let q = bytes[i];
                i += 1;
                let v_start = i;
                while i < bytes.len() && bytes[i] != q {
                    i += 1;
                }
                val = Some(attrs[v_start..i].trim());
                if i < bytes.len() && bytes[i] == q {
                    i += 1;
                }
            } else {
                let v_start = i;
                while i < bytes.len() && !bytes[i].is_ascii_whitespace() {
                    i += 1;
                }
                val = Some(attrs[v_start..i].trim());
            }
        }
        if name.eq_ignore_ascii_case("open") {
            return match val {
                None => true,
                Some(v) => !v.eq_ignore_ascii_case("false"),
            };
        }
    }
    false
}

fn parse_single_details_block(
    attrs: &str,
    inner: &str,
    base: &str,
    scheme: &str,
) -> DetailsBlock {
    let default_open = has_open_boolean_attr(attrs);
    let lower = inner.to_ascii_lowercase();
    let (summary_text, body_raw) = if let Some(s_pos) = find_tag_start(&lower, 0, "summary")
        && let Some((_, s_open_end)) = read_open_tag(inner, s_pos, "summary")
    {
        let (s_close, s_after) = find_matching_close_end(inner, &lower, s_open_end, "summary");
        let title =
            collapse_whitespace(&decode_basic_entities(&strip_all_tags(&inner[s_open_end..s_close])));
        let mut rest = String::with_capacity(inner.len());
        rest.push_str(&inner[..s_pos]);
        rest.push_str(&inner[s_after..]);
        (title, rest)
    } else {
        (String::new(), inner.to_string())
    };
    let summary = if summary_text.is_empty() {
        "点击展开详情".to_string()
    } else {
        summary_text
    };
    let body_html = preprocess_discourse_html_fragment(&body_raw, base, scheme);
    DetailsBlock {
        summary,
        body_html,
        default_open,
    }
}

fn parse_single_poll_block(attrs: &str, inner: &str) -> PollBlock {
    let poll_name = extract_attr(attrs, "data-poll-name")
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "poll".to_string());

    let title = extract_div_inner_by_class(inner, "poll-title")
        .map(|raw| collapse_whitespace(&decode_basic_entities(&strip_all_tags(&raw))))
        .filter(|t| !t.is_empty());

    let inner_lower = inner.to_ascii_lowercase();
    let mut fallback_options = Vec::new();
    let mut scan = 0usize;
    while let Some(li_pos) = find_tag_start(&inner_lower, scan, "li") {
        let Some((_, open_end)) = read_open_tag(inner, li_pos, "li") else {
            break;
        };
        let (close_pos, after_close) =
            find_matching_close_end(inner, &inner_lower, open_end, "li");
        let opt_text = collapse_whitespace(&decode_basic_entities(&strip_all_tags(
            &inner[open_end..close_pos],
        )));
        if !opt_text.is_empty() {
            fallback_options.push(opt_text);
        }
        scan = after_close;
    }

    PollBlock {
        poll_name,
        title,
        fallback_options,
    }
}

/// 将 HTML 属性 `attr="/..."` 或 `attr="//..."` 补全为绝对 URL。
pub(crate) fn absolutize_attr(input: &str, attr: &str, base: &str, scheme: &str) -> String {
    let mut result = input.to_string();
    for quote in ['"', '\''] {
        let proto_pat = format!("{attr}={quote}//");
        let proto_rep = format!("{attr}={quote}{scheme}://");
        result = result.replace(&proto_pat, &proto_rep);

        let root_pat = format!("{attr}={quote}/");
        // 注意上面已把 `//` 替换为 `{scheme}://`，此处剩余的 `=/` 均为单斜杠根相对路径
        let root_rep = format!("{attr}={quote}{base}/");
        result = result.replace(&root_pat, &root_rep);
    }
    result
}

fn normalize_inline_math_spans(input: &str) -> String {
    transform_tag_block_with_predicate(
        input,
        "span",
        |attrs| attrs_has_class(attrs, "math"),
        |_, inner| {
            let latex = extract_latex_from_math_inner(inner);
            if latex.is_empty() {
                String::new()
            } else {
                let preview = render_latex_to_unicode(&latex);
                format!("<code>{}</code>", escape_html_attr(&preview))
            }
        },
    )
}

fn push_cleaned_html_block(
    blocks: &mut Vec<PostContentBlock>,
    raw: &str,
    base: &str,
    scheme: &str,
) {
    if raw.trim().is_empty() {
        return;
    }
    let cleaned = preprocess_discourse_html_fragment(raw, base, scheme);
    if !cleaned.trim().is_empty() {
        blocks.push(PostContentBlock::Html(cleaned));
    }
}

fn extract_paragraph_display_latex(inner: &str) -> Option<String> {
    let plain = decode_basic_entities(&strip_all_tags(inner));
    let trimmed = plain.trim();
    let latex = if let Some(inner_dl) = trimmed.strip_prefix("$$").and_then(|s| s.strip_suffix("$$")) {
        inner_dl.trim()
    } else {
        trimmed
            .strip_prefix("\\[")
            .and_then(|s| s.strip_suffix("\\]"))?
            .trim()
    };
    if latex.is_empty() {
        None
    } else {
        Some(latex.to_string())
    }
}

fn push_html_and_display_math_blocks(
    blocks: &mut Vec<PostContentBlock>,
    fragment: &str,
    base: &str,
    scheme: &str,
) {
    let lower = fragment.to_ascii_lowercase();
    let mut cursor = 0usize;

    while cursor < fragment.len() {
        let Some(p_pos) = find_tag_start(&lower, cursor, "p") else {
            break;
        };
        let Some((_, open_end)) = read_open_tag(fragment, p_pos, "p") else {
            break;
        };
        let (close_pos, after_close) = find_matching_close_end(fragment, &lower, open_end, "p");
        let p_inner = &fragment[open_end..close_pos];
        if let Some(latex) = extract_paragraph_display_latex(p_inner) {
            push_cleaned_html_block(blocks, &fragment[cursor..p_pos], base, scheme);
            let unicode_preview = render_latex_to_unicode(&latex);
            blocks.push(PostContentBlock::Math(MathBlock {
                latex,
                unicode_preview,
            }));
            cursor = after_close;
        } else {
            let next_start = after_close;
            if next_start <= cursor {
                break;
            }
            // 不拆分普通段落，继续寻找后续是否含独立公式段
            let mut look = next_start;
            let mut found_math_after = None;
            while let Some(np) = find_tag_start(&lower, look, "p") {
                let Some((_, nopen)) = read_open_tag(fragment, np, "p") else {
                    break;
                };
                let (nclose, nafter) = find_matching_close_end(fragment, &lower, nopen, "p");
                if let Some(latex) = extract_paragraph_display_latex(&fragment[nopen..nclose]) {
                    found_math_after = Some((np, nafter, latex));
                    break;
                }
                look = nafter;
            }
            if let Some((np, nafter, latex)) = found_math_after {
                push_cleaned_html_block(blocks, &fragment[cursor..np], base, scheme);
                let unicode_preview = render_latex_to_unicode(&latex);
                blocks.push(PostContentBlock::Math(MathBlock {
                    latex,
                    unicode_preview,
                }));
                cursor = nafter;
            } else {
                break;
            }
        }
    }

    push_cleaned_html_block(blocks, &fragment[cursor..], base, scheme);
}

fn parse_single_code_block(pre_attrs: &str, pre_inner: &str) -> Option<CodeBlock> {
    let pre_inner_lower = pre_inner.to_ascii_lowercase();
    let (code_attrs, code_raw) = if let Some(code_pos) = find_tag_start(&pre_inner_lower, 0, "code")
        && let Some((attrs, code_open_end)) = read_open_tag(pre_inner, code_pos, "code")
    {
        let (code_close_pos, _) =
            find_matching_close_end(pre_inner, &pre_inner_lower, code_open_end, "code");
        (Some(attrs), &pre_inner[code_open_end..code_close_pos])
    } else {
        (None, pre_inner)
    };

    let language = code_attrs
        .and_then(extract_code_language)
        .or_else(|| extract_code_language(pre_attrs));
    let cleaned = decode_basic_entities(&strip_tags_preserve_whitespace(code_raw));
    let code = cleaned
        .replace("\r\n", "\n")
        .trim_matches('\n')
        .to_string();
    if code.trim().is_empty() {
        None
    } else {
        Some(CodeBlock { language, code })
    }
}

fn detect_mermaid_diagram_type(source: &str) -> String {
    for raw in source.lines() {
        let trimmed = raw.trim();
        if trimmed.is_empty() || trimmed.starts_with("%%") {
            continue;
        }
        let head = trimmed.split_whitespace().next().unwrap_or("").to_ascii_lowercase();
        return match head.as_str() {
            "flowchart" | "graph" => "流程图 (Flowchart)".to_string(),
            "sequencediagram" => "时序图 (Sequence)".to_string(),
            "classdiagram" => "类图 (Class)".to_string(),
            "statediagram" | "statediagram-v2" => "状态图 (State)".to_string(),
            "erdiagram" => "ER 关系图".to_string(),
            "gantt" => "甘特图 (Gantt)".to_string(),
            "pie" => "饼图 (Pie)".to_string(),
            "mindmap" => "思维导图 (Mindmap)".to_string(),
            "gitgraph" => "Git 分支图".to_string(),
            _ => "Mermaid 图表".to_string(),
        };
    }
    "Mermaid 图表".to_string()
}

fn extract_latex_from_math_inner(inner: &str) -> String {
    let lower = inner.to_ascii_lowercase();
    if let Some(ann_pos) = find_tag_start(&lower, 0, "annotation")
        && let Some((attrs, open_end)) = read_open_tag(inner, ann_pos, "annotation")
        && attrs.to_ascii_lowercase().contains("x-tex")
    {
        let (close_pos, _) = find_matching_close_end(inner, &lower, open_end, "annotation");
        let tex = decode_basic_entities(inner[open_end..close_pos].trim());
        if !tex.trim().is_empty() {
            return tex.trim().to_string();
        }
    }

    let plain = decode_basic_entities(&strip_tags_preserve_whitespace(inner));
    let mut trimmed = plain.trim();
    if let Some(s) = trimmed.strip_prefix("$$").and_then(|s| s.strip_suffix("$$")) {
        trimmed = s.trim();
    } else if let Some(s) = trimmed.strip_prefix("\\[").and_then(|s| s.strip_suffix("\\]")) {
        trimmed = s.trim();
    } else if trimmed.starts_with('$') && trimmed.ends_with('$') && trimmed.len() >= 2 {
        trimmed = trimmed[1..trimmed.len() - 1].trim();
    }
    trimmed.to_string()
}

fn extract_brace_group(input: &str) -> Option<(&str, &str)> {
    let rest = input.trim_start();
    if !rest.starts_with('{') {
        return None;
    }
    let mut depth = 0usize;
    for (idx, ch) in rest.char_indices() {
        match ch {
            '{' => depth += 1,
            '}' => {
                depth = depth.saturating_sub(1);
                if depth == 0 {
                    return Some((&rest[1..idx], &rest[idx + 1..]));
                }
            }
            _ => {}
        }
    }
    None
}

fn superscript_char(ch: char) -> Option<char> {
    Some(match ch {
        '0' => '⁰',
        '1' => '¹',
        '2' => '²',
        '3' => '³',
        '4' => '⁴',
        '5' => '⁵',
        '6' => '⁶',
        '7' => '⁷',
        '8' => '⁸',
        '9' => '⁹',
        '+' => '⁺',
        '-' => '⁻',
        'n' => 'ⁿ',
        'i' => 'ⁱ',
        _ => return None,
    })
}

fn subscript_char(ch: char) -> Option<char> {
    Some(match ch {
        '0' => '₀',
        '1' => '₁',
        '2' => '₂',
        '3' => '₃',
        '4' => '₄',
        '5' => '₅',
        '6' => '₆',
        '7' => '₇',
        '8' => '₈',
        '9' => '₉',
        '+' => '₊',
        '-' => '₋',
        '=' => '₌',
        'i' => 'ᵢ',
        'j' => 'ⱼ',
        'n' => 'ₙ',
        _ => return None,
    })
}

/// 将常用 LaTeX 公式语法转换为清晰易读的 Unicode 数学排版预览文本。
pub fn render_latex_to_unicode(latex: &str) -> String {
    let mut s = latex.trim().replace("\r\n", "\n");
    for cmd in ["\\left", "\\right", "\\displaystyle", "\\quad", "\\qquad"] {
        s = s.replace(cmd, " ");
    }

    // 处理 \frac{a}{b} -> (a)/(b) 或 a/b
    while let Some(pos) = s.find("\\frac") {
        let after = &s[pos + 5..];
        if let Some((num, rest1)) = extract_brace_group(after)
            && let Some((den, rest2)) = extract_brace_group(rest1)
        {
            let n = render_latex_to_unicode(num);
            let d = render_latex_to_unicode(den);
            let formatted = if n.chars().count() <= 2 && d.chars().count() <= 2 {
                format!("{n}/{d}")
            } else {
                format!("({n})/({d})")
            };
            s = format!("{}{}{}", &s[..pos], formatted, rest2);
        } else {
            s.replace_range(pos..pos + 5, "frac");
        }
    }

    // 处理 \sqrt{x} -> √(x)
    while let Some(pos) = s.find("\\sqrt") {
        let after = &s[pos + 5..];
        if let Some((arg, rest)) = extract_brace_group(after) {
            let inner = render_latex_to_unicode(arg);
            let formatted = if inner.chars().count() == 1 {
                format!("√{inner}")
            } else {
                format!("√({inner})")
            };
            s = format!("{}{}{}", &s[..pos], formatted, rest);
        } else {
            s.replace_range(pos..pos + 5, "√");
        }
    }

    // 处理 \text{...} / \mathrm{...} / \mathbf{...}
    for wrap in ["\\text", "\\mathrm", "\\mathbf", "\\mathcal", "\\operatorname"] {
        while let Some(pos) = s.find(wrap) {
            let after = &s[pos + wrap.len()..];
            if let Some((arg, rest)) = extract_brace_group(after) {
                s = format!("{}{}{}", &s[..pos], arg, rest);
            } else {
                break;
            }
        }
    }

    const COMMANDS: &[(&str, &str)] = &[
        ("\\Longleftrightarrow", "⟺"),
        ("\\Leftrightarrow", "⇔"),
        ("\\Rightarrow", "⇒"),
        ("\\Leftarrow", "⇐"),
        ("\\rightarrow", "→"),
        ("\\leftarrow", "←"),
        ("\\leftrightarrow", "↔"),
        ("\\infty", "∞"),
        ("\\approx", "≈"),
        ("\\equiv", "≡"),
        ("\\partial", "∂"),
        ("\\nabla", "∇"),
        ("\\forall", "∀"),
        ("\\exists", "∃"),
        ("\\emptyset", "∅"),
        ("\\notin", "∉"),
        ("\\subseteq", "⊆"),
        ("\\subset", "⊂"),
        ("\\lambda", "λ"),
        ("\\Lambda", "Λ"),
        ("\\alpha", "α"),
        ("\\beta", "β"),
        ("\\gamma", "γ"),
        ("\\Gamma", "Γ"),
        ("\\delta", "δ"),
        ("\\Delta", "Δ"),
        ("\\epsilon", "ε"),
        ("\\varepsilon", "ε"),
        ("\\theta", "θ"),
        ("\\Theta", "Θ"),
        ("\\sigma", "σ"),
        ("\\Sigma", "Σ"),
        ("\\omega", "ω"),
        ("\\Omega", "Ω"),
        ("\\varphi", "φ"),
        ("\\phi", "φ"),
        ("\\Phi", "Φ"),
        ("\\times", "×"),
        ("\\cdot", "·"),
        ("\\circ", "∘"),
        ("\\prod", "∏"),
        ("\\sum", "∑"),
        ("\\int", "∫"),
        ("\\neq", "≠"),
        ("\\leq", "≤"),
        ("\\geq", "≥"),
        ("\\le", "≤"),
        ("\\ge", "≥"),
        ("\\pm", "±"),
        ("\\mp", "∓"),
        ("\\div", "÷"),
        ("\\in", "∈"),
        ("\\cup", "∪"),
        ("\\cap", "∩"),
        ("\\to", "→"),
        ("\\pi", "π"),
        ("\\Pi", "Π"),
        ("\\mu", "μ"),
        ("\\eta", "η"),
        ("\\rho", "ρ"),
        ("\\tau", "τ"),
        ("\\chi", "χ"),
        ("\\psi", "ψ"),
        ("\\Psi", "Ψ"),
    ];
    for &(cmd, rep) in COMMANDS {
        s = s.replace(cmd, rep);
    }

    // 处理简单上/下标（^{...}, ^x, _{...}, _x）
    let mut out = String::with_capacity(s.len());
    let chars: Vec<char> = s.chars().collect();
    let mut i = 0usize;
    while i < chars.len() {
        let ch = chars[i];
        if (ch == '^' || ch == '_') && i + 1 < chars.len() {
            let is_sup = ch == '^';
            if chars[i + 1] == '{' {
                let mut end = i + 2;
                while end < chars.len() && chars[end] != '}' {
                    end += 1;
                }
                if end < chars.len() {
                    let group: String = chars[i + 2..end].iter().collect();
                    let mapped: Option<String> = group
                        .chars()
                        .map(|c| {
                            if is_sup {
                                superscript_char(c)
                            } else {
                                subscript_char(c)
                            }
                        })
                        .collect();
                    if let Some(m) = mapped {
                        out.push_str(&m);
                        i = end + 1;
                        continue;
                    }
                }
            } else if let Some(m) = if is_sup {
                superscript_char(chars[i + 1])
            } else {
                subscript_char(chars[i + 1])
            } {
                out.push(m);
                i += 2;
                continue;
            }
        }
        if ch != '{' && ch != '}' {
            out.push(ch);
        }
        i += 1;
    }

    collapse_whitespace(&out)
}

fn parse_media_tag_block(
    kind: MediaBlockKind,
    attrs: &str,
    inner: &str,
    base: &str,
    scheme: &str,
) -> Option<MediaBlock> {
    let raw_src = extract_attr(attrs, "src").or_else(|| {
        let lower = inner.to_ascii_lowercase();
        let src_pos = find_tag_start(&lower, 0, "source")?;
        let (src_attrs, _) = read_open_tag(inner, src_pos, "source")?;
        extract_attr(src_attrs, "src")
    })?;
    let url = resolve_url(&raw_src, base, scheme);
    if url.trim().is_empty() {
        return None;
    }
    let poster_url = extract_attr(attrs, "poster")
        .map(|p| resolve_url(&p, base, scheme))
        .filter(|s| !s.trim().is_empty());
    let title = extract_attr(attrs, "title")
        .or_else(|| {
            Url::parse(&url)
                .ok()
                .and_then(|u| u.path_segments()?.next_back().map(str::to_string))
                .filter(|s| !s.trim().is_empty())
        })
        .unwrap_or_else(|| match kind {
            MediaBlockKind::Video => "视频媒体".to_string(),
            MediaBlockKind::Audio => "音频文件".to_string(),
            MediaBlockKind::Attachment => "下载附件".to_string(),
        });

    Some(MediaBlock {
        kind,
        url,
        title,
        size_label: None,
        poster_url,
    })
}

fn parse_attachment_block(
    attrs: &str,
    inner: &str,
    base: &str,
    scheme: &str,
) -> Option<MediaBlock> {
    let raw_href = extract_attr(attrs, "href")?;
    let url = resolve_url(&raw_href, base, scheme);
    if url.trim().is_empty() {
        return None;
    }
    let inner_text = collapse_whitespace(&decode_basic_entities(&strip_all_tags(inner)));
    let title = if inner_text.is_empty() {
        Url::parse(&url)
            .ok()
            .and_then(|u| u.path_segments()?.next_back().map(str::to_string))
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| "下载附件".to_string())
    } else {
        inner_text
    };
    let size_label = extract_attr(attrs, "data-size")
        .or_else(|| extract_attr(attrs, "title"))
        .filter(|s| s.to_ascii_lowercase().contains("kb") || s.to_ascii_lowercase().contains("mb"));

    Some(MediaBlock {
        kind: MediaBlockKind::Attachment,
        url,
        title,
        size_label,
        poster_url: None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rewrites_relative_urls_and_strips_lightbox_noise() {
        let cooked = r##"
<p>来看一张图片：</p>
<div class="lightbox-wrapper">
  <a class="lightbox" href="/uploads/default/original/1X/a.png">
    <img src="/uploads/default/optimized/1X/a_2_690x400.png" alt="示例">
    <div class="meta">
      <svg class="fa d-icon d-icon-far-image svg-icon"><use href="#far-image"></use></svg>
      <span class="filename">a.png</span>
      <span class="informations">1200×800 120 KB</span>
    </div>
  </a>
</div>
<p><img src="//cdn.linux.do/emoji/smile.png"></p>
"##;

        let cleaned = preprocess_discourse_html(cooked, "https://linux.do");
        assert!(cleaned.contains("href=\"https://linux.do/uploads/default/original/1X/a.png\""));
        assert!(cleaned.contains("src=\"https://linux.do/uploads/default/optimized/1X/a_2_690x400.png\""));
        assert!(cleaned.contains("src=\"https://cdn.linux.do/emoji/smile.png\""));
        assert!(!cleaned.contains("class=\"meta\""));
        assert!(!cleaned.contains("<svg"));
        assert!(!cleaned.contains("1200×800"));
    }

    #[test]
    fn cleans_quote_aside_avatars() {
        let cooked = r#"<aside class="quote no-group" data-username="neo"><div class="title"><img src="/user_avatar/linux.do/neo/48/1.png" class="avatar"> neo:</div><blockquote><p>引用正文</p></blockquote></aside>"#;
        let cleaned = preprocess_discourse_html(cooked, "https://linux.do");
        assert!(!cleaned.contains("class=\"avatar\""));
        assert!(cleaned.contains("<blockquote><p>引用正文</p></blockquote>"));
        assert!(cleaned.contains("neo:"));
    }

    #[test]
    fn extracts_internal_topic_ids_accurately() {
        let base = "https://linux.do";
        assert_eq!(
            extract_internal_topic_id("/t/topic/12345", base),
            Some((12345, None))
        );
        assert_eq!(
            extract_internal_topic_id("/t/rust-gpui-share/3282056/12?u=test", base),
            Some((3282056, Some(12)))
        );
        assert_eq!(
            extract_internal_topic_id("https://linux.do/t/998877", base),
            Some((998877, None))
        );
        assert_eq!(
            extract_internal_topic_id("https://linux.do/t/998877/5#post_5", base),
            Some((998877, Some(5)))
        );
        assert_eq!(
            extract_internal_topic_id("https://github.com/t/slug/123", base),
            None
        );
        assert_eq!(
            extract_internal_topic_id("https://linux.do/c/develop/1", base),
            None
        );
    }

    #[test]
    fn normalizes_details_spoiler_onebox_and_poll_blocks() {
        let cooked = r#"
<details><summary>配置明细</summary><p>隐藏步骤 1</p></details>
<div class="spoiler"><p>大结局剧透</p></div>
<p>内联<span class="spoiled">关键数字</span>测试</p>
<aside class="onebox allowlistedgeneric"><header><a href="https://example.com">Source</a></header><article class="onebox-body"><h3><a href="/t/demo/100">示例文档</a></h3><p>一段简介</p></article></aside>
<div class="poll" data-poll-name="poll"><ul><li data-poll-option-id="1">方案 A</li><li data-poll-option-id="2">方案 B</li></ul></div>
"#;
        let cleaned = preprocess_discourse_html(cooked, "https://linux.do");
        assert!(cleaned.contains("▶ 配置明细"));
        assert!(cleaned.contains("隐藏步骤 1"));
        assert!(cleaned.contains("【剧透折叠内容】"));
        assert!(cleaned.contains("【剧透：关键数字】"));
        assert!(cleaned.contains("🔗 链接卡片："));
        assert!(cleaned.contains("https://linux.do/t/demo/100"));
        assert!(cleaned.contains("示例文档"));
        assert!(cleaned.contains("📊 话题投票"));
        assert!(cleaned.contains("<li>方案 A</li><li>方案 B</li>"));
    }

    #[test]
    fn extracts_post_images_and_filters_emojis_and_avatars() {
        let cooked = r#"
<p><img src="/images/emoji/twemoji/smile.png" class="emoji" alt=":smile:"></p>
<p><img src="/user_avatar/linux.do/neo/48/1.png" class="avatar"></p>
<div class="lightbox-wrapper"><a class="lightbox" href="/uploads/default/original/1X/full.png"><img src="/uploads/default/optimized/1X/thumb.png" alt="架构图"></a></div>
<p><img src="/uploads/default/original/2X/plain.jpg" alt="附图"></p>
<div class="lightbox-wrapper"><a class="lightbox" href="https://linux.do/uploads/default/original/1X/full.png"><img src="/uploads/default/optimized/1X/thumb.png" alt="重复图"></a></div>
"#;
        let imgs = extract_post_images(cooked, "https://linux.do");
        assert_eq!(imgs.len(), 2);
        assert_eq!(
            imgs[0],
            PostImage {
                src: "https://linux.do/uploads/default/optimized/1X/thumb.png".to_string(),
                full_url: "https://linux.do/uploads/default/original/1X/full.png".to_string(),
                alt: "架构图".to_string(),
            }
        );
        assert_eq!(
            imgs[1],
            PostImage {
                src: "https://linux.do/uploads/default/original/2X/plain.jpg".to_string(),
                full_url: "https://linux.do/uploads/default/original/2X/plain.jpg".to_string(),
                alt: "附图".to_string(),
            }
        );
    }

    #[test]
    fn extracts_html_toc_ignoring_quotes() {
        let cooked = r#"
<aside class="quote"><blockquote><h2>引用他人标题</h2></blockquote></aside>
<h1>第一章 &amp; 总览</h1>
<h2 id="sub">核心 <code>设计</code> 方案</h2>
"#;
        let toc = extract_html_toc(cooked);
        assert_eq!(
            toc,
            vec![
                TocEntry {
                    level: 1,
                    title: "第一章 & 总览".to_string(),
                },
                TocEntry {
                    level: 2,
                    title: "核心 设计 方案".to_string(),
                },
            ]
        );
    }

    #[test]
    fn extracts_code_blocks_with_language_and_entities() {
        let cooked = r#"
<p>第一段代码：</p>
<pre><code class="lang-rust hljs"><span class="hljs-keyword">fn</span> main() {
    let s = &quot;hi&quot;;
    println!("1 &lt; 2 &amp;&amp; {}", s);
}
</code></pre>
<pre class="language-bash"><code>echo "hello"
</code></pre>
<pre><code class="lang-auto">   </code></pre>
"#;
        let blocks = extract_code_blocks(cooked);
        assert_eq!(blocks.len(), 2);
        assert_eq!(blocks[0].language.as_deref(), Some("rust"));
        assert_eq!(
            blocks[0].code,
            "fn main() {\n    let s = \"hi\";\n    println!(\"1 < 2 && {}\", s);\n}"
        );
        assert_eq!(blocks[1].language.as_deref(), Some("bash"));
        assert_eq!(blocks[1].code, "echo \"hello\"");
    }

    #[test]
    fn wraps_inline_emojis_and_splits_quote_cards() {
        let cooked = r#"
<p>前缀文字<img src="/images/emoji/twemoji/rocket.png?v=16" title=":rocket:" class="emoji" alt=":rocket:">后缀文字</p>
<aside class="quote no-group" data-username="alice" data-display-name="Alice" data-post="3" data-topic="1001">
  <div class="title">
    <div class="quote-controls"></div>
    <img alt="" width="24" height="24" src="/user_avatar/linux.do/alice/{size}/10.png" class="avatar">
    <div class="quote-title__text-content"><a href="/t/demo-topic/1001/3">示例主题标题</a></div>
    <a class="badge-category__wrapper" href="/c/dev/4"><span class="badge-category" style="--category-badge-color: #0088CC;"><span class="badge-category__name">开发调优</span></span></a>
  </div>
  <blockquote>
    <p>引用内包含表情<img src="/images/emoji/noto/heart.png" class="emoji only-emoji" alt=":heart:">结束</p>
  </blockquote>
</aside>
<p>尾部总结</p>
"#;

        let blocks = parse_discourse_content_blocks(cooked, "https://linux.do");
        assert_eq!(blocks.len(), 3);

        let PostContentBlock::Html(lead) = &blocks[0] else {
            panic!("首块应为普通 HTML");
        };
        assert!(lead.contains(
            r#"<span><img src="https://linux.do/images/emoji/twemoji/rocket.png?v=16" alt=":rocket:" class="emoji" width="20" height="20"></span>"#
        ));

        let PostContentBlock::QuoteCard(quote) = &blocks[1] else {
            panic!("第二块应为 QuoteCard");
        };
        assert_eq!(quote.username, "alice");
        assert_eq!(quote.display_name.as_deref(), Some("Alice"));
        assert_eq!(quote.topic_id, Some(1001));
        assert_eq!(quote.post_number, Some(3));
        assert_eq!(
            quote.avatar_url.as_deref(),
            Some("https://linux.do/user_avatar/linux.do/alice/48/10.png")
        );
        assert_eq!(quote.title_text.as_deref(), Some("示例主题标题"));
        assert_eq!(
            quote.title_href.as_deref(),
            Some("https://linux.do/t/demo-topic/1001/3")
        );
        assert_eq!(quote.category_name.as_deref(), Some("开发调优"));
        assert_eq!(quote.category_color.as_deref(), Some("#0088CC"));
        assert!(quote.body_html.contains(
            r#"<span><img src="https://linux.do/images/emoji/noto/heart.png" alt=":heart:" class="emoji" width="32" height="32"></span>"#
        ));

        let PostContentBlock::Html(tail) = &blocks[2] else {
            panic!("尾块应为普通 HTML");
        };
        assert!(tail.contains("尾部总结"));
    }

    #[test]
    fn parses_interactive_details_spoiler_and_poll_blocks_in_order() {
        let cooked = r#"
<p>前置说明</p>
<details open data-open="false"><summary>日志明细 &amp; 参数</summary><p>折叠内容<img src="/uploads/demo.png"></p></details>
<details data-open="true"><summary>默认关闭块</summary><p>次要说明</p></details>
<aside class="quote" data-username="bob"><blockquote><p>引文</p></blockquote></aside>
<div class="spoiler"><p>隐藏剧情内容</p></div>
<div class="poll" data-poll-name="poll1"><div class="poll-title">本周选哪个？</div><ul><li data-poll-option-id="a">选项甲</li><li data-poll-option-id="b">选项乙 &amp; 丙</li></ul></div>
<p>结尾总结</p>
"#;

        let blocks = parse_discourse_content_blocks(cooked, "https://linux.do");
        assert_eq!(blocks.len(), 7);
        assert!(matches!(&blocks[0], PostContentBlock::Html(h) if h.contains("前置说明")));

        let PostContentBlock::Details(d1) = &blocks[1] else {
            panic!("第 2 块应为 Details");
        };
        assert_eq!(d1.summary, "日志明细 & 参数");
        assert!(d1.default_open);
        assert!(d1.body_html.contains("https://linux.do/uploads/demo.png"));

        let PostContentBlock::Details(d2) = &blocks[2] else {
            panic!("第 3 块应为 Details");
        };
        assert_eq!(d2.summary, "默认关闭块");
        assert!(!d2.default_open);

        assert!(matches!(&blocks[3], PostContentBlock::QuoteCard(q) if q.username == "bob"));

        let PostContentBlock::Spoiler(sp) = &blocks[4] else {
            panic!("第 5 块应为 Spoiler");
        };
        assert!(sp.body_html.contains("隐藏剧情内容"));

        let PostContentBlock::Poll(poll) = &blocks[5] else {
            panic!("第 6 块应为 Poll");
        };
        assert_eq!(poll.poll_name, "poll1");
        assert_eq!(poll.title.as_deref(), Some("本周选哪个？"));
        assert_eq!(poll.fallback_options, vec!["选项甲", "选项乙 & 丙"]);

        assert!(matches!(&blocks[6], PostContentBlock::Html(h) if h.contains("结尾总结")));
    }

    #[test]
    fn converts_latex_expressions_to_readable_unicode() {
        assert_eq!(render_latex_to_unicode(r"\frac{1}{2} + \sqrt{x}"), "1/2 + √x");
        assert_eq!(
            render_latex_to_unicode(r"\sum_{i=1}^{n} x_i^2 \to \infty"),
            "∑ᵢ₌₁ⁿ xᵢ² → ∞"
        );
        let sum_rendered = render_latex_to_unicode(r"\alpha \leq \beta \Rightarrow x^2 + y_0");
        assert!(sum_rendered.contains('α'));
        assert!(sum_rendered.contains('≤'));
        assert!(sum_rendered.contains('β'));
        assert!(sum_rendered.contains('⇒'));
        assert!(sum_rendered.contains('²'));
        assert!(sum_rendered.contains('₀'));
    }

    #[test]
    fn parses_code_mermaid_math_and_media_blocks_in_order() {
        let cooked = r##"
<p>前置段落包含行内公式 <span class="math">\alpha + \beta</span>。</p>
<pre><code class="lang-rust">fn main() {
    println!("hi");
}
</code></pre>
<pre><code class="language-mermaid">flowchart TD
    A --&gt; B
</code></pre>
<div class="math">$$\frac{a}{b} \approx \pi$$</div>
<p>$$E = mc^2$$</p>
<video controls poster="/uploads/poster.jpg"><source src="/uploads/demo.mp4"></video>
<audio controls src="https://cdn.example.com/clip.mp3"></audio>
<a class="attachment" href="/uploads/short-url/spec.zip">设计规范包.zip</a>
"##;

        let blocks = parse_discourse_content_blocks(cooked, "https://linux.do");
        assert_eq!(blocks.len(), 8);

        assert!(matches!(&blocks[0], PostContentBlock::Html(h) if h.contains("α + β")));

        let PostContentBlock::Code(cb) = &blocks[1] else {
            panic!("第 2 块应为 Code");
        };
        assert_eq!(cb.language.as_deref(), Some("rust"));
        assert!(cb.code.contains("fn main()"));

        let PostContentBlock::Mermaid(mb) = &blocks[2] else {
            panic!("第 3 块应为 Mermaid");
        };
        assert_eq!(mb.diagram_type, "流程图 (Flowchart)");
        assert!(mb.source.contains("A --> B"));

        let PostContentBlock::Math(math1) = &blocks[3] else {
            panic!("第 4 块应为 MathDiv");
        };
        assert_eq!(math1.latex, r"\frac{a}{b} \approx \pi");
        assert!(math1.unicode_preview.contains("a/b ≈ π"));

        let PostContentBlock::Math(math2) = &blocks[4] else {
            panic!("第 5 块应为段落公式");
        };
        assert_eq!(math2.latex, "E = mc^2");
        assert_eq!(math2.unicode_preview, "E = mc²");

        let PostContentBlock::Media(vid) = &blocks[5] else {
            panic!("第 6 块应为 Video");
        };
        assert_eq!(vid.kind, MediaBlockKind::Video);
        assert_eq!(vid.url, "https://linux.do/uploads/demo.mp4");
        assert_eq!(
            vid.poster_url.as_deref(),
            Some("https://linux.do/uploads/poster.jpg")
        );

        let PostContentBlock::Media(aud) = &blocks[6] else {
            panic!("第 7 块应为 Audio");
        };
        assert_eq!(aud.kind, MediaBlockKind::Audio);
        assert_eq!(aud.url, "https://cdn.example.com/clip.mp3");

        let PostContentBlock::Media(att) = &blocks[7] else {
            panic!("第 8 块应为 Attachment");
        };
        assert_eq!(att.kind, MediaBlockKind::Attachment);
        assert_eq!(att.url, "https://linux.do/uploads/short-url/spec.zip");
        assert_eq!(att.title, "设计规范包.zip");
    }
}
