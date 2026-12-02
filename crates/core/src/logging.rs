//! 结构化日志初始化模块（同时输出至控制台 `stderr` 与按日滚动磁盘文件）。

use std::{
    fs::{self, File, OpenOptions},
    io::{self, Write},
    path::{Path, PathBuf},
    sync::{Arc, Mutex, Once},
};

use chrono::{Duration, Local, NaiveDate};
use tracing_subscriber::{EnvFilter, fmt::MakeWriter};

use crate::paths::logs_dir;

const LOG_FILE_PREFIX: &str = "linuxdo-desktop-";
const LOG_FILE_EXT: &str = ".log";
const DEFAULT_RETENTION_DAYS: i64 = 7;

static INIT_LOGGER: Once = Once::new();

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

    fn write_with_date(&self, date: NaiveDate, buf: &[u8]) -> io::Result<usize> {
        let mut guard = self.inner.lock().map_err(|_| {
            io::Error::other("log file mutex poisoned")
        })?;
        if guard.current_date != date || guard.file.is_none() {
            let dir = guard.dir.clone();
            guard.file = open_daily_log_file(&dir, date).ok();
            guard.current_date = date;
            cleanup_old_logs_in(&dir, date, DEFAULT_RETENTION_DAYS);
        }
        if let Some(file) = guard.file.as_mut() {
            let written = file.write(buf)?;
            let _ = file.flush();
            Ok(written)
        } else {
            Ok(buf.len())
        }
    }
}

/// 双通道写入器：同时写入磁盘日志与 `stderr`（写入文件失败时不阻断控制台）。
#[derive(Clone)]
struct TeeLogMakeWriter {
    file_writer: RollingDailyFileWriter,
}

struct TeeLogWriter {
    file_writer: RollingDailyFileWriter,
}

impl Write for TeeLogWriter {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let _ = self.file_writer.write_with_date(Local::now().date_naive(), buf);
        let _ = io::stderr().write_all(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        if let Ok(mut guard) = self.file_writer.inner.lock()
            && let Some(file) = guard.file.as_mut()
        {
            let _ = file.flush();
        }
        let _ = io::stderr().flush();
        Ok(())
    }
}

impl<'a> MakeWriter<'a> for TeeLogMakeWriter {
    type Writer = TeeLogWriter;

    fn make_writer(&'a self) -> Self::Writer {
        TeeLogWriter {
            file_writer: self.file_writer.clone(),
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

    let Ok(raw) = fs::read_to_string(&latest_path) else {
        return format!("读取日志文件失败: {}", latest_path.display());
    };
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

/// 初始化全局结构化日志，重复调用安全且幂等。
pub fn init() {
    INIT_LOGGER.call_once(|| {
        let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| {
            EnvFilter::new(
                "info,linuxdo_desktop=debug,linuxdo_discourse=debug,linuxdo_auth_webview=debug,gpui=warn,gpui_platform=warn",
            )
        });
        let writer = TeeLogMakeWriter {
            file_writer: RollingDailyFileWriter::new(logs_dir()),
        };
        let _ = tracing_subscriber::fmt()
            .with_env_filter(filter)
            .with_ansi(false)
            .with_target(true)
            .with_writer(writer)
            .try_init();
    });
}

#[cfg(test)]
mod tests {
    use super::*;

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
}
