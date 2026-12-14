//! Local time.

use jiff::civil::{Date, Time};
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

/// A time of day as typed: 9, 9:30 or 09:30.
pub fn typed(text: &str) -> Option<Time> {
    let text = text.trim();
    let (hour, minute) = text.split_once(':').unwrap_or((text, "0"));
    let number = |s: &str| {
        let digits = (1..=2).contains(&s.len()) && s.bytes().all(|b| b.is_ascii_digit());
        digits.then(|| s.parse().ok()).flatten()
    };
    Time::new(number(hour)?, number(minute)?, 0, 0).ok()
}

/// When it is that time of that day.
pub fn at(date: Date, time: Time) -> u64 {
    date.to_datetime(time)
        .to_zoned(TimeZone::system())
        .map_or(0, |z| z.timestamp().as_millisecond().max(0) as u64)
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn times_as_typed() {
        let time = |h, m| Time::new(h, m, 0, 0).ok();
        assert_eq!(typed("9"), time(9, 0));
        assert_eq!(typed(" 9:05 "), time(9, 5));
        assert_eq!(typed("23:59"), time(23, 59));
        for wrong in ["", ":", "9:", "24:00", "12:60", "+9:00", "009:00", "ab"] {
            assert_eq!(typed(wrong), None, "{wrong}");
        }
    }
}
