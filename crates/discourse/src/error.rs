//! Discourse 客户端统一错误类型定义。

use thiserror::Error;

/// 网络传输失败所处的请求阶段。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TransportStage {
    /// 请求尚未发出（DNS 解析、TCP/代理建连、TLS 握手或请求构造失败）。
    PreSend,
    /// 请求已进入或完成发送，在等待响应或读取响应体期间失败（写结果未知）。
    PostSend,
}

/// Discourse 网络与协议请求错误。
#[derive(Debug, Error)]
pub enum DiscourseError {
    /// 请求命中 Cloudflare 人机验证或 WAF 挑战。
    #[error("请求触发 Cloudflare 安全校验（HTTP {status}）")]
    CfChallenge { url: String, status: u16 },

    /// 当前会话未登录或已失效。
    #[error("登录会话无效或已过期（HTTP 401/403）")]
    Unauthorized,

    /// 命中服务端限流（HTTP 429）。
    #[error("请求过于频繁，请稍后重试")]
    RateLimited { retry_after_secs: Option<u64> },

    /// 服务端存在更新的草稿序号（HTTP 409）。
    #[error("云端存在更新的草稿版本，请确认是否覆盖（HTTP 409）")]
    DraftConflict,

    /// 发帖或回帖已提交至服务端人工审核队列。
    #[error("内容已提交审核队列（当前待审 {pending_count} 条）")]
    Enqueued { pending_count: u32 },

    /// 其他非 2xx HTTP 状态码。
    #[error("服务端返回异常状态码 HTTP {status}: {body_preview}")]
    HttpStatus { status: u16, body_preview: String },

    /// 分阶段网络传输错误（保留是否超时及发送前后阶段信息）。
    #[error("网络请求失败: {message}")]
    Transport {
        stage: TransportStage,
        timed_out: bool,
        message: String,
    },

    /// 收到 2xx 响应但响应体反序列化失败（写请求可能已在服务端生效）。
    #[error("数据解析失败（HTTP {status}）: {message}")]
    ResponseParse { status: u16, message: String },

    /// 底层网络传输错误（连接、TLS、超时等）。
    #[error("网络请求失败: {0}")]
    Network(String),

    /// JSON 反序列化或响应格式错误。
    #[error("数据解析失败: {0}")]
    Parse(String),

    /// 本地 MessageBus 通道绑定已与当前有效会话状态失配（非远端 HTTP 401，绝不据此清空账号或盲退订认证频道）。
    #[error("MessageBus 会话绑定已过时: {reason}")]
    MessageBusBindingStale { reason: String },
}

impl DiscourseError {
    /// 返回错误是否由超时引起（连接超时、发送等待超时或读取响应体超时）。
    pub fn is_timeout(&self) -> bool {
        match self {
            Self::Transport { timed_out, .. } => *timed_out,
            _ => false,
        }
    }

    /// 返回该错误在写操作场景下是否属于「已发出但结果未知」。
    ///
    /// - 发送前失败（连接/DNS/TLS/构造失败、写前预检降级）、明确业务拒绝（4xx/3xx/429/401/CF 挑战）返回 `false`；
    /// - 发出后结果未知（`send()`/`resp.text()` 超时或中断、未证明业务拒绝的 `500..=599`、`2xx` 但响应体反序列化失败）返回 `true`。
    pub fn is_write_outcome_uncertain(&self) -> bool {
        matches!(
            self,
            Self::Transport {
                stage: TransportStage::PostSend,
                ..
            } | Self::HttpStatus {
                status: 500..=599,
                ..
            } | Self::ResponseParse { .. }
        )
    }

    /// 返回服务端返回的、可安全向用户展示的业务错误消息。
    ///
    /// 当错误为 [`DiscourseError::HttpStatus`] 且 `body_preview` 非空、非脱敏占位符
    /// （不以 `[redacted` 开头）时返回 `Some(...)`；其余情况返回 `None`。
    pub fn user_facing_server_message(&self) -> Option<&str> {
        match self {
            Self::HttpStatus { body_preview, .. } => {
                let trimmed = body_preview.trim();
                if trimmed.is_empty() || trimmed.starts_with("[redacted") {
                    None
                } else {
                    Some(trimmed)
                }
            }
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classifies_timeout_and_write_outcome_uncertainty() {
        let pre_send_err = DiscourseError::Transport {
            stage: TransportStage::PreSend,
            timed_out: false,
            message: "tcp connect refused".into(),
        };
        assert!(!pre_send_err.is_timeout());
        assert!(!pre_send_err.is_write_outcome_uncertain());
        let stale = DiscourseError::MessageBusBindingStale {
            reason: "session_gen drifted".into(),
        };
        assert!(!stale.is_timeout());
        assert!(!stale.is_write_outcome_uncertain());

        let pre_send_timeout = DiscourseError::Transport {
            stage: TransportStage::PreSend,
            timed_out: true,
            message: "connect timed out".into(),
        };
        assert!(pre_send_timeout.is_timeout());
        assert!(!pre_send_timeout.is_write_outcome_uncertain());

        let post_send_timeout = DiscourseError::Transport {
            stage: TransportStage::PostSend,
            timed_out: true,
            message: "operation timed out".into(),
        };
        assert!(post_send_timeout.is_timeout());
        assert!(post_send_timeout.is_write_outcome_uncertain());

        let post_send_reset = DiscourseError::Transport {
            stage: TransportStage::PostSend,
            timed_out: false,
            message: "unexpected eof while reading body".into(),
        };
        assert!(!post_send_reset.is_timeout());
        assert!(post_send_reset.is_write_outcome_uncertain());

        for status in [500_u16, 501, 502, 503, 504, 599] {
            let err = DiscourseError::HttpStatus {
                status,
                body_preview: "server or gateway error".into(),
            };
            assert!(!err.is_timeout());
            assert!(err.is_write_outcome_uncertain());
        }

        for status in [302_u16, 400, 403, 404, 422] {
            let err = DiscourseError::HttpStatus {
                status,
                body_preview: "rejected".into(),
            };
            assert!(!err.is_timeout());
            assert!(!err.is_write_outcome_uncertain());
        }

        let parse_after_2xx = DiscourseError::ResponseParse {
            status: 200,
            message: "eof while parsing value".into(),
        };
        assert!(!parse_after_2xx.is_timeout());
        assert!(parse_after_2xx.is_write_outcome_uncertain());

        assert!(!DiscourseError::Unauthorized.is_write_outcome_uncertain());
        assert!(!DiscourseError::DraftConflict.is_write_outcome_uncertain());
        assert!(
            !DiscourseError::RateLimited {
                retry_after_secs: Some(30),
            }
            .is_write_outcome_uncertain()
        );
        assert!(
            !DiscourseError::CfChallenge {
                url: "https://linux.do".into(),
                status: 403,
            }
            .is_write_outcome_uncertain()
        );
        assert!(!DiscourseError::Parse("bad json".into()).is_write_outcome_uncertain());
    }

    #[test]
    fn extracts_user_facing_server_message_safely() {
        let err_422 = DiscourseError::HttpStatus {
            status: 422,
            body_preview: "标题太短了".into(),
        };
        assert_eq!(err_422.user_facing_server_message(), Some("标题太短了"));

        let err_trimmed = DiscourseError::HttpStatus {
            status: 400,
            body_preview: "  参数格式有误  ".into(),
        };
        assert_eq!(
            err_trimmed.user_facing_server_message(),
            Some("参数格式有误")
        );

        for redacted in [
            "[redacted json body, len=128]",
            "[redacted html body, len=512]",
            "[redacted empty body]",
            "   ",
            "",
        ] {
            let err = DiscourseError::HttpStatus {
                status: 422,
                body_preview: redacted.into(),
            };
            assert_eq!(err.user_facing_server_message(), None);
        }

        assert_eq!(DiscourseError::Unauthorized.user_facing_server_message(), None);
        assert_eq!(DiscourseError::DraftConflict.user_facing_server_message(), None);
        assert_eq!(
            DiscourseError::Enqueued { pending_count: 1 }.user_facing_server_message(),
            None
        );
        assert_eq!(
            DiscourseError::Parse("bad".into()).user_facing_server_message(),
            None
        );
    }
}
