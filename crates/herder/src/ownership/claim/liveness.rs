use super::*;

pub fn now_seconds() -> io::Result<u64> {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .map_err(|_| io::Error::other("system clock unavailable"))
}

/// Expiry is enforced at second precision. Fractional RFC3339 deadlines are
/// rounded down so an effect is never authorized past the supplied deadline.
pub fn ensure_live_at(claim: &ResourceClaim, now_unix_seconds: u64) -> io::Result<()> {
    if claim_live_at(claim, now_unix_seconds)? {
        Ok(())
    } else {
        Err(io::Error::new(io::ErrorKind::TimedOut, "claim expired"))
    }
}

pub(super) fn claim_live_at(claim: &ResourceClaim, now_unix_seconds: u64) -> io::Result<bool> {
    claim
        .expires_at
        .as_deref()
        .map(parse_expiry_seconds)
        .transpose()
        .map(|expiry| expiry.is_none_or(|t| t > now_unix_seconds))
}

/// Accept the existing unix-seconds form and strict RFC3339 numeric timestamps.
pub fn parse_expiry_seconds(value: &str) -> io::Result<u64> {
    let invalid = || {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            "expiry must be RFC3339 or unix-seconds:N",
        )
    };
    if let Some(seconds) = value.strip_prefix("unix-seconds:") {
        if seconds.is_empty() || !seconds.bytes().all(|c| c.is_ascii_digit()) {
            return Err(invalid());
        }
        return seconds.parse().map_err(|_| invalid());
    }
    if !value.is_ascii() || value.len() < 20 || value.len() > 64 {
        return Err(invalid());
    }
    let b = value.as_bytes();
    if b[4] != b'-'
        || b[7] != b'-'
        || !matches!(b[10], b'T' | b't')
        || b[13] != b':'
        || b[16] != b':'
    {
        return Err(invalid());
    }
    let number = |range: std::ops::Range<usize>| -> io::Result<i64> {
        let v = &value[range];
        if !v.bytes().all(|c| c.is_ascii_digit()) {
            return Err(invalid());
        }
        v.parse().map_err(|_| invalid())
    };
    let (year, month, day) = (number(0..4)?, number(5..7)?, number(8..10)?);
    let (hour, minute, second) = (number(11..13)?, number(14..16)?, number(17..19)?);
    if year < 1970 || !(1..=12).contains(&month) || hour > 23 || minute > 59 || second > 59 {
        return Err(invalid());
    }
    let leap = year % 4 == 0 && (year % 100 != 0 || year % 400 == 0);
    let max_day = match month {
        2 => {
            if leap {
                29
            } else {
                28
            }
        }
        4 | 6 | 9 | 11 => 30,
        _ => 31,
    };
    if day < 1 || day > max_day {
        return Err(invalid());
    }
    let mut index = 19;
    if b[index] == b'.' {
        index += 1;
        let start = index;
        while index < b.len() && b[index].is_ascii_digit() {
            index += 1;
        }
        if index == start {
            return Err(invalid());
        }
    }
    let offset = match b.get(index) {
        Some(b'Z' | b'z') if index + 1 == b.len() => 0,
        Some(sign @ (b'+' | b'-')) if index + 6 == b.len() && b[index + 3] == b':' => {
            let h = number(index + 1..index + 3)?;
            let m = number(index + 4..index + 6)?;
            if h > 23 || m > 59 {
                return Err(invalid());
            }
            (h * 3600 + m * 60) * if *sign == b'+' { 1 } else { -1 }
        }
        _ => return Err(invalid()),
    };
    let adjusted_year = year - i64::from(month <= 2);
    let era = adjusted_year / 400;
    let year_of_era = adjusted_year - era * 400;
    let shifted_month = month + if month > 2 { -3 } else { 9 };
    let day_of_year = (153 * shifted_month + 2) / 5 + day - 1;
    let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
    let seconds =
        (era * 146097 + day_of_era - 719468) * 86400 + hour * 3600 + minute * 60 + second - offset;
    u64::try_from(seconds).map_err(|_| invalid())
}
