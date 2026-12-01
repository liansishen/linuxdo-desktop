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
    pub font_scale_percent: u16,
    pub show_reading_rail: bool,
    pub minimize_to_tray: bool,
    pub remember_tabs: bool,
}

impl Default for AppSettings {
    fn default() -> Self {
        Self {
            dark_mode: false,
            font_preset: FontPreset::WenkaiScreen,
            font_scale_percent: 100,
            show_reading_rail: true,
            minimize_to_tray: false,
            remember_tabs: true,
        }
    }
}

/// 从指定路径读取设置；文件不存在时返回默认值。
pub fn load_settings_from(path: &Path) -> Result<AppSettings> {
    if !path.exists() {
        return Ok(AppSettings::default());
    }
    let raw = fs::read_to_string(path)
        .with_context(|| format!("读取配置文件失败: {}", path.display()))?;
    let mut parsed: AppSettings = serde_json::from_str(&raw)
        .with_context(|| format!("解析配置文件失败: {}", path.display()))?;
    parsed.font_scale_percent = parsed.font_scale_percent.clamp(80, 140);
    Ok(parsed)
}

/// 将设置原子写入指定路径。
pub fn save_settings_to(path: &Path, settings: &AppSettings) -> Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .with_context(|| format!("创建配置目录失败: {}", parent.display()))?;
    }
    let json = serde_json::to_string_pretty(settings).context("序列化桌面偏好设置失败")?;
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
        };
        save_settings_to(&path, &custom).unwrap();
        let reloaded = load_settings_from(&path).unwrap();
        assert_eq!(reloaded, custom);

        let _ = fs::remove_dir_all(&dir);
    }
}
