//! Cloudflare 公开网段归属校验、防投毒过滤、随机候选抽样与本机地址族能力探测。

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, UdpSocket};

use aws_lc_rs::rand::{SecureRandom, SystemRandom};

const fn v4(a: u8, b: u8, c: u8, d: u8) -> u32 {
    ((a as u32) << 24) | ((b as u32) << 16) | ((c as u32) << 8) | (d as u32)
}

const fn v6(a: u16, b: u16, c: u16, d: u16) -> u128 {
    ((a as u128) << 112) | ((b as u128) << 96) | ((c as u128) << 80) | ((d as u128) << 64)
}

/// Cloudflare 官方公布的 IPv4 Anycast 网段 `(网络号, 前缀长度)`。
pub const CF_V4: &[(u32, u8)] = &[
    (v4(173, 245, 48, 0), 20),
    (v4(103, 21, 244, 0), 22),
    (v4(103, 22, 200, 0), 22),
    (v4(103, 31, 4, 0), 22),
    (v4(141, 101, 64, 0), 18),
    (v4(108, 162, 192, 0), 18),
    (v4(190, 93, 240, 0), 20),
    (v4(188, 114, 96, 0), 20),
    (v4(197, 234, 240, 0), 22),
    (v4(198, 41, 128, 0), 17),
    (v4(162, 158, 0, 0), 15),
    (v4(104, 16, 0, 0), 13),
    (v4(104, 24, 0, 0), 14),
    (v4(172, 64, 0, 0), 13),
    (v4(131, 0, 72, 0), 22),
];

/// Cloudflare 官方公布的 IPv6 网段。
pub const CF_V6: &[(u128, u8)] = &[
    (v6(0x2400, 0xcb00, 0, 0), 32),
    (v6(0x2606, 0x4700, 0, 0), 32),
    (v6(0x2803, 0xf800, 0, 0), 32),
    (v6(0x2405, 0xb500, 0, 0), 32),
    (v6(0x2405, 0x8100, 0, 0), 32),
    (v6(0x2a06, 0x98c0, 0, 0), 29),
    (v6(0x2c0f, 0xf248, 0, 0), 32),
];

/// 抽样时跳过的 Cloudflare 自有资产段（`104.16.0.0/15` 不服务第三方共享区站点）。
pub const SKIP_V4: &[(u32, u8)] = &[(v4(104, 16, 0, 0), 15)];

/// 本机出站地址族路由可用性。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct FamilySupport {
    pub v4: bool,
    pub v6: bool,
}

fn v4_mask(prefix: u8) -> u32 {
    if prefix == 0 {
        0
    } else {
        u32::MAX << (32 - u32::from(prefix))
    }
}

fn v6_mask(prefix: u8) -> u128 {
    if prefix == 0 {
        0
    } else {
        u128::MAX << (128 - u32::from(prefix))
    }
}

fn v4_in(ip: Ipv4Addr, ranges: &[(u32, u8)]) -> bool {
    let bits = u32::from(ip);
    ranges
        .iter()
        .any(|(net, prefix)| bits & v4_mask(*prefix) == *net)
}

fn v6_in(ip: Ipv6Addr, ranges: &[(u128, u8)]) -> bool {
    let bits = u128::from(ip);
    ranges
        .iter()
        .any(|(net, prefix)| bits & v6_mask(*prefix) == *net)
}

/// 判断给定 IP 是否属于 Cloudflare 公开网段。
pub fn is_cloudflare(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(ip) => v4_in(ip, CF_V4),
        IpAddr::V6(ip) => v6_in(ip, CF_V6),
    }
}

/// 判断是否应跳过该 IP 抽样。
pub fn is_skipped(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(ip) => v4_in(ip, SKIP_V4),
        IpAddr::V6(_) => false,
    }
}

/// DNS 投毒校验：结果非空且所有返回地址均位于 Cloudflare 网段内。
pub fn all_cloudflare(ips: &[IpAddr]) -> bool {
    !ips.is_empty() && ips.iter().all(|ip| is_cloudflare(*ip))
}

fn random_below(rng: &dyn SecureRandom, bound: u64) -> u64 {
    if bound == 0 {
        return 0;
    }
    let mut buf = [0u8; 8];
    if rng.fill(&mut buf).is_err() {
        return 0;
    }
    u64::from_le_bytes(buf) % bound
}

/// 按前缀大小加权在 Cloudflare IPv4 网段中随机抽取 `n` 个不同 `/24` 的边缘地址。
pub fn sample_v4_one_per_24(n: usize) -> Vec<IpAddr> {
    let rng = SystemRandom::new();
    let weights: Vec<u64> = CF_V4
        .iter()
        .map(|(_, prefix)| 1u64 << (24u32.saturating_sub(u32::from(*prefix))))
        .collect();
    let total: u64 = weights.iter().sum();
    let mut seen_24: Vec<u32> = Vec::with_capacity(n);
    let mut out = Vec::with_capacity(n);
    let mut attempts = 0usize;
    while out.len() < n && attempts < n * 16 {
        attempts += 1;
        let mut pick = random_below(&rng, total);
        let mut index = 0usize;
        for (i, weight) in weights.iter().enumerate() {
            if pick < *weight {
                index = i;
                break;
            }
            pick -= *weight;
        }
        let (net, _) = CF_V4[index];
        let subnet = net + ((pick as u32) << 8);
        if seen_24.contains(&subnet) {
            continue;
        }
        let host = 1 + random_below(&rng, 254) as u32;
        let ip = Ipv4Addr::from(subnet | host);
        if v4_in(ip, SKIP_V4) {
            continue;
        }
        seen_24.push(subnet);
        out.push(IpAddr::V4(ip));
    }
    out
}

/// 在已验证服务 Cloudflare 共享区代理站点的 IPv6 段中随机抽取 `n` 个地址。
pub fn sample_v6(n: usize) -> Vec<IpAddr> {
    const PREFIX: u128 = v6(0x2606, 0x4700, 0, 0);
    let rng = SystemRandom::new();
    let mut out = Vec::with_capacity(n);
    let mut attempts = 0usize;
    while out.len() < n && attempts < n * 16 {
        attempts += 1;
        let mut bytes = [0u8; 4];
        if rng.fill(&mut bytes).is_err() {
            break;
        }
        let low = u16::from_be_bytes([bytes[2], bytes[3]]).max(1) as u128;
        let addr = if bytes[0].is_multiple_of(3) {
            let high = 0x6812 + u128::from(bytes[1] % 14);
            Ipv6Addr::from(PREFIX | (high << 16) | low)
        } else {
            let segment = 0x3030 + u128::from(bytes[1] % 8);
            let group6 = if bytes[0] & 1 == 0 { 0x6815 } else { 0xac43 };
            Ipv6Addr::from(PREFIX | (segment << 64) | (group6 << 16) | low)
        };
        let ip = IpAddr::V6(addr);
        if !out.contains(&ip) {
            out.push(ip);
        }
    }
    out
}

/// 通过本机 UDP `connect` 检测 IPv4/IPv6 出站路由是否可用（不发出任何网络报文）。
pub fn detect_family_support() -> FamilySupport {
    let v4 = UdpSocket::bind("0.0.0.0:0")
        .and_then(|s| s.connect("1.1.1.1:443"))
        .is_ok();
    let v6 = UdpSocket::bind("[::]:0")
        .and_then(|s| s.connect("[2606:4700:4700::1111]:443"))
        .is_ok();
    FamilySupport { v4, v6 }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cloudflare_ip_classification_and_sampling_work() {
        assert!(is_cloudflare("104.21.10.20".parse().unwrap()));
        assert!(is_cloudflare("172.67.180.5".parse().unwrap()));
        assert!(is_cloudflare("2606:4700:3031::6815:100".parse().unwrap()));
        assert!(!is_cloudflare("8.8.8.8".parse().unwrap()));
        assert!(!is_cloudflare("127.0.0.1".parse().unwrap()));

        assert!(is_skipped("104.16.123.96".parse().unwrap()));
        assert!(!is_skipped("104.21.123.96".parse().unwrap()));

        assert!(all_cloudflare(&[
            "104.21.1.2".parse().unwrap(),
            "2606:4700::1".parse().unwrap()
        ]));
        assert!(!all_cloudflare(&[]));
        assert!(!all_cloudflare(&[
            "104.21.1.2".parse().unwrap(),
            "1.2.3.4".parse().unwrap()
        ]));

        let v4_samples = sample_v4_one_per_24(12);
        assert_eq!(v4_samples.len(), 12);
        assert!(
            v4_samples
                .iter()
                .all(|ip| ip.is_ipv4() && is_cloudflare(*ip) && !is_skipped(*ip))
        );

        let v6_samples = sample_v6(8);
        assert_eq!(v6_samples.len(), 8);
        assert!(
            v6_samples
                .iter()
                .all(|ip| ip.is_ipv6() && is_cloudflare(*ip))
        );
    }
}
