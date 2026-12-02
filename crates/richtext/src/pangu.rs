//! 盘古之白排版辅助：在中日韩汉字与 ASCII 字母/数字之间自动插入单个空白分隔。

/// 判断字符是否属于 CJK 统一表意文字区间。
#[inline]
fn is_cjk_ideograph(ch: char) -> bool {
    matches!(
        ch,
        '\u{4E00}'..='\u{9FFF}'
            | '\u{3400}'..='\u{4DBF}'
            | '\u{F900}'..='\u{FAFF}'
            | '\u{20000}'..='\u{2A6DF}'
    )
}

/// 扫描并尝试消费从当前字节偏移开始的 `http://` 或 `https://` URL 片段。
fn find_url_end(rest: &str) -> Option<usize> {
    let lower = rest.get(..8).unwrap_or(rest).to_ascii_lowercase();
    if !(lower.starts_with("http://") || lower.starts_with("https://")) {
        return None;
    }
    let end = rest
        .char_indices()
        .find(|(_, ch)| ch.is_whitespace() || matches!(ch, '<' | '>' | '"' | '\'' | ')' | ']'))
        .map(|(idx, _)| idx)
        .unwrap_or(rest.len());
    Some(end)
}

/// 扫描并消费常见 HTML 字符实体（如 `&amp;`、`&#39;`、`&#x27;`），避免拆分内部编码。
fn find_html_entity_end(rest: &str) -> Option<usize> {
    if !rest.starts_with('&') {
        return None;
    }
    let chars = rest.char_indices().skip(1);
    let mut count = 0usize;
    for (idx, ch) in chars {
        count += 1;
        if count > 16 {
            return None;
        }
        if ch == ';' && count >= 2 {
            return Some(idx + ch.len_utf8());
        }
        if !(ch.is_ascii_alphanumeric() || (count == 1 && ch == '#')) {
            return None;
        }
    }
    None
}

/// 对纯文本应用盘古之白排版，在 CJK 汉字与 ASCII 字母/数字直接相邻处插入单个空格。
///
/// 会跳过已有空白并完整保护 `http://` / `https://` URL 片段与 HTML 实体内部不被改动。
pub fn apply_pangu_spacing(text: &str) -> String {
    if text.is_empty() {
        return String::new();
    }

    let mut out = String::with_capacity(text.len() + text.len() / 8);
    let mut prev_char: Option<char> = None;
    let mut idx = 0usize;

    while idx < text.len() {
        let rest = &text[idx..];

        if let Some(url_len) = find_url_end(rest) {
            let url = &rest[..url_len];
            out.push_str(url);
            prev_char = url.chars().last();
            idx += url_len;
            continue;
        }

        if let Some(entity_len) = find_html_entity_end(rest) {
            let entity = &rest[..entity_len];
            out.push_str(entity);
            prev_char = Some(';');
            idx += entity_len;
            continue;
        }

        let Some(ch) = rest.chars().next() else {
            break;
        };
        if let Some(prev) = prev_char
            && ((is_cjk_ideograph(prev) && ch.is_ascii_alphanumeric())
                || (prev.is_ascii_alphanumeric() && is_cjk_ideograph(ch)))
        {
            out.push(' ');
        }
        out.push(ch);
        prev_char = Some(ch);
        idx += ch.len_utf8();
    }

    out
}

/// 提取 HTML 标签名称（小写，若为闭合标签保留前导 `/`）。
fn parse_html_tag_name(tag_slice: &str) -> Option<String> {
    let inner = tag_slice
        .strip_prefix('<')?
        .strip_suffix('>')?
        .trim();
    if inner.is_empty() || inner.starts_with('!') || inner.starts_with('?') {
        return None;
    }
    let closing = inner.starts_with('/');
    let after_slash = inner.trim_start_matches('/').trim_start();
    let name: String = after_slash
        .chars()
        .take_while(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == ':')
        .collect::<String>()
        .to_ascii_lowercase();
    if name.is_empty() {
        return None;
    }
    if closing {
        Some(format!("/{name}"))
    } else {
        Some(name)
    }
}

/// 在保留 HTML 标签、属性、`<pre>` / `<code>` 代码块及链接 URL 文本不被破坏的前提下应用盘古之白。
pub fn apply_pangu_spacing_html(html: &str) -> String {
    if html.is_empty() {
        return String::new();
    }

    let mut out = String::with_capacity(html.len() + html.len() / 8);
    let mut skip_code_depth = 0usize;
    let mut anchor_depth = 0usize;
    let bytes = html.as_bytes();
    let mut pos = 0usize;

    while pos < bytes.len() {
        if bytes[pos] == b'<' {
            // 扫描完整标签，尊重引号属性内部的 `>`
            let mut end = pos + 1;
            let mut quote: Option<u8> = None;
            while end < bytes.len() {
                let b = bytes[end];
                if let Some(q) = quote {
                    if b == q {
                        quote = None;
                    }
                } else if b == b'"' || b == b'\'' {
                    quote = Some(b);
                } else if b == b'>' {
                    end += 1;
                    break;
                }
                end += 1;
            }
            let tag = &html[pos..end];
            out.push_str(tag);

            if let Some(tag_name) = parse_html_tag_name(tag) {
                let self_closing = tag.trim_end().ends_with("/>");
                match tag_name.as_str() {
                    "pre" | "code" | "script" | "style" if !self_closing => {
                        skip_code_depth += 1;
                    }
                    "/pre" | "/code" | "/script" | "/style" => {
                        skip_code_depth = skip_code_depth.saturating_sub(1);
                    }
                    "a" if !self_closing => {
                        anchor_depth += 1;
                    }
                    "/a" => {
                        anchor_depth = anchor_depth.saturating_sub(1);
                    }
                    _ => {}
                }
            }
            pos = end;
        } else {
            let next_tag = html[pos..].find('<').map(|rel| pos + rel).unwrap_or(html.len());
            let text_chunk = &html[pos..next_tag];
            let trimmed = text_chunk.trim_start();
            let looks_like_link_text = anchor_depth > 0
                && (trimmed.starts_with("http://")
                    || trimmed.starts_with("https://")
                    || trimmed.starts_with("www."));
            if skip_code_depth > 0 || looks_like_link_text {
                out.push_str(text_chunk);
            } else {
                out.push_str(&apply_pangu_spacing(text_chunk));
            }
            pos = next_tag;
        }
    }

    out
}

#[cfg(test)]
mod tests {
    use super::{apply_pangu_spacing, apply_pangu_spacing_html};

    #[test]
    fn inserts_space_between_cjk_and_ascii_alphanumeric() {
        assert_eq!(
            apply_pangu_spacing("使用Rust开发LinuxDo桌面客户端2026版"),
            "使用 Rust 开发 LinuxDo 桌面客户端 2026 版"
        );
    }

    #[test]
    fn preserves_existing_spaces_and_urls() {
        assert_eq!(
            apply_pangu_spacing("已有空格 Rust 客户端与第 1 篇"),
            "已有空格 Rust 客户端与第 1 篇"
        );
        assert_eq!(
            apply_pangu_spacing("访问 https://linux.do/t/topic-123 查看详情"),
            "访问 https://linux.do/t/topic-123 查看详情"
        );
        assert_eq!(
            apply_pangu_spacing("链接https://linux.do/t/123?q=Rust教程结尾"),
            "链接https://linux.do/t/123?q=Rust教程结尾"
        );
    }

    #[test]
    fn html_preserves_tags_code_pre_entities_and_href_urls() {
        let input = r#"<p>正在测试GPUI框架&amp;Rust代码：<code>let a1 = "中文Rust";</code><pre><span>测试123</span></pre>以及<a href="https://linux.do/t/abc123">https://linux.do/t/abc123文档</a>和<a href="https://linux.do/t/abc123">LinuxDo官网123</a></p>"#;
        let output = apply_pangu_spacing_html(input);
        assert!(output.contains("正在测试 GPUI 框架&amp;Rust 代码："));
        assert!(output.contains(r#"<code>let a1 = "中文Rust";</code>"#));
        assert!(output.contains("<pre><span>测试123</span></pre>"));
        assert!(output.contains(r#"<a href="https://linux.do/t/abc123">https://linux.do/t/abc123文档</a>"#));
        assert!(output.contains(r#"<a href="https://linux.do/t/abc123">LinuxDo 官网 123</a>"#));
    }
}
