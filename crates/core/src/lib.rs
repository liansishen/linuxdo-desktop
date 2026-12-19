//! 核心基础设施 crate：统一时间转换、路径管理、凭据存储、系统外壳与日志初始化。

pub mod credentials;
pub mod deeplink;
pub mod local_state;
pub mod logging;
pub mod notifications;
pub mod paths;
pub mod settings;
pub mod shell;
pub mod site;
pub mod storage_lease;
pub mod time;
pub mod tray;
pub mod updater;

pub use local_state::{
    ExportHistoryEntry, ExportHistoryFormat, ExportHistoryScope, ExportHistoryStatus,
    ExportHistoryTarget, LocalDraftEntry, MAX_EXPORT_HISTORY,
};
pub use shell::{open_local_export_file, reveal_local_file, validate_local_export_file_path};
pub use storage_lease::{sha256_digest, sha256_hex};
pub use site::ForumSite;
