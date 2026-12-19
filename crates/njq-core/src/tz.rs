// Copyright (c) 2026 Qianqian Fang. All rights reserved.
// Dual-licensed under BSD-3-Clause or GPL-3.0-or-later; see LICENSE_BSD.txt and LICENSE_GPLv3.txt.

//! The local time zone, for `localtime` and `strflocaltime`: `TZ` as the C
//! library reads it (a zoneinfo name, `:name`, a file path, or a POSIX rule
//! such as `EST5EDT,M3.2.0,M11.1.0`), else `/etc/localtime`, else UTC. Zone
//! files are TZif (RFC 8536), read without the C library.

use std::sync::OnceLock;

use crate::date::days_from_civil;

/// One local-time type: seconds east of UTC, and its abbreviation.
#[derive(Clone, Debug, PartialEq)]
struct Kind {
    off: i64,
    dst: bool,
    abbr: String,
}

/// A POSIX TZ rule: standard time, and daylight time with its two changes.
#[derive(Clone, Debug, PartialEq)]
struct Rule {
    std: Kind,
    dst: Option<(Kind, Change, Change)>,
}

/// When daylight time starts or ends: a day of the year, and seconds after
/// local midnight.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Day {
    /// `Jn`: day 1..365, February 29 never counted
    Julian(i64),
    /// `n`: day 0..365, February 29 counted
    Zero(i64),
    /// `Mm.w.d`: day `d` (0 = Sunday) of week `w` (5 = last) of month `m`
    Month(i64, i64, i64),
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct Change {
    day: Day,
    secs: i64,
}

/// A time zone: transitions from a zone file, then a rule for later times.
#[derive(Clone, Debug, Default)]
pub struct Zone {
    at: Vec<i64>,
    which: Vec<usize>,
    kinds: Vec<Kind>,
    rule: Option<Rule>,
}

/// The zone `TZ` names, read once.
pub fn local() -> &'static Zone {
    static Z: OnceLock<Zone> = OnceLock::new();
    Z.get_or_init(|| Zone::from_env(std::env::var("TZ").ok().as_deref()))
}

impl Zone {
    fn utc() -> Zone {
        Zone {
            rule: Some(Rule {
                std: Kind {
                    off: 0,
                    dst: false,
                    abbr: "UTC".into(),
                },
                dst: None,
            }),
            ..Default::default()
        }
    }

    /// The zone a `TZ` value names (None: `TZ` unset).
    pub fn from_env(tz: Option<&str>) -> Zone {
        let read = |p: &str| std::fs::read(p).ok().and_then(|b| Zone::from_tzif(&b));
        match tz {
            None => read("/etc/localtime").unwrap_or_else(Zone::utc),
            Some("") => Zone::utc(),
            Some(t) => {
                let name = t.strip_prefix(':').unwrap_or(t);
                if name.starts_with('/') {
                    return read(name).unwrap_or_else(Zone::utc);
                }
                if !name.split('/').any(|p| p == ".." || p.is_empty()) {
                    for dir in [
                        "/usr/share/zoneinfo",
                        "/usr/lib/zoneinfo",
                        "/usr/share/lib/zoneinfo",
                    ] {
                        if let Some(z) = read(&format!("{dir}/{name}")) {
                            return z;
                        }
                    }
                }
                match parse_rule(name) {
                    Some(r) => Zone {
                        rule: Some(r),
                        ..Default::default()
                    },
                    // glibc: an unknown name is UTC, under that name
                    None => {
                        let mut z = Zone::utc();
                        if let Some(r) = z.rule.as_mut() {
                            r.std.abbr = name
                                .chars()
                                .take_while(|c| c.is_ascii_alphabetic())
                                .collect();
                            if r.std.abbr.is_empty() {
                                r.std.abbr = "UTC".into();
                            }
                        }
                        z
                    }
                }
            }
        }
    }

    /// A TZif file (version 1, or 2 and later with 64-bit times and a rule).
    pub fn from_tzif(b: &[u8]) -> Option<Zone> {
        let head = |b: &[u8]| -> Option<[usize; 6]> {
            if b.len() < 44 || &b[..4] != b"TZif" {
                return None;
            }
            let mut c = [0usize; 6];
            for (i, x) in c.iter_mut().enumerate() {
                let k = 20 + 4 * i;
                *x = u32::from_be_bytes(b[k..k + 4].try_into().ok()?) as usize;
            }
            Some(c)
        };
        let [isut, isstd, leap, timecnt, typecnt, charcnt] = head(b)?;
        let v1 = timecnt * 5 + typecnt * 6 + charcnt + leap * 8 + isstd + isut;
        let (b, wide) = if b[4] >= b'2' && b.len() >= 44 + v1 {
            (&b[44 + v1..], true)
        } else {
            (b, false)
        };
        let [isut, isstd, leap, timecnt, typecnt, charcnt] = head(b)?;
        let tsz = if wide { 8 } else { 4 };
        let mut p = 44;
        let need = timecnt * (tsz + 1) + typecnt * 6 + charcnt + leap * (tsz + 4) + isstd + isut;
        if b.len() < p + need || typecnt == 0 {
            return None;
        }

        let mut z = Zone::default();
        for i in 0..timecnt {
            let k = p + i * tsz;
            z.at.push(if wide {
                i64::from_be_bytes(b[k..k + 8].try_into().ok()?)
            } else {
                i64::from(i32::from_be_bytes(b[k..k + 4].try_into().ok()?))
            });
        }
        p += timecnt * tsz;
        for i in 0..timecnt {
            let w = b[p + i] as usize;
            if w >= typecnt {
                return None;
            }
            z.which.push(w);
        }
        p += timecnt;
        let chars = &b[p + typecnt * 6..p + typecnt * 6 + charcnt];
        for i in 0..typecnt {
            let k = p + i * 6;
            let off = i64::from(i32::from_be_bytes(b[k..k + 4].try_into().ok()?));
            let a = b[k + 5] as usize;
            let abbr = chars.get(a..).unwrap_or_default();
            let end = abbr.iter().position(|&c| c == 0).unwrap_or(abbr.len());
            z.kinds.push(Kind {
                off,
                dst: b[k + 4] != 0,
                abbr: String::from_utf8_lossy(&abbr[..end]).into_owned(),
            });
        }
        p += typecnt * 6 + charcnt + leap * (tsz + 4) + isstd + isut;

        if wide {
            // the footer: "\n" rule "\n"
            let f = &b[p..];
            if f.first() == Some(&b'\n') {
                let end = f[1..].iter().position(|&c| c == b'\n').map(|e| e + 1);
                if let Some(e) = end {
                    z.rule = std::str::from_utf8(&f[1..e]).ok().and_then(parse_rule);
                }
            }
        }
        Some(z)
    }

    /// Seconds east of UTC at `t`, and the abbreviation in use.
    pub fn at(&self, t: i64) -> (i64, &str) {
        let k = self.kind_at(t);
        (k.off, &k.abbr)
    }

    fn kind_at(&self, t: i64) -> &Kind {
        let last = self.at.last().copied();
        if let Some(r) = &self.rule {
            if last.is_none_or(|l| t >= l) {
                return r.kind_at(t);
            }
        }
        if self.at.is_empty() || t < self.at[0] {
            // before the first change: the first standard type
            return self.kinds.iter().find(|k| !k.dst).unwrap_or(&self.kinds[0]);
        }
        let i = self.at.partition_point(|&a| a <= t) - 1;
        &self.kinds[self.which[i]]
    }
}

impl Rule {
    fn kind_at(&self, t: i64) -> &Kind {
        let Some((dst, start, end)) = &self.dst else {
            return &self.std;
        };
        let year = crate::date::civil_from_days((t + self.std.off).div_euclid(86400)).0;
        // the changes happen at local wall time: standard time for the start,
        // daylight time for the end
        let s = start.local(year) - self.std.off;
        let e = end.local(year) - dst.off;
        let on = if s < e {
            t >= s && t < e
        } else {
            !(t >= e && t < s)
        };
        if on {
            dst
        } else {
            &self.std
        }
    }
}

impl Change {
    /// This change in `year`, in local seconds since the epoch.
    fn local(&self, year: i64) -> i64 {
        let jan1 = days_from_civil(year, 1, 1);
        let leap = (year % 4 == 0 && year % 100 != 0) || year % 400 == 0;
        let day = match self.day {
            Day::Julian(n) => jan1 + n - 1 + i64::from(leap && n >= 60),
            Day::Zero(n) => jan1 + n,
            Day::Month(m, w, d) => {
                let first = days_from_civil(year, m, 1);
                let wd = (first + 4).rem_euclid(7);
                let mut day = first + (d - wd).rem_euclid(7) + (w - 1) * 7;
                let next = if m == 12 {
                    days_from_civil(year + 1, 1, 1)
                } else {
                    days_from_civil(year, m + 1, 1)
                };
                while day >= next {
                    day -= 7;
                }
                day
            }
        };
        day * 86400 + self.secs
    }
}

/// A POSIX TZ rule: `std offset [dst [offset] [,start[/time],end[/time]]]`.
fn parse_rule(s: &str) -> Option<Rule> {
    let b = s.as_bytes();
    let mut i = 0;
    let std_name = name(b, &mut i)?;
    let std_off = -hms(b, &mut i)?;
    let std = Kind {
        off: std_off,
        dst: false,
        abbr: std_name,
    };
    if i == b.len() {
        return Some(Rule { std, dst: None });
    }
    let dst_name = name(b, &mut i)?;
    let dst_off = if i < b.len() && b[i] != b',' {
        -hms(b, &mut i)?
    } else {
        std_off + 3600
    };
    let (start, end) = if i == b.len() {
        // the US rule, as glibc assumes
        (
            Change {
                day: Day::Month(3, 2, 0),
                secs: 7200,
            },
            Change {
                day: Day::Month(11, 1, 0),
                secs: 7200,
            },
        )
    } else {
        if b[i] != b',' {
            return None;
        }
        i += 1;
        let a = change(b, &mut i)?;
        if i >= b.len() || b[i] != b',' {
            return None;
        }
        i += 1;
        let e = change(b, &mut i)?;
        (a, e)
    };
    if i != b.len() {
        return None;
    }
    Some(Rule {
        std,
        dst: Some((
            Kind {
                off: dst_off,
                dst: true,
                abbr: dst_name,
            },
            start,
            end,
        )),
    })
}

/// A zone abbreviation: three or more letters, or `<...>` quoted.
fn name(b: &[u8], i: &mut usize) -> Option<String> {
    let start = *i;
    if b.get(*i) == Some(&b'<') {
        let e = b[start..].iter().position(|&c| c == b'>')? + start;
        *i = e + 1;
        return Some(String::from_utf8_lossy(&b[start + 1..e]).into_owned());
    }
    while *i < b.len() && b[*i].is_ascii_alphabetic() {
        *i += 1;
    }
    (*i - start >= 3).then(|| String::from_utf8_lossy(&b[start..*i]).into_owned())
}

/// `[+-]hh[:mm[:ss]]` in seconds (hours up to 167, as in TZif rules).
fn hms(b: &[u8], i: &mut usize) -> Option<i64> {
    let neg = match b.get(*i) {
        Some(b'-') => {
            *i += 1;
            true
        }
        Some(b'+') => {
            *i += 1;
            false
        }
        _ => false,
    };
    let mut total = 0i64;
    for (k, unit) in [3600i64, 60, 1].into_iter().enumerate() {
        if k > 0 {
            if b.get(*i) != Some(&b':') {
                break;
            }
            *i += 1;
        }
        let n = digits(b, i)?;
        if n > if k == 0 { 167 } else { 59 } {
            return None;
        }
        total += n * unit;
    }
    Some(if neg { -total } else { total })
}

fn digits(b: &[u8], i: &mut usize) -> Option<i64> {
    let start = *i;
    while *i < b.len() && b[*i].is_ascii_digit() && *i - start < 4 {
        *i += 1;
    }
    std::str::from_utf8(&b[start..*i]).ok()?.parse().ok()
}

/// `Jn`, `n` or `Mm.w.d`, then an optional `/time` (default 02:00).
fn change(b: &[u8], i: &mut usize) -> Option<Change> {
    let day = match b.get(*i)? {
        b'J' => {
            *i += 1;
            let n = digits(b, i)?;
            (1..=365).contains(&n).then_some(Day::Julian(n))?
        }
        b'M' => {
            *i += 1;
            let m = digits(b, i)?;
            (b.get(*i) == Some(&b'.')).then_some(())?;
            *i += 1;
            let w = digits(b, i)?;
            (b.get(*i) == Some(&b'.')).then_some(())?;
            *i += 1;
            let d = digits(b, i)?;
            ((1..=12).contains(&m) && (1..=5).contains(&w) && d <= 6)
                .then_some(Day::Month(m, w, d))?
        }
        c if c.is_ascii_digit() => {
            let n = digits(b, i)?;
            (n <= 365).then_some(Day::Zero(n))?
        }
        _ => return None,
    };
    let secs = if b.get(*i) == Some(&b'/') {
        *i += 1;
        hms(b, i)?
    } else {
        7200
    };
    Some(Change { day, secs })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(z: &Zone, t: i64) -> (i64, String) {
        let (o, a) = z.at(t);
        (o, a.to_string())
    }

    #[test]
    fn posix_rules() {
        let ny = Zone::from_env(Some("EST5EDT,M3.2.0,M11.1.0"));
        // 2024-03-10 06:59:59Z is 01:59:59 EST; a second later, 03:00 EDT
        assert_eq!(at(&ny, 1710053999), (-18000, "EST".into()));
        assert_eq!(at(&ny, 1710054000), (-14400, "EDT".into()));
        // 2024-11-03 05:59:59Z is 01:59:59 EDT; then 01:00 EST
        assert_eq!(at(&ny, 1730613599), (-14400, "EDT".into()));
        assert_eq!(at(&ny, 1730613600), (-18000, "EST".into()));
        // southern hemisphere: daylight time spans the new year
        let syd = Zone::from_env(Some("AEST-10AEDT,M10.1.0,M4.1.0/3"));
        assert_eq!(at(&syd, 1704067200), (39600, "AEDT".into())); // 2024-01-01
        assert_eq!(at(&syd, 1719792000), (36000, "AEST".into())); // 2024-07-01
                                                                  // quoted names, no daylight time
        let z = Zone::from_env(Some("<+0530>-5:30"));
        assert_eq!(at(&z, 0), (19800, "+0530".into()));
        assert_eq!(at(&Zone::from_env(Some("")), 0), (0, "UTC".into()));
        assert!(parse_rule("EST5EDT,M3.2.0").is_none());
        assert!(parse_rule("E5").is_none());
    }

    #[test]
    fn tzif_files() {
        // a hand-made version 2 file: one change, then a rule
        let mut v2 = Vec::new();
        let head = |n_time: u32, n_type: u32, n_char: u32| {
            let mut h = b"TZif2".to_vec();
            h.extend([0u8; 15]);
            for c in [0, 0, 0, n_time, n_type, n_char] {
                h.extend(c.to_be_bytes());
            }
            h
        };
        v2.extend(head(0, 1, 4));
        v2.extend([0, 0, 0, 0, 0, 0]);
        v2.extend(b"UTC\0");
        v2.extend(head(1, 2, 8));
        v2.extend(1000i64.to_be_bytes());
        v2.push(1);
        v2.extend((-3600i32).to_be_bytes());
        v2.extend([0, 0]);
        v2.extend(7200i32.to_be_bytes());
        v2.extend([0, 4]);
        v2.extend(b"ONE\0TWO\0");
        v2.extend(b"\nTHR-3\n");
        let z = Zone::from_tzif(&v2).unwrap();
        assert_eq!(at(&z, 0), (-3600, "ONE".into()));
        assert_eq!(at(&z, 999), (-3600, "ONE".into()));
        assert_eq!(at(&z, 1000), (10800, "THR".into()));
        assert!(Zone::from_tzif(b"TZif2").is_none());
    }
    #[test]
    fn rule_forms_and_fallbacks() {
        // a path that is no zone file, and unknown names: UTC, named as given
        assert_eq!(
            at(&Zone::from_env(Some("/nonexistent/zone")), 0),
            (0, "UTC".into())
        );
        assert_eq!(
            at(&Zone::from_env(Some("Nowhere/Land")), 0),
            (0, "Nowhere".into())
        );
        assert_eq!(at(&Zone::from_env(Some("123")), 0), (0, "UTC".into()));
        assert_eq!(at(&Zone::from_env(Some("../etc/x")), 0), (0, "UTC".into()));
        // Jn and n days, an explicit daylight offset, times after the day
        let j = Zone::from_env(Some("EST5EDT4,J60/1:30,J300"));
        assert_eq!(at(&j, 1709251200 + 7 * 3600).0, -14400); // 2024-03-01 07:00Z
        let z = Zone::from_env(Some("EST5EDT,59,299"));
        assert_eq!(at(&z, 1717200000).1, "EDT"); // 2024-06-01
        assert_eq!(at(&z, 1704067200).1, "EST"); // 2024-01-01
                                                 // no rule given: the US one
        let us = Zone::from_env(Some("CST6CDT"));
        assert_eq!(at(&us, 1717200000), (-18000, "CDT".into()));
        // the last week of December
        let dec = Zone::from_env(Some("AAA3BBB,M12.5.0,M1.1.0"));
        assert_eq!(at(&dec, 1735300000).1, "AAA"); // 2024-12-27, before the last Sunday
        assert_eq!(at(&dec, 1735500000).1, "BBB"); // 2024-12-29, after it
                                                   // a signed offset, and rules that do not parse
        assert_eq!(at(&Zone::from_env(Some("<-03>+3")), 0).0, -10800);
        for bad in [
            "EST5EDT,",
            "EST5EDT,M3.2.0,M11.1.0x",
            "EST5EDT,J0,J5",
            "EST5EDT,366,4",
            "EST5EDT,X1,J2",
            "EST168",
            "EST5EDT,M13.1.0,M1.1.0",
            "EST5EDT,M3.2",
            "<EST5",
        ] {
            assert!(parse_rule(bad).is_none(), "{bad}");
        }
    }

    #[test]
    fn tzif_versions_and_damage() {
        // version 1: 32-bit times, no footer rule
        let mut v1 = b"TZif\0".to_vec();
        v1.extend([0u8; 15]);
        for c in [0u32, 0, 0, 1, 2, 8] {
            v1.extend(c.to_be_bytes());
        }
        v1.extend(100i32.to_be_bytes());
        v1.push(1);
        v1.extend(0i32.to_be_bytes());
        v1.extend([0, 0]);
        v1.extend(3600i32.to_be_bytes());
        v1.extend([1, 4]);
        v1.extend(b"UTC\0ONE\0");
        let z = Zone::from_tzif(&v1).unwrap();
        assert_eq!(at(&z, 50), (0, "UTC".into()));
        assert_eq!(at(&z, 100), (3600, "ONE".into()));
        // truncated, and a transition naming a type that is not there
        assert!(Zone::from_tzif(&v1[..60]).is_none());
        let mut bad = v1.clone();
        bad[48] = 7;
        assert!(Zone::from_tzif(&bad).is_none());
        // the zone files of the system, when there are some
        if let Some(z) = Zone::from_env(Some("America/New_York")).rule {
            assert!(z.dst.is_some());
        }
    }
}
