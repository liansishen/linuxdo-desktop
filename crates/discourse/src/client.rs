//! 真实 Discourse REST API HTTP 客户端实现。

use std::{
    sync::{Arc, RwLock},
    time::Duration,
};

use linuxdo_core::credentials::PersistedSession;
use reqwest::{
    Client, Method,
    header::{
        ACCEPT, ACCEPT_LANGUAGE, HeaderMap, HeaderValue, ORIGIN, REFERER, USER_AGENT,
    },
};
use serde::Deserialize;
use tracing::{debug, error, warn};
use url::Url;

use crate::{
    api_models::{
        BookmarkEntry, ChatMessagesPage, CreatePostOutcome, CurrentUser, GlobalSearchResult,
        MessageBusEvent, MyChatChannels, NotificationListData, ReactionToggleResult, SiteInfo,
        TopicAiSummary, TopicDetailData, TopicFeedFilter, TopicListPage, TopicPost, UserProfile,
        UserSummaryStats, parse_chat_messages_json, parse_create_post_response,
        parse_current_session_json, parse_global_search_json, parse_message_bus_events,
        parse_my_chat_channels_json, parse_notifications_json, parse_post_replies_json,
        parse_post_stream_json, parse_reaction_toggle_json, parse_single_post_json,
        parse_site_info_json, parse_topic_ai_summary_value, parse_topic_detail_json,
        parse_topic_list_json, parse_user_bookmarks_json, parse_user_profile_json,
        parse_user_summary_json,
    },
    cf::is_cf_challenge,
    cookie_store::SharedCookieStore,
    error::DiscourseError,
    scheduler::{RateLimitConfig, RequestPriority, RequestScheduler},
};

const DEFAULT_USER_AGENT: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36 Edg/131.0.0.0";
const DEFAULT_ACCEPT_LANGUAGE: &str = "zh-CN,zh;q=0.9,en;q=0.8";

struct ClientInner {
    base_url: String,
    http: RwLock<Client>,
    http_no_redirect: RwLock<Client>,
    http_long_poll: RwLock<Client>,
    cookie_store: Arc<SharedCookieStore>,
    user_agent: RwLock<String>,
    csrf_token: RwLock<Option<String>>,
    scheduler: Arc<RequestScheduler>,
}

enum RequestPayload {
    Form(Vec<(String, String)>),
    #[allow(dead_code)]
    Json(serde_json::Value),
}

/// 线程安全、可廉价 Clone 的 Discourse API 客户端。
#[derive(Clone)]
pub struct DiscourseClient {
    inner: Arc<ClientInner>,
}

#[derive(Debug, Deserialize)]
struct CsrfResponse {
    #[serde(default)]
    csrf: String,
}

fn build_single_client(
    cookie_store: Arc<SharedCookieStore>,
    timeout_secs: u64,
    disable_redirect: bool,
    proxy_url: Option<&str>,
) -> Result<Client, DiscourseError> {
    let mut builder = Client::builder()
        .cookie_provider(cookie_store)
        .timeout(Duration::from_secs(timeout_secs))
        .connect_timeout(Duration::from_secs(10));
    if disable_redirect {
        builder = builder.redirect(reqwest::redirect::Policy::none());
    }
    if let Some(raw) = proxy_url {
        let trimmed = raw.trim();
        if !trimmed.is_empty() {
            let proxy = reqwest::Proxy::all(trimmed)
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
) -> Result<(Client, Client, Client), DiscourseError> {
    let http = build_single_client(cookie_store.clone(), 20, false, proxy_url)?;
    let http_no_redirect = build_single_client(cookie_store.clone(), 20, true, proxy_url)?;
    let http_long_poll = build_single_client(cookie_store.clone(), 45, false, proxy_url)?;
    Ok((http, http_no_redirect, http_long_poll))
}

impl DiscourseClient {
    /// 创建针对指定站点根 URL（如 `https://linux.do`）的客户端实例。
    pub fn new(base_url: impl Into<String>) -> anyhow::Result<Self> {
        let base_url = base_url.into().trim_end_matches('/').to_string();
        let cookie_store = Arc::new(SharedCookieStore::new());
        let (http, http_no_redirect, http_long_poll) =
            build_http_clients(&cookie_store, None).map_err(|e| anyhow::anyhow!("{e}"))?;

        Ok(Self {
            inner: Arc::new(ClientInner {
                base_url,
                http: RwLock::new(http),
                http_no_redirect: RwLock::new(http_no_redirect),
                http_long_poll: RwLock::new(http_long_poll),
                cookie_store,
                user_agent: RwLock::new(DEFAULT_USER_AGENT.to_string()),
                csrf_token: RwLock::new(None),
                scheduler: RequestScheduler::new(RateLimitConfig::default()),
            }),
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

    /// 查询当前是否处于过盾校验或 429 后台限流退避期。
    pub fn is_cf_or_rate_limited(&self) -> bool {
        self.inner.scheduler.is_cf_or_rate_limited()
    }

    /// 返回当前 Cloudflare 429 速率质询剩余冷却时长。
    pub fn cf_rate_challenge_remaining(&self) -> Duration {
        self.inner.scheduler.cf_rate_challenge_remaining()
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

    /// 运行时热更新网络代理（支持 HTTP/HTTPS/SOCKS5；传 `None` 或空串恢复直连与系统代理）。
    pub fn set_proxy(&self, proxy_url: Option<&str>) -> Result<(), DiscourseError> {
        let normalized = proxy_url.map(str::trim).filter(|s| !s.is_empty());
        let (http, http_no_redirect, http_long_poll) =
            build_http_clients(&self.inner.cookie_store, normalized)?;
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
        Ok(())
    }

    pub fn base_url(&self) -> &str {
        &self.inner.base_url
    }

    pub fn has_auth_token(&self) -> bool {
        self.inner.cookie_store.has_auth_token()
    }

    pub fn has_cf_clearance(&self) -> bool {
        self.inner.cookie_store.has_cf_clearance()
    }

    /// 将持久化会话恢复到当前客户端（覆盖 Cookie、User-Agent 与 CSRF）。
    pub fn apply_session(&self, session: &PersistedSession) {
        self.inner
            .cookie_store
            .replace_all(session.cookies.clone());
        if !session.user_agent.trim().is_empty()
            && let Ok(mut ua) = self.inner.user_agent.write()
        {
            *ua = session.user_agent.clone();
        }
        if let Ok(mut csrf) = self.inner.csrf_token.write() {
            *csrf = session.csrf_token.clone();
        }
    }

    /// 导出用于持久化的紧凑会话快照。
    pub fn export_session(&self, current_user: &Option<CurrentUser>) -> PersistedSession {
        let user_agent = self
            .inner
            .user_agent
            .read()
            .map(|ua| ua.clone())
            .unwrap_or_else(|_| DEFAULT_USER_AGENT.to_string());
        let csrf_token = self
            .inner
            .csrf_token
            .read()
            .ok()
            .and_then(|c| c.clone());
        PersistedSession {
            site_origin: self.inner.base_url.clone(),
            username: current_user.as_ref().map(|u| u.username.clone()),
            user_agent,
            csrf_token,
            cookies: self.inner.cookie_store.export_essential(),
        }
    }

    /// 清空本地内存登录态与 CSRF。
    pub fn clear_session(&self) {
        self.inner.cookie_store.clear();
        if let Ok(mut csrf) = self.inner.csrf_token.write() {
            *csrf = None;
        }
    }

    /// 获取当前登录用户（未登录返回 `Ok(None)`）。
    pub async fn fetch_current_user(&self) -> Result<Option<CurrentUser>, DiscourseError> {
        let url = format!("{}/session/current.json", self.inner.base_url);
        let (status, text) = self
            .send_text_allow_statuses(Method::GET, &url, None, None, &[404])
            .await?;
        if status == 404 {
            return Ok(None);
        }
        parse_current_session_json(&text).map_err(|e| DiscourseError::Parse(e.to_string()))
    }

    /// 刷新并缓存 Discourse CSRF Token（跳过调度队列防止写前死锁）。
    pub async fn refresh_csrf_token(&self) -> Result<String, DiscourseError> {
        let url = format!("{}/session/csrf", self.inner.base_url);
        let (_status, text) = self
            .send_text_with_priority(Method::GET, &url, None, None, &[], None)
            .await?;
        let parsed: CsrfResponse =
            serde_json::from_str(&text).map_err(|e| DiscourseError::Parse(e.to_string()))?;
        if parsed.csrf.trim().is_empty() {
            return Err(DiscourseError::Parse("服务端返回的 CSRF token 为空".to_string()));
        }
        if let Ok(mut guard) = self.inner.csrf_token.write() {
            *guard = Some(parsed.csrf.clone());
        }
        Ok(parsed.csrf)
    }

    /// 使用系统浏览器 OAuth 返回的一次性登录口令兑换真实会话 `_t` Cookie。
    pub async fn redeem_otp(&self, otp: &str) -> Result<(), DiscourseError> {
        let trimmed = otp.trim();
        if trimmed.is_empty() || !trimmed.chars().all(|c| c.is_ascii_hexdigit()) {
            return Err(DiscourseError::Parse("一次性登录口令格式无效".to_string()));
        }

        let csrf = self.refresh_csrf_token().await?;
        let url = format!("{}/session/otp/{trimmed}", self.inner.base_url);
        let ua = self
            .inner
            .user_agent
            .read()
            .map(|s| s.clone())
            .unwrap_or_else(|_| DEFAULT_USER_AGENT.to_string());

        let http_no_redirect = self.http_no_redirect();
        let mut builder = http_no_redirect
            .post(&url)
            .header(USER_AGENT, ua)
            .header(ACCEPT, "application/json, text/javascript, */*; q=0.01")
            .header(ACCEPT_LANGUAGE, DEFAULT_ACCEPT_LANGUAGE)
            .header("X-Requested-With", "XMLHttpRequest")
            .header("X-CSRF-Token", csrf);

        if let Ok(ref_val) = HeaderValue::from_str(&format!("{}/", self.inner.base_url)) {
            builder = builder.header(REFERER, ref_val);
        }
        if let Ok(origin_val) = HeaderValue::from_str(&self.inner.base_url) {
            builder = builder.header(ORIGIN, origin_val);
        }

        let resp = builder
            .send()
            .await
            .map_err(|e| DiscourseError::Network(e.to_string()))?;

        let status = resp.status().as_u16();
        let (cf_mitigated, content_type, retry_after) = extract_response_meta(&resp);
        let text = resp
            .text()
            .await
            .map_err(|e| DiscourseError::Network(e.to_string()))?;

        let safe_url = sanitize_url_for_log(&url);
        if let Some(err) = self.classify_cf_challenge_error(
            &Method::POST,
            &safe_url,
            &url,
            status,
            cf_mitigated.as_deref(),
            content_type.as_deref(),
            retry_after,
            &text,
        ) {
            return Err(err);
        }

        if ((200..400).contains(&status)) && self.has_auth_token() {
            debug!(status, "OTP 兑换真实会话成功");
            return Ok(());
        }

        if status == 429 {
            self.inner.scheduler.report_rate_limited(retry_after);
            return Err(DiscourseError::RateLimited {
                retry_after_secs: retry_after,
            });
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
        let url = format!("{}/user-api-key/revoke", self.inner.base_url);
        let _ = self
            .send_text_allow_statuses(Method::POST, &url, Some(extra), None, &[])
            .await?;
        Ok(())
    }

    /// 拉取站点分类与热门标签配置（`/site.json`）。
    pub async fn fetch_site_info(&self) -> Result<SiteInfo, DiscourseError> {
        let url = format!("{}/site.json", self.inner.base_url);
        let (_status, text) = self
            .send_text_allow_statuses(Method::GET, &url, None, None, &[])
            .await?;
        parse_site_info_json(&text, &self.inner.base_url).map_err(|e| {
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
        let seg = filter.as_path_segment();
        let path = match category {
            Some((cat_id, cat_slug, Some(parent_slug))) => {
                format!("/c/{parent_slug}/{cat_slug}/{cat_id}/l/{seg}.json")
            }
            Some((cat_id, cat_slug, None)) => {
                format!("/c/{cat_slug}/{cat_id}/l/{seg}.json")
            }
            None => {
                if let Some(tag_name) = tag.filter(|t| !t.trim().is_empty()) {
                    let mut encoded = Url::parse(&format!("{}/tag/", self.inner.base_url))
                        .map_err(|e| DiscourseError::Parse(e.to_string()))?;
                    encoded
                        .path_segments_mut()
                        .map_err(|_| DiscourseError::Parse("构造标签路径失败".to_string()))?
                        .push(tag_name)
                        .push("l")
                        .push(&format!("{seg}.json"));
                    let mut query_pairs = Vec::new();
                    if page > 0 {
                        query_pairs.push(("page", page.to_string()));
                    }
                    let full = if query_pairs.is_empty() {
                        encoded.to_string()
                    } else {
                        for (k, v) in &query_pairs {
                            encoded.query_pairs_mut().append_pair(k, v);
                        }
                        encoded.to_string()
                    };
                    let (_status, text) = self
                        .send_text_allow_statuses(Method::GET, &full, None, None, &[])
                        .await?;
                    return parse_topic_list_json(&text, &self.inner.base_url, page)
                        .map_err(|e| DiscourseError::Parse(e.to_string()));
                }
                format!("/{seg}.json")
            }
        };

        let mut url = Url::parse(&format!("{}{}", self.inner.base_url, path))
            .map_err(|e| DiscourseError::Parse(e.to_string()))?;
        {
            let mut pairs = url.query_pairs_mut();
            if let Some(tag_name) = tag.filter(|t| !t.trim().is_empty()) {
                pairs.append_pair("tags[]", tag_name);
            }
            if page > 0 {
                pairs.append_pair("page", &page.to_string());
            }
        }

        let (_status, text) = self
            .send_text_allow_statuses(Method::GET, url.as_str(), None, None, &[])
            .await?;
        parse_topic_list_json(&text, &self.inner.base_url, page).map_err(|e| {
            let preview: String = text.chars().take(120).collect();
            warn!(url = %sanitize_url_for_log(url.as_str()), page, body_preview = %preview, "解析话题列表 JSON 失败: {e}");
            DiscourseError::Parse(e.to_string())
        })
    }

    /// 拉取指定话题详情（可选指定目标楼层号）。
    pub async fn fetch_topic_detail(
        &self,
        topic_id: u64,
        post_number: Option<u32>,
    ) -> Result<TopicDetailData, DiscourseError> {
        let mut url = match post_number {
            Some(no) => format!("{}/t/{topic_id}/{no}.json", self.inner.base_url),
            None => format!("{}/t/{topic_id}.json", self.inner.base_url),
        };
        url.push_str("?track_visit=true");

        let mut extra = HeaderMap::new();
        extra.insert("Discourse-Track-View", HeaderValue::from_static("1"));
        if let Ok(val) = HeaderValue::from_str(&topic_id.to_string()) {
            extra.insert("Discourse-Track-View-Topic-Id", val);
        }

        let (_status, text) = self
            .send_text_allow_statuses(Method::GET, &url, Some(extra), None, &[])
            .await?;
        parse_topic_detail_json(&text, &self.inner.base_url).map_err(|e| {
            let preview: String = text.chars().take(120).collect();
            warn!(topic_id, body_preview = %preview, "解析话题详情 JSON 失败: {e}");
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
        let mut url = Url::parse(&format!("{}/t/{topic_id}/posts.json", self.inner.base_url))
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
        parse_post_stream_json(&text, &self.inner.base_url).map_err(|e| {
            let preview: String = text.chars().take(120).collect();
            warn!(topic_id, body_preview = %preview, "解析楼层流 JSON 失败: {e}");
            DiscourseError::Parse(e.to_string())
        })
    }

    /// 上报帖子阅读进度与停留时长（未登录时静默跳过）。
    pub async fn report_timings(
        &self,
        topic_id: u64,
        topic_time_ms: u64,
        post_timings: &[(u32, u64)],
    ) -> Result<(), DiscourseError> {
        if !self.has_auth_token() || post_timings.is_empty() {
            return Ok(());
        }
        self.ensure_csrf_for_write().await?;

        let mut form: Vec<(String, String)> = Vec::with_capacity(post_timings.len() + 2);
        form.push(("topic_id".to_string(), topic_id.to_string()));
        form.push(("topic_time".to_string(), topic_time_ms.max(1000).to_string()));
        for &(post_number, ms) in post_timings {
            form.push((format!("timings[{post_number}]"), ms.max(500).to_string()));
        }

        let mut extra = HeaderMap::new();
        extra.insert("X-SILENCE-LOGGER", HeaderValue::from_static("true"));
        extra.insert("Discourse-Background", HeaderValue::from_static("true"));

        let url = format!("{}/topics/timings", self.inner.base_url);
        let _ = self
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

    /// 创建回复（可选指定回复目标楼层与草稿键值）。
    pub async fn create_reply(
        &self,
        topic_id: u64,
        raw: &str,
        reply_to_post_number: Option<u32>,
        draft_key: Option<&str>,
    ) -> Result<CreatePostOutcome, DiscourseError> {
        self.ensure_csrf_for_write().await?;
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
        let url = format!("{}/posts.json", self.inner.base_url);
        let (_status, text) = self
            .send_text_allow_statuses(Method::POST, &url, None, Some(form), &[])
            .await?;
        parse_create_post_response(&text, &self.inner.base_url).map_err(DiscourseError::Parse)
    }

    /// 发布新话题。
    pub async fn create_topic(
        &self,
        title: &str,
        raw: &str,
        category_id: u32,
        tags: &[String],
        draft_key: Option<&str>,
    ) -> Result<CreatePostOutcome, DiscourseError> {
        self.ensure_csrf_for_write().await?;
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
        let url = format!("{}/posts.json", self.inner.base_url);
        let (_status, text) = self
            .send_text_allow_statuses(Method::POST, &url, None, Some(form), &[])
            .await?;
        parse_create_post_response(&text, &self.inner.base_url).map_err(DiscourseError::Parse)
    }

    /// 拉取单个帖子完整数据（包含 `raw` 源码与最新互动态）。
    pub async fn fetch_post(&self, post_id: u64) -> Result<TopicPost, DiscourseError> {
        let url = format!("{}/posts/{post_id}.json", self.inner.base_url);
        let (_status, text) = self
            .send_text_allow_statuses(Method::GET, &url, None, None, &[])
            .await?;
        parse_single_post_json(&text, &self.inner.base_url)
            .map_err(|e| DiscourseError::Parse(e.to_string()))
    }

    /// 按需拉取直接回复指定楼层的子回复列表（`/posts/{post_id}/replies.json`）。
    pub async fn fetch_post_replies(&self, post_id: u64) -> Result<Vec<TopicPost>, DiscourseError> {
        let url = format!("{}/posts/{post_id}/replies.json", self.inner.base_url);
        let (_status, text) = self
            .send_text_allow_statuses(Method::GET, &url, None, None, &[])
            .await?;
        parse_post_replies_json(&text, &self.inner.base_url)
            .map_err(|e| DiscourseError::Parse(e.to_string()))
    }

    /// 获取帖子原始 Markdown 文本（用于二次编辑）。
    pub async fn fetch_post_raw(&self, post_id: u64) -> Result<String, DiscourseError> {
        let post = self.fetch_post(post_id).await?;
        post.raw
            .ok_or_else(|| DiscourseError::Parse("服务端未返回该楼层的 raw 源码".to_string()))
    }

    /// 编辑并更新已有帖子。
    pub async fn update_post(
        &self,
        post_id: u64,
        raw: &str,
        edit_reason: Option<&str>,
    ) -> Result<TopicPost, DiscourseError> {
        self.ensure_csrf_for_write().await?;
        let mut form = vec![("post[raw]".to_string(), raw.to_string())];
        if let Some(reason) = edit_reason.map(str::trim).filter(|s| !s.is_empty()) {
            form.push(("post[edit_reason]".to_string(), reason.to_string()));
        }
        let url = format!("{}/posts/{post_id}.json", self.inner.base_url);
        let (_status, text) = self
            .send_text_allow_statuses(Method::PUT, &url, None, Some(form), &[])
            .await?;
        parse_single_post_json(&text, &self.inner.base_url)
            .map_err(|e| DiscourseError::Parse(e.to_string()))
    }

    /// 点赞楼层（`post_action_type_id = 2`）。
    pub async fn like_post(&self, post_id: u64) -> Result<(), DiscourseError> {
        self.ensure_csrf_for_write().await?;
        let url = format!("{}/post_actions", self.inner.base_url);
        let form = vec![
            ("id".to_string(), post_id.to_string()),
            ("post_action_type_id".to_string(), "2".to_string()),
        ];
        let _ = self
            .send_text_allow_statuses(Method::POST, &url, None, Some(form), &[])
            .await?;
        Ok(())
    }

    /// 取消楼层点赞。
    pub async fn unlike_post(&self, post_id: u64) -> Result<(), DiscourseError> {
        self.ensure_csrf_for_write().await?;
        let url = format!(
            "{}/post_actions/{post_id}?post_action_type_id=2",
            self.inner.base_url
        );
        let _ = self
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
        self.ensure_csrf_for_write().await?;
        let url = format!("{}/post_actions.json", self.inner.base_url);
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
        let _ = self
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
        self.ensure_csrf_for_write().await?;
        let mut url = Url::parse(&format!(
            "{}/discourse-reactions/posts/{post_id}/custom-reactions",
            self.inner.base_url
        ))
        .map_err(|e| DiscourseError::Parse(e.to_string()))?;
        url.path_segments_mut()
            .map_err(|_| DiscourseError::Parse("构造表情回应路径失败".to_string()))?
            .push(reaction.trim())
            .push("toggle.json");
        let (_status, text) = self
            .send_text_allow_statuses(Method::PUT, url.as_str(), None, None, &[])
            .await?;
        parse_reaction_toggle_json(&text).map_err(|e| DiscourseError::Parse(e.to_string()))
    }

    /// 添加书签（`Topic` 或 `Post`），返回服务端分配的 `bookmark_id`。
    pub async fn bookmark_target(
        &self,
        bookmarkable_type: &str,
        bookmarkable_id: u64,
        name: Option<&str>,
    ) -> Result<u64, DiscourseError> {
        self.ensure_csrf_for_write().await?;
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
        let url = format!("{}/bookmarks.json", self.inner.base_url);
        let (_status, text) = self
            .send_text_allow_statuses(Method::POST, &url, None, Some(form), &[])
            .await?;
        let val: serde_json::Value =
            serde_json::from_str(&text).map_err(|e| DiscourseError::Parse(e.to_string()))?;
        val.get("id")
            .and_then(|v| v.as_u64())
            .ok_or_else(|| DiscourseError::Parse("书签响应缺少 id 字段".to_string()))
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
        self.ensure_csrf_for_write().await?;
        let url = format!("{}/bookmarks/{bookmark_id}.json", self.inner.base_url);
        let _ = self
            .send_text_allow_statuses(Method::DELETE, &url, None, None, &[404])
            .await?;
        Ok(())
    }

    /// 设置话题通知订阅级别（`0=免打扰 / 1=常规 / 2=追踪 / 3=关注`）。
    pub async fn set_topic_notification_level(
        &self,
        topic_id: u64,
        level: u8,
    ) -> Result<(), DiscourseError> {
        self.ensure_csrf_for_write().await?;
        let url = format!("{}/t/{topic_id}/notifications", self.inner.base_url);
        let form = vec![("notification_level".to_string(), level.min(3).to_string())];
        let _ = self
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
        let mut url = Url::parse(&format!("{}/search.json", self.inner.base_url))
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
        parse_global_search_json(&text, &self.inner.base_url)
            .map_err(|e| DiscourseError::Parse(e.to_string()))
    }

    /// 拉取当前登录用户的通知列表（`unread_only` 对应 `filter=unread`）。
    pub async fn fetch_notifications(
        &self,
        unread_only: bool,
        offset: u32,
    ) -> Result<NotificationListData, DiscourseError> {
        let mut url = Url::parse(&format!("{}/notifications.json", self.inner.base_url))
            .map_err(|e| DiscourseError::Parse(e.to_string()))?;
        {
            let mut pairs = url.query_pairs_mut();
            pairs.append_pair("limit", "40");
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
        parse_notifications_json(&text, &self.inner.base_url)
            .map_err(|e| DiscourseError::Parse(e.to_string()))
    }

    /// 标记单条通知为已读（若 `id == None` 则标记全部为已读）。
    pub async fn mark_notifications_read(&self, id: Option<u64>) -> Result<(), DiscourseError> {
        self.ensure_csrf_for_write().await?;
        let url = format!("{}/notifications/mark-read", self.inner.base_url);
        let form = id.map(|nid| vec![("id".to_string(), nid.to_string())]);
        let _ = self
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
        self.ensure_csrf_for_write().await?;
        let mut form = vec![
            ("draft_key".to_string(), draft_key.to_string()),
            ("data".to_string(), data_json.to_string()),
            ("sequence".to_string(), sequence.to_string()),
        ];
        if force_save {
            form.push(("force_save".to_string(), "true".to_string()));
        }
        let url = format!("{}/drafts.json", self.inner.base_url);
        let (status, text) = self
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
        self.ensure_csrf_for_write().await?;
        let mut url = Url::parse(&format!("{}/drafts", self.inner.base_url))
            .map_err(|e| DiscourseError::Parse(e.to_string()))?;
        url.path_segments_mut()
            .map_err(|_| DiscourseError::Parse("构造草稿路径失败".to_string()))?
            .push(&format!("{draft_key}.json"));
        url.query_pairs_mut()
            .append_pair("sequence", &sequence.to_string());
        let _ = self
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
        if channels.is_empty() {
            return Ok(Vec::new());
        }
        let url = format!("{}/message-bus/{client_id}/poll", self.inner.base_url);
        let mut form: Vec<(String, String)> = Vec::with_capacity(channels.len() + 1);
        for (channel, last_id) in channels {
            form.push((channel.clone(), last_id.to_string()));
        }
        form.push(("__seq".to_string(), seq.to_string()));

        let mut extra = HeaderMap::new();
        extra.insert("X-SILENCE-LOGGER", HeaderValue::from_static("true"));
        extra.insert("Dont-Chunk", HeaderValue::from_static("true"));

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
            )
            .await?;
        parse_message_bus_events(&text).map_err(|e| DiscourseError::Parse(e.to_string()))
    }

    /// 获取用户公开档案卡片（`/u/{username}.json`）。
    pub async fn fetch_user_profile(&self, username: &str) -> Result<UserProfile, DiscourseError> {
        let mut url = Url::parse(&format!("{}/u", self.inner.base_url))
            .map_err(|e| DiscourseError::Parse(e.to_string()))?;
        url.path_segments_mut()
            .map_err(|_| DiscourseError::Parse("构造用户主页路径失败".to_string()))?
            .push(&format!("{}.json", username.trim()));
        let (_status, text) = self
            .send_text_allow_statuses(Method::GET, url.as_str(), None, None, &[])
            .await?;
        parse_user_profile_json(&text, &self.inner.base_url)
            .map_err(|e| DiscourseError::Parse(e.to_string()))
    }

    /// 获取用户活跃统计摘要（`/u/{username}/summary.json`）。
    pub async fn fetch_user_summary(
        &self,
        username: &str,
    ) -> Result<UserSummaryStats, DiscourseError> {
        let mut url = Url::parse(&format!("{}/u", self.inner.base_url))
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

    /// 按路径段分页获取标准 TopicList（供发帖历史、浏览历史、私信收发复用）。
    async fn fetch_topic_list_at_segments(
        &self,
        segments: &[&str],
        page: u32,
    ) -> Result<TopicListPage, DiscourseError> {
        let mut url = Url::parse(&self.inner.base_url)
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
        parse_topic_list_json(&text, &self.inner.base_url, page).map_err(|e| {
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
        let mut url = Url::parse(&format!("{}/u", self.inner.base_url))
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
        self.ensure_csrf_for_write().await?;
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
        let url = format!("{}/posts.json", self.inner.base_url);
        let (_status, text) = self
            .send_text_allow_statuses(Method::POST, &url, None, Some(form), &[])
            .await?;
        parse_create_post_response(&text, &self.inner.base_url).map_err(DiscourseError::Parse)
    }

    /// 拉取当前用户的 Discourse Chat 频道列表及未读统计（`/chat/api/me/channels`）。
    pub async fn fetch_my_chat_channels(&self) -> Result<MyChatChannels, DiscourseError> {
        let url = format!("{}/chat/api/me/channels", self.inner.base_url);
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
        parse_my_chat_channels_json(&text, &self.inner.base_url)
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
            self.inner.base_url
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
        parse_chat_messages_json(&text, channel_id, &self.inner.base_url)
            .map_err(|e| DiscourseError::Parse(e.to_string()))
    }

    /// 在 Chat 频道发送消息（`POST /chat/{channel_id}`）。
    pub async fn send_chat_message(
        &self,
        channel_id: u64,
        message: &str,
        in_reply_to_id: Option<u64>,
    ) -> Result<Option<u64>, DiscourseError> {
        self.ensure_csrf_for_write().await?;
        let url = format!("{}/chat/{channel_id}", self.inner.base_url);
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
        let http = self.http();
        let (_status, text) = self
            .send_request_with_client(
                &http,
                Method::POST,
                &url,
                None,
                Some(RequestPayload::Json(serde_json::Value::Object(body))),
                &[],
                Some(RequestPriority::High),
            )
            .await?;
        let val: serde_json::Value = serde_json::from_str(&text)
            .map_err(|e| DiscourseError::Parse(e.to_string()))?;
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
        self.ensure_csrf_for_write().await?;
        let url = format!("{}/chat/{channel_id}/react/{message_id}", self.inner.base_url);
        let body = serde_json::json!({
            "emoji": emoji,
            "react_action": if add { "add" } else { "remove" },
        });
        let http = self.http();
        let (_status, _text) = self
            .send_request_with_client(
                &http,
                Method::PUT,
                &url,
                None,
                Some(RequestPayload::Json(body)),
                &[],
                Some(RequestPriority::High),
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
        self.ensure_csrf_for_write().await?;
        let mut url = Url::parse(&format!(
            "{}/chat/api/channels/{channel_id}/read",
            self.inner.base_url
        ))
        .map_err(|e| DiscourseError::Parse(e.to_string()))?;
        if let Some(mid) = message_id {
            url.query_pairs_mut()
                .append_pair("message_id", &mid.to_string());
        }
        let (_status, _text) = self
            .send_text_allow_statuses(Method::PUT, url.as_str(), None, None, &[])
            .await?;
        Ok(())
    }

    /// 探测并触发话题 AI 摘要（支持缓存直出与 MessageBus 流式增量推送）。
    pub async fn fetch_topic_ai_summary(
        &self,
        topic_id: u64,
        skip_age_check: bool,
    ) -> Result<Option<TopicAiSummary>, DiscourseError> {
        let endpoint = format!("{}/discourse-ai/summarization/t/{topic_id}", self.inner.base_url);
        let mut get_url = Url::parse(&endpoint).map_err(|e| DiscourseError::Parse(e.to_string()))?;
        {
            let mut pairs = get_url.query_pairs_mut();
            pairs.append_pair("stream", "true");
            if skip_age_check {
                pairs.append_pair("skip_age_check", "true");
            }
        }

        if !skip_age_check {
            let (status, text) = self
                .send_text_allow_statuses(Method::GET, get_url.as_str(), None, None, &[404, 405])
                .await?;
            if (200..300).contains(&status) {
                if let Ok(val) = serde_json::from_str::<serde_json::Value>(&text)
                    && let Some(summary) = parse_topic_ai_summary_value(&val)
                {
                    return Ok(Some(summary));
                }
                return Ok(None);
            }
        }

        self.ensure_csrf_for_write().await?;
        let mut form = vec![("stream".to_string(), "true".to_string())];
        if skip_age_check {
            form.push(("skip_age_check".to_string(), "true".to_string()));
        }
        let (post_status, post_text) = self
            .send_text_allow_statuses(Method::POST, &endpoint, None, Some(form), &[404, 405])
            .await?;
        if (200..300).contains(&post_status) {
            if let Ok(val) = serde_json::from_str::<serde_json::Value>(&post_text)
                && let Some(summary) = parse_topic_ai_summary_value(&val)
            {
                return Ok(Some(summary));
            }
            return Ok(None);
        }

        let (fallback_status, fallback_text) = self
            .send_text_allow_statuses(Method::GET, get_url.as_str(), None, None, &[])
            .await?;
        if (200..300).contains(&fallback_status)
            && let Ok(val) = serde_json::from_str::<serde_json::Value>(&fallback_text)
            && let Some(summary) = parse_topic_ai_summary_value(&val)
        {
            return Ok(Some(summary));
        }
        Ok(None)
    }

    /// 通用二进制资源拉取（供 GPUI 图片代理加载带认证/过盾的站内图与头像）。
    pub async fn fetch_raw_resource(
        &self,
        url: &str,
    ) -> Result<(u16, Vec<(String, String)>, Vec<u8>), DiscourseError> {
        let ua = self
            .inner
            .user_agent
            .read()
            .map(|s| s.clone())
            .unwrap_or_else(|_| DEFAULT_USER_AGENT.to_string());

        let http = self.http();
        let mut req = http
            .get(url)
            .header(USER_AGENT, ua)
            .header(ACCEPT_LANGUAGE, DEFAULT_ACCEPT_LANGUAGE);

        if url.starts_with(&self.inner.base_url)
            && let Ok(ref_val) = HeaderValue::from_str(&format!("{}/", self.inner.base_url))
        {
            req = req.header(REFERER, ref_val);
        }

        let resp = match req.send().await {
            Ok(resp) => resp,
            Err(err) => {
                warn!(url = %sanitize_url_for_log(url), "二进制资源请求失败: {err}");
                return Err(DiscourseError::Network(err.to_string()));
            }
        };
        let status = resp.status().as_u16();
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
                warn!(url = %sanitize_url_for_log(url), status, "读取二进制资源失败: {err}");
                return Err(DiscourseError::Network(err.to_string()));
            }
        };

        Ok((status, headers, bytes))
    }

    async fn ensure_csrf_for_write(&self) -> Result<(), DiscourseError> {
        let missing = self
            .inner
            .csrf_token
            .read()
            .map(|c| c.as_deref().unwrap_or("").is_empty())
            .unwrap_or(true);
        if missing {
            let _ = self.refresh_csrf_token().await?;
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
        self.send_text_with_priority(
            method,
            url,
            extra_headers,
            form,
            allowed_non_2xx,
            Some(priority),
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
        let http = self.http();
        self.send_request_with_client(
            &http,
            method,
            url,
            extra_headers,
            form.map(RequestPayload::Form),
            allowed_non_2xx,
            priority,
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
    ) -> Result<(u16, String), DiscourseError> {
        let _permit = match priority {
            Some(p) => Some(self.inner.scheduler.acquire(p).await?),
            None => None,
        };
        let ua = self
            .inner
            .user_agent
            .read()
            .map(|s| s.clone())
            .unwrap_or_else(|_| DEFAULT_USER_AGENT.to_string());

        let mut builder = http_client
            .request(method.clone(), url)
            .header(USER_AGENT, ua)
            .header(ACCEPT, "application/json, text/javascript, */*; q=0.01")
            .header(ACCEPT_LANGUAGE, DEFAULT_ACCEPT_LANGUAGE)
            .header("X-Requested-With", "XMLHttpRequest")
            .header("Sec-Fetch-Dest", "empty")
            .header("Sec-Fetch-Mode", "cors")
            .header("Sec-Fetch-Site", "same-origin")
            .header("Discourse-Present", "true");

        if let Ok(ref_val) = HeaderValue::from_str(&format!("{}/", self.inner.base_url)) {
            builder = builder.header(REFERER, ref_val);
        }

        if method != Method::GET && method != Method::HEAD {
            if let Ok(origin_val) = HeaderValue::from_str(&self.inner.base_url) {
                builder = builder.header(ORIGIN, origin_val);
            }
            if let Ok(guard) = self.inner.csrf_token.read()
                && let Some(csrf) = guard.as_deref().filter(|s| !s.is_empty())
                && let Ok(csrf_val) = HeaderValue::from_str(csrf)
            {
                builder = builder.header("X-CSRF-Token", csrf_val);
            }
        }

        if let Some(extra) = extra_headers {
            builder = builder.headers(extra);
        }
        match payload {
            Some(RequestPayload::Form(form_fields)) => {
                builder = builder.form(&form_fields);
            }
            Some(RequestPayload::Json(json_val)) => {
                builder = builder.json(&json_val);
            }
            None => {}
        }

        let safe_url = sanitize_url_for_log(url);
        let resp = match builder.send().await {
            Ok(resp) => resp,
            Err(err) => {
                error!(method = %method, url = %safe_url, timeout = err.is_timeout(), "HTTP 请求发送失败: {err}");
                return Err(DiscourseError::Network(err.to_string()));
            }
        };

        let status = resp.status().as_u16();
        let (cf_mitigated, content_type, retry_after) = extract_response_meta(&resp);

        let text = match resp.text().await {
            Ok(text) => text,
            Err(err) => {
                error!(method = %method, url = %safe_url, status, "读取响应正文失败: {err}");
                return Err(DiscourseError::Network(err.to_string()));
            }
        };

        if let Some(err) = self.classify_cf_challenge_error(
            &method,
            &safe_url,
            url,
            status,
            cf_mitigated.as_deref(),
            content_type.as_deref(),
            retry_after,
            &text,
        ) {
            return Err(err);
        }

        if (200..300).contains(&status) || allowed_non_2xx.contains(&status) {
            debug!(method = %method, url = %safe_url, status, "Discourse 请求完成");
            return Ok((status, text));
        }

        if status == 401 {
            warn!(method = %method, url = %safe_url, "接口返回 401 Unauthorized");
            return Err(DiscourseError::Unauthorized);
        }
        if status == 429 {
            self.inner.scheduler.report_rate_limited(retry_after);
            warn!(method = %method, url = %safe_url, retry_after = ?retry_after, "接口触发 429 速率限制");
            return Err(DiscourseError::RateLimited {
                retry_after_secs: retry_after,
            });
        }

        let preview: String = text.chars().take(180).collect();
        warn!(method = %method, url = %safe_url, status, body_preview = %preview, "Discourse 返回非 2xx HTTP 状态");
        Err(DiscourseError::HttpStatus {
            status,
            body_preview: preview,
        })
    }

    /// 区分普通 CF 挑战（403/503/无证 429）与持证挑战型 429，防止 429 惩罚窗内反复过盾。
    #[allow(clippy::too_many_arguments)]
    fn classify_cf_challenge_error(
        &self,
        method: &Method,
        safe_url: &str,
        raw_url: &str,
        status: u16,
        cf_mitigated: Option<&str>,
        content_type: Option<&str>,
        retry_after: Option<u64>,
        body: &str,
    ) -> Option<DiscourseError> {
        if !is_cf_challenge(status, cf_mitigated, content_type, body) {
            return None;
        }
        if status == 429 && self.has_cf_clearance() {
            let wait = self.inner.scheduler.report_cf_rate_challenge(retry_after);
            let wait_secs = wait.as_secs().max(1);
            warn!(
                method = %method,
                url = %safe_url,
                wait_secs,
                "请求命中 Cloudflare 429 速率质询（已持 cf_clearance），进入冷却并暂停后台请求"
            );
            return Some(DiscourseError::RateLimited {
                retry_after_secs: Some(wait_secs),
            });
        }
        if status == 429 {
            self.inner.scheduler.report_rate_limited(retry_after);
        }
        warn!(method = %method, url = %safe_url, status, "请求命中 Cloudflare 挑战");
        Some(DiscourseError::CfChallenge {
            url: raw_url.to_string(),
            status,
        })
    }
}

fn sanitize_url_for_log(raw: &str) -> String {
    match Url::parse(raw) {
        Ok(u) => format!("{}://{}{}", u.scheme(), u.host_str().unwrap_or(""), u.path()),
        Err(_) => raw.split('?').next().unwrap_or(raw).to_string(),
    }
}

fn extract_response_meta(resp: &reqwest::Response) -> (Option<String>, Option<String>, Option<u64>) {
    let cf_mitigated = resp
        .headers()
        .get("cf-mitigated")
        .and_then(|v| v.to_str().ok())
        .map(str::to_string);
    let content_type = resp
        .headers()
        .get("content-type")
        .and_then(|v| v.to_str().ok())
        .map(str::to_string);
    let retry_after = resp
        .headers()
        .get("retry-after")
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.parse::<u64>().ok());
    (cf_mitigated, content_type, retry_after)
}
