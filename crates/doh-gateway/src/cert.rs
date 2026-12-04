//! 每设备随机生成的本地 CA 证书管理、动态域名叶子证书签发及 Chromium SPKI 指纹提取。

use std::{
    collections::HashMap,
    fs,
    net::IpAddr,
    path::Path,
    str::FromStr as _,
    sync::Arc,
};

use aws_lc_rs::digest::{SHA256, digest};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use chrono::{Datelike, Duration as ChronoDuration, Utc};
use linuxdo_core::{shell::atomic_write_file_same_dir, storage_lease::WritePermit};
use parking_lot::RwLock;
use rcgen::{
    BasicConstraints, Certificate, CertificateParams, DistinguishedName, DnType,
    ExtendedKeyUsagePurpose, IsCa, KeyPair, KeyUsagePurpose, SanType, date_time_ymd,
};
use rustls::{
    ServerConfig,
    crypto::CryptoProvider,
    pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer},
};
use tracing::{debug, info};

use crate::error::{DohGatewayError, Result};

const CA_CERT_FILENAME: &str = "ca.crt";
const CA_KEY_FILENAME: &str = "ca.key";

/// 供 `rustls` 全模块共享的 `aws-lc-rs` 密码学提供者（支持 ECH HPKE）。
pub fn aws_lc_provider() -> Arc<CryptoProvider> {
    Arc::new(rustls::crypto::aws_lc_rs::default_provider())
}

/// 设备级本地 MITM 根 CA 及对应 Chromium SPKI 白名单摘要。
#[derive(Clone)]
pub struct DeviceCa {
    pub cert_pem: String,
    pub key_pem: String,
    pub spki_sha256_base64: String,
}

impl std::fmt::Debug for DeviceCa {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DeviceCa")
            .field("spki_sha256_base64", &self.spki_sha256_base64)
            .field("cert_pem_len", &self.cert_pem.len())
            .field("key_pem", &"<redacted>")
            .finish()
    }
}

/// 提取 X.509 PEM 证书中 `SubjectPublicKeyInfo` 完整 DER 字段的 SHA-256 Base64 摘要
/// （与 Chromium / WebView2 `--ignore-certificate-errors-spki-list` 格式一致）。
pub fn compute_spki_sha256_base64(cert_pem: &str) -> Result<String> {
    let body: String = cert_pem
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty() && !line.starts_with("-----"))
        .collect();
    if body.is_empty() {
        return Err(DohGatewayError::Certificate("证书 PEM 内容为空".to_string()));
    }
    let der = STANDARD
        .decode(body.as_bytes())
        .map_err(|e| DohGatewayError::Certificate(format!("证书 PEM Base64 解码失败: {e}")))?;
    let spki = extract_subject_public_key_info_der(&der).ok_or_else(|| {
        DohGatewayError::Certificate("无法从 X.509 证书中提取 SubjectPublicKeyInfo".to_string())
    })?;
    let hash = digest(&SHA256, spki);
    Ok(STANDARD.encode(hash.as_ref()))
}

struct DerTlv {
    tag: u8,
    content_start: usize,
    end: usize,
}

fn read_der_tlv(der: &[u8], offset: usize) -> Option<DerTlv> {
    if offset.checked_add(2)? > der.len() {
        return None;
    }
    let tag = der[offset];
    let len_byte = der[offset + 1];
    let mut pos = offset + 2;
    let length = if len_byte < 0x80 {
        usize::from(len_byte)
    } else {
        let count = usize::from(len_byte & 0x7F);
        if count == 0 || count > 4 || pos.checked_add(count)? > der.len() {
            return None;
        }
        let mut acc = 0usize;
        for &b in &der[pos..pos + count] {
            acc = (acc << 8) | usize::from(b);
        }
        pos += count;
        acc
    };
    let end = pos.checked_add(length)?;
    if end > der.len() {
        return None;
    }
    Some(DerTlv {
        tag,
        content_start: pos,
        end,
    })
}

fn extract_subject_public_key_info_der(der: &[u8]) -> Option<&[u8]> {
    let cert = read_der_tlv(der, 0)?;
    if cert.tag != 0x30 {
        return None;
    }
    let tbs = read_der_tlv(der, cert.content_start)?;
    if tbs.tag != 0x30 {
        return None;
    }
    let mut offset = tbs.content_start;
    let first = read_der_tlv(der, offset)?;
    // 跳过可选 [0] version
    if first.tag == 0xA0 {
        offset = first.end;
    }
    // 依次跳过 serialNumber, signature, issuer, validity, subject
    for _ in 0..5 {
        let field = read_der_tlv(der, offset)?;
        offset = field.end;
    }
    let spki = read_der_tlv(der, offset)?;
    if spki.tag != 0x30 {
        return None;
    }
    der.get(offset..spki.end)
}

fn generate_device_ca() -> Result<DeviceCa> {
    let key_pair = KeyPair::generate()
        .map_err(|e| DohGatewayError::Certificate(format!("生成设备 CA 密钥对失败: {e}")))?;
    let mut params = CertificateParams::default();
    let now = Utc::now().date_naive();
    let start = now - ChronoDuration::days(1);
    let end = now + ChronoDuration::days(3650);
    params.not_before = date_time_ymd(start.year(), start.month() as u8, start.day() as u8);
    params.not_after = date_time_ymd(end.year(), end.month() as u8, end.day() as u8);

    let mut dn = DistinguishedName::new();
    dn.push(DnType::CommonName, "LinuxDo Desktop Local CA");
    dn.push(DnType::OrganizationName, "LinuxDo Desktop Local Network");
    params.distinguished_name = dn;
    params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
    params.key_usages = vec![KeyUsagePurpose::KeyCertSign, KeyUsagePurpose::CrlSign];

    let cert = params
        .self_signed(&key_pair)
        .map_err(|e| DohGatewayError::Certificate(format!("自签设备 CA 证书失败: {e}")))?;
    let cert_pem = cert.pem();
    let key_pem = key_pair.serialize_pem();
    let spki_sha256_base64 = compute_spki_sha256_base64(&cert_pem)?;

    Ok(DeviceCa {
        cert_pem,
        key_pem,
        spki_sha256_base64,
    })
}

fn validate_loaded_ca(cert_pem: &str, key_pem: &str) -> Result<DeviceCa> {
    let key_pair = KeyPair::from_pem(key_pem)
        .map_err(|e| DohGatewayError::Certificate(format!("解析本地 CA 私钥失败: {e}")))?;
    let _ca_cert = CertificateParams::from_ca_cert_pem(cert_pem)
        .map_err(|e| DohGatewayError::Certificate(format!("解析本地 CA 证书参数失败: {e}")))?
        .self_signed(&key_pair)
        .map_err(|e| DohGatewayError::Certificate(format!("校验本地 CA 密钥一致性失败: {e}")))?;
    let spki_sha256_base64 = compute_spki_sha256_base64(cert_pem)?;
    Ok(DeviceCa {
        cert_pem: cert_pem.to_string(),
        key_pem: key_pem.to_string(),
        spki_sha256_base64,
    })
}

/// 加载现有设备本地 CA；若尚不存在或损坏则重新生成（仅在持有效共享写许可时写入磁盘）。
pub fn load_or_generate_device_ca(
    ca_dir: Option<&Path>,
    write_permit: Option<&WritePermit<'_>>,
) -> Result<DeviceCa> {
    if let Some(dir) = ca_dir {
        let cert_path = dir.join(CA_CERT_FILENAME);
        let key_path = dir.join(CA_KEY_FILENAME);
        if cert_path.is_file()
            && key_path.is_file()
            && let (Ok(cert_pem), Ok(key_pem)) =
                (fs::read_to_string(&cert_path), fs::read_to_string(&key_path))
            && let Ok(valid) = validate_loaded_ca(&cert_pem, &key_pem)
        {
            debug!(dir = %dir.display(), "已复用本地设备 CA 证书");
            return Ok(valid);
        }
    }

    let generated = generate_device_ca()?;
    if let (Some(dir), Some(permit)) = (ca_dir, write_permit) {
        let cert_path = dir.join(CA_CERT_FILENAME);
        let key_path = dir.join(CA_KEY_FILENAME);
        if let Err(err) = permit.with_tx_lock(|| {
            atomic_write_file_same_dir(&cert_path, generated.cert_pem.as_bytes())?;
            atomic_write_file_same_dir(&key_path, generated.key_pem.as_bytes())?;
            Ok(())
        }) {
            tracing::warn!(err = %err, "持久化本地设备 CA 失败，本次将仅在内存中运行");
        } else {
            info!(dir = %dir.display(), "已生成并持久化全新设备本地 CA");
        }
    }
    Ok(generated)
}

/// 按主机名动态签发并缓存用于本地 CONNECT MITM 的 `rustls::ServerConfig`。
pub struct CertManager {
    ca_key_pair: KeyPair,
    ca_cert: Certificate,
    ca_cert_der: CertificateDer<'static>,
    leaf_key_pair: KeyPair,
    leaf_key_der: Vec<u8>,
    h2_enabled: bool,
    cert_cache: RwLock<HashMap<String, Arc<ServerConfig>>>,
    crypto_provider: Arc<CryptoProvider>,
}

impl CertManager {
    /// 基于指定 `DeviceCa` 初始化动态叶子证书签发器。
    pub fn from_device_ca(ca: &DeviceCa, h2_enabled: bool) -> Result<Self> {
        let ca_key_pair = KeyPair::from_pem(&ca.key_pem)
            .map_err(|e| DohGatewayError::Certificate(format!("解析设备 CA 私钥失败: {e}")))?;
        let ca_cert = CertificateParams::from_ca_cert_pem(&ca.cert_pem)
            .map_err(|e| DohGatewayError::Certificate(format!("解析设备 CA 证书失败: {e}")))?
            .self_signed(&ca_key_pair)
            .map_err(|e| DohGatewayError::Certificate(format!("重建设备 CA 对象失败: {e}")))?;
        let ca_cert_der = CertificateDer::from(ca_cert.der().to_vec());

        let leaf_key_pair = KeyPair::generate()
            .map_err(|e| DohGatewayError::Certificate(format!("生成复用叶子密钥失败: {e}")))?;
        let leaf_key_der = leaf_key_pair.serialize_der();

        Ok(Self {
            ca_key_pair,
            ca_cert,
            ca_cert_der,
            leaf_key_pair,
            leaf_key_der,
            h2_enabled,
            cert_cache: RwLock::new(HashMap::new()),
            crypto_provider: aws_lc_provider(),
        })
    }

    /// 获取或签发目标主机的 `rustls::ServerConfig`。
    pub fn get_server_config(&self, hostname: &str) -> Result<Arc<ServerConfig>> {
        let key = hostname.trim().trim_end_matches('.').to_ascii_lowercase();
        {
            let guard = self.cert_cache.read();
            if let Some(cfg) = guard.get(&key) {
                return Ok(Arc::clone(cfg));
            }
        }
        let mut guard = self.cert_cache.write();
        if let Some(cfg) = guard.get(&key) {
            return Ok(Arc::clone(cfg));
        }
        let built = Arc::new(self.issue_leaf_config(&key)?);
        guard.insert(key, Arc::clone(&built));
        Ok(built)
    }

    fn issue_leaf_config(&self, hostname: &str) -> Result<ServerConfig> {
        let mut params = CertificateParams::default();
        let now = Utc::now().date_naive();
        let start = now - ChronoDuration::days(1);
        let end = now + ChronoDuration::days(365);
        params.not_before = date_time_ymd(start.year(), start.month() as u8, start.day() as u8);
        params.not_after = date_time_ymd(end.year(), end.month() as u8, end.day() as u8);

        let mut dn = DistinguishedName::new();
        dn.push(DnType::CommonName, hostname);
        params.distinguished_name = dn;
        params.subject_alt_names = vec![match IpAddr::from_str(hostname) {
            Ok(ip) => SanType::IpAddress(ip),
            Err(_) => SanType::DnsName(hostname.to_string().try_into().map_err(|e| {
                DohGatewayError::Certificate(format!("无效主机名 {hostname}: {e}"))
            })?),
        }];
        params.is_ca = IsCa::NoCa;
        params.key_usages = vec![
            KeyUsagePurpose::DigitalSignature,
            KeyUsagePurpose::KeyEncipherment,
        ];
        params.extended_key_usages = vec![ExtendedKeyUsagePurpose::ServerAuth];

        let leaf_cert = params
            .signed_by(&self.leaf_key_pair, &self.ca_cert, &self.ca_key_pair)
            .map_err(|e| DohGatewayError::Certificate(format!("签发叶子证书失败: {e}")))?;

        let cert_der = CertificateDer::from(leaf_cert.der().to_vec());
        let key_der = PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(self.leaf_key_der.clone()));
        let mut server_config =
            ServerConfig::builder_with_provider(Arc::clone(&self.crypto_provider))
                .with_safe_default_protocol_versions()
                .map_err(DohGatewayError::Tls)?
                .with_no_client_auth()
                .with_single_cert(vec![cert_der, self.ca_cert_der.clone()], key_der)
                .map_err(|e| {
                    DohGatewayError::Certificate(format!("构建 MITM ServerConfig 失败: {e}"))
                })?;

        server_config.alpn_protocols = if self.h2_enabled {
            vec![b"h2".to_vec(), b"http/1.1".to_vec()]
        } else {
            vec![b"http/1.1".to_vec()]
        };

        Ok(server_config)
    }
}

#[cfg(test)]
mod tests {
    use linuxdo_core::storage_lease::WriterCapability;
    use std::time::Duration;

    use super::*;

    #[test]
    fn device_ca_persists_reuses_and_respects_readonly_degraded_mode() {
        let root = std::env::temp_dir().join(format!(
            "linuxdo_doh_cert_test_{}_{}",
            std::process::id(),
            Utc::now().timestamp_nanos_opt().unwrap_or_default()
        ));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        let ca_dir = root.join("doh_ca");

        // 只读降级模式（无 WritePermit）：只生成内存 CA，绝不落盘
        let mem_ca = load_or_generate_device_ca(Some(&ca_dir), None).unwrap();
        assert!(!ca_dir.exists());
        assert_eq!(mem_ca.spki_sha256_base64.len(), 44);
        assert!(mem_ca.spki_sha256_base64.ends_with('='));

        // 持 WritePermit 模式：生成并持久化，第二次加载复用完全相同的 SPKI
        let cap = WriterCapability::try_acquire(&root, Duration::from_secs(2))
            .unwrap()
            .expect("获取写者租约");
        let permit = cap.try_begin_write().unwrap();
        let first = load_or_generate_device_ca(Some(&ca_dir), Some(&permit)).unwrap();
        assert!(ca_dir.join("ca.crt").is_file());
        assert!(ca_dir.join("ca.key").is_file());
        let second = load_or_generate_device_ca(Some(&ca_dir), Some(&permit)).unwrap();
        assert_eq!(first.spki_sha256_base64, second.spki_sha256_base64);
        assert_eq!(first.cert_pem, second.cert_pem);

        let mgr = CertManager::from_device_ca(&first, true).unwrap();
        let leaf_domain = mgr.get_server_config("linux.do").unwrap();
        let leaf_cached = mgr.get_server_config("LINUX.DO.").unwrap();
        assert!(Arc::ptr_eq(&leaf_domain, &leaf_cached));
        assert!(mgr.get_server_config("127.0.0.1").is_ok());

        drop(permit);
        drop(cap);
        let _ = fs::remove_dir_all(&root);
    }
}
