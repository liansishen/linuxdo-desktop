//! 对齐 CFluxDo 桌面骨架的 `WorkspaceView`：状态管理、异步业务闭环与三栏/阅读轨装配。

use std::{
    cell::{Cell, RefCell},
    collections::{HashMap, HashSet, VecDeque},
    future::Future,
    rc::Rc,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

use anyhow::Context as _;
use futures::{StreamExt as _, channel::mpsc};
use gpui_kit::{
    AnyElement, AnyWindowHandle, AppContext as _, Bounds, ClipboardEntry, ClipboardItem, Context,
    DispatchPhase, Entity, ExternalPaths, FocusHandle, Focusable as _, Image, ImageFormat,
    InteractiveElement as _, IntoElement, KeystrokeEvent, ListAlignment, ListState, MouseButton,
    MouseMoveEvent, MouseUpEvent, NavigationDirection, ParentElement as _, PathPromptOptions,
    Pixels, Point, Render, ScrollHandle, SharedString, Styled, Subscription, Window,
    WindowAppearance, WindowBounds, canvas, div, point, prelude::FluentBuilder as _, px,
    component::{
        ActiveTheme as _, Disableable as _, Icon, IconName, ResizableState, Sizable as _,
        StyledExt as _, WindowExt as _,
        button::{Button, ButtonVariants as _},
        h_flex, h_resizable,
        input::{InputEvent, InputState, TextareaState},
        resizable_panel, v_flex,
    },
};
use linuxdo_auth_webview::{
    AuthMode, AuthResult, BrowserOAuthSession, CF_SILENT_CANCELLED_PREFIX, extract_url_origin,
    is_cf_silent_cancelled_err, is_same_origin_or_subdomain, run_webview_auth_with_cookies,
};
use linuxdo_core::{
    ForumSite,
    credentials::{
        PersistedSession, StoredCookie, clear_session_for_site, delete_account_session_for_site,
        delete_eco_cookies, delete_named_secret, load_account_session_for_site, load_eco_cookies,
        load_named_secret, load_session_for_site, save_account_session_for_site, save_eco_cookies,
        save_named_secret, save_session_for_site,
    },
    deeplink::{
        DeepLinkCommand, PrimaryInstanceGuard, build_notification_deeplink,
        build_notifications_panel_deeplink, parse_deeplink_command, register_hkcu_protocol,
    },
    local_state::{
        AccountProfileSlot, LocalAppState, WindowStateMode, load_local_state_for_site,
        save_local_state_for_site,
    },
    logging::read_recent_log_lines,
    notifications::send_windows_toast_with_launch,
    paths::{app_data_dir, logs_dir, webview2_user_data_dir_for_site},
    settings::{
        AiProviderKind, AppSettings, FontPreset, MojianAccent, ThemeModePreference, ThemeSkin,
        export_settings_backup_json, import_settings_backup_json, save_settings,
    },
    shell::{open_external_url, open_local_directory, write_image_to_system_clipboard},
    tray::{
        TrayCommand, TrayHandle, find_current_process_main_window, hide_window_by_hwnd,
        show_and_restore_window_by_hwnd, start_system_tray,
    },
    updater::ReleaseCheckResult,
};
use linuxdo_discourse::{
    AiChatMessage, AiCompletionRequest, BookmarkEntry, ChatChannelItem, ChatMessageItem,
    ComposerLengthKind, CurrentUser, DiscourseClient, DiscourseError, EcoOAuthPrepared,
    EcoServiceKind, GroupItem, MessageBusEvent, MessageBusHandle, MyChatChannels,
    NotificationAlertPayload, NotificationItem, PostPoll, PostReaction,
    PostRevisionDetail, PreloadedSiteConfig, RateLimitConfig, ReadonlyPostSnapshot,
    ReadonlyTopicStreamSnapshot, SearchPostHit, SearchUserHit, SiteCategory, SiteInfo,
    SitePostLimits, TopPeriod, TopicDetailData, TopicFeedFilter, TopicListItem, TopicListPage,
    TopicPost, TrustLevelProgress, UserActionItem, UserBadgeItem, UserCardInfo, UserProfile,
    UserSummaryStats, build_fallback_trust_level_progress, parse_notification_alert_payload,
    resolve_avatar_url, resolve_composer_min_length, resolve_topic_title_limits, spawn_message_bus,
};
use linuxdo_media::{DiskMediaCache, MediaCacheStats, is_avatar_media_url};
use linuxdo_richtext::{
    CodeBlock, PostContentBlock, PostImage, TocEntry, extract_code_blocks, extract_html_toc,
    extract_internal_topic_id, extract_post_images, parse_discourse_content_blocks,
    preprocess_discourse_html,
};
use tokio::{runtime::Runtime, sync::oneshot};
use tracing::{debug, info, warn};

use crate::{
    composer_autocomplete::{
        AutocompleteCandidate, AutocompleteKind, ComposerAutocompleteState,
        byte_offset_to_input_position, detect_autocomplete_trigger, search_builtin_emojis,
    },
    crypto_toolbox::{CryptoAlgorithmKind, decrypt_with_algorithm, encrypt_with_algorithm},
    theme::{ClaudePalette, apply_appearance_settings, is_window_appearance_dark},
    views::tier3_tools::{
        AiAssistantOverlayState, DownloadsOverlayState, EcosystemOverlayState,
    },
};

/// 站点根地址（支持统一传递给 HTML 预处理、WebView2、浏览器 OAuth 与 Discourse 客户端）。
pub const SITE_ORIGIN: &str = "https://linux.do";

/// 左侧 `NavigationRail` 窄图标栏默认宽度与展开图文栏宽度（对齐 CFluxDo `AdaptiveNavigationRail`）。
pub(crate) const RAIL_NARROW_WIDTH: Pixels = px(72.);
pub(crate) const RAIL_WIDE_WIDTH: Pixels = px(180.);

/// 变高话题卡片在未测量前的初始估算高度（仅用于滚动条比例估算）。
const TOPIC_ROW_HEIGHT_HINT: Pixels = px(96.);

/// 增量加载后续楼层的单批数量（与 Discourse `/t/{id}/posts.json` 上限对齐）。
const POSTS_LOAD_BATCH: usize = 20;

/// Rail 中部快捷分类与全局抽屉热门标签展示上限。
const MAX_RAIL_QUICK_CATEGORIES: usize = 6;
const MAX_VISIBLE_TOP_TAGS: usize = 18;

/// 预清洗后的单楼层展示模型，避免重绘时重复执行 HTML 清洗、目录、图片与代码块抽取。
#[derive(Clone)]
pub(crate) struct RenderedPost {
    pub post: TopicPost,
    pub clean_html: SharedString,
    pub content_blocks: Vec<PostContentBlock>,
    pub toc_entries: Vec<TocEntry>,
    pub images: Vec<PostImage>,
    pub code_blocks: Vec<CodeBlock>,
}

fn build_rendered_post(post: TopicPost, site_origin: &str) -> RenderedPost {
    let clean_html: SharedString = preprocess_discourse_html(&post.cooked, site_origin).into();
    let content_blocks = parse_discourse_content_blocks(&post.cooked, site_origin);
    let toc_entries = extract_html_toc(&post.cooked);
    let images = extract_post_images(&post.cooked, site_origin);
    let code_blocks = extract_code_blocks(&post.cooked);
    RenderedPost {
        post,
        clean_html,
        content_blocks,
        toc_entries,
        images,
        code_blocks,
    }
}

pub(crate) fn strip_html_plain_text(html: &str) -> String {
    let mut out = String::with_capacity(html.len());
    let mut in_tag = false;
    let mut last_was_space = false;
    for ch in html.chars() {
        match ch {
            '<' => {
                in_tag = true;
                if !last_was_space && !out.is_empty() {
                    out.push(' ');
                    last_was_space = true;
                }
            }
            '>' => {
                in_tag = false;
            }
            _ if !in_tag => {
                if ch.is_whitespace() {
                    if !last_was_space && !out.is_empty() {
                        out.push(' ');
                        last_was_space = true;
                    }
                } else {
                    out.push(ch);
                    last_was_space = false;
                }
            }
            _ => {}
        }
    }
    out.replace("&nbsp;", " ")
        .replace("&amp;", "&")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .trim()
        .to_string()
}

/// 原生图片灯箱浏览状态（支持多图切换、50%~400% 缩放、拖拽平移、旋转与导出）。
pub(crate) struct LightboxState {
    pub images: Vec<PostImage>,
    pub current_index: usize,
    pub zoom_percent: u16,
    pub pan_x: f32,
    pub pan_y: f32,
    pub dragging: bool,
    pub drag_start_mouse: Option<Point<Pixels>>,
    pub drag_start_pan: (f32, f32),
    pub drag_moved: bool,
    pub rotation_deg: u16,
    pub rotated_image: Option<(usize, u16, Arc<Image>)>,
    pub image_action_busy: bool,
}

/// 楼层正文右键菜单状态（支持选中文本引用与楼层快捷操作）。
#[derive(Debug, Clone)]
pub(crate) struct PostContextMenuState {
    pub post_id: u64,
    pub post_number: u32,
    pub username: String,
    pub topic_id: u64,
    pub selected_text: Option<String>,
    pub position: Point<Pixels>,
}

/// 浏览前进/后退历史栈单条快照。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct NavSnapshot {
    pub tab: WorkspaceTabKind,
    pub post_number: Option<u32>,
}

/// 被回复目标楼层的轻量预览弹窗状态。
pub(crate) struct QuotedPostPreview {
    #[allow(dead_code)]
    pub topic_id: u64,
    pub post: TopicPost,
    pub content_blocks: Vec<PostContentBlock>,
    pub images: Vec<PostImage>,
}

/// Markdown 编辑器工作模式。
#[derive(Debug, Clone)]
pub(crate) enum ComposerMode {
    NewTopic,
    Reply {
        topic_id: u64,
        topic_title: String,
        reply_to_post_number: Option<u32>,
        reply_to_username: Option<String>,
    },
    EditPost {
        topic_id: u64,
        post_id: u64,
        post_number: u32,
    },
}

/// 写操作目标唯一键（同站同会话同账号维度下隔离重发并发，编辑按 `post_id` 区分）。
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(crate) enum SubmissionTargetKey {
    NewTopic,
    Reply { topic_id: u64 },
    EditPost { post_id: u64 },
}

pub(crate) type InFlightSubmitTargetKey = (ForumSite, u64, Option<u64>, SubmissionTargetKey);

impl ComposerMode {
    pub(crate) fn target_key(&self) -> SubmissionTargetKey {
        match self {
            ComposerMode::NewTopic => SubmissionTargetKey::NewTopic,
            ComposerMode::Reply { topic_id, .. } => SubmissionTargetKey::Reply {
                topic_id: *topic_id,
            },
            ComposerMode::EditPost { post_id, .. } => SubmissionTargetKey::EditPost {
                post_id: *post_id,
            },
        }
    }
}

/// 编辑器浮层状态（含实例 ID、内容版本号、双端防抖草稿、409 冲突标记与上传/面板态）。
pub(crate) struct ComposerState {
    pub instance_id: u64,
    pub content_version: u64,
    pub draft_saved_content_version: Option<u64>,
    pub mode: ComposerMode,
    pub preview_mode: bool,
    pub submitting: bool,
    pub draft_key: String,
    pub draft_sequence: u32,
    pub draft_conflict: bool,
    pub draft_status: Option<String>,
    pub selected_category_id: Option<u32>,
    pub uploading_count: usize,
    pub emoji_picker_open: bool,
    pub autocomplete: Option<ComposerAutocompleteState>,
    pub autocomplete_req_gen: u64,
}

/// 举报楼层弹窗状态。
pub(crate) struct FlagPostDialogState {
    pub post_id: u64,
    pub post_number: u32,
    pub username: String,
    pub selected_reason_id: u32,
    pub submitting: bool,
}

/// Boost 微反应发布弹窗状态。
pub(crate) struct BoostDialogState {
    pub post_id: u64,
    pub post_number: u32,
    pub username: String,
    pub submitting: bool,
}

/// 编辑器投票构建弹窗状态。
pub(crate) struct PollDialogState {
    pub poll_type: &'static str,
    pub results_mode: &'static str,
}

/// 编辑器加密工具箱弹窗状态。
pub(crate) struct CryptoDialogState {
    pub algorithm: CryptoAlgorithmKind,
    pub output_preview: String,
    pub error_msg: Option<String>,
    pub include_hint: bool,
}

/// 时间轴拖动定位目标分析结果。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum TimelineTarget {
    LoadedIndex(usize, u32),
    UnloadedPostNo(u32),
}

/// 全站高级搜索排序方式。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) enum SearchSortOrder {
    #[default]
    Relevance,
    Latest,
    Likes,
    Views,
    LatestTopic,
}

impl SearchSortOrder {
    pub(crate) fn as_token(self) -> Option<&'static str> {
        match self {
            Self::Relevance => None,
            Self::Latest => Some("order:latest"),
            Self::Likes => Some("order:likes"),
            Self::Views => Some("order:views"),
            Self::LatestTopic => Some("order:latest_topic"),
        }
    }

    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::Relevance => "相关度",
            Self::Latest => "最新发布",
            Self::Likes => "最多点赞",
            Self::Views => "最多浏览",
            Self::LatestTopic => "最新话题",
        }
    }
}

/// 全站高级搜索话题状态筛选。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SearchStatusFilter {
    Solved,
    Unsolved,
    Open,
    Closed,
}

impl SearchStatusFilter {
    pub(crate) fn as_token(self) -> &'static str {
        match self {
            Self::Solved => "status:solved",
            Self::Unsolved => "status:unsolved",
            Self::Open => "status:open",
            Self::Closed => "status:closed",
        }
    }

    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::Solved => "已解决",
            Self::Unsolved => "未解决",
            Self::Open => "进行中",
            Self::Closed => "已关闭",
        }
    }
}

/// 全站高级搜索时间范围预设。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SearchTimeRange {
    Last7Days,
    Last30Days,
    LastYear,
}

impl SearchTimeRange {
    pub(crate) fn days(self) -> i64 {
        match self {
            Self::Last7Days => 7,
            Self::Last30Days => 30,
            Self::LastYear => 365,
        }
    }

    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::Last7Days => "近 7 天",
            Self::Last30Days => "近 30 天",
            Self::LastYear => "近一年",
        }
    }
}

/// 全站搜索模态面板状态。
#[derive(Default)]
pub(crate) struct SearchOverlayState {
    pub open: bool,
    pub loading: bool,
    pub loading_more: bool,
    pub page: u32,
    pub type_filter: Option<&'static str>,
    pub sort_order: SearchSortOrder,
    pub status_filter: Option<SearchStatusFilter>,
    pub time_range: Option<SearchTimeRange>,
    pub in_title_only: bool,
    pub category_slug: Option<String>,
    pub advanced_open: bool,
    pub last_query: String,
    pub req_gen: u64,
    pub posts: Vec<SearchPostHit>,
    pub users: Vec<SearchUserHit>,
    pub has_more_posts: bool,
}

/// 通知中心类型过滤分类。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) enum NotificationTypeFilter {
    #[default]
    All,
    Replies,
    Mentions,
    Likes,
    Messages,
}

impl NotificationTypeFilter {
    pub(crate) fn matches(self, notification_type: u32) -> bool {
        match self {
            Self::All => true,
            Self::Replies => matches!(notification_type, 2 | 3 | 9),
            Self::Mentions => notification_type == 1,
            Self::Likes => matches!(notification_type, 5 | 25),
            Self::Messages => matches!(notification_type, 6 | 7),
        }
    }
}

/// 绑定站点、会话代次与已确认用户 ID 的缓存归属键，隔离跨站与同站换号响应。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) struct SessionIdentityKey {
    pub site: ForumSite,
    pub session_gen: u64,
    pub user_id: Option<u64>,
}

#[derive(Clone, Copy)]
pub(crate) struct UiWriteScopeSnapshot {
    pub site: ForumSite,
    pub switch_gen: u64,
    pub identity: SessionIdentityKey,
    pub committed_detail_gen: u64,
}

struct DeeplinkInboxInner {
    queue: VecDeque<String>,
    wake_tx: Option<mpsc::UnboundedSender<()>>,
    closed: bool,
}

/// 线程安全的可唤醒深链收件箱：支持运行期异步通知并在真关窗退出时先关闸再同步排空。
pub(crate) struct DeeplinkInbox {
    inner: std::sync::Mutex<DeeplinkInboxInner>,
}

impl DeeplinkInbox {
    pub(crate) fn new() -> (Arc<Self>, mpsc::UnboundedReceiver<()>) {
        let (tx, rx) = mpsc::unbounded();
        let inbox = Arc::new(Self {
            inner: std::sync::Mutex::new(DeeplinkInboxInner {
                queue: VecDeque::new(),
                wake_tx: Some(tx),
                closed: false,
            }),
        });
        (inbox, rx)
    }

    pub(crate) fn push(&self, uri: String) -> bool {
        let Ok(mut guard) = self.inner.lock() else {
            return false;
        };
        if guard.closed {
            return false;
        }
        let Some(tx) = guard.wake_tx.as_ref() else {
            return false;
        };
        if tx.unbounded_send(()).is_err() {
            guard.wake_tx = None;
            return false;
        }
        guard.queue.push_back(uri);
        true
    }

    pub(crate) fn drain_pending(&self) -> Vec<String> {
        let Ok(mut guard) = self.inner.lock() else {
            return Vec::new();
        };
        guard.queue.drain(..).collect()
    }

    pub(crate) fn close_and_drain(&self) -> Vec<String> {
        let Ok(mut guard) = self.inner.lock() else {
            return Vec::new();
        };
        guard.closed = true;
        guard.wake_tx = None;
        guard.queue.drain(..).collect()
    }
}

/// 通知中心面板状态。
#[derive(Default)]
pub(crate) struct NotificationsPanelState {
    pub open: bool,
    pub unread_only: bool,
    pub type_filter: NotificationTypeFilter,
    pub loading: bool,
    pub req_gen: u64,
    pub items: Vec<NotificationItem>,
    pub items_identity: Option<SessionIdentityKey>,
    #[allow(dead_code)]
    pub total_rows: usize,
}

/// 多标签页标识：支持话题、个人中心（`None` 表示当前登录/个人页）、设置中心与 LD 士多在右侧共享标签栏切换。
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(crate) enum WorkspaceTabKind {
    Topic(u64),
    Profile(Option<String>),
    Settings,
    LdStore,
}

impl WorkspaceTabKind {
    pub(crate) fn dom_key(&self) -> String {
        match self {
            Self::Topic(id) => format!("topic-{id}"),
            Self::Profile(None) => "profile-self".to_string(),
            Self::Profile(Some(uname)) => format!("profile-{}", uname.to_lowercase()),
            Self::Settings => "settings".to_string(),
            Self::LdStore => "ld-store".to_string(),
        }
    }
}

/// Cloudflare 过盾校验三态：常规 / 后台隐藏自动过盾中 / 需要手动人机校验。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) enum CfVerifyPhase {
    #[default]
    Idle,
    AutoVerifying,
    ManualRequired,
}

/// 右栏顶部多标签项（最多保留 16 个，普通点击复用单预览槽 `is_preview = true`，通知/深链创建保留标签 `is_preview = false`）。
#[derive(Debug, Clone)]
pub(crate) struct WorkspaceTab {
    pub kind: WorkspaceTabKind,
    pub title: String,
    #[allow(dead_code)]
    pub slug: String,
    pub scroll_y: f32,
    pub last_post_number: Option<u32>,
    pub pinned: bool,
    pub is_preview: bool,
    pub last_accessed_seq: u64,
    pub pending_target_post: Option<u32>,
    pub background_open_gen: u64,
}

/// 历史前进/后退导航方向与提交意图（严格在导航实际提交时更新历史栈，失败或被取代时零副作用）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum HistoryNavDirection {
    Back,
    Forward,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct HistoryNavIntent {
    pub direction: HistoryNavDirection,
    pub target: NavSnapshot,
}

/// 统一话题导航可选项（显式穿透强制刷新、历史栈恢复与楼层定位意图）。
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub(crate) struct TopicNavigationOptions {
    pub explicit_post: Option<u32>,
    pub preserve_scroll_post: Option<u32>,
    pub open_as_retained: bool,
    pub force_refresh: bool,
    pub allow_detail_resume_fallback: bool,
    pub allow_last_read_divider: bool,
    pub history_nav: Option<HistoryNavIntent>,
}

/// 认证或过盾中断后的待恢复话题导航意图（绑定会话身份、导航代次与标签清空代次，防止错盖新导航）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct PendingTopicNavigationRetry {
    pub site: ForumSite,
    pub identity: SessionIdentityKey,
    pub nav_gen: u64,
    pub tabs_reset_gen: u64,
    pub topic_id: u64,
    pub options: TopicNavigationOptions,
}

pub(crate) type UncertainSubmissionKey = (ForumSite, Option<u64>, SubmissionTargetKey);

/// 云端同键草稿写入账本条目（与当前编辑器实例生命周期解耦，防止脱离实例后旧重发误删云稿）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct CloudDraftLedgerEntry {
    pub sequence: u32,
    pub content_version: u64,
    pub fingerprint: String,
    pub saved_by_instance_id: Option<u64>,
}

/// 写请求提交时冻结的不可变上下文快照（严格隔离站点、会话代次、作者、编辑器实例与内容版本）。
#[derive(Clone)]
pub(crate) struct ComposerSubmissionContext {
    pub submission_id: u64,
    pub composer_instance_id: Option<u64>,
    pub content_version: u64,
    pub pinned_client: DiscourseClient,
    pub site: ForumSite,
    pub session_gen: u64,
    pub author_user_id: Option<u64>,
    pub author_username: Option<String>,
    pub mode: ComposerMode,
    pub topic_id: Option<u64>,
    pub reply_to_post_number: Option<u32>,
    pub title: String,
    pub tags: Vec<String>,
    pub selected_category_id: Option<u32>,
    pub raw: String,
    pub pre_submit_last_post_id: Option<u64>,
    pub pre_submit_last_post_number: Option<u32>,
    pub draft_key: String,
    pub draft_sequence: u32,
    pub submitted_draft_fingerprint: Option<String>,
}

impl ComposerSubmissionContext {
    pub(crate) fn uncertain_key(&self) -> UncertainSubmissionKey {
        (self.site, self.author_user_id, self.mode.target_key())
    }
}

/// 同站切号过渡期停放的原账号编辑器与未决对账状态（失败无损恢复，成功即随旧会话释放）。
struct ParkedSwitchComposerState {
    prev_identity: SessionIdentityKey,
    was_auth_verify_in_flight: bool,
    parked_cf_challenge_url: Option<String>,
    composer: Option<ComposerState>,
    composer_minimized: bool,
    active_composer_submission_id: Option<u64>,
    uncertain_submissions: HashMap<UncertainSubmissionKey, UncertainSubmissionState>,
    last_saved_draft_fingerprint: Option<String>,
    last_draft_saved_at: Option<Instant>,
    in_flight_submit_targets: HashMap<InFlightSubmitTargetKey, u64>,
    in_flight_resend_backups: HashMap<u64, UncertainSubmissionState>,
    pending_upload_replacements: Vec<(Option<u64>, String, String)>,
    in_flight_draft_save_seq: Option<u64>,
    pending_draft_resave: bool,
    stashed_mb_events: Vec<MessageBusEvent>,
    settled_notices: Vec<String>,
}

/// 真关窗或退出前待同步收口的已确认深链关键动作（OAuth 兑换落盘 / 通知核验标读）。
#[derive(Default)]
struct PendingShutdownDeeplinkFlush {
    oauth_redeems: Vec<(ForumSite, String, Option<String>, PersistedSession)>,
    notif_marks: Vec<(DiscourseClient, u64, Option<u64>, Option<u32>)>,
}

/// 发出后结果未知的写请求只读核对阶段。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum UncertainReconcilePhase {
    Idle,
    Checking,
    FoundUniqueReply {
        topic_id: u64,
        post_id: u64,
        post_number: u32,
    },
    FoundMultipleReplies {
        count: usize,
    },
    NotFoundYet,
    EditVerified {
        topic_id: u64,
        post_id: u64,
        post_number: u32,
        matches_submitted: bool,
    },
    CheckFailed(String),
}

/// 发出后结果未知的写请求保护态与交互操作条数据。
#[derive(Clone)]
pub(crate) struct UncertainSubmissionState {
    pub ctx: ComposerSubmissionContext,
    pub error_summary: String,
    pub timed_out: bool,
    pub phase: UncertainReconcilePhase,
}

/// 设置中心左侧导航分类。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) enum SettingsCategory {
    #[default]
    Appearance,
    ListCards,
    ReadingComposer,
    Notifications,
    ContentFilter,
    NetworkProxy,
    Shortcuts,
    AiTools,
    DataAbout,
}

/// 可自定义录键的全局快捷键动作（15 项）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ShortcutAction {
    Search,
    Refresh,
    NewTopic,
    Reply,
    NextTopic,
    PrevTopic,
    CloseTab,
    OpenSettings,
    ToggleRail,
    PinTab,
    ScrollTop,
    ScrollBottom,
    LikeTopic,
    BookmarkTopic,
    ToggleTheme,
}

impl ShortcutAction {
    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::Search => "打开全站/列表搜索栏",
            Self::Refresh => "刷新当前列表或帖子",
            Self::NewTopic => "发布新话题",
            Self::Reply => "快捷回复当前话题",
            Self::NextTopic => "选中下一篇帖子",
            Self::PrevTopic => "选中上一篇帖子",
            Self::CloseTab => "关闭当前右侧标签页",
            Self::OpenSettings => "打开设置中心标签页",
            Self::ToggleRail => "展开/收起左侧导航栏",
            Self::PinTab => "固定/取消固定当前标签页",
            Self::ScrollTop => "帖子详情滚动回顶部",
            Self::ScrollBottom => "帖子详情直达底部",
            Self::LikeTopic => "点赞当前话题主楼",
            Self::BookmarkTopic => "收藏当前话题",
            Self::ToggleTheme => "快速切换浅色/深色主题",
        }
    }
}

fn normalize_shortcut_key_token(raw: &str) -> Option<String> {
    let lower = raw.trim().to_ascii_lowercase();
    if lower.is_empty()
        || matches!(
            lower.as_str(),
            "control" | "ctrl" | "shift" | "alt" | "meta" | "super" | "command" | "win" | "os"
        )
    {
        return None;
    }
    let normalized = match lower.as_str() {
        "comma" | "," => ",".to_string(),
        "period" | "." => ".".to_string(),
        "slash" | "/" => "/".to_string(),
        "space" | " " => "Space".to_string(),
        "enter" | "return" => "Enter".to_string(),
        "escape" | "esc" => "Escape".to_string(),
        "tab" => "Tab".to_string(),
        _ if lower.len() == 1 => lower.to_ascii_uppercase(),
        _ => {
            let mut chars = lower.chars();
            let first = chars.next()?;
            format!("{}{}", first.to_ascii_uppercase(), chars.as_str())
        }
    };
    Some(normalized)
}

pub(crate) fn format_keystroke_combo(ks: &gpui_kit::Keystroke) -> Option<String> {
    let key_token = normalize_shortcut_key_token(&ks.key)?;
    let mut parts: Vec<&str> = Vec::new();
    if ks.modifiers.control || ks.modifiers.platform {
        parts.push("Ctrl");
    }
    if ks.modifiers.alt {
        parts.push("Alt");
    }
    if ks.modifiers.shift {
        parts.push("Shift");
    }
    parts.push(&key_token);
    Some(parts.join("+"))
}

pub(crate) fn matches_shortcut_spec(spec: &str, ks: &gpui_kit::Keystroke) -> bool {
    let Some(actual) = format_keystroke_combo(ks) else {
        return false;
    };
    let mut want_ctrl = false;
    let mut want_alt = false;
    let mut want_shift = false;
    let mut want_key: Option<String> = None;

    for raw_part in spec.split('+') {
        let token = raw_part.trim();
        if token.eq_ignore_ascii_case("ctrl") || token.eq_ignore_ascii_case("control") {
            want_ctrl = true;
        } else if token.eq_ignore_ascii_case("alt") {
            want_alt = true;
        } else if token.eq_ignore_ascii_case("shift") {
            want_shift = true;
        } else if let Some(norm) = normalize_shortcut_key_token(token) {
            want_key = Some(norm);
        }
    }

    let Some(key_token) = want_key else {
        return false;
    };
    let mut expected_parts: Vec<&str> = Vec::new();
    if want_ctrl {
        expected_parts.push("Ctrl");
    }
    if want_alt {
        expected_parts.push("Alt");
    }
    if want_shift {
        expected_parts.push("Shift");
    }
    expected_parts.push(&key_token);
    actual.eq_ignore_ascii_case(&expected_parts.join("+"))
}

/// 个人中心 / 用户资料面板页签。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) enum ProfileTab {
    #[default]
    CreatedTopics,
    Replies,
    Likes,
    Bookmarks,
    PrivateMessages,
    Badges,
    TrustLevel,
    Groups,
    CloudHistory,
    ReadLater,
    LocalHistory,
    AccountSecurity,
    EcoLdc,
    EcoCdk,
}

/// 生态子站（LDC / CDK）OAuth 授权确认弹窗状态。
#[derive(Debug, Clone)]
pub(crate) struct EcoOAuthDialogState {
    pub service: EcoServiceKind,
    pub preparing: bool,
    pub submitting: bool,
    pub prepared: Option<EcoOAuthPrepared>,
    pub error: Option<String>,
    pub cf_challenge_url: Option<String>,
}

/// 顶部居中语义提示级别（对齐 CFluxDo Toast）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ToastLevel {
    Info,
    Success,
    Warning,
    Error,
}

/// 顶部居中 Toast 状态。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ToastState {
    pub level: ToastLevel,
    pub message: String,
    pub action_cf: bool,
    pub action_topic: Option<(u64, Option<u32>)>,
    pub persist: bool,
}

/// 个人主页、书签、私信与历史面板状态。
#[derive(Default)]
pub(crate) struct ProfilePanelState {
    pub target_username: String,
    pub active_tab: ProfileTab,
    #[allow(dead_code)]
    pub loading_header: bool,
    pub loading_list: bool,
    pub profile: Option<UserProfile>,
    pub summary: Option<UserSummaryStats>,
    pub topics: Vec<TopicListItem>,
    pub user_actions: Vec<UserActionItem>,
    pub bookmarks: Vec<BookmarkEntry>,
    pub badges: Vec<UserBadgeItem>,
    pub groups: Vec<GroupItem>,
    pub group_filter_mine: bool,
    pub group_search_query: String,
    pub group_has_more: bool,
    pub group_action_in_flight: HashSet<u64>,
    pub trust_progress: Option<TrustLevelProgress>,
    pub trust_error: Option<String>,
    pub pm_sent_mode: bool,
    pub pm_composer_open: bool,
    pub pm_submitting: bool,
    pub header_req_gen: u64,
    pub tab_req_gen: u64,
    pub write_epoch: u64,
}

impl ProfilePanelState {
    pub(crate) fn reset_transient_write_locks(&mut self) {
        self.write_epoch = self.write_epoch.wrapping_add(1);
        self.group_action_in_flight.clear();
        self.pm_submitting = false;
    }

    pub(crate) fn reset_for_handoff(&mut self) {
        let next_epoch = self.write_epoch.wrapping_add(1);
        *self = Self {
            write_epoch: next_epoch,
            ..Self::default()
        };
    }
}

/// Discourse Chat 双栏聊天浮层状态。
#[derive(Default)]
pub(crate) struct ChatOverlayState {
    pub open: bool,
    pub loading_channels: bool,
    pub channels_error: Option<String>,
    pub channels: MyChatChannels,
    pub active_channel_id: Option<u64>,
    pub messages: Vec<ChatMessageItem>,
    pub loading_messages: bool,
    pub loading_more: bool,
    pub can_load_more_past: bool,
    pub messages_error: Option<String>,
    pub sending: bool,
    pub reply_to: Option<(u64, String, String)>,
    pub req_gen: u64,
    // Tier 2: 浏览公开频道 / 串回复面板 / 图片上传 / 消息搜索
    pub browsing_channels: bool,
    pub browse_loading: bool,
    pub browse_error: Option<String>,
    pub browse_channels: Vec<ChatChannelItem>,
    pub browse_filter_query: String,
    pub channel_membership_in_flight: HashSet<u64>,
    pub active_thread_id: Option<u64>,
    pub active_thread_root: Option<ChatMessageItem>,
    pub thread_messages: Vec<ChatMessageItem>,
    pub thread_loading: bool,
    pub thread_error: Option<String>,
    pub thread_sending: bool,
    pub thread_req_gen: u64,
    pub pending_uploads: Vec<(u64, String, Option<String>)>,
    pub uploading_count: usize,
    pub thread_pending_uploads: Vec<(u64, String, Option<String>)>,
    pub thread_uploading_count: usize,
    pub search_open: bool,
    pub search_loading: bool,
    pub search_error: Option<String>,
    pub search_results: Vec<ChatMessageItem>,
    pub search_has_more: bool,
    pub search_offset: u32,
    pub search_all_channels: bool,
    pub search_req_gen: u64,
    pub write_epoch: u64,
}

impl ChatOverlayState {
    pub(crate) fn reset_transient_write_locks(&mut self) {
        self.write_epoch = self.write_epoch.wrapping_add(1);
        self.sending = false;
        self.thread_sending = false;
        self.thread_loading = false;
        self.uploading_count = 0;
        self.thread_uploading_count = 0;
        self.channel_membership_in_flight.clear();
    }

    pub(crate) fn reset_for_handoff(&mut self) {
        let next_epoch = self.write_epoch.wrapping_add(1);
        *self = Self {
            write_epoch: next_epoch,
            ..Self::default()
        };
    }
}

/// 用户资料小卡片弹窗状态。
#[derive(Default)]
pub(crate) struct UserCardOverlayState {
    pub username: String,
    pub loading: bool,
    pub error: Option<String>,
    pub card: Option<UserCardInfo>,
    pub follow_in_flight: bool,
    pub req_gen: u64,
}

/// Boost 胶囊 400ms 悬停弹出的轻量用户信息卡片状态。
#[derive(Clone, Debug)]
pub(crate) struct BoostHoverCardState {
    pub boost_id: i64,
    pub topic_id: u64,
    pub username: String,
    pub fallback_display_name: String,
    pub fallback_avatar_url: Option<String>,
    pub anchor_bounds: Bounds<Pixels>,
    pub loading: bool,
    pub error: Option<String>,
    pub card: Option<UserCardInfo>,
}

/// 书签定时提醒预设选项。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) enum BookmarkReminderPreset {
    #[default]
    KeepOrNone,
    Clear,
    InHours(u32),
}

/// 书签备注与提醒编辑弹窗状态。
#[derive(Clone, Debug)]
pub(crate) struct BookmarkDialogState {
    pub bookmarkable_type: &'static str,
    pub bookmarkable_id: u64,
    pub existing_bookmark_id: Option<u64>,
    pub target_label: String,
    pub reminder_preset: BookmarkReminderPreset,
    pub current_reminder_at: Option<String>,
    pub submitting: bool,
}

/// 帖子编辑历史（Revision Diff）弹窗状态。
#[derive(Clone, Debug)]
pub(crate) struct PostRevisionDialogState {
    pub post_id: u64,
    pub post_number: u32,
    pub current_version: u32,
    pub loading: bool,
    pub error: Option<String>,
    pub detail: Option<PostRevisionDetail>,
    pub side_by_side: bool,
    pub req_gen: u64,
}

/// 已进入渲染态的详情数据（含预清洗楼层、已加载 ID 索引与归属身份标签）。
#[derive(Clone)]
pub(crate) struct ActiveTopicDetail {
    pub data: TopicDetailData,
    pub rendered_posts: Vec<RenderedPost>,
    pub loaded_post_ids: HashSet<u64>,
    pub last_read_divider_post: Option<u32>,
    pub last_synced_at: Instant,
    pub reported_read_posts: HashSet<u32>,
    pub owner_identity: Option<SessionIdentityKey>,
    pub pending_realtime_tail_post_number: Option<u32>,
}

impl ActiveTopicDetail {
    #[cfg(test)]
    fn from_data(data: TopicDetailData, site_origin: &str) -> Self {
        Self::from_data_with_identity(data, site_origin, None)
    }

    fn from_data_with_identity(
        mut data: TopicDetailData,
        site_origin: &str,
        owner_identity: Option<SessionIdentityKey>,
    ) -> Self {
        let mut loaded_post_ids = HashSet::with_capacity(data.posts.len());
        data.posts.sort_by_key(|p| p.post_number);
        let rendered_posts = data
            .posts
            .iter()
            .map(|p| {
                loaded_post_ids.insert(p.id);
                build_rendered_post(p.clone(), site_origin)
            })
            .collect();
        let mut reported_read_posts = HashSet::new();
        if let Some(last_read) = data.last_read_post_number {
            for p in &data.posts {
                if p.post_number <= last_read {
                    reported_read_posts.insert(p.post_number);
                }
            }
        }
        Self {
            data,
            rendered_posts,
            loaded_post_ids,
            last_read_divider_post: None,
            last_synced_at: Instant::now(),
            reported_read_posts,
            owner_identity,
            pending_realtime_tail_post_number: None,
        }
    }

    fn append_posts(&mut self, new_posts: Vec<TopicPost>, site_origin: &str) {
        let mut added = false;
        for post in new_posts {
            if self.loaded_post_ids.insert(post.id) {
                self.rendered_posts
                    .push(build_rendered_post(post.clone(), site_origin));
                self.data.posts.push(post);
                added = true;
            }
        }
        if added {
            self.data.posts.sort_by_key(|p| p.post_number);
            self.rendered_posts.sort_by_key(|rp| rp.post.post_number);
        }
    }

    fn upsert_post(&mut self, post: TopicPost, site_origin: &str) {
        let post_id = post.id;
        let new_rendered = build_rendered_post(post.clone(), site_origin);

        if let Some(pos) = self.rendered_posts.iter().position(|r| r.post.id == post_id) {
            self.rendered_posts[pos] = new_rendered;
        } else {
            self.loaded_post_ids.insert(post_id);
            if !self.data.stream_post_ids.contains(&post_id) {
                self.data.stream_post_ids.push(post_id);
            }
            self.rendered_posts.push(new_rendered);
            self.rendered_posts.sort_by_key(|r| r.post.post_number);
        }

        if let Some(pos) = self.data.posts.iter().position(|p| p.id == post.id) {
            self.data.posts[pos] = post;
        } else {
            self.data.posts.push(post);
            self.data.posts.sort_by_key(|p| p.post_number);
        }
    }

    /// 合并实时流增量帖子：已载入楼层就地刷新，新增尾楼仅在保持流连续性时写入正文，否则仅安全更新计数防空洞。
    pub(crate) fn apply_realtime_posts_batch(
        &mut self,
        posts: Vec<TopicPost>,
        is_new_post: bool,
        site_origin: &str,
    ) -> (usize, bool) {
        let mut revised_or_updated = 0usize;
        let mut deferred_new = Vec::new();
        let max_loaded_no = self
            .rendered_posts
            .iter()
            .map(|r| r.post.post_number)
            .max()
            .unwrap_or(0);
        let known_tail_no = self.data.highest_post_number.max(max_loaded_no);

        for post in posts {
            if self.loaded_post_ids.contains(&post.id) {
                self.upsert_post(post, site_origin);
                revised_or_updated += 1;
            } else {
                deferred_new.push(post);
            }
        }

        if deferred_new.is_empty() {
            if is_new_post {
                self.data.posts_count = self
                    .data
                    .posts_count
                    .max(self.rendered_posts.len() as u32);
            }
            return (revised_or_updated, false);
        }

        deferred_new.sort_by_key(|p| p.post_number);
        let min_new_no = deferred_new.first().map(|p| p.post_number).unwrap_or(0);
        let max_new_no = deferred_new.last().map(|p| p.post_number).unwrap_or(0);
        let authoritative_tail_loaded = self.later_stream_post_ids_remaining_count() == 0;
        let contiguous_tail = !self.rendered_posts.is_empty()
            && authoritative_tail_loaded
            && !self.has_internal_stream_gap()
            && !self.would_create_stream_gap_with(&deferred_new)
            && min_new_no > max_loaded_no
            && min_new_no <= max_loaded_no.saturating_add(1)
            && deferred_new
                .windows(2)
                .all(|w| w[1].post_number <= w[0].post_number.saturating_add(1));

        if contiguous_tail {
            let mut added_new = 0usize;
            for post in deferred_new {
                self.upsert_post(post, site_origin);
                added_new += 1;
            }
            self.data.highest_post_number = self.data.highest_post_number.max(max_new_no);
            self.data.posts_count = self
                .data
                .posts_count
                .max(self.rendered_posts.len() as u32)
                .max(max_new_no);
            if self
                .pending_realtime_tail_post_number
                .is_some_and(|pending| max_new_no >= pending)
            {
                self.pending_realtime_tail_post_number = None;
            }
            (revised_or_updated + added_new, added_new > 0)
        } else {
            self.data.highest_post_number = self.data.highest_post_number.max(max_new_no);
            self.data.posts_count = self
                .data
                .posts_count
                .max(self.rendered_posts.len() as u32 + deferred_new.len() as u32)
                .max(max_new_no);
            let stream_contiguous = self.pending_realtime_tail_post_number.is_none()
                && min_new_no > known_tail_no
                && min_new_no <= known_tail_no.saturating_add(1)
                && deferred_new
                    .windows(2)
                    .all(|w| w[1].post_number <= w[0].post_number.saturating_add(1));
            if stream_contiguous {
                for post in &deferred_new {
                    if !self.data.stream_post_ids.contains(&post.id) {
                        self.data.stream_post_ids.push(post.id);
                    }
                }
            } else {
                // 出现跳号/流断层时单独记录未同步尾标，避免抬高 highest_post_number 后永久阻塞后续补流
                self.pending_realtime_tail_post_number = Some(
                    self.pending_realtime_tail_post_number
                        .unwrap_or(0)
                        .max(max_new_no),
                );
            }
            (revised_or_updated, false)
        }
    }

    pub(crate) fn update_post_in_place(&mut self, post_id: u64, mut updater: impl FnMut(&mut TopicPost)) {
        if let Some(rp) = self.rendered_posts.iter_mut().find(|r| r.post.id == post_id) {
            updater(&mut rp.post);
        }
        if let Some(p) = self.data.posts.iter_mut().find(|p| p.id == post_id) {
            updater(p);
        }
    }

    fn first_loaded_stream_index(&self) -> Option<usize> {
        self.data
            .stream_post_ids
            .iter()
            .position(|id| self.loaded_post_ids.contains(id))
    }

    fn last_loaded_stream_index(&self) -> Option<usize> {
        self.data
            .stream_post_ids
            .iter()
            .rposition(|id| self.loaded_post_ids.contains(id))
    }

    pub(crate) fn earlier_remaining_count(&self) -> usize {
        let Some(first_idx) = self.first_loaded_stream_index() else {
            return 0;
        };
        self.data.stream_post_ids[..first_idx]
            .iter()
            .filter(|id| !self.loaded_post_ids.contains(id))
            .count()
    }

    fn earlier_missing_post_ids(&self, limit: usize) -> Vec<u64> {
        let Some(first_idx) = self.first_loaded_stream_index() else {
            return Vec::new();
        };
        let mut missing: Vec<u64> = self.data.stream_post_ids[..first_idx]
            .iter()
            .copied()
            .filter(|id| !self.loaded_post_ids.contains(id))
            .collect();
        if missing.len() > limit {
            missing.drain(0..(missing.len() - limit));
        }
        missing
    }

    fn later_stream_post_ids_remaining_count(&self) -> usize {
        let start = self.last_loaded_stream_index().map(|i| i + 1).unwrap_or(0);
        self.data.stream_post_ids[start..]
            .iter()
            .filter(|id| !self.loaded_post_ids.contains(id))
            .count()
    }

    pub(crate) fn later_remaining_count(&self) -> usize {
        let in_stream = self.later_stream_post_ids_remaining_count();
        if let Some(pending) = self.pending_realtime_tail_post_number {
            let max_loaded_no = self
                .rendered_posts
                .iter()
                .map(|r| r.post.post_number)
                .max()
                .unwrap_or(0);
            if pending > max_loaded_no {
                return in_stream.max((pending - max_loaded_no) as usize);
            }
        }
        in_stream
    }

    pub(crate) fn has_internal_stream_gap(&self) -> bool {
        let (Some(first_idx), Some(last_idx)) = (
            self.first_loaded_stream_index(),
            self.last_loaded_stream_index(),
        ) else {
            return false;
        };
        self.data.stream_post_ids[first_idx..=last_idx]
            .iter()
            .any(|id| !self.loaded_post_ids.contains(id))
    }

    pub(crate) fn is_stream_fully_loaded(&self) -> bool {
        !self.rendered_posts.is_empty()
            && self.earlier_remaining_count() == 0
            && self.later_remaining_count() == 0
            && !self.has_internal_stream_gap()
    }

    fn would_create_stream_gap_with(&self, incoming_posts: &[TopicPost]) -> bool {
        if self.loaded_post_ids.is_empty() || incoming_posts.is_empty() {
            return false;
        }
        let mut combined = self.loaded_post_ids.clone();
        for p in incoming_posts {
            combined.insert(p.id);
        }
        let Some(first_idx) = self
            .data
            .stream_post_ids
            .iter()
            .position(|id| combined.contains(id))
        else {
            return false;
        };
        let Some(last_idx) = self
            .data
            .stream_post_ids
            .iter()
            .rposition(|id| combined.contains(id))
        else {
            return false;
        };
        self.data.stream_post_ids[first_idx..=last_idx]
            .iter()
            .any(|id| !combined.contains(id))
    }

    fn reconcile_pending_realtime_tail_with_fresh(&mut self, fresh: &TopicDetailData) {
        if let Some(pending) = self.pending_realtime_tail_post_number
            && (fresh.highest_post_number >= pending
                || fresh.posts.iter().any(|p| p.post_number >= pending)
                || fresh.stream_post_ids.len() >= pending as usize)
        {
            self.pending_realtime_tail_post_number = None;
        }
    }

    fn replace_loaded_window(&mut self, mut fresh: TopicDetailData, site_origin: &str) {
        merge_topic_detail_metadata(&mut self.data, &fresh);
        self.reconcile_pending_realtime_tail_with_fresh(&fresh);
        fresh.posts.sort_by_key(|p| p.post_number);
        let mut loaded_post_ids = HashSet::with_capacity(fresh.posts.len());
        let rendered_posts: Vec<RenderedPost> = fresh
            .posts
            .iter()
            .map(|p| {
                loaded_post_ids.insert(p.id);
                build_rendered_post(p.clone(), site_origin)
            })
            .collect();
        if let Some(last_read) = fresh.last_read_post_number {
            for p in &fresh.posts {
                if p.post_number <= last_read {
                    self.reported_read_posts.insert(p.post_number);
                }
            }
        }
        self.data.posts = fresh.posts;
        self.rendered_posts = rendered_posts;
        self.loaded_post_ids = loaded_post_ids;
        self.last_synced_at = Instant::now();
    }

    /// 合并定向跳楼响应：相邻或重叠时直接合并，若跨越未加载区段则切换至连续目标阅读窗口以保留上下分页能力。
    pub(crate) fn apply_jump_window(&mut self, fresh: TopicDetailData, site_origin: &str) {
        merge_topic_detail_metadata(&mut self.data, &fresh);
        self.reconcile_pending_realtime_tail_with_fresh(&fresh);
        if self.would_create_stream_gap_with(&fresh.posts) {
            self.replace_loaded_window(fresh, site_origin);
        } else {
            self.append_posts(fresh.posts, site_origin);
        }
    }

    /// 合并后台尾部增量同步：保持当前窗口连续性；若新窗口与当前已载区段存在断层则仅刷新流元数据而不制造中段空洞。
    pub(crate) fn apply_background_tail_sync(
        &mut self,
        fresh: &TopicDetailData,
        site_origin: &str,
    ) -> usize {
        merge_topic_detail_metadata(&mut self.data, fresh);
        self.reconcile_pending_realtime_tail_with_fresh(fresh);
        self.last_synced_at = Instant::now();
        if self.would_create_stream_gap_with(&fresh.posts) {
            return 0;
        }
        let before_len = self.rendered_posts.len();
        self.append_posts(fresh.posts.clone(), site_origin);
        self.rendered_posts.len().saturating_sub(before_len)
    }

    fn next_missing_post_ids(&self, limit: usize) -> Vec<u64> {
        let start = self.last_loaded_stream_index().map(|i| i + 1).unwrap_or(0);
        self.data.stream_post_ids[start..]
            .iter()
            .copied()
            .filter(|id| !self.loaded_post_ids.contains(id))
            .take(limit)
            .collect()
    }
}

/// 合并局部刷新/增量同步的元数据，绝不以空值覆盖已有可信 `created_by_*` 字段。
pub(crate) fn merge_topic_detail_metadata(target: &mut TopicDetailData, fresh: &TopicDetailData) {
    if !fresh.title.trim().is_empty() {
        target.title = fresh.title.clone();
    }
    if !fresh.slug.trim().is_empty() {
        target.slug = fresh.slug.clone();
    }
    target.posts_count = target.posts_count.max(fresh.posts_count);
    target.highest_post_number = target.highest_post_number.max(fresh.highest_post_number);
    if fresh.stream_post_ids.len() >= target.stream_post_ids.len() {
        target.stream_post_ids = fresh.stream_post_ids.clone();
    }
    if target.created_by_user_id.is_none() && fresh.created_by_user_id.is_some() {
        target.created_by_user_id = fresh.created_by_user_id;
    }
    let has_valid_username = target
        .created_by_username
        .as_deref()
        .is_some_and(|s| !s.trim().is_empty());
    if !has_valid_username
        && let Some(fresh_uname) = fresh
            .created_by_username
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
    {
        target.created_by_username = Some(fresh_uname.to_string());
    }
    let has_valid_name = target
        .created_by_name
        .as_deref()
        .is_some_and(|s| !s.trim().is_empty());
    if !has_valid_name
        && let Some(fresh_name) = fresh
            .created_by_name
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
    {
        target.created_by_name = Some(fresh_name.to_string());
    }
}

/// 自动解除树形视图中遮挡目标楼层的折叠祖先节点，返回是否有节点被展开。
pub(crate) fn uncollapse_nested_ancestors_for_post(
    rendered_posts: &[RenderedPost],
    collapsed_nested_posts: &mut HashSet<u64>,
    target_no: u32,
) -> bool {
    if collapsed_nested_posts.is_empty() {
        return false;
    }
    let by_no: HashMap<u32, (u64, Option<u32>)> = rendered_posts
        .iter()
        .map(|rp| (rp.post.post_number, (rp.post.id, rp.post.reply_to_post_number)))
        .collect();
    let mut changed = false;
    let mut cur_no = Some(target_no);
    let mut steps = 0usize;
    let max_steps = rendered_posts.len().saturating_add(1);
    while let Some(no) = cur_no
        && steps < max_steps
    {
        steps += 1;
        let Some(&(pid, parent_no)) = by_no.get(&no) else {
            break;
        };
        if collapsed_nested_posts.remove(&pid) {
            changed = true;
        }
        if parent_no == Some(no) {
            break;
        }
        cur_no = parent_no;
    }
    changed
}

fn estimated_post_scroll_weight(rp: &RenderedPost) -> f32 {
    let text_len = rp.clean_html.len() as f32;
    let line_breaks = rp.clean_html.matches('\n').count() as f32;
    let img_weight = (rp.images.len() as f32) * 180.0;
    let code_weight = rp
        .code_blocks
        .iter()
        .map(|cb| (cb.code.lines().count() as f32) * 20.0 + 44.0)
        .sum::<f32>();
    110.0 + ((text_len / 48.0).max(line_breaks) * 24.0 + img_weight + code_weight).min(1800.0)
}

/// 乐观计算切换某条回应后的反应集合与当前用户选中状态（对齐 Discourse Reactions）。
fn apply_optimistic_reaction_toggle(
    reactions: &[PostReaction],
    current: Option<&str>,
    target_id: &str,
) -> (Vec<PostReaction>, Option<String>) {
    let mut next: Vec<PostReaction> = reactions.to_vec();

    if let Some(prev_id) = current
        && let Some(pos) = next.iter().position(|r| r.id == prev_id)
    {
        if next[pos].count <= 1 {
            next.remove(pos);
        } else {
            next[pos].count -= 1;
        }
    }

    if current == Some(target_id) {
        return (next, None);
    }

    if let Some(pos) = next.iter().position(|r| r.id == target_id) {
        next[pos].count = next[pos].count.saturating_add(1);
    } else {
        next.push(PostReaction {
            id: target_id.to_string(),
            count: 1,
        });
        next.sort_by(|a, b| b.count.cmp(&a.count).then_with(|| a.id.cmp(&b.id)));
    }

    (next, Some(target_id.to_string()))
}

fn should_close_composer_for_tabs(
    mode: &ComposerMode,
    open_tabs: &[WorkspaceTab],
) -> bool {
    let reply_tid = match mode {
        ComposerMode::NewTopic => return false,
        ComposerMode::Reply { topic_id, .. } | ComposerMode::EditPost { topic_id, .. } => {
            *topic_id
        }
    };
    !open_tabs
        .iter()
        .any(|t| t.kind == WorkspaceTabKind::Topic(reply_tid))
}

pub(crate) fn guess_mime_and_image_flag(
    filename: &str,
    fallback_mime: Option<&str>,
) -> (String, bool) {
    let ext = filename
        .trim()
        .rsplit('.')
        .next()
        .unwrap_or("")
        .to_ascii_lowercase();
    let is_image = matches!(
        ext.as_str(),
        "png" | "jpg" | "jpeg" | "gif" | "webp" | "bmp" | "ico" | "avif" | "svg"
    );
    if let Some(m) = fallback_mime.map(str::trim).filter(|s| !s.is_empty()) {
        return (m.to_string(), is_image || m.starts_with("image/"));
    }
    let mime = match ext.as_str() {
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "bmp" => "image/bmp",
        "ico" => "image/x-icon",
        "svg" => "image/svg+xml",
        "avif" => "image/avif",
        "pdf" => "application/pdf",
        "txt" | "log" => "text/plain",
        "md" => "text/markdown",
        "json" => "application/json",
        "zip" => "application/zip",
        _ => "application/octet-stream",
    };
    (mime.to_string(), is_image)
}

pub(crate) fn build_discourse_poll_markdown(
    existing_body: &str,
    poll_type: &str,
    results_mode: &str,
    title: &str,
    options_raw: &str,
) -> Result<String, String> {
    let existing_polls = existing_body.matches("[poll").count();
    let name_attr = if existing_polls > 0 {
        format!(" name=poll{}", existing_polls + 1)
    } else {
        String::new()
    };
    let clean_type = match poll_type {
        "multiple" | "number" => poll_type,
        _ => "regular",
    };
    let clean_results = match results_mode {
        "on_vote" | "on_close" => results_mode,
        _ => "always",
    };

    let mut header = format!(
        "[poll{name_attr} type={clean_type} results={clean_results} public=true"
    );
    let opts: Vec<String> = if clean_type == "number" {
        header.push_str(" min=1 max=10 step=1]");
        Vec::new()
    } else {
        let collected: Vec<String> = options_raw
            .lines()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| {
                s.strip_prefix("* ")
                    .or_else(|| s.strip_prefix("- "))
                    .unwrap_or(s)
                    .trim()
                    .to_string()
            })
            .filter(|s| !s.is_empty())
            .collect();
        if collected.len() < 2 {
            return Err("单选或多选投票请至少填写 2 个非空选项（每行一个）".to_string());
        }
        if clean_type == "multiple" {
            header.push_str(&format!(" min=1 max={}", collected.len()));
        }
        header.push_str(" chartType=bar]");
        collected
    };

    let mut out = String::new();
    out.push_str(&header);
    out.push('\n');
    let clean_title = title.trim();
    if !clean_title.is_empty() {
        out.push_str("# ");
        out.push_str(clean_title);
        out.push('\n');
    }
    for opt in opts {
        out.push_str("* ");
        out.push_str(&opt);
        out.push('\n');
    }
    out.push_str("[/poll]");
    Ok(out)
}

/// 判断未知结果未决记录是否与当前编辑器属于同一站、同一已核验账号及同一编辑器/目标（编辑按 `post_id` 判定，避免误合空 `draft_key`）。
#[allow(clippy::too_many_arguments)]
pub(crate) fn submission_matches_composer_target(
    ctx_site: ForumSite,
    ctx_session_gen: u64,
    ctx_author_uid: Option<u64>,
    ctx_mode: &ComposerMode,
    ctx_instance_id: Option<u64>,
    active_site: ForumSite,
    active_session_gen: u64,
    active_uid: Option<u64>,
    comp_mode: &ComposerMode,
    comp_instance_id: u64,
) -> bool {
    if ctx_site != active_site
        || ctx_session_gen != active_session_gen
        || ctx_author_uid != active_uid
    {
        return false;
    }
    if ctx_instance_id == Some(comp_instance_id) {
        return true;
    }
    match (ctx_mode, comp_mode) {
        (ComposerMode::NewTopic, ComposerMode::NewTopic) => true,
        (
            ComposerMode::Reply { topic_id: a, .. },
            ComposerMode::Reply { topic_id: b, .. },
        ) => a == b,
        (
            ComposerMode::EditPost { post_id: a, .. },
            ComposerMode::EditPost { post_id: b, .. },
        ) => a == b,
        _ => false,
    }
}

/// 拆分「结算原提交与草稿清理」和「关闭/清理当前编辑器」两步判定：仅原实例、原提交 ID 与原内容版本全匹配且无更新草稿时才清理编辑器。
#[allow(clippy::too_many_arguments)]
pub(crate) fn evaluate_post_submit_cleanup(
    same_site_and_session: bool,
    active_submission_id: Option<u64>,
    ctx_submission_id: u64,
    ctx_mode: &ComposerMode,
    ctx_draft_key: &str,
    ctx_instance_id: Option<u64>,
    ctx_content_version: u64,
    active_composer: Option<(u64, u64, Option<u64>, &str)>,
) -> (bool, bool) {
    if !same_site_and_session {
        return (false, false);
    }
    let exact_composer_unchanged = active_submission_id == Some(ctx_submission_id)
        && active_composer.is_some_and(|(inst_id, content_ver, draft_saved_ver, _)| {
            ctx_instance_id == Some(inst_id)
                && content_ver == ctx_content_version
                && draft_saved_ver.is_none_or(|v| v <= ctx_content_version)
        });
    let can_delete_cloud_draft = if ctx_draft_key.is_empty()
        || matches!(ctx_mode, ComposerMode::EditPost { .. })
    {
        false
    } else if exact_composer_unchanged {
        true
    } else {
        active_composer.is_none_or(|(_, _, _, open_draft_key)| open_draft_key != ctx_draft_key)
    };
    (can_delete_cloud_draft, exact_composer_unchanged)
}

/// 判断只读对账阶段是否已取得「确认已发布」的明确证据（无证据或失败态禁止直接提供清空草稿按钮）。
pub(crate) fn uncertain_phase_has_confirm_evidence(phase: &UncertainReconcilePhase) -> bool {
    matches!(
        phase,
        UncertainReconcilePhase::FoundUniqueReply { .. }
            | UncertainReconcilePhase::EditVerified {
                matches_submitted: true,
                ..
            }
    )
}

fn draft_fingerprint(draft_key: &str, data_json: &str) -> String {
    format!("{draft_key}\n{data_json}")
}

/// 校验重发冻结旧快照是否会破坏同草稿键下较新的本地/云端草稿（Discourse 发布事务会推进序号并删去同键云端草稿）。
pub(crate) fn check_resend_frozen_snapshot_allowed(
    ctx: &ComposerSubmissionContext,
    open_composer: Option<(u64, u64, Option<u64>, &str)>,
    latest_cloud_draft_for_key: Option<&CloudDraftLedgerEntry>,
    in_flight_save_for_key: bool,
) -> Result<(), &'static str> {
    if ctx.draft_key.is_empty() || matches!(ctx.mode, ComposerMode::EditPost { .. }) {
        return Ok(());
    }
    if in_flight_save_for_key {
        return Err(
            "同一草稿键正在向云端同步草稿，请等待保存完成后再决定是否重发",
        );
    }
    if let Some((inst_id, content_ver, saved_ver, open_dkey)) = open_composer
        && open_dkey == ctx.draft_key
        && (Some(inst_id) != ctx.composer_instance_id
            || content_ver != ctx.content_version
            || saved_ver.is_some_and(|v| v > ctx.content_version))
    {
        return Err(
            "当前同一草稿键下存在更新的本地编辑或草稿内容，直接重发旧快照会导致服务端删除新草稿；请先「只读核对/放弃旧提示」后使用当前草稿发送",
        );
    }
    if let Some(ledger) = latest_cloud_draft_for_key
        && (ledger.saved_by_instance_id != ctx.composer_instance_id
            || ledger.content_version > ctx.content_version
            || ctx
                .submitted_draft_fingerprint
                .as_deref()
                .is_none_or(|sub_fp| sub_fp != ledger.fingerprint))
    {
        return Err(
            "云端同一草稿键下已保存更新草稿版本，直接重发冻结旧快照会清除该云端新草稿；请先解决或放弃旧提示后另行发送",
        );
    }
    Ok(())
}

/// 判定结算确认已发布后是否仍允许清理同键云端草稿（若云端账本已记录更新或他实例草稿则禁止删除）。
pub(crate) fn cloud_ledger_allows_delete_draft(
    ctx: &ComposerSubmissionContext,
    latest_cloud_draft_for_key: Option<&CloudDraftLedgerEntry>,
) -> bool {
    if ctx.draft_key.is_empty() || matches!(ctx.mode, ComposerMode::EditPost { .. }) {
        return false;
    }
    let Some(ledger) = latest_cloud_draft_for_key else {
        return true;
    };
    ledger.saved_by_instance_id == ctx.composer_instance_id
        && ledger.content_version <= ctx.content_version
        && ctx
            .submitted_draft_fingerprint
            .as_deref()
            .is_some_and(|sub_fp| sub_fp == ledger.fingerprint)
}

/// 分离「输入防抖」与「云端草稿序号推进」：即使保存期间用户继续输入，也始终推进 `draft_sequence`，仅在内容版本未变时标为已保存。
pub(crate) fn apply_cloud_draft_save_outcome(
    comp: &mut ComposerState,
    expected_instance_id: u64,
    draft_key: &str,
    sent_content_version: u64,
    next_seq: u32,
    key_op_still_current: bool,
) -> bool {
    if comp.instance_id != expected_instance_id || comp.draft_key != draft_key {
        return false;
    }
    comp.draft_sequence = comp.draft_sequence.max(next_seq);
    comp.draft_conflict = false;
    if key_op_still_current && comp.content_version == sent_content_version {
        comp.draft_saved_content_version = Some(sent_content_version);
        comp.draft_status = Some(format!("已自动保存草稿 (seq={next_seq})"));
        true
    } else {
        comp.draft_saved_content_version = None;
        comp.draft_status = Some(format!(
            "云端草稿序号已更新 (seq={next_seq})，当前更新内容待保存"
        ));
        false
    }
}

/// 同一 `(site, uid, draft_key)` 下保存草稿与提交/重发之间的前置双向互斥与忙碌排队判定。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum DraftSavePrecheckOutcome {
    Proceed,
    QueueBusyResave,
    BlockedByInFlightSubmit,
    BlockedByRateLimit,
    Disabled,
}

pub(crate) fn evaluate_draft_save_precheck(
    has_in_flight_submit: bool,
    has_in_flight_save: bool,
    rate_or_cf_limited: bool,
    force_save: bool,
    auto_save_enabled: bool,
) -> DraftSavePrecheckOutcome {
    if has_in_flight_submit {
        return DraftSavePrecheckOutcome::BlockedByInFlightSubmit;
    }
    if has_in_flight_save {
        return if force_save || auto_save_enabled {
            DraftSavePrecheckOutcome::QueueBusyResave
        } else {
            DraftSavePrecheckOutcome::Disabled
        };
    }
    if !force_save && !auto_save_enabled {
        return DraftSavePrecheckOutcome::Disabled;
    }
    if !force_save && rate_or_cf_limited {
        return DraftSavePrecheckOutcome::BlockedByRateLimit;
    }
    DraftSavePrecheckOutcome::Proceed
}

/// 将已结算提交（含重发与跨实例编辑器）的草稿序号安全广播至同一 `(site, uid, draft_key)` 的在开编辑器实例。
pub(crate) fn apply_settled_submission_draft_sequence(
    comp: &mut ComposerState,
    settled_draft_key: &str,
    settled_instance_id: Option<u64>,
    next_seq: u32,
    same_instance_kept_edits: bool,
    status_hint: Option<&str>,
) -> bool {
    if settled_draft_key.is_empty() || comp.draft_key != settled_draft_key {
        return false;
    }
    comp.draft_sequence = comp.draft_sequence.max(next_seq);
    comp.draft_conflict = false;
    if settled_instance_id == Some(comp.instance_id) && same_instance_kept_edits {
        comp.draft_saved_content_version = None;
        if let Some(hint) = status_hint {
            comp.draft_status = Some(hint.to_string());
        }
    }
    true
}

/// 核验外部深链携带的通知 ID 是否归属当前账号及对应话题/楼层。
pub(crate) fn verify_notification_item_for_deeplink(
    items: &[NotificationItem],
    claimed_nid: u64,
    claimed_topic_id: Option<u64>,
    claimed_post_number: Option<u32>,
) -> Option<&NotificationItem> {
    let row = items.iter().find(|n| n.id == claimed_nid)?;
    if let Some(tid) = claimed_topic_id
        && row.topic_id != Some(tid)
    {
        return None;
    }
    if let Some(pno) = claimed_post_number
        && row.post_number.is_some_and(|rp| rp != pno)
    {
        return None;
    }
    Some(row)
}

/// 严格校验 MessageBus 事件是否归属当前活跃站点、会话代次与当前账号。
pub(crate) fn message_bus_event_matches_session(
    ev: &MessageBusEvent,
    active_site: ForumSite,
    active_session_epoch: u64,
    current_user_id: Option<u64>,
) -> bool {
    let ev_origin = ev.site_origin.trim().trim_end_matches('/');
    let site_origin = active_site.base_url().trim_end_matches('/');
    !ev_origin.is_empty()
        && ev_origin.eq_ignore_ascii_case(site_origin)
        && ev.session_epoch == active_session_epoch
        && ev.user_id == current_user_id
}

/// 冷启动/切站时的会话核验结果分级（与话题列表代次彻底分离）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum BootstrapSessionResolution {
    Confirmed(CurrentUser),
    DefinitivelyLoggedOut {
        show_expired_notice: bool,
    },
    PendingVerification {
        retry_after_secs: Option<u64>,
        transient_error: bool,
    },
}

pub(crate) fn classify_bootstrap_session_outcome(
    had_saved_auth: bool,
    user_res: &Result<Option<CurrentUser>, DiscourseError>,
    topics_blocked: bool,
    topics_retry_after: Option<u64>,
) -> BootstrapSessionResolution {
    match user_res {
        Ok(Some(user)) => BootstrapSessionResolution::Confirmed(user.clone()),
        Ok(None) => {
            if topics_blocked {
                BootstrapSessionResolution::PendingVerification {
                    retry_after_secs: topics_retry_after,
                    transient_error: false,
                }
            } else {
                BootstrapSessionResolution::DefinitivelyLoggedOut {
                    show_expired_notice: had_saved_auth,
                }
            }
        }
        Err(DiscourseError::CfChallenge { .. }) => BootstrapSessionResolution::PendingVerification {
            retry_after_secs: None,
            transient_error: false,
        },
        Err(DiscourseError::RateLimited { retry_after_secs }) => {
            BootstrapSessionResolution::PendingVerification {
                retry_after_secs: *retry_after_secs,
                transient_error: false,
            }
        }
        Err(DiscourseError::Unauthorized) => BootstrapSessionResolution::DefinitivelyLoggedOut {
            show_expired_notice: had_saved_auth,
        },
        Err(_) => {
            if had_saved_auth || topics_blocked {
                BootstrapSessionResolution::PendingVerification {
                    retry_after_secs: topics_retry_after,
                    transient_error: true,
                }
            } else {
                BootstrapSessionResolution::DefinitivelyLoggedOut {
                    show_expired_notice: false,
                }
            }
        }
    }
}

/// 仅单独标读经核验确认的原匹配通知（严禁因同话题同楼层连带批标其他通知）。
pub(crate) fn plan_verified_notifications_mark_read(
    _items: &[NotificationItem],
    verified: &NotificationItem,
) -> Vec<u64> {
    if verified.read {
        Vec::new()
    } else {
        vec![verified.id]
    }
}

/// 按实际已提交成功的通知 ID 集合同步本地通知已读状态并返回实际新增已读条数。
pub(crate) fn apply_marked_notifications_to_items(
    items: &mut [NotificationItem],
    marked_ids: &[u64],
) -> u32 {
    let mut newly_read = 0u32;
    for row in items.iter_mut() {
        if marked_ids.contains(&row.id) && !row.read {
            row.read = true;
            newly_read = newly_read.saturating_add(1);
        }
    }
    newly_read
}

/// 校验当前站点会话用户是否允许执行外部深链命令（严禁跨账号越权标读或代操作）。
pub(crate) fn verify_deeplink_account_access(
    cmd_account_uid: Option<u64>,
    current_user: Option<&CurrentUser>,
    requires_login: bool,
) -> Result<(), String> {
    match current_user {
        None => {
            if let Some(uid) = cmd_account_uid {
                Err(format!(
                    "该通知属于账号 ID={uid}，当前站点尚未登录，请先登录对应账号后再查看"
                ))
            } else if requires_login {
                Err("当前站点尚未登录，请先登录后再查看通知中心".to_string())
            } else {
                Ok(())
            }
        }
        Some(user) => {
            if let Some(expected_uid) = cmd_account_uid
                && user.id != expected_uid
            {
                return Err(format!(
                    "该通知属于账号 ID={expected_uid}，与当前登录账号 @{}（ID={}）不匹配，已阻止跨账号操作",
                    user.username, user.id
                ));
            }
            Ok(())
        }
    }
}

/// 由 `/notification-alert/{uid}` 载荷构建 Windows 原生 Toast 文案与安全协议深链 URI。
pub(crate) fn build_alert_toast_content(
    site: ForumSite,
    site_origin: &str,
    payload: &NotificationAlertPayload,
    account_user_id: Option<u64>,
) -> (String, String, Option<String>) {
    let (url_tid, url_pno) = payload
        .post_url
        .as_deref()
        .and_then(|url| extract_internal_topic_id(url, site_origin))
        .map(|(t, p)| (Some(t), p))
        .unwrap_or((None, None));
    let topic_id = payload.topic_id.filter(|&id| id > 0).or(url_tid);
    let post_number = if topic_id.is_some() {
        payload.post_number.filter(|&n| n > 0).or(url_pno)
    } else {
        None
    };
    let notification_id = payload.notification_id.filter(|&id| id > 0);
    let account_uid = account_user_id.filter(|&id| id > 0);

    let launch_uri = if topic_id.is_some() || notification_id.is_some() {
        build_notification_deeplink(site, topic_id, post_number, notification_id, account_uid)
            .ok()
            .or_else(|| build_notifications_panel_deeplink(site, account_uid).ok())
    } else {
        build_notifications_panel_deeplink(site, account_uid).ok()
    };

    let title = payload
        .topic_title
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|t| format!("{} · {t}", site.display_name()))
        .unwrap_or_else(|| format!("{} · 社区新提醒", site.display_name()));

    let author_prefix = payload
        .username
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|u| format!("@{u}: "))
        .unwrap_or_default();
    let excerpt = payload
        .excerpt
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("收到一条新的互动提醒，点击查看详情");
    let body = format!("{author_prefix}{excerpt}");
    (title, body, launch_uri)
}

/// 归一化帖子 Markdown `raw` 源码（统一换行并去除行尾/首尾冗余空白，用于结果未知后的只读核对）。
pub(crate) fn normalize_post_raw_for_reconcile(raw: &str) -> String {
    raw.replace("\r\n", "\n")
        .replace('\r', "\n")
        .lines()
        .map(str::trim_end)
        .collect::<Vec<_>>()
        .join("\n")
        .trim()
        .to_string()
}

/// 严格校验只读快照楼层是否匹配「发送结果未知」的回帖提交（作者 + `reply_to_post_number` + 完整归一化 `raw`）。
pub(crate) fn matches_uncertain_reply_candidate(
    author_user_id: Option<u64>,
    author_username: Option<&str>,
    expected_topic_id: u64,
    expected_reply_to: Option<u32>,
    expected_raw: &str,
    pre_submit_last_post_number: Option<u32>,
    cand: &ReadonlyPostSnapshot,
) -> bool {
    if cand.topic_id.is_some_and(|tid| tid != expected_topic_id) {
        return false;
    }
    if let Some(pre_no) = pre_submit_last_post_number
        && cand.post_number <= pre_no
    {
        return false;
    }
    if cand.reply_to_post_number != expected_reply_to {
        return false;
    }
    let author_ok = match (author_user_id, cand.user_id) {
        (Some(exp_uid), Some(cand_uid)) => exp_uid == cand_uid,
        _ => author_username
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .is_some_and(|u| cand.username.trim().eq_ignore_ascii_case(u)),
    };
    if !author_ok {
        return false;
    }
    let expected_norm = normalize_post_raw_for_reconcile(expected_raw);
    !expected_norm.is_empty()
        && cand
            .raw
            .as_deref()
            .is_some_and(|r| normalize_post_raw_for_reconcile(r) == expected_norm)
}

/// 从只读话题楼层流快照中选择可能需要拉取 `raw` 核对的候选 `post_id` 列表。
pub(crate) fn select_candidate_post_ids_for_reconcile(
    stream: &ReadonlyTopicStreamSnapshot,
    pre_submit_last_post_id: Option<u64>,
    pre_submit_last_post_number: Option<u32>,
    author_user_id: Option<u64>,
    author_username: Option<&str>,
) -> Vec<u64> {
    let tail_slice: &[u64] = if let Some(anchor_id) = pre_submit_last_post_id
        && let Some(pos) = stream.stream_post_ids.iter().rposition(|&id| id == anchor_id)
    {
        &stream.stream_post_ids[(pos + 1)..]
    } else {
        let len = stream.stream_post_ids.len();
        &stream.stream_post_ids[len.saturating_sub(8)..]
    };

    let post_meta: HashMap<u64, &ReadonlyPostSnapshot> =
        stream.posts.iter().map(|p| (p.id, p)).collect();
    let mut candidates = Vec::new();
    for &pid in tail_slice.iter().rev().take(8) {
        if let Some(meta) = post_meta.get(&pid) {
            if let Some(pre_no) = pre_submit_last_post_number
                && meta.post_number <= pre_no
            {
                continue;
            }
            let author_matches = match (author_user_id, meta.user_id) {
                (Some(exp_uid), Some(cand_uid)) => exp_uid == cand_uid,
                _ => author_username
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .is_none_or(|u| meta.username.trim().eq_ignore_ascii_case(u)),
            };
            if !author_matches {
                continue;
            }
        }
        candidates.push(pid);
    }
    candidates.reverse();
    candidates
}

/// 联动标记同 `(topic_id, post_number)` 的未读通知，返回 `(本地新已读数, 需补发已读接口的关联 ID 列表上限 4 条)`。
fn mark_linked_notifications_read(
    items: &mut [NotificationItem],
    clicked_id: u64,
    topic_id: Option<u64>,
    post_number: Option<u32>,
) -> (u32, Vec<u64>) {
    const MAX_LINKED_MARK_READ: usize = 4;
    let mut newly_read = 0u32;
    let mut extra_ids = Vec::new();
    let link_key = topic_id.zip(post_number);
    for row in items.iter_mut() {
        let is_clicked = row.id == clicked_id;
        let is_linked = link_key
            .is_some_and(|(tid, pno)| row.topic_id == Some(tid) && row.post_number == Some(pno));
        if (is_clicked || is_linked) && !row.read {
            row.read = true;
            newly_read = newly_read.saturating_add(1);
            if !is_clicked && extra_ids.len() < MAX_LINKED_MARK_READ {
                extra_ids.push(row.id);
            }
        }
    }
    (newly_read, extra_ids)
}

/// 按每批最多 20 个楼层切分阅读计时参数，避免截断丢弃后续楼层已读上报。
fn chunk_reading_timings(post_numbers: &[u32], elapsed_ms: u64) -> Vec<Vec<(u32, u64)>> {
    let mut sorted: Vec<u32> = post_numbers.iter().copied().filter(|&n| n > 0).collect();
    sorted.sort_unstable();
    sorted.dedup();
    if sorted.is_empty() {
        return Vec::new();
    }
    sorted
        .chunks(20)
        .map(|chunk| {
            let per_post_ms = (elapsed_ms / (chunk.len() as u64).max(1)).clamp(800, 60_000);
            chunk.iter().map(|&n| (n, per_post_ms)).collect()
        })
        .collect()
}

/// 通知推送计数增量聚合（支持仅下发普通/高优先级单边字段的载荷）。
pub(crate) fn compute_unread_notifications_from_bus(
    data: &serde_json::Value,
    prev_count: u32,
) -> u32 {
    let new_unread = data
        .get("unread_notifications")
        .and_then(|v| v.as_u64())
        .map(|v| v as u32);
    let new_hp = data
        .get("unread_high_priority_notifications")
        .or_else(|| data.get("unread_high_priority"))
        .and_then(|v| v.as_u64())
        .map(|v| v as u32);
    match (new_unread, new_hp) {
        (Some(a), Some(b)) => a.saturating_add(b),
        (Some(a), None) => a,
        (None, Some(b)) => b,
        (None, None) => prev_count.saturating_add(1),
    }
}

/// 帖子详情已渲染楼层的真实垂直布局快照（用于精确跳楼、短时重对齐与切回楼层记忆）。
#[derive(Debug, Clone, Default)]
pub(crate) struct RenderedPostLayoutSnapshot {
    pub topic_id: Option<u64>,
    pub content_origin_y: f32,
    pub raw_post_tops: Vec<(u32, f32)>,
    pub post_tops: Vec<(u32, f32)>,
    pub measured: bool,
    pub has_pending_scroll: bool,
    pub anchor_target: Option<(u64, u32, f32)>,
}

impl RenderedPostLayoutSnapshot {
    pub(crate) fn reset_for_topic(&mut self, topic_id: Option<u64>) {
        self.topic_id = topic_id;
        self.content_origin_y = 0.0;
        self.raw_post_tops.clear();
        self.post_tops.clear();
        self.measured = false;
        self.has_pending_scroll = false;
        self.anchor_target = None;
    }

    pub(crate) fn record_raw_posts(&mut self, topic_id: u64, raw_tops: Vec<(u32, f32)>) {
        if self.topic_id != Some(topic_id) {
            self.reset_for_topic(Some(topic_id));
        }
        self.raw_post_tops = raw_tops;
    }

    pub(crate) fn finalize_frame(&mut self, topic_id: u64, content_origin_y: f32) {
        if self.topic_id != Some(topic_id) {
            self.reset_for_topic(Some(topic_id));
        }
        self.content_origin_y = content_origin_y;
        self.post_tops = self
            .raw_post_tops
            .iter()
            .map(|&(no, raw_y)| (no, (raw_y - content_origin_y).max(0.0)))
            .collect();
        self.measured = true;
    }

    pub(crate) fn anchor_drifted(&self, topic_id: u64) -> bool {
        let Some((anchor_tid, anchor_post, last_top_y)) = self.anchor_target else {
            return false;
        };
        if anchor_tid != topic_id || self.topic_id != Some(topic_id) || !self.measured {
            return false;
        }
        self.post_tops
            .iter()
            .find(|&&(no, _)| no == anchor_post)
            .is_some_and(|&(_, cur_top_y)| (cur_top_y - last_top_y).abs() > 1.5)
    }
}

/// 基于真实布局快照查找目标楼层应滚动到的偏移量（预留 ~12px 顶部呼吸边距并夹紧到 `0..=max_offset_y`）。
pub(crate) fn resolve_post_scroll_y_from_snapshot(
    snap: &RenderedPostLayoutSnapshot,
    topic_id: u64,
    target_no: u32,
    max_offset_y: f32,
) -> Option<(u32, f32, f32)> {
    if snap.topic_id != Some(topic_id) || snap.post_tops.is_empty() {
        return None;
    }
    let found = snap
        .post_tops
        .iter()
        .copied()
        .find(|&(no, _)| no == target_no)
        .or_else(|| snap.post_tops.iter().copied().find(|&(no, _)| no >= target_no))?;
    let clamped_y = (found.1 - 12.0).clamp(0.0, max_offset_y.max(0.0));
    Some((found.0, clamped_y, found.1))
}

/// 结合真实楼层坐标快照与当前滚动偏移量推断当前所在楼层号（接近底部 <= 60px 时记为最后一楼）。
pub(crate) fn infer_current_post_number_from_snapshot(
    rendered_posts: &[RenderedPost],
    snap: &RenderedPostLayoutSnapshot,
    topic_id: u64,
    scrolled_y: f32,
    max_offset_y: f32,
) -> Option<u32> {
    if rendered_posts.is_empty() {
        return None;
    }
    if max_offset_y > 1.0 && (max_offset_y - scrolled_y) <= 60.0 {
        if snap.topic_id == Some(topic_id)
            && let Some(&(last_no, _)) = snap.post_tops.last()
        {
            return Some(last_no);
        }
        return rendered_posts.last().map(|rp| rp.post.post_number);
    }
    if snap.topic_id == Some(topic_id) && !snap.post_tops.is_empty() {
        let anchor_line = scrolled_y + 40.0;
        if let Some(pos) = snap
            .post_tops
            .iter()
            .rposition(|&(_, top_y)| top_y <= anchor_line)
        {
            return Some(snap.post_tops[pos].0);
        }
        return snap.post_tops.first().map(|&(no, _)| no);
    }
    if max_offset_y <= 1.0 {
        return rendered_posts.last().map(|rp| rp.post.post_number);
    }
    let ratio = (scrolled_y / max_offset_y).clamp(0.0, 1.0);
    let idx = ((rendered_posts.len().saturating_sub(1) as f32) * ratio).round() as usize;
    rendered_posts
        .get(idx.min(rendered_posts.len().saturating_sub(1)))
        .map(|rp| rp.post.post_number)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum BottomSyncDecision {
    SkipCooldownOrPending,
    ScheduleTimer { wait_ms: u64 },
    ExecuteSync { elapsed_ms: u64 },
}

/// 评估读完尾楼时的 2 秒防自锁同步决策：
/// 未满 2 秒仅挂起待同步标记并预约定时器，绝不写入 `last_bottom_sync_at`；
/// 满 2 秒后执行进度回写与计时上报。
pub(crate) fn evaluate_bottom_sync_step(
    topic_id: u64,
    later_remaining: usize,
    opened_elapsed: Duration,
    last_bottom_sync_at: Option<(u64, Instant)>,
    pending_bottom_sync_topic: Option<u64>,
) -> BottomSyncDecision {
    if later_remaining > 0 {
        return BottomSyncDecision::SkipCooldownOrPending;
    }
    if let Some((last_tid, last_at)) = last_bottom_sync_at
        && last_tid == topic_id
        && last_at.elapsed() < Duration::from_secs(2)
    {
        return BottomSyncDecision::SkipCooldownOrPending;
    }
    if opened_elapsed < Duration::from_secs(2) {
        if pending_bottom_sync_topic == Some(topic_id) {
            return BottomSyncDecision::SkipCooldownOrPending;
        }
        let wait_ms = (2100_u128.saturating_sub(opened_elapsed.as_millis())).max(100) as u64;
        return BottomSyncDecision::ScheduleTimer { wait_ms };
    }
    let elapsed_ms = (opened_elapsed.as_millis() as u64).clamp(1000, 300_000);
    BottomSyncDecision::ExecuteSync { elapsed_ms }
}

/// 将阅读到达的最高楼层进度写回本地话题列表，及时刷新未读角标与标题灰显。
fn apply_topic_read_progress(
    topics: &mut [TopicListItem],
    topic_id: u64,
    max_read_post: u32,
) -> bool {
    if max_read_post == 0 {
        return false;
    }
    let mut changed = false;
    for topic in topics.iter_mut() {
        if topic.id != topic_id {
            continue;
        }
        let prev_last = topic.last_read_post_number.unwrap_or(0);
        let next_last = prev_last
            .max(max_read_post)
            .min(topic.posts_count.max(max_read_post));
        let next_unread = topic.posts_count.saturating_sub(next_last);
        if topic.unseen
            || topic.last_read_post_number != Some(next_last)
            || topic.unread_posts != next_unread
            || topic.new_posts != 0
        {
            topic.unseen = false;
            topic.last_read_post_number = Some(next_last);
            topic.unread_posts = next_unread;
            topic.new_posts = 0;
            changed = true;
        }
    }
    changed
}

/// 解析时间轴拖动或点击比例落点，优先命中已加载区间内楼层，避免不必要网络请求。
pub(crate) fn resolve_timeline_target(
    stream_post_ids: &[u64],
    rendered_posts: &[RenderedPost],
    ratio: f32,
) -> Option<TimelineTarget> {
    if rendered_posts.is_empty() && stream_post_ids.is_empty() {
        return None;
    }
    let ratio = ratio.clamp(0.0, 1.0);
    if stream_post_ids.is_empty() {
        let idx = ((rendered_posts.len().saturating_sub(1) as f32) * ratio).round() as usize;
        return Some(TimelineTarget::LoadedIndex(
            idx,
            rendered_posts[idx].post.post_number,
        ));
    }

    let est_idx = ((stream_post_ids.len().saturating_sub(1) as f32) * ratio).round() as usize;
    if let Some(pid) = stream_post_ids.get(est_idx)
        && let Some(r_idx) = rendered_posts.iter().position(|rp| rp.post.id == *pid)
    {
        return Some(TimelineTarget::LoadedIndex(
            r_idx,
            rendered_posts[r_idx].post.post_number,
        ));
    }

    let mut min_stream_idx: Option<usize> = None;
    let mut max_stream_idx: Option<usize> = None;
    let mut best_match: Option<(usize, usize, u32)> = None;
    for (r_idx, rp) in rendered_posts.iter().enumerate() {
        if let Some(s_idx) = stream_post_ids.iter().position(|id| *id == rp.post.id) {
            min_stream_idx = Some(min_stream_idx.map_or(s_idx, |m| m.min(s_idx)));
            max_stream_idx = Some(max_stream_idx.map_or(s_idx, |m| m.max(s_idx)));
            let dist = s_idx.abs_diff(est_idx);
            if best_match.is_none_or(|(best_dist, _, _)| dist < best_dist) {
                best_match = Some((dist, r_idx, rp.post.post_number));
            }
        }
    }

    if let (Some(min_idx), Some(max_idx)) = (min_stream_idx, max_stream_idx) {
        if est_idx >= min_idx && est_idx <= max_idx
            && let Some((_, r_idx, post_no)) = best_match
        {
            return Some(TimelineTarget::LoadedIndex(r_idx, post_no));
        }
        if est_idx < min_idx {
            let first_no = rendered_posts
                .first()
                .map(|rp| rp.post.post_number)
                .unwrap_or(1);
            let delta = (min_idx - est_idx) as u32;
            return Some(TimelineTarget::UnloadedPostNo(
                first_no.saturating_sub(delta).max(1),
            ));
        }
        let last_no = rendered_posts
            .last()
            .map(|rp| rp.post.post_number)
            .unwrap_or(1);
        let delta = (est_idx - max_idx) as u32;
        return Some(TimelineTarget::UnloadedPostNo(last_no.saturating_add(delta)));
    }

    Some(TimelineTarget::UnloadedPostNo((est_idx + 1) as u32))
}

/// 标签写入/提升与 16 标签上限安全 LRU 淘汰策略。
#[derive(Debug, Clone, Default)]
pub(crate) struct TabUpsertPolicy {
    pub open_as_retained: bool,
    pub protected_for_replace: HashSet<u64>,
    pub protected_for_lru: HashSet<u64>,
    pub last_left_tab: Option<WorkspaceTabKind>,
    pub access_seq: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum TabUpsertOutcome {
    Updated,
    CapacityBlockedNoCandidate,
}

fn find_lru_evictable_tab_index(
    open_tabs: &[WorkspaceTab],
    active_tab: Option<&WorkspaceTabKind>,
    policy: &TabUpsertPolicy,
) -> Option<usize> {
    open_tabs
        .iter()
        .enumerate()
        .filter(|(_, t)| {
            if t.pinned || active_tab == Some(&t.kind) {
                return false;
            }
            if policy.last_left_tab.as_ref() == Some(&t.kind) {
                return false;
            }
            if let WorkspaceTabKind::Topic(tid) = t.kind
                && (policy.protected_for_lru.contains(&tid)
                    || policy.protected_for_replace.contains(&tid))
            {
                return false;
            }
            true
        })
        .min_by_key(|(idx, t)| (t.last_accessed_seq, *idx))
        .map(|(idx, _)| idx)
}

fn check_upsert_open_tab_capacity(
    open_tabs: &[WorkspaceTab],
    active_tab: Option<&WorkspaceTabKind>,
    kind: &WorkspaceTabKind,
    policy: &TabUpsertPolicy,
) -> TabUpsertOutcome {
    if open_tabs.iter().any(|t| &t.kind == kind) {
        return TabUpsertOutcome::Updated;
    }
    if matches!(kind, WorkspaceTabKind::Topic(_))
        && !policy.open_as_retained
        && open_tabs.iter().any(|t| {
            matches!(
                t.kind,
                WorkspaceTabKind::Topic(old_tid)
                    if !t.pinned && t.is_preview && !policy.protected_for_replace.contains(&old_tid)
            )
        })
    {
        return TabUpsertOutcome::Updated;
    }
    if open_tabs.len() >= 16
        && find_lru_evictable_tab_index(open_tabs, active_tab, policy).is_none()
    {
        return TabUpsertOutcome::CapacityBlockedNoCandidate;
    }
    TabUpsertOutcome::Updated
}

fn upsert_open_tab_with_policy(
    open_tabs: &mut Vec<WorkspaceTab>,
    detail_cache: &mut HashMap<u64, ActiveTopicDetail>,
    active_tab: Option<&WorkspaceTabKind>,
    kind: WorkspaceTabKind,
    title: &str,
    slug: &str,
    policy: &TabUpsertPolicy,
) -> TabUpsertOutcome {
    if let Some(existing) = open_tabs.iter_mut().find(|t| t.kind == kind) {
        existing.title = title.to_string();
        existing.slug = slug.to_string();
        existing.last_accessed_seq = policy.access_seq;
        if matches!(kind, WorkspaceTabKind::Topic(_)) && policy.open_as_retained {
            existing.is_preview = false;
        }
        return TabUpsertOutcome::Updated;
    }

    if let WorkspaceTabKind::Topic(new_tid) = kind {
        if !policy.open_as_retained
            && let Some(replace_idx) = open_tabs.iter().position(|t| {
                matches!(
                    t.kind,
                    WorkspaceTabKind::Topic(old_tid)
                        if !t.pinned && t.is_preview && !policy.protected_for_replace.contains(&old_tid)
                )
            })
        {
            if let WorkspaceTabKind::Topic(old_tid) = open_tabs[replace_idx].kind {
                detail_cache.remove(&old_tid);
            }
            open_tabs[replace_idx] = WorkspaceTab {
                kind: WorkspaceTabKind::Topic(new_tid),
                title: title.to_string(),
                slug: slug.to_string(),
                scroll_y: 0.0,
                last_post_number: None,
                pinned: false,
                is_preview: true,
                last_accessed_seq: policy.access_seq,
                pending_target_post: None,
                background_open_gen: 0,
            };
            // 清理多余非保护、非保留、未固定的旧预览槽，保证仅存在单预览槽。
            let mut i = 0;
            while i < open_tabs.len() {
                let keep = open_tabs[i].kind == WorkspaceTabKind::Topic(new_tid)
                    || open_tabs[i].pinned
                    || !open_tabs[i].is_preview
                    || !matches!(open_tabs[i].kind, WorkspaceTabKind::Topic(_))
                    || matches!(
                        open_tabs[i].kind,
                        WorkspaceTabKind::Topic(tid)
                            if policy.protected_for_replace.contains(&tid)
                    );
                if !keep {
                    if let WorkspaceTabKind::Topic(tid) = open_tabs[i].kind {
                        detail_cache.remove(&tid);
                    }
                    open_tabs.remove(i);
                    continue;
                }
                i += 1;
            }
            return TabUpsertOutcome::Updated;
        }

        // 需要新增新标签时，先确保不超过 16 个标签，仅从允许淘汰的未固定候选中按 LRU 淘汰。
        while open_tabs.len() >= 16 {
            let Some(remove_idx) = find_lru_evictable_tab_index(open_tabs, active_tab, policy) else {
                return TabUpsertOutcome::CapacityBlockedNoCandidate;
            };
            let removed = open_tabs.remove(remove_idx);
            if let WorkspaceTabKind::Topic(tid) = removed.kind {
                detail_cache.remove(&tid);
            }
        }

        open_tabs.push(WorkspaceTab {
            kind: WorkspaceTabKind::Topic(new_tid),
            title: title.to_string(),
            slug: slug.to_string(),
            scroll_y: 0.0,
            last_post_number: None,
            pinned: false,
            is_preview: !policy.open_as_retained,
            last_accessed_seq: policy.access_seq,
            pending_target_post: None,
            background_open_gen: 0,
        });
        return TabUpsertOutcome::Updated;
    }

    while open_tabs.len() >= 16 {
        let Some(remove_idx) = find_lru_evictable_tab_index(open_tabs, active_tab, policy) else {
            return TabUpsertOutcome::CapacityBlockedNoCandidate;
        };
        let removed = open_tabs.remove(remove_idx);
        if let WorkspaceTabKind::Topic(tid) = removed.kind {
            detail_cache.remove(&tid);
        }
    }

    open_tabs.push(WorkspaceTab {
        kind,
        title: title.to_string(),
        slug: slug.to_string(),
        scroll_y: 0.0,
        last_post_number: None,
        pinned: false,
        is_preview: false,
        last_accessed_seq: policy.access_seq,
        pending_target_post: None,
        background_open_gen: 0,
    });
    TabUpsertOutcome::Updated
}

#[allow(dead_code)]
fn upsert_open_tab_in(
    open_tabs: &mut Vec<WorkspaceTab>,
    detail_cache: &mut HashMap<u64, ActiveTopicDetail>,
    active_tab: Option<&WorkspaceTabKind>,
    kind: WorkspaceTabKind,
    title: &str,
    slug: &str,
) {
    let next_seq = open_tabs
        .iter()
        .map(|t| t.last_accessed_seq)
        .max()
        .unwrap_or(0)
        .saturating_add(1);
    let policy = TabUpsertPolicy {
        open_as_retained: !matches!(kind, WorkspaceTabKind::Topic(_)),
        protected_for_replace: HashSet::new(),
        protected_for_lru: HashSet::new(),
        last_left_tab: None,
        access_seq: next_seq,
    };
    let _ = upsert_open_tab_with_policy(
        open_tabs,
        detail_cache,
        active_tab,
        kind,
        title,
        slug,
        &policy,
    );
}

struct SyncedWebviewSession {
    staged_session: PersistedSession,
    verified_user: Option<CurrentUser>,
    cf_clearance_refreshed: bool,
    auth_cookie_ver: u64,
}

struct CookiePersistenceSnapshot {
    site: ForumSite,
    auth_ver: u64,
    eco_ver: u64,
    auth_op_gen: u64,
    cred_op: Option<u64>,
    cred_mutex: Arc<std::sync::Mutex<()>>,
    latest_cred_op_by_site: Arc<std::sync::Mutex<HashMap<ForumSite, u64>>>,
    session_opt: Option<(PersistedSession, Option<String>)>,
    eco_opt: Option<Vec<StoredCookie>>,
}

const CF_AUTO_FAILURE_COOLDOWN: Duration = Duration::from_secs(30);
const CF_AUTO_POST_ATTEMPT_COOLDOWN: Duration = Duration::from_secs(25);
const CF_AUTO_CIRCUIT_WINDOW: Duration = Duration::from_secs(180);
const CF_AUTO_CIRCUIT_MAX_ATTEMPTS: usize = 2;
const CF_AUTO_CIRCUIT_DURATION: Duration = Duration::from_secs(300);

#[derive(Debug, Clone, PartialEq, Eq)]
enum AutoCfDenyReason {
    DisabledBySetting,
    CircuitOpen { remaining_secs: u64 },
    CooldownAfterFailure { remaining_secs: u64 },
    CooldownAfterRecentAttempt { remaining_secs: u64 },
    TrippedCircuit { duration_secs: u64 },
}

/// 评估当前是否允许自动拉起隐身 WebView2 过盾，防止撞盾后连环弹盾死循环。
fn evaluate_auto_cf_eligibility(
    auto_enabled: bool,
    now: Instant,
    last_failed_at: Option<Instant>,
    last_attempt_at: Option<Instant>,
    recent_attempts: &mut VecDeque<Instant>,
    circuit_until: &mut Option<Instant>,
) -> Result<(), AutoCfDenyReason> {
    if !auto_enabled {
        return Err(AutoCfDenyReason::DisabledBySetting);
    }
    if let Some(until) = *circuit_until {
        if now < until {
            return Err(AutoCfDenyReason::CircuitOpen {
                remaining_secs: until.saturating_duration_since(now).as_secs().max(1),
            });
        }
        *circuit_until = None;
    }
    if let Some(failed_at) = last_failed_at {
        let elapsed = now.saturating_duration_since(failed_at);
        if elapsed < CF_AUTO_FAILURE_COOLDOWN {
            return Err(AutoCfDenyReason::CooldownAfterFailure {
                remaining_secs: (CF_AUTO_FAILURE_COOLDOWN - elapsed).as_secs().max(1),
            });
        }
    }
    if let Some(attempt_at) = last_attempt_at {
        let elapsed = now.saturating_duration_since(attempt_at);
        if elapsed < CF_AUTO_POST_ATTEMPT_COOLDOWN {
            return Err(AutoCfDenyReason::CooldownAfterRecentAttempt {
                remaining_secs: (CF_AUTO_POST_ATTEMPT_COOLDOWN - elapsed)
                    .as_secs()
                    .max(1),
            });
        }
    }
    while let Some(&front) = recent_attempts.front() {
        if now.saturating_duration_since(front) >= CF_AUTO_CIRCUIT_WINDOW {
            recent_attempts.pop_front();
        } else {
            break;
        }
    }
    if recent_attempts.len() >= CF_AUTO_CIRCUIT_MAX_ATTEMPTS {
        *circuit_until = Some(now + CF_AUTO_CIRCUIT_DURATION);
        recent_attempts.clear();
        return Err(AutoCfDenyReason::TrippedCircuit {
            duration_secs: CF_AUTO_CIRCUIT_DURATION.as_secs(),
        });
    }
    Ok(())
}

/// 侧边抽屉整理后的分类项（用于区分一级与二级分类缩进）。
pub(crate) struct OrderedCategory {
    pub category: SiteCategory,
    pub is_child: bool,
}

/// 将异步网络任务投递到共享 Tokio 运行时，并通过 runtime 无关的 oneshot 回传 GPUI。
pub(crate) fn spawn_tokio<T, F>(
    tokio_rt: &Arc<Runtime>,
    fut: F,
) -> impl Future<Output = anyhow::Result<T>> + 'static
where
    T: Send + 'static,
    F: Future<Output = T> + Send + 'static,
{
    let (tx, rx) = oneshot::channel();
    tokio_rt.spawn(async move {
        let result = fut.await;
        let _ = tx.send(result);
    });
    async move { rx.await.map_err(|_| anyhow::anyhow!("后台网络任务异常中止")) }
}

/// 将阻塞型系统操作（Windows 凭据管理器、注册表、RSA 密钥生成等）放到 Tokio blocking 线程池执行。
pub(crate) fn spawn_blocking_io<T, F>(
    tokio_rt: &Arc<Runtime>,
    job: F,
) -> impl Future<Output = anyhow::Result<T>> + 'static
where
    T: Send + 'static,
    F: FnOnce() -> T + Send + 'static,
{
    let (tx, rx) = oneshot::channel();
    tokio_rt.spawn_blocking(move || {
        let result = job();
        let _ = tx.send(result);
    });
    async move { rx.await.map_err(|_| anyhow::anyhow!("后台 IO 任务异常中止")) }
}

/// 支持取消信号与释放缓冲延时的 WebView2 执行线程包装器（可选注入自定义网络代理与已有 Cookie）。
fn spawn_webview_thread_cancellable(
    site: ForumSite,
    mode: AuthMode,
    proxy_url: Option<String>,
    initial_cookies: Vec<StoredCookie>,
    cancel: Arc<AtomicBool>,
    cooldown_delay: Duration,
) -> impl Future<Output = anyhow::Result<AuthResult>> + 'static {
    let (tx, rx) = oneshot::channel();
    let spawn_res = std::thread::Builder::new()
        .name("webview2-auth-host".to_string())
        .spawn(move || {
            if !cooldown_delay.is_zero() {
                std::thread::sleep(cooldown_delay);
            }
            if cancel.load(Ordering::Relaxed) {
                let _ = tx.send(Err(anyhow::anyhow!(
                    "{CF_SILENT_CANCELLED_PREFIX} 等待期间已被取消",
                )));
                return;
            }
            let dir = webview2_user_data_dir_for_site(site);
            let result = if cancel.load(Ordering::Relaxed) {
                Err(anyhow::anyhow!("{CF_SILENT_CANCELLED_PREFIX} 已被取消"))
            } else {
                run_webview_auth_with_cookies(
                    site.base_url(),
                    mode,
                    &dir,
                    proxy_url.as_deref(),
                    &initial_cookies,
                    cancel,
                )
            };
            let _ = tx.send(result);
        });

    async move {
        if let Err(err) = spawn_res {
            return Err(anyhow::anyhow!("启动 WebView2 线程失败: {err}"));
        }
        rx.await
            .map_err(|_| anyhow::anyhow!("WebView2 认证窗口通信通道已关闭"))?
    }
}

/// 按顶级板块 + 子分类（各按 `position` 升序）整理站点分类列表。
fn build_ordered_categories(categories: &[SiteCategory]) -> Vec<OrderedCategory> {
    let mut parents: Vec<&SiteCategory> = categories
        .iter()
        .filter(|c| c.parent_category_id.is_none() && !c.name.trim().is_empty())
        .collect();
    parents.sort_by_key(|c| (c.position, -(c.topic_count as isize), c.id));

    let mut children_by_parent: HashMap<u32, Vec<&SiteCategory>> = HashMap::new();
    for cat in categories {
        if let Some(pid) = cat.parent_category_id
            && !cat.name.trim().is_empty()
        {
            children_by_parent.entry(pid).or_default().push(cat);
        }
    }
    for group in children_by_parent.values_mut() {
        group.sort_by_key(|c| (c.position, -(c.topic_count as isize), c.id));
    }

    let mut ordered = Vec::with_capacity(categories.len());
    for parent in parents {
        let pid = parent.id;
        ordered.push(OrderedCategory {
            category: parent.clone(),
            is_child: false,
        });
        if let Some(children) = children_by_parent.remove(&pid) {
            for child in children {
                ordered.push(OrderedCategory {
                    category: child.clone(),
                    is_child: true,
                });
            }
        }
    }

    let mut orphan_ids: Vec<u32> = children_by_parent.keys().copied().collect();
    orphan_ids.sort_unstable();
    for pid in orphan_ids {
        if let Some(orphans) = children_by_parent.remove(&pid) {
            for cat in orphans {
                ordered.push(OrderedCategory {
                    category: cat.clone(),
                    is_child: false,
                });
            }
        }
    }

    ordered
}

/// 按输入关键词、标题屏蔽词与屏蔽用户名就地过滤已加载话题，返回匹配下标与被规则屏蔽的条数。
fn filter_loaded_topics_with_stats(
    topics: &[TopicListItem],
    query: &str,
    blocked_keywords: &[String],
    blocked_usernames: &[String],
) -> (Vec<usize>, usize) {
    let normalized = query.trim().to_ascii_lowercase();
    let terms: Vec<&str> = normalized.split_whitespace().collect();
    let kw_rules: Vec<String> = blocked_keywords
        .iter()
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty())
        .collect();
    let user_rules: Vec<String> = blocked_usernames
        .iter()
        .map(|s| s.trim().trim_start_matches('@').to_ascii_lowercase())
        .filter(|s| !s.is_empty())
        .collect();

    let mut blocked_count = 0usize;
    let mut indices = Vec::with_capacity(topics.len());

    for (idx, item) in topics.iter().enumerate() {
        let title = item.title.to_ascii_lowercase();
        let author = item.author_username.to_ascii_lowercase();
        let author_name = item
            .author_name
            .as_deref()
            .unwrap_or("")
            .to_ascii_lowercase();
        let excerpt = item
            .excerpt
            .as_deref()
            .unwrap_or("")
            .to_ascii_lowercase();

        if user_rules
            .iter()
            .any(|u| author == *u || (!author_name.is_empty() && author_name == *u))
        {
            blocked_count += 1;
            continue;
        }
        if kw_rules
            .iter()
            .any(|kw| title.contains(kw) || excerpt.contains(kw))
        {
            blocked_count += 1;
            continue;
        }

        if terms.is_empty() {
            indices.push(idx);
            continue;
        }
        let tags_joined = item.tags.join(" ").to_ascii_lowercase();
        let all_match = terms.iter().all(|term| {
            title.contains(term)
                || author.contains(term)
                || author_name.contains(term)
                || excerpt.contains(term)
                || tags_joined.contains(term)
        });
        if all_match {
            indices.push(idx);
        }
    }

    (indices, blocked_count)
}

#[cfg(test)]
fn filter_loaded_topics_with_rules(
    topics: &[TopicListItem],
    query: &str,
    blocked_keywords: &[String],
    blocked_usernames: &[String],
) -> Vec<usize> {
    filter_loaded_topics_with_stats(topics, query, blocked_keywords, blocked_usernames).0
}

#[cfg(test)]
fn filter_loaded_topics(topics: &[TopicListItem], query: &str) -> Vec<usize> {
    filter_loaded_topics_with_rules(topics, query, &[], &[])
}

/// 按 `(Cookie 名, 归一化域名, 路径)` 合并最新抓到的 Cookie。
///
/// 同域（如 `linux.do` 与 `.linux.do`）同名同路径 Cookie 由新值覆盖旧值；
/// 主站（`.linux.do`）与同根域子域（如 `connect.linux.do`）的 Cookie 各自保留，防止互相踩踏。
fn merge_cookies_by_name(
    existing: Vec<StoredCookie>,
    incoming: Vec<StoredCookie>,
) -> Vec<StoredCookie> {
    fn cookie_merge_key(cookie: &StoredCookie) -> (String, String, String) {
        let name = cookie.name.to_ascii_lowercase();
        let domain = cookie
            .domain
            .trim()
            .trim_start_matches('.')
            .to_ascii_lowercase();
        let path = if cookie.path.trim().is_empty() {
            "/".to_string()
        } else {
            cookie.path.trim().to_string()
        };
        (name, domain, path)
    }

    let mut by_key: HashMap<(String, String, String), StoredCookie> = HashMap::new();
    for cookie in existing {
        by_key.insert(cookie_merge_key(&cookie), cookie);
    }
    for cookie in incoming {
        by_key.insert(cookie_merge_key(&cookie), cookie);
    }
    let mut merged: Vec<StoredCookie> = by_key.into_values().collect();
    merged.sort_by(|a, b| {
        a.name
            .cmp(&b.name)
            .then_with(|| a.domain.cmp(&b.domain))
            .then_with(|| a.path.cmp(&b.path))
    });
    merged
}

/// 根据已记录的撞盾 URL 智能推导手动过盾目标地址。
///
/// 当撞盾发生在严格同根域子域（如 `connect.linux.do`、`credit.linux.do`、`cdk.linux.do`）时，
/// 定向返回该子域的根地址 `scheme://host[:port]/`（避免直接打开一次性 `/oauth2/approve/...`
/// 或 `/api/...` 路径）；主站本身、空值或跨站域名一律回退主站默认过盾路径。
pub(crate) fn resolve_manual_cf_target_url(
    site_origin: &str,
    default_path: &str,
    recorded_url: Option<&str>,
) -> String {
    let fallback = format!("{}{}", site_origin.trim_end_matches('/'), default_path);
    let Some(raw) = recorded_url.map(str::trim).filter(|s| !s.is_empty()) else {
        return fallback;
    };
    if !is_same_origin_or_subdomain(site_origin, raw) {
        return fallback;
    }
    let (Some(base_origin), Some(cand_origin)) =
        (extract_url_origin(site_origin), extract_url_origin(raw))
    else {
        return fallback;
    };
    if cand_origin != base_origin {
        format!("{cand_origin}/")
    } else {
        fallback
    }
}

type RecentAlertTarget = (Option<u64>, Option<u32>);

/// 对齐 CFluxDo 桌面形态的主工作区视图控制器。
pub struct WorkspaceView {
    pub(crate) tokio_rt: Arc<Runtime>,
    pub(crate) client: DiscourseClient,
    pub(crate) media_cache: Arc<DiskMediaCache>,
    pub(crate) media_stats_cache: MediaCacheStats,
    pub(crate) app_settings: AppSettings,
    pub(crate) local_state: LocalAppState,
    pub(crate) dark_mode: bool,

    // 布局与浮层开关
    pub(crate) active_site: ForumSite,
    pub(crate) site_menu_open: bool,
    site_switch_gen: u64,
    session_gen: u64,
    auth_op_gen: u64,
    webview_op_gen: u64,
    cf_silent_op_gen: u64,
    account_switch_gen: u64,
    pub(crate) account_switch_in_flight: bool,
    parked_switch_state: Option<ParkedSwitchComposerState>,
    cred_persist_mutex: Arc<std::sync::Mutex<()>>,
    latest_cred_op_by_site: Arc<std::sync::Mutex<HashMap<ForumSite, u64>>>,
    cred_op_seq: u64,
    auth_session_verify_gen: u64,
    auth_verify_in_flight: bool,
    startup_credentials_loaded: bool,
    deeplink_recheck_attempts: u32,
    pending_deeplink_recheck_key: Option<(ForumSite, u64, u64)>,
    deeplink_verify_req_key: Option<(ForumSite, u64, u64)>,
    bg_retained_open_gen: u64,
    deeplink_inbox: Arc<DeeplinkInbox>,
    primary_instance_guard: Option<Arc<PrimaryInstanceGuard>>,
    pending_shutdown_deeplink_flush: Option<PendingShutdownDeeplinkFlush>,
    pub(crate) detail_panel_bounds: Rc<Cell<Option<Bounds<Pixels>>>>,
    pub(crate) rail_expanded: bool,
    pub(crate) drawer_open: bool,
    pub(crate) feed_menu_open: bool,
    pub(crate) search_expanded: bool,
    pub(crate) last_viewport_width: f32,
    pub(crate) reading_rail_visible: bool,
    pub(crate) lightbox: Option<LightboxState>,
    pub(crate) quoted_post_preview: Option<QuotedPostPreview>,
    pub(crate) composer: Option<ComposerState>,
    pub(crate) search_overlay: SearchOverlayState,
    pub(crate) notifications_panel: NotificationsPanelState,
    pub(crate) profile_panel: ProfilePanelState,
    pub(crate) chat_overlay: ChatOverlayState,
    pub(crate) focus_reading_mode: bool,
    pub(crate) hover_reaction_picker: Option<(u64, Bounds<Pixels>)>,
    pub(crate) reaction_btn_hovered: Option<u64>,
    pub(crate) reaction_popup_hovered: bool,
    reaction_hover_gen: u64,
    pub(crate) reaction_btn_bounds: Rc<RefCell<HashMap<u64, Bounds<Pixels>>>>,
    pub(crate) boost_hover_card: Option<BoostHoverCardState>,
    pub(crate) boost_chip_hovered: Option<i64>,
    pub(crate) boost_popup_hovered: bool,
    boost_hover_gen: u64,
    pub(crate) boost_chip_bounds: Rc<RefCell<HashMap<i64, Bounds<Pixels>>>>,
    pub(crate) user_card_cache: HashMap<String, UserCardInfo>,
    pub(crate) expanded_post_images: HashSet<u64>,
    pub(crate) expanded_post_replies: HashMap<u64, Vec<TopicPost>>,
    pub(crate) loading_post_replies: HashSet<u64>,
    pub(crate) toggled_details_blocks: HashSet<(u64, usize)>,
    pub(crate) revealed_spoiler_blocks: HashSet<(u64, usize)>,
    pub(crate) poll_pending_selections: HashMap<(u64, String), Vec<String>>,
    pub(crate) poll_voting_keys: HashSet<(u64, String)>,
    pub(crate) post_context_menu: Option<PostContextMenuState>,
    pub(crate) post_more_menu: Option<(u64, u32, Point<Pixels>)>,
    pub(crate) flag_post_dialog: Option<FlagPostDialogState>,
    pub(crate) flag_reason_input: Entity<InputState>,
    pub(crate) boost_dialog: Option<BoostDialogState>,
    pub(crate) boost_input: Entity<InputState>,
    pub(crate) poll_dialog: Option<PollDialogState>,
    pub(crate) poll_title_input: Entity<InputState>,
    pub(crate) poll_options_input: Entity<TextareaState>,
    pub(crate) crypto_dialog: Option<CryptoDialogState>,
    pub(crate) crypto_text_input: Entity<TextareaState>,
    pub(crate) crypto_password_input: Entity<InputState>,
    pub(crate) user_card_overlay: Option<UserCardOverlayState>,
    pub(crate) bookmark_dialog: Option<BookmarkDialogState>,
    pub(crate) bookmark_note_input: Entity<InputState>,
    pub(crate) post_revision_dialog: Option<PostRevisionDialogState>,
    pub(crate) profile_group_search_input: Entity<InputState>,
    upload_seq: u64,

    // 会话、OAuth、MessageBus 与安全校验状态
    pub(crate) current_user: Option<CurrentUser>,
    pub(crate) unread_notifications_count: u32,
    pub(crate) chat_unread_total: u32,
    pub(crate) message_bus: MessageBusHandle,
    pub(crate) auth_in_flight: bool,
    pub(crate) oauth_waiting: bool,
    pending_oauth_session: Option<BrowserOAuthSession>,
    pub(crate) pending_oauth_otp: Option<String>,
    pending_oauth_api_key: Option<String>,
    pub(crate) last_persisted_auth_cookie_ver: u64,
    pub(crate) last_persisted_eco_cookie_ver: u64,
    pub(crate) last_failed_eco_cookie_ver: u64,
    last_rate_limit_toast_at: Option<Instant>,
    pub(crate) cf_challenge_url: Option<String>,
    pub(crate) cf_verify_phase: CfVerifyPhase,
    cf_cancel_flag: Option<Arc<AtomicBool>>,
    cf_auto_last_failed_at: Option<Instant>,
    cf_auto_last_attempt_at: Option<Instant>,
    cf_auto_recent_attempts: VecDeque<Instant>,
    cf_auto_circuit_until: Option<Instant>,
    webview_last_closed_at: Option<Instant>,
    pub(crate) cf_anim_phase: u8,
    pending_cf_retry_topics: bool,
    pending_cf_retry_topic: Option<PendingTopicNavigationRetry>,
    bootstrap_in_flight: bool,
    pending_deeplink_commands: VecDeque<DeepLinkCommand>,
    last_alert_toast_at: Option<Instant>,
    recent_alert_notif_ids: VecDeque<(u64, Instant)>,
    recent_alert_targets: VecDeque<(RecentAlertTarget, Instant)>,
    pending_notif_fallback_gen: u64,
    pending_manual_cf_after_cancel: Option<String>,
    pub(crate) toast: Option<ToastState>,
    pub(crate) toast_gen: u64,

    // 导航与过滤
    pub(crate) feed_filter: TopicFeedFilter,
    pub(crate) top_period: TopPeriod,
    pub(crate) following_before_cursor: Option<String>,
    pub(crate) ordered_categories: Vec<OrderedCategory>,
    pub(crate) category_map: HashMap<u32, SiteCategory>,
    pub(crate) top_level_quick_categories: Vec<SiteCategory>,
    pub(crate) top_tags: Vec<String>,
    pub(crate) selected_category_id: Option<u32>,
    pub(crate) selected_tag: Option<String>,
    pub(crate) search_input: Entity<InputState>,
    pub(crate) search_query: String,
    pub(crate) rail_cat_scroll_handle: ScrollHandle,
    pub(crate) drawer_scroll_handle: ScrollHandle,

    // 中栏话题列表
    pub(crate) topics: Vec<TopicListItem>,
    pub(crate) filtered_indices: Vec<usize>,
    pub(crate) blocked_filtered_count: usize,
    pub(crate) has_more_topics: bool,
    next_topics_page: u32,
    pub(crate) topics_loading: bool,
    pub(crate) topics_loading_more: bool,
    pub(crate) topics_load_more_failed: bool,
    pub(crate) topics_auto_load_queued: bool,
    topics_req_gen: u64,
    pub(crate) selected_topic_id: Option<u64>,
    pub(crate) topic_list_state: ListState,
    pub(crate) global_search_scroll_handle: ScrollHandle,

    // 右栏详情阅读与计时上报
    pub(crate) detail: Option<ActiveTopicDetail>,
    pub(crate) detail_loading: bool,
    pub(crate) loading_earlier_posts: bool,
    pub(crate) loading_more_posts: bool,
    pub(crate) posts_load_more_failed: bool,
    pub(crate) posts_auto_load_queued: bool,
    detail_req_gen: u64,
    earlier_posts_req_gen: u64,
    more_posts_req_gen: u64,
    pub(crate) detail_scroll_handle: ScrollHandle,
    pub(crate) last_detail_scroll_y: f32,
    pub(crate) timeline_track_bounds: Rc<Cell<Option<Bounds<Pixels>>>>,
    pub(crate) timeline_scrub_drag: bool,
    pub(crate) timeline_scrub_ratio: Option<f32>,
    jump_req_gen: u64,
    pub(crate) only_op_filter: bool,
    pub(crate) rail_toc_tab: bool,
    pub(crate) jump_floor_input: Entity<InputState>,
    pub(crate) global_search_input: Entity<InputState>,
    pub(crate) search_author_input: Entity<InputState>,
    pub(crate) search_tag_input: Entity<InputState>,
    pub(crate) composer_title_input: Entity<InputState>,
    pub(crate) composer_tags_input: Entity<InputState>,
    pub(crate) composer_body_input: Entity<TextareaState>,
    pub(crate) composer_body_slot_height: Rc<Cell<Option<f32>>>,
    composer_draft_gen: u64,
    composer_instance_seq: u64,
    composer_submit_seq: u64,
    active_composer_submission_id: Option<u64>,
    pub(crate) uncertain_submissions: HashMap<UncertainSubmissionKey, UncertainSubmissionState>,
    selected_uncertain_key: Option<UncertainSubmissionKey>,
    in_flight_submit_targets: HashMap<InFlightSubmitTargetKey, u64>,
    in_flight_resend_backups: HashMap<u64, UncertainSubmissionState>,
    latest_cloud_draft_by_key: HashMap<(ForumSite, Option<u64>, String), CloudDraftLedgerEntry>,
    draft_key_op_seq: HashMap<(ForumSite, Option<u64>, String), u64>,
    draft_key_op_counter: u64,
    in_flight_draft_keys: HashMap<(ForumSite, Option<u64>, String), u64>,
    in_flight_submit_draft_keys: HashMap<(ForumSite, Option<u64>, String), usize>,
    pending_composer_upload_replacements: Vec<(Option<u64>, String, String)>,
    last_saved_draft_fingerprint: Option<String>,
    last_draft_saved_at: Option<Instant>,
    composer_draft_save_seq: u64,
    in_flight_composer_draft_save_seq: Option<u64>,
    pending_draft_resave: bool,
    composer_draft_in_flight: bool,
    site_info_fetched_at: Option<Instant>,
    pending_live_posts: Option<(u64, Vec<u64>, bool)>,
    live_post_batch_gen: u64,
    pub(crate) new_topic_composer_height: f32,
    pub(crate) reply_composer_height: f32,
    pub(crate) composer_resize_drag: Option<(f32, f32)>,
    pub(crate) composer_minimized: bool,
    pub(crate) workspace_focus_handle: FocusHandle,
    pub(crate) master_detail_split: Entity<ResizableState>,
    pub(crate) topic_list_width: f32,
    layout_save_gen: u64,
    last_windowed_bounds: Option<Bounds<Pixels>>,
    pub(crate) tab_context_menu: Option<(WorkspaceTabKind, Point<Pixels>)>,
    pub(crate) rail_cat_context_menu: Option<(u32, Point<Pixels>)>,
    pub(crate) pm_recipients_input: Entity<InputState>,
    pub(crate) pm_title_input: Entity<InputState>,
    pub(crate) pm_body_input: Entity<TextareaState>,
    pub(crate) chat_input: Entity<TextareaState>,
    pub(crate) chat_browse_filter_input: Entity<InputState>,
    pub(crate) chat_search_input: Entity<InputState>,
    pub(crate) chat_thread_input: Entity<TextareaState>,
    pub(crate) chat_channel_scroll: ScrollHandle,
    pub(crate) chat_message_scroll: ScrollHandle,
    pub(crate) chat_thread_scroll: ScrollHandle,
    pub(crate) open_tabs: Vec<WorkspaceTab>,
    pub(crate) active_tab: Option<WorkspaceTabKind>,
    pub(crate) last_left_tab: Option<WorkspaceTabKind>,
    tab_access_seq: u64,
    tabs_reset_gen: u64,
    committed_detail_gen: u64,
    nav_req_gen: u64,
    pending_nav_topic_id: Option<u64>,
    pending_history_nav: Option<(u64, HistoryNavIntent)>,
    pub(crate) nav_back_stack: Vec<NavSnapshot>,
    pub(crate) nav_forward_stack: Vec<NavSnapshot>,
    nav_restoring: bool,
    pub(crate) window_handle: AnyWindowHandle,
    tray_handle: Option<TrayHandle>,
    main_hwnd: Option<isize>,
    force_quit: bool,
    pub(crate) topic_detail_cache: HashMap<u64, ActiveTopicDetail>,
    detail_identity: Option<SessionIdentityKey>,
    pub(crate) highlighted_post_number: Option<u32>,
    pub(crate) pending_scroll_post: Option<u32>,
    pub(crate) pending_scroll_y: Option<f32>,
    pub(crate) post_scroll_queued: bool,
    pub(crate) rendered_post_layout: Rc<RefCell<RenderedPostLayoutSnapshot>>,
    pub(crate) scroll_anchor: Option<(u64, u32, Instant, f32)>,
    scroll_anchor_expected_y: Option<f32>,
    topic_opened_at: Option<(u64, Instant, Vec<u32>)>,
    pub(crate) site_post_limits: SitePostLimits,
    pub(crate) user_premium_min_post_length: Option<u32>,
    preloaded_config_fetched_at: Option<Instant>,
    topic_sync_in_flight: HashSet<u64>,
    last_bottom_sync_at: Option<(u64, Instant)>,
    pending_bottom_sync_topic: Option<u64>,
    last_silent_notif_refresh_at: Option<Instant>,

    // 设置中心双栏与录制状态
    pub(crate) settings_category: SettingsCategory,
    pub(crate) settings_search_input: Entity<InputState>,
    pub(crate) settings_custom_font_input: Entity<InputState>,
    pub(crate) settings_blocked_keyword_input: Entity<InputState>,
    pub(crate) settings_blocked_user_input: Entity<InputState>,
    pub(crate) settings_proxy_input: Entity<InputState>,
    pub(crate) settings_backup_input: Entity<TextareaState>,
    pub(crate) recording_shortcut: Option<ShortcutAction>,
    pending_settings_inputs_sync: bool,
    pub(crate) last_detected_clipboard_text: Option<String>,
    pub(crate) recent_logs_preview: String,
    pub(crate) rate_limit_advanced_open: bool,

    // 第三梯队（Tier 3）：AI 助手 / 主题扩展 / 下载管理器 / 生态中心 / 应用更新
    pub(crate) settings_ai_base_url_input: Entity<InputState>,
    pub(crate) settings_ai_model_input: Entity<InputState>,
    pub(crate) settings_ai_api_key_input: Entity<InputState>,
    pub(crate) settings_ai_system_prompt_input: Entity<TextareaState>,
    pub(crate) ai_api_key_saved: bool,
    pub(crate) ai_api_key_cached: String,
    pub(crate) ai_test_in_flight: bool,
    pub(crate) ai_test_status: Option<(bool, String)>,
    pub(crate) settings_update_repo_input: Entity<InputState>,
    pub(crate) settings_update_mirror_input: Entity<InputState>,
    pub(crate) update_check_in_flight: bool,
    pub(crate) update_latest_release: Option<ReleaseCheckResult>,
    pub(crate) update_has_newer: bool,
    pub(crate) update_status_message: Option<String>,
    update_boot_checked: bool,
    pub(crate) nested_view_enabled: bool,
    pub(crate) collapsed_nested_posts: HashSet<u64>,
    pub(crate) ai_assistant_overlay: AiAssistantOverlayState,
    pub(crate) ai_assistant_prompt_input: Entity<TextareaState>,
    pub(crate) ai_assistant_scroll_handle: ScrollHandle,
    pub(crate) composer_ai_loading: bool,
    pub(crate) ecosystem_overlay: EcosystemOverlayState,
    pub(crate) eco_oauth_dialog: Option<EcoOAuthDialogState>,
    pub(crate) eco_cdk_project_input: Entity<InputState>,
    pub(crate) eco_store_search_input: Entity<InputState>,
    pub(crate) downloads_overlay: DownloadsOverlayState,
    pub(crate) download_seq: u64,

    _subscriptions: Vec<Subscription>,
}

impl WorkspaceView {
    /// 初始化主工作区：默认 `72px` 窄图标栏、事件驱动监听深链/MessageBus/全局按键与窗口布局。
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        tokio_rt: Arc<Runtime>,
        client: DiscourseClient,
        media_cache: Arc<DiskMediaCache>,
        initial_settings: AppSettings,
        initial_local_state: LocalAppState,
        deeplink_inbox: Arc<DeeplinkInbox>,
        deeplink_wake_rx: Option<mpsc::UnboundedReceiver<()>>,
        primary_instance_guard: Option<Arc<PrimaryInstanceGuard>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let initial_settings = initial_settings.normalized();
        let _ = client.set_proxy(initial_settings.active_proxy_url());
        let norm_layout = initial_local_state.layout.normalized();
        let master_detail_split = cx.new(|_| ResizableState::default());
        let workspace_focus_handle = cx.focus_handle();
        let search_input = cx.new(|cx| {
            InputState::new(window, cx).placeholder("过滤已加载话题（支持中文、标题、作者、标签）...")
        });
        let jump_floor_input =
            cx.new(|cx| InputState::new(window, cx).placeholder("输入 #楼层"));
        let global_search_input = cx.new(|cx| {
            InputState::new(window, cx).placeholder("输入全站关键词（如 in:title rust status:solved）并回车...")
        });
        let search_author_input =
            cx.new(|cx| InputState::new(window, cx).placeholder("按作者用户名筛选（可选，如 neo）"));
        let search_tag_input =
            cx.new(|cx| InputState::new(window, cx).placeholder("按标签筛选（可选，如 rust）"));
        let composer_title_input = cx.new(|cx| {
            InputState::new(window, cx).placeholder("请输入话题标题（不少于 4 个字）...")
        });
        let composer_tags_input = cx.new(|cx| {
            InputState::new(window, cx).placeholder("可选标签（多个请用英文逗号分隔，如: rust, gpui）")
        });
        let composer_body_input = cx.new(|cx| {
            TextareaState::new(window, cx)
                .placeholder("请输入 Markdown 正文（支持代码块、<details> 折叠、[spoiler] 剧透）...")
        });
        let pm_recipients_input = cx.new(|cx| {
            InputState::new(window, cx).placeholder("收件人用户名（多个请用逗号分隔，如: neo, alice）")
        });
        let pm_title_input =
            cx.new(|cx| InputState::new(window, cx).placeholder("私信标题..."));
        let pm_body_input = cx.new(|cx| {
            TextareaState::new(window, cx)
                .auto_grow(4, 10)
                .placeholder("请输入私信正文...")
        });
        let chat_input = cx.new(|cx| {
            TextareaState::new(window, cx)
                .auto_grow(1, 5)
                .placeholder("输入聊天内容（支持 Ctrl+V 粘贴图片），点击右侧发送...")
        });
        let chat_browse_filter_input = cx.new(|cx| {
            InputState::new(window, cx).placeholder("筛选公开聊天频道名称或描述...")
        });
        let chat_search_input = cx.new(|cx| {
            InputState::new(window, cx).placeholder("搜索聊天记录关键词，回车检索...")
        });
        let chat_thread_input = cx.new(|cx| {
            TextareaState::new(window, cx)
                .auto_grow(1, 4)
                .placeholder("在话题串中回复（支持粘贴图片）...")
        });
        let bookmark_note_input = cx.new(|cx| {
            InputState::new(window, cx).placeholder("输入书签备注名（可选，如：稍后精读 / 待复现）...")
        });
        let profile_group_search_input = cx.new(|cx| {
            InputState::new(window, cx).placeholder("按群组名称搜索，回车查找...")
        });
        let settings_search_input = cx.new(|cx| {
            InputState::new(window, cx).placeholder("跨分类实时搜索设置项（如：字体、代理、快捷键、屏蔽）...")
        });
        let settings_custom_font_input = cx.new(|cx| {
            InputState::new(window, cx).placeholder("输入自定义字体名（如 JetBrains Mono，留空用预设）")
        });
        let settings_blocked_keyword_input = cx.new(|cx| {
            InputState::new(window, cx).placeholder("输入要屏蔽的话题关键词...")
        });
        let settings_blocked_user_input = cx.new(|cx| {
            InputState::new(window, cx).placeholder("输入要屏蔽的用户名（如 spammer）...")
        });
        let settings_proxy_input = cx.new(|cx| {
            InputState::new(window, cx).placeholder("例如 http://127.0.0.1:7890 或 socks5://127.0.0.1:1080")
        });
        let flag_reason_input = cx.new(|cx| {
            InputState::new(window, cx).placeholder("请补充举报说明（选择「其他问题」时需填写）...")
        });
        let boost_input = cx.new(|cx| {
            InputState::new(window, cx).placeholder("输入简短 Boost 评价（最多 16 字）...")
        });
        let poll_title_input = cx.new(|cx| {
            InputState::new(window, cx).placeholder("投票标题（可选，如：你更喜欢哪种方案？）")
        });
        let poll_options_input = cx.new(|cx| {
            TextareaState::new(window, cx)
                .auto_grow(4, 8)
                .placeholder("每行填写一个投票选项，至少 2 行...")
        });
        let crypto_text_input = cx.new(|cx| {
            TextareaState::new(window, cx)
                .auto_grow(4, 8)
                .placeholder("输入要加密的明文，或粘贴 ENC1: / U2FsdGVkX1... 密文进行解密...")
        });
        let crypto_password_input = cx.new(|cx| {
            InputState::new(window, cx).placeholder("输入对称加解密口令（Base64/Hex 等免填）")
        });
        let settings_backup_input = cx.new(|cx| {
            TextareaState::new(window, cx)
                .auto_grow(4, 10)
                .placeholder("导出后的 JSON 配置会填充于此，也可粘贴备份 JSON 进行恢复...")
        });
        let settings_ai_base_url_input = cx.new(|cx| {
            InputState::new(window, cx).placeholder("例如 https://api.openai.com/v1 或 http://127.0.0.1:11434/v1")
        });
        let settings_ai_model_input = cx.new(|cx| {
            InputState::new(window, cx).placeholder("例如 gpt-4o-mini / claude-3-7-sonnet-latest / gemini-2.5-flash")
        });
        let settings_ai_api_key_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("输入新 API 密钥（留空按保存不覆盖已有密钥）")
        });
        let settings_ai_system_prompt_input = cx.new(|cx| {
            TextareaState::new(window, cx)
                .auto_grow(2, 5)
                .placeholder("输入 AI 默认系统提示词...")
        });
        let settings_update_repo_input = cx.new(|cx| {
            InputState::new(window, cx).placeholder("GitHub Releases 仓库（格式 owner/repo）")
        });
        let settings_update_mirror_input = cx.new(|cx| {
            InputState::new(window, cx).placeholder("可选 GitHub 加速镜像前缀（如 https://ghfast.top，留空直连）")
        });
        let ai_assistant_prompt_input = cx.new(|cx| {
            TextareaState::new(window, cx)
                .auto_grow(2, 5)
                .placeholder("向 AI 助手提问（例如：请提炼帖子的核心观点或给出复现步骤）...")
        });
        let eco_cdk_project_input = cx.new(|cx| {
            InputState::new(window, cx).placeholder("输入 CDK 项目 ID 后回车或点击查询...")
        });
        let eco_store_search_input = cx.new(|cx| {
            InputState::new(window, cx).placeholder("搜索 LD 士多商品关键词，回车检索...")
        });
        let ai_api_key_cached = load_named_secret("ai:api_key")
            .ok()
            .flatten()
            .unwrap_or_default();
        let ai_api_key_saved = !ai_api_key_cached.is_empty();

        let weak_keys = cx.weak_entity();
        let key_intercept_sub = cx.intercept_keystrokes(move |event, window, app| {
            let handled = weak_keys
                .update(app, |view, cx| view.on_global_keystroke(event, window, cx))
                .unwrap_or(false);
            if handled {
                app.stop_propagation();
            }
        });

        let window_handle = window.window_handle();
        let weak_close = cx.weak_entity();
        window.on_window_should_close(cx, move |window, cx| {
            weak_close
                .update(cx, |view, cx| {
                    if view.force_quit || !view.app_settings.minimize_to_tray {
                        view.shutdown_primary_and_drain_deeplinks(cx);
                        view.tray_handle = None;
                        return true;
                    }
                    if view.main_hwnd.is_none() {
                        view.main_hwnd = find_current_process_main_window();
                    }
                    if let Some(hwnd) = view.main_hwnd {
                        view.sync_layout_from_window(window);
                        view.persist_local_state_async();
                        hide_window_by_hwnd(hwnd);
                        return false;
                    }
                    view.shutdown_primary_and_drain_deeplinks(cx);
                    view.tray_handle = None;
                    true
                })
                .unwrap_or(true)
        });

        let subscriptions = vec![
            cx.subscribe_in(&search_input, window, Self::on_search_input_event),
            cx.subscribe_in(&jump_floor_input, window, Self::on_jump_floor_input_event),
            cx.subscribe_in(
                &global_search_input,
                window,
                Self::on_global_search_input_event,
            ),
            cx.subscribe_in(
                &search_author_input,
                window,
                Self::on_global_search_input_event,
            ),
            cx.subscribe_in(
                &search_tag_input,
                window,
                Self::on_global_search_input_event,
            ),
            cx.subscribe_in(&composer_title_input, window, Self::on_composer_input_event),
            cx.subscribe_in(&composer_tags_input, window, Self::on_composer_input_event),
            cx.subscribe_in(
                &composer_body_input,
                window,
                Self::on_composer_body_input_event,
            ),
            cx.subscribe_in(
                &settings_search_input,
                window,
                Self::on_settings_search_input_event,
            ),
            cx.subscribe_in(
                &profile_group_search_input,
                window,
                Self::on_profile_group_search_input_event,
            ),
            cx.subscribe_in(
                &chat_browse_filter_input,
                window,
                Self::on_chat_browse_filter_input_event,
            ),
            cx.subscribe_in(
                &chat_search_input,
                window,
                Self::on_chat_search_input_event,
            ),
            cx.subscribe_in(
                &eco_cdk_project_input,
                window,
                Self::on_eco_cdk_project_input_event,
            ),
            cx.subscribe_in(
                &eco_store_search_input,
                window,
                Self::on_eco_store_search_input_event,
            ),
            cx.observe_window_bounds(window, Self::on_window_bounds_changed),
            cx.observe_window_appearance(window, Self::on_window_appearance_changed),
            cx.observe_window_activation(window, Self::on_window_activation_changed),
            cx.on_app_quit(|view, cx| {
                view.shutdown_primary_and_drain_deeplinks(cx);
                view.flush_reading_timings();
                let pending_shutdown_flush = view.pending_shutdown_deeplink_flush.take();
                let proxy_opt = view.app_settings.active_proxy_url().map(str::to_string);
                let rate_cfg = view.client.rate_limit_config();
                let cred_mutex = Arc::clone(&view.cred_persist_mutex);
                let latest_cred_op_by_site = Arc::clone(&view.latest_cred_op_by_site);
                let site = view.active_site;
                let mut layout_snapshot = view.local_state.clone();
                layout_snapshot.layout = view.local_state.layout.normalized();
                let clear_cache = view.app_settings.clear_cache_on_exit;
                let media_cache = Arc::clone(&view.media_cache);
                let tokio_rt = Arc::clone(&view.tokio_rt);
                let cookie_flush = view.take_pending_cookie_persistence_snapshot();
                async move {
                    if let Some(flush) = pending_shutdown_flush
                        && (!flush.oauth_redeems.is_empty() || !flush.notif_marks.is_empty())
                    {
                        let net_rt = Arc::clone(&tokio_rt);
                        let net_cred_mutex = Arc::clone(&cred_mutex);
                        let net_latest_ops = Arc::clone(&latest_cred_op_by_site);
                        let completed_oauth = spawn_tokio(&net_rt, async move {
                            tokio::time::timeout(Duration::from_secs(4), async {
                                let mut saved_oauth_accounts: Vec<(ForumSite, String)> = Vec::new();
                                for (oauth_site, otp, api_key, base_sess) in flush.oauth_redeems {
                                    let Ok(staging) = DiscourseClient::new(oauth_site.base_url())
                                    else {
                                        continue;
                                    };
                                    if let Some(ref p) = proxy_opt {
                                        let _ = staging.set_proxy(Some(p.as_str()));
                                    }
                                    staging.set_rate_limit(rate_cfg);
                                    staging.apply_session(&base_sess);
                                    if staging.redeem_otp(&otp).await.is_ok() {
                                        let user_opt =
                                            staging.fetch_current_user().await.ok().flatten();
                                        if let Some(key) = api_key {
                                            let _ = staging.revoke_user_api_key(&key).await;
                                        }
                                        if let Some(user) = user_opt {
                                            let next_sess =
                                                staging.export_session(&Some(user.clone()));
                                            let uname = user.username.clone();
                                            let _io_lock = net_cred_mutex.lock();
                                            if let Ok(mut ops) = net_latest_ops.lock() {
                                                let next_op = ops
                                                    .get(&oauth_site)
                                                    .copied()
                                                    .unwrap_or(0)
                                                    .wrapping_add(1)
                                                    .max(1);
                                                ops.insert(oauth_site, next_op);
                                            }
                                            if save_session_for_site(oauth_site, &next_sess)
                                                .is_ok()
                                            {
                                                let _ = save_account_session_for_site(
                                                    oauth_site, &uname, &next_sess,
                                                );
                                                saved_oauth_accounts.push((oauth_site, uname));
                                            }
                                        }
                                    }
                                }
                                for (notif_client, nid, topic_id, post_number) in flush.notif_marks {
                                    if let Ok(data) = notif_client.fetch_notifications(false, 0).await
                                        && let Some(verified) = verify_notification_item_for_deeplink(
                                            &data.notifications,
                                            nid,
                                            topic_id,
                                            post_number,
                                        )
                                    {
                                        let ids = plan_verified_notifications_mark_read(
                                            &data.notifications,
                                            verified,
                                        );
                                        for id in ids {
                                            if matches!(
                                                notif_client.mark_notifications_read(Some(id)).await,
                                                Err(DiscourseError::CfChallenge { .. }
                                                    | DiscourseError::RateLimited { .. })
                                            ) {
                                                break;
                                            }
                                        }
                                    }
                                }
                                saved_oauth_accounts
                            })
                            .await
                            .unwrap_or_default()
                        })
                        .await;
                        if let Ok(accounts) = completed_oauth
                            && let Some((_, uname)) = accounts.into_iter().rfind(|(s, _)| *s == site)
                        {
                            layout_snapshot.active_account = Some(uname);
                        }
                    }
                    let _ = spawn_blocking_io(&tokio_rt, move || {
                        if let Some(snap) = cookie_flush {
                            if let Some((sess, slot_uname)) = snap.session_opt {
                                let can_save = if let Some(cred_op) = snap.cred_op {
                                    let _io_lock = snap.cred_mutex.lock();
                                    snap.latest_cred_op_by_site
                                        .lock()
                                        .ok()
                                        .and_then(|m| m.get(&snap.site).copied())
                                        == Some(cred_op)
                                } else {
                                    true
                                };
                                if can_save {
                                    if let Err(err) = save_session_for_site(snap.site, &sess) {
                                        warn!("退出前兜底保存主站会话失败: {err:#}");
                                    } else if let Some(uname) = slot_uname
                                        && let Err(err) =
                                            save_account_session_for_site(snap.site, &uname, &sess)
                                    {
                                        warn!("退出前同步多账号槽位会话失败: {err:#}");
                                    }
                                }
                            }
                            if snap.site.supports_ld_ecosystem()
                                && let Some(eco) = snap.eco_opt
                                && let Err(err) = save_eco_cookies(&eco)
                            {
                                warn!("退出前兜底保存生态站 Cookie 失败: {err:#}");
                            }
                        }
                        if let Err(err) = save_local_state_for_site(site, &layout_snapshot) {
                            warn!("退出前持久化窗口布局失败: {err:#}");
                        }
                        if clear_cache {
                            if let Err(err) = media_cache.clear_all() {
                                warn!("退出自动清理图片缓存失败: {err:#}");
                            } else {
                                info!("已根据设置于退出前清理媒体缓存");
                            }
                        }
                    })
                    .await;
                }
            }),
            key_intercept_sub,
        ];

        let initial_dark = Self::resolve_effective_dark(&initial_settings, window.appearance());
        if initial_dark != initial_settings.dark_mode
            || matches!(
                initial_settings.effective_theme_mode(),
                ThemeModePreference::System
            )
        {
            apply_appearance_settings(
                initial_settings.theme_skin,
                initial_settings.mojian_accent,
                initial_dark,
                initial_settings.pure_black_dark,
                initial_settings.font_preset,
                &initial_settings.custom_font_family,
                initial_settings.font_scale_percent,
                cx,
            );
        }

        client.set_rate_limit(RateLimitConfig {
            max_concurrent: initial_settings.network_max_concurrent,
            max_per_window: initial_settings.network_max_per_window,
            window_seconds: initial_settings.network_window_seconds,
        });
        let (message_bus, mb_rx) = spawn_message_bus(&tokio_rt, client.clone());
        let media_stats_cache = media_cache.stats();
        let initial_logs_preview = read_recent_log_lines(60);

        let mut view = Self {
            tokio_rt,
            client,
            media_cache,
            media_stats_cache,
            dark_mode: initial_dark,
            app_settings: initial_settings.clone(),
            local_state: initial_local_state,

            active_site: initial_settings.active_site,
            site_menu_open: false,
            site_switch_gen: 0,
            session_gen: 0,
            auth_op_gen: 0,
            webview_op_gen: 0,
            cf_silent_op_gen: 0,
            account_switch_gen: 0,
            account_switch_in_flight: false,
            parked_switch_state: None,
            cred_persist_mutex: Arc::new(std::sync::Mutex::new(())),
            latest_cred_op_by_site: Arc::new(std::sync::Mutex::new(HashMap::new())),
            cred_op_seq: 0,
            auth_session_verify_gen: 0,
            auth_verify_in_flight: false,
            startup_credentials_loaded: false,
            deeplink_recheck_attempts: 0,
            pending_deeplink_recheck_key: None,
            deeplink_verify_req_key: None,
            bg_retained_open_gen: 0,
            deeplink_inbox,
            primary_instance_guard,
            pending_shutdown_deeplink_flush: None,
            detail_panel_bounds: Rc::new(Cell::new(None)),
            rail_expanded: norm_layout.rail_expanded,
            drawer_open: false,
            feed_menu_open: false,
            search_expanded: false,
            last_viewport_width: norm_layout.window_width as f32,
            reading_rail_visible: initial_settings.show_reading_rail,
            lightbox: None,
            quoted_post_preview: None,
            composer: None,
            search_overlay: SearchOverlayState::default(),
            notifications_panel: NotificationsPanelState::default(),
            profile_panel: ProfilePanelState::default(),
            chat_overlay: ChatOverlayState::default(),
            focus_reading_mode: false,
            hover_reaction_picker: None,
            reaction_btn_hovered: None,
            reaction_popup_hovered: false,
            reaction_hover_gen: 0,
            reaction_btn_bounds: Rc::new(RefCell::new(HashMap::new())),
            boost_hover_card: None,
            boost_chip_hovered: None,
            boost_popup_hovered: false,
            boost_hover_gen: 0,
            boost_chip_bounds: Rc::new(RefCell::new(HashMap::new())),
            user_card_cache: HashMap::new(),
            expanded_post_images: HashSet::new(),
            expanded_post_replies: HashMap::new(),
            loading_post_replies: HashSet::new(),
            toggled_details_blocks: HashSet::new(),
            revealed_spoiler_blocks: HashSet::new(),
            poll_pending_selections: HashMap::new(),
            poll_voting_keys: HashSet::new(),
            post_context_menu: None,
            post_more_menu: None,
            flag_post_dialog: None,
            flag_reason_input,
            boost_dialog: None,
            boost_input,
            poll_dialog: None,
            poll_title_input,
            poll_options_input,
            crypto_dialog: None,
            crypto_text_input,
            crypto_password_input,
            user_card_overlay: None,
            bookmark_dialog: None,
            bookmark_note_input,
            post_revision_dialog: None,
            profile_group_search_input,
            upload_seq: 0,

            current_user: None,
            unread_notifications_count: 0,
            chat_unread_total: 0,
            message_bus,
            auth_in_flight: false,
            oauth_waiting: false,
            pending_oauth_session: None,
            pending_oauth_otp: None,
            pending_oauth_api_key: None,
            last_persisted_auth_cookie_ver: 0,
            last_persisted_eco_cookie_ver: 0,
            last_failed_eco_cookie_ver: 0,
            last_rate_limit_toast_at: None,
            cf_challenge_url: None,
            cf_verify_phase: CfVerifyPhase::Idle,
            cf_cancel_flag: None,
            cf_auto_last_failed_at: None,
            cf_auto_last_attempt_at: None,
            cf_auto_recent_attempts: VecDeque::new(),
            cf_auto_circuit_until: None,
            webview_last_closed_at: None,
            cf_anim_phase: 0,
            pending_cf_retry_topics: false,
            pending_cf_retry_topic: None,
            bootstrap_in_flight: false,
            pending_deeplink_commands: VecDeque::new(),
            last_alert_toast_at: None,
            recent_alert_notif_ids: VecDeque::new(),
            recent_alert_targets: VecDeque::new(),
            pending_notif_fallback_gen: 0,
            pending_manual_cf_after_cancel: None,
            toast: Some(ToastState {
                level: ToastLevel::Info,
                message: "正在加载本地会话与社区动态...".to_string(),
                action_cf: false,
                action_topic: None,
                persist: true,
            }),
            toast_gen: 0,

            feed_filter: TopicFeedFilter::Latest,
            top_period: TopPeriod::Weekly,
            following_before_cursor: None,
            ordered_categories: Vec::new(),
            category_map: HashMap::new(),
            top_level_quick_categories: Vec::new(),
            top_tags: Vec::new(),
            selected_category_id: None,
            selected_tag: None,
            search_input,
            search_query: String::new(),
            rail_cat_scroll_handle: ScrollHandle::new(),
            drawer_scroll_handle: ScrollHandle::new(),

            topics: Vec::new(),
            filtered_indices: Vec::new(),
            blocked_filtered_count: 0,
            has_more_topics: false,
            next_topics_page: 1,
            topics_loading: true,
            topics_loading_more: false,
            topics_load_more_failed: false,
            topics_auto_load_queued: false,
            topics_req_gen: 1,
            selected_topic_id: None,
            topic_list_state: ListState::new(0, ListAlignment::Top, px(400.)),
            global_search_scroll_handle: ScrollHandle::new(),

            detail: None,
            detail_loading: false,
            loading_earlier_posts: false,
            loading_more_posts: false,
            posts_load_more_failed: false,
            posts_auto_load_queued: false,
            detail_req_gen: 0,
            earlier_posts_req_gen: 0,
            more_posts_req_gen: 0,
            detail_scroll_handle: ScrollHandle::new(),
            last_detail_scroll_y: 0.0,
            timeline_track_bounds: Rc::new(Cell::new(None)),
            timeline_scrub_drag: false,
            timeline_scrub_ratio: None,
            jump_req_gen: 0,
            only_op_filter: false,
            rail_toc_tab: false,
            jump_floor_input,
            global_search_input,
            search_author_input,
            search_tag_input,
            composer_title_input,
            composer_tags_input,
            composer_body_input,
            composer_body_slot_height: Rc::new(Cell::new(None)),
            composer_draft_gen: 0,
            composer_instance_seq: 0,
            composer_submit_seq: 0,
            active_composer_submission_id: None,
            uncertain_submissions: HashMap::new(),
            selected_uncertain_key: None,
            in_flight_submit_targets: HashMap::new(),
            in_flight_resend_backups: HashMap::new(),
            latest_cloud_draft_by_key: HashMap::new(),
            draft_key_op_seq: HashMap::new(),
            draft_key_op_counter: 0,
            in_flight_draft_keys: HashMap::new(),
            in_flight_submit_draft_keys: HashMap::new(),
            pending_composer_upload_replacements: Vec::new(),
            last_saved_draft_fingerprint: None,
            last_draft_saved_at: None,
            composer_draft_save_seq: 0,
            in_flight_composer_draft_save_seq: None,
            pending_draft_resave: false,
            composer_draft_in_flight: false,
            site_info_fetched_at: None,
            pending_live_posts: None,
            live_post_batch_gen: 0,
            new_topic_composer_height: norm_layout.new_topic_composer_height as f32,
            reply_composer_height: norm_layout.reply_composer_height as f32,
            composer_resize_drag: None,
            composer_minimized: false,
            workspace_focus_handle,
            master_detail_split,
            topic_list_width: norm_layout.topic_list_width as f32,
            layout_save_gen: 0,
            last_windowed_bounds: None,
            tab_context_menu: None,
            rail_cat_context_menu: None,
            pm_recipients_input,
            pm_title_input,
            pm_body_input,
            chat_input,
            chat_browse_filter_input,
            chat_search_input,
            chat_thread_input,
            chat_channel_scroll: ScrollHandle::new(),
            chat_message_scroll: ScrollHandle::new(),
            chat_thread_scroll: ScrollHandle::new(),
            open_tabs: Vec::new(),
            active_tab: None,
            last_left_tab: None,
            tab_access_seq: 0,
            tabs_reset_gen: 0,
            committed_detail_gen: 0,
            nav_req_gen: 0,
            pending_nav_topic_id: None,
            pending_history_nav: None,
            nav_back_stack: Vec::new(),
            nav_forward_stack: Vec::new(),
            nav_restoring: false,
            window_handle,
            tray_handle: None,
            main_hwnd: None,
            force_quit: false,
            topic_detail_cache: HashMap::new(),
            detail_identity: None,
            highlighted_post_number: None,
            pending_scroll_post: None,
            pending_scroll_y: None,
            post_scroll_queued: false,
            rendered_post_layout: Rc::new(RefCell::new(RenderedPostLayoutSnapshot::default())),
            scroll_anchor: None,
            scroll_anchor_expected_y: None,
            topic_opened_at: None,
            site_post_limits: SitePostLimits::default(),
            user_premium_min_post_length: None,
            preloaded_config_fetched_at: None,
            topic_sync_in_flight: HashSet::new(),
            last_bottom_sync_at: None,
            pending_bottom_sync_topic: None,
            last_silent_notif_refresh_at: None,

            settings_category: SettingsCategory::Appearance,
            settings_search_input,
            settings_custom_font_input,
            settings_blocked_keyword_input,
            settings_blocked_user_input,
            settings_proxy_input,
            settings_backup_input,
            recording_shortcut: None,
            pending_settings_inputs_sync: true,
            last_detected_clipboard_text: None,
            recent_logs_preview: initial_logs_preview,
            rate_limit_advanced_open: false,

            settings_ai_base_url_input,
            settings_ai_model_input,
            settings_ai_api_key_input,
            settings_ai_system_prompt_input,
            ai_api_key_saved,
            ai_api_key_cached,
            ai_test_in_flight: false,
            ai_test_status: None,
            settings_update_repo_input,
            settings_update_mirror_input,
            update_check_in_flight: false,
            update_latest_release: None,
            update_has_newer: false,
            update_status_message: None,
            update_boot_checked: false,
            nested_view_enabled: false,
            collapsed_nested_posts: HashSet::new(),
            ai_assistant_overlay: AiAssistantOverlayState::default(),
            ai_assistant_prompt_input,
            ai_assistant_scroll_handle: ScrollHandle::new(),
            composer_ai_loading: false,
            ecosystem_overlay: EcosystemOverlayState::default(),
            eco_oauth_dialog: None,
            eco_cdk_project_input,
            eco_store_search_input,
            downloads_overlay: DownloadsOverlayState::default(),
            download_seq: 0,

            _subscriptions: subscriptions,
        };

        view.sync_layout_from_window(window);
        view.sync_system_tray_state(cx);
        cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(Duration::from_millis(200))
                .await;
            let _ = this.update(cx, |view, _| {
                if view.main_hwnd.is_none() {
                    view.main_hwnd = find_current_process_main_window();
                }
            });
        })
        .detach();
        if let Some(rx) = deeplink_wake_rx {
            view.listen_deeplink_callbacks(rx, cx);
        }
        view.listen_message_bus_events(mb_rx, cx);
        view.spawn_cookie_rotation_sync_loop(cx);
        view.message_bus
            .switch_site_context(view.active_site.base_url(), view.session_gen);
        view.bootstrap(cx);
        view
    }

    pub(crate) fn site_origin(&self) -> &'static str {
        self.active_site.base_url()
    }

    pub(crate) fn active_site_name(&self) -> &'static str {
        self.active_site.display_name()
    }

    pub(crate) fn focus_workspace_root(&self, window: &mut Window, cx: &mut Context<Self>) {
        self.workspace_focus_handle.focus(window, cx);
    }

    fn bump_cred_op_for_site(&mut self, site: ForumSite) -> u64 {
        self.cred_op_seq = self.cred_op_seq.wrapping_add(1).max(1);
        let seq = self.cred_op_seq;
        if let Ok(mut guard) = self.latest_cred_op_by_site.lock() {
            guard.insert(site, seq);
        }
        seq
    }

    fn take_pending_cookie_persistence_snapshot(&mut self) -> Option<CookiePersistenceSnapshot> {
        if self.account_switch_in_flight || self.bootstrap_in_flight {
            return None;
        }
        let auth_ver = self.client.auth_cookie_version();
        let eco_ver = self.client.eco_cookie_version();

        let session_opt = if auth_ver != self.last_persisted_auth_cookie_ver
            && self.client.has_auth_token()
            && self.current_user.is_some()
        {
            let sess = self.client.export_session(&self.current_user);
            if sess.cookies.iter().any(|c| c.name == "_t") {
                let slot_uname = self
                    .current_user
                    .as_ref()
                    .map(|u| u.username.clone())
                    .filter(|s| !s.is_empty());
                Some((sess, slot_uname))
            } else {
                None
            }
        } else {
            None
        };

        let eco_opt = if self.active_site.supports_ld_ecosystem()
            && eco_ver != self.last_persisted_eco_cookie_ver
            && eco_ver != self.last_failed_eco_cookie_ver
        {
            Some(self.client.export_eco_cookies())
        } else {
            None
        };

        if session_opt.is_none() && eco_opt.is_none() {
            return None;
        }
        let site = self.active_site;
        let cred_op = if session_opt.is_some() {
            Some(self.bump_cred_op_for_site(site))
        } else {
            None
        };
        Some(CookiePersistenceSnapshot {
            site,
            auth_ver,
            eco_ver,
            auth_op_gen: self.auth_op_gen,
            cred_op,
            cred_mutex: Arc::clone(&self.cred_persist_mutex),
            latest_cred_op_by_site: Arc::clone(&self.latest_cred_op_by_site),
            session_opt,
            eco_opt,
        })
    }

    fn spawn_cookie_rotation_sync_loop(&self, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(Duration::from_secs(5)).await;
                let maybe_snap = this
                    .update(cx, |view, _| {
                        view.take_pending_cookie_persistence_snapshot()
                            .map(|snap| (snap, Arc::clone(&view.tokio_rt)))
                    })
                    .ok()
                    .flatten();
                let Some((snap, tokio_rt)) = maybe_snap else {
                    continue;
                };
                let site = snap.site;
                let auth_ver = snap.auth_ver;
                let eco_ver = snap.eco_ver;
                let auth_op_gen = snap.auth_op_gen;
                let cred_op = snap.cred_op;
                let cred_mutex = snap.cred_mutex;
                let latest_map = snap.latest_cred_op_by_site;
                let session_opt = snap.session_opt;
                let eco_opt = snap.eco_opt;
                let attempted_eco = eco_opt.is_some();
                let (saved_auth, saved_eco) = spawn_blocking_io(&tokio_rt, move || {
                    let auth_ok = if let (Some((sess, slot_uname)), Some(op_seq)) =
                        (session_opt, cred_op)
                    {
                        let _io_lock = cred_mutex.lock();
                        let still_latest = latest_map
                            .lock()
                            .ok()
                            .and_then(|m| m.get(&site).copied())
                            == Some(op_seq);
                        if !still_latest {
                            false
                        } else {
                            match save_session_for_site(site, &sess) {
                                Ok(()) => {
                                    if let Some(uname) = slot_uname
                                        && let Err(err) =
                                            save_account_session_for_site(site, &uname, &sess)
                                    {
                                        warn!("后台持久化多账号槽位会话失败: {err:#}");
                                    }
                                    true
                                }
                                Err(err) => {
                                    warn!("后台持久化轮换后的主站会话失败: {err:#}");
                                    false
                                }
                            }
                        }
                    } else {
                        false
                    };
                    let eco_ok = if site.supports_ld_ecosystem()
                        && let Some(eco) = eco_opt
                    {
                        match save_eco_cookies(&eco) {
                            Ok(()) => true,
                            Err(err) => {
                                warn!("后台持久化生态站 Cookie 失败: {err:#}");
                                false
                            }
                        }
                    } else {
                        false
                    };
                    (auth_ok, eco_ok)
                })
                .await
                .unwrap_or((false, false));

                let _ = this.update(cx, |view, _| {
                    if saved_auth
                        && view.active_site == site
                        && view.auth_op_gen == auth_op_gen
                        && !view.account_switch_in_flight
                        && auth_ver > view.last_persisted_auth_cookie_ver
                    {
                        view.last_persisted_auth_cookie_ver = auth_ver;
                    }
                    if saved_eco && view.active_site == site && eco_ver > view.last_persisted_eco_cookie_ver
                    {
                        view.last_persisted_eco_cookie_ver = eco_ver;
                        view.last_failed_eco_cookie_ver = 0;
                    } else if attempted_eco && view.active_site == site && !saved_eco {
                        view.last_failed_eco_cookie_ver = eco_ver;
                    }
                });
            }
        })
        .detach();
    }

    fn sync_layout_from_window(&mut self, window: &Window) {
        let wb = window.window_bounds();
        let (mode, bounds) = match wb {
            WindowBounds::Windowed(b) => {
                self.last_windowed_bounds = Some(b);
                (WindowStateMode::Windowed, b)
            }
            WindowBounds::Maximized(b) => (WindowStateMode::Maximized, b),
            WindowBounds::Fullscreen(b) => (WindowStateMode::Fullscreen, b),
        };
        let restore = if matches!(mode, WindowStateMode::Windowed) {
            bounds
        } else {
            self.last_windowed_bounds.unwrap_or(bounds)
        };
        let w = (f32::from(restore.size.width).round() as i32).clamp(960, 7680) as u32;
        let h = (f32::from(restore.size.height).round() as i32).clamp(640, 4320) as u32;
        let x = f32::from(restore.origin.x).round() as i32;
        let y = f32::from(restore.origin.y).round() as i32;

        self.local_state.layout.window_mode = mode;
        self.local_state.layout.window_x = Some(x);
        self.local_state.layout.window_y = Some(y);
        self.local_state.layout.window_width = w;
        self.local_state.layout.window_height = h;
    }

    fn on_window_bounds_changed(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.sync_layout_from_window(window);
        self.schedule_layout_persist(cx);
    }

    fn resolve_effective_dark(settings: &AppSettings, appearance: WindowAppearance) -> bool {
        match settings.effective_theme_mode() {
            ThemeModePreference::System => is_window_appearance_dark(appearance),
            ThemeModePreference::Light => false,
            ThemeModePreference::Dark => true,
        }
    }

    fn on_window_appearance_changed(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !matches!(
            self.app_settings.effective_theme_mode(),
            ThemeModePreference::System
        ) {
            return;
        }
        let next_dark = is_window_appearance_dark(window.appearance());
        if self.dark_mode != next_dark {
            self.dark_mode = next_dark;
            self.app_settings.dark_mode = next_dark;
            self.apply_and_persist_appearance(cx);
            cx.notify();
        }
    }

    fn on_window_activation_changed(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !window.is_window_active() && self.timeline_scrub_drag {
            self.cancel_timeline_scrub(cx);
        }
        if !self.app_settings.clipboard_link_detection || !window.is_window_active() {
            return;
        }
        let Some(text) = cx
            .read_from_clipboard()
            .and_then(|item| item.text())
            .map(|s| s.trim().to_string())
        else {
            return;
        };
        if text.is_empty()
            || text.contains('\n')
            || text.contains('\r')
            || !(text.starts_with("https://") || text.starts_with("http://"))
        {
            return;
        }
        if self.last_detected_clipboard_text.as_deref() == Some(text.as_str()) {
            return;
        }
        let Some((topic_id, post_number)) =
            extract_internal_topic_id(&text, self.site_origin())
        else {
            return;
        };
        self.last_detected_clipboard_text = Some(text);
        if self.selected_topic_id == Some(topic_id) {
            return;
        }
        let site_name = self.active_site_name();
        let label = match post_number {
            Some(p) => format!("检测到剪贴板中的 {site_name} 话题链接（#{topic_id} · {p} 楼）"),
            None => format!("检测到剪贴板中的 {site_name} 话题链接（#{topic_id}）"),
        };
        self.push_clipboard_topic_toast(topic_id, post_number, label, cx);
    }

    fn schedule_layout_persist(&mut self, cx: &mut Context<Self>) {
        self.layout_save_gen = self.layout_save_gen.wrapping_add(1);
        let target_gen = self.layout_save_gen;
        cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(Duration::from_millis(400))
                .await;
            let _ = this.update(cx, |view, _| {
                if view.layout_save_gen == target_gen {
                    view.persist_local_state_async();
                }
            });
        })
        .detach();
    }

    pub(crate) fn save_topic_list_width(&mut self, width_px: f32) {
        let clamped = width_px.round().clamp(330.0, 600.0);
        if (self.topic_list_width - clamped).abs() >= 1.0 {
            self.topic_list_width = clamped;
            self.local_state.layout.topic_list_width = clamped as u32;
            self.persist_local_state_async();
        }
    }

    pub(crate) fn rail_width(&self) -> Pixels {
        if self.rail_expanded {
            RAIL_WIDE_WIDTH
        } else {
            RAIL_NARROW_WIDTH
        }
    }

    pub(crate) fn toggle_rail_expanded(&mut self, cx: &mut Context<Self>) {
        self.rail_expanded = !self.rail_expanded;
        self.local_state.layout.rail_expanded = self.rail_expanded;
        self.persist_local_state_async();
        cx.notify();
    }

    pub(crate) fn toggle_drawer(&mut self, cx: &mut Context<Self>) {
        let next = !self.drawer_open;
        self.close_all_overlays(cx);
        self.drawer_open = next;
        cx.notify();
    }

    /// 仅收起临时弹出悬浮层，保留停靠编辑器与右侧标签页上下文。
    pub(crate) fn close_floating_overlays_only(&mut self) {
        self.site_menu_open = false;
        self.drawer_open = false;
        self.feed_menu_open = false;
        self.lightbox = None;
        self.quoted_post_preview = None;
        self.notifications_panel.open = false;
        if self.chat_overlay.open {
            self.chat_overlay.open = false;
            self.message_bus.set_chat_channel(None);
        }
        self.clear_hover_overlays();
        self.post_more_menu = None;
        self.post_context_menu = None;
        self.flag_post_dialog = None;
        self.boost_dialog = None;
        self.poll_dialog = None;
        self.crypto_dialog = None;
        self.user_card_overlay = None;
        self.bookmark_dialog = None;
        self.post_revision_dialog = None;
        self.eco_oauth_dialog = None;
        self.downloads_overlay.open = false;
        self.tab_context_menu = None;
        self.rail_cat_context_menu = None;
    }

    pub(crate) fn close_all_overlays(&mut self, cx: &mut Context<Self>) {
        self.close_floating_overlays_only();
        self.composer = None;
        self.composer_minimized = false;
        self.active_composer_submission_id = None;
        cx.notify();
    }

    pub(crate) fn toggle_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.search_expanded = !self.search_expanded;
        if self.search_expanded {
            let handle = self.search_input.read(cx).focus_handle(cx);
            handle.focus(window, cx);
        }
        cx.notify();
    }

    pub(crate) fn open_or_focus_inline_global_search(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.search_overlay.open {
            let q = self.search_query.clone();
            self.open_global_search_with_query(q, window, cx);
        } else {
            let handle = self.global_search_input.read(cx).focus_handle(cx);
            handle.focus(window, cx);
            cx.notify();
        }
    }

    pub(crate) fn toggle_reading_rail(&mut self, cx: &mut Context<Self>) {
        self.reading_rail_visible = !self.reading_rail_visible;
        self.app_settings.show_reading_rail = self.reading_rail_visible;
        self.persist_settings_async();
        cx.notify();
    }

    pub(crate) fn toggle_ai_drawer_auto_hide_reading_rail(&mut self, cx: &mut Context<Self>) {
        self.app_settings.ai_drawer_auto_hide_reading_rail =
            !self.app_settings.ai_drawer_auto_hide_reading_rail;
        self.persist_settings_async();
        cx.notify();
    }

    pub(crate) fn toggle_nested_branch_collapse(&mut self, post_id: u64, cx: &mut Context<Self>) {
        if !self.collapsed_nested_posts.remove(&post_id) {
            self.collapsed_nested_posts.insert(post_id);
        }
        cx.notify();
    }

    pub(crate) fn clear_scroll_anchor(&mut self) {
        self.scroll_anchor = None;
        self.scroll_anchor_expected_y = None;
        self.rendered_post_layout.borrow_mut().anchor_target = None;
    }

    pub(crate) fn sync_detail_layout_render_state(&mut self) {
        if self.detail_loading {
            self.clear_scroll_anchor();
            self.rendered_post_layout.borrow_mut().has_pending_scroll = false;
            return;
        }
        let active_tid = self.detail.as_ref().map(|d| d.data.id);
        if let Some((anchor_tid, _, started_at, _)) = self.scroll_anchor {
            let expired = started_at.elapsed() > Duration::from_millis(1500);
            let wrong_topic = active_tid != Some(anchor_tid);
            let user_moved = self.scroll_anchor_expected_y.is_some_and(|expected_y| {
                let cur_y = f32::from(self.detail_scroll_handle.offset().y);
                (cur_y - expected_y).abs() > 2.5
            });
            if expired || wrong_topic || user_moved {
                self.clear_scroll_anchor();
            }
        }
        let mut snap = self.rendered_post_layout.borrow_mut();
        snap.has_pending_scroll =
            self.pending_scroll_post.is_some() || self.pending_scroll_y.is_some();
        snap.anchor_target = self
            .scroll_anchor
            .map(|(tid, post_no, _, top_y)| (tid, post_no, top_y));
    }

    pub(crate) fn handle_detail_layout_prepainted(
        &mut self,
        topic_id: u64,
        cx: &mut Context<Self>,
    ) {
        if self.detail_loading
            || self.detail.as_ref().is_none_or(|d| d.data.id != topic_id)
        {
            return;
        }
        let max_y = f32::from(self.detail_scroll_handle.max_offset().y).max(0.0);
        let mut changed = false;
        if self.pending_scroll_post.is_some() || self.pending_scroll_y.is_some() {
            changed |= self.apply_pending_post_scroll(max_y);
        } else {
            changed |= self.realign_scroll_anchor_if_drifted(topic_id, max_y);
        }
        if changed {
            cx.notify();
        }
    }

    fn realign_scroll_anchor_if_drifted(&mut self, topic_id: u64, max_offset_y: f32) -> bool {
        let Some((anchor_tid, anchor_post, started_at, last_top_y)) = self.scroll_anchor else {
            return false;
        };
        if anchor_tid != topic_id || started_at.elapsed() > Duration::from_millis(1500) {
            self.clear_scroll_anchor();
            return false;
        }
        if let Some(expected_y) = self.scroll_anchor_expected_y {
            let cur_y = f32::from(self.detail_scroll_handle.offset().y);
            if (cur_y - expected_y).abs() > 2.5 {
                self.clear_scroll_anchor();
                return false;
            }
        }
        let found = {
            let snap = self.rendered_post_layout.borrow();
            if snap.topic_id != Some(topic_id) || !snap.measured {
                return false;
            }
            snap.post_tops
                .iter()
                .copied()
                .find(|&(no, _)| no == anchor_post)
        };
        let Some((_, new_top_y)) = found else {
            return false;
        };
        if (new_top_y - last_top_y).abs() <= 1.5 {
            return false;
        }
        let target_y = (new_top_y - 12.0).clamp(0.0, max_offset_y.max(0.0));
        let next_offset = -target_y;
        self.detail_scroll_handle
            .set_offset(point(px(0.), px(next_offset)));
        self.last_detail_scroll_y = next_offset;
        self.scroll_anchor = Some((anchor_tid, anchor_post, started_at, new_top_y));
        self.scroll_anchor_expected_y = Some(next_offset);
        self.rendered_post_layout.borrow_mut().anchor_target =
            Some((anchor_tid, anchor_post, new_top_y));
        true
    }

    pub(crate) fn scroll_detail_to_top(&mut self, cx: &mut Context<Self>) {
        if let Some(active) = self.detail.as_ref()
            && active.earlier_remaining_count() > 0
        {
            self.jump_to_post_number_internal(1, false, cx);
            return;
        }
        self.clear_scroll_anchor();
        self.pending_scroll_post = None;
        self.pending_scroll_y = None;
        self.detail_scroll_handle.set_offset(point(px(0.), px(0.)));
        self.last_detail_scroll_y = 0.0;
        cx.notify();
    }

    pub(crate) fn scroll_detail_to_bottom(&mut self, cx: &mut Context<Self>) {
        if let Some(active) = self.detail.as_ref()
            && active.later_remaining_count() > 0
        {
            let target_last = active
                .data
                .highest_post_number
                .max(active.data.stream_post_ids.len() as u32)
                .max(1);
            self.jump_to_post_number_internal(target_last, true, cx);
            return;
        }
        self.clear_scroll_anchor();
        self.pending_scroll_post = None;
        self.pending_scroll_y = None;
        let max_y = f32::from(self.detail_scroll_handle.max_offset().y).max(0.0);
        self.detail_scroll_handle.set_offset(point(px(0.), px(-max_y)));
        self.last_detail_scroll_y = -max_y;
        cx.notify();
    }

    pub(crate) fn compute_timeline_ratio(&self, mouse_y: f32) -> Option<f32> {
        let bounds = self.timeline_track_bounds.get()?;
        let top = f32::from(bounds.origin.y);
        let height = f32::from(bounds.size.height);
        if height <= 1.0 {
            return None;
        }
        Some(((mouse_y - top) / height).clamp(0.0, 1.0))
    }

    pub(crate) fn begin_timeline_scrub(&mut self, mouse_y: f32, cx: &mut Context<Self>) {
        if self.detail.is_none() {
            return;
        }
        self.clear_scroll_anchor();
        self.pending_scroll_post = None;
        self.pending_scroll_y = None;
        self.timeline_scrub_drag = true;
        self.update_timeline_scrub(mouse_y, cx);
    }

    pub(crate) fn update_timeline_scrub(&mut self, mouse_y: f32, cx: &mut Context<Self>) {
        if !self.timeline_scrub_drag {
            return;
        }
        let Some(ratio) = self.compute_timeline_ratio(mouse_y) else {
            return;
        };
        self.timeline_scrub_ratio = Some(ratio);

        if let Some(active) = &self.detail {
            let max_y = f32::from(self.detail_scroll_handle.max_offset().y).max(0.0);
            if max_y > 1.0 {
                if active.is_stream_fully_loaded() {
                    self.detail_scroll_handle
                        .set_offset(point(px(0.), px(-max_y * ratio)));
                } else if let Some(TimelineTarget::LoadedIndex(_, post_no)) =
                    resolve_timeline_target(&active.data.stream_post_ids, &active.rendered_posts, ratio)
                {
                    let y = self.scroll_offset_for_post_number(active, post_no, max_y);
                    self.detail_scroll_handle
                        .set_offset(point(px(0.), px(-y)));
                }
            }
        }
        cx.notify();
    }

    pub(crate) fn cancel_timeline_scrub(&mut self, cx: &mut Context<Self>) {
        if self.timeline_scrub_drag || self.timeline_scrub_ratio.is_some() {
            self.timeline_scrub_drag = false;
            self.timeline_scrub_ratio = None;
            cx.notify();
        }
    }

    pub(crate) fn end_timeline_scrub(&mut self, cx: &mut Context<Self>) {
        if !self.timeline_scrub_drag {
            return;
        }
        self.timeline_scrub_drag = false;
        let Some(ratio) = self.timeline_scrub_ratio.take() else {
            cx.notify();
            return;
        };

        let resolved = self.detail.as_ref().and_then(|active| {
            let all_loaded = active.is_stream_fully_loaded();
            resolve_timeline_target(&active.data.stream_post_ids, &active.rendered_posts, ratio)
                .map(|target| (all_loaded, target))
        });

        match resolved {
            Some((true, _)) => {
                let max_y = f32::from(self.detail_scroll_handle.max_offset().y).max(0.0);
                if max_y > 1.0 {
                    self.detail_scroll_handle
                        .set_offset(point(px(0.), px(-max_y * ratio)));
                }
                cx.notify();
            }
            Some((false, TimelineTarget::LoadedIndex(_, post_no))) => {
                if let Some(active) = &self.detail {
                    let max_y = f32::from(self.detail_scroll_handle.max_offset().y).max(0.0);
                    if max_y > 1.0 {
                        let y = self.scroll_offset_for_post_number(active, post_no, max_y);
                        self.detail_scroll_handle
                            .set_offset(point(px(0.), px(-y)));
                    }
                }
                cx.notify();
            }
            Some((false, TimelineTarget::UnloadedPostNo(post_no))) => {
                self.jump_to_post_number(post_no, cx);
            }
            None => {
                cx.notify();
            }
        }
    }

    pub(crate) fn toggle_only_op(&mut self, cx: &mut Context<Self>) {
        if !self.only_op_filter {
            let op_known = self.detail.as_ref().is_some_and(|active| {
                crate::views::detail::resolve_topic_op_username(
                    &active.data,
                    &active.rendered_posts,
                    &self.topics,
                )
                .is_some()
            });
            if !op_known {
                self.show_notice(
                    "当前话题暂未获取到题主信息，暂不可开启「只看楼主」筛选",
                    cx,
                );
                return;
            }
        }
        self.clear_scroll_anchor();
        self.pending_scroll_post = None;
        self.pending_scroll_y = None;
        self.only_op_filter = !self.only_op_filter;
        self.rendered_post_layout.borrow_mut().reset_for_topic(None);
        self.detail_scroll_handle.set_offset(point(px(0.), px(0.)));
        self.last_detail_scroll_y = 0.0;
        if self.only_op_filter {
            self.show_notice("已开启「只看楼主」筛选", cx);
        } else {
            self.show_notice("已恢复显示全部楼层", cx);
        }
    }

    pub(crate) fn set_rail_toc_mode(&mut self, toc_mode: bool, cx: &mut Context<Self>) {
        if self.rail_toc_tab != toc_mode {
            self.rail_toc_tab = toc_mode;
            cx.notify();
        }
    }

    pub(crate) fn open_lightbox(
        &mut self,
        images: Vec<PostImage>,
        index: usize,
        cx: &mut Context<Self>,
    ) {
        if images.is_empty() {
            return;
        }
        let clamped = index.min(images.len().saturating_sub(1));
        self.close_all_overlays(cx);
        self.lightbox = Some(LightboxState {
            images,
            current_index: clamped,
            zoom_percent: 100,
            pan_x: 0.0,
            pan_y: 0.0,
            dragging: false,
            drag_start_mouse: None,
            drag_start_pan: (0.0, 0.0),
            drag_moved: false,
            rotation_deg: 0,
            rotated_image: None,
            image_action_busy: false,
        });
        cx.notify();
    }

    pub(crate) fn close_lightbox(&mut self, cx: &mut Context<Self>) {
        if self.lightbox.take().is_some() {
            cx.notify();
        }
    }

    pub(crate) fn lightbox_select_index(&mut self, index: usize, cx: &mut Context<Self>) {
        let Some(lb) = self.lightbox.as_mut() else {
            return;
        };
        if index >= lb.images.len() || lb.current_index == index {
            return;
        }
        lb.current_index = index;
        lb.zoom_percent = 100;
        lb.pan_x = 0.0;
        lb.pan_y = 0.0;
        lb.dragging = false;
        lb.drag_start_mouse = None;
        lb.drag_moved = false;
        lb.rotation_deg = 0;
        lb.rotated_image = None;
        cx.notify();
    }

    pub(crate) fn lightbox_step(&mut self, delta: isize, cx: &mut Context<Self>) {
        let Some(lb) = self.lightbox.as_ref() else {
            return;
        };
        let len = lb.images.len();
        if len <= 1 {
            return;
        }
        let next = ((lb.current_index as isize) + delta).rem_euclid(len as isize) as usize;
        self.lightbox_select_index(next, cx);
    }

    pub(crate) fn lightbox_zoom(&mut self, delta: i16, reset: bool, cx: &mut Context<Self>) {
        let Some(lb) = self.lightbox.as_mut() else {
            return;
        };
        lb.zoom_percent = if reset {
            lb.pan_x = 0.0;
            lb.pan_y = 0.0;
            100
        } else {
            (lb.zoom_percent as i16 + delta).clamp(50, 400) as u16
        };
        cx.notify();
    }

    pub(crate) fn begin_lightbox_drag(&mut self, pos: Point<Pixels>, cx: &mut Context<Self>) {
        let Some(lb) = self.lightbox.as_mut() else {
            return;
        };
        lb.dragging = true;
        lb.drag_moved = false;
        lb.drag_start_mouse = Some(pos);
        lb.drag_start_pan = (lb.pan_x, lb.pan_y);
        cx.notify();
    }

    pub(crate) fn update_lightbox_drag(&mut self, pos: Point<Pixels>, cx: &mut Context<Self>) {
        let Some(lb) = self.lightbox.as_mut() else {
            return;
        };
        if !lb.dragging {
            return;
        }
        let Some(start) = lb.drag_start_mouse else {
            return;
        };
        let dx = f32::from(pos.x) - f32::from(start.x);
        let dy = f32::from(pos.y) - f32::from(start.y);
        if dx.abs() > 4.0 || dy.abs() > 4.0 {
            lb.drag_moved = true;
        }
        lb.pan_x = (lb.drag_start_pan.0 + dx).clamp(-2400.0, 2400.0);
        lb.pan_y = (lb.drag_start_pan.1 + dy).clamp(-2400.0, 2400.0);
        cx.notify();
    }

    pub(crate) fn end_lightbox_drag(&mut self, cx: &mut Context<Self>) {
        let Some(lb) = self.lightbox.as_mut() else {
            return;
        };
        if lb.dragging {
            lb.dragging = false;
            lb.drag_start_mouse = None;
            cx.notify();
        }
    }

    pub(crate) fn rotate_lightbox(&mut self, delta_deg: i16, cx: &mut Context<Self>) {
        let Some(lb) = self.lightbox.as_mut() else {
            return;
        };
        let target_idx = lb.current_index;
        let Some(img_url) = lb.images.get(target_idx).map(|im| im.full_url.clone()) else {
            return;
        };
        let next_deg = ((lb.rotation_deg as i16 + delta_deg).rem_euclid(360)) as u16;
        lb.rotation_deg = next_deg;
        if next_deg == 0 {
            lb.rotated_image = None;
            cx.notify();
            return;
        }
        lb.image_action_busy = true;
        cx.notify();

        let media_cache = Arc::clone(&self.media_cache);
        let client = self.client.clone();
        let tokio_rt = self.tokio_rt.clone();
        cx.spawn(async move |this, cx| {
            let res = spawn_tokio(&tokio_rt, async move {
                load_or_fetch_image_bytes(&media_cache, &client, &img_url).await
            })
            .await
            .and_then(|inner| inner);

            let rendered_res = match res {
                Ok(raw_bytes) => spawn_blocking_io(&tokio_rt, move || {
                    let (png, _, _, _) = transform_image_bytes(&raw_bytes, next_deg)?;
                    Ok::<_, anyhow::Error>(Arc::new(Image::from_bytes(ImageFormat::Png, png)))
                })
                .await
                .and_then(|inner| inner),
                Err(err) => Err(err),
            };

            let _ = this.update(cx, |view, cx| {
                if let Some(lb) = view.lightbox.as_mut() {
                    lb.image_action_busy = false;
                    if lb.current_index == target_idx && lb.rotation_deg == next_deg {
                        match rendered_res {
                            Ok(rotated) => {
                                lb.rotated_image = Some((target_idx, next_deg, rotated));
                            }
                            Err(err) => {
                                view.show_error(format!("旋转图片失败: {err:#}"), false, cx);
                            }
                        }
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(crate) fn copy_lightbox_image(&mut self, cx: &mut Context<Self>) {
        let Some(lb) = self.lightbox.as_mut() else {
            return;
        };
        if lb.image_action_busy {
            return;
        }
        let Some(img_url) = lb.images.get(lb.current_index).map(|im| im.full_url.clone()) else {
            return;
        };
        let rotation = lb.rotation_deg;
        lb.image_action_busy = true;
        cx.notify();

        let media_cache = Arc::clone(&self.media_cache);
        let client = self.client.clone();
        let tokio_rt = self.tokio_rt.clone();
        cx.spawn(async move |this, cx| {
            let fetch_res = spawn_tokio(&tokio_rt, async move {
                load_or_fetch_image_bytes(&media_cache, &client, &img_url).await
            })
            .await
            .and_then(|inner| inner);

            let copy_res = match fetch_res {
                Ok(raw_bytes) => spawn_blocking_io(&tokio_rt, move || {
                    let (png, w, h, rgba) = transform_image_bytes(&raw_bytes, rotation)?;
                    write_image_to_system_clipboard(&png, w, h, &rgba)?;
                    Ok::<_, anyhow::Error>(())
                })
                .await
                .and_then(|inner| inner),
                Err(err) => Err(err),
            };

            let _ = this.update(cx, |view, cx| {
                if let Some(lb) = view.lightbox.as_mut() {
                    lb.image_action_busy = false;
                }
                match copy_res {
                    Ok(()) => view.show_notice("已复制图片位图到系统剪贴板", cx),
                    Err(err) => view.show_error(format!("复制图片失败: {err:#}"), false, cx),
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(crate) fn save_lightbox_image(&mut self, cx: &mut Context<Self>) {
        let Some(lb) = self.lightbox.as_mut() else {
            return;
        };
        if lb.image_action_busy {
            return;
        }
        let Some(img_url) = lb.images.get(lb.current_index).map(|im| im.full_url.clone()) else {
            return;
        };
        let rotation = lb.rotation_deg;
        let suggested = suggest_lightbox_filename(&img_url, rotation != 0);
        let initial_dir = std::env::var_os("USERPROFILE")
            .or_else(|| std::env::var_os("HOME"))
            .map(std::path::PathBuf::from)
            .and_then(|home| {
                let dl = home.join("Downloads");
                if dl.is_dir() {
                    Some(dl)
                } else {
                    let pic = home.join("Pictures");
                    if pic.is_dir() { Some(pic) } else { None }
                }
            })
            .unwrap_or_else(app_data_dir);
        let path_rx = cx.prompt_for_new_path(&initial_dir, Some(&suggested));

        lb.image_action_busy = true;
        cx.notify();

        let media_cache = Arc::clone(&self.media_cache);
        let client = self.client.clone();
        let tokio_rt = self.tokio_rt.clone();
        cx.spawn(async move |this, cx| {
            let picked = match path_rx.await {
                Ok(Ok(Some(path))) => path,
                Ok(Ok(None)) => {
                    let _ = this.update(cx, |view, cx| {
                        if let Some(lb) = view.lightbox.as_mut() {
                            lb.image_action_busy = false;
                        }
                        cx.notify();
                    });
                    return;
                }
                Ok(Err(err)) => {
                    let _ = this.update(cx, |view, cx| {
                        if let Some(lb) = view.lightbox.as_mut() {
                            lb.image_action_busy = false;
                        }
                        view.show_error(format!("打开保存路径对话框失败: {err:#}"), false, cx);
                    });
                    return;
                }
                Err(_) => {
                    let _ = this.update(cx, |view, cx| {
                        if let Some(lb) = view.lightbox.as_mut() {
                            lb.image_action_busy = false;
                        }
                        cx.notify();
                    });
                    return;
                }
            };

            let fetch_res = spawn_tokio(&tokio_rt, async move {
                load_or_fetch_image_bytes(&media_cache, &client, &img_url).await
            })
            .await
            .and_then(|inner| inner);

            let dest_for_notice = picked.clone();
            let write_res = match fetch_res {
                Ok(raw_bytes) => spawn_blocking_io(&tokio_rt, move || {
                    let bytes_to_write = if rotation == 0 {
                        raw_bytes
                    } else {
                        let (png, _, _, _) = transform_image_bytes(&raw_bytes, rotation)?;
                        png
                    };
                    if let Some(parent) = picked.parent() {
                        std::fs::create_dir_all(parent)?;
                    }
                    std::fs::write(&picked, bytes_to_write)?;
                    Ok::<_, anyhow::Error>(())
                })
                .await
                .and_then(|inner| inner),
                Err(err) => Err(err),
            };

            let _ = this.update(cx, |view, cx| {
                if let Some(lb) = view.lightbox.as_mut() {
                    lb.image_action_busy = false;
                }
                match write_res {
                    Ok(()) => view.show_notice(
                        format!("图片已保存至 {}", dest_for_notice.display()),
                        cx,
                    ),
                    Err(err) => view.show_error(format!("保存图片失败: {err:#}"), false, cx),
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(crate) fn copy_lightbox_url(&mut self, cx: &mut Context<Self>) {
        let Some(url) = self
            .lightbox
            .as_ref()
            .and_then(|lb| lb.images.get(lb.current_index))
            .map(|im| im.full_url.clone())
        else {
            return;
        };
        cx.write_to_clipboard(ClipboardItem::new_string(url));
        self.show_notice("已复制原图链接到剪贴板", cx);
    }

    pub(crate) fn close_quoted_post_preview(&mut self, cx: &mut Context<Self>) {
        if self.quoted_post_preview.take().is_some() {
            cx.notify();
        }
    }

    /// 打开被回复目标楼层的轻量预览；若本地尚未加载则异步拉取目标楼层上下文。
    pub(crate) fn open_quoted_post_preview(
        &mut self,
        target_post_number: u32,
        cx: &mut Context<Self>,
    ) {
        let Some(active) = &self.detail else {
            return;
        };
        let topic_id = active.data.id;
        if let Some(found) = active
            .rendered_posts
            .iter()
            .find(|rp| rp.post.post_number == target_post_number)
        {
            self.quoted_post_preview = Some(QuotedPostPreview {
                topic_id,
                post: found.post.clone(),
                content_blocks: found.content_blocks.clone(),
                images: found.images.clone(),
            });
            cx.notify();
            return;
        }

        let expected_switch_gen = self.site_switch_gen;
        let expected_identity = self.current_identity_key();
        let req_gen = self.committed_detail_gen;
        let client = self.client.pinned_to_current_session();
        let tokio_rt = self.tokio_rt.clone();
        self.show_persistent_notice(format!("正在加载 #{target_post_number} 楼原文..."), cx);

        cx.spawn(async move |this, cx| {
            let res = spawn_tokio(&tokio_rt, async move {
                client
                    .fetch_topic_detail(topic_id, Some(target_post_number))
                    .await
            })
            .await
            .unwrap_or_else(|e| Err(DiscourseError::Network(e.to_string())));

            let _ = this.update(cx, |view, cx| {
                if view.site_switch_gen != expected_switch_gen
                    || view.account_switch_in_flight
                    || view.current_identity_key() != expected_identity
                    || view.committed_detail_gen != req_gen
                    || view.selected_topic_id != Some(topic_id)
                {
                    return;
                }
                match res {
                    Ok(data) => {
                        view.clear_loading_toast();
                        let target_post = data
                            .posts
                            .iter()
                            .find(|p| p.post_number == target_post_number)
                            .or_else(|| data.posts.first())
                            .cloned();
                        if let Some(post) = target_post {
                            let origin = view.site_origin();
                            let content_blocks =
                                parse_discourse_content_blocks(&post.cooked, origin);
                            let images = extract_post_images(&post.cooked, origin);
                            view.quoted_post_preview = Some(QuotedPostPreview {
                                topic_id,
                                post,
                                content_blocks,
                                images,
                            });
                        } else {
                            view.show_notice(format!("未找到 #{target_post_number} 楼原文"), cx);
                        }
                    }
                    Err(err) => {
                        view.clear_loading_toast();
                        view.handle_discourse_error(&err, cx);
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn on_jump_floor_input_event(
        &mut self,
        _state: &Entity<InputState>,
        event: &InputEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if matches!(event, InputEvent::PressEnter { .. }) {
            self.submit_jump_floor_input(window, cx);
        }
    }

    pub(crate) fn submit_jump_floor_input(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let raw = self.jump_floor_input.read(cx).value().trim().to_string();
        let trimmed = raw.trim_start_matches('#');
        match trimmed.parse::<u32>() {
            Ok(num) if num >= 1 => {
                self.jump_floor_input
                    .update(cx, |state, cx| state.set_value("", window, cx));
                self.jump_to_post_number(num, cx);
            }
            _ => {
                self.show_notice("请输入有效正整数楼层号（如 15）", cx);
            }
        }
    }

    /// 定位到当前话题指定楼层（若未加载则自动拉取该楼层附近段落后再对齐滚动）。
    pub(crate) fn jump_to_post_number(&mut self, target_no: u32, cx: &mut Context<Self>) {
        self.jump_to_post_number_internal(target_no, false, cx);
    }

    fn jump_to_post_number_internal(
        &mut self,
        target_no: u32,
        fallback_last_loaded: bool,
        cx: &mut Context<Self>,
    ) {
        let Some(active) = &self.detail else {
            return;
        };
        let topic_id = active.data.id;
        let op_username = crate::views::detail::resolve_topic_op_username(
            &active.data,
            &active.rendered_posts,
            &self.topics,
        );

        if let Some(found) = active
            .rendered_posts
            .iter()
            .find(|rp| rp.post.post_number == target_no)
        {
            let was_filtered = self.only_op_filter
                && op_username
                    .as_deref()
                    .is_none_or(|op| !found.post.username.eq_ignore_ascii_case(op));
            let was_collapsed = self.nested_view_enabled
                && uncollapse_nested_ancestors_for_post(
                    &active.rendered_posts,
                    &mut self.collapsed_nested_posts,
                    target_no,
                );
            self.nav_req_gen = self.nav_req_gen.wrapping_add(1);
            self.jump_req_gen = self.jump_req_gen.wrapping_add(1);
            self.clear_scroll_anchor();
            if was_filtered {
                self.only_op_filter = false;
                self.show_notice(format!("已恢复全部楼层并定位至 #{target_no} 楼"), cx);
            } else if was_collapsed {
                self.show_notice(format!("已自动展开折叠分支并定位至 #{target_no} 楼"), cx);
            } else {
                self.show_notice(format!("已定位至 #{target_no} 楼"), cx);
            }
            self.highlighted_post_number = Some(target_no).filter(|&n| n > 1 || fallback_last_loaded);
            self.pending_scroll_y = None;
            self.pending_scroll_post = Some(target_no);
            self.post_scroll_queued = false;
            if was_filtered || was_collapsed {
                self.rendered_post_layout.borrow_mut().reset_for_topic(None);
            } else {
                let max_y = f32::from(self.detail_scroll_handle.max_offset().y);
                if max_y > 1.0 {
                    self.apply_pending_post_scroll(max_y);
                }
            }
            cx.notify();
            return;
        }

        let expected_switch_gen = self.site_switch_gen;
        let expected_identity = self.current_identity_key();
        let committed_gen = self.committed_detail_gen;
        self.nav_req_gen = self.nav_req_gen.wrapping_add(1);
        let nav_gen = self.nav_req_gen;
        self.jump_req_gen = self.jump_req_gen.wrapping_add(1);
        let jump_gen = self.jump_req_gen;
        let client = self.client.pinned_to_current_session();
        let tokio_rt = self.tokio_rt.clone();
        self.show_persistent_notice(
            if fallback_last_loaded {
                "正在加载话题真实尾楼...".to_string()
            } else {
                format!("正在加载并跳转至 #{target_no} 楼...")
            },
            cx,
        );

        cx.spawn(async move |this, cx| {
            let res = spawn_tokio(&tokio_rt, async move {
                client.fetch_topic_detail(topic_id, Some(target_no)).await
            })
            .await
            .unwrap_or_else(|e| Err(DiscourseError::Network(e.to_string())));

            let _ = this.update(cx, |view, cx| {
                if view.site_switch_gen != expected_switch_gen
                    || view.account_switch_in_flight
                    || view.current_identity_key() != expected_identity
                    || view.committed_detail_gen != committed_gen
                    || view.nav_req_gen != nav_gen
                    || view.jump_req_gen != jump_gen
                    || view.selected_topic_id != Some(topic_id)
                {
                    return;
                }
                match res {
                    Ok(data) => {
                        view.clear_loading_toast();
                        let mut found_notice: Option<String> = None;
                        let mut snapshot_to_cache: Option<ActiveTopicDetail> = None;
                        let mut should_clear_anchor = false;
                        let origin = view.site_origin();
                        if view.detail.as_ref().is_some_and(|d| d.data.id == topic_id) {
                            view.cancel_pagination_loads();
                            view.posts_load_more_failed = false;
                        }
                        if let Some(active) = view.detail.as_mut()
                            && active.data.id == topic_id
                        {
                            active.apply_jump_window(data, origin);
                            let op_user = crate::views::detail::resolve_topic_op_username(
                                &active.data,
                                &active.rendered_posts,
                                &view.topics,
                            );
                            let resolved_no = if active
                                .rendered_posts
                                .iter()
                                .any(|rp| rp.post.post_number == target_no)
                            {
                                Some(target_no)
                            } else if fallback_last_loaded && active.later_remaining_count() == 0 {
                                active.rendered_posts.last().map(|rp| rp.post.post_number)
                            } else {
                                None
                            };

                            if let Some(final_no) = resolved_no
                                && let Some(found) = active
                                    .rendered_posts
                                    .iter()
                                    .find(|rp| rp.post.post_number == final_no)
                            {
                                let was_filtered = view.only_op_filter
                                    && op_user
                                        .as_deref()
                                        .is_none_or(|op| !found.post.username.eq_ignore_ascii_case(op));
                                if was_filtered {
                                    view.only_op_filter = false;
                                }
                                if view.nested_view_enabled {
                                    uncollapse_nested_ancestors_for_post(
                                        &active.rendered_posts,
                                        &mut view.collapsed_nested_posts,
                                        final_no,
                                    );
                                }
                                view.rendered_post_layout.borrow_mut().reset_for_topic(None);
                                view.highlighted_post_number =
                                    Some(final_no).filter(|&n| n > 1 || fallback_last_loaded);
                                view.pending_scroll_y = None;
                                view.pending_scroll_post = Some(final_no);
                                view.post_scroll_queued = false;
                                should_clear_anchor = true;
                                found_notice = Some(format!("已定位至 #{final_no} 楼"));
                            } else {
                                found_notice = Some(format!("未找到 #{target_no} 楼，可能已被删除或暂不可见"));
                            }
                            snapshot_to_cache = Some(active.clone());
                        }
                        if should_clear_anchor {
                            view.clear_scroll_anchor();
                        }
                        if let Some(snapshot) = snapshot_to_cache {
                            view.cache_topic_detail(&snapshot);
                        }
                        if let Some(msg) = found_notice {
                            view.show_notice(msg, cx);
                        }
                    }
                    Err(err) => {
                        view.clear_loading_toast();
                        view.present_topic_navigation_error(&err, cx);
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// 根据渲染楼层权重估算目标楼层在可滚动区内的垂直偏移量。
    fn scroll_offset_for_post_number(
        &self,
        active: &ActiveTopicDetail,
        target_no: u32,
        max_offset_y: f32,
    ) -> f32 {
        let op_username = crate::views::detail::resolve_topic_op_username(
            &active.data,
            &active.rendered_posts,
            &self.topics,
        );
        let visible_posts: Vec<&RenderedPost> = active
            .rendered_posts
            .iter()
            .filter(|rp| {
                !self.only_op_filter
                    || op_username
                        .as_deref()
                        .is_some_and(|op| rp.post.username.eq_ignore_ascii_case(op))
            })
            .collect();
        let total = visible_posts.len();
        if total == 0 || max_offset_y <= 1.0 {
            return 0.0;
        }
        let idx = visible_posts
            .iter()
            .position(|rp| rp.post.post_number >= target_no)
            .unwrap_or(total - 1);
        let ratio = if total <= 1 || idx == 0 {
            0.0
        } else {
            let weights: Vec<f32> = visible_posts
                .iter()
                .map(|rp| estimated_post_scroll_weight(rp))
                .collect();
            let prefix: f32 = weights[..idx].iter().sum();
            let tail_sum: f32 = weights[..total.saturating_sub(1)].iter().sum();
            if tail_sum > 1.0 {
                (prefix / tail_sum).clamp(0.0, 1.0)
            } else {
                (idx as f32 / (total - 1) as f32).clamp(0.0, 1.0)
            }
        };
        (max_offset_y * ratio).clamp(0.0, max_offset_y)
    }

    fn apply_post_target_scroll_with_snapshot(
        &mut self,
        active_tid: u64,
        target_no: u32,
        max_y: f32,
        snap: &RenderedPostLayoutSnapshot,
    ) -> bool {
        let Some(active) = self.detail.as_ref().filter(|d| d.data.id == active_tid) else {
            return false;
        };
        if active.rendered_posts.is_empty() {
            self.pending_scroll_post = None;
            return false;
        }
        if let Some((matched_no, target_y, top_y)) =
            resolve_post_scroll_y_from_snapshot(snap, active_tid, target_no, max_y)
        {
            self.pending_scroll_post = None;
            let next_offset = -target_y;
            self.detail_scroll_handle
                .set_offset(point(px(0.), px(next_offset)));
            self.last_detail_scroll_y = next_offset;
            self.scroll_anchor = Some((active_tid, matched_no, Instant::now(), top_y));
            self.scroll_anchor_expected_y = Some(next_offset);
            self.rendered_post_layout.borrow_mut().anchor_target =
                Some((active_tid, matched_no, top_y));
            return true;
        }

        let op_username = crate::views::detail::resolve_topic_op_username(
            &active.data,
            &active.rendered_posts,
            &self.topics,
        );
        let visible_count = active
            .rendered_posts
            .iter()
            .filter(|rp| {
                !self.only_op_filter
                    || op_username
                        .as_deref()
                        .is_some_and(|op| rp.post.username.eq_ignore_ascii_case(op))
            })
            .count();
        if snap.post_tops.len() != visible_count {
            return false;
        }

        self.pending_scroll_post = None;
        if max_y <= 1.0 {
            self.detail_scroll_handle.set_offset(point(px(0.), px(0.)));
            self.last_detail_scroll_y = 0.0;
            self.clear_scroll_anchor();
            return true;
        }
        let y = self.scroll_offset_for_post_number(active, target_no, max_y);
        let next_offset = -y;
        self.detail_scroll_handle
            .set_offset(point(px(0.), px(next_offset)));
        self.last_detail_scroll_y = next_offset;
        self.clear_scroll_anchor();
        true
    }

    /// 按当前帖真实楼层坐标快照或标签滚动记录应用等待中的滚动位置。
    pub(crate) fn apply_pending_post_scroll(&mut self, max_offset_y: f32) -> bool {
        if self.detail_loading {
            return false;
        }
        let Some(active_tid) = self.detail.as_ref().map(|d| d.data.id) else {
            return false;
        };
        let snap = self.rendered_post_layout.borrow().clone();
        if snap.topic_id != Some(active_tid) || !snap.measured {
            return false;
        }

        let max_y = max_offset_y.max(0.0);
        if let Some(target_y) = self.pending_scroll_y.take() {
            let fallback_post = self.pending_scroll_post.take();
            let desired_y = -target_y;
            if max_y > 1.0 && desired_y.is_finite() && desired_y >= 0.0 && desired_y <= max_y + 16.0
            {
                let clamped = (-desired_y).clamp(-max_y, 0.0);
                self.detail_scroll_handle
                    .set_offset(point(px(0.), px(clamped)));
                self.last_detail_scroll_y = clamped;
                self.clear_scroll_anchor();
                return true;
            }
            if let Some(target_no) = fallback_post {
                return self.apply_post_target_scroll_with_snapshot(
                    active_tid,
                    target_no,
                    max_y,
                    &snap,
                );
            }
            if max_y <= 1.0 {
                self.detail_scroll_handle.set_offset(point(px(0.), px(0.)));
                self.last_detail_scroll_y = 0.0;
                self.clear_scroll_anchor();
                return true;
            }
            let clamped = target_y.clamp(-max_y, 0.0);
            self.detail_scroll_handle
                .set_offset(point(px(0.), px(clamped)));
            self.last_detail_scroll_y = clamped;
            self.clear_scroll_anchor();
            return true;
        }

        let Some(target_no) = self.pending_scroll_post else {
            return false;
        };
        self.apply_post_target_scroll_with_snapshot(active_tid, target_no, max_y, &snap)
    }

    // ---------- Stage 4：全局快捷键、命令面板、个人与私信、设置、多标签与多账号 ----------

    fn on_global_keystroke(
        &mut self,
        event: &KeystrokeEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if let Some(recording_action) = self.recording_shortcut {
            if event.keystroke.key.eq_ignore_ascii_case("escape") {
                self.recording_shortcut = None;
                self.show_notice("已取消快捷键录制", cx);
            } else if let Some(combo) = format_keystroke_combo(&event.keystroke) {
                self.recording_shortcut = None;
                self.assign_shortcut_combo(recording_action, combo.clone(), cx);
                self.show_notice(
                    format!("已更新「{}」快捷键为 {combo}", recording_action.label()),
                    cx,
                );
            }
            return true;
        }

        let key = event.keystroke.key.to_ascii_lowercase();
        if self.lightbox.is_some() {
            match key.as_str() {
                "escape" => {
                    self.close_lightbox(cx);
                    return true;
                }
                "left" | "arrowleft" => {
                    self.lightbox_step(-1, cx);
                    return true;
                }
                "right" | "arrowright" => {
                    self.lightbox_step(1, cx);
                    return true;
                }
                "=" | "+" | "equal" => {
                    self.lightbox_zoom(25, false, cx);
                    return true;
                }
                "-" | "minus" => {
                    self.lightbox_zoom(-25, false, cx);
                    return true;
                }
                "0" => {
                    self.lightbox_zoom(0, true, cx);
                    return true;
                }
                "r" => {
                    self.rotate_lightbox(90, cx);
                    return true;
                }
                _ => {}
            }
        }

        if key == "escape" && self.handle_escape_shortcut(cx) {
            return true;
        }

        if let Some(comp) = self.composer.as_mut()
            && !self.composer_minimized
            && !comp.preview_mode
            && let Some(ac) = comp.autocomplete.as_mut()
            && !ac.candidates.is_empty()
        {
            match key.as_str() {
                "down" | "arrowdown" => {
                    ac.selected_index = (ac.selected_index + 1) % ac.candidates.len();
                    cx.notify();
                    return true;
                }
                "up" | "arrowup" => {
                    ac.selected_index = (ac.selected_index + ac.candidates.len() - 1) % ac.candidates.len();
                    cx.notify();
                    return true;
                }
                "enter" | "return" | "tab"
                    if !event.keystroke.modifiers.control
                        && !event.keystroke.modifiers.platform
                        && !event.keystroke.modifiers.alt =>
                {
                    let idx = ac.selected_index;
                    if self.apply_composer_autocomplete(idx, window, cx) {
                        return true;
                    }
                }
                _ => {}
            }
        }

        if event.keystroke.modifiers.alt
            && (key == "left" || key == "arrowleft")
            && self.navigate_back(cx)
        {
            return true;
        }
        if event.keystroke.modifiers.alt
            && (key == "right" || key == "arrowright")
            && self.navigate_forward(cx)
        {
            return true;
        }

        if let Some(comp) = &self.composer
            && !self.composer_minimized
            && !comp.submitting
            && matches_shortcut_spec("Ctrl+Enter", &event.keystroke)
        {
            self.submit_composer(window, cx);
            return true;
        }

        let has_modifier = event.keystroke.modifiers.control
            || event.keystroke.modifiers.platform
            || event.keystroke.modifiers.alt;
        let focused_in_input = window.focused_input(cx).is_some();
        if focused_in_input && !has_modifier {
            return false;
        }

        if matches_shortcut_spec(&self.app_settings.shortcut_search, &event.keystroke) {
            self.open_or_focus_inline_global_search(window, cx);
            return true;
        }
        if matches_shortcut_spec(&self.app_settings.shortcut_open_settings, &event.keystroke) {
            self.open_settings_panel(cx);
            return true;
        }
        if matches_shortcut_spec(&self.app_settings.shortcut_refresh, &event.keystroke) {
            self.refresh_active_tab(cx);
            return true;
        }
        if matches_shortcut_spec(&self.app_settings.shortcut_new_topic, &event.keystroke) {
            self.open_new_topic_composer(window, cx);
            return true;
        }
        if matches_shortcut_spec(&self.app_settings.shortcut_close_tab, &event.keystroke)
            && self.close_active_tab(cx)
        {
            return true;
        }
        if matches_shortcut_spec(&self.app_settings.shortcut_toggle_rail, &event.keystroke) {
            self.toggle_rail_expanded(cx);
            return true;
        }
        if matches_shortcut_spec(&self.app_settings.shortcut_pin_tab, &event.keystroke)
            && let Some(kind) = self.active_tab.clone()
            && matches!(kind, WorkspaceTabKind::Topic(_))
        {
            self.toggle_pin_workspace_tab(&kind, cx);
            return true;
        }
        if matches_shortcut_spec(&self.app_settings.shortcut_toggle_theme, &event.keystroke) {
            self.toggle_theme(cx);
            return true;
        }
        if !focused_in_input {
            if matches_shortcut_spec(&self.app_settings.shortcut_next_topic, &event.keystroke) {
                self.step_topic_selection(1, cx);
                return true;
            }
            if matches_shortcut_spec(&self.app_settings.shortcut_prev_topic, &event.keystroke) {
                self.step_topic_selection(-1, cx);
                return true;
            }
            let in_topic_detail =
                self.detail.is_some() && matches!(self.active_tab, None | Some(WorkspaceTabKind::Topic(_)));
            if in_topic_detail {
                if matches_shortcut_spec(&self.app_settings.shortcut_scroll_bottom, &event.keystroke)
                {
                    self.scroll_detail_to_bottom(cx);
                    return true;
                }
                if matches_shortcut_spec(&self.app_settings.shortcut_scroll_top, &event.keystroke) {
                    self.scroll_detail_to_top(cx);
                    return true;
                }
                if matches_shortcut_spec(&self.app_settings.shortcut_reply, &event.keystroke) {
                    self.open_reply_composer(None, None, window, cx);
                    return true;
                }
                if matches_shortcut_spec(&self.app_settings.shortcut_like_topic, &event.keystroke)
                    && let Some(op_id) = self
                        .detail
                        .as_ref()
                        .and_then(|d| d.rendered_posts.iter().find(|rp| rp.post.post_number == 1))
                        .map(|rp| rp.post.id)
                {
                    self.toggle_post_like(op_id, cx);
                    return true;
                }
                if matches_shortcut_spec(&self.app_settings.shortcut_bookmark_topic, &event.keystroke)
                {
                    self.toggle_topic_bookmark(cx);
                    return true;
                }
            }
        }
        false
    }

    fn step_topic_selection(&mut self, delta: isize, cx: &mut Context<Self>) {
        if self.filtered_indices.is_empty() {
            return;
        }
        let current_pos = self.selected_topic_id.and_then(|tid| {
            self.filtered_indices
                .iter()
                .position(|&idx| self.topics.get(idx).is_some_and(|t| t.id == tid))
        });
        let next_pos = match current_pos {
            Some(pos) => (pos as isize + delta)
                .clamp(0, self.filtered_indices.len().saturating_sub(1) as isize)
                as usize,
            None => 0,
        };
        if let Some(&topic_idx) = self.filtered_indices.get(next_pos)
            && let Some(topic) = self.topics.get(topic_idx)
        {
            let tid = topic.id;
            self.topic_list_state.scroll_to_reveal_item(next_pos);
            self.select_topic(tid, None, cx);
        }
    }

    fn handle_escape_shortcut(&mut self, cx: &mut Context<Self>) -> bool {
        if self.timeline_scrub_drag {
            self.cancel_timeline_scrub(cx);
            return true;
        }
        if self.composer_resize_drag.take().is_some() {
            cx.notify();
            return true;
        }
        if self.downloads_overlay.open {
            self.downloads_overlay.open = false;
            cx.notify();
            return true;
        }
        if self.eco_oauth_dialog.take().is_some() {
            cx.notify();
            return true;
        }
        if self.ai_assistant_overlay.resize_drag.take().is_some()
            || self.ai_assistant_overlay.open
        {
            self.ai_assistant_overlay.open = false;
            cx.notify();
            return true;
        }
        if self.post_revision_dialog.take().is_some() {
            cx.notify();
            return true;
        }
        if self.bookmark_dialog.take().is_some() {
            cx.notify();
            return true;
        }
        if self.user_card_overlay.take().is_some() {
            cx.notify();
            return true;
        }
        if self.flag_post_dialog.take().is_some() {
            cx.notify();
            return true;
        }
        if self.tab_context_menu.take().is_some()
            || self.rail_cat_context_menu.take().is_some()
            || self.post_more_menu.take().is_some()
            || self.post_context_menu.take().is_some()
        {
            cx.notify();
            return true;
        }
        if self.lightbox.take().is_some() || self.quoted_post_preview.take().is_some() {
            cx.notify();
            return true;
        }
        if let Some(comp) = self.composer.as_mut()
            && !self.composer_minimized
            && comp.autocomplete.take().is_some()
        {
            cx.notify();
            return true;
        }
        if self.composer.is_some() {
            if self.app_settings.docked_composer {
                if !self.composer_minimized {
                    self.composer_minimized = true;
                    cx.notify();
                    return true;
                }
            } else {
                self.composer = None;
                self.composer_minimized = false;
                self.active_composer_submission_id = None;
                self.composer_draft_gen = self.composer_draft_gen.wrapping_add(1);
                cx.notify();
                return true;
            }
        }
        if self.notifications_panel.open {
            self.notifications_panel.open = false;
            cx.notify();
            return true;
        }
        if self.chat_overlay.open {
            self.close_chat_panel(cx);
            return true;
        }
        if self.drawer_open
            || self.feed_menu_open
            || self.hover_reaction_picker.is_some()
        {
            self.close_floating_overlays_only();
            cx.notify();
            return true;
        }
        if self.search_overlay.open {
            self.close_search_overlay(cx);
            return true;
        }
        if self.focus_reading_mode {
            self.focus_reading_mode = false;
            cx.notify();
            return true;
        }
        false
    }

    // --- 个人中心、他人主页与私信 ---

    pub(crate) fn open_profile_panel(
        &mut self,
        target_username: Option<String>,
        cx: &mut Context<Self>,
    ) {
        self.open_profile_panel_with_history(target_username, None, cx);
    }

    fn open_profile_panel_with_history(
        &mut self,
        target_username: Option<String>,
        mut history_nav: Option<HistoryNavIntent>,
        cx: &mut Context<Self>,
    ) -> bool {
        let normalized_other = target_username
            .map(|u| u.trim().to_string())
            .filter(|u| !u.is_empty())
            .filter(|u| {
                !self
                    .current_user
                    .as_ref()
                    .is_some_and(|cur| cur.username.eq_ignore_ascii_case(u))
            });
        let kind = WorkspaceTabKind::Profile(normalized_other.clone());
        let tab_title = match &normalized_other {
            None => self
                .current_user
                .as_ref()
                .map(|u| format!("个人 · @{}", u.username))
                .unwrap_or_else(|| "登录 / 个人中心".to_string()),
            Some(u) => format!("用户 · @{u}"),
        };

        self.close_floating_overlays_only();
        self.cancel_pending_topic_navigation(true);
        if self.active_tab.as_ref() != Some(&kind) {
            if history_nav.is_none() && !self.nav_restoring {
                self.record_nav_snapshot();
            }
            self.save_active_tab_scroll_and_cache();
            if !self.upsert_open_tab(kind.clone(), &tab_title, "profile", cx) {
                return false;
            }
            if let Some(prev) = self.active_tab.clone()
                && prev != kind
            {
                self.last_left_tab = Some(prev);
            }
            self.flush_reading_timings();
            if let Some(intent) = history_nav.take() {
                self.commit_history_nav_intent(intent);
            }
            self.bump_committed_detail_gen();
            self.ai_assistant_overlay.open = false;
            self.ai_assistant_overlay.resize_drag = None;
            self.clear_hover_overlays();
            self.active_tab = Some(kind);
        }

        let is_self_target = normalized_other.is_none();
        let fetch_uname = normalized_other
            .or_else(|| self.current_user.as_ref().map(|u| u.username.clone()));

        let Some(uname) = fetch_uname else {
            self.profile_panel.reset_for_handoff();
            cx.notify();
            return true;
        };

        if self.profile_panel.target_username.eq_ignore_ascii_case(&uname)
            && (self.profile_panel.profile.is_some() || self.profile_panel.loading_header)
        {
            if !self.profile_panel.loading_header
                && (self.profile_panel.profile.is_none() || self.profile_panel.summary.is_none())
            {
                let hgen = self.profile_panel.header_req_gen.wrapping_add(1);
                self.profile_panel.header_req_gen = hgen;
                self.profile_panel.loading_header = true;
                self.spawn_profile_header_fetch(uname, hgen, cx);
            }
            if is_self_target {
                self.refresh_connected_eco_cards_if_needed(cx);
            }
            cx.notify();
            return true;
        }

        self.load_profile_target_data(uname, cx);
        true
    }

    fn refresh_connected_eco_cards_if_needed(&mut self, cx: &mut Context<Self>) {
        if !self.active_site.supports_ld_ecosystem() {
            return;
        }
        if self.ecosystem_overlay.ldc_info.is_none()
            && !self.ecosystem_overlay.ldc_loading
            && self.client.has_eco_cookies(EcoServiceKind::Ldc)
        {
            self.refresh_ldc_account(cx);
        }
        if self.ecosystem_overlay.cdk_info.is_none()
            && !self.ecosystem_overlay.cdk_loading
            && self.client.has_eco_cookies(EcoServiceKind::Cdk)
        {
            self.refresh_cdk_data(cx);
        }
    }

    fn spawn_profile_header_fetch(
        &self,
        uname: String,
        header_req_gen: u64,
        cx: &mut Context<Self>,
    ) {
        let client = self.client.clone();
        let tokio_rt = self.tokio_rt.clone();
        let header_user = uname;
        cx.spawn(async move |this, cx| {
            let (prof_res, sum_res) = spawn_tokio(&tokio_rt, async move {
                let c2 = client.clone();
                futures::join!(
                    client.fetch_user_profile(&header_user),
                    c2.fetch_user_summary(&header_user),
                )
            })
            .await
            .unwrap_or_else(|e| {
                (
                    Err(DiscourseError::Network(e.to_string())),
                    Err(DiscourseError::Network(e.to_string())),
                )
            });

            let _ = this.update(cx, |view, cx| {
                if view.profile_panel.header_req_gen != header_req_gen {
                    return;
                }
                view.profile_panel.loading_header = false;
                if let Ok(mut prof) = prof_res {
                    let is_self_prof = view
                        .current_user
                        .as_ref()
                        .is_some_and(|u| u.username.eq_ignore_ascii_case(&prof.username));
                    if is_self_prof {
                        if prof.gamification_score.is_none() {
                            prof.gamification_score =
                                view.current_user.as_ref().and_then(|u| u.gamification_score);
                        } else if let Some(u) = view.current_user.as_mut()
                            && u.gamification_score.is_none()
                        {
                            u.gamification_score = prof.gamification_score;
                        }
                    }
                    view.profile_panel.profile = Some(prof);
                }
                if let Ok(sum) = sum_res {
                    view.profile_panel.summary = Some(sum);
                }
                if view.profile_panel.active_tab == ProfileTab::TrustLevel {
                    view.load_profile_tab_data(cx);
                    return;
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn load_profile_target_data(&mut self, uname: String, cx: &mut Context<Self>) {
        let header_req_gen = self.profile_panel.header_req_gen.wrapping_add(1);
        let tab_req_gen = self.profile_panel.tab_req_gen.wrapping_add(1);
        let is_self = self
            .current_user
            .as_ref()
            .is_some_and(|u| u.username.eq_ignore_ascii_case(&uname));
        let next_write_epoch = self.profile_panel.write_epoch.wrapping_add(1);
        self.profile_panel = ProfilePanelState {
            target_username: uname.clone(),
            active_tab: ProfileTab::CreatedTopics,
            loading_header: true,
            loading_list: true,
            header_req_gen,
            tab_req_gen,
            write_epoch: next_write_epoch,
            ..ProfilePanelState::default()
        };
        cx.notify();

        self.spawn_profile_header_fetch(uname, header_req_gen, cx);
        if is_self && self.active_site.supports_ld_ecosystem() {
            self.refresh_connected_eco_cards_if_needed(cx);
        }
        self.load_profile_tab_data(cx);
    }

    pub(crate) fn refresh_profile_center(&mut self, cx: &mut Context<Self>) {
        let uname = if !self.profile_panel.target_username.trim().is_empty() {
            self.profile_panel.target_username.clone()
        } else if let Some(u) = self.current_user.as_ref() {
            u.username.clone()
        } else {
            return;
        };
        let is_self_target = self
            .current_user
            .as_ref()
            .is_some_and(|u| u.username.eq_ignore_ascii_case(&uname));
        let hgen = self.profile_panel.header_req_gen.wrapping_add(1);
        self.profile_panel.header_req_gen = hgen;
        self.profile_panel.loading_header = true;
        self.spawn_profile_header_fetch(uname, hgen, cx);

        if is_self_target && self.active_site.supports_ld_ecosystem() {
            if self.client.has_eco_cookies(EcoServiceKind::Ldc) {
                self.refresh_ldc_account_force(cx);
            }
            if self.client.has_eco_cookies(EcoServiceKind::Cdk) {
                self.refresh_cdk_data_force(cx);
            }
        }

        match self.profile_panel.active_tab {
            ProfileTab::ReadLater | ProfileTab::LocalHistory | ProfileTab::AccountSecurity => {
                cx.notify();
            }
            ProfileTab::EcoLdc => {
                if self.active_site.supports_ld_ecosystem() {
                    self.refresh_ldc_account_force(cx);
                }
            }
            ProfileTab::EcoCdk => {
                if self.active_site.supports_ld_ecosystem() {
                    self.refresh_cdk_data_force(cx);
                }
            }
            _ => {
                self.load_profile_tab_data(cx);
            }
        }
        self.show_notice("正在刷新个人中心数据...", cx);
    }

    pub(crate) fn refresh_active_profile_tab(&mut self, cx: &mut Context<Self>) {
        match self.profile_panel.active_tab {
            ProfileTab::ReadLater | ProfileTab::LocalHistory | ProfileTab::AccountSecurity => {
                cx.notify();
            }
            ProfileTab::EcoLdc => self.refresh_ldc_account_force(cx),
            ProfileTab::EcoCdk => self.refresh_cdk_data_force(cx),
            _ => self.load_profile_tab_data(cx),
        }
    }

    pub(crate) fn switch_profile_tab(&mut self, tab: ProfileTab, cx: &mut Context<Self>) {
        if self.profile_panel.active_tab == tab {
            return;
        }
        self.profile_panel.active_tab = tab;
        self.load_profile_tab_data(cx);
    }

    pub(crate) fn toggle_pm_box_mode(&mut self, sent_mode: bool, cx: &mut Context<Self>) {
        if self.profile_panel.pm_sent_mode == sent_mode
            && self.profile_panel.active_tab == ProfileTab::PrivateMessages
        {
            return;
        }
        self.profile_panel.pm_sent_mode = sent_mode;
        self.profile_panel.active_tab = ProfileTab::PrivateMessages;
        self.load_profile_tab_data(cx);
    }

    pub(crate) fn load_profile_tab_data(&mut self, cx: &mut Context<Self>) {
        let tab = self.profile_panel.active_tab;
        if matches!(
            tab,
            ProfileTab::ReadLater
                | ProfileTab::LocalHistory
                | ProfileTab::AccountSecurity
                | ProfileTab::EcoLdc
                | ProfileTab::EcoCdk
        ) {
            self.profile_panel.loading_list = false;
            if tab == ProfileTab::EcoLdc
                && self.ecosystem_overlay.ldc_info.is_none()
                && !self.ecosystem_overlay.ldc_loading
                && self.ecosystem_overlay.ldc_error.is_none()
            {
                self.refresh_ldc_account(cx);
                return;
            }
            if tab == ProfileTab::EcoCdk
                && self.ecosystem_overlay.cdk_info.is_none()
                && !self.ecosystem_overlay.cdk_loading
                && self.ecosystem_overlay.cdk_error.is_none()
            {
                self.refresh_cdk_data(cx);
                return;
            }
            cx.notify();
            return;
        }
        let target = self.profile_panel.target_username.clone();
        if target.is_empty() && tab != ProfileTab::Groups {
            return;
        }
        self.profile_panel.tab_req_gen = self.profile_panel.tab_req_gen.wrapping_add(1);
        let tab_req_gen = self.profile_panel.tab_req_gen;
        self.profile_panel.loading_list = true;
        self.profile_panel.topics.clear();
        self.profile_panel.user_actions.clear();
        self.profile_panel.bookmarks.clear();
        self.profile_panel.badges.clear();
        self.profile_panel.groups.clear();
        self.profile_panel.group_has_more = false;
        self.profile_panel.trust_error = None;
        cx.notify();

        let group_filter_mine = self.profile_panel.group_filter_mine;
        let group_query = self.profile_panel.group_search_query.trim().to_string();
        let pm_sent_mode = self.profile_panel.pm_sent_mode;
        let is_self_user = self
            .current_user
            .as_ref()
            .is_some_and(|u| u.username.eq_ignore_ascii_case(&target));
        let known_tl = self
            .profile_panel
            .profile
            .as_ref()
            .map(|p| p.trust_level)
            .or_else(|| {
                if is_self_user {
                    self.current_user.as_ref().map(|u| u.trust_level)
                } else {
                    None
                }
            })
            .unwrap_or(1);
        let summary_snapshot = self.profile_panel.summary.clone();

        let client = self.client.clone();
        let tokio_rt = self.tokio_rt.clone();
        let site_supports_eco = self.active_site.supports_ld_ecosystem();
        cx.spawn(async move |this, cx| {
            enum TabRes {
                Topics(Vec<TopicListItem>),
                UserActions(Vec<UserActionItem>),
                Bookmarks(Vec<BookmarkEntry>),
                Badges(Vec<UserBadgeItem>),
                Groups {
                    groups: Vec<GroupItem>,
                    has_more: bool,
                },
                TrustLevel {
                    progress: Box<TrustLevelProgress>,
                    err_note: Option<String>,
                    fetched_summary: Option<UserSummaryStats>,
                },
            }

            let res: Result<TabRes, DiscourseError> = spawn_tokio(&tokio_rt, async move {
                match tab {
                    ProfileTab::CreatedTopics => {
                        let page = client.fetch_user_created_topics(&target, 0).await?;
                        Ok(TabRes::Topics(page.topics))
                    }
                    ProfileTab::Replies => {
                        let items = client.fetch_user_actions(&target, "5", 0).await?;
                        Ok(TabRes::UserActions(items))
                    }
                    ProfileTab::Likes => {
                        let items = client.fetch_user_actions(&target, "1", 0).await?;
                        Ok(TabRes::UserActions(items))
                    }
                    ProfileTab::Bookmarks => {
                        let bms = client.fetch_user_bookmarks(&target, 0).await?;
                        Ok(TabRes::Bookmarks(bms))
                    }
                    ProfileTab::Badges => {
                        let items = client.fetch_user_badges(&target).await?;
                        Ok(TabRes::Badges(items))
                    }
                    ProfileTab::Groups => {
                        let filter_opt = (!group_query.is_empty()).then_some(group_query.as_str());
                        let type_opt = group_filter_mine.then_some("my");
                        let page = client.fetch_groups(filter_opt, type_opt, 0).await?;
                        Ok(TabRes::Groups {
                            groups: page.groups,
                            has_more: page.has_more,
                        })
                    }
                    ProfileTab::TrustLevel => {
                        let mut fetched_summary = None;
                        let effective_summary = if let Some(s) = summary_snapshot.clone() {
                            Some(s)
                        } else if !target.is_empty() {
                            if let Ok(sum) = client.fetch_user_summary(&target).await {
                                fetched_summary = Some(sum.clone());
                                Some(sum)
                            } else {
                                None
                            }
                        } else {
                            None
                        };

                        if !site_supports_eco {
                            let progress = build_fallback_trust_level_progress(
                                known_tl,
                                effective_summary.as_ref(),
                                Some("当前站点基于论坛公开统计展示信任等级参考指标"),
                            );
                            return Ok(TabRes::TrustLevel {
                                progress: Box::new(progress),
                                err_note: None,
                                fetched_summary,
                            });
                        }
                        if !is_self_user {
                            let progress = build_fallback_trust_level_progress(
                                known_tl,
                                effective_summary.as_ref(),
                                Some("connect.linux.do 仅展示当前登录账号的精确升级明细，以下为公开统计估算"),
                            );
                            return Ok(TabRes::TrustLevel {
                                progress: Box::new(progress),
                                err_note: None,
                                fetched_summary,
                            });
                        }
                        match client.fetch_connect_trust_level(known_tl).await {
                            Ok(progress) => Ok(TabRes::TrustLevel {
                                progress: Box::new(progress),
                                err_note: None,
                                fetched_summary,
                            }),
                            Err(err) => {
                                let msg = err.to_string();
                                let progress = build_fallback_trust_level_progress(
                                    known_tl,
                                    effective_summary.as_ref(),
                                    Some(&format!("连接站拉取受限（{msg}），已自动回退到论坛公开统计估算")),
                                );
                                Ok(TabRes::TrustLevel {
                                    progress: Box::new(progress),
                                    err_note: Some(msg),
                                    fetched_summary,
                                })
                            }
                        }
                    }
                    ProfileTab::PrivateMessages => {
                        let page = client.fetch_private_messages(&target, pm_sent_mode, 0).await?;
                        Ok(TabRes::Topics(page.topics))
                    }
                    ProfileTab::CloudHistory => {
                        let page = client.fetch_browsing_history(0).await?;
                        Ok(TabRes::Topics(page.topics))
                    }
                    ProfileTab::ReadLater
                    | ProfileTab::LocalHistory
                    | ProfileTab::AccountSecurity
                    | ProfileTab::EcoLdc
                    | ProfileTab::EcoCdk => Ok(TabRes::Topics(Vec::new())),
                }
            })
            .await
            .unwrap_or_else(|e| Err(DiscourseError::Network(e.to_string())));

            let _ = this.update(cx, |view, cx| {
                if view.profile_panel.tab_req_gen != tab_req_gen {
                    return;
                }
                view.profile_panel.loading_list = false;
                match res {
                    Ok(TabRes::Topics(items)) => {
                        view.profile_panel.topics = items;
                    }
                    Ok(TabRes::UserActions(items)) => {
                        view.profile_panel.user_actions = items;
                    }
                    Ok(TabRes::Bookmarks(items)) => {
                        view.profile_panel.bookmarks = items;
                    }
                    Ok(TabRes::Badges(items)) => {
                        view.profile_panel.badges = items;
                    }
                    Ok(TabRes::Groups { groups, has_more }) => {
                        view.profile_panel.groups = groups;
                        view.profile_panel.group_has_more = has_more;
                    }
                    Ok(TabRes::TrustLevel {
                        progress,
                        err_note,
                        fetched_summary,
                    }) => {
                        if let Some(sum) = fetched_summary {
                            view.profile_panel.summary = Some(sum);
                        }
                        view.profile_panel.trust_progress = Some(*progress);
                        view.profile_panel.trust_error = err_note;
                    }
                    Err(err) => {
                        view.handle_discourse_error(&err, cx);
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(crate) fn toggle_pm_composer(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.require_login("发送站内私信", cx) {
            return;
        }
        let next = !self.profile_panel.pm_composer_open;
        self.profile_panel.pm_composer_open = next;
        if next {
            let target = self.profile_panel.target_username.clone();
            let is_self = self
                .current_user
                .as_ref()
                .is_some_and(|u| u.username.eq_ignore_ascii_case(&target));
            let initial_recipient = if is_self { String::new() } else { target };
            self.pm_recipients_input
                .update(cx, |s, cx| s.set_value(initial_recipient, window, cx));
            self.pm_title_input
                .update(cx, |s, cx| s.set_value("", window, cx));
            self.pm_body_input
                .update(cx, |s, cx| s.set_value("", window, cx));
        }
        cx.notify();
    }

    pub(crate) fn submit_private_message(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.require_login("发送站内私信", cx) {
            return;
        }
        if self.profile_panel.pm_submitting {
            return;
        }
        let recipients: Vec<String> = self
            .pm_recipients_input
            .read(cx)
            .value()
            .split([',', '，', ' '])
            .map(|s| s.trim().trim_start_matches('@'))
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .collect();
        let title = self.pm_title_input.read(cx).value().trim().to_string();
        let raw = self.pm_body_input.read(cx).value().to_string();
        if recipients.is_empty() || title.is_empty() || raw.trim().is_empty() {
            self.show_notice("请填写私信收件人、标题与正文内容", cx);
            return;
        }

        self.profile_panel.pm_submitting = true;
        cx.notify();

        let (scope, client) = self.snapshot_ui_write_scope();
        let op_epoch = self.profile_panel.write_epoch;
        let tokio_rt = self.tokio_rt.clone();
        let win_handle = window.window_handle();
        cx.spawn(async move |this, cx| {
            let res = spawn_tokio(&tokio_rt, async move {
                client.create_private_message(&title, &raw, &recipients).await
            })
            .await
            .unwrap_or_else(|e| Err(DiscourseError::Network(e.to_string())));

            let _ = cx.update_window(win_handle, |_, window, cx| {
                let _ = this.update(cx, |view, cx| {
                    if view.profile_panel.write_epoch == op_epoch {
                        view.profile_panel.pm_submitting = false;
                    }
                    if !view.ui_write_identity_matches(scope)
                        || view.profile_panel.write_epoch != op_epoch
                    {
                        return;
                    }
                    match res {
                        Ok(out) => {
                            view.profile_panel.pm_composer_open = false;
                            view.pm_title_input
                                .update(cx, |s, cx| s.set_value("", window, cx));
                            view.pm_body_input
                                .update(cx, |s, cx| s.set_value("", window, cx));
                            view.show_notice("站内私信已发送成功", cx);
                            if let Some(tid) = out.topic_id {
                                view.select_topic(tid, Some(1), cx);
                            } else if view.profile_panel.active_tab == ProfileTab::PrivateMessages
                                && view.profile_panel.pm_sent_mode
                            {
                                view.load_profile_tab_data(cx);
                            }
                        }
                        Err(err) => view.handle_discourse_error(&err, cx),
                    }
                    cx.notify();
                });
            });
        })
        .detach();
    }

    // --- 设置中心、本地持久化与多账号切换 ---

    pub(crate) fn open_settings_panel(&mut self, cx: &mut Context<Self>) {
        self.close_floating_overlays_only();
        self.cancel_pending_topic_navigation(true);
        if !self.switch_workspace_tab_inner(WorkspaceTabKind::Settings, None, cx) {
            return;
        }
        self.recent_logs_preview = read_recent_log_lines(60);
        cx.notify();
    }

    pub(crate) fn persist_settings_async(&self) {
        let snapshot = self.app_settings.clone();
        self.tokio_rt.spawn_blocking(move || {
            if let Err(err) = save_settings(&snapshot) {
                warn!("保存偏好设置失败: {err:#}");
            }
        });
    }

    pub(crate) fn persist_local_state_async(&self) {
        let site = self.active_site;
        let snapshot = self.local_state.clone();
        self.tokio_rt.spawn_blocking(move || {
            if let Err(err) = save_local_state_for_site(site, &snapshot) {
                warn!("保存本地状态失败: {err:#}");
            }
        });
    }

    pub(crate) fn update_font_preset(&mut self, preset: FontPreset, cx: &mut Context<Self>) {
        self.app_settings.font_preset = preset;
        self.apply_and_persist_appearance(cx);
        self.show_notice(format!("已切换预设字体为：{}", preset.display_name()), cx);
    }

    pub(crate) fn update_font_scale(&mut self, scale: u16, cx: &mut Context<Self>) {
        self.app_settings.font_scale_percent = scale.clamp(80, 150);
        self.apply_and_persist_appearance(cx);
        cx.notify();
    }

    pub(crate) fn update_body_font_scale(&mut self, scale: u16, cx: &mut Context<Self>) {
        self.app_settings.body_font_scale_percent = scale.clamp(80, 150);
        self.persist_settings_async();
        cx.notify();
    }

    fn apply_and_persist_appearance(&self, cx: &mut Context<Self>) {
        apply_appearance_settings(
            self.app_settings.theme_skin,
            self.app_settings.mojian_accent,
            self.dark_mode,
            self.app_settings.pure_black_dark,
            self.app_settings.font_preset,
            &self.app_settings.custom_font_family,
            self.app_settings.font_scale_percent,
            cx,
        );
        self.persist_settings_async();
    }

    pub(crate) fn set_theme_skin(&mut self, skin: ThemeSkin, cx: &mut Context<Self>) {
        self.app_settings.theme_skin = skin;
        self.apply_and_persist_appearance(cx);
        self.show_notice(format!("界面皮肤已切换为：{}", skin.display_name()), cx);
        cx.notify();
    }

    pub(crate) fn set_mojian_accent(&mut self, accent: MojianAccent, cx: &mut Context<Self>) {
        self.app_settings.mojian_accent = accent;
        if matches!(self.app_settings.theme_skin, ThemeSkin::Mojian) {
            self.apply_and_persist_appearance(cx);
        } else {
            self.persist_settings_async();
        }
        self.show_notice(format!("墨笺强调色已切换为：{}", accent.display_name()), cx);
        cx.notify();
    }

    pub(crate) fn set_ai_provider(
        &mut self,
        provider: AiProviderKind,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.app_settings.ai_assistant.provider = provider;
        self.app_settings.ai_assistant.base_url = provider.default_base_url().to_string();
        self.app_settings.ai_assistant.model = provider.default_model().to_string();
        let base_url = self.app_settings.ai_assistant.base_url.clone();
        let model = self.app_settings.ai_assistant.model.clone();
        self.settings_ai_base_url_input
            .update(cx, |s, cx| s.set_value(base_url, window, cx));
        self.settings_ai_model_input
            .update(cx, |s, cx| s.set_value(model, window, cx));
        self.ai_test_status = None;
        self.persist_settings_async();
        self.show_notice(format!("AI 接口协议已切换为：{}", provider.display_name()), cx);
        cx.notify();
    }

    pub(crate) fn save_ai_settings_from_inputs(&mut self, cx: &mut Context<Self>) {
        let base_url = self.settings_ai_base_url_input.read(cx).value().trim().to_string();
        let model = self.settings_ai_model_input.read(cx).value().trim().to_string();
        let sys_prompt = self
            .settings_ai_system_prompt_input
            .read(cx)
            .value()
            .trim()
            .to_string();

        self.app_settings.ai_assistant.base_url = if base_url.is_empty() {
            self.app_settings
                .ai_assistant
                .provider
                .default_base_url()
                .to_string()
        } else {
            base_url
        };
        self.app_settings.ai_assistant.model = if model.is_empty() {
            self.app_settings
                .ai_assistant
                .provider
                .default_model()
                .to_string()
        } else {
            model
        };
        if !sys_prompt.is_empty() {
            self.app_settings.ai_assistant.system_prompt = sys_prompt;
        }
        self.ai_test_status = None;
        self.persist_settings_async();
        self.show_notice("已保存 AI 模型与提示词设置", cx);
        cx.notify();
    }

    pub(crate) fn save_ai_api_key_from_input(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let raw = self.settings_ai_api_key_input.read(cx).value().trim().to_string();
        if raw.is_empty() {
            self.show_notice("请先输入要保存的新 API 密钥", cx);
            return;
        }
        let key_to_save = raw.clone();
        let tokio_rt = self.tokio_rt.clone();
        self.settings_ai_api_key_input
            .update(cx, |s, cx| s.set_value("", window, cx));

        cx.spawn(async move |this, cx| {
            let res = spawn_blocking_io(&tokio_rt, move || {
                save_named_secret("ai:api_key", &key_to_save)
            })
            .await;
            let _ = this.update(cx, |view, cx| {
                match res {
                    Ok(Ok(())) => {
                        view.ai_api_key_cached = raw;
                        view.ai_api_key_saved = true;
                        view.ai_test_status = None;
                        view.show_notice("API 密钥已加密存入 Windows 凭据管理器", cx);
                    }
                    Ok(Err(err)) | Err(err) => {
                        view.show_error(format!("保存 API 密钥失败: {err:#}"), false, cx);
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(crate) fn clear_ai_api_key(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.settings_ai_api_key_input
            .update(cx, |s, cx| s.set_value("", window, cx));
        let tokio_rt = self.tokio_rt.clone();
        cx.spawn(async move |this, cx| {
            let res = spawn_blocking_io(&tokio_rt, || delete_named_secret("ai:api_key")).await;
            let _ = this.update(cx, |view, cx| {
                match res {
                    Ok(Ok(())) => {
                        view.ai_api_key_cached.clear();
                        view.ai_api_key_saved = false;
                        view.ai_test_status = None;
                        view.show_notice("已清除 Windows 凭据管理器中的 AI 密钥", cx);
                    }
                    Ok(Err(err)) | Err(err) => {
                        view.show_error(format!("清除 API 密钥失败: {err:#}"), false, cx);
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(crate) fn test_ai_connection(&mut self, cx: &mut Context<Self>) {
        if self.ai_test_in_flight {
            return;
        }
        self.save_ai_settings_from_inputs(cx);
        let cfg = &self.app_settings.ai_assistant;
        let key = self.ai_api_key_cached.trim().to_string();
        let base_lower = cfg.base_url.to_ascii_lowercase();
        if key.is_empty()
            && !(base_lower.contains("://127.0.0.1") || base_lower.contains("://localhost"))
        {
            self.ai_test_status = Some((false, "请先保存 API 密钥再测试远端服务".to_string()));
            cx.notify();
            return;
        }
        let req = AiCompletionRequest {
            provider: cfg.provider,
            base_url: cfg.base_url.clone(),
            api_key: key,
            model: cfg.model.clone(),
            system_prompt: "请简短回答".to_string(),
            temperature_x100: 20,
            max_tokens: 64,
            messages: vec![AiChatMessage {
                role: "user".to_string(),
                content: "请回复：连接正常".to_string(),
            }],
        };

        self.ai_test_in_flight = true;
        self.ai_test_status = Some((true, "正在发送连通性验证请求...".to_string()));
        cx.notify();

        let client = self.client.clone();
        let tokio_rt = self.tokio_rt.clone();
        cx.spawn(async move |this, cx| {
            let res = spawn_tokio(&tokio_rt, async move { client.call_ai_completion(&req).await })
                .await
                .unwrap_or_else(|e| Err(DiscourseError::Network(e.to_string())));
            let _ = this.update(cx, |view, cx| {
                view.ai_test_in_flight = false;
                match res {
                    Ok(reply) => {
                        let preview: String = reply.trim().chars().take(48).collect();
                        view.ai_test_status = Some((true, format!("连接成功：{preview}")));
                        view.show_notice("AI 模型连通性测试通过", cx);
                    }
                    Err(err) => {
                        view.ai_test_status = Some((false, format!("测试失败：{err}")));
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(crate) fn toggle_update_check_on_startup(&mut self, cx: &mut Context<Self>) {
        self.app_settings.update_check_on_startup = !self.app_settings.update_check_on_startup;
        self.persist_settings_async();
        cx.notify();
    }

    pub(crate) fn save_updater_inputs(&mut self, cx: &mut Context<Self>) {
        let repo = self.settings_update_repo_input.read(cx).value().trim().to_string();
        let mirror = self.settings_update_mirror_input.read(cx).value().trim().to_string();
        if !repo.is_empty() {
            self.app_settings.update_repo = repo;
        }
        self.app_settings.update_mirror_prefix = mirror;
        self.persist_settings_async();
        self.show_notice("已保存更新仓库与镜像加速配置", cx);
        cx.notify();
    }

    fn on_eco_cdk_project_input_event(
        &mut self,
        _state: &Entity<InputState>,
        event: &InputEvent,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if matches!(event, InputEvent::PressEnter { .. }) {
            self.lookup_cdk_project(cx);
        }
    }

    fn on_eco_store_search_input_event(
        &mut self,
        _state: &Entity<InputState>,
        event: &InputEvent,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if matches!(event, InputEvent::PressEnter { .. }) {
            self.refresh_ld_store(true, cx);
        }
    }

    pub(crate) fn set_theme_mode(
        &mut self,
        mode: ThemeModePreference,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        self.app_settings.theme_mode = Some(mode);
        let effective_dark = Self::resolve_effective_dark(&self.app_settings, window.appearance());
        self.dark_mode = effective_dark;
        if !matches!(mode, ThemeModePreference::System) {
            self.app_settings.dark_mode = effective_dark;
        }
        self.apply_and_persist_appearance(cx);
        self.show_notice(format!("主题模式已切换为：{}", mode.display_name()), cx);
        cx.notify();
    }

    pub(crate) fn toggle_pure_black_dark(&mut self, cx: &mut Context<Self>) {
        self.app_settings.pure_black_dark = !self.app_settings.pure_black_dark;
        self.apply_and_persist_appearance(cx);
        cx.notify();
    }

    fn toggle_bool_setting(
        &mut self,
        cx: &mut Context<Self>,
        selector: impl FnOnce(&mut AppSettings) -> &mut bool,
    ) {
        let flag = selector(&mut self.app_settings);
        *flag = !*flag;
        self.persist_settings_async();
        cx.notify();
    }

    pub(crate) fn set_card_title_font_size(&mut self, size_px: u8, cx: &mut Context<Self>) {
        self.app_settings.card_title_font_size = size_px.clamp(13, 18);
        self.persist_settings_async();
        cx.notify();
    }

    pub(crate) fn toggle_show_topic_author_name(&mut self, cx: &mut Context<Self>) {
        self.toggle_bool_setting(cx, |s| &mut s.show_topic_author_name);
    }

    pub(crate) fn toggle_show_topic_created_time(&mut self, cx: &mut Context<Self>) {
        self.toggle_bool_setting(cx, |s| &mut s.show_topic_created_time);
    }

    pub(crate) fn toggle_show_topic_stats_replies(&mut self, cx: &mut Context<Self>) {
        self.toggle_bool_setting(cx, |s| &mut s.show_topic_stats_replies);
    }

    pub(crate) fn toggle_show_topic_stats_likes(&mut self, cx: &mut Context<Self>) {
        self.toggle_bool_setting(cx, |s| &mut s.show_topic_stats_likes);
    }

    pub(crate) fn toggle_show_topic_stats_views(&mut self, cx: &mut Context<Self>) {
        self.toggle_bool_setting(cx, |s| &mut s.show_topic_stats_views);
    }

    pub(crate) fn toggle_show_topic_excerpt(&mut self, cx: &mut Context<Self>) {
        self.toggle_bool_setting(cx, |s| &mut s.show_topic_excerpt);
    }

    pub(crate) fn reset_topic_card_style(&mut self, cx: &mut Context<Self>) {
        let def = AppSettings::default();
        self.app_settings.compact_card_density = def.compact_card_density;
        self.app_settings.card_title_font_size = def.card_title_font_size;
        self.app_settings.show_topic_avatar = def.show_topic_avatar;
        self.app_settings.show_topic_author_name = def.show_topic_author_name;
        self.app_settings.show_topic_created_time = def.show_topic_created_time;
        self.app_settings.show_topic_category = def.show_topic_category;
        self.app_settings.show_topic_tags = def.show_topic_tags;
        self.app_settings.show_topic_stats_replies = def.show_topic_stats_replies;
        self.app_settings.show_topic_stats_likes = def.show_topic_stats_likes;
        self.app_settings.show_topic_stats_views = def.show_topic_stats_views;
        self.app_settings.show_topic_excerpt = def.show_topic_excerpt;
        self.persist_settings_async();
        self.show_notice("已恢复话题卡片默认显示样式", cx);
    }

    pub(crate) fn toggle_display_pangu_spacing(&mut self, cx: &mut Context<Self>) {
        self.toggle_bool_setting(cx, |s| &mut s.display_pangu_spacing);
    }

    pub(crate) fn toggle_open_external_links_in_webview(&mut self, cx: &mut Context<Self>) {
        self.toggle_bool_setting(cx, |s| &mut s.open_external_links_in_webview);
    }

    pub(crate) fn toggle_auto_fetch_topic_updates(&mut self, cx: &mut Context<Self>) {
        self.toggle_bool_setting(cx, |s| &mut s.auto_fetch_topic_updates);
    }

    pub(crate) fn toggle_show_filtered_notice(&mut self, cx: &mut Context<Self>) {
        self.toggle_bool_setting(cx, |s| &mut s.show_filtered_notice);
    }

    pub(crate) fn toggle_clipboard_link_detection(&mut self, cx: &mut Context<Self>) {
        self.toggle_bool_setting(cx, |s| &mut s.clipboard_link_detection);
    }

    pub(crate) fn toggle_clear_cache_on_exit(&mut self, cx: &mut Context<Self>) {
        self.toggle_bool_setting(cx, |s| &mut s.clear_cache_on_exit);
    }

    pub(crate) fn toggle_auto_cf_verify(&mut self, cx: &mut Context<Self>) {
        self.toggle_bool_setting(cx, |s| &mut s.auto_cf_verify);
    }

    pub(crate) fn toggle_composer_auto_save_draft(&mut self, cx: &mut Context<Self>) {
        self.toggle_bool_setting(cx, |s| &mut s.composer_auto_save_draft);
        let enabled = self.app_settings.composer_auto_save_draft;
        self.composer_draft_gen = self.composer_draft_gen.wrapping_add(1);
        if let Some(comp) = self.composer.as_mut() {
            comp.draft_status = Some(if enabled {
                "已开启保守云端草稿（停顿 8 秒且满 15 秒间隔自动保存）".to_string()
            } else {
                "已关闭自动保存云端草稿".to_string()
            });
            cx.notify();
        }
    }

    pub(crate) fn set_network_rate_limit(
        &mut self,
        max_concurrent: u32,
        max_per_window: u32,
        window_seconds: u32,
        cx: &mut Context<Self>,
    ) {
        let cfg = RateLimitConfig {
            max_concurrent,
            max_per_window,
            window_seconds,
        }
        .normalized();
        if self.app_settings.network_max_concurrent == cfg.max_concurrent
            && self.app_settings.network_max_per_window == cfg.max_per_window
            && self.app_settings.network_window_seconds == cfg.window_seconds
        {
            return;
        }
        self.app_settings.network_max_concurrent = cfg.max_concurrent;
        self.app_settings.network_max_per_window = cfg.max_per_window;
        self.app_settings.network_window_seconds = cfg.window_seconds;
        self.client.set_rate_limit(cfg);
        self.persist_settings_async();
        cx.notify();
    }

    pub(crate) fn toggle_rate_limit_advanced(&mut self, open: Option<bool>, cx: &mut Context<Self>) {
        self.rate_limit_advanced_open = open.unwrap_or(!self.rate_limit_advanced_open);
        cx.notify();
    }

    pub(crate) fn refresh_recent_logs_preview(&mut self, cx: &mut Context<Self>) {
        self.recent_logs_preview = read_recent_log_lines(60);
        cx.notify();
    }

    fn spawn_open_external_url(
        &self,
        target_url: String,
        err_prefix: &'static str,
        cx: &mut Context<Self>,
    ) {
        let tokio_rt = self.tokio_rt.clone();
        cx.spawn(async move |this, cx| {
            let url_clone = target_url.clone();
            let res = spawn_blocking_io(&tokio_rt, move || open_external_url(&url_clone)).await;
            let err_msg = match res {
                Ok(Ok(())) => return,
                Ok(Err(err)) | Err(err) => format!("{err:#}"),
            };
            let _ = this.update(cx, |view, cx| {
                view.show_error(format!("{err_prefix}（{target_url}）: {err_msg}"), false, cx);
            });
        })
        .detach();
    }

    fn spawn_open_local_directory(
        &self,
        dir: std::path::PathBuf,
        err_prefix: &'static str,
        cx: &mut Context<Self>,
    ) {
        let tokio_rt = self.tokio_rt.clone();
        cx.spawn(async move |this, cx| {
            let res = spawn_blocking_io(&tokio_rt, move || {
                std::fs::create_dir_all(&dir)?;
                open_local_directory(&dir)
            })
            .await;
            let err_msg = match res {
                Ok(Ok(())) => return,
                Ok(Err(err)) | Err(err) => format!("{err:#}"),
            };
            let _ = this.update(cx, |view, cx| {
                view.show_error(format!("{err_prefix}: {err_msg}"), false, cx);
            });
        })
        .detach();
    }

    pub(crate) fn open_logs_folder(&mut self, cx: &mut Context<Self>) {
        self.spawn_open_local_directory(logs_dir(), "打开日志目录失败", cx);
    }

    pub(crate) fn open_data_folder(&mut self, cx: &mut Context<Self>) {
        self.spawn_open_local_directory(app_data_dir(), "打开本地数据目录失败", cx);
    }

    /// 统一打开外部链接：支持按用户设置分流到内置 WebView2 浏览器或系统默认浏览器（全程脱离 UI 主线程调用 `ShellExecuteW`）。
    pub(crate) fn open_external_link(
        &mut self,
        raw_url: &str,
        title: impl Into<String>,
        cx: &mut Context<Self>,
    ) {
        let trimmed = raw_url.trim();
        let lower = trimmed.to_ascii_lowercase();
        if !(lower.starts_with("https://") || lower.starts_with("http://")) {
            self.spawn_open_external_url(trimmed.to_string(), "打开链接失败", cx);
            return;
        }
        if !self.app_settings.open_external_links_in_webview {
            self.spawn_open_external_url(trimmed.to_string(), "打开外部浏览器失败", cx);
            return;
        }

        let target_url = trimmed.to_string();
        let window_title = title.into();
        let proxy_url = self.app_settings.active_proxy_url().map(str::to_string);
        let site = self.active_site;
        let initial_cookies = self.client.export_cookies_for_webview();
        let tokio_rt = self.tokio_rt.clone();
        cx.spawn(async move |this, cx| {
            let url_clone = target_url.clone();
            let res = spawn_blocking_io(&tokio_rt, move || {
                let dir = webview2_user_data_dir_for_site(site);
                let cancel = Arc::new(AtomicBool::new(false));
                run_webview_auth_with_cookies(
                    site.base_url(),
                    AuthMode::WebBrowser {
                        url: url_clone,
                        title: window_title,
                    },
                    &dir,
                    proxy_url.as_deref(),
                    &initial_cookies,
                    cancel,
                )
            })
            .await;

            let failed = match res {
                Ok(Ok(_)) => None,
                Ok(Err(err)) => Some(format!("{err:#}")),
                Err(err) => Some(format!("{err:#}")),
            };
            if let Some(err_msg) = failed {
                warn!(url = %target_url, error = %err_msg, "内置 WebView2 浏览失败，回退至系统浏览器");
                let url_fallback = target_url.clone();
                let ext_res =
                    spawn_blocking_io(&tokio_rt, move || open_external_url(&url_fallback)).await;
                if let Ok(Err(ext_err)) | Err(ext_err) = ext_res {
                    let _ = this.update(cx, |view, cx| {
                        view.show_error(
                            format!("打开链接失败（{target_url}）: {ext_err:#}"),
                            false,
                            cx,
                        );
                    });
                }
            }
        })
        .detach();
    }

    pub(crate) fn set_settings_category(
        &mut self,
        category: SettingsCategory,
        cx: &mut Context<Self>,
    ) {
        if self.settings_category != category {
            self.settings_category = category;
            self.recording_shortcut = None;
            if matches!(category, SettingsCategory::NetworkProxy) {
                self.recent_logs_preview = read_recent_log_lines(60);
            }
            cx.notify();
        }
    }

    fn on_settings_search_input_event(
        &mut self,
        _state: &Entity<InputState>,
        event: &InputEvent,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if matches!(event, InputEvent::Change) {
            cx.notify();
        }
    }

    fn sync_settings_inputs(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let custom_font = self.app_settings.custom_font_family.clone();
        let proxy_url = self.app_settings.proxy_url.clone();
        let ai_base_url = self.app_settings.ai_assistant.base_url.clone();
        let ai_model = self.app_settings.ai_assistant.model.clone();
        let ai_sys_prompt = self.app_settings.ai_assistant.system_prompt.clone();
        let update_repo = self.app_settings.update_repo.clone();
        let update_mirror = self.app_settings.update_mirror_prefix.clone();
        self.settings_custom_font_input
            .update(cx, |s, cx| s.set_value(custom_font, window, cx));
        self.settings_proxy_input
            .update(cx, |s, cx| s.set_value(proxy_url, window, cx));
        self.settings_ai_base_url_input
            .update(cx, |s, cx| s.set_value(ai_base_url, window, cx));
        self.settings_ai_model_input
            .update(cx, |s, cx| s.set_value(ai_model, window, cx));
        self.settings_ai_system_prompt_input
            .update(cx, |s, cx| s.set_value(ai_sys_prompt, window, cx));
        self.settings_update_repo_input
            .update(cx, |s, cx| s.set_value(update_repo, window, cx));
        self.settings_update_mirror_input
            .update(cx, |s, cx| s.set_value(update_mirror, window, cx));
    }

    pub(crate) fn apply_custom_font_from_input(&mut self, cx: &mut Context<Self>) {
        let custom = self
            .settings_custom_font_input
            .read(cx)
            .value()
            .trim()
            .to_string();
        self.app_settings.custom_font_family = custom.clone();
        self.apply_and_persist_appearance(cx);
        if custom.is_empty() {
            self.show_notice("已恢复使用预设字体", cx);
        } else {
            self.show_notice(format!("已应用自定义字体：{custom}"), cx);
        }
    }

    pub(crate) fn clear_custom_font(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.app_settings.custom_font_family.clear();
        self.settings_custom_font_input
            .update(cx, |s, cx| s.set_value("", window, cx));
        self.apply_and_persist_appearance(cx);
        self.show_notice("已清除自定义字体，恢复预设选择", cx);
    }

    pub(crate) fn toggle_compact_card_density(&mut self, cx: &mut Context<Self>) {
        self.app_settings.compact_card_density = !self.app_settings.compact_card_density;
        self.persist_settings_async();
        cx.notify();
    }

    pub(crate) fn toggle_show_topic_avatar(&mut self, cx: &mut Context<Self>) {
        self.app_settings.show_topic_avatar = !self.app_settings.show_topic_avatar;
        self.persist_settings_async();
        cx.notify();
    }

    pub(crate) fn toggle_show_topic_category(&mut self, cx: &mut Context<Self>) {
        self.app_settings.show_topic_category = !self.app_settings.show_topic_category;
        self.persist_settings_async();
        cx.notify();
    }

    pub(crate) fn toggle_show_topic_tags(&mut self, cx: &mut Context<Self>) {
        self.app_settings.show_topic_tags = !self.app_settings.show_topic_tags;
        self.persist_settings_async();
        cx.notify();
    }

    pub(crate) fn toggle_auto_jump_last_read(&mut self, cx: &mut Context<Self>) {
        self.app_settings.auto_jump_last_read = !self.app_settings.auto_jump_last_read;
        self.persist_settings_async();
        cx.notify();
    }

    pub(crate) fn toggle_docked_composer(&mut self, cx: &mut Context<Self>) {
        self.app_settings.docked_composer = !self.app_settings.docked_composer;
        self.composer_minimized = false;
        self.persist_settings_async();
        cx.notify();
    }

    pub(crate) fn toggle_anonymous_share_links(&mut self, cx: &mut Context<Self>) {
        self.app_settings.anonymous_share_links = !self.app_settings.anonymous_share_links;
        self.persist_settings_async();
        cx.notify();
    }

    pub(crate) fn toggle_auto_report_read_timings(&mut self, cx: &mut Context<Self>) {
        self.app_settings.auto_report_read_timings = !self.app_settings.auto_report_read_timings;
        self.persist_settings_async();
        cx.notify();
    }

    pub(crate) fn toggle_auto_load_on_startup(&mut self, cx: &mut Context<Self>) {
        self.app_settings.auto_load_on_startup = !self.app_settings.auto_load_on_startup;
        self.persist_settings_async();
        cx.notify();
    }

    pub(crate) fn toggle_remember_tabs_pref(&mut self, cx: &mut Context<Self>) {
        self.app_settings.remember_tabs = !self.app_settings.remember_tabs;
        self.persist_settings_async();
        cx.notify();
    }

    pub(crate) fn toggle_windows_toast_enabled(&mut self, cx: &mut Context<Self>) {
        self.app_settings.windows_toast_enabled = !self.app_settings.windows_toast_enabled;
        self.persist_settings_async();
        cx.notify();
    }

    pub(crate) fn toggle_windows_toast_notifications(&mut self, cx: &mut Context<Self>) {
        self.app_settings.windows_toast_for_notifications =
            !self.app_settings.windows_toast_for_notifications;
        self.persist_settings_async();
        cx.notify();
    }

    pub(crate) fn toggle_windows_toast_chat(&mut self, cx: &mut Context<Self>) {
        self.app_settings.windows_toast_for_chat = !self.app_settings.windows_toast_for_chat;
        self.persist_settings_async();
        cx.notify();
    }

    pub(crate) fn send_test_windows_toast(&mut self, cx: &mut Context<Self>) {
        let tokio_rt = self.tokio_rt.clone();
        cx.spawn(async move |this, cx| {
            let res = spawn_blocking_io(&tokio_rt, || {
                linuxdo_core::notifications::show_windows_toast(
                    "Linux.do Desktop 测试通知",
                    "Windows 原生桌面系统弹窗已成功接入并正常工作。",
                )
            })
            .await;
            let _ = this.update(cx, |view, cx| match res {
                Ok(Ok(())) => view.show_notice("已成功发送 Windows 原生测试弹窗", cx),
                Ok(Err(err)) | Err(err) => {
                    view.show_error(format!("触发 Windows 系统弹窗失败: {err:#}"), false, cx);
                }
            });
        })
        .detach();
    }

    pub(crate) fn add_blocked_keyword(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let kw = self
            .settings_blocked_keyword_input
            .read(cx)
            .value()
            .trim()
            .to_string();
        if kw.is_empty() {
            return;
        }
        if !self
            .app_settings
            .blocked_keywords
            .iter()
            .any(|k| k.eq_ignore_ascii_case(&kw))
        {
            self.app_settings.blocked_keywords.push(kw.clone());
            self.persist_settings_async();
            self.refresh_topic_filter_view(cx);
        }
        self.settings_blocked_keyword_input
            .update(cx, |s, cx| s.set_value("", window, cx));
        self.show_notice(format!("已添加屏蔽词：{kw}"), cx);
    }

    pub(crate) fn remove_blocked_keyword(&mut self, index: usize, cx: &mut Context<Self>) {
        if index < self.app_settings.blocked_keywords.len() {
            let removed = self.app_settings.blocked_keywords.remove(index);
            self.persist_settings_async();
            self.refresh_topic_filter_view(cx);
            self.show_notice(format!("已移除屏蔽词：{removed}"), cx);
        }
    }

    pub(crate) fn add_blocked_username(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let uname = self
            .settings_blocked_user_input
            .read(cx)
            .value()
            .trim()
            .trim_start_matches('@')
            .to_string();
        if uname.is_empty() {
            return;
        }
        if !self
            .app_settings
            .blocked_usernames
            .iter()
            .any(|u| u.eq_ignore_ascii_case(&uname))
        {
            self.app_settings.blocked_usernames.push(uname.clone());
            self.persist_settings_async();
            self.refresh_topic_filter_view(cx);
        }
        self.settings_blocked_user_input
            .update(cx, |s, cx| s.set_value("", window, cx));
        self.show_notice(format!("已屏蔽用户：@{uname}"), cx);
    }

    pub(crate) fn remove_blocked_username(&mut self, index: usize, cx: &mut Context<Self>) {
        if index < self.app_settings.blocked_usernames.len() {
            let removed = self.app_settings.blocked_usernames.remove(index);
            self.persist_settings_async();
            self.refresh_topic_filter_view(cx);
            self.show_notice(format!("已取消屏蔽用户：@{removed}"), cx);
        }
    }

    fn refresh_topic_filter_view(&mut self, cx: &mut Context<Self>) {
        self.recompute_filtered_indices();
        self.topic_list_state
            .reset_with_uniform_height(self.filtered_indices.len(), TOPIC_ROW_HEIGHT_HINT);
        cx.notify();
    }

    pub(crate) fn toggle_proxy_enabled(&mut self, cx: &mut Context<Self>) {
        self.app_settings.proxy_enabled = !self.app_settings.proxy_enabled;
        let url_opt = self.app_settings.active_proxy_url().map(str::to_string);
        match self.client.set_proxy(url_opt.as_deref()) {
            Ok(()) => {
                self.persist_settings_async();
                if self.app_settings.proxy_enabled {
                    self.show_notice("已开启自定义网络代理", cx);
                } else {
                    self.show_notice("已关闭自定义代理，恢复系统直连", cx);
                }
            }
            Err(err) => {
                self.app_settings.proxy_enabled = false;
                self.show_error(format!("切换代理配置失败: {err}"), false, cx);
            }
        }
    }

    pub(crate) fn apply_proxy_from_input(&mut self, cx: &mut Context<Self>) {
        let raw = self
            .settings_proxy_input
            .read(cx)
            .value()
            .trim()
            .to_string();
        if raw.is_empty() {
            self.app_settings.proxy_url.clear();
            self.app_settings.proxy_enabled = false;
            let _ = self.client.set_proxy(None);
            self.persist_settings_async();
            self.show_notice("代理地址已清空并切回系统直连", cx);
            return;
        }
        match self.client.set_proxy(Some(&raw)) {
            Ok(()) => {
                self.app_settings.proxy_url = raw.clone();
                self.app_settings.proxy_enabled = true;
                self.persist_settings_async();
                self.show_notice(format!("已应用代理并持久化：{raw}"), cx);
            }
            Err(err) => {
                self.show_error(format!("代理地址格式或协议有误: {err}"), false, cx);
            }
        }
    }

    pub(crate) fn begin_shortcut_recording(
        &mut self,
        action: ShortcutAction,
        cx: &mut Context<Self>,
    ) {
        self.recording_shortcut = Some(action);
        self.show_notice(
            format!("请直接按下「{}」的新按键组合（按 Esc 取消）", action.label()),
            cx,
        );
    }

    fn assign_shortcut_combo(
        &mut self,
        action: ShortcutAction,
        combo: String,
        cx: &mut Context<Self>,
    ) {
        match action {
            ShortcutAction::Search => self.app_settings.shortcut_search = combo,
            ShortcutAction::Refresh => self.app_settings.shortcut_refresh = combo,
            ShortcutAction::NewTopic => self.app_settings.shortcut_new_topic = combo,
            ShortcutAction::Reply => self.app_settings.shortcut_reply = combo,
            ShortcutAction::NextTopic => self.app_settings.shortcut_next_topic = combo,
            ShortcutAction::PrevTopic => self.app_settings.shortcut_prev_topic = combo,
            ShortcutAction::CloseTab => self.app_settings.shortcut_close_tab = combo,
            ShortcutAction::OpenSettings => self.app_settings.shortcut_open_settings = combo,
            ShortcutAction::ToggleRail => self.app_settings.shortcut_toggle_rail = combo,
            ShortcutAction::PinTab => self.app_settings.shortcut_pin_tab = combo,
            ShortcutAction::ScrollTop => self.app_settings.shortcut_scroll_top = combo,
            ShortcutAction::ScrollBottom => self.app_settings.shortcut_scroll_bottom = combo,
            ShortcutAction::LikeTopic => self.app_settings.shortcut_like_topic = combo,
            ShortcutAction::BookmarkTopic => self.app_settings.shortcut_bookmark_topic = combo,
            ShortcutAction::ToggleTheme => self.app_settings.shortcut_toggle_theme = combo,
        }
        self.persist_settings_async();
        cx.notify();
    }

    pub(crate) fn reset_all_shortcuts(&mut self, cx: &mut Context<Self>) {
        let def = AppSettings::default();
        self.app_settings.shortcut_search = def.shortcut_search;
        self.app_settings.shortcut_refresh = def.shortcut_refresh;
        self.app_settings.shortcut_new_topic = def.shortcut_new_topic;
        self.app_settings.shortcut_reply = def.shortcut_reply;
        self.app_settings.shortcut_next_topic = def.shortcut_next_topic;
        self.app_settings.shortcut_prev_topic = def.shortcut_prev_topic;
        self.app_settings.shortcut_close_tab = def.shortcut_close_tab;
        self.app_settings.shortcut_open_settings = def.shortcut_open_settings;
        self.app_settings.shortcut_toggle_rail = def.shortcut_toggle_rail;
        self.app_settings.shortcut_pin_tab = def.shortcut_pin_tab;
        self.app_settings.shortcut_scroll_top = def.shortcut_scroll_top;
        self.app_settings.shortcut_scroll_bottom = def.shortcut_scroll_bottom;
        self.app_settings.shortcut_like_topic = def.shortcut_like_topic;
        self.app_settings.shortcut_bookmark_topic = def.shortcut_bookmark_topic;
        self.app_settings.shortcut_toggle_theme = def.shortcut_toggle_theme;
        self.recording_shortcut = None;
        self.persist_settings_async();
        self.show_notice("已恢复全部默认快捷键", cx);
    }

    pub(crate) fn export_settings_backup(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        match export_settings_backup_json(&self.app_settings) {
            Ok(json) => {
                cx.write_to_clipboard(ClipboardItem::new_string(json.clone()));
                self.settings_backup_input
                    .update(cx, |s, cx| s.set_value(json, window, cx));
                self.show_notice("已导出配置 JSON 备份并复制到剪贴板", cx);
            }
            Err(err) => {
                self.show_error(format!("导出设置备份失败: {err:#}"), false, cx);
            }
        }
    }

    pub(crate) fn import_settings_backup_from_input(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let raw = self.settings_backup_input.read(cx).value().to_string();
        if raw.trim().is_empty() {
            self.show_notice("请先粘贴配置 JSON 内容，或点击「从剪贴板导入」", cx);
            return;
        }
        self.apply_imported_settings_json(&raw, window, cx);
    }

    pub(crate) fn import_settings_backup_from_clipboard(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(item) = cx.read_from_clipboard() else {
            self.show_notice("剪贴板中未发现文本内容", cx);
            return;
        };
        let Some(raw) = item.text() else {
            self.show_notice("剪贴板中未发现有效的文本配置", cx);
            return;
        };
        self.settings_backup_input
            .update(cx, |s, cx| s.set_value(raw.clone(), window, cx));
        self.apply_imported_settings_json(&raw, window, cx);
    }

    fn apply_imported_settings_json(
        &mut self,
        raw: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match import_settings_backup_json(raw) {
            Ok(imported) => {
                let _ = self.client.set_proxy(imported.active_proxy_url());
                self.dark_mode = Self::resolve_effective_dark(&imported, window.appearance());
                self.reading_rail_visible = imported.show_reading_rail;
                self.app_settings = imported;
                self.sync_settings_inputs(window, cx);
                self.apply_and_persist_appearance(cx);
                self.refresh_topic_filter_view(cx);
                self.show_notice("已成功导入并应用配置备份", cx);
            }
            Err(err) => {
                self.show_error(format!("配置 JSON 解析失败，请检查格式: {err:#}"), false, cx);
            }
        }
    }

    pub(crate) fn toggle_minimize_to_tray_pref(&mut self, cx: &mut Context<Self>) {
        self.app_settings.minimize_to_tray = !self.app_settings.minimize_to_tray;
        self.sync_system_tray_state(cx);
        self.persist_settings_async();
        cx.notify();
    }

    pub(crate) fn sync_system_tray_state(&mut self, cx: &mut Context<Self>) {
        if !self.app_settings.minimize_to_tray {
            self.tray_handle = None;
            return;
        }
        if self.tray_handle.is_some() {
            return;
        }
        let (tx, mut rx) = mpsc::unbounded::<TrayCommand>();
        match start_system_tray("Linux.do Desktop", move |cmd| {
            let _ = tx.unbounded_send(cmd);
        }) {
            Ok(handle) => {
                self.tray_handle = Some(handle);
                let win_handle = self.window_handle;
                cx.spawn(async move |this, cx| {
                    while let Some(cmd) = rx.next().await {
                        let _ = cx.update_window(win_handle, |_, window, cx| {
                            let _ = this.update(cx, |view, cx| match cmd {
                                TrayCommand::ShowWindow => {
                                    if let Some(hwnd) =
                                        view.main_hwnd.or_else(find_current_process_main_window)
                                    {
                                        view.main_hwnd = Some(hwnd);
                                        show_and_restore_window_by_hwnd(hwnd);
                                    }
                                    window.activate_window();
                                    cx.notify();
                                }
                                TrayCommand::ToggleTheme => {
                                    view.toggle_theme(cx);
                                }
                                TrayCommand::Quit => {
                                    view.shutdown_primary_and_drain_deeplinks(cx);
                                    view.force_quit = true;
                                    view.tray_handle = None;
                                    cx.quit();
                                }
                            });
                        });
                    }
                })
                .detach();
            }
            Err(err) => {
                warn!("启动系统托盘图标失败: {err:#}");
            }
        }
    }

    pub(crate) fn refresh_media_cache_stats(&mut self, cx: &mut Context<Self>) {
        let cache = Arc::clone(&self.media_cache);
        let tokio_rt = self.tokio_rt.clone();
        cx.spawn(async move |this, cx| {
            if let Ok(stats) = spawn_blocking_io(&tokio_rt, move || cache.stats()).await {
                let _ = this.update(cx, |view, cx| {
                    view.media_stats_cache = stats;
                    cx.notify();
                });
            }
        })
        .detach();
    }

    pub(crate) fn update_media_cache_max_mb(&mut self, max_mb: u32, cx: &mut Context<Self>) {
        let clamped = max_mb.clamp(50, 2048);
        if self.app_settings.media_cache_max_mb == clamped {
            return;
        }
        self.app_settings.media_cache_max_mb = clamped;
        self.persist_settings_async();

        let cache = Arc::clone(&self.media_cache);
        let tokio_rt = self.tokio_rt.clone();
        let limit_bytes = u64::from(clamped) * 1024 * 1024;
        cx.spawn(async move |this, cx| {
            let stats_res = spawn_blocking_io(&tokio_rt, move || {
                cache.set_max_disk_bytes(limit_bytes);
                cache.stats()
            })
            .await;
            let _ = this.update(cx, |view, cx| {
                if let Ok(stats) = stats_res {
                    view.media_stats_cache = stats;
                }
                view.show_notice(format!("已将媒体磁盘缓存上限调整为 {clamped} MB"), cx);
                cx.notify();
            });
        })
        .detach();
    }

    pub(crate) fn clear_media_cache_now(&mut self, cx: &mut Context<Self>) {
        let cache = Arc::clone(&self.media_cache);
        let tokio_rt = self.tokio_rt.clone();
        cx.spawn(async move |this, cx| {
            let res = spawn_blocking_io(&tokio_rt, move || {
                cache.clear_all()?;
                Ok::<_, anyhow::Error>(cache.stats())
            })
            .await;
            let _ = this.update(cx, |view, cx| match res {
                Ok(Ok(stats)) => {
                    view.media_stats_cache = stats;
                    view.show_notice("已清空全部本地内存与磁盘媒体缓存", cx);
                }
                Ok(Err(err)) | Err(err) => {
                    view.show_error(format!("清空媒体缓存失败: {err:#}"), false, cx);
                }
            });
        })
        .detach();
    }

    pub(crate) fn clear_avatar_cache_now(&mut self, cx: &mut Context<Self>) {
        self.clear_media_cache_filtered(true, cx);
    }

    pub(crate) fn clear_post_image_cache_now(&mut self, cx: &mut Context<Self>) {
        self.clear_media_cache_filtered(false, cx);
    }

    fn clear_media_cache_filtered(&mut self, only_avatars: bool, cx: &mut Context<Self>) {
        let label = if only_avatars { "头像缓存" } else { "帖子图片缓存" };
        let cache = Arc::clone(&self.media_cache);
        let tokio_rt = self.tokio_rt.clone();
        cx.spawn(async move |this, cx| {
            let res = spawn_blocking_io(&tokio_rt, move || {
                let removed = cache.clear_by_url_predicate(|url| {
                    let is_av = is_avatar_media_url(url);
                    if only_avatars { is_av } else { !is_av }
                })?;
                Ok::<_, anyhow::Error>((removed, cache.stats()))
            })
            .await;
            let _ = this.update(cx, |view, cx| match res {
                Ok(Ok((removed, stats))) => {
                    view.media_stats_cache = stats;
                    view.show_notice(format!("已清理 {removed} 条{label}"), cx);
                }
                Ok(Err(err)) | Err(err) => {
                    view.show_error(format!("清理{label}失败: {err:#}"), false, cx);
                }
            });
        })
        .detach();
    }

    pub(crate) fn clear_webview_http_cache_now(&mut self, cx: &mut Context<Self>) {
        let site = self.active_site;
        let tokio_rt = self.tokio_rt.clone();
        cx.spawn(async move |this, cx| {
            let res = spawn_blocking_io(&tokio_rt, move || {
                clear_webview2_http_caches(&webview2_user_data_dir_for_site(site))
            })
            .await;
            let _ = this.update(cx, |view, cx| match res {
                Ok((removed_files, freed_bytes)) => {
                    let freed_mb = (freed_bytes as f64) / (1024.0 * 1024.0);
                    view.show_notice(
                        format!(
                            "已清理 WebView2 网页缓存（{removed_files} 个文件，释放 {freed_mb:.2} MB），登录 Cookie 已完整保留"
                        ),
                        cx,
                    );
                }
                Err(err) => {
                    view.show_error(format!("清理 WebView2 网页缓存失败: {err:#}"), false, cx);
                }
            });
        })
        .detach();
    }

    pub(crate) fn clear_local_history_now(&mut self, cx: &mut Context<Self>) {
        self.local_state.clear_history();
        self.persist_local_state_async();
        self.show_notice("已清空本地浏览历史记录", cx);
    }

    fn advance_auth_op_gen(&mut self) -> u64 {
        self.auth_op_gen = self.auth_op_gen.wrapping_add(1).max(1);
        self.auth_session_verify_gen = self.auth_session_verify_gen.wrapping_add(1).max(1);
        self.auth_op_gen
    }

    fn preempt_active_auth_operations(&mut self) -> u64 {
        let op_gen = self.advance_auth_op_gen();
        self.webview_op_gen = self.webview_op_gen.wrapping_add(1).max(1);
        self.cf_silent_op_gen = self.cf_silent_op_gen.wrapping_add(1).max(1);
        if let Some(flag) = self.cf_cancel_flag.take() {
            flag.store(true, Ordering::Relaxed);
        }
        self.auth_in_flight = false;
        self.client.set_cf_verifying(false);
        self.cf_verify_phase = CfVerifyPhase::Idle;
        self.cf_challenge_url = None;
        self.pending_manual_cf_after_cancel = None;
        self.oauth_waiting = false;
        self.pending_oauth_session = None;
        self.pending_deeplink_recheck_key = None;
        self.deeplink_verify_req_key = None;
        op_gen
    }

    fn refresh_same_user_pinned_write_clients(&mut self) {
        let site = self.active_site;
        let sgen = self.session_gen;
        let uid = self.current_user.as_ref().map(|u| u.id);
        let refreshed_client = self.client.pinned_write_client_for_current_session();
        for state in self.uncertain_submissions.values_mut() {
            if state.ctx.site == site
                && state.ctx.session_gen == sgen
                && state.ctx.author_user_id == uid
            {
                state.ctx.pinned_client = refreshed_client.clone();
            }
        }
    }

    fn resume_interrupted_auth_verification_after_candidate_failure(
        &mut self,
        site: ForumSite,
        cancel_deeplink_reason: Option<&str>,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.bootstrap_in_flight || !self.startup_credentials_loaded {
            if !self.bootstrap_in_flight {
                self.bootstrap(cx);
            }
            return false;
        }
        if !self.auth_verify_in_flight {
            return false;
        }
        if self.client.has_auth_token() {
            if self.current_user.is_some() {
                self.auth_verify_in_flight = false;
                self.deeplink_recheck_attempts = 0;
                self.pending_deeplink_recheck_key = None;
                self.drain_pending_deeplink_commands_for_site(site, cx);
            } else {
                self.auth_session_verify_gen = self.auth_session_verify_gen.wrapping_add(1).max(1);
                if !self.pending_deeplink_commands.is_empty() {
                    self.verify_pending_deeplink_session(site, self.auth_session_verify_gen, cx);
                }
            }
            return false;
        }
        self.auth_verify_in_flight = false;
        self.deeplink_recheck_attempts = 0;
        self.pending_deeplink_recheck_key = None;
        if let Some(reason) = cancel_deeplink_reason {
            self.fail_pending_deeplink_commands_on_cancel(reason, cx)
        } else {
            self.drain_pending_deeplink_commands_for_site(site, cx);
            false
        }
    }

    fn reset_composer_and_uncertain_for_auth_handoff(&mut self) {
        self.composer = None;
        self.composer_minimized = false;
        self.composer_resize_drag = None;
        self.active_composer_submission_id = None;
        self.uncertain_submissions.clear();
        self.selected_uncertain_key = None;
        self.in_flight_submit_targets.clear();
        self.in_flight_resend_backups.clear();
        self.pending_composer_upload_replacements.clear();
        self.reset_composer_draft_tracking();
    }

    fn should_resume_pending_cf_retry(&self, retry: &PendingTopicNavigationRetry) -> bool {
        retry.site == self.active_site
            && retry.identity == self.current_identity_key()
            && retry.nav_gen == self.nav_req_gen
            && retry.tabs_reset_gen == self.tabs_reset_gen
            && self.pending_deeplink_commands.is_empty()
            && !self.notifications_panel.open
    }

    fn enqueue_serialized_primary_session_save(
        &mut self,
        site: ForumSite,
        auth_op_gen: u64,
        auth_cookie_ver: u64,
        session: PersistedSession,
        clear_eco: bool,
        cx: &mut Context<Self>,
    ) {
        let cred_op = self.bump_cred_op_for_site(site);
        let cred_mutex = Arc::clone(&self.cred_persist_mutex);
        let latest_map = Arc::clone(&self.latest_cred_op_by_site);
        let tokio_rt = Arc::clone(&self.tokio_rt);
        cx.spawn(async move |this, cx| {
            let res = spawn_blocking_io(&tokio_rt, move || {
                let _io_lock = cred_mutex.lock();
                let still_latest = latest_map
                    .lock()
                    .ok()
                    .and_then(|m| m.get(&site).copied())
                    == Some(cred_op);
                if !still_latest {
                    return Ok(false);
                }
                if clear_eco {
                    let _ = delete_eco_cookies();
                }
                save_session_for_site(site, &session)?;
                Ok::<bool, anyhow::Error>(true)
            })
            .await;
            let _ = this.update(cx, |view, _| {
                if view.active_site != site
                    || view.auth_op_gen != auth_op_gen
                    || view.account_switch_in_flight
                {
                    return;
                }
                match res {
                    Ok(Ok(true)) => {
                        if auth_cookie_ver > view.last_persisted_auth_cookie_ver {
                            view.last_persisted_auth_cookie_ver = auth_cookie_ver;
                        }
                    }
                    Ok(Ok(false)) => {}
                    Ok(Err(err)) => {
                        warn!("串行写入主站会话失败: {err:#}");
                    }
                    Err(err) => {
                        warn!("串行写入主站会话后台任务异常: {err:#}");
                    }
                }
            });
        })
        .detach();
    }

    fn persist_current_account_slot(&mut self) {
        let Some(user) = self.current_user.as_ref() else {
            return;
        };
        let session = self.client.export_session(&Some(user.clone()));
        if !session.cookies.iter().any(|c| c.name == "_t") {
            return;
        }
        let site = self.active_site;
        let uname = user.username.clone();
        let slot = AccountProfileSlot {
            username: uname.clone(),
            name: user.name.clone(),
            avatar_url: resolve_avatar_url(&user.avatar_template, site.base_url(), 96),
        };
        self.local_state.upsert_account(slot);
        let state_snap = self.local_state.clone();
        self.tokio_rt.spawn_blocking(move || {
            if let Err(err) = save_account_session_for_site(site, &uname, &session) {
                warn!("写入多账号槽位失败: {err:#}");
            }
            if let Err(err) = save_local_state_for_site(site, &state_snap) {
                warn!("写入多账号索引失败: {err:#}");
            }
        });
    }

    pub(crate) fn switch_account(&mut self, username: String, cx: &mut Context<Self>) {
        if self.account_switch_in_flight {
            self.show_notice("正在切换账号中，请稍候...", cx);
            return;
        }
        self.account_switch_gen = self.account_switch_gen.wrapping_add(1);
        let acct_gen = self.account_switch_gen;
        let parked_cf_challenge_url = self.cf_challenge_url.clone();
        let op_gen = self.preempt_active_auth_operations();
        self.account_switch_in_flight = true;
        self.message_bus.set_paused_for_account_switch(true);
        self.chat_overlay.reset_transient_write_locks();
        self.profile_panel.reset_transient_write_locks();

        // 切号过渡期无损停放原账号编辑器与未决核对状态（绝不在核验新账号前销毁，失败即完整恢复）
        self.composer_draft_gen = self.composer_draft_gen.wrapping_add(1);
        let parked_draft_save_seq = self.in_flight_composer_draft_save_seq.take();
        let parked_pending_draft_resave = std::mem::take(&mut self.pending_draft_resave);
        self.composer_draft_in_flight = false;
        if self.parked_switch_state.is_none() {
            self.parked_switch_state = Some(ParkedSwitchComposerState {
                prev_identity: self.current_identity_key(),
                was_auth_verify_in_flight: self.auth_verify_in_flight,
                parked_cf_challenge_url,
                composer: self.composer.take(),
                composer_minimized: self.composer_minimized,
                active_composer_submission_id: self.active_composer_submission_id.take(),
                uncertain_submissions: std::mem::take(&mut self.uncertain_submissions),
                last_saved_draft_fingerprint: self.last_saved_draft_fingerprint.clone(),
                last_draft_saved_at: self.last_draft_saved_at,
                in_flight_submit_targets: std::mem::take(&mut self.in_flight_submit_targets),
                in_flight_resend_backups: std::mem::take(&mut self.in_flight_resend_backups),
                pending_upload_replacements: std::mem::take(
                    &mut self.pending_composer_upload_replacements,
                ),
                in_flight_draft_save_seq: parked_draft_save_seq,
                pending_draft_resave: parked_pending_draft_resave,
                stashed_mb_events: Vec::new(),
                settled_notices: Vec::new(),
            });
            self.composer_minimized = false;
            self.composer_resize_drag = None;
            self.selected_uncertain_key = None;
        } else {
            self.reset_composer_and_uncertain_for_auth_handoff();
        }
        self.pending_notif_fallback_gen = self.pending_notif_fallback_gen.wrapping_add(1);
        self.last_alert_toast_at = None;
        self.recent_alert_notif_ids.clear();
        self.recent_alert_targets.clear();

        self.show_persistent_notice(format!("正在切换至账号 @{username}..."), cx);
        let site = self.active_site;
        let switch_gen = self.site_switch_gen;
        let proxy_opt = self.app_settings.active_proxy_url().map(str::to_string);
        let rate_cfg = self.client.rate_limit_config();
        let tokio_rt = self.tokio_rt.clone();
        let target = username.clone();

        cx.spawn(async move |this, cx| {
            let load_res =
                spawn_blocking_io(&tokio_rt, move || load_account_session_for_site(site, &target))
                    .await;
            let loaded_opt = match load_res {
                Ok(Ok(opt)) => opt,
                Ok(Err(err)) | Err(err) => {
                    let _ = this.update(cx, |view, cx| {
                        if view.site_switch_gen != switch_gen
                            || view.active_site != site
                            || view.account_switch_gen != acct_gen
                            || view.auth_op_gen != op_gen
                        {
                            return;
                        }
                        view.restore_parked_switch_state_on_abort(cx);
                        view.clear_loading_toast();
                        view.show_error(format!("读取账号 @{username} 凭据失败: {err:#}"), false, cx);
                        view.drain_pending_deeplink_commands_for_site(site, cx);
                        cx.notify();
                    });
                    return;
                }
            };
            let Some(session) = loaded_opt else {
                let _ = this.update(cx, |view, cx| {
                    if view.site_switch_gen != switch_gen
                        || view.active_site != site
                        || view.account_switch_gen != acct_gen
                        || view.auth_op_gen != op_gen
                    {
                        return;
                    }
                    view.restore_parked_switch_state_on_abort(cx);
                    view.clear_loading_toast();
                    view.show_notice(format!("账号 @{username} 的本地凭据已不存在，请重新登录"), cx);
                    view.drain_pending_deeplink_commands_for_site(site, cx);
                    cx.notify();
                });
                return;
            };

            // 使用独立目标客户端完成凭据核验，绝不在未完成时污染共享主客户端
            let verify_res = spawn_tokio(&tokio_rt, async move {
                let verify_client = DiscourseClient::new(site.base_url())
                    .map_err(|e| DiscourseError::Network(e.to_string()))?;
                if proxy_opt.is_some() {
                    let _ = verify_client.set_proxy(proxy_opt.as_deref());
                }
                verify_client.set_rate_limit(rate_cfg);
                verify_client.apply_session(&session);
                let _ = verify_client.refresh_csrf_token().await;
                let user_opt = verify_client.fetch_current_user().await?;
                Ok::<_, DiscourseError>(user_opt.map(|user| {
                    let verified_session = verify_client.export_session(&Some(user.clone()));
                    (user, verified_session)
                }))
            })
            .await
            .unwrap_or_else(|e| Err(DiscourseError::Network(e.to_string())));

            let _ = this.update(cx, |view, cx| {
                if view.site_switch_gen != switch_gen
                    || view.active_site != site
                    || view.account_switch_gen != acct_gen
                    || view.auth_op_gen != op_gen
                {
                    return;
                }
                match verify_res {
                    Ok(Some((user, verified_session))) => {
                        view.account_switch_in_flight = false;
                        view.parked_switch_state = None;
                        view.reset_composer_and_uncertain_for_auth_handoff();
                        view.auth_verify_in_flight = false;
                        view.deeplink_recheck_attempts = 0;

                        view.client.apply_session(&verified_session);
                        let auth_ver = view.client.auth_cookie_version();
                        view.last_persisted_eco_cookie_ver = view.client.eco_cookie_version();
                        view.enqueue_serialized_primary_session_save(
                            site,
                            op_gen,
                            auth_ver,
                            verified_session,
                            site.supports_ld_ecosystem(),
                            cx,
                        );

                        view.topics.clear();
                        view.filtered_indices.clear();
                        view.topic_list_state
                            .reset_with_uniform_height(0, TOPIC_ROW_HEIGHT_HINT);
                        view.commit_session_identity_change(Some(user.clone()), true);
                        view.message_bus.set_paused_for_account_switch(false);
                        view.clear_ecosystem_session_state();
                        view.sync_self_profile_tab_after_auth(cx);
                        view.local_state.active_account = Some(user.username.clone());
                        view.persist_current_account_slot();
                        view.refresh_all(cx);
                        if view.selected_topic_id.is_some() {
                            view.refresh_current_topic(cx);
                        }
                        view.fetch_preloaded_config_after(true, Duration::ZERO, cx);
                        view.schedule_post_auth_secondary_fetches(false, cx);
                        view.drain_pending_deeplink_commands_for_site(site, cx);
                        view.show_notice(format!("已切换并激活账号 @{}", user.username), cx);
                    }
                    Ok(None) | Err(DiscourseError::Unauthorized) => {
                        view.restore_parked_switch_state_on_abort(cx);
                        view.clear_loading_toast();
                        let target_del = username.clone();
                        view.local_state.remove_account(&target_del);
                        view.persist_local_state_async();
                        view.tokio_rt.spawn_blocking(move || {
                            let _ = delete_account_session_for_site(site, &target_del);
                        });
                        view.drain_pending_deeplink_commands_for_site(site, cx);
                        view.show_notice(
                            format!(
                                "账号 @{username} 会话已过期并已从快捷列表移除，已保留当前会话（请通过登录面板重新授权）"
                            ),
                            cx,
                        );
                    }
                    Err(err) => {
                        view.restore_parked_switch_state_on_abort(cx);
                        view.clear_loading_toast();
                        view.handle_discourse_error(&err, cx);
                        view.drain_pending_deeplink_commands_for_site(site, cx);
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn restore_parked_switch_state_on_abort(&mut self, cx: &mut Context<Self>) {
        self.account_switch_in_flight = false;
        let cur_identity = self.current_identity_key();
        let mut was_auth_verify = false;
        let mut parked_cf_url = None;
        let mut stashed_mb_events = Vec::new();
        let mut settled_notices = Vec::new();
        let mut should_resave_after_restore = false;
        if let Some(parked) = self.parked_switch_state.take() {
            was_auth_verify = parked.was_auth_verify_in_flight;
            parked_cf_url = parked.parked_cf_challenge_url;
            stashed_mb_events = parked.stashed_mb_events;
            settled_notices = parked.settled_notices;
            if parked.prev_identity == cur_identity {
                self.composer = parked.composer;
                self.composer_minimized = parked.composer_minimized;
                self.active_composer_submission_id = parked.active_composer_submission_id;
                self.uncertain_submissions = parked.uncertain_submissions;
                self.last_saved_draft_fingerprint = parked.last_saved_draft_fingerprint;
                self.last_draft_saved_at = parked.last_draft_saved_at;
                self.in_flight_submit_targets = parked.in_flight_submit_targets;
                self.in_flight_resend_backups = parked.in_flight_resend_backups;
                self.pending_composer_upload_replacements = parked.pending_upload_replacements;
                self.in_flight_composer_draft_save_seq = parked.in_flight_draft_save_seq;
                self.composer_draft_in_flight = parked.in_flight_draft_save_seq.is_some();
                self.pending_draft_resave =
                    parked.pending_draft_resave && self.composer.is_some();
                should_resave_after_restore =
                    self.pending_draft_resave && !self.composer_draft_in_flight;
                if !self
                    .selected_uncertain_key
                    .as_ref()
                    .is_some_and(|k| self.uncertain_submissions.contains_key(k))
                {
                    self.selected_uncertain_key =
                        self.uncertain_submissions.keys().next().cloned();
                }
            }
        }
        if matches!(self.cf_verify_phase, CfVerifyPhase::Idle)
            && self.cf_challenge_url.is_none()
            && let Some(url) = parked_cf_url
        {
            self.cf_challenge_url = Some(url);
            self.cf_verify_phase = CfVerifyPhase::ManualRequired;
        }
        self.message_bus.set_paused_for_account_switch(false);
        self.message_bus.set_user_with_epoch(
            self.current_user.as_ref().map(|u| u.id),
            self.active_site.base_url(),
            self.session_gen,
        );
        for ev in stashed_mb_events {
            if self.message_bus_event_matches_current(&ev) {
                self.handle_message_bus_event(ev, cx);
            }
        }
        if let Some(last_settled) = settled_notices.pop() {
            self.show_notice(last_settled, cx);
        }
        if should_resave_after_restore && self.app_settings.composer_auto_save_draft {
            self.schedule_or_run_pending_draft_resave(cx);
        }
        if was_auth_verify && self.current_user.is_none() {
            if self.bootstrap_in_flight || !self.startup_credentials_loaded {
                self.auth_verify_in_flight = true;
                if !self.bootstrap_in_flight {
                    self.bootstrap(cx);
                }
            } else if self.client.has_auth_token() {
                self.auth_verify_in_flight = true;
                self.auth_session_verify_gen = self.auth_session_verify_gen.wrapping_add(1).max(1);
                if !self.pending_deeplink_commands.is_empty() {
                    self.verify_pending_deeplink_session(
                        self.active_site,
                        self.auth_session_verify_gen,
                        cx,
                    );
                }
            } else {
                self.auth_verify_in_flight = false;
                self.drain_pending_deeplink_commands_for_site(self.active_site, cx);
            }
        }
    }

    pub(crate) fn remove_saved_account(&mut self, username: String, cx: &mut Context<Self>) {
        let site = self.active_site;
        self.local_state.remove_account(&username);
        self.persist_local_state_async();
        let target = username.clone();
        self.tokio_rt.spawn_blocking(move || {
            let _ = delete_account_session_for_site(site, &target);
        });
        self.show_notice(format!("已移除已存档账号 @{username}"), cx);
    }

    // --- 稍后阅读、本地历史与多标签栏 ---

    pub(crate) fn toggle_read_later_topic(
        &mut self,
        topic_id: u64,
        title: &str,
        slug: &str,
        cx: &mut Context<Self>,
    ) {
        let added = self.local_state.toggle_read_later(topic_id, title, slug);
        self.persist_local_state_async();
        self.show_notice(
            if added {
                "已加入「稍后阅读」队列（可在个人中心查看）"
            } else {
                "已从「稍后阅读」移出"
            },
            cx,
        );
    }

    fn record_topic_visit(&mut self, topic_id: u64, title: &str, slug: &str, category_id: u32) {
        self.local_state
            .record_history(topic_id, title, slug, category_id);
        self.persist_local_state_async();
    }

    pub(crate) fn current_identity_key(&self) -> SessionIdentityKey {
        SessionIdentityKey {
            site: self.active_site,
            session_gen: self.session_gen,
            user_id: self.current_user.as_ref().map(|u| u.id),
        }
    }

    pub(crate) fn snapshot_ui_write_scope(&self) -> (UiWriteScopeSnapshot, DiscourseClient) {
        (
            UiWriteScopeSnapshot {
                site: self.active_site,
                switch_gen: self.site_switch_gen,
                identity: self.current_identity_key(),
                committed_detail_gen: self.committed_detail_gen,
            },
            self.client.pinned_write_client_for_current_session(),
        )
    }

    pub(crate) fn ui_write_identity_matches(&self, snap: UiWriteScopeSnapshot) -> bool {
        self.active_site == snap.site
            && self.site_switch_gen == snap.switch_gen
            && !self.account_switch_in_flight
            && self.current_identity_key() == snap.identity
    }

    pub(crate) fn ui_write_detail_matches(
        &self,
        snap: UiWriteScopeSnapshot,
        topic_id: u64,
    ) -> bool {
        self.ui_write_identity_matches(snap)
            && self.committed_detail_gen == snap.committed_detail_gen
            && self.detail_identity == Some(snap.identity)
            && self.detail.as_ref().is_some_and(|d| d.data.id == topic_id)
    }

    pub(crate) fn update_detail_or_cache_for_scope<F>(
        &mut self,
        snap: UiWriteScopeSnapshot,
        topic_id: u64,
        mut f: F,
    ) where
        F: FnMut(&mut ActiveTopicDetail),
    {
        if self.ui_write_detail_matches(snap, topic_id)
            && let Some(active) = self.detail.as_mut()
        {
            f(active);
            let updated = active.clone();
            self.cache_topic_detail(&updated);
        } else if self.ui_write_identity_matches(snap)
            && let Some(cached) = self
                .topic_detail_cache
                .get_mut(&topic_id)
                .filter(|d| d.owner_identity == Some(snap.identity))
        {
            f(cached);
        }
    }

    fn bump_committed_detail_gen(&mut self) {
        self.committed_detail_gen = self.committed_detail_gen.wrapping_add(1);
        self.loading_post_replies.clear();
    }

    pub(crate) fn cached_topic_detail(&self, topic_id: u64) -> Option<&ActiveTopicDetail> {
        let cur_id = self.current_identity_key();
        self.topic_detail_cache
            .get(&topic_id)
            .filter(|d| d.owner_identity == Some(cur_id))
    }

    fn cancel_pagination_loads(&mut self) {
        self.earlier_posts_req_gen = self.earlier_posts_req_gen.wrapping_add(1);
        self.more_posts_req_gen = self.more_posts_req_gen.wrapping_add(1);
        self.loading_earlier_posts = false;
        self.loading_more_posts = false;
    }

    fn invalidate_account_scoped_caches(&mut self) {
        self.topic_detail_cache.clear();
        self.detail = None;
        self.detail_identity = None;
        self.detail_loading = false;
        self.posts_load_more_failed = false;
        self.posts_auto_load_queued = false;
        self.detail_req_gen = self.detail_req_gen.wrapping_add(1);
        self.bump_committed_detail_gen();
        self.cancel_pagination_loads();
        self.nav_req_gen = self.nav_req_gen.wrapping_add(1);
        self.jump_req_gen = self.jump_req_gen.wrapping_add(1);
        self.pending_nav_topic_id = None;
        self.pending_history_nav = None;
        self.pending_cf_retry_topic = None;
        self.topic_sync_in_flight.clear();

        // 清空全部派生视图、即时楼层队列与子回复状态，并将残留话题标签剥离为仅导航空壳
        self.lightbox = None;
        self.quoted_post_preview = None;
        self.expanded_post_images.clear();
        self.expanded_post_replies.clear();
        self.loading_post_replies.clear();
        self.collapsed_nested_posts.clear();
        self.toggled_details_blocks.clear();
        self.revealed_spoiler_blocks.clear();
        self.poll_pending_selections.clear();
        self.poll_voting_keys.clear();
        self.pending_live_posts = None;
        self.live_post_batch_gen = self.live_post_batch_gen.wrapping_add(1);
        self.post_more_menu = None;
        self.post_context_menu = None;
        self.flag_post_dialog = None;
        self.boost_dialog = None;
        self.poll_dialog = None;
        self.bookmark_dialog = None;
        self.post_revision_dialog = None;
        self.user_card_overlay = None;
        self.clear_hover_overlays();
        for tab in &mut self.open_tabs {
            if let WorkspaceTabKind::Topic(tid) = tab.kind {
                tab.title = format!("话题 #{tid}");
                tab.slug.clear();
                tab.scroll_y = 0.0;
                tab.last_post_number = None;
            }
        }

        self.notifications_panel.open = false;
        self.notifications_panel.loading = false;
        self.notifications_panel.req_gen = self.notifications_panel.req_gen.wrapping_add(1);
        self.notifications_panel.items.clear();
        self.notifications_panel.total_rows = 0;
        self.notifications_panel.items_identity = None;

        self.chat_overlay.reset_for_handoff();
        self.profile_panel.reset_for_handoff();
        self.chat_unread_total = 0;
        self.user_card_cache.clear();
        self.preloaded_config_fetched_at = None;
        self.last_silent_notif_refresh_at = None;
    }

    fn cache_topic_detail(&mut self, detail: &ActiveTopicDetail) {
        let mut entry = detail.clone();
        entry.owner_identity = Some(self.current_identity_key());
        self.topic_detail_cache.insert(entry.data.id, entry);
        if self.topic_detail_cache.len() > 12 {
            let active_ids: HashSet<u64> = self
                .open_tabs
                .iter()
                .filter_map(|t| match t.kind {
                    WorkspaceTabKind::Topic(id) => Some(id),
                    _ => None,
                })
                .collect();
            let evict_id = self
                .topic_detail_cache
                .keys()
                .copied()
                .find(|id| !active_ids.contains(id) && Some(*id) != self.selected_topic_id)
                .or_else(|| {
                    self.topic_detail_cache
                        .keys()
                        .copied()
                        .find(|id| Some(*id) != self.selected_topic_id)
                });
            if let Some(id) = evict_id {
                self.topic_detail_cache.remove(&id);
            }
        }
    }

    fn save_active_tab_scroll_and_cache(&mut self) {
        let Some(prev_kind) = self.active_tab.clone() else {
            return;
        };
        if let WorkspaceTabKind::Topic(prev_tid) = prev_kind
            && !self.detail_loading
            && let Some(active) = self.detail.as_ref().filter(|d| d.data.id == prev_tid)
        {
            let offset_y = f32::from(self.detail_scroll_handle.offset().y);
            let max_offset_y = f32::from(self.detail_scroll_handle.max_offset().y).max(0.0);
            let scrolled_y = (-offset_y).max(0.0);
            let snap = self.rendered_post_layout.borrow();
            let inferred_post_no = infer_current_post_number_from_snapshot(
                &active.rendered_posts,
                &snap,
                prev_tid,
                scrolled_y,
                max_offset_y,
            );
            drop(snap);

            if let Some(prev_tab) = self.open_tabs.iter_mut().find(|t| t.kind == prev_kind) {
                prev_tab.scroll_y = offset_y;
                if self.pending_scroll_post.is_some() && self.pending_scroll_y.is_none() {
                    prev_tab.pending_target_post = self.pending_scroll_post;
                    prev_tab.last_post_number = self.pending_scroll_post.or(inferred_post_no);
                } else {
                    prev_tab.last_post_number = inferred_post_no;
                }
            }
            let snapshot = active.clone();
            self.cache_topic_detail(&snapshot);
        }
    }

    fn next_tab_access_seq(&mut self) -> u64 {
        self.tab_access_seq = self.tab_access_seq.wrapping_add(1).max(1);
        self.tab_access_seq
    }

    fn sending_or_uncertain_topic_ids(&self) -> HashSet<u64> {
        let mut protected = HashSet::new();
        if let Some(comp) = &self.composer
            && (comp.submitting || comp.uploading_count > 0)
            && let ComposerMode::Reply { topic_id, .. } | ComposerMode::EditPost { topic_id, .. } =
                comp.mode
        {
            protected.insert(topic_id);
        }
        let active_uid = self.current_user.as_ref().map(|u| u.id);
        for uncertain in self.uncertain_submissions.values() {
            if uncertain.ctx.site == self.active_site
                && uncertain.ctx.session_gen == self.session_gen
                && uncertain.ctx.author_user_id == active_uid
                && let Some(tid) = uncertain.ctx.topic_id
            {
                protected.insert(tid);
            }
        }
        for backup in self.in_flight_resend_backups.values() {
            if backup.ctx.site == self.active_site
                && backup.ctx.session_gen == self.session_gen
                && backup.ctx.author_user_id == active_uid
                && let Some(tid) = backup.ctx.topic_id
            {
                protected.insert(tid);
            }
        }
        protected
    }

    fn composer_has_unsaved_or_active_draft(
        &self,
        comp: &ComposerState,
        cx: &Context<Self>,
    ) -> bool {
        let has_draft_text = !self.composer_body_input.read(cx).value().trim().is_empty();
        has_draft_text
            || self.composer_draft_in_flight
            || self.last_saved_draft_fingerprint.is_some()
            || comp.draft_conflict
            || comp.submitting
            || comp.uploading_count > 0
            || matches!(comp.mode, ComposerMode::EditPost { .. })
    }

    fn replace_protected_topic_ids(&self, cx: &Context<Self>) -> HashSet<u64> {
        let mut protected = self.sending_or_uncertain_topic_ids();
        if let Some(comp) = &self.composer
            && let ComposerMode::Reply { topic_id, .. } | ComposerMode::EditPost { topic_id, .. } =
                comp.mode
            && self.composer_has_unsaved_or_active_draft(comp, cx)
        {
            protected.insert(topic_id);
        }
        protected
    }

    fn build_tab_upsert_policy(&mut self, open_as_retained: bool, cx: &Context<Self>) -> TabUpsertPolicy {
        let access_seq = self.next_tab_access_seq();
        let protected = self.replace_protected_topic_ids(cx);
        TabUpsertPolicy {
            open_as_retained,
            protected_for_replace: protected.clone(),
            protected_for_lru: protected,
            last_left_tab: self.last_left_tab.clone(),
            access_seq,
        }
    }

    fn cancel_pending_topic_navigation(&mut self, clear_scroll: bool) {
        self.pending_history_nav = None;
        self.detail_req_gen = self.detail_req_gen.wrapping_add(1);
        self.nav_req_gen = self.nav_req_gen.wrapping_add(1);
        self.jump_req_gen = self.jump_req_gen.wrapping_add(1);
        self.cancel_pagination_loads();
        self.pending_nav_topic_id = None;
        self.detail_loading = false;
        self.posts_auto_load_queued = false;
        self.clear_loading_toast();
        if clear_scroll {
            self.pending_scroll_post = None;
            self.pending_scroll_y = None;
            self.pending_bottom_sync_topic = None;
            self.clear_scroll_anchor();
        }
    }

    fn upsert_open_tab_with_role(
        &mut self,
        kind: WorkspaceTabKind,
        title: &str,
        slug: &str,
        open_as_retained: bool,
        cx: &mut Context<Self>,
    ) -> bool {
        let policy = self.build_tab_upsert_policy(open_as_retained, cx);
        let outcome = upsert_open_tab_with_policy(
            &mut self.open_tabs,
            &mut self.topic_detail_cache,
            self.active_tab.as_ref(),
            kind,
            title,
            slug,
            &policy,
        );
        if outcome == TabUpsertOutcome::CapacityBlockedNoCandidate {
            self.show_error(
                "已打开标签页达到 16 个上限，且其余标签均处于固定、当前、刚离开、草稿或发送中保护状态，请先手动关闭部分标签",
                false,
                cx,
            );
            return false;
        }
        true
    }

    fn upsert_open_tab(
        &mut self,
        kind: WorkspaceTabKind,
        title: &str,
        slug: &str,
        cx: &mut Context<Self>,
    ) -> bool {
        let retained = !matches!(kind, WorkspaceTabKind::Topic(_));
        self.upsert_open_tab_with_role(kind, title, slug, retained, cx)
    }

    pub(crate) fn toggle_pin_workspace_tab(
        &mut self,
        kind: &WorkspaceTabKind,
        cx: &mut Context<Self>,
    ) {
        if !matches!(kind, WorkspaceTabKind::Topic(_)) {
            return;
        }
        if let Some(tab) = self.open_tabs.iter_mut().find(|t| &t.kind == kind) {
            tab.pinned = !tab.pinned;
            if tab.pinned {
                tab.is_preview = false;
            }
            let state_label = if tab.pinned {
                "已固定该帖子标签，切换其他帖子时将保留"
            } else {
                "已取消固定该帖子标签"
            };
            self.show_notice(state_label, cx);
            cx.notify();
        }
    }

    pub(crate) fn open_tab_context_menu(
        &mut self,
        kind: WorkspaceTabKind,
        position: Point<Pixels>,
        cx: &mut Context<Self>,
    ) {
        self.rail_cat_context_menu = None;
        self.tab_context_menu = Some((kind, position));
        cx.notify();
    }

    pub(crate) fn close_tab_context_menu(&mut self, cx: &mut Context<Self>) {
        if self.tab_context_menu.take().is_some() {
            cx.notify();
        }
    }

    pub(crate) fn close_other_unpinned_tabs(
        &mut self,
        keep_kind: &WorkspaceTabKind,
        cx: &mut Context<Self>,
    ) {
        let mut removed_active = false;
        let mut i = 0;
        while i < self.open_tabs.len() {
            let t = &self.open_tabs[i];
            let keep = &t.kind == keep_kind
                || t.pinned
                || !matches!(t.kind, WorkspaceTabKind::Topic(_));
            if !keep {
                if self.active_tab.as_ref() == Some(&t.kind) {
                    removed_active = true;
                }
                if let WorkspaceTabKind::Topic(tid) = t.kind {
                    self.topic_detail_cache.remove(&tid);
                }
                self.open_tabs.remove(i);
            } else {
                i += 1;
            }
        }
        if removed_active
            || matches!(
                self.pending_nav_topic_id,
                Some(pending_tid) if WorkspaceTabKind::Topic(pending_tid) != *keep_kind
            )
        {
            self.cancel_pending_topic_navigation(true);
        }
        if removed_active {
            self.switch_workspace_tab(keep_kind.clone(), cx);
        }
        self.close_orphaned_topic_composer(cx);
        cx.notify();
    }

    pub(crate) fn switch_workspace_tab(
        &mut self,
        kind: WorkspaceTabKind,
        cx: &mut Context<Self>,
    ) {
        let _ = self.switch_workspace_tab_inner(kind, None, cx);
    }

    fn switch_workspace_tab_inner(
        &mut self,
        kind: WorkspaceTabKind,
        mut history_nav: Option<HistoryNavIntent>,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.active_tab.as_ref() == Some(&kind) {
            let seq = self.next_tab_access_seq();
            let pending_target = if let Some(tab) = self.open_tabs.iter_mut().find(|t| t.kind == kind) {
                tab.last_accessed_seq = seq;
                tab.background_open_gen = 0;
                tab.pending_target_post
            } else {
                None
            };
            if let (WorkspaceTabKind::Topic(tid), Some(target_no)) = (kind, pending_target) {
                let keep_retained = self.open_tabs.iter().any(|t| {
                    t.kind == WorkspaceTabKind::Topic(tid) && (!t.is_preview || t.pinned)
                });
                self.open_topic_for_navigation(tid, Some(target_no), keep_retained, cx);
            }
            return true;
        }
        let prev_active = self.active_tab.clone();
        self.ai_assistant_overlay.open = false;
        self.ai_assistant_overlay.resize_drag = None;
        if history_nav.is_none() && !self.nav_restoring {
            self.record_nav_snapshot();
        }
        self.save_active_tab_scroll_and_cache();
        self.clear_hover_overlays();
        self.post_more_menu = None;
        self.post_context_menu = None;
        self.flag_post_dialog = None;
        self.expanded_post_images.clear();
        self.expanded_post_replies.clear();
        self.loading_post_replies.clear();
        self.reaction_btn_bounds.borrow_mut().clear();
        self.boost_chip_bounds.borrow_mut().clear();

        match kind {
            WorkspaceTabKind::Topic(topic_id) => {
                self.pending_nav_topic_id = None;
                let (saved_y, saved_post, pending_target) = self
                    .open_tabs
                    .iter()
                    .find(|t| t.kind == WorkspaceTabKind::Topic(topic_id))
                    .map(|t| {
                        let y = Some(t.scroll_y).filter(|&y| y < -1.0);
                        let last = t.last_post_number;
                        let target = t.pending_target_post;
                        (y, last, target)
                    })
                    .unwrap_or((None, None, None));
                let cached_hit = self.cached_topic_detail(topic_id).cloned().filter(|cached| {
                    pending_target.is_none_or(|pno| {
                        cached.rendered_posts.iter().any(|rp| rp.post.post_number == pno)
                    })
                });
                if let Some(cached) = cached_hit {
                    self.flush_reading_timings();
                    self.pending_history_nav = None;
                    if let Some(intent) = history_nav.take() {
                        self.commit_history_nav_intent(intent);
                    }
                    if let Some(prev) = prev_active {
                        self.last_left_tab = Some(prev);
                    }
                    self.detail_req_gen = self.detail_req_gen.wrapping_add(1);
                    self.bump_committed_detail_gen();
                    self.cancel_pagination_loads();
                    self.nav_req_gen = self.nav_req_gen.wrapping_add(1);
                    self.jump_req_gen = self.jump_req_gen.wrapping_add(1);
                    let seq = self.next_tab_access_seq();
                    if let Some(tab) = self
                        .open_tabs
                        .iter_mut()
                        .find(|t| t.kind == WorkspaceTabKind::Topic(topic_id))
                    {
                        tab.last_accessed_seq = seq;
                        tab.pending_target_post = None;
                        tab.background_open_gen = 0;
                    }
                    self.active_tab = Some(WorkspaceTabKind::Topic(topic_id));
                    self.selected_topic_id = Some(topic_id);
                    self.message_bus.set_topic(Some(topic_id));
                    self.detail_loading = false;
                    self.posts_load_more_failed = false;
                    self.posts_auto_load_queued = false;
                    self.pending_bottom_sync_topic = None;
                    self.only_op_filter = false;
                    self.clear_scroll_anchor();
                    self.rendered_post_layout.borrow_mut().reset_for_topic(None);
                    if let Some(target_no) = pending_target {
                        if self.nested_view_enabled {
                            let _ = uncollapse_nested_ancestors_for_post(
                                &cached.rendered_posts,
                                &mut self.collapsed_nested_posts,
                                target_no,
                            );
                        }
                        self.pending_scroll_y = None;
                        self.pending_scroll_post = Some(target_no);
                        self.highlighted_post_number = Some(target_no).filter(|&n| n > 1);
                        self.show_notice(format!("已定位至 #{target_no} 楼"), cx);
                    } else {
                        self.highlighted_post_number = None;
                        if saved_y.is_some() {
                            self.pending_scroll_y = saved_y;
                            self.pending_scroll_post = saved_post;
                        } else {
                            self.pending_scroll_y = None;
                            self.pending_scroll_post = None;
                            self.detail_scroll_handle.set_offset(point(px(0.), px(0.)));
                            self.last_detail_scroll_y = 0.0;
                        }
                    }
                    self.post_scroll_queued = false;
                    self.clear_error_toast();
                    let post_numbers: Vec<u32> = cached
                        .rendered_posts
                        .iter()
                        .map(|rp| rp.post.post_number)
                        .collect();
                    self.detail = Some(cached);
                    self.detail_identity = Some(self.current_identity_key());
                    self.topic_opened_at = Some((topic_id, Instant::now(), post_numbers));
                    self.sync_active_topic_new_posts(topic_id, cx);
                    cx.notify();
                    true
                } else {
                    let resume_post = pending_target.or_else(|| if saved_y.is_some() { saved_post } else { None });
                    let keep_retained = self.open_tabs.iter().any(|t| {
                        t.kind == WorkspaceTabKind::Topic(topic_id) && (!t.is_preview || t.pinned)
                    });
                    self.open_topic_for_navigation_internal(
                        topic_id,
                        TopicNavigationOptions {
                            explicit_post: resume_post,
                            preserve_scroll_post: None,
                            open_as_retained: keep_retained,
                            force_refresh: false,
                            allow_detail_resume_fallback: resume_post.is_none(),
                            allow_last_read_divider: resume_post.is_none(),
                            history_nav,
                        },
                        cx,
                    );
                    if pending_target.is_none() && saved_y.is_some() && resume_post.is_none() {
                        self.pending_scroll_y = saved_y;
                    }
                    true
                }
            }
            WorkspaceTabKind::Profile(target_opt) => {
                let title = match &target_opt {
                    None => self
                        .current_user
                        .as_ref()
                        .map(|u| format!("个人 · @{}", u.username))
                        .unwrap_or_else(|| "登录 / 个人中心".to_string()),
                    Some(u) => format!("用户 · @{u}"),
                };
                self.flush_reading_timings();
                let next_kind = WorkspaceTabKind::Profile(target_opt.clone());
                if !self.upsert_open_tab(next_kind.clone(), &title, "profile", cx) {
                    return false;
                }
                if let Some(intent) = history_nav.take() {
                    self.commit_history_nav_intent(intent);
                }
                if let Some(prev) = prev_active {
                    self.last_left_tab = Some(prev);
                }
                self.cancel_pending_topic_navigation(true);
                self.bump_committed_detail_gen();
                self.active_tab = Some(next_kind);

                let fetch_uname = target_opt
                    .or_else(|| self.current_user.as_ref().map(|u| u.username.clone()));
                if let Some(uname) = fetch_uname
                    && (!self.profile_panel.target_username.eq_ignore_ascii_case(&uname)
                        || self.profile_panel.profile.is_none())
                {
                    self.load_profile_target_data(uname, cx);
                } else {
                    cx.notify();
                }
                true
            }
            WorkspaceTabKind::Settings => {
                self.flush_reading_timings();
                if !self.upsert_open_tab(WorkspaceTabKind::Settings, "设置中心", "settings", cx) {
                    return false;
                }
                if let Some(intent) = history_nav.take() {
                    self.commit_history_nav_intent(intent);
                }
                if let Some(prev) = prev_active {
                    self.last_left_tab = Some(prev);
                }
                self.cancel_pending_topic_navigation(true);
                self.bump_committed_detail_gen();
                self.active_tab = Some(WorkspaceTabKind::Settings);
                self.refresh_media_cache_stats(cx);
                cx.notify();
                true
            }
            WorkspaceTabKind::LdStore => {
                self.flush_reading_timings();
                if !self.upsert_open_tab(WorkspaceTabKind::LdStore, "LD 士多", "ld-store", cx) {
                    return false;
                }
                if let Some(intent) = history_nav.take() {
                    self.commit_history_nav_intent(intent);
                }
                if let Some(prev) = prev_active {
                    self.last_left_tab = Some(prev);
                }
                self.cancel_pending_topic_navigation(true);
                self.bump_committed_detail_gen();
                self.active_tab = Some(WorkspaceTabKind::LdStore);
                if self.ecosystem_overlay.store_products.is_empty()
                    && !self.ecosystem_overlay.store_loading
                {
                    self.refresh_ld_store(true, cx);
                }
                cx.notify();
                true
            }
        }
    }

    pub(crate) fn clear_ecosystem_session_state(&mut self) {
        self.ecosystem_overlay.ldc_info = None;
        self.ecosystem_overlay.ldc_error = None;
        self.ecosystem_overlay.cdk_info = None;
        self.ecosystem_overlay.cdk_received.clear();
        self.ecosystem_overlay.cdk_project = None;
        self.ecosystem_overlay.cdk_error = None;
        self.eco_oauth_dialog = None;
    }

    pub(crate) fn open_ld_store_tab(&mut self, cx: &mut Context<Self>) {
        if !self.active_site.supports_ld_ecosystem() {
            self.show_notice("LD 士多仅支持 LINUX DO 社区站点", cx);
            return;
        }
        self.close_floating_overlays_only();
        self.cancel_pending_topic_navigation(true);
        self.switch_workspace_tab(WorkspaceTabKind::LdStore, cx);
    }

    pub(crate) fn close_workspace_tab(
        &mut self,
        kind: WorkspaceTabKind,
        cx: &mut Context<Self>,
    ) {
        let Some(pos) = self.open_tabs.iter().position(|t| t.kind == kind) else {
            return;
        };
        let closed_tid = match &kind {
            WorkspaceTabKind::Topic(tid) => {
                self.topic_detail_cache.remove(tid);
                Some(*tid)
            }
            _ => None,
        };
        if self.last_left_tab.as_ref() == Some(&kind) {
            self.last_left_tab = None;
        }
        self.open_tabs.remove(pos);

        let closed_active = self.active_tab.as_ref() == Some(&kind);
        let closed_pending = closed_tid.is_some() && self.pending_nav_topic_id == closed_tid;
        if closed_active || closed_pending || self.open_tabs.is_empty() {
            self.cancel_pending_topic_navigation(true);
        }

        if closed_active {
            self.bump_committed_detail_gen();
            if self.open_tabs.is_empty() {
                self.flush_reading_timings();
                self.active_tab = None;
                self.selected_topic_id = None;
                self.detail = None;
                self.detail_identity = None;
                self.highlighted_post_number = None;
                self.message_bus.set_topic(None);
                cx.notify();
            } else {
                let next_idx = pos.min(self.open_tabs.len() - 1);
                let next_kind = self.open_tabs[next_idx].kind.clone();
                self.switch_workspace_tab(next_kind, cx);
            }
        }
        self.close_orphaned_topic_composer(cx);
        cx.notify();
    }

    fn close_active_tab(&mut self, cx: &mut Context<Self>) -> bool {
        if let Some(kind) = self.active_tab.clone()
            && self.open_tabs.iter().any(|t| t.kind == kind)
        {
            self.close_workspace_tab(kind, cx);
            return true;
        }
        false
    }

    pub(crate) fn close_all_tabs(&mut self, cx: &mut Context<Self>) {
        self.cancel_pending_topic_navigation(true);
        self.pending_cf_retry_topic = None;
        self.pending_cf_retry_topics = false;
        self.tabs_reset_gen = self.tabs_reset_gen.wrapping_add(1);
        self.bump_committed_detail_gen();
        self.open_tabs.clear();
        self.topic_detail_cache.clear();
        self.last_left_tab = None;
        self.active_tab = None;
        self.flush_reading_timings();
        self.selected_topic_id = None;
        self.detail = None;
        self.detail_identity = None;
        self.highlighted_post_number = None;
        self.rendered_post_layout.borrow_mut().reset_for_topic(None);
        self.message_bus.set_topic(None);
        self.close_orphaned_topic_composer(cx);
        cx.notify();
    }

    pub(crate) fn can_navigate_back(&self) -> bool {
        !self.nav_back_stack.is_empty()
    }

    pub(crate) fn can_navigate_forward(&self) -> bool {
        !self.nav_forward_stack.is_empty()
    }

    fn current_nav_snapshot(&self) -> Option<NavSnapshot> {
        let tab = self.active_tab.clone()?;
        let post_number = match tab {
            WorkspaceTabKind::Topic(tid) => self
                .detail
                .as_ref()
                .filter(|d| d.data.id == tid)
                .and_then(|d| {
                    self.highlighted_post_number
                        .or_else(|| d.rendered_posts.first().map(|rp| rp.post.post_number))
                }),
            _ => None,
        };
        Some(NavSnapshot { tab, post_number })
    }

    fn record_nav_snapshot(&mut self) {
        let Some(snap) = self.current_nav_snapshot() else {
            return;
        };
        if self.nav_back_stack.last() != Some(&snap) {
            self.nav_back_stack.push(snap);
            if self.nav_back_stack.len() > 50 {
                let drop_count = self.nav_back_stack.len() - 50;
                self.nav_back_stack.drain(..drop_count);
            }
        }
        self.nav_forward_stack.clear();
    }

    fn commit_history_nav_intent(&mut self, intent: HistoryNavIntent) {
        let origin = self.current_nav_snapshot();
        match intent.direction {
            HistoryNavDirection::Back => {
                if let Some(pos) = self
                    .nav_back_stack
                    .iter()
                    .rposition(|s| s == &intent.target)
                {
                    self.nav_back_stack.drain(pos..);
                }
                if let Some(cur) = origin
                    && cur != intent.target
                    && self.nav_forward_stack.last() != Some(&cur)
                {
                    self.nav_forward_stack.push(cur);
                }
            }
            HistoryNavDirection::Forward => {
                if let Some(pos) = self
                    .nav_forward_stack
                    .iter()
                    .rposition(|s| s == &intent.target)
                {
                    self.nav_forward_stack.drain(pos..);
                }
                if let Some(cur) = origin
                    && cur != intent.target
                    && self.nav_back_stack.last() != Some(&cur)
                {
                    self.nav_back_stack.push(cur);
                }
            }
        }
    }

    fn apply_nav_snapshot(&mut self, intent: HistoryNavIntent, cx: &mut Context<Self>) {
        self.ai_assistant_overlay.open = false;
        self.ai_assistant_overlay.resize_drag = None;
        let snap = intent.target.clone();
        match snap.tab {
            WorkspaceTabKind::Topic(tid) => {
                let keep_retained = self.open_tabs.iter().any(|t| {
                    t.kind == WorkspaceTabKind::Topic(tid) && (!t.is_preview || t.pinned)
                });
                self.open_topic_for_navigation_internal(
                    tid,
                    TopicNavigationOptions {
                        explicit_post: snap.post_number,
                        open_as_retained: keep_retained,
                        history_nav: Some(intent),
                        ..TopicNavigationOptions::default()
                    },
                    cx,
                );
            }
            WorkspaceTabKind::Profile(target) => {
                self.nav_restoring = true;
                if self
                    .open_tabs
                    .iter()
                    .any(|t| t.kind == WorkspaceTabKind::Profile(target.clone()))
                {
                    let _ = self.switch_workspace_tab_inner(
                        WorkspaceTabKind::Profile(target),
                        Some(intent),
                        cx,
                    );
                } else {
                    let _ = self.open_profile_panel_with_history(target, Some(intent), cx);
                }
                self.nav_restoring = false;
            }
            WorkspaceTabKind::Settings => {
                self.nav_restoring = true;
                self.close_floating_overlays_only();
                self.cancel_pending_topic_navigation(true);
                if self.switch_workspace_tab_inner(
                    WorkspaceTabKind::Settings,
                    Some(intent),
                    cx,
                ) {
                    self.recent_logs_preview = read_recent_log_lines(60);
                    cx.notify();
                }
                self.nav_restoring = false;
            }
            WorkspaceTabKind::LdStore => {
                self.nav_restoring = true;
                if self.active_site.supports_ld_ecosystem() {
                    self.close_floating_overlays_only();
                    self.cancel_pending_topic_navigation(true);
                    let _ = self.switch_workspace_tab_inner(
                        WorkspaceTabKind::LdStore,
                        Some(intent),
                        cx,
                    );
                }
                self.nav_restoring = false;
            }
        }
    }

    pub(crate) fn navigate_back(&mut self, cx: &mut Context<Self>) -> bool {
        if self.account_switch_in_flight {
            return false;
        }
        let Some(target) = self.nav_back_stack.last().cloned() else {
            return false;
        };
        self.apply_nav_snapshot(
            HistoryNavIntent {
                direction: HistoryNavDirection::Back,
                target,
            },
            cx,
        );
        true
    }

    pub(crate) fn navigate_forward(&mut self, cx: &mut Context<Self>) -> bool {
        if self.account_switch_in_flight {
            return false;
        }
        let Some(target) = self.nav_forward_stack.last().cloned() else {
            return false;
        };
        self.apply_nav_snapshot(
            HistoryNavIntent {
                direction: HistoryNavDirection::Forward,
                target,
            },
            cx,
        );
        true
    }

    fn format_share_url(&self, base_url: String) -> String {
        if self.app_settings.anonymous_share_links {
            base_url
        } else if let Some(user) = &self.current_user {
            format!("{base_url}?u={}", user.username)
        } else {
            base_url
        }
    }

    pub(crate) fn copy_current_topic_url(&mut self, cx: &mut Context<Self>) {
        let Some(active) = &self.detail else {
            return;
        };
        let url = self.format_share_url(format!(
            "{}/t/{}/{}",
            self.site_origin(),
            active.data.slug,
            active.data.id
        ));
        cx.write_to_clipboard(ClipboardItem::new_string(url));
        let label = if self.app_settings.anonymous_share_links {
            "已复制当前帖子匿名纯净链接"
        } else {
            "已复制当前帖子链接到剪贴板"
        };
        self.show_notice(label, cx);
    }

    pub(crate) fn copy_post_url(&mut self, post_number: u32, cx: &mut Context<Self>) {
        let Some(active) = &self.detail else {
            return;
        };
        let url = self.format_share_url(format!(
            "{}/t/{}/{}/{post_number}",
            self.site_origin(),
            active.data.slug,
            active.data.id
        ));
        cx.write_to_clipboard(ClipboardItem::new_string(url));
        let label = if self.app_settings.anonymous_share_links {
            format!("已复制 #{post_number} 楼匿名纯净链接")
        } else {
            format!("已复制 #{post_number} 楼链接到剪贴板")
        };
        self.show_notice(label, cx);
    }

    fn set_current_user(&mut self, user: Option<CurrentUser>) {
        self.commit_session_identity_change(user, false);
    }

    fn commit_session_identity_change(
        &mut self,
        user: Option<CurrentUser>,
        force_epoch_bump: bool,
    ) {
        let prev_uid = self.current_user.as_ref().map(|u| u.id);
        let uid = user.as_ref().map(|u| u.id);
        let unread = user
            .as_ref()
            .map(|u| {
                u.unread_notifications
                    .saturating_add(u.unread_high_priority_notifications)
            })
            .unwrap_or(0);
        self.unread_notifications_count = unread;
        self.current_user = user;
        if uid != prev_uid || force_epoch_bump {
            self.session_gen = self.session_gen.wrapping_add(1);
            // 登录/切号/登出/重核验后统一清理账号关联状态并把最新 (site, uid, session_gen) 同步给 MessageBus
            self.site_info_fetched_at = None;
            self.pending_notif_fallback_gen = self.pending_notif_fallback_gen.wrapping_add(1);
            self.last_alert_toast_at = None;
            self.recent_alert_notif_ids.clear();
            self.recent_alert_targets.clear();
            self.invalidate_account_scoped_caches();
            self.message_bus
                .set_user_with_epoch(uid, self.active_site.base_url(), self.session_gen);
        }
    }

    /// 登录后错峰调度次级请求，避免瞬时并发导致 Cloudflare 429 出盾。
    fn schedule_post_auth_secondary_fetches(
        &mut self,
        refresh_topic: bool,
        cx: &mut Context<Self>,
    ) {
        let expected_site = self.active_site;
        let expected_switch_gen = self.site_switch_gen;
        let expected_identity = self.current_identity_key();
        if refresh_topic && self.selected_topic_id.is_some() {
            cx.spawn(async move |this, cx| {
                cx.background_executor()
                    .timer(Duration::from_millis(1200))
                    .await;
                let _ = this.update(cx, |view, cx| {
                    if view.active_site == expected_site
                        && view.site_switch_gen == expected_switch_gen
                        && !view.account_switch_in_flight
                        && view.current_identity_key() == expected_identity
                        && view.selected_topic_id.is_some()
                    {
                        view.refresh_current_topic(cx);
                    }
                });
            })
            .detach();
        }
        if self.current_user.is_some() {
            cx.spawn(async move |this, cx| {
                cx.background_executor().timer(Duration::from_secs(3)).await;
                let _ = this.update(cx, |view, cx| {
                    if view.active_site == expected_site
                        && view.site_switch_gen == expected_switch_gen
                        && !view.account_switch_in_flight
                        && view.current_identity_key() == expected_identity
                        && view.current_user.is_some()
                    {
                        view.refresh_chat_unread_silent(cx);
                    }
                });
            })
            .detach();
        }
        cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(Duration::from_millis(4500))
                .await;
            let _ = this.update(cx, |view, cx| {
                if view.active_site == expected_site
                    && view.site_switch_gen == expected_switch_gen
                    && !view.account_switch_in_flight
                    && view.current_identity_key() == expected_identity
                {
                    view.schedule_preloaded_config_fetch(false, cx);
                }
            });
        })
        .detach();
    }

    fn sync_self_profile_tab_after_auth(&mut self, cx: &mut Context<Self>) {
        let self_kind = WorkspaceTabKind::Profile(None);
        let new_title = self
            .current_user
            .as_ref()
            .map(|u| format!("个人 · @{}", u.username))
            .unwrap_or_else(|| "登录 / 个人中心".to_string());
        if let Some(tab) = self.open_tabs.iter_mut().find(|t| t.kind == self_kind) {
            tab.title = new_title;
        }
        if let Some(user) = self.current_user.clone() {
            if self.active_tab == Some(WorkspaceTabKind::Profile(None))
                && !self
                    .profile_panel
                    .target_username
                    .eq_ignore_ascii_case(&user.username)
            {
                self.load_profile_target_data(user.username, cx);
            }
        } else if self.active_tab == Some(WorkspaceTabKind::Profile(None)) {
            self.profile_panel.reset_for_handoff();
        }
    }

    pub(crate) fn require_login(&mut self, action_label: &str, cx: &mut Context<Self>) -> bool {
        if self.account_switch_in_flight {
            self.show_notice(format!("正在切换账号，请稍候完成后再{action_label}"), cx);
            return false;
        }
        if self.current_user.is_some() && self.client.has_auth_token() {
            return true;
        }
        self.open_profile_panel(None, cx);
        self.show_notice(format!("{action_label}需要先登录 Linux.do 账号"), cx);
        false
    }

    /// 触发 Windows 原生桌面 Toast 弹窗（受全局与分类开关控制，在后台阻塞线程执行）。
    pub(crate) fn maybe_send_windows_toast(
        &self,
        is_chat: bool,
        title: impl Into<String>,
        body: impl Into<String>,
    ) {
        self.maybe_send_windows_toast_with_launch(is_chat, title, body, None);
    }

    /// 触发支持协议深链激活的 Windows 原生桌面 Toast 弹窗（在后台阻塞线程执行）。
    pub(crate) fn maybe_send_windows_toast_with_launch(
        &self,
        is_chat: bool,
        title: impl Into<String>,
        body: impl Into<String>,
        launch_uri: Option<String>,
    ) {
        if !self.app_settings.windows_toast_enabled {
            return;
        }
        if is_chat && !self.app_settings.windows_toast_for_chat {
            return;
        }
        if !is_chat && !self.app_settings.windows_toast_for_notifications {
            return;
        }
        let title = title.into();
        let body = body.into();
        self.tokio_rt.spawn_blocking(move || {
            if let Err(err) =
                send_windows_toast_with_launch(&title, &body, launch_uri.as_deref())
            {
                debug!("弹出 Windows 原生通知失败: {err:#}");
            }
        });
    }

    fn record_alert_toast_dedup(
        &mut self,
        notification_id: Option<u64>,
        target: (Option<u64>, Option<u32>),
    ) -> bool {
        let now = Instant::now();
        while let Some((_, ts)) = self.recent_alert_notif_ids.front() {
            if now.saturating_duration_since(*ts) > Duration::from_secs(60) {
                self.recent_alert_notif_ids.pop_front();
            } else {
                break;
            }
        }
        while let Some((_, ts)) = self.recent_alert_targets.front() {
            if now.saturating_duration_since(*ts) > Duration::from_secs(5) {
                self.recent_alert_targets.pop_front();
            } else {
                break;
            }
        }
        if let Some(nid) = notification_id {
            if self.recent_alert_notif_ids.iter().any(|(id, _)| *id == nid) {
                return false;
            }
            self.recent_alert_notif_ids.push_back((nid, now));
        } else if target.0.is_some() {
            if self
                .recent_alert_targets
                .iter()
                .any(|(prev_t, _)| *prev_t == target)
            {
                return false;
            }
            self.recent_alert_targets.push_back((target, now));
        }
        self.last_alert_toast_at = Some(now);
        self.pending_notif_fallback_gen = self.pending_notif_fallback_gen.wrapping_add(1);
        true
    }

    /// 监听并消费后台 MessageBus 实时推送事件。
    fn listen_message_bus_events(
        &self,
        mut rx: mpsc::UnboundedReceiver<MessageBusEvent>,
        cx: &mut Context<Self>,
    ) {
        cx.spawn(async move |this, cx| {
            while let Some(ev) = rx.next().await {
                let res = this.update(cx, |view, cx| {
                    view.handle_message_bus_event(ev, cx);
                });
                if res.is_err() {
                    break;
                }
            }
        })
        .detach();
    }

    fn message_bus_event_matches_current(&self, ev: &MessageBusEvent) -> bool {
        message_bus_event_matches_session(
            ev,
            self.active_site,
            self.session_gen,
            self.current_user.as_ref().map(|u| u.id),
        )
    }

    fn resolve_post_number_for_alert(
        &self,
        topic_id: u64,
        post_id: Option<u64>,
        explicit_post_no: Option<u32>,
    ) -> Option<u32> {
        if let Some(pno) = explicit_post_no.filter(|&n| n > 0) {
            return Some(pno);
        }
        let pid = post_id.filter(|&id| id > 0)?;
        let cur_id = self.current_identity_key();
        self.detail
            .as_ref()
            .filter(|d| d.data.id == topic_id && self.detail_identity == Some(cur_id))
            .or_else(|| self.cached_topic_detail(topic_id))
            .and_then(|d| d.rendered_posts.iter().find(|rp| rp.post.id == pid))
            .map(|rp| rp.post.post_number)
    }

    fn handle_message_bus_event(&mut self, ev: MessageBusEvent, cx: &mut Context<Self>) {
        if self.account_switch_in_flight {
            if (ev.channel.starts_with("/notification-alert/")
                || ev.channel.starts_with("/notification/"))
                && let Some(ref mut parked) = self.parked_switch_state
                && message_bus_event_matches_session(
                    &ev,
                    parked.prev_identity.site,
                    parked.prev_identity.session_gen,
                    parked.prev_identity.user_id,
                )
                && parked.stashed_mb_events.len() < 32
            {
                parked.stashed_mb_events.push(ev);
            }
            return;
        }
        if !self.message_bus_event_matches_current(&ev) {
            return;
        }
        if let Some(uid_str) = ev.channel.strip_prefix("/notification-alert/") {
            let Some(cur_user) = self.current_user.as_ref() else {
                return;
            };
            let Ok(ch_uid) = uid_str.parse::<u64>() else {
                return;
            };
            if ch_uid == 0 || ch_uid != cur_user.id {
                return;
            }
            if let Some(alert) = parse_notification_alert_payload(&ev.data) {
                let account_uid = Some(cur_user.id);
                let (url_tid, url_pno) = alert
                    .post_url
                    .as_deref()
                    .and_then(|url| extract_internal_topic_id(url, self.site_origin()))
                    .map(|(t, p)| (Some(t), p))
                    .unwrap_or((None, None));
                let target_tid = alert.topic_id.filter(|&id| id > 0).or(url_tid);
                let resolved_pno = match target_tid {
                    Some(tid) => self.resolve_post_number_for_alert(
                        tid,
                        alert.post_id,
                        alert.post_number.filter(|&n| n > 0).or(url_pno),
                    ),
                    None => alert.post_number.filter(|&n| n > 0).or(url_pno),
                };
                let mut effective_alert = alert.clone();
                if effective_alert.topic_id.is_none() {
                    effective_alert.topic_id = target_tid;
                }
                if effective_alert.post_number.is_none() {
                    effective_alert.post_number = resolved_pno;
                }

                let target_key = (target_tid, resolved_pno);
                if self.record_alert_toast_dedup(effective_alert.notification_id, target_key) {
                    let (title, body, launch_uri) = build_alert_toast_content(
                        self.active_site,
                        self.site_origin(),
                        &effective_alert,
                        account_uid,
                    );
                    self.show_notice(format!("{title} · {body}"), cx);
                    self.maybe_send_windows_toast_with_launch(false, title, body, launch_uri);
                }
            }
            if self.notifications_panel.open {
                self.load_notifications(cx);
            } else {
                self.schedule_silent_notifications_refresh(cx);
                cx.notify();
            }
            return;
        }

        if let Some(uid_str) = ev.channel.strip_prefix("/notification/") {
            let Some(cur_user) = self.current_user.as_ref() else {
                return;
            };
            let Ok(ch_uid) = uid_str.parse::<u64>() else {
                return;
            };
            if ch_uid == 0 || ch_uid != cur_user.id {
                return;
            }
            let expected_uid = Some(cur_user.id);
            let prev = self.unread_notifications_count;
            let next_unread = compute_unread_notifications_from_bus(&ev.data, prev);
            self.unread_notifications_count = next_unread;
            if let Some(user) = self.current_user.as_mut() {
                if let Some(u) = ev
                    .data
                    .get("unread_notifications")
                    .and_then(|v| v.as_u64())
                    .map(|v| v as u32)
                {
                    user.unread_notifications = u;
                }
                if let Some(hp) = ev
                    .data
                    .get("unread_high_priority_notifications")
                    .or_else(|| ev.data.get("unread_high_priority"))
                    .and_then(|v| v.as_u64())
                    .map(|v| v as u32)
                {
                    user.unread_high_priority_notifications = hp;
                }
            }
            if self.unread_notifications_count > prev {
                self.show_notice("收到新的社区通知，点击左侧铃铛图标查看", cx);
                let alert_just_sent = self
                    .last_alert_toast_at
                    .is_some_and(|t| t.elapsed() < Duration::from_secs(3));
                if !alert_just_sent {
                    let delta = self.unread_notifications_count - prev;
                    let total_unread = self.unread_notifications_count;
                    self.pending_notif_fallback_gen =
                        self.pending_notif_fallback_gen.wrapping_add(1);
                    let fallback_gen = self.pending_notif_fallback_gen;
                    let expected_site = self.active_site;
                    let expected_switch_gen = self.site_switch_gen;
                    let expected_identity = self.current_identity_key();

                    cx.spawn(async move |this, cx| {
                        // 等待短合并窗口，以便同批次 `/notification-alert/{uid}` 先行接管精准弹窗
                        cx.background_executor()
                            .timer(Duration::from_millis(450))
                            .await;

                        let _ = this.update(cx, |view, cx| {
                            if view.site_switch_gen != expected_switch_gen
                                || view.account_switch_in_flight
                                || view.current_identity_key() != expected_identity
                                || view.pending_notif_fallback_gen != fallback_gen
                                || view
                                    .last_alert_toast_at
                                    .is_some_and(|t| t.elapsed() < Duration::from_secs(3))
                                || !view.app_settings.windows_toast_enabled
                                || !view.app_settings.windows_toast_for_notifications
                            {
                                return;
                            }

                            // 计数通道不猜具体楼层：仅生成当前账号的通知中心面板深链
                            let toast_title = format!("{} · 社区新通知", expected_site.display_name());
                            let toast_body = if delta > 1 {
                                format!(
                                    "您有 {delta} 条新提醒（当前共 {total_unread} 条未读），点击查看通知中心"
                                )
                            } else {
                                format!(
                                    "您收到 1 条新社区提醒（当前共 {total_unread} 条未读），点击查看通知中心"
                                )
                            };
                            let launch_uri =
                                build_notifications_panel_deeplink(expected_site, expected_uid).ok();
                            view.maybe_send_windows_toast_with_launch(
                                false,
                                toast_title,
                                toast_body,
                                launch_uri,
                            );
                            cx.notify();
                        });
                    })
                    .detach();
                }
            }
            if self.notifications_panel.open {
                self.load_notifications(cx);
            } else {
                if next_unread != prev {
                    self.schedule_silent_notifications_refresh(cx);
                }
                cx.notify();
            }
            return;
        }

        if let Some(tid_str) = ev.channel.strip_prefix("/chat/")
            && let Ok(cid) = tid_str.parse::<u64>()
        {
            if self.current_user.is_none() {
                return;
            }
            self.handle_chat_message_bus_event(cid, &ev.data, cx);
            return;
        }

        if let Some(tid_str) = ev.channel.strip_prefix("/topic/")
            && let Ok(tid) = tid_str.parse::<u64>()
            && self.selected_topic_id == Some(tid)
        {
            if !self.app_settings.auto_fetch_topic_updates {
                return;
            }
            let kind = ev.data.get("type").and_then(|v| v.as_str()).unwrap_or("");
            if matches!(kind, "created" | "revised")
                && let Some(post_id) = ev.data.get("id").and_then(|v| v.as_u64())
            {
                let already_loaded = self
                    .detail
                    .as_ref()
                    .is_some_and(|d| d.loaded_post_ids.contains(&post_id));
                if kind == "revised" || !already_loaded {
                    let is_new_post = kind == "created";
                    match &mut self.pending_live_posts {
                        Some((pending_tid, ids, has_created)) if *pending_tid == tid => {
                            if !ids.contains(&post_id) {
                                ids.push(post_id);
                            }
                            *has_created |= is_new_post;
                        }
                        slot => {
                            *slot = Some((tid, vec![post_id], is_new_post));
                        }
                    }
                    self.live_post_batch_gen = self.live_post_batch_gen.wrapping_add(1);
                    let batch_gen = self.live_post_batch_gen;
                    let expected_switch_gen = self.site_switch_gen;
                    let expected_identity = self.current_identity_key();
                    let expected_detail_gen = self.committed_detail_gen;
                    let client = self.client.pinned_to_current_session();
                    let tokio_rt = self.tokio_rt.clone();
                    cx.spawn(async move |this, cx| {
                        cx.background_executor()
                            .timer(Duration::from_secs(2))
                            .await;
                        let batch_info = this
                            .update(cx, |view, _| {
                                if view.site_switch_gen != expected_switch_gen
                                    || view.account_switch_in_flight
                                    || view.current_identity_key() != expected_identity
                                    || view.committed_detail_gen != expected_detail_gen
                                    || view.live_post_batch_gen != batch_gen
                                    || view.selected_topic_id != Some(tid)
                                {
                                    return None;
                                }
                                view.pending_live_posts
                                    .take()
                                    .filter(|(t, ids, _)| *t == tid && !ids.is_empty())
                                    .map(|(_, ids, batch_has_created)| (ids, batch_has_created))
                            })
                            .ok()
                            .flatten();
                        let Some((ids, batch_has_created)) = batch_info else {
                            return;
                        };
                        let res = spawn_tokio(&tokio_rt, async move {
                            client.fetch_posts_by_ids(tid, &ids).await
                        })
                        .await
                        .unwrap_or_else(|e| Err(DiscourseError::Network(e.to_string())));

                        if let Ok(posts) = res {
                            let _ = this.update(cx, |view, cx| {
                                if view.site_switch_gen != expected_switch_gen
                                    || view.account_switch_in_flight
                                    || view.current_identity_key() != expected_identity
                                    || view.committed_detail_gen != expected_detail_gen
                                    || view.selected_topic_id != Some(tid)
                                    || view.detail_identity != Some(expected_identity)
                                {
                                    return;
                                }
                                let origin = view.site_origin();
                                let mut snapshot_to_cache = None;
                                let mut added_contiguous_new = false;
                                let mut needs_stream_sync = false;
                                if let Some(active) = view.detail.as_mut()
                                    && active.data.id == tid
                                {
                                    let (_, inserted_tail) = active.apply_realtime_posts_batch(
                                        posts,
                                        batch_has_created,
                                        origin,
                                    );
                                    added_contiguous_new = inserted_tail;
                                    needs_stream_sync =
                                        !inserted_tail && active.pending_realtime_tail_post_number.is_some();
                                    snapshot_to_cache = Some(active.clone());
                                }
                                if let Some(snapshot) = snapshot_to_cache {
                                    view.cache_topic_detail(&snapshot);
                                    if needs_stream_sync {
                                        view.sync_topic_stream_after_realtime_gap(tid, cx);
                                    }
                                    if added_contiguous_new {
                                        view.show_notice("当前话题刚刚收到新回复", cx);
                                    } else if batch_has_created {
                                        view.show_notice(
                                            "当前话题有新回复，正在后台同步最新楼层目录",
                                            cx,
                                        );
                                    } else {
                                        cx.notify();
                                    }
                                }
                            });
                        }
                    })
                    .detach();
                }
            }
        }
    }

    // ---------- Stage 3：发帖 / 回复 / 编辑与草稿防抖 ----------

    fn reset_composer_draft_tracking(&mut self) {
        self.composer_draft_gen = self.composer_draft_gen.wrapping_add(1);
        self.active_composer_submission_id = None;
        self.last_saved_draft_fingerprint = None;
        self.last_draft_saved_at = None;
        self.in_flight_composer_draft_save_seq = None;
        self.pending_draft_resave = false;
        self.composer_draft_in_flight = false;
        self.composer_body_slot_height.set(None);
    }

    fn has_in_flight_submit_for_draft_key(
        &self,
        site: ForumSite,
        uid: Option<u64>,
        draft_key: &str,
    ) -> bool {
        !draft_key.is_empty()
            && self
                .in_flight_submit_draft_keys
                .get(&(site, uid, draft_key.to_string()))
                .copied()
                .unwrap_or(0)
                > 0
    }

    fn increment_in_flight_submit_draft_key(
        &mut self,
        site: ForumSite,
        uid: Option<u64>,
        draft_key: &str,
    ) {
        if draft_key.is_empty() {
            return;
        }
        let slot = self
            .in_flight_submit_draft_keys
            .entry((site, uid, draft_key.to_string()))
            .or_insert(0);
        *slot = slot.saturating_add(1);
    }

    fn decrement_in_flight_submit_draft_key(
        &mut self,
        site: ForumSite,
        uid: Option<u64>,
        draft_key: &str,
    ) {
        if draft_key.is_empty() {
            return;
        }
        let key = (site, uid, draft_key.to_string());
        if let Some(count) = self.in_flight_submit_draft_keys.get_mut(&key) {
            if *count <= 1 {
                self.in_flight_submit_draft_keys.remove(&key);
            } else {
                *count -= 1;
            }
        }
    }

    fn has_in_flight_submit_for_active_composer_draft(&self) -> bool {
        let Some(comp) = self.composer.as_ref() else {
            return false;
        };
        if comp.draft_key.is_empty() || matches!(comp.mode, ComposerMode::EditPost { .. }) {
            return false;
        }
        let uid = self.current_user.as_ref().map(|u| u.id);
        self.has_in_flight_submit_for_draft_key(self.active_site, uid, &comp.draft_key)
    }

    fn has_in_flight_save_for_active_composer_draft(&self) -> bool {
        if self.composer_draft_in_flight {
            return true;
        }
        let Some(comp) = self.composer.as_ref() else {
            return false;
        };
        if comp.draft_key.is_empty() || matches!(comp.mode, ComposerMode::EditPost { .. }) {
            return false;
        }
        let uid = self.current_user.as_ref().map(|u| u.id);
        self.in_flight_draft_keys
            .contains_key(&(self.active_site, uid, comp.draft_key.clone()))
    }

    fn schedule_or_run_pending_draft_resave(&mut self, cx: &mut Context<Self>) {
        if !self.app_settings.composer_auto_save_draft
            || self.account_switch_in_flight
            || self.client.is_cf_or_rate_limited()
            || self.has_in_flight_submit_for_active_composer_draft()
            || self.has_in_flight_save_for_active_composer_draft()
        {
            return;
        }
        let Some((dkey, djson, _)) = self.build_composer_draft_payload(cx) else {
            return;
        };
        let fp = draft_fingerprint(&dkey, &djson);
        if self.last_saved_draft_fingerprint.as_deref() == Some(fp.as_str()) {
            return;
        }
        if let Some(last_at) = self.last_draft_saved_at {
            let elapsed = last_at.elapsed();
            let min_gap = Duration::from_secs(15);
            if elapsed < min_gap {
                let rem = min_gap - elapsed;
                self.composer_draft_gen = self.composer_draft_gen.wrapping_add(1);
                let ticket = self.composer_draft_gen;
                if let Some(c) = self.composer.as_mut() {
                    c.draft_status = Some(format!(
                        "草稿冷却节流中（{} 秒后同步）...",
                        rem.as_secs().max(1)
                    ));
                    cx.notify();
                }
                cx.spawn(async move |this, cx| {
                    cx.background_executor().timer(rem).await;
                    let _ = this.update(cx, |view, cx| {
                        if view.composer_draft_gen == ticket
                            && !view.account_switch_in_flight
                            && view.app_settings.composer_auto_save_draft
                        {
                            view.save_composer_draft_now(false, cx);
                        }
                    });
                })
                .detach();
                return;
            }
        }
        self.save_composer_draft_now(false, cx);
    }

    fn propagate_settled_draft_sequence_for_scope(
        &mut self,
        ctx: &ComposerSubmissionContext,
        next_seq: u32,
        same_instance_kept_edits: bool,
        status_hint: Option<&str>,
    ) {
        if ctx.draft_key.is_empty() {
            return;
        }
        let target_identity = SessionIdentityKey {
            site: ctx.site,
            session_gen: ctx.session_gen,
            user_id: ctx.author_user_id,
        };
        if self.active_site == ctx.site
            && !self.account_switch_in_flight
            && self.current_identity_key() == target_identity
            && let Some(c) = self.composer.as_mut()
        {
            let _ = apply_settled_submission_draft_sequence(
                c,
                &ctx.draft_key,
                ctx.composer_instance_id,
                next_seq,
                same_instance_kept_edits,
                status_hint,
            );
        }
        if let Some(ref mut parked) = self.parked_switch_state
            && parked.prev_identity == target_identity
            && let Some(c) = parked.composer.as_mut()
        {
            let _ = apply_settled_submission_draft_sequence(
                c,
                &ctx.draft_key,
                ctx.composer_instance_id,
                next_seq,
                same_instance_kept_edits,
                status_hint,
            );
        }
        if let Some(tid) = ctx.draft_key.strip_prefix("topic_").and_then(|s| s.parse::<u64>().ok()) {
            if self.detail_identity == Some(target_identity)
                && let Some(active) = self.detail.as_mut().filter(|d| d.data.id == tid)
            {
                active.data.draft_sequence = active.data.draft_sequence.max(next_seq);
            }
            if let Some(cached) = self.topic_detail_cache.get_mut(&tid)
                && cached.owner_identity == Some(target_identity)
            {
                cached.data.draft_sequence = cached.data.draft_sequence.max(next_seq);
            }
        }
    }

    fn next_composer_instance_id(&mut self) -> u64 {
        self.composer_instance_seq = self.composer_instance_seq.wrapping_add(1).max(1);
        self.composer_instance_seq
    }

    fn bump_composer_content_version(&mut self) {
        if let Some(comp) = self.composer.as_mut() {
            comp.content_version = comp.content_version.wrapping_add(1).max(1);
        }
    }

    fn bump_draft_key_op_seq(
        &mut self,
        site: ForumSite,
        user_id: Option<u64>,
        draft_key: &str,
    ) -> u64 {
        self.draft_key_op_counter = self.draft_key_op_counter.wrapping_add(1).max(1);
        let next = self.draft_key_op_counter;
        if !draft_key.is_empty() {
            self.draft_key_op_seq
                .insert((site, user_id, draft_key.to_string()), next);
        }
        next
    }

    fn latest_draft_key_op_seq(
        &self,
        site: ForumSite,
        user_id: Option<u64>,
        draft_key: &str,
    ) -> u64 {
        self.draft_key_op_seq
            .get(&(site, user_id, draft_key.to_string()))
            .copied()
            .unwrap_or(0)
    }

    fn current_session_uncertain_keys(&self) -> Vec<UncertainSubmissionKey> {
        let active_uid = self.current_user.as_ref().map(|u| u.id);
        let mut keys: Vec<(u64, UncertainSubmissionKey)> = self
            .uncertain_submissions
            .iter()
            .filter(|(_, state)| {
                state.ctx.site == self.active_site
                    && state.ctx.session_gen == self.session_gen
                    && state.ctx.author_user_id == active_uid
            })
            .map(|(k, state)| (state.ctx.submission_id, k.clone()))
            .collect();
        keys.sort_by_key(|(sub_id, _)| *sub_id);
        keys.into_iter().map(|(_, k)| k).collect()
    }

    fn active_uncertain_submission_key(&self) -> Option<UncertainSubmissionKey> {
        let active_uid = self.current_user.as_ref().map(|u| u.id);
        if let Some(ref selected) = self.selected_uncertain_key
            && let Some(state) = self.uncertain_submissions.get(selected)
            && state.ctx.site == self.active_site
            && state.ctx.session_gen == self.session_gen
            && state.ctx.author_user_id == active_uid
        {
            return Some(selected.clone());
        }
        if let Some(comp) = &self.composer {
            let comp_key: UncertainSubmissionKey =
                (self.active_site, active_uid, comp.mode.target_key());
            if let Some(state) = self.uncertain_submissions.get(&comp_key)
                && state.ctx.site == self.active_site
                && state.ctx.session_gen == self.session_gen
                && state.ctx.author_user_id == active_uid
            {
                return Some(comp_key);
            }
        }
        if let Some(tid) = self.selected_topic_id
            && let Some((k, _)) = self
                .uncertain_submissions
                .iter()
                .filter(|(_, state)| {
                    state.ctx.site == self.active_site
                        && state.ctx.session_gen == self.session_gen
                        && state.ctx.author_user_id == active_uid
                        && state.ctx.topic_id == Some(tid)
                })
                .max_by_key(|(_, state)| state.ctx.submission_id)
        {
            return Some(k.clone());
        }
        self.uncertain_submissions
            .iter()
            .filter(|(_, state)| {
                state.ctx.site == self.active_site
                    && state.ctx.session_gen == self.session_gen
                    && state.ctx.author_user_id == active_uid
            })
            .max_by_key(|(_, state)| state.ctx.submission_id)
            .map(|(k, _)| k.clone())
    }

    pub(crate) fn has_pending_uncertain_for_composer(&self) -> Option<&UncertainSubmissionState> {
        let comp = self.composer.as_ref()?;
        let active_uid = self.current_user.as_ref().map(|u| u.id);
        let key: UncertainSubmissionKey = (self.active_site, active_uid, comp.mode.target_key());
        let state = self.uncertain_submissions.get(&key)?;
        if submission_matches_composer_target(
            state.ctx.site,
            state.ctx.session_gen,
            state.ctx.author_user_id,
            &state.ctx.mode,
            state.ctx.composer_instance_id,
            self.active_site,
            self.session_gen,
            active_uid,
            &comp.mode,
            comp.instance_id,
        ) {
            Some(state)
        } else {
            None
        }
    }

    pub(crate) fn open_new_topic_composer(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.require_login("发布新话题", cx) {
            return;
        }
        let default_cat = self
            .selected_category_id
            .or_else(|| self.ordered_categories.first().map(|c| c.category.id));
        self.close_floating_overlays_only();
        self.composer_minimized = false;
        self.reset_composer_draft_tracking();
        let instance_id = self.next_composer_instance_id();
        self.composer_title_input
            .update(cx, |s, cx| s.set_value("", window, cx));
        self.composer_tags_input
            .update(cx, |s, cx| s.set_value("", window, cx));
        self.composer_body_input
            .update(cx, |s, cx| s.set_value("", window, cx));
        let active_uid = self.current_user.as_ref().map(|u| u.id);
        let ledger_seq = self
            .latest_cloud_draft_by_key
            .get(&(self.active_site, active_uid, "new_topic".to_string()))
            .map(|e| e.sequence)
            .unwrap_or(0);
        self.composer = Some(ComposerState {
            instance_id,
            content_version: 1,
            draft_saved_content_version: None,
            mode: ComposerMode::NewTopic,
            preview_mode: false,
            submitting: false,
            draft_key: "new_topic".to_string(),
            draft_sequence: ledger_seq,
            draft_conflict: false,
            draft_status: None,
            selected_category_id: default_cat,
            uploading_count: 0,
            emoji_picker_open: false,
            autocomplete: None,
            autocomplete_req_gen: 0,
        });
        let handle = self.composer_title_input.read(cx).focus_handle(cx);
        handle.focus(window, cx);
        cx.notify();
    }

    pub(crate) fn open_reply_composer(
        &mut self,
        reply_to_post_number: Option<u32>,
        reply_to_username: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.require_login("发表回复", cx) {
            return;
        }
        let Some(active) = &self.detail else {
            return;
        };
        let topic_id = active.data.id;
        let topic_title = active.data.title.clone();
        let draft_seq = active.data.draft_sequence;

        self.close_floating_overlays_only();
        self.composer_minimized = false;
        self.reset_composer_draft_tracking();
        let instance_id = self.next_composer_instance_id();
        self.composer_body_input
            .update(cx, |s, cx| s.set_value("", window, cx));
        let draft_key = format!("topic_{topic_id}");
        let active_uid = self.current_user.as_ref().map(|u| u.id);
        let ledger_seq = self
            .latest_cloud_draft_by_key
            .get(&(self.active_site, active_uid, draft_key.clone()))
            .map(|e| e.sequence)
            .unwrap_or(0);
        self.composer = Some(ComposerState {
            instance_id,
            content_version: 1,
            draft_saved_content_version: None,
            mode: ComposerMode::Reply {
                topic_id,
                topic_title,
                reply_to_post_number,
                reply_to_username,
            },
            preview_mode: false,
            submitting: false,
            draft_key,
            draft_sequence: draft_seq.max(ledger_seq),
            draft_conflict: false,
            draft_status: None,
            selected_category_id: None,
            uploading_count: 0,
            emoji_picker_open: false,
            autocomplete: None,
            autocomplete_req_gen: 0,
        });
        let handle = self.composer_body_input.read(cx).focus_handle(cx);
        handle.focus(window, cx);
        cx.notify();
    }

    pub(crate) fn ensure_topic_reply_composer_open(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(active) = &self.detail else {
            return false;
        };
        let topic_id = active.data.id;
        let already_replying_topic = matches!(
            &self.composer,
            Some(c) if matches!(c.mode, ComposerMode::Reply { topic_id: cid, .. } if cid == topic_id)
        );
        if already_replying_topic {
            self.composer_minimized = false;
            return true;
        }
        self.open_reply_composer(None, None, window, cx);
        matches!(
            &self.composer,
            Some(c) if matches!(c.mode, ComposerMode::Reply { topic_id: cid, .. } if cid == topic_id)
        )
    }

    pub(crate) fn open_edit_post_composer(
        &mut self,
        post_id: u64,
        post_number: u32,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.require_login("编辑楼层", cx) {
            return;
        }
        let Some(active) = &self.detail else {
            return;
        };
        let topic_id = active.data.id;
        let cached_raw = active
            .rendered_posts
            .iter()
            .find(|rp| rp.post.id == post_id)
            .and_then(|rp| rp.post.raw.clone());

        self.close_floating_overlays_only();
        self.composer_minimized = false;
        self.reset_composer_draft_tracking();
        let instance_id = self.next_composer_instance_id();
        self.composer_body_input.update(cx, |s, cx| {
            s.set_value(cached_raw.as_deref().unwrap_or(""), window, cx)
        });
        self.composer = Some(ComposerState {
            instance_id,
            content_version: 1,
            draft_saved_content_version: None,
            mode: ComposerMode::EditPost {
                topic_id,
                post_id,
                post_number,
            },
            preview_mode: false,
            submitting: false,
            draft_key: String::new(),
            draft_sequence: 0,
            draft_conflict: false,
            draft_status: Some(if cached_raw.is_some() {
                "已载入源码，支持编辑保存".to_string()
            } else {
                "正在拉取该楼层 Markdown 源码...".to_string()
            }),
            selected_category_id: None,
            uploading_count: 0,
            emoji_picker_open: false,
            autocomplete: None,
            autocomplete_req_gen: 0,
        });
        let handle = self.composer_body_input.read(cx).focus_handle(cx);
        handle.focus(window, cx);
        cx.notify();

        if cached_raw.is_none() {
            let client = self.client.pinned_to_current_session();
            let tokio_rt = self.tokio_rt.clone();
            let req_gen = self.composer_draft_gen;
            let expected_site = self.active_site;
            let expected_switch_gen = self.site_switch_gen;
            let expected_identity = self.current_identity_key();
            let body_entity = self.composer_body_input.clone();
            let win_handle = window.window_handle();
            cx.spawn(async move |this, cx| {
                let res = spawn_tokio(&tokio_rt, async move { client.fetch_post_raw(post_id).await })
                    .await
                    .unwrap_or_else(|e| Err(DiscourseError::Network(e.to_string())));

                let _ = cx.update_window(win_handle, |_, window, cx| {
                    let _ = this.update(cx, |view, cx| {
                        if view.composer_draft_gen != req_gen
                            || view.active_site != expected_site
                            || view.site_switch_gen != expected_switch_gen
                            || view.account_switch_in_flight
                            || view.current_identity_key() != expected_identity
                        {
                            return;
                        }
                        if let Some(comp) = view.composer.as_mut()
                            && comp.instance_id == instance_id
                            && matches!(comp.mode, ComposerMode::EditPost { post_id: pid, .. } if pid == post_id)
                        {
                            match res {
                                Ok(raw) => {
                                    body_entity.update(cx, |s, cx| s.set_value(raw, window, cx));
                                    comp.content_version = comp.content_version.wrapping_add(1).max(1);
                                    comp.draft_status = Some("已同步原楼层 Markdown 源码".to_string());
                                }
                                Err(err) => {
                                    comp.draft_status = Some("拉取源码失败，可手动重写后保存".to_string());
                                    view.handle_discourse_error(&err, cx);
                                }
                            }
                            cx.notify();
                        }
                    });
                });
            })
            .detach();
        }
    }

    fn close_orphaned_topic_composer(&mut self, cx: &mut Context<Self>) {
        let should_close = self
            .composer
            .as_ref()
            .is_some_and(|comp| should_close_composer_for_tabs(&comp.mode, &self.open_tabs));
        if should_close {
            if self.app_settings.composer_auto_save_draft
                && !self.composer_draft_in_flight
                && !self.client.is_cf_or_rate_limited()
                && let Some((key, data, _)) = self.build_composer_draft_payload(cx)
                && self.last_saved_draft_fingerprint.as_deref()
                    != Some(draft_fingerprint(&key, &data).as_str())
            {
                self.save_composer_draft_now(false, cx);
            }
            self.composer = None;
            self.composer_minimized = false;
            self.composer_resize_drag = None;
            self.active_composer_submission_id = None;
            self.reset_composer_draft_tracking();
        }
    }

    pub(crate) fn close_composer(&mut self, cx: &mut Context<Self>) {
        if self.composer.take().is_some() {
            self.composer_minimized = false;
            self.composer_resize_drag = None;
            self.reset_composer_draft_tracking();
            cx.notify();
        }
    }

    pub(crate) fn toggle_composer_minimized(&mut self, cx: &mut Context<Self>) {
        if self.composer.is_some() {
            self.composer_minimized = !self.composer_minimized;
            self.composer_resize_drag = None;
            cx.notify();
        }
    }

    pub(crate) fn active_composer_dock_height(&self) -> f32 {
        match self.composer.as_ref().map(|c| &c.mode) {
            Some(ComposerMode::NewTopic) => self.new_topic_composer_height.clamp(320.0, 740.0),
            _ => self.reply_composer_height.clamp(210.0, 640.0),
        }
    }

    pub(crate) fn begin_composer_resize_drag(&mut self, start_y: f32, cx: &mut Context<Self>) {
        self.composer_resize_drag = Some((start_y, self.active_composer_dock_height()));
        cx.notify();
    }

    pub(crate) fn update_composer_resize_drag(&mut self, curr_y: f32, cx: &mut Context<Self>) {
        let Some((start_y, start_height)) = self.composer_resize_drag else {
            return;
        };
        let delta = start_y - curr_y;
        let is_new_topic = self
            .composer
            .as_ref()
            .is_some_and(|c| matches!(c.mode, ComposerMode::NewTopic));
        if is_new_topic {
            let next = (start_height + delta).clamp(320.0, 740.0);
            if (next - self.new_topic_composer_height).abs() >= 0.5 {
                self.new_topic_composer_height = next;
                cx.notify();
            }
        } else {
            let next = (start_height + delta).clamp(210.0, 640.0);
            if (next - self.reply_composer_height).abs() >= 0.5 {
                self.reply_composer_height = next;
                cx.notify();
            }
        }
    }

    pub(crate) fn end_composer_resize_drag(&mut self, cx: &mut Context<Self>) {
        if self.composer_resize_drag.take().is_some() {
            self.local_state.layout.new_topic_composer_height =
                self.new_topic_composer_height.round() as u32;
            self.local_state.layout.reply_composer_height =
                self.reply_composer_height.round() as u32;
            self.persist_local_state_async();
            cx.notify();
        }
    }

    pub(crate) fn toggle_composer_preview(&mut self, cx: &mut Context<Self>) {
        if let Some(comp) = self.composer.as_mut() {
            comp.preview_mode = !comp.preview_mode;
            cx.notify();
        }
    }

    pub(crate) fn select_composer_category(&mut self, category_id: u32, cx: &mut Context<Self>) {
        if let Some(comp) = self.composer.as_mut()
            && comp.selected_category_id != Some(category_id)
        {
            comp.selected_category_id = Some(category_id);
            comp.content_version = comp.content_version.wrapping_add(1).max(1);
            cx.notify();
        }
    }

    pub(crate) fn insert_markdown_snippet(
        &mut self,
        snippet: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let text = snippet.to_string();
        self.composer_body_input.update(cx, |state, cx| {
            state.insert(text, window, cx);
        });
        self.bump_composer_content_version();
        let handle = self.composer_body_input.read(cx).focus_handle(cx);
        handle.focus(window, cx);
    }

    pub(crate) fn toggle_composer_emoji_picker(&mut self, cx: &mut Context<Self>) {
        if let Some(comp) = self.composer.as_mut() {
            comp.emoji_picker_open = !comp.emoji_picker_open;
            cx.notify();
        }
    }

    /// 用 `prefix` / `suffix` 包裹当前选区；若无选区则插入带占位符的模板文本。
    pub(crate) fn wrap_composer_selection(
        &mut self,
        prefix: &str,
        suffix: &str,
        placeholder: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let p = prefix.to_string();
        let s = suffix.to_string();
        let ph = placeholder.to_string();
        self.composer_body_input.update(cx, |state, cx| {
            let range = state.selected_range();
            let current = state.value();
            if !range.is_empty()
                && let Some(selected) = current.get(range)
                && !selected.is_empty()
            {
                state.replace(format!("{p}{selected}{s}"), window, cx);
            } else {
                state.insert(format!("{p}{ph}{s}"), window, cx);
            }
        });
        self.bump_composer_content_version();
        let handle = self.composer_body_input.read(cx).focus_handle(cx);
        handle.focus(window, cx);
    }

    /// 计算当前编辑模式下的 `(正文最小字数, 正文最大字数, 可选标题(最小, 最大))`。
    pub(crate) fn composer_length_requirements(&self) -> (usize, usize, Option<(usize, usize)>) {
        let Some(comp) = self.composer.as_ref() else {
            return (1, self.site_post_limits.max_post_length.max(1) as usize, None);
        };
        match &comp.mode {
            ComposerMode::NewTopic => {
                let cat = comp
                    .selected_category_id
                    .and_then(|cid| self.category_map.get(&cid));
                let (min_b, max_b) = resolve_composer_min_length(
                    ComposerLengthKind::NewTopic,
                    &self.site_post_limits,
                    cat,
                    self.user_premium_min_post_length,
                );
                let title_lim = resolve_topic_title_limits(false, &self.site_post_limits);
                (min_b, max_b, Some(title_lim))
            }
            ComposerMode::Reply { topic_id, .. } => {
                let cat_id = self
                    .detail
                    .as_ref()
                    .filter(|d| d.data.id == *topic_id)
                    .map(|d| d.data.category_id)
                    .or_else(|| {
                        self.topics
                            .iter()
                            .find(|t| t.id == *topic_id)
                            .map(|t| t.category_id)
                    });
                let cat = cat_id.and_then(|cid| self.category_map.get(&cid));
                let (min_b, max_b) = resolve_composer_min_length(
                    ComposerLengthKind::Reply,
                    &self.site_post_limits,
                    cat,
                    self.user_premium_min_post_length,
                );
                (min_b, max_b, None)
            }
            ComposerMode::EditPost {
                topic_id,
                post_number,
                ..
            } => {
                let cat_id = self
                    .detail
                    .as_ref()
                    .filter(|d| d.data.id == *topic_id)
                    .map(|d| d.data.category_id)
                    .or_else(|| {
                        self.topics
                            .iter()
                            .find(|t| t.id == *topic_id)
                            .map(|t| t.category_id)
                    });
                let cat = cat_id.and_then(|cid| self.category_map.get(&cid));
                let (min_b, max_b) = resolve_composer_min_length(
                    ComposerLengthKind::EditPost {
                        is_first_post: *post_number == 1,
                    },
                    &self.site_post_limits,
                    cat,
                    self.user_premium_min_post_length,
                );
                (min_b, max_b, None)
            }
        }
    }

    pub(crate) fn pick_and_upload_composer_files(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.require_login("上传图片或附件", cx) {
            return;
        }
        let rx = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: true,
            prompt: Some("选择要上传到帖子的图片或文件".into()),
        });
        let win_handle = window.window_handle();
        cx.spawn(async move |this, cx| {
            if let Ok(Ok(Some(paths))) = rx.await
                && !paths.is_empty()
            {
                let _ = cx.update_window(win_handle, |_, window, cx| {
                    let _ = this.update(cx, |view, cx| {
                        view.upload_composer_paths(paths, window, cx);
                    });
                });
            }
        })
        .detach();
    }

    pub(crate) fn handle_composer_paste(
        &mut self,
        item: &ClipboardItem,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let mut has_image = false;
        let mut pasted_images: Vec<(String, String, Vec<u8>)> = Vec::new();
        let mut pasted_paths: Vec<std::path::PathBuf> = Vec::new();

        for entry in item.entries() {
            match entry {
                ClipboardEntry::Image(img) => {
                    has_image = true;
                    let ext = img.format.extension();
                    let mime = img.format.mime_type().to_string();
                    let filename = format!("pasted-image.{ext}");
                    pasted_images.push((filename, mime, img.bytes.clone()));
                }
                ClipboardEntry::ExternalPaths(ext_paths) => {
                    for p in &ext_paths.0 {
                        pasted_paths.push(p.clone());
                    }
                }
                _ => {}
            }
        }

        if !has_image && pasted_paths.is_empty() {
            return false;
        }

        for (filename, mime, bytes) in pasted_images {
            self.upload_composer_bytes_with_placeholder(
                filename,
                Some(mime),
                bytes,
                window,
                cx,
            );
        }
        if !pasted_paths.is_empty() {
            self.upload_composer_paths(pasted_paths, window, cx);
        }
        true
    }

    pub(crate) fn handle_composer_drop_paths(
        &mut self,
        paths: &ExternalPaths,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.composer.is_none() || paths.0.is_empty() {
            return;
        }
        let collected: Vec<std::path::PathBuf> = paths.0.iter().cloned().collect();
        self.upload_composer_paths(collected, window, cx);
    }

    fn upload_composer_paths(
        &mut self,
        paths: Vec<std::path::PathBuf>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.require_login("上传图片或附件", cx) {
            return;
        }
        let tokio_rt = self.tokio_rt.clone();
        let win_handle = window.window_handle();
        cx.spawn(async move |this, cx| {
            let loaded = spawn_blocking_io(&tokio_rt, move || {
                let mut files = Vec::new();
                for path in paths {
                    let meta = std::fs::metadata(&path);
                    if !meta.as_ref().is_ok_and(|m| m.is_file()) {
                        continue;
                    }
                    let name = path
                        .file_name()
                        .and_then(|n| n.to_str())
                        .unwrap_or("attachment.bin")
                        .to_string();
                    match std::fs::read(&path) {
                        Ok(bytes) => files.push((name, bytes)),
                        Err(err) => {
                            return Err(format!("读取文件 {name} 失败: {err}"));
                        }
                    }
                }
                Ok(files)
            })
            .await;

            let _ = cx.update_window(win_handle, |_, window, cx| {
                let _ = this.update(cx, |view, cx| match loaded {
                    Ok(Ok(files)) => {
                        for (name, bytes) in files {
                            view.upload_composer_bytes_with_placeholder(name, None, bytes, window, cx);
                        }
                    }
                    Ok(Err(msg)) => view.show_error(msg, false, cx),
                    Err(err) => view.show_error(format!("读取文件失败: {err}"), false, cx),
                });
            });
        })
        .detach();
    }

    pub(crate) fn upload_composer_bytes_with_placeholder(
        &mut self,
        filename: String,
        explicit_mime: Option<String>,
        bytes: Vec<u8>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.composer.is_none() || !self.require_login("上传图片或附件", cx) {
            return;
        }
        let (mime, is_image) = guess_mime_and_image_flag(&filename, explicit_mime.as_deref());
        let allowed = &self.site_post_limits.authorized_extensions;
        if !allowed.is_empty() && !allowed.iter().any(|e| e == "*" || e.eq_ignore_ascii_case("all")) {
            let ext = filename
                .trim()
                .rsplit('.')
                .next()
                .unwrap_or("")
                .trim_start_matches('.')
                .to_ascii_lowercase();
            if ext.is_empty() || !allowed.iter().any(|e| e.trim_start_matches('.').eq_ignore_ascii_case(&ext)) {
                self.show_error(
                    format!("当前站点不支持上传该格式文件：{filename}"),
                    false,
                    cx,
                );
                return;
            }
        }
        let max_kb = if is_image {
            self.site_post_limits.max_image_size_kb
        } else {
            self.site_post_limits.max_attachment_size_kb
        };
        let max_bytes = (max_kb as usize).saturating_mul(1024);
        if max_bytes > 0 && bytes.len() > max_bytes {
            self.show_error(
                format!(
                    "{} 超过大小限制（最大 {} KB）",
                    filename, max_kb
                ),
                false,
                cx,
            );
            return;
        }

        self.upload_seq = self.upload_seq.wrapping_add(1);
        let token = self.upload_seq;
        let clean_name = filename.replace(['<', '>', '\n', '\r'], "_");
        let placeholder = format!("<!-- uploading:{token}:{clean_name} -->");

        if let Some(comp) = self.composer.as_mut() {
            comp.uploading_count = comp.uploading_count.saturating_add(1);
            comp.content_version = comp.content_version.wrapping_add(1).max(1);
        }
        let insert_snippet = format!("{placeholder}\n");
        self.composer_body_input.update(cx, |state, cx| {
            state.insert(insert_snippet, window, cx);
        });
        cx.notify();

        let expected_switch_gen = self.site_switch_gen;
        let expected_identity = self.current_identity_key();
        let expected_instance_id = self.composer.as_ref().map(|c| c.instance_id);
        let client = self.client.pinned_to_current_session();
        let tokio_rt = self.tokio_rt.clone();
        let win_handle = window.window_handle();
        let placeholder_clone = placeholder.clone();
        cx.spawn(async move |this, cx| {
            let res = spawn_tokio(&tokio_rt, async move {
                client.upload_composer_bytes(&filename, &mime, bytes).await
            })
            .await
            .unwrap_or_else(|e| Err(DiscourseError::Network(e.to_string())));

            let _ = cx.update_window(win_handle, |_, window, cx| {
                let _ = this.update(cx, |view, cx| {
                    let is_parked_match = view.account_switch_in_flight
                        && view.site_switch_gen == expected_switch_gen
                        && view
                            .parked_switch_state
                            .as_ref()
                            .is_some_and(|p| p.prev_identity == expected_identity);
                    if view.site_switch_gen != expected_switch_gen
                        || (!is_parked_match
                            && (view.account_switch_in_flight
                                || view.current_identity_key() != expected_identity))
                    {
                        return;
                    }
                    let replacement = match &res {
                        Ok(uploaded) => uploaded.to_markdown(),
                        Err(_) => String::new(),
                    };
                    if is_parked_match {
                        if let Some(ref mut parked) = view.parked_switch_state
                            && expected_instance_id.is_some()
                            && parked
                                .composer
                                .as_ref()
                                .is_some_and(|c| Some(c.instance_id) == expected_instance_id)
                        {
                            if let Some(comp) = parked.composer.as_mut() {
                                comp.uploading_count = comp.uploading_count.saturating_sub(1);
                                comp.content_version = comp.content_version.wrapping_add(1).max(1);
                            }
                            parked.pending_upload_replacements.push((
                                expected_instance_id,
                                placeholder_clone,
                                replacement,
                            ));
                            let notice = match &res {
                                Ok(uploaded) => {
                                    format!("已上传并插入：{}", uploaded.original_filename)
                                }
                                Err(err) if err.is_write_outcome_uncertain() => {
                                    "附件/图片上传结果未知（连接中断或超时），已停止自动重传，请确认后手动重试".to_string()
                                }
                                Err(err) => format!("附件上传失败: {err}"),
                            };
                            parked.settled_notices.push(notice);
                        }
                        return;
                    }
                    let same_composer = view
                        .composer
                        .as_ref()
                        .map(|c| c.instance_id)
                        == expected_instance_id
                        && expected_instance_id.is_some();
                    if same_composer {
                        if let Some(comp) = view.composer.as_mut() {
                            comp.uploading_count = comp.uploading_count.saturating_sub(1);
                        }
                        view.replace_composer_placeholder(&placeholder_clone, &replacement, window, cx);
                    }
                    match res {
                        Ok(uploaded) => {
                            view.show_notice(
                                format!("已上传并插入：{}", uploaded.original_filename),
                                cx,
                            );
                        }
                        Err(err) => {
                            if err.is_write_outcome_uncertain() {
                                view.show_error(
                                    "附件/图片上传结果未知（连接中断或超时），已停止自动重传，请确认后手动重试",
                                    false,
                                    cx,
                                );
                            } else {
                                view.handle_discourse_error(&err, cx);
                            }
                        }
                    }
                    cx.notify();
                });
            });
        })
        .detach();
    }

    fn replace_composer_placeholder(
        &mut self,
        placeholder: &str,
        replacement: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.composer_body_input.update(cx, |state, cx| {
            let current = state.value().to_string();
            let target_with_nl = format!("{placeholder}\n");
            let (match_idx, match_len, rep_owned) = if let Some(idx) = current.find(&target_with_nl)
            {
                if replacement.is_empty() {
                    (idx, target_with_nl.len(), String::new())
                } else {
                    (idx, target_with_nl.len(), format!("{replacement}\n"))
                }
            } else if let Some(idx) = current.find(placeholder) {
                (idx, placeholder.len(), replacement.to_string())
            } else {
                return;
            };

            let old_sel = state.selected_range();
            let old_cursor = old_sel.end;
            state.set_selected_range(match_idx..match_idx + match_len, cx);
            state.replace(rep_owned.clone(), window, cx);

            if old_cursor > match_idx + match_len {
                let delta = rep_owned.len() as isize - match_len as isize;
                let adjusted = ((old_cursor as isize) + delta).max(0) as usize;
                let max_bytes = state.value().len();
                let clamped = adjusted.min(max_bytes);
                state.set_selected_range(clamped..clamped, cx);
            }
        });
        self.bump_composer_content_version();
    }

    // ---------- 投票构建器与加密工具箱弹窗 ----------

    pub(crate) fn open_poll_dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.composer.is_none() {
            return;
        }
        self.poll_title_input
            .update(cx, |s, cx| s.set_value("", window, cx));
        self.poll_options_input
            .update(cx, |s, cx| s.set_value("选项 A\n选项 B\n", window, cx));
        self.poll_dialog = Some(PollDialogState {
            poll_type: "regular",
            results_mode: "always",
        });
        cx.notify();
    }

    pub(crate) fn close_poll_dialog(&mut self, cx: &mut Context<Self>) {
        if self.poll_dialog.take().is_some() {
            cx.notify();
        }
    }

    pub(crate) fn cycle_poll_type(&mut self, cx: &mut Context<Self>) {
        if let Some(d) = self.poll_dialog.as_mut() {
            d.poll_type = match d.poll_type {
                "regular" => "multiple",
                "multiple" => "number",
                _ => "regular",
            };
            cx.notify();
        }
    }

    pub(crate) fn cycle_poll_results_mode(&mut self, cx: &mut Context<Self>) {
        if let Some(d) = self.poll_dialog.as_mut() {
            d.results_mode = match d.results_mode {
                "always" => "on_vote",
                "on_vote" => "on_close",
                _ => "always",
            };
            cx.notify();
        }
    }

    pub(crate) fn submit_poll_dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(dialog) = self.poll_dialog.as_ref() else {
            return;
        };
        let poll_type = dialog.poll_type;
        let results_mode = dialog.results_mode;
        let title = self.poll_title_input.read(cx).value().to_string();
        let options_raw = self.poll_options_input.read(cx).value().to_string();
        let existing_body = self.composer_body_input.read(cx).value().to_string();

        match build_discourse_poll_markdown(&existing_body, poll_type, results_mode, &title, &options_raw) {
            Ok(bbcode) => {
                self.poll_dialog = None;
                self.insert_markdown_snippet(&format!("\n{bbcode}\n"), window, cx);
                self.show_notice("已插入投票 Markdown 语法", cx);
            }
            Err(msg) => {
                self.show_error(msg, false, cx);
            }
        }
    }

    pub(crate) fn open_crypto_dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.composer.is_none() {
            return;
        }
        let selected_text = {
            let state = self.composer_body_input.read(cx);
            let range = state.selected_range();
            let current = state.value();
            if !range.is_empty() {
                current.get(range).unwrap_or("").to_string()
            } else {
                String::new()
            }
        };
        self.crypto_text_input
            .update(cx, |s, cx| s.set_value(selected_text, window, cx));
        self.crypto_password_input
            .update(cx, |s, cx| s.set_value("", window, cx));
        self.crypto_dialog = Some(CryptoDialogState {
            algorithm: CryptoAlgorithmKind::Enc1Aes256Gcm,
            output_preview: String::new(),
            error_msg: None,
            include_hint: true,
        });
        cx.notify();
    }

    pub(crate) fn close_crypto_dialog(&mut self, cx: &mut Context<Self>) {
        if self.crypto_dialog.take().is_some() {
            cx.notify();
        }
    }

    pub(crate) fn select_crypto_algorithm(
        &mut self,
        algo: CryptoAlgorithmKind,
        cx: &mut Context<Self>,
    ) {
        if let Some(d) = self.crypto_dialog.as_mut() {
            d.algorithm = algo;
            d.error_msg = None;
            cx.notify();
        }
    }

    pub(crate) fn toggle_crypto_include_hint(&mut self, cx: &mut Context<Self>) {
        if let Some(d) = self.crypto_dialog.as_mut() {
            d.include_hint = !d.include_hint;
            cx.notify();
        }
    }

    pub(crate) fn preview_crypto_encrypt(&mut self, cx: &mut Context<Self>) {
        let Some(d) = self.crypto_dialog.as_mut() else {
            return;
        };
        let input = self.crypto_text_input.read(cx).value().to_string();
        if input.is_empty() {
            d.error_msg = Some("请输入需要加密或编码的原文".to_string());
            cx.notify();
            return;
        }
        let pw = self.crypto_password_input.read(cx).value().to_string();
        match encrypt_with_algorithm(d.algorithm, &input, &pw) {
            Ok(cipher) => {
                d.output_preview = cipher;
                d.error_msg = None;
            }
            Err(err) => {
                d.error_msg = Some(err);
            }
        }
        cx.notify();
    }

    pub(crate) fn preview_crypto_decrypt(&mut self, cx: &mut Context<Self>) {
        let Some(d) = self.crypto_dialog.as_mut() else {
            return;
        };
        let input = self.crypto_text_input.read(cx).value().to_string();
        if input.trim().is_empty() {
            d.error_msg = Some("请输入或粘贴需要解密的密文".to_string());
            cx.notify();
            return;
        }
        let pw = self.crypto_password_input.read(cx).value().to_string();
        match decrypt_with_algorithm(d.algorithm, &input, &pw) {
            Ok(plain) => {
                d.output_preview = plain;
                d.error_msg = None;
            }
            Err(err) => {
                d.error_msg = Some(err);
            }
        }
        cx.notify();
    }

    pub(crate) fn insert_crypto_into_composer(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(d) = self.crypto_dialog.as_mut() else {
            return;
        };
        let algo = d.algorithm;
        let include_hint = d.include_hint;
        let mut cipher = d.output_preview.trim().to_string();
        if cipher.is_empty() {
            let input = self.crypto_text_input.read(cx).value().to_string();
            if input.is_empty() {
                d.error_msg = Some("请输入要加密的内容".to_string());
                cx.notify();
                return;
            }
            let pw = self.crypto_password_input.read(cx).value().to_string();
            match encrypt_with_algorithm(algo, &input, &pw) {
                Ok(out) => cipher = out,
                Err(err) => {
                    d.error_msg = Some(err);
                    cx.notify();
                    return;
                }
            }
        }

        let formatted = if include_hint {
            format!("\n```\n{cipher}\n```\n> *使用 {} 加密*\n", algo.label())
        } else {
            format!("\n{cipher}\n")
        };
        self.crypto_dialog = None;
        self.insert_markdown_snippet(&formatted, window, cx);
        self.show_notice("已将加密结果插入编辑器", cx);
    }

    fn on_composer_input_event(
        &mut self,
        _state: &Entity<InputState>,
        event: &InputEvent,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if matches!(event, InputEvent::Change) {
            self.bump_composer_content_version();
            self.handle_composer_text_changed(cx);
        }
    }

    fn on_composer_body_input_event(
        &mut self,
        _state: &Entity<TextareaState>,
        event: &InputEvent,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if matches!(event, InputEvent::Change) {
            self.bump_composer_content_version();
            self.handle_composer_text_changed(cx);
            self.refresh_composer_autocomplete(cx);
        }
    }

    pub(crate) fn dismiss_composer_autocomplete(&mut self, cx: &mut Context<Self>) {
        if let Some(comp) = self.composer.as_mut()
            && comp.autocomplete.take().is_some()
        {
            comp.autocomplete_req_gen = comp.autocomplete_req_gen.wrapping_add(1);
            cx.notify();
        }
    }

    fn build_local_mention_candidates(&self, query: &str) -> Vec<AutocompleteCandidate> {
        let q = query.trim().to_ascii_lowercase();
        let mut seen = HashSet::new();
        let mut out = Vec::new();
        if let Some(active) = &self.detail {
            for rp in &active.rendered_posts {
                let uname = rp.post.username.trim();
                if uname.is_empty() {
                    continue;
                }
                let lower = uname.to_ascii_lowercase();
                let name_matches = rp
                    .post
                    .name
                    .as_deref()
                    .is_some_and(|n| n.to_ascii_lowercase().contains(&q));
                if !q.is_empty() && !lower.contains(&q) && !name_matches {
                    continue;
                }
                if !seen.insert(lower) {
                    continue;
                }
                out.push(AutocompleteCandidate {
                    kind: AutocompleteKind::Mention,
                    insert_text: format!("@{uname} "),
                    primary_label: format!("@{uname}"),
                    secondary_label: rp
                        .post
                        .name
                        .clone()
                        .filter(|n| !n.trim().is_empty() && !n.eq_ignore_ascii_case(uname)),
                    avatar_url: rp.post.avatar_url.clone(),
                    badge_color: None,
                    glyph: None,
                });
                if out.len() >= 6 {
                    break;
                }
            }
        }
        out
    }

    fn build_local_hashtag_candidates(&self, query: &str) -> Vec<AutocompleteCandidate> {
        let q = query.trim().to_ascii_lowercase();
        let mut seen = HashSet::new();
        let mut out = Vec::new();

        for oc in &self.ordered_categories {
            let cat = &oc.category;
            let name_lower = cat.name.to_ascii_lowercase();
            let slug_lower = cat.slug.to_ascii_lowercase();
            if !q.is_empty() && !name_lower.contains(&q) && !slug_lower.contains(&q) {
                continue;
            }
            let ref_slug = if let Some(pid) = cat.parent_category_id
                && let Some(parent) = self.category_map.get(&pid)
            {
                format!("{}:{}", parent.slug, cat.slug)
            } else {
                cat.slug.clone()
            };
            let key = format!("cat:{}", ref_slug.to_ascii_lowercase());
            if !seen.insert(key) {
                continue;
            }
            out.push(AutocompleteCandidate {
                kind: AutocompleteKind::Hashtag,
                insert_text: format!("#{ref_slug} "),
                primary_label: format!("#{ref_slug}"),
                secondary_label: Some(cat.name.clone()),
                avatar_url: None,
                badge_color: Some(cat.color.clone()),
                glyph: None,
            });
            if out.len() >= 5 {
                break;
            }
        }

        for tag in &self.top_tags {
            let tag_lower = tag.to_ascii_lowercase();
            if !q.is_empty() && !tag_lower.contains(&q) {
                continue;
            }
            let key = format!("tag:{tag_lower}");
            if !seen.insert(key) {
                continue;
            }
            out.push(AutocompleteCandidate {
                kind: AutocompleteKind::Hashtag,
                insert_text: format!("#{tag} "),
                primary_label: format!("#{tag}"),
                secondary_label: Some("标签".to_string()),
                avatar_url: None,
                badge_color: None,
                glyph: None,
            });
            if out.len() >= 8 {
                break;
            }
        }
        out
    }

    pub(crate) fn refresh_composer_autocomplete(&mut self, cx: &mut Context<Self>) {
        let (comp_ok, topic_id, category_id) = match &self.composer {
            Some(c) if !self.composer_minimized && !c.preview_mode => {
                let (tid, cid) = match &c.mode {
                    ComposerMode::NewTopic => (None, c.selected_category_id),
                    ComposerMode::Reply { topic_id, .. }
                    | ComposerMode::EditPost { topic_id, .. } => {
                        let cid = self
                            .detail
                            .as_ref()
                            .filter(|d| d.data.id == *topic_id)
                            .map(|d| d.data.category_id);
                        (Some(*topic_id), cid)
                    }
                };
                (true, tid, cid)
            }
            _ => (false, None, None),
        };
        if !comp_ok {
            if let Some(comp) = self.composer.as_mut()
                && comp.autocomplete.take().is_some()
            {
                comp.autocomplete_req_gen = comp.autocomplete_req_gen.wrapping_add(1);
                cx.notify();
            }
            return;
        }

        let (text, cursor) = {
            let input = self.composer_body_input.read(cx);
            (input.value().to_string(), input.cursor())
        };
        let Some(trigger) = detect_autocomplete_trigger(&text, cursor) else {
            if let Some(comp) = self.composer.as_mut()
                && comp.autocomplete.take().is_some()
            {
                comp.autocomplete_req_gen = comp.autocomplete_req_gen.wrapping_add(1);
                cx.notify();
            }
            return;
        };

        match trigger.kind {
            AutocompleteKind::Emoji => {
                let candidates = search_builtin_emojis(&trigger.query, 8);
                if let Some(comp) = self.composer.as_mut() {
                    comp.autocomplete_req_gen = comp.autocomplete_req_gen.wrapping_add(1);
                    if candidates.is_empty() {
                        comp.autocomplete = None;
                    } else {
                        comp.autocomplete = Some(ComposerAutocompleteState {
                            trigger,
                            candidates,
                            selected_index: 0,
                            loading: false,
                        });
                    }
                    cx.notify();
                }
            }
            AutocompleteKind::Mention => {
                let local = self.build_local_mention_candidates(&trigger.query);
                let query = trigger.query.clone();
                let req_gen = {
                    let Some(comp) = self.composer.as_mut() else {
                        return;
                    };
                    comp.autocomplete_req_gen = comp.autocomplete_req_gen.wrapping_add(1);
                    let rgen = comp.autocomplete_req_gen;
                    comp.autocomplete = Some(ComposerAutocompleteState {
                        trigger: trigger.clone(),
                        candidates: local.clone(),
                        selected_index: 0,
                        loading: true,
                    });
                    rgen
                };
                cx.notify();

                let client = self.client.clone();
                let tokio_rt = self.tokio_rt.clone();
                cx.spawn(async move |this, cx| {
                    cx.background_executor()
                        .timer(Duration::from_millis(180))
                        .await;
                    let still_valid = this
                        .update(cx, |view, _| {
                            view.composer
                                .as_ref()
                                .is_some_and(|c| c.autocomplete_req_gen == req_gen)
                        })
                        .unwrap_or(false);
                    if !still_valid {
                        return;
                    }
                    let res = spawn_tokio(&tokio_rt, async move {
                        client
                            .search_users_for_mention(&query, topic_id, category_id, 8)
                            .await
                    })
                    .await
                    .unwrap_or_else(|e| Err(DiscourseError::Network(e.to_string())));

                    let _ = this.update(cx, |view, cx| {
                        let Some(comp) = view.composer.as_mut() else {
                            return;
                        };
                        if comp.autocomplete_req_gen != req_gen {
                            return;
                        }
                        if let Some(ac) = comp.autocomplete.as_mut() {
                            ac.loading = false;
                            if let Ok((users, groups)) = res {
                                let mut merged = local;
                                let mut seen: HashSet<String> = merged
                                    .iter()
                                    .map(|c| c.primary_label.to_ascii_lowercase())
                                    .collect();
                                for u in users {
                                    let label = format!("@{}", u.username);
                                    if seen.insert(label.to_ascii_lowercase()) {
                                        merged.push(AutocompleteCandidate {
                                            kind: AutocompleteKind::Mention,
                                            insert_text: format!("{label} "),
                                            primary_label: label,
                                            secondary_label: u
                                                .name
                                                .filter(|n| !n.trim().is_empty()),
                                            avatar_url: u.avatar_url,
                                            badge_color: None,
                                            glyph: None,
                                        });
                                    }
                                    if merged.len() >= 8 {
                                        break;
                                    }
                                }
                                if merged.len() < 8 {
                                    for g in groups {
                                        let label = format!("@{}", g.name);
                                        if seen.insert(label.to_ascii_lowercase()) {
                                            merged.push(AutocompleteCandidate {
                                                kind: AutocompleteKind::Mention,
                                                insert_text: format!("{label} "),
                                                primary_label: label,
                                                secondary_label: g
                                                    .full_name
                                                    .filter(|n| !n.trim().is_empty())
                                                    .or_else(|| Some("用户组".to_string())),
                                                avatar_url: None,
                                                badge_color: None,
                                                glyph: None,
                                            });
                                        }
                                        if merged.len() >= 8 {
                                            break;
                                        }
                                    }
                                }
                                ac.candidates = merged;
                                if ac.selected_index >= ac.candidates.len() {
                                    ac.selected_index = 0;
                                }
                            }
                            if ac.candidates.is_empty() {
                                comp.autocomplete = None;
                            }
                        }
                        cx.notify();
                    });
                })
                .detach();
            }
            AutocompleteKind::Hashtag => {
                let local = self.build_local_hashtag_candidates(&trigger.query);
                let query = trigger.query.clone();
                let need_remote = !query.trim().is_empty();
                let req_gen = {
                    let Some(comp) = self.composer.as_mut() else {
                        return;
                    };
                    comp.autocomplete_req_gen = comp.autocomplete_req_gen.wrapping_add(1);
                    let rgen = comp.autocomplete_req_gen;
                    if !need_remote && local.is_empty() {
                        comp.autocomplete = None;
                    } else {
                        comp.autocomplete = Some(ComposerAutocompleteState {
                            trigger: trigger.clone(),
                            candidates: local.clone(),
                            selected_index: 0,
                            loading: need_remote,
                        });
                    }
                    rgen
                };
                cx.notify();

                if !need_remote {
                    return;
                }
                let client = self.client.clone();
                let tokio_rt = self.tokio_rt.clone();
                cx.spawn(async move |this, cx| {
                    cx.background_executor()
                        .timer(Duration::from_millis(180))
                        .await;
                    let still_valid = this
                        .update(cx, |view, _| {
                            view.composer
                                .as_ref()
                                .is_some_and(|c| c.autocomplete_req_gen == req_gen)
                        })
                        .unwrap_or(false);
                    if !still_valid {
                        return;
                    }
                    let res =
                        spawn_tokio(&tokio_rt, async move { client.search_hashtags(&query).await })
                            .await
                            .unwrap_or_else(|e| Err(DiscourseError::Network(e.to_string())));

                    let _ = this.update(cx, |view, cx| {
                        let Some(comp) = view.composer.as_mut() else {
                            return;
                        };
                        if comp.autocomplete_req_gen != req_gen {
                            return;
                        }
                        if let Some(ac) = comp.autocomplete.as_mut() {
                            ac.loading = false;
                            if let Ok(remote) = res {
                                let mut merged = local;
                                let mut seen: HashSet<String> = merged
                                    .iter()
                                    .map(|c| c.primary_label.to_ascii_lowercase())
                                    .collect();
                                for item in remote {
                                    let ref_tok = if item.ref_name.trim().is_empty() {
                                        item.slug.clone()
                                    } else {
                                        item.ref_name.clone()
                                    };
                                    let label = format!("#{ref_tok}");
                                    if seen.insert(label.to_ascii_lowercase()) {
                                        merged.push(AutocompleteCandidate {
                                            kind: AutocompleteKind::Hashtag,
                                            insert_text: format!("{label} "),
                                            primary_label: label,
                                            secondary_label: Some(item.text),
                                            avatar_url: None,
                                            badge_color: item.color,
                                            glyph: None,
                                        });
                                    }
                                    if merged.len() >= 8 {
                                        break;
                                    }
                                }
                                ac.candidates = merged;
                                if ac.selected_index >= ac.candidates.len() {
                                    ac.selected_index = 0;
                                }
                            }
                            if ac.candidates.is_empty() {
                                comp.autocomplete = None;
                            }
                        }
                        cx.notify();
                    });
                })
                .detach();
            }
        }
    }

    pub(crate) fn apply_composer_autocomplete(
        &mut self,
        index: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(comp) = self.composer.as_mut() else {
            return false;
        };
        let Some(ac) = comp.autocomplete.take() else {
            return false;
        };
        comp.autocomplete_req_gen = comp.autocomplete_req_gen.wrapping_add(1);
        let Some(cand) = ac.candidates.get(index) else {
            return false;
        };
        let trigger = ac.trigger;
        let insert_text = cand.insert_text.clone();

        let current_text = self.composer_body_input.read(cx).value().to_string();
        let start = trigger.replace_start;
        let end = trigger.replace_end;
        if start > end
            || end > current_text.len()
            || !current_text.is_char_boundary(start)
            || !current_text.is_char_boundary(end)
        {
            cx.notify();
            return false;
        }

        let new_text = format!("{}{}{}", &current_text[..start], insert_text, &current_text[end..]);
        let new_cursor_byte = start + insert_text.len();
        let new_pos = byte_offset_to_input_position(&new_text, new_cursor_byte);

        self.composer_body_input.update(cx, |s, cx| {
            s.set_value(new_text, window, cx);
            s.set_cursor_position(new_pos, window, cx);
        });
        self.bump_composer_content_version();
        self.handle_composer_text_changed(cx);
        cx.notify();
        true
    }

    fn handle_composer_text_changed(&mut self, cx: &mut Context<Self>) {
        let auto_enabled = self.app_settings.composer_auto_save_draft;
        let payload_preview = self.build_composer_draft_payload(cx);
        let Some(comp) = self.composer.as_mut() else {
            return;
        };
        if matches!(comp.mode, ComposerMode::EditPost { .. }) || comp.draft_key.is_empty() {
            return;
        }
        if !auto_enabled {
            comp.draft_status = Some("已关闭自动保存云端草稿".to_string());
            cx.notify();
            return;
        }
        let Some((dkey, djson, _)) = payload_preview else {
            comp.draft_conflict = false;
            comp.draft_status = Some("输入正文后将在停顿 8 秒时保守同步云端草稿".to_string());
            cx.notify();
            return;
        };
        let fp = draft_fingerprint(&dkey, &djson);
        if self.last_saved_draft_fingerprint.as_deref() == Some(fp.as_str()) {
            comp.draft_conflict = false;
            comp.draft_status = Some("当前内容与上次云端草稿一致，无需重复保存".to_string());
            cx.notify();
            return;
        }

        comp.draft_conflict = false;
        comp.draft_status = Some("将在停顿 8 秒后保守同步云端草稿...".to_string());
        self.composer_draft_gen = self.composer_draft_gen.wrapping_add(1);
        let ticket = self.composer_draft_gen;

        cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(Duration::from_secs(8))
                .await;
            let wait_more = this
                .update(cx, |view, cx| {
                    if view.composer_draft_gen != ticket
                        || !view.app_settings.composer_auto_save_draft
                        || view.account_switch_in_flight
                    {
                        return None;
                    }
                    match evaluate_draft_save_precheck(
                        view.has_in_flight_submit_for_active_composer_draft(),
                        view.has_in_flight_save_for_active_composer_draft(),
                        view.client.is_cf_or_rate_limited(),
                        false,
                        view.app_settings.composer_auto_save_draft,
                    ) {
                        DraftSavePrecheckOutcome::Proceed => {}
                        DraftSavePrecheckOutcome::QueueBusyResave => {
                            view.pending_draft_resave = true;
                            if let Some(c) = view.composer.as_mut() {
                                c.draft_status = Some(
                                    "上一版草稿正在保存，本次修改已排队稍后自动同步..."
                                        .to_string(),
                                );
                                cx.notify();
                            }
                            return None;
                        }
                        DraftSavePrecheckOutcome::BlockedByInFlightSubmit => {
                            if let Some(c) = view.composer.as_mut() {
                                c.draft_status = Some(
                                    "同草稿键有提交或重发正在发送，已暂缓自动草稿".to_string(),
                                );
                                cx.notify();
                            }
                            return None;
                        }
                        DraftSavePrecheckOutcome::BlockedByRateLimit => {
                            if let Some(c) = view.composer.as_mut() {
                                c.draft_status =
                                    Some("当前处于限流或过盾期，已暂缓自动草稿".to_string());
                                cx.notify();
                            }
                            return None;
                        }
                        DraftSavePrecheckOutcome::Disabled => return None,
                    }
                    if let Some(last_at) = view.last_draft_saved_at {
                        let elapsed = last_at.elapsed();
                        let min_gap = Duration::from_secs(15);
                        if elapsed < min_gap {
                            let rem = min_gap - elapsed;
                            if let Some(c) = view.composer.as_mut() {
                                c.draft_status = Some(format!(
                                    "草稿冷却节流中（{} 秒后同步）...",
                                    rem.as_secs().max(1)
                                ));
                                cx.notify();
                            }
                            return Some(rem);
                        }
                    }
                    view.save_composer_draft_now(false, cx);
                    None
                })
                .ok()
                .flatten();

            if let Some(rem) = wait_more {
                cx.background_executor().timer(rem).await;
                let _ = this.update(cx, |view, cx| {
                    if view.composer_draft_gen == ticket
                        && !view.account_switch_in_flight
                        && view.app_settings.composer_auto_save_draft
                    {
                        view.save_composer_draft_now(false, cx);
                    }
                });
            }
        })
        .detach();
    }

    pub(crate) fn force_save_composer_draft(&mut self, cx: &mut Context<Self>) {
        self.save_composer_draft_now(true, cx);
    }

    fn build_composer_draft_payload(&self, cx: &Context<Self>) -> Option<(String, String, u32)> {
        let comp = self.composer.as_ref()?;
        if matches!(comp.mode, ComposerMode::EditPost { .. }) || comp.draft_key.is_empty() {
            return None;
        }
        let raw = self.composer_body_input.read(cx).value().to_string();
        let title = self.composer_title_input.read(cx).value().to_string();
        if raw.trim().is_empty() && title.trim().is_empty() {
            return None;
        }
        let payload = match &comp.mode {
            ComposerMode::NewTopic => serde_json::json!({
                "reply": raw,
                "action": "createTopic",
                "title": title,
                "categoryId": comp.selected_category_id,
                "metaData": serde_json::Value::Null,
            }),
            ComposerMode::Reply {
                reply_to_post_number,
                ..
            } => serde_json::json!({
                "reply": raw,
                "action": "reply",
                "categoryId": serde_json::Value::Null,
                "replyToPostNumber": reply_to_post_number,
            }),
            ComposerMode::EditPost { .. } => return None,
        };
        Some((comp.draft_key.clone(), payload.to_string(), comp.draft_sequence))
    }

    fn save_composer_draft_now(&mut self, force_save: bool, cx: &mut Context<Self>) {
        if self.account_switch_in_flight {
            return;
        }
        let Some((draft_key, data_json, comp_sequence)) = self.build_composer_draft_payload(cx) else {
            return;
        };
        let expected_site = self.active_site;
        let expected_switch_gen = self.site_switch_gen;
        let expected_identity = self.current_identity_key();
        let expected_uid = expected_identity.user_id;
        let dkey_tuple = (expected_site, expected_uid, draft_key.clone());
        let has_in_flight_submit =
            self.has_in_flight_submit_for_draft_key(expected_site, expected_uid, &draft_key);
        let has_in_flight_save =
            self.composer_draft_in_flight || self.in_flight_draft_keys.contains_key(&dkey_tuple);
        match evaluate_draft_save_precheck(
            has_in_flight_submit,
            has_in_flight_save,
            self.client.is_cf_or_rate_limited(),
            force_save,
            self.app_settings.composer_auto_save_draft,
        ) {
            DraftSavePrecheckOutcome::Proceed => {}
            DraftSavePrecheckOutcome::BlockedByInFlightSubmit => {
                if force_save {
                    self.show_notice(
                        "当前同草稿键有提交或重发正在发送中，请等待结果后再保存草稿",
                        cx,
                    );
                } else if let Some(c) = self.composer.as_mut() {
                    c.draft_status =
                        Some("同草稿键有提交或重发正在发送，已暂缓自动草稿".to_string());
                    cx.notify();
                }
                return;
            }
            DraftSavePrecheckOutcome::QueueBusyResave => {
                self.pending_draft_resave = true;
                if let Some(c) = self.composer.as_mut() {
                    c.draft_status =
                        Some("上一版草稿正在保存，本次修改已排队稍后自动同步...".to_string());
                    cx.notify();
                }
                return;
            }
            DraftSavePrecheckOutcome::BlockedByRateLimit => {
                if let Some(c) = self.composer.as_mut() {
                    c.draft_status = Some("当前处于限流或过盾期，已暂缓自动草稿".to_string());
                    cx.notify();
                }
                return;
            }
            DraftSavePrecheckOutcome::Disabled => return,
        }
        let fingerprint = draft_fingerprint(&draft_key, &data_json);
        if !force_save
            && self.last_saved_draft_fingerprint.as_deref() == Some(fingerprint.as_str())
        {
            self.pending_draft_resave = false;
            return;
        }
        let Some((expected_instance_id, expected_content_version)) = self
            .composer
            .as_ref()
            .map(|c| (c.instance_id, c.content_version))
        else {
            return;
        };
        let ledger_seq = self
            .latest_cloud_draft_by_key
            .get(&dkey_tuple)
            .map(|e| e.sequence)
            .unwrap_or(0);
        let sequence = comp_sequence.max(ledger_seq);
        let key_op_seq = self.bump_draft_key_op_seq(expected_site, expected_uid, &draft_key);
        self.in_flight_draft_keys
            .insert(dkey_tuple, key_op_seq);
        self.composer_draft_save_seq = self.composer_draft_save_seq.wrapping_add(1).max(1);
        let save_seq = self.composer_draft_save_seq;
        self.in_flight_composer_draft_save_seq = Some(save_seq);
        self.pending_draft_resave = false;
        self.composer_draft_in_flight = true;
        if let Some(comp) = self.composer.as_mut() {
            comp.draft_sequence = sequence;
            comp.draft_status = Some("正在同步草稿到云端...".to_string());
            cx.notify();
        }
        let client = self.client.pinned_write_client_for_current_session();
        let tokio_rt = self.tokio_rt.clone();
        let key_for_req = draft_key.clone();
        cx.spawn(async move |this, cx| {
            let res = spawn_tokio(&tokio_rt, async move {
                client
                    .save_draft(&key_for_req, &data_json, sequence, force_save)
                    .await
            })
            .await
            .unwrap_or_else(|e| Err(DiscourseError::Network(e.to_string())));

            let _ = this.update(cx, |view, cx| {
                let dkey_tuple = (expected_site, expected_uid, draft_key.clone());
                if view.in_flight_draft_keys.get(&dkey_tuple).copied() == Some(key_op_seq) {
                    view.in_flight_draft_keys.remove(&dkey_tuple);
                }
                let is_parked_match = view.account_switch_in_flight
                    && view.site_switch_gen == expected_switch_gen
                    && view
                        .parked_switch_state
                        .as_ref()
                        .is_some_and(|p| p.prev_identity == expected_identity);
                if is_parked_match {
                    if let Some(ref mut parked) = view.parked_switch_state
                        && parked.in_flight_draft_save_seq == Some(save_seq)
                    {
                        parked.in_flight_draft_save_seq = None;
                    }
                } else if view.in_flight_composer_draft_save_seq == Some(save_seq) {
                    view.in_flight_composer_draft_save_seq = None;
                    view.composer_draft_in_flight = false;
                }
                if view.active_site != expected_site
                    || view.site_switch_gen != expected_switch_gen
                    || (!is_parked_match
                        && (view.account_switch_in_flight
                            || view.current_identity_key() != expected_identity))
                {
                    return;
                }
                let key_op_still_current =
                    view.latest_draft_key_op_seq(expected_site, expected_uid, &draft_key)
                        == key_op_seq;

                match res {
                    Ok(next_seq) => {
                        if key_op_still_current {
                            view.latest_cloud_draft_by_key.insert(
                                dkey_tuple,
                                CloudDraftLedgerEntry {
                                    sequence: next_seq,
                                    content_version: expected_content_version,
                                    fingerprint: fingerprint.clone(),
                                    saved_by_instance_id: Some(expected_instance_id),
                                },
                            );
                        }
                        if is_parked_match {
                            if let Some(ref mut parked) = view.parked_switch_state {
                                if !key_op_still_current {
                                    parked.pending_draft_resave = false;
                                }
                                if let Some(comp) = parked.composer.as_mut() {
                                    let exact = apply_cloud_draft_save_outcome(
                                        comp,
                                        expected_instance_id,
                                        &draft_key,
                                        expected_content_version,
                                        next_seq,
                                        key_op_still_current,
                                    );
                                    if exact {
                                        parked.last_saved_draft_fingerprint = Some(fingerprint);
                                        parked.last_draft_saved_at = Some(Instant::now());
                                    } else {
                                        parked.last_saved_draft_fingerprint = None;
                                    }
                                }
                                if let Some(cached) = draft_key
                                    .strip_prefix("topic_")
                                    .and_then(|s| s.parse::<u64>().ok())
                                    .and_then(|tid| view.topic_detail_cache.get_mut(&tid))
                                    && cached.owner_identity == Some(expected_identity)
                                {
                                    cached.data.draft_sequence =
                                        cached.data.draft_sequence.max(next_seq);
                                }
                            }
                            return;
                        }
                        if let Some(active) = view.detail.as_mut()
                            && view.detail_identity == Some(expected_identity)
                            && draft_key == format!("topic_{}", active.data.id)
                        {
                            active.data.draft_sequence = active.data.draft_sequence.max(next_seq);
                        }
                        if let Some(comp) = view.composer.as_mut()
                            && comp.instance_id == expected_instance_id
                            && comp.draft_key == draft_key
                        {
                            let exact_saved = apply_cloud_draft_save_outcome(
                                comp,
                                expected_instance_id,
                                &draft_key,
                                expected_content_version,
                                next_seq,
                                key_op_still_current,
                            );
                            if exact_saved {
                                view.last_saved_draft_fingerprint = Some(fingerprint);
                                view.last_draft_saved_at = Some(Instant::now());
                            } else {
                                view.last_saved_draft_fingerprint = None;
                            }
                            cx.notify();
                        }
                        let need_resave = std::mem::take(&mut view.pending_draft_resave);
                        if need_resave
                            && key_op_still_current
                            && view.app_settings.composer_auto_save_draft
                            && view.composer.as_ref().is_some_and(|c| {
                                c.instance_id == expected_instance_id
                                    && c.draft_key == draft_key
                                    && !c.submitting
                            })
                        {
                            view.schedule_or_run_pending_draft_resave(cx);
                        }
                    }
                    Err(DiscourseError::DraftConflict) => {
                        view.pending_draft_resave = false;
                        if is_parked_match {
                            if let Some(ref mut parked) = view.parked_switch_state {
                                parked.pending_draft_resave = false;
                                if let Some(comp) = parked.composer.as_mut()
                                    && comp.instance_id == expected_instance_id
                                    && comp.draft_key == draft_key
                                {
                                    comp.draft_conflict = true;
                                    comp.draft_status = Some(
                                        "云端存在冲突草稿（HTTP 409），未自动覆盖".to_string(),
                                    );
                                }
                            }
                            return;
                        }
                        if let Some(comp) = view.composer.as_mut()
                            && comp.instance_id == expected_instance_id
                            && comp.draft_key == draft_key
                        {
                            comp.draft_conflict = true;
                            comp.draft_status =
                                Some("云端存在冲突草稿（HTTP 409），未自动覆盖".to_string());
                            cx.notify();
                        }
                    }
                    Err(err) => {
                        if is_parked_match {
                            if !key_op_still_current
                                && let Some(ref mut parked) = view.parked_switch_state
                            {
                                parked.pending_draft_resave = false;
                            }
                            return;
                        }
                        if let Some(comp) = view.composer.as_mut()
                            && comp.instance_id == expected_instance_id
                            && comp.draft_key == draft_key
                        {
                            comp.draft_status = Some(format!("草稿保存未完成: {err}"));
                            cx.notify();
                        }
                        let need_resave = std::mem::take(&mut view.pending_draft_resave);
                        if need_resave
                            && key_op_still_current
                            && view.app_settings.composer_auto_save_draft
                            && !view.client.is_cf_or_rate_limited()
                            && view.composer.as_ref().is_some_and(|c| {
                                c.instance_id == expected_instance_id
                                    && c.draft_key == draft_key
                                    && !c.submitting
                            })
                        {
                            view.schedule_or_run_pending_draft_resave(cx);
                        }
                    }
                }
            });
        })
        .detach();
    }

    pub(crate) fn has_in_flight_submit_for_composer(&self) -> bool {
        let Some(comp) = self.composer.as_ref() else {
            return false;
        };
        let key: InFlightSubmitTargetKey = (
            self.active_site,
            self.session_gen,
            self.current_user.as_ref().map(|u| u.id),
            comp.mode.target_key(),
        );
        self.in_flight_submit_targets.contains_key(&key)
    }

    pub(crate) fn submit_composer(
        &mut self,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.require_login("提交内容", cx) {
            return;
        }
        if self.has_pending_uncertain_for_composer().is_some() {
            self.show_error(
                "存在同目标的未知结果未决提交，已阻止普通重发；请先在底部操作条「只读核对状态」「确认已发布」或「重新发送」",
                false,
                cx,
            );
            return;
        }
        if self.has_in_flight_submit_for_composer() {
            self.show_error(
                "当前目标已有旧快照重发或提交请求正在发送中，请等待其完成后再发送",
                false,
                cx,
            );
            return;
        }
        let Some(comp) = self.composer.as_ref() else {
            return;
        };
        if comp.submitting {
            return;
        }
        if comp.uploading_count > 0 {
            self.show_error("仍有图片或附件正在上传，请等待上传完成后再发送", false, cx);
            return;
        }
        let body_raw = self.composer_body_input.read(cx).value().to_string();
        if body_raw.contains("<!-- uploading:") {
            self.show_error("正文中仍存在未完成上传的图片/附件占位符，请等待或清理后再发送", false, cx);
            return;
        }
        let body_trimmed = body_raw.trim();
        if body_trimmed.is_empty() {
            self.show_notice("正文内容不能为空", cx);
            return;
        }

        let (min_body_len, max_body_len, title_limits) = self.composer_length_requirements();
        let body_chars = body_trimmed.chars().count();
        if body_chars < min_body_len {
            self.show_error(
                format!("正文至少需要 {min_body_len} 个字（当前 {body_chars} 字）"),
                false,
                cx,
            );
            return;
        }
        if body_chars > max_body_len {
            self.show_error(
                format!("正文超出最大限制 {max_body_len} 字（当前 {body_chars} 字）"),
                false,
                cx,
            );
            return;
        }

        let mode = comp.mode.clone();
        let draft_key = comp.draft_key.clone();
        let draft_seq = comp.draft_sequence;
        let selected_cat = comp.selected_category_id;
        let composer_instance_id = Some(comp.instance_id);
        let content_version = comp.content_version;

        if matches!(mode, ComposerMode::NewTopic) {
            let title = self.composer_title_input.read(cx).value().trim().to_string();
            let (min_t, max_t) = title_limits.unwrap_or((15, 255));
            let title_chars = title.chars().count();
            if title_chars < min_t {
                self.show_error(
                    format!("标题至少需要 {min_t} 个字符（当前 {title_chars} 字符）"),
                    false,
                    cx,
                );
                return;
            }
            if title_chars > max_t {
                self.show_error(
                    format!("标题超出最大限制 {max_t} 字符（当前 {title_chars} 字符）"),
                    false,
                    cx,
                );
                return;
            }
            if selected_cat.is_none() {
                self.show_notice("请选择话题所属板块", cx);
                return;
            }
        }

        let title = self.composer_title_input.read(cx).value().trim().to_string();
        let tags: Vec<String> = self
            .composer_tags_input
            .read(cx)
            .value()
            .split([',', '，'])
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .collect();

        let (topic_id, reply_to_post_number) = match &mode {
            ComposerMode::NewTopic => (None, None),
            ComposerMode::Reply {
                topic_id,
                reply_to_post_number,
                ..
            } => (Some(*topic_id), *reply_to_post_number),
            ComposerMode::EditPost { topic_id, .. } => (Some(*topic_id), None),
        };
        let (pre_submit_last_post_id, pre_submit_last_post_number) = topic_id
            .and_then(|tid| {
                let cur_id = self.current_identity_key();
                self.detail
                    .as_ref()
                    .filter(|d| d.data.id == tid && self.detail_identity == Some(cur_id))
                    .or_else(|| self.cached_topic_detail(tid))
            })
            .map(|d| {
                let last_id = d
                    .data
                    .stream_post_ids
                    .last()
                    .copied()
                    .or_else(|| d.rendered_posts.last().map(|r| r.post.id));
                let last_no = Some(
                    d.data
                        .highest_post_number
                        .max(d.rendered_posts.last().map(|r| r.post.post_number).unwrap_or(0)),
                )
                .filter(|&n| n > 0);
                (last_id, last_no)
            })
            .unwrap_or((None, None));

        let submitted_draft_fingerprint = self
            .build_composer_draft_payload(cx)
            .map(|(k, j, _)| draft_fingerprint(&k, &j));
        self.composer_submit_seq = self.composer_submit_seq.wrapping_add(1).max(1);
        let submission_id = self.composer_submit_seq;
        let ctx = ComposerSubmissionContext {
            submission_id,
            composer_instance_id,
            content_version,
            pinned_client: self.client.pinned_write_client_for_current_session(),
            site: self.active_site,
            session_gen: self.session_gen,
            author_user_id: self.current_user.as_ref().map(|u| u.id),
            author_username: self.current_user.as_ref().map(|u| u.username.clone()),
            mode,
            topic_id,
            reply_to_post_number,
            title,
            tags,
            selected_category_id: selected_cat,
            raw: body_raw,
            pre_submit_last_post_id,
            pre_submit_last_post_number,
            draft_key,
            draft_sequence: draft_seq,
            submitted_draft_fingerprint,
        };

        if let Some(c) = self.composer.as_mut() {
            c.submitting = true;
        }
        let target_key: InFlightSubmitTargetKey = (
            ctx.site,
            ctx.session_gen,
            ctx.author_user_id,
            ctx.mode.target_key(),
        );
        self.increment_in_flight_submit_draft_key(ctx.site, ctx.author_user_id, &ctx.draft_key);
        self.in_flight_submit_targets.insert(target_key, submission_id);
        self.active_composer_submission_id = Some(submission_id);
        self.composer_draft_gen = self.composer_draft_gen.wrapping_add(1);
        self.pending_draft_resave = false;
        self.dispatch_composer_submission(ctx, cx);
        cx.notify();
    }

    fn dispatch_composer_submission(
        &self,
        ctx: ComposerSubmissionContext,
        cx: &mut Context<Self>,
    ) {
        let tokio_rt = self.tokio_rt.clone();
        let req_ctx = ctx.clone();

        cx.spawn(async move |this, cx| {
            enum SubmitRes {
                Created(linuxdo_discourse::CreatePostOutcome),
                Updated(u64, TopicPost),
            }

            let res: Result<SubmitRes, DiscourseError> = spawn_tokio(&tokio_rt, async move {
                let client = &req_ctx.pinned_client;
                let draft_ref = (!req_ctx.draft_key.is_empty()).then_some(req_ctx.draft_key.as_str());
                let outcome = match &req_ctx.mode {
                    ComposerMode::NewTopic => {
                        let cat_id = req_ctx.selected_category_id.unwrap_or(1);
                        let out = client
                            .create_topic(
                                &req_ctx.title,
                                &req_ctx.raw,
                                cat_id,
                                &req_ctx.tags,
                                draft_ref,
                            )
                            .await?;
                        SubmitRes::Created(out)
                    }
                    ComposerMode::Reply {
                        topic_id,
                        reply_to_post_number,
                        ..
                    } => {
                        let out = client
                            .create_reply(
                                *topic_id,
                                &req_ctx.raw,
                                *reply_to_post_number,
                                draft_ref,
                            )
                            .await?;
                        SubmitRes::Created(out)
                    }
                    ComposerMode::EditPost {
                        topic_id, post_id, ..
                    } => {
                        let post = client.update_post(*post_id, &req_ctx.raw, None).await?;
                        SubmitRes::Updated(*topic_id, post)
                    }
                };
                Ok(outcome)
            })
            .await
            .unwrap_or_else(|e| Err(DiscourseError::Network(e.to_string())));

            let _ = this.update(cx, |view, cx| {
                let target_key: InFlightSubmitTargetKey = (
                    ctx.site,
                    ctx.session_gen,
                    ctx.author_user_id,
                    ctx.mode.target_key(),
                );
                let uncertain_key = ctx.uncertain_key();
                view.decrement_in_flight_submit_draft_key(
                    ctx.site,
                    ctx.author_user_id,
                    &ctx.draft_key,
                );
                if view.in_flight_submit_targets.get(&target_key).copied() == Some(ctx.submission_id)
                {
                    view.in_flight_submit_targets.remove(&target_key);
                }
                if let Some(ref mut parked) = view.parked_switch_state
                    && parked.in_flight_submit_targets.get(&target_key).copied()
                        == Some(ctx.submission_id)
                {
                    parked.in_flight_submit_targets.remove(&target_key);
                }
                let resend_backup = view
                    .in_flight_resend_backups
                    .remove(&ctx.submission_id)
                    .or_else(|| {
                        view.parked_switch_state
                            .as_mut()
                            .and_then(|p| p.in_flight_resend_backups.remove(&ctx.submission_id))
                    });

                let same_site_and_session = view.active_site == ctx.site
                    && view.session_gen == ctx.session_gen
                    && !view.account_switch_in_flight
                    && view.current_user.as_ref().map(|u| u.id) == ctx.author_user_id;
                let parked_match = !same_site_and_session
                    && view.account_switch_in_flight
                    && view.active_site == ctx.site
                    && view.parked_switch_state.as_ref().is_some_and(|p| {
                        p.prev_identity.site == ctx.site
                            && p.prev_identity.session_gen == ctx.session_gen
                            && p.prev_identity.user_id == ctx.author_user_id
                    });

                if !same_site_and_session && !parked_match {
                    debug!(
                        submission_id = ctx.submission_id,
                        site = ctx.site.id(),
                        "写请求返回时已切站或完成换号，忽略跨会话界面与草稿变更"
                    );
                    return;
                }

                if parked_match {
                    let parked_identity = view
                        .parked_switch_state
                        .as_ref()
                        .map(|p| p.prev_identity);
                    let parked_sub_id = view
                        .parked_switch_state
                        .as_ref()
                        .and_then(|p| p.active_composer_submission_id);
                    let parked_comp_tuple = view
                        .parked_switch_state
                        .as_ref()
                        .and_then(|p| p.composer.as_ref())
                        .map(|c| {
                            (
                                c.instance_id,
                                c.content_version,
                                c.draft_saved_content_version,
                                c.draft_key.clone(),
                            )
                        });
                    let same_parked_comp = parked_sub_id == Some(ctx.submission_id)
                        && parked_comp_tuple.as_ref().is_some_and(|(id, _, _, _)| {
                            ctx.composer_instance_id == Some(*id)
                        });
                    let (eval_delete, should_close) = evaluate_post_submit_cleanup(
                        true,
                        parked_sub_id,
                        ctx.submission_id,
                        &ctx.mode,
                        &ctx.draft_key,
                        ctx.composer_instance_id,
                        ctx.content_version,
                        parked_comp_tuple.as_ref().map(|(id, cv, sv, dk)| (*id, *cv, *sv, dk.as_str())),
                    );
                    let ledger_entry = (!ctx.draft_key.is_empty()).then(|| {
                        view.latest_cloud_draft_by_key
                            .get(&(ctx.site, ctx.author_user_id, ctx.draft_key.clone()))
                    }).flatten();
                    let can_delete_cloud_draft =
                        eval_delete && cloud_ledger_allows_delete_draft(&ctx, ledger_entry);

                    if same_parked_comp
                        && let Some(c) = view
                            .parked_switch_state
                            .as_mut()
                            .and_then(|p| p.composer.as_mut())
                    {
                        c.submitting = false;
                    }

                    match res {
                        Ok(SubmitRes::Created(out)) => {
                            let next_seq = out
                                .draft_sequence
                                .unwrap_or_else(|| ctx.draft_sequence.saturating_add(1));
                            view.composer_draft_gen = view.composer_draft_gen.wrapping_add(1);
                            if !ctx.draft_key.is_empty() && can_delete_cloud_draft {
                                let _ = view.bump_draft_key_op_seq(
                                    ctx.site,
                                    ctx.author_user_id,
                                    &ctx.draft_key,
                                );
                                view.latest_cloud_draft_by_key.remove(&(
                                    ctx.site,
                                    ctx.author_user_id,
                                    ctx.draft_key.clone(),
                                ));
                            }
                            if let Some(ref mut parked) = view.parked_switch_state {
                                parked.pending_draft_resave = false;
                                if !ctx.draft_key.is_empty() {
                                    parked.last_saved_draft_fingerprint = None;
                                }
                                if should_close {
                                    parked.composer = None;
                                    parked.composer_minimized = false;
                                    parked.active_composer_submission_id = None;
                                } else if same_parked_comp {
                                    parked.active_composer_submission_id = None;
                                }
                                if parked
                                    .uncertain_submissions
                                    .get(&uncertain_key)
                                    .is_some_and(|u| u.ctx.submission_id == ctx.submission_id)
                                {
                                    parked.uncertain_submissions.remove(&uncertain_key);
                                }
                                let msg = if out.enqueued {
                                    format!("原账号提交已送审（待审 {} 条）", out.pending_count)
                                } else if let Some(ref new_post) = out.post {
                                    format!("原账号内容已发布（#{} 楼）", new_post.post_number)
                                } else {
                                    "原账号内容已发布".to_string()
                                };
                                parked.settled_notices.push(msg);
                            }
                            if !should_close {
                                view.propagate_settled_draft_sequence_for_scope(
                                    &ctx,
                                    next_seq,
                                    same_parked_comp,
                                    Some("原提交已结算，当前更新内容保留在本地（未自动上传，请按需手动保存或发送）"),
                                );
                            }
                            if let Some(new_post) = out.post
                                && let Some(tid) = out.topic_id.or(ctx.topic_id)
                                && let Some(cached) = view.topic_detail_cache.get_mut(&tid)
                                && parked_identity.is_some()
                                && cached.owner_identity == parked_identity
                            {
                                let origin = ctx.site.base_url();
                                let new_no = new_post.post_number;
                                cached.upsert_post(new_post, origin);
                                cached.data.posts_count = cached.data.posts_count.max(new_no);
                                cached.data.highest_post_number =
                                    cached.data.highest_post_number.max(new_no);
                            }
                        }
                        Ok(SubmitRes::Updated(target_tid, post)) => {
                            let post_no = post.post_number;
                            if let Some(ref mut parked) = view.parked_switch_state {
                                if should_close {
                                    parked.composer = None;
                                    parked.composer_minimized = false;
                                    parked.active_composer_submission_id = None;
                                } else if same_parked_comp {
                                    parked.active_composer_submission_id = None;
                                }
                                if parked
                                    .uncertain_submissions
                                    .get(&uncertain_key)
                                    .is_some_and(|u| u.ctx.submission_id == ctx.submission_id)
                                {
                                    parked.uncertain_submissions.remove(&uncertain_key);
                                }
                                parked
                                    .settled_notices
                                    .push(format!("原账号已保存对 #{post_no} 楼的编辑"));
                            }
                            if let Some(cached) = view.topic_detail_cache.get_mut(&target_tid)
                                && parked_identity.is_some()
                                && cached.owner_identity == parked_identity
                            {
                                cached.upsert_post(post, ctx.site.base_url());
                            }
                        }
                        Err(DiscourseError::Enqueued { pending_count }) => {
                            let next_seq = ctx.draft_sequence.saturating_add(1);
                            view.composer_draft_gen = view.composer_draft_gen.wrapping_add(1);
                            if !ctx.draft_key.is_empty() && can_delete_cloud_draft {
                                let _ = view.bump_draft_key_op_seq(
                                    ctx.site,
                                    ctx.author_user_id,
                                    &ctx.draft_key,
                                );
                                view.latest_cloud_draft_by_key.remove(&(
                                    ctx.site,
                                    ctx.author_user_id,
                                    ctx.draft_key.clone(),
                                ));
                            }
                            if let Some(ref mut parked) = view.parked_switch_state {
                                parked.pending_draft_resave = false;
                                if !ctx.draft_key.is_empty() {
                                    parked.last_saved_draft_fingerprint = None;
                                }
                                if should_close {
                                    parked.composer = None;
                                    parked.composer_minimized = false;
                                    parked.active_composer_submission_id = None;
                                } else if same_parked_comp {
                                    parked.active_composer_submission_id = None;
                                }
                                if parked
                                    .uncertain_submissions
                                    .get(&uncertain_key)
                                    .is_some_and(|u| u.ctx.submission_id == ctx.submission_id)
                                {
                                    parked.uncertain_submissions.remove(&uncertain_key);
                                }
                                parked.settled_notices.push(format!(
                                    "原账号提交已送审（待审 {pending_count} 条）"
                                ));
                            }
                            if !should_close {
                                view.propagate_settled_draft_sequence_for_scope(
                                    &ctx,
                                    next_seq,
                                    same_parked_comp,
                                    Some("原提交已送审，当前更新内容保留在本地（未自动上传，请按需手动保存或发送）"),
                                );
                            }
                        }
                        Err(err) => {
                            if let Some(ref mut parked) = view.parked_switch_state {
                                if err.is_write_outcome_uncertain() {
                                    let summary = if err.is_timeout() {
                                        "请求发送后等待响应超时，服务端可能已收到并发布本次内容（未自动重发，已保留正文与草稿）".to_string()
                                    } else {
                                        format!("请求发出后结果未知（{err}），已保留正文与草稿，未自动重发")
                                    };
                                    if should_close && let Some(c) = parked.composer.as_mut() {
                                        c.draft_status = Some(
                                            "发送结果未知，已保留正文与草稿，请使用下方操作条只读核对或手动决定".to_string(),
                                        );
                                    }
                                    parked.uncertain_submissions.insert(
                                        uncertain_key,
                                        UncertainSubmissionState {
                                            ctx,
                                            error_summary: summary.clone(),
                                            timed_out: err.is_timeout(),
                                            phase: UncertainReconcilePhase::Idle,
                                        },
                                    );
                                    parked.settled_notices.push(summary);
                                } else {
                                    if let Some(mut restored) = resend_backup {
                                        restored.error_summary = format!(
                                            "重发原快照明确失败（{err}），仍保留原未知结果核对入口"
                                        );
                                        parked
                                            .uncertain_submissions
                                            .entry(uncertain_key)
                                            .or_insert(restored);
                                    }
                                    parked.settled_notices.push(format!("原账号发送失败: {err}"));
                                }
                            }
                        }
                    }
                    return;
                }

                let same_composer_instance = same_site_and_session
                    && view.active_composer_submission_id == Some(ctx.submission_id)
                    && view.composer.as_ref().is_some_and(|c| {
                        ctx.composer_instance_id.is_some()
                            && Some(c.instance_id) == ctx.composer_instance_id
                    });

                if same_composer_instance
                    && let Some(c) = view.composer.as_mut()
                {
                    c.submitting = false;
                }

                let active_composer_tuple = view.composer.as_ref().map(|c| {
                    (
                        c.instance_id,
                        c.content_version,
                        c.draft_saved_content_version,
                        c.draft_key.as_str(),
                    )
                });
                let (eval_delete, should_close_composer) = evaluate_post_submit_cleanup(
                    same_site_and_session,
                    view.active_composer_submission_id,
                    ctx.submission_id,
                    &ctx.mode,
                    &ctx.draft_key,
                    ctx.composer_instance_id,
                    ctx.content_version,
                    active_composer_tuple,
                );
                let ledger_entry = (!ctx.draft_key.is_empty()).then(|| {
                    view.latest_cloud_draft_by_key
                        .get(&(ctx.site, ctx.author_user_id, ctx.draft_key.clone()))
                }).flatten();
                let can_delete_cloud_draft =
                    eval_delete && cloud_ledger_allows_delete_draft(&ctx, ledger_entry);

                match res {
                    Ok(SubmitRes::Created(out)) => {
                        let next_seq = out
                            .draft_sequence
                            .unwrap_or_else(|| ctx.draft_sequence.saturating_add(1));
                        view.composer_draft_gen = view.composer_draft_gen.wrapping_add(1);
                        view.pending_draft_resave = false;
                        let mut kept_new_edits = false;
                        if !ctx.draft_key.is_empty() {
                            view.last_saved_draft_fingerprint = None;
                            if can_delete_cloud_draft {
                                let _ = view.bump_draft_key_op_seq(
                                    ctx.site,
                                    ctx.author_user_id,
                                    &ctx.draft_key,
                                );
                                view.latest_cloud_draft_by_key.remove(&(
                                    ctx.site,
                                    ctx.author_user_id,
                                    ctx.draft_key.clone(),
                                ));
                            }
                        }
                        if should_close_composer {
                            view.composer = None;
                            view.composer_minimized = false;
                            view.reset_composer_draft_tracking();
                        } else {
                            if same_composer_instance {
                                view.active_composer_submission_id = None;
                                kept_new_edits = true;
                            }
                            view.propagate_settled_draft_sequence_for_scope(
                                &ctx,
                                next_seq,
                                same_composer_instance,
                                Some(
                                    "原提交已结算，当前本地更新内容已保留（未自动上传以防覆盖他端草稿，请按需手动保存或发送）",
                                ),
                            );
                        }
                        if view
                            .uncertain_submissions
                            .get(&uncertain_key)
                            .is_some_and(|u| u.ctx.submission_id == ctx.submission_id)
                        {
                            view.uncertain_submissions.remove(&uncertain_key);
                            if view.selected_uncertain_key.as_ref() == Some(&uncertain_key) {
                                view.selected_uncertain_key = None;
                            }
                        }

                        if out.enqueued {
                            view.show_notice(
                                if kept_new_edits {
                                    format!(
                                        "原提交已送审（待审 {} 条），当前编辑器中新编辑内容已保留",
                                        out.pending_count
                                    )
                                } else {
                                    format!("内容已成功提交审核队列（待审 {} 条）", out.pending_count)
                                },
                                cx,
                            );
                        } else if let Some(new_post) = out.post {
                            let target_tid = out.topic_id.or(ctx.topic_id);
                            let new_no = new_post.post_number;
                            let origin = view.site_origin();
                            if let Some(tid) = target_tid
                                && view.selected_topic_id == Some(tid)
                                && let Some(active) = view.detail.as_mut()
                                && active.data.id == tid
                            {
                                active.upsert_post(new_post, origin);
                                active.last_read_divider_post = None;
                                active.reported_read_posts.insert(new_no);
                                active.data.posts_count = active.data.posts_count.max(new_no);
                                active.data.highest_post_number =
                                    active.data.highest_post_number.max(new_no);
                                active.data.last_read_post_number = Some(
                                    active.data.last_read_post_number.unwrap_or(0).max(new_no),
                                );
                                if let Some(seq) = out.draft_sequence {
                                    active.data.draft_sequence = seq;
                                }
                                let snapshot = active.clone();
                                view.cache_topic_detail(&snapshot);
                                apply_topic_read_progress(&mut view.topics, tid, new_no);
                                view.highlighted_post_number = Some(new_no);
                                view.pending_scroll_y = None;
                                view.pending_scroll_post = Some(new_no);
                                view.clear_scroll_anchor();
                                view.show_notice(
                                    if kept_new_edits {
                                        format!("回复成功（#{new_no} 楼），当前新增编辑内容已保留")
                                    } else {
                                        format!("回复成功（#{new_no} 楼）")
                                    },
                                    cx,
                                );
                            } else if let Some(tid) = target_tid {
                                let current_identity = view.current_identity_key();
                                if let Some(cached) = view.topic_detail_cache.get_mut(&tid)
                                    && cached.owner_identity == Some(current_identity)
                                {
                                    cached.upsert_post(new_post, origin);
                                    cached.data.posts_count = cached.data.posts_count.max(new_no);
                                    cached.data.highest_post_number =
                                        cached.data.highest_post_number.max(new_no);
                                }
                                apply_topic_read_progress(&mut view.topics, tid, new_no);
                                if matches!(ctx.mode, ComposerMode::NewTopic) {
                                    view.reload_topics(cx);
                                    view.open_topic_for_navigation(tid, Some(1), false, cx);
                                    view.show_notice("新话题已发布成功", cx);
                                } else {
                                    view.push_toast_with_topic(
                                        ToastLevel::Success,
                                        format!("回复已在原话题发布成功（#{new_no} 楼）"),
                                        false,
                                        Some((tid, Some(new_no))),
                                        false,
                                        6,
                                        cx,
                                    );
                                }
                            }
                        } else if let Some(tid) = out.topic_id {
                            view.reload_topics(cx);
                            view.open_topic_for_navigation(tid, Some(1), false, cx);
                            view.show_notice("发布成功，正在打开新话题", cx);
                        }
                    }
                    Ok(SubmitRes::Updated(target_tid, post)) => {
                        if !same_site_and_session {
                            debug!(
                                submission_id = ctx.submission_id,
                                site = ctx.site.id(),
                                "编辑保存返回时已切站或更换账号，忽略界面更新"
                            );
                            return;
                        }
                        let post_no = post.post_number;
                        let mut kept_new_edits = false;
                        if should_close_composer {
                            view.composer = None;
                            view.composer_minimized = false;
                            view.reset_composer_draft_tracking();
                        } else if same_composer_instance {
                            view.active_composer_submission_id = None;
                            kept_new_edits = true;
                        }
                        if view
                            .uncertain_submissions
                            .get(&uncertain_key)
                            .is_some_and(|u| u.ctx.submission_id == ctx.submission_id)
                        {
                            view.uncertain_submissions.remove(&uncertain_key);
                            if view.selected_uncertain_key.as_ref() == Some(&uncertain_key) {
                                view.selected_uncertain_key = None;
                            }
                        }
                        let origin = view.site_origin();
                        if let Some(active) = view.detail.as_mut()
                            && active.data.id == target_tid
                        {
                            active.upsert_post(post, origin);
                            let snapshot = active.clone();
                            view.cache_topic_detail(&snapshot);
                            view.show_notice(
                                if kept_new_edits {
                                    format!("已保存 #{post_no} 楼原提交，当前继续编辑的内容已保留")
                                } else {
                                    format!("已保存对 #{post_no} 楼的编辑")
                                },
                                cx,
                            );
                        } else {
                            let current_identity = view.current_identity_key();
                            if let Some(cached) = view.topic_detail_cache.get_mut(&target_tid)
                                && cached.owner_identity == Some(current_identity)
                            {
                                cached.upsert_post(post, origin);
                            }
                            view.push_toast_with_topic(
                                ToastLevel::Success,
                                format!("已保存对 #{post_no} 楼的编辑"),
                                false,
                                Some((target_tid, Some(post_no))),
                                false,
                                6,
                                cx,
                            );
                        }
                    }
                    Err(DiscourseError::Enqueued { pending_count }) => {
                        if !same_site_and_session {
                            return;
                        }
                        let next_seq = ctx.draft_sequence.saturating_add(1);
                        view.composer_draft_gen = view.composer_draft_gen.wrapping_add(1);
                        view.pending_draft_resave = false;
                        if !ctx.draft_key.is_empty() {
                            view.last_saved_draft_fingerprint = None;
                            if can_delete_cloud_draft {
                                let _ = view.bump_draft_key_op_seq(
                                    ctx.site,
                                    ctx.author_user_id,
                                    &ctx.draft_key,
                                );
                                view.latest_cloud_draft_by_key.remove(&(
                                    ctx.site,
                                    ctx.author_user_id,
                                    ctx.draft_key.clone(),
                                ));
                            }
                        }
                        let mut kept_new_edits = false;
                        if should_close_composer {
                            view.composer = None;
                            view.composer_minimized = false;
                            view.reset_composer_draft_tracking();
                        } else {
                            if same_composer_instance {
                                view.active_composer_submission_id = None;
                                kept_new_edits = true;
                            }
                            view.propagate_settled_draft_sequence_for_scope(
                                &ctx,
                                next_seq,
                                same_composer_instance,
                                Some(
                                    "原提交已送审，当前本地更新内容已保留（未自动上传以防覆盖他端草稿，请按需手动保存或发送）",
                                ),
                            );
                        }
                        if view
                            .uncertain_submissions
                            .get(&uncertain_key)
                            .is_some_and(|u| u.ctx.submission_id == ctx.submission_id)
                        {
                            view.uncertain_submissions.remove(&uncertain_key);
                            if view.selected_uncertain_key.as_ref() == Some(&uncertain_key) {
                                view.selected_uncertain_key = None;
                            }
                        }
                        view.show_notice(
                            if kept_new_edits {
                                format!(
                                    "原提交已送审（当前待审 {pending_count} 条），后续新增修改已保留"
                                )
                            } else {
                                format!("内容已提交审核队列（当前待审 {pending_count} 条）")
                            },
                            cx,
                        );
                    }
                    Err(err) => {
                        if !same_site_and_session {
                            debug!(
                                submission_id = ctx.submission_id,
                                site = ctx.site.id(),
                                error = %err,
                                "写请求失败回调时已切站或换号，跳过跨站干扰"
                            );
                            return;
                        }
                        if err.is_write_outcome_uncertain() {
                            // 发出后结果未知：严禁自动重发 POST、严禁自动清空正文或草稿！
                            let summary = if err.is_timeout() {
                                "请求发送后等待响应超时，服务端可能已收到并发布本次内容（未自动重发，已保留正文与草稿）"
                                    .to_string()
                            } else {
                                format!(
                                    "请求发出后结果未知（{err}），已保留正文与草稿，未自动重发"
                                )
                            };
                            if should_close_composer
                                && let Some(c) = view.composer.as_mut()
                            {
                                c.draft_status = Some(
                                    "发送结果未知，已保留正文与草稿，请使用下方操作条只读核对或手动决定"
                                        .to_string(),
                                );
                            }
                            view.uncertain_submissions.insert(
                                uncertain_key.clone(),
                                UncertainSubmissionState {
                                    ctx,
                                    error_summary: summary.clone(),
                                    timed_out: err.is_timeout(),
                                    phase: UncertainReconcilePhase::Idle,
                                },
                            );
                            view.selected_uncertain_key = Some(uncertain_key);
                            view.show_error(summary, true, cx);
                        } else {
                            if let Some(mut restored) = resend_backup {
                                restored.error_summary = format!(
                                    "重发原快照明确失败（{err}），仍保留原未知结果核对入口"
                                );
                                view.uncertain_submissions
                                    .entry(uncertain_key.clone())
                                    .or_insert(restored);
                                view.selected_uncertain_key = Some(uncertain_key);
                            }
                            view.handle_discourse_error(&err, cx);
                        }
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn delete_draft_for_confirmed_submission(
        &self,
        ctx: &ComposerSubmissionContext,
        draft_seq: u32,
    ) {
        if ctx.draft_key.is_empty() || matches!(ctx.mode, ComposerMode::EditPost { .. }) {
            return;
        }
        let client = ctx.pinned_client.clone();
        let draft_key = ctx.draft_key.clone();
        self.tokio_rt.spawn(async move {
            let _ = client.delete_draft(&draft_key, draft_seq).await;
        });
    }

    pub(crate) fn reconcile_uncertain_submission(
        &mut self,
        key: UncertainSubmissionKey,
        cx: &mut Context<Self>,
    ) {
        if self.account_switch_in_flight {
            self.show_notice("正在切换账号，请稍候完成后再只读核对", cx);
            return;
        }
        let Some(state) = self.uncertain_submissions.get_mut(&key) else {
            return;
        };
        if state.ctx.site != self.active_site
            || state.ctx.session_gen != self.session_gen
            || state.ctx.author_user_id != self.current_user.as_ref().map(|u| u.id)
        {
            self.show_error("当前站点或登录会话已变更，无法核对跨站提交", false, cx);
            return;
        }
        if matches!(state.phase, UncertainReconcilePhase::Checking) {
            return;
        }
        let ctx = state.ctx.clone();
        match &ctx.mode {
            ComposerMode::NewTopic => {
                self.show_notice(
                    "新话题发布不支持尾流比对，请前往版块确认是否已发帖后手动选择操作",
                    cx,
                );
            }
            ComposerMode::EditPost {
                topic_id,
                post_id,
                post_number,
            } => {
                let target_tid = *topic_id;
                let target_pid = *post_id;
                let target_pno = *post_number;
                state.phase = UncertainReconcilePhase::Checking;
                cx.notify();
                let tokio_rt = self.tokio_rt.clone();
                let client = ctx.pinned_client.clone();
                let expected_raw = ctx.raw.clone();
                let submission_id = ctx.submission_id;
                let expected_site = ctx.site;
                let expected_session = ctx.session_gen;
                let expected_uid = ctx.author_user_id;

                cx.spawn(async move |this, cx| {
                    let res = spawn_tokio(&tokio_rt, async move {
                        client.fetch_post_raw_readonly(target_pid).await
                    })
                    .await
                    .unwrap_or_else(|e| Err(DiscourseError::Network(e.to_string())));

                    let _ = this.update(cx, |view, cx| {
                        let parked_match = view.account_switch_in_flight
                            && view.active_site == expected_site
                            && view.parked_switch_state.as_ref().is_some_and(|p| {
                                p.prev_identity.site == expected_site
                                    && p.prev_identity.session_gen == expected_session
                                    && p.prev_identity.user_id == expected_uid
                            });
                        let target_state = if parked_match {
                            view.parked_switch_state
                                .as_mut()
                                .and_then(|p| p.uncertain_submissions.get_mut(&key))
                        } else if view.active_site == expected_site
                            && !view.account_switch_in_flight
                            && view.session_gen == expected_session
                            && view.current_user.as_ref().map(|u| u.id) == expected_uid
                        {
                            view.uncertain_submissions.get_mut(&key)
                        } else {
                            None
                        };
                        let Some(state) = target_state else {
                            return;
                        };
                        if state.ctx.submission_id != submission_id {
                            return;
                        }
                        match res {
                            Ok(snap) => {
                                let matches_submitted = snap.id == target_pid
                                    && snap.raw.as_deref().is_some_and(|r| {
                                        normalize_post_raw_for_reconcile(r)
                                            == normalize_post_raw_for_reconcile(&expected_raw)
                                    });
                                state.phase = UncertainReconcilePhase::EditVerified {
                                    topic_id: target_tid,
                                    post_id: target_pid,
                                    post_number: target_pno,
                                    matches_submitted,
                                };
                            }
                            Err(err) => {
                                state.phase =
                                    UncertainReconcilePhase::CheckFailed(format!("{err}"));
                            }
                        }
                        if !parked_match {
                            cx.notify();
                        }
                    });
                })
                .detach();
            }
            ComposerMode::Reply { topic_id, .. } => {
                let target_tid = *topic_id;
                state.phase = UncertainReconcilePhase::Checking;
                cx.notify();

                let tokio_rt = self.tokio_rt.clone();
                let client = ctx.pinned_client.clone();
                let submission_id = ctx.submission_id;
                let expected_site = ctx.site;
                let expected_session = ctx.session_gen;
                let expected_uid = ctx.author_user_id;
                let pre_id = ctx.pre_submit_last_post_id;
                let pre_no = ctx.pre_submit_last_post_number;
                let author_uid = ctx.author_user_id;
                let author_uname = ctx.author_username.clone();
                let expected_reply_to = ctx.reply_to_post_number;
                let expected_raw = ctx.raw.clone();

                cx.spawn(async move |this, cx| {
                    let res: Result<Vec<ReadonlyPostSnapshot>, DiscourseError> =
                        spawn_tokio(&tokio_rt, async move {
                            let stream = client.fetch_topic_stream_readonly(target_tid).await?;
                            let candidate_ids = select_candidate_post_ids_for_reconcile(
                                &stream,
                                pre_id,
                                pre_no,
                                author_uid,
                                author_uname.as_deref(),
                            );
                            let mut stream_by_id: HashMap<u64, ReadonlyPostSnapshot> =
                                stream.posts.into_iter().map(|p| (p.id, p)).collect();
                            let mut matched = Vec::new();
                            for pid in candidate_ids {
                                let snap = if let Some(existing) = stream_by_id
                                    .remove(&pid)
                                    .filter(|p| p.raw.is_some())
                                {
                                    existing
                                } else {
                                    client.fetch_post_raw_readonly(pid).await?
                                };
                                if matches_uncertain_reply_candidate(
                                    author_uid,
                                    author_uname.as_deref(),
                                    target_tid,
                                    expected_reply_to,
                                    &expected_raw,
                                    pre_no,
                                    &snap,
                                ) {
                                    matched.push(snap);
                                }
                            }
                            Ok(matched)
                        })
                        .await
                        .unwrap_or_else(|e| Err(DiscourseError::Network(e.to_string())));

                    let _ = this.update(cx, |view, cx| {
                        let parked_match = view.account_switch_in_flight
                            && view.active_site == expected_site
                            && view.parked_switch_state.as_ref().is_some_and(|p| {
                                p.prev_identity.site == expected_site
                                    && p.prev_identity.session_gen == expected_session
                                    && p.prev_identity.user_id == expected_uid
                            });
                        let target_state = if parked_match {
                            view.parked_switch_state
                                .as_mut()
                                .and_then(|p| p.uncertain_submissions.get_mut(&key))
                        } else if view.active_site == expected_site
                            && !view.account_switch_in_flight
                            && view.session_gen == expected_session
                            && view.current_user.as_ref().map(|u| u.id) == expected_uid
                        {
                            view.uncertain_submissions.get_mut(&key)
                        } else {
                            None
                        };
                        let Some(state) = target_state else {
                            return;
                        };
                        if state.ctx.submission_id != submission_id {
                            return;
                        }
                        match res {
                            Ok(matches) => {
                                state.phase = if matches.len() == 1 {
                                    let m = &matches[0];
                                    UncertainReconcilePhase::FoundUniqueReply {
                                        topic_id: m.topic_id.unwrap_or(target_tid),
                                        post_id: m.id,
                                        post_number: m.post_number,
                                    }
                                } else if matches.len() > 1 {
                                    UncertainReconcilePhase::FoundMultipleReplies {
                                        count: matches.len(),
                                    }
                                } else {
                                    UncertainReconcilePhase::NotFoundYet
                                };
                            }
                            Err(err) => {
                                state.phase =
                                    UncertainReconcilePhase::CheckFailed(format!("{err}"));
                            }
                        }
                        if !parked_match {
                            cx.notify();
                        }
                    });
                })
                .detach();
            }
        }
    }

    pub(crate) fn view_uncertain_submission_target(
        &mut self,
        key: UncertainSubmissionKey,
        cx: &mut Context<Self>,
    ) {
        let Some(state) = self.uncertain_submissions.get(&key) else {
            return;
        };
        if state.ctx.site != self.active_site || state.ctx.session_gen != self.session_gen {
            self.show_error("当前站点或账号已变更，无法跳转查看该提交", false, cx);
            return;
        }
        let target = match state.phase {
            UncertainReconcilePhase::FoundUniqueReply {
                topic_id,
                post_number,
                ..
            } => Some((topic_id, Some(post_number))),
            UncertainReconcilePhase::EditVerified {
                topic_id,
                post_number,
                ..
            } => Some((topic_id, Some(post_number))),
            _ => state.ctx.topic_id.map(|tid| (tid, None)),
        };
        if let Some((tid, pno)) = target {
            self.open_topic_for_navigation(tid, pno, false, cx);
        }
    }

    pub(crate) fn confirm_uncertain_submission_published(
        &mut self,
        key: UncertainSubmissionKey,
        cx: &mut Context<Self>,
    ) {
        if self.account_switch_in_flight {
            self.show_notice("正在切换账号，请稍候完成后再确认", cx);
            return;
        }
        let Some(state_ref) = self.uncertain_submissions.get(&key) else {
            return;
        };
        if !uncertain_phase_has_confirm_evidence(&state_ref.phase) {
            self.show_error(
                "尚未从服务端只读核对到已发布的证据，不能清空草稿；请先核对或跳转查看确认",
                false,
                cx,
            );
            return;
        }
        let Some(state) = self.uncertain_submissions.remove(&key) else {
            return;
        };
        if self.selected_uncertain_key.as_ref() == Some(&key) {
            self.selected_uncertain_key = None;
        }
        let same_identity = state.ctx.site == self.active_site
            && state.ctx.session_gen == self.session_gen
            && state.ctx.author_user_id == self.current_user.as_ref().map(|u| u.id);
        if !same_identity {
            self.show_error("当前站点或账号已变更，已取消跨站草稿清理", false, cx);
            return;
        }
        let ctx = state.ctx;
        let active_composer_tuple = self.composer.as_ref().map(|c| {
            (
                c.instance_id,
                c.content_version,
                c.draft_saved_content_version,
                c.draft_key.as_str(),
            )
        });
        let (eval_delete, should_close_composer) = evaluate_post_submit_cleanup(
            true,
            self.active_composer_submission_id,
            ctx.submission_id,
            &ctx.mode,
            &ctx.draft_key,
            ctx.composer_instance_id,
            ctx.content_version,
            active_composer_tuple,
        );
        let ledger_entry = (!ctx.draft_key.is_empty())
            .then(|| {
                self.latest_cloud_draft_by_key
                    .get(&(ctx.site, ctx.author_user_id, ctx.draft_key.clone()))
            })
            .flatten();
        let can_delete_cloud_draft =
            eval_delete && cloud_ledger_allows_delete_draft(&ctx, ledger_entry);
        if !ctx.draft_key.is_empty() {
            self.composer_draft_gen = self.composer_draft_gen.wrapping_add(1);
            self.pending_draft_resave = false;
            self.last_saved_draft_fingerprint = None;
            if can_delete_cloud_draft {
                let _ = self.bump_draft_key_op_seq(
                    ctx.site,
                    ctx.author_user_id,
                    &ctx.draft_key,
                );
                self.latest_cloud_draft_by_key.remove(&(
                    ctx.site,
                    ctx.author_user_id,
                    ctx.draft_key.clone(),
                ));
                self.delete_draft_for_confirmed_submission(&ctx, ctx.draft_sequence);
            }
        }
        let mut kept_new_edits = false;
        if should_close_composer {
            self.composer = None;
            self.composer_minimized = false;
            self.reset_composer_draft_tracking();
        } else {
            let same_instance = self.active_composer_submission_id == Some(ctx.submission_id);
            if same_instance {
                self.active_composer_submission_id = None;
                kept_new_edits = true;
            }
            self.propagate_settled_draft_sequence_for_scope(
                &ctx,
                ctx.draft_sequence.saturating_add(1),
                same_instance,
                Some("原提交已确认发布，当前本地更新内容已保留（未自动上传以防覆盖他端草稿，请按需手动保存或发送）"),
            );
        }
        self.clear_toast(cx);
        match state.phase {
            UncertainReconcilePhase::FoundUniqueReply {
                topic_id,
                post_number,
                ..
            } => {
                self.topic_detail_cache.remove(&topic_id);
                self.open_topic_for_navigation(topic_id, Some(post_number), false, cx);
                self.show_notice(
                    if kept_new_edits {
                        format!("已确认旧提交（#{post_number} 楼）发布，当前新编辑已保留")
                    } else if can_delete_cloud_draft {
                        format!("已确认 #{post_number} 楼发布并清理草稿")
                    } else {
                        format!("已确认 #{post_number} 楼发布（保留现存草稿）")
                    },
                    cx,
                );
            }
            UncertainReconcilePhase::EditVerified {
                topic_id,
                post_number,
                ..
            } => {
                self.topic_detail_cache.remove(&topic_id);
                self.open_topic_for_navigation(topic_id, Some(post_number), false, cx);
                self.show_notice(
                    if kept_new_edits {
                        format!("已确认 #{post_number} 楼编辑生效，当前新增内容已保留")
                    } else {
                        format!("已确认 #{post_number} 楼编辑生效")
                    },
                    cx,
                );
            }
            _ => {
                self.show_notice("已确认提交并完成结算", cx);
            }
        }
        cx.notify();
    }

    pub(crate) fn resend_uncertain_submission(
        &mut self,
        key: UncertainSubmissionKey,
        cx: &mut Context<Self>,
    ) {
        if self.account_switch_in_flight {
            self.show_notice("正在切换账号，请稍候完成后再发送", cx);
            return;
        }
        let Some(state_ref) = self.uncertain_submissions.get(&key) else {
            return;
        };
        if state_ref.ctx.site != self.active_site
            || state_ref.ctx.session_gen != self.session_gen
            || state_ref.ctx.author_user_id != self.current_user.as_ref().map(|u| u.id)
        {
            self.show_error("当前站点或账号已切换，已阻止跨站重复发送", false, cx);
            return;
        }
        let target_key: InFlightSubmitTargetKey = (
            self.active_site,
            self.session_gen,
            self.current_user.as_ref().map(|u| u.id),
            state_ref.ctx.mode.target_key(),
        );
        if self.in_flight_submit_targets.contains_key(&target_key) {
            self.show_error("当前目标已有重发或提交请求正在发送中，请等待完成", false, cx);
            return;
        }
        if state_ref.ctx.raw.contains("<!-- uploading:") {
            self.show_error("原提交快照包含未完成上传占位符，请废弃提示并重新编辑上传", false, cx);
            return;
        }
        let open_composer_tuple = self.composer.as_ref().map(|c| {
            (
                c.instance_id,
                c.content_version,
                c.draft_saved_content_version,
                c.draft_key.as_str(),
            )
        });
        let active_uid = self.current_user.as_ref().map(|u| u.id);
        let dkey_tuple = (
            self.active_site,
            active_uid,
            state_ref.ctx.draft_key.clone(),
        );
        let latest_cloud = (!state_ref.ctx.draft_key.is_empty())
            .then(|| self.latest_cloud_draft_by_key.get(&dkey_tuple))
            .flatten();
        let in_flight_save = !state_ref.ctx.draft_key.is_empty()
            && self.in_flight_draft_keys.contains_key(&dkey_tuple);
        if let Err(msg) = check_resend_frozen_snapshot_allowed(
            &state_ref.ctx,
            open_composer_tuple,
            latest_cloud,
            in_flight_save,
        ) {
            self.show_error(msg, false, cx);
            return;
        }

        let exact_unchanged_composer = self.composer.as_ref().is_some_and(|c| {
            state_ref.ctx.composer_instance_id == Some(c.instance_id)
                && c.content_version == state_ref.ctx.content_version
        });
        if exact_unchanged_composer
            && self.composer.as_ref().is_some_and(|c| c.uploading_count > 0)
        {
            self.show_error("仍有图片或附件正在上传，请等待上传完成后再重新发送", false, cx);
            return;
        }

        let Some(state) = self.uncertain_submissions.remove(&key) else {
            return;
        };
        if self.selected_uncertain_key.as_ref() == Some(&key) {
            self.selected_uncertain_key = None;
        }
        // 显式重发始终使用原完整冻结快照（标题、标签、分类、正文、草稿序号全匹配）
        let mut next_ctx = state.ctx.clone();
        self.composer_submit_seq = self.composer_submit_seq.wrapping_add(1).max(1);
        next_ctx.submission_id = self.composer_submit_seq;
        next_ctx.pinned_client = self.client.pinned_write_client_for_current_session();

        self.increment_in_flight_submit_draft_key(
            next_ctx.site,
            next_ctx.author_user_id,
            &next_ctx.draft_key,
        );
        self.in_flight_submit_targets
            .insert(target_key, next_ctx.submission_id);
        self.in_flight_resend_backups
            .insert(next_ctx.submission_id, state);
        self.composer_draft_gen = self.composer_draft_gen.wrapping_add(1);
        self.pending_draft_resave = false;
        if exact_unchanged_composer && let Some(c) = self.composer.as_mut() {
            c.submitting = true;
            self.active_composer_submission_id = Some(next_ctx.submission_id);
        }
        self.clear_toast(cx);
        self.dispatch_composer_submission(next_ctx, cx);
        cx.notify();
    }

    pub(crate) fn dismiss_uncertain_submission(
        &mut self,
        key: UncertainSubmissionKey,
        cx: &mut Context<Self>,
    ) {
        if self.uncertain_submissions.remove(&key).is_some() {
            if self.selected_uncertain_key.as_ref() == Some(&key) {
                self.selected_uncertain_key = None;
            }
            self.clear_toast(cx);
            cx.notify();
        }
    }

    pub(crate) fn cycle_uncertain_submission(&mut self, cx: &mut Context<Self>) {
        let keys = self.current_session_uncertain_keys();
        if keys.len() <= 1 {
            return;
        }
        let cur = self.active_uncertain_submission_key();
        let next_idx = cur
            .as_ref()
            .and_then(|c| keys.iter().position(|k| k == c))
            .map(|i| (i + 1) % keys.len())
            .unwrap_or(0);
        self.selected_uncertain_key = Some(keys[next_idx].clone());
        cx.notify();
    }

    fn render_uncertain_submission_banner(
        &self,
        palette: &ClaudePalette,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let active_key = self.active_uncertain_submission_key()?;
        let state = self.uncertain_submissions.get(&active_key)?;
        if state.ctx.site != self.active_site
            || state.ctx.session_gen != self.session_gen
            || state.ctx.author_user_id != self.current_user.as_ref().map(|u| u.id)
        {
            return None;
        }
        let all_keys = self.current_session_uncertain_keys();
        let total_count = all_keys.len();
        let current_pos = all_keys
            .iter()
            .position(|k| k == &active_key)
            .map(|i| i + 1)
            .unwrap_or(1);
        let is_checking = matches!(state.phase, UncertainReconcilePhase::Checking);
        let can_reconcile = matches!(
            state.ctx.mode,
            ComposerMode::Reply { .. } | ComposerMode::EditPost { .. }
        );
        let target_tag = match &state.ctx.mode {
            ComposerMode::NewTopic => "新话题".to_string(),
            ComposerMode::Reply { topic_id, .. } => format!("话题 #{topic_id}"),
            ComposerMode::EditPost { post_number, .. } => format!("编辑 #{post_number} 楼"),
        };
        let prefix = if total_count > 1 {
            format!("[{current_pos}/{total_count} · {target_tag}] ")
        } else {
            String::new()
        };
        let (headline, detail_line) = match &state.phase {
            UncertainReconcilePhase::Idle => (
                if state.timed_out {
                    format!("{prefix}请求超时，发送结果未知（已保留正文与草稿，绝未自动重发）")
                } else {
                    format!("{prefix}发送结果未知（已保留正文与草稿，绝未自动重发）")
                },
                state.error_summary.clone(),
            ),
            UncertainReconcilePhase::Checking => (
                format!("{prefix}正在安全只读核对服务端发布状态..."),
                "仅执行只读快照查询，不会产生重复提交或访问计数副作用".to_string(),
            ),
            UncertainReconcilePhase::FoundUniqueReply { post_number, .. } => (
                format!("{prefix}检测到疑似已发布的 #{post_number} 楼"),
                "已比对作者、回复楼层与完整归一化源码，请手动确认或跳转核查".to_string(),
            ),
            UncertainReconcilePhase::FoundMultipleReplies { count } => (
                format!("{prefix}检测到 {count} 条疑似匹配的回帖"),
                "因存在多条相似内容无法自动确认唯一落点，请跳转查看后手动决定".to_string(),
            ),
            UncertainReconcilePhase::NotFoundYet => (
                format!("{prefix}暂未在话题尾部检测到匹配的已发布内容"),
                "可能仍在排队处理或尚未到达服务端，可稍候再次只读核对或手动重新发送".to_string(),
            ),
            UncertainReconcilePhase::EditVerified {
                post_number,
                matches_submitted: true,
                ..
            } => (
                format!("{prefix}检测到疑似已保存的 #{post_number} 楼最新内容"),
                "服务端该楼层源码与本次提交一致，请手动确认后清理编辑器".to_string(),
            ),
            UncertainReconcilePhase::EditVerified {
                post_number,
                matches_submitted: false,
                ..
            } => (
                format!("{prefix}服务端 #{post_number} 楼源码暂未体现本次修改"),
                "可稍候再次只读核对，或确认后重新发送编辑请求".to_string(),
            ),
            UncertainReconcilePhase::CheckFailed(msg) => (
                format!("{prefix}只读核对请求未能完成"),
                format!("原因: {msg}（正文与草稿已完整保留）"),
            ),
        };
        let can_view_target = matches!(
            state.phase,
            UncertainReconcilePhase::FoundUniqueReply { .. }
                | UncertainReconcilePhase::EditVerified { .. }
        ) || state.ctx.topic_id.is_some();
        let show_confirm_btn = !is_checking && uncertain_phase_has_confirm_evidence(&state.phase);
        let composer_modified_since_submit = self.composer.as_ref().is_some_and(|c| {
            state.ctx.composer_instance_id != Some(c.instance_id)
                || c.content_version != state.ctx.content_version
        });
        let confirm_btn_label = if composer_modified_since_submit {
            "确认旧提交已发布（保留当前新编辑）"
        } else {
            "确认已发布并清空草稿"
        };
        let key_dismiss_top = active_key.clone();
        let key_reconcile = active_key.clone();
        let key_view = active_key.clone();
        let key_confirm = active_key.clone();
        let key_dismiss_bottom = active_key.clone();
        let key_resend = active_key.clone();
        let resend_in_flight = self.in_flight_submit_targets.contains_key(&(
            state.ctx.site,
            state.ctx.session_gen,
            state.ctx.author_user_id,
            state.ctx.mode.target_key(),
        ));

        Some(
            div()
                .id("uncertain-submit-host")
                .absolute()
                .bottom(px(14.))
                .left_0()
                .right_0()
                .flex()
                .justify_center()
                .px_6()
                .child(
                    v_flex()
                        .id("uncertain-submit-bar")
                        .occlude()
                        .w_full()
                        .max_w(px(760.))
                        .p_3()
                        .gap_2()
                        .rounded(px(12.))
                        .bg(palette.surface1)
                        .border_1()
                        .border_color(palette.warning.opacity(0.75))
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .child(
                            h_flex()
                                .items_center()
                                .justify_between()
                                .gap_2()
                                .child(
                                    h_flex()
                                        .items_center()
                                        .gap_2()
                                        .min_w_0()
                                        .flex_1()
                                        .child(
                                            Icon::new(IconName::TriangleAlert)
                                                .size(px(15.))
                                                .text_color(palette.warning),
                                        )
                                        .child(
                                            div()
                                                .text_size(px(13.))
                                                .font_semibold()
                                                .text_color(palette.text_primary)
                                                .truncate()
                                                .child(headline),
                                        ),
                                )
                                .when(total_count > 1, |row| {
                                    row.child(
                                        Button::new("uncertain-next-btn")
                                            .ghost()
                                            .small()
                                            .label("切换下一条")
                                            .on_click(cx.listener(|view, _, _, cx| {
                                                view.cycle_uncertain_submission(cx);
                                            })),
                                    )
                                })
                                .child(
                                    Button::new("uncertain-dismiss-btn")
                                        .ghost()
                                        .small()
                                        .icon(IconName::Close)
                                        .on_click(cx.listener(move |view, _, _, cx| {
                                            view.dismiss_uncertain_submission(
                                                key_dismiss_top.clone(),
                                                cx,
                                            );
                                        })),
                                ),
                        )
                        .child(
                            div()
                                .text_size(px(12.))
                                .text_color(palette.text_secondary)
                                .child(detail_line),
                        )
                        .child(
                            h_flex()
                                .flex_wrap()
                                .items_center()
                                .gap_2()
                                .when(can_reconcile, |row| {
                                    let k = key_reconcile.clone();
                                    row.child(
                                        Button::new("uncertain-reconcile-btn")
                                            .outline()
                                            .small()
                                            .disabled(is_checking)
                                            .icon(if is_checking {
                                                IconName::LoaderCircle
                                            } else {
                                                IconName::Search
                                            })
                                            .label(if is_checking {
                                                "只读核对中..."
                                            } else {
                                                "只读核对状态"
                                            })
                                            .on_click(cx.listener(move |view, _, _, cx| {
                                                view.reconcile_uncertain_submission(k.clone(), cx);
                                            })),
                                    )
                                })
                                .when(can_view_target, |row| {
                                    let k = key_view.clone();
                                    row.child(
                                        Button::new("uncertain-jump-btn")
                                            .ghost()
                                            .small()
                                            .label("跳转查看")
                                            .on_click(cx.listener(move |view, _, _, cx| {
                                                view.view_uncertain_submission_target(
                                                    k.clone(),
                                                    cx,
                                                );
                                            })),
                                    )
                                })
                                .when(show_confirm_btn, |row| {
                                    let k = key_confirm.clone();
                                    row.child(
                                        Button::new("uncertain-confirm-published-btn")
                                            .primary()
                                            .small()
                                            .label(confirm_btn_label)
                                            .on_click(cx.listener(move |view, _, _, cx| {
                                                view.confirm_uncertain_submission_published(
                                                    k.clone(),
                                                    cx,
                                                );
                                            })),
                                    )
                                })
                                .when(!is_checking && !show_confirm_btn, |row| {
                                    let k = key_dismiss_bottom.clone();
                                    row.child(
                                        Button::new("uncertain-keep-draft-dismiss-btn")
                                            .ghost()
                                            .small()
                                            .label("保留草稿并关闭提示")
                                            .on_click(cx.listener(move |view, _, _, cx| {
                                                view.dismiss_uncertain_submission(k.clone(), cx);
                                            })),
                                    )
                                })
                                .child(
                                    Button::new("uncertain-resend-btn")
                                        .outline()
                                        .small()
                                        .disabled(
                                            is_checking
                                                || self.account_switch_in_flight
                                                || resend_in_flight,
                                        )
                                        .label(if composer_modified_since_submit {
                                            "重新发送原快照"
                                        } else {
                                            "重新发送"
                                        })
                                        .on_click(cx.listener(move |view, _, _, cx| {
                                            view.resend_uncertain_submission(
                                                key_resend.clone(),
                                                cx,
                                            );
                                        })),
                                ),
                        ),
                )
                .into_any_element(),
        )
    }

    // ---------- Stage 3：楼层与话题互动（点赞 / 表情回应 / 书签 / 订阅等级） ----------

    pub(crate) fn toggle_post_like(&mut self, post_id: u64, cx: &mut Context<Self>) {
        let Some(active) = self.detail.as_ref() else {
            return;
        };
        let Some(prev_post) = active
            .rendered_posts
            .iter()
            .find(|r| r.post.id == post_id)
            .map(|r| &r.post)
        else {
            return;
        };
        // 与 CFluxDo 及 Discourse Reactions 保持统一：已有任意回应时再次点击即取消当前回应，否则切换 heart
        let target_reaction = prev_post
            .current_user_reaction
            .clone()
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "heart".to_string());
        self.toggle_post_reaction(post_id, target_reaction, cx);
    }

    pub(crate) fn on_reaction_btn_hover(
        &mut self,
        post_id: u64,
        bounds: Bounds<Pixels>,
        hovered: bool,
        cx: &mut Context<Self>,
    ) {
        self.reaction_hover_gen = self.reaction_hover_gen.wrapping_add(1);
        let gen_id = self.reaction_hover_gen;
        if hovered {
            self.reaction_btn_hovered = Some(post_id);
            if let Some((open_pid, open_bounds)) = &mut self.hover_reaction_picker
                && *open_pid == post_id
            {
                *open_bounds = bounds;
                return;
            }
            cx.spawn(async move |this, cx| {
                cx.background_executor()
                    .timer(Duration::from_millis(240))
                    .await;
                let _ = this.update(cx, |view, cx| {
                    if view.reaction_hover_gen == gen_id
                        && view.reaction_btn_hovered == Some(post_id)
                        && !view.timeline_scrub_drag
                    {
                        view.post_more_menu = None;
                        view.hover_reaction_picker = Some((post_id, bounds));
                        cx.notify();
                    }
                });
            })
            .detach();
        } else if self.reaction_btn_hovered == Some(post_id) {
            self.reaction_btn_hovered = None;
            cx.spawn(async move |this, cx| {
                cx.background_executor()
                    .timer(Duration::from_millis(180))
                    .await;
                let _ = this.update(cx, |view, cx| {
                    if view.reaction_hover_gen == gen_id
                        && !view.reaction_popup_hovered
                        && view.reaction_btn_hovered.is_none()
                        && view.hover_reaction_picker.take().is_some()
                    {
                        cx.notify();
                    }
                });
            })
            .detach();
        }
    }

    pub(crate) fn on_reaction_popup_hover(&mut self, hovered: bool, cx: &mut Context<Self>) {
        self.reaction_popup_hovered = hovered;
        self.reaction_hover_gen = self.reaction_hover_gen.wrapping_add(1);
        let gen_id = self.reaction_hover_gen;
        if !hovered && self.reaction_btn_hovered.is_none() {
            cx.spawn(async move |this, cx| {
                cx.background_executor()
                    .timer(Duration::from_millis(180))
                    .await;
                let _ = this.update(cx, |view, cx| {
                    if view.reaction_hover_gen == gen_id
                        && !view.reaction_popup_hovered
                        && view.reaction_btn_hovered.is_none()
                        && view.hover_reaction_picker.take().is_some()
                    {
                        cx.notify();
                    }
                });
            })
            .detach();
        }
    }

    pub(crate) fn close_hover_reaction_picker(&mut self, cx: &mut Context<Self>) {
        self.reaction_btn_hovered = None;
        self.reaction_popup_hovered = false;
        self.reaction_hover_gen = self.reaction_hover_gen.wrapping_add(1);
        if self.hover_reaction_picker.take().is_some() {
            cx.notify();
        }
    }

    pub(crate) fn clear_hover_overlays(&mut self) {
        self.hover_reaction_picker = None;
        self.reaction_btn_hovered = None;
        self.reaction_popup_hovered = false;
        self.reaction_hover_gen = self.reaction_hover_gen.wrapping_add(1);
        self.boost_hover_card = None;
        self.boost_chip_hovered = None;
        self.boost_popup_hovered = false;
        self.boost_hover_gen = self.boost_hover_gen.wrapping_add(1);
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn on_boost_chip_hover(
        &mut self,
        boost_id: i64,
        topic_id: u64,
        username: String,
        fallback_display_name: String,
        fallback_avatar_url: Option<String>,
        anchor_bounds: Bounds<Pixels>,
        hovered: bool,
        cx: &mut Context<Self>,
    ) {
        self.boost_hover_gen = self.boost_hover_gen.wrapping_add(1);
        let gen_id = self.boost_hover_gen;
        if hovered {
            self.boost_chip_hovered = Some(boost_id);
            if let Some(open) = self.boost_hover_card.as_mut()
                && open.boost_id == boost_id
            {
                open.anchor_bounds = anchor_bounds;
                return;
            }
            cx.spawn(async move |this, cx| {
                cx.background_executor()
                    .timer(Duration::from_millis(400))
                    .await;
                let fetch_ctx = this
                    .update(cx, |view, cx| {
                        if view.boost_hover_gen != gen_id
                            || view.boost_chip_hovered != Some(boost_id)
                            || view.timeline_scrub_drag
                        {
                            return None;
                        }
                        view.post_more_menu = None;
                        let key = username.to_ascii_lowercase();
                        let cached = view.user_card_cache.get(&key).cloned();
                        let needs_fetch = cached.is_none();
                        view.boost_hover_card = Some(BoostHoverCardState {
                            boost_id,
                            topic_id,
                            username: username.clone(),
                            fallback_display_name,
                            fallback_avatar_url,
                            anchor_bounds,
                            loading: needs_fetch,
                            error: None,
                            card: cached,
                        });
                        cx.notify();
                        if needs_fetch {
                            Some((view.client.clone(), view.tokio_rt.clone(), username))
                        } else {
                            None
                        }
                    })
                    .ok()
                    .flatten();

                let Some((client, tokio_rt, target_uname)) = fetch_ctx else {
                    return;
                };
                let res = spawn_tokio(&tokio_rt, async move {
                    client.fetch_user_card(&target_uname, Some(topic_id)).await
                })
                .await
                .unwrap_or_else(|e| Err(DiscourseError::Network(e.to_string())));

                let _ = this.update(cx, |view, cx| {
                    if let Ok(ref info) = res {
                        view.user_card_cache
                            .insert(info.username.to_ascii_lowercase(), info.clone());
                    }
                    let Some(hover_state) = view.boost_hover_card.as_mut() else {
                        return;
                    };
                    if hover_state.boost_id != boost_id {
                        return;
                    }
                    hover_state.loading = false;
                    match res {
                        Ok(info) => hover_state.card = Some(info),
                        Err(err) => hover_state.error = Some(err.to_string()),
                    }
                    cx.notify();
                });
            })
            .detach();
        } else if self.boost_chip_hovered == Some(boost_id) {
            self.boost_chip_hovered = None;
            cx.spawn(async move |this, cx| {
                cx.background_executor()
                    .timer(Duration::from_millis(200))
                    .await;
                let _ = this.update(cx, |view, cx| {
                    if view.boost_hover_gen == gen_id
                        && !view.boost_popup_hovered
                        && view.boost_chip_hovered.is_none()
                        && view.boost_hover_card.take().is_some()
                    {
                        cx.notify();
                    }
                });
            })
            .detach();
        }
    }

    pub(crate) fn on_boost_popup_hover(&mut self, hovered: bool, cx: &mut Context<Self>) {
        self.boost_popup_hovered = hovered;
        self.boost_hover_gen = self.boost_hover_gen.wrapping_add(1);
        let gen_id = self.boost_hover_gen;
        if !hovered && self.boost_chip_hovered.is_none() {
            cx.spawn(async move |this, cx| {
                cx.background_executor()
                    .timer(Duration::from_millis(200))
                    .await;
                let _ = this.update(cx, |view, cx| {
                    if view.boost_hover_gen == gen_id
                        && !view.boost_popup_hovered
                        && view.boost_chip_hovered.is_none()
                        && view.boost_hover_card.take().is_some()
                    {
                        cx.notify();
                    }
                });
            })
            .detach();
        }
    }

    pub(crate) fn close_boost_hover_card(&mut self, cx: &mut Context<Self>) {
        self.boost_chip_hovered = None;
        self.boost_popup_hovered = false;
        self.boost_hover_gen = self.boost_hover_gen.wrapping_add(1);
        if self.boost_hover_card.take().is_some() {
            cx.notify();
        }
    }

    pub(crate) fn toggle_post_images(&mut self, post_id: u64, cx: &mut Context<Self>) {
        if !self.expanded_post_images.insert(post_id) {
            self.expanded_post_images.remove(&post_id);
        }
        cx.notify();
    }

    pub(crate) fn toggle_post_replies(
        &mut self,
        post_id: u64,
        post_number: u32,
        cx: &mut Context<Self>,
    ) {
        if self.expanded_post_replies.remove(&post_id).is_some() {
            cx.notify();
            return;
        }
        if self.loading_post_replies.contains(&post_id) {
            return;
        }
        let Some(active) = &self.detail else {
            return;
        };
        let topic_id = active.data.id;
        let local_fallback: Vec<TopicPost> = active
            .rendered_posts
            .iter()
            .filter(|rp| rp.post.reply_to_post_number == Some(post_number) && rp.post.id != post_id)
            .map(|rp| rp.post.clone())
            .collect();

        self.loading_post_replies.insert(post_id);
        cx.notify();

        let expected_switch_gen = self.site_switch_gen;
        let expected_identity = self.current_identity_key();
        let expected_detail_gen = self.committed_detail_gen;
        let client = self.client.pinned_to_current_session();
        let tokio_rt = self.tokio_rt.clone();
        cx.spawn(async move |this, cx| {
            let res = spawn_tokio(&tokio_rt, async move {
                client.fetch_post_replies(post_id).await
            })
            .await
            .unwrap_or_else(|e| Err(DiscourseError::Network(e.to_string())));

            let _ = this.update(cx, |view, cx| {
                if view.site_switch_gen != expected_switch_gen
                    || view.account_switch_in_flight
                    || view.current_identity_key() != expected_identity
                    || view.committed_detail_gen != expected_detail_gen
                    || view.selected_topic_id != Some(topic_id)
                {
                    return;
                }
                view.loading_post_replies.remove(&post_id);
                match res {
                    Ok(replies) if !replies.is_empty() => {
                        view.expanded_post_replies.insert(post_id, replies);
                    }
                    Ok(_) => {
                        if !local_fallback.is_empty() {
                            view.expanded_post_replies.insert(post_id, local_fallback);
                        } else {
                            view.show_notice(format!("#{post_number} 暂无可展示的子回复"), cx);
                        }
                    }
                    Err(err) => {
                        if !local_fallback.is_empty() {
                            view.expanded_post_replies.insert(post_id, local_fallback);
                        } else {
                            view.handle_discourse_error(&err, cx);
                        }
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(crate) fn open_post_more_menu(
        &mut self,
        post_id: u64,
        post_number: u32,
        position: Point<Pixels>,
        cx: &mut Context<Self>,
    ) {
        self.tab_context_menu = None;
        self.rail_cat_context_menu = None;
        self.clear_hover_overlays();
        self.post_more_menu = Some((post_id, post_number, position));
        cx.notify();
    }

    pub(crate) fn close_post_more_menu(&mut self, cx: &mut Context<Self>) {
        if self.post_more_menu.take().is_some() {
            cx.notify();
        }
    }

    pub(crate) fn copy_post_content(&mut self, post_id: u64, cx: &mut Context<Self>) {
        let Some(active) = &self.detail else {
            return;
        };
        let Some(rp) = active.rendered_posts.iter().find(|r| r.post.id == post_id) else {
            return;
        };
        let post_no = rp.post.post_number;
        let text = rp
            .post
            .raw
            .as_deref()
            .filter(|s| !s.trim().is_empty())
            .map(str::to_string)
            .unwrap_or_else(|| strip_html_plain_text(rp.clean_html.as_ref()));
        cx.write_to_clipboard(ClipboardItem::new_string(text));
        self.show_notice(format!("已复制 #{post_no} 楼正文内容到剪贴板"), cx);
    }

    pub(crate) fn open_post_in_browser(&mut self, post_number: u32, cx: &mut Context<Self>) {
        let Some(active) = &self.detail else {
            return;
        };
        let url = format!(
            "{}/t/{}/{}/{post_number}",
            self.site_origin(),
            active.data.slug,
            active.data.id
        );
        self.open_external_link(&url, format!("{} (#{post_number})", active.data.title), cx);
    }

    pub(crate) fn quote_reply_post(
        &mut self,
        post_id: u64,
        post_number: u32,
        username: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let snippet = self
            .detail
            .as_ref()
            .and_then(|d| {
                let tid = d.data.id;
                d.rendered_posts.iter().find(|rp| rp.post.id == post_id).map(|rp| {
                    let body_src = rp
                        .post
                        .raw
                        .as_deref()
                        .filter(|s| !s.trim().is_empty())
                        .map(str::to_string)
                        .unwrap_or_else(|| strip_html_plain_text(rp.clean_html.as_ref()));
                    let truncated: String = body_src.trim().chars().take(240).collect();
                    format!("[quote=\"{username}, post:{post_number}, topic:{tid}\"]\n{truncated}\n[/quote]\n\n")
                })
            })
            .unwrap_or_default();

        self.open_reply_composer(Some(post_number), Some(username), window, cx);
        if !snippet.is_empty() && self.composer.is_some() {
            self.composer_body_input
                .update(cx, |s, cx| s.set_value(snippet, window, cx));
            self.bump_composer_content_version();
        }
    }

    pub(crate) fn is_details_block_open(
        &self,
        post_id: u64,
        block_idx: usize,
        default_open: bool,
    ) -> bool {
        default_open ^ self.toggled_details_blocks.contains(&(post_id, block_idx))
    }

    pub(crate) fn toggle_details_block(
        &mut self,
        post_id: u64,
        block_idx: usize,
        cx: &mut Context<Self>,
    ) {
        let key = (post_id, block_idx);
        if !self.toggled_details_blocks.remove(&key) {
            self.toggled_details_blocks.insert(key);
        }
        cx.notify();
    }

    pub(crate) fn toggle_spoiler_block(
        &mut self,
        post_id: u64,
        block_idx: usize,
        cx: &mut Context<Self>,
    ) {
        let key = (post_id, block_idx);
        if !self.revealed_spoiler_blocks.remove(&key) {
            self.revealed_spoiler_blocks.insert(key);
        }
        cx.notify();
    }

    pub(crate) fn toggle_poll_option_selection(
        &mut self,
        post_id: u64,
        poll_name: String,
        option_id: String,
        max_choices: Option<u32>,
        cx: &mut Context<Self>,
    ) {
        let key = (post_id, poll_name);
        let selected = self.poll_pending_selections.entry(key).or_default();
        if let Some(pos) = selected.iter().position(|id| id == &option_id) {
            selected.remove(pos);
        } else {
            if let Some(max_c) = max_choices
                && max_c > 0
                && selected.len() >= max_c as usize
            {
                self.show_notice(format!("该投票最多可选 {max_c} 项"), cx);
                return;
            }
            selected.push(option_id);
        }
        cx.notify();
    }

    fn apply_poll_update_in_place(
        &mut self,
        post_id: u64,
        poll_name: &str,
        updated_poll: PostPoll,
        votes: Option<Vec<String>>,
    ) {
        let apply_to_post = |post: &mut TopicPost| {
            if let Some(slot) = post.polls.iter_mut().find(|p| p.name == poll_name) {
                *slot = updated_poll.clone();
            } else {
                post.polls.push(updated_poll.clone());
            }
            match &votes {
                Some(v) => {
                    post.polls_votes.insert(poll_name.to_string(), v.clone());
                }
                None => {
                    post.polls_votes.remove(poll_name);
                }
            }
        };

        let mut cache_snapshot: Option<ActiveTopicDetail> = None;
        if let Some(active) = self.detail.as_mut()
            && let Some(rp) = active.rendered_posts.iter_mut().find(|r| r.post.id == post_id)
        {
            apply_to_post(&mut rp.post);
            if let Some(raw_p) = active.data.posts.iter_mut().find(|p| p.id == post_id) {
                apply_to_post(raw_p);
            }
            cache_snapshot = Some(active.clone());
        }
        if let Some(snapshot) = cache_snapshot {
            self.cache_topic_detail(&snapshot);
        } else {
            for cached in self.topic_detail_cache.values_mut() {
                if let Some(rp) = cached.rendered_posts.iter_mut().find(|r| r.post.id == post_id) {
                    apply_to_post(&mut rp.post);
                    if let Some(raw_p) = cached.data.posts.iter_mut().find(|p| p.id == post_id) {
                        apply_to_post(raw_p);
                    }
                    break;
                }
            }
        }
    }

    pub(crate) fn submit_poll_vote(
        &mut self,
        post_id: u64,
        poll_name: String,
        options: Vec<String>,
        cx: &mut Context<Self>,
    ) {
        if !self.require_login("参与投票", cx) {
            return;
        }
        if self.detail_identity != Some(self.current_identity_key()) {
            return;
        }
        let Some(topic_id) = self.detail.as_ref().map(|d| d.data.id) else {
            return;
        };
        if options.is_empty() {
            self.show_notice("请至少选择一个投票选项", cx);
            return;
        }
        let key = (post_id, poll_name.clone());
        if !self.poll_voting_keys.insert(key.clone()) {
            return;
        }
        cx.notify();

        let (scope, client) = self.snapshot_ui_write_scope();
        let tokio_rt = self.tokio_rt.clone();
        cx.spawn(async move |this, cx| {
            let pname = poll_name.clone();
            let opts = options.clone();
            let res = spawn_tokio(&tokio_rt, async move {
                client.vote_poll(post_id, &pname, &opts).await
            })
            .await
            .unwrap_or_else(|e| Err(DiscourseError::Network(e.to_string())));

            let _ = this.update(cx, |view, cx| {
                if !view.ui_write_identity_matches(scope) {
                    return;
                }
                view.poll_voting_keys.remove(&key);
                match res {
                    Ok((updated_poll, voted)) => {
                        view.poll_pending_selections.remove(&key);
                        if view.ui_write_detail_matches(scope, topic_id) {
                            view.apply_poll_update_in_place(
                                post_id,
                                &poll_name,
                                updated_poll,
                                Some(voted),
                            );
                        }
                        view.show_notice("投票成功", cx);
                    }
                    Err(err) => {
                        view.handle_discourse_error(&err, cx);
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(crate) fn remove_post_poll_vote(
        &mut self,
        post_id: u64,
        poll_name: String,
        cx: &mut Context<Self>,
    ) {
        if !self.require_login("撤销投票", cx) {
            return;
        }
        if self.detail_identity != Some(self.current_identity_key()) {
            return;
        }
        let Some(topic_id) = self.detail.as_ref().map(|d| d.data.id) else {
            return;
        };
        let key = (post_id, poll_name.clone());
        if !self.poll_voting_keys.insert(key.clone()) {
            return;
        }
        cx.notify();

        let (scope, client) = self.snapshot_ui_write_scope();
        let tokio_rt = self.tokio_rt.clone();
        cx.spawn(async move |this, cx| {
            let pname = poll_name.clone();
            let res = spawn_tokio(&tokio_rt, async move {
                client.remove_poll_vote(post_id, &pname).await
            })
            .await
            .unwrap_or_else(|e| Err(DiscourseError::Network(e.to_string())));

            let _ = this.update(cx, |view, cx| {
                if !view.ui_write_identity_matches(scope) {
                    return;
                }
                view.poll_voting_keys.remove(&key);
                match res {
                    Ok(updated_poll) => {
                        view.poll_pending_selections.remove(&key);
                        if view.ui_write_detail_matches(scope, topic_id) {
                            view.apply_poll_update_in_place(post_id, &poll_name, updated_poll, None);
                        }
                        view.show_notice("已撤销投票", cx);
                    }
                    Err(err) => {
                        view.handle_discourse_error(&err, cx);
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(crate) fn open_post_context_menu(
        &mut self,
        post_id: u64,
        post_number: u32,
        username: String,
        selected_text: String,
        position: Point<Pixels>,
        cx: &mut Context<Self>,
    ) {
        let Some(topic_id) = self.detail.as_ref().map(|d| d.data.id) else {
            return;
        };
        self.tab_context_menu = None;
        self.rail_cat_context_menu = None;
        self.post_more_menu = None;
        self.clear_hover_overlays();
        let normalized = selected_text
            .trim()
            .chars()
            .take(800)
            .collect::<String>();
        let selected_opt = if normalized.is_empty() {
            None
        } else {
            Some(normalized)
        };
        self.post_context_menu = Some(PostContextMenuState {
            post_id,
            post_number,
            username,
            topic_id,
            selected_text: selected_opt,
            position,
        });
        cx.notify();
    }

    pub(crate) fn close_post_context_menu(&mut self, cx: &mut Context<Self>) {
        if self.post_context_menu.take().is_some() {
            cx.notify();
        }
    }

    pub(crate) fn quote_selected_text_reply(
        &mut self,
        topic_id: u64,
        post_number: u32,
        username: String,
        selected_text: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.require_login("发表引用回复", cx) {
            return;
        }
        let trimmed = selected_text.trim();
        if trimmed.is_empty() {
            return;
        }
        let quote_block = format!(
            "[quote=\"{username}, post:{post_number}, topic:{topic_id}\"]\n{trimmed}\n[/quote]\n\n"
        );
        let reuse_same_topic = matches!(
            &self.composer,
            Some(ComposerState {
                mode: ComposerMode::Reply { topic_id: tid, .. },
                ..
            }) if *tid == topic_id
        );
        if reuse_same_topic {
            self.composer_minimized = false;
            self.composer_body_input.update(cx, |s, cx| {
                let cur = s.value().to_string();
                let next = if cur.trim().is_empty() {
                    quote_block
                } else if cur.ends_with('\n') {
                    format!("{cur}\n{quote_block}")
                } else {
                    format!("{cur}\n\n{quote_block}")
                };
                let end_pos = byte_offset_to_input_position(&next, next.len());
                s.set_value(next, window, cx);
                s.set_cursor_position(end_pos, window, cx);
            });
            self.bump_composer_content_version();
            self.handle_composer_text_changed(cx);
            cx.notify();
        } else {
            self.open_reply_composer(Some(post_number), Some(username), window, cx);
            if self.composer.is_some() {
                let end_pos = byte_offset_to_input_position(&quote_block, quote_block.len());
                self.composer_body_input.update(cx, |s, cx| {
                    s.set_value(quote_block, window, cx);
                    s.set_cursor_position(end_pos, window, cx);
                });
                self.bump_composer_content_version();
                self.handle_composer_text_changed(cx);
                cx.notify();
            }
        }
    }

    pub(crate) fn open_flag_post_dialog(
        &mut self,
        post_id: u64,
        post_number: u32,
        username: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.require_login("举报楼层", cx) {
            return;
        }
        self.close_floating_overlays_only();
        self.flag_reason_input
            .update(cx, |s, cx| s.set_value("", window, cx));
        self.flag_post_dialog = Some(FlagPostDialogState {
            post_id,
            post_number,
            username,
            selected_reason_id: linuxdo_discourse::DEFAULT_FLAG_REASONS[0].id,
            submitting: false,
        });
        cx.notify();
    }

    pub(crate) fn select_flag_reason(&mut self, reason_id: u32, cx: &mut Context<Self>) {
        if let Some(dialog) = self.flag_post_dialog.as_mut()
            && !dialog.submitting
        {
            dialog.selected_reason_id = reason_id;
            cx.notify();
        }
    }

    pub(crate) fn close_flag_post_dialog(&mut self, cx: &mut Context<Self>) {
        if self.flag_post_dialog.take().is_some() {
            cx.notify();
        }
    }

    pub(crate) fn submit_flag_post(&mut self, cx: &mut Context<Self>) {
        if !self.require_login("提交举报反馈", cx) {
            return;
        }
        let Some(dialog) = self.flag_post_dialog.as_ref() else {
            return;
        };
        if dialog.submitting {
            return;
        }
        let reason_id = dialog.selected_reason_id;
        let post_id = dialog.post_id;
        let post_no = dialog.post_number;
        let require_msg = linuxdo_discourse::DEFAULT_FLAG_REASONS
            .iter()
            .find(|r| r.id == reason_id)
            .is_some_and(|r| r.require_message);
        let msg = self.flag_reason_input.read(cx).value().trim().to_string();
        if require_msg && msg.chars().count() < 5 {
            self.show_notice("选择「其他问题」时请至少填写 5 个字的补充说明", cx);
            return;
        }

        if let Some(d) = self.flag_post_dialog.as_mut() {
            d.submitting = true;
        }
        cx.notify();

        let (scope, client) = self.snapshot_ui_write_scope();
        let tokio_rt = self.tokio_rt.clone();
        let msg_opt = if msg.is_empty() { None } else { Some(msg) };
        cx.spawn(async move |this, cx| {
            let res = spawn_tokio(&tokio_rt, async move {
                client.flag_post(post_id, reason_id, msg_opt.as_deref()).await
            })
            .await
            .unwrap_or_else(|e| Err(DiscourseError::Network(e.to_string())));

            let _ = this.update(cx, |view, cx| {
                if !view.ui_write_identity_matches(scope) {
                    return;
                }
                match res {
                    Ok(()) => {
                        if view
                            .flag_post_dialog
                            .as_ref()
                            .is_some_and(|d| d.post_id == post_id)
                        {
                            view.flag_post_dialog = None;
                        }
                        view.show_notice(format!("已提交对 #{post_no} 楼的举报反馈"), cx);
                        cx.notify();
                    }
                    Err(err) => {
                        if let Some(d) = view.flag_post_dialog.as_mut()
                            && d.post_id == post_id
                        {
                            d.submitting = false;
                        }
                        view.handle_discourse_error(&err, cx);
                        cx.notify();
                    }
                }
            });
        })
        .detach();
    }

    pub(crate) fn open_boost_dialog(
        &mut self,
        post_id: u64,
        post_number: u32,
        username: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.require_login("发送 Boost 评价", cx) {
            return;
        }
        self.close_floating_overlays_only();
        self.boost_input
            .update(cx, |s, cx| s.set_value("", window, cx));
        self.boost_dialog = Some(BoostDialogState {
            post_id,
            post_number,
            username,
            submitting: false,
        });
        let handle = self.boost_input.read(cx).focus_handle(cx);
        handle.focus(window, cx);
        cx.notify();
    }

    pub(crate) fn close_boost_dialog(&mut self, cx: &mut Context<Self>) {
        if self.boost_dialog.take().is_some() {
            cx.notify();
        }
    }

    pub(crate) fn submit_post_boost(&mut self, cx: &mut Context<Self>) {
        if !self.require_login("发送 Boost 评价", cx) {
            return;
        }
        if self.detail_identity != Some(self.current_identity_key()) {
            return;
        }
        let Some(topic_id) = self.detail.as_ref().map(|d| d.data.id) else {
            return;
        };
        let Some(dialog) = self.boost_dialog.as_ref() else {
            return;
        };
        if dialog.submitting {
            return;
        }
        let post_id = dialog.post_id;
        let post_no = dialog.post_number;
        let raw = self.boost_input.read(cx).value().trim().to_string();
        let char_count = raw.chars().count();
        if char_count == 0 {
            self.show_error("Boost 内容不能为空", false, cx);
            return;
        }
        if char_count > 16 {
            self.show_error(
                format!("Boost 最多允许 16 个字符（当前 {char_count} 字符）"),
                false,
                cx,
            );
            return;
        }

        if let Some(d) = self.boost_dialog.as_mut() {
            d.submitting = true;
        }
        cx.notify();

        let (scope, client) = self.snapshot_ui_write_scope();
        let tokio_rt = self.tokio_rt.clone();
        let my_uid = self.current_user.as_ref().map(|u| u.id as i64);
        cx.spawn(async move |this, cx| {
            let res = spawn_tokio(&tokio_rt, async move {
                client.create_post_boost(post_id, &raw).await
            })
            .await
            .unwrap_or_else(|e| Err(DiscourseError::Network(e.to_string())));

            let _ = this.update(cx, |view, cx| {
                if !view.ui_write_identity_matches(scope) {
                    return;
                }
                match res {
                    Ok(mut boost) => {
                        if !boost.can_delete && my_uid.is_some_and(|uid| boost.user_id == uid) {
                            boost.can_delete = true;
                        }
                        view.update_detail_or_cache_for_scope(scope, topic_id, |active| {
                            active.update_post_in_place(post_id, |post| {
                                if !post.boosts.iter().any(|b| b.id == boost.id) {
                                    post.boosts.push(boost.clone());
                                }
                            });
                        });
                        if view
                            .boost_dialog
                            .as_ref()
                            .is_some_and(|d| d.post_id == post_id)
                        {
                            view.boost_dialog = None;
                        }
                        view.show_notice(format!("已在 #{post_no} 楼发送 Boost 气泡"), cx);
                        cx.notify();
                    }
                    Err(err) => {
                        if let Some(d) = view.boost_dialog.as_mut()
                            && d.post_id == post_id
                        {
                            d.submitting = false;
                        }
                        view.handle_discourse_error(&err, cx);
                        cx.notify();
                    }
                }
            });
        })
        .detach();
    }

    pub(crate) fn delete_post_boost(
        &mut self,
        post_id: u64,
        boost_id: i64,
        cx: &mut Context<Self>,
    ) {
        if !self.require_login("删除 Boost 评价", cx) {
            return;
        }
        if self.detail_identity != Some(self.current_identity_key()) {
            return;
        }
        let Some(topic_id) = self.detail.as_ref().map(|d| d.data.id) else {
            return;
        };
        let (scope, client) = self.snapshot_ui_write_scope();
        let tokio_rt = self.tokio_rt.clone();
        cx.spawn(async move |this, cx| {
            let res = spawn_tokio(&tokio_rt, async move {
                client.delete_post_boost(boost_id).await
            })
            .await
            .unwrap_or_else(|e| Err(DiscourseError::Network(e.to_string())));

            let _ = this.update(cx, |view, cx| {
                if !view.ui_write_identity_matches(scope) {
                    return;
                }
                match res {
                    Ok(()) => {
                        view.update_detail_or_cache_for_scope(scope, topic_id, |active| {
                            active.update_post_in_place(post_id, |post| {
                                post.boosts.retain(|b| b.id != boost_id);
                            });
                        });
                        view.show_notice("已删除 Boost 气泡", cx);
                        cx.notify();
                    }
                    Err(err) => {
                        view.handle_discourse_error(&err, cx);
                        cx.notify();
                    }
                }
            });
        })
        .detach();
    }

    pub(crate) fn toggle_post_reaction(
        &mut self,
        post_id: u64,
        reaction_id: String,
        cx: &mut Context<Self>,
    ) {
        if !self.require_login("点赞与表情回应", cx) {
            return;
        }
        if self.detail_identity != Some(self.current_identity_key()) {
            return;
        }
        self.clear_hover_overlays();
        let Some(active) = self.detail.as_mut() else {
            return;
        };
        let Some(prev_post) = active
            .rendered_posts
            .iter()
            .find(|r| r.post.id == post_id)
            .map(|r| r.post.clone())
        else {
            return;
        };
        let topic_id = active.data.id;
        let saved_reactions = prev_post.reactions.clone();
        let saved_current = prev_post.current_user_reaction.clone();
        let saved_liked = prev_post.liked;
        let saved_like_count = prev_post.like_count;

        let (opt_reactions, opt_current) = apply_optimistic_reaction_toggle(
            &saved_reactions,
            saved_current.as_deref(),
            &reaction_id,
        );
        active.update_post_in_place(post_id, |p| {
            p.liked = opt_current.is_some();
            p.like_count = opt_reactions.iter().map(|r| r.count).sum();
            p.reactions = opt_reactions.clone();
            p.current_user_reaction = opt_current.clone();
        });
        cx.notify();

        let (scope, client) = self.snapshot_ui_write_scope();
        let tokio_rt = self.tokio_rt.clone();
        cx.spawn(async move |this, cx| {
            let res = spawn_tokio(&tokio_rt, async move {
                client.toggle_reaction(post_id, &reaction_id).await
            })
            .await
            .unwrap_or_else(|e| Err(DiscourseError::Network(e.to_string())));

            let _ = this.update(cx, |view, cx| {
                if !view.ui_write_identity_matches(scope) {
                    return;
                }
                match res {
                    Ok(updated) => {
                        view.update_detail_or_cache_for_scope(scope, topic_id, |active| {
                            active.update_post_in_place(post_id, |p| {
                                p.liked = updated.current_user_reaction.is_some();
                                p.like_count = updated.reactions.iter().map(|r| r.count).sum();
                                p.reactions = updated.reactions.clone();
                                p.current_user_reaction = updated.current_user_reaction.clone();
                            });
                        });
                        cx.notify();
                    }
                    Err(err) => {
                        view.update_detail_or_cache_for_scope(scope, topic_id, |active| {
                            active.update_post_in_place(post_id, |p| {
                                p.reactions = saved_reactions.clone();
                                p.current_user_reaction = saved_current.clone();
                                p.liked = saved_liked;
                                p.like_count = saved_like_count;
                            });
                        });
                        view.handle_discourse_error(&err, cx);
                    }
                }
            });
        })
        .detach();
    }

    pub(crate) fn toggle_post_bookmark(&mut self, post_id: u64, cx: &mut Context<Self>) {
        if !self.require_login("收藏楼层书签", cx) {
            return;
        }
        if self.detail_identity != Some(self.current_identity_key()) {
            return;
        }
        let Some(active) = self.detail.as_mut() else {
            return;
        };
        let Some(prev) = active
            .rendered_posts
            .iter()
            .find(|r| r.post.id == post_id)
            .map(|r| (r.post.bookmarked, r.post.bookmark_id))
        else {
            return;
        };
        let (was_bookmarked, prev_bm_id) = prev;
        let topic_id = active.data.id;

        active.update_post_in_place(post_id, |p| {
            p.bookmarked = !was_bookmarked;
        });
        cx.notify();

        let (scope, client) = self.snapshot_ui_write_scope();
        let tokio_rt = self.tokio_rt.clone();
        cx.spawn(async move |this, cx| {
            let res: Result<Option<u64>, DiscourseError> = spawn_tokio(&tokio_rt, async move {
                if was_bookmarked {
                    if let Some(bm_id) = prev_bm_id {
                        client.delete_bookmark(bm_id).await?;
                    }
                    Ok(None)
                } else {
                    let id = client.bookmark_post(post_id, None).await?;
                    Ok(Some(id))
                }
            })
            .await
            .unwrap_or_else(|e| Err(DiscourseError::Network(e.to_string())));

            let _ = this.update(cx, |view, cx| {
                if !view.ui_write_identity_matches(scope) {
                    return;
                }
                match res {
                    Ok(new_bm_id) => {
                        view.update_detail_or_cache_for_scope(scope, topic_id, |active| {
                            active.update_post_in_place(post_id, |p| {
                                p.bookmarked = new_bm_id.is_some();
                                p.bookmark_id = new_bm_id;
                            });
                        });
                        view.show_notice(
                            if new_bm_id.is_some() {
                                "已将楼层添加到我的书签"
                            } else {
                                "已取消楼层书签"
                            },
                            cx,
                        );
                    }
                    Err(err) => {
                        view.update_detail_or_cache_for_scope(scope, topic_id, |active| {
                            active.update_post_in_place(post_id, |p| {
                                p.bookmarked = was_bookmarked;
                                p.bookmark_id = prev_bm_id;
                            });
                        });
                        view.handle_discourse_error(&err, cx);
                    }
                }
            });
        })
        .detach();
    }

    pub(crate) fn toggle_topic_bookmark(&mut self, cx: &mut Context<Self>) {
        if !self.require_login("收藏话题书签", cx) {
            return;
        }
        if self.detail_identity != Some(self.current_identity_key()) {
            return;
        }
        let Some(active) = self.detail.as_mut() else {
            return;
        };
        let topic_id = active.data.id;
        let was_bookmarked = active.data.bookmarked;
        let prev_bm_id = active.data.bookmark_id;

        active.data.bookmarked = !was_bookmarked;
        cx.notify();

        let (scope, client) = self.snapshot_ui_write_scope();
        let tokio_rt = self.tokio_rt.clone();
        cx.spawn(async move |this, cx| {
            let res: Result<Option<u64>, DiscourseError> = spawn_tokio(&tokio_rt, async move {
                if was_bookmarked {
                    if let Some(bm_id) = prev_bm_id {
                        client.delete_bookmark(bm_id).await?;
                    }
                    Ok(None)
                } else {
                    let id = client.bookmark_topic(topic_id, None).await?;
                    Ok(Some(id))
                }
            })
            .await
            .unwrap_or_else(|e| Err(DiscourseError::Network(e.to_string())));

            let _ = this.update(cx, |view, cx| {
                if !view.ui_write_identity_matches(scope) {
                    return;
                }
                match res {
                    Ok(new_bm_id) => {
                        view.update_detail_or_cache_for_scope(scope, topic_id, |active| {
                            active.data.bookmarked = new_bm_id.is_some();
                            active.data.bookmark_id = new_bm_id;
                        });
                        view.show_notice(
                            if new_bm_id.is_some() {
                                "已将当前话题加入书签"
                            } else {
                                "已移出话题书签"
                            },
                            cx,
                        );
                    }
                    Err(err) => {
                        view.update_detail_or_cache_for_scope(scope, topic_id, |active| {
                            active.data.bookmarked = was_bookmarked;
                            active.data.bookmark_id = prev_bm_id;
                        });
                        view.handle_discourse_error(&err, cx);
                    }
                }
            });
        })
        .detach();
    }

    pub(crate) fn cycle_topic_notification_level(&mut self, cx: &mut Context<Self>) {
        if !self.require_login("设置话题提醒级别", cx) {
            return;
        }
        if self.detail_identity != Some(self.current_identity_key()) {
            return;
        }
        let Some(active) = self.detail.as_mut() else {
            return;
        };
        let topic_id = active.data.id;
        let prev_level = active.data.notification_level;
        let next_level = match prev_level {
            1 => 2,
            2 => 3,
            3 => 0,
            _ => 1,
        };
        let label = match next_level {
            0 => "免打扰",
            2 => "追踪中（有新回复提示）",
            3 => "特别关注（通知提醒）",
            _ => "常规提醒",
        };
        active.data.notification_level = next_level;
        cx.notify();

        let (scope, client) = self.snapshot_ui_write_scope();
        let tokio_rt = self.tokio_rt.clone();
        cx.spawn(async move |this, cx| {
            let res = spawn_tokio(&tokio_rt, async move {
                client
                    .set_topic_notification_level(topic_id, next_level)
                    .await
            })
            .await
            .unwrap_or_else(|e| Err(DiscourseError::Network(e.to_string())));

            let _ = this.update(cx, |view, cx| {
                if !view.ui_write_identity_matches(scope) {
                    return;
                }
                match res {
                    Ok(()) => {
                        view.update_detail_or_cache_for_scope(scope, topic_id, |active| {
                            active.data.notification_level = next_level;
                        });
                        view.show_notice(format!("已将本帖订阅设为：{label}"), cx);
                    }
                    Err(err) => {
                        view.update_detail_or_cache_for_scope(scope, topic_id, |active| {
                            active.data.notification_level = prev_level;
                        });
                        view.handle_discourse_error(&err, cx);
                    }
                }
            });
        })
        .detach();
    }

    // ---------- Stage 3：全站搜索与通知中心 ----------

    fn on_global_search_input_event(
        &mut self,
        _state: &Entity<InputState>,
        event: &InputEvent,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if matches!(event, InputEvent::PressEnter { .. }) {
            self.execute_global_search(1, cx);
        }
    }

    pub(crate) fn open_global_search_with_query(
        &mut self,
        initial_query: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.close_floating_overlays_only();
        self.search_overlay.open = true;
        let trimmed = initial_query.trim().to_string();
        if !trimmed.is_empty() {
            self.global_search_input
                .update(cx, |s, cx| s.set_value(trimmed.clone(), window, cx));
            let handle = self.global_search_input.read(cx).focus_handle(cx);
            handle.focus(window, cx);
            self.execute_global_search(1, cx);
        } else {
            let handle = self.global_search_input.read(cx).focus_handle(cx);
            handle.focus(window, cx);
            cx.notify();
        }
    }

    pub(crate) fn close_search_overlay(&mut self, cx: &mut Context<Self>) {
        if self.search_overlay.open {
            self.search_overlay.open = false;
            cx.notify();
        }
    }

    pub(crate) fn append_search_token(
        &mut self,
        token: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let cur = self.global_search_input.read(cx).value().trim().to_string();
        let next = if cur.is_empty() {
            format!("{token} ")
        } else {
            format!("{cur} {token} ")
        };
        self.global_search_input
            .update(cx, |s, cx| s.set_value(next, window, cx));
        let handle = self.global_search_input.read(cx).focus_handle(cx);
        handle.focus(window, cx);
    }

    pub(crate) fn toggle_search_advanced(&mut self, cx: &mut Context<Self>) {
        self.search_overlay.advanced_open = !self.search_overlay.advanced_open;
        cx.notify();
    }

    pub(crate) fn set_search_sort_order(
        &mut self,
        sort: SearchSortOrder,
        cx: &mut Context<Self>,
    ) {
        if self.search_overlay.sort_order == sort {
            return;
        }
        self.search_overlay.sort_order = sort;
        if self.has_any_search_criteria(cx) {
            self.execute_global_search(1, cx);
        } else {
            cx.notify();
        }
    }

    pub(crate) fn set_search_status_filter(
        &mut self,
        status: Option<SearchStatusFilter>,
        cx: &mut Context<Self>,
    ) {
        if self.search_overlay.status_filter == status {
            return;
        }
        self.search_overlay.status_filter = status;
        if self.has_any_search_criteria(cx) {
            self.execute_global_search(1, cx);
        } else {
            cx.notify();
        }
    }

    pub(crate) fn set_search_time_range(
        &mut self,
        range: Option<SearchTimeRange>,
        cx: &mut Context<Self>,
    ) {
        if self.search_overlay.time_range == range {
            return;
        }
        self.search_overlay.time_range = range;
        if self.has_any_search_criteria(cx) {
            self.execute_global_search(1, cx);
        } else {
            cx.notify();
        }
    }

    pub(crate) fn toggle_search_in_title_only(&mut self, cx: &mut Context<Self>) {
        self.search_overlay.in_title_only = !self.search_overlay.in_title_only;
        if self.has_any_search_criteria(cx) {
            self.execute_global_search(1, cx);
        } else {
            cx.notify();
        }
    }

    pub(crate) fn set_search_category_slug(
        &mut self,
        slug: Option<String>,
        cx: &mut Context<Self>,
    ) {
        if self.search_overlay.category_slug == slug {
            return;
        }
        self.search_overlay.category_slug = slug;
        if self.has_any_search_criteria(cx) {
            self.execute_global_search(1, cx);
        } else {
            cx.notify();
        }
    }

    pub(crate) fn reset_search_filters(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.search_overlay.type_filter = None;
        self.search_overlay.sort_order = SearchSortOrder::Relevance;
        self.search_overlay.status_filter = None;
        self.search_overlay.time_range = None;
        self.search_overlay.in_title_only = false;
        self.search_overlay.category_slug = None;
        self.search_author_input
            .update(cx, |s, cx| s.set_value("", window, cx));
        self.search_tag_input
            .update(cx, |s, cx| s.set_value("", window, cx));
        let raw_q = self.global_search_input.read(cx).value().trim().to_string();
        if !raw_q.is_empty() {
            self.execute_global_search(1, cx);
        } else {
            self.search_overlay.posts.clear();
            self.search_overlay.users.clear();
            self.search_overlay.last_query.clear();
            self.search_overlay.has_more_posts = false;
            cx.notify();
        }
    }

    pub(crate) fn apply_search_history_item(
        &mut self,
        query: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.global_search_input
            .update(cx, |s, cx| s.set_value(query, window, cx));
        self.execute_global_search(1, cx);
    }

    pub(crate) fn remove_search_history_item(&mut self, query: String, cx: &mut Context<Self>) {
        self.local_state.remove_search_history(&query);
        self.persist_local_state_async();
        cx.notify();
    }

    pub(crate) fn clear_search_history_now(&mut self, cx: &mut Context<Self>) {
        if self.local_state.search_history.is_empty() {
            return;
        }
        self.local_state.clear_search_history();
        self.persist_local_state_async();
        self.show_notice("已清空最近搜索历史", cx);
        cx.notify();
    }

    fn has_any_search_criteria(&self, cx: &Context<Self>) -> bool {
        let raw_q = self.global_search_input.read(cx).value();
        let author = self.search_author_input.read(cx).value();
        let tag = self.search_tag_input.read(cx).value();
        !raw_q.trim().is_empty()
            || !author.trim().is_empty()
            || !tag.trim().is_empty()
            || self.search_overlay.status_filter.is_some()
            || self.search_overlay.time_range.is_some()
            || self.search_overlay.category_slug.is_some()
    }

    pub(crate) fn set_search_type_filter(
        &mut self,
        type_filter: Option<&'static str>,
        cx: &mut Context<Self>,
    ) {
        if self.search_overlay.type_filter == type_filter {
            return;
        }
        self.search_overlay.type_filter = type_filter;
        if self.has_any_search_criteria(cx) {
            self.execute_global_search(1, cx);
        } else {
            cx.notify();
        }
    }

    pub(crate) fn execute_global_search(&mut self, page: u32, cx: &mut Context<Self>) {
        let raw_query = self.global_search_input.read(cx).value().trim().to_string();
        let author = self.search_author_input.read(cx).value().trim().to_string();
        let tag = self.search_tag_input.read(cx).value().trim().to_string();
        let after_date = self
            .search_overlay
            .time_range
            .map(|r| format_utc_date_days_ago(r.days()));
        let effective_query = compose_discourse_search_query(
            &raw_query,
            self.search_overlay.sort_order,
            self.search_overlay.status_filter,
            after_date.as_deref(),
            self.search_overlay.in_title_only,
            &author,
            &tag,
            self.search_overlay.category_slug.as_deref(),
        );
        if effective_query.is_empty() {
            self.show_notice("请输入搜索关键词或高级筛选条件", cx);
            return;
        }
        let page = page.max(1);
        if page == 1 {
            let history_entry = if !raw_query.is_empty() {
                raw_query.clone()
            } else {
                effective_query.clone()
            };
            self.local_state.record_search_history(&history_entry);
            self.persist_local_state_async();
        }
        self.search_overlay.req_gen = self.search_overlay.req_gen.wrapping_add(1);
        let req_gen = self.search_overlay.req_gen;
        let type_filter = self.search_overlay.type_filter;
        self.search_overlay.last_query = effective_query.clone();
        if page == 1 {
            self.search_overlay.loading = true;
            self.search_overlay.loading_more = false;
            self.search_overlay.posts.clear();
            self.search_overlay.users.clear();
            self.search_overlay.has_more_posts = false;
        } else {
            self.search_overlay.loading_more = true;
        }
        self.search_overlay.page = page;
        cx.notify();

        let client = self.client.clone();
        let tokio_rt = self.tokio_rt.clone();
        cx.spawn(async move |this, cx| {
            let res = spawn_tokio(&tokio_rt, async move {
                client
                    .global_search(&effective_query, page, type_filter)
                    .await
            })
            .await
            .unwrap_or_else(|e| Err(DiscourseError::Network(e.to_string())));

            let _ = this.update(cx, |view, cx| {
                if view.search_overlay.req_gen != req_gen {
                    return;
                }
                view.search_overlay.loading = false;
                view.search_overlay.loading_more = false;
                match res {
                    Ok(data) => {
                        if page == 1 {
                            view.search_overlay.posts = data.posts;
                            view.search_overlay.users = data.users;
                        } else {
                            view.search_overlay.posts.extend(data.posts);
                        }
                        view.search_overlay.has_more_posts = data.has_more_posts;
                    }
                    Err(err) => {
                        view.handle_discourse_error(&err, cx);
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(crate) fn open_notifications_panel(&mut self, cx: &mut Context<Self>) {
        if !self.require_login("查看通知中心", cx) {
            return;
        }
        let was_open = self.notifications_panel.open;
        self.close_all_overlays(cx);
        self.notifications_panel.open = !was_open;
        if self.notifications_panel.open {
            self.load_notifications(cx);
        } else {
            cx.notify();
        }
    }

    /// 幂等打开通知面板（面板已打开时绝不误关闭，供深链与 Toast 唤起调用）。
    pub(crate) fn ensure_notifications_panel_open(&mut self, cx: &mut Context<Self>) {
        if !self.require_login("查看通知中心", cx) {
            return;
        }
        if self.notifications_panel.open {
            if self.notifications_panel.items.is_empty() && !self.notifications_panel.loading {
                self.load_notifications(cx);
            } else {
                cx.notify();
            }
            return;
        }
        self.close_all_overlays(cx);
        self.notifications_panel.open = true;
        self.load_notifications(cx);
    }

    pub(crate) fn close_notifications_panel(&mut self, cx: &mut Context<Self>) {
        if self.notifications_panel.open {
            self.notifications_panel.open = false;
            cx.notify();
        }
    }

    pub(crate) fn set_notifications_unread_only(
        &mut self,
        unread_only: bool,
        cx: &mut Context<Self>,
    ) {
        if self.notifications_panel.unread_only != unread_only {
            self.notifications_panel.unread_only = unread_only;
            self.load_notifications(cx);
        }
    }

    pub(crate) fn set_notifications_type_filter(
        &mut self,
        filter: NotificationTypeFilter,
        cx: &mut Context<Self>,
    ) {
        if self.notifications_panel.type_filter != filter {
            self.notifications_panel.type_filter = filter;
            cx.notify();
        }
    }

    pub(crate) fn load_notifications(&mut self, cx: &mut Context<Self>) {
        if self.account_switch_in_flight {
            return;
        }
        self.notifications_panel.req_gen = self.notifications_panel.req_gen.wrapping_add(1);
        let req_gen = self.notifications_panel.req_gen;
        let unread_only = self.notifications_panel.unread_only;
        let expected_site = self.active_site;
        let expected_switch_gen = self.site_switch_gen;
        let expected_identity = self.current_identity_key();
        self.notifications_panel.loading = true;
        cx.notify();

        let client = self.client.pinned_to_current_session();
        let tokio_rt = self.tokio_rt.clone();
        cx.spawn(async move |this, cx| {
            let res = spawn_tokio(&tokio_rt, async move {
                client.fetch_notifications(unread_only, 0).await
            })
            .await
            .unwrap_or_else(|e| Err(DiscourseError::Network(e.to_string())));

            let _ = this.update(cx, |view, cx| {
                if view.active_site != expected_site
                    || view.site_switch_gen != expected_switch_gen
                    || view.account_switch_in_flight
                    || view.current_identity_key() != expected_identity
                    || view.notifications_panel.req_gen != req_gen
                {
                    return;
                }
                view.notifications_panel.loading = false;
                match res {
                    Ok(data) => {
                        let unread_count =
                            data.notifications.iter().filter(|n| !n.read).count() as u32;
                        if unread_only || unread_count > 0 || view.unread_notifications_count > 0 {
                            view.unread_notifications_count = unread_count;
                        }
                        view.notifications_panel.items = data.notifications;
                        view.notifications_panel.total_rows = data.total_rows;
                        view.notifications_panel.items_identity = Some(expected_identity);
                    }
                    Err(err) => {
                        view.handle_discourse_error(&err, cx);
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// 面板未打开时收到新通知推送，按 >= 3 秒节流后台静默刷新通知缓存与角标。
    fn schedule_silent_notifications_refresh(&mut self, cx: &mut Context<Self>) {
        if self.current_user.is_none()
            || self.account_switch_in_flight
            || !self.client.has_auth_token()
            || self.auth_in_flight
            || self.cf_challenge_url.is_some()
            || matches!(
                self.cf_verify_phase,
                CfVerifyPhase::AutoVerifying | CfVerifyPhase::ManualRequired
            )
            || self.client.is_cf_or_rate_limited()
        {
            return;
        }
        if self
            .last_silent_notif_refresh_at
            .is_some_and(|t| t.elapsed() < Duration::from_secs(3))
        {
            return;
        }
        self.last_silent_notif_refresh_at = Some(Instant::now());
        self.notifications_panel.req_gen = self.notifications_panel.req_gen.wrapping_add(1);
        let req_gen = self.notifications_panel.req_gen;
        let unread_only = self.notifications_panel.unread_only;
        let expected_site = self.active_site;
        let expected_switch_gen = self.site_switch_gen;
        let expected_identity = self.current_identity_key();
        let client = self.client.pinned_to_current_session();
        let tokio_rt = self.tokio_rt.clone();
        cx.spawn(async move |this, cx| {
            let res = spawn_tokio(&tokio_rt, async move {
                client.fetch_notifications(unread_only, 0).await
            })
            .await
            .unwrap_or_else(|e| Err(DiscourseError::Network(e.to_string())));

            let _ = this.update(cx, |view, cx| {
                if view.active_site != expected_site
                    || view.site_switch_gen != expected_switch_gen
                    || view.account_switch_in_flight
                    || view.current_identity_key() != expected_identity
                    || view.notifications_panel.req_gen != req_gen
                {
                    return;
                }
                if let Ok(data) = res {
                    let unread_in_page =
                        data.notifications.iter().filter(|n| !n.read).count() as u32;
                    if data.notifications.len() < 40 || unread_in_page < 40 {
                        if unread_only || unread_in_page > 0 || view.unread_notifications_count > 0
                        {
                            view.unread_notifications_count = unread_in_page;
                        }
                    } else if unread_in_page > view.unread_notifications_count {
                        view.unread_notifications_count = unread_in_page;
                    }
                    view.notifications_panel.items = data.notifications;
                    view.notifications_panel.total_rows = data.total_rows;
                    view.notifications_panel.items_identity = Some(expected_identity);
                    cx.notify();
                }
            });
        })
        .detach();
    }

    pub(crate) fn mark_all_notifications_read(&mut self, cx: &mut Context<Self>) {
        if !self.require_login("标记通知已读", cx) {
            return;
        }
        self.notifications_panel.req_gen = self.notifications_panel.req_gen.wrapping_add(1);
        for item in &mut self.notifications_panel.items {
            item.read = true;
        }
        self.unread_notifications_count = 0;
        cx.notify();

        let expected_switch_gen = self.site_switch_gen;
        let expected_identity = self.current_identity_key();
        let client = self.client.pinned_write_client_for_current_session();
        let tokio_rt = self.tokio_rt.clone();
        cx.spawn(async move |this, cx| {
            let res = spawn_tokio(&tokio_rt, async move {
                client.mark_notifications_read(None).await
            })
            .await
            .unwrap_or_else(|e| Err(DiscourseError::Network(e.to_string())));

            let _ = this.update(cx, |view, cx| {
                if view.site_switch_gen != expected_switch_gen
                    || view.account_switch_in_flight
                    || view.current_identity_key() != expected_identity
                {
                    return;
                }
                match res {
                    Ok(()) => view.show_notice("已将全部通知标记为已读", cx),
                    Err(err) => view.handle_discourse_error(&err, cx),
                }
            });
        })
        .detach();
    }

    pub(crate) fn click_notification_item(
        &mut self,
        item: NotificationItem,
        cx: &mut Context<Self>,
    ) {
        if self.account_switch_in_flight {
            self.show_notice("正在切换账号，请稍候完成后再打开通知", cx);
            return;
        }
        self.notifications_panel.req_gen = self.notifications_panel.req_gen.wrapping_add(1);
        let was_unread = !item.read;
        let (newly_read, extra_ids) = mark_linked_notifications_read(
            &mut self.notifications_panel.items,
            item.id,
            item.topic_id,
            item.post_number,
        );
        if newly_read > 0 {
            self.unread_notifications_count =
                self.unread_notifications_count.saturating_sub(newly_read);
            let client = self.client.pinned_write_client_for_current_session();
            let nid = item.id;
            self.tokio_rt.spawn(async move {
                if was_unread
                    && let Err(
                        DiscourseError::CfChallenge { .. }
                        | DiscourseError::RateLimited { .. },
                    ) = client.mark_notifications_read(Some(nid)).await
                {
                    return;
                }
                for extra_id in extra_ids {
                    tokio::time::sleep(Duration::from_millis(150)).await;
                    if let Err(
                        DiscourseError::CfChallenge { .. }
                        | DiscourseError::RateLimited { .. },
                    ) = client.mark_notifications_read(Some(extra_id)).await
                    {
                        break;
                    }
                }
            });
        }
        self.notifications_panel.open = false;
        if let Some(tid) = item.topic_id {
            self.open_topic_for_navigation(tid, item.post_number, true, cx);
        } else {
            self.show_notice("该系统通知未关联可跳转话题", cx);
        }
    }

    fn infer_notice_level(msg: &str) -> ToastLevel {
        if msg.contains("失败") || msg.contains("异常") || msg.contains("失效") {
            ToastLevel::Warning
        } else if msg.contains("成功")
            || msg.contains("已保存")
            || msg.contains("已发送")
            || msg.contains("已清空")
            || msg.contains("已复制")
            || msg.contains("已标记")
            || msg.contains("已切换")
            || msg.contains("已登录")
            || msg.contains("已定位")
            || msg.contains("已移除")
            || msg.contains("已加入")
            || msg.contains("已完成")
            || msg.contains("已恢复")
        {
            ToastLevel::Success
        } else {
            ToastLevel::Info
        }
    }

    pub(crate) fn push_toast(
        &mut self,
        level: ToastLevel,
        msg: impl Into<String>,
        action_cf: bool,
        persist: bool,
        cx: &mut Context<Self>,
    ) {
        self.push_toast_with_topic(level, msg, action_cf, None, persist, 0, cx);
    }

    fn push_clipboard_topic_toast(
        &mut self,
        topic_id: u64,
        post_number: Option<u32>,
        msg: impl Into<String>,
        cx: &mut Context<Self>,
    ) {
        self.push_toast_with_topic(
            ToastLevel::Info,
            msg,
            false,
            Some((topic_id, post_number)),
            false,
            8,
            cx,
        );
    }

    #[allow(clippy::too_many_arguments)]
    fn push_toast_with_topic(
        &mut self,
        level: ToastLevel,
        msg: impl Into<String>,
        action_cf: bool,
        action_topic: Option<(u64, Option<u32>)>,
        persist: bool,
        custom_secs: u64,
        cx: &mut Context<Self>,
    ) {
        let message = msg.into();
        self.toast_gen = self.toast_gen.wrapping_add(1);
        let ticket = self.toast_gen;
        self.toast = Some(ToastState {
            level,
            message,
            action_cf,
            action_topic,
            persist,
        });
        cx.notify();

        if !persist {
            let secs = if custom_secs > 0 {
                custom_secs
            } else {
                match level {
                    ToastLevel::Info | ToastLevel::Success => 3,
                    ToastLevel::Warning | ToastLevel::Error => 5,
                }
            };
            cx.spawn(async move |this, cx| {
                cx.background_executor()
                    .timer(Duration::from_secs(secs))
                    .await;
                let _ = this.update(cx, |view, cx| {
                    if view.toast_gen == ticket {
                        view.toast = None;
                        cx.notify();
                    }
                });
            })
            .detach();
        }
    }

    /// 展示 3 秒后自动消失的轻量通知 Toast（仅当 `toast_gen` 未被后续提示更新时清除）。
    pub(crate) fn show_notice(&mut self, msg: impl Into<String>, cx: &mut Context<Self>) {
        let text = msg.into();
        let level = Self::infer_notice_level(&text);
        self.push_toast(level, text, false, false, cx);
    }

    /// 展示常驻状态提示（用于浏览器 OAuth / WebView2 进行中等等待态），同时作废之前的自动关闭计时。
    pub(crate) fn show_persistent_notice(&mut self, msg: impl Into<String>, cx: &mut Context<Self>) {
        self.push_toast(ToastLevel::Info, msg, false, true, cx);
    }

    /// 展示错误 Toast；`persist == false` 时 5 秒后自动收起，`persist == true` 保留直至人工处理（如 CF 盾）。
    pub(crate) fn show_error(
        &mut self,
        msg: impl Into<String>,
        persist: bool,
        cx: &mut Context<Self>,
    ) {
        let action_cf = self.cf_challenge_url.is_some();
        let level = if persist && action_cf {
            ToastLevel::Warning
        } else {
            ToastLevel::Error
        };
        self.push_toast(level, msg, action_cf, persist, cx);
    }

    pub(crate) fn clear_loading_toast(&mut self) {
        if let Some(t) = &self.toast
            && t.persist
            && matches!(t.level, ToastLevel::Info)
        {
            self.toast_gen = self.toast_gen.wrapping_add(1);
            self.toast = None;
        }
    }

    fn clear_error_toast(&mut self) {
        if let Some(t) = &self.toast
            && matches!(t.level, ToastLevel::Warning | ToastLevel::Error)
        {
            self.toast_gen = self.toast_gen.wrapping_add(1);
            self.toast = None;
        }
    }

    /// 手动关闭 Toast 提示，并使已挂起的定时关闭失效。
    pub(crate) fn clear_toast(&mut self, cx: &mut Context<Self>) {
        self.toast_gen = self.toast_gen.wrapping_add(1);
        self.toast = None;
        cx.notify();
    }

    fn restore_and_activate_main_window(&mut self, window: &mut Window) {
        if let Some(hwnd) = self.main_hwnd.or_else(find_current_process_main_window) {
            self.main_hwnd = Some(hwnd);
            show_and_restore_window_by_hwnd(hwnd);
        }
        window.activate_window();
    }

    fn shutdown_primary_and_drain_deeplinks(&mut self, _cx: &mut Context<Self>) {
        if let Some(guard) = &self.primary_instance_guard {
            guard.begin_shutdown();
        }
        let buffered = self.deeplink_inbox.close_and_drain();
        let mut flush = self
            .pending_shutdown_deeplink_flush
            .take()
            .unwrap_or_default();

        if let Some(pending_otp) = self.pending_oauth_otp.take() {
            flush.oauth_redeems.push((
                self.active_site,
                pending_otp,
                self.pending_oauth_api_key.take(),
                self.client.export_session(&None),
            ));
        }

        let mut queued_cmds: Vec<DeepLinkCommand> =
            self.pending_deeplink_commands.drain(..).collect();
        for uri in buffered {
            if let Ok(cmd) = parse_deeplink_command(&uri) {
                queued_cmds.push(cmd);
            }
        }

        for cmd in queued_cmds {
            match cmd {
                DeepLinkCommand::AuthCallback { raw_uri } => {
                    if let Some(session) = self.pending_oauth_session.take() {
                        self.oauth_waiting = false;
                        if let Ok(payload) = session.parse_callback(&raw_uri)
                            && let Some(otp) = payload.one_time_password
                        {
                            flush.oauth_redeems.push((
                                self.active_site,
                                otp,
                                Some(payload.api_key),
                                self.client.export_session(&None),
                            ));
                        }
                    }
                }
                DeepLinkCommand::OpenNotification {
                    site,
                    topic_id,
                    post_number,
                    notification_id: Some(nid),
                    account_user_id,
                } if site == self.active_site
                    && !self.account_switch_in_flight
                    && verify_deeplink_account_access(
                        account_user_id,
                        self.current_user.as_ref(),
                        false,
                    )
                    .is_ok() =>
                {
                    flush.notif_marks.push((
                        self.client.pinned_write_client_for_current_session(),
                        nid,
                        topic_id,
                        post_number,
                    ));
                }
                DeepLinkCommand::OpenNotification { .. }
                | DeepLinkCommand::OpenNotificationsPanel { .. } => {}
            }
        }

        if !flush.oauth_redeems.is_empty() || !flush.notif_marks.is_empty() {
            self.pending_shutdown_deeplink_flush = Some(flush);
        }
    }

    /// 事件驱动监听统一深链通道（OAuth 回调与通知协议跳转），零后台轮询。
    fn listen_deeplink_callbacks(
        &self,
        mut wake_rx: mpsc::UnboundedReceiver<()>,
        cx: &mut Context<Self>,
    ) {
        let win_handle = self.window_handle;
        let inbox = Arc::clone(&self.deeplink_inbox);
        cx.spawn(async move |this, cx| {
            while wake_rx.next().await.is_some() {
                for uri in inbox.drain_pending() {
                    let updated = cx.update_window(win_handle, |_, window, cx| {
                        this.update(cx, |view, cx| {
                            view.restore_and_activate_main_window(window);
                            view.handle_deeplink_uri(uri.clone(), cx);
                        })
                    });
                    match updated {
                        Ok(Ok(())) => {}
                        Ok(Err(_)) => return,
                        Err(_) => {
                            let fallback = this.update(cx, |view, cx| {
                                view.handle_deeplink_uri(uri, cx);
                            });
                            if fallback.is_err() {
                                return;
                            }
                        }
                    }
                }
            }
        })
        .detach();
    }

    pub(crate) fn handle_deeplink_uri(&mut self, raw_uri: String, cx: &mut Context<Self>) {
        let cmd = match parse_deeplink_command(&raw_uri) {
            Ok(cmd) => cmd,
            Err(err) => {
                warn!("收到无效或非法的深链 URI（已忽略）: {err:#}");
                return;
            }
        };
        match cmd {
            DeepLinkCommand::AuthCallback { raw_uri } => {
                self.handle_browser_oauth_callback(raw_uri, cx);
            }
            other => {
                let target_site = match &other {
                    DeepLinkCommand::OpenNotification { site, .. }
                    | DeepLinkCommand::OpenNotificationsPanel { site, .. } => *site,
                    DeepLinkCommand::AuthCallback { .. } => unreachable!(),
                };
                if target_site != self.active_site {
                    self.pending_deeplink_commands.push_back(other);
                    self.switch_site_internal(target_site, true, cx);
                    return;
                }
                if self.bootstrap_in_flight || self.auth_verify_in_flight || self.account_switch_in_flight {
                    self.pending_deeplink_commands.push_back(other);
                    if !self.bootstrap_in_flight
                        && self.auth_verify_in_flight
                        && !self.account_switch_in_flight
                        && !self.auth_in_flight
                        && self.pending_deeplink_recheck_key.is_none()
                        && !matches!(
                            self.cf_verify_phase,
                            CfVerifyPhase::AutoVerifying | CfVerifyPhase::ManualRequired
                        )
                    {
                        self.verify_pending_deeplink_session(
                            target_site,
                            self.auth_session_verify_gen,
                            cx,
                        );
                    }
                    return;
                }
                self.dispatch_verified_deeplink_command(other, cx);
            }
        }
    }

    fn drain_pending_deeplink_commands_for_site(
        &mut self,
        target_site: ForumSite,
        cx: &mut Context<Self>,
    ) {
        if self.pending_deeplink_commands.is_empty()
            || self.auth_verify_in_flight
            || self.account_switch_in_flight
            || self.active_site != target_site
        {
            return;
        }
        let mut remaining = VecDeque::new();
        let mut ready = Vec::new();
        while let Some(cmd) = self.pending_deeplink_commands.pop_front() {
            let matches_site = match &cmd {
                DeepLinkCommand::OpenNotification { site, .. }
                | DeepLinkCommand::OpenNotificationsPanel { site, .. } => *site == target_site,
                DeepLinkCommand::AuthCallback { .. } => true,
            };
            if matches_site {
                ready.push(cmd);
            } else {
                remaining.push_back(cmd);
            }
        }
        self.pending_deeplink_commands = remaining;
        let open_topic_total = ready
            .iter()
            .filter(|cmd| {
                matches!(
                    cmd,
                    DeepLinkCommand::OpenNotification {
                        topic_id: Some(_),
                        ..
                    }
                )
            })
            .count();
        let mut open_topic_seen = 0usize;
        for cmd in ready {
            if let DeepLinkCommand::OpenNotification {
                site,
                topic_id: Some(tid),
                post_number,
                notification_id,
                account_user_id,
            } = cmd
            {
                open_topic_seen += 1;
                if open_topic_seen < open_topic_total {
                    if site != self.active_site {
                        continue;
                    }
                    if self.account_switch_in_flight {
                        self.pending_deeplink_commands.push_back(
                            DeepLinkCommand::OpenNotification {
                                site,
                                topic_id: Some(tid),
                                post_number,
                                notification_id,
                                account_user_id,
                            },
                        );
                        continue;
                    }
                    if let Err(msg) = verify_deeplink_account_access(
                        account_user_id,
                        self.current_user.as_ref(),
                        false,
                    ) {
                        self.show_error(msg, false, cx);
                        if self.current_user.is_none() {
                            self.open_profile_panel(None, cx);
                        }
                        continue;
                    }
                    self.verify_deeplink_notification_mark_read(
                        Some(tid),
                        post_number,
                        notification_id,
                        cx,
                    );
                    self.open_topic_retained_in_background(tid, post_number, cx);
                    continue;
                }
                self.dispatch_verified_deeplink_command(
                    DeepLinkCommand::OpenNotification {
                        site,
                        topic_id: Some(tid),
                        post_number,
                        notification_id,
                        account_user_id,
                    },
                    cx,
                );
            } else {
                self.dispatch_verified_deeplink_command(cmd, cx);
            }
        }
    }

    fn fail_pending_deeplink_commands_on_cancel(
        &mut self,
        reason: &str,
        cx: &mut Context<Self>,
    ) -> bool {
        let mut had_blocked_notif = false;
        let mut remaining = VecDeque::new();
        while let Some(cmd) = self.pending_deeplink_commands.pop_front() {
            match cmd {
                DeepLinkCommand::AuthCallback { .. } => remaining.push_back(cmd),
                DeepLinkCommand::OpenNotification { .. }
                | DeepLinkCommand::OpenNotificationsPanel { .. } => {
                    had_blocked_notif = true;
                }
            }
        }
        self.pending_deeplink_commands = remaining;
        if had_blocked_notif {
            self.show_error(reason.to_string(), false, cx);
        }
        had_blocked_notif
    }

    fn schedule_pending_deeplink_session_recheck(
        &mut self,
        site: ForumSite,
        auth_verify_gen: u64,
        delay_secs: u64,
        cx: &mut Context<Self>,
    ) {
        if self.active_site != site
            || self.auth_session_verify_gen != auth_verify_gen
            || !self.auth_verify_in_flight
            || self.account_switch_in_flight
            || self.pending_deeplink_commands.is_empty()
        {
            return;
        }
        let op_gen = self.auth_op_gen;
        let key = (site, op_gen, auth_verify_gen);
        if self.pending_deeplink_recheck_key == Some(key) {
            return;
        }
        self.pending_deeplink_recheck_key = Some(key);
        let wait_secs = delay_secs.clamp(2, 30);
        cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(Duration::from_secs(wait_secs))
                .await;
            let _ = this.update(cx, |view, cx| {
                if view.pending_deeplink_recheck_key == Some(key) {
                    view.pending_deeplink_recheck_key = None;
                } else {
                    return;
                }
                view.verify_pending_deeplink_session(site, auth_verify_gen, cx);
            });
        })
        .detach();
    }

    fn verify_pending_deeplink_session(
        &mut self,
        site: ForumSite,
        auth_verify_gen: u64,
        cx: &mut Context<Self>,
    ) {
        if self.active_site != site
            || self.auth_session_verify_gen != auth_verify_gen
            || !self.auth_verify_in_flight
            || self.account_switch_in_flight
        {
            return;
        }
        if self.pending_deeplink_commands.is_empty() {
            return;
        }
        let expected_recheck_key = (site, self.auth_op_gen, auth_verify_gen);
        if self.pending_deeplink_recheck_key == Some(expected_recheck_key) {
            return;
        }
        if self.client.is_cf_or_rate_limited() {
            if !self.auth_in_flight
                && self.cf_challenge_url.is_none()
                && !matches!(self.cf_verify_phase, CfVerifyPhase::AutoVerifying)
            {
                let rem = self.client.cf_rate_challenge_remaining().as_secs().max(2);
                self.schedule_pending_deeplink_session_recheck(site, auth_verify_gen, rem, cx);
            }
            return;
        }
        if self.current_user.is_some() {
            self.deeplink_recheck_attempts = 0;
            self.auth_verify_in_flight = false;
            self.deeplink_verify_req_key = None;
            self.pending_deeplink_recheck_key = None;
            self.drain_pending_deeplink_commands_for_site(site, cx);
            return;
        }
        let switch_gen = self.site_switch_gen;
        let op_gen = self.auth_op_gen;
        let verify_key = (site, op_gen, auth_verify_gen);
        if self.deeplink_verify_req_key == Some(verify_key) {
            return;
        }
        self.deeplink_verify_req_key = Some(verify_key);
        let client = self.client.pinned_to_current_session();
        let tokio_rt = self.tokio_rt.clone();
        cx.spawn(async move |this, cx| {
            let res = spawn_tokio(&tokio_rt, async move { client.fetch_current_user().await })
                .await
                .unwrap_or_else(|e| Err(DiscourseError::Network(e.to_string())));

            let _ = this.update(cx, |view, cx| {
                if view.deeplink_verify_req_key == Some(verify_key) {
                    view.deeplink_verify_req_key = None;
                }
                if view.active_site != site
                    || view.site_switch_gen != switch_gen
                    || view.auth_op_gen != op_gen
                    || view.auth_session_verify_gen != auth_verify_gen
                    || !view.auth_verify_in_flight
                    || view.account_switch_in_flight
                {
                    return;
                }
                match res {
                    Ok(Some(user)) => {
                        view.deeplink_recheck_attempts = 0;
                        view.auth_verify_in_flight = false;
                        view.pending_deeplink_recheck_key = None;
                        let user_changed =
                            view.current_user.as_ref().map(|u| u.id) != Some(user.id);
                        view.commit_session_identity_change(Some(user.clone()), user_changed);
                        view.local_state.active_account = Some(user.username.clone());
                        view.persist_current_account_slot();
                        view.drain_pending_deeplink_commands_for_site(site, cx);
                    }
                    Ok(None) | Err(DiscourseError::Unauthorized) => {
                        view.deeplink_recheck_attempts = 0;
                        view.auth_verify_in_flight = false;
                        view.pending_deeplink_recheck_key = None;
                        view.commit_session_identity_change(None, false);
                        view.drain_pending_deeplink_commands_for_site(site, cx);
                    }
                    Err(DiscourseError::RateLimited { retry_after_secs }) => {
                        let wait = retry_after_secs.unwrap_or(5);
                        view.schedule_pending_deeplink_session_recheck(
                            site,
                            auth_verify_gen,
                            wait,
                            cx,
                        );
                    }
                    Err(err @ DiscourseError::CfChallenge { .. }) => {
                        view.handle_discourse_error(&err, cx);
                    }
                    Err(err) => {
                        view.deeplink_recheck_attempts =
                            view.deeplink_recheck_attempts.saturating_add(1);
                        let wait =
                            (4_u64.saturating_mul(1_u64 << view.deeplink_recheck_attempts.min(3)))
                                .clamp(4, 30);
                        view.handle_discourse_error(&err, cx);
                        view.schedule_pending_deeplink_session_recheck(
                            site,
                            auth_verify_gen,
                            wait,
                            cx,
                        );
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn verify_deeplink_notification_mark_read(
        &mut self,
        topic_id: Option<u64>,
        post_number: Option<u32>,
        notification_id: Option<u64>,
        cx: &mut Context<Self>,
    ) {
        if let Some(claimed_nid) = notification_id
            && self.current_user.is_some()
        {
            self.verify_and_mark_deeplink_notification_read(
                claimed_nid,
                topic_id,
                post_number,
                cx,
            );
        }
    }

    /// 并行打开多条深链通知时，除最后一条外均独立后台加载并创建保留标签，避免互相顶替前台焦点或导航代次。
    fn open_topic_retained_in_background(
        &mut self,
        topic_id: u64,
        explicit_post: Option<u32>,
        cx: &mut Context<Self>,
    ) {
        let explicit_post = explicit_post.filter(|&n| n > 0);
        let target_kind = WorkspaceTabKind::Topic(topic_id);
        let cur_id = self.current_identity_key();
        let active_match = self
            .detail
            .as_ref()
            .filter(|d| d.data.id == topic_id && self.detail_identity == Some(cur_id));
        if let Some(active) = active_match
            && explicit_post
                .is_none_or(|pno| active.rendered_posts.iter().any(|rp| rp.post.post_number == pno))
        {
            let title = active.data.title.clone();
            let slug = active.data.slug.clone();
            if self.upsert_open_tab_with_role(target_kind.clone(), &title, &slug, true, cx)
                && let Some(tab) = self.open_tabs.iter_mut().find(|t| t.kind == target_kind)
            {
                tab.background_open_gen = 0;
                if explicit_post.is_some() {
                    tab.pending_target_post = explicit_post;
                }
            }
            return;
        }
        if let Some(cached) = self.cached_topic_detail(topic_id)
            && explicit_post
                .is_none_or(|pno| cached.rendered_posts.iter().any(|rp| rp.post.post_number == pno))
        {
            let title = cached.data.title.clone();
            let slug = cached.data.slug.clone();
            if self.upsert_open_tab_with_role(target_kind.clone(), &title, &slug, true, cx)
                && let Some(tab) = self.open_tabs.iter_mut().find(|t| t.kind == target_kind)
            {
                tab.background_open_gen = 0;
                if explicit_post.is_some() {
                    tab.pending_target_post = explicit_post;
                }
            }
            return;
        }

        let fallback_title = self
            .topics
            .iter()
            .find(|t| t.id == topic_id)
            .map(|t| t.title.clone())
            .or_else(|| {
                self.cached_topic_detail(topic_id)
                    .map(|d| d.data.title.clone())
            })
            .unwrap_or_else(|| format!("话题 #{topic_id}"));
        let fallback_slug = self
            .topics
            .iter()
            .find(|t| t.id == topic_id)
            .map(|t| t.slug.clone())
            .unwrap_or_default();

        if !self.upsert_open_tab_with_role(
            target_kind.clone(),
            &fallback_title,
            &fallback_slug,
            true,
            cx,
        ) {
            return;
        }
        self.bg_retained_open_gen = self.bg_retained_open_gen.wrapping_add(1).max(1);
        let open_gen = self.bg_retained_open_gen;
        if let Some(tab) = self.open_tabs.iter_mut().find(|t| t.kind == target_kind) {
            tab.pending_target_post = explicit_post;
            tab.background_open_gen = open_gen;
        }

        let expected_site = self.active_site;
        let expected_switch_gen = self.site_switch_gen;
        let expected_identity = cur_id;
        let expected_tabs_reset_gen = self.tabs_reset_gen;
        let client = self.client.pinned_to_current_session();
        let tokio_rt = self.tokio_rt.clone();
        cx.spawn(async move |this, cx| {
            let res = spawn_tokio(&tokio_rt, async move {
                client.fetch_topic_detail(topic_id, explicit_post).await
            })
            .await
            .unwrap_or_else(|e| Err(DiscourseError::Network(e.to_string())));

            let _ = this.update(cx, |view, cx| {
                if view.active_site != expected_site
                    || view.site_switch_gen != expected_switch_gen
                    || view.account_switch_in_flight
                    || view.current_identity_key() != expected_identity
                    || view.tabs_reset_gen != expected_tabs_reset_gen
                {
                    return;
                }
                let still_targeted = view
                    .open_tabs
                    .iter()
                    .find(|t| t.kind == target_kind)
                    .is_some_and(|t| t.background_open_gen == open_gen);
                if !still_targeted {
                    return;
                }
                match res {
                    Ok(mut data) => {
                        if let Some(prev_cached) = view.cached_topic_detail(topic_id) {
                            let mut merged = prev_cached.data.clone();
                            merge_topic_detail_metadata(&mut merged, &data);
                            data.created_by_user_id = merged.created_by_user_id;
                            data.created_by_username = merged.created_by_username;
                            data.created_by_name = merged.created_by_name;
                        }
                        if view.detail_identity == Some(expected_identity)
                            && let Some(active) = view.detail.as_mut().filter(|d| d.data.id == topic_id)
                        {
                            merge_topic_detail_metadata(&mut active.data, &data);
                            active.reconcile_pending_realtime_tail_with_fresh(&data);
                            let snapshot = active.clone();
                            view.cache_topic_detail(&snapshot);
                        } else {
                            let bg_detail = ActiveTopicDetail::from_data_with_identity(
                                data.clone(),
                                view.site_origin(),
                                Some(expected_identity),
                            );
                            view.cache_topic_detail(&bg_detail);
                        }
                        if let Some(tab) = view.open_tabs.iter_mut().find(|t| t.kind == target_kind)
                        {
                            tab.title = data.title;
                            tab.slug = data.slug;
                            tab.is_preview = false;
                            tab.background_open_gen = 0;
                        }
                        // 后台加载只更新自身标签与缓存，绝不跨过后续用户/深链操作抢占前台导航
                        cx.notify();
                    }
                    Err(err) => {
                        if let Some(tab) = view.open_tabs.iter_mut().find(|t| t.kind == target_kind)
                        {
                            tab.background_open_gen = 0;
                        }
                        view.present_topic_navigation_error(&err, cx);
                    }
                }
            });
        })
        .detach();
    }

    fn dispatch_verified_deeplink_command(
        &mut self,
        cmd: DeepLinkCommand,
        cx: &mut Context<Self>,
    ) {
        match cmd {
            DeepLinkCommand::AuthCallback { raw_uri } => {
                self.handle_browser_oauth_callback(raw_uri, cx);
            }
            DeepLinkCommand::OpenNotificationsPanel {
                site,
                account_user_id,
            } => {
                if site != self.active_site {
                    return;
                }
                if self.account_switch_in_flight {
                    self.pending_deeplink_commands.push_back(
                        DeepLinkCommand::OpenNotificationsPanel {
                            site,
                            account_user_id,
                        },
                    );
                    return;
                }
                if let Err(msg) = verify_deeplink_account_access(
                    account_user_id,
                    self.current_user.as_ref(),
                    true,
                ) {
                    self.show_error(msg, false, cx);
                    if self.current_user.is_none() {
                        self.open_profile_panel(None, cx);
                    }
                    return;
                }
                self.ensure_notifications_panel_open(cx);
            }
            DeepLinkCommand::OpenNotification {
                site,
                topic_id,
                post_number,
                notification_id,
                account_user_id,
            } => {
                if site != self.active_site {
                    return;
                }
                if self.account_switch_in_flight {
                    self.pending_deeplink_commands.push_back(
                        DeepLinkCommand::OpenNotification {
                            site,
                            topic_id,
                            post_number,
                            notification_id,
                            account_user_id,
                        },
                    );
                    return;
                }
                if let Err(msg) = verify_deeplink_account_access(
                    account_user_id,
                    self.current_user.as_ref(),
                    false,
                ) {
                    self.show_error(msg, false, cx);
                    if self.current_user.is_none() {
                        self.open_profile_panel(None, cx);
                    }
                    return;
                }

                // 不信任外部自报 notification_id：先经过当前账号本地缓存或服务端核验归属后再异步标读（不阻塞界面跳转）
                self.verify_deeplink_notification_mark_read(
                    topic_id,
                    post_number,
                    notification_id,
                    cx,
                );

                if let Some(tid) = topic_id {
                    self.open_topic_for_navigation(tid, post_number, true, cx);
                } else {
                    self.ensure_notifications_panel_open(cx);
                }
            }
        }
    }

    fn verify_and_mark_deeplink_notification_read(
        &mut self,
        claimed_nid: u64,
        topic_id: Option<u64>,
        post_number: Option<u32>,
        cx: &mut Context<Self>,
    ) {
        if self.account_switch_in_flight {
            return;
        }
        let Some(expected_uid) = self.current_user.as_ref().map(|u| u.id) else {
            return;
        };
        let expected_site = self.active_site;
        let expected_switch_gen = self.site_switch_gen;
        let expected_identity = self.current_identity_key();
        let client = self.client.pinned_write_client_for_current_session();

        if self.notifications_panel.items_identity == Some(expected_identity)
            && let Some(verified) = verify_notification_item_for_deeplink(
                &self.notifications_panel.items,
                claimed_nid,
                topic_id,
                post_number,
            )
        {
            let ids_to_mark =
                plan_verified_notifications_mark_read(&self.notifications_panel.items, verified);
            if ids_to_mark.is_empty() {
                return;
            }
            let tokio_rt = self.tokio_rt.clone();
            cx.spawn(async move |this, cx| {
                let marked_ids = spawn_tokio(&tokio_rt, async move {
                    let mut succeeded = Vec::new();
                    for (idx, id) in ids_to_mark.into_iter().enumerate() {
                        if idx > 0 {
                            tokio::time::sleep(Duration::from_millis(120)).await;
                        }
                        match client.mark_notifications_read(Some(id)).await {
                            Ok(()) => succeeded.push(id),
                            Err(
                                DiscourseError::CfChallenge { .. }
                                | DiscourseError::RateLimited { .. },
                            ) => break,
                            Err(err) => {
                                debug!(notification_id = id, error = %err, "深链通知标读失败");
                            }
                        }
                    }
                    succeeded
                })
                .await
                .unwrap_or_default();

                if marked_ids.is_empty() {
                    return;
                }
                let _ = this.update(cx, |view, cx| {
                    if view.active_site != expected_site
                        || view.site_switch_gen != expected_switch_gen
                        || view.account_switch_in_flight
                        || view.current_identity_key() != expected_identity
                        || view.current_user.as_ref().map(|u| u.id) != Some(expected_uid)
                    {
                        return;
                    }
                    if view.notifications_panel.items_identity == Some(expected_identity) {
                        let newly_read = apply_marked_notifications_to_items(
                            &mut view.notifications_panel.items,
                            &marked_ids,
                        );
                        if newly_read > 0 {
                            view.unread_notifications_count =
                                view.unread_notifications_count.saturating_sub(newly_read);
                            cx.notify();
                        }
                    }
                });
            })
            .detach();
            return;
        }

        // 冷启动本地缓存为空、身份未同步或尚未包含该条通知时：只读查询服务端通知列表核验真实通知 ID 归属后安全标读
        let tokio_rt = self.tokio_rt.clone();
        cx.spawn(async move |this, cx| {
            let result = spawn_tokio(&tokio_rt, async move {
                let data = client.fetch_notifications(false, 0).await?;
                let verified_ids = verify_notification_item_for_deeplink(
                    &data.notifications,
                    claimed_nid,
                    topic_id,
                    post_number,
                )
                .map(|verified| plan_verified_notifications_mark_read(&data.notifications, verified))
                .unwrap_or_default();
                if verified_ids.is_empty() {
                    return Ok::<_, DiscourseError>((data, Vec::new()));
                }
                let mut succeeded = Vec::new();
                for (idx, id) in verified_ids.into_iter().enumerate() {
                    if idx > 0 {
                        tokio::time::sleep(Duration::from_millis(120)).await;
                    }
                    match client.mark_notifications_read(Some(id)).await {
                        Ok(()) => succeeded.push(id),
                        Err(
                            DiscourseError::CfChallenge { .. }
                            | DiscourseError::RateLimited { .. },
                        ) => break,
                        Err(err) => {
                            debug!(notification_id = id, error = %err, "冷启动深链通知标读失败");
                        }
                    }
                }
                Ok((data, succeeded))
            })
            .await
            .unwrap_or_else(|e| Err(DiscourseError::Network(e.to_string())));

            let Ok((mut data, marked_ids)) = result else {
                return;
            };
            let _ = this.update(cx, |view, cx| {
                if view.active_site != expected_site
                    || view.site_switch_gen != expected_switch_gen
                    || view.account_switch_in_flight
                    || view.current_identity_key() != expected_identity
                    || view.current_user.as_ref().map(|u| u.id) != Some(expected_uid)
                {
                    return;
                }
                let marked_count =
                    apply_marked_notifications_to_items(&mut data.notifications, &marked_ids);
                if view.notifications_panel.items.is_empty()
                    || view.notifications_panel.items_identity != Some(expected_identity)
                {
                    view.notifications_panel.items = data.notifications;
                    view.notifications_panel.total_rows = data.total_rows;
                    view.notifications_panel.items_identity = Some(expected_identity);
                } else {
                    let _ = apply_marked_notifications_to_items(
                        &mut view.notifications_panel.items,
                        &marked_ids,
                    );
                }
                if marked_count > 0 {
                    view.unread_notifications_count =
                        view.unread_notifications_count.saturating_sub(marked_count);
                    cx.notify();
                }
            });
        })
        .detach();
    }

    /// 热切换活跃社区站点（保存旧站状态 -> 重置网络/内存状态 -> 加载目标站点会话与本地状态）。
    pub(crate) fn switch_site(&mut self, target: ForumSite, cx: &mut Context<Self>) {
        self.switch_site_internal(target, false, cx);
    }

    fn switch_site_internal(
        &mut self,
        target: ForumSite,
        preserve_target_deeplinks: bool,
        cx: &mut Context<Self>,
    ) {
        self.site_menu_open = false;
        if target == self.active_site {
            cx.notify();
            return;
        }
        let prev_pending_len = self.pending_deeplink_commands.len();
        if preserve_target_deeplinks {
            self.pending_deeplink_commands.retain(|cmd| match cmd {
                DeepLinkCommand::OpenNotification { site, .. }
                | DeepLinkCommand::OpenNotificationsPanel { site, .. } => *site == target,
                DeepLinkCommand::AuthCallback { .. } => false,
            });
        } else {
            self.pending_deeplink_commands.clear();
        }
        let dropped_deeplinks = prev_pending_len.saturating_sub(self.pending_deeplink_commands.len());
        self.bootstrap_in_flight = true;
        self.auth_verify_in_flight = true;
        self.startup_credentials_loaded = false;
        self.deeplink_recheck_attempts = 0;
        let _ = self.preempt_active_auth_operations();
        self.pending_notif_fallback_gen = self.pending_notif_fallback_gen.wrapping_add(1);
        self.last_alert_toast_at = None;
        self.recent_alert_notif_ids.clear();
        self.recent_alert_targets.clear();

        let prev_site = self.active_site;
        self.flush_reading_timings();
        let mut prev_state = self.local_state.clone();
        prev_state.layout = prev_state.layout.normalized();
        let prev_layout = prev_state.layout.clone();
        self.tokio_rt.spawn_blocking(move || {
            if let Err(err) = save_local_state_for_site(prev_site, &prev_state) {
                warn!("切换站点前保存旧站本地状态失败: {err:#}");
            }
        });

        self.active_site = target;
        self.app_settings.active_site = target;
        self.persist_settings_async();

        self.site_switch_gen = self.site_switch_gen.wrapping_add(1);
        let switch_gen = self.site_switch_gen;
        self.session_gen = self.session_gen.wrapping_add(1);
        self.account_switch_gen = self.account_switch_gen.wrapping_add(1);
        self.account_switch_in_flight = false;
        self.message_bus.set_paused_for_account_switch(false);
        self.parked_switch_state = None;
        self.in_flight_submit_targets.clear();
        self.in_flight_resend_backups.clear();
        self.uncertain_submissions.clear();
        self.selected_uncertain_key = None;
        self.in_flight_draft_keys.retain(|(s, _, _), _| *s != prev_site);
        self.in_flight_submit_draft_keys
            .retain(|(s, _, _), _| *s != prev_site);
        self.in_flight_composer_draft_save_seq = None;
        self.pending_draft_resave = false;
        self.composer_draft_in_flight = false;
        self.pending_composer_upload_replacements.clear();
        self.tabs_reset_gen = self.tabs_reset_gen.wrapping_add(1);
        self.topics_req_gen = self.topics_req_gen.wrapping_add(1);
        self.detail_req_gen = self.detail_req_gen.wrapping_add(1);
        self.bump_committed_detail_gen();
        self.cancel_pagination_loads();
        self.profile_panel.header_req_gen = self.profile_panel.header_req_gen.wrapping_add(1);
        self.profile_panel.tab_req_gen = self.profile_panel.tab_req_gen.wrapping_add(1);

        self.message_bus
            .switch_site_context(target.base_url(), self.session_gen);
        self.client.switch_site_origin(target.base_url());
        self.last_persisted_auth_cookie_ver = self.client.auth_cookie_version();
        self.last_persisted_eco_cookie_ver = self.client.eco_cookie_version();
        self.last_failed_eco_cookie_ver = 0;

        self.close_floating_overlays_only();
        self.set_current_user(None);
        self.unread_notifications_count = 0;
        self.chat_unread_total = 0;
        self.notifications_panel.open = false;
        self.notifications_panel.items.clear();
        self.chat_overlay.reset_for_handoff();
        self.composer = None;
        self.composer_minimized = false;
        self.active_composer_submission_id = None;
        self.topics.clear();
        self.filtered_indices.clear();
        self.blocked_filtered_count = 0;
        self.has_more_topics = false;
        self.next_topics_page = 0;
        self.topics_loading = true;
        self.topics_loading_more = false;
        self.topics_load_more_failed = false;
        self.topics_auto_load_queued = false;
        self.selected_topic_id = None;
        self.topic_list_state.reset(0);
        self.detail = None;
        self.detail_identity = None;
        self.detail_loading = false;
        self.loading_earlier_posts = false;
        self.loading_more_posts = false;
        self.posts_load_more_failed = false;
        self.posts_auto_load_queued = false;
        self.pending_scroll_post = None;
        self.pending_scroll_y = None;
        self.pending_bottom_sync_topic = None;
        self.last_silent_notif_refresh_at = None;
        self.clear_scroll_anchor();
        self.rendered_post_layout.borrow_mut().reset_for_topic(None);
        self.invalidate_account_scoped_caches();
        self.open_tabs.clear();
        self.active_tab = None;
        self.nav_back_stack.clear();
        self.nav_forward_stack.clear();
        self.ordered_categories.clear();
        self.category_map.clear();
        self.top_level_quick_categories.clear();
        self.top_tags.clear();
        self.selected_category_id = None;
        self.selected_tag = None;
        self.feed_filter = TopicFeedFilter::Latest;
        self.following_before_cursor = None;
        self.site_info_fetched_at = None;
        self.preloaded_config_fetched_at = None;
        self.user_card_cache.clear();
        self.profile_panel.reset_for_handoff();
        self.clear_ecosystem_session_state();
        self.cf_challenge_url = None;
        self.cf_verify_phase = CfVerifyPhase::Idle;
        if let Some(flag) = &self.cf_cancel_flag {
            flag.store(true, Ordering::Relaxed);
        }
        self.cf_cancel_flag = None;
        self.pending_cf_retry_topics = false;
        self.pending_cf_retry_topic = None;
        self.pending_manual_cf_after_cancel = None;
        self.oauth_waiting = false;
        self.pending_oauth_session = None;
        self.pending_oauth_otp = None;
        self.pending_oauth_api_key = None;
        self.clear_error_toast();

        let switch_notice = if dropped_deeplinks > 0 {
            format!(
                "已切换至 {}（{}），正在加载数据（已放弃原站 {dropped_deeplinks} 条待处理深链指令）...",
                target.display_name(),
                target.host()
            )
        } else {
            format!(
                "已切换至 {}（{}），正在加载数据...",
                target.display_name(),
                target.host()
            )
        };
        self.show_notice(switch_notice, cx);

        let tokio_rt = self.tokio_rt.clone();
        cx.spawn(async move |this, cx| {
            let mut loaded = spawn_blocking_io(&tokio_rt, move || {
                load_local_state_for_site(target).unwrap_or_default()
            })
            .await
            .unwrap_or_default();
            loaded.layout = prev_layout;
            let _ = this.update(cx, |view, cx| {
                if view.site_switch_gen != switch_gen || view.active_site != target {
                    return;
                }
                view.local_state = loaded;
                view.bootstrap(cx);
                cx.notify();
            });
        })
        .detach();
    }

    fn bootstrap(&mut self, cx: &mut Context<Self>) {
        self.bootstrap_in_flight = true;
        self.auth_verify_in_flight = true;
        self.startup_credentials_loaded = false;
        self.deeplink_recheck_attempts = 0;
        let op_gen = self.preempt_active_auth_operations();
        let auth_verify_gen = self.auth_session_verify_gen;
        let tokio_rt = self.tokio_rt.clone();
        let boot_site = self.active_site;
        let switch_gen = self.site_switch_gen;
        let req_gen = self.topics_req_gen;
        let proxy_opt = self.app_settings.active_proxy_url().map(str::to_string);
        let rate_cfg = self.client.rate_limit_config();

        cx.spawn(async move |this, cx| {
            let loaded_session =
                spawn_blocking_io(&tokio_rt, move || load_session_for_site(boot_site)).await;

            let mut restored_notice: Option<String> = None;
            let mut load_err_msg: Option<String> = None;
            let mut had_saved_auth = false;

            let staging = match DiscourseClient::new(boot_site.base_url()) {
                Ok(c) => c,
                Err(err) => {
                    warn!("初始化启动暂存客户端失败: {err:#}");
                    let _ = this.update(cx, |view, cx| {
                        view.apply_bootstrap_results(
                            boot_site,
                            switch_gen,
                            req_gen,
                            op_gen,
                            auth_verify_gen,
                            false,
                            (false, false),
                            Some(format!("初始化网络客户端失败: {err}")),
                            None,
                            Vec::new(),
                            Err(DiscourseError::Network(err.to_string())),
                            Err(DiscourseError::Network(err.to_string())),
                            Err(DiscourseError::Network(err.to_string())),
                            None,
                            cx,
                        );
                    });
                    return;
                }
            };
            if proxy_opt.is_some() {
                let _ = staging.set_proxy(proxy_opt.as_deref());
            }
            staging.set_rate_limit(rate_cfg);

            match loaded_session {
                Ok(Ok(Some(session))) => {
                    had_saved_auth = session.cookies.iter().any(|c| c.name == "_t");
                    staging.apply_session(&session);
                    if boot_site.supports_ld_ecosystem()
                        && let Ok(Ok(eco_cookies)) =
                            spawn_blocking_io(&tokio_rt, load_eco_cookies).await
                        && !eco_cookies.is_empty()
                    {
                        staging.merge_cookies(&eco_cookies);
                    }
                    if let Some(name) = session.username.as_deref() {
                        restored_notice = Some(format!(
                            "已恢复 {} 会话 @{name}，正在同步数据...",
                            boot_site.display_name()
                        ));
                    }
                }
                Ok(Ok(None)) => {}
                Ok(Err(err)) => {
                    warn!("读取 Windows 凭据管理器会话失败: {err:#}");
                    load_err_msg = Some(format!("读取 Windows 凭据管理器会话失败: {err:#}"));
                }
                Err(err) => {
                    warn!("后台读取凭据任务异常: {err:#}");
                    load_err_msg = Some(format!("读取本地凭据任务异常: {err:#}"));
                }
            }

            if let Some(msg) = restored_notice {
                let _ = this.update(cx, |view, cx| {
                    if view.site_switch_gen != switch_gen
                        || view.active_site != boot_site
                        || view.auth_op_gen != op_gen
                    {
                        return;
                    }
                    view.show_persistent_notice(msg, cx);
                });
            }

            let c_boot = staging.clone();
            let boot_auth_ver = staging.auth_cookie_version();
            let boot_eco_ver = staging.eco_cookie_version();

            let (user_res, site_res, topics_res, preloaded_cfg) =
                spawn_tokio(&tokio_rt, async move {
                    match c_boot.fetch_preloaded_home_snapshot().await {
                        Ok(snap) => {
                            let site_res = if let Some(site) = snap.site_info {
                                Ok(site)
                            } else if !c_boot.is_cf_or_rate_limited() {
                                c_boot.fetch_site_info().await
                            } else {
                                let rem = c_boot.cf_rate_challenge_remaining().as_secs().max(1);
                                Err(DiscourseError::RateLimited {
                                    retry_after_secs: Some(rem),
                                })
                            };
                            let topics_res = if let Some(page) = snap.topic_list {
                                Ok(page)
                            } else if !c_boot.is_cf_or_rate_limited() {
                                c_boot
                                    .fetch_topics(TopicFeedFilter::Latest, None, None, 0)
                                    .await
                            } else {
                                let rem = c_boot.cf_rate_challenge_remaining().as_secs().max(1);
                                Err(DiscourseError::RateLimited {
                                    retry_after_secs: Some(rem),
                                })
                            };
                            (
                                Ok(snap.current_user),
                                site_res,
                                topics_res,
                                Some(snap.config),
                            )
                        }
                        Err(err)
                            if matches!(
                                err,
                                DiscourseError::CfChallenge { .. }
                                    | DiscourseError::RateLimited { .. }
                            ) =>
                        {
                            // 首页预载已命中 CF 盾或 429 冷却：保留独立会话校验错误语义，由 topics_res 单一触发弹窗处置
                            let user_err = match &err {
                                DiscourseError::CfChallenge { url, status } => {
                                    DiscourseError::CfChallenge {
                                        url: url.clone(),
                                        status: *status,
                                    }
                                }
                                DiscourseError::RateLimited { retry_after_secs } => {
                                    DiscourseError::RateLimited {
                                        retry_after_secs: *retry_after_secs,
                                    }
                                }
                                other => DiscourseError::Network(other.to_string()),
                            };
                            (
                                Err(user_err),
                                Err(DiscourseError::Network(
                                    "首页预加载被限流或安全校验拦截".to_string(),
                                )),
                                Err(err),
                                None,
                            )
                        }
                        Err(_) => {
                            // 回退模式按顺序串行拉取，避免冷启动三连并发冲击；遇到 CF/429 立即止损
                            let user_res = c_boot.fetch_current_user().await;
                            match user_res {
                                Err(err)
                                    if matches!(
                                        err,
                                        DiscourseError::CfChallenge { .. }
                                            | DiscourseError::RateLimited { .. }
                                    ) =>
                                {
                                    let user_err = match &err {
                                        DiscourseError::CfChallenge { url, status } => {
                                            DiscourseError::CfChallenge {
                                                url: url.clone(),
                                                status: *status,
                                            }
                                        }
                                        DiscourseError::RateLimited { retry_after_secs } => {
                                            DiscourseError::RateLimited {
                                                retry_after_secs: *retry_after_secs,
                                            }
                                        }
                                        other => DiscourseError::Network(other.to_string()),
                                    };
                                    (
                                        Err(user_err),
                                        Err(DiscourseError::Network(
                                            "启动用户信息校验被拦截".to_string(),
                                        )),
                                        Err(err),
                                        None,
                                    )
                                }
                                other_user => {
                                    if c_boot.is_cf_or_rate_limited() {
                                        let rem = c_boot
                                            .cf_rate_challenge_remaining()
                                            .as_secs()
                                            .max(1);
                                        (
                                            other_user,
                                            Err(DiscourseError::Network(
                                                "跳过后续站点探测".to_string(),
                                            )),
                                            Err(DiscourseError::RateLimited {
                                                retry_after_secs: Some(rem),
                                            }),
                                            None,
                                        )
                                    } else {
                                        let site_res = c_boot.fetch_site_info().await;
                                        match site_res {
                                            Err(err)
                                                if matches!(
                                                    err,
                                                    DiscourseError::CfChallenge { .. }
                                                        | DiscourseError::RateLimited { .. }
                                                ) =>
                                            {
                                                (
                                                    other_user,
                                                    Err(DiscourseError::Network(
                                                        "站点元数据被拦截".to_string(),
                                                    )),
                                                    Err(err),
                                                    None,
                                                )
                                            }
                                            other_site => {
                                                let topics_res = if !c_boot.is_cf_or_rate_limited() {
                                                    c_boot
                                                        .fetch_topics(
                                                            TopicFeedFilter::Latest,
                                                            None,
                                                            None,
                                                            0,
                                                        )
                                                        .await
                                                } else {
                                                    let rem = c_boot
                                                        .cf_rate_challenge_remaining()
                                                        .as_secs()
                                                        .max(1);
                                                    Err(DiscourseError::RateLimited {
                                                        retry_after_secs: Some(rem),
                                                    })
                                                };
                                                (other_user, other_site, topics_res, None)
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                })
                .await
                .unwrap_or_else(|e| {
                    (
                        Err(DiscourseError::Network(e.to_string())),
                        Err(DiscourseError::Network(e.to_string())),
                        Err(DiscourseError::Network(e.to_string())),
                        None,
                    )
                });

            let staged_session = staging.export_session(&None);
            let staged_eco = if boot_site.supports_ld_ecosystem() {
                staging.export_eco_cookies()
            } else {
                Vec::new()
            };
            let end_auth_ver = staging.auth_cookie_version();
            let end_eco_ver = staging.eco_cookie_version();
            let cookie_rotated = (end_auth_ver > boot_auth_ver, end_eco_ver > boot_eco_ver);

            let _ = this.update(cx, |view, cx| {
                view.apply_bootstrap_results(
                    boot_site,
                    switch_gen,
                    req_gen,
                    op_gen,
                    auth_verify_gen,
                    had_saved_auth,
                    cookie_rotated,
                    load_err_msg,
                    Some(staged_session),
                    staged_eco,
                    user_res,
                    site_res,
                    topics_res,
                    preloaded_cfg,
                    cx,
                );
            });
        })
        .detach();
    }

    #[allow(clippy::too_many_arguments)]
    fn apply_bootstrap_results(
        &mut self,
        boot_site: ForumSite,
        switch_gen: u64,
        req_gen: u64,
        op_gen: u64,
        auth_verify_gen: u64,
        had_saved_auth: bool,
        cookie_rotated: (bool, bool),
        load_err_msg: Option<String>,
        staged_session: Option<PersistedSession>,
        staged_eco: Vec<StoredCookie>,
        user_res: Result<Option<CurrentUser>, DiscourseError>,
        site_res: Result<SiteInfo, DiscourseError>,
        topics_res: Result<TopicListPage, DiscourseError>,
        preloaded_cfg: Option<PreloadedSiteConfig>,
        cx: &mut Context<Self>,
    ) {
        if self.site_switch_gen != switch_gen || self.active_site != boot_site {
            return;
        }
        self.bootstrap_in_flight = false;

        let topics_blocked = matches!(
            &topics_res,
            Err(DiscourseError::CfChallenge { .. } | DiscourseError::RateLimited { .. })
        );
        let topics_retry_after = match &topics_res {
            Err(DiscourseError::RateLimited { retry_after_secs }) => *retry_after_secs,
            _ => None,
        };
        let has_cf_challenge = matches!(&topics_res, Err(DiscourseError::CfChallenge { .. }))
            || matches!(&user_res, Err(DiscourseError::CfChallenge { .. }));

        // 仅当同一 auth_op_gen 与 auth_session_verify_gen 仍有效且未发生切号/退出/其他认证提交时，才发布冷启动身份与凭据
        let can_commit_auth = self.auth_op_gen == op_gen
            && self.auth_session_verify_gen == auth_verify_gen
            && !self.account_switch_in_flight;

        let mut session_ready_for_deeplinks = false;
        let mut pending_recheck_delay: Option<u64> = None;
        let mut cf_challenge_handled_in_auth = false;
        let mut preloaded_cfg_scope: Option<(ForumSite, Option<u64>, u64)> = None;
        if can_commit_auth {
            self.startup_credentials_loaded = true;
            if let Some(sess) = staged_session {
                let mut sess_with_user = sess;
                if let Ok(Some(ref u)) = user_res {
                    sess_with_user.username = Some(u.username.clone());
                }
                self.client.apply_session(&sess_with_user);
            }
            if !staged_eco.is_empty() && boot_site.supports_ld_ecosystem() {
                self.client.merge_cookies(&staged_eco);
            }
            if !cookie_rotated.0 {
                self.last_persisted_auth_cookie_ver = self.client.auth_cookie_version();
            }
            if !cookie_rotated.1 {
                self.last_persisted_eco_cookie_ver = self.client.eco_cookie_version();
            }

            match classify_bootstrap_session_outcome(
                had_saved_auth,
                &user_res,
                topics_blocked,
                topics_retry_after,
            ) {
                BootstrapSessionResolution::Confirmed(user) => {
                    self.auth_verify_in_flight = false;
                    self.deeplink_recheck_attempts = 0;
                    session_ready_for_deeplinks = true;
                    let uid_changed = self.current_user.as_ref().map(|u| u.id) != Some(user.id);
                    self.local_state.active_account = Some(user.username.clone());
                    self.commit_session_identity_change(Some(user), uid_changed);
                    if cookie_rotated.0 && self.client.has_auth_token() {
                        let auth_ver = self.client.auth_cookie_version();
                        let rotated_sess = self.client.export_session(&self.current_user);
                        self.enqueue_serialized_primary_session_save(
                            boot_site,
                            op_gen,
                            auth_ver,
                            rotated_sess,
                            false,
                            cx,
                        );
                    }
                    self.persist_current_account_slot();
                    cx.spawn(async move |this, cx| {
                        cx.background_executor().timer(Duration::from_secs(2)).await;
                        let _ = this.update(cx, |view, cx| {
                            if view.current_user.is_some()
                                && view.active_site == boot_site
                                && !view.account_switch_in_flight
                            {
                                view.refresh_chat_unread_silent(cx);
                            }
                        });
                    })
                    .detach();
                }
                BootstrapSessionResolution::DefinitivelyLoggedOut {
                    show_expired_notice,
                } => {
                    self.auth_verify_in_flight = false;
                    self.deeplink_recheck_attempts = 0;
                    session_ready_for_deeplinks = true;
                    self.commit_session_identity_change(None, false);
                    if show_expired_notice && self.topics_req_gen == req_gen {
                        self.show_notice(
                            "本地保存的登录凭据已失效，请重新登录或通过浏览器授权",
                            cx,
                        );
                    }
                }
                BootstrapSessionResolution::PendingVerification {
                    retry_after_secs,
                    transient_error: _,
                } => {
                    // 即使此时深链队列为空也保留 auth_verify_in_flight=true，防止稍后到达的深链误判未登录
                    self.auth_verify_in_flight = true;
                    if has_cf_challenge {
                        if let Err(ref err) = topics_res
                            && matches!(err, DiscourseError::CfChallenge { .. })
                        {
                            self.pending_cf_retry_topics = true;
                            self.handle_discourse_error(err, cx);
                            cf_challenge_handled_in_auth = true;
                        } else if let Err(ref err) = user_res
                            && matches!(err, DiscourseError::CfChallenge { .. })
                        {
                            self.pending_cf_retry_topics = true;
                            self.handle_discourse_error(err, cx);
                            cf_challenge_handled_in_auth = true;
                        }
                    } else {
                        if !self.pending_deeplink_commands.is_empty() {
                            pending_recheck_delay = Some(retry_after_secs.unwrap_or(4));
                        }
                        if !topics_blocked
                            && self.topics_req_gen == req_gen
                            && let Err(ref err) = user_res
                        {
                            self.handle_discourse_error(err, cx);
                        }
                    }
                }
            }
            preloaded_cfg_scope = Some((
                boot_site,
                self.current_user.as_ref().map(|u| u.id),
                self.session_gen,
            ));
        }

        if let Some((cfg_site, cfg_uid, cfg_sgen)) = preloaded_cfg_scope
            && let Some(cfg) = preloaded_cfg
        {
            self.apply_preloaded_config_to_workspace(cfg, cfg_site, cfg_uid, cfg_sgen);
        }

        if self.topics_req_gen != req_gen {
            if session_ready_for_deeplinks {
                self.drain_pending_deeplink_commands_for_site(boot_site, cx);
            } else if let Some(delay) = pending_recheck_delay {
                self.schedule_pending_deeplink_session_recheck(
                    boot_site,
                    auth_verify_gen,
                    delay,
                    cx,
                );
            }
            cx.notify();
            return;
        }
        self.topics_loading = false;

        if preloaded_cfg_scope.is_some()
            && self.preloaded_config_fetched_at.is_none()
            && self.current_user.is_some()
            && !topics_blocked
        {
            self.schedule_preloaded_config_fetch(false, cx);
        }

        if let Ok(site) = site_res {
            self.apply_site_info(site);
        }

        match topics_res {
            Ok(page) => {
                self.cf_challenge_url = None;
                self.clear_error_toast();
                self.topics = page.topics;
                self.has_more_topics = page.has_more;
                self.next_topics_page = page.next_page;
                self.recompute_filtered_indices();
                self.topic_list_state
                    .reset_with_uniform_height(self.filtered_indices.len(), TOPIC_ROW_HEIGHT_HINT);

                self.clear_loading_toast();
                let has_pending_deeplink_for_site = self.pending_deeplink_commands.iter().any(|cmd| {
                    matches!(
                        cmd,
                        DeepLinkCommand::OpenNotification { site, .. }
                        | DeepLinkCommand::OpenNotificationsPanel { site, .. }
                        if *site == boot_site
                    )
                });
                if let Some(msg) = load_err_msg {
                    self.show_error(msg, false, cx);
                } else if !has_pending_deeplink_for_site
                    && self.app_settings.auto_load_on_startup
                    && self.selected_topic_id.is_none()
                    && let Some(&first_idx) = self.filtered_indices.first()
                    && let Some(first_topic) = self.topics.get(first_idx)
                {
                    let tid = first_topic.id;
                    self.select_topic(tid, None, cx);
                }
            }
            Err(err) => {
                if matches!(err, DiscourseError::CfChallenge { .. }) {
                    self.pending_cf_retry_topics = true;
                }
                if !(cf_challenge_handled_in_auth
                    && matches!(err, DiscourseError::CfChallenge { .. }))
                {
                    self.handle_discourse_error(&err, cx);
                }
                if !self
                    .toast
                    .as_ref()
                    .is_some_and(|t| matches!(t.level, ToastLevel::Warning | ToastLevel::Error))
                    && let Some(msg) = load_err_msg
                {
                    self.show_error(msg, false, cx);
                }
            }
        }

        if session_ready_for_deeplinks {
            self.drain_pending_deeplink_commands_for_site(boot_site, cx);
        } else if let Some(delay) = pending_recheck_delay {
            self.schedule_pending_deeplink_session_recheck(boot_site, auth_verify_gen, delay, cx);
        }

        if !self.update_boot_checked && self.app_settings.update_check_on_startup {
            self.update_boot_checked = true;
            cx.spawn(async move |this, cx| {
                cx.background_executor()
                    .timer(Duration::from_secs(3))
                    .await;
                let _ = this.update(cx, |view, cx| {
                    view.check_app_update(true, cx);
                });
            })
            .detach();
        }

        cx.notify();
    }

    fn apply_site_info(&mut self, site: SiteInfo) {
        self.site_info_fetched_at = Some(Instant::now());
        self.category_map = site
            .categories
            .iter()
            .map(|c| (c.id, c.clone()))
            .collect();
        self.ordered_categories = build_ordered_categories(&site.categories);
        self.recompute_quick_categories();
        self.top_tags = site
            .top_tags
            .into_iter()
            .filter(|t| !t.trim().is_empty())
            .take(MAX_VISIBLE_TOP_TAGS)
            .collect();
    }

    fn default_quick_category_ids(&self) -> Vec<u32> {
        self.ordered_categories
            .iter()
            .filter(|entry| !entry.is_child)
            .map(|entry| entry.category.id)
            .take(MAX_RAIL_QUICK_CATEGORIES)
            .collect()
    }

    fn recompute_quick_categories(&mut self) {
        if let Some(pinned) = self
            .app_settings
            .pinned_quick_categories_for_site(self.active_site)
        {
            self.top_level_quick_categories = pinned
                .iter()
                .filter_map(|id| self.category_map.get(id).cloned())
                .collect();
        } else {
            let ids = self.default_quick_category_ids();
            self.top_level_quick_categories = ids
                .into_iter()
                .filter_map(|id| self.category_map.get(&id).cloned())
                .collect();
        }
    }

    pub(crate) fn is_category_pinned_in_rail(&self, category_id: u32) -> bool {
        self.top_level_quick_categories
            .iter()
            .any(|c| c.id == category_id)
    }

    fn ensure_mutable_pinned_ids(&mut self) -> Vec<u32> {
        match self
            .app_settings
            .pinned_quick_categories_for_site(self.active_site)
        {
            Some(ids) => ids.to_vec(),
            None => self.default_quick_category_ids(),
        }
    }

    pub(crate) fn toggle_pin_quick_category(&mut self, category_id: u32, cx: &mut Context<Self>) {
        let mut ids = self.ensure_mutable_pinned_ids();
        let added = if let Some(pos) = ids.iter().position(|&id| id == category_id) {
            ids.remove(pos);
            false
        } else {
            ids.push(category_id);
            true
        };
        let cat_name = self
            .category_map
            .get(&category_id)
            .map(|c| c.name.as_str())
            .unwrap_or("板块")
            .to_string();
        self.app_settings
            .set_pinned_quick_categories_for_site(self.active_site, Some(ids));
        self.recompute_quick_categories();
        self.persist_settings_async();
        self.show_notice(
            if added {
                format!("已固定「{cat_name}」到左侧快捷栏")
            } else {
                format!("已将「{cat_name}」从左侧快捷栏移除")
            },
            cx,
        );
        cx.notify();
    }

    pub(crate) fn move_quick_category(
        &mut self,
        category_id: u32,
        delta: isize,
        cx: &mut Context<Self>,
    ) {
        let mut ids = self.ensure_mutable_pinned_ids();
        let Some(pos) = ids.iter().position(|&id| id == category_id) else {
            return;
        };
        let target = (pos as isize + delta).clamp(0, ids.len().saturating_sub(1) as isize) as usize;
        if target == pos {
            return;
        }
        let item = ids.remove(pos);
        ids.insert(target, item);
        self.app_settings
            .set_pinned_quick_categories_for_site(self.active_site, Some(ids));
        self.recompute_quick_categories();
        self.persist_settings_async();
        cx.notify();
    }

    pub(crate) fn reset_quick_categories(&mut self, cx: &mut Context<Self>) {
        self.app_settings
            .set_pinned_quick_categories_for_site(self.active_site, None);
        self.recompute_quick_categories();
        self.persist_settings_async();
        self.show_notice("已恢复左侧默认快捷板块", cx);
        cx.notify();
    }

    pub(crate) fn open_rail_cat_context_menu(
        &mut self,
        cat_id: u32,
        position: Point<Pixels>,
        cx: &mut Context<Self>,
    ) {
        self.tab_context_menu = None;
        self.rail_cat_context_menu = Some((cat_id, position));
        cx.notify();
    }

    pub(crate) fn close_rail_cat_context_menu(&mut self, cx: &mut Context<Self>) {
        if self.rail_cat_context_menu.take().is_some() {
            cx.notify();
        }
    }

    pub(crate) fn handle_discourse_error(&mut self, err: &DiscourseError, cx: &mut Context<Self>) {
        match err {
            DiscourseError::CfChallenge { url, status } => {
                self.handle_cf_challenge_hit(url.clone(), *status, cx);
            }
            DiscourseError::Unauthorized => {
                self.show_error(
                    "当前接口需要登录 Linux.do 账号，点击左下角头像发起授权",
                    false,
                    cx,
                );
            }
            DiscourseError::RateLimited { retry_after_secs } => {
                if self
                    .last_rate_limit_toast_at
                    .is_some_and(|t| t.elapsed() < Duration::from_secs(5))
                {
                    debug!(?retry_after_secs, "5秒内重复触发 HTTP 429，跳过重复弹窗提示");
                    return;
                }
                self.last_rate_limit_toast_at = Some(Instant::now());
                let wait = retry_after_secs
                    .map(|s| format!("，建议 {s} 秒后重试"))
                    .unwrap_or_default();
                self.show_error(format!("请求过于频繁（HTTP 429），已自动暂停后台请求{wait}"), false, cx);
            }
            _ => {
                self.show_error(format!("{err}"), false, cx);
            }
        }
    }

    fn handle_cf_challenge_hit(&mut self, url: String, status: u16, cx: &mut Context<Self>) {
        if self.account_switch_in_flight {
            return;
        }
        if self.topics.is_empty() || self.topics_loading {
            self.pending_cf_retry_topics = true;
        }
        if matches!(self.cf_verify_phase, CfVerifyPhase::AutoVerifying) || self.auth_in_flight {
            return;
        }
        let now = Instant::now();
        match evaluate_auto_cf_eligibility(
            self.app_settings.auto_cf_verify,
            now,
            self.cf_auto_last_failed_at,
            self.cf_auto_last_attempt_at,
            &mut self.cf_auto_recent_attempts,
            &mut self.cf_auto_circuit_until,
        ) {
            Ok(()) => {
                self.start_silent_cf_verify(url, cx);
            }
            Err(reason) => {
                self.cf_verify_phase = CfVerifyPhase::ManualRequired;
                self.cf_challenge_url = Some(url);
                let hint = match reason {
                    AutoCfDenyReason::DisabledBySetting => {
                        format!("触发 Cloudflare 安全验证（HTTP {status}），请点击右侧按钮手动过盾")
                    }
                    AutoCfDenyReason::CooldownAfterFailure { remaining_secs } => format!(
                        "触发 Cloudflare 安全验证（HTTP {status}），自动过盾冷却中（约 {remaining_secs} 秒），请点击手动过盾"
                    ),
                    AutoCfDenyReason::CooldownAfterRecentAttempt { remaining_secs } => format!(
                        "刚完成过盾仍触发风控/限流（HTTP {status}，冷却 {remaining_secs} 秒），请稍候再试或点击右侧按钮手动验证"
                    ),
                    AutoCfDenyReason::CircuitOpen { remaining_secs } => format!(
                        "自动过盾暂停熔断中（剩余约 {remaining_secs} 秒），请稍候再试或点击右侧按钮手动验证（HTTP {status}）"
                    ),
                    AutoCfDenyReason::TrippedCircuit { .. } => {
                        warn!(
                            status,
                            "短时间多次自动过盾仍被拦截，触发 5 分钟自动过盾熔断"
                        );
                        format!(
                            "短时间多次自动过盾仍被拦截（HTTP {status}），已暂停自动过盾 5 分钟，请稍后再试或手动验证"
                        )
                    }
                };
                self.show_error(hint, true, cx);
            }
        }
    }

    fn on_search_input_event(
        &mut self,
        state: &Entity<InputState>,
        event: &InputEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if matches!(event, InputEvent::Change) {
            let value = state.read(cx).value().to_string();
            if value != self.search_query {
                self.search_query = value;
                self.recompute_filtered_indices();
                self.topic_list_state
                    .reset_with_uniform_height(self.filtered_indices.len(), TOPIC_ROW_HEIGHT_HINT);
                cx.notify();
            }
        } else if matches!(event, InputEvent::PressEnter { .. }) {
            let query = self.search_query.trim().to_string();
            self.open_global_search_with_query(query, window, cx);
        }
    }

    fn recompute_filtered_indices(&mut self) {
        let (indices, blocked_count) = filter_loaded_topics_with_stats(
            &self.topics,
            &self.search_query,
            &self.app_settings.blocked_keywords,
            &self.app_settings.blocked_usernames,
        );
        self.filtered_indices = indices;
        self.blocked_filtered_count = blocked_count;
    }

    fn category_tuple(&self) -> Option<(u32, String, Option<String>)> {
        let cat_id = self.selected_category_id?;
        let cat = self.category_map.get(&cat_id)?;
        let parent_slug = cat
            .parent_category_id
            .and_then(|pid| self.category_map.get(&pid))
            .map(|p| p.slug.clone());
        Some((cat.id, cat.slug.clone(), parent_slug))
    }

    pub(crate) fn select_feed_filter(&mut self, filter: TopicFeedFilter, cx: &mut Context<Self>) {
        if filter == TopicFeedFilter::Following && !self.require_login("查看关注动态", cx) {
            return;
        }
        if self.search_overlay.open {
            self.search_overlay.open = false;
        }
        if self.feed_filter == filter && !self.topics.is_empty() && self.cf_challenge_url.is_none() {
            cx.notify();
            return;
        }
        self.feed_filter = filter;
        if filter == TopicFeedFilter::Following {
            self.selected_category_id = None;
            self.selected_tag = None;
        }
        self.reload_topics(cx);
    }

    pub(crate) fn select_top_period(&mut self, period: TopPeriod, cx: &mut Context<Self>) {
        if self.top_period == period {
            return;
        }
        self.top_period = period;
        if self.feed_filter == TopicFeedFilter::Top {
            self.reload_topics(cx);
        } else {
            cx.notify();
        }
    }

    pub(crate) fn select_category(&mut self, category_id: Option<u32>, cx: &mut Context<Self>) {
        if self.search_overlay.open {
            self.search_overlay.open = false;
        }
        if self.selected_category_id == category_id
            && !self.topics.is_empty()
            && self.cf_challenge_url.is_none()
        {
            cx.notify();
            return;
        }
        self.selected_category_id = category_id;
        if self.feed_filter == TopicFeedFilter::Following && category_id.is_some() {
            self.feed_filter = TopicFeedFilter::Latest;
        }
        self.reload_topics(cx);
    }

    pub(crate) fn toggle_tag(&mut self, tag: String, cx: &mut Context<Self>) {
        if self.search_overlay.open {
            self.search_overlay.open = false;
        }
        if self.selected_tag.as_deref() == Some(tag.as_str()) {
            self.selected_tag = None;
        } else {
            self.selected_tag = Some(tag);
            if self.feed_filter == TopicFeedFilter::Following {
                self.feed_filter = TopicFeedFilter::Latest;
            }
        }
        self.reload_topics(cx);
    }

    pub(crate) fn refresh_all(&mut self, cx: &mut Context<Self>) {
        let need_site_refresh = self.ordered_categories.is_empty()
            || self
                .site_info_fetched_at
                .is_none_or(|t| t.elapsed() >= Duration::from_secs(600));
        if need_site_refresh {
            let expected_site = self.active_site;
            let expected_switch_gen = self.site_switch_gen;
            let tokio_rt = self.tokio_rt.clone();
            let client = self.client.pinned_to_current_site();
            cx.spawn(async move |this, cx| {
                let site_res =
                    spawn_tokio(&tokio_rt, async move { client.fetch_site_info().await })
                        .await
                        .unwrap_or_else(|e| Err(DiscourseError::Network(e.to_string())));
                if let Ok(site) = site_res {
                    let _ = this.update(cx, |view, cx| {
                        if view.active_site != expected_site
                            || view.site_switch_gen != expected_switch_gen
                        {
                            return;
                        }
                        view.apply_site_info(site);
                        cx.notify();
                    });
                }
            })
            .detach();
        }

        if self.auth_verify_in_flight
            && !self.bootstrap_in_flight
            && !self.account_switch_in_flight
            && !self.pending_deeplink_commands.is_empty()
            && !self.client.is_cf_or_rate_limited()
        {
            self.verify_pending_deeplink_session(
                self.active_site,
                self.auth_session_verify_gen,
                cx,
            );
        }

        self.reload_topics(cx);
    }

    pub(crate) fn is_active_tab_loading(&self) -> bool {
        match &self.active_tab {
            Some(WorkspaceTabKind::Topic(_)) => self.detail_loading,
            Some(WorkspaceTabKind::Profile(_)) => {
                self.profile_panel.loading_header || self.profile_panel.loading_list
            }
            Some(WorkspaceTabKind::LdStore) => self.ecosystem_overlay.store_loading,
            Some(WorkspaceTabKind::Settings) | None => self.topics_loading,
        }
    }

    /// 根据当前激活标签上下文精准刷新内容，避免在读帖时误刷整个话题列表。
    pub(crate) fn refresh_active_tab(&mut self, cx: &mut Context<Self>) {
        match self.active_tab.clone() {
            Some(WorkspaceTabKind::Topic(tid)) => {
                self.selected_topic_id = Some(tid);
                self.refresh_current_topic(cx);
            }
            Some(WorkspaceTabKind::Profile(target_opt)) => {
                if let Some(uname) = target_opt
                    .or_else(|| self.current_user.as_ref().map(|u| u.username.clone()))
                {
                    self.load_profile_target_data(uname, cx);
                } else {
                    self.refresh_all(cx);
                }
            }
            Some(WorkspaceTabKind::Settings) => {
                self.refresh_media_cache_stats(cx);
                self.show_notice("设置与本地缓存统计已刷新", cx);
                cx.notify();
            }
            Some(WorkspaceTabKind::LdStore) => {
                self.refresh_ld_store(true, cx);
            }
            None => self.refresh_all(cx),
        }
    }

    fn apply_preloaded_config_to_workspace(
        &mut self,
        cfg: PreloadedSiteConfig,
        expected_site: ForumSite,
        expected_user_id: Option<u64>,
        expected_session_gen: u64,
    ) {
        if self.active_site != expected_site
            || self.account_switch_in_flight
            || self.current_user.as_ref().map(|u| u.id) != expected_user_id
            || self.session_gen != expected_session_gen
        {
            return;
        }
        self.site_post_limits = cfg.limits;
        self.user_premium_min_post_length = cfg.user_premium_min_post_length;
        self.preloaded_config_fetched_at = Some(Instant::now());
        if let Some(score) = cfg.current_user_gamification_score {
            if let Some(u) = self.current_user.as_mut()
                && u.gamification_score.is_none()
            {
                u.gamification_score = Some(score);
            }
            let is_self_prof = self
                .current_user
                .as_ref()
                .zip(self.profile_panel.profile.as_ref())
                .is_some_and(|(u, p)| u.username.eq_ignore_ascii_case(&p.username));
            if is_self_prof
                && let Some(p) = self.profile_panel.profile.as_mut()
                && p.gamification_score.is_none()
            {
                p.gamification_score = Some(score);
            }
        }
        self.message_bus.configure_with_context(
            cfg.long_polling_base_url,
            cfg.shared_session_key,
            expected_site.base_url(),
            expected_user_id,
            expected_session_gen,
        );
    }

    /// 错峰延迟 2.5 秒拉取首页 `data-preloaded` 配置，同步字数限制与 MessageBus 参数。
    fn schedule_preloaded_config_fetch(&mut self, force: bool, cx: &mut Context<Self>) {
        self.fetch_preloaded_config_after(force, Duration::from_millis(2500), cx);
    }

    /// 在指定延迟后拉取首页 `data-preloaded` 配置（同站切号成功后传 `Duration::ZERO` 立即刷新 `shared_session_key`）。
    fn fetch_preloaded_config_after(
        &mut self,
        force: bool,
        delay: Duration,
        cx: &mut Context<Self>,
    ) {
        if !force
            && self
                .preloaded_config_fetched_at
                .is_some_and(|t| t.elapsed() < Duration::from_secs(300))
        {
            return;
        }
        let expected_site = self.active_site;
        let expected_switch_gen = self.site_switch_gen;
        let expected_identity = self.current_identity_key();
        let tokio_rt = self.tokio_rt.clone();
        let client = self.client.pinned_to_current_session();
        cx.spawn(async move |this, cx| {
            if !delay.is_zero() {
                cx.background_executor().timer(delay).await;
            }
            let should_skip = this
                .update(cx, |view, _| {
                    view.active_site != expected_site
                        || view.site_switch_gen != expected_switch_gen
                        || view.account_switch_in_flight
                        || view.current_identity_key() != expected_identity
                        || view.auth_in_flight
                        || view.cf_challenge_url.is_some()
                        || matches!(
                            view.cf_verify_phase,
                            CfVerifyPhase::AutoVerifying | CfVerifyPhase::ManualRequired
                        )
                        || view.client.is_cf_or_rate_limited()
                })
                .unwrap_or(true);
            if should_skip {
                return;
            }
            let res = spawn_tokio(&tokio_rt, async move {
                client.fetch_preloaded_site_config().await
            })
            .await;
            if let Ok(Ok(cfg)) = res {
                let _ = this.update(cx, |view, cx| {
                    if view.active_site != expected_site
                        || view.site_switch_gen != expected_switch_gen
                        || view.account_switch_in_flight
                        || view.current_identity_key() != expected_identity
                    {
                        return;
                    }
                    view.apply_preloaded_config_to_workspace(
                        cfg,
                        expected_site,
                        expected_identity.user_id,
                        expected_identity.session_gen,
                    );
                    cx.notify();
                });
            }
        })
        .detach();
    }

    /// 切回已缓存话题标签页时静默增量同步尾楼新回复（严守同站点/同账号与导航代次，不重置当前滚动位置）。
    fn sync_active_topic_new_posts(&mut self, topic_id: u64, cx: &mut Context<Self>) {
        self.sync_active_topic_stream_inner(topic_id, false, cx);
    }

    /// 实时推送发生跳号断层或触底缺少后续 stream ID 时，按当前已载尾端受控拉取权威流列表并补平尾楼。
    fn sync_topic_stream_after_realtime_gap(&mut self, topic_id: u64, cx: &mut Context<Self>) {
        self.sync_active_topic_stream_inner(topic_id, true, cx);
    }

    fn sync_active_topic_stream_inner(
        &mut self,
        topic_id: u64,
        force_for_realtime_gap: bool,
        cx: &mut Context<Self>,
    ) {
        if self.auth_in_flight
            || self.detail_loading
            || self.cf_challenge_url.is_some()
            || matches!(
                self.cf_verify_phase,
                CfVerifyPhase::AutoVerifying | CfVerifyPhase::ManualRequired
            )
            || self.client.is_cf_or_rate_limited()
            || self.topic_sync_in_flight.contains(&topic_id)
        {
            return;
        }
        let Some(active) = self.detail.as_ref().filter(|d| d.data.id == topic_id) else {
            return;
        };
        let has_realtime_gap = active.pending_realtime_tail_post_number.is_some();
        let list_has_more = self
            .topics
            .iter()
            .find(|t| t.id == topic_id)
            .is_some_and(|t| t.posts_count > active.data.posts_count);
        let elapsed = active.last_synced_at.elapsed();
        let should_sync = if force_for_realtime_gap || has_realtime_gap {
            elapsed >= Duration::from_millis(800) || has_realtime_gap
        } else {
            (list_has_more && elapsed >= Duration::from_secs(5)) || elapsed >= Duration::from_secs(120)
        };
        if !should_sync {
            return;
        }

        self.topic_sync_in_flight.insert(topic_id);
        let max_loaded_no = active
            .rendered_posts
            .iter()
            .map(|r| r.post.post_number)
            .max()
            .unwrap_or(0);
        let near_post = if force_for_realtime_gap || has_realtime_gap {
            max_loaded_no.saturating_add(1).max(1)
        } else {
            active.data.highest_post_number.max(1)
        };
        let expected_site = self.active_site;
        let expected_switch_gen = self.site_switch_gen;
        let expected_identity = self.current_identity_key();
        let expected_detail_gen = self.committed_detail_gen;
        let client = self.client.pinned_to_current_session();
        let tokio_rt = self.tokio_rt.clone();
        cx.spawn(async move |this, cx| {
            let res = spawn_tokio(&tokio_rt, async move {
                client
                    .fetch_topic_detail_with_priority(
                        topic_id,
                        Some(near_post),
                        linuxdo_discourse::RequestPriority::Low,
                    )
                    .await
            })
            .await
            .unwrap_or_else(|e| Err(DiscourseError::Network(e.to_string())));

            let _ = this.update(cx, |view, cx| {
                if view.active_site != expected_site || view.site_switch_gen != expected_switch_gen {
                    return;
                }
                view.topic_sync_in_flight.remove(&topic_id);
                if view.account_switch_in_flight || view.current_identity_key() != expected_identity
                {
                    return;
                }
                let Ok(fresh) = res else {
                    return;
                };
                let fresh_posts_count = fresh.posts_count;

                let mut added_count = 0usize;
                let mut reconciled_stream = false;
                let origin = view.site_origin();

                if view.committed_detail_gen == expected_detail_gen
                    && view.detail_identity == Some(expected_identity)
                    && let Some(active) = view.detail.as_mut().filter(|d| d.data.id == topic_id)
                {
                    let had_pending = active.pending_realtime_tail_post_number.is_some();
                    let prev_stream_len = active.data.stream_post_ids.len();
                    added_count = active.apply_background_tail_sync(&fresh, origin);
                    reconciled_stream = had_pending
                        && (active.pending_realtime_tail_post_number.is_none()
                            || active.data.stream_post_ids.len() > prev_stream_len);
                    let snapshot = active.clone();
                    view.cache_topic_detail(&snapshot);
                } else if let Some(cached) = view
                    .topic_detail_cache
                    .get_mut(&topic_id)
                    .filter(|c| c.owner_identity == Some(expected_identity))
                {
                    added_count = cached.apply_background_tail_sync(&fresh, origin);
                }

                if let Some(topic) = view.topics.iter_mut().find(|t| t.id == topic_id)
                    && fresh_posts_count > topic.posts_count
                {
                    topic.posts_count = fresh_posts_count;
                    topic.reply_count = fresh_posts_count.saturating_sub(1);
                }

                if view.committed_detail_gen == expected_detail_gen
                    && view.selected_topic_id == Some(topic_id)
                {
                    if added_count > 0 {
                        view.show_notice(format!("已自动同步 {added_count} 条新回复"), cx);
                        cx.notify();
                    } else if reconciled_stream {
                        cx.notify();
                    }
                }
            });
        })
        .detach();
    }

    pub(crate) fn reload_topics(&mut self, cx: &mut Context<Self>) {
        self.topics_req_gen = self.topics_req_gen.wrapping_add(1);
        let req_gen = self.topics_req_gen;

        self.topics_loading = true;
        self.topics_loading_more = false;
        self.topics_load_more_failed = false;
        self.topics_auto_load_queued = false;
        self.has_more_topics = false;
        self.next_topics_page = 1;
        self.following_before_cursor = None;
        self.cf_challenge_url = None;
        self.clear_error_toast();
        self.topics.clear();
        self.filtered_indices.clear();
        self.topic_list_state.reset(0);

        let filter = self.feed_filter;
        let top_period = self.top_period;
        let current_username = self.current_user.as_ref().map(|u| u.username.clone());
        let category = self.category_tuple();
        let tag = self.selected_tag.clone();
        let client = self.client.clone();
        let tokio_rt = self.tokio_rt.clone();

        cx.notify();

        if filter == TopicFeedFilter::Following {
            let Some(uname) = current_username.filter(|s| !s.trim().is_empty()) else {
                self.topics_loading = false;
                self.feed_filter = TopicFeedFilter::Latest;
                self.reload_topics(cx);
                return;
            };
            cx.spawn(async move |this, cx| {
                let res = spawn_tokio(&tokio_rt, async move {
                    client.fetch_following_feed(&uname, None).await
                })
                .await
                .unwrap_or_else(|e| Err(DiscourseError::Network(e.to_string())));

                let _ = this.update(cx, |view, cx| {
                    if view.topics_req_gen != req_gen {
                        return;
                    }
                    view.topics_loading = false;
                    match res {
                        Ok(page) => {
                            view.cf_challenge_url = None;
                            view.cf_verify_phase = CfVerifyPhase::Idle;
                            view.pending_cf_retry_topics = false;
                            view.topics = page.topics;
                            view.has_more_topics = page.has_more;
                            view.following_before_cursor = page.next_before;
                            view.recompute_filtered_indices();
                            view.topic_list_state.reset_with_uniform_height(
                                view.filtered_indices.len(),
                                TOPIC_ROW_HEIGHT_HINT,
                            );
                        }
                        Err(err) => {
                            if matches!(err, DiscourseError::CfChallenge { .. }) {
                                view.pending_cf_retry_topics = true;
                            }
                            view.handle_discourse_error(&err, cx);
                        }
                    }
                    cx.notify();
                });
            })
            .detach();
            return;
        }

        cx.spawn(async move |this, cx| {
            let res = spawn_tokio(&tokio_rt, async move {
                let cat_ref = category
                    .as_ref()
                    .map(|(id, slug, pslug)| (*id, slug.as_str(), pslug.as_deref()));
                client
                    .fetch_topics_with_period(filter, Some(top_period), cat_ref, tag.as_deref(), 0)
                    .await
            })
            .await
            .unwrap_or_else(|e| Err(DiscourseError::Network(e.to_string())));

            let _ = this.update(cx, |view, cx| {
                if view.topics_req_gen != req_gen {
                    return;
                }
                view.topics_loading = false;
                match res {
                    Ok(page) => {
                        view.cf_challenge_url = None;
                        view.cf_verify_phase = CfVerifyPhase::Idle;
                        view.pending_cf_retry_topics = false;
                        if view
                            .cf_auto_last_attempt_at
                            .is_none_or(|t| t.elapsed() >= Duration::from_secs(30))
                        {
                            view.cf_auto_recent_attempts.clear();
                            view.cf_auto_circuit_until = None;
                        }
                        view.topics = page.topics;
                        view.has_more_topics = page.has_more;
                        view.next_topics_page = page.next_page;
                        view.recompute_filtered_indices();
                        view.topic_list_state.reset_with_uniform_height(
                            view.filtered_indices.len(),
                            TOPIC_ROW_HEIGHT_HINT,
                        );
                    }
                    Err(err) => {
                        if matches!(err, DiscourseError::CfChallenge { .. }) {
                            view.pending_cf_retry_topics = true;
                        }
                        view.handle_discourse_error(&err, cx);
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(crate) fn load_next_topics_page(&mut self, cx: &mut Context<Self>) {
        if self.topics_loading || self.topics_loading_more || !self.has_more_topics {
            return;
        }
        let req_gen = self.topics_req_gen;
        let page = self.next_topics_page;
        let before_cursor = self.following_before_cursor.clone();
        self.topics_loading_more = true;
        self.topics_load_more_failed = false;
        self.clear_error_toast();

        let filter = self.feed_filter;
        let top_period = self.top_period;
        let current_username = self.current_user.as_ref().map(|u| u.username.clone());
        let category = self.category_tuple();
        let tag = self.selected_tag.clone();
        let client = self.client.clone();
        let tokio_rt = self.tokio_rt.clone();

        cx.notify();

        if filter == TopicFeedFilter::Following {
            let Some(uname) = current_username.filter(|s| !s.trim().is_empty()) else {
                self.topics_loading_more = false;
                self.has_more_topics = false;
                cx.notify();
                return;
            };
            cx.spawn(async move |this, cx| {
                let res = spawn_tokio(&tokio_rt, async move {
                    client
                        .fetch_following_feed(&uname, before_cursor.as_deref())
                        .await
                })
                .await
                .unwrap_or_else(|e| Err(DiscourseError::Network(e.to_string())));

                let _ = this.update(cx, |view, cx| {
                    if view.topics_req_gen != req_gen {
                        return;
                    }
                    view.topics_loading_more = false;
                    match res {
                        Ok(page_data) => {
                            let prev_len = view.filtered_indices.len();
                            let existing_keys: HashSet<(u64, Option<u32>)> = view
                                .topics
                                .iter()
                                .map(|t| (t.id, t.jump_post_number))
                                .collect();
                            for topic in page_data.topics {
                                if !existing_keys.contains(&(topic.id, topic.jump_post_number)) {
                                    view.topics.push(topic);
                                }
                            }
                            view.has_more_topics = page_data.has_more;
                            view.following_before_cursor = page_data.next_before;
                            view.recompute_filtered_indices();
                            let new_len = view.filtered_indices.len();
                            if view.search_query.trim().is_empty() && new_len > prev_len {
                                view.topic_list_state
                                    .splice(prev_len..prev_len, new_len - prev_len);
                            } else if new_len != prev_len {
                                view.topic_list_state
                                    .reset_with_uniform_height(new_len, TOPIC_ROW_HEIGHT_HINT);
                            }
                        }
                        Err(err) => {
                            view.topics_load_more_failed = true;
                            if matches!(err, DiscourseError::CfChallenge { .. }) {
                                view.pending_cf_retry_topics = true;
                            }
                            view.handle_discourse_error(&err, cx);
                        }
                    }
                    cx.notify();
                });
            })
            .detach();
            return;
        }

        cx.spawn(async move |this, cx| {
            let res = spawn_tokio(&tokio_rt, async move {
                let cat_ref = category
                    .as_ref()
                    .map(|(id, slug, pslug)| (*id, slug.as_str(), pslug.as_deref()));
                client
                    .fetch_topics_with_period(
                        filter,
                        Some(top_period),
                        cat_ref,
                        tag.as_deref(),
                        page,
                    )
                    .await
            })
            .await
            .unwrap_or_else(|e| Err(DiscourseError::Network(e.to_string())));

            let _ = this.update(cx, |view, cx| {
                if view.topics_req_gen != req_gen {
                    return;
                }
                view.topics_loading_more = false;
                match res {
                    Ok(page_data) => {
                        let prev_len = view.filtered_indices.len();
                        let existing_ids: HashSet<u64> =
                            view.topics.iter().map(|t| t.id).collect();
                        for topic in page_data.topics {
                            if !existing_ids.contains(&topic.id) {
                                view.topics.push(topic);
                            }
                        }
                        view.has_more_topics = page_data.has_more;
                        view.next_topics_page = page_data.next_page;
                        view.recompute_filtered_indices();
                        let new_len = view.filtered_indices.len();
                        if view.search_query.trim().is_empty() && new_len > prev_len {
                            view.topic_list_state
                                .splice(prev_len..prev_len, new_len - prev_len);
                        } else if new_len != prev_len {
                            view.topic_list_state
                                .reset_with_uniform_height(new_len, TOPIC_ROW_HEIGHT_HINT);
                        }
                    }
                    Err(err) => {
                        view.topics_load_more_failed = true;
                        if matches!(err, DiscourseError::CfChallenge { .. }) {
                            view.pending_cf_retry_topics = true;
                        }
                        view.handle_discourse_error(&err, cx);
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// 计算打开帖子时应当跳往的目标楼层（显式楼层优先，其次遵循上次阅读记录）。
    fn resolve_resume_post_number(
        &self,
        topic_id: u64,
        explicit_post: Option<u32>,
    ) -> Option<u32> {
        if explicit_post.is_some() {
            return explicit_post;
        }
        if !self.app_settings.auto_jump_last_read {
            return None;
        }
        self.topics
            .iter()
            .find(|t| t.id == topic_id)
            .and_then(|t| t.last_read_post_number)
            .filter(|&n| n > 1)
    }

    fn present_topic_navigation_error(&mut self, err: &DiscourseError, cx: &mut Context<Self>) {
        match err {
            DiscourseError::HttpStatus { status: 404 | 410, .. } => {
                self.show_error("目标话题或楼层不存在，可能已被删除", false, cx);
            }
            DiscourseError::HttpStatus { status: 403, .. } => {
                self.show_error("没有权限访问该话题或楼层", false, cx);
            }
            _ => self.handle_discourse_error(err, cx),
        }
    }
}

impl WorkspaceView {
    fn current_visible_post_number_for_refresh(&self, topic_id: u64) -> Option<u32> {
        let active = self.detail.as_ref().filter(|d| d.data.id == topic_id)?;
        if let Some(pending_no) = self.pending_scroll_post {
            return Some(pending_no);
        }
        let offset_y = f32::from(self.detail_scroll_handle.offset().y);
        let max_offset_y = f32::from(self.detail_scroll_handle.max_offset().y).max(0.0);
        let scrolled_y = (-offset_y).max(0.0);
        let snap = self.rendered_post_layout.borrow();
        infer_current_post_number_from_snapshot(
            &active.rendered_posts,
            &snap,
            topic_id,
            scrolled_y,
            max_offset_y,
        )
        .or_else(|| active.rendered_posts.first().map(|rp| rp.post.post_number))
    }

    /// 统一话题导航入口（普通列表点击传 `open_as_retained = false` 复用单预览槽；通知/深链传 `true` 创建或提升为保留标签）。
    pub(crate) fn open_topic_for_navigation(
        &mut self,
        topic_id: u64,
        target_post: Option<u32>,
        open_as_retained: bool,
        cx: &mut Context<Self>,
    ) {
        self.open_topic_for_navigation_internal(
            topic_id,
            TopicNavigationOptions {
                explicit_post: target_post,
                preserve_scroll_post: None,
                open_as_retained,
                force_refresh: false,
                allow_detail_resume_fallback: target_post.is_none(),
                allow_last_read_divider: target_post.is_none(),
                history_nav: None,
            },
            cx,
        );
    }

    pub(crate) fn select_topic(
        &mut self,
        topic_id: u64,
        post_number: Option<u32>,
        cx: &mut Context<Self>,
    ) {
        self.open_topic_for_navigation(topic_id, post_number, false, cx);
    }

    fn open_topic_for_navigation_internal(
        &mut self,
        topic_id: u64,
        opts: TopicNavigationOptions,
        cx: &mut Context<Self>,
    ) {
        let mut history_nav = opts.history_nav;
        self.pending_history_nav = None;
        if self.account_switch_in_flight {
            self.show_notice("正在切换账号，请稍候完成后再打开话题", cx);
            return;
        }
        let explicit_target = opts.explicit_post.filter(|&n| n > 0);
        let open_as_retained = opts.open_as_retained;
        let fallback_title = self
            .topics
            .iter()
            .find(|t| t.id == topic_id)
            .map(|t| t.title.clone())
            .or_else(|| {
                self.detail
                    .as_ref()
                    .filter(|d| d.data.id == topic_id)
                    .map(|d| d.data.title.clone())
            })
            .or_else(|| {
                self.cached_topic_detail(topic_id)
                    .map(|d| d.data.title.clone())
            })
            .unwrap_or_else(|| format!("话题 #{topic_id}"));
        let fallback_slug = self
            .topics
            .iter()
            .find(|t| t.id == topic_id)
            .map(|t| t.slug.clone())
            .unwrap_or_default();

        let target_kind = WorkspaceTabKind::Topic(topic_id);
        let had_existing_tab = self.open_tabs.iter().any(|t| t.kind == target_kind);

        // 命中当前已加载话题且非强制刷新、非加载中、身份匹配：直接复用并精确定位，不重发全帖请求
        let cur_id = self.current_identity_key();
        let current_has_target = !opts.force_refresh
            && !self.detail_loading
            && !self.account_switch_in_flight
            && self.detail_identity == Some(cur_id)
            && self.detail.as_ref().is_some_and(|active| {
                active.data.id == topic_id
                    && explicit_target
                        .is_none_or(|pno| active.rendered_posts.iter().any(|rp| rp.post.post_number == pno))
            });
        if current_has_target {
            if !self.nav_restoring
                && history_nav.is_none()
                && self.active_tab != Some(target_kind.clone())
            {
                self.record_nav_snapshot();
            }
            let prev_active = self.active_tab.clone();
            if prev_active.as_ref() != Some(&target_kind) {
                self.save_active_tab_scroll_and_cache();
                if let Some(prev) = prev_active.clone() {
                    self.last_left_tab = Some(prev);
                }
            }
            if !self.upsert_open_tab_with_role(
                target_kind.clone(),
                &fallback_title,
                &fallback_slug,
                open_as_retained,
                cx,
            ) {
                return;
            }
            if let Some(intent) = history_nav.take() {
                self.commit_history_nav_intent(intent);
            }
            if let Some(tab) = self.open_tabs.iter_mut().find(|t| t.kind == target_kind) {
                tab.pending_target_post = None;
                tab.background_open_gen = 0;
            }
            self.close_orphaned_topic_composer(cx);
            self.pending_nav_topic_id = None;
            self.active_tab = Some(target_kind);
            self.selected_topic_id = Some(topic_id);
            self.message_bus.set_topic(Some(topic_id));
            self.detail_req_gen = self.detail_req_gen.wrapping_add(1);
            self.bump_committed_detail_gen();
            self.cancel_pagination_loads();
            self.nav_req_gen = self.nav_req_gen.wrapping_add(1);
            self.jump_req_gen = self.jump_req_gen.wrapping_add(1);
            self.clear_hover_overlays();
            self.clear_error_toast();

            if let Some(target_no) = explicit_target {
                let mut need_relayout = false;
                if let Some(active) = self.detail.as_ref() {
                    let op_username = crate::views::detail::resolve_topic_op_username(
                        &active.data,
                        &active.rendered_posts,
                        &self.topics,
                    );
                    if let Some(found) = active
                        .rendered_posts
                        .iter()
                        .find(|rp| rp.post.post_number == target_no)
                    {
                        if self.only_op_filter
                            && op_username
                                .as_deref()
                                .is_none_or(|op| !found.post.username.eq_ignore_ascii_case(op))
                        {
                            self.only_op_filter = false;
                            need_relayout = true;
                        }
                        if self.nested_view_enabled
                            && uncollapse_nested_ancestors_for_post(
                                &active.rendered_posts,
                                &mut self.collapsed_nested_posts,
                                target_no,
                            )
                        {
                            need_relayout = true;
                        }
                    }
                }
                self.clear_scroll_anchor();
                self.pending_scroll_y = None;
                self.pending_scroll_post = Some(target_no);
                self.highlighted_post_number = Some(target_no).filter(|&n| n > 1);
                self.post_scroll_queued = false;
                if need_relayout || prev_active.as_ref() != self.active_tab.as_ref() {
                    self.rendered_post_layout.borrow_mut().reset_for_topic(None);
                } else {
                    let max_y = f32::from(self.detail_scroll_handle.max_offset().y);
                    if max_y > 1.0 {
                        self.apply_pending_post_scroll(max_y);
                    }
                }
                self.show_notice(format!("已定位至 #{target_no} 楼"), cx);
            }
            self.sync_active_topic_new_posts(topic_id, cx);
            cx.notify();
            return;
        }

        // 命中 topic_detail_cache（绑定当前账号身份）且非强制刷新、已加载目标楼层窗口时，直接切换复用并后台节流增量同步
        let cached_hit = if !opts.force_refresh && !self.account_switch_in_flight {
            self.cached_topic_detail(topic_id).cloned().filter(|cached| {
                explicit_target
                    .is_none_or(|pno| cached.rendered_posts.iter().any(|rp| rp.post.post_number == pno))
            })
        } else {
            None
        };
        if let Some(cached) = cached_hit {
            self.flush_reading_timings();
            if !self.nav_restoring
                && history_nav.is_none()
                && self.active_tab != Some(target_kind.clone())
            {
                self.record_nav_snapshot();
            }
            let prev_active = self.active_tab.clone();
            self.save_active_tab_scroll_and_cache();
            if !self.upsert_open_tab_with_role(
                target_kind.clone(),
                &cached.data.title,
                &cached.data.slug,
                open_as_retained,
                cx,
            ) {
                return;
            }
            if let Some(intent) = history_nav.take() {
                self.commit_history_nav_intent(intent);
            }
            if let Some(tab) = self.open_tabs.iter_mut().find(|t| t.kind == target_kind) {
                tab.pending_target_post = None;
                tab.background_open_gen = 0;
            }
            if let Some(prev) = prev_active
                && prev != target_kind
            {
                self.last_left_tab = Some(prev);
            }
            self.close_orphaned_topic_composer(cx);
            self.pending_nav_topic_id = None;
            self.ai_assistant_overlay.open = false;
            self.ai_assistant_overlay.resize_drag = None;
            self.detail_req_gen = self.detail_req_gen.wrapping_add(1);
            self.bump_committed_detail_gen();
            self.cancel_pagination_loads();
            self.nav_req_gen = self.nav_req_gen.wrapping_add(1);
            self.jump_req_gen = self.jump_req_gen.wrapping_add(1);
            self.active_tab = Some(target_kind);
            self.selected_topic_id = Some(topic_id);
            self.message_bus.set_topic(Some(topic_id));
            self.clear_hover_overlays();
            self.post_more_menu = None;
            self.post_context_menu = None;
            self.flag_post_dialog = None;
            self.expanded_post_images.clear();
            self.expanded_post_replies.clear();
            self.loading_post_replies.clear();
            self.collapsed_nested_posts.clear();
            self.toggled_details_blocks.clear();
            self.revealed_spoiler_blocks.clear();
            self.poll_pending_selections.clear();
            self.reaction_btn_bounds.borrow_mut().clear();
            self.boost_chip_bounds.borrow_mut().clear();
            self.pending_live_posts = None;
            self.live_post_batch_gen = self.live_post_batch_gen.wrapping_add(1);
            self.detail_loading = false;
            self.loading_earlier_posts = false;
            self.loading_more_posts = false;
            self.posts_load_more_failed = false;
            self.posts_auto_load_queued = false;
            self.pending_bottom_sync_topic = None;
            self.only_op_filter = false;
            self.lightbox = None;
            self.quoted_post_preview = None;
            self.clear_scroll_anchor();
            self.rendered_post_layout.borrow_mut().reset_for_topic(None);

            if let Some(target_no) = explicit_target {
                self.highlighted_post_number = Some(target_no).filter(|&n| n > 1);
                self.pending_scroll_y = None;
                self.pending_scroll_post = Some(target_no);
                self.show_notice(format!("已定位至 #{target_no} 楼"), cx);
            } else {
                let (saved_y, saved_post) = self
                    .open_tabs
                    .iter()
                    .find(|t| t.kind == WorkspaceTabKind::Topic(topic_id))
                    .map(|t| (Some(t.scroll_y).filter(|&y| y < -1.0), t.last_post_number))
                    .unwrap_or((None, None));
                self.highlighted_post_number = None;
                if saved_y.is_some() {
                    self.pending_scroll_y = saved_y;
                    self.pending_scroll_post = saved_post;
                } else {
                    self.pending_scroll_y = None;
                    self.pending_scroll_post = None;
                    self.detail_scroll_handle.set_offset(point(px(0.), px(0.)));
                    self.last_detail_scroll_y = 0.0;
                }
            }
            self.post_scroll_queued = false;
            self.clear_error_toast();
            if let Some(topic) = self.topics.iter_mut().find(|t| t.id == topic_id) {
                topic.unseen = false;
                topic.new_posts = 0;
            }
            let post_numbers: Vec<u32> = cached
                .rendered_posts
                .iter()
                .map(|rp| rp.post.post_number)
                .collect();
            self.detail = Some(cached);
            self.detail_identity = Some(cur_id);
            self.topic_opened_at = Some((topic_id, Instant::now(), post_numbers));
            self.sync_active_topic_new_posts(topic_id, cx);
            cx.notify();
            return;
        }

        // 未命中缓存或强制刷新：先做容量预检，拿到有效详情后再提交标签替换/LRU 淘汰/旧编辑器收口；失败无损保留旧会话与草稿
        let precheck_policy = self.build_tab_upsert_policy(open_as_retained, cx);
        if check_upsert_open_tab_capacity(
            &self.open_tabs,
            self.active_tab.as_ref(),
            &target_kind,
            &precheck_policy,
        ) == TabUpsertOutcome::CapacityBlockedNoCandidate
        {
            self.show_error(
                "已打开标签页达到 16 个上限，且其余标签均处于固定、当前、刚离开、草稿或发送中保护状态，请先手动关闭部分标签",
                false,
                cx,
            );
            return;
        }
        if let Some(tab) = self.open_tabs.iter_mut().find(|t| t.kind == target_kind) {
            if explicit_target.is_some() {
                tab.pending_target_post = explicit_target;
            }
            tab.background_open_gen = 0;
        }

        let target_post = explicit_target
            .or(opts.preserve_scroll_post)
            .or_else(|| {
                if opts.force_refresh {
                    None
                } else {
                    self.resolve_resume_post_number(topic_id, None)
                }
            });

        let is_in_place_reload = self.selected_topic_id == Some(topic_id)
            && self.active_tab == Some(target_kind.clone())
            && self.detail.as_ref().is_some_and(|d| d.data.id == topic_id);
        let show_detail_skeleton = self.detail.is_none() || is_in_place_reload;

        self.detail_req_gen = self.detail_req_gen.wrapping_add(1);
        let req_gen = self.detail_req_gen;
        self.nav_req_gen = self.nav_req_gen.wrapping_add(1);
        let nav_gen = self.nav_req_gen;
        self.jump_req_gen = self.jump_req_gen.wrapping_add(1);
        self.pending_nav_topic_id = Some(topic_id);
        self.pending_history_nav = history_nav.take().map(|intent| (nav_gen, intent));

        if show_detail_skeleton {
            self.detail_loading = true;
            self.bump_committed_detail_gen();
            self.cancel_pagination_loads();
            self.posts_load_more_failed = false;
            self.posts_auto_load_queued = false;
            self.pending_bottom_sync_topic = None;
            self.timeline_scrub_drag = false;
            self.timeline_scrub_ratio = None;
            self.clear_error_toast();
            if is_in_place_reload {
                self.show_persistent_notice(
                    if opts.force_refresh {
                        "正在强制刷新当前话题...".to_string()
                    } else {
                        format!("正在加载「{fallback_title}」...")
                    },
                    cx,
                );
            }
        } else {
            self.clear_error_toast();
            self.show_persistent_notice(format!("正在打开「{fallback_title}」..."), cx);
        }

        let expected_site = self.active_site;
        let expected_switch_gen = self.site_switch_gen;
        let expected_identity = self.current_identity_key();
        let expected_tabs_reset_gen = self.tabs_reset_gen;
        let client = self.client.pinned_to_current_session();
        let tokio_rt = self.tokio_rt.clone();

        cx.notify();

        cx.spawn(async move |this, cx| {
            let res = spawn_tokio(&tokio_rt, async move {
                client.fetch_topic_detail(topic_id, target_post).await
            })
            .await
            .unwrap_or_else(|e| Err(DiscourseError::Network(e.to_string())));

            let _ = this.update(cx, |view, cx| {
                if view.active_site != expected_site
                    || view.site_switch_gen != expected_switch_gen
                    || view.account_switch_in_flight
                    || view.current_identity_key() != expected_identity
                    || view.tabs_reset_gen != expected_tabs_reset_gen
                    || view.detail_req_gen != req_gen
                    || view.nav_req_gen != nav_gen
                    || view.pending_nav_topic_id != Some(topic_id)
                {
                    return;
                }
                let pending_hnav = view
                    .pending_history_nav
                    .take()
                    .and_then(|(g, intent)| if g == nav_gen { Some(intent) } else { None });
                if had_existing_tab && !view.open_tabs.iter().any(|t| t.kind == target_kind) {
                    view.pending_nav_topic_id = None;
                    view.detail_loading = false;
                    view.clear_loading_toast();
                    cx.notify();
                    return;
                }

                view.pending_nav_topic_id = None;
                view.clear_loading_toast();

                match res {
                    Ok(mut data) => {
                        view.cf_challenge_url = None;
                        view.cf_verify_phase = CfVerifyPhase::Idle;
                        view.pending_cf_retry_topic = None;
                        if let Some(prev_cached) = view.cached_topic_detail(topic_id) {
                            let mut merged = prev_cached.data.clone();
                            merge_topic_detail_metadata(&mut merged, &data);
                            data.created_by_user_id = merged.created_by_user_id;
                            data.created_by_username = merged.created_by_username;
                            data.created_by_name = merged.created_by_name;
                        }
                        if let Some(topic) = view.topics.iter_mut().find(|t| t.id == topic_id)
                            && let Some(lr) = data.last_read_post_number
                        {
                            apply_topic_read_progress(std::slice::from_mut(topic), topic_id, lr);
                        }

                        if opts.allow_detail_resume_fallback
                            && view.app_settings.auto_jump_last_read
                            && target_post.is_none()
                            && let Some(resume_no) = data.last_read_post_number.filter(|&n| n > 1)
                        {
                            let in_loaded_window =
                                data.posts.iter().any(|p| p.post_number == resume_no);
                            if !in_loaded_window {
                                view.open_topic_for_navigation_internal(
                                    topic_id,
                                    TopicNavigationOptions {
                                        explicit_post: Some(resume_no),
                                        preserve_scroll_post: None,
                                        open_as_retained,
                                        force_refresh: opts.force_refresh,
                                        allow_detail_resume_fallback: false,
                                        allow_last_read_divider: opts.allow_last_read_divider,
                                        history_nav: pending_hnav,
                                    },
                                    cx,
                                );
                                return;
                            }
                            view.highlighted_post_number = Some(resume_no);
                            view.pending_scroll_post = Some(resume_no);
                        }

                        view.flush_reading_timings();
                        if !view.nav_restoring
                            && pending_hnav.is_none()
                            && view.active_tab != Some(target_kind.clone())
                        {
                            view.record_nav_snapshot();
                        }
                        let prev_active = view.active_tab.clone();
                        view.save_active_tab_scroll_and_cache();
                        if !view.upsert_open_tab_with_role(
                            target_kind.clone(),
                            &data.title,
                            &data.slug,
                            open_as_retained,
                            cx,
                        ) {
                            view.detail_loading = false;
                            cx.notify();
                            return;
                        }
                        if let Some(intent) = pending_hnav {
                            view.commit_history_nav_intent(intent);
                        }
                        if let Some(tab) = view.open_tabs.iter_mut().find(|t| t.kind == target_kind)
                        {
                            tab.pending_target_post = None;
                            tab.background_open_gen = 0;
                        }
                        if let Some(prev) = prev_active
                            && prev != target_kind
                        {
                            view.last_left_tab = Some(prev);
                        }
                        view.close_orphaned_topic_composer(cx);

                        if view.selected_topic_id != Some(topic_id) {
                            view.ai_assistant_overlay.open = false;
                            view.ai_assistant_overlay.resize_drag = None;
                        }
                        view.bump_committed_detail_gen();
                        view.cancel_pagination_loads();
                        view.active_tab = Some(target_kind);
                        view.selected_topic_id = Some(topic_id);
                        view.message_bus.set_topic(Some(topic_id));
                        view.clear_hover_overlays();
                        view.post_more_menu = None;
                        view.post_context_menu = None;
                        view.flag_post_dialog = None;
                        if !is_in_place_reload {
                            view.expanded_post_images.clear();
                            view.expanded_post_replies.clear();
                            view.collapsed_nested_posts.clear();
                            view.toggled_details_blocks.clear();
                            view.revealed_spoiler_blocks.clear();
                            view.poll_pending_selections.clear();
                        }
                        view.reaction_btn_bounds.borrow_mut().clear();
                        view.boost_chip_bounds.borrow_mut().clear();
                        view.pending_live_posts = None;
                        view.live_post_batch_gen = view.live_post_batch_gen.wrapping_add(1);
                        view.last_detail_scroll_y = 0.0;
                        view.pending_scroll_y = None;
                        view.pending_bottom_sync_topic = None;
                        view.clear_scroll_anchor();
                        view.rendered_post_layout.borrow_mut().reset_for_topic(None);
                        if !opts.force_refresh {
                            view.only_op_filter = false;
                        }
                        view.lightbox = None;
                        view.quoted_post_preview = None;
                        view.detail_loading = false;
                        view.posts_load_more_failed = false;
                        view.posts_auto_load_queued = false;
                        view.timeline_scrub_drag = false;
                        view.timeline_scrub_ratio = None;
                        if let Some(topic) = view.topics.iter_mut().find(|t| t.id == topic_id) {
                            topic.unseen = false;
                            topic.new_posts = 0;
                        }

                        let post_numbers: Vec<u32> =
                            data.posts.iter().map(|p| p.post_number).collect();
                        let tid = data.id;
                        view.record_topic_visit(tid, &data.title, &data.slug, data.category_id);
                        let mut active = ActiveTopicDetail::from_data_with_identity(
                            data,
                            view.site_origin(),
                            Some(expected_identity),
                        );
                        if opts.allow_last_read_divider {
                            active.last_read_divider_post = active
                                .data
                                .last_read_post_number
                                .filter(|&n| n > 1 && n < active.data.highest_post_number);
                        }
                        if let Some(exp_no) = explicit_target {
                            if active.rendered_posts.iter().any(|rp| rp.post.post_number == exp_no) {
                                view.pending_scroll_y = None;
                                view.pending_scroll_post = Some(exp_no);
                                view.highlighted_post_number = Some(exp_no).filter(|&n| n > 1);
                            } else {
                                view.pending_scroll_post = None;
                                view.highlighted_post_number = None;
                                view.show_notice(
                                    format!("未找到 #{exp_no} 楼，可能已被删除或暂不可见"),
                                    cx,
                                );
                            }
                        } else if let Some(preserve_no) = opts.preserve_scroll_post {
                            if active
                                .rendered_posts
                                .iter()
                                .any(|rp| rp.post.post_number == preserve_no)
                            {
                                view.pending_scroll_y = None;
                                view.pending_scroll_post = Some(preserve_no);
                            } else {
                                view.pending_scroll_y = None;
                                view.pending_scroll_post = None;
                                view.detail_scroll_handle.set_offset(point(px(0.), px(0.)));
                            }
                        } else {
                            view.pending_scroll_y = None;
                            view.pending_scroll_post = target_post;
                            view.highlighted_post_number = target_post.filter(|&n| n > 1);
                            if target_post.is_none() {
                                view.detail_scroll_handle.set_offset(point(px(0.), px(0.)));
                            }
                        }
                        view.post_scroll_queued = false;
                        view.cache_topic_detail(&active);
                        view.detail = Some(active);
                        view.detail_identity = Some(expected_identity);
                        view.topic_opened_at = Some((tid, Instant::now(), post_numbers));
                        if opts.force_refresh {
                            view.show_notice("已强制刷新当前话题内容", cx);
                        }
                    }
                    Err(err) => {
                        view.detail_loading = false;
                        if matches!(err, DiscourseError::CfChallenge { .. }) {
                            view.pending_cf_retry_topic = Some(PendingTopicNavigationRetry {
                                site: expected_site,
                                identity: expected_identity,
                                nav_gen,
                                tabs_reset_gen: expected_tabs_reset_gen,
                                topic_id,
                                options: TopicNavigationOptions {
                                    explicit_post: explicit_target,
                                    preserve_scroll_post: opts.preserve_scroll_post,
                                    open_as_retained,
                                    force_refresh: opts.force_refresh,
                                    allow_detail_resume_fallback: opts.allow_detail_resume_fallback,
                                    allow_last_read_divider: opts.allow_last_read_divider,
                                    history_nav: pending_hnav,
                                },
                            });
                        }
                        view.present_topic_navigation_error(&err, cx);
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(crate) fn refresh_current_topic(&mut self, cx: &mut Context<Self>) {
        if let Some(tid) = self.selected_topic_id {
            let keep_retained = self.open_tabs.iter().any(|t| {
                t.kind == WorkspaceTabKind::Topic(tid) && (!t.is_preview || t.pinned)
            });
            let preserve_post = self
                .current_visible_post_number_for_refresh(tid)
                .filter(|&n| n > 1);
            self.topic_detail_cache.remove(&tid);
            self.open_topic_for_navigation_internal(
                tid,
                TopicNavigationOptions {
                    explicit_post: None,
                    preserve_scroll_post: preserve_post,
                    open_as_retained: keep_retained,
                    force_refresh: true,
                    allow_detail_resume_fallback: false,
                    allow_last_read_divider: false,
                    history_nav: None,
                },
                cx,
            );
        }
    }

    /// 向上补载当前展示窗口之前的前序楼层（每次最多 20 条）。
    pub(crate) fn load_earlier_posts(&mut self, cx: &mut Context<Self>) {
        if self.detail_loading || self.loading_earlier_posts {
            return;
        }
        let Some(detail) = self.detail.as_ref() else {
            return;
        };
        let topic_id = detail.data.id;
        let earlier_ids = detail.earlier_missing_post_ids(POSTS_LOAD_BATCH);
        if earlier_ids.is_empty() {
            return;
        }
        let anchor_post_no = detail.rendered_posts.first().map(|rp| rp.post.post_number);

        let expected_site = self.active_site;
        let expected_switch_gen = self.site_switch_gen;
        let expected_identity = self.current_identity_key();
        let committed_gen = self.committed_detail_gen;
        self.earlier_posts_req_gen = self.earlier_posts_req_gen.wrapping_add(1);
        let earlier_gen = self.earlier_posts_req_gen;
        self.loading_earlier_posts = true;
        self.clear_error_toast();

        let client = self.client.pinned_to_current_session();
        let tokio_rt = self.tokio_rt.clone();
        cx.notify();

        cx.spawn(async move |this, cx| {
            let res = spawn_tokio(&tokio_rt, async move {
                client.fetch_posts_by_ids(topic_id, &earlier_ids).await
            })
            .await
            .unwrap_or_else(|e| Err(DiscourseError::Network(e.to_string())));

            let _ = this.update(cx, |view, cx| {
                if view.active_site != expected_site
                    || view.site_switch_gen != expected_switch_gen
                    || view.account_switch_in_flight
                    || view.current_identity_key() != expected_identity
                    || view.committed_detail_gen != committed_gen
                    || view.earlier_posts_req_gen != earlier_gen
                    || view.detail.as_ref().is_none_or(|d| d.data.id != topic_id)
                {
                    return;
                }
                view.loading_earlier_posts = false;
                match res {
                    Ok(posts) => {
                        let loaded_count = posts.len();
                        let origin = view.site_origin();
                        if let Some(active) = view.detail.as_mut()
                            && active.data.id == topic_id
                        {
                            active.append_posts(posts, origin);
                            let snapshot = active.clone();
                            view.cache_topic_detail(&snapshot);
                            if let Some(anchor) = anchor_post_no
                                && view.pending_scroll_post.is_none()
                            {
                                view.pending_scroll_post = Some(anchor);
                                view.post_scroll_queued = false;
                            }
                        }
                        if loaded_count > 0 {
                            view.show_notice(format!("已向上加载前序 {loaded_count} 层"), cx);
                        }
                    }
                    Err(err) => {
                        view.handle_discourse_error(&err, cx);
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(crate) fn load_more_posts(&mut self, cx: &mut Context<Self>) {
        if self.detail_loading || self.loading_more_posts {
            return;
        }
        let Some(detail) = self.detail.as_ref() else {
            return;
        };
        let topic_id = detail.data.id;
        let next_ids = detail.next_missing_post_ids(POSTS_LOAD_BATCH);
        if next_ids.is_empty() {
            if detail.pending_realtime_tail_post_number.is_some() {
                self.sync_topic_stream_after_realtime_gap(topic_id, cx);
            }
            return;
        }

        let expected_site = self.active_site;
        let expected_switch_gen = self.site_switch_gen;
        let expected_identity = self.current_identity_key();
        let committed_gen = self.committed_detail_gen;
        self.more_posts_req_gen = self.more_posts_req_gen.wrapping_add(1);
        let more_gen = self.more_posts_req_gen;
        self.loading_more_posts = true;
        self.posts_load_more_failed = false;
        self.clear_error_toast();

        let client = self.client.pinned_to_current_session();
        let tokio_rt = self.tokio_rt.clone();
        cx.notify();

        cx.spawn(async move |this, cx| {
            let res = spawn_tokio(&tokio_rt, async move {
                client.fetch_posts_by_ids(topic_id, &next_ids).await
            })
            .await
            .unwrap_or_else(|e| Err(DiscourseError::Network(e.to_string())));

            let _ = this.update(cx, |view, cx| {
                if view.active_site != expected_site
                    || view.site_switch_gen != expected_switch_gen
                    || view.account_switch_in_flight
                    || view.current_identity_key() != expected_identity
                    || view.committed_detail_gen != committed_gen
                    || view.more_posts_req_gen != more_gen
                    || view.detail.as_ref().is_none_or(|d| d.data.id != topic_id)
                {
                    return;
                }
                view.loading_more_posts = false;
                match res {
                    Ok(posts) => {
                        let new_numbers: Vec<u32> =
                            posts.iter().map(|p| p.post_number).collect();
                        let origin = view.site_origin();
                        if let Some(active) = view.detail.as_mut()
                            && active.data.id == topic_id
                        {
                            active.append_posts(posts, origin);
                            let snapshot = active.clone();
                            view.cache_topic_detail(&snapshot);
                        }
                        if let Some((opened_tid, _, ref mut recorded)) = view.topic_opened_at
                            && opened_tid == topic_id
                        {
                            for num in new_numbers {
                                if !recorded.contains(&num) {
                                    recorded.push(num);
                                }
                            }
                        }
                    }
                    Err(err) => {
                        view.posts_load_more_failed = true;
                        view.handle_discourse_error(&err, cx);
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn dispatch_reading_timings_batches(
        &self,
        topic_id: u64,
        elapsed_ms: u64,
        unreported_posts: &[u32],
    ) {
        if self.account_switch_in_flight
            || !self.app_settings.auto_report_read_timings
            || self.current_user.is_none()
            || !self.client.has_auth_token()
            || unreported_posts.is_empty()
            || self.client.is_cf_or_rate_limited()
        {
            return;
        }
        let batches = chunk_reading_timings(unreported_posts, elapsed_ms);
        if batches.is_empty() {
            return;
        }
        let client = self.client.pinned_write_client_for_current_session();
        self.tokio_rt.spawn(async move {
            for (idx, timings) in batches.into_iter().enumerate() {
                if idx > 0 {
                    tokio::time::sleep(Duration::from_millis(120)).await;
                }
                match client.report_timings(topic_id, elapsed_ms, &timings).await {
                    Ok(()) => {}
                    Err(
                        err @ (DiscourseError::CfChallenge { .. }
                        | DiscourseError::RateLimited { .. }),
                    ) => {
                        debug!("阅读进度上报遇限流或挑战，提前终止剩余分批: {err}");
                        break;
                    }
                    Err(err) => {
                        debug!("静默上报阅读进度未成功（忽略）: {err}");
                    }
                }
            }
        });
    }

    fn collect_and_writeback_read_progress(
        &mut self,
        topic_id: u64,
        fallback_posts: &[u32],
    ) -> (Vec<u32>, bool) {
        let mut to_report = Vec::new();
        let mut max_read = fallback_posts.iter().copied().max().unwrap_or(0);
        let mut synced_detail_posts_count: Option<u32> = None;
        let mut synced_all_loaded = false;

        let cur_id = self.current_identity_key();
        if let Some(active) = self.detail.as_mut().filter(|d| d.data.id == topic_id)
            && self.detail_identity == Some(cur_id)
        {
            for rp in &active.rendered_posts {
                let no = rp.post.post_number;
                if active.reported_read_posts.insert(no) {
                    to_report.push(no);
                }
                max_read = max_read.max(no);
            }
            for &no in fallback_posts {
                if active.reported_read_posts.insert(no) {
                    to_report.push(no);
                }
            }
            if active.is_stream_fully_loaded() {
                synced_all_loaded = true;
                max_read = max_read
                    .max(active.data.highest_post_number)
                    .max(active.data.posts_count);
                if active.data.posts_count > 0 {
                    synced_detail_posts_count = Some(active.data.posts_count);
                }
            }
            if max_read > 0 {
                let next_lr = active.data.last_read_post_number.unwrap_or(0).max(max_read);
                active.data.last_read_post_number = Some(next_lr);
                max_read = max_read.max(next_lr);
            }
            let snapshot = active.clone();
            self.cache_topic_detail(&snapshot);
        } else if let Some(cached) = self
            .topic_detail_cache
            .get_mut(&topic_id)
            .filter(|c| c.owner_identity == Some(cur_id))
        {
            for rp in &cached.rendered_posts {
                let no = rp.post.post_number;
                if cached.reported_read_posts.insert(no) {
                    to_report.push(no);
                }
                max_read = max_read.max(no);
            }
            for &no in fallback_posts {
                if cached.reported_read_posts.insert(no) {
                    to_report.push(no);
                }
            }
            if cached.is_stream_fully_loaded() {
                synced_all_loaded = true;
                max_read = max_read
                    .max(cached.data.highest_post_number)
                    .max(cached.data.posts_count);
                if cached.data.posts_count > 0 {
                    synced_detail_posts_count = Some(cached.data.posts_count);
                }
            }
            if max_read > 0 {
                let next_lr = cached.data.last_read_post_number.unwrap_or(0).max(max_read);
                cached.data.last_read_post_number = Some(next_lr);
                max_read = max_read.max(next_lr);
            }
        }

        let mut list_meta_changed = false;
        if synced_all_loaded {
            for topic in &mut self.topics {
                if topic.id != topic_id {
                    continue;
                }
                if let Some(detail_cnt) = synced_detail_posts_count
                    && topic.posts_count > max_read
                    && detail_cnt <= max_read
                {
                    topic.posts_count = detail_cnt;
                    list_meta_changed = true;
                }
                max_read = max_read.max(topic.posts_count);
            }
        }

        let changed = apply_topic_read_progress(&mut self.topics, topic_id, max_read);
        (to_report, changed || list_meta_changed)
    }

    pub(crate) fn has_unsynced_loaded_read_progress(&self) -> bool {
        let Some(active) = self.detail.as_ref() else {
            return false;
        };
        if active.later_remaining_count() > 0 {
            return false;
        }
        let max_loaded = active
            .rendered_posts
            .iter()
            .map(|rp| rp.post.post_number)
            .max()
            .unwrap_or(0);
        if max_loaded == 0 {
            return false;
        }
        let tid = active.data.id;
        if self.pending_bottom_sync_topic == Some(tid) {
            return false;
        }
        if let Some((last_tid, last_at)) = self.last_bottom_sync_at
            && last_tid == tid
            && last_at.elapsed() < Duration::from_secs(2)
        {
            return false;
        }
        let target_read = max_loaded.max(active.data.highest_post_number);
        let has_unreported = active
            .rendered_posts
            .iter()
            .any(|rp| !active.reported_read_posts.contains(&rp.post.post_number));
        let list_needs_update = self.topics.iter().any(|t| {
            t.id == tid
                && (t.unseen
                    || t.unread_posts > 0
                    || t.new_posts > 0
                    || t.last_read_post_number.unwrap_or(0) < target_read.max(t.posts_count.max(1)))
        });
        has_unreported || list_needs_update
    }

    pub(crate) fn sync_loaded_bottom_read_progress(&mut self, cx: &mut Context<Self>) {
        if self.account_switch_in_flight {
            return;
        }
        let cur_id = self.current_identity_key();
        if self.detail_identity != Some(cur_id) {
            return;
        }
        let Some(active) = self.detail.as_ref() else {
            return;
        };
        let tid = active.data.id;
        let later_remaining = active.later_remaining_count();
        let Some((opened_tid, opened_at, _)) = &self.topic_opened_at else {
            return;
        };
        if *opened_tid != tid {
            return;
        }
        let expected_opened_at = *opened_at;
        let elapsed = expected_opened_at.elapsed();
        match evaluate_bottom_sync_step(
            tid,
            later_remaining,
            elapsed,
            self.last_bottom_sync_at,
            self.pending_bottom_sync_topic,
        ) {
            BottomSyncDecision::SkipCooldownOrPending => {}
            BottomSyncDecision::ScheduleTimer { wait_ms } => {
                self.pending_bottom_sync_topic = Some(tid);
                let (scope, _) = self.snapshot_ui_write_scope();
                cx.spawn(async move |this, cx| {
                    cx.background_executor()
                        .timer(Duration::from_millis(wait_ms))
                        .await;
                    let _ = this.update(cx, |view, cx| {
                        let same_session = view.ui_write_detail_matches(scope, tid)
                            && view.topic_opened_at.as_ref().is_some_and(
                                |(open_tid, open_at, _)| {
                                    *open_tid == tid && *open_at == expected_opened_at
                                },
                            );
                        if !same_session {
                            return;
                        }
                        if view.pending_bottom_sync_topic == Some(tid) {
                            view.pending_bottom_sync_topic = None;
                        }
                        if view.selected_topic_id == Some(tid)
                            && view.has_unsynced_loaded_read_progress()
                        {
                            view.sync_loaded_bottom_read_progress(cx);
                        }
                    });
                })
                .detach();
            }
            BottomSyncDecision::ExecuteSync { elapsed_ms } => {
                if self.pending_bottom_sync_topic == Some(tid) {
                    self.pending_bottom_sync_topic = None;
                }
                self.last_bottom_sync_at = Some((tid, Instant::now()));
                let (unreported, changed) = self.collect_and_writeback_read_progress(tid, &[]);
                self.dispatch_reading_timings_batches(tid, elapsed_ms, &unreported);
                if changed || !unreported.is_empty() {
                    cx.notify();
                }
            }
        }
    }

    fn flush_reading_timings(&mut self) {
        let Some((topic_id, opened_at, post_numbers)) = self.topic_opened_at.take() else {
            return;
        };
        if self.account_switch_in_flight {
            return;
        }
        let elapsed = opened_at.elapsed();
        if post_numbers.is_empty() || elapsed < Duration::from_secs(2) {
            return;
        }
        let (unreported, _changed) =
            self.collect_and_writeback_read_progress(topic_id, &post_numbers);
        let elapsed_ms = (elapsed.as_millis() as u64).clamp(1000, 300_000);
        self.dispatch_reading_timings_batches(topic_id, elapsed_ms, &unreported);
    }

    /// 发起系统默认浏览器 OAuth（User API Key + OTP）一键授权登录。
    pub(crate) fn start_browser_oauth(&mut self, cx: &mut Context<Self>) {
        if self.account_switch_in_flight {
            self.show_notice("正在切换账号，请稍候完成后再使用浏览器授权", cx);
            return;
        }
        // 若已在等待中且已有待完成会话，允许一键重开当前授权页
        if self.oauth_waiting
            && let Some(existing) = &self.pending_oauth_session
        {
            let auth_url = existing.authorize_url().to_string();
            let tokio_rt = self.tokio_rt.clone();
            self.show_persistent_notice("正在拉起系统默认浏览器授权页面...", cx);
            cx.spawn(async move |this, cx| {
                let res = spawn_blocking_io(&tokio_rt, move || open_external_url(&auth_url)).await;
                let _ = this.update(cx, |view, cx| match res {
                    Ok(Ok(())) => view.show_persistent_notice("已重新拉起系统浏览器授权页面", cx),
                    Ok(Err(err)) | Err(err) => {
                        view.show_error(format!("重新拉起系统浏览器失败: {err:#}"), false, cx);
                    }
                });
            })
            .detach();
            return;
        }

        self.oauth_waiting = true;
        self.clear_error_toast();
        self.show_persistent_notice("正在生成授权密钥并注册 discourse:// 回调协议...", cx);

        let site = self.active_site;
        let switch_gen = self.site_switch_gen;
        let tokio_rt = self.tokio_rt.clone();

        cx.spawn(async move |this, cx| {
            let prep_res = spawn_blocking_io(&tokio_rt, move || {
                let exe_path = std::env::current_exe().context("获取当前可执行文件路径失败")?;
                register_hkcu_protocol(&exe_path)?;
                BrowserOAuthSession::begin(site.base_url())
            })
            .await;

            match prep_res {
                Ok(Ok(session)) => {
                    let url = session.authorize_url().to_string();
                    let url_for_shell = url.clone();
                    let open_res =
                        spawn_blocking_io(&tokio_rt, move || open_external_url(&url_for_shell))
                            .await;
                    let _ = this.update(cx, |view, cx| {
                        if view.site_switch_gen != switch_gen
                            || view.active_site != site
                            || view.account_switch_in_flight
                        {
                            return;
                        }
                        match open_res {
                            Ok(Ok(())) => {
                                view.pending_oauth_session = Some(session);
                                view.show_persistent_notice(
                                    "已拉起系统默认浏览器，请在网页点击「授权」完成登录",
                                    cx,
                                );
                            }
                            Ok(Err(err)) | Err(err) => {
                                view.oauth_waiting = false;
                                view.show_error(format!("打开系统浏览器失败: {err:#}"), false, cx);
                            }
                        }
                    });
                }
                Ok(Err(err)) | Err(err) => {
                    let _ = this.update(cx, |view, cx| {
                        if view.site_switch_gen != switch_gen
                            || view.active_site != site
                            || view.account_switch_in_flight
                        {
                            return;
                        }
                        view.oauth_waiting = false;
                        view.show_error(format!("准备浏览器授权失败: {err:#}"), false, cx);
                    });
                }
            }
        })
        .detach();
    }

    pub(crate) fn cancel_browser_oauth(&mut self, cx: &mut Context<Self>) {
        self.oauth_waiting = false;
        self.pending_oauth_session = None;
        self.show_notice("已取消等待系统浏览器 OAuth 回调", cx);
    }

    fn handle_browser_oauth_callback(&mut self, raw_uri: String, cx: &mut Context<Self>) {
        if self.account_switch_in_flight {
            return;
        }
        let Some(session) = self.pending_oauth_session.take() else {
            debug!("收到浏览器深链回调，但当前无等待中的 OAuth 会话，已忽略");
            return;
        };

        self.oauth_waiting = false;
        match session.parse_callback(&raw_uri) {
            Ok(payload) => {
                self.pending_oauth_api_key = Some(payload.api_key);
                let Some(otp) = payload.one_time_password else {
                    self.show_error(
                        "授权回调成功但未携带一次性登录口令（oneTimePassword），请改用 WebView2 登录",
                        false,
                        cx,
                    );
                    return;
                };
                self.pending_oauth_otp = Some(otp.clone());
                self.redeem_oauth_otp(otp, cx);
            }
            Err(err) => {
                self.show_error(format!("浏览器授权回调校验失败: {err:#}"), false, cx);
            }
        }
    }

    pub(crate) fn retry_pending_oauth_otp(&mut self, cx: &mut Context<Self>) {
        if let Some(otp) = self.pending_oauth_otp.clone() {
            self.redeem_oauth_otp(otp, cx);
        }
    }

    fn redeem_oauth_otp(&mut self, otp: String, cx: &mut Context<Self>) {
        if self.account_switch_in_flight {
            self.show_notice("正在切换账号，请稍候完成后再兑换登录口令", cx);
            return;
        }
        self.clear_error_toast();
        let site = self.active_site;
        let switch_gen = self.site_switch_gen;
        let op_gen = self.preempt_active_auth_operations();
        self.show_persistent_notice(
            format!(
                "正在使用授权口令兑换 {} 登录会话...",
                site.display_name()
            ),
            cx,
        );

        let initial_session = self.client.export_session(&None);
        let proxy_opt = self.app_settings.active_proxy_url().map(str::to_string);
        let rate_cfg = self.client.rate_limit_config();
        let tokio_rt = self.tokio_rt.clone();
        let api_key_to_revoke = self.pending_oauth_api_key.clone();

        cx.spawn(async move |this, cx| {
            let oauth_res: Result<
                (Result<Option<CurrentUser>, DiscourseError>, PersistedSession),
                DiscourseError,
            > = spawn_tokio(&tokio_rt, async move {
                let staging = DiscourseClient::new(site.base_url())
                    .map_err(|e| DiscourseError::Network(e.to_string()))?;
                if proxy_opt.is_some() {
                    let _ = staging.set_proxy(proxy_opt.as_deref());
                }
                staging.set_rate_limit(rate_cfg);
                staging.apply_session(&initial_session);
                staging.redeem_otp(&otp).await?;
                let user_res = staging.fetch_current_user().await;
                if let Some(key) = api_key_to_revoke
                    && let Err(err) = staging.revoke_user_api_key(&key).await
                {
                    warn!("用完即焚吊销临时 API Key 失败（忽略）: {err}");
                }
                let verified_user = user_res.as_ref().ok().and_then(|u| u.clone());
                let staged_session = staging.export_session(&verified_user);
                Ok((user_res, staged_session))
            })
            .await
            .unwrap_or_else(|e| Err(DiscourseError::Network(e.to_string())));

            match oauth_res {
                Ok((Ok(Some(user)), staged_session)) => {
                    let _ = this.update(cx, |view, cx| {
                        if view.site_switch_gen != switch_gen
                            || view.active_site != site
                            || view.auth_op_gen != op_gen
                            || view.account_switch_in_flight
                        {
                            return;
                        }
                        let prev_uid = view.current_user.as_ref().map(|u| u.id);
                        let same_logged_in_user = prev_uid == Some(user.id);
                        view.pending_oauth_otp = None;
                        view.pending_oauth_api_key = None;
                        view.cf_challenge_url = None;
                        view.cf_verify_phase = CfVerifyPhase::Idle;
                        view.startup_credentials_loaded = true;

                        view.client.apply_session(&staged_session);
                        let auth_ver = view.client.auth_cookie_version();
                        view.enqueue_serialized_primary_session_save(
                            site,
                            op_gen,
                            auth_ver,
                            staged_session,
                            false,
                            cx,
                        );

                        info!("系统浏览器 OAuth 登录成功: @{}", user.username);
                        if !same_logged_in_user {
                            view.reset_composer_and_uncertain_for_auth_handoff();
                        } else {
                            view.refresh_same_user_pinned_write_clients();
                        }
                        view.auth_verify_in_flight = false;
                        view.deeplink_recheck_attempts = 0;
                        view.commit_session_identity_change(Some(user.clone()), !same_logged_in_user);
                        view.sync_self_profile_tab_after_auth(cx);
                        view.local_state.active_account = Some(user.username.clone());
                        view.persist_current_account_slot();
                        view.refresh_all(cx);
                        view.drain_pending_deeplink_commands_for_site(site, cx);
                        if let Some(retry) = view.pending_cf_retry_topic.as_ref() {
                            if view.should_resume_pending_cf_retry(retry) {
                                if let Some(retry) = view.pending_cf_retry_topic.take() {
                                    view.open_topic_for_navigation_internal(
                                        retry.topic_id,
                                        retry.options,
                                        cx,
                                    );
                                }
                            } else if retry.site != view.active_site
                                || retry.identity != view.current_identity_key()
                                || retry.nav_gen != view.nav_req_gen
                                || retry.tabs_reset_gen != view.tabs_reset_gen
                            {
                                view.pending_cf_retry_topic = None;
                            }
                        }
                        view.schedule_post_auth_secondary_fetches(true, cx);
                        view.show_notice(
                            format!(
                                "已通过系统浏览器 OAuth 登录 @{} 并加密保存会话",
                                user.username
                            ),
                            cx,
                        );
                        view.clear_error_toast();
                        cx.notify();
                    });
                }
                Ok((Ok(None), _)) => {
                    let _ = this.update(cx, |view, cx| {
                        if view.site_switch_gen != switch_gen
                            || view.active_site != site
                            || view.auth_op_gen != op_gen
                            || view.account_switch_in_flight
                        {
                            return;
                        }
                        view.pending_oauth_otp = None;
                        view.pending_oauth_api_key = None;
                        view.clear_loading_toast();
                        let _ = view.resume_interrupted_auth_verification_after_candidate_failure(
                            site, None, cx,
                        );
                        view.show_error(
                            "授权口令兑换后未获取到有效用户会话，已保留原有登录状态，请重新授权",
                            false,
                            cx,
                        );
                        cx.notify();
                    });
                }
                Ok((Err(DiscourseError::CfChallenge { url, status }), _)) => {
                    let _ = this.update(cx, |view, cx| {
                        if view.site_switch_gen != switch_gen
                            || view.active_site != site
                            || view.auth_op_gen != op_gen
                            || view.account_switch_in_flight
                        {
                            return;
                        }
                        view.pending_oauth_otp = None;
                        view.pending_oauth_api_key = None;
                        view.cf_verify_phase = CfVerifyPhase::ManualRequired;
                        view.cf_challenge_url = Some(url);
                        view.clear_loading_toast();
                        view.show_error(
                            format!(
                                "授权口令已兑换，但校验用户信息时触发 Cloudflare 验证（HTTP {status}），未覆盖现有会话，请过盾后重新登录"
                            ),
                            true,
                            cx,
                        );
                        cx.notify();
                    });
                }
                Ok((Err(err), _)) => {
                    let msg = format!("{err}");
                    let _ = this.update(cx, |view, cx| {
                        if view.site_switch_gen != switch_gen
                            || view.active_site != site
                            || view.auth_op_gen != op_gen
                            || view.account_switch_in_flight
                        {
                            return;
                        }
                        view.pending_oauth_otp = None;
                        view.pending_oauth_api_key = None;
                        view.clear_loading_toast();
                        let _ = view.resume_interrupted_auth_verification_after_candidate_failure(
                            site, None, cx,
                        );
                        view.show_error(
                            format!("授权后校验登录用户失败，已保留原有会话: {msg}"),
                            false,
                            cx,
                        );
                        cx.notify();
                    });
                }
                Err(DiscourseError::CfChallenge { url, status }) => {
                    let _ = this.update(cx, |view, cx| {
                        if view.site_switch_gen != switch_gen
                            || view.active_site != site
                            || view.auth_op_gen != op_gen
                            || view.account_switch_in_flight
                        {
                            return;
                        }
                        view.cf_verify_phase = CfVerifyPhase::ManualRequired;
                        view.cf_challenge_url = Some(url);
                        view.clear_loading_toast();
                        view.show_error(
                            format!(
                                "兑换授权口令遇到 Cloudflare 验证（HTTP {status}），请先过 CF 盾，通过后将自动继续登录"
                            ),
                            true,
                            cx,
                        );
                    });
                }
                Err(err) => {
                    let msg = format!("{err}");
                    let clear_otp = matches!(err, DiscourseError::Unauthorized | DiscourseError::Parse(_));
                    let _ = this.update(cx, |view, cx| {
                        if view.site_switch_gen != switch_gen
                            || view.active_site != site
                            || view.auth_op_gen != op_gen
                            || view.account_switch_in_flight
                        {
                            return;
                        }
                        if clear_otp {
                            view.pending_oauth_otp = None;
                            view.pending_oauth_api_key = None;
                        }
                        view.clear_loading_toast();
                        let _ = view.resume_interrupted_auth_verification_after_candidate_failure(
                            site, None, cx,
                        );
                        view.show_error(format!("授权口令兑换失败: {msg}"), false, cx);
                    });
                }
            }
        })
        .detach();
    }

    fn spawn_cf_anim_loop(&self, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor()
                    .timer(Duration::from_millis(120))
                    .await;
                let keep_running = this
                    .update(cx, |view, cx| {
                        if matches!(view.cf_verify_phase, CfVerifyPhase::AutoVerifying) {
                            view.cf_anim_phase = view.cf_anim_phase.wrapping_add(1);
                            cx.notify();
                            true
                        } else {
                            false
                        }
                    })
                    .unwrap_or(false);
                if !keep_running {
                    break;
                }
            }
        })
        .detach();
    }

    fn webview_cooldown_remaining(&self) -> Duration {
        const COOLDOWN: Duration = Duration::from_millis(600);
        match self.webview_last_closed_at {
            Some(closed_at) => COOLDOWN.saturating_sub(closed_at.elapsed()),
            None => Duration::ZERO,
        }
    }

    /// 左侧盾牌按钮统一响应入口：若正在后台自动过盾则中断并转为手动可见窗口，否则直接弹出过盾窗。
    pub(crate) fn trigger_cf_shield_click(&mut self, cx: &mut Context<Self>) {
        self.close_floating_overlays_only();
        let target = resolve_manual_cf_target_url(
            self.site_origin(),
            self.active_site.cf_verification_path(),
            self.cf_challenge_url.as_deref(),
        );
        if matches!(self.cf_verify_phase, CfVerifyPhase::AutoVerifying) {
            if let Some(flag) = &self.cf_cancel_flag {
                flag.store(true, Ordering::Relaxed);
            }
            self.pending_manual_cf_after_cancel = Some(target);
            self.show_persistent_notice("正在取消自动过盾并切换到手动验证窗口...", cx);
            cx.notify();
            return;
        }
        self.cf_auto_last_failed_at = None;
        self.cf_auto_last_attempt_at = None;
        self.cf_auto_recent_attempts.clear();
        self.cf_auto_circuit_until = None;
        self.start_webview_auth(AuthMode::CfChallenge { target_url: target }, cx);
    }

    /// 自动启动隐藏离屏 WebView2 静默过盾（失败后记录冷却期并提示用户手动过盾）。
    pub(crate) fn start_silent_cf_verify(&mut self, target_url: String, cx: &mut Context<Self>) {
        if self.account_switch_in_flight
            || self.auth_in_flight
            || matches!(self.cf_verify_phase, CfVerifyPhase::AutoVerifying)
        {
            return;
        }
        let now = Instant::now();
        while let Some(&front) = self.cf_auto_recent_attempts.front() {
            if now.saturating_duration_since(front) >= CF_AUTO_CIRCUIT_WINDOW {
                self.cf_auto_recent_attempts.pop_front();
            } else {
                break;
            }
        }
        self.cf_auto_recent_attempts.push_back(now);

        let site = self.active_site;
        let switch_gen = self.site_switch_gen;
        let op_gen = self.preempt_active_auth_operations();
        let silent_gen = self.cf_silent_op_gen;
        let cancel = Arc::new(AtomicBool::new(false));
        let delay = self.webview_cooldown_remaining();
        let mode = AuthMode::CfChallengeSilent {
            target_url: target_url.clone(),
            timeout_secs: 12,
        };
        let prev_user_id = self.current_user.as_ref().map(|u| u.id);
        let had_user = self.current_user.is_some();
        let cached_user = self.current_user.clone();
        let base_session = self.client.export_session(&None);
        let initial_cookies = self.client.export_cookies_for_webview();

        self.cf_verify_phase = CfVerifyPhase::AutoVerifying;
        self.client.set_cf_verifying(true);
        self.cf_challenge_url = None;
        self.cf_cancel_flag = Some(cancel.clone());
        self.cf_anim_phase = 0;
        self.clear_error_toast();
        self.show_persistent_notice("检测到 Cloudflare 安全校验，正在后台自动静默过盾...", cx);
        self.spawn_cf_anim_loop(cx);
        cx.notify();

        let tokio_rt = self.tokio_rt.clone();
        let proxy_url = self.app_settings.active_proxy_url().map(str::to_string);
        let rate_cfg = self.client.rate_limit_config();
        cx.spawn(async move |this, cx| {
            let auth_res = spawn_webview_thread_cancellable(
                site,
                mode.clone(),
                proxy_url.clone(),
                initial_cookies,
                cancel,
                delay,
            )
            .await;
            match auth_res {
                Ok(result) => {
                    let applied = Self::sync_webview_result_to_session(
                        site,
                        &base_session,
                        proxy_url.as_deref(),
                        rate_cfg,
                        &tokio_rt,
                        &mode,
                        result,
                        cached_user,
                    )
                    .await;
                    let _ = this.update(cx, |view, cx| {
                        let finished_at = Instant::now();
                        view.webview_last_closed_at = Some(finished_at);
                        if view.site_switch_gen != switch_gen
                            || view.active_site != site
                            || view.cf_silent_op_gen != silent_gen
                            || view.auth_op_gen != op_gen
                            || view.account_switch_in_flight
                        {
                            return;
                        }
                        view.cf_auto_last_attempt_at = Some(finished_at);
                        view.cf_cancel_flag = None;
                        view.client.set_cf_verifying(false);
                        let manual_after = view.pending_manual_cf_after_cancel.take();

                        if !applied.cf_clearance_refreshed {
                            warn!("后台静默过盾未检测到新的 cf_clearance，降级为手动验证提示");
                            view.cf_verify_phase = CfVerifyPhase::ManualRequired;
                            view.cf_auto_last_failed_at = Some(finished_at);
                            view.cf_challenge_url = Some(target_url);
                            view.clear_loading_toast();
                            view.show_error(
                                "后台未获取到新的过盾凭据，请稍候或点击盾牌手动验证",
                                true,
                                cx,
                            );
                            cx.notify();
                            return;
                        }

                        view.cf_verify_phase = CfVerifyPhase::Idle;
                        view.cf_challenge_url = None;

                        view.apply_webview_auth_success(
                            site,
                            op_gen,
                            &mode,
                            prev_user_id,
                            had_user,
                            true,
                            applied.staged_session,
                            applied.verified_user,
                            applied.auth_cookie_ver,
                            true,
                            cx,
                        );
                        if manual_after.is_some() {
                            view.pending_cf_retry_topics = false;
                            view.pending_cf_retry_topic = None;
                        }
                    });
                }
                Err(err) => {
                    let cancelled = is_cf_silent_cancelled_err(&err);
                    let _ = this.update(cx, |view, cx| {
                        let finished_at = Instant::now();
                        view.webview_last_closed_at = Some(finished_at);
                        if view.site_switch_gen != switch_gen
                            || view.active_site != site
                            || view.cf_silent_op_gen != silent_gen
                            || view.auth_op_gen != op_gen
                            || view.account_switch_in_flight
                        {
                            return;
                        }
                        view.cf_auto_last_attempt_at = Some(finished_at);
                        view.cf_cancel_flag = None;
                        view.client.set_cf_verifying(false);
                        let pending_manual = view.pending_manual_cf_after_cancel.take();
                        if cancelled && let Some(url) = pending_manual {
                            view.cf_auto_last_failed_at = None;
                            view.cf_auto_last_attempt_at = None;
                            view.cf_auto_recent_attempts.clear();
                            view.cf_auto_circuit_until = None;
                            view.cf_verify_phase = CfVerifyPhase::ManualRequired;
                            view.start_webview_auth(
                                AuthMode::CfChallenge { target_url: url },
                                cx,
                            );
                            return;
                        }

                        warn!(error = %err, "后台静默自动过盾未通过");
                        view.cf_verify_phase = CfVerifyPhase::ManualRequired;
                        view.cf_auto_last_failed_at = Some(finished_at);
                        view.cf_challenge_url = Some(target_url);
                        view.clear_loading_toast();
                        view.show_error(
                            "自动过盾未通过（可能需要人机点击验证），请点击右侧按钮手动过盾",
                            true,
                            cx,
                        );
                        cx.notify();
                    });
                }
            }
        })
        .detach();
    }

    #[allow(clippy::too_many_arguments)]
    async fn sync_webview_result_to_session(
        site: ForumSite,
        base_session: &PersistedSession,
        proxy_url: Option<&str>,
        rate_cfg: RateLimitConfig,
        tokio_rt: &Arc<Runtime>,
        mode: &AuthMode,
        result: AuthResult,
        known_user: Option<CurrentUser>,
    ) -> SyncedWebviewSession {
        let cf_clearance_refreshed = result.cf_clearance_refreshed;
        let prev_t_cookie = base_session
            .cookies
            .iter()
            .find(|c| c.name == "_t")
            .map(|c| c.value.clone());
        let final_cookies = match mode {
            AuthMode::Login => result.cookies,
            AuthMode::CfChallenge { .. } | AuthMode::CfChallengeSilent { .. } => {
                merge_cookies_by_name(base_session.cookies.clone(), result.cookies)
            }
            AuthMode::WebBrowser { .. } | AuthMode::HtmlViewer { .. } => {
                base_session.cookies.clone()
            }
        };
        let next_t_cookie = final_cookies
            .iter()
            .find(|c| c.name == "_t")
            .map(|c| c.value.clone());
        let same_t_cookie = prev_t_cookie.is_some() && prev_t_cookie == next_t_cookie;

        let final_ua = if result.user_agent.trim().is_empty() {
            base_session.user_agent.clone()
        } else {
            result.user_agent
        };
        let had_nonempty_csrf = base_session
            .csrf_token
            .as_deref()
            .is_some_and(|s| !s.trim().is_empty());

        let final_accept_language = result
            .accept_language
            .filter(|s| !s.trim().is_empty())
            .or_else(|| base_session.accept_language.clone());
        let temp_session = PersistedSession {
            site_origin: site.base_url().to_string(),
            username: if same_t_cookie {
                base_session.username.clone()
            } else {
                None
            },
            user_agent: final_ua,
            csrf_token: base_session.csrf_token.clone(),
            accept_language: final_accept_language,
            cookies: final_cookies,
        };

        let staging = match DiscourseClient::new(site.base_url()) {
            Ok(c) => c,
            Err(err) => {
                warn!("初始化 WebView2 暂存核验客户端失败: {err}");
                return SyncedWebviewSession {
                    staged_session: temp_session,
                    verified_user: if mode.is_cf_challenge() && same_t_cookie {
                        known_user
                    } else {
                        None
                    },
                    cf_clearance_refreshed,
                    auth_cookie_ver: 0,
                };
            }
        };
        if proxy_url.is_some() {
            let _ = staging.set_proxy(proxy_url);
        }
        staging.set_rate_limit(rate_cfg);
        staging.apply_session(&temp_session);

        // 过盾成功后若同一 `_t` Cookie 未变更、已有用户与 CSRF，跳过多余探测避免瞬间再触盾
        let skip_probe =
            mode.is_cf_challenge() && same_t_cookie && known_user.is_some() && had_nonempty_csrf;
        let verified_user = if skip_probe {
            known_user
        } else {
            let verify_client = staging.clone();
            let (user_res, csrf_res) = spawn_tokio(tokio_rt, async move {
                let user = verify_client.fetch_current_user().await;
                let csrf = if verify_client.has_auth_token() {
                    Some(verify_client.refresh_csrf_token().await)
                } else {
                    None
                };
                (user, csrf)
            })
            .await
            .unwrap_or_else(|e| (Err(DiscourseError::Network(e.to_string())), None));

            if let Some(Err(err)) = csrf_res {
                debug!("刷新 CSRF Token 未成功: {err}");
            }
            match user_res {
                Ok(u) => u,
                Err(err) => {
                    warn!("WebView2 采集后校验用户失败: {err}");
                    // 严禁把旧账号资料作为新 Cookie / Login 会话的核验证据
                    if mode.is_cf_challenge() && same_t_cookie {
                        known_user
                    } else {
                        None
                    }
                }
            }
        };

        let auth_cookie_ver = staging.auth_cookie_version();
        let staged_session = staging.export_session(&verified_user);

        SyncedWebviewSession {
            staged_session,
            verified_user,
            cf_clearance_refreshed,
            auth_cookie_ver,
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn apply_webview_auth_success(
        &mut self,
        site: ForumSite,
        op_gen: u64,
        mode: &AuthMode,
        prev_user_id: Option<u64>,
        had_user: bool,
        had_cf_block: bool,
        staged_session: PersistedSession,
        verified_user: Option<CurrentUser>,
        _staged_auth_cookie_ver: u64,
        is_silent_cf: bool,
        cx: &mut Context<Self>,
    ) {
        if self.active_site != site || self.auth_op_gen != op_gen || self.account_switch_in_flight {
            return;
        }
        let is_cf_mode = mode.is_cf_challenge();
        let cur_t_val = self
            .client
            .export_session(&None)
            .cookies
            .into_iter()
            .find(|c| c.name == "_t")
            .map(|c| c.value);
        let staged_t_val = staged_session
            .cookies
            .iter()
            .find(|c| c.name == "_t")
            .map(|c| c.value.clone());
        if (!is_cf_mode && verified_user.is_none())
            || (is_cf_mode && verified_user.is_none() && cur_t_val != staged_t_val)
        {
            self.cf_challenge_url = None;
            self.cf_verify_phase = CfVerifyPhase::Idle;
            self.clear_loading_toast();
            if is_cf_mode {
                self.show_error(
                    "安全验证后登录 Cookie 发生变化但未能确认身份，已保留原有会话，请手动重新登录",
                    false,
                    cx,
                );
            } else {
                let _ = self.resume_interrupted_auth_verification_after_candidate_failure(
                    site, None, cx,
                );
                self.show_notice("未检测到有效已登录账号，已保留原有登录状态", cx);
            }
            cx.notify();
            return;
        }

        self.cf_challenge_url = None;
        self.cf_verify_phase = CfVerifyPhase::Idle;

        self.client.apply_session(&staged_session);
        let auth_cookie_ver = self.client.auth_cookie_version();
        self.enqueue_serialized_primary_session_save(
            site,
            op_gen,
            auth_cookie_ver,
            staged_session,
            false,
            cx,
        );

        if is_cf_mode && verified_user.is_none() && self.pending_oauth_otp.is_some() {
            self.clear_error_toast();
            self.show_persistent_notice(
                "已完成 Cloudflare 验证，正在自动续兑浏览器 OAuth 口令...",
                cx,
            );
            self.retry_pending_oauth_otp(cx);
            return;
        }

        let list_was_empty = self.topics.is_empty();
        let next_user_id = verified_user.as_ref().map(|u| u.id);
        let user_changed = next_user_id != prev_user_id && next_user_id.is_some();
        let same_logged_in_user = prev_user_id.is_some_and(|p| next_user_id == Some(p));
        if verified_user.is_some() {
            self.startup_credentials_loaded = true;
            if !same_logged_in_user {
                self.reset_composer_and_uncertain_for_auth_handoff();
            } else {
                self.refresh_same_user_pinned_write_clients();
            }
        }
        let retry_topics = std::mem::take(&mut self.pending_cf_retry_topics);
        let retry_topic = self.pending_cf_retry_topic.take();
        // 过盾模式下严禁自动刷新帖子列表，防止连续发请求再度触发盾
        let should_refresh_list =
            !is_cf_mode && (user_changed || had_cf_block || retry_topics || list_was_empty);

        if let Some(ref user) = verified_user {
            info!("WebView2 会话生效，当前用户: @{}", user.username);
            self.commit_session_identity_change(
                Some(user.clone()),
                !same_logged_in_user,
            );
            self.local_state.active_account = Some(user.username.clone());
            self.sync_self_profile_tab_after_auth(cx);
            self.persist_current_account_slot();
            self.pending_oauth_otp = None;
            self.pending_oauth_api_key = None;
        } else if is_cf_mode && !had_user {
            self.commit_session_identity_change(None, false);
            self.sync_self_profile_tab_after_auth(cx);
        }

        if had_cf_block || verified_user.is_some() {
            self.message_bus.resume_after_cf();
        }

        if self.auth_verify_in_flight {
            if verified_user.is_some() {
                self.auth_verify_in_flight = false;
                self.deeplink_recheck_attempts = 0;
                self.drain_pending_deeplink_commands_for_site(self.active_site, cx);
            } else if self.bootstrap_in_flight || !self.startup_credentials_loaded {
                if !self.bootstrap_in_flight {
                    self.bootstrap(cx);
                }
            } else if !self.client.has_auth_token() {
                self.auth_verify_in_flight = false;
                self.deeplink_recheck_attempts = 0;
                self.drain_pending_deeplink_commands_for_site(self.active_site, cx);
            } else if !self.pending_deeplink_commands.is_empty() {
                self.verify_pending_deeplink_session(
                    self.active_site,
                    self.auth_session_verify_gen,
                    cx,
                );
            }
        }

        if should_refresh_list {
            self.refresh_all(cx);
        }
        let mut continued_retry_topic = false;
        if let Some(retry) = retry_topic {
            if self.should_resume_pending_cf_retry(&retry) {
                continued_retry_topic = true;
                self.open_topic_for_navigation_internal(retry.topic_id, retry.options, cx);
            } else if retry.site == self.active_site
                && retry.identity == self.current_identity_key()
                && retry.nav_gen == self.nav_req_gen
                && retry.tabs_reset_gen == self.tabs_reset_gen
            {
                // 仅被通知面板/待处理深链暂缓时保留有效 CF 重试，待当前拦截解除或同身份恢复后不丢失
                self.pending_cf_retry_topic = Some(retry);
            }
        }
        if !is_cf_mode {
            let need_topic_refresh = !continued_retry_topic
                && !should_refresh_list
                && (user_changed || had_cf_block);
            if verified_user.is_some() || need_topic_refresh {
                self.schedule_post_auth_secondary_fetches(need_topic_refresh, cx);
            }
        }

        if is_silent_cf {
            self.show_notice("已自动通过 Cloudflare 安全校验，可继续操作或手动刷新", cx);
        } else if is_cf_mode {
            self.show_notice(
                if continued_retry_topic {
                    "已完成 Cloudflare 安全验证，正在继续先前待处理的话题刷新..."
                } else {
                    "已完成 Cloudflare 安全验证（保持当前列表未自动刷新，避免再次触盾）"
                },
                cx,
            );
        } else if let Some(ref user) = verified_user {
            let notice = if !should_refresh_list {
                "WebView2 已关闭，站点 Cookie 已同步（保持当前页面未刷新）".to_string()
            } else {
                format!(
                    "已成功登录 @{} 并加密保存会话到 Windows 凭据管理器（WebView2 已销毁）",
                    user.username
                )
            };
            self.show_notice(notice, cx);
        } else if self.client.has_auth_token() {
            self.show_notice(
                "WebView2 已关闭，正在后台确认最新账户会话状态...",
                cx,
            );
        } else {
            self.show_notice(
                "WebView2 已关闭，站点 Cookie 已同步（当前为未登录浏览状态）",
                cx,
            );
        }
        self.clear_error_toast();
        cx.notify();
    }

    /// 打开独立 Win32 + WebView2 弹窗完成登录或过 Cloudflare 盾。
    pub(crate) fn start_webview_auth(&mut self, mode: AuthMode, cx: &mut Context<Self>) {
        if self.account_switch_in_flight {
            self.show_notice("正在切换账号，请稍候完成后再启动窗口验证", cx);
            return;
        }
        if self.auth_in_flight {
            self.show_notice("已有 WebView2 窗口打开中，请先完成当前操作", cx);
            return;
        }
        if matches!(self.cf_verify_phase, CfVerifyPhase::AutoVerifying) {
            if let Some(flag) = &self.cf_cancel_flag {
                flag.store(true, Ordering::Relaxed);
            }
            if let AuthMode::CfChallenge { target_url } = mode {
                self.pending_manual_cf_after_cancel = Some(target_url);
                self.show_persistent_notice("正在取消自动过盾并切换到手动验证窗口...", cx);
                cx.notify();
                return;
            }
        }

        let prev_user_id = self.current_user.as_ref().map(|u| u.id);
        let had_cf_block =
            self.cf_challenge_url.is_some() || !matches!(self.cf_verify_phase, CfVerifyPhase::Idle);
        let delay = self.webview_cooldown_remaining();

        let site = self.active_site;
        let switch_gen = self.site_switch_gen;
        let is_auth_or_cf = !matches!(
            mode,
            AuthMode::WebBrowser { .. } | AuthMode::HtmlViewer { .. }
        );
        let op_gen = if is_auth_or_cf {
            let auth_op = self.preempt_active_auth_operations();
            if matches!(mode, AuthMode::Login) {
                self.cf_verify_phase = CfVerifyPhase::Idle;
                self.pending_manual_cf_after_cancel = None;
            }
            auth_op
        } else {
            self.webview_op_gen = self.webview_op_gen.wrapping_add(1).max(1);
            self.auth_op_gen
        };
        let wv_gen = self.webview_op_gen;

        self.auth_in_flight = true;
        if mode.is_cf_challenge() {
            self.client.set_cf_verifying(true);
        }
        self.clear_error_toast();
        self.show_persistent_notice(
            match &mode {
                AuthMode::Login => "已打开 WebView2 登录窗口，请在弹出的窗口中完成登录...",
                AuthMode::CfChallenge { .. } => {
                    "已打开 WebView2 安全验证窗口，请在完成 Cloudflare 验证后等待自动完成..."
                }
                AuthMode::CfChallengeSilent { .. } => {
                    "正在后台自动执行 Cloudflare 安全验证..."
                }
                AuthMode::WebBrowser { .. } => "已打开内置 WebView2 浏览器窗口",
                AuthMode::HtmlViewer { .. } => "已打开内置 WebView2 交互视图窗口",
            },
            cx,
        );
        let base_session = self.client.export_session(&None);
        let initial_cookies = if matches!(mode, AuthMode::Login) {
            Vec::new()
        } else {
            self.client.export_cookies_for_webview()
        };
        let tokio_rt = self.tokio_rt.clone();
        let had_user = self.current_user.is_some();
        let cached_user = self.current_user.clone();
        let cancel = Arc::new(AtomicBool::new(false));
        let proxy_url = self.app_settings.active_proxy_url().map(str::to_string);
        let rate_cfg = self.client.rate_limit_config();

        cx.spawn(async move |this, cx| {
            let auth_res = spawn_webview_thread_cancellable(
                site,
                mode.clone(),
                proxy_url.clone(),
                initial_cookies,
                cancel,
                delay,
            )
            .await;

            match auth_res {
                Ok(result) => {
                    if !is_auth_or_cf {
                        let _ = this.update(cx, |view, cx| {
                            view.webview_last_closed_at = Some(Instant::now());
                            if view.site_switch_gen != switch_gen
                                || view.active_site != site
                                || view.webview_op_gen != wv_gen
                            {
                                return;
                            }
                            view.auth_in_flight = false;
                            view.client.set_cf_verifying(false);
                            view.clear_loading_toast();
                            cx.notify();
                        });
                        return;
                    }

                    let applied = Self::sync_webview_result_to_session(
                        site,
                        &base_session,
                        proxy_url.as_deref(),
                        rate_cfg,
                        &tokio_rt,
                        &mode,
                        result,
                        cached_user,
                    )
                    .await;

                    let _ = this.update(cx, |view, cx| {
                        view.webview_last_closed_at = Some(Instant::now());
                        if view.site_switch_gen != switch_gen
                            || view.active_site != site
                            || view.webview_op_gen != wv_gen
                        {
                            return;
                        }
                        view.auth_in_flight = false;
                        view.client.set_cf_verifying(false);
                        if view.auth_op_gen != op_gen || view.account_switch_in_flight {
                            return;
                        }
                        view.apply_webview_auth_success(
                            site,
                            op_gen,
                            &mode,
                            prev_user_id,
                            had_user,
                            had_cf_block,
                            applied.staged_session,
                            applied.verified_user,
                            applied.auth_cookie_ver,
                            false,
                            cx,
                        );
                    });
                }
                Err(err) => {
                    let msg = format!("{err:#}");
                    let _ = this.update(cx, |view, cx| {
                        view.webview_last_closed_at = Some(Instant::now());
                        if view.site_switch_gen != switch_gen
                            || view.active_site != site
                            || view.webview_op_gen != wv_gen
                        {
                            return;
                        }
                        view.auth_in_flight = false;
                        view.client.set_cf_verifying(false);
                        if !is_auth_or_cf || view.auth_op_gen != op_gen || view.account_switch_in_flight {
                            return;
                        }
                        if mode.is_cf_challenge() {
                            view.pending_cf_retry_topics = false;
                            view.pending_cf_retry_topic = None;
                        }
                        if msg.contains("取消") || msg.contains("用户关闭") {
                            let showed_deeplink_err = if mode.is_cf_challenge() {
                                if view.auth_verify_in_flight {
                                    view.auth_verify_in_flight = false;
                                    view.fail_pending_deeplink_commands_on_cancel(
                                        "已取消 Cloudflare 安全校验，未能打开待处理深链通知",
                                        cx,
                                    )
                                } else {
                                    false
                                }
                            } else {
                                view.resume_interrupted_auth_verification_after_candidate_failure(
                                    site,
                                    Some("已取消登录授权，未能打开待处理深链通知"),
                                    cx,
                                )
                            };
                            if !showed_deeplink_err {
                                view.show_notice("已取消 WebView2 弹窗操作", cx);
                            }
                        } else {
                            if !mode.is_cf_challenge() {
                                let _ = view
                                    .resume_interrupted_auth_verification_after_candidate_failure(
                                        site, None, cx,
                                    );
                            }
                            view.clear_loading_toast();
                            view.show_error(format!("WebView2 操作未完成: {msg}"), false, cx);
                        }
                        cx.notify();
                    });
                }
            }
        })
        .detach();
    }

    pub(crate) fn logout(&mut self, cx: &mut Context<Self>) {
        self.flush_reading_timings();
        let site = self.active_site;
        let prev_uid = self.current_user.as_ref().map(|u| u.id);
        let _ = self.preempt_active_auth_operations();
        self.account_switch_gen = self.account_switch_gen.wrapping_add(1);
        self.account_switch_in_flight = false;
        self.message_bus.set_paused_for_account_switch(false);
        self.parked_switch_state = None;
        self.reset_composer_and_uncertain_for_auth_handoff();
        if let Some(uid) = prev_uid {
            self.latest_cloud_draft_by_key
                .retain(|(s, u, _), _| !(*s == site && *u == Some(uid)));
            self.in_flight_draft_keys
                .retain(|(s, u, _), _| !(*s == site && *u == Some(uid)));
            self.in_flight_submit_draft_keys
                .retain(|(s, u, _), _| !(*s == site && *u == Some(uid)));
        }
        self.auth_verify_in_flight = false;
        self.deeplink_recheck_attempts = 0;
        let _ = self.fail_pending_deeplink_commands_on_cancel(
            "已退出登录，未能打开待处理深链通知",
            cx,
        );
        let _ = prev_uid;
        self.client.clear_session();
        self.last_persisted_auth_cookie_ver = self.client.auth_cookie_version();
        self.last_persisted_eco_cookie_ver = self.client.eco_cookie_version();
        self.clear_ecosystem_session_state();
        self.topics.clear();
        self.filtered_indices.clear();
        self.topic_list_state
            .reset_with_uniform_height(0, TOPIC_ROW_HEIGHT_HINT);
        self.commit_session_identity_change(None, true);
        self.sync_self_profile_tab_after_auth(cx);
        self.message_bus.set_chat_channel(None);
        self.pending_oauth_otp = None;
        self.pending_oauth_api_key = None;
        self.cf_challenge_url = None;
        self.clear_error_toast();
        self.show_notice("已退出登录，已清除 Windows 凭据管理器中的会话", cx);

        if matches!(
            self.feed_filter,
            TopicFeedFilter::Unread | TopicFeedFilter::New | TopicFeedFilter::Following
        ) {
            self.feed_filter = TopicFeedFilter::Latest;
        }

        let cred_op = self.bump_cred_op_for_site(site);
        let cred_mutex = Arc::clone(&self.cred_persist_mutex);
        let latest_map = Arc::clone(&self.latest_cred_op_by_site);
        let tokio_rt = self.tokio_rt.clone();
        cx.spawn(async move |_, _| {
            let res = spawn_blocking_io(&tokio_rt, move || {
                let _io_lock = cred_mutex.lock();
                let still_latest = latest_map
                    .lock()
                    .ok()
                    .and_then(|m| m.get(&site).copied())
                    == Some(cred_op);
                if !still_latest {
                    return Ok(());
                }
                let cred_res = clear_session_for_site(site);
                if site.supports_ld_ecosystem() {
                    let _ = delete_eco_cookies();
                }
                let _ = std::fs::remove_dir_all(webview2_user_data_dir_for_site(site));
                cred_res
            })
            .await;
            if let Ok(Err(err)) = res {
                warn!("清除 Windows 凭据失败: {err:#}");
            }
        })
        .detach();

        self.refresh_all(cx);
    }

    pub(crate) fn toggle_theme(&mut self, cx: &mut Context<Self>) {
        self.dark_mode = !self.dark_mode;
        self.app_settings.dark_mode = self.dark_mode;
        self.app_settings.theme_mode = Some(if self.dark_mode {
            ThemeModePreference::Dark
        } else {
            ThemeModePreference::Light
        });
        self.apply_and_persist_appearance(cx);
        cx.notify();
    }

    // ---------- Stage 5：纯净专注阅读、AI 话题摘要与代码块复制 ----------

    pub(crate) fn toggle_focus_reading_mode(&mut self, cx: &mut Context<Self>) {
        if !self.focus_reading_mode && self.detail.is_none() {
            self.show_notice("请先打开一个话题再开启纯净阅读模式", cx);
            return;
        }
        self.focus_reading_mode = !self.focus_reading_mode;
        if self.focus_reading_mode {
            self.close_all_overlays(cx);
            self.show_notice("已开启纯净专注阅读模式，按 Esc 或顶部按钮可随时退出", cx);
        } else {
            self.show_notice("已退出纯净专注阅读模式", cx);
        }
        cx.notify();
    }

    pub(crate) fn copy_code_block(
        &mut self,
        code: String,
        lang: Option<String>,
        index: usize,
        cx: &mut Context<Self>,
    ) {
        cx.write_to_clipboard(ClipboardItem::new_string(code));
        let label = match lang {
            Some(l) if !l.is_empty() => format!("已复制代码块 #{} ({l}) 到剪贴板", index + 1),
            _ => format!("已复制代码块 #{} 到剪贴板", index + 1),
        };
        self.show_notice(label, cx);
    }
}

impl Render for WorkspaceView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.last_viewport_width = f32::from(window.viewport_size().width);
        if self.pending_settings_inputs_sync {
            self.pending_settings_inputs_sync = false;
            self.sync_settings_inputs(window, cx);
        }
        if !self.pending_composer_upload_replacements.is_empty() {
            let pending = std::mem::take(&mut self.pending_composer_upload_replacements);
            let cur_inst = self.composer.as_ref().map(|c| c.instance_id);
            for (inst_id, placeholder, replacement) in pending {
                if inst_id.is_some() && cur_inst == inst_id {
                    self.replace_composer_placeholder(&placeholder, &replacement, window, cx);
                }
            }
        }
        let palette = *cx.global::<ClaudePalette>();
        let text_color = cx.theme().foreground;
        let font_family = cx.theme().font_family.clone();
        let bg_color = palette.background;
        let focus_only = self.focus_reading_mode && self.detail.is_some();

        let topic_width = px(self.topic_list_width);
        let is_dragging_composer = self.composer_resize_drag.is_some();
        let is_scrubbing_timeline = self.timeline_scrub_drag;
        let is_dragging_ai_drawer = self.ai_assistant_overlay.resize_drag.is_some();

        v_flex()
            .id("workspace-root")
            .track_focus(&self.workspace_focus_handle)
            .size_full()
            .font_family(font_family)
            .bg(bg_color)
            .text_color(text_color)
            .on_mouse_down(
                MouseButton::Navigate(NavigationDirection::Back),
                cx.listener(|view, _, _, cx| {
                    view.navigate_back(cx);
                }),
            )
            .on_mouse_down(
                MouseButton::Navigate(NavigationDirection::Forward),
                cx.listener(|view, _, _, cx| {
                    view.navigate_forward(cx);
                }),
            )
            .when(
                is_dragging_composer || is_dragging_ai_drawer,
                |el| {
                    el.on_mouse_move(cx.listener(|view, ev: &MouseMoveEvent, _, cx| {
                        if ev.pressed_button != Some(MouseButton::Left) {
                            view.end_composer_resize_drag(cx);
                            view.end_ai_drawer_resize_drag(cx);
                            return;
                        }
                        if view.composer_resize_drag.is_some() {
                            view.update_composer_resize_drag(f32::from(ev.position.y), cx);
                        }
                        if view.ai_assistant_overlay.resize_drag.is_some() {
                            view.update_ai_drawer_resize_drag(f32::from(ev.position.x), cx);
                        }
                    }))
                    .on_mouse_up(
                        MouseButton::Left,
                        cx.listener(|view, _, _, cx| {
                            view.end_composer_resize_drag(cx);
                            view.end_ai_drawer_resize_drag(cx);
                        }),
                    )
                },
            )
            .when(is_scrubbing_timeline, |el| {
                let weak_move = cx.weak_entity();
                let weak_up = cx.weak_entity();
                el.child(
                    div().w_0().h_0().child(canvas(
                        |_, _, _| (),
                        move |_, _, window, _| {
                            let weak_m = weak_move.clone();
                            window.on_mouse_event(move |ev: &MouseMoveEvent, phase, _, cx| {
                                if phase != DispatchPhase::Capture {
                                    return;
                                }
                                let _ = weak_m.update(cx, |view, cx| {
                                    if !view.timeline_scrub_drag {
                                        return;
                                    }
                                    if ev.pressed_button != Some(MouseButton::Left) {
                                        view.end_timeline_scrub(cx);
                                    } else {
                                        view.update_timeline_scrub(f32::from(ev.position.y), cx);
                                    }
                                });
                            });
                            let weak_u = weak_up.clone();
                            window.on_mouse_event(move |ev: &MouseUpEvent, phase, _, cx| {
                                if phase != DispatchPhase::Capture
                                    || ev.button != MouseButton::Left
                                {
                                    return;
                                }
                                let _ = weak_u.update(cx, |view, cx| {
                                    if view.timeline_scrub_drag {
                                        view.end_timeline_scrub(cx);
                                    }
                                });
                            });
                        },
                    )),
                )
            })
            .child(self.render_title_bar(cx))
            .child(
                div()
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .overflow_hidden()
                    .child(
                        h_flex()
                            .size_full()
                            .child(div().flex_1().min_w_0().h_full().child(if focus_only {
                                div()
                                    .size_full()
                                    .min_w_0()
                                    .child(self.render_detail_panel(cx))
                                    .into_any_element()
                            } else {
                                h_flex()
                                    .size_full()
                                    .child(self.render_navigation_rail(cx))
                                    .child(
                                        div().flex_1().min_w_0().h_full().child(
                                            h_resizable("cfluxdo-master-detail-split")
                                                .with_state(&self.master_detail_split)
                                                .on_resize({
                                                    let weak = cx.weak_entity();
                                                    move |state, _, cx| {
                                                        if let Some(first) =
                                                            state.read(cx).sizes().first()
                                                        {
                                                            let w = f32::from(*first);
                                                            let _ = weak.update(cx, |view, _| {
                                                                view.save_topic_list_width(w);
                                                            });
                                                        }
                                                    }
                                                })
                                                .child(
                                                    resizable_panel()
                                                        .size(topic_width)
                                                        .size_range(px(330.)..px(600.))
                                                        .fixed()
                                                        .child(self.render_topic_list_panel(cx)),
                                                )
                                                .child(
                                                    resizable_panel()
                                                        .size_range(px(420.)..Pixels::MAX)
                                                        .child(self.render_detail_panel(cx)),
                                                ),
                                        ),
                                    )
                                    .into_any_element()
                            }))
                            .when(self.ai_assistant_overlay.open, |row| {
                                row.child(self.render_ai_assistant_drawer(&palette, cx))
                            }),
                    )
                    .children(self.render_overlays(window, cx))
                    .when_some(
                        self.render_uncertain_submission_banner(&palette, cx),
                        |host, banner| host.child(banner),
                    ),
            )
    }
}

async fn load_or_fetch_image_bytes(
    media_cache: &Arc<DiskMediaCache>,
    client: &DiscourseClient,
    url: &str,
) -> anyhow::Result<Vec<u8>> {
    if let Some((_mime, bytes)) = media_cache.get(url) {
        return Ok(bytes);
    }
    let (bytes, content_type) = client
        .fetch_raw_bytes(url)
        .await
        .map_err(|e| anyhow::anyhow!("{e}"))?;
    let mime = content_type.as_deref().unwrap_or("image/png");
    media_cache.put(url, mime, &bytes);
    Ok(bytes)
}

fn transform_image_bytes(
    raw: &[u8],
    rotation_deg: u16,
) -> anyhow::Result<(Vec<u8>, u32, u32, Vec<u8>)> {
    let img = image::load_from_memory(raw).context("解码图片数据失败")?;
    let transformed = match rotation_deg % 360 {
        90 => img.rotate90(),
        180 => img.rotate180(),
        270 => img.rotate270(),
        _ => img,
    };
    let rgba = transformed.to_rgba8();
    let (w, h) = (rgba.width(), rgba.height());
    let mut png_bytes = Vec::new();
    image::DynamicImage::ImageRgba8(rgba.clone())
        .write_to(&mut std::io::Cursor::new(&mut png_bytes), image::ImageFormat::Png)
        .context("编码旋转/剪贴板 PNG 图片失败")?;
    Ok((png_bytes, w, h, rgba.into_raw()))
}

fn suggest_lightbox_filename(url: &str, force_png: bool) -> String {
    let without_frag = url.split('#').next().unwrap_or(url);
    let without_query = without_frag.split('?').next().unwrap_or(without_frag);
    let raw_name = without_query.rsplit('/').next().unwrap_or("").trim();
    let sanitized: String = raw_name
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_') {
                c
            } else {
                '_'
            }
        })
        .collect();
    let base = if sanitized.is_empty() || sanitized == "." || sanitized == ".." {
        "linuxdo-image.png".to_string()
    } else {
        sanitized
    };
    if force_png {
        let stem = base
            .rsplit_once('.')
            .map(|(s, _)| s)
            .filter(|s| !s.is_empty())
            .unwrap_or(&base);
        format!("{stem}.png")
    } else if !base.contains('.') {
        format!("{base}.png")
    } else {
        base
    }
}

fn format_utc_date_from_epoch_secs(now_secs: i64, days_ago: i64) -> String {
    let target_days = now_secs.div_euclid(86_400) - days_ago;
    let z = target_days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = mp + if mp < 10 { 3 } else { -9 };
    let year = y + i64::from(m <= 2);
    format!("{year:04}-{m:02}-{d:02}")
}

/// 生成当前 UTC 时间向后偏移 `secs_from_now` 秒后的 ISO-8601 字符串（供书签提醒提交使用）。
pub(crate) fn format_utc_iso_after_secs(secs_from_now: i64) -> String {
    let now_secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    let target = now_secs.saturating_add(secs_from_now);
    let days = target.div_euclid(86_400);
    let rem = target.rem_euclid(86_400);
    let hour = rem / 3600;
    let minute = (rem % 3600) / 60;
    let second = rem % 60;
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = mp + if mp < 10 { 3 } else { -9 };
    let year = y + i64::from(m <= 2);
    format!("{year:04}-{m:02}-{d:02}T{hour:02}:{minute:02}:{second:02}Z")
}

fn format_utc_date_days_ago(days_ago: i64) -> String {
    let now_secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    format_utc_date_from_epoch_secs(now_secs, days_ago)
}

#[allow(clippy::too_many_arguments)]
fn compose_discourse_search_query(
    raw_query: &str,
    sort: SearchSortOrder,
    status: Option<SearchStatusFilter>,
    after_date: Option<&str>,
    in_title_only: bool,
    author: &str,
    tag: &str,
    category_slug: Option<&str>,
) -> String {
    let mut parts: Vec<String> = Vec::new();
    let trimmed_raw = raw_query.trim();
    if !trimmed_raw.is_empty() {
        parts.push(trimmed_raw.to_string());
    }
    let raw_lower = trimmed_raw.to_ascii_lowercase();

    if in_title_only && !raw_lower.contains("in:title") {
        parts.push("in:title".to_string());
    }
    if let Some(st) = status
        && !raw_lower.contains("status:")
    {
        parts.push(st.as_token().to_string());
    }
    if let Some(after) = after_date.map(str::trim).filter(|s| !s.is_empty())
        && !raw_lower.contains("after:")
    {
        parts.push(format!("after:{after}"));
    }
    let clean_author = author.trim().trim_start_matches('@');
    if !clean_author.is_empty() {
        let token = format!("@{clean_author}");
        if !raw_lower.contains(&token.to_ascii_lowercase()) {
            parts.push(token);
        }
    }
    if let Some(cat_slug) = category_slug
        .map(|s| s.trim().trim_start_matches('#'))
        .filter(|s| !s.is_empty())
    {
        let token = format!("#{cat_slug}");
        if !raw_lower.contains(&token.to_ascii_lowercase()) {
            parts.push(token);
        }
    }
    let tag_tokens: Vec<&str> = tag
        .split([',', ' ', '，'])
        .map(|t| t.trim().trim_start_matches('#').trim_start_matches("tags:"))
        .filter(|t| !t.is_empty())
        .collect();
    if !tag_tokens.is_empty() && !raw_lower.contains("tags:") {
        parts.push(format!("tags:{}", tag_tokens.join(",")));
    }

    if parts.is_empty() {
        return String::new();
    }

    if let Some(sort_tok) = sort.as_token()
        && !raw_lower.contains("order:")
    {
        parts.push(sort_tok.to_string());
    }

    parts.join(" ")
}

/// 仅清理 WebView2 用户目录中的 HTTP/脚本/GPU 缓存目录，保留 Cookie 与本地存储等登录状态。
fn clear_webview2_http_caches(root: &std::path::Path) -> (usize, u64) {
    fn purge_dir_contents(dir: &std::path::Path, files: &mut usize, bytes: &mut u64) {
        let Ok(rd) = std::fs::read_dir(dir) else {
            return;
        };
        for entry in rd.flatten() {
            let p = entry.path();
            if p.is_dir() {
                purge_dir_contents(&p, files, bytes);
                let _ = std::fs::remove_dir(&p);
            } else {
                let sz = entry.metadata().map(|m| m.len()).unwrap_or(0);
                if std::fs::remove_file(&p).is_ok() {
                    *files += 1;
                    *bytes += sz;
                }
            }
        }
    }

    let profile_roots = [
        root.join("EBWebView").join("Default"),
        root.join("Default"),
        root.to_path_buf(),
    ];
    let mut removed_files = 0usize;
    let mut freed_bytes = 0u64;
    for prof in profile_roots {
        if !prof.exists() {
            continue;
        }
        let cache_dirs = [
            prof.join("Cache"),
            prof.join("Code Cache"),
            prof.join("GPUCache"),
            prof.join("DawnGraphiteCache"),
            prof.join("DawnWebGPUCache"),
            prof.join("GrShaderCache"),
            prof.join("ShaderCache"),
            prof.join("Service Worker").join("CacheStorage"),
            prof.join("Service Worker").join("ScriptCache"),
        ];
        for dir in cache_dirs {
            if dir.exists() {
                purge_dir_contents(&dir, &mut removed_files, &mut freed_bytes);
            }
        }
    }
    (removed_files, freed_bytes)
}

#[cfg(test)]
mod tests {
    use linuxdo_core::credentials::StoredCookie;
    use linuxdo_discourse::{SiteCategory, TopicListItem};

    use super::{
        build_ordered_categories, filter_loaded_topics, filter_loaded_topics_with_rules,
        format_keystroke_combo, matches_shortcut_spec, merge_cookies_by_name,
    };

    fn sample_category(
        id: u32,
        name: &str,
        parent: Option<u32>,
        position: i32,
        topic_count: usize,
    ) -> SiteCategory {
        SiteCategory {
            id,
            name: name.to_string(),
            slug: format!("cat-{id}"),
            color: "D97757".to_string(),
            text_color: "FFFFFF".to_string(),
            topic_count,
            parent_category_id: parent,
            position,
            description_text: None,
            has_children: parent.is_none(),
            read_restricted: false,
            uploaded_logo_url: None,
            icon: None,
            minimum_required_tags: 0,
            min_post_length: None,
            min_first_post_length: None,
            custom_fields: serde_json::Value::Null,
        }
    }

    fn sample_topic(id: u64, title: &str, author: &str, tags: &[&str]) -> TopicListItem {
        TopicListItem {
            id,
            title: title.to_string(),
            slug: "topic".to_string(),
            category_id: 1,
            posts_count: 3,
            reply_count: 2,
            views: 100,
            like_count: 5,
            excerpt: Some("摘要信息".to_string()),
            created_at: "2026-12-01T00:00:00Z".to_string(),
            last_posted_at: "2026-12-01T01:00:00Z".to_string(),
            author_username: author.to_string(),
            author_name: Some(format!("昵称_{author}")),
            author_avatar_url: None,
            op_username: None,
            last_poster_username: None,
            pinned: false,
            closed: false,
            archived: false,
            unseen: true,
            unread_posts: 1,
            new_posts: 0,
            last_read_post_number: None,
            jump_post_number: None,
            has_accepted_answer: false,
            tags: tags.iter().map(|s| (*s).to_string()).collect(),
        }
    }

    #[test]
    fn orders_parent_categories_before_children() {
        let cats = vec![
            sample_category(11, "子板块B", Some(1), 2, 10),
            sample_category(2, "资源共享", None, 2, 50),
            sample_category(10, "子板块A", Some(1), 1, 20),
            sample_category(1, "开发调优", None, 1, 100),
        ];
        let ordered = build_ordered_categories(&cats);
        let names: Vec<(&str, bool)> = ordered
            .iter()
            .map(|c| (c.category.name.as_str(), c.is_child))
            .collect();
        assert_eq!(
            names,
            vec![
                ("开发调优", false),
                ("子板块A", true),
                ("子板块B", true),
                ("资源共享", false),
            ]
        );
    }

    #[test]
    fn filters_topics_across_title_author_and_tags() {
        let topics = vec![
            sample_topic(1, "Rust GPUI 性能调优", "neo", &["rust", "gpui"]),
            sample_topic(2, "Claude 提示词技巧", "alice", &["ai"]),
        ];
        assert_eq!(filter_loaded_topics(&topics, ""), vec![0, 1]);
        assert_eq!(filter_loaded_topics(&topics, "gpui neo"), vec![0]);
        assert_eq!(filter_loaded_topics(&topics, "alice"), vec![1]);
        assert_eq!(filter_loaded_topics(&topics, "昵称_alice"), vec![1]);
        assert!(filter_loaded_topics(&topics, "不存在").is_empty());

        let kw = vec!["Claude".to_string()];
        assert_eq!(
            filter_loaded_topics_with_rules(&topics, "", &kw, &[]),
            vec![0]
        );
        let users = vec!["@NEO".to_string()];
        assert_eq!(
            filter_loaded_topics_with_rules(&topics, "", &[], &users),
            vec![1]
        );
    }

    #[test]
    fn formats_and_matches_custom_shortcuts() {
        let ctrl_k = gpui_kit::Keystroke::parse("ctrl-k").expect("解析 ctrl-k");
        assert_eq!(format_keystroke_combo(&ctrl_k).as_deref(), Some("Ctrl+K"));
        assert!(matches_shortcut_spec("Ctrl+K", &ctrl_k));
        assert!(!matches_shortcut_spec("K", &ctrl_k));

        let plain_r = gpui_kit::Keystroke::parse("r").expect("解析 r");
        assert_eq!(format_keystroke_combo(&plain_r).as_deref(), Some("R"));
        assert!(matches_shortcut_spec("r", &plain_r));
        assert!(!matches_shortcut_spec("Ctrl+R", &plain_r));
    }

    #[test]
    fn merges_cookies_with_incoming_override() {
        let old = vec![
            StoredCookie {
                name: "_t".into(),
                value: "token_old".into(),
                domain: "linux.do".into(),
                path: "/".into(),
                http_only: true,
                secure: true,
                expires_at_unix: None,
            },
            StoredCookie {
                name: "cf_clearance".into(),
                value: "old_cf".into(),
                domain: "linux.do".into(),
                path: "/".into(),
                http_only: true,
                secure: true,
                expires_at_unix: None,
            },
        ];
        let new = vec![StoredCookie {
            name: "cf_clearance".into(),
            value: "fresh_cf".into(),
            domain: "linux.do".into(),
            path: "/".into(),
            http_only: true,
            secure: true,
            expires_at_unix: None,
        }];
        let merged = merge_cookies_by_name(old, new);
        assert_eq!(merged.len(), 2);
        let t = merged.iter().find(|c| c.name == "_t").unwrap();
        let cf = merged.iter().find(|c| c.name == "cf_clearance").unwrap();
        assert_eq!(t.value, "token_old");
        assert_eq!(cf.value, "fresh_cf");

        // 同域前缀点号写法 `.linux.do` 与 `linux.do` 仍相互覆盖，但子域 `connect.linux.do` 独立保留
        let parent_and_sub = vec![
            StoredCookie {
                name: "cf_clearance".into(),
                value: "parent_cf".into(),
                domain: ".linux.do".into(),
                path: "/".into(),
                http_only: true,
                secure: true,
                expires_at_unix: None,
            },
            StoredCookie {
                name: "cf_clearance".into(),
                value: "sub_old_cf".into(),
                domain: "connect.linux.do".into(),
                path: "/".into(),
                http_only: true,
                secure: true,
                expires_at_unix: None,
            },
        ];
        let sub_incoming = vec![StoredCookie {
            name: "cf_clearance".into(),
            value: "sub_new_cf".into(),
            domain: ".connect.linux.do".into(),
            path: "/".into(),
            http_only: true,
            secure: true,
            expires_at_unix: None,
        }];
        let merged_sub = merge_cookies_by_name(parent_and_sub, sub_incoming);
        assert_eq!(merged_sub.len(), 2);
        assert_eq!(
            merged_sub
                .iter()
                .find(|c| c.domain.contains("connect"))
                .unwrap()
                .value,
            "sub_new_cf"
        );
        assert_eq!(
            merged_sub
                .iter()
                .find(|c| c.domain == ".linux.do")
                .unwrap()
                .value,
            "parent_cf"
        );
    }

    #[test]
    fn resolves_manual_cf_target_url_for_subdomains_and_main_site() {
        assert_eq!(
            super::resolve_manual_cf_target_url(
                "https://linux.do",
                "/challenge",
                Some("https://connect.linux.do/oauth2/approve/secretToken"),
            ),
            "https://connect.linux.do/"
        );
        assert_eq!(
            super::resolve_manual_cf_target_url(
                "https://linux.do",
                "/challenge",
                Some("https://credit.linux.do/api/v1/oauth/login"),
            ),
            "https://credit.linux.do/"
        );
        assert_eq!(
            super::resolve_manual_cf_target_url(
                "https://linux.do",
                "/challenge",
                Some("https://linux.do/latest.json"),
            ),
            "https://linux.do/challenge"
        );
        assert_eq!(
            super::resolve_manual_cf_target_url(
                "https://linux.do",
                "/challenge",
                Some("https://evil-linux.do/"),
            ),
            "https://linux.do/challenge"
        );
        assert_eq!(
            super::resolve_manual_cf_target_url(
                "https://linux.do",
                "/challenge",
                Some("https://idcflare.com/"),
            ),
            "https://linux.do/challenge"
        );
        assert_eq!(
            super::resolve_manual_cf_target_url("https://linux.do", "/challenge", None),
            "https://linux.do/challenge"
        );
    }

    #[test]
    fn switching_topics_replaces_unpinned_but_preserves_pinned_and_utility_tabs() {
        let mut tabs = Vec::new();
        let mut cache = std::collections::HashMap::new();

        super::upsert_open_tab_in(
            &mut tabs,
            &mut cache,
            None,
            super::WorkspaceTabKind::Settings,
            "设置中心",
            "settings",
        );
        super::upsert_open_tab_in(
            &mut tabs,
            &mut cache,
            None,
            super::WorkspaceTabKind::Topic(100),
            "帖 100",
            "t100",
        );
        tabs[1].pinned = true;

        super::upsert_open_tab_in(
            &mut tabs,
            &mut cache,
            None,
            super::WorkspaceTabKind::Topic(200),
            "帖 200",
            "t200",
        );
        assert_eq!(tabs.len(), 3);

        super::upsert_open_tab_in(
            &mut tabs,
            &mut cache,
            None,
            super::WorkspaceTabKind::Topic(300),
            "帖 300",
            "t300",
        );
        let kinds: Vec<_> = tabs.iter().map(|t| t.kind.clone()).collect();
        assert_eq!(
            kinds,
            vec![
                super::WorkspaceTabKind::Settings,
                super::WorkspaceTabKind::Topic(100),
                super::WorkspaceTabKind::Topic(300),
            ]
        );
        assert!(tabs[1].pinned);
        assert!(!tabs[2].pinned);
    }

    #[test]
    fn optimistic_reaction_toggle_handles_switch_cancel_and_new() {
        use linuxdo_discourse::PostReaction;

        // 1. 空集合新增 heart
        let (r1, cur1) = super::apply_optimistic_reaction_toggle(&[], None, "heart");
        assert_eq!(
            r1,
            vec![PostReaction {
                id: "heart".into(),
                count: 1
            }]
        );
        assert_eq!(cur1.as_deref(), Some("heart"));

        // 2. 已有 heart(1) 与 +1(2)，从 heart 切换到 +1：heart 归零被移除，+1 增为 3
        let base = vec![
            PostReaction {
                id: "+1".into(),
                count: 2,
            },
            PostReaction {
                id: "heart".into(),
                count: 1,
            },
        ];
        let (r2, cur2) = super::apply_optimistic_reaction_toggle(&base, Some("heart"), "+1");
        assert_eq!(
            r2,
            vec![PostReaction {
                id: "+1".into(),
                count: 3
            }]
        );
        assert_eq!(cur2.as_deref(), Some("+1"));

        // 3. 再次点击当前已选中的 +1 取消回应
        let (r3, cur3) = super::apply_optimistic_reaction_toggle(&r2, cur2.as_deref(), "+1");
        assert_eq!(
            r3,
            vec![PostReaction {
                id: "+1".into(),
                count: 2
            }]
        );
        assert_eq!(cur3, None);

        // 4. 多人计数（heart count=5）时切换到全新回应 clap：原回应减为 4，新增 clap(1)
        let popular = vec![PostReaction {
            id: "heart".into(),
            count: 5,
        }];
        let (r4, cur4) = super::apply_optimistic_reaction_toggle(&popular, Some("heart"), "clap");
        assert_eq!(
            r4,
            vec![
                PostReaction {
                    id: "heart".into(),
                    count: 4
                },
                PostReaction {
                    id: "clap".into(),
                    count: 1
                },
            ]
        );
        assert_eq!(cur4.as_deref(), Some("clap"));
    }

    #[test]
    fn composer_closes_only_when_bound_topic_is_removed_or_unpinned_replaced() {
        let preview_200 = super::WorkspaceTab {
            kind: super::WorkspaceTabKind::Topic(200),
            title: "帖 200".into(),
            slug: "t200".into(),
            scroll_y: 0.0,
            last_post_number: None,
            pinned: false,
            is_preview: true,
            last_accessed_seq: 1,
            pending_target_post: None,
            background_open_gen: 0,
        };
        let mut retained_200 = preview_200.clone();
        retained_200.is_preview = false;
        let mut pinned_200 = preview_200.clone();
        pinned_200.pinned = true;
        pinned_200.is_preview = false;

        let new_topic = super::ComposerMode::NewTopic;
        assert!(!super::should_close_composer_for_tabs(
            &new_topic,
            std::slice::from_ref(&preview_200),
        ));
        assert!(!super::should_close_composer_for_tabs(&new_topic, &[]));

        let reply_200 = super::ComposerMode::Reply {
            topic_id: 200,
            topic_title: "帖 200".into(),
            reply_to_post_number: None,
            reply_to_username: None,
        };
        // 只要绑定话题标签仍在 open_tabs 中（无论是预览、保留还是固定），绝不误关编辑器
        assert!(!super::should_close_composer_for_tabs(
            &reply_200,
            std::slice::from_ref(&preview_200),
        ));
        assert!(!super::should_close_composer_for_tabs(
            &reply_200,
            std::slice::from_ref(&retained_200),
        ));
        assert!(!super::should_close_composer_for_tabs(
            &reply_200,
            std::slice::from_ref(&pinned_200),
        ));

        // 一旦标签被真正移除（如预览被替换或用户手动关闭），则关闭并保存草稿
        let mut preview_300 = preview_200.clone();
        preview_300.kind = super::WorkspaceTabKind::Topic(300);
        assert!(super::should_close_composer_for_tabs(
            &reply_200,
            std::slice::from_ref(&preview_300),
        ));
        assert!(super::should_close_composer_for_tabs(&reply_200, &[]));
    }

    #[test]
    fn resolve_timeline_target_avoids_requests_inside_loaded_span() {
        use linuxdo_discourse::TopicPost;

        let make_rendered = |id: u64, post_number: u32| {
            super::build_rendered_post(
                TopicPost {
                    id,
                    post_number,
                    post_type: 1,
                    user_id: None,
                    username: "u".into(),
                    name: None,
                    avatar_url: None,
                    cooked: "<p>hello</p>".into(),
                    created_at: "2026-01-01T00:00:00Z".into(),
                    updated_at: "2026-01-01T00:00:00Z".into(),
                    like_count: 0,
                    liked: false,
                    bookmarked: false,
                    bookmark_id: None,
                    reactions: vec![],
                    current_user_reaction: None,
                    can_edit: false,
                    version: 1,
                    raw: None,
                    reply_count: 0,
                    reply_to_post_number: None,
                    reply_to_user: None,
                    moderator: false,
                    admin: false,
                    accepted_answer: false,
                    read: true,
                    ios_device_name: None,
                    boosts: vec![],
                    can_boost: false,
                    polls: vec![],
                    polls_votes: std::collections::HashMap::new(),
                },
                super::SITE_ORIGIN,
            )
        };

        // 共 5 楼（stream = 101..=105），当前仅加载第 2、4 楼（存在已删/跳跃空洞第 3 楼，且第 1、5 楼未加载）
        let stream = vec![101, 102, 103, 104, 105];
        let rendered = vec![make_rendered(102, 2), make_rendered(104, 4)];

        // 命中已加载第 2 楼 -> LoadedIndex(0, 2)
        assert_eq!(
            super::resolve_timeline_target(&stream, &rendered, 0.25),
            Some(super::TimelineTarget::LoadedIndex(0, 2))
        );
        // 命中已加载区间内的中间未加载/删楼洞（ratio=0.5 对应 idx=2, id=103）-> 就近吸附本地楼层，不发请求
        assert!(matches!(
            super::resolve_timeline_target(&stream, &rendered, 0.50),
            Some(super::TimelineTarget::LoadedIndex(_, 2 | 4))
        ));
        // 命中尾部未加载第 5 楼（ratio=1.0）-> UnloadedPostNo(5)
        assert_eq!(
            super::resolve_timeline_target(&stream, &rendered, 1.0),
            Some(super::TimelineTarget::UnloadedPostNo(5))
        );
        // 命中头部未加载第 1 楼（ratio=0.0）-> UnloadedPostNo(1)
        assert_eq!(
            super::resolve_timeline_target(&stream, &rendered, 0.0),
            Some(super::TimelineTarget::UnloadedPostNo(1))
        );
    }

    #[test]
    fn draft_fingerprint_detects_exact_content_changes() {
        let f1 = super::draft_fingerprint("topic_12", "{\"reply\":\"abc\"}");
        let f2 = super::draft_fingerprint("topic_12", "{\"reply\":\"abc\"}");
        let f3 = super::draft_fingerprint("topic_12", "{\"reply\":\"abcd\"}");
        let f4 = super::draft_fingerprint("topic_13", "{\"reply\":\"abc\"}");
        assert_eq!(f1, f2);
        assert_ne!(f1, f3);
        assert_ne!(f1, f4);
    }

    #[test]
    fn evaluate_auto_cf_enforces_cooldowns_and_circuit_breaker() {
        use std::collections::VecDeque;
        use std::time::{Duration, Instant};

        let base = Instant::now();
        let mut recent = VecDeque::new();
        let mut circuit_until = None;

        // 1. 关闭开关拒绝
        assert_eq!(
            super::evaluate_auto_cf_eligibility(false, base, None, None, &mut recent, &mut circuit_until),
            Err(super::AutoCfDenyReason::DisabledBySetting)
        );

        // 2. 失败后 30 秒内冷却拒绝
        assert!(matches!(
            super::evaluate_auto_cf_eligibility(
                true,
                base + Duration::from_secs(10),
                Some(base),
                None,
                &mut recent,
                &mut circuit_until,
            ),
            Err(super::AutoCfDenyReason::CooldownAfterFailure { .. })
        ));

        // 3. 最近尝试（含成功）后 25 秒内冷却拒绝
        assert!(matches!(
            super::evaluate_auto_cf_eligibility(
                true,
                base + Duration::from_secs(15),
                None,
                Some(base),
                &mut recent,
                &mut circuit_until,
            ),
            Err(super::AutoCfDenyReason::CooldownAfterRecentAttempt { .. })
        ));

        // 4. 3 分钟内累计 2 次尝试后再次撞盾 -> 触发 5 分钟熔断
        recent.push_back(base + Duration::from_secs(10));
        recent.push_back(base + Duration::from_secs(40));
        let now_trip = base + Duration::from_secs(75);
        assert_eq!(
            super::evaluate_auto_cf_eligibility(
                true,
                now_trip,
                None,
                Some(base + Duration::from_secs(40)),
                &mut recent,
                &mut circuit_until,
            ),
            Err(super::AutoCfDenyReason::TrippedCircuit {
                duration_secs: 300
            })
        );
        assert!(circuit_until.is_some());

        // 5. 熔断窗内持续拒绝，直到 300 秒后恢复
        assert!(matches!(
            super::evaluate_auto_cf_eligibility(
                true,
                now_trip + Duration::from_secs(120),
                None,
                Some(base + Duration::from_secs(40)),
                &mut recent,
                &mut circuit_until,
            ),
            Err(super::AutoCfDenyReason::CircuitOpen { .. })
        ));
        assert_eq!(
            super::evaluate_auto_cf_eligibility(
                true,
                now_trip + Duration::from_secs(301),
                None,
                Some(base + Duration::from_secs(40)),
                &mut recent,
                &mut circuit_until,
            ),
            Ok(())
        );
        assert!(circuit_until.is_none());
    }

    #[test]
    fn linked_notifications_same_post_are_marked_read_with_cap() {
        use linuxdo_discourse::NotificationItem;

        let make_notif = |id: u64, tid: Option<u64>, pno: Option<u32>, read: bool| NotificationItem {
            id,
            notification_type: 5,
            read,
            created_at: "2026-12-02T00:00:00Z".into(),
            topic_id: tid,
            post_number: pno,
            slug: None,
            topic_title: None,
            acting_username: None,
            avatar_url: None,
            excerpt: None,
        };

        let mut items = vec![
            make_notif(1, Some(100), Some(3), false),
            make_notif(2, Some(100), Some(3), false),
            make_notif(3, Some(100), Some(3), false),
            make_notif(4, Some(100), Some(3), false),
            make_notif(5, Some(100), Some(3), false),
            make_notif(6, Some(100), Some(3), false),
            make_notif(7, Some(100), Some(4), false), // 同帖不同楼层不联动
            make_notif(8, Some(200), Some(3), false), // 不同帖不联动
        ];

        let (newly_read, extra_ids) =
            super::mark_linked_notifications_read(&mut items, 1, Some(100), Some(3));

        assert_eq!(newly_read, 6);
        assert!(items[0..6].iter().all(|n| n.read));
        assert!(!items[6].read);
        assert!(!items[7].read);
        // 除主通知 1 之外最多补发 4 条关联请求
        assert_eq!(extra_ids, vec![2, 3, 4, 5]);
    }

    #[test]
    fn reading_timings_chunk_all_posts_and_writeback_dims_fully_read_topic() {
        let posts: Vec<u32> = (1..=45).collect();
        let batches = super::chunk_reading_timings(&posts, 12_000);
        assert_eq!(batches.len(), 3);
        assert_eq!(batches[0].len(), 20);
        assert_eq!(batches[1].len(), 20);
        assert_eq!(batches[2].len(), 5);
        assert_eq!(batches[2].last().map(|p| p.0), Some(45));

        let mut list = vec![sample_topic(77, "长贴测试", "alice", &[])];
        list[0].posts_count = 45;
        list[0].unread_posts = 45;
        assert!(!crate::views::topic_list::is_topic_fully_read(&list[0]));

        // 读完前 20 楼后尚未全已读，标题不变灰
        assert!(super::apply_topic_read_progress(&mut list, 77, 20));
        assert_eq!(list[0].last_read_post_number, Some(20));
        assert_eq!(list[0].unread_posts, 25);
        assert!(!crate::views::topic_list::is_topic_fully_read(&list[0]));

        // 读到第 45 楼后全部未读清零且标题变灰
        assert!(super::apply_topic_read_progress(&mut list, 77, 45));
        assert_eq!(list[0].last_read_post_number, Some(45));
        assert_eq!(list[0].unread_posts, 0);
        assert!(crate::views::topic_list::is_topic_fully_read(&list[0]));
    }

    #[test]
    fn builds_discourse_poll_bbcode_with_unique_names() {
        let regular = super::build_discourse_poll_markdown(
            "普通正文",
            "regular",
            "always",
            "晚饭吃什么",
            "火锅\n烧烤\n",
        )
        .unwrap();
        assert!(regular.starts_with("[poll type=regular results=always public=true chartType=bar]"));
        assert!(regular.contains("# 晚饭吃什么\n* 火锅\n* 烧烤\n[/poll]"));

        // 已有投票时自动生成唯一 poll2 标识，且支持多选与数值评分
        let second = super::build_discourse_poll_markdown(
            &regular,
            "multiple",
            "on_vote",
            "",
            "* A\n- B\nC",
        )
        .unwrap();
        assert!(
            second.starts_with(
                "[poll name=poll2 type=multiple results=on_vote public=true min=1 max=3 chartType=bar]"
            )
        );
        assert!(second.contains("* A\n* B\n* C\n[/poll]"));

        let num = super::build_discourse_poll_markdown("", "number", "on_close", "评分", "").unwrap();
        assert_eq!(
            num,
            "[poll type=number results=on_close public=true min=1 max=10 step=1]\n# 评分\n[/poll]"
        );

        assert!(
            super::build_discourse_poll_markdown("", "regular", "always", "", "只有一项").is_err()
        );
    }

    #[test]
    fn composes_advanced_search_query_and_formats_utc_date_offset() {
        // 1767225600 秒 = 2026-01-01 00:00:00 UTC；减去 7 天应为 2025-12-25
        assert_eq!(
            super::format_utc_date_from_epoch_secs(1_767_225_600, 7),
            "2025-12-25"
        );
        // 2026-01-01 本身减去 0 天为 2026-01-01
        assert_eq!(
            super::format_utc_date_from_epoch_secs(1_767_225_600, 0),
            "2026-01-01"
        );

        let full = super::compose_discourse_search_query(
            "gpui",
            super::SearchSortOrder::Likes,
            Some(super::SearchStatusFilter::Solved),
            Some("2026-11-25"),
            true,
            "@Alice",
            "rust,桌面端",
            Some("#develop"),
        );
        assert_eq!(
            full,
            "gpui in:title status:solved after:2026-11-25 @Alice #develop tags:rust,桌面端 order:likes"
        );

        // 无关键词也没有实质筛选时，即使排序非 Relevance 也不生成无效的孤立 order token
        assert_eq!(
            super::compose_discourse_search_query(
                "   ",
                super::SearchSortOrder::Latest,
                None,
                None,
                false,
                "",
                "",
                None,
            ),
            ""
        );

        // 已在原文中手动填写了同前缀 token 时不重复拼接
        assert_eq!(
            super::compose_discourse_search_query(
                "rust status:open @bob order:views",
                super::SearchSortOrder::Likes,
                Some(super::SearchStatusFilter::Closed),
                Some("2026-11-01"),
                false,
                "bob",
                "",
                None,
            ),
            "rust status:open @bob order:views after:2026-11-01"
        );
    }

    #[test]
    fn clear_webview2_http_caches_preserves_cookies_and_purges_cache() {
        let dir = std::env::temp_dir().join(format!("linuxdo_wv_cache_test_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let default_dir = dir.join("EBWebView").join("Default");
        std::fs::create_dir_all(default_dir.join("Cache").join("Cache_Data")).unwrap();
        std::fs::create_dir_all(default_dir.join("GPUCache")).unwrap();
        std::fs::create_dir_all(default_dir.join("Network")).unwrap();

        std::fs::write(default_dir.join("Cache").join("Cache_Data").join("f_001"), b"123456").unwrap();
        std::fs::write(default_dir.join("GPUCache").join("data_0"), b"7890").unwrap();
        std::fs::write(default_dir.join("Network").join("Cookies"), b"keep-me").unwrap();
        std::fs::write(default_dir.join("Cookies"), b"keep-me-root").unwrap();

        let (files, bytes) = super::clear_webview2_http_caches(&dir);
        assert_eq!(files, 2);
        assert_eq!(bytes, 10);
        assert!(!default_dir.join("Cache").join("Cache_Data").join("f_001").exists());
        assert!(!default_dir.join("GPUCache").join("data_0").exists());
        assert!(default_dir.join("Network").join("Cookies").exists());
        assert!(default_dir.join("Cookies").exists());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn bottom_read_sync_avoids_2s_self_lock_and_writes_back_after_delay() {
        use std::time::{Duration, Instant};

        let tid = 901u64;
        let mut last_bottom_sync_at: Option<(u64, Instant)> = None;
        let mut pending_bottom_sync_topic: Option<u64> = None;

        // 1. 尚有后续未加载楼层时不触发
        assert_eq!(
            super::evaluate_bottom_sync_step(
                tid,
                5,
                Duration::from_secs(3),
                last_bottom_sync_at,
                pending_bottom_sync_topic,
            ),
            super::BottomSyncDecision::SkipCooldownOrPending
        );

        // 2. 刚打开短帖（elapsed = 300ms < 2s）：仅预约定时器并设 pending，不写入 last_bottom_sync_at
        let step1 = super::evaluate_bottom_sync_step(
            tid,
            0,
            Duration::from_millis(300),
            last_bottom_sync_at,
            pending_bottom_sync_topic,
        );
        assert_eq!(
            step1,
            super::BottomSyncDecision::ScheduleTimer { wait_ms: 1800 }
        );
        pending_bottom_sync_topic = Some(tid);

        // 3. 定时器等待期间重复触发不重复预约
        assert_eq!(
            super::evaluate_bottom_sync_step(
                tid,
                0,
                Duration::from_millis(900),
                last_bottom_sync_at,
                pending_bottom_sync_topic,
            ),
            super::BottomSyncDecision::SkipCooldownOrPending
        );

        // 4. 2.1s 后定时器醒来清除 pending 标记，因未提前污染 last_bottom_sync_at，直接放行执行写回
        pending_bottom_sync_topic = None;
        assert_eq!(
            super::evaluate_bottom_sync_step(
                tid,
                0,
                Duration::from_millis(2100),
                last_bottom_sync_at,
                pending_bottom_sync_topic,
            ),
            super::BottomSyncDecision::ExecuteSync { elapsed_ms: 2100 }
        );

        // 5. 执行完一次后才记录 last_bottom_sync_at，2s 内防抖生效
        last_bottom_sync_at = Some((tid, Instant::now()));
        assert_eq!(
            super::evaluate_bottom_sync_step(
                tid,
                0,
                Duration::from_millis(2200),
                last_bottom_sync_at,
                pending_bottom_sync_topic,
            ),
            super::BottomSyncDecision::SkipCooldownOrPending
        );

        // 6. 验证读完最后一楼后立即写回列表为全已读且清零未读数
        let mut list = vec![sample_topic(tid, "2秒读完变灰验证", "alice", &[])];
        list[0].posts_count = 6;
        list[0].unread_posts = 6;
        list[0].new_posts = 2;
        list[0].unseen = true;
        assert!(super::apply_topic_read_progress(&mut list, tid, 6));
        assert_eq!(list[0].last_read_post_number, Some(6));
        assert_eq!(list[0].unread_posts, 0);
        assert_eq!(list[0].new_posts, 0);
        assert!(!list[0].unseen);
        assert!(crate::views::topic_list::is_topic_fully_read(&list[0]));
    }

    #[test]
    fn post_scroll_snapshot_resolves_exact_offset_and_infers_current_post() {
        use linuxdo_discourse::TopicPost;

        let make_rendered = |id: u64, post_number: u32| {
            super::build_rendered_post(
                TopicPost {
                    id,
                    post_number,
                    post_type: 1,
                    user_id: None,
                    username: "u".into(),
                    name: None,
                    avatar_url: None,
                    cooked: "<p>body</p>".into(),
                    created_at: "2026-01-01T00:00:00Z".into(),
                    updated_at: "2026-01-01T00:00:00Z".into(),
                    like_count: 0,
                    liked: false,
                    bookmarked: false,
                    bookmark_id: None,
                    reactions: vec![],
                    current_user_reaction: None,
                    can_edit: false,
                    version: 1,
                    raw: None,
                    reply_count: 0,
                    reply_to_post_number: None,
                    reply_to_user: None,
                    moderator: false,
                    admin: false,
                    accepted_answer: false,
                    read: true,
                    ios_device_name: None,
                    boosts: vec![],
                    can_boost: false,
                    polls: vec![],
                    polls_votes: std::collections::HashMap::new(),
                },
                super::SITE_ORIGIN,
            )
        };

        let rendered = vec![
            make_rendered(1, 1),
            make_rendered(2, 2),
            make_rendered(3, 5),
            make_rendered(4, 6),
        ];

        let mut snap = super::RenderedPostLayoutSnapshot::default();
        snap.record_raw_posts(42, vec![(1, 108.0), (2, 520.0), (5, 1600.0), (6, 2100.0)]);
        snap.finalize_frame(42, 100.0);
        assert!(snap.measured);
        assert_eq!(
            snap.post_tops,
            vec![(1, 8.0), (2, 420.0), (5, 1500.0), (6, 2000.0)]
        );

        // 1. 精确命中目标楼层 #5 并预留 12px 顶部呼吸边距
        assert_eq!(
            super::resolve_post_scroll_y_from_snapshot(&snap, 42, 5, 1900.0),
            Some((5, 1488.0, 1500.0))
        );
        // 2. 命中首个 >= target_no 的楼层（#3 被删时跳向 #5）
        assert_eq!(
            super::resolve_post_scroll_y_from_snapshot(&snap, 42, 3, 1900.0),
            Some((5, 1488.0, 1500.0))
        );
        // 3. 边界 clamp：#1 楼边距 clamp 到 0，末尾楼层 clamp 到 max_offset_y
        assert_eq!(
            super::resolve_post_scroll_y_from_snapshot(&snap, 42, 1, 1900.0),
            Some((1, 0.0, 8.0))
        );
        assert_eq!(
            super::resolve_post_scroll_y_from_snapshot(&snap, 42, 6, 1800.0),
            Some((6, 1800.0, 2000.0))
        );
        // 4. 非当前话题快照绝不误消费
        assert_eq!(
            super::resolve_post_scroll_y_from_snapshot(&snap, 99, 5, 1900.0),
            None
        );

        // 5. 图片加载导致楼层位置漂移触发锚定重对齐检测
        snap.anchor_target = Some((42, 5, 1500.0));
        assert!(!snap.anchor_drifted(42));
        snap.record_raw_posts(42, vec![(1, 108.0), (2, 520.0), (5, 1720.0), (6, 2220.0)]);
        snap.finalize_frame(42, 100.0);
        assert!(snap.anchor_drifted(42));

        // 6. 结合快照与滚动位置推断当前所在楼层（含接近底部 <= 60px 取最后一楼）
        assert_eq!(
            super::infer_current_post_number_from_snapshot(&rendered, &snap, 42, 0.0, 1900.0),
            Some(1)
        );
        assert_eq!(
            super::infer_current_post_number_from_snapshot(&rendered, &snap, 42, 410.0, 1900.0),
            Some(2)
        );
        assert_eq!(
            super::infer_current_post_number_from_snapshot(&rendered, &snap, 42, 1850.0, 1900.0),
            Some(6)
        );
    }

    #[test]
    fn notification_unread_count_handles_high_priority_only_payload() {
        assert_eq!(
            super::compute_unread_notifications_from_bus(
                &serde_json::json!({
                    "unread_notifications": 3,
                    "unread_high_priority_notifications": 2
                }),
                0,
            ),
            5
        );
        assert_eq!(
            super::compute_unread_notifications_from_bus(
                &serde_json::json!({ "unread_notifications": 4 }),
                1,
            ),
            4
        );
        assert_eq!(
            super::compute_unread_notifications_from_bus(
                &serde_json::json!({ "unread_high_priority_notifications": 2 }),
                7,
            ),
            2
        );
        assert_eq!(
            super::compute_unread_notifications_from_bus(
                &serde_json::json!({ "unread_high_priority_notifications": 0 }),
                3,
            ),
            0
        );
        assert_eq!(
            super::compute_unread_notifications_from_bus(&serde_json::json!({}), 3),
            4
        );
    }

    #[test]
    fn preview_vs_retained_tabs_and_lru_eviction_protect_active_left_draft_and_pinned() {
        use std::collections::{HashMap, HashSet};

        let mut tabs = Vec::new();
        let mut cache = HashMap::new();

        // 1. 普通列表打开 100 -> 单预览槽
        assert_eq!(
            super::upsert_open_tab_with_policy(
                &mut tabs,
                &mut cache,
                None,
                super::WorkspaceTabKind::Topic(100),
                "预览 100",
                "p100",
                &super::TabUpsertPolicy {
                    open_as_retained: false,
                    access_seq: 1,
                    ..Default::default()
                },
            ),
            super::TabUpsertOutcome::Updated
        );
        assert!(tabs[0].is_preview);

        // 2. 通知打开 200（保留标签）-> 不覆盖预览槽 100，二者共存
        assert_eq!(
            super::upsert_open_tab_with_policy(
                &mut tabs,
                &mut cache,
                Some(&super::WorkspaceTabKind::Topic(100)),
                super::WorkspaceTabKind::Topic(200),
                "通知 200",
                "n200",
                &super::TabUpsertPolicy {
                    open_as_retained: true,
                    access_seq: 2,
                    ..Default::default()
                },
            ),
            super::TabUpsertOutcome::Updated
        );
        assert_eq!(tabs.len(), 2);
        assert!(tabs[0].is_preview);
        assert!(!tabs[1].is_preview);

        // 3. 普通列表打开 101 -> 仅替换预览槽 100，不动保留标签 200
        assert_eq!(
            super::upsert_open_tab_with_policy(
                &mut tabs,
                &mut cache,
                Some(&super::WorkspaceTabKind::Topic(200)),
                super::WorkspaceTabKind::Topic(101),
                "预览 101",
                "p101",
                &super::TabUpsertPolicy {
                    open_as_retained: false,
                    access_seq: 3,
                    ..Default::default()
                },
            ),
            super::TabUpsertOutcome::Updated
        );
        assert_eq!(tabs.len(), 2);
        assert_eq!(tabs[0].kind, super::WorkspaceTabKind::Topic(101));
        assert!(tabs[0].is_preview);
        assert_eq!(tabs[1].kind, super::WorkspaceTabKind::Topic(200));

        // 4. 通知命中已有预览槽 101 -> 提升为保留标签
        assert_eq!(
            super::upsert_open_tab_with_policy(
                &mut tabs,
                &mut cache,
                Some(&super::WorkspaceTabKind::Topic(200)),
                super::WorkspaceTabKind::Topic(101),
                "通知命中 101",
                "p101",
                &super::TabUpsertPolicy {
                    open_as_retained: true,
                    access_seq: 4,
                    ..Default::default()
                },
            ),
            super::TabUpsertOutcome::Updated
        );
        assert!(!tabs[0].is_preview);

        // 5. 填满 16 个标签并验证 LRU 淘汰保护：当前、刚离开、含草稿/发送中、固定标签均不被淘汰
        tabs.clear();
        for i in 1..=16_u64 {
            tabs.push(super::WorkspaceTab {
                kind: super::WorkspaceTabKind::Topic(i),
                title: format!("T{i}"),
                slug: format!("t{i}"),
                scroll_y: 0.0,
                last_post_number: None,
                pinned: i == 1, // 最老的 1 号已固定
                is_preview: false,
                last_accessed_seq: i,
                pending_target_post: None,
                background_open_gen: 0,
            });
        }
        // seq=2 含草稿、seq=3 刚离开、seq=16 当前活跃；唯一允许按 LRU 淘汰的是 seq=4
        let mut lru_protected = HashSet::new();
        lru_protected.insert(2);
        let policy = super::TabUpsertPolicy {
            open_as_retained: true,
            protected_for_replace: HashSet::new(),
            protected_for_lru: lru_protected,
            last_left_tab: Some(super::WorkspaceTabKind::Topic(3)),
            access_seq: 17,
        };
        assert_eq!(
            super::upsert_open_tab_with_policy(
                &mut tabs,
                &mut cache,
                Some(&super::WorkspaceTabKind::Topic(16)),
                super::WorkspaceTabKind::Topic(999),
                "新通知 999",
                "t999",
                &policy,
            ),
            super::TabUpsertOutcome::Updated
        );
        assert_eq!(tabs.len(), 16);
        assert!(tabs.iter().any(|t| t.kind == super::WorkspaceTabKind::Topic(1)));
        assert!(tabs.iter().any(|t| t.kind == super::WorkspaceTabKind::Topic(2)));
        assert!(tabs.iter().any(|t| t.kind == super::WorkspaceTabKind::Topic(3)));
        assert!(!tabs.iter().any(|t| t.kind == super::WorkspaceTabKind::Topic(4)));
        assert!(tabs.iter().any(|t| t.kind == super::WorkspaceTabKind::Topic(999)));

        // 6. 当所有 16 个标签均被固定/受保护时，拒绝越权淘汰并返回明确受阻结果
        for t in &mut tabs {
            t.pinned = true;
        }
        assert_eq!(
            super::upsert_open_tab_with_policy(
                &mut tabs,
                &mut cache,
                Some(&super::WorkspaceTabKind::Topic(16)),
                super::WorkspaceTabKind::Topic(1000),
                "溢出 1000",
                "t1000",
                &policy,
            ),
            super::TabUpsertOutcome::CapacityBlockedNoCandidate
        );
        assert_eq!(tabs.len(), 16);
        assert!(!tabs.iter().any(|t| t.kind == super::WorkspaceTabKind::Topic(1000)));
    }

    #[test]
    fn write_outcome_triage_and_normalized_raw_reconcile_rules() {
        use linuxdo_discourse::{
            DiscourseError, ReadonlyPostSnapshot, ReadonlyTopicStreamSnapshot, TransportStage,
        };

        // 1. 发送前失败/明确拒绝 vs 发出后结果未知分级
        let pre_err = DiscourseError::Transport {
            stage: TransportStage::PreSend,
            timed_out: true,
            message: "connect timeout".into(),
        };
        assert!(pre_err.is_timeout());
        assert!(!pre_err.is_write_outcome_uncertain());

        let rejected = DiscourseError::HttpStatus {
            status: 422,
            body_preview: "too short".into(),
        };
        assert!(!rejected.is_write_outcome_uncertain());

        let post_timeout = DiscourseError::Transport {
            stage: TransportStage::PostSend,
            timed_out: true,
            message: "read body timeout".into(),
        };
        assert!(post_timeout.is_timeout());
        assert!(post_timeout.is_write_outcome_uncertain());

        let gateway_timeout = DiscourseError::HttpStatus {
            status: 504,
            body_preview: "gateway timeout".into(),
        };
        assert!(gateway_timeout.is_write_outcome_uncertain());

        let parse_after_2xx = DiscourseError::ResponseParse {
            status: 200,
            message: "unexpected eof".into(),
        };
        assert!(parse_after_2xx.is_write_outcome_uncertain());

        // 2. 归一化 raw 源码与回帖只读对账：严格校验作者、reply_to 与完整归一化正文
        let raw_submitted = "第一行内容  \r\n\r\n第二行正文\n  ";
        assert_eq!(
            super::normalize_post_raw_for_reconcile(raw_submitted),
            "第一行内容\n\n第二行正文"
        );

        let stream = ReadonlyTopicStreamSnapshot {
            topic_id: 500,
            stream_post_ids: vec![10, 11, 12, 13],
            highest_post_number: 13,
            posts: vec![
                ReadonlyPostSnapshot {
                    id: 11,
                    topic_id: Some(500),
                    post_number: 11,
                    user_id: Some(99),
                    username: "other_user".into(),
                    reply_to_post_number: Some(3),
                    raw: None,
                    created_at: String::new(),
                },
                ReadonlyPostSnapshot {
                    id: 12,
                    topic_id: Some(500),
                    post_number: 12,
                    user_id: Some(42),
                    username: "alice".into(),
                    reply_to_post_number: Some(3),
                    raw: None,
                    created_at: String::new(),
                },
            ],
        };
        let candidates = super::select_candidate_post_ids_for_reconcile(
            &stream,
            Some(10),
            Some(10),
            Some(42),
            Some("alice"),
        );
        // 排除了明确属于他人的 11，保留同作者 12 与缺元数据的 13
        assert_eq!(candidates, vec![12, 13]);

        // 完全匹配：作者 ID + reply_to + 归一化 raw
        let exact_match = ReadonlyPostSnapshot {
            id: 12,
            topic_id: Some(500),
            post_number: 12,
            user_id: Some(42),
            username: "Alice".into(),
            reply_to_post_number: Some(3),
            raw: Some("第一行内容\n\n第二行正文\n".into()),
            created_at: String::new(),
        };
        assert!(super::matches_uncertain_reply_candidate(
            Some(42),
            Some("alice"),
            500,
            Some(3),
            raw_submitted,
            Some(10),
            &exact_match,
        ));

        // 仅前缀相同、或者 reply_to 不同、或者楼层早于 pre_submit、或者作者 ID 不同均必须拒绝
        let mut wrong_raw = exact_match.clone();
        wrong_raw.raw = Some("第一行内容\n\n第二行正文补充".into());
        assert!(!super::matches_uncertain_reply_candidate(
            Some(42),
            Some("alice"),
            500,
            Some(3),
            raw_submitted,
            Some(10),
            &wrong_raw,
        ));

        let mut wrong_reply_to = exact_match.clone();
        wrong_reply_to.reply_to_post_number = Some(4);
        assert!(!super::matches_uncertain_reply_candidate(
            Some(42),
            Some("alice"),
            500,
            Some(3),
            raw_submitted,
            Some(10),
            &wrong_reply_to,
        ));

        let mut wrong_author = exact_match.clone();
        wrong_author.user_id = Some(88);
        assert!(!super::matches_uncertain_reply_candidate(
            Some(42),
            Some("alice"),
            500,
            Some(3),
            raw_submitted,
            Some(10),
            &wrong_author,
        ));
    }

    #[test]
    fn deeplink_account_verification_and_safe_notification_read_sync() {
        use linuxdo_core::ForumSite;
        use linuxdo_discourse::{CurrentUser, NotificationAlertPayload, NotificationItem};

        let user_42 = CurrentUser {
            id: 42,
            username: "alice".into(),
            name: None,
            avatar_template: String::new(),
            trust_level: 2,
            unread_notifications: 3,
            unread_high_priority_notifications: 0,
            gamification_score: None,
        };

        // 1. 账号校验：未登录/跨账号越权必须阻止，同账号放行
        assert!(super::verify_deeplink_account_access(Some(42), None, false).is_err());
        assert!(super::verify_deeplink_account_access(None, None, true).is_err());
        assert!(super::verify_deeplink_account_access(Some(99), Some(&user_42), false).is_err());
        assert!(super::verify_deeplink_account_access(Some(42), Some(&user_42), true).is_ok());
        assert!(super::verify_deeplink_account_access(None, Some(&user_42), false).is_ok());

        // 2. 不信任自报 notification_id：必须经过当前账号通知列表核验归属与 topic_id 一致性
        let mut items = vec![
            NotificationItem {
                id: 7001,
                notification_type: 2,
                read: false,
                created_at: String::new(),
                topic_id: Some(888),
                post_number: Some(5),
                slug: None,
                topic_title: Some("目标帖子".into()),
                acting_username: Some("bob".into()),
                avatar_url: None,
                excerpt: None,
            },
            NotificationItem {
                id: 7002,
                notification_type: 1,
                read: false,
                created_at: String::new(),
                topic_id: Some(888),
                post_number: Some(5),
                slug: None,
                topic_title: Some("目标帖子".into()),
                acting_username: Some("carol".into()),
                avatar_url: None,
                excerpt: None,
            },
            NotificationItem {
                id: 7003,
                notification_type: 2,
                read: false,
                created_at: String::new(),
                topic_id: Some(999),
                post_number: Some(1),
                slug: None,
                topic_title: Some("其他帖子".into()),
                acting_username: Some("dave".into()),
                avatar_url: None,
                excerpt: None,
            },
        ];

        // 伪造的 notification_id=999999 或张冠李戴的 topic_id=123 均拒绝
        assert!(
            super::verify_notification_item_for_deeplink(&items, 999_999, Some(888), Some(5))
                .is_none()
        );
        assert!(
            super::verify_notification_item_for_deeplink(&items, 7001, Some(123), Some(5))
                .is_none()
        );

        // 核验通过：仅精确标读核验命中的单条通知（7001 = 1 条），绝不搭车误标同楼他人通知 7002 或其他帖 7003
        let verified =
            super::verify_notification_item_for_deeplink(&items, 7001, Some(888), Some(5))
                .expect("should verify matching notification");
        let mark_ids = super::plan_verified_notifications_mark_read(&items, verified);
        assert_eq!(mark_ids, vec![7001]);
        let newly_read = super::apply_marked_notifications_to_items(&mut items, &mark_ids);
        assert_eq!(newly_read, 1);
        assert!(items[0].read);
        assert!(!items[1].read);
        assert!(!items[2].read);

        // 3. /notification-alert 协议 Toast 构造：无 topic_id/notification_id 时兜底到面板 deeplink
        let alert_payload = NotificationAlertPayload {
            notification_type: Some(2),
            topic_id: Some(888),
            post_id: None,
            post_number: Some(5),
            topic_title: Some("测试话题".into()),
            excerpt: Some("回复了你".into()),
            username: Some("bob".into()),
            post_url: None,
            notification_id: Some(7001),
        };
        let (title, body, uri) = super::build_alert_toast_content(
            ForumSite::LinuxDo,
            "https://linux.do",
            &alert_payload,
            Some(42),
        );
        assert!(title.contains("测试话题"));
        assert!(body.contains("@bob: 回复了你"));
        assert_eq!(
            uri.as_deref(),
            Some("linuxdo-desktop://open?site=linuxdo&topic_id=888&post_number=5&notification_id=7001&account_user_id=42")
        );

        let fallback_payload = NotificationAlertPayload::default();
        let (_, _, panel_uri) = super::build_alert_toast_content(
            ForumSite::IdcFlare,
            "https://idcflare.com",
            &fallback_payload,
            Some(42),
        );
        assert_eq!(
            panel_uri.as_deref(),
            Some("linuxdo-desktop://notifications?site=idcflare&account_user_id=42")
        );
    }

    #[test]
    fn partial_refresh_preserves_trusted_created_by_and_uncollapses_nested_ancestors() {
        use std::collections::HashSet;
        use linuxdo_discourse::{TopicDetailData, TopicPost};

        let mut target = TopicDetailData {
            id: 10,
            title: "原标题".into(),
            slug: "orig".into(),
            category_id: 1,
            posts_count: 20,
            last_read_post_number: Some(5),
            highest_post_number: 20,
            views: 10,
            like_count: 1,
            participant_count: 1,
            participants: vec![],
            created_by_user_id: Some(100),
            created_by_username: Some("real_op".into()),
            created_by_name: Some("Real OP".into()),
            notification_level: 1,
            bookmarked: false,
            bookmark_id: None,
            draft_sequence: 0,
            created_at: String::new(),
            last_posted_at: String::new(),
            closed: false,
            archived: false,
            has_accepted_answer: false,
            tags: vec![],
            stream_post_ids: vec![1, 2],
            posts: vec![],
        };
        let mut partial = target.clone();
        partial.posts_count = 25;
        partial.highest_post_number = 25;
        partial.created_by_user_id = None;
        partial.created_by_username = Some("   ".into());
        partial.created_by_name = None;

        super::merge_topic_detail_metadata(&mut target, &partial);
        assert_eq!(target.posts_count, 25);
        assert_eq!(target.created_by_user_id, Some(100));
        assert_eq!(target.created_by_username.as_deref(), Some("real_op"));
        assert_eq!(target.created_by_name.as_deref(), Some("Real OP"));

        let mk = |id: u64, no: u32, reply_to: Option<u32>| {
            super::build_rendered_post(
                TopicPost {
                    id,
                    post_number: no,
                    post_type: 1,
                    user_id: None,
                    username: "u".into(),
                    name: None,
                    avatar_url: None,
                    cooked: "<p>p</p>".into(),
                    created_at: String::new(),
                    updated_at: String::new(),
                    like_count: 0,
                    liked: false,
                    bookmarked: false,
                    bookmark_id: None,
                    reactions: vec![],
                    current_user_reaction: None,
                    can_edit: false,
                    version: 1,
                    raw: None,
                    reply_count: 0,
                    reply_to_post_number: reply_to,
                    reply_to_user: None,
                    moderator: false,
                    admin: false,
                    accepted_answer: false,
                    read: false,
                    ios_device_name: None,
                    boosts: vec![],
                    can_boost: false,
                    polls: vec![],
                    polls_votes: std::collections::HashMap::new(),
                },
                super::SITE_ORIGIN,
            )
        };
        let posts = vec![mk(101, 1, None), mk(102, 2, Some(1)), mk(103, 3, Some(2))];
        let mut collapsed: HashSet<u64> = [101, 102].into_iter().collect();
        assert!(super::uncollapse_nested_ancestors_for_post(
            &posts,
            &mut collapsed,
            3
        ));
        assert!(collapsed.is_empty());
    }

    #[test]
    fn composer_submission_target_and_cleanup_isolate_instances_and_newer_edits() {
        use super::{
            ComposerMode, ForumSite, UncertainReconcilePhase, evaluate_post_submit_cleanup,
            submission_matches_composer_target, uncertain_phase_has_confirm_evidence,
        };

        let edit_p10 = ComposerMode::EditPost {
            topic_id: 100,
            post_id: 10,
            post_number: 2,
        };
        let edit_p11 = ComposerMode::EditPost {
            topic_id: 100,
            post_id: 11,
            post_number: 3,
        };
        assert!(submission_matches_composer_target(
            ForumSite::LinuxDo,
            1,
            Some(42),
            &edit_p10,
            Some(7),
            ForumSite::LinuxDo,
            1,
            Some(42),
            &edit_p10,
            9,
        ));
        // 编辑不同 post_id 即使 draft_key 都为空也绝不能混为一谈
        assert!(!submission_matches_composer_target(
            ForumSite::LinuxDo,
            1,
            Some(42),
            &edit_p10,
            Some(7),
            ForumSite::LinuxDo,
            1,
            Some(42),
            &edit_p11,
            9,
        ));
        // 切站或切号绝不匹配
        assert!(!submission_matches_composer_target(
            ForumSite::LinuxDo,
            1,
            Some(42),
            &edit_p10,
            Some(7),
            ForumSite::IdcFlare,
            1,
            Some(42),
            &edit_p10,
            7,
        ));
        assert!(!submission_matches_composer_target(
            ForumSite::LinuxDo,
            1,
            Some(42),
            &edit_p10,
            Some(7),
            ForumSite::LinuxDo,
            2,
            Some(99),
            &edit_p10,
            7,
        ));

        let reply_mode = ComposerMode::Reply {
            topic_id: 100,
            topic_title: "t".into(),
            reply_to_post_number: None,
            reply_to_username: None,
        };
        // 原实例、原提交 ID 与原内容版本一致时：允许清理云端草稿并关闭编辑器
        assert_eq!(
            evaluate_post_submit_cleanup(
                true,
                Some(55),
                55,
                &reply_mode,
                "topic_100",
                Some(3),
                8,
                Some((3, 8, Some(8), "topic_100")),
            ),
            (true, true)
        );
        // 用户在提交后继续编辑（content_ver=9 > 8）：既不删云端草稿也不关闭编辑器
        assert_eq!(
            evaluate_post_submit_cleanup(
                true,
                Some(55),
                55,
                &reply_mode,
                "topic_100",
                Some(3),
                8,
                Some((3, 9, Some(8), "topic_100")),
            ),
            (false, false)
        );
        // 编辑器已切走写别的话题草稿时：只清旧提交自己的云端草稿，绝不关闭当前新编辑器
        assert_eq!(
            evaluate_post_submit_cleanup(
                true,
                Some(55),
                55,
                &reply_mode,
                "topic_100",
                Some(3),
                8,
                Some((4, 1, None, "topic_200")),
            ),
            (true, false)
        );
        // 编辑帖（无草稿 key）不触发云端草稿删除
        assert_eq!(
            evaluate_post_submit_cleanup(
                true,
                Some(56),
                56,
                &edit_p10,
                "",
                Some(3),
                8,
                Some((3, 8, None, "")),
            ),
            (false, true)
        );

        assert!(!uncertain_phase_has_confirm_evidence(
            &UncertainReconcilePhase::Idle
        ));
        assert!(!uncertain_phase_has_confirm_evidence(
            &UncertainReconcilePhase::Checking
        ));
        assert!(!uncertain_phase_has_confirm_evidence(
            &UncertainReconcilePhase::NotFoundYet
        ));
        assert!(!uncertain_phase_has_confirm_evidence(
            &UncertainReconcilePhase::FoundMultipleReplies { count: 2 }
        ));
        assert!(!uncertain_phase_has_confirm_evidence(
            &UncertainReconcilePhase::CheckFailed("timeout".into())
        ));
        assert!(!uncertain_phase_has_confirm_evidence(
            &UncertainReconcilePhase::EditVerified {
                topic_id: 1,
                post_id: 2,
                post_number: 3,
                matches_submitted: false,
            }
        ));
        assert!(uncertain_phase_has_confirm_evidence(
            &UncertainReconcilePhase::FoundUniqueReply {
                topic_id: 1,
                post_id: 2,
                post_number: 3,
            }
        ));
        assert!(uncertain_phase_has_confirm_evidence(
            &UncertainReconcilePhase::EditVerified {
                topic_id: 1,
                post_id: 2,
                post_number: 3,
                matches_submitted: true,
            }
        ));
    }

    #[test]
    fn jump_window_switches_contiguous_range_without_internal_gap() {
        use linuxdo_discourse::{TopicDetailData, TopicPost};

        let mk_post = |no: u32| TopicPost {
            id: 1000 + no as u64,
            post_number: no,
            post_type: 1,
            user_id: Some(1),
            username: "op".into(),
            name: None,
            avatar_url: None,
            cooked: format!("<p>#{no}</p>"),
            created_at: String::new(),
            updated_at: String::new(),
            like_count: 0,
            liked: false,
            bookmarked: false,
            bookmark_id: None,
            reactions: vec![],
            current_user_reaction: None,
            can_edit: false,
            version: 1,
            raw: None,
            reply_count: 0,
            reply_to_post_number: None,
            reply_to_user: None,
            moderator: false,
            admin: false,
            accepted_answer: false,
            read: false,
            ios_device_name: None,
            boosts: vec![],
            can_boost: false,
            polls: vec![],
            polls_votes: std::collections::HashMap::new(),
        };
        let stream: Vec<u64> = (1..=30).map(|n| 1000 + n as u64).collect();
        let make_detail = |range: std::ops::RangeInclusive<u32>| TopicDetailData {
            id: 77,
            title: "长帖".into(),
            slug: "long".into(),
            category_id: 1,
            posts_count: 30,
            last_read_post_number: Some(1),
            highest_post_number: 30,
            views: 10,
            like_count: 0,
            participant_count: 1,
            participants: vec![],
            created_by_user_id: Some(1),
            created_by_username: Some("op".into()),
            created_by_name: None,
            notification_level: 1,
            bookmarked: false,
            bookmark_id: None,
            draft_sequence: 0,
            created_at: String::new(),
            last_posted_at: String::new(),
            closed: false,
            archived: false,
            has_accepted_answer: false,
            tags: vec![],
            stream_post_ids: stream.clone(),
            posts: range.map(mk_post).collect(),
        };

        let mut active = super::ActiveTopicDetail::from_data(make_detail(1..=10), super::SITE_ORIGIN);
        assert_eq!(active.earlier_remaining_count(), 0);
        assert_eq!(active.later_remaining_count(), 20);
        assert!(!active.has_internal_stream_gap());
        assert!(!active.is_stream_fully_loaded());

        // 跨越中间 11..=20 跳至尾楼窗口 21..=30：应切换到连续窗口 21..=30，不形成中空断层
        active.apply_jump_window(make_detail(21..=30), super::SITE_ORIGIN);
        assert!(!active.has_internal_stream_gap());
        assert_eq!(active.earlier_remaining_count(), 20);
        assert_eq!(active.later_remaining_count(), 0);
        assert_eq!(
            active
                .rendered_posts
                .iter()
                .map(|r| r.post.post_number)
                .collect::<Vec<_>>(),
            (21..=30).collect::<Vec<_>>()
        );

        // 相邻/重叠窗口（16..=25）应安全合并为连续区段 16..=30
        active.apply_jump_window(make_detail(16..=25), super::SITE_ORIGIN);
        assert!(!active.has_internal_stream_gap());
        assert_eq!(active.earlier_remaining_count(), 15);
        assert_eq!(active.later_remaining_count(), 0);
    }

    #[test]
    fn message_bus_session_match_blocks_cross_site_epoch_and_user_mismatch() {
        use super::{ForumSite, message_bus_event_matches_session};
        use linuxdo_discourse::MessageBusEvent;

        let ev = MessageBusEvent {
            channel: "/notification/42".into(),
            message_id: 1,
            data: serde_json::json!({}),
            site_origin: "HTTPS://linux.do/".into(),
            user_id: Some(42),
            session_epoch: 5,
        };
        assert!(message_bus_event_matches_session(
            &ev,
            ForumSite::LinuxDo,
            5,
            Some(42),
        ));
        assert!(!message_bus_event_matches_session(
            &ev,
            ForumSite::IdcFlare,
            5,
            Some(42),
        ));
        assert!(!message_bus_event_matches_session(
            &ev,
            ForumSite::LinuxDo,
            6,
            Some(42),
        ));
        assert!(!message_bus_event_matches_session(
            &ev,
            ForumSite::LinuxDo,
            5,
            Some(43),
        ));
        assert!(!message_bus_event_matches_session(
            &ev,
            ForumSite::LinuxDo,
            5,
            None,
        ));
    }

    #[test]
    fn alert_toast_never_guesses_missing_notification_id() {
        use linuxdo_core::ForumSite;
        use linuxdo_discourse::NotificationAlertPayload;

        let missing_nid_payload = NotificationAlertPayload {
            notification_type: Some(2),
            topic_id: Some(888),
            post_id: Some(9901),
            post_number: Some(5),
            topic_title: Some("测试话题".into()),
            excerpt: Some("回复了你".into()),
            username: Some("bob".into()),
            post_url: None,
            notification_id: None,
        };
        let (_, _, nav_only_uri) = super::build_alert_toast_content(
            ForumSite::LinuxDo,
            "https://linux.do",
            &missing_nid_payload,
            Some(42),
        );
        assert_eq!(
            nav_only_uri.as_deref(),
            Some("linuxdo-desktop://open?site=linuxdo&topic_id=888&post_number=5&account_user_id=42")
        );

        let with_nid_payload = NotificationAlertPayload {
            notification_id: Some(7001),
            ..missing_nid_payload
        };
        let (_, _, with_nid_uri) = super::build_alert_toast_content(
            ForumSite::LinuxDo,
            "https://linux.do",
            &with_nid_payload,
            Some(42),
        );
        assert_eq!(
            with_nid_uri.as_deref(),
            Some("linuxdo-desktop://open?site=linuxdo&topic_id=888&post_number=5&notification_id=7001&account_user_id=42")
        );
    }

    #[test]
    fn bootstrap_session_outcome_preserves_pending_on_rate_limit_and_cf_independent_of_topics() {
        use super::{BootstrapSessionResolution, classify_bootstrap_session_outcome};
        use linuxdo_discourse::{CurrentUser, DiscourseError};

        let user = CurrentUser {
            id: 42,
            username: "neo".into(),
            name: None,
            avatar_template: String::new(),
            trust_level: 3,
            unread_notifications: 0,
            unread_high_priority_notifications: 0,
            gamification_score: None,
        };
        assert_eq!(
            classify_bootstrap_session_outcome(true, &Ok(Some(user.clone())), true, Some(10)),
            BootstrapSessionResolution::Confirmed(user)
        );
        assert_eq!(
            classify_bootstrap_session_outcome(
                true,
                &Err(DiscourseError::RateLimited {
                    retry_after_secs: Some(12)
                }),
                true,
                Some(12),
            ),
            BootstrapSessionResolution::PendingVerification {
                retry_after_secs: Some(12),
                transient_error: false,
            }
        );
        assert_eq!(
            classify_bootstrap_session_outcome(
                true,
                &Err(DiscourseError::CfChallenge {
                    url: "https://linux.do".into(),
                    status: 403,
                }),
                true,
                None,
            ),
            BootstrapSessionResolution::PendingVerification {
                retry_after_secs: None,
                transient_error: false,
            }
        );
        assert_eq!(
            classify_bootstrap_session_outcome(true, &Ok(None), true, Some(5)),
            BootstrapSessionResolution::PendingVerification {
                retry_after_secs: Some(5),
                transient_error: false,
            }
        );
        assert_eq!(
            classify_bootstrap_session_outcome(true, &Ok(None), false, None),
            BootstrapSessionResolution::DefinitivelyLoggedOut {
                show_expired_notice: true,
            }
        );
        assert_eq!(
            classify_bootstrap_session_outcome(
                true,
                &Err(DiscourseError::Unauthorized),
                false,
                None,
            ),
            BootstrapSessionResolution::DefinitivelyLoggedOut {
                show_expired_notice: true,
            }
        );
        assert_eq!(
            classify_bootstrap_session_outcome(
                true,
                &Err(DiscourseError::Network("timeout".into())),
                false,
                None,
            ),
            BootstrapSessionResolution::PendingVerification {
                retry_after_secs: None,
                transient_error: true,
            }
        );
    }

    #[test]
    fn resend_snapshot_guard_blocks_conflicting_draft_key_and_newer_cloud_draft() {
        use linuxdo_core::ForumSite;
        use linuxdo_discourse::DiscourseClient;

        use super::{
            CloudDraftLedgerEntry, ComposerMode, ComposerState, ComposerSubmissionContext,
            apply_cloud_draft_save_outcome, check_resend_frozen_snapshot_allowed,
            cloud_ledger_allows_delete_draft,
        };

        let ctx = ComposerSubmissionContext {
            submission_id: 101,
            composer_instance_id: Some(7),
            content_version: 3,
            pinned_client: DiscourseClient::new(ForumSite::LinuxDo.base_url())
                .expect("client init"),
            site: ForumSite::LinuxDo,
            session_gen: 1,
            author_user_id: Some(42),
            author_username: Some("neo".into()),
            mode: ComposerMode::Reply {
                topic_id: 100,
                topic_title: "t".into(),
                reply_to_post_number: None,
                reply_to_username: None,
            },
            topic_id: Some(100),
            reply_to_post_number: None,
            title: String::new(),
            tags: vec![],
            selected_category_id: None,
            raw: "hello world".into(),
            pre_submit_last_post_id: Some(500),
            pre_submit_last_post_number: Some(5),
            draft_key: "topic_100".into(),
            draft_sequence: 2,
            submitted_draft_fingerprint: Some("fp-3".into()),
        };
        let matching_ledger = CloudDraftLedgerEntry {
            sequence: 2,
            content_version: 3,
            fingerprint: "fp-3".into(),
            saved_by_instance_id: Some(7),
        };

        // 同实例、同内容版本与同指纹云端草稿时允许重发，且允许删稿
        assert!(
            check_resend_frozen_snapshot_allowed(
                &ctx,
                Some((7, 3, Some(3), "topic_100")),
                Some(&matching_ledger),
                false,
            )
            .is_ok()
        );
        assert!(cloud_ledger_allows_delete_draft(&ctx, Some(&matching_ledger)));

        // 在飞草稿保存、同一草稿键下更新的本地版本或脱离当前实例的他实例云稿均禁止重发与删稿
        assert!(
            check_resend_frozen_snapshot_allowed(
                &ctx,
                Some((7, 3, Some(3), "topic_100")),
                Some(&matching_ledger),
                true,
            )
            .is_err()
        );
        assert!(
            check_resend_frozen_snapshot_allowed(
                &ctx,
                Some((7, 4, Some(4), "topic_100")),
                None,
                false,
            )
            .is_err()
        );
        assert!(
            check_resend_frozen_snapshot_allowed(
                &ctx,
                Some((8, 3, Some(3), "topic_100")),
                None,
                false,
            )
            .is_err()
        );
        assert!(
            check_resend_frozen_snapshot_allowed(
                &ctx,
                Some((7, 3, Some(5), "topic_100")),
                None,
                false,
            )
            .is_err()
        );
        let detached_other_inst = CloudDraftLedgerEntry {
            sequence: 3,
            content_version: 4,
            fingerprint: "fp-4".into(),
            saved_by_instance_id: Some(99),
        };
        assert!(
            check_resend_frozen_snapshot_allowed(&ctx, None, Some(&detached_other_inst), false)
                .is_err()
        );
        assert!(!cloud_ledger_allows_delete_draft(&ctx, Some(&detached_other_inst)));

        let same_inst_other_fp = CloudDraftLedgerEntry {
            sequence: 2,
            content_version: 3,
            fingerprint: "fp-other".into(),
            saved_by_instance_id: Some(7),
        };
        assert!(
            check_resend_frozen_snapshot_allowed(&ctx, None, Some(&same_inst_other_fp), false)
                .is_err()
        );
        assert!(!cloud_ledger_allows_delete_draft(&ctx, Some(&same_inst_other_fp)));

        // 不同草稿键下允许重发；EditPost 也不受该草稿键互斥限制
        assert!(
            check_resend_frozen_snapshot_allowed(
                &ctx,
                Some((8, 9, Some(9), "topic_200")),
                Some(&matching_ledger),
                false,
            )
            .is_ok()
        );
        let mut edit_ctx = ctx;
        edit_ctx.mode = ComposerMode::EditPost {
            topic_id: 100,
            post_id: 500,
            post_number: 5,
        };
        assert!(
            check_resend_frozen_snapshot_allowed(
                &edit_ctx,
                Some((8, 9, Some(9), "topic_100")),
                Some(&detached_other_inst),
                false,
            )
            .is_ok()
        );

        // 验证防抖与草稿序号推进解耦：输入推进到新版本后旧保存回包仍推进 draft_sequence，但不误标已保存
        let mut comp = ComposerState {
            instance_id: 7,
            content_version: 5,
            draft_saved_content_version: None,
            mode: ComposerMode::NewTopic,
            preview_mode: false,
            submitting: false,
            draft_key: "new_topic".into(),
            draft_sequence: 1,
            draft_conflict: true,
            draft_status: None,
            selected_category_id: None,
            uploading_count: 0,
            emoji_picker_open: false,
            autocomplete: None,
            autocomplete_req_gen: 0,
        };
        let exact = apply_cloud_draft_save_outcome(&mut comp, 7, "new_topic", 4, 2, false);
        assert!(!exact);
        assert_eq!(comp.draft_sequence, 2);
        assert_eq!(comp.draft_saved_content_version, None);
        assert!(!comp.draft_conflict);

        let exact2 = apply_cloud_draft_save_outcome(&mut comp, 7, "new_topic", 5, 3, true);
        assert!(exact2);
        assert_eq!(comp.draft_sequence, 3);
        assert_eq!(comp.draft_saved_content_version, Some(5));
    }

    #[test]
    fn background_tail_sync_preserves_contiguous_window_without_middle_gap() {
        use linuxdo_discourse::{TopicDetailData, TopicPost};

        let mk_post = |no: u32| TopicPost {
            id: 1000 + no as u64,
            post_number: no,
            post_type: 1,
            user_id: Some(1),
            username: "op".into(),
            name: None,
            avatar_url: None,
            cooked: format!("<p>#{no}</p>"),
            created_at: String::new(),
            updated_at: String::new(),
            like_count: 0,
            liked: false,
            bookmarked: false,
            bookmark_id: None,
            reactions: vec![],
            current_user_reaction: None,
            can_edit: false,
            version: 1,
            raw: None,
            reply_count: 0,
            reply_to_post_number: None,
            reply_to_user: None,
            moderator: false,
            admin: false,
            accepted_answer: false,
            read: false,
            ios_device_name: None,
            boosts: vec![],
            can_boost: false,
            polls: vec![],
            polls_votes: std::collections::HashMap::new(),
        };
        let make_detail = |range: std::ops::RangeInclusive<u32>, total: u32| TopicDetailData {
            id: 88,
            title: "长帖同步".into(),
            slug: "tail-sync".into(),
            category_id: 1,
            posts_count: total,
            last_read_post_number: Some(1),
            highest_post_number: total,
            views: 10,
            like_count: 0,
            participant_count: 1,
            participants: vec![],
            created_by_user_id: Some(1),
            created_by_username: Some("op".into()),
            created_by_name: None,
            notification_level: 1,
            bookmarked: false,
            bookmark_id: None,
            draft_sequence: 0,
            created_at: String::new(),
            last_posted_at: String::new(),
            closed: false,
            archived: false,
            has_accepted_answer: false,
            tags: vec![],
            stream_post_ids: (1..=total).map(|n| 1000 + n as u64).collect(),
            posts: range.map(mk_post).collect(),
        };

        let mut active =
            super::ActiveTopicDetail::from_data(make_detail(1..=10, 20), super::SITE_ORIGIN);
        // 跨越中间 11..=14 的尾窗：仅刷新流元数据与总数，绝不在已载楼层中留下空洞
        let added_gap = active.apply_background_tail_sync(&make_detail(15..=25, 25), super::SITE_ORIGIN);
        assert_eq!(added_gap, 0);
        assert!(!active.has_internal_stream_gap());
        assert_eq!(active.data.posts_count, 25);
        assert_eq!(active.data.highest_post_number, 25);
        assert_eq!(active.rendered_posts.len(), 10);

        // 与当前窗口连续/重叠的增量窗口：正常拼接且仍无内部空洞
        let added_adj = active.apply_background_tail_sync(&make_detail(9..=14, 25), super::SITE_ORIGIN);
        assert_eq!(added_adj, 4);
        assert!(!active.has_internal_stream_gap());
        assert_eq!(
            active
                .rendered_posts
                .iter()
                .map(|r| r.post.post_number)
                .collect::<Vec<_>>(),
            (1..=14).collect::<Vec<_>>()
        );
    }

    #[test]
    fn realtime_posts_batch_preserves_contiguous_tail_and_blocks_mid_stream_holes() {
        use linuxdo_discourse::{TopicDetailData, TopicPost};

        let mk_post = |no: u32, cooked: &str| TopicPost {
            id: 2000 + no as u64,
            post_number: no,
            post_type: 1,
            user_id: Some(42),
            username: "neo".into(),
            name: None,
            avatar_url: None,
            cooked: cooked.into(),
            created_at: String::new(),
            updated_at: String::new(),
            like_count: 0,
            liked: false,
            bookmarked: false,
            bookmark_id: None,
            reactions: vec![],
            current_user_reaction: None,
            can_edit: false,
            version: 1,
            raw: None,
            reply_count: 0,
            reply_to_post_number: None,
            reply_to_user: None,
            moderator: false,
            admin: false,
            accepted_answer: false,
            read: false,
            ios_device_name: None,
            can_boost: false,
            boosts: vec![],
            polls: vec![],
            polls_votes: std::collections::HashMap::new(),
        };

        // 1. 当前窗口未到达尾楼（later_remaining_count > 0）时，收到新尾楼绝不强行插入制造空洞
        let detail_with_later = TopicDetailData {
            id: 77,
            title: "t".into(),
            slug: "t".into(),
            category_id: 1,
            posts_count: 4,
            last_read_post_number: None,
            highest_post_number: 4,
            views: 0,
            like_count: 0,
            participant_count: 1,
            participants: vec![],
            created_by_user_id: None,
            created_by_username: None,
            created_by_name: None,
            notification_level: 1,
            bookmarked: false,
            bookmark_id: None,
            draft_sequence: 0,
            created_at: String::new(),
            last_posted_at: String::new(),
            closed: false,
            archived: false,
            has_accepted_answer: false,
            tags: vec![],
            stream_post_ids: vec![2001, 2002, 2003, 2004],
            posts: vec![mk_post(1, "p1"), mk_post(2, "p2")],
        };
        let mut active_mid = super::ActiveTopicDetail::from_data(detail_with_later, "https://linux.do");
        let (applied_mid, inserted_new_mid) =
            active_mid.apply_realtime_posts_batch(vec![mk_post(5, "p5")], true, "https://linux.do");
        assert_eq!(applied_mid, 0);
        assert!(!inserted_new_mid);
        assert_eq!(active_mid.rendered_posts.len(), 2);
        assert!(!active_mid.has_internal_stream_gap());
        assert!(active_mid.data.highest_post_number >= 5);

        // 2. 已位于真实帖尾且连续时平滑插入新回复；已有楼层 revised 就地刷新
        let detail_at_tail = TopicDetailData {
            id: 78,
            title: "t2".into(),
            slug: "t2".into(),
            category_id: 1,
            posts_count: 2,
            last_read_post_number: None,
            highest_post_number: 2,
            views: 0,
            like_count: 0,
            participant_count: 1,
            participants: vec![],
            created_by_user_id: None,
            created_by_username: None,
            created_by_name: None,
            notification_level: 1,
            bookmarked: false,
            bookmark_id: None,
            draft_sequence: 0,
            created_at: String::new(),
            last_posted_at: String::new(),
            closed: false,
            archived: false,
            has_accepted_answer: false,
            tags: vec![],
            stream_post_ids: vec![2001, 2002],
            posts: vec![mk_post(1, "p1"), mk_post(2, "p2")],
        };
        let mut active_tail = super::ActiveTopicDetail::from_data(detail_at_tail, "https://linux.do");
        let (applied_tail, inserted_new_tail) = active_tail.apply_realtime_posts_batch(
            vec![mk_post(2, "p2-revised"), mk_post(3, "p3")],
            true,
            "https://linux.do",
        );
        assert_eq!(applied_tail, 2);
        assert!(inserted_new_tail);
        assert_eq!(active_tail.rendered_posts.len(), 3);
        assert!(!active_tail.has_internal_stream_gap());
        assert_eq!(active_tail.data.posts[1].cooked, "p2-revised");

        // 3. 即使在末尾但推送跳号（例如缺少 #4 直接来 #5）时，也禁止跳号插入空洞
        let (applied_jump, inserted_jump) =
            active_tail.apply_realtime_posts_batch(vec![mk_post(5, "p5")], true, "https://linux.do");
        assert_eq!(applied_jump, 0);
        assert!(!inserted_jump);
        assert_eq!(active_tail.rendered_posts.len(), 3);
    }

    #[test]
    fn deeplink_inbox_drains_buffered_uris_on_close_and_rejects_after_shutdown() {
        use super::DeeplinkInbox;

        let (inbox, _wake_rx) = DeeplinkInbox::new();
        assert!(inbox.push("linuxdo-desktop://open?site=linuxdo&topic_id=1".into()));
        assert!(inbox.push("linuxdo-desktop://open?site=linuxdo&topic_id=2".into()));

        let drained = inbox.close_and_drain();
        assert_eq!(drained.len(), 2);
        assert!(!inbox.push("linuxdo-desktop://open?site=linuxdo&topic_id=3".into()));
        assert!(inbox.drain_pending().is_empty());
    }

    #[test]
    fn uncertain_submissions_key_isolates_multiple_pending_targets() {
        use linuxdo_core::ForumSite;

        let k1 = (
            ForumSite::LinuxDo,
            Some(42),
            super::SubmissionTargetKey::Reply { topic_id: 101 },
        );
        let k2 = (
            ForumSite::LinuxDo,
            Some(42),
            super::SubmissionTargetKey::EditPost { post_id: 9001 },
        );
        assert_ne!(k1, k2);
    }

    #[test]
    fn draft_save_precheck_and_settled_sequence_propagation_work() {
        use super::{
            ComposerMode, ComposerState, DraftSavePrecheckOutcome,
            apply_settled_submission_draft_sequence, evaluate_draft_save_precheck,
        };

        // 1. 双向互斥：同一 draft_key 有提交或重发在飞时禁止自动或手动保存
        assert_eq!(
            evaluate_draft_save_precheck(true, false, false, false, true),
            DraftSavePrecheckOutcome::BlockedByInFlightSubmit
        );
        assert_eq!(
            evaluate_draft_save_precheck(true, true, false, true, true),
            DraftSavePrecheckOutcome::BlockedByInFlightSubmit
        );

        // 2. 忙碌排队：已有保存请求在飞时进入 QueueBusyResave，不丢弃后续编辑
        assert_eq!(
            evaluate_draft_save_precheck(false, true, false, false, true),
            DraftSavePrecheckOutcome::QueueBusyResave
        );
        assert_eq!(
            evaluate_draft_save_precheck(false, true, false, true, false),
            DraftSavePrecheckOutcome::QueueBusyResave
        );

        // 3. 关闭自动保存时仅强保存放行
        assert_eq!(
            evaluate_draft_save_precheck(false, false, false, false, false),
            DraftSavePrecheckOutcome::Disabled
        );
        assert_eq!(
            evaluate_draft_save_precheck(false, false, false, true, false),
            DraftSavePrecheckOutcome::Proceed
        );

        // 4. 重发/发布结算序号广播：即使另一实例编辑器重新打开同一 draft_key 也须同步推进 seq
        let mut other_inst_comp = ComposerState {
            instance_id: 99,
            content_version: 2,
            draft_saved_content_version: Some(2),
            mode: ComposerMode::Reply {
                topic_id: 777,
                topic_title: "t".into(),
                reply_to_post_number: None,
                reply_to_username: None,
            },
            preview_mode: false,
            submitting: false,
            draft_key: "topic_777".into(),
            draft_sequence: 3,
            draft_conflict: true,
            draft_status: Some("old".into()),
            selected_category_id: None,
            uploading_count: 0,
            emoji_picker_open: false,
            autocomplete: None,
            autocomplete_req_gen: 0,
        };
        assert!(apply_settled_submission_draft_sequence(
            &mut other_inst_comp,
            "topic_777",
            Some(12),
            8,
            false,
            Some("new hint"),
        ));
        assert_eq!(other_inst_comp.draft_sequence, 8);
        assert!(!other_inst_comp.draft_conflict);
        assert_eq!(other_inst_comp.draft_saved_content_version, Some(2));
        assert_eq!(other_inst_comp.draft_status.as_deref(), Some("old"));

        // 同实例保留后续编辑时同步推进 seq、失效旧保存版本并更新状态提示
        assert!(apply_settled_submission_draft_sequence(
            &mut other_inst_comp,
            "topic_777",
            Some(99),
            10,
            true,
            Some("settled hint"),
        ));
        assert_eq!(other_inst_comp.draft_sequence, 10);
        assert_eq!(other_inst_comp.draft_saved_content_version, None);
        assert_eq!(
            other_inst_comp.draft_status.as_deref(),
            Some("settled hint")
        );
    }

    #[test]
    fn realtime_gap_tracks_pending_tail_and_recovers_on_sync() {
        use linuxdo_discourse::{TopicDetailData, TopicPost};

        let mk_post = |no: u32, cooked: &str| TopicPost {
            id: 3000 + u64::from(no),
            post_number: no,
            post_type: 1,
            user_id: Some(42),
            username: "u".into(),
            name: None,
            avatar_url: None,
            cooked: cooked.into(),
            created_at: String::new(),
            updated_at: String::new(),
            like_count: 0,
            liked: false,
            bookmarked: false,
            bookmark_id: None,
            reactions: vec![],
            current_user_reaction: None,
            can_edit: false,
            version: 1,
            raw: None,
            reply_count: 0,
            reply_to_post_number: None,
            reply_to_user: None,
            moderator: false,
            admin: false,
            accepted_answer: false,
            read: false,
            ios_device_name: None,
            can_boost: false,
            boosts: vec![],
            polls: vec![],
            polls_votes: std::collections::HashMap::new(),
        };

        let base = TopicDetailData {
            id: 88,
            title: "t".into(),
            slug: "t".into(),
            category_id: 1,
            posts_count: 3,
            last_read_post_number: None,
            highest_post_number: 3,
            views: 0,
            like_count: 0,
            participant_count: 1,
            participants: vec![],
            created_by_user_id: None,
            created_by_username: None,
            created_by_name: None,
            notification_level: 1,
            bookmarked: false,
            bookmark_id: None,
            draft_sequence: 0,
            created_at: String::new(),
            last_posted_at: String::new(),
            closed: false,
            archived: false,
            has_accepted_answer: false,
            tags: vec![],
            stream_post_ids: vec![3001, 3002, 3003],
            posts: vec![mk_post(1, "p1"), mk_post(2, "p2"), mk_post(3, "p3")],
        };

        let mut active = super::ActiveTopicDetail::from_data(base, "https://linux.do");
        assert!(active.is_stream_fully_loaded());

        // 1. 收到跳号 #5：不插入正文，但记录实时未同步尾标，绝不误报已全载
        let (applied, inserted) =
            active.apply_realtime_posts_batch(vec![mk_post(5, "p5")], true, "https://linux.do");
        assert_eq!(applied, 0);
        assert!(!inserted);
        assert_eq!(active.pending_realtime_tail_post_number, Some(5));
        assert_eq!(active.later_remaining_count(), 2);
        assert!(!active.is_stream_fully_loaded());

        // 2. 随后连续楼层 #4 抵达时，不被先前升高的 highest_post_number 卡死，正常接续插入
        let (applied4, inserted4) =
            active.apply_realtime_posts_batch(vec![mk_post(4, "p4")], true, "https://linux.do");
        assert_eq!(applied4, 1);
        assert!(inserted4);
        assert_eq!(active.later_remaining_count(), 1);
        assert_eq!(active.pending_realtime_tail_post_number, Some(5));

        // 3. 后台受控流同步拉回完整 stream_post_ids 与尾楼后，自动补齐 #5 并清零未同步标记
        let fresh = TopicDetailData {
            id: 88,
            title: "t".into(),
            slug: "t".into(),
            category_id: 1,
            posts_count: 5,
            last_read_post_number: None,
            highest_post_number: 5,
            views: 0,
            like_count: 0,
            participant_count: 1,
            participants: vec![],
            created_by_user_id: None,
            created_by_username: None,
            created_by_name: None,
            notification_level: 1,
            bookmarked: false,
            bookmark_id: None,
            draft_sequence: 0,
            created_at: String::new(),
            last_posted_at: String::new(),
            closed: false,
            archived: false,
            has_accepted_answer: false,
            tags: vec![],
            stream_post_ids: vec![3001, 3002, 3003, 3004, 3005],
            posts: vec![mk_post(4, "p4"), mk_post(5, "p5")],
        };
        let synced = active.apply_background_tail_sync(&fresh, "https://linux.do");
        assert_eq!(synced, 1);
        assert_eq!(active.pending_realtime_tail_post_number, None);
        assert_eq!(active.later_remaining_count(), 0);
        assert!(active.is_stream_fully_loaded());
    }

    #[test]
    fn chat_and_profile_transient_write_locks_reset_cleanly_on_handoff() {
        use super::{ChatOverlayState, ProfilePanelState};

        let mut chat = ChatOverlayState {
            sending: true,
            thread_sending: true,
            thread_loading: true,
            uploading_count: 2,
            thread_uploading_count: 1,
            channel_membership_in_flight: [42].into_iter().collect(),
            ..Default::default()
        };
        let ep0 = chat.write_epoch;
        chat.reset_transient_write_locks();
        assert_eq!(chat.write_epoch, ep0 + 1);
        assert!(!chat.sending);
        assert!(!chat.thread_sending);
        assert!(!chat.thread_loading);
        assert_eq!(chat.uploading_count, 0);
        assert_eq!(chat.thread_uploading_count, 0);
        assert!(chat.channel_membership_in_flight.is_empty());

        chat.reset_for_handoff();
        assert_eq!(chat.write_epoch, ep0 + 2);

        let mut prof = ProfilePanelState {
            pm_submitting: true,
            group_action_in_flight: [7].into_iter().collect(),
            ..Default::default()
        };
        let pep0 = prof.write_epoch;
        prof.reset_transient_write_locks();
        assert_eq!(prof.write_epoch, pep0 + 1);
        assert!(!prof.pm_submitting);
        assert!(prof.group_action_in_flight.is_empty());

        prof.reset_for_handoff();
        assert_eq!(prof.write_epoch, pep0 + 2);
    }

    #[test]
    fn pinned_write_client_epoch_follows_session_switches() {
        use linuxdo_core::ForumSite;
        use linuxdo_discourse::DiscourseClient;

        let client = DiscourseClient::new(ForumSite::LinuxDo.base_url()).expect("client init");
        let ep0 = client.active_session_epoch();
        let pinned = client.pinned_write_client_for_current_session();
        assert_eq!(pinned.active_session_epoch(), ep0);

        let ep1 = client.bump_session_epoch();
        assert!(ep1 > ep0);
        assert_eq!(client.active_session_epoch(), ep1);

        client.switch_site_origin(ForumSite::IdcFlare.base_url());
        assert!(client.active_session_epoch() > ep1);
    }

    #[test]
    fn pending_cf_retry_preserves_history_nav_intent() {
        use linuxdo_core::ForumSite;

        use super::{
            HistoryNavDirection, HistoryNavIntent, NavSnapshot, PendingTopicNavigationRetry,
            SessionIdentityKey, TopicNavigationOptions, WorkspaceTabKind,
        };

        let intent = HistoryNavIntent {
            direction: HistoryNavDirection::Back,
            target: NavSnapshot {
                tab: WorkspaceTabKind::Topic(55),
                post_number: Some(12),
            },
        };
        let retry = PendingTopicNavigationRetry {
            site: ForumSite::LinuxDo,
            identity: SessionIdentityKey {
                site: ForumSite::LinuxDo,
                session_gen: 3,
                user_id: Some(9),
            },
            nav_gen: 7,
            tabs_reset_gen: 1,
            topic_id: 55,
            options: TopicNavigationOptions {
                explicit_post: Some(18),
                open_as_retained: true,
                history_nav: Some(intent.clone()),
                ..TopicNavigationOptions::default()
            },
        };
        assert_eq!(retry.options.history_nav, Some(intent));
    }
}
