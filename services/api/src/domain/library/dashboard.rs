//! The progress panel's figures, as `dashboard.py` computes them from the folder alone, never
//! stored. A session's day is the calendar day of its own `started` (in the offset it was
//! written with): the learner practised on the day their clock showed.

use std::collections::HashSet;

use chrono::{Datelike as _, Days, NaiveDate};

use crate::domain::notebook::session::SessionMeta;
use crate::domain::notebook::state::ExerciseItemRecord;
use vt_contracts::library::Verdict;

/// `streak`: consecutive days with a session, ending today or yesterday (still alive: practising
/// today keeps it), and whether today is one of them.
#[must_use]
pub fn streak<S: std::hash::BuildHasher>(
    days: &HashSet<NaiveDate, S>,
    today: NaiveDate,
) -> (i64, bool) {
    let practised_today = days.contains(&today);
    let mut day = if practised_today {
        Some(today)
    } else {
        today.pred_opt()
    };
    let mut count = 0;
    while let Some(current) = day
        && days.contains(&current)
    {
        count += 1;
        day = current.pred_opt();
    }
    (count, practised_today)
}

/// `week_figures`: sessions started since Monday (and not after `today`), and their practice
/// time in whole minutes. An `ended` that is missing, or not after `started`, adds no time.
#[must_use]
pub fn week_figures(metas: &[SessionMeta], today: NaiveDate) -> (i64, i64) {
    let back = Days::new(u64::from(today.weekday().num_days_from_monday()));
    // Python raised `OverflowError` before year 1; `today` is the clock's date.
    let monday = today.checked_sub_days(back).unwrap_or(NaiveDate::MIN);
    let mut sessions = 0;
    let mut seconds = 0_i64;
    for meta in metas {
        let day = meta.started.date_naive();
        if day < monday || day > today {
            continue;
        }
        sessions += 1;
        if let Some(ended) = meta.ended
            && ended > meta.started
        {
            seconds += whole_seconds(
                (ended - meta.started)
                    .num_microseconds()
                    .unwrap_or(i64::MAX),
            );
        }
    }
    (sessions, seconds.div_euclid(60))
}

/// `int(timedelta.total_seconds())` of a positive duration of `micros` microseconds: Python
/// divides by 10**6 into the nearest float, then truncates, so a `.999999` thousands of years
/// long rounds up to the next second.
fn whole_seconds(micros: i64) -> i64 {
    let (seconds, rest) = (micros / 1_000_000, micros % 1_000_000);
    if seconds == 0 || rest == 0 {
        return seconds;
    }
    // Half the float spacing at `seconds` is 2^(e - 53), e = floor(log2(seconds)); a timedelta
    // is under 2^47 seconds, so `seconds + 1` is a float, and a tie goes to it (an even
    // mantissa). The quotient reaches it when 1 - rest/10^6 is at most that half spacing.
    let exponent = i64::from(63 - seconds.leading_zeros());
    let Ok(shift) = u32::try_from(53 - exponent) else {
        return seconds;
    };
    let short = i128::from(1_000_000 - rest);
    if short
        .checked_shl(shift)
        .is_some_and(|scaled| scaled <= 1_000_000)
    {
        seconds + 1
    } else {
        seconds
    }
}

/// `exercise_stats`: judged, right and still to do, among the recorded items of files that still
/// exist.
#[must_use]
pub fn exercise_stats<S: std::hash::BuildHasher>(
    items: &[ExerciseItemRecord],
    existing: &HashSet<String, S>,
) -> (i64, i64, i64) {
    let (mut judged, mut right, mut to_do) = (0, 0, 0);
    for item in items {
        if !existing.contains(&item.path) {
            continue;
        }
        match item.verdict {
            None => to_do += 1,
            Some(verdict) => {
                judged += 1;
                right += i64::from(verdict == Verdict::Right);
            }
        }
    }
    (judged, right, to_do)
}
