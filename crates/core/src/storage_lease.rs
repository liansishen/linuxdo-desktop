//! 用户级存储唯一写者租约、借用式写许可、短事务锁与 WebView2 UDF 三态占用协调。

use std::{
    cell::RefCell,
    collections::HashSet,
    fs::{File, OpenOptions},
    io::ErrorKind,
    path::{Path, PathBuf},
    sync::{
        Arc, RwLock, RwLockReadGuard,
        atomic::{AtomicBool, AtomicU8, Ordering},
    },
    time::{Duration, Instant},
};

use anyhow::{Context, Result, anyhow, bail};
use aws_lc_rs::digest::{SHA256, digest};
use chrono::Utc;
use serde::{Deserialize, Serialize};
use tracing::warn;
use uuid::Uuid;

use crate::{
    paths::{
        udf_registry_dir_in, user_storage_tx_lock_path_in, user_storage_writer_lease_path_in,
    },
    shell::atomic_write_file_same_dir,
};

thread_local! {
    static HELD_USER_STORAGE_TX_LOCKS: RefCell<HashSet<PathBuf>> = RefCell::new(HashSet::new());
}

struct TxReentrancyGuard(PathBuf);

impl Drop for TxReentrancyGuard {
    fn drop(&mut self) {
        HELD_USER_STORAGE_TX_LOCKS.with(|set| {
            set.borrow_mut().remove(&self.0);
        });
    }
}

struct TxLockFileGuard(File);

impl Drop for TxLockFileGuard {
    fn drop(&mut self) {
        let _ = self.0.unlock();
    }
}

/// 在确保父目录已存在的前提下，规范化短事务锁路径作为重入判定键，
/// 确保锁文件首次创建前后的 `canonicalize` 结果一致。
fn normalize_tx_lock_key(path: &Path) -> PathBuf {
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let canon_parent = std::fs::canonicalize(parent).unwrap_or_else(|_| parent.to_path_buf());
    let joined = match path.file_name() {
        Some(name) => canon_parent.join(name),
        None => std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf()),
    };
    #[cfg(target_os = "windows")]
    {
        PathBuf::from(joined.to_string_lossy().to_ascii_lowercase())
    }
    #[cfg(not(target_os = "windows"))]
    {
        joined
    }
}

fn enter_tx_lock_reentrancy_guard(path: &Path) -> Result<TxReentrancyGuard> {
    let key = normalize_tx_lock_key(path);
    let already_held = HELD_USER_STORAGE_TX_LOCKS.with(|set| {
        let mut set = set.borrow_mut();
        if set.contains(&key) {
            true
        } else {
            set.insert(key.clone());
            false
        }
    });
    if already_held {
        bail!(
            "禁止在同一线程重入用户存储短事务锁: {}",
            path.display()
        );
    }
    Ok(TxReentrancyGuard(key))
}

/// 获取用户存储短事务锁等待超时的结构化错误标记。
#[derive(Debug, Clone)]
pub struct UserStorageLockTimeoutError {
    pub lock_path: PathBuf,
    pub timeout: Duration,
}

impl std::fmt::Display for UserStorageLockTimeoutError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "获取用户存储短事务锁超时 ({:?}): {}",
            self.timeout,
            self.lock_path.display()
        )
    }
}

impl std::error::Error for UserStorageLockTimeoutError {}

/// 判断错误是否源于短事务锁等待超时。
pub fn is_user_storage_lock_timeout(err: &anyhow::Error) -> bool {
    err.chain()
        .any(|cause| cause.downcast_ref::<UserStorageLockTimeoutError>().is_some())
}

/// 持有用户稳定目录下长期独占写者文件锁的内核句柄包装器。
///
/// 仅当全进程（包括主应用、WebView2 STA 与在途收尾写线程）持有的全部 `Arc<UserStorageWriterLeaseFile>`
/// 均已释放或进程退出时，操作系统才会收回文件锁。
#[derive(Debug)]
pub struct UserStorageWriterLeaseFile {
    file: File,
    path: PathBuf,
}

impl UserStorageWriterLeaseFile {
    /// 尝试立即以非阻塞方式获取排他写者文件锁；若锁已被占用则返回 `Ok(None)`。
    pub fn try_acquire(lease_path: &Path) -> Result<Option<Arc<Self>>> {
        if let Some(parent) = lease_path.parent()
            && !parent.as_os_str().is_empty()
        {
            std::fs::create_dir_all(parent).with_context(|| {
                format!("创建用户存储租约目录失败: {}", parent.display())
            })?;
        }
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(lease_path)
            .with_context(|| format!("打开用户存储写者租约文件失败: {}", lease_path.display()))?;
        match file.try_lock() {
            Ok(()) => Ok(Some(Arc::new(Self {
                file,
                path: lease_path.to_path_buf(),
            }))),
            Err(std::fs::TryLockError::WouldBlock) => Ok(None),
            Err(std::fs::TryLockError::Error(err)) => Err(err).with_context(|| {
                format!("获取用户存储写者租约文件锁失败: {}", lease_path.display())
            }),
        }
    }

    /// 在有界等待窗口内轮询重试获取排他写者租约。
    pub fn try_acquire_with_retry(
        lease_path: &Path,
        timeout: Duration,
    ) -> Result<Option<Arc<Self>>> {
        let deadline = Instant::now() + timeout;
        loop {
            if let Some(lease) = Self::try_acquire(lease_path)? {
                return Ok(Some(lease));
            }
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return Ok(None);
            }
            std::thread::sleep(remaining.min(Duration::from_millis(15)));
        }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for UserStorageWriterLeaseFile {
    fn drop(&mut self) {
        let _ = self.file.unlock();
    }
}

/// 全局共享用户存储写能力句柄。
///
/// 通过将长期独占写者文件锁句柄与同步 `write_gate` 退役闸门绑定在一起，
/// 确保停机退役之后任何残留异步任务调用 `try_begin_write()` 均无法落盘。
#[derive(Debug)]
pub struct WriterCapability {
    lease_file: Arc<UserStorageWriterLeaseFile>,
    root: PathBuf,
    tx_lock_path: PathBuf,
    udf_registry_dir: PathBuf,
    write_gate: RwLock<bool>,
}

impl WriterCapability {
    /// 基于稳定用户存储根目录尝试获取排他写能力；锁不可用时返回 `Ok(None)`（不回退）。
    pub fn try_acquire(root: &Path, retry_timeout: Duration) -> Result<Option<Arc<Self>>> {
        std::fs::create_dir_all(root).with_context(|| {
            format!("创建稳定用户存储根目录失败: {}", root.display())
        })?;
        let udf_registry_dir = udf_registry_dir_in(root);
        std::fs::create_dir_all(&udf_registry_dir).with_context(|| {
            format!(
                "创建 WebView2 UDF 状态注册表目录失败: {}",
                udf_registry_dir.display()
            )
        })?;

        let lease_path = user_storage_writer_lease_path_in(root);
        let Some(lease_file) =
            UserStorageWriterLeaseFile::try_acquire_with_retry(&lease_path, retry_timeout)?
        else {
            return Ok(None);
        };

        // 初始化阶段预先确保短事务锁文件存在，避免并发首写时重复创建抖动。
        let tx_lock_path = user_storage_tx_lock_path_in(root);
        let _tx_seed = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(&tx_lock_path)
            .with_context(|| {
                format!(
                    "初始化用户存储短事务锁文件失败: {}",
                    tx_lock_path.display()
                )
            })?;

        Ok(Some(Arc::new(Self {
            lease_file,
            root: root.to_path_buf(),
            tx_lock_path,
            udf_registry_dir,
            write_gate: RwLock::new(true),
        })))
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn tx_lock_path(&self) -> &Path {
        &self.tx_lock_path
    }

    pub fn udf_registry_dir(&self) -> &Path {
        &self.udf_registry_dir
    }

    /// 获取一次性借用写许可（持 `write_gate.read()`）；若已退役则返回 `None`。
    pub fn try_begin_write(&self) -> Option<WritePermit<'_>> {
        let guard = match self.write_gate.read() {
            Ok(g) => g,
            Err(poisoned) => poisoned.into_inner(),
        };
        if !*guard {
            return None;
        }
        Some(WritePermit {
            cap: self,
            _gate_guard: guard,
        })
    }

    /// 在 `write_gate.read()` 持锁核验未退役的前提下，为 WebView2 STA 线程克隆一份长期租约强引用。
    pub fn try_acquire_sta_lease(&self) -> Option<StaLeaseHold> {
        let guard = match self.write_gate.read() {
            Ok(g) => g,
            Err(poisoned) => poisoned.into_inner(),
        };
        if !*guard {
            return None;
        }
        Some(StaLeaseHold {
            lease_file: Arc::clone(&self.lease_file),
            tx_lock_path: self.tx_lock_path.clone(),
            udf_registry_dir: self.udf_registry_dir.clone(),
        })
    }

    /// 停机时排他封停全部共享写入口：一旦返回即证明此前在途 Rust 写入均已退出临界区，
    /// 此后所有 `try_begin_write()` 与新 `try_acquire_sta_lease()` 必然返回 `None`。
    pub fn retire_and_drain(&self) {
        let mut guard = match self.write_gate.write() {
            Ok(g) => g,
            Err(poisoned) => poisoned.into_inner(),
        };
        *guard = false;
    }

    pub fn is_retired(&self) -> bool {
        let guard = match self.write_gate.read() {
            Ok(g) => g,
            Err(poisoned) => poisoned.into_inner(),
        };
        !*guard
    }
}

/// 进程级用户存储写权限模式。
#[derive(Debug, Clone)]
pub enum StorageWriteMode {
    ExclusiveWriter(Arc<WriterCapability>),
    ReadOnlyDegraded { reason: String },
}

impl StorageWriteMode {
    pub fn writer_capability(&self) -> Option<&Arc<WriterCapability>> {
        match self {
            Self::ExclusiveWriter(cap) => Some(cap),
            Self::ReadOnlyDegraded { .. } => None,
        }
    }

    pub fn is_read_only_degraded(&self) -> bool {
        matches!(self, Self::ReadOnlyDegraded { .. })
    }

    pub fn reason(&self) -> Option<&str> {
        match self {
            Self::ExclusiveWriter(_) => None,
            Self::ReadOnlyDegraded { reason } => Some(reason.as_str()),
        }
    }

    pub fn try_begin_write(&self) -> Option<WritePermit<'_>> {
        self.writer_capability().and_then(|cap| cap.try_begin_write())
    }
}

/// 单次借用式共享写许可：不可克隆，生命周期严格绑定至当前 `write_gate.read()` 守卫。
///
/// 禁止将 `&WritePermit<'_>` 传递到阻塞网络等待、跨线程调度或 STA 等待之中。
#[derive(Debug)]
pub struct WritePermit<'a> {
    cap: &'a WriterCapability,
    _gate_guard: RwLockReadGuard<'a, bool>,
}

impl<'a> WritePermit<'a> {
    pub fn root(&self) -> &Path {
        self.cap.root()
    }

    pub fn tx_lock_path(&self) -> &Path {
        self.cap.tx_lock_path()
    }

    pub fn udf_registry_dir(&self) -> &Path {
        self.cap.udf_registry_dir()
    }

    /// 在已持有效写许可的前提下，获取用户级短事务锁并执行闭包。
    pub fn with_tx_lock<T>(&self, f: impl FnOnce() -> Result<T>) -> Result<T> {
        with_user_storage_lock_at(self.cap.tx_lock_path(), f)
    }
}

/// 绑定在单个 WebView2 OS STA 线程生命周期上的长期租约持有证。
///
/// 只有当匹配的 `BrowserProcessExited` 到达、完成 `Released` 收尾并退出消息循环后才允许销毁。
#[derive(Debug)]
pub struct StaLeaseHold {
    lease_file: Arc<UserStorageWriterLeaseFile>,
    tx_lock_path: PathBuf,
    udf_registry_dir: PathBuf,
}

impl StaLeaseHold {
    pub fn udf_registry_dir(&self) -> &Path {
        &self.udf_registry_dir
    }

    pub fn tx_lock_path(&self) -> &Path {
        &self.tx_lock_path
    }

    /// 在持活跃 STA 租约下，为严格指定的 `(udf_dir, launch_nonce)` 签发一次性收尾 `Released` 写许可。
    pub fn issue_release_permit(&self, udf_dir: PathBuf, launch_nonce: u64) -> UdfReleasePermit {
        UdfReleasePermit {
            udf_dir,
            registry_dir: self.udf_registry_dir.clone(),
            tx_lock_path: self.tx_lock_path.clone(),
            launch_nonce,
            lease_file: Arc::clone(&self.lease_file),
            consumed: AtomicBool::new(false),
        }
    }
}

/// 一次性最小权限 UDF 收尾写入许可。
///
/// 即使停机 `retire_and_drain()` 已将普通 `write_gate` 置为 `false`，只要本实例仍持有
/// `lease_file` 强引用且匹配 `launch_nonce`，即可将对应 UDF 状态推进为 `Released`。
#[derive(Debug)]
pub struct UdfReleasePermit {
    udf_dir: PathBuf,
    registry_dir: PathBuf,
    tx_lock_path: PathBuf,
    launch_nonce: u64,
    lease_file: Arc<UserStorageWriterLeaseFile>,
    consumed: AtomicBool,
}

impl UdfReleasePermit {
    pub fn udf_dir(&self) -> &Path {
        &self.udf_dir
    }

    pub fn registry_dir(&self) -> &Path {
        &self.registry_dir
    }

    pub fn tx_lock_path(&self) -> &Path {
        &self.tx_lock_path
    }

    pub fn launch_nonce(&self) -> u64 {
        self.launch_nonce
    }

    /// 返回绑定长期 OS 文件锁句柄的强引用计数，仅用于测试验证超时交割语义。
    pub fn lease_strong_count(&self) -> usize {
        Arc::strong_count(&self.lease_file)
    }
}

/// 在用户作用域短事务文件锁内执行短临界区操作（禁止跨网络 IO 或同线程重入）。
pub fn with_user_storage_lock_at<T>(lock_path: &Path, f: impl FnOnce() -> Result<T>) -> Result<T> {
    if let Some(parent) = lock_path.parent()
        && !parent.as_os_str().is_empty()
    {
        std::fs::create_dir_all(parent).with_context(|| {
            format!("创建用户存储事务锁目录失败: {}", parent.display())
        })?;
    }
    let _reentrancy_guard = enter_tx_lock_reentrancy_guard(lock_path)?;
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(lock_path)
        .with_context(|| format!("打开用户存储短事务锁失败: {}", lock_path.display()))?;
    file.lock()
        .with_context(|| format!("锁定用户存储短事务锁失败: {}", lock_path.display()))?;
    let _lock_guard = TxLockFileGuard(file);
    f()
}

/// 在有界超时预算内以 `File::try_lock` 短退避轮询获取用户级短事务锁，绝不无限阻塞。
pub fn with_user_storage_lock_timeout_at<T>(
    lock_path: &Path,
    timeout: Duration,
    f: impl FnOnce() -> Result<T>,
) -> Result<T> {
    if let Some(parent) = lock_path.parent()
        && !parent.as_os_str().is_empty()
    {
        std::fs::create_dir_all(parent).with_context(|| {
            format!("创建用户存储事务锁目录失败: {}", parent.display())
        })?;
    }
    let _reentrancy_guard = enter_tx_lock_reentrancy_guard(lock_path)?;
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(lock_path)
        .with_context(|| format!("打开用户存储短事务锁失败: {}", lock_path.display()))?;
    let deadline = Instant::now() + timeout;
    loop {
        match file.try_lock() {
            Ok(()) => {
                let _lock_guard = TxLockFileGuard(file);
                return f();
            }
            Err(std::fs::TryLockError::WouldBlock) => {
                let remaining = deadline.saturating_duration_since(Instant::now());
                if remaining.is_zero() {
                    return Err(UserStorageLockTimeoutError {
                        lock_path: lock_path.to_path_buf(),
                        timeout,
                    }
                    .into());
                }
                std::thread::sleep(remaining.min(Duration::from_millis(5)));
            }
            Err(std::fs::TryLockError::Error(err)) => {
                return Err(err).with_context(|| {
                    format!("轮询获取用户存储短事务锁失败: {}", lock_path.display())
                });
            }
        }
    }
}

/// 仅打开既有短事务锁文件并获取共享读锁（绝不调用 `create_dir_all` 或 `.create(true)`），
/// 用于只读降级路径与写者独占 `try_lock()` 真正互斥。
pub fn with_existing_user_storage_lock_timeout_at<T>(
    lock_path: &Path,
    timeout: Duration,
    f: impl FnOnce() -> Result<T>,
) -> Result<T> {
    let _reentrancy_guard = enter_tx_lock_reentrancy_guard(lock_path)?;
    let file = OpenOptions::new()
        .read(true)
        .open(lock_path)
        .with_context(|| format!("只读打开既有用户存储短事务锁失败: {}", lock_path.display()))?;
    let deadline = Instant::now() + timeout;
    loop {
        match file.try_lock_shared() {
            Ok(()) => {
                let _lock_guard = TxLockFileGuard(file);
                return f();
            }
            Err(std::fs::TryLockError::WouldBlock) => {
                let remaining = deadline.saturating_duration_since(Instant::now());
                if remaining.is_zero() {
                    return Err(UserStorageLockTimeoutError {
                        lock_path: lock_path.to_path_buf(),
                        timeout,
                    }
                    .into());
                }
                std::thread::sleep(remaining.min(Duration::from_millis(5)));
            }
            Err(std::fs::TryLockError::Error(err)) => {
                return Err(err).with_context(|| {
                    format!("轮询获取只读共享短事务锁失败: {}", lock_path.display())
                });
            }
        }
    }
}

/// 计算任意字节切片的原生 32 字节 SHA-256 摘要（基于 `aws-lc-rs`）。
pub fn sha256_digest(bytes: &[u8]) -> [u8; 32] {
    let d = digest(&SHA256, bytes);
    let mut out = [0u8; 32];
    out.copy_from_slice(d.as_ref());
    out
}

/// 计算任意字节切片的小写 SHA-256 十六进制摘要（基于 `aws-lc-rs`）。
pub fn sha256_hex(bytes: &[u8]) -> String {
    let d = sha256_digest(bytes);
    let mut out = String::with_capacity(d.len() * 2);
    for b in d {
        use std::fmt::Write as _;
        let _ = write!(&mut out, "{b:02x}");
    }
    out
}

fn normalize_udf_dir_str(udf_dir: &Path) -> String {
    let raw = udf_dir.to_string_lossy();
    let trimmed = raw.trim_end_matches(['\\', '/']);
    #[cfg(target_os = "windows")]
    {
        trimmed.to_ascii_lowercase()
    }
    #[cfg(not(target_os = "windows"))]
    {
        trimmed.to_string()
    }
}

/// 计算指定 `udf_dir` 在状态注册表目录中的对应元文件路径。
pub fn udf_record_path_in(registry_dir: &Path, udf_dir: &Path) -> PathBuf {
    let normalized = normalize_udf_dir_str(udf_dir);
    let digest = sha256_hex(normalized.as_bytes());
    registry_dir.join(format!("udf_{}.json", &digest[..24]))
}

/// WebView2 UDF 目录的三态持久化占用记录。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum UdfRecordState {
    Opening {
        created_at_ms: i64,
    },
    Running {
        browser_pid: u32,
        browser_start_time_filetime: Option<u64>,
    },
    Released {
        released_at_ms: i64,
    },
}

/// 磁盘上持久保存的单个 WebView2 UDF 占用记录。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UdfRecord {
    pub version: u32,
    pub udf_dir: String,
    pub launch_nonce: u64,
    #[serde(flatten)]
    pub status: UdfRecordState,
}

/// 接管与清理共享 UDF 目录时的判定结论。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UdfTakeoverStatus {
    /// 目录尚未创建，或明确存在匹配该目录的可验证 `Released` 记录。
    CleanReusable,
    /// 处于 `Opening`、`Running`、元数据缺失但目录已存在、或元文件损坏，必须 fail-closed 跳过清理并分配物理不重叠新目录。
    Unknown { reason: String },
}

impl UdfTakeoverStatus {
    pub fn is_reusable(&self) -> bool {
        matches!(self, Self::CleanReusable)
    }
}

/// 读取指定 UDF 目录的持久化记录（若元文件不存在则返回 `Ok(None)`）。
pub fn read_udf_record(registry_dir: &Path, udf_dir: &Path) -> Result<Option<UdfRecord>> {
    let path = udf_record_path_in(registry_dir, udf_dir);
    if !path.exists() {
        return Ok(None);
    }
    let raw = std::fs::read_to_string(&path)
        .with_context(|| format!("读取 UDF 状态文件失败: {}", path.display()))?;
    let parsed: UdfRecord = serde_json::from_str(&raw)
        .with_context(|| format!("解析 UDF 状态文件失败: {}", path.display()))?;
    Ok(Some(parsed))
}

/// 按 fail-closed 原则评估指定 UDF 目录当前是否可安全复用或清理。
pub fn classify_udf_dir_for_takeover(registry_dir: &Path, udf_dir: &Path) -> UdfTakeoverStatus {
    let record_path = udf_record_path_in(registry_dir, udf_dir);
    let expected_norm = normalize_udf_dir_str(udf_dir);
    match std::fs::read_to_string(&record_path) {
        Ok(raw) => match serde_json::from_str::<UdfRecord>(&raw) {
            Ok(rec) => {
                if rec.version != 1 {
                    return UdfTakeoverStatus::Unknown {
                        reason: format!("UDF 记录版本不受支持: {}", rec.version),
                    };
                }
                if normalize_udf_dir_str(Path::new(&rec.udf_dir)) != expected_norm {
                    return UdfTakeoverStatus::Unknown {
                        reason: "UDF 状态记录中的目录与目标目录不一致".to_string(),
                    };
                }
                match rec.status {
                    UdfRecordState::Released { .. } => UdfTakeoverStatus::CleanReusable,
                    UdfRecordState::Opening { .. } => UdfTakeoverStatus::Unknown {
                        reason: "UDF 仍处于 Opening 状态，尚无 Runtime 释放证明".to_string(),
                    },
                    UdfRecordState::Running { browser_pid, .. } => UdfTakeoverStatus::Unknown {
                        reason: format!(
                            "UDF 仍处于 Running 状态 (browser_pid={browser_pid})，缺少 BrowserProcessExited 释放证明"
                        ),
                    },
                }
            }
            Err(err) => UdfTakeoverStatus::Unknown {
                reason: format!("UDF 状态文件解析失败，按 Unknown 隔离: {err}"),
            },
        },
        Err(err) if err.kind() == ErrorKind::NotFound => {
            if udf_dir.exists() {
                UdfTakeoverStatus::Unknown {
                    reason: "UDF 目录物理已存在但缺少三态状态文件（可能来自旧版本或强杀窗口）"
                        .to_string(),
                }
            } else {
                UdfTakeoverStatus::CleanReusable
            }
        }
        Err(err) => UdfTakeoverStatus::Unknown {
            reason: format!("读取 UDF 状态文件失败，按 Unknown 隔离: {err}"),
        },
    }
}

/// 若首选 UDF 目录不可安全复用（`Unknown`），分配一个物理完全不重叠的新 sibling 目录。
pub fn allocate_non_overlapping_udf_dir(base_udf_dir: &Path, registry_dir: &Path) -> PathBuf {
    if classify_udf_dir_for_takeover(registry_dir, base_udf_dir).is_reusable() {
        return base_udf_dir.to_path_buf();
    }
    let parent = base_udf_dir
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let stem = base_udf_dir
        .file_name()
        .and_then(|s| s.to_str())
        .filter(|s| !s.is_empty())
        .unwrap_or("webview2");
    loop {
        let candidate = parent.join(format!("{stem}_iso_{}", Uuid::new_v4().simple()));
        if !candidate.exists()
            && !udf_record_path_in(registry_dir, &candidate).exists()
        {
            return candidate;
        }
    }
}

/// 生成单次 WebView2 启动用的随机非零 `launch_nonce`。
pub fn next_udf_launch_nonce() -> u64 {
    let bytes = *Uuid::new_v4().as_bytes();
    let v = u64::from_le_bytes(bytes[0..8].try_into().unwrap_or([1; 8]));
    if v == 0 { 1 } else { v }
}

fn write_udf_record_atomic(registry_dir: &Path, record: &UdfRecord) -> Result<()> {
    let path = udf_record_path_in(registry_dir, Path::new(&record.udf_dir));
    let json = serde_json::to_string(record).context("序列化 UDF 状态记录失败")?;
    atomic_write_file_same_dir(&path, json.as_bytes())
}

/// 在发起 `CreateCoreWebView2EnvironmentWithOptions` 前写入 `Opening` 占位记录（持 `WritePermit` + 短事务锁）。
pub fn write_udf_opening_with_permit(
    permit: &WritePermit<'_>,
    udf_dir: &Path,
    launch_nonce: u64,
) -> Result<()> {
    permit.with_tx_lock(|| {
        let record = UdfRecord {
            version: 1,
            udf_dir: udf_dir.to_string_lossy().into_owned(),
            launch_nonce,
            status: UdfRecordState::Opening {
                created_at_ms: Utc::now().timestamp_millis(),
            },
        };
        write_udf_record_atomic(permit.udf_registry_dir(), &record)
    })
}

/// 在取得 `ICoreWebView2::BrowserProcessId()` 后，仅当盘上记录仍匹配 `launch_nonce` 时推进至 `Running`。
pub fn update_udf_running_with_permit(
    permit: &WritePermit<'_>,
    udf_dir: &Path,
    launch_nonce: u64,
    browser_pid: u32,
    browser_start_time_filetime: Option<u64>,
) -> Result<()> {
    permit.with_tx_lock(|| {
        let registry_dir = permit.udf_registry_dir();
        if let Some(existing) = read_udf_record(registry_dir, udf_dir)?
            && existing.launch_nonce != launch_nonce
        {
            bail!(
                "UDF 状态记录 launch_nonce 已变更 (expected={launch_nonce}, actual={})，拒绝推进至 Running",
                existing.launch_nonce
            );
        }
        let record = UdfRecord {
            version: 1,
            udf_dir: udf_dir.to_string_lossy().into_owned(),
            launch_nonce,
            status: UdfRecordState::Running {
                browser_pid,
                browser_start_time_filetime,
            },
        };
        write_udf_record_atomic(registry_dir, &record)
    })
}

/// `UdfReleaseTicket` 的精确 5 态常量。
pub const UDF_TICKET_QUEUED: u8 = 0;
pub const UDF_TICKET_PREPARING: u8 = 1;
pub const UDF_TICKET_WRITING: u8 = 2;
pub const UDF_TICKET_DONE: u8 = 3;
pub const UDF_TICKET_CANCELLED: u8 = 4;

/// Phase B `Released` 收尾写票据：严格执行 `Queued -> Preparing -> Writing -> Done`
/// 与 `deadline` 到期 `Queued/Preparing -> Cancelled` 的双向原子抢占。
#[derive(Debug)]
pub struct UdfReleaseTicket {
    pub sta_instance_id: u64,
    pub launch_nonce: u64,
    pub deadline: Instant,
    state: AtomicU8,
}

impl UdfReleaseTicket {
    pub fn new(sta_instance_id: u64, launch_nonce: u64, deadline: Instant) -> Arc<Self> {
        Arc::new(Self {
            sta_instance_id,
            launch_nonce,
            deadline,
            state: AtomicU8::new(UDF_TICKET_QUEUED),
        })
    }

    pub fn state_code(&self) -> u8 {
        self.state.load(Ordering::Acquire)
    }

    pub fn is_terminal(&self) -> bool {
        matches!(
            self.state.load(Ordering::Acquire),
            UDF_TICKET_DONE | UDF_TICKET_CANCELLED
        )
    }

    pub fn is_done(&self) -> bool {
        self.state.load(Ordering::Acquire) == UDF_TICKET_DONE
    }

    pub fn is_cancelled(&self) -> bool {
        self.state.load(Ordering::Acquire) == UDF_TICKET_CANCELLED
    }

    /// worker 第一步：在尚未越过 `deadline` 时尝试从 `Queued(0)` 抢占为可撤销的 `Preparing(1)`。
    /// 若已达/超过 `deadline` 则将未终结的 `Queued` 推进为 `Cancelled(4)` 并返回 `false`。
    pub fn try_enter_preparing(&self) -> bool {
        if Instant::now() >= self.deadline {
            let _ = self.cancel_by_sta_deadline();
            return false;
        }
        self.state
            .compare_exchange(
                UDF_TICKET_QUEUED,
                UDF_TICKET_PREPARING,
                Ordering::AcqRel,
                Ordering::Acquire,
            )
            .is_ok()
    }

    /// worker 最终提交点：紧随 `Preparing(1) -> Writing(2)` CAS 成功之后立刻再采一次 `Instant::now()`，
    /// 仅当两步均成立且时钟仍严格 `< deadline` 时返回 `true` 授予单次首次写盘权；
    /// 若 CAS 成功但采得时钟已 `>= deadline`，立刻置回未写入终态 `Cancelled(4)` 并返回 `false`（物理零首次写盘）。
    pub fn try_enter_writing(&self) -> bool {
        if self
            .state
            .compare_exchange(
                UDF_TICKET_PREPARING,
                UDF_TICKET_WRITING,
                Ordering::AcqRel,
                Ordering::Acquire,
            )
            .is_err()
        {
            return false;
        }
        if Instant::now() >= self.deadline {
            self.state.store(UDF_TICKET_CANCELLED, Ordering::Release);
            return false;
        }
        true
    }

    /// 当处于 `Preparing(1)` 因锁超时、nonce 不匹配或读取异常未进入写盘阶段时，将票据设为未写入终态 `Cancelled(4)`。
    pub fn cancel_from_preparing_unwritten(&self) {
        let mut cur = self.state.load(Ordering::Acquire);
        loop {
            match cur {
                UDF_TICKET_QUEUED | UDF_TICKET_PREPARING => {
                    match self.state.compare_exchange_weak(
                        cur,
                        UDF_TICKET_CANCELLED,
                        Ordering::AcqRel,
                        Ordering::Acquire,
                    ) {
                        Ok(_) => return,
                        Err(next) => cur = next,
                    }
                }
                _ => return,
            }
        }
    }

    /// 写入完成或已进入写盘后明确结束（含写失败保留原记录作 `Unknown`）时置为 `Done(3)`。
    pub fn mark_done(&self) {
        self.state.store(UDF_TICKET_DONE, Ordering::Release);
    }

    /// STA 抵达截止时间或退出 Phase B 等待循环时调用：仅当状态仍为 `Queued(0)` 或 `Preparing(1)`
    /// 时原子取消为 `Cancelled(4)`；若已进入 `Writing(2)` 或已为 `Done(3)` 则保持不改。
    pub fn cancel_by_sta_deadline(&self) -> bool {
        let mut cur = self.state.load(Ordering::Acquire);
        loop {
            match cur {
                UDF_TICKET_QUEUED | UDF_TICKET_PREPARING => {
                    match self.state.compare_exchange_weak(
                        cur,
                        UDF_TICKET_CANCELLED,
                        Ordering::AcqRel,
                        Ordering::Acquire,
                    ) {
                        Ok(_) => return true,
                        Err(next) => cur = next,
                    }
                }
                _ => return false,
            }
        }
    }
}

/// Phase B 收尾写 worker 执行结果，便于日志观测与白盒测试校验。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UdfReleaseWorkerOutcome {
    AlreadyConsumed,
    CancelledBeforeLock,
    LockTimeoutOrError(String),
    NonceMismatchOrMissing,
    CancelledBeforeFirstWrite,
    ReleasedPersisted,
    WriteFailedKeptUnknown(String),
}

/// 供白盒断点测试注入的挂起/错误控制点（默认 `Noop` 对生产零开销）。
pub trait UdfReleaseTestHooks {
    fn after_nonce_verified_before_writing_cas(&mut self) {}
    fn write_released_record(
        &mut self,
        registry_dir: &Path,
        record: &UdfRecord,
    ) -> Result<()> {
        write_udf_record_atomic(registry_dir, record)
    }
}

/// 生产环境默认使用的无干预测试钩子实现。
#[derive(Debug, Default)]
pub struct DefaultUdfReleaseHooks;

impl UdfReleaseTestHooks for DefaultUdfReleaseHooks {}

/// 执行完整的 Phase B `Released` 收尾写协议，并在置完终态后调用 `on_terminal_before_signal`（例如 `SetEvent`）。
pub fn run_udf_release_worker(
    permit: UdfReleasePermit,
    ticket: &UdfReleaseTicket,
    on_terminal: impl FnOnce(),
) -> UdfReleaseWorkerOutcome {
    let mut hooks = DefaultUdfReleaseHooks;
    run_udf_release_worker_with_hooks(permit, ticket, &mut hooks, on_terminal)
}

/// 带可控写入钩子的 Phase B `Released` 收尾写核心实现。
pub fn run_udf_release_worker_with_hooks(
    permit: UdfReleasePermit,
    ticket: &UdfReleaseTicket,
    hooks: &mut dyn UdfReleaseTestHooks,
    on_terminal: impl FnOnce(),
) -> UdfReleaseWorkerOutcome {
    let outcome = execute_udf_release_inner(&permit, ticket, hooks);
    // 严格遵守：必须先推进 ticket 到终态（Done / Cancelled）再触发 SetEvent，随后才释放 permit 中的租约。
    on_terminal();
    drop(permit);
    outcome
}

fn execute_udf_release_inner(
    permit: &UdfReleasePermit,
    ticket: &UdfReleaseTicket,
    hooks: &mut dyn UdfReleaseTestHooks,
) -> UdfReleaseWorkerOutcome {
    if permit.consumed.swap(true, Ordering::AcqRel) {
        ticket.cancel_from_preparing_unwritten();
        return UdfReleaseWorkerOutcome::AlreadyConsumed;
    }

    if !ticket.try_enter_preparing() {
        return UdfReleaseWorkerOutcome::CancelledBeforeLock;
    }

    let remaining = ticket.deadline.saturating_duration_since(Instant::now());
    if remaining.is_zero() {
        ticket.cancel_from_preparing_unwritten();
        return UdfReleaseWorkerOutcome::CancelledBeforeLock;
    }

    let lock_result = with_user_storage_lock_timeout_at(&permit.tx_lock_path, remaining, || {
        let existing = read_udf_record(&permit.registry_dir, &permit.udf_dir)?;
        let Some(rec) = existing else {
            ticket.cancel_from_preparing_unwritten();
            return Ok(UdfReleaseWorkerOutcome::NonceMismatchOrMissing);
        };
        if rec.launch_nonce != permit.launch_nonce {
            ticket.cancel_from_preparing_unwritten();
            return Ok(UdfReleaseWorkerOutcome::NonceMismatchOrMissing);
        }

        hooks.after_nonce_verified_before_writing_cas();

        if !ticket.try_enter_writing() {
            return Ok(UdfReleaseWorkerOutcome::CancelledBeforeFirstWrite);
        }

        let released_record = UdfRecord {
            version: 1,
            udf_dir: permit.udf_dir.to_string_lossy().into_owned(),
            launch_nonce: permit.launch_nonce,
            status: UdfRecordState::Released {
                released_at_ms: Utc::now().timestamp_millis(),
            },
        };

        let first_attempt = hooks.write_released_record(&permit.registry_dir, &released_record);
        let final_attempt = match first_attempt {
            Ok(()) => Ok(()),
            Err(first_err) => {
                // V16 严格约束：首次写出错绝不直接依赖当前 Writing 态重试，必须再次独立核验 Instant::now() < deadline。
                if Instant::now() < ticket.deadline {
                    hooks.write_released_record(&permit.registry_dir, &released_record)
                } else {
                    Err(first_err)
                }
            }
        };

        let result = match final_attempt {
            Ok(()) => UdfReleaseWorkerOutcome::ReleasedPersisted,
            Err(err) => {
                warn!(
                    udf_dir = %permit.udf_dir.display(),
                    launch_nonce = permit.launch_nonce,
                    error = %err,
                    "写入 WebView2 UDF Released 状态失败，保留原状态记录供后续进程按 Unknown 隔离"
                );
                UdfReleaseWorkerOutcome::WriteFailedKeptUnknown(err.to_string())
            }
        };
        ticket.mark_done();
        Ok(result)
    });

    match lock_result {
        Ok(outcome) => outcome,
        Err(err) => {
            ticket.cancel_from_preparing_unwritten();
            let detail = if is_user_storage_lock_timeout(&err) {
                err.to_string()
            } else {
                anyhow!("UDF Released 收尾读盘失败: {err}").to_string()
            };
            warn!(
                udf_dir = %permit.udf_dir.display(),
                launch_nonce = permit.launch_nonce,
                error = %detail,
                "UDF Released 收尾阶段未能完成加锁或读盘校验"
            );
            UdfReleaseWorkerOutcome::LockTimeoutOrError(detail)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{
        Barrier,
        atomic::AtomicUsize,
    };

    struct TempDirGuard(PathBuf);
    impl TempDirGuard {
        fn new(prefix: &str) -> Self {
            let dir = std::env::temp_dir().join(format!("{prefix}_{}", Uuid::new_v4().simple()));
            std::fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }
        fn path(&self) -> &Path {
            &self.0
        }
    }
    impl Drop for TempDirGuard {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn writer_lease_rejects_second_holder_until_dropped() {
        let tmp = TempDirGuard::new("lease_excl");
        let cap1 = WriterCapability::try_acquire(tmp.path(), Duration::from_millis(10))
            .unwrap()
            .expect("首个 writer 应获取租约");
        assert!(cap1.tx_lock_path().exists());

        let second = WriterCapability::try_acquire(tmp.path(), Duration::from_millis(30)).unwrap();
        assert!(second.is_none(), "租约尚被持有时第二实例必须拿不到租约");

        // 即使主 capability 准备退役，只要 STA 仍持有一份 StaLeaseHold，内核锁依然不可抢占。
        let sta_hold = cap1.try_acquire_sta_lease().expect("活跃期应能签发 STA 租约");
        cap1.retire_and_drain();
        assert!(cap1.try_begin_write().is_none());
        assert!(cap1.try_acquire_sta_lease().is_none());
        drop(cap1);

        let third = WriterCapability::try_acquire(tmp.path(), Duration::from_millis(30)).unwrap();
        assert!(
            third.is_none(),
            "挂起 STA 仍持 StaLeaseHold 时租约不得提前交出"
        );

        drop(sta_hold);
        let fourth = WriterCapability::try_acquire(tmp.path(), Duration::from_millis(30))
            .unwrap()
            .expect("最后一份租约释放后应允许继任 writer 获取");
        assert!(!fourth.is_retired());
    }

    #[test]
    fn tx_lock_timeout_and_reentrancy_are_enforced() {
        let tmp = TempDirGuard::new("tx_lock");
        let lock_path = tmp.path().join("user_storage_tx.lock");

        // 同线程重入禁止
        with_user_storage_lock_at(&lock_path, || {
            let reenter = with_user_storage_lock_at(&lock_path, || Ok(()));
            assert!(reenter.is_err());
            Ok(())
        })
        .unwrap();

        // 跨线程占用导致 timeout 精确报错
        let entered = Arc::new(Barrier::new(2));
        let release = Arc::new(Barrier::new(2));
        let lock_bg = lock_path.clone();
        let entered_bg = Arc::clone(&entered);
        let release_bg = Arc::clone(&release);
        let handle = std::thread::spawn(move || {
            with_user_storage_lock_at(&lock_bg, || {
                entered_bg.wait();
                release_bg.wait();
                Ok(())
            })
            .unwrap();
        });

        entered.wait();
        let err = with_user_storage_lock_timeout_at(
            &lock_path,
            Duration::from_millis(40),
            || Ok(()),
        )
        .unwrap_err();
        assert!(is_user_storage_lock_timeout(&err));
        release.wait();
        handle.join().unwrap();
    }

    #[test]
    fn udf_takeover_classification_is_strictly_fail_closed() {
        let tmp = TempDirGuard::new("udf_state");
        let cap = WriterCapability::try_acquire(tmp.path(), Duration::from_millis(10))
            .unwrap()
            .unwrap();
        let udf_dir = tmp.path().join("webview2");

        // 未创建且无记录 -> CleanReusable
        assert!(classify_udf_dir_for_takeover(cap.udf_registry_dir(), &udf_dir).is_reusable());

        // 目录物理已存在但无记录（旧版本/强杀）-> Unknown，分配物理不重叠目录
        std::fs::create_dir_all(&udf_dir).unwrap();
        assert!(!classify_udf_dir_for_takeover(cap.udf_registry_dir(), &udf_dir).is_reusable());
        let isolated = allocate_non_overlapping_udf_dir(&udf_dir, cap.udf_registry_dir());
        assert_ne!(isolated, udf_dir);

        // 写入 Opening -> Unknown；Running -> Unknown；Released -> CleanReusable（且保留文件）
        let permit = cap.try_begin_write().unwrap();
        let nonce = 42u64;
        write_udf_opening_with_permit(&permit, &isolated, nonce).unwrap();
        drop(permit);
        assert!(!classify_udf_dir_for_takeover(cap.udf_registry_dir(), &isolated).is_reusable());

        let permit = cap.try_begin_write().unwrap();
        update_udf_running_with_permit(&permit, &isolated, nonce, 1234, Some(99)).unwrap();
        assert!(
            update_udf_running_with_permit(&permit, &isolated, 999, 1234, None).is_err(),
            "错误 nonce 不得推进 Running"
        );
        drop(permit);
        assert!(!classify_udf_dir_for_takeover(cap.udf_registry_dir(), &isolated).is_reusable());

        // 通过 StaLeaseHold + UdfReleasePermit 走正常退场写 Released（即使普通 write_gate 已退役）
        let sta_hold = cap.try_acquire_sta_lease().unwrap();
        let release_permit = sta_hold.issue_release_permit(isolated.clone(), nonce);
        drop(sta_hold);
        cap.retire_and_drain();
        assert!(cap.try_begin_write().is_none());

        let ticket = UdfReleaseTicket::new(1, nonce, Instant::now() + Duration::from_secs(2));
        let ticket_check = Arc::clone(&ticket);
        let signaled = Arc::new(AtomicBool::new(false));
        let signaled_c = Arc::clone(&signaled);
        let outcome = run_udf_release_worker(release_permit, &ticket, move || {
            assert!(ticket_check.is_terminal());
            signaled_c.store(true, Ordering::Release);
        });
        assert_eq!(outcome, UdfReleaseWorkerOutcome::ReleasedPersisted);
        assert!(signaled.load(Ordering::Acquire));
        assert!(ticket.is_done());
        assert!(udf_record_path_in(cap.udf_registry_dir(), &isolated).exists());
        assert!(classify_udf_dir_for_takeover(cap.udf_registry_dir(), &isolated).is_reusable());
    }

    #[test]
    fn worker_paused_before_writing_cas_must_abort_zero_writes_if_clock_passes_deadline() {
        struct CountingHooks {
            writes: Arc<AtomicUsize>,
            before_cas_sleep: Duration,
        }
        impl UdfReleaseTestHooks for CountingHooks {
            fn after_nonce_verified_before_writing_cas(&mut self) {
                std::thread::sleep(self.before_cas_sleep);
            }
            fn write_released_record(
                &mut self,
                registry_dir: &Path,
                record: &UdfRecord,
            ) -> Result<()> {
                self.writes.fetch_add(1, Ordering::AcqRel);
                write_udf_record_atomic(registry_dir, record)
            }
        }

        let tmp = TempDirGuard::new("v16_deadline_cas");
        let cap = WriterCapability::try_acquire(tmp.path(), Duration::from_millis(10))
            .unwrap()
            .unwrap();
        let udf_dir = tmp.path().join("webview2");
        let nonce = 777u64;
        {
            let permit = cap.try_begin_write().unwrap();
            write_udf_opening_with_permit(&permit, &udf_dir, nonce).unwrap();
        }
        let sta_hold = cap.try_acquire_sta_lease().unwrap();
        let release_permit = sta_hold.issue_release_permit(udf_dir.clone(), nonce);
        drop(sta_hold);
        cap.retire_and_drain();

        // 场景：worker 通过了前置 now < deadline 并拿到锁，但在 CAS 前跨过 deadline（且 STA 尚未调取消 CAS）。
        // V16 规定 CAS 成功后立即复检时钟，发现 >= deadline 必须物理零首次写盘！
        let ticket = UdfReleaseTicket::new(10, nonce, Instant::now() + Duration::from_millis(50));
        let writes = Arc::new(AtomicUsize::new(0));
        let mut hooks = CountingHooks {
            writes: Arc::clone(&writes),
            before_cas_sleep: Duration::from_millis(90),
        };
        let outcome = run_udf_release_worker_with_hooks(release_permit, &ticket, &mut hooks, || {});
        assert_eq!(outcome, UdfReleaseWorkerOutcome::CancelledBeforeFirstWrite);
        assert!(ticket.is_cancelled());
        assert_eq!(writes.load(Ordering::Acquire), 0);
        // 磁盘记录仍保持原 Opening -> 继任者视作 Unknown
        assert!(!classify_udf_dir_for_takeover(cap.udf_registry_dir(), &udf_dir).is_reusable());
    }

    #[test]
    fn write_error_after_deadline_must_never_retry_and_keeps_unknown() {
        struct FailingHooks {
            attempts: Arc<AtomicUsize>,
            first_write_sleep: Duration,
        }
        impl UdfReleaseTestHooks for FailingHooks {
            fn write_released_record(
                &mut self,
                _registry_dir: &Path,
                _record: &UdfRecord,
            ) -> Result<()> {
                self.attempts.fetch_add(1, Ordering::AcqRel);
                std::thread::sleep(self.first_write_sleep);
                bail!("注入写入 IO 错误")
            }
        }

        let tmp = TempDirGuard::new("v16_no_retry_past_deadline");
        let cap = WriterCapability::try_acquire(tmp.path(), Duration::from_millis(10))
            .unwrap()
            .unwrap();
        let udf_dir = tmp.path().join("webview2");
        let nonce = 888u64;
        {
            let permit = cap.try_begin_write().unwrap();
            write_udf_opening_with_permit(&permit, &udf_dir, nonce).unwrap();
        }
        let sta_hold = cap.try_acquire_sta_lease().unwrap();
        let release_permit = sta_hold.issue_release_permit(udf_dir.clone(), nonce);
        drop(sta_hold);
        cap.retire_and_drain();

        let ticket = UdfReleaseTicket::new(11, nonce, Instant::now() + Duration::from_millis(60));
        let attempts = Arc::new(AtomicUsize::new(0));
        let mut hooks = FailingHooks {
            attempts: Arc::clone(&attempts),
            first_write_sleep: Duration::from_millis(80),
        };
        let outcome = run_udf_release_worker_with_hooks(release_permit, &ticket, &mut hooks, || {});
        assert!(matches!(
            outcome,
            UdfReleaseWorkerOutcome::WriteFailedKeptUnknown(_)
        ));
        assert!(ticket.is_done());
        assert_eq!(attempts.load(Ordering::Acquire), 1, "已超 deadline 绝不重试");
        assert!(!classify_udf_dir_for_takeover(cap.udf_registry_dir(), &udf_dir).is_reusable());
    }

    #[test]
    fn mismatched_launch_nonce_does_not_overwrite_newer_record() {
        let tmp = TempDirGuard::new("udf_nonce_guard");
        let cap = WriterCapability::try_acquire(tmp.path(), Duration::from_millis(10))
            .unwrap()
            .unwrap();
        let udf_dir = tmp.path().join("webview2");
        let sta_hold = cap.try_acquire_sta_lease().unwrap();
        let old_permit = sta_hold.issue_release_permit(udf_dir.clone(), 100);
        {
            let permit = cap.try_begin_write().unwrap();
            write_udf_opening_with_permit(&permit, &udf_dir, 200).unwrap();
        }
        drop(sta_hold);

        let ticket = UdfReleaseTicket::new(12, 100, Instant::now() + Duration::from_secs(2));
        let outcome = run_udf_release_worker(old_permit, &ticket, || {});
        assert_eq!(outcome, UdfReleaseWorkerOutcome::NonceMismatchOrMissing);
        assert!(ticket.is_cancelled());

        let rec = read_udf_record(cap.udf_registry_dir(), &udf_dir)
            .unwrap()
            .unwrap();
        assert_eq!(rec.launch_nonce, 200);
        assert!(matches!(rec.status, UdfRecordState::Opening { .. }));
    }

    #[test]
    fn existing_readonly_storage_lock_creates_nothing_and_contends_with_exclusive_writer_lock() {
        let dir = TempDirGuard::new("ro_existing_lock");
        let missing_sub = dir.path().join("nonexistent_subdir");
        let missing_lock = missing_sub.join("user_storage.tx.lock");

        // 1. 父目录与锁文件均不存在时，绝不创建目录或文件并返回 Err
        assert!(with_existing_user_storage_lock_timeout_at(
            &missing_lock,
            Duration::from_millis(20),
            || Ok(())
        )
        .is_err());
        assert!(!missing_sub.exists(), "只读短锁不得隐式创建父目录");
        assert!(!missing_lock.exists(), "只读短锁不得隐式创建锁文件");

        // 2. 写者持独占短事务锁期间，只读共享锁必须互斥超时，写者放锁后成功进入
        let lock_path = missing_sub.join("user_storage.tx.lock");
        std::fs::create_dir_all(&missing_sub).unwrap();
        let (locked_tx, locked_rx) = std::sync::mpsc::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel();
        let writer_path = lock_path.clone();
        let writer = std::thread::spawn(move || {
            with_user_storage_lock_timeout_at(&writer_path, Duration::from_secs(2), || {
                locked_tx.send(()).unwrap();
                let _ = release_rx.recv();
                Ok(())
            })
            .unwrap();
        });
        locked_rx.recv().unwrap();

        let err = with_existing_user_storage_lock_timeout_at(
            &lock_path,
            Duration::from_millis(40),
            || Ok(42),
        )
        .unwrap_err();
        assert!(is_user_storage_lock_timeout(&err), "应超时互斥，实得: {err:#}");

        release_tx.send(()).unwrap();
        writer.join().unwrap();

        let val = with_existing_user_storage_lock_timeout_at(
            &lock_path,
            Duration::from_millis(100),
            || Ok(99),
        )
        .unwrap();
        assert_eq!(val, 99);
    }
}
