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
use tracing::{debug, warn};
use url::Url;

use crate::{
    api_models::{
        CurrentUser, SiteInfo, TopicDetailData, TopicFeedFilter, TopicListPage, TopicPost,
        parse_current_session_json, parse_post_stream_json, parse_site_info_json,
        parse_topic_detail_json, parse_topic_list_json,
    },
    cf::is_cf_challenge,
    cookie_store::SharedCookieStore,
    error::DiscourseError,
};

const DEFAULT_USER_AGENT: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36 Edg/131.0.0.0";
const DEFAULT_ACCEPT_LANGUAGE: &str = "zh-CN,zh;q=0.9,en;q=0.8";

struct ClientInner {
    base_url: String,
    http: Client,
    http_no_redirect: Client,
    cookie_store: Arc<SharedCookieStore>,
    user_agent: RwLock<String>,
    csrf_token: RwLock<Option<String>>,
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

impl DiscourseClient {
    /// 创建针对指定站点根 URL（如 `https://linux.do`）的客户端实例。
    pub fn new(base_url: impl Into<String>) -> anyhow::Result<Self> {
        let base_url = base_url.into().trim_end_matches('/').to_string();
        let cookie_store = Arc::new(SharedCookieStore::new());
        let http = Client::builder()
            .cookie_provider(cookie_store.clone())
            .timeout(Duration::from_secs(20))
            .connect_timeout(Duration::from_secs(10))
            .build()?;
        let http_no_redirect = Client::builder()
            .cookie_provider(cookie_store.clone())
            .redirect(reqwest::redirect::Policy::none())
            .timeout(Duration::from_secs(20))
            .connect_timeout(Duration::from_secs(10))
            .build()?;

        Ok(Self {
            inner: Arc::new(ClientInner {
                base_url,
                http,
                http_no_redirect,
                cookie_store,
                user_agent: RwLock::new(DEFAULT_USER_AGENT.to_string()),
                csrf_token: RwLock::new(None),
            }),
        })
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

    /// 刷新并缓存 Discourse CSRF Token。
    pub async fn refresh_csrf_token(&self) -> Result<String, DiscourseError> {
        let url = format!("{}/session/csrf", self.inner.base_url);
        let (_status, text) = self
            .send_text_allow_statuses(Method::GET, &url, None, None, &[])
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

        let mut builder = self
            .inner
            .http_no_redirect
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

        if is_cf_challenge(
            status,
            cf_mitigated.as_deref(),
            content_type.as_deref(),
            &text,
        ) {
            warn!(url = %url, status, "OTP 兑换会话时触发 Cloudflare 安全挑战");
            return Err(DiscourseError::CfChallenge { url, status });
        }

        if ((200..400).contains(&status)) && self.has_auth_token() {
            debug!(status, "OTP 兑换真实会话成功");
            return Ok(());
        }

        if status == 429 {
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
        parse_site_info_json(&text, &self.inner.base_url)
            .map_err(|e| DiscourseError::Parse(e.to_string()))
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
        parse_topic_list_json(&text, &self.inner.base_url, page)
            .map_err(|e| DiscourseError::Parse(e.to_string()))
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
        parse_topic_detail_json(&text, &self.inner.base_url)
            .map_err(|e| DiscourseError::Parse(e.to_string()))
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
        parse_post_stream_json(&text, &self.inner.base_url)
            .map_err(|e| DiscourseError::Parse(e.to_string()))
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
            .send_text_allow_statuses(Method::POST, &url, Some(extra), Some(form), &[])
            .await?;
        Ok(())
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

        let mut req = self
            .inner
            .http
            .get(url)
            .header(USER_AGENT, ua)
            .header(ACCEPT_LANGUAGE, DEFAULT_ACCEPT_LANGUAGE);

        if url.starts_with(&self.inner.base_url)
            && let Ok(ref_val) = HeaderValue::from_str(&format!("{}/", self.inner.base_url))
        {
            req = req.header(REFERER, ref_val);
        }

        let resp = req
            .send()
            .await
            .map_err(|e| DiscourseError::Network(e.to_string()))?;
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
        let bytes = resp
            .bytes()
            .await
            .map_err(|e| DiscourseError::Network(e.to_string()))?
            .to_vec();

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
        let ua = self
            .inner
            .user_agent
            .read()
            .map(|s| s.clone())
            .unwrap_or_else(|_| DEFAULT_USER_AGENT.to_string());

        let mut builder = self
            .inner
            .http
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
        if let Some(form_fields) = form {
            builder = builder.form(&form_fields);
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

        if is_cf_challenge(
            status,
            cf_mitigated.as_deref(),
            content_type.as_deref(),
            &text,
        ) {
            warn!(url = %url, status, "请求命中 Cloudflare 挑战");
            return Err(DiscourseError::CfChallenge {
                url: url.to_string(),
                status,
            });
        }

        if (200..300).contains(&status) || allowed_non_2xx.contains(&status) {
            debug!(url = %url, status, "Discourse 请求完成");
            return Ok((status, text));
        }

        if status == 401 {
            return Err(DiscourseError::Unauthorized);
        }
        if status == 429 {
            return Err(DiscourseError::RateLimited {
                retry_after_secs: retry_after,
            });
        }

        let preview: String = text.chars().take(180).collect();
        Err(DiscourseError::HttpStatus {
            status,
            body_preview: preview,
        })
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
