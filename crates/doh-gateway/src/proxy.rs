//! 本地回环 HTTP CONNECT 代理网关：按策略对目标域名执行 MITM（ECH + h2/h1 上游复用），
//! 对非目标域名及 Turnstile 验证域执行纯 DoH 解析 + 透明 TCP 双向转发，拒绝回环 SSRF。

use std::{
    collections::HashMap,
    convert::Infallible,
    net::{IpAddr, SocketAddr},
    sync::Arc,
};

use bytes::Bytes;
use http::{HeaderMap, HeaderValue, Method, Request, Response, StatusCode, Uri, Version};
use http_body_util::{BodyExt as _, Empty, Full, combinators::BoxBody};
use hyper::{
    body::Incoming,
    client::conn::{http1 as client_h1, http2 as client_h2},
    header::{CONNECTION, HOST, HeaderName, TE, TRAILER, TRANSFER_ENCODING, UPGRADE},
    server::conn::http1 as server_h1,
    service::service_fn,
};
use hyper_util::{
    rt::{TokioExecutor, TokioIo},
    server::conn::auto as server_auto,
};
use linuxdo_core::settings::EchDnsPolicyConfig;
use parking_lot::RwLock;
use tokio::{
    net::{TcpListener, TcpStream},
    sync::{Mutex as AsyncMutex, watch},
    task::JoinHandle,
};
use tokio_rustls::TlsAcceptor;
use tracing::{debug, info, warn};

use crate::{
    cert::CertManager,
    ech::{DohTlsConnector, UpstreamTlsExt as _},
    error::{DohGatewayError, Result},
    select::is_cf_covered_host,
};

type ProxyBody = BoxBody<Bytes, hyper::Error>;

fn empty_body() -> ProxyBody {
    Empty::<Bytes>::new()
        .map_err(|never| match never {})
        .boxed()
}

fn text_body(msg: impl Into<String>) -> ProxyBody {
    Full::new(Bytes::from(msg.into()))
        .map_err(|never| match never {})
        .boxed()
}

fn error_response(status: StatusCode, msg: impl Into<String>) -> Response<ProxyBody> {
    Response::builder()
        .status(status)
        .header("content-type", "text/plain; charset=utf-8")
        .body(text_body(msg))
        .unwrap_or_else(|_| Response::new(empty_body()))
}

/// 判定是否为 Cloudflare 人机验证 Turnstile 域（强制走透明隧道，避免 MITM 破坏端到端校验）。
pub fn is_cf_challenge_host(host: &str) -> bool {
    let h = host.trim().trim_end_matches('.');
    h.eq_ignore_ascii_case("challenges.cloudflare.com")
        || h.to_ascii_lowercase().ends_with(".challenges.cloudflare.com")
}

/// 判定 CONNECT 目标是否应走本地 TLS MITM + ECH 转发。
pub fn should_mitm_host(host: &str, policy: &EchDnsPolicyConfig) -> bool {
    let trimmed = host.trim().trim_end_matches('.');
    if trimmed.is_empty() || is_cf_challenge_host(trimmed) {
        return false;
    }
    is_cf_covered_host(trimmed, policy)
}

/// SSRF 防护：拦截环回及未指定地址字面量与 `localhost` 域名。
pub fn is_loopback_target_host(host: &str) -> bool {
    let cleaned = host
        .trim()
        .trim_start_matches('[')
        .trim_end_matches(']')
        .trim_end_matches('.');
    if cleaned.eq_ignore_ascii_case("localhost")
        || cleaned.to_ascii_lowercase().ends_with(".localhost")
    {
        return true;
    }
    cleaned
        .parse::<IpAddr>()
        .is_ok_and(|ip| ip.is_loopback() || ip.is_unspecified())
}

fn parse_authority_host_port(raw: &str, default_port: u16) -> Option<(String, u16)> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Some(rest) = trimmed.strip_prefix('[') {
        let end = rest.find(']')?;
        let host = rest[..end].trim().to_ascii_lowercase();
        let after = rest[end + 1..].trim();
        if host.is_empty() {
            return None;
        }
        if after.is_empty() {
            return Some((host, default_port));
        }
        let port = after.strip_prefix(':')?.parse::<u16>().ok()?;
        return (port > 0).then_some((host, port));
    }
    if let Some((h, p)) = trimmed.rsplit_once(':')
        && !h.contains(':')
        && let Ok(port) = p.parse::<u16>()
        && port > 0
        && !h.is_empty()
    {
        return Some((h.trim().to_ascii_lowercase(), port));
    }
    if !trimmed.contains(':') {
        return Some((trimmed.to_ascii_lowercase(), default_port));
    }
    None
}

enum PooledConn {
    H2 {
        sender: client_h2::SendRequest<ProxyBody>,
        gen_epoch: u64,
    },
    H1 {
        sender: client_h1::SendRequest<ProxyBody>,
        gen_epoch: u64,
    },
}

type UpstreamConnSlot = Arc<AsyncMutex<Option<PooledConn>>>;

struct UpstreamPool {
    connector: Arc<DohTlsConnector>,
    slots: RwLock<HashMap<(String, u16), UpstreamConnSlot>>,
}

impl UpstreamPool {
    fn new(connector: Arc<DohTlsConnector>) -> Arc<Self> {
        Arc::new(Self {
            connector,
            slots: RwLock::new(HashMap::new()),
        })
    }

    fn slot_for(&self, host: &str, port: u16) -> UpstreamConnSlot {
        let key = (host.to_string(), port);
        {
            let guard = self.slots.read();
            if let Some(slot) = guard.get(&key) {
                return Arc::clone(slot);
            }
        }
        let mut guard = self.slots.write();
        Arc::clone(
            guard
                .entry(key)
                .or_insert_with(|| Arc::new(AsyncMutex::new(None))),
        )
    }

    fn clear_all(&self) {
        self.slots.write().clear();
    }

    async fn forward_request(
        &self,
        host: &str,
        port: u16,
        req: Request<Incoming>,
    ) -> std::result::Result<Response<ProxyBody>, String> {
        let can_retry_safe = matches!(
            *req.method(),
            Method::GET | Method::HEAD | Method::OPTIONS
        );
        let (parts, body) = req.into_parts();
        let method = parts.method;
        let uri = parts.uri;
        let headers = parts.headers;

        // 仅当客户端无请求体（GET/HEAD/OPTIONS 等幂等请求）且池连接意外闭合时尝试新建连接重放一次
        let boxed_body = body.map_err(|e| e).boxed();
        let slot = self.slot_for(host, port);

        enum ActiveSender {
            H2(client_h2::SendRequest<ProxyBody>),
            H1(client_h1::SendRequest<ProxyBody>),
        }

        let current_gen = self.connector.selector().generation();
        let mut conn_guard = slot.lock().await;
        let cached_sender = match conn_guard.take() {
            Some(PooledConn::H2 {
                mut sender,
                gen_epoch,
            }) if gen_epoch == current_gen => {
                if sender.ready().await.is_ok() {
                    // H2 允许多个请求同时共用同一条多路复用连接
                    *conn_guard = Some(PooledConn::H2 {
                        sender: sender.clone(),
                        gen_epoch,
                    });
                    Some(ActiveSender::H2(sender))
                } else {
                    None
                }
            }
            Some(PooledConn::H1 {
                mut sender,
                gen_epoch,
            }) if gen_epoch == current_gen => {
                if sender.ready().await.is_ok() {
                    Some(ActiveSender::H1(sender))
                } else {
                    None
                }
            }
            _ => None,
        };
        let mut sender = match cached_sender {
            Some(s) => s,
            None => {
                let tls = self
                    .connector
                    .connect_tls(host, port, true)
                    .await
                    .map_err(|e| e.to_string())?;
                if tls.is_h2() {
                    let (mut h2_sender, h2_conn) = client_h2::Builder::new(TokioExecutor::new())
                        .handshake(TokioIo::new(tls))
                        .await
                        .map_err(|e| format!("HTTP/2 上游握手失败: {e}"))?;
                    tokio::spawn(async move {
                        if let Err(err) = h2_conn.await {
                            debug!("上游 HTTP/2 连接结束: {err}");
                        }
                    });
                    h2_sender
                        .ready()
                        .await
                        .map_err(|e| format!("HTTP/2 发送器未就绪: {e}"))?;
                    *conn_guard = Some(PooledConn::H2 {
                        sender: h2_sender.clone(),
                        gen_epoch: current_gen,
                    });
                    ActiveSender::H2(h2_sender)
                } else {
                    let (mut h1_sender, h1_conn) = client_h1::Builder::new()
                        .handshake(TokioIo::new(tls))
                        .await
                        .map_err(|e| format!("HTTP/1.1 上游握手失败: {e}"))?;
                    tokio::spawn(async move {
                        if let Err(err) = h1_conn.await {
                            debug!("上游 HTTP/1.1 连接结束: {err}");
                        }
                    });
                    h1_sender
                        .ready()
                        .await
                        .map_err(|e| format!("HTTP/1.1 发送器未就绪: {e}"))?;
                    ActiveSender::H1(h1_sender)
                }
            }
        };

        let is_h2_target = matches!(sender, ActiveSender::H2(_));
        let out_req = build_upstream_request(method.clone(), &uri, &headers, boxed_body, host, port, is_h2_target)?;

        // H2 发送器可立即离开槽锁并发飞行；H1 持有直到拿回响应以便安全放回或丢弃
        let result = match &mut sender {
            ActiveSender::H2(h2_sender) => {
                drop(conn_guard);
                h2_sender.send_request(out_req).await
            }
            ActiveSender::H1(h1_sender) => {
                let res = h1_sender.send_request(out_req).await;
                if res.is_ok() {
                    *conn_guard = Some(PooledConn::H1 {
                        sender: match sender {
                            ActiveSender::H1(s) => s,
                            ActiveSender::H2(_) => unreachable!(),
                        },
                        gen_epoch: current_gen,
                    });
                }
                drop(conn_guard);
                res
            }
        };

        match result {
            Ok(resp) => Ok(resp.map(|b| b.boxed())),
            Err(err) => {
                // 清空失效缓存池槽，避免下个请求复用到半开连接
                *slot.lock().await = None;
                if can_retry_safe && err.is_closed() {
                    let tls = self
                        .connector
                        .connect_tls(host, port, true)
                        .await
                        .map_err(|e| e.to_string())?;
                    let is_h2 = tls.is_h2();
                    let retry_req = build_upstream_request(
                        method,
                        &uri,
                        &headers,
                        empty_body(),
                        host,
                        port,
                        is_h2,
                    )?;
                    if is_h2 {
                        let (mut h2_sender, h2_conn) = client_h2::Builder::new(TokioExecutor::new())
                            .handshake(TokioIo::new(tls))
                            .await
                            .map_err(|e| format!("重试 HTTP/2 上游握手失败: {e}"))?;
                        tokio::spawn(async move {
                            let _ = h2_conn.await;
                        });
                        h2_sender
                            .ready()
                            .await
                            .map_err(|e| format!("重试 HTTP/2 未就绪: {e}"))?;
                        let resp = h2_sender
                            .send_request(retry_req)
                            .await
                            .map_err(|e| format!("重试发送失败: {e}"))?;
                        return Ok(resp.map(|b| b.boxed()));
                    } else {
                        let (mut h1_sender, h1_conn) = client_h1::Builder::new()
                            .handshake(TokioIo::new(tls))
                            .await
                            .map_err(|e| format!("重试 HTTP/1.1 上游握手失败: {e}"))?;
                        tokio::spawn(async move {
                            let _ = h1_conn.await;
                        });
                        h1_sender
                            .ready()
                            .await
                            .map_err(|e| format!("重试 HTTP/1.1 未就绪: {e}"))?;
                        let resp = h1_sender
                            .send_request(retry_req)
                            .await
                            .map_err(|e| format!("重试发送失败: {e}"))?;
                        return Ok(resp.map(|b| b.boxed()));
                    }
                }
                Err(format!("转发上游失败: {err}"))
            }
        }
    }
}

fn build_upstream_request(
    method: Method,
    orig_uri: &Uri,
    orig_headers: &HeaderMap,
    body: ProxyBody,
    host: &str,
    port: u16,
    for_h2: bool,
) -> std::result::Result<Request<ProxyBody>, String> {
    let path_and_query = orig_uri
        .path_and_query()
        .map(|pq| pq.as_str())
        .unwrap_or("/");
    let authority = if port == 443 {
        host.to_string()
    } else {
        format!("{host}:{port}")
    };
    let target_uri: Uri = if for_h2 {
        format!("https://{authority}{path_and_query}")
            .parse()
            .map_err(|e| format!("构造目标 URI 失败: {e}"))?
    } else {
        path_and_query
            .parse()
            .map_err(|e| format!("构造相对 URI 失败: {e}"))?
    };

    let mut req = Request::builder()
        .method(method)
        .uri(target_uri)
        .version(if for_h2 {
            Version::HTTP_2
        } else {
            Version::HTTP_11
        })
        .body(body)
        .map_err(|e| format!("构造请求失败: {e}"))?;

    let dst_headers = req.headers_mut();
    for (name, val) in orig_headers.iter() {
        if is_hop_by_hop_header(name) {
            continue;
        }
        if for_h2 && name == HOST {
            continue;
        }
        dst_headers.append(name.clone(), val.clone());
    }
    if !for_h2 && !dst_headers.contains_key(HOST) && let Ok(hv) = HeaderValue::from_str(&authority) {
        dst_headers.insert(HOST, hv);
    }
    Ok(req)
}

fn is_hop_by_hop_header(name: &HeaderName) -> bool {
    let lower = name.as_str();
    name == CONNECTION
        || name == TE
        || name == TRAILER
        || name == TRANSFER_ENCODING
        || name == UPGRADE
        || lower.eq_ignore_ascii_case("proxy-connection")
        || lower.eq_ignore_ascii_case("keep-alive")
        || lower.eq_ignore_ascii_case("proxy-authenticate")
        || lower.eq_ignore_ascii_case("proxy-authorization")
}

fn is_upgrade_request(req: &Request<Incoming>) -> bool {
    req.version() <= Version::HTTP_11
        && req.headers().contains_key(UPGRADE)
        && req
            .headers()
            .get_all(CONNECTION)
            .iter()
            .filter_map(|v| v.to_str().ok())
            .flat_map(|v| v.split(','))
            .any(|token| token.trim().eq_ignore_ascii_case("upgrade"))
}

async fn forward_upgrade_request(
    mut req: Request<Incoming>,
    connector: Arc<DohTlsConnector>,
    host: String,
    port: u16,
) -> std::result::Result<Response<ProxyBody>, Infallible> {
    let client_upgrade = hyper::upgrade::on(&mut req);
    let tls = match connector.connect_tls(&host, port, false).await {
        Ok(s) => s,
        Err(err) => {
            return Ok(error_response(
                StatusCode::BAD_GATEWAY,
                format!("Upgrade 上游建连失败: {err}"),
            ));
        }
    };
    let (mut sender, conn) = match client_h1::Builder::new().handshake(TokioIo::new(tls)).await {
        Ok(pair) => pair,
        Err(err) => {
            return Ok(error_response(
                StatusCode::BAD_GATEWAY,
                format!("Upgrade 上游握手失败: {err}"),
            ));
        }
    };
    tokio::spawn(async move {
        if let Err(err) = conn.with_upgrades().await {
            debug!("Upgrade 上游连接结束: {err}");
        }
    });

    let uri = req.uri().clone();
    let method = req.method().clone();
    let headers = req.headers().clone();
    let mut out_req = Request::builder()
        .method(method)
        .uri(
            uri.path_and_query()
                .map(|pq| pq.as_str())
                .unwrap_or("/"),
        )
        .version(Version::HTTP_11)
        .body(empty_body())
        .unwrap();
    for (k, v) in &headers {
        if !k.as_str().eq_ignore_ascii_case("proxy-connection") {
            out_req.headers_mut().append(k.clone(), v.clone());
        }
    }

    let mut resp = match sender.send_request(out_req).await {
        Ok(r) => r,
        Err(err) => {
            return Ok(error_response(
                StatusCode::BAD_GATEWAY,
                format!("Upgrade 请求失败: {err}"),
            ));
        }
    };

    if resp.status() == StatusCode::SWITCHING_PROTOCOLS {
        let server_upgrade = hyper::upgrade::on(&mut resp);
        tokio::spawn(async move {
            if let (Ok(c_io), Ok(s_io)) = tokio::join!(client_upgrade, server_upgrade) {
                let mut c = TokioIo::new(c_io);
                let mut s = TokioIo::new(s_io);
                let _ = tokio::io::copy_bidirectional(&mut c, &mut s).await;
            }
        });
    }

    Ok(resp.map(|b| b.boxed()))
}

/// 进程内共享的本地 HTTP CONNECT 代理网关句柄。
pub struct DohProxyServer {
    local_addr: SocketAddr,
    pool: Arc<UpstreamPool>,
    shutdown_tx: watch::Sender<bool>,
    accept_task: JoinHandle<()>,
}

impl DohProxyServer {
    /// 在回环网卡随机端口上同步绑定并立即启动本地网关。
    pub fn bind_and_start(
        connector: Arc<DohTlsConnector>,
        cert_manager: Arc<CertManager>,
    ) -> Result<Self> {
        let std_listener = std::net::TcpListener::bind("127.0.0.1:0")
            .map_err(|e| DohGatewayError::Proxy(format!("绑定本地代理监听端口失败: {e}")))?;
        std_listener
            .set_nonblocking(true)
            .map_err(|e| DohGatewayError::Proxy(format!("设置本地代理非阻塞监听失败: {e}")))?;
        let local_addr = std_listener
            .local_addr()
            .map_err(|e| DohGatewayError::Proxy(format!("读取本地代理监听端口失败: {e}")))?;
        let listener = TcpListener::from_std(std_listener)
            .map_err(|e| DohGatewayError::Proxy(format!("转换 Tokio 监听句柄失败: {e}")))?;

        let pool = UpstreamPool::new(Arc::clone(&connector));
        let (shutdown_tx, mut shutdown_rx) = watch::channel(false);

        let pool_ref = Arc::clone(&pool);
        let accept_task = tokio::spawn(async move {
            loop {
                tokio::select! {
                    biased;
                    _ = shutdown_rx.changed() => {
                        if *shutdown_rx.borrow() {
                            break;
                        }
                    }
                    accepted = listener.accept() => {
                        let Ok((stream, _)) = accepted else {
                            break;
                        };
                        let _ = stream.set_nodelay(true);
                        let conn_connector = Arc::clone(&connector);
                        let conn_pool = Arc::clone(&pool_ref);
                        let conn_certs = Arc::clone(&cert_manager);
                        tokio::spawn(async move {
                            if let Err(err) = handle_proxy_tcp(
                                stream,
                                conn_connector,
                                conn_pool,
                                conn_certs,
                            )
                            .await
                            {
                                debug!("代理客户端会话结束: {err}");
                            }
                        });
                    }
                }
            }
        });

        info!(port = local_addr.port(), "本地 DoH/ECH 代理网关已启动监听");
        Ok(Self {
            local_addr,
            pool,
            shutdown_tx,
            accept_task,
        })
    }

    pub fn local_addr(&self) -> SocketAddr {
        self.local_addr
    }

    pub fn proxy_url(&self) -> String {
        format!("http://127.0.0.1:{}", self.local_addr.port())
    }

    /// 优选赢家、ECH 配置或 DoH 策略变更后清理已建池连接，使后续请求立刻使用最新链路。
    pub fn invalidate_connections(&self) {
        self.pool.clear_all();
    }

    /// 优雅停止代理监听与连接池。
    pub fn shutdown(&self) {
        let _ = self.shutdown_tx.send(true);
        self.pool.clear_all();
        self.accept_task.abort();
    }
}

impl Drop for DohProxyServer {
    fn drop(&mut self) {
        self.shutdown();
    }
}

async fn handle_proxy_tcp(
    stream: TcpStream,
    connector: Arc<DohTlsConnector>,
    pool: Arc<UpstreamPool>,
    cert_manager: Arc<CertManager>,
) -> std::result::Result<(), hyper::Error> {
    let io = TokioIo::new(stream);
    let svc = service_fn(move |req: Request<Incoming>| {
        let connector = Arc::clone(&connector);
        let pool = Arc::clone(&pool);
        let cert_manager = Arc::clone(&cert_manager);
        async move { handle_proxy_http_request(req, connector, pool, cert_manager).await }
    });

    server_h1::Builder::new()
        .keep_alive(true)
        .serve_connection(io, svc)
        .with_upgrades()
        .await
}

async fn handle_proxy_http_request(
    mut req: Request<Incoming>,
    connector: Arc<DohTlsConnector>,
    pool: Arc<UpstreamPool>,
    cert_manager: Arc<CertManager>,
) -> std::result::Result<Response<ProxyBody>, Infallible> {
    if req.method() != Method::CONNECT {
        return Ok(error_response(
            StatusCode::METHOD_NOT_ALLOWED,
            "仅支持 HTTPS CONNECT 代理请求",
        ));
    }

    let raw_auth = req
        .uri()
        .authority()
        .map(|a| a.as_str())
        .or_else(|| {
            req.headers()
                .get(HOST)
                .and_then(|v| v.to_str().ok())
        })
        .unwrap_or_default()
        .to_string();

    let Some((host, port)) = parse_authority_host_port(&raw_auth, 443) else {
        return Ok(error_response(
            StatusCode::BAD_REQUEST,
            "无效的 CONNECT 目标地址",
        ));
    };

    if is_loopback_target_host(&host) {
        warn!(host, port, "拦截针对本地回环地址的 CONNECT 请求");
        return Ok(error_response(
            StatusCode::FORBIDDEN,
            "禁止通过本地 DoH 网关代理回环或本机地址",
        ));
    }

    let policy = connector.dns().ech_policy();
    let use_mitm = should_mitm_host(&host, &policy);
    let on_upgrade = hyper::upgrade::on(&mut req);

    if use_mitm {
        debug!(host, port, "CONNECT 进入本地 ECH MITM 多路复用通道");
        tokio::spawn(async move {
            let Ok(upgraded) = on_upgrade.await else {
                return;
            };
            let server_cfg = match cert_manager.get_server_config(&host) {
                Ok(cfg) => cfg,
                Err(err) => {
                    warn!(host, err = %err, "签发本地 MITM 证书失败");
                    return;
                }
            };
            let acceptor = TlsAcceptor::from(server_cfg);
            let client_tls = match acceptor.accept(TokioIo::new(upgraded)).await {
                Ok(tls) => tls,
                Err(err) => {
                    debug!(host, err = %err, "客户端接入本地 MITM TLS 握手未完成");
                    return;
                }
            };
            let mitm_svc = service_fn(move |inner_req: Request<Incoming>| {
                let pool = Arc::clone(&pool);
                let connector = Arc::clone(&connector);
                let h = host.clone();
                async move {
                    if is_upgrade_request(&inner_req) {
                        return forward_upgrade_request(inner_req, connector, h, port).await;
                    }
                    match pool.forward_request(&h, port, inner_req).await {
                        Ok(resp) => Ok(resp),
                        Err(msg) => Ok(error_response(StatusCode::BAD_GATEWAY, msg)),
                    }
                }
            });
            if let Err(err) = server_auto::Builder::new(TokioExecutor::new())
                .serve_connection_with_upgrades(TokioIo::new(client_tls), mitm_svc)
                .await
            {
                debug!("MITM 内部连接结束: {err}");
            }
        });
        return Ok(Response::new(empty_body()));
    }

    // 非 MITM 目标（包括 challenges.cloudflare.com 与第三方外链）：先建立纯粹 TCP 连接再回 200，保证真端到端 TLS
    let upstream_tcp = match connector.connect_tcp(&host, port).await {
        Ok(stream) => stream,
        Err(err) => {
            return Ok(error_response(
                StatusCode::BAD_GATEWAY,
                format!("连接目标 {host}:{port} 失败: {err}"),
            ));
        }
    };

    debug!(host, port, "CONNECT 进入 DoH 纯透明 TCP 隧道");
    tokio::spawn(async move {
        let Ok(upgraded) = on_upgrade.await else {
            return;
        };
        let mut client_io = TokioIo::new(upgraded);
        let mut server_io = upstream_tcp;
        let _ = tokio::io::copy_bidirectional(&mut client_io, &mut server_io).await;
    });

    Ok(Response::new(empty_body()))
}

#[cfg(test)]
mod tests {
    use std::net::Ipv4Addr;

    use linuxdo_core::settings::{DohServerConfig, IpFamilyPreference};
    use rcgen::{CertificateParams, KeyPair, SanType};
    use rustls::{
        RootCertStore, ServerConfig,
        pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer},
    };
    use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
    use wreq::tls::trust::CertStore;

    use super::*;
    use crate::{
        cert::{aws_lc_provider, load_or_generate_device_ca},
        dns::DohResolver,
        select::Selector,
    };

    #[test]
    fn host_policies_and_loopback_guards_match_accurately() {
        let policy = EchDnsPolicyConfig {
            enabled: true,
            custom_domains: vec!["custom-cf.example".to_string()],
        };
        assert!(should_mitm_host("linux.do", &policy));
        assert!(should_mitm_host("cdn3.ldstatic.com", &policy));
        assert!(should_mitm_host("idcflare.com", &policy));
        assert!(should_mitm_host("sub.custom-cf.example", &policy));
        assert!(!should_mitm_host("challenges.cloudflare.com", &policy));
        assert!(!should_mitm_host("github.com", &policy));

        assert!(is_loopback_target_host("localhost"));
        assert!(is_loopback_target_host("api.localhost"));
        assert!(is_loopback_target_host("127.0.0.1"));
        assert!(is_loopback_target_host("127.10.20.30"));
        assert!(is_loopback_target_host("[::1]"));
        assert!(is_loopback_target_host("0.0.0.0"));
        assert!(!is_loopback_target_host("linux.do"));
        assert!(!is_loopback_target_host("104.21.1.2"));
    }

    #[tokio::test]
    async fn proxy_blocks_ssrf_and_routes_mitm_vs_tunnel_cleanly() {
        // 1. 生成模拟真实上游服务端（同一台本地 HTTPS 服务器同时绑定 SAN linux.do 与 github.com）
        let upstream_kp = KeyPair::generate().unwrap();
        let mut upstream_params =
            CertificateParams::new(vec!["linux.do".to_string(), "challenges.cloudflare.com".to_string()])
                .unwrap();
        upstream_params.subject_alt_names = vec![
            SanType::DnsName("linux.do".to_string().try_into().unwrap()),
            SanType::DnsName("challenges.cloudflare.com".to_string().try_into().unwrap()),
        ];
        let upstream_cert = upstream_params.self_signed(&upstream_kp).unwrap();
        let upstream_cert_pem = upstream_cert.pem();

        let mut upstream_srv_cfg = ServerConfig::builder_with_provider(aws_lc_provider())
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_no_client_auth()
            .with_single_cert(
                vec![CertificateDer::from(upstream_cert.der().to_vec())],
                PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(upstream_kp.serialize_der())),
            )
            .unwrap();
        upstream_srv_cfg.alpn_protocols = vec![b"h2".to_vec(), b"http/1.1".to_vec()];
        let upstream_acceptor = TlsAcceptor::from(Arc::new(upstream_srv_cfg));

        let upstream_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let upstream_port = upstream_listener.local_addr().unwrap().port();

        let upstream_task = tokio::spawn(async move {
            loop {
                let Ok((tcp, _)) = upstream_listener.accept().await else {
                    break;
                };
                let acc = upstream_acceptor.clone();
                tokio::spawn(async move {
                    let Ok(tls) = acc.accept(tcp).await else {
                        return;
                    };
                    let svc = service_fn(|req: Request<Incoming>| async move {
                        let host_hdr = req
                            .headers()
                            .get(HOST)
                            .and_then(|v| v.to_str().ok())
                            .or_else(|| req.uri().host())
                            .unwrap_or("unknown")
                            .to_string();
                        let path = req.uri().path().to_string();
                        let payload = format!("ok:{host_hdr}:{path}");
                        Ok::<_, Infallible>(Response::new(text_body(payload)))
                    });
                    let _ = server_auto::Builder::new(TokioExecutor::new())
                        .serve_connection(TokioIo::new(tls), svc)
                        .await;
                });
            }
        });

        // 2. 配置只走测试本地回环且使用本地上游信任根的网关
        let device_ca = load_or_generate_device_ca(None, None).unwrap();
        let cert_mgr = Arc::new(CertManager::from_device_ca(&device_ca, true).unwrap());

        let mut upstream_roots = RootCertStore::empty();
        upstream_roots
            .add(CertificateDer::from(upstream_cert.der().to_vec()))
            .unwrap();

        let doh_srv = DohServerConfig {
            name: "LocalTest".to_string(),
            url: "https://doh.pub/dns-query".to_string(),
            bootstrap_ips: vec![],
        };
        let dns = Arc::new(
            DohResolver::new(
                &doh_srv,
                None,
                IpFamilyPreference::PreferV4,
                EchDnsPolicyConfig::default(),
            )
            .unwrap(),
        );
        // 预先写入缓存，让测试环境完全离线把域名指向上面创建的本地模拟服务器
        let selector = Selector::new(
            Arc::clone(&dns),
            false,
            vec!["127.0.0.1".to_string()],
            IpFamilyPreference::PreferV4,
            EchDnsPolicyConfig::default(),
            None,
            None,
        );
        dns.insert_test_ip("challenges.cloudflare.com", IpAddr::V4(Ipv4Addr::LOCALHOST));

        let connector = DohTlsConnector::new_for_test(
            Arc::clone(&dns),
            Arc::clone(&selector),
            false,
            Arc::new(upstream_roots),
            true,
        );
        let server = DohProxyServer::bind_and_start(connector, cert_mgr).unwrap();
        let proxy_url = server.proxy_url();
        let proxy_addr = server.local_addr();

        // 3. 验证 SSRF 拦截（直连发 CONNECT 127.0.0.1:443 和 CONNECT localhost:443）
        for ssrf_target in ["127.0.0.1:443", "localhost:443", "[::1]:443"] {
            let mut tcp = TcpStream::connect(proxy_addr).await.unwrap();
            let req = format!("CONNECT {ssrf_target} HTTP/1.1\r\nHost: {ssrf_target}\r\n\r\n");
            tcp.write_all(req.as_bytes()).await.unwrap();
            let mut buf = [0u8; 256];
            let n = tcp.read(&mut buf).await.unwrap();
            let resp_head = String::from_utf8_lossy(&buf[..n]);
            assert!(
                resp_head.contains("403"),
                "SSRF 目标 {ssrf_target} 必须返回 403，实际={resp_head}"
            );
        }

        // 4. 验证 MITM 覆盖域（linux.do）：客户端仅信任设备 CA 即可成功穿透代理并与真实上游完成 h2/TLS 交互
        let device_ca_store = CertStore::from_pem_certs([device_ca.cert_pem.as_bytes()]).unwrap();
        let mitm_client = wreq::Client::builder()
            .proxy(wreq::Proxy::all(&proxy_url).unwrap())
            .tls_cert_store(device_ca_store)
            .build()
            .unwrap();
        let mitm_resp = mitm_client
            .get(format!("https://linux.do:{upstream_port}/api/test"))
            .send()
            .await
            .expect("通过本地 MITM 代理请求 linux.do 应成功");
        assert_eq!(mitm_resp.status().as_u16(), 200);
        let mitm_text = mitm_resp.text().await.unwrap();
        assert!(mitm_text.contains("/api/test"), "body={mitm_text}");

        // 5. 验证透明隧道域（challenges.cloudflare.com）与 MITM 隔离：
        // 仅信任真实服务端证书（不信任设备 CA）的客户端请求 linux.do 应因设备 CA MITM 而被拒；
        // 请求 challenges.cloudflare.com 走纯透明 TCP 隧道透传端到端 TLS，必须成功返回 200。
        let untrusted_client = wreq::Client::builder()
            .proxy(wreq::Proxy::all(&proxy_url).unwrap())
            .tls_cert_store(CertStore::from_pem_certs([upstream_cert_pem.as_bytes()]).unwrap())
            .build()
            .unwrap();
        assert!(
            untrusted_client
                .get(format!("https://linux.do:{upstream_port}/verify-ca"))
                .send()
                .await
                .is_err(),
            "未信任本地设备 CA 时应拒绝接收设备 CA 签发的 MITM 叶子证书"
        );
        let tunnel_resp = untrusted_client
            .get(format!(
                "https://challenges.cloudflare.com:{upstream_port}/turnstile"
            ))
            .send()
            .await
            .expect("challenges.cloudflare.com 必须走透明隧道保持端到端真 TLS");
        assert_eq!(tunnel_resp.status().as_u16(), 200);
        let tunnel_text = tunnel_resp.text().await.unwrap();
        assert!(tunnel_text.contains("/turnstile"), "body={tunnel_text}");

        server.shutdown();
        upstream_task.abort();
    }
}
