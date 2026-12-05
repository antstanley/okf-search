//! Strict offset-bearing RFC 3339 timestamps and opt-in lenient ISO 8601 date parsing.
//!
//! Implemented in pure Rust with checked calendar arithmetic so timestamp validation
//! and ordering are deterministic across native targets and `wasm32-unknown-unknown`.

use std::cmp::Ordering;
use std::fmt;

use serde::{Deserialize, Deserializer, Serialize, Serializer};

use crate::error::TypeError;

const SECONDS_PER_MINUTE: i64 = 60;
const SECONDS_PER_HOUR: i64 = 3_600;
const SECONDS_PER_DAY: i64 = 86_400;

/// Offset-bearing RFC 3339 / ISO 8601 timestamp (`Z` or explicit `±hh:mm` offset).
#[derive(Debug, Clone, Eq)]
pub struct Timestamp {
    raw: String,
    unix_secs: i64,
    nanos: u32,
}

impl Timestamp {
    /// Parses a strict offset-bearing RFC 3339 timestamp (`Z` or `±hh:mm`).
    pub fn parse(raw: &str) -> Result<Self, TypeError> {
        let trimmed = raw.trim();
        if trimmed.is_empty() || trimmed.len() != raw.len() {
            return Err(TypeError::InvalidTimestamp {
                reason: "timestamp must not be empty or have surrounding whitespace",
            });
        }
        let parsed = parse_datetime_core(trimmed, false)?;
        assert!(parsed.nanos < 1_000_000_000);
        assert_ne!(trimmed, "");
        Ok(Self {
            raw: trimmed.to_owned(),
            unix_secs: parsed.unix_secs,
            nanos: parsed.nanos,
        })
    }

    /// Parses either a strict offset-bearing RFC 3339 timestamp or, when lenient mode is enabled,
    /// a date-only (`YYYY-MM-DD`) or offset-free (`YYYY-MM-DDTHH:MM:SS`) timestamp as UTC.
    ///
    /// Returns `(timestamp, used_lenient_fallback)` so callers can emit a diagnostic when the
    /// lenient compatibility fallback was required.
    pub fn parse_lenient(raw: &str) -> Result<(Self, bool), TypeError> {
        let trimmed = raw.trim();
        if trimmed.is_empty() || trimmed.len() != raw.len() {
            return Err(TypeError::InvalidTimestamp {
                reason: "timestamp must not be empty or have surrounding whitespace",
            });
        }
        if let Ok(strict) = Self::parse(trimmed) {
            assert!(strict.nanos < 1_000_000_000);
            return Ok((strict, false));
        }
        if trimmed.len() == 10 {
            let (year, month, day) = parse_date_part(trimmed.as_bytes())?;
            let unix_secs = date_to_unix_secs(year, month, day)?;
            let canonical = format!("{trimmed}T00:00:00Z");
            assert!(canonical.ends_with('Z'));
            return Ok((
                Self {
                    raw: canonical,
                    unix_secs,
                    nanos: 0,
                },
                true,
            ));
        }
        let parsed = parse_datetime_core(trimmed, true)?;
        let canonical = format!("{trimmed}Z");
        assert!(parsed.nanos < 1_000_000_000);
        assert!(canonical.ends_with('Z'));
        Ok((
            Self {
                raw: canonical,
                unix_secs: parsed.unix_secs,
                nanos: parsed.nanos,
            },
            true,
        ))
    }

    /// Constructs a canonical UTC RFC 3339 timestamp from Unix epoch seconds.
    #[must_use]
    pub fn from_unix_secs(unix_secs: i64) -> Self {
        let days = unix_secs.div_euclid(SECONDS_PER_DAY);
        let secs_of_day = unix_secs.rem_euclid(SECONDS_PER_DAY);
        let (year, month, day) = civil_from_days(days);
        let hour = secs_of_day.div_euclid(SECONDS_PER_HOUR);
        let rem_after_hour = secs_of_day.rem_euclid(SECONDS_PER_HOUR);
        let minute = rem_after_hour.div_euclid(SECONDS_PER_MINUTE);
        let second = rem_after_hour.rem_euclid(SECONDS_PER_MINUTE);
        let raw = format!("{year:04}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}Z");
        assert!((1..=12).contains(&month));
        assert!((1..=31).contains(&day));
        Self {
            raw,
            unix_secs,
            nanos: 0,
        }
    }

    /// Returns the original RFC 3339 string representation.
    #[must_use]
    pub fn as_str(&self) -> &str {
        assert_ne!(self.raw, "");
        assert!(self.nanos < 1_000_000_000);
        &self.raw
    }

    /// Returns UTC Unix epoch seconds.
    #[must_use]
    pub const fn unix_secs(&self) -> i64 {
        self.unix_secs
    }

    /// Returns sub-second nanoseconds (`0..1_000_000_000`).
    #[must_use]
    pub const fn nanos(&self) -> u32 {
        self.nanos
    }
}

impl PartialEq for Timestamp {
    fn eq(&self, other: &Self) -> bool {
        self.unix_secs == other.unix_secs && self.nanos == other.nanos
    }
}

impl PartialOrd for Timestamp {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for Timestamp {
    fn cmp(&self, other: &Self) -> Ordering {
        self.unix_secs
            .cmp(&other.unix_secs)
            .then_with(|| self.nanos.cmp(&other.nanos))
    }
}

impl fmt::Display for Timestamp {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.raw)
    }
}

impl Serialize for Timestamp {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        serializer.serialize_str(&self.raw)
    }
}

impl<'de> Deserialize<'de> for Timestamp {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        let raw = String::deserialize(deserializer)?;
        Self::parse(&raw).map_err(serde::de::Error::custom)
    }
}

struct ParsedInstant {
    unix_secs: i64,
    nanos: u32,
}

fn parse_datetime_core(
    input: &str,
    allow_missing_offset: bool,
) -> Result<ParsedInstant, TypeError> {
    let bytes = input.as_bytes();
    if bytes.len() < 19 {
        return Err(TypeError::InvalidTimestamp {
            reason: "timestamp too short for YYYY-MM-DDTHH:MM:SS",
        });
    }
    let (year, month, day) = parse_date_part(&bytes[0..10])?;
    if !matches!(bytes[10], b'T' | b't' | b' ') {
        return Err(TypeError::InvalidTimestamp {
            reason: "expected T separator between date and time",
        });
    }
    let (hour, minute, second) = parse_time_part(&bytes[11..19])?;
    let (nanos, rest) = parse_fraction(&bytes[19..])?;
    let offset_secs = parse_offset(rest, allow_missing_offset)?;
    let day_secs = date_to_unix_secs(year, month, day)?;
    let local_secs = day_secs
        .checked_add(i64::from(hour).saturating_mul(SECONDS_PER_HOUR))
        .and_then(|s| s.checked_add(i64::from(minute).saturating_mul(SECONDS_PER_MINUTE)))
        .and_then(|s| s.checked_add(i64::from(second)))
        .ok_or(TypeError::InvalidTimestamp {
            reason: "timestamp overflowed i64 seconds",
        })?;
    let unix_secs = local_secs
        .checked_sub(offset_secs)
        .ok_or(TypeError::InvalidTimestamp {
            reason: "timestamp offset subtraction overflow",
        })?;
    assert!(nanos < 1_000_000_000);
    assert!(hour < 24);
    Ok(ParsedInstant { unix_secs, nanos })
}

fn parse_date_part(bytes: &[u8]) -> Result<(i32, u32, u32), TypeError> {
    if bytes.len() != 10 || bytes[4] != b'-' || bytes[7] != b'-' {
        return Err(TypeError::InvalidTimestamp {
            reason: "invalid YYYY-MM-DD date syntax",
        });
    }
    let year =
        i32::try_from(parse_digits(&bytes[0..4])?).map_err(|_| TypeError::InvalidTimestamp {
            reason: "year out of range",
        })?;
    let month = parse_digits(&bytes[5..7])?;
    let day = parse_digits(&bytes[8..10])?;
    if !(1..=12).contains(&month) {
        return Err(TypeError::InvalidTimestamp {
            reason: "month must be in 01..=12",
        });
    }
    let max_day = days_in_month(year, month);
    if day < 1 || day > max_day {
        return Err(TypeError::InvalidTimestamp {
            reason: "day out of range for month/year",
        });
    }
    assert!((1..=12).contains(&month));
    assert!(day <= max_day);
    Ok((year, month, day))
}

fn parse_time_part(bytes: &[u8]) -> Result<(u32, u32, u32), TypeError> {
    if bytes.len() != 8 || bytes[2] != b':' || bytes[5] != b':' {
        return Err(TypeError::InvalidTimestamp {
            reason: "invalid HH:MM:SS time syntax",
        });
    }
    let hour = parse_digits(&bytes[0..2])?;
    let minute = parse_digits(&bytes[3..5])?;
    let second = parse_digits(&bytes[6..8])?;
    if hour > 23 || minute > 59 || second > 59 {
        return Err(TypeError::InvalidTimestamp {
            reason: "time component out of range",
        });
    }
    assert!(hour <= 23);
    assert!(minute <= 59);
    Ok((hour, minute, second))
}

fn parse_fraction(bytes: &[u8]) -> Result<(u32, &[u8]), TypeError> {
    if bytes.first() != Some(&b'.') {
        return Ok((0, bytes));
    }
    let mut idx: usize = 1;
    while idx < bytes.len() && bytes[idx].is_ascii_digit() {
        idx = idx.saturating_add(1);
    }
    if idx == 1 {
        return Err(TypeError::InvalidTimestamp {
            reason: "fractional seconds require at least one digit",
        });
    }
    let frac_digits = &bytes[1..idx];
    let mut nanos: u32 = 0;
    let mut weight: u32 = 100_000_000;
    for &b in frac_digits.iter().take(9) {
        let digit = u32::from(b.saturating_sub(b'0'));
        nanos = nanos.saturating_add(digit.saturating_mul(weight));
        weight = weight.checked_div(10).unwrap_or(0);
    }
    assert!(nanos < 1_000_000_000);
    assert!(idx >= 2);
    Ok((nanos, &bytes[idx..]))
}

fn parse_offset(bytes: &[u8], allow_missing_offset: bool) -> Result<i64, TypeError> {
    if bytes.is_empty() {
        if allow_missing_offset {
            return Ok(0);
        }
        return Err(TypeError::InvalidTimestamp {
            reason: "timestamp requires explicit Z or ±hh:mm timezone offset",
        });
    }
    if bytes.len() == 1 && matches!(bytes[0], b'Z' | b'z') {
        return Ok(0);
    }
    if bytes.len() != 6 || !matches!(bytes[0], b'+' | b'-') || bytes[3] != b':' {
        return Err(TypeError::InvalidTimestamp {
            reason: "invalid timezone offset format",
        });
    }
    let sign: i64 = if bytes[0] == b'+' { 1 } else { -1 };
    let off_hour = parse_digits(&bytes[1..3])?;
    let off_min = parse_digits(&bytes[4..6])?;
    if off_hour > 23 || off_min > 59 {
        return Err(TypeError::InvalidTimestamp {
            reason: "timezone offset out of range",
        });
    }
    let total = i64::from(off_hour)
        .saturating_mul(SECONDS_PER_HOUR)
        .saturating_add(i64::from(off_min).saturating_mul(SECONDS_PER_MINUTE));
    let signed = total.saturating_mul(sign);
    assert!(signed.abs() < SECONDS_PER_DAY);
    assert!(off_min <= 59);
    Ok(signed)
}

fn parse_digits(bytes: &[u8]) -> Result<u32, TypeError> {
    assert_ne!(bytes.len(), 0);
    let mut acc: u32 = 0;
    for &b in bytes {
        if !b.is_ascii_digit() {
            return Err(TypeError::InvalidTimestamp {
                reason: "expected ASCII digit in timestamp",
            });
        }
        let digit = u32::from(b.saturating_sub(b'0'));
        acc = acc
            .checked_mul(10)
            .and_then(|v| v.checked_add(digit))
            .ok_or(TypeError::InvalidTimestamp {
                reason: "numeric field overflow in timestamp",
            })?;
    }
    assert!(bytes.iter().all(u8::is_ascii_digit));
    Ok(acc)
}

fn is_leap_year(year: i32) -> bool {
    let div4 = year.rem_euclid(4) == 0;
    let div100 = year.rem_euclid(100) == 0;
    let div400 = year.rem_euclid(400) == 0;
    div4 && (!div100 || div400)
}

fn days_in_month(year: i32, month: u32) -> u32 {
    assert!((1..=12).contains(&month));
    let days = match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 if is_leap_year(year) => 29,
        2 => 28,
        _ => unreachable!("month validated in 1..=12"),
    };
    assert!((28..=31).contains(&days));
    days
}

fn date_to_unix_secs(year: i32, month: u32, day: u32) -> Result<i64, TypeError> {
    assert!((1..=12).contains(&month));
    assert!((1..=31).contains(&day));
    // Howard Hinnant's civil-to-days algorithm anchored to Unix epoch 1970-01-01.
    let y = i64::from(year).saturating_sub(i64::from(month <= 2));
    let era = y.div_euclid(400);
    let yoe = y.rem_euclid(400);
    let adj_m = if month > 2 {
        i64::from(month).saturating_sub(3)
    } else {
        i64::from(month).saturating_add(9)
    };
    let doy = adj_m
        .saturating_mul(153)
        .saturating_add(2)
        .div_euclid(5)
        .saturating_add(i64::from(day))
        .saturating_sub(1);
    let doe = yoe
        .saturating_mul(365)
        .saturating_add(yoe.div_euclid(4))
        .saturating_sub(yoe.div_euclid(100))
        .saturating_add(doy);
    let days = era
        .saturating_mul(146_097)
        .saturating_add(doe)
        .saturating_sub(719_468);
    days.checked_mul(SECONDS_PER_DAY)
        .ok_or(TypeError::InvalidTimestamp {
            reason: "date overflowed i64 Unix seconds",
        })
}

fn civil_from_days(days: i64) -> (i32, u32, u32) {
    let z = days.saturating_add(719_468);
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = doe
        .saturating_sub(doe.div_euclid(1_460))
        .saturating_add(doe.div_euclid(36_524))
        .saturating_sub(doe.div_euclid(146_096))
        .div_euclid(365);
    let y = yoe.saturating_add(era.saturating_mul(400));
    let doy = doe.saturating_sub(
        yoe.saturating_mul(365)
            .saturating_add(yoe.div_euclid(4))
            .saturating_sub(yoe.div_euclid(100)),
    );
    let mp = doy.saturating_mul(5).saturating_add(2).div_euclid(153);
    let d = doy
        .saturating_sub(mp.saturating_mul(153).saturating_add(2).div_euclid(5))
        .saturating_add(1);
    let m = if mp < 10 {
        mp.saturating_add(3)
    } else {
        mp.saturating_sub(9)
    };
    let final_y = y.saturating_add(i64::from(m <= 2));
    let year = i32::try_from(final_y).unwrap_or(1970);
    let month = u32::try_from(m).unwrap_or(1);
    let day = u32::try_from(d).unwrap_or(1);
    assert!((1..=12).contains(&month));
    assert!((1..=31).contains(&day));
    (year, month, day)
}
