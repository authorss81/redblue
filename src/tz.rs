//! Embedded IANA timezone rules.
//!
//! The language ships its own copy of the rules it needs instead of reading a
//! host `zoneinfo` database: a Redblue program has to answer the same in the
//! WebAssembly playground, on Windows, and on a Linux container with no
//! tzdata installed. Each zone carries its standard offset and the daylight
//! rule that governs it, and the transitions for a year are computed from
//! that rule rather than stored as a table of dates that would expire.
//!
//! The names are the IANA identifiers (`America/New_York`,
//! `Europe/Berlin`, `Asia/Tokyo`, `UTC`, ...). A lookup that does not know a
//! name reports that in its caller; nothing here guesses a nearby zone.

use std::fmt;

use chrono::{Datelike, NaiveDate, NaiveDateTime, TimeDelta, Timelike};

/// A timezone lookup failure.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TzError {
    /// No zone with this IANA name is embedded.
    UnknownZone(String),
    /// The local wall time does not exist because the clocks sprang forward.
    NonexistentLocalTime { zone: String, local: NaiveDateTime },
    /// The local wall time happened twice because the clocks fell back.
    AmbiguousLocalTime { zone: String, local: NaiveDateTime },
    /// The instant or wall time is outside the range the calendar can name.
    OutOfRange,
}

impl fmt::Display for TzError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            TzError::UnknownZone(zone) => write!(formatter, "unknown timezone '{zone}'"),
            TzError::NonexistentLocalTime { zone, local } => write!(
                formatter,
                "the local time {} does not exist in timezone '{zone}' because the clocks \
                 sprang forward",
                local.format("%Y-%m-%d %H:%M:%S%.f")
            ),
            TzError::AmbiguousLocalTime { zone, local } => write!(
                formatter,
                "the local time {} occurs twice in timezone '{zone}' because the clocks fell back",
                local.format("%Y-%m-%d %H:%M:%S%.f")
            ),
            TzError::OutOfRange => write!(formatter, "the date is outside the calendar's range"),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Rule {
    None,
    /// United States / Canada: 2nd Sunday March to 1st Sunday November from
    /// 2007; earlier years use the first Sunday April / last Sunday October
    /// shape.
    Us,
    /// European Union: last Sunday March to last Sunday October at 01:00 UTC.
    Eu,
    /// Australian south-east states: first Sunday October to first Sunday
    /// April.
    Australia,
    /// New Zealand: last Sunday September to first Sunday April, shifting at
    /// 02:00/03:00 local time.
    NewZealand,
    /// Chatham Islands: the New Zealand dates, shifting at 02:45/03:45 local
    /// time because its standard offset is UTC+12:45.
    Chatham,
    /// Chile: first Sunday September to first Sunday April.
    Chile,
    /// Egypt: last Friday April to last Thursday October (24:00).
    Egypt,
}

#[derive(Clone, Copy)]
struct Zone {
    name: &'static str,
    /// Standard-time offset east of UTC, in seconds.
    standard: i32,
    rule: Rule,
}

/// The embedded IANA zones, in alphabetical order.
///
/// Common aliases (`GMT`, `Etc/UTC`, `Asia/Calcutta`, `Europe/Kiev`) are
/// included so programs written against either spelling keep working. The
/// list is sorted so `time.zones()` is deterministic.
const ZONES: &[Zone] = &[
    Zone {
        name: "Africa/Accra",
        standard: 0,
        rule: Rule::None,
    },
    Zone {
        name: "Africa/Cairo",
        standard: 7200,
        rule: Rule::Egypt,
    },
    Zone {
        name: "Africa/Casablanca",
        // Documented simplification: fixed UTC+1. Morocco suspends UTC+1 to
        // UTC+0 during Ramadan (for example 2024-03-10 to 2024-04-14); see
        // SPEC.md and the test pinning this simplification in this module.
        standard: 3600,
        rule: Rule::None,
    },
    Zone {
        name: "Africa/Johannesburg",
        standard: 7200,
        rule: Rule::None,
    },
    Zone {
        name: "Africa/Lagos",
        standard: 3600,
        rule: Rule::None,
    },
    Zone {
        name: "Africa/Nairobi",
        standard: 10800,
        rule: Rule::None,
    },
    Zone {
        name: "Africa/Tunis",
        standard: 3600,
        rule: Rule::None,
    },
    Zone {
        name: "America/Anchorage",
        standard: -32400,
        rule: Rule::Us,
    },
    Zone {
        name: "America/Argentina/Buenos_Aires",
        standard: -10800,
        rule: Rule::None,
    },
    Zone {
        name: "America/Barbados",
        standard: -14400,
        rule: Rule::None,
    },
    Zone {
        name: "America/Bogota",
        standard: -18000,
        rule: Rule::None,
    },
    Zone {
        name: "America/Caracas",
        standard: -14400,
        rule: Rule::None,
    },
    Zone {
        name: "America/Chicago",
        standard: -21600,
        rule: Rule::Us,
    },
    Zone {
        name: "America/Costa_Rica",
        standard: -21600,
        rule: Rule::None,
    },
    Zone {
        name: "America/Denver",
        standard: -25200,
        rule: Rule::Us,
    },
    Zone {
        name: "America/Edmonton",
        standard: -25200,
        rule: Rule::Us,
    },
    Zone {
        name: "America/Guatemala",
        standard: -21600,
        rule: Rule::None,
    },
    Zone {
        name: "America/Halifax",
        standard: -14400,
        rule: Rule::Us,
    },
    Zone {
        name: "America/Honolulu",
        standard: -36000,
        rule: Rule::None,
    },
    Zone {
        name: "America/Jamaica",
        standard: -18000,
        rule: Rule::None,
    },
    Zone {
        name: "America/Lima",
        standard: -18000,
        rule: Rule::None,
    },
    Zone {
        name: "America/Los_Angeles",
        standard: -28800,
        rule: Rule::Us,
    },
    Zone {
        name: "America/Mexico_City",
        standard: -21600,
        rule: Rule::None,
    },
    Zone {
        name: "America/Nassau",
        standard: -18000,
        rule: Rule::Us,
    },
    Zone {
        name: "America/New_York",
        standard: -18000,
        rule: Rule::Us,
    },
    Zone {
        name: "America/Panama",
        standard: -18000,
        rule: Rule::None,
    },
    Zone {
        name: "America/Phoenix",
        standard: -25200,
        rule: Rule::None,
    },
    Zone {
        name: "America/Puerto_Rico",
        standard: -14400,
        rule: Rule::None,
    },
    Zone {
        name: "America/Santiago",
        standard: -14400,
        rule: Rule::Chile,
    },
    Zone {
        name: "America/Sao_Paulo",
        standard: -10800,
        rule: Rule::None,
    },
    Zone {
        name: "America/St_Johns",
        standard: -12600,
        rule: Rule::Us,
    },
    Zone {
        name: "America/Toronto",
        standard: -18000,
        rule: Rule::Us,
    },
    Zone {
        name: "America/Vancouver",
        standard: -28800,
        rule: Rule::Us,
    },
    Zone {
        name: "America/Winnipeg",
        standard: -21600,
        rule: Rule::Us,
    },
    Zone {
        name: "Asia/Almaty",
        standard: 18000,
        rule: Rule::None,
    },
    Zone {
        name: "Asia/Baghdad",
        standard: 10800,
        rule: Rule::None,
    },
    Zone {
        name: "Asia/Baku",
        standard: 14400,
        rule: Rule::None,
    },
    Zone {
        name: "Asia/Bangkok",
        standard: 25200,
        rule: Rule::None,
    },
    Zone {
        name: "Asia/Calcutta",
        standard: 19800,
        rule: Rule::None,
    },
    Zone {
        name: "Asia/Colombo",
        standard: 19800,
        rule: Rule::None,
    },
    Zone {
        name: "Asia/Dhaka",
        standard: 21600,
        rule: Rule::None,
    },
    Zone {
        name: "Asia/Dubai",
        standard: 14400,
        rule: Rule::None,
    },
    Zone {
        name: "Asia/Ho_Chi_Minh",
        standard: 25200,
        rule: Rule::None,
    },
    Zone {
        name: "Asia/Hong_Kong",
        standard: 28800,
        rule: Rule::None,
    },
    Zone {
        name: "Asia/Jakarta",
        standard: 25200,
        rule: Rule::None,
    },
    Zone {
        name: "Asia/Kabul",
        standard: 16200,
        rule: Rule::None,
    },
    Zone {
        name: "Asia/Karachi",
        standard: 18000,
        rule: Rule::None,
    },
    Zone {
        name: "Asia/Kathmandu",
        standard: 20700,
        rule: Rule::None,
    },
    Zone {
        name: "Asia/Kolkata",
        standard: 19800,
        rule: Rule::None,
    },
    Zone {
        name: "Asia/Kuala_Lumpur",
        standard: 28800,
        rule: Rule::None,
    },
    Zone {
        name: "Asia/Kuwait",
        standard: 10800,
        rule: Rule::None,
    },
    Zone {
        name: "Asia/Manila",
        standard: 28800,
        rule: Rule::None,
    },
    Zone {
        name: "Asia/Muscat",
        standard: 14400,
        rule: Rule::None,
    },
    Zone {
        name: "Asia/Riyadh",
        standard: 10800,
        rule: Rule::None,
    },
    Zone {
        name: "Asia/Seoul",
        standard: 32400,
        rule: Rule::None,
    },
    Zone {
        name: "Asia/Shanghai",
        standard: 28800,
        rule: Rule::None,
    },
    Zone {
        name: "Asia/Singapore",
        standard: 28800,
        rule: Rule::None,
    },
    Zone {
        name: "Asia/Taipei",
        standard: 28800,
        rule: Rule::None,
    },
    Zone {
        name: "Asia/Tbilisi",
        standard: 14400,
        rule: Rule::None,
    },
    Zone {
        name: "Asia/Tehran",
        standard: 12600,
        rule: Rule::None,
    },
    Zone {
        name: "Asia/Tokyo",
        standard: 32400,
        rule: Rule::None,
    },
    Zone {
        name: "Asia/Yangon",
        standard: 23400,
        rule: Rule::None,
    },
    Zone {
        name: "Asia/Yerevan",
        standard: 14400,
        rule: Rule::None,
    },
    Zone {
        name: "Atlantic/Azores",
        standard: -3600,
        rule: Rule::Eu,
    },
    Zone {
        name: "Atlantic/Reykjavik",
        standard: 0,
        rule: Rule::None,
    },
    Zone {
        name: "Australia/Adelaide",
        standard: 34200,
        rule: Rule::Australia,
    },
    Zone {
        name: "Australia/Brisbane",
        standard: 36000,
        rule: Rule::None,
    },
    Zone {
        name: "Australia/Darwin",
        standard: 34200,
        rule: Rule::None,
    },
    Zone {
        name: "Australia/Eucla",
        standard: 31500,
        rule: Rule::None,
    },
    Zone {
        name: "Australia/Hobart",
        standard: 36000,
        rule: Rule::Australia,
    },
    Zone {
        name: "Australia/Melbourne",
        standard: 36000,
        rule: Rule::Australia,
    },
    Zone {
        name: "Australia/Perth",
        standard: 28800,
        rule: Rule::None,
    },
    Zone {
        name: "Australia/Sydney",
        standard: 36000,
        rule: Rule::Australia,
    },
    Zone {
        name: "Etc/UTC",
        standard: 0,
        rule: Rule::None,
    },
    Zone {
        name: "Europe/Amsterdam",
        standard: 3600,
        rule: Rule::Eu,
    },
    Zone {
        name: "Europe/Athens",
        standard: 7200,
        rule: Rule::Eu,
    },
    Zone {
        name: "Europe/Berlin",
        standard: 3600,
        rule: Rule::Eu,
    },
    Zone {
        name: "Europe/Brussels",
        standard: 3600,
        rule: Rule::Eu,
    },
    Zone {
        name: "Europe/Bucharest",
        standard: 7200,
        rule: Rule::Eu,
    },
    Zone {
        name: "Europe/Budapest",
        standard: 3600,
        rule: Rule::Eu,
    },
    Zone {
        name: "Europe/Copenhagen",
        standard: 3600,
        rule: Rule::Eu,
    },
    Zone {
        name: "Europe/Dublin",
        standard: 0,
        rule: Rule::Eu,
    },
    Zone {
        name: "Europe/Helsinki",
        standard: 7200,
        rule: Rule::Eu,
    },
    Zone {
        name: "Europe/Istanbul",
        standard: 10800,
        rule: Rule::None,
    },
    Zone {
        name: "Europe/Kiev",
        standard: 7200,
        rule: Rule::Eu,
    },
    Zone {
        name: "Europe/Kyiv",
        standard: 7200,
        rule: Rule::Eu,
    },
    Zone {
        name: "Europe/Lisbon",
        standard: 0,
        rule: Rule::Eu,
    },
    Zone {
        name: "Europe/London",
        standard: 0,
        rule: Rule::Eu,
    },
    Zone {
        name: "Europe/Madrid",
        standard: 3600,
        rule: Rule::Eu,
    },
    Zone {
        name: "Europe/Moscow",
        standard: 10800,
        rule: Rule::None,
    },
    Zone {
        name: "Europe/Oslo",
        standard: 3600,
        rule: Rule::Eu,
    },
    Zone {
        name: "Europe/Paris",
        standard: 3600,
        rule: Rule::Eu,
    },
    Zone {
        name: "Europe/Prague",
        standard: 3600,
        rule: Rule::Eu,
    },
    Zone {
        name: "Europe/Rome",
        standard: 3600,
        rule: Rule::Eu,
    },
    Zone {
        name: "Europe/Stockholm",
        standard: 3600,
        rule: Rule::Eu,
    },
    Zone {
        name: "Europe/Vienna",
        standard: 3600,
        rule: Rule::Eu,
    },
    Zone {
        name: "Europe/Warsaw",
        standard: 3600,
        rule: Rule::Eu,
    },
    Zone {
        name: "Europe/Zurich",
        standard: 3600,
        rule: Rule::Eu,
    },
    Zone {
        name: "GMT",
        standard: 0,
        rule: Rule::None,
    },
    Zone {
        name: "Indian/Chagos",
        standard: 21600,
        rule: Rule::None,
    },
    Zone {
        name: "Indian/Maldives",
        standard: 18000,
        rule: Rule::None,
    },
    Zone {
        name: "Indian/Mauritius",
        standard: 14400,
        rule: Rule::None,
    },
    Zone {
        name: "Indian/Reunion",
        standard: 14400,
        rule: Rule::None,
    },
    Zone {
        name: "Pacific/Auckland",
        standard: 43200,
        rule: Rule::NewZealand,
    },
    Zone {
        name: "Pacific/Chatham",
        standard: 45900,
        rule: Rule::Chatham,
    },
    Zone {
        name: "Pacific/Fiji",
        standard: 43200,
        rule: Rule::None,
    },
    Zone {
        name: "Pacific/Guam",
        standard: 36000,
        rule: Rule::None,
    },
    Zone {
        name: "Pacific/Honolulu",
        standard: -36000,
        rule: Rule::None,
    },
    Zone {
        name: "Pacific/Midway",
        standard: -39600,
        rule: Rule::None,
    },
    Zone {
        name: "Pacific/Port_Moresby",
        standard: 36000,
        rule: Rule::None,
    },
    Zone {
        name: "Pacific/Tahiti",
        standard: -36000,
        rule: Rule::None,
    },
    Zone {
        name: "Pacific/Tongatapu",
        standard: 46800,
        rule: Rule::None,
    },
    Zone {
        name: "US/Central",
        standard: -21600,
        rule: Rule::Us,
    },
    Zone {
        name: "US/Eastern",
        standard: -18000,
        rule: Rule::Us,
    },
    Zone {
        name: "US/Mountain",
        standard: -25200,
        rule: Rule::Us,
    },
    Zone {
        name: "US/Pacific",
        standard: -28800,
        rule: Rule::Us,
    },
    Zone {
        name: "UTC",
        standard: 0,
        rule: Rule::None,
    },
];

/// Every embedded zone name, sorted.
pub fn zone_names() -> Vec<&'static str> {
    let mut names: Vec<&'static str> = ZONES.iter().map(|zone| zone.name).collect();
    names.sort_unstable();
    names
}

/// Whether `name` is an embedded IANA zone.
pub fn has_zone(name: &str) -> bool {
    lookup(name).is_some()
}

fn lookup(name: &str) -> Option<&'static Zone> {
    // Case-sensitive, like IANA: `america/new_york` is not `America/New_York`.
    ZONES.iter().find(|zone| zone.name == name)
}

/// The offset east of UTC, in seconds, at a UTC instant.
pub fn offset_seconds(name: &str, utc_seconds: i64) -> Option<i32> {
    let zone = lookup(name)?;
    Some(state_at(zone, utc_seconds).0)
}

/// Whether daylight saving time is in effect at a UTC instant.
pub fn is_dst(name: &str, utc_seconds: i64) -> Option<bool> {
    let zone = lookup(name)?;
    Some(state_at(zone, utc_seconds).1)
}

/// The local wall-clock reading of a UTC instant in `name`.
pub fn local_time(name: &str, utc: NaiveDateTime) -> Result<NaiveDateTime, TzError> {
    let zone = lookup(name).ok_or_else(|| TzError::UnknownZone(name.to_string()))?;
    let offset = state_at(zone, utc.and_utc().timestamp()).0;
    let delta = TimeDelta::try_seconds(i64::from(offset)).ok_or(TzError::OutOfRange)?;
    utc.checked_add_signed(delta).ok_or(TzError::OutOfRange)
}

/// The UTC instant for a wall-clock reading in `name`.
///
/// A wall time that never occurred (the spring gap) is refused; the error names
/// the zone and the local time. A wall time that occurs twice (the autumn
/// fall-back) resolves to the earlier reading deterministically. The second
/// occurrence is still observable by converting the UTC instant one hour later
/// with [`local_time`], and both offsets are observable through
/// [`offset_seconds`].
pub fn utc_time(name: &str, local: NaiveDateTime) -> Result<NaiveDateTime, TzError> {
    let zone = lookup(name).ok_or_else(|| TzError::UnknownZone(name.to_string()))?;
    let mut candidates: Vec<i32> = Vec::new();
    let mut push = |offset: i32| {
        if !candidates.contains(&offset) {
            candidates.push(offset);
        }
    };
    push(zone.standard);
    if zone.rule != Rule::None {
        push(zone.standard + 3600);
    }
    let mut matches = Vec::new();
    for offset in candidates {
        let delta = TimeDelta::try_seconds(i64::from(offset)).ok_or(TzError::OutOfRange)?;
        let candidate = match local.checked_sub_signed(delta) {
            Some(candidate) => candidate,
            None => continue,
        };
        let (actual, _) = state_at(zone, candidate.and_utc().timestamp());
        if actual == offset {
            matches.push(candidate);
        }
    }
    match matches.len() {
        1 => Ok(matches[0]),
        0 => Err(TzError::NonexistentLocalTime {
            zone: name.to_string(),
            local,
        }),
        _ => {
            matches.sort_unstable();
            Ok(matches[0])
        }
    }
}

fn state_at(zone: &Zone, utc_seconds: i64) -> (i32, bool) {
    if zone.rule == Rule::None {
        return (zone.standard, false);
    }
    let Some(instant) = chrono::DateTime::from_timestamp(utc_seconds, 0) else {
        return (zone.standard, false);
    };
    let year = instant.year();
    let mut transitions: Vec<(i64, bool)> = Vec::new();
    for candidate_year in (year - 1)..=(year + 1) {
        let (start, end) = transitions_for(zone.rule, candidate_year, zone.standard);
        if let Some(start) = start {
            transitions.push((start, true));
        }
        if let Some(end) = end {
            transitions.push((end, false));
        }
    }
    transitions.sort_unstable();
    let mut state = (zone.standard, false);
    for (at, dst) in transitions {
        if at <= utc_seconds {
            state = if dst {
                (zone.standard + 3600, true)
            } else {
                (zone.standard, false)
            };
        } else {
            break;
        }
    }
    state
}

/// The two UTC transition instants for a rule in `year`: when DST begins and
/// when it ends. `None` means that year had no transition of that kind.
fn transitions_for(rule: Rule, year: i32, standard: i32) -> (Option<i64>, Option<i64>) {
    match rule {
        Rule::None => (None, None),
        Rule::Us => {
            let (start_month, start_day, end_month, end_day) = if year >= 2007 {
                (
                    3,
                    nth_weekday(year, 3, 6, 2),
                    11,
                    nth_weekday(year, 11, 6, 1),
                )
            } else if year >= 1987 {
                (4, nth_weekday(year, 4, 6, 1), 10, last_weekday(year, 10, 6))
            } else {
                (4, last_weekday(year, 4, 6), 10, last_weekday(year, 10, 6))
            };
            let (Some(start_day), Some(end_day)) = (start_day, end_day) else {
                return (None, None);
            };
            let start_local = local_seconds(year, start_month, start_day, 2, 0, 0);
            let end_local = local_seconds(year, end_month, end_day, 2, 0, 0);
            let start = start_local.map(|at| at - i64::from(standard));
            let end = end_local.map(|at| at - i64::from(standard + 3600));
            (start, end)
        }
        Rule::Eu => {
            if year < 1977 {
                return (None, None);
            }
            let start_day = last_weekday(year, 3, 6);
            let (end_month, end_day) = if year >= 1996 {
                (10, last_weekday(year, 10, 6))
            } else {
                (9, last_weekday(year, 9, 6))
            };
            let (Some(start_day), Some(end_day)) = (start_day, end_day) else {
                return (None, None);
            };
            let start = local_seconds(year, 3, start_day, 1, 0, 0);
            let end = local_seconds(year, end_month, end_day, 1, 0, 0);
            (start, end)
        }
        Rule::Australia => {
            if year < 1971 {
                return (None, None);
            }
            let start_day = nth_weekday(year, 10, 6, 1);
            let end_day = nth_weekday(year, 4, 6, 1);
            let (Some(start_day), Some(end_day)) = (start_day, end_day) else {
                return (None, None);
            };
            let start_local = local_seconds(year, 10, start_day, 2, 0, 0);
            let end_local = local_seconds(year, 4, end_day, 3, 0, 0);
            let start = start_local.map(|at| at - i64::from(standard));
            let end = end_local.map(|at| at - i64::from(standard + 3600));
            (start, end)
        }
        Rule::NewZealand | Rule::Chatham => {
            let start_day = last_weekday(year, 9, 6);
            let end_day = nth_weekday(year, 4, 6, 1);
            let (Some(start_day), Some(end_day)) = (start_day, end_day) else {
                return (None, None);
            };
            let (start_hour, start_minute, end_hour, end_minute) = if rule == Rule::Chatham {
                (2, 45, 3, 45)
            } else {
                (2, 0, 3, 0)
            };
            let start_local = local_seconds(year, 9, start_day, start_hour, start_minute, 0);
            let end_local = local_seconds(year, 4, end_day, end_hour, end_minute, 0);
            let start = start_local.map(|at| at - i64::from(standard));
            let end = end_local.map(|at| at - i64::from(standard + 3600));
            (start, end)
        }
        Rule::Chile => {
            let start_day = nth_weekday(year, 9, 6, 1);
            let end_day = nth_weekday(year, 4, 6, 1);
            let (Some(start_day), Some(end_day)) = (start_day, end_day) else {
                return (None, None);
            };
            let start_local = local_seconds(year, 9, start_day, 0, 0, 0);
            let end_local = local_seconds(year, 4, end_day, 0, 0, 0);
            let start = start_local.map(|at| at - i64::from(standard));
            let end = end_local.map(|at| at - i64::from(standard + 3600));
            (start, end)
        }
        Rule::Egypt => {
            if year < 2023 {
                return (None, None);
            }
            let start_day = last_weekday(year, 4, 4); // Friday = 4
            let end_day = last_weekday(year, 10, 3); // Thursday = 3
            let (Some(start_day), Some(end_day)) = (start_day, end_day) else {
                return (None, None);
            };
            let start_local = local_seconds(year, 4, start_day, 0, 0, 0);
            // Ending at Thursday 24:00 is Friday 00:00 in daylight time.
            let end_local = local_seconds(year, 10, end_day, 0, 0, 0).map(|at| at + 86_400);
            let start = start_local.map(|at| at - i64::from(standard));
            let end = end_local.map(|at| at - i64::from(standard + 3600));
            (start, end)
        }
    }
}

fn local_seconds(
    year: i32,
    month: u32,
    day: u32,
    hour: u32,
    minute: u32,
    second: u32,
) -> Option<i64> {
    Some(
        NaiveDate::from_ymd_opt(year, month, day)?
            .and_hms_opt(hour, minute, second)?
            .and_utc()
            .timestamp(),
    )
}

/// The day number of the `n`th `weekday` in a month, where Monday is 0 and
/// Sunday is 6 in [`chrono::Weekday::num_days_from_monday`] terms.
fn nth_weekday(year: i32, month: u32, weekday: u32, n: u32) -> Option<u32> {
    let first = NaiveDate::from_ymd_opt(year, month, 1)?
        .weekday()
        .num_days_from_monday();
    let offset = (weekday + 7 - first) % 7;
    Some(1 + offset + n.checked_sub(1)? * 7)
}

fn last_weekday(year: i32, month: u32, weekday: u32) -> Option<u32> {
    let (next_year, next_month) = if month == 12 {
        (year.checked_add(1)?, 1)
    } else {
        (year, month.checked_add(1)?)
    };
    let last_day = NaiveDate::from_ymd_opt(next_year, next_month, 1)?
        .pred_opt()?
        .day();
    let last = NaiveDate::from_ymd_opt(year, month, last_day)?
        .weekday()
        .num_days_from_monday();
    Some(last_day - ((last + 7 - weekday) % 7))
}

/// Formats a UTC instant with a zone's offset as RFC 3339.
pub fn rfc3339_in_zone(name: &str, utc: NaiveDateTime) -> Result<String, TzError> {
    let local = local_time(name, utc)?;
    let offset = offset_seconds(name, utc.and_utc().timestamp())
        .ok_or_else(|| TzError::UnknownZone(name.to_string()))?;
    let sign = if offset < 0 { '-' } else { '+' };
    let magnitude = offset.unsigned_abs();
    let hours = magnitude / 3600;
    let minutes = (magnitude % 3600) / 60;
    let nanos = local.nanosecond();
    let fraction = if nanos == 0 {
        String::new()
    } else {
        format!(".{nanos:09}").trim_end_matches('0').to_string()
    };
    Ok(format!(
        "{}{}{sign}{hours:02}:{minutes:02}",
        local.format("%Y-%m-%dT%H:%M:%S"),
        fraction
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::NaiveDate;

    fn utc(year: i32, month: u32, day: u32, hour: u32, minute: u32, second: u32) -> NaiveDateTime {
        NaiveDate::from_ymd_opt(year, month, day)
            .and_then(|date| date.and_hms_opt(hour, minute, second))
            .expect("test date")
    }

    #[test]
    fn us_spring_forward_and_fall_back_transitions() {
        let before = utc(2024, 3, 10, 6, 59, 59);
        let after = utc(2024, 3, 10, 7, 0, 0);
        assert_eq!(
            local_time("America/New_York", before).unwrap().to_string(),
            "2024-03-10 01:59:59"
        );
        assert_eq!(
            local_time("America/New_York", after).unwrap().to_string(),
            "2024-03-10 03:00:00"
        );
        assert!(!is_dst("America/New_York", before.and_utc().timestamp()).unwrap());
        assert!(is_dst("America/New_York", after.and_utc().timestamp()).unwrap());

        let fall_before = utc(2024, 11, 3, 5, 59, 59);
        let fall_after = utc(2024, 11, 3, 6, 0, 0);
        assert_eq!(
            local_time("America/New_York", fall_before)
                .unwrap()
                .to_string(),
            "2024-11-03 01:59:59"
        );
        assert_eq!(
            local_time("America/New_York", fall_after)
                .unwrap()
                .to_string(),
            "2024-11-03 01:00:00"
        );
    }

    #[test]
    fn europe_dst_uses_utc_transition_instants() {
        let before = utc(2024, 3, 31, 0, 59, 59);
        let after = utc(2024, 3, 31, 1, 0, 0);
        assert_eq!(
            local_time("Europe/Berlin", before).unwrap().to_string(),
            "2024-03-31 01:59:59"
        );
        assert_eq!(
            local_time("Europe/Berlin", after).unwrap().to_string(),
            "2024-03-31 03:00:00"
        );
        assert_eq!(
            local_time("Europe/Berlin", utc(2024, 10, 27, 1, 0, 0))
                .unwrap()
                .to_string(),
            "2024-10-27 02:00:00"
        );
    }

    #[test]
    fn fixed_zones_and_dst_free_zones_never_change() {
        assert_eq!(
            local_time("Asia/Tokyo", utc(2024, 7, 1, 0, 0, 0))
                .unwrap()
                .to_string(),
            "2024-07-01 09:00:00"
        );
        assert_eq!(
            local_time("Asia/Kolkata", utc(2024, 7, 1, 0, 0, 0))
                .unwrap()
                .to_string(),
            "2024-07-01 05:30:00"
        );
        assert!(!is_dst("Asia/Tokyo", utc(2024, 7, 1, 0, 0, 0).and_utc().timestamp()).unwrap());
    }

    #[test]
    fn unknown_zone_is_an_error_naming_the_name() {
        assert_eq!(
            local_time("Mars/Olympus_Mons", utc(2024, 1, 1, 0, 0, 0)),
            Err(TzError::UnknownZone("Mars/Olympus_Mons".to_string()))
        );
    }

    #[test]
    fn rfc3339_zone_formatting_keeps_nanos_and_offset() {
        let instant = NaiveDate::from_ymd_opt(2024, 3, 10)
            .and_then(|date| date.and_hms_nano_opt(7, 0, 0, 500_000_000))
            .expect("test date");
        assert_eq!(
            rfc3339_in_zone("America/New_York", instant).unwrap(),
            "2024-03-10T03:00:00.5-04:00"
        );
        assert_eq!(
            rfc3339_in_zone("Asia/Tokyo", instant).unwrap(),
            "2024-03-10T16:00:00.5+09:00"
        );
    }

    #[test]
    fn gap_is_refused_and_ambiguous_fall_back_picks_the_earlier_instant() {
        let gap = NaiveDate::from_ymd_opt(2024, 3, 10)
            .and_then(|date| date.and_hms_opt(2, 30, 0))
            .expect("test date");
        assert!(matches!(
            utc_time("America/New_York", gap),
            Err(TzError::NonexistentLocalTime { .. })
        ));
        let ambiguous = NaiveDate::from_ymd_opt(2024, 11, 3)
            .and_then(|date| date.and_hms_opt(1, 30, 0))
            .expect("test date");
        let resolved = utc_time("America/New_York", ambiguous).unwrap();
        assert_eq!(resolved.to_string(), "2024-11-03 05:30:00");
        assert_eq!(
            local_time("America/New_York", resolved)
                .unwrap()
                .to_string(),
            "2024-11-03 01:30:00"
        );
        assert_eq!(
            local_time("America/New_York", resolved + chrono::TimeDelta::hours(1))
                .unwrap()
                .to_string(),
            "2024-11-03 01:30:00"
        );
    }

    #[test]
    fn egypt_dst_starts_on_the_last_friday_of_april_and_ends_on_thursday_night() {
        // Cairo is UTC+2 in winter and UTC+3 in summer. 2024's rule began on
        // Friday 26 April at 00:00 local time and ended at the close of
        // Thursday 31 October (midnight on Friday 1 November).
        let winter = utc(2024, 1, 15, 12, 0, 0).and_utc().timestamp();
        let summer = utc(2024, 7, 1, 12, 0, 0).and_utc().timestamp();
        assert_eq!(offset_seconds("Africa/Cairo", winter), Some(7200));
        assert_eq!(is_dst("Africa/Cairo", winter), Some(false));
        assert_eq!(offset_seconds("Africa/Cairo", summer), Some(10800));
        assert_eq!(is_dst("Africa/Cairo", summer), Some(true));
        // Before the 00:00 local start on Friday 26 April (22:00 UTC on
        // Thursday 25 April), winter time still holds.
        let before_start = utc(2024, 4, 25, 21, 59, 59).and_utc().timestamp();
        let after_start = utc(2024, 4, 25, 22, 0, 0).and_utc().timestamp();
        assert_eq!(is_dst("Africa/Cairo", before_start), Some(false));
        assert_eq!(is_dst("Africa/Cairo", after_start), Some(true));
        assert_eq!(offset_seconds("Africa/Cairo", after_start), Some(10800));
    }

    #[test]
    fn southern_hemisphere_dst_transitions_are_handled() {
        let jan = utc(2024, 1, 15, 0, 0, 0).and_utc().timestamp();
        let jul = utc(2024, 7, 15, 0, 0, 0).and_utc().timestamp();
        assert!(is_dst("Australia/Sydney", jan).unwrap());
        assert!(!is_dst("Australia/Sydney", jul).unwrap());
        assert!(is_dst("Pacific/Auckland", jan).unwrap());
        assert!(!is_dst("Pacific/Auckland", jul).unwrap());
    }

    #[test]
    fn chatham_transitions_shift_at_quarter_to_the_hour_local_time() {
        // Chatham standard is UTC+12:45 and daylight is UTC+13:45. 2024
        // daylight time ends at 2024-04-06T14:00:00Z (03:45 -> 02:45 local)
        // and starts at 2024-09-28T14:00:00Z (02:45 -> 03:45 local).
        let before_fall = utc(2024, 4, 6, 13, 59, 59).and_utc().timestamp();
        let after_fall = utc(2024, 4, 6, 14, 0, 0).and_utc().timestamp();
        assert_eq!(offset_seconds("Pacific/Chatham", before_fall), Some(49500));
        assert_eq!(is_dst("Pacific/Chatham", before_fall), Some(true));
        assert_eq!(offset_seconds("Pacific/Chatham", after_fall), Some(45900));
        assert_eq!(is_dst("Pacific/Chatham", after_fall), Some(false));
        let before_spring = utc(2024, 9, 28, 13, 59, 59).and_utc().timestamp();
        let after_spring = utc(2024, 9, 28, 14, 0, 0).and_utc().timestamp();
        assert_eq!(
            offset_seconds("Pacific/Chatham", before_spring),
            Some(45900)
        );
        assert_eq!(is_dst("Pacific/Chatham", before_spring), Some(false));
        assert_eq!(offset_seconds("Pacific/Chatham", after_spring), Some(49500));
        assert_eq!(is_dst("Pacific/Chatham", after_spring), Some(true));
        assert_eq!(
            local_time("Pacific/Chatham", utc(2024, 4, 6, 13, 59, 59))
                .unwrap()
                .to_string(),
            "2024-04-07 03:44:59"
        );
        assert_eq!(
            local_time("Pacific/Chatham", utc(2024, 4, 6, 14, 0, 0))
                .unwrap()
                .to_string(),
            "2024-04-07 02:45:00"
        );
        assert_eq!(
            local_time("Pacific/Chatham", utc(2024, 9, 28, 13, 59, 59))
                .unwrap()
                .to_string(),
            "2024-09-29 02:44:59"
        );
        assert_eq!(
            local_time("Pacific/Chatham", utc(2024, 9, 28, 14, 0, 0))
                .unwrap()
                .to_string(),
            "2024-09-29 03:45:00"
        );
    }

    #[test]
    fn casablanca_is_pinned_to_the_documented_fixed_utc_plus_one_simplification() {
        // Morocco suspends UTC+1 to UTC+0 during Ramadan (2024-03-10 through
        // 2024-04-14 in the IANA database). The embedded table deliberately
        // documents and models Casablanca as fixed UTC+1; this test pins that
        // simplified answer so it cannot drift silently. See SPEC.md.
        let ramadan = utc(2024, 3, 20, 12, 0, 0).and_utc().timestamp();
        let outside = utc(2024, 7, 1, 12, 0, 0).and_utc().timestamp();
        assert_eq!(offset_seconds("Africa/Casablanca", ramadan), Some(3600));
        assert_eq!(offset_seconds("Africa/Casablanca", outside), Some(3600));
        assert_eq!(is_dst("Africa/Casablanca", ramadan), Some(false));
        assert_eq!(is_dst("Africa/Casablanca", outside), Some(false));
    }

    #[test]
    fn weekday_helpers_return_none_outside_the_calendar_range() {
        assert_eq!(nth_weekday(1_000_000, 3, 6, 2), None);
        assert_eq!(last_weekday(1_000_000, 4, 6), None);
        assert_eq!(transitions_for(Rule::Us, 1_000_000, -18000), (None, None));
        assert_eq!(
            transitions_for(Rule::Chatham, 1_000_000, 45900),
            (None, None)
        );
    }

    #[test]
    fn every_embedded_zone_matches_vendored_2025_reference_offsets() {
        // Vendored from the host IANA tzdata (`zoneinfo`) at two fixed
        // instants in 2025: 2025-01-15T12:00:00Z and 2025-07-15T12:00:00Z.
        // Checking both winter and summer catches every northern and southern
        // hemisphere DST rule for every embedded name rather than only four.
        let reference: &[(&str, i32, i32)] = &[
            ("Africa/Accra", 0, 0),
            ("Africa/Cairo", 7200, 10800),
            ("Africa/Casablanca", 3600, 3600),
            ("Africa/Johannesburg", 7200, 7200),
            ("Africa/Lagos", 3600, 3600),
            ("Africa/Nairobi", 10800, 10800),
            ("Africa/Tunis", 3600, 3600),
            ("America/Anchorage", -32400, -28800),
            ("America/Argentina/Buenos_Aires", -10800, -10800),
            ("America/Barbados", -14400, -14400),
            ("America/Bogota", -18000, -18000),
            ("America/Caracas", -14400, -14400),
            ("America/Chicago", -21600, -18000),
            ("America/Costa_Rica", -21600, -21600),
            ("America/Denver", -25200, -21600),
            ("America/Edmonton", -25200, -21600),
            ("America/Guatemala", -21600, -21600),
            ("America/Halifax", -14400, -10800),
            ("America/Honolulu", -36000, -36000),
            ("America/Jamaica", -18000, -18000),
            ("America/Lima", -18000, -18000),
            ("America/Los_Angeles", -28800, -25200),
            ("America/Mexico_City", -21600, -21600),
            ("America/Nassau", -18000, -14400),
            ("America/New_York", -18000, -14400),
            ("America/Panama", -18000, -18000),
            ("America/Phoenix", -25200, -25200),
            ("America/Puerto_Rico", -14400, -14400),
            ("America/Santiago", -10800, -14400),
            ("America/Sao_Paulo", -10800, -10800),
            ("America/St_Johns", -12600, -9000),
            ("America/Toronto", -18000, -14400),
            ("America/Vancouver", -28800, -25200),
            ("America/Winnipeg", -21600, -18000),
            ("Asia/Almaty", 18000, 18000),
            ("Asia/Baghdad", 10800, 10800),
            ("Asia/Baku", 14400, 14400),
            ("Asia/Bangkok", 25200, 25200),
            ("Asia/Calcutta", 19800, 19800),
            ("Asia/Colombo", 19800, 19800),
            ("Asia/Dhaka", 21600, 21600),
            ("Asia/Dubai", 14400, 14400),
            ("Asia/Ho_Chi_Minh", 25200, 25200),
            ("Asia/Hong_Kong", 28800, 28800),
            ("Asia/Jakarta", 25200, 25200),
            ("Asia/Kabul", 16200, 16200),
            ("Asia/Karachi", 18000, 18000),
            ("Asia/Kathmandu", 20700, 20700),
            ("Asia/Kolkata", 19800, 19800),
            ("Asia/Kuala_Lumpur", 28800, 28800),
            ("Asia/Kuwait", 10800, 10800),
            ("Asia/Manila", 28800, 28800),
            ("Asia/Muscat", 14400, 14400),
            ("Asia/Riyadh", 10800, 10800),
            ("Asia/Seoul", 32400, 32400),
            ("Asia/Shanghai", 28800, 28800),
            ("Asia/Singapore", 28800, 28800),
            ("Asia/Taipei", 28800, 28800),
            ("Asia/Tbilisi", 14400, 14400),
            ("Asia/Tehran", 12600, 12600),
            ("Asia/Tokyo", 32400, 32400),
            ("Asia/Yangon", 23400, 23400),
            ("Asia/Yerevan", 14400, 14400),
            ("Atlantic/Azores", -3600, 0),
            ("Atlantic/Reykjavik", 0, 0),
            ("Australia/Adelaide", 37800, 34200),
            ("Australia/Brisbane", 36000, 36000),
            ("Australia/Darwin", 34200, 34200),
            ("Australia/Eucla", 31500, 31500),
            ("Australia/Hobart", 39600, 36000),
            ("Australia/Melbourne", 39600, 36000),
            ("Australia/Perth", 28800, 28800),
            ("Australia/Sydney", 39600, 36000),
            ("Etc/UTC", 0, 0),
            ("Europe/Amsterdam", 3600, 7200),
            ("Europe/Athens", 7200, 10800),
            ("Europe/Berlin", 3600, 7200),
            ("Europe/Brussels", 3600, 7200),
            ("Europe/Bucharest", 7200, 10800),
            ("Europe/Budapest", 3600, 7200),
            ("Europe/Copenhagen", 3600, 7200),
            ("Europe/Dublin", 0, 3600),
            ("Europe/Helsinki", 7200, 10800),
            ("Europe/Istanbul", 10800, 10800),
            ("Europe/Kiev", 7200, 10800),
            ("Europe/Kyiv", 7200, 10800),
            ("Europe/Lisbon", 0, 3600),
            ("Europe/London", 0, 3600),
            ("Europe/Madrid", 3600, 7200),
            ("Europe/Moscow", 10800, 10800),
            ("Europe/Oslo", 3600, 7200),
            ("Europe/Paris", 3600, 7200),
            ("Europe/Prague", 3600, 7200),
            ("Europe/Rome", 3600, 7200),
            ("Europe/Stockholm", 3600, 7200),
            ("Europe/Vienna", 3600, 7200),
            ("Europe/Warsaw", 3600, 7200),
            ("Europe/Zurich", 3600, 7200),
            ("GMT", 0, 0),
            ("Indian/Chagos", 21600, 21600),
            ("Indian/Maldives", 18000, 18000),
            ("Indian/Mauritius", 14400, 14400),
            ("Indian/Reunion", 14400, 14400),
            ("Pacific/Auckland", 46800, 43200),
            ("Pacific/Chatham", 49500, 45900),
            ("Pacific/Fiji", 43200, 43200),
            ("Pacific/Guam", 36000, 36000),
            ("Pacific/Honolulu", -36000, -36000),
            ("Pacific/Midway", -39600, -39600),
            ("Pacific/Port_Moresby", 36000, 36000),
            ("Pacific/Tahiti", -36000, -36000),
            ("Pacific/Tongatapu", 46800, 46800),
            ("US/Central", -21600, -18000),
            ("US/Eastern", -18000, -14400),
            ("US/Mountain", -25200, -21600),
            ("US/Pacific", -28800, -25200),
            ("UTC", 0, 0),
        ];
        let january = utc(2025, 1, 15, 12, 0, 0).and_utc().timestamp();
        let july = utc(2025, 7, 15, 12, 0, 0).and_utc().timestamp();
        let mut reference_names: Vec<&str> = reference.iter().map(|row| row.0).collect();
        reference_names.sort_unstable();
        let embedded = zone_names();
        assert_eq!(
            reference_names, embedded,
            "reference table must cover every embedded zone exactly"
        );
        for &(name, winter, summer) in reference {
            assert_eq!(
                offset_seconds(name, january),
                Some(winter),
                "{name} has the wrong offset at 2025-01-15T12:00:00Z"
            );
            assert_eq!(
                offset_seconds(name, july),
                Some(summer),
                "{name} has the wrong offset at 2025-07-15T12:00:00Z"
            );
        }
    }
}
