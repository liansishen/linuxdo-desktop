//! DoH / ECH 网关统一错误定义。

use std::net::SocketAddr;

use thiserror::Error;

pub type Result<T> = std::result::Result<T, DohGatewayError>;

#[derive(Error, Debug)]
pub enum DohGatewayError {
    #[error("DNS 解析失败: {0}")]
    Dns(String),

    #[error("TLS 错误: {0}")]
    Tls(#[from] rustls::Error),

    #[error("ECH 握手被服务端拒绝")]
    EchRetry {
        addr: Option<SocketAddr>,
        configs: Vec<u8>,
    },

    #[error("证书签发或校验错误: {0}")]
    Certificate(String),

    #[error("网络 IO 错误: {0}")]
    Io(#[from] std::io::Error),

    #[error("请求/响应解析错误: {0}")]
    Parse(String),

    #[error("代理网关错误: {0}")]
    Proxy(String),

    #[error("配置无效: {0}")]
    Config(String),

    #[error("上游连接或握手超时")]
    Timeout,
}
