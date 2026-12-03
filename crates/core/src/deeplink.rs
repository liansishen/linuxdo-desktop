//! Windows 自定义 URL 协议注册（`discourse://` 与 `linuxdo-desktop://`）、结构化深链路由与单实例 IPC 机制。
//!
//! 用于支持：
//! 1. 系统默认浏览器 OAuth（Discourse User API Key）授权回调唤起（`discourse://auth_redirect?...`）；
//! 2. Windows 原生 Toast 通知点击直达对应站点话题/楼层或通知面板（`linuxdo-desktop://open?...` / `linuxdo-desktop://notifications?...`）；
//! 3. 按当前用户 + Windows 登录会话 + IPC 协议代际（v2）隔离的单实例互斥锁（`SingleInstanceGuard`）及带实例身份确认的本地环回 IPC 转发。

use std::{
    collections::{HashSet, VecDeque},
    fs,
    io::{BufRead, BufReader, Read, Write},
    net::{SocketAddr, TcpListener, TcpStream},
    path::{Path, PathBuf},
    sync::{
        Arc, Condvar, Mutex,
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

/// 本地单实例 IPC 协议代际版本号（与旧版无版本 `ipc.json` 彻底隔离）。
pub const IPC_PROTOCOL_VERSION: u32 = 2;

/// Windows 默认单实例互斥锁前缀（v2 代际，实际选举锁名还会附加 Windows 登录会话后缀）。
pub const DEFAULT_SINGLE_INSTANCE_MUTEX: &str = "Local\\LinuxDo.Desktop.SingleInstance.v2";

/// Windows 用户级注册表及开始菜单快捷方式跨登录会话协调锁目录名（位于 `%LOCALAPPDATA%` 下）。
///
/// 须与 `packaging/windows/linuxdo-desktop.iss` 中 `[Code]` 使用的锁路径保持严格一致。
pub const REGISTRY_COORD_LOCK_DIR_NAME: &str = "LinuxDoDesktop";

/// Windows 用户级注册表及开始菜单快捷方式跨登录会话协调锁文件名。
///
/// 须与 `packaging/windows/linuxdo-desktop.iss` 中 `[Code]` 使用的锁路径保持严格一致。
pub const REGISTRY_COORD_LOCK_FILENAME: &str = "registry-coord.v1.lock";

/// 本地单实例深链 IPC 读写超时、停机共享预算、字节上限、冷启动重试窗口与请求去重缓存上限。
const IPC_TIMEOUT: Duration = Duration::from_millis(1500);
const IPC_READ_POLL_STEP: Duration = Duration::from_millis(15);
const IPC_SHUTDOWN_BUDGET: Duration = Duration::from_millis(250);
const IPC_STOP_CONN_HANDSHAKE_GRACE: Duration = Duration::from_millis(50);
const IPC_UI_READY_WAIT_GRACE: Duration = Duration::from_millis(100);
const IPC_REPLY_RESERVE: Duration = Duration::from_millis(25);
const IPC_WAKE_CONNECT_TIMEOUT: Duration = Duration::from_millis(40);
const IPC_MAX_PENDING_DRAIN: usize = 64;
const IPC_MAX_TOTAL_DRAIN: usize = 256;
const IPC_MAX_CONCURRENT_WORKERS: usize = 64;
const IPC_MAX_OVERLOAD_WORKERS: usize = 16;
const IPC_MAX_LINE_BYTES: u64 = 32 * 1024;
const IPC_COLD_START_RETRY_WINDOW: Duration = Duration::from_millis(1500);
const IPC_RETRY_INITIAL_BACKOFF: Duration = Duration::from_millis(40);
const IPC_RETRY_MAX_BACKOFF: Duration = Duration::from_millis(160);
const IPC_DEDUP_CACHE_CAPACITY: usize = 256;
#[cfg(target_os = "windows")]
const REGISTRY_COORD_WAIT_TIMEOUT_MS: u32 = 15_000;
#[cfg(target_os = "windows")]
const REGISTRY_COORD_LOCK_POLL_STEP: Duration = Duration::from_millis(15);

#[cfg(test)]
thread_local! {
    static TEST_SESSION_ID_OVERRIDE: std::cell::Cell<Option<u32>> = const { std::cell::Cell::new(None) };
}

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

/// 向运行中的主实例转发深链时的结构化结果分级。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DeepLinkForwardOutcome {
    /// 主实例协议代际、会话与实例身份均核验通过且成功入队（已收到带实例确认的 ACK）。
    Enqueued {
        /// 确认入队的主实例唯一 ID。
        instance_id: String,
        /// 确认入队的主实例进程 PID。
        pid: Option<u32>,
        /// 本次转发请求的唯一 ID。
        request_id: String,
    },
    /// 已与目标主实例完成全字段身份核验，明确确认其处于关窗停机状态且请求未入队。
    /// 调用方可尝试重新抢锁接管为主实例。
    ShuttingDown {
        /// 确认正在停机的主实例唯一 ID。
        instance_id: String,
        /// 本次转发请求的唯一 ID。
        request_id: String,
        /// 停机原因说明。
        reason: String,
    },
    /// 已与目标校验/主实例明确通信（或深链本身校验非法），请求被明确拒绝且未入队。
    ExplicitRejected {
        /// 拒绝原因说明（不含敏感 URI 原文）。
        reason: String,
    },
    /// 确定未连通到有效的当前会话 v2 主实例（例如无状态文件、代际/会话不匹配或端口未监听）。
    /// 仅在 `Unreachable` 或已验明身份的 `ShuttingDown` 结果下，调用方才可重新尝试抢锁接管。
    Unreachable {
        /// 未连通原因说明。
        reason: String,
    },
    /// 请求字节可能已发出，但在收到有效实例身份确认回执前连接中断、超时或回执无效，投递结果未知。
    /// 调用方应避免重复盲发或擅自重抢锁起第二实例。
    OutcomeUncertain {
        /// 本次转发请求的唯一 ID。
        request_id: String,
        /// 结果未知原因说明。
        reason: String,
    },
}

impl DeepLinkForwardOutcome {
    /// 是否确认已被主实例成功入队。
    pub fn is_enqueued(&self) -> bool {
        matches!(self, Self::Enqueued { .. })
    }

    /// 是否确定未入队且允许调用方尝试重抢单实例锁接管（仅 `Unreachable` 与已验明身份的 `ShuttingDown`）。
    pub fn should_attempt_takeover(&self) -> bool {
        matches!(self, Self::Unreachable { .. } | Self::ShuttingDown { .. })
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
struct IpcState {
    protocol_version: u32,
    session_id: u32,
    instance_id: String,
    port: u16,
    token: String,
    pid: u32,
}

impl IpcState {
    fn is_valid_for_session(&self, expected_session_id: u32) -> bool {
        self.protocol_version == IPC_PROTOCOL_VERSION
            && self.session_id == expected_session_id
            && !self.instance_id.trim().is_empty()
            && self.port != 0
            && !self.token.trim().is_empty()
            && self.pid != 0
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct IpcHandshakeRequest {
    protocol_version: u32,
    session_id: u32,
    target_instance_id: String,
    token: String,
    request_id: String,
    uri: String,
    #[serde(default)]
    supports_not_ready: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
enum IpcResponseStatus {
    Ok,
    Err,
    ShuttingDown,
    NotReady,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct IpcHandshakeResponse {
    protocol_version: u32,
    session_id: u32,
    instance_id: String,
    request_id: String,
    status: IpcResponseStatus,
    accepted: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    reason: Option<String>,
}

fn deserialize_explicit_status<'de, D>(
    deserializer: D,
) -> std::result::Result<Option<IpcResponseStatus>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    IpcResponseStatus::deserialize(deserializer).map(Some)
}

#[derive(Debug, Clone, Deserialize)]
struct IncomingIpcHandshakeResponse {
    protocol_version: u32,
    session_id: u32,
    instance_id: String,
    request_id: String,
    #[serde(default, deserialize_with = "deserialize_explicit_status")]
    status: Option<IpcResponseStatus>,
    accepted: bool,
    #[serde(default)]
    reason: Option<String>,
}

/// 读取当前进程所属的 Windows 登录会话 ID（非 Windows 返回 `0`；测试环境支持线程局部覆写）。
pub fn current_windows_session_id() -> Result<u32> {
    #[cfg(test)]
    if let Some(overridden) = TEST_SESSION_ID_OVERRIDE.with(|cell| cell.get()) {
        return Ok(overridden);
    }

    #[cfg(target_os = "windows")]
    {
        windows_reg::current_session_id()
    }

    #[cfg(not(target_os = "windows"))]
    {
        Ok(0)
    }
}

/// 返回指定 Windows 登录会话对应的 v2 单实例互斥锁名称。
pub fn single_instance_mutex_name_for_session(session_id: u32) -> String {
    format!("{DEFAULT_SINGLE_INSTANCE_MUTEX}.s{session_id}")
}

/// 返回指定 Windows 登录会话对应的作用域后缀（格式：`s{session_id}`）。
pub fn ipc_session_scope_suffix_for_session(session_id: u32) -> String {
    format!("s{session_id}")
}

/// 返回当前 Windows 登录会话对应的作用域后缀（格式：`s{session_id}`）。
pub fn ipc_session_scope_suffix() -> String {
    let session_id = current_windows_session_id().unwrap_or(0);
    ipc_session_scope_suffix_for_session(session_id)
}

fn sanitize_scoped_filename_component(raw: &str, fallback: &str) -> String {
    let cleaned: String = raw
        .trim()
        .chars()
        .filter(|&c| !c.is_control() && !matches!(c, '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|'))
        .collect();
    let trimmed = cleaned.trim_matches('.');
    if trimmed.is_empty() {
        fallback.to_string()
    } else {
        trimmed.to_string()
    }
}

/// 构造按指定 Windows 登录会话隔离的数据文件名（例如 `pending_handoff_deeplinks-s1.json`）。
pub fn session_scoped_data_filename_for_session(stem: &str, ext: &str, session_id: u32) -> String {
    let clean_stem = sanitize_scoped_filename_component(stem, "session_data");
    let clean_ext = sanitize_scoped_filename_component(ext.trim_start_matches('.'), "");
    let suffix = ipc_session_scope_suffix_for_session(session_id);
    if clean_ext.is_empty() {
        format!("{clean_stem}-{suffix}")
    } else {
        format!("{clean_stem}-{suffix}.{clean_ext}")
    }
}

/// 构造按当前 Windows 登录会话隔离的数据文件名。
///
/// 若 `stem` 自带扩展名（如 `pending_handoff_deeplinks.json`），将自动在主干与扩展名之间插入 `-s{session_id}`；
/// 若不含扩展名，则返回 `{stem}-s{session_id}`。
pub fn current_session_scoped_data_filename(stem: &str) -> String {
    let session_id = current_windows_session_id().unwrap_or(0);
    let trimmed = stem.trim();
    if let Some((base, ext)) = trimmed.rsplit_once('.')
        && !base.trim().is_empty()
        && !ext.trim().is_empty()
    {
        return session_scoped_data_filename_for_session(base, ext, session_id);
    }
    session_scoped_data_filename_for_session(trimmed, "", session_id)
}

/// 返回位于 `app_data_dir()` 下、按当前 Windows 登录会话隔离的数据文件完整路径。
pub fn session_scoped_data_path(stem: &str, ext: &str) -> PathBuf {
    let session_id = current_windows_session_id().unwrap_or(0);
    app_data_dir().join(session_scoped_data_filename_for_session(
        stem, ext, session_id,
    ))
}

/// Serialize a short read-modify-write transaction for a session-scoped data slot.
pub fn with_session_data_lock<T>(stem: &str, f: impl FnOnce() -> Result<T>) -> Result<T> {
    let session_id = current_windows_session_id()?;
    let name = session_scoped_data_filename_for_session(stem, "lock", session_id);
    let dir = app_data_dir().join("session-locks");
    fs::create_dir_all(&dir).context("创建会话数据锁目录失败")?;
    let file = fs::OpenOptions::new().read(true).write(true).create(true).truncate(false)
        .open(dir.join(name)).context("打开会话数据锁失败")?;
    file.lock().context("获取会话数据锁失败")?;
    f()
}

/// 返回同用户跨 Windows 登录会话共享的 HKCU 注册表与快捷方式协调锁文件路径
/// （`%LOCALAPPDATA%\LinuxDoDesktop\registry-coord.v1.lock`）。
pub fn registry_coord_lock_path() -> PathBuf {
    dirs::data_local_dir()
        .unwrap_or_else(std::env::temp_dir)
        .join(REGISTRY_COORD_LOCK_DIR_NAME)
        .join(REGISTRY_COORD_LOCK_FILENAME)
}

/// 返回指定 Windows 登录会话对应的 v2 本地单实例深链通信状态文件路径。
pub fn ipc_state_path_for_session(session_id: u32) -> PathBuf {
    app_data_dir().join(format!("ipc-v{IPC_PROTOCOL_VERSION}-s{session_id}.json"))
}

/// 返回当前 Windows 登录会话对应的本地单实例深链通信状态文件路径。
pub fn ipc_state_path() -> PathBuf {
    let session_id = current_windows_session_id().unwrap_or(0);
    ipc_state_path_for_session(session_id)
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

/// 获取同用户跨 Windows 登录会话协调锁守卫（基于 `%LOCALAPPDATA%\LinuxDoDesktop\registry-coord.v1.lock` 排他文件锁；非 Windows 平台为空操作）。
#[cfg(target_os = "windows")]
pub(crate) struct RegistryCoordGuard {
    _file: CoordFileGuard,
    mutex: isize,
}

#[cfg(target_os = "windows")]
struct CoordFileGuard {
    handle: isize,
    locked: bool,
}

#[cfg(target_os = "windows")]
impl Drop for CoordFileGuard {
    fn drop(&mut self) {
        windows_reg::unlock_and_close_coord_file(self.handle, self.locked);
    }
}

#[cfg(target_os = "windows")]
impl Drop for RegistryCoordGuard {
    fn drop(&mut self) {
        windows_reg::release_owned_mutex(self.mutex);
    }
}

#[cfg(not(target_os = "windows"))]
pub(crate) struct RegistryCoordGuard;

pub(crate) fn acquire_registry_coord_guard() -> Result<RegistryCoordGuard> {
    let lock_path = registry_coord_lock_path();
    acquire_registry_coord_guard_with(
        &lock_path,
        #[cfg(target_os = "windows")]
        REGISTRY_COORD_WAIT_TIMEOUT_MS,
        #[cfg(not(target_os = "windows"))]
        0,
    )
}

pub(crate) fn acquire_registry_coord_guard_with(
    lock_path: &Path,
    timeout_ms: u32,
) -> Result<RegistryCoordGuard> {
    #[cfg(target_os = "windows")]
    {
        let start = Instant::now();
        let file = windows_reg::acquire_coord_file_lock(lock_path, timeout_ms)?;
        let remaining = Duration::from_millis(timeout_ms as u64).saturating_sub(start.elapsed());
        let mutex = windows_reg::acquire_legacy_registry_mutex(remaining.as_millis() as u32)?;
        Ok(RegistryCoordGuard { _file: file, mutex })
    }

    #[cfg(not(target_os = "windows"))]
    {
        let _ = (lock_path, timeout_ms);
        Ok(RegistryCoordGuard)
    }
}

/// Windows 单实例命名互斥锁守卫；持有期间阻止并发冷启动拉起双窗，释放时自动关闭句柄。
pub struct SingleInstanceGuard {
    #[cfg(target_os = "windows")]
    handle: isize,
}

impl SingleInstanceGuard {
    /// 使用当前 Windows 登录会话与 v2 协议代际对应的默认名称尝试获取单实例锁。
    /// 返回 `Ok(Some(guard))` 表示成为主实例；返回 `Ok(None)` 表示同会话同代际已有主实例在运行。
    pub fn try_acquire() -> Result<Option<Self>> {
        let session_id = current_windows_session_id()?;
        Self::try_acquire_for_session(session_id)
    }

    /// 使用指定 Windows 登录会话对应的 v2 互斥锁名称尝试获取单实例锁。
    pub fn try_acquire_for_session(session_id: u32) -> Result<Option<Self>> {
        let name = single_instance_mutex_name_for_session(session_id);
        Self::try_acquire_named(&name)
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

    /// 在指定重试窗口内尝试获取当前会话的 v2 单实例锁（用于接管刚停止监听、尚在放锁尾声的旧主实例）。
    pub fn try_acquire_with_retry(max_wait: Duration) -> Result<Option<Self>> {
        let session_id = current_windows_session_id()?;
        let name = single_instance_mutex_name_for_session(session_id);
        Self::try_acquire_named_with_retry(&name, max_wait)
    }

    /// 在指定重试窗口内尝试获取自定义名称的单实例互斥锁。
    pub fn try_acquire_named_with_retry(name: &str, max_wait: Duration) -> Result<Option<Self>> {
        let deadline = Instant::now() + max_wait;
        let mut backoff = Duration::from_millis(20);
        loop {
            if let Some(guard) = Self::try_acquire_named(name)? {
                return Ok(Some(guard));
            }
            let now = Instant::now();
            if now >= deadline {
                return Ok(None);
            }
            let sleep_dur = backoff.min(deadline - now);
            std::thread::sleep(sleep_dur);
            backoff = (backoff * 2).min(IPC_RETRY_MAX_BACKOFF);
        }
    }

    /// 显式释放当前持有的单实例互斥锁（例如监听器启动失败时绝不继续持锁运行）。
    pub fn release(self) {
        drop(self);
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
    use std::{
        fs,
        path::Path,
        time::{Duration, Instant},
    };

    use anyhow::{Context as _, Result, bail};
    use windows::{
        Win32::{
            Foundation::{
                CloseHandle, ERROR_ALREADY_EXISTS, ERROR_LOCK_VIOLATION, ERROR_SUCCESS,
                GetLastError, HANDLE, SetLastError, WAIT_ABANDONED, WAIT_OBJECT_0,
            },
            Storage::FileSystem::{
                CreateFileW, FILE_ATTRIBUTE_NORMAL, FILE_GENERIC_READ, FILE_GENERIC_WRITE,
                FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE, LOCKFILE_EXCLUSIVE_LOCK,
                LOCKFILE_FAIL_IMMEDIATELY, LockFileEx, OPEN_ALWAYS, UnlockFileEx,
            },
            System::{
                IO::OVERLAPPED,
                Registry::{
                    HKEY, HKEY_CURRENT_USER, KEY_WRITE, REG_OPTION_NON_VOLATILE, REG_SZ,
                    RegCloseKey, RegCreateKeyExW, RegSetValueExW,
                },
                RemoteDesktop::ProcessIdToSessionId,
                Threading::{CreateMutexW, GetCurrentProcessId, ReleaseMutex, WaitForSingleObject},
            },
        },
        core::PCWSTR,
    };

    use crate::deeplink::{
        APP_DEEPLINK_SCHEME, DISCOURSE_AUTH_SCHEME, REGISTRY_COORD_LOCK_POLL_STEP,
        CoordFileGuard,
    };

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

    pub(super) fn current_session_id() -> Result<u32> {
        // SAFETY: `GetCurrentProcessId` 无前置条件；`session_id` 为有效可写局部指针。
        let pid = unsafe { GetCurrentProcessId() };
        let mut session_id = 0u32;
        unsafe { ProcessIdToSessionId(pid, &mut session_id) }
            .context("调用 ProcessIdToSessionId 读取当前 Windows 登录会话 ID 失败")?;
        Ok(session_id)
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
        let lock_path = super::registry_coord_lock_path();
        register_hkcu_protocol_with_coord(
            exe_path,
            &lock_path,
            super::REGISTRY_COORD_WAIT_TIMEOUT_MS,
        )
    }

    pub(super) fn register_hkcu_protocol_with_coord(
        exe_path: &Path,
        lock_path: &Path,
        timeout_ms: u32,
    ) -> Result<()> {
        let _coord_guard = super::acquire_registry_coord_guard_with(lock_path, timeout_ms)
            .context("写入 HKCU 协议注册表前获取跨会话协调文件锁失败")?;
        register_single_protocol(DISCOURSE_AUTH_SCHEME, "URL:Discourse Protocol", exe_path)?;
        register_single_protocol(
            APP_DEEPLINK_SCHEME,
            "URL:Linux.do Desktop Protocol",
            exe_path,
        )?;
        Ok(())
    }

    pub(super) fn acquire_coord_file_lock(
        lock_path: &Path,
        timeout_ms: u32,
    ) -> Result<CoordFileGuard> {
        let path_str = lock_path.to_string_lossy();
        if path_str.trim().is_empty() || path_str.contains('\0') {
            bail!("注册表协调锁文件路径非法");
        }
        if let Some(parent) = lock_path.parent() {
            fs::create_dir_all(parent).with_context(|| {
                format!("创建注册表协调锁目录失败: {}", parent.display())
            })?;
        }

        let wide = to_wide_null(&path_str);
        // SAFETY: `wide` 为以 NUL 结尾的有效宽字符串；共享读/写/删模式保证多进程多会话可同时打开句柄并以 `LockFileEx` 竞争排他字节锁。
        let handle = unsafe {
            CreateFileW(
                PCWSTR::from_raw(wide.as_ptr()),
                (FILE_GENERIC_READ | FILE_GENERIC_WRITE).0,
                FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
                None,
                OPEN_ALWAYS,
                FILE_ATTRIBUTE_NORMAL,
                None,
            )
        }
        .with_context(|| format!("打开 Windows 注册表协调锁文件失败: {}", lock_path.display()))?;

        let deadline = Instant::now() + Duration::from_millis(timeout_ms as u64);
        let lock_violation_hr = ERROR_LOCK_VIOLATION.to_hresult();

        loop {
            let mut overlapped = OVERLAPPED::default();
            // SAFETY: `handle` 为有效文件句柄，`overlapped` 零初始化锁定第 0 字节（长度 1）；失败且非锁冲突时立即关闭句柄退出。
            let lock_res = unsafe {
                LockFileEx(
                    handle,
                    LOCKFILE_EXCLUSIVE_LOCK | LOCKFILE_FAIL_IMMEDIATELY,
                    Some(0),
                    1,
                    0,
                    &mut overlapped,
                )
            };
            if lock_res.is_ok() {
                return Ok(CoordFileGuard {
                    handle: handle.0 as isize,
                    locked: true,
                });
            }

            let err = lock_res.unwrap_err();
            if err.code() != lock_violation_hr {
                unsafe {
                    let _ = CloseHandle(handle);
                }
                return Err(err).context("请求 Windows 注册表协调文件排他锁失败");
            }

            let now = Instant::now();
            if now >= deadline {
                unsafe {
                    let _ = CloseHandle(handle);
                }
                bail!("等待注册表协调文件锁超时（{timeout_ms}ms）");
            }
            std::thread::sleep(REGISTRY_COORD_LOCK_POLL_STEP.min(deadline - now));
        }
    }

    pub(super) fn unlock_and_close_coord_file(raw: isize, locked: bool) {
        let handle = HANDLE(raw as *mut core::ffi::c_void);
        if !handle.is_invalid() {
            // SAFETY: 仅当 `acquire_coord_file_lock` 确认拿到排他锁时才配对 `UnlockFileEx`，随后关闭文件句柄。
            unsafe {
                if locked {
                    let mut overlapped = OVERLAPPED::default();
                    let _ = UnlockFileEx(handle, Some(0), 1, 0, &mut overlapped);
                }
                let _ = CloseHandle(handle);
            }
        }
    }

    pub(super) fn acquire_legacy_registry_mutex(timeout_ms: u32) -> Result<isize> {
        let name = to_wide_null("Local\\LinuxDo.Desktop.RegistryCoord.v1");
        let handle = unsafe { CreateMutexW(None, false, PCWSTR::from_raw(name.as_ptr())) }
            .context("创建旧版注册表协调互斥量失败")?;
        let result = unsafe { WaitForSingleObject(handle, timeout_ms) };
        if result != WAIT_OBJECT_0 && result != WAIT_ABANDONED {
            unsafe { let _ = CloseHandle(handle); }
            bail!("等待旧版注册表协调互斥量失败或超时: {result:?}");
        }
        Ok(handle.0 as isize)
    }

    pub(super) fn release_owned_mutex(raw: isize) {
        let handle = HANDLE(raw as *mut core::ffi::c_void);
        unsafe { let _ = ReleaseMutex(handle); let _ = CloseHandle(handle); }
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

struct ServerGateState {
    ui_ready: bool,
    shutting_down: bool,
    dedup_cache: VecDeque<(String, bool)>,
}

impl ServerGateState {
    fn new(ui_ready: bool) -> Self {
        Self {
            ui_ready,
            shutting_down: false,
            dedup_cache: VecDeque::new(),
        }
    }
}

fn lock_gate(gate: &Mutex<ServerGateState>) -> std::sync::MutexGuard<'_, ServerGateState> {
    gate.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// 主实例深链监听器守卫；支持两阶段 UI 就绪闸门、提前进入停机撤端点态，离开作用域时按序清理状态文件并停止后台监听线程。
pub struct DeepLinkServerGuard {
    port: u16,
    session_id: u32,
    instance_id: String,
    token: String,
    state_path: PathBuf,
    ui_ready: Arc<AtomicBool>,
    shutting_down: Arc<AtomicBool>,
    stop_flag: Arc<AtomicBool>,
    stop_deadline: Arc<Mutex<Option<Instant>>>,
    gate: Arc<Mutex<ServerGateState>>,
    gate_cv: Arc<Condvar>,
    thread_handle: Option<std::thread::JoinHandle<()>>,
}

impl DeepLinkServerGuard {
    /// 返回本地监听绑定的回环端口号。
    pub fn port(&self) -> u16 {
        self.port
    }

    /// 返回当前监听器所属 Windows 登录会话 ID。
    pub fn session_id(&self) -> u32 {
        self.session_id
    }

    /// 返回当前主实例监听器的唯一实例 ID。
    pub fn instance_id(&self) -> &str {
        &self.instance_id
    }

    /// 返回当前监听器绑定的状态文件路径。
    pub fn state_path(&self) -> &Path {
        &self.state_path
    }

    /// 返回当前监听器是否已标记为主窗口与消费泵就绪（可接收命令并返回 `OK`）。
    pub fn is_ui_ready(&self) -> bool {
        self.ui_ready.load(Ordering::SeqCst)
    }

    /// 标记主窗口与深链消费泵已创建并就绪，允许监听器正式接收深链命令并返回 `OK`。
    /// 若监听器已进入停机态，该调用为空操作。
    pub fn mark_ui_ready(&self) {
        let mut gate = lock_gate(&self.gate);
        if !gate.shutting_down {
            gate.ui_ready = true;
            self.ui_ready.store(true, Ordering::SeqCst);
            self.gate_cv.notify_all();
        }
    }

    /// 返回当前监听器是否已进入关窗停机状态。
    pub fn is_shutting_down(&self) -> bool {
        self.shutting_down.load(Ordering::SeqCst)
    }

    /// 进入关窗停机状态并立即撤除归属当前实例的 `ipc_state_path` 状态文件。
    ///
    /// 该操作与入队回调 `on_uri` 共用同一互斥闸门：在 `begin_shutdown()` 返回前已完成关闸与撤端点，
    /// 保证此后绝无任何在途连接再执行 `on_uri` 或返回 `OK`（停机态下仅对在途旧连接返回 `SHUTTING_DOWN`）。
    /// 注意：禁止在 `on_uri` 回调内部同步调用本方法。
    pub fn begin_shutdown(&self) {
        let mut gate = lock_gate(&self.gate);
        gate.shutting_down = true;
        self.shutting_down.store(true, Ordering::SeqCst);
        self.remove_owned_state_file_if_matches();
        self.gate_cv.notify_all();
    }

    fn remove_owned_state_file_if_matches(&self) {
        if let Ok(raw) = fs::read_to_string(&self.state_path)
            && let Ok(state) = serde_json::from_str::<IpcState>(&raw)
            && state.protocol_version == IPC_PROTOCOL_VERSION
            && state.session_id == self.session_id
            && state.instance_id == self.instance_id
            && state.port == self.port
            && state.token == self.token
        {
            let _ = fs::remove_file(&self.state_path);
        }
    }
}

impl Drop for DeepLinkServerGuard {
    fn drop(&mut self) {
        // 1. 先持闸门置停机态并撤除归属当前实例的状态文件，绝不放任后续在途连接继续入队
        self.begin_shutdown();

        // 2. 为活动与排队连接及线程退出设置共享单一绝对停机截止时间（总停机预算不超过 400ms）
        let effective_deadline = {
            let mut slot = self
                .stop_deadline
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            *slot.get_or_insert_with(|| Instant::now() + IPC_SHUTDOWN_BUDGET)
        };

        self.stop_flag.store(true, Ordering::Release);
        let addr: SocketAddr = ([127, 0, 0, 1], self.port).into();
        let wake_budget = effective_deadline.saturating_duration_since(Instant::now());
        if !wake_budget.is_zero() {
            let wake_timeout = wake_budget.min(IPC_WAKE_CONNECT_TIMEOUT);
            if let Ok(wake_stream) = TcpStream::connect_timeout(&addr, wake_timeout) {
                drop(wake_stream);
            }
        }
        if let Some(handle) = self.thread_handle.take() {
            let _ = handle.join();
        }
    }
}

/// 组合主实例守卫：封装深链监听服务守卫与单实例互斥锁守卫。
///
/// 显式 `Drop` 严格保证析构顺序：
/// 1. 先设为停机状态、撤除 `ipc_state_path` 并停止且等待监听线程退出；
/// 2. 最后才释放 `SingleInstanceGuard` 互斥锁，彻底杜绝旧主在放锁后误删新主端点文件。
pub struct PrimaryInstanceGuard {
    server: Option<DeepLinkServerGuard>,
    single_instance: Option<SingleInstanceGuard>,
}

impl PrimaryInstanceGuard {
    /// 返回主实例 UI 与消费泵是否已就绪。
    pub fn is_ui_ready(&self) -> bool {
        self.server
            .as_ref()
            .is_some_and(DeepLinkServerGuard::is_ui_ready)
    }

    /// 标记主窗口与消费泵已就绪，允许正式接收深链命令并回复 `OK`。
    pub fn mark_ui_ready(&self) {
        if let Some(server) = &self.server {
            server.mark_ui_ready();
        }
    }

    /// 在真关窗退出流程中提前将 IPC 置于停机态并撤除端点状态文件（最小化到托盘时不得调用）。
    pub fn begin_shutdown(&self) {
        if let Some(server) = &self.server {
            server.begin_shutdown();
        }
    }

    /// 返回当前主实例是否已进入关窗停机状态。
    pub fn is_shutting_down(&self) -> bool {
        self.server
            .as_ref()
            .is_some_and(DeepLinkServerGuard::is_shutting_down)
    }

    /// 返回本地深链监听绑定的回环端口号。
    pub fn port(&self) -> u16 {
        self.server
            .as_ref()
            .expect("PrimaryInstanceGuard 在析构前必持有 server")
            .port()
    }

    /// 返回当前主实例所属 Windows 登录会话 ID。
    pub fn session_id(&self) -> u32 {
        self.server
            .as_ref()
            .expect("PrimaryInstanceGuard 在析构前必持有 server")
            .session_id()
    }

    /// 返回当前主实例监听器的唯一实例 ID。
    pub fn instance_id(&self) -> &str {
        self.server
            .as_ref()
            .expect("PrimaryInstanceGuard 在析构前必持有 server")
            .instance_id()
    }

    /// 返回当前主实例绑定的状态文件路径。
    pub fn state_path(&self) -> &Path {
        self.server
            .as_ref()
            .expect("PrimaryInstanceGuard 在析构前必持有 server")
            .state_path()
    }

    /// 返回底层深链监听守卫只读引用。
    pub fn server(&self) -> &DeepLinkServerGuard {
        self.server
            .as_ref()
            .expect("PrimaryInstanceGuard 在析构前必持有 server")
    }

    /// 显式按严格有序路径释放组合主实例守卫。
    pub fn release(self) {
        drop(self);
    }
}

impl Drop for PrimaryInstanceGuard {
    fn drop(&mut self) {
        // 严格顺序：先停机撤端点、停止并等待监听循环退出，再释放 OS 单实例互斥锁
        drop(self.server.take());
        drop(self.single_instance.take());
    }
}

fn write_ipc_state_atomically(state_path: &Path, serialized: &str) -> Result<()> {
    let file_name = state_path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("ipc-v2.json");
    let tmp_name = format!("{file_name}.tmp.{}", uuid::Uuid::new_v4());
    let tmp_path = state_path.with_file_name(tmp_name);
    fs::write(&tmp_path, serialized).context("写入临时深链 IPC 状态文件失败")?;
    if let Err(err) = fs::rename(&tmp_path, state_path) {
        let _ = fs::remove_file(&tmp_path);
        return Err(err).context("原子替换深链 IPC 状态文件失败");
    }
    Ok(())
}

/// 尝试获取当前会话单实例锁并立刻启动本地深链监听服务，返回严格有序析构的组合守卫。
///
/// 若 `start_deeplink_listener` 绑定或启动失败，会自动释放已获取的 `SingleInstanceGuard` 后再返回错误，
/// 避免主实例无监听端口却继续持锁运行导致后续所有深链点击失效。
pub fn try_acquire_primary_with_listener<F>(
    on_uri: F,
) -> Result<Option<PrimaryInstanceGuard>>
where
    F: Fn(String) -> bool + Send + Sync + 'static,
{
    let session_id = current_windows_session_id()?;
    let mutex_name = single_instance_mutex_name_for_session(session_id);
    let state_path = ipc_state_path_for_session(session_id);
    try_acquire_primary_with_listener_for_session_at(&mutex_name, state_path, session_id, on_uri)
}

/// 在指定互斥锁名、状态文件路径与会话 ID 下尝试竞锁并启动监听；监听失败自动释放锁。
pub fn try_acquire_primary_with_listener_for_session_at<F>(
    mutex_name: &str,
    state_path: PathBuf,
    session_id: u32,
    on_uri: F,
) -> Result<Option<PrimaryInstanceGuard>>
where
    F: Fn(String) -> bool + Send + Sync + 'static,
{
    try_acquire_primary_with_listener_for_session_at_retry(
        mutex_name,
        state_path,
        session_id,
        Duration::ZERO,
        on_uri,
    )
}

/// 在指定重试窗口内尝试获取当前会话单实例锁并立刻启动本地深链监听服务；监听失败自动释放锁。
pub fn try_acquire_primary_with_listener_retry<F>(
    max_wait: Duration,
    on_uri: F,
) -> Result<Option<PrimaryInstanceGuard>>
where
    F: Fn(String) -> bool + Send + Sync + 'static,
{
    let session_id = current_windows_session_id()?;
    let mutex_name = single_instance_mutex_name_for_session(session_id);
    let state_path = ipc_state_path_for_session(session_id);
    try_acquire_primary_with_listener_for_session_at_retry(
        &mutex_name,
        state_path,
        session_id,
        max_wait,
        on_uri,
    )
}

/// 在指定互斥锁名、状态文件路径、会话 ID 与锁重试窗口下尝试竞锁并启动监听；监听失败自动释放锁。
pub fn try_acquire_primary_with_listener_for_session_at_retry<F>(
    mutex_name: &str,
    state_path: PathBuf,
    session_id: u32,
    lock_wait: Duration,
    on_uri: F,
) -> Result<Option<PrimaryInstanceGuard>>
where
    F: Fn(String) -> bool + Send + Sync + 'static,
{
    try_acquire_primary_inner(mutex_name, state_path, session_id, lock_wait, true, on_uri)
}

/// 两阶段启动：获取当前会话单实例锁并启动监听器，但初始处于 UI 未就绪态（`ui_ready = false`）。
///
/// 须在主窗口创建且事件消费泵挂载完成后调用 `PrimaryInstanceGuard::mark_ui_ready()` 开放正式收件；
/// 若开窗失败，请调用 `begin_shutdown()` 后释放守卫。
pub fn try_acquire_primary_with_ui_gate<F>(
    on_uri: F,
) -> Result<Option<PrimaryInstanceGuard>>
where
    F: Fn(String) -> bool + Send + Sync + 'static,
{
    let session_id = current_windows_session_id()?;
    let mutex_name = single_instance_mutex_name_for_session(session_id);
    let state_path = ipc_state_path_for_session(session_id);
    try_acquire_primary_with_ui_gate_for_session_at(&mutex_name, state_path, session_id, on_uri)
}

/// 两阶段启动（带锁重试窗口）：获取单实例锁并启动带 UI 就绪闸门的监听器。
pub fn try_acquire_primary_with_ui_gate_retry<F>(
    max_wait: Duration,
    on_uri: F,
) -> Result<Option<PrimaryInstanceGuard>>
where
    F: Fn(String) -> bool + Send + Sync + 'static,
{
    let session_id = current_windows_session_id()?;
    let mutex_name = single_instance_mutex_name_for_session(session_id);
    let state_path = ipc_state_path_for_session(session_id);
    try_acquire_primary_with_ui_gate_for_session_at_retry(
        &mutex_name,
        state_path,
        session_id,
        max_wait,
        on_uri,
    )
}

/// 两阶段启动（指定互斥锁名、状态文件与会话 ID）：初始处于 UI 未就绪态。
pub fn try_acquire_primary_with_ui_gate_for_session_at<F>(
    mutex_name: &str,
    state_path: PathBuf,
    session_id: u32,
    on_uri: F,
) -> Result<Option<PrimaryInstanceGuard>>
where
    F: Fn(String) -> bool + Send + Sync + 'static,
{
    try_acquire_primary_with_ui_gate_for_session_at_retry(
        mutex_name,
        state_path,
        session_id,
        Duration::ZERO,
        on_uri,
    )
}

/// 两阶段启动（指定互斥锁名、状态文件、会话 ID 与锁重试窗口）：初始处于 UI 未就绪态。
pub fn try_acquire_primary_with_ui_gate_for_session_at_retry<F>(
    mutex_name: &str,
    state_path: PathBuf,
    session_id: u32,
    lock_wait: Duration,
    on_uri: F,
) -> Result<Option<PrimaryInstanceGuard>>
where
    F: Fn(String) -> bool + Send + Sync + 'static,
{
    try_acquire_primary_inner(mutex_name, state_path, session_id, lock_wait, false, on_uri)
}

fn try_acquire_primary_inner<F>(
    mutex_name: &str,
    state_path: PathBuf,
    session_id: u32,
    lock_wait: Duration,
    initial_ui_ready: bool,
    on_uri: F,
) -> Result<Option<PrimaryInstanceGuard>>
where
    F: Fn(String) -> bool + Send + Sync + 'static,
{
    let guard_opt = if lock_wait.is_zero() {
        SingleInstanceGuard::try_acquire_named(mutex_name)?
    } else {
        SingleInstanceGuard::try_acquire_named_with_retry(mutex_name, lock_wait)?
    };
    let Some(guard) = guard_opt else {
        return Ok(None);
    };
    match start_deeplink_listener_inner(state_path, session_id, initial_ui_ready, on_uri) {
        Ok(server) => Ok(Some(PrimaryInstanceGuard {
            server: Some(server),
            single_instance: Some(guard),
        })),
        Err(err) => {
            guard.release();
            Err(err)
        }
    }
}

/// 启动默认当前会话路径的单实例深链监听服务（v2 握手与身份确认）。
/// 回调 `on_uri` 返回 `true` 表示主实例已成功接收/入队，监听器才返回带实例确认的 ACK；否则明确拒绝。
pub fn start_deeplink_listener<F>(on_uri: F) -> Result<DeepLinkServerGuard>
where
    F: Fn(String) -> bool + Send + Sync + 'static,
{
    let session_id = current_windows_session_id()?;
    start_deeplink_listener_for_session_at(
        ipc_state_path_for_session(session_id),
        session_id,
        on_uri,
    )
}

/// 在指定状态文件位置启动当前会话的单实例深链监听服务（便于测试隔离）。
pub fn start_deeplink_listener_at<F>(
    state_path: PathBuf,
    on_uri: F,
) -> Result<DeepLinkServerGuard>
where
    F: Fn(String) -> bool + Send + Sync + 'static,
{
    let session_id = current_windows_session_id()?;
    start_deeplink_listener_for_session_at(state_path, session_id, on_uri)
}

/// 在指定状态文件位置与显式会话 ID 下启动单实例深链监听服务（便于多会话隔离测试）。
pub fn start_deeplink_listener_for_session_at<F>(
    state_path: PathBuf,
    session_id: u32,
    on_uri: F,
) -> Result<DeepLinkServerGuard>
where
    F: Fn(String) -> bool + Send + Sync + 'static,
{
    start_deeplink_listener_inner(state_path, session_id, true, on_uri)
}

/// 启动带两阶段 UI 就绪闸门的默认会话深链监听服务（初始 `ui_ready = false`，须调用 `mark_ui_ready()` 后才入队回 `OK`）。
pub fn start_deeplink_listener_with_ui_gate<F>(on_uri: F) -> Result<DeepLinkServerGuard>
where
    F: Fn(String) -> bool + Send + Sync + 'static,
{
    let session_id = current_windows_session_id()?;
    start_deeplink_listener_for_session_at_with_ui_gate(
        ipc_state_path_for_session(session_id),
        session_id,
        on_uri,
    )
}

/// 在指定状态文件位置启动带 UI 就绪闸门的当前会话深链监听服务。
pub fn start_deeplink_listener_at_with_ui_gate<F>(
    state_path: PathBuf,
    on_uri: F,
) -> Result<DeepLinkServerGuard>
where
    F: Fn(String) -> bool + Send + Sync + 'static,
{
    let session_id = current_windows_session_id()?;
    start_deeplink_listener_for_session_at_with_ui_gate(state_path, session_id, on_uri)
}

/// 在指定状态文件位置与显式会话 ID 下启动带 UI 就绪闸门的单实例深链监听服务。
pub fn start_deeplink_listener_for_session_at_with_ui_gate<F>(
    state_path: PathBuf,
    session_id: u32,
    on_uri: F,
) -> Result<DeepLinkServerGuard>
where
    F: Fn(String) -> bool + Send + Sync + 'static,
{
    start_deeplink_listener_inner(state_path, session_id, false, on_uri)
}

fn start_deeplink_listener_inner<F>(
    state_path: PathBuf,
    session_id: u32,
    initial_ui_ready: bool,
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
    let instance_id = uuid::Uuid::new_v4().to_string();
    let token = uuid::Uuid::new_v4().to_string();

    let state = IpcState {
        protocol_version: IPC_PROTOCOL_VERSION,
        session_id,
        instance_id: instance_id.clone(),
        port,
        token: token.clone(),
        pid: std::process::id(),
    };
    let serialized = serde_json::to_string(&state).context("序列化深链 IPC 状态失败")?;
    write_ipc_state_atomically(&state_path, &serialized)?;

    let ui_ready = Arc::new(AtomicBool::new(initial_ui_ready));
    let shutting_down = Arc::new(AtomicBool::new(false));
    let stop_flag = Arc::new(AtomicBool::new(false));
    let stop_deadline = Arc::new(Mutex::new(None));
    let gate = Arc::new(Mutex::new(ServerGateState::new(initial_ui_ready)));
    let gate_cv = Arc::new(Condvar::new());
    let shared = Arc::new(SharedListenerState {
        session_id,
        instance_id: instance_id.clone(),
        token: token.clone(),
        shutting_down: shutting_down.clone(),
        stop_flag: stop_flag.clone(),
        stop_deadline: stop_deadline.clone(),
        gate: gate.clone(),
        gate_cv: gate_cv.clone(),
        workers: Mutex::new(WorkerPoolState {
            active_workers: 0,
            handover_conns: Vec::new(),
        }),
        workers_cv: Condvar::new(),
        on_uri,
    });
    let thread_shared = shared.clone();

    let spawn_res = std::thread::Builder::new()
        .name("linuxdo-deeplink-ipc".to_string())
        .spawn(move || {
            let ctx = thread_shared.as_ctx();
            let worker_sync = (&thread_shared.workers, &thread_shared.workers_cv);

            loop {
                if thread_shared.stop_flag.load(Ordering::Acquire) {
                    let deadline = read_stop_deadline(&thread_shared.stop_deadline);
                    drain_pending_ipc_connections_with_workers(
                        &listener,
                        None,
                        &ctx,
                        deadline,
                        Some(worker_sync),
                    );
                    break;
                }
                if thread_shared.shutting_down.load(Ordering::Acquire) {
                    drain_pending_ipc_connections_with_workers(
                        &listener,
                        None,
                        &ctx,
                        Instant::now() + IPC_SHUTDOWN_BUDGET,
                        Some(worker_sync),
                    );
                    if thread_shared.stop_flag.load(Ordering::Acquire) {
                        break;
                    }
                }

                // Leave excess connections in the bounded kernel backlog.
                if thread_shared.workers.lock().unwrap_or_else(|p| p.into_inner()).active_workers
                    >= IPC_MAX_CONCURRENT_WORKERS + IPC_MAX_OVERLOAD_WORKERS
                {
                    std::thread::sleep(IPC_READ_POLL_STEP);
                    continue;
                }

                match listener.accept() {
                    Ok((stream, _)) => {
                        if thread_shared.stop_flag.load(Ordering::Acquire)
                            || thread_shared.shutting_down.load(Ordering::Acquire)
                        {
                            let deadline = if thread_shared.stop_flag.load(Ordering::Acquire) {
                                read_stop_deadline(&thread_shared.stop_deadline)
                            } else {
                                Instant::now() + IPC_SHUTDOWN_BUDGET
                            };
                            drain_pending_ipc_connections_with_workers(
                                &listener,
                                Some((stream, Vec::new())),
                                &ctx,
                                deadline,
                                Some(worker_sync),
                            );
                            if thread_shared.stop_flag.load(Ordering::Acquire) {
                                break;
                            }
                            continue;
                        }

                        let deadline = Instant::now() + IPC_TIMEOUT;
                        let overloaded = {
                            let mut pool = thread_shared.workers.lock()
                                .unwrap_or_else(|poisoned| poisoned.into_inner());
                            let overloaded = pool.active_workers >= IPC_MAX_CONCURRENT_WORKERS;
                            pool.active_workers += 1;
                            overloaded
                        };
                        spawn_ipc_connection_worker(stream, thread_shared.clone(), deadline, overloaded);
                    }
                    Err(_) => {
                        if thread_shared.stop_flag.load(Ordering::Acquire) {
                            let deadline = read_stop_deadline(&thread_shared.stop_deadline);
                            drain_pending_ipc_connections_with_workers(
                                &listener,
                                None,
                                &ctx,
                                deadline,
                                Some(worker_sync),
                            );
                            break;
                        }
                    }
                }
            }

            // 等待所有在途 worker 在停机截止预算附近收敛退出，避免残留线程继续访问状态
            let wait_until =
                read_stop_deadline(&thread_shared.stop_deadline) + Duration::from_millis(25);
            let mut pool = thread_shared
                .workers
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            while pool.active_workers > 0 {
                let now = Instant::now();
                if now >= wait_until {
                    break;
                }
                let (next_pool, wait_res) = thread_shared
                    .workers_cv
                    .wait_timeout(pool, wait_until - now)
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                pool = next_pool;
                if wait_res.timed_out() {
                    break;
                }
            }
        });

    let thread_handle = match spawn_res {
        Ok(handle) => handle,
        Err(err) => {
            let _ = fs::remove_file(&state_path);
            return Err(err).context("启动深链监听线程失败");
        }
    };

    info!(
        port,
        session_id,
        instance_id = %instance_id,
        ui_ready = initial_ui_ready,
        "本地深链 v2 单实例监听已就绪"
    );
    Ok(DeepLinkServerGuard {
        port,
        session_id,
        instance_id,
        token,
        state_path,
        ui_ready,
        shutting_down,
        stop_flag,
        stop_deadline,
        gate,
        gate_cv,
        thread_handle: Some(thread_handle),
    })
}

struct WorkerPoolState {
    active_workers: usize,
    handover_conns: Vec<(TcpStream, Vec<u8>)>,
}

struct SharedListenerState<F> {
    session_id: u32,
    instance_id: String,
    token: String,
    shutting_down: Arc<AtomicBool>,
    stop_flag: Arc<AtomicBool>,
    stop_deadline: Arc<Mutex<Option<Instant>>>,
    gate: Arc<Mutex<ServerGateState>>,
    gate_cv: Arc<Condvar>,
    workers: Mutex<WorkerPoolState>,
    workers_cv: Condvar,
    on_uri: F,
}

impl<F> SharedListenerState<F> {
    fn as_ctx(&self) -> ServerConnectionContext<'_, F> {
        ServerConnectionContext {
            session_id: self.session_id,
            instance_id: &self.instance_id,
            token: &self.token,
            shutting_down: &self.shutting_down,
            stop_flag: &self.stop_flag,
            stop_deadline: &self.stop_deadline,
            gate: &self.gate,
            gate_cv: &self.gate_cv,
            on_uri: &self.on_uri,
        }
    }
}

struct WorkerActiveGuard<F> {
    shared: Arc<SharedListenerState<F>>,
}

impl<F> Drop for WorkerActiveGuard<F> {
    fn drop(&mut self) {
        let mut pool = self
            .shared
            .workers
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        pool.active_workers = pool.active_workers.saturating_sub(1);
        self.shared.workers_cv.notify_all();
    }
}

fn spawn_ipc_connection_worker<F>(stream: TcpStream, shared: Arc<SharedListenerState<F>>, deadline: Instant, overloaded: bool)
where
    F: Fn(String) -> bool + Send + Sync + 'static,
{
    let fallback_shared = shared.clone();
    let spawn_res = std::thread::Builder::new()
        .name("linuxdo-deeplink-conn".to_string())
        .spawn(move || {
            let _worker_guard = WorkerActiveGuard {
                shared: shared.clone(),
            };
            let ctx = shared.as_ctx();
            if let Some(handover) = handle_ipc_connection(stream, &ctx, deadline, overloaded) {
                if shared.stop_flag.load(Ordering::Acquire) {
                    let mut pool = shared
                        .workers
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner());
                    pool.handover_conns.push(handover);
                    shared.workers_cv.notify_all();
                } else {
                    let (pending_stream, pending_buf) = handover;
                    let remaining_handover = drain_single_connection_until_shutdown(
                        pending_stream,
                        pending_buf,
                        &ctx,
                        Instant::now() + IPC_SHUTDOWN_BUDGET,
                    );
                    if let Some(leftover) = remaining_handover {
                        let mut pool = shared
                            .workers
                            .lock()
                            .unwrap_or_else(|poisoned| poisoned.into_inner());
                        pool.handover_conns.push(leftover);
                        shared.workers_cv.notify_all();
                    }
                }
            }
        });

    if let Err(err) = spawn_res {
        warn!("创建深链 IPC 连接处理线程失败，按退化忙拒绝处理: {err}");
        let mut pool = fallback_shared
            .workers
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        pool.active_workers = pool.active_workers.saturating_sub(1);
        fallback_shared.workers_cv.notify_all();
    }
}

fn drain_single_connection_until_shutdown<F>(
    stream: TcpStream,
    buf: Vec<u8>,
    ctx: &ServerConnectionContext<'_, F>,
    initial_deadline: Instant,
) -> Option<(TcpStream, Vec<u8>)>
where
    F: Fn(String) -> bool,
{
    if stream.set_nonblocking(true).is_err() {
        return None;
    }
    let max_bytes = (IPC_MAX_LINE_BYTES as usize) * 2;
    let now = Instant::now();
    let mut pending = vec![PendingIpcConnection::new(
        stream,
        buf,
        initial_deadline.min(now + IPC_STOP_CONN_HANDSHAKE_GRACE),
    )];

    loop {
        if ctx.stop_flag.load(Ordering::Acquire) {
            return pending
                .pop()
                .map(|conn| (conn.stream, conn.read_buf));
        }
        let now = Instant::now();
        if now >= initial_deadline {
            return None;
        }
        let progressed = step_pending_ipc_connections(&mut pending, ctx, initial_deadline, max_bytes);
        if pending.is_empty() {
            return None;
        }
        if !progressed {
            let remaining = initial_deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return None;
            }
            std::thread::sleep(remaining.min(Duration::from_millis(2)));
        }
    }
}

struct ServerConnectionContext<'a, F> {
    session_id: u32,
    instance_id: &'a str,
    token: &'a str,
    shutting_down: &'a AtomicBool,
    stop_flag: &'a AtomicBool,
    stop_deadline: &'a Mutex<Option<Instant>>,
    gate: &'a Mutex<ServerGateState>,
    gate_cv: &'a Condvar,
    on_uri: &'a F,
}

fn read_stop_deadline(slot: &Mutex<Option<Instant>>) -> Instant {
    slot.lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .unwrap_or_else(|| Instant::now() + IPC_SHUTDOWN_BUDGET)
}

struct PendingIpcConnection<S = TcpStream> {
    stream: S,
    read_buf: Vec<u8>,
    write_buf: Vec<u8>,
    written_pos: usize,
    read_deadline: Instant,
}

impl<S> PendingIpcConnection<S> {
    fn new(stream: S, read_buf: Vec<u8>, read_deadline: Instant) -> Self {
        Self {
            stream,
            read_buf,
            write_buf: Vec::new(),
            written_pos: 0,
            read_deadline,
        }
    }
}

enum NonblockingWriteStatus {
    Completed,
    WouldBlock,
    Failed,
}

fn advance_nonblocking_write<W: Write>(
    writer: &mut W,
    write_buf: &[u8],
    written_pos: &mut usize,
    deadline: Instant,
    progressed: &mut bool,
) -> NonblockingWriteStatus {
    while *written_pos < write_buf.len() {
        if Instant::now() >= deadline {
            return NonblockingWriteStatus::WouldBlock;
        }
        match writer.write(&write_buf[*written_pos..]) {
            Ok(0) => return NonblockingWriteStatus::Failed,
            Ok(n) => {
                *written_pos += n;
                *progressed = true;
            }
            Err(err) if err.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => {
                return NonblockingWriteStatus::WouldBlock;
            }
            Err(err) if err.kind() == std::io::ErrorKind::WriteZero => {
                return NonblockingWriteStatus::Failed;
            }
            Err(_) => return NonblockingWriteStatus::Failed,
        }
    }
    NonblockingWriteStatus::Completed
}

fn serialize_handshake_response_line(resp: &IpcHandshakeResponse) -> Option<Vec<u8>> {
    serde_json::to_string(resp).ok().map(|mut s| {
        s.push('\n');
        s.into_bytes()
    })
}

fn step_pending_ipc_connections<S, F>(
    pending: &mut Vec<PendingIpcConnection<S>>,
    ctx: &ServerConnectionContext<'_, F>,
    effective_deadline: Instant,
    max_bytes: usize,
) -> bool
where
    S: Read + Write,
    F: Fn(String) -> bool,
{
    let mut progressed = false;
    let mut chunk = [0u8; 1024];
    let mut next_pending = Vec::with_capacity(pending.len());

    for mut conn in pending.drain(..) {
        if Instant::now() >= effective_deadline {
            break;
        }

        if conn.write_buf.is_empty() {
            let mut eof = false;
            let mut io_err = false;

            if !conn.read_buf.contains(&b'\n') && conn.read_buf.len() < max_bytes {
                loop {
                    if Instant::now() >= effective_deadline {
                        break;
                    }
                    match conn.stream.read(&mut chunk) {
                        Ok(0) => {
                            eof = true;
                            break;
                        }
                        Ok(n) => {
                            progressed = true;
                            let take = n.min(max_bytes - conn.read_buf.len());
                            conn.read_buf.extend_from_slice(&chunk[..take]);
                            if conn.read_buf.contains(&b'\n') || conn.read_buf.len() >= max_bytes {
                                break;
                            }
                        }
                        Err(err) if err.kind() == std::io::ErrorKind::Interrupted => continue,
                        Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => break,
                        Err(_) => {
                            io_err = true;
                            break;
                        }
                    }
                }
            }

            if let Some(newline_pos) = conn.read_buf.iter().position(|&b| b == b'\n') {
                conn.read_buf.truncate(newline_pos + 1);
                let resp = match String::from_utf8(std::mem::take(&mut conn.read_buf)) {
                    Ok(line) => build_response_for_request_line(&line, ctx, true, effective_deadline, false),
                    Err(_) => build_rejected_response(
                        ctx.session_id,
                        ctx.instance_id,
                        String::new(),
                        "incomplete_handshake",
                    ),
                };
                if let Some(bytes) = serialize_handshake_response_line(&resp) {
                    conn.write_buf = bytes;
                    conn.written_pos = 0;
                    progressed = true;
                } else {
                    progressed = true;
                    continue;
                }
            } else if conn.read_buf.len() >= max_bytes
                || ((eof || io_err) && !conn.read_buf.is_empty())
            {
                let resp = build_rejected_response(
                    ctx.session_id,
                    ctx.instance_id,
                    String::new(),
                    "incomplete_handshake",
                );
                if let Some(bytes) = serialize_handshake_response_line(&resp) {
                    conn.write_buf = bytes;
                    conn.written_pos = 0;
                    progressed = true;
                } else {
                    progressed = true;
                    continue;
                }
            } else if eof || io_err {
                progressed = true;
                continue;
            } else {
                let now = Instant::now();
                if now >= conn.read_deadline || now >= effective_deadline {
                    continue;
                }
                next_pending.push(conn);
                continue;
            }
        }

        if !conn.write_buf.is_empty() {
            match advance_nonblocking_write(
                &mut conn.stream,
                &conn.write_buf,
                &mut conn.written_pos,
                effective_deadline,
                &mut progressed,
            ) {
                NonblockingWriteStatus::Completed | NonblockingWriteStatus::Failed => {
                    continue;
                }
                NonblockingWriteStatus::WouldBlock => {
                    if Instant::now() < effective_deadline {
                        next_pending.push(conn);
                    }
                }
            }
        }
    }

    *pending = next_pending;
    progressed
}

#[allow(dead_code)]
fn drain_pending_ipc_connections<F>(
    listener: &TcpListener,
    initial_conn: Option<(TcpStream, Vec<u8>)>,
    ctx: &ServerConnectionContext<'_, F>,
    initial_deadline: Instant,
) where
    F: Fn(String) -> bool,
{
    drain_pending_ipc_connections_with_workers(listener, initial_conn, ctx, initial_deadline, None);
}

fn drain_pending_ipc_connections_with_workers<F>(
    listener: &TcpListener,
    initial_conn: Option<(TcpStream, Vec<u8>)>,
    ctx: &ServerConnectionContext<'_, F>,
    initial_deadline: Instant,
    worker_sync: Option<(&Mutex<WorkerPoolState>, &Condvar)>,
) where
    F: Fn(String) -> bool,
{
    let mut effective_deadline = if ctx.stop_flag.load(Ordering::Acquire) {
        read_stop_deadline(ctx.stop_deadline)
    } else {
        initial_deadline
    };

    let has_initial_handover = initial_conn.is_some()
        || worker_sync.is_some_and(|(pool, _)| {
            let guard = pool.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
            !guard.handover_conns.is_empty() || (ctx.stop_flag.load(Ordering::Acquire) && guard.active_workers > 0)
        });
    if Instant::now() >= effective_deadline && !has_initial_handover {
        return;
    }
    if listener.set_nonblocking(true).is_err() {
        return;
    }

    let max_bytes = (IPC_MAX_LINE_BYTES as usize) * 2;
    let mut pending: Vec<PendingIpcConnection<TcpStream>> = Vec::new();
    if let Some((stream, buf)) = initial_conn {
        let _ = stream.set_nonblocking(true);
        let now = Instant::now();
        pending.push(PendingIpcConnection::new(
            stream,
            buf,
            effective_deadline.min(now + IPC_STOP_CONN_HANDSHAKE_GRACE),
        ));
    }

    let mut total_accepted = 0usize;

    loop {
        if ctx.stop_flag.load(Ordering::Acquire) {
            effective_deadline = read_stop_deadline(ctx.stop_deadline);
        }
        if Instant::now() >= effective_deadline {
            break;
        }

        let mut progressed = false;

        // 0. 收割来自并发 worker 线程交接的半包/未响应连接
        let mut active_workers_remaining = 0usize;
        if let Some((pool_mutex, _)) = worker_sync {
            let mut pool = pool_mutex
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            active_workers_remaining = pool.active_workers;
            if !pool.handover_conns.is_empty() {
                let now = Instant::now();
                for (stream, buf) in pool.handover_conns.drain(..) {
                    let _ = stream.set_nonblocking(true);
                    pending.push(PendingIpcConnection::new(
                        stream,
                        buf,
                        effective_deadline.min(now + IPC_STOP_CONN_HANDSHAKE_GRACE),
                    ));
                    progressed = true;
                }
            }
        }

        // 1. 非阻塞排干当前积压连接队列（直到配额、截止时间或 WouldBlock），全程保持连接为非阻塞模式
        while pending.len() < IPC_MAX_PENDING_DRAIN && total_accepted < IPC_MAX_TOTAL_DRAIN {
            if Instant::now() >= effective_deadline {
                break;
            }
            match listener.accept() {
                Ok((stream, _)) => {
                    total_accepted += 1;
                    let _ = stream.set_nonblocking(true);
                    let now = Instant::now();
                    pending.push(PendingIpcConnection::new(
                        stream,
                        Vec::with_capacity(512),
                        effective_deadline.min(now + IPC_STOP_CONN_HANDSHAKE_GRACE),
                    ));
                    progressed = true;
                }
                Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => break,
                Err(_) => break,
            }
        }

        // 2. 同一轮询循环内对全部候选连接一并发起非阻塞读与分段非阻塞写，共用单一全局截止时间
        if step_pending_ipc_connections(&mut pending, ctx, effective_deadline, max_bytes) {
            progressed = true;
        }

        let now = Instant::now();
        if now >= effective_deadline {
            break;
        }
        let wait_for_workers = ctx.stop_flag.load(Ordering::Acquire) && active_workers_remaining > 0;
        if pending.is_empty() && !progressed && !wait_for_workers {
            break;
        }
        if !progressed {
            let earliest_conn_dl = pending
                .iter()
                .map(|c| {
                    if c.write_buf.is_empty() {
                        c.read_deadline
                    } else {
                        effective_deadline
                    }
                })
                .min()
                .unwrap_or(effective_deadline);
            let wait_until = earliest_conn_dl.min(effective_deadline);
            let remaining = wait_until.saturating_duration_since(now);
            if remaining.is_zero() {
                continue;
            }
            let step = remaining.min(Duration::from_millis(2));
            if let Some((pool_mutex, workers_cv)) = worker_sync.filter(|_| wait_for_workers) {
                let pool = pool_mutex
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                if pool.handover_conns.is_empty() && pool.active_workers > 0 {
                    let _ = workers_cv.wait_timeout(pool, step);
                }
            } else {
                std::thread::sleep(step);
            }
        }
    }

    if !ctx.stop_flag.load(Ordering::Acquire) {
        let _ = listener.set_nonblocking(false);
    }
}

fn strip_line_ending(line: &str) -> &str {
    let without_lf = line.strip_suffix('\n').unwrap_or(line);
    without_lf.strip_suffix('\r').unwrap_or(without_lf)
}

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (&x, &y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

fn effective_write_timeout(
    stop_flag: &AtomicBool,
    stop_deadline_slot: &Mutex<Option<Instant>>,
    shared_stop_deadline: Option<Instant>,
) -> Duration {
    let dl = shared_stop_deadline.or_else(|| {
        if stop_flag.load(Ordering::Acquire) {
            *stop_deadline_slot
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
        } else {
            None
        }
    });
    match dl {
        Some(deadline) => deadline
            .saturating_duration_since(Instant::now())
            .clamp(Duration::from_millis(1), IPC_TIMEOUT),
        None => IPC_TIMEOUT,
    }
}

fn send_handshake_response(
    stream: &mut TcpStream,
    resp: &IpcHandshakeResponse,
    write_timeout: Duration,
) {
    let _ = stream.set_write_timeout(Some(write_timeout));
    if let Ok(mut serialized) = serde_json::to_string(resp) {
        serialized.push('\n');
        let _ = stream.write_all(serialized.as_bytes());
        let _ = stream.flush();
    }
}

fn build_ok_response(
    session_id: u32,
    instance_id: &str,
    request_id: String,
) -> IpcHandshakeResponse {
    IpcHandshakeResponse {
        protocol_version: IPC_PROTOCOL_VERSION,
        session_id,
        instance_id: instance_id.to_string(),
        request_id,
        status: IpcResponseStatus::Ok,
        accepted: true,
        reason: None,
    }
}

fn build_shutting_down_response(
    session_id: u32,
    instance_id: &str,
    request_id: String,
    reason: &str,
) -> IpcHandshakeResponse {
    IpcHandshakeResponse {
        protocol_version: IPC_PROTOCOL_VERSION,
        session_id,
        instance_id: instance_id.to_string(),
        request_id,
        status: IpcResponseStatus::ShuttingDown,
        accepted: false,
        reason: Some(reason.to_string()),
    }
}

fn build_not_ready_response(
    session_id: u32,
    instance_id: &str,
    request_id: String,
    reason: &str,
) -> IpcHandshakeResponse {
    IpcHandshakeResponse {
        protocol_version: IPC_PROTOCOL_VERSION,
        session_id,
        instance_id: instance_id.to_string(),
        request_id,
        status: IpcResponseStatus::NotReady,
        accepted: false,
        reason: Some(reason.to_string()),
    }
}

fn build_rejected_response(
    session_id: u32,
    instance_id: &str,
    request_id: String,
    reason: &str,
) -> IpcHandshakeResponse {
    IpcHandshakeResponse {
        protocol_version: IPC_PROTOCOL_VERSION,
        session_id,
        instance_id: instance_id.to_string(),
        request_id,
        status: IpcResponseStatus::Err,
        accepted: false,
        reason: Some(reason.to_string()),
    }
}

enum ReadLineOutcome {
    Line(String),
    EofEmpty,
    Incomplete,
    HandoverToDrain(Vec<u8>),
}

fn read_request_line_with_deadline(
    stream: &mut TcpStream,
    shutting_down: &AtomicBool,
    stop_flag: &AtomicBool,
    normal_deadline: Instant,
) -> ReadLineOutcome {
    let max_bytes = (IPC_MAX_LINE_BYTES as usize) * 2;
    let mut buf = Vec::with_capacity(512);
    let mut chunk = [0u8; 1024];

    loop {
        if let Some(newline_pos) = buf.iter().position(|&b| b == b'\n') {
            buf.truncate(newline_pos + 1);
            return match String::from_utf8(buf) {
                Ok(line) => ReadLineOutcome::Line(line),
                Err(_) => ReadLineOutcome::Incomplete,
            };
        }
        if buf.len() >= max_bytes {
            return ReadLineOutcome::Incomplete;
        }

        if stop_flag.load(Ordering::Acquire) || shutting_down.load(Ordering::Acquire) {
            return ReadLineOutcome::HandoverToDrain(buf);
        }

        let now = Instant::now();
        if now >= normal_deadline {
            return if buf.is_empty() {
                ReadLineOutcome::EofEmpty
            } else {
                ReadLineOutcome::Incomplete
            };
        }

        let remaining = normal_deadline.saturating_duration_since(now);
        let step = remaining
            .min(IPC_READ_POLL_STEP)
            .max(Duration::from_millis(1));
        let _ = stream.set_read_timeout(Some(step));

        match stream.read(&mut chunk) {
            Ok(0) => {
                return if buf.is_empty() {
                    ReadLineOutcome::EofEmpty
                } else {
                    ReadLineOutcome::Incomplete
                };
            }
            Ok(n) => {
                let take = n.min(max_bytes - buf.len());
                buf.extend_from_slice(&chunk[..take]);
            }
            Err(err)
                if matches!(
                    err.kind(),
                    std::io::ErrorKind::TimedOut
                        | std::io::ErrorKind::WouldBlock
                        | std::io::ErrorKind::Interrupted
                ) =>
            {
                continue;
            }
            Err(_) => {
                return if buf.is_empty() {
                    ReadLineOutcome::EofEmpty
                } else {
                    ReadLineOutcome::Incomplete
                };
            }
        }
    }
}

fn build_response_for_request_line<F>(
    payload_line: &str,
    ctx: &ServerConnectionContext<'_, F>,
    force_shutdown: bool,
    deadline: Instant,
    overloaded: bool,
) -> IpcHandshakeResponse
where
    F: Fn(String) -> bool,
{
    let trimmed_line = strip_line_ending(payload_line).trim();
    let Ok(req) = serde_json::from_str::<IpcHandshakeRequest>(trimmed_line) else {
        warn!("拒绝非 v2 握手格式的本地深链 IPC 请求");
        return build_rejected_response(
            ctx.session_id,
            ctx.instance_id,
            String::new(),
            "invalid_handshake",
        );
    };

    let reject_reason = if req.protocol_version != IPC_PROTOCOL_VERSION {
        Some("protocol_mismatch")
    } else if req.session_id != ctx.session_id {
        Some("session_mismatch")
    } else if req.target_instance_id != ctx.instance_id {
        Some("instance_mismatch")
    } else if !constant_time_eq(req.token.as_bytes(), ctx.token.as_bytes()) {
        Some("unauthorized")
    } else if req.request_id.trim().is_empty() {
        Some("invalid_request_id")
    } else if !is_supported_deeplink(&req.uri) {
        Some("invalid_uri")
    } else {
        None
    };

    if let Some(reason) = reject_reason {
        warn!(reason, "拒绝身份或参数校验失败的本地深链 IPC 请求");
        return build_rejected_response(
            ctx.session_id,
            ctx.instance_id,
            req.request_id,
            reason,
        );
    }

    let normalized_uri = req.uri.trim().to_string();

    enum GateDecision {
        DedupHit(bool),
        ShuttingDown,
        Busy,
        NotReady { client_supports_not_ready: bool },
        Processed(bool),
    }

    // 在同一互斥闸门与条件变量内原子完成去重判定、停机/UI就绪闸门检查与 `on_uri` 入队，
    // 消除“未创建主窗口前提前回 OK”或“检查未停机 -> 窗口销毁 -> 回 OK”竞态。
    // 对不支持 `NOT_READY` 的旧版 v2 副进程（`supports_not_ready == false`），
    // 在不超出其单次连接超时预算内推迟终态回执直至 `ui_ready` 或停机；超时仍未就绪则回传旧端可识别的 `ERR`。
    let decision = {
        let mut gate = lock_gate(ctx.gate);
        if let Some((_, prev_accepted)) =
            gate.dedup_cache.iter().find(|(id, _)| id == &req.request_id)
        {
            GateDecision::DedupHit(*prev_accepted)
        } else if force_shutdown || gate.shutting_down || ctx.stop_flag.load(Ordering::Acquire) {
            GateDecision::ShuttingDown
        } else if overloaded && req.supports_not_ready {
            GateDecision::Busy
        } else {
            if !gate.ui_ready {
                let wait_grace = if req.supports_not_ready {
                    IPC_UI_READY_WAIT_GRACE
                } else {
                    IPC_TIMEOUT.saturating_sub(IPC_REPLY_RESERVE)
                };
                let wait_deadline = (Instant::now() + wait_grace).min(deadline - IPC_REPLY_RESERVE);
                while !gate.ui_ready
                    && !gate.shutting_down
                    && !ctx.stop_flag.load(Ordering::Acquire)
                {
                    let now = Instant::now();
                    if now >= wait_deadline {
                        break;
                    }
                    let (next_gate, wait_res) = ctx
                        .gate_cv
                        .wait_timeout(gate, wait_deadline - now)
                        .unwrap_or_else(|poisoned| poisoned.into_inner());
                    gate = next_gate;
                    if wait_res.timed_out() {
                        break;
                    }
                }
            }

            if let Some((_, prev_accepted)) =
                gate.dedup_cache.iter().find(|(id, _)| id == &req.request_id)
            {
                GateDecision::DedupHit(*prev_accepted)
            } else if gate.shutting_down || ctx.stop_flag.load(Ordering::Acquire) {
                GateDecision::ShuttingDown
            } else if !gate.ui_ready {
                GateDecision::NotReady {
                    client_supports_not_ready: req.supports_not_ready,
                }
            } else {
                let accepted = (ctx.on_uri)(normalized_uri);
                if accepted || !gate.shutting_down {
                    if gate.dedup_cache.len() >= IPC_DEDUP_CACHE_CAPACITY {
                        gate.dedup_cache.pop_front();
                    }
                    gate.dedup_cache
                        .push_back((req.request_id.clone(), accepted));
                    GateDecision::Processed(accepted)
                } else {
                    GateDecision::ShuttingDown
                }
            }
        }
    };

    match decision {
        GateDecision::DedupHit(true) => {
            build_ok_response(ctx.session_id, ctx.instance_id, req.request_id)
        }
        GateDecision::DedupHit(false) => build_rejected_response(
            ctx.session_id,
            ctx.instance_id,
            req.request_id,
            "enqueue_rejected",
        ),
        GateDecision::ShuttingDown => build_shutting_down_response(
            ctx.session_id,
            ctx.instance_id,
            req.request_id,
            "server_stopping",
        ),
        GateDecision::Busy => build_not_ready_response(
            ctx.session_id, ctx.instance_id, req.request_id, "server_busy",
        ),
        GateDecision::NotReady {
            client_supports_not_ready: true,
        } => build_not_ready_response(
            ctx.session_id,
            ctx.instance_id,
            req.request_id,
            "server_not_ready",
        ),
        GateDecision::NotReady {
            client_supports_not_ready: false,
        } => build_rejected_response(
            ctx.session_id,
            ctx.instance_id,
            req.request_id,
            "server_not_ready",
        ),
        GateDecision::Processed(true) => {
            debug!(request_id = %req.request_id, "收到并成功入队来自副进程的深链请求");
            build_ok_response(ctx.session_id, ctx.instance_id, req.request_id)
        }
        GateDecision::Processed(false) => {
            warn!(request_id = %req.request_id, "主实例拒绝或未能入队本地深链 IPC 请求");
            build_rejected_response(
                ctx.session_id,
                ctx.instance_id,
                req.request_id,
                "enqueue_rejected",
            )
        }
    }
}


fn handle_ipc_connection<F>(
    mut stream: TcpStream,
    ctx: &ServerConnectionContext<'_, F>,
    deadline: Instant,
    overloaded: bool,
) -> Option<(TcpStream, Vec<u8>)>
where
    F: Fn(String) -> bool,
{
    let payload_line =
        match read_request_line_with_deadline(&mut stream, ctx.shutting_down, ctx.stop_flag, deadline - IPC_REPLY_RESERVE) {
            ReadLineOutcome::Line(line) => line,
            ReadLineOutcome::EofEmpty => return None,
            ReadLineOutcome::HandoverToDrain(buf) => return Some((stream, buf)),
            ReadLineOutcome::Incomplete => {
                if ctx.stop_flag.load(Ordering::Acquire) || ctx.shutting_down.load(Ordering::Acquire)
                {
                    return Some((stream, vec![0xFF]));
                }
                let resp = build_rejected_response(
                    ctx.session_id,
                    ctx.instance_id,
                    String::new(),
                    "incomplete_handshake",
                );
                let wt = effective_write_timeout(ctx.stop_flag, ctx.stop_deadline, None);
                send_handshake_response(&mut stream, &resp, wt);
                return None;
            }
        };

    if ctx.stop_flag.load(Ordering::Acquire) {
        return Some((stream, payload_line.into_bytes()));
    }

    let force_shutdown = ctx.shutting_down.load(Ordering::Acquire);
    let resp = build_response_for_request_line(&payload_line, ctx, force_shutdown, deadline, overloaded);
    let remaining = deadline.saturating_duration_since(Instant::now()).max(Duration::from_millis(1));
    let wt = effective_write_timeout(ctx.stop_flag, ctx.stop_deadline, None).min(remaining);
    send_handshake_response(&mut stream, &resp, wt);
    None
}

#[derive(Debug)]
enum ForwardAttempt {
    Enqueued {
        instance_id: String,
        pid: Option<u32>,
        request_id: String,
    },
    ShuttingDown {
        instance_id: String,
        request_id: String,
        reason: String,
    },
    RetryableNotReady {
        reason: String,
    },
    ExplicitRejected {
        reason: String,
    },
    RetryableUnreachable {
        reason: String,
    },
    OutcomeUncertain {
        request_id: String,
        reason: String,
    },
}

fn interpret_ipc_response(
    raw_reply: &str,
    expected_session_id: u32,
    expected_instance_id: &str,
    expected_pid: u32,
    request_id: &str,
) -> ForwardAttempt {
    let reply_trimmed = strip_line_ending(raw_reply).trim();
    let Ok(resp) = serde_json::from_str::<IncomingIpcHandshakeResponse>(reply_trimmed) else {
        return ForwardAttempt::OutcomeUncertain {
            request_id: request_id.to_string(),
            reason: "主实例响应不符合 v2 实例确认格式".to_string(),
        };
    };

    let identity_matches = resp.protocol_version == IPC_PROTOCOL_VERSION
        && resp.session_id == expected_session_id
        && resp.instance_id == expected_instance_id
        && resp.request_id == request_id;
    if !identity_matches {
        return ForwardAttempt::OutcomeUncertain {
            request_id: request_id.to_string(),
            reason: "收到 IPC 回执但协议版本、会话、实例或请求 ID 核验不一致".to_string(),
        };
    }

    match resp.status {
        Some(status) => match (status, resp.accepted) {
            (IpcResponseStatus::Ok, true) => ForwardAttempt::Enqueued {
                instance_id: resp.instance_id,
                pid: Some(expected_pid),
                request_id: resp.request_id,
            },
            (IpcResponseStatus::ShuttingDown, false) => ForwardAttempt::ShuttingDown {
                instance_id: resp.instance_id,
                request_id: resp.request_id,
                reason: resp
                    .reason
                    .unwrap_or_else(|| "主实例正在关闭停机".to_string()),
            },
            (IpcResponseStatus::NotReady, false) => ForwardAttempt::RetryableNotReady {
                reason: resp
                    .reason
                    .unwrap_or_else(|| "server_not_ready".to_string()),
            },
            (IpcResponseStatus::Err, false) => ForwardAttempt::ExplicitRejected {
                reason: resp
                    .reason
                    .unwrap_or_else(|| "主实例明确拒绝入队".to_string()),
            },
            _ => ForwardAttempt::OutcomeUncertain {
                request_id: request_id.to_string(),
                reason: "主实例 IPC 回执状态与 accepted 字段语义冲突".to_string(),
            },
        },
        // 兼容同属 v2 代际但不含 `status` 字段的既有主实例回执
        None => {
            if resp.accepted {
                ForwardAttempt::Enqueued {
                    instance_id: resp.instance_id,
                    pid: Some(expected_pid),
                    request_id: resp.request_id,
                }
            } else if resp.reason.as_deref() == Some("server_stopping") {
                ForwardAttempt::ShuttingDown {
                    instance_id: resp.instance_id,
                    request_id: resp.request_id,
                    reason: "server_stopping".to_string(),
                }
            } else if resp.reason.as_deref() == Some("server_not_ready") {
                ForwardAttempt::RetryableNotReady {
                    reason: "server_not_ready".to_string(),
                }
            } else {
                ForwardAttempt::ExplicitRejected {
                    reason: resp
                        .reason
                        .unwrap_or_else(|| "主实例明确拒绝入队".to_string()),
                }
            }
        }
    }
}

fn try_forward_once(
    state_path: &Path,
    normalized_uri: &str,
    expected_session_id: u32,
    request_id: &str,
    connect_timeout: Duration,
) -> ForwardAttempt {
    let Ok(raw) = fs::read_to_string(state_path) else {
        return ForwardAttempt::RetryableUnreachable {
            reason: "IPC 状态文件不存在或不可读取".to_string(),
        };
    };
    let Ok(state) = serde_json::from_str::<IpcState>(&raw) else {
        return ForwardAttempt::RetryableUnreachable {
            reason: "IPC 状态文件格式不兼容或已损坏".to_string(),
        };
    };
    if !state.is_valid_for_session(expected_session_id) {
        return ForwardAttempt::RetryableUnreachable {
            reason: "IPC 状态与当前协议版本或 Windows 登录会话不匹配".to_string(),
        };
    }

    let addr: SocketAddr = ([127, 0, 0, 1], state.port).into();
    let Ok(mut stream) = TcpStream::connect_timeout(&addr, connect_timeout) else {
        return ForwardAttempt::RetryableUnreachable {
            reason: "无法连接主实例 IPC 监听端口".to_string(),
        };
    };

    let _ = stream.set_read_timeout(Some(IPC_TIMEOUT));
    let _ = stream.set_write_timeout(Some(IPC_TIMEOUT));

    let req = IpcHandshakeRequest {
        protocol_version: IPC_PROTOCOL_VERSION,
        session_id: expected_session_id,
        target_instance_id: state.instance_id.clone(),
        token: state.token,
        request_id: request_id.to_string(),
        uri: normalized_uri.to_string(),
        supports_not_ready: true,
    };
    let Ok(mut payload) = serde_json::to_string(&req) else {
        return ForwardAttempt::ExplicitRejected {
            reason: "序列化 IPC 握手请求失败".to_string(),
        };
    };
    payload.push('\n');

    if stream.write_all(payload.as_bytes()).is_err() || stream.flush().is_err() {
        return ForwardAttempt::OutcomeUncertain {
            request_id: request_id.to_string(),
            reason: "向主实例发送 IPC 请求时连接中断".to_string(),
        };
    }

    let mut reply = String::new();
    let mut reader = BufReader::new(stream.take(IPC_MAX_LINE_BYTES));
    match reader.read_line(&mut reply) {
        Ok(0) | Err(_) => {
            return ForwardAttempt::OutcomeUncertain {
                request_id: request_id.to_string(),
                reason: "主实例在返回有效回执前关闭连接或读取超时".to_string(),
            };
        }
        Ok(_) if !reply.ends_with('\n') => {
            return ForwardAttempt::OutcomeUncertain {
                request_id: request_id.to_string(),
                reason: "主实例返回了不完整的 IPC 响应".to_string(),
            };
        }
        Ok(_) => {}
    }

    interpret_ipc_response(
        &reply,
        expected_session_id,
        &state.instance_id,
        state.pid,
        request_id,
    )
}

/// 尝试将深链转发至当前会话正在运行的主实例并返回结构化结果（含冷启动短窗口重试）。
pub fn try_forward_deeplink_outcome(uri: &str) -> DeepLinkForwardOutcome {
    let Ok(session_id) = current_windows_session_id() else {
        return DeepLinkForwardOutcome::Unreachable {
            reason: "无法读取当前 Windows 登录会话 ID".to_string(),
        };
    };
    try_forward_deeplink_outcome_for_session_at_with_retry(
        &ipc_state_path_for_session(session_id),
        uri,
        session_id,
        IPC_COLD_START_RETRY_WINDOW,
    )
}

/// 尝试将深链转发至指定状态文件指向的当前会话主实例并返回结构化结果。
pub fn try_forward_deeplink_outcome_at(state_path: &Path, uri: &str) -> DeepLinkForwardOutcome {
    try_forward_deeplink_outcome_at_with_retry(state_path, uri, IPC_COLD_START_RETRY_WINDOW)
}

/// 在指定重试时间窗口内尝试将深链转发至当前会话的目标状态文件主实例并返回结构化结果。
pub fn try_forward_deeplink_outcome_at_with_retry(
    state_path: &Path,
    uri: &str,
    max_wait: Duration,
) -> DeepLinkForwardOutcome {
    let Ok(session_id) = current_windows_session_id() else {
        return DeepLinkForwardOutcome::Unreachable {
            reason: "无法读取当前 Windows 登录会话 ID".to_string(),
        };
    };
    try_forward_deeplink_outcome_for_session_at_with_retry(state_path, uri, session_id, max_wait)
}

/// 在指定重试时间窗口与显式会话 ID 下尝试将深链转发至目标状态文件主实例并返回结构化结果。
pub fn try_forward_deeplink_outcome_for_session_at_with_retry(
    state_path: &Path,
    uri: &str,
    session_id: u32,
    max_wait: Duration,
) -> DeepLinkForwardOutcome {
    if !is_supported_deeplink(uri) {
        return DeepLinkForwardOutcome::ExplicitRejected {
            reason: "不支持或非法的深链 URI".to_string(),
        };
    }
    let normalized_uri = uri.trim();
    let request_id = uuid::Uuid::new_v4().to_string();
    let deadline = Instant::now() + max_wait;
    let mut backoff = IPC_RETRY_INITIAL_BACKOFF;

    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        let connect_timeout = if max_wait.is_zero() {
            IPC_TIMEOUT
        } else {
            remaining.max(Duration::from_millis(20)).min(IPC_TIMEOUT)
        };

        match try_forward_once(
            state_path,
            normalized_uri,
            session_id,
            &request_id,
            connect_timeout,
        ) {
            ForwardAttempt::Enqueued {
                instance_id,
                pid,
                request_id,
            } => {
                return DeepLinkForwardOutcome::Enqueued {
                    instance_id,
                    pid,
                    request_id,
                };
            }
            ForwardAttempt::ShuttingDown {
                instance_id,
                request_id,
                reason,
            } => {
                return DeepLinkForwardOutcome::ShuttingDown {
                    instance_id,
                    request_id,
                    reason,
                };
            }
            ForwardAttempt::ExplicitRejected { reason } => {
                return DeepLinkForwardOutcome::ExplicitRejected { reason };
            }
            ForwardAttempt::OutcomeUncertain { request_id, reason } => {
                return DeepLinkForwardOutcome::OutcomeUncertain { request_id, reason };
            }
            ForwardAttempt::RetryableNotReady { reason } => {
                let now = Instant::now();
                if now >= deadline {
                    return DeepLinkForwardOutcome::ExplicitRejected { reason };
                }
                let sleep_dur = backoff.min(deadline - now);
                std::thread::sleep(sleep_dur);
                backoff = (backoff * 2).min(IPC_RETRY_MAX_BACKOFF);
            }
            ForwardAttempt::RetryableUnreachable { reason } => {
                let now = Instant::now();
                if now >= deadline {
                    return DeepLinkForwardOutcome::Unreachable { reason };
                }
                let sleep_dur = backoff.min(deadline - now);
                std::thread::sleep(sleep_dur);
                backoff = (backoff * 2).min(IPC_RETRY_MAX_BACKOFF);
            }
        }
    }
}

/// 尝试将深链转发至正在运行的主实例（兼容 `bool` 返回值接口）。
pub fn try_forward_deeplink(uri: &str) -> bool {
    try_forward_deeplink_outcome(uri).is_enqueued()
}

/// 尝试将深链转发至指定状态文件指向的主实例（兼容 `bool` 返回值接口）。
pub fn try_forward_deeplink_at(state_path: &Path, uri: &str) -> bool {
    try_forward_deeplink_outcome_at(state_path, uri).is_enqueued()
}

/// 在指定重试时间窗口内尝试将深链转发至目标状态文件对应的主实例（兼容 `bool` 返回值接口）。
pub fn try_forward_deeplink_at_with_retry(
    state_path: &Path,
    uri: &str,
    max_wait: Duration,
) -> bool {
    try_forward_deeplink_outcome_at_with_retry(state_path, uri, max_wait).is_enqueued()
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

    struct SessionIdOverrideGuard(Option<u32>);

    impl SessionIdOverrideGuard {
        fn set(session_id: u32) -> Self {
            let prev = TEST_SESSION_ID_OVERRIDE.with(|cell| cell.replace(Some(session_id)));
            Self(prev)
        }
    }

    impl Drop for SessionIdOverrideGuard {
        fn drop(&mut self) {
            TEST_SESSION_ID_OVERRIDE.with(|cell| cell.set(self.0));
        }
    }

    #[test]
    fn forwards_deeplink_end_to_end_and_rejects_bad_token_and_legacy_protocol() {
        let temp_dir = app_data_dir().join(format!("test-ipc-{}", uuid::Uuid::new_v4()));
        let state_path = temp_dir.join("ipc-v2-s1.json");
        let _session_guard = SessionIdOverrideGuard::set(1);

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

        let outcome1 = try_forward_deeplink_outcome_at(&state_path, auth_cb);
        match &outcome1 {
            DeepLinkForwardOutcome::Enqueued {
                instance_id,
                pid,
                request_id,
            } => {
                assert_eq!(instance_id, guard.instance_id());
                assert_eq!(*pid, Some(std::process::id()));
                assert!(!request_id.is_empty());
            }
            other => panic!("期望 Enqueued，实际得到: {other:?}"),
        }
        assert!(try_forward_deeplink_at(&state_path, &notif_uri));

        // 1. 旧版两行纯文本请求必须被拒绝且不触发入队
        let addr: SocketAddr = ([127, 0, 0, 1], guard.port).into();
        let mut legacy = TcpStream::connect_timeout(&addr, IPC_TIMEOUT).unwrap();
        legacy
            .write_all(format!("{}\n{auth_cb}\n", guard.token).as_bytes())
            .unwrap();
        let mut legacy_reply = String::new();
        BufReader::new(legacy).read_line(&mut legacy_reply).unwrap();
        let legacy_resp: IpcHandshakeResponse =
            serde_json::from_str(strip_line_ending(&legacy_reply)).unwrap();
        assert_eq!(legacy_resp.status, IpcResponseStatus::Err);
        assert!(!legacy_resp.accepted);
        assert_eq!(legacy_resp.protocol_version, IPC_PROTOCOL_VERSION);
        assert_eq!(legacy_resp.session_id, 1);
        assert_eq!(legacy_resp.instance_id, guard.instance_id());
        assert_eq!(legacy_resp.reason.as_deref(), Some("invalid_handshake"));

        // 2. 篡改 token 的 v2 请求应被拒绝
        let bad_token_req = IpcHandshakeRequest {
            protocol_version: IPC_PROTOCOL_VERSION,
            session_id: 1,
            target_instance_id: guard.instance_id().to_string(),
            token: "wrong-token".to_string(),
            request_id: uuid::Uuid::new_v4().to_string(),
            uri: auth_cb.to_string(),
            supports_not_ready: true,
        };
        let mut rogue = TcpStream::connect_timeout(&addr, IPC_TIMEOUT).unwrap();
        rogue
            .write_all(format!("{}\n", serde_json::to_string(&bad_token_req).unwrap()).as_bytes())
            .unwrap();
        let mut reply = String::new();
        BufReader::new(rogue).read_line(&mut reply).unwrap();
        let resp: IpcHandshakeResponse = serde_json::from_str(strip_line_ending(&reply)).unwrap();
        assert_eq!(resp.status, IpcResponseStatus::Err);
        assert!(!resp.accepted);
        assert_eq!(resp.protocol_version, IPC_PROTOCOL_VERSION);
        assert_eq!(resp.session_id, 1);
        assert_eq!(resp.instance_id, guard.instance_id());
        assert_eq!(resp.request_id, bad_token_req.request_id);
        assert_eq!(resp.reason.as_deref(), Some("unauthorized"));

        // 3. 重复相同的 request_id 应幂等返回相同 ACK 而不重复投递回调
        let dup_req_id = uuid::Uuid::new_v4().to_string();
        let dup_req = IpcHandshakeRequest {
            protocol_version: IPC_PROTOCOL_VERSION,
            session_id: 1,
            target_instance_id: guard.instance_id().to_string(),
            token: guard.token.clone(),
            request_id: dup_req_id.clone(),
            uri: notif_uri.clone(),
            supports_not_ready: true,
        };
        for _ in 0..2 {
            let mut s = TcpStream::connect_timeout(&addr, IPC_TIMEOUT).unwrap();
            s.write_all(format!("{}\n", serde_json::to_string(&dup_req).unwrap()).as_bytes())
                .unwrap();
            let mut r = String::new();
            BufReader::new(s).read_line(&mut r).unwrap();
            let parsed: IpcHandshakeResponse = serde_json::from_str(strip_line_ending(&r)).unwrap();
            assert_eq!(parsed.status, IpcResponseStatus::Ok);
            assert!(parsed.accepted);
            assert_eq!(parsed.request_id, dup_req_id);
        }

        let entries = received.lock().unwrap();
        assert_eq!(
            entries.as_slice(),
            &[auth_cb, notif_uri.as_str(), notif_uri.as_str()]
        );

        drop(guard);
        let _ = fs::remove_dir_all(&temp_dir);
    }

    #[test]
    fn ipc_returns_explicit_rejected_when_callback_fails_or_uri_invalid() {
        let temp_dir = app_data_dir().join(format!("test-ipc-nack-{}", uuid::Uuid::new_v4()));
        let state_path = temp_dir.join("ipc-v2-s9.json");
        let _session_guard = SessionIdOverrideGuard::set(9);

        let guard = start_deeplink_listener_at(state_path.clone(), |_uri| false)
            .expect("启动测试 IPC 服务失败");

        let notif_uri = build_notifications_panel_deeplink(ForumSite::LinuxDo, Some(7)).unwrap();
        let outcome = try_forward_deeplink_outcome_at(&state_path, &notif_uri);
        assert!(matches!(
            outcome,
            DeepLinkForwardOutcome::ExplicitRejected { ref reason } if reason == "enqueue_rejected"
        ));
        assert!(!outcome.should_attempt_takeover());
        assert!(!try_forward_deeplink_at(&state_path, &notif_uri));

        let invalid_outcome =
            try_forward_deeplink_outcome_at(&state_path, "https://linux.do/invalid");
        assert!(matches!(
            invalid_outcome,
            DeepLinkForwardOutcome::ExplicitRejected { .. }
        ));
        assert!(!invalid_outcome.should_attempt_takeover());

        drop(guard);
        let _ = fs::remove_dir_all(&temp_dir);
    }

    #[test]
    fn isolates_sessions_legacy_ipc_and_verifies_instance_identity() {
        let temp_dir = app_data_dir().join(format!("test-ipc-iso-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&temp_dir).unwrap();

        // 验证默认状态文件路径包含 v2 代际与会话号，与旧版 ipc.json 隔离
        {
            let _s10 = SessionIdOverrideGuard::set(10);
            let p10 = ipc_state_path();
            assert_eq!(p10.file_name().and_then(|n| n.to_str()), Some("ipc-v2-s10.json"));
            assert_eq!(
                single_instance_mutex_name_for_session(10),
                "Local\\LinuxDo.Desktop.SingleInstance.v2.s10"
            );
            assert_eq!(ipc_session_scope_suffix(), "s10");
            assert_eq!(
                current_session_scoped_data_filename("pending_handoff_deeplinks"),
                "pending_handoff_deeplinks-s10"
            );
            assert_eq!(
                current_session_scoped_data_filename("pending_handoff_deeplinks.json"),
                "pending_handoff_deeplinks-s10.json"
            );
            assert_eq!(
                session_scoped_data_path("pending_handoff_deeplinks", "json"),
                app_data_dir().join("pending_handoff_deeplinks-s10.json")
            );
        }
        {
            let _s20 = SessionIdOverrideGuard::set(20);
            let p20 = ipc_state_path();
            assert_eq!(p20.file_name().and_then(|n| n.to_str()), Some("ipc-v2-s20.json"));
            assert_eq!(ipc_session_scope_suffix(), "s20");
            assert_eq!(
                current_session_scoped_data_filename("pending_handoff_deeplinks.json"),
                "pending_handoff_deeplinks-s20.json"
            );
            assert_eq!(
                session_scoped_data_path("pending_handoff_deeplinks", "json"),
                app_data_dir().join("pending_handoff_deeplinks-s20.json")
            );
        }
        assert_ne!(
            session_scoped_data_filename_for_session("pending_handoff_deeplinks", "json", 10),
            session_scoped_data_filename_for_session("pending_handoff_deeplinks", "json", 20)
        );
        // 清洗异常路径字符，防止作用域数据文件名逃逸目录
        assert_eq!(
            session_scoped_data_filename_for_session("../evil\\handoff", ".json", 7),
            "evil_handoff-s7.json".replace('_', "")
        );

        // 读取实际 Windows 会话 ID 在当前平台应成功（非 Windows 返 0）
        assert!(current_windows_session_id().is_ok());

        // 非 Windows 平台互斥降级始终返回 Some，此处仅校验调用不报错；真实 OS 互斥竞争由 #[cfg(windows)] 测试覆盖
        let lock_s1 = SingleInstanceGuard::try_acquire_for_session(999_101)
            .unwrap()
            .expect("会话 999101 应可独立抢锁");
        let lock_s2 = SingleInstanceGuard::try_acquire_for_session(999_102)
            .unwrap()
            .expect("会话 999102 应与会话 999101 隔离并独立抢锁");
        #[cfg(windows)]
        assert!(
            SingleInstanceGuard::try_acquire_for_session(999_101)
                .unwrap()
                .is_none(),
            "同会话重复抢锁必须被拒绝"
        );
        lock_s2.release();
        lock_s1.release();

        let state_s1 = temp_dir.join("ipc-v2-s1.json");
        let received_s1 = Arc::new(Mutex::new(Vec::<String>::new()));
        let received_s1_clone = received_s1.clone();
        let guard_s1 = start_deeplink_listener_for_session_at(state_s1.clone(), 1, move |uri| {
            received_s1_clone.lock().unwrap().push(uri);
            true
        })
        .unwrap();

        let notif_uri = build_notifications_panel_deeplink(ForumSite::LinuxDo, Some(1)).unwrap();

        // 跨会话：会话 2 即使读取到会话 1 的状态文件，也必须在连接前拒绝（Unreachable）
        let cross_session = try_forward_deeplink_outcome_for_session_at_with_retry(
            &state_s1,
            &notif_uri,
            2,
            Duration::from_millis(20),
        );
        assert!(matches!(
            cross_session,
            DeepLinkForwardOutcome::Unreachable { .. }
        ));
        assert!(cross_session.should_attempt_takeover());
        assert!(received_s1.lock().unwrap().is_empty());

        // 旧版 ipc.json（缺 protocol_version/session_id/instance_id）被视作无效端点 -> Unreachable
        let legacy_state_path = temp_dir.join("legacy.json");
        fs::write(
            &legacy_state_path,
            format!(r#"{{"port":{},"token":"abc","pid":1234}}"#, guard_s1.port()),
        )
        .unwrap();
        let legacy_outcome = try_forward_deeplink_outcome_for_session_at_with_retry(
            &legacy_state_path,
            &notif_uri,
            1,
            Duration::from_millis(20),
        );
        assert!(matches!(
            legacy_outcome,
            DeepLinkForwardOutcome::Unreachable { .. }
        ));

        // 冒名旧版服务只回 "OK\n" 时，客户端绝不认可为 Enqueued，而返回 OutcomeUncertain
        let fake_listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let fake_port = fake_listener.local_addr().unwrap().port();
        let fake_state_path = temp_dir.join("fake-legacy-server.json");
        let fake_state = IpcState {
            protocol_version: IPC_PROTOCOL_VERSION,
            session_id: 1,
            instance_id: "fake-inst".to_string(),
            port: fake_port,
            token: "fake-token".to_string(),
            pid: 9999,
        };
        fs::write(&fake_state_path, serde_json::to_string(&fake_state).unwrap()).unwrap();
        let fake_server = std::thread::spawn(move || {
            if let Ok((mut stream, _)) = fake_listener.accept() {
                let mut line = String::new();
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let _ = reader.read_line(&mut line);
                let _ = stream.write_all(b"OK\n");
                let _ = stream.flush();
            }
        });
        let fake_outcome = try_forward_deeplink_outcome_for_session_at_with_retry(
            &fake_state_path,
            &notif_uri,
            1,
            Duration::from_millis(50),
        );
        fake_server.join().unwrap();
        assert!(!fake_outcome.is_enqueued());
        assert!(matches!(
            fake_outcome,
            DeepLinkForwardOutcome::OutcomeUncertain { .. }
        ));

        // 若服务端回传的 ACK 或负回执（ERR / SHUTTING_DOWN）携带了不匹配的身份字段，均不得采信
        let spoof_cases = [
            ("wrong_instance_ok", IpcResponseStatus::Ok, true, None, "different-inst", 1u32, IPC_PROTOCOL_VERSION, false),
            ("wrong_instance_err", IpcResponseStatus::Err, false, Some("enqueue_rejected"), "different-inst", 1u32, IPC_PROTOCOL_VERSION, false),
            ("wrong_session_shutting_down", IpcResponseStatus::ShuttingDown, false, Some("server_stopping"), "expected-inst", 99u32, IPC_PROTOCOL_VERSION, false),
            ("wrong_protocol_err", IpcResponseStatus::Err, false, Some("enqueue_rejected"), "expected-inst", 1u32, 1u32, false),
            ("wrong_request_id_shutting_down", IpcResponseStatus::ShuttingDown, false, Some("server_stopping"), "expected-inst", 1u32, IPC_PROTOCOL_VERSION, true),
            ("inconsistent_status_flag", IpcResponseStatus::Ok, false, None, "expected-inst", 1u32, IPC_PROTOCOL_VERSION, false),
        ];

        for (case_name, status, accepted, reason, resp_inst, resp_sess, resp_ver, tamper_req_id) in
            spoof_cases
        {
            let spoof_listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let spoof_port = spoof_listener.local_addr().unwrap().port();
            let spoof_state_path = temp_dir.join(format!("spoof-{case_name}.json"));
            let spoof_state = IpcState {
                protocol_version: IPC_PROTOCOL_VERSION,
                session_id: 1,
                instance_id: "expected-inst".to_string(),
                port: spoof_port,
                token: "spoof-token".to_string(),
                pid: 9999,
            };
            fs::write(&spoof_state_path, serde_json::to_string(&spoof_state).unwrap()).unwrap();
            let resp_inst_owned = resp_inst.to_string();
            let reason_owned = reason.map(str::to_string);
            let spoof_server = std::thread::spawn(move || {
                if let Ok((mut stream, _)) = spoof_listener.accept() {
                    let mut line = String::new();
                    let mut reader = BufReader::new(stream.try_clone().unwrap());
                    let _ = reader.read_line(&mut line);
                    let req: IpcHandshakeRequest = serde_json::from_str(line.trim()).unwrap();
                    let resp = IpcHandshakeResponse {
                        protocol_version: resp_ver,
                        session_id: resp_sess,
                        instance_id: resp_inst_owned,
                        request_id: if tamper_req_id {
                            "forged-req-id".to_string()
                        } else {
                            req.request_id
                        },
                        status,
                        accepted,
                        reason: reason_owned,
                    };
                    let _ = stream.write_all(
                        format!("{}\n", serde_json::to_string(&resp).unwrap()).as_bytes(),
                    );
                    let _ = stream.flush();
                }
            });
            let spoof_outcome = try_forward_deeplink_outcome_for_session_at_with_retry(
                &spoof_state_path,
                &notif_uri,
                1,
                Duration::from_millis(50),
            );
            spoof_server.join().unwrap();
            assert!(
                matches!(spoof_outcome, DeepLinkForwardOutcome::OutcomeUncertain { .. }),
                "场景 {case_name} 必须返回 OutcomeUncertain，实际: {spoof_outcome:?}"
            );
            assert!(
                !spoof_outcome.should_attempt_takeover(),
                "场景 {case_name} 不得允许盲目接管"
            );
        }

        drop(guard_s1);
        let _ = fs::remove_dir_all(&temp_dir);
    }

    #[test]
    fn begin_shutdown_removes_state_and_returns_verified_shutting_down_outcome() {
        let temp_dir = app_data_dir().join(format!("test-ipc-shutting-down-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&temp_dir).unwrap();
        let state_path = temp_dir.join("ipc-v2-s12.json");

        let received = Arc::new(Mutex::new(Vec::<String>::new()));
        let received_clone = received.clone();
        let guard = start_deeplink_listener_for_session_at(state_path.clone(), 12, move |uri| {
            received_clone.lock().unwrap().push(uri);
            true
        })
        .unwrap();

        // 模拟副进程在 begin_shutdown 删文件前的一瞬已经读取到了旧状态文件
        let cached_state_raw = fs::read_to_string(&state_path).unwrap();
        let stale_path = temp_dir.join("stale-snapshot.json");
        fs::write(&stale_path, &cached_state_raw).unwrap();

        guard.begin_shutdown();
        assert!(guard.is_shutting_down());
        assert!(!state_path.exists(), "begin_shutdown 必须立即撤除归属当前实例的 state_path");

        let notif_uri = build_notifications_panel_deeplink(ForumSite::LinuxDo, Some(5)).unwrap();
        let outcome = try_forward_deeplink_outcome_for_session_at_with_retry(
            &stale_path,
            &notif_uri,
            12,
            Duration::from_millis(50),
        );
        match &outcome {
            DeepLinkForwardOutcome::ShuttingDown {
                instance_id,
                request_id,
                reason,
            } => {
                assert_eq!(instance_id, guard.instance_id());
                assert!(!request_id.is_empty());
                assert_eq!(reason, "server_stopping");
            }
            other => panic!("期望 ShuttingDown，实际得到: {other:?}"),
        }
        assert!(outcome.should_attempt_takeover());
        assert!(!outcome.is_enqueued());
        assert!(
            received.lock().unwrap().is_empty(),
            "停机态不得再向 on_uri 入队"
        );

        // 停机期间未授权请求仍必须先按身份鉴权拒绝，不得泄露停机状态
        let addr: SocketAddr = ([127, 0, 0, 1], guard.port()).into();
        let bad_token_req = IpcHandshakeRequest {
            protocol_version: IPC_PROTOCOL_VERSION,
            session_id: 12,
            target_instance_id: guard.instance_id().to_string(),
            token: "invalid-token".to_string(),
            request_id: uuid::Uuid::new_v4().to_string(),
            uri: notif_uri,
            supports_not_ready: true,
        };
        let mut s = TcpStream::connect_timeout(&addr, IPC_TIMEOUT).unwrap();
        s.write_all(format!("{}\n", serde_json::to_string(&bad_token_req).unwrap()).as_bytes())
            .unwrap();
        let mut reply = String::new();
        BufReader::new(s).read_line(&mut reply).unwrap();
        let parsed: IpcHandshakeResponse = serde_json::from_str(strip_line_ending(&reply)).unwrap();
        assert_eq!(parsed.status, IpcResponseStatus::Err);
        assert_eq!(parsed.reason.as_deref(), Some("unauthorized"));

        drop(guard);
        let _ = fs::remove_dir_all(&temp_dir);
    }

    #[test]
    fn outcome_uncertain_when_server_drops_after_receiving_request() {
        let temp_dir = app_data_dir().join(format!("test-ipc-uncertain-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&temp_dir).unwrap();
        let state_path = temp_dir.join("ipc-v2-s3.json");

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let state = IpcState {
            protocol_version: IPC_PROTOCOL_VERSION,
            session_id: 3,
            instance_id: "inst-drop".to_string(),
            port,
            token: "tok".to_string(),
            pid: 4321,
        };
        fs::write(&state_path, serde_json::to_string(&state).unwrap()).unwrap();

        let server = std::thread::spawn(move || {
            if let Ok((stream, _)) = listener.accept() {
                let mut line = String::new();
                let mut reader = BufReader::new(stream);
                let _ = reader.read_line(&mut line);
                // 收到请求后未写回回执即断开，模拟主实例崩溃或极端阻塞中断
            }
        });

        let notif_uri = build_notifications_panel_deeplink(ForumSite::LinuxDo, Some(1)).unwrap();
        let outcome = try_forward_deeplink_outcome_for_session_at_with_retry(
            &state_path,
            &notif_uri,
            3,
            Duration::from_millis(100),
        );
        server.join().unwrap();

        assert!(matches!(
            outcome,
            DeepLinkForwardOutcome::OutcomeUncertain { .. }
        ));
        assert!(!outcome.is_enqueued());
        assert!(!outcome.should_attempt_takeover());

        let _ = fs::remove_dir_all(&temp_dir);
    }

    #[test]
    fn retries_during_cold_start_until_ipc_state_becomes_ready() {
        let temp_dir = app_data_dir().join(format!("test-ipc-retry-{}", uuid::Uuid::new_v4()));
        let state_path = temp_dir.join("ipc-v2-s4.json");
        fs::create_dir_all(&temp_dir).unwrap();

        let received = Arc::new(Mutex::new(Vec::<String>::new()));
        let received_clone = received.clone();
        let state_for_thread = state_path.clone();

        // 模拟主实例冷启动：150ms 后才完成端口监听与状态文件写入
        let server_thread = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(150));
            let guard = start_deeplink_listener_for_session_at(state_for_thread, 4, move |uri| {
                received_clone.lock().unwrap().push(uri);
                true
            })
            .expect("延迟启动 IPC 服务失败");
            std::thread::sleep(Duration::from_millis(400));
            drop(guard);
        });

        let uri = build_notification_deeplink(ForumSite::LinuxDo, Some(500), Some(1), None, None)
            .unwrap();
        let outcome = try_forward_deeplink_outcome_for_session_at_with_retry(
            &state_path,
            &uri,
            4,
            Duration::from_millis(1200),
        );
        assert!(outcome.is_enqueued());
        server_thread.join().unwrap();
        assert_eq!(received.lock().unwrap().as_slice(), &[uri.as_str()]);

        // 无监听实例时短窗口快速超时返回 Unreachable（允许后续接管）
        let unreachable = try_forward_deeplink_outcome_for_session_at_with_retry(
            &state_path,
            &uri,
            4,
            Duration::from_millis(80),
        );
        assert!(matches!(
            unreachable,
            DeepLinkForwardOutcome::Unreachable { .. }
        ));
        assert!(unreachable.should_attempt_takeover());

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

    #[cfg(target_os = "windows")]
    #[test]
    fn windows_session_mutex_isolation_rejects_duplicate_and_allows_cross_session() {
        let lock_s1 = SingleInstanceGuard::try_acquire_for_session(999_103)
            .unwrap()
            .expect("会话 999103 应可独立抢锁");
        let lock_s2 = SingleInstanceGuard::try_acquire_for_session(999_104)
            .unwrap()
            .expect("会话 999104 应与会话 999103 隔离并独立抢锁");
        assert!(
            SingleInstanceGuard::try_acquire_for_session(999_103)
                .unwrap()
                .is_none(),
            "同会话重复抢锁必须被拒绝"
        );
        lock_s2.release();
        lock_s1.release();
    }

    #[cfg(target_os = "windows")]
    #[test]
    fn concurrent_shutdown_allows_secondary_to_detect_unreachable_and_take_over_lock() {
        fn assert_send_sync<T: Send + Sync>() {}
        assert_send_sync::<PrimaryInstanceGuard>();

        let temp_dir = app_data_dir().join(format!("test-ipc-takeover-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&temp_dir).unwrap();
        let state_path = temp_dir.join("ipc-v2-s77.json");
        let mutex_name = format!("Local\\LinuxDo.Desktop.Takeover.{}", uuid::Uuid::new_v4());

        let primary = try_acquire_primary_with_listener_for_session_at(
            &mutex_name,
            state_path.clone(),
            77,
            |_uri| true,
        )
        .expect("主实例启动不应出错")
        .expect("主实例必须成功抢锁并启动监听");

        // 阶段 1：主实例真关窗提前进入停机态并撤除状态文件（此时仍持有单实例互斥锁）
        primary.begin_shutdown();
        assert!(primary.is_shutting_down());
        assert!(!state_path.exists());

        let notif_uri = build_notifications_panel_deeplink(ForumSite::LinuxDo, Some(1)).unwrap();

        // 副进程首次抢锁失败（旧主实例尚未完全放锁）
        assert!(
            SingleInstanceGuard::try_acquire_named(&mutex_name)
                .unwrap()
                .is_none()
        );
        // 尝试转发：状态文件已清理，应确定返回 Unreachable（允许接管）
        let forward_res = try_forward_deeplink_outcome_for_session_at_with_retry(
            &state_path,
            &notif_uri,
            77,
            Duration::from_millis(60),
        );
        assert!(matches!(
            forward_res,
            DeepLinkForwardOutcome::Unreachable { .. }
        ));
        assert!(forward_res.should_attempt_takeover());

        // 阶段 2：后台线程在 80ms 后直接释放生产级组合守卫 PrimaryInstanceGuard；副进程带重试接管成为新主实例
        let closer = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(80));
            drop(primary);
        });

        let takeover_received = Arc::new(Mutex::new(Vec::<String>::new()));
        let takeover_clone = takeover_received.clone();
        let new_primary = try_acquire_primary_with_listener_for_session_at_retry(
            &mutex_name,
            state_path.clone(),
            77,
            Duration::from_millis(1200),
            move |uri| {
                takeover_clone.lock().unwrap().push(uri);
                true
            },
        )
        .expect("接管主实例不应报错")
        .expect("旧主实例释放锁后副进程应通过重试窗口成功接管");
        closer.join().unwrap();

        let post_takeover = try_forward_deeplink_outcome_for_session_at_with_retry(
            &state_path,
            &notif_uri,
            77,
            Duration::from_millis(200),
        );
        assert!(post_takeover.is_enqueued());
        assert_eq!(takeover_received.lock().unwrap().as_slice(), &[notif_uri]);

        drop(new_primary);
        assert!(!state_path.exists());
        let _ = fs::remove_dir_all(&temp_dir);
    }

    #[cfg(target_os = "windows")]
    #[test]
    fn primary_guard_drop_order_never_deletes_new_primary_state_file() {
        let temp_dir =
            app_data_dir().join(format!("test-ipc-drop-order-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&temp_dir).unwrap();
        let state_path = temp_dir.join("ipc-v2-s78.json");
        let mutex_name = format!("Local\\LinuxDo.Desktop.DropOrder.{}", uuid::Uuid::new_v4());
        let notif_uri = build_notifications_panel_deeplink(ForumSite::LinuxDo, Some(9)).unwrap();

        for round in 0..16 {
            let primary = try_acquire_primary_with_listener_for_session_at(
                &mutex_name,
                state_path.clone(),
                78,
                |_uri| true,
            )
            .expect("主实例启动不应出错")
            .expect("主实例必须成功抢锁");

            // 不提前调用 begin_shutdown()，直接测试生产级 PrimaryInstanceGuard::drop() 顺序
            let closer = std::thread::spawn(move || {
                std::thread::sleep(Duration::from_millis(10));
                drop(primary);
            });

            let new_primary = try_acquire_primary_with_listener_for_session_at_retry(
                &mutex_name,
                state_path.clone(),
                78,
                Duration::from_millis(1200),
                |_uri| true,
            )
            .expect("接管主实例不应出错")
            .expect("旧主析构后应成功接管");
            closer.join().unwrap();

            assert!(
                state_path.exists(),
                "第 {round} 轮：旧主 PrimaryInstanceGuard::drop 绝不能删除新主发布的状态文件"
            );
            let raw = fs::read_to_string(&state_path).unwrap();
            let parsed: IpcState = serde_json::from_str(&raw).unwrap();
            assert_eq!(parsed.instance_id, new_primary.instance_id());

            let outcome = try_forward_deeplink_outcome_for_session_at_with_retry(
                &state_path,
                &notif_uri,
                78,
                Duration::from_millis(200),
            );
            assert!(outcome.is_enqueued(), "第 {round} 轮接管后应能正常入队");

            drop(new_primary);
        }

        let _ = fs::remove_dir_all(&temp_dir);
    }

    #[cfg(target_os = "windows")]
    #[test]
    fn listener_startup_failure_releases_single_instance_lock() {
        let mutex_name = format!("Local\\LinuxDo.Desktop.ReleaseOnFail.{}", uuid::Uuid::new_v4());
        // 使用非法路径（已存在的普通文件作为状态路径父目录）迫使 start_deeplink_listener 失败
        let temp_dir = app_data_dir().join(format!("test-ipc-fail-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&temp_dir).unwrap();
        let blocker_file = temp_dir.join("not_a_dir");
        fs::write(&blocker_file, b"x").unwrap();
        let bad_state_path = blocker_file.join("ipc-v2-s88.json");

        let res = try_acquire_primary_with_listener_for_session_at(
            &mutex_name,
            bad_state_path,
            88,
            |_uri| true,
        );
        assert!(res.is_err(), "状态目录无效时应返回 Err");

        // 验证锁已经被自动释放，后续正常实例可立即获取
        let next_guard = SingleInstanceGuard::try_acquire_named(&mutex_name)
            .expect("二次探测不应出错")
            .expect("监听失败后必须已释放单实例锁");
        next_guard.release();
        let _ = fs::remove_dir_all(&temp_dir);
    }

    #[test]
    fn accepts_v2_responses_without_status_field_and_rejects_mismatched_identity() {
        let temp_dir = app_data_dir().join(format!("test-ipc-legacy-v2-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&temp_dir).unwrap();
        let notif_uri = build_notifications_panel_deeplink(ForumSite::LinuxDo, Some(3)).unwrap();

        #[derive(Clone)]
        enum LegacyMode {
            Ack,
            ServerStopping,
            ExplicitRejected(Option<&'static str>),
            WrongInstanceAck,
            NullStatus,
        }

        let cases = [
            ("legacy_ack", LegacyMode::Ack),
            ("legacy_stopping", LegacyMode::ServerStopping),
            ("legacy_rejected_with_reason", LegacyMode::ExplicitRejected(Some("enqueue_rejected"))),
            ("legacy_rejected_no_reason", LegacyMode::ExplicitRejected(None)),
            ("legacy_wrong_instance", LegacyMode::WrongInstanceAck),
            ("explicit_null_status", LegacyMode::NullStatus),
        ];

        for (name, mode) in cases {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let port = listener.local_addr().unwrap().port();
            let state_path = temp_dir.join(format!("{name}.json"));
            let state = IpcState {
                protocol_version: IPC_PROTOCOL_VERSION,
                session_id: 21,
                instance_id: "legacy-v2-inst".to_string(),
                port,
                token: "tok-v2".to_string(),
                pid: 4242,
            };
            fs::write(&state_path, serde_json::to_string(&state).unwrap()).unwrap();

            let mode_clone = mode.clone();
            let server = std::thread::spawn(move || {
                if let Ok((mut stream, _)) = listener.accept() {
                    let mut line = String::new();
                    let mut reader = BufReader::new(stream.try_clone().unwrap());
                    let _ = reader.read_line(&mut line);
                    let req: IpcHandshakeRequest = serde_json::from_str(line.trim()).unwrap();

                    let json_resp = match mode_clone {
                        LegacyMode::Ack => serde_json::json!({
                            "protocol_version": IPC_PROTOCOL_VERSION,
                            "session_id": 21,
                            "instance_id": "legacy-v2-inst",
                            "request_id": req.request_id,
                            "accepted": true
                        }),
                        LegacyMode::ServerStopping => serde_json::json!({
                            "protocol_version": IPC_PROTOCOL_VERSION,
                            "session_id": 21,
                            "instance_id": "legacy-v2-inst",
                            "request_id": req.request_id,
                            "accepted": false,
                            "reason": "server_stopping"
                        }),
                        LegacyMode::ExplicitRejected(reason) => {
                            if let Some(r) = reason {
                                serde_json::json!({
                                    "protocol_version": IPC_PROTOCOL_VERSION,
                                    "session_id": 21,
                                    "instance_id": "legacy-v2-inst",
                                    "request_id": req.request_id,
                                    "accepted": false,
                                    "reason": r
                                })
                            } else {
                                serde_json::json!({
                                    "protocol_version": IPC_PROTOCOL_VERSION,
                                    "session_id": 21,
                                    "instance_id": "legacy-v2-inst",
                                    "request_id": req.request_id,
                                    "accepted": false
                                })
                            }
                        }
                        LegacyMode::WrongInstanceAck => serde_json::json!({
                            "protocol_version": IPC_PROTOCOL_VERSION,
                            "session_id": 21,
                            "instance_id": "spoofed-inst",
                            "request_id": req.request_id,
                            "accepted": true
                        }),
                        LegacyMode::NullStatus => serde_json::json!({
                            "protocol_version": IPC_PROTOCOL_VERSION,
                            "session_id": 21,
                            "instance_id": "legacy-v2-inst",
                            "request_id": req.request_id,
                            "status": serde_json::Value::Null,
                            "accepted": true
                        }),
                    };
                    let _ = stream.write_all(format!("{json_resp}\n").as_bytes());
                    let _ = stream.flush();
                }
            });

            let outcome = try_forward_deeplink_outcome_for_session_at_with_retry(
                &state_path,
                &notif_uri,
                21,
                Duration::from_millis(50),
            );
            server.join().unwrap();

            match mode {
                LegacyMode::Ack => {
                    assert!(
                        matches!(
                            outcome,
                            DeepLinkForwardOutcome::Enqueued {
                                ref instance_id,
                                pid: Some(4242),
                                ..
                            } if instance_id == "legacy-v2-inst"
                        ),
                        "用例 {name} 应识别为 Enqueued，实际: {outcome:?}"
                    );
                }
                LegacyMode::ServerStopping => {
                    assert!(
                        matches!(
                            outcome,
                            DeepLinkForwardOutcome::ShuttingDown {
                                ref instance_id,
                                ref reason,
                                ..
                            } if instance_id == "legacy-v2-inst" && reason == "server_stopping"
                        ),
                        "用例 {name} 应识别为 ShuttingDown，实际: {outcome:?}"
                    );
                    assert!(outcome.should_attempt_takeover());
                }
                LegacyMode::ExplicitRejected(_) => {
                    assert!(
                        matches!(outcome, DeepLinkForwardOutcome::ExplicitRejected { .. }),
                        "用例 {name} 应识别为 ExplicitRejected，实际: {outcome:?}"
                    );
                    assert!(!outcome.should_attempt_takeover());
                }
                LegacyMode::WrongInstanceAck | LegacyMode::NullStatus => {
                    assert!(
                        matches!(outcome, DeepLinkForwardOutcome::OutcomeUncertain { .. }),
                        "用例 {name} 应识别为 OutcomeUncertain，实际: {outcome:?}"
                    );
                    assert!(!outcome.should_attempt_takeover());
                }
            }
        }

        let _ = fs::remove_dir_all(&temp_dir);
    }

    #[test]
    fn shutdown_completes_within_budget_despite_slow_active_and_queued_connections() {
        let temp_dir =
            app_data_dir().join(format!("test-ipc-slow-drain-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&temp_dir).unwrap();
        let state_path = temp_dir.join("ipc-v2-s55.json");
        let mutex_name = format!("Local\\LinuxDo.Desktop.SlowDrain.{}", uuid::Uuid::new_v4());

        let primary = try_acquire_primary_with_listener_for_session_at(
            &mutex_name,
            state_path.clone(),
            55,
            |_uri| true,
        )
        .expect("主实例启动不应失败")
        .expect("主实例应拿到锁");

        let addr: SocketAddr = ([127, 0, 0, 1], primary.port()).into();

        // 1. 先建立 1 条已连上但不发送任何数据的慢活动连接，再排队 16 条半开慢连接
        let mut slow_clients = Vec::with_capacity(17);
        slow_clients.push(TcpStream::connect_timeout(&addr, IPC_TIMEOUT).unwrap());
        std::thread::sleep(Duration::from_millis(30));
        for _ in 0..16 {
            if let Ok(stream) = TcpStream::connect_timeout(&addr, Duration::from_millis(200)) {
                slow_clients.push(stream);
            }
        }

        // 2. 释放组合守卫：必须共用单一停机预算在 400ms 内完成停机 -> 撤端点 -> 线程退出 -> 释锁
        let drop_start = Instant::now();
        drop(primary);
        let drop_elapsed = drop_start.elapsed();

        assert!(
            drop_elapsed <= Duration::from_millis(400),
            "存在阻塞与排队慢连接时，PrimaryInstanceGuard::drop 耗时超出 400ms 预算: {drop_elapsed:?}"
        );
        assert!(
            !state_path.exists(),
            "Drop 完成后状态文件必须已被撤除"
        );

        #[cfg(target_os = "windows")]
        {
            let next_guard = SingleInstanceGuard::try_acquire_named(&mutex_name)
                .expect("探测释放后的锁不应失败")
                .expect("守卫 Drop 退出后单实例互斥锁必须已经释放");
            next_guard.release();
        }

        drop(slow_clients);
        let _ = fs::remove_dir_all(&temp_dir);
    }

    #[test]
    fn queued_valid_request_receives_shutting_down_after_slow_active_connection_on_drop() {
        let temp_dir =
            app_data_dir().join(format!("test-ipc-queued-valid-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&temp_dir).unwrap();
        let state_path = temp_dir.join("ipc-v2-s56.json");

        let guard = start_deeplink_listener_for_session_at(state_path.clone(), 56, |_uri| true)
            .expect("启动测试 IPC 服务失败");
        let addr: SocketAddr = ([127, 0, 0, 1], guard.port()).into();
        let instance_id = guard.instance_id().to_string();
        let token = guard.token.clone();

        // 1. 活动连接卡死不发送换行，后排连接先建连但尚未写出换行
        let slow_active = TcpStream::connect_timeout(&addr, IPC_TIMEOUT).unwrap();
        std::thread::sleep(Duration::from_millis(30));

        let mut valid_queued = TcpStream::connect_timeout(&addr, IPC_TIMEOUT).unwrap();
        let _ = valid_queued.set_read_timeout(Some(IPC_TIMEOUT));
        // 先进入停机态，确保后排请求不会在停机前被并发 worker 合法提前入队，而是稳定进入停机排空路径
        guard.begin_shutdown();

        // 2. 紧随其后写出完整合法请求并立即 drop 守卫
        let req_id = uuid::Uuid::new_v4().to_string();
        let req = IpcHandshakeRequest {
            protocol_version: IPC_PROTOCOL_VERSION,
            session_id: 56,
            target_instance_id: instance_id.clone(),
            token,
            request_id: req_id.clone(),
            uri: build_notifications_panel_deeplink(ForumSite::LinuxDo, Some(1)).unwrap(),
            supports_not_ready: true,
        };
        valid_queued
            .write_all(format!("{}\n", serde_json::to_string(&req).unwrap()).as_bytes())
            .unwrap();
        valid_queued.flush().unwrap();

        let drop_start = Instant::now();
        drop(guard);
        assert!(drop_start.elapsed() <= Duration::from_millis(400));

        let mut reply = String::new();
        BufReader::new(valid_queued).read_line(&mut reply).unwrap();
        let parsed: IpcHandshakeResponse = serde_json::from_str(strip_line_ending(&reply)).unwrap();
        assert_eq!(parsed.status, IpcResponseStatus::ShuttingDown);
        assert!(!parsed.accepted);
        assert_eq!(parsed.instance_id, instance_id);
        assert_eq!(parsed.request_id, req_id);
        assert_eq!(parsed.reason.as_deref(), Some("server_stopping"));

        drop(slow_active);
        let _ = fs::remove_dir_all(&temp_dir);
    }

    #[test]
    fn begin_shutdown_gate_prevents_ok_after_receiver_closed_race() {
        let temp_dir =
            app_data_dir().join(format!("test-ipc-gate-race-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&temp_dir).unwrap();

        for round in 0..8 {
            let state_path = temp_dir.join(format!("ipc-v2-s{}.json", 60 + round));
            let queue: Arc<Mutex<Option<Vec<String>>>> = Arc::new(Mutex::new(Some(Vec::new())));
            let queue_for_cb = queue.clone();
            let late_enqueue_after_close = Arc::new(AtomicBool::new(false));
            let late_flag = late_enqueue_after_close.clone();

            let guard = start_deeplink_listener_for_session_at(
                state_path.clone(),
                60 + round,
                move |uri| {
                    // 故意拉长临界区耗时，放大与 begin_shutdown 的并发窗口
                    std::thread::sleep(Duration::from_millis(4));
                    let mut slot = queue_for_cb.lock().unwrap();
                    match slot.as_mut() {
                        Some(vec) => {
                            vec.push(uri);
                            true
                        }
                        None => {
                            late_flag.store(true, Ordering::SeqCst);
                            false
                        }
                    }
                },
            )
            .unwrap();

            let addr: SocketAddr = ([127, 0, 0, 1], guard.port()).into();
            let instance_id = guard.instance_id().to_string();
            let token = guard.token.clone();
            let session_id = guard.session_id();

            let mut workers = Vec::new();
            for t in 0..4 {
                let addr_c = addr;
                let inst_c = instance_id.clone();
                let tok_c = token.clone();
                workers.push(std::thread::spawn(move || {
                    let mut ok_uris = Vec::new();
                    for seq in 1..=6u64 {
                        let uri = build_notification_deeplink(
                            ForumSite::LinuxDo,
                            Some((t as u64) * 100 + seq),
                            None,
                            None,
                            None,
                        )
                        .unwrap();
                        let req_id = uuid::Uuid::new_v4().to_string();
                        let req = IpcHandshakeRequest {
                            protocol_version: IPC_PROTOCOL_VERSION,
                            session_id,
                            target_instance_id: inst_c.clone(),
                            token: tok_c.clone(),
                            request_id: req_id.clone(),
                            uri: uri.clone(),
                            supports_not_ready: true,
                        };
                        let Ok(mut s) = TcpStream::connect_timeout(&addr_c, IPC_TIMEOUT) else {
                            continue;
                        };
                        let _ = s.set_read_timeout(Some(IPC_TIMEOUT));
                        if s.write_all(
                            format!("{}\n", serde_json::to_string(&req).unwrap()).as_bytes(),
                        )
                        .is_err()
                        {
                            continue;
                        }
                        let _ = s.flush();
                        let mut reply = String::new();
                        if BufReader::new(s).read_line(&mut reply).is_ok()
                            && let Ok(parsed) =
                                serde_json::from_str::<IpcHandshakeResponse>(strip_line_ending(&reply))
                        {
                            if parsed.status == IpcResponseStatus::Ok && parsed.accepted {
                                ok_uris.push(uri);
                            } else {
                                assert_eq!(parsed.status, IpcResponseStatus::ShuttingDown);
                                assert!(!parsed.accepted);
                                assert_eq!(parsed.reason.as_deref(), Some("server_stopping"));
                            }
                        }
                    }
                    ok_uris
                }));
            }

            std::thread::sleep(Duration::from_millis(8));
            guard.begin_shutdown();
            // 模拟 UI 关窗在 begin_shutdown 返回后立刻销毁接收端并排空之前已收到的全部命令
            let drained = queue.lock().unwrap().take().unwrap();

            let mut all_acked = Vec::new();
            for w in workers {
                all_acked.extend(w.join().unwrap());
            }

            assert!(
                !late_enqueue_after_close.load(Ordering::SeqCst),
                "第 {round} 轮：begin_shutdown 返回并销毁队列后绝不能再触发 on_uri"
            );
            for uri in &all_acked {
                assert!(
                    drained.contains(uri),
                    "第 {round} 轮：客户端已收到 OK 的命令 {uri} 必须在关窗排空队列中，绝不能丢失"
                );
            }

            drop(guard);
        }

        let _ = fs::remove_dir_all(&temp_dir);
    }

    #[test]
    fn shutdown_nonblocking_drain_replies_shutting_down_to_trailing_complete_clients_behind_multiple_slow_clients() {
        let temp_dir =
            app_data_dir().join(format!("test-ipc-multi-slow-drain-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&temp_dir).unwrap();
        let state_path = temp_dir.join("ipc-v2-s91.json");
        let received = Arc::new(Mutex::new(Vec::<String>::new()));
        let received_cb = received.clone();

        let guard = start_deeplink_listener_for_session_at(state_path.clone(), 91, move |uri| {
            received_cb.lock().unwrap().push(uri);
            true
        })
        .expect("启动测试 IPC 服务失败");
        let addr: SocketAddr = ([127, 0, 0, 1], guard.port()).into();
        let instance_id = guard.instance_id().to_string();
        let token = guard.token.clone();

        // 前排连入 10 个只连不发字节的慢客户端（足以在旧串行 50ms 逻辑下耗尽 250ms 预算）
        let mut slow_clients = Vec::with_capacity(10);
        for idx in 0..10 {
            slow_clients.push(TcpStream::connect_timeout(&addr, IPC_TIMEOUT).unwrap());
            if idx == 0 {
                // 让第 1 条慢连接进入服务端阻塞读，确保覆盖活跃读交接路径
                std::thread::sleep(Duration::from_millis(25));
            }
        }

        // 后排先连入 3 个客户端（尚未写出请求），随后触发停机并写出完整请求，测试停机排空不会被前排 10 个慢客户端堵死
        let mut trailing_streams = Vec::new();
        for _ in 0..3 {
            let stream = TcpStream::connect_timeout(&addr, IPC_TIMEOUT).unwrap();
            let _ = stream.set_read_timeout(Some(IPC_TIMEOUT));
            trailing_streams.push(stream);
        }

        guard.begin_shutdown();

        let mut trailing_clients = Vec::new();
        for (idx, mut stream) in trailing_streams.into_iter().enumerate() {
            let req_id = uuid::Uuid::new_v4().to_string();
            let req = IpcHandshakeRequest {
                protocol_version: IPC_PROTOCOL_VERSION,
                session_id: 91,
                target_instance_id: instance_id.clone(),
                token: token.clone(),
                request_id: req_id.clone(),
                uri: build_notifications_panel_deeplink(ForumSite::LinuxDo, Some((idx as u64) + 1))
                    .unwrap(),
                supports_not_ready: true,
            };
            stream
                .write_all(format!("{}\n", serde_json::to_string(&req).unwrap()).as_bytes())
                .unwrap();
            stream.flush().unwrap();
            trailing_clients.push((stream, req_id));
        }

        let drop_start = Instant::now();
        drop(guard);
        let drop_elapsed = drop_start.elapsed();
        assert!(
            drop_elapsed <= Duration::from_millis(400),
            "前排多慢连接停机排空不应超过 400ms: {drop_elapsed:?}"
        );

        // 校验后排全部 3 个完整客户端均稳定收到已核验身份的 ShuttingDown（而不是 OutcomeUncertain）
        for (idx, (stream, req_id)) in trailing_clients.into_iter().enumerate() {
            let mut reply = String::new();
            let read_res = BufReader::new(stream).read_line(&mut reply);
            assert!(
                read_res.is_ok() && reply.ends_with('\n'),
                "后排第 {idx} 个完整客户端在停机窗口内必须收到完整回执而非 EOF/超时"
            );
            let attempt = interpret_ipc_response(&reply, 91, &instance_id, 1234, &req_id);
            assert!(
                matches!(
                    attempt,
                    ForwardAttempt::ShuttingDown {
                        instance_id: ref got_inst,
                        request_id: ref got_req,
                        ref reason,
                    } if got_inst == &instance_id && got_req == &req_id && reason == "server_stopping"
                ),
                "后排第 {idx} 个完整客户端应被精确判定为 ShuttingDown，实际: {attempt:?}"
            );
        }

        assert!(
            received.lock().unwrap().is_empty(),
            "停机期间完整客户端只能收到 ShuttingDown，不能误入队"
        );
        drop(slow_clients);
        let _ = fs::remove_dir_all(&temp_dir);
    }

    #[cfg(target_os = "windows")]
    #[test]
    fn ui_gate_blocks_ok_until_mark_ui_ready_and_releases_on_shutdown() {
        let temp_dir = app_data_dir().join(format!("test-ipc-ui-gate-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&temp_dir).unwrap();
        let state_path = temp_dir.join("ipc-v2-s92.json");
        let mutex_name = format!("Local\\LinuxDo.Desktop.UiGate.{}", uuid::Uuid::new_v4());
        let received = Arc::new(Mutex::new(Vec::<String>::new()));
        let received_cb = received.clone();

        let primary = try_acquire_primary_with_ui_gate_for_session_at(
            &mutex_name,
            state_path.clone(),
            92,
            move |uri| {
                received_cb.lock().unwrap().push(uri);
                true
            },
        )
        .expect("启动带 UI 闸门主实例不应失败")
        .expect("主实例必须成功获取单实例锁");
        assert!(!primary.is_ui_ready(), "初始尚未调用 mark_ui_ready");

        let uri1 = build_notifications_panel_deeplink(ForumSite::LinuxDo, Some(1)).unwrap();
        let uri2 = build_notifications_panel_deeplink(ForumSite::LinuxDo, Some(2)).unwrap();

        // 1. 未就绪时（零重试窗口）应明确拒绝为 server_not_ready，绝不触发 on_uri 或抢锁
        let not_ready = try_forward_deeplink_outcome_for_session_at_with_retry(
            &state_path,
            &uri1,
            92,
            Duration::ZERO,
        );
        assert!(
            matches!(
                not_ready,
                DeepLinkForwardOutcome::ExplicitRejected { ref reason } if reason == "server_not_ready"
            ),
            "未就绪时必须返回 ExplicitRejected(server_not_ready)，实际: {not_ready:?}"
        );
        assert!(!not_ready.is_enqueued());
        assert!(!not_ready.should_attempt_takeover());
        assert!(received.lock().unwrap().is_empty());

        // 2. 重试窗口内异步完成开窗并调用 mark_ui_ready -> 自动重连并成功入队返回 Enqueued
        let primary_arc = Arc::new(primary);
        let marker_guard = primary_arc.clone();
        let marker = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(120));
            marker_guard.mark_ui_ready();
        });
        let enqueued = try_forward_deeplink_outcome_for_session_at_with_retry(
            &state_path,
            &uri2,
            92,
            Duration::from_millis(1000),
        );
        marker.join().unwrap();
        assert!(primary_arc.is_ui_ready());
        assert!(
            enqueued.is_enqueued(),
            "mark_ui_ready 后客户端应成功入队，实际: {enqueued:?}"
        );
        assert_eq!(received.lock().unwrap().as_slice(), &[uri2]);

        drop(primary_arc);

        // 3. 模拟开窗失败分支：未调用 mark_ui_ready 前直接 begin_shutdown() + release()
        let state_path_fail = temp_dir.join("ipc-v2-s93.json");
        let mutex_name_fail = format!("Local\\LinuxDo.Desktop.UiGateFail.{}", uuid::Uuid::new_v4());
        let fail_primary = try_acquire_primary_with_ui_gate_for_session_at(
            &mutex_name_fail,
            state_path_fail.clone(),
            93,
            |_uri| true,
        )
        .unwrap()
        .unwrap();

        fail_primary.begin_shutdown();
        fail_primary.mark_ui_ready();
        assert!(
            fail_primary.is_shutting_down() && !fail_primary.is_ui_ready(),
            "进入停机态后严禁再标记为 ui_ready"
        );
        assert!(!state_path_fail.exists(), "begin_shutdown 应立即撤除状态文件");

        let after_fail = try_forward_deeplink_outcome_for_session_at_with_retry(
            &state_path_fail,
            &uri1,
            93,
            Duration::from_millis(40),
        );
        assert!(
            after_fail.should_attempt_takeover(),
            "开窗失败停机后客户端应可感知并接管，实际: {after_fail:?}"
        );

        fail_primary.release();
        let next = SingleInstanceGuard::try_acquire_named(&mutex_name_fail)
            .unwrap()
            .expect("开窗失败 release 后单实例锁必须已释放");
        next.release();

        let _ = fs::remove_dir_all(&temp_dir);
    }

    #[cfg(target_os = "windows")]
    #[test]
    fn windows_registry_coord_file_lock_serializes_threads_and_matches_iss_contract() {
        assert_eq!(REGISTRY_COORD_LOCK_DIR_NAME, "LinuxDoDesktop");
        assert_eq!(REGISTRY_COORD_LOCK_FILENAME, "registry-coord.v1.lock");

        // 同用户不同登录会话必须映射同一协调锁文件路径（%LOCALAPPDATA%\LinuxDoDesktop\registry-coord.v1.lock）
        let lock_path_s1 = {
            let _s1 = SessionIdOverrideGuard::set(1);
            registry_coord_lock_path()
        };
        let lock_path_s2 = {
            let _s2 = SessionIdOverrideGuard::set(2);
            registry_coord_lock_path()
        };
        assert_eq!(lock_path_s1, lock_path_s2);
        assert_eq!(
            lock_path_s1.file_name().and_then(|n| n.to_str()),
            Some("registry-coord.v1.lock")
        );
        assert_eq!(
            lock_path_s1
                .parent()
                .and_then(|p| p.file_name())
                .and_then(|n| n.to_str()),
            Some("LinuxDoDesktop")
        );

        let iss_content = include_str!("../../../packaging/windows/linuxdo-desktop.iss");
        assert!(
            iss_content.contains("LinuxDoDesktop")
                && iss_content.contains("registry-coord.v1.lock")
                && iss_content.contains("ExpandConstant('{localappdata}')")
                && iss_content.contains("CreateFileW")
                && iss_content.contains("LockFileEx")
                && iss_content.contains("UnlockFileEx"),
            "Inno Setup 脚本必须使用与运行时一致的跨会话文件锁路径及 Win32 LockFileEx"
        );
        assert!(
            !iss_content.contains("HasAnyNewExternalTakeover"),
            "Inno Setup 脚本必须移除全局一刀切 HasAnyNewExternalTakeover 跳过逻辑"
        );
        assert!(
            iss_content.contains("RegistryCoordLockHandle: THandle")
                && iss_content.contains("RegistryCoordLockHeld: Boolean")
                && iss_content.contains("DeinitializeUninstall")
                && iss_content.contains("DeinitializeSetup")
                && iss_content.contains("CurStepChanged")
                && iss_content.contains("ssInstall")
                && iss_content.contains("ssPostInstall")
                && iss_content.contains("Abort"),
            "Inno Setup 脚本必须跨安装/原生删键全周期持有全局文件锁并在取锁失败时 Abort"
        );
        let us_uninstall_idx = iss_content
            .find("if CurUninstallStep = usUninstall then")
            .expect("必须存在 usUninstall 分支");
        let us_post_idx = iss_content
            .find("else if CurUninstallStep = usPostUninstall then")
            .expect("必须存在 usPostUninstall 分支");
        let us_uninstall_block = &iss_content[us_uninstall_idx..us_post_idx];
        assert!(
            !us_uninstall_block.contains("ReleaseGlobalRegistryCoordLock")
                && !us_uninstall_block.contains("ReleaseRegistryCoordLock"),
            "usUninstall 分支严禁在末尾释放协调锁，必须跨原生删键持有至 usPostUninstall"
        );

        let temp_dir =
            app_data_dir().join(format!("test-reg-coord-lock-{}", uuid::Uuid::new_v4()));
        let test_lock_path = temp_dir
            .join("LinuxDoDesktop")
            .join("registry-coord.v1.lock");
        let g1 = windows_reg::acquire_coord_file_lock(&test_lock_path, 2000)
            .expect("首次获取协调文件锁必须成功");

        // 另一线程（模拟跨会话或并发模块）短超时抢同一把文件锁必须超时失败
        let p_timeout = test_lock_path.clone();
        let t_timeout = std::thread::spawn(move || {
            let _s2 = SessionIdOverrideGuard::set(99);
            windows_reg::acquire_coord_file_lock(&p_timeout, 45)
        });
        assert!(
            t_timeout.join().unwrap().is_err(),
            "持锁期间另一线程短超时等待必须返回超时错误"
        );

        // 持锁期间写入 HKCU 协议入口若超时必须明确返回 Err 而不是无锁强写
        let p_reg_fail = test_lock_path.clone();
        let t_reg_fail = std::thread::spawn(move || {
            windows_reg::register_hkcu_protocol_with_coord(
                Path::new(r"C:\NonExistent\linuxdo-desktop.exe"),
                &p_reg_fail,
                45,
            )
        });
        assert!(
            t_reg_fail.join().unwrap().is_err(),
            "获取协调文件锁超时失败时 register_hkcu_protocol 必须返回 Err"
        );

        // 另一线程长超时等待，并在持锁者释放后接续拿到锁
        let released_at = Arc::new(Mutex::new(None::<Instant>));
        let released_at_clone = released_at.clone();
        let p_wait = test_lock_path.clone();
        let t_wait = std::thread::spawn(move || {
            let g2 = windows_reg::acquire_coord_file_lock(&p_wait, 2000)
                .expect("前驱释放后等待线程应成功拿锁");
            let acquired = Instant::now();
            let rel = released_at_clone.lock().unwrap().expect("应已记录释放时间");
            assert!(
                acquired >= rel,
                "等待线程只能在持锁者释放文件锁之后拿锁"
            );
            drop(g2);
        });

        std::thread::sleep(Duration::from_millis(80));
        *released_at.lock().unwrap() = Some(Instant::now());
        drop(g1);
        t_wait.join().unwrap();

        // 模拟仍在运行的旧安装器：它只持有旧互斥量。新版也必须等待它释放。
        let legacy = windows_reg::acquire_legacy_registry_mutex(2000).unwrap();
        let path = test_lock_path.clone();
        let blocked = std::thread::spawn(move || {
            acquire_registry_coord_guard_with(&path, 45).is_err()
        }).join();
        windows_reg::release_owned_mutex(legacy);
        assert!(blocked.unwrap());
        assert!(acquire_registry_coord_guard_with(&test_lock_path, 2000).is_ok());
        let _ = fs::remove_dir_all(&temp_dir);
    }

    #[test]
    fn nonblocking_drain_handles_concurrent_wouldblock_writes_and_slow_front_reader_within_deadline() {
        struct MockDrainStream {
            read_chunks: VecDeque<std::io::Result<Vec<u8>>>,
            write_plan: VecDeque<std::io::Result<usize>>,
            written: Vec<u8>,
        }

        impl Read for MockDrainStream {
            fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
                match self.read_chunks.pop_front() {
                    Some(Ok(data)) => {
                        let n = data.len().min(buf.len());
                        buf[..n].copy_from_slice(&data[..n]);
                        if n < data.len() {
                            self.read_chunks.push_front(Ok(data[n..].to_vec()));
                        }
                        Ok(n)
                    }
                    Some(Err(err)) => Err(err),
                    None => Err(std::io::Error::new(
                        std::io::ErrorKind::WouldBlock,
                        "no more data yet",
                    )),
                }
            }
        }

        impl Write for MockDrainStream {
            fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
                match self.write_plan.pop_front() {
                    Some(Ok(limit)) => {
                        let n = limit.min(buf.len());
                        self.written.extend_from_slice(&buf[..n]);
                        Ok(n)
                    }
                    Some(Err(err)) => Err(err),
                    None => {
                        self.written.extend_from_slice(buf);
                        Ok(buf.len())
                    }
                }
            }

            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }

        let shutting_down = AtomicBool::new(true);
        let stop_flag = AtomicBool::new(true);
        let stop_deadline = Mutex::new(None);
        let gate = Mutex::new(ServerGateState::new(true));
        gate.lock().unwrap().shutting_down = true;
        let gate_cv = Condvar::new();
        let on_uri = |_: String| -> bool {
            panic!("停机 drain 阶段绝不能再调用 on_uri");
        };
        let ctx = ServerConnectionContext {
            session_id: 95,
            instance_id: "inst-nonblock-drain",
            token: "tok-nb",
            shutting_down: &shutting_down,
            stop_flag: &stop_flag,
            stop_deadline: &stop_deadline,
            gate: &gate,
            gate_cv: &gate_cv,
            on_uri: &on_uri,
        };

        let make_req_line = |req_id: &str| -> Vec<u8> {
            let req = IpcHandshakeRequest {
                protocol_version: IPC_PROTOCOL_VERSION,
                session_id: 95,
                target_instance_id: "inst-nonblock-drain".to_string(),
                token: "tok-nb".to_string(),
                request_id: req_id.to_string(),
                uri: build_notifications_panel_deeplink(ForumSite::LinuxDo, Some(1)).unwrap(),
                supports_not_ready: true,
            };
            format!("{}\n", serde_json::to_string(&req).unwrap()).into_bytes()
        };

        let deadline = Instant::now() + IPC_SHUTDOWN_BUDGET;
        let max_bytes = (IPC_MAX_LINE_BYTES as usize) * 2;

        // 连接 0：前排慢读连接，永远返回 WouldBlock
        let slow_front = PendingIpcConnection::new(
            MockDrainStream {
                read_chunks: VecDeque::new(),
                write_plan: VecDeque::new(),
                written: Vec::new(),
            },
            Vec::new(),
            deadline,
        );

        // 连接 1：先读入完整请求，再在写入时经历多次 WouldBlock、Interrupted、部分写与续写
        let req_id_1 = "req-wouldblock-1".to_string();
        let wb_conn = PendingIpcConnection::new(
            MockDrainStream {
                read_chunks: VecDeque::from([Ok(make_req_line(&req_id_1))]),
                write_plan: VecDeque::from([
                    Err(std::io::Error::new(std::io::ErrorKind::WouldBlock, "wb1")),
                    Err(std::io::Error::new(std::io::ErrorKind::WouldBlock, "wb2")),
                    Err(std::io::Error::new(std::io::ErrorKind::Interrupted, "intr")),
                    Ok(17),
                    Err(std::io::Error::new(std::io::ErrorKind::WouldBlock, "wb3")),
                    Ok(19),
                ]),
                written: Vec::new(),
            },
            Vec::new(),
            deadline,
        );

        // 连接 2：后排完整请求，一次立即写完
        let req_id_2 = "req-trailing-2".to_string();
        let trailing_conn = PendingIpcConnection::new(
            MockDrainStream {
                read_chunks: VecDeque::from([Ok(make_req_line(&req_id_2))]),
                write_plan: VecDeque::new(),
                written: Vec::new(),
            },
            Vec::new(),
            deadline,
        );

        // 连接 3：遇到 WriteZero / Ok(0) 的异常连接，应立即失败终止不死循环
        let write_zero_conn = PendingIpcConnection::new(
            MockDrainStream {
                read_chunks: VecDeque::from([Ok(make_req_line("req-wz-3"))]),
                write_plan: VecDeque::from([Ok(0)]),
                written: Vec::new(),
            },
            Vec::new(),
            deadline,
        );

        // 先通过直接调用验证 `advance_nonblocking_write` 完整续写连接 1 的逻辑并能收集输出
        let mut pending = vec![slow_front, wb_conn, trailing_conn, write_zero_conn];
        // 第 1 轮：连接 0 保持 pending(读)，连接 1 进入写阶段并遇到 wb1 留在 pending，连接 2 写完退出，连接 3 WriteZero 退出
        let progressed_1 = step_pending_ipc_connections(&mut pending, &ctx, deadline, max_bytes);
        assert!(progressed_1);
        assert_eq!(pending.len(), 2, "第 1 轮后仅慢读连接 0 与未写完的连接 1 留待续轮");
        assert!(pending[0].write_buf.is_empty());
        assert!(!pending[1].write_buf.is_empty());
        let expected_resp_1 = String::from_utf8(pending[1].write_buf.clone()).unwrap();
        let parsed_1: IpcHandshakeResponse =
            serde_json::from_str(strip_line_ending(&expected_resp_1)).unwrap();
        assert_eq!(parsed_1.status, IpcResponseStatus::ShuttingDown);
        assert_eq!(parsed_1.protocol_version, IPC_PROTOCOL_VERSION);
        assert_eq!(parsed_1.session_id, 95);
        assert_eq!(parsed_1.instance_id, "inst-nonblock-drain");
        assert_eq!(parsed_1.request_id, req_id_1);

        // 第 2 轮：连接 1 遇 wb2 继续保留；第 3 轮：连接 1 经过 Interrupted + 17 字节部分写 + wb3 仍保留；第 4 轮：续写余下全部字节完成！
        assert!(!step_pending_ipc_connections(&mut pending, &ctx, deadline, max_bytes));
        assert_eq!(pending.len(), 2);
        assert!(step_pending_ipc_connections(&mut pending, &ctx, deadline, max_bytes));
        assert_eq!(pending.len(), 2);
        assert_eq!(pending[1].written_pos, 17);
        assert!(step_pending_ipc_connections(&mut pending, &ctx, deadline, max_bytes));
        assert_eq!(pending.len(), 1, "连接 1 在第 4 轮应全部续写完毕并出队");
        assert!(Instant::now() <= deadline);

        // 验证如果到达全局截止时间，即使还有未写完的 WouldBlock 连接也会立即退出不再等待或累加阻塞
        let expired_deadline = Instant::now() - Duration::from_millis(1);
        let mut stuck_write_only = vec![PendingIpcConnection {
            stream: MockDrainStream {
                read_chunks: VecDeque::new(),
                write_plan: VecDeque::from([Err(std::io::Error::new(
                    std::io::ErrorKind::WouldBlock,
                    "never ready",
                ))]),
                written: Vec::new(),
            },
            read_buf: Vec::new(),
            write_buf: b"{\"status\":\"SHUTTING_DOWN\"}\n".to_vec(),
            written_pos: 0,
            read_deadline: expired_deadline,
        }];
        let t0 = Instant::now();
        let _ = step_pending_ipc_connections(&mut stuck_write_only, &ctx, expired_deadline, max_bytes);
        assert!(stuck_write_only.is_empty(), "超出全局截止时间后不得继续滞留等待");
        assert!(t0.elapsed() < Duration::from_millis(20));

        // 验证 advance_nonblocking_write 对分段写入与中断的精确字节拼接
        let mut sink_buf_writer = MockDrainStream {
            read_chunks: VecDeque::new(),
            write_plan: VecDeque::from([
                Err(std::io::Error::new(std::io::ErrorKind::WouldBlock, "wb")),
                Ok(5),
                Err(std::io::Error::new(std::io::ErrorKind::Interrupted, "intr")),
                Ok(7),
            ]),
            written: Vec::new(),
        };
        let mut pos = 0usize;
        let mut prog = false;
        let payload = expected_resp_1.as_bytes();
        let dl = Instant::now() + Duration::from_millis(200);
        assert!(matches!(
            advance_nonblocking_write(&mut sink_buf_writer, payload, &mut pos, dl, &mut prog),
            NonblockingWriteStatus::WouldBlock
        ));
        assert!(matches!(
            advance_nonblocking_write(&mut sink_buf_writer, payload, &mut pos, dl, &mut prog),
            NonblockingWriteStatus::Completed
        ));
        assert_eq!(sink_buf_writer.written, payload);
    }

    #[test]
    fn ui_gate_v2_handshake_compat_handles_legacy_and_modern_clients() {
        let temp_dir =
            app_data_dir().join(format!("test-ipc-n08-compat-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&temp_dir).unwrap();

        let send_raw_json_once = |port: u16, json_line: &str| -> String {
            let addr: SocketAddr = ([127, 0, 0, 1], port).into();
            let mut s = TcpStream::connect_timeout(&addr, IPC_TIMEOUT).unwrap();
            let _ = s.set_read_timeout(Some(IPC_TIMEOUT));
            s.write_all(json_line.as_bytes()).unwrap();
            s.flush().unwrap();
            let mut reply = String::new();
            BufReader::new(s).read_line(&mut reply).unwrap();
            reply
        };

        // 场景 A：旧版 v2 副进程（请求 JSON 缺 `supports_not_ready` 字段，默认 false），
        // 主实例初始未就绪并在 220ms（超过 100ms 新端宽限，但低于 850ms 旧端推迟窗口）后 mark_ui_ready()
        {
            let state_path = temp_dir.join("ipc-v2-s101.json");
            let received = Arc::new(Mutex::new(Vec::<String>::new()));
            let received_cb = received.clone();
            let guard = Arc::new(
                start_deeplink_listener_for_session_at_with_ui_gate(
                    state_path,
                    101,
                    move |uri| {
                        received_cb.lock().unwrap().push(uri);
                        true
                    },
                )
                .unwrap(),
            );

            let notif_uri =
                build_notifications_panel_deeplink(ForumSite::LinuxDo, Some(10)).unwrap();
            let legacy_req_id = uuid::Uuid::new_v4().to_string();
            let legacy_json = format!(
                "{{\"protocol_version\":2,\"session_id\":101,\"target_instance_id\":\"{}\",\"token\":\"{}\",\"request_id\":\"{}\",\"uri\":\"{}\"}}\n",
                guard.instance_id(),
                guard.token,
                legacy_req_id,
                notif_uri
            );

            let marker_guard = guard.clone();
            let marker = std::thread::spawn(move || {
                std::thread::sleep(Duration::from_millis(220));
                marker_guard.mark_ui_ready();
            });

            let reply = send_raw_json_once(guard.port(), &legacy_json);
            marker.join().unwrap();

            let parsed: IpcHandshakeResponse =
                serde_json::from_str(strip_line_ending(&reply)).unwrap();
            assert_eq!(parsed.status, IpcResponseStatus::Ok);
            assert!(parsed.accepted);
            assert_eq!(parsed.request_id, legacy_req_id);
            assert_eq!(received.lock().unwrap().as_slice(), &[notif_uri]);
            drop(guard);
        }

        // 场景 B：旧版 v2 副进程等待期间主实例真停机（begin_shutdown），应立即唤醒返回 SHUTTING_DOWN
        {
            let state_path = temp_dir.join("ipc-v2-s102.json");
            let guard = Arc::new(
                start_deeplink_listener_for_session_at_with_ui_gate(state_path, 102, |_| true)
                    .unwrap(),
            );
            let notif_uri =
                build_notifications_panel_deeplink(ForumSite::LinuxDo, Some(11)).unwrap();
            let legacy_req_id = uuid::Uuid::new_v4().to_string();
            let legacy_json = format!(
                "{{\"protocol_version\":2,\"session_id\":102,\"target_instance_id\":\"{}\",\"token\":\"{}\",\"request_id\":\"{}\",\"uri\":\"{}\"}}\n",
                guard.instance_id(),
                guard.token,
                legacy_req_id,
                notif_uri
            );

            let killer_guard = guard.clone();
            let killer = std::thread::spawn(move || {
                std::thread::sleep(Duration::from_millis(120));
                killer_guard.begin_shutdown();
            });
            let t0 = Instant::now();
            let reply = send_raw_json_once(guard.port(), &legacy_json);
            let elapsed = t0.elapsed();
            killer.join().unwrap();

            assert!(
                elapsed < Duration::from_millis(450),
                "begin_shutdown 应立即唤醒阻塞等待的旧端请求，实际耗时: {elapsed:?}"
            );
            let parsed: IpcHandshakeResponse =
                serde_json::from_str(strip_line_ending(&reply)).unwrap();
            assert_eq!(parsed.status, IpcResponseStatus::ShuttingDown);
            assert!(!parsed.accepted);
            assert_eq!(parsed.reason.as_deref(), Some("server_stopping"));
            drop(guard);
        }

        // 场景 C：旧版 v2 副进程在主实例始终未就绪超时后，必须收到旧端可解析的 ERR 而非 NOT_READY
        {
            let state_path = temp_dir.join("ipc-v2-s103.json");
            let guard =
                start_deeplink_listener_for_session_at_with_ui_gate(state_path, 103, |_| true)
                    .unwrap();
            let notif_uri =
                build_notifications_panel_deeplink(ForumSite::LinuxDo, Some(12)).unwrap();
            let legacy_req_id = uuid::Uuid::new_v4().to_string();
            let legacy_json = format!(
                "{{\"protocol_version\":2,\"session_id\":103,\"target_instance_id\":\"{}\",\"token\":\"{}\",\"request_id\":\"{}\",\"uri\":\"{}\"}}\n",
                guard.instance_id(),
                guard.token,
                legacy_req_id,
                notif_uri
            );

            let reply = send_raw_json_once(guard.port(), &legacy_json);
            let parsed: IpcHandshakeResponse =
                serde_json::from_str(strip_line_ending(&reply)).unwrap();
            assert_eq!(
                parsed.status,
                IpcResponseStatus::Err,
                "旧端超时未就绪绝不能回传旧端不认识的 NOT_READY"
            );
            assert!(!parsed.accepted);
            assert_eq!(parsed.reason.as_deref(), Some("server_not_ready"));
            drop(guard);
        }

        // 场景 D：新版 v2 副进程（supports_not_ready: true）未就绪时在 100ms 宽限期后快速返回 NOT_READY
        {
            let state_path = temp_dir.join("ipc-v2-s104.json");
            let guard =
                start_deeplink_listener_for_session_at_with_ui_gate(state_path, 104, |_| true)
                    .unwrap();
            let notif_uri =
                build_notifications_panel_deeplink(ForumSite::LinuxDo, Some(13)).unwrap();
            let modern_req = IpcHandshakeRequest {
                protocol_version: IPC_PROTOCOL_VERSION,
                session_id: 104,
                target_instance_id: guard.instance_id().to_string(),
                token: guard.token.clone(),
                request_id: uuid::Uuid::new_v4().to_string(),
                uri: notif_uri,
                supports_not_ready: true,
            };
            let t0 = Instant::now();
            let reply = send_raw_json_once(
                guard.port(),
                &format!("{}\n", serde_json::to_string(&modern_req).unwrap()),
            );
            let elapsed = t0.elapsed();
            assert!(
                elapsed < Duration::from_millis(450),
                "新版客户端应快速收到 NOT_READY 并立即退避重连，实际耗时: {elapsed:?}"
            );
            let parsed: IpcHandshakeResponse =
                serde_json::from_str(strip_line_ending(&reply)).unwrap();
            assert_eq!(parsed.status, IpcResponseStatus::NotReady);
            assert!(!parsed.accepted);
            assert_eq!(parsed.reason.as_deref(), Some("server_not_ready"));
            drop(guard);
        }

        let _ = fs::remove_dir_all(&temp_dir);
    }

    #[test]
    fn ui_gate_legacy_wait_does_not_block_accept_and_wakes_all_on_mark_ui_ready() {
        let temp_dir =
            app_data_dir().join(format!("test-ipc-n08-concurrent-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&temp_dir).unwrap();

        let send_raw_json_once = |port: u16, json_line: &str| -> String {
            let addr: SocketAddr = ([127, 0, 0, 1], port).into();
            let mut s = TcpStream::connect_timeout(&addr, IPC_TIMEOUT).unwrap();
            let _ = s.set_read_timeout(Some(IPC_TIMEOUT));
            s.write_all(json_line.as_bytes()).unwrap();
            s.flush().unwrap();
            let mut reply = String::new();
            BufReader::new(s).read_line(&mut reply).unwrap();
            reply
        };

        // 1. 慢未就绪期先连接旧端（supports_not_ready = false）阻塞等 UI 就绪，
        //    同时后排新版/旧版连接必须立即被 accept 并并发处理不受阻，且 200ms 后 mark_ui_ready() 唤醒全部在途连接回 OK
        {
            let state_path = temp_dir.join("ipc-v2-s105.json");
            let received = Arc::new(Mutex::new(Vec::<String>::new()));
            let received_cb = received.clone();
            let guard = Arc::new(
                start_deeplink_listener_for_session_at_with_ui_gate(
                    state_path,
                    105,
                    move |uri| {
                        received_cb.lock().unwrap().push(uri);
                        true
                    },
                )
                .unwrap(),
            );

            let uri_legacy_1 =
                build_notifications_panel_deeplink(ForumSite::LinuxDo, Some(101)).unwrap();
            let uri_legacy_2 =
                build_notifications_panel_deeplink(ForumSite::IdcFlare, Some(102)).unwrap();
            let uri_modern_probe =
                build_notifications_panel_deeplink(ForumSite::LinuxDo, Some(103)).unwrap();

            let req_id_1 = uuid::Uuid::new_v4().to_string();
            let req_id_2 = uuid::Uuid::new_v4().to_string();
            let legacy_json_1 = format!(
                "{{\"protocol_version\":2,\"session_id\":105,\"target_instance_id\":\"{}\",\"token\":\"{}\",\"request_id\":\"{}\",\"uri\":\"{}\"}}\n",
                guard.instance_id(),
                guard.token,
                req_id_1,
                uri_legacy_1
            );
            let legacy_json_2 = format!(
                "{{\"protocol_version\":2,\"session_id\":105,\"target_instance_id\":\"{}\",\"token\":\"{}\",\"request_id\":\"{}\",\"uri\":\"{}\"}}\n",
                guard.instance_id(),
                guard.token,
                req_id_2,
                uri_legacy_2
            );

            // 前排旧客户端先入连接等待 ui_ready
            let port = guard.port();
            let c1 = std::thread::spawn(move || send_raw_json_once(port, &legacy_json_1));
            std::thread::sleep(Duration::from_millis(25));

            // 后排并发探针（supports_not_ready = true）：虽然前排旧端正在等待，探针必须在 ~100ms 内独立收到 NOT_READY（不被阻塞到 200ms 或 1300ms）
            let modern_req = IpcHandshakeRequest {
                protocol_version: IPC_PROTOCOL_VERSION,
                session_id: 105,
                target_instance_id: guard.instance_id().to_string(),
                token: guard.token.clone(),
                request_id: uuid::Uuid::new_v4().to_string(),
                uri: uri_modern_probe,
                supports_not_ready: true,
            };
            let modern_json = format!("{}\n", serde_json::to_string(&modern_req).unwrap());
            let probe_t0 = Instant::now();
            let probe_handle = std::thread::spawn(move || send_raw_json_once(port, &modern_json));

            // 同时再发起第 2 个后排旧客户端并发等待 ui_ready
            let c2 = std::thread::spawn(move || send_raw_json_once(port, &legacy_json_2));

            let probe_reply = probe_handle.join().unwrap();
            let probe_elapsed = probe_t0.elapsed();
            let probe_parsed: IpcHandshakeResponse =
                serde_json::from_str(strip_line_ending(&probe_reply)).unwrap();
            assert_eq!(probe_parsed.status, IpcResponseStatus::NotReady);
            assert!(
                probe_elapsed < Duration::from_millis(260),
                "前排旧客户端等待期间，后排请求必须并发独立完成而非被 accept 主线程阻塞，实际耗时: {probe_elapsed:?}"
            );

            // 在第 1 个旧客户端连接后约 200ms 触发 mark_ui_ready()，双端旧客户端均须成功唤醒并拿到 OK
            std::thread::sleep(Duration::from_millis(80));
            guard.mark_ui_ready();

            let r1: IpcHandshakeResponse =
                serde_json::from_str(strip_line_ending(&c1.join().unwrap())).unwrap();
            let r2: IpcHandshakeResponse =
                serde_json::from_str(strip_line_ending(&c2.join().unwrap())).unwrap();
            assert_eq!(r1.status, IpcResponseStatus::Ok);
            assert!(r1.accepted);
            assert_eq!(r1.request_id, req_id_1);
            assert_eq!(r2.status, IpcResponseStatus::Ok);
            assert!(r2.accepted);
            assert_eq!(r2.request_id, req_id_2);

            let got = received.lock().unwrap();
            assert_eq!(got.len(), 2);
            assert!(got.contains(&uri_legacy_1));
            assert!(got.contains(&uri_legacy_2));
            drop(guard);
        }

        // 2. 验证旧端宽限已提升至 1300ms：若 UI 在 950ms（超过旧 850ms 截断，但在 1300ms 内）就绪，仍应成功拿 OK
        {
            let state_path = temp_dir.join("ipc-v2-s106.json");
            let received = Arc::new(Mutex::new(Vec::<String>::new()));
            let received_cb = received.clone();
            let guard = Arc::new(
                start_deeplink_listener_for_session_at_with_ui_gate(
                    state_path,
                    106,
                    move |uri| {
                        received_cb.lock().unwrap().push(uri);
                        true
                    },
                )
                .unwrap(),
            );
            let uri = build_notifications_panel_deeplink(ForumSite::LinuxDo, Some(106)).unwrap();
            let req_id = uuid::Uuid::new_v4().to_string();
            let legacy_json = format!(
                "{{\"protocol_version\":2,\"session_id\":106,\"target_instance_id\":\"{}\",\"token\":\"{}\",\"request_id\":\"{}\",\"uri\":\"{}\"}}\n",
                guard.instance_id(),
                guard.token,
                req_id,
                uri
            );

            let marker_guard = guard.clone();
            let marker = std::thread::spawn(move || {
                std::thread::sleep(Duration::from_millis(950));
                marker_guard.mark_ui_ready();
            });
            let reply = send_raw_json_once(guard.port(), &legacy_json);
            marker.join().unwrap();

            let parsed: IpcHandshakeResponse =
                serde_json::from_str(strip_line_ending(&reply)).unwrap();
            assert_eq!(parsed.status, IpcResponseStatus::Ok);
            assert!(parsed.accepted);
            assert_eq!(received.lock().unwrap().as_slice(), &[uri]);
            drop(guard);
        }

        let _ = fs::remove_dir_all(&temp_dir);
    }
}
