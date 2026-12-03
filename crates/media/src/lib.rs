//! 异步图片加载与内存/磁盘双层 LRU 缓存管理器。

use std::collections::{HashMap, VecDeque};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{
    Mutex,
    atomic::{AtomicU64, Ordering},
};
use std::time::SystemTime;

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

/// 默认内存缓存上限：16 MB（解压后像素由上层 GPUI 有界缓存统一管控）。
pub const DEFAULT_MEM_CACHE_BYTES: usize = 16 * 1024 * 1024;
/// 默认磁盘缓存上限：300 MB。
pub const DEFAULT_DISK_CACHE_BYTES: u64 = 300 * 1024 * 1024;
/// 单条媒体允许缓存的最大字节数：16 MB。
pub const MAX_CACHEABLE_MEDIA_BYTES: usize = 16 * 1024 * 1024;

/// 判定媒体 URL 是否属于用户头像资源（用于分类统计与分项清理）。
pub fn is_avatar_media_url(url: &str) -> bool {
    let lower = url.to_ascii_lowercase();
    lower.contains("/user_avatar/")
        || lower.contains("/letter_avatar_proxy/")
        || lower.contains("/external_avatar/")
}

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

/// 缓存容量与条目统计（供设置页展示与分类清理参考）。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct MediaCacheStats {
    pub mem_entries: usize,
    pub mem_bytes: usize,
    pub disk_entries: usize,
    pub disk_bytes: u64,
    pub avatar_entries: usize,
    pub avatar_bytes: u64,
    pub post_image_entries: usize,
    pub post_image_bytes: u64,
}

#[derive(Debug, Clone)]
struct MemEntry {
    url: String,
    mime_type: String,
    bytes: Vec<u8>,
}

struct MemoryLru {
    entries: HashMap<String, MemEntry>,
    order: VecDeque<String>,
    total_bytes: usize,
    max_bytes: usize,
}

impl MemoryLru {
    fn new(max_bytes: usize) -> Self {
        Self {
            entries: HashMap::new(),
            order: VecDeque::new(),
            total_bytes: 0,
            max_bytes,
        }
    }

    fn touch(&mut self, key: &str) {
        self.order.retain(|k| k != key);
        self.order.push_back(key.to_string());
    }

    fn get(&mut self, key: &str) -> Option<(String, Vec<u8>)> {
        let entry = self.entries.get(key).cloned()?;
        self.touch(key);
        Some((entry.mime_type, entry.bytes))
    }

    fn put(&mut self, key: &str, url: &str, mime_type: &str, bytes: &[u8]) {
        if self.max_bytes == 0 || bytes.is_empty() || bytes.len() > self.max_bytes {
            return;
        }
        if let Some(old) = self.entries.remove(key) {
            self.total_bytes = self.total_bytes.saturating_sub(old.bytes.len());
            self.order.retain(|k| k != key);
        }
        while self.total_bytes + bytes.len() > self.max_bytes {
            let Some(evict_key) = self.order.pop_front() else {
                break;
            };
            if let Some(removed) = self.entries.remove(&evict_key) {
                self.total_bytes = self.total_bytes.saturating_sub(removed.bytes.len());
            }
        }
        self.total_bytes += bytes.len();
        self.entries.insert(
            key.to_string(),
            MemEntry {
                url: url.to_string(),
                mime_type: mime_type.to_string(),
                bytes: bytes.to_vec(),
            },
        );
        self.order.push_back(key.to_string());
    }

    fn clear(&mut self) {
        self.entries.clear();
        self.order.clear();
        self.total_bytes = 0;
    }

    fn stats(&self) -> (usize, usize) {
        (self.entries.len(), self.total_bytes)
    }
}

/// 线程安全的「内存 LRU + 磁盘目录 LRU」双层媒体缓存。
pub struct DiskMediaCache {
    cache_dir: PathBuf,
    max_disk_bytes: AtomicU64,
    memory: Mutex<MemoryLru>,
    disk_lock: Mutex<()>,
}

impl DiskMediaCache {
    /// 使用指定缓存目录与容量上限创建双层缓存。
    pub fn new(cache_dir: PathBuf, max_mem_bytes: usize, max_disk_bytes: u64) -> Self {
        if let Err(err) = fs::create_dir_all(&cache_dir) {
            tracing::warn!("创建媒体缓存目录失败 ({}): {err}", cache_dir.display());
        }
        Self {
            cache_dir,
            max_disk_bytes: AtomicU64::new(max_disk_bytes),
            memory: Mutex::new(MemoryLru::new(max_mem_bytes)),
            disk_lock: Mutex::new(()),
        }
    }

    /// 使用桌面端默认限制（64 MB 内存 + 300 MB 磁盘）创建缓存实例。
    pub fn default_limits(cache_dir: PathBuf) -> Self {
        Self::new(cache_dir, DEFAULT_MEM_CACHE_BYTES, DEFAULT_DISK_CACHE_BYTES)
    }

    /// 返回当前磁盘缓存上限（字节）。
    pub fn max_disk_bytes(&self) -> u64 {
        self.max_disk_bytes.load(Ordering::Relaxed)
    }

    /// 热更新磁盘缓存上限并在超过新上限时立即按 LRU 淘汰旧文件。
    pub fn set_max_disk_bytes(&self, max_bytes: u64) {
        self.max_disk_bytes.store(max_bytes, Ordering::Relaxed);
        let _guard = match self.disk_lock.lock() {
            Ok(g) => g,
            Err(_) => return,
        };
        self.evict_disk_if_needed();
    }

    /// 返回当前缓存目录路径。
    pub fn cache_dir(&self) -> &Path {
        &self.cache_dir
    }

    /// 按 URL 读取缓存，先查内存 LRU，再查磁盘并自动回填内存与刷新访问时间。
    pub fn get(&self, url: &str) -> Option<(String, Vec<u8>)> {
        let key = hash_url_key(url);
        if let Ok(mut mem) = self.memory.lock()
            && let Some(hit) = mem.get(&key)
        {
            return Some(hit);
        }

        let (bin_path, meta_path) = self.entry_paths(&key);
        let (stored_url, mime_type) = read_meta(&meta_path)?;
        if stored_url != url {
            return None;
        }
        let bytes = fs::read(&bin_path).ok()?;
        if let Ok(file) = fs::OpenOptions::new().write(true).open(&bin_path) {
            let _ = file.set_modified(SystemTime::now());
        }
        if let Ok(mut mem) = self.memory.lock() {
            mem.put(&key, url, &mime_type, &bytes);
        }
        Some((mime_type, bytes))
    }

    /// 写入一条媒体数据至内存与磁盘，并在磁盘超限时按 LRU 淘汰最老文件。
    pub fn put(&self, url: &str, content_type: &str, bytes: &[u8]) {
        if bytes.is_empty() || bytes.len() > MAX_CACHEABLE_MEDIA_BYTES {
            return;
        }

        let key = hash_url_key(url);
        let mime = if content_type.trim().is_empty() {
            "application/octet-stream"
        } else {
            content_type.trim()
        };

        if let Ok(mut mem) = self.memory.lock() {
            mem.put(&key, url, mime, bytes);
        }

        if self.max_disk_bytes.load(Ordering::Relaxed) == 0 {
            return;
        }

        let _guard = match self.disk_lock.lock() {
            Ok(g) => g,
            Err(_) => return,
        };
        if fs::create_dir_all(&self.cache_dir).is_err() {
            return;
        }

        let (bin_path, meta_path) = self.entry_paths(&key);
        let bin_tmp = self.cache_dir.join(format!("{key}.bin.tmp"));
        let meta_tmp = self.cache_dir.join(format!("{key}.meta.tmp"));
        let meta_body = format!("{url}\n{mime}\n");

        if fs::write(&bin_tmp, bytes).is_ok()
            && fs::write(&meta_tmp, meta_body.as_bytes()).is_ok()
        {
            let _ = fs::rename(&bin_tmp, &bin_path);
            let _ = fs::rename(&meta_tmp, &meta_path);
            self.evict_disk_if_needed();
        } else {
            let _ = fs::remove_file(&bin_tmp);
            let _ = fs::remove_file(&meta_tmp);
        }
    }

    /// 统计当前内存与磁盘缓存占有情况（按头像与帖子图片分类统计）。
    pub fn stats(&self) -> MediaCacheStats {
        let (mem_entries, mem_bytes) = self
            .memory
            .lock()
            .map(|m| m.stats())
            .unwrap_or((0, 0));

        let mut disk_entries = 0usize;
        let mut disk_bytes = 0u64;
        let mut avatar_entries = 0usize;
        let mut avatar_bytes = 0u64;
        let mut post_image_entries = 0usize;
        let mut post_image_bytes = 0u64;
        if let Ok(read_dir) = fs::read_dir(&self.cache_dir) {
            for entry in read_dir.flatten() {
                let path = entry.path();
                if path.extension().and_then(|e| e.to_str()) == Some("bin")
                    && let Ok(meta) = entry.metadata()
                {
                    let len = meta.len();
                    disk_entries += 1;
                    disk_bytes += len;
                    let is_avatar = path
                        .file_stem()
                        .and_then(|s| s.to_str())
                        .and_then(|stem| read_meta(&self.cache_dir.join(format!("{stem}.meta"))))
                        .is_some_and(|(url, _)| is_avatar_media_url(&url));
                    if is_avatar {
                        avatar_entries += 1;
                        avatar_bytes += len;
                    } else {
                        post_image_entries += 1;
                        post_image_bytes += len;
                    }
                }
            }
        }

        MediaCacheStats {
            mem_entries,
            mem_bytes,
            disk_entries,
            disk_bytes,
            avatar_entries,
            avatar_bytes,
            post_image_entries,
            post_image_bytes,
        }
    }

    /// 清空全部内存与磁盘缓存条目。
    pub fn clear_all(&self) -> Result<()> {
        if let Ok(mut mem) = self.memory.lock() {
            mem.clear();
        }
        let _guard = self.disk_lock.lock().ok();
        if self.cache_dir.exists() {
            for entry in fs::read_dir(&self.cache_dir).with_context(|| {
                format!("读取媒体缓存目录失败: {}", self.cache_dir.display())
            })? {
                let entry = entry?;
                let path = entry.path();
                if path.is_file() {
                    let _ = fs::remove_file(path);
                }
            }
        }
        Ok(())
    }

    /// 按 URL 谓词分项清理内存与磁盘缓存条目，返回被删除的缓存条目数。
    pub fn clear_by_url_predicate<F>(&self, mut pred: F) -> Result<usize>
    where
        F: FnMut(&str) -> bool,
    {
        let mut removed = std::collections::HashSet::new();
        if let Ok(mut mem) = self.memory.lock() {
            let mem_removed: Vec<String> = mem
                .entries
                .iter()
                .filter(|(_, v)| pred(&v.url))
                .map(|(k, _)| k.clone())
                .collect();
            for key in mem_removed {
                if let Some(item) = mem.entries.remove(&key) {
                    mem.total_bytes = mem.total_bytes.saturating_sub(item.bytes.len());
                }
                mem.order.retain(|k| k != &key);
                removed.insert(key);
            }
        }

        let _guard = self.disk_lock.lock().ok();
        if self.cache_dir.exists() {
            for entry in fs::read_dir(&self.cache_dir).with_context(|| {
                format!("读取媒体缓存目录失败: {}", self.cache_dir.display())
            })? {
                let entry = entry?;
                let path = entry.path();
                if path.extension().and_then(|e| e.to_str()) != Some("meta") {
                    continue;
                }
                let Some(stem) = path.file_stem().and_then(|s| s.to_str()) else {
                    continue;
                };
                if let Some((url, _)) = read_meta(&path)
                    && pred(&url)
                {
                    let (bin_path, meta_path) = self.entry_paths(stem);
                    let _ = fs::remove_file(bin_path);
                    let _ = fs::remove_file(meta_path);
                    removed.insert(stem.to_string());
                }
            }
        }
        Ok(removed.len())
    }

    fn entry_paths(&self, key: &str) -> (PathBuf, PathBuf) {
        (
            self.cache_dir.join(format!("{key}.bin")),
            self.cache_dir.join(format!("{key}.meta")),
        )
    }

    fn evict_disk_if_needed(&self) {
        let max_bytes = self.max_disk_bytes.load(Ordering::Relaxed);
        let Ok(read_dir) = fs::read_dir(&self.cache_dir) else {
            return;
        };

        let mut records: Vec<(String, u64, SystemTime)> = Vec::new();
        let mut total_bytes = 0u64;
        for entry in read_dir.flatten() {
            let path = entry.path();
            if path.extension().and_then(|e| e.to_str()) != Some("bin") {
                continue;
            }
            let Some(stem) = path.file_stem().and_then(|s| s.to_str()) else {
                continue;
            };
            let Ok(meta) = entry.metadata() else {
                continue;
            };
            let size = meta.len();
            let modified = meta.modified().unwrap_or(SystemTime::UNIX_EPOCH);
            total_bytes += size;
            records.push((stem.to_string(), size, modified));
        }

        if total_bytes <= max_bytes {
            return;
        }

        let target_bytes = (max_bytes.saturating_mul(9)) / 10;
        records.sort_by_key(|r| r.2);
        for (stem, size, _) in records {
            if total_bytes <= target_bytes {
                break;
            }
            let (bin_path, meta_path) = self.entry_paths(&stem);
            let _ = fs::remove_file(&bin_path);
            let _ = fs::remove_file(&meta_path);
            total_bytes = total_bytes.saturating_sub(size);
        }
    }
}

impl MediaCache for DiskMediaCache {
    fn get_cached(&self, url: &str) -> Result<Option<CachedMedia>> {
        let key = hash_url_key(url);
        let (bin_path, meta_path) = self.entry_paths(&key);
        if !bin_path.exists() {
            return Ok(None);
        }
        let Some((stored_url, mime_type)) = read_meta(&meta_path) else {
            return Ok(None);
        };
        if stored_url != url {
            return Ok(None);
        }
        Ok(Some(CachedMedia {
            url: stored_url,
            mime_type,
            local_path: bin_path.to_string_lossy().into_owned(),
        }))
    }
}

fn read_meta(meta_path: &Path) -> Option<(String, String)> {
    let text = fs::read_to_string(meta_path).ok()?;
    let mut lines = text.lines();
    let url = lines.next()?.to_string();
    let mime = lines.next().unwrap_or("application/octet-stream").to_string();
    Some((url, mime))
}

/// 生成双 64 位 FNV-1a 拼接 32 位十六进制文件名键，避免跨平台路径字符与碰撞问题。
fn hash_url_key(url: &str) -> String {
    let mut h1: u64 = 0xcbf2_9ce4_8422_2325;
    let mut h2: u64 = 0xaf63_bd4c_8601_b7df;
    for &b in url.as_bytes() {
        h1 ^= u64::from(b);
        h1 = h1.wrapping_mul(0x0000_0100_0000_01b3);
        h2 = h2.wrapping_mul(0x0000_0100_0000_01b3);
        h2 ^= u64::from(b.wrapping_add(0x5a));
    }
    format!("{h1:016x}{h2:016x}")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::thread;
    use std::time::Duration;

    fn temp_cache_dir(suffix: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "linuxdo_media_test_{}_{}",
            std::process::id(),
            suffix
        ));
        let _ = fs::remove_dir_all(&dir);
        dir
    }

    #[test]
    fn memory_and_disk_roundtrip_persists_across_instances() {
        let dir = temp_cache_dir("roundtrip");
        let url = "https://linux.do/uploads/default/original/1X/demo.png";
        let payload = b"fake-png-payload-12345".to_vec();

        {
            let cache = DiskMediaCache::new(dir.clone(), 1024 * 1024, 1024 * 1024);
            assert!(cache.get(url).is_none());
            cache.put(url, "image/png", &payload);
            assert_eq!(cache.get(url), Some(("image/png".to_string(), payload.clone())));
            assert!(cache.get_cached(url).unwrap().is_some());
        }

        // 重建实例（空内存），仍能从磁盘冷命中并回填内存
        let cold_cache = DiskMediaCache::new(dir.clone(), 1024 * 1024, 1024 * 1024);
        assert_eq!(
            cold_cache.get(url),
            Some(("image/png".to_string(), payload))
        );
        let stats = cold_cache.stats();
        assert_eq!(stats.mem_entries, 1);
        assert_eq!(stats.disk_entries, 1);

        cold_cache.clear_all().unwrap();
        assert_eq!(cold_cache.stats().disk_entries, 0);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn evicts_oldest_disk_entries_when_exceeding_limit() {
        let dir = temp_cache_dir("evict");
        let cache = DiskMediaCache::new(dir.clone(), 128, 30);

        cache.put("https://linux.do/a.png", "image/png", &[1u8; 15]);
        thread::sleep(Duration::from_millis(20));
        cache.put("https://linux.do/b.png", "image/png", &[2u8; 15]);
        thread::sleep(Duration::from_millis(20));
        // 第三个写入后总容量 45 > 30，应淘汰最老的 a.png
        cache.put("https://linux.do/c.png", "image/png", &[3u8; 15]);

        let stats = cache.stats();
        assert!(stats.disk_bytes <= 30, "磁盘用量未回收: {}", stats.disk_bytes);
        assert!(cache.get_cached("https://linux.do/a.png").unwrap().is_none());
        assert!(cache.get_cached("https://linux.do/c.png").unwrap().is_some());

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn classifies_and_clears_avatar_vs_post_images_and_updates_disk_limit() {
        let dir = temp_cache_dir("classified");
        let cache = DiskMediaCache::new(dir.clone(), 4096, 1024);

        let avatar_url = "https://linux.do/user_avatar/linux.do/neo/96/100.png";
        let letter_url = "https://linux.do/letter_avatar_proxy/v4/letter/n/96.png";
        let post_url = "https://linux.do/uploads/default/original/1X/post_pic.png";

        cache.put(avatar_url, "image/png", &[1u8; 20]);
        thread::sleep(Duration::from_millis(15));
        cache.put(letter_url, "image/png", &[2u8; 30]);
        thread::sleep(Duration::from_millis(15));
        cache.put(post_url, "image/png", &[3u8; 40]);

        let st = cache.stats();
        assert_eq!(st.disk_entries, 3);
        assert_eq!(st.avatar_entries, 2);
        assert_eq!(st.avatar_bytes, 50);
        assert_eq!(st.post_image_entries, 1);
        assert_eq!(st.post_image_bytes, 40);

        let removed_avatars = cache.clear_by_url_predicate(is_avatar_media_url).unwrap();
        assert_eq!(removed_avatars, 2);
        assert!(cache.get(avatar_url).is_none());
        assert!(cache.get(letter_url).is_none());
        assert!(cache.get(post_url).is_some());

        let st2 = cache.stats();
        assert_eq!(st2.disk_entries, 1);
        assert_eq!(st2.avatar_entries, 0);
        assert_eq!(st2.post_image_entries, 1);

        // 下调上限触发立刻淘汰
        cache.set_max_disk_bytes(20);
        assert_eq!(cache.max_disk_bytes(), 20);
        assert_eq!(cache.stats().disk_entries, 0);

        let _ = fs::remove_dir_all(&dir);
    }
}
