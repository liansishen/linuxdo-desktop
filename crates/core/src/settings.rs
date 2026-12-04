//! 桌面偏好设置持久化（主题、字体预设、字号缩放、阅读轨、日志等级与托盘偏好）。

use std::{collections::BTreeMap, fs, path::Path};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

use crate::{
    paths::settings_file_path,
    shell::atomic_write_file_same_dir,
    site::ForumSite,
    storage_lease::WritePermit,
};

/// 界面字体预设选项。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum FontPreset {
    #[default]
    WenkaiScreen,
    YaHei,
    SystemDefault,
}

impl FontPreset {
    /// 返回面向用户展示的中文名称。
    pub fn display_name(self) -> &'static str {
        match self {
            Self::WenkaiScreen => "霞鹜文楷（屏幕阅读版）",
            Self::YaHei => "微软雅黑 UI",
            Self::SystemDefault => "系统默认字体",
        }
    }
}

/// 界面主题模式偏好。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ThemeModePreference {
    System,
    Light,
    Dark,
}

impl ThemeModePreference {
    /// 返回面向用户展示的中文名称。
    pub fn display_name(self) -> &'static str {
        match self {
            Self::System => "跟随系统",
            Self::Light => "暖阳浅色",
            Self::Dark => "暖炭深色",
        }
    }
}

/// 界面主题皮肤。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum ThemeSkin {
    #[default]
    Claude,
    Mojian,
    VsCode,
}

impl ThemeSkin {
    /// 返回面向用户展示的中文皮肤名。
    pub fn display_name(self) -> &'static str {
        match self {
            Self::Claude => "Claude 人文暖色",
            Self::Mojian => "墨笺古纸",
            Self::VsCode => "VS Code 桌面",
        }
    }
}

/// 墨笺皮肤强调色板。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum MojianAccent {
    #[default]
    Cinnabar,
    Indigo,
    Pine,
    Ochre,
}

impl MojianAccent {
    /// 返回中文强调色名。
    pub fn display_name(self) -> &'static str {
        match self {
            Self::Cinnabar => "朱砂红",
            Self::Indigo => "黛青蓝",
            Self::Pine => "松烟绿",
            Self::Ochre => "赭石棕",
        }
    }
}

/// 本地结构化运行日志输出等级偏好（支持运行期热切换，受 `RUST_LOG` 环境变量覆盖）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum LogLevelPreference {
    Error,
    Warn,
    #[default]
    Info,
    Debug,
}

impl LogLevelPreference {
    /// 按严格到详细的顺序列出全部可选日志等级。
    pub const ALL: [Self; 4] = [Self::Error, Self::Warn, Self::Info, Self::Debug];

    /// 返回面向用户提示与设置页的完整中文名称。
    pub fn display_name(self) -> &'static str {
        match self {
            Self::Error => "错误 (Error)",
            Self::Warn => "警告 (Warn)",
            Self::Info => "常规 (Info)",
            Self::Debug => "调试 (Debug)",
        }
    }

    /// 返回设置页分段按钮使用的简短标签。
    pub fn short_label(self) -> &'static str {
        match self {
            Self::Error => "错误",
            Self::Warn => "警告",
            Self::Info => "常规（默认）",
            Self::Debug => "调试",
        }
    }

    /// 返回该等级的适用场景说明。
    pub fn description(self) -> &'static str {
        match self {
            Self::Error => "仅记录严重错误，日志文件体积最小",
            Self::Warn => "记录警告与错误，适合关注异常重试与降级",
            Self::Info => "日常推荐：记录关键状态流转、警告与错误，过滤高频调试日志",
            Self::Debug => "排查问题时开启：额外记录应用与网络/过盾详细调试日志",
        }
    }
}

/// AI 助手接口协议类型。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum AiProviderKind {
    #[default]
    OpenAiCompatible,
    Anthropic,
    Gemini,
}

impl AiProviderKind {
    /// 返回协议中文名称。
    pub fn display_name(self) -> &'static str {
        match self {
            Self::OpenAiCompatible => "OpenAI 兼容",
            Self::Anthropic => "Anthropic Claude",
            Self::Gemini => "Google Gemini",
        }
    }

    /// 返回该协议默认 API Base URL。
    pub fn default_base_url(self) -> &'static str {
        match self {
            Self::OpenAiCompatible => "https://api.openai.com/v1",
            Self::Anthropic => "https://api.anthropic.com",
            Self::Gemini => "https://generativelanguage.googleapis.com",
        }
    }

    /// 返回该协议推荐默认模型标识。
    pub fn default_model(self) -> &'static str {
        match self {
            Self::OpenAiCompatible => "gpt-4o-mini",
            Self::Anthropic => "claude-3-7-sonnet-latest",
            Self::Gemini => "gemini-2.5-flash",
        }
    }
}

/// 多模型 AI 助手的非敏感模型配置（API Key 单独保存于 Windows 凭据管理器）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct AiAssistantSettings {
    pub provider: AiProviderKind,
    pub base_url: String,
    pub model: String,
    pub system_prompt: String,
    pub temperature_x100: u16,
    pub max_tokens: u32,
}

impl Default for AiAssistantSettings {
    fn default() -> Self {
        Self {
            provider: AiProviderKind::OpenAiCompatible,
            base_url: AiProviderKind::OpenAiCompatible.default_base_url().to_string(),
            model: AiProviderKind::OpenAiCompatible.default_model().to_string(),
            system_prompt: "你是一个严谨友善的技术社区阅读与写作助手，请使用简洁准确的简体中文回答。".to_string(),
            temperature_x100: 70,
            max_tokens: 2048,
        }
    }
}

const fn default_media_cache_max_mb() -> u32 {
    300
}

const fn default_show_titlebar_score_pill() -> bool {
    true
}

/// 持久化桌面端偏好设置。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct AppSettings {
    pub dark_mode: bool,
    pub theme_mode: Option<ThemeModePreference>,
    pub pure_black_dark: bool,
    pub theme_skin: ThemeSkin,
    pub mojian_accent: MojianAccent,
    pub font_preset: FontPreset,
    pub custom_font_family: String,
    pub font_scale_percent: u16,
    pub body_font_scale_percent: u16,
    pub show_reading_rail: bool,
    #[serde(default = "default_show_titlebar_score_pill")]
    pub show_titlebar_score_pill: bool,
    pub minimize_to_tray: bool,
    pub remember_tabs: bool,
    pub compact_card_density: bool,
    pub card_title_font_size: u8,
    pub show_topic_avatar: bool,
    pub show_topic_author_name: bool,
    pub show_topic_created_time: bool,
    pub show_topic_tags: bool,
    pub show_topic_category: bool,
    pub show_topic_stats_replies: bool,
    pub show_topic_stats_likes: bool,
    pub show_topic_stats_views: bool,
    pub show_topic_excerpt: bool,
    pub auto_jump_last_read: bool,
    pub docked_composer: bool,
    pub composer_auto_save_draft: bool,
    pub display_pangu_spacing: bool,
    pub open_external_links_in_webview: bool,
    pub auto_fetch_topic_updates: bool,
    pub show_filtered_notice: bool,
    pub clipboard_link_detection: bool,
    pub clear_cache_on_exit: bool,
    #[serde(default = "default_media_cache_max_mb")]
    pub media_cache_max_mb: u32,
    pub anonymous_share_links: bool,
    pub auto_report_read_timings: bool,
    pub windows_toast_enabled: bool,
    pub windows_toast_for_notifications: bool,
    pub windows_toast_for_chat: bool,
    pub blocked_keywords: Vec<String>,
    pub blocked_usernames: Vec<String>,
    pub proxy_enabled: bool,
    pub proxy_url: String,
    pub auto_cf_verify: bool,
    pub auto_load_on_startup: bool,
    pub ai_drawer_auto_hide_reading_rail: bool,
    pub ai_assistant: AiAssistantSettings,
    pub update_check_on_startup: bool,
    pub update_repo: String,
    pub update_mirror_prefix: String,
    pub network_max_concurrent: u32,
    pub network_max_per_window: u32,
    pub network_window_seconds: u32,
    pub log_level: LogLevelPreference,
    pub pinned_quick_category_ids: Option<Vec<u32>>,
    pub active_site: ForumSite,
    pub site_pinned_quick_category_ids: BTreeMap<String, Vec<u32>>,
    pub shortcut_search: String,
    pub shortcut_refresh: String,
    pub shortcut_new_topic: String,
    pub shortcut_reply: String,
    pub shortcut_next_topic: String,
    pub shortcut_prev_topic: String,
    pub shortcut_close_tab: String,
    pub shortcut_open_settings: String,
    pub shortcut_toggle_rail: String,
    pub shortcut_pin_tab: String,
    pub shortcut_scroll_top: String,
    pub shortcut_scroll_bottom: String,
    pub shortcut_like_topic: String,
    pub shortcut_bookmark_topic: String,
    pub shortcut_toggle_theme: String,
}

impl Default for AppSettings {
    fn default() -> Self {
        Self {
            dark_mode: false,
            theme_mode: None,
            pure_black_dark: false,
            theme_skin: ThemeSkin::Claude,
            mojian_accent: MojianAccent::Cinnabar,
            font_preset: FontPreset::WenkaiScreen,
            custom_font_family: String::new(),
            font_scale_percent: 100,
            body_font_scale_percent: 100,
            show_reading_rail: true,
            show_titlebar_score_pill: true,
            minimize_to_tray: false,
            remember_tabs: true,
            compact_card_density: true,
            card_title_font_size: 15,
            show_topic_avatar: true,
            show_topic_author_name: true,
            show_topic_created_time: true,
            show_topic_tags: true,
            show_topic_category: true,
            show_topic_stats_replies: true,
            show_topic_stats_likes: true,
            show_topic_stats_views: true,
            show_topic_excerpt: false,
            auto_jump_last_read: true,
            docked_composer: true,
            composer_auto_save_draft: true,
            display_pangu_spacing: false,
            open_external_links_in_webview: false,
            auto_fetch_topic_updates: true,
            show_filtered_notice: true,
            clipboard_link_detection: true,
            clear_cache_on_exit: false,
            media_cache_max_mb: default_media_cache_max_mb(),
            anonymous_share_links: false,
            auto_report_read_timings: true,
            windows_toast_enabled: true,
            windows_toast_for_notifications: true,
            windows_toast_for_chat: true,
            blocked_keywords: Vec::new(),
            blocked_usernames: Vec::new(),
            proxy_enabled: false,
            proxy_url: String::new(),
            auto_cf_verify: true,
            auto_load_on_startup: false,
            ai_drawer_auto_hide_reading_rail: false,
            ai_assistant: AiAssistantSettings::default(),
            update_check_on_startup: true,
            update_repo: "liansishen/linuxdo-desktop".to_string(),
            update_mirror_prefix: String::new(),
            network_max_concurrent: 3,
            network_max_per_window: 6,
            network_window_seconds: 3,
            log_level: LogLevelPreference::Info,
            pinned_quick_category_ids: None,
            active_site: ForumSite::LinuxDo,
            site_pinned_quick_category_ids: BTreeMap::new(),
            shortcut_search: "Ctrl+F".to_string(),
            shortcut_refresh: "Ctrl+R".to_string(),
            shortcut_new_topic: "Ctrl+N".to_string(),
            shortcut_reply: "R".to_string(),
            shortcut_next_topic: "J".to_string(),
            shortcut_prev_topic: "K".to_string(),
            shortcut_close_tab: "Ctrl+W".to_string(),
            shortcut_open_settings: "Ctrl+,".to_string(),
            shortcut_toggle_rail: "Ctrl+B".to_string(),
            shortcut_pin_tab: "Ctrl+Shift+P".to_string(),
            shortcut_scroll_top: "G".to_string(),
            shortcut_scroll_bottom: "Shift+G".to_string(),
            shortcut_like_topic: "L".to_string(),
            shortcut_bookmark_topic: "B".to_string(),
            shortcut_toggle_theme: "Ctrl+Shift+T".to_string(),
        }
    }
}

/// 导出配置备份包版本号。
pub const SETTINGS_BACKUP_VERSION: u32 = 1;

/// 设置导入/导出 JSON 信封。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SettingsBackupEnvelope {
    pub version: u32,
    pub exported_at_utc: String,
    pub settings: AppSettings,
}

impl AppSettings {
    /// 返回生效的主题模式偏好；若旧版配置尚未写入 `theme_mode`，自动依据 `dark_mode` 迁移。
    pub fn effective_theme_mode(&self) -> ThemeModePreference {
        self.theme_mode.unwrap_or(if self.dark_mode {
            ThemeModePreference::Dark
        } else {
            ThemeModePreference::Light
        })
    }

    /// 规范化所有数值范围与列表空白项。
    pub fn normalized(&self) -> Self {
        let mut out = self.clone();
        out.font_scale_percent = out.font_scale_percent.clamp(80, 150);
        out.body_font_scale_percent = out.body_font_scale_percent.clamp(80, 150);
        out.card_title_font_size = out.card_title_font_size.clamp(13, 18);
        out.ai_assistant.temperature_x100 = out.ai_assistant.temperature_x100.clamp(0, 200);
        out.ai_assistant.max_tokens = out.ai_assistant.max_tokens.clamp(256, 16384);
        out.ai_assistant.base_url = out.ai_assistant.base_url.trim().trim_end_matches('/').to_string();
        if out.ai_assistant.base_url.is_empty() {
            out.ai_assistant.base_url = out.ai_assistant.provider.default_base_url().to_string();
        }
        out.ai_assistant.model = out.ai_assistant.model.trim().to_string();
        if out.ai_assistant.model.is_empty() {
            out.ai_assistant.model = out.ai_assistant.provider.default_model().to_string();
        }
        out.ai_assistant.system_prompt = out.ai_assistant.system_prompt.trim().to_string();
        if out.ai_assistant.system_prompt.is_empty() {
            out.ai_assistant.system_prompt = AiAssistantSettings::default().system_prompt;
        }
        out.update_repo = out.update_repo.trim().to_string();
        if out.update_repo.is_empty() {
            out.update_repo = "liansishen/linuxdo-desktop".to_string();
        }
        out.update_mirror_prefix = out.update_mirror_prefix.trim().to_string();
        out.network_max_concurrent = out.network_max_concurrent.clamp(1, 10);
        out.network_max_per_window = out.network_max_per_window.clamp(2, 30);
        out.network_window_seconds = out.network_window_seconds.clamp(1, 10);
        out.media_cache_max_mb = out.media_cache_max_mb.clamp(50, 2048);
        out.custom_font_family = out.custom_font_family.trim().to_string();
        out.proxy_url = out.proxy_url.trim().to_string();
        out.blocked_keywords = out
            .blocked_keywords
            .iter()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect();
        out.blocked_usernames = out
            .blocked_usernames
            .iter()
            .map(|s| s.trim().trim_start_matches('@').to_string())
            .filter(|s| !s.is_empty())
            .collect();
        if let Some(ids) = out.pinned_quick_category_ids.as_mut() {
            let mut deduped = Vec::with_capacity(ids.len());
            for id in ids.iter().copied() {
                if id > 0 && !deduped.contains(&id) {
                    deduped.push(id);
                }
            }
            *ids = deduped;
        }
        for ids in out.site_pinned_quick_category_ids.values_mut() {
            let mut deduped = Vec::with_capacity(ids.len());
            for id in ids.iter().copied() {
                if id > 0 && !deduped.contains(&id) {
                    deduped.push(id);
                }
            }
            *ids = deduped;
        }

        let defaults = Self::default();
        let pairs: [(&mut String, String); 15] = [
            (&mut out.shortcut_search, defaults.shortcut_search),
            (&mut out.shortcut_refresh, defaults.shortcut_refresh),
            (&mut out.shortcut_new_topic, defaults.shortcut_new_topic),
            (&mut out.shortcut_reply, defaults.shortcut_reply),
            (&mut out.shortcut_next_topic, defaults.shortcut_next_topic),
            (&mut out.shortcut_prev_topic, defaults.shortcut_prev_topic),
            (&mut out.shortcut_close_tab, defaults.shortcut_close_tab),
            (&mut out.shortcut_open_settings, defaults.shortcut_open_settings),
            (&mut out.shortcut_toggle_rail, defaults.shortcut_toggle_rail),
            (&mut out.shortcut_pin_tab, defaults.shortcut_pin_tab),
            (&mut out.shortcut_scroll_top, defaults.shortcut_scroll_top),
            (&mut out.shortcut_scroll_bottom, defaults.shortcut_scroll_bottom),
            (&mut out.shortcut_like_topic, defaults.shortcut_like_topic),
            (&mut out.shortcut_bookmark_topic, defaults.shortcut_bookmark_topic),
            (&mut out.shortcut_toggle_theme, defaults.shortcut_toggle_theme),
        ];
        for (target, fallback) in pairs {
            if target.trim().is_empty() {
                *target = fallback;
            }
        }
        // 历史版本默认使用 Ctrl+K 打开命令面板；命令面板移除后自动迁移为 Ctrl+F。
        if out.shortcut_search.trim().eq_ignore_ascii_case("Ctrl+K") {
            out.shortcut_search = "Ctrl+F".to_string();
        }
        out
    }

    /// 如果代理已启用且配置了地址，返回规范化的代理 URL。
    pub fn active_proxy_url(&self) -> Option<&str> {
        if !self.proxy_enabled {
            return None;
        }
        let url = self.proxy_url.trim();
        if url.is_empty() { None } else { Some(url) }
    }

    /// 读取指定站点的左侧置顶快捷板块 ID 列表（兼容 LINUX DO 历史字段）。
    pub fn pinned_quick_categories_for_site(&self, site: ForumSite) -> Option<Vec<u32>> {
        if site.is_linux_do() {
            self.pinned_quick_category_ids.clone()
        } else {
            self.site_pinned_quick_category_ids.get(site.id()).cloned()
        }
    }

    /// 更新指定站点的左侧置顶快捷板块 ID 列表（传 `None` 时恢复该站点默认快捷列表）。
    pub fn set_pinned_quick_categories_for_site(
        &mut self,
        site: ForumSite,
        ids: Option<Vec<u32>>,
    ) {
        if site.is_linux_do() {
            self.pinned_quick_category_ids = ids;
        } else {
            match ids {
                Some(list) => {
                    self.site_pinned_quick_category_ids
                        .insert(site.id().to_string(), list);
                }
                None => {
                    self.site_pinned_quick_category_ids.remove(site.id());
                }
            }
        }
    }
}

/// 将当前设置序列化为带版本信封的格式化 JSON。
pub fn export_settings_backup_json(settings: &AppSettings) -> Result<String> {
    let envelope = SettingsBackupEnvelope {
        version: SETTINGS_BACKUP_VERSION,
        exported_at_utc: chrono::Utc::now().to_rfc3339(),
        settings: settings.normalized(),
    };
    Ok(serde_json::to_string_pretty(&envelope)?)
}

/// 从备份 JSON 导入设置（同时兼容带 `SettingsBackupEnvelope` 信封格式和裸 `AppSettings` JSON）。
pub fn import_settings_backup_json(raw: &str) -> Result<AppSettings> {
    let trimmed = raw.trim();
    if let Ok(envelope) = serde_json::from_str::<SettingsBackupEnvelope>(trimmed) {
        return Ok(envelope.settings.normalized());
    }
    let direct: AppSettings = serde_json::from_str(trimmed)?;
    Ok(direct.normalized())
}

#[cfg(test)]
mod extended_settings_tests {
    use super::{
        AppSettings, LogLevelPreference, ThemeModePreference, export_settings_backup_json,
        import_settings_backup_json,
    };

    #[test]
    fn missing_fields_fall_back_to_sensible_defaults() {
        let minimal = r#"{"dark_mode":true,"font_scale_percent":220,"card_title_font_size":99}"#;
        let parsed: AppSettings = serde_json::from_str(minimal).expect("反序列化最小 JSON");
        let norm = parsed.normalized();
        assert!(norm.dark_mode);
        assert_eq!(norm.effective_theme_mode(), ThemeModePreference::Dark);
        assert_eq!(norm.font_scale_percent, 150);
        assert_eq!(norm.body_font_scale_percent, 100);
        assert_eq!(norm.card_title_font_size, 18);
        assert!(norm.auto_jump_last_read);
        assert!(norm.docked_composer);
        assert!(norm.composer_auto_save_draft);
        assert_eq!(norm.network_max_concurrent, 3);
        assert_eq!(norm.network_max_per_window, 6);
        assert_eq!(norm.network_window_seconds, 3);
        assert_eq!(norm.log_level, LogLevelPreference::Info);
        assert!(norm.windows_toast_enabled);
        assert!(!norm.auto_load_on_startup);
        assert!(!norm.ai_drawer_auto_hide_reading_rail);
        assert!(norm.auto_fetch_topic_updates);
        assert!(norm.clipboard_link_detection);
        assert!(!norm.display_pangu_spacing);
        assert_eq!(norm.shortcut_search, "Ctrl+F");
        assert_eq!(norm.shortcut_toggle_rail, "Ctrl+B");
        assert_eq!(norm.shortcut_scroll_bottom, "Shift+G");
    }

    #[test]
    fn backup_export_and_import_round_trip() {
        let original = AppSettings {
            dark_mode: true,
            theme_mode: Some(ThemeModePreference::System),
            pure_black_dark: true,
            custom_font_family: "  JetBrains Mono ".to_string(),
            body_font_scale_percent: 60,
            card_title_font_size: 8,
            blocked_keywords: vec![" 广告 ".to_string(), "".to_string()],
            blocked_usernames: vec!["@spammer".to_string()],
            proxy_enabled: true,
            proxy_url: " socks5://127.0.0.1:1080 ".to_string(),
            log_level: LogLevelPreference::Debug,
            ..Default::default()
        };
        let exported = export_settings_backup_json(&original).expect("导出配置");
        let imported = import_settings_backup_json(&exported).expect("导入配置");
        assert_eq!(imported.effective_theme_mode(), ThemeModePreference::System);
        assert!(imported.pure_black_dark);
        assert_eq!(imported.card_title_font_size, 13);
        assert_eq!(imported.custom_font_family, "JetBrains Mono");
        assert_eq!(imported.body_font_scale_percent, 80);
        assert_eq!(imported.blocked_keywords, vec!["广告"]);
        assert_eq!(imported.log_level, LogLevelPreference::Debug);

        let warn_parsed = serde_json::from_str::<AppSettings>(r#"{"log_level":"warn"}"#)
            .expect("反序列化 snake_case 日志等级")
            .normalized();
        assert_eq!(warn_parsed.log_level, LogLevelPreference::Warn);

        let legacy_migrated = serde_json::from_str::<AppSettings>(
            r#"{"smooth_scroll_enabled":true,"smooth_scroll_damping_percent":99,"shortcut_search":"Ctrl+K"}"#,
        )
        .expect("兼容旧版平滑滚动与 Ctrl+K 配置 JSON")
        .normalized();
        assert_eq!(legacy_migrated.shortcut_search, "Ctrl+F");
        assert!(!legacy_migrated.ai_drawer_auto_hide_reading_rail);
        assert_eq!(legacy_migrated.media_cache_max_mb, 300);

        let too_small_cache = AppSettings {
            media_cache_max_mb: 10,
            ..Default::default()
        }
        .normalized();
        assert_eq!(too_small_cache.media_cache_max_mb, 50);
        let too_large_cache = AppSettings {
            media_cache_max_mb: 9999,
            ..Default::default()
        }
        .normalized();
        assert_eq!(too_large_cache.media_cache_max_mb, 2048);

        assert_eq!(imported.blocked_usernames, vec!["spammer"]);
        assert_eq!(imported.active_proxy_url(), Some("socks5://127.0.0.1:1080"));
    }
}

/// 从指定路径读取设置；文件不存在时返回默认值。
pub fn load_settings_from(path: &Path) -> Result<AppSettings> {
    if !path.exists() {
        return Ok(AppSettings::default());
    }
    let raw = fs::read_to_string(path)
        .with_context(|| format!("读取配置文件失败: {}", path.display()))?;
    let parsed: AppSettings = serde_json::from_str(&raw)
        .with_context(|| format!("解析配置文件失败: {}", path.display()))?;
    Ok(parsed.normalized())
}

/// 将设置原子写入指定路径（供不持共享用户存储租约的隔离单元测试使用）。
pub fn save_settings_to(path: &Path, settings: &AppSettings) -> Result<()> {
    let normalized = settings.normalized();
    let json = serde_json::to_string_pretty(&normalized).context("序列化桌面偏好设置失败")?;
    atomic_write_file_same_dir(path, json.as_bytes())
}

/// 在已持有效共享写许可与用户级短事务锁的前提下，原子写入指定配置路径。
pub fn save_settings_to_with_permit(
    path: &Path,
    settings: &AppSettings,
    permit: &WritePermit<'_>,
) -> Result<()> {
    permit.with_tx_lock(|| save_settings_to(path, settings))
}

/// 从默认路径读取偏好设置。
pub fn load_settings() -> Result<AppSettings> {
    load_settings_from(&settings_file_path())
}

/// 在已持有效写许可与短事务锁前提下，将设置原子保存到租约所属稳定根目录。
pub fn save_settings_with_permit(
    settings: &AppSettings,
    permit: &WritePermit<'_>,
) -> Result<()> {
    let path = permit.root().join("settings.json");
    save_settings_to_with_permit(&path, settings, permit)
}

/// 兼容旧接口：保存偏好设置到默认路径（Batch 2 迁至 `save_settings_with_permit`）。
pub fn save_settings(settings: &AppSettings) -> Result<()> {
    save_settings_to(&settings_file_path(), settings)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_roundtrip_preserves_values_and_clamps_scale() {
        let dir = std::env::temp_dir().join(format!("linuxdo_settings_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let path = dir.join("settings.json");

        assert_eq!(load_settings_from(&path).unwrap(), AppSettings::default());

        let custom = AppSettings {
            dark_mode: true,
            font_preset: FontPreset::YaHei,
            font_scale_percent: 115,
            show_reading_rail: false,
            minimize_to_tray: true,
            remember_tabs: false,
            ..Default::default()
        };
        save_settings_to(&path, &custom).unwrap();
        let reloaded = load_settings_from(&path).unwrap();
        assert_eq!(reloaded, custom);

        let dirty = AppSettings {
            ai_assistant: AiAssistantSettings {
                provider: AiProviderKind::Anthropic,
                base_url: " https://api.anthropic.com/ ".to_string(),
                model: "   ".to_string(),
                system_prompt: String::new(),
                temperature_x100: 250,
                max_tokens: 100,
            },
            theme_skin: ThemeSkin::Mojian,
            mojian_accent: MojianAccent::Indigo,
            update_repo: "  ".to_string(),
            update_mirror_prefix: " https://ghfast.top ".to_string(),
            ..Default::default()
        }
        .normalized();
        assert_eq!(dirty.ai_assistant.base_url, "https://api.anthropic.com");
        assert_eq!(dirty.ai_assistant.model, "claude-3-7-sonnet-latest");
        assert_eq!(dirty.ai_assistant.temperature_x100, 200);
        assert_eq!(dirty.ai_assistant.max_tokens, 256);
        assert_eq!(dirty.theme_skin, ThemeSkin::Mojian);
        assert_eq!(dirty.mojian_accent, MojianAccent::Indigo);
        assert_eq!(dirty.update_repo, "liansishen/linuxdo-desktop");
        assert_eq!(dirty.update_mirror_prefix, "https://ghfast.top");

        // 校验缺失新字段的历史 JSON 反序列化兼容默认开启顶栏积分胶囊
        let legacy_json = r#"{"dark_mode":false,"font_scale_percent":100}"#;
        let legacy_parsed: AppSettings = serde_json::from_str(legacy_json).unwrap();
        assert!(legacy_parsed.show_titlebar_score_pill);

        let _ = fs::remove_dir_all(&dir);
    }
}
