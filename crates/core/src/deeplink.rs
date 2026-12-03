//! Windows 自定义 URL 协议注册（`discourse://` 与 `linuxdo-desktop://`）、结构化深链路由与单实例 IPC 机制。
//!
//! 用于支持：
//! 1. 系统默认浏览器 OAuth（Discourse User API Key）授权回调唤起（`discourse://auth_redirect?...`）；
//! 2. Windows 原生 Toast 通知点击直达对应站点话题/楼层或通知面板（`linuxdo-desktop://open?...` / `linuxdo-desktop://notifications?...`）；
//! 3. Windows 单实例互斥锁（`SingleInstanceGuard`）及本地环回 IPC 确认转发（主实例确认入队返回 `OK\n`，否则返回 `ERR\n`）。

use std::{
    collections::HashSet,
    fs,
    io::{BufRead, BufReader, Read, Write},
    net::{SocketAddr, TcpListener, TcpStream},
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

use anyhow::{Context as _, Result, bail};
use serde::{Deserialize, Serialize};
use tracing::{debug, info, warn};

use crate::{paths::app_data_dir, site::ForumSite};

/// Discourse User API Key 官方授权协议名。
pub const DISCOURSE_AUTH_SCHEME: &str = "discourse";

/// 应用自研深链协议名（用于 Windows Toast 通知点击直达与面板唤起）。
pub const APP_DEEPLINK_SCHEME: &str = "linuxdo-desktop";

/// 外部深链 URI 最大长度上限（字节）。
pub const MAX_DEEPLINK_LENGTH: usize = 2048;

/// Windows 默认单实例互斥锁名称（位于当前用户会话命名空间 `Local\` 下）。
pub const DEFAULT_SINGLE_INSTANCE_MUTEX: &str = "Local\\LinuxDo.Desktop.SingleInstance";

/// 本地单实例深链 IPC 读写超时、字节上限与冷启动重试窗口保护。
const IPC_TIMEOUT: Duration = Duration::from_millis(1500);
const IPC_MAX_LINE_BYTES: u64 = 32 * 1024;
const IPC_COLD_START_RETRY_WINDOW: Duration = Duration::from_millis(1500);
const IPC_RETRY_INITIAL_BACKOFF: Duration = Duration::from_millis(40);
const IPC_RETRY_MAX_BACKOFF: Duration = Duration::from_millis(160);

/// 解析并校验后的结构化深链命令。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DeepLinkCommand {
    /// 系统浏览器 OAuth 授权回调（`discourse://auth_redirect?...`）。
    AuthCallback { raw_uri: String },
    /// 打开指定站点通知对应的话题/楼层（`linuxdo-desktop://open?...`）。
    OpenNotification {
        site: ForumSite,
        topic_id: Option<u64>,
        post_number: Option<u32>,
        notification_id: Option<u64>,
        account_user_id: Option<u64>,
    },
    /// 打开指定站点的通知面板（`linuxdo-desktop://notifications?...`）。
    OpenNotificationsPanel {
        site: ForumSite,
        account_user_id: Option<u64>,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct IpcState {
    port: u16,
    token: String,
    pid: u32,
}

/// 返回本地单实例深链通信状态文件路径。
pub fn ipc_state_path() -> PathBuf {
    app_data_dir().join("ipc.json")
}

fn parse_strict_site_id(raw: &str) -> Result<ForumSite> {
    if raw == ForumSite::LinuxDo.id() {
        Ok(ForumSite::LinuxDo)
    } else if raw == ForumSite::IdcFlare.id() {
        Ok(ForumSite::IdcFlare)
    } else {
        bail!("非法的站点标识: {raw}")
    }
}

fn parse_positive_u64(raw: &str, name: &str) -> Result<u64> {
    if raw.is_empty() || raw.starts_with('0') || !raw.bytes().all(|b| b.is_ascii_digit()) {
        bail!("参数 {name} 必须为正整数（>= 1）");
    }
    let val = raw
        .parse::<u64>()
        .with_context(|| format!("参数 {name} 超出范围"))?;
    if val == 0 {
        bail!("参数 {name} 必须大于 0");
    }
    Ok(val)
}

fn parse_positive_u32(raw: &str, name: &str) -> Result<u32> {
    if raw.is_empty() || raw.starts_with('0') || !raw.bytes().all(|b| b.is_ascii_digit()) {
        bail!("参数 {name} 必须为正整数（>= 1）");
    }
    let val = raw
        .parse::<u32>()
        .with_context(|| format!("参数 {name} 超出范围"))?;
    if val == 0 {
        bail!("参数 {name} 必须大于 0");
    }
    Ok(val)
}

fn parse_strict_query_pairs(query: &str) -> Result<Vec<(&str, &str)>> {
    if query.is_empty() {
        bail!("深链 query 参数为空");
    }
    let mut seen_keys = HashSet::new();
    let mut pairs = Vec::new();
    for segment in query.split('&') {
        if segment.is_empty() {
            bail!("深链包含空的 query 参数段");
        }
        let Some((key, value)) = segment.split_once('=') else {
            bail!("深链包含缺少赋值号的 query 参数段");
        };
        if key.is_empty() || value.is_empty() {
            bail!("深链 query 参数键或值为空");
        }
        if !seen_keys.insert(key) {
            bail!("深链包含重复的 query 参数: {key}");
        }
        pairs.push((key, value));
    }
    Ok(pairs)
}

/// 构造打开具体通知/话题楼层的深链 URI（`linuxdo-desktop://open?...`）。
pub fn build_notification_deeplink(
    site: ForumSite,
    topic_id: Option<u64>,
    post_number: Option<u32>,
    notification_id: Option<u64>,
    account_user_id: Option<u64>,
) -> Result<String> {
    if post_number.is_some() && topic_id.is_none() {
        bail!("构造通知深链时指定了 post_number 但缺少 topic_id");
    }
    if topic_id == Some(0) {
        bail!("topic_id 必须大于 0");
    }
    if post_number == Some(0) {
        bail!("post_number 必须大于 0");
    }
    if notification_id == Some(0) {
        bail!("notification_id 必须大于 0");
    }
    if account_user_id == Some(0) {
        bail!("account_user_id 必须大于 0");
    }

    let mut uri = format!("{APP_DEEPLINK_SCHEME}://open?site={}", site.id());
    if let Some(tid) = topic_id {
        uri.push_str(&format!("&topic_id={tid}"));
    }
    if let Some(pno) = post_number {
        uri.push_str(&format!("&post_number={pno}"));
    }
    if let Some(nid) = notification_id {
        uri.push_str(&format!("&notification_id={nid}"));
    }
    if let Some(uid) = account_user_id {
        uri.push_str(&format!("&account_user_id={uid}"));
    }

    if uri.len() > MAX_DEEPLINK_LENGTH {
        bail!("生成的通知深链超出最大长度限制（{MAX_DEEPLINK_LENGTH} 字节）");
    }
    Ok(uri)
}

/// 构造打开指定站点通知面板的深链 URI（`linuxdo-desktop://notifications?...`）。
pub fn build_notifications_panel_deeplink(
    site: ForumSite,
    account_user_id: Option<u64>,
) -> Result<String> {
    if account_user_id == Some(0) {
        bail!("account_user_id 必须大于 0");
    }
    let mut uri = format!("{APP_DEEPLINK_SCHEME}://notifications?site={}", site.id());
    if let Some(uid) = account_user_id {
        uri.push_str(&format!("&account_user_id={uid}"));
    }
    if uri.len() > MAX_DEEPLINK_LENGTH {
        bail!("生成的通知面板深链超出最大长度限制（{MAX_DEEPLINK_LENGTH} 字节）");
    }
    Ok(uri)
}

/// 解析并强校验深链 URI（支持 `discourse://auth_redirect` 与 `linuxdo-desktop://open|notifications`）。
pub fn parse_deeplink_command(raw: &str) -> Result<DeepLinkCommand> {
    if raw.chars().any(|c| c.is_control()) {
        bail!("深链包含非法控制字符");
    }
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        bail!("深链为空");
    }
    if trimmed.len() > MAX_DEEPLINK_LENGTH {
        bail!("深链长度超出上限（最大 {MAX_DEEPLINK_LENGTH} 字节）");
    }
    if trimmed.chars().any(|c| c.is_whitespace()) {
        bail!("深链内部包含非法空白字符");
    }

    let Some((scheme, rest)) = trimmed.split_once("://") else {
        bail!("深链缺少合法的 scheme:// 分隔符");
    };
    if rest.contains('#') {
        bail!("深链不允许包含 fragment (#)");
    }

    let (authority_and_path, query_opt) = match rest.split_once('?') {
        Some((ap, q)) => (ap, Some(q)),
        None => (rest, None),
    };
    let (authority, path) = match authority_and_path.split_once('/') {
        Some((auth, p)) => (auth, p),
        None => (authority_and_path, ""),
    };
    if authority.is_empty()
        || !authority
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
    {
        bail!("深链目标动作名包含非法字符或为空");
    }
    if !path.is_empty() {
        bail!("深链不允许携带额外路径段");
    }

    if scheme.eq_ignore_ascii_case(DISCOURSE_AUTH_SCHEME) {
        if !authority.eq_ignore_ascii_case("auth_redirect") {
            bail!("discourse:// 协议仅允许 auth_redirect 动作");
        }
        let query = query_opt.ok_or_else(|| anyhow::anyhow!("discourse://auth_redirect 缺少 query 参数"))?;
        let _pairs = parse_strict_query_pairs(query)?;
        return Ok(DeepLinkCommand::AuthCallback {
            raw_uri: trimmed.to_string(),
        });
    }

    if scheme.eq_ignore_ascii_case(APP_DEEPLINK_SCHEME) {
        let query = query_opt.ok_or_else(|| anyhow::anyhow!("linuxdo-desktop:// 缺少 query 参数"))?;
        let pairs = parse_strict_query_pairs(query)?;

        if authority.eq_ignore_ascii_case("open") {
            let mut site: Option<ForumSite> = None;
            let mut topic_id: Option<u64> = None;
            let mut post_number: Option<u32> = None;
            let mut notification_id: Option<u64> = None;
            let mut account_user_id: Option<u64> = None;

            for (key, value) in pairs {
                match key {
                    "site" => site = Some(parse_strict_site_id(value)?),
                    "topic_id" => topic_id = Some(parse_positive_u64(value, "topic_id")?),
                    "post_number" => post_number = Some(parse_positive_u32(value, "post_number")?),
                    "notification_id" => {
                        notification_id = Some(parse_positive_u64(value, "notification_id")?)
                    }
                    "account_user_id" => {
                        account_user_id = Some(parse_positive_u64(value, "account_user_id")?)
                    }
                    other => bail!("open 深链包含不支持的参数: {other}"),
                }
            }

            let site = site.ok_or_else(|| anyhow::anyhow!("open 深链缺少必需参数 site"))?;
            if post_number.is_some() && topic_id.is_none() {
                bail!("open 深链存在 post_number 但缺少 topic_id");
            }
            return Ok(DeepLinkCommand::OpenNotification {
                site,
                topic_id,
                post_number,
                notification_id,
                account_user_id,
            });
        }

        if authority.eq_ignore_ascii_case("notifications") {
            let mut site: Option<ForumSite> = None;
            let mut account_user_id: Option<u64> = None;

            for (key, value) in pairs {
                match key {
                    "site" => site = Some(parse_strict_site_id(value)?),
                    "account_user_id" => {
                        account_user_id = Some(parse_positive_u64(value, "account_user_id")?)
                    }
                    other => bail!("notifications 深链包含不支持的参数: {other}"),
                }
            }

            let site = site.ok_or_else(|| anyhow::anyhow!("notifications 深链缺少必需参数 site"))?;
            return Ok(DeepLinkCommand::OpenNotificationsPanel {
                site,
                account_user_id,
            });
        }

        bail!("linuxdo-desktop:// 协议仅允许 open 与 notifications 动作");
    }

    bail!("不支持的深链协议: {scheme}")
}

/// 判断参数是否为受支持的深链 URI（覆盖 `discourse://auth_redirect` 与 `linuxdo-desktop://`）。
pub fn is_supported_deeplink(arg: &str) -> bool {
    parse_deeplink_command(arg).is_ok()
}

/// 判断命令行参数是否为 Discourse 授权回调 URL（`discourse://auth_redirect...`），保留旧接口向后兼容。
pub fn is_discourse_auth_callback(arg: &str) -> bool {
    matches!(
        parse_deeplink_command(arg),
        Ok(DeepLinkCommand::AuthCallback { .. })
    )
}

/// 在当前用户注册表（HKCU，无需管理员权限）同时注册 `discourse://` 与 `linuxdo-desktop://` URL 协议到指定程序。
pub fn register_hkcu_protocol(exe_path: &Path) -> Result<()> {
    let exe_str = exe_path.to_string_lossy();
    let trimmed = exe_str.trim();
    if trimmed.is_empty() || trimmed.chars().any(|c| c.is_control()) || trimmed.contains('"') {
        bail!("可执行文件路径非法，拒绝写入注册表协议命令");
    }

    #[cfg(target_os = "windows")]
    {
        windows_reg::register_hkcu_protocol(exe_path)
    }

    #[cfg(not(target_os = "windows"))]
    {
        let _ = exe_path;
        Ok(())
    }
}

/// 在当前用户注册表注册深链 URL 协议（兼容旧命名，同时注册 `discourse://` 与 `linuxdo-desktop://`）。
pub fn register_discourse_protocol(exe_path: &Path) -> Result<()> {
    register_hkcu_protocol(exe_path)
}

/// Windows 单实例命名互斥锁守卫；持有期间阻止并发冷启动拉起双窗，释放时自动关闭句柄。
pub struct SingleInstanceGuard {
    #[cfg(target_os = "windows")]
    handle: isize,
}

impl SingleInstanceGuard {
    /// 使用默认全局名称尝试获取单实例锁。
    /// 返回 `Ok(Some(guard))` 表示成为主实例；返回 `Ok(None)` 表示已有实例正在运行。
    pub fn try_acquire() -> Result<Option<Self>> {
        Self::try_acquire_named(DEFAULT_SINGLE_INSTANCE_MUTEX)
    }

    /// 使用自定义名称尝试获取单实例互斥锁（推荐测试使用独立 UUID 名称隔离）。
    pub fn try_acquire_named(name: &str) -> Result<Option<Self>> {
        if name.trim().is_empty() || name.contains('\0') {
            bail!("互斥锁名称不能为空且不能包含 NUL 字符");
        }

        #[cfg(target_os = "windows")]
        {
            windows_reg::try_acquire_mutex(name).map(|opt| opt.map(|handle| Self { handle }))
        }

        #[cfg(not(target_os = "windows"))]
        {
            let _ = name;
            Ok(Some(Self {}))
        }
    }
}

#[cfg(target_os = "windows")]
impl Drop for SingleInstanceGuard {
    fn drop(&mut self) {
        windows_reg::close_mutex_handle(self.handle);
    }
}

#[cfg(target_os = "windows")]
mod windows_reg {
    use std::path::Path;

    use anyhow::{Context as _, Result, bail};
    use windows::{
        Win32::{
            Foundation::{
                CloseHandle, ERROR_ALREADY_EXISTS, ERROR_SUCCESS, GetLastError, HANDLE,
                SetLastError,
            },
            System::{
                Registry::{
                    HKEY, HKEY_CURRENT_USER, KEY_WRITE, REG_OPTION_NON_VOLATILE, REG_SZ,
                    RegCloseKey, RegCreateKeyExW, RegSetValueExW,
                },
                Threading::CreateMutexW,
            },
        },
        core::PCWSTR,
    };

    use crate::deeplink::{APP_DEEPLINK_SCHEME, DISCOURSE_AUTH_SCHEME};

    struct RegKeyGuard(HKEY);

    impl Drop for RegKeyGuard {
        fn drop(&mut self) {
            unsafe {
                let _ = RegCloseKey(self.0);
            }
        }
    }

    fn to_wide_null(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }

    fn set_sz_value(hkey: HKEY, name: Option<&str>, value: &str) -> Result<()> {
        let name_wide = name.map(to_wide_null);
        let name_pcwstr = match &name_wide {
            Some(buf) => PCWSTR::from_raw(buf.as_ptr()),
            None => PCWSTR::null(),
        };
        let val_wide = to_wide_null(value);
        let bytes = unsafe {
            std::slice::from_raw_parts(val_wide.as_ptr() as *const u8, val_wide.len() * 2)
        };

        let status = unsafe { RegSetValueExW(hkey, name_pcwstr, None, REG_SZ, Some(bytes)) };
        if status != ERROR_SUCCESS {
            bail!("写入 Windows 注册表键值失败（错误码 {}）", status.0);
        }
        Ok(())
    }

    fn create_hkcu_subkey(subkey: &str) -> Result<RegKeyGuard> {
        let subkey_wide = to_wide_null(subkey);
        let mut hkey = HKEY::default();
        let status = unsafe {
            RegCreateKeyExW(
                HKEY_CURRENT_USER,
                PCWSTR::from_raw(subkey_wide.as_ptr()),
                None,
                PCWSTR::null(),
                REG_OPTION_NON_VOLATILE,
                KEY_WRITE,
                None,
                &mut hkey,
                None,
            )
        };
        if status != ERROR_SUCCESS {
            bail!("创建 HKCU\\{subkey} 失败（错误码 {}）", status.0);
        }
        Ok(RegKeyGuard(hkey))
    }

    fn register_single_protocol(scheme: &str, description: &str, exe_path: &Path) -> Result<()> {
        let root_subkey = format!(r"Software\Classes\{scheme}");
        let root_key = create_hkcu_subkey(&root_subkey)?;
        set_sz_value(root_key.0, None, description)?;
        set_sz_value(root_key.0, Some("URL Protocol"), "")?;

        let icon_subkey = format!(r"Software\Classes\{scheme}\DefaultIcon");
        let icon_key = create_hkcu_subkey(&icon_subkey)?;
        let default_icon = format!("\"{}\",0", exe_path.display());
        set_sz_value(icon_key.0, None, &default_icon)?;

        let cmd_subkey = format!(r"Software\Classes\{scheme}\shell\open\command");
        let cmd_key = create_hkcu_subkey(&cmd_subkey)?;
        let command = format!("\"{}\" \"%1\"", exe_path.display());
        set_sz_value(cmd_key.0, None, &command)?;

        Ok(())
    }

    pub(super) fn register_hkcu_protocol(exe_path: &Path) -> Result<()> {
        register_single_protocol(DISCOURSE_AUTH_SCHEME, "URL:Discourse Protocol", exe_path)?;
        register_single_protocol(
            APP_DEEPLINK_SCHEME,
            "URL:Linux.do Desktop Protocol",
            exe_path,
        )?;
        Ok(())
    }

    pub(super) fn try_acquire_mutex(name: &str) -> Result<Option<isize>> {
        let wide = to_wide_null(name);
        // SAFETY: 调用方已确保 `wide` 以 NUL 结尾；`bInitialOwner = false` 使内核互斥锁不绑定线程所有权。
        unsafe { SetLastError(ERROR_SUCCESS) };
        let handle = unsafe { CreateMutexW(None, false, PCWSTR::from_raw(wide.as_ptr())) }
            .context("创建 Windows 单实例互斥锁失败")?;
        let last_err = unsafe { GetLastError() };
        if last_err == ERROR_ALREADY_EXISTS {
            unsafe {
                let _ = CloseHandle(handle);
            }
            return Ok(None);
        }
        Ok(Some(handle.0 as isize))
    }

    pub(super) fn close_mutex_handle(raw: isize) {
        let handle = HANDLE(raw as *mut core::ffi::c_void);
        if !handle.is_invalid() {
            // SAFETY: 该句柄由 `try_acquire_mutex` 唯一持有且在此处配对关闭。
            unsafe {
                let _ = CloseHandle(handle);
            }
        }
    }
}

/// 主实例深链监听器守卫；离开作用域时唤醒并停止后台线程且清理状态文件。
pub struct DeepLinkServerGuard {
    port: u16,
    token: String,
    state_path: PathBuf,
    stop_flag: Arc<AtomicBool>,
}

impl Drop for DeepLinkServerGuard {
    fn drop(&mut self) {
        self.stop_flag.store(true, Ordering::SeqCst);
        let addr: SocketAddr = ([127, 0, 0, 1], self.port).into();
        let _ = TcpStream::connect_timeout(&addr, Duration::from_millis(200));

        // 仅在磁盘文件仍对应当前监听实例时清理，避免并发重启误删新实例文件
        if let Ok(raw) = fs::read_to_string(&self.state_path)
            && let Ok(state) = serde_json::from_str::<IpcState>(&raw)
            && state.port == self.port
            && state.token == self.token
        {
            let _ = fs::remove_file(&self.state_path);
        }
    }
}

fn write_ipc_state_atomically(state_path: &Path, serialized: &str) -> Result<()> {
    let file_name = state_path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("ipc.json");
    let tmp_name = format!("{file_name}.tmp.{}", uuid::Uuid::new_v4());
    let tmp_path = state_path.with_file_name(tmp_name);
    fs::write(&tmp_path, serialized).context("写入临时深链 IPC 状态文件失败")?;
    if let Err(err) = fs::rename(&tmp_path, state_path) {
        let _ = fs::remove_file(&tmp_path);
        return Err(err).context("原子替换深链 IPC 状态文件失败");
    }
    Ok(())
}

/// 启动默认路径的单实例深链监听服务。
/// 回调 `on_uri` 返回 `true` 表示主实例已成功接收/入队，监听器才向副进程写回 `OK\n`；否则写回 `ERR\n`。
pub fn start_deeplink_listener<F>(on_uri: F) -> Result<DeepLinkServerGuard>
where
    F: Fn(String) -> bool + Send + Sync + 'static,
{
    start_deeplink_listener_at(ipc_state_path(), on_uri)
}

/// 在指定状态文件位置启动单实例深链监听服务（便于测试隔离）。
pub fn start_deeplink_listener_at<F>(
    state_path: PathBuf,
    on_uri: F,
) -> Result<DeepLinkServerGuard>
where
    F: Fn(String) -> bool + Send + Sync + 'static,
{
    if let Some(parent) = state_path.parent() {
        fs::create_dir_all(parent).context("创建深链 IPC 目录失败")?;
    }

    let listener = TcpListener::bind("127.0.0.1:0").context("绑定本地深链监听端口失败")?;
    let port = listener
        .local_addr()
        .context("读取本地深链监听端口失败")?
        .port();
    let token = uuid::Uuid::new_v4().to_string();

    let state = IpcState {
        port,
        token: token.clone(),
        pid: std::process::id(),
    };
    let serialized = serde_json::to_string(&state).context("序列化深链 IPC 状态失败")?;
    write_ipc_state_atomically(&state_path, &serialized)?;

    let stop_flag = Arc::new(AtomicBool::new(false));
    let thread_stop = stop_flag.clone();
    let expected_token = token.clone();
    let callback = Arc::new(on_uri);

    std::thread::Builder::new()
        .name("linuxdo-deeplink-ipc".to_string())
        .spawn(move || {
            for incoming in listener.incoming() {
                if thread_stop.load(Ordering::SeqCst) {
                    break;
                }
                let Ok(mut stream) = incoming else {
                    continue;
                };
                if thread_stop.load(Ordering::SeqCst) {
                    break;
                }
                handle_ipc_connection(&mut stream, &expected_token, &*callback);
            }
        })
        .context("启动深链监听线程失败")?;

    info!(port, "本地深链单实例监听已就绪");
    Ok(DeepLinkServerGuard {
        port,
        token,
        state_path,
        stop_flag,
    })
}

fn strip_line_ending(line: &str) -> &str {
    let without_lf = line.strip_suffix('\n').unwrap_or(line);
    without_lf.strip_suffix('\r').unwrap_or(without_lf)
}

fn handle_ipc_connection<F>(stream: &mut TcpStream, expected_token: &str, on_uri: &F)
where
    F: Fn(String) -> bool,
{
    let _ = stream.set_read_timeout(Some(IPC_TIMEOUT));
    let _ = stream.set_write_timeout(Some(IPC_TIMEOUT));

    let Ok(cloned) = stream.try_clone() else {
        return;
    };
    let mut reader = BufReader::new(cloned.take(IPC_MAX_LINE_BYTES * 2));

    let mut token_line = String::new();
    let mut uri_line = String::new();

    if reader.read_line(&mut token_line).unwrap_or(0) == 0
        || reader.read_line(&mut uri_line).unwrap_or(0) == 0
        || !token_line.ends_with('\n')
        || !uri_line.ends_with('\n')
    {
        let _ = stream.write_all(b"ERR\n");
        let _ = stream.flush();
        return;
    }

    let provided_token = strip_line_ending(&token_line).trim();
    let raw_uri = strip_line_ending(&uri_line);
    if provided_token != expected_token || !is_supported_deeplink(raw_uri) {
        warn!("拒绝非法的本地深链 IPC 请求");
        let _ = stream.write_all(b"ERR\n");
        let _ = stream.flush();
        return;
    }

    let normalized_uri = raw_uri.trim().to_string();
    if on_uri(normalized_uri) {
        debug!("收到并成功入队来自副进程的深链请求");
        let _ = stream.write_all(b"OK\n");
        let _ = stream.flush();
    } else {
        warn!("主实例拒绝或未能入队本地深链 IPC 请求");
        let _ = stream.write_all(b"ERR\n");
        let _ = stream.flush();
    }
}

enum ForwardAttempt {
    Accepted,
    Rejected,
    Retryable,
}

fn try_forward_once(state_path: &Path, normalized_uri: &str) -> ForwardAttempt {
    let Ok(raw) = fs::read_to_string(state_path) else {
        return ForwardAttempt::Retryable;
    };
    let Ok(state) = serde_json::from_str::<IpcState>(&raw) else {
        return ForwardAttempt::Retryable;
    };

    let addr: SocketAddr = ([127, 0, 0, 1], state.port).into();
    let Ok(mut stream) = TcpStream::connect_timeout(&addr, IPC_TIMEOUT) else {
        return ForwardAttempt::Retryable;
    };

    let _ = stream.set_read_timeout(Some(IPC_TIMEOUT));
    let _ = stream.set_write_timeout(Some(IPC_TIMEOUT));

    let payload = format!("{}\n{}\n", state.token, normalized_uri);
    if stream.write_all(payload.as_bytes()).is_err() || stream.flush().is_err() {
        return ForwardAttempt::Retryable;
    }

    let mut reply = String::new();
    let mut reader = BufReader::new(stream.take(64));
    if reader.read_line(&mut reply).unwrap_or(0) == 0 {
        return ForwardAttempt::Retryable;
    }
    let reply_trimmed = reply.trim_start();
    if reply_trimmed.starts_with("OK") {
        ForwardAttempt::Accepted
    } else if reply_trimmed.starts_with("ERR") {
        ForwardAttempt::Rejected
    } else {
        ForwardAttempt::Retryable
    }
}

/// 尝试将深链转发至正在运行的主实例（默认状态文件路径，含冷启动短窗口重试）。
pub fn try_forward_deeplink(uri: &str) -> bool {
    try_forward_deeplink_at(&ipc_state_path(), uri)
}

/// 尝试将深链转发至指定状态文件指向的主实例（主实例刚启动未完成端口写入时短窗口重试）。
pub fn try_forward_deeplink_at(state_path: &Path, uri: &str) -> bool {
    try_forward_deeplink_at_with_retry(state_path, uri, IPC_COLD_START_RETRY_WINDOW)
}

/// 在指定重试时间窗口内尝试将深链转发至目标状态文件对应的主实例。
pub fn try_forward_deeplink_at_with_retry(
    state_path: &Path,
    uri: &str,
    max_wait: Duration,
) -> bool {
    if !is_supported_deeplink(uri) {
        return false;
    }
    let normalized_uri = uri.trim();
    let deadline = Instant::now() + max_wait;
    let mut backoff = IPC_RETRY_INITIAL_BACKOFF;

    loop {
        match try_forward_once(state_path, normalized_uri) {
            ForwardAttempt::Accepted => return true,
            ForwardAttempt::Rejected => return false,
            ForwardAttempt::Retryable => {
                let now = Instant::now();
                if now >= deadline {
                    return false;
                }
                let sleep_dur = backoff.min(deadline - now);
                std::thread::sleep(sleep_dur);
                backoff = (backoff * 2).min(IPC_RETRY_MAX_BACKOFF);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use super::*;

    #[test]
    fn validates_discourse_auth_callback_prefix() {
        assert!(is_discourse_auth_callback(
            "discourse://auth_redirect?payload=abc"
        ));
        assert!(is_discourse_auth_callback(
            "DISCOURSE://AUTH_REDIRECT?payload=abc"
        ));
        assert!(!is_discourse_auth_callback("discourse://topic/123"));
        assert!(!is_discourse_auth_callback(
            "discourse://auth_redirect_evil?payload=abc"
        ));
        assert!(!is_discourse_auth_callback("discourse://auth_redirect"));
        assert!(!is_discourse_auth_callback("https://linux.do"));
    }

    #[test]
    fn builds_and_parses_notification_deeplinks_roundtrip() {
        let open_uri = build_notification_deeplink(
            ForumSite::LinuxDo,
            Some(12345),
            Some(6),
            Some(9988),
            Some(42),
        )
        .expect("构造通知深链应成功");
        assert_eq!(
            open_uri,
            "linuxdo-desktop://open?site=linuxdo&topic_id=12345&post_number=6&notification_id=9988&account_user_id=42"
        );
        assert_eq!(
            parse_deeplink_command(&open_uri).unwrap(),
            DeepLinkCommand::OpenNotification {
                site: ForumSite::LinuxDo,
                topic_id: Some(12345),
                post_number: Some(6),
                notification_id: Some(9988),
                account_user_id: Some(42),
            }
        );

        let idc_open_uri = build_notification_deeplink(
            ForumSite::IdcFlare,
            None,
            None,
            Some(77),
            None,
        )
        .unwrap();
        assert_eq!(
            parse_deeplink_command(&idc_open_uri).unwrap(),
            DeepLinkCommand::OpenNotification {
                site: ForumSite::IdcFlare,
                topic_id: None,
                post_number: None,
                notification_id: Some(77),
                account_user_id: None,
            }
        );

        let panel_uri =
            build_notifications_panel_deeplink(ForumSite::IdcFlare, Some(1001)).unwrap();
        assert_eq!(
            panel_uri,
            "linuxdo-desktop://notifications?site=idcflare&account_user_id=1001"
        );
        assert_eq!(
            parse_deeplink_command(&panel_uri).unwrap(),
            DeepLinkCommand::OpenNotificationsPanel {
                site: ForumSite::IdcFlare,
                account_user_id: Some(1001),
            }
        );
    }

    #[test]
    fn rejects_invalid_malformed_and_duplicate_deeplinks() {
        // 构造层防非法组合与 0 值
        assert!(build_notification_deeplink(ForumSite::LinuxDo, None, Some(2), None, None).is_err());
        assert!(build_notification_deeplink(ForumSite::LinuxDo, Some(0), None, None, None).is_err());
        assert!(build_notification_deeplink(ForumSite::LinuxDo, Some(1), Some(0), None, None).is_err());
        assert!(build_notifications_panel_deeplink(ForumSite::LinuxDo, Some(0)).is_err());

        // 超出最大长度限制
        let overlong = format!("linuxdo-desktop://open?site=linuxdo&topic_id={}", "1".repeat(2050));
        assert!(!is_supported_deeplink(&overlong));

        // 控制字符与内部空白
        assert!(!is_supported_deeplink("linuxdo-desktop://open?site=linuxdo\0"));
        assert!(!is_supported_deeplink("linuxdo-desktop://open?site=linuxdo\n"));
        assert!(!is_supported_deeplink("linuxdo-desktop://open?site=linuxdo&topic_id=1 2"));

        // 非法 scheme、动作、fragment、额外路径、userinfo
        assert!(!is_supported_deeplink("https://linux.do/t/123"));
        assert!(!is_supported_deeplink("linuxdo-desktop://exec?site=linuxdo"));
        assert!(!is_supported_deeplink("linuxdo-desktop://open/extra?site=linuxdo"));
        assert!(!is_supported_deeplink("linuxdo-desktop://open?site=linuxdo#frag"));
        assert!(!is_supported_deeplink("linuxdo-desktop://user@open?site=linuxdo"));

        // 站点严格匹配 ForumSite::id()
        assert!(!is_supported_deeplink("linuxdo-desktop://open?topic_id=1"));
        assert!(!is_supported_deeplink("linuxdo-desktop://open?site=LINUXDO&topic_id=1"));
        assert!(!is_supported_deeplink("linuxdo-desktop://open?site=linux.do&topic_id=1"));
        assert!(!is_supported_deeplink("linuxdo-desktop://notifications?site=other"));

        // 正整数校验（拒绝 0、前导 0、+1、-1、非数字）
        assert!(!is_supported_deeplink("linuxdo-desktop://open?site=linuxdo&topic_id=0"));
        assert!(!is_supported_deeplink("linuxdo-desktop://open?site=linuxdo&topic_id=01"));
        assert!(!is_supported_deeplink("linuxdo-desktop://open?site=linuxdo&topic_id=+1"));
        assert!(!is_supported_deeplink("linuxdo-desktop://open?site=linuxdo&topic_id=-1"));
        assert!(!is_supported_deeplink("linuxdo-desktop://open?site=linuxdo&post_number=0&topic_id=1"));

        // 重复 query 参数与未知 query 参数
        assert!(!is_supported_deeplink(
            "linuxdo-desktop://open?site=linuxdo&site=idcflare&topic_id=1"
        ));
        assert!(!is_supported_deeplink(
            "linuxdo-desktop://open?site=linuxdo&topic_id=1&topic_id=2"
        ));
        assert!(!is_supported_deeplink(
            "discourse://auth_redirect?payload=a&payload=b"
        ));
        assert!(!is_supported_deeplink(
            "linuxdo-desktop://notifications?site=linuxdo&topic_id=1"
        ));

        // 存在 post_number 但缺少 topic_id
        assert!(!is_supported_deeplink(
            "linuxdo-desktop://open?site=linuxdo&post_number=3"
        ));
    }

    #[test]
    fn forwards_deeplink_end_to_end_and_rejects_bad_token() {
        let temp_dir = app_data_dir().join(format!("test-ipc-{}", uuid::Uuid::new_v4()));
        let state_path = temp_dir.join("ipc.json");

        let received = Arc::new(Mutex::new(Vec::<String>::new()));
        let received_clone = received.clone();

        let guard = start_deeplink_listener_at(state_path.clone(), move |uri| {
            received_clone.lock().unwrap().push(uri);
            true
        })
        .expect("启动测试 IPC 服务失败");

        let auth_cb = "discourse://auth_redirect?payload=hello&oneTimePassword=deadbeef";
        let notif_uri =
            build_notification_deeplink(ForumSite::IdcFlare, Some(88), Some(3), Some(99), None)
                .unwrap();
        assert!(try_forward_deeplink_at(&state_path, auth_cb));
        assert!(try_forward_deeplink_at(&state_path, &notif_uri));

        // 篡改 token 应被拒绝
        let addr: SocketAddr = ([127, 0, 0, 1], guard.port).into();
        let mut rogue = TcpStream::connect_timeout(&addr, IPC_TIMEOUT).unwrap();
        rogue
            .write_all(format!("wrong-token\n{auth_cb}\n").as_bytes())
            .unwrap();
        let mut reply = String::new();
        BufReader::new(rogue).read_line(&mut reply).unwrap();
        assert!(reply.starts_with("ERR"));

        let entries = received.lock().unwrap();
        assert_eq!(entries.as_slice(), &[auth_cb, notif_uri.as_str()]);

        drop(guard);
        let _ = fs::remove_dir_all(&temp_dir);
    }

    #[test]
    fn ipc_returns_err_when_callback_fails_to_enqueue() {
        let temp_dir = app_data_dir().join(format!("test-ipc-nack-{}", uuid::Uuid::new_v4()));
        let state_path = temp_dir.join("ipc.json");

        let guard = start_deeplink_listener_at(state_path.clone(), |_uri| false)
            .expect("启动测试 IPC 服务失败");

        let notif_uri = build_notifications_panel_deeplink(ForumSite::LinuxDo, Some(7)).unwrap();
        assert!(!try_forward_deeplink_at(&state_path, &notif_uri));

        drop(guard);
        let _ = fs::remove_dir_all(&temp_dir);
    }

    #[test]
    fn retries_during_cold_start_until_ipc_state_becomes_ready() {
        let temp_dir = app_data_dir().join(format!("test-ipc-retry-{}", uuid::Uuid::new_v4()));
        let state_path = temp_dir.join("ipc.json");
        fs::create_dir_all(&temp_dir).unwrap();

        let received = Arc::new(Mutex::new(Vec::<String>::new()));
        let received_clone = received.clone();
        let state_for_thread = state_path.clone();

        // 模拟主实例冷启动：150ms 后才完成端口监听与 ipc.json 写入
        let server_thread = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(150));
            let guard = start_deeplink_listener_at(state_for_thread, move |uri| {
                received_clone.lock().unwrap().push(uri);
                true
            })
            .expect("延迟启动 IPC 服务失败");
            std::thread::sleep(Duration::from_millis(400));
            drop(guard);
        });

        let uri = build_notification_deeplink(ForumSite::LinuxDo, Some(500), Some(1), None, None)
            .unwrap();
        assert!(try_forward_deeplink_at_with_retry(
            &state_path,
            &uri,
            Duration::from_millis(1200)
        ));
        server_thread.join().unwrap();
        assert_eq!(received.lock().unwrap().as_slice(), &[uri.as_str()]);

        // 无监听实例时短窗口快速超时返回 false
        assert!(!try_forward_deeplink_at_with_retry(
            &state_path,
            &uri,
            Duration::from_millis(80)
        ));

        let _ = fs::remove_dir_all(&temp_dir);
    }

    #[cfg(target_os = "windows")]
    #[test]
    fn windows_single_instance_mutex_allows_first_rejects_second_and_releases_on_drop() {
        let mutex_name = format!("Local\\LinuxDo.Desktop.Test.{}", uuid::Uuid::new_v4());
        let first = SingleInstanceGuard::try_acquire_named(&mutex_name)
            .expect("首次创建命名互斥锁不应报错")
            .expect("首个实例必须拿到锁");
        let second = SingleInstanceGuard::try_acquire_named(&mutex_name)
            .expect("二次探测命名互斥锁不应报错");
        assert!(second.is_none(), "持有期间第二个实例不能再次拿到锁");

        drop(first);

        let third = SingleInstanceGuard::try_acquire_named(&mutex_name)
            .expect("释放后重新获取命名互斥锁不应报错")
            .expect("释放后应可再次获取锁");
        drop(third);
    }
}
