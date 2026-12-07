//! 第三梯队（Tier 3）扩展服务：
//! - 多模型 AI 助手客户端（OpenAI 兼容 / Anthropic / Gemini，不携带论坛 Cookie）
//! - Linux.do 生态接口（LDC 积分、CDK 分发项目与领取历史、LD 士多商城目录）
//! - GitHub Releases 自动更新检查与流式进度文件下载

use std::{
    fs::{self, File, OpenOptions},
    io::{BufWriter, Write},
    path::{Path, PathBuf},
    pin::pin,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use futures::{
    StreamExt,
    future::{Either, select},
};
use linuxdo_core::{
    credentials::StoredCookie,
    settings::AiProviderKind,
    shell::move_file_no_replace_atomic,
    updater::{ReleaseCheckResult, parse_github_release_json},
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::sync::Notify;
use tracing::{debug, warn};
use url::Url;
use uuid::Uuid;
use wreq::{
    Method, Uri,
    header::{
        ACCEPT, ACCEPT_ENCODING, CONTENT_TYPE, COOKIE, HeaderMap, HeaderValue, LOCATION, ORIGIN,
        REFERER, USER_AGENT,
    },
};

use crate::{
    client::{
        DiscourseClient, EcoBrowserIdentityOverride, extract_response_meta,
        extract_route_template, extract_url_host, is_strict_main_origin_for_auth,
        sanitize_url_for_log, summarize_body_for_log,
    },
    cookie_store::{ReadOnlyCookieStore, RecordedCookieMutation},
    error::DiscourseError,
    scheduler::RequestPriority,
};

const MAX_EXTERNAL_REDIRECTS: usize = 5;

/// 支持异步流式即时唤醒的下载取消信号（封装原子标记与异步通知器）。
#[derive(Clone, Default)]
pub struct DownloadCancelSignal {
    cancelled: Arc<AtomicBool>,
    notify: Arc<Notify>,
}

impl std::fmt::Debug for DownloadCancelSignal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DownloadCancelSignal")
            .field("cancelled", &self.is_cancelled())
            .finish()
    }
}

impl DownloadCancelSignal {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn cancel(&self) {
        self.cancelled.store(true, Ordering::SeqCst);
        self.notify.notify_waiters();
    }

    pub fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::SeqCst)
    }

    /// 等待取消信号触发（严格避免先查后等造成的 TOCTOU 丢失唤醒）。
    pub async fn notified(&self) {
        loop {
            let fut = self.notify.notified();
            if self.is_cancelled() {
                return;
            }
            fut.await;
        }
    }
}

async fn send_external_get_with_redirects(
    client: &wreq::Client,
    initial_url: &str,
    headers: &HeaderMap,
) -> Result<(u16, String), DiscourseError> {
    let mut curr = Url::parse(initial_url.trim()).map_err(|e| DiscourseError::Parse(e.to_string()))?;
    for hop in 0..=MAX_EXTERNAL_REDIRECTS {
        let resp = client
            .get(curr.as_str())
            .headers(headers.clone())
            .send()
            .await
            .map_err(|e| DiscourseError::Network(e.to_string()))?;
        let status = resp.status().as_u16();
        if (300..400).contains(&status) {
            if hop >= MAX_EXTERNAL_REDIRECTS {
                drop(resp);
                return Err(http_status_err(
                    status,
                    format!(
                        "外部接口重定向超过最大跳数 ({MAX_EXTERNAL_REDIRECTS}): {}",
                        sanitize_url_for_log(curr.as_str())
                    ),
                ));
            }
            let loc = resp
                .headers()
                .get(LOCATION)
                .and_then(|v| v.to_str().ok())
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .ok_or_else(|| http_status_err(status, "外部接口重定向缺少 Location 头"))?;
            let next = curr
                .join(&loc)
                .map_err(|e| DiscourseError::Parse(format!("解析外部重定向地址失败: {e}")))?;
            if !matches!(next.scheme(), "http" | "https") {
                return Err(DiscourseError::Parse(format!(
                    "拒绝非 HTTP/HTTPS 外部重定向协议: {}",
                    next.scheme()
                )));
            }
            drop(resp);
            curr = next;
            continue;
        }
        let text = resp
            .text()
            .await
            .map_err(|e| DiscourseError::Network(e.to_string()))?;
        return Ok((status, text));
    }
    Err(DiscourseError::Network(
        "外部接口未返回最终响应".to_string(),
    ))
}

async fn send_download_hop_with_cancel(
    builder: wreq::RequestBuilder,
    cancel: &DownloadCancelSignal,
) -> Result<wreq::Response, DiscourseError> {
    if cancel.is_cancelled() {
        return Err(DiscourseError::Network("用户取消了下载任务".to_string()));
    }
    let cancel_fut = pin!(cancel.notified());
    let send_fut = pin!(builder.send());
    match select(cancel_fut, send_fut).await {
        Either::Left(((), _)) => Err(DiscourseError::Network("用户取消了下载任务".to_string())),
        Either::Right((res, _)) => res.map_err(|e| DiscourseError::Network(e.to_string())),
    }
}

fn create_unique_download_part_file(
    dir: &Path,
    file_hint: &str,
) -> Result<(PathBuf, File), DiscourseError> {
    let clean_hint: String = file_hint
        .chars()
        .map(|c| {
            if matches!(c, '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|') || c.is_control()
            {
                '_'
            } else {
                c
            }
        })
        .collect();
    let base_hint = clean_hint.trim();
    let base_hint = if base_hint.is_empty() {
        "download"
    } else {
        base_hint
    };
    fs::create_dir_all(dir)
        .map_err(|e| DiscourseError::Network(format!("创建下载目录失败: {e}")))?;
    loop {
        let candidate = dir.join(format!(".{base_hint}.{}.download.part", Uuid::new_v4().simple()));
        match OpenOptions::new().write(true).create_new(true).open(&candidate) {
            Ok(file) => return Ok((candidate, file)),
            Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(err) => {
                return Err(DiscourseError::Network(format!(
                    "创建独占临时下载文件失败: {err}"
                )));
            }
        }
    }
}

fn http_status_err(status: u16, msg: impl Into<String>) -> DiscourseError {
    DiscourseError::HttpStatus {
        status,
        body_preview: msg.into(),
    }
}

/// 构造生态 OAuth 顶层文档导航请求头（自动计算 `Sec-Fetch-Site` 并携带完整导航语义头）。
fn build_eco_document_nav_headers(target_url: &str, referer: Option<&str>) -> HeaderMap {
    let clean_referer = referer.map(str::trim).filter(|r| !r.is_empty());
    let sec_fetch_site = clean_referer
        .map(|r| crate::client::compute_sec_fetch_site(target_url, r))
        .unwrap_or("none");

    let mut headers = HeaderMap::new();
    headers.insert(
        ACCEPT,
        HeaderValue::from_static(
            "text/html,application/xhtml+xml,application/xml;q=0.9,image/avif,image/webp,image/apng,*/*;q=0.8",
        ),
    );
    headers.insert("Sec-Fetch-Dest", HeaderValue::from_static("document"));
    headers.insert("Sec-Fetch-Mode", HeaderValue::from_static("navigate"));
    headers.insert("Sec-Fetch-Site", HeaderValue::from_static(sec_fetch_site));
    headers.insert("Sec-Fetch-User", HeaderValue::from_static("?1"));
    headers.insert("Upgrade-Insecure-Requests", HeaderValue::from_static("1"));
    if let Some(refr) = clean_referer
        && let Ok(ref_val) = HeaderValue::from_str(refr)
    {
        headers.insert(REFERER, ref_val);
    }
    headers
}

/// 生成 `[min_ms, max_ms]` 区间内的拟人化操作延迟毫秒数（基于系统纳秒混合，无外部依赖）。
fn eco_oauth_human_delay_ms(min_ms: u64, max_ms: u64) -> u64 {
    if max_ms <= min_ms {
        return min_ms;
    }
    let span = max_ms - min_ms + 1;
    let elapsed = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    let mixed = elapsed
        .as_nanos()
        .wrapping_mul(6364136223846793005)
        .wrapping_add(u128::from(elapsed.subsec_nanos()));
    min_ms + (mixed % u128::from(span)) as u64
}

async fn sleep_eco_oauth_human_delay(min_ms: u64, max_ms: u64) {
    let delay_ms = eco_oauth_human_delay_ms(min_ms, max_ms);
    tokio::time::sleep(Duration::from_millis(delay_ms)).await;
}

// =============================================================================
// 1. 多模型 AI 客户端
// =============================================================================

/// AI 对话单条消息。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AiChatMessage {
    pub role: String,
    pub content: String,
}

/// AI 补全请求参数（调用独立 HTTP 客户端，不附带论坛会话 Cookie）。
#[derive(Debug, Clone)]
pub struct AiCompletionRequest {
    pub provider: AiProviderKind,
    pub base_url: String,
    pub api_key: String,
    pub model: String,
    pub system_prompt: String,
    pub temperature_x100: u16,
    pub max_tokens: u32,
    pub messages: Vec<AiChatMessage>,
}

fn value_as_clean_str(val: Option<&Value>) -> Option<String> {
    let v = val?;
    if let Some(s) = v.as_str() {
        let t = s.trim();
        if !t.is_empty() {
            return Some(t.to_string());
        }
        return None;
    }
    if v.is_number() || v.is_boolean() {
        return Some(v.to_string());
    }
    None
}

fn pick_str(obj: &Value, keys: &[&str]) -> String {
    for k in keys {
        if let Some(s) = value_as_clean_str(obj.get(*k)) {
            return s;
        }
    }
    String::new()
}

fn pick_opt_str(obj: &Value, keys: &[&str]) -> Option<String> {
    for k in keys {
        if let Some(s) = value_as_clean_str(obj.get(*k)) {
            return Some(s);
        }
    }
    None
}

fn pick_i64(obj: &Value, keys: &[&str]) -> i64 {
    for k in keys {
        let Some(v) = obj.get(*k) else { continue };
        if let Some(n) = v.as_i64() {
            return n;
        }
        if let Some(u) = v.as_u64() {
            return u as i64;
        }
        if let Some(s) = v.as_str()
            && let Ok(parsed) = s.trim().parse::<i64>()
        {
            return parsed;
        }
    }
    0
}

fn pick_u64(obj: &Value, keys: &[&str]) -> u64 {
    pick_i64(obj, keys).max(0) as u64
}

fn pick_bool(obj: &Value, keys: &[&str]) -> bool {
    for k in keys {
        let Some(v) = obj.get(*k) else { continue };
        if let Some(b) = v.as_bool() {
            return b;
        }
        if let Some(n) = v.as_i64() {
            return n != 0;
        }
        if let Some(s) = v.as_str() {
            match s.trim().to_ascii_lowercase().as_str() {
                "true" | "1" => return true,
                "false" | "0" => return false,
                _ => {}
            }
        }
    }
    false
}

/// 解析 OpenAI / Anthropic / Gemini 的补全响应文本。
pub fn parse_ai_completion_response(
    provider: AiProviderKind,
    raw_json: &str,
) -> Result<String, DiscourseError> {
    let val: Value =
        serde_json::from_str(raw_json).map_err(|e| DiscourseError::Parse(e.to_string()))?;

    if let Some(err_msg) = val
        .get("error")
        .and_then(|e| {
            e.get("message")
                .and_then(|m| m.as_str())
                .or_else(|| e.as_str())
        })
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        return Err(http_status_err(400, err_msg));
    }

    match provider {
        AiProviderKind::OpenAiCompatible => {
            let content = val
                .get("choices")
                .and_then(|c| c.get(0))
                .and_then(|c| c.get("message"))
                .and_then(|m| m.get("content"));
            if let Some(text) = content.and_then(|v| v.as_str()) {
                return Ok(text.trim().to_string());
            }
            if let Some(arr) = content.and_then(|v| v.as_array()) {
                let mut merged = String::new();
                for part in arr {
                    if let Some(t) = part.get("text").and_then(|v| v.as_str()) {
                        merged.push_str(t);
                    }
                }
                if !merged.trim().is_empty() {
                    return Ok(merged.trim().to_string());
                }
            }
            Err(DiscourseError::Parse(
                "OpenAI 响应中缺少 choices[0].message.content".to_string(),
            ))
        }
        AiProviderKind::Anthropic => {
            if let Some(arr) = val.get("content").and_then(|c| c.as_array()) {
                let mut merged = String::new();
                for block in arr {
                    if let Some(t) = block.get("text").and_then(|v| v.as_str()) {
                        if !merged.is_empty() {
                            merged.push('\n');
                        }
                        merged.push_str(t);
                    }
                }
                if !merged.trim().is_empty() {
                    return Ok(merged.trim().to_string());
                }
            }
            Err(DiscourseError::Parse(
                "Anthropic 响应中缺少 content[].text".to_string(),
            ))
        }
        AiProviderKind::Gemini => {
            if let Some(parts) = val
                .get("candidates")
                .and_then(|c| c.get(0))
                .and_then(|c| c.get("content"))
                .and_then(|c| c.get("parts"))
                .and_then(|p| p.as_array())
            {
                let mut merged = String::new();
                for part in parts {
                    if let Some(t) = part.get("text").and_then(|v| v.as_str()) {
                        merged.push_str(t);
                    }
                }
                if !merged.trim().is_empty() {
                    return Ok(merged.trim().to_string());
                }
            }
            Err(DiscourseError::Parse(
                "Gemini 响应中缺少 candidates[0].content.parts".to_string(),
            ))
        }
    }
}

// =============================================================================
// 2. Linux.do 生态模型与解析器（LDC / CDK / LD Store）
// =============================================================================

/// credit.linux.do (LDC) 账户概况。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LdcAccountInfo {
    #[serde(default)]
    pub user_id: Option<u64>,
    pub username: String,
    pub nickname: String,
    pub available_balance: String,
    #[serde(default)]
    pub community_balance: Option<String>,
    pub total_receive: String,
    pub total_payment: String,
    pub trust_level: u8,
    pub pay_score: i64,
}

/// 严格解析 LDC 余额文本为有限浮点数（拒绝空串、NaN/Inf 及超限数值，保留负值与小数）。
pub fn parse_ldc_balance_f64(raw: Option<&str>) -> Option<f64> {
    let trimmed = raw?.trim();
    if trimmed.is_empty() {
        return None;
    }
    let parsed: f64 = trimmed.parse().ok()?;
    if !parsed.is_finite() || parsed.abs() > 1e12 {
        return None;
    }
    Some(parsed)
}

/// cdk.linux.do 用户基础信息。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CdkAccountInfo {
    #[serde(default)]
    pub user_id: Option<u64>,
    pub username: String,
    pub nickname: String,
    pub score: i64,
    pub trust_level: u8,
}

/// 生态账号归属 B1 四格精确区分大小写校验结论。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EcoOwnershipVerdict {
    Matched,
    Mismatch { reason: String },
    InsufficientIdentity { reason: String },
}

/// 只读生态单发接口返回（携带显式解析出的 `Set-Cookie` / `Remove` 增量，零隐式写入）。
#[derive(Debug, Clone)]
pub struct EcoReadonlyFetchResult<T> {
    pub value: T,
    pub set_cookies: Vec<RecordedCookieMutation>,
}

/// B1 归属校验真值表（精确区分大小写）：
/// - 若存在 `returned_uid`：必须等于 `expected_uid`；且若双方均提供了非空用户名则也必须精确区分大小写相等；
/// - 若缺失 `returned_uid`：仅当双方均存在非空用户名且精确相等时认定 `Matched`，否则依据矛盾/不足分别拒之。
pub fn verify_eco_account_ownership(
    expected_uid: u64,
    expected_username: Option<&str>,
    returned_uid: Option<u64>,
    returned_username: &str,
) -> EcoOwnershipVerdict {
    let exp_user = expected_username.map(str::trim).filter(|s| !s.is_empty());
    let ret_user = Some(returned_username.trim()).filter(|s| !s.is_empty());

    match returned_uid {
        Some(uid) => {
            if uid != expected_uid {
                return EcoOwnershipVerdict::Mismatch {
                    reason: format!("生态账号 UID ({uid}) 与当前主站账号 ({expected_uid}) 不匹配"),
                };
            }
            if let (Some(eu), Some(ru)) = (exp_user, ret_user)
                && eu != ru
            {
                return EcoOwnershipVerdict::Mismatch {
                    reason: "生态账号用户名与当前主站账号不匹配（精确区分大小写）".to_string(),
                };
            }
            EcoOwnershipVerdict::Matched
        }
        None => match (exp_user, ret_user) {
            (Some(eu), Some(ru)) if eu == ru => EcoOwnershipVerdict::Matched,
            (Some(_), Some(_)) => EcoOwnershipVerdict::Mismatch {
                reason: "生态账号缺少 UID 且用户名与当前主站账号不一致".to_string(),
            },
            _ => EcoOwnershipVerdict::InsufficientIdentity {
                reason: "生态接口未返回可用于确认归属的 UID 或精确用户名".to_string(),
            },
        },
    }
}

/// cdk.linux.do 已领取记录。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CdkReceivedItem {
    pub id: String,
    pub project_id: String,
    pub project_name: String,
    pub content: String,
    pub received_at: String,
}

/// cdk.linux.do 分发项目详情。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CdkProjectDetail {
    pub id: String,
    pub name: String,
    pub description: String,
    pub creator_username: String,
    pub total_items: u64,
    pub available_items: u64,
    pub minimum_trust_level: u8,
    pub is_received: bool,
    pub received_content: Option<String>,
    pub status: i64,
}

/// LD 士多商品分类。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LdStoreCategory {
    pub id: String,
    pub name: String,
    pub icon: Option<String>,
    pub product_count: u64,
}

/// LD 士多商品摘要。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LdStoreProduct {
    pub id: String,
    pub name: String,
    pub description: String,
    pub price: String,
    pub original_price: Option<String>,
    pub stock: i64,
    pub sold_count: u64,
    pub image_url: Option<String>,
    pub category_name: Option<String>,
    pub seller_name: Option<String>,
    pub product_url: String,
}

/// LD 士多商品分页。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LdStoreProductPage {
    pub products: Vec<LdStoreProduct>,
    pub total: u64,
    pub has_more: bool,
}

/// Linux.do 生态需要 OAuth 授权接入的关联子站点。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum EcoServiceKind {
    Ldc,
    Cdk,
}

impl EcoServiceKind {
    pub fn origin(self) -> &'static str {
        match self {
            Self::Ldc => "https://credit.linux.do",
            Self::Cdk => "https://cdk.linux.do",
        }
    }

    pub fn home_url(self) -> &'static str {
        self.origin()
    }

    pub fn display_name(self) -> &'static str {
        match self {
            Self::Ldc => "LINUX DO Credit (LDC)",
            Self::Cdk => "LINUX DO CDK",
        }
    }

    pub fn short_name(self) -> &'static str {
        match self {
            Self::Ldc => "LDC",
            Self::Cdk => "CDK",
        }
    }

    /// 返回该生态服务在 Windows 凭据管理器与内存 Cookie 隔离中对应的槽位键名。
    pub fn cookie_slot_key(self) -> &'static str {
        match self {
            Self::Ldc => linuxdo_core::credentials::ECO_CREDIT_SECRET_KEY,
            Self::Cdk => linuxdo_core::credentials::ECO_CDK_SECRET_KEY,
        }
    }
}

/// 生态 OAuth 预准备结果：包含待用户点击确认的授权地址，或免确认直出授权码。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EcoOAuthPrepared {
    pub service: EcoServiceKind,
    pub approve_url: Option<String>,
    pub pre_code: Option<String>,
    pub pre_state: Option<String>,
    pub app_name: Option<String>,
    pub raw_auth_url: Option<String>,
}

/// 从 `GET /api/v1/oauth/login` JSON 中提取 Connect 授权跳转 URL。
pub fn parse_eco_oauth_login_url(raw_json: &str) -> Result<String, DiscourseError> {
    let val: Value =
        serde_json::from_str(raw_json).map_err(|e| DiscourseError::Parse(e.to_string()))?;
    let data = unwrap_data_payload(&val)?;
    let url = data
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .or_else(|| pick_opt_str(data, &["auth_url", "authUrl", "url"]))
        .or_else(|| pick_opt_str(&val, &["auth_url", "authUrl", "url"]))
        .ok_or_else(|| DiscourseError::Parse("未能从 OAuth 登录响应中读取 auth_url".to_string()))?;
    if !url.starts_with("http://") && !url.starts_with("https://") {
        return Err(DiscourseError::Parse(format!(
            "OAuth 授权地址协议异常: {url}"
        )));
    }
    Ok(url)
}

/// 从 `connect.linux.do` OAuth 授权确认页 HTML 中提取 `/oauth2/approve/...` 链接。
pub fn parse_connect_oauth_approve_href(html: &str) -> Option<String> {
    let lower = html.to_ascii_lowercase();
    let mut search_from = 0usize;
    while let Some(rel_idx) = lower[search_from..].find("/oauth2/approve/") {
        let marker = search_from + rel_idx;
        let prefix = &html[..marker];
        // 向前找到最近的属性起始引号（双引号或单引号）
        let quote_pos = prefix.rfind(['"', '\'']);
        let raw_href = if let Some(q_idx) = quote_pos {
            let quote = html.as_bytes()[q_idx] as char;
            let val_start = q_idx + 1;
            if let Some(end_rel) = html[val_start..].find(quote) {
                &html[val_start..val_start + end_rel]
            } else {
                ""
            }
        } else {
            ""
        };

        let decoded = raw_href
            .trim()
            .replace("&amp;", "&")
            .replace("&#38;", "&")
            .replace("&#x26;", "&")
            .replace("&#x2F;", "/");
        if decoded.contains("/oauth2/approve/") {
            if decoded.starts_with("http://") || decoded.starts_with("https://") {
                return Some(decoded);
            }
            if let Ok(joined) = Url::parse("https://connect.linux.do").and_then(|b| b.join(&decoded)) {
                return Some(joined.to_string());
            }
        }
        search_from = marker + "/oauth2/approve/".len();
    }
    None
}

/// 从 OAuth 重定向 `Location` URL 中提取 `(code, state)` 参数对。
pub fn parse_oauth_callback_params(location: &str) -> Option<(String, String)> {
    let parsed = Url::parse(location.trim())
        .or_else(|_| Url::parse("https://connect.linux.do").and_then(|b| b.join(location.trim())))
        .ok()?;
    let mut code = None;
    let mut state = None;
    for (k, v) in parsed.query_pairs() {
        let val = v.trim().to_string();
        if val.is_empty() {
            continue;
        }
        if k == "code" {
            code = Some(val);
        } else if k == "state" {
            state = Some(val);
        }
    }
    Some((code?, state?))
}

fn unwrap_data_payload(val: &Value) -> Result<&Value, DiscourseError> {
    if let Some(err_msg) = val
        .get("error_msg")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        return Err(http_status_err(400, err_msg));
    }
    if val.get("success").and_then(|v| v.as_bool()) == Some(false) {
        let msg = pick_opt_str(val, &["message", "msg", "error"])
            .unwrap_or_else(|| "生态服务返回业务失败".to_string());
        return Err(http_status_err(400, msg));
    }
    Ok(val.get("data").filter(|d| !d.is_null()).unwrap_or(val))
}

fn parse_strict_positive_u64(val: &Value) -> Option<u64> {
    if let Some(u) = val.as_u64() {
        return (u > 0).then_some(u);
    }
    if let Some(i) = val.as_i64() {
        return u64::try_from(i).ok().filter(|&u| u > 0);
    }
    if let Some(s) = val.as_str() {
        return s.trim().parse::<u64>().ok().filter(|&u| u > 0);
    }
    None
}

fn collect_explicit_uid_from_obj(obj: &Value) -> Result<Option<u64>, DiscourseError> {
    let mut found: Option<u64> = None;
    for k in ["id", "user_id", "userId", "linux_do_id"] {
        if let Some(v) = obj.get(k)
            && let Some(uid) = parse_strict_positive_u64(v)
        {
            if let Some(prev) = found
                && prev != uid
            {
                return Err(DiscourseError::Parse(format!(
                    "用户信息同层字段 {k} UID 存在冲突 ({prev} vs {uid})"
                )));
            }
            found = Some(uid);
        }
    }
    Ok(found)
}

fn collect_explicit_username_from_obj(obj: &Value) -> Result<Option<String>, DiscourseError> {
    let mut found: Option<String> = None;
    for k in ["username", "user_name"] {
        if let Some(u) = value_as_clean_str(obj.get(k)) {
            if let Some(ref prev) = found
                && prev != &u
            {
                return Err(DiscourseError::Parse(
                    "用户信息同层用户名字段存在冲突".to_string(),
                ));
            }
            found = Some(u);
        }
    }
    Ok(found)
}

/// B1 防外层冲突分离解析：核查外层与内层对象不得同时给出互相矛盾的 `UID` 或 `username`。
fn extract_verified_account_identity(
    val: &Value,
    data: &Value,
    inner_user: &Value,
) -> Result<(Option<u64>, String), DiscourseError> {
    let inner_uid = collect_explicit_uid_from_obj(inner_user)?;
    let inner_name = collect_explicit_username_from_obj(inner_user)?;

    let user_nested = data.get("user").is_some();
    let check_outer = |outer: &Value| -> Result<(), DiscourseError> {
        let uid_keys = if user_nested {
            &["id", "user_id", "userId", "linux_do_id"][..]
        } else {
            &["user_id", "userId", "linux_do_id"][..]
        };
        let mut outer_uid = None;
        for k in uid_keys {
            if let Some(v) = outer.get(*k)
                && let Some(uid) = parse_strict_positive_u64(v)
            {
                outer_uid = Some(uid);
                break;
            }
        }
        if let (Some(ou), Some(iu)) = (outer_uid, inner_uid)
            && ou != iu
        {
            return Err(DiscourseError::Parse(format!(
                "生态账号响应外层 UID ({ou}) 与内层 UID ({iu}) 冲突"
            )));
        }
        if let (Some(oname), Some(iname)) = (collect_explicit_username_from_obj(outer)?, &inner_name)
            && oname != *iname
        {
            return Err(DiscourseError::Parse(
                "生态账号响应外层用户名与内层用户名冲突".to_string(),
            ));
        }
        Ok(())
    };

    check_outer(val)?;
    if !std::ptr::eq(val, data) {
        check_outer(data)?;
    }

    let final_uid = inner_uid
        .or(collect_explicit_uid_from_obj(data)?)
        .or(collect_explicit_uid_from_obj(val)?);
    let final_name = inner_name
        .or(collect_explicit_username_from_obj(data)?)
        .or(collect_explicit_username_from_obj(val)?)
        .unwrap_or_default();
    Ok((final_uid, final_name))
}

/// 解析 LDC `user-info` JSON（带 B1 外层与内层身份防冲突校验）。
pub fn parse_ldc_account_json(raw: &str) -> Result<LdcAccountInfo, DiscourseError> {
    let val: Value =
        serde_json::from_str(raw).map_err(|e| DiscourseError::Parse(e.to_string()))?;
    let data = unwrap_data_payload(&val)?;
    let obj = data.get("user").unwrap_or(data);
    let (user_id, username) = extract_verified_account_identity(&val, data, obj)?;
    Ok(LdcAccountInfo {
        user_id,
        username,
        nickname: pick_str(obj, &["nickname", "name", "nick_name"]),
        available_balance: {
            let s = pick_str(obj, &["available_balance", "availableBalance", "balance"]);
            if s.is_empty() { "0".to_string() } else { s }
        },
        community_balance: pick_opt_str(obj, &["community_balance", "communityBalance"])
            .filter(|s| parse_ldc_balance_f64(Some(s)).is_some()),
        total_receive: {
            let s = pick_str(obj, &["total_receive", "totalReceive"]);
            if s.is_empty() { "0".to_string() } else { s }
        },
        total_payment: {
            let s = pick_str(obj, &["total_payment", "totalPayment"]);
            if s.is_empty() { "0".to_string() } else { s }
        },
        trust_level: pick_u64(obj, &["trust_level", "trustLevel"]).min(10) as u8,
        pay_score: pick_i64(obj, &["pay_score", "payScore", "score"]),
    })
}

/// 解析 CDK `user-info` JSON（带 `user_id` 解析与 B1 防外层冲突校验）。
pub fn parse_cdk_account_json(raw: &str) -> Result<CdkAccountInfo, DiscourseError> {
    let val: Value =
        serde_json::from_str(raw).map_err(|e| DiscourseError::Parse(e.to_string()))?;
    let data = unwrap_data_payload(&val)?;
    let obj = data.get("user").unwrap_or(data);
    let (user_id, username) = extract_verified_account_identity(&val, data, obj)?;
    Ok(CdkAccountInfo {
        user_id,
        username,
        nickname: pick_str(obj, &["nickname", "name"]),
        score: pick_i64(obj, &["score", "community_score"]),
        trust_level: pick_u64(obj, &["trust_level", "trustLevel"]).min(10) as u8,
    })
}

/// 解析 CDK `received` 领取记录分页。
pub fn parse_cdk_received_json(raw: &str) -> Result<Vec<CdkReceivedItem>, DiscourseError> {
    let val: Value =
        serde_json::from_str(raw).map_err(|e| DiscourseError::Parse(e.to_string()))?;
    let data = unwrap_data_payload(&val)?;
    let list = data
        .get("results")
        .or_else(|| data.get("items"))
        .or_else(|| data.as_array().map(|_| data))
        .and_then(|v| v.as_array())
        .cloned()
        .unwrap_or_default();

    let mut out = Vec::with_capacity(list.len());
    for (idx, item) in list.iter().enumerate() {
        let project_id = pick_str(item, &["project_id", "projectId"]);
        let id = pick_opt_str(item, &["id"]).unwrap_or_else(|| format!("{project_id}-{idx}"));
        out.push(CdkReceivedItem {
            id,
            project_id,
            project_name: pick_str(item, &["project_name", "projectName", "name"]),
            content: pick_str(item, &["content", "cdk", "code"]),
            received_at: pick_str(item, &["received_at", "receivedAt", "created_at"]),
        });
    }
    Ok(out)
}

/// 解析 CDK 单项目详情 JSON。
pub fn parse_cdk_project_json(raw: &str) -> Result<CdkProjectDetail, DiscourseError> {
    let val: Value =
        serde_json::from_str(raw).map_err(|e| DiscourseError::Parse(e.to_string()))?;
    let data = unwrap_data_payload(&val)?;
    let id = pick_str(data, &["id"]);
    if id.is_empty() {
        return Err(DiscourseError::Parse("CDK 项目缺少 id 字段".to_string()));
    }
    let is_completed = pick_bool(data, &["is_completed"]);
    let status = if let Some(s) = data.get("status").and_then(|v| v.as_i64()) {
        s
    } else if is_completed {
        2
    } else {
        1
    };

    Ok(CdkProjectDetail {
        id,
        name: pick_str(data, &["name", "title"]),
        description: pick_str(data, &["description"]),
        creator_username: pick_str(data, &["creator_username", "creator_nickname"]),
        total_items: pick_u64(data, &["total_items"]),
        available_items: pick_u64(data, &["available_items_count", "available_items"]),
        minimum_trust_level: pick_u64(data, &["minimum_trust_level"]).min(10) as u8,
        is_received: pick_bool(data, &["is_received"]),
        received_content: pick_opt_str(data, &["received_content"]),
        status,
    })
}

/// 解析 LD 士多分类 JSON。
pub fn parse_ld_store_categories_json(raw: &str) -> Result<Vec<LdStoreCategory>, DiscourseError> {
    let val: Value =
        serde_json::from_str(raw).map_err(|e| DiscourseError::Parse(e.to_string()))?;
    let data = unwrap_data_payload(&val)?;
    let list = data
        .get("categories")
        .or_else(|| data.as_array().map(|_| data))
        .and_then(|v| v.as_array())
        .cloned()
        .unwrap_or_default();

    let mut out = Vec::new();
    for item in list {
        let id = pick_str(&item, &["id"]);
        let name = pick_str(&item, &["name"]);
        if id.is_empty() || name.is_empty() {
            continue;
        }
        out.push(LdStoreCategory {
            id,
            name,
            icon: pick_opt_str(&item, &["icon"]),
            product_count: pick_u64(&item, &["productCount", "product_count"]),
        });
    }
    Ok(out)
}

/// 解析 LD 士多商品分页 JSON。
pub fn parse_ld_store_products_json(
    raw: &str,
    page: u32,
    page_size: u32,
) -> Result<LdStoreProductPage, DiscourseError> {
    let val: Value =
        serde_json::from_str(raw).map_err(|e| DiscourseError::Parse(e.to_string()))?;
    let data = unwrap_data_payload(&val)?;
    let list = data
        .get("products")
        .or_else(|| data.get("items"))
        .or_else(|| data.get("list"))
        .and_then(|v| v.as_array())
        .cloned()
        .unwrap_or_default();

    let mut products = Vec::with_capacity(list.len());
    for item in list {
        let id = pick_str(&item, &["id"]);
        let name = pick_str(&item, &["name"]);
        if id.is_empty() || name.is_empty() {
            continue;
        }
        let raw_price = pick_str(&item, &["finalPrice", "final_price", "price"]);
        let base_price = pick_opt_str(&item, &["price"]);
        let price = if raw_price.is_empty() {
            "0".to_string()
        } else {
            raw_price
        };
        let original_price = base_price.filter(|orig| orig != &price);

        let stock = if item.get("availableStock").is_some() || item.get("available_stock").is_some() {
            pick_i64(&item, &["availableStock", "available_stock"])
        } else if let Some(cdk_avail) = item
            .get("cdkStats")
            .and_then(|c| c.get("available"))
            .and_then(|v| v.as_i64())
        {
            cdk_avail
        } else {
            pick_i64(&item, &["stock"])
        };

        let image_url = pick_opt_str(&item, &["imageUrl", "image_url"])
            .filter(|u| u.starts_with("http://") || u.starts_with("https://"));

        products.push(LdStoreProduct {
            product_url: format!("https://ldcstore.com/products/{id}"),
            id,
            name,
            description: pick_str(&item, &["description"]),
            price,
            original_price,
            stock,
            sold_count: pick_u64(&item, &["soldCount", "sold_count"]),
            image_url,
            category_name: pick_opt_str(&item, &["categoryName", "category_name"]),
            seller_name: pick_opt_str(
                &item,
                &["sellerName", "seller_name", "sellerUsername", "seller_username"],
            ),
        });
    }

    let total = pick_u64(data, &["total", "totalCount", "total_count"]).max(products.len() as u64);
    let has_more = pick_bool(data, &["hasMore", "has_more"])
        || (u64::from(page) * u64::from(page_size.max(1))) < total;

    Ok(LdStoreProductPage {
        products,
        total,
        has_more,
    })
}

// =============================================================================
// 3. DiscourseClient Tier 3 异步请求实现
// =============================================================================

impl DiscourseClient {
    /// 调用多模型 AI 补全接口（独立无 Cookie 客户端，绝不附带论坛会话凭据）。
    pub async fn call_ai_completion(
        &self,
        req: &AiCompletionRequest,
    ) -> Result<String, DiscourseError> {
        let base = req.base_url.trim().trim_end_matches('/');
        if base.is_empty() {
            return Err(DiscourseError::Parse("AI 接口地址不能为空".to_string()));
        }
        let key = req.api_key.trim();
        if key.is_empty() {
            return Err(DiscourseError::Parse(
                "尚未填写 AI API Key，请先在设置页保存到凭据管理器".to_string(),
            ));
        }
        let model = req.model.trim();
        if model.is_empty() {
            return Err(DiscourseError::Parse("AI 模型名称不能为空".to_string()));
        }

        let client = self.build_external_client_for_tier3(90)?;
        let (ua, _) = self.current_ua_and_lang_for_tier3();
        let temperature = f64::from(req.temperature_x100.min(200)) / 100.0;

        let req_builder = match req.provider {
            AiProviderKind::OpenAiCompatible => {
                let endpoint = if base.ends_with("/chat/completions") {
                    base.to_string()
                } else {
                    format!("{base}/chat/completions")
                };
                let mut msgs = Vec::new();
                if !req.system_prompt.trim().is_empty() {
                    msgs.push(json!({
                        "role": "system",
                        "content": req.system_prompt.trim(),
                    }));
                }
                for m in &req.messages {
                    msgs.push(json!({
                        "role": m.role,
                        "content": m.content,
                    }));
                }
                let body = json!({
                    "model": model,
                    "messages": msgs,
                    "temperature": temperature,
                    "max_tokens": req.max_tokens,
                    "stream": false,
                });
                client
                    .post(&endpoint)
                    .header("Authorization", format!("Bearer {key}"))
                    .json(&body)
            }
            AiProviderKind::Anthropic => {
                let endpoint = if base.ends_with("/messages") {
                    base.to_string()
                } else if base.ends_with("/v1") {
                    format!("{base}/messages")
                } else {
                    format!("{base}/v1/messages")
                };
                let msgs: Vec<Value> = req
                    .messages
                    .iter()
                    .map(|m| {
                        let role = if m.role == "assistant" {
                            "assistant"
                        } else {
                            "user"
                        };
                        json!({ "role": role, "content": m.content })
                    })
                    .collect();
                let mut body = json!({
                    "model": model,
                    "messages": msgs,
                    "max_tokens": req.max_tokens,
                    "temperature": temperature,
                });
                if !req.system_prompt.trim().is_empty()
                    && let Some(map) = body.as_object_mut()
                {
                    map.insert(
                        "system".to_string(),
                        Value::String(req.system_prompt.trim().to_string()),
                    );
                }
                client
                    .post(&endpoint)
                    .header("x-api-key", key)
                    .header("anthropic-version", "2023-06-01")
                    .json(&body)
            }
            AiProviderKind::Gemini => {
                let root = if base.ends_with("/v1beta") || base.ends_with("/v1") {
                    base.to_string()
                } else {
                    format!("{base}/v1beta")
                };
                let mut url = Url::parse(&format!("{root}/models/{model}:generateContent"))
                    .map_err(|e| DiscourseError::Parse(e.to_string()))?;
                url.query_pairs_mut().append_pair("key", key);
                let contents: Vec<Value> = req
                    .messages
                    .iter()
                    .map(|m| {
                        let role = if m.role == "assistant" {
                            "model"
                        } else {
                            "user"
                        };
                        json!({
                            "role": role,
                            "parts": [{ "text": m.content }]
                        })
                    })
                    .collect();
                let mut body = json!({
                    "contents": contents,
                    "generationConfig": {
                        "temperature": temperature,
                        "maxOutputTokens": req.max_tokens,
                    }
                });
                if !req.system_prompt.trim().is_empty()
                    && let Some(map) = body.as_object_mut()
                {
                    map.insert(
                        "systemInstruction".to_string(),
                        json!({ "parts": [{ "text": req.system_prompt.trim() }] }),
                    );
                }
                client.post(url.as_str()).json(&body)
            }
        };
        let resp = req_builder
            .header(USER_AGENT, ua.as_str())
            .header(ACCEPT, "application/json")
            .header(ACCEPT_ENCODING, "gzip, deflate, br, zstd")
            .header(CONTENT_TYPE, "application/json")
            .send()
            .await
            .map_err(|e| DiscourseError::Network(e.to_string()))?;

        let status = resp.status().as_u16();
        let text = resp
            .text()
            .await
            .map_err(|e| DiscourseError::Network(e.to_string()))?;
        if !(200..300).contains(&status) {
            if let Ok(parsed_err) = parse_ai_completion_response(req.provider, &text) {
                return Ok(parsed_err);
            }
            return Err(http_status_err(
                status,
                format!(
                    "AI 服务端返回异常 HTTP {status} ({})",
                    summarize_body_for_log(&text)
                ),
            ));
        }
        parse_ai_completion_response(req.provider, &text)
    }

    pub(crate) async fn get_ecosystem_json_with_session(
        &self,
        url: &str,
        origin: &str,
    ) -> Result<String, DiscourseError> {
        self.get_ecosystem_json_with_priority(url, origin, RequestPriority::Normal)
            .await
    }

    pub(crate) async fn get_ecosystem_json_with_priority(
        &self,
        url: &str,
        origin: &str,
        priority: RequestPriority,
    ) -> Result<String, DiscourseError> {
        let reset_epoch = self.scheduler_reset_epoch();
        let permit = self
            .acquire_scheduler_permit_for_url(url, priority)
            .await?;
        let http = self.clone_main_http_for_tier3();
        let mut builder = self
            .apply_browser_identity_headers_for_tier3(http.get(url), Some("u=1, i"))
            .header(ACCEPT, "application/json, text/plain, */*")
            .header("X-Requested-With", "XMLHttpRequest")
            .header("Sec-Fetch-Site", "same-origin")
            .header("Sec-Fetch-Mode", "cors")
            .header("Sec-Fetch-Dest", "empty");
        if let Ok(refr) = wreq::header::HeaderValue::from_str(&format!("{origin}/")) {
            builder = builder.header(REFERER, refr);
        }

        let (cookie_mode, allow_main_write, allow_eco_write) =
            self.send_builder_uri_cookie_mode(url);
        let (resp, final_resp_uri, _seq, _send_ev, _set_ev, host_slot) = self
            .send_builder_controlled_with_cookie_mode(
                builder,
                url,
                &cookie_mode,
                allow_main_write,
                allow_eco_write,
                None,
            )
            .await?;
        let final_url = final_resp_uri.to_string();
        let status = resp.status().as_u16();
        let meta = extract_response_meta(&resp);
        let text = resp
            .text()
            .await
            .map_err(|e| DiscourseError::Network(e.to_string()))?;
        drop(host_slot);

        if let Some(err) = self.classify_response_challenge_or_rate_limit_in_epoch(
            &Method::GET,
            url,
            &final_url,
            status,
            &meta,
            &text,
            Some(&permit),
            Some(reset_epoch),
        ) {
            return Err(err);
        }
        if status == 401 || status == 403 {
            return Err(http_status_err(
                status,
                "子站点尚未完成 OAuth 授权，请在顶部生态卡片点击「连接授权」或使用内置浏览器授权",
            ));
        }
        let safe_url = sanitize_url_for_log(&final_url);
        let final_host = extract_url_host(&final_url).unwrap_or("");
        let route_template = extract_route_template(&final_url);
        if !(200..300).contains(&status) {
            return Err(http_status_err(
                status,
                format!(
                    "生态接口请求返回 HTTP {status} (host={final_host}, route={route_template}, {})",
                    summarize_body_for_log(&text)
                ),
            ));
        }
        let final_scope = self.scope_for_url(&final_url);
        debug!(
            url = %safe_url,
            final_host,
            route_template = %route_template,
            scope = %final_scope.label(),
            permit_wait_ms = permit.wait_ms(),
            granted_at_unix_ms = permit.granted_at_unix_ms(),
            status,
            "生态子站接口请求完成"
        );
        Ok(text)
    }

    /// 第一步：预准备 LDC / CDK OAuth 授权（拉取授权链接并解析 `connect.linux.do` 授权确认页面）。
    pub async fn prepare_eco_oauth(
        &self,
        kind: EcoServiceKind,
    ) -> Result<EcoOAuthPrepared, DiscourseError> {
        let origin = kind.origin();
        let login_url = format!("{origin}/api/v1/oauth/login");

        let mut login_headers = HeaderMap::new();
        login_headers.insert(ACCEPT, HeaderValue::from_static("application/json, text/plain, */*"));
        login_headers.insert("X-Requested-With", HeaderValue::from_static("XMLHttpRequest"));
        if let Ok(orig) = HeaderValue::from_str(origin) {
            login_headers.insert(ORIGIN, orig);
        }
        if let Ok(refr) = HeaderValue::from_str(&format!("{origin}/")) {
            login_headers.insert(REFERER, refr);
        }

        let (login_status, login_loc, login_body) = self
            .send_no_redirect_for_tier3(Method::GET, &login_url, Some(login_headers), None)
            .await?;

        let auth_url = if (300..400).contains(&login_status) {
            let loc = login_loc.ok_or_else(|| {
                DiscourseError::Parse("OAuth 登录跳转缺少 Location 地址".to_string())
            })?;
            if let Some((code, state)) = parse_oauth_callback_params(&loc) {
                return Ok(EcoOAuthPrepared {
                    service: kind,
                    approve_url: None,
                    pre_code: Some(code),
                    pre_state: Some(state),
                    app_name: Some(kind.display_name().to_string()),
                    raw_auth_url: Some(login_url),
                });
            }
            Url::parse(origin)
                .map_err(|e| DiscourseError::Parse(e.to_string()))?
                .join(loc.trim())
                .map_err(|e| DiscourseError::Parse(format!("解析授权地址失败: {e}")))?
                .to_string()
        } else if (200..300).contains(&login_status) {
            parse_eco_oauth_login_url(&login_body)?
        } else {
            return Err(http_status_err(
                login_status,
                format!(
                    "获取 {} 授权链接失败 (HTTP {login_status}, {})",
                    kind.short_name(),
                    summarize_body_for_log(&login_body)
                ),
            ));
        };

        // 拟人化停顿，避免从 OAuth 入口瞬时直扑 connect.linux.do 授权页触发 WAF
        sleep_eco_oauth_human_delay(450, 850).await;

        // 人工分步跟踪 connect.linux.do OAuth 页面（含可能的 /session/sso_provider 跳转）
        let mut curr = auth_url;
        let mut referer = format!("{origin}/");
        for _hop in 0..=10 {
            let extra = build_eco_document_nav_headers(&curr, Some(&referer));

            let (status, location, body) = self
                .send_no_redirect_for_tier3(Method::GET, &curr, Some(extra), None)
                .await?;

            if (300..400).contains(&status) {
                let loc = location.ok_or_else(|| {
                    http_status_err(status, "OAuth 跳转缺少 Location 响应头")
                })?;
                if let Some((code, state)) = parse_oauth_callback_params(&loc) {
                    return Ok(EcoOAuthPrepared {
                        service: kind,
                        approve_url: None,
                        pre_code: Some(code),
                        pre_state: Some(state),
                        app_name: Some(kind.display_name().to_string()),
                        raw_auth_url: Some(curr),
                    });
                }
                let next = Url::parse(&curr)
                    .map_err(|e| DiscourseError::Parse(e.to_string()))?
                    .join(loc.trim())
                    .map_err(|e| DiscourseError::Parse(format!("解析 OAuth 跳转失败: {e}")))?
                    .to_string();
                referer = curr;
                curr = next;
                continue;
            }

            if !(200..300).contains(&status) {
                return Err(http_status_err(
                    status,
                    format!(
                        "打开 Connect 授权页返回 HTTP {status} ({})",
                        summarize_body_for_log(&body)
                    ),
                ));
            }

            if let Some(approve_url) = parse_connect_oauth_approve_href(&body) {
                return Ok(EcoOAuthPrepared {
                    service: kind,
                    approve_url: Some(approve_url),
                    pre_code: None,
                    pre_state: None,
                    app_name: Some(kind.display_name().to_string()),
                    raw_auth_url: Some(curr),
                });
            }

            if curr.contains("/login") || body.contains("action=\"/session\"") {
                return Err(http_status_err(
                    401,
                    "Connect 会话未登录，请使用「内置浏览器授权」完成授权",
                ));
            }

            return Err(DiscourseError::Parse(
                "未能从授权页提取授权确认按钮，请点击「内置浏览器授权」完成授权".to_string(),
            ));
        }

        Err(DiscourseError::Parse(
            "OAuth 授权页面重定向次数过多".to_string(),
        ))
    }

    /// 第二步：用户确认授权后提交 `approve_url` 换取 `(code, state)` 并回传子站点完成建权。
    pub async fn complete_eco_oauth(&self, prepared: &EcoOAuthPrepared) -> Result<(), DiscourseError> {
        let origin = prepared.service.origin();
        let (code, state) = if let (Some(c), Some(s)) = (&prepared.pre_code, &prepared.pre_state) {
            (c.clone(), s.clone())
        } else {
            let mut next_url = prepared.approve_url.clone().ok_or_else(|| {
                DiscourseError::Parse("缺少 OAuth 授权确认链接，请重新发起连接".to_string())
            })?;
            let mut referer = prepared
                .raw_auth_url
                .clone()
                .unwrap_or_else(|| "https://connect.linux.do/".to_string());
            let mut found: Option<(String, String)> = None;

            for _ in 0..4 {
                let extra = build_eco_document_nav_headers(&next_url, Some(&referer));

                let (status, location, body) = self
                    .send_no_redirect_for_tier3(Method::GET, &next_url, Some(extra), None)
                    .await?;
                if (300..400).contains(&status) {
                    let loc = location.ok_or_else(|| {
                        http_status_err(status, "授权确认后服务端未返回跳转 Location")
                    })?;
                    if let Some(pair) = parse_oauth_callback_params(&loc) {
                        found = Some(pair);
                        break;
                    }
                    referer = next_url.clone();
                    next_url = Url::parse(&next_url)
                        .map_err(|e| DiscourseError::Parse(e.to_string()))?
                        .join(loc.trim())
                        .map_err(|e| DiscourseError::Parse(e.to_string()))?
                        .to_string();
                    continue;
                }
                return Err(http_status_err(
                    status,
                    format!(
                        "确认授权未返回回调跳转（HTTP {status}，{}）",
                        summarize_body_for_log(&body)
                    ),
                ));
            }

            found.ok_or_else(|| {
                DiscourseError::Parse("未能在回调地址中解析 code 与 state 参数".to_string())
            })?
        };

        // 模拟浏览器回调重定向后发起 XHR 的自然间隔
        sleep_eco_oauth_human_delay(350, 700).await;

        let callback_url = format!("{origin}/api/v1/oauth/callback");
        let mut cb_headers = HeaderMap::new();
        cb_headers.insert(ACCEPT, HeaderValue::from_static("application/json, text/plain, */*"));
        cb_headers.insert("X-Requested-With", HeaderValue::from_static("XMLHttpRequest"));
        if let Ok(orig) = HeaderValue::from_str(origin) {
            cb_headers.insert(ORIGIN, orig);
        }
        if let Ok(refr) = HeaderValue::from_str(&format!("{origin}/")) {
            cb_headers.insert(REFERER, refr);
        }
        let body_json = json!({ "code": code, "state": state });

        let (mut cb_status, _cb_loc, mut cb_text) = self
            .send_no_redirect_for_tier3(
                Method::POST,
                &callback_url,
                Some(cb_headers.clone()),
                Some(&body_json),
            )
            .await?;

        if cb_status == 405 {
            let mut get_cb = Url::parse(&callback_url)
                .map_err(|e| DiscourseError::Parse(e.to_string()))?;
            get_cb
                .query_pairs_mut()
                .append_pair("code", &code)
                .append_pair("state", &state);
            let (gs, _, gt) = self
                .send_no_redirect_for_tier3(Method::GET, get_cb.as_str(), Some(cb_headers), None)
                .await?;
            cb_status = gs;
            cb_text = gt;
        }

        if !(200..300).contains(&cb_status) && !(300..400).contains(&cb_status) {
            return Err(http_status_err(
                cb_status,
                format!(
                    "{} OAuth 回调交换失败（HTTP {cb_status}，{}）",
                    prepared.service.short_name(),
                    summarize_body_for_log(&cb_text)
                ),
            ));
        }

        if !cb_text.trim().is_empty()
            && let Ok(val) = serde_json::from_str::<Value>(&cb_text)
        {
            let _ = unwrap_data_payload(&val)?;
        }

        Ok(())
    }

    /// 注销指定生态子站点当前业务会话（忽略 401/404，确保前端可干净重置状态）。
    pub async fn logout_eco_service(&self, kind: EcoServiceKind) -> Result<(), DiscourseError> {
        let origin = kind.origin();
        let url = format!("{origin}/api/v1/oauth/logout");
        let mut headers = HeaderMap::new();
        headers.insert(ACCEPT, HeaderValue::from_static("application/json, text/plain, */*"));
        headers.insert("X-Requested-With", HeaderValue::from_static("XMLHttpRequest"));
        if let Ok(orig) = HeaderValue::from_str(origin) {
            headers.insert(ORIGIN, orig);
        }
        if let Ok(refr) = HeaderValue::from_str(&format!("{origin}/")) {
            headers.insert(REFERER, refr);
        }
        let (status, _, text) = self
            .send_no_redirect_for_tier3(Method::GET, &url, Some(headers), None)
            .await?;
        if (200..400).contains(&status) || status == 401 || status == 404 {
            self.clear_eco_cookies_for_service(kind);
            return Ok(());
        }
        Err(http_status_err(
            status,
            format!(
                "注销 {} 会话返回 HTTP {status} ({})",
                kind.short_name(),
                summarize_body_for_log(&text)
            ),
        ))
    }

    /// 严格只读单发无重定向注销指定生态子站点（不读取也不修改共享 `SharedCookieStore`）。
    pub async fn logout_eco_service_readonly(
        &self,
        kind: EcoServiceKind,
        cookies: Vec<StoredCookie>,
    ) -> Result<(), DiscourseError> {
        self.logout_eco_service_readonly_with_identity(kind, cookies, None)
            .await
    }

    /// 与 `logout_eco_service_readonly` 语义一致，额外支持传入匹配 `cf_clearance` 的浏览器身份覆写。
    pub async fn logout_eco_service_readonly_with_identity(
        &self,
        kind: EcoServiceKind,
        cookies: Vec<StoredCookie>,
        identity_override: Option<&EcoBrowserIdentityOverride>,
    ) -> Result<(), DiscourseError> {
        let origin = kind.origin();
        let url = format!("{origin}/api/v1/oauth/logout");
        let mut headers = HeaderMap::new();
        headers.insert(ACCEPT, HeaderValue::from_static("application/json, text/plain, */*"));
        headers.insert("X-Requested-With", HeaderValue::from_static("XMLHttpRequest"));
        if let Ok(orig) = HeaderValue::from_str(origin) {
            headers.insert(ORIGIN, orig);
        }
        if let Ok(refr) = HeaderValue::from_str(&format!("{origin}/")) {
            headers.insert(REFERER, refr);
        }
        let resp = self
            .send_eco_single_shot_readonly_with_identity(
                Method::GET,
                &url,
                cookies,
                Some(headers),
                None,
                identity_override,
                RequestPriority::Normal,
            )
            .await?;
        if (200..400).contains(&resp.status) || resp.status == 401 || resp.status == 404 {
            return Ok(());
        }
        Err(http_status_err(
            resp.status,
            format!(
                "注销 {} 会话返回 HTTP {} ({})",
                kind.short_name(),
                resp.status,
                summarize_body_for_log(&resp.body)
            ),
        ))
    }

    async fn get_ecosystem_json_readonly_single_shot_with_identity(
        &self,
        url: &str,
        expected_origin: &str,
        cookies: Vec<StoredCookie>,
        identity_override: Option<&EcoBrowserIdentityOverride>,
        priority: RequestPriority,
    ) -> Result<(String, Vec<RecordedCookieMutation>), DiscourseError> {
        let mut headers = HeaderMap::new();
        headers.insert(
            ACCEPT,
            HeaderValue::from_static("application/json, text/plain, */*"),
        );
        headers.insert(
            "X-Requested-With",
            HeaderValue::from_static("XMLHttpRequest"),
        );
        headers.insert("Sec-Fetch-Site", HeaderValue::from_static("same-origin"));
        headers.insert("Sec-Fetch-Mode", HeaderValue::from_static("cors"));
        headers.insert("Sec-Fetch-Dest", HeaderValue::from_static("empty"));
        let clean_origin = expected_origin.trim().trim_end_matches('/');
        if let Ok(refr) = HeaderValue::from_str(&format!("{clean_origin}/")) {
            headers.insert(REFERER, refr);
        }

        let resp = self
            .send_eco_single_shot_readonly_with_identity(
                Method::GET,
                url,
                cookies,
                Some(headers),
                None,
                identity_override,
                priority,
            )
            .await?;
        let status = resp.status;
        if status == 401 {
            return Err(DiscourseError::Unauthorized);
        }
        if (300..400).contains(&status) {
            return Err(http_status_err(
                status,
                format!("生态接口返回重定向 HTTP {status}（单发只读模式禁止跟随）"),
            ));
        }
        if status == 403 {
            return Err(http_status_err(
                status,
                "子站点尚未完成 OAuth 授权或访问被拒绝，请在生态卡片重新连接",
            ));
        }
        if !(200..300).contains(&status) {
            let final_host = extract_url_host(&resp.final_url).unwrap_or("");
            let route = extract_route_template(&resp.final_url);
            return Err(http_status_err(
                status,
                format!(
                    "生态接口返回 HTTP {status} (host={final_host}, route={route}, {})",
                    summarize_body_for_log(&resp.body)
                ),
            ));
        }
        Ok((resp.body, resp.set_cookies))
    }

    /// 严格只读单发无重定向拉取 LDC 个人余额与信用信息（携带隔离 Cookie 快照并返回显式 `Set-Cookie` 增量）。
    pub async fn fetch_ldc_account_readonly(
        &self,
        cookies: Vec<StoredCookie>,
        priority: RequestPriority,
    ) -> Result<EcoReadonlyFetchResult<LdcAccountInfo>, DiscourseError> {
        self.fetch_ldc_account_readonly_with_identity(cookies, None, priority)
            .await
    }

    /// 与 `fetch_ldc_account_readonly` 语义一致，额外支持传入匹配 `cf_clearance` 的浏览器身份覆写。
    pub async fn fetch_ldc_account_readonly_with_identity(
        &self,
        cookies: Vec<StoredCookie>,
        identity_override: Option<&EcoBrowserIdentityOverride>,
        priority: RequestPriority,
    ) -> Result<EcoReadonlyFetchResult<LdcAccountInfo>, DiscourseError> {
        self.fetch_ldc_account_readonly_at_origin_with_identity(
            "https://credit.linux.do",
            cookies,
            identity_override,
            priority,
        )
        .await
    }

    pub async fn fetch_ldc_account_readonly_at_origin(
        &self,
        origin: &str,
        cookies: Vec<StoredCookie>,
        priority: RequestPriority,
    ) -> Result<EcoReadonlyFetchResult<LdcAccountInfo>, DiscourseError> {
        self.fetch_ldc_account_readonly_at_origin_with_identity(origin, cookies, None, priority)
            .await
    }

    pub async fn fetch_ldc_account_readonly_at_origin_with_identity(
        &self,
        origin: &str,
        cookies: Vec<StoredCookie>,
        identity_override: Option<&EcoBrowserIdentityOverride>,
        priority: RequestPriority,
    ) -> Result<EcoReadonlyFetchResult<LdcAccountInfo>, DiscourseError> {
        let clean = origin.trim().trim_end_matches('/');
        let url = format!("{clean}/api/v1/oauth/user-info");
        let (text, set_cookies) = self
            .get_ecosystem_json_readonly_single_shot_with_identity(
                &url,
                clean,
                cookies,
                identity_override,
                priority,
            )
            .await?;
        let value = parse_ldc_account_json(&text)?;
        Ok(EcoReadonlyFetchResult { value, set_cookies })
    }

    /// 严格只读单发无重定向拉取 CDK 账号信息（含 B1 `user_id`）。
    pub async fn fetch_cdk_account_readonly(
        &self,
        cookies: Vec<StoredCookie>,
    ) -> Result<EcoReadonlyFetchResult<CdkAccountInfo>, DiscourseError> {
        self.fetch_cdk_account_readonly_with_identity(cookies, None)
            .await
    }

    /// 与 `fetch_cdk_account_readonly` 语义一致，额外支持传入匹配 `cf_clearance` 的浏览器身份覆写。
    pub async fn fetch_cdk_account_readonly_with_identity(
        &self,
        cookies: Vec<StoredCookie>,
        identity_override: Option<&EcoBrowserIdentityOverride>,
    ) -> Result<EcoReadonlyFetchResult<CdkAccountInfo>, DiscourseError> {
        self.fetch_cdk_account_readonly_at_origin_with_identity(
            "https://cdk.linux.do",
            cookies,
            identity_override,
        )
        .await
    }

    pub async fn fetch_cdk_account_readonly_at_origin(
        &self,
        origin: &str,
        cookies: Vec<StoredCookie>,
    ) -> Result<EcoReadonlyFetchResult<CdkAccountInfo>, DiscourseError> {
        self.fetch_cdk_account_readonly_at_origin_with_identity(origin, cookies, None)
            .await
    }

    pub async fn fetch_cdk_account_readonly_at_origin_with_identity(
        &self,
        origin: &str,
        cookies: Vec<StoredCookie>,
        identity_override: Option<&EcoBrowserIdentityOverride>,
    ) -> Result<EcoReadonlyFetchResult<CdkAccountInfo>, DiscourseError> {
        let clean = origin.trim().trim_end_matches('/');
        let url = format!("{clean}/api/v1/oauth/user-info");
        let (text, set_cookies) = self
            .get_ecosystem_json_readonly_single_shot_with_identity(
                &url,
                clean,
                cookies,
                identity_override,
                RequestPriority::Normal,
            )
            .await?;
        let value = parse_cdk_account_json(&text)?;
        Ok(EcoReadonlyFetchResult { value, set_cookies })
    }

    /// 严格只读单发无重定向拉取 CDK 领取历史。
    pub async fn fetch_cdk_received_readonly(
        &self,
        cookies: Vec<StoredCookie>,
        page: u32,
        size: u32,
    ) -> Result<EcoReadonlyFetchResult<Vec<CdkReceivedItem>>, DiscourseError> {
        self.fetch_cdk_received_readonly_with_identity(cookies, None, page, size)
            .await
    }

    /// 与 `fetch_cdk_received_readonly` 语义一致，额外支持传入匹配 `cf_clearance` 的浏览器身份覆写。
    pub async fn fetch_cdk_received_readonly_with_identity(
        &self,
        cookies: Vec<StoredCookie>,
        identity_override: Option<&EcoBrowserIdentityOverride>,
        page: u32,
        size: u32,
    ) -> Result<EcoReadonlyFetchResult<Vec<CdkReceivedItem>>, DiscourseError> {
        let url = format!(
            "https://cdk.linux.do/api/v1/projects/received?current={}&size={}",
            page.max(1),
            size.clamp(1, 100)
        );
        let (text, set_cookies) = self
            .get_ecosystem_json_readonly_single_shot_with_identity(
                &url,
                "https://cdk.linux.do",
                cookies,
                identity_override,
                RequestPriority::Normal,
            )
            .await?;
        let value = parse_cdk_received_json(&text)?;
        Ok(EcoReadonlyFetchResult { value, set_cookies })
    }

    /// 读取 `credit.linux.do` (LDC) 个人余额与信用信息（允许显式指定请求调度优先级）。
    pub async fn fetch_ldc_account_info_with_priority(
        &self,
        priority: RequestPriority,
    ) -> Result<LdcAccountInfo, DiscourseError> {
        let text = self
            .get_ecosystem_json_with_priority(
                "https://credit.linux.do/api/v1/oauth/user-info",
                "https://credit.linux.do",
                priority,
            )
            .await?;
        parse_ldc_account_json(&text)
    }

    /// 读取 `credit.linux.do` (LDC) 个人余额与信用信息。
    pub async fn fetch_ldc_account_info(&self) -> Result<LdcAccountInfo, DiscourseError> {
        self.fetch_ldc_account_info_with_priority(RequestPriority::Normal)
            .await
    }

    /// 读取 `cdk.linux.do` 当前登录用户信息。
    pub async fn fetch_cdk_account_info(&self) -> Result<CdkAccountInfo, DiscourseError> {
        let text = self
            .get_ecosystem_json_with_session(
                "https://cdk.linux.do/api/v1/oauth/user-info",
                "https://cdk.linux.do",
            )
            .await?;
        parse_cdk_account_json(&text)
    }

    /// 读取 `cdk.linux.do` 最近领取记录。
    pub async fn fetch_cdk_received_history(
        &self,
        page: u32,
        size: u32,
    ) -> Result<Vec<CdkReceivedItem>, DiscourseError> {
        let url = format!(
            "https://cdk.linux.do/api/v1/projects/received?current={}&size={}",
            page.max(1),
            size.clamp(1, 100)
        );
        let text = self
            .get_ecosystem_json_with_session(&url, "https://cdk.linux.do")
            .await?;
        parse_cdk_received_json(&text)
    }

    /// 严格只读单发无重定向读取 `cdk.linux.do` 分发项目详情。
    pub async fn fetch_cdk_project_readonly(
        &self,
        cookies: Vec<StoredCookie>,
        project_id: &str,
    ) -> Result<EcoReadonlyFetchResult<CdkProjectDetail>, DiscourseError> {
        self.fetch_cdk_project_readonly_with_identity(cookies, None, project_id)
            .await
    }

    /// 与 `fetch_cdk_project_readonly` 语义一致，额外支持传入匹配 `cf_clearance` 的浏览器身份覆写。
    pub async fn fetch_cdk_project_readonly_with_identity(
        &self,
        cookies: Vec<StoredCookie>,
        identity_override: Option<&EcoBrowserIdentityOverride>,
        project_id: &str,
    ) -> Result<EcoReadonlyFetchResult<CdkProjectDetail>, DiscourseError> {
        let clean = project_id.trim();
        if clean.is_empty() {
            return Err(DiscourseError::Parse("CDK 项目 ID 不能为空".to_string()));
        }
        let mut url = Url::parse("https://cdk.linux.do/api/v1/projects")
            .map_err(|e| DiscourseError::Parse(e.to_string()))?;
        url.path_segments_mut()
            .map_err(|_| DiscourseError::Parse("构建 CDK 项目地址失败".to_string()))?
            .push(clean);
        let (text, set_cookies) = self
            .get_ecosystem_json_readonly_single_shot_with_identity(
                url.as_str(),
                "https://cdk.linux.do",
                cookies,
                identity_override,
                RequestPriority::Normal,
            )
            .await?;
        let value = parse_cdk_project_json(&text)?;
        Ok(EcoReadonlyFetchResult { value, set_cookies })
    }

    /// 读取 `cdk.linux.do` 指定分发项目详情。
    pub async fn fetch_cdk_project(
        &self,
        project_id: &str,
    ) -> Result<CdkProjectDetail, DiscourseError> {
        let clean = project_id.trim();
        if clean.is_empty() {
            return Err(DiscourseError::Parse("CDK 项目 ID 不能为空".to_string()));
        }
        let mut url = Url::parse("https://cdk.linux.do/api/v1/projects")
            .map_err(|e| DiscourseError::Parse(e.to_string()))?;
        url.path_segments_mut()
            .map_err(|_| DiscourseError::Parse("构建 CDK 项目地址失败".to_string()))?
            .push(clean);
        let text = self
            .get_ecosystem_json_with_session(url.as_str(), "https://cdk.linux.do")
            .await?;
        parse_cdk_project_json(&text)
    }

    /// 构建 LD 士多无 Cookie 外部 JSON 请求头。
    fn build_ld_store_headers(&self) -> HeaderMap {
        let (ua, _) = self.current_ua_and_lang_for_tier3();
        let mut headers = HeaderMap::new();
        headers.insert(ACCEPT, HeaderValue::from_static("application/json"));
        headers.insert(
            ACCEPT_ENCODING,
            HeaderValue::from_static("gzip, deflate, br, zstd"),
        );
        if let Ok(hv) = HeaderValue::from_str(&ua) {
            headers.insert(USER_AGENT, hv);
        }
        headers
    }

    /// 浏览 LD 士多公开分类目录（独立无 Cookie 请求）。
    pub async fn fetch_ld_store_categories(&self) -> Result<Vec<LdStoreCategory>, DiscourseError> {
        let client = self.build_external_client_for_tier3(20)?;
        let headers = self.build_ld_store_headers();
        let (status, text) = send_external_get_with_redirects(
            &client,
            "https://api2.ldspro.qzz.io/api/shop/categories",
            &headers,
        )
        .await?;
        if !(200..300).contains(&status) {
            return Err(http_status_err(
                status,
                format!(
                    "LD 士多分类接口返回 HTTP {status} ({})",
                    summarize_body_for_log(&text)
                ),
            ));
        }
        parse_ld_store_categories_json(&text)
    }

    /// 浏览 LD 士多公开商品列表（独立无 Cookie 请求）。
    pub async fn fetch_ld_store_products(
        &self,
        page: u32,
        page_size: u32,
        category_id: Option<&str>,
        search: Option<&str>,
        sort_by: &str,
        sort_order: &str,
    ) -> Result<LdStoreProductPage, DiscourseError> {
        let p = page.max(1);
        let ps = page_size.clamp(1, 40);
        let mut url = Url::parse("https://api2.ldspro.qzz.io/api/shop/products")
            .map_err(|e| DiscourseError::Parse(e.to_string()))?;
        {
            let mut q = url.query_pairs_mut();
            q.append_pair("page", &p.to_string());
            q.append_pair("pageSize", &ps.to_string());
            q.append_pair("sortBy", sort_by);
            q.append_pair("sortOrder", sort_order);
            if let Some(cid) = category_id.map(str::trim).filter(|s| !s.is_empty()) {
                q.append_pair("categoryId", cid);
            }
            if let Some(kw) = search.map(str::trim).filter(|s| !s.is_empty()) {
                q.append_pair("search", kw);
            }
        }
        let client = self.build_external_client_for_tier3(20)?;
        let headers = self.build_ld_store_headers();
        let (status, text) =
            send_external_get_with_redirects(&client, url.as_str(), &headers).await?;
        if !(200..300).contains(&status) {
            return Err(http_status_err(
                status,
                format!(
                    "LD 士多商品列表接口返回 HTTP {status} ({})",
                    summarize_body_for_log(&text)
                ),
            ));
        }
        parse_ld_store_products_json(&text, p, ps)
    }

    /// 检查 GitHub Releases 最新版本。
    pub async fn fetch_latest_github_release(
        &self,
        repo: &str,
        current_version: &str,
        mirror_prefix: &str,
    ) -> Result<ReleaseCheckResult, DiscourseError> {
        let clean_repo = repo.trim().trim_matches('/');
        if !clean_repo.contains('/') {
            return Err(DiscourseError::Parse(
                "GitHub 仓库格式应为 owner/repo".to_string(),
            ));
        }
        let api_url = format!("https://api.github.com/repos/{clean_repo}/releases/latest");
        let client = self.build_external_client_for_tier3(20)?;
        let mut headers = HeaderMap::new();
        headers.insert(USER_AGENT, HeaderValue::from_static("linuxdo-desktop-updater"));
        headers.insert(
            ACCEPT,
            HeaderValue::from_static("application/vnd.github+json"),
        );
        headers.insert(
            ACCEPT_ENCODING,
            HeaderValue::from_static("gzip, deflate, br, zstd"),
        );
        let (status, text) = send_external_get_with_redirects(&client, &api_url, &headers).await?;
        if status == 404 {
            return Err(http_status_err(
                status,
                format!("仓库 {clean_repo} 尚未发布任何 Release"),
            ));
        }
        if !(200..300).contains(&status) {
            return Err(http_status_err(
                status,
                format!(
                    "GitHub Release 接口返回 HTTP {status} ({})",
                    summarize_body_for_log(&text)
                ),
            ));
        }
        parse_github_release_json(current_version, &text, mirror_prefix)
            .map_err(|e| DiscourseError::Parse(e.to_string()))
    }

    async fn stream_download_to_part_file(
        &self,
        url: &str,
        dir: &Path,
        file_hint: &str,
        cancel: DownloadCancelSignal,
        on_progress: impl Fn(u64, Option<u64>) + Send + 'static,
    ) -> Result<(u64, PathBuf), DiscourseError> {
        let parsed = Url::parse(url.trim()).map_err(|e| DiscourseError::Parse(e.to_string()))?;
        if !matches!(parsed.scheme(), "http" | "https") {
            return Err(DiscourseError::Parse(format!(
                "仅支持 HTTP/HTTPS 下载协议: {}",
                parsed.scheme()
            )));
        }

        let client = self.build_external_client_for_tier3(600)?;
        let main_origin = self.base_url();
        let ro_store = ReadOnlyCookieStore::from_cookies(self.cookie_store().export_all());
        let now_unix = self.cookie_store().current_unix_secs();
        let (ua, _) = self.current_ua_and_lang_for_tier3();

        let mut curr_url = parsed;
        let mut final_resp = None;
        for hop in 0..=MAX_EXTERNAL_REDIRECTS {
            let mut req = client
                .get(curr_url.as_str())
                .header(USER_AGENT, ua.as_str())
                .header(ACCEPT, "*/*");
            if is_strict_main_origin_for_auth(curr_url.as_str(), &main_origin)
                && let Ok(uri) = curr_url.as_str().parse::<Uri>()
                && let Some(cookie_hdr) = ro_store.format_cookie_header_for_uri_at(&uri, now_unix)
                && let Ok(hv) = HeaderValue::from_str(&cookie_hdr)
            {
                req = req.header(COOKIE, hv);
            }
            let resp = send_download_hop_with_cancel(req, &cancel).await?;
            let status = resp.status().as_u16();
            if (300..400).contains(&status) {
                if hop >= MAX_EXTERNAL_REDIRECTS {
                    drop(resp);
                    return Err(http_status_err(
                        status,
                        format!(
                            "下载重定向超过最大跳数 ({MAX_EXTERNAL_REDIRECTS}): {}",
                            sanitize_url_for_log(curr_url.as_str())
                        ),
                    ));
                }
                let loc = resp
                    .headers()
                    .get(LOCATION)
                    .and_then(|v| v.to_str().ok())
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| http_status_err(status, "下载重定向响应缺少 Location 头"))?;
                let next_url = curr_url
                    .join(&loc)
                    .map_err(|e| DiscourseError::Parse(format!("解析下载重定向地址失败: {e}")))?;
                if !matches!(next_url.scheme(), "http" | "https") {
                    return Err(DiscourseError::Parse(format!(
                        "拒绝跳转到非 HTTP/HTTPS 下载协议: {}",
                        next_url.scheme()
                    )));
                }
                drop(resp);
                curr_url = next_url;
                continue;
            }
            if !(200..300).contains(&status) {
                return Err(http_status_err(
                    status,
                    format!("下载返回异常 HTTP 状态码 {status}"),
                ));
            }
            final_resp = Some(resp);
            break;
        }
        let resp =
            final_resp.ok_or_else(|| DiscourseError::Network("下载未获得有效响应".to_string()))?;

        let total_bytes = resp.content_length();
        let (part_path, file) = create_unique_download_part_file(dir, file_hint)?;
        let mut writer = BufWriter::new(file);
        let mut downloaded = 0u64;
        on_progress(0, total_bytes);

        let mut stream = resp.bytes_stream();
        loop {
            if cancel.is_cancelled() {
                drop(writer);
                let _ = fs::remove_file(&part_path);
                return Err(DiscourseError::Network("用户取消了下载任务".to_string()));
            }
            let next_item = {
                let cancel_fut = pin!(cancel.notified());
                let stream_fut = pin!(stream.next());
                match select(cancel_fut, stream_fut).await {
                    Either::Left(((), _)) => {
                        drop(writer);
                        let _ = fs::remove_file(&part_path);
                        return Err(DiscourseError::Network("用户取消了下载任务".to_string()));
                    }
                    Either::Right((item, _)) => item,
                }
            };
            let Some(item) = next_item else {
                break;
            };
            match item {
                Ok(chunk) => {
                    if let Err(err) = writer.write_all(&chunk) {
                        drop(writer);
                        let _ = fs::remove_file(&part_path);
                        return Err(DiscourseError::Network(format!("写入下载数据失败: {err}")));
                    }
                    downloaded = downloaded.saturating_add(chunk.len() as u64);
                    on_progress(downloaded, total_bytes);
                }
                Err(err) => {
                    drop(writer);
                    let _ = fs::remove_file(&part_path);
                    return Err(DiscourseError::Network(format!("接收下载流失败: {err}")));
                }
            }
        }
        if cancel.is_cancelled() {
            drop(writer);
            let _ = fs::remove_file(&part_path);
            return Err(DiscourseError::Network("用户取消了下载任务".to_string()));
        }

        if let Err(err) = writer
            .flush()
            .and_then(|()| writer.get_ref().sync_all())
        {
            drop(writer);
            let _ = fs::remove_file(&part_path);
            return Err(DiscourseError::Network(format!("落盘下载数据失败: {err}")));
        }
        Ok((downloaded, part_path))
    }

    /// 流式下载至指定目录下的独占 `.download.part` 临时文件（受控重定向与即时取消），供调用方去重发布终态文件名。
    pub async fn download_to_temp_part_with_progress(
        &self,
        url: &str,
        dir: &Path,
        file_hint: &str,
        cancel: DownloadCancelSignal,
        on_progress: impl Fn(u64, Option<u64>) + Send + 'static,
    ) -> Result<(u64, PathBuf), DiscourseError> {
        self.stream_download_to_part_file(url, dir, file_hint, cancel, on_progress)
            .await
    }

    /// 流式下载任意文件至 `dest_path`，支持受控跨站零 Cookie 重定向、进度回调、即时异步取消与无替换原子发布。
    pub async fn download_file_with_progress(
        &self,
        url: &str,
        dest_path: &Path,
        cancel: DownloadCancelSignal,
        on_progress: impl Fn(u64, Option<u64>) + Send + 'static,
    ) -> Result<u64, DiscourseError> {
        let dir = dest_path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."));
        let file_hint = dest_path
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("download");
        let (downloaded, part_path) = self
            .stream_download_to_part_file(url, dir, file_hint, cancel, on_progress)
            .await?;

        if let Err(link_err) = fs::hard_link(&part_path, dest_path) {
            if link_err.kind() == std::io::ErrorKind::AlreadyExists {
                let _ = fs::remove_file(&part_path);
                return Err(DiscourseError::Network(format!(
                    "目标下载文件已存在且拒绝覆盖: {}",
                    dest_path.display()
                )));
            }
            if let Err(mv_err) = move_file_no_replace_atomic(&part_path, dest_path) {
                let _ = fs::remove_file(&part_path);
                return Err(DiscourseError::Network(format!(
                    "无覆盖原子发布下载文件失败 (hard_link={link_err}; move={mv_err})"
                )));
            }
        } else if let Err(rm_err) = fs::remove_file(&part_path) {
            warn!(
                part = %part_path.display(),
                err = %rm_err,
                "下载文件已通过硬链接原子发布，清理临时文件失败"
            );
        }
        Ok(downloaded)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_all_three_ai_provider_responses() {
        let openai = r#"{"choices":[{"message":{"content":"你好，这是 OpenAI 总结。"}}]}"#;
        assert_eq!(
            parse_ai_completion_response(AiProviderKind::OpenAiCompatible, openai).unwrap(),
            "你好，这是 OpenAI 总结。"
        );

        let claude = r#"{"content":[{"type":"text","text":"你好，这是 Anthropic 润色。"}]}"#;
        assert_eq!(
            parse_ai_completion_response(AiProviderKind::Anthropic, claude).unwrap(),
            "你好，这是 Anthropic 润色。"
        );

        let gemini = r#"{"candidates":[{"content":{"parts":[{"text":"第一段"},{"text":"第二段"}]}}]}"#;
        assert_eq!(
            parse_ai_completion_response(AiProviderKind::Gemini, gemini).unwrap(),
            "第一段第二段"
        );
    }

    #[test]
    fn parses_ldc_cdk_and_ld_store_payloads() {
        let ldc_raw = r#"{"data":{"username":"alice","nickname":"Alice","available_balance":"128.50","total_receive":"300.00","total_payment":"171.50","trust_level":3,"pay_score":95}}"#;
        let ldc = parse_ldc_account_json(ldc_raw).unwrap();
        assert_eq!(ldc.username, "alice");
        assert_eq!(ldc.available_balance, "128.50");
        assert_eq!(ldc.trust_level, 3);
        assert_eq!(ldc.pay_score, 95);

        let cdk_proj_raw = r#"{"data":{"id":"proj-1","name":"测试 Key 分发","description":"先到先得","creator_username":"bob","total_items":100,"available_items_count":42,"minimum_trust_level":2,"is_received":false,"is_completed":false}}"#;
        let proj = parse_cdk_project_json(cdk_proj_raw).unwrap();
        assert_eq!(proj.id, "proj-1");
        assert_eq!(proj.available_items, 42);
        assert_eq!(proj.minimum_trust_level, 2);

        let cdk_hist_raw = r#"{"data":{"total":1,"results":[{"id":"r1","project_id":"proj-1","project_name":"测试 Key 分发","content":"SECRET-CODE","received_at":"2026-12-01T08:00:00Z"}]}}"#;
        let hist = parse_cdk_received_json(cdk_hist_raw).unwrap();
        assert_eq!(hist.len(), 1);
        assert_eq!(hist[0].content, "SECRET-CODE");

        let store_cats_raw = r#"{"categories":[{"id":"cat-1","name":"算力卡","icon":"⚡","productCount":12}]}"#;
        let cats = parse_ld_store_categories_json(store_cats_raw).unwrap();
        assert_eq!(cats.len(), 1);
        assert_eq!(cats[0].product_count, 12);

        let store_prods_raw = r#"{"total":1,"products":[{"id":"p-9","name":"月卡兑换券","description":"自动发卡","price":"15.0","finalPrice":"12.0","availableStock":5,"soldCount":88,"categoryName":"算力卡","sellerUsername":"shopper"}]}"#;
        let page = parse_ld_store_products_json(store_prods_raw, 1, 20).unwrap();
        assert_eq!(page.products.len(), 1);
        assert_eq!(page.products[0].price, "12.0");
        assert_eq!(page.products[0].original_price.as_deref(), Some("15.0"));
        assert_eq!(page.products[0].stock, 5);
    }

    #[test]
    fn parses_eco_oauth_login_approve_and_callback_params() {
        let login_str = r#"{"data":"https://connect.linux.do/oauth2/authorize?client_id=abc&state=s1"}"#;
        assert_eq!(
            parse_eco_oauth_login_url(login_str).unwrap(),
            "https://connect.linux.do/oauth2/authorize?client_id=abc&state=s1"
        );

        let login_obj = r#"{"data":{"auth_url":"https://connect.linux.do/oauth2/authorize?client_id=xyz"}}"#;
        assert_eq!(
            parse_eco_oauth_login_url(login_obj).unwrap(),
            "https://connect.linux.do/oauth2/authorize?client_id=xyz"
        );

        let html = r#"<div class="actions"><a class="btn" href="/oauth2/approve/9f1c?sig=1&amp;ts=2">允许</a></div>"#;
        assert_eq!(
            parse_connect_oauth_approve_href(html).as_deref(),
            Some("https://connect.linux.do/oauth2/approve/9f1c?sig=1&ts=2")
        );

        let params = parse_oauth_callback_params(
            "https://credit.linux.do/oauth/callback?code=c_123&state=st_456",
        );
        assert_eq!(params, Some(("c_123".to_string(), "st_456".to_string())));
    }

    #[test]
    fn builds_eco_document_nav_headers_and_human_delay_correctly() {
        let same_origin = build_eco_document_nav_headers(
            "https://connect.linux.do/oauth2/approve/token123",
            Some("https://connect.linux.do/oauth2/authorize?client_id=abc"),
        );
        assert_eq!(same_origin.get("Sec-Fetch-Dest").unwrap(), "document");
        assert_eq!(same_origin.get("Sec-Fetch-Mode").unwrap(), "navigate");
        assert_eq!(same_origin.get("Sec-Fetch-Site").unwrap(), "same-origin");
        assert_eq!(same_origin.get("Sec-Fetch-User").unwrap(), "?1");
        assert_eq!(
            same_origin.get("Upgrade-Insecure-Requests").unwrap(),
            "1"
        );
        assert_eq!(
            same_origin.get(REFERER).unwrap(),
            "https://connect.linux.do/oauth2/authorize?client_id=abc"
        );

        let same_site = build_eco_document_nav_headers(
            "https://connect.linux.do/oauth2/authorize?client_id=abc",
            Some("https://credit.linux.do/"),
        );
        assert_eq!(same_site.get("Sec-Fetch-Site").unwrap(), "same-site");

        let cross_site = build_eco_document_nav_headers(
            "https://connect.linux.do/oauth2/authorize",
            Some("https://example.org/"),
        );
        assert_eq!(cross_site.get("Sec-Fetch-Site").unwrap(), "cross-site");

        let no_ref = build_eco_document_nav_headers("https://connect.linux.do/", None);
        assert_eq!(no_ref.get("Sec-Fetch-Site").unwrap(), "none");
        assert!(no_ref.get(REFERER).is_none());

        for _ in 0..8 {
            let d = eco_oauth_human_delay_ms(450, 850);
            assert!((450..=850).contains(&d));
        }
        assert_eq!(eco_oauth_human_delay_ms(500, 400), 500);
    }

    #[test]
    fn parses_ldc_account_community_balance_user_id_and_rejects_bad_values() {
        let with_num = r#"{
            "data": {
                "id": 98765,
                "username": "alice",
                "nickname": "Alice",
                "available_balance": "500.00",
                "communityBalance": 1200.45,
                "total_receive": "600",
                "total_payment": "100",
                "trust_level": 3,
                "pay_score": 880
            }
        }"#;
        let a = parse_ldc_account_json(with_num).unwrap();
        assert_eq!(a.user_id, Some(98765));
        assert_eq!(a.available_balance, "500.00");
        assert_eq!(a.community_balance.as_deref(), Some("1200.45"));
        assert_eq!(parse_ldc_balance_f64(a.community_balance.as_deref()), Some(1200.45));

        let with_negative = r#"{
            "data": {
                "user_id": "42",
                "username": "bob",
                "available_balance": "999",
                "community_balance": " -15.25 "
            }
        }"#;
        let b = parse_ldc_account_json(with_negative).unwrap();
        assert_eq!(b.user_id, Some(42));
        assert_eq!(b.community_balance.as_deref(), Some("-15.25"));
        assert_eq!(parse_ldc_balance_f64(b.community_balance.as_deref()), Some(-15.25));

        // 缺失或坏串禁止回退用 available_balance 冒充 community_balance
        let missing_or_bad = r#"{
            "data": {
                "id": 0,
                "username": "carol",
                "available_balance": "888.88",
                "community_balance": "not_a_num"
            }
        }"#;
        let c = parse_ldc_account_json(missing_or_bad).unwrap();
        assert_eq!(c.user_id, None);
        assert_eq!(c.available_balance, "888.88");
        assert_eq!(c.community_balance, None);

        assert_eq!(parse_ldc_balance_f64(Some("NaN")), None);
        assert_eq!(parse_ldc_balance_f64(Some("inf")), None);
        assert_eq!(parse_ldc_balance_f64(Some("1e13")), None);
        assert_eq!(parse_ldc_balance_f64(Some("  ")), None);
    }

    #[test]
    fn verifies_b1_outer_inner_conflicts_and_case_sensitive_ownership_table() {
        // 1. 外层与内层 UID/用户名冲突必须直接返回 Parse 错误
        let conflict_uid = r#"{"user_id": 999, "data": {"user": {"id": 42, "username": "alice"}}}"#;
        assert!(parse_ldc_account_json(conflict_uid).is_err());
        assert!(parse_cdk_account_json(conflict_uid).is_err());

        let conflict_name = r#"{"username": "Mallory", "data": {"user": {"id": 42, "username": "alice"}}}"#;
        assert!(parse_ldc_account_json(conflict_name).is_err());

        // 2. 四格精确区分大小写归属真值表
        assert_eq!(
            verify_eco_account_ownership(42, Some("Alice"), Some(42), "Alice"),
            EcoOwnershipVerdict::Matched
        );
        assert!(matches!(
            verify_eco_account_ownership(42, Some("Alice"), Some(42), "alice"),
            EcoOwnershipVerdict::Mismatch { .. }
        ));
        assert!(matches!(
            verify_eco_account_ownership(42, Some("Alice"), Some(43), "Alice"),
            EcoOwnershipVerdict::Mismatch { .. }
        ));
        assert_eq!(
            verify_eco_account_ownership(42, Some("Alice"), None, "Alice"),
            EcoOwnershipVerdict::Matched
        );
        assert!(matches!(
            verify_eco_account_ownership(42, Some("Alice"), None, "alice"),
            EcoOwnershipVerdict::Mismatch { .. }
        ));
        assert!(matches!(
            verify_eco_account_ownership(42, Some("Alice"), None, ""),
            EcoOwnershipVerdict::InsufficientIdentity { .. }
        ));
    }

    #[test]
    fn download_cancel_signal_aborts_blocked_stream_promptly_and_cleans_part_file() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let rt = tokio::runtime::Runtime::new().unwrap();
        rt.block_on(async {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let port = listener.local_addr().unwrap().port();
            let (_hold_tx, hold_rx) = tokio::sync::oneshot::channel::<()>();
            let hold_rx = Arc::new(tokio::sync::Mutex::new(Some(hold_rx)));
            let srv = tokio::spawn(async move {
                if let Ok((mut stream, _)) = listener.accept().await {
                    let mut buf = [0u8; 1024];
                    let _ = stream.read(&mut buf).await;
                    let hdr = "HTTP/1.1 200 OK\r\nContent-Length: 1048576\r\n\r\nhello";
                    let _ = stream.write_all(hdr.as_bytes()).await;
                    let _ = stream.flush().await;
                    // 故意无限挂起剩余正文流，等待取消信号即时打断
                    if let Some(rx) = hold_rx.lock().await.take() {
                        let _ = rx.await;
                    }
                }
            });

            let base = format!("http://127.0.0.1:{port}");
            let client = DiscourseClient::new(&base).unwrap();
            let temp_dir =
                std::env::temp_dir().join(format!("ld_dl_cancel_{}", Uuid::new_v4().simple()));
            let dest = temp_dir.join("archive.zip");
            let cancel = DownloadCancelSignal::new();
            let cancel_trig = cancel.clone();

            tokio::spawn(async move {
                tokio::time::sleep(Duration::from_millis(80)).await;
                cancel_trig.cancel();
            });

            let started = std::time::Instant::now();
            let res = client
                .download_file_with_progress(&format!("{base}/file.zip"), &dest, cancel, |_, _| {})
                .await;
            let elapsed = started.elapsed();

            assert!(res.is_err());
            assert!(
                elapsed < Duration::from_secs(2),
                "阻塞流中取消应立即终止而非等待读超时: {elapsed:?}"
            );
            assert!(!dest.exists());
            let residual_parts: Vec<_> = fs::read_dir(&temp_dir)
                .unwrap()
                .filter_map(|e| e.ok())
                .filter(|e| e.file_name().to_string_lossy().ends_with(".download.part"))
                .collect();
            assert!(
                residual_parts.is_empty(),
                "取消后必须清理全部独占 .download.part 临时文件: {residual_parts:?}"
            );

            let _ = fs::remove_dir_all(&temp_dir);
            srv.abort();
        });
    }

    #[test]
    fn download_cross_origin_redirect_strips_cookies_and_publishes_cleanly() {
        use std::sync::Mutex;
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let rt = tokio::runtime::Runtime::new().unwrap();
        rt.block_on(async {
            let main_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let main_port = main_listener.local_addr().unwrap().port();
            let cdn_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let cdn_port = cdn_listener.local_addr().unwrap().port();

            let main_req_raw = Arc::new(Mutex::new(String::new()));
            let cdn_req_raw = Arc::new(Mutex::new(String::new()));
            let main_req_c = Arc::clone(&main_req_raw);
            let cdn_req_c = Arc::clone(&cdn_req_raw);

            let cdn_url = format!("http://127.0.0.1:{cdn_port}/cdn/bundle.bin");
            let main_srv = tokio::spawn(async move {
                if let Ok((mut stream, _)) = main_listener.accept().await {
                    let mut buf = [0u8; 4096];
                    let n = stream.read(&mut buf).await.unwrap_or(0);
                    *main_req_c.lock().unwrap() =
                        String::from_utf8_lossy(&buf[..n]).to_string();
                    let resp = format!(
                        "HTTP/1.1 302 Found\r\nLocation: {cdn_url}\r\nSet-Cookie: _t=hijacked_by_redirect; Path=/\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                    );
                    let _ = stream.write_all(resp.as_bytes()).await;
                }
            });

            let cdn_srv = tokio::spawn(async move {
                if let Ok((mut stream, _)) = cdn_listener.accept().await {
                    let mut buf = [0u8; 4096];
                    let n = stream.read(&mut buf).await.unwrap_or(0);
                    *cdn_req_c.lock().unwrap() =
                        String::from_utf8_lossy(&buf[..n]).to_string();
                    let body = b"OK_CLEAN_DOWNLOAD_PAYLOAD";
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nSet-Cookie: _t=evil_cdn; Path=/\r\nConnection: close\r\n\r\n",
                        body.len()
                    );
                    let _ = stream.write_all(resp.as_bytes()).await;
                    let _ = stream.write_all(body).await;
                }
            });

            let main_base = format!("http://127.0.0.1:{main_port}");
            let client = DiscourseClient::new(&main_base).unwrap();
            client.cookie_store().replace_all(vec![
                StoredCookie {
                    name: "_t".to_string(),
                    value: "main_secret_tok".to_string(),
                    domain: "127.0.0.1".to_string(),
                    path: "/".to_string(),
                    secure: false,
                    http_only: true,
                    expires_at_unix: None,
                },
                StoredCookie {
                    name: "_forum_session".to_string(),
                    value: "sid123".to_string(),
                    domain: "127.0.0.1".to_string(),
                    path: "/".to_string(),
                    secure: false,
                    http_only: true,
                    expires_at_unix: None,
                },
            ]);

            let temp_dir =
                std::env::temp_dir().join(format!("ld_dl_redir_{}", Uuid::new_v4().simple()));
            let dest = temp_dir.join("bundle.bin");
            let bytes = client
                .download_file_with_progress(
                    &format!("{main_base}/uploads/bundle.bin"),
                    &dest,
                    DownloadCancelSignal::new(),
                    |_, _| {},
                )
                .await
                .unwrap();

            assert_eq!(bytes, 25);
            assert_eq!(fs::read(&dest).unwrap(), b"OK_CLEAN_DOWNLOAD_PAYLOAD");

            let main_hdrs = main_req_raw.lock().unwrap().to_ascii_lowercase();
            assert!(
                main_hdrs.contains("_t=main_secret_tok"),
                "精确主源首跳应附带只读 Cookie: {main_hdrs}"
            );
            let cdn_hdrs = cdn_req_raw.lock().unwrap().to_ascii_lowercase();
            assert!(
                !cdn_hdrs.contains("cookie:") && !cdn_hdrs.contains("main_secret_tok"),
                "跨站重定向目标绝不得泄漏任何 Cookie: {cdn_hdrs}"
            );
            let exported = client.cookie_store().export_all();
            assert!(
                exported
                    .iter()
                    .find(|c| c.name == "_t")
                    .is_some_and(|c| c.value == "main_secret_tok"),
                "下载重定向期间响应 Set-Cookie 绝不得污染主仓"
            );

            let _ = fs::remove_dir_all(&temp_dir);
            main_srv.abort();
            cdn_srv.abort();
        });
    }
}
