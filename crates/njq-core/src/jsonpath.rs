// Copyright (c) 2026 Qianqian Fang. All rights reserved.
// Dual-licensed under BSD-3-Clause or GPL-3.0-or-later; see LICENSE_BSD.txt and LICENSE_GPLv3.txt.

//! JSONPath (RFC 9535) for the `jsonpath($query)` builtin: a parser that
//! follows the RFC's grammar and well-typedness rules, and an evaluator that
//! returns each node with its path, so `path(jsonpath(...))` and assignments
//! through it work. `match()` and `search()` take I-Regexp (RFC 9485)
//! patterns, translated for the `regex` crate. `normalized` writes a path as
//! an RFC 9535 Normalized Path (`$['a'][0]`).

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

use jdai::Value;

use crate::val::{arr_len, as_f64, cmp, equal, num, obj_get, try_items, Exn, Res};

/// The largest magnitude of an index, a slice bound or a step (I-JSON).
const MAX_INT: i64 = (1 << 53) - 1;

// ---------------------------------------------------------------- syntax

#[derive(Debug, Clone)]
pub struct Query {
    absolute: bool,
    segments: Vec<Segment>,
}

#[derive(Debug, Clone)]
struct Segment {
    descendant: bool,
    selectors: Vec<Selector>,
    /// `.name`, or `[sel]` with no blank inside: may be part of a singular query
    tight: bool,
}

#[derive(Debug, Clone)]
enum Selector {
    Name(String),
    Wildcard,
    Index(i64),
    Slice(Option<i64>, Option<i64>, Option<i64>),
    Filter(Box<Expr>),
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum Op {
    Eq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum Fun {
    Length,
    Count,
    Match,
    Search,
    Value,
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum Ty {
    Value,
    Logical,
    Nodes,
}

impl Fun {
    fn result(self) -> Ty {
        match self {
            Fun::Length | Fun::Count | Fun::Value => Ty::Value,
            Fun::Match | Fun::Search => Ty::Logical,
        }
    }

    fn params(self) -> &'static [Ty] {
        match self {
            Fun::Length => &[Ty::Value],
            Fun::Count | Fun::Value => &[Ty::Nodes],
            Fun::Match | Fun::Search => &[Ty::Value, Ty::Value],
        }
    }
}

#[derive(Debug, Clone)]
enum Expr {
    Or(Vec<Expr>),
    And(Vec<Expr>),
    Not(Box<Expr>),
    Cmp(Box<Expr>, Op, Box<Expr>),
    /// a literal, a query or a function call, standing alone
    Lit(Value),
    Query(Query),
    Call(Fun, Vec<Expr>),
}

impl Expr {
    /// Whether it can stand where a value is compared (a comparable).
    fn comparable(&self) -> bool {
        match self {
            Expr::Lit(_) => true,
            Expr::Query(q) => q.singular(),
            Expr::Call(f, _) => f.result() == Ty::Value,
            _ => false,
        }
    }

    /// Whether it can be a test or an operand of `&&`, `||`, `!`.
    fn logical(&self) -> bool {
        match self {
            Expr::Lit(_) => false,
            Expr::Call(f, _) => f.result() != Ty::Value,
            _ => true,
        }
    }

    /// Whether it may be passed for a parameter of type `t`.
    fn fits(&self, t: Ty) -> bool {
        match t {
            Ty::Value => self.comparable(),
            Ty::Logical => self.logical(),
            Ty::Nodes => match self {
                Expr::Query(_) => true,
                Expr::Call(f, _) => f.result() == Ty::Nodes,
                _ => false,
            },
        }
    }
}

impl Query {
    fn singular(&self) -> bool {
        self.segments.iter().all(|s| {
            !s.descendant
                && s.tight
                && s.selectors.len() == 1
                && matches!(s.selectors[0], Selector::Name(_) | Selector::Index(_))
        })
    }
}

struct Parser<'a> {
    c: Vec<char>,
    i: usize,
    src: &'a str,
    /// logical expressions open around the parse point
    depth: usize,
}

/// The deepest nesting of filter expressions (parentheses, filters in
/// filters, function arguments) a query may have.
const MAX_NESTING: usize = 500;

type PResult<T> = Result<T, String>;

fn is_blank(c: char) -> bool {
    matches!(c, ' ' | '\t' | '\n' | '\r')
}

fn name_first(c: char) -> bool {
    c.is_ascii_alphabetic() || c == '_' || (c as u32) >= 0x80
}

impl Parser<'_> {
    fn peek(&self) -> Option<char> {
        self.c.get(self.i).copied()
    }

    fn at(&self, k: usize) -> Option<char> {
        self.c.get(self.i + k).copied()
    }

    fn eat(&mut self, c: char) -> bool {
        if self.peek() == Some(c) {
            self.i += 1;
            true
        } else {
            false
        }
    }

    fn starts(&self, s: &str) -> bool {
        s.chars().enumerate().all(|(k, c)| self.at(k) == Some(c))
    }

    /// Skip blanks; whether there were any.
    fn blanks(&mut self) -> bool {
        let s = self.i;
        while self.peek().is_some_and(is_blank) {
            self.i += 1;
        }
        self.i > s
    }

    fn err<T>(&self, m: &str) -> PResult<T> {
        Err(format!(
            "jsonpath: {m} at offset {} in '{}'",
            self.i, self.src
        ))
    }

    fn query(&mut self) -> PResult<Query> {
        let absolute = match self.peek() {
            Some('$') => true,
            Some('@') => false,
            _ => return self.err("expected '$'"),
        };
        self.i += 1;
        let mut segments = Vec::new();
        loop {
            let save = self.i;
            self.blanks();
            match (self.peek(), self.at(1)) {
                (Some('['), _) => segments.push(self.bracketed(false)?),
                (Some('.'), Some('.')) => {
                    self.i += 2;
                    segments.push(match self.peek() {
                        Some('[') => self.bracketed(true)?,
                        Some('*') => {
                            self.i += 1;
                            Segment {
                                descendant: true,
                                selectors: vec![Selector::Wildcard],
                                tight: false,
                            }
                        }
                        Some(c) if name_first(c) => Segment {
                            descendant: true,
                            selectors: vec![Selector::Name(self.shorthand())],
                            tight: false,
                        },
                        _ => return self.err("expected a name, '*' or '[' after '..'"),
                    });
                }
                (Some('.'), _) => {
                    self.i += 1;
                    segments.push(match self.peek() {
                        Some('*') => {
                            self.i += 1;
                            Segment {
                                descendant: false,
                                selectors: vec![Selector::Wildcard],
                                tight: false,
                            }
                        }
                        Some(c) if name_first(c) => Segment {
                            descendant: false,
                            selectors: vec![Selector::Name(self.shorthand())],
                            tight: true,
                        },
                        _ => return self.err("expected a name or '*' after '.'"),
                    });
                }
                _ => {
                    self.i = save;
                    break;
                }
            }
        }
        Ok(Query { absolute, segments })
    }

    fn shorthand(&mut self) -> String {
        let s = self.i;
        while self
            .peek()
            .is_some_and(|c| name_first(c) || c.is_ascii_digit())
        {
            self.i += 1;
        }
        self.c[s..self.i].iter().collect()
    }

    fn bracketed(&mut self, descendant: bool) -> PResult<Segment> {
        self.i += 1; // [
        let mut tight = !self.blanks();
        let mut selectors = vec![self.selector()?];
        loop {
            if self.blanks() {
                tight = false;
            }
            if self.eat(',') {
                self.blanks();
                selectors.push(self.selector()?);
                continue;
            }
            if self.eat(']') {
                break;
            }
            return self.err("expected ',' or ']'");
        }
        Ok(Segment {
            descendant,
            selectors,
            tight,
        })
    }

    fn selector(&mut self) -> PResult<Selector> {
        match self.peek() {
            Some('\'') | Some('"') => Ok(Selector::Name(self.string()?)),
            Some('*') => {
                self.i += 1;
                Ok(Selector::Wildcard)
            }
            Some('?') => {
                self.i += 1;
                self.blanks();
                let e = self.logical_or()?;
                if !e.logical() {
                    return self.err("a filter needs a logical expression");
                }
                Ok(Selector::Filter(Box::new(e)))
            }
            Some(c) if c == '-' || c == ':' || c.is_ascii_digit() => self.index_or_slice(),
            _ => self.err("expected a selector"),
        }
    }

    fn int(&mut self) -> PResult<i64> {
        let s = self.i;
        let neg = self.eat('-');
        match self.peek() {
            Some('0') => {
                self.i += 1;
                if neg {
                    return self.err("-0 is not an integer here");
                }
                if self.peek().is_some_and(|c| c.is_ascii_digit()) {
                    return self.err("an integer has no leading zero");
                }
                Ok(0)
            }
            Some(c) if c.is_ascii_digit() => {
                while self.peek().is_some_and(|c| c.is_ascii_digit()) {
                    self.i += 1;
                }
                let t: String = self.c[s..self.i].iter().collect();
                match t.parse::<i64>() {
                    Ok(v) if v.abs() <= MAX_INT => Ok(v),
                    _ => self.err("integer out of range"),
                }
            }
            _ => self.err("expected an integer"),
        }
    }

    fn index_or_slice(&mut self) -> PResult<Selector> {
        let start = if self.peek() == Some(':') {
            None
        } else {
            Some(self.int()?)
        };
        let save = self.i;
        self.blanks();
        if !self.eat(':') {
            self.i = save;
            return Ok(Selector::Index(start.unwrap()));
        }
        self.blanks();
        let end = if self.peek().is_some_and(|c| c == '-' || c.is_ascii_digit()) {
            let e = self.int()?;
            self.blanks();
            Some(e)
        } else {
            None
        };
        let mut step = None;
        if self.eat(':') {
            self.blanks();
            if self.peek().is_some_and(|c| c == '-' || c.is_ascii_digit()) {
                step = Some(self.int()?);
            }
        }
        Ok(Selector::Slice(start, end, step))
    }

    fn hex4(&mut self) -> PResult<u32> {
        let mut v = 0u32;
        for _ in 0..4 {
            let d = self.peek().and_then(|c| c.to_digit(16));
            match d {
                Some(d) => {
                    v = v * 16 + d;
                    self.i += 1;
                }
                None => return self.err("expected 4 hex digits"),
            }
        }
        Ok(v)
    }

    /// A string literal, quoted with ' or ".
    fn string(&mut self) -> PResult<String> {
        let q = self.peek().unwrap();
        self.i += 1;
        let mut out = String::new();
        loop {
            let Some(c) = self.peek() else {
                return self.err("unterminated string");
            };
            self.i += 1;
            match c {
                c if c == q => return Ok(out),
                '\\' => {
                    let Some(e) = self.peek() else {
                        return self.err("unterminated string");
                    };
                    self.i += 1;
                    out.push(match e {
                        'b' => '\u{8}',
                        'f' => '\u{c}',
                        'n' => '\n',
                        'r' => '\r',
                        't' => '\t',
                        '/' => '/',
                        '\\' => '\\',
                        e if e == q => q,
                        'u' => {
                            let hi = self.hex4()?;
                            let cp = if (0xD800..0xDC00).contains(&hi) {
                                if !(self.eat('\\') && self.eat('u')) {
                                    return self.err("a high surrogate needs a low one");
                                }
                                let lo = self.hex4()?;
                                if !(0xDC00..0xE000).contains(&lo) {
                                    return self.err("a high surrogate needs a low one");
                                }
                                0x10000 + ((hi - 0xD800) << 10) + (lo - 0xDC00)
                            } else if (0xDC00..0xE000).contains(&hi) {
                                return self.err("a lone low surrogate");
                            } else {
                                hi
                            };
                            char::from_u32(cp).unwrap()
                        }
                        _ => return self.err("invalid escape"),
                    });
                }
                c if (c as u32) < 0x20 => return self.err("a control character in a string"),
                c => out.push(c),
            }
        }
    }

    fn logical_or(&mut self) -> PResult<Expr> {
        if self.depth >= MAX_NESTING {
            return self.err("expressions nest too deeply");
        }
        self.depth += 1;
        let r = crate::deep(|| self.logical_or_());
        self.depth -= 1;
        r
    }

    fn logical_or_(&mut self) -> PResult<Expr> {
        let first = self.logical_and()?;
        let mut v = vec![first];
        loop {
            let save = self.i;
            self.blanks();
            if self.starts("||") {
                self.i += 2;
                self.blanks();
                v.push(self.logical_and()?);
            } else {
                self.i = save;
                break;
            }
        }
        if v.len() == 1 {
            return Ok(v.pop().unwrap());
        }
        if !v.iter().all(Expr::logical) {
            return self.err("'||' needs logical operands");
        }
        Ok(Expr::Or(v))
    }

    fn logical_and(&mut self) -> PResult<Expr> {
        let first = self.basic()?;
        let mut v = vec![first];
        loop {
            let save = self.i;
            self.blanks();
            if self.starts("&&") {
                self.i += 2;
                self.blanks();
                v.push(self.basic()?);
            } else {
                self.i = save;
                break;
            }
        }
        if v.len() == 1 {
            return Ok(v.pop().unwrap());
        }
        if !v.iter().all(Expr::logical) {
            return self.err("'&&' needs logical operands");
        }
        Ok(Expr::And(v))
    }

    fn basic(&mut self) -> PResult<Expr> {
        if self.eat('!') {
            self.blanks();
            let e = if self.peek() == Some('(') {
                self.paren()?
            } else {
                let p = self.primary()?;
                if !matches!(p, Expr::Query(_) | Expr::Call(..)) || !p.logical() {
                    return self.err("'!' needs a query, a logical function or '('");
                }
                p
            };
            return Ok(Expr::Not(Box::new(e)));
        }
        if self.peek() == Some('(') {
            return self.paren();
        }
        let left = self.primary()?;
        let save = self.i;
        self.blanks();
        let op = [
            ("==", Op::Eq),
            ("!=", Op::Ne),
            ("<=", Op::Le),
            (">=", Op::Ge),
            ("<", Op::Lt),
            (">", Op::Gt),
        ]
        .into_iter()
        .find(|(s, _)| self.starts(s));
        let Some((s, op)) = op else {
            self.i = save;
            return Ok(left);
        };
        self.i += s.len();
        self.blanks();
        let right = self.primary()?;
        if !left.comparable() || !right.comparable() {
            return self.err("a comparison needs a literal, a singular query or a value function");
        }
        Ok(Expr::Cmp(Box::new(left), op, Box::new(right)))
    }

    fn paren(&mut self) -> PResult<Expr> {
        self.i += 1; // (
        self.blanks();
        let e = self.logical_or()?;
        self.blanks();
        if !self.eat(')') {
            return self.err("expected ')'");
        }
        if !e.logical() {
            return self.err("a parenthesized expression must be logical");
        }
        Ok(e)
    }

    /// A literal, a query, or a function call.
    fn primary(&mut self) -> PResult<Expr> {
        match self.peek() {
            Some('$') | Some('@') => Ok(Expr::Query(self.query()?)),
            Some('\'') | Some('"') => Ok(Expr::Lit(Value::string(self.string()?))),
            Some(c) if c == '-' || c.is_ascii_digit() => self.number(),
            Some(c) if c.is_ascii_lowercase() => {
                for (w, v) in [
                    ("true", Value::Bool(true)),
                    ("false", Value::Bool(false)),
                    ("null", Value::Null),
                ] {
                    if self.starts(w)
                        && !self.at(w.len()).is_some_and(|c| {
                            c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_' || c == '('
                        })
                    {
                        self.i += w.len();
                        return Ok(Expr::Lit(v));
                    }
                }
                self.call()
            }
            _ => self.err("expected a literal, a query or a function"),
        }
    }

    fn number(&mut self) -> PResult<Expr> {
        let s = self.i;
        self.eat('-');
        match self.peek() {
            Some('0') => {
                self.i += 1;
                if self.peek().is_some_and(|c| c.is_ascii_digit()) {
                    return self.err("a number has no leading zero");
                }
            }
            Some(c) if c.is_ascii_digit() => {
                while self.peek().is_some_and(|c| c.is_ascii_digit()) {
                    self.i += 1;
                }
            }
            _ => return self.err("expected a number"),
        }
        if self.eat('.') {
            if !self.peek().is_some_and(|c| c.is_ascii_digit()) {
                return self.err("expected a digit after '.'");
            }
            while self.peek().is_some_and(|c| c.is_ascii_digit()) {
                self.i += 1;
            }
        }
        if self.eat('e') || self.eat('E') {
            if !self.eat('+') {
                self.eat('-');
            }
            if !self.peek().is_some_and(|c| c.is_ascii_digit()) {
                return self.err("expected a digit in the exponent");
            }
            while self.peek().is_some_and(|c| c.is_ascii_digit()) {
                self.i += 1;
            }
        }
        let t: String = self.c[s..self.i].iter().collect();
        match t.parse::<f64>() {
            Ok(f) => Ok(Expr::Lit(num(f))),
            Err(_) => self.err("invalid number"),
        }
    }

    fn call(&mut self) -> PResult<Expr> {
        let s = self.i;
        while self
            .peek()
            .is_some_and(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
        {
            self.i += 1;
        }
        let name: String = self.c[s..self.i].iter().collect();
        let f = match name.as_str() {
            "length" => Fun::Length,
            "count" => Fun::Count,
            "match" => Fun::Match,
            "search" => Fun::Search,
            "value" => Fun::Value,
            _ => return self.err(&format!("unknown function '{name}'")),
        };
        if !self.eat('(') {
            return self.err("expected '(' after a function name");
        }
        self.blanks();
        let mut args = Vec::new();
        if self.peek() != Some(')') {
            loop {
                args.push(self.logical_or()?);
                self.blanks();
                if self.eat(',') {
                    self.blanks();
                    continue;
                }
                break;
            }
        }
        if !self.eat(')') {
            return self.err("expected ')' after the arguments");
        }
        let ps = f.params();
        if args.len() != ps.len() {
            return self.err(&format!("{name}() takes {} argument(s)", ps.len()));
        }
        for (a, t) in args.iter().zip(ps) {
            if !a.fits(*t) {
                return self.err(&format!("an argument of {name}() has the wrong type"));
            }
        }
        Ok(Expr::Call(f, args))
    }
}

/// Parse a JSONPath query (RFC 9535).
pub fn parse(src: &str) -> Result<Query, String> {
    let mut p = Parser {
        c: src.chars().collect(),
        i: 0,
        src,
        depth: 0,
    };
    if p.peek() != Some('$') {
        return p.err("a query starts with '$'");
    }
    let q = p.query()?;
    if p.i != p.c.len() {
        return p.err("unexpected text");
    }
    Ok(q)
}

// ---------------------------------------------------------------- evaluation

/// A node: its value and its path from the query's argument.
pub type Node = (Value, Vec<Value>);

struct Ctx<'a> {
    root: &'a Value,
    /// the first array that could not be walked
    failed: std::cell::RefCell<Option<Exn>>,
}

impl Ctx<'_> {
    /// The items of an array; none, and the query fails, for one of too many
    /// empty rows.
    fn items(&self, v: &Value) -> Option<Vec<Value>> {
        match try_items(v) {
            Ok(xs) => xs.map(|c| c.into_owned()),
            Err(e) => {
                self.failed.borrow_mut().get_or_insert(e);
                None
            }
        }
    }
}

/// A value, or Nothing (RFC 9535's ValueType).
type Val = Option<Value>;

impl Query {
    /// The nodes the query selects in `root`.
    pub fn select(&self, root: &Value) -> Vec<Node> {
        self.try_select(root).unwrap_or_default()
    }

    /// The nodes the query selects in `root`; an error when an array of too
    /// many empty rows ([`crate::val::check_rows`]) is in the way.
    pub fn try_select(&self, root: &Value) -> Res<Vec<Node>> {
        let cx = Ctx {
            root,
            failed: Default::default(),
        };
        let found = self.eval(&cx, root);
        cx.failed.into_inner().map_or(Ok(found), Err)
    }

    fn eval(&self, cx: &Ctx, cur: &Value) -> Vec<Node> {
        let start = if self.absolute { cx.root } else { cur };
        let mut nodes = vec![(start.clone(), Vec::new())];
        for seg in &self.segments {
            let mut next = Vec::new();
            for (v, p) in &nodes {
                if seg.descendant {
                    descend(cx, seg, v, p, &mut next);
                } else {
                    apply(cx, seg, v, p, &mut next);
                }
            }
            nodes = next;
        }
        nodes
    }
}

fn children(cx: &Ctx, v: &Value) -> Vec<(Value, Value)> {
    match v {
        Value::Object(m) => m
            .iter()
            .map(|(k, x)| (Value::string_bytes(k.as_bytes()), x.clone()))
            .collect(),
        _ => cx
            .items(v)
            .unwrap_or_default()
            .into_iter()
            .enumerate()
            .map(|(i, x)| (num(i as f64), x))
            .collect(),
    }
}

/// The input and its descendants, each before its own descendants, arrays in
/// order; the segment's selectors applied to each.
fn descend(cx: &Ctx, seg: &Segment, v: &Value, p: &[Value], out: &mut Vec<Node>) {
    stacker::maybe_grow(64 * 1024, 1024 * 1024, || {
        apply(cx, seg, v, p, out);
        for (k, x) in children(cx, v) {
            let mut q = p.to_vec();
            q.push(k);
            descend(cx, seg, &x, &q, out);
        }
    });
}

fn apply(cx: &Ctx, seg: &Segment, v: &Value, p: &[Value], out: &mut Vec<Node>) {
    let with = |k: Value| {
        let mut q = p.to_vec();
        q.push(k);
        q
    };
    for sel in &seg.selectors {
        match sel {
            Selector::Name(n) => {
                if let Value::Object(m) = v {
                    if let Some(x) = obj_get(m, n.as_bytes()) {
                        out.push((x.clone(), with(Value::string(n))));
                    }
                }
            }
            Selector::Wildcard => {
                for (k, x) in children(cx, v) {
                    out.push((x, with(k)));
                }
            }
            Selector::Index(i) => {
                if let Some(xs) = cx.items(v) {
                    let n = xs.len() as i64;
                    let k = if *i < 0 { n + i } else { *i };
                    if (0..n).contains(&k) {
                        out.push((xs[k as usize].clone(), with(num(k as f64))));
                    }
                }
            }
            Selector::Slice(a, b, s) => {
                if let Some(xs) = cx.items(v) {
                    for k in slice(xs.len() as i64, *a, *b, s.unwrap_or(1)) {
                        out.push((xs[k as usize].clone(), with(num(k as f64))));
                    }
                }
            }
            Selector::Filter(e) => {
                for (k, x) in children(cx, v) {
                    if truth(cx, e, &x) {
                        out.push((x, with(k)));
                    }
                }
            }
        }
    }
}

/// The indices of a slice, by RFC 9535's bounds.
fn slice(len: i64, start: Option<i64>, end: Option<i64>, step: i64) -> Vec<i64> {
    let norm = |i: i64| if i >= 0 { i } else { len + i };
    let mut out = Vec::new();
    if step > 0 {
        let lo = norm(start.unwrap_or(0)).clamp(0, len);
        let hi = norm(end.unwrap_or(len)).clamp(0, len);
        let mut i = lo;
        while i < hi {
            out.push(i);
            i += step;
        }
    } else if step < 0 {
        let hi = norm(start.unwrap_or(len - 1)).clamp(-1, len - 1);
        let lo = match end {
            Some(e) => norm(e).clamp(-1, len - 1),
            None => -1,
        };
        let mut i = hi;
        while lo < i {
            out.push(i);
            i += step;
        }
    }
    out
}

/// A logical expression's truth for the current node.
fn truth(cx: &Ctx, e: &Expr, cur: &Value) -> bool {
    crate::deep(|| {
        match e {
            Expr::Or(v) => v.iter().any(|x| truth(cx, x, cur)),
            Expr::And(v) => v.iter().all(|x| truth(cx, x, cur)),
            Expr::Not(x) => !truth(cx, x, cur),
            Expr::Cmp(a, op, b) => compare(&value(cx, a, cur), *op, &value(cx, b, cur)),
            // existence: a non-empty nodelist
            Expr::Query(q) => !q.eval(cx, cur).is_empty(),
            Expr::Call(f, args) => f.result() == Ty::Logical && call_logical(cx, *f, args, cur),
            Expr::Lit(_) => false,
        }
    })
}

fn nodes(cx: &Ctx, e: &Expr, cur: &Value) -> Vec<Node> {
    match e {
        Expr::Query(q) => q.eval(cx, cur),
        _ => Vec::new(),
    }
}

/// The value of a comparable (or of a ValueType argument).
fn value(cx: &Ctx, e: &Expr, cur: &Value) -> Val {
    crate::deep(|| match e {
        Expr::Lit(v) => Some(v.clone()),
        Expr::Query(q) => {
            let mut n = q.eval(cx, cur);
            if n.len() == 1 {
                n.pop().map(|x| x.0)
            } else {
                None
            }
        }
        Expr::Call(f, args) => match f {
            Fun::Length => match value(cx, &args[0], cur)? {
                Value::String(s) => Some(num(String::from_utf8_lossy(&s).chars().count() as f64)),
                Value::Object(m) => Some(num(m.len() as f64)),
                v @ (Value::Array(_) | Value::Nd(_)) => Some(num(arr_len(&v).unwrap() as f64)),
                _ => None,
            },
            Fun::Count => Some(num(nodes(cx, &args[0], cur).len() as f64)),
            Fun::Value => {
                let mut n = nodes(cx, &args[0], cur);
                if n.len() == 1 {
                    n.pop().map(|x| x.0)
                } else {
                    None
                }
            }
            Fun::Match | Fun::Search => None,
        },
        _ => None,
    })
}

fn call_logical(cx: &Ctx, f: Fun, args: &[Expr], cur: &Value) -> bool {
    let (Some(Value::String(s)), Some(Value::String(r))) =
        (value(cx, &args[0], cur), value(cx, &args[1], cur))
    else {
        return false;
    };
    let (s, r) = (String::from_utf8_lossy(&s), String::from_utf8_lossy(&r));
    match iregexp(&r, f == Fun::Match) {
        Some(re) => re.is_match(&s),
        None => false,
    }
}

/// RFC 9535's comparison of two values, either possibly Nothing.
fn compare(a: &Val, op: Op, b: &Val) -> bool {
    let eq = |a: &Val, b: &Val| match (a, b) {
        (None, None) => true,
        (Some(x), Some(y)) => same(x, y),
        _ => false,
    };
    let lt = |a: &Val, b: &Val| match (a, b) {
        (Some(x), Some(y)) => match (as_number(x), as_number(y)) {
            (Some(p), Some(q)) => p < q,
            _ => {
                matches!((x, y), (Value::String(_), Value::String(_)))
                    && cmp(x, y) == std::cmp::Ordering::Less
            }
        },
        _ => false,
    };
    match op {
        Op::Eq => eq(a, b),
        Op::Ne => !eq(a, b),
        Op::Lt => lt(a, b),
        Op::Le => lt(a, b) || eq(a, b),
        Op::Gt => lt(b, a),
        Op::Ge => lt(b, a) || eq(a, b),
    }
}

fn as_number(v: &Value) -> Option<f64> {
    match v {
        Value::Number(_) | Value::BigNum(_) => as_f64(v),
        _ => None,
    }
}

/// Equality of JSON values: numbers by value, objects by members.
fn same(a: &Value, b: &Value) -> bool {
    match (as_number(a), as_number(b)) {
        (Some(x), Some(y)) => x == y,
        (Some(_), None) | (None, Some(_)) => false,
        _ => equal(a, b),
    }
}

// ---------------------------------------------------------------- I-Regexp

/// Compiled patterns by (I-Regexp, anchored); None for an invalid one.
type RegexCache = HashMap<(String, bool), Option<Rc<regex::Regex>>>;

thread_local! {
    static REGEX: RefCell<RegexCache> = RefCell::new(HashMap::new());
}

/// An I-Regexp (RFC 9485) as a `regex` crate pattern, anchored for `match`;
/// None when it is not valid I-Regexp.
fn iregexp(src: &str, full: bool) -> Option<Rc<regex::Regex>> {
    REGEX.with(|c| {
        let mut c = c.borrow_mut();
        if let Some(r) = c.get(&(src.to_string(), full)) {
            return r.clone();
        }
        if c.len() > 256 {
            c.clear();
        }
        let r = translate(src).and_then(|t| {
            let t = if full { format!(r"\A(?:{t})\z") } else { t };
            regex::Regex::new(&t).ok().map(Rc::new)
        });
        c.insert((src.to_string(), full), r.clone());
        r
    })
}

/// Check an I-Regexp and write it in the `regex` crate's syntax.
fn translate(src: &str) -> Option<String> {
    let c: Vec<char> = src.chars().collect();
    let mut i = 0;
    let mut out = String::new();
    re_branches(&c, &mut i, &mut out, 0)?;
    (i == c.len()).then_some(out)
}

fn lit(out: &mut String, ch: char) {
    if ch.is_ascii_punctuation() {
        out.push('\\');
    }
    out.push(ch);
}

fn re_branches(c: &[char], i: &mut usize, out: &mut String, depth: usize) -> Option<()> {
    if depth > 100 {
        return None;
    }
    loop {
        // a branch: pieces up to | or ) or the end
        while *i < c.len() && c[*i] != '|' && c[*i] != ')' {
            re_atom(c, i, out, depth)?;
            re_quant(c, i, out)?;
        }
        if *i < c.len() && c[*i] == '|' {
            out.push('|');
            *i += 1;
            continue;
        }
        return Some(());
    }
}

fn re_quant(c: &[char], i: &mut usize, out: &mut String) -> Option<()> {
    match c.get(*i) {
        Some(q @ ('*' | '+' | '?')) => {
            out.push(*q);
            *i += 1;
        }
        Some('{') => {
            *i += 1;
            let digits = |i: &mut usize| {
                let s = *i;
                while c.get(*i).is_some_and(|d| d.is_ascii_digit()) {
                    *i += 1;
                }
                (*i > s).then(|| c[s..*i].iter().collect::<String>())
            };
            let lo = digits(i)?;
            out.push('{');
            out.push_str(&lo);
            if c.get(*i) == Some(&',') {
                *i += 1;
                out.push(',');
                if let Some(hi) = digits(i) {
                    out.push_str(&hi);
                }
            }
            if c.get(*i) != Some(&'}') {
                return None;
            }
            *i += 1;
            out.push('}');
        }
        _ => {}
    }
    Some(())
}

/// `\p{..}` / `\P{..}` with an I-Regexp category, after the backslash.
fn re_category(c: &[char], i: &mut usize, out: &mut String) -> Option<()> {
    let neg = c[*i] == 'P';
    *i += 1;
    if c.get(*i) != Some(&'{') {
        return None;
    }
    *i += 1;
    let s = *i;
    while c.get(*i).is_some_and(|x| *x != '}') {
        *i += 1;
    }
    let name: String = c.get(s..*i)?.iter().collect();
    *i += 1;
    let ok = match name.as_bytes() {
        [k] => b"LMNPZSC".contains(k),
        [b'L', s] => b"lmotu".contains(s),
        [b'M', s] => b"cen".contains(s),
        [b'N', s] => b"dlo".contains(s),
        [b'P', s] => b"cdefios".contains(s),
        [b'Z', s] => b"lps".contains(s),
        [b'S', s] => b"ckmo".contains(s),
        [b'C', s] => b"cfno".contains(s),
        _ => false,
    };
    if !ok {
        return None;
    }
    out.push_str(if neg { "\\P{" } else { "\\p{" });
    out.push_str(&name);
    out.push('}');
    Some(())
}

/// A single-character escape after the backslash: the character it means.
fn single_esc(ch: char) -> Option<char> {
    match ch {
        'n' => Some('\n'),
        'r' => Some('\r'),
        't' => Some('\t'),
        '(' | ')' | '*' | '+' | '-' | '.' | '?' | '[' | '\\' | ']' | '^' | '{' | '|' | '}' => {
            Some(ch)
        }
        _ => None,
    }
}

fn re_atom(c: &[char], i: &mut usize, out: &mut String, depth: usize) -> Option<()> {
    let ch = c[*i];
    match ch {
        '(' => {
            *i += 1;
            out.push_str("(?:");
            re_branches(c, i, out, depth + 1)?;
            if c.get(*i) != Some(&')') {
                return None;
            }
            *i += 1;
            out.push(')');
        }
        '.' => {
            *i += 1;
            out.push_str("[^\\n\\r]");
        }
        '\\' => {
            *i += 1;
            match c.get(*i)? {
                'p' | 'P' => re_category(c, i, out)?,
                e => {
                    let m = single_esc(*e)?;
                    *i += 1;
                    lit(out, m);
                }
            }
        }
        '[' => re_class(c, i, out)?,
        '*' | '+' | '?' | '{' | '}' | ']' | ')' | '|' => return None,
        _ => {
            *i += 1;
            lit(out, ch);
        }
    }
    Some(())
}

/// A bracketed class: `[` `^`? (`-` | item) item* `-`? `]`.
fn re_class(c: &[char], i: &mut usize, out: &mut String) -> Option<()> {
    *i += 1;
    out.push('[');
    if c.get(*i) == Some(&'^') {
        *i += 1;
        out.push('^');
    }
    let mut first = true;
    loop {
        match c.get(*i)? {
            ']' if !first => {
                *i += 1;
                out.push(']');
                return Some(());
            }
            '-' if first || c.get(*i + 1) == Some(&']') => {
                *i += 1;
                out.push_str("\\-");
            }
            '\\' if matches!(c.get(*i + 1), Some('p' | 'P')) => {
                *i += 1;
                re_category(c, i, out)?;
            }
            _ => {
                let lo = class_char(c, i)?;
                lit(out, lo);
                if c.get(*i) == Some(&'-') && c.get(*i + 1) != Some(&']') {
                    *i += 1;
                    let hi = class_char(c, i)?;
                    if hi < lo {
                        return None;
                    }
                    out.push('-');
                    lit(out, hi);
                }
            }
        }
        first = false;
    }
}

/// A CCchar: any character but `[ \ ]` and `-`, or a single-character escape.
fn class_char(c: &[char], i: &mut usize) -> Option<char> {
    let ch = *c.get(*i)?;
    *i += 1;
    match ch {
        '\\' => {
            let e = single_esc(*c.get(*i)?)?;
            *i += 1;
            Some(e)
        }
        '[' | ']' | '-' => None,
        _ => Some(ch),
    }
}

// ---------------------------------------------------------------- paths

/// A jq path as an RFC 9535 Normalized Path: `$['a'][0]`.
pub fn normalized(path: &[Value]) -> Option<String> {
    let mut s = String::from("$");
    for k in path {
        match k {
            Value::String(b) => {
                s.push_str("['");
                for ch in String::from_utf8_lossy(b).chars() {
                    match ch {
                        '\u{8}' => s.push_str("\\b"),
                        '\u{c}' => s.push_str("\\f"),
                        '\n' => s.push_str("\\n"),
                        '\r' => s.push_str("\\r"),
                        '\t' => s.push_str("\\t"),
                        '\'' => s.push_str("\\'"),
                        '\\' => s.push_str("\\\\"),
                        c if (c as u32) < 0x20 => s.push_str(&format!("\\u{:04x}", c as u32)),
                        c => s.push(c),
                    }
                }
                s.push_str("']");
            }
            _ => {
                let f = as_f64(k)?;
                if f < 0.0 || f.fract() != 0.0 {
                    return None;
                }
                s.push_str(&format!("[{}]", f as u64));
            }
        }
    }
    Some(s)
}

/// A program that is a JSONPath query, `$` then `.`, `[` or nothing (no
/// jq program starts so: a jq variable is `$name`), as the jq program
/// `jsonpath("...")`; with the query.
pub fn shortcut(src: &str) -> Option<(String, String)> {
    let q = src.trim_matches([' ', '\t', '\n', '\r']);
    let rest = q.strip_prefix('$')?;
    let after = rest.trim_start_matches([' ', '\t', '\n', '\r']);
    let ok = rest.is_empty() || after.starts_with('.') || after.starts_with('[');
    ok.then(|| (format!("jsonpath({})", jdai::json::quote(q)), q.to_string()))
}

/// The steps of a query of names (letters, digits, `_`) and indices
/// (>= 0) alone, for a keyed read of a JSON-Mmap input; None otherwise.
pub fn lazy_steps(src: &str) -> Option<Vec<crate::plan::Step>> {
    let q = parse(src).ok()?;
    if !q.singular() || q.segments.is_empty() {
        return None;
    }
    q.segments
        .iter()
        .map(|s| match &s.selectors[0] {
            Selector::Name(n)
                if n.starts_with(|c: char| c.is_ascii_alphabetic() || c == '_')
                    && n.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') =>
            {
                Some(crate::plan::Step::Key(n.clone()))
            }
            Selector::Index(i) if *i >= 0 && (*i as usize) < crate::plan::MAX_LAZY_INDEX => {
                Some(crate::plan::Step::Idx(*i as usize))
            }
            _ => None,
        })
        .collect()
}

thread_local! {
    static QUERIES: RefCell<HashMap<String, Rc<Query>>> = RefCell::new(HashMap::new());
}

/// Parse `src`, reusing an earlier parse of the same text.
pub fn compiled(src: &str) -> Result<Rc<Query>, String> {
    if let Some(q) = QUERIES.with(|c| c.borrow().get(src).cloned()) {
        return Ok(q);
    }
    let q = Rc::new(parse(src)?);
    QUERIES.with(|c| {
        let mut c = c.borrow_mut();
        if c.len() > 256 {
            c.clear();
        }
        c.insert(src.to_string(), q.clone());
    });
    Ok(q)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sel(q: &str, doc: &str) -> Vec<String> {
        let v = jdai::json::parse(doc).unwrap();
        parse(q)
            .unwrap()
            .select(&v)
            .into_iter()
            .map(|(x, p)| {
                format!(
                    "{} {}",
                    crate::fmt::dump_compact(&x),
                    normalized(&p).unwrap()
                )
            })
            .collect()
    }

    #[test]
    fn basics() {
        let d = r#"{"a":[1,2,3,{"b":"x"}],"c d":{"e":null}}"#;
        assert_eq!(sel("$.a[0]", d), ["1 $['a'][0]"]);
        assert_eq!(sel("$['c d'].e", d), ["null $['c d']['e']"]);
        assert_eq!(sel("$.a[-1:]", d), [r#"{"b":"x"} $['a'][3]"#]);
        assert_eq!(
            sel("$.a[::-2]", d),
            [r#"{"b":"x"} $['a'][3]"#, "2 $['a'][1]"]
        );
        assert_eq!(sel("$..b", d), [r#""x" $['a'][3]['b']"#]);
        assert_eq!(sel("$.a[?@ > 1]", d), ["2 $['a'][1]", "3 $['a'][2]"]);
        assert_eq!(sel("$.a[?@.b]", d), [r#"{"b":"x"} $['a'][3]"#]);
        assert_eq!(
            sel("$[?length(@) == 4]", d),
            [r#"[1,2,3,{"b":"x"}] $['a']"#]
        );
        assert_eq!(
            sel("$.a[?match(@.b, '[a-z]')]", d),
            [r#"{"b":"x"} $['a'][3]"#]
        );
        assert_eq!(
            normalized(&[Value::string("a'\u{1}")]).unwrap(),
            "$['a\\'\\u0001']"
        );
    }

    #[test]
    fn rejected() {
        for q in [
            "",
            "$.",
            "$[01]",
            "$[-0]",
            "$[9007199254740992]",
            " $",
            "$ ",
            "$[?length(@.*) > 1]",
            "$[?value(@.a)]",
            "$[?@.a == @.*]",
            "$[?1]",
            "$[?count(1) == 1]",
            "$[?foo(@)]",
            "$['\\x']",
            "$[?match(@)]",
            "$. a",
        ] {
            assert!(parse(q).is_err(), "{q:?}");
        }
    }

    #[test]
    fn iregexp_translation() {
        assert_eq!(translate("a.b").unwrap(), "a[^\\n\\r]b");
        assert_eq!(translate("^$").unwrap(), "\\^\\$");
        assert!(translate("a{2,}").is_some());
        assert!(translate("(?:a)").is_none());
        assert!(translate("\\d").is_none());
        assert!(translate("[a-\\p{L}]").is_none());
        assert!(translate("\\p{Lx}").is_none());
        assert!(translate("[^-a-z-]").is_some());
    }

    #[test]
    fn nesting_is_limited() {
        let deep = format!("$[?{}@{}]", "(".repeat(5000), ")".repeat(5000));
        assert!(parse(&deep).unwrap_err().contains("nest too deeply"));
        let ok = format!("$[?{}@{}]", "(".repeat(100), ")".repeat(100));
        assert!(parse(&ok).is_ok());
    }
}
