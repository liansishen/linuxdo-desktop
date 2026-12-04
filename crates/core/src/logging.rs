//! 结构化日志初始化模块（同时输出至控制台 `stderr` 与按日滚动磁盘文件）。

use std::{
    borrow::Cow,
    fs::{self, File, OpenOptions},
    io::{self, Read as _, Seek as _, SeekFrom, Write},
    path::{Path, PathBuf},
    sync::{Arc, Mutex, Once},
};

use chrono::{Duration, Local, NaiveDate};
use tracing::{Event, Level, Metadata, Subscriber, field::Visit, subscriber::Interest};
use tracing_subscriber::{
    EnvFilter, Layer,
    fmt::MakeWriter,
    layer::{Context, SubscriberExt as _},
    util::SubscriberInitExt as _,
};

use crate::paths::logs_dir;

const LOG_FILE_PREFIX: &str = "linuxdo-desktop-";
const LOG_FILE_EXT: &str = ".log";
const DEFAULT_RETENTION_DAYS: i64 = 7;
const MAX_LOG_TAIL_BYTES: u64 = 256 * 1024;
const DIRECT_WRITE_NOISE_PREFIX: &str = "No localised string for ";

static INIT_LOGGER: Once = Once::new();

/// 清洗字节流中的 NUL（`0x00`）字节：无 NUL 时直接借用原切片零分配；含 NUL 时剔除。
/// UTF-8 多字节字符（含全部 CJK 字符）不可能包含 `0x00` 字节，因此可安全保持多字节字符完整。
fn sanitize_nul_bytes(buf: &[u8]) -> Cow<'_, [u8]> {
    if !buf.contains(&0) {
        Cow::Borrowed(buf)
    } else {
        Cow::Owned(buf.iter().copied().filter(|&b| b != 0).collect())
    }
}

fn is_gpui_direct_write_source(file_path: &str) -> bool {
    let normalized = file_path.replace('\\', "/");
    normalized.contains("gpui-pre-windows") && normalized.contains("src/direct_write.rs")
}

fn message_starts_with_direct_write_noise_prefix(message: &str) -> bool {
    if !message.as_bytes().contains(&0) {
        return message.starts_with(DIRECT_WRITE_NOISE_PREFIX);
    }
    let mut remaining = DIRECT_WRITE_NOISE_PREFIX.as_bytes();
    for &byte in message.as_bytes() {
        if byte == 0 {
            continue;
        }
        let Some((&expected, rest)) = remaining.split_first() else {
            return true;
        };
        if byte != expected {
            return false;
        }
        remaining = rest;
    }
    remaining.is_empty()
}

fn should_suppress_direct_write_locale_error(
    level: Level,
    file_path: Option<&str>,
    message: &str,
) -> bool {
    if level != Level::ERROR {
        return false;
    }
    let Some(path) = file_path else {
        return false;
    };
    is_gpui_direct_write_source(path) && message_starts_with_direct_write_noise_prefix(message)
}

#[derive(Default)]
struct DirectWriteEventInspector {
    log_file: Option<String>,
    message: Option<String>,
}

impl Visit for DirectWriteEventInspector {
    fn record_str(&mut self, field: &tracing::field::Field, value: &str) {
        match field.name() {
            "log.file" => self.log_file = Some(value.to_string()),
            "message" => self.message = Some(value.to_string()),
            _ => {}
        }
    }

    fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
        use std::fmt::Write as _;
        match field.name() {
            "log.file" if self.log_file.is_none() => {
                let mut buf = String::new();
                if write!(&mut buf, "{value:?}").is_ok() {
                    let unquoted = buf
                        .strip_prefix('"')
                        .and_then(|s| s.strip_suffix('"'))
                        .unwrap_or(&buf);
                    self.log_file = Some(unquoted.to_string());
                }
            }
            "message" if self.message.is_none() => {
                let mut buf = String::new();
                if write!(&mut buf, "{value:?}").is_ok() {
                    self.message = Some(buf);
                }
            }
            _ => {}
        }
    }
}

/// 精确屏蔽锁定依赖 `gpui-pre-windows/src/direct_write.rs` 在缺失本地化名称时发出的噪音 ERROR。
struct DirectWriteNoiseFilterLayer;

impl<S: Subscriber> Layer<S> for DirectWriteNoiseFilterLayer {
    fn register_callsite(&self, _metadata: &'static Metadata<'static>) -> Interest {
        Interest::always()
    }

    fn event_enabled(&self, event: &Event<'_>, _ctx: Context<'_, S>) -> bool {
        let level = *event.metadata().level();
        if level != Level::ERROR {
            return true;
        }
        let mut inspector = DirectWriteEventInspector::default();
        event.record(&mut inspector);
        let file_path = inspector
            .log_file
            .as_deref()
            .or_else(|| event.metadata().file());
        let Some(message) = inspector.message.as_deref() else {
            return true;
        };
        !should_suppress_direct_write_locale_error(level, file_path, message)
    }
}

struct DailyFileState {
    dir: PathBuf,
    current_date: NaiveDate,
    file: Option<File>,
}

/// 按自然日切分的线程安全日志文件写入器。
#[derive(Clone)]
pub struct RollingDailyFileWriter {
    inner: Arc<Mutex<DailyFileState>>,
}

impl RollingDailyFileWriter {
    /// 创建并初始化按日滚动写入器，并清理超期旧日志（首次写入时惰性打开当日文件）。
    pub fn new(dir: PathBuf) -> Self {
        let _ = fs::create_dir_all(&dir);
        let today = Local::now().date_naive();
        cleanup_old_logs_in(&dir, today, DEFAULT_RETENTION_DAYS);
        Self {
            inner: Arc::new(Mutex::new(DailyFileState {
                dir,
                current_date: today,
                file: None,
            })),
        }
    }

    fn write_sanitized_with_date(&self, date: NaiveDate, sanitized: &[u8]) -> io::Result<()> {
        let mut guard = self
            .inner
            .lock()
            .map_err(|_| io::Error::other("log file mutex poisoned"))?;
        if guard.current_date != date || guard.file.is_none() {
            let dir = guard.dir.clone();
            guard.file = open_daily_log_file(&dir, date).ok();
            guard.current_date = date;
            cleanup_old_logs_in(&dir, date, DEFAULT_RETENTION_DAYS);
        }
        if let Some(file) = guard.file.as_mut() {
            file.write_all(sanitized)?;
            let _ = file.flush();
        }
        Ok(())
    }

    #[cfg(test)]
    fn write_with_date(&self, date: NaiveDate, buf: &[u8]) -> io::Result<usize> {
        let clean = sanitize_nul_bytes(buf);
        self.write_sanitized_with_date(date, &clean)?;
        Ok(buf.len())
    }
}

/// 共用双通道 NUL 清洗写入器：两个 sink 接收完全一致的清洗后字节，且始终返回原始 `buf.len()`。
struct SanitizingTeeWriter<W> {
    file_writer: RollingDailyFileWriter,
    secondary: W,
}

impl<W: Write> Write for SanitizingTeeWriter<W> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let clean = sanitize_nul_bytes(buf);
        let _ = self
            .file_writer
            .write_sanitized_with_date(Local::now().date_naive(), &clean);
        let _ = self.secondary.write_all(&clean);
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        if let Ok(mut guard) = self.file_writer.inner.lock()
            && let Some(file) = guard.file.as_mut()
        {
            let _ = file.flush();
        }
        let _ = self.secondary.flush();
        Ok(())
    }
}

/// 双通道写入器：同时写入磁盘日志与 `stderr`（写入文件失败时不阻断控制台）。
#[derive(Clone)]
struct TeeLogMakeWriter {
    file_writer: RollingDailyFileWriter,
}

type TeeLogWriter = SanitizingTeeWriter<io::Stderr>;

impl<'a> MakeWriter<'a> for TeeLogMakeWriter {
    type Writer = TeeLogWriter;

    fn make_writer(&'a self) -> Self::Writer {
        SanitizingTeeWriter {
            file_writer: self.file_writer.clone(),
            secondary: io::stderr(),
        }
    }
}

fn log_file_path_for_date(dir: &Path, date: NaiveDate) -> PathBuf {
    dir.join(format!(
        "{LOG_FILE_PREFIX}{}{LOG_FILE_EXT}",
        date.format("%Y-%m-%d")
    ))
}

fn open_daily_log_file(dir: &Path, date: NaiveDate) -> io::Result<File> {
    fs::create_dir_all(dir)?;
    OpenOptions::new()
        .create(true)
        .append(true)
        .open(log_file_path_for_date(dir, date))
}

fn parse_log_file_date(file_name: &str) -> Option<NaiveDate> {
    let stem = file_name
        .strip_prefix(LOG_FILE_PREFIX)?
        .strip_suffix(LOG_FILE_EXT)?;
    NaiveDate::parse_from_str(stem, "%Y-%m-%d").ok()
}

/// 清理 `dir` 中早于 `today - retention_days` 的按日日志文件。
pub fn cleanup_old_logs_in(dir: &Path, today: NaiveDate, retention_days: i64) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    let cutoff = today - Duration::days(retention_days.max(1));
    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_file() {
            continue;
        }
        let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        if let Some(date) = parse_log_file_date(name)
            && date < cutoff
        {
            let _ = fs::remove_file(path);
        }
    }
}

/// 返回指定日志目录下最新日志文件的最后 `max_lines` 行内容。
pub fn read_recent_log_lines_from(dir: &Path, max_lines: usize) -> String {
    if max_lines == 0 {
        return String::new();
    }
    let Ok(entries) = fs::read_dir(dir) else {
        return "暂无日志目录或尚未产生诊断日志。".to_string();
    };
    let mut dated_files: Vec<(NaiveDate, PathBuf)> = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_file() {
            continue;
        }
        if let Some(name) = path.file_name().and_then(|n| n.to_str())
            && let Some(date) = parse_log_file_date(name)
        {
            dated_files.push((date, path));
        }
    }
    dated_files.sort_by_key(|(date, _)| *date);
    let Some((_, latest_path)) = dated_files.pop() else {
        return "尚未产生诊断日志。".to_string();
    };

    let Ok(mut file) = File::open(&latest_path) else {
        return format!("读取日志文件失败: {}", latest_path.display());
    };
    let len = file.metadata().map(|m| m.len()).unwrap_or(0);
    let offset = len.saturating_sub(MAX_LOG_TAIL_BYTES);
    if offset > 0 && file.seek(SeekFrom::Start(offset)).is_err() {
        return format!("定位日志文件尾部失败: {}", latest_path.display());
    }
    let mut buf = Vec::new();
    if file.read_to_end(&mut buf).is_err() {
        return format!("读取日志文件失败: {}", latest_path.display());
    }
    let slice = if offset > 0 {
        match buf.iter().position(|&b| b == b'\n') {
            Some(pos) => &buf[pos + 1..],
            None => &buf[..],
        }
    } else {
        &buf[..]
    };
    let raw = String::from_utf8_lossy(slice);
    let lines: Vec<&str> = raw.lines().collect();
    let start = lines.len().saturating_sub(max_lines);
    let tail = lines[start..].join("\n");
    if tail.is_empty() {
        format!("日志文件 {} 当前为空。", latest_path.display())
    } else {
        tail
    }
}

/// 读取默认日志目录中最新日志文件尾部 `max_lines` 行。
pub fn read_recent_log_lines(max_lines: usize) -> String {
    read_recent_log_lines_from(&logs_dir(), max_lines)
}

fn default_env_filter() -> EnvFilter {
    EnvFilter::try_from_default_env().unwrap_or_else(|_| {
        EnvFilter::new(
            "info,linuxdo_desktop=debug,linuxdo_discourse=debug,linuxdo_auth_webview=debug,gpui=warn,gpui_platform=warn",
        )
    })
}

fn build_subscriber<W>(
    writer: W,
    env_filter: EnvFilter,
) -> impl Subscriber + Send + Sync
where
    W: for<'a> MakeWriter<'a> + Send + Sync + 'static,
{
    let fmt_layer = tracing_subscriber::fmt::layer()
        .with_ansi(false)
        .with_target(true)
        .log_internal_errors(true)
        .with_writer(writer);
    tracing_subscriber::registry()
        .with(fmt_layer)
        .with(DirectWriteNoiseFilterLayer)
        .with(env_filter)
}

/// 初始化全局结构化日志，重复调用安全且幂等。
pub fn init() {
    INIT_LOGGER.call_once(|| {
        let filter = default_env_filter();
        let writer = TeeLogMakeWriter {
            file_writer: RollingDailyFileWriter::new(logs_dir()),
        };
        let _ = build_subscriber(writer, filter).try_init();
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Clone, Default)]
    struct SharedBufferWriter {
        buf: Arc<Mutex<Vec<u8>>>,
    }

    impl SharedBufferWriter {
        fn snapshot(&self) -> Vec<u8> {
            self.buf.lock().unwrap().clone()
        }

        fn as_string(&self) -> String {
            String::from_utf8(self.snapshot()).expect("日志输出必须保持合法 UTF-8")
        }
    }

    impl Write for SharedBufferWriter {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            self.buf.lock().unwrap().extend_from_slice(buf);
            Ok(buf.len())
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    impl<'a> MakeWriter<'a> for SharedBufferWriter {
        type Writer = SharedBufferWriter;

        fn make_writer(&'a self) -> Self::Writer {
            self.clone()
        }
    }

    #[test]
    fn rolling_writer_rotates_cleans_old_files_and_reads_tail() {
        let dir = std::env::temp_dir().join(format!("linuxdo_logs_test_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();

        let today = Local::now().date_naive();
        let old_date = today - Duration::days(14);
        let old_file = log_file_path_for_date(&dir, old_date);
        fs::write(&old_file, "old log line\n").unwrap();

        let writer = RollingDailyFileWriter::new(dir.clone());
        writer
            .write_with_date(today, b"line 1\nline 2\nline 3\nline 4\n")
            .unwrap();
        cleanup_old_logs_in(&dir, today, 7);

        assert!(!old_file.exists());
        let today_file = log_file_path_for_date(&dir, today);
        assert!(today_file.exists());

        let tail = read_recent_log_lines_from(&dir, 2);
        assert_eq!(tail, "line 3\nline 4");

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn direct_write_noise_filter_rule_matches_precisely() {
        assert!(should_suppress_direct_write_locale_error(
            Level::ERROR,
            Some(r"C:\Users\dev\.cargo\registry\src\idx\gpui-pre-windows-0.3.15\src\direct_write.rs"),
            "No localised string for ja-JP\0\0\0",
        ));
        assert!(should_suppress_direct_write_locale_error(
            Level::ERROR,
            Some("crates/gpui-pre-windows/src/direct_write.rs"),
            "\0No \0localised string for en-GB\0",
        ));

        // 保留同文件其他 DirectWrite 错误
        assert!(!should_suppress_direct_write_locale_error(
            Level::ERROR,
            Some(r"C:\Users\dev\.cargo\registry\src\idx\gpui-pre-windows-0.3.15\src\direct_write.rs"),
            "Failed to initialize IDWriteFactory",
        ));
        // 保留非 ERROR 级别
        assert!(!should_suppress_direct_write_locale_error(
            Level::WARN,
            Some("gpui-pre-windows-0.3.15/src/direct_write.rs"),
            "No localised string for ja-JP",
        ));
        // 保留其他来源同文案错误
        assert!(!should_suppress_direct_write_locale_error(
            Level::ERROR,
            Some("crates/app/src/workspace.rs"),
            "No localised string for ja-JP",
        ));
        assert!(!should_suppress_direct_write_locale_error(
            Level::ERROR,
            Some("gpui-fast-windows-0.1.20/src/direct_write.rs"),
            "No localised string for ja-JP",
        ));
        assert!(!should_suppress_direct_write_locale_error(
            Level::ERROR,
            None,
            "No localised string for ja-JP",
        ));
    }

    #[test]
    fn subscriber_filters_direct_write_noise_and_preserves_rust_log_directives() {
        let sink = SharedBufferWriter::default();
        let filter = EnvFilter::new("info,custom_diag=debug");
        let subscriber = build_subscriber(sink.clone(), filter);

        tracing::subscriber::with_default(subscriber, || {
            // 1. 模拟 tracing-log 桥接过来的 gpui-pre-windows DirectWrite 日语 locale 错误 -> 应拦截
            tracing::error!(
                target: "log",
                { log.file = r"C:\Users\dev\.cargo\registry\src\mirror\gpui-pre-windows-0.3.15\src\direct_write.rs" },
                "No localised string for ja-JP\0\0\0"
            );
            // 2. 同文件其他错误 -> 必须保留
            tracing::error!(
                target: "log",
                { log.file = r"C:\Users\dev\.cargo\registry\src\mirror\gpui-pre-windows-0.3.15\src\direct_write.rs" },
                "DirectWrite CreateTextFormat failed"
            );
            // 3. 其他来源同文案错误 -> 必须保留
            tracing::error!(
                target: "log",
                { log.file = "crates/app/src/main.rs" },
                "No localised string for en-US"
            );
            // 4. 元数据自带 file() 且命中 direct_write.rs 的同文案 ERROR -> 也应拦截
            tracing::error!(
                target: "log",
                { log.file = "crates/gpui-pre-windows/src/direct_write.rs" },
                "No localised string for {}",
                "ko-KR\0"
            );
            // 5. RUST_LOG 自定义指令仍生效（custom_diag=debug 放行，other_mod=debug 被挡）
            tracing::debug!(target: "custom_diag", "custom debug visible");
            tracing::debug!(target: "other_mod", "hidden debug");
        });

        let output = sink.as_string();
        assert!(!output.contains("ja-JP"));
        assert!(!output.contains("ko-KR"));
        assert!(!output.contains('\0'));
        assert!(output.contains("DirectWrite CreateTextFormat failed"));
        assert!(output.contains("No localised string for en-US"));
        assert!(output.contains("custom debug visible"));
        assert!(!output.contains("hidden debug"));
    }

    #[test]
    fn tee_writer_sanitizes_nul_consistently_zero_alloc_on_clean_and_preserves_cjk() {
        let clean_input = "正常中文日志 hello\n".as_bytes();
        assert!(matches!(sanitize_nul_bytes(clean_input), Cow::Borrowed(_)));

        let dir = std::env::temp_dir().join(format!("linuxdo_nul_tee_test_{}", uuid::Uuid::new_v4()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();

        let secondary = SharedBufferWriter::default();
        let file_writer = RollingDailyFileWriter::new(dir.clone());
        let mut tee = SanitizingTeeWriter {
            file_writer,
            secondary: secondary.clone(),
        };

        // 无 NUL 正常写入
        let n1 = tee.write(clean_input).unwrap();
        assert_eq!(n1, clean_input.len());

        // 含多个 NUL 与 CJK 混排：write 必须返回原始输入长度
        let dirty_input = "日本語テスト\0中文\0\0混合\0end\n".as_bytes();
        let n2 = tee.write(dirty_input).unwrap();
        assert_eq!(n2, dirty_input.len());

        // 跨边界拆分的 3 字节 UTF-8 CJK 字符（'中' = [0xE4, 0xB8, 0xAD]）夹带邻近 NUL
        let zhong = "中".as_bytes();
        assert_eq!(zhong.len(), 3);
        let part1 = [zhong[0], zhong[1]];
        let part2 = [zhong[2], 0, b'A', b'\n'];
        assert_eq!(tee.write(&part1).unwrap(), part1.len());
        assert_eq!(tee.write(&part2).unwrap(), part2.len());
        tee.flush().unwrap();

        let today = Local::now().date_naive();
        let file_bytes = fs::read(log_file_path_for_date(&dir, today)).unwrap();
        let sec_bytes = secondary.snapshot();

        assert_eq!(file_bytes, sec_bytes);
        assert!(!file_bytes.contains(&0));
        let text = String::from_utf8(file_bytes).expect("清洗后磁盘日志必须保持合法 UTF-8 与 CJK 完整");
        assert_eq!(
            text,
            "正常中文日志 hello\n日本語テスト中文混合end\n中A\n"
        );

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn read_recent_log_lines_from_tails_large_utf8_log_without_corrupting_boundary() {
        let dir = std::env::temp_dir().join(format!("linuxdo_log_tail_test_{}", uuid::Uuid::new_v4()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();

        let today = Local::now().date_naive();
        let path = log_file_path_for_date(&dir, today);

        let mut content = String::new();
        let mut idx = 0usize;
        while content.len() < 320 * 1024 {
            content.push_str(&format!(
                "2026-12-04T00:00:00Z INFO linuxdo_desktop: 中文日志样本行编号={idx:06} 测试多字节边界截断与尾行解析\n"
            ));
            idx += 1;
        }
        fs::write(&path, content.as_bytes()).unwrap();

        let tail = read_recent_log_lines_from(&dir, 5);
        assert!(!tail.contains('\u{FFFD}'), "尾读结果不应包含 UTF-8 替换字符");
        let lines: Vec<&str> = tail.lines().collect();
        assert_eq!(lines.len(), 5);
        let first_expected = format!("编号={:06}", idx - 5);
        let last_expected = format!("编号={:06}", idx - 1);
        assert!(lines[0].contains(&first_expected), "line0={}", lines[0]);
        assert!(lines[4].contains(&last_expected), "line4={}", lines[4]);

        let _ = fs::remove_dir_all(&dir);
    }
}
