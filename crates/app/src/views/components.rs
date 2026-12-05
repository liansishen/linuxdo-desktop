//! 公共桌面 UI 原语：真圆形头像、站点 Favicon、板块图标映射与紧凑数字缩写。

use std::{
    sync::{Arc, OnceLock},
    time::Duration,
};

use gpui_kit::{
    Animation, AnimationExt as _, AnyElement, AnyView, App, ElementId, FontWeight, Hsla, Image,
    ImageFormat, IntoElement, ObjectFit, Overflow, ParentElement as _, Pixels, SharedString,
    StyleRefinement, Styled, StyledImage as _, Window,
    assets::IconName as LucideIcon,
    component::{
        Icon, IconName, StyledExt as _,
        text::{TextView, TextViewStyle},
        tooltip::Tooltip,
    },
    div, img, percentage, px, rgb,
};
use linuxdo_core::ForumSite;
use linuxdo_discourse::SiteCategory;

use crate::theme::ClaudePalette;

/// 返回内置站点 Favicon 缓存句柄（零运行时网络请求）。
pub(crate) fn site_favicon_image(site: ForumSite) -> Arc<Image> {
    static LINUXDO_FAVICON: OnceLock<Arc<Image>> = OnceLock::new();
    static IDCFLARE_FAVICON: OnceLock<Arc<Image>> = OnceLock::new();
    match site {
        ForumSite::LinuxDo => LINUXDO_FAVICON.get_or_init(|| {
            Arc::new(Image::from_bytes(
                ImageFormat::Png,
                include_bytes!("../../assets/sites/linuxdo.png").to_vec(),
            ))
        }),
        ForumSite::IdcFlare => IDCFLARE_FAVICON.get_or_init(|| {
            Arc::new(Image::from_bytes(
                ImageFormat::Png,
                include_bytes!("../../assets/sites/idcflare.png").to_vec(),
            ))
        }),
    }
    .clone()
}

/// 渲染指定尺寸的圆形站点 Favicon（内嵌 PNG 资源，切换站点即时生效）。
pub(crate) fn render_site_favicon(site: ForumSite, size: Pixels) -> AnyElement {
    div()
        .w(size)
        .h(size)
        .flex_shrink_0()
        .rounded_full()
        .overflow_hidden()
        .child(
            img(site_favicon_image(site))
                .size_full()
                .rounded_full()
                .object_fit(ObjectFit::Cover),
        )
        .into_any_element()
}

/// 构造复用于自定义可点击图标元素（`div().id(...)`）的纯文本悬浮提示闭包。
pub(crate) fn build_text_tooltip(
    text: impl Into<SharedString>,
) -> impl Fn(&mut Window, &mut App) -> AnyView + 'static {
    let tip: SharedString = text.into();
    move |window, cx| Tooltip::new(tip.clone()).build(window, cx)
}

/// 构造对齐 CFluxDo 的引用外框样式（柔和底色 + 左侧 4px 竖条 + 右侧圆角 + 舒适内边距）。
pub(crate) fn quote_shell_style(palette: &ClaudePalette, compact: bool) -> StyleRefinement {
    let quote_bg = if palette.dark && palette.background == rgb(0x000000).into() {
        palette.surface2
    } else {
        palette.surface1
    };
    let pad_y = px(if compact { 6. } else { 8. });
    let mut style = StyleRefinement::default()
        .bg(quote_bg)
        .border_color(palette.border_strong)
        .pl(px(12.))
        .pr(px(12.))
        .pt(pad_y)
        .pb(pad_y)
        .text_color(palette.text_secondary);
    style.border_widths.left = Some(px(4.).into());
    style.corner_radii.top_right = Some(px(6.).into());
    style.corner_radii.bottom_right = Some(px(6.).into());
    style
}

/// 默认代码块可视区域高度上限（与 CFluxDo 对齐：超过该高度触发内部垂直滚动）。
pub(crate) const CODE_BLOCK_MAX_HEIGHT_PX: f32 = 400.0;
/// 估算默认 `400px` 代码块视口可容纳的视觉行数阈值（超出后显示「展开全文」切换入口）。
const CODE_BLOCK_OVERFLOW_VISUAL_LINES: usize = 15;
/// 估算单行代码折行宽度阈值（字符数）。
const CODE_BLOCK_WRAP_CHARS_ESTIMATE: usize = 72;

/// 计算代码块去掉末尾单个换行符后的物理行数。
pub(crate) fn code_block_line_count(code: &str) -> usize {
    let trimmed = code
        .strip_suffix("\r\n")
        .or_else(|| code.strip_suffix('\n'))
        .unwrap_or(code);
    if trimmed.is_empty() {
        0
    } else {
        trimmed.split('\n').count()
    }
}

/// 估算代码块按折行计算后的视觉行数是否可能超出默认高度上限。
pub(crate) fn code_block_may_overflow_max_height(code: &str) -> bool {
    let trimmed = code
        .strip_suffix("\r\n")
        .or_else(|| code.strip_suffix('\n'))
        .unwrap_or(code);
    if trimmed.is_empty() {
        return false;
    }
    let visual_lines: usize = trimmed
        .split('\n')
        .map(|line| {
            let clean = line.strip_suffix('\r').unwrap_or(line);
            clean
                .chars()
                .count()
                .max(1)
                .div_ceil(CODE_BLOCK_WRAP_CHARS_ESTIMATE)
        })
        .sum();
    visual_lines > CODE_BLOCK_OVERFLOW_VISUAL_LINES
}

/// 为 `TextView::html` / `TextView::markdown` 统一注入 Claude 明暗主题下清晰的引用块、代码块、行内代码与表格样式（可按需覆写代码块最大高度）。
pub(crate) fn style_rich_text_view_with_code_max_height(
    view: TextView,
    palette: &ClaudePalette,
    compact: bool,
    code_max_height: Option<Pixels>,
) -> TextView {
    let bq_style = quote_shell_style(palette, compact);
    let ic_style = StyleRefinement::default()
        .bg(palette.surface2)
        .border_1()
        .border_color(palette.border)
        .rounded(px(4.))
        .px(px(4.))
        .text_color(palette.text_primary);
    let mut code_block_style = StyleRefinement::default()
        .bg(palette.surface1)
        .border_1()
        .border_color(palette.border)
        .rounded(px(8.))
        .p(px(12.));
    if let Some(max_h) = code_max_height {
        code_block_style = code_block_style.max_h(max_h);
        code_block_style.overflow.y = Some(Overflow::Scroll);
    }
    let table_style = StyleRefinement::default()
        .border_1()
        .border_color(palette.border)
        .rounded(px(8.));
    let table_head_style = StyleRefinement::default()
        .bg(palette.surface2)
        .text_color(palette.text_primary);

    let mut tv_style = TextViewStyle::default()
        .paragraph_gap(gpui_kit::rems(if compact { 0.45 } else { 0.72 }))
        .code_block(code_block_style)
        .table(table_style)
        .table_head(table_head_style);
    tv_style.is_dark = palette.dark;

    view.style(tv_style)
        .blockquote_style(bq_style)
        .inline_code_style(ic_style)
}

/// 为 `TextView::html` / `TextView::markdown` 统一注入 Claude 明暗主题下清晰的引用块、代码块（默认限高 `400px` 内部滚动）、行内代码与表格样式。
pub(crate) fn style_rich_text_view(
    view: TextView,
    palette: &ClaudePalette,
    compact: bool,
) -> TextView {
    style_rich_text_view_with_code_max_height(
        view,
        palette,
        compact,
        Some(px(CODE_BLOCK_MAX_HEIGHT_PX)),
    )
}

/// 渲染真圆形头像：在 `img()` 本身叠加 `.rounded_full().object_fit(ObjectFit::Cover)` 确保 GPU 圆角裁切。
pub(crate) fn render_round_avatar(
    avatar_url: Option<&str>,
    display_name: &str,
    size: Pixels,
    palette: &ClaudePalette,
    ring_color: Option<Hsla>,
    thick_ring: bool,
) -> AnyElement {
    let initial = avatar_initial(display_name);
    let fallback_bg = avatar_fallback_color(display_name, palette);
    let font_px = f32::from(size) * 0.42;

    let mut frame = div()
        .w(size)
        .h(size)
        .flex_shrink_0()
        .rounded_full()
        .overflow_hidden()
        .bg(fallback_bg);

    if let Some(color) = ring_color {
        frame = if thick_ring {
            frame.border_2().border_color(color)
        } else {
            frame.border_1().border_color(color)
        };
    }

    match avatar_url.filter(|u| !u.trim().is_empty()) {
        Some(url) => frame
            .child(
                img(url.to_string())
                    .size_full()
                    .rounded_full()
                    .object_fit(ObjectFit::Cover),
            )
            .into_any_element(),
        None => frame
            .flex()
            .items_center()
            .justify_center()
            .text_size(px(font_px.clamp(10.0, 20.0)))
            .font_semibold()
            .text_color(rgb(0xFFFFFF))
            .child(initial)
            .into_any_element(),
    }
}

fn avatar_initial(name: &str) -> String {
    name.trim()
        .chars()
        .next()
        .map(|ch| {
            if ch.is_ascii_alphabetic() {
                ch.to_ascii_uppercase().to_string()
            } else {
                ch.to_string()
            }
        })
        .unwrap_or_else(|| "U".to_string())
}

fn avatar_fallback_color(seed: &str, palette: &ClaudePalette) -> Hsla {
    const SWATCHES_LIGHT: [u32; 6] = [0x0E7490, 0x2E7D32, 0xB45309, 0x4F46E5, 0x9D174D, 0xDA7756];
    const SWATCHES_DARK: [u32; 6] = [0x2299B5, 0x40916C, 0xD97706, 0x6366F1, 0xBE185D, 0xE07A5F];
    let hash = seed
        .bytes()
        .fold(0usize, |acc, b| acc.wrapping_mul(31).wrapping_add(b as usize));
    let hex = if palette.dark {
        SWATCHES_DARK[hash % SWATCHES_DARK.len()]
    } else {
        SWATCHES_LIGHT[hash % SWATCHES_LIGHT.len()]
    };
    rgb(hex).into()
}

/// 将 Discourse 分类的 FontAwesome 图标名映射到全量 Lucide 图标。
pub(crate) fn resolve_fa_icon(raw: Option<&str>) -> Option<LucideIcon> {
    let raw = raw?.trim().to_ascii_lowercase();
    if raw.is_empty() {
        return None;
    }

    let core = raw.split_whitespace().rfind(|part| {
        !matches!(
            *part,
            "fa" | "fas" | "far" | "fab" | "fal" | "fat" | "fad"
                | "fa-solid"
                | "fa-regular"
                | "fa-brands"
                | "fa-light"
                | "fa-thin"
                | "fa-duotone"
        )
    })?;

    let clean = core
        .strip_prefix("fa-")
        .or_else(|| core.strip_prefix("fas-"))
        .or_else(|| core.strip_prefix("far-"))
        .or_else(|| core.strip_prefix("fab-"))
        .unwrap_or(core);

    Some(match clean {
        "code" | "laptop-code" => LucideIcon::Code,
        "terminal" | "square-terminal" => LucideIcon::Terminal,
        "microchip" | "cpu" => LucideIcon::Cpu,
        "gift" => LucideIcon::Gift,
        "tag" => LucideIcon::Tag,
        "tags" => LucideIcon::Tags,
        "mug-hot" | "coffee" | "mug-saucer" => LucideIcon::Coffee,
        "comments" => LucideIcon::MessagesSquare,
        "comment" | "comment-dots" | "message" => LucideIcon::MessageSquare,
        "newspaper" | "rss" => LucideIcon::Newspaper,
        "bolt" | "bolt-lightning" | "zap" => LucideIcon::Zap,
        "book" => LucideIcon::Book,
        "book-open" => LucideIcon::BookOpen,
        "file-lines" | "file-alt" | "file-text" => LucideIcon::FileText,
        "briefcase" => LucideIcon::Briefcase,
        "rocket" | "space-shuttle" => LucideIcon::Rocket,
        "bullhorn" | "megaphone" => LucideIcon::Megaphone,
        "wrench" | "tools" | "screwdriver-wrench" => LucideIcon::Wrench,
        "cog" | "cogs" | "gear" | "gears" => LucideIcon::Settings,
        "globe" | "earth-asia" | "earth-americas" => LucideIcon::Globe,
        "cloud" => LucideIcon::Cloud,
        "gem" | "diamond" => LucideIcon::Gem,
        "box" | "box-open" | "boxes-stacked" | "cube" => LucideIcon::Package,
        "shield" | "shield-halved" | "shield-alt" => LucideIcon::Shield,
        "lightbulb" => LucideIcon::Lightbulb,
        "fire" | "fire-flame-curved" | "flame" => LucideIcon::Flame,
        "bug" => LucideIcon::Bug,
        "coins" => LucideIcon::Coins,
        "wallet" => LucideIcon::Wallet,
        "graduation-cap" => LucideIcon::GraduationCap,
        "trophy" | "award" => LucideIcon::Trophy,
        "gamepad" => LucideIcon::Gamepad2,
        "music" => LucideIcon::Music,
        "camera" => LucideIcon::Camera,
        "video" | "film" => LucideIcon::Film,
        "users" | "user-group" => LucideIcon::Users,
        "star" => LucideIcon::Star,
        "heart" => LucideIcon::Heart,
        "bell" => LucideIcon::Bell,
        "flag" => LucideIcon::Flag,
        "thumbtack" | "map-pin" => LucideIcon::Pin,
        "server" => LucideIcon::Server,
        "database" => LucideIcon::Database,
        "wifi" | "network-wired" => LucideIcon::Wifi,
        "mobile" | "mobile-screen" | "smartphone" => LucideIcon::Smartphone,
        "laptop" => LucideIcon::Laptop,
        "desktop" | "tv" | "display" => LucideIcon::Monitor,
        "lock" => LucideIcon::Lock,
        "compass" => LucideIcon::Compass,
        "layer-group" | "layers" => LucideIcon::Layers,
        "folder" | "folder-open" => LucideIcon::Folder,
        "shopping-bag" | "bag-shopping" => LucideIcon::ShoppingBag,
        "shopping-cart" | "cart-shopping" => LucideIcon::ShoppingCart,
        "robot" => LucideIcon::Bot,
        "sparkles" | "wand-magic-sparkles" => LucideIcon::Sparkles,
        "house" | "home" => LucideIcon::House,
        _ => return None,
    })
}

/// 判断板块是否拥有可识别图标、上传 Logo 或私密锁标志（无汉字回退）。
/// 使用内置 FontAwesome 7 Free 字体渲染真实矢量图标；未收录图标名返回 `None` 以便回退。
pub(crate) fn render_fa_glyph(
    raw: Option<&str>,
    size: Pixels,
    color: Hsla,
) -> Option<AnyElement> {
    let spec = super::fa_icons::lookup_fa_icon(raw)?;
    let glyph = spec.glyph()?;
    let cfg = crate::theme::fa_font_config();
    let (family, weight) = match spec.style {
        super::fa_icons::FaStyle::Solid => (
            cfg.solid_family,
            if cfg.solid_weight_black {
                FontWeight::BLACK
            } else {
                FontWeight::NORMAL
            },
        ),
        super::fa_icons::FaStyle::Regular => (cfg.regular_family, FontWeight::NORMAL),
        super::fa_icons::FaStyle::Brands => (cfg.brands_family, FontWeight::NORMAL),
    };
    Some(
        div()
            .flex()
            .flex_shrink_0()
            .items_center()
            .justify_center()
            .font_family(family)
            .font_weight(weight)
            .text_size(size)
            .line_height(size)
            .text_color(color)
            .child(glyph)
            .into_any_element(),
    )
}

pub(crate) fn has_category_mark(cat: &SiteCategory) -> bool {
    super::fa_icons::lookup_fa_icon(cat.icon.as_deref()).is_some()
        || resolve_fa_icon(cat.icon.as_deref()).is_some()
        || cat
            .uploaded_logo_url
            .as_deref()
            .is_some_and(|u| !u.trim().is_empty())
        || cat.read_restricted
}

/// 按与 CFluxDo 一致的优先级渲染板块图标：FA7 矢量图标 → Lucide 回退 → `uploaded_logo` 原图 → 私密锁 → 纯净彩色圆点。
pub(crate) fn render_category_icon(
    cat: &SiteCategory,
    color: Hsla,
    size: Pixels,
) -> AnyElement {
    if let Some(el) = render_fa_glyph(cat.icon.as_deref(), size * 0.88, color) {
        return el;
    }

    if let Some(icon) = resolve_fa_icon(cat.icon.as_deref()) {
        return Icon::new(icon)
            .size(size * 0.88)
            .text_color(color)
            .into_any_element();
    }

    if let Some(url) = cat.uploaded_logo_url.as_deref().filter(|u| !u.trim().is_empty()) {
        return img(url.to_string())
            .w(size)
            .h(size)
            .flex_shrink_0()
            .object_fit(ObjectFit::Contain)
            .rounded(px(4.))
            .into_any_element();
    }

    if cat.read_restricted {
        return Icon::new(LucideIcon::Lock)
            .size(size * 0.82)
            .text_color(color)
            .into_any_element();
    }

    let dot_size = size * 0.52;
    div()
        .w(dot_size)
        .h(dot_size)
        .flex_shrink_0()
        .rounded_full()
        .bg(color)
        .into_any_element()
}

/// 渲染板块标记：抽屉列表中无自带图标/Logo 时显示 `8x8` 圆角 `2px` 墨笺色块。
pub(crate) fn render_category_mark_or_square(
    cat: &SiteCategory,
    color: Hsla,
    icon_size: Pixels,
) -> AnyElement {
    if has_category_mark(cat) {
        render_category_icon(cat, color, icon_size)
    } else {
        div()
            .w(px(8.))
            .h(px(8.))
            .flex_shrink_0()
            .rounded(px(2.))
            .bg(color)
            .into_any_element()
    }
}

/// 格式化浏览/点赞/回复等计数值为紧凑缩写（如 `2.2k`、`40.1w`）。
pub(crate) fn format_compact_count(n: u32) -> String {
    if n < 1_000 {
        return n.to_string();
    }
    if n < 10_000 {
        let k = (n as f64) / 1_000.0;
        let formatted = trim_decimal_zero(format!("{k:.1}"));
        if formatted == "10" {
            return "1w".to_string();
        }
        return format!("{formatted}k");
    }
    let w = (n as f64) / 10_000.0;
    let formatted = trim_decimal_zero(format!("{w:.1}"));
    format!("{formatted}w")
}

fn trim_decimal_zero(s: String) -> String {
    if let Some(stripped) = s.strip_suffix(".0") {
        stripped.to_string()
    } else {
        s
    }
}

/// 渲染带连续旋转动画的加载指示图标。
///
/// GPUI 对同一 `ElementId` 复用全局动画状态，列表或循环场景请传入唯一 ID
/// （例如通过 `SharedString` 拼接行主键）。
pub(crate) fn render_loading_spinner(
    id: impl Into<ElementId>,
    size: Pixels,
    color: Option<Hsla>,
) -> AnyElement {
    let icon = Icon::new(IconName::LoaderCircle).size(size);
    let icon = if let Some(color) = color {
        icon.text_color(color)
    } else {
        icon
    };
    icon.with_animation(
        id,
        Animation::new(Duration::from_millis(850)).repeat(),
        |icon, delta| icon.rotate(percentage(delta)),
    )
    .into_any_element()
}

/// 渲染左侧快捷标签及设置预览共用的首字圆角徽标图标。
pub(crate) fn render_tag_initial_badge(
    tag: &str,
    size: Pixels,
    radius: Pixels,
    font_size: Pixels,
    active: bool,
    palette: &ClaudePalette,
) -> AnyElement {
    let initial = crate::rail_registry::rail_tag_initial(tag);
    let accent = crate::theme::resolve_category_color(
        crate::rail_registry::rail_tag_accent_hex(tag),
        palette.dark,
    );
    div()
        .w(size)
        .h(size)
        .flex_shrink_0()
        .rounded(radius)
        .bg(accent.opacity(if active { 0.24 } else { 0.14 }))
        .border_1()
        .border_color(accent.opacity(if active { 0.55 } else { 0.25 }))
        .flex()
        .items_center()
        .justify_center()
        .text_size(font_size)
        .font_semibold()
        .text_color(accent)
        .child(initial)
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_compact_counts() {
        assert_eq!(format_compact_count(0), "0");
        assert_eq!(format_compact_count(999), "999");
        assert_eq!(format_compact_count(1000), "1k");
        assert_eq!(format_compact_count(2200), "2.2k");
        assert_eq!(format_compact_count(9999), "1w");
        assert_eq!(format_compact_count(10_000), "1w");
        assert_eq!(format_compact_count(401_000), "40.1w");
    }

    #[test]
    fn maps_common_font_awesome_icons() {
        assert_eq!(resolve_fa_icon(Some("fa-solid fa-code")), Some(LucideIcon::Code));
        assert_eq!(resolve_fa_icon(Some("fas fa-mug-hot")), Some(LucideIcon::Coffee));
        assert_eq!(resolve_fa_icon(Some("robot")), Some(LucideIcon::Bot));
        assert_eq!(resolve_fa_icon(Some("fa-lock")), Some(LucideIcon::Lock));
        assert_eq!(resolve_fa_icon(Some("")), None);
        assert_eq!(resolve_fa_icon(Some("unknown-icon-xyz")), None);
    }

    #[test]
    fn code_block_metrics_count_lines_and_detect_overflow_accurately() {
        assert_eq!(code_block_line_count(""), 0);
        assert_eq!(code_block_line_count("\n"), 0);
        assert_eq!(code_block_line_count("fn main() {}"), 1);
        assert_eq!(code_block_line_count("fn main() {}\n"), 1);
        assert_eq!(code_block_line_count("a\r\nb\r\n"), 2);
        assert_eq!(code_block_line_count("1\n2\n3\n"), 3);

        assert!(!code_block_may_overflow_max_height(""));
        let short_15_lines = (1..=15)
            .map(|i| format!("let x_{i} = {i};"))
            .collect::<Vec<_>>()
            .join("\n");
        assert!(!code_block_may_overflow_max_height(&short_15_lines));

        let long_16_lines = (1..=16)
            .map(|i| format!("let x_{i} = {i};"))
            .collect::<Vec<_>>()
            .join("\n");
        assert!(code_block_may_overflow_max_height(&long_16_lines));

        // 少数超长单行折行超过 15 个视觉行时也应识别为可能溢出
        let wrapped_two_lines = format!("{}\n{}", "x".repeat(600), "y".repeat(600));
        assert_eq!(code_block_line_count(&wrapped_two_lines), 2);
        assert!(code_block_may_overflow_max_height(&wrapped_two_lines));
    }
}
