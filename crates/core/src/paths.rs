//! 应用本地数据目录与持久化路径管理。

use std::path::{Path, PathBuf};

use anyhow::{Result, bail};

use crate::site::ForumSite;

/// 返回稳定用户持久化存储根目录（失败时不回退到系统临时目录，防止写入降级到共享临时位置）。
pub fn stable_user_storage_root_from(local_dir: Option<PathBuf>) -> Result<PathBuf> {
    let Some(dir) = local_dir.filter(|p| !p.as_os_str().is_empty()) else {
        bail!("无法获取系统本地应用数据目录（LocalAppData），拒绝回退到临时目录");
    };
    Ok(dir.join("linuxdo-desktop"))
}

/// 返回当前系统的稳定用户持久化存储根目录；若无法解析系统本地数据目录则返回错误。
pub fn stable_user_storage_root() -> Result<PathBuf> {
    stable_user_storage_root_from(dirs::data_local_dir())
}

/// 返回指定存储根目录下的唯一写入者租约文件路径。
pub fn user_storage_writer_lease_path_in(root: &Path) -> PathBuf {
    root.join("user_storage_writer.lease")
}

/// 返回指定存储根目录下的跨进程短事务锁文件路径。
pub fn user_storage_tx_lock_path_in(root: &Path) -> PathBuf {
    root.join("user_storage_tx.lock")
}

/// 返回指定存储根目录下的 WebView2 UDF 状态注册表目录路径。
pub fn udf_registry_dir_in(root: &Path) -> PathBuf {
    root.join("webview2_udf_registry")
}

/// 返回应用在本地 AppData 下的根目录。
pub fn app_data_dir() -> PathBuf {
    dirs::data_local_dir()
        .unwrap_or_else(std::env::temp_dir)
        .join("linuxdo-desktop")
}

/// 返回指定站点的 WebView2 用户数据目录（各站点独立隔离，保留 LinuxDo 默认路径兼容性）。
pub fn webview2_user_data_dir_for_site(site: ForumSite) -> PathBuf {
    match site {
        ForumSite::LinuxDo => app_data_dir().join("webview2"),
        ForumSite::IdcFlare => app_data_dir().join("webview2_idcflare"),
    }
}

/// 返回默认站点 WebView2 用户数据目录。
pub fn webview2_user_data_dir() -> PathBuf {
    webview2_user_data_dir_for_site(ForumSite::LinuxDo)
}

/// 返回媒体与图片磁盘缓存目录。
pub fn media_cache_dir() -> PathBuf {
    app_data_dir().join("media_cache")
}

/// 返回本地诊断日志目录。
pub fn logs_dir() -> PathBuf {
    app_data_dir().join("logs")
}

/// 返回指定存储根目录下本地设备 CA 证书目录（存放 per-device `ca.crt` / `ca.key`）。
pub fn doh_ca_dir_in(root: &Path) -> PathBuf {
    root.join("doh_ca")
}

/// 返回默认数据目录下的本地设备 CA 证书目录。
pub fn doh_ca_dir() -> PathBuf {
    doh_ca_dir_in(&app_data_dir())
}

/// 返回指定存储根目录下 Cloudflare 优选状态持久化文件。
pub fn doh_select_state_path_in(root: &Path) -> PathBuf {
    root.join("doh_select_state.json")
}

/// 返回默认数据目录下的 Cloudflare 优选状态持久化文件。
pub fn doh_select_state_path() -> PathBuf {
    doh_select_state_path_in(&app_data_dir())
}

/// 返回客户端偏好设置 JSON 路径。
pub fn settings_file_path() -> PathBuf {
    app_data_dir().join("settings.json")
}

/// 返回指定站点的本地状态（历史、稍后阅读与多账号索引）JSON 路径。
pub fn local_state_file_path_for_site(site: ForumSite) -> PathBuf {
    match site {
        ForumSite::LinuxDo => app_data_dir().join("local_state.json"),
        ForumSite::IdcFlare => app_data_dir().join("local_state_idcflare.json"),
    }
}

/// 返回默认站点本地历史、稍后阅读与多账号索引状态 JSON 路径。
pub fn local_state_file_path() -> PathBuf {
    local_state_file_path_for_site(ForumSite::LinuxDo)
}

/// 返回「霞鹜文楷 屏幕阅读版」字体文件路径探测列表（按优先级顺序）。
pub fn wenkai_screen_font_candidates() -> Vec<PathBuf> {
    let mut candidates = Vec::with_capacity(4);
    if let Some(local) = dirs::data_local_dir() {
        candidates.push(
            local
                .join("linuxdo-desktop")
                .join("fonts")
                .join("lxgw-wenkai-screen.ttf"),
        );
    }
    if let Some(config) = dirs::config_dir() {
        candidates.push(
            config
                .join("com.github.molchuan")
                .join("cfluxdo")
                .join("recommended_fonts")
                .join("lxgw-wenkai-screen.ttf"),
        );
    }
    if let Some(local) = dirs::data_local_dir() {
        let win_fonts = local.join("Microsoft").join("Windows").join("Fonts");
        candidates.push(win_fonts.join("LXGWWenKaiGBScreen.ttf"));
        candidates.push(win_fonts.join("LXGWWenKaiScreen.ttf"));
    }
    candidates
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn webview2_dir_is_nested_under_app_data_dir() {
        let root = app_data_dir();
        let wv = webview2_user_data_dir();
        let mc = media_cache_dir();
        let lg = logs_dir();
        let sp = settings_file_path();
        let lp = local_state_file_path();
        assert!(wv.starts_with(&root));
        assert!(wv.ends_with("webview2"));
        assert!(mc.starts_with(&root));
        assert!(mc.ends_with("media_cache"));
        assert!(lg.starts_with(&root));
        assert!(lg.ends_with("logs"));
        assert!(sp.starts_with(&root));
        assert!(lp.starts_with(&root));
        assert_eq!(
            webview2_user_data_dir_for_site(ForumSite::IdcFlare),
            root.join("webview2_idcflare")
        );
        assert_eq!(
            local_state_file_path_for_site(ForumSite::IdcFlare),
            root.join("local_state_idcflare.json")
        );
    }

    #[test]
    fn lists_wenkai_screen_font_candidates() {
        let list = wenkai_screen_font_candidates();
        assert!(!list.is_empty());
        assert!(
            list.iter()
                .any(|p| p.ends_with("lxgw-wenkai-screen.ttf"))
        );
    }

    #[test]
    fn stable_user_storage_root_fails_when_local_dir_is_missing() {
        let err = stable_user_storage_root_from(None).unwrap_err();
        assert!(err.to_string().contains("拒绝回退到临时目录"));

        let empty_err = stable_user_storage_root_from(Some(PathBuf::new())).unwrap_err();
        assert!(empty_err.to_string().contains("拒绝回退到临时目录"));
    }

    #[test]
    fn stable_user_storage_root_and_derived_paths_resolve_under_local_dir() {
        let fake_local = PathBuf::from(r"C:\Users\Alice\AppData\Local");
        let root = stable_user_storage_root_from(Some(fake_local.clone())).unwrap();
        assert_eq!(root, fake_local.join("linuxdo-desktop"));
        assert_ne!(root, std::env::temp_dir().join("linuxdo-desktop"));
        assert_eq!(
            user_storage_writer_lease_path_in(&root),
            root.join("user_storage_writer.lease")
        );
        assert_eq!(
            user_storage_tx_lock_path_in(&root),
            root.join("user_storage_tx.lock")
        );
        assert_eq!(
            udf_registry_dir_in(&root),
            root.join("webview2_udf_registry")
        );
        assert_eq!(doh_ca_dir_in(&root), root.join("doh_ca"));
        assert_eq!(
            doh_select_state_path_in(&root),
            root.join("doh_select_state.json")
        );
    }
}
