//! UTC calendar dates and timestamps.

use std::time::{Duration, SystemTime, UNIX_EPOCH};

const DAY_SECS: u64 = 86_400;

/// UTC, to the second; earlier times are clamped to the Unix epoch.
pub(crate) fn rfc3339(time: SystemTime) -> String {
    let seconds = time
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    let days = seconds / DAY_SECS;
    let (year, month, day) = date_from_days(days);
    let in_day = seconds % DAY_SECS;
    let hour = in_day / 3_600;
    let minute = in_day % 3_600 / 60;
    let second = in_day % 60;
    format!("{year:04}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}Z")
}

/// `at` in UTC to the minute, with its date only when that is not today's.
/// Both are RFC 3339.
pub(crate) fn brief(at: &str, now: &str) -> String {
    let (Some(date), Some(clock)) = (at.get(..10), at.get(11..16)) else {
        return at.to_string();
    };
    match now.get(..10) == Some(date) {
        true => format!("{clock} UTC"),
        false => format!("{date} {clock} UTC"),
    }
}

/// `at` in UTC for a narrow column: `15:00` when it is today, else `4 Jan`. Both
/// are RFC 3339.
pub(crate) fn short(at: &str, now: &str) -> String {
    const MONTHS: [&str; 12] = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];
    if let (true, Some(clock)) = (at.get(..10) == now.get(..10), at.get(11..16)) {
        return clock.to_string();
    }
    let part = |range: std::ops::Range<usize>| at.get(range)?.parse::<usize>().ok();
    let month = part(5..7).and_then(|month| MONTHS.get(month.checked_sub(1)?));
    match (part(8..10), month) {
        (Some(day), Some(month)) => format!("{day} {month}"),
        _ => at.to_string(),
    }
}

/// The time of `2027-01-15T08:00:00Z`, with or without a fraction of a second,
/// which is dropped. Only UTC, written as `Z`.
pub(crate) fn parse_rfc3339(text: &str) -> Option<SystemTime> {
    let (date, clock) = text.strip_suffix('Z')?.split_once('T')?;
    let (clock, fraction) = clock.split_once('.').unwrap_or((clock, "0"));
    let digits = |text: &str| !text.is_empty() && text.bytes().all(|b| b.is_ascii_digit());
    let numbers = |text: &str, mark, lengths: [usize; 3]| {
        let parts: Vec<&str> = text.split(mark).collect();
        let parts: [&str; 3] = parts.try_into().ok()?;
        let fits = parts.iter().zip(lengths);
        let fits = fits
            .clone()
            .all(|(part, length)| part.len() == length && digits(part));
        fits.then(|| parts.map(|part| part.parse::<u64>().unwrap_or_default()))
    };
    let [year, month, day] = numbers(date, '-', [4, 2, 2])?;
    let [hour, minute, second] = numbers(clock, ':', [2, 2, 2])?;
    if !digits(fraction) || hour > 23 || minute > 59 || second > 59 {
        return None;
    }
    let days = days_from_date(year, month, day)?;
    let seconds = days * DAY_SECS + hour * 3_600 + minute * 60 + second;
    UNIX_EPOCH.checked_add(Duration::from_secs(seconds))
}

/// Gregorian year, month and day for whole days since 1970-01-01.
pub(crate) fn date_from_days(days: u64) -> (u64, u64, u64) {
    // Howard Hinnant's civil_from_days, with years counted from 1 March.
    let shifted_days = days + 719_468;
    let era = shifted_days / 146_097;
    let day_of_era = shifted_days % 146_097;
    let year_of_era =
        (day_of_era - day_of_era / 1460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let month_from_march = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * month_from_march + 2) / 5 + 1;
    let month = if month_from_march < 10 {
        month_from_march + 3
    } else {
        month_from_march - 9
    };
    let year = era * 400 + year_of_era + u64::from(month <= 2);
    (year, month, day)
}

/// Whole days from 1970-01-01 to a Gregorian date; `None` when there is no such
/// date, or it is earlier.
pub(crate) fn days_from_date(year: u64, month: u64, day: u64) -> Option<u64> {
    if !(1970..=9999).contains(&year) || !(1..=12).contains(&month) || !(1..=31).contains(&day) {
        return None;
    }
    // Howard Hinnant's days_from_civil, the inverse of the above.
    let from_march = if month <= 2 { year - 1 } else { year };
    let (era, year_of_era) = (from_march / 400, from_march % 400);
    let day_of_year = (153 * ((month + 9) % 12) + 2) / 5 + day - 1;
    let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
    let days = era * 146_097 + day_of_era - 719_468;
    // Not so for the 30th of February, which is a day in March here.
    (date_from_days(days) == (year, month, day)).then_some(days)
}

#[cfg(test)]
mod tests;
