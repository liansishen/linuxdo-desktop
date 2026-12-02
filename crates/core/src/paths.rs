//! 应用本地数据目录与持久化路径管理。

use std::path::PathBuf;

use crate::site::ForumSite;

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
}
