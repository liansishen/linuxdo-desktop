//! Anthropic Claude 风格（Warm Parchment / Warm Charcoal）极简双色主题系统。

use std::{
    borrow::Cow,
    collections::HashSet,
    sync::OnceLock,
};

use gpui_kit::{
    App, Global, Hsla, Rgba, SharedString, WindowAppearance, px, rgb, rgba,
    component::{Theme, ThemeMode},
};
use linuxdo_core::settings::{FontPreset, MojianAccent, ThemeSkin};

/// 根据系统窗口外观判断是否属于深色系。
pub fn is_window_appearance_dark(appearance: WindowAppearance) -> bool {
    matches!(
        appearance,
        WindowAppearance::Dark | WindowAppearance::VibrantDark
    )
}

/// Claude 人文温润设计令牌。
#[derive(Debug, Clone, Copy)]
pub struct ClaudePalette {
    pub dark: bool,
    pub background: Hsla,
    pub surface1: Hsla,
    pub surface2: Hsla,
    pub surface3: Hsla,
    pub text_primary: Hsla,
    pub text_secondary: Hsla,
    pub text_muted: Hsla,
    pub border: Hsla,
    pub border_strong: Hsla,
    pub accent: Hsla,
    pub accent_hover: Hsla,
    pub accent_active: Hsla,
    pub accent_soft: Hsla,
    pub on_accent: Hsla,
    pub success: Hsla,
    pub warning: Hsla,
    pub error: Hsla,
}

impl Global for ClaudePalette {}

impl ClaudePalette {
    /// 根据明暗模式构建对应的 Claude 设计令牌。
    #[allow(dead_code)]
    pub fn resolve(dark: bool) -> Self {
        Self::resolve_with_options(dark, false)
    }

    /// 根据明暗模式及纯黑（OLED）选项构建对应的 Claude 设计令牌。
    pub fn resolve_with_options(dark: bool, pure_black: bool) -> Self {
        Self::resolve_with_skin(ThemeSkin::Claude, MojianAccent::Cinnabar, dark, pure_black)
    }

    /// 根据皮肤风格（Claude / 墨笺 / VS Code）、墨笺强调色、明暗模式与纯黑选项解析界面调色板。
    pub fn resolve_with_skin(
        skin: ThemeSkin,
        mojian_accent: MojianAccent,
        dark: bool,
        pure_black: bool,
    ) -> Self {
        match skin {
            ThemeSkin::Claude => Self::resolve_claude(dark, pure_black),
            ThemeSkin::Mojian => Self::resolve_mojian(mojian_accent, dark, pure_black),
            ThemeSkin::VsCode => Self::resolve_vscode(dark, pure_black),
        }
    }

    fn resolve_claude(dark: bool, pure_black: bool) -> Self {
        if !dark {
            Self {
                dark: false,
                background: rgb(0xFAF8F5).into(),
                surface1: rgb(0xF3EFEA).into(),
                surface2: rgb(0xEAE3D9).into(),
                surface3: rgb(0xDFD7CA).into(),
                text_primary: rgb(0x262320).into(),
                text_secondary: rgb(0x5E564F).into(),
                text_muted: rgb(0x8C827A).into(),
                border: rgb(0xE5DDD0).into(),
                border_strong: rgb(0xD4CCC0).into(),
                accent: rgb(0xDA7756).into(),
                accent_hover: rgb(0xC86544).into(),
                accent_active: rgb(0xB65636).into(),
                accent_soft: rgba(0xDA775626).into(),
                on_accent: rgb(0xFFFFFF).into(),
                success: rgb(0x2E7D32).into(),
                warning: rgb(0xD97706).into(),
                error: rgb(0xC93B2B).into(),
            }
        } else if pure_black {
            Self {
                dark: true,
                background: rgb(0x000000).into(),
                surface1: rgb(0x0D0D0D).into(),
                surface2: rgb(0x161616).into(),
                surface3: rgb(0x222222).into(),
                text_primary: rgb(0xF0EDE6).into(),
                text_secondary: rgb(0xB8B0A5).into(),
                text_muted: rgb(0x7D756C).into(),
                border: rgb(0x262626).into(),
                border_strong: rgb(0x3A3A3A).into(),
                accent: rgb(0xE07A5F).into(),
                accent_hover: rgb(0xEA8A70).into(),
                accent_active: rgb(0xCF694E).into(),
                accent_soft: rgba(0xE07A5F26).into(),
                on_accent: rgb(0x000000).into(),
                success: rgb(0x52B788).into(),
                warning: rgb(0xE5A93C).into(),
                error: rgb(0xE76F51).into(),
            }
        } else {
            Self {
                dark: true,
                background: rgb(0x181614).into(),
                surface1: rgb(0x201D1B).into(),
                surface2: rgb(0x2A2623).into(),
                surface3: rgb(0x38332F).into(),
                text_primary: rgb(0xF0EDE6).into(),
                text_secondary: rgb(0xB8B0A5).into(),
                text_muted: rgb(0x7D756C).into(),
                border: rgb(0x38332F).into(),
                border_strong: rgb(0x4A443F).into(),
                accent: rgb(0xE07A5F).into(),
                accent_hover: rgb(0xEA8A70).into(),
                accent_active: rgb(0xCF694E).into(),
                accent_soft: rgba(0xE07A5F26).into(),
                on_accent: rgb(0x181614).into(),
                success: rgb(0x52B788).into(),
                warning: rgb(0xE5A93C).into(),
                error: rgb(0xE76F51).into(),
            }
        }
    }

    fn resolve_mojian(mojian_accent: MojianAccent, dark: bool, pure_black: bool) -> Self {
        let accent_hex = match (mojian_accent, dark) {
            (MojianAccent::Cinnabar, false) => 0xB23A26_u32,
            (MojianAccent::Cinnabar, true) => 0xE3735A,
            (MojianAccent::Indigo, false) => 0x2C5A78,
            (MojianAccent::Indigo, true) => 0x84B2D3,
            (MojianAccent::Pine, false) => 0x3B6A4E,
            (MojianAccent::Pine, true) => 0x87BE9C,
            (MojianAccent::Ochre, false) => 0x875B22,
            (MojianAccent::Ochre, true) => 0xDCAA66,
        };
        let accent: Hsla = rgb(accent_hex).into();
        let accent_soft: Hsla = rgba((accent_hex << 8) | 0x24).into();
        let mut hover = accent;
        hover.l = if dark {
            (hover.l + 0.06).min(0.88)
        } else {
            (hover.l - 0.05).max(0.15)
        };
        let mut active = accent;
        active.l = if dark {
            (active.l - 0.05).max(0.20)
        } else {
            (active.l - 0.10).max(0.10)
        };

        if !dark {
            Self {
                dark: false,
                background: rgb(0xF6F2EA).into(),
                surface1: rgb(0xFBF8F2).into(),
                surface2: rgb(0xEEE8DC).into(),
                surface3: rgb(0xE3DBCD).into(),
                text_primary: rgb(0x1D1B18).into(),
                text_secondary: rgb(0x4A453E).into(),
                text_muted: rgb(0x68615A).into(),
                border: rgb(0xE3DBCD).into(),
                border_strong: rgb(0xCDC3B1).into(),
                accent,
                accent_hover: hover,
                accent_active: active,
                accent_soft,
                on_accent: rgb(0xFFFFFF).into(),
                success: rgb(0x2F6450).into(),
                warning: rgb(0x977633).into(),
                error: rgb(0xB23A26).into(),
            }
        } else if pure_black {
            Self {
                dark: true,
                background: rgb(0x000000).into(),
                surface1: rgb(0x0B0C0F).into(),
                surface2: rgb(0x101215).into(),
                surface3: rgb(0x1A1E24).into(),
                text_primary: rgb(0xECE6DA).into(),
                text_secondary: rgb(0xBDB5A7).into(),
                text_muted: rgb(0x9A9385).into(),
                border: rgb(0x1E2228).into(),
                border_strong: rgb(0x30363E).into(),
                accent,
                accent_hover: hover,
                accent_active: active,
                accent_soft,
                on_accent: rgb(0x000000).into(),
                success: rgb(0x78B39C).into(),
                warning: rgb(0xCFAE6A).into(),
                error: rgb(0xE3735A).into(),
            }
        } else {
            Self {
                dark: true,
                background: rgb(0x12161C).into(),
                surface1: rgb(0x0D1015).into(),
                surface2: rgb(0x181D25).into(),
                surface3: rgb(0x232934).into(),
                text_primary: rgb(0xECE6DA).into(),
                text_secondary: rgb(0xBDB5A7).into(),
                text_muted: rgb(0x9A9385).into(),
                border: rgb(0x242A33).into(),
                border_strong: rgb(0x343C47).into(),
                accent,
                accent_hover: hover,
                accent_active: active,
                accent_soft,
                on_accent: rgb(0x12161C).into(),
                success: rgb(0x78B39C).into(),
                warning: rgb(0xCFAE6A).into(),
                error: rgb(0xE3735A).into(),
            }
        }
    }

    fn resolve_vscode(dark: bool, pure_black: bool) -> Self {
        if !dark {
            Self {
                dark: false,
                background: rgb(0xFFFFFF).into(),
                surface1: rgb(0xF8F8F8).into(),
                surface2: rgb(0xEFEFEF).into(),
                surface3: rgb(0xE8E8E8).into(),
                text_primary: rgb(0x3B3B3B).into(),
                text_secondary: rgb(0x525252).into(),
                text_muted: rgb(0x616161).into(),
                border: rgb(0xE5E5E5).into(),
                border_strong: rgb(0xC8C8C8).into(),
                accent: rgb(0x005FB8).into(),
                accent_hover: rgb(0x004E98).into(),
                accent_active: rgb(0x003F7D).into(),
                accent_soft: rgba(0x005FB822).into(),
                on_accent: rgb(0xFFFFFF).into(),
                success: rgb(0x107C10).into(),
                warning: rgb(0xCA5010).into(),
                error: rgb(0xC50F1F).into(),
            }
        } else if pure_black {
            Self {
                dark: true,
                background: rgb(0x000000).into(),
                surface1: rgb(0x0D0D0D).into(),
                surface2: rgb(0x161616).into(),
                surface3: rgb(0x222222).into(),
                text_primary: rgb(0xCCCCCC).into(),
                text_secondary: rgb(0xA8A8A8).into(),
                text_muted: rgb(0x858585).into(),
                border: rgb(0x262626).into(),
                border_strong: rgb(0x3A3A3A).into(),
                accent: rgb(0x0078D4).into(),
                accent_hover: rgb(0x1A86DC).into(),
                accent_active: rgb(0x006CBE).into(),
                accent_soft: rgba(0x0078D42E).into(),
                on_accent: rgb(0xFFFFFF).into(),
                success: rgb(0x4EC9B0).into(),
                warning: rgb(0xCCA700).into(),
                error: rgb(0xF14C4C).into(),
            }
        } else {
            Self {
                dark: true,
                background: rgb(0x1F1F1F).into(),
                surface1: rgb(0x181818).into(),
                surface2: rgb(0x252526).into(),
                surface3: rgb(0x2A2D2E).into(),
                text_primary: rgb(0xCCCCCC).into(),
                text_secondary: rgb(0xA8A8A8).into(),
                text_muted: rgb(0x858585).into(),
                border: rgb(0x2B2B2B).into(),
                border_strong: rgb(0x3C3C3C).into(),
                accent: rgb(0x0078D4).into(),
                accent_hover: rgb(0x1A86DC).into(),
                accent_active: rgb(0x006CBE).into(),
                accent_soft: rgba(0x0078D42E).into(),
                on_accent: rgb(0xFFFFFF).into(),
                success: rgb(0x4EC9B0).into(),
                warning: rgb(0xCCA700).into(),
                error: rgb(0xF14C4C).into(),
            }
        }
    }
}

/// 全局界面字体配置（优先使用运行时加载的霞鹜文楷屏幕阅读版，支持设置页实时切换）。
#[derive(Debug, Clone)]
pub struct UiFontConfig {
    pub ui_font: SharedString,
    pub detected_wenkai: SharedString,
    pub mono_font: SharedString,
}

impl Global for UiFontConfig {}

/// 内置 FontAwesome 7 Free 运行时字体族与 Solid 字重配置。
#[derive(Debug, Clone)]
pub struct FaFontConfig {
    pub solid_family: SharedString,
    pub solid_weight_black: bool,
    pub regular_family: SharedString,
    pub brands_family: SharedString,
}

impl Default for FaFontConfig {
    fn default() -> Self {
        Self {
            solid_family: "Font Awesome 7 Free".into(),
            solid_weight_black: true,
            regular_family: "Font Awesome 7 Free".into(),
            brands_family: "Font Awesome 7 Brands".into(),
        }
    }
}

static FA_FONT_CONFIG: OnceLock<FaFontConfig> = OnceLock::new();

/// 返回已注册的 FontAwesome 7 字体族配置（未初始化时回退默认族名）。
pub fn fa_font_config() -> FaFontConfig {
    FA_FONT_CONFIG.get().cloned().unwrap_or_default()
}

fn register_embedded_font(cx: &mut App, label: &str, bytes: &'static [u8]) -> Vec<String> {
    let before: HashSet<String> = cx.text_system().all_font_names().into_iter().collect();
    if let Err(err) = cx.text_system().add_fonts(vec![Cow::Borrowed(bytes)]) {
        tracing::warn!(font = label, "运行时注册内置 FontAwesome 7 字体失败: {err:#}");
        return Vec::new();
    }
    cx.text_system()
        .all_font_names()
        .into_iter()
        .filter(|name| !before.contains(name))
        .collect()
}

/// 从已注册字体族列表中按优先级挑选霞鹜文楷屏幕阅读版或常规霞鹜文楷。
pub fn resolve_fallback_wenkai_font(available: &[String]) -> Option<String> {
    available
        .iter()
        .find(|name| {
            let lower = name.to_ascii_lowercase();
            let is_screen = (lower.contains("wenkai") && lower.contains("screen"))
                || (name.contains("霞鹜文楷") && name.contains("屏幕"));
            is_screen && !lower.contains("mono") && !name.contains("等宽")
        })
        .cloned()
        .or_else(|| {
            available
                .iter()
                .find(|name| {
                    let lower = name.to_ascii_lowercase();
                    (lower.contains("wenkai") || name.contains("霞鹜文楷"))
                        && !lower.contains("mono")
                        && !name.contains("等宽")
                })
                .cloned()
        })
}

/// 启动时加载并锁定界面字体（优先运行时注册「霞鹜文楷 屏幕阅读版」，并注册内置 FontAwesome 7 图标字体）。
pub fn init_ui_fonts(cx: &mut App) {
    let before: HashSet<String> = cx.text_system().all_font_names().into_iter().collect();
    let mut loaded_family: Option<String> = None;

    for path in linuxdo_core::paths::wenkai_screen_font_candidates() {
        if !path.is_file() {
            continue;
        }
        match std::fs::read(&path) {
            Ok(bytes) if !bytes.is_empty() => {
                if let Err(err) = cx.text_system().add_fonts(vec![Cow::Owned(bytes)]) {
                    tracing::warn!(path = %path.display(), "运行时注册字体失败: {err:#}");
                    continue;
                }
                let after = cx.text_system().all_font_names();
                let added: Vec<String> = after
                    .into_iter()
                    .filter(|name| !before.contains(name))
                    .collect();
                loaded_family = resolve_fallback_wenkai_font(&added)
                    .or_else(|| added.into_iter().next());
                tracing::info!(
                    path = %path.display(),
                    detected_family = ?loaded_family,
                    "已加载本地霞鹜文楷屏幕阅读版字体文件"
                );
                break;
            }
            Ok(_) => {}
            Err(err) => {
                tracing::debug!(path = %path.display(), "读取候选字体文件跳过: {err}");
            }
        }
    }

    // 注册内置 FontAwesome 7 Free (Solid 900 / Regular 400 / Brands 400)
    const FA_SOLID_BYTES: &[u8] = include_bytes!("../assets/fonts/Font-Awesome-7-Free-Solid-900.otf");
    const FA_REGULAR_BYTES: &[u8] =
        include_bytes!("../assets/fonts/Font-Awesome-7-Free-Regular-400.otf");
    const FA_BRANDS_BYTES: &[u8] =
        include_bytes!("../assets/fonts/Font-Awesome-7-Brands-Regular-400.otf");

    let solid_added = register_embedded_font(cx, "FontAwesome7-Solid", FA_SOLID_BYTES);
    let regular_added = register_embedded_font(cx, "FontAwesome7-Regular", FA_REGULAR_BYTES);
    let brands_added = register_embedded_font(cx, "FontAwesome7-Brands", FA_BRANDS_BYTES);
    let all_names = cx.text_system().all_font_names();

    let (solid_family, solid_weight_black) = solid_added
        .iter()
        .find(|n| n.to_ascii_lowercase().contains("solid"))
        .map(|n| (n.clone(), false))
        .or_else(|| {
            solid_added
                .iter()
                .find(|n| n.to_ascii_lowercase().contains("font awesome 7 free"))
                .map(|n| (n.clone(), true))
        })
        .or_else(|| solid_added.first().map(|n| (n.clone(), true)))
        .or_else(|| {
            all_names
                .iter()
                .find(|n| n.to_ascii_lowercase().contains("font awesome 7 free solid"))
                .map(|n| (n.clone(), false))
        })
        .or_else(|| {
            all_names
                .iter()
                .find(|n| n.eq_ignore_ascii_case("Font Awesome 7 Free"))
                .map(|n| (n.clone(), true))
        })
        .unwrap_or_else(|| ("Font Awesome 7 Free".to_string(), true));

    let regular_family = regular_added
        .first()
        .cloned()
        .or_else(|| {
            all_names
                .iter()
                .find(|n| n.eq_ignore_ascii_case("Font Awesome 7 Free"))
                .cloned()
        })
        .unwrap_or_else(|| solid_family.clone());

    let brands_family = brands_added
        .first()
        .cloned()
        .or_else(|| {
            all_names
                .iter()
                .find(|n| n.to_ascii_lowercase().contains("font awesome 7 brands"))
                .cloned()
        })
        .unwrap_or_else(|| "Font Awesome 7 Brands".to_string());

    let fa_cfg = FaFontConfig {
        solid_family: solid_family.into(),
        solid_weight_black,
        regular_family: regular_family.into(),
        brands_family: brands_family.into(),
    };
    tracing::info!(
        solid = %fa_cfg.solid_family,
        solid_weight_black = fa_cfg.solid_weight_black,
        regular = %fa_cfg.regular_family,
        brands = %fa_cfg.brands_family,
        "已注册内置 FontAwesome 7 字体族"
    );
    let _ = FA_FONT_CONFIG.set(fa_cfg);

    let resolved = loaded_family
        .or_else(|| resolve_fallback_wenkai_font(&cx.text_system().all_font_names()))
        .unwrap_or_else(|| "Microsoft YaHei UI".to_string());

    let ui_font: SharedString = resolved.into();
    let detected_wenkai = ui_font.clone();
    let mono_font: SharedString = "Cascadia Mono".into();
    tracing::info!(ui_font = %ui_font, mono_font = %mono_font, "确定全局界面字体族");
    cx.set_global(UiFontConfig {
        ui_font,
        detected_wenkai,
        mono_font,
    });
}

/// 根据用户偏好与系统字体检测结果解析最终 UI 主字体名。
pub fn resolve_ui_font_family(
    font_preset: FontPreset,
    custom_font_family: &str,
    detected_wenkai: &str,
) -> SharedString {
    let custom = custom_font_family.trim();
    if !custom.is_empty() {
        return custom.to_string().into();
    }
    match font_preset {
        FontPreset::WenkaiScreen => detected_wenkai.to_string().into(),
        FontPreset::YaHei => "Microsoft YaHei UI".into(),
        FontPreset::SystemDefault => "Segoe UI".into(),
    }
}

/// 运行时动态切换皮肤风格、墨笺强调色、主题明暗、纯黑（OLED）选项、字体预设、自定义字体与全局字号缩放百分比。
#[allow(clippy::too_many_arguments)]
pub fn apply_appearance_settings(
    skin: ThemeSkin,
    mojian_accent: MojianAccent,
    dark: bool,
    pure_black: bool,
    font_preset: FontPreset,
    custom_font_family: &str,
    scale_percent: u16,
    cx: &mut App,
) {
    let detected_wenkai = cx
        .try_global::<UiFontConfig>()
        .map(|cfg| cfg.detected_wenkai.clone())
        .unwrap_or_else(|| "Microsoft YaHei UI".into());
    let mono_font = cx
        .try_global::<UiFontConfig>()
        .map(|cfg| cfg.mono_font.clone())
        .unwrap_or_else(|| "Cascadia Mono".into());

    let ui_font = resolve_ui_font_family(font_preset, custom_font_family, detected_wenkai.as_ref());
    cx.set_global(UiFontConfig {
        ui_font,
        detected_wenkai,
        mono_font,
    });

    apply_claude_theme(skin, mojian_accent, dark, pure_black, cx);
    let scale = f32::from(scale_percent.clamp(80, 150)) / 100.0;
    Theme::update(cx, |theme| {
        theme.font_size = px(15.5 * scale);
        theme.mono_font_size = px(14.0 * scale);
    });
}

/// 将主题调色板及全局字体配置注入 `gpui_component::Theme`。
///
/// 必须先调用 [`Theme::change`] 切换明暗预设，再通过独立的 [`Theme::update`] 覆写色板，
/// 避免预设重新覆盖自定义颜色与字体配置。
pub fn apply_claude_theme(
    skin: ThemeSkin,
    mojian_accent: MojianAccent,
    dark: bool,
    pure_black: bool,
    cx: &mut App,
) {
    let palette = ClaudePalette::resolve_with_skin(skin, mojian_accent, dark, pure_black);
    let font_cfg = cx.try_global::<UiFontConfig>().cloned();
    cx.set_global(palette);

    Theme::change(
        if dark {
            ThemeMode::Dark
        } else {
            ThemeMode::Light
        },
        None,
        cx,
    );

    Theme::update(cx, |theme| {
        if let Some(cfg) = &font_cfg {
            theme.font_family = cfg.ui_font.clone();
            theme.mono_font_family = cfg.mono_font.clone();
        } else {
            theme.font_family = "Microsoft YaHei UI".into();
            theme.mono_font_family = "Cascadia Mono".into();
        }
        theme.font_size = px(15.5);
        theme.mono_font_size = px(14.);
        theme.radius = px(6.);
        theme.radius_lg = px(8.);

        let c = &mut theme.colors;
        c.background = palette.background;
        c.foreground = palette.text_primary;
        c.muted = palette.surface1;
        c.muted_foreground = palette.text_muted;
        c.border = palette.border;
        c.input = palette.border_strong;
        c.ring = palette.accent;
        c.caret = palette.accent;
        c.selection = palette.accent_soft;
        c.drag_border = palette.accent;

        c.primary = palette.accent;
        c.primary_hover = palette.accent_hover;
        c.primary_active = palette.accent_active;
        c.primary_foreground = palette.on_accent;
        c.button_primary = palette.accent;
        c.button_primary_hover = palette.accent_hover;
        c.button_primary_active = palette.accent_active;
        c.button_primary_foreground = palette.on_accent;

        c.secondary = palette.surface2;
        c.secondary_hover = palette.surface3;
        c.secondary_active = palette.border_strong;
        c.secondary_foreground = palette.text_primary;
        c.button = palette.surface1;
        c.button_hover = palette.surface2;
        c.button_active = palette.surface3;
        c.button_foreground = palette.text_primary;
        c.button_secondary = palette.surface2;
        c.button_secondary_hover = palette.surface3;
        c.button_secondary_active = palette.border_strong;
        c.button_secondary_foreground = palette.text_primary;

        c.accent = palette.accent_soft;
        c.accent_foreground = palette.text_primary;

        c.sidebar = palette.surface1;
        c.sidebar_foreground = palette.text_primary;
        c.sidebar_border = palette.border;
        c.sidebar_accent = palette.surface2;
        c.sidebar_accent_foreground = palette.text_primary;
        c.sidebar_primary = palette.accent;
        c.sidebar_primary_foreground = palette.on_accent;

        c.list = palette.background;
        c.list_even = palette.surface1;
        c.list_head = palette.surface1;
        c.list_hover = palette.surface1;
        c.list_active = palette.surface2;
        c.list_active_border = palette.accent;
        c.list_highlight_foreground = palette.accent;

        c.title_bar = palette.surface1;
        c.title_bar_border = palette.border;

        c.popover = palette.surface1;
        c.popover_foreground = palette.text_primary;

        c.table = palette.background;
        c.table_even = palette.surface1;
        c.table_head = palette.surface2;
        c.table_head_foreground = palette.text_primary;
        c.table_hover = palette.surface1;
        c.table_row_border = palette.border;

        c.link = palette.accent;
        c.link_hover = palette.accent_hover;
        c.link_active = palette.accent_active;

        c.scrollbar = palette.background;
        c.scrollbar_thumb = palette.border_strong;
        c.scrollbar_thumb_hover = palette.text_muted;

        c.success = palette.success;
        c.warning = palette.warning;
        c.danger = palette.error;
    });
}

/// 解析分类色值；深色模式下按 30% 混入白色以保持在炭黑底上的可读性。
pub fn resolve_category_color(hex: &str, dark: bool) -> Hsla {
    let clean = hex.trim().trim_start_matches('#');
    let parsed = if clean.len() == 6 {
        u32::from_str_radix(clean, 16).ok()
    } else {
        None
    };
    let mut c: Rgba = rgb(parsed.unwrap_or(0x8C827A));
    if dark {
        c.r = c.r * 0.7 + 0.3;
        c.g = c.g * 0.7 + 0.3;
        c.b = c.b * 0.7 + 0.3;
    }
    c.into()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolves_light_and_dark_claude_palettes() {
        let light = ClaudePalette::resolve(false);
        let dark = ClaudePalette::resolve(true);
        assert!(!light.dark);
        assert!(dark.dark);
        assert_ne!(light.background, dark.background);
        assert_ne!(light.accent, dark.accent);
    }

    #[test]
    fn brightens_category_color_in_dark_mode() {
        let light_cat = resolve_category_color("#DA7756", false);
        let dark_cat = resolve_category_color("#DA7756", true);
        assert!(dark_cat.l > light_cat.l);

        let fallback = resolve_category_color("invalid", false);
        assert!((fallback.a - 1.0).abs() < f32::EPSILON);
    }

    #[test]
    fn prefers_wenkai_screen_over_regular_and_ignores_mono() {
        let only_mono_and_regular = vec![
            "LXGW WenKai Mono".to_string(),
            "霞鹜文楷 Regular".to_string(),
            "Microsoft YaHei UI".to_string(),
        ];
        assert_eq!(
            resolve_fallback_wenkai_font(&only_mono_and_regular).as_deref(),
            Some("霞鹜文楷 Regular")
        );

        let with_screen = vec![
            "霞鹜文楷".to_string(),
            "LXGW WenKai Mono Screen".to_string(),
            "LXGW WenKai GB Screen".to_string(),
        ];
        assert_eq!(
            resolve_fallback_wenkai_font(&with_screen).as_deref(),
            Some("LXGW WenKai GB Screen")
        );

        let cn_screen = vec!["霞鹜文楷".to_string(), "霞鹜文楷 屏幕阅读版".to_string()];
        assert_eq!(
            resolve_fallback_wenkai_font(&cn_screen).as_deref(),
            Some("霞鹜文楷 屏幕阅读版")
        );

        assert_eq!(
            resolve_fallback_wenkai_font(&["Microsoft YaHei UI".to_string()]),
            None
        );
    }

    #[test]
    fn custom_font_overrides_preset_when_non_empty() {
        assert_eq!(
            resolve_ui_font_family(FontPreset::YaHei, "  Inter ", "Wenkai Screen").as_ref(),
            "Inter"
        );
        assert_eq!(
            resolve_ui_font_family(FontPreset::WenkaiScreen, "   ", "LXGW WenKai Screen").as_ref(),
            "LXGW WenKai Screen"
        );
    }

    #[test]
    fn pure_black_palette_overrides_dark_surfaces() {
        let normal_dark = ClaudePalette::resolve_with_options(true, false);
        let oled_dark = ClaudePalette::resolve_with_options(true, true);
        let light_with_flag = ClaudePalette::resolve_with_options(false, true);

        let oled_bg: gpui_kit::Hsla = gpui_kit::rgb(0x000000).into();
        let oled_surface1: gpui_kit::Hsla = gpui_kit::rgb(0x0D0D0D).into();
        let light_bg: gpui_kit::Hsla = gpui_kit::rgb(0xFAF8F5).into();

        assert!(normal_dark.dark);
        assert!(oled_dark.dark);
        assert_eq!(oled_dark.background, oled_bg);
        assert_eq!(oled_dark.surface1, oled_surface1);
        assert_ne!(normal_dark.background, oled_dark.background);
        assert_eq!(light_with_flag.background, light_bg);
    }

    #[test]
    fn resolves_mojian_accents_and_vscode_palettes_distinctly() {
        let accents = [
            MojianAccent::Cinnabar,
            MojianAccent::Indigo,
            MojianAccent::Pine,
            MojianAccent::Ochre,
        ];
        let mut light_accents = Vec::new();
        for accent in accents {
            let light = ClaudePalette::resolve_with_skin(ThemeSkin::Mojian, accent, false, false);
            let dark = ClaudePalette::resolve_with_skin(ThemeSkin::Mojian, accent, true, false);
            let oled = ClaudePalette::resolve_with_skin(ThemeSkin::Mojian, accent, true, true);
            assert!(!light.dark);
            assert!(dark.dark);
            assert!(oled.dark);
            assert_ne!(light.background, dark.background);
            assert_eq!(oled.background, gpui_kit::rgb(0x000000).into());
            light_accents.push(light.accent);
        }
        for i in 0..light_accents.len() {
            for j in (i + 1)..light_accents.len() {
                assert_ne!(light_accents[i], light_accents[j]);
            }
        }

        let vs_light = ClaudePalette::resolve_with_skin(
            ThemeSkin::VsCode,
            MojianAccent::Cinnabar,
            false,
            false,
        );
        let vs_dark =
            ClaudePalette::resolve_with_skin(ThemeSkin::VsCode, MojianAccent::Cinnabar, true, false);
        let vs_oled =
            ClaudePalette::resolve_with_skin(ThemeSkin::VsCode, MojianAccent::Cinnabar, true, true);
        let claude_dark =
            ClaudePalette::resolve_with_skin(ThemeSkin::Claude, MojianAccent::Cinnabar, true, false);
        assert!(!vs_light.dark);
        assert!(vs_dark.dark);
        assert_ne!(vs_dark.background, claude_dark.background);
        assert_eq!(vs_oled.background, gpui_kit::rgb(0x000000).into());
    }
}
