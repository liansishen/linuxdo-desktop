//! Windows 凭据管理器持久会话读写与核心 Cookie 过滤。

use anyhow::{Context, Result, bail};
use keyring::Entry;
use serde::{Deserialize, Serialize};
use tracing::warn;
use uuid::Uuid;

use crate::{
    site::ForumSite,
    storage_lease::{WritePermit, sha256_digest, sha256_hex},
};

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

/// 单条持久化 Cookie 数据结构（手写脱敏 `Debug` 绝不输出明文 `value`）。
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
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

impl std::fmt::Debug for StoredCookie {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("StoredCookie")
            .field("name", &self.name)
            .field("value", &format_args!("<redacted:{}B>", self.value.len()))
            .field("domain", &self.domain)
            .field("path", &self.path)
            .field("secure", &self.secure)
            .field("http_only", &self.http_only)
            .field("expires_at_unix", &self.expires_at_unix)
            .finish()
    }
}

/// 保存在 Windows 凭据管理器中的站点会话（手写脱敏 `Debug` 绝不输出 `csrf_token` 或 Cookie 明文）。
#[derive(Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PersistedSession {
    pub site_origin: String,
    pub username: Option<String>,
    pub user_agent: String,
    pub csrf_token: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub accept_language: Option<String>,
    pub cookies: Vec<StoredCookie>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub persisted_instance_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cleared_fence_id: Option<String>,
    #[serde(rename = "wtx", default, skip_serializing_if = "Option::is_none")]
    pub persisted_write_tx_id: Option<String>,
}

impl std::fmt::Debug for PersistedSession {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let csrf_redacted = self.csrf_token.as_ref().map(|_| "<redacted>");
        let cookie_names: Vec<&str> = self.cookies.iter().map(|c| c.name.as_str()).collect();
        f.debug_struct("PersistedSession")
            .field("site_origin", &self.site_origin)
            .field("username", &self.username)
            .field("user_agent", &self.user_agent)
            .field("csrf_token", &csrf_redacted)
            .field("accept_language", &self.accept_language)
            .field("cookie_names", &cookie_names)
            .field("persisted_instance_id", &self.persisted_instance_id)
            .field("cleared_fence_id", &self.cleared_fence_id)
            .field("persisted_write_tx_id", &self.persisted_write_tx_id)
            .finish()
    }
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

/// 构建受 Windows 凭据管理器体积约束的紧凑会话字节（直接交付 `set_secret` 并用于计算意图 `raw_digest`）。
///
/// 主动剥离可随时重新获取的 `csrf_token`，并保留 `persisted_instance_id`、`cleared_fence_id` 与
/// `persisted_write_tx_id` (`wtx`) 参与 2400B 三级渐进裁剪预算。
pub fn compact_session_bytes_for_storage(session: &PersistedSession) -> Result<Vec<u8>> {
    let mut compact = session.clone();
    compact.csrf_token = None;
    compact.cookies = filter_essential_cookies(&session.cookies);

    let mut bytes = serde_json::to_vec(&compact).context("序列化持久化会话失败")?;
    if bytes.len() <= MAX_CREDENTIAL_JSON_BYTES {
        return Ok(bytes);
    }

    warn!(
        size = bytes.len(),
        limit = MAX_CREDENTIAL_JSON_BYTES,
        "完整核心 Cookie 序列化体积接近 Windows 凭据管理器上限，尝试第 1 级裁剪"
    );

    // 第 1 级：保留 `_t`、`cf_clearance`、`_forum_session`
    compact.cookies.retain(|c| {
        c.name.eq_ignore_ascii_case("_t")
            || c.name.eq_ignore_ascii_case("cf_clearance")
            || c.name.eq_ignore_ascii_case("_forum_session")
    });
    bytes = serde_json::to_vec(&compact).context("序列化第 1 级精简会话失败")?;
    if bytes.len() <= MAX_CREDENTIAL_JSON_BYTES {
        return Ok(bytes);
    }

    // 第 2 级：保留 `_t` 与 `cf_clearance`
    compact
        .cookies
        .retain(|c| c.name.eq_ignore_ascii_case("_t") || c.name.eq_ignore_ascii_case("cf_clearance"));
    bytes = serde_json::to_vec(&compact).context("序列化第 2 级精简会话失败")?;
    if bytes.len() <= MAX_CREDENTIAL_JSON_BYTES {
        return Ok(bytes);
    }

    // 第 3 级：剥离非核心可选字段与缩减 UA、必要时仅保留 `_t` 与紧凑元数据
    if compact.accept_language.take().is_some() {
        bytes = serde_json::to_vec(&compact).context("序列化第 3 级（去 accept_language）会话失败")?;
        if bytes.len() <= MAX_CREDENTIAL_JSON_BYTES {
            return Ok(bytes);
        }
    }
    if !compact.user_agent.is_empty() {
        compact.user_agent.clear();
        bytes = serde_json::to_vec(&compact).context("序列化第 3 级（去 user_agent）会话失败")?;
        if bytes.len() <= MAX_CREDENTIAL_JSON_BYTES {
            return Ok(bytes);
        }
    }
    if compact.cookies.iter().any(|c| c.name.eq_ignore_ascii_case("_t"))
        && compact.cookies.len() > 1
    {
        compact.cookies.retain(|c| c.name.eq_ignore_ascii_case("_t"));
        bytes = serde_json::to_vec(&compact).context("序列化第 3 级（仅保 _t）会话失败")?;
        if bytes.len() <= MAX_CREDENTIAL_JSON_BYTES {
            return Ok(bytes);
        }
    }

    bail!(
        "会话凭据体积（{} 字节）超出 Windows 凭据管理器安全上限（{} 字节）",
        bytes.len(),
        MAX_CREDENTIAL_JSON_BYTES
    );
}

/// 生成忽略 `persisted_write_tx_id` (`wtx`) 的规范裁剪负载字节，用于等值写入跳过对比。
pub fn compact_session_bytes_without_wtx(session: &PersistedSession) -> Result<Vec<u8>> {
    let mut normalized = session.clone();
    normalized.persisted_write_tx_id = None;
    compact_session_bytes_for_storage(&normalized)
}

/// 构建受 Windows 凭据管理器体积约束的紧凑会话 JSON 文本。
pub fn compact_session_for_storage(session: &PersistedSession) -> Result<String> {
    let bytes = compact_session_bytes_for_storage(session)?;
    String::from_utf8(bytes).context("序列化后的会话字节非有效 UTF-8")
}

/// 从原始存储字节先计算精确 SHA-256 摘要，再执行兼容解码（供现代 `wtx` 写后与重启对账比对）。
pub fn decode_session_with_raw_digest(bytes: &[u8]) -> Result<Option<(PersistedSession, [u8; 32])>> {
    if bytes.is_empty() {
        return Ok(None);
    }
    let raw_digest = sha256_digest(bytes);
    match decode_session_bytes(bytes)? {
        Some(session) => Ok(Some((session, raw_digest))),
        None => Ok(None),
    }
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

/// 直接从任意 `SecretBackend` 读取会话并基于 `get_secret_raw` 原字节计算 SHA-256 摘要。
pub fn load_session_with_raw_digest_from_backend(
    backend: &dyn SecretBackend,
    account_key: &str,
) -> Result<Option<(PersistedSession, [u8; 32])>> {
    match backend.get_secret_raw(account_key)? {
        RawSecretEntry::NoEntry => Ok(None),
        RawSecretEntry::Present(bytes) => decode_session_with_raw_digest(&bytes),
    }
}

/// 直接使用同一份经 2400B 裁剪并交付 `set_secret_raw` 的字节计算 SHA-256 摘要后写入指定后端。
pub fn save_session_to_backend_returning_digest(
    backend: &dyn SecretBackend,
    account_key: &str,
    session: &PersistedSession,
) -> Result<[u8; 32]> {
    let bytes = compact_session_bytes_for_storage(session)?;
    let raw_digest = sha256_digest(&bytes);
    backend.set_secret_raw(account_key, &bytes)?;
    Ok(raw_digest)
}

/// 读取指定键名并基于真实 `get_secret` 原字节计算 SHA-256 摘要。
pub fn load_session_with_raw_digest_for_key(
    account_key: &str,
) -> Result<Option<(PersistedSession, [u8; 32])>> {
    load_session_with_raw_digest_from_backend(&KeyringSecretBackend, account_key)
}

/// 读取指定键名持久化会话。
pub fn load_session_for_key(account_key: &str) -> Result<Option<PersistedSession>> {
    Ok(load_session_with_raw_digest_for_key(account_key)?.map(|(sess, _)| sess))
}

/// 写入指定键名持久化会话，返回最终交付 Keyring `set_secret` 的裁剪字节 SHA-256 摘要。
pub fn save_session_for_key_returning_digest(
    account_key: &str,
    session: &PersistedSession,
) -> Result<[u8; 32]> {
    save_session_to_backend_returning_digest(&KeyringSecretBackend, account_key, session)
}

fn save_session_for_key(account_key: &str, session: &PersistedSession) -> Result<()> {
    let _ = save_session_for_key_returning_digest(account_key, session)?;
    Ok(())
}

/// 清除指定键名持久化会话；记录不存在时视作成功。
pub fn clear_session_for_key(account_key: &str) -> Result<()> {
    let entry = Entry::new(KEYRING_SERVICE, account_key)
        .context("初始化 Windows 凭据管理器条目失败")?;
    match entry.delete_credential() {
        Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
        Err(err) => Err(err).context("清除 Windows 凭据管理器会话失败"),
    }
}

/// 按指定站点读取已保存主会话并返回真实 `get_secret` 原字节 SHA-256 摘要。
pub fn load_session_with_raw_digest_for_site(
    site: ForumSite,
) -> Result<Option<(PersistedSession, [u8; 32])>> {
    load_session_with_raw_digest_for_key(site_session_keyring_key(site))
}

/// 按指定站点从 Windows 凭据管理器读取已保存的主会话；未登录或未存储时返回 `Ok(None)`。
pub fn load_session_for_site(site: ForumSite) -> Result<Option<PersistedSession>> {
    load_session_for_key(site_session_keyring_key(site))
}

/// 在已持写许可与用户级短事务锁前提下，按指定站点保存主会话至 Windows 凭据管理器。
pub fn save_session_for_site_with_permit(
    site: ForumSite,
    session: &PersistedSession,
    permit: &WritePermit<'_>,
) -> Result<()> {
    permit.with_tx_lock(|| save_session_for_key(site_session_keyring_key(site), session))
}

/// 在已处于 `WritePermit::with_tx_lock` 事务临界区内调用的无二次加锁主会话保存变体，返回最终裁剪字节摘要。
pub fn save_session_for_site_in_tx(
    site: ForumSite,
    session: &PersistedSession,
    _permit: &WritePermit<'_>,
) -> Result<[u8; 32]> {
    save_session_for_key_returning_digest(site_session_keyring_key(site), session)
}

/// 兼容旧接口：按指定站点将主会话核心凭据保存至 Windows 凭据管理器。
pub fn save_session_for_site(site: ForumSite, session: &PersistedSession) -> Result<()> {
    save_session_for_key(site_session_keyring_key(site), session)
}

/// 在已持写许可与用户级短事务锁前提下，按指定站点清除主会话。
pub fn clear_session_for_site_with_permit(
    site: ForumSite,
    permit: &WritePermit<'_>,
) -> Result<()> {
    permit.with_tx_lock(|| clear_session_for_key(site_session_keyring_key(site)))
}

/// 在已处于 `WritePermit::with_tx_lock` 事务临界区内调用的无二次加锁主会话删除变体。
pub fn clear_session_for_site_in_tx(site: ForumSite, _permit: &WritePermit<'_>) -> Result<()> {
    clear_session_for_key(site_session_keyring_key(site))
}

/// 兼容旧接口：按指定站点从 Windows 凭据管理器清除主会话；本来无记录时视作成功。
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

/// 按指定站点读取多账号槽位会话并返回真实 `get_secret` 原字节 SHA-256 摘要。
pub fn load_account_session_with_raw_digest_for_site(
    site: ForumSite,
    username: &str,
) -> Result<Option<(PersistedSession, [u8; 32])>> {
    let key = account_keyring_key_for_site(site, username);
    load_session_with_raw_digest_for_key(&key)
}

/// 按指定站点读取多账号槽位的持久化会话。
pub fn load_account_session_for_site(
    site: ForumSite,
    username: &str,
) -> Result<Option<PersistedSession>> {
    let key = account_keyring_key_for_site(site, username);
    load_session_for_key(&key)
}

/// 在已持写许可与短事务锁前提下，按指定站点保存多账号槽位会话。
pub fn save_account_session_for_site_with_permit(
    site: ForumSite,
    username: &str,
    session: &PersistedSession,
    permit: &WritePermit<'_>,
) -> Result<()> {
    let key = account_keyring_key_for_site(site, username);
    permit.with_tx_lock(|| save_session_for_key(&key, session))
}

/// 在已处于 `WritePermit::with_tx_lock` 事务临界区内调用的无二次加锁多账号槽保存变体，返回裁剪字节摘要。
pub fn save_account_session_for_site_in_tx(
    site: ForumSite,
    username: &str,
    session: &PersistedSession,
    _permit: &WritePermit<'_>,
) -> Result<[u8; 32]> {
    let key = account_keyring_key_for_site(site, username);
    save_session_for_key_returning_digest(&key, session)
}

/// 兼容旧接口：按指定站点保存多账号槽位的持久化会话。
pub fn save_account_session_for_site(
    site: ForumSite,
    username: &str,
    session: &PersistedSession,
) -> Result<()> {
    let key = account_keyring_key_for_site(site, username);
    save_session_for_key(&key, session)
}

/// 在已持写许可与短事务锁前提下，按指定站点删除多账号槽位记录。
pub fn delete_account_session_for_site_with_permit(
    site: ForumSite,
    username: &str,
    permit: &WritePermit<'_>,
) -> Result<()> {
    let key = account_keyring_key_for_site(site, username);
    permit.with_tx_lock(|| clear_session_for_key(&key))
}

/// 在已处于 `WritePermit::with_tx_lock` 事务临界区内调用的无二次加锁多账号槽删除变体。
pub fn delete_account_session_for_site_in_tx(
    site: ForumSite,
    username: &str,
    _permit: &WritePermit<'_>,
) -> Result<()> {
    let key = account_keyring_key_for_site(site, username);
    clear_session_for_key(&key)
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

/// Keyring 原始字节读取结果，严格区分不存在与存在任意字节（含空字节）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RawSecretEntry {
    NoEntry,
    Present(Vec<u8>),
}

/// 可测试抽象后端：真实环境对接 Windows 凭据管理器，单测可注入内存模拟与后端故障。
pub trait SecretBackend {
    fn get_secret_raw(&self, key: &str) -> Result<RawSecretEntry>;
    fn set_secret_raw(&self, key: &str, bytes: &[u8]) -> Result<()>;
    fn delete_secret(&self, key: &str) -> Result<()>;
}

/// 真实 Windows 凭据管理器后端。
#[derive(Debug, Default, Clone, Copy)]
pub struct KeyringSecretBackend;

impl SecretBackend for KeyringSecretBackend {
    fn get_secret_raw(&self, key: &str) -> Result<RawSecretEntry> {
        let key = key.trim();
        if key.is_empty() {
            bail!("凭据键名不能为空");
        }
        let entry = Entry::new(KEYRING_SERVICE, key)
            .context("初始化 Windows 凭据管理器条目失败")?;
        match entry.get_secret() {
            Ok(bytes) => Ok(RawSecretEntry::Present(bytes)),
            Err(keyring::Error::NoEntry) => Ok(RawSecretEntry::NoEntry),
            Err(err) => Err(err).context("读取 Windows 凭据管理器原始字节失败"),
        }
    }

    fn set_secret_raw(&self, key: &str, bytes: &[u8]) -> Result<()> {
        let key = key.trim();
        if key.is_empty() {
            bail!("凭据键名不能为空");
        }
        let entry = Entry::new(KEYRING_SERVICE, key)
            .context("初始化 Windows 凭据管理器条目失败")?;
        entry
            .set_secret(bytes)
            .context("写入原始字节至 Windows 凭据管理器失败")?;
        Ok(())
    }

    fn delete_secret(&self, key: &str) -> Result<()> {
        let key = key.trim();
        if key.is_empty() {
            bail!("凭据键名不能为空");
        }
        clear_session_for_key(key)
    }
}

/// 从 Windows 凭据管理器按原始字节读取命名凭据；不做 UTF-8 解码或 `.trim()`，严格区分 `NoEntry` / `Present(vec![])` / `Present(non_empty)` / `Err`。
pub fn load_named_secret_raw(account: &str) -> Result<RawSecretEntry> {
    KeyringSecretBackend.get_secret_raw(account)
}

/// 向 Windows 凭据管理器写入原始字节命名凭据（仅在已持 `WritePermit` 时调用）。
pub fn save_named_secret_raw_with_permit(
    account: &str,
    bytes: &[u8],
    permit: &WritePermit<'_>,
) -> Result<()> {
    permit.with_tx_lock(|| KeyringSecretBackend.set_secret_raw(account, bytes))
}

/// 将任意命名敏感密钥（如 AI API Key）写入 Windows 凭据管理器（Batch 2 迁入 permit 约束）。
pub fn save_named_secret(account: &str, value: &str) -> Result<()> {
    KeyringSecretBackend.set_secret_raw(account, value.as_bytes())
}

/// 在已持有效写许可与短事务锁前提下保存命名文本密钥。
pub fn save_named_secret_with_permit(
    account: &str,
    value: &str,
    permit: &WritePermit<'_>,
) -> Result<()> {
    save_named_secret_raw_with_permit(account, value.as_bytes(), permit)
}

/// 从 Windows 凭据管理器读取命名敏感密钥；不存在时返回 `Ok(None)`。
pub fn load_named_secret(account: &str) -> Result<Option<String>> {
    let key = account.trim();
    if key.is_empty() {
        return Ok(None);
    }
    match KeyringSecretBackend.get_secret_raw(key)? {
        RawSecretEntry::NoEntry => Ok(None),
        RawSecretEntry::Present(bytes) => {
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
    }
}

/// 在已持有效写许可与短事务锁前提下删除指定命名密钥。
pub fn delete_named_secret_with_permit(
    account: &str,
    permit: &WritePermit<'_>,
) -> Result<()> {
    let key = account.trim();
    if key.is_empty() {
        return Ok(());
    }
    permit.with_tx_lock(|| KeyringSecretBackend.delete_secret(key))
}

/// 从 Windows 凭据管理器删除指定命名密钥；记录不存在时视作成功。
pub fn delete_named_secret(account: &str) -> Result<()> {
    let key = account.trim();
    if key.is_empty() {
        return Ok(());
    }
    clear_session_for_key(key)
}

pub const ECO_COOKIES_SECRET_KEY: &str = "eco:cookies";
pub const ECO_CONNECT_SECRET_KEY: &str = "eco:cookies:connect";
pub const ECO_CREDIT_SECRET_KEY: &str = "eco:cookies:credit";
pub const ECO_CDK_SECRET_KEY: &str = "eco:cookies:cdk";
const ECO_SLOT_KEYS: [&str; 3] = [
    ECO_CONNECT_SECRET_KEY,
    ECO_CREDIT_SECRET_KEY,
    ECO_CDK_SECRET_KEY,
];

/// Credit（LDC）精确 wire 认证 Cookie 名单（RFC 6265 精确大小写匹配，禁止循环剥前缀）。
pub const EXACT_CREDIT_WIRE_AUTH_COOKIES: &[&str] = &[
    "linux_do_credit_session_id",
    "__Secure-linux_do_credit_session_id",
    "__Host-linux_do_credit_session_id",
];

/// CDK 精确 wire 认证 Cookie 名单。
pub const EXACT_CDK_WIRE_AUTH_COOKIES: &[&str] = &[
    "linux_do_cdk_session_id",
    "__Secure-linux_do_cdk_session_id",
    "__Host-linux_do_cdk_session_id",
];

/// Connect 精确 wire 认证 Cookie 名单。
pub const EXACT_CONNECT_WIRE_AUTH_COOKIES: &[&str] = &[
    "auth.session-token",
    "__Secure-auth.session-token",
    "__Host-auth.session-token",
    "next-auth.session-token",
    "__Secure-next-auth.session-token",
    "__Host-next-auth.session-token",
];

/// 统一 RFC 6265 Cookie 身份键：保留 `name` 大小写、`domain` 转小写且保留前导点去尾点、保留 `path` 大小写（空串规范为 `"/"`）。
pub fn cookie_identity_key(name: &str, domain: &str, path: &str) -> (String, String, String) {
    let norm_name = name.trim().to_string();
    let norm_domain = domain.trim().trim_end_matches('.').to_ascii_lowercase();
    let trimmed_path = path.trim();
    let norm_path = if trimmed_path.is_empty() {
        "/".to_string()
    } else {
        trimmed_path.to_string()
    };
    (norm_name, norm_domain, norm_path)
}

/// 持久化生态服务标识（仅 `Credit` 与 `Cdk` 持久化至槽位；`Connect` 严格为进程内临时槽绝不落盘）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PersistedEcoService {
    Credit,
    Cdk,
}

impl PersistedEcoService {
    pub const fn split_key(self) -> &'static str {
        match self {
            Self::Credit => ECO_CREDIT_SECRET_KEY,
            Self::Cdk => ECO_CDK_SECRET_KEY,
        }
    }

    pub const fn slug(self) -> &'static str {
        match self {
            Self::Credit => "credit",
            Self::Cdk => "cdk",
        }
    }

    pub const fn exact_wire_auth_cookie_names(self) -> &'static [&'static str] {
        match self {
            Self::Credit => EXACT_CREDIT_WIRE_AUTH_COOKIES,
            Self::Cdk => EXACT_CDK_WIRE_AUTH_COOKIES,
        }
    }
}

fn is_exact_linux_do_parent_domain(domain: &str) -> bool {
    domain
        .trim()
        .trim_start_matches('.')
        .trim_end_matches('.')
        .eq_ignore_ascii_case("linux.do")
}

/// 精确校验单条 Cookie 名称及作用域是否匹配指定持久化生态服务的官方 wire 认证 Cookie。
pub fn is_exact_eco_wire_auth_cookie_for_service(
    service: PersistedEcoService,
    name: &str,
    domain: &str,
) -> bool {
    let trimmed_name = name.trim();
    if !service
        .exact_wire_auth_cookie_names()
        .contains(&trimmed_name)
    {
        return false;
    }
    let clean = domain
        .trim()
        .trim_start_matches('.')
        .trim_end_matches('.')
        .to_ascii_lowercase();
    let target_host = match service {
        PersistedEcoService::Credit => "credit.linux.do",
        PersistedEcoService::Cdk => "cdk.linux.do",
    };
    clean == "linux.do" || clean == target_host || clean.ends_with(&format!(".{target_host}"))
}

/// 精确校验单条 Cookie 是否为 Connect 的官方 wire 认证 Cookie。
pub fn is_exact_connect_wire_auth_cookie(name: &str, domain: &str) -> bool {
    let trimmed_name = name.trim();
    if !EXACT_CONNECT_WIRE_AUTH_COOKIES.contains(&trimmed_name) {
        return false;
    }
    let clean = domain
        .trim()
        .trim_start_matches('.')
        .trim_end_matches('.')
        .to_ascii_lowercase();
    clean == "linux.do" || clean == "connect.linux.do" || clean.ends_with(".connect.linux.do")
}

/// 精确校验任意 Cookie 集合中是否存在指定持久化生态服务的非空官方认证 Cookie。
pub fn has_exact_eco_auth_cookie(
    service: PersistedEcoService,
    cookies: &[StoredCookie],
) -> bool {
    cookies.iter().any(|c| {
        !c.value.trim().is_empty()
            && is_exact_eco_wire_auth_cookie_for_service(service, &c.name, &c.domain)
    })
}

/// 精确校验多域来源 Cookie 是否属于已知生态精确 wire 名（用于共享 CookieStore 隔离）。
pub fn is_exact_eco_wire_cookie(name: &str, domain: &str) -> bool {
    is_exact_eco_wire_auth_cookie_for_service(PersistedEcoService::Credit, name, domain)
        || is_exact_eco_wire_auth_cookie_for_service(PersistedEcoService::Cdk, name, domain)
        || is_exact_connect_wire_auth_cookie(name, domain)
}

/// 判断域是否属于 Linux.do 生态关联站点（`connect.linux.do` / `credit.linux.do` / `cdk.linux.do`）。
pub fn is_eco_cookie_domain(domain: &str) -> bool {
    eco_slot_key_for_domain(domain).is_some()
}

fn eco_slot_key_for_domain(domain: &str) -> Option<&'static str> {
    let clean = domain
        .trim()
        .trim_start_matches('.')
        .trim_end_matches('.')
        .to_ascii_lowercase();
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

/// 按「精确官方 wire 生态会话名称 + 精确 `.linux.do` 父域或生态子站域名」双重归类生态槽位，
/// 严格拦截无关子域（如 `evil.linux.do`）及非标准名称借父域混入。
pub fn eco_slot_key_for_cookie(name: &str, domain: &str) -> Option<&'static str> {
    let trimmed_name = name.trim();
    if is_exact_linux_do_parent_domain(domain) {
        if EXACT_CREDIT_WIRE_AUTH_COOKIES.contains(&trimmed_name) {
            return Some(ECO_CREDIT_SECRET_KEY);
        }
        if EXACT_CDK_WIRE_AUTH_COOKIES.contains(&trimmed_name) {
            return Some(ECO_CDK_SECRET_KEY);
        }
        if EXACT_CONNECT_WIRE_AUTH_COOKIES.contains(&trimmed_name) {
            return Some(ECO_CONNECT_SECRET_KEY);
        }
        return None;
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
    let trimmed = cookie.name.trim();
    let lower = trimmed.to_ascii_lowercase();
    if EXACT_CREDIT_WIRE_AUTH_COOKIES.contains(&trimmed)
        || EXACT_CDK_WIRE_AUTH_COOKIES.contains(&trimmed)
        || EXACT_CONNECT_WIRE_AUTH_COOKIES.contains(&trimmed)
        || matches!(lower.as_str(), "cf_clearance" | "_t" | "_forum_session")
    {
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
    let key = cookie_identity_key(&cookie.name, &cookie.domain, &cookie.path);
    if let Some(pos) = target
        .iter()
        .position(|existing| cookie_identity_key(&existing.name, &existing.domain, &existing.path) == key)
    {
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

/// 生态持久化槽状态。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EcoSlotStatus {
    Active,
    Revoked,
}

/// 生态子站分槽持久化信封（带 128-bit 不可复用 `slot_instance_id` 防 ABA 与整信封 <= 2400B 校验）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EcoSlotEnvelopeV1 {
    pub version: u32,
    pub service: PersistedEcoService,
    pub slot_instance_id: String,
    pub revision: u64,
    pub profile_epoch: u64,
    pub owner_uid: u64,
    pub status: EcoSlotStatus,
    #[serde(default)]
    pub cookies: Vec<StoredCookie>,
}

/// 生成全新 128-bit 随机不可复用 `slot_instance_id`。
pub fn new_eco_slot_instance_id() -> String {
    Uuid::new_v4().simple().to_string()
}

/// 基于整份 `EcoSlotEnvelopeV1` 序列化检查 2400B 硬上限；超限时按优先级裁剪非核心 Cookie 并强制保障精确认证 Cookie 完整装入。
pub fn serialize_eco_slot_envelope_checked(envelope: &EcoSlotEnvelopeV1) -> Result<Vec<u8>> {
    if envelope.version != 1 {
        bail!("不支持的生态槽信封版本: {}", envelope.version);
    }
    if envelope.slot_instance_id.trim().is_empty() {
        bail!("生态槽信封缺少 slot_instance_id");
    }
    if envelope.revision == 0 || envelope.owner_uid == 0 {
        bail!("生态槽信封 revision 与 owner_uid 必须非零");
    }

    if envelope.status == EcoSlotStatus::Revoked {
        let mut clean_env = envelope.clone();
        clean_env.cookies.clear();
        let bytes = serde_json::to_vec(&clean_env).context("序列化 Revoked 生态槽信封失败")?;
        if bytes.len() > MAX_CREDENTIAL_JSON_BYTES {
            bail!(
                "Revoked 生态槽信封体积 {} 字节超过限制 {MAX_CREDENTIAL_JSON_BYTES}",
                bytes.len()
            );
        }
        return Ok(bytes);
    }

    let mut deduped = Vec::new();
    for c in &envelope.cookies {
        if c.value.trim().is_empty()
            || is_tracking_cookie_name(&c.name)
            || eco_slot_key_for_cookie(&c.name, &c.domain) != Some(envelope.service.split_key())
        {
            continue;
        }
        push_dedup_latest_eco_cookie(&mut deduped, c.clone());
    }

    if !has_exact_eco_auth_cookie(envelope.service, &deduped) {
        bail!(
            "生态槽 {:?} 缺少有效的精确 wire 认证 Cookie，拒绝写入 Active 状态",
            envelope.service
        );
    }

    let mut full = envelope.clone();
    full.cookies = deduped.clone();
    let full_bytes = serde_json::to_vec(&full).context("序列化生态槽信封失败")?;
    if full_bytes.len() <= MAX_CREDENTIAL_JSON_BYTES {
        return Ok(full_bytes);
    }

    let mut indexed: Vec<(u8, bool, usize, StoredCookie)> = deduped
        .into_iter()
        .enumerate()
        .map(|(idx, c)| {
            let is_exact = is_exact_eco_wire_auth_cookie_for_service(
                envelope.service,
                &c.name,
                &c.domain,
            );
            (eco_cookie_priority(&c), !is_exact, idx, c)
        })
        .collect();
    indexed.sort_by_key(|(prio, not_exact, idx, _)| (*prio, *not_exact, *idx));

    let mut selected = Vec::new();
    for (_, _, _, cookie) in indexed {
        let mut candidate_cookies = selected.clone();
        candidate_cookies.push(cookie);
        let mut candidate_env = envelope.clone();
        candidate_env.cookies = candidate_cookies.clone();
        let serialized = serde_json::to_vec(&candidate_env)
            .context("序列化裁剪后的生态槽信封失败")?;
        if serialized.len() <= MAX_CREDENTIAL_JSON_BYTES {
            selected = candidate_cookies;
        }
    }

    if !has_exact_eco_auth_cookie(envelope.service, &selected) {
        bail!(
            "生态槽 {:?} 完整信封体积超出 {MAX_CREDENTIAL_JSON_BYTES} 字节且认证 Cookie 无法完整装入，拒绝声明持久授权成功",
            envelope.service
        );
    }

    let mut final_env = envelope.clone();
    final_env.cookies = selected;
    let final_bytes = serde_json::to_vec(&final_env).context("序列化最终生态槽信封失败")?;
    if final_bytes.len() > MAX_CREDENTIAL_JSON_BYTES {
        bail!(
            "最终生态槽信封体积 {} 字节仍超出 {MAX_CREDENTIAL_JSON_BYTES} 上限",
            final_bytes.len()
        );
    }
    Ok(final_bytes)
}

/// 磁盘上指定持久化生态服务的权威状态分类（共对应 7 种合法前置状态；后端 Err 单独 fail-closed 向上传播）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EcoDiskState {
    MissingEmpty,
    Envelope(EcoSlotEnvelopeV1),
    LegacySplit {
        expected_sha256: String,
        cookies: Vec<StoredCookie>,
    },
    LegacyMergedForService {
        target: PersistedEcoService,
        expected_merged_sha256: String,
        target_cookies: Vec<StoredCookie>,
    },
    CorruptReset {
        expected_corrupt_sha256: String,
    },
    CorruptMergedFallback {
        expected_merged_sha256: String,
    },
}

/// 表 A：操作意图类型。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EcoOperationIntent {
    NormalQuery,
    LegacyProbe,
    Reconnect,
}

/// 表 B：`EcoSlotExpectation` CAS 前置条件枚举。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EcoSlotExpectation {
    Exact {
        slot_instance_id: String,
        revision: u64,
        expected_owner: u64,
        expected_status: EcoSlotStatus,
    },
    MissingEmpty,
    LegacySplit {
        expected_sha256: String,
    },
    LegacyMergedForService {
        target: PersistedEcoService,
        expected_merged_sha256: String,
    },
    CorruptReset {
        expected_corrupt_sha256: String,
    },
    CorruptMergedFallback {
        expected_merged_sha256: String,
    },
}

/// 表 A 操作意图准入判定输出。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EcoAdmissionOutcome {
    NormalQueryAllowed {
        envelope: EcoSlotEnvelopeV1,
    },
    LegacyProbeAllowed {
        expectation: EcoSlotExpectation,
        candidate_cookies: Vec<StoredCookie>,
    },
    ReconnectAllowed {
        expectation: EcoSlotExpectation,
        existing_envelope: Option<EcoSlotEnvelopeV1>,
    },
    Denied {
        reason: &'static str,
    },
}

/// CAS 写入变更操作类型。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EcoCasMutation {
    EstablishActive {
        owner_uid: u64,
        cookies: Vec<StoredCookie>,
        rotate_slot_instance_id: bool,
        explicit_slot_instance_id: Option<String>,
    },
    RotateCookies {
        cookies: Vec<StoredCookie>,
    },
    Revoke {
        owner_uid: u64,
    },
}

/// CAS 提交结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EcoCasCommitOutcome {
    Committed(EcoSlotEnvelopeV1),
    StaleConflict,
}

fn parse_valid_envelope_for_target(
    target: PersistedEcoService,
    bytes: &[u8],
) -> Option<EcoSlotEnvelopeV1> {
    if bytes.is_empty() {
        return None;
    }
    let env: EcoSlotEnvelopeV1 = serde_json::from_slice(bytes).ok()?;
    if env.version != 1
        || env.service != target
        || env.slot_instance_id.trim().is_empty()
        || env.revision == 0
        || env.owner_uid == 0
    {
        return None;
    }
    Some(env)
}

fn parse_legacy_split_cookies(target: PersistedEcoService, bytes: &[u8]) -> Option<Vec<StoredCookie>> {
    if bytes.is_empty() {
        return None;
    }
    let raw: Vec<StoredCookie> = serde_json::from_slice(bytes).ok()?;
    let filtered: Vec<StoredCookie> = raw
        .into_iter()
        .filter(|c| {
            !c.value.trim().is_empty()
                && !is_tracking_cookie_name(&c.name)
                && eco_slot_key_for_cookie(&c.name, &c.domain) == Some(target.split_key())
        })
        .collect();
    if filtered.is_empty() {
        None
    } else {
        Some(filtered)
    }
}

/// 使用指定后端以逐目标服务权威谓词探查磁盘上 `target` 的当前生态槽状态；后端 `Err` 一律 fail-closed 返回。
pub fn inspect_eco_slot_with_backend(
    backend: &dyn SecretBackend,
    target: PersistedEcoService,
) -> Result<EcoDiskState> {
    match backend.get_secret_raw(target.split_key())? {
        RawSecretEntry::Present(bytes) => {
            if let Some(env) = parse_valid_envelope_for_target(target, &bytes) {
                return Ok(EcoDiskState::Envelope(env));
            }
            if let Some(cookies) = parse_legacy_split_cookies(target, &bytes) {
                return Ok(EcoDiskState::LegacySplit {
                    expected_sha256: sha256_hex(&bytes),
                    cookies,
                });
            }
            Ok(EcoDiskState::CorruptReset {
                expected_corrupt_sha256: sha256_hex(&bytes),
            })
        }
        RawSecretEntry::NoEntry => match backend.get_secret_raw(ECO_COOKIES_SECRET_KEY)? {
            RawSecretEntry::NoEntry => Ok(EcoDiskState::MissingEmpty),
            RawSecretEntry::Present(merged_bytes) => {
                if merged_bytes.is_empty() {
                    return Ok(EcoDiskState::CorruptMergedFallback {
                        expected_merged_sha256: sha256_hex(&merged_bytes),
                    });
                }
                match serde_json::from_slice::<Vec<StoredCookie>>(&merged_bytes) {
                    Ok(merged) => {
                        let target_cookies: Vec<StoredCookie> = merged
                            .into_iter()
                            .filter(|c| {
                                !c.value.trim().is_empty()
                                    && !is_tracking_cookie_name(&c.name)
                                    && eco_slot_key_for_cookie(&c.name, &c.domain)
                                        == Some(target.split_key())
                            })
                            .collect();
                        if target_cookies.is_empty() {
                            Ok(EcoDiskState::MissingEmpty)
                        } else {
                            Ok(EcoDiskState::LegacyMergedForService {
                                target,
                                expected_merged_sha256: sha256_hex(&merged_bytes),
                                target_cookies,
                            })
                        }
                    }
                    Err(_) => Ok(EcoDiskState::CorruptMergedFallback {
                        expected_merged_sha256: sha256_hex(&merged_bytes),
                    }),
                }
            }
        },
    }
}

/// 在持 `WritePermit` + 短事务锁（或独立读校验场景）下探查真实 Keyring 中目标生态槽状态。
pub fn inspect_eco_slot(target: PersistedEcoService) -> Result<EcoDiskState> {
    inspect_eco_slot_with_backend(&KeyringSecretBackend, target)
}

/// 表 A：正交操作意图准入判定。
pub fn evaluate_eco_intent_admission(
    intent: EcoOperationIntent,
    target: PersistedEcoService,
    current_uid: u64,
    disk_state: &EcoDiskState,
) -> EcoAdmissionOutcome {
    match intent {
        EcoOperationIntent::NormalQuery => match disk_state {
            EcoDiskState::Envelope(env)
                if env.service == target
                    && env.status == EcoSlotStatus::Active
                    && env.owner_uid == current_uid =>
            {
                EcoAdmissionOutcome::NormalQueryAllowed {
                    envelope: env.clone(),
                }
            }
            _ => EcoAdmissionOutcome::Denied {
                reason: "NormalQuery 仅允许已核验且归属当前账号的 Active 信封",
            },
        },
        EcoOperationIntent::LegacyProbe => match disk_state {
            EcoDiskState::LegacySplit {
                expected_sha256,
                cookies,
            } => {
                if !has_exact_eco_auth_cookie(target, cookies) {
                    return EcoAdmissionOutcome::Denied {
                        reason: "LegacySplit 槽中缺少精确 wire 认证 Cookie，禁止盲目探测",
                    };
                }
                EcoAdmissionOutcome::LegacyProbeAllowed {
                    expectation: EcoSlotExpectation::LegacySplit {
                        expected_sha256: expected_sha256.clone(),
                    },
                    candidate_cookies: cookies.clone(),
                }
            }
            EcoDiskState::LegacyMergedForService {
                target: legacy_target,
                expected_merged_sha256,
                target_cookies,
            } if *legacy_target == target => {
                if !has_exact_eco_auth_cookie(target, target_cookies) {
                    return EcoAdmissionOutcome::Denied {
                        reason: "LegacyMerged 槽中缺少该服务的精确 wire 认证 Cookie",
                    };
                }
                EcoAdmissionOutcome::LegacyProbeAllowed {
                    expectation: EcoSlotExpectation::LegacyMergedForService {
                        target,
                        expected_merged_sha256: expected_merged_sha256.clone(),
                    },
                    candidate_cookies: target_cookies.clone(),
                }
            }
            _ => EcoAdmissionOutcome::Denied {
                reason: "LegacyProbe 仅允许 LegacySplit 或 LegacyMergedForService 前置态",
            },
        },
        EcoOperationIntent::Reconnect => match disk_state {
            EcoDiskState::MissingEmpty => EcoAdmissionOutcome::ReconnectAllowed {
                expectation: EcoSlotExpectation::MissingEmpty,
                existing_envelope: None,
            },
            EcoDiskState::Envelope(env) => EcoAdmissionOutcome::ReconnectAllowed {
                expectation: EcoSlotExpectation::Exact {
                    slot_instance_id: env.slot_instance_id.clone(),
                    revision: env.revision,
                    expected_owner: env.owner_uid,
                    expected_status: env.status,
                },
                existing_envelope: Some(env.clone()),
            },
            EcoDiskState::LegacySplit {
                expected_sha256, ..
            } => EcoAdmissionOutcome::ReconnectAllowed {
                expectation: EcoSlotExpectation::LegacySplit {
                    expected_sha256: expected_sha256.clone(),
                },
                existing_envelope: None,
            },
            EcoDiskState::LegacyMergedForService {
                target: legacy_target,
                expected_merged_sha256,
                ..
            } if *legacy_target == target => EcoAdmissionOutcome::ReconnectAllowed {
                expectation: EcoSlotExpectation::LegacyMergedForService {
                    target,
                    expected_merged_sha256: expected_merged_sha256.clone(),
                },
                existing_envelope: None,
            },
            EcoDiskState::LegacyMergedForService { .. } => EcoAdmissionOutcome::Denied {
                reason: "LegacyMerged target 与当前请求服务不匹配",
            },
            EcoDiskState::CorruptReset {
                expected_corrupt_sha256,
            } => EcoAdmissionOutcome::ReconnectAllowed {
                expectation: EcoSlotExpectation::CorruptReset {
                    expected_corrupt_sha256: expected_corrupt_sha256.clone(),
                },
                existing_envelope: None,
            },
            EcoDiskState::CorruptMergedFallback {
                expected_merged_sha256,
            } => EcoAdmissionOutcome::ReconnectAllowed {
                expectation: EcoSlotExpectation::CorruptMergedFallback {
                    expected_merged_sha256: expected_merged_sha256.clone(),
                },
                existing_envelope: None,
            },
        },
    }
}

/// 表 B：使用指定后端执行条件 CAS 写入（逐目标迁移严格按先写 split 再缩减/退休 `eco:cookies` 顺序）。
pub fn cas_commit_eco_slot_with_backend(
    backend: &dyn SecretBackend,
    target: PersistedEcoService,
    expectation: &EcoSlotExpectation,
    mutation: EcoCasMutation,
) -> Result<EcoCasCommitOutcome> {
    let current = inspect_eco_slot_with_backend(backend, target)?;
    let matches_expectation = match (expectation, &current) {
        (EcoSlotExpectation::MissingEmpty, EcoDiskState::MissingEmpty) => true,
        (
            EcoSlotExpectation::Exact {
                slot_instance_id,
                revision,
                expected_owner,
                expected_status,
            },
            EcoDiskState::Envelope(env),
        ) => {
            env.service == target
                && env.slot_instance_id == *slot_instance_id
                && env.revision == *revision
                && env.owner_uid == *expected_owner
                && env.status == *expected_status
        }
        (
            EcoSlotExpectation::LegacySplit { expected_sha256 },
            EcoDiskState::LegacySplit {
                expected_sha256: actual,
                ..
            },
        ) => expected_sha256 == actual,
        (
            EcoSlotExpectation::LegacyMergedForService {
                target: exp_target,
                expected_merged_sha256,
            },
            EcoDiskState::LegacyMergedForService {
                target: act_target,
                expected_merged_sha256: actual,
                ..
            },
        ) => *exp_target == target && *act_target == target && expected_merged_sha256 == actual,
        (
            EcoSlotExpectation::CorruptReset {
                expected_corrupt_sha256,
            },
            EcoDiskState::CorruptReset {
                expected_corrupt_sha256: actual,
            },
        ) => expected_corrupt_sha256 == actual,
        (
            EcoSlotExpectation::CorruptMergedFallback {
                expected_merged_sha256,
            },
            EcoDiskState::CorruptMergedFallback {
                expected_merged_sha256: actual,
            },
        ) => expected_merged_sha256 == actual,
        _ => false,
    };

    if !matches_expectation {
        return Ok(EcoCasCommitOutcome::StaleConflict);
    }

    let next_envelope = match (expectation, &current, mutation) {
        (
            EcoSlotExpectation::Exact { .. },
            EcoDiskState::Envelope(cur),
            EcoCasMutation::RotateCookies { cookies },
        ) => {
            if cur.status != EcoSlotStatus::Active {
                bail!("仅 Active 信封允许执行 Cookie 轮换 CAS");
            }
            EcoSlotEnvelopeV1 {
                version: 1,
                service: target,
                slot_instance_id: cur.slot_instance_id.clone(),
                revision: cur.revision.saturating_add(1),
                profile_epoch: cur.profile_epoch,
                owner_uid: cur.owner_uid,
                status: EcoSlotStatus::Active,
                cookies,
            }
        }
        (
            EcoSlotExpectation::Exact { .. },
            EcoDiskState::Envelope(cur),
            EcoCasMutation::Revoke { owner_uid },
        ) => {
            if cur.owner_uid != owner_uid {
                return Ok(EcoCasCommitOutcome::StaleConflict);
            }
            EcoSlotEnvelopeV1 {
                version: 1,
                service: target,
                slot_instance_id: cur.slot_instance_id.clone(),
                revision: cur.revision.saturating_add(1),
                profile_epoch: cur.profile_epoch.saturating_add(1),
                owner_uid: cur.owner_uid,
                status: EcoSlotStatus::Revoked,
                cookies: Vec::new(),
            }
        }
        (_, _, EcoCasMutation::Revoke { .. } | EcoCasMutation::RotateCookies { .. }) => {
            bail!("RotateCookies 与 Revoke 仅允许基于 Exact 前置期待执行")
        }
        (
            EcoSlotExpectation::Exact { .. },
            EcoDiskState::Envelope(cur),
            EcoCasMutation::EstablishActive {
                owner_uid,
                cookies,
                rotate_slot_instance_id,
                explicit_slot_instance_id,
            },
        ) => {
            let explicit_id = explicit_slot_instance_id.filter(|s| !s.trim().is_empty());
            if rotate_slot_instance_id
                || cur.owner_uid != owner_uid
                || cur.status != EcoSlotStatus::Active
            {
                EcoSlotEnvelopeV1 {
                    version: 1,
                    service: target,
                    slot_instance_id: explicit_id.unwrap_or_else(new_eco_slot_instance_id),
                    revision: 1,
                    profile_epoch: 1,
                    owner_uid,
                    status: EcoSlotStatus::Active,
                    cookies,
                }
            } else {
                let kept_id = match explicit_id {
                    Some(id) if id != cur.slot_instance_id => id,
                    _ => cur.slot_instance_id.clone(),
                };
                EcoSlotEnvelopeV1 {
                    version: 1,
                    service: target,
                    slot_instance_id: kept_id,
                    revision: cur.revision.saturating_add(1),
                    profile_epoch: cur.profile_epoch,
                    owner_uid,
                    status: EcoSlotStatus::Active,
                    cookies,
                }
            }
        }
        (
            _,
            _,
            EcoCasMutation::EstablishActive {
                owner_uid,
                cookies,
                explicit_slot_instance_id,
                ..
            },
        ) => EcoSlotEnvelopeV1 {
            version: 1,
            service: target,
            slot_instance_id: explicit_slot_instance_id
                .filter(|s| !s.trim().is_empty())
                .unwrap_or_else(new_eco_slot_instance_id),
            revision: 1,
            profile_epoch: 1,
            owner_uid,
            status: EcoSlotStatus::Active,
            cookies,
        },
    };

    let bytes = serialize_eco_slot_envelope_checked(&next_envelope)?;
    let final_envelope: EcoSlotEnvelopeV1 = serde_json::from_slice(&bytes)
        .context("反序列化校验后的生态槽信封失败")?;

    // 如果是 LegacyMergedForService / CorruptMergedFallback，先落盘目标 split_key，再通过期望摘要二次 CAS 缩减/退休 eco:cookies 并透传 I/O 错误。
    match expectation {
        EcoSlotExpectation::LegacyMergedForService {
            expected_merged_sha256,
            ..
        } => {
            if !matches!(backend.get_secret_raw(target.split_key())?, RawSecretEntry::NoEntry) {
                return Ok(EcoCasCommitOutcome::StaleConflict);
            }
            backend.set_secret_raw(target.split_key(), &bytes)?;
            if let RawSecretEntry::Present(merged_bytes) =
                backend.get_secret_raw(ECO_COOKIES_SECRET_KEY)?
                && sha256_hex(&merged_bytes) == *expected_merged_sha256
                && let Ok(merged) = serde_json::from_slice::<Vec<StoredCookie>>(&merged_bytes)
            {
                let remaining: Vec<StoredCookie> = merged
                    .into_iter()
                    .filter(|c| {
                        !c.value.trim().is_empty()
                            && !is_tracking_cookie_name(&c.name)
                            && eco_slot_key_for_cookie(&c.name, &c.domain)
                                != Some(target.split_key())
                            && (eco_slot_key_for_cookie(&c.name, &c.domain)
                                == Some(ECO_CREDIT_SECRET_KEY)
                                || eco_slot_key_for_cookie(&c.name, &c.domain)
                                    == Some(ECO_CDK_SECRET_KEY))
                    })
                    .collect();
                if remaining.is_empty() {
                    backend.delete_secret(ECO_COOKIES_SECRET_KEY)?;
                } else {
                    let shrunk = serde_json::to_vec(&remaining)
                        .context("序列化缩减后的 legacy eco:cookies 失败")?;
                    if shrunk.len() <= MAX_CREDENTIAL_JSON_BYTES {
                        backend.set_secret_raw(ECO_COOKIES_SECRET_KEY, &shrunk)?;
                    } else {
                        bail!(
                            "缩减后 legacy eco:cookies 体积 ({} 字节) 超出上限",
                            shrunk.len()
                        );
                    }
                }
            }
        }
        EcoSlotExpectation::CorruptMergedFallback {
            expected_merged_sha256,
        } => {
            backend.set_secret_raw(target.split_key(), &bytes)?;
            if let RawSecretEntry::Present(merged_bytes) =
                backend.get_secret_raw(ECO_COOKIES_SECRET_KEY)?
                && sha256_hex(&merged_bytes) == *expected_merged_sha256
            {
                backend.delete_secret(ECO_COOKIES_SECRET_KEY)?;
            }
        }
        _ => {
            backend.set_secret_raw(target.split_key(), &bytes)?;
        }
    }

    Ok(EcoCasCommitOutcome::Committed(final_envelope))
}

/// 当旧合并槽 `eco:cookies` 中已不存在任何需要持久化的目标服务（Credit / Cdk）Cookie（例如仅剩 Connect 或无关垃圾）时，
/// 基于期望摘要二次 CAS 安全清理该遗留合并槽。
pub fn prune_stale_legacy_eco_merged_if_empty_targets(
    backend: &dyn SecretBackend,
    _permit: &WritePermit<'_>,
) -> Result<bool> {
    let RawSecretEntry::Present(merged_bytes) =
        backend.get_secret_raw(ECO_COOKIES_SECRET_KEY)?
    else {
        return Ok(false);
    };
    let expected_sha = sha256_hex(&merged_bytes);
    let has_persisted_target = serde_json::from_slice::<Vec<StoredCookie>>(&merged_bytes)
        .ok()
        .is_some_and(|list| {
            list.iter().any(|c| {
                !c.value.trim().is_empty()
                    && !is_tracking_cookie_name(&c.name)
                    && matches!(
                        eco_slot_key_for_cookie(&c.name, &c.domain),
                        Some(ECO_CREDIT_SECRET_KEY) | Some(ECO_CDK_SECRET_KEY)
                    )
            })
        });
    if has_persisted_target {
        return Ok(false);
    }
    if let RawSecretEntry::Present(recheck_bytes) =
        backend.get_secret_raw(ECO_COOKIES_SECRET_KEY)?
        && sha256_hex(&recheck_bytes) == expected_sha
    {
        backend.delete_secret(ECO_COOKIES_SECRET_KEY)?;
        return Ok(true);
    }
    Ok(false)
}

/// 在持有效 `WritePermit` 与用户级短事务锁的前提下，对真实 Keyring 执行生态槽 CAS 写入。
pub fn cas_commit_eco_slot_with_permit(
    permit: &WritePermit<'_>,
    target: PersistedEcoService,
    expectation: &EcoSlotExpectation,
    mutation: EcoCasMutation,
) -> Result<EcoCasCommitOutcome> {
    permit.with_tx_lock(|| {
        cas_commit_eco_slot_with_backend(&KeyringSecretBackend, target, expectation, mutation)
    })
}

/// 将 Linux.do 生态关联子站 Cookie 按子站独立槽位裁剪并存入 Windows 凭据管理器（兼容旧路径，Batch 3 收口）。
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
            ..Default::default()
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
            ..Default::default()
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
            ..Default::default()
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

        let legacy = mk_dom(".linux.do", "not_exact_ldc_session", "tok", true);
        assert_eq!(eco_slot_key_for_cookie(&legacy.name, &legacy.domain), None);
        assert_eq!(
            eco_slot_key_for_cookie("linux_do_credit_session_id", "evil.linux.do"),
            None
        );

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
    fn cookie_identity_key_preserves_case_and_distinguishes_leading_dot() {
        let a = cookie_identity_key("SessionID", ".credit.linux.do", "/");
        let b = cookie_identity_key("sessionid", "credit.linux.do", "/");
        let c = cookie_identity_key("SessionID", "credit.linux.do", "");
        let d = cookie_identity_key("SessionID", "CREDIT.LINUX.DO.", "/");
        assert_ne!(a, b);
        assert_ne!(a, c);
        assert_eq!(c, d);
    }

    #[derive(Default)]
    struct MockSecretBackend {
        entries: std::sync::Mutex<std::collections::HashMap<String, Vec<u8>>>,
        fail_reads_for: std::sync::Mutex<std::collections::HashSet<String>>,
        fail_writes_for: std::sync::Mutex<std::collections::HashSet<String>>,
        fail_deletes_for: std::sync::Mutex<std::collections::HashSet<String>>,
    }

    impl MockSecretBackend {
        fn put_raw(&self, key: &str, bytes: Vec<u8>) {
            self.entries
                .lock()
                .unwrap()
                .insert(key.to_string(), bytes);
        }
        fn get_raw_opt(&self, key: &str) -> Option<Vec<u8>> {
            self.entries.lock().unwrap().get(key).cloned()
        }
        fn fail_reads(&self, key: &str) {
            self.fail_reads_for
                .lock()
                .unwrap()
                .insert(key.to_string());
        }
        fn fail_deletes(&self, key: &str) {
            self.fail_deletes_for
                .lock()
                .unwrap()
                .insert(key.to_string());
        }
    }

    impl SecretBackend for MockSecretBackend {
        fn get_secret_raw(&self, key: &str) -> Result<RawSecretEntry> {
            if self.fail_reads_for.lock().unwrap().contains(key) {
                bail!("模拟后端凭据管理器错误: {key}");
            }
            match self.entries.lock().unwrap().get(key) {
                Some(bytes) => Ok(RawSecretEntry::Present(bytes.clone())),
                None => Ok(RawSecretEntry::NoEntry),
            }
        }
        fn set_secret_raw(&self, key: &str, bytes: &[u8]) -> Result<()> {
            if self.fail_writes_for.lock().unwrap().contains(key) {
                bail!("模拟后端写凭据错误: {key}");
            }
            self.entries
                .lock()
                .unwrap()
                .insert(key.to_string(), bytes.to_vec());
            Ok(())
        }
        fn delete_secret(&self, key: &str) -> Result<()> {
            if self.fail_deletes_for.lock().unwrap().contains(key) {
                bail!("模拟后端删凭据错误: {key}");
            }
            self.entries.lock().unwrap().remove(key);
            Ok(())
        }
    }

    fn mk_exact_credit_cookie(val: &str) -> StoredCookie {
        StoredCookie {
            name: "linux_do_credit_session_id".to_string(),
            value: val.to_string(),
            domain: "credit.linux.do".to_string(),
            path: "/".to_string(),
            secure: true,
            http_only: true,
            expires_at_unix: None,
        }
    }

    fn mk_exact_cdk_cookie(val: &str) -> StoredCookie {
        StoredCookie {
            name: "linux_do_cdk_session_id".to_string(),
            value: val.to_string(),
            domain: "cdk.linux.do".to_string(),
            path: "/".to_string(),
            secure: true,
            http_only: true,
            expires_at_unix: None,
        }
    }

    #[test]
    fn eco_slot_cas_handles_legacy_split_merged_corrupt_aba_and_backend_err_fail_closed() {
        let backend = MockSecretBackend::default();

        // 1. 后端错误必须 fail-closed
        backend.fail_reads(ECO_CREDIT_SECRET_KEY);
        assert!(inspect_eco_slot_with_backend(&backend, PersistedEcoService::Credit).is_err());
        backend.fail_reads_for.lock().unwrap().clear();

        // 2. merged 中含 Credit + CDK 双服务：先迁移 Credit，再单独连接/迁移 CDK，最后 retired eco:cookies
        let merged_bytes = serde_json::to_vec(&vec![
            mk_exact_credit_cookie("cred_v1"),
            mk_exact_cdk_cookie("cdk_v1"),
        ])
        .unwrap();
        backend.put_raw(ECO_COOKIES_SECRET_KEY, merged_bytes);

        let disk_credit =
            inspect_eco_slot_with_backend(&backend, PersistedEcoService::Credit).unwrap();
        let EcoAdmissionOutcome::LegacyProbeAllowed { expectation, .. } =
            evaluate_eco_intent_admission(
                EcoOperationIntent::LegacyProbe,
                PersistedEcoService::Credit,
                42,
                &disk_credit,
            )
        else {
            panic!("应当允许 Credit LegacyMerged 探测");
        };
        // NormalQuery 对 Legacy 必须拒绝
        assert!(matches!(
            evaluate_eco_intent_admission(
                EcoOperationIntent::NormalQuery,
                PersistedEcoService::Credit,
                42,
                &disk_credit,
            ),
            EcoAdmissionOutcome::Denied { .. }
        ));

        let EcoCasCommitOutcome::Committed(env_credit) = cas_commit_eco_slot_with_backend(
            &backend,
            PersistedEcoService::Credit,
            &expectation,
            EcoCasMutation::EstablishActive {
                owner_uid: 42,
                cookies: vec![mk_exact_credit_cookie("cred_v1")],
                rotate_slot_instance_id: true,
                explicit_slot_instance_id: None,
            },
        )
        .unwrap()
        else {
            panic!("Credit LegacyMerged CAS 应成功");
        };
        assert_eq!(env_credit.revision, 1);
        // 迁移后 eco:cookies 应仍保留 CDK 条目
        let remaining_merged: Vec<StoredCookie> =
            serde_json::from_slice(&backend.get_raw_opt(ECO_COOKIES_SECRET_KEY).unwrap()).unwrap();
        assert_eq!(remaining_merged.len(), 1);
        assert_eq!(remaining_merged[0].name, "linux_do_cdk_session_id");

        // 迁移 CDK 后，eco:cookies 应完整退休删除
        let disk_cdk = inspect_eco_slot_with_backend(&backend, PersistedEcoService::Cdk).unwrap();
        let EcoAdmissionOutcome::LegacyProbeAllowed {
            expectation: cdk_exp,
            ..
        } = evaluate_eco_intent_admission(
            EcoOperationIntent::LegacyProbe,
            PersistedEcoService::Cdk,
            42,
            &disk_cdk,
        )
        else {
            panic!("应当允许 CDK LegacyMerged 探测");
        };
        cas_commit_eco_slot_with_backend(
            &backend,
            PersistedEcoService::Cdk,
            &cdk_exp,
            EcoCasMutation::EstablishActive {
                owner_uid: 42,
                cookies: vec![mk_exact_cdk_cookie("cdk_v1")],
                rotate_slot_instance_id: true,
                explicit_slot_instance_id: None,
            },
        )
        .unwrap();
        assert!(backend.get_raw_opt(ECO_COOKIES_SECRET_KEY).is_none());

        // 3. 破坏 Credit 槽字节：自动路径（NormalQuery & LegacyProbe）一律拒绝；
        //    Reconnect 走 CorruptReset 生成全新 slot_instance_id 并阻止旧 Exact ABA 复认。
        backend.put_raw(ECO_CREDIT_SECRET_KEY, b"   \xffbroken".to_vec());
        let corrupt_disk =
            inspect_eco_slot_with_backend(&backend, PersistedEcoService::Credit).unwrap();
        assert!(matches!(
            corrupt_disk,
            EcoDiskState::CorruptReset { .. }
        ));
        assert!(matches!(
            evaluate_eco_intent_admission(
                EcoOperationIntent::LegacyProbe,
                PersistedEcoService::Credit,
                42,
                &corrupt_disk,
            ),
            EcoAdmissionOutcome::Denied { .. }
        ));
        let EcoAdmissionOutcome::ReconnectAllowed {
            expectation: corrupt_exp,
            ..
        } = evaluate_eco_intent_admission(
            EcoOperationIntent::Reconnect,
            PersistedEcoService::Credit,
            42,
            &corrupt_disk,
        )
        else {
            panic!("显式重连必须允许 CorruptReset");
        };
        let EcoCasCommitOutcome::Committed(rebuilt_env) = cas_commit_eco_slot_with_backend(
            &backend,
            PersistedEcoService::Credit,
            &corrupt_exp,
            EcoCasMutation::EstablishActive {
                owner_uid: 42,
                cookies: vec![mk_exact_credit_cookie("cred_v2")],
                rotate_slot_instance_id: true,
                explicit_slot_instance_id: None,
            },
        )
        .unwrap()
        else {
            panic!("CorruptReset CAS 应重建成功");
        };
        assert_ne!(rebuilt_env.slot_instance_id, env_credit.slot_instance_id);
        assert_eq!(rebuilt_env.revision, 1);

        // 旧 Exact（即使同 owner_uid=42, rev=1）携带旧 slot_instance_id 迟到尝试撤销必须被拒绝（防 ABA）
        let stale_revoke = cas_commit_eco_slot_with_backend(
            &backend,
            PersistedEcoService::Credit,
            &EcoSlotExpectation::Exact {
                slot_instance_id: env_credit.slot_instance_id.clone(),
                revision: 1,
                expected_owner: 42,
                expected_status: EcoSlotStatus::Active,
            },
            EcoCasMutation::Revoke { owner_uid: 42 },
        )
        .unwrap();
        assert_eq!(stale_revoke, EcoCasCommitOutcome::StaleConflict);

        // 4. 校验超长 Cookie 无法完整装入整信封 2400B 时必须明确报错，绝不悄悄丢失精确认证 Cookie 声明成功
        let huge_credit = mk_exact_credit_cookie(&"x".repeat(MAX_CREDENTIAL_JSON_BYTES));
        let oversize_env = EcoSlotEnvelopeV1 {
            version: 1,
            service: PersistedEcoService::Credit,
            slot_instance_id: new_eco_slot_instance_id(),
            revision: 1,
            profile_epoch: 1,
            owner_uid: 42,
            status: EcoSlotStatus::Active,
            cookies: vec![huge_credit],
        };
        assert!(serialize_eco_slot_envelope_checked(&oversize_env).is_err());

        // 5. 空载荷 Present(vec![]) 区分于 NoEntry，也进入 CorruptReset（与非空损坏同属显式重建集合）
        backend.put_raw(ECO_CREDIT_SECRET_KEY, Vec::new());
        assert!(matches!(
            inspect_eco_slot_with_backend(&backend, PersistedEcoService::Credit).unwrap(),
            EcoDiskState::CorruptReset { .. }
        ));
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

    #[test]
    fn persisted_session_and_cookie_debug_redacts_secrets() {
        let sess = PersistedSession {
            site_origin: "https://linux.do".to_string(),
            username: Some("neo".to_string()),
            user_agent: "UA".to_string(),
            csrf_token: Some("SECRET_CSRF_TOKEN_999".to_string()),
            accept_language: None,
            cookies: vec![mk_cookie("_t", "SECRET_AUTH_TOKEN_XYZ")],
            persisted_instance_id: Some("a".repeat(32)),
            cleared_fence_id: None,
            persisted_write_tx_id: Some("1234567890abcdef".to_string()),
        };
        let dbg = format!("{sess:?}");
        assert!(!dbg.contains("SECRET_CSRF_TOKEN_999"));
        assert!(!dbg.contains("SECRET_AUTH_TOKEN_XYZ"));
        assert!(dbg.contains("<redacted>"));
        assert!(dbg.contains("persisted_write_tx_id"));

        let cookie_dbg = format!("{:?}", sess.cookies[0]);
        assert!(!cookie_dbg.contains("SECRET_AUTH_TOKEN_XYZ"));
        assert!(cookie_dbg.contains("<redacted:"));
    }

    #[test]
    fn compact_session_supports_legacy_none_and_2400b_tail_trim_with_wtx() {
        // 1. 旧盘 JSON 无 3 个紧凑元数据字段时反序列化兼容为 None
        let legacy_json = r#"{"site_origin":"https://linux.do","username":"neo","user_agent":"UA","csrf_token":null,"cookies":[]}"#;
        let parsed: PersistedSession = serde_json::from_str(legacy_json).unwrap();
        assert_eq!(parsed.persisted_instance_id, None);
        assert_eq!(parsed.cleared_fence_id, None);
        assert_eq!(parsed.persisted_write_tx_id, None);

        // 2. 携带 32 hex inst + 32 hex fence + 16 hex wtx（serialize rename="wtx" 约 ~25B），
        // 第 3 级裁剪剥离次要 metadata 后仍能稳定落盘 <= 2400B 并完整保留三紧凑字段与 `_t`
        let sess = PersistedSession {
            site_origin: "https://linux.do".to_string(),
            username: Some("neo".to_string()),
            user_agent: "U".repeat(250),
            csrf_token: Some("stripped".to_string()),
            accept_language: Some("L".repeat(200)),
            cookies: vec![
                mk_cookie("_t", &"T".repeat(1650)),
                mk_cookie("cf_clearance", &"C".repeat(500)),
                mk_cookie("_forum_session", &"F".repeat(400)),
            ],
            persisted_instance_id: Some("1".repeat(32)),
            cleared_fence_id: Some("2".repeat(32)),
            persisted_write_tx_id: Some("a".repeat(16)),
        };
        let json = compact_session_for_storage(&sess).unwrap();
        assert!(json.len() <= MAX_CREDENTIAL_JSON_BYTES);
        assert!(json.contains("\"wtx\":"));
        let decoded: PersistedSession = serde_json::from_str(&json).unwrap();
        assert_eq!(decoded.persisted_instance_id.as_deref(), Some("1".repeat(32).as_str()));
        assert_eq!(decoded.cleared_fence_id.as_deref(), Some("2".repeat(32).as_str()));
        assert_eq!(decoded.persisted_write_tx_id.as_deref(), Some("a".repeat(16).as_str()));
        assert!(decoded.cookies.iter().any(|c| c.name == "_t"));
    }

    #[test]
    fn raw_digest_load_matches_exact_compacted_set_secret_bytes() {
        let backend = MockSecretBackend::default();
        let sess = PersistedSession {
            site_origin: "https://linux.do".to_string(),
            username: Some("alice".to_string()),
            user_agent: "UA".to_string(),
            csrf_token: Some("ignored".to_string()),
            accept_language: Some("zh-CN".to_string()),
            cookies: vec![
                mk_cookie("_t", "tok_alice"),
                mk_cookie("cf_clearance", "cf_alice"),
                mk_cookie("_ga", "dropped_tracking"),
            ],
            persisted_instance_id: Some("f".repeat(32)),
            cleared_fence_id: None,
            persisted_write_tx_id: Some("0123456789abcdef".to_string()),
        };

        let expected_bytes = compact_session_bytes_for_storage(&sess).unwrap();
        let expected_digest = sha256_digest(&expected_bytes);
        let written_digest =
            save_session_to_backend_returning_digest(&backend, "account:alice", &sess).unwrap();
        assert_eq!(written_digest, expected_digest);

        let (loaded, read_digest) =
            load_session_with_raw_digest_from_backend(&backend, "account:alice")
                .unwrap()
                .unwrap();
        assert_eq!(read_digest, written_digest);
        assert_eq!(loaded.persisted_write_tx_id.as_deref(), Some("0123456789abcdef"));

        // wtx 无关字节等价比较
        let mut sess2 = sess.clone();
        sess2.persisted_write_tx_id = Some("fedcba9876543210".to_string());
        assert_eq!(
            compact_session_bytes_without_wtx(&sess).unwrap(),
            compact_session_bytes_without_wtx(&sess2).unwrap()
        );
    }

    #[test]
    fn legacy_merged_and_corrupt_eco_cas_verify_sha_and_propagate_io_errors() {
        let backend = MockSecretBackend::default();
        let merged_bytes = serde_json::to_vec(&vec![mk_exact_credit_cookie("cred_only")]).unwrap();
        backend.put_raw(ECO_COOKIES_SECRET_KEY, merged_bytes);
        backend.fail_deletes(ECO_COOKIES_SECRET_KEY);

        let disk = inspect_eco_slot_with_backend(&backend, PersistedEcoService::Credit).unwrap();
        let EcoAdmissionOutcome::LegacyProbeAllowed { expectation, .. } =
            evaluate_eco_intent_admission(
                EcoOperationIntent::LegacyProbe,
                PersistedEcoService::Credit,
                77,
                &disk,
            )
        else {
            panic!("should allow LegacyProbe");
        };

        let explicit_id = "deadbeefdeadbeefdeadbeefdeadbeef".to_string();
        let err = cas_commit_eco_slot_with_backend(
            &backend,
            PersistedEcoService::Credit,
            &expectation,
            EcoCasMutation::EstablishActive {
                owner_uid: 77,
                cookies: vec![mk_exact_credit_cookie("cred_only")],
                rotate_slot_instance_id: true,
                explicit_slot_instance_id: Some(explicit_id.clone()),
            },
        )
        .unwrap_err();
        assert!(err.to_string().contains("模拟后端删凭据错误"));
        let env = match inspect_eco_slot_with_backend(&backend, PersistedEcoService::Credit).unwrap()
        {
            EcoDiskState::Envelope(e) => e,
            other => panic!("split slot should already be written, got {other:?}"),
        };
        assert_eq!(env.slot_instance_id, explicit_id);

        // 清理错误解除后测试二次 CAS 保护：若期间 eco:cookies 已被外部更新成新 sha，不会误删新值
        backend.fail_deletes_for.lock().unwrap().clear();
        let corrupt_bytes = b"{broken".to_vec();
        let corrupt_sha = sha256_hex(&corrupt_bytes);
        backend.put_raw(ECO_COOKIES_SECRET_KEY, corrupt_bytes);
        let outcome = cas_commit_eco_slot_with_backend(
            &backend,
            PersistedEcoService::Credit,
            &EcoSlotExpectation::Exact {
                slot_instance_id: explicit_id.clone(),
                revision: env.revision,
                expected_owner: 77,
                expected_status: EcoSlotStatus::Active,
            },
            EcoCasMutation::EstablishActive {
                owner_uid: 77,
                cookies: vec![mk_exact_credit_cookie("cred_v2")],
                rotate_slot_instance_id: false,
                explicit_slot_instance_id: None,
            },
        )
        .unwrap();
        assert!(matches!(outcome, EcoCasCommitOutcome::Committed(_)));
        assert_eq!(
            sha256_hex(&backend.get_raw_opt(ECO_COOKIES_SECRET_KEY).unwrap()),
            corrupt_sha
        );
    }
}
