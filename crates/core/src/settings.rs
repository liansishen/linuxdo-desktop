//! 桌面偏好设置持久化（主题、字体预设、字号缩放、阅读轨与托盘偏好）。

use std::{fs, path::Path};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

use crate::paths::settings_file_path;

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

/// 持久化桌面端偏好设置。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct AppSettings {
    pub dark_mode: bool,
    pub font_preset: FontPreset,
    pub custom_font_family: String,
    pub font_scale_percent: u16,
    pub body_font_scale_percent: u16,
    pub show_reading_rail: bool,
    pub minimize_to_tray: bool,
    pub remember_tabs: bool,
    pub compact_card_density: bool,
    pub show_topic_avatar: bool,
    pub show_topic_tags: bool,
    pub show_topic_category: bool,
    pub auto_jump_last_read: bool,
    pub docked_composer: bool,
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
    pub pinned_quick_category_ids: Option<Vec<u32>>,
    pub shortcut_search: String,
    pub shortcut_refresh: String,
    pub shortcut_new_topic: String,
    pub shortcut_reply: String,
    pub shortcut_next_topic: String,
    pub shortcut_prev_topic: String,
    pub shortcut_close_tab: String,
    pub shortcut_open_settings: String,
}

impl Default for AppSettings {
    fn default() -> Self {
        Self {
            dark_mode: false,
            font_preset: FontPreset::WenkaiScreen,
            custom_font_family: String::new(),
            font_scale_percent: 100,
            body_font_scale_percent: 100,
            show_reading_rail: true,
            minimize_to_tray: false,
            remember_tabs: true,
            compact_card_density: true,
            show_topic_avatar: true,
            show_topic_tags: true,
            show_topic_category: true,
            auto_jump_last_read: true,
            docked_composer: true,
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
            pinned_quick_category_ids: None,
            shortcut_search: "Ctrl+K".to_string(),
            shortcut_refresh: "Ctrl+R".to_string(),
            shortcut_new_topic: "Ctrl+N".to_string(),
            shortcut_reply: "R".to_string(),
            shortcut_next_topic: "J".to_string(),
            shortcut_prev_topic: "K".to_string(),
            shortcut_close_tab: "Ctrl+W".to_string(),
            shortcut_open_settings: "Ctrl+,".to_string(),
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
    /// 规范化所有数值范围与列表空白项。
    pub fn normalized(&self) -> Self {
        let mut out = self.clone();
        out.font_scale_percent = out.font_scale_percent.clamp(80, 150);
        out.body_font_scale_percent = out.body_font_scale_percent.clamp(80, 150);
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

        let defaults = Self::default();
        if out.shortcut_search.trim().is_empty() {
            out.shortcut_search = defaults.shortcut_search;
        }
        if out.shortcut_refresh.trim().is_empty() {
            out.shortcut_refresh = defaults.shortcut_refresh;
        }
        if out.shortcut_new_topic.trim().is_empty() {
            out.shortcut_new_topic = defaults.shortcut_new_topic;
        }
        if out.shortcut_reply.trim().is_empty() {
            out.shortcut_reply = defaults.shortcut_reply;
        }
        if out.shortcut_next_topic.trim().is_empty() {
            out.shortcut_next_topic = defaults.shortcut_next_topic;
        }
        if out.shortcut_prev_topic.trim().is_empty() {
            out.shortcut_prev_topic = defaults.shortcut_prev_topic;
        }
        if out.shortcut_close_tab.trim().is_empty() {
            out.shortcut_close_tab = defaults.shortcut_close_tab;
        }
        if out.shortcut_open_settings.trim().is_empty() {
            out.shortcut_open_settings = defaults.shortcut_open_settings;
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
    use super::{AppSettings, export_settings_backup_json, import_settings_backup_json};

    #[test]
    fn missing_fields_fall_back_to_sensible_defaults() {
        let minimal = r#"{"dark_mode":true,"font_scale_percent":220}"#;
        let parsed: AppSettings = serde_json::from_str(minimal).expect("反序列化最小 JSON");
        let norm = parsed.normalized();
        assert!(norm.dark_mode);
        assert_eq!(norm.font_scale_percent, 150);
        assert_eq!(norm.body_font_scale_percent, 100);
        assert!(norm.auto_jump_last_read);
        assert!(norm.docked_composer);
        assert!(norm.windows_toast_enabled);
        assert!(!norm.auto_load_on_startup);
        assert_eq!(norm.shortcut_search, "Ctrl+K");
    }

    #[test]
    fn backup_export_and_import_round_trip() {
        let original = AppSettings {
            dark_mode: true,
            custom_font_family: "  JetBrains Mono ".to_string(),
            body_font_scale_percent: 60,
            blocked_keywords: vec![" 广告 ".to_string(), "".to_string()],
            blocked_usernames: vec!["@spammer".to_string()],
            proxy_enabled: true,
            proxy_url: " socks5://127.0.0.1:1080 ".to_string(),
            ..Default::default()
        };
        let exported = export_settings_backup_json(&original).expect("导出配置");
        let imported = import_settings_backup_json(&exported).expect("导入配置");
        assert_eq!(imported.custom_font_family, "JetBrains Mono");
        assert_eq!(imported.body_font_scale_percent, 80);
        assert_eq!(imported.blocked_keywords, vec!["广告"]);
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

/// 将设置原子写入指定路径。
pub fn save_settings_to(path: &Path, settings: &AppSettings) -> Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .with_context(|| format!("创建配置目录失败: {}", parent.display()))?;
    }
    let normalized = settings.normalized();
    let json = serde_json::to_string_pretty(&normalized).context("序列化桌面偏好设置失败")?;
    let tmp = path.with_extension("json.tmp");
    fs::write(&tmp, json.as_bytes())
        .with_context(|| format!("写入临时配置失败: {}", tmp.display()))?;
    fs::rename(&tmp, path)
        .with_context(|| format!("替换配置文件失败: {}", path.display()))?;
    Ok(())
}

/// 从默认路径读取偏好设置。
pub fn load_settings() -> Result<AppSettings> {
    load_settings_from(&settings_file_path())
}

/// 保存偏好设置到默认路径。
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

        let _ = fs::remove_dir_all(&dir);
    }
}
