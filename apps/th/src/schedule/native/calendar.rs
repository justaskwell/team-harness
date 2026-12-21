//! A single calendar model for previews, occurrence identity and both OS formats.
use crate::{Error, Result};
use chrono::{DateTime, Datelike, Days, Local, NaiveDate, SecondsFormat, TimeZone};

const FIELDS: [(u32, u32); 5] = [(0, 59), (0, 23), (1, 31), (1, 12), (0, 6)];

fn invalid() -> Error {
    Error::input(
        "INVALID_CRON",
        "Use five numeric cron fields (Sunday 0), leaving day of month or weekday unrestricted",
    )
}

fn number(s: &str) -> Result<u32> {
    if !s.bytes().all(|c| c.is_ascii_digit()) {
        return Err(invalid());
    }
    s.parse().map_err(|_| invalid())
}

fn field(expr: &str, (lo, hi): (u32, u32)) -> Result<Vec<u32>> {
    let mut values = Vec::new();
    for item in expr.split(',') {
        let (span, step) = if let Some((base, n)) = item.split_once('/') {
            let step = usize::try_from(number(n)?).map_err(|_| invalid())?;
            if step == 0 || (!base.contains('-') && base != "*") {
                return Err(invalid());
            }
            (base, step)
        } else {
            (item, 1)
        };
        let (a, b) = if span == "*" {
            (lo, hi)
        } else if let Some((a, b)) = span.split_once('-') {
            (number(a)?, number(b)?)
        } else {
            let v = number(span)?;
            (v, v)
        };
        if a < lo || a > b || b > hi {
            return Err(invalid());
        }
        values.extend((a..=b).step_by(step));
    }
    values.sort_unstable();
    values.dedup();
    Ok(values)
}

pub(super) struct Calendar([Vec<u32>; 5]);

impl Calendar {
    pub(super) fn parse(expr: &str) -> Result<Self> {
        if expr.len() > 512 || expr.chars().any(char::is_control) {
            return Err(invalid());
        }
        let mut parts = expr.split_ascii_whitespace();
        let mut fields = [const { Vec::new() }; 5];
        for (slot, limits) in fields.iter_mut().zip(FIELDS) {
            *slot = field(parts.next().ok_or_else(invalid)?, limits)?;
        }
        let calendar = Self(fields);
        if parts.next().is_some()
            || (calendar.restricted(2).is_some() && calendar.restricted(4).is_some())
            || !calendar.0[3].iter().any(|&month| {
                calendar.0[2]
                    .iter()
                    .any(|&day| NaiveDate::from_ymd_opt(2000, month, day).is_some())
            })
        {
            return Err(invalid());
        }
        // launchd represents a union of dictionaries. Bound the Cartesian
        // product before allocation, even for recipes parsed on Linux.
        let count: usize = (0..5)
            .map(|i| calendar.restricted(i).map_or(1, <[u32]>::len))
            .product();
        if count > 2048 {
            return Err(Error::input(
                "INVALID_CRON",
                "Simplify the timing to at most 2048 native calendar entries",
            ));
        }
        Ok(calendar)
    }

    pub(super) fn restricted(&self, index: usize) -> Option<&[u32]> {
        let (lo, hi) = FIELDS[index];
        let values = &self.0[index];
        (values.len() != (hi + 1 - lo) as usize).then_some(values)
    }

    fn closest<T: TimeZone>(&self, now: &DateTime<T>, future: bool) -> Result<DateTime<T>> {
        let zone = now.timezone();
        let day = now.date_naive();
        // Leap days can be eight years apart across a non-leap century.
        for delta in 0..=8 * 366 {
            let date = if future {
                day.checked_add_days(Days::new(delta))
            } else {
                day.checked_sub_days(Days::new(delta))
            }
            .ok_or_else(invalid)?;
            if !self.0[2].contains(&date.day())
                || !self.0[3].contains(&date.month())
                || !self.0[4].contains(&date.weekday().num_days_from_sunday())
            {
                continue;
            }
            let mut slots = self.0[1].iter().flat_map(|&hour| {
                self.0[0]
                    .iter()
                    .filter_map(move |&minute| date.and_hms_opt(hour, minute, 0))
            });
            // During a fold only the earlier instant represents that local
            // minute. A gap has no instant, so it contributes no occurrence.
            let fits = |slot| {
                let instant = match zone.from_local_datetime(&slot) {
                    chrono::MappedLocalTime::None => return None,
                    chrono::MappedLocalTime::Single(dt) => dt,
                    // POSIX rules can report standard time before daylight time.
                    chrono::MappedLocalTime::Ambiguous(a, b) => a.min(b),
                };
                ((&instant > now) == future).then_some(instant)
            };
            let result = if future {
                slots.find_map(fits)
            } else {
                slots.rev().find_map(fits)
            };
            if let Some(dt) = result {
                return Ok(dt);
            }
        }
        Err(invalid())
    }
}

pub fn timing(cron: &str) -> String {
    let Ok(calendar) = Calendar::parse(cron) else {
        return "at the configured times".to_owned();
    };
    let days = match (
        calendar.restricted(2),
        calendar.restricted(3),
        calendar.restricted(4),
    ) {
        (None, None, None) => Some("daily"),
        (None, None, Some([1, 2, 3, 4, 5])) => Some("weekdays"),
        _ => None,
    };
    match (calendar.restricted(0), calendar.restricted(1), days) {
        (Some([minute]), Some([hour]), Some(when)) => format!("{when} at {hour:02}:{minute:02}"),
        (None, None, Some("daily")) => "every minute".into(),
        (Some([minute]), None, Some("daily")) => format!("hourly at minute {minute:02}"),
        (Some(minutes @ [0, step, ..]), None, Some("daily"))
            if minutes.windows(2).all(|w| w[1] - w[0] == *step)
                && minutes.len() * (*step as usize) == 60 =>
        {
            format!("every {step} minutes")
        }
        _ => format!("on the local schedule ({cron})"),
    }
}

pub fn validate(cron: &str) -> Result<()> {
    Calendar::parse(cron).map(drop)
}

pub fn next(cron: &str) -> Result<String> {
    Calendar::parse(cron)?
        .closest(&Local::now(), true)
        .map(|dt| dt.to_rfc3339_opts(SecondsFormat::Secs, false))
}

pub fn occurrence(cron: &str) -> Result<String> {
    Calendar::parse(cron)?
        .closest(&Local::now(), false)
        .map(|dt| dt.to_rfc3339_opts(SecondsFormat::Secs, false))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn describe_local_timing() {
        assert_eq!(timing("0 9 * * 1-5"), "weekdays at 09:00");
        assert_eq!(timing("30 12 * * *"), "daily at 12:30");
        assert_eq!(timing("*/5 * * * *"), "every 5 minutes");
        assert_eq!(timing("0 * * * *"), "hourly at minute 00");
        // The last gap in the hour is shorter, so keep the exact expression.
        assert!(timing("*/7 * * * *").contains("*/7"));
    }

    #[test]
    fn parse_portable_subset() {
        for s in [
            "* * * * *",
            "00 09 * * 1-5",
            "*/30 9-18/3 1,15 * *",
            "59 23 29 2 *",
        ] {
            assert!(validate(s).is_ok(), "{s}");
        }
        for s in [
            "",
            "0 1 * *",
            "0 1 * * * *",
            "60 9 * * *",
            "* 24 * * *",
            "0 1 0 * *",
            "0 0 * 13 *",
            "0 0 * * 7",
            "0 1 10 * 2",
            "*/0 * * * *",
            "2/3 * * * *",
            "1, * * * *",
            "1 3-2 * * *",
            "0 0 30 2 *",
            "* * * * *\n",
            "0-50 0-20 * 1-10 1-5",
        ] {
            assert!(validate(s).is_err(), "{s}");
        }
    }

    #[test]
    fn next_is_exclusive_previous_is_inclusive() {
        let expr = Calendar::parse("0,30 9-18 * * 1-5").unwrap();
        let friday = DateTime::parse_from_rfc3339("2026-12-18T18:30:00+08:00").unwrap();
        let monday = DateTime::parse_from_rfc3339("2026-12-21T09:00:00+08:00").unwrap();
        assert_eq!(expr.closest(&friday, false).unwrap(), friday);
        assert_eq!(expr.closest(&friday, true).unwrap(), monday);
        assert_eq!(expr.closest(&monday, false).unwrap(), monday);
        let weekend = DateTime::parse_from_rfc3339("2026-12-20T12:01:53+08:00").unwrap();
        assert_eq!(expr.closest(&weekend, false).unwrap(), friday);
        assert_eq!(expr.closest(&weekend, true).unwrap(), monday);
        let leap = Calendar::parse("0 0 29 2 *").unwrap();
        let year = DateTime::parse_from_rfc3339("2096-03-01T00:00:00+00:00").unwrap();
        assert_eq!(leap.closest(&year, true).unwrap().year(), 2104);
    }

    #[test]
    fn native_dst_gap_fold_and_wake() {
        const ZONE: &str = "EST5EDT,M3.2.0,M11.1.0";
        if std::env::var("TZ").as_deref() != Ok(ZONE) {
            // A fresh process avoids changing the timezone of parallel tests.
            let response = crate::runtime::output(
                std::process::Command::new(std::env::current_exe().unwrap())
                    .env("TZ", ZONE)
                    .arg("native_dst_gap_fold_and_wake"),
                15,
                4096,
            )
            .unwrap();
            assert!(response.status.success(), "{response:?}");
            return;
        }
        let local = |s| {
            DateTime::parse_from_rfc3339(s)
                .unwrap()
                .with_timezone(&Local)
        };
        let gap = Calendar::parse("30 2 * * *").unwrap();
        let before = local("2026-03-08T01:55:00-05:00");
        assert_eq!(
            gap.closest(&before, true).unwrap(),
            local("2026-03-09T02:30:00-04:00")
        );
        let fold = Calendar::parse("30 1 * * *").unwrap();
        let first = local("2026-11-01T01:30:00-04:00");
        let second = local("2026-11-01T01:30:00-05:00");
        assert_eq!(fold.closest(&first, false).unwrap(), first);
        assert_eq!(fold.closest(&second, false).unwrap(), first);
        let wake = local("2026-11-05T18:16:33-05:00");
        assert_eq!(
            fold.closest(&wake, false).unwrap(),
            local("2026-11-05T01:30:00-05:00")
        );
    }
}
