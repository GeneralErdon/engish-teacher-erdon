//! Python's `datetime` objects as the api's YAML and JSON readers build them: a date, or a naive
//! or aware datetime, printed as Python prints them, and built with Python 3.14's checks and
//! messages.

use std::fmt::Write as _;

use chrono::{Datelike as _, FixedOffset, NaiveDate, NaiveDateTime, NaiveTime, Timelike as _};

/// Python's `datetime.datetime`: naive, or aware with a fixed offset (`datetime.timezone`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PyDateTime {
    pub naive: NaiveDateTime,
    pub offset: Option<FixedOffset>,
}

impl PyDateTime {
    /// `isoformat(sep)`: microseconds only when not zero, the offset as `+HH:MM` (with seconds
    /// when it has them).
    #[must_use]
    pub fn isoformat(&self, sep: char) -> String {
        let mut text = format!(
            "{}{sep}{}",
            date_isoformat(self.naive.date()),
            time_isoformat(self.naive.time())
        );
        if let Some(offset) = self.offset {
            text.push_str(&offset_isoformat(offset.local_minus_utc()));
        }
        text
    }

    /// `str()`: `isoformat(' ')`.
    #[must_use]
    pub fn py_str(&self) -> String {
        self.isoformat(' ')
    }

    /// `repr()`: `datetime.datetime(2026, 12, 1, 15, 30, 12, tzinfo=…)`, dropping a zero
    /// microsecond, then a zero second.
    #[must_use]
    pub fn repr(&self) -> String {
        let date = self.naive.date();
        let time = self.naive.time();
        let mut parts = vec![
            date.year().to_string(),
            date.month().to_string(),
            date.day().to_string(),
            time.hour().to_string(),
            time.minute().to_string(),
            time.second().to_string(),
            (time.nanosecond() / 1000).to_string(),
        ];
        if parts.last().is_some_and(|part| part == "0") {
            parts.pop();
            if parts.last().is_some_and(|part| part == "0") {
                parts.pop();
            }
        }
        let mut text = format!("datetime.datetime({}", parts.join(", "));
        if let Some(offset) = self.offset {
            text.push_str(", tzinfo=");
            text.push_str(&timezone_repr(offset.local_minus_utc()));
        }
        text.push(')');
        text
    }

    /// The instant, for an aware datetime: its naive time less its offset.
    #[must_use]
    pub fn utc(&self) -> Option<NaiveDateTime> {
        let offset = self.offset?;
        self.naive
            .checked_sub_signed(chrono::TimeDelta::seconds(i64::from(
                offset.local_minus_utc(),
            )))
    }
}

/// `date.isoformat()`: `YYYY-MM-DD`.
#[must_use]
pub fn date_isoformat(date: NaiveDate) -> String {
    format!("{:04}-{:02}-{:02}", date.year(), date.month(), date.day())
}

/// `date.__repr__`: `datetime.date(2026, 12, 1)`.
#[must_use]
pub fn date_repr(date: NaiveDate) -> String {
    format!(
        "datetime.date({}, {}, {})",
        date.year(),
        date.month(),
        date.day()
    )
}

fn time_isoformat(time: NaiveTime) -> String {
    let micro = time.nanosecond() / 1000;
    let mut text = format!(
        "{:02}:{:02}:{:02}",
        time.hour(),
        time.minute(),
        time.second()
    );
    if micro != 0 {
        let _ = write!(text, ".{micro:06}");
    }
    text
}

/// An offset in seconds as `isoformat` writes it: `+HH:MM`, `:SS` when it has seconds.
fn offset_isoformat(seconds: i32) -> String {
    let sign = if seconds < 0 { '-' } else { '+' };
    let seconds = seconds.unsigned_abs();
    let (hours, minutes, rest) = (seconds / 3600, seconds / 60 % 60, seconds % 60);
    let mut text = format!("{sign}{hours:02}:{minutes:02}");
    if rest != 0 {
        let _ = write!(text, ":{rest:02}");
    }
    text
}

/// `timezone.__repr__`: `datetime.timezone.utc`, or `datetime.timezone(<timedelta>)`.
#[must_use]
pub fn timezone_repr(seconds: i32) -> String {
    if seconds == 0 {
        "datetime.timezone.utc".to_owned()
    } else {
        format!(
            "datetime.timezone({})",
            timedelta_repr(i64::from(seconds), 0)
        )
    }
}

/// `timedelta.__repr__` of `seconds` and `micro`: days, seconds and microseconds normalised as
/// Python keeps them (seconds in `0..86400`), the zero ones left out.
#[must_use]
pub fn timedelta_repr(seconds: i64, micro: i64) -> String {
    let total = i128::from(seconds) * 1_000_000 + i128::from(micro);
    let days = total.div_euclid(86_400_000_000);
    let rest = total.rem_euclid(86_400_000_000);
    let (seconds, micro) = (rest / 1_000_000, rest % 1_000_000);
    let mut parts = Vec::new();
    if days != 0 {
        parts.push(format!("days={days}"));
    }
    if seconds != 0 {
        parts.push(format!("seconds={seconds}"));
    }
    if micro != 0 {
        parts.push(format!("microseconds={micro}"));
    }
    if parts.is_empty() {
        "datetime.timedelta(0)".to_owned()
    } else {
        format!("datetime.timedelta({})", parts.join(", "))
    }
}

/// `datetime.date(year, month, day)`, or Python's `ValueError` text.
///
/// # Errors
/// "year must be in 1..9999, not 0", "month must be in 1..12, not 13", "day 30 must be in range
/// 1..28 for month 2 in year 2026".
pub fn date(year: i64, month: i64, day: i64) -> Result<NaiveDate, String> {
    if !(1..=9999).contains(&year) {
        return Err(format!("year must be in 1..9999, not {year}"));
    }
    if !(1..=12).contains(&month) {
        return Err(format!("month must be in 1..12, not {month}"));
    }
    let year = i32::try_from(year).unwrap_or(1);
    let month = u32::try_from(month).unwrap_or(1);
    let days = days_in_month(year, month);
    if day < 1 || day > i64::from(days) {
        return Err(format!(
            "day {day} must be in range 1..{days} for month {month} in year {year}"
        ));
    }
    NaiveDate::from_ymd_opt(year, month, u32::try_from(day).unwrap_or(1)).ok_or_else(|| {
        format!("day {day} must be in range 1..{days} for month {month} in year {year}")
    })
}

fn days_in_month(year: i32, month: u32) -> u32 {
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        _ if (year % 4 == 0 && year % 100 != 0) || year % 400 == 0 => 29,
        _ => 28,
    }
}

/// `datetime.time` fields checked as `datetime.datetime` checks them, or Python's text.
///
/// # Errors
/// "hour must be in 0..23, not 24", and the same for the minute and second.
pub fn time(hour: i64, minute: i64, second: i64, micro: i64) -> Result<NaiveTime, String> {
    if !(0..=23).contains(&hour) {
        return Err(format!("hour must be in 0..23, not {hour}"));
    }
    if !(0..=59).contains(&minute) {
        return Err(format!("minute must be in 0..59, not {minute}"));
    }
    if !(0..=59).contains(&second) {
        return Err(format!("second must be in 0..59, not {second}"));
    }
    if !(0..=999_999).contains(&micro) {
        return Err(format!("microsecond must be in 0..999999, not {micro}"));
    }
    let field = |value: i64| u32::try_from(value).unwrap_or(0);
    NaiveTime::from_hms_micro_opt(field(hour), field(minute), field(second), field(micro))
        .ok_or_else(|| format!("hour must be in 0..23, not {hour}"))
}

/// `datetime.timezone(timedelta(seconds=…))`, or Python's text for an offset of a day or more.
///
/// # Errors
/// "offset must be a timedelta strictly between -timedelta(hours=24) and timedelta(hours=24),
/// not datetime.timedelta(days=1)".
pub fn timezone(seconds: i64) -> Result<FixedOffset, String> {
    if seconds <= -86_400 || seconds >= 86_400 {
        return Err(format!(
            "offset must be a timedelta strictly between -timedelta(hours=24) and \
             timedelta(hours=24), not {}",
            timedelta_repr(seconds, 0)
        ));
    }
    FixedOffset::east_opt(i32::try_from(seconds).unwrap_or(0))
        .ok_or_else(|| format!("offset {seconds} out of range"))
}
