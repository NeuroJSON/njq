// Copyright (c) 2026 Qianqian Fang. All rights reserved.
// Dual-licensed under BSD-3-Clause or GPL-3.0-or-later; see LICENSE_BSD.txt and LICENSE_GPLv3.txt.

//! Dates: jq's broken-down time `[year, month0, mday, hours, minutes,
//! seconds, wday, yday]`, `gmtime`, `mktime`, `strftime`, `strptime`, in
//! UTC; `localtime` and `strflocaltime` use the zone `TZ` names (see `tz`).

use jdai::Value;

use crate::val::*;

const MONTHS: [&str; 12] = [
    "January",
    "February",
    "March",
    "April",
    "May",
    "June",
    "July",
    "August",
    "September",
    "October",
    "November",
    "December",
];
const DAYS: [&str; 7] = [
    "Sunday",
    "Monday",
    "Tuesday",
    "Wednesday",
    "Thursday",
    "Friday",
    "Saturday",
];

/// Days since 1970-01-01 of a civil date (month 1..12).
pub fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = (m + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146097 + doe - 719468
}

/// The civil date (y, month 1..12, d) of a day count since 1970-01-01.
pub fn civil_from_days(z: i64) -> (i64, i64, i64) {
    let z = z + 719468;
    let era = z.div_euclid(146097);
    let doe = z - era * 146097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    (if m <= 2 { y + 1 } else { y }, m, d)
}

#[derive(Clone, Copy, Default)]
struct Tm {
    year: i64,
    mon: i64, // 0..11
    mday: i64,
    hour: i64,
    min: i64,
    sec: f64,
    wday: i64,
    yday: i64,
}

impl Tm {
    fn from_epoch(t: f64) -> Tm {
        let secs = t.floor();
        let frac = t - secs;
        let secs = secs as i64;
        let days = secs.div_euclid(86400);
        let rem = secs.rem_euclid(86400);
        let (y, m, d) = civil_from_days(days);
        Tm {
            year: y,
            mon: m - 1,
            mday: d,
            hour: rem / 3600,
            min: rem % 3600 / 60,
            sec: (rem % 60) as f64 + frac,
            wday: (days + 4).rem_euclid(7),
            yday: days - days_from_civil(y, 1, 1),
        }
    }

    fn fill(&mut self) {
        let days = days_from_civil(self.year, self.mon + 1, self.mday);
        self.wday = (days + 4).rem_euclid(7);
        self.yday = days - days_from_civil(self.year, 1, 1);
    }

    fn epoch(&self) -> f64 {
        let days = days_from_civil(self.year, self.mon + 1, self.mday);
        (days * 86400 + self.hour * 3600 + self.min * 60) as f64 + self.sec.floor()
    }

    fn to_value(self) -> Value {
        list(vec![
            num(self.year as f64),
            num(self.mon as f64),
            num(self.mday as f64),
            num(self.hour as f64),
            num(self.min as f64),
            num(self.sec),
            num(self.wday as f64),
            num(self.yday as f64),
        ])
    }

    fn from_value(v: &Value, who: &str) -> Res<Tm> {
        let Some(xs) = try_items(v)? else {
            return Err(Exn::msg(format!("{who} requires array inputs")));
        };
        // each field is a C int in jq's struct tm, a missing one 0 there: the
        // year counts from 1900
        let mut f = [0i64; 8];
        f[0] = 1900;
        for (i, x) in xs.iter().take(8).enumerate() {
            let base = if i == 0 { 1900.0 } else { 0.0 };
            f[i] = as_f64(x)
                .filter(|f| !f.is_nan())
                .ok_or_else(|| Exn::msg(format!("{who} requires parsed datetime inputs")))?
                .clamp(i32::MIN as f64, i32::MAX as f64 + base) as i64;
        }
        // fields out of range carry into the next (the 45th of a month), and
        // the day of the week and year follow from the date, as timegm() has it
        let days = days_from_civil(f[0] + f[1].div_euclid(12), f[1].rem_euclid(12) + 1, 1);
        let secs = f[3] * 3600 + f[4] * 60 + f[5];
        let days = days + f[2] - 1 + secs.div_euclid(86400);
        let secs = secs.rem_euclid(86400);
        let (year, mon, mday) = civil_from_days(days);
        let mut tm = Tm {
            year,
            mon: mon - 1,
            mday,
            hour: secs / 3600,
            min: secs % 3600 / 60,
            sec: (secs % 60) as f64,
            wday: 0,
            yday: 0,
        };
        tm.fill();
        Ok(tm)
    }
}

/// `gmtime`
pub fn gmtime(v: &Value) -> Res {
    let t = as_f64(v).ok_or_else(|| Exn::msg("gmtime() requires numeric inputs"))?;
    Ok(Tm::from_epoch(t).to_value())
}

/// `mktime`
pub fn mktime(v: &Value) -> Res {
    if !matches!(v, Value::Array(_) | Value::Nd(_)) {
        return Err(Exn::msg("mktime requires array inputs"));
    }
    Ok(num(Tm::from_value(v, "mktime")?.epoch()))
}

/// `localtime`: the broken-down time in the local zone.
pub fn localtime(v: &Value) -> Res {
    let t = as_f64(v).ok_or_else(|| Exn::msg("localtime() requires numeric inputs"))?;
    let (off, _) = crate::tz::local().at(t.floor() as i64);
    Ok(Tm::from_epoch(t + off as f64).to_value())
}

/// The zone a broken-down time is written in: seconds east, abbreviation.
type Zn<'a> = (i64, &'a str);

/// Universal time, under the name timegm() gives it (jq 1.8).
const UTC: Zn = (0, "GMT");

/// A time as broken-down time in a zone: a number is shifted into it, and a
/// broken-down time is taken as already in it.
fn tm_of<'a>(v: &Value, who: &str, local: bool) -> Res<(Tm, Zn<'a>)> {
    let z = crate::tz::local();
    match v {
        Value::Number(_) | Value::BigNum(_) => {
            let t = as_f64(v).unwrap();
            let zn = if local { z.at(t.floor() as i64) } else { UTC };
            Ok((Tm::from_epoch(t + zn.0 as f64), zn))
        }
        Value::Array(_) | Value::Nd(_) => {
            let tm = Tm::from_value(v, who)?;
            let zn = if local {
                // the offset in force at that wall time
                let w = tm.epoch() as i64;
                z.at(w - z.at(w).0)
            } else {
                UTC
            };
            Ok((tm, zn))
        }
        _ => Err(Exn::msg(format!("{who} requires parsed datetime inputs"))),
    }
}

fn fmt_tm(tm: &Tm, f: &str, zn: Zn) -> String {
    let mut out = String::new();
    let mut it = f.chars();
    while let Some(c) = it.next() {
        if c != '%' {
            out.push(c);
            continue;
        }
        let Some(d) = it.next() else {
            out.push('%');
            break;
        };
        let h12 = if tm.hour % 12 == 0 { 12 } else { tm.hour % 12 };
        let s = match d {
            'Y' => tm.year.to_string(),
            'C' => format!("{:02}", tm.year / 100),
            'y' => format!("{:02}", tm.year.rem_euclid(100)),
            'm' => format!("{:02}", tm.mon + 1),
            'd' => format!("{:02}", tm.mday),
            'e' => format!("{:2}", tm.mday),
            'H' => format!("{:02}", tm.hour),
            'k' => format!("{:2}", tm.hour),
            'I' => format!("{h12:02}"),
            'l' => format!("{h12:2}"),
            'M' => format!("{:02}", tm.min),
            'S' => format!("{:02}", tm.sec.floor() as i64),
            'j' => format!("{:03}", tm.yday + 1),
            'Z' => zn.1.into(),
            'z' => {
                let a = zn.0.abs();
                let sign = if zn.0 < 0 { '-' } else { '+' };
                format!("{sign}{:02}{:02}", a / 3600, a % 3600 / 60)
            }
            'a' => DAYS[tm.wday.rem_euclid(7) as usize][..3].into(),
            'A' => DAYS[tm.wday.rem_euclid(7) as usize].into(),
            'b' | 'h' => MONTHS[tm.mon.rem_euclid(12) as usize][..3].into(),
            'B' => MONTHS[tm.mon.rem_euclid(12) as usize].into(),
            'p' => if tm.hour < 12 { "AM" } else { "PM" }.into(),
            'c' => fmt_tm(tm, "%a %b %e %H:%M:%S %Y", zn),
            'D' | 'x' => fmt_tm(tm, "%m/%d/%y", zn),
            'F' => fmt_tm(tm, "%Y-%m-%d", zn),
            'T' | 'X' => fmt_tm(tm, "%H:%M:%S", zn),
            'R' => fmt_tm(tm, "%H:%M", zn),
            'r' => fmt_tm(tm, "%I:%M:%S %p", zn),
            's' => format!("{}", tm.epoch() as i64 - zn.0),
            'u' => format!("{}", if tm.wday == 0 { 7 } else { tm.wday }),
            'w' => format!("{}", tm.wday),
            'n' => "\n".into(),
            't' => "\t".into(),
            '%' => "%".into(),
            o => format!("%{o}"),
        };
        out.push_str(&s);
    }
    out
}

fn strftime_as(v: &Value, f: &Value, who: &str, local: bool) -> Res {
    let Some(f) = str_of(f) else {
        return Err(Exn::msg(format!("{who} requires a string format")));
    };
    let (tm, zn) = tm_of(v, who, local)?;
    Ok(Value::string(fmt_tm(&tm, &f, zn)))
}

/// `strftime(fmt)`
pub fn strftime(v: &Value, f: &Value) -> Res {
    strftime_as(v, f, "strftime/1", false)
}

/// `strflocaltime(fmt)`, in the local zone
pub fn strflocaltime(v: &Value, f: &Value) -> Res {
    strftime_as(v, f, "strflocaltime/1", true)
}

fn take_num(s: &[u8], i: &mut usize, max: usize) -> Option<i64> {
    let st = *i;
    let neg = s.get(*i) == Some(&b'-') || s.get(*i) == Some(&b'+');
    if neg {
        *i += 1;
    }
    while *i < s.len() && *i - st < max + neg as usize && s[*i].is_ascii_digit() {
        *i += 1;
    }
    let t = std::str::from_utf8(&s[st..*i]).ok()?;
    if t.is_empty() || t == "-" || t == "+" {
        return None;
    }
    t.parse().ok()
}

fn take_name(s: &[u8], i: &mut usize, names: &[&str]) -> Option<i64> {
    let rest = std::str::from_utf8(&s[*i..]).ok()?.to_ascii_lowercase();
    for (k, n) in names.iter().enumerate() {
        let full = n.to_ascii_lowercase();
        if rest.starts_with(&full) {
            *i += full.len();
            return Some(k as i64);
        }
        if rest.starts_with(&full[..3]) {
            *i += 3;
            return Some(k as i64);
        }
    }
    None
}

fn parse_tm(s: &str, f: &str) -> Option<Tm> {
    let (s, fb) = (s.as_bytes(), f.as_bytes());
    // glibc fills a zeroed tm: a day not given stays 0 (jq writes "-00")
    let mut tm = Tm {
        year: 1900,
        ..Default::default()
    };
    let (mut have_md, mut have_yday) = (false, false);
    // a number in the range glibc's strptime takes
    let num = |s: &[u8], i: &mut usize, w: usize, lo: i64, hi: i64| -> Option<i64> {
        let v = take_num(s, i, w)?;
        (lo..=hi).contains(&v).then_some(v)
    };
    let mut i = 0;
    let mut k = 0;
    let mut pm: Option<bool> = None;
    let mut epoch: Option<i64> = None;
    while k < fb.len() {
        let c = fb[k];
        if c.is_ascii_whitespace() {
            while i < s.len() && s[i].is_ascii_whitespace() {
                i += 1;
            }
            k += 1;
            continue;
        }
        if c != b'%' {
            if s.get(i) != Some(&c) {
                return None;
            }
            i += 1;
            k += 1;
            continue;
        }
        k += 1;
        let d = *fb.get(k)?;
        k += 1;
        match d {
            b'Y' => tm.year = take_num(s, &mut i, 4)?,
            b'm' => {
                tm.mon = num(s, &mut i, 2, 1, 12)? - 1;
                have_md = true;
            }
            b'd' | b'e' => {
                while s.get(i) == Some(&b' ') {
                    i += 1;
                }
                tm.mday = num(s, &mut i, 2, 1, 31)?;
                have_md = true;
            }
            b'H' | b'k' => tm.hour = num(s, &mut i, 2, 0, 23)?,
            b'I' | b'l' => tm.hour = num(s, &mut i, 2, 1, 12)? % 12,
            b'M' => tm.min = num(s, &mut i, 2, 0, 59)?,
            b'S' => tm.sec = num(s, &mut i, 2, 0, 61)? as f64,
            b'j' => {
                tm.yday = num(s, &mut i, 3, 1, 366)? - 1;
                have_yday = true;
            }
            b'R' | b'r' => {
                tm.hour = if d == b'R' {
                    num(s, &mut i, 2, 0, 23)?
                } else {
                    num(s, &mut i, 2, 1, 12)? % 12
                };
                (s.get(i) == Some(&b':')).then_some(())?;
                i += 1;
                tm.min = num(s, &mut i, 2, 0, 59)?;
                if d == b'r' {
                    (s.get(i) == Some(&b':')).then_some(())?;
                    i += 1;
                    tm.sec = num(s, &mut i, 2, 0, 61)? as f64;
                    while s.get(i) == Some(&b' ') {
                        i += 1;
                    }
                    let r = std::str::from_utf8(&s[i..]).ok()?.to_ascii_uppercase();
                    pm = Some(match () {
                        _ if r.starts_with("PM") => true,
                        _ if r.starts_with("AM") => false,
                        _ => return None,
                    });
                    i += 2;
                }
            }
            b'y' => {
                let y = take_num(s, &mut i, 2)?;
                tm.year = if y < 69 { 2000 + y } else { 1900 + y };
            }
            b'b' | b'B' | b'h' => {
                tm.mon = take_name(s, &mut i, &MONTHS)?;
                have_md = true;
            }
            b'a' | b'A' => {
                take_name(s, &mut i, &DAYS)?;
            }
            b'p' => {
                let r = std::str::from_utf8(&s[i..]).ok()?.to_ascii_uppercase();
                pm = Some(if r.starts_with("PM") {
                    true
                } else if r.starts_with("AM") {
                    false
                } else {
                    return None;
                });
                i += 2;
            }
            b'Z' => {
                while i < s.len() && s[i].is_ascii_alphabetic() {
                    i += 1;
                }
            }
            b'z' => {
                if s.get(i) == Some(&b'Z') {
                    i += 1;
                } else {
                    let sign = match s.get(i)? {
                        b'+' => 1,
                        b'-' => -1,
                        _ => return None,
                    };
                    i += 1;
                    let hh = take_num(s, &mut i, 2)?;
                    if s.get(i) == Some(&b':') {
                        i += 1;
                    }
                    let mm = take_num(s, &mut i, 2)?;
                    // glibc's strptime records the offset but does not apply it
                    let _ = sign * (hh * 60 + mm);
                }
            }
            b's' => epoch = Some(take_num(s, &mut i, 20)?),
            b'T' => {
                tm.hour = num(s, &mut i, 2, 0, 23)?;
                (s.get(i) == Some(&b':')).then_some(())?;
                i += 1;
                tm.min = num(s, &mut i, 2, 0, 59)?;
                (s.get(i) == Some(&b':')).then_some(())?;
                i += 1;
                tm.sec = num(s, &mut i, 2, 0, 61)? as f64;
            }
            b'F' => {
                tm.year = take_num(s, &mut i, 4)?;
                (s.get(i) == Some(&b'-')).then_some(())?;
                i += 1;
                tm.mon = num(s, &mut i, 2, 1, 12)? - 1;
                (s.get(i) == Some(&b'-')).then_some(())?;
                i += 1;
                tm.mday = num(s, &mut i, 2, 1, 31)?;
                have_md = true;
            }
            b'D' => {
                tm.mon = num(s, &mut i, 2, 1, 12)? - 1;
                (s.get(i) == Some(&b'/')).then_some(())?;
                i += 1;
                tm.mday = num(s, &mut i, 2, 1, 31)?;
                have_md = true;
                (s.get(i) == Some(&b'/')).then_some(())?;
                i += 1;
                let y = take_num(s, &mut i, 2)?;
                tm.year = if y < 69 { 2000 + y } else { 1900 + y };
            }
            b'%' => {
                if s.get(i) != Some(&b'%') {
                    return None;
                }
                i += 1;
            }
            b'n' | b't' => {
                while i < s.len() && s[i].is_ascii_whitespace() {
                    i += 1;
                }
            }
            _ => return None,
        }
    }
    if i != s.len() {
        return None;
    }
    if let Some(p) = pm {
        if p {
            tm.hour += 12;
        }
    }
    if let Some(e) = epoch {
        return Some(Tm::from_epoch(e as f64));
    }
    if have_yday && !have_md {
        // glibc: a day of the year alone gives the month and day
        let (_, m, d) = civil_from_days(days_from_civil(tm.year, 1, 1) + tm.yday);
        tm.mon = m - 1;
        tm.mday = d;
    }
    tm.fill();
    Some(tm)
}

/// `strptime(fmt)`
pub fn strptime(v: &Value, f: &Value) -> Res {
    let (Some(st), Some(fs)) = (str_of(v), str_of(f)) else {
        return Err(Exn::msg("strptime/1 requires string inputs and arguments"));
    };
    match parse_tm(&st, &fs) {
        Some(tm) => Ok(tm.to_value()),
        None => Err(Exn::msg(format!(
            "date \"{st}\" does not match format \"{fs}\""
        ))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fmt::dump_compact;

    #[test]
    fn roundtrip() {
        let t = gmtime(&num(1425599621.0)).unwrap();
        assert_eq!(dump_compact(&t), "[2015,2,5,23,53,41,4,63]");
        assert_eq!(dump_compact(&mktime(&t).unwrap()), "1425599621");
        let p = strptime(&s("2015-03-05T23:51:47Z"), &s("%Y-%m-%dT%H:%M:%SZ")).unwrap();
        assert_eq!(dump_compact(&p), "[2015,2,5,23,51,47,4,63]");
        assert_eq!(
            dump_compact(&strftime(&num(1425599621.0), &s("%A, %B %d, %Y")).unwrap()),
            "\"Thursday, March 05, 2015\""
        );
    }
}
