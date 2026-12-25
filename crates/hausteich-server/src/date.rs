//! ISO-8601 UTC date normalization for filter comparisons.
//!
//! Returns a fixed-width sortable UTC key. Accepted inputs are `YYYY-MM-DD`
//! (treated as midnight UTC) and `YYYY-MM-DDTHH:MM:SS[.fraction]Z` (also
//! `z`, `+00:00`, `-00:00`).

pub(crate) fn normalize_iso8601_utc(value: &str) -> Option<String> {
    let value = value.trim();
    let (date_part, time_part) = if value.len() == 10 {
        (value, None)
    } else if value.len() > 11 && (value.as_bytes()[10] == b'T' || value.as_bytes()[10] == b't') {
        (&value[..10], Some(&value[11..]))
    } else {
        return None;
    };

    parse_date(date_part)?;
    let (hour, minute, second, nanos) = match time_part {
        None => (0u32, 0u32, 0u32, 0u32),
        Some(time) => parse_time(time)?,
    };
    Some(format!(
        "{date_part}T{hour:02}:{minute:02}:{second:02}.{nanos:09}Z"
    ))
}

fn parse_date(date: &str) -> Option<(u32, u32, u32)> {
    let bytes = date.as_bytes();
    if bytes.len() != 10 || bytes[4] != b'-' || bytes[7] != b'-' {
        return None;
    }
    let year = parse_number(&date[0..4])?;
    let month = parse_number(&date[5..7])?;
    let day = parse_number(&date[8..10])?;
    if !(1..=12).contains(&month) {
        return None;
    }
    let max_day = days_in_month(year, month);
    if day == 0 || day > max_day {
        return None;
    }
    Some((year, month, day))
}

fn parse_time(time: &str) -> Option<(u32, u32, u32, u32)> {
    let bytes = time.as_bytes();
    if bytes.len() < 9 || bytes[2] != b':' || bytes[5] != b':' {
        return None;
    }
    let hour = parse_number(&time[0..2])?;
    let minute = parse_number(&time[3..5])?;
    let second = parse_number(&time[6..8])?;
    if hour > 23 || minute > 59 || second > 59 {
        return None;
    }
    let rest = &time[8..];
    let rest = if let Some(frac) = rest.strip_prefix('.') {
        let digits = frac.bytes().take_while(u8::is_ascii_digit).count();
        if digits == 0 {
            return None;
        }
        let fraction = &frac[..digits];
        let rest_after = &frac[digits..];
        // Pad or truncate to nanoseconds.
        let mut nanos_text = fraction.chars().take(9).collect::<String>();
        while nanos_text.len() < 9 {
            nanos_text.push('0');
        }
        let nanos = parse_number(&nanos_text)?;
        (rest_after, nanos)
    } else {
        (rest, 0)
    };
    let (zone, nanos) = rest;
    if !matches!(
        zone,
        "Z" | "z" | "+00:00" | "-00:00" | "+0000" | "-0000" | "+00" | "-00"
    ) {
        return None;
    }
    Some((hour, minute, second, nanos))
}

fn parse_number(text: &str) -> Option<u32> {
    if text.is_empty() || !text.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    text.parse::<u32>().ok()
}

fn days_in_month(year: u32, month: u32) -> u32 {
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 => {
            if (year.is_multiple_of(4) && !year.is_multiple_of(100)) || year.is_multiple_of(400) {
                29
            } else {
                28
            }
        }
        _ => 0,
    }
}

#[cfg(test)]
mod tests {
    use super::normalize_iso8601_utc;

    #[test]
    fn normalizes_dates_and_timestamps_for_comparison() {
        assert_eq!(
            normalize_iso8601_utc("2026-07-01").as_deref(),
            Some("2026-07-01T00:00:00.000000000Z")
        );
        assert_eq!(
            normalize_iso8601_utc("2026-07-01T01:02:03Z").as_deref(),
            Some("2026-07-01T01:02:03.000000000Z")
        );
        assert_eq!(
            normalize_iso8601_utc("2026-07-01T01:02:03.5Z").as_deref(),
            Some("2026-07-01T01:02:03.500000000Z")
        );
        assert_eq!(
            normalize_iso8601_utc("2026-07-01T01:02:03.123456789Z").as_deref(),
            Some("2026-07-01T01:02:03.123456789Z")
        );
        assert_eq!(
            normalize_iso8601_utc("2024-02-29"),
            Some("2024-02-29T00:00:00.000000000Z".to_string())
        );
        assert_eq!(normalize_iso8601_utc("2025-02-29"), None);
        assert_eq!(normalize_iso8601_utc("2026-01-01T24:00:00Z"), None);
        assert_eq!(normalize_iso8601_utc("not-a-date"), None);
    }
}
