//! 线程安全的 `wreq::cookie::CookieStore` 实现，支持与持久化会话双向同步及 RFC 6265 同源匹配。

use std::{
    collections::HashMap,
    sync::{
        Arc, RwLock,
        atomic::{AtomicU64, Ordering},
    },
};

use chrono::Utc;
use linuxdo_core::credentials::{
    StoredCookie, eco_slot_key_for_cookie, filter_essential_cookies, is_eco_cookie,
    is_essential_cookie_name,
};
use wreq::{
    Uri, Version,
    cookie::{CookieStore, Cookies},
    header::HeaderValue,
};

use crate::client::parse_http_date_utc;

#[derive(Debug, Clone)]
pub(crate) enum RecordedCookieMutation {
    Set(StoredCookie),
    Remove {
        name: String,
        domain: String,
        path: String,
    },
}

#[derive(Debug, Clone)]
pub(crate) struct SequencedCookieMutation {
    pub(crate) seq: u64,
    pub(crate) mutation: RecordedCookieMutation,
}

#[derive(Debug, Default)]
struct CookieStoreState {
    cookies: Vec<StoredCookie>,
    /// 记录每个规范化 Cookie 键最近一次生效变更（含删除）的单调因果序号，防止迟到响应逆序覆写。
    key_seqs: HashMap<(String, String, String), u64>,
    /// 全库重置或整体置换时的全局基线序号；任何 `seq <= baseline_seq` 的延迟变更一律拒绝。
    baseline_seq: u64,
}

/// 共享 Cookie 存储器：承载登录态（`_t`）、过盾凭据（`cf_clearance`）与服务端轮换 Cookie。
#[derive(Debug)]
pub struct SharedCookieStore {
    state: RwLock<CookieStoreState>,
    auth_version: AtomicU64,
    core_auth_version: AtomicU64,
    core_auth_changed: Arc<tokio::sync::Notify>,
    eco_version: AtomicU64,
    seq_counter: Arc<AtomicU64>,
}

impl Default for SharedCookieStore {
    fn default() -> Self {
        Self::new()
    }
}

impl SharedCookieStore {
    pub fn new() -> Self {
        Self {
            state: RwLock::new(CookieStoreState::default()),
            auth_version: AtomicU64::new(0),
            core_auth_version: AtomicU64::new(0),
            core_auth_changed: Arc::new(tokio::sync::Notify::new()),
            eco_version: AtomicU64::new(0),
            seq_counter: Arc::new(AtomicU64::new(1)),
        }
    }

    /// 从已有 Cookie 列表创建独立隔离快照存储器（不与主存储共享提交序列，绝不回写主存储）。
    pub(crate) fn from_snapshot(cookies: Vec<StoredCookie>) -> Self {
        Self {
            state: RwLock::new(CookieStoreState {
                cookies,
                key_seqs: HashMap::new(),
                baseline_seq: 0,
            }),
            auth_version: AtomicU64::new(0),
            core_auth_version: AtomicU64::new(0),
            core_auth_changed: Arc::new(tokio::sync::Notify::new()),
            eco_version: AtomicU64::new(0),
            seq_counter: Arc::new(AtomicU64::new(1)),
        }
    }

    /// 为写作用域快照创建 Cookie 存储器：共享主存储单调序列源，用于捕获响应头因果顺序并即时条件提交。
    pub(crate) fn from_write_scope_snapshot(
        cookies: Vec<StoredCookie>,
        seq_counter: Arc<AtomicU64>,
    ) -> Self {
        Self {
            state: RwLock::new(CookieStoreState {
                cookies,
                key_seqs: HashMap::new(),
                baseline_seq: 0,
            }),
            auth_version: AtomicU64::new(0),
            core_auth_version: AtomicU64::new(0),
            core_auth_changed: Arc::new(tokio::sync::Notify::new()),
            eco_version: AtomicU64::new(0),
            seq_counter,
        }
    }

    pub(crate) fn seq_counter(&self) -> &Arc<AtomicU64> {
        &self.seq_counter
    }

    #[cfg(test)]
    pub(crate) fn seq_watermarks(&self) -> (u64, usize, u64) {
        let next_seq = self.seq_counter.load(Ordering::SeqCst);
        let (baseline_seq, key_count) = self
            .state
            .read()
            .map(|g| (g.baseline_seq, g.key_seqs.len()))
            .unwrap_or((0, 0));
        (next_seq, key_count, baseline_seq)
    }

    /// 分配单调递增因果序号（从 1 开始）。
    pub(crate) fn allocate_seq(&self) -> u64 {
        self.seq_counter.fetch_add(1, Ordering::SeqCst)
    }

    fn bump_versions(&self, auth_changed: bool, core_auth_changed: bool, eco_changed: bool) {
        if auth_changed {
            self.auth_version.fetch_add(1, Ordering::Relaxed);
        }
        if core_auth_changed {
            self.core_auth_version.fetch_add(1, Ordering::Relaxed);
            self.core_auth_changed.notify_one();
        }
        if eco_changed {
            self.eco_version.fetch_add(1, Ordering::Relaxed);
        }
    }
    pub(crate) fn core_auth_changed(&self) -> Arc<tokio::sync::Notify> {
        Arc::clone(&self.core_auth_changed)
    }


    /// 仅当某变更的因果序号严格更新于目标键最新序号（且大于整库重置基线）时才应用到本存储，防止逆序覆写。
    pub(crate) fn apply_sequenced_mutations_if_newer(
        &self,
        mutations: &[SequencedCookieMutation],
    ) -> bool {
        if mutations.is_empty() {
            return false;
        }
        let mut any_changed = false;
        let mut auth_changed = false;
        let mut core_auth_changed = false;
        let mut eco_changed = false;
        if let Ok(mut guard) = self.state.write() {
            for item in mutations {
                let key = cookie_seq_key(&item.mutation);
                let floor = guard
                    .key_seqs
                    .get(&key)
                    .copied()
                    .unwrap_or(0)
                    .max(guard.baseline_seq);
                if item.seq <= floor {
                    continue;
                }
                let impact = apply_cookie_mutation(&mut guard.cookies, &item.mutation);
                guard.key_seqs.insert(key, item.seq);
                any_changed |= impact.changed;
                auth_changed |= impact.essential_changed;
                core_auth_changed |= impact.core_auth_changed;
                eco_changed |= impact.eco_changed;
            }
        }
        self.bump_versions(auth_changed, core_auth_changed, eco_changed);
        any_changed
    }

    /// 查询指定 Cookie 名称在当前存储中记录到的最新变更/重置水位序号（用于与 CSRF 响应序号配对核验）。
    pub(crate) fn latest_mutation_seq_for_cookie_name(&self, name: &str) -> u64 {
        self.state
            .read()
            .map(|guard| {
                let key_max = guard
                    .key_seqs
                    .iter()
                    .filter(|((cookie_name, _, _), _)| cookie_name == name)
                    .map(|(_, seq)| *seq)
                    .max()
                    .unwrap_or(0);
                key_max.max(guard.baseline_seq)
            })
            .unwrap_or(0)
    }

    pub fn auth_version(&self) -> u64 {
        self.auth_version.load(Ordering::Relaxed)
    }

    /// 核心会话认证 Cookie（`_t` / `_forum_session`）真实新增、值变更或删除的单调版本号。
    ///
    /// Cloudflare（`cf_clearance` / `__cf_bm` / `cf_use_ob`）、统计 Cookie 及仅续期过期时间戳的写入不会推进此版本。
    pub fn core_auth_version(&self) -> u64 {
        self.core_auth_version.load(Ordering::Relaxed)
    }

    pub fn eco_version(&self) -> u64 {
        self.eco_version.load(Ordering::Relaxed)
    }

    /// 整体替换内存中的 Cookie 集合（通常在跨站重置时调用）。
    pub fn replace_all(&self, new_cookies: Vec<StoredCookie>) {
        if let Ok(mut guard) = self.state.write() {
            let seq = self.allocate_seq();
            guard.cookies = new_cookies;
            guard.key_seqs.clear();
            guard.baseline_seq = seq;
        }
    }

    /// 同源刷新或过盾后替换主站等 Cookie，同时保留既有生态子站 Cookie（防止误抹 LDC/CDK/Connect 授权）。
    pub fn replace_main_preserving_eco(&self, new_cookies: Vec<StoredCookie>) {
        if let Ok(mut guard) = self.state.write() {
            let seq = self.allocate_seq();
            let mut merged: Vec<StoredCookie> = guard
                .cookies
                .iter()
                .filter(|c| is_eco_cookie(c))
                .cloned()
                .collect();
            for cookie in new_cookies {
                upsert_cookie_inner(&mut merged, cookie);
            }
            guard.cookies = merged;
            guard.key_seqs.clear();
            guard.baseline_seq = seq;
        }
    }

    /// 精准清除属于指定生态槽位的 Cookie，并递增生态版本号。
    pub fn remove_eco_cookies_for_slot(&self, slot_key: &str) {
        let changed = if let Ok(mut guard) = self.state.write() {
            let seq = self.allocate_seq();
            let mut removed_keys = Vec::new();
            let before = guard.cookies.len();
            guard.cookies.retain(|c| {
                let matched = eco_slot_key_for_cookie(&c.name, &c.domain) == Some(slot_key);
                if matched {
                    removed_keys.push(cookie_seq_key_parts(&c.name, &c.domain, &c.path));
                }
                !matched
            });
            for key in removed_keys {
                guard.key_seqs.insert(key, seq);
            }
            guard.cookies.len() != before
        } else {
            false
        };
        if changed {
            self.eco_version.fetch_add(1, Ordering::Relaxed);
        }
    }

    /// 批量合并导入 Cookie，同名同域覆盖更新。
    pub fn upsert_many(&self, incoming: &[StoredCookie]) {
        let mut auth_changed = false;
        let mut core_auth_changed = false;
        let mut eco_changed = false;
        if let Ok(mut guard) = self.state.write() {
            for cookie in incoming {
                let seq = self.allocate_seq();
                let key = cookie_seq_key_parts(&cookie.name, &cookie.domain, &cookie.path);
                guard.key_seqs.insert(key, seq);
                let (changed, value_changed) =
                    upsert_cookie_inner_with_value_change(&mut guard.cookies, cookie.clone());
                if changed {
                    if is_essential_cookie_name(&cookie.name) {
                        auth_changed = true;
                    }
                    if value_changed && is_core_auth_cookie_name(&cookie.name) {
                        core_auth_changed = true;
                    }
                    if is_eco_cookie(cookie) {
                        eco_changed = true;
                    }
                }
            }
        }
        self.bump_versions(auth_changed, core_auth_changed, eco_changed);
    }

    /// 清空全部内存 Cookie。
    pub fn clear(&self) {
        if let Ok(mut guard) = self.state.write() {
            let seq = self.allocate_seq();
            guard.cookies.clear();
            guard.key_seqs.clear();
            guard.baseline_seq = seq;
        }
    }

    /// 导出全部当前内存 Cookie 快照。
    pub fn export_all(&self) -> Vec<StoredCookie> {
        self.state
            .read()
            .map(|g| g.cookies.clone())
            .unwrap_or_default()
    }

    /// 导出未过期的核心认证与过盾 Cookie（供写入 Windows 凭据管理器）。
    pub fn export_essential(&self) -> Vec<StoredCookie> {
        let now_unix = Utc::now().timestamp();
        let all: Vec<StoredCookie> = self
            .export_all()
            .into_iter()
            .filter(|c| !is_cookie_expired(c, now_unix))
            .collect();
        filter_essential_cookies(&all)
    }

    /// 导出需要预注入进 WebView2 窗口的有效 Cookie（主站登录/过盾 + 生态子站，过滤空值与已过期）。
    pub fn export_for_webview(&self) -> Vec<StoredCookie> {
        let now_unix = Utc::now().timestamp();
        self.export_all()
            .into_iter()
            .filter(|c| {
                !c.name.trim().is_empty()
                    && !c.value.is_empty()
                    && !is_cookie_expired(c, now_unix)
            })
            .collect()
    }

    /// 当前是否持有未过期且有效的登录令牌 `_t`。
    pub fn has_auth_token(&self) -> bool {
        self.has_auth_token_at(Utc::now().timestamp())
    }

    /// 判断对指定目标 URI 是否持有有效且可发送的登录令牌 `_t`。
    pub fn has_auth_token_for_uri(&self, uri: &Uri) -> bool {
        self.has_auth_token_for_uri_at(uri, Utc::now().timestamp())
    }

    pub(crate) fn has_auth_token_for_uri_at(&self, uri: &Uri, now_unix: i64) -> bool {
        self.state
            .read()
            .map(|g| {
                g.cookies
                    .iter()
                    .any(|c| c.name == "_t" && cookie_matches_uri(c, uri, now_unix))
            })
            .unwrap_or(false)
    }

    fn has_auth_token_at(&self, now_unix: i64) -> bool {
        self.state
            .read()
            .map(|g| {
                g.cookies.iter().any(|c| {
                    c.name == "_t"
                        && synthetic_uri_for_cookie(c)
                            .is_some_and(|uri| cookie_matches_uri(c, &uri, now_unix))
                })
            })
            .unwrap_or(false)
    }

    /// 当前是否持有有效未过期的 Cloudflare 通行 Cookie `cf_clearance`（与实际发送规则同源）。
    pub fn has_cf_clearance(&self) -> bool {
        self.has_cf_clearance_at(Utc::now().timestamp())
    }

    /// 判断对指定目标 URI 是否持有有效且符合 RFC 6265 发送条件的 `cf_clearance`。
    pub fn has_cf_clearance_for_uri(&self, uri: &Uri) -> bool {
        self.has_cf_clearance_for_uri_at(uri, Utc::now().timestamp())
    }

    pub(crate) fn has_cf_clearance_for_uri_at(&self, uri: &Uri, now_unix: i64) -> bool {
        self.state
            .read()
            .map(|g| {
                g.cookies
                    .iter()
                    .any(|c| c.name == "cf_clearance" && cookie_matches_uri(c, uri, now_unix))
            })
            .unwrap_or(false)
    }

    fn has_cf_clearance_at(&self, now_unix: i64) -> bool {
        self.state
            .read()
            .map(|g| {
                g.cookies.iter().any(|c| {
                    c.name == "cf_clearance"
                        && synthetic_uri_for_cookie(c)
                            .is_some_and(|uri| cookie_matches_uri(c, &uri, now_unix))
                })
            })
            .unwrap_or(false)
    }

    pub(crate) fn set_cookies_with_seq_and_mutations(
        &self,
        cookie_headers: &mut dyn Iterator<Item = &HeaderValue>,
        uri: &Uri,
        collect_mutations: bool,
    ) -> (u64, Vec<SequencedCookieMutation>) {
        self.set_cookies_at_with_seq_and_mutations(
            cookie_headers,
            uri,
            Utc::now().timestamp(),
            collect_mutations,
        )
    }

    #[cfg(test)]
    pub(crate) fn set_cookies_with_seq(
        &self,
        cookie_headers: &mut dyn Iterator<Item = &HeaderValue>,
        uri: &Uri,
    ) -> u64 {
        self.set_cookies_with_seq_and_mutations(cookie_headers, uri, false)
            .0
    }

    pub(crate) fn set_cookies_at(
        &self,
        cookie_headers: &mut dyn Iterator<Item = &HeaderValue>,
        uri: &Uri,
        now_unix: i64,
    ) {
        let _ = self.set_cookies_at_with_seq_and_mutations(cookie_headers, uri, now_unix, false);
    }

    pub(crate) fn set_cookies_at_with_seq_and_mutations(
        &self,
        cookie_headers: &mut dyn Iterator<Item = &HeaderValue>,
        uri: &Uri,
        now_unix: i64,
        collect_mutations: bool,
    ) -> (u64, Vec<SequencedCookieMutation>) {
        let Some(host) = uri.host() else {
            return (0, Vec::new());
        };
        let mut auth_changed = false;
        let mut core_auth_changed = false;
        let mut eco_changed = false;
        let mut max_seq = 0_u64;
        let mut recorded = Vec::new();
        {
            let Ok(mut guard) = self.state.write() else {
                return (0, Vec::new());
            };

            for header_val in cookie_headers {
                let Ok(raw) = header_val.to_str() else {
                    continue;
                };
                let mutation = match parse_set_cookie_line_at(raw, host, now_unix) {
                    ParsedSetCookie::Set(cookie) => RecordedCookieMutation::Set(cookie),
                    ParsedSetCookie::Remove { name, domain, path } => {
                        RecordedCookieMutation::Remove { name, domain, path }
                    }
                    ParsedSetCookie::Ignore => continue,
                };
                let seq = self.allocate_seq();
                let key = cookie_seq_key(&mutation);
                let floor = guard
                    .key_seqs
                    .get(&key)
                    .copied()
                    .unwrap_or(0)
                    .max(guard.baseline_seq);
                if seq <= floor {
                    continue;
                }
                let impact = apply_cookie_mutation(&mut guard.cookies, &mutation);
                guard.key_seqs.insert(key, seq);
                auth_changed |= impact.essential_changed;
                core_auth_changed |= impact.core_auth_changed;
                eco_changed |= impact.eco_changed;
                max_seq = max_seq.max(seq);
                if collect_mutations {
                    recorded.push(SequencedCookieMutation { seq, mutation });
                }
            }
        }
        self.bump_versions(auth_changed, core_auth_changed, eco_changed);
        (max_seq, recorded)
    }

    pub(crate) fn cookies_at(&self, uri: &Uri, version: Version, now_unix: i64) -> Cookies {
        if uri.host().is_none() {
            return Cookies::Empty;
        }
        let Ok(guard) = self.state.read() else {
            return Cookies::Empty;
        };
        let matched: Vec<(&str, &str)> = guard
            .cookies
            .iter()
            .filter(|c| cookie_matches_uri(c, uri, now_unix))
            .map(|c| (c.name.as_str(), c.value.as_str()))
            .collect();

        if matched.is_empty() {
            return Cookies::Empty;
        }
        if matches!(version, Version::HTTP_2 | Version::HTTP_3) {
            let list: Vec<HeaderValue> = matched
                .into_iter()
                .filter_map(|(k, v)| HeaderValue::from_str(&format!("{k}={v}")).ok())
                .collect();
            return if list.is_empty() {
                Cookies::Empty
            } else {
                Cookies::Uncompressed(list)
            };
        }
        let pairs: Vec<String> = matched
            .into_iter()
            .map(|(k, v)| format!("{k}={v}"))
            .collect();
        HeaderValue::from_str(&pairs.join("; "))
            .map(Cookies::Compressed)
            .unwrap_or(Cookies::Empty)
    }
}

impl CookieStore for SharedCookieStore {
    fn set_cookies(&self, cookie_headers: &mut dyn Iterator<Item = &HeaderValue>, uri: &Uri) {
        self.set_cookies_at(cookie_headers, uri, Utc::now().timestamp());
    }

    fn cookies(&self, uri: &Uri, version: Version) -> Cookies {
        self.cookies_at(uri, version, Utc::now().timestamp())
    }
}

pub(crate) fn is_cookie_expired(cookie: &StoredCookie, now_unix: i64) -> bool {
    cookie.expires_at_unix.is_some_and(|exp| exp <= now_unix)
}

/// 单一 Cookie 与请求 URI 匹配校验函数（发送筛选、`has_cf_clearance_for_uri`、`has_cf_clearance` 共用）。
pub fn cookie_matches_uri(cookie: &StoredCookie, uri: &Uri, now_unix: i64) -> bool {
    if cookie.name.trim().is_empty() || cookie.value.is_empty() {
        return false;
    }
    if is_cookie_expired(cookie, now_unix) {
        return false;
    }
    let Some(host) = uri.host() else {
        return false;
    };
    let is_https = uri
        .scheme_str()
        .is_some_and(|s| s.eq_ignore_ascii_case("https"));
    if cookie.secure && !is_https {
        return false;
    }
    if !domain_matches_cookie(host, &cookie.domain) {
        return false;
    }
    path_matches(uri.path(), &cookie.path)
}

fn synthetic_uri_for_cookie(cookie: &StoredCookie) -> Option<Uri> {
    let host = cookie
        .domain
        .trim()
        .trim_start_matches('.')
        .trim_end_matches('.')
        .to_ascii_lowercase();
    if host.is_empty() {
        return None;
    }
    let authority = if host.contains(':') && !host.starts_with('[') {
        format!("[{host}]")
    } else {
        host
    };
    format!("https://{authority}/").parse::<Uri>().ok()
}

enum ParsedSetCookie {
    Set(StoredCookie),
    Remove {
        name: String,
        domain: String,
        path: String,
    },
    Ignore,
}

fn parse_set_cookie_line_at(raw: &str, request_host: &str, now_unix: i64) -> ParsedSetCookie {
    let mut parts = raw.split(';');
    let Some(first) = parts.next() else {
        return ParsedSetCookie::Ignore;
    };
    let Some((name_raw, value_raw)) = first.split_once('=') else {
        return ParsedSetCookie::Ignore;
    };
    let name = name_raw.trim().to_string();
    let value = value_raw.trim().to_string();
    if name.is_empty() {
        return ParsedSetCookie::Ignore;
    }

    let mut domain = request_host
        .trim()
        .trim_end_matches('.')
        .to_ascii_lowercase();
    let mut path = "/".to_string();
    let mut secure = false;
    let mut http_only = false;
    let mut max_age_expires: Option<i64> = None;
    let mut expires_attr: Option<i64> = None;
    let mut expired = value.is_empty() || value.eq_ignore_ascii_case("deleted");

    for attr in parts {
        let attr = attr.trim();
        if attr.is_empty() {
            continue;
        }
        if attr.eq_ignore_ascii_case("secure") {
            secure = true;
            continue;
        }
        if attr.eq_ignore_ascii_case("httponly") {
            http_only = true;
            continue;
        }
        if let Some((k, v)) = attr.split_once('=') {
            let k_lower = k.trim().to_ascii_lowercase();
            let v = v.trim();
            match k_lower.as_str() {
                "domain" if !v.is_empty() => {
                    let clean = v
                        .trim_start_matches('.')
                        .trim_end_matches('.')
                        .to_ascii_lowercase();
                    // 仅允许当前主机或其父域，拒绝跨站设置 Cookie
                    if domain_allows_set_cookie(request_host, &clean) {
                        domain = format!(".{clean}");
                    } else {
                        return ParsedSetCookie::Ignore;
                    }
                }
                "path" if !v.is_empty() && v.starts_with('/') => {
                    path = v.to_string();
                }
                "max-age" => {
                    if let Ok(secs) = v.parse::<i64>() {
                        if secs <= 0 {
                            max_age_expires = Some(now_unix);
                            expired = true;
                        } else {
                            max_age_expires = Some(now_unix.saturating_add(secs));
                        }
                    }
                }
                "expires" => {
                    if let Some(dt) = parse_http_date_utc(v) {
                        expires_attr = Some(dt.timestamp());
                    }
                }
                _ => {}
            }
        }
    }

    // RFC 6265: Max-Age 优先级高于 Expires
    let expires_at_unix = max_age_expires.or(expires_attr);
    if max_age_expires.is_some_and(|exp| exp <= now_unix)
        || (max_age_expires.is_none() && expires_attr.is_some_and(|exp| exp <= now_unix))
    {
        expired = true;
    }

    if expired {
        return ParsedSetCookie::Remove { name, domain, path };
    }

    ParsedSetCookie::Set(StoredCookie {
        name,
        value,
        domain,
        path,
        secure,
        http_only,
        expires_at_unix,
    })
}

fn canonical_cookie_domain(domain: &str) -> String {
    domain
        .trim()
        .trim_start_matches('.')
        .trim_end_matches('.')
        .to_ascii_lowercase()
}

fn cookie_seq_key_parts(name: &str, domain: &str, path: &str) -> (String, String, String) {
    (
        name.to_string(),
        canonical_cookie_domain(domain),
        path.to_string(),
    )
}

fn cookie_seq_key(mutation: &RecordedCookieMutation) -> (String, String, String) {
    match mutation {
        RecordedCookieMutation::Set(c) => cookie_seq_key_parts(&c.name, &c.domain, &c.path),
        RecordedCookieMutation::Remove { name, domain, path } => {
            cookie_seq_key_parts(name, domain, path)
        }
    }
}

/// 判断 Cookie 名称是否属于 Discourse 核心会话认证 Cookie（`_t` / `_forum_session`）。
///
/// Cloudflare 通行/风控 Cookie（`cf_clearance`、`__cf_bm`、`cf_use_ob`）及统计/普通 Cookie
/// 不在此列，它们的轮换不会导致账号凭据或 MessageBus `shared_session_key` 失效。
pub fn is_core_auth_cookie_name(name: &str) -> bool {
    let trimmed = name.trim();
    trimmed.eq_ignore_ascii_case("_t") || trimmed.eq_ignore_ascii_case("_forum_session")
}

/// 比较两组 Cookie 快照中的核心会话认证 Cookie（`_t` / `_forum_session`）是否发生实际新增、值变更或删除。
///
/// 忽略过期时间、标志位微调以及 Cloudflare / 统计等非核心认证 Cookie 的变更。
pub fn core_auth_cookies_differ(prev: &[StoredCookie], next: &[StoredCookie]) -> bool {
    let collect_core = |cookies: &[StoredCookie]| -> HashMap<(String, String, String), String> {
        let mut map = HashMap::new();
        for c in cookies {
            if !is_core_auth_cookie_name(&c.name) || c.value.is_empty() {
                continue;
            }
            let key = cookie_seq_key_parts(&c.name.to_ascii_lowercase(), &c.domain, &c.path);
            map.insert(key, c.value.clone());
        }
        map
    };
    collect_core(prev) != collect_core(next)
}

#[derive(Debug, Default, Clone, Copy)]
struct CookieMutationImpact {
    changed: bool,
    essential_changed: bool,
    core_auth_changed: bool,
    eco_changed: bool,
}

fn apply_cookie_mutation(
    target: &mut Vec<StoredCookie>,
    mutation: &RecordedCookieMutation,
) -> CookieMutationImpact {
    match mutation {
        RecordedCookieMutation::Set(cookie) => {
            let eco_hit = is_eco_cookie(cookie);
            let essential = is_essential_cookie_name(&cookie.name);
            let core_auth = is_core_auth_cookie_name(&cookie.name);
            let (changed, value_changed) =
                upsert_cookie_inner_with_value_change(target, cookie.clone());
            CookieMutationImpact {
                changed,
                essential_changed: changed && essential,
                core_auth_changed: value_changed && core_auth,
                eco_changed: changed && eco_hit,
            }
        }
        RecordedCookieMutation::Remove { name, domain, path } => {
            let before = target.len();
            target.retain(|c| {
                !(c.name == *name && domains_overlap(&c.domain, domain) && c.path == *path)
            });
            let changed = target.len() != before;
            let essential = is_essential_cookie_name(name);
            let core_auth = is_core_auth_cookie_name(name);
            let eco_hit = eco_slot_key_for_cookie(name, domain).is_some();
            CookieMutationImpact {
                changed,
                essential_changed: changed && essential,
                core_auth_changed: changed && core_auth,
                eco_changed: changed && eco_hit,
            }
        }
    }
}

fn upsert_cookie_inner(target: &mut Vec<StoredCookie>, cookie: StoredCookie) -> bool {
    upsert_cookie_inner_with_value_change(target, cookie).0
}

fn upsert_cookie_inner_with_value_change(
    target: &mut Vec<StoredCookie>,
    cookie: StoredCookie,
) -> (bool, bool) {
    if let Some(existing) = target.iter_mut().find(|c| {
        c.name == cookie.name
            && domains_overlap(&c.domain, &cookie.domain)
            && c.path == cookie.path
    }) {
        let value_changed = existing.value != cookie.value;
        if !value_changed
            && existing.domain.eq_ignore_ascii_case(&cookie.domain)
            && existing.path == cookie.path
            && existing.secure == cookie.secure
            && existing.http_only == cookie.http_only
            && existing.expires_at_unix == cookie.expires_at_unix
        {
            return (false, false);
        }
        *existing = cookie;
        (true, value_changed)
    } else {
        let added_non_empty = !cookie.value.is_empty();
        target.push(cookie);
        (true, added_non_empty)
    }
}

fn domains_overlap(a: &str, b: &str) -> bool {
    a.trim()
        .trim_start_matches('.')
        .trim_end_matches('.')
        .eq_ignore_ascii_case(b.trim().trim_start_matches('.').trim_end_matches('.'))
}

fn domain_allows_set_cookie(request_host: &str, clean_domain: &str) -> bool {
    let host = request_host
        .trim()
        .trim_end_matches('.')
        .to_ascii_lowercase();
    let cd = clean_domain
        .trim()
        .trim_start_matches('.')
        .trim_end_matches('.')
        .to_ascii_lowercase();
    if host.is_empty() || cd.is_empty() {
        return false;
    }
    if host == cd {
        return true;
    }
    host.parse::<std::net::IpAddr>().is_err() && host.ends_with(&format!(".{cd}"))
}

/// RFC 6265 域名匹配：带前导 `.` 允许精确与子域；不带前导 `.` 为 host-only 仅允许精确匹配。
fn domain_matches_cookie(host: &str, cookie_domain: &str) -> bool {
    let host = host.trim().trim_end_matches('.').to_ascii_lowercase();
    let raw_cd = cookie_domain.trim();
    if host.is_empty() || raw_cd.is_empty() {
        return false;
    }
    if let Some(stripped) = raw_cd.strip_prefix('.') {
        let cd = stripped.trim_end_matches('.').to_ascii_lowercase();
        if cd.is_empty() {
            return false;
        }
        host == cd
            || (host.parse::<std::net::IpAddr>().is_err() && host.ends_with(&format!(".{cd}")))
    } else {
        let cd = raw_cd.trim_end_matches('.').to_ascii_lowercase();
        !cd.is_empty() && host == cd
    }
}

/// RFC 6265 路径边界匹配（如 `/app` 匹配 `/app` 与 `/app/x`，绝不误匹配 `/apple`）。
fn path_matches(req_path: &str, cookie_path: &str) -> bool {
    let cp = if cookie_path.trim().is_empty() {
        "/"
    } else {
        cookie_path.trim()
    };
    let rp = if req_path.is_empty() { "/" } else { req_path };
    if rp == cp {
        return true;
    }
    if !rp.starts_with(cp) {
        return false;
    }
    cp.ends_with('/') || rp.as_bytes().get(cp.len()) == Some(&b'/')
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stores_matches_and_rotates_cookies() {
        let store = SharedCookieStore::new();
        let url: Uri = "https://linux.do/latest.json".parse().unwrap();

        let h1 = HeaderValue::from_static("_t=token_v1; Path=/; HttpOnly; Secure");
        let h2 =
            HeaderValue::from_static("cf_clearance=cf_ok; Domain=.linux.do; Path=/; Secure");
        store.set_cookies(&mut [h1, h2].iter(), &url);

        assert!(store.has_auth_token());
        assert!(store.has_cf_clearance());
        assert!(store.has_cf_clearance_for_uri(&url));

        let Cookies::Compressed(sent) = store.cookies(&url, Version::HTTP_11) else {
            panic!("预期 HTTP/1.1 返回合并后的 Compressed Cookie");
        };
        let sent_str = sent.to_str().unwrap();
        assert!(sent_str.contains("_t=token_v1"));
        assert!(sent_str.contains("cf_clearance=cf_ok"));

        let Cookies::Uncompressed(h2_cookies) = store.cookies(&url, Version::HTTP_2) else {
            panic!("预期 HTTP/2 返回独立的 Uncompressed Cookies");
        };
        assert_eq!(h2_cookies.len(), 2);

        // 测试同域 Set-Cookie 轮换覆盖
        let h3 = HeaderValue::from_static("_t=token_v2; Path=/; HttpOnly; Secure");
        store.set_cookies(&mut [h3].iter(), &url);
        let Cookies::Compressed(updated) = store.cookies(&url, Version::HTTP_11) else {
            panic!("预期更新后 Cookie");
        };
        assert!(updated.to_str().unwrap().contains("_t=token_v2"));
        assert!(!updated.to_str().unwrap().contains("token_v1"));

        // 测试不同无关域名不发 Cookie
        let other: Uri = "https://example.com/".parse().unwrap();
        assert!(matches!(
            store.cookies(&other, Version::HTTP_11),
            Cookies::Empty
        ));
    }

    #[test]
    fn enforces_host_only_domain_path_https_expiry_and_server_deletion_rules() {
        let store = SharedCookieStore::new();
        let now = 1_700_000_000_i64;
        let main_url: Uri = "https://linux.do/app/home".parse().unwrap();
        let sub_url: Uri = "https://credit.linux.do/app/home".parse().unwrap();
        let spoof_url: Uri = "https://evil-linux.do/app/home".parse().unwrap();
        let http_url: Uri = "http://linux.do/app/home".parse().unwrap();
        let boundary_fail_url: Uri = "https://linux.do/apple".parse().unwrap();

        // 1. host-only _t（无 Domain=），带正 Max-Age=600 与 Path=/app；
        //    domain cookie cf_clearance（Domain=.linux.do），带 Expires（未来），Secure
        let h_host =
            HeaderValue::from_static("_t=host_tok; Path=/app; Max-Age=600; Secure; HttpOnly");
        let h_dom = HeaderValue::from_static(
            "cf_clearance=dom_cf; Domain=.linux.do; Path=/; Expires=Wed, 15 Nov 2023 00:00:00 GMT; Secure",
        );
        // now=1_700_000_000 对应 2023-11-14T22:13:20Z，2023-11-15T00:00:00Z 为 1_700_006_400（未来）
        store.set_cookies_at(&mut [h_host, h_dom].iter(), &main_url, now);

        // 主站 /app/home 均命中
        let Cookies::Compressed(sent_main) = store.cookies_at(&main_url, Version::HTTP_11, now)
        else {
            panic!("预期主站命中两条 Cookie");
        };
        let s_main = sent_main.to_str().unwrap();
        assert!(s_main.contains("_t=host_tok"));
        assert!(s_main.contains("cf_clearance=dom_cf"));
        assert!(store.has_cf_clearance_for_uri_at(&main_url, now));

        // 子域 credit.linux.do 仅发送带前导 `.` 的 cf_clearance，不泄露 host-only _t
        let Cookies::Compressed(sent_sub) = store.cookies_at(&sub_url, Version::HTTP_11, now)
        else {
            panic!("预期子域命中 cf_clearance");
        };
        let s_sub = sent_sub.to_str().unwrap();
        assert!(!s_sub.contains("_t=host_tok"));
        assert!(s_sub.contains("cf_clearance=dom_cf"));
        assert!(store.has_cf_clearance_for_uri_at(&sub_url, now));

        // 假冒尾缀域 evil-linux.do 不匹配
        assert!(matches!(
            store.cookies_at(&spoof_url, Version::HTTP_11, now),
            Cookies::Empty
        ));
        assert!(!store.has_cf_clearance_for_uri_at(&spoof_url, now));

        // 非 HTTPS 请求不发送 Secure Cookie
        assert!(matches!(
            store.cookies_at(&http_url, Version::HTTP_11, now),
            Cookies::Empty
        ));
        assert!(!store.has_cf_clearance_for_uri_at(&http_url, now));

        // 路径边界：/app 绝不能匹配 /apple
        let Cookies::Compressed(sent_apple) =
            store.cookies_at(&boundary_fail_url, Version::HTTP_11, now)
        else {
            panic!("预期 /apple 只命中 Path=/ 的 cf_clearance");
        };
        assert!(!sent_apple.to_str().unwrap().contains("_t=host_tok"));

        // 2. 过期判定：推进到 _t 过期（+600s），未到 cf_clearance 过期（+6400s）
        let t_mid = now + 600;
        let Cookies::Compressed(sent_mid) = store.cookies_at(&main_url, Version::HTTP_11, t_mid)
        else {
            panic!("预期 _t 过期后仍发 cf_clearance");
        };
        assert!(!sent_mid.to_str().unwrap().contains("_t=host_tok"));
        assert!(sent_mid.to_str().unwrap().contains("cf_clearance=dom_cf"));
        assert!(!store.has_auth_token_at(t_mid));
        assert!(store.has_cf_clearance_for_uri_at(&main_url, t_mid));

        // 推进到 cf_clearance 也过期
        let t_exp = 1_700_006_400;
        assert!(matches!(
            store.cookies_at(&main_url, Version::HTTP_11, t_exp),
            Cookies::Empty
        ));
        assert!(!store.has_cf_clearance_for_uri_at(&main_url, t_exp));
        assert!(!store.has_cf_clearance_at(t_exp));

        // 3. 服务端删除：deleted 值 & 过期 Expires & Max-Age=0
        let del_cf = HeaderValue::from_static(
            "cf_clearance=deleted; Domain=.linux.do; Path=/; Expires=Thu, 01 Jan 1970 00:00:00 GMT",
        );
        store.set_cookies_at(&mut [del_cf].iter(), &main_url, now);
        assert!(!store.has_cf_clearance_for_uri_at(&main_url, now));

        // 4. 旧凭据无 expires_at_unix 迁移兼容：视为会话级有效
        store.upsert_many(&[StoredCookie {
            name: "cf_clearance".to_string(),
            value: "legacy_cf".to_string(),
            domain: ".linux.do".to_string(),
            path: "/".to_string(),
            secure: true,
            http_only: true,
            expires_at_unix: None,
        }]);
        assert!(store.has_cf_clearance_for_uri_at(&main_url, t_exp + 99999));
        assert!(store.has_cf_clearance_at(t_exp + 99999));
    }

    #[test]
    fn removes_cookie_when_max_age_zero() {
        let store = SharedCookieStore::new();
        let url: Uri = "https://linux.do/".parse().unwrap();
        let h1 = HeaderValue::from_static("_t=abc; Path=/; Secure");
        store.set_cookies(&mut [h1].iter(), &url);
        assert!(store.has_auth_token());

        let del = HeaderValue::from_static("_t=; Max-Age=0; Path=/");
        store.set_cookies(&mut [del].iter(), &url);
        assert!(!store.has_auth_token());
    }

    #[test]
    fn bumps_auth_and_eco_versions_only_on_actual_changes() {
        let store = SharedCookieStore::new();
        assert_eq!(store.auth_version(), 0);
        assert_eq!(store.eco_version(), 0);

        let url: Uri = "https://linux.do/latest.json".parse().unwrap();
        let h1 = HeaderValue::from_static("_t=t1; Path=/; HttpOnly; Secure");
        store.set_cookies(&mut [h1].iter(), &url);
        assert_eq!(store.auth_version(), 1);
        assert_eq!(store.eco_version(), 0);

        // 相同值重复写入不应该递增版本
        let h1_dup = HeaderValue::from_static("_t=t1; Path=/; HttpOnly; Secure");
        store.set_cookies(&mut [h1_dup].iter(), &url);
        assert_eq!(store.auth_version(), 1);

        // 服务端轮换新 _t 时递增 auth_version
        let h2 = HeaderValue::from_static("_t=t2; Path=/; HttpOnly; Secure");
        store.set_cookies(&mut [h2].iter(), &url);
        assert_eq!(store.auth_version(), 2);

        // 写入生态域 Cookie 时递增 eco_version
        let ldc_url: Uri = "https://credit.linux.do/api/v1/oauth/callback".parse().unwrap();
        let eco_h = HeaderValue::from_static("ldc_sess=abc; Path=/; HttpOnly; Secure");
        store.set_cookies(&mut [eco_h].iter(), &ldc_url);
        assert_eq!(store.auth_version(), 2);
        assert_eq!(store.eco_version(), 1);

        // 在父域 .linux.do 写入 linux_do_credit_session_id 后，replace_main_preserving_eco 不得丢失它
        let parent_eco = HeaderValue::from_static(
            "linux_do_credit_session_id=cred_keep; Domain=.linux.do; Path=/; HttpOnly; Secure",
        );
        store.set_cookies(&mut [parent_eco].iter(), &url);
        assert_eq!(store.eco_version(), 2);
        store.replace_main_preserving_eco(vec![StoredCookie {
            name: "_t".to_string(),
            value: "new_t".to_string(),
            domain: ".linux.do".to_string(),
            path: "/".to_string(),
            secure: true,
            http_only: true,
            expires_at_unix: None,
        }]);
        let all = store.export_all();
        assert!(all
            .iter()
            .any(|c| c.name == "linux_do_credit_session_id" && c.value == "cred_keep"));
        assert!(all.iter().any(|c| c.name == "_t" && c.value == "new_t"));
    }

    #[test]
    fn sequenced_mutations_reject_older_overwrites_deletions_and_pre_reset_updates() {
        let main = SharedCookieStore::new();
        let url: Uri = "https://linux.do/latest.json".parse().unwrap();
        let snap = SharedCookieStore::from_write_scope_snapshot(
            main.export_all(),
            Arc::clone(main.seq_counter()),
        );

        // 写作用域快照先收到旧响应头（seq 较小），主存储随后收到更新响应头（seq 较大）
        let old_h = HeaderValue::from_static("_t=tok_old; Path=/; HttpOnly; Secure");
        let (old_seq, stale_mutations) =
            snap.set_cookies_with_seq_and_mutations(&mut [old_h].iter(), &url, true);
        assert!(old_seq > 0);

        let new_h = HeaderValue::from_static("_t=tok_new; Path=/; HttpOnly; Secure");
        let new_seq = main.set_cookies_with_seq(&mut [new_h].iter(), &url);
        assert!(new_seq > old_seq);
        let ver_after_new = main.auth_version();

        // 迟到提交的旧变更不得覆盖新值，也不得推进 auth_version
        assert!(!main.apply_sequenced_mutations_if_newer(&stale_mutations));
        assert_eq!(main.auth_version(), ver_after_new);
        assert!(
            main.export_all()
                .iter()
                .any(|c| c.name == "_t" && c.value == "tok_new")
        );

        // 即使主存储执行了删除（Max-Age=0），更老序号的 Set-Cookie 也不能复活已删除令牌
        let old_snap_2 = SharedCookieStore::from_write_scope_snapshot(
            main.export_all(),
            Arc::clone(main.seq_counter()),
        );
        let stale_set = HeaderValue::from_static("_t=tok_resurrect; Path=/; HttpOnly; Secure");
        let (_, resurrect_mutations) =
            old_snap_2.set_cookies_with_seq_and_mutations(&mut [stale_set].iter(), &url, true);

        let del_h = HeaderValue::from_static("_t=; Max-Age=0; Path=/");
        main.set_cookies(&mut [del_h].iter(), &url);
        assert!(!main.has_auth_token());
        assert!(!main.apply_sequenced_mutations_if_newer(&resurrect_mutations));
        assert!(!main.has_auth_token());

        // replace_all / clear 提升全局基线后，此前捕获的变更同样被拒
        let pre_reset_snap = SharedCookieStore::from_write_scope_snapshot(
            main.export_all(),
            Arc::clone(main.seq_counter()),
        );
        let pre_reset_h = HeaderValue::from_static("_t=tok_pre_reset; Path=/; HttpOnly; Secure");
        let (_, pre_reset_mutations) =
            pre_reset_snap.set_cookies_with_seq_and_mutations(&mut [pre_reset_h].iter(), &url, true);

        main.replace_all(vec![StoredCookie {
            name: "_t".to_string(),
            value: "tok_fresh_session".to_string(),
            domain: "linux.do".to_string(),
            path: "/".to_string(),
            secure: true,
            http_only: true,
            expires_at_unix: None,
        }]);
        assert!(!main.apply_sequenced_mutations_if_newer(&pre_reset_mutations));
        assert!(
            main.export_all()
                .iter()
                .any(|c| c.name == "_t" && c.value == "tok_fresh_session")
        );
    }

    #[test]
    fn from_snapshot_starts_with_zero_watermarks_even_after_high_main_seq() {
        let main = SharedCookieStore::new();
        let url: Uri = "https://linux.do/latest.json".parse().unwrap();

        for idx in 1..=25_u32 {
            let h = HeaderValue::from_str(&format!("_t=tok_{idx}; Path=/; HttpOnly; Secure"))
                .unwrap();
            main.set_cookies_with_seq(&mut [h].iter(), &url);
        }
        let (main_next, main_keys, _) = main.seq_watermarks();
        assert!(main_next > 25);
        assert_eq!(main_keys, 1);

        let isolated = SharedCookieStore::from_snapshot(main.export_all());
        assert_eq!(isolated.seq_watermarks(), (1, 0, 0));

        let rotated = HeaderValue::from_static("_t=tok_isolated_new; Path=/; HttpOnly; Secure");
        let seq = isolated.set_cookies_with_seq(&mut [rotated].iter(), &url);
        assert_eq!(seq, 1);
        assert!(
            isolated
                .export_all()
                .iter()
                .any(|c| c.name == "_t" && c.value == "tok_isolated_new")
        );
        // 主存储仍保持 tok_25，未被隔离快照修改
        assert!(
            main.export_all()
                .iter()
                .any(|c| c.name == "_t" && c.value == "tok_25")
        );
    }

    #[test]
    fn core_auth_version_tracks_only_discourse_session_cookie_add_change_and_removal() {
        let store = SharedCookieStore::new();
        let url: Uri = "https://linux.do/latest.json".parse().unwrap();
        assert_eq!(store.auth_version(), 0);
        assert_eq!(store.core_auth_version(), 0);

        // 1. Cloudflare 与统计 Cookie 写入/轮换均不得推进 core_auth_version
        let cf_bm = HeaderValue::from_static("__cf_bm=bm_1; Domain=.linux.do; Path=/; Secure");
        let cf_clr =
            HeaderValue::from_static("cf_clearance=cf_1; Domain=.linux.do; Path=/; Secure");
        let analytics = HeaderValue::from_static("_ga=GA1.2.123; Domain=.linux.do; Path=/");
        store.set_cookies(&mut [cf_bm, cf_clr, analytics].iter(), &url);
        assert_eq!(store.auth_version(), 1);
        assert_eq!(store.core_auth_version(), 0);

        // 2. 首次新增核心认证 Cookie (_t / _forum_session) 推进 core_auth_version
        let t_v1 =
            HeaderValue::from_static("_t=tok_1; Path=/; Max-Age=600; HttpOnly; Secure");
        store.set_cookies(&mut [t_v1].iter(), &url);
        assert_eq!(store.core_auth_version(), 1);
        let auth_after_t1 = store.auth_version();

        // 3. _t 仅滑动延长 Max-Age 而值完全不变：auth_version 递增供持久化续期，但 core_auth_version 不动
        let t_same_val =
            HeaderValue::from_static("_t=tok_1; Path=/; Max-Age=1200; HttpOnly; Secure");
        store.set_cookies(&mut [t_same_val].iter(), &url);
        assert_eq!(store.auth_version(), auth_after_t1 + 1);
        assert_eq!(store.core_auth_version(), 1);

        // 4. _forum_session 新增/轮换或 _t 值轮换或删除均推进 core_auth_version
        let sess_v1 =
            HeaderValue::from_static("_forum_session=sess_1; Path=/; HttpOnly; Secure");
        store.set_cookies(&mut [sess_v1].iter(), &url);
        assert_eq!(store.core_auth_version(), 2);

        let t_v2 =
            HeaderValue::from_static("_t=tok_2; Path=/; Max-Age=1200; HttpOnly; Secure");
        store.set_cookies(&mut [t_v2].iter(), &url);
        assert_eq!(store.core_auth_version(), 3);

        let del_sess = HeaderValue::from_static("_forum_session=; Max-Age=0; Path=/");
        store.set_cookies(&mut [del_sess].iter(), &url);
        assert_eq!(store.core_auth_version(), 4);

        // 删除一个本来不存在的 _forum_session 不推进 core_auth_version
        let del_sess_again = HeaderValue::from_static("_forum_session=; Max-Age=0; Path=/");
        store.set_cookies(&mut [del_sess_again].iter(), &url);
        assert_eq!(store.core_auth_version(), 4);

        // 5. core_auth_cookies_differ 精确忽略 CF / 统计 / 过期时间微调
        let snap_a = vec![
            StoredCookie {
                name: "_t".to_string(),
                value: "tok_2".to_string(),
                domain: "linux.do".to_string(),
                path: "/".to_string(),
                secure: true,
                http_only: true,
                expires_at_unix: Some(1000),
            },
            StoredCookie {
                name: "cf_clearance".to_string(),
                value: "cf_old".to_string(),
                domain: ".linux.do".to_string(),
                path: "/".to_string(),
                secure: true,
                http_only: false,
                expires_at_unix: Some(1000),
            },
        ];
        let snap_same_core_diff_cf = vec![
            StoredCookie {
                name: "_t".to_string(),
                value: "tok_2".to_string(),
                domain: "linux.do".to_string(),
                path: "/".to_string(),
                secure: true,
                http_only: true,
                expires_at_unix: Some(2000),
            },
            StoredCookie {
                name: "cf_clearance".to_string(),
                value: "cf_new".to_string(),
                domain: ".linux.do".to_string(),
                path: "/".to_string(),
                secure: true,
                http_only: false,
                expires_at_unix: Some(2000),
            },
            StoredCookie {
                name: "__cf_bm".to_string(),
                value: "bm_new".to_string(),
                domain: ".linux.do".to_string(),
                path: "/".to_string(),
                secure: true,
                http_only: false,
                expires_at_unix: Some(2000),
            },
        ];
        assert!(!core_auth_cookies_differ(&snap_a, &snap_same_core_diff_cf));

        let mut snap_changed_core = snap_same_core_diff_cf.clone();
        snap_changed_core[0].value = "tok_3".to_string();
        assert!(core_auth_cookies_differ(&snap_a, &snap_changed_core));
    }
}
