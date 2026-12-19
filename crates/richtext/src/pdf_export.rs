//! 纯 Rust 原生 PDF 导出引擎（基于 `cosmic-text` 排版与 `krilla` PDF 生成，零 WebView2 依赖）。

use std::{
    collections::{HashMap, HashSet},
    io::Cursor,
};

use cosmic_text::{Attrs, Buffer, Family, FontSystem, Metrics, Shaping, Style, Weight, Wrap, fontdb};
use image::{ColorType, ImageFormat};
use krilla::{
    Data, Document,
    action::{Action, LinkAction},
    annotation::{Annotation, LinkAnnotation, Target},
    color::rgb,
    geom::{PathBuilder, Point, Rect, Size, Transform},
    image::Image as KrillaImage,
    metadata::Metadata,
    num::NormalizedF32,
    page::PageSettings,
    paint::{Fill, FillRule, LineCap, LineJoin, Stroke},
    surface::Surface,
    text::{Font as KrillaFont, GlyphId, KrillaGlyph},
};

use crate::{
    export::{
        EmbeddedImageAsset, ExportPostInput, TopicExportMeta, TopicExportOptions,
        attrs_has_css_class, collapse_excess_blank_lines, extract_tag_inner_attrs,
        find_next_img_tag, find_paired_tag_block, find_tag_close_angle,
        prepare_cooked_html_for_export, strip_remaining_html_tags,
    },
    html::{decode_basic_entities, extract_attr},
};

// A4 竖版尺寸（单位：pt）
const PAGE_W: f32 = 595.28;
const PAGE_H: f32 = 841.89;
const MARGIN_X: f32 = 44.0;
const MARGIN_TOP: f32 = 46.0;
const MARGIN_BOTTOM: f32 = 46.0;
const CONTENT_W: f32 = PAGE_W - MARGIN_X * 2.0;
const CONTENT_BOTTOM: f32 = PAGE_H - MARGIN_BOTTOM;
const CONTENT_H: f32 = CONTENT_BOTTOM - MARGIN_TOP;
const FOOTER_BASELINE_Y: f32 = PAGE_H - 22.0;
const MAX_PDF_IMAGE_SIDE_PX: u32 = 16_384;

#[inline]
fn color_text() -> rgb::Color {
    rgb::Color::new(0x1F, 0x23, 0x28)
}
#[inline]
fn color_muted() -> rgb::Color {
    rgb::Color::new(0x57, 0x60, 0x6A)
}
#[inline]
fn color_link() -> rgb::Color {
    rgb::Color::new(0x09, 0x69, 0xDA)
}
#[inline]
fn color_surface_subtle() -> rgb::Color {
    rgb::Color::new(0xF6, 0xF8, 0xFA)
}
#[inline]
fn color_code_bg() -> rgb::Color {
    rgb::Color::new(0xF3, 0xF5, 0xF7)
}
#[inline]
fn color_border() -> rgb::Color {
    rgb::Color::new(0xD0, 0xD7, 0xDE)
}
#[inline]
fn color_divider() -> rgb::Color {
    rgb::Color::new(0xE1, 0xE4, 0xE8)
}

/// PDF 导出渲染结果。
#[derive(Debug, Clone)]
pub struct PdfRenderOutput {
    pub bytes: Vec<u8>,
    pub page_count: usize,
    pub embedded_image_count: usize,
}

#[derive(Debug, Clone)]
enum PdfBlock {
    Heading { level: u8, text: String },
    Paragraph { text: String },
    Blockquote { text: String },
    CodeBlock { lang: Option<String>, code: String },
    ListItem { bullet: String, text: String },
    Table { headers: Vec<String>, rows: Vec<Vec<String>> },
    Image { url: String, alt: String },
    Divider,
}

#[derive(Debug, Clone)]
struct GlyphRunSegment {
    font_id: fontdb::ID,
    font_size: f32,
    glyphs: Vec<KrillaGlyph>,
    start_x: f32,
    end_x: f32,
}

#[derive(Debug, Clone)]
struct ShapedLine {
    text: String,
    line_y: f32,
    line_height: f32,
    segments: Vec<GlyphRunSegment>,
}

enum PageDrawOp {
    FillRect {
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        color: rgb::Color,
    },
    StrokeRect {
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        color: rgb::Color,
        width: f32,
    },
    HLine {
        x1: f32,
        x2: f32,
        y: f32,
        color: rgb::Color,
        width: f32,
    },
    TextLine {
        x: f32,
        top_y: f32,
        color: rgb::Color,
        line: ShapedLine,
    },
    Image {
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        image: KrillaImage,
    },
}

struct PageLink {
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    url: String,
    alt: String,
}

#[derive(Default)]
struct BuiltPage {
    ops: Vec<PageDrawOp>,
    links: Vec<PageLink>,
}

struct PdfFontBank {
    font_system: FontSystem,
    sans_family_name: Option<String>,
    mono_family_name: Option<String>,
    font_cache: HashMap<fontdb::ID, Option<KrillaFont>>,
}

impl PdfFontBank {
    fn new() -> Self {
        let font_system = FontSystem::new();
        let sans_candidates = [
            "Microsoft YaHei",
            "Microsoft YaHei UI",
            "PingFang SC",
            "Noto Sans CJK SC",
            "Source Han Sans SC",
            "SimHei",
            "SimSun",
        ];
        let mono_candidates = [
            "Cascadia Mono",
            "Consolas",
            "JetBrains Mono",
            "Fira Code",
            "Courier New",
        ];
        let sans_family_name = find_available_family(&font_system, &sans_candidates);
        let mono_family_name = find_available_family(&font_system, &mono_candidates);
        Self {
            font_system,
            sans_family_name,
            mono_family_name,
            font_cache: HashMap::new(),
        }
    }

    fn get_krilla_font(&mut self, id: fontdb::ID) -> Option<KrillaFont> {
        if let Some(cached) = self.font_cache.get(&id) {
            return cached.clone();
        }
        let built = self
            .font_system
            .db()
            .with_face_data(id, |bytes, index| {
                KrillaFont::new(Data::from(bytes.to_vec()), index)
            })
            .flatten();
        self.font_cache.insert(id, built.clone());
        built
    }

    #[allow(clippy::too_many_arguments)]
    fn shape_text(
        &mut self,
        text: &str,
        font_size: f32,
        line_height: f32,
        max_width: f32,
        mono: bool,
        bold: bool,
        italic: bool,
    ) -> Vec<ShapedLine> {
        if text.is_empty() {
            return Vec::new();
        }
        let Self {
            font_system,
            sans_family_name,
            mono_family_name,
            ..
        } = self;
        let family = if mono {
            mono_family_name
                .as_deref()
                .map_or(Family::Monospace, Family::Name)
        } else {
            sans_family_name
                .as_deref()
                .map_or(Family::SansSerif, Family::Name)
        };
        let attrs = Attrs::new()
            .family(family)
            .weight(if bold { Weight::BOLD } else { Weight::NORMAL })
            .style(if italic { Style::Italic } else { Style::Normal });
        let metrics = Metrics::new(font_size.max(1.0), line_height.max(1.0));
        let mut buffer = Buffer::new(font_system, metrics);
        buffer.set_wrap(Wrap::WordOrGlyph);
        buffer.set_size(Some(max_width.max(12.0)), None);
        buffer.set_text(text, &attrs, Shaping::Advanced, None);
        buffer.shape_until_scroll(font_system, false);

        let mut lines = Vec::new();
        for run in buffer.layout_runs() {
            let line_text = run.text.to_string();
            let mut segments: Vec<GlyphRunSegment> = Vec::new();
            for glyph in run.glyphs {
                let fsize = if glyph.font_size > 0.0 {
                    glyph.font_size
                } else {
                    font_size.max(1.0)
                };
                let range = if glyph.start <= glyph.end
                    && glyph.end <= line_text.len()
                    && line_text.is_char_boundary(glyph.start)
                    && line_text.is_char_boundary(glyph.end)
                {
                    glyph.start..glyph.end
                } else {
                    0..0
                };
                let kg = KrillaGlyph::new(
                    GlyphId::new(glyph.glyph_id as u32),
                    glyph.w / fsize,
                    glyph.x_offset,
                    glyph.y_offset,
                    0.0,
                    range,
                    None,
                );
                let can_merge = segments.last().is_some_and(|last| {
                    last.font_id == glyph.font_id
                        && last.font_size.to_bits() == fsize.to_bits()
                        && (glyph.x - last.end_x).abs() <= 0.25
                });
                if can_merge {
                    if let Some(last) = segments.last_mut() {
                        last.glyphs.push(kg);
                        last.end_x = glyph.x + glyph.w;
                    }
                } else {
                    segments.push(GlyphRunSegment {
                        font_id: glyph.font_id,
                        font_size: fsize,
                        glyphs: vec![kg],
                        start_x: glyph.x,
                        end_x: glyph.x + glyph.w,
                    });
                }
            }
            lines.push(ShapedLine {
                text: line_text,
                line_y: run.line_y - run.line_top,
                line_height: run.line_height.max(line_height),
                segments,
            });
        }
        lines
    }
}

fn find_available_family(font_system: &FontSystem, candidates: &[&str]) -> Option<String> {
    let db = font_system.db();
    for candidate in candidates {
        if db.faces().any(|face| {
            face.families
                .iter()
                .any(|(fam, _)| fam.eq_ignore_ascii_case(candidate))
        }) {
            return Some((*candidate).to_string());
        }
    }
    None
}

struct PdfLayoutCursor {
    pages: Vec<BuiltPage>,
    y: f32,
}

impl PdfLayoutCursor {
    fn new() -> Self {
        Self {
            pages: vec![BuiltPage::default()],
            y: MARGIN_TOP,
        }
    }

    fn current_page_mut(&mut self) -> &mut BuiltPage {
        if self.pages.is_empty() {
            self.pages.push(BuiltPage::default());
        }
        self.pages.last_mut().expect("pages non-empty")
    }

    fn has_content_on_page(&self) -> bool {
        self.y > MARGIN_TOP + 0.5
    }

    fn remaining_height(&self) -> f32 {
        (CONTENT_BOTTOM - self.y).max(0.0)
    }

    fn new_page(&mut self) {
        self.pages.push(BuiltPage::default());
        self.y = MARGIN_TOP;
    }

    fn ensure_space(&mut self, needed_h: f32) {
        if needed_h > self.remaining_height() && self.has_content_on_page() {
            self.new_page();
        }
    }

    fn push_op(&mut self, op: PageDrawOp) {
        self.current_page_mut().ops.push(op);
    }

    fn push_link(&mut self, link: PageLink) {
        self.current_page_mut().links.push(link);
    }

    fn draw_paragraph_lines(
        &mut self,
        lines: Vec<ShapedLine>,
        x: f32,
        color: rgb::Color,
        space_after: f32,
    ) {
        for line in lines {
            self.ensure_space(line.line_height);
            let top_y = self.y;
            let lh = line.line_height;
            self.push_op(PageDrawOp::TextLine {
                x,
                top_y,
                color,
                line,
            });
            self.y += lh;
        }
        self.y += space_after;
    }

    fn draw_blockquote_lines(&mut self, lines: Vec<ShapedLine>) {
        let pad_x = 12.0;
        let pad_y = 5.0;
        for (idx, line) in lines.iter().enumerate() {
            let extra_top = if idx == 0 { pad_y } else { 0.0 };
            let extra_bottom = if idx + 1 == lines.len() { pad_y } else { 0.0 };
            let row_h = line.line_height + extra_top + extra_bottom;
            self.ensure_space(row_h);
            let top_y = self.y;
            self.push_op(PageDrawOp::FillRect {
                x: MARGIN_X,
                y: top_y,
                w: CONTENT_W,
                h: row_h,
                color: color_surface_subtle(),
            });
            self.push_op(PageDrawOp::FillRect {
                x: MARGIN_X,
                y: top_y,
                w: 3.0,
                h: row_h,
                color: color_link(),
            });
            self.push_op(PageDrawOp::TextLine {
                x: MARGIN_X + pad_x,
                top_y: top_y + extra_top,
                color: color_muted(),
                line: line.clone(),
            });
            self.y += row_h;
        }
        self.y += 8.0;
    }

    fn draw_code_block_lines(&mut self, lang_line: Option<ShapedLine>, lines: Vec<ShapedLine>) {
        let pad_x = 10.0;
        let pad_y = 6.0;
        let mut all_lines = Vec::with_capacity(lines.len() + usize::from(lang_line.is_some()));
        let mut is_lang_first = false;
        if let Some(lang) = lang_line {
            all_lines.push(lang);
            is_lang_first = true;
        }
        all_lines.extend(lines);
        if all_lines.is_empty() {
            return;
        }

        let mut start = 0usize;
        while start < all_lines.len() {
            let min_first = all_lines[start].line_height + pad_y * 2.0;
            if min_first > self.remaining_height() && self.has_content_on_page() {
                self.new_page();
            }
            let avail = (self.remaining_height() - pad_y * 2.0).max(all_lines[start].line_height);
            let mut end = start;
            let mut used_h = 0.0f32;
            while end < all_lines.len() {
                let lh = all_lines[end].line_height;
                if end > start && used_h + lh > avail {
                    break;
                }
                used_h += lh;
                end += 1;
            }
            let box_y = self.y;
            let box_h = used_h + pad_y * 2.0;
            self.push_op(PageDrawOp::FillRect {
                x: MARGIN_X,
                y: box_y,
                w: CONTENT_W,
                h: box_h,
                color: color_code_bg(),
            });
            self.push_op(PageDrawOp::StrokeRect {
                x: MARGIN_X,
                y: box_y,
                w: CONTENT_W,
                h: box_h,
                color: color_border(),
                width: 0.6,
            });

            let mut line_y = box_y + pad_y;
            for (offset, line) in all_lines[start..end].iter().enumerate() {
                let color = if start == 0 && offset == 0 && is_lang_first {
                    color_muted()
                } else {
                    color_text()
                };
                let lh = line.line_height;
                self.push_op(PageDrawOp::TextLine {
                    x: MARGIN_X + pad_x,
                    top_y: line_y,
                    color,
                    line: line.clone(),
                });
                line_y += lh;
            }
            self.y = box_y + box_h;
            start = end;
            if start < all_lines.len() {
                self.new_page();
            }
        }
        self.y += 8.0;
    }

    fn draw_table(
        &mut self,
        headers: &[String],
        rows: &[Vec<String>],
        fonts: &mut PdfFontBank,
    ) {
        let col_count = std::iter::once(headers.len())
            .chain(rows.iter().map(Vec::len))
            .max()
            .unwrap_or(0);
        if col_count == 0 {
            return;
        }
        let col_w = CONTENT_W / col_count as f32;
        let cell_pad_x = 6.0;
        let cell_pad_y = 5.0;
        let inner_w = (col_w - cell_pad_x * 2.0).max(16.0);

        let shape_row = |cells: &[String], bold: bool, fonts: &mut PdfFontBank| {
            let shaped_cells: Vec<Vec<ShapedLine>> = (0..col_count)
                .map(|idx| {
                    let txt = cells.get(idx).map(String::as_str).unwrap_or("");
                    if txt.is_empty() {
                        Vec::new()
                    } else {
                        fonts.shape_text(txt, 8.8, 12.6, inner_w, false, bold, false)
                    }
                })
                .collect();
            let max_text_h = shaped_cells
                .iter()
                .map(|lines| lines.iter().map(|l| l.line_height).sum::<f32>())
                .fold(12.6f32, f32::max);
            let row_h = (max_text_h + cell_pad_y * 2.0).min(CONTENT_H - 12.0);
            (shaped_cells, row_h)
        };

        let header_layout = if headers.is_empty() {
            None
        } else {
            Some(shape_row(headers, true, fonts))
        };

        let render_row = |cursor: &mut Self,
                          cells: &[Vec<ShapedLine>],
                          row_h: f32,
                          is_header: bool| {
            let top_y = cursor.y;
            if is_header {
                cursor.push_op(PageDrawOp::FillRect {
                    x: MARGIN_X,
                    y: top_y,
                    w: CONTENT_W,
                    h: row_h,
                    color: color_surface_subtle(),
                });
            }
            for (cidx, lines) in cells.iter().enumerate() {
                let cell_x = MARGIN_X + cidx as f32 * col_w;
                cursor.push_op(PageDrawOp::StrokeRect {
                    x: cell_x,
                    y: top_y,
                    w: col_w,
                    h: row_h,
                    color: color_border(),
                    width: 0.5,
                });
                let mut text_y = top_y + cell_pad_y;
                for line in lines {
                    if text_y + line.line_height > top_y + row_h + 0.5 {
                        break;
                    }
                    let lh = line.line_height;
                    cursor.push_op(PageDrawOp::TextLine {
                        x: cell_x + cell_pad_x,
                        top_y: text_y,
                        color: color_text(),
                        line: line.clone(),
                    });
                    text_y += lh;
                }
            }
            cursor.y += row_h;
        };

        if let Some((ref h_cells, h_height)) = header_layout {
            let first_row_h = rows
                .first()
                .map(|r| shape_row(r, false, fonts).1)
                .unwrap_or(0.0);
            self.ensure_space(h_height + first_row_h);
            render_row(self, h_cells, h_height, true);
        }

        for row in rows {
            let (r_cells, r_height) = shape_row(row, false, fonts);
            if r_height > self.remaining_height() && self.has_content_on_page() {
                self.new_page();
                if let Some((ref h_cells, h_height)) = header_layout {
                    render_row(self, h_cells, h_height, true);
                }
            }
            render_row(self, &r_cells, r_height, false);
        }
        self.y += 8.0;
    }
}

/// 提取 PDF 导出所需的全部可内嵌图片 URL（保持出现顺序并去重，与 `render_topic_pdf` 的查表键完全一致）。
pub fn extract_pdf_embeddable_image_urls(
    posts: &[ExportPostInput],
    base_url: &str,
) -> Vec<String> {
    let mut seen = HashSet::new();
    let mut urls = Vec::new();
    for post in posts {
        for block in extract_pdf_blocks_for_post(post, base_url) {
            if let PdfBlock::Image { url, .. } = block
                && seen.insert(url.clone())
            {
                urls.push(url);
            }
        }
    }
    urls
}

/// 将整个话题渲染为纯 Rust 单文件原生 PDF（无 WebView2）。
pub fn render_topic_pdf(
    meta: &TopicExportMeta,
    posts: &[ExportPostInput],
    opts: &TopicExportOptions,
    embedded_images: &HashMap<String, EmbeddedImageAsset>,
) -> Result<PdfRenderOutput, String> {
    let mut ordered: Vec<&ExportPostInput> = posts.iter().collect();
    ordered.sort_by_key(|p| (p.post_number, p.id));

    let mut fonts = PdfFontBank::new();
    let mut cursor = PdfLayoutCursor::new();
    let mut embedded_used_urls: HashSet<String> = HashSet::new();
    let mut decoded_image_cache: HashMap<String, Option<KrillaImage>> = HashMap::new();

    // 1. 话题标题区
    let title_text = if meta.title.trim().is_empty() {
        format!("话题 #{}", meta.topic_id)
    } else {
        meta.title.trim().to_string()
    };
    let title_lines = fonts.shape_text(&title_text, 18.0, 25.0, CONTENT_W, false, true, false);
    cursor.draw_paragraph_lines(title_lines, MARGIN_X, color_text(), 4.0);

    // 可点击来源 URL
    let topic_url = meta.topic_url();
    let source_label = format!("来源: {topic_url}");
    let source_lines = fonts.shape_text(&source_label, 9.0, 13.5, CONTENT_W, false, false, false);
    if !source_lines.is_empty() {
        let link_top = cursor.y;
        let total_link_h: f32 = source_lines.iter().map(|l| l.line_height).sum();
        cursor.draw_paragraph_lines(source_lines, MARGIN_X, color_link(), 2.0);
        if topic_url.starts_with("http://") || topic_url.starts_with("https://") {
            cursor.push_link(PageLink {
                x: MARGIN_X,
                y: link_top,
                w: CONTENT_W,
                h: total_link_h.max(12.0),
                url: topic_url.clone(),
                alt: source_label,
            });
        }
    }

    // 分类 / 标签 / 导出时间
    let mut meta_parts = Vec::new();
    if let Some(cat) = meta.category_name.as_deref().filter(|s| !s.trim().is_empty()) {
        meta_parts.push(format!("分类: {}", cat.trim()));
    }
    if !meta.tags.is_empty() {
        let tags_str = meta
            .tags
            .iter()
            .filter(|t| !t.trim().is_empty())
            .map(|t| format!("#{}", t.trim()))
            .collect::<Vec<_>>()
            .join(" ");
        if !tags_str.is_empty() {
            meta_parts.push(format!("标签: {tags_str}"));
        }
    }
    if !meta.exported_at_iso.trim().is_empty() {
        meta_parts.push(format!("导出时间: {}", meta.exported_at_iso.trim()));
    }
    if !meta_parts.is_empty() {
        let meta_line = meta_parts.join("  ·  ");
        let lines = fonts.shape_text(&meta_line, 8.8, 13.0, CONTENT_W, false, false, false);
        cursor.draw_paragraph_lines(lines, MARGIN_X, color_muted(), 6.0);
    }

    cursor.push_op(PageDrawOp::HLine {
        x1: MARGIN_X,
        x2: MARGIN_X + CONTENT_W,
        y: cursor.y,
        color: color_divider(),
        width: 1.0,
    });
    cursor.y += 12.0;

    // 2. 逐楼排版
    for (post_idx, post) in ordered.iter().enumerate() {
        if post_idx > 0 {
            cursor.y += 4.0;
        }
        // 楼层头部浅底条
        let display_label = match post
            .display_name
            .as_deref()
            .map(str::trim)
            .filter(|n| !n.is_empty() && !n.eq_ignore_ascii_case(post.username.trim()))
        {
            Some(display) => format!("#{} {} (@{})", post.post_number, display, post.username.trim()),
            None => format!("#{} @{}", post.post_number, post.username.trim()),
        };
        let mut header_meta = Vec::new();
        if let Some(reply_no) = post.reply_to_post_number {
            if let Some(ru) = post
                .reply_to_username
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                header_meta.push(format!("回复 #{reply_no} @{ru}"));
            } else {
                header_meta.push(format!("回复 #{reply_no}"));
            }
        }
        if !post.created_at.trim().is_empty() {
            header_meta.push(post.created_at.trim().to_string());
        }
        if post.like_count > 0 {
            header_meta.push(format!("赞 {}", post.like_count));
        }

        let header_line = if header_meta.is_empty() {
            display_label
        } else {
            format!("{display_label}   ·   {}", header_meta.join(" · "))
        };
        let h_lines =
            fonts.shape_text(&header_line, 9.8, 14.5, CONTENT_W - 16.0, false, true, false);
        let bar_h = h_lines.iter().map(|l| l.line_height).sum::<f32>() + 10.0;
        // 避免楼层条成为页尾孤行
        cursor.ensure_space(bar_h + 26.0);
        let bar_y = cursor.y;
        cursor.push_op(PageDrawOp::FillRect {
            x: MARGIN_X,
            y: bar_y,
            w: CONTENT_W,
            h: bar_h,
            color: color_surface_subtle(),
        });
        cursor.push_op(PageDrawOp::StrokeRect {
            x: MARGIN_X,
            y: bar_y,
            w: CONTENT_W,
            h: bar_h,
            color: color_divider(),
            width: 0.6,
        });
        let mut text_y = bar_y + 5.0;
        for line in h_lines {
            let lh = line.line_height;
            cursor.push_op(PageDrawOp::TextLine {
                x: MARGIN_X + 8.0,
                top_y: text_y,
                color: color_text(),
                line,
            });
            text_y += lh;
        }
        cursor.y = bar_y + bar_h + 8.0;

        let blocks = extract_pdf_blocks_for_post(post, &meta.site_base_url);
        for block in blocks {
            match block {
                PdfBlock::Heading { level, text } => {
                    let (size, lh, top_gap) = match level {
                        1 => (14.5, 20.5, 6.0),
                        2 => (13.0, 18.5, 5.0),
                        3 => (11.5, 16.5, 4.0),
                        _ => (10.5, 15.2, 3.0),
                    };
                    if cursor.has_content_on_page() {
                        cursor.y += top_gap;
                    }
                    let lines = fonts.shape_text(&text, size, lh, CONTENT_W, false, true, false);
                    cursor.ensure_space(lines.first().map(|l| l.line_height).unwrap_or(lh) + 12.0);
                    cursor.draw_paragraph_lines(lines, MARGIN_X, color_text(), 4.0);
                }
                PdfBlock::Paragraph { text } => {
                    let lines = fonts.shape_text(&text, 10.0, 15.2, CONTENT_W, false, false, false);
                    cursor.draw_paragraph_lines(lines, MARGIN_X, color_text(), 6.0);
                }
                PdfBlock::Blockquote { text } => {
                    let lines =
                        fonts.shape_text(&text, 9.5, 14.2, CONTENT_W - 22.0, false, false, false);
                    cursor.draw_blockquote_lines(lines);
                }
                PdfBlock::CodeBlock { lang, code } => {
                    let lang_line = lang
                        .filter(|s| !s.trim().is_empty())
                        .and_then(|s| {
                            fonts
                                .shape_text(
                                    &format!("[{}]", s.trim()),
                                    7.8,
                                    11.0,
                                    CONTENT_W - 20.0,
                                    true,
                                    true,
                                    false,
                                )
                                .into_iter()
                                .next()
                        });
                    let mut code_lines = Vec::new();
                    for raw_line in code.replace("\r\n", "\n").replace('\r', "\n").split('\n') {
                        if raw_line.is_empty() {
                            code_lines.push(ShapedLine {
                                text: String::new(),
                                line_y: 9.0,
                                line_height: 12.2,
                                segments: Vec::new(),
                            });
                        } else {
                            code_lines.extend(fonts.shape_text(
                                raw_line,
                                8.5,
                                12.2,
                                CONTENT_W - 20.0,
                                true,
                                false,
                                false,
                            ));
                        }
                    }
                    cursor.draw_code_block_lines(lang_line, code_lines);
                }
                PdfBlock::ListItem { bullet, text } => {
                    let bullet_lines =
                        fonts.shape_text(&bullet, 9.8, 14.8, 22.0, false, true, false);
                    let body_x = MARGIN_X + 18.0;
                    let body_lines =
                        fonts.shape_text(&text, 9.8, 14.8, CONTENT_W - 18.0, false, false, false);
                    if let Some(first_body) = body_lines.first() {
                        cursor.ensure_space(first_body.line_height);
                        let top_y = cursor.y;
                        if let Some(bl) = bullet_lines.into_iter().next() {
                            cursor.push_op(PageDrawOp::TextLine {
                                x: MARGIN_X + 2.0,
                                top_y,
                                color: color_muted(),
                                line: bl,
                            });
                        }
                    }
                    cursor.draw_paragraph_lines(body_lines, body_x, color_text(), 3.0);
                }
                PdfBlock::Table { headers, rows } => {
                    cursor.draw_table(&headers, &rows, &mut fonts);
                }
                PdfBlock::Image { url, alt } => {
                    let rendered_img = if opts.pdf_embed_images {
                        if let Some(cached) = decoded_image_cache.get(&url) {
                            cached.clone()
                        } else {
                            let built = embedded_images.get(&url).and_then(decode_pdf_image);
                            decoded_image_cache.insert(url.clone(), built.clone());
                            built
                        }
                    } else {
                        None
                    };

                    if let Some(img) = rendered_img {
                        let (px_w, px_h) = img.size();
                        if px_w > 0 && px_h > 0 {
                            let natural_w = px_w as f32 * 0.75;
                            let natural_h = px_h as f32 * 0.75;
                            let mut scale = (CONTENT_W / natural_w).min(1.0);
                            let mut draw_w = natural_w * scale;
                            let mut draw_h = natural_h * scale;

                            let max_single_page_h = (CONTENT_H - 28.0).max(80.0);
                            if draw_h > cursor.remaining_height() && cursor.has_content_on_page() {
                                cursor.new_page();
                            }
                            if draw_h > max_single_page_h {
                                scale *= max_single_page_h / draw_h;
                                draw_w = (natural_w * scale).max(1.0);
                                draw_h = (natural_h * scale).max(1.0);
                            }

                            let draw_x = MARGIN_X + ((CONTENT_W - draw_w) * 0.5).max(0.0);
                            let draw_y = cursor.y + 2.0;
                            cursor.push_op(PageDrawOp::Image {
                                x: draw_x,
                                y: draw_y,
                                w: draw_w,
                                h: draw_h,
                                image: img,
                            });
                            embedded_used_urls.insert(url);
                            cursor.y = draw_y + draw_h + 6.0;
                            continue;
                        }
                    }

                    let placeholder = if alt.trim().is_empty() {
                        format!("[图片: {url}]")
                    } else {
                        format!("[图片: {} ({url})]", alt.trim())
                    };
                    let lines =
                        fonts.shape_text(&placeholder, 8.6, 12.8, CONTENT_W, false, false, true);
                    cursor.draw_paragraph_lines(lines, MARGIN_X, color_muted(), 5.0);
                }
                PdfBlock::Divider => {
                    cursor.ensure_space(12.0);
                    cursor.push_op(PageDrawOp::HLine {
                        x1: MARGIN_X,
                        x2: MARGIN_X + CONTENT_W,
                        y: cursor.y + 4.0,
                        color: color_divider(),
                        width: 0.7,
                    });
                    cursor.y += 10.0;
                }
            }
        }
    }

    // 3. 回放页面绘制指令到 krilla Document
    let mut doc = Document::new();
    let mut metadata = Metadata::new()
        .title(title_text)
        .creator("Linux.do Desktop".to_string());
    if let Some(author) = meta.author_username.as_deref().filter(|s| !s.trim().is_empty()) {
        metadata = metadata.authors(vec![author.trim().to_string()]);
    }
    if !meta.tags.is_empty() {
        metadata = metadata.keywords(meta.tags.clone());
    }
    doc.set_metadata(metadata);

    let total_pages = cursor.pages.len().max(1);
    let page_settings =
        PageSettings::from_wh(PAGE_W, PAGE_H).ok_or_else(|| "无效的 PDF 页面尺寸".to_string())?;

    for (page_idx, built_page) in cursor.pages.into_iter().enumerate() {
        let mut page = doc.start_page_with(page_settings.clone());
        let mut surface = page.surface();

        for op in built_page.ops {
            replay_draw_op(&mut surface, op, &mut fonts);
        }

        // 页脚页码
        let footer_text = format!("第 {} / {} 页", page_idx + 1, total_pages);
        let footer_lines = fonts.shape_text(&footer_text, 8.2, 11.0, CONTENT_W, false, false, false);
        if let Some(footer_line) = footer_lines.into_iter().next() {
            let line_w = footer_line
                .segments
                .last()
                .map(|seg| seg.end_x)
                .unwrap_or(48.0);
            let fx = PAGE_W - MARGIN_X - line_w;
            draw_shaped_line(
                &mut surface,
                fx,
                FOOTER_BASELINE_Y - footer_line.line_y,
                color_muted(),
                &footer_line,
                &mut fonts,
            );
        }

        surface.finish();

        for link in built_page.links {
            if let Some(rect) = Rect::from_xywh(link.x, link.y, link.w, link.h) {
                let target = Target::Action(Action::Link(LinkAction::new(link.url)));
                let annot = Annotation::new_link(LinkAnnotation::new(rect, target), Some(link.alt));
                page.add_annotation(annot);
            }
        }

        page.finish();
    }

    let bytes = doc
        .finish()
        .map_err(|err| format!("生成 PDF 文件失败: {err:?}"))?;

    Ok(PdfRenderOutput {
        bytes,
        page_count: total_pages,
        embedded_image_count: embedded_used_urls.len(),
    })
}

fn replay_draw_op(surface: &mut Surface<'_>, op: PageDrawOp, fonts: &mut PdfFontBank) {
    match op {
        PageDrawOp::FillRect { x, y, w, h, color } => {
            if w <= 0.0 || h <= 0.0 {
                return;
            }
            if let Some(rect) = Rect::from_xywh(x, y, w, h) {
                let mut pb = PathBuilder::new();
                pb.push_rect(rect);
                if let Some(path) = pb.finish() {
                    surface.set_stroke(None);
                    surface.set_fill(Some(Fill {
                        paint: color.into(),
                        opacity: NormalizedF32::ONE,
                        rule: FillRule::NonZero,
                    }));
                    surface.draw_path(&path);
                }
            }
        }
        PageDrawOp::StrokeRect {
            x,
            y,
            w,
            h,
            color,
            width,
        } => {
            if w <= 0.0 || h <= 0.0 || width <= 0.0 {
                return;
            }
            if let Some(rect) = Rect::from_xywh(x, y, w, h) {
                let mut pb = PathBuilder::new();
                pb.push_rect(rect);
                if let Some(path) = pb.finish() {
                    surface.set_fill(None);
                    surface.set_stroke(Some(Stroke {
                        paint: color.into(),
                        width,
                        miter_limit: 10.0,
                        line_cap: LineCap::Butt,
                        line_join: LineJoin::Miter,
                        opacity: NormalizedF32::ONE,
                        dash: None,
                    }));
                    surface.draw_path(&path);
                }
            }
        }
        PageDrawOp::HLine {
            x1,
            x2,
            y,
            color,
            width,
        } => {
            if (x2 - x1).abs() <= 0.01 || width <= 0.0 {
                return;
            }
            let mut pb = PathBuilder::new();
            pb.move_to(x1, y);
            pb.line_to(x2, y);
            if let Some(path) = pb.finish() {
                surface.set_fill(None);
                surface.set_stroke(Some(Stroke {
                    paint: color.into(),
                    width,
                    miter_limit: 10.0,
                    line_cap: LineCap::Butt,
                    line_join: LineJoin::Miter,
                    opacity: NormalizedF32::ONE,
                    dash: None,
                }));
                surface.draw_path(&path);
            }
        }
        PageDrawOp::TextLine {
            x,
            top_y,
            color,
            line,
        } => {
            draw_shaped_line(surface, x, top_y, color, &line, fonts);
        }
        PageDrawOp::Image { x, y, w, h, image } => {
            if let Some(size) = Size::from_wh(w, h) {
                surface.push_transform(&Transform::from_translate(x, y));
                surface.draw_image(image, size);
                surface.pop();
            }
        }
    }
}

fn draw_shaped_line(
    surface: &mut Surface<'_>,
    x: f32,
    top_y: f32,
    color: rgb::Color,
    line: &ShapedLine,
    fonts: &mut PdfFontBank,
) {
    if line.segments.is_empty() {
        return;
    }
    let baseline_y = top_y + line.line_y;
    surface.set_stroke(None);
    surface.set_fill(Some(Fill {
        paint: color.into(),
        opacity: NormalizedF32::ONE,
        rule: FillRule::NonZero,
    }));
    for seg in &line.segments {
        if let Some(font) = fonts.get_krilla_font(seg.font_id) {
            surface.draw_glyphs(
                Point::from_xy(x + seg.start_x, baseline_y),
                &seg.glyphs,
                font,
                &line.text,
                seg.font_size,
                false,
            );
        }
    }
}

/// 将已校验的图片字节安全转换为 `krilla::image::Image`。
/// 先用 `image::load_from_memory` 预检解码与尺寸，防止损坏字节导致 `document.finish()` 失败。
fn decode_pdf_image(asset: &EmbeddedImageAsset) -> Option<KrillaImage> {
    let decoded = image::load_from_memory(&asset.bytes).ok()?;
    let w = decoded.width();
    let h = decoded.height();
    if w == 0 || h == 0 || w > MAX_PDF_IMAGE_SIDE_PX || h > MAX_PDF_IMAGE_SIDE_PX {
        return None;
    }

    // 优先直嵌 JPEG 或 8-bit PNG，减少重复编码与体积膨胀
    let mime = asset.mime.to_ascii_lowercase();
    if mime == "image/jpeg"
        && let Ok(img) = KrillaImage::from_jpeg(Data::from(asset.bytes.clone()), true)
    {
        return Some(img);
    }
    if mime == "image/png"
        && matches!(
            decoded.color(),
            ColorType::L8 | ColorType::La8 | ColorType::Rgb8 | ColorType::Rgba8
        )
        && let Ok(img) = KrillaImage::from_png(Data::from(asset.bytes.clone()), true)
    {
        return Some(img);
    }

    // 其余格式（WebP / GIF / BMP / 16-bit PNG 等）统一重编码为标准 8-bit PNG 后嵌入
    let mut png_bytes = Vec::new();
    decoded
        .to_rgba8()
        .write_to(&mut Cursor::new(&mut png_bytes), ImageFormat::Png)
        .ok()?;
    KrillaImage::from_png(Data::from(png_bytes), true).ok()
}

fn extract_pdf_blocks_for_post(post: &ExportPostInput, base_url: &str) -> Vec<PdfBlock> {
    let mut blocks = Vec::new();
    if !post.cooked.trim().is_empty() {
        let prepared = prepare_cooked_html_for_export(&post.cooked, base_url);
        parse_html_blocks(&prepared, &mut blocks);
    }
    if blocks.is_empty()
        && let Some(raw) = post.raw.as_deref().map(str::trim).filter(|s| !s.is_empty())
    {
        for para in raw.split("\n\n") {
            let trimmed = para.trim();
            if !trimmed.is_empty() {
                blocks.push(PdfBlock::Paragraph {
                    text: trimmed.to_string(),
                });
            }
        }
    }
    blocks
}

fn parse_html_blocks(html: &str, out: &mut Vec<PdfBlock>) {
    let lower = html.to_ascii_lowercase();
    let bytes = lower.as_bytes();
    let mut cursor = 0usize;
    let mut loose_buf = String::new();

    let flush_loose = |buf: &mut String, out: &mut Vec<PdfBlock>| {
        let raw = std::mem::take(buf);
        emit_inline_html_as_blocks(&raw, out);
    };

    while cursor < bytes.len() {
        let Some(rel) = lower[cursor..].find('<') else {
            loose_buf.push_str(&html[cursor..]);
            break;
        };
        let start = cursor + rel;
        loose_buf.push_str(&html[cursor..start]);

        if bytes[start..].starts_with(b"</") || bytes[start..].starts_with(b"<!") {
            let Some(end_rel) = find_tag_close_angle(&lower[start..]) else {
                break;
            };
            cursor = start + end_rel + 1;
            continue;
        }

        let name_start = start + 1;
        let mut name_end = name_start;
        while name_end < bytes.len()
            && (bytes[name_end].is_ascii_alphanumeric() || bytes[name_end] == b'-')
        {
            name_end += 1;
        }
        if name_end == name_start {
            loose_buf.push('<');
            cursor = start + 1;
            continue;
        }
        let tag = &lower[name_start..name_end];

        match tag {
            "h1" | "h2" | "h3" | "h4" | "h5" | "h6" => {
                if let Some((s, inner_s, inner_e, e)) = find_paired_tag_block(html, tag, start)
                    && s == start
                {
                    flush_loose(&mut loose_buf, out);
                    let level = tag.as_bytes()[1].saturating_sub(b'0').clamp(1, 6);
                    let text = clean_inline_html_text(&html[inner_s..inner_e]);
                    if !text.is_empty() {
                        out.push(PdfBlock::Heading { level, text });
                    }
                    cursor = e;
                    continue;
                }
            }
            "pre" => {
                if let Some((s, inner_s, inner_e, e)) = find_paired_tag_block(html, "pre", start)
                    && s == start
                {
                    flush_loose(&mut loose_buf, out);
                    let pre_attrs = extract_tag_inner_attrs(&html[s..inner_s]);
                    let inner = &html[inner_s..inner_e];
                    let (lang, code_html) =
                        if let Some((cs, ci_s, ci_e, _)) = find_paired_tag_block(inner, "code", 0) {
                            let c_attrs = extract_tag_inner_attrs(&inner[cs..ci_s]);
                            (
                                extract_simple_code_lang(c_attrs)
                                    .or_else(|| extract_simple_code_lang(pre_attrs)),
                                &inner[ci_s..ci_e],
                            )
                        } else {
                            (extract_simple_code_lang(pre_attrs), inner)
                        };
                    let code = decode_basic_entities(&strip_remaining_html_tags(code_html))
                        .trim_end_matches('\n')
                        .to_string();
                    if !code.is_empty() {
                        out.push(PdfBlock::CodeBlock { lang, code });
                    }
                    cursor = e;
                    continue;
                }
            }
            "blockquote" => {
                if let Some((s, inner_s, inner_e, e)) =
                    find_paired_tag_block(html, "blockquote", start)
                    && s == start
                {
                    flush_loose(&mut loose_buf, out);
                    let text = extract_blockquote_text(&html[inner_s..inner_e]);
                    if !text.is_empty() {
                        out.push(PdfBlock::Blockquote { text });
                    }
                    cursor = e;
                    continue;
                }
            }
            "aside" => {
                if let Some((s, inner_s, inner_e, e)) = find_paired_tag_block(html, "aside", start)
                    && s == start
                {
                    flush_loose(&mut loose_buf, out);
                    let attrs = extract_tag_inner_attrs(&html[s..inner_s]);
                    let inner = &html[inner_s..inner_e];
                    if attrs_has_css_class(attrs, "quote") {
                        let text = extract_blockquote_text(inner);
                        if !text.is_empty() {
                            out.push(PdfBlock::Blockquote { text });
                        }
                    } else {
                        parse_html_blocks(inner, out);
                    }
                    cursor = e;
                    continue;
                }
            }
            "table" => {
                if let Some((s, inner_s, inner_e, e)) = find_paired_tag_block(html, "table", start)
                    && s == start
                {
                    flush_loose(&mut loose_buf, out);
                    if let Some((headers, rows)) = parse_html_table(&html[inner_s..inner_e]) {
                        out.push(PdfBlock::Table { headers, rows });
                    }
                    cursor = e;
                    continue;
                }
            }
            "ul" | "ol" => {
                if let Some((s, inner_s, inner_e, e)) = find_paired_tag_block(html, tag, start)
                    && s == start
                {
                    flush_loose(&mut loose_buf, out);
                    parse_html_list(&html[inner_s..inner_e], tag == "ol", out);
                    cursor = e;
                    continue;
                }
            }
            "hr" => {
                if let Some(end_rel) = find_tag_close_angle(&lower[start..]) {
                    flush_loose(&mut loose_buf, out);
                    out.push(PdfBlock::Divider);
                    cursor = start + end_rel + 1;
                    continue;
                }
            }
            "p" => {
                if let Some((s, inner_s, inner_e, e)) = find_paired_tag_block(html, "p", start)
                    && s == start
                {
                    flush_loose(&mut loose_buf, out);
                    emit_inline_html_as_blocks(&html[inner_s..inner_e], out);
                    cursor = e;
                    continue;
                }
            }
            "details" | "div" | "section" | "article" | "figure" => {
                if let Some((s, inner_s, inner_e, e)) = find_paired_tag_block(html, tag, start)
                    && s == start
                {
                    flush_loose(&mut loose_buf, out);
                    let attrs = extract_tag_inner_attrs(&html[s..inner_s]);
                    let inner = &html[inner_s..inner_e];
                    if tag == "div" && attrs_has_css_class(attrs, "lightbox-wrapper") {
                        extract_lightbox_images(inner, out);
                    } else {
                        parse_html_blocks(inner, out);
                    }
                    cursor = e;
                    continue;
                }
            }
            "summary" => {
                if let Some((s, inner_s, inner_e, e)) = find_paired_tag_block(html, "summary", start)
                    && s == start
                {
                    flush_loose(&mut loose_buf, out);
                    let text = clean_inline_html_text(&html[inner_s..inner_e]);
                    if !text.is_empty() {
                        out.push(PdfBlock::Heading {
                            level: 4,
                            text: format!("▸ {text}"),
                        });
                    }
                    cursor = e;
                    continue;
                }
            }
            "img" => {
                if let Some(end_rel) = find_tag_close_angle(&lower[start..]) {
                    let end = start + end_rel + 1;
                    let attrs = extract_tag_inner_attrs(&html[start..end]);
                    if attrs_has_css_class(attrs, "emoji") {
                        if let Some(alt) = extract_attr(attrs, "alt") {
                            loose_buf.push_str(&alt);
                        }
                    } else if let Some(raw_src) = extract_attr(attrs, "src") {
                        let url = decode_basic_entities(raw_src.trim());
                        let alt = extract_attr(attrs, "alt")
                            .map(|s| decode_basic_entities(s.trim()))
                            .unwrap_or_default();
                        if url.starts_with("http://") || url.starts_with("https://") {
                            flush_loose(&mut loose_buf, out);
                            out.push(PdfBlock::Image { url, alt });
                        }
                    }
                    cursor = end;
                    continue;
                }
            }
            _ => {}
        }

        // 未命中特定块级标签：作为行内内容累积
        let Some(end_rel) = find_tag_close_angle(&lower[start..]) else {
            break;
        };
        let end = start + end_rel + 1;
        loose_buf.push_str(&html[start..end]);
        cursor = end;
    }

    flush_loose(&mut loose_buf, out);
}

fn extract_lightbox_images(inner: &str, out: &mut Vec<PdfBlock>) {
    let mut a_cursor = 0usize;
    let mut found_any = false;
    while let Some((s, i_s, i_e, e)) = find_paired_tag_block(inner, "a", a_cursor) {
        let a_attrs = extract_tag_inner_attrs(&inner[s..i_s]);
        if attrs_has_css_class(a_attrs, "lightbox")
            && let Some(raw_href) = extract_attr(a_attrs, "href")
        {
            let href = decode_basic_entities(raw_href.trim());
            let inner_img_html = &inner[i_s..i_e];
            let inner_lower = inner_img_html.to_ascii_lowercase();
            let alt = find_next_img_tag(&inner_lower, 0)
                .and_then(|(is, ie)| extract_attr(extract_tag_inner_attrs(&inner_img_html[is..ie]), "alt"))
                .map(|s| decode_basic_entities(s.trim()))
                .unwrap_or_default();
            if href.starts_with("http://") || href.starts_with("https://") {
                out.push(PdfBlock::Image { url: href, alt });
                found_any = true;
            }
        }
        a_cursor = e;
    }
    if !found_any {
        parse_html_blocks(inner, out);
    }
}

fn emit_inline_html_as_blocks(fragment: &str, out: &mut Vec<PdfBlock>) {
    let lower = fragment.to_ascii_lowercase();
    let mut cursor = 0usize;
    let mut text_chunk = String::new();

    let flush_text = |chunk: &mut String, out: &mut Vec<PdfBlock>| {
        let cleaned = clean_inline_html_text(chunk);
        chunk.clear();
        if !cleaned.is_empty() {
            out.push(PdfBlock::Paragraph { text: cleaned });
        }
    };

    while let Some((img_s, img_e)) = find_next_img_tag(&lower, cursor) {
        text_chunk.push_str(&fragment[cursor..img_s]);
        let img_attrs = extract_tag_inner_attrs(&fragment[img_s..img_e]);
        if attrs_has_css_class(img_attrs, "emoji") {
            let alt = extract_attr(img_attrs, "alt").unwrap_or_default();
            text_chunk.push_str(&alt);
        } else if let Some(raw_src) = extract_attr(img_attrs, "src") {
            let url = decode_basic_entities(raw_src.trim());
            let alt = extract_attr(img_attrs, "alt")
                .map(|s| decode_basic_entities(s.trim()))
                .unwrap_or_default();
            if url.starts_with("http://") || url.starts_with("https://") {
                flush_text(&mut text_chunk, out);
                out.push(PdfBlock::Image { url, alt });
            }
        }
        cursor = img_e;
    }
    text_chunk.push_str(&fragment[cursor..]);
    flush_text(&mut text_chunk, out);
}

fn parse_html_list(inner: &str, ordered: bool, out: &mut Vec<PdfBlock>) {
    let mut cursor = 0usize;
    let mut idx = 1usize;
    while let Some((_s, i_s, i_e, e)) = find_paired_tag_block(inner, "li", cursor) {
        let text = clean_inline_html_text(&inner[i_s..i_e]);
        if !text.is_empty() {
            let bullet = if ordered {
                format!("{idx}.")
            } else {
                "•".to_string()
            };
            out.push(PdfBlock::ListItem { bullet, text });
            idx += 1;
        }
        cursor = e;
    }
}

fn parse_html_table(inner: &str) -> Option<(Vec<String>, Vec<Vec<String>>)> {
    let mut headers = Vec::new();
    let mut rows = Vec::new();
    let mut cursor = 0usize;
    while let Some((_s, tr_s, tr_e, e)) = find_paired_tag_block(inner, "tr", cursor) {
        let tr_inner = &inner[tr_s..tr_e];
        let mut th_cells = Vec::new();
        let mut td_cells = Vec::new();

        let mut c = 0usize;
        while let Some((_cs, is, ie, ce)) = find_paired_tag_block(tr_inner, "th", c) {
            th_cells.push(clean_inline_html_text(&tr_inner[is..ie]));
            c = ce;
        }
        let mut c = 0usize;
        while let Some((_cs, is, ie, ce)) = find_paired_tag_block(tr_inner, "td", c) {
            td_cells.push(clean_inline_html_text(&tr_inner[is..ie]));
            c = ce;
        }

        if !th_cells.is_empty() && headers.is_empty() {
            headers = th_cells;
        } else if !td_cells.is_empty() {
            rows.push(td_cells);
        } else if !th_cells.is_empty() {
            rows.push(th_cells);
        }
        cursor = e;
    }
    if headers.is_empty() && rows.is_empty() {
        None
    } else {
        Some((headers, rows))
    }
}

fn extract_blockquote_text(inner: &str) -> String {
    let mut replaced = inner.replace("</p>", "\n").replace("</P>", "\n");
    replaced = replace_br_with_newline(&replaced);
    clean_inline_html_text(&replaced)
}

fn clean_inline_html_text(input: &str) -> String {
    let with_links = expand_anchors_for_pdf(input);
    let with_br = replace_br_with_newline(&with_links);
    let stripped = strip_remaining_html_tags(&with_br);
    let decoded = decode_basic_entities(&stripped);
    let collapsed = collapse_excess_blank_lines(&decoded);
    collapsed
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect::<Vec<_>>()
        .join("\n")
}

fn expand_anchors_for_pdf(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut cursor = 0usize;
    while let Some((s, i_s, i_e, e)) = find_paired_tag_block(input, "a", cursor) {
        out.push_str(&input[cursor..s]);
        let attrs = extract_tag_inner_attrs(&input[s..i_s]);
        let inner_html = &input[i_s..i_e];
        let label = decode_basic_entities(&strip_remaining_html_tags(inner_html))
            .trim()
            .to_string();
        if let Some(raw_href) = extract_attr(attrs, "href") {
            let href = decode_basic_entities(raw_href.trim());
            if label.is_empty() {
                out.push_str(&href);
            } else if (href.starts_with("http://") || href.starts_with("https://"))
                && !label.contains(&href)
                && !attrs_has_css_class(attrs, "lightbox")
            {
                out.push_str(&format!("{label} ({href})"));
            } else {
                out.push_str(&label);
            }
        } else {
            out.push_str(&label);
        }
        cursor = e;
    }
    out.push_str(&input[cursor..]);
    out
}

fn replace_br_with_newline(input: &str) -> String {
    let lower = input.to_ascii_lowercase();
    let mut out = String::with_capacity(input.len());
    let mut cursor = 0usize;
    while let Some(rel) = lower[cursor..].find("<br") {
        let start = cursor + rel;
        let next = lower.as_bytes().get(start + 3).copied();
        if matches!(next, Some(b' ' | b'\t' | b'/' | b'>'))
            && let Some(end_rel) = find_tag_close_angle(&lower[start..])
        {
            out.push_str(&input[cursor..start]);
            out.push('\n');
            cursor = start + end_rel + 1;
            continue;
        }
        out.push_str(&input[cursor..start + 3]);
        cursor = start + 3;
    }
    out.push_str(&input[cursor..]);
    out
}

fn extract_simple_code_lang(attrs: &str) -> Option<String> {
    let classes = extract_attr(attrs, "class")?;
    for cls in classes.split_ascii_whitespace() {
        if let Some(lang) = cls
            .strip_prefix("lang-")
            .or_else(|| cls.strip_prefix("language-"))
            && !lang.is_empty()
        {
            return Some(lang.to_string());
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::RgbaImage;

    fn make_sample_png() -> Vec<u8> {
        let mut img = RgbaImage::new(32, 24);
        for (x, y, pixel) in img.enumerate_pixels_mut() {
            *pixel = image::Rgba([(x * 7) as u8, (y * 10) as u8, 200, 255]);
        }
        let mut bytes = Vec::new();
        img.write_to(&mut Cursor::new(&mut bytes), ImageFormat::Png)
            .unwrap();
        bytes
    }

    #[test]
    fn render_topic_pdf_generates_valid_pdf_with_cjk_code_table_and_embedded_image() {
        let meta = TopicExportMeta {
            topic_id: 3392369,
            title: "纯 Rust PDF 导出测试（中文混排）".into(),
            slug: "pdf-export-test".into(),
            site_base_url: "https://linux.do".into(),
            category_name: Some("开发调优".into()),
            tags: vec!["rust".into(), "pdf".into()],
            author_username: Some("alice".into()),
            created_at: "2026-12-20 01:00".into(),
            exported_at_iso: "2026-12-20 01:15".into(),
        };
        let posts = vec![
            ExportPostInput {
                id: 1,
                post_number: 1,
                username: "alice".into(),
                display_name: Some("Alice".into()),
                created_at: "2026-12-20 01:00".into(),
                like_count: 5,
                cooked: r#"
<h2>章节标题</h2>
<p>这是一段包含 <strong>中文</strong>、English 和 <a href="/t/demo/1">站内链接</a> 的正文。</p>
<blockquote><p>引用一段重要说明。</p></blockquote>
<ul><li>第一项</li><li>第二项</li></ul>
<pre><code class="lang-rust">fn main() {
    println!("hello pdf");
}</code></pre>
<table><thead><tr><th>配置项</th><th>参考价</th></tr></thead><tbody><tr><td>CPU</td><td>258 元</td></tr><tr><td>显卡</td><td>200 元</td></tr></tbody></table>
<p><img src="https://cdn3.ldstatic.com/original/demo.png" alt="测试配图"></p>
"#
                .into(),
                ..Default::default()
            },
            ExportPostInput {
                id: 2,
                post_number: 2,
                username: "bob".into(),
                reply_to_post_number: Some(1),
                reply_to_username: Some("alice".into()),
                created_at: "2026-12-20 01:05".into(),
                cooked: "<p>二楼回复验证多楼层导出。</p>".into(),
                ..Default::default()
            },
        ];

        let mut assets = HashMap::new();
        assets.insert(
            "https://cdn3.ldstatic.com/original/demo.png".to_string(),
            EmbeddedImageAsset {
                mime: "image/png".into(),
                bytes: make_sample_png(),
            },
        );
        let opts = TopicExportOptions {
            pdf_embed_images: true,
            ..Default::default()
        };

        let out = render_topic_pdf(&meta, &posts, &opts, &assets).expect("PDF 应成功生成");
        assert!(out.bytes.starts_with(b"%PDF-"), "PDF 文件头异常");
        assert!(out.bytes.len() > 1024, "PDF 文件过小: {}", out.bytes.len());
        assert!(out.page_count >= 1);
        assert_eq!(out.embedded_image_count, 1);
    }

    #[test]
    fn render_topic_pdf_paginates_long_content_and_handles_missing_or_corrupt_images() {
        let meta = TopicExportMeta {
            topic_id: 42,
            title: "分页与损坏图片容错测试".into(),
            slug: "paginate-test".into(),
            site_base_url: "https://linux.do".into(),
            ..Default::default()
        };
        let mut long_html = String::new();
        for i in 0..90 {
            long_html.push_str(&format!(
                "<p>第 {i} 段：这是一段用于验证纯 Rust PDF 自动分页的长文本内容，确保跨页不丢失、不截断。</p>\n"
            ));
        }
        long_html.push_str(
            r#"<p><img src="https://cdn3.ldstatic.com/missing.png" alt="缺失图"></p>"#,
        );
        long_html.push_str(
            r#"<p><img src="https://cdn3.ldstatic.com/corrupt.png" alt="损坏图"></p>"#,
        );

        let posts = vec![ExportPostInput {
            id: 1,
            post_number: 1,
            username: "tester".into(),
            cooked: long_html,
            ..Default::default()
        }];
        let mut assets = HashMap::new();
        assets.insert(
            "https://cdn3.ldstatic.com/corrupt.png".to_string(),
            EmbeddedImageAsset {
                mime: "image/png".into(),
                bytes: b"not a valid png payload".to_vec(),
            },
        );
        let out = render_topic_pdf(
            &meta,
            &posts,
            &TopicExportOptions::default(),
            &assets,
        )
        .expect("缺失与损坏图片不应导致导出失败");
        assert!(out.bytes.starts_with(b"%PDF-"));
        assert!(out.page_count >= 2, "长内容应自动分页，实际 {} 页", out.page_count);
        assert_eq!(out.embedded_image_count, 0);
    }
}
