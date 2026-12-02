//! Anthropic Claude 风格（Warm Parchment / Warm Charcoal）极简双色主题系统。

use std::{borrow::Cow, collections::HashSet};

use gpui_kit::{
    App, Global, Hsla, Rgba, SharedString, WindowAppearance, px, rgb, rgba,
    component::{Theme, ThemeMode},
};
use linuxdo_core::settings::FontPreset;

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
}

/// 全局界面字体配置（优先使用运行时加载的霞鹜文楷屏幕阅读版，支持设置页实时切换）。
#[derive(Debug, Clone)]
pub struct UiFontConfig {
    pub ui_font: SharedString,
    pub detected_wenkai: SharedString,
    pub mono_font: SharedString,
}

impl Global for UiFontConfig {}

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

/// 启动时加载并锁定界面字体（优先运行时注册「霞鹜文楷 屏幕阅读版」，以对齐 CFluxDo 视觉基准）。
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

/// 运行时动态切换主题明暗、纯黑（OLED）选项、字体预设、自定义字体与全局字号缩放百分比。
pub fn apply_appearance_settings(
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

    apply_claude_theme(dark, pure_black, cx);
    let scale = f32::from(scale_percent.clamp(80, 150)) / 100.0;
    Theme::update(cx, |theme| {
        theme.font_size = px(15.5 * scale);
        theme.mono_font_size = px(14.0 * scale);
    });
}

/// 将 Claude 暖色调色板及全局字体配置注入 `gpui_component::Theme`。
///
/// 必须先调用 [`Theme::change`] 切换明暗预设，再通过独立的 [`Theme::update`] 覆写色板，
/// 避免预设重新覆盖自定义颜色与字体配置。
pub fn apply_claude_theme(dark: bool, pure_black: bool, cx: &mut App) {
    let palette = ClaudePalette::resolve_with_options(dark, pure_black);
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
}
