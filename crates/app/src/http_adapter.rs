//! GPUI `HttpClient` 代理适配器。
//!
//! 将 GPUI 内部（包括 `img(...)` 与 `TextView::html` 内联图片）发起的资源请求，
//! 通过后台 Tokio 运行时委托给 `DiscourseClient`，使站内图片与头像自动携带登录
//! Cookie、`cf_clearance` 与同源 `User-Agent`，同时严格保持 GPUI 主线程零阻塞。

use std::sync::Arc;

use anyhow::anyhow;
use futures::future::BoxFuture;
use gpui_kit::http_client::{
    AsyncBody, HttpClient, Method, Request, Response, StatusCode, Url, http::HeaderValue,
};
use linuxdo_discourse::DiscourseClient;
use linuxdo_media::{DiskMediaCache, MAX_CACHEABLE_MEDIA_BYTES};
use tokio::{runtime::Runtime, sync::oneshot, task};

/// 桥接 GPUI 图片/资源加载管线与 `DiscourseClient` 的 HTTP 适配器（支持内存+磁盘双层缓存）。
pub struct DiscourseGpuiHttpClient {
    discourse: DiscourseClient,
    tokio_rt: Arc<Runtime>,
    media_cache: Arc<DiskMediaCache>,
    default_user_agent: HeaderValue,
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
        }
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
///
/// `reqwest` 已经自动完成了压缩流解码并提供了完整解压后的字节切片，
/// 若保留压缩编码或压缩后长度声明反而会误导调用方。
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

        Box::pin(async move {
            if method != Method::GET {
                return Err(anyhow!(
                    "Discourse GPUI 图片代理仅支持 GET 请求，收到: {method} {uri_str}"
                ));
            }

            let (tx, rx) = oneshot::channel();
            tokio_rt.spawn(async move {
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

                let result = discourse.fetch_raw_resource(&uri_str).await;
                if let Ok((200, ref headers, ref bytes)) = result
                    && bytes.len() <= MAX_CACHEABLE_MEDIA_BYTES
                    && let Some(mime) = infer_cacheable_mime(&uri_str, headers)
                {
                    let cache_for_write = Arc::clone(&media_cache);
                    let write_url = uri_str.clone();
                    let write_bytes = bytes.clone();
                    task::spawn_blocking(move || {
                        cache_for_write.put(&write_url, &mime, &write_bytes);
                    });
                }
                let _ = tx.send(result);
            });

            let (status_u16, headers, bytes) = rx
                .await
                .map_err(|_| anyhow!("Tokio 后台资源加载任务异常中止"))?
                .map_err(|err| anyhow!("{err}"))?;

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
    use super::{infer_cacheable_mime, should_forward_response_header};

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
}
