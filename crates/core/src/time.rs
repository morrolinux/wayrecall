//! UTC calendar dates from Unix milliseconds.

/// Length of a slot, unless set otherwise.
pub const SLOT_MS: u64 = 5 * 60 * 1000;

/// "YYYY-MM-DD"
pub fn day(unix_ms: u64) -> String {
    // Days to civil date, after Howard Hinnant's algorithm.
    let z = unix_ms / 86_400_000 + 719_468;
    let era = z / 146_097;
    let doe = z % 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + u64::from(m <= 2);
    format!("{y:04}-{m:02}-{d:02}")
}

/// "YYYY-MM"
pub fn month(unix_ms: u64) -> String {
    let mut day = day(unix_ms);
    day.truncate(7);
    day
}

/// Packs cover fixed slots; a record belongs to the slot it was taken in.
pub fn slot(unix_ms: u64, slot_ms: u64) -> u64 {
    unix_ms / slot_ms
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dates() {
        assert_eq!(day(0), "1970-01-01");
        assert_eq!(day(86_399_999), "1970-01-01");
        assert_eq!(day(951_782_400_000), "2000-02-29");
        assert_eq!(day(1_796_083_200_000), "2026-12-01");
        assert_eq!(day(4_107_542_400_000), "2100-03-01");
        assert_eq!(month(1_796_083_200_000), "2026-12");
    }
}
