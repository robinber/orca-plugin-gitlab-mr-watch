//! Moments GitLab gives, on its own clock.
//!
//! They are only compared with each other and sent back to it, so this computer's clock does not
//! have to agree.

use std::fmt;
use std::str::FromStr;
use std::time::Duration;

use serde::{Deserialize, Serialize};

const DAY_MS: i64 = 24 * 60 * 60 * 1000;
/// The last moment whose year has four digits.
const MAX_MS: u64 = 253_402_300_799_999;

/// Milliseconds since 1970, read from and written as RFC 3339.
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
#[serde(try_from = "String", into = "String")]
pub(crate) struct Timestamp(u64);

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
#[error("this is not a date and time with its offset")]
pub(crate) struct InvalidTimestamp;

impl Timestamp {
    /// The moment `gap` earlier, or 1970 when that is before it.
    pub(crate) fn earlier(self, gap: Duration) -> Self {
        let gap = u64::try_from(gap.as_millis()).unwrap_or(u64::MAX);
        Self(self.0.saturating_sub(gap))
    }
}

impl FromStr for Timestamp {
    type Err = InvalidTimestamp;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        parse(text).ok_or(InvalidTimestamp)
    }
}

impl TryFrom<String> for Timestamp {
    type Error = InvalidTimestamp;

    fn try_from(text: String) -> Result<Self, Self::Error> {
        text.parse()
    }
}

impl From<Timestamp> for String {
    fn from(timestamp: Timestamp) -> Self {
        timestamp.to_string()
    }
}

/// In UTC, with milliseconds.
impl fmt::Display for Timestamp {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let days = self.0 / DAY_MS.unsigned_abs();
        let ms = self.0 % DAY_MS.unsigned_abs();
        let (year, month, day) = date_of(days);
        let (hour, minute, second) = (ms / 3_600_000, ms / 60_000 % 60, ms / 1000 % 60);
        write!(
            f,
            "{year:04}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}.{:03}Z",
            ms % 1000
        )
    }
}

/// `2026-01-31T09:05:00.250Z`, the fraction being optional, or with an offset such as `+02:00`.
fn parse(text: &str) -> Option<Timestamp> {
    let (date, rest) = text.split_once('T')?;
    let (time, offset) = match rest.strip_suffix('Z') {
        Some(time) => (time, 0),
        None => parse_offset(rest)?,
    };
    let [year, month, day] = fields(date, '-', [4, 2, 2])?;
    let (clock, fraction_ms) = match time.split_once('.') {
        Some((clock, fraction)) => (clock, parse_fraction(fraction)?),
        None => (time, 0),
    };
    let [hour, minute, second] = fields(clock, ':', [2, 2, 2])?;
    let is_valid = (1..=12).contains(&month)
        && (1..=days_in_month(year, month)).contains(&day)
        && hour < 24
        && minute < 60
        && second < 60;
    if !is_valid {
        return None;
    }
    let seconds = (hour * 60 + minute - offset) * 60 + second;
    let ms = days_before(year, month, day) * DAY_MS + seconds * 1000 + fraction_ms;
    let ms = u64::try_from(ms).ok().filter(|ms| *ms <= MAX_MS)?;
    Some(Timestamp(ms))
}

/// Splits the time of day from its offset in minutes.
fn parse_offset(text: &str) -> Option<(&str, i64)> {
    let (time, offset) = text.split_at(text.rfind(['+', '-'])?);
    let sign = if offset.starts_with('-') { -1 } else { 1 };
    let [hours, minutes] = fields(offset.get(1..)?, ':', [2, 2])?;
    (hours < 24 && minutes < 60).then_some((time, sign * (hours * 60 + minutes)))
}

/// Whole milliseconds; finer digits are dropped.
fn parse_fraction(digits: &str) -> Option<i64> {
    if digits.is_empty() || !digits.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    format!("{digits}00").get(..3)?.parse().ok()
}

/// Exactly one number of each given width.
fn fields<const N: usize>(text: &str, separator: char, widths: [usize; N]) -> Option<[i64; N]> {
    let mut parts = text.split(separator);
    let mut numbers = [0; N];
    for (number, width) in numbers.iter_mut().zip(widths) {
        let part = parts.next()?;
        let is_number = part.len() == width && part.bytes().all(|byte| byte.is_ascii_digit());
        *number = part.parse().ok().filter(|_| is_number)?;
    }
    parts.next().is_none().then_some(numbers)
}

fn is_leap(year: i64) -> bool {
    year % 4 == 0 && (year % 100 != 0 || year % 400 == 0)
}

fn days_in_month(year: i64, month: i64) -> i64 {
    match month {
        2 if is_leap(year) => 29,
        2 => 28,
        4 | 6 | 9 | 11 => 30,
        _ => 31,
    }
}

// Both conversions count years from March, so that the leap day ends one, in cycles of 400 years
// (146 097 days). 1970-01-01 is day 719 468 of the first cycle.

/// Days from 1970-01-01 to a valid date of year 0 to 9999.
fn days_before(year: i64, month: i64, day: i64) -> i64 {
    let year = if month <= 2 { year - 1 } else { year };
    let cycle = year.div_euclid(400);
    let year_of_cycle = year.rem_euclid(400);
    let day_of_year = (153 * ((month + 9) % 12) + 2) / 5 + day - 1;
    let day_of_cycle = year_of_cycle * 365 + year_of_cycle / 4 - year_of_cycle / 100 + day_of_year;
    cycle * 146_097 + day_of_cycle - 719_468
}

/// The date `days` after 1970-01-01.
fn date_of(days: u64) -> (u64, u64, u64) {
    let days = days + 719_468;
    let cycle = days / 146_097;
    let day_of_cycle = days % 146_097;
    let year_of_cycle =
        (day_of_cycle - day_of_cycle / 1460 + day_of_cycle / 36_524 - day_of_cycle / 146_096) / 365;
    let day_of_year =
        day_of_cycle - (365 * year_of_cycle + year_of_cycle / 4 - year_of_cycle / 100);
    let month_from_march = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * month_from_march + 2) / 5 + 1;
    let month = (month_from_march + 2) % 12 + 1;
    let year = cycle * 400 + year_of_cycle + u64::from(month <= 2);
    (year, month, day)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(text: &str) -> Timestamp {
        text.parse().unwrap()
    }

    #[test]
    fn reads_the_forms_gitlab_writes() {
        for (text, ms) in [
            ("1970-01-01T00:00:00Z", 0),
            ("1970-01-01T00:00:00.001Z", 1),
            ("2000-02-29T00:00:00.000Z", 951_782_400_000),
            ("2000-03-01T00:00:00Z", 951_868_800_000),
            ("2001-09-09T01:46:40.000Z", 1_000_000_000_000),
            ("2001-09-09T03:46:40.000+02:00", 1_000_000_000_000),
            ("2001-09-08T21:16:40-04:30", 1_000_000_000_000),
            ("2001-09-09T01:46:40.5Z", 1_000_000_000_500),
            ("2001-09-09T01:46:40.123999Z", 1_000_000_000_123),
            ("9999-12-31T23:59:59.999Z", MAX_MS),
        ] {
            assert_eq!(text.parse(), Ok(Timestamp(ms)), "{text}");
        }
    }

    #[test]
    fn refuses_anything_else() {
        for text in [
            "",
            "2001-09-09",
            "2001-09-09T01:46:40",
            "2001-09-09 01:46:40Z",
            "2001-9-09T01:46:40Z",
            "2001-13-01T00:00:00Z",
            "2001-00-01T00:00:00Z",
            "2001-02-29T00:00:00Z",
            "2100-02-29T00:00:00Z",
            "2001-04-31T00:00:00Z",
            "2001-09-00T00:00:00Z",
            "2001-09-09T24:00:00Z",
            "2001-09-09T01:60:00Z",
            "2001-09-09T01:46:61Z",
            "2001-09-09T01:46:40.Z",
            "2001-09-09T01:46:40.1x2Z",
            "2001-09-09T01:46:40.é9Z",
            "2001-09-09T01:46:40+0200",
            "2001-09-09T01:46:40+24:00",
            "2001-09-09T01:46:40+02:00Z",
            "2001-09-09T01:46:40Z&state=opened",
            "2001-09-09T+1:46:40Z",
            "1969-12-31T23:59:59Z",
            "1970-01-01T00:00:00+00:01",
            "9999-12-31T23:59:59-00:01",
        ] {
            assert_eq!(
                text.parse::<Timestamp>(),
                Err(InvalidTimestamp),
                "{text:?} was accepted"
            );
        }
    }

    #[test]
    fn every_day_of_the_supported_years_is_written_as_it_is_read() {
        let mut days = 0;
        for year in 1970..=9999 {
            for month in 1..=12 {
                for day in 1..=days_in_month(year, month) {
                    assert_eq!(days_before(year, month, day), days);
                    let date = [year, month, day].map(i64::unsigned_abs);
                    assert_eq!(date_of(days.unsigned_abs()), date.into());
                    days += 1;
                }
            }
        }
        for ms in [0, 1, 999, 951_782_399_999, 1_000_000_000_123, MAX_MS] {
            assert_eq!(at(&Timestamp(ms).to_string()), Timestamp(ms));
        }
        assert_eq!(
            at("2001-09-09T03:46:40.5+02:00").to_string(),
            "2001-09-09T01:46:40.500Z"
        );
    }

    #[test]
    fn going_back_stops_at_1970() {
        let hour = Duration::from_hours(1);
        assert_eq!(
            at("2001-09-09T01:46:40Z").earlier(hour),
            at("2001-09-09T00:46:40Z")
        );
        assert_eq!(at("1970-01-01T00:59:00Z").earlier(hour), Timestamp(0));
        assert_eq!(Timestamp(MAX_MS).earlier(Duration::MAX), Timestamp(0));
    }

    #[test]
    fn a_saved_moment_is_checked_again() {
        let text = "\"2001-09-09T01:46:40.000Z\"";
        let read: Timestamp = serde_json::from_str(text).unwrap();
        assert_eq!(serde_json::to_string(&read).unwrap(), text);
        assert!(serde_json::from_str::<Timestamp>("\"hier\"").is_err());
        assert!(serde_json::from_str::<Timestamp>("1000000000000").is_err());
    }
}
