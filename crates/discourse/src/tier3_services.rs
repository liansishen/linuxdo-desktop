//! 第三梯队（Tier 3）扩展服务：
//! - 多模型 AI 助手客户端（OpenAI 兼容 / Anthropic / Gemini，不携带论坛 Cookie）
//! - Linux.do 生态接口（LDC 积分、CDK 分发项目与领取历史、LD 士多商城目录）
//! - GitHub Releases 自动更新检查与流式进度文件下载

use std::{
    fs::{self, File},
    io::{BufWriter, Write},
    path::Path,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use futures::StreamExt;
use linuxdo_core::{
    settings::AiProviderKind,
    updater::{ReleaseCheckResult, parse_github_release_json},
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tracing::debug;
use url::Url;
use wreq::{
    Method,
    header::{ACCEPT, CONTENT_TYPE, HeaderMap, HeaderValue, ORIGIN, REFERER, USER_AGENT},
};

use crate::{
    client::{
        DiscourseClient, extract_response_meta, extract_route_template, extract_url_host,
        sanitize_url_for_log,
    },
    error::DiscourseError,
    scheduler::RequestPriority,
};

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
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CdkAccountInfo {
    pub username: String,
    pub nickname: String,
    pub score: i64,
    pub trust_level: u8,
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

/// 解析 LDC `user-info` JSON。
pub fn parse_ldc_account_json(raw: &str) -> Result<LdcAccountInfo, DiscourseError> {
    let val: Value =
        serde_json::from_str(raw).map_err(|e| DiscourseError::Parse(e.to_string()))?;
    let data = unwrap_data_payload(&val)?;
    let obj = data.get("user").unwrap_or(data);
    Ok(LdcAccountInfo {
        user_id: Some(pick_u64(obj, &["id", "user_id", "userId", "linux_do_id"])).filter(|&id| id > 0),
        username: pick_str(obj, &["username", "user_name"]),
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

/// 解析 CDK `user-info` JSON。
pub fn parse_cdk_account_json(raw: &str) -> Result<CdkAccountInfo, DiscourseError> {
    let val: Value =
        serde_json::from_str(raw).map_err(|e| DiscourseError::Parse(e.to_string()))?;
    let data = unwrap_data_payload(&val)?;
    let obj = data.get("user").unwrap_or(data);
    Ok(CdkAccountInfo {
        username: pick_str(obj, &["username", "user_name"]),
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

        let client = self.build_external_client_for_tier3(90, false)?;
        let temperature = f64::from(req.temperature_x100.min(200)) / 100.0;

        let resp = match req.provider {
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
                    .header(CONTENT_TYPE, "application/json")
                    .json(&body)
                    .send()
                    .await
                    .map_err(|e| DiscourseError::Network(e.to_string()))?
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
                    .header(CONTENT_TYPE, "application/json")
                    .json(&body)
                    .send()
                    .await
                    .map_err(|e| DiscourseError::Network(e.to_string()))?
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
                client
                    .post(url.as_str())
                    .header(CONTENT_TYPE, "application/json")
                    .json(&body)
                    .send()
                    .await
                    .map_err(|e| DiscourseError::Network(e.to_string()))?
            }
        };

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
                text.chars().take(240).collect::<String>(),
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

        let resp = self
            .send_builder_with_cookie_scope(builder)
            .await
            .map_err(|e| DiscourseError::Network(e.to_string()))?;
        let final_url = resp.uri().to_string();
        let status = resp.status().as_u16();
        let meta = extract_response_meta(&resp);
        let text = resp
            .text()
            .await
            .map_err(|e| DiscourseError::Network(e.to_string()))?;

        if let Some(err) = self.classify_tier3_response(
            &Method::GET,
            url,
            &final_url,
            status,
            &meta,
            &text,
            Some(&permit),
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
        if !(200..300).contains(&status) {
            return Err(http_status_err(
                status,
                text.chars().take(200).collect::<String>(),
            ));
        }
        let final_host = extract_url_host(&final_url).unwrap_or("");
        let route_template = extract_route_template(&final_url);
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
                    "获取 {} 授权链接失败: {}",
                    kind.short_name(),
                    login_body.chars().take(160).collect::<String>()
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
                        "打开 Connect 授权页返回 HTTP {status}: {}",
                        body.chars().take(160).collect::<String>()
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
                        "确认授权未返回回调跳转（HTTP {status}）: {}",
                        body.chars().take(120).collect::<String>()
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
                    "{} OAuth 回调交换失败（HTTP {cb_status}）: {}",
                    prepared.service.short_name(),
                    cb_text.chars().take(160).collect::<String>()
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
            text.chars().take(160).collect::<String>(),
        ))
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

    /// 浏览 LD 士多公开分类目录（独立无 Cookie 请求）。
    pub async fn fetch_ld_store_categories(&self) -> Result<Vec<LdStoreCategory>, DiscourseError> {
        let client = self.build_external_client_for_tier3(20, false)?;
        let resp = client
            .get("https://api2.ldspro.qzz.io/api/shop/categories")
            .header(ACCEPT, "application/json")
            .send()
            .await
            .map_err(|e| DiscourseError::Network(e.to_string()))?;
        let status = resp.status().as_u16();
        let text = resp
            .text()
            .await
            .map_err(|e| DiscourseError::Network(e.to_string()))?;
        if !(200..300).contains(&status) {
            return Err(http_status_err(
                status,
                text.chars().take(200).collect::<String>(),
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
        let client = self.build_external_client_for_tier3(20, false)?;
        let resp = client
            .get(url.as_str())
            .header(ACCEPT, "application/json")
            .send()
            .await
            .map_err(|e| DiscourseError::Network(e.to_string()))?;
        let status = resp.status().as_u16();
        let text = resp
            .text()
            .await
            .map_err(|e| DiscourseError::Network(e.to_string()))?;
        if !(200..300).contains(&status) {
            return Err(http_status_err(
                status,
                text.chars().take(200).collect::<String>(),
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
        let client = self.build_external_client_for_tier3(20, false)?;
        let resp = client
            .get(&api_url)
            .header(USER_AGENT, "linuxdo-desktop-updater")
            .header(ACCEPT, "application/vnd.github+json")
            .send()
            .await
            .map_err(|e| DiscourseError::Network(e.to_string()))?;
        let status = resp.status().as_u16();
        let text = resp
            .text()
            .await
            .map_err(|e| DiscourseError::Network(e.to_string()))?;
        if status == 404 {
            return Err(http_status_err(
                status,
                format!("仓库 {clean_repo} 尚未发布任何 Release"),
            ));
        }
        if !(200..300).contains(&status) {
            return Err(http_status_err(
                status,
                text.chars().take(200).collect::<String>(),
            ));
        }
        parse_github_release_json(current_version, &text, mirror_prefix)
            .map_err(|e| DiscourseError::Parse(e.to_string()))
    }

    /// 流式下载任意文件至 `dest_path`，支持进度回调与原子取消。
    pub async fn download_file_with_progress(
        &self,
        url: &str,
        dest_path: &Path,
        cancel: Arc<AtomicBool>,
        on_progress: impl Fn(u64, Option<u64>) + Send + 'static,
    ) -> Result<u64, DiscourseError> {
        let parsed = Url::parse(url.trim()).map_err(|e| DiscourseError::Parse(e.to_string()))?;
        let base_url_now = self.base_url();
        let base_host = Url::parse(&base_url_now)
            .ok()
            .and_then(|u| u.host_str().map(str::to_ascii_lowercase));
        let url_host = parsed.host_str().map(str::to_ascii_lowercase);
        let with_cookies = matches!((base_host, url_host), (Some(a), Some(b)) if b == a || b.ends_with(&format!(".{a}")));

        if let Some(parent) = dest_path.parent() {
            fs::create_dir_all(parent)
                .map_err(|e| DiscourseError::Network(format!("创建下载目录失败: {e}")))?;
        }

        let client = self.build_external_client_for_tier3(600, with_cookies)?;
        let (ua, _) = self.current_ua_and_lang_for_tier3();
        let req = client
            .get(parsed.as_str())
            .header(USER_AGENT, ua);
        let resp = self
            .send_builder_with_cookie_scope(req)
            .await
            .map_err(|e| DiscourseError::Network(e.to_string()))?;

        let status = resp.status().as_u16();
        if !(200..300).contains(&status) {
            return Err(http_status_err(
                status,
                format!("下载返回异常 HTTP 状态码 {status}"),
            ));
        }
        let total_bytes = resp.content_length();
        let part_path = dest_path.with_extension("download.part");
        let file = File::create(&part_path)
            .map_err(|e| DiscourseError::Network(format!("创建临时下载文件失败: {e}")))?;
        let mut writer = BufWriter::new(file);
        let mut downloaded = 0u64;
        on_progress(0, total_bytes);

        let mut stream = resp.bytes_stream();
        while let Some(item) = stream.next().await {
            if cancel.load(Ordering::Relaxed) {
                drop(writer);
                let _ = fs::remove_file(&part_path);
                return Err(DiscourseError::Network("用户取消了下载任务".to_string()));
            }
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
        if cancel.load(Ordering::Relaxed) {
            drop(writer);
            let _ = fs::remove_file(&part_path);
            return Err(DiscourseError::Network("用户取消了下载任务".to_string()));
        }

        writer
            .flush()
            .map_err(|e| DiscourseError::Network(format!("刷新下载缓冲区失败: {e}")))?;
        drop(writer);
        fs::rename(&part_path, dest_path)
            .map_err(|e| DiscourseError::Network(format!("重命名下载文件失败: {e}")))?;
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
}
