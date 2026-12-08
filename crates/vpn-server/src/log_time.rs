//! 日志时间戳统一输出上海时间（UTC+8），不依赖宿主机或容器的时区设置。

use std::fmt;

use chrono::{DateTime, FixedOffset, SecondsFormat, Utc};
use tracing_subscriber::fmt::{format::Writer, time::FormatTime};

const SHANGHAI_OFFSET_SECS: i32 = 8 * 3600;

/// tracing 时间格式化器：RFC 3339、微秒精度、显式 `+08:00` 偏移。
#[derive(Debug, Clone, Copy, Default)]
pub struct ShanghaiTime;

impl FormatTime for ShanghaiTime {
    fn format_time(&self, writer: &mut Writer<'_>) -> fmt::Result {
        writer.write_str(&format_shanghai(Utc::now()))
    }
}

pub fn format_shanghai(time: DateTime<Utc>) -> String {
    let offset = FixedOffset::east_opt(SHANGHAI_OFFSET_SECS).expect("+08:00 是合法偏移");
    time.with_timezone(&offset)
        .to_rfc3339_opts(SecondsFormat::Micros, false)
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    #[test]
    fn formats_utc_instant_as_shanghai_rfc3339() {
        let utc = Utc.with_ymd_and_hms(2026, 12, 8, 3, 17, 41).unwrap()
            + chrono::Duration::microseconds(853_749);
        assert_eq!(format_shanghai(utc), "2026-12-08T11:17:41.853749+08:00");
    }

    #[test]
    fn crosses_date_boundary_and_round_trips_to_same_instant() {
        let utc = Utc.with_ymd_and_hms(2026, 12, 31, 16, 30, 0).unwrap();
        let text = format_shanghai(utc);
        assert_eq!(text, "2027-01-01T00:30:00.000000+08:00");
        assert_eq!(DateTime::parse_from_rfc3339(&text).unwrap(), utc);
    }
}
