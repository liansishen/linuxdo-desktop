//! 异步图片加载与内存/磁盘缓存抽象层（Stage 2 落地）。

use anyhow::Result;
use serde::{Deserialize, Serialize};

/// 缓存命中的媒体数据描述。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CachedMedia {
    pub url: String,
    pub mime_type: String,
    pub local_path: String,
}

/// 媒体缓存管理器抽象。
pub trait MediaCache: Send + Sync {
    /// 查询本地已缓存的媒体条目。
    fn get_cached(&self, url: &str) -> Result<Option<CachedMedia>>;
}

#[cfg(test)]
mod tests {
    use super::*;

    struct NullCache;

    impl MediaCache for NullCache {
        fn get_cached(&self, _url: &str) -> Result<Option<CachedMedia>> {
            Ok(None)
        }
    }

    #[test]
    fn null_cache_returns_none() {
        let cache = NullCache;
        assert!(cache.get_cached("https://linux.do/logo.png").unwrap().is_none());
    }
}
