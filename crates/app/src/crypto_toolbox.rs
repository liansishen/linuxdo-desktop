//! 加解密工具箱：100% 互通 CFluxDo 的 `ENC1`、`OpenSSL Salted__` 与经典编解码实现。

use std::num::NonZeroU32;

use aws_lc_rs::{
    aead::{AES_256_GCM, Aad, LessSafeKey, Nonce, UnboundKey},
    cipher::{
        AES_256, DecryptionContext, EncryptionContext, PaddedBlockDecryptingKey,
        PaddedBlockEncryptingKey, UnboundCipherKey,
    },
    digest,
    iv::FixedLength,
    pbkdf2::{self, PBKDF2_HMAC_SHA256},
    rand as secure_rand,
};
use base64::{Engine as _, engine::general_purpose::STANDARD as BASE64_STD};

const ENC1_PREFIX: &str = "ENC1:";
const OPENSSL_SALTED_MAGIC: &[u8; 8] = b"Salted__";
const PBKDF2_ITERATIONS: u32 = 100_000;

/// 加解密工具箱支持的算法模式。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum CryptoAlgorithmKind {
    Enc1Aes256Gcm,
    Enc1Aes256Cbc,
    OpenSslAes256Cbc,
    Base64,
    Hex,
    UrlEncoding,
    Rot13,
    Caesar3,
    Morse,
}

impl CryptoAlgorithmKind {
    pub(crate) const ALL: [Self; 9] = [
        Self::Enc1Aes256Gcm,
        Self::Enc1Aes256Cbc,
        Self::OpenSslAes256Cbc,
        Self::Base64,
        Self::Hex,
        Self::UrlEncoding,
        Self::Rot13,
        Self::Caesar3,
        Self::Morse,
    ];

    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::Enc1Aes256Gcm => "ENC1 AES-256-GCM（推荐）",
            Self::Enc1Aes256Cbc => "ENC1 AES-256-CBC",
            Self::OpenSslAes256Cbc => "OpenSSL Salted__（AES-256-CBC）",
            Self::Base64 => "Base64 编码",
            Self::Hex => "Hex 十六进制",
            Self::UrlEncoding => "URL 百分号编码",
            Self::Rot13 => "ROT13",
            Self::Caesar3 => "凯撒密码（偏移 +3）",
            Self::Morse => "摩斯电码",
        }
    }

    pub(crate) fn requires_password(self) -> bool {
        matches!(
            self,
            Self::Enc1Aes256Gcm | Self::Enc1Aes256Cbc | Self::OpenSslAes256Cbc
        )
    }
}

pub(crate) fn encrypt_with_algorithm(
    kind: CryptoAlgorithmKind,
    plaintext: &str,
    password: &str,
) -> Result<String, String> {
    match kind {
        CryptoAlgorithmKind::Enc1Aes256Gcm => encrypt_enc1_aes_256_gcm(plaintext, password),
        CryptoAlgorithmKind::Enc1Aes256Cbc => encrypt_enc1_aes_256_cbc(plaintext, password),
        CryptoAlgorithmKind::OpenSslAes256Cbc => encrypt_openssl_aes_256_cbc(plaintext, password),
        CryptoAlgorithmKind::Base64 => Ok(BASE64_STD.encode(plaintext.as_bytes())),
        CryptoAlgorithmKind::Hex => Ok(hex_encode(plaintext.as_bytes())),
        CryptoAlgorithmKind::UrlEncoding => Ok(url_percent_encode(plaintext)),
        CryptoAlgorithmKind::Rot13 => Ok(caesar_shift(plaintext, 13)),
        CryptoAlgorithmKind::Caesar3 => Ok(caesar_shift(plaintext, 3)),
        CryptoAlgorithmKind::Morse => Ok(morse_encode(plaintext)),
    }
}

pub(crate) fn decrypt_with_algorithm(
    kind: CryptoAlgorithmKind,
    input: &str,
    password: &str,
) -> Result<String, String> {
    let trimmed = input.trim();
    if trimmed.starts_with(ENC1_PREFIX) {
        return decrypt_enc1_auto(trimmed, password);
    }
    if trimmed.replace(['\r', '\n', ' '], "").starts_with("U2FsdGVkX1") {
        return decrypt_openssl_aes_256_cbc(trimmed, password);
    }
    match kind {
        CryptoAlgorithmKind::Enc1Aes256Gcm | CryptoAlgorithmKind::Enc1Aes256Cbc => {
            decrypt_enc1_auto(trimmed, password)
        }
        CryptoAlgorithmKind::OpenSslAes256Cbc => decrypt_openssl_aes_256_cbc(trimmed, password),
        CryptoAlgorithmKind::Base64 => {
            let norm = normalize_base64_input(trimmed);
            let bytes = BASE64_STD
                .decode(norm.as_bytes())
                .map_err(|_| "无效的 Base64 输入".to_string())?;
            String::from_utf8(bytes).map_err(|_| "Base64 解码结果不是有效的 UTF-8 文本".to_string())
        }
        CryptoAlgorithmKind::Hex => {
            let bytes = hex_decode(trimmed)?;
            String::from_utf8(bytes).map_err(|_| "Hex 解码结果不是有效的 UTF-8 文本".to_string())
        }
        CryptoAlgorithmKind::UrlEncoding => url_percent_decode(trimmed),
        CryptoAlgorithmKind::Rot13 => Ok(caesar_shift(trimmed, -13)),
        CryptoAlgorithmKind::Caesar3 => Ok(caesar_shift(trimmed, -3)),
        CryptoAlgorithmKind::Morse => Ok(morse_decode(trimmed)),
    }
}

fn require_password(password: &str) -> Result<&str, String> {
    if password.is_empty() {
        Err("请输入加密/解密密码".to_string())
    } else {
        Ok(password)
    }
}

fn random_bytes<const N: usize>() -> Result<[u8; N], String> {
    let mut out = [0u8; N];
    secure_rand::fill(&mut out).map_err(|_| "生成安全随机数失败".to_string())?;
    Ok(out)
}

fn derive_pbkdf2_key32(password: &str, salt: &[u8]) -> [u8; 32] {
    let mut key = [0u8; 32];
    let iter = NonZeroU32::new(PBKDF2_ITERATIONS).expect("PBKDF2 iterations non-zero");
    pbkdf2::derive(
        PBKDF2_HMAC_SHA256,
        iter,
        salt,
        password.as_bytes(),
        &mut key,
    );
    key
}

fn encrypt_enc1_aes_256_gcm(plaintext: &str, password: &str) -> Result<String, String> {
    let pw = require_password(password)?;
    let salt: [u8; 16] = random_bytes()?;
    let iv: [u8; 12] = random_bytes()?;
    let key_bytes = derive_pbkdf2_key32(pw, &salt);
    let unbound = UnboundKey::new(&AES_256_GCM, &key_bytes)
        .map_err(|_| "初始化 AES-256-GCM 密钥失败".to_string())?;
    let sealing_key = LessSafeKey::new(unbound);

    let mut sealed = plaintext.as_bytes().to_vec();
    sealing_key
        .seal_in_place_append_tag(
            Nonce::assume_unique_for_key(iv),
            Aad::empty(),
            &mut sealed,
        )
        .map_err(|_| "AES-256-GCM 加密失败".to_string())?;

    let mut payload = Vec::with_capacity(16 + 12 + sealed.len());
    payload.extend_from_slice(&salt);
    payload.extend_from_slice(&iv);
    payload.extend_from_slice(&sealed);
    Ok(format!("{ENC1_PREFIX}aes-256-gcm:{}", BASE64_STD.encode(payload)))
}

fn encrypt_enc1_aes_256_cbc(plaintext: &str, password: &str) -> Result<String, String> {
    let pw = require_password(password)?;
    let salt: [u8; 16] = random_bytes()?;
    let iv: [u8; 16] = random_bytes()?;
    let key_bytes = derive_pbkdf2_key32(pw, &salt);
    let ct = aes_256_cbc_encrypt(plaintext.as_bytes(), &key_bytes, iv)?;

    let mut payload = Vec::with_capacity(16 + 16 + ct.len());
    payload.extend_from_slice(&salt);
    payload.extend_from_slice(&iv);
    payload.extend_from_slice(&ct);
    Ok(format!("{ENC1_PREFIX}aes-256-cbc:{}", BASE64_STD.encode(payload)))
}

fn decrypt_enc1_auto(text: &str, password: &str) -> Result<String, String> {
    let pw = require_password(password)?;
    let rest = text
        .trim()
        .strip_prefix(ENC1_PREFIX)
        .ok_or_else(|| "无效的 ENC1 密文格式".to_string())?;
    let compact: String = rest.chars().filter(|c| !c.is_whitespace()).collect();
    let (algo, b64) = compact
        .split_once(':')
        .ok_or_else(|| "ENC1 密文缺少算法或负载分隔符".to_string())?;
    let raw = BASE64_STD
        .decode(normalize_base64_input(b64).as_bytes())
        .map_err(|_| "ENC1 Base64 解码失败".to_string())?;

    match algo {
        "aes-256-gcm" => {
            if raw.len() < 16 + 12 + 16 {
                return Err("ENC1 AES-256-GCM 密文长度不足".to_string());
            }
            let (salt, tail) = raw.split_at(16);
            let (iv_slice, ct) = tail.split_at(12);
            let mut iv = [0u8; 12];
            iv.copy_from_slice(iv_slice);
            let key_bytes = derive_pbkdf2_key32(pw, salt);
            let unbound = UnboundKey::new(&AES_256_GCM, &key_bytes)
                .map_err(|_| "初始化 AES-256-GCM 解密密钥失败".to_string())?;
            let opening_key = LessSafeKey::new(unbound);
            let mut buf = ct.to_vec();
            let pt = opening_key
                .open_in_place(Nonce::assume_unique_for_key(iv), Aad::empty(), &mut buf)
                .map_err(|_| "解密失败：密码错误或 GCM 校验未通过".to_string())?;
            String::from_utf8(pt.to_vec()).map_err(|_| "解密明文不是有效 UTF-8 文本".to_string())
        }
        "aes-256-cbc" => {
            if raw.len() < 16 + 16 + 16 {
                return Err("ENC1 AES-256-CBC 密文长度不足".to_string());
            }
            let (salt, tail) = raw.split_at(16);
            let (iv_slice, ct) = tail.split_at(16);
            let mut iv = [0u8; 16];
            iv.copy_from_slice(iv_slice);
            let key_bytes = derive_pbkdf2_key32(pw, salt);
            let pt = aes_256_cbc_decrypt(ct, &key_bytes, iv)?;
            String::from_utf8(pt).map_err(|_| "解密明文不是有效 UTF-8 文本（可能是密码错误）".to_string())
        }
        other => Err(format!("暂不支持该 ENC1 算法标识: {other}")),
    }
}

fn encrypt_openssl_aes_256_cbc(plaintext: &str, password: &str) -> Result<String, String> {
    let pw = require_password(password)?;
    let salt: [u8; 8] = random_bytes()?;
    let (key, iv) = evp_bytes_to_key(pw.as_bytes(), &salt, true);
    let ct = aes_256_cbc_encrypt(plaintext.as_bytes(), &key, iv)?;

    let mut out = Vec::with_capacity(16 + ct.len());
    out.extend_from_slice(OPENSSL_SALTED_MAGIC);
    out.extend_from_slice(&salt);
    out.extend_from_slice(&ct);
    Ok(BASE64_STD.encode(out))
}

fn decrypt_openssl_aes_256_cbc(text: &str, password: &str) -> Result<String, String> {
    let pw = require_password(password)?;
    let bytes = BASE64_STD
        .decode(normalize_base64_input(text).as_bytes())
        .map_err(|_| "OpenSSL Salted Base64 解码失败".to_string())?;
    if bytes.len() < 16 || &bytes[..8] != OPENSSL_SALTED_MAGIC {
        return Err("不是有效的 OpenSSL Salted__ 密文".to_string());
    }
    let mut salt = [0u8; 8];
    salt.copy_from_slice(&bytes[8..16]);
    let ct = &bytes[16..];

    // 先按 OpenSSL 3.x 默认 SHA-256 尝试，失败再兼容 OpenSSL 1.x / CyberChef MD5
    for use_sha256 in [true, false] {
        let (key, iv) = evp_bytes_to_key(pw.as_bytes(), &salt, use_sha256);
        if let Ok(pt) = aes_256_cbc_decrypt(ct, &key, iv)
            && let Ok(text) = String::from_utf8(pt)
        {
            return Ok(text);
        }
    }
    Err("解密失败：密码错误或密文已损坏".to_string())
}

fn aes_256_cbc_encrypt(plaintext: &[u8], key_bytes: &[u8; 32], iv: [u8; 16]) -> Result<Vec<u8>, String> {
    let unbound = UnboundCipherKey::new(&AES_256, key_bytes)
        .map_err(|_| "初始化 AES-256 加密密钥失败".to_string())?;
    let enc = PaddedBlockEncryptingKey::cbc_pkcs7(unbound)
        .map_err(|_| "创建 CBC PKCS7 加密上下文失败".to_string())?;
    let mut buf = plaintext.to_vec();
    enc.less_safe_encrypt(&mut buf, EncryptionContext::Iv128(FixedLength::from(iv)))
        .map_err(|_| "AES-256-CBC 加密失败".to_string())?;
    Ok(buf)
}

fn aes_256_cbc_decrypt(ciphertext: &[u8], key_bytes: &[u8; 32], iv: [u8; 16]) -> Result<Vec<u8>, String> {
    let unbound = UnboundCipherKey::new(&AES_256, key_bytes)
        .map_err(|_| "初始化 AES-256 解密密钥失败".to_string())?;
    let dec = PaddedBlockDecryptingKey::cbc_pkcs7(unbound)
        .map_err(|_| "创建 CBC PKCS7 解密上下文失败".to_string())?;
    let mut buf = ciphertext.to_vec();
    let pt = dec
        .decrypt(&mut buf, DecryptionContext::Iv128(FixedLength::from(iv)))
        .map_err(|_| "AES-256-CBC 解密失败：密码错误或密文损坏".to_string())?;
    Ok(pt.to_vec())
}

fn evp_bytes_to_key(password: &[u8], salt: &[u8; 8], use_sha256: bool) -> ([u8; 32], [u8; 16]) {
    let mut material = Vec::with_capacity(64);
    let mut prev: Vec<u8> = Vec::new();
    while material.len() < 48 {
        let mut input = Vec::with_capacity(prev.len() + password.len() + salt.len());
        input.extend_from_slice(&prev);
        input.extend_from_slice(password);
        input.extend_from_slice(salt);
        prev = if use_sha256 {
            digest::digest(&digest::SHA256, &input).as_ref().to_vec()
        } else {
            md5_digest(&input).to_vec()
        };
        material.extend_from_slice(&prev);
    }
    let mut key = [0u8; 32];
    let mut iv = [0u8; 16];
    key.copy_from_slice(&material[..32]);
    iv.copy_from_slice(&material[32..48]);
    (key, iv)
}

fn normalize_base64_input(input: &str) -> String {
    let mut s: String = input
        .chars()
        .filter(|c| !c.is_whitespace())
        .map(|c| match c {
            '-' => '+',
            '_' => '/',
            other => other,
        })
        .collect();
    match s.len() % 4 {
        2 => s.push_str("=="),
        3 => s.push('='),
        _ => {}
    }
    s
}

/// 纯 Rust RFC 1321 MD5（仅用于兼容 OpenSSL 1.x / CyberChef EVP_BytesToKey 密钥派生）。
fn md5_digest(input: &[u8]) -> [u8; 16] {
    const S: [u32; 64] = [
        7, 12, 17, 22, 7, 12, 17, 22, 7, 12, 17, 22, 7, 12, 17, 22, 5, 9, 14, 20, 5, 9, 14, 20, 5,
        9, 14, 20, 5, 9, 14, 20, 4, 11, 16, 23, 4, 11, 16, 23, 4, 11, 16, 23, 4, 11, 16, 23, 6, 10,
        15, 21, 6, 10, 15, 21, 6, 10, 15, 21, 6, 10, 15, 21,
    ];
    const K: [u32; 64] = [
        0xd76aa478, 0xe8c7b756, 0x242070db, 0xc1bdceee, 0xf57c0faf, 0x4787c62a, 0xa8304613,
        0xfd469501, 0x698098d8, 0x8b44f7af, 0xffff5bb1, 0x895cd7be, 0x6b901122, 0xfd987193,
        0xa679438e, 0x49b40821, 0xf61e2562, 0xc040b340, 0x265e5a51, 0xe9b6c7aa, 0xd62f105d,
        0x02441453, 0xd8a1e681, 0xe7d3fbc8, 0x21e1cde6, 0xc33707d6, 0xf4d50d87, 0x455a14ed,
        0xa9e3e905, 0xfcefa3f8, 0x676f02d9, 0x8d2a4c8a, 0xfffa3942, 0x8771f681, 0x6d9d6122,
        0xfde5380c, 0xa4beea44, 0x4bdecfa9, 0xf6bb4b60, 0xbebfbc70, 0x289b7ec6, 0xeaa127fa,
        0xd4ef3085, 0x04881d05, 0xd9d4d039, 0xe6db99e5, 0x1fa27cf8, 0xc4ac5665, 0xf4292244,
        0x432aff97, 0xab9423a7, 0xfc93a039, 0x655b59c3, 0x8f0ccc92, 0xffeff47d, 0x85845dd1,
        0x6fa87e4f, 0xfe2ce6e0, 0xa3014314, 0x4e0811a1, 0xf7537e82, 0xbd3af235, 0x2ad7d2bb,
        0xeb86d391,
    ];

    let bit_len = (input.len() as u64).wrapping_mul(8);
    let mut msg = input.to_vec();
    msg.push(0x80);
    while (msg.len() % 64) != 56 {
        msg.push(0);
    }
    msg.extend_from_slice(&bit_len.to_le_bytes());

    let (mut a0, mut b0, mut c0, mut d0): (u32, u32, u32, u32) =
        (0x6745_2301, 0xefcd_ab89, 0x98ba_dcfe, 0x1032_5476);

    for chunk in msg.as_chunks::<64>().0 {
        let mut m = [0u32; 16];
        for (i, &word) in chunk.as_chunks::<4>().0.iter().enumerate() {
            m[i] = u32::from_le_bytes(word);
        }
        let (mut a, mut b, mut c, mut d) = (a0, b0, c0, d0);
        for i in 0..64 {
            let (f, g) = match i {
                0..=15 => ((b & c) | ((!b) & d), i),
                16..=31 => ((d & b) | ((!d) & c), (5 * i + 1) % 16),
                32..=47 => (b ^ c ^ d, (3 * i + 5) % 16),
                _ => (c ^ (b | (!d)), (7 * i) % 16),
            };
            let temp = d;
            d = c;
            c = b;
            let sum = a.wrapping_add(f).wrapping_add(K[i]).wrapping_add(m[g]);
            b = b.wrapping_add(sum.rotate_left(S[i]));
            a = temp;
        }
        a0 = a0.wrapping_add(a);
        b0 = b0.wrapping_add(b);
        c0 = c0.wrapping_add(c);
        d0 = d0.wrapping_add(d);
    }

    let mut digest = [0u8; 16];
    digest[0..4].copy_from_slice(&a0.to_le_bytes());
    digest[4..8].copy_from_slice(&b0.to_le_bytes());
    digest[8..12].copy_from_slice(&c0.to_le_bytes());
    digest[12..16].copy_from_slice(&d0.to_le_bytes());
    digest
}

fn hex_encode(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push_str(&format!("{b:02x}"));
    }
    out
}

fn hex_decode(input: &str) -> Result<Vec<u8>, String> {
    let clean: String = input.chars().filter(|c| !c.is_whitespace()).collect();
    let clean = clean.strip_prefix("0x").or_else(|| clean.strip_prefix("0X")).unwrap_or(&clean);
    if !clean.len().is_multiple_of(2) {
        return Err("Hex 长度必须为偶数".to_string());
    }
    let mut out = Vec::with_capacity(clean.len() / 2);
    for idx in (0..clean.len()).step_by(2) {
        let byte = u8::from_str_radix(&clean[idx..idx + 2], 16)
            .map_err(|_| "Hex 包含非十六进制字符".to_string())?;
        out.push(byte);
    }
    Ok(out)
}

fn url_percent_encode(input: &str) -> String {
    let mut out = String::with_capacity(input.len() * 2);
    for &b in input.as_bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

fn url_percent_decode(input: &str) -> Result<String, String> {
    let raw = input.as_bytes();
    let mut out = Vec::with_capacity(raw.len());
    let mut i = 0;
    while i < raw.len() {
        match raw[i] {
            b'+' => {
                out.push(b' ');
                i += 1;
            }
            b'%' => {
                if i + 2 >= raw.len() {
                    return Err("URL 百分号转义不完整".to_string());
                }
                let hex_str = std::str::from_utf8(&raw[i + 1..i + 3])
                    .map_err(|_| "无效的 URL 转义字节".to_string())?;
                let val = u8::from_str_radix(hex_str, 16)
                    .map_err(|_| "无效的 URL 十六进制转义".to_string())?;
                out.push(val);
                i += 3;
            }
            b => {
                out.push(b);
                i += 1;
            }
        }
    }
    String::from_utf8(out).map_err(|_| "URL 解码结果不是有效 UTF-8 文本".to_string())
}

fn caesar_shift(input: &str, shift: i32) -> String {
    let s = shift.rem_euclid(26) as u8;
    input
        .chars()
        .map(|ch| {
            if ch.is_ascii_lowercase() {
                (b'a' + (ch as u8 - b'a' + s) % 26) as char
            } else if ch.is_ascii_uppercase() {
                (b'A' + (ch as u8 - b'A' + s) % 26) as char
            } else {
                ch
            }
        })
        .collect()
}

const MORSE_TABLE: [(char, &str); 41] = [
    ('A', ".-"),
    ('B', "-..."),
    ('C', "-.-."),
    ('D', "-.."),
    ('E', "."),
    ('F', "..-."),
    ('G', "--."),
    ('H', "...."),
    ('I', ".."),
    ('J', ".---"),
    ('K', "-.-"),
    ('L', ".-.."),
    ('M', "--"),
    ('N', "-."),
    ('O', "---"),
    ('P', ".--."),
    ('Q', "--.-"),
    ('R', ".-."),
    ('S', "..."),
    ('T', "-"),
    ('U', "..-"),
    ('V', "...-"),
    ('W', ".--"),
    ('X', "-..-"),
    ('Y', "-.--"),
    ('Z', "--.."),
    ('0', "-----"),
    ('1', ".----"),
    ('2', "..---"),
    ('3', "...--"),
    ('4', "....-"),
    ('5', "....."),
    ('6', "-...."),
    ('7', "--..."),
    ('8', "---.."),
    ('9', "----."),
    ('.', ".-.-.-"),
    (',', "--..--"),
    ('?', "..--.."),
    ('-', "-....-"),
    ('/', "-..-."),
];

fn morse_encode(input: &str) -> String {
    let mut parts = Vec::new();
    for word in input.split_whitespace() {
        let mut codes = Vec::new();
        for ch in word.chars() {
            let up = ch.to_ascii_uppercase();
            if let Some((_, code)) = MORSE_TABLE.iter().find(|&&(k, _)| k == up) {
                codes.push(*code);
            }
        }
        if !codes.is_empty() {
            parts.push(codes.join(" "));
        }
    }
    parts.join(" / ")
}

fn morse_decode(input: &str) -> String {
    let norm = input.replace(['·', '•'], ".").replace(['—', '−'], "-");
    norm.split('/')
        .map(|word| {
            word.split_whitespace()
                .filter_map(|tok| MORSE_TABLE.iter().find(|&&(_, c)| c == tok).map(|&(ch, _)| ch))
                .collect::<String>()
        })
        .collect::<Vec<_>>()
        .join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrips_enc1_gcm_cbc_and_openssl_formats() {
        let secret = "你好 Linux.do! Secret #2026 🚀";
        let pw = "correct-horse-battery-staple";

        let gcm = encrypt_with_algorithm(CryptoAlgorithmKind::Enc1Aes256Gcm, secret, pw).unwrap();
        assert!(gcm.starts_with("ENC1:aes-256-gcm:"));
        assert_eq!(
            decrypt_with_algorithm(CryptoAlgorithmKind::Enc1Aes256Gcm, &gcm, pw).unwrap(),
            secret
        );
        assert!(
            decrypt_with_algorithm(CryptoAlgorithmKind::Enc1Aes256Gcm, &gcm, "wrong").is_err()
        );

        let cbc = encrypt_with_algorithm(CryptoAlgorithmKind::Enc1Aes256Cbc, secret, pw).unwrap();
        assert!(cbc.starts_with("ENC1:aes-256-cbc:"));
        assert_eq!(
            decrypt_with_algorithm(CryptoAlgorithmKind::Enc1Aes256Cbc, &cbc, pw).unwrap(),
            secret
        );

        let ossl =
            encrypt_with_algorithm(CryptoAlgorithmKind::OpenSslAes256Cbc, secret, pw).unwrap();
        assert!(ossl.starts_with("U2FsdGVkX1"));
        assert_eq!(
            decrypt_with_algorithm(CryptoAlgorithmKind::OpenSslAes256Cbc, &ossl, pw).unwrap(),
            secret
        );

        // 验证兼容 OpenSSL 1.x / CyberChef MD5 EVP_BytesToKey 产生的密文
        let salt: [u8; 8] = [1, 2, 3, 4, 5, 6, 7, 8];
        let (key_md5, iv_md5) = evp_bytes_to_key(pw.as_bytes(), &salt, false);
        let ct_md5 = aes_256_cbc_encrypt(secret.as_bytes(), &key_md5, iv_md5).unwrap();
        let mut legacy = Vec::new();
        legacy.extend_from_slice(OPENSSL_SALTED_MAGIC);
        legacy.extend_from_slice(&salt);
        legacy.extend_from_slice(&ct_md5);
        let legacy_b64 = BASE64_STD.encode(legacy);
        assert_eq!(
            decrypt_with_algorithm(CryptoAlgorithmKind::OpenSslAes256Cbc, &legacy_b64, pw)
                .unwrap(),
            secret
        );
    }

    #[test]
    fn roundtrips_classic_encodings_and_ciphers() {
        let text = "Hello Rust 42!";
        for kind in [
            CryptoAlgorithmKind::Base64,
            CryptoAlgorithmKind::Hex,
            CryptoAlgorithmKind::UrlEncoding,
            CryptoAlgorithmKind::Rot13,
            CryptoAlgorithmKind::Caesar3,
        ] {
            let encoded = encrypt_with_algorithm(kind, text, "").unwrap();
            let decoded = decrypt_with_algorithm(kind, &encoded, "").unwrap();
            assert_eq!(decoded, text);
        }

        let morse = encrypt_with_algorithm(CryptoAlgorithmKind::Morse, "SOS 42", "").unwrap();
        assert_eq!(morse, "... --- ... / ....- ..---");
        assert_eq!(
            decrypt_with_algorithm(CryptoAlgorithmKind::Morse, &morse, "").unwrap(),
            "SOS 42"
        );
    }
}
