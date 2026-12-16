//! `Date.parse` for the ISO 8601 shapes Termius stamps records with. A
//! date alone is UTC; a date and time without an offset is local time, as
//! in JavaScript. Anything else reads as no time at all.

use chrono::{DateTime, FixedOffset, Local, NaiveDate, NaiveDateTime, NaiveTime, TimeZone, Utc};

/// Milliseconds since the epoch, or `None` when `s` is not a stamp.
pub fn parse_ms(s: &str) -> Option<f64> {
    let s = s.trim();
    let (date_part, rest) = match s.find(['T', 't', ' ']) {
        Some(i) => (&s[..i], Some(&s[i + 1..])),
        None => (s, None),
    };
    let date = parse_date(date_part)?;
    let Some(rest) = rest else {
        return Some(millis(
            &Utc.from_utc_datetime(&date.and_time(NaiveTime::MIN)),
        ));
    };
    let (time_part, offset) = split_offset(rest)?;
    let local = NaiveDateTime::new(date, parse_time(time_part)?);
    match offset {
        Some(offset) => Some(millis(&offset.from_local_datetime(&local).single()?)),
        None => Some(millis(&Local.from_local_datetime(&local).earliest()?)),
    }
}

fn millis<Tz: TimeZone>(t: &DateTime<Tz>) -> f64 {
    t.timestamp_millis() as f64
}

fn parse_date(s: &str) -> Option<NaiveDate> {
    let mut parts = s.split('-');
    let year: i32 = parse_digits(parts.next()?, 4)?;
    let month = parts.next().map_or(Some(1), |p| parse_digits(p, 2))?;
    let day = parts.next().map_or(Some(1), |p| parse_digits(p, 2))?;
    if parts.next().is_some() {
        return None;
    }
    NaiveDate::from_ymd_opt(year, month, day)
}

fn parse_time(s: &str) -> Option<NaiveTime> {
    let (hms, fraction) = s.split_once('.').map_or((s, None), |(a, b)| (a, Some(b)));
    let mut parts = hms.split(':');
    let hour = parse_digits(parts.next()?, 2)?;
    let minute = parse_digits(parts.next()?, 2)?;
    let second = parts.next().map_or(Some(0), |p| parse_digits(p, 2))?;
    if parts.next().is_some() {
        return None;
    }
    let millis = match fraction {
        Some(f) if !f.is_empty() && f.bytes().all(|b| b.is_ascii_digit()) => {
            format!("{f:0<3}")[..3].parse().ok()?
        }
        Some(_) => return None,
        None => 0,
    };
    NaiveTime::from_hms_milli_opt(hour, minute, second, millis)
}

/// Splits a trailing `Z` or `±HH:MM` off the time.
fn split_offset(s: &str) -> Option<(&str, Option<FixedOffset>)> {
    if let Some(time) = s.strip_suffix(['Z', 'z']) {
        return Some((time, FixedOffset::east_opt(0)));
    }
    let Some(i) = s.rfind(['+', '-']) else {
        return Some((s, None));
    };
    let (time, offset) = s.split_at(i);
    let sign = if offset.starts_with('-') { -1 } else { 1 };
    let digits = offset[1..].replace(':', "");
    let hours: i32 = parse_digits(digits.get(..2)?, 2)?;
    let minutes: i32 = parse_digits(digits.get(2..)?, 2)?;
    Some((
        time,
        FixedOffset::east_opt(sign * (hours * 3600 + minutes * 60)),
    ))
}

fn parse_digits<T: std::str::FromStr>(s: &str, width: usize) -> Option<T> {
    (s.len() == width && s.bytes().all(|b| b.is_ascii_digit()))
        .then(|| s.parse().ok())
        .flatten()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_utc_and_offset_stamps() {
        assert_eq!(parse_ms("2026-05-25T10:07:45Z"), Some(1_779_703_665_000.0));
        assert_eq!(
            parse_ms("2026-05-25T10:07:45.5Z"),
            Some(1_779_703_665_500.0)
        );
        assert_eq!(
            parse_ms("2026-05-25T12:07:45+02:00"),
            Some(1_779_703_665_000.0)
        );
        assert_eq!(parse_ms("2026-05-25"), Some(1_779_667_200_000.0));
    }

    #[test]
    fn a_stamp_without_an_offset_is_local_time() {
        let local = Local
            .from_local_datetime(
                &NaiveDate::from_ymd_opt(2026, 4, 8)
                    .unwrap()
                    .and_hms_opt(16, 37, 59)
                    .unwrap(),
            )
            .earliest()
            .unwrap();
        assert_eq!(
            parse_ms("2026-04-08T16:37:59"),
            Some(local.timestamp_millis() as f64)
        );
    }

    #[test]
    fn rejects_what_is_not_a_stamp() {
        assert_eq!(parse_ms("not-a-date"), None);
        assert_eq!(parse_ms(""), None);
        assert_eq!(parse_ms("2026-13-01"), None);
    }
}
