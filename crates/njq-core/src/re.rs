// Copyright (c) 2026 Qianqian Fang. All rights reserved.
// Dual-licensed under BSD-3-Clause or GPL-3.0-or-later; see LICENSE_BSD.txt and LICENSE_GPLv3.txt.

//! Regular expressions (`test`, `match`, `capture`, `scan`, `split/2`, `sub`)
//! on the `regex` crate. jq uses Oniguruma; the syntax shared by both (Perl
//! classes, named groups, flags) works the same. Patterns the `regex` crate
//! refuses (look-around, back-references, atomic groups, possessive
//! quantifiers) run on the small backtracking engine in `bt`.

use jdai::Value;
use regex::{Regex, RegexBuilder};

use crate::val::*;

struct Flags {
    global: bool,
    no_empty: bool,
}

enum Engine {
    Fast(Regex),
    Back(crate::bt::Prog),
}

impl Engine {
    fn names(&self) -> Vec<Option<String>> {
        match self {
            Engine::Fast(r) => r.capture_names().map(|n| n.map(str::to_string)).collect(),
            Engine::Back(p) => p.names().to_vec(),
        }
    }

    fn captures_at(&self, text: &str, start: usize) -> Res<Option<crate::bt::Caps>> {
        match self {
            Engine::Fast(r) => Ok(r
                .captures_at(text, start)
                .map(|c| c.iter().map(|g| g.map(|m| (m.start(), m.end()))).collect())),
            Engine::Back(p) => p.captures_at(text, start).map_err(Exn::msg),
        }
    }
}

/// The first `n` characters of `s`, and `...` when there were more.
fn clip(s: &str, n: usize) -> String {
    match s.char_indices().nth(n) {
        Some((k, _)) => format!("{}...", &s[..k]),
        None => s.to_string(),
    }
}

type Compiled = std::rc::Rc<(Engine, Flags)>;

/// Compiled patterns by (pattern, flags): a filter tests one pattern
/// against many strings.
type Cache = std::collections::HashMap<(Vec<u8>, Vec<u8>), Compiled>;

thread_local! {
    static CACHE: std::cell::RefCell<Cache> = Default::default();
}

/// `compile`, remembering the result for strings of pattern and flags.
fn cached(re: &Value, flags: &Value) -> Res<Compiled> {
    let key = match (re, flags) {
        (Value::String(p), Value::String(f)) => Some((p.to_vec(), f.to_vec())),
        (Value::String(p), Value::Null) => Some((p.to_vec(), Vec::new())),
        _ => None,
    };
    let Some(key) = key else {
        return compile(re, flags).map(std::rc::Rc::new);
    };
    if let Some(c) = CACHE.with(|c| c.borrow().get(&key).cloned()) {
        return Ok(c);
    }
    let c = std::rc::Rc::new(compile(re, flags)?);
    CACHE.with(|cache| {
        let mut cache = cache.borrow_mut();
        if cache.len() >= 256 {
            cache.clear();
        }
        cache.insert(key, c.clone());
    });
    Ok(c)
}

fn compile(re: &Value, flags: &Value) -> Res<(Engine, Flags)> {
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
            // Oniguruma's single-line mode: ^ and $ anchor the whole text,
            // which they already do here
            's' => {}
            'n' => f.no_empty = true,
            // Oniguruma's multi-line mode (and single-line): . matches newline
            'p' => {
                b.dot_matches_new_line(true);
            }
            'l' => {}
            _ => return Err(Exn::msg(format!("{fl} is not a valid modifier string"))),
        }
    }
    let r = match b.build() {
        Ok(r) => Engine::Fast(r),
        Err(e) => {
            let has = |c| fl.contains(c);
            match crate::bt::Prog::new(&pat, has('i'), has('x'), has('p'), false) {
                Ok(p) => Engine::Back(p),
                Err(be) => {
                    // the regex crate's report is fuller, unless it only
                    // says a feature is missing that the fallback has
                    let why = e.to_string();
                    let why = if why.contains("not supported") {
                        be
                    } else {
                        why
                    };
                    // a hostile pattern can be megabytes: quote only its start
                    return Err(Exn::msg(format!(
                        "{} (at offset 0) is not a valid regex: {}",
                        clip(&pat, 80),
                        clip(&why, 400)
                    )));
                }
            }
        }
    };
    Ok((r, f))
}

/// Character offsets of byte offsets, counted on from the last one asked
/// (matches move forward), so a global match stays linear.
struct Offsets<'a> {
    s: &'a str,
    byte: usize,
    chars: usize,
}

impl Offsets<'_> {
    fn of(&mut self, byte: usize) -> usize {
        if byte < self.byte {
            // a group before the match (in a look-behind): count afresh
            return self.s[..byte].chars().count();
        }
        self.chars += self.s[self.byte..byte].chars().count();
        self.byte = byte;
        self.chars
    }
}

fn matches(text: &str, r: &Engine, f: &Flags, test: bool) -> Res<Vec<Value>> {
    let names = r.names();
    let mut at = Offsets {
        s: text,
        byte: 0,
        chars: 0,
    };
    let mut out = Vec::new();
    let mut start = 0;
    while start <= text.len() {
        let Some(c) = r.captures_at(text, start)? else {
            break;
        };
        let (ms, me) = c[0].unwrap();
        let empty = ms == me;
        if !(empty && f.no_empty) {
            if test {
                out.push(Value::Bool(true));
                break;
            }
            let offset = at.of(ms);
            let mut caps = Vec::new();
            for (i, name) in names.iter().enumerate().skip(1) {
                let nm = name.as_deref().map(Value::string).unwrap_or(Value::Null);
                // in an empty match every group that took part is empty, there
                let g = c.get(i).copied().flatten();
                let g = if empty { g.map(|_| (ms, ms)) } else { g };
                caps.push(match g {
                    Some((a, b)) if a < b => Value::map(vec![
                        ("offset", num(at.of(a) as f64)),
                        ("length", num(text[a..b].chars().count() as f64)),
                        ("string", Value::string(&text[a..b])),
                        ("name", nm),
                    ]),
                    // jq's order of members for a group without text
                    g => Value::map(vec![
                        ("offset", num(g.map_or(-1.0, |(a, _)| at.of(a) as f64))),
                        ("string", g.map_or(Value::Null, |_| Value::string(""))),
                        ("length", num(0.0)),
                        ("name", nm),
                    ]),
                });
            }
            out.push(Value::map(vec![
                ("offset", num(offset as f64)),
                ("length", num(text[ms..me].chars().count() as f64)),
                ("string", Value::string(&text[ms..me])),
                ("captures", list(caps)),
            ]));
        }
        if !f.global && !test {
            break;
        }
        start = if empty {
            // step past one character
            match text[me..].chars().next() {
                Some(ch) => me + ch.len_utf8(),
                None => break,
            }
        } else {
            me
        };
    }
    Ok(out)
}

/// `_match_impl(re; flags; test)`
pub fn match_impl(v: &Value, re: &Value, flags: &Value, test: bool) -> Res {
    let Some(text) = str_of(v) else {
        return Err(Exn::msg(format!(
            "{} cannot be matched, as it is not a string",
            desc(v)
        )));
    };
    let compiled = cached(re, flags)?;
    let (r, f) = (&compiled.0, &compiled.1);
    if test {
        if let Engine::Fast(r) = r {
            if !f.no_empty {
                return Ok(Value::Bool(r.is_match(&text)));
            }
        }
        return Ok(Value::Bool(!matches(&text, r, f, true)?.is_empty()));
    }
    Ok(list(matches(&text, r, f, false)?))
}
