//! 本地浏览历史、稍后阅读队列与多账号索引持久化。

use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

use crate::{
    paths::{local_state_file_path, local_state_file_path_for_site},
    shell::atomic_write_file_same_dir,
    site::ForumSite,
    storage_lease::WritePermit,
};

/// 本地浏览历史和稍后阅读默认最大保留条目数。
pub const MAX_LOCAL_ENTRIES: usize = 100;

/// 本地离线草稿默认最大保留条目数。
pub const MAX_LOCAL_DRAFTS: usize = MAX_LOCAL_ENTRIES;

/// 本地离线草稿默认最大保留时长（30 天，单位：秒）。
pub const DEFAULT_LOCAL_DRAFT_MAX_AGE_SECS: i64 = 30 * 24 * 3600;

/// 本地导出历史默认最大保留条目数。
pub const MAX_EXPORT_HISTORY: usize = 100;

/// 本地全站搜索历史默认最大保留条目数。
pub const MAX_SEARCH_HISTORY: usize = 20;

/// 社区积分每日历史快照最大保留天数。
pub const MAX_DAILY_SCORE_DAYS: usize = 30;

/// 单日社区积分快照（按自然日 `YYYY-MM-DD` 记录首末观测）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DailyScoreSnapshot {
    pub date: String,
    pub start_score: i64,
    pub latest_score: i64,
    #[serde(default)]
    pub updated_at_epoch: i64,
}

/// 生成按账号数字 `user_id` 隔离积分历史的存储键。
pub fn score_history_key_for_uid(user_id: u64) -> String {
    format!("uid:{user_id}")
}

fn is_valid_iso_date(date: &str) -> bool {
    let bytes = date.as_bytes();
    if bytes.len() != 10 || bytes[4] != b'-' || bytes[7] != b'-' {
        return false;
    }
    if !bytes[..4].iter().all(u8::is_ascii_digit)
        || !bytes[5..7].iter().all(u8::is_ascii_digit)
        || !bytes[8..10].iter().all(u8::is_ascii_digit)
    {
        return false;
    }
    let Ok(month) = date[5..7].parse::<u32>() else {
        return false;
    };
    let Ok(day) = date[8..10].parse::<u32>() else {
        return false;
    };
    (1..=12).contains(&month) && (1..=31).contains(&day)
}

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

/// 单条本地离线草稿缓存条目（按 `(draft_key, account_username)` 隔离）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct LocalDraftEntry {
    pub draft_key: String,
    pub account_username: Option<String>,
    pub mode: String,
    pub topic_id: Option<u64>,
    pub reply_to_post_number: Option<u32>,
    pub title: String,
    pub raw: String,
    pub category_id: Option<u32>,
    pub tags: Vec<String>,
    pub recipients: Vec<String>,
    pub updated_at_epoch: i64,
    pub cloud_sequence: Option<u32>,
}

fn normalize_draft_account_username(account_username: Option<&str>) -> Option<String> {
    account_username
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_ascii_lowercase)
}

fn draft_entry_matches(
    entry: &LocalDraftEntry,
    trimmed_draft_key: &str,
    normalized_account: Option<&str>,
) -> bool {
    entry.draft_key.trim() == trimmed_draft_key
        && normalize_draft_account_username(entry.account_username.as_deref()).as_deref()
            == normalized_account
}

/// 导出历史记录的文档格式。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExportHistoryFormat {
    #[default]
    Markdown,
    Html,
    Pdf,
}

/// 导出历史记录的范围。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExportHistoryScope {
    #[default]
    FirstPostOnly,
    OpOnly,
    LoadedPosts,
    AllPosts,
    SinglePost,
}

/// 导出历史记录的目标去向。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExportHistoryTarget {
    #[default]
    LocalFile,
    Clipboard,
}

/// 导出历史记录的状态。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExportHistoryStatus {
    #[default]
    Success,
    Failed,
}

/// 单条本地导出历史记录。
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct ExportHistoryEntry {
    pub id: String,
    pub topic_id: u64,
    pub title: String,
    pub slug: String,
    pub format: ExportHistoryFormat,
    pub scope: ExportHistoryScope,
    pub target: ExportHistoryTarget,
    pub file_path: Option<String>,
    pub byte_size: u64,
    pub post_count: u32,
    pub embedded_images: u32,
    pub status: ExportHistoryStatus,
    pub error: Option<String>,
    pub exported_at_epoch: i64,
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
    #[serde(default)]
    pub daily_score_history: BTreeMap<String, Vec<DailyScoreSnapshot>>,
    #[serde(default)]
    pub ldc_bound_user_id: Option<u64>,
    #[serde(default)]
    pub local_drafts: Vec<LocalDraftEntry>,
    #[serde(default)]
    pub export_history: Vec<ExportHistoryEntry>,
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

    /// 记录当前账号在某个本地自然日（`YYYY-MM-DD`）的社区积分观测，按日期升序维护并裁剪近 30 天；仅发生变更时返回 `true`。
    pub fn record_daily_score_observation(
        &mut self,
        user_id: u64,
        local_date: &str,
        score: i64,
        observed_at_epoch: i64,
    ) -> bool {
        let trimmed_date = local_date.trim();
        if user_id == 0 || !is_valid_iso_date(trimmed_date) {
            return false;
        }
        let key = score_history_key_for_uid(user_id);
        let list = self.daily_score_history.entry(key).or_default();
        list.retain(|item| is_valid_iso_date(&item.date));
        list.sort_by(|a, b| a.date.cmp(&b.date));

        let changed = if let Some(existing) = list.iter_mut().find(|item| item.date == trimmed_date) {
            if existing.latest_score != score {
                existing.latest_score = score;
                existing.updated_at_epoch = observed_at_epoch;
                true
            } else {
                false
            }
        } else {
            list.push(DailyScoreSnapshot {
                date: trimmed_date.to_string(),
                start_score: score,
                latest_score: score,
                updated_at_epoch: observed_at_epoch,
            });
            list.sort_by(|a, b| a.date.cmp(&b.date));
            true
        };

        if list.len() > MAX_DAILY_SCORE_DAYS {
            let excess = list.len() - MAX_DAILY_SCORE_DAYS;
            list.drain(..excess);
        }
        changed
    }

    /// 获取当前账号指定自然日序列的积分增量（无当日样本或无基准则返回 `None`，绝不把缺失伪造为 `0`）。
    pub fn recent_daily_score_entries(
        &self,
        user_id: u64,
        recent_dates: &[String],
    ) -> Vec<(String, Option<i64>)> {
        let key = score_history_key_for_uid(user_id);
        let history = self
            .daily_score_history
            .get(&key)
            .map(Vec::as_slice)
            .unwrap_or(&[]);
        recent_dates
            .iter()
            .map(|date| {
                let delta = history
                    .iter()
                    .position(|snap| snap.date == *date)
                    .and_then(|pos| {
                        let snap = &history[pos];
                        if pos > 0 {
                            Some(snap.latest_score - history[pos - 1].latest_score)
                        } else if snap.latest_score != snap.start_score {
                            Some(snap.latest_score - snap.start_score)
                        } else {
                            None
                        }
                    });
                (date.clone(), delta)
            })
            .collect()
    }

    /// 新增或更新一条本地草稿并置顶（按 `(draft_key, normalized account_username)` 去重，最多保留 `MAX_LOCAL_DRAFTS` 条）。
    ///
    /// - 若 `draft_key` 经 `trim` 后为空，则忽略本次写入。
    /// - `account_username` 会裁剪首尾空白，空白字符串归一化为 `None`；匹配时忽略 ASCII 大小写。
    /// - 若传入的 `updated_at_epoch <= 0`，将自动刷新为当前 Unix 秒级时间戳；否则保留传入值。
    pub fn upsert_local_draft(&mut self, mut entry: LocalDraftEntry) {
        let trimmed_key = entry.draft_key.trim();
        if trimmed_key.is_empty() {
            return;
        }
        entry.draft_key = trimmed_key.to_string();
        entry.account_username = entry
            .account_username
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned);
        if entry.updated_at_epoch <= 0 {
            entry.updated_at_epoch = now_epoch_secs();
        }
        let norm_account = normalize_draft_account_username(entry.account_username.as_deref());
        self.local_drafts.retain(|existing| {
            !draft_entry_matches(existing, &entry.draft_key, norm_account.as_deref())
        });
        self.local_drafts.insert(0, entry);
        self.local_drafts.truncate(MAX_LOCAL_DRAFTS);
    }

    /// 按 `(draft_key, account_username)` 读取本地草稿（`account_username` 忽略 ASCII 大小写与首尾空白）。
    pub fn get_local_draft(
        &self,
        draft_key: &str,
        account_username: Option<&str>,
    ) -> Option<&LocalDraftEntry> {
        let trimmed_key = draft_key.trim();
        if trimmed_key.is_empty() {
            return None;
        }
        let norm_account = normalize_draft_account_username(account_username);
        self.local_drafts
            .iter()
            .find(|entry| draft_entry_matches(entry, trimmed_key, norm_account.as_deref()))
    }

    /// 按 `(draft_key, account_username)` 删除本地草稿；若移除了对应条目则返回 `true`。
    pub fn remove_local_draft(&mut self, draft_key: &str, account_username: Option<&str>) -> bool {
        let trimmed_key = draft_key.trim();
        if trimmed_key.is_empty() {
            return false;
        }
        let norm_account = normalize_draft_account_username(account_username);
        let before = self.local_drafts.len();
        self.local_drafts
            .retain(|entry| !draft_entry_matches(entry, trimmed_key, norm_account.as_deref()));
        self.local_drafts.len() < before
    }

    /// 列出指定账号下的全部本地草稿（按最近更新置顶顺序返回；`None` 与空白用户名隔离为未登录槽位）。
    pub fn list_local_drafts_for_account(
        &self,
        account_username: Option<&str>,
    ) -> Vec<&LocalDraftEntry> {
        let norm_account = normalize_draft_account_username(account_username);
        self.local_drafts
            .iter()
            .filter(|entry| {
                normalize_draft_account_username(entry.account_username.as_deref()).as_deref()
                    == norm_account.as_deref()
            })
            .collect()
    }

    /// 清理超过最大保留时长 `max_age_secs` 的过期本地草稿，返回被清理的条目数。
    ///
    /// 若 `max_age_secs <= 0`，视作不清理并直接返回 `0`。
    pub fn prune_expired_local_drafts(&mut self, max_age_secs: i64) -> usize {
        self.prune_expired_local_drafts_at(now_epoch_secs(), max_age_secs)
    }

    /// 以指定基准时间戳 `now_epoch` 清理超过最大保留时长 `max_age_secs` 的过期本地草稿，返回被清理的条目数。
    ///
    /// - 若 `max_age_secs <= 0`，直接返回 `0` 不做清理。
    /// - 保留 `updated_at_epoch >= now_epoch.saturating_sub(max_age_secs)` 的草稿（包含边界相等及未来时间戳）。
    pub fn prune_expired_local_drafts_at(&mut self, now_epoch: i64, max_age_secs: i64) -> usize {
        if max_age_secs <= 0 {
            return 0;
        }
        let cutoff = now_epoch.saturating_sub(max_age_secs);
        let before = self.local_drafts.len();
        self.local_drafts
            .retain(|entry| entry.updated_at_epoch >= cutoff);
        before - self.local_drafts.len()
    }

    /// 记录或置顶一条导出历史（按 `id` 去重，最多保留 `MAX_EXPORT_HISTORY` 条）。
    pub fn record_export_history(&mut self, entry: ExportHistoryEntry) {
        if !entry.id.trim().is_empty() {
            self.export_history.retain(|item| item.id != entry.id);
        }
        self.export_history.insert(0, entry);
        self.export_history.truncate(MAX_EXPORT_HISTORY);
    }

    /// 按 `id` 移除一条导出历史；若命中并移除则返回 `true`。
    pub fn remove_export_history(&mut self, id: &str) -> bool {
        let before = self.export_history.len();
        self.export_history.retain(|item| item.id != id);
        self.export_history.len() < before
    }

    /// 清空全部导出历史记录。
    pub fn clear_export_history(&mut self) {
        self.export_history.clear();
    }
}

/// 从指定路径读取本地状态（仅在确认文件不存在时返回默认空值，其余 I/O 错误严格向上传递）。
pub fn load_local_state_from(path: &Path) -> Result<LocalAppState> {
    let raw = match fs::read_to_string(path) {
        Ok(content) => content,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            return Ok(LocalAppState::default());
        }
        Err(err) => {
            return Err(err).with_context(|| format!("读取本地状态文件失败: {}", path.display()));
        }
    };
    serde_json::from_str(&raw).with_context(|| format!("解析本地状态文件失败: {}", path.display()))
}

/// 原子保存本地状态至指定路径（供不持共享用户存储租约的隔离单元测试使用）。
pub fn save_local_state_to(path: &Path, state: &LocalAppState) -> Result<()> {
    let json = serde_json::to_string_pretty(state).context("序列化本地状态失败")?;
    atomic_write_file_same_dir(path, json.as_bytes())
}

/// 返回指定用户存储根目录下的站点本地状态文件路径。
pub fn local_state_file_path_in_root(root: &Path, site: ForumSite) -> PathBuf {
    match site {
        ForumSite::LinuxDo => root.join("local_state.json"),
        ForumSite::IdcFlare => root.join("local_state_idcflare.json"),
    }
}

/// 在已持有效写许可与短事务锁前提下，原子写入指定本地状态文件路径。
pub fn save_local_state_to_with_permit(
    path: &Path,
    state: &LocalAppState,
    permit: &WritePermit<'_>,
) -> Result<()> {
    permit.with_tx_lock(|| save_local_state_to(path, state))
}

/// 在已处于 `WritePermit::with_tx_lock` 事务临界区内调用的无二次加锁写入变体。
pub fn save_local_state_to_in_tx(
    path: &Path,
    state: &LocalAppState,
    _permit: &WritePermit<'_>,
) -> Result<()> {
    save_local_state_to(path, state)
}

/// 按指定站点读取本地状态。
pub fn load_local_state_for_site(site: ForumSite) -> Result<LocalAppState> {
    load_local_state_from(&local_state_file_path_for_site(site))
}

/// 在已持有效写许可与短事务锁前提下，将站点本地状态保存到租约所属稳定根目录。
pub fn save_local_state_for_site_with_permit(
    site: ForumSite,
    state: &LocalAppState,
    permit: &WritePermit<'_>,
) -> Result<()> {
    let path = local_state_file_path_in_root(permit.root(), site);
    save_local_state_to_with_permit(&path, state, permit)
}

/// 在已处于 `WritePermit::with_tx_lock` 事务临界区内调用的站点本地状态保存变体。
pub fn save_local_state_for_site_in_tx(
    site: ForumSite,
    state: &LocalAppState,
    permit: &WritePermit<'_>,
) -> Result<()> {
    let path = local_state_file_path_in_root(permit.root(), site);
    save_local_state_to_in_tx(&path, state, permit)
}

/// 兼容旧接口：按指定站点原子保存本地状态（Batch 2 迁至 `save_local_state_for_site_with_permit`）。
pub fn save_local_state_for_site(site: ForumSite, state: &LocalAppState) -> Result<()> {
    save_local_state_to(&local_state_file_path_for_site(site), state)
}

/// 读取默认路径的本地状态。
pub fn load_local_state() -> Result<LocalAppState> {
    load_local_state_from(&local_state_file_path())
}

/// 兼容旧接口：原子保存默认路径的本地状态。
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

    #[test]
    fn daily_score_history_records_preserves_start_handles_clock_rollback_and_caps_30_days() {
        let mut st = LocalAppState::default();
        // 首日：初次 100，同日上升到 115，保留 start_score = 100
        assert!(st.record_daily_score_observation(42, "2026-11-01", 100, 1000));
        assert!(!st.record_daily_score_observation(42, "2026-11-01", 100, 1010));
        assert!(st.record_daily_score_observation(42, "2026-11-01", 115, 1020));
        // 次日保持 115（真正 +0）
        assert!(st.record_daily_score_observation(42, "2026-11-02", 115, 2000));
        // 跨越缺档到 11-04（上升至 130）
        assert!(st.record_daily_score_observation(42, "2026-11-04", 130, 3000));
        // 模拟时钟回拨插入早先 10-30（维持升序且不混淆已有条目）
        assert!(st.record_daily_score_observation(42, "2026-10-30", 90, 3100));

        let recent = st.recent_daily_score_entries(
            42,
            &[
                "2026-10-30".to_string(),
                "2026-11-01".to_string(),
                "2026-11-02".to_string(),
                "2026-11-03".to_string(),
                "2026-11-04".to_string(),
            ],
        );
        assert_eq!(
            recent,
            vec![
                ("2026-10-30".to_string(), None),
                ("2026-11-01".to_string(), Some(25)), // 115 - 90
                ("2026-11-02".to_string(), Some(0)),  // 真 0，不与缺失混淆
                ("2026-11-03".to_string(), None),     // 缺样本严格为 None
                ("2026-11-04".to_string(), Some(15)), // 130 - 115
            ]
        );

        // 写入 35 天验证最多只保留最近 30 天
        for day in 1..=35u32 {
            let date = format!("2026-12-{day:02}");
            if day <= 31 {
                st.record_daily_score_observation(42, &date, 200 + day as i64, 5000 + day as i64);
            } else {
                let jan = format!("2027-01-{:02}", day - 31);
                st.record_daily_score_observation(42, &jan, 200 + day as i64, 5000 + day as i64);
            }
        }
        let stored = st.daily_score_history.get(&score_history_key_for_uid(42)).unwrap();
        assert_eq!(stored.len(), MAX_DAILY_SCORE_DAYS);
        assert_eq!(stored.first().unwrap().date, "2026-12-06");
        assert_eq!(stored.last().unwrap().date, "2027-01-04");
    }

    #[test]
    fn r2_p1_08_load_local_state_from_returns_err_on_non_not_found_io_error() {
        let dir = std::env::temp_dir().join(format!(
            "linuxdo_local_state_io_err_{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();

        let err = load_local_state_from(&dir)
            .expect_err("对目录等非 NotFound I/O 错误绝不能折叠成默认空状态");
        assert!(
            err.to_string().contains("读取本地状态文件失败"),
            "错误上下文应指出读盘失败: {err:#}"
        );

        let missing = dir.join("missing.json");
        assert_eq!(load_local_state_from(&missing).unwrap(), LocalAppState::default());

        let _ = fs::remove_dir_all(&dir);
    }

    fn sample_draft(
        draft_key: &str,
        account_username: Option<&str>,
        raw: &str,
        updated_at_epoch: i64,
    ) -> LocalDraftEntry {
        LocalDraftEntry {
            draft_key: draft_key.to_string(),
            account_username: account_username.map(ToOwned::to_owned),
            mode: "reply".to_string(),
            topic_id: Some(42),
            reply_to_post_number: Some(3),
            title: "Draft Title".to_string(),
            raw: raw.to_string(),
            category_id: Some(4),
            tags: vec!["rust".to_string()],
            recipients: vec![],
            updated_at_epoch,
            cloud_sequence: Some(1),
        }
    }

    #[test]
    fn local_drafts_backward_compatible_deserialization_and_roundtrip() {
        let legacy_json = r#"{
            "history": [],
            "read_later": [],
            "accounts": [],
            "active_account": "Neo",
            "layout": {
                "window_mode": "Windowed",
                "window_width": 1440,
                "window_height": 900
            }
        }"#;
        let parsed: LocalAppState = serde_json::from_str(legacy_json)
            .expect("缺少 local_drafts 字段的旧版 local_state.json 必须兼容反序列化");
        assert!(parsed.local_drafts.is_empty());
        assert_eq!(parsed.active_account.as_deref(), Some("Neo"));

        let dir = std::env::temp_dir().join(format!(
            "linuxdo_local_drafts_compat_{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        let path = dir.join("local_state.json");
        fs::create_dir_all(&dir).unwrap();
        fs::write(&path, legacy_json).unwrap();
        let mut loaded = load_local_state_from(&path).unwrap();
        assert!(loaded.local_drafts.is_empty());

        let mut entry = sample_draft("topic_99", Some("Neo"), "草稿正文", 1_700_000_123);
        entry.mode = "new_private_message".to_string();
        entry.recipients = vec!["alice".to_string(), "bob".to_string()];
        entry.cloud_sequence = Some(7);
        loaded.upsert_local_draft(entry.clone());
        save_local_state_to(&path, &loaded).unwrap();

        let reloaded = load_local_state_from(&path).unwrap();
        assert_eq!(reloaded.local_drafts, vec![entry]);

        let partial_entry_json = r#"{"local_drafts":[{"draft_key":"k1","raw":"hi"}]}"#;
        let partial_state: LocalAppState = serde_json::from_str(partial_entry_json)
            .expect("缺少可选字段的 LocalDraftEntry 也应兼容反序列化");
        assert_eq!(partial_state.local_drafts.len(), 1);
        assert_eq!(partial_state.local_drafts[0].draft_key, "k1");
        assert_eq!(partial_state.local_drafts[0].raw, "hi");
        assert_eq!(partial_state.local_drafts[0].account_username, None);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn local_drafts_crud_account_isolation_and_promotion() {
        let mut st = LocalAppState::default();

        // 空白 draft_key 忽略
        st.upsert_local_draft(sample_draft("   ", Some("Alice"), "ignored", 100));
        assert!(st.local_drafts.is_empty());

        // 同一 key 在不同账号以及匿名槽位之间相互隔离
        st.upsert_local_draft(sample_draft("topic_10", Some("Alice"), "alice v1", 100));
        st.upsert_local_draft(sample_draft("topic_10", Some("Bob"), "bob v1", 110));
        st.upsert_local_draft(sample_draft("topic_10", None, "anon v1", 120));
        st.upsert_local_draft(sample_draft("new_topic", Some("alice"), "alice new", 130));

        assert_eq!(st.local_drafts.len(), 4);
        assert_eq!(
            st.get_local_draft("topic_10", Some(" ALICE "))
                .map(|d| d.raw.as_str()),
            Some("alice v1")
        );
        assert_eq!(
            st.get_local_draft("topic_10", Some("bob"))
                .map(|d| d.raw.as_str()),
            Some("bob v1")
        );
        assert_eq!(
            st.get_local_draft("topic_10", None).map(|d| d.raw.as_str()),
            Some("anon v1")
        );
        // 空白用户名视同 None
        assert_eq!(
            st.get_local_draft("topic_10", Some("   "))
                .map(|d| d.raw.as_str()),
            Some("anon v1")
        );

        // 按 (draft_key, normalized account_username) 更新并置顶
        st.upsert_local_draft(sample_draft("topic_10", Some(" alice "), "alice v2", 140));
        assert_eq!(st.local_drafts.len(), 4);
        assert_eq!(st.local_drafts[0].draft_key, "topic_10");
        assert_eq!(st.local_drafts[0].raw, "alice v2");
        assert_eq!(st.local_drafts[0].updated_at_epoch, 140);

        let alice_list = st.list_local_drafts_for_account(Some("ALICE"));
        assert_eq!(
            alice_list
                .iter()
                .map(|d| d.draft_key.as_str())
                .collect::<Vec<_>>(),
            vec!["topic_10", "new_topic"]
        );
        let anon_list = st.list_local_drafts_for_account(None);
        assert_eq!(anon_list.len(), 1);
        assert_eq!(anon_list[0].raw, "anon v1");

        // 自动填充 updated_at_epoch（传入 <= 0 时）
        st.upsert_local_draft(LocalDraftEntry {
            draft_key: "auto_ts".to_string(),
            account_username: Some("   ".to_string()),
            raw: "auto timestamp".to_string(),
            updated_at_epoch: 0,
            ..Default::default()
        });
        let auto_entry = st.get_local_draft("auto_ts", None).unwrap();
        assert_eq!(auto_entry.account_username, None);
        assert!(auto_entry.updated_at_epoch > 0);

        // 删除仅作用于对应账号
        assert!(st.remove_local_draft("topic_10", Some("ALICE")));
        assert!(!st.remove_local_draft("topic_10", Some("ALICE")));
        assert!(st.get_local_draft("topic_10", Some("bob")).is_some());
        assert!(st.get_local_draft("topic_10", None).is_some());
        assert!(st.remove_local_draft("topic_10", Some("  ")));
        assert!(st.get_local_draft("topic_10", None).is_none());
    }

    #[test]
    fn local_drafts_cap_at_100_and_keep_updated_item_pinned() {
        let mut st = LocalAppState::default();
        for idx in 0..105u64 {
            st.upsert_local_draft(sample_draft(
                &format!("key_{idx}"),
                Some("user"),
                &format!("raw_{idx}"),
                1000 + idx as i64,
            ));
        }
        assert_eq!(st.local_drafts.len(), MAX_LOCAL_DRAFTS);
        assert_eq!(st.local_drafts.first().unwrap().draft_key, "key_104");
        assert_eq!(st.local_drafts.last().unwrap().draft_key, "key_5");
        assert!(st.get_local_draft("key_4", Some("user")).is_none());

        // 再次更新末尾条目（key_5），应置顶且不丢失
        st.upsert_local_draft(sample_draft("key_5", Some("user"), "raw_5_updated", 2000));
        assert_eq!(st.local_drafts.len(), MAX_LOCAL_DRAFTS);
        assert_eq!(st.local_drafts.first().unwrap().draft_key, "key_5");
        assert_eq!(st.local_drafts.first().unwrap().raw, "raw_5_updated");
        assert_eq!(st.local_drafts.last().unwrap().draft_key, "key_6");
    }

    #[test]
    fn local_drafts_prune_expired_respects_boundary_and_clock_rollback() {
        let mut st = LocalAppState::default();
        let now = 1_700_000_000i64;
        let cutoff = now - DEFAULT_LOCAL_DRAFT_MAX_AGE_SECS;

        st.upsert_local_draft(sample_draft("expired", Some("u1"), "old", cutoff - 1));
        st.upsert_local_draft(sample_draft("exact_boundary", Some("u1"), "edge", cutoff));
        st.upsert_local_draft(sample_draft("fresh", Some("u1"), "new", now - 60));
        st.upsert_local_draft(sample_draft(
            "future_clock",
            Some("u1"),
            "future",
            now + 3600,
        ));

        // 非正数 max_age_secs 不做误删
        assert_eq!(st.prune_expired_local_drafts_at(now, 0), 0);
        assert_eq!(st.prune_expired_local_drafts_at(now, -100), 0);
        assert_eq!(st.local_drafts.len(), 4);

        let pruned = st.prune_expired_local_drafts_at(now, DEFAULT_LOCAL_DRAFT_MAX_AGE_SECS);
        assert_eq!(pruned, 1);
        assert!(st.get_local_draft("expired", Some("u1")).is_none());
        assert!(st.get_local_draft("exact_boundary", Some("u1")).is_some());
        assert!(st.get_local_draft("fresh", Some("u1")).is_some());
        assert!(st.get_local_draft("future_clock", Some("u1")).is_some());

        // 验证 prune_expired_local_drafts 使用当前时钟可正常保留刚写入草稿
        assert_eq!(
            st.prune_expired_local_drafts(DEFAULT_LOCAL_DRAFT_MAX_AGE_SECS),
            3
        );
        st.upsert_local_draft(sample_draft("live_now", Some("u1"), "live", 0));
        assert_eq!(
            st.prune_expired_local_drafts(DEFAULT_LOCAL_DRAFT_MAX_AGE_SECS),
            0
        );
        assert_eq!(st.local_drafts.len(), 1);
    }

    #[test]
    fn export_history_records_truncates_removes_and_roundtrips_json() {
        let mut st = LocalAppState::default();
        for idx in 0..(MAX_EXPORT_HISTORY + 5) {
            st.record_export_history(ExportHistoryEntry {
                id: format!("exp_{idx}"),
                topic_id: idx as u64,
                title: format!("话题 {idx}"),
                slug: format!("topic-{idx}"),
                format: match idx % 3 {
                    0 => ExportHistoryFormat::Markdown,
                    1 => ExportHistoryFormat::Html,
                    _ => ExportHistoryFormat::Pdf,
                },
                scope: ExportHistoryScope::AllPosts,
                target: ExportHistoryTarget::LocalFile,
                file_path: Some(format!(r"C:\tmp\topic_{idx}.md")),
                byte_size: 128 + idx as u64,
                post_count: 3,
                embedded_images: 1,
                status: ExportHistoryStatus::Success,
                error: None,
                exported_at_epoch: 1_700_000_000 + idx as i64,
            });
        }
        assert_eq!(st.export_history.len(), MAX_EXPORT_HISTORY);
        assert_eq!(st.export_history.first().unwrap().id, "exp_104");
        assert_eq!(st.export_history.last().unwrap().id, "exp_5");

        // 同 ID 去重置顶
        let mut updated = st.export_history.last().unwrap().clone();
        updated.title = "更新后置顶".into();
        st.record_export_history(updated);
        assert_eq!(st.export_history.len(), MAX_EXPORT_HISTORY);
        assert_eq!(st.export_history.first().unwrap().id, "exp_5");
        assert_eq!(st.export_history.first().unwrap().title, "更新后置顶");

        // JSON 往返与移除/清空
        let json = serde_json::to_string(&st).unwrap();
        let mut restored: LocalAppState = serde_json::from_str(&json).unwrap();
        assert_eq!(restored.export_history.len(), MAX_EXPORT_HISTORY);
        assert!(
            restored
                .export_history
                .iter()
                .any(|e| e.format == ExportHistoryFormat::Pdf)
        );
        assert!(restored.remove_export_history("exp_5"));
        assert!(!restored.remove_export_history("not_exist"));
        assert_eq!(restored.export_history.len(), MAX_EXPORT_HISTORY - 1);
        restored.clear_export_history();
        assert!(restored.export_history.is_empty());
    }
}
