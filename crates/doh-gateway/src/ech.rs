//! 支持真 ECH（Encrypted Client Hello）与优选 IP 故障反馈的上游 TLS 连接器。

use std::{
    net::{IpAddr, SocketAddr},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use rustls::{
    ClientConfig, RootCertStore,
    client::{EchConfig, EchMode, EchStatus},
    pki_types::{EchConfigListBytes, ServerName},
};
use tokio::net::TcpStream;
use tokio_rustls::{TlsConnector, client::TlsStream};
use tracing::{debug, warn};

use crate::{
    cert::aws_lc_provider,
    dns::DohResolver,
    error::{DohGatewayError, Result},
    probe::{default_root_store, encode_ech_config_list, extract_ech_rejection},
    select::{Selector, is_cf_covered_host},
};

const TCP_CONNECT_TIMEOUT: Duration = Duration::from_secs(6);
const TLS_HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(8);

/// 封装与真实上游建立好的 TLS 流。
pub type UpstreamTls = TlsStream<TcpStream>;

pub trait UpstreamTlsExt {
    fn is_h2(&self) -> bool;
    fn ech_status(&self) -> EchStatus;
}

impl UpstreamTlsExt for UpstreamTls {
    fn is_h2(&self) -> bool {
        self.get_ref().1.alpn_protocol() == Some(b"h2")
    }

    fn ech_status(&self) -> EchStatus {
        self.get_ref().1.ech_status()
    }
}

/// 进程内全链路共享的 DoH + ECH 上游传输连接器。
pub struct DohTlsConnector {
    dns: Arc<DohResolver>,
    selector: Arc<Selector>,
    enable_ech: AtomicBool,
    root_store: Arc<RootCertStore>,
    #[cfg(test)]
    allow_loopback: bool,
}

impl DohTlsConnector {
    pub fn new(dns: Arc<DohResolver>, selector: Arc<Selector>, enable_ech: bool) -> Arc<Self> {
        Arc::new(Self {
            dns,
            selector,
            enable_ech: AtomicBool::new(enable_ech),
            root_store: Arc::clone(default_root_store()),
            #[cfg(test)]
            allow_loopback: false,
        })
    }

    #[cfg(test)]
    pub(crate) fn new_for_test(
        dns: Arc<DohResolver>,
        selector: Arc<Selector>,
        enable_ech: bool,
        root_store: Arc<RootCertStore>,
        allow_loopback: bool,
    ) -> Arc<Self> {
        Arc::new(Self {
            dns,
            selector,
            enable_ech: AtomicBool::new(enable_ech),
            root_store,
            allow_loopback,
        })
    }

    pub fn set_ech_enabled(&self, enabled: bool) {
        self.enable_ech.store(enabled, Ordering::Release);
    }

    pub fn selector(&self) -> &Arc<Selector> {
        &self.selector
    }

    pub fn dns(&self) -> &Arc<DohResolver> {
        &self.dns
    }

    fn is_ip_allowed(&self, ip: IpAddr) -> bool {
        #[cfg(test)]
        if self.allow_loopback {
            return true;
        }
        !ip.is_loopback() && !ip.is_unspecified()
    }

    /// 综合 Cloudflare 优选池、自定义字面节点与 DoH 解析目标主机名候选 IP 列表。
    pub async fn resolve_target_ips(&self, host: &str) -> Result<Vec<IpAddr>> {
        let trimmed = host.trim().trim_end_matches('.');
        if let Ok(ip) = trimmed.parse::<IpAddr>() {
            if !self.is_ip_allowed(ip) {
                return Err(DohGatewayError::Proxy(format!("拒绝连接本地回环地址: {ip}")));
            }
            return Ok(vec![ip]);
        }

        let mut merged = Vec::new();
        let covered_preferred = self.selector.lookup_covered_ips(trimmed);
        for ip in covered_preferred {
            if self.is_ip_allowed(ip) && !merged.contains(&ip) {
                merged.push(ip);
            }
        }

        // 若未开启自动优选但用户配置了自定义 CF IP，且命中覆盖域，优先尝试自定义 IP
        if merged.is_empty() && is_cf_covered_host(trimmed, &self.dns.ech_policy()) {
            for ip in self.selector.custom_literal_ips() {
                if self.is_ip_allowed(ip) && !merged.contains(&ip) {
                    merged.push(ip);
                }
            }
        }

        match self.dns.lookup_ips(trimmed).await {
            Ok(doh_ips) => {
                for ip in doh_ips {
                    if self.is_ip_allowed(ip) && !merged.contains(&ip) {
                        merged.push(ip);
                    }
                }
            }
            Err(err) if merged.is_empty() => return Err(err),
            Err(_) => {}
        }

        if merged.is_empty() {
            return Err(DohGatewayError::Dns(format!("未解析到有效上游地址: {trimmed}")));
        }
        Ok(merged)
    }

    /// 建立纯粹的 DoH 选址 TCP 隧道连接（不执行本地 TLS 解密）。
    pub async fn connect_tcp(&self, host: &str, port: u16) -> Result<TcpStream> {
        let ips = self.resolve_target_ips(host).await?;
        let mut last_err = None;
        for ip in ips.into_iter().take(4) {
            let addr = SocketAddr::new(ip, port);
            match tokio::time::timeout(TCP_CONNECT_TIMEOUT, TcpStream::connect(addr)).await {
                Ok(Ok(stream)) => {
                    let _ = stream.set_nodelay(true);
                    self.selector.record_outcome(ip, true);
                    return Ok(stream);
                }
                Ok(Err(e)) => {
                    self.selector.record_outcome(ip, false);
                    last_err = Some(DohGatewayError::Io(e));
                }
                Err(_) => {
                    self.selector.record_outcome(ip, false);
                    last_err = Some(DohGatewayError::Timeout);
                }
            }
        }
        Err(last_err.unwrap_or(DohGatewayError::Timeout))
    }

    /// 建立带可选真 ECH 与真实证书校验的上游 TLS 连接（供本地 MITM HTTP 转发使用）。
    pub async fn connect_tls(&self, host: &str, port: u16, allow_h2: bool) -> Result<UpstreamTls> {
        let ips = self.resolve_target_ips(host).await?;
        let server_name = ServerName::try_from(host.to_string())
            .map_err(|_| DohGatewayError::Config(format!("无效 TLS 主机名: {host}")))?;

        let mut ech_cfg = if self.enable_ech.load(Ordering::Acquire) {
            self.dns.lookup_ech_config(host).await
        } else {
            None
        };

        let alpn = if allow_h2 {
            vec![b"h2".to_vec(), b"http/1.1".to_vec()]
        } else {
            vec![b"http/1.1".to_vec()]
        };

        let mut last_err = None;
        for ip in ips.into_iter().take(4) {
            let addr = SocketAddr::new(ip, port);
            let mut attempt_ech = ech_cfg.clone();
            for retry_round in 0..2 {
                let tcp = match tokio::time::timeout(TCP_CONNECT_TIMEOUT, TcpStream::connect(addr)).await {
                    Ok(Ok(s)) => {
                        let _ = s.set_nodelay(true);
                        s
                    }
                    Ok(Err(e)) => {
                        self.selector.record_outcome(ip, false);
                        last_err = Some(DohGatewayError::Io(e));
                        break;
                    }
                    Err(_) => {
                        self.selector.record_outcome(ip, false);
                        last_err = Some(DohGatewayError::Timeout);
                        break;
                    }
                };

                let client_cfg = self.build_client_config(attempt_ech.as_ref(), alpn.clone())?;
                let connector = TlsConnector::from(client_cfg);
                match tokio::time::timeout(
                    TLS_HANDSHAKE_TIMEOUT,
                    connector.connect(server_name.clone(), tcp),
                )
                .await
                {
                    Ok(Ok(tls_stream)) => {
                        debug!(
                            host,
                            %ip,
                            h2 = tls_stream.is_h2(),
                            ech = ?tls_stream.ech_status(),
                            "上游 TLS 连接建立成功"
                        );
                        self.selector.record_outcome(ip, true);
                        return Ok(tls_stream);
                    }
                    Ok(Err(err)) => {
                        if retry_round == 0
                            && let Some(Some(retry_configs)) = extract_ech_rejection(&err)
                            && !retry_configs.is_empty()
                        {
                            let encoded = encode_ech_config_list(&retry_configs);
                            warn!(host, %ip, "ECH 配置已过期，采用服务端 retry_configs 刷新重试");
                            self.dns.override_ech_config(host, encoded.clone());
                            ech_cfg = Some(encoded.clone());
                            attempt_ech = Some(encoded);
                            continue;
                        }
                        self.selector.record_outcome(ip, false);
                        last_err = Some(DohGatewayError::Io(err));
                        break;
                    }
                    Err(_) => {
                        self.selector.record_outcome(ip, false);
                        last_err = Some(DohGatewayError::Timeout);
                        break;
                    }
                }
            }
        }

        Err(last_err.unwrap_or(DohGatewayError::Timeout))
    }

    fn build_client_config(
        &self,
        ech: Option<&EchConfigListBytes<'static>>,
        alpn: Vec<Vec<u8>>,
    ) -> Result<Arc<ClientConfig>> {
        let provider = aws_lc_provider();
        let roots = Arc::clone(&self.root_store);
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
        cfg.alpn_protocols = alpn;
        Ok(Arc::new(cfg))
    }
}
