//! GitHub Releases 版本对比、加速镜像处理与安装包/便携版资产解析。

use std::cmp::Ordering;

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Release 中的单个下载资产。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReleaseAsset {
    pub name: String,
    pub download_url: String,
    pub size: u64,
}

/// 版本检查返回结果。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReleaseCheckResult {
    pub current_version: String,
    pub latest_version: String,
    pub has_update: bool,
    pub tag_name: String,
    pub title: String,
    pub body: String,
    pub html_url: String,
    pub published_at: String,
    pub installer_asset: Option<ReleaseAsset>,
    pub portable_asset: Option<ReleaseAsset>,
}

fn split_semver_parts(raw: &str) -> ((u64, u64, u64), Option<String>) {
    let trimmed = raw.trim().trim_start_matches(['v', 'V']);
    let without_build = trimmed.split('+').next().unwrap_or(trimmed);
    let (core, pre) = match without_build.split_once('-') {
        Some((c, p)) => (c, Some(p.trim().to_ascii_lowercase())),
        None => (without_build, None),
    };
    let mut nums = core
        .split('.')
        .map(|seg| seg.trim().parse::<u64>().unwrap_or(0));
    let major = nums.next().unwrap_or(0);
    let minor = nums.next().unwrap_or(0);
    let patch = nums.next().unwrap_or(0);
    ((major, minor, patch), pre.filter(|s| !s.is_empty()))
}

/// 按语义化版本比较 `a` 与 `b`（支持前导 `v` 与可选 `-prerelease` 后缀）。
pub fn compare_semver(a: &str, b: &str) -> Ordering {
    let (va, pre_a) = split_semver_parts(a);
    let (vb, pre_b) = split_semver_parts(b);
    match va.cmp(&vb) {
        Ordering::Equal => match (pre_a, pre_b) {
            (None, None) => Ordering::Equal,
            (None, Some(_)) => Ordering::Greater,
            (Some(_), None) => Ordering::Less,
            (Some(pa), Some(pb)) => pa.cmp(&pb),
        },
        ord => ord,
    }
}

/// 判断 `latest` 是否严格新于 `current`。
pub fn is_newer_version(current: &str, latest: &str) -> bool {
    compare_semver(latest, current) == Ordering::Greater
}

/// 若配置了 GitHub 下载加速镜像前缀，则拼接原始 URL（已含或为空时保持原样）。
pub fn apply_github_mirror(url: &str, mirror_prefix: &str) -> String {
    let clean_url = url.trim();
    let prefix = mirror_prefix.trim();
    if clean_url.is_empty() || prefix.is_empty() {
        return clean_url.to_string();
    }
    let normalized_prefix = format!("{}/", prefix.trim_end_matches('/'));
    if clean_url.starts_with(&normalized_prefix) {
        clean_url.to_string()
    } else {
        format!("{normalized_prefix}{clean_url}")
    }
}

/// 解析 GitHub `/releases/latest` JSON 并匹配 Windows `.exe` 安装包与 `.zip` 便携版资产。
pub fn parse_github_release_json(
    current_version: &str,
    json: &str,
    mirror_prefix: &str,
) -> Result<ReleaseCheckResult> {
    let val: Value = serde_json::from_str(json).context("解析 GitHub Release JSON 失败")?;
    let tag_name = val
        .get("tag_name")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .trim()
        .to_string();
    if tag_name.is_empty() {
        anyhow::bail!("Release 响应缺少有效的 tag_name");
    }
    let latest_version = tag_name.trim_start_matches(['v', 'V']).to_string();
    let title = val
        .get("name")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| tag_name.clone());
    let body = val
        .get("body")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .trim()
        .to_string();
    let html_url = val
        .get("html_url")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .trim()
        .to_string();
    let published_at = val
        .get("published_at")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .trim()
        .to_string();

    let mut installer_asset: Option<ReleaseAsset> = None;
    let mut portable_asset: Option<ReleaseAsset> = None;

    if let Some(assets) = val.get("assets").and_then(|v| v.as_array()) {
        for item in assets {
            let Some(name) = item
                .get("name")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
            else {
                continue;
            };
            let Some(raw_url) = item
                .get("browser_download_url")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
            else {
                continue;
            };
            let size = item.get("size").and_then(|v| v.as_u64()).unwrap_or(0);
            let lower = name.to_ascii_lowercase();
            let asset = ReleaseAsset {
                name: name.to_string(),
                download_url: apply_github_mirror(raw_url, mirror_prefix),
                size,
            };
            if lower.ends_with(".exe") && installer_asset.is_none() {
                installer_asset = Some(asset);
            } else if lower.ends_with(".zip") && portable_asset.is_none() {
                portable_asset = Some(asset);
            }
        }
    }

    Ok(ReleaseCheckResult {
        current_version: current_version.trim_start_matches(['v', 'V']).to_string(),
        latest_version: latest_version.clone(),
        has_update: is_newer_version(current_version, &latest_version),
        tag_name,
        title,
        body,
        html_url,
        published_at,
        installer_asset,
        portable_asset,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compares_semver_and_detects_newer_versions() {
        assert_eq!(compare_semver("v0.1.0", "0.1.0"), Ordering::Equal);
        assert!(is_newer_version("0.1.0", "v0.2.0"));
        assert!(is_newer_version("0.2.0-beta.1", "0.2.0"));
        assert!(!is_newer_version("0.2.0", "0.1.9"));
        assert!(!is_newer_version("0.2.0", "0.2.0-rc.1"));
    }

    #[test]
    fn parses_github_release_and_applies_mirror() {
        let json = r#"{
            "tag_name": "v0.3.0",
            "name": "Linux.do Desktop v0.3.0",
            "body": "- 新增 AI 助手\n- 新增多主题皮肤",
            "html_url": "https://github.com/liansishen/linuxdo-desktop/releases/tag/v0.3.0",
            "published_at": "2026-12-01T10:00:00Z",
            "assets": [
                {
                    "name": "linuxdo-desktop-v0.3.0-windows-x64-portable.zip",
                    "browser_download_url": "https://github.com/liansishen/linuxdo-desktop/releases/download/v0.3.0/linuxdo-desktop-v0.3.0-windows-x64-portable.zip",
                    "size": 12345678
                },
                {
                    "name": "linuxdo-desktop-v0.3.0-windows-x64-setup.exe",
                    "browser_download_url": "https://github.com/liansishen/linuxdo-desktop/releases/download/v0.3.0/linuxdo-desktop-v0.3.0-windows-x64-setup.exe",
                    "size": 15000000
                }
            ]
        }"#;

        let res = parse_github_release_json("0.2.0", json, "https://ghfast.top").unwrap();
        assert!(res.has_update);
        assert_eq!(res.latest_version, "0.3.0");
        assert_eq!(
            res.installer_asset.as_ref().unwrap().download_url,
            "https://ghfast.top/https://github.com/liansishen/linuxdo-desktop/releases/download/v0.3.0/linuxdo-desktop-v0.3.0-windows-x64-setup.exe"
        );
        assert_eq!(
            res.portable_asset.as_ref().unwrap().name,
            "linuxdo-desktop-v0.3.0-windows-x64-portable.zip"
        );
    }
}
