// Copyright (c) 2026 Qianqian Fang. All rights reserved.
// Dual-licensed under BSD-3-Clause or GPL-3.0-or-later; see LICENSE_BSD.txt and LICENSE_GPLv3.txt.

//! Regular expressions (`test`, `match`, `capture`, `scan`, `split/2`, `sub`)
//! on the `regex` crate. jq uses Oniguruma; the syntax shared by both (Perl
//! classes, named groups, flags) works the same, look-around and
//! backreferences are not supported.

use jdai::Value;
use regex::{Regex, RegexBuilder};

use crate::val::*;

struct Flags {
    global: bool,
    no_empty: bool,
}

fn compile(re: &Value, flags: &Value) -> Res<(Regex, Flags)> {
    let Some(pat) = str_of(re) else {
        return Err(Exn::msg(format!(
            "{} cannot be matched, as it is not a string",
            desc(re)
        )));
    };
    let fl = match flags {
        Value::Null => String::new(),
        Value::String(_) => str_of(flags).unwrap().into_owned(),
        _ => return Err(Exn::msg(format!("{} is not a string", desc(flags)))),
    };
    let mut b = RegexBuilder::new(&pat);
    let mut f = Flags {
        global: false,
        no_empty: false,
    };
    for c in fl.chars() {
        match c {
            'g' => f.global = true,
            'i' => {
                b.case_insensitive(true);
            }
            'x' => {
                b.ignore_whitespace(true);
            }
            's' => {
                b.dot_matches_new_line(true);
            }
            'n' => f.no_empty = true,
            'p' => {
                b.dot_matches_new_line(true).multi_line(true);
            }
            'l' => {}
            _ => return Err(Exn::msg(format!("{fl} is not a valid modifier string"))),
        }
    }
    let r = b
        .build()
        .map_err(|e| Exn::msg(format!("{pat} (at offset 0) is not a valid regex: {e}")))?;
    Ok((r, f))
}

fn chars_before(s: &str, byte: usize) -> usize {
    s[..byte].chars().count()
}

fn matches(text: &str, r: &Regex, f: &Flags) -> Vec<Value> {
    let names: Vec<Option<&str>> = r.capture_names().collect();
    let mut out = Vec::new();
    let mut start = 0;
    while start <= text.len() {
        let Some(c) = r.captures_at(text, start) else {
            break;
        };
        let m = c.get(0).unwrap();
        let empty = m.start() == m.end();
        if !(empty && f.no_empty) {
            let mut caps = Vec::new();
            for (i, name) in names.iter().enumerate().skip(1) {
                let nm = name.map(Value::string).unwrap_or(Value::Null);
                caps.push(match c.get(i) {
                    Some(g) => Value::map(vec![
                        ("offset", num(chars_before(text, g.start()) as f64)),
                        ("length", num(g.as_str().chars().count() as f64)),
                        ("string", Value::string(g.as_str())),
                        ("name", nm),
                    ]),
                    None => Value::map(vec![
                        ("offset", num(-1.0)),
                        ("length", num(0.0)),
                        ("string", Value::Null),
                        ("name", nm),
                    ]),
                });
            }
            out.push(Value::map(vec![
                ("offset", num(chars_before(text, m.start()) as f64)),
                ("length", num(m.as_str().chars().count() as f64)),
                ("string", Value::string(m.as_str())),
                ("captures", list(caps)),
            ]));
        }
        if !f.global {
            break;
        }
        start = if empty {
            // step past one character
            match text[m.end()..].chars().next() {
                Some(ch) => m.end() + ch.len_utf8(),
                None => break,
            }
        } else {
            m.end()
        };
    }
    out
}

/// `_match_impl(re; flags; test)`
pub fn match_impl(v: &Value, re: &Value, flags: &Value, test: bool) -> Res {
    let Some(text) = str_of(v) else {
        return Err(Exn::msg(format!(
            "{} cannot be matched, as it is not a string",
            desc(v)
        )));
    };
    let (r, f) = compile(re, flags)?;
    if test {
        return Ok(Value::Bool(r.is_match(&text)));
    }
    Ok(list(matches(&text, &r, &f)))
}

/// `split(re; flags)`
pub fn split(v: &Value, re: &Value, flags: &Value) -> Res {
    let Some(text) = str_of(v) else {
        return Err(Exn::msg(format!(
            "{} cannot be matched, as it is not a string",
            desc(v)
        )));
    };
    let (r, mut f) = compile(re, flags)?;
    f.global = true;
    let mut out = Vec::new();
    let mut prev = 0;
    let mut start = 0;
    while start <= text.len() {
        let Some(m) = r.find_at(&text, start) else {
            break;
        };
        if m.start() == m.end() {
            match text[m.end()..].chars().next() {
                Some(ch) => {
                    start = m.end() + ch.len_utf8();
                    continue;
                }
                None => break,
            }
        }
        out.push(Value::string(&text[prev..m.start()]));
        prev = m.end();
        start = m.end();
    }
    out.push(Value::string(&text[prev..]));
    Ok(list(out))
}
