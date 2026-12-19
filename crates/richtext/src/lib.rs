//! 富文本解析、HTML 清洗预处理与文档大纲提取模块。

pub mod export;
pub mod html;
pub mod pangu;
pub mod pdf_export;

use serde::{Deserialize, Serialize};

pub use export::{
    EmbeddedImageAsset, ExportPostInput, HtmlRenderOutput, MarkdownRenderStats,
    TopicExportFormat, TopicExportMeta, TopicExportOptions, TopicExportScope,
    collect_unresolved_markdown_upload_urls, cooked_html_to_markdown, escape_html_text,
    extract_html_embeddable_image_urls, extract_markdown_upload_short_urls, normalize_discourse_markdown_bbcode,
    prepare_cooked_html_for_export, render_single_post_markdown,
    render_single_post_markdown_with_uploads, render_topic_html, render_topic_markdown,
    render_topic_markdown_with_uploads, resolve_upload_urls_from_cooked,
    rewrite_markdown_upload_urls, sanitize_export_filename,
};
pub use pdf_export::{PdfRenderOutput, extract_pdf_embeddable_image_urls, render_topic_pdf};
pub use html::{
    CodeBlock, DetailsBlock, MathBlock, MediaBlock, MediaBlockKind, MermaidBlock, PollBlock,
    PostContentBlock, PostImage, QuoteCardBlock, SpoilerBlock, extract_code_blocks,
    extract_html_toc, extract_internal_topic_id, extract_post_images,
    parse_discourse_content_blocks, preprocess_discourse_html, render_latex_to_unicode,
};
pub use pangu::{apply_pangu_spacing, apply_pangu_spacing_html};

/// 文档大纲目录条目。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TocEntry {
    pub level: u8,
    pub title: String,
}

/// 富文本文档抽象占位。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RichDocument {
    pub raw_markdown: String,
    pub toc: Vec<TocEntry>,
}

/// 从 Markdown 文本中提取 ATX 标题目录（忽略围栏代码块内的 `#` 注释）。
pub fn extract_markdown_toc(markdown: &str) -> Vec<TocEntry> {
    let mut entries = Vec::new();
    let mut in_fence = false;

    for raw_line in markdown.lines() {
        let trimmed = raw_line.trim_start();
        if trimmed.starts_with("```") || trimmed.starts_with("~~~") {
            in_fence = !in_fence;
            continue;
        }
        if in_fence {
            continue;
        }

        let hashes = trimmed.bytes().take_while(|&b| b == b'#').count();
        if (1..=6).contains(&hashes) {
            let rest = &trimmed[hashes..];
            if rest.starts_with(' ') || rest.starts_with('\t') {
                let title = rest.trim().trim_end_matches('#').trim();
                if !title.is_empty() {
                    entries.push(TocEntry {
                        level: hashes as u8,
                        title: title.to_string(),
                    });
                }
            }
        }
    }

    entries
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extracts_headings_and_ignores_code_fences() {
        let md = r#"
# 主标题
正文
```python
# 这是注释，不应进入目录
def hello():
    pass
```
## 二级标题
### 三级标题 ###
"#;
        let toc = extract_markdown_toc(md);
        assert_eq!(
            toc,
            vec![
                TocEntry {
                    level: 1,
                    title: "主标题".to_string(),
                },
                TocEntry {
                    level: 2,
                    title: "二级标题".to_string(),
                },
                TocEntry {
                    level: 3,
                    title: "三级标题".to_string(),
                },
            ]
        );
    }
}
