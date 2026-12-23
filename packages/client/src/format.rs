//! Text shared by the CLI and the TUI: times, durations, ids.

use std::time::{Duration, SystemTime};

use time::macros::format_description;
use time::{OffsetDateTime, PrimitiveDateTime};

/// A UTC offset.
pub use time::UtcOffset as Offset;

use crate::models::Timestamp;

/// The local UTC offset. Look it up once, before starting threads: some
/// platforms refuse to say afterwards.
#[must_use]
pub fn local_offset() -> Offset {
    Offset::current_local_offset().unwrap_or(Offset::UTC)
}

fn at(time: Timestamp, offset: Offset) -> Option<OffsetDateTime> {
    #[allow(clippy::cast_possible_truncation)] // milliseconds fit for millennia
    let nanos = i128::from((time * 1e3) as i64) * 1_000_000;
    OffsetDateTime::from_unix_timestamp_nanos(nanos)
        .ok()
        .filter(|_| time > 0.0)
        .map(|t| t.to_offset(offset))
}

/// `2026-01-31 14:05:09`, or `-` for never.
#[must_use]
pub fn datetime(time: Timestamp, offset: Offset) -> String {
    let format = format_description!("[year]-[month]-[day] [hour]:[minute]:[second]");
    at(time, offset)
        .and_then(|t| t.format(format).ok())
        .unwrap_or_else(|| "-".to_owned())
}

/// `01-31 14:05:09.123`, for log lines.
#[must_use]
pub fn log_time(time: Timestamp, offset: Offset) -> String {
    let format = format_description!("[month]-[day] [hour]:[minute]:[second].[subsecond digits:3]");
    at(time, offset)
        .and_then(|t| t.format(format).ok())
        .unwrap_or_else(|| "-".to_owned())
}

/// Now, as Modal writes times.
#[must_use]
pub fn now() -> Timestamp {
    SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs_f64()
}

/// `5m ago`, or `-` for never.
#[must_use]
pub fn ago(time: Timestamp, now: Timestamp) -> String {
    if time <= 0.0 {
        return "-".to_owned();
    }
    format!("{} ago", span(now - time))
}

/// A length of time in its largest unit: `42s`, `5m`, `3h`, `12d`.
#[must_use]
pub fn span(seconds: f64) -> String {
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)] // clamped to 0
    let s = seconds.max(0.0) as u64;
    match s {
        0..60 => format!("{s}s"),
        60..3600 => format!("{}m", s / 60),
        3600..172_800 => format!("{}h", s / 3600),
        _ => format!("{}d", s / 86_400),
    }
}

/// Parse `30s`, `15m`, `2h`, `7d` or `1w`.
#[must_use]
pub fn parse_span(text: &str) -> Option<Duration> {
    let text = text.trim();
    let unit = text.chars().last()?;
    let count: u64 = text[..text.len() - unit.len_utf8()].parse().ok()?;
    let seconds = match unit {
        's' => 1,
        'm' => 60,
        'h' => 3600,
        'd' => 86_400,
        'w' => 604_800,
        _ => return None,
    };
    count
        .checked_mul(seconds)
        .filter(|s| *s > 0)
        .map(Duration::from_secs)
}

/// Parse a moment: a span ago (`2h`), or local time as `2026-01-31`,
/// `2026-01-31 14:05` or `2026-01-31T14:05:09`.
#[must_use]
pub fn parse_when(text: &str, offset: Offset) -> Option<SystemTime> {
    if let Some(span) = parse_span(text) {
        return SystemTime::now().checked_sub(span);
    }
    let text = text.trim().replacen('T', " ", 1);
    let full = match text.len() {
        10 => format!("{text} 00:00:00"),
        16 => format!("{text}:00"),
        _ => text,
    };
    let format = format_description!("[year]-[month]-[day] [hour]:[minute]:[second]");
    PrimitiveDateTime::parse(&full, format)
        .ok()
        .map(|t| t.assume_offset(offset).into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn times() {
        assert_eq!(datetime(0.0, Offset::UTC), "-");
        assert_eq!(datetime(86_400.0, Offset::UTC), "1970-01-02 00:00:00");
        assert_eq!(log_time(1.5, Offset::UTC), "01-01 00:00:01.500");
        assert_eq!(ago(40.0, 100.0), "1m ago");
        assert_eq!(ago(0.0, 100.0), "-");
        assert_eq!(span(200_000.0), "2d");
    }

    #[test]
    fn spans_and_moments_parse() {
        assert_eq!(parse_span("90m"), Some(Duration::from_mins(90)));
        for bad in ["", "m", "0h", "5", "5y", "-1h", "é"] {
            assert_eq!(parse_span(bad), None, "{bad:?}");
        }
        let at = |text| {
            parse_when(text, Offset::UTC)
                .and_then(|t| t.duration_since(SystemTime::UNIX_EPOCH).ok())
                .map(|d| d.as_secs())
        };
        assert_eq!(at("1970-01-02"), Some(86_400));
        assert_eq!(at("1970-01-02T00:01"), Some(86_460));
        assert_eq!(at("1970-01-02 00:00:05"), Some(86_405));
        assert_eq!(at("yesterday"), None);
    }
}
