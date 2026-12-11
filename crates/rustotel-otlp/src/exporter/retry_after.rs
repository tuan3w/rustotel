// Portions derived from opentelemetry-python (Apache-2.0), modified: ported to Rust.
//! `_extract_retry_after` of `opentelemetry-exporter-otlp-common` (`http.py`): the `Retry-After`
//! header (RFC 7231) as a delay in seconds.
//!
//! The delay-seconds form is Python's `float()`; the HTTP-date form is
//! `email.utils.parsedate_to_datetime`, whose lenient `_parsedate_tz` (RFC 1123, RFC 850, asctime
//! and a few other spellings) is ported as is.

use crate::config::parse_py_float;

const MONTHS: [&str; 24] = [
    "jan",
    "feb",
    "mar",
    "apr",
    "may",
    "jun",
    "jul",
    "aug",
    "sep",
    "oct",
    "nov",
    "dec",
    "january",
    "february",
    "march",
    "april",
    "may",
    "june",
    "july",
    "august",
    "september",
    "october",
    "november",
    "december",
];
const DAYS: [&str; 7] = ["mon", "tue", "wed", "thu", "fri", "sat", "sun"];
/// `_timezones`, in the `hhmm` notation of the numeric offsets.
const ZONES: [(&str, i64); 14] = [
    ("UT", 0),
    ("UTC", 0),
    ("GMT", 0),
    ("Z", 0),
    ("AST", -400),
    ("ADT", -300),
    ("EST", -500),
    ("EDT", -400),
    ("CST", -600),
    ("CDT", -500),
    ("MST", -700),
    ("MDT", -600),
    ("PST", -800),
    ("PDT", -700),
];

/// The seconds to wait according to `header`, `None` when it is neither a finite number of
/// seconds nor an HTTP-date. `unix_now` is `time.time()`.
pub(super) fn extract_retry_after(header: &str, unix_now: f64) -> Option<f64> {
    let value = header.trim();
    if let Some(seconds) = parse_py_float(value) {
        return seconds.is_finite().then(|| seconds.max(0.0));
    }
    http_date_timestamp(value).map(|at| (at - unix_now).max(0.0))
}

/// `int(s)` for the ASCII spellings: optional sign, digits with single underscores between.
fn parse_py_int(s: &str) -> Option<i64> {
    let digits = s.strip_prefix(['+', '-']).unwrap_or(s);
    let well_formed = !digits.is_empty()
        && !digits.starts_with('_')
        && !digits.ends_with('_')
        && !digits.contains("__")
        && digits.bytes().all(|b| b.is_ascii_digit() || b == b'_');
    if !well_formed {
        return None;
    }
    let value: i64 = digits.replace('_', "").parse().ok()?;
    Some(if s.starts_with('-') { -value } else { value })
}

/// The fields `_parsedate_tz` returns that `parsedate_to_datetime` uses.
struct DateTz {
    year: i64,
    month: i64,
    day: i64,
    hour: i64,
    minute: i64,
    second: i64,
    /// Offset in seconds; `None` for no zone information (or `-0000`).
    zone: Option<i64>,
}

fn zone_offset(name: &str) -> Option<i64> {
    ZONES
        .iter()
        .find(|(zone, _)| *zone == name)
        .map(|&(_, offset)| offset)
}

/// `email._parseaddr._parsedate_tz`.
fn parse_date_tz(data: &str) -> Option<DateTz> {
    let mut data: Vec<String> = data.split_whitespace().map(str::to_owned).collect();
    let first = data.first()?;
    if first.ends_with(',') || DAYS.contains(&first.to_lowercase().as_str()) {
        data.remove(0);
    } else if let Some(comma) = first.rfind(',') {
        data[0] = first[comma + 1..].to_owned();
    }
    if data.len() == 3 {
        let stuff: Vec<String> = data[0].split('-').map(str::to_owned).collect();
        if stuff.len() == 3 {
            data.splice(0..1, stuff);
        }
    }
    if data.len() == 4 {
        let last = data[3].clone();
        match last.find('+').or_else(|| last.find('-')) {
            Some(i) if i > 0 => {
                data.truncate(3);
                data.push(last[..i].to_owned());
                data.push(last[i..].to_owned());
            }
            _ => data.push(String::new()),
        }
    }
    if data.len() < 5 {
        return None;
    }
    data.truncate(5);
    let mut fields = data.into_iter();
    let (mut dd, mut mm, mut yy, mut tm, mut tz) = (
        fields.next()?,
        fields.next()?.to_lowercase(),
        fields.next()?,
        fields.next()?,
        fields.next()?,
    );
    if dd.is_empty() || mm.is_empty() || yy.is_empty() {
        return None;
    }
    if !MONTHS.contains(&mm.as_str()) {
        let name = dd.to_lowercase();
        dd = mm;
        mm = name;
        if !MONTHS.contains(&mm.as_str()) {
            return None;
        }
    }
    let position = MONTHS.iter().position(|month| *month == mm)? as i64 + 1;
    let month = if position > 12 {
        position - 12
    } else {
        position
    };
    if dd.ends_with(',') {
        dd.pop();
    }
    if yy.find(':').is_some_and(|i| i > 0) {
        std::mem::swap(&mut yy, &mut tm);
    }
    if yy.ends_with(',') {
        yy.pop();
        if yy.is_empty() {
            return None;
        }
    }
    if !yy.chars().next().is_some_and(|c| c.is_ascii_digit()) {
        std::mem::swap(&mut yy, &mut tz);
    }
    if tm.ends_with(',') {
        tm.pop();
    }
    let parts: Vec<&str> = tm.split(':').collect();
    let (hour, minute, second) = match parts.as_slice() {
        [hour, minute] => (*hour, *minute, "0"),
        [hour, minute, second] => (*hour, *minute, *second),
        [dotted] if dotted.contains('.') => {
            match dotted.split('.').collect::<Vec<_>>().as_slice() {
                [hour, minute] => (*hour, *minute, "0"),
                [hour, minute, second] => (*hour, *minute, *second),
                _ => return None,
            }
        }
        _ => return None,
    };
    let mut year = parse_py_int(&yy)?;
    let day = parse_py_int(&dd)?;
    let (hour, minute, second) = (
        parse_py_int(hour)?,
        parse_py_int(minute)?,
        parse_py_int(second)?,
    );
    if year < 100 {
        year += if year > 68 { 1900 } else { 2000 };
    }
    let tz = tz.to_uppercase();
    let mut offset = match zone_offset(&tz) {
        Some(offset) => Some(offset),
        None => match parse_py_int(&tz) {
            Some(0) if tz.starts_with('-') => None,
            other => other,
        },
    };
    if let Some(hhmm) = offset.filter(|offset| *offset != 0) {
        let sign = hhmm.signum();
        let hhmm = hhmm.abs();
        offset = Some(sign * ((hhmm / 100) * 3600 + (hhmm % 100) * 60));
    }
    Some(DateTz {
        year,
        month,
        day,
        hour,
        minute,
        second,
        zone: offset,
    })
}

fn days_in_month(year: i64, month: i64) -> i64 {
    match month {
        2 if year % 4 == 0 && (year % 100 != 0 || year % 400 == 0) => 29,
        2 => 28,
        4 | 6 | 9 | 11 => 30,
        _ => 31,
    }
}

/// Days from 1970-01-01 to the proleptic Gregorian date.
fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let year = if month <= 2 { year - 1 } else { year };
    let era = year.div_euclid(400);
    let year_of_era = year.rem_euclid(400);
    let day_of_year = (153 * ((month + 9) % 12) + 2) / 5 + day - 1;
    let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
    era * 146_097 + day_of_era - 719_468
}

/// `parsedate_to_datetime(value).timestamp()`, a datetime without a zone being UTC; `None` where
/// Python raises `ValueError` (no date, or fields `datetime`/`timezone` reject).
fn http_date_timestamp(value: &str) -> Option<f64> {
    let date = parse_date_tz(value)?;
    let valid = (1..=9999).contains(&date.year)
        && (1..=days_in_month(date.year, date.month)).contains(&date.day)
        && (0..24).contains(&date.hour)
        && (0..60).contains(&date.minute)
        && (0..60).contains(&date.second)
        && date.zone.is_none_or(|zone| zone.abs() < 24 * 3600);
    if !valid {
        return None;
    }
    let seconds = days_from_civil(date.year, date.month, date.day) * 86_400
        + date.hour * 3600
        + date.minute * 60
        + date.second
        - date.zone.unwrap_or(0);
    Some(seconds as f64)
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOW: f64 = 1_700_000_000.0;

    #[test]
    fn delay_seconds_follow_python_float() {
        // ported from test_http_client.py::TestOTLPHTTPClient::test_extract_retry_after_edge_cases
        for (value, expected) in [
            ("5", Some(5.0)),
            ("  7  ", Some(7.0)),
            ("-3", Some(0.0)),
            ("nan", None),
            ("inf", None),
            ("garbage", None),
            ("1_0", Some(10.0)),
            ("2.5", Some(2.5)),
            ("1e1", Some(10.0)),
            ("-inf", None),
            ("", None),
        ] {
            assert_eq!(extract_retry_after(value, NOW), expected, "{value:?}");
        }
    }

    /// The expected values come from `parsedate_to_datetime(v)` of Python 3.12 (a date without a
    /// zone is UTC), `None` where it raises or returns nothing.
    #[test]
    fn http_dates_match_parsedate_to_datetime() {
        const OCT_21_2015: f64 = 1_445_412_480.0;
        const NOV_6_1994: f64 = 784_111_777.0;
        let cases = [
            ("Wed, 21 Oct 2015 07:28:00 GMT", Some(OCT_21_2015)),
            ("Wed, 21 Oct 2015 07:28:00 +0000", Some(OCT_21_2015)),
            ("Wed, 21 Oct 2015 07:28:00 -0000", Some(OCT_21_2015)),
            ("Wed, 21 Oct 2015 07:28:00", Some(OCT_21_2015)),
            ("Wed, 21 Oct 2015 07:28 GMT", Some(OCT_21_2015)),
            ("Wed, 21 Oct 2015 09:28:00 +0200", Some(OCT_21_2015)),
            ("Wed, 21 Oct 2015 02:58:00 -0430", Some(OCT_21_2015)),
            ("Wed, 21 Oct 2015 02:28:00 EST", Some(OCT_21_2015)),
            ("Wed, 21 Oct 2015 07:28:00 PST", Some(1_445_441_280.0)),
            ("Wed, 21 Oct 2015 07:28:00 +05:30", Some(OCT_21_2015)),
            ("Wed, 21 Oct 2015 07:28:00 UTC+1", Some(OCT_21_2015)),
            ("21 Oct 2015 07:28:00 -0100", Some(1_445_416_080.0)),
            ("Wed,21 Oct 2015 07:28:00 GMT", Some(OCT_21_2015)),
            ("21 Oct 2015 07:28:00 GMT", Some(OCT_21_2015)),
            ("Wed 21 Oct 2015 07:28:00 GMT", Some(OCT_21_2015)),
            ("Wednesday, 21-Oct-15 07:28:00 GMT", Some(OCT_21_2015)),
            ("Wed, 21-Oct-2015 07:28:00 GMT", Some(OCT_21_2015)),
            ("Oct 21 2015 07:28:00 GMT", Some(OCT_21_2015)),
            ("Wed Oct 21 07:28:00 2015", Some(OCT_21_2015)),
            ("Wed, 21 October 2015 07:28:00 GMT", Some(OCT_21_2015)),
            ("wed, 21 oct 2015 07:28:00 gmt", Some(OCT_21_2015)),
            ("Wed, 21 Oct 15 07:28:00 GMT", Some(OCT_21_2015)),
            ("Wed, 21 Oct 2015 07.28.00 GMT", Some(OCT_21_2015)),
            ("Sun Nov  6 08:49:37 1994", Some(NOV_6_1994)),
            ("Sunday, 06-Nov-94 08:49:37 GMT", Some(NOV_6_1994)),
            ("Sun, 06 Nov 1994 08:49:37 GMT", Some(NOV_6_1994)),
            ("6 Nov 1994 08:49:37 GMT", Some(NOV_6_1994)),
            ("Thu, 01 Jan 1970 00:00:00 GMT", Some(0.0)),
            ("Mon, 29 Feb 2016 00:00:00 GMT", Some(1_456_704_000.0)),
            ("Wed, 21 Oct 0000 07:28:00 GMT", Some(972_113_280.0)),
            ("1 Jan 1 00:00:00 GMT", Some(978_307_200.0)),
            ("31 Dec 9999 23:59:59 GMT", Some(253_402_300_799.0)),
            ("Mon, 29 Feb 2015 00:00:00 GMT", None),
            ("Wed, 31 Apr 2015 07:28:00 GMT", None),
            ("Wed, 32 Oct 2015 07:28:00 GMT", None),
            ("Wed, 21 Oct 2015 24:00:00 GMT", None),
            ("Wed, 21 Oct 2015 07:60:00 GMT", None),
            ("Wed, 21 Oct 2015 07:28:60 GMT", None),
            ("Wed, 21 Oct 2015 07:28:00 +2400", None),
            ("Wed, 21 Foo 2015 07:28:00 GMT", None),
            ("Wed, 21 Oct 2015", None),
            ("1,Jan 2000 00:00:00 GMT", None),
            ("not-a-date", None),
            ("5, 6", None),
            ("   ", None),
        ];
        for (value, expected) in cases {
            assert_eq!(http_date_timestamp(value), expected, "{value:?}");
        }
    }

    #[test]
    fn a_date_is_a_delay_from_now_never_negative() {
        // 1_700_000_000 is Tue, 14 Nov 2023 22:13:20 GMT
        assert_eq!(
            extract_retry_after("Tue, 14 Nov 2023 22:13:50 GMT", NOW),
            Some(30.0)
        );
        assert_eq!(
            extract_retry_after("Tue, 14 Nov 2023 22:12:50 GMT", NOW),
            Some(0.0)
        );
    }
}
