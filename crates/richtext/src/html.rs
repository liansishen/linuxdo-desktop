//! Discourse `cooked` HTML 清洗预处理与站内链接识别。

use url::Url;

/// 清洗并规范化 Discourse 服务端下发的 `cooked` HTML，以适配原生 `TextView::html` 渲染：
/// 1. 剔除 Lightbox 冗余 `<div class="meta">...</div>`、`<svg ...>...</svg>` 与 `<span class="badge-notification...">...</span>` 装饰节点；
/// 2. 将 `<aside class="quote">...</aside>` 规整为清晰的引用结构；
/// 3. 将站内相对路径 `/...` 与协议相对路径 `//...` 补全为绝对 URL。
pub fn preprocess_discourse_html(cooked: &str, base_url: &str) -> String {
    let base = base_url.trim_end_matches('/');
    let scheme = Url::parse(base)
        .ok()
        .map(|u| u.scheme().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "https".to_string());

    let mut html = strip_tag_block_with_predicate(cooked, "svg", |_| true);
    html = strip_tag_block_with_predicate(&html, "div", |attrs| {
        attrs_has_class(attrs, "meta") || attrs_has_class(attrs, "lightbox-wrapper-actions")
    });
    html = strip_tag_block_with_predicate(&html, "span", |attrs| {
        attrs_has_class(attrs, "badge-notification") || attrs_has_class(attrs, "informations")
    });
    html = normalize_quote_asides(&html);
    html = absolutize_attr(&html, "src", base, &scheme);
    html = absolutize_attr(&html, "href", base, &scheme);
    html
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

/// 按嵌套层级移除满足 `predicate` 的 `<tag ...>...</tag>` 块，避免破坏其余 HTML。
fn strip_tag_block_with_predicate<F>(input: &str, tag: &str, predicate: F) -> String
where
    F: Fn(&str) -> bool,
{
    let open_prefix = format!("<{tag}");
    let close_tag = format!("</{tag}>");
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
            cursor = tag_end + 1;
            continue;
        }

        let mut scan = tag_end + 1;
        let mut depth = 1usize;
        while scan < input.len() && depth > 0 {
            let next_open = lower[scan..]
                .find(&open_prefix)
                .map(|idx| scan + idx);
            let next_close = lower[scan..]
                .find(&close_tag)
                .map(|idx| scan + idx);

            match (next_open, next_close) {
                (Some(op), Some(cl)) if op < cl => {
                    let op_after = op + open_prefix.len();
                    let op_next = input.as_bytes().get(op_after).copied();
                    if matches!(op_next, Some(b'>' | b' ' | b'\t' | b'\r' | b'\n' | b'/')) {
                        if let Some(rel_end) = input[op_after..].find('>') {
                            let op_end = op_after + rel_end;
                            if !input[op_after..op_end].trim_end().ends_with('/') {
                                depth += 1;
                            }
                            scan = op_end + 1;
                        } else {
                            scan = op_after;
                        }
                    } else {
                        scan = op_after;
                    }
                }
                (_, Some(cl)) => {
                    depth -= 1;
                    scan = cl + close_tag.len();
                }
                _ => {
                    scan = input.len();
                    break;
                }
            }
        }
        cursor = scan;
    }

    out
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

/// 将 HTML 属性 `attr="/..."` 或 `attr="//..."` 补全为绝对 URL。
fn absolutize_attr(input: &str, attr: &str, base: &str, scheme: &str) -> String {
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
}
