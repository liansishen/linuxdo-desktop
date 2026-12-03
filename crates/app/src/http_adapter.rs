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
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use anyhow::anyhow;
use futures::future::BoxFuture;
use gpui_kit::http_client::{
    AsyncBody, HttpClient, Method, Request, Response, StatusCode, Url, http::HeaderValue,
};
use linuxdo_discourse::{DiscourseClient, parse_retry_after_secs};
use linuxdo_media::{DiskMediaCache, MAX_CACHEABLE_MEDIA_BYTES};
use tokio::{
    runtime::Runtime,
    sync::{Notify, broadcast, oneshot},
    task,
};
use tracing::{debug, warn};

type RawFetchPayload = (u16, Vec<(String, String)>, Vec<u8>);
type SharedFetchResult = Result<RawFetchPayload, String>;

const FAILURE_COOLDOWN_NORMAL: Duration = Duration::from_secs(20);
const FAILURE_COOLDOWN_CF: Duration = Duration::from_secs(3);
const FAILURE_COOLDOWN_RATE_LIMIT: Duration = Duration::from_secs(30);
const SAME_ORIGIN_MIN_PACING: Duration = Duration::from_millis(300);
const MAX_COOLDOWN_ENTRIES: usize = 256;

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

struct InFlightGuard {
    map: Arc<Mutex<HashMap<String, broadcast::Sender<SharedFetchResult>>>>,
    key: String,
    armed: bool,
}

impl Drop for InFlightGuard {
    fn drop(&mut self) {
        if self.armed {
            let mut g = self.map.lock().expect("在途图片去重锁被污染");
            g.remove(&self.key);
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
    tokio_rt: Arc<Runtime>,
    media_cache: Arc<DiskMediaCache>,
    default_user_agent: HeaderValue,
    same_origin_limiter: Arc<SameOriginLimiter>,
    in_flight: Arc<Mutex<HashMap<String, broadcast::Sender<SharedFetchResult>>>>,
    failed_cooldown: Arc<Mutex<HashMap<String, Instant>>>,
}

fn record_media_cooldown(
    cooldown_map: &Mutex<HashMap<String, Instant>>,
    uri_str: &str,
    dur: Duration,
) {
    let now = Instant::now();
    let mut g = cooldown_map.lock().expect("图片冷却锁被污染");
    if g.len() >= MAX_COOLDOWN_ENTRIES {
        g.retain(|_, until| *until > now);
    }
    g.insert(uri_str.to_string(), now + dur);
}

impl DiscourseGpuiHttpClient {
    /// 创建适配器实例（需传入与主窗口共享的 `DiscourseClient`、Tokio 运行时与媒体缓存）。
    pub fn new(
        discourse: DiscourseClient,
        tokio_rt: Arc<Runtime>,
        media_cache: Arc<DiskMediaCache>,
    ) -> Self {
        let default_user_agent = HeaderValue::from_static(
            "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36 Edg/131.0.0.0",
        );
        Self {
            discourse,
            tokio_rt,
            media_cache,
            default_user_agent,
            same_origin_limiter: SameOriginLimiter::new(),
            in_flight: Arc::new(Mutex::new(HashMap::new())),
            failed_cooldown: Arc::new(Mutex::new(HashMap::new())),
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
        let tokio_rt = self.tokio_rt.clone();
        let media_cache = Arc::clone(&self.media_cache);
        let limiter = Arc::clone(&self.same_origin_limiter);
        let in_flight = Arc::clone(&self.in_flight);
        let failed_cooldown = Arc::clone(&self.failed_cooldown);

        let in_cooldown = self.check_cooldown(&uri_str);

        Box::pin(async move {
            if method != Method::GET {
                return Err(anyhow!(
                    "Discourse GPUI 图片代理仅支持 GET 请求，收到: {method} {uri_str}"
                ));
            }

            let (tx, rx) = oneshot::channel();
            tokio_rt.spawn(async move {
                // 1. 先检查内存 + 磁盘缓存
                let cache_for_read = Arc::clone(&media_cache);
                let cache_key = uri_str.clone();
                if let Ok(Some((mime, cached_bytes))) =
                    task::spawn_blocking(move || cache_for_read.get(&cache_key)).await
                {
                    let headers = vec![
                        ("Content-Type".to_string(), mime),
                        ("X-Linuxdo-Media-Cache".to_string(), "HIT".to_string()),
                    ];
                    let _ = tx.send(Ok((200u16, headers, cached_bytes)));
                    return;
                }

                // 2. 失败短时冷却期内避免密集重刷 404 / 限流资源
                if in_cooldown {
                    let _ = tx.send(Err("图片加载处于失败冷却期内，已跳过重复请求".to_string()));
                    return;
                }

                let hits_main_origin = discourse.will_media_hit_main_origin(&uri_str);
                let media_scope = discourse.media_scope_for_url(&uri_str);
                if (hits_main_origin && discourse.is_cf_verifying())
                    || discourse.is_cf_or_rate_limited_for_scope(&media_scope)
                {
                    let _ = tx.send(Err("目标站点处于 Cloudflare 验证或 429 退避期，暂停加载媒体资源".to_string()));
                    return;
                }

                // 3. 同一 URL 在途请求合并（相同头像/反应表情只发一次请求）
                let existing_rx = {
                    let mut map = in_flight.lock().expect("在途图片去重锁被污染");
                    if let Some(sender) = map.get(&uri_str) {
                        Some(sender.subscribe())
                    } else {
                        let (btx, _) = broadcast::channel(4);
                        map.insert(uri_str.clone(), btx);
                        None
                    }
                };

                if let Some(mut sub) = existing_rx {
                    let shared = match sub.recv().await {
                        Ok(res) => res,
                        Err(_) => Err("同源在途图片请求已取消".to_string()),
                    };
                    let _ = tx.send(shared);
                    return;
                }

                let mut guard = InFlightGuard {
                    map: Arc::clone(&in_flight),
                    key: uri_str.clone(),
                    armed: true,
                };

                // 4. 仅当会直连主站时才进入共享调度器 + 主站并发限流；并在拿锁前后双重检查 429/CF 退避期
                let (_sched_permit, _same_origin_permit) = if hits_main_origin {
                    let sched_permit = match discourse.acquire_main_media_permit().await {
                        Ok(p) => p,
                        Err(err) => {
                            let sender = {
                                let mut map = in_flight.lock().expect("在途图片去重锁被污染");
                                guard.armed = false;
                                map.remove(&uri_str)
                            };
                            let msg = err.to_string();
                            if let Some(btx) = sender {
                                let _ = btx.send(Err(msg.clone()));
                            }
                            let _ = tx.send(Err(msg));
                            return;
                        }
                    };
                    let cap = image_concurrency_cap(discourse.rate_limit_config().max_concurrent);
                    let origin_permit = limiter.acquire(cap).await;
                    if discourse.is_cf_verifying() || discourse.is_cf_or_rate_limited() {
                        let sender = {
                            let mut map = in_flight.lock().expect("在途图片去重锁被污染");
                            guard.armed = false;
                            map.remove(&uri_str)
                        };
                        let msg =
                            "主站处于 Cloudflare 验证或 429 冷却期，已中止直连图片请求".to_string();
                        if let Some(btx) = sender {
                            let _ = btx.send(Err(msg.clone()));
                        }
                        let _ = tx.send(Err(msg));
                        return;
                    }
                    (Some(sched_permit), Some(origin_permit))
                } else {
                    (None, None)
                };

                let fetch_res = discourse.fetch_raw_resource(&uri_str).await;
                let shared_res: SharedFetchResult = match fetch_res {
                    Ok((status, headers, bytes)) => {
                        if status == 200
                            && bytes.len() <= MAX_CACHEABLE_MEDIA_BYTES
                            && let Some(mime) = infer_cacheable_mime(&uri_str, &headers)
                        {
                            let cache_for_write = Arc::clone(&media_cache);
                            let write_url = uri_str.clone();
                            let write_bytes = bytes.clone();
                            task::spawn_blocking(move || {
                                cache_for_write.put(&write_url, &mime, &write_bytes);
                            });
                        } else if status == 429 {
                            let retry_after = extract_retry_after_secs(&headers);
                            warn!(
                                hits_main_origin,
                                retry_after = ?retry_after,
                                url = %uri_str.split('?').next().unwrap_or(&uri_str),
                                "媒体资源请求触发 HTTP 429"
                            );
                            record_media_cooldown(
                                &failed_cooldown,
                                &uri_str,
                                Duration::from_secs(retry_after.unwrap_or(30))
                                    .max(FAILURE_COOLDOWN_RATE_LIMIT),
                            );
                        } else if matches!(status, 403 | 503) {
                            debug!(
                                hits_main_origin,
                                status,
                                url = %uri_str.split('?').next().unwrap_or(&uri_str),
                                "媒体资源请求返回校验/拦截状态"
                            );
                            record_media_cooldown(&failed_cooldown, &uri_str, FAILURE_COOLDOWN_CF);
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
                        record_media_cooldown(&failed_cooldown, &uri_str, FAILURE_COOLDOWN_CF);
                        Err(err.to_string())
                    }
                };

                let sender = {
                    let mut map = in_flight.lock().expect("在途图片去重锁被污染");
                    guard.armed = false;
                    map.remove(&uri_str)
                };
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
    use super::{
        extract_retry_after_secs, image_concurrency_cap, infer_cacheable_mime,
        is_same_site_origin, should_forward_response_header,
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
}
