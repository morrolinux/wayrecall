//! Local time.

use jiff::civil::Date;
use jiff::tz::TimeZone;
use jiff::{Timestamp, Zoned};

pub fn local(unix_ms: u64) -> Zoned {
    i64::try_from(unix_ms)
        .ok()
        .and_then(|ms| Timestamp::from_millisecond(ms).ok())
        .unwrap_or(Timestamp::UNIX_EPOCH)
        .to_zoned(TimeZone::system())
}

pub fn clock(unix_ms: u64) -> String {
    local(unix_ms).strftime("%H:%M").to_string()
}

pub fn seconds(unix_ms: u64) -> String {
    local(unix_ms).strftime("%T").to_string()
}

pub fn title(date: Date) -> String {
    date.strftime("%A %-d %B %Y").to_string()
}

pub fn today() -> Date {
    Zoned::now().date()
}

/// Where the day starts and ends: not always 24 hours.
pub fn bounds(date: Date) -> (u64, u64) {
    let at = |d: Date| {
        d.to_zoned(TimeZone::system())
            .map_or(0, |z| z.timestamp().as_millisecond().max(0) as u64)
    };
    let next = date.tomorrow().unwrap_or(date);
    (at(date), at(next))
}

/// Local dates that a UTC day (YYYY-MM-DD) touches.
pub fn dates(utc_day: &str) -> Vec<Date> {
    let Ok(day) = utc_day.parse::<Date>() else {
        return Vec::new();
    };
    let Ok(start) = day.to_zoned(TimeZone::UTC) else {
        return Vec::new();
    };
    let from = start.timestamp().as_millisecond().max(0) as u64;
    let mut dates = vec![local(from).date(), local(from + 86_399_999).date()];
    dates.dedup();
    dates
}

pub fn now_ms() -> u64 {
    Timestamp::now().as_millisecond().max(0) as u64
}
