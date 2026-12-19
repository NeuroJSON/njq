// Copyright (c) 2026 Qianqian Fang. All rights reserved.
// Dual-licensed under BSD-3-Clause or GPL-3.0-or-later; see LICENSE_BSD.txt and LICENSE_GPLv3.txt.

//! What part of an input a program can see: the plain path a program
//! starts with (`.a.b[2] | ...`), so that a JSON-Mmap input need only have
//! that member read.

use jdai::Value;

use crate::ast::Ast;

/// The largest index a keyed read takes: the skeleton around the member
/// holds that many nulls, so a larger index reads the whole input instead.
pub const MAX_LAZY_INDEX: usize = 1_000_000;

/// One step of a leading path.
#[derive(Clone, Debug, PartialEq)]
pub enum Step {
    /// `.name`, a name of letters, digits and `_`
    Key(String),
    /// `.[n]`, n >= 0
    Idx(usize),
}

fn step(k: &Ast) -> Option<Step> {
    match k {
        Ast::Lit(Value::String(s)) => {
            let s = std::str::from_utf8(s).ok()?;
            (!s.is_empty() && s.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'_'))
                .then(|| Step::Key(s.to_string()))
        }
        Ast::Lit(Value::Number(n)) => {
            let n = n.as_f64();
            (n >= 0.0 && n.fract() == 0.0 && n < MAX_LAZY_INDEX as f64)
                .then_some(Step::Idx(n as usize))
        }
        _ => None,
    }
}

/// The steps of a program that is nothing but a path, else None.
fn whole(a: &Ast) -> Option<Vec<Step>> {
    match a {
        Ast::Identity => Some(Vec::new()),
        Ast::Index(t, k) => {
            let mut v = whole(t)?;
            v.push(step(k)?);
            Some(v)
        }
        Ast::Pipe(l, r) => {
            let mut v = whole(l)?;
            v.extend(whole(r)?);
            Some(v)
        }
        _ => None,
    }
}

fn constant(a: &Ast) -> bool {
    match a {
        Ast::Lit(_) => true,
        Ast::Neg(x) => constant(x),
        _ => false,
    }
}

/// The longest plain path every result of `a` is computed from.
fn leading(a: &Ast) -> Vec<Step> {
    if let Some(v) = whole(a) {
        return v;
    }
    match a {
        Ast::Pipe(l, r) => match whole(l) {
            Some(mut v) => {
                v.extend(leading(r));
                v
            }
            None => leading(l),
        },
        // a constant key or bound sees only what `t` gives
        Ast::Index(t, k) if constant(k) => leading(t),
        Ast::Slice(t, a, b) if [a, b].iter().all(|x| x.as_deref().is_none_or(constant)) => {
            leading(t)
        }
        Ast::Iterate(t) => leading(t),
        Ast::Def(_, rest) => leading(rest),
        _ => Vec::new(),
    }
}

/// The plain path a program's body starts with; empty when the program
/// may look at more of its input than one member.
pub fn leading_path(src: &str) -> Vec<Step> {
    match crate::parse::parse(src) {
        Ok(m) => m.body.as_ref().map(leading).unwrap_or_default(),
        Err(_) => Vec::new(),
    }
}

/// The path as a jdai key (`$.a.b[2]`).
pub fn key_of(steps: &[Step]) -> String {
    let mut k = String::from("$");
    for s in steps {
        match s {
            Step::Key(n) => {
                k.push('.');
                k.push_str(n);
            }
            Step::Idx(i) => k.push_str(&format!("[{i}]")),
        }
    }
    k
}

/// The smallest value in which `steps` leads to `v`.
pub fn skeleton(steps: &[Step], v: Value) -> Value {
    steps.iter().rev().fold(v, |v, s| match s {
        Step::Key(n) => Value::map(vec![(jdai::value::Key::from(n.as_str()), v)]),
        Step::Idx(i) => {
            let mut a = vec![Value::Null; *i];
            a.push(v);
            Value::list(a)
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lp(s: &str) -> String {
        key_of(&leading_path(s))
    }

    #[test]
    fn leading_paths() {
        assert_eq!(lp(".a.b[2]"), "$.a.b[2]");
        assert_eq!(lp(".a | .b | length"), "$.a.b");
        assert_eq!(lp(".a.b[] | .c"), "$.a.b");
        assert_eq!(lp(".a[-1]"), "$.a");
        assert_eq!(lp(".a, .b"), "$");
        assert_eq!(lp(".a?"), "$");
        assert_eq!(lp(".[\"x y\"].z"), "$");
        assert_eq!(lp("def f: 1; .a | f"), "$.a");
        assert_eq!(lp("length"), "$");
        assert_eq!(lp(".a as $x | .b"), "$");
        assert_eq!(lp(".a[.k]"), "$");
        assert_eq!(lp(".a.b[1:2]"), "$.a.b");
    }
}
