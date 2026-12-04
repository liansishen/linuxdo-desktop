//! Cloudflare 边缘节点真 ECH + `/cdn-cgi/trace` 可用性探测，以及 `rustls` TLS 公共构造器。

use std::{
    io,
    net::{IpAddr, SocketAddr},
    sync::{Arc, OnceLock},
    time::{Duration, Instant},
};

use rustls::{
    ClientConfig, RootCertStore,
    client::{EchConfig, EchMode, EchStatus},
    internal::msgs::{codec::Codec as _, handshake::EchConfigPayload},
    pki_types::{EchConfigListBytes, ServerName},
};
use tokio::{
    io::{AsyncReadExt as _, AsyncWriteExt as _},
    net::TcpStream,
};
use tokio_rustls::TlsConnector;
use tracing::debug;

use crate::{
    cert::aws_lc_provider,
    error::{DohGatewayError, Result},
};

static DEFAULT_ROOT_STORE: OnceLock<Arc<RootCertStore>> = OnceLock::new();

/// 返回全局复用的 Mozilla 公共根证书库。
pub fn default_root_store() -> &'static Arc<RootCertStore> {
    DEFAULT_ROOT_STORE.get_or_init(|| {
        let mut store = RootCertStore::empty();
        store.add_parsable_certificates(webpki_root_certs::TLS_SERVER_ROOT_CERTS.iter().cloned());
        Arc::new(store)
    })
}

/// 分段探测超时参数（TCP 建连、TLS 握手、HTTP 往返）。
#[derive(Clone, Copy, Debug)]
pub struct ProbeTimeouts {
    pub tcp: Duration,
    pub tls: Duration,
    pub http: Duration,
}

impl Default for ProbeTimeouts {
    fn default() -> Self {
        Self {
            tcp: Duration::from_millis(2000),
            tls: Duration::from_millis(3000),
            http: Duration::from_millis(2000),
        }
    }
}

impl ProbeTimeouts {
    /// 宽限档：首轮全超时后的慢网络复核预算。
    pub fn patient() -> Self {
        Self {
            tcp: Duration::from_millis(5000),
            tls: Duration::from_millis(6000),
            http: Duration::from_millis(4000),
        }
    }
}

/// 探测失败原因分类。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ProbeFailure {
    TcpConnect,
    TcpTimeout,
    TlsTimeout,
    Tls(String),
    EchRejected { retry_configs: Option<Vec<u8>> },
    HttpTimeout,
    HttpStatus(u16),
    BodyMismatch,
    Http(String),
}

impl ProbeFailure {
    pub fn is_timeout(&self) -> bool {
        matches!(self, Self::TcpTimeout | Self::TlsTimeout | Self::HttpTimeout)
    }
}

impl std::fmt::Display for ProbeFailure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::TcpConnect => write!(f, "tcp connect failed"),
            Self::TcpTimeout => write!(f, "tcp timeout"),
            Self::TlsTimeout => write!(f, "tls timeout"),
            Self::Tls(e) => write!(f, "tls: {e}"),
            Self::EchRejected { retry_configs } => write!(
                f,
                "ech rejected ({})",
                match retry_configs {
                    Some(b) => format!("retry_configs {} bytes", b.len()),
                    None => "no retry_configs".to_string(),
                }
            ),
            Self::HttpTimeout => write!(f, "http timeout"),
            Self::HttpStatus(code) => write!(f, "http {code}"),
            Self::BodyMismatch => write!(f, "trace host mismatch"),
            Self::Http(e) => write!(f, "http: {e}"),
        }
    }
}

/// 单节点探测结果。
#[derive(Clone, Debug)]
pub struct ProbeOutcome {
    pub ip: IpAddr,
    pub latency: Duration,
    pub ok: bool,
    pub failure: Option<ProbeFailure>,
    pub ech_accepted: bool,
}

/// 构造 `rustls::ClientConfig`（显式绑定 `aws_lc_rs` Provider 以兼容 workspace 内的 `ring` 依赖）。
pub fn build_tls_client_config(
    ech: Option<&EchConfigListBytes<'static>>,
    alpn_protocols: Vec<Vec<u8>>,
) -> Result<Arc<ClientConfig>> {
    let provider = aws_lc_provider();
    let roots = Arc::clone(default_root_store());
    let mut cfg = match ech {
        Some(bytes) => {
            let ech_cfg = EchConfig::new(
                bytes.clone(),
                rustls::crypto::aws_lc_rs::hpke::ALL_SUPPORTED_SUITES,
            )?;
            ClientConfig::builder_with_provider(provider)
                .with_ech(EchMode::Enable(ech_cfg))?
                .with_root_certificates(roots)
                .with_no_client_auth()
        }
        None => ClientConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()?
            .with_root_certificates(roots)
            .with_no_client_auth(),
    };
    cfg.alpn_protocols = alpn_protocols;
    Ok(Arc::new(cfg))
}

/// 从 `tokio-rustls` 包装的 `io::Error` 下钻识别服务端拒绝 ECH 并提取可选 `retry_configs`。
pub fn extract_ech_rejection(err: &io::Error) -> Option<Option<Vec<EchConfigPayload>>> {
    let inner = err.get_ref()?;
    let rustls_err = inner.downcast_ref::<rustls::Error>()?;
    match rustls_err {
        rustls::Error::PeerIncompatible(
            rustls::PeerIncompatible::ServerRejectedEncryptedClientHello(configs),
        ) => Some(configs.clone()),
        _ => None,
    }
}

/// 将 `EchConfigPayload` 列表编码为带 `u16` 长度前缀的线格式 `EchConfigListBytes`。
pub fn encode_ech_config_list(configs: &[EchConfigPayload]) -> EchConfigListBytes<'static> {
    let mut out = Vec::new();
    configs.to_vec().encode(&mut out);
    EchConfigListBytes::from(out)
}

/// 对单个候选 Cloudflare IP 发起 `TCP -> TLS 1.3 (ECH) -> GET /cdn-cgi/trace` 验证。
pub async fn probe_cloudflare_ip(
    ip: IpAddr,
    inner_sni: &str,
    ech: Option<&EchConfigListBytes<'static>>,
    timeouts: ProbeTimeouts,
) -> ProbeOutcome {
    let started = Instant::now();
    let fail = |failure: ProbeFailure, ech_accepted: bool| ProbeOutcome {
        ip,
        latency: started.elapsed(),
        ok: false,
        failure: Some(failure),
        ech_accepted,
    };

    let addr = SocketAddr::new(ip, 443);
    let tcp = match tokio::time::timeout(timeouts.tcp, TcpStream::connect(addr)).await {
        Ok(Ok(stream)) => {
            let _ = stream.set_nodelay(true);
            stream
        }
        Ok(Err(_)) => return fail(ProbeFailure::TcpConnect, false),
        Err(_) => return fail(ProbeFailure::TcpTimeout, false),
    };

    let tls_cfg = match build_tls_client_config(ech, vec![b"http/1.1".to_vec()]) {
        Ok(cfg) => cfg,
        Err(e) => return fail(ProbeFailure::Tls(e.to_string()), false),
    };
    let Ok(server_name) = ServerName::try_from(inner_sni.to_string()) else {
        return fail(ProbeFailure::Tls("invalid server name".to_string()), false);
    };
    let connector = TlsConnector::from(tls_cfg);
    let mut tls = match tokio::time::timeout(timeouts.tls, connector.connect(server_name, tcp))
        .await
    {
        Ok(Ok(stream)) => stream,
        Ok(Err(err)) => {
            if let Some(retry_opt) = extract_ech_rejection(&err) {
                let encoded = retry_opt
                    .filter(|c| !c.is_empty())
                    .map(|c| encode_ech_config_list(&c).as_ref().to_vec());
                return fail(
                    ProbeFailure::EchRejected {
                        retry_configs: encoded,
                    },
                    false,
                );
            }
            return fail(ProbeFailure::Tls(err.to_string()), false);
        }
        Err(_) => return fail(ProbeFailure::TlsTimeout, false),
    };

    let ech_accepted = tls.get_ref().1.ech_status() == EchStatus::Accepted;
    if ech.is_some() && !ech_accepted {
        return fail(
            ProbeFailure::Tls("server ignored ECH extension".to_string()),
            false,
        );
    }

    let req = format!(
        "GET /cdn-cgi/trace HTTP/1.1\r\nHost: {inner_sni}\r\nUser-Agent: okhttp/4.12.0\r\nAccept: */*\r\nConnection: close\r\n\r\n"
    );
    let http_fut = async {
        tls.write_all(req.as_bytes()).await?;
        tls.flush().await?;
        let mut raw = Vec::with_capacity(2048);
        let mut buf = [0u8; 2048];
        while raw.len() < 16 * 1024 {
            let n = tls.read(&mut buf).await?;
            if n == 0 {
                break;
            }
            raw.extend_from_slice(&buf[..n]);
        }
        Ok::<Vec<u8>, io::Error>(raw)
    };

    let raw_resp = match tokio::time::timeout(timeouts.http, http_fut).await {
        Ok(Ok(bytes)) => bytes,
        Ok(Err(e)) => return fail(ProbeFailure::Http(e.to_string()), ech_accepted),
        Err(_) => return fail(ProbeFailure::HttpTimeout, ech_accepted),
    };

    let text = String::from_utf8_lossy(&raw_resp);
    let Some((head, body)) = text.split_once("\r\n\r\n") else {
        return fail(ProbeFailure::Http("malformed HTTP response".to_string()), ech_accepted);
    };
    let status_code = head
        .lines()
        .next()
        .and_then(|line| line.split_whitespace().nth(1))
        .and_then(|s| s.parse::<u16>().ok())
        .unwrap_or(0);
    if status_code != 200 {
        return fail(ProbeFailure::HttpStatus(status_code), ech_accepted);
    }

    let host_ok = body.lines().any(|line| {
        line.trim()
            .strip_prefix("h=")
            .is_some_and(|h| h.trim().eq_ignore_ascii_case(inner_sni))
    });
    if !host_ok {
        return fail(ProbeFailure::BodyMismatch, ech_accepted);
    }

    let elapsed = started.elapsed();
    debug!(%ip, latency_ms = elapsed.as_millis(), ech_accepted, "CF 边缘节点探针通过");
    ProbeOutcome {
        ip,
        latency: elapsed,
        ok: true,
        failure: None,
        ech_accepted,
    }
}

/// 验证 ECH 配置字节可被 `rustls` 解析且至少含有一条兼容 HPKE 套件的配置项。
pub fn validate_ech_config_bytes(bytes: &[u8]) -> Result<()> {
    let list = EchConfigListBytes::from(bytes);
    let _ = EchConfig::new(list, rustls::crypto::aws_lc_rs::hpke::ALL_SUPPORTED_SUITES)
        .map_err(DohGatewayError::Tls)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encodes_ech_config_list_and_builds_default_tls_client_config() {
        let cfg = build_tls_client_config(None, vec![b"h2".to_vec(), b"http/1.1".to_vec()])
            .expect("构造标准 ClientConfig");
        assert_eq!(cfg.alpn_protocols.len(), 2);

        let err = validate_ech_config_bytes(&[0x00, 0x01, 0xff]).unwrap_err();
        assert!(matches!(err, DohGatewayError::Tls(_)));
    }
}
