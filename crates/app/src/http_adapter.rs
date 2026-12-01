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
use tokio::{runtime::Runtime, sync::oneshot};

/// 桥接 GPUI 图片/资源加载管线与 `DiscourseClient` 的 HTTP 适配器。
pub struct DiscourseGpuiHttpClient {
    discourse: DiscourseClient,
    tokio_rt: Arc<Runtime>,
    default_user_agent: HeaderValue,
}

impl DiscourseGpuiHttpClient {
    /// 创建适配器实例（需传入与主窗口共享的 `DiscourseClient` 与 Tokio 运行时）。
    pub fn new(discourse: DiscourseClient, tokio_rt: Arc<Runtime>) -> Self {
        let default_user_agent = HeaderValue::from_static(
            "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36 Edg/131.0.0.0",
        );
        Self {
            discourse,
            tokio_rt,
            default_user_agent,
        }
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

        Box::pin(async move {
            if method != Method::GET {
                return Err(anyhow!(
                    "Discourse GPUI 图片代理仅支持 GET 请求，收到: {method} {uri_str}"
                ));
            }

            let (tx, rx) = oneshot::channel();
            tokio_rt.spawn(async move {
                let result = discourse.fetch_raw_resource(&uri_str).await;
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
    use super::should_forward_response_header;

    #[test]
    fn filters_hop_and_encoding_headers() {
        assert!(!should_forward_response_header("Content-Encoding"));
        assert!(!should_forward_response_header("transfer-encoding"));
        assert!(!should_forward_response_header("Content-Length"));
        assert!(should_forward_response_header("Content-Type"));
        assert!(should_forward_response_header("Cache-Control"));
    }
}
