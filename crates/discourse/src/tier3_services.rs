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
};

use futures::StreamExt;
use linuxdo_core::{
    settings::AiProviderKind,
    updater::{ReleaseCheckResult, parse_github_release_json},
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use url::Url;
use wreq::{
    Method,
    header::{ACCEPT, ACCEPT_LANGUAGE, CONTENT_TYPE, ORIGIN, REFERER, USER_AGENT},
};

use crate::{
    client::{DiscourseClient, extract_response_meta},
    error::DiscourseError,
};

fn http_status_err(status: u16, msg: impl Into<String>) -> DiscourseError {
    DiscourseError::HttpStatus {
        status,
        body_preview: msg.into(),
    }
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
    pub username: String,
    pub nickname: String,
    pub available_balance: String,
    pub total_receive: String,
    pub total_payment: String,
    pub trust_level: u8,
    pub pay_score: i64,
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
        username: pick_str(obj, &["username", "user_name"]),
        nickname: pick_str(obj, &["nickname", "name", "nick_name"]),
        available_balance: {
            let s = pick_str(obj, &["available_balance", "availableBalance", "balance"]);
            if s.is_empty() { "0".to_string() } else { s }
        },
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

    async fn get_ecosystem_json_with_session(
        &self,
        url: &str,
        origin: &str,
    ) -> Result<String, DiscourseError> {
        let http = self.clone_main_http_for_tier3();
        let (ua, lang) = self.current_ua_and_lang_for_tier3();
        let mut builder = http
            .get(url)
            .header(USER_AGENT, ua)
            .header(ACCEPT, "application/json, text/plain, */*")
            .header(ACCEPT_LANGUAGE, lang)
            .header("X-Requested-With", "XMLHttpRequest");
        if let Ok(orig) = wreq::header::HeaderValue::from_str(origin) {
            builder = builder.header(ORIGIN, orig);
        }
        if let Ok(refr) = wreq::header::HeaderValue::from_str(&format!("{origin}/")) {
            builder = builder.header(REFERER, refr);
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

        if let Some(err) = self.check_tier3_cf_challenge(
            &Method::GET,
            url,
            status,
            cf_mitigated.as_deref(),
            content_type.as_deref(),
            retry_after,
            &text,
        ) {
            return Err(err);
        }
        if status == 401 || status == 403 {
            return Err(http_status_err(
                status,
                "子站点尚未完成 OAuth 授权，请点「内置浏览器打开授权」后重试",
            ));
        }
        if !(200..300).contains(&status) {
            return Err(http_status_err(
                status,
                text.chars().take(200).collect::<String>(),
            ));
        }
        Ok(text)
    }

    /// 读取 `credit.linux.do` (LDC) 个人余额与信用信息。
    pub async fn fetch_ldc_account_info(&self) -> Result<LdcAccountInfo, DiscourseError> {
        let text = self
            .get_ecosystem_json_with_session(
                "https://credit.linux.do/api/v1/oauth/user-info",
                "https://credit.linux.do",
            )
            .await?;
        parse_ldc_account_json(&text)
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
        let base_host = Url::parse(self.base_url())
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
        let resp = client
            .get(parsed.as_str())
            .header(USER_AGENT, ua)
            .send()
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
}
