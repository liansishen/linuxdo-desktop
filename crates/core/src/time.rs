//! 统一 UTC 时间解析与中文时间格式化工具。

use chrono::{DateTime, Datelike as _, Local, TimeZone, Utc};

/// 话题发帖时间年龄分桶，用于列表日期视觉着色。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TopicAgeBucket {
    /// 今天发布（`HH:mm`）
    Today,
    /// 7 天内发布（`M月D日`）
    WithinWeek,
    /// 30 天内发布（`M月D日`）
    WithinMonth,
    /// 超过 30 天（同年 `M月D日`，跨年 `YYYY-MM-DD`）
    Older,
}

/// 按给定参考时间格式化话题发帖时间，并给出对应的年龄分桶。
pub fn format_topic_creation_time_at(
    rfc3339_utc: &str,
    now_utc: DateTime<Utc>,
) -> Option<(String, TopicAgeBucket)> {
    let parsed = DateTime::parse_from_rfc3339(rfc3339_utc).ok()?;
    let local_dt = parsed.with_timezone(&Local);
    let local_now = now_utc.with_timezone(&Local);
    let days = (local_now.date_naive() - local_dt.date_naive()).num_days();

    let bucket = if days <= 0 {
        TopicAgeBucket::Today
    } else if days <= 7 {
        TopicAgeBucket::WithinWeek
    } else if days <= 30 {
        TopicAgeBucket::WithinMonth
    } else {
        TopicAgeBucket::Older
    };

    let label = if days <= 0 {
        local_dt.format("%H:%M").to_string()
    } else if days <= 30 || local_dt.year() == local_now.year() {
        format!("{}月{}日", local_dt.month(), local_dt.day())
    } else {
        local_dt.format("%Y-%m-%d").to_string()
    };

    Some((label, bucket))
}

/// 使用当前系统时间格式化话题发帖时间，并给出对应的年龄分桶。
pub fn format_topic_creation_time(rfc3339_utc: &str) -> Option<(String, TopicAgeBucket)> {
    format_topic_creation_time_at(rfc3339_utc, Utc::now())
}

/// 解析服务端返回的 UTC RFC3339 时间字符串并转换为本地时间。
pub fn parse_utc_to_local(rfc3339_utc: &str) -> Option<DateTime<Local>> {
    let parsed: DateTime<Utc> = DateTime::parse_from_rfc3339(rfc3339_utc)
        .ok()
        .map(|dt| dt.with_timezone(&Utc))?;
    Some(parsed.with_timezone(&Local))
}

/// 按给定参考时间将 UTC 字符串格式化为中文相对时间文本。
pub fn format_relative_cn_at(rfc3339_utc: &str, now_utc: DateTime<Utc>) -> String {
    let Ok(parsed) = DateTime::parse_from_rfc3339(rfc3339_utc) else {
        return "未知时间".to_string();
    };
    let utc_dt = parsed.with_timezone(&Utc);
    let delta = now_utc.signed_duration_since(utc_dt);
    let secs = delta.num_seconds();

    if secs < 60 {
        return "刚刚".to_string();
    }
    if secs < 3600 {
        return format!("{} 分钟前", secs / 60);
    }
    if secs < 86_400 {
        return format!("{} 小时前", secs / 3600);
    }

    let local_dt = utc_dt.with_timezone(&Local);
    let local_now = now_utc.with_timezone(&Local);
    let days = (local_now.date_naive() - local_dt.date_naive()).num_days();

    if days == 1 {
        return format!("昨天 {}", local_dt.format("%H:%M"));
    }
    if days > 1 && days < 7 {
        return format!("{days} 天前");
    }
    if local_dt.format("%Y").to_string() == local_now.format("%Y").to_string() {
        return local_dt.format("%m-%d").to_string();
    }
    local_dt.format("%Y-%m-%d").to_string()
}

/// 使用当前系统 UTC 时间格式化中文相对时间。
pub fn format_relative_cn(rfc3339_utc: &str) -> String {
    format_relative_cn_at(rfc3339_utc, Utc::now())
}

/// 返回当前 UTC Unix 秒级时间戳。
pub fn now_unix_secs() -> i64 {
    Utc::now().timestamp()
}

/// 返回当前系统 UTC 时间的 RFC3339 字符串。
pub fn now_utc_rfc3339() -> String {
    Utc::now().to_rfc3339()
}

/// 将任意整数秒时间戳转换为 RFC3339 UTC 字符串（便于仿真与测试）。
pub fn timestamp_to_rfc3339_utc(unix_secs: i64) -> String {
    Utc.timestamp_opt(unix_secs, 0)
        .single()
        .unwrap_or_else(Utc::now)
        .to_rfc3339()
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::Duration;

    #[test]
    fn parses_utc_string_into_local_datetime() {
        let local = parse_utc_to_local("2026-12-01T14:30:00Z");
        assert!(local.is_some());
        assert_eq!(local.unwrap().timestamp(), 1_796_135_400);
    }

    #[test]
    fn rejects_invalid_utc_string() {
        assert!(parse_utc_to_local("not-a-timestamp").is_none());
        assert_eq!(
            format_relative_cn_at("bad", Utc::now()),
            "未知时间"
        );
    }

    #[test]
    fn formats_relative_chinese_buckets() {
        let now = Utc.with_ymd_and_hms(2026, 12, 1, 15, 0, 0).unwrap();

        let just_now = (now - Duration::seconds(30)).to_rfc3339();
        assert_eq!(format_relative_cn_at(&just_now, now), "刚刚");

        let mins_ago = (now - Duration::minutes(12)).to_rfc3339();
        assert_eq!(format_relative_cn_at(&mins_ago, now), "12 分钟前");

        let hours_ago = (now - Duration::hours(5)).to_rfc3339();
        assert_eq!(format_relative_cn_at(&hours_ago, now), "5 小时前");

        let three_days = (now - Duration::days(3)).to_rfc3339();
        assert_eq!(format_relative_cn_at(&three_days, now), "3 天前");

        let last_year = Utc.with_ymd_and_hms(2025, 11, 20, 8, 0, 0).unwrap().to_rfc3339();
        assert_eq!(format_relative_cn_at(&last_year, now), "2025-11-20");
    }

    #[test]
    fn formats_topic_creation_age_buckets_and_cross_year() {
        let now_local = Local.with_ymd_and_hms(2026, 12, 2, 15, 30, 0).unwrap();
        let now_utc = now_local.with_timezone(&Utc);

        let today = Local.with_ymd_and_hms(2026, 12, 2, 9, 5, 0).unwrap().with_timezone(&Utc).to_rfc3339();
        let (label_today, bucket_today) = format_topic_creation_time_at(&today, now_utc).unwrap();
        assert_eq!(label_today, "09:05");
        assert_eq!(bucket_today, TopicAgeBucket::Today);

        let week = Local.with_ymd_and_hms(2026, 11, 29, 20, 0, 0).unwrap().with_timezone(&Utc).to_rfc3339();
        let (label_week, bucket_week) = format_topic_creation_time_at(&week, now_utc).unwrap();
        assert_eq!(label_week, "11月29日");
        assert_eq!(bucket_week, TopicAgeBucket::WithinWeek);

        let month = Local.with_ymd_and_hms(2026, 11, 10, 8, 0, 0).unwrap().with_timezone(&Utc).to_rfc3339();
        let (label_month, bucket_month) = format_topic_creation_time_at(&month, now_utc).unwrap();
        assert_eq!(label_month, "11月10日");
        assert_eq!(bucket_month, TopicAgeBucket::WithinMonth);

        let same_year_older = Local.with_ymd_and_hms(2026, 5, 6, 8, 0, 0).unwrap().with_timezone(&Utc).to_rfc3339();
        let (label_older, bucket_older) = format_topic_creation_time_at(&same_year_older, now_utc).unwrap();
        assert_eq!(label_older, "5月6日");
        assert_eq!(bucket_older, TopicAgeBucket::Older);

        let cross_year = Local.with_ymd_and_hms(2025, 11, 1, 8, 0, 0).unwrap().with_timezone(&Utc).to_rfc3339();
        let (label_cross, bucket_cross) = format_topic_creation_time_at(&cross_year, now_utc).unwrap();
        assert_eq!(label_cross, "2025-11-01");
        assert_eq!(bucket_cross, TopicAgeBucket::Older);
    }
}
