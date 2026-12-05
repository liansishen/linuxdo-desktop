//! GPUI `HttpClient` 代理适配器。
//!
//! 将 GPUI 内部（包括 `img(...)` 与 `TextView::html` 内联图片）发起的资源请求，
//! 通过后台 Tokio 运行时委托给 `DiscourseClient`，使站内图片与头像自动携带登录
//! Cookie、`cf_clearance` 与同源 `User-Agent`，同时具备：
//! 1. 内存 + 磁盘双层媒体缓存；
//! 2. 同 URL 在途请求合并（多个相同头像/表情仅发一次 HTTP 请求）；
//! 3. 同站域名并发上限控制与失败短时冷却（跟随用户设置的网络并发阈值）。

use std::{
    collections::HashMap,
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};

use anyhow::anyhow;
use futures::future::BoxFuture;
use gpui_kit::http_client::{
    AsyncBody, HttpClient, Method, Request, Response, StatusCode, Url, http::HeaderValue,
};
use linuxdo_discourse::{
    AnonymousMediaFetchOutcome, DiscourseClient, DiscourseError, MediaEntryContext,
    RateLimitScope, canonical_host_for_deny_and_scope, is_avatar_media_path,
    is_strict_main_origin_for_auth, parse_retry_after_secs, sanitize_url_for_log,
};
use linuxdo_media::{DiskMediaCache, MAX_CACHEABLE_MEDIA_BYTES};
use tokio::{
    runtime::Handle as TokioHandle,
    sync::{Notify, broadcast, oneshot},
    task,
};
use tracing::{debug, warn};

type RawFetchPayload = (u16, Vec<(String, String)>, Vec<u8>);
type SharedFetchResult = Result<RawFetchPayload, String>;

const FAILURE_COOLDOWN_NORMAL: Duration = Duration::from_secs(20);
const FAILURE_COOLDOWN_CF: Duration = Duration::from_secs(3);
const FAILURE_COOLDOWN_HOST_CF: Duration = Duration::from_secs(15);
const FAILURE_COOLDOWN_RATE_LIMIT: Duration = Duration::from_secs(30);
const MAX_RETRY_AFTER_SECS: u64 = 3600;
const SAME_ORIGIN_MIN_PACING: Duration = Duration::from_millis(300);
const MAX_COOLDOWN_ENTRIES: usize = 512;

struct SameOriginLimiter {
    active: Mutex<usize>,
    last_started_at: Mutex<Option<Instant>>,
    notify: Notify,
}

impl SameOriginLimiter {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            active: Mutex::new(0),
            last_started_at: Mutex::new(None),
            notify: Notify::new(),
        })
    }

    async fn acquire(self: &Arc<Self>, limit: usize) -> SameOriginPermit {
        let cap = limit.max(1);
        let permit = loop {
            let notified = self.notify.notified();
            {
                let mut active = self.active.lock().expect("图片并发锁被污染");
                if *active < cap {
                    *active += 1;
                    break SameOriginPermit {
                        limiter: Arc::clone(self),
                    };
                }
            }
            notified.await;
        };

        let wait_dur = {
            let mut last = self
                .last_started_at
                .lock()
                .expect("同源图片节流时间戳锁被污染");
            let now = Instant::now();
            let next_allowed = last
                .map(|prev| prev + SAME_ORIGIN_MIN_PACING)
                .unwrap_or(now);
            let wait = next_allowed.saturating_duration_since(now);
            *last = Some(now + wait);
            wait
        };
        if !wait_dur.is_zero() {
            tokio::time::sleep(wait_dur).await;
        }
        permit
    }
}

struct SameOriginPermit {
    limiter: Arc<SameOriginLimiter>,
}

impl Drop for SameOriginPermit {
    fn drop(&mut self) {
        {
            let mut active = self.limiter.active.lock().expect("图片并发锁被污染");
            *active = active.saturating_sub(1);
        }
        self.limiter.notify.notify_waiters();
    }
}

#[derive(Clone)]
struct InFlightEntry {
    token: u64,
    sender: broadcast::Sender<SharedFetchResult>,
}

fn take_in_flight_sender_if_token(
    map: &Mutex<HashMap<String, InFlightEntry>>,
    key: &str,
    token: u64,
) -> Option<broadcast::Sender<SharedFetchResult>> {
    let mut g = map.lock().expect("在途图片去重锁被污染");
    if g.get(key).is_some_and(|entry| entry.token == token) {
        g.remove(key).map(|entry| entry.sender)
    } else {
        None
    }
}

struct InFlightGuard {
    map: Arc<Mutex<HashMap<String, InFlightEntry>>>,
    key: String,
    token: u64,
    armed: bool,
}

impl Drop for InFlightGuard {
    fn drop(&mut self) {
        if self.armed {
            let _ = take_in_flight_sender_if_token(&self.map, &self.key, self.token);
        }
    }
}

/// 判断响应头中是否包含 `Retry-After`（统一复用 `linuxdo_discourse::parse_retry_after_secs`）。
fn extract_retry_after_secs(headers: &[(String, String)]) -> Option<u64> {
    headers
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case("retry-after"))
        .and_then(|(_, v)| parse_retry_after_secs(v))
}

/// 判断目标 URI 是否指向 Discourse 主站或同根域名资源（单测保留基线校验）。
#[cfg(test)]
pub(crate) fn is_same_site_origin(uri_str: &str, site_base_url: &str) -> bool {
    let Ok(target) = Url::parse(uri_str) else {
        return uri_str.starts_with(site_base_url);
    };
    let Ok(base) = Url::parse(site_base_url) else {
        return false;
    };
    let (Some(th), Some(bh)) = (target.host_str(), base.host_str()) else {
        return false;
    };
    let th_l = th.to_ascii_lowercase();
    let bh_l = bh.to_ascii_lowercase();
    th_l == bh_l || th_l.ends_with(&format!(".{bh_l}"))
}

/// 根据用户配置的 API 并发上限计算必须直连主站时的安全图片并发帽（1..=2），防止直连主站突发拖垮风控预算。
pub(crate) fn image_concurrency_cap(api_max_concurrent: u32) -> usize {
    usize::try_from(api_max_concurrent.clamp(1, 2)).unwrap_or(1)
}

/// 桥接 GPUI 图片/资源加载管线与 `DiscourseClient` 的 HTTP 适配器（支持缓存、限流与去重）。
pub struct DiscourseGpuiHttpClient {
    discourse: DiscourseClient,
    tokio_handle: TokioHandle,
    media_cache: Arc<DiskMediaCache>,
    default_user_agent: HeaderValue,
    same_origin_limiter: Arc<SameOriginLimiter>,
    next_in_flight_token: Arc<AtomicU64>,
    in_flight: Arc<Mutex<HashMap<String, InFlightEntry>>>,
    failed_cooldown: Arc<Mutex<HashMap<String, Instant>>>,
    host_cooldown: Arc<Mutex<HashMap<String, Instant>>>,
}

fn canonical_cooldown_host(url_str: &str) -> Option<String> {
    let parsed = Url::parse(url_str).ok()?;
    let raw_host = parsed.host_str()?;
    let canon = canonical_host_for_deny_and_scope(raw_host);
    (!canon.is_empty()).then_some(canon)
}

fn insert_bounded_cooldown(
    cooldown_map: &Mutex<HashMap<String, Instant>>,
    key: &str,
    dur: Duration,
) {
    let now = Instant::now();
    let mut g = cooldown_map.lock().expect("图片冷却锁被污染");
    g.retain(|_, until| *until > now);
    while g.len() >= MAX_COOLDOWN_ENTRIES && !g.contains_key(key) {
        let Some(oldest_key) = g
            .iter()
            .min_by_key(|(_, until)| *until)
            .map(|(k, _)| k.clone())
        else {
            break;
        };
        g.remove(&oldest_key);
    }
    g.insert(key.to_string(), now + dur);
}

fn record_media_cooldown(
    cooldown_map: &Mutex<HashMap<String, Instant>>,
    uri_str: &str,
    dur: Duration,
) {
    insert_bounded_cooldown(cooldown_map, uri_str, dur);
}

fn record_host_cooldown_for_url(
    host_map: &Mutex<HashMap<String, Instant>>,
    url_str: &str,
    dur: Duration,
) -> Duration {
    if let Some(canon_host) = canonical_cooldown_host(url_str) {
        insert_bounded_cooldown(host_map, &canon_host, dur);
    }
    dur
}

fn record_host_rate_limit_cooldown(
    host_map: &Mutex<HashMap<String, Instant>>,
    url_str: &str,
    retry_after_secs: Option<u64>,
) -> Duration {
    let min_secs = FAILURE_COOLDOWN_RATE_LIMIT.as_secs();
    let clamped_secs = retry_after_secs
        .unwrap_or(min_secs)
        .clamp(min_secs, MAX_RETRY_AFTER_SECS);
    record_host_cooldown_for_url(host_map, url_str, Duration::from_secs(clamped_secs))
}

fn record_host_cf_cooldown(
    host_map: &Mutex<HashMap<String, Instant>>,
    url_str: &str,
) -> Duration {
    record_host_cooldown_for_url(host_map, url_str, FAILURE_COOLDOWN_HOST_CF)
}

fn response_has_cf_mitigated(headers: &[(String, String)]) -> bool {
    headers
        .iter()
        .any(|(k, v)| k.eq_ignore_ascii_case("cf-mitigated") && !v.trim().is_empty())
}

fn is_main_origin_public_avatar_cacheable_final_url(
    final_url: &str,
    main_base_url: &str,
) -> bool {
    let lower = final_url.trim().to_ascii_lowercase();
    if lower.contains("/uploads/secure-uploads/")
        || lower.contains("/secure-media-uploads/")
        || lower.contains("/secure-uploads/")
    {
        return false;
    }
    if is_strict_main_origin_for_auth(final_url, main_base_url) {
        is_avatar_media_path(final_url)
    } else {
        true
    }
}

async fn fetch_main_origin_fallback_for_adapter(
    discourse: &DiscourseClient,
    limiter: &Arc<SameOriginLimiter>,
    host_cooldown: &Mutex<HashMap<String, Instant>>,
    entry_ctx: &MediaEntryContext,
    fallback_url: &str,
    origin_permit: &mut Option<SameOriginPermit>,
) -> Result<(RawFetchPayload, String), DiscourseError> {
    let fallback_scope = discourse.scope_for_url(fallback_url);
    let fallback_is_main_avatar = fallback_scope == RateLimitScope::MainAvatar;
    if is_host_in_cooldown(host_cooldown, fallback_url)
        || discourse.is_cf_verifying()
        || discourse.is_cf_or_rate_limited_for_scope(&fallback_scope)
    {
        return Err(DiscourseError::RateLimited {
            retry_after_secs: Some(30),
        });
    }
    if origin_permit.is_none() && !fallback_is_main_avatar {
        // 外层仅持同源非头像图片并发闸门（1..=2），全局 SchedulerPermit 统一交由内层按实际每跳 scope 单层获取，杜绝嵌套死锁
        let cap = image_concurrency_cap(discourse.rate_limit_config().max_concurrent);
        let origin_p = limiter.acquire(cap).await;
        if is_host_in_cooldown(host_cooldown, fallback_url)
            || discourse.is_cf_verifying()
            || discourse.is_cf_or_rate_limited_for_scope(&fallback_scope)
        {
            return Err(DiscourseError::RateLimited {
                retry_after_secs: Some(30),
            });
        }
        *origin_permit = Some(origin_p);
    }
    let snap = discourse.materialize_main_origin_fallback_auth_snapshot(entry_ctx, fallback_url)?;
    let (status, headers, bytes, final_url) = discourse
        .fetch_main_origin_readonly_media_with_snapshot_and_final_url(snap, fallback_url)
        .await?;
    Ok(((status, headers, bytes), final_url))
}

fn is_host_in_cooldown(host_map: &Mutex<HashMap<String, Instant>>, url_str: &str) -> bool {
    let Some(canon_host) = canonical_cooldown_host(url_str) else {
        return false;
    };
    let now = Instant::now();
    let mut g = host_map.lock().expect("图片宿主冷却锁被污染");
    if let Some(&until) = g.get(&canon_host) {
        if now < until {
            return true;
        }
        g.remove(&canon_host);
    }
    false
}

fn is_response_public_cacheable(headers: &[(String, String)]) -> bool {
    for (name, value) in headers {
        if name.eq_ignore_ascii_case("set-cookie") && !value.trim().is_empty() {
            return false;
        }
        if name.eq_ignore_ascii_case("cache-control") {
            for directive in value.split(',') {
                let token = directive
                    .trim()
                    .split('=')
                    .next()
                    .unwrap_or("")
                    .trim()
                    .to_ascii_lowercase();
                if matches!(token.as_str(), "private" | "no-store") {
                    return false;
                }
            }
        }
    }
    true
}

impl DiscourseGpuiHttpClient {
    /// 创建适配器实例（需传入与主窗口共享的 `DiscourseClient`、借用 Tokio `Handle` 与媒体缓存）。
    pub fn new(
        discourse: DiscourseClient,
        tokio_handle: TokioHandle,
        media_cache: Arc<DiskMediaCache>,
    ) -> Self {
        let default_user_agent = HeaderValue::from_static(
            "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36 Edg/131.0.0.0",
        );
        Self {
            discourse,
            tokio_handle,
            media_cache,
            default_user_agent,
            same_origin_limiter: SameOriginLimiter::new(),
            next_in_flight_token: Arc::new(AtomicU64::new(1)),
            in_flight: Arc::new(Mutex::new(HashMap::new())),
            failed_cooldown: Arc::new(Mutex::new(HashMap::new())),
            host_cooldown: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    fn check_cooldown(&self, uri_str: &str) -> bool {
        let now = Instant::now();
        let mut g = self.failed_cooldown.lock().expect("图片冷却锁被污染");
        if let Some(&until) = g.get(uri_str) {
            if now < until {
                return true;
            }
            g.remove(uri_str);
        }
        false
    }

    fn check_host_cooldown(&self, url_str: &str) -> bool {
        is_host_in_cooldown(&self.host_cooldown, url_str)
    }
}

/// 识别值得写入本地磁盘缓存的图片资源并推断其标准 MIME 类型。
fn infer_cacheable_mime(uri: &str, headers: &[(String, String)]) -> Option<String> {
    let header_mime = headers
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case("content-type"))
        .map(|(_, v)| v.split(';').next().unwrap_or("").trim().to_ascii_lowercase())
        .filter(|m| !m.is_empty());

    if let Some(ref mime) = header_mime
        && mime.starts_with("image/")
    {
        return Some(mime.clone());
    }

    let path_part = uri
        .split(['?', '#'])
        .next()
        .unwrap_or("")
        .to_ascii_lowercase();
    let guessed = if path_part.ends_with(".png") {
        Some("image/png")
    } else if path_part.ends_with(".jpg") || path_part.ends_with(".jpeg") {
        Some("image/jpeg")
    } else if path_part.ends_with(".webp") {
        Some("image/webp")
    } else if path_part.ends_with(".gif") {
        Some("image/gif")
    } else if path_part.ends_with(".avif") {
        Some("image/avif")
    } else if path_part.ends_with(".svg") {
        Some("image/svg+xml")
    } else if path_part.ends_with(".ico") {
        Some("image/x-icon")
    } else {
        None
    };

    match (header_mime.as_deref(), guessed) {
        (_, Some(ext_mime))
            if header_mime.is_none() || header_mime.as_deref() == Some("application/octet-stream") =>
        {
            Some(ext_mime.to_string())
        }
        _ => None,
    }
}

/// 过滤不应原样透传给 GPUI 的传输层响应头。
fn should_forward_response_header(name: &str) -> bool {
    !matches!(
        name.to_ascii_lowercase().as_str(),
        "content-encoding" | "transfer-encoding" | "content-length" | "connection"
    )
}

impl HttpClient for DiscourseGpuiHttpClient {
    fn user_agent(&self) -> Option<&HeaderValue> {
        Some(&self.default_user_agent)
    }

    fn proxy(&self) -> Option<&Url> {
        None
    }

    fn send(
        &self,
        req: Request<AsyncBody>,
    ) -> BoxFuture<'static, anyhow::Result<Response<AsyncBody>>> {
        let method = req.method().clone();
        let uri_str = req.uri().to_string();
        let discourse = self.discourse.clone();
        let tokio_handle = self.tokio_handle.clone();
        let media_cache = Arc::clone(&self.media_cache);
        let limiter = Arc::clone(&self.same_origin_limiter);
        let next_in_flight_token = Arc::clone(&self.next_in_flight_token);
        let in_flight = Arc::clone(&self.in_flight);
        let failed_cooldown = Arc::clone(&self.failed_cooldown);
        let host_cooldown = Arc::clone(&self.host_cooldown);

        // 同步入口单次原子采样媒体上下文，保证后续物化与路由一致
        let entry_ctx = discourse.capture_media_entry_context(&uri_str);
        let in_cooldown = self.check_cooldown(&uri_str)
            || self.check_host_cooldown(&entry_ctx.target_url);

        Box::pin(async move {
            if method != Method::GET {
                return Err(anyhow!(
                    "Discourse GPUI 图片代理仅支持 GET 请求，收到: {method} {}",
                    sanitize_url_for_log(&uri_str)
                ));
            }

            let (tx, rx) = oneshot::channel();
            tokio_handle.spawn(async move {
                let is_public_anon = entry_ctx.is_public_anonymous;
                let is_main_avatar = entry_ctx.scope == RateLimitScope::MainAvatar;
                let route_snap = &entry_ctx.route_snapshot;

                // 1. 仅可证公共匿名媒体与明确的同源公开头像路径允许命中共享磁盘缓存（统一 "pub:v1:" 命名空间）；
                // 主站受保护媒体与常规上传图严禁写入或命中共享磁盘缓存，避免跨用户泄漏。
                if is_public_anon || is_main_avatar {
                    let cache_for_read = Arc::clone(&media_cache);
                    let cache_key = format!("pub:v1:{uri_str}");
                    if let Ok(Some((mime, cached_bytes))) =
                        task::spawn_blocking(move || cache_for_read.get_cached_bytes(&cache_key))
                            .await
                    {
                        let headers = vec![
                            ("Content-Type".to_string(), mime),
                            ("X-Linuxdo-Media-Cache".to_string(), "HIT".to_string()),
                        ];
                        let _ = tx.send(Ok((200u16, headers, cached_bytes)));
                        return;
                    }
                }

                // 2. 失败或宿主 429 短时冷却期内避免密集重刷
                if in_cooldown {
                    let _ = tx.send(Err("图片加载处于失败或限流冷却期内，已跳过重复请求".to_string()));
                    return;
                }

                let hits_main_origin = discourse.will_media_hit_main_origin(&entry_ctx.target_url);
                if (hits_main_origin && discourse.is_cf_verifying())
                    || discourse.is_cf_or_rate_limited_for_scope(&entry_ctx.scope)
                {
                    let _ = tx.send(Err(
                        "目标站点处于 Cloudflare 验证或 429 退避期，暂停加载媒体资源".to_string(),
                    ));
                    return;
                }

                // 3. 按会话/路由世代与鉴权世代隔离的同 URL 在途请求合并
                let in_flight_key = if is_public_anon {
                    format!("pub:r{}:{uri_str}", route_snap.route_epoch)
                } else {
                    let auth_v = discourse.cookie_store().with_state_read_lock(|v| v);
                    format!(
                        "priv:s{}:r{}:a{auth_v}:{uri_str}",
                        entry_ctx.session_epoch, route_snap.route_epoch
                    )
                };
                enum InFlightRole {
                    Leader(u64),
                    Follower(broadcast::Receiver<SharedFetchResult>),
                }
                let role = {
                    let mut map = in_flight.lock().expect("在途图片去重锁被污染");
                    if let Some(entry) = map.get(&in_flight_key) {
                        InFlightRole::Follower(entry.sender.subscribe())
                    } else {
                        let token = next_in_flight_token
                            .fetch_add(1, Ordering::Relaxed)
                            .wrapping_add(1)
                            .max(1);
                        let (btx, _) = broadcast::channel(4);
                        map.insert(
                            in_flight_key.clone(),
                            InFlightEntry { token, sender: btx },
                        );
                        InFlightRole::Leader(token)
                    }
                };

                let entry_token = match role {
                    InFlightRole::Follower(mut sub) => {
                        let shared = match sub.recv().await {
                            Ok(res) => res,
                            Err(_) => Err("同源在途图片请求已取消".to_string()),
                        };
                        let _ = tx.send(shared);
                        return;
                    }
                    InFlightRole::Leader(token) => token,
                };

                let mut guard = InFlightGuard {
                    map: Arc::clone(&in_flight),
                    key: in_flight_key.clone(),
                    token: entry_token,
                    armed: true,
                };

                // 4. 外层仅管控直连主站非头像图片的同源并发闸门（1..=2），同源公开头像交由内层 MainAvatar 独立 8/24 桶调度，
                // 避免与主站 API/大图抢占；全局 RequestScheduler 许可统一交由内层按每跳 scope 单层获取，消除双重自死锁及 AB-BA 死锁。
                let mut same_origin_permit = if hits_main_origin && !is_main_avatar {
                    let cap = image_concurrency_cap(discourse.rate_limit_config().max_concurrent);
                    let origin_permit = limiter.acquire(cap).await;
                    if discourse.is_cf_verifying() || discourse.is_cf_or_rate_limited() {
                        guard.armed = false;
                        let sender = take_in_flight_sender_if_token(
                            &in_flight,
                            &in_flight_key,
                            entry_token,
                        );
                        let msg =
                            "主站处于 Cloudflare 验证或 429 冷却期，已中止直连图片请求".to_string();
                        if let Some(btx) = sender {
                            let _ = btx.send(Err(msg.clone()));
                        }
                        let _ = tx.send(Err(msg));
                        return;
                    }
                    Some(origin_permit)
                } else {
                    None
                };

                let mut allow_public_disk_cache = is_public_anon || is_main_avatar;
                let mut require_avatar_final_url_check = !is_public_anon && is_main_avatar;
                let cache_epoch = media_cache.current_committed_epoch();
                let mut observed_final_url = entry_ctx.target_url.clone();
                let fetch_res: Result<RawFetchPayload, DiscourseError> = if is_public_anon {
                    match discourse
                        .fetch_public_anonymous_resource_hop_by_hop(&entry_ctx.target_url)
                        .await
                    {
                        Ok(AnonymousMediaFetchOutcome::Ok {
                            status,
                            headers,
                            bytes,
                            final_url,
                        }) => {
                            observed_final_url = final_url.clone();
                            let retry_fallback =
                                entry_ctx.used_cdn && matches!(status, 403 | 404 | 500..=599);
                            if retry_fallback {
                                if status == 429 {
                                    let retry_after = extract_retry_after_secs(&headers);
                                    let _ = record_host_rate_limit_cooldown(
                                        &host_cooldown,
                                        &final_url,
                                        retry_after,
                                    );
                                } else if response_has_cf_mitigated(&headers) {
                                    let _ = record_host_cf_cooldown(&host_cooldown, &final_url);
                                }
                                if !is_host_in_cooldown(&host_cooldown, &uri_str)
                                    && !discourse.is_cf_verifying()
                                    && !discourse.is_cf_or_rate_limited()
                                {
                                    let fallback_is_avatar =
                                        discourse.scope_for_url(&uri_str) == RateLimitScope::MainAvatar;
                                    allow_public_disk_cache = fallback_is_avatar;
                                    require_avatar_final_url_check = fallback_is_avatar;
                                    observed_final_url = uri_str.clone();
                                    match fetch_main_origin_fallback_for_adapter(
                                        &discourse,
                                        &limiter,
                                        &host_cooldown,
                                        &entry_ctx,
                                        &uri_str,
                                        &mut same_origin_permit,
                                    )
                                    .await
                                    {
                                        Ok((payload, final_fallback_url)) => {
                                            observed_final_url = final_fallback_url;
                                            Ok(payload)
                                        }
                                        Err(fallback_err) => Err(fallback_err),
                                    }
                                } else {
                                    Ok((status, headers, bytes))
                                }
                            } else {
                                Ok((status, headers, bytes))
                            }
                        }
                        Ok(AnonymousMediaFetchOutcome::RedirectLimitExceeded) => {
                            allow_public_disk_cache = false;
                            require_avatar_final_url_check = false;
                            Err(DiscourseError::Network(
                                "公共匿名媒体重定向跳数超出安全上限".to_string(),
                            ))
                        }
                        Ok(AnonymousMediaFetchOutcome::RequiresAuthenticatedMainOrigin {
                            url: target_url,
                        }) => {
                            // 跨入主站受保护资源或公网主站兜底回退：严禁写入公共匿名缓存，改走只读认证快照
                            allow_public_disk_cache = false;
                            require_avatar_final_url_check = false;
                            observed_final_url = target_url.clone();
                            match fetch_main_origin_fallback_for_adapter(
                                &discourse,
                                &limiter,
                                &host_cooldown,
                                &entry_ctx,
                                &target_url,
                                &mut same_origin_permit,
                            )
                            .await
                            {
                                Ok((payload, final_fallback_url)) => {
                                    observed_final_url = final_fallback_url;
                                    Ok(payload)
                                }
                                Err(fallback_err) => Err(fallback_err),
                            }
                        }
                        Err(err) => {
                            match &err {
                                DiscourseError::RateLimited { retry_after_secs } => {
                                    let _ = record_host_rate_limit_cooldown(
                                        &host_cooldown,
                                        &entry_ctx.target_url,
                                        *retry_after_secs,
                                    );
                                }
                                DiscourseError::CfChallenge { url, .. } => {
                                    let _ = record_host_cf_cooldown(&host_cooldown, url);
                                }
                                _ => {}
                            }
                            if entry_ctx.used_cdn
                                && !is_host_in_cooldown(&host_cooldown, &uri_str)
                                && !discourse.is_cf_verifying()
                                && !discourse.is_cf_or_rate_limited()
                            {
                                let fallback_is_avatar =
                                    discourse.scope_for_url(&uri_str) == RateLimitScope::MainAvatar;
                                allow_public_disk_cache = fallback_is_avatar;
                                require_avatar_final_url_check = fallback_is_avatar;
                                observed_final_url = uri_str.clone();
                                match fetch_main_origin_fallback_for_adapter(
                                    &discourse,
                                    &limiter,
                                    &host_cooldown,
                                    &entry_ctx,
                                    &uri_str,
                                    &mut same_origin_permit,
                                )
                                .await
                                {
                                    Ok((payload, final_fallback_url)) => {
                                        observed_final_url = final_fallback_url;
                                        Ok(payload)
                                    }
                                    Err(fallback_err) => Err(fallback_err),
                                }
                            } else {
                                Err(err)
                            }
                        }
                    }
                } else {
                    match discourse.materialize_media_auth_snapshot(&entry_ctx) {
                        Ok(snap) => {
                            match discourse
                                .fetch_main_origin_readonly_media_with_snapshot_and_final_url(
                                    snap,
                                    &entry_ctx.target_url,
                                )
                                .await
                            {
                                Ok((status, headers, bytes, final_url)) => {
                                    observed_final_url = final_url;
                                    Ok((status, headers, bytes))
                                }
                                Err(err) => Err(err),
                            }
                        }
                        Err(err) => Err(err),
                    }
                };

                let shared_res: SharedFetchResult = match fetch_res {
                    Ok((status, headers, bytes)) => {
                        if allow_public_disk_cache
                            && status == 200
                            && bytes.len() <= MAX_CACHEABLE_MEDIA_BYTES
                            && is_response_public_cacheable(&headers)
                            && !observed_final_url.to_ascii_lowercase().contains("secure-uploads")
                            && (!require_avatar_final_url_check
                                || is_main_origin_public_avatar_cacheable_final_url(
                                    &observed_final_url,
                                    &route_snap.base_url,
                                ))
                            && let Some(mime) = infer_cacheable_mime(&uri_str, &headers)
                        {
                            let cache_for_write = Arc::clone(&media_cache);
                            let write_key = format!("pub:v1:{uri_str}");
                            let write_bytes = bytes.clone();
                            let write_headers = headers.clone();
                            task::spawn_blocking(move || {
                                let _ = cache_for_write.put_verified(
                                    &write_key,
                                    &mime,
                                    &write_headers,
                                    &write_bytes,
                                    Some(cache_epoch),
                                );
                            });
                        } else if status == 429 {
                            let retry_after = extract_retry_after_secs(&headers);
                            warn!(
                                hits_main_origin,
                                retry_after = ?retry_after,
                                url = %sanitize_url_for_log(&observed_final_url),
                                "媒体资源请求触发 HTTP 429"
                            );
                            let dur = record_host_rate_limit_cooldown(
                                &host_cooldown,
                                &observed_final_url,
                                retry_after,
                            );
                            record_media_cooldown(&failed_cooldown, &uri_str, dur);
                        } else if matches!(status, 403 | 503) {
                            debug!(
                                hits_main_origin,
                                status,
                                url = %sanitize_url_for_log(&observed_final_url),
                                "媒体资源请求返回校验/拦截状态"
                            );
                            let dur = if response_has_cf_mitigated(&headers) {
                                record_host_cf_cooldown(&host_cooldown, &observed_final_url)
                            } else {
                                FAILURE_COOLDOWN_CF
                            };
                            record_media_cooldown(&failed_cooldown, &uri_str, dur);
                        } else if !(200..300).contains(&status) {
                            record_media_cooldown(
                                &failed_cooldown,
                                &uri_str,
                                FAILURE_COOLDOWN_NORMAL,
                            );
                        }
                        Ok((status, headers, bytes))
                    }
                    Err(err) => {
                        match &err {
                            DiscourseError::RateLimited { retry_after_secs } => {
                                let dur = record_host_rate_limit_cooldown(
                                    &host_cooldown,
                                    &observed_final_url,
                                    *retry_after_secs,
                                );
                                record_media_cooldown(&failed_cooldown, &uri_str, dur);
                            }
                            DiscourseError::CfChallenge { url, .. } => {
                                let dur = record_host_cf_cooldown(&host_cooldown, url);
                                record_media_cooldown(&failed_cooldown, &uri_str, dur);
                            }
                            _ => {
                                record_media_cooldown(
                                    &failed_cooldown,
                                    &uri_str,
                                    FAILURE_COOLDOWN_CF,
                                );
                            }
                        }
                        Err(err.to_string())
                    }
                };

                guard.armed = false;
                let sender =
                    take_in_flight_sender_if_token(&in_flight, &in_flight_key, entry_token);
                if let Some(btx) = sender {
                    let _ = btx.send(shared_res.clone());
                }
                let _ = tx.send(shared_res);
            });

            let (status_u16, headers, bytes) = rx
                .await
                .map_err(|_| anyhow!("Tokio 后台资源加载任务异常中止"))?
                .map_err(|msg| anyhow!("{msg}"))?;

            let status = StatusCode::from_u16(status_u16)
                .map_err(|e| anyhow!("无效 HTTP 状态码 {status_u16}: {e}"))?;

            let mut builder = Response::builder().status(status);
            for (name, value) in headers {
                if should_forward_response_header(&name) {
                    builder = builder.header(name.as_str(), value.as_str());
                }
            }

            builder
                .body(AsyncBody::from(bytes))
                .map_err(|e| anyhow!("构造 GPUI HTTP 响应失败: {e}"))
        })
    }
}

#[cfg(test)]
mod tests {
    use std::{
        collections::HashMap,
        sync::Mutex,
        time::{Duration, Instant},
    };

    use tokio::sync::broadcast;

    use super::{
        FAILURE_COOLDOWN_HOST_CF, InFlightEntry, MAX_COOLDOWN_ENTRIES, MAX_RETRY_AFTER_SECS,
        extract_retry_after_secs, image_concurrency_cap, infer_cacheable_mime, is_host_in_cooldown,
        is_response_public_cacheable, is_same_site_origin, record_host_cf_cooldown,
        record_host_rate_limit_cooldown, record_media_cooldown, should_forward_response_header,
        take_in_flight_sender_if_token,
    };

    #[test]
    fn filters_hop_and_encoding_headers() {
        assert!(!should_forward_response_header("Content-Encoding"));
        assert!(!should_forward_response_header("transfer-encoding"));
        assert!(!should_forward_response_header("Content-Length"));
        assert!(should_forward_response_header("Content-Type"));
        assert!(should_forward_response_header("Cache-Control"));
    }

    #[test]
    fn infers_cacheable_image_mime_safely() {
        assert_eq!(
            infer_cacheable_mime(
                "https://linux.do/user_avatar/linux.do/neo/96/1.png",
                &[("Content-Type".into(), "image/webp; charset=utf-8".into())]
            ),
            Some("image/webp".into())
        );
        assert_eq!(
            infer_cacheable_mime(
                "https://linux.do/uploads/default/a.jpg?v=1",
                &[("Content-Type".into(), "application/octet-stream".into())]
            ),
            Some("image/jpeg".into())
        );
        assert_eq!(
            infer_cacheable_mime(
                "https://linux.do/latest.json",
                &[("Content-Type".into(), "application/json".into())]
            ),
            None
        );
    }

    #[test]
    fn detects_same_origin_and_clamps_image_concurrency() {
        assert!(is_same_site_origin(
            "https://linux.do/user_avatar/linux.do/a/96/1.png",
            "https://linux.do"
        ));
        assert!(is_same_site_origin(
            "https://cdn.linux.do/uploads/original/1.png",
            "https://linux.do"
        ));
        assert!(!is_same_site_origin(
            "https://example.com/pic.png",
            "https://linux.do"
        ));
        assert_eq!(image_concurrency_cap(0), 1);
        assert_eq!(image_concurrency_cap(1), 1);
        assert_eq!(image_concurrency_cap(2), 2);
        assert_eq!(image_concurrency_cap(3), 2);
        assert_eq!(image_concurrency_cap(10), 2);
        assert_eq!(
            extract_retry_after_secs(&[("Retry-After".into(), "420".into())]),
            Some(420)
        );
        assert_eq!(
            extract_retry_after_secs(&[("retry-after".into(), "0".into())]),
            None
        );
    }

    #[test]
    fn take_in_flight_sender_if_token_never_removes_newer_generation() {
        let map = Mutex::new(HashMap::new());
        let (tx1, _) = broadcast::channel(4);
        let (tx2, _) = broadcast::channel(4);

        map.lock()
            .unwrap()
            .insert("k".to_string(), InFlightEntry { token: 1, sender: tx1 });
        // 新代次写入同 key
        map.lock()
            .unwrap()
            .insert("k".to_string(), InFlightEntry { token: 2, sender: tx2 });

        // 旧 token=1 释放绝不能移除新条目 token=2
        assert!(take_in_flight_sender_if_token(&map, "k", 1).is_none());
        assert_eq!(map.lock().unwrap().get("k").map(|e| e.token), Some(2));

        // 匹配 token=2 正常取走并移除
        assert!(take_in_flight_sender_if_token(&map, "k", 2).is_some());
        assert!(map.lock().unwrap().is_empty());
    }

    #[test]
    fn media_cooldown_enforces_512_hard_cap_evicting_earliest_expiry() {
        assert_eq!(MAX_COOLDOWN_ENTRIES, 512);
        let map = Mutex::new(HashMap::new());
        for i in 0..512usize {
            let dur = if i == 0 {
                Duration::from_millis(50)
            } else {
                Duration::from_secs(30 + i as u64)
            };
            record_media_cooldown(&map, &format!("https://cdn.example/{i}.png"), dur);
        }
        assert_eq!(map.lock().unwrap().len(), 512);

        // 新增第 513 条时必须驱逐最早到期的 entry 0，严格维持 <= 512
        record_media_cooldown(
            &map,
            "https://cdn.example/512.png",
            Duration::from_secs(600),
        );
        let g = map.lock().unwrap();
        assert_eq!(g.len(), 512);
        assert!(!g.contains_key("https://cdn.example/0.png"));
        assert!(g.contains_key("https://cdn.example/512.png"));
        let _ = Instant::now();
    }

    #[test]
    fn public_cacheability_rejects_private_no_store_and_set_cookie() {
        assert!(is_response_public_cacheable(&[
            ("Content-Type".into(), "image/png".into()),
            ("Cache-Control".into(), "public, max-age=3600".into()),
        ]));
        assert!(!is_response_public_cacheable(&[(
            "Cache-Control".into(),
            "private, max-age=60".into()
        )]));
        assert!(!is_response_public_cacheable(&[(
            "cache-control".into(),
            "no-store, must-revalidate".into()
        )]));
        assert!(!is_response_public_cacheable(&[(
            "Set-Cookie".into(),
            "foo=bar; Path=/".into()
        )]));
    }

    #[test]
    fn host_rate_limit_cooldown_canonicalizes_host_and_clamps_3600s() {
        let host_map = Mutex::new(HashMap::new());
        let dur = record_host_rate_limit_cooldown(
            &host_map,
            "https://CDN.Example.COM:8443/uploads/hop2.png",
            Some(99_999),
        );
        assert_eq!(dur, Duration::from_secs(MAX_RETRY_AFTER_SECS));
        assert!(is_host_in_cooldown(
            &host_map,
            "https://cdn.example.com/another.png"
        ));
        assert!(!is_host_in_cooldown(
            &host_map,
            "https://other.example.com/a.png"
        ));
    }

    #[test]
    fn host_cf_cooldown_isolates_challenged_host_without_affecting_cdn() {
        let host_map = Mutex::new(HashMap::new());
        let dur = record_host_cf_cooldown(
            &host_map,
            "https://LINUX.DO/user_avatar/linux.do/a/96/1.png",
        );
        assert_eq!(dur, FAILURE_COOLDOWN_HOST_CF);
        assert!(is_host_in_cooldown(
            &host_map,
            "https://linux.do/user_avatar/linux.do/b/96/2.png"
        ));
        assert!(!is_host_in_cooldown(
            &host_map,
            "https://cdn.ldstatic.com/user_avatar/linux.do/b/96/2.png"
        ));
    }

    #[test]
    fn main_origin_media_and_api_requests_never_deadlock_under_tight_concurrency() {
        use std::sync::Arc;

        use futures::future::join_all;
        use gpui_kit::http_client::{AsyncBody, HttpClient, Method, Request, StatusCode};
        use linuxdo_discourse::{DiscourseClient, RateLimitConfig};
        use linuxdo_media::DiskMediaCache;
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        use super::DiscourseGpuiHttpClient;

        struct TempDirGuard(std::path::PathBuf);
        impl Drop for TempDirGuard {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }

        let rt = tokio::runtime::Runtime::new().unwrap();
        rt.block_on(async {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let port = listener.local_addr().unwrap().port();
            let base = format!("http://127.0.0.1:{port}");

            let srv = tokio::spawn(async move {
                loop {
                    let Ok((mut stream, _)) = listener.accept().await else {
                        break;
                    };
                    tokio::spawn(async move {
                        let mut buf = [0u8; 4096];
                        let n = stream.read(&mut buf).await.unwrap_or(0);
                        let req = String::from_utf8_lossy(&buf[..n]);
                        let path = req
                            .lines()
                            .next()
                            .and_then(|l| l.split_whitespace().nth(1))
                            .unwrap_or("/");
                        if path.starts_with("/session/current.json") {
                            let body = b"{}";
                            let hdr = format!(
                                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                                body.len()
                            );
                            let _ = stream.write_all(hdr.as_bytes()).await;
                            let _ = stream.write_all(body).await;
                        } else {
                            let body = b"PNG!";
                            let hdr = format!(
                                "HTTP/1.1 200 OK\r\nContent-Type: image/png\r\nCache-Control: private\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                                body.len()
                            );
                            let _ = stream.write_all(hdr.as_bytes()).await;
                            let _ = stream.write_all(body).await;
                        }
                    });
                }
            });

            for max_concurrent in [1_u32, 3_u32] {
                let temp_path = std::env::temp_dir().join(format!(
                    "linuxdo_http_adapter_deadlock_c{max_concurrent}_{}",
                    std::time::SystemTime::now()
                        .duration_since(std::time::UNIX_EPOCH)
                        .unwrap()
                        .as_nanos()
                ));
                let _guard = TempDirGuard(temp_path.clone());
                let cache = Arc::new(DiskMediaCache::new(temp_path, 1024 * 1024, 1024 * 1024));

                let client = DiscourseClient::new(&base).unwrap();
                client.set_rate_limit(RateLimitConfig {
                    max_concurrent,
                    max_per_window: 30,
                    window_seconds: 1,
                });
                let adapter = DiscourseGpuiHttpClient::new(
                    client.clone(),
                    tokio::runtime::Handle::current(),
                    cache,
                );

                let media_futs = (0..6).map(|i| {
                    let req = Request::builder()
                        .method(Method::GET)
                        .uri(format!("{base}/secure-uploads/pic_{i}.png"))
                        .body(AsyncBody::empty())
                        .unwrap();
                    adapter.send(req)
                });
                let avatar_futs = (0..2).map(|i| {
                    let req = Request::builder()
                        .method(Method::GET)
                        .uri(format!("{base}/user_avatar/127.0.0.1/u_{i}/96/{i}.png"))
                        .body(AsyncBody::empty())
                        .unwrap();
                    adapter.send(req)
                });
                let api_futs = (0..2).map(|_| client.fetch_current_user());

                let work = async {
                    let (media_res, avatar_res, api_res) =
                        futures::join!(join_all(media_futs), join_all(avatar_futs), join_all(api_futs));
                    (media_res, avatar_res, api_res)
                };

                let (media_res, avatar_res, api_res) =
                    tokio::time::timeout(Duration::from_secs(5), work)
                        .await
                        .expect("无 CDN 直连主站并发媒体与 API 不应发生调度许可死锁");

                assert_eq!(media_res.len(), 6);
                for res in media_res {
                    let resp = res.unwrap();
                    assert_eq!(resp.status(), StatusCode::OK);
                }
                assert_eq!(avatar_res.len(), 2);
                for res in avatar_res {
                    let resp = res.unwrap();
                    assert_eq!(resp.status(), StatusCode::OK);
                }
                assert_eq!(api_res.len(), 2);
                for res in api_res {
                    assert!(res.unwrap().is_none());
                }
            }

            srv.abort();
        });
    }

    #[test]
    fn main_origin_avatar_bypasses_same_origin_cap_and_caches_only_public_responses() {
        use std::{
            collections::HashMap as StdHashMap,
            sync::{
                Arc, Mutex as StdMutex,
                atomic::{AtomicUsize, Ordering as AtomicOrdering},
            },
        };

        use futures::future::join_all;
        use gpui_kit::http_client::{AsyncBody, HttpClient, Method, Request, StatusCode};
        use linuxdo_discourse::{DiscourseClient, RateLimitConfig};
        use linuxdo_media::DiskMediaCache;
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        use super::DiscourseGpuiHttpClient;

        struct TempDirGuard(std::path::PathBuf);
        impl Drop for TempDirGuard {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }

        let rt = tokio::runtime::Runtime::new().unwrap();
        rt.block_on(async {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let port = listener.local_addr().unwrap().port();
            let base = format!("http://127.0.0.1:{port}");

            let active_avatars = Arc::new(AtomicUsize::new(0));
            let peak_avatars = Arc::new(AtomicUsize::new(0));
            let hits_by_path = Arc::new(StdMutex::new(StdHashMap::<String, usize>::new()));

            let active_c = Arc::clone(&active_avatars);
            let peak_c = Arc::clone(&peak_avatars);
            let hits_c = Arc::clone(&hits_by_path);

            let srv = tokio::spawn(async move {
                loop {
                    let Ok((mut stream, _)) = listener.accept().await else {
                        break;
                    };
                    let active_c = Arc::clone(&active_c);
                    let peak_c = Arc::clone(&peak_c);
                    let hits_c = Arc::clone(&hits_c);
                    tokio::spawn(async move {
                        let mut buf = [0u8; 4096];
                        let n = stream.read(&mut buf).await.unwrap_or(0);
                        let req = String::from_utf8_lossy(&buf[..n]);
                        let path = req
                            .lines()
                            .next()
                            .and_then(|l| l.split_whitespace().nth(1))
                            .unwrap_or("/")
                            .to_string();
                        {
                            let mut map = hits_c.lock().unwrap();
                            *map.entry(path.clone()).or_insert(0) += 1;
                        }

                        if path.contains("/redir_secure/") {
                            let hdr = "HTTP/1.1 302 Found\r\nLocation: /uploads/secure-uploads/secret.png\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
                            let _ = stream.write_all(hdr.as_bytes()).await;
                            return;
                        }

                        let is_timed_avatar = path.contains("/user_avatar/127.0.0.1/u_");
                        if is_timed_avatar {
                            let cur = active_c.fetch_add(1, AtomicOrdering::SeqCst) + 1;
                            let _ = peak_c.fetch_max(cur, AtomicOrdering::SeqCst);
                            tokio::time::sleep(Duration::from_millis(120)).await;
                            active_c.fetch_sub(1, AtomicOrdering::SeqCst);
                        }

                        let body = b"PNG!";
                        let extra = if path.contains("/with_cookie/") {
                            "Cache-Control: public, max-age=3600\r\nSet-Cookie: sid=bad; Path=/\r\n"
                        } else if path.contains("/private/") {
                            "Cache-Control: private, max-age=3600\r\n"
                        } else {
                            "Cache-Control: public, max-age=3600\r\n"
                        };
                        let hdr = format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: image/png\r\n{extra}Content-Length: {}\r\nConnection: close\r\n\r\n",
                            body.len()
                        );
                        let _ = stream.write_all(hdr.as_bytes()).await;
                        let _ = stream.write_all(body).await;
                    });
                }
            });

            let temp_path = std::env::temp_dir().join(format!(
                "linuxdo_http_adapter_avatar_cache_{}",
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap()
                    .as_nanos()
            ));
            let _guard = TempDirGuard(temp_path.clone());
            let cache = Arc::new(DiskMediaCache::new(temp_path, 1024 * 1024, 1024 * 1024));

            let client = DiscourseClient::new(&base).unwrap();
            client.set_rate_limit(RateLimitConfig {
                max_concurrent: 2,
                max_per_window: 24,
                window_seconds: 3,
            });
            let adapter = DiscourseGpuiHttpClient::new(
                client,
                tokio::runtime::Handle::current(),
                Arc::clone(&cache),
            );

            // 1. 同时请求 4 张同源公开头像：实测并发必须突破外层 SameOriginLimiter(1..=2) 上限
            let futs = (0..4).map(|i| {
                let req = Request::builder()
                    .method(Method::GET)
                    .uri(format!("{base}/user_avatar/127.0.0.1/u_{i}/96/{i}.png"))
                    .body(AsyncBody::empty())
                    .unwrap();
                adapter.send(req)
            });
            let res_list = join_all(futs).await;
            for r in res_list {
                assert_eq!(r.unwrap().status(), StatusCode::OK);
            }
            assert!(
                peak_avatars.load(AtomicOrdering::SeqCst) >= 3,
                "同源公开头像应绕过外层 SameOriginLimiter(2) 并发卡口"
            );

            // 2. 等待 pub:v1 公共缓存写盘完成后二次请求 u_0：应命中磁盘缓存且不再打向服务端
            let u0_url = format!("{base}/user_avatar/127.0.0.1/u_0/96/0.png");
            let u0_cache_key = format!("pub:v1:{u0_url}");
            let mut cached = false;
            for _ in 0..40 {
                if cache.get_cached_bytes(&u0_cache_key).is_some() {
                    cached = true;
                    break;
                }
                tokio::time::sleep(Duration::from_millis(25)).await;
            }
            assert!(cached, "200 + public 同源公开头像应写入 pub:v1 公共磁盘缓存");

            let hit_req = Request::builder()
                .method(Method::GET)
                .uri(&u0_url)
                .body(AsyncBody::empty())
                .unwrap();
            let hit_resp = adapter.send(hit_req).await.unwrap();
            assert_eq!(hit_resp.status(), StatusCode::OK);
            assert_eq!(
                hit_resp
                    .headers()
                    .get("X-Linuxdo-Media-Cache")
                    .and_then(|v| v.to_str().ok()),
                Some("HIT")
            );
            assert_eq!(
                hits_by_path
                    .lock()
                    .unwrap()
                    .get("/user_avatar/127.0.0.1/u_0/96/0.png")
                    .copied(),
                Some(1)
            );

            // 3. 含 Set-Cookie、Cache-Control: private 或 302 跳转至 /uploads/secure-uploads/ 的同源头像绝不写盘
            let non_cache_paths = [
                "/user_avatar/127.0.0.1/with_cookie/96/1.png",
                "/user_avatar/127.0.0.1/private/96/1.png",
                "/user_avatar/127.0.0.1/redir_secure/96/1.png",
            ];
            for path in non_cache_paths {
                let url = format!("{base}{path}");
                let r1 = adapter
                    .send(
                        Request::builder()
                            .method(Method::GET)
                            .uri(&url)
                            .body(AsyncBody::empty())
                            .unwrap(),
                    )
                    .await
                    .unwrap();
                assert_eq!(r1.status(), StatusCode::OK);
            }
            tokio::time::sleep(Duration::from_millis(80)).await;
            for path in non_cache_paths {
                let url = format!("{base}{path}");
                assert!(
                    cache.get_cached_bytes(&format!("pub:v1:{url}")).is_none(),
                    "{path} 不允许写入 pub:v1 公共磁盘缓存"
                );
                let r2 = adapter
                    .send(
                        Request::builder()
                            .method(Method::GET)
                            .uri(&url)
                            .body(AsyncBody::empty())
                            .unwrap(),
                    )
                    .await
                    .unwrap();
                assert_eq!(r2.status(), StatusCode::OK);
                assert!(r2.headers().get("X-Linuxdo-Media-Cache").is_none());
            }
            {
                let map = hits_by_path.lock().unwrap();
                assert_eq!(map.get("/user_avatar/127.0.0.1/with_cookie/96/1.png").copied(), Some(2));
                assert_eq!(map.get("/user_avatar/127.0.0.1/private/96/1.png").copied(), Some(2));
                assert_eq!(map.get("/user_avatar/127.0.0.1/redir_secure/96/1.png").copied(), Some(2));
                assert_eq!(map.get("/uploads/secure-uploads/secret.png").copied(), Some(2));
            }

            srv.abort();
        });
    }
}
