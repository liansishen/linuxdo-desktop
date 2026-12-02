//! Windows 凭据管理器持久会话读写与核心 Cookie 过滤。

use anyhow::{Context, Result, bail};
use keyring::Entry;
use serde::{Deserialize, Serialize};
use tracing::warn;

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

/// 构建指定用户对应的 Windows 凭据子槽键名（统一规范为小写避免大小写冲突）。
pub fn account_keyring_key(username: &str) -> String {
    format!("account:{}", username.trim().to_ascii_lowercase())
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

/// 从 Windows 凭据管理器读取已保存的默认主会话；未登录或未存储时返回 `Ok(None)`。
pub fn load_session() -> Result<Option<PersistedSession>> {
    load_session_for_key(KEYRING_ACCOUNT)
}

/// 将默认会话核心凭据保存至 Windows 凭据管理器（写入原始 UTF-8 字节，避免 UTF-16LE 体积翻倍）。
pub fn save_session(session: &PersistedSession) -> Result<()> {
    save_session_for_key(KEYRING_ACCOUNT, session)
}

/// 从 Windows 凭据管理器清除已保存的默认主会话；本来无记录时视作成功。
pub fn clear_session() -> Result<()> {
    clear_session_for_key(KEYRING_ACCOUNT)
}

/// 读取指定多账号槽位的持久化会话。
pub fn load_account_session(username: &str) -> Result<Option<PersistedSession>> {
    let key = account_keyring_key(username);
    load_session_for_key(&key)
}

/// 保存指定多账号槽位的持久化会话。
pub fn save_account_session(username: &str, session: &PersistedSession) -> Result<()> {
    let key = account_keyring_key(username);
    save_session_for_key(&key, session)
}

/// 删除指定多账号槽位在 Windows 凭据管理器中的记录。
pub fn delete_account_session(username: &str) -> Result<()> {
    let key = account_keyring_key(username);
    clear_session_for_key(&key)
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

/// 判断域是否属于 Linux.do 生态关联站点（`connect.linux.do` / `credit.linux.do` / `cdk.linux.do`）。
pub fn is_eco_cookie_domain(domain: &str) -> bool {
    let clean = domain.trim().trim_start_matches('.').to_ascii_lowercase();
    clean == "connect.linux.do"
        || clean == "credit.linux.do"
        || clean == "cdk.linux.do"
        || clean.ends_with(".connect.linux.do")
        || clean.ends_with(".credit.linux.do")
        || clean.ends_with(".cdk.linux.do")
}

/// 将 Linux.do 生态关联子站 Cookie 独立加密存入 Windows 凭据管理器（不占用主站 2400B 配额）。
pub fn save_eco_cookies(cookies: &[StoredCookie]) -> Result<()> {
    let filtered: Vec<StoredCookie> = cookies
        .iter()
        .filter(|c| !c.value.trim().is_empty() && is_eco_cookie_domain(&c.domain))
        .cloned()
        .collect();
    if filtered.is_empty() {
        return delete_named_secret(ECO_COOKIES_SECRET_KEY);
    }
    let json = serde_json::to_string(&filtered).context("序列化生态子站 Cookie 失败")?;
    save_named_secret(ECO_COOKIES_SECRET_KEY, &json)
}

/// 从 Windows 凭据管理器读取已保存的生态子站 Cookie。
pub fn load_eco_cookies() -> Result<Vec<StoredCookie>> {
    let Some(raw) = load_named_secret(ECO_COOKIES_SECRET_KEY)? else {
        return Ok(Vec::new());
    };
    let parsed: Vec<StoredCookie> =
        serde_json::from_str(&raw).context("解析本地保存的生态子站 Cookie 失败")?;
    Ok(parsed
        .into_iter()
        .filter(|c| !c.value.trim().is_empty() && is_eco_cookie_domain(&c.domain))
        .collect())
}

/// 删除本地保存的生态子站 Cookie。
pub fn delete_eco_cookies() -> Result<()> {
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
}
