//! 本地浏览历史、稍后阅读队列与多账号索引持久化。

use std::{
    fs,
    path::Path,
    time::{SystemTime, UNIX_EPOCH},
};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

use crate::{
    paths::{local_state_file_path, local_state_file_path_for_site},
    site::ForumSite,
};

/// 本地浏览历史和稍后阅读默认最大保留条目数。
pub const MAX_LOCAL_ENTRIES: usize = 100;

/// 本地全站搜索历史默认最大保留条目数。
pub const MAX_SEARCH_HISTORY: usize = 20;

/// 单条本地浏览历史记录。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HistoryEntry {
    pub topic_id: u64,
    pub title: String,
    pub slug: String,
    pub category_id: u32,
    pub visited_at_epoch: i64,
}

/// 单条稍后阅读话题条目。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReadLaterItem {
    pub topic_id: u64,
    pub title: String,
    pub slug: String,
    pub added_at_epoch: i64,
}

/// 本地多账号档案槽位描述（具体令牌与 Cookie 存在 Windows 凭据管理器对应子槽）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AccountProfileSlot {
    pub username: String,
    pub name: Option<String>,
    pub avatar_url: Option<String>,
}

/// 窗口显示状态模式（窗口化、最大化、全屏）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum WindowStateMode {
    #[default]
    Windowed,
    Maximized,
    Fullscreen,
}

/// 桌面主窗口几何与工作区可调布局状态。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct WindowLayoutState {
    pub window_mode: WindowStateMode,
    pub window_x: Option<i32>,
    pub window_y: Option<i32>,
    pub window_width: u32,
    pub window_height: u32,
    pub topic_list_width: u32,
    pub rail_expanded: bool,
    pub new_topic_composer_height: u32,
    pub reply_composer_height: u32,
}

impl Default for WindowLayoutState {
    fn default() -> Self {
        Self {
            window_mode: WindowStateMode::Windowed,
            window_x: None,
            window_y: None,
            window_width: 1440,
            window_height: 900,
            topic_list_width: 430,
            rail_expanded: false,
            new_topic_composer_height: 440,
            reply_composer_height: 280,
        }
    }
}

impl WindowLayoutState {
    /// 夹紧所有布局与尺寸数值到合理安全范围。
    pub fn normalized(&self) -> Self {
        let mut out = self.clone();
        out.window_width = out.window_width.clamp(960, 7680);
        out.window_height = out.window_height.clamp(640, 4320);
        out.topic_list_width = out.topic_list_width.clamp(330, 600);
        out.new_topic_composer_height = out.new_topic_composer_height.clamp(260, 740);
        out.reply_composer_height = out.reply_composer_height.clamp(180, 640);
        out
    }
}

/// 单个下载任务的状态枚举。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DownloadStatus {
    #[default]
    Downloading,
    Completed,
    Failed,
    Cancelled,
}

/// 本地持久化下载任务记录。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DownloadRecord {
    pub id: String,
    pub url: String,
    pub filename: String,
    pub save_path: String,
    pub total_bytes: Option<u64>,
    pub downloaded_bytes: u64,
    pub status: DownloadStatus,
    pub error: Option<String>,
    pub created_at_epoch: i64,
}

/// 持久化到本地 `local_state.json` 的用户本地状态。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct LocalAppState {
    pub history: Vec<HistoryEntry>,
    pub read_later: Vec<ReadLaterItem>,
    pub accounts: Vec<AccountProfileSlot>,
    pub active_account: Option<String>,
    pub layout: WindowLayoutState,
    #[serde(default)]
    pub search_history: Vec<String>,
    #[serde(default)]
    pub downloads: Vec<DownloadRecord>,
}

/// 获取当前 Unix 秒级时间戳。
pub fn now_epoch_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

impl LocalAppState {
    /// 记录或置顶一条浏览历史（按 `topic_id` 去重，最多保留 100 条）。
    pub fn record_history(&mut self, topic_id: u64, title: &str, slug: &str, category_id: u32) {
        self.history.retain(|h| h.topic_id != topic_id);
        self.history.insert(
            0,
            HistoryEntry {
                topic_id,
                title: title.to_string(),
                slug: slug.to_string(),
                category_id,
                visited_at_epoch: now_epoch_secs(),
            },
        );
        self.history.truncate(MAX_LOCAL_ENTRIES);
    }

    /// 清空全部本地浏览历史。
    pub fn clear_history(&mut self) {
        self.history.clear();
    }

    /// 判断话题是否已在稍后阅读队列中。
    pub fn has_read_later(&self, topic_id: u64) -> bool {
        self.read_later.iter().any(|item| item.topic_id == topic_id)
    }

    /// 切换稍后阅读状态：新加入返回 `true`，移出返回 `false`。
    pub fn toggle_read_later(&mut self, topic_id: u64, title: &str, slug: &str) -> bool {
        if let Some(pos) = self
            .read_later
            .iter()
            .position(|item| item.topic_id == topic_id)
        {
            self.read_later.remove(pos);
            false
        } else {
            self.read_later.insert(
                0,
                ReadLaterItem {
                    topic_id,
                    title: title.to_string(),
                    slug: slug.to_string(),
                    added_at_epoch: now_epoch_secs(),
                },
            );
            self.read_later.truncate(MAX_LOCAL_ENTRIES);
            true
        }
    }

    /// 更新或添加账号槽位并设为当前激活账号。
    pub fn upsert_account(&mut self, slot: AccountProfileSlot) {
        let norm = slot.username.trim().to_ascii_lowercase();
        if norm.is_empty() {
            return;
        }
        self.accounts
            .retain(|a| !a.username.trim().eq_ignore_ascii_case(&norm));
        self.active_account = Some(slot.username.clone());
        self.accounts.insert(0, slot);
    }

    /// 从多账号列表移除指定用户名，并在恰好命中激活账号时清空 `active_account`。
    pub fn remove_account(&mut self, username: &str) {
        self.accounts
            .retain(|a| !a.username.eq_ignore_ascii_case(username));
        if self
            .active_account
            .as_deref()
            .is_some_and(|cur| cur.eq_ignore_ascii_case(username))
        {
            self.active_account = None;
        }
    }

    /// 记录并置顶一条搜索历史关键词（去重，最多保留 `MAX_SEARCH_HISTORY` 条）。
    pub fn record_search_history(&mut self, query: &str) {
        let trimmed = query.trim();
        if trimmed.is_empty() {
            return;
        }
        self.search_history
            .retain(|item| !item.trim().eq_ignore_ascii_case(trimmed));
        self.search_history.insert(0, trimmed.to_string());
        self.search_history.truncate(MAX_SEARCH_HISTORY);
    }

    /// 移除指定一条搜索历史。
    pub fn remove_search_history(&mut self, query: &str) {
        let trimmed = query.trim();
        self.search_history
            .retain(|item| !item.trim().eq_ignore_ascii_case(trimmed));
    }

    /// 清空全部搜索历史。
    pub fn clear_search_history(&mut self) {
        self.search_history.clear();
    }

    /// 新增或原地更新一条本地下载任务记录（置顶并限制上限 100 条）。
    pub fn upsert_download_record(&mut self, record: DownloadRecord) {
        if let Some(slot) = self.downloads.iter_mut().find(|d| d.id == record.id) {
            *slot = record;
        } else {
            self.downloads.insert(0, record);
            self.downloads.truncate(MAX_LOCAL_ENTRIES);
        }
    }

    /// 清除所有非进行中的已完成/失败/取消下载记录。
    pub fn clear_finished_downloads(&mut self) {
        self.downloads
            .retain(|d| matches!(d.status, DownloadStatus::Downloading));
    }
}

/// 从指定路径读取本地状态。
pub fn load_local_state_from(path: &Path) -> Result<LocalAppState> {
    if !path.exists() {
        return Ok(LocalAppState::default());
    }
    let raw = fs::read_to_string(path)
        .with_context(|| format!("读取本地状态文件失败: {}", path.display()))?;
    serde_json::from_str(&raw).with_context(|| format!("解析本地状态文件失败: {}", path.display()))
}

/// 原子保存本地状态至指定路径。
pub fn save_local_state_to(path: &Path, state: &LocalAppState) -> Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .with_context(|| format!("创建状态目录失败: {}", parent.display()))?;
    }
    let json = serde_json::to_string_pretty(state).context("序列化本地状态失败")?;
    let tmp = path.with_extension("json.tmp");
    fs::write(&tmp, json.as_bytes())
        .with_context(|| format!("写入临时状态文件失败: {}", tmp.display()))?;
    fs::rename(&tmp, path)
        .with_context(|| format!("替换本地状态文件失败: {}", path.display()))?;
    Ok(())
}

/// 按指定站点读取本地状态。
pub fn load_local_state_for_site(site: ForumSite) -> Result<LocalAppState> {
    load_local_state_from(&local_state_file_path_for_site(site))
}

/// 按指定站点原子保存本地状态。
pub fn save_local_state_for_site(site: ForumSite, state: &LocalAppState) -> Result<()> {
    save_local_state_to(&local_state_file_path_for_site(site), state)
}

/// 读取默认路径的本地状态。
pub fn load_local_state() -> Result<LocalAppState> {
    load_local_state_from(&local_state_file_path())
}

/// 原子保存默认路径的本地状态。
pub fn save_local_state(state: &LocalAppState) -> Result<()> {
    save_local_state_to(&local_state_file_path(), state)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn manages_history_read_later_and_accounts_properly() {
        let mut st = LocalAppState::default();
        st.record_history(10, "T10", "t10", 4);
        st.record_history(20, "T20", "t20", 4);
        st.record_history(10, "T10 updated", "t10", 4);
        assert_eq!(st.history.len(), 2);
        assert_eq!(st.history[0].topic_id, 10);
        assert_eq!(st.history[0].title, "T10 updated");

        assert!(st.toggle_read_later(30, "稍后看", "rl"));
        assert!(st.has_read_later(30));
        assert!(!st.toggle_read_later(30, "稍后看", "rl"));
        assert!(!st.has_read_later(30));

        st.upsert_account(AccountProfileSlot {
            username: "Neo".into(),
            name: Some("The One".into()),
            avatar_url: None,
        });
        assert_eq!(st.active_account.as_deref(), Some("Neo"));
        assert_eq!(st.accounts.len(), 1);
        st.remove_account("neo");
        assert!(st.accounts.is_empty());
        assert!(st.active_account.is_none());

        let dir = std::env::temp_dir().join(format!("linuxdo_local_st_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let path = dir.join("local_state.json");
        save_local_state_to(&path, &st).unwrap();
        let reloaded = load_local_state_from(&path).unwrap();
        assert_eq!(reloaded.history, st.history);
        assert_eq!(reloaded.layout, WindowLayoutState::default());

        let dirty_layout = WindowLayoutState {
            window_mode: WindowStateMode::Maximized,
            window_x: Some(120),
            window_y: Some(80),
            window_width: 400,
            window_height: 300,
            topic_list_width: 900,
            rail_expanded: true,
            new_topic_composer_height: 100,
            reply_composer_height: 900,
        };
        let norm = dirty_layout.normalized();
        assert_eq!(norm.window_width, 960);
        assert_eq!(norm.window_height, 640);
        assert_eq!(norm.topic_list_width, 600);
        assert_eq!(norm.new_topic_composer_height, 260);
        assert_eq!(norm.reply_composer_height, 640);

        let mut search_st = LocalAppState::default();
        search_st.record_search_history("  rust gpui ");
        search_st.record_search_history("linuxdo");
        search_st.record_search_history("Rust GPUI");
        assert_eq!(search_st.search_history, vec!["Rust GPUI", "linuxdo"]);
        search_st.remove_search_history("linuxdo");
        assert_eq!(search_st.search_history, vec!["Rust GPUI"]);
        search_st.clear_search_history();
        assert!(search_st.search_history.is_empty());

        let mut dl_st = LocalAppState::default();
        dl_st.upsert_download_record(DownloadRecord {
            id: "d1".into(),
            url: "https://example.com/a.zip".into(),
            filename: "a.zip".into(),
            save_path: "C:/Downloads/a.zip".into(),
            total_bytes: Some(100),
            downloaded_bytes: 50,
            status: DownloadStatus::Downloading,
            error: None,
            created_at_epoch: 1,
        });
        dl_st.upsert_download_record(DownloadRecord {
            id: "d2".into(),
            url: "https://example.com/b.exe".into(),
            filename: "b.exe".into(),
            save_path: "C:/Downloads/b.exe".into(),
            total_bytes: Some(200),
            downloaded_bytes: 200,
            status: DownloadStatus::Completed,
            error: None,
            created_at_epoch: 2,
        });
        dl_st.clear_finished_downloads();
        assert_eq!(dl_st.downloads.len(), 1);
        assert_eq!(dl_st.downloads[0].id, "d1");

        let _ = fs::remove_dir_all(&dir);
    }
}
