//! 异步图片加载与内存/磁盘双层 LRU 缓存管理器（不可变 `.entry` + `.idx` 指针索引）。

use std::collections::{HashMap, HashSet, VecDeque};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{
    Arc, Mutex, RwLock,
    atomic::{AtomicU64, Ordering},
};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, bail};
use linuxdo_core::sha256_digest;
use linuxdo_core::shell::{atomic_create_new_file_same_dir, atomic_write_file_same_dir};
use linuxdo_core::storage_lease::{StorageWriteMode, WritePermit, WriterCapability};
use serde::{Deserialize, Serialize};

/// 默认内存缓存上限：64 MB（解压后像素由上层 GPUI 有界缓存统一管控）。
pub const DEFAULT_MEM_CACHE_BYTES: usize = 64 * 1024 * 1024;
/// 默认磁盘缓存上限：300 MB。
pub const DEFAULT_DISK_CACHE_BYTES: u64 = 300 * 1024 * 1024;
/// 单条媒体允许缓存的最大字节数：16 MB。
pub const MAX_CACHEABLE_MEDIA_BYTES: usize = 16 * 1024 * 1024;
/// 未超过内存估算上限时，触发一次后台淘汰/巡检扫描的最小累计写入次数阈值。
const EVICT_SCAN_WRITE_INTERVAL: u64 = 128;
/// 常规巡检扫描的最小时间间隔。
const EVICT_SCAN_MIN_INTERVAL: Duration = Duration::from_secs(120);

static NEXT_CACHE_RUN_SEQ: AtomicU64 = AtomicU64::new(1);

fn next_unique_u64() -> u64 {
    let seq = NEXT_CACHE_RUN_SEQ.fetch_add(1, Ordering::Relaxed);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos() as u64)
        .unwrap_or(0);
    let pid = u64::from(std::process::id());
    let mut seed = Vec::with_capacity(24);
    seed.extend_from_slice(&seq.to_le_bytes());
    seed.extend_from_slice(&nanos.to_le_bytes());
    seed.extend_from_slice(&pid.to_le_bytes());
    let digest = sha256_digest(&seed);
    let val = u64::from_le_bytes(digest[..8].try_into().unwrap_or([1; 8]));
    val.max(1)
}

/// 剥离公共命名空间前缀 `"pub:v1:"` / `"PUB:V1:"`，还原原始 `Resource::Uri`。
pub fn strip_public_cache_namespace(key: &str) -> &str {
    let trimmed = key.trim();
    trimmed
        .strip_prefix("pub:v1:")
        .or_else(|| trimmed.strip_prefix("PUB:V1:"))
        .unwrap_or(trimmed)
}

/// 判定媒体 URL（含 `"pub:v1:"` 公共命名空间键）是否属于用户头像资源（用于分类统计与分项清理）。
pub fn is_avatar_media_url(url: &str) -> bool {
    let stripped = strip_public_cache_namespace(url);
    let lower = stripped.to_ascii_lowercase();
    lower.contains("/user_avatar/")
        || lower.contains("/letter_avatar_proxy/")
        || lower.contains("/letter_avatar/")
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
    /// 缓存目录内相关文件（活跃 `.entry`、未回收孤儿 `.entry` 及旧 `.bin`）按 `metadata.len()` 累加的逻辑字节总和。
    pub disk_bytes: u64,
    pub avatar_entries: usize,
    pub avatar_bytes: u64,
    pub post_image_entries: usize,
    pub post_image_bytes: u64,
    /// 未被任何有效 `.idx` 引用的孤儿 `.entry` 与历史遗留 `.bin` 的逻辑字节总和。
    pub orphan_disk_bytes: u64,
}

/// 缓存清理执行报告：用于向设置页及 GPUI 图像账本精准反馈全成功 / 部分成功 / 全失败与已释放原始 URI。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct MediaClearReport {
    pub removed_disk_entries: usize,
    pub failed_disk_entries: usize,
    pub removed_memory_entries: usize,
    pub freed_bytes: u64,
    pub removed_source_urls: Vec<String>,
    pub disk_attempted: bool,
}

impl MediaClearReport {
    pub fn is_full_success(&self) -> bool {
        self.failed_disk_entries == 0
    }

    pub fn is_partial_success(&self) -> bool {
        self.failed_disk_entries > 0
            && (self.removed_disk_entries > 0 || self.removed_memory_entries > 0)
    }

    pub fn is_total_disk_failure(&self) -> bool {
        self.disk_attempted && self.failed_disk_entries > 0 && self.removed_disk_entries == 0
    }
}

/// 校验公共匿名媒体响应头是否满足持久化要求（严禁携带 `Set-Cookie`，`Vary` 严格白名单）。
pub fn is_public_cache_response_allowed(response_headers: &[(String, String)]) -> bool {
    for (name, val) in response_headers {
        let lower_name = name.trim().to_ascii_lowercase();
        if lower_name == "set-cookie" || lower_name == "set-cookie2" {
            return false;
        }
        if lower_name == "vary" {
            for token in val.split(',') {
                let norm = token.trim().to_ascii_lowercase();
                if norm.is_empty() {
                    continue;
                }
                if !matches!(
                    norm.as_str(),
                    "accept-encoding" | "origin" | "accept"
                ) {
                    return false;
                }
            }
        }
    }
    true
}

#[derive(Debug, Clone)]
struct MemEntry {
    entry_id: u64,
    committed_epoch: u64,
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

    fn put_with_id(
        &mut self,
        key: &str,
        entry_id: u64,
        committed_epoch: u64,
        url: &str,
        mime_type: &str,
        bytes: &[u8],
    ) {
        if self.max_bytes == 0 || bytes.is_empty() || bytes.len() > self.max_bytes {
            return;
        }
        // 条目身份防同代替换：绝不让更旧或同 id 晚到的冷读覆盖内存中的更新条目。
        if let Some(existing) = self.entries.get(key)
            && existing.committed_epoch == committed_epoch
            && existing.entry_id >= entry_id
        {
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
                entry_id,
                committed_epoch,
                url: url.to_string(),
                mime_type: mime_type.to_string(),
                bytes: bytes.to_vec(),
            },
        );
        self.order.push_back(key.to_string());
    }

    fn clear(&mut self) -> (usize, Vec<String>) {
        let count = self.entries.len();
        let urls = self
            .entries
            .values()
            .map(|e| strip_public_cache_namespace(&e.url).to_string())
            .collect();
        self.entries.clear();
        self.order.clear();
        self.total_bytes = 0;
        (count, urls)
    }

    fn stats(&self) -> (usize, usize) {
        (self.entries.len(), self.total_bytes)
    }
}

#[derive(Debug, Clone)]
struct DiskIndexRecord {
    entry_id: u64,
    committed_epoch: u64,
    created_epoch_ms: u64,
    size_bytes: u64,
    entry_filename: String,
    mime_type: String,
    url: String,
}

fn escape_idx_field(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for ch in raw.chars() {
        match ch {
            '%' => out.push_str("%25"),
            '\n' => out.push_str("%0A"),
            '\r' => out.push_str("%0D"),
            _ => out.push(ch),
        }
    }
    out
}

fn unescape_idx_field(encoded: &str) -> Option<String> {
    let mut out = String::with_capacity(encoded.len());
    let bytes = encoded.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            if i + 2 >= bytes.len() {
                return None;
            }
            match &bytes[i + 1..i + 3] {
                b"25" => out.push('%'),
                b"0A" => out.push('\n'),
                b"0D" => out.push('\r'),
                _ => return None,
            }
            i += 3;
        } else {
            let s = std::str::from_utf8(&bytes[i..]).ok()?;
            let ch = s.chars().next()?;
            out.push(ch);
            i += ch.len_utf8();
        }
    }
    Some(out)
}

impl DiskIndexRecord {
    fn encode(&self) -> String {
        format!(
            "v1\n{}\n{}\n{}\n{}\n{}\n{}\n{}\n",
            self.entry_id,
            self.committed_epoch,
            self.created_epoch_ms,
            self.size_bytes,
            self.entry_filename,
            escape_idx_field(&self.mime_type),
            escape_idx_field(&self.url),
        )
    }

    fn decode(raw: &str) -> Option<Self> {
        let mut lines = raw.lines();
        if lines.next()? != "v1" {
            return None;
        }
        let entry_id: u64 = lines.next()?.parse().ok()?;
        let committed_epoch: u64 = lines.next()?.parse().ok()?;
        let created_epoch_ms: u64 = lines.next()?.parse().ok()?;
        let size_bytes: u64 = lines.next()?.parse().ok()?;
        let entry_filename = lines.next()?.trim().to_string();
        if entry_filename.is_empty()
            || entry_filename.contains(['/', '\\'])
            || !entry_filename.ends_with(".entry")
        {
            return None;
        }
        let mime_type = unescape_idx_field(lines.next()?)?;
        let url = unescape_idx_field(lines.next()?)?;
        Some(Self {
            entry_id,
            committed_epoch,
            created_epoch_ms,
            size_bytes,
            entry_filename,
            mime_type,
            url,
        })
    }
}

#[derive(Debug, Clone)]
struct MediaCacheRouteState {
    committed_epoch: u64,
    clear_generation: u64,
}

impl Default for MediaCacheRouteState {
    fn default() -> Self {
        Self {
            committed_epoch: 1,
            clear_generation: 1,
        }
    }
}

enum DiskWritePolicy {
    UnboundedTestLocal,
    Managed(Arc<WriterCapability>),
    ReadOnlyDegraded,
}

#[derive(Clone, Copy)]
struct DeleteOps<'a> {
    remove_idx: &'a dyn Fn(&Path) -> std::io::Result<()>,
    remove_entry: &'a dyn Fn(&Path) -> std::io::Result<()>,
}

impl<'a> DeleteOps<'a> {
    fn real() -> Self {
        Self {
            remove_idx: &|p| fs::remove_file(p),
            remove_entry: &|p| fs::remove_file(p),
        }
    }
}

/// 轻量级内存磁盘容量与写入计数账本（仅作叶锁短暂持有，严禁在持锁期间执行任何磁盘 I/O）。
#[derive(Debug, Default)]
struct DiskAccounting {
    known_disk_bytes: Option<u64>,
    bytes_written_since_scan: u64,
    writes_since_scan: u64,
    last_scan_at: Option<Instant>,
    mutation_seq: u64,
    clear_seq: u64,
    legacy_cleaned: bool,
}

/// 线程安全的「内存 LRU + 不可变磁盘 `.entry`/`.idx` LRU」双层媒体缓存。
///
/// 统一严格无环锁序：
/// `evict_mutex (0) -> disk_rw (1) -> write_commit_lock (2) -> route_state.read() (3) -> memory (4) -> in_flight_entry_files / disk_accounting (5，叶锁互不嵌套)`；
/// `route_state.write()` 仅短暂独立持有，绝不嵌套获取上述任何锁。
pub struct DiskMediaCache {
    cache_dir: PathBuf,
    run_id: u64,
    max_disk_bytes: AtomicU64,
    route_state: RwLock<MediaCacheRouteState>,
    memory: Mutex<MemoryLru>,
    evict_mutex: Mutex<()>,
    disk_rw: RwLock<()>,
    write_commit_lock: Mutex<()>,
    in_flight_entry_files: Mutex<HashSet<String>>,
    disk_accounting: Mutex<DiskAccounting>,
    next_entry_seq: AtomicU64,
    last_created_ms: AtomicU64,
    write_policy: DiskWritePolicy,
}

impl DiskMediaCache {
    /// 使用指定缓存目录与容量上限创建隔离本地双层缓存（供不涉及共享用户存储租约的单元测试使用）。
    pub fn new(cache_dir: PathBuf, max_mem_bytes: usize, max_disk_bytes: u64) -> Self {
        if let Err(err) = fs::create_dir_all(&cache_dir) {
            tracing::warn!("创建媒体缓存目录失败 ({}): {err}", cache_dir.display());
        }
        Self::build_internal(
            cache_dir,
            max_mem_bytes,
            max_disk_bytes,
            DiskWritePolicy::UnboundedTestLocal,
        )
    }

    /// 绑定活跃 `WriterCapability` 创建受租约与退役闸门门控的共享媒体缓存。
    pub fn with_writer_capability(
        cache_dir: PathBuf,
        max_mem_bytes: usize,
        max_disk_bytes: u64,
        cap: Arc<WriterCapability>,
    ) -> Self {
        if let Some(_permit) = cap.try_begin_write()
            && let Err(err) = fs::create_dir_all(&cache_dir)
        {
            tracing::warn!("创建媒体缓存目录失败 ({}): {err}", cache_dir.display());
        }
        Self::build_internal(
            cache_dir,
            max_mem_bytes,
            max_disk_bytes,
            DiskWritePolicy::Managed(cap),
        )
    }

    /// 创建只读降级媒体缓存（不创建目录，禁止所有磁盘写、访问时间更新、淘汰与删除）。
    pub fn read_only_limits(cache_dir: PathBuf, max_mem_bytes: usize, max_disk_bytes: u64) -> Self {
        Self::build_internal(
            cache_dir,
            max_mem_bytes,
            max_disk_bytes,
            DiskWritePolicy::ReadOnlyDegraded,
        )
    }

    /// 根据进程存储写权限模式构建对应的媒体缓存实例。
    pub fn from_write_mode(
        cache_dir: PathBuf,
        max_mem_bytes: usize,
        max_disk_bytes: u64,
        write_mode: &StorageWriteMode,
    ) -> Self {
        match write_mode {
            StorageWriteMode::ExclusiveWriter(cap) => {
                Self::with_writer_capability(cache_dir, max_mem_bytes, max_disk_bytes, Arc::clone(cap))
            }
            StorageWriteMode::ReadOnlyDegraded { .. } => {
                Self::read_only_limits(cache_dir, max_mem_bytes, max_disk_bytes)
            }
        }
    }

    /// 使用桌面端默认限制（64 MB 内存 + 300 MB 磁盘）创建隔离本地缓存实例。
    pub fn default_limits(cache_dir: PathBuf) -> Self {
        Self::new(cache_dir, DEFAULT_MEM_CACHE_BYTES, DEFAULT_DISK_CACHE_BYTES)
    }

    fn build_internal(
        cache_dir: PathBuf,
        max_mem_bytes: usize,
        max_disk_bytes: u64,
        write_policy: DiskWritePolicy,
    ) -> Self {
        Self {
            cache_dir,
            run_id: next_unique_u64(),
            max_disk_bytes: AtomicU64::new(max_disk_bytes),
            route_state: RwLock::new(MediaCacheRouteState::default()),
            memory: Mutex::new(MemoryLru::new(max_mem_bytes)),
            evict_mutex: Mutex::new(()),
            disk_rw: RwLock::new(()),
            write_commit_lock: Mutex::new(()),
            in_flight_entry_files: Mutex::new(HashSet::new()),
            disk_accounting: Mutex::new(DiskAccounting::default()),
            next_entry_seq: AtomicU64::new(1),
            last_created_ms: AtomicU64::new(0),
            write_policy,
        }
    }

    /// 若当前处于受管控写模式，仅获取一次借用写许可并在闭包内零重入运行；已退役或只读降级返回 `None`。
    fn with_single_disk_write_permit<T>(&self, f: impl FnOnce(Option<&WritePermit<'_>>) -> T) -> Option<T> {
        match &self.write_policy {
            DiskWritePolicy::UnboundedTestLocal => Some(f(None)),
            DiskWritePolicy::ReadOnlyDegraded => None,
            DiskWritePolicy::Managed(cap) => {
                let permit = cap.try_begin_write()?;
                Some(f(Some(&permit)))
            }
        }
    }

    /// 推进已提交路由代次（在切站/路由刷新时调用；不嵌套持任何其他锁）。
    pub fn advance_committed_epoch(&self) -> u64 {
        let mut st = self
            .route_state
            .write()
            .unwrap_or_else(|e| e.into_inner());
        st.committed_epoch = st.committed_epoch.saturating_add(1);
        st.committed_epoch
    }

    pub fn current_committed_epoch(&self) -> u64 {
        self.route_state
            .read()
            .map(|s| s.committed_epoch)
            .unwrap_or(1)
    }

    /// 返回当前磁盘缓存上限（字节）。
    pub fn max_disk_bytes(&self) -> u64 {
        self.max_disk_bytes.load(Ordering::Relaxed)
    }

    /// 热更新磁盘缓存上限并在允许写盘时按 LRU 淘汰旧文件（零重入获取写许可，不阻塞冷读）。
    pub fn set_max_disk_bytes(&self, max_bytes: u64) {
        self.max_disk_bytes.store(max_bytes, Ordering::Relaxed);
        let _ = self.with_single_disk_write_permit(|permit| {
            self.evict_disk_if_needed_with_permit_ops(permit, DeleteOps::real());
        });
    }

    /// 返回当前缓存目录路径。
    pub fn cache_dir(&self) -> &Path {
        &self.cache_dir
    }

    pub fn is_read_only(&self) -> bool {
        matches!(self.write_policy, DiskWritePolicy::ReadOnlyDegraded)
    }

    fn idx_path(&self, key: &str) -> PathBuf {
        self.cache_dir.join(format!("{key}.idx"))
    }

    fn read_idx(&self, idx_path: &Path) -> Option<DiskIndexRecord> {
        let raw = fs::read_to_string(idx_path).ok()?;
        DiskIndexRecord::decode(&raw)
    }

    fn allocate_created_epoch_ms(&self) -> u64 {
        let now_ms = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_millis() as u64)
            .unwrap_or(1);
        loop {
            let prev = self.last_created_ms.load(Ordering::Acquire);
            let next = now_ms.max(prev.saturating_add(1));
            if self
                .last_created_ms
                .compare_exchange(prev, next, Ordering::AcqRel, Ordering::Acquire)
                .is_ok()
            {
                return next;
            }
        }
    }

    /// 按 URL 读取缓存，先查内存 LRU，再持 `disk_rw.read() -> route_state.read() -> memory.lock()` 读盘验证并回填内存。
    pub fn get_cached_bytes(&self, url: &str) -> Option<(String, Vec<u8>)> {
        self.get_cached_bytes_with_hook(url, || {})
    }

    /// 兼容旧名 `get`。
    pub fn get(&self, url: &str) -> Option<(String, Vec<u8>)> {
        self.get_cached_bytes(url)
    }

    fn get_cached_bytes_with_hook(
        &self,
        url: &str,
        after_disk_read_before_mem_fill: impl FnOnce(),
    ) -> Option<(String, Vec<u8>)> {
        let key = hash_url_key(url);
        if let Ok(mut mem) = self.memory.lock()
            && let Some(hit) = mem.get(&key)
        {
            return Some(hit);
        }

        let start_state = self
            .route_state
            .read()
            .map(|s| s.clone())
            .unwrap_or_default();

        // 在测试注入点不持 disk_rw 以允许真实并发清理交错，正常冷读在加锁前先读并加读锁后二次复核！
        let pre_idx = self.read_idx(&self.idx_path(&key))?;
        if pre_idx.url != url {
            return None;
        }
        let entry_path = self.cache_dir.join(&pre_idx.entry_filename);
        let bytes = fs::read(&entry_path).ok()?;
        if bytes.is_empty() || bytes.len() as u64 != pre_idx.size_bytes {
            return None;
        }

        after_disk_read_before_mem_fill();

        let _disk_guard = self.disk_rw.read().ok()?;
        let cur_state = self.route_state.read().ok()?;
        // 防清理复活：若期间发生过清理或磁盘 .idx 已被移除/替换成其他条目，绝不将旧读结果回填内存！
        if cur_state.clear_generation != start_state.clear_generation {
            return None;
        }
        let cur_idx = self.read_idx(&self.idx_path(&key))?;
        if cur_idx.url != url || cur_idx.entry_id != pre_idx.entry_id {
            return None;
        }

        if let Ok(mut mem) = self.memory.lock() {
            mem.put_with_id(
                &key,
                pre_idx.entry_id,
                pre_idx.committed_epoch,
                url,
                &pre_idx.mime_type,
                &bytes,
            );
        }
        Some((pre_idx.mime_type, bytes))
    }

    fn should_trigger_evict_after_put(&self, max_bytes: u64) -> bool {
        let Ok(acc) = self.disk_accounting.lock() else {
            return false;
        };
        if let Some(known) = acc.known_disk_bytes {
            if known > max_bytes {
                return true;
            }
            acc.writes_since_scan >= EVICT_SCAN_WRITE_INTERVAL
                && acc
                    .last_scan_at
                    .is_none_or(|t| t.elapsed() >= EVICT_SCAN_MIN_INTERVAL)
        } else {
            acc.bytes_written_since_scan > max_bytes
                || acc.writes_since_scan >= EVICT_SCAN_WRITE_INTERVAL
        }
    }

    fn finish_disk_accounting_scan(
        &self,
        scan_start_seq: u64,
        scan_start_clear_seq: u64,
        scan_start_written: u64,
        scanned_bytes: u64,
        mark_legacy_cleaned: bool,
    ) {
        let Ok(mut acc) = self.disk_accounting.lock() else {
            return;
        };
        if mark_legacy_cleaned {
            acc.legacy_cleaned = true;
        }
        if acc.clear_seq != scan_start_clear_seq {
            return;
        }
        if acc.mutation_seq == scan_start_seq {
            acc.known_disk_bytes = Some(scanned_bytes);
            acc.bytes_written_since_scan = 0;
            acc.writes_since_scan = 0;
        } else {
            let delta = acc.bytes_written_since_scan.saturating_sub(scan_start_written);
            acc.known_disk_bytes = Some(scanned_bytes.saturating_add(delta));
            acc.bytes_written_since_scan = delta;
            acc.writes_since_scan = 0;
        }
        acc.last_scan_at = Some(Instant::now());
    }

    /// 带响应头合规性（拒 `Set-Cookie`、白名单 `Vary`）与期望路由代次校验的写入接口。
    pub fn put_verified(
        &self,
        url: &str,
        content_type: &str,
        response_headers: &[(String, String)],
        bytes: &[u8],
        expected_epoch: Option<u64>,
    ) -> Result<bool> {
        if bytes.is_empty() || bytes.len() > MAX_CACHEABLE_MEDIA_BYTES {
            return Ok(false);
        }
        if !is_public_cache_response_allowed(response_headers) {
            return Ok(false);
        }

        let key = hash_url_key(url);
        let mime = if content_type.trim().is_empty() {
            "application/octet-stream"
        } else {
            content_type.trim()
        };

        let entry_id = self.next_entry_seq.fetch_add(1, Ordering::AcqRel);
        let commit_epoch = expected_epoch.unwrap_or_else(|| self.current_committed_epoch());

        let wrote_mem = {
            let route_st = self.route_state.read().ok();
            if expected_epoch.is_some_and(|exp| {
                route_st
                    .as_ref()
                    .is_some_and(|st| st.committed_epoch != exp)
            }) {
                false
            } else {
                if let Ok(mut mem) = self.memory.lock() {
                    mem.put_with_id(&key, entry_id, commit_epoch, url, mime, bytes);
                }
                true
            }
        };
        if !wrote_mem {
            return Ok(false);
        }

        if self.max_disk_bytes.load(Ordering::Relaxed) == 0 {
            return Ok(true);
        }

        let mut committed_disk = false;
        let _ = self.with_single_disk_write_permit(|permit| {
            {
                let Ok(_disk_read) = self.disk_rw.read() else {
                    return;
                };
                if let Ok(st) = self.route_state.read()
                    && expected_epoch.is_some_and(|exp| st.committed_epoch != exp)
                {
                    return;
                }
                if fs::create_dir_all(&self.cache_dir).is_err() {
                    return;
                }

                let nonce = self.next_entry_seq.fetch_add(1, Ordering::AcqRel);
                let entry_filename = format!(
                    "{key}.{run:016x}.{epoch}.{nonce:016x}.entry",
                    run = self.run_id,
                    epoch = commit_epoch
                );
                let entry_path = self.cache_dir.join(&entry_filename);

                if let Ok(mut set) = self.in_flight_entry_files.lock() {
                    set.insert(entry_filename.clone());
                }

                // .entry 文件写盘在 write_commit_lock 之外进行，允许不同 URL 并发写入而不阻塞冷读
                let create_res = atomic_create_new_file_same_dir(&entry_path, bytes);
                if create_res.is_ok() {
                    let Ok(_commit_guard) = self.write_commit_lock.lock() else {
                        let _ = fs::remove_file(&entry_path);
                        if let Ok(mut set) = self.in_flight_entry_files.lock() {
                            set.remove(&entry_filename);
                        }
                        return;
                    };

                    let created_epoch_ms = self.allocate_created_epoch_ms();
                    let record = DiskIndexRecord {
                        entry_id,
                        committed_epoch: commit_epoch,
                        created_epoch_ms,
                        size_bytes: bytes.len() as u64,
                        entry_filename: entry_filename.clone(),
                        mime_type: mime.to_string(),
                        url: url.to_string(),
                    };
                    let idx_path = self.idx_path(&key);
                    let prev_idx = self.read_idx(&idx_path);
                    let stale_epoch = self
                        .route_state
                        .read()
                        .ok()
                        .is_some_and(|st| expected_epoch.is_some_and(|exp| st.committed_epoch != exp));
                    let superseded_same_epoch = !stale_epoch
                        && prev_idx.as_ref().is_some_and(|old| {
                            old.committed_epoch == commit_epoch && old.entry_id >= entry_id
                        });

                    if stale_epoch || superseded_same_epoch {
                        let _ = fs::remove_file(&entry_path);
                        if let Ok(mut set) = self.in_flight_entry_files.lock() {
                            set.remove(&entry_filename);
                        }
                    } else if atomic_write_file_same_dir(&idx_path, record.encode().as_bytes())
                        .is_ok()
                    {
                        if let Ok(mut set) = self.in_flight_entry_files.lock() {
                            set.remove(&entry_filename);
                        }
                        let mut removed_old_bytes = 0u64;
                        if let Some(old) = prev_idx
                            && old.entry_filename != entry_filename
                        {
                            let old_path = self.cache_dir.join(&old.entry_filename);
                            let old_len = fs::metadata(&old_path)
                                .map(|m| m.len())
                                .unwrap_or(old.size_bytes);
                            match fs::remove_file(&old_path) {
                                Ok(()) => removed_old_bytes = old_len,
                                Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                                    removed_old_bytes = old_len;
                                }
                                Err(_) => {}
                            }
                        }
                        if let Ok(mut mem) = self.memory.lock() {
                            mem.put_with_id(&key, entry_id, commit_epoch, url, mime, bytes);
                        }
                        let added = bytes.len() as u64;
                        if let Ok(mut acc) = self.disk_accounting.lock() {
                            acc.mutation_seq = acc.mutation_seq.saturating_add(1);
                            acc.writes_since_scan = acc.writes_since_scan.saturating_add(1);
                            acc.bytes_written_since_scan =
                                acc.bytes_written_since_scan.saturating_add(added);
                            if let Some(known) = acc.known_disk_bytes.as_mut() {
                                *known = known
                                    .saturating_sub(removed_old_bytes)
                                    .saturating_add(added);
                            }
                        }
                        committed_disk = true;
                    } else {
                        let _ = fs::remove_file(&entry_path);
                        if let Ok(mut set) = self.in_flight_entry_files.lock() {
                            set.remove(&entry_filename);
                        }
                    }
                } else if let Ok(mut set) = self.in_flight_entry_files.lock() {
                    set.remove(&entry_filename);
                }
            }

            if committed_disk
                && self.should_trigger_evict_after_put(self.max_disk_bytes.load(Ordering::Relaxed))
                && let Ok(_evict_guard) = self.evict_mutex.try_lock()
            {
                self.evict_disk_if_needed_locked(permit, DeleteOps::real(), || {});
            }
        });
        Ok(committed_disk || self.is_read_only())
    }

    /// 写入一条媒体数据至内存与磁盘（兼容便捷入口：无受限响应头与当前路由代次）。
    pub fn put(&self, url: &str, content_type: &str, bytes: &[u8]) {
        let _ = self.put_verified(url, content_type, &[], bytes, None);
    }

    /// 统计当前内存与磁盘缓存占有情况（按 `metadata.len()` 累加 `.entry`/孤儿 `.entry`/遗留 `.bin` 逻辑字节，严格只读且不阻塞冷读）。
    pub fn stats(&self) -> MediaCacheStats {
        let _disk_guard = self.disk_rw.read().ok();
        let (mem_entries, mem_bytes) = self
            .memory
            .lock()
            .map(|m| m.stats())
            .unwrap_or((0, 0));

        let (scan_start_seq, scan_start_clear_seq, scan_start_written) = self
            .disk_accounting
            .lock()
            .map(|acc| (acc.mutation_seq, acc.clear_seq, acc.bytes_written_since_scan))
            .unwrap_or((0, 0, 0));

        let mut disk_entries = 0usize;
        let mut disk_bytes = 0u64;
        let mut avatar_entries = 0usize;
        let mut avatar_bytes = 0u64;
        let mut post_image_entries = 0usize;
        let mut post_image_bytes = 0u64;
        let mut orphan_disk_bytes = 0u64;
        let mut scanned_dir = false;

        let in_flight: HashSet<String> = self
            .in_flight_entry_files
            .lock()
            .map(|s| s.clone())
            .unwrap_or_default();

        if let Ok(read_dir) = fs::read_dir(&self.cache_dir) {
            scanned_dir = true;
            let mut active_entry_files: HashMap<String, DiskIndexRecord> = HashMap::new();
            let mut physical_entries: Vec<(String, u64)> = Vec::new();
            let mut legacy_bins_bytes = 0u64;

            for entry in read_dir.flatten() {
                let path = entry.path();
                let Ok(meta) = entry.metadata() else {
                    continue;
                };
                if !meta.is_file() {
                    continue;
                }
                let ext = path.extension().and_then(|e| e.to_str());
                let Some(fname) = path.file_name().and_then(|n| n.to_str()) else {
                    continue;
                };
                if ext == Some("idx") {
                    if let Some(idx) = self.read_idx(&path) {
                        active_entry_files.insert(idx.entry_filename.clone(), idx);
                    }
                } else if ext == Some("entry") {
                    physical_entries.push((fname.to_string(), meta.len()));
                } else if ext == Some("bin") {
                    legacy_bins_bytes = legacy_bins_bytes.saturating_add(meta.len());
                }
            }

            for (fname, len) in physical_entries {
                if let Some(idx) = active_entry_files.get(&fname) {
                    disk_entries += 1;
                    disk_bytes = disk_bytes.saturating_add(len);
                    if is_avatar_media_url(&idx.url) {
                        avatar_entries += 1;
                        avatar_bytes = avatar_bytes.saturating_add(len);
                    } else {
                        post_image_entries += 1;
                        post_image_bytes = post_image_bytes.saturating_add(len);
                    }
                } else if !in_flight.contains(&fname) {
                    orphan_disk_bytes = orphan_disk_bytes.saturating_add(len);
                    disk_bytes = disk_bytes.saturating_add(len);
                }
            }
            if legacy_bins_bytes > 0 {
                orphan_disk_bytes = orphan_disk_bytes.saturating_add(legacy_bins_bytes);
                disk_bytes = disk_bytes.saturating_add(legacy_bins_bytes);
            }
        }

        if scanned_dir {
            self.finish_disk_accounting_scan(
                scan_start_seq,
                scan_start_clear_seq,
                scan_start_written,
                disk_bytes,
                false,
            );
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
            orphan_disk_bytes,
        }
    }

    fn bump_clear_generation(&self) {
        let mut st = self
            .route_state
            .write()
            .unwrap_or_else(|e| e.into_inner());
        st.clear_generation = st.clear_generation.saturating_add(1);
    }

    /// 只读降级专用：仅清空全部内存缓存，绝不触碰共享磁盘目录。
    pub fn clear_memory_only_all(&self) -> MediaClearReport {
        let (removed_memory_entries, removed_source_urls) = self
            .memory
            .lock()
            .map(|mut m| m.clear())
            .unwrap_or((0, Vec::new()));
        self.bump_clear_generation();
        MediaClearReport {
            removed_disk_entries: 0,
            failed_disk_entries: 0,
            removed_memory_entries,
            freed_bytes: 0,
            removed_source_urls,
            disk_attempted: false,
        }
    }

    /// 只读降级专用：仅按 URL 谓词清空内存缓存，绝不触碰共享磁盘目录。
    pub fn clear_memory_only_by_predicate<F>(&self, mut pred: F) -> MediaClearReport
    where
        F: FnMut(&str) -> bool,
    {
        let (_keys, urls) = self.clear_memory_by_predicate(&mut pred);
        self.bump_clear_generation();
        MediaClearReport {
            removed_disk_entries: 0,
            failed_disk_entries: 0,
            removed_memory_entries: urls.len(),
            freed_bytes: 0,
            removed_source_urls: urls,
            disk_attempted: false,
        }
    }

    /// 清空全部内存与磁盘缓存（返回详细报告；只读降级仅清内存）。
    pub fn clear_all_report(&self) -> Result<MediaClearReport> {
        if self.is_read_only() {
            return Ok(self.clear_memory_only_all());
        }
        match self.with_single_disk_write_permit(|_permit| {
            self.clear_all_disk_report_ops(DeleteOps::real())
        }) {
            Some(res) => res,
            None => Ok(self.clear_memory_only_all()),
        }
    }

    /// 清空全部内存与磁盘缓存条目（磁盘操作受写许可门控，零重入）。
    pub fn clear_all(&self) -> Result<()> {
        self.clear_all_report().map(|_| ())
    }

    /// 在已持外层 `&WritePermit<'_>` 时清空全部内存与磁盘缓存并产出详细报告（只读降级明确拒绝）。
    pub fn clear_all_report_with_permit(&self, _permit: &WritePermit<'_>) -> Result<MediaClearReport> {
        if self.is_read_only() {
            bail!("只读降级模式下禁止执行磁盘缓存清理");
        }
        self.clear_all_disk_report_ops(DeleteOps::real())
    }

    /// 在已持外层 `&WritePermit<'_>` 时清空全部内存与磁盘缓存（不二次获取 `write_gate`）。
    pub fn clear_all_with_permit(&self, permit: &WritePermit<'_>) -> Result<()> {
        self.clear_all_report_with_permit(permit).map(|_| ())
    }

    fn clear_all_disk_report_ops(&self, ops: DeleteOps<'_>) -> Result<MediaClearReport> {
        let mut report = MediaClearReport {
            disk_attempted: true,
            ..Default::default()
        };
        let mut removed_urls = Vec::new();
        {
            let _disk_guard = self.disk_rw.write().ok();
            let _route_read = self.route_state.read().ok();
            if let Ok(mut mem) = self.memory.lock() {
                let (cnt, mem_urls) = mem.clear();
                report.removed_memory_entries = cnt;
                removed_urls.extend(mem_urls);
            }

            if self.cache_dir.exists() {
                let in_flight: HashSet<String> = self
                    .in_flight_entry_files
                    .lock()
                    .map(|s| s.clone())
                    .unwrap_or_default();

                let mut idx_files = Vec::new();
                let mut other_files = Vec::new();
                for entry in fs::read_dir(&self.cache_dir).with_context(|| {
                    format!("读取媒体缓存目录失败: {}", self.cache_dir.display())
                })? {
                    let entry = entry?;
                    let path = entry.path();
                    if !path.is_file() {
                        continue;
                    }
                    let ext = path.extension().and_then(|e| e.to_str());
                    if ext == Some("idx") {
                        idx_files.push(path);
                    } else if let Some(fname) = path.file_name().and_then(|n| n.to_str())
                        && !in_flight.contains(fname)
                        && matches!(ext, Some("entry") | Some("bin") | Some("meta"))
                    {
                        other_files.push(path);
                    }
                }

                let mut handled_entries = HashSet::new();
                for idx_path in idx_files {
                    let parsed = self.read_idx(&idx_path);
                    match (ops.remove_idx)(&idx_path) {
                        Ok(()) => {}
                        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
                        Err(_) => {
                            report.failed_disk_entries += 1;
                            if let Some(rec) = parsed {
                                handled_entries.insert(rec.entry_filename);
                            }
                            continue;
                        }
                    }
                    if let Some(rec) = parsed {
                        handled_entries.insert(rec.entry_filename.clone());
                        let entry_path = self.cache_dir.join(&rec.entry_filename);
                        let actual_len = fs::metadata(&entry_path)
                            .map(|m| m.len())
                            .unwrap_or(rec.size_bytes);
                        match (ops.remove_entry)(&entry_path) {
                            Ok(()) => {
                                report.removed_disk_entries += 1;
                                report.freed_bytes = report.freed_bytes.saturating_add(actual_len);
                                removed_urls
                                    .push(strip_public_cache_namespace(&rec.url).to_string());
                            }
                            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                                report.removed_disk_entries += 1;
                                removed_urls
                                    .push(strip_public_cache_namespace(&rec.url).to_string());
                            }
                            Err(_) => {
                                report.failed_disk_entries += 1;
                            }
                        }
                    }
                }

                for orphan in other_files {
                    if let Some(fname) = orphan.file_name().and_then(|n| n.to_str())
                        && handled_entries.contains(fname)
                    {
                        continue;
                    }
                    let actual_len = fs::metadata(&orphan).map(|m| m.len()).unwrap_or(0);
                    match (ops.remove_entry)(&orphan) {
                        Ok(()) => {
                            report.freed_bytes = report.freed_bytes.saturating_add(actual_len);
                        }
                        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
                        Err(_) => {
                            report.failed_disk_entries += 1;
                        }
                    }
                }
            }

            if let Ok(mut acc) = self.disk_accounting.lock() {
                acc.mutation_seq = acc.mutation_seq.saturating_add(1);
                acc.clear_seq = acc.clear_seq.saturating_add(1);
                acc.writes_since_scan = 0;
                acc.bytes_written_since_scan = 0;
                if report.failed_disk_entries == 0 {
                    acc.known_disk_bytes = Some(0);
                    acc.last_scan_at = Some(Instant::now());
                    acc.legacy_cleaned = true;
                } else {
                    acc.known_disk_bytes = None;
                }
            }
        }
        self.bump_clear_generation();
        removed_urls.sort();
        removed_urls.dedup();
        report.removed_source_urls = removed_urls;
        Ok(report)
    }

    /// 按 URL 谓词分项清理内存与磁盘缓存条目（返回详细清理报告）。
    pub fn clear_by_url_predicate_report<F>(&self, mut pred: F) -> Result<MediaClearReport>
    where
        F: FnMut(&str) -> bool,
    {
        if self.is_read_only() {
            return Ok(self.clear_memory_only_by_predicate(pred));
        }
        let Some(res) = self.with_single_disk_write_permit(|_permit| {
            self.clear_disk_by_predicate_report_ops(&mut pred, DeleteOps::real())
        }) else {
            return Ok(self.clear_memory_only_by_predicate(pred));
        };
        res
    }

    /// 按 URL 谓词分项清理内存与磁盘缓存条目，返回被删除的缓存条目数。
    pub fn clear_by_url_predicate<F>(&self, pred: F) -> Result<usize>
    where
        F: FnMut(&str) -> bool,
    {
        let report = self.clear_by_url_predicate_report(pred)?;
        Ok(report.removed_disk_entries.max(report.removed_memory_entries))
    }

    /// 在已持外层 `&WritePermit<'_>` 时按 URL 谓词分项清理缓存并产出详细报告（只读降级明确拒绝）。
    pub fn clear_by_url_predicate_report_with_permit<F>(
        &self,
        mut pred: F,
        _permit: &WritePermit<'_>,
    ) -> Result<MediaClearReport>
    where
        F: FnMut(&str) -> bool,
    {
        if self.is_read_only() {
            bail!("只读降级模式下禁止执行磁盘缓存清理");
        }
        self.clear_disk_by_predicate_report_ops(&mut pred, DeleteOps::real())
    }

    /// 在已持外层 `&WritePermit<'_>` 时按 URL 谓词分项清理缓存（不二次获取 `write_gate`）。
    pub fn clear_by_url_predicate_with_permit<F>(
        &self,
        pred: F,
        permit: &WritePermit<'_>,
    ) -> Result<usize>
    where
        F: FnMut(&str) -> bool,
    {
        let report = self.clear_by_url_predicate_report_with_permit(pred, permit)?;
        Ok(report.removed_disk_entries.max(report.removed_memory_entries))
    }

    fn clear_memory_by_predicate<F>(&self, pred: &mut F) -> (HashSet<String>, Vec<String>)
    where
        F: FnMut(&str) -> bool,
    {
        let mut removed = HashSet::new();
        let mut removed_urls = Vec::new();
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
                    removed_urls.push(strip_public_cache_namespace(&item.url).to_string());
                }
                mem.order.retain(|k| k != &key);
                removed.insert(key);
            }
        }
        (removed, removed_urls)
    }

    fn clear_disk_by_predicate_report_ops<F>(
        &self,
        pred: &mut F,
        ops: DeleteOps<'_>,
    ) -> Result<MediaClearReport>
    where
        F: FnMut(&str) -> bool,
    {
        let mut report = MediaClearReport {
            disk_attempted: true,
            ..Default::default()
        };
        let mut removed_urls = Vec::new();
        {
            let _disk_guard = self.disk_rw.write().ok();
            let _route_read = self.route_state.read().ok();
            let (_mem_keys, mem_urls) = self.clear_memory_by_predicate(pred);
            report.removed_memory_entries = mem_urls.len();
            removed_urls.extend(mem_urls);

            if self.cache_dir.exists() {
                for entry in fs::read_dir(&self.cache_dir).with_context(|| {
                    format!("读取媒体缓存目录失败: {}", self.cache_dir.display())
                })? {
                    let entry = entry?;
                    let path = entry.path();
                    if path.extension().and_then(|e| e.to_str()) != Some("idx") {
                        continue;
                    }
                    let Some(rec) = self.read_idx(&path) else {
                        continue;
                    };
                    if !pred(&rec.url) {
                        continue;
                    }

                    // 严格先删 .idx：失败立即保留 .entry，绝不产生悬空索引
                    match (ops.remove_idx)(&path) {
                        Ok(()) => {}
                        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
                        Err(_) => {
                            report.failed_disk_entries += 1;
                            continue;
                        }
                    }

                    let entry_path = self.cache_dir.join(&rec.entry_filename);
                    let actual_len = fs::metadata(&entry_path)
                        .map(|m| m.len())
                        .unwrap_or(rec.size_bytes);
                    match (ops.remove_entry)(&entry_path) {
                        Ok(()) => {
                            report.removed_disk_entries += 1;
                            report.freed_bytes = report.freed_bytes.saturating_add(actual_len);
                            removed_urls.push(strip_public_cache_namespace(&rec.url).to_string());
                        }
                        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                            report.removed_disk_entries += 1;
                            removed_urls.push(strip_public_cache_namespace(&rec.url).to_string());
                        }
                        Err(_) => {
                            report.failed_disk_entries += 1;
                        }
                    }
                }
            }

            if let Ok(mut acc) = self.disk_accounting.lock() {
                acc.mutation_seq = acc.mutation_seq.saturating_add(1);
                acc.clear_seq = acc.clear_seq.saturating_add(1);
                if report.failed_disk_entries == 0 {
                    if let Some(known) = acc.known_disk_bytes.as_mut() {
                        *known = known.saturating_sub(report.freed_bytes);
                    }
                } else {
                    acc.known_disk_bytes = None;
                }
            }
        }
        self.bump_clear_generation();
        removed_urls.sort();
        removed_urls.dedup();
        report.removed_source_urls = removed_urls;
        Ok(report)
    }

    fn evict_disk_if_needed_with_permit_ops(&self, permit: Option<&WritePermit<'_>>, ops: DeleteOps<'_>) {
        self.evict_disk_if_needed_with_permit_ops_and_hook(permit, ops, || {});
    }

    fn evict_disk_if_needed_with_permit_ops_and_hook(
        &self,
        permit: Option<&WritePermit<'_>>,
        ops: DeleteOps<'_>,
        before_evict_deletes: impl FnOnce(),
    ) {
        let Ok(_evict_guard) = self.evict_mutex.lock() else {
            return;
        };
        self.evict_disk_if_needed_locked(permit, ops, before_evict_deletes);
    }

    fn evict_disk_if_needed_locked(
        &self,
        _permit: Option<&WritePermit<'_>>,
        ops: DeleteOps<'_>,
        before_evict_deletes: impl FnOnce(),
    ) {
        let max_bytes = self.max_disk_bytes.load(Ordering::Relaxed);
        let (scan_start_seq, scan_start_clear_seq, scan_start_written) = self
            .disk_accounting
            .lock()
            .map(|acc| (acc.mutation_seq, acc.clear_seq, acc.bytes_written_since_scan))
            .unwrap_or((0, 0, 0));

        // 阶段 1：轻量目录体积扫描（仅读 metadata，不打开任何 .idx，且完全不持有 disk_rw 锁）
        let Ok(read_dir) = fs::read_dir(&self.cache_dir) else {
            return;
        };

        let mut idx_paths: Vec<PathBuf> = Vec::new();
        let mut physical_sizes: HashMap<String, u64> = HashMap::new();
        let mut legacy_bin_files: Vec<(PathBuf, u64)> = Vec::new();
        let mut legacy_meta_files: Vec<PathBuf> = Vec::new();
        let mut total_bytes = 0u64;

        for entry in read_dir.flatten() {
            let path = entry.path();
            let Ok(meta) = entry.metadata() else {
                continue;
            };
            if !meta.is_file() {
                continue;
            }
            let ext = path.extension().and_then(|e| e.to_str());
            let Some(fname) = path.file_name().and_then(|n| n.to_str()) else {
                continue;
            };
            if ext == Some("idx") {
                idx_paths.push(path);
            } else if ext == Some("entry") {
                physical_sizes.insert(fname.to_string(), meta.len());
            } else if ext == Some("bin") {
                let len = meta.len();
                total_bytes = total_bytes.saturating_add(len);
                legacy_bin_files.push((path, len));
            } else if ext == Some("meta") {
                legacy_meta_files.push(path);
            }
        }

        let in_flight: HashSet<String> = self
            .in_flight_entry_files
            .lock()
            .map(|s| s.clone())
            .unwrap_or_default();

        for (fname, len) in &physical_sizes {
            if !in_flight.contains(fname) {
                total_bytes = total_bytes.saturating_add(*len);
            }
        }

        // 仅在拥有写许可的维护路径下清理历史遗留 .bin / .meta；只读降级绝不进入本方法
        for (bin_path, len) in legacy_bin_files {
            match (ops.remove_entry)(&bin_path) {
                Ok(()) => total_bytes = total_bytes.saturating_sub(len),
                Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                    total_bytes = total_bytes.saturating_sub(len);
                }
                Err(_) => {}
            }
        }
        for meta_path in legacy_meta_files {
            let _ = (ops.remove_entry)(&meta_path);
        }

        if total_bytes <= max_bytes {
            self.finish_disk_accounting_scan(
                scan_start_seq,
                scan_start_clear_seq,
                scan_start_written,
                total_bytes,
                true,
            );
            return;
        }

        // 阶段 2：仅当总字节超过 max_bytes 时才读取 .idx 并淘汰，读取期间同样不持有 disk_rw
        let target_bytes = (max_bytes.saturating_mul(9)) / 10;
        let mut active_entry_files: HashSet<String> = HashSet::new();
        let mut indexed_records: Vec<(PathBuf, DiskIndexRecord, u64)> =
            Vec::with_capacity(idx_paths.len());

        for idx_path in idx_paths {
            if let Some(rec) = self.read_idx(&idx_path) {
                active_entry_files.insert(rec.entry_filename.clone());
                let size = physical_sizes
                    .get(&rec.entry_filename)
                    .copied()
                    .unwrap_or(0);
                indexed_records.push((idx_path, rec, size));
            }
        }

        let mut orphan_entries: Vec<(String, PathBuf, u64)> = Vec::new();
        for (fname, len) in &physical_sizes {
            if !active_entry_files.contains(fname) && !in_flight.contains(fname) {
                orphan_entries.push((fname.clone(), self.cache_dir.join(fname), *len));
            }
        }

        indexed_records.sort_by_key(|(_, rec, _)| (rec.created_epoch_ms, rec.entry_id));
        before_evict_deletes();

        // 先清理孤儿 .entry（每条仅短暂持共享读锁 + write_commit_lock，绝不阻塞冷读）
        for (fname, orphan_path, len) in orphan_entries {
            if total_bytes <= target_bytes {
                break;
            }
            let Ok(_disk_read) = self.disk_rw.read() else {
                break;
            };
            let Ok(_commit_guard) = self.write_commit_lock.lock() else {
                break;
            };
            if self
                .in_flight_entry_files
                .lock()
                .is_ok_and(|set| set.contains(&fname))
            {
                continue;
            }
            if let Some(key) = fname.split('.').next()
                && !key.is_empty()
                && self
                    .read_idx(&self.idx_path(key))
                    .is_some_and(|cur| cur.entry_filename == fname)
            {
                continue;
            }
            match (ops.remove_entry)(&orphan_path) {
                Ok(()) => total_bytes = total_bytes.saturating_sub(len),
                Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                    total_bytes = total_bytes.saturating_sub(len);
                }
                Err(_) => {}
            }
        }

        for (idx_path, rec, len) in indexed_records {
            if total_bytes <= target_bytes {
                break;
            }
            let Ok(_disk_read) = self.disk_rw.read() else {
                break;
            };
            let Ok(_commit_guard) = self.write_commit_lock.lock() else {
                break;
            };
            let Some(cur_idx) = self.read_idx(&idx_path) else {
                total_bytes = total_bytes.saturating_sub(len);
                continue;
            };
            // 若并发写入刚将该 key 替换为更新条目，跳过不删以免误伤新条目
            if cur_idx.entry_id != rec.entry_id || cur_idx.entry_filename != rec.entry_filename {
                continue;
            }
            // 先删 .idx：失败则保留 .entry 且绝不扣减 total_bytes
            match (ops.remove_idx)(&idx_path) {
                Ok(()) => {}
                Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
                Err(_) => continue,
            }
            let entry_path = self.cache_dir.join(&rec.entry_filename);
            match (ops.remove_entry)(&entry_path) {
                Ok(()) => total_bytes = total_bytes.saturating_sub(len),
                Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                    total_bytes = total_bytes.saturating_sub(len);
                }
                Err(_) => {
                    // .entry 未删除，严禁虚扣 total_bytes
                }
            }
        }

        self.finish_disk_accounting_scan(
            scan_start_seq,
            scan_start_clear_seq,
            scan_start_written,
            total_bytes,
            true,
        );
    }
}

impl MediaCache for DiskMediaCache {
    fn get_cached(&self, url: &str) -> Result<Option<CachedMedia>> {
        let _disk_guard = self.disk_rw.read().ok();
        let key = hash_url_key(url);
        let idx_path = self.idx_path(&key);
        let Some(rec) = self.read_idx(&idx_path) else {
            return Ok(None);
        };
        if rec.url != url {
            return Ok(None);
        }
        let entry_path = self.cache_dir.join(&rec.entry_filename);
        if !entry_path.exists() {
            return Ok(None);
        }
        Ok(Some(CachedMedia {
            url: rec.url,
            mime_type: rec.mime_type,
            local_path: entry_path.to_string_lossy().into_owned(),
        }))
    }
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
    use std::sync::{
        Barrier,
        atomic::AtomicBool,
        mpsc,
    };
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
            assert!(cache.get_cached_bytes(url).is_none());
            assert!(cache
                .put_verified(url, "image/png", &[], &payload, None)
                .unwrap());
            assert_eq!(
                cache.get_cached_bytes(url),
                Some(("image/png".to_string(), payload.clone()))
            );
            assert!(cache.get_cached(url).unwrap().is_some());
        }

        // 重建实例（空内存），仍能从磁盘冷命中并回填内存
        let cold_cache = DiskMediaCache::new(dir.clone(), 1024 * 1024, 1024 * 1024);
        assert_eq!(
            cold_cache.get_cached_bytes(url),
            Some(("image/png".to_string(), payload))
        );
        let stats = cold_cache.stats();
        assert_eq!(stats.mem_entries, 1);
        assert_eq!(stats.disk_entries, 1);
        assert_eq!(stats.orphan_disk_bytes, 0);

        cold_cache.clear_all().unwrap();
        assert_eq!(cold_cache.stats().disk_entries, 0);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn evicts_oldest_disk_entries_when_exceeding_limit() {
        let dir = temp_cache_dir("evict");
        let cache = DiskMediaCache::new(dir.clone(), 128, 30);

        cache.put("https://linux.do/a.png", "image/png", &[1u8; 15]);
        cache.put("https://linux.do/b.png", "image/png", &[2u8; 15]);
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
        cache.put(letter_url, "image/png", &[2u8; 30]);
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

        cache.set_max_disk_bytes(20);
        assert_eq!(cache.max_disk_bytes(), 20);
        assert_eq!(cache.stats().disk_entries, 0);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn avatar_classifier_strips_pub_v1_prefix_and_reports_raw_source_urls() {
        let letter_raw = "https://linux.do/letter_avatar/v4/letter/a/ff0000/96.png";
        let letter_pub = format!("pub:v1:{letter_raw}");
        assert!(is_avatar_media_url(&letter_pub));

        let dir = temp_cache_dir("pub_v1_report");
        let cache = DiskMediaCache::new(dir.clone(), 4096, 1024);
        cache.put(&letter_pub, "image/png", &[9u8; 25]);
        let post_raw = "https://cdn.ldstatic.com/uploads/default/original/1X/pic.png";
        let post_pub = format!("pub:v1:{post_raw}");
        cache.put(&post_pub, "image/png", &[7u8; 30]);

        let report = cache
            .clear_by_url_predicate_report(is_avatar_media_url)
            .unwrap();
        assert!(report.is_full_success());
        assert_eq!(report.removed_disk_entries, 1);
        assert_eq!(report.freed_bytes, 25);
        assert_eq!(report.removed_source_urls, vec![letter_raw.to_string()]);
        assert!(cache.get(&letter_pub).is_none());
        assert!(cache.get(&post_pub).is_some());

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn rejects_set_cookie_and_unsafe_vary_and_handles_idx_vs_entry_delete_failures() {
        let dir = temp_cache_dir("delete_failures");
        let cache = DiskMediaCache::new(dir.clone(), 128, 1024);

        let u_cookie = "https://cdn.linux.do/a.png";
        let u_vary_bad = "https://cdn.linux.do/b.png";
        let u_vary_ok = "https://cdn.linux.do/c.png";
        let u_keep = "https://cdn.linux.do/d.png";

        assert!(!cache
            .put_verified(
                u_cookie,
                "image/png",
                &[("Set-Cookie".to_string(), "_t=secret".to_string())],
                b"123",
                None
            )
            .unwrap());
        assert!(!cache
            .put_verified(
                u_vary_bad,
                "image/png",
                &[("Vary".to_string(), "Accept-Encoding, Cookie".to_string())],
                b"123",
                None
            )
            .unwrap());
        assert!(cache.get(u_cookie).is_none());
        assert!(cache.get(u_vary_bad).is_none());

        assert!(cache
            .put_verified(
                u_vary_ok,
                "image/png",
                &[("Vary".to_string(), "Accept-Encoding".to_string())],
                &[4u8; 20],
                None
            )
            .unwrap());
        assert!(cache
            .put_verified(u_keep, "image/png", &[], &[5u8; 20], None)
            .unwrap());

        // 1. 删除 .idx 失败：必须保留 .entry 绝不产生悬空/丢数据
        let key_c = hash_url_key(u_vary_ok);
        let report_idx_fail = {
            let ops = DeleteOps {
                remove_idx: &|_| Err(std::io::Error::new(std::io::ErrorKind::PermissionDenied, "idx lock")),
                remove_entry: &|p| fs::remove_file(p),
            };
            let mut pred = |u: &str| u == u_vary_ok;
            cache
                .clear_disk_by_predicate_report_ops(&mut pred, ops)
                .unwrap()
        };
        assert_eq!(report_idx_fail.failed_disk_entries, 1);
        assert_eq!(report_idx_fail.removed_disk_entries, 0);
        assert!(cache.idx_path(&key_c).exists());
        assert!(cache.get_cached(u_vary_ok).unwrap().is_some());

        // 2. 先删 .idx 成功但 .entry 删除失败：形成孤儿 .entry，stats.disk_bytes 包含孤儿逻辑字节，
        // 且 evict 不把删败 .entry 扣减预算（仅计入 failed_disk_entries，保留 B 正常）。
        let report_entry_fail = {
            let ops = DeleteOps {
                remove_idx: &|p| fs::remove_file(p),
                remove_entry: &|_| Err(std::io::Error::new(std::io::ErrorKind::PermissionDenied, "entry lock")),
            };
            let mut pred = |u: &str| u == u_vary_ok;
            cache
                .clear_disk_by_predicate_report_ops(&mut pred, ops)
                .unwrap()
        };
        assert_eq!(report_entry_fail.failed_disk_entries, 1);
        assert_eq!(report_entry_fail.removed_disk_entries, 0);
        assert!(!cache.idx_path(&key_c).exists());
        let st = cache.stats();
        assert_eq!(st.disk_entries, 1);
        assert_eq!(st.orphan_disk_bytes, 20);
        assert_eq!(st.disk_bytes, 40, "disk_bytes 应含活跃 20 + 孤儿 20 逻辑字节");
        assert!(cache.get_cached_bytes(u_keep).is_some());

        // 3. 淘汰路径下，若孤儿或首个条目的 .entry 删除失败（模拟权限锁定），绝不虚扣 total_bytes 导致提前停止淘汰后续可删条目
        cache.put("https://cdn.linux.do/e.png", "image/png", &[6u8; 20]);
        cache.max_disk_bytes.store(25, Ordering::Relaxed);
        let key_d = hash_url_key(u_keep);
        let key_e = hash_url_key("https://cdn.linux.do/e.png");
        let evict_ops = DeleteOps {
            remove_idx: &|p| fs::remove_file(p),
            remove_entry: &|p| {
                let s = p.to_string_lossy();
                if s.contains(&key_c) || s.contains(&key_d) {
                    Err(std::io::Error::new(std::io::ErrorKind::PermissionDenied, "entry locked"))
                } else {
                    fs::remove_file(p)
                }
            },
        };
        cache.evict_disk_if_needed_with_permit_ops(None, evict_ops);
        assert!(!cache.idx_path(&key_e).exists(), "因前面 .entry 删败未扣预算，必须继续淘汰直到目标上限或删光可删项");

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn cold_read_does_not_resurrect_cleared_entry_or_overwrite_newer_same_epoch_entry() {
        let dir = temp_cache_dir("cold_read_race");
        let cache = DiskMediaCache::new(dir.clone(), 4096, 4096);
        let url = "https://linux.do/uploads/default/original/1X/race.png";
        cache.put(url, "image/png", b"v1-bytes");

        // 清空内存模拟冷读场景
        cache.memory.lock().unwrap().clear();

        // 在读完 .entry 与拿到回填内存锁之前发生全量清理 -> 冷读必须中止回填，绝不复活
        let res = cache.get_cached_bytes_with_hook(url, || {
            cache.clear_all().unwrap();
        });
        assert!(res.is_none());
        assert!(cache.get_cached_bytes(url).is_none());

        // 同代条目替换防护：v1 写入后再写入 v2，低 entry_id 冷读不得覆盖内存中的 v2
        cache.put(url, "image/png", b"v1-bytes");
        cache.memory.lock().unwrap().clear();
        let res2 = cache.get_cached_bytes_with_hook(url, || {
            cache.put(url, "image/png", b"v2-bytes");
        });
        assert!(res2.is_none(), "已替换为更新条目 id 后旧读结果应失效");
        assert_eq!(
            cache.get_cached_bytes(url),
            Some(("image/png".to_string(), b"v2-bytes".to_vec()))
        );

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn managed_and_read_only_cache_respect_writer_capability_and_retire_non_reentrantly() {
        let root = temp_cache_dir("managed_cap");
        let ro_cache_dir = root.join("ro_media");
        let ro_cache = DiskMediaCache::read_only_limits(ro_cache_dir.clone(), 1024, 1024);
        ro_cache.put("https://linux.do/a.png", "image/png", &[1u8; 16]);
        assert!(!ro_cache_dir.exists(), "ReadOnlyDegraded 禁止创建或写磁盘目录");
        let ro_report = ro_cache.clear_memory_only_all();
        assert!(!ro_report.disk_attempted);
        assert_eq!(ro_report.removed_memory_entries, 1);

        let cap = WriterCapability::try_acquire(&root, Duration::from_millis(10))
            .unwrap()
            .unwrap();
        let cache_dir = root.join("media_cache");
        let cache = DiskMediaCache::with_writer_capability(
            cache_dir.clone(),
            128,
            30,
            Arc::clone(&cap),
        );
        cache.put("pub:v1:https://linux.do/1.png", "image/png", &[1u8; 15]);
        cache.put("pub:v1:https://linux.do/2.png", "image/png", &[2u8; 15]);
        cache.put("pub:v1:https://linux.do/3.png", "image/png", &[3u8; 15]);
        assert!(cache.stats().disk_bytes <= 30);

        let before_retire_entries = cache.stats().disk_entries;
        assert!(before_retire_entries >= 1);

        cap.retire_and_drain();
        cache.put("pub:v1:https://linux.do/4.png", "image/png", &[4u8; 15]);
        assert!(cache
            .get_cached("pub:v1:https://linux.do/4.png")
            .unwrap()
            .is_none());
        cache.set_max_disk_bytes(1);
        assert_eq!(cache.stats().disk_entries, before_retire_entries);
        cache.clear_all().unwrap();
        assert_eq!(cache.stats().disk_entries, before_retire_entries);

        let _ = fs::remove_dir_all(&root);
        thread::yield_now();
    }

    #[test]
    fn cleans_legacy_bin_and_meta_files_in_write_mode_but_never_in_read_only_or_stats() {
        let dir = temp_cache_dir("legacy_cleanup");
        let valid_url = "https://linux.do/user_avatar/linux.do/valid/96/1.png";
        {
            let seed = DiskMediaCache::new(dir.clone(), 1024, 4096);
            seed.put(valid_url, "image/png", &[8u8; 32]);
        }

        let legacy_bin = dir.join("oldhash1.bin");
        let legacy_meta = dir.join("oldhash1.meta");
        fs::write(&legacy_bin, &[5u8; 64]).unwrap();
        fs::write(&legacy_meta, b"{\"url\":\"old\"}").unwrap();

        // 1. 只读降级模式和 stats() 绝不删除遗留 .bin/.meta
        let ro = DiskMediaCache::read_only_limits(dir.clone(), 1024, 4096);
        let st_ro = ro.stats();
        assert_eq!(st_ro.disk_entries, 1);
        assert_eq!(st_ro.orphan_disk_bytes, 64);
        assert!(legacy_bin.exists());
        assert!(legacy_meta.exists());

        ro.put("https://linux.do/ro_ignore.png", "image/png", &[1u8; 16]);
        ro.set_max_disk_bytes(1);
        assert!(legacy_bin.exists(), "ReadOnlyDegraded 禁止清理遗留 .bin");
        assert!(legacy_meta.exists(), "ReadOnlyDegraded 禁止清理遗留 .meta");

        // 2. 写模式下调用 set_max_disk_bytes 即使总容量未超限（阶段 1 快路径）也应清理遗留 .bin/.meta 并保留有效条目
        let rw = DiskMediaCache::new(dir.clone(), 1024, 4096);
        rw.set_max_disk_bytes(4096);
        assert!(!legacy_bin.exists(), "写模式维护扫描应清理历史 .bin");
        assert!(!legacy_meta.exists(), "写模式维护扫描应清理历史 .meta");
        let st_after = rw.stats();
        assert_eq!(st_after.disk_entries, 1);
        assert_eq!(st_after.orphan_disk_bytes, 0);
        assert_eq!(
            rw.get_cached_bytes(valid_url),
            Some(("image/png".to_string(), vec![8u8; 32]))
        );

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn put_accounting_avoids_redundant_eviction_and_evicts_precisely_when_crossing_limit() {
        let dir = temp_cache_dir("accounting_evict");
        let cache = DiskMediaCache::new(dir.clone(), 128, 60);
        // 先建立 0 字节基线
        cache.set_max_disk_bytes(60);
        assert_eq!(cache.disk_accounting.lock().unwrap().known_disk_bytes, Some(0));

        let u1 = "https://linux.do/a1.png";
        let u2 = "https://linux.do/a2.png";
        let u3 = "https://linux.do/a3.png";

        cache.put(u1, "image/png", &[1u8; 25]);
        {
            let acc = cache.disk_accounting.lock().unwrap();
            assert_eq!(acc.known_disk_bytes, Some(25));
            assert_eq!(acc.writes_since_scan, 1);
        }

        // 同 key 替换缩小体积，应精准扣旧增新且不触发全扫
        cache.put(u1, "image/png", &[9u8; 15]);
        {
            let acc = cache.disk_accounting.lock().unwrap();
            assert_eq!(acc.known_disk_bytes, Some(15));
            assert_eq!(acc.writes_since_scan, 2);
        }

        cache.put(u2, "image/png", &[2u8; 30]);
        {
            let acc = cache.disk_accounting.lock().unwrap();
            assert_eq!(acc.known_disk_bytes, Some(45));
            assert_eq!(acc.writes_since_scan, 3);
        }

        // 写入 u3 (25B) 后总计 70B > 60B，应立即触发淘汰至 <= 54B 并刷新 writes_since_scan=0
        cache.put(u3, "image/png", &[3u8; 25]);
        let st = cache.stats();
        assert!(st.disk_bytes <= 60, "超限写入后未即时淘汰: {}", st.disk_bytes);
        assert_eq!(
            cache.disk_accounting.lock().unwrap().known_disk_bytes,
            Some(st.disk_bytes)
        );
        assert!(cache.get_cached(u1).unwrap().is_none());
        assert!(cache.get_cached(u3).unwrap().is_some());

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn concurrent_cold_reads_are_not_blocked_by_in_progress_eviction() {
        let dir = temp_cache_dir("concurrent_cold_read");
        let cache = Arc::new(DiskMediaCache::new(dir.clone(), 128, 100));
        let u_old = "https://linux.do/old.png";
        let u_keep = "https://linux.do/keep.png";

        cache.put(u_old, "image/png", &[1u8; 20]);
        cache.put(u_keep, "image/png", &[2u8; 20]);
        cache.memory.lock().unwrap().clear();
        cache.max_disk_bytes.store(30, Ordering::Relaxed);

        let entered = Arc::new(Barrier::new(2));
        let release = Arc::new(Barrier::new(2));
        let paused_once = Arc::new(AtomicBool::new(false));

        let cache_evict = Arc::clone(&cache);
        let entered_c = Arc::clone(&entered);
        let release_c = Arc::clone(&release);
        let paused_c = Arc::clone(&paused_once);
        let evict_handle = thread::spawn(move || {
            let ops = DeleteOps {
                remove_idx: &|p| fs::remove_file(p),
                remove_entry: &|p| {
                    if paused_c
                        .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
                        .is_ok()
                    {
                        entered_c.wait();
                        release_c.wait();
                    }
                    fs::remove_file(p)
                },
            };
            cache_evict.evict_disk_if_needed_with_permit_ops(None, ops);
        });

        // 等待后台线程停在淘汰删除回调中间
        entered.wait();

        // 在后台淘汰持锁暂停期间并发发起冷读，绝不可阻塞或死锁
        let cache_read = Arc::clone(&cache);
        let (tx, rx) = mpsc::channel();
        thread::spawn(move || {
            let hit = cache_read.get_cached_bytes(u_keep);
            let _ = tx.send(hit);
        });
        let cold_hit = rx
            .recv_timeout(Duration::from_secs(3))
            .expect("冷读被正在进行的淘汰阻塞");
        assert_eq!(cold_hit, Some(("image/png".to_string(), vec![2u8; 20])));

        // 放行淘汰线程并校验最终结果
        release.wait();
        evict_handle.join().unwrap();
        assert!(cache.get_cached(u_old).unwrap().is_none());
        assert!(cache.get_cached(u_keep).unwrap().is_some());

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn eviction_skips_entry_replaced_concurrently_by_newer_put() {
        let dir = temp_cache_dir("evict_skip_replaced");
        let cache = DiskMediaCache::new(dir.clone(), 128, 1024);
        let a_url = "https://linux.do/a_replace.png";
        let b_url = "https://linux.do/b_victim.png";

        cache.put(a_url, "image/png", &[1u8; 20]);
        cache.put(b_url, "image/png", &[2u8; 20]);
        cache.max_disk_bytes.store(35, Ordering::Relaxed);

        let v2_payload = b"new-v2-payload".to_vec();
        cache.evict_disk_if_needed_with_permit_ops_and_hook(None, DeleteOps::real(), || {
            // 在淘汰扫描出旧 a 并准备删档前并发写入同 key 新版本 v2
            cache.put(a_url, "image/png", &v2_payload);
        });

        // 清空内存，强迫从磁盘冷读验证 a_url 的新 v2 磁盘索引与内容未被淘汰误删
        cache.memory.lock().unwrap().clear();
        assert!(cache.get_cached(a_url).unwrap().is_some());
        assert_eq!(
            cache.get_cached_bytes(a_url),
            Some(("image/png".to_string(), v2_payload))
        );
        assert!(cache.get_cached(b_url).unwrap().is_none());

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn put_skips_redundant_eviction_scan_when_eviction_already_in_progress() {
        let dir = temp_cache_dir("put_skip_redundant_evict");
        let cache = Arc::new(DiskMediaCache::new(dir.clone(), 128, 100));
        cache.put("https://linux.do/seed.png", "image/png", &[1u8; 20]);
        cache.max_disk_bytes.store(10, Ordering::Relaxed);

        // 模拟其他线程正在执行淘汰扫描
        let evict_guard = cache.evict_mutex.lock().unwrap();

        let cache_w = Arc::clone(&cache);
        let (tx, rx) = mpsc::channel();
        thread::spawn(move || {
            let res = cache_w.put_verified(
                "https://linux.do/fast_write.png",
                "image/png",
                &[],
                &[7u8; 25],
                None,
            );
            let _ = tx.send(res);
        });

        let put_res = rx
            .recv_timeout(Duration::from_secs(3))
            .expect("put_verified 不应被正在进行的淘汰扫描阻塞")
            .unwrap();
        assert!(put_res);

        cache.memory.lock().unwrap().clear();
        assert_eq!(
            cache.get_cached_bytes("https://linux.do/fast_write.png"),
            Some(("image/png".to_string(), vec![7u8; 25]))
        );

        drop(evict_guard);
        let _ = fs::remove_dir_all(&dir);
    }
}
