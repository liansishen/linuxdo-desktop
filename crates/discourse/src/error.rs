//! Discourse 客户端统一错误类型定义。

use thiserror::Error;

/// Discourse 网络与协议请求错误。
#[derive(Debug, Error)]
pub enum DiscourseError {
    /// 请求命中 Cloudflare 人机验证或 WAF 挑战。
    #[error("请求触发 Cloudflare 安全校验（HTTP {status}）")]
    CfChallenge { url: String, status: u16 },

    /// 当前会话未登录或已失效。
    #[error("登录会话无效或已过期（HTTP 401/403）")]
    Unauthorized,

    /// 命中服务端限流（HTTP 429）。
    #[error("请求过于频繁，请稍后重试")]
    RateLimited { retry_after_secs: Option<u64> },

    /// 其他非 2xx HTTP 状态码。
    #[error("服务端返回异常状态码 HTTP {status}: {body_preview}")]
    HttpStatus { status: u16, body_preview: String },

    /// 底层网络传输错误（连接、TLS、超时等）。
    #[error("网络请求失败: {0}")]
    Network(String),

    /// JSON 反序列化或响应格式错误。
    #[error("数据解析失败: {0}")]
    Parse(String),
}
