//! 系统默认浏览器 OAuth（Discourse User API Key + `one_time_password`）协议与 RSA 引擎。
//!
//! 对齐 DiscourseHub / CFluxDo 流程：
//! 1. 生成临时 RSA-2048 密钥对与防重放 `nonce`、`client_id`；
//! 2. 拼接 `/user-api-key/new` 授权 URL，拉起系统默认浏览器复用现有登录态/第三方 OAuth；
//! 3. 接收 `discourse://auth_redirect?payload=...&oneTimePassword=...` 回调；
//! 4. 使用 RSA PKCS#1 私钥解密并严格核验 `nonce`，产出临时 `api_key` 与一次性 `otp`。

use anyhow::{Context as _, Result, anyhow, bail};
use aws_lc_rs::{
    encoding::{AsDer, PublicKeyX509Der},
    rsa::{KeySize, Pkcs1PrivateDecryptingKey, PrivateDecryptingKey},
};
use base64::{Engine as _, engine::general_purpose::STANDARD as BASE64_STANDARD};
use serde::Deserialize;
use url::Url;

/// Discourse User API Key 白名单默认回调地址。
pub const AUTH_REDIRECT_URI: &str = "discourse://auth_redirect";

/// 在论坛「已授权应用」页展示的客户端名称（兑换后默认用完即焚）。
pub const OAUTH_APPLICATION_NAME: &str = "Linux.do Desktop";

/// 仅申请一次性登录口令 scope（满足 Linux.do 收窄后的安全策略）。
pub const OAUTH_SCOPES: &str = "one_time_password";

/// 待完成的浏览器授权会话（持有临时 RSA 私钥与防重放 nonce）。
#[derive(Clone)]
pub struct BrowserOAuthSession {
    private_key: PrivateDecryptingKey,
    nonce: String,
    client_id: String,
    site_origin: String,
    authorize_url: String,
}

/// 授权回调解密并校验通过后的凭据载荷。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BrowserOAuthPayload {
    pub api_key: String,
    pub one_time_password: Option<String>,
}

#[derive(Debug, Deserialize)]
struct RawCallbackPayload {
    #[serde(default)]
    nonce: String,
    #[serde(default)]
    key: String,
}

impl BrowserOAuthSession {
    /// 初始化一轮新的浏览器 OAuth 授权会话（包含耗时 RSA-2048 生成，建议放后台线程执行）。
    pub fn begin(site_origin: &str) -> Result<Self> {
        let origin = site_origin.trim_end_matches('/').to_string();
        let private_key = PrivateDecryptingKey::generate(KeySize::Rsa2048)
            .map_err(|_| anyhow!("生成 2048 位 RSA 密钥对失败"))?;

        let public_key = private_key.public_key();
        let public_der = AsDer::<PublicKeyX509Der>::as_der(&public_key)
            .map_err(|_| anyhow!("导出 RSA 公钥 SPKI DER 失败"))?;
        let public_pem = encode_spki_pem(public_der.as_ref());

        let client_id = uuid::Uuid::new_v4().to_string();
        let nonce = uuid::Uuid::new_v4().to_string();

        let mut url =
            Url::parse(&format!("{origin}/user-api-key/new")).context("构造授权页 URL 失败")?;
        url.query_pairs_mut()
            .append_pair("application_name", OAUTH_APPLICATION_NAME)
            .append_pair("client_id", &client_id)
            .append_pair("scopes", OAUTH_SCOPES)
            .append_pair("public_key", &public_pem)
            .append_pair("nonce", &nonce)
            .append_pair("auth_redirect", AUTH_REDIRECT_URI);

        Ok(Self {
            private_key,
            nonce,
            client_id,
            site_origin: origin,
            authorize_url: url.to_string(),
        })
    }

    pub fn authorize_url(&self) -> &str {
        &self.authorize_url
    }

    pub fn site_origin(&self) -> &str {
        &self.site_origin
    }

    pub fn client_id(&self) -> &str {
        &self.client_id
    }

    /// 解析、解密并校验浏览器回调的 `discourse://auth_redirect?...` URL。
    pub fn parse_callback(&self, raw_uri: &str) -> Result<BrowserOAuthPayload> {
        let parsed = Url::parse(raw_uri.trim()).context("解析授权回调 URL 失败")?;
        if !parsed.scheme().eq_ignore_ascii_case("discourse")
            || !parsed
                .host_str()
                .is_some_and(|h| h.eq_ignore_ascii_case("auth_redirect"))
        {
            bail!("非法的授权回调地址（非 discourse://auth_redirect）");
        }

        let mut payload_param: Option<String> = None;
        let mut otp_param: Option<String> = None;
        for (k, v) in parsed.query_pairs() {
            if k == "payload" {
                payload_param = Some(v.into_owned());
            } else if k == "oneTimePassword" {
                otp_param = Some(v.into_owned());
            }
        }

        let encoded_payload = payload_param
            .filter(|s| !s.trim().is_empty())
            .ok_or_else(|| anyhow!("授权回调缺少加密 payload 参数"))?;

        let decrypted_json = decrypt_pkcs1_base64(&self.private_key, &encoded_payload)
            .context("解密授权回调 payload 失败")?;
        let raw_payload: RawCallbackPayload =
            serde_json::from_str(&decrypted_json).context("反序列化授权 payload JSON 失败")?;

        if raw_payload.nonce != self.nonce {
            bail!("授权回调 nonce 与当前会话不匹配，已拒绝可能过期的回调");
        }
        let api_key = raw_payload.key.trim().to_string();
        if api_key.is_empty() {
            bail!("授权回调 payload 中缺少有效的 API Key");
        }

        let one_time_password = match otp_param.filter(|s| !s.trim().is_empty()) {
            Some(encoded_otp) => {
                let decrypted_otp = decrypt_pkcs1_base64(&self.private_key, &encoded_otp)
                    .context("解密一次性登录口令（oneTimePassword）失败")?;
                let otp = decrypted_otp.trim().to_string();
                if otp.is_empty() || !otp.chars().all(|c| c.is_ascii_hexdigit()) {
                    bail!("解密得到的一次性登录口令格式非法");
                }
                Some(otp)
            }
            None => None,
        };

        Ok(BrowserOAuthPayload {
            api_key,
            one_time_password,
        })
    }
}

fn encode_spki_pem(der: &[u8]) -> String {
    let encoded = BASE64_STANDARD.encode(der);
    let mut pem = String::from("-----BEGIN PUBLIC KEY-----\n");
    for chunk in encoded.as_bytes().chunks(64) {
        if let Ok(line) = std::str::from_utf8(chunk) {
            pem.push_str(line);
            pem.push('\n');
        }
    }
    pem.push_str("-----END PUBLIC KEY-----");
    pem
}

fn decrypt_pkcs1_base64(private_key: &PrivateDecryptingKey, encoded: &str) -> Result<String> {
    // Ruby `Base64.encode64` 每 60 字符插入换行符，URL 编码传递可能夹杂空白
    let compact: String = encoded.chars().filter(|c| !c.is_whitespace()).collect();
    let ciphertext = BASE64_STANDARD
        .decode(&compact)
        .context("Base64 解码失败")?;

    let decryptor = Pkcs1PrivateDecryptingKey::new(private_key.clone())
        .map_err(|_| anyhow!("构造 RSA PKCS#1 解密器失败"))?;
    let mut out = vec![0u8; decryptor.min_output_size()];
    let plain = decryptor
        .decrypt(&ciphertext, &mut out)
        .map_err(|_| anyhow!("RSA PKCS#1 私钥解密失败"))?;

    String::from_utf8(plain.to_vec()).context("解密结果不是有效的 UTF-8 文本")
}

#[cfg(test)]
mod tests {
    use aws_lc_rs::rsa::{Pkcs1PublicEncryptingKey, PublicEncryptingKey};

    use super::*;

    fn encrypt_with_ruby_wrapping(session: &BrowserOAuthSession, plain: &str) -> String {
        let pub_der = AsDer::<PublicKeyX509Der>::as_der(&session.private_key.public_key()).unwrap();
        let pub_key = PublicEncryptingKey::from_der(pub_der.as_ref()).unwrap();
        let pkcs1_pub = Pkcs1PublicEncryptingKey::new(pub_key).unwrap();
        let mut cipher = vec![0u8; pkcs1_pub.ciphertext_size()];
        let out = pkcs1_pub.encrypt(plain.as_bytes(), &mut cipher).unwrap();
        let b64 = BASE64_STANDARD.encode(out);
        // 模拟 Ruby Base64.encode64 每 60 字符插入换行
        let mut wrapped = String::new();
        for chunk in b64.as_bytes().chunks(60) {
            wrapped.push_str(std::str::from_utf8(chunk).unwrap());
            wrapped.push('\n');
        }
        wrapped
    }

    #[test]
    fn decrypts_valid_callback_and_rejects_invalid_nonce_or_scheme() {
        let session = BrowserOAuthSession::begin("https://linux.do").unwrap();
        assert!(session.authorize_url().starts_with("https://linux.do/user-api-key/new?"));
        assert!(session.authorize_url().contains("scopes=one_time_password"));

        let payload_json = format!(r#"{{"key":"api_key_secret","nonce":"{}"}}"#, session.nonce);
        let enc_payload = encrypt_with_ruby_wrapping(&session, &payload_json);
        let enc_otp = encrypt_with_ruby_wrapping(&session, "a1b2c3d4e5f6");

        let mut callback = Url::parse("discourse://auth_redirect").unwrap();
        callback
            .query_pairs_mut()
            .append_pair("payload", &enc_payload)
            .append_pair("oneTimePassword", &enc_otp);

        let parsed = session.parse_callback(callback.as_str()).unwrap();
        assert_eq!(parsed.api_key, "api_key_secret");
        assert_eq!(parsed.one_time_password.as_deref(), Some("a1b2c3d4e5f6"));

        // 错误 nonce 拒绝
        let bad_payload = r#"{"key":"api_key_secret","nonce":"wrong-nonce"}"#;
        let enc_bad = encrypt_with_ruby_wrapping(&session, bad_payload);
        let mut bad_cb = Url::parse("discourse://auth_redirect").unwrap();
        bad_cb.query_pairs_mut().append_pair("payload", &enc_bad);
        assert!(session.parse_callback(bad_cb.as_str()).is_err());

        // 非法 scheme 拒绝
        assert!(session.parse_callback("https://linux.do/auth_redirect?payload=abc").is_err());
    }
}
