//! Python's `datetime` objects as the api's YAML and JSON readers build them: a date, or a naive
//! or aware datetime, printed as Python prints them, and built with Python 3.14's checks and
//! messages.

use std::fmt::Write as _;

use chrono::{
    DateTime, Datelike as _, FixedOffset, NaiveDate, NaiveDateTime, NaiveTime, Offset as _,
    TimeZone as _, Timelike as _,
};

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

/// A naive local time made aware, as Python's `astimezone()` makes it; `None` when Python
/// raises (a date out of range).
pub type LocalZone =
    std::sync::Arc<dyn Fn(NaiveDateTime) -> Option<DateTime<FixedOffset>> + Send + Sync>;

/// The [`LocalZone`] of a zone given by its UTC offset at each UTC instant: CPython's C
/// `astimezone()` for a naive datetime (`local_timezone_from_local`, through `local_to_seconds`
/// at fold 0 and 1). An overlap takes the earlier instant; a gap is read with the offset before
/// it and shown in the offset after it; a step that leaves the years 1 to 9999 is `None`.
pub fn local_zone(
    offset_at: impl Fn(NaiveDateTime) -> Option<FixedOffset> + Send + Sync + 'static,
) -> LocalZone {
    std::sync::Arc::new(move |naive| made_aware(naive, &offset_at))
}

/// The api's own zone: [`local_zone`] over the system's.
#[must_use]
pub fn system_zone() -> LocalZone {
    local_zone(|utc| Some(chrono::Local.offset_from_utc_datetime(&utc).fix()))
}

/// The UTC instant of `seconds` past the epoch, within the years 1 to 9999.
fn instant(seconds: i64) -> Option<NaiveDateTime> {
    let at = DateTime::from_timestamp(seconds, 0)?.naive_utc();
    (1..=9999).contains(&at.year()).then_some(at)
}

/// C's `local(u)`: the local time at the instant `u`, in seconds past the epoch as if it were
/// UTC; `None` where its year leaves 1 to 9999.
fn local(u: i64, offset_at: &dyn Fn(NaiveDateTime) -> Option<FixedOffset>) -> Option<i64> {
    let at = DateTime::from_timestamp(u, 0)?.naive_utc();
    let offset = offset_at(at)?;
    let local = u.checked_add(i64::from(offset.local_minus_utc()))?;
    instant(local).map(|_| local)
}

/// C's `local_to_seconds`: the instant whose local time is `t`, the earlier one at `fold`
/// 0 and the later at 1; in a gap, the later at 0 and the earlier at 1.
fn local_to_seconds(
    t: i64,
    fold: bool,
    offset_at: &dyn Fn(NaiveDateTime) -> Option<FixedOffset>,
) -> Option<i64> {
    const MAX_FOLD_SECONDS: i64 = 24 * 3600;
    let a = local(t, offset_at)? - t;
    let u1 = t - a;
    let t1 = local(u1, offset_at)?;
    let b = if t1 == t {
        let u2 = if fold {
            u1 + MAX_FOLD_SECONDS
        } else {
            u1 - MAX_FOLD_SECONDS
        };
        let b = local(u2, offset_at)? - u2;
        if a == b {
            return Some(u1);
        }
        b
    } else {
        t1 - u1
    };
    let u2 = t - b;
    let t2 = local(u2, offset_at)?;
    if t2 == t {
        return Some(u2);
    }
    if t1 == t {
        return Some(u1);
    }
    Some(if fold { u1.min(u2) } else { u1.max(u2) })
}

fn made_aware(
    naive: NaiveDateTime,
    offset_at: &dyn Fn(NaiveDateTime) -> Option<FixedOffset>,
) -> Option<DateTime<FixedOffset>> {
    let t = naive.and_utc().timestamp();
    let mut seconds = local_to_seconds(t, false, offset_at)?;
    let seconds2 = local_to_seconds(t, true, offset_at)?;
    // Detect the gap: at fold 0, `seconds2 > seconds` is false there.
    if seconds2 < seconds {
        seconds = seconds2;
    }
    let own = offset_at(instant(seconds)?)?;
    let utc =
        naive.checked_sub_signed(chrono::TimeDelta::seconds(i64::from(own.local_minus_utc())))?;
    if !(1..=9999).contains(&utc.year()) {
        return None;
    }
    let shown = offset_at(utc)?;
    let aware = shown.from_utc_datetime(&utc);
    (1..=9999).contains(&aware.year()).then_some(aware)
}

/// An aware datetime as it is; a naive one made aware through `zone`.
#[must_use]
pub fn local_aware(datetime: &PyDateTime, zone: &LocalZone) -> Option<DateTime<FixedOffset>> {
    match datetime.offset {
        Some(offset) => offset.from_local_datetime(&datetime.naive).single(),
        None => zone(datetime.naive),
    }
}

/// `datetime.fromisoformat(text)` as CPython 3.14's C `datetime` reads it
/// (`datetime_fromisoformat`, over the text's UTF-8 bytes); `None` where it raises. An offset
/// with a fraction of a second is cut to whole seconds toward zero (ruling: a `FixedOffset`
/// holds whole seconds).
#[must_use]
pub fn from_isoformat(text: &str) -> Option<PyDateTime> {
    let bytes = text.as_bytes();
    let separator = iso_separator(bytes)?;
    let (mut year, mut month, mut day) = iso_date(bytes, separator)?;
    let (mut hour, minute, second, micro, offset) = if bytes.len() > separator {
        // The separator is any one character: C skips it by its UTF-8 lead byte.
        let lead = byte(bytes, separator);
        let width = if lead & 0x80 == 0 {
            1
        } else {
            match lead & 0xf0 {
                0xe0 => 3,
                0xf0 => 4,
                _ => 2,
            }
        };
        iso_time(bytes.get(separator + width..)?)?
    } else {
        (0, 0, 0, 0, None)
    };
    // C rolls 24:00 over only for months 1 to 12; month 0 keeps 24 and is refused below.
    if hour == 24 && (1..=12).contains(&month) {
        let days = if (1..=12).contains(&month) {
            i64::from(days_in_month(
                i32::try_from(year).unwrap_or(1),
                u32::try_from(month).unwrap_or(1),
            ))
        } else {
            0
        };
        if day <= days {
            if minute != 0 || second != 0 || micro != 0 {
                return None;
            }
            hour = 0;
            day += 1;
            if day > days {
                day = 1;
                month += 1;
                if month > 12 {
                    month = 1;
                    year += 1;
                }
            }
        }
    }
    let date = date(year, month, day).ok()?;
    let time = time(hour, minute, second, micro).ok()?;
    let offset = match offset {
        None => None,
        Some(seconds) => Some(timezone(seconds).ok()?),
    };
    Some(PyDateTime {
        naive: NaiveDateTime::new(date, time),
        offset,
    })
}

/// The byte at `index`, a NUL past the end, as C reads a NUL-terminated string.
fn byte(bytes: &[u8], index: usize) -> u8 {
    bytes.get(index).copied().unwrap_or(0)
}

/// C's `parse_digits`: `count` ASCII digits from `*at`.
fn digits(bytes: &[u8], at: &mut usize, count: usize) -> Option<i64> {
    let mut value = 0;
    for _ in 0..count {
        let digit = byte(bytes, *at).wrapping_sub(b'0');
        if digit > 9 {
            return None;
        }
        value = value * 10 + i64::from(digit);
        *at += 1;
    }
    Some(value)
}

/// C's `_find_isoformat_datetime_separator`.
fn iso_separator(bytes: &[u8]) -> Option<usize> {
    let length = bytes.len();
    if length == 7 {
        return Some(7);
    }
    if byte(bytes, 4) == b'-' {
        if byte(bytes, 5) == b'W' {
            if length < 8 {
                return None;
            }
            if length > 8 && byte(bytes, 8) == b'-' {
                if length == 9 {
                    return None;
                }
                if length > 10 && byte(bytes, 10).is_ascii_digit() {
                    return Some(8);
                }
                return Some(10);
            }
            return Some(8);
        }
        return Some(10);
    }
    if byte(bytes, 4) == b'W' {
        let mut index = 7;
        while index < length && byte(bytes, index).is_ascii_digit() {
            index += 1;
        }
        if index < 9 {
            return Some(index);
        }
        return Some(if index % 2 == 0 { 7 } else { 8 });
    }
    Some(8)
}

/// C's `parse_isoformat_date`: a calendar date, or an ISO week date made one; unchecked until
/// the datetime is made.
fn iso_date(bytes: &[u8], length: usize) -> Option<(i64, i64, i64)> {
    let mut at = 0;
    let year = digits(bytes, &mut at, 4)?;
    let uses_separator = byte(bytes, at) == b'-';
    at += usize::from(uses_separator);
    if byte(bytes, at) == b'W' {
        at += 1;
        let week = digits(bytes, &mut at, 2)?;
        let mut weekday = 1;
        if at < length {
            if uses_separator {
                if byte(bytes, at) != b'-' {
                    return None;
                }
                at += 1;
            }
            weekday = digits(bytes, &mut at, 1)?;
        }
        return iso_week_date(year, week, weekday);
    }
    let month = digits(bytes, &mut at, 2)?;
    if uses_separator {
        if byte(bytes, at) != b'-' {
            return None;
        }
        at += 1;
    }
    let day = digits(bytes, &mut at, 2)?;
    Some((year, month, day))
}

/// C's `iso_to_ymd`.
fn iso_week_date(year: i64, week: i64, weekday: i64) -> Option<(i64, i64, i64)> {
    if !(1..=9999).contains(&year) || !(1..=7).contains(&weekday) {
        return None;
    }
    let year = i32::try_from(year).ok()?;
    let weekday = chrono::Weekday::try_from(u8::try_from(weekday - 1).ok()?).ok()?;
    let date = NaiveDate::from_isoywd_opt(year, u32::try_from(week).ok()?, weekday)?;
    Some((
        i64::from(date.year()),
        i64::from(date.month()),
        i64::from(date.day()),
    ))
}

/// C's `parse_hh_mm_ss_ff` over `bytes[start..end]`: hours, minutes, seconds, microseconds,
/// and whether a byte other than the string's end follows (its `1`).
fn iso_hh_mm_ss_ff(bytes: &[u8], start: usize, end: usize) -> Option<([i64; 4], bool)> {
    let mut values = [0; 4];
    let mut at = start;
    let mut has_separator = true;
    for (index, value) in values.iter_mut().take(3).enumerate() {
        *value = digits(bytes, &mut at, 2)?;
        let c = byte(bytes, at);
        at += 1;
        if index == 0 {
            has_separator = c == b':';
        }
        // A decimal mark only after the seconds, before anything else is looked at.
        if c == b'.' || c == b',' {
            if index < 2 {
                return None;
            }
            break;
        }
        if at >= end {
            return Some((values, c != 0));
        }
        if has_separator && c == b':' {
            if index == 2 {
                return None;
            }
            continue;
        }
        if has_separator {
            return None;
        }
        at -= 1;
    }
    // C reads a fraction after the loop, whichever way it ended.
    let count = end.saturating_sub(at).min(6);
    if count == 0 {
        return None;
    }
    let mut micro = digits(bytes, &mut at, count)?;
    if count < 6 {
        micro *= 10_i64.pow(u32::try_from(6 - count).ok()?);
    }
    values[3] = micro;
    while byte(bytes, at).is_ascii_digit() {
        at += 1;
    }
    Some((values, byte(bytes, at) != 0))
}

/// C's `parse_isoformat_time`: the time and, when there is one, its offset in seconds.
fn iso_time(bytes: &[u8]) -> Option<(i64, i64, i64, i64, Option<i64>)> {
    let end = bytes.len();
    let mut tz = 0;
    loop {
        if matches!(byte(bytes, tz), b'Z' | b'+' | b'-') {
            break;
        }
        tz += 1;
        if tz >= end {
            break;
        }
    }
    let ([hour, minute, second, micro], more) = iso_hh_mm_ss_ff(bytes, 0, tz)?;
    if tz >= end {
        if more {
            return None;
        }
        return Some((hour, minute, second, micro, None));
    }
    let indicator = byte(bytes, tz);
    let after = tz + 1;
    if indicator == b'Z' {
        if byte(bytes, after) != 0 {
            return None;
        }
        return Some((hour, minute, second, micro, Some(0)));
    }
    let sign = if indicator == b'-' { -1 } else { 1 };
    let ([hours, minutes, seconds, _], more) = iso_hh_mm_ss_ff(bytes, after, end)?;
    if more {
        return None;
    }
    Some((
        hour,
        minute,
        second,
        micro,
        Some(sign * (hours * 3600 + minutes * 60 + seconds)),
    ))
}

/// `datetime.fromtimestamp(ns // 10**9 + (ns % 10**9) * 1e-9, UTC)`, as the library dates a
/// stamp: float seconds, the microseconds rounded half to even, `None` outside the years 1–9999
/// (Python's `ValueError` and `OverflowError`).
#[must_use]
pub fn from_timestamp_utc(mtime_ns: i128) -> Option<DateTime<FixedOffset>> {
    const BILLION: i128 = 1_000_000_000;
    #[allow(
        clippy::cast_precision_loss,
        reason = "Python's int + float rounds the int to the nearest float, as `as` does"
    )]
    let seconds = mtime_ns.div_euclid(BILLION) as f64 + mtime_ns.rem_euclid(BILLION) as f64 * 1e-9;
    if !seconds.is_finite() {
        return None;
    }
    // `_PyTime_DoubleToDenominator`, rounding half to even.
    let mut whole = seconds.trunc();
    let mut micros = ((seconds - whole) * 1e6).round_ties_even();
    if micros >= 1e6 {
        micros -= 1e6;
        whole += 1.0;
    } else if micros < 0.0 {
        micros += 1e6;
        whole -= 1.0;
    }
    // Past ±2^62 seconds no calendar here goes anyway.
    if whole.abs() > 4.611_686_018_427_388e18 {
        return None;
    }
    #[allow(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "`whole` is integral and bounded above; `micros` is integral in 0..10^6"
    )]
    let (whole, micros) = (whole as i64, micros as u32);
    let moment = DateTime::from_timestamp(whole, micros * 1000)?;
    if !(1..=9999).contains(&moment.year()) {
        return None;
    }
    Some(moment.fixed_offset())
}
