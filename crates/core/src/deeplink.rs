//! Windows 自定义 URL 协议注册（`discourse://`）与单实例深链转发机制。
//!
//! 用于支持系统默认浏览器 OAuth（Discourse User API Key）授权完成后的回调唤起：
//! 1. 首次或发起授权时在 `HKCU\Software\Classes\discourse` 注册当前可执行文件（无需管理员权限）；
//! 2. 主进程维护本地随机鉴权端口的阻塞监听线程（无轮询零功耗）；
//! 3. 浏览器拉起带有 `discourse://auth_redirect...` 参数的临时进程时，将回调透传给运行中的主进程后静默退出。

use std::{
    fs,
    io::{BufRead, BufReader, Read, Write},
    net::{SocketAddr, TcpListener, TcpStream},
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use anyhow::{Context as _, Result};
use serde::{Deserialize, Serialize};
use tracing::{debug, info, warn};

use crate::paths::app_data_dir;

/// Discourse User API Key 官方授权协议名。
pub const DISCOURSE_AUTH_SCHEME: &str = "discourse";

/// 本地单实例深链 IPC 读写超时与字节上限保护。
const IPC_TIMEOUT: Duration = Duration::from_millis(1500);
const IPC_MAX_LINE_BYTES: u64 = 32 * 1024;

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

/// 判断命令行参数是否为 Discourse 授权回调 URL（`discourse://auth_redirect...`）。
pub fn is_discourse_auth_callback(arg: &str) -> bool {
    let trimmed = arg.trim();
    trimmed.len() >= "discourse://auth_redirect".len()
        && trimmed[.."discourse://auth_redirect".len()]
            .eq_ignore_ascii_case("discourse://auth_redirect")
}

/// 在当前用户注册表（HKCU，无需管理员权限）注册 `discourse://` URL 协议到指定程序。
pub fn register_discourse_protocol(exe_path: &Path) -> Result<()> {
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

#[cfg(target_os = "windows")]
mod windows_reg {
    use std::path::Path;

    use anyhow::{Result, bail};
    use windows::{
        Win32::{
            Foundation::ERROR_SUCCESS,
            System::Registry::{
                HKEY, HKEY_CURRENT_USER, KEY_WRITE, REG_OPTION_NON_VOLATILE, REG_SZ, RegCloseKey,
                RegCreateKeyExW, RegSetValueExW,
            },
        },
        core::PCWSTR,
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

    pub(super) fn register_hkcu_protocol(exe_path: &Path) -> Result<()> {
        let root_key = create_hkcu_subkey(r"Software\Classes\discourse")?;
        set_sz_value(root_key.0, None, "URL:Discourse Protocol")?;
        set_sz_value(root_key.0, Some("URL Protocol"), "")?;

        let cmd_key = create_hkcu_subkey(r"Software\Classes\discourse\shell\open\command")?;
        let command = format!("\"{}\" \"%1\"", exe_path.display());
        set_sz_value(cmd_key.0, None, &command)?;

        Ok(())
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

/// 启动默认路径的单实例深链监听服务。
pub fn start_deeplink_listener<F>(on_uri: F) -> Result<DeepLinkServerGuard>
where
    F: Fn(String) + Send + Sync + 'static,
{
    start_deeplink_listener_at(ipc_state_path(), on_uri)
}

/// 在指定状态文件位置启动单实例深链监听服务（便于测试隔离）。
pub fn start_deeplink_listener_at<F>(
    state_path: PathBuf,
    on_uri: F,
) -> Result<DeepLinkServerGuard>
where
    F: Fn(String) + Send + Sync + 'static,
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
    fs::write(&state_path, serialized).context("写入深链 IPC 状态文件失败")?;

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

fn handle_ipc_connection<F>(stream: &mut TcpStream, expected_token: &str, on_uri: &F)
where
    F: Fn(String),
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
    {
        let _ = stream.write_all(b"ERR\n");
        return;
    }

    let provided_token = token_line.trim();
    let uri = uri_line.trim();
    if provided_token != expected_token || !is_discourse_auth_callback(uri) {
        warn!("拒绝非法的本地深链 IPC 请求");
        let _ = stream.write_all(b"ERR\n");
        return;
    }

    let _ = stream.write_all(b"OK\n");
    let _ = stream.flush();
    debug!("收到并接受来自副进程的授权回调深链");
    on_uri(uri.to_string());
}

/// 尝试将授权回调深链转发至正在运行的主实例（默认状态文件路径）。
pub fn try_forward_deeplink(uri: &str) -> bool {
    try_forward_deeplink_at(&ipc_state_path(), uri)
}

/// 尝试将授权回调深链转发至指定状态文件指向的实例。
pub fn try_forward_deeplink_at(state_path: &Path, uri: &str) -> bool {
    let trimmed_uri = uri.trim();
    if !is_discourse_auth_callback(trimmed_uri) {
        return false;
    }

    let Ok(raw) = fs::read_to_string(state_path) else {
        return false;
    };
    let Ok(state) = serde_json::from_str::<IpcState>(&raw) else {
        return false;
    };

    let addr: SocketAddr = ([127, 0, 0, 1], state.port).into();
    let Ok(mut stream) = TcpStream::connect_timeout(&addr, IPC_TIMEOUT) else {
        return false;
    };

    let _ = stream.set_read_timeout(Some(IPC_TIMEOUT));
    let _ = stream.set_write_timeout(Some(IPC_TIMEOUT));

    let payload = format!("{}\n{}\n", state.token, trimmed_uri);
    if stream.write_all(payload.as_bytes()).is_err() || stream.flush().is_err() {
        return false;
    }

    let mut reply = String::new();
    let mut reader = BufReader::new(stream.take(64));
    if reader.read_line(&mut reply).unwrap_or(0) == 0 {
        return false;
    }
    reply.trim_start().starts_with("OK")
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
        assert!(!is_discourse_auth_callback("https://linux.do"));
    }

    #[test]
    fn forwards_deeplink_end_to_end_and_rejects_bad_token() {
        let temp_dir = app_data_dir().join(format!("test-ipc-{}", uuid::Uuid::new_v4()));
        let state_path = temp_dir.join("ipc.json");

        let received = Arc::new(Mutex::new(Vec::<String>::new()));
        let received_clone = received.clone();

        let guard = start_deeplink_listener_at(state_path.clone(), move |uri| {
            received_clone.lock().unwrap().push(uri);
        })
        .expect("启动测试 IPC 服务失败");

        let callback = "discourse://auth_redirect?payload=hello&oneTimePassword=deadbeef";
        assert!(try_forward_deeplink_at(&state_path, callback));

        // 篡改 token 应被拒绝
        let addr: SocketAddr = ([127, 0, 0, 1], guard.port).into();
        let mut rogue = TcpStream::connect_timeout(&addr, IPC_TIMEOUT).unwrap();
        rogue
            .write_all(format!("wrong-token\n{callback}\n").as_bytes())
            .unwrap();
        let mut reply = String::new();
        BufReader::new(rogue).read_line(&mut reply).unwrap();
        assert!(reply.starts_with("ERR"));

        std::thread::sleep(Duration::from_millis(50));
        let entries = received.lock().unwrap();
        assert_eq!(entries.as_slice(), &[callback]);

        drop(guard);
        let _ = fs::remove_dir_all(&temp_dir);
    }
}
