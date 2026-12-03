//! 线程安全的 `wreq::cookie::CookieStore` 实现，支持与持久化会话双向同步及 RFC 6265 同源匹配。

use std::sync::{
    Mutex, RwLock,
    atomic::{AtomicU64, Ordering},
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

/// 共享 Cookie 存储器：承载登录态（`_t`）、过盾凭据（`cf_clearance`）与服务端轮换 Cookie。
#[derive(Debug, Default)]
pub struct SharedCookieStore {
    cookies: RwLock<Vec<StoredCookie>>,
    auth_version: AtomicU64,
    eco_version: AtomicU64,
    recorded_mutations: Option<Mutex<Vec<RecordedCookieMutation>>>,
}

impl SharedCookieStore {
    pub fn new() -> Self {
        Self::default()
    }

    /// 从已有 Cookie 列表创建独立快照存储器（可选记录运行期 `Set-Cookie` 变更，供无切号时回放）。
    pub(crate) fn from_snapshot(cookies: Vec<StoredCookie>, record_mutations: bool) -> Self {
        Self {
            cookies: RwLock::new(cookies),
            auth_version: AtomicU64::new(0),
            eco_version: AtomicU64::new(0),
            recorded_mutations: record_mutations.then(|| Mutex::new(Vec::new())),
        }
    }

    /// 将快照期间收到的 `Set-Cookie` 变更增量重放到目标 `SharedCookieStore`。
    pub(crate) fn replay_recorded_mutations_into(&self, target: &SharedCookieStore) {
        let Some(ref lock) = self.recorded_mutations else {
            return;
        };
        let mutations = match lock.lock() {
            Ok(mut guard) => std::mem::take(&mut *guard),
            Err(_) => return,
        };
        if mutations.is_empty() {
            return;
        }
        let mut auth_changed = false;
        let mut eco_changed = false;
        if let Ok(mut guard) = target.cookies.write() {
            for m in &mutations {
                let (_, a, e) = apply_cookie_mutation(&mut guard, m);
                auth_changed |= a;
                eco_changed |= e;
            }
        }
        if auth_changed {
            target.auth_version.fetch_add(1, Ordering::Relaxed);
        }
        if eco_changed {
            target.eco_version.fetch_add(1, Ordering::Relaxed);
        }
    }

    pub fn auth_version(&self) -> u64 {
        self.auth_version.load(Ordering::Relaxed)
    }

    pub fn eco_version(&self) -> u64 {
        self.eco_version.load(Ordering::Relaxed)
    }

    /// 整体替换内存中的 Cookie 集合（通常在跨站重置时调用）。
    pub fn replace_all(&self, new_cookies: Vec<StoredCookie>) {
        if let Ok(mut guard) = self.cookies.write() {
            *guard = new_cookies;
        }
    }

    /// 同源刷新或过盾后替换主站等 Cookie，同时保留既有生态子站 Cookie（防止误抹 LDC/CDK/Connect 授权）。
    pub fn replace_main_preserving_eco(&self, new_cookies: Vec<StoredCookie>) {
        if let Ok(mut guard) = self.cookies.write() {
            let mut merged: Vec<StoredCookie> = guard
                .iter()
                .filter(|c| is_eco_cookie(c))
                .cloned()
                .collect();
            for cookie in new_cookies {
                upsert_cookie_inner(&mut merged, cookie);
            }
            *guard = merged;
        }
    }

    /// 精准清除属于指定生态槽位的 Cookie，并递增生态版本号。
    pub fn remove_eco_cookies_for_slot(&self, slot_key: &str) {
        let changed = if let Ok(mut guard) = self.cookies.write() {
            let before = guard.len();
            guard.retain(|c| eco_slot_key_for_cookie(&c.name, &c.domain) != Some(slot_key));
            guard.len() != before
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
        let mut eco_changed = false;
        if let Ok(mut guard) = self.cookies.write() {
            for cookie in incoming {
                if upsert_cookie_inner(&mut guard, cookie.clone()) {
                    if is_essential_cookie_name(&cookie.name) {
                        auth_changed = true;
                    }
                    if is_eco_cookie(cookie) {
                        eco_changed = true;
                    }
                }
            }
        }
        if auth_changed {
            self.auth_version.fetch_add(1, Ordering::Relaxed);
        }
        if eco_changed {
            self.eco_version.fetch_add(1, Ordering::Relaxed);
        }
    }

    /// 清空全部内存 Cookie。
    pub fn clear(&self) {
        if let Ok(mut guard) = self.cookies.write() {
            guard.clear();
        }
    }

    /// 导出全部当前内存 Cookie 快照。
    pub fn export_all(&self) -> Vec<StoredCookie> {
        self.cookies
            .read()
            .map(|g| g.clone())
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
        self.cookies
            .read()
            .map(|g| {
                g.iter()
                    .any(|c| c.name == "_t" && cookie_matches_uri(c, uri, now_unix))
            })
            .unwrap_or(false)
    }

    fn has_auth_token_at(&self, now_unix: i64) -> bool {
        self.cookies
            .read()
            .map(|g| {
                g.iter().any(|c| {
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
        self.cookies
            .read()
            .map(|g| {
                g.iter()
                    .any(|c| c.name == "cf_clearance" && cookie_matches_uri(c, uri, now_unix))
            })
            .unwrap_or(false)
    }

    fn has_cf_clearance_at(&self, now_unix: i64) -> bool {
        self.cookies
            .read()
            .map(|g| {
                g.iter().any(|c| {
                    c.name == "cf_clearance"
                        && synthetic_uri_for_cookie(c)
                            .is_some_and(|uri| cookie_matches_uri(c, &uri, now_unix))
                })
            })
            .unwrap_or(false)
    }

    pub(crate) fn set_cookies_at(
        &self,
        cookie_headers: &mut dyn Iterator<Item = &HeaderValue>,
        uri: &Uri,
        now_unix: i64,
    ) {
        let Some(host) = uri.host() else {
            return;
        };
        let mut auth_changed = false;
        let mut eco_changed = false;
        let mut recorded = Vec::new();
        {
            let Ok(mut guard) = self.cookies.write() else {
                return;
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
                let (changed, a, e) = apply_cookie_mutation(&mut guard, &mutation);
                auth_changed |= a;
                eco_changed |= e;
                if changed && self.recorded_mutations.is_some() {
                    recorded.push(mutation);
                }
            }
        }
        if !recorded.is_empty()
            && let Some(ref rec_lock) = self.recorded_mutations
            && let Ok(mut rec_guard) = rec_lock.lock()
        {
            rec_guard.extend(recorded);
        }
        if auth_changed {
            self.auth_version.fetch_add(1, Ordering::Relaxed);
        }
        if eco_changed {
            self.eco_version.fetch_add(1, Ordering::Relaxed);
        }
    }

    pub(crate) fn cookies_at(&self, uri: &Uri, version: Version, now_unix: i64) -> Cookies {
        if uri.host().is_none() {
            return Cookies::Empty;
        }
        let Ok(guard) = self.cookies.read() else {
            return Cookies::Empty;
        };
        let matched: Vec<(&str, &str)> = guard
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

fn apply_cookie_mutation(
    target: &mut Vec<StoredCookie>,
    mutation: &RecordedCookieMutation,
) -> (bool, bool, bool) {
    match mutation {
        RecordedCookieMutation::Set(cookie) => {
            let eco_hit = is_eco_cookie(cookie);
            let essential = is_essential_cookie_name(&cookie.name);
            let changed = upsert_cookie_inner(target, cookie.clone());
            (changed, changed && essential, changed && eco_hit)
        }
        RecordedCookieMutation::Remove { name, domain, path } => {
            let before = target.len();
            target.retain(|c| {
                !(c.name == *name && domains_overlap(&c.domain, domain) && c.path == *path)
            });
            let changed = target.len() != before;
            let essential = is_essential_cookie_name(name);
            let eco_hit = eco_slot_key_for_cookie(name, domain).is_some();
            (changed, changed && essential, changed && eco_hit)
        }
    }
}

fn upsert_cookie_inner(target: &mut Vec<StoredCookie>, cookie: StoredCookie) -> bool {
    if let Some(existing) = target.iter_mut().find(|c| {
        c.name == cookie.name
            && domains_overlap(&c.domain, &cookie.domain)
            && c.path == cookie.path
    }) {
        if existing.value == cookie.value
            && existing.domain.eq_ignore_ascii_case(&cookie.domain)
            && existing.path == cookie.path
            && existing.secure == cookie.secure
            && existing.http_only == cookie.http_only
            && existing.expires_at_unix == cookie.expires_at_unix
        {
            return false;
        }
        *existing = cookie;
        true
    } else {
        target.push(cookie);
        true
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
}
