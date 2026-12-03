//! 真实 Discourse REST API HTTP 客户端实现。

use std::{
    borrow::Cow,
    sync::{
        Arc, Mutex, RwLock,
        atomic::{AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};

use chrono::{DateTime, NaiveDateTime, Utc};
use linuxdo_core::credentials::{
    PersistedSession, StoredCookie, eco_slot_key_for_cookie, is_eco_cookie,
};
use serde::Deserialize;
use tracing::{debug, error, info, warn};
use url::Url;
use wreq::{
    Client, Method, Uri,
    header::{
        ACCEPT, ACCEPT_ENCODING, ACCEPT_LANGUAGE, HeaderMap, HeaderValue, LOCATION, ORIGIN,
        OrigHeaderMap, REFERER, USER_AGENT,
    },
};
use wreq_util::{Emulation, Platform, Profile};

use crate::{
    api_models::{
        BookmarkEntry, ChatChannelItem, ChatMessagesPage, ChatSearchPage, CreatePostOutcome,
        CurrentUser, FollowingFeedPage, GlobalSearchResult, GroupDirectoryPage, HashtagCandidate,
        MentionGroupCandidate, MentionUserCandidate, MessageBusEvent, MyChatChannels,
        NotificationListData, PostBoost, PostPoll, PostRevisionDetail, PreloadedHomeSnapshot,
        PreloadedSiteConfig, ReactionToggleResult, SiteInfo, TopPeriod, TopicDetailData,
        TopicFeedFilter, TopicListPage, TopicPost, TrustLevelProgress, UploadResult,
        UserActionItem, UserBadgeItem, UserCardInfo, UserProfile, UserSummaryStats,
        parse_browse_chat_channels_json, parse_chat_messages_json, parse_chat_search_json,
        parse_connect_trust_level_html, parse_create_chat_thread_json, parse_create_post_response,
        parse_current_session_json, parse_following_feed_json, parse_global_search_json,
        parse_groups_json, parse_hashtags_search_json, parse_mention_search_json,
        parse_message_bus_events, parse_my_chat_channels_json, parse_notifications_json,
        parse_poll_only_response_json, parse_poll_vote_response_json, parse_post_boost_json,
        parse_post_replies_json, parse_post_revision_json, parse_post_stream_json,
        parse_preloaded_home_html, parse_preloaded_site_config_html, parse_reaction_toggle_json,
        parse_readonly_post_json, parse_readonly_topic_stream_json, parse_single_post_json,
        parse_site_info_json, parse_topic_detail_json, parse_topic_list_json,
        parse_upload_result_json, parse_user_actions_json, parse_user_badges_json,
        parse_user_bookmarks_json, parse_user_card_json, parse_user_profile_json,
        parse_user_summary_json,
    },
    cf::is_cf_challenge,
    cookie_store::{SequencedCookieMutation, SharedCookieStore},
    error::DiscourseError,
    scheduler::{
        RateLimitConfig, RateLimitScope, RequestPriority, RequestScheduler, SchedulerPermit,
    },
};

pub use crate::api_models::{ReadonlyPostSnapshot, ReadonlyTopicStreamSnapshot};
pub use crate::error::TransportStage;

const DEFAULT_USER_AGENT: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36 Edg/131.0.0.0";
const DEFAULT_ACCEPT_LANGUAGE: &str = "zh-CN,zh;q=0.9,en;q=0.8";
const BROWSER_ACCEPT_ENCODING: &str = "gzip, deflate, br, zstd";
const CSRF_FAILURE_COOLDOWN: Duration = Duration::from_secs(15);
const WRITE_REQUEST_TIMEOUT: Duration = Duration::from_secs(75);
pub const NOTIFICATION_PAGE_SIZE: u32 = 40;

#[derive(Clone)]
struct WriteSyncCommitTarget {
    inner: Arc<ClientInner>,
    sync_ctx: WriteSyncContext,
}

struct CookieScopeContext {
    store: Arc<SharedCookieStore>,
    last_header_seq: Arc<AtomicU64>,
    write_sync_target: Option<WriteSyncCommitTarget>,
}

tokio::task_local! {
    static COOKIE_STORE_OVERRIDE: CookieScopeContext;
}

struct RoutingCookieStore {
    default_store: Arc<SharedCookieStore>,
}

impl wreq::cookie::CookieStore for RoutingCookieStore {
    fn set_cookies(&self, cookie_headers: &mut dyn Iterator<Item = &HeaderValue>, uri: &Uri) {
        if let Ok((store, last_seq, write_sync_target)) = COOKIE_STORE_OVERRIDE.try_with(|ctx| {
            (
                Arc::clone(&ctx.store),
                Arc::clone(&ctx.last_header_seq),
                ctx.write_sync_target.clone(),
            )
        }) {
            let (max_seq, mutations) = store.set_cookies_with_seq_and_mutations(
                cookie_headers,
                uri,
                write_sync_target.is_some(),
            );
            if max_seq > 0 {
                last_seq.fetch_max(max_seq, Ordering::SeqCst);
            }
            if !mutations.is_empty()
                && let Some(target) = write_sync_target
            {
                commit_write_scope_mutations_to_main(&target.inner, &target.sync_ctx, &mutations);
            }
        } else {
            self.default_store.set_cookies(cookie_headers, uri);
        }
    }

    fn cookies(&self, uri: &Uri, version: wreq::Version) -> wreq::cookie::Cookies {
        if let Ok(store) = COOKIE_STORE_OVERRIDE.try_with(|ctx| Arc::clone(&ctx.store)) {
            store.cookies(uri, version)
        } else {
            self.default_store.cookies(uri, version)
        }
    }
}

#[derive(Debug, Clone, Default)]
struct CsrfTokenState {
    token: Option<String>,
    seq: u64,
}

#[derive(Debug, Clone)]
struct WriteSyncContext {
    expected_gen: u64,
    expected_session_epoch: u64,
    expected_origin: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct MediaCdnConfig {
    cdn_url: Option<String>,
    s3_cdn_url: Option<String>,
    s3_base_url: Option<String>,
}

struct PinnedSiteState {
    origin: String,
    cookie_store: Arc<SharedCookieStore>,
    csrf_token: RwLock<CsrfTokenState>,
    csrf_last_failed_at: Mutex<Option<Instant>>,
    media_cdn: RwLock<MediaCdnConfig>,
    user_agent: String,
    accept_language: String,
    write_sync: Option<WriteSyncContext>,
}

struct ClientInner {
    base_url: RwLock<String>,
    http: RwLock<Client>,
    http_no_redirect: RwLock<Client>,
    http_long_poll: RwLock<Client>,
    http_cdn: RwLock<Client>,
    cookie_store: Arc<SharedCookieStore>,
    user_agent: RwLock<String>,
    accept_language: RwLock<String>,
    active_profile: RwLock<Profile>,
    proxy_url: RwLock<Option<String>>,
    csrf_token: RwLock<CsrfTokenState>,
    csrf_last_failed_at: Mutex<Option<Instant>>,
    media_cdn: RwLock<MediaCdnConfig>,
    scheduler: Arc<RequestScheduler>,
    /// 串行化会话/站点切换（`apply_session`/`switch_site_origin`/`clear_session`/`bump_session_epoch`）与快照冻结/即时回写校验，避免并发撕裂与跨号污染。
    session_mutation_lock: Mutex<u64>,
    /// 主客户端实时单调递增会话代次，供冻结写客户端做未切号条件回写校验。
    active_session_epoch: Arc<AtomicU64>,
}

enum RequestPayload {
    Form(Vec<(String, String)>),
    Json(serde_json::Value),
    Multipart {
        fields: Vec<(String, String)>,
        file_field: String,
        filename: String,
        content_type: String,
        bytes: Vec<u8>,
    },
}

/// 线程安全、可廉价 Clone 的 Discourse API 客户端。
#[derive(Clone)]
pub struct DiscourseClient {
    inner: Arc<ClientInner>,
    pinned_site: Option<Arc<PinnedSiteState>>,
}

#[derive(Debug, Deserialize)]
struct CsrfResponse {
    #[serde(default)]
    csrf: String,
}

fn parse_ua_major(ua: &str, token: &str) -> Option<u32> {
    let idx = ua.find(token)?;
    let rest = &ua[idx + token.len()..];
    let digits: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
    if digits.is_empty() {
        None
    } else {
        digits.parse::<u32>().ok()
    }
}

/// 由真实 Chromium/Edge User-Agent 推导出的低熵 Client Hints 请求头。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClientHints {
    pub sec_ch_ua: String,
    pub sec_ch_ua_mobile: &'static str,
    pub sec_ch_ua_platform: &'static str,
}

/// 严格按 Chromium GREASE 规则从真实 UA 主版本号推导 `sec-ch-ua*` 三件套。
pub fn build_client_hints(user_agent: &str) -> Option<ClientHints> {
    let major = parse_ua_major(user_agent, "Chrome/")?;
    let brand = if user_agent.contains("Edg/") {
        "Microsoft Edge"
    } else {
        "Google Chrome"
    };
    const GREASEY_CHARS: [&str; 11] = [" ", "(", ":", "-", ".", "/", ")", ";", "=", "?", "_"];
    const GREASED_VERSIONS: [&str; 3] = ["8", "99", "24"];
    const ORDERS: [[usize; 3]; 6] = [
        [0, 1, 2],
        [0, 2, 1],
        [1, 0, 2],
        [1, 2, 0],
        [2, 0, 1],
        [2, 1, 0],
    ];
    let m = major as usize;
    let greasey_brand = format!(
        "Not{}A{}Brand",
        GREASEY_CHARS[m % GREASEY_CHARS.len()],
        GREASEY_CHARS[(m + 1) % GREASEY_CHARS.len()],
    );
    let greasey_ver = GREASED_VERSIONS[m % GREASED_VERSIONS.len()];
    let order = ORDERS[m % ORDERS.len()];
    let mut slots = [String::new(), String::new(), String::new()];
    slots[order[0]] = format!(r#""{greasey_brand}";v="{greasey_ver}""#);
    slots[order[1]] = format!(r#""Chromium";v="{major}""#);
    slots[order[2]] = format!(r#""{brand}";v="{major}""#);

    let sec_ch_ua_mobile = if user_agent.contains(" Mobile") {
        "?1"
    } else {
        "?0"
    };
    let sec_ch_ua_platform = if user_agent.contains("Windows") {
        r#""Windows""#
    } else if user_agent.contains("Macintosh") {
        r#""macOS""#
    } else if user_agent.contains("Android") {
        r#""Android""#
    } else if user_agent.contains("CrOS") {
        r#""Chrome OS""#
    } else if user_agent.contains("Linux") {
        r#""Linux""#
    } else {
        r#""Windows""#
    };

    Some(ClientHints {
        sec_ch_ua: slots.join(", "),
        sec_ch_ua_mobile,
        sec_ch_ua_platform,
    })
}

/// 构造对齐 Chromium/Edge 网络栈的标准 HTTP/2 请求头排列顺序。
fn build_chromium_orig_headers() -> OrigHeaderMap {
    let mut map = OrigHeaderMap::new();
    for name in [
        "content-length",
        "sec-ch-ua",
        "sec-ch-ua-mobile",
        "sec-ch-ua-platform",
        "upgrade-insecure-requests",
        "user-agent",
        "accept",
        "content-type",
        "x-csrf-token",
        "x-requested-with",
        "discourse-present",
        "discourse-track-view",
        "discourse-track-view-topic-id",
        "x-silence-logger",
        "dont-chunk",
        "x-shared-session-key",
        "origin",
        "sec-fetch-site",
        "sec-fetch-mode",
        "sec-fetch-user",
        "sec-fetch-dest",
        "referer",
        "accept-encoding",
        "accept-language",
        "cookie",
        "priority",
    ] {
        map.insert(name);
    }
    map
}

/// 为请求注入与当前真实浏览器 UA 一致的身份头、`Client Hints`、`Accept-Encoding` 与可选 `priority`。
fn apply_browser_identity_headers(
    mut builder: wreq::RequestBuilder,
    ua: &str,
    accept_lang: &str,
    priority: Option<&'static str>,
) -> wreq::RequestBuilder {
    builder = builder
        .header(USER_AGENT, ua)
        .header(ACCEPT_LANGUAGE, accept_lang)
        .header(ACCEPT_ENCODING, HeaderValue::from_static(BROWSER_ACCEPT_ENCODING));
    if let Some(hints) = build_client_hints(ua) {
        if let Ok(v) = HeaderValue::from_str(&hints.sec_ch_ua) {
            builder = builder.header("sec-ch-ua", v);
        }
        builder = builder
            .header("sec-ch-ua-mobile", HeaderValue::from_static(hints.sec_ch_ua_mobile))
            .header(
                "sec-ch-ua-platform",
                HeaderValue::from_static(hints.sec_ch_ua_platform),
            );
    }
    if let Some(prio) = priority {
        builder = builder.header("priority", HeaderValue::from_static(prio));
    }
    builder
}

fn registrable_domain_key(host: &str) -> Option<String> {
    let clean = host.trim().trim_end_matches('.').to_ascii_lowercase();
    if clean.is_empty() || clean.parse::<std::net::IpAddr>().is_ok() {
        return None;
    }
    let parts: Vec<&str> = clean.split('.').collect();
    if parts.len() <= 2 {
        return Some(clean);
    }
    const SECOND_LEVEL_PUBLIC_SUFFIXES: [&str; 10] = [
        "co", "com", "net", "org", "edu", "gov", "ac", "mil", "ne", "or",
    ];
    let tail_len = if parts.len() >= 3
        && parts[parts.len() - 1].len() == 2
        && SECOND_LEVEL_PUBLIC_SUFFIXES.contains(&parts[parts.len() - 2])
    {
        3
    } else {
        2
    };
    Some(parts[parts.len() - tail_len..].join("."))
}

/// 按 Fetch 规范推导 `Sec-Fetch-Site`（区分同源、同站子域与跨站 CDN/长轮询域名）。
pub(crate) fn compute_sec_fetch_site(target_url: &str, base_url: &str) -> &'static str {
    let Ok(target) = Url::parse(target_url) else {
        return "same-origin";
    };
    let Ok(base) = Url::parse(base_url) else {
        return "same-origin";
    };
    let Some(t_host) = target.host_str().map(str::to_ascii_lowercase) else {
        return "same-origin";
    };
    let Some(b_host) = base.host_str().map(str::to_ascii_lowercase) else {
        return "same-origin";
    };
    if target.scheme().eq_ignore_ascii_case(base.scheme())
        && t_host == b_host
        && target.port_or_known_default() == base.port_or_known_default()
    {
        return "same-origin";
    }
    if target.scheme().eq_ignore_ascii_case(base.scheme())
        && let (Some(tk), Some(bk)) = (
            registrable_domain_key(&t_host),
            registrable_domain_key(&b_host),
        )
        && tk == bk
    {
        return "same-site";
    }
    "cross-site"
}

/// 根据真实浏览器 User-Agent 主版本选择最接近的 BoringSSL + HTTP/2 指纹预设。
pub fn resolve_browser_emulation(user_agent: &str) -> Profile {
    if let Some(v) = parse_ua_major(user_agent, "Edg/") {
        return match v {
            148.. => Profile::Edge148,
            147 => Profile::Edge147,
            146 => Profile::Edge146,
            145 => Profile::Edge145,
            144 => Profile::Edge144,
            143 => Profile::Edge143,
            142 => Profile::Edge142,
            141 => Profile::Edge141,
            140 => Profile::Edge140,
            139 => Profile::Edge139,
            138 => Profile::Edge138,
            137 => Profile::Edge137,
            136 => Profile::Edge136,
            135 => Profile::Edge135,
            134 => Profile::Edge134,
            131..=133 => Profile::Edge131,
            127..=130 => Profile::Edge127,
            122..=126 => Profile::Edge122,
            _ => Profile::Edge101,
        };
    }
    if let Some(v) = parse_ua_major(user_agent, "Chrome/") {
        return match v {
            149.. => Profile::Chrome149,
            148 => Profile::Chrome148,
            147 => Profile::Chrome147,
            146 => Profile::Chrome146,
            145 => Profile::Chrome145,
            144 => Profile::Chrome144,
            143 => Profile::Chrome143,
            142 => Profile::Chrome142,
            141 => Profile::Chrome141,
            140 => Profile::Chrome140,
            139 => Profile::Chrome139,
            138 => Profile::Chrome138,
            137 => Profile::Chrome137,
            136 => Profile::Chrome136,
            135 => Profile::Chrome135,
            134 => Profile::Chrome134,
            133 => Profile::Chrome133,
            132 => Profile::Chrome132,
            131 => Profile::Chrome131,
            130 => Profile::Chrome130,
            129 => Profile::Chrome129,
            128 => Profile::Chrome128,
            127 => Profile::Chrome127,
            126 => Profile::Chrome126,
            124..=125 => Profile::Chrome124,
            123 => Profile::Chrome123,
            120..=122 => Profile::Chrome120,
            _ => Profile::Chrome119,
        };
    }
    Profile::Edge148
}

fn build_emulation_for_profile(profile: Profile) -> Emulation {
    let platform = if cfg!(target_os = "windows") {
        Platform::Windows
    } else if cfg!(target_os = "macos") {
        Platform::MacOS
    } else {
        Platform::Linux
    };
    Emulation::builder()
        .profile(profile)
        .platform(platform)
        .build()
}

fn build_single_client(
    cookie_store: Option<Arc<dyn wreq::cookie::CookieStore>>,
    timeout_secs: u64,
    disable_redirect: bool,
    proxy_url: Option<&str>,
    profile: Profile,
) -> Result<Client, DiscourseError> {
    let mut builder = Client::builder()
        .emulation(build_emulation_for_profile(profile))
        .orig_headers(build_chromium_orig_headers())
        .timeout(Duration::from_secs(timeout_secs))
        .connect_timeout(Duration::from_secs(10));
    if let Some(store) = cookie_store {
        builder = builder.cookie_provider(store);
    }
    if disable_redirect {
        builder = builder.redirect(wreq::redirect::Policy::none());
    } else {
        // wreq 6 默认不跟踪重定向；显式开启有限跳数以确保常规跳转与认证链路正常完成。
        builder = builder.redirect(wreq::redirect::Policy::limited(10));
    }
    if let Some(raw) = proxy_url {
        let trimmed = raw.trim();
        if !trimmed.is_empty() {
            let proxy = wreq::Proxy::all(trimmed)
                .map_err(|e| DiscourseError::Network(format!("代理配置无效: {e}")))?;
            builder = builder.proxy(proxy);
        }
    }
    builder
        .build()
        .map_err(|e| DiscourseError::Network(format!("初始化 HTTP 客户端失败: {e}")))
}

fn build_http_clients(
    cookie_store: &Arc<SharedCookieStore>,
    proxy_url: Option<&str>,
    profile: Profile,
) -> Result<(Client, Client, Client, Client), DiscourseError> {
    let routing_store: Arc<dyn wreq::cookie::CookieStore> = Arc::new(RoutingCookieStore {
        default_store: Arc::clone(cookie_store),
    });
    let http =
        build_single_client(Some(Arc::clone(&routing_store)), 20, false, proxy_url, profile)?;
    let http_no_redirect =
        build_single_client(Some(Arc::clone(&routing_store)), 20, true, proxy_url, profile)?;
    let http_long_poll =
        build_single_client(Some(routing_store), 45, false, proxy_url, profile)?;
    let http_cdn = build_single_client(None, 20, false, proxy_url, profile)?;
    Ok((http, http_no_redirect, http_long_poll, http_cdn))
}

impl DiscourseClient {
    /// 创建针对指定站点根 URL（如 `https://linux.do`）的客户端实例。
    pub fn new(base_url: impl Into<String>) -> anyhow::Result<Self> {
        let base_url = base_url.into().trim_end_matches('/').to_string();
        let cookie_store = Arc::new(SharedCookieStore::new());
        let initial_profile = resolve_browser_emulation(DEFAULT_USER_AGENT);
        let (http, http_no_redirect, http_long_poll, http_cdn) =
            build_http_clients(&cookie_store, None, initial_profile)
                .map_err(|e| anyhow::anyhow!("{e}"))?;

        Ok(Self {
            inner: Arc::new(ClientInner {
                base_url: RwLock::new(base_url),
                http: RwLock::new(http),
                http_no_redirect: RwLock::new(http_no_redirect),
                http_long_poll: RwLock::new(http_long_poll),
                http_cdn: RwLock::new(http_cdn),
                cookie_store,
                user_agent: RwLock::new(DEFAULT_USER_AGENT.to_string()),
                accept_language: RwLock::new(DEFAULT_ACCEPT_LANGUAGE.to_string()),
                active_profile: RwLock::new(initial_profile),
                proxy_url: RwLock::new(None),
                csrf_token: RwLock::new(CsrfTokenState::default()),
                csrf_last_failed_at: Mutex::new(None),
                media_cdn: RwLock::new(MediaCdnConfig::default()),
                scheduler: RequestScheduler::new(RateLimitConfig::default()),
                session_mutation_lock: Mutex::new(0),
                active_session_epoch: Arc::new(AtomicU64::new(0)),
            }),
            pinned_site: None,
        })
    }

    /// 热更新请求并发与滑动窗口速率限制参数。
    pub fn set_rate_limit(&self, config: RateLimitConfig) {
        self.inner.scheduler.update_config(config);
    }

    /// 返回当前生效的请求调度参数。
    pub fn rate_limit_config(&self) -> RateLimitConfig {
        self.inner.scheduler.config()
    }

    /// 标记当前是否正在进行 Cloudflare 校验（过盾中暂停低优先级后台请求）。
    pub fn set_cf_verifying(&self, verifying: bool) {
        self.inner.scheduler.set_cf_verifying(verifying);
    }

    /// 查询当前是否正在进行 Cloudflare 校验。
    pub fn is_cf_verifying(&self) -> bool {
        self.inner.scheduler.is_cf_verifying()
    }

    /// 查询主站作用域当前是否处于过盾校验或 429 限流退避期。
    pub fn is_cf_or_rate_limited(&self) -> bool {
        self.inner.scheduler.is_cf_or_rate_limited()
    }

    /// 查询指定作用域当前是否处于（主站过盾校验或）429 限流退避期。
    pub fn is_cf_or_rate_limited_for_scope(&self, scope: &RateLimitScope) -> bool {
        self.inner
            .scheduler
            .is_cf_or_rate_limited_for_scope(scope)
    }

    /// 查询指定 URL 所属目标作用域是否处于限流退避期。
    pub fn is_cf_or_rate_limited_for_url(&self, url: &str) -> bool {
        self.inner
            .scheduler
            .is_cf_or_rate_limited_for_scope(&self.scope_for_url(url))
    }

    /// 返回主站当前 Cloudflare 429 速率质询剩余冷却时长。
    pub fn cf_rate_challenge_remaining(&self) -> Duration {
        self.inner.scheduler.cf_rate_challenge_remaining()
    }

    /// 返回指定作用域当前 Cloudflare 429 速率质询剩余冷却时长。
    pub fn cf_rate_challenge_remaining_for_scope(&self, scope: &RateLimitScope) -> Duration {
        self.inner
            .scheduler
            .cf_rate_challenge_remaining_for_scope(scope)
    }

    /// 返回指定 URL 所属目标作用域当前 Cloudflare 429 速率质询剩余冷却时长。
    pub fn cf_rate_challenge_remaining_for_url(&self, url: &str) -> Duration {
        self.inner
            .scheduler
            .cf_rate_challenge_remaining_for_scope(&self.scope_for_url(url))
    }

    fn cookie_store(&self) -> &Arc<SharedCookieStore> {
        self.pinned_site
            .as_ref()
            .map(|p| &p.cookie_store)
            .unwrap_or(&self.inner.cookie_store)
    }

    fn csrf_token_lock(&self) -> &RwLock<CsrfTokenState> {
        self.pinned_site
            .as_ref()
            .map(|p| &p.csrf_token)
            .unwrap_or(&self.inner.csrf_token)
    }

    fn read_csrf_token(&self) -> Option<String> {
        self.csrf_token_lock()
            .read()
            .ok()
            .and_then(|g| g.token.clone())
    }

    fn clear_local_csrf_token_preserving_seq(&self) {
        if let Ok(mut guard) = self.csrf_token_lock().write() {
            guard.token = None;
        }
    }

    fn write_sync_context(&self) -> Option<&WriteSyncContext> {
        self.pinned_site
            .as_ref()
            .and_then(|p| p.write_sync.as_ref())
    }

    fn write_sync_matches_main_locked(
        &self,
        gen_guard: &u64,
        sync_ctx: &WriteSyncContext,
    ) -> bool {
        write_sync_matches_inner_locked(&self.inner, gen_guard, sync_ctx)
    }

    fn capture_direct_sync_context(&self) -> Option<WriteSyncContext> {
        if self.pinned_site.is_some() {
            return None;
        }
        let expected_gen = self.inner.session_mutation_lock.lock().ok().map(|g| *g)?;
        Some(WriteSyncContext {
            expected_gen,
            expected_session_epoch: self.inner.active_session_epoch.load(Ordering::SeqCst),
            expected_origin: self.current_origin(),
        })
    }

    fn commit_main_csrf_under_lock(
        &self,
        token: &str,
        response_seq: u64,
        sync_ctx: &WriteSyncContext,
    ) {
        let Ok(gen_guard) = self.inner.session_mutation_lock.lock() else {
            return;
        };
        if !self.write_sync_matches_main_locked(&gen_guard, sync_ctx) {
            return;
        }
        if self
            .inner
            .cookie_store
            .latest_mutation_seq_for_cookie_name("_forum_session")
            > response_seq
        {
            return;
        }
        if let Ok(mut guard) = self.inner.csrf_token.write()
            && response_seq > guard.seq
        {
            guard.token = Some(token.to_string());
            guard.seq = response_seq;
            if let Ok(mut failed) = self.inner.csrf_last_failed_at.lock() {
                *failed = None;
            }
        }
    }

    fn commit_csrf_if_newer(
        &self,
        token: &str,
        response_seq: u64,
        direct_sync_ctx: Option<&WriteSyncContext>,
    ) {
        let trimmed = token.trim();
        if trimmed.is_empty() {
            return;
        }
        if let Some(ref pinned) = self.pinned_site {
            if let Ok(mut guard) = pinned.csrf_token.write()
                && response_seq > guard.seq
            {
                guard.token = Some(trimmed.to_string());
                guard.seq = response_seq;
                if let Ok(mut failed) = pinned.csrf_last_failed_at.lock() {
                    *failed = None;
                }
            }
            if let Some(ref sync_ctx) = pinned.write_sync {
                self.commit_main_csrf_under_lock(trimmed, response_seq, sync_ctx);
            }
            return;
        }
        if let Some(sync_ctx) = direct_sync_ctx {
            self.commit_main_csrf_under_lock(trimmed, response_seq, sync_ctx);
        } else if let Some(sync_ctx) = self.capture_direct_sync_context() {
            self.commit_main_csrf_under_lock(trimmed, response_seq, &sync_ctx);
        }
    }

    fn commit_csrf_failure_to_main(
        &self,
        failed_at: Instant,
        main_csrf_seq_before: u64,
        direct_sync_ctx: Option<&WriteSyncContext>,
    ) {
        let Some(sync_ctx) = self.write_sync_context().or(direct_sync_ctx) else {
            return;
        };
        let Ok(gen_guard) = self.inner.session_mutation_lock.lock() else {
            return;
        };
        if !self.write_sync_matches_main_locked(&gen_guard, sync_ctx) {
            return;
        }
        let main_csrf_seq_now = self
            .inner
            .csrf_token
            .read()
            .map(|g| g.seq)
            .unwrap_or(0);
        if main_csrf_seq_now > main_csrf_seq_before {
            return;
        }
        if let Ok(mut failed) = self.inner.csrf_last_failed_at.lock() {
            *failed = Some(failed_at);
        }
    }

    fn csrf_last_failed_lock(&self) -> &Mutex<Option<Instant>> {
        self.pinned_site
            .as_ref()
            .map(|p| &p.csrf_last_failed_at)
            .unwrap_or(&self.inner.csrf_last_failed_at)
    }

    fn media_cdn_lock(&self) -> &RwLock<MediaCdnConfig> {
        self.pinned_site
            .as_ref()
            .map(|p| &p.media_cdn)
            .unwrap_or(&self.inner.media_cdn)
    }

    fn scheduler_main_base_url(&self) -> String {
        self.inner
            .base_url
            .read()
            .map(|s| s.clone())
            .unwrap_or_else(|_| self.base_url())
    }

    pub(crate) async fn send_builder_with_cookie_scope(
        &self,
        builder: wreq::RequestBuilder,
    ) -> Result<wreq::Response, wreq::Error> {
        let header_seq = Arc::new(AtomicU64::new(0));
        self.send_builder_with_cookie_scope_and_seq(builder, header_seq)
            .await
    }

    async fn send_builder_with_cookie_scope_and_seq(
        &self,
        builder: wreq::RequestBuilder,
        last_header_seq: Arc<AtomicU64>,
    ) -> Result<wreq::Response, wreq::Error> {
        let write_sync_target = self.write_sync_context().map(|sync_ctx| WriteSyncCommitTarget {
            inner: Arc::clone(&self.inner),
            sync_ctx: sync_ctx.clone(),
        });
        let ctx = CookieScopeContext {
            store: Arc::clone(self.cookie_store()),
            last_header_seq,
            write_sync_target,
        };
        COOKIE_STORE_OVERRIDE.scope(ctx, builder.send()).await
    }

    /// 计算给定请求 URL 对应的限流作用域（同当前主站归 `Main`，跨主机按规范化 host 分桶）。
    pub fn scope_for_url(&self, url: &str) -> RateLimitScope {
        RateLimitScope::from_url(url, &self.scheduler_main_base_url())
    }

    /// 计算媒体资源经过 CDN 重写后的实际目标限流作用域。
    pub fn media_scope_for_url(&self, url: &str) -> RateLimitScope {
        let cdn_cfg = self
            .media_cdn_lock()
            .read()
            .map(|g| g.clone())
            .unwrap_or_default();
        let (target_url, _) = rewrite_media_url_with_cdn(url, &self.base_url(), &cdn_cfg);
        self.scope_for_url(&target_url)
    }

    /// 设置主站静态资源与 S3 上传图的 CDN 域名配置。
    pub fn set_media_cdn(
        &self,
        cdn_url: Option<String>,
        s3_cdn_url: Option<String>,
        s3_base_url: Option<String>,
    ) {
        if let Ok(mut guard) = self.media_cdn_lock().write() {
            if let Some(cdn) = cdn_url.and_then(|s| normalize_cdn_base(&s)) {
                guard.cdn_url = Some(cdn);
            }
            if let Some(s3_cdn) = s3_cdn_url.and_then(|s| normalize_cdn_base(&s)) {
                guard.s3_cdn_url = Some(s3_cdn);
            }
            if let Some(s3_base) = s3_base_url
                .map(|s| s.trim().trim_end_matches('/').to_string())
                .filter(|s| !s.is_empty())
            {
                guard.s3_base_url = Some(s3_base);
            }
        }
    }

    /// 将首页预加载提取出的 CDN 与最新 CSRF 配置同步到客户端内部状态。
    pub fn apply_preloaded_config(&self, cfg: &PreloadedSiteConfig) {
        let seq = self.cookie_store().allocate_seq();
        self.apply_preloaded_config_with_context(cfg, seq, None);
    }

    fn apply_preloaded_config_with_context(
        &self,
        cfg: &PreloadedSiteConfig,
        response_seq: u64,
        direct_sync_ctx: Option<&WriteSyncContext>,
    ) {
        let allow_main_cdn = if self.pinned_site.is_none() {
            if let Some(sync_ctx) = direct_sync_ctx {
                self.inner
                    .session_mutation_lock
                    .lock()
                    .map(|g| self.write_sync_matches_main_locked(&g, sync_ctx))
                    .unwrap_or(false)
            } else {
                true
            }
        } else {
            true
        };
        if allow_main_cdn {
            self.set_media_cdn(
                cfg.cdn_url.clone(),
                cfg.s3_cdn_url.clone(),
                cfg.s3_base_url.clone(),
            );
        }
        if let Some(csrf) = cfg
            .csrf_token
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            self.commit_csrf_if_newer(csrf, response_seq, direct_sync_ctx);
        }
    }

    /// 判断给定媒体 URL 在当前 CDN 重写规则下是否仍会直连主站（从而需占用主站配额）。
    pub fn will_media_hit_main_origin(&self, url: &str) -> bool {
        let cdn_cfg = self
            .media_cdn_lock()
            .read()
            .map(|g| g.clone())
            .unwrap_or_default();
        let (target_url, _) = rewrite_media_url_with_cdn(url, &self.base_url(), &cdn_cfg);
        is_exact_main_host(&target_url, &self.base_url())
    }

    /// 为必须直连主站的媒体请求申请与主站 API 共享的调度许可。
    pub async fn acquire_main_media_permit(&self) -> Result<SchedulerPermit, DiscourseError> {
        self.inner.scheduler.acquire_media_permit().await
    }

    /// 为指定 URL 所属目标作用域申请媒体调度许可。
    pub async fn acquire_media_permit_for_url(
        &self,
        url: &str,
    ) -> Result<SchedulerPermit, DiscourseError> {
        self.inner
            .scheduler
            .acquire_media_permit_for_scope(self.scope_for_url(url))
            .await
    }

    fn http(&self) -> Client {
        self.inner
            .http
            .read()
            .expect("HTTP 客户端锁被污染")
            .clone()
    }

    fn http_no_redirect(&self) -> Client {
        self.inner
            .http_no_redirect
            .read()
            .expect("HTTP 无重定向客户端锁被污染")
            .clone()
    }

    fn http_long_poll(&self) -> Client {
        self.inner
            .http_long_poll
            .read()
            .expect("HTTP 长轮询客户端锁被污染")
            .clone()
    }

    fn http_cdn(&self) -> Client {
        self.inner
            .http_cdn
            .read()
            .expect("CDN HTTP 客户端锁被污染")
            .clone()
    }

    /// 运行时热更新网络代理（支持 HTTP/HTTPS/SOCKS5；传 `None` 或空串恢复直连与系统代理）。
    pub fn set_proxy(&self, proxy_url: Option<&str>) -> Result<(), DiscourseError> {
        let normalized = proxy_url.map(str::trim).filter(|s| !s.is_empty());
        let profile = self
            .inner
            .active_profile
            .read()
            .map(|p| *p)
            .unwrap_or(Profile::Edge148);
        let (http, http_no_redirect, http_long_poll, http_cdn) =
            build_http_clients(&self.inner.cookie_store, normalized, profile)?;
        *self.inner.http.write().expect("HTTP 客户端写锁被污染") = http;
        *self
            .inner
            .http_no_redirect
            .write()
            .expect("HTTP 无重定向客户端写锁被污染") = http_no_redirect;
        *self
            .inner
            .http_long_poll
            .write()
            .expect("HTTP 长轮询客户端写锁被污染") = http_long_poll;
        *self.inner.http_cdn.write().expect("CDN HTTP 客户端写锁被污染") = http_cdn;
        *self.inner.proxy_url.write().expect("代理写锁被污染") =
            normalized.map(str::to_string);
        Ok(())
    }

    /// 热更新与 WebView2 系统区域对齐的 `Accept-Language` 头。
    pub fn set_accept_language(&self, lang: &str) {
        if self.pinned_site.is_some() {
            return;
        }
        let trimmed = lang.trim();
        if !trimmed.is_empty()
            && let Ok(mut guard) = self.inner.accept_language.write()
        {
            *guard = trimmed.to_string();
        }
    }

    fn accept_language(&self) -> String {
        if let Some(ref pinned) = self.pinned_site {
            return pinned.accept_language.clone();
        }
        self.inner
            .accept_language
            .read()
            .map(|s| s.clone())
            .unwrap_or_else(|_| DEFAULT_ACCEPT_LANGUAGE.to_string())
    }

    fn user_agent(&self) -> String {
        if let Some(ref pinned) = self.pinned_site {
            return pinned.user_agent.clone();
        }
        self.inner
            .user_agent
            .read()
            .map(|s| s.clone())
            .unwrap_or_else(|_| DEFAULT_USER_AGENT.to_string())
    }

    pub fn base_url(&self) -> String {
        if let Some(ref pinned) = self.pinned_site {
            return pinned.origin.clone();
        }
        self.inner
            .base_url
            .read()
            .map(|s| s.clone())
            .unwrap_or_else(|_| "https://linux.do".to_string())
    }

    /// 返回当前客户端绑定的站点 origin（若为固定站点快照则返回快照 origin）。
    pub fn current_origin(&self) -> String {
        self.base_url()
    }

    /// 返回主客户端当前单调递增会话代次（每次 `apply_session`/`switch_site_origin`/`clear_session`/`bump_session_epoch` 推进）。
    pub fn active_session_epoch(&self) -> u64 {
        self.inner.active_session_epoch.load(Ordering::SeqCst)
    }

    /// 推进主客户端会话代次，使此前创建的条件回写写客户端在后续响应中停止向主存储回写。
    pub fn bump_session_epoch(&self) -> u64 {
        if self.pinned_site.is_some() {
            warn!("固定会话快照客户端禁止推进主客户端会话代次");
            return self.active_session_epoch();
        }
        if let Ok(mut gen_guard) = self.inner.session_mutation_lock.lock() {
            *gen_guard = gen_guard.wrapping_add(1);
            return self
                .inner
                .active_session_epoch
                .fetch_add(1, Ordering::SeqCst)
                .wrapping_add(1);
        }
        self.active_session_epoch()
    }

    fn build_pinned_snapshot(&self, write_sync_epoch: Option<Option<u64>>) -> Self {
        if let Some(ref pinned) = self.pinned_site {
            let csrf_raw = pinned
                .csrf_token
                .read()
                .map(|c| c.clone())
                .unwrap_or_default();
            let media_snapshot = pinned
                .media_cdn
                .read()
                .map(|g| g.clone())
                .unwrap_or_default();
            let preserved_sync = if let Some(maybe_expected_epoch) = write_sync_epoch
                && let Some(ref prev_sync) = pinned.write_sync
                && maybe_expected_epoch.is_none_or(|e| e == prev_sync.expected_session_epoch)
            {
                let still_matches = self
                    .inner
                    .session_mutation_lock
                    .lock()
                    .map(|g| self.write_sync_matches_main_locked(&g, prev_sync))
                    .unwrap_or(false);
                still_matches.then(|| prev_sync.clone())
            } else {
                None
            };
            let (pinned_store, csrf_snapshot) = if preserved_sync.is_some() {
                (
                    Arc::new(SharedCookieStore::from_write_scope_snapshot(
                        pinned.cookie_store.export_all(),
                        Arc::clone(self.inner.cookie_store.seq_counter()),
                    )),
                    csrf_raw,
                )
            } else {
                // 独立序列源（从 1 起算）绝不继承原高水位 CSRF 序号，避免刷新后的新令牌因序号较小被自己拒写。
                (
                    Arc::new(SharedCookieStore::from_snapshot(
                        pinned.cookie_store.export_all(),
                    )),
                    CsrfTokenState {
                        token: csrf_raw.token,
                        seq: 0,
                    },
                )
            };
            return Self {
                inner: Arc::clone(&self.inner),
                pinned_site: Some(Arc::new(PinnedSiteState {
                    origin: pinned.origin.clone(),
                    cookie_store: pinned_store,
                    csrf_token: RwLock::new(csrf_snapshot),
                    csrf_last_failed_at: Mutex::new(None),
                    media_cdn: RwLock::new(media_snapshot),
                    user_agent: pinned.user_agent.clone(),
                    accept_language: pinned.accept_language.clone(),
                    write_sync: preserved_sync,
                })),
            };
        }

        let gen_guard = self.inner.session_mutation_lock.lock().ok();
        let start_gen = gen_guard.as_ref().map(|g| **g).unwrap_or(0);
        let current_epoch = self.inner.active_session_epoch.load(Ordering::SeqCst);
        let origin = self.current_origin();
        let write_sync = match write_sync_epoch {
            Some(None) => Some(WriteSyncContext {
                expected_gen: start_gen,
                expected_session_epoch: current_epoch,
                expected_origin: origin.clone(),
            }),
            Some(Some(expected_session_epoch)) if expected_session_epoch == current_epoch => {
                Some(WriteSyncContext {
                    expected_gen: start_gen,
                    expected_session_epoch,
                    expected_origin: origin.clone(),
                })
            }
            Some(Some(_)) | None => None,
        };
        let cookies = self.inner.cookie_store.export_all();
        let csrf_raw = self
            .inner
            .csrf_token
            .read()
            .map(|c| c.clone())
            .unwrap_or_default();
        let (pinned_store, csrf_snapshot) = if write_sync.is_some() {
            (
                Arc::new(SharedCookieStore::from_write_scope_snapshot(
                    cookies,
                    Arc::clone(self.inner.cookie_store.seq_counter()),
                )),
                csrf_raw,
            )
        } else {
            // 独立序列源的隔离仓只继承 Cookie 与令牌字符串，本地 CSRF 水位归零从 0 起步。
            (
                Arc::new(SharedCookieStore::from_snapshot(cookies)),
                CsrfTokenState {
                    token: csrf_raw.token,
                    seq: 0,
                },
            )
        };
        let media_snapshot = self
            .inner
            .media_cdn
            .read()
            .map(|g| g.clone())
            .unwrap_or_default();
        let ua_snapshot = self.user_agent();
        let lang_snapshot = self.accept_language();
        drop(gen_guard);

        Self {
            inner: Arc::clone(&self.inner),
            pinned_site: Some(Arc::new(PinnedSiteState {
                origin,
                cookie_store: pinned_store,
                csrf_token: RwLock::new(csrf_snapshot),
                csrf_last_failed_at: Mutex::new(None),
                media_cdn: RwLock::new(media_snapshot),
                user_agent: ua_snapshot,
                accept_language: lang_snapshot,
                write_sync,
            })),
        }
    }

    /// 冻结并克隆当前账号会话快照（独立 `SharedCookieStore`、`origin`、CSRF 缓存、CDN 与浏览器指纹头）。
    ///
    /// 此后原共享客户端切换站点、`apply_session` 换号或 `clear_session` 清空，均不会篡改本快照发出的 `Host`、`Origin` 与 `Cookie`。
    pub fn pinned_to_current_session(&self) -> Self {
        self.build_pinned_snapshot(None)
    }

    /// 在同步入口处冻结当前站点与会话快照，并绑定主存储与预期会话代次；
    /// 仅当收到响应头时父主客户端仍在同一 `origin` 且 `active_session_epoch == expected_session_epoch`，
    /// 才按共享因果序列条件将 `Set-Cookie` 与刷新后的 CSRF 回写主存储（否则静默只更新自身隔离快照）。
    pub fn pinned_write_client_for_session(&self, expected_session_epoch: u64) -> Self {
        self.build_pinned_snapshot(Some(Some(expected_session_epoch)))
    }

    /// `pinned_write_client_for_session` 的便捷形式：原子捕获主客户端当前 `active_session_epoch`。
    pub fn pinned_write_client_for_current_session(&self) -> Self {
        self.build_pinned_snapshot(Some(None))
    }

    /// `pinned_write_client_for_session` 的语义别名：适用于一切带认证 `GET`（普通/JSON/HTML 预加载）与写请求的条件回写冻结客户端。
    ///
    /// 请求期间始终固定在创建时的站点 `origin` 与 Cookie 快照上；仅当主客户端仍处于同一 `origin` 且
    /// `active_session_epoch == expected_session_epoch` 时，响应头中的 `_t` / `_forum_session` 等续期才会按因果序号写回主仓。
    pub fn pinned_session_client_for_session(&self, expected_session_epoch: u64) -> Self {
        self.pinned_write_client_for_session(expected_session_epoch)
    }

    /// `pinned_session_client_for_session` 的便捷形式：原子捕获主客户端当前 `active_session_epoch`。
    pub fn pinned_session_client_for_current_session(&self) -> Self {
        self.pinned_write_client_for_current_session()
    }

    /// `pinned_to_current_session` 的语义别名：返回不可被并发切号/切站篡改的隔离快照客户端。
    pub fn pinned_snapshot(&self) -> Self {
        self.pinned_to_current_session()
    }

    /// 返回固定到当前站点 origin 与账号会话凭据快照的独立客户端（共用同一 HTTP 连接池与调度器，切站/切号均不漂移）。
    pub fn pinned_to_current_site(&self) -> Self {
        self.pinned_to_current_session()
    }

    /// 在同步入口处为写操作冻结隔离会话快照；收到响应头时若主会话代次未变且序号更新，立即同步提交 Cookie 与 CSRF。
    fn begin_pinned_write_session(&self) -> PinnedWriteScope<'_> {
        if self.pinned_site.is_some() {
            return PinnedWriteScope {
                client: Cow::Borrowed(self),
            };
        }
        PinnedWriteScope {
            client: Cow::Owned(self.build_pinned_snapshot(Some(None))),
        }
    }

    /// 无重启热切换当前连接的社区站点根 URL，并清空上一站点的 Cookie、CSRF、CDN 与限流状态。
    pub fn switch_site_origin(&self, new_base_url: &str) {
        if self.pinned_site.is_some() {
            warn!("固定站点快照客户端禁止切换站点 origin");
            return;
        }
        let normalized = new_base_url.trim().trim_end_matches('/').to_string();
        if normalized.is_empty() {
            return;
        }
        if let Ok(mut gen_guard) = self.inner.session_mutation_lock.lock() {
            *gen_guard = gen_guard.wrapping_add(1);
            self.inner
                .active_session_epoch
                .fetch_add(1, Ordering::SeqCst);
            if let Ok(mut guard) = self.inner.base_url.write() {
                *guard = normalized;
            }
            self.clear_session_fields();
            if let Ok(mut cdn) = self.inner.media_cdn.write() {
                *cdn = MediaCdnConfig::default();
            }
        }
        self.inner.scheduler.reset_rate_limit_state();
    }

    pub fn has_auth_token(&self) -> bool {
        if let Ok(uri) = format!("{}/", self.base_url()).parse::<Uri>() {
            self.cookie_store().has_auth_token_for_uri(&uri)
        } else {
            self.cookie_store().has_auth_token()
        }
    }

    pub fn has_cf_clearance(&self) -> bool {
        if let Ok(uri) = format!("{}/", self.base_url()).parse::<Uri>() {
            self.cookie_store().has_cf_clearance_for_uri(&uri)
        } else {
            self.cookie_store().has_cf_clearance()
        }
    }

    /// 判断对指定目标 URL 是否持有有效且可发送的 `cf_clearance`。
    pub fn has_cf_clearance_for_url(&self, url: &str) -> bool {
        url.trim()
            .parse::<Uri>()
            .ok()
            .is_some_and(|uri| self.cookie_store().has_cf_clearance_for_uri(&uri))
    }

    pub fn auth_cookie_version(&self) -> u64 {
        self.cookie_store().auth_version()
    }

    /// 返回核心会话认证 Cookie（`_t` / `_forum_session`）真实新增、值变更或删除的单调版本号。
    pub fn core_auth_cookie_version(&self) -> u64 {
        self.cookie_store().core_auth_version()
    }

    /// Wakes the workspace when the live store changes its core session cookies.
    pub fn core_auth_cookie_changed(&self) -> Arc<tokio::sync::Notify> {
        self.cookie_store().core_auth_changed()
    }

    pub fn eco_cookie_version(&self) -> u64 {
        self.cookie_store().eco_version()
    }

    pub fn export_cookies_for_webview(&self) -> Vec<StoredCookie> {
        self.cookie_store().export_for_webview()
    }

    /// 将持久化会话恢复到当前客户端（覆盖 Cookie、User-Agent、Accept-Language 与 CSRF，并同步 TLS 指纹）。
    ///
    /// 若会谈与当前站点同源则保留内存中已有生态子站 Cookie，避免主站过盾或刷新会话时误抹 LDC/CDK 授权。
    pub fn apply_session(&self, session: &PersistedSession) {
        if self.pinned_site.is_some() {
            warn!("固定会话快照客户端禁止调用 apply_session 篡改凭据");
            return;
        }
        let ua_snapshot_for_profile = if !session.user_agent.trim().is_empty() {
            Some(session.user_agent.clone())
        } else {
            None
        };
        let mut ua_changed = false;
        if let Ok(mut gen_guard) = self.inner.session_mutation_lock.lock() {
            *gen_guard = gen_guard.wrapping_add(1);
            self.inner
                .active_session_epoch
                .fetch_add(1, Ordering::SeqCst);
            let cur_base = self.base_url();
            let sess_base = session.site_origin.trim().trim_end_matches('/');
            let same_origin = !sess_base.is_empty()
                && sess_base.eq_ignore_ascii_case(cur_base.trim_end_matches('/'));
            if same_origin {
                self.inner
                    .cookie_store
                    .replace_main_preserving_eco(session.cookies.clone());
            } else {
                self.inner.cookie_store.replace_all(session.cookies.clone());
            }
            if let Some(ref lang) = session.accept_language {
                let trimmed = lang.trim();
                if !trimmed.is_empty()
                    && let Ok(mut guard) = self.inner.accept_language.write()
                {
                    *guard = trimmed.to_string();
                }
            }
            if let Some(ref next_ua) = ua_snapshot_for_profile {
                ua_changed = self
                    .inner
                    .user_agent
                    .read()
                    .map(|prev| prev.as_str() != next_ua.as_str())
                    .unwrap_or(true);
                if let Ok(mut ua) = self.inner.user_agent.write() {
                    *ua = next_ua.clone();
                }
            }
            let csrf_seq = self.inner.cookie_store.allocate_seq();
            if let Ok(mut csrf) = self.inner.csrf_token.write() {
                *csrf = CsrfTokenState {
                    token: session.csrf_token.clone(),
                    seq: csrf_seq,
                };
            }
            if let Ok(mut failed) = self.inner.csrf_last_failed_at.lock() {
                *failed = None;
            }
        }
        if let Some(ref next_ua) = ua_snapshot_for_profile {
            let ua_major = parse_ua_major(next_ua, "Edg/")
                .or_else(|| parse_ua_major(next_ua, "Chrome/"));
            let sec_ch_ua = build_client_hints(next_ua)
                .map(|h| h.sec_ch_ua)
                .unwrap_or_default();
            let target_profile = resolve_browser_emulation(next_ua);
            let current_profile = self
                .inner
                .active_profile
                .read()
                .map(|p| *p)
                .unwrap_or(Profile::Edge148);
            if target_profile != current_profile {
                let proxy_snapshot = self
                    .inner
                    .proxy_url
                    .read()
                    .ok()
                    .and_then(|p| p.clone());
                match build_http_clients(
                    &self.inner.cookie_store,
                    proxy_snapshot.as_deref(),
                    target_profile,
                ) {
                    Ok((http, http_no_redirect, http_long_poll, http_cdn)) => {
                        *self.inner.http.write().expect("HTTP 客户端写锁被污染") = http;
                        *self
                            .inner
                            .http_no_redirect
                            .write()
                            .expect("HTTP 无重定向客户端写锁被污染") = http_no_redirect;
                        *self
                            .inner
                            .http_long_poll
                            .write()
                            .expect("HTTP 长轮询客户端写锁被污染") = http_long_poll;
                        *self.inner.http_cdn.write().expect("CDN HTTP 客户端写锁被污染") =
                            http_cdn;
                        if let Ok(mut guard) = self.inner.active_profile.write() {
                            *guard = target_profile;
                        }
                        info!(
                            ?target_profile,
                            ?ua_major,
                            sec_ch_ua = %sec_ch_ua,
                            "已按 WebView2 真实 UA 同步浏览器 TLS/HTTP2 指纹与 Client Hints"
                        );
                    }
                    Err(err) => {
                        warn!("按 UA 更新浏览器 TLS 指纹客户端失败（保留现有实例）: {err}");
                    }
                }
            } else if ua_changed {
                debug!(
                    ?current_profile,
                    ?ua_major,
                    sec_ch_ua = %sec_ch_ua,
                    "已按 WebView2 真实 UA 同步动态 Client Hints"
                );
            }
        }
    }

    /// 导出用于持久化的紧凑会话快照。
    pub fn export_session(&self, current_user: &Option<CurrentUser>) -> PersistedSession {
        let user_agent = self.user_agent();
        let csrf_token = self.read_csrf_token();
        let accept_language = Some(self.accept_language()).filter(|s| !s.is_empty());
        PersistedSession {
            site_origin: self.base_url(),
            username: current_user.as_ref().map(|u| u.username.clone()),
            user_agent,
            csrf_token,
            accept_language,
            cookies: self.cookie_store().export_essential(),
        }
    }

    fn clear_session_fields(&self) {
        self.cookie_store().clear();
        let seq = self.cookie_store().allocate_seq();
        if let Ok(mut csrf) = self.csrf_token_lock().write() {
            *csrf = CsrfTokenState { token: None, seq };
        }
        if let Ok(mut failed) = self.csrf_last_failed_lock().lock() {
            *failed = None;
        }
    }

    /// 清空本地内存登录态与 CSRF。
    pub fn clear_session(&self) {
        if self.pinned_site.is_some() {
            self.clear_session_fields();
            return;
        }
        if let Ok(mut gen_guard) = self.inner.session_mutation_lock.lock() {
            *gen_guard = gen_guard.wrapping_add(1);
            self.inner
                .active_session_epoch
                .fetch_add(1, Ordering::SeqCst);
            self.clear_session_fields();
        }
    }

    /// 获取当前登录用户（未登录返回 `Ok(None)`）。
    pub async fn fetch_current_user(&self) -> Result<Option<CurrentUser>, DiscourseError> {
        let url = format!("{}/session/current.json", self.base_url());
        let (status, text) = self
            .send_text_allow_statuses(Method::GET, &url, None, None, &[404])
            .await?;
        if status == 404 {
            return Ok(None);
        }
        parse_current_session_json(&text).map_err(|e| DiscourseError::Parse(e.to_string()))
    }

    /// 刷新并缓存 Discourse CSRF Token（发包前统一检查目标桶冷却准入与失败冷却，跳过调度队列防止写前死锁）。
    pub async fn refresh_csrf_token(&self) -> Result<String, DiscourseError> {
        let csrf_scope = self.scope_for_url(&format!("{}/session/csrf", self.base_url()));
        self.inner
            .scheduler
            .check_direct_admission_for_scope(&csrf_scope, RequestPriority::Normal)?;
        if self.inner.scheduler.is_cf_verifying() && csrf_scope == RateLimitScope::Main {
            return Err(DiscourseError::RateLimited {
                retry_after_secs: Some(5),
            });
        }
        if let Ok(mut guard) = self.csrf_last_failed_lock().lock()
            && let Some(failed_at) = *guard
        {
            let elapsed = failed_at.elapsed();
            if elapsed < CSRF_FAILURE_COOLDOWN {
                let rem = (CSRF_FAILURE_COOLDOWN - elapsed).as_secs().max(1);
                return Err(DiscourseError::RateLimited {
                    retry_after_secs: Some(rem),
                });
            }
            *guard = None;
        }

        self.inner
            .scheduler
            .record_direct_request_for_scope(&csrf_scope);
        let direct_sync_ctx = self.capture_direct_sync_context();
        let main_csrf_seq_before = self
            .inner
            .csrf_token
            .read()
            .map(|g| g.seq)
            .unwrap_or(0);
        let url = format!("{}/session/csrf", self.base_url());
        let http = self.http();
        let res = self
            .send_request_once_with_client_and_seq(
                &http,
                Method::GET,
                &url,
                None,
                None,
                &[],
                None,
                None,
            )
            .await;

        let (_status, text, response_seq) = match res {
            Ok(triple) => triple,
            Err(err) => {
                if matches!(
                    err,
                    DiscourseError::CfChallenge { .. }
                        | DiscourseError::RateLimited { .. }
                        | DiscourseError::HttpStatus {
                            status: 403 | 429 | 503,
                            ..
                        }
                ) {
                    let failed_at = Instant::now();
                    if let Ok(mut guard) = self.csrf_last_failed_lock().lock() {
                        *guard = Some(failed_at);
                    }
                    self.commit_csrf_failure_to_main(
                        failed_at,
                        main_csrf_seq_before,
                        direct_sync_ctx.as_ref(),
                    );
                }
                // 拉取 CSRF 属于写前预检请求：即使收到 5xx 或读体中断，也不属于写操作发出后结果未知。
                return Err(match err {
                    DiscourseError::Transport {
                        timed_out,
                        message,
                        ..
                    } => DiscourseError::Transport {
                        stage: TransportStage::PreSend,
                        timed_out,
                        message,
                    },
                    DiscourseError::HttpStatus {
                        status: status @ 500..=599,
                        body_preview,
                    } => DiscourseError::Transport {
                        stage: TransportStage::PreSend,
                        timed_out: false,
                        message: format!("获取 CSRF 返回 HTTP {status}: {body_preview}"),
                    },
                    DiscourseError::ResponseParse { status, message } => DiscourseError::Parse(
                        format!("获取 CSRF 响应解析失败（HTTP {status}）: {message}"),
                    ),
                    other => other,
                });
            }
        };

        let parsed: CsrfResponse =
            serde_json::from_str(&text).map_err(|e| DiscourseError::Parse(e.to_string()))?;
        if parsed.csrf.trim().is_empty() {
            return Err(DiscourseError::Parse("服务端返回的 CSRF token 为空".to_string()));
        }
        self.commit_csrf_if_newer(&parsed.csrf, response_seq, direct_sync_ctx.as_ref());
        Ok(parsed.csrf)
    }

    /// 使用系统浏览器 OAuth 返回的一次性登录口令兑换真实会话 `_t` Cookie。
    pub async fn redeem_otp(&self, otp: &str) -> Result<(), DiscourseError> {
        let trimmed = otp.trim();
        if trimmed.is_empty() || !trimmed.chars().all(|c| c.is_ascii_hexdigit()) {
            return Err(DiscourseError::Parse("一次性登录口令格式无效".to_string()));
        }

        let csrf = self.refresh_csrf_token().await?;
        self.inner
            .scheduler
            .check_direct_admission_for_scope(&RateLimitScope::Main, RequestPriority::Normal)?;

        let url = format!("{}/session/otp/{trimmed}", self.base_url());
        let ua = self.user_agent();

        let accept_lang = self.accept_language();
        self.inner
            .scheduler
            .record_direct_request_for_scope(&RateLimitScope::Main);
        let http_no_redirect = self.http_no_redirect();
        let mut builder = apply_browser_identity_headers(
            http_no_redirect.post(&url),
            &ua,
            &accept_lang,
            Some("u=1, i"),
        )
        .header(ACCEPT, "application/json, text/javascript, */*; q=0.01")
        .header("Sec-Fetch-Site", "same-origin")
        .header("Sec-Fetch-Mode", "cors")
        .header("Sec-Fetch-Dest", "empty")
        .header("X-Requested-With", "XMLHttpRequest")
        .header("X-CSRF-Token", csrf);

        if let Ok(ref_val) = HeaderValue::from_str(&format!("{}/", self.base_url())) {
            builder = builder.header(REFERER, ref_val);
        }
        if let Ok(origin_val) = HeaderValue::from_str(&self.base_url()) {
            builder = builder.header(ORIGIN, origin_val);
        }

        let resp = self
            .send_builder_with_cookie_scope(builder)
            .await
            .map_err(map_wreq_send_error)?;

        let final_url = resp.uri().to_string();
        let status = resp.status().as_u16();
        let meta = extract_response_meta(&resp);
        let text = resp
            .text()
            .await
            .map_err(map_wreq_body_error)?;

        if let Some(err) = self.classify_response_challenge_or_rate_limit(
            &Method::POST,
            &url,
            &final_url,
            status,
            &meta,
            &text,
            None,
        ) {
            return Err(err);
        }

        if ((200..400).contains(&status)) && self.has_auth_token() {
            let final_host = extract_url_host(&final_url).unwrap_or("");
            let route_template = extract_route_template(&final_url);
            let scope = self.scope_for_url(&final_url);
            debug!(
                url = %sanitize_url_for_log(&final_url),
                final_host,
                route_template = %route_template,
                scope = %scope.label(),
                status,
                "OTP 兑换真实会话成功"
            );
            return Ok(());
        }

        if status == 401 || status == 403 || (300..400).contains(&status) {
            return Err(DiscourseError::Unauthorized);
        }

        let preview: String = text.chars().take(180).collect();
        Err(DiscourseError::HttpStatus {
            status,
            body_preview: preview,
        })
    }

    /// 用完即焚：吊销临时申请的一次性 `User-Api-Key`（携带 `User-Api-Key` 头免 CSRF）。
    pub async fn revoke_user_api_key(&self, api_key: &str) -> Result<(), DiscourseError> {
        let trimmed = api_key.trim();
        if trimmed.is_empty() {
            return Ok(());
        }
        let mut extra = HeaderMap::new();
        if let Ok(key_val) = HeaderValue::from_str(trimmed) {
            extra.insert("User-Api-Key", key_val);
        }
        let url = format!("{}/user-api-key/revoke", self.base_url());
        let _ = self
            .send_text_allow_statuses(Method::POST, &url, Some(extra), None, &[])
            .await?;
        Ok(())
    }

    /// 拉取站点分类与热门标签配置（`/site.json`）。
    pub async fn fetch_site_info(&self) -> Result<SiteInfo, DiscourseError> {
        let url = format!("{}/site.json", self.base_url());
        let (_status, text) = self
            .send_text_allow_statuses(Method::GET, &url, None, None, &[])
            .await?;
        parse_site_info_json(&text, &self.base_url()).map_err(|e| {
            let preview: String = text.chars().take(120).collect();
            warn!(url = %sanitize_url_for_log(&url), body_preview = %preview, "解析 /site.json 失败: {e}");
            DiscourseError::Parse(e.to_string())
        })
    }

    /// 按频道、分类或标签分页获取话题列表。
    pub async fn fetch_topics(
        &self,
        filter: TopicFeedFilter,
        category: Option<(u32, &str, Option<&str>)>,
        tag: Option<&str>,
        page: u32,
    ) -> Result<TopicListPage, DiscourseError> {
        self.fetch_topics_with_period(filter, None, category, tag, page)
            .await
    }

    /// 按频道、可选榜单周期、分类或标签分页获取话题列表。
    pub async fn fetch_topics_with_period(
        &self,
        filter: TopicFeedFilter,
        top_period: Option<TopPeriod>,
        category: Option<(u32, &str, Option<&str>)>,
        tag: Option<&str>,
        page: u32,
    ) -> Result<TopicListPage, DiscourseError> {
        let seg = filter.as_path_segment();
        let mut url = match category {
            Some((cat_id, cat_slug, Some(parent_slug))) => {
                let mut u = Url::parse(&format!(
                    "{}/c/{parent_slug}/{cat_slug}/{cat_id}/l/{seg}.json",
                    self.base_url()
                ))
                .map_err(|e| DiscourseError::Parse(e.to_string()))?;
                if let Some(tag_name) = tag.filter(|t| !t.trim().is_empty()) {
                    u.query_pairs_mut().append_pair("tags[]", tag_name);
                }
                u
            }
            Some((cat_id, cat_slug, None)) => {
                let mut u = Url::parse(&format!(
                    "{}/c/{cat_slug}/{cat_id}/l/{seg}.json",
                    self.base_url()
                ))
                .map_err(|e| DiscourseError::Parse(e.to_string()))?;
                if let Some(tag_name) = tag.filter(|t| !t.trim().is_empty()) {
                    u.query_pairs_mut().append_pair("tags[]", tag_name);
                }
                u
            }
            None => {
                if let Some(tag_name) = tag.filter(|t| !t.trim().is_empty()) {
                    let mut encoded = Url::parse(&format!("{}/tag/", self.base_url()))
                        .map_err(|e| DiscourseError::Parse(e.to_string()))?;
                    encoded
                        .path_segments_mut()
                        .map_err(|_| DiscourseError::Parse("构造标签路径失败".to_string()))?
                        .push(tag_name)
                        .push("l")
                        .push(&format!("{seg}.json"));
                    encoded
                } else {
                    Url::parse(&format!("{}/{seg}.json", self.base_url()))
                        .map_err(|e| DiscourseError::Parse(e.to_string()))?
                }
            }
        };

        {
            let mut pairs = url.query_pairs_mut();
            if page > 0 {
                pairs.append_pair("page", &page.to_string());
            }
            if filter == TopicFeedFilter::Top
                && let Some(period) = top_period
            {
                pairs.append_pair("period", period.as_api_param());
            }
        }

        let (_status, text) = self
            .send_text_allow_statuses(Method::GET, url.as_str(), None, None, &[])
            .await?;
        parse_topic_list_json(&text, &self.base_url(), page).map_err(|e| {
            let preview: String = text.chars().take(120).collect();
            warn!(url = %sanitize_url_for_log(url.as_str()), page, body_preview = %preview, "解析话题列表 JSON 失败: {e}");
            DiscourseError::Parse(e.to_string())
        })
    }

    /// 获取关注用户最新动态信息流（`GET /follow/posts/{username}.json`）。
    pub async fn fetch_following_feed(
        &self,
        username: &str,
        created_before: Option<&str>,
    ) -> Result<FollowingFeedPage, DiscourseError> {
        let mut url = Url::parse(&format!("{}/follow/posts/", self.base_url()))
            .map_err(|e| DiscourseError::Parse(e.to_string()))?;
        url.path_segments_mut()
            .map_err(|_| DiscourseError::Parse("构造关注动态路径失败".to_string()))?
            .push(&format!("{}.json", username.trim()));
        {
            let mut pairs = url.query_pairs_mut();
            pairs.append_pair("limit", "20");
            if let Some(before) = created_before.map(str::trim).filter(|s| !s.is_empty()) {
                pairs.append_pair("created_before", before);
            }
        }
        let (_status, text) = self
            .send_text_allow_statuses(Method::GET, url.as_str(), None, None, &[])
            .await?;
        parse_following_feed_json(&text, &self.base_url())
            .map_err(|e| DiscourseError::Parse(e.to_string()))
    }

    /// 拉取指定话题详情（可选指定目标楼层号，默认常规优先级）。
    pub async fn fetch_topic_detail(
        &self,
        topic_id: u64,
        post_number: Option<u32>,
    ) -> Result<TopicDetailData, DiscourseError> {
        self.fetch_topic_detail_with_priority(topic_id, post_number, RequestPriority::Normal)
            .await
    }

    /// 按指定调度优先级拉取指定话题详情（后台静默同步可用 `Low` 避免与前景抢占）。
    pub async fn fetch_topic_detail_with_priority(
        &self,
        topic_id: u64,
        post_number: Option<u32>,
        priority: RequestPriority,
    ) -> Result<TopicDetailData, DiscourseError> {
        self.fetch_topic_detail_inner(topic_id, post_number, priority, true)
            .await
    }

    /// 后台静默只读拉取完整话题详情（低优先级调度，不追加 `track_visit=true` 与 `Discourse-Track-View` 访问跟踪头）。
    pub async fn fetch_topic_detail_silent_background(
        &self,
        topic_id: u64,
        post_number: Option<u32>,
    ) -> Result<TopicDetailData, DiscourseError> {
        self.fetch_topic_detail_inner(topic_id, post_number, RequestPriority::Low, false)
            .await
    }

    async fn fetch_topic_detail_inner(
        &self,
        topic_id: u64,
        post_number: Option<u32>,
        priority: RequestPriority,
        track_visit: bool,
    ) -> Result<TopicDetailData, DiscourseError> {
        let mut url = match post_number {
            Some(no) => format!("{}/t/{topic_id}/{no}.json", self.base_url()),
            None => format!("{}/t/{topic_id}.json", self.base_url()),
        };
        let extra = if track_visit {
            url.push_str("?track_visit=true");
            let mut headers = HeaderMap::new();
            headers.insert("Discourse-Track-View", HeaderValue::from_static("1"));
            if let Ok(val) = HeaderValue::from_str(&topic_id.to_string()) {
                headers.insert("Discourse-Track-View-Topic-Id", val);
            }
            Some(headers)
        } else {
            None
        };

        let (_status, text) = self
            .send_text_with_priority(Method::GET, &url, extra, None, &[], Some(priority))
            .await?;
        parse_topic_detail_json(&text, &self.base_url()).map_err(|e| {
            let preview: String = text.chars().take(120).collect();
            warn!(topic_id, body_preview = %preview, "解析话题详情 JSON 失败: {e}");
            DiscourseError::Parse(e.to_string())
        })
    }

    /// 无 `track_visit` 副作用地只读拉取话题楼层流快照（`/t/{id}.json`，省略 `track_visit` 参数且不发送 `Discourse-Track-View` 请求头）。
    pub async fn fetch_topic_stream_readonly(
        &self,
        topic_id: u64,
    ) -> Result<ReadonlyTopicStreamSnapshot, DiscourseError> {
        let url = format!("{}/t/{topic_id}.json", self.base_url());
        let (_status, text) = self
            .send_text_allow_statuses(Method::GET, &url, None, None, &[])
            .await?;
        parse_readonly_topic_stream_json(&text).map_err(|e| {
            let preview: String = text.chars().take(120).collect();
            warn!(topic_id, body_preview = %preview, "解析只读话题流快照 JSON 失败: {e}");
            DiscourseError::Parse(e.to_string())
        })
    }

    /// 批量拉取后续楼层内容（每次最多 20 条 ID）。
    pub async fn fetch_posts_by_ids(
        &self,
        topic_id: u64,
        post_ids: &[u64],
    ) -> Result<Vec<TopicPost>, DiscourseError> {
        if post_ids.is_empty() {
            return Ok(Vec::new());
        }
        let mut url = Url::parse(&format!("{}/t/{topic_id}/posts.json", self.base_url()))
            .map_err(|e| DiscourseError::Parse(e.to_string()))?;
        {
            let mut pairs = url.query_pairs_mut();
            for id in post_ids.iter().take(20) {
                pairs.append_pair("post_ids[]", &id.to_string());
            }
        }
        let (_status, text) = self
            .send_text_allow_statuses(Method::GET, url.as_str(), None, None, &[])
            .await?;
        parse_post_stream_json(&text, &self.base_url()).map_err(|e| {
            let preview: String = text.chars().take(120).collect();
            warn!(topic_id, body_preview = %preview, "解析楼层流 JSON 失败: {e}");
            DiscourseError::Parse(e.to_string())
        })
    }

    /// 按服务端可见楼层顺序，从边界楼层的前方或后方分页（边界不包含在结果中）。
    pub async fn fetch_posts_from_post_number(
        &self,
        topic_id: u64,
        post_number: u32,
        ascending: bool,
    ) -> Result<Vec<TopicPost>, DiscourseError> {
        let mut url = Url::parse(&format!("{}/t/{topic_id}/posts.json", self.base_url()))
            .map_err(|e| DiscourseError::Parse(e.to_string()))?;
        url.query_pairs_mut()
            .append_pair("post_number", &post_number.to_string())
            .append_pair("asc", if ascending { "true" } else { "false" });
        let (_, text) = self
            .send_text_allow_statuses(Method::GET, url.as_str(), None, None, &[])
            .await?;
        parse_post_stream_json(&text, &self.base_url())
            .map_err(|e| DiscourseError::Parse(e.to_string()))
    }

    /// 上报帖子阅读进度与停留时长（未登录时静默跳过）。
    pub async fn report_timings(
        &self,
        topic_id: u64,
        topic_time_ms: u64,
        post_timings: &[(u32, u64)],
    ) -> Result<(), DiscourseError> {
        if post_timings.is_empty() {
            return Ok(());
        }
        let scope = self.begin_pinned_write_session();
        let client = scope.client();
        if !client.has_auth_token() {
            return Ok(());
        }
        client.ensure_csrf_for_write().await?;

        let mut form: Vec<(String, String)> = Vec::with_capacity(post_timings.len() + 2);
        form.push(("topic_id".to_string(), topic_id.to_string()));
        form.push(("topic_time".to_string(), topic_time_ms.max(1000).to_string()));
        for &(post_number, ms) in post_timings {
            form.push((format!("timings[{post_number}]"), ms.max(500).to_string()));
        }

        let mut extra = HeaderMap::new();
        extra.insert("X-SILENCE-LOGGER", HeaderValue::from_static("true"));
        extra.insert("Discourse-Background", HeaderValue::from_static("true"));

        let url = format!("{}/topics/timings", client.base_url());
        let _ = client
            .send_text_with_priority(
                Method::POST,
                &url,
                Some(extra),
                Some(form),
                &[],
                Some(RequestPriority::Low),
            )
            .await?;
        Ok(())
    }

    /// 创建回复（可选指定回复目标楼层与草稿键值；使用 75s 超时且不自动跟随重定向）。
    pub async fn create_reply(
        &self,
        topic_id: u64,
        raw: &str,
        reply_to_post_number: Option<u32>,
        draft_key: Option<&str>,
    ) -> Result<CreatePostOutcome, DiscourseError> {
        let scope = self.begin_pinned_write_session();
        let client = scope.client();
        client.ensure_csrf_for_write().await?;
        let mut form = vec![
            ("topic_id".to_string(), topic_id.to_string()),
            ("raw".to_string(), raw.to_string()),
        ];
        if let Some(no) = reply_to_post_number {
            form.push(("reply_to_post_number".to_string(), no.to_string()));
        }
        if let Some(dk) = draft_key.filter(|s| !s.trim().is_empty()) {
            form.push(("draft_key".to_string(), dk.to_string()));
        }
        let url = format!("{}/posts.json", client.base_url());
        let (status, text) = client
            .send_text_with_priority_and_timeout(
                Method::POST,
                &url,
                None,
                Some(form),
                &[],
                Some(RequestPriority::High),
                Some(WRITE_REQUEST_TIMEOUT),
            )
            .await?;
        parse_create_post_outcome_checked(status, &text, &client.base_url())
    }

    /// 发布新话题（使用 75s 超时且不自动跟随重定向）。
    pub async fn create_topic(
        &self,
        title: &str,
        raw: &str,
        category_id: u32,
        tags: &[String],
        draft_key: Option<&str>,
    ) -> Result<CreatePostOutcome, DiscourseError> {
        let scope = self.begin_pinned_write_session();
        let client = scope.client();
        client.ensure_csrf_for_write().await?;
        let mut form = vec![
            ("title".to_string(), title.to_string()),
            ("raw".to_string(), raw.to_string()),
            ("category".to_string(), category_id.to_string()),
            ("archetype".to_string(), "regular".to_string()),
        ];
        for tag in tags {
            let trimmed = tag.trim();
            if !trimmed.is_empty() {
                form.push(("tags[]".to_string(), trimmed.to_string()));
            }
        }
        if let Some(dk) = draft_key.filter(|s| !s.trim().is_empty()) {
            form.push(("draft_key".to_string(), dk.to_string()));
        }
        let url = format!("{}/posts.json", client.base_url());
        let (status, text) = client
            .send_text_with_priority_and_timeout(
                Method::POST,
                &url,
                None,
                Some(form),
                &[],
                Some(RequestPriority::High),
                Some(WRITE_REQUEST_TIMEOUT),
            )
            .await?;
        parse_create_post_outcome_checked(status, &text, &client.base_url())
    }

    /// 拉取单个帖子完整数据（包含 `raw` 源码与最新互动态）。
    pub async fn fetch_post(&self, post_id: u64) -> Result<TopicPost, DiscourseError> {
        let url = format!("{}/posts/{post_id}.json", self.base_url());
        let (_status, text) = self
            .send_text_allow_statuses(Method::GET, &url, None, None, &[])
            .await?;
        parse_single_post_json(&text, &self.base_url())
            .map_err(|e| DiscourseError::Parse(e.to_string()))
    }

    /// 无副作用地只读拉取单个帖子源码快照（`/posts/{post_id}.json`，用于写结果不确定后的对账）。
    pub async fn fetch_post_raw_readonly(
        &self,
        post_id: u64,
    ) -> Result<ReadonlyPostSnapshot, DiscourseError> {
        let url = format!("{}/posts/{post_id}.json", self.base_url());
        let (_status, text) = self
            .send_text_allow_statuses(Method::GET, &url, None, None, &[])
            .await?;
        parse_readonly_post_json(&text).map_err(|e| DiscourseError::Parse(e.to_string()))
    }

    /// 按需拉取直接回复指定楼层的子回复列表（`/posts/{post_id}/replies.json`）。
    pub async fn fetch_post_replies(&self, post_id: u64) -> Result<Vec<TopicPost>, DiscourseError> {
        let url = format!("{}/posts/{post_id}/replies.json", self.base_url());
        let (_status, text) = self
            .send_text_allow_statuses(Method::GET, &url, None, None, &[])
            .await?;
        parse_post_replies_json(&text, &self.base_url())
            .map_err(|e| DiscourseError::Parse(e.to_string()))
    }

    /// 获取帖子原始 Markdown 文本（用于二次编辑）。
    pub async fn fetch_post_raw(&self, post_id: u64) -> Result<String, DiscourseError> {
        let post = self.fetch_post(post_id).await?;
        post.raw
            .ok_or_else(|| DiscourseError::Parse("服务端未返回该楼层的 raw 源码".to_string()))
    }

    /// 编辑并更新已有帖子（使用 75s 超时且不自动跟随重定向）。
    pub async fn update_post(
        &self,
        post_id: u64,
        raw: &str,
        edit_reason: Option<&str>,
    ) -> Result<TopicPost, DiscourseError> {
        let scope = self.begin_pinned_write_session();
        let client = scope.client();
        client.ensure_csrf_for_write().await?;
        let mut form = vec![("post[raw]".to_string(), raw.to_string())];
        if let Some(reason) = edit_reason.map(str::trim).filter(|s| !s.is_empty()) {
            form.push(("post[edit_reason]".to_string(), reason.to_string()));
        }
        let url = format!("{}/posts/{post_id}.json", client.base_url());
        let (status, text) = client
            .send_text_with_priority_and_timeout(
                Method::PUT,
                &url,
                None,
                Some(form),
                &[],
                Some(RequestPriority::High),
                Some(WRITE_REQUEST_TIMEOUT),
            )
            .await?;
        parse_single_post_json(&text, &client.base_url())
            .map_err(|e| classify_write_parse_error(status, &text, e.to_string()))
    }

    /// 点赞楼层（`post_action_type_id = 2`）。
    pub async fn like_post(&self, post_id: u64) -> Result<(), DiscourseError> {
        let scope = self.begin_pinned_write_session();
        let client = scope.client();
        client.ensure_csrf_for_write().await?;
        let url = format!("{}/post_actions", client.base_url());
        let form = vec![
            ("id".to_string(), post_id.to_string()),
            ("post_action_type_id".to_string(), "2".to_string()),
        ];
        let _ = client
            .send_text_allow_statuses(Method::POST, &url, None, Some(form), &[])
            .await?;
        Ok(())
    }

    /// 取消楼层点赞。
    pub async fn unlike_post(&self, post_id: u64) -> Result<(), DiscourseError> {
        let scope = self.begin_pinned_write_session();
        let client = scope.client();
        client.ensure_csrf_for_write().await?;
        let url = format!(
            "{}/post_actions/{post_id}?post_action_type_id=2",
            client.base_url()
        );
        let _ = client
            .send_text_allow_statuses(Method::DELETE, &url, None, None, &[])
            .await?;
        Ok(())
    }

    /// 举报指定楼层（`POST /post_actions.json`）。
    pub async fn flag_post(
        &self,
        post_id: u64,
        post_action_type_id: u32,
        message: Option<&str>,
    ) -> Result<(), DiscourseError> {
        let scope = self.begin_pinned_write_session();
        let client = scope.client();
        client.ensure_csrf_for_write().await?;
        let url = format!("{}/post_actions.json", client.base_url());
        let mut form = vec![
            ("id".to_string(), post_id.to_string()),
            (
                "post_action_type_id".to_string(),
                post_action_type_id.to_string(),
            ),
        ];
        if let Some(msg) = message.map(str::trim).filter(|s| !s.is_empty()) {
            form.push(("message".to_string(), msg.to_string()));
        }
        let _ = client
            .send_text_allow_statuses(Method::POST, &url, None, Some(form), &[])
            .await?;
        Ok(())
    }

    /// 切换指定表情回应（`discourse-reactions` 插件）。
    pub async fn toggle_reaction(
        &self,
        post_id: u64,
        reaction: &str,
    ) -> Result<ReactionToggleResult, DiscourseError> {
        let scope = self.begin_pinned_write_session();
        let client = scope.client();
        client.ensure_csrf_for_write().await?;
        let mut url = Url::parse(&format!(
            "{}/discourse-reactions/posts/{post_id}/custom-reactions",
            client.base_url()
        ))
        .map_err(|e| DiscourseError::Parse(e.to_string()))?;
        url.path_segments_mut()
            .map_err(|_| DiscourseError::Parse("构造表情回应路径失败".to_string()))?
            .push(reaction.trim())
            .push("toggle.json");
        let (status, text) = client
            .send_text_allow_statuses(Method::PUT, url.as_str(), None, None, &[])
            .await?;
        parse_reaction_toggle_json(&text)
            .map_err(|e| classify_write_parse_error(status, &text, e.to_string()))
    }

    /// 添加书签（`Topic` 或 `Post`），返回服务端分配的 `bookmark_id`。
    pub async fn bookmark_target(
        &self,
        bookmarkable_type: &str,
        bookmarkable_id: u64,
        name: Option<&str>,
    ) -> Result<u64, DiscourseError> {
        let scope = self.begin_pinned_write_session();
        let client = scope.client();
        client.ensure_csrf_for_write().await?;
        let mut form = vec![
            ("bookmarkable_id".to_string(), bookmarkable_id.to_string()),
            (
                "bookmarkable_type".to_string(),
                bookmarkable_type.to_string(),
            ),
        ];
        if let Some(note) = name.map(str::trim).filter(|s| !s.is_empty()) {
            form.push(("name".to_string(), note.to_string()));
        }
        let url = format!("{}/bookmarks.json", client.base_url());
        let (status, text) = client
            .send_text_allow_statuses(Method::POST, &url, None, Some(form), &[])
            .await?;
        let val: serde_json::Value = serde_json::from_str(&text)
            .map_err(|e| classify_write_parse_error(status, &text, e.to_string()))?;
        val.get("id")
            .and_then(|v| v.as_u64())
            .ok_or_else(|| {
                classify_write_parse_error(status, &text, "书签响应缺少 id 字段".to_string())
            })
    }

    /// 为整个话题添加书签。
    pub async fn bookmark_topic(
        &self,
        topic_id: u64,
        name: Option<&str>,
    ) -> Result<u64, DiscourseError> {
        self.bookmark_target("Topic", topic_id, name).await
    }

    /// 为指定楼层添加书签。
    pub async fn bookmark_post(
        &self,
        post_id: u64,
        name: Option<&str>,
    ) -> Result<u64, DiscourseError> {
        self.bookmark_target("Post", post_id, name).await
    }

    /// 删除指定书签。
    pub async fn delete_bookmark(&self, bookmark_id: u64) -> Result<(), DiscourseError> {
        let scope = self.begin_pinned_write_session();
        let client = scope.client();
        client.ensure_csrf_for_write().await?;
        let url = format!("{}/bookmarks/{bookmark_id}.json", client.base_url());
        let _ = client
            .send_text_allow_statuses(Method::DELETE, &url, None, None, &[404])
            .await?;
        Ok(())
    }

    /// 添加带可选备注与提醒时间的书签（`Topic` 或 `Post`）。
    pub async fn bookmark_target_with_options(
        &self,
        bookmarkable_type: &str,
        bookmarkable_id: u64,
        name: Option<&str>,
        reminder_at: Option<&str>,
    ) -> Result<u64, DiscourseError> {
        let scope = self.begin_pinned_write_session();
        let client = scope.client();
        client.ensure_csrf_for_write().await?;
        let mut form = vec![
            ("bookmarkable_id".to_string(), bookmarkable_id.to_string()),
            (
                "bookmarkable_type".to_string(),
                bookmarkable_type.to_string(),
            ),
        ];
        if let Some(note) = name.map(str::trim).filter(|s| !s.is_empty()) {
            form.push(("name".to_string(), note.to_string()));
        }
        if let Some(rem) = reminder_at.map(str::trim).filter(|s| !s.is_empty()) {
            form.push(("reminder_at".to_string(), rem.to_string()));
        }
        let url = format!("{}/bookmarks.json", client.base_url());
        let (status, text) = client
            .send_text_allow_statuses(Method::POST, &url, None, Some(form), &[])
            .await?;
        let val: serde_json::Value = serde_json::from_str(&text)
            .map_err(|e| classify_write_parse_error(status, &text, e.to_string()))?;
        val.get("id")
            .and_then(|v| v.as_u64())
            .ok_or_else(|| {
                classify_write_parse_error(status, &text, "书签响应缺少 id 字段".to_string())
            })
    }

    /// 更新已有书签的备注与提醒时间（支持清空提醒）。
    pub async fn update_bookmark(
        &self,
        bookmark_id: u64,
        name: Option<&str>,
        reminder_at: Option<&str>,
        clear_reminder: bool,
    ) -> Result<(), DiscourseError> {
        let scope = self.begin_pinned_write_session();
        let client = scope.client();
        client.ensure_csrf_for_write().await?;
        let mut body = serde_json::Map::new();
        if let Some(note) = name {
            body.insert(
                "name".to_string(),
                serde_json::Value::String(note.trim().to_string()),
            );
        }
        if clear_reminder {
            body.insert("reminder_at".to_string(), serde_json::Value::Null);
        } else if let Some(rem) = reminder_at.map(str::trim).filter(|s| !s.is_empty()) {
            body.insert(
                "reminder_at".to_string(),
                serde_json::Value::String(rem.to_string()),
            );
        }
        let url = format!("{}/bookmarks/{bookmark_id}.json", client.base_url());
        let http = client.http_no_redirect();
        let (_status, _text) = client
            .send_request_with_client(
                &http,
                Method::PUT,
                &url,
                None,
                Some(RequestPayload::Json(serde_json::Value::Object(body))),
                &[],
                Some(RequestPriority::High),
                None,
            )
            .await?;
        Ok(())
    }

    /// 拉取楼层指定版本或最新修订历史 Diff。
    pub async fn fetch_post_revision(
        &self,
        post_id: u64,
        revision: Option<u32>,
    ) -> Result<PostRevisionDetail, DiscourseError> {
        let url = match revision {
            Some(rev) => format!(
                "{}/posts/{post_id}/revisions/{rev}.json",
                self.base_url()
            ),
            None => format!(
                "{}/posts/{post_id}/revisions/latest.json",
                self.base_url()
            ),
        };
        let (_status, text) = self
            .send_text_allow_statuses(Method::GET, &url, None, None, &[])
            .await?;
        parse_post_revision_json(&text, post_id, &self.base_url())
            .map_err(|e| DiscourseError::Parse(e.to_string()))
    }

    /// 设置话题通知订阅级别（`0=免打扰 / 1=常规 / 2=追踪 / 3=关注`）。
    pub async fn set_topic_notification_level(
        &self,
        topic_id: u64,
        level: u8,
    ) -> Result<(), DiscourseError> {
        let scope = self.begin_pinned_write_session();
        let client = scope.client();
        client.ensure_csrf_for_write().await?;
        let url = format!("{}/t/{topic_id}/notifications", client.base_url());
        let form = vec![("notification_level".to_string(), level.min(3).to_string())];
        let _ = client
            .send_text_allow_statuses(Method::POST, &url, None, Some(form), &[])
            .await?;
        Ok(())
    }

    /// 全站搜索（支持可选 `type_filter`: `topic` / `post` / `user`）。
    pub async fn global_search(
        &self,
        query: &str,
        page: u32,
        type_filter: Option<&str>,
    ) -> Result<GlobalSearchResult, DiscourseError> {
        let mut url = Url::parse(&format!("{}/search.json", self.base_url()))
            .map_err(|e| DiscourseError::Parse(e.to_string()))?;
        {
            let mut pairs = url.query_pairs_mut();
            pairs.append_pair("q", query.trim());
            if page > 1 {
                pairs.append_pair("page", &page.to_string());
            }
            if let Some(tf) = type_filter.map(str::trim).filter(|s| !s.is_empty()) {
                pairs.append_pair("type_filter", tf);
            }
        }
        let (_status, text) = self
            .send_text_allow_statuses(Method::GET, url.as_str(), None, None, &[])
            .await?;
        parse_global_search_json(&text, &self.base_url())
            .map_err(|e| DiscourseError::Parse(e.to_string()))
    }

    /// 拉取当前登录用户的通知列表（`unread_only` 对应 `filter=unread`）。
    pub async fn fetch_notifications(
        &self,
        unread_only: bool,
        offset: u32,
    ) -> Result<NotificationListData, DiscourseError> {
        let mut url = Url::parse(&format!("{}/notifications.json", self.base_url()))
            .map_err(|e| DiscourseError::Parse(e.to_string()))?;
        {
            let mut pairs = url.query_pairs_mut();
            pairs.append_pair("limit", &NOTIFICATION_PAGE_SIZE.to_string());
            if offset > 0 {
                pairs.append_pair("offset", &offset.to_string());
            }
            if unread_only {
                pairs.append_pair("filter", "unread");
            }
        }
        let (_status, text) = self
            .send_text_allow_statuses(Method::GET, url.as_str(), None, None, &[])
            .await?;
        parse_notifications_json(&text, &self.base_url())
            .map_err(|e| DiscourseError::Parse(e.to_string()))
    }

    /// 标记单条通知为已读（若 `id == None` 则标记全部为已读）。
    pub async fn mark_notifications_read(&self, id: Option<u64>) -> Result<(), DiscourseError> {
        let scope = self.begin_pinned_write_session();
        let client = scope.client();
        client.ensure_csrf_for_write().await?;
        let url = format!("{}/notifications/mark-read", client.base_url());
        let form = id.map(|nid| vec![("id".to_string(), nid.to_string())]);
        let _ = client
            .send_text_allow_statuses(Method::PUT, &url, None, form, &[])
            .await?;
        Ok(())
    }

    /// 保存或更新服务端草稿（遭遇 HTTP 409 返回 `DiscourseError::DraftConflict`）。
    pub async fn save_draft(
        &self,
        draft_key: &str,
        data_json: &str,
        sequence: u32,
        force_save: bool,
    ) -> Result<u32, DiscourseError> {
        let scope = self.begin_pinned_write_session();
        let client = scope.client();
        client.ensure_csrf_for_write().await?;
        let mut form = vec![
            ("draft_key".to_string(), draft_key.to_string()),
            ("data".to_string(), data_json.to_string()),
            ("sequence".to_string(), sequence.to_string()),
        ];
        if force_save {
            form.push(("force_save".to_string(), "true".to_string()));
        }
        let url = format!("{}/drafts.json", client.base_url());
        let (status, text) = client
            .send_text_with_priority(
                Method::POST,
                &url,
                None,
                Some(form),
                &[409],
                Some(RequestPriority::Low),
            )
            .await?;
        if status == 409 {
            return Err(DiscourseError::DraftConflict);
        }
        let val: serde_json::Value = serde_json::from_str(&text).unwrap_or(serde_json::Value::Null);
        let next_seq = val
            .get("draft_sequence")
            .and_then(|v| v.as_u64())
            .map(|n| n as u32)
            .unwrap_or(sequence + 1);
        Ok(next_seq)
    }

    /// 删除服务端草稿（若草稿已被清理则返回 `Ok(())`）。
    pub async fn delete_draft(&self, draft_key: &str, sequence: u32) -> Result<(), DiscourseError> {
        let scope = self.begin_pinned_write_session();
        let client = scope.client();
        client.ensure_csrf_for_write().await?;
        let mut url = Url::parse(&format!("{}/drafts", client.base_url()))
            .map_err(|e| DiscourseError::Parse(e.to_string()))?;
        url.path_segments_mut()
            .map_err(|_| DiscourseError::Parse("构造草稿路径失败".to_string()))?
            .push(&format!("{draft_key}.json"));
        url.query_pairs_mut()
            .append_pair("sequence", &sequence.to_string());
        let _ = client
            .send_text_allow_statuses(Method::DELETE, url.as_str(), None, None, &[404])
            .await?;
        Ok(())
    }

    /// 执行一轮 MessageBus 长轮询（`Dont-Chunk: true` 稳健模式）。
    pub async fn poll_message_bus(
        &self,
        client_id: &str,
        channels: &[(String, i64)],
        seq: u64,
    ) -> Result<Vec<MessageBusEvent>, DiscourseError> {
        self.poll_message_bus_with_config(client_id, channels, seq, None, None)
            .await
    }

    /// 带可选独立 `long_polling_base_url` 与跨域 `shared_session_key` 的 MessageBus 长轮询。
    pub async fn poll_message_bus_with_config(
        &self,
        client_id: &str,
        channels: &[(String, i64)],
        seq: u64,
        long_polling_base_url: Option<&str>,
        shared_session_key: Option<&str>,
    ) -> Result<Vec<MessageBusEvent>, DiscourseError> {
        if channels.is_empty() {
            return Ok(Vec::new());
        }
        let poll_base_owned = long_polling_base_url
            .map(|s| s.trim().trim_end_matches('/'))
            .filter(|s| s.starts_with("http://") || s.starts_with("https://"))
            .map(str::to_string)
            .unwrap_or_else(|| self.base_url());
        let url = format!("{poll_base_owned}/message-bus/{client_id}/poll");
        let mut form: Vec<(String, String)> = Vec::with_capacity(channels.len() + 1);
        for (channel, last_id) in channels {
            form.push((channel.clone(), last_id.to_string()));
        }
        form.push(("__seq".to_string(), seq.to_string()));

        let mut extra = HeaderMap::new();
        extra.insert("X-SILENCE-LOGGER", HeaderValue::from_static("true"));
        extra.insert("Dont-Chunk", HeaderValue::from_static("true"));
        if let Some(key) = shared_session_key.map(str::trim).filter(|s| !s.is_empty())
            && let Ok(val) = HeaderValue::from_str(key)
        {
            extra.insert("X-Shared-Session-Key", val);
        }

        let long_poll = self.http_long_poll();
        let (_status, text) = self
            .send_request_with_client(
                &long_poll,
                Method::POST,
                &url,
                Some(extra),
                Some(RequestPayload::Form(form)),
                &[],
                Some(RequestPriority::Low),
                None,
            )
            .await?;
        parse_message_bus_events(&text).map_err(|e| DiscourseError::Parse(e.to_string()))
    }

    /// 获取用户公开档案卡片（`/u/{username}.json`）。
    pub async fn fetch_user_profile(&self, username: &str) -> Result<UserProfile, DiscourseError> {
        let mut url = Url::parse(&format!("{}/u", self.base_url()))
            .map_err(|e| DiscourseError::Parse(e.to_string()))?;
        url.path_segments_mut()
            .map_err(|_| DiscourseError::Parse("构造用户主页路径失败".to_string()))?
            .push(&format!("{}.json", username.trim()));
        let (_status, text) = self
            .send_text_allow_statuses(Method::GET, url.as_str(), None, None, &[])
            .await?;
        parse_user_profile_json(&text, &self.base_url())
            .map_err(|e| DiscourseError::Parse(e.to_string()))
    }

    /// 获取用户活跃统计摘要（`/u/{username}/summary.json`）。
    pub async fn fetch_user_summary(
        &self,
        username: &str,
    ) -> Result<UserSummaryStats, DiscourseError> {
        let mut url = Url::parse(&format!("{}/u", self.base_url()))
            .map_err(|e| DiscourseError::Parse(e.to_string()))?;
        url.path_segments_mut()
            .map_err(|_| DiscourseError::Parse("构造用户统计路径失败".to_string()))?
            .push(username.trim())
            .push("summary.json");
        let (_status, text) = self
            .send_text_allow_statuses(Method::GET, url.as_str(), None, None, &[])
            .await?;
        parse_user_summary_json(&text).map_err(|e| DiscourseError::Parse(e.to_string()))
    }

    /// 获取用户快捷名片信息（`GET /u/{username}/card.json`）。
    pub async fn fetch_user_card(
        &self,
        username: &str,
        include_post_count_for: Option<u64>,
    ) -> Result<UserCardInfo, DiscourseError> {
        let mut url = Url::parse(&format!("{}/u", self.base_url()))
            .map_err(|e| DiscourseError::Parse(e.to_string()))?;
        url.path_segments_mut()
            .map_err(|_| DiscourseError::Parse("构造用户卡片路径失败".to_string()))?
            .push(username.trim())
            .push("card.json");
        if let Some(tid) = include_post_count_for {
            url.query_pairs_mut()
                .append_pair("include_post_count_for", &tid.to_string());
        }
        let (_status, text) = self
            .send_text_allow_statuses(Method::GET, url.as_str(), None, None, &[])
            .await?;
        parse_user_card_json(&text, &self.base_url())
            .map_err(|e| DiscourseError::Parse(e.to_string()))
    }

    /// 关注指定用户（`PUT /follow/{username}`）。
    pub async fn follow_user(&self, username: &str) -> Result<(), DiscourseError> {
        let scope = self.begin_pinned_write_session();
        let client = scope.client();
        client.ensure_csrf_for_write().await?;
        let mut url = Url::parse(&format!("{}/follow", client.base_url()))
            .map_err(|e| DiscourseError::Parse(e.to_string()))?;
        url.path_segments_mut()
            .map_err(|_| DiscourseError::Parse("构造关注路径失败".to_string()))?
            .push(username.trim());
        let _ = client
            .send_text_allow_statuses(Method::PUT, url.as_str(), None, None, &[])
            .await?;
        Ok(())
    }

    /// 取消关注指定用户（`DELETE /follow/{username}`）。
    pub async fn unfollow_user(&self, username: &str) -> Result<(), DiscourseError> {
        let scope = self.begin_pinned_write_session();
        let client = scope.client();
        client.ensure_csrf_for_write().await?;
        let mut url = Url::parse(&format!("{}/follow", client.base_url()))
            .map_err(|e| DiscourseError::Parse(e.to_string()))?;
        url.path_segments_mut()
            .map_err(|_| DiscourseError::Parse("构造取消关注路径失败".to_string()))?
            .push(username.trim());
        let _ = client
            .send_text_allow_statuses(Method::DELETE, url.as_str(), None, None, &[])
            .await?;
        Ok(())
    }

    /// 拉取用户动态（`filter="5"` 为回复，`"1"` 为点赞，`offset` 分页）。
    pub async fn fetch_user_actions(
        &self,
        username: &str,
        filter: &str,
        offset: u32,
    ) -> Result<Vec<UserActionItem>, DiscourseError> {
        let mut url = Url::parse(&format!("{}/user_actions.json", self.base_url()))
            .map_err(|e| DiscourseError::Parse(e.to_string()))?;
        {
            let mut pairs = url.query_pairs_mut();
            pairs.append_pair("username", username.trim());
            pairs.append_pair("offset", &offset.to_string());
            if !filter.trim().is_empty() {
                pairs.append_pair("filter", filter.trim());
            }
        }
        let (_status, text) = self
            .send_text_allow_statuses(Method::GET, url.as_str(), None, None, &[])
            .await?;
        parse_user_actions_json(&text, &self.base_url())
            .map_err(|e| DiscourseError::Parse(e.to_string()))
    }

    /// 获取用户全部已获徽章（`GET /user-badges/{username}.json?grouped=true`）。
    pub async fn fetch_user_badges(
        &self,
        username: &str,
    ) -> Result<Vec<UserBadgeItem>, DiscourseError> {
        let mut url = Url::parse(&format!("{}/user-badges", self.base_url()))
            .map_err(|e| DiscourseError::Parse(e.to_string()))?;
        url.path_segments_mut()
            .map_err(|_| DiscourseError::Parse("构造用户徽章路径失败".to_string()))?
            .push(&format!("{}.json", username.trim().to_ascii_lowercase()));
        url.query_pairs_mut().append_pair("grouped", "true");
        let (_status, text) = self
            .send_text_allow_statuses(Method::GET, url.as_str(), None, None, &[])
            .await?;
        parse_user_badges_json(&text, &self.base_url())
            .map_err(|e| DiscourseError::Parse(e.to_string()))
    }

    /// 切换个人名片徽章星标展示状态（`PUT /user_badges/{user_badge_id}/toggle_favorite`）。
    pub async fn toggle_favorite_user_badge(&self, user_badge_id: u64) -> Result<(), DiscourseError> {
        let scope = self.begin_pinned_write_session();
        let client = scope.client();
        client.ensure_csrf_for_write().await?;
        let url = format!(
            "{}/user_badges/{user_badge_id}/toggle_favorite",
            client.base_url()
        );
        let _ = client
            .send_text_allow_statuses(Method::PUT, &url, None, None, &[])
            .await?;
        Ok(())
    }

    /// 拉取群组目录（`GET /groups.json`）。
    pub async fn fetch_groups(
        &self,
        filter: Option<&str>,
        group_type: Option<&str>,
        page: u32,
    ) -> Result<GroupDirectoryPage, DiscourseError> {
        let mut url = Url::parse(&format!("{}/groups.json", self.base_url()))
            .map_err(|e| DiscourseError::Parse(e.to_string()))?;
        {
            let mut pairs = url.query_pairs_mut();
            pairs.append_pair("page", &page.to_string());
            if let Some(f) = filter.map(str::trim).filter(|s| !s.is_empty()) {
                pairs.append_pair("filter", f);
            }
            if let Some(tp) = group_type.map(str::trim).filter(|s| !s.is_empty()) {
                pairs.append_pair("type", tp);
            }
        }
        let (_status, text) = self
            .send_text_allow_statuses(Method::GET, url.as_str(), None, None, &[])
            .await?;
        parse_groups_json(&text, &self.base_url())
            .map_err(|e| DiscourseError::Parse(e.to_string()))
    }

    /// 加入公开群组（`PUT /groups/{group_id}/join.json`）。
    pub async fn join_group(&self, group_id: u64) -> Result<(), DiscourseError> {
        let scope = self.begin_pinned_write_session();
        let client = scope.client();
        client.ensure_csrf_for_write().await?;
        let url = format!("{}/groups/{group_id}/join.json", client.base_url());
        let _ = client
            .send_text_allow_statuses(Method::PUT, &url, None, None, &[])
            .await?;
        Ok(())
    }

    /// 退出群组（`DELETE /groups/{group_id}/leave.json`）。
    pub async fn leave_group(&self, group_id: u64) -> Result<(), DiscourseError> {
        let scope = self.begin_pinned_write_session();
        let client = scope.client();
        client.ensure_csrf_for_write().await?;
        let url = format!("{}/groups/{group_id}/leave.json", client.base_url());
        let _ = client
            .send_text_allow_statuses(Method::DELETE, &url, None, None, &[])
            .await?;
        Ok(())
    }

    /// 请求 `https://connect.linux.do/` 并解析信任等级周期达标进度。
    pub async fn fetch_connect_trust_level(
        &self,
        current_level: u8,
    ) -> Result<TrustLevelProgress, DiscourseError> {
        let (final_url, html) = self
            .get_html_with_sso_redirects("https://connect.linux.do/")
            .await?;
        if final_url.trim_end_matches('/').ends_with("/login") {
            return Err(DiscourseError::Unauthorized);
        }
        parse_connect_trust_level_html(&html, current_level).map_err(DiscourseError::Parse)
    }

    /// 按路径段分页获取标准 TopicList（供发帖历史、浏览历史、私信收发复用）。
    async fn fetch_topic_list_at_segments(
        &self,
        segments: &[&str],
        page: u32,
    ) -> Result<TopicListPage, DiscourseError> {
        let mut url = Url::parse(&self.base_url())
            .map_err(|e| DiscourseError::Parse(e.to_string()))?;
        {
            let mut path = url
                .path_segments_mut()
                .map_err(|_| DiscourseError::Parse("构造话题列表路径失败".to_string()))?;
            for seg in segments {
                path.push(seg);
            }
        }
        if page > 0 {
            url.query_pairs_mut().append_pair("page", &page.to_string());
        }
        let (_status, text) = self
            .send_text_allow_statuses(Method::GET, url.as_str(), None, None, &[])
            .await?;
        parse_topic_list_json(&text, &self.base_url(), page).map_err(|e| {
            let preview: String = text.chars().take(120).collect();
            warn!(url = %sanitize_url_for_log(url.as_str()), page, body_preview = %preview, "解析话题列表 JSON 失败: {e}");
            DiscourseError::Parse(e.to_string())
        })
    }

    /// 拉取指定用户发布过的话题列表。
    pub async fn fetch_user_created_topics(
        &self,
        username: &str,
        page: u32,
    ) -> Result<TopicListPage, DiscourseError> {
        let file = format!("{}.json", username.trim());
        self.fetch_topic_list_at_segments(&["topics", "created-by", &file], page)
            .await
    }

    /// 拉取云端浏览历史（`/read.json`）。
    pub async fn fetch_browsing_history(&self, page: u32) -> Result<TopicListPage, DiscourseError> {
        self.fetch_topic_list_at_segments(&["read.json"], page).await
    }

    /// 拉取站内私信会话列表（`sent=false` 为收件箱，`sent=true` 为已发送）。
    pub async fn fetch_private_messages(
        &self,
        username: &str,
        sent: bool,
        page: u32,
    ) -> Result<TopicListPage, DiscourseError> {
        let endpoint = if sent {
            "private-messages-sent"
        } else {
            "private-messages"
        };
        let file = format!("{}.json", username.trim());
        self.fetch_topic_list_at_segments(&["topics", endpoint, &file], page)
            .await
    }

    /// 拉取用户书签清单（`/u/{username}/bookmarks.json`）。
    pub async fn fetch_user_bookmarks(
        &self,
        username: &str,
        page: u32,
    ) -> Result<Vec<BookmarkEntry>, DiscourseError> {
        let mut url = Url::parse(&format!("{}/u", self.base_url()))
            .map_err(|e| DiscourseError::Parse(e.to_string()))?;
        url.path_segments_mut()
            .map_err(|_| DiscourseError::Parse("构造用户书签路径失败".to_string()))?
            .push(username.trim())
            .push("bookmarks.json");
        if page > 0 {
            url.query_pairs_mut().append_pair("page", &page.to_string());
        }
        let (_status, text) = self
            .send_text_allow_statuses(Method::GET, url.as_str(), None, None, &[])
            .await?;
        parse_user_bookmarks_json(&text).map_err(|e| DiscourseError::Parse(e.to_string()))
    }

    /// 发送站内私信主题（`archetype=private_message`）。
    pub async fn create_private_message(
        &self,
        title: &str,
        raw: &str,
        recipients: &[String],
    ) -> Result<CreatePostOutcome, DiscourseError> {
        let scope = self.begin_pinned_write_session();
        let client = scope.client();
        client.ensure_csrf_for_write().await?;
        let target_recipients = recipients
            .iter()
            .map(|r| r.trim().trim_start_matches('@'))
            .filter(|r| !r.is_empty())
            .collect::<Vec<_>>()
            .join(",");
        let form = vec![
            ("title".to_string(), title.to_string()),
            ("raw".to_string(), raw.to_string()),
            ("archetype".to_string(), "private_message".to_string()),
            ("target_recipients".to_string(), target_recipients),
        ];
        let url = format!("{}/posts.json", client.base_url());
        let (status, text) = client
            .send_text_with_priority_and_timeout(
                Method::POST,
                &url,
                None,
                Some(form),
                &[],
                Some(RequestPriority::High),
                Some(WRITE_REQUEST_TIMEOUT),
            )
            .await?;
        parse_create_post_outcome_checked(status, &text, &client.base_url())
    }

    /// 拉取当前用户的 Discourse Chat 频道列表及未读统计（`/chat/api/me/channels`）。
    pub async fn fetch_my_chat_channels(&self) -> Result<MyChatChannels, DiscourseError> {
        let url = format!("{}/chat/api/me/channels", self.base_url());
        let (_status, text) = self
            .send_text_with_priority(
                Method::GET,
                &url,
                None,
                None,
                &[],
                Some(RequestPriority::Low),
            )
            .await?;
        parse_my_chat_channels_json(&text, &self.base_url())
            .map_err(|e| DiscourseError::Parse(e.to_string()))
    }

    /// 拉取指定 Chat 频道的消息列表（支持向更早消息游标翻页）。
    pub async fn fetch_chat_messages(
        &self,
        channel_id: u64,
        before_message_id: Option<u64>,
        page_size: u32,
    ) -> Result<ChatMessagesPage, DiscourseError> {
        let mut url = Url::parse(&format!(
            "{}/chat/api/channels/{channel_id}/messages",
            self.base_url()
        ))
        .map_err(|e| DiscourseError::Parse(e.to_string()))?;
        {
            let mut pairs = url.query_pairs_mut();
            pairs.append_pair("page_size", &page_size.clamp(1, 50).to_string());
            if let Some(target_id) = before_message_id {
                pairs.append_pair("direction", "past");
                pairs.append_pair("target_message_id", &target_id.to_string());
            }
        }
        let (_status, text) = self
            .send_text_allow_statuses(Method::GET, url.as_str(), None, None, &[])
            .await?;
        parse_chat_messages_json(&text, channel_id, &self.base_url())
            .map_err(|e| DiscourseError::Parse(e.to_string()))
    }

    /// 在 Chat 频道发送消息（`POST /chat/{channel_id}`）。
    pub async fn send_chat_message(
        &self,
        channel_id: u64,
        message: &str,
        in_reply_to_id: Option<u64>,
    ) -> Result<Option<u64>, DiscourseError> {
        self.send_chat_message_ext(channel_id, message, in_reply_to_id, None, &[])
            .await
    }

    /// 在 Chat 频道或指定 Thread 内发送消息（支持附带 `upload_ids` 图片/文件）。
    pub async fn send_chat_message_ext(
        &self,
        channel_id: u64,
        message: &str,
        in_reply_to_id: Option<u64>,
        thread_id: Option<u64>,
        upload_ids: &[u64],
    ) -> Result<Option<u64>, DiscourseError> {
        let scope = self.begin_pinned_write_session();
        let client = scope.client();
        client.ensure_csrf_for_write().await?;
        let url = format!("{}/chat/{channel_id}", client.base_url());
        let mut body = serde_json::Map::new();
        body.insert(
            "message".to_string(),
            serde_json::Value::String(message.to_string()),
        );
        if let Some(reply_id) = in_reply_to_id {
            body.insert(
                "in_reply_to_id".to_string(),
                serde_json::Value::Number(reply_id.into()),
            );
        }
        if let Some(tid) = thread_id {
            body.insert(
                "thread_id".to_string(),
                serde_json::Value::Number(tid.into()),
            );
        }
        if !upload_ids.is_empty() {
            body.insert(
                "upload_ids".to_string(),
                serde_json::Value::Array(
                    upload_ids
                        .iter()
                        .map(|&id| serde_json::Value::Number(id.into()))
                        .collect(),
                ),
            );
        }
        let http = client.http_no_redirect();
        let (status, text) = client
            .send_request_with_client(
                &http,
                Method::POST,
                &url,
                None,
                Some(RequestPayload::Json(serde_json::Value::Object(body))),
                &[],
                Some(RequestPriority::High),
                None,
            )
            .await?;
        let val: serde_json::Value = serde_json::from_str(&text)
            .map_err(|e| classify_write_parse_error(status, &text, e.to_string()))?;
        Ok(val
            .get("message_id")
            .and_then(|v| v.as_u64())
            .or_else(|| {
                val.get("chat_message")
                    .and_then(|m| m.get("id"))
                    .and_then(|v| v.as_u64())
            }))
    }

    /// 切换指定 Chat 消息上的表情回应（`PUT /chat/{channel_id}/react/{message_id}`）。
    pub async fn toggle_chat_reaction(
        &self,
        channel_id: u64,
        message_id: u64,
        emoji: &str,
        add: bool,
    ) -> Result<(), DiscourseError> {
        let scope = self.begin_pinned_write_session();
        let client = scope.client();
        client.ensure_csrf_for_write().await?;
        let url = format!("{}/chat/{channel_id}/react/{message_id}", client.base_url());
        let body = serde_json::json!({
            "emoji": emoji,
            "react_action": if add { "add" } else { "remove" },
        });
        let http = client.http_no_redirect();
        let (_status, _text) = client
            .send_request_with_client(
                &http,
                Method::PUT,
                &url,
                None,
                Some(RequestPayload::Json(body)),
                &[],
                Some(RequestPriority::High),
                None,
            )
            .await?;
        Ok(())
    }

    /// 上报 Chat 频道已读进度。
    pub async fn mark_chat_channel_read(
        &self,
        channel_id: u64,
        message_id: Option<u64>,
    ) -> Result<(), DiscourseError> {
        let scope = self.begin_pinned_write_session();
        let client = scope.client();
        client.ensure_csrf_for_write().await?;
        let mut url = Url::parse(&format!(
            "{}/chat/api/channels/{channel_id}/read",
            client.base_url()
        ))
        .map_err(|e| DiscourseError::Parse(e.to_string()))?;
        if let Some(mid) = message_id {
            url.query_pairs_mut()
                .append_pair("message_id", &mid.to_string());
        }
        let (_status, _text) = client
            .send_text_allow_statuses(Method::PUT, url.as_str(), None, None, &[])
            .await?;
        Ok(())
    }

    /// 浏览所有可发现的公开 Chat 频道（含未加入频道，`GET /chat/api/channels`）。
    pub async fn browse_chat_channels(
        &self,
        filter: Option<&str>,
        offset: u32,
        limit: u32,
    ) -> Result<Vec<ChatChannelItem>, DiscourseError> {
        let mut url = Url::parse(&format!("{}/chat/api/channels", self.base_url()))
            .map_err(|e| DiscourseError::Parse(e.to_string()))?;
        {
            let mut pairs = url.query_pairs_mut();
            pairs.append_pair("offset", &offset.to_string());
            pairs.append_pair("limit", &limit.clamp(1, 50).to_string());
            pairs.append_pair("status", "open");
            if let Some(f) = filter.map(str::trim).filter(|s| !s.is_empty()) {
                pairs.append_pair("filter", f);
            }
        }
        let (_status, text) = self
            .send_text_allow_statuses(Method::GET, url.as_str(), None, None, &[])
            .await?;
        parse_browse_chat_channels_json(&text, &self.base_url())
            .map_err(|e| DiscourseError::Parse(e.to_string()))
    }

    /// 加入并关注公开 Chat 频道（`POST /chat/api/channels/{id}/memberships/me`）。
    pub async fn join_chat_channel(&self, channel_id: u64) -> Result<(), DiscourseError> {
        let scope = self.begin_pinned_write_session();
        let client = scope.client();
        client.ensure_csrf_for_write().await?;
        let url = format!(
            "{}/chat/api/channels/{channel_id}/memberships/me",
            client.base_url()
        );
        let _ = client
            .send_text_allow_statuses(Method::POST, &url, None, None, &[])
            .await?;
        Ok(())
    }

    /// 退出或取消关注 Chat 频道（`DELETE /chat/api/channels/{id}/memberships/me/follows`）。
    pub async fn leave_chat_channel(&self, channel_id: u64) -> Result<(), DiscourseError> {
        let scope = self.begin_pinned_write_session();
        let client = scope.client();
        client.ensure_csrf_for_write().await?;
        let url = format!(
            "{}/chat/api/channels/{channel_id}/memberships/me/follows",
            client.base_url()
        );
        let _ = client
            .send_text_allow_statuses(Method::DELETE, &url, None, None, &[])
            .await?;
        Ok(())
    }

    /// 拉取指定 Chat Thread 消息流（`GET /chat/api/channels/{id}/threads/{thread_id}/messages`）。
    pub async fn fetch_chat_thread_messages(
        &self,
        channel_id: u64,
        thread_id: u64,
        target_message_id: Option<u64>,
        page_size: u32,
    ) -> Result<ChatMessagesPage, DiscourseError> {
        let mut url = Url::parse(&format!(
            "{}/chat/api/channels/{channel_id}/threads/{thread_id}/messages",
            self.base_url()
        ))
        .map_err(|e| DiscourseError::Parse(e.to_string()))?;
        {
            let mut pairs = url.query_pairs_mut();
            pairs.append_pair("page_size", &page_size.clamp(1, 50).to_string());
            if let Some(tid) = target_message_id {
                pairs.append_pair("direction", "past");
                pairs.append_pair("target_message_id", &tid.to_string());
            }
        }
        let (_status, text) = self
            .send_text_allow_statuses(Method::GET, url.as_str(), None, None, &[])
            .await?;
        parse_chat_messages_json(&text, channel_id, &self.base_url())
            .map_err(|e| DiscourseError::Parse(e.to_string()))
    }

    /// 为指定消息创建或关联一个 Thread 消息串（`POST /chat/api/channels/{id}/threads`）。
    pub async fn create_chat_thread(
        &self,
        channel_id: u64,
        original_message_id: u64,
    ) -> Result<u64, DiscourseError> {
        let scope = self.begin_pinned_write_session();
        let client = scope.client();
        client.ensure_csrf_for_write().await?;
        let url = format!(
            "{}/chat/api/channels/{channel_id}/threads",
            client.base_url()
        );
        let http = client.http_no_redirect();
        let (status, text) = client
            .send_request_with_client(
                &http,
                Method::POST,
                &url,
                None,
                Some(RequestPayload::Json(serde_json::json!({
                    "original_message_id": original_message_id
                }))),
                &[],
                Some(RequestPriority::High),
                None,
            )
            .await?;
        parse_create_chat_thread_json(&text)
            .map_err(|e| classify_write_parse_error(status, &text, e))
    }

    /// 搜索 Chat 消息（`channel_id` 可选指定当前频道；`GET /chat/api/search`）。
    pub async fn search_chat_messages(
        &self,
        query: &str,
        channel_id: Option<u64>,
        offset: u32,
        limit: u32,
    ) -> Result<ChatSearchPage, DiscourseError> {
        let mut url = Url::parse(&format!("{}/chat/api/search", self.base_url()))
            .map_err(|e| DiscourseError::Parse(e.to_string()))?;
        {
            let mut pairs = url.query_pairs_mut();
            pairs.append_pair("query", query.trim());
            pairs.append_pair("offset", &offset.to_string());
            pairs.append_pair("limit", &limit.clamp(1, 40).to_string());
            if let Some(cid) = channel_id {
                pairs.append_pair("channel_id", &cid.to_string());
            }
        }
        let (_status, text) = self
            .send_text_allow_statuses(Method::GET, url.as_str(), None, None, &[])
            .await?;
        parse_chat_search_json(&text, &self.base_url())
            .map_err(|e| DiscourseError::Parse(e.to_string()))
    }

    /// 拉取首页 HTML 并提取 `data-preloaded` 站点限制与 MessageBus 配置。
    pub async fn fetch_preloaded_site_config(&self) -> Result<PreloadedSiteConfig, DiscourseError> {
        let direct_sync_ctx = self.capture_direct_sync_context();
        let url = format!("{}/", self.base_url());
        let mut extra = HeaderMap::new();
        extra.insert(
            ACCEPT,
            HeaderValue::from_static(
                "text/html,application/xhtml+xml,application/xml;q=0.9,*/*;q=0.8",
            ),
        );
        let (_status, html, response_seq) = self
            .send_text_with_priority_and_response_seq(
                Method::GET,
                &url,
                Some(extra),
                None,
                &[],
                Some(RequestPriority::Low),
                None,
            )
            .await?;
        let cfg = parse_preloaded_site_config_html(&html).map_err(DiscourseError::Parse)?;
        self.apply_preloaded_config_with_context(&cfg, response_seq, direct_sync_ctx.as_ref());
        Ok(cfg)
    }

    /// 一次首页 HTML 请求提取首屏所需的用户、板块、话题与 CDN/CSRF 配置，避免冷启动多路并发。
    pub async fn fetch_preloaded_home_snapshot(&self) -> Result<PreloadedHomeSnapshot, DiscourseError> {
        let direct_sync_ctx = self.capture_direct_sync_context();
        let url = format!("{}/", self.base_url());
        let mut extra = HeaderMap::new();
        extra.insert(
            ACCEPT,
            HeaderValue::from_static(
                "text/html,application/xhtml+xml,application/xml;q=0.9,image/avif,image/webp,*/*;q=0.8",
            ),
        );
        extra.insert("Sec-Fetch-Site", HeaderValue::from_static("none"));
        let (_status, html, response_seq) = self
            .send_text_with_priority_and_response_seq(
                Method::GET,
                &url,
                Some(extra),
                None,
                &[],
                Some(RequestPriority::Normal),
                None,
            )
            .await?;
        let snap =
            parse_preloaded_home_html(&html, &self.base_url()).map_err(DiscourseError::Parse)?;
        self.apply_preloaded_config_with_context(
            &snap.config,
            response_seq,
            direct_sync_ctx.as_ref(),
        );
        info!(
            cdn_url = ?snap.config.cdn_url,
            has_user = snap.current_user.is_some(),
            has_site = snap.site_info.is_some(),
            topics_count = snap.topic_list.as_ref().map(|t| t.topics.len()).unwrap_or(0),
            "首页预加载快照提取完成"
        );
        Ok(snap)
    }

    /// 给指定楼层发送一条 Boost 微反应气泡（`POST /discourse-boosts/posts/{post_id}/boosts.json`）。
    pub async fn create_post_boost(
        &self,
        post_id: u64,
        raw: &str,
    ) -> Result<PostBoost, DiscourseError> {
        let scope = self.begin_pinned_write_session();
        let client = scope.client();
        client.ensure_csrf_for_write().await?;
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return Err(DiscourseError::HttpStatus {
                status: 422,
                body_preview: "Boost 内容不能为空".to_string(),
            });
        }
        let url = format!(
            "{}/discourse-boosts/posts/{post_id}/boosts.json",
            client.base_url()
        );
        let form = vec![("raw".to_string(), trimmed.to_string())];
        let (status, text) = client
            .send_text_allow_statuses(Method::POST, &url, None, Some(form), &[])
            .await?;
        parse_post_boost_json(&text, &client.base_url())
            .map_err(|e| classify_write_parse_error(status, &text, e.to_string()))
    }

    /// 删除指定 Boost（`DELETE /discourse-boosts/boosts/{boost_id}.json`）。
    pub async fn delete_post_boost(&self, boost_id: i64) -> Result<(), DiscourseError> {
        let scope = self.begin_pinned_write_session();
        let client = scope.client();
        client.ensure_csrf_for_write().await?;
        let url = format!(
            "{}/discourse-boosts/boosts/{boost_id}.json",
            client.base_url()
        );
        let _ = client
            .send_text_allow_statuses(Method::DELETE, &url, None, None, &[])
            .await?;
        Ok(())
    }

    /// 投票或改投指定楼层 Poll（`PUT /polls/vote`）。
    pub async fn vote_poll(
        &self,
        post_id: u64,
        poll_name: &str,
        options: &[String],
    ) -> Result<(PostPoll, Vec<String>), DiscourseError> {
        let scope = self.begin_pinned_write_session();
        let client = scope.client();
        client.ensure_csrf_for_write().await?;
        let url = format!("{}/polls/vote", client.base_url());
        let mut form = vec![
            ("post_id".to_string(), post_id.to_string()),
            ("poll_name".to_string(), poll_name.trim().to_string()),
        ];
        for opt in options {
            form.push(("options[]".to_string(), opt.clone()));
        }
        let (status, text) = client
            .send_text_allow_statuses(Method::PUT, &url, None, Some(form), &[])
            .await?;
        parse_poll_vote_response_json(&text, options)
            .map_err(|e| classify_write_parse_error(status, &text, e.to_string()))
    }

    /// 撤销指定楼层 Poll 的当前投票（`DELETE /polls/vote`）。
    pub async fn remove_poll_vote(
        &self,
        post_id: u64,
        poll_name: &str,
    ) -> Result<PostPoll, DiscourseError> {
        let scope = self.begin_pinned_write_session();
        let client = scope.client();
        client.ensure_csrf_for_write().await?;
        let url = format!("{}/polls/vote", client.base_url());
        let form = vec![
            ("post_id".to_string(), post_id.to_string()),
            ("poll_name".to_string(), poll_name.trim().to_string()),
        ];
        let (status, text) = client
            .send_text_allow_statuses(Method::DELETE, &url, None, Some(form), &[])
            .await?;
        parse_poll_only_response_json(&text)
            .map_err(|e| classify_write_parse_error(status, &text, e.to_string()))
    }

    /// 编辑器 `@` 提及用户/群组自动补全检索（注意：不传 `category_id=0` 避免 404）。
    pub async fn search_users_for_mention(
        &self,
        term: &str,
        topic_id: Option<u64>,
        category_id: Option<u32>,
        limit: u32,
    ) -> Result<(Vec<MentionUserCandidate>, Vec<MentionGroupCandidate>), DiscourseError> {
        let mut url = Url::parse(&format!("{}/u/search/users.json", self.base_url()))
            .map_err(|e| DiscourseError::Parse(e.to_string()))?;
        {
            let mut pairs = url.query_pairs_mut();
            pairs.append_pair("term", term.trim());
            pairs.append_pair("include_groups", "true");
            pairs.append_pair("limit", &limit.clamp(1, 20).to_string());
            if let Some(tid) = topic_id {
                pairs.append_pair("topic_id", &tid.to_string());
            }
            if let Some(cid) = category_id.filter(|&id| id > 0) {
                pairs.append_pair("category_id", &cid.to_string());
            }
        }
        let (_status, text) = self
            .send_text_allow_statuses(Method::GET, url.as_str(), None, None, &[])
            .await?;
        parse_mention_search_json(&text, &self.base_url())
            .map_err(|e| DiscourseError::Parse(e.to_string()))
    }

    /// 编辑器 `#` 分类/标签自动补全检索（`GET /hashtags/search.json`）。
    pub async fn search_hashtags(
        &self,
        term: &str,
    ) -> Result<Vec<HashtagCandidate>, DiscourseError> {
        let mut url = Url::parse(&format!("{}/hashtags/search.json", self.base_url()))
            .map_err(|e| DiscourseError::Parse(e.to_string()))?;
        {
            let mut pairs = url.query_pairs_mut();
            pairs.append_pair("term", term.trim());
            pairs.append_pair("order[]", "category");
            pairs.append_pair("order[]", "tag");
        }
        let (_status, text) = self
            .send_text_allow_statuses(Method::GET, url.as_str(), None, None, &[])
            .await?;
        parse_hashtags_search_json(&text).map_err(|e| DiscourseError::Parse(e.to_string()))
    }

    /// 上传编辑器图片或附件字节流：优先走 `/uploads.json?client_id=...`，必要时自动回退 S3 直传。
    pub async fn upload_composer_bytes(
        &self,
        filename: &str,
        content_type: &str,
        bytes: Vec<u8>,
    ) -> Result<UploadResult, DiscourseError> {
        let scope = self.begin_pinned_write_session();
        let client = scope.client();
        client.ensure_csrf_for_write().await?;
        let clean_name = if filename.trim().is_empty() {
            "attachment.bin"
        } else {
            filename.trim()
        };
        let upload_client_id = uuid::Uuid::new_v4().simple().to_string();
        let url = format!(
            "{}/uploads.json?client_id={upload_client_id}",
            client.base_url()
        );

        let http = client.http_no_redirect();
        let standard_res = client
            .send_request_with_client(
                &http,
                Method::POST,
                &url,
                None,
                Some(RequestPayload::Multipart {
                    fields: vec![
                        ("upload_type".to_string(), "composer".to_string()),
                        ("synchronous".to_string(), "true".to_string()),
                    ],
                    file_field: "file".to_string(),
                    filename: clean_name.to_string(),
                    content_type: content_type.to_string(),
                    bytes: bytes.clone(),
                }),
                &[],
                Some(RequestPriority::Normal),
                Some(WRITE_REQUEST_TIMEOUT),
            )
            .await;

        match standard_res {
            Ok((status, text)) => parse_upload_result_json(&text, clean_name, &client.base_url())
                .map_err(|e| classify_write_parse_error(status, &text, e.to_string())),
            Err(err @ DiscourseError::HttpStatus { status: 404 | 422, .. }) => {
                debug!(
                    filename = %clean_name,
                    "常规 /uploads.json 返回 404/422，尝试 S3 直传回退"
                );
                match client
                    .upload_s3_presigned_or_multipart(clean_name, content_type, &bytes)
                    .await
                {
                    Ok(res) => Ok(res),
                    Err(s3_err) => {
                        warn!(error = %s3_err, "S3 直传回退失败");
                        if s3_err.is_write_outcome_uncertain() || s3_err.is_timeout() {
                            Err(s3_err)
                        } else {
                            Err(err)
                        }
                    }
                }
            }
            Err(err) => Err(err),
        }
    }

    async fn post_upload_control_json(
        &self,
        action: &str,
        body: serde_json::Value,
    ) -> Result<serde_json::Value, DiscourseError> {
        let url = format!("{}/uploads/{action}.json", self.base_url());
        let http = self.http_no_redirect();
        let (status, text) = self
            .send_request_with_client(
                &http,
                Method::POST,
                &url,
                None,
                Some(RequestPayload::Json(body)),
                &[],
                Some(RequestPriority::Normal),
                Some(WRITE_REQUEST_TIMEOUT),
            )
            .await?;
        serde_json::from_str::<serde_json::Value>(&text).map_err(|e| {
            classify_write_parse_error(status, &text, format!("解析 /uploads/{action}.json 失败: {e}"))
        })
    }

    fn build_storage_put_client(&self) -> Result<Client, DiscourseError> {
        let proxy_url = self
            .inner
            .proxy_url
            .read()
            .ok()
            .and_then(|g| g.clone());
        let mut builder = Client::builder()
            .redirect(wreq::redirect::Policy::none())
            .timeout(Duration::from_secs(120))
            .connect_timeout(Duration::from_secs(30));
        if let Some(raw) = proxy_url.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            let proxy = wreq::Proxy::all(raw)
                .map_err(|e| DiscourseError::Network(format!("存储直传代理无效: {e}")))?;
            builder = builder.proxy(proxy);
        }
        builder
            .build()
            .map_err(|e| DiscourseError::Network(format!("创建存储直传客户端失败: {e}")))
    }

    async fn put_presigned_s3_bytes(
        storage: &Client,
        raw_url: &str,
        content_type: &str,
        bytes: Vec<u8>,
    ) -> Result<Option<String>, DiscourseError> {
        let parsed = Url::parse(raw_url).map_err(|e| DiscourseError::Parse(e.to_string()))?;
        if parsed.scheme() != "https"
            || parsed.host_str().is_none_or(str::is_empty)
            || !parsed.username().is_empty()
            || parsed.fragment().is_some()
        {
            return Err(DiscourseError::Parse("无效的预签名上传地址".to_string()));
        }
        let mime = if content_type.trim().is_empty() {
            "application/octet-stream"
        } else {
            content_type.trim()
        };
        let resp = storage
            .put(parsed.as_str())
            .header("Content-Type", mime)
            .header("Content-Length", bytes.len().to_string())
            .body(bytes)
            .send()
            .await
            .map_err(map_wreq_send_error)?;
        let status = resp.status().as_u16();
        let etag = resp
            .headers()
            .get("etag")
            .and_then(|v| v.to_str().ok())
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
        if !(200..300).contains(&status) {
            let preview: String = resp
                .text()
                .await
                .unwrap_or_default()
                .chars()
                .take(160)
                .collect();
            return Err(DiscourseError::HttpStatus {
                status,
                body_preview: preview,
            });
        }
        Ok(etag)
    }

    async fn upload_s3_presigned_or_multipart(
        &self,
        filename: &str,
        content_type: &str,
        bytes: &[u8],
    ) -> Result<UploadResult, DiscourseError> {
        let storage = self.build_storage_put_client()?;
        let size = bytes.len();

        // 1. 优先单文件 presigned PUT（< 5 MiB 常见形态）
        if size < 5 * 1024 * 1024
            && let Ok(presigned) = self
                .post_upload_control_json(
                    "generate-presigned-put",
                    serde_json::json!({
                        "file_name": filename,
                        "file_size": size,
                        "type": "composer",
                    }),
                )
                .await
            && let (Some(put_url), Some(uid)) = (
                presigned.get("url").and_then(|v| v.as_str()),
                presigned.get("unique_identifier").and_then(|v| v.as_str()),
            )
        {
            Self::put_presigned_s3_bytes(&storage, put_url, content_type, bytes.to_vec()).await?;
            let completed = self
                .post_upload_control_json(
                    "complete-external-upload",
                    serde_json::json!({ "unique_identifier": uid }),
                )
                .await?;
            let text = serde_json::to_string(&completed)
                .map_err(|e| DiscourseError::Parse(e.to_string()))?;
            return parse_upload_result_json(&text, filename, &self.base_url())
                .map_err(|e| classify_write_parse_error(200, &text, e.to_string()));
        }

        // 2. 分片直传（create-multipart -> batch-presign-multipart-parts -> PUT -> complete-multipart）
        let part_size = if size >= 500 * 1024 * 1024 {
            20 * 1024 * 1024
        } else if size >= 100 * 1024 * 1024 {
            10 * 1024 * 1024
        } else {
            5 * 1024 * 1024
        };
        let part_count = size.max(1).div_ceil(part_size);
        let created = self
            .post_upload_control_json(
                "create-multipart",
                serde_json::json!({
                    "file_name": filename,
                    "file_size": size,
                    "upload_type": "composer",
                }),
            )
            .await?;
        let external_id = created
            .get("external_upload_identifier")
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
            .ok_or_else(|| DiscourseError::ResponseParse {
                status: 200,
                message: "缺少 external_upload_identifier".to_string(),
            })?
            .to_string();
        let unique_id = created
            .get("unique_identifier")
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
            .ok_or_else(|| DiscourseError::ResponseParse {
                status: 200,
                message: "缺少 unique_identifier".to_string(),
            })?
            .to_string();

        let multipart_res: Result<serde_json::Value, DiscourseError> = async {
            let mut parts_payload = Vec::with_capacity(part_count);
            for batch_start in (1..=part_count).step_by(5) {
                let batch_end = (batch_start + 5).min(part_count + 1);
                let part_numbers: Vec<usize> = (batch_start..batch_end).collect();
                let signed = self
                    .post_upload_control_json(
                        "batch-presign-multipart-parts",
                        serde_json::json!({
                            "unique_identifier": unique_id,
                            "part_numbers": part_numbers,
                        }),
                    )
                    .await?;
                let urls = signed
                    .get("presigned_urls")
                    .and_then(|v| v.as_object())
                    .ok_or_else(|| DiscourseError::ResponseParse {
                        status: 200,
                        message: "缺少分片签名 presigned_urls".to_string(),
                    })?;
                for number in part_numbers {
                    let key = number.to_string();
                    let put_url = urls
                        .get(&key)
                        .and_then(|v| v.as_str())
                        .ok_or_else(|| DiscourseError::ResponseParse {
                            status: 200,
                            message: format!("缺少第 {number} 片签名地址"),
                        })?;
                    let offset = (number - 1) * part_size;
                    let end = (offset + part_size).min(size);
                    let chunk = bytes.get(offset..end).unwrap_or(&[]).to_vec();
                    let etag = Self::put_presigned_s3_bytes(
                        &storage,
                        put_url,
                        "application/octet-stream",
                        chunk,
                    )
                    .await?
                    .ok_or_else(|| DiscourseError::ResponseParse {
                        status: 200,
                        message: "分片上传响应缺少 ETag".to_string(),
                    })?;
                    parts_payload.push(serde_json::json!({
                        "part_number": number,
                        "etag": etag,
                    }));
                }
            }
            self.post_upload_control_json(
                "complete-multipart",
                serde_json::json!({
                    "unique_identifier": unique_id,
                    "parts": parts_payload,
                }),
            )
            .await
        }
        .await;

        match multipart_res {
            Ok(completed) => {
                let text = serde_json::to_string(&completed)
                    .map_err(|e| DiscourseError::Parse(e.to_string()))?;
                parse_upload_result_json(&text, filename, &self.base_url())
                    .map_err(|e| classify_write_parse_error(200, &text, e.to_string()))
            }
            Err(err) => {
                let _ = self
                    .post_upload_control_json(
                        "abort-multipart",
                        serde_json::json!({
                            "external_upload_identifier": external_id,
                        }),
                    )
                    .await;
                Err(err)
            }
        }
    }

    /// 通用二进制资源拉取（优先透明分流到无 Cookie 的 CDN，失败后在非退避期带调度许可回退原站）。
    pub async fn fetch_raw_resource(
        &self,
        url: &str,
    ) -> Result<(u16, Vec<(String, String)>, Vec<u8>), DiscourseError> {
        let cdn_cfg = self
            .media_cdn_lock()
            .read()
            .map(|g| g.clone())
            .unwrap_or_default();
        let (target_url, used_cdn) = rewrite_media_url_with_cdn(url, &self.base_url(), &cdn_cfg);
        let use_cookies = is_exact_main_host(&target_url, &self.base_url());

        let first_res = self
            .fetch_raw_resource_once(&target_url, use_cookies, &cdn_cfg, None)
            .await;

        let retry_fallback = match &first_res {
            Err(_) => used_cdn,
            Ok((status, _, _)) => used_cdn && matches!(*status, 403 | 404 | 500..=599),
        };
        if retry_fallback {
            let fallback_scope = self.scope_for_url(url);
            if !self.is_cf_or_rate_limited_for_scope(&fallback_scope)
                && let Ok(permit) = self.acquire_media_permit_for_url(url).await
            {
                debug!(
                    cdn_url = %sanitize_url_for_log(&target_url),
                    origin_url = %sanitize_url_for_log(url),
                    scope = %fallback_scope.label(),
                    permit_wait_ms = permit.wait_ms(),
                    "CDN 媒体拉取未成功，已获调度许可并回退原地址重试一次"
                );
                let fallback_cookies = is_exact_main_host(url, &self.base_url());
                return self
                    .fetch_raw_resource_once(url, fallback_cookies, &cdn_cfg, Some(&permit))
                    .await;
            }
        }
        first_res
    }

    async fn fetch_raw_resource_once(
        &self,
        target_url: &str,
        use_cookies: bool,
        cdn_cfg: &MediaCdnConfig,
        permit: Option<&SchedulerPermit>,
    ) -> Result<(u16, Vec<(String, String)>, Vec<u8>), DiscourseError> {
        let req_scope = self.scope_for_url(target_url);
        self.inner
            .scheduler
            .check_direct_admission_for_scope(&req_scope, RequestPriority::Low)?;

        let ua = self.user_agent();

        let accept_lang = self.accept_language();
        let same_origin = is_exact_main_host(target_url, &self.base_url());

        let http = if use_cookies {
            self.http()
        } else {
            self.http_cdn()
        };
        let mut req = apply_browser_identity_headers(
            http.get(target_url),
            &ua,
            &accept_lang,
            Some("i"),
        )
        .header(
            ACCEPT,
            HeaderValue::from_static(
                "image/avif,image/webp,image/apng,image/svg+xml,image/*,*/*;q=0.8",
            ),
        )
        .header("Sec-Fetch-Dest", HeaderValue::from_static("image"))
        .header("Sec-Fetch-Mode", HeaderValue::from_static("no-cors"))
        .header(
            "Sec-Fetch-Site",
            HeaderValue::from_static(if same_origin {
                "same-origin"
            } else {
                "cross-site"
            }),
        );

        if is_site_or_configured_cdn(target_url, &self.base_url(), cdn_cfg)
            && let Ok(ref_val) = HeaderValue::from_str(&format!("{}/", self.base_url()))
        {
            req = req.header(REFERER, ref_val);
        }

        let resp = match self.send_builder_with_cookie_scope(req).await {
            Ok(resp) => resp,
            Err(err) => {
                warn!(
                    url = %sanitize_url_for_log(target_url),
                    scope = %req_scope.label(),
                    timeout = err.is_timeout(),
                    "二进制资源请求失败: {err}"
                );
                return Err(map_wreq_send_error(err));
            }
        };
        let final_url = resp.uri().to_string();
        let status = resp.status().as_u16();
        let meta = extract_response_meta(&resp);
        let headers: Vec<(String, String)> = resp
            .headers()
            .iter()
            .filter_map(|(k, v)| {
                v.to_str()
                    .ok()
                    .map(|vs| (k.as_str().to_string(), vs.to_string()))
            })
            .collect();
        let bytes = match resp.bytes().await {
            Ok(b) => b.to_vec(),
            Err(err) => {
                warn!(
                    url = %sanitize_url_for_log(&final_url),
                    status,
                    timeout = err.is_timeout(),
                    "读取二进制资源失败: {err}"
                );
                return Err(map_wreq_body_error(err));
            }
        };

        let final_host = extract_url_host(&final_url).unwrap_or("");
        let route_template = extract_route_template(&final_url);
        let final_scope = self.scope_for_url(&final_url);
        let permit_wait_ms = permit.map(SchedulerPermit::wait_ms);
        let granted_at_unix_ms = permit.map(SchedulerPermit::granted_at_unix_ms);

        if status == 429 {
            let prefix_len = bytes.len().min(8192);
            let body_prefix = String::from_utf8_lossy(&bytes[..prefix_len]);
            let _ = self.classify_response_challenge_or_rate_limit(
                &Method::GET,
                target_url,
                &final_url,
                status,
                &meta,
                &body_prefix,
                permit,
            );
        } else if (matches!(status, 403 | 503) || meta.cf_mitigated.is_some())
            && is_cf_challenge(
                status,
                meta.cf_mitigated.as_deref(),
                meta.content_type.as_deref(),
                &String::from_utf8_lossy(&bytes[..bytes.len().min(8192)]),
            )
        {
            let body_prefix = String::from_utf8_lossy(&bytes[..bytes.len().min(1024)]);
            let preview = summarize_body_for_log(&body_prefix);
            warn!(
                method = "GET",
                url = %sanitize_url_for_log(&final_url),
                final_host,
                route_template = %route_template,
                scope = %final_scope.label(),
                cooldown_source = "media_cf_challenge",
                ?permit_wait_ms,
                ?granted_at_unix_ms,
                status,
                cf_mitigated = ?meta.cf_mitigated,
                content_type = ?meta.content_type,
                cf_ray = ?meta.cf_ray,
                server = ?meta.server,
                body_preview = %preview,
                "媒体资源命中 Cloudflare 拦截"
            );
        } else if (200..300).contains(&status) {
            debug!(
                method = "GET",
                url = %sanitize_url_for_log(&final_url),
                final_host,
                route_template = %route_template,
                scope = %final_scope.label(),
                ?permit_wait_ms,
                ?granted_at_unix_ms,
                status,
                bytes = bytes.len(),
                "媒体资源请求完成"
            );
        }

        Ok((status, headers, bytes))
    }

    /// 下载并返回原始字节流与 `Content-Type`（用于灯箱保存/复制图片）。
    pub async fn fetch_raw_bytes(
        &self,
        url: &str,
    ) -> Result<(Vec<u8>, Option<String>), DiscourseError> {
        let (status, headers, bytes) = self.fetch_raw_resource(url).await?;
        if status == 429 {
            let retry_after_secs = headers
                .iter()
                .find(|(k, _)| k.eq_ignore_ascii_case("retry-after"))
                .and_then(|(_, v)| parse_retry_after_secs(v));
            return Err(DiscourseError::RateLimited { retry_after_secs });
        }
        if !(200..300).contains(&status) {
            return Err(DiscourseError::HttpStatus {
                status,
                body_preview: format!("下载图片资源返回 HTTP {status}"),
            });
        }
        let content_type = headers
            .into_iter()
            .find(|(k, _)| k.eq_ignore_ascii_case("content-type"))
            .map(|(_, v)| v);
        Ok((bytes, content_type))
    }

    async fn ensure_csrf_for_write(&self) -> Result<(), DiscourseError> {
        let missing = self
            .read_csrf_token()
            .as_deref()
            .unwrap_or("")
            .is_empty();
        if missing
            && let Err(err) = self.refresh_csrf_token().await
        {
            // 写操作本身尚未发出；若前置拉取 CSRF 发生传输/5xx/解析类异常，降级为发送前失败避免误触发对账
            return Err(match err {
                DiscourseError::Transport {
                    timed_out,
                    message,
                    ..
                } => DiscourseError::Transport {
                    stage: TransportStage::PreSend,
                    timed_out,
                    message: if message.starts_with("获取 CSRF") {
                        format!("写前{message}")
                    } else {
                        format!("写前获取 CSRF 失败: {message}")
                    },
                },
                DiscourseError::HttpStatus {
                    status: status @ 500..=599,
                    body_preview,
                } => DiscourseError::Transport {
                    stage: TransportStage::PreSend,
                    timed_out: false,
                    message: format!("写前获取 CSRF 返回 HTTP {status}: {body_preview}"),
                },
                DiscourseError::ResponseParse { status, message } => DiscourseError::Parse(
                    format!("写前获取 CSRF 响应解析失败（HTTP {status}）: {message}"),
                ),
                other => other,
            });
        }
        Ok(())
    }

    async fn send_text_allow_statuses(
        &self,
        method: Method,
        url: &str,
        extra_headers: Option<HeaderMap>,
        form: Option<Vec<(String, String)>>,
        allowed_non_2xx: &[u16],
    ) -> Result<(u16, String), DiscourseError> {
        let priority = if method == Method::GET || method == Method::HEAD {
            RequestPriority::Normal
        } else {
            RequestPriority::High
        };
        self.send_text_with_priority_and_timeout(
            method,
            url,
            extra_headers,
            form,
            allowed_non_2xx,
            Some(priority),
            None,
        )
        .await
    }

    async fn send_text_with_priority(
        &self,
        method: Method,
        url: &str,
        extra_headers: Option<HeaderMap>,
        form: Option<Vec<(String, String)>>,
        allowed_non_2xx: &[u16],
        priority: Option<RequestPriority>,
    ) -> Result<(u16, String), DiscourseError> {
        self.send_text_with_priority_and_timeout(
            method,
            url,
            extra_headers,
            form,
            allowed_non_2xx,
            priority,
            None,
        )
        .await
    }

    #[allow(clippy::too_many_arguments)]
    async fn send_text_with_priority_and_timeout(
        &self,
        method: Method,
        url: &str,
        extra_headers: Option<HeaderMap>,
        form: Option<Vec<(String, String)>>,
        allowed_non_2xx: &[u16],
        priority: Option<RequestPriority>,
        request_timeout: Option<Duration>,
    ) -> Result<(u16, String), DiscourseError> {
        let (status, text, _seq) = self
            .send_text_with_priority_and_response_seq(
                method,
                url,
                extra_headers,
                form,
                allowed_non_2xx,
                priority,
                request_timeout,
            )
            .await?;
        Ok((status, text))
    }

    #[allow(clippy::too_many_arguments)]
    async fn send_text_with_priority_and_response_seq(
        &self,
        method: Method,
        url: &str,
        extra_headers: Option<HeaderMap>,
        form: Option<Vec<(String, String)>>,
        allowed_non_2xx: &[u16],
        priority: Option<RequestPriority>,
        request_timeout: Option<Duration>,
    ) -> Result<(u16, String, u64), DiscourseError> {
        let http = if is_write_method(&method) {
            self.http_no_redirect()
        } else {
            self.http()
        };
        self.send_request_with_client_and_seq(
            &http,
            method,
            url,
            extra_headers,
            form.map(RequestPayload::Form),
            allowed_non_2xx,
            priority,
            request_timeout,
        )
        .await
    }

    #[allow(clippy::too_many_arguments)]
    async fn send_request_with_client(
        &self,
        http_client: &Client,
        method: Method,
        url: &str,
        extra_headers: Option<HeaderMap>,
        payload: Option<RequestPayload>,
        allowed_non_2xx: &[u16],
        priority: Option<RequestPriority>,
        request_timeout: Option<Duration>,
    ) -> Result<(u16, String), DiscourseError> {
        let (status, text, _seq) = self
            .send_request_with_client_and_seq(
                http_client,
                method,
                url,
                extra_headers,
                payload,
                allowed_non_2xx,
                priority,
                request_timeout,
            )
            .await?;
        Ok((status, text))
    }

    #[allow(clippy::too_many_arguments)]
    async fn send_request_with_client_and_seq(
        &self,
        http_client: &Client,
        method: Method,
        url: &str,
        extra_headers: Option<HeaderMap>,
        payload: Option<RequestPayload>,
        allowed_non_2xx: &[u16],
        priority: Option<RequestPriority>,
        request_timeout: Option<Duration>,
    ) -> Result<(u16, String, u64), DiscourseError> {
        let req_scope = self.scope_for_url(url);
        let permit = match priority {
            Some(p) => Some(
                self.inner
                    .scheduler
                    .acquire_for_scope(req_scope.clone(), p)
                    .await?,
            ),
            None => None,
        };

        let mut retry_payload: Option<Option<RequestPayload>> =
            if is_write_method(&method) && !allowed_non_2xx.contains(&403) {
                match &payload {
                    None => Some(None),
                    Some(RequestPayload::Form(f)) => Some(Some(RequestPayload::Form(f.clone()))),
                    Some(RequestPayload::Json(j)) => Some(Some(RequestPayload::Json(j.clone()))),
                    Some(RequestPayload::Multipart { .. }) => None,
                }
            } else {
                None
            };

        let first_res = self
            .send_request_once_with_client_and_seq(
                http_client,
                method.clone(),
                url,
                extra_headers.as_ref(),
                payload,
                allowed_non_2xx,
                permit.as_ref(),
                request_timeout,
            )
            .await;

        // 写操作（High）仅在非冷却/非过盾期允许对 403 BAD CSRF 重放一次，严禁因超时、5xx 或 RateLimited 自动重放
        if let Err(DiscourseError::HttpStatus {
            status: 403,
            ref body_preview,
        }) = first_res
            && body_preview.to_ascii_uppercase().contains("BAD CSRF")
            && self
                .inner
                .scheduler
                .cf_rate_challenge_remaining_for_scope(&req_scope)
                .is_zero()
            && !self
                .inner
                .scheduler
                .is_cf_or_rate_limited_for_scope(&req_scope)
            && !self.inner.scheduler.is_cf_verifying()
            && let Some(replay_payload) = retry_payload.take()
        {
            self.clear_local_csrf_token_preserving_seq();
            if let Ok(mut guard) = self.csrf_last_failed_lock().lock() {
                *guard = None;
            }
            match self.refresh_csrf_token().await {
                Ok(_) => {
                    debug!(
                        method = %method,
                        url = %sanitize_url_for_log(url),
                        scope = %req_scope.label(),
                        "写请求命中 403 BAD CSRF，已刷新 CSRF Token 并自动重放一次"
                    );
                    return self
                        .send_request_once_with_client_and_seq(
                            http_client,
                            method,
                            url,
                            extra_headers.as_ref(),
                            replay_payload,
                            allowed_non_2xx,
                            permit.as_ref(),
                            request_timeout,
                        )
                        .await;
                }
                Err(refresh_err) => {
                    warn!(
                        method = %method,
                        url = %sanitize_url_for_log(url),
                        scope = %req_scope.label(),
                        "写请求命中 403 BAD CSRF 且刷新 CSRF 失败: {refresh_err}"
                    );
                    return first_res;
                }
            }
        }

        first_res
    }

    #[cfg(test)]
    #[allow(clippy::too_many_arguments)]
    async fn send_request_once_with_client(
        &self,
        http_client: &Client,
        method: Method,
        url: &str,
        extra_headers: Option<&HeaderMap>,
        payload: Option<RequestPayload>,
        allowed_non_2xx: &[u16],
        permit: Option<&SchedulerPermit>,
        request_timeout: Option<Duration>,
    ) -> Result<(u16, String), DiscourseError> {
        let (status, text, _seq) = self
            .send_request_once_with_client_and_seq(
                http_client,
                method,
                url,
                extra_headers,
                payload,
                allowed_non_2xx,
                permit,
                request_timeout,
            )
            .await?;
        Ok((status, text))
    }

    #[allow(clippy::too_many_arguments)]
    async fn send_request_once_with_client_and_seq(
        &self,
        http_client: &Client,
        method: Method,
        url: &str,
        extra_headers: Option<&HeaderMap>,
        payload: Option<RequestPayload>,
        allowed_non_2xx: &[u16],
        permit: Option<&SchedulerPermit>,
        request_timeout: Option<Duration>,
    ) -> Result<(u16, String, u64), DiscourseError> {
        let ua = self.user_agent();
        let accept_lang = self.accept_language();

        let is_html_doc = extra_headers
            .and_then(|h| h.get(ACCEPT))
            .and_then(|v| v.to_str().ok())
            .is_some_and(|s| s.contains("text/html"));
        let extra_site = extra_headers
            .and_then(|h| h.get("sec-fetch-site"))
            .and_then(|v| v.to_str().ok());
        let has_extra_accept = extra_headers.is_some_and(|h| h.contains_key(ACCEPT));
        let has_extra_priority = extra_headers.is_some_and(|h| h.contains_key("priority"));
        let has_extra_dest = extra_headers.is_some_and(|h| h.contains_key("sec-fetch-dest"));
        let has_extra_mode = extra_headers.is_some_and(|h| h.contains_key("sec-fetch-mode"));
        let has_extra_user = extra_headers.is_some_and(|h| h.contains_key("sec-fetch-user"));
        let has_extra_upgrade =
            extra_headers.is_some_and(|h| h.contains_key("upgrade-insecure-requests"));
        let has_extra_present = extra_headers.is_some_and(|h| h.contains_key("discourse-present"));
        let has_extra_xhr = extra_headers.is_some_and(|h| h.contains_key("x-requested-with"));
        let has_extra_referer = extra_headers.is_some_and(|h| h.contains_key(REFERER));
        let has_extra_origin = extra_headers.is_some_and(|h| h.contains_key(ORIGIN));

        let default_prio = if has_extra_priority {
            None
        } else if is_html_doc {
            Some("u=0, i")
        } else {
            Some("u=1, i")
        };

        let mut builder = apply_browser_identity_headers(
            http_client.request(method.clone(), url),
            &ua,
            &accept_lang,
            default_prio,
        );

        if !has_extra_accept {
            builder = builder.header(ACCEPT, "application/json, text/javascript, */*; q=0.01");
        }
        if extra_site.is_none() {
            builder = builder.header(
                "Sec-Fetch-Site",
                compute_sec_fetch_site(url, &self.base_url()),
            );
        }

        if is_html_doc {
            if !has_extra_dest {
                builder = builder.header("Sec-Fetch-Dest", "document");
            }
            if !has_extra_mode {
                builder = builder.header("Sec-Fetch-Mode", "navigate");
            }
            if !has_extra_user {
                builder = builder.header("Sec-Fetch-User", "?1");
            }
            if !has_extra_upgrade {
                builder = builder.header("Upgrade-Insecure-Requests", "1");
            }
        } else {
            if !has_extra_dest {
                builder = builder.header("Sec-Fetch-Dest", "empty");
            }
            if !has_extra_mode {
                builder = builder.header("Sec-Fetch-Mode", "cors");
            }
            if !has_extra_present {
                builder = builder.header("Discourse-Present", "true");
            }
            if !has_extra_xhr {
                builder = builder.header("X-Requested-With", "XMLHttpRequest");
            }
        }

        if !has_extra_referer
            && extra_site != Some("none")
            && let Ok(ref_val) = HeaderValue::from_str(&format!("{}/", self.base_url()))
        {
            builder = builder.header(REFERER, ref_val);
        }

        if method != Method::GET && method != Method::HEAD {
            if !has_extra_origin
                && let Ok(origin_val) = HeaderValue::from_str(&self.base_url())
            {
                builder = builder.header(ORIGIN, origin_val);
            }
            if !extra_headers.is_some_and(|h| h.contains_key("x-csrf-token"))
                && let Some(csrf) = self.read_csrf_token().filter(|s| !s.is_empty())
                && let Ok(csrf_val) = HeaderValue::from_str(&csrf)
            {
                builder = builder.header("X-CSRF-Token", csrf_val);
            }
        }

        if let Some(extra) = extra_headers {
            builder = builder.headers(extra.clone());
        }
        match payload {
            Some(RequestPayload::Form(form_fields)) => {
                builder = builder.form(&form_fields);
            }
            Some(RequestPayload::Json(json_val)) => {
                builder = builder.json(&json_val);
            }
            Some(RequestPayload::Multipart {
                fields,
                file_field,
                filename,
                content_type,
                bytes,
            }) => {
                let mut form = wreq::multipart::Form::new();
                for (k, v) in fields {
                    form = form.text(k, v);
                }
                let mut part = wreq::multipart::Part::bytes(bytes).file_name(filename);
                if !content_type.trim().is_empty() {
                    part = part
                        .mime_str(content_type.trim())
                        .map_err(|e| DiscourseError::Network(format!("无效 MIME 类型: {e}")))?;
                }
                form = form.part(file_field, part);
                builder = builder.multipart(form);
            }
            None => {}
        }
        if let Some(timeout) = request_timeout {
            builder = builder.timeout(timeout);
        }

        let header_seq = Arc::new(AtomicU64::new(0));
        let safe_req_url = sanitize_url_for_log(url);
        let resp = match self
            .send_builder_with_cookie_scope_and_seq(builder, Arc::clone(&header_seq))
            .await
        {
            Ok(resp) => resp,
            Err(err) => {
                let mapped = map_wreq_send_error(err);
                error!(
                    method = %method,
                    url = %safe_req_url,
                    timeout = mapped.is_timeout(),
                    uncertain = mapped.is_write_outcome_uncertain(),
                    "HTTP 请求发送失败: {mapped}"
                );
                return Err(mapped);
            }
        };

        // 响应头已在 `RoutingCookieStore::set_cookies` 中当场按单请求局部提取并原子同步回主存储；
        // 此处锚定用于后续 CSRF 提交校验的因果序号。
        let mut response_seq = header_seq.load(Ordering::SeqCst);
        if response_seq == 0 {
            response_seq = self.cookie_store().allocate_seq();
        }

        let final_url = resp.uri().to_string();
        let safe_url = sanitize_url_for_log(&final_url);
        let status = resp.status().as_u16();
        let location = resp
            .headers()
            .get(LOCATION)
            .and_then(|v| v.to_str().ok())
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
        let meta = extract_response_meta(&resp);

        let text = match resp.text().await {
            Ok(text) => text,
            Err(err) => {
                let mapped = map_wreq_body_error(err);
                error!(
                    method = %method,
                    url = %safe_url,
                    status,
                    timeout = mapped.is_timeout(),
                    uncertain = mapped.is_write_outcome_uncertain(),
                    "读取响应正文失败: {mapped}"
                );
                return Err(mapped);
            }
        };

        if let Some(err) = self.classify_response_challenge_or_rate_limit(
            &method,
            url,
            &final_url,
            status,
            &meta,
            &text,
            permit,
        ) {
            return Err(err);
        }

        let final_host = extract_url_host(&final_url).unwrap_or("");
        let route_template = extract_route_template(&final_url);
        let final_scope = self.scope_for_url(&final_url);
        let permit_wait_ms = permit.map(SchedulerPermit::wait_ms);
        let granted_at_unix_ms = permit.map(SchedulerPermit::granted_at_unix_ms);

        if (200..300).contains(&status) || allowed_non_2xx.contains(&status) {
            debug!(
                method = %method,
                url = %safe_url,
                final_host,
                route_template = %route_template,
                scope = %final_scope.label(),
                ?permit_wait_ms,
                ?granted_at_unix_ms,
                status,
                "Discourse 请求完成"
            );
            return Ok((status, text, response_seq));
        }

        if status == 401 {
            warn!(
                method = %method,
                url = %safe_url,
                final_host,
                route_template = %route_template,
                scope = %final_scope.label(),
                "接口返回 401 Unauthorized"
            );
            return Err(DiscourseError::Unauthorized);
        }

        if (300..400).contains(&status) {
            let safe_location = location.as_deref().map(sanitize_url_for_log);
            let preview: String = text.chars().take(180).collect();
            let body_preview = match safe_location.as_deref() {
                Some(loc) if !loc.is_empty() => {
                    format!("请求被重定向至 {loc}（HTTP {status}，未自动跟随）")
                }
                _ if !preview.is_empty() => preview,
                _ => format!("服务端返回重定向状态 HTTP {status}（缺少 Location 头）"),
            };
            warn!(
                method = %method,
                url = %safe_url,
                final_host,
                route_template = %route_template,
                scope = %final_scope.label(),
                status,
                location = ?safe_location,
                "收到 30x 重定向响应且未自动跟随"
            );
            return Err(DiscourseError::HttpStatus {
                status,
                body_preview,
            });
        }

        let preview: String = text.chars().take(180).collect();
        warn!(
            method = %method,
            url = %safe_url,
            final_host,
            route_template = %route_template,
            scope = %final_scope.label(),
            status,
            body_preview = %preview,
            "Discourse 返回非 2xx HTTP 状态"
        );
        Err(DiscourseError::HttpStatus {
            status,
            body_preview: preview,
        })
    }

    /// 统一 HTTP 429 与 Cloudflare 挑战响应分类器（全路径收敛入口）。
    ///
    /// 策略纠偏：所有 `status == 429` 且命中 `cf::is_cf_challenge` 的响应一律走对应目标桶的挑战型
    /// 429 冷却并返回 `DiscourseError::RateLimited`，绝不返回 `CfChallenge` 触发自动过盾；
    /// 自动过盾仅保留给 403/503 等门禁型挑战。
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn classify_response_challenge_or_rate_limit(
        &self,
        method: &Method,
        request_url: &str,
        final_url: &str,
        status: u16,
        meta: &ResponseMeta,
        body: &str,
        permit: Option<&SchedulerPermit>,
    ) -> Option<DiscourseError> {
        let effective_url = if final_url.trim().is_empty() {
            request_url
        } else {
            final_url
        };
        let safe_url = sanitize_url_for_log(effective_url);
        let final_host = extract_url_host(effective_url).unwrap_or("");
        let route_template = extract_route_template(effective_url);
        let scope = self.scope_for_url(effective_url);
        let permit_wait_ms = permit.map(SchedulerPermit::wait_ms);
        let granted_at_unix_ms = permit.map(SchedulerPermit::granted_at_unix_ms);

        let is_cf = is_cf_challenge(
            status,
            meta.cf_mitigated.as_deref(),
            meta.content_type.as_deref(),
            body,
        );
        let preview = summarize_body_for_log(body);

        if is_cf {
            if status == 429 {
                let wait = self
                    .inner
                    .scheduler
                    .report_cf_rate_challenge_for_scope(&scope, meta.retry_after);
                let wait_secs = ceil_duration_secs(wait);
                warn!(
                    method = %method,
                    url = %safe_url,
                    final_host,
                    route_template = %route_template,
                    scope = %scope.label(),
                    cooldown_source = "cf_challenge_429",
                    wait_secs,
                    ?permit_wait_ms,
                    ?granted_at_unix_ms,
                    cf_mitigated = ?meta.cf_mitigated,
                    content_type = ?meta.content_type,
                    retry_after = ?meta.retry_after,
                    cf_ray = ?meta.cf_ray,
                    server = ?meta.server,
                    body_preview = %preview,
                    "请求命中 Cloudflare 429 速率质询，进入目标作用域冷却"
                );
                return Some(DiscourseError::RateLimited {
                    retry_after_secs: Some(wait_secs),
                });
            }

            warn!(
                method = %method,
                url = %safe_url,
                final_host,
                route_template = %route_template,
                scope = %scope.label(),
                cooldown_source = "cf_challenge_gate",
                ?permit_wait_ms,
                ?granted_at_unix_ms,
                status,
                cf_mitigated = ?meta.cf_mitigated,
                content_type = ?meta.content_type,
                retry_after = ?meta.retry_after,
                cf_ray = ?meta.cf_ray,
                server = ?meta.server,
                body_preview = %preview,
                "请求命中 Cloudflare 门禁挑战"
            );
            return Some(DiscourseError::CfChallenge {
                url: effective_url.to_string(),
                status,
            });
        }

        if status == 429 {
            let wait = self
                .inner
                .scheduler
                .report_rate_limited_for_scope(&scope, meta.retry_after);
            let wait_secs = ceil_duration_secs(wait);
            let cooldown_source = if meta.retry_after.is_some() {
                "http_429_retry_after"
            } else {
                "http_429_default"
            };
            warn!(
                method = %method,
                url = %safe_url,
                final_host,
                route_template = %route_template,
                scope = %scope.label(),
                cooldown_source,
                wait_secs,
                ?permit_wait_ms,
                ?granted_at_unix_ms,
                cf_mitigated = ?meta.cf_mitigated,
                content_type = ?meta.content_type,
                retry_after = ?meta.retry_after,
                cf_ray = ?meta.cf_ray,
                server = ?meta.server,
                body_preview = %preview,
                "接口触发 429 速率限制，进入目标作用域冷却"
            );
            return Some(DiscourseError::RateLimited {
                retry_after_secs: Some(wait_secs),
            });
        }

        None
    }

    /// 导出当前 CookieStore 中属于 Linux.do 生态关联子站及 Connect 的 Cookie（含父域 `.linux.do` 上的生态会话）。
    pub fn export_eco_cookies(&self) -> Vec<StoredCookie> {
        self.cookie_store()
            .export_all()
            .into_iter()
            .filter(is_eco_cookie)
            .collect()
    }

    /// 检查本地 CookieStore 是否已存在指定生态子站（LDC / CDK）的非空授权 Cookie。
    pub fn has_eco_cookies(&self, kind: crate::tier3_services::EcoServiceKind) -> bool {
        let target_slot = kind.cookie_slot_key();
        self.cookie_store().export_all().into_iter().any(|c| {
            !c.value.trim().is_empty()
                && eco_slot_key_for_cookie(&c.name, &c.domain) == Some(target_slot)
        })
    }

    /// 精准清除内存中指定生态服务对应的全部授权 Cookie。
    pub fn clear_eco_cookies_for_service(&self, kind: crate::tier3_services::EcoServiceKind) {
        self.cookie_store()
            .remove_eco_cookies_for_slot(kind.cookie_slot_key());
    }

    /// 增量合并一组 Cookie（如内置浏览器或生态 OAuth 授权产生的子站会话）而不重置主站 Cookie。
    pub fn merge_cookies(&self, cookies: &[StoredCookie]) {
        if !cookies.is_empty() {
            self.cookie_store().upsert_many(cookies);
        }
    }

    pub(crate) fn clone_main_http_for_tier3(&self) -> Client {
        self.http()
    }

    pub(crate) fn current_ua_and_lang_for_tier3(&self) -> (String, String) {
        (self.user_agent(), self.accept_language())
    }

    pub(crate) fn apply_browser_identity_headers_for_tier3(
        &self,
        builder: wreq::RequestBuilder,
        priority: Option<&'static str>,
    ) -> wreq::RequestBuilder {
        let (ua, lang) = self.current_ua_and_lang_for_tier3();
        apply_browser_identity_headers(builder, &ua, &lang, priority)
    }

    pub(crate) async fn acquire_scheduler_permit_for_url(
        &self,
        url: &str,
        priority: RequestPriority,
    ) -> Result<SchedulerPermit, DiscourseError> {
        let scope = self.scope_for_url(url);
        self.inner.scheduler.acquire_for_scope(scope, priority).await
    }

    pub(crate) fn build_external_client_for_tier3(
        &self,
        timeout_secs: u64,
        with_cookies: bool,
    ) -> Result<Client, DiscourseError> {
        let profile = self
            .inner
            .active_profile
            .read()
            .map(|p| *p)
            .unwrap_or(Profile::Edge148);
        let mut builder = Client::builder()
            .emulation(build_emulation_for_profile(profile))
            .orig_headers(build_chromium_orig_headers())
            .redirect(wreq::redirect::Policy::limited(10))
            .timeout(Duration::from_secs(timeout_secs))
            .connect_timeout(Duration::from_secs(15));
        if with_cookies {
            let routing_store: Arc<dyn wreq::cookie::CookieStore> = Arc::new(RoutingCookieStore {
                default_store: Arc::clone(self.cookie_store()),
            });
            builder = builder.cookie_provider(routing_store);
        }
        if let Ok(guard) = self.inner.proxy_url.read()
            && let Some(raw) = guard.as_deref()
        {
            let trimmed = raw.trim();
            if !trimmed.is_empty() {
                let proxy = wreq::Proxy::all(trimmed)
                    .map_err(|e| DiscourseError::Network(format!("代理配置无效: {e}")))?;
                builder = builder.proxy(proxy);
            }
        }
        builder
            .build()
            .map_err(|e| DiscourseError::Network(format!("构建扩展 HTTP 客户端失败: {e}")))
    }

    /// 以不自动重定向客户端发送请求，用于精确追踪 SSO/OAuth 跳转与提取 `Location`。
    pub(crate) async fn send_no_redirect_for_tier3(
        &self,
        method: Method,
        raw_url: &str,
        extra_headers: Option<HeaderMap>,
        json_body: Option<&serde_json::Value>,
    ) -> Result<(u16, Option<String>, String), DiscourseError> {
        let client = self.http_no_redirect();
        let (ua, lang) = self.current_ua_and_lang_for_tier3();
        let is_xhr = extra_headers
            .as_ref()
            .is_some_and(|h| h.contains_key("x-requested-with"))
            || json_body.is_some();
        let has_extra_priority = extra_headers
            .as_ref()
            .is_some_and(|h| h.contains_key("priority"));
        let default_prio = if has_extra_priority {
            None
        } else if is_xhr {
            Some("u=1, i")
        } else {
            Some("u=0, i")
        };

        let mut builder = apply_browser_identity_headers(
            client.request(method.clone(), raw_url),
            &ua,
            &lang,
            default_prio,
        );
        if is_xhr {
            let has_site = extra_headers
                .as_ref()
                .is_some_and(|h| h.contains_key("sec-fetch-site"));
            let has_mode = extra_headers
                .as_ref()
                .is_some_and(|h| h.contains_key("sec-fetch-mode"));
            let has_dest = extra_headers
                .as_ref()
                .is_some_and(|h| h.contains_key("sec-fetch-dest"));
            if !has_site {
                builder = builder.header("Sec-Fetch-Site", "same-origin");
            }
            if !has_mode {
                builder = builder.header("Sec-Fetch-Mode", "cors");
            }
            if !has_dest {
                builder = builder.header("Sec-Fetch-Dest", "empty");
            }
        } else {
            // 对显式请求 text/html 的文档导航请求做防御性兜底，补全未提供的 Sec-Fetch-* 与 Upgrade-Insecure-Requests 头
            let is_html_nav = extra_headers
                .as_ref()
                .and_then(|h| h.get(ACCEPT))
                .and_then(|v| v.to_str().ok())
                .is_some_and(|s| s.to_ascii_lowercase().contains("text/html"));
            if is_html_nav {
                let has_dest = extra_headers
                    .as_ref()
                    .is_some_and(|h| h.contains_key("sec-fetch-dest"));
                let has_mode = extra_headers
                    .as_ref()
                    .is_some_and(|h| h.contains_key("sec-fetch-mode"));
                let has_site = extra_headers
                    .as_ref()
                    .is_some_and(|h| h.contains_key("sec-fetch-site"));
                let has_upgrade = extra_headers
                    .as_ref()
                    .is_some_and(|h| h.contains_key("upgrade-insecure-requests"));
                if !has_dest {
                    builder = builder.header("Sec-Fetch-Dest", "document");
                }
                if !has_mode {
                    builder = builder.header("Sec-Fetch-Mode", "navigate");
                }
                if !has_site {
                    let inferred_site = extra_headers
                        .as_ref()
                        .and_then(|h| h.get(REFERER))
                        .and_then(|v| v.to_str().ok())
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(|r| compute_sec_fetch_site(raw_url, r))
                        .unwrap_or("none");
                    builder = builder.header("Sec-Fetch-Site", inferred_site);
                }
                if !has_upgrade {
                    builder = builder.header("Upgrade-Insecure-Requests", "1");
                }
            }
        }
        if let Some(headers) = extra_headers {
            builder = builder.headers(headers);
        }
        if let Some(body) = json_body {
            builder = builder.json(body);
        }
        let permit = self
            .acquire_scheduler_permit_for_url(raw_url, RequestPriority::Normal)
            .await?;
        let resp = self
            .send_builder_with_cookie_scope(builder)
            .await
            .map_err(map_wreq_send_error)?;
        let final_url = resp.uri().to_string();
        let status = resp.status().as_u16();
        let location = resp
            .headers()
            .get(LOCATION)
            .and_then(|v| v.to_str().ok())
            .map(|s| s.to_string());
        let meta = extract_response_meta(&resp);
        let text = resp
            .text()
            .await
            .map_err(map_wreq_body_error)?;

        if !(300..400).contains(&status)
            && let Some(err) = self.classify_response_challenge_or_rate_limit(
                &method,
                raw_url,
                &final_url,
                status,
                &meta,
                &text,
                Some(&permit),
            )
        {
            return Err(err);
        }
        if status == 401 {
            return Err(DiscourseError::Unauthorized);
        }

        let safe_url = sanitize_url_for_log(&final_url);
        let final_host = extract_url_host(&final_url).unwrap_or("");
        let route_template = extract_route_template(&final_url);
        let final_scope = self.scope_for_url(&final_url);
        debug!(
            method = %method,
            url = %safe_url,
            final_host,
            route_template = %route_template,
            scope = %final_scope.label(),
            permit_wait_ms = permit.wait_ms(),
            granted_at_unix_ms = permit.granted_at_unix_ms(),
            status,
            has_location = location.is_some(),
            "Tier3 无重定向请求完成"
        );
        Ok((status, location, text))
    }

    /// 按可控最大跳数手动跟踪 SSO 跨站 302 重定向链并确保全路径写入/携带共享 Cookie。
    pub(crate) async fn get_html_with_sso_redirects(
        &self,
        start_url: &str,
    ) -> Result<(String, String), DiscourseError> {
        let mut curr = start_url.trim().to_string();
        let mut referer: Option<String> = None;
        for _hop in 0..=10 {
            let sec_fetch_site = referer
                .as_deref()
                .map(|r| compute_sec_fetch_site(&curr, r))
                .unwrap_or("none");

            let mut extra = HeaderMap::new();
            extra.insert(
                ACCEPT,
                HeaderValue::from_static(
                    "text/html,application/xhtml+xml,application/xml;q=0.9,image/avif,image/webp,image/apng,*/*;q=0.8",
                ),
            );
            extra.insert("Sec-Fetch-Dest", HeaderValue::from_static("document"));
            extra.insert("Sec-Fetch-Mode", HeaderValue::from_static("navigate"));
            extra.insert("Sec-Fetch-User", HeaderValue::from_static("?1"));
            extra.insert("Sec-Fetch-Site", HeaderValue::from_static(sec_fetch_site));
            extra.insert("Upgrade-Insecure-Requests", HeaderValue::from_static("1"));
            if let Some(ref r) = referer
                && let Ok(ref_val) = HeaderValue::from_str(r)
            {
                extra.insert(REFERER, ref_val);
            }

            let (status, location, text) = self
                .send_no_redirect_for_tier3(Method::GET, &curr, Some(extra), None)
                .await?;
            if (300..400).contains(&status) {
                let loc = location.ok_or_else(|| {
                    DiscourseError::HttpStatus {
                        status,
                        body_preview: format!("请求 {curr} 返回 HTTP {status} 但缺少 Location 头"),
                    }
                })?;
                let next_url = Url::parse(&curr)
                    .map_err(|e| DiscourseError::Parse(e.to_string()))?
                    .join(loc.trim())
                    .map_err(|e| DiscourseError::Parse(format!("解析重定向地址失败: {e}")))?
                    .to_string();
                referer = Some(curr);
                curr = next_url;
                continue;
            }
            if !(200..300).contains(&status) {
                return Err(DiscourseError::HttpStatus {
                    status,
                    body_preview: format!(
                        "请求 {} 返回 HTTP {status}",
                        sanitize_url_for_log(&curr)
                    ),
                });
            }
            return Ok((curr, text));
        }
        Err(DiscourseError::Parse(format!(
            "SSO 重定向超过最大跳数: {}",
            sanitize_url_for_log(&curr)
        )))
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn classify_tier3_response(
        &self,
        method: &Method,
        raw_url: &str,
        final_url: &str,
        status: u16,
        meta: &ResponseMeta,
        text: &str,
        permit: Option<&SchedulerPermit>,
    ) -> Option<DiscourseError> {
        self.classify_response_challenge_or_rate_limit(
            method,
            raw_url,
            final_url,
            status,
            meta,
            text,
            permit,
        )
    }
}

struct PinnedWriteScope<'a> {
    client: Cow<'a, DiscourseClient>,
}

impl<'a> PinnedWriteScope<'a> {
    fn client(&self) -> &DiscourseClient {
        self.client.as_ref()
    }
}

fn write_sync_matches_inner_locked(
    inner: &ClientInner,
    gen_guard: &u64,
    sync_ctx: &WriteSyncContext,
) -> bool {
    let current_origin = inner
        .base_url
        .read()
        .map(|s| s.clone())
        .unwrap_or_default();
    *gen_guard == sync_ctx.expected_gen
        && inner.active_session_epoch.load(Ordering::SeqCst) == sync_ctx.expected_session_epoch
        && current_origin == sync_ctx.expected_origin
}

fn commit_write_scope_mutations_to_main(
    inner: &ClientInner,
    sync_ctx: &WriteSyncContext,
    mutations: &[SequencedCookieMutation],
) {
    if mutations.is_empty() {
        return;
    }
    let Ok(gen_guard) = inner.session_mutation_lock.lock() else {
        return;
    };
    if !write_sync_matches_inner_locked(inner, &gen_guard, sync_ctx) {
        return;
    }
    inner
        .cookie_store
        .apply_sequenced_mutations_if_newer(mutations);
}

fn is_write_method(method: &Method) -> bool {
    !matches!(*method, Method::GET | Method::HEAD)
}

fn map_wreq_send_error(err: wreq::Error) -> DiscourseError {
    let timed_out = err.is_timeout();
    let is_pre_send = err.is_builder()
        || err.is_dns()
        || err.is_connect()
        || err.is_proxy_connect()
        || err.is_tls();
    let stage = if is_pre_send {
        TransportStage::PreSend
    } else {
        TransportStage::PostSend
    };
    DiscourseError::Transport {
        stage,
        timed_out,
        message: err.without_uri().to_string(),
    }
}

fn map_wreq_body_error(err: wreq::Error) -> DiscourseError {
    let timed_out = err.is_timeout();
    DiscourseError::Transport {
        stage: TransportStage::PostSend,
        timed_out,
        message: err.without_uri().to_string(),
    }
}

fn classify_write_parse_error(status: u16, body: &str, err_msg: String) -> DiscourseError {
    if let Ok(val) = serde_json::from_str::<serde_json::Value>(body) {
        let explicit_fail = val.get("success").and_then(|s| s.as_bool()) == Some(false)
            || val
                .get("errors")
                .and_then(|e| e.as_array())
                .is_some_and(|arr| !arr.is_empty());
        if explicit_fail {
            return DiscourseError::Parse(err_msg);
        }
    }
    DiscourseError::ResponseParse {
        status,
        message: err_msg,
    }
}

fn parse_create_post_outcome_checked(
    status: u16,
    text: &str,
    base_url: &str,
) -> Result<CreatePostOutcome, DiscourseError> {
    parse_create_post_response(text, base_url)
        .map_err(|err_msg| classify_write_parse_error(status, text, err_msg))
}

fn normalize_cdn_base(raw: &str) -> Option<String> {
    let trimmed = raw.trim().trim_end_matches('/');
    if trimmed.is_empty() {
        return None;
    }
    let with_scheme = if trimmed.starts_with("http://") || trimmed.starts_with("https://") {
        trimmed.to_string()
    } else if trimmed.starts_with("//") {
        format!("https:{trimmed}")
    } else {
        format!("https://{trimmed}")
    };
    let parsed = Url::parse(&with_scheme).ok()?;
    let host = parsed.host_str()?.trim();
    if host.is_empty() {
        return None;
    }
    Some(with_scheme.trim_end_matches('/').to_string())
}

fn is_exact_main_host(url: &str, base_url: &str) -> bool {
    Url::parse(url)
        .ok()
        .and_then(|u| u.host_str().map(str::to_ascii_lowercase))
        .zip(
            Url::parse(base_url)
                .ok()
                .and_then(|u| u.host_str().map(str::to_ascii_lowercase)),
        )
        .is_some_and(|(a, b)| a == b)
}

fn is_site_or_configured_cdn(url: &str, base_url: &str, cdn: &MediaCdnConfig) -> bool {
    let Some(target_host) = Url::parse(url)
        .ok()
        .and_then(|u| u.host_str().map(str::to_ascii_lowercase))
    else {
        return false;
    };
    if let Some(base_host) = Url::parse(base_url)
        .ok()
        .and_then(|u| u.host_str().map(str::to_ascii_lowercase))
        && (target_host == base_host || target_host.ends_with(&format!(".{base_host}")))
    {
        return true;
    }
    [&cdn.cdn_url, &cdn.s3_cdn_url]
        .into_iter()
        .flatten()
        .filter_map(|base| Url::parse(base).ok())
        .filter_map(|u| u.host_str().map(str::to_ascii_lowercase))
        .any(|cdn_host| target_host == cdn_host)
}

fn starts_with_prefix_boundary(haystack: &str, prefix: &str) -> bool {
    if !haystack.starts_with(prefix) {
        return false;
    }
    matches!(
        haystack[prefix.len()..].chars().next(),
        None | Some('/' | '?' | '#')
    )
}

fn rewrite_media_url_with_cdn(
    raw_url: &str,
    base_url: &str,
    cdn: &MediaCdnConfig,
) -> (String, bool) {
    let trimmed = raw_url.trim();
    let lower = trimmed.to_ascii_lowercase();
    if lower.contains("/uploads/secure-uploads/")
        || lower.contains("/secure-media-uploads/")
        || lower.contains("/secure-uploads/")
    {
        return (trimmed.to_string(), false);
    }

    if let (Some(s3_base_raw), Some(s3_cdn_raw)) =
        (cdn.s3_base_url.as_deref(), cdn.s3_cdn_url.as_deref())
        && let Some(s3_cdn) = normalize_cdn_base(s3_cdn_raw)
    {
        let clean_base = s3_base_raw.trim().trim_end_matches('/');
        if !clean_base.is_empty() {
            let candidates = [
                clean_base.to_string(),
                if clean_base.starts_with("//") {
                    format!("https:{clean_base}")
                } else {
                    clean_base.to_string()
                },
            ];
            for prefix in candidates {
                if starts_with_prefix_boundary(trimmed, &prefix) {
                    let rest = &trimmed[prefix.len()..];
                    return (format!("{s3_cdn}{rest}"), true);
                }
            }
        }
    }

    if is_exact_main_host(trimmed, base_url)
        && let Some(cdn_base) = cdn.cdn_url.as_deref().and_then(normalize_cdn_base)
        && let Ok(parsed) = Url::parse(trimmed)
    {
        let path_lower = parsed.path().to_ascii_lowercase();
        let is_static_path = [
            "/user_avatar/",
            "/letter_avatar/",
            "/letter_avatar_proxy/",
            "/external_avatar/",
            "/images/",
            "/uploads/",
            "/assets/",
            "/svg-sprite/",
            "/stylesheets/",
        ]
        .iter()
        .any(|p| path_lower.starts_with(p));
        if is_static_path && !is_exact_main_host(&cdn_base, base_url) {
            let query = parsed.query().map(|q| format!("?{q}")).unwrap_or_default();
            return (format!("{cdn_base}{}{query}", parsed.path()), true);
        }
    }

    (trimmed.to_string(), false)
}

fn ceil_duration_secs(dur: Duration) -> u64 {
    dur.as_secs()
        .saturating_add(u64::from(dur.subsec_nanos() > 0))
        .max(1)
}

pub(crate) fn extract_url_host(raw: &str) -> Option<&str> {
    let after_scheme = raw.split_once("://").map(|(_, rest)| rest).unwrap_or(raw);
    let authority = after_scheme.split(['/', '?', '#']).next()?;
    let host_port = authority.rsplit('@').next()?;
    let host = if host_port.starts_with('[') {
        host_port.split(']').next().map(|h| h.trim_start_matches('['))
    } else {
        host_port.split(':').next()
    };
    host.map(str::trim).filter(|s| !s.is_empty())
}

fn redact_sensitive_path(path: &str) -> String {
    let clean = path.split(['?', '#']).next().unwrap_or(path);
    if clean.is_empty() {
        return String::new();
    }
    let leading_slash = clean.starts_with('/');
    let trailing_slash = clean.len() > 1 && clean.ends_with('/');
    let mut segs: Vec<String> = clean
        .trim_matches('/')
        .split('/')
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .collect();

    let mut i = 0;
    while i < segs.len() {
        if i + 2 < segs.len()
            && ((segs[i].eq_ignore_ascii_case("oauth2")
                && segs[i + 1].eq_ignore_ascii_case("approve"))
                || (segs[i].eq_ignore_ascii_case("session")
                    && segs[i + 1].eq_ignore_ascii_case("otp")))
        {
            segs[i + 2] = "{redacted}".to_string();
        } else if i + 2 < segs.len()
            && segs[i].eq_ignore_ascii_case("message-bus")
            && segs[i + 2].eq_ignore_ascii_case("poll")
        {
            segs[i + 1] = "{redacted}".to_string();
        }
        i += 1;
    }

    if segs.is_empty() {
        return if leading_slash {
            "/".to_string()
        } else {
            String::new()
        };
    }
    let joined = segs.join("/");
    match (leading_slash, trailing_slash) {
        (true, true) => format!("/{joined}/"),
        (true, false) => format!("/{joined}"),
        (false, true) => format!("{joined}/"),
        (false, false) => joined,
    }
}

/// 对日志中的 URL 剥离 Query 参数并对 OAuth/OTP/MessageBus 敏感路径段脱敏。
pub fn sanitize_url_for_log(raw: &str) -> String {
    match Url::parse(raw) {
        Ok(u) => {
            let redacted_path = redact_sensitive_path(u.path());
            match u.port() {
                Some(port) => format!(
                    "{}://{}:{}{}",
                    u.scheme(),
                    u.host_str().unwrap_or(""),
                    port,
                    redacted_path
                ),
                None => format!(
                    "{}://{}{}",
                    u.scheme(),
                    u.host_str().unwrap_or(""),
                    redacted_path
                ),
            }
        }
        Err(_) => {
            let no_query = raw.split(['?', '#']).next().unwrap_or(raw);
            redact_sensitive_path(no_query)
        }
    }
}

fn is_ascii_digits(s: &str) -> bool {
    !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit())
}

fn is_digits_json(s: &str) -> bool {
    s.strip_suffix(".json").is_some_and(is_ascii_digits)
}

/// 将请求路径规整为稳定可聚合的路由模板（隐藏用户名、令牌与动态 ID）。
pub fn normalize_route_template(path: &str) -> String {
    let clean = path.split(['?', '#']).next().unwrap_or(path).trim();
    let segs: Vec<&str> = clean
        .trim_matches('/')
        .split('/')
        .filter(|s| !s.is_empty())
        .collect();
    if segs.is_empty() {
        return "/".to_string();
    }

    match segs.as_slice() {
        ["user-badges", file] => {
            if file.ends_with(".json") {
                "/user-badges/{username}.json".to_string()
            } else {
                "/user-badges/{username}".to_string()
            }
        }
        ["u", seg] => {
            if seg.ends_with(".json") {
                "/u/{username}.json".to_string()
            } else {
                "/u/{username}".to_string()
            }
        }
        ["u", "search", rest @ ..] => {
            if rest.is_empty() {
                "/u/search".to_string()
            } else {
                format!("/u/search/{}", rest.join("/"))
            }
        }
        ["u", _, rest @ ..] => {
            if rest == ["summary.json"] {
                "/u/{username}/summary.json".to_string()
            } else if rest == ["card.json"] {
                "/u/{username}/card.json".to_string()
            } else if rest == ["bookmarks.json"] {
                "/u/{username}/bookmarks.json".to_string()
            } else {
                format!("/u/{{username}}/{}", rest.join("/"))
            }
        }
        ["t", single] => {
            if single.ends_with(".json") {
                "/t/{id}.json".to_string()
            } else {
                "/t/{id}".to_string()
            }
        }
        ["t", first, second] => {
            if *second == "posts.json" {
                "/t/{id}/posts.json".to_string()
            } else if *second == "notifications" {
                "/t/{id}/notifications".to_string()
            } else if is_ascii_digits(first) && is_digits_json(second) {
                "/t/{id}/{post_number}.json".to_string()
            } else if is_digits_json(second) {
                "/t/{slug}/{id}.json".to_string()
            } else {
                "/t/{slug}/{id}".to_string()
            }
        }
        ["t", _, id_seg, tail] if is_ascii_digits(id_seg) => {
            if *tail == "posts.json" {
                "/t/{slug}/{id}/posts.json".to_string()
            } else if is_digits_json(tail) {
                "/t/{slug}/{id}/{post_number}.json".to_string()
            } else {
                format!("/t/{{slug}}/{{id}}/{tail}")
            }
        }
        ["posts", file] => {
            if file.ends_with(".json") {
                "/posts/{id}.json".to_string()
            } else {
                "/posts/{id}".to_string()
            }
        }
        ["posts", _, "replies.json"] => "/posts/{id}/replies.json".to_string(),
        ["posts", _, "revisions", rev] => {
            if *rev == "latest.json" {
                "/posts/{id}/revisions/latest.json".to_string()
            } else if rev.ends_with(".json") {
                "/posts/{id}/revisions/{rev}.json".to_string()
            } else {
                "/posts/{id}/revisions/{rev}".to_string()
            }
        }
        ["post_actions", _] => "/post_actions/{id}".to_string(),
        ["bookmarks", file] => {
            if file.ends_with(".json") {
                "/bookmarks/{id}.json".to_string()
            } else {
                "/bookmarks/{id}".to_string()
            }
        }
        ["drafts", file] => {
            if file.ends_with(".json") {
                "/drafts/{draft_key}.json".to_string()
            } else {
                "/drafts/{draft_key}".to_string()
            }
        }
        ["follow", "posts", _] => "/follow/posts/{username}.json".to_string(),
        ["follow", _] => "/follow/{username}".to_string(),
        ["user_badges", _, "toggle_favorite"] => "/user_badges/{id}/toggle_favorite".to_string(),
        ["groups", _, action @ ("join.json" | "leave.json")] => {
            format!("/groups/{{id}}/{action}")
        }
        [
            "topics",
            kind @ ("created-by" | "private-messages" | "private-messages-sent"),
            _,
        ] => format!("/topics/{kind}/{{username}}.json"),
        ["c", _, _, _, "l", filter] => format!("/c/{{parent}}/{{slug}}/{{id}}/l/{filter}"),
        ["c", _, _, "l", filter] => format!("/c/{{slug}}/{{id}}/l/{filter}"),
        ["tag", _, "l", filter] => format!("/tag/{{tag}}/l/{filter}"),
        ["session", "otp", _] => "/session/otp/{token}".to_string(),
        ["oauth2", "approve", _] => "/oauth2/approve/{token}".to_string(),
        ["message-bus", _, "poll"] => "/message-bus/{client_id}/poll".to_string(),
        [
            "discourse-reactions",
            "posts",
            _,
            "custom-reactions",
            _,
            "toggle.json",
        ] => "/discourse-reactions/posts/{post_id}/custom-reactions/{reaction}/toggle.json"
            .to_string(),
        ["discourse-boosts", "posts", _, "boosts.json"] => {
            "/discourse-boosts/posts/{post_id}/boosts.json".to_string()
        }
        ["discourse-boosts", "boosts", _] => "/discourse-boosts/boosts/{boost_id}.json".to_string(),
        ["discourse-ai", "summarization", "t", _] => {
            "/discourse-ai/summarization/t/{topic_id}".to_string()
        }
        ["chat", "api", "channels", _, "messages"] => {
            "/chat/api/channels/{channel_id}/messages".to_string()
        }
        ["chat", "api", "channels", _, "read"] => {
            "/chat/api/channels/{channel_id}/read".to_string()
        }
        ["chat", "api", "channels", _, "threads"] => {
            "/chat/api/channels/{channel_id}/threads".to_string()
        }
        ["chat", "api", "channels", _, "threads", _, "messages"] => {
            "/chat/api/channels/{channel_id}/threads/{thread_id}/messages".to_string()
        }
        ["chat", "api", "channels", _, "memberships", "me"] => {
            "/chat/api/channels/{channel_id}/memberships/me".to_string()
        }
        ["chat", "api", "channels", _, "memberships", "me", "follows"] => {
            "/chat/api/channels/{channel_id}/memberships/me/follows".to_string()
        }
        ["chat", cid] if is_ascii_digits(cid) => "/chat/{channel_id}".to_string(),
        ["chat", _, "react", _] => "/chat/{channel_id}/react/{message_id}".to_string(),
        ["api", "v1", "projects", seg] if *seg != "received" => {
            "/api/v1/projects/{project_id}".to_string()
        }
        ["user_avatar", ..] => "/user_avatar/{...}".to_string(),
        ["letter_avatar", ..] => "/letter_avatar/{...}".to_string(),
        ["letter_avatar_proxy", ..] => "/letter_avatar_proxy/{...}".to_string(),
        ["external_avatar", ..] => "/external_avatar/{...}".to_string(),
        ["uploads", ..] => "/uploads/{...}".to_string(),
        _ => {
            let normalized: Vec<&str> = segs
                .iter()
                .map(|s| {
                    if is_ascii_digits(s) {
                        "{id}"
                    } else if is_digits_json(s) {
                        "{id}.json"
                    } else {
                        *s
                    }
                })
                .collect();
            format!("/{}", normalized.join("/"))
        }
    }
}

pub(crate) fn extract_route_template(raw_url: &str) -> String {
    match Url::parse(raw_url) {
        Ok(u) => normalize_route_template(u.path()),
        Err(_) => normalize_route_template(raw_url),
    }
}

pub(crate) fn summarize_body_for_log(body: &str) -> String {
    let normalized: String = body.split_whitespace().collect::<Vec<_>>().join(" ");
    normalized.chars().take(120).collect()
}

/// 解析 RFC 9110 HTTP-date（IMF-fixdate / RFC 2822、RFC 850 及常见 Cookie 连字符变体、asctime）。
pub(crate) fn parse_http_date_utc(raw: &str) -> Option<DateTime<Utc>> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Ok(dt) = DateTime::parse_from_rfc2822(trimmed) {
        return Some(dt.with_timezone(&Utc));
    }

    let collapsed = trimmed.split_whitespace().collect::<Vec<_>>().join(" ");
    if let Some((prefix, tz)) = collapsed.rsplit_once(' ')
        && matches!(
            tz.to_ascii_uppercase().as_str(),
            "GMT" | "UTC" | "+0000" | "-0000"
        )
    {
        for fmt in [
            "%a, %d %b %Y %H:%M:%S",
            "%A, %d-%b-%y %H:%M:%S",
            "%A, %d-%b-%Y %H:%M:%S",
            "%a, %d-%b-%Y %H:%M:%S",
            "%a, %d-%b-%y %H:%M:%S",
        ] {
            if let Ok(naive) = NaiveDateTime::parse_from_str(prefix.trim(), fmt) {
                return Some(naive.and_utc());
            }
        }
    }

    for fmt in ["%a %b %e %H:%M:%S %Y", "%a %b %d %H:%M:%S %Y"] {
        if let Ok(naive) = NaiveDateTime::parse_from_str(&collapsed, fmt) {
            return Some(naive.and_utc());
        }
    }

    None
}

/// 按注入时间基准解析 `Retry-After`（便于确定性单测）。
pub fn parse_retry_after_secs_at(raw: &str, now: DateTime<Utc>) -> Option<u64> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    if trimmed.bytes().all(|b| b.is_ascii_digit()) {
        let secs = trimmed.parse::<u64>().ok()?;
        return if secs == 0 { None } else { Some(secs) };
    }
    let target = parse_http_date_utc(trimmed)?;
    let diff = target.signed_duration_since(now);
    if diff <= chrono::TimeDelta::zero() {
        return None;
    }
    let secs = diff.num_seconds();
    let extra = i64::from(diff.subsec_nanos() > 0);
    let rounded = secs.saturating_add(extra);
    if rounded <= 0 {
        None
    } else {
        u64::try_from(rounded).ok()
    }
}

/// 解析 HTTP `Retry-After` 请求头（支持非负整数秒与 RFC 9110 HTTP-date；`0` 或不晚于当前时间返回 `None`）。
pub fn parse_retry_after_secs(raw: &str) -> Option<u64> {
    parse_retry_after_secs_at(raw, Utc::now())
}

#[derive(Debug, Clone, Default)]
pub(crate) struct ResponseMeta {
    pub cf_mitigated: Option<String>,
    pub content_type: Option<String>,
    pub retry_after: Option<u64>,
    pub cf_ray: Option<String>,
    pub server: Option<String>,
}

pub(crate) fn extract_response_meta(resp: &wreq::Response) -> ResponseMeta {
    let header_str = |name: &str| {
        resp.headers()
            .get(name)
            .and_then(|v| v.to_str().ok())
            .map(str::to_string)
    };
    let cf_mitigated = header_str("cf-mitigated");
    let content_type = header_str("content-type");
    let retry_after = resp
        .headers()
        .get("retry-after")
        .and_then(|v| v.to_str().ok())
        .and_then(parse_retry_after_secs);
    let cf_ray = header_str("cf-ray");
    let server = header_str("server");
    ResponseMeta {
        cf_mitigated,
        content_type,
        retry_after,
        cf_ray,
        server,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolves_closest_edge_or_chrome_emulation_from_ua() {
        assert_eq!(
            resolve_browser_emulation(
                "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36 Edg/131.0.0.0"
            ),
            Profile::Edge131
        );
        assert_eq!(
            resolve_browser_emulation(
                "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/145.0.0.0 Safari/537.36 Edg/145.0.2799.0"
            ),
            Profile::Edge145
        );
        assert_eq!(
            resolve_browser_emulation(
                "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/144.0.0.0 Safari/537.36"
            ),
            Profile::Chrome144
        );
        assert_eq!(resolve_browser_emulation(""), Profile::Edge148);
    }

    #[test]
    fn rewrites_media_urls_with_cdn_and_skips_secure_uploads() {
        let cdn = MediaCdnConfig {
            cdn_url: Some("https://cdn.ldstatic.com".to_string()),
            s3_cdn_url: Some("https://cdn3.ldstatic.com".to_string()),
            s3_base_url: Some("//linuxdo-uploads.s3.linux.do".to_string()),
        };

        assert_eq!(
            rewrite_media_url_with_cdn(
                "https://linux.do/user_avatar/linux.do/neo/96/1.png",
                "https://linux.do",
                &cdn
            ),
            (
                "https://cdn.ldstatic.com/user_avatar/linux.do/neo/96/1.png".to_string(),
                true
            )
        );
        assert_eq!(
            rewrite_media_url_with_cdn(
                "https://linux.do/letter_avatar/foo/96/abc.png?v=1",
                "https://linux.do",
                &cdn
            ),
            (
                "https://cdn.ldstatic.com/letter_avatar/foo/96/abc.png?v=1".to_string(),
                true
            )
        );
        assert_eq!(
            rewrite_media_url_with_cdn(
                "https://linux.do/images/emoji/noto/smile.png?v=16",
                "https://linux.do",
                &cdn
            ),
            (
                "https://cdn.ldstatic.com/images/emoji/noto/smile.png?v=16".to_string(),
                true
            )
        );
        assert_eq!(
            rewrite_media_url_with_cdn(
                "https://linuxdo-uploads.s3.linux.do/original/2X/a.png",
                "https://linux.do",
                &cdn
            ),
            (
                "https://cdn3.ldstatic.com/original/2X/a.png".to_string(),
                true
            )
        );
        // 私密上传必须保留在主站携带 Cookie，不能走无 Cookie CDN
        assert_eq!(
            rewrite_media_url_with_cdn(
                "https://linux.do/uploads/secure-uploads/secret.png",
                "https://linux.do",
                &cdn
            ),
            (
                "https://linux.do/uploads/secure-uploads/secret.png".to_string(),
                false
            )
        );
        // 外部图床维持原样
        assert_eq!(
            rewrite_media_url_with_cdn(
                "https://example.com/pic.png",
                "https://linux.do",
                &cdn
            ),
            ("https://example.com/pic.png".to_string(), false)
        );

        let client = DiscourseClient::new("https://linux.do").unwrap();
        assert!(client.will_media_hit_main_origin("https://linux.do/user_avatar/linux.do/neo/96/1.png"));
        client.set_media_cdn(cdn.cdn_url, cdn.s3_cdn_url, cdn.s3_base_url);
        assert!(!client.will_media_hit_main_origin("https://linux.do/user_avatar/linux.do/neo/96/1.png"));
        assert!(client.will_media_hit_main_origin("https://linux.do/uploads/secure-uploads/1.png"));
    }

    #[test]
    fn refresh_csrf_short_circuits_during_cf_rate_challenge() {
        let rt = tokio::runtime::Runtime::new().unwrap();
        rt.block_on(async {
            let client = DiscourseClient::new("https://linux.do").unwrap();
            let _ = client.inner.scheduler.report_cf_rate_challenge(Some(60));
            let res = client.refresh_csrf_token().await;
            assert!(matches!(
                res,
                Err(DiscourseError::RateLimited {
                    retry_after_secs: Some(s)
                }) if s >= 1
            ));
        });
    }

    #[test]
    fn parses_retry_after_integers_and_rfc9110_http_dates() {
        let now = chrono::DateTime::parse_from_rfc3339("2023-11-14T22:13:20Z")
            .unwrap()
            .with_timezone(&Utc);
        assert_eq!(parse_retry_after_secs_at("0", now), None);
        assert_eq!(parse_retry_after_secs_at(" 420 ", now), Some(420));
        assert_eq!(parse_retry_after_secs_at("", now), None);
        assert_eq!(parse_retry_after_secs_at("not-a-date", now), None);

        // RFC 2822 / IMF-fixdate：2023-11-14T22:15:25Z = now + 125s
        assert_eq!(
            parse_retry_after_secs_at("Tue, 14 Nov 2023 22:15:25 GMT", now),
            Some(125)
        );
        // 等于或早于当前时间返回 None
        assert_eq!(
            parse_retry_after_secs_at("Tue, 14 Nov 2023 22:13:20 GMT", now),
            None
        );
        assert_eq!(
            parse_retry_after_secs_at("Tue, 14 Nov 2023 22:10:00 GMT", now),
            None
        );

        // 亚秒级基准时间向上取整至 1 秒，不因截断变 0
        let subsec_now = chrono::DateTime::parse_from_rfc3339("2023-11-14T22:13:19.600Z")
            .unwrap()
            .with_timezone(&Utc);
        assert_eq!(
            parse_retry_after_secs_at("Tue, 14 Nov 2023 22:13:20 GMT", subsec_now),
            Some(1)
        );

        // RFC 850 格式
        assert_eq!(
            parse_retry_after_secs_at("Tuesday, 14-Nov-23 22:14:20 GMT", now),
            Some(60)
        );

        // asctime() 格式（含单数日期双空格）
        assert_eq!(
            parse_retry_after_secs_at("Tue Nov 14 22:14:50 2023", now),
            Some(90)
        );
        let single_day_now = chrono::DateTime::parse_from_rfc3339("2023-11-05T08:00:00Z")
            .unwrap()
            .with_timezone(&Utc);
        assert_eq!(
            parse_retry_after_secs_at("Sun Nov  5 08:02:00 2023", single_day_now),
            Some(120)
        );
    }

    #[test]
    fn sanitizes_sensitive_paths_and_normalizes_route_templates() {
        assert_eq!(
            sanitize_url_for_log(
                "https://connect.linux.do/oauth2/approve/secret_9f1c?sig=1&ts=2"
            ),
            "https://connect.linux.do/oauth2/approve/{redacted}"
        );
        assert_eq!(
            sanitize_url_for_log("https://linux.do/session/otp/deadbeef1234?next=/"),
            "https://linux.do/session/otp/{redacted}"
        );
        assert_eq!(
            sanitize_url_for_log(
                "https://ping.ldstatic.com/message-bus/0123456789abcdef/poll?seq=7"
            ),
            "https://ping.ldstatic.com/message-bus/{redacted}/poll"
        );
        assert_eq!(
            sanitize_url_for_log("/session/otp/rawtoken99?foo=bar"),
            "/session/otp/{redacted}"
        );

        assert_eq!(
            normalize_route_template("/user-badges/Neo_01.json"),
            "/user-badges/{username}.json"
        );
        assert_eq!(
            normalize_route_template("/u/Neo_01/summary.json"),
            "/u/{username}/summary.json"
        );
        assert_eq!(
            normalize_route_template("/u/search/users.json"),
            "/u/search/users.json"
        );
        assert_eq!(
            normalize_route_template("/t/rust-async-guide/3282217.json"),
            "/t/{slug}/{id}.json"
        );
        assert_eq!(
            normalize_route_template("/t/rust-async-guide/3282217/5.json"),
            "/t/{slug}/{id}/{post_number}.json"
        );
        assert_eq!(
            normalize_route_template("/message-bus/0123456789abcdef/poll"),
            "/message-bus/{client_id}/poll"
        );
    }

    #[test]
    fn cf_challenge_429_always_cools_down_even_without_cf_clearance() {
        let client = DiscourseClient::new("https://linux.do").unwrap();
        assert!(!client.has_cf_clearance());

        let meta = ResponseMeta {
            cf_mitigated: Some("challenge".to_string()),
            content_type: Some("text/html; charset=utf-8".to_string()),
            retry_after: None,
            cf_ray: Some("ray-1".to_string()),
            server: Some("cloudflare".to_string()),
        };
        let body = "<html><title>Just a moment...</title><script>window.cf_chl_opt={};</script></html>";

        // 无 cf_clearance 时收到挑战型 429：也必须走冷却返回 RateLimited，绝不返回 CfChallenge
        let err = client
            .classify_response_challenge_or_rate_limit(
                &Method::GET,
                "https://linux.do/user-badges/alice.json",
                "https://linux.do/user-badges/alice.json",
                429,
                &meta,
                body,
                None,
            )
            .expect("应返回错误");
        assert!(matches!(
            err,
            DiscourseError::RateLimited {
                retry_after_secs: Some(60)
            }
        ));
        assert!(client.is_cf_or_rate_limited());
        assert!(client.cf_rate_challenge_remaining() > Duration::ZERO);

        // 活跃窗口内再次收到携带更长 HTTP-date 的挑战型 429：延长同一窗口且不升档
        let future_date = (Utc::now() + chrono::Duration::seconds(420))
            .format("%a, %d %b %Y %H:%M:%S GMT")
            .to_string();
        let meta_ext = ResponseMeta {
            retry_after: parse_retry_after_secs(&future_date),
            ..meta.clone()
        };
        let err_ext = client
            .classify_response_challenge_or_rate_limit(
                &Method::GET,
                "https://linux.do/latest.json",
                "https://linux.do/latest.json",
                429,
                &meta_ext,
                body,
                None,
            )
            .expect("应返回延长后的 RateLimited");
        assert!(matches!(
            err_ext,
            DiscourseError::RateLimited {
                retry_after_secs: Some(s)
            } if (410..=420).contains(&s)
        ));

        // 403/503 门禁型挑战继续返回 CfChallenge
        let err_403 = client
            .classify_response_challenge_or_rate_limit(
                &Method::GET,
                "https://linux.do/latest.json",
                "https://linux.do/latest.json",
                403,
                &meta,
                body,
                None,
            )
            .expect("403 CF 应返回 CfChallenge");
        assert!(matches!(
            err_403,
            DiscourseError::CfChallenge { status: 403, .. }
        ));
    }

    #[test]
    fn builds_matching_chromium_client_hints_for_edge_158() {
        let ua = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/158.0.0.0 Safari/537.36 Edg/158.0.4370.45";
        let hints = build_client_hints(ua).expect("Edge 158 UA 应生成 Client Hints");
        // major=158: m%11=4 ("."), (m+1)%11=5 ("/"), m%3=2 ("24"), m%6=2 ([1, 0, 2])
        assert_eq!(
            hints.sec_ch_ua,
            r#""Chromium";v="158", "Not.A/Brand";v="24", "Microsoft Edge";v="158""#
        );
        assert_eq!(hints.sec_ch_ua_mobile, "?0");
        assert_eq!(hints.sec_ch_ua_platform, r#""Windows""#);
    }

    #[test]
    fn builds_matching_chromium_client_hints_for_chrome_131() {
        let ua = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36";
        let hints = build_client_hints(ua).expect("Chrome 131 UA 应生成 Client Hints");
        // major=131: m%11=10 ("_"), (m+1)%11=0 (" "), m%3=2 ("24"), m%6=5 ([2, 1, 0])
        assert_eq!(
            hints.sec_ch_ua,
            r#""Google Chrome";v="131", "Chromium";v="131", "Not_A Brand";v="24""#
        );
        assert_eq!(hints.sec_ch_ua_mobile, "?0");
        assert_eq!(hints.sec_ch_ua_platform, r#""Windows""#);
    }

    #[test]
    fn computes_sec_fetch_site_for_same_origin_same_site_and_cross_site() {
        assert_eq!(
            compute_sec_fetch_site("https://linux.do/latest.json", "https://linux.do"),
            "same-origin"
        );
        assert_eq!(
            compute_sec_fetch_site(
                "https://credit.linux.do/api/v1/oauth/user-info",
                "https://linux.do"
            ),
            "same-site"
        );
        assert_eq!(
            compute_sec_fetch_site(
                "https://connect.linux.do/oauth2/authorize",
                "https://linux.do"
            ),
            "same-site"
        );
        assert_eq!(
            compute_sec_fetch_site(
                "https://ping.ldstatic.com/message-bus/abc/poll",
                "https://linux.do"
            ),
            "cross-site"
        );
    }

    #[test]
    fn preserves_parent_domain_eco_cookies_and_switches_site_origin() {
        let client = DiscourseClient::new("https://linux.do").unwrap();
        assert_eq!(client.base_url(), "https://linux.do");

        client.merge_cookies(&[StoredCookie {
            name: "linux_do_credit_session_id".to_string(),
            value: "ldc_123".to_string(),
            domain: ".linux.do".to_string(),
            path: "/".to_string(),
            secure: true,
            http_only: true,
            expires_at_unix: None,
        }]);
        assert!(client.has_eco_cookies(crate::tier3_services::EcoServiceKind::Ldc));
        assert_eq!(client.export_eco_cookies().len(), 1);

        // 同源刷新主会话 Cookie 时，不能把内存里的生态子站授权 Cookie 抹掉
        client.apply_session(&PersistedSession {
            site_origin: "https://linux.do".to_string(),
            username: Some("tester".to_string()),
            user_agent: DEFAULT_USER_AGENT.to_string(),
            csrf_token: Some("csrf".to_string()),
            accept_language: None,
            cookies: vec![StoredCookie {
                name: "_t".to_string(),
                value: "main_t".to_string(),
                domain: ".linux.do".to_string(),
                path: "/".to_string(),
                secure: true,
                http_only: true,
                expires_at_unix: None,
            }],
        });
        assert!(client.has_auth_token());
        assert!(client.has_eco_cookies(crate::tier3_services::EcoServiceKind::Ldc));

        client.switch_site_origin("https://idcflare.com");
        assert_eq!(client.base_url(), "https://idcflare.com");
        assert!(!client.has_auth_token());
        assert!(!client.has_eco_cookies(crate::tier3_services::EcoServiceKind::Ldc));
    }

    async fn spawn_mock_http_server<F>(
        bind_host: &str,
        handler: F,
    ) -> (
        u16,
        Arc<std::sync::atomic::AtomicUsize>,
        tokio::task::JoinHandle<()>,
    )
    where
        F: Fn(usize, String) -> std::pin::Pin<Box<dyn std::future::Future<Output = (u16, Vec<(&'static str, String)>, String)> + Send>>
            + Send
            + Sync
            + 'static,
    {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let listener = tokio::net::TcpListener::bind(format!("{bind_host}:0"))
            .await
            .unwrap();
        let port = listener.local_addr().unwrap().port();
        let counter = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let counter_c = Arc::clone(&counter);
        let handler = Arc::new(handler);

        let handle = tokio::spawn(async move {
            loop {
                let Ok((mut stream, _)) = listener.accept().await else {
                    break;
                };
                let idx = counter_c.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                let h = Arc::clone(&handler);
                tokio::spawn(async move {
                    let mut buf = [0u8; 4096];
                    let n = stream.read(&mut buf).await.unwrap_or(0);
                    let req_line = String::from_utf8_lossy(&buf[..n])
                        .lines()
                        .next()
                        .unwrap_or("")
                        .to_string();
                    let (status, headers, body) = h(idx, req_line).await;
                    let reason = match status {
                        200 => "OK",
                        403 => "Forbidden",
                        429 => "Too Many Requests",
                        _ => "Status",
                    };
                    let mut raw = format!(
                        "HTTP/1.1 {status} {reason}\r\nContent-Length: {}\r\nConnection: close\r\n",
                        body.len()
                    );
                    for (k, v) in headers {
                        raw.push_str(&format!("{k}: {v}\r\n"));
                    }
                    raw.push_str("\r\n");
                    raw.push_str(&body);
                    let _ = stream.write_all(raw.as_bytes()).await;
                    let _ = stream.shutdown().await;
                });
            }
        });
        (port, counter, handle)
    }

    #[test]
    fn mock_http_verifies_queue_eviction_recovery_no_write_replay_and_media_classification() {
        let rt = tokio::runtime::Runtime::new().unwrap();
        rt.block_on(async {
            let (port, hits, server) = spawn_mock_http_server("127.0.0.1", |idx, req_line| {
                Box::pin(async move {
                    if req_line.starts_with("GET /site.json") && idx == 0 {
                        // 首请求故意阻塞 80ms 让队列积压，再返回 CF 挑战型 429
                        tokio::time::sleep(Duration::from_millis(80)).await;
                        return (
                            429,
                            vec![
                                ("Content-Type", "text/html; charset=utf-8".to_string()),
                                ("Retry-After", "90".to_string()),
                            ],
                            "<html><title>Just a moment...</title><script>window.cf_chl_opt={};</script></html>".to_string(),
                        );
                    }
                    if req_line.starts_with("GET /user-badges/alice.json") {
                        return (
                            200,
                            vec![("Content-Type", "application/json".to_string())],
                            r#"{"badges":[],"user_badges":[]}"#.to_string(),
                        );
                    }
                    if req_line.starts_with("POST /posts.json") {
                        // 写请求遇到 429
                        return (
                            429,
                            vec![
                                ("Content-Type", "application/json".to_string()),
                                ("Retry-After", "45".to_string()),
                            ],
                            r#"{"errors":["too many requests"]}"#.to_string(),
                        );
                    }
                    if req_line.starts_with("GET /user_avatar/plain.png") {
                        // 普通媒体 429（非 CF 挑战）
                        return (
                            429,
                            vec![
                                ("Content-Type", "text/plain".to_string()),
                                ("Retry-After", "25".to_string()),
                            ],
                            "rate limited by origin".to_string(),
                        );
                    }
                    if req_line.starts_with("GET /user_avatar/cf.png") {
                        // CF 挑战型媒体 429（text/html + cf_chl_opt）
                        return (
                            429,
                            vec![
                                ("Content-Type", "text/html; charset=utf-8".to_string()),
                                ("Retry-After", "70".to_string()),
                            ],
                            "<html><title>Just a moment...</title><script>window.cf_chl_opt={};</script></html>".to_string(),
                        );
                    }
                    (200, vec![("Content-Type", "application/json".to_string())], "{}".to_string())
                })
            })
            .await;

            let base = format!("http://127.0.0.1:{port}");
            let client = DiscourseClient::new(&base).unwrap();
            client.set_rate_limit(RateLimitConfig {
                max_concurrent: 1,
                max_per_window: 10,
                window_seconds: 2,
            });
            client.apply_session(&PersistedSession {
                site_origin: base.clone(),
                username: Some("alice".to_string()),
                user_agent: DEFAULT_USER_AGENT.to_string(),
                csrf_token: Some("csrf-ok".to_string()),
                accept_language: None,
                cookies: vec![StoredCookie {
                    name: "cf_clearance".to_string(),
                    value: "cf_val".to_string(),
                    domain: "127.0.0.1".to_string(),
                    path: "/".to_string(),
                    secure: false,
                    http_only: true,
                    expires_at_unix: None,
                }],
            });

            // 1. 先排队后收到 429：首请求占并发=1，Normal(徽章) 与 Low(频道) 排队后必须被清退不漏发
            let c1 = client.clone();
            let c2 = client.clone();
            let c3 = client.clone();
            let f_site = tokio::spawn(async move { c1.fetch_site_info().await });
            tokio::time::sleep(Duration::from_millis(20)).await;
            let f_badges = tokio::spawn(async move { c2.fetch_user_badges("alice").await });
            let f_chat = tokio::spawn(async move { c3.fetch_my_chat_channels().await });

            let r_site = f_site.await.unwrap();
            let r_badges = f_badges.await.unwrap();
            let r_chat = f_chat.await.unwrap();

            assert!(matches!(
                r_site,
                Err(DiscourseError::RateLimited {
                    retry_after_secs: Some(90)
                })
            ));
            assert!(matches!(
                r_badges,
                Err(DiscourseError::RateLimited {
                    retry_after_secs: Some(s)
                }) if (85..=90).contains(&s)
            ));
            assert!(matches!(
                r_chat,
                Err(DiscourseError::RateLimited {
                    retry_after_secs: Some(s)
                }) if (85..=90).contains(&s)
            ));
            assert_eq!(hits.load(std::sync::atomic::Ordering::SeqCst), 1);

            // 冷却期内直发路径（refresh_csrf_token / redeem_otp）与写操作（create_reply）同样被拦，0 请求到达服务端
            assert!(matches!(
                client.refresh_csrf_token().await,
                Err(DiscourseError::RateLimited { .. })
            ));
            assert!(matches!(
                client.redeem_otp("abcdef01").await,
                Err(DiscourseError::RateLimited { .. })
            ));
            assert!(matches!(
                client.create_reply(100, "hello", None, None).await,
                Err(DiscourseError::RateLimited { .. })
            ));
            assert_eq!(hits.load(std::sync::atomic::Ordering::SeqCst), 1);

            // 2. 冷却到期进入恢复期后：Normal(徽章) 可按节奏重试并成功
            client
                .inner
                .scheduler
                .force_enter_recovery_for_test(&crate::scheduler::RateLimitScope::Main, 10);
            assert_eq!(client.cf_rate_challenge_remaining(), Duration::ZERO);
            let badges_ok = client.fetch_user_badges("alice").await;
            assert!(badges_ok.is_ok(), "恢复期 Normal 徽章请求应重试成功: {badges_ok:?}");
            let rec_start = Instant::now();
            let badges_ok_2 = client.fetch_user_badges("alice").await;
            assert!(badges_ok_2.is_ok(), "恢复期连续 Normal 请求应按节奏通过: {badges_ok_2:?}");
            assert!(rec_start.elapsed() >= Duration::from_millis(850));
            assert_eq!(hits.load(std::sync::atomic::Ordering::SeqCst), 3);

            // 3. 非冷却期的高优写操作遇到 429：直接返回错误且绝不自动重放（只发 1 次 POST）
            client.inner.scheduler.reset_rate_limit_state();
            let write_res = client.create_reply(100, "reply body", None, None).await;
            assert!(matches!(
                write_res,
                Err(DiscourseError::RateLimited {
                    retry_after_secs: Some(45)
                })
            ));
            assert_eq!(hits.load(std::sync::atomic::Ordering::SeqCst), 4);

            // 4. 媒体 429 精确分类：
            //    (a) 持有 cf_clearance 时非 CF 挑战媒体 429 不得误计为挑战型冷却
            client.inner.scheduler.reset_rate_limit_state();
            let media_url = format!("{base}/user_avatar/plain.png");
            let (m_status, _, _) = client.fetch_raw_resource(&media_url).await.unwrap();
            assert_eq!(m_status, 429);
            assert!(client.is_cf_or_rate_limited());
            assert_eq!(client.cf_rate_challenge_remaining(), Duration::ZERO);

            //    (b) 带 CF 挑战正文片段的媒体 429 精确走挑战型冷却
            client.inner.scheduler.reset_rate_limit_state();
            let media_cf_url = format!("{base}/user_avatar/cf.png");
            let (m_cf_status, _, _) = client.fetch_raw_resource(&media_cf_url).await.unwrap();
            assert_eq!(m_cf_status, 429);
            assert!(client.cf_rate_challenge_remaining() > Duration::from_secs(60));

            server.abort();
        });
    }

    #[test]
    fn mock_http_verifies_cross_target_scope_isolation_and_message_bus_same_origin() {
        let rt = tokio::runtime::Runtime::new().unwrap();
        rt.block_on(async {
            // 主站监听 127.0.0.1，生态/独立 MessageBus 监听 localhost（不同 host -> 不同 RateLimitScope）
            let (port_main, main_hits, srv_main) =
                spawn_mock_http_server("127.0.0.1", |_idx, req_line| {
                    Box::pin(async move {
                        if req_line.starts_with("GET /site.json") {
                            return (
                                200,
                                vec![("Content-Type", "application/json".to_string())],
                                r#"{"categories":[],"default_archetype":"regular"}"#.to_string(),
                            );
                        }
                        if req_line.starts_with("POST /message-bus/") {
                            return (
                                200,
                                vec![("Content-Type", "application/json".to_string())],
                                "[]".to_string(),
                            );
                        }
                        (200, vec![("Content-Type", "application/json".to_string())], "{}".to_string())
                    })
                })
                .await;

            let (port_eco, eco_hits, srv_eco) =
                spawn_mock_http_server("127.0.0.1", |idx, _req_line| {
                    Box::pin(async move {
                        if idx == 0 {
                            return (
                                429,
                                vec![
                                    ("Content-Type", "application/json".to_string()),
                                    ("Retry-After", "60".to_string()),
                                ],
                                r#"{"error":"eco rate limited"}"#.to_string(),
                            );
                        }
                        (
                            200,
                            vec![("Content-Type", "application/json".to_string())],
                            r#"{"data":{"username":"alice","available_balance":"10"}}"#.to_string(),
                        )
                    })
                })
                .await;

            let main_base = format!("http://127.0.0.1:{port_main}");
            let eco_origin = format!("http://localhost:{port_eco}");
            let eco_url = format!("{eco_origin}/api/v1/oauth/user-info");
            let client = DiscourseClient::new(&main_base).unwrap();

            // 1. localhost 生态域返回 429 -> 仅冷却 Host("localhost")，绝不误伤 Main(127.0.0.1)
            let eco_res = client
                .get_ecosystem_json_with_session(&eco_url, &eco_origin)
                .await;
            assert!(matches!(
                eco_res,
                Err(DiscourseError::RateLimited {
                    retry_after_secs: Some(60)
                })
            ));
            assert!(client.is_cf_or_rate_limited_for_url(&eco_url));
            assert!(!client.is_cf_or_rate_limited());

            // 再次请求 localhost 被本地冷却直接拒绝（eco_hits 保持 1）
            let eco_res2 = client
                .get_ecosystem_json_with_session(&eco_url, &eco_origin)
                .await;
            assert!(matches!(eco_res2, Err(DiscourseError::RateLimited { .. })));
            assert_eq!(eco_hits.load(std::sync::atomic::Ordering::SeqCst), 1);

            // 主站请求与同源 MessageBus 仍正常放行
            let site_res = client.fetch_site_info().await;
            assert!(site_res.is_ok(), "生态域 429 不得误伤主站: {site_res:?}");
            let mb_same_origin = client
                .poll_message_bus_with_config(
                    "cid123",
                    &[("/topic/1".to_string(), -1)],
                    1,
                    None,
                    None,
                )
                .await;
            assert!(mb_same_origin.is_ok());
            assert_eq!(main_hits.load(std::sync::atomic::Ordering::SeqCst), 2);

            // 2. 反过来：Main 触发冷却后，同源 MessageBus 受阻，但不同 host 的外部目标不受误伤
            let _ = client.inner.scheduler.report_cf_rate_challenge(Some(60));
            assert!(client.is_cf_or_rate_limited());
            let mb_blocked = client
                .poll_message_bus_with_config(
                    "cid123",
                    &[("/topic/1".to_string(), -1)],
                    2,
                    None,
                    None,
                )
                .await;
            assert!(matches!(mb_blocked, Err(DiscourseError::RateLimited { .. })));
            assert_eq!(main_hits.load(std::sync::atomic::Ordering::SeqCst), 2);

            srv_main.abort();
            srv_eco.abort();
        });
    }

    #[test]
    fn mock_http_verifies_write_error_classification_no_replay_no_redirect_and_timeout_override() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        assert_eq!(WRITE_REQUEST_TIMEOUT, Duration::from_secs(75));

        let rt = tokio::runtime::Runtime::new().unwrap();
        rt.block_on(async {
            // 先找一个确认未监听的端口测试发送前失败（Connection Refused）
            let unused_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let closed_port = unused_listener.local_addr().unwrap().port();
            drop(unused_listener);

            let closed_client = DiscourseClient::new(format!("http://127.0.0.1:{closed_port}")).unwrap();
            closed_client.apply_session(&PersistedSession {
                site_origin: format!("http://127.0.0.1:{closed_port}"),
                username: Some("alice".to_string()),
                user_agent: DEFAULT_USER_AGENT.to_string(),
                csrf_token: Some("csrf-ok".to_string()),
                accept_language: None,
                cookies: vec![],
            });
            let pre_send_err = closed_client
                .create_reply(1, "hello", None, None)
                .await
                .expect_err("关闭端口应返回发送前连接错误");
            assert!(!pre_send_err.is_timeout());
            assert!(!pre_send_err.is_write_outcome_uncertain());

            // 构造可精确控制阶段时延、截断正文和状态码的本地 Mock 服务
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let port = listener.local_addr().unwrap().port();
            let hits = Arc::new(std::sync::atomic::AtomicUsize::new(0));
            let hits_c = Arc::clone(&hits);
            let saw_redirect_target = Arc::new(std::sync::atomic::AtomicBool::new(false));
            let saw_redirect_c = Arc::clone(&saw_redirect_target);

            let server = tokio::spawn(async move {
                loop {
                    let Ok((mut stream, _)) = listener.accept().await else {
                        break;
                    };
                    hits_c.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                    let saw_redir = Arc::clone(&saw_redirect_c);
                    tokio::spawn(async move {
                        let mut buf = Vec::new();
                        let mut tmp = [0u8; 4096];
                        let mut expected_total: Option<usize> = None;
                        loop {
                            let n = stream.read(&mut tmp).await.unwrap_or(0);
                            if n == 0 {
                                break;
                            }
                            buf.extend_from_slice(&tmp[..n]);
                            if expected_total.is_none()
                                && let Some(hdr_end) = buf.windows(4).position(|w| w == b"\r\n\r\n")
                            {
                                let hdr_str = String::from_utf8_lossy(&buf[..hdr_end]);
                                let content_len = hdr_str
                                    .lines()
                                    .find_map(|line| {
                                        let (k, v) = line.split_once(':')?;
                                        k.trim()
                                            .eq_ignore_ascii_case("content-length")
                                            .then(|| v.trim().parse::<usize>().ok())
                                            .flatten()
                                    })
                                    .unwrap_or(0);
                                expected_total = Some(hdr_end + 4 + content_len);
                            }
                            if let Some(total) = expected_total
                                && buf.len() >= total
                            {
                                break;
                            }
                        }
                        let req_text = String::from_utf8_lossy(&buf).to_string();
                        let req_line = req_text.lines().next().unwrap_or("").to_string();

                        if req_line.contains("/redirect-target") {
                            saw_redir.store(true, std::sync::atomic::Ordering::SeqCst);
                            let _ = stream
                                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{}")
                                .await;
                            return;
                        }
                        if req_line.contains("/stage1-slow") {
                            tokio::time::sleep(Duration::from_millis(250)).await;
                            let _ = stream
                                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{}")
                                .await;
                            return;
                        }
                        if req_line.contains("/stage2-eof") {
                            let _ = stream
                                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 120\r\nConnection: close\r\n\r\n{\"post\":{\"id\":1")
                                .await;
                            let _ = stream.shutdown().await;
                            return;
                        }
                        if req_line.contains("/stage2-slow") {
                            let _ = stream
                                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 120\r\nConnection: close\r\n\r\n{\"post\":{\"id\":1")
                                .await;
                            tokio::time::sleep(Duration::from_millis(250)).await;
                            let _ = stream.shutdown().await;
                            return;
                        }

                        if req_line.starts_with("GET /session/csrf") {
                            let _ = stream
                                .write_all(b"HTTP/1.1 500 Internal Server Error\r\nContent-Length: 10\r\nConnection: close\r\n\r\ncsrf-error")
                                .await;
                            return;
                        }

                        if req_line.starts_with("POST /posts.json") {
                            if req_text.contains("case_422") {
                                let body = r#"{"errors":["正文太短"]}"#;
                                let raw = format!(
                                    "HTTP/1.1 422 Unprocessable Entity\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                                    body.len(),
                                    body
                                );
                                let _ = stream.write_all(raw.as_bytes()).await;
                                return;
                            }
                            if req_text.contains("case_200_reject") {
                                let body = r#"{"success":false,"errors":["被服务端拒绝"]}"#;
                                let raw = format!(
                                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                                    body.len(),
                                    body
                                );
                                let _ = stream.write_all(raw.as_bytes()).await;
                                return;
                            }
                            if req_text.contains("case_302") {
                                let body = "redirecting";
                                let raw = format!(
                                    "HTTP/1.1 302 Found\r\nLocation: /redirect-target\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                                    body.len(),
                                    body
                                );
                                let _ = stream.write_all(raw.as_bytes()).await;
                                return;
                            }
                            if req_text.contains("case_500") {
                                let _ = stream
                                    .write_all(b"HTTP/1.1 500 Internal Server Error\r\nContent-Length: 8\r\nConnection: close\r\n\r\ninternal")
                                    .await;
                                return;
                            }
                            if req_text.contains("case_502") {
                                let _ = stream
                                    .write_all(b"HTTP/1.1 502 Bad Gateway\r\nContent-Length: 3\r\nConnection: close\r\n\r\nbad")
                                    .await;
                                return;
                            }
                            if req_text.contains("case_503") {
                                let _ = stream
                                    .write_all(b"HTTP/1.1 503 Service Unavailable\r\nContent-Length: 4\r\nConnection: close\r\n\r\nbusy")
                                    .await;
                                return;
                            }
                            if req_text.contains("case_504") {
                                let _ = stream
                                    .write_all(b"HTTP/1.1 504 Gateway Timeout\r\nContent-Length: 7\r\nConnection: close\r\n\r\ntimeout")
                                    .await;
                                return;
                            }
                            if req_text.contains("case_200_broken_json") {
                                let body = r#"{"post":{"id":"#;
                                let raw = format!(
                                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                                    body.len(),
                                    body
                                );
                                let _ = stream.write_all(raw.as_bytes()).await;
                                return;
                            }
                        }

                        if req_line.starts_with("POST /uploads.json") {
                            let body = r#"{"upload":{"url":123"#;
                            let raw = format!(
                                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                                body.len(),
                                body
                            );
                            let _ = stream.write_all(raw.as_bytes()).await;
                            return;
                        }

                        let _ = stream
                            .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{}")
                            .await;
                    });
                }
            });

            let base = format!("http://127.0.0.1:{port}");
            let client = DiscourseClient::new(&base).unwrap();
            client.apply_session(&PersistedSession {
                site_origin: base.clone(),
                username: Some("alice".to_string()),
                user_agent: DEFAULT_USER_AGENT.to_string(),
                csrf_token: Some("csrf-ok".to_string()),
                accept_language: None,
                cookies: vec![],
            });

            // 1. 明确业务拒绝（422 与 200 success=false）：is_write_outcome_uncertain == false
            let err_422 = client.create_reply(1, "case_422", None, None).await.unwrap_err();
            assert!(!err_422.is_write_outcome_uncertain());
            assert!(matches!(err_422, DiscourseError::HttpStatus { status: 422, .. }));

            let err_200_reject = client.create_reply(1, "case_200_reject", None, None).await.unwrap_err();
            assert!(!err_200_reject.is_write_outcome_uncertain());

            // 2. 写请求不跟随重定向且显式处理 30x：不触发 /redirect-target，is_write_outcome_uncertain == false
            let err_302 = client.create_reply(1, "case_302", None, None).await.unwrap_err();
            assert!(!saw_redirect_target.load(std::sync::atomic::Ordering::SeqCst));
            assert!(!err_302.is_write_outcome_uncertain());
            assert!(matches!(
                err_302,
                DiscourseError::HttpStatus { status: 302, ref body_preview } if body_preview.contains("/redirect-target")
            ));

            // 3. 500/502/503/504 与 2xx 坏 JSON：全部判定为结果未知，且绝不自动重放（每次仅 1 hit）
            let before_uncertain = hits.load(std::sync::atomic::Ordering::SeqCst);
            for (payload, expected_status) in [
                ("case_500", 500_u16),
                ("case_502", 502),
                ("case_503", 503),
                ("case_504", 504),
            ] {
                let err = client.create_reply(1, payload, None, None).await.unwrap_err();
                assert!(err.is_write_outcome_uncertain(), "HTTP {expected_status} 应判定为结果未知");
                assert!(!err.is_timeout());
                assert!(matches!(err, DiscourseError::HttpStatus { status, .. } if status == expected_status));
            }
            let err_broken_json = client.create_reply(1, "case_200_broken_json", None, None).await.unwrap_err();
            assert!(err_broken_json.is_write_outcome_uncertain());
            assert!(!err_broken_json.is_timeout());
            assert!(matches!(err_broken_json, DiscourseError::ResponseParse { status: 200, .. }));
            assert_eq!(
                hits.load(std::sync::atomic::Ordering::SeqCst) - before_uncertain,
                5,
                "500/502/503/504 与 200 解析失败绝不能自动重放"
            );

            // 3b. 写前 CSRF 预检返回 HTTP 500 必须保持 PreSend / 非结果未知，且不发出 POST 写请求
            let no_csrf_client = DiscourseClient::new(&base).unwrap();
            no_csrf_client.apply_session(&PersistedSession {
                site_origin: base.clone(),
                username: Some("alice".to_string()),
                user_agent: DEFAULT_USER_AGENT.to_string(),
                csrf_token: None,
                accept_language: None,
                cookies: vec![],
            });
            let before_preflight = hits.load(std::sync::atomic::Ordering::SeqCst);
            let preflight_500 = no_csrf_client
                .create_reply(1, "should_not_send_post", None, None)
                .await
                .unwrap_err();
            assert!(!preflight_500.is_write_outcome_uncertain());
            assert!(!preflight_500.is_timeout());
            assert!(matches!(
                preflight_500,
                DiscourseError::Transport {
                    stage: TransportStage::PreSend,
                    timed_out: false,
                    ..
                }
            ));
            assert_eq!(
                hits.load(std::sync::atomic::Ordering::SeqCst) - before_preflight,
                1,
                "写前 CSRF 预检 500 只应命中一次 GET /session/csrf"
            );

            let direct_csrf_500 = no_csrf_client.refresh_csrf_token().await.unwrap_err();
            assert!(!direct_csrf_500.is_write_outcome_uncertain());
            assert!(matches!(
                direct_csrf_500,
                DiscourseError::Transport {
                    stage: TransportStage::PreSend,
                    timed_out: false,
                    ..
                }
            ));

            // upload_composer_bytes 200 坏 JSON 也判定为结果未知
            let err_upload = client
                .upload_composer_bytes("a.png", "image/png", vec![1, 2, 3])
                .await
                .unwrap_err();
            assert!(err_upload.is_write_outcome_uncertain());

            // 4. send_request_once_with_client 两阶段超时与读体中断 + 单请求超时覆盖不污染默认 20s GET
            let http = client.http();
            let http_no_redir = client.http_no_redirect();
            let stage1_url = format!("{base}/stage1-slow");
            let err_s1_timeout = client
                .send_request_once_with_client(
                    &http_no_redir,
                    Method::POST,
                    &stage1_url,
                    None,
                    None,
                    &[],
                    None,
                    Some(Duration::from_millis(80)),
                )
                .await
                .unwrap_err();
            assert!(err_s1_timeout.is_timeout());
            assert!(err_s1_timeout.is_write_outcome_uncertain());

            // 默认 GET 无超时覆盖保持 20s，可以顺利等待 250ms 完成
            let get_ok = client
                .send_request_once_with_client(
                    &http,
                    Method::GET,
                    &stage1_url,
                    None,
                    None,
                    &[],
                    None,
                    None,
                )
                .await;
            assert!(get_ok.is_ok(), "单请求覆盖不应篡改默认 GET 超时: {get_ok:?}");

            // Stage 2 读体截断（非超时）与 Stage 2 读体超时
            let stage2_eof_url = format!("{base}/stage2-eof");
            let err_s2_eof = client
                .send_request_once_with_client(
                    &http_no_redir,
                    Method::POST,
                    &stage2_eof_url,
                    None,
                    None,
                    &[],
                    None,
                    Some(Duration::from_secs(5)),
                )
                .await
                .unwrap_err();
            assert!(!err_s2_eof.is_timeout());
            assert!(err_s2_eof.is_write_outcome_uncertain());

            let stage2_slow_url = format!("{base}/stage2-slow");
            let err_s2_timeout = client
                .send_request_once_with_client(
                    &http_no_redir,
                    Method::POST,
                    &stage2_slow_url,
                    None,
                    None,
                    &[],
                    None,
                    Some(Duration::from_millis(80)),
                )
                .await
                .unwrap_err();
            assert!(err_s2_timeout.is_timeout());
            assert!(err_s2_timeout.is_write_outcome_uncertain());

            server.abort();
        });
    }

    #[test]
    fn mock_http_verifies_pinned_site_snapshot_and_readonly_reconciliation() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        async fn spawn_inspect_server() -> (
            u16,
            Arc<Mutex<Vec<String>>>,
            tokio::task::JoinHandle<()>,
        ) {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let port = listener.local_addr().unwrap().port();
            let captured = Arc::new(Mutex::new(Vec::new()));
            let captured_c = Arc::clone(&captured);

            let handle = tokio::spawn(async move {
                loop {
                    let Ok((mut stream, _)) = listener.accept().await else {
                        break;
                    };
                    let cap = Arc::clone(&captured_c);
                    tokio::spawn(async move {
                        let mut buf = [0u8; 8192];
                        let n = stream.read(&mut buf).await.unwrap_or(0);
                        let req = String::from_utf8_lossy(&buf[..n]).to_string();
                        if let Ok(mut g) = cap.lock() {
                            g.push(req.clone());
                        }
                        let req_line = req.lines().next().unwrap_or("");
                        let body = if req_line.starts_with("GET /t/100.json ")
                            || req_line == "GET /t/100.json"
                            || req_line.starts_with("GET /t/100/2.json")
                        {
                            r#"{
                                "id": 100,
                                "title": "Inspect Topic",
                                "slug": "inspect-topic",
                                "posts_count": 2,
                                "highest_post_number": 2,
                                "post_stream": {
                                    "stream": [10, 11],
                                    "posts": [{
                                        "id": 10,
                                        "topic_id": 100,
                                        "post_number": 1,
                                        "user_id": 7,
                                        "username": "op_user",
                                        "created_at": "2026-12-01T09:00:00Z"
                                    }]
                                }
                            }"#
                        } else if req_line.starts_with("GET /posts/11.json") {
                            r#"{
                                "id": 11,
                                "topic_id": 100,
                                "post_number": 2,
                                "user_id": 42,
                                "username": "alice",
                                "reply_to_post_number": 1,
                                "raw": "hello raw",
                                "created_at": "2026-12-01T10:00:00Z"
                            }"#
                        } else if req_line.starts_with("GET /posts/99.json") {
                            r#"{
                                "id": 99,
                                "topic_id": 200,
                                "post_number": 1,
                                "user_id": 88,
                                "username": "bob",
                                "raw": "site b post",
                                "created_at": "2026-12-02T10:00:00Z"
                            }"#
                        } else {
                            "{}"
                        };
                        let raw = format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                            body.len(),
                            body
                        );
                        let _ = stream.write_all(raw.as_bytes()).await;
                    });
                }
            });
            (port, captured, handle)
        }

        let rt = tokio::runtime::Runtime::new().unwrap();
        rt.block_on(async {
            let (port_a, reqs_a, srv_a) = spawn_inspect_server().await;
            let (port_b, reqs_b, srv_b) = spawn_inspect_server().await;

            let site_a = format!("http://127.0.0.1:{port_a}");
            let site_b = format!("http://localhost:{port_b}");

            let client = DiscourseClient::new(&site_a).unwrap();
            client.apply_session(&PersistedSession {
                site_origin: site_a.clone(),
                username: Some("alice".to_string()),
                user_agent: DEFAULT_USER_AGENT.to_string(),
                csrf_token: Some("csrf-a".to_string()),
                accept_language: None,
                cookies: vec![StoredCookie {
                    name: "_t".to_string(),
                    value: "tok_a".to_string(),
                    domain: "127.0.0.1".to_string(),
                    path: "/".to_string(),
                    secure: false,
                    http_only: true,
                    expires_at_unix: None,
                }],
            });

            // 固定快照：共享同一 HTTP 池，但切站不漂移且保留站点 A 凭据
            let pinned = client.pinned_to_current_site();
            assert!(Arc::ptr_eq(&client.inner, &pinned.inner));
            assert_eq!(pinned.current_origin(), site_a);

            client.switch_site_origin(&site_b);
            client.apply_session(&PersistedSession {
                site_origin: site_b.clone(),
                username: Some("bob".to_string()),
                user_agent: DEFAULT_USER_AGENT.to_string(),
                csrf_token: Some("csrf-b".to_string()),
                accept_language: None,
                cookies: vec![StoredCookie {
                    name: "_t".to_string(),
                    value: "tok_b".to_string(),
                    domain: "localhost".to_string(),
                    path: "/".to_string(),
                    secure: false,
                    http_only: true,
                    expires_at_unix: None,
                }],
            });

            assert_eq!(client.current_origin(), site_b);
            assert_eq!(pinned.current_origin(), site_a);
            assert!(pinned.has_auth_token());

            // 无 track_visit 副作用的话题流只读快照请求到站点 A
            let stream_snap = pinned.fetch_topic_stream_readonly(100).await.unwrap();
            assert_eq!(stream_snap.topic_id, 100);
            assert_eq!(stream_snap.stream_post_ids, vec![10, 11]);
            assert_eq!(stream_snap.highest_post_number, 2);
            assert_eq!(stream_snap.posts.len(), 1);
            assert_eq!(stream_snap.posts[0].username, "op_user");
            assert_eq!(stream_snap.posts[0].user_id, Some(7));

            // 单楼层只读源码快照请求到站点 A
            let post_snap = pinned.fetch_post_raw_readonly(11).await.unwrap();
            assert_eq!(post_snap.id, 11);
            assert_eq!(post_snap.topic_id, Some(100));
            assert_eq!(post_snap.post_number, 2);
            assert_eq!(post_snap.user_id, Some(42));
            assert_eq!(post_snap.username, "alice");
            assert_eq!(post_snap.reply_to_post_number, Some(1));
            assert_eq!(post_snap.raw.as_deref(), Some("hello raw"));
            assert_eq!(post_snap.created_at, "2026-12-01T10:00:00Z");

            // 原 client 已切换至站点 B，请求只发往站点 B 并携带 tok_b
            let b_snap = client.fetch_post_raw_readonly(99).await.unwrap();
            assert_eq!(b_snap.username, "bob");
            assert_eq!(b_snap.raw.as_deref(), Some("site b post"));

            // 后台静默只读详情请求（带与不带楼层）不得附带 track_visit 或 Discourse-Track-View 头
            let silent_root = pinned.fetch_topic_detail_silent_background(100, None).await.unwrap();
            assert_eq!(silent_root.id, 100);
            assert_eq!(silent_root.posts.len(), 1);
            let silent_post = pinned.fetch_topic_detail_silent_background(100, Some(2)).await.unwrap();
            assert_eq!(silent_post.id, 100);

            let captured_a = reqs_a.lock().unwrap().clone();
            assert_eq!(captured_a.len(), 4);
            let req_stream_lower = captured_a[0].to_ascii_lowercase();
            assert!(captured_a[0].starts_with("GET /t/100.json "));
            assert!(!req_stream_lower.contains("track_visit"));
            assert!(!req_stream_lower.contains("discourse-track-view"));
            assert!(captured_a[0].contains("_t=tok_a"));
            assert!(!captured_a[0].contains("tok_b"));
            assert!(captured_a[1].contains("_t=tok_a"));
            for silent_req in &captured_a[2..4] {
                let lower = silent_req.to_ascii_lowercase();
                assert!(!lower.contains("track_visit"));
                assert!(!lower.contains("discourse-track-view"));
                assert!(silent_req.contains("_t=tok_a"));
            }
            assert!(captured_a[2].starts_with("GET /t/100.json "));
            assert!(captured_a[3].starts_with("GET /t/100/2.json "));

            let captured_b = reqs_b.lock().unwrap().clone();
            assert_eq!(captured_b.len(), 1);
            assert!(captured_b[0].contains("_t=tok_b"));
            assert!(!captured_b[0].contains("tok_a"));

            srv_a.abort();
            srv_b.abort();
        });
    }

    #[test]
    fn mock_http_verifies_pinned_session_isolation_across_same_site_switch_clear_and_concurrent_writes()
    {
        use std::sync::atomic::{AtomicUsize, Ordering};
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        #[derive(Debug, Clone)]
        struct CapturedHttpRequest {
            req_line: String,
            headers_lower: String,
            body: String,
        }

        async fn spawn_capture_server() -> (
            u16,
            Arc<Mutex<Vec<CapturedHttpRequest>>>,
            tokio::task::JoinHandle<()>,
        ) {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let port = listener.local_addr().unwrap().port();
            let captured = Arc::new(Mutex::new(Vec::new()));
            let captured_c = Arc::clone(&captured);
            let post_hits = Arc::new(AtomicUsize::new(0));

            let handle = tokio::spawn(async move {
                loop {
                    let Ok((mut stream, _)) = listener.accept().await else {
                        break;
                    };
                    let cap = Arc::clone(&captured_c);
                    let posts_c = Arc::clone(&post_hits);
                    tokio::spawn(async move {
                        let mut buf = Vec::new();
                        let mut tmp = [0u8; 4096];
                        let mut expected_total: Option<usize> = None;
                        loop {
                            let n = stream.read(&mut tmp).await.unwrap_or(0);
                            if n == 0 {
                                break;
                            }
                            buf.extend_from_slice(&tmp[..n]);
                            if expected_total.is_none()
                                && let Some(hdr_end) = buf.windows(4).position(|w| w == b"\r\n\r\n")
                            {
                                let hdr_str = String::from_utf8_lossy(&buf[..hdr_end]);
                                let content_len = hdr_str
                                    .lines()
                                    .find_map(|line| {
                                        let (k, v) = line.split_once(':')?;
                                        k.trim()
                                            .eq_ignore_ascii_case("content-length")
                                            .then(|| v.trim().parse::<usize>().ok())
                                            .flatten()
                                    })
                                    .unwrap_or(0);
                                expected_total = Some(hdr_end + 4 + content_len);
                            }
                            if let Some(total) = expected_total
                                && buf.len() >= total
                            {
                                break;
                            }
                        }
                        let raw_req = String::from_utf8_lossy(&buf).to_string();
                        let (hdr_part, body_part) =
                            raw_req.split_once("\r\n\r\n").unwrap_or((&raw_req, ""));
                        let req_line = hdr_part.lines().next().unwrap_or("").to_string();
                        if let Ok(mut g) = cap.lock() {
                            g.push(CapturedHttpRequest {
                                req_line: req_line.clone(),
                                headers_lower: hdr_part.to_ascii_lowercase(),
                                body: body_part.to_string(),
                            });
                        }

                        let (status, extra_headers, body) =
                            if req_line.starts_with("GET /session/csrf") {
                                (
                                    200,
                                    vec![("Content-Type", "application/json")],
                                    r#"{"csrf":"csrf-a-fresh"}"#.to_string(),
                                )
                            } else if req_line.starts_with("PUT /notifications/mark-read") {
                                if body_part.contains("id=99") {
                                    (
                                        200,
                                        vec![(
                                            "Set-Cookie",
                                            "_t=tok_a_renewed; Path=/; HttpOnly",
                                        )],
                                        "{}".to_string(),
                                    )
                                } else {
                                    (200, vec![("Content-Type", "application/json")], "{}".to_string())
                                }
                            } else if req_line.starts_with("POST /posts.json") {
                                let idx = posts_c.fetch_add(1, Ordering::SeqCst);
                                if body_part.contains("trigger_bad_csrf") && idx == 0 {
                                    (403, vec![("Content-Type", "text/plain")], "BAD CSRF".to_string())
                                } else {
                                    (
                                        200,
                                        vec![("Set-Cookie", "_t=tok_a_rotated; Path=/; HttpOnly")],
                                        r#"{"post":{"id":501,"topic_id":100,"post_number":3,"username":"alice","created_at":"2026-12-03T10:00:00Z"}}"#.to_string(),
                                    )
                                }
                            } else if req_line.starts_with("GET /posts/11.json") {
                                (
                                    200,
                                    vec![("Content-Type", "application/json")],
                                    r#"{"id":11,"topic_id":100,"post_number":2,"user_id":42,"username":"alice","raw":"ok","created_at":"2026-12-03T09:00:00Z"}"#.to_string(),
                                )
                            } else {
                                (200, vec![("Content-Type", "application/json")], "{}".to_string())
                            };

                        let mut raw = format!(
                            "HTTP/1.1 {status} OK\r\nContent-Length: {}\r\nConnection: close\r\n",
                            body.len()
                        );
                        for (k, v) in extra_headers {
                            raw.push_str(&format!("{k}: {v}\r\n"));
                        }
                        raw.push_str("\r\n");
                        raw.push_str(&body);
                        let _ = stream.write_all(raw.as_bytes()).await;
                    });
                }
            });

            (port, captured, handle)
        }

        let rt = tokio::runtime::Runtime::new().unwrap();
        rt.block_on(async {
            // Part 1: 显式冻结快照在同站换号、跨站切换与 clear_session 后仍严格保持原站点、原 Cookie、原 CSRF 与原 UA
            let (port_a, reqs_a, srv_a) = spawn_capture_server().await;
            let (port_b, reqs_b, srv_b) = spawn_capture_server().await;
            let site_a = format!("http://127.0.0.1:{port_a}");
            let site_b = format!("http://localhost:{port_b}");

            let client = DiscourseClient::new(&site_a).unwrap();
            client.apply_session(&PersistedSession {
                site_origin: site_a.clone(),
                username: Some("alice".to_string()),
                user_agent: DEFAULT_USER_AGENT.to_string(),
                csrf_token: Some("csrf-a".to_string()),
                accept_language: Some("zh-CN".to_string()),
                cookies: vec![StoredCookie {
                    name: "_t".to_string(),
                    value: "tok_a".to_string(),
                    domain: "127.0.0.1".to_string(),
                    path: "/".to_string(),
                    secure: false,
                    http_only: true,
                    expires_at_unix: None,
                }],
            });

            let snap_a = client.pinned_to_current_session();
            let snap_a_alias = client.pinned_snapshot();
            assert_eq!(snap_a.current_origin(), site_a);
            assert_eq!(snap_a_alias.current_origin(), site_a);

            // 同站切号为 bob（新 Cookie + 新 CSRF + 新 UA）
            let ua_b = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/140.0.0.0 Safari/537.36";
            client.apply_session(&PersistedSession {
                site_origin: site_a.clone(),
                username: Some("bob".to_string()),
                user_agent: ua_b.to_string(),
                csrf_token: Some("csrf-b".to_string()),
                accept_language: Some("en-US".to_string()),
                cookies: vec![StoredCookie {
                    name: "_t".to_string(),
                    value: "tok_b".to_string(),
                    domain: "127.0.0.1".to_string(),
                    path: "/".to_string(),
                    secure: false,
                    http_only: true,
                    expires_at_unix: None,
                }],
            });

            // 跨站切到 site_b，再清空主客户端
            client.switch_site_origin(&site_b);
            client.apply_session(&PersistedSession {
                site_origin: site_b.clone(),
                username: Some("carol".to_string()),
                user_agent: ua_b.to_string(),
                csrf_token: Some("csrf-c".to_string()),
                accept_language: Some("en-US".to_string()),
                cookies: vec![StoredCookie {
                    name: "_t".to_string(),
                    value: "tok_c".to_string(),
                    domain: "localhost".to_string(),
                    path: "/".to_string(),
                    secure: false,
                    http_only: true,
                    expires_at_unix: None,
                }],
            });
            let before_clear_auth_ver = client.auth_cookie_version();
            client.clear_session();

            // 误在快照上调用 apply_session / switch_site_origin / set_accept_language 不得篡改自身或主客户端
            snap_a.apply_session(&PersistedSession {
                site_origin: site_b.clone(),
                username: Some("evil".to_string()),
                user_agent: ua_b.to_string(),
                csrf_token: Some("csrf-evil".to_string()),
                accept_language: Some("fr-FR".to_string()),
                cookies: vec![],
            });
            snap_a.switch_site_origin(&site_b);
            snap_a.set_accept_language("fr-FR");

            // 通过 snap_a 发写请求（包含 403 BAD CSRF 自动重刷新并重放）与标读，均只打往 site_a 且带 tok_a
            let post_res = snap_a
                .create_reply(100, "trigger_bad_csrf", None, None)
                .await
                .unwrap();
            assert!(!post_res.enqueued);
            assert_eq!(post_res.post.as_ref().map(|p| p.id), Some(501));
            snap_a_alias.mark_notifications_read(None).await.unwrap();
            let _ = snap_a.fetch_post_raw_readonly(11).await.unwrap();

            assert!(reqs_b.lock().unwrap().is_empty());
            let captured_a = reqs_a.lock().unwrap().clone();
            // 1) POST /posts.json (403 BAD CSRF with csrf-a)
            // 2) GET /session/csrf (fresh csrf-a-fresh)
            // 3) POST /posts.json (replay with csrf-a-fresh -> Set-Cookie tok_a_rotated)
            // 4) PUT /notifications/mark-read via snap_a_alias (csrf-a, tok_a)
            // 5) GET /posts/11.json via snap_a (tok_a_rotated)
            assert_eq!(captured_a.len(), 5);
            assert!(captured_a[0].body.contains("trigger_bad_csrf"));
            assert!(captured_a[3].body.is_empty());
            for (idx, req) in captured_a.iter().enumerate() {
                assert!(
                    req.headers_lower.contains(&format!("host: 127.0.0.1:{port_a}")),
                    "req #{idx} Host 应固定在 site_a: {}",
                    req.headers_lower
                );
                assert!(
                    req.headers_lower.contains("chrome/131.0.0.0"),
                    "req #{idx} UA 不得被切号篡改: {}",
                    req.headers_lower
                );
                assert!(
                    req.headers_lower.contains("accept-language: zh-cn"),
                    "req #{idx} Accept-Language 不得被切号篡改"
                );
                assert!(
                    !req.headers_lower.contains("tok_b") && !req.headers_lower.contains("tok_c"),
                    "req #{idx} 绝不可携带新账号 Cookie: {}",
                    req.headers_lower
                );
                assert!(
                    !req.headers_lower.contains("csrf-b")
                        && !req.headers_lower.contains("csrf-c")
                        && !req.headers_lower.contains("csrf-evil"),
                    "req #{idx} 绝不可携带新账号 CSRF"
                );
            }
            assert!(captured_a[0].headers_lower.contains("cookie: _t=tok_a"));
            assert!(captured_a[0].headers_lower.contains("x-csrf-token: csrf-a"));
            assert!(captured_a[0].headers_lower.contains(&format!("origin: {site_a}")));
            assert!(captured_a[3].req_line.starts_with("PUT /notifications/mark-read"));
            assert!(captured_a[3].headers_lower.contains("cookie: _t=tok_a"));
            assert!(captured_a[3].headers_lower.contains(&format!("origin: {site_a}")));

            // 原客户端处于 clear_session 状态，绝不被 snap_a 收到 Set-Cookie 回写污染
            assert!(!client.has_auth_token());
            assert_eq!(client.auth_cookie_version(), before_clear_auth_ver);

            srv_a.abort();
            srv_b.abort();

            // Part 2: 未预先 pin 的共享 client 直接调用 mark_notifications_read(None) 时，
            // 在异步 CSRF 预检期间并发 apply_session 换号甚至切站，仍严守旧账号 Cookie/Origin，且不污染新账号
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let port_race = listener.local_addr().unwrap().port();
            let site_race = format!("http://127.0.0.1:{port_race}");
            let site_other = "http://localhost:59999".to_string();

            let (csrf_seen_tx, csrf_seen_rx) = tokio::sync::oneshot::channel::<()>();
            let (csrf_go_tx, csrf_go_rx) = tokio::sync::oneshot::channel::<()>();
            let csrf_seen_tx = Arc::new(Mutex::new(Some(csrf_seen_tx)));
            let csrf_go_rx = Arc::new(tokio::sync::Mutex::new(Some(csrf_go_rx)));
            let race_reqs = Arc::new(Mutex::new(Vec::<CapturedHttpRequest>::new()));
            let race_reqs_c = Arc::clone(&race_reqs);

            let race_srv = tokio::spawn(async move {
                loop {
                    let Ok((mut stream, _)) = listener.accept().await else {
                        break;
                    };
                    let cap = Arc::clone(&race_reqs_c);
                    let seen_tx = Arc::clone(&csrf_seen_tx);
                    let go_rx = Arc::clone(&csrf_go_rx);
                    tokio::spawn(async move {
                        let mut buf = [0u8; 4096];
                        let n = stream.read(&mut buf).await.unwrap_or(0);
                        let raw_req = String::from_utf8_lossy(&buf[..n]).to_string();
                        let (hdr_part, body_part) =
                            raw_req.split_once("\r\n\r\n").unwrap_or((&raw_req, ""));
                        let req_line = hdr_part.lines().next().unwrap_or("").to_string();
                        if let Ok(mut g) = cap.lock() {
                            g.push(CapturedHttpRequest {
                                req_line: req_line.clone(),
                                headers_lower: hdr_part.to_ascii_lowercase(),
                                body: body_part.to_string(),
                            });
                        }
                        if req_line.starts_with("GET /session/csrf") {
                            if let Ok(mut g) = seen_tx.lock()
                                && let Some(tx) = g.take()
                            {
                                let _ = tx.send(());
                            }
                            if let Some(rx) = go_rx.lock().await.take() {
                                let _ = rx.await;
                            }
                            let body = r#"{"csrf":"csrf-a-race"}"#;
                            let raw = format!(
                                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nSet-Cookie: _t=tok_a_stale_rot; Path=/\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                                body.len(),
                                body
                            );
                            let _ = stream.write_all(raw.as_bytes()).await;
                        } else {
                            let raw = "HTTP/1.1 200 OK\r\nContent-Length: 2\r\nSet-Cookie: _t=tok_a_renewed; Path=/\r\nConnection: close\r\n\r\n{}";
                            let _ = stream.write_all(raw.as_bytes()).await;
                        }
                    });
                }
            });

            let shared_client = DiscourseClient::new(&site_race).unwrap();
            shared_client.apply_session(&PersistedSession {
                site_origin: site_race.clone(),
                username: Some("alice".to_string()),
                user_agent: DEFAULT_USER_AGENT.to_string(),
                csrf_token: None,
                accept_language: None,
                cookies: vec![StoredCookie {
                    name: "_t".to_string(),
                    value: "tok_a".to_string(),
                    domain: "127.0.0.1".to_string(),
                    path: "/".to_string(),
                    secure: false,
                    http_only: true,
                    expires_at_unix: None,
                }],
            });

            let c_bg = shared_client.clone();
            let mark_task = tokio::spawn(async move { c_bg.mark_notifications_read(None).await });

            tokio::time::timeout(Duration::from_secs(5), csrf_seen_rx)
                .await
                .expect("应已触发 CSRF 预检")
                .unwrap();

            // 预检挂起期间抢先同站换号再切站
            shared_client.apply_session(&PersistedSession {
                site_origin: site_race.clone(),
                username: Some("bob".to_string()),
                user_agent: DEFAULT_USER_AGENT.to_string(),
                csrf_token: Some("csrf-b".to_string()),
                accept_language: None,
                cookies: vec![StoredCookie {
                    name: "_t".to_string(),
                    value: "tok_b".to_string(),
                    domain: "127.0.0.1".to_string(),
                    path: "/".to_string(),
                    secure: false,
                    http_only: true,
                    expires_at_unix: None,
                }],
            });
            shared_client.switch_site_origin(&site_other);
            shared_client.apply_session(&PersistedSession {
                site_origin: site_other.clone(),
                username: Some("bob".to_string()),
                user_agent: DEFAULT_USER_AGENT.to_string(),
                csrf_token: Some("csrf-other".to_string()),
                accept_language: None,
                cookies: vec![StoredCookie {
                    name: "_t".to_string(),
                    value: "tok_other".to_string(),
                    domain: "localhost".to_string(),
                    path: "/".to_string(),
                    secure: false,
                    http_only: true,
                    expires_at_unix: None,
                }],
            });

            let _ = csrf_go_tx.send(());
            mark_task.await.unwrap().unwrap();

            let captured_race = race_reqs.lock().unwrap().clone();
            assert_eq!(captured_race.len(), 2);
            assert!(captured_race[0].req_line.starts_with("GET /session/csrf"));
            assert!(captured_race[0].headers_lower.contains("cookie: _t=tok_a"));
            assert!(captured_race[1].req_line.starts_with("PUT /notifications/mark-read"));
            assert!(
                captured_race[1].headers_lower.contains("cookie: _t=tok_a_stale_rot"),
                "标读请求绝不能发出新账号 tok_b/tok_other: {}",
                captured_race[1].headers_lower
            );
            assert!(!captured_race[1].headers_lower.contains("tok_b"));
            assert!(!captured_race[1].headers_lower.contains("tok_other"));
            assert!(captured_race[1].headers_lower.contains(&format!("origin: {site_race}")));
            assert!(captured_race[1].headers_lower.contains("x-csrf-token: csrf-a-race"));

            // 新站点/新账号状态完全未被旧任务 CSRF/Set-Cookie 覆盖
            assert_eq!(shared_client.current_origin(), site_other);
            assert_eq!(
                shared_client.export_session(&None).csrf_token.as_deref(),
                Some("csrf-other")
            );
            assert!(
                shared_client
                    .cookie_store()
                    .export_all()
                    .iter()
                    .any(|c| c.name == "_t" && c.value == "tok_other")
            );
            assert!(
                !shared_client
                    .cookie_store()
                    .export_all()
                    .iter()
                    .any(|c| c.value.contains("tok_a"))
            );

            // Part 3: 未切号时，主客户端正常写操作仍同步保留新 CSRF 与 Set-Cookie 续期
            let renew_client = DiscourseClient::new(&site_race).unwrap();
            renew_client.apply_session(&PersistedSession {
                site_origin: site_race.clone(),
                username: Some("alice".to_string()),
                user_agent: DEFAULT_USER_AGENT.to_string(),
                csrf_token: None,
                accept_language: None,
                cookies: vec![StoredCookie {
                    name: "_t".to_string(),
                    value: "tok_a".to_string(),
                    domain: "127.0.0.1".to_string(),
                    path: "/".to_string(),
                    secure: false,
                    http_only: true,
                    expires_at_unix: None,
                }],
            });
            let ver_before = renew_client.auth_cookie_version();
            renew_client.mark_notifications_read(Some(99)).await.unwrap();
            assert!(renew_client.auth_cookie_version() > ver_before);
            assert_eq!(
                renew_client.export_session(&None).csrf_token.as_deref(),
                Some("csrf-a-race")
            );
            assert!(
                renew_client
                    .cookie_store()
                    .export_all()
                    .iter()
                    .any(|c| c.name == "_t" && c.value == "tok_a_renewed")
            );

            race_srv.abort();
        });
    }

    #[test]
    fn mock_http_prevents_write_scope_reverse_overwrite_of_cookie_and_csrf() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let rt = tokio::runtime::Runtime::new().unwrap();
        rt.block_on(async {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let port = listener.local_addr().unwrap().port();

            let (w1_hdr_tx, w1_hdr_rx) = tokio::sync::oneshot::channel::<()>();
            let (w1_body_tx, w1_body_rx) = tokio::sync::oneshot::channel::<()>();
            let w1_hdr_tx = Arc::new(Mutex::new(Some(w1_hdr_tx)));
            let w1_body_rx = Arc::new(tokio::sync::Mutex::new(Some(w1_body_rx)));

            let (c1_hdr_tx, c1_hdr_rx) = tokio::sync::oneshot::channel::<()>();
            let (c1_body_tx, c1_body_rx) = tokio::sync::oneshot::channel::<()>();
            let c1_hdr_tx = Arc::new(Mutex::new(Some(c1_hdr_tx)));
            let c1_body_rx = Arc::new(tokio::sync::Mutex::new(Some(c1_body_rx)));

            let (h1_hdr_tx, h1_hdr_rx) = tokio::sync::oneshot::channel::<()>();
            let (h1_body_tx, h1_body_rx) = tokio::sync::oneshot::channel::<()>();
            let h1_hdr_tx = Arc::new(Mutex::new(Some(h1_hdr_tx)));
            let h1_body_rx = Arc::new(tokio::sync::Mutex::new(Some(h1_body_rx)));

            let csrf_hits = Arc::new(AtomicUsize::new(0));

            let srv = tokio::spawn(async move {
                loop {
                    let Ok((mut stream, _)) = listener.accept().await else {
                        break;
                    };
                    let w1_hdr_tx = Arc::clone(&w1_hdr_tx);
                    let w1_body_rx = Arc::clone(&w1_body_rx);
                    let c1_hdr_tx = Arc::clone(&c1_hdr_tx);
                    let c1_body_rx = Arc::clone(&c1_body_rx);
                    let h1_hdr_tx = Arc::clone(&h1_hdr_tx);
                    let h1_body_rx = Arc::clone(&h1_body_rx);
                    let csrf_hits = Arc::clone(&csrf_hits);

                    tokio::spawn(async move {
                        let mut buf = Vec::new();
                        let mut tmp = [0u8; 4096];
                        let mut expected_total: Option<usize> = None;
                        loop {
                            let n = stream.read(&mut tmp).await.unwrap_or(0);
                            if n == 0 {
                                break;
                            }
                            buf.extend_from_slice(&tmp[..n]);
                            if expected_total.is_none()
                                && let Some(hdr_end) = buf.windows(4).position(|w| w == b"\r\n\r\n")
                            {
                                let hdr_str = String::from_utf8_lossy(&buf[..hdr_end]);
                                let content_len = hdr_str
                                    .lines()
                                    .find_map(|line| {
                                        let (k, v) = line.split_once(':')?;
                                        k.trim()
                                            .eq_ignore_ascii_case("content-length")
                                            .then(|| v.trim().parse::<usize>().ok())
                                            .flatten()
                                    })
                                    .unwrap_or(0);
                                expected_total = Some(hdr_end + 4 + content_len);
                            }
                            if let Some(total) = expected_total
                                && buf.len() >= total
                            {
                                break;
                            }
                        }
                        let raw_req = String::from_utf8_lossy(&buf).to_string();
                        let (hdr_part, body_part) =
                            raw_req.split_once("\r\n\r\n").unwrap_or((&raw_req, ""));
                        let req_line = hdr_part.lines().next().unwrap_or("");

                        if req_line.starts_with("PUT /notifications/mark-read") {
                            if body_part.contains("id=101") {
                                // W1: 先下发较老响应头与 Set-Cookie，正文挂起等待 W2 先完成后才送达
                                let hdr = "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nSet-Cookie: _t=tok_w1_older; Path=/; HttpOnly\r\nSet-Cookie: _forum_session=sess_w1_older; Path=/\r\nContent-Length: 2\r\nConnection: close\r\n\r\n";
                                let _ = stream.write_all(hdr.as_bytes()).await;
                                let _ = stream.flush().await;
                                if let Ok(mut g) = w1_hdr_tx.lock()
                                    && let Some(tx) = g.take()
                                {
                                    let _ = tx.send(());
                                }
                                if let Some(rx) = w1_body_rx.lock().await.take() {
                                    let _ = rx.await;
                                }
                                let _ = stream.write_all(b"{}").await;
                            } else {
                                // W2: 后收到请求头并立即下发更新的 Set-Cookie 与完整响应
                                let raw = "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nSet-Cookie: _t=tok_w2_newer; Path=/; HttpOnly\r\nSet-Cookie: _forum_session=sess_w2_newer; Path=/\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{}";
                                let _ = stream.write_all(raw.as_bytes()).await;
                            }
                        } else if req_line.starts_with("GET /session/csrf") {
                            let idx = csrf_hits.fetch_add(1, Ordering::SeqCst);
                            match idx {
                                0 => {
                                    // CSRF-1: 先收响应头并暂挂正文
                                    let body = r#"{"csrf":"csrf-1-older"}"#;
                                    let hdr = format!(
                                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nSet-Cookie: _forum_session=sess_c1_older; Path=/\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                                        body.len()
                                    );
                                    let _ = stream.write_all(hdr.as_bytes()).await;
                                    let _ = stream.flush().await;
                                    if let Ok(mut g) = c1_hdr_tx.lock()
                                        && let Some(tx) = g.take()
                                    {
                                        let _ = tx.send(());
                                    }
                                    if let Some(rx) = c1_body_rx.lock().await.take() {
                                        let _ = rx.await;
                                    }
                                    let _ = stream.write_all(body.as_bytes()).await;
                                }
                                1 => {
                                    // CSRF-2: 后收响应头并立刻完成
                                    let body = r#"{"csrf":"csrf-2-newer"}"#;
                                    let raw = format!(
                                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nSet-Cookie: _forum_session=sess_c2_newer; Path=/\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                                        body.len(),
                                        body
                                    );
                                    let _ = stream.write_all(raw.as_bytes()).await;
                                }
                                _ => {
                                    // CSRF-3: 比慢首页更新的直接刷新
                                    let body = r#"{"csrf":"csrf-3-fresh"}"#;
                                    let raw = format!(
                                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nSet-Cookie: _forum_session=sess_c3_fresh; Path=/\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                                        body.len(),
                                        body
                                    );
                                    let _ = stream.write_all(raw.as_bytes()).await;
                                }
                            }
                        } else if req_line.starts_with("GET / ") {
                            let body = r#"<html><head><meta name="csrf-token" content="csrf-home-stale"><meta id="data-discourse-setup"></head><body><script id="data-preloaded" type="application/json">{"siteSettings":"{\"min_post_length\":5}"}</script></body></html>"#;
                            let hdr = format!(
                                "HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                                body.len()
                            );
                            let _ = stream.write_all(hdr.as_bytes()).await;
                            let _ = stream.flush().await;
                            if let Ok(mut g) = h1_hdr_tx.lock()
                                && let Some(tx) = g.take()
                            {
                                let _ = tx.send(());
                            }
                            if let Some(rx) = h1_body_rx.lock().await.take() {
                                let _ = rx.await;
                            }
                            let _ = stream.write_all(body.as_bytes()).await;
                        } else {
                            let _ = stream
                                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{}")
                                .await;
                        }
                    });
                }
            });

            let base = format!("http://127.0.0.1:{port}");
            let client = DiscourseClient::new(&base).unwrap();
            client.apply_session(&PersistedSession {
                site_origin: base.clone(),
                username: Some("alice".to_string()),
                user_agent: DEFAULT_USER_AGENT.to_string(),
                csrf_token: Some("csrf-init".to_string()),
                accept_language: None,
                cookies: vec![StoredCookie {
                    name: "_t".to_string(),
                    value: "tok_init".to_string(),
                    domain: "127.0.0.1".to_string(),
                    path: "/".to_string(),
                    secure: false,
                    http_only: true,
                    expires_at_unix: None,
                }],
            });

            // 1. Cookie 逆序防护：W1 先收到响应头但卡在读取正文，W2 后发先至更新主存储后，W1 完成绝不覆写 W2
            let c_w1 = client.clone();
            let w1_task = tokio::spawn(async move { c_w1.mark_notifications_read(Some(101)).await });
            tokio::time::timeout(Duration::from_secs(5), w1_hdr_rx)
                .await
                .expect("W1 应先收到响应头")
                .unwrap();

            // 轮询确认 W1 在未读完正文前就已经将 tok_w1_older 即时提交到主存储（非等到 Drop）
            let mut w1_committed_early = false;
            for _ in 0..50 {
                if client
                    .cookie_store()
                    .export_all()
                    .iter()
                    .any(|c| c.name == "_t" && c.value == "tok_w1_older")
                {
                    w1_committed_early = true;
                    break;
                }
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
            assert!(
                w1_committed_early,
                "W1 收到响应头后应在读正文前即时提交 Set-Cookie 到主存储"
            );

            // W2 后收头并先完成更新为 tok_w2_newer
            client.mark_notifications_read(Some(202)).await.unwrap();
            let ver_after_w2 = client.auth_cookie_version();
            assert!(
                client
                    .cookie_store()
                    .export_all()
                    .iter()
                    .any(|c| c.name == "_t" && c.value == "tok_w2_newer")
            );

            // 放行 W1 正文使其结束，不得将 tok_w2_newer 回退为 tok_w1_older，也不得推进 auth_cookie_version
            let _ = w1_body_tx.send(());
            w1_task.await.unwrap().unwrap();
            assert_eq!(client.auth_cookie_version(), ver_after_w2);
            let cookies_after = client.cookie_store().export_all();
            assert!(
                cookies_after
                    .iter()
                    .any(|c| c.name == "_t" && c.value == "tok_w2_newer"),
                "W1 晚结束不得把主存储 Cookie 回退为旧值: {cookies_after:?}"
            );
            assert!(
                cookies_after
                    .iter()
                    .any(|c| c.name == "_forum_session" && c.value == "sess_w2_newer")
            );

            // 2. CSRF 逆序防护：C1 先收到 /session/csrf 响应头（带 sess_c1_older）但正文迟到；
            // C2 后收头先完成提交 (sess_c2_newer, csrf-2-newer)；C1 晚完成不得盖掉 csrf-2-newer
            let c_csrf1 = client.clone();
            let c1_task = tokio::spawn(async move { c_csrf1.refresh_csrf_token().await });
            tokio::time::timeout(Duration::from_secs(5), c1_hdr_rx)
                .await
                .expect("C1 应先收到响应头")
                .unwrap();
            tokio::time::sleep(Duration::from_millis(15)).await;

            let c2_val = client.refresh_csrf_token().await.unwrap();
            assert_eq!(c2_val, "csrf-2-newer");
            assert_eq!(
                client.export_session(&None).csrf_token.as_deref(),
                Some("csrf-2-newer")
            );

            let _ = c1_body_tx.send(());
            let _ = c1_task.await.unwrap().unwrap();
            assert_eq!(
                client.export_session(&None).csrf_token.as_deref(),
                Some("csrf-2-newer"),
                "慢完成的 C1 不得用老 CSRF 覆盖更新的 csrf-2-newer"
            );
            assert!(
                client
                    .cookie_store()
                    .export_all()
                    .iter()
                    .any(|c| c.name == "_forum_session" && c.value == "sess_c2_newer")
            );

            // 3. 慢首页 fetch_preloaded_home_snapshot 先收响应头但正文晚到时，不得覆写之后刷新的 csrf-3-fresh
            let c_home = client.clone();
            let h1_task = tokio::spawn(async move { c_home.fetch_preloaded_home_snapshot().await });
            tokio::time::timeout(Duration::from_secs(5), h1_hdr_rx)
                .await
                .expect("首页请求 H1 应先收到响应头")
                .unwrap();
            tokio::time::sleep(Duration::from_millis(15)).await;

            let c3_val = client.refresh_csrf_token().await.unwrap();
            assert_eq!(c3_val, "csrf-3-fresh");
            let _ = h1_body_tx.send(());
            let _ = h1_task.await.unwrap().unwrap();
            assert_eq!(
                client.export_session(&None).csrf_token.as_deref(),
                Some("csrf-3-fresh"),
                "慢首页 H1 读完正文后不得用老 meta csrf 覆写 csrf-3-fresh"
            );

            srv.abort();
        });
    }

    #[test]
    fn mock_http_isolated_snapshot_resets_csrf_seq_watermarks_after_high_main_seq() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let rt = tokio::runtime::Runtime::new().unwrap();
        rt.block_on(async {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let port = listener.local_addr().unwrap().port();
            let captured = Arc::new(Mutex::new(Vec::<(String, String)>::new()));
            let captured_c = Arc::clone(&captured);

            let srv = tokio::spawn(async move {
                loop {
                    let Ok((mut stream, _)) = listener.accept().await else {
                        break;
                    };
                    let cap = Arc::clone(&captured_c);
                    tokio::spawn(async move {
                        let mut buf = Vec::new();
                        let mut tmp = [0u8; 4096];
                        let mut expected_total: Option<usize> = None;
                        loop {
                            let n = stream.read(&mut tmp).await.unwrap_or(0);
                            if n == 0 {
                                break;
                            }
                            buf.extend_from_slice(&tmp[..n]);
                            if expected_total.is_none()
                                && let Some(hdr_end) = buf.windows(4).position(|w| w == b"\r\n\r\n")
                            {
                                let hdr_str = String::from_utf8_lossy(&buf[..hdr_end]);
                                let content_len = hdr_str
                                    .lines()
                                    .find_map(|line| {
                                        let (k, v) = line.split_once(':')?;
                                        k.trim()
                                            .eq_ignore_ascii_case("content-length")
                                            .then(|| v.trim().parse::<usize>().ok())
                                            .flatten()
                                    })
                                    .unwrap_or(0);
                                expected_total = Some(hdr_end + 4 + content_len);
                            }
                            if let Some(total) = expected_total
                                && buf.len() >= total
                            {
                                break;
                            }
                        }
                        let raw_req = String::from_utf8_lossy(&buf).to_string();
                        let (hdr_part, _body_part) =
                            raw_req.split_once("\r\n\r\n").unwrap_or((&raw_req, ""));
                        let req_line = hdr_part.lines().next().unwrap_or("").to_string();
                        let hdr_lower = hdr_part.to_ascii_lowercase();
                        if let Ok(mut g) = cap.lock() {
                            g.push((req_line.clone(), hdr_lower.clone()));
                        }

                        let (status, body) = if req_line.starts_with("GET /session/csrf") {
                            (200, r#"{"csrf":"csrf-isolated-fresh"}"#.to_string())
                        } else if req_line.starts_with("POST /posts.json") {
                            if hdr_lower.contains("x-csrf-token: csrf-isolated-fresh") {
                                (
                                    200,
                                    r#"{"post":{"id":777,"topic_id":10,"post_number":2,"username":"alice","created_at":"2026-12-03T10:00:00Z"}}"#.to_string(),
                                )
                            } else {
                                (403, "BAD CSRF".to_string())
                            }
                        } else {
                            (200, "{}".to_string())
                        };
                        let raw = format!(
                            "HTTP/1.1 {status} OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                            body.len(),
                            body
                        );
                        let _ = stream.write_all(raw.as_bytes()).await;
                    });
                }
            });

            let base = format!("http://127.0.0.1:{port}");
            let client = DiscourseClient::new(&base).unwrap();
            // 先把主客户端序列水位推进到 > 20
            for idx in 1..=25_u32 {
                client.apply_session(&PersistedSession {
                    site_origin: base.clone(),
                    username: Some("alice".to_string()),
                    user_agent: DEFAULT_USER_AGENT.to_string(),
                    csrf_token: Some(format!("csrf-main-{idx}")),
                    accept_language: None,
                    cookies: vec![StoredCookie {
                        name: "_t".to_string(),
                        value: format!("tok-main-{idx}"),
                        domain: "127.0.0.1".to_string(),
                        path: "/".to_string(),
                        secure: false,
                        http_only: true,
                        expires_at_unix: None,
                    }],
                });
            }
            let main_csrf_seq = client.inner.csrf_token.read().unwrap().seq;
            assert!(main_csrf_seq > 20, "主仓 CSRF 水位应大于 20: {main_csrf_seq}");

            // 生成独立序列源的隔离仓快照，本地 CSRF 水位必须归零且 Cookie 序号从 1 起算
            let snap = client.pinned_to_current_session();
            assert_eq!(snap.cookie_store().seq_watermarks(), (1, 0, 0));
            assert_eq!(
                snap.pinned_site.as_ref().unwrap().csrf_token.read().unwrap().seq,
                0
            );
            assert_eq!(snap.read_csrf_token().as_deref(), Some("csrf-main-25"));

            // 触发 BAD CSRF 后清除旧 CSRF 并刷新写入，再自动重放必须带出新令牌
            let outcome = snap
                .create_reply(10, "isolated csrf replay check", None, None)
                .await
                .unwrap();
            assert_eq!(outcome.post.as_ref().map(|p| p.id), Some(777));
            assert_eq!(
                snap.read_csrf_token().as_deref(),
                Some("csrf-isolated-fresh")
            );
            // 隔离仓二次派生（nested）同样归零水位
            let nested = snap.pinned_to_current_session();
            assert_eq!(
                nested
                    .pinned_site
                    .as_ref()
                    .unwrap()
                    .csrf_token
                    .read()
                    .unwrap()
                    .seq,
                0
            );
            // 主客户端旧 CSRF 未被隔离仓改写
            assert_eq!(
                client.export_session(&None).csrf_token.as_deref(),
                Some("csrf-main-25")
            );

            let reqs = captured.lock().unwrap().clone();
            assert_eq!(reqs.len(), 3);
            assert!(reqs[0].0.starts_with("POST /posts.json"));
            assert!(reqs[0].1.contains("x-csrf-token: csrf-main-25"));
            assert!(reqs[1].0.starts_with("GET /session/csrf"));
            assert!(reqs[2].0.starts_with("POST /posts.json"));
            assert!(reqs[2].1.contains("x-csrf-token: csrf-isolated-fresh"));

            srv.abort();
        });
    }

    #[test]
    fn mock_http_pinned_write_client_syncs_unswitched_renewals_and_blocks_post_switch_overwrite() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let rt = tokio::runtime::Runtime::new().unwrap();
        rt.block_on(async {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let port = listener.local_addr().unwrap().port();
            let base = format!("http://127.0.0.1:{port}");
            let other_site = "http://localhost:59998".to_string();

            let (inflight_seen_tx, inflight_seen_rx) = tokio::sync::oneshot::channel::<()>();
            let (inflight_go_tx, inflight_go_rx) = tokio::sync::oneshot::channel::<()>();
            let inflight_seen_tx = Arc::new(Mutex::new(Some(inflight_seen_tx)));
            let inflight_go_rx = Arc::new(tokio::sync::Mutex::new(Some(inflight_go_rx)));
            let post_hits = Arc::new(AtomicUsize::new(0));
            let csrf_hits = Arc::new(AtomicUsize::new(0));
            let captured = Arc::new(Mutex::new(Vec::<(String, String)>::new()));
            let captured_c = Arc::clone(&captured);

            let srv = tokio::spawn(async move {
                loop {
                    let Ok((mut stream, _)) = listener.accept().await else {
                        break;
                    };
                    let cap = Arc::clone(&captured_c);
                    let seen_tx = Arc::clone(&inflight_seen_tx);
                    let go_rx = Arc::clone(&inflight_go_rx);
                    let post_hits_c = Arc::clone(&post_hits);
                    let csrf_hits_c = Arc::clone(&csrf_hits);

                    tokio::spawn(async move {
                        let mut buf = Vec::new();
                        let mut tmp = [0u8; 4096];
                        let mut expected_total: Option<usize> = None;
                        loop {
                            let n = stream.read(&mut tmp).await.unwrap_or(0);
                            if n == 0 {
                                break;
                            }
                            buf.extend_from_slice(&tmp[..n]);
                            if expected_total.is_none()
                                && let Some(hdr_end) = buf.windows(4).position(|w| w == b"\r\n\r\n")
                            {
                                let hdr_str = String::from_utf8_lossy(&buf[..hdr_end]);
                                let content_len = hdr_str
                                    .lines()
                                    .find_map(|line| {
                                        let (k, v) = line.split_once(':')?;
                                        k.trim()
                                            .eq_ignore_ascii_case("content-length")
                                            .then(|| v.trim().parse::<usize>().ok())
                                            .flatten()
                                    })
                                    .unwrap_or(0);
                                expected_total = Some(hdr_end + 4 + content_len);
                            }
                            if let Some(total) = expected_total
                                && buf.len() >= total
                            {
                                break;
                            }
                        }
                        let raw_req = String::from_utf8_lossy(&buf).to_string();
                        let (hdr_part, body_part) =
                            raw_req.split_once("\r\n\r\n").unwrap_or((&raw_req, ""));
                        let req_line = hdr_part.lines().next().unwrap_or("").to_string();
                        let hdr_lower = hdr_part.to_ascii_lowercase();
                        if let Ok(mut g) = cap.lock() {
                            g.push((req_line.clone(), hdr_lower.clone()));
                        }

                        if req_line.starts_with("PUT /notifications/mark-read") {
                            // 未切号期间核心写操作：触发一次 BAD CSRF 刷新并下发 _t / _forum_session 续期
                            let hit = post_hits_c.fetch_add(1, Ordering::SeqCst);
                            if hit == 0 {
                                let body = "BAD CSRF";
                                let raw = format!(
                                    "HTTP/1.1 403 Forbidden\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                                    body.len(),
                                    body
                                );
                                let _ = stream.write_all(raw.as_bytes()).await;
                            } else {
                                let raw = "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nSet-Cookie: _t=tok_a_renewed; Path=/; HttpOnly\r\nSet-Cookie: _forum_session=sess_a_renewed; Path=/; HttpOnly\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{}";
                                let _ = stream.write_all(raw.as_bytes()).await;
                            }
                        } else if req_line.starts_with("POST /topics/timings") {
                            if body_part.contains("timings%5B101%5D") || body_part.contains("timings[101]") {
                                let raw = "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nSet-Cookie: _t=tok_a_timings_renewed; Path=/; HttpOnly\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{}";
                                let _ = stream.write_all(raw.as_bytes()).await;
                            } else {
                                // 在途切号实验：收到请求后暂停响应头，等待主客户端切号后再下发旧账号续期
                                if let Ok(mut g) = seen_tx.lock()
                                    && let Some(tx) = g.take()
                                {
                                    let _ = tx.send(());
                                }
                                if let Some(rx) = go_rx.lock().await.take() {
                                    let _ = rx.await;
                                }
                                let raw = "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nSet-Cookie: _t=tok_a_stale_after_switch; Path=/; HttpOnly\r\nSet-Cookie: _forum_session=sess_a_stale_after_switch; Path=/; HttpOnly\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{}";
                                let _ = stream.write_all(raw.as_bytes()).await;
                            }
                        } else if req_line.starts_with("GET /session/csrf") {
                            let idx = csrf_hits_c.fetch_add(1, Ordering::SeqCst);
                            let body = if idx == 0 {
                                r#"{"csrf":"csrf-a-refreshed"}"#
                            } else {
                                r#"{"csrf":"csrf-a-post-switch"}"#
                            };
                            let raw = format!(
                                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                                body.len(),
                                body
                            );
                            let _ = stream.write_all(raw.as_bytes()).await;
                        } else {
                            let _ = stream
                                .write_all(
                                    b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{}",
                                )
                                .await;
                        }
                    });
                }
            });

            let client = DiscourseClient::new(&base).unwrap();
            client.apply_session(&PersistedSession {
                site_origin: base.clone(),
                username: Some("alice".to_string()),
                user_agent: DEFAULT_USER_AGENT.to_string(),
                csrf_token: Some("csrf-a-init".to_string()),
                accept_language: None,
                cookies: vec![
                    StoredCookie {
                        name: "_t".to_string(),
                        value: "tok_a_init".to_string(),
                        domain: "127.0.0.1".to_string(),
                        path: "/".to_string(),
                        secure: false,
                        http_only: true,
                        expires_at_unix: None,
                    },
                    StoredCookie {
                        name: "_forum_session".to_string(),
                        value: "sess_a_init".to_string(),
                        domain: "127.0.0.1".to_string(),
                        path: "/".to_string(),
                        secure: false,
                        http_only: true,
                        expires_at_unix: None,
                    },
                ],
            });

            // (a) 未切号期间：条件回写写客户端收到的新 _t / _forum_session 与刷新后 CSRF 必须同步回主客户端
            let epoch_a = client.active_session_epoch();
            let write_a_ok = client.pinned_write_client_for_session(epoch_a);
            let auth_ver_before = client.auth_cookie_version();
            write_a_ok.mark_notifications_read(None).await.unwrap();

            assert!(client.auth_cookie_version() > auth_ver_before);
            assert_eq!(
                client.export_session(&None).csrf_token.as_deref(),
                Some("csrf-a-refreshed")
            );
            let main_cookies_a = client.cookie_store().export_all();
            assert!(
                main_cookies_a
                    .iter()
                    .any(|c| c.name == "_t" && c.value == "tok_a_renewed"),
                "未切号期间新 _t 应同步回主客户端: {main_cookies_a:?}"
            );
            assert!(
                main_cookies_a
                    .iter()
                    .any(|c| c.name == "_forum_session" && c.value == "sess_a_renewed"),
                "未切号期间新 _forum_session 应同步回主客户端: {main_cookies_a:?}"
            );

            // 同一写客户端继续发阅读计时上报，收到的 _t 续期同样同步回主客户端
            let auth_ver_before_timings = client.auth_cookie_version();
            write_a_ok
                .report_timings(10, 500, &[(101, 500)])
                .await
                .unwrap();
            assert!(client.auth_cookie_version() > auth_ver_before_timings);
            assert!(
                client
                    .cookie_store()
                    .export_all()
                    .iter()
                    .any(|c| c.name == "_t" && c.value == "tok_a_timings_renewed")
            );

            // (b) 发送在途发生同站切号：旧写客户端携带原账号凭据发往服务器，切号后回来的续期与 CSRF 绝不污染主客户端
            let write_a_race = client.pinned_write_client_for_session(client.active_session_epoch());
            let write_a_race_clone = write_a_race.clone();
            let race_task = tokio::spawn(async move {
                write_a_race_clone
                    .report_timings(10, 800, &[(202, 800)])
                    .await
            });

            tokio::time::timeout(Duration::from_secs(5), inflight_seen_rx)
                .await
                .expect("在途写请求应已到达服务端")
                .unwrap();

            // 在途期间主客户端同站切号为 bob
            client.apply_session(&PersistedSession {
                site_origin: base.clone(),
                username: Some("bob".to_string()),
                user_agent: DEFAULT_USER_AGENT.to_string(),
                csrf_token: Some("csrf-b-active".to_string()),
                accept_language: None,
                cookies: vec![
                    StoredCookie {
                        name: "_t".to_string(),
                        value: "tok_b_active".to_string(),
                        domain: "127.0.0.1".to_string(),
                        path: "/".to_string(),
                        secure: false,
                        http_only: true,
                        expires_at_unix: None,
                    },
                    StoredCookie {
                        name: "_forum_session".to_string(),
                        value: "sess_b_active".to_string(),
                        domain: "127.0.0.1".to_string(),
                        path: "/".to_string(),
                        secure: false,
                        http_only: true,
                        expires_at_unix: None,
                    },
                ],
            });
            assert!(client.active_session_epoch() > epoch_a);

            // 放行旧请求响应，之后再对旧写客户端调用一次 refresh_csrf_token 模拟晚到 CSRF 刷新
            let _ = inflight_go_tx.send(());
            race_task.await.unwrap().unwrap();
            let refreshed_on_stale = write_a_race.refresh_csrf_token().await.unwrap();
            assert_eq!(refreshed_on_stale, "csrf-a-post-switch");

            // 旧写客户端自身隔离快照拿到的是旧账号续期，且发出的请求不携带 bob Cookie
            assert!(
                write_a_race
                    .cookie_store()
                    .export_all()
                    .iter()
                    .any(|c| c.name == "_t" && c.value == "tok_a_stale_after_switch")
            );
            assert_eq!(
                write_a_race.read_csrf_token().as_deref(),
                Some("csrf-a-post-switch")
            );

            // 主客户端 bob 的 _t / _forum_session / CSRF 完全未被覆盖
            assert_eq!(
                client.export_session(&None).csrf_token.as_deref(),
                Some("csrf-b-active")
            );
            let main_cookies_b = client.cookie_store().export_all();
            assert!(
                main_cookies_b
                    .iter()
                    .any(|c| c.name == "_t" && c.value == "tok_b_active")
            );
            assert!(
                main_cookies_b
                    .iter()
                    .any(|c| c.name == "_forum_session" && c.value == "sess_b_active")
            );
            assert!(
                !main_cookies_b
                    .iter()
                    .any(|c| c.value.contains("tok_a_stale_after_switch")
                        || c.value.contains("sess_a_stale_after_switch"))
            );

            // 验证所有通过 write_a_ok / write_a_race 发出的请求都只带 alice 的 Cookie，绝不混发 bob 的 tok_b_active
            let reqs_alice = captured.lock().unwrap().clone();
            assert!(
                reqs_alice
                    .iter()
                    .all(|(_, hdr)| !hdr.contains("tok_b_active")),
                "旧账号写客户端请求绝不得携带新账号 tok_b_active: {reqs_alice:?}"
            );

            // (c) 显式 bump_session_epoch 与跨站 switch_site_origin 后，旧写客户端或过期 epoch 创建的写客户端同样禁止回写主客户端
            let epoch_b = client.active_session_epoch();
            let write_b_bumped = client.pinned_write_client_for_session(epoch_b);
            let bumped = client.bump_session_epoch();
            assert_eq!(bumped, epoch_b + 1);
            let write_b_stale_arg = client.pinned_write_client_for_session(epoch_b);
            write_b_bumped.refresh_csrf_token().await.unwrap();
            write_b_stale_arg.refresh_csrf_token().await.unwrap();
            assert_eq!(
                client.export_session(&None).csrf_token.as_deref(),
                Some("csrf-b-active")
            );

            let write_b_site = client.pinned_write_client_for_current_session();
            client.switch_site_origin(&other_site);
            write_b_site.refresh_csrf_token().await.unwrap();
            assert_eq!(client.current_origin(), other_site);
            assert_eq!(client.export_session(&None).csrf_token, None);

            srv.abort();
        });
    }

    #[test]
    fn mock_http_parallel_pinned_write_requests_preserve_cookie_renewal_when_peer_fails() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let rt = tokio::runtime::Runtime::new().unwrap();
        rt.block_on(async {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let port = listener.local_addr().unwrap().port();
            let base = format!("http://127.0.0.1:{port}");

            let (a_headers_sent_tx, a_headers_sent_rx) = tokio::sync::oneshot::channel::<()>();
            let (release_a_body_tx, release_a_body_rx) = tokio::sync::oneshot::channel::<()>();
            let a_headers_sent_tx = Arc::new(Mutex::new(Some(a_headers_sent_tx)));
            let release_a_body_rx = Arc::new(tokio::sync::Mutex::new(Some(release_a_body_rx)));

            let srv = tokio::spawn(async move {
                loop {
                    let Ok((mut stream, _)) = listener.accept().await else {
                        break;
                    };
                    let a_hdr_tx = Arc::clone(&a_headers_sent_tx);
                    let a_body_rx = Arc::clone(&release_a_body_rx);

                    tokio::spawn(async move {
                        let mut buf = Vec::new();
                        let mut tmp = [0u8; 4096];
                        let mut expected_total: Option<usize> = None;
                        loop {
                            let n = stream.read(&mut tmp).await.unwrap_or(0);
                            if n == 0 {
                                break;
                            }
                            buf.extend_from_slice(&tmp[..n]);
                            if expected_total.is_none()
                                && let Some(hdr_end) = buf.windows(4).position(|w| w == b"\r\n\r\n")
                            {
                                let hdr_str = String::from_utf8_lossy(&buf[..hdr_end]);
                                let content_len = hdr_str
                                    .lines()
                                    .find_map(|line| {
                                        let (k, v) = line.split_once(':')?;
                                        k.trim()
                                            .eq_ignore_ascii_case("content-length")
                                            .then(|| v.trim().parse::<usize>().ok())
                                            .flatten()
                                    })
                                    .unwrap_or(0);
                                expected_total = Some(hdr_end + 4 + content_len);
                            }
                            if let Some(total) = expected_total
                                && buf.len() >= total
                            {
                                break;
                            }
                        }
                        let raw_req = String::from_utf8_lossy(&buf).to_string();
                        let req_line = raw_req.lines().next().unwrap_or("");
                        if req_line.starts_with("PUT /notifications/mark-read") {
                            // 请求 A：先仅写出含 _t_new 轮换的响应头，暂缓写出响应体，等待并行请求 B 失败后再放行
                            let head = "HTTP/1.1 200 OK\r\nSet-Cookie: _t=tok_parallel_a_new; Path=/; HttpOnly\r\nContent-Type: application/json\r\nContent-Length: 2\r\nConnection: close\r\n\r\n";
                            let _ = stream.write_all(head.as_bytes()).await;
                            let _ = stream.flush().await;
                            if let Ok(mut g) = a_hdr_tx.lock()
                                && let Some(tx) = g.take()
                            {
                                let _ = tx.send(());
                            }
                            let rx = a_body_rx.lock().await.take();
                            if let Some(rx) = rx {
                                let _ = rx.await;
                            }
                            let _ = stream.write_all(b"{}").await;
                            let _ = stream.flush().await;
                        } else if req_line.starts_with("POST /topics/timings") {
                            // 请求 B：直接断开 TCP 模拟网络失败
                            drop(stream);
                        }
                    });
                }
            });

            let client = DiscourseClient::new(&base).unwrap();
            client.apply_session(&PersistedSession {
                site_origin: base.clone(),
                username: Some("alice".to_string()),
                user_agent: DEFAULT_USER_AGENT.to_string(),
                csrf_token: Some("csrf-init".to_string()),
                accept_language: None,
                cookies: vec![StoredCookie {
                    name: "_t".to_string(),
                    value: "tok_init".to_string(),
                    domain: "127.0.0.1".to_string(),
                    path: "/".to_string(),
                    secure: false,
                    http_only: true,
                    expires_at_unix: None,
                }],
            });

            let epoch = client.active_session_epoch();
            let auth_ver_before = client.auth_cookie_version();
            // 两条并发冻结写请求共享同一写客户端（同一隔离仓）
            let shared_pinned_write = client.pinned_write_client_for_session(epoch);
            let write_a = shared_pinned_write.clone();
            let write_b = shared_pinned_write;

            let task_a = tokio::spawn(async move { write_a.mark_notifications_read(None).await });

            tokio::time::timeout(Duration::from_secs(5), a_headers_sent_rx)
                .await
                .expect("请求 A 响应头应已发出")
                .unwrap();
            // 留出短暂窗口让 wreq 收完响应头并触发 set_cookies（此时请求 A 仍未收到响应体）
            tokio::time::sleep(Duration::from_millis(60)).await;

            // 在请求 A 尚未读完响应体期间，同仓并行请求 B 网络失败
            let err_b = write_b
                .report_timings(10, 500, &[(101, 500)])
                .await
                .expect_err("请求 B 应返回网络错误");
            assert!(err_b.is_write_outcome_uncertain());

            // 放行请求 A 响应体
            let _ = release_a_body_tx.send(());
            task_a
                .await
                .unwrap()
                .expect("请求 A 应正常完成而不受并行请求 B 失败污染");

            assert!(client.auth_cookie_version() > auth_ver_before);
            let main_cookies = client.cookie_store().export_all();
            assert!(
                main_cookies
                    .iter()
                    .any(|c| c.name == "_t" && c.value == "tok_parallel_a_new"),
                "同仓并行请求 B 失败绝不得清空或丢弃请求 A 的 _t 轮换提交: {main_cookies:?}"
            );

            srv.abort();
        });
    }

    #[test]
    fn mock_http_upload_composer_bytes_syncs_cookie_rotation_only_before_session_switch() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let rt = tokio::runtime::Runtime::new().unwrap();
        rt.block_on(async {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let port = listener.local_addr().unwrap().port();
            let base = format!("http://127.0.0.1:{port}");

            let upload_hits = Arc::new(AtomicUsize::new(0));
            let (race_seen_tx, race_seen_rx) = tokio::sync::oneshot::channel::<()>();
            let (race_go_tx, race_go_rx) = tokio::sync::oneshot::channel::<()>();
            let race_seen_tx = Arc::new(Mutex::new(Some(race_seen_tx)));
            let race_go_rx = Arc::new(tokio::sync::Mutex::new(Some(race_go_rx)));

            let srv = tokio::spawn(async move {
                loop {
                    let Ok((mut stream, _)) = listener.accept().await else {
                        break;
                    };
                    let hits_c = Arc::clone(&upload_hits);
                    let seen_tx = Arc::clone(&race_seen_tx);
                    let go_rx = Arc::clone(&race_go_rx);

                    tokio::spawn(async move {
                        let mut buf = Vec::new();
                        let mut tmp = [0u8; 4096];
                        let mut expected_total: Option<usize> = None;
                        loop {
                            let n = stream.read(&mut tmp).await.unwrap_or(0);
                            if n == 0 {
                                break;
                            }
                            buf.extend_from_slice(&tmp[..n]);
                            if expected_total.is_none()
                                && let Some(hdr_end) = buf.windows(4).position(|w| w == b"\r\n\r\n")
                            {
                                let hdr_str = String::from_utf8_lossy(&buf[..hdr_end]);
                                let content_len = hdr_str
                                    .lines()
                                    .find_map(|line| {
                                        let (k, v) = line.split_once(':')?;
                                        k.trim()
                                            .eq_ignore_ascii_case("content-length")
                                            .then(|| v.trim().parse::<usize>().ok())
                                            .flatten()
                                    })
                                    .unwrap_or(0);
                                expected_total = Some(hdr_end + 4 + content_len);
                            }
                            if let Some(total) = expected_total
                                && buf.len() >= total
                            {
                                break;
                            }
                        }
                        let raw_req = String::from_utf8_lossy(&buf).to_string();
                        let req_line = raw_req.lines().next().unwrap_or("");
                        if req_line.starts_with("POST /uploads.json") {
                            let idx = hits_c.fetch_add(1, Ordering::SeqCst);
                            let (new_t, new_sess) = if idx == 0 {
                                ("tok_a_upload_renewed", "sess_a_upload_renewed")
                            } else {
                                if let Ok(mut g) = seen_tx.lock()
                                    && let Some(tx) = g.take()
                                {
                                    let _ = tx.send(());
                                }
                                let rx = go_rx.lock().await.take();
                                if let Some(rx) = rx {
                                    let _ = rx.await;
                                }
                                ("tok_a_upload_stale", "sess_a_upload_stale")
                            };
                            let body = r#"{"id":99,"url":"/uploads/default/original/1X/pic.png","short_url":"upload://pic.png","original_filename":"pic.png","width":64,"height":64}"#;
                            let raw = format!(
                                "HTTP/1.1 200 OK\r\nSet-Cookie: _t={new_t}; Path=/; HttpOnly\r\nSet-Cookie: _forum_session={new_sess}; Path=/; HttpOnly\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                                body.len(),
                                body
                            );
                            let _ = stream.write_all(raw.as_bytes()).await;
                        }
                    });
                }
            });

            let client = DiscourseClient::new(&base).unwrap();
            client.apply_session(&PersistedSession {
                site_origin: base.clone(),
                username: Some("alice".to_string()),
                user_agent: DEFAULT_USER_AGENT.to_string(),
                csrf_token: Some("csrf-a-upload".to_string()),
                accept_language: None,
                cookies: vec![
                    StoredCookie {
                        name: "_t".to_string(),
                        value: "tok_a_init".to_string(),
                        domain: "127.0.0.1".to_string(),
                        path: "/".to_string(),
                        secure: false,
                        http_only: true,
                        expires_at_unix: None,
                    },
                    StoredCookie {
                        name: "_forum_session".to_string(),
                        value: "sess_a_init".to_string(),
                        domain: "127.0.0.1".to_string(),
                        path: "/".to_string(),
                        secure: false,
                        http_only: true,
                        expires_at_unix: None,
                    },
                ],
            });

            // (a) 未切号：经由 pinned_write_client_for_session 调用 upload_composer_bytes，轮换后的 _t / _forum_session 同步回主仓
            let epoch_a = client.active_session_epoch();
            let write_a_upload = client.pinned_write_client_for_session(epoch_a);
            let ver_before = client.auth_cookie_version();
            let uploaded = write_a_upload
                .upload_composer_bytes("pic.png", "image/png", b"png-bytes".to_vec())
                .await
                .expect("未切号上传应成功");
            assert_eq!(uploaded.id, Some(99));
            assert!(client.auth_cookie_version() > ver_before);
            let main_after_a = client.cookie_store().export_all();
            assert!(
                main_after_a
                    .iter()
                    .any(|c| c.name == "_t" && c.value == "tok_a_upload_renewed"),
                "未切号时上传响应轮换的 _t 必须同步回主仓: {main_after_a:?}"
            );
            assert!(
                main_after_a
                    .iter()
                    .any(|c| c.name == "_forum_session" && c.value == "sess_a_upload_renewed"),
                "未切号时上传响应轮换的 _forum_session 必须同步回主仓: {main_after_a:?}"
            );

            // (b) 上传在途切号到 bob：旧写客户端上传响应轮换的 _t 仅保留在旧隔离仓内，绝不写入新主仓
            let write_a_race = client.pinned_write_client_for_session(client.active_session_epoch());
            let write_a_race_c = write_a_race.clone();
            let race_task = tokio::spawn(async move {
                write_a_race_c
                    .upload_composer_bytes("pic2.png", "image/png", b"png-bytes-2".to_vec())
                    .await
            });

            tokio::time::timeout(Duration::from_secs(5), race_seen_rx)
                .await
                .expect("在途上传应已到达服务端")
                .unwrap();

            client.apply_session(&PersistedSession {
                site_origin: base.clone(),
                username: Some("bob".to_string()),
                user_agent: DEFAULT_USER_AGENT.to_string(),
                csrf_token: Some("csrf-b-active".to_string()),
                accept_language: None,
                cookies: vec![StoredCookie {
                    name: "_t".to_string(),
                    value: "tok_b_active".to_string(),
                    domain: "127.0.0.1".to_string(),
                    path: "/".to_string(),
                    secure: false,
                    http_only: true,
                    expires_at_unix: None,
                }],
            });

            let _ = race_go_tx.send(());
            race_task
                .await
                .unwrap()
                .expect("切号后旧上传仍应在自身隔离作用域内返回成功");

            assert!(
                write_a_race
                    .cookie_store()
                    .export_all()
                    .iter()
                    .any(|c| c.name == "_t" && c.value == "tok_a_upload_stale")
            );
            let main_after_b = client.cookie_store().export_all();
            assert!(
                main_after_b
                    .iter()
                    .any(|c| c.name == "_t" && c.value == "tok_b_active")
            );
            assert!(
                !main_after_b
                    .iter()
                    .any(|c| c.value.contains("tok_a_upload_stale")
                        || c.value.contains("sess_a_upload_stale")),
                "切号后旧上传轮换绝不得污染 bob 新会话: {main_after_b:?}"
            );

            srv.abort();
        });
    }

    #[test]
    fn mock_http_pinned_session_client_syncs_get_cookie_renewals_only_before_session_switch() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let rt = tokio::runtime::Runtime::new().unwrap();
        rt.block_on(async {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let port = listener.local_addr().unwrap().port();
            let base = format!("http://127.0.0.1:{port}");
            let other_site = "http://localhost:59997".to_string();

            let captured = Arc::new(Mutex::new(Vec::<(String, String)>::new()));
            let profile_hits = Arc::new(AtomicUsize::new(0));
            let (race_seen_tx, race_seen_rx) = tokio::sync::oneshot::channel::<()>();
            let (race_go_tx, race_go_rx) = tokio::sync::oneshot::channel::<()>();
            let race_seen_tx = Arc::new(Mutex::new(Some(race_seen_tx)));
            let race_go_rx = Arc::new(tokio::sync::Mutex::new(Some(race_go_rx)));

            let srv = tokio::spawn({
                let captured = Arc::clone(&captured);
                let profile_hits = Arc::clone(&profile_hits);
                async move {
                    loop {
                        let Ok((mut stream, _)) = listener.accept().await else {
                            break;
                        };
                        let captured = Arc::clone(&captured);
                        let profile_hits = Arc::clone(&profile_hits);
                        let seen_tx = Arc::clone(&race_seen_tx);
                        let go_rx = Arc::clone(&race_go_rx);

                        tokio::spawn(async move {
                            let mut buf = Vec::new();
                            let mut tmp = [0u8; 4096];
                            loop {
                                let n = stream.read(&mut tmp).await.unwrap_or(0);
                                if n == 0 {
                                    break;
                                }
                                buf.extend_from_slice(&tmp[..n]);
                                if buf.windows(4).any(|w| w == b"\r\n\r\n") {
                                    break;
                                }
                            }
                            let raw_req = String::from_utf8_lossy(&buf).to_string();
                            let req_line = raw_req.lines().next().unwrap_or("").to_string();
                            captured
                                .lock()
                                .unwrap()
                                .push((req_line.clone(), raw_req.to_ascii_lowercase()));

                            if req_line.starts_with("GET /chat/api/me/channels") {
                                let body = r#"{"public_channels":[],"direct_message_channels":[]}"#;
                                let raw = format!(
                                    "HTTP/1.1 200 OK\r\nSet-Cookie: _t=tok_a_chat_get; Path=/; HttpOnly\r\nSet-Cookie: _forum_session=sess_a_chat_get; Path=/; HttpOnly\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                                    body.len(),
                                    body
                                );
                                let _ = stream.write_all(raw.as_bytes()).await;
                            } else if req_line.starts_with("GET /u/alice.json") {
                                let idx = profile_hits.fetch_add(1, Ordering::SeqCst);
                                let (t_val, s_val) = if idx == 0 {
                                    ("tok_a_profile_get", "sess_a_profile_get")
                                } else {
                                    if let Ok(mut g) = seen_tx.lock()
                                        && let Some(tx) = g.take()
                                    {
                                        let _ = tx.send(());
                                    }
                                    if let Some(rx) = go_rx.lock().await.take() {
                                        let _ = rx.await;
                                    }
                                    ("tok_a_stale_get", "sess_a_stale_get")
                                };
                                let body = r#"{"user":{"id":1,"username":"alice"}}"#;
                                let raw = format!(
                                    "HTTP/1.1 200 OK\r\nSet-Cookie: _t={t_val}; Path=/; HttpOnly\r\nSet-Cookie: _forum_session={s_val}; Path=/; HttpOnly\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                                    body.len(),
                                    body
                                );
                                let _ = stream.write_all(raw.as_bytes()).await;
                            } else if req_line.starts_with("GET / ") {
                                let html = r#"<html><head><meta name="csrf-token" content="csrf-a-html-get"></head><body><div data-preloaded="{&quot;siteSettings&quot;:&quot;{\&quot;min_post_length\&quot;:10}&quot;}"></div></body></html>"#;
                                let raw = format!(
                                    "HTTP/1.1 200 OK\r\nSet-Cookie: _t=tok_a_html_get; Path=/; HttpOnly\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                                    html.len(),
                                    html
                                );
                                let _ = stream.write_all(raw.as_bytes()).await;
                            } else {
                                let _ = stream
                                    .write_all(
                                        b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{}",
                                    )
                                    .await;
                            }
                        });
                    }
                }
            });

            let client = DiscourseClient::new(&base).unwrap();
            client.apply_session(&PersistedSession {
                site_origin: base.clone(),
                username: Some("alice".to_string()),
                user_agent: DEFAULT_USER_AGENT.to_string(),
                csrf_token: Some("csrf-a-init".to_string()),
                accept_language: None,
                cookies: vec![
                    StoredCookie {
                        name: "_t".to_string(),
                        value: "tok_a_init".to_string(),
                        domain: "127.0.0.1".to_string(),
                        path: "/".to_string(),
                        secure: false,
                        http_only: true,
                        expires_at_unix: None,
                    },
                    StoredCookie {
                        name: "_forum_session".to_string(),
                        value: "sess_a_init".to_string(),
                        domain: "127.0.0.1".to_string(),
                        path: "/".to_string(),
                        secure: false,
                        http_only: true,
                        expires_at_unix: None,
                    },
                ],
            });

            let epoch_a = client.active_session_epoch();
            let pinned_get = client.pinned_session_client_for_session(epoch_a);

            // (a) 未切号：JSON GET (Chat)、普通 GET (资料)、HTML 预加载 GET 收到的 _t / _forum_session / CSRF 全部回写主仓
            let core_ver_0 = client.core_auth_cookie_version();
            let _ = pinned_get.fetch_my_chat_channels().await.unwrap();
            assert!(client.core_auth_cookie_version() > core_ver_0);
            assert!(
                client
                    .cookie_store()
                    .export_all()
                    .iter()
                    .any(|c| c.name == "_t" && c.value == "tok_a_chat_get")
            );
            assert!(
                client
                    .cookie_store()
                    .export_all()
                    .iter()
                    .any(|c| c.name == "_forum_session" && c.value == "sess_a_chat_get")
            );

            let core_ver_1 = client.core_auth_cookie_version();
            let profile = pinned_get.fetch_user_profile("alice").await.unwrap();
            assert_eq!(profile.username, "alice");
            assert!(client.core_auth_cookie_version() > core_ver_1);
            assert!(
                client
                    .cookie_store()
                    .export_all()
                    .iter()
                    .any(|c| c.name == "_t" && c.value == "tok_a_profile_get")
            );

            let core_ver_2 = client.core_auth_cookie_version();
            let _ = pinned_get.fetch_preloaded_site_config().await.unwrap();
            assert!(client.core_auth_cookie_version() > core_ver_2);
            assert!(
                client
                    .cookie_store()
                    .export_all()
                    .iter()
                    .any(|c| c.name == "_t" && c.value == "tok_a_html_get")
            );
            assert_eq!(
                client.export_session(&None).csrf_token.as_deref(),
                Some("csrf-a-html-get")
            );

            // (b) 冻结 GET 在途期间同站切号至 bob：旧请求续期仅留存自身隔离仓，绝不污染 bob 主仓
            let pinned_race = client.pinned_session_client_for_session(client.active_session_epoch());
            let pinned_race_c = pinned_race.clone();
            let race_task = tokio::spawn(async move { pinned_race_c.fetch_user_profile("alice").await });

            tokio::time::timeout(Duration::from_secs(5), race_seen_rx)
                .await
                .expect("在途冻结 GET 应已到达服务端")
                .unwrap();

            client.apply_session(&PersistedSession {
                site_origin: base.clone(),
                username: Some("bob".to_string()),
                user_agent: DEFAULT_USER_AGENT.to_string(),
                csrf_token: Some("csrf-b-active".to_string()),
                accept_language: None,
                cookies: vec![
                    StoredCookie {
                        name: "_t".to_string(),
                        value: "tok_b_active".to_string(),
                        domain: "127.0.0.1".to_string(),
                        path: "/".to_string(),
                        secure: false,
                        http_only: true,
                        expires_at_unix: None,
                    },
                    StoredCookie {
                        name: "_forum_session".to_string(),
                        value: "sess_b_active".to_string(),
                        domain: "127.0.0.1".to_string(),
                        path: "/".to_string(),
                        secure: false,
                        http_only: true,
                        expires_at_unix: None,
                    },
                ],
            });

            let _ = race_go_tx.send(());
            let race_prof = race_task.await.unwrap().unwrap();
            assert_eq!(race_prof.username, "alice");
            assert!(
                pinned_race
                    .cookie_store()
                    .export_all()
                    .iter()
                    .any(|c| c.name == "_t" && c.value == "tok_a_stale_get")
            );

            let main_after_bob = client.cookie_store().export_all();
            assert!(
                main_after_bob
                    .iter()
                    .any(|c| c.name == "_t" && c.value == "tok_b_active")
            );
            assert!(
                main_after_bob
                    .iter()
                    .any(|c| c.name == "_forum_session" && c.value == "sess_b_active")
            );
            assert!(
                !main_after_bob
                    .iter()
                    .any(|c| c.value.contains("tok_a_stale_get")
                        || c.value.contains("sess_a_stale_get"))
            );

            let reqs_alice = captured.lock().unwrap().clone();
            assert!(
                reqs_alice.iter().all(|(_, hdr)| !hdr.contains("tok_b_active")),
                "alice 冻结读请求绝不可混发 bob 的 tok_b_active: {reqs_alice:?}"
            );

            // (c) 跨站切站后，旧代次冻结读客户端同样禁止回写新站
            let stale_site_client = client.pinned_session_client_for_session(client.active_session_epoch());
            client.switch_site_origin(&other_site);
            let _ = stale_site_client.fetch_my_chat_channels().await.unwrap();
            assert!(client.cookie_store().export_all().is_empty());

            srv.abort();
        });
    }

    #[test]
    fn mock_http_core_auth_cookie_version_ignores_cf_and_non_auth_cookie_rotations() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let rt = tokio::runtime::Runtime::new().unwrap();
        rt.block_on(async {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let port = listener.local_addr().unwrap().port();
            let base = format!("http://127.0.0.1:{port}");
            let step = Arc::new(AtomicUsize::new(0));

            let srv = tokio::spawn({
                let step = Arc::clone(&step);
                async move {
                    loop {
                        let Ok((mut stream, _)) = listener.accept().await else {
                            break;
                        };
                        let step = Arc::clone(&step);
                        tokio::spawn(async move {
                            let mut buf = [0u8; 4096];
                            let _ = stream.read(&mut buf).await;
                            let idx = step.fetch_add(1, Ordering::SeqCst);
                            let body = r#"{"user":{"id":1,"username":"alice"}}"#;
                            let set_cookie_headers = match idx {
                                // 0: 仅轮换 CF 与统计 Cookie
                                0 => "Set-Cookie: __cf_bm=bm_rot_1; Path=/\r\nSet-Cookie: cf_clearance=cf_rot_1; Path=/\r\nSet-Cookie: _ga=GA1.1.999; Path=/\r\n",
                                // 1: 同值续期 _t Max-Age
                                1 => "Set-Cookie: _t=tok_init; Path=/; Max-Age=7200; HttpOnly\r\n",
                                // 2: 真正轮换 _t 新值
                                _ => "Set-Cookie: _t=tok_rotated_real; Path=/; Max-Age=7200; HttpOnly\r\n",
                            };
                            let raw = format!(
                                "HTTP/1.1 200 OK\r\n{set_cookie_headers}Content-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                                body.len(),
                                body
                            );
                            let _ = stream.write_all(raw.as_bytes()).await;
                        });
                    }
                }
            });

            let client = DiscourseClient::new(&base).unwrap();
            client.apply_session(&PersistedSession {
                site_origin: base.clone(),
                username: Some("alice".to_string()),
                user_agent: DEFAULT_USER_AGENT.to_string(),
                csrf_token: Some("csrf-init".to_string()),
                accept_language: None,
                cookies: vec![StoredCookie {
                    name: "_t".to_string(),
                    value: "tok_init".to_string(),
                    domain: "127.0.0.1".to_string(),
                    path: "/".to_string(),
                    secure: false,
                    http_only: true,
                    expires_at_unix: Some(1_000_000_000),
                }],
            });

            let pinned = client.pinned_session_client_for_current_session();
            let auth_0 = client.auth_cookie_version();
            let core_0 = client.core_auth_cookie_version();

            // 第 1 次：CF + 统计 Cookie 轮换 -> auth_cookie_version 递增，core_auth_cookie_version 保持不变
            let _ = pinned.fetch_user_profile("alice").await.unwrap();
            assert!(client.auth_cookie_version() > auth_0);
            assert_eq!(client.core_auth_cookie_version(), core_0);

            // 第 2 次：同值 _t 仅延寿 -> auth_cookie_version 递增，core_auth_cookie_version 仍保持不变
            let auth_1 = client.auth_cookie_version();
            let _ = pinned.fetch_user_profile("alice").await.unwrap();
            assert!(client.auth_cookie_version() > auth_1);
            assert_eq!(client.core_auth_cookie_version(), core_0);

            // 第 3 次：_t 实际换值 -> core_auth_cookie_version 递增
            let _ = pinned.fetch_user_profile("alice").await.unwrap();
            assert_eq!(client.core_auth_cookie_version(), core_0 + 1);

            srv.abort();
        });
    }
}
