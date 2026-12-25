//! Strict RFC 3339 timestamps, without a calendar dependency.
//!
//! The tool needs exactly two things from a timestamp: whether it is a valid
//! RFC 3339 instant, and which UTC calendar day it belongs to. A full calendar
//! library was 1 crate and 3 transitive ones for those two answers, and the
//! advisory database flags it as unmaintained (RUSTSEC-2026-0543).
//!
//! Swapping in another library would not have been neutral: the obvious
//! replacement parses the *Temporal* ISO 8601 dialect, which accepts
//! `20261201T000000Z`, `+0800`, `+08` and even an out-of-range `+24:00` offset
//! that RFC 3339 does not define. For a validator whose message says "not
//! RFC 3339", silently widening the accepted set is a correctness regression,
//! so the grammar is implemented here instead — `specs/rfcs/0005` records the
//! measurement that led to this decision.
//!
//! The parser is byte-oriented and allocation-free until the caller renders
//! the date. Calendar arithmetic uses Howard Hinnant's `days_from_civil` /
//! `civil_from_days` algorithms, exact over the proleptic Gregorian calendar,
//! so no year range beyond RFC 3339's four digits is reachable.

use std::fmt;

/// A calendar date in UTC.
///
/// Rendered as `YYYY-MM-DD`, which is the key used by `report`'s daily
/// breakdown and therefore part of the tool's output contract.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct UtcDate {
    pub year: u32,
    pub month: u32,
    pub day: u32,
}

impl fmt::Display for UtcDate {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:04}-{:02}-{:02}", self.year, self.month, self.day)
    }
}

/// Parse a full RFC 3339 timestamp and return its date in UTC.
///
/// The input is not trimmed here: callers trim first, so that padded fields are
/// handled the same way as every other field in a ledger (see `validate`).
///
/// Returns `None` for anything RFC 3339 does not define, including:
///
/// - a date or a time on its own;
/// - offsets without a colon (`+0800`, `+08`) or with seconds (`+08:00:30`);
/// - an offset hour of 24, which is out of range rather than "just unusual";
/// - a missing seconds field (`00:00Z`) and the basic format (`20261201T…`);
/// - calendar impossibilities such as `2026-02-30` or month 13.
///
/// Two tolerances are deliberate. A single space may replace `T` (RFC 3339
/// §5.6 note 6), because generic datetime formatters emit that form and the
/// day bucket is unaffected. A second value of `60` is accepted only for a
/// leap second — the instant must land on `23:59:59` UTC after the offset is
/// applied — and is bucketed with `:59`.
///
/// Fractional seconds are validated but not carried: RFC 3339 allows any
/// number of digits, and none of them can move the timestamp across a day
/// boundary on their own.
pub fn parse_utc(input: &str) -> Option<UtcDate> {
    let bytes = input.as_bytes();
    // The shortest legal form is `2026-12-01T00:00:00Z`, 20 bytes.
    if bytes.len() < 20 {
        return None;
    }

    let year = digits(bytes, 0, 4)?;
    if bytes[4] != b'-' {
        return None;
    }
    let month = digits(bytes, 5, 2)?;
    if bytes[7] != b'-' {
        return None;
    }
    let day = digits(bytes, 8, 2)?;
    // `full-date "T" full-time`; note 6 of RFC 3339 lets applications accept a
    // space in place of `T` for readability, and generic datetime formatters
    // emit exactly that. Lower case `t` is part of the ABNF.
    if !matches!(bytes[10], b'T' | b't' | b' ') {
        return None;
    }
    let hour = digits(bytes, 11, 2)?;
    if bytes[13] != b':' {
        return None;
    }
    let minute = digits(bytes, 14, 2)?;
    if bytes[16] != b':' {
        return None;
    }
    let second = digits(bytes, 17, 2)?;

    let mut at = 19;
    // `time-secfrac = "." 1*DIGIT`. The digits are counted before they are
    // skipped: advancing inside a `while` would let a mutant of the increment
    // spin forever instead of failing a test.
    if bytes.get(at) == Some(&b'.') {
        at += 1;
        let fraction_digits = bytes[at..]
            .iter()
            .take_while(|byte| byte.is_ascii_digit())
            .count();
        if fraction_digits == 0 {
            return None;
        }
        at += fraction_digits;
    }

    // `time-offset = "Z" / time-numoffset`; `time-numoffset` is
    // ("+" / "-") time-hour ":" time-minute, with both fields 00-23/00-59.
    let offset_seconds: i32 = match bytes.get(at)? {
        b'Z' | b'z' => {
            at += 1;
            0
        }
        sign @ (b'+' | b'-') => {
            let offset_hour = digits(bytes, at + 1, 2)?;
            if bytes.get(at + 3) != Some(&b':') {
                return None;
            }
            let offset_minute = digits(bytes, at + 4, 2)?;
            at += 6;
            if offset_hour > 23 || offset_minute > 59 {
                return None;
            }
            let magnitude = (offset_hour * 3_600 + offset_minute * 60) as i32;
            if *sign == b'-' {
                -magnitude
            } else {
                magnitude
            }
        }
        _ => return None,
    };
    if at != bytes.len() {
        return None;
    }

    if !(1..=12).contains(&month) || day == 0 || day > days_in_month(year, month) {
        return None;
    }
    if hour > 23 || minute > 59 || second > 60 {
        return None;
    }
    let days = days_from_civil(year as i64, month as i64, day as i64);
    let local_seconds =
        days * 86_400 + (hour as i64) * 3_600 + (minute as i64) * 60 + second.min(59) as i64;
    let utc_seconds = local_seconds - offset_seconds as i64;
    // `time-second` may be 60 only for a leap second, and a leap second is the
    // last second of a *UTC* day (RFC 3339 §5.7): `23:59:60Z`, or that instant
    // shifted into a zone offset. Testing the wall-clock minute instead lets
    // `12:59:60Z` through, which is not a leap second at all. `second.min(59)`
    // maps a leap second onto 23:59:59, i.e. 86399 seconds into the UTC day;
    // `rem_euclid` handles offsets that push the instant into an adjacent day.
    if second == 60 && utc_seconds.rem_euclid(86_400) != 86_399 {
        return None;
    }
    // `div_euclid`, not `/`: timestamps before 1970 are negative and truncating
    // division would round them toward zero, i.e. into the next day.
    let utc_days = utc_seconds.div_euclid(86_400);
    let (year, month, day) = civil_from_days(utc_days);
    // The offset is applied before the day is named, so a timestamp at the very
    // edge of the four-digit range can land outside it: year 0000 on the first
    // of January at 00:00 with a +23:59 offset is the last instant of year -1,
    // and year 9999 on the last of December with a negative offset is the first
    // instant of year 10000. `UtcDate` is a four-digit date and the day key has
    // to remain one, so those are out of range rather than wrapped into a `u32`.
    if !(0..=9999).contains(&year) {
        return None;
    }
    Some(UtcDate {
        year: year as u32,
        month,
        day,
    })
}

/// Read exactly `len` ASCII digits starting at `at`.
fn digits(bytes: &[u8], at: usize, len: usize) -> Option<u32> {
    let slice = bytes.get(at..at + len)?;
    let mut value = 0u32;
    for byte in slice {
        if !byte.is_ascii_digit() {
            return None;
        }
        value = value * 10 + u32::from(byte - b'0');
    }
    Some(value)
}

fn is_leap_year(year: u32) -> bool {
    year.is_multiple_of(4) && (!year.is_multiple_of(100) || year.is_multiple_of(400))
}

fn days_in_month(year: u32, month: u32) -> u32 {
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 if is_leap_year(year) => 29,
        2 => 28,
        _ => 0,
    }
}

/// Days since 1970-01-01 for a proleptic Gregorian date.
fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    // Shift the year so March is the first month: that puts the leap day at
    // the end of the year, which is what makes the era arithmetic below exact.
    let year = if month <= 2 { year - 1 } else { year };
    let era = if year >= 0 { year } else { year - 399 } / 400;
    let year_of_era = year - era * 400; // [0, 399]
    let day_of_year = (153 * (if month > 2 { month - 3 } else { month + 9 }) + 2) / 5 + day - 1;
    let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
    era * 146_097 + day_of_era - 719_468
}

/// Inverse of [`days_from_civil`]. The year is returned signed so that a day
/// index before year 0000 is visible to the caller instead of wrapping.
fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let days = days + 719_468;
    let era = if days >= 0 { days } else { days - 146_096 } / 146_097;
    let day_of_era = days - era * 146_097; // [0, 146096]
    let year_of_era =
        (day_of_era - day_of_era / 1_460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let year = year_of_era + era * 400;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let month_index = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * month_index + 2) / 5 + 1;
    let month = if month_index < 10 {
        month_index + 3
    } else {
        month_index - 9
    };
    let year = if month <= 2 { year + 1 } else { year };
    (year, month as u32, day as u32)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// One row per grammar production: what RFC 3339 accepts, and the UTC day
    /// the ledger must be bucketed into.
    const ACCEPTED: &[(&str, &str)] = &[
        ("2026-12-01T00:00:00Z", "2026-12-01"),
        ("2026-12-01t00:00:00z", "2026-12-01"),
        ("2026-11-17T10:00:00Z", "2026-11-17"),
        ("2026-12-01T00:00:00+00:00", "2026-12-01"),
        ("2026-12-01T00:00:00-00:00", "2026-12-01"),
        ("2026-12-01T00:00:00+08:00", "2026-11-30"),
        ("2026-12-01T00:00:00-05:00", "2026-12-01"),
        ("2026-12-01T00:00:00-05:30", "2026-12-01"),
        ("2026-12-01T00:00:00+23:59", "2026-11-30"),
        ("2026-12-01T00:00:00.1Z", "2026-12-01"),
        ("2026-12-01T00:00:00.123456789Z", "2026-12-01"),
        // A fraction followed by a numeric offset: the colon that precedes the
        // offset is not the one that separates minutes from seconds.
        ("2026-12-01T00:00:00.5+08:00", "2026-11-30"),
        // RFC 3339 puts no upper bound on secfrac digits.
        ("2026-12-01T00:00:00.1234567891Z", "2026-12-01"),
        // The RFC 3339 note 6 tolerance: a space instead of `T`.
        ("2026-12-01 00:00:00Z", "2026-12-01"),
        ("2026-11-17 10:00:00+08:00", "2026-11-17"),
        ("2026-12-01T23:59:59Z", "2026-12-01"),
        // Leap second, bucketed with the second it extends.
        ("2026-12-01T23:59:60Z", "2026-12-01"),
        ("2026-12-01T23:59:60.5Z", "2026-12-01"),
        ("2016-12-31T18:59:60-05:00", "2016-12-31"),
        ("0000-01-01T00:00:00Z", "0000-01-01"),
        ("9999-12-31T23:59:59Z", "9999-12-31"),
        ("2000-02-29T12:00:00Z", "2000-02-29"),
        ("2024-02-29T00:00:00Z", "2024-02-29"),
        // A UTC day boundary reached from the next local day, and the reverse.
        ("2026-12-01T00:30:00+01:00", "2026-11-30"),
        ("2026-11-30T23:30:00-01:00", "2026-12-01"),
    ];

    /// Strings that are *not* RFC 3339. Several are accepted by common
    /// ISO 8601 parsers, which is exactly why they are pinned here.
    const REJECTED: &[&str] = &[
        "",
        "yesterday",
        "2026-12-01",
        "2026-12-01T00:00:00",
        "2026-12-01T00:00Z",
        "2026-12-01T00:00:00 Z",
        "2026-12-01  00:00:00Z",
        "2026-12-01 T00:00:00Z",
        "20261201T000000Z",
        "2026-12-01T00:00:00+0800",
        "2026-12-01T00:00:00+08",
        "2026-12-01T00:00:00+08:00:30",
        "2026-12-01T00:00:00+8:00",
        "2026-12-01T00:00:00+05:3",
        "2026-12-01T00:00:00+24:00",
        "2026-12-01T00:00:00+00:60",
        "2026-12-01T00:00:00.Z",
        "2026-12-01T00:00:00,5Z",
        "2026-12-01T00:00:00ZZ",
        "2026-12-01T24:00:00Z",
        "2026-12-01T00:60:00Z",
        "2026-12-01T00:00:61Z",
        "2026-12-01T00:00:60Z",
        // A leap second is the last second of a UTC day, so the local time
        // must land on 23:59 UTC after the offset is applied — not merely on
        // :59 in the wall clock the export happened to use.
        "2026-11-17T12:59:60Z",
        "2026-12-01T00:59:60Z",
        "2026-12-01T18:59:60+05:00",
        "2026-12-01T00:00:00Z ",
        "+2026-12-01T00:00:00Z",
        "2026-1-01T00:00:00Z",
        "2026-12-1T00:00:00Z",
        "2026-12-01T0:00:00Z",
        "2026-13-01T00:00:00Z",
        "2026-00-01T00:00:00Z",
        "2026-12-00T00:00:00Z",
        "2026-12-32T00:00:00Z",
        "2026-02-30T00:00:00Z",
        "2026-02-29T00:00:00Z",
        "1900-02-29T00:00:00Z",
        "2026-04-31T00:00:00Z",
        "２０２６-12-01T00:00:00Z",
        // Valid RFC 3339, but the offset moves the UTC day outside the
        // four-digit range the day key uses: year -1 and year 10000.
        "0000-01-01T00:00:00+23:59",
        "9999-12-31T23:59:59-23:59",
    ];

    fn parse(input: &str) -> Option<String> {
        parse_utc(input).map(|date| date.to_string())
    }

    #[test]
    fn accepted_forms_map_to_their_utc_day() {
        for (input, expected) in ACCEPTED {
            assert_eq!(
                parse(input).as_deref(),
                Some(*expected),
                "{input:?} must parse to {expected}"
            );
        }
    }

    #[test]
    fn every_rejected_form_is_rejected() {
        for input in REJECTED {
            assert_eq!(parse(input), None, "{input:?} is not RFC 3339");
        }
    }

    #[test]
    fn the_epoch_is_the_origin_of_the_civil_arithmetic() {
        assert_eq!(days_from_civil(1970, 1, 1), 0);
        assert_eq!(civil_from_days(0), (1970, 1, 1));
        // Truncating division would have produced 1970-01-01 here.
        assert_eq!(parse("1969-12-31T23:59:59Z").as_deref(), Some("1969-12-31"));
        assert_eq!(parse("1970-01-01T00:00:00Z").as_deref(), Some("1970-01-01"));
    }

    #[test]
    fn civil_days_round_trip_over_a_four_hundred_year_cycle() {
        // 146097 days is exactly one Gregorian cycle, so this covers every
        // leap-year rule including the century exceptions.
        let start = days_from_civil(2000, 3, 1);
        for offset in 0..146_097 {
            let days = start + offset;
            let (year, month, day) = civil_from_days(days);
            assert_eq!(
                days_from_civil(year, month as i64, day as i64),
                days,
                "{year}-{month:02}-{day:02} did not round-trip"
            );
            assert!(
                (1..=12).contains(&month) && (1..=days_in_month(year as u32, month)).contains(&day),
                "{year}-{month:02}-{day:02} is not a real date"
            );
        }
    }

    #[test]
    fn civil_days_are_strictly_increasing() {
        let mut previous = civil_from_days(0);
        for days in 1..100_000 {
            let current = civil_from_days(days);
            assert!(
                current > previous,
                "{current:?} did not advance from {previous:?}"
            );
            previous = current;
        }
    }

    #[test]
    fn the_day_before_the_epoch_round_trips_through_the_parser() {
        // Negative day indices are where floor/truncating division differs.
        for days in [-1, -365, -1000, -719_468] {
            let (year, month, day) = civil_from_days(days);
            let input = format!("{year:04}-{month:02}-{day:02}T12:00:00Z");
            assert_eq!(
                parse(&input),
                Some(format!("{year:04}-{month:02}-{day:02}")),
                "{input} must round-trip"
            );
        }
    }

    #[test]
    fn a_fractional_second_never_changes_the_day() {
        for fraction in ["0", "5", "123", "123456789"] {
            let input = format!("2026-12-01T23:59:59.{fraction}Z");
            assert_eq!(parse(&input).as_deref(), Some("2026-12-01"));
        }
    }

    #[test]
    fn the_day_key_never_leaves_four_digits() {
        // The same two calendar days, on both sides of the range: what decides
        // is where the offset lands, not where the record was written. Without
        // the range check these would render as `4294967295-12-31` and
        // `10000-01-01`.
        assert_eq!(parse("0000-01-01T00:00:00Z").as_deref(), Some("0000-01-01"));
        assert_eq!(parse("0000-01-01T00:00:00+23:59"), None);
        assert_eq!(parse("9999-12-31T23:59:59Z").as_deref(), Some("9999-12-31"));
        assert_eq!(parse("9999-12-31T23:59:59-00:01"), None);
    }
}
