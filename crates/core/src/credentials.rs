//! Windows 凭据管理器持久会话读写与核心 Cookie 过滤。

use anyhow::{Context, Result, bail};
use keyring::Entry;
use serde::{Deserialize, Serialize};
use tracing::warn;

use crate::site::ForumSite;

const KEYRING_SERVICE: &str = "linuxdo-desktop";
const KEYRING_ACCOUNT: &str = "linux.do";

/// Windows Credential Manager 单条 `CredentialBlob` 常见安全上限约为 2560 字节，
/// UTF-8 序列化 JSON 保留安全余量控制在 2400 字节内。
pub const MAX_CREDENTIAL_JSON_BYTES: usize = 2400;

/// 用于维持登录态与 Cloudflare 通行的核心 Cookie 白名单。
const ESSENTIAL_COOKIE_NAMES: &[&str] = &[
    "_t",
    "cf_clearance",
    "_forum_session",
    "__cf_bm",
    "cf_use_ob",
];

/// 单条持久化 Cookie 数据结构。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StoredCookie {
    pub name: String,
    pub value: String,
    pub domain: String,
    pub path: String,
    pub secure: bool,
    pub http_only: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_at_unix: Option<i64>,
}

/// 保存在 Windows 凭据管理器中的站点会话。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PersistedSession {
    pub site_origin: String,
    pub username: Option<String>,
    pub user_agent: String,
    pub csrf_token: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub accept_language: Option<String>,
    pub cookies: Vec<StoredCookie>,
}

/// 判断 Cookie 名称是否属于登录态与过盾必需的核心 Cookie。
pub fn is_essential_cookie_name(name: &str) -> bool {
    ESSENTIAL_COOKIE_NAMES
        .iter()
        .any(|essential| essential.eq_ignore_ascii_case(name))
}

/// 过滤出登录与过盾必需的核心 Cookie（同名保留最后一条并按优先级排序）。
pub fn filter_essential_cookies(cookies: &[StoredCookie]) -> Vec<StoredCookie> {
    let mut selected: Vec<StoredCookie> = Vec::new();
    for cookie in cookies {
        if !is_essential_cookie_name(&cookie.name) || cookie.value.is_empty() {
            continue;
        }
        if let Some(pos) = selected
            .iter()
            .position(|existing| existing.name.eq_ignore_ascii_case(&cookie.name))
        {
            selected[pos] = cookie.clone();
        } else {
            selected.push(cookie.clone());
        }
    }
    selected.sort_by_key(|c| {
        ESSENTIAL_COOKIE_NAMES
            .iter()
            .position(|name| name.eq_ignore_ascii_case(&c.name))
            .unwrap_or(usize::MAX)
    });
    selected
}

/// 构建受 Windows 凭据管理器体积约束的紧凑会话快照。
///
/// 会主动剥离可随时重新获取的 `csrf_token`，若加入全部核心 Cookie 后仍超过 `MAX_CREDENTIAL_JSON_BYTES`，
/// 会按重要性裁剪低优先 Cookie（保留 `_t` 与 `cf_clearance`），确保不会因凭据超限导致写入失败。
pub fn compact_session_for_storage(session: &PersistedSession) -> Result<String> {
    let mut compact = session.clone();
    compact.csrf_token = None;
    compact.cookies = filter_essential_cookies(&session.cookies);

    let mut json = serde_json::to_string(&compact).context("序列化持久化会话失败")?;
    if json.len() <= MAX_CREDENTIAL_JSON_BYTES {
        return Ok(json);
    }

    warn!(
        size = json.len(),
        limit = MAX_CREDENTIAL_JSON_BYTES,
        "完整核心 Cookie 序列化体积接近 Windows 凭据管理器上限，尝试裁剪次要 Cookie"
    );

    // 若仍偏大，依次剔除非关键 Cookie，优先保住 `_t` 与 `cf_clearance`
    compact
        .cookies
        .retain(|c| c.name == "_t" || c.name == "cf_clearance" || c.name == "_forum_session");
    json = serde_json::to_string(&compact).context("序列化精简会话失败")?;

    if json.len() > MAX_CREDENTIAL_JSON_BYTES {
        compact
            .cookies
            .retain(|c| c.name == "_t" || c.name == "cf_clearance");
        json = serde_json::to_string(&compact).context("序列化核心凭据失败")?;
    }

    if json.len() > MAX_CREDENTIAL_JSON_BYTES {
        bail!(
            "会话凭据体积（{} 字节）超出 Windows 凭据管理器安全上限（{} 字节）",
            json.len(),
            MAX_CREDENTIAL_JSON_BYTES
        );
    }

    Ok(json)
}

/// 解码 Windows 凭据管理器中的会话字节流（同时兼容新版 UTF-8 原始字节与旧版 UTF-16LE 文本）。
pub fn decode_session_bytes(bytes: &[u8]) -> Result<Option<PersistedSession>> {
    if bytes.is_empty() {
        return Ok(None);
    }

    if let Ok(text) = std::str::from_utf8(bytes) {
        if text.trim().is_empty() {
            return Ok(None);
        }
        if let Ok(session) = serde_json::from_str::<PersistedSession>(text) {
            return Ok(Some(session));
        }
    }

    if bytes.len().is_multiple_of(2) {
        let utf16: Vec<u16> = bytes
            .as_chunks::<2>()
            .0
            .iter()
            .map(|&pair| u16::from_le_bytes(pair))
            .collect();
        if let Ok(text) = String::from_utf16(&utf16) {
            if text.trim().is_empty() {
                return Ok(None);
            }
            if let Ok(session) = serde_json::from_str::<PersistedSession>(&text) {
                return Ok(Some(session));
            }
        }
    }

    bail!("解析 Windows 凭据管理器中的会话数据失败（既不是有效 UTF-8 也非有效 UTF-16LE 会话 JSON）")
}

/// 返回指定社区站在 Windows 凭据管理器中的主会话键名（保持 LINUX DO 默认键 `linux.do` 向后兼容）。
pub fn site_session_keyring_key(site: ForumSite) -> &'static str {
    match site {
        ForumSite::LinuxDo => KEYRING_ACCOUNT,
        ForumSite::IdcFlare => "idcflare.com",
    }
}

/// 构建指定用户与站点对应的 Windows 凭据子槽键名（统一规范为小写避免大小写冲突）。
pub fn account_keyring_key_for_site(site: ForumSite, username: &str) -> String {
    let lower = username.trim().to_ascii_lowercase();
    match site {
        ForumSite::LinuxDo => format!("account:{lower}"),
        ForumSite::IdcFlare => format!("site:{}:account:{lower}", site.id()),
    }
}

/// 构建默认站点指定用户对应的 Windows 凭据子槽键名。
pub fn account_keyring_key(username: &str) -> String {
    account_keyring_key_for_site(ForumSite::LinuxDo, username)
}

fn load_session_for_key(account_key: &str) -> Result<Option<PersistedSession>> {
    let entry = Entry::new(KEYRING_SERVICE, account_key)
        .context("初始化 Windows 凭据管理器条目失败")?;
    match entry.get_secret() {
        Ok(bytes) => decode_session_bytes(&bytes),
        Err(keyring::Error::NoEntry) => Ok(None),
        Err(err) => Err(err).context("读取 Windows 凭据管理器会话失败"),
    }
}

fn save_session_for_key(account_key: &str, session: &PersistedSession) -> Result<()> {
    let payload = compact_session_for_storage(session)?;
    let entry = Entry::new(KEYRING_SERVICE, account_key)
        .context("初始化 Windows 凭据管理器条目失败")?;
    entry
        .set_secret(payload.as_bytes())
        .context("写入会话至 Windows 凭据管理器失败")?;
    Ok(())
}

fn clear_session_for_key(account_key: &str) -> Result<()> {
    let entry = Entry::new(KEYRING_SERVICE, account_key)
        .context("初始化 Windows 凭据管理器条目失败")?;
    match entry.delete_credential() {
        Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
        Err(err) => Err(err).context("清除 Windows 凭据管理器会话失败"),
    }
}

/// 按指定站点从 Windows 凭据管理器读取已保存的主会话；未登录或未存储时返回 `Ok(None)`。
pub fn load_session_for_site(site: ForumSite) -> Result<Option<PersistedSession>> {
    load_session_for_key(site_session_keyring_key(site))
}

/// 按指定站点将主会话核心凭据保存至 Windows 凭据管理器。
pub fn save_session_for_site(site: ForumSite, session: &PersistedSession) -> Result<()> {
    save_session_for_key(site_session_keyring_key(site), session)
}

/// 按指定站点从 Windows 凭据管理器清除主会话；本来无记录时视作成功。
pub fn clear_session_for_site(site: ForumSite) -> Result<()> {
    clear_session_for_key(site_session_keyring_key(site))
}

/// 从 Windows 凭据管理器读取已保存的默认主会话；未登录或未存储时返回 `Ok(None)`。
pub fn load_session() -> Result<Option<PersistedSession>> {
    load_session_for_site(ForumSite::LinuxDo)
}

/// 将默认会话核心凭据保存至 Windows 凭据管理器（写入原始 UTF-8 字节，避免 UTF-16LE 体积翻倍）。
pub fn save_session(session: &PersistedSession) -> Result<()> {
    save_session_for_site(ForumSite::LinuxDo, session)
}

/// 从 Windows 凭据管理器清除已保存的默认主会话；本来无记录时视作成功。
pub fn clear_session() -> Result<()> {
    clear_session_for_site(ForumSite::LinuxDo)
}

/// 按指定站点读取多账号槽位的持久化会话。
pub fn load_account_session_for_site(
    site: ForumSite,
    username: &str,
) -> Result<Option<PersistedSession>> {
    let key = account_keyring_key_for_site(site, username);
    load_session_for_key(&key)
}

/// 按指定站点保存多账号槽位的持久化会话。
pub fn save_account_session_for_site(
    site: ForumSite,
    username: &str,
    session: &PersistedSession,
) -> Result<()> {
    let key = account_keyring_key_for_site(site, username);
    save_session_for_key(&key, session)
}

/// 按指定站点删除多账号槽位在 Windows 凭据管理器中的记录。
pub fn delete_account_session_for_site(site: ForumSite, username: &str) -> Result<()> {
    let key = account_keyring_key_for_site(site, username);
    clear_session_for_key(&key)
}

/// 读取指定多账号槽位的持久化会话。
pub fn load_account_session(username: &str) -> Result<Option<PersistedSession>> {
    load_account_session_for_site(ForumSite::LinuxDo, username)
}

/// 保存指定多账号槽位的持久化会话。
pub fn save_account_session(username: &str, session: &PersistedSession) -> Result<()> {
    save_account_session_for_site(ForumSite::LinuxDo, username, session)
}

/// 删除指定多账号槽位在 Windows 凭据管理器中的记录。
pub fn delete_account_session(username: &str) -> Result<()> {
    delete_account_session_for_site(ForumSite::LinuxDo, username)
}

/// 将任意命名敏感密钥（如 AI API Key）写入 Windows 凭据管理器。
pub fn save_named_secret(account: &str, value: &str) -> Result<()> {
    let key = account.trim();
    if key.is_empty() {
        bail!("凭据键名不能为空");
    }
    let entry = Entry::new(KEYRING_SERVICE, key)
        .context("初始化 Windows 凭据管理器条目失败")?;
    entry
        .set_secret(value.as_bytes())
        .context("写入密钥至 Windows 凭据管理器失败")?;
    Ok(())
}

/// 从 Windows 凭据管理器读取命名敏感密钥；不存在时返回 `Ok(None)`。
pub fn load_named_secret(account: &str) -> Result<Option<String>> {
    let key = account.trim();
    if key.is_empty() {
        return Ok(None);
    }
    let entry = Entry::new(KEYRING_SERVICE, key)
        .context("初始化 Windows 凭据管理器条目失败")?;
    match entry.get_secret() {
        Ok(bytes) => {
            if bytes.is_empty() {
                return Ok(None);
            }
            let text = String::from_utf8(bytes).context("凭据内容不是有效 UTF-8 文本")?;
            let trimmed = text.trim();
            if trimmed.is_empty() {
                Ok(None)
            } else {
                Ok(Some(trimmed.to_string()))
            }
        }
        Err(keyring::Error::NoEntry) => Ok(None),
        Err(err) => Err(err).context("读取 Windows 凭据管理器密钥失败"),
    }
}

/// 从 Windows 凭据管理器删除指定命名密钥；记录不存在时视作成功。
pub fn delete_named_secret(account: &str) -> Result<()> {
    let key = account.trim();
    if key.is_empty() {
        return Ok(());
    }
    clear_session_for_key(key)
}

const ECO_COOKIES_SECRET_KEY: &str = "eco:cookies";
pub const ECO_CONNECT_SECRET_KEY: &str = "eco:cookies:connect";
pub const ECO_CREDIT_SECRET_KEY: &str = "eco:cookies:credit";
pub const ECO_CDK_SECRET_KEY: &str = "eco:cookies:cdk";
const ECO_SLOT_KEYS: [&str; 3] = [
    ECO_CONNECT_SECRET_KEY,
    ECO_CREDIT_SECRET_KEY,
    ECO_CDK_SECRET_KEY,
];

fn bare_cookie_name(name: &str) -> String {
    let mut s = name.trim().to_ascii_lowercase();
    loop {
        if let Some(rest) = s.strip_prefix("__secure-") {
            s = rest.to_string();
        } else if let Some(rest) = s.strip_prefix("__host-") {
            s = rest.to_string();
        } else {
            break;
        }
    }
    s
}

/// 判断域是否属于 Linux.do 生态关联站点（`connect.linux.do` / `credit.linux.do` / `cdk.linux.do`）。
pub fn is_eco_cookie_domain(domain: &str) -> bool {
    eco_slot_key_for_domain(domain).is_some()
}

fn eco_slot_key_for_domain(domain: &str) -> Option<&'static str> {
    let clean = domain.trim().trim_start_matches('.').to_ascii_lowercase();
    if clean == "connect.linux.do" || clean.ends_with(".connect.linux.do") {
        Some(ECO_CONNECT_SECRET_KEY)
    } else if clean == "credit.linux.do" || clean.ends_with(".credit.linux.do") {
        Some(ECO_CREDIT_SECRET_KEY)
    } else if clean == "cdk.linux.do" || clean.ends_with(".cdk.linux.do") {
        Some(ECO_CDK_SECRET_KEY)
    } else {
        None
    }
}

/// 按「知名生态会话 Cookie 名称 + 子站域名」双重归类生态槽位，防止父域 `.linux.do` 上签发的生态 Cookie 重启丢失。
pub fn eco_slot_key_for_cookie(name: &str, domain: &str) -> Option<&'static str> {
    let dom = domain.trim().trim_start_matches('.').to_ascii_lowercase();
    if dom == "linux.do" || dom.ends_with(".linux.do") {
        let bare = bare_cookie_name(name);
        if bare == "linux_do_credit_session_id"
            || bare.contains("credit_session")
            || bare.contains("ldc_session")
        {
            return Some(ECO_CREDIT_SECRET_KEY);
        }
        if bare == "linux_do_cdk_session_id" || bare.contains("cdk_session") {
            return Some(ECO_CDK_SECRET_KEY);
        }
        if bare == "auth.session-token"
            || bare == "next-auth.session-token"
            || bare.contains("connect_session")
        {
            return Some(ECO_CONNECT_SECRET_KEY);
        }
    }
    eco_slot_key_for_domain(domain)
}

/// 判断单条 Cookie 是否属于需要保留并跨重启持久化的生态子站凭据。
pub fn is_eco_cookie(cookie: &StoredCookie) -> bool {
    eco_slot_key_for_cookie(&cookie.name, &cookie.domain).is_some()
}

fn is_tracking_cookie_name(name: &str) -> bool {
    let lower = name.trim().to_ascii_lowercase();
    lower.starts_with("_ga")
        || lower.starts_with("_gid")
        || lower.starts_with("_gat")
        || lower.starts_with("__utm")
        || lower.starts_with("_ym_")
        || lower.starts_with("hm_lvt_")
        || lower.starts_with("hm_lpvt_")
}

fn eco_cookie_priority(cookie: &StoredCookie) -> u8 {
    let lower = cookie.name.trim().to_ascii_lowercase();
    let bare = bare_cookie_name(&cookie.name);
    if matches!(
        lower.as_str(),
        "cf_clearance"
            | "_t"
            | "_forum_session"
            | "linux_do_credit_session_id"
            | "linux_do_cdk_session_id"
            | "auth.session-token"
            | "__secure-auth.session-token"
            | "next-auth.session-token"
    ) || matches!(
        bare.as_str(),
        "linux_do_credit_session_id"
            | "linux_do_cdk_session_id"
            | "auth.session-token"
            | "next-auth.session-token"
    ) {
        return 0;
    }
    let has_auth_kw = lower.contains("session")
        || lower.contains("token")
        || lower.contains("auth")
        || lower.contains("jwt")
        || lower.contains("sid")
        || lower.contains("connect")
        || lower.contains("ldc")
        || lower.contains("cdk");
    if cookie.http_only && has_auth_kw {
        return 1;
    }
    if cookie.http_only {
        return 2;
    }
    if has_auth_kw {
        return 3;
    }
    if matches!(lower.as_str(), "__cf_bm" | "cf_use_ob") {
        return 5;
    }
    4
}

fn push_dedup_latest_eco_cookie(target: &mut Vec<StoredCookie>, cookie: StoredCookie) {
    let key_name = cookie.name.trim().to_ascii_lowercase();
    let key_dom = cookie
        .domain
        .trim()
        .trim_start_matches('.')
        .to_ascii_lowercase();
    if let Some(pos) = target.iter().position(|existing| {
        existing.name.trim().eq_ignore_ascii_case(&key_name)
            && existing
                .domain
                .trim()
                .trim_start_matches('.')
                .eq_ignore_ascii_case(&key_dom)
    }) {
        target[pos] = cookie;
    } else {
        target.push(cookie);
    }
}

/// 将单生态子站的 Cookie 集合清洗、去重并裁剪至 Windows 凭据管理器安全上限以内。
pub fn compact_eco_cookies_for_slot(cookies: &[StoredCookie]) -> Result<Option<String>> {
    let mut deduped = Vec::new();
    for c in cookies {
        if c.value.trim().is_empty() || is_tracking_cookie_name(&c.name) {
            continue;
        }
        push_dedup_latest_eco_cookie(&mut deduped, c.clone());
    }
    if deduped.is_empty() {
        return Ok(None);
    }

    let full_json = serde_json::to_string(&deduped).context("序列化生态子站 Cookie 失败")?;
    if full_json.len() <= MAX_CREDENTIAL_JSON_BYTES {
        return Ok(Some(full_json));
    }

    let original_len = deduped.len();
    let mut indexed: Vec<(u8, usize, StoredCookie)> = deduped
        .into_iter()
        .enumerate()
        .map(|(idx, c)| (eco_cookie_priority(&c), idx, c))
        .collect();
    indexed.sort_by_key(|(prio, idx, _)| (*prio, *idx));

    let mut selected = Vec::new();
    for (_, _, cookie) in indexed {
        let mut candidate = selected.clone();
        candidate.push(cookie);
        let serialized =
            serde_json::to_string(&candidate).context("序列化裁剪后的生态子站 Cookie 失败")?;
        if serialized.len() <= MAX_CREDENTIAL_JSON_BYTES {
            selected = candidate;
        }
    }

    if selected.is_empty() {
        warn!(
            original_size = full_json.len(),
            limit = MAX_CREDENTIAL_JSON_BYTES,
            "生态子站单条 Cookie 体积超过凭据上限，已跳过写入"
        );
        return Ok(None);
    }

    warn!(
        original_count = original_len,
        kept_count = selected.len(),
        original_size = full_json.len(),
        limit = MAX_CREDENTIAL_JSON_BYTES,
        "生态子站 Cookie 序列化体积超出凭据上限，已按认证优先级裁剪"
    );
    let compact_json =
        serde_json::to_string(&selected).context("序列化最终生态子站 Cookie 失败")?;
    Ok(Some(compact_json))
}

/// 将 Linux.do 生态关联子站 Cookie 按子站独立槽位裁剪并存入 Windows 凭据管理器（仅写入本次非空槽位，避免误删其余子站）。
pub fn save_eco_cookies(cookies: &[StoredCookie]) -> Result<()> {
    let mut connect_cookies = Vec::new();
    let mut credit_cookies = Vec::new();
    let mut cdk_cookies = Vec::new();

    for c in cookies {
        if c.value.trim().is_empty() {
            continue;
        }
        match eco_slot_key_for_cookie(&c.name, &c.domain) {
            Some(ECO_CONNECT_SECRET_KEY) => connect_cookies.push(c.clone()),
            Some(ECO_CREDIT_SECRET_KEY) => credit_cookies.push(c.clone()),
            Some(ECO_CDK_SECRET_KEY) => cdk_cookies.push(c.clone()),
            _ => {}
        }
    }

    for (slot_key, group) in [
        (ECO_CONNECT_SECRET_KEY, connect_cookies),
        (ECO_CREDIT_SECRET_KEY, credit_cookies),
        (ECO_CDK_SECRET_KEY, cdk_cookies),
    ] {
        if group.is_empty() {
            continue;
        }
        if let Some(json) = compact_eco_cookies_for_slot(&group)? {
            save_named_secret(slot_key, &json)?;
        }
    }

    // 迁移成功后清理旧版合并单槽，避免遗留过时超长凭据
    let _ = delete_named_secret(ECO_COOKIES_SECRET_KEY);
    Ok(())
}

/// 显式删除单个生态子站槽位的持久化凭据（供手动退出单服务时使用）。
pub fn delete_eco_cookie_slot(slot_key: &str) -> Result<()> {
    delete_named_secret(slot_key)
}

fn load_eco_slot_raw(slot_key: &str) -> Result<Vec<StoredCookie>> {
    let Some(raw) = load_named_secret(slot_key)? else {
        return Ok(Vec::new());
    };
    let parsed: Vec<StoredCookie> = serde_json::from_str(&raw)
        .with_context(|| format!("解析本地保存的生态子站槽位 {slot_key} Cookie 失败"))?;
    Ok(parsed
        .into_iter()
        .filter(|c| !c.value.trim().is_empty() && is_eco_cookie(c))
        .collect())
}

/// 从 Windows 凭据管理器合并读取生态子站（含旧版兼容槽位）的有效 Cookie。
pub fn load_eco_cookies() -> Result<Vec<StoredCookie>> {
    let mut merged = Vec::new();
    for slot_key in ECO_SLOT_KEYS {
        for cookie in load_eco_slot_raw(slot_key)? {
            push_dedup_latest_eco_cookie(&mut merged, cookie);
        }
    }
    if let Ok(legacy) = load_eco_slot_raw(ECO_COOKIES_SECRET_KEY) {
        for cookie in legacy {
            let exists = merged.iter().any(|existing| {
                existing.name.trim().eq_ignore_ascii_case(cookie.name.trim())
                    && existing
                        .domain
                        .trim()
                        .trim_start_matches('.')
                        .eq_ignore_ascii_case(cookie.domain.trim().trim_start_matches('.'))
            });
            if !exists {
                merged.push(cookie);
            }
        }
    }
    Ok(merged)
}

/// 删除本地保存的所有生态子站 Cookie（含新版分槽与旧版合并槽）。
pub fn delete_eco_cookies() -> Result<()> {
    for slot_key in ECO_SLOT_KEYS {
        delete_named_secret(slot_key)?;
    }
    delete_named_secret(ECO_COOKIES_SECRET_KEY)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mk_cookie(name: &str, value: &str) -> StoredCookie {
        StoredCookie {
            name: name.to_string(),
            value: value.to_string(),
            domain: ".linux.do".to_string(),
            path: "/".to_string(),
            secure: true,
            http_only: true,
            expires_at_unix: None,
        }
    }

    #[test]
    fn filters_only_essential_cookies_and_dedups() {
        let raw = vec![
            mk_cookie("_ga", "GA1.2.12345"),
            mk_cookie("_forum_session", "sess1"),
            mk_cookie("__cf_bm", "bm1"),
            mk_cookie("_t", "old_token"),
            mk_cookie("cf_clearance", "cf_ok"),
            mk_cookie("_t", "new_token"),
            mk_cookie("tracking_id", "xyz"),
        ];

        let filtered = filter_essential_cookies(&raw);
        let names: Vec<&str> = filtered.iter().map(|c| c.name.as_str()).collect();
        assert_eq!(names, vec!["_t", "cf_clearance", "_forum_session", "__cf_bm"]);
        assert_eq!(filtered[0].value, "new_token");
        assert_eq!(account_keyring_key(" Neo_01 "), "account:neo_01");
    }

    #[test]
    fn compacts_session_within_credential_limit() {
        let session = PersistedSession {
            site_origin: "https://linux.do".to_string(),
            username: Some("tester".to_string()),
            user_agent: "Mozilla/5.0 Test".to_string(),
            csrf_token: Some("csrf123".to_string()),
            accept_language: None,
            cookies: vec![
                mk_cookie("_t", &"a".repeat(256)),
                mk_cookie("cf_clearance", &"b".repeat(256)),
                mk_cookie("__cf_bm", &"c".repeat(1700)),
                mk_cookie("irrelevant", &"d".repeat(500)),
            ],
        };

        let json = compact_session_for_storage(&session).unwrap();
        assert!(json.len() <= MAX_CREDENTIAL_JSON_BYTES);
        let parsed: PersistedSession = serde_json::from_str(&json).unwrap();
        assert!(parsed.cookies.iter().any(|c| c.name == "_t"));
        assert!(parsed.cookies.iter().any(|c| c.name == "cf_clearance"));
        assert!(!parsed.cookies.iter().any(|c| c.name == "irrelevant"));
    }

    #[test]
    fn errors_when_single_essential_cookie_exceeds_blob_limit() {
        let session = PersistedSession {
            site_origin: "https://linux.do".to_string(),
            username: None,
            user_agent: "UA".to_string(),
            csrf_token: None,
            accept_language: None,
            cookies: vec![mk_cookie("_t", &"x".repeat(3000))],
        };

        assert!(compact_session_for_storage(&session).is_err());
    }

    #[test]
    fn roundtrips_realistic_1900_byte_utf8_and_legacy_utf16_session_bytes() {
        let session = PersistedSession {
            site_origin: "https://linux.do".to_string(),
            username: Some("liansishen".to_string()),
            user_agent: "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36".to_string(),
            csrf_token: Some("should_be_stripped_on_storage".to_string()),
            accept_language: Some("ja-JP,ja;q=0.9,en;q=0.8".to_string()),
            cookies: vec![
                mk_cookie("_t", &"t".repeat(420)),
                mk_cookie("cf_clearance", &"c".repeat(420)),
                mk_cookie("_forum_session", &"f".repeat(420)),
                mk_cookie("__cf_bm", &"b".repeat(260)),
            ],
        };

        let json = compact_session_for_storage(&session).unwrap();
        assert!(json.len() <= MAX_CREDENTIAL_JSON_BYTES);
        assert!(json.len() > 1280);

        let decoded_utf8 = decode_session_bytes(json.as_bytes()).unwrap().unwrap();
        assert_eq!(decoded_utf8.csrf_token, None);
        assert_eq!(decoded_utf8.username.as_deref(), Some("liansishen"));
        assert!(decoded_utf8.cookies.iter().any(|c| c.name == "_t"));

        let legacy_utf16_bytes: Vec<u8> = json
            .encode_utf16()
            .flat_map(|unit| unit.to_le_bytes())
            .collect();
        let decoded_legacy = decode_session_bytes(&legacy_utf16_bytes).unwrap().unwrap();
        assert_eq!(decoded_legacy, decoded_utf8);
        assert!(decode_session_bytes(&[]).unwrap().is_none());
        assert!(load_named_secret("").unwrap().is_none());
    }

    #[test]
    fn splits_and_compacts_oversized_eco_cookies_within_windows_limit() {
        let mk_domain_cookie = |domain: &str, name: &str, value: &str, http_only: bool| StoredCookie {
            name: name.to_string(),
            value: value.to_string(),
            domain: domain.to_string(),
            path: "/".to_string(),
            secure: true,
            http_only,
            expires_at_unix: None,
        };

        assert_eq!(
            eco_slot_key_for_domain(".connect.linux.do"),
            Some(ECO_CONNECT_SECRET_KEY)
        );
        assert_eq!(
            eco_slot_key_for_domain("credit.linux.do"),
            Some(ECO_CREDIT_SECRET_KEY)
        );
        assert_eq!(
            eco_slot_key_for_domain("cdk.linux.do"),
            Some(ECO_CDK_SECRET_KEY)
        );
        assert_eq!(eco_slot_key_for_domain("linux.do"), None);

        // 构造超过 3500 字节的单一生态站 Cookie 集合（含统计追踪、cf_clearance、核心 session、超大非关键字段）
        let raw = vec![
            mk_domain_cookie("credit.linux.do", "_ga", &"g".repeat(200), false),
            mk_domain_cookie("credit.linux.do", "__cf_bm", &"b".repeat(1200), false),
            mk_domain_cookie("credit.linux.do", "ldc_prefs", &"p".repeat(1200), false),
            mk_domain_cookie("credit.linux.do", "ldc_session", &"s".repeat(500), true),
            mk_domain_cookie(".credit.linux.do", "cf_clearance", &"c".repeat(400), true),
        ];

        let compact_json = compact_eco_cookies_for_slot(&raw)
            .unwrap()
            .expect("应当输出裁剪后的 JSON");
        assert!(compact_json.len() <= MAX_CREDENTIAL_JSON_BYTES);

        let kept: Vec<StoredCookie> = serde_json::from_str(&compact_json).unwrap();
        assert!(!kept.iter().any(|c| c.name == "_ga"));
        assert!(kept.iter().any(|c| c.name == "cf_clearance"));
        assert!(kept.iter().any(|c| c.name == "ldc_session"));
    }

    #[test]
    fn classifies_parent_domain_eco_cookies_and_isolates_site_keys() {
        let mk_dom = |domain: &str, name: &str, value: &str, http_only: bool| StoredCookie {
            name: name.to_string(),
            value: value.to_string(),
            domain: domain.to_string(),
            path: "/".to_string(),
            secure: true,
            http_only,
            expires_at_unix: None,
        };

        assert_eq!(
            eco_slot_key_for_cookie("linux_do_credit_session_id", ".linux.do"),
            Some(ECO_CREDIT_SECRET_KEY)
        );
        assert_eq!(
            eco_slot_key_for_cookie("linux_do_cdk_session_id", ".linux.do"),
            Some(ECO_CDK_SECRET_KEY)
        );
        assert_eq!(
            eco_slot_key_for_cookie("__Secure-auth.session-token", ".linux.do"),
            Some(ECO_CONNECT_SECRET_KEY)
        );
        assert_eq!(eco_slot_key_for_cookie("_t", ".linux.do"), None);

        let parent_credit = mk_dom(".linux.do", "linux_do_credit_session_id", "cred_tok", true);
        let parent_connect =
            mk_dom(".linux.do", "__Secure-auth.session-token", "conn_tok", true);
        assert!(is_eco_cookie(&parent_credit));
        assert!(is_eco_cookie(&parent_connect));
        assert_eq!(eco_cookie_priority(&parent_credit), 0);
        assert_eq!(eco_cookie_priority(&parent_connect), 0);

        assert_eq!(site_session_keyring_key(ForumSite::LinuxDo), "linux.do");
        assert_eq!(
            site_session_keyring_key(ForumSite::IdcFlare),
            "idcflare.com"
        );
        assert_ne!(
            account_keyring_key_for_site(ForumSite::LinuxDo, "neo"),
            account_keyring_key_for_site(ForumSite::IdcFlare, "neo")
        );
    }

    #[test]
    fn stored_cookie_deserializes_legacy_payload_without_expires_and_roundtrips_with_expires() {
        let legacy_json = r#"{"name":"_t","value":"tok","domain":".linux.do","path":"/","secure":true,"http_only":true}"#;
        let legacy: StoredCookie = serde_json::from_str(legacy_json).unwrap();
        assert_eq!(legacy.expires_at_unix, None);

        let serialized_none = serde_json::to_string(&legacy).unwrap();
        assert!(!serialized_none.contains("expires_at_unix"));

        let persistent = StoredCookie {
            expires_at_unix: Some(1_900_000_000),
            ..legacy
        };
        let serialized_some = serde_json::to_string(&persistent).unwrap();
        assert!(serialized_some.contains("expires_at_unix"));
        let decoded: StoredCookie = serde_json::from_str(&serialized_some).unwrap();
        assert_eq!(decoded.expires_at_unix, Some(1_900_000_000));
    }
}
