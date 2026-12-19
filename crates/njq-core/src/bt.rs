// Copyright (c) 2026 Qianqian Fang. All rights reserved.
// Dual-licensed under BSD-3-Clause or GPL-3.0-or-later; see LICENSE_BSD.txt and LICENSE_GPLv3.txt.

//! A small backtracking regex engine for the Oniguruma features the `regex`
//! crate leaves out: look-ahead `(?=…)` `(?!…)`, look-behind `(?<=…)`
//! `(?<!…)`, back-references `\1` `\k<name>`, atomic groups `(?>…)` and
//! possessive quantifiers `*+ ++ ?+ {n,m}+`. `re` uses it only for patterns
//! the `regex` crate refuses.
//!
//! A pattern compiles to instructions run by a backtracking machine with an
//! explicit stack, so long subjects do not deepen the call stack; a look-around
//! or atomic group runs its body as a nested match. Loops whose body can match
//! empty stop when an iteration makes no progress, and a step budget turns
//! runaway backtracking into an error rather than a hang.

/// The most instructions one match may execute.
const STEP_LIMIT: u64 = 100_000_000;
/// The largest program (counted repetitions are expanded).
const MAX_INSTS: usize = 1_000_000;

#[derive(Clone, Copy, Default)]
struct Fl {
    i: bool,
    s: bool,
    m: bool,
    x: bool,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum A {
    Start,
    End,
    LineStart,
    LineEnd,
    TextEndNl,
    Word,
    NotWord,
    SearchStart,
}

#[derive(Clone, Debug)]
enum Item {
    Range(char, char),
    Perl(char),
    Posix(String, bool),
    Sub(Class),
}

#[derive(Clone, Debug)]
struct Class {
    neg: bool,
    items: Vec<Item>,
    and: Vec<Class>,
}

#[derive(Clone, Debug)]
enum Node {
    Empty,
    Char(char, bool),
    Any(bool),
    Class(Box<Class>, bool),
    Assert(A),
    Group(Option<usize>, Box<Node>),
    Look(bool, bool, Box<Node>), // behind, negated
    Atomic(Box<Node>),
    Repeat(Box<Node>, u32, Option<u32>, bool, bool), // min, max, greedy, possessive
    Backref(usize, bool),
    NamedRef(String, bool),
    Concat(Vec<Node>),
    Alt(Vec<Node>),
}

#[derive(Clone, Debug)]
enum I {
    Char(char),
    Fold(char), // a character compared case-folded
    Any,
    AnyNl,
    Class(usize, bool),
    Split(usize, usize),
    Jmp(usize),
    Save(usize),
    Assert(A),
    Backref(usize, bool),
    Look {
        behind: bool,
        neg: bool,
        len: Option<usize>,
        end: usize,
    },
    Atomic {
        end: usize,
    },
    RegSet(usize),
    RegCheck(usize),
    SubEnd,
}

/// A compiled pattern.
pub struct Prog {
    insts: Vec<I>,
    classes: Vec<Class>,
    groups: usize,
    slots: usize,
    names: Vec<Option<String>>,
}

/// Byte ranges of the groups of a match (group 0 is the whole match).
pub type Caps = Vec<Option<(usize, usize)>>;

// ---------------------------------------------------------------- parsing

struct Parser<'a> {
    c: Vec<char>,
    i: usize,
    groups: usize,
    names: Vec<Option<String>>,
    _src: &'a str,
    /// groups and classes open around the parse point
    depth: usize,
}

/// The deepest nesting of groups and classes a pattern may have.
const MAX_NESTING: usize = 1000;

fn fold(c: char) -> char {
    c.to_lowercase().next().unwrap_or(c)
}

fn is_word(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

impl Parser<'_> {
    fn peek(&self) -> Option<char> {
        self.c.get(self.i).copied()
    }

    fn eat(&mut self, c: char) -> bool {
        if self.peek() == Some(c) {
            self.i += 1;
            true
        } else {
            false
        }
    }

    fn rest_starts(&self, s: &str) -> bool {
        s.chars()
            .enumerate()
            .all(|(k, c)| self.c.get(self.i + k) == Some(&c))
    }

    fn err<T>(&self, m: &str) -> Result<T, String> {
        Err(format!("{m} at offset {}", self.i))
    }

    fn skip_x(&mut self, f: Fl) {
        if !f.x {
            return;
        }
        while let Some(c) = self.peek() {
            if c.is_whitespace() {
                self.i += 1;
            } else if c == '#' {
                while let Some(c) = self.peek() {
                    self.i += 1;
                    if c == '\n' {
                        break;
                    }
                }
            } else {
                break;
            }
        }
    }

    fn alt(&mut self, f: &mut Fl) -> Result<Node, String> {
        let mut alts = vec![self.concat(f)?];
        while self.eat('|') {
            alts.push(self.concat(f)?);
        }
        Ok(if alts.len() == 1 {
            alts.pop().unwrap()
        } else {
            Node::Alt(alts)
        })
    }

    fn concat(&mut self, f: &mut Fl) -> Result<Node, String> {
        let mut seq = Vec::new();
        loop {
            self.skip_x(*f);
            match self.peek() {
                None | Some('|') | Some(')') => break,
                _ => {}
            }
            // inline flags `(?imsx-imsx)` change the rest of the group
            if self.rest_starts("(?") {
                let save = self.i;
                self.i += 2;
                if let Some(nf) = self.flag_run(*f)? {
                    if self.eat(')') {
                        *f = nf;
                        continue;
                    }
                }
                self.i = save;
            }
            let atom = self.atom(f)?;
            let atom = self.quant(atom, *f)?;
            seq.push(atom);
        }
        Ok(match seq.len() {
            0 => Node::Empty,
            1 => seq.pop().unwrap(),
            _ => Node::Concat(seq),
        })
    }

    /// Flags `imsx-imsx` (at least one), stopping before `)` or `:`.
    fn flag_run(&mut self, mut f: Fl) -> Result<Option<Fl>, String> {
        let start = self.i;
        let mut on = true;
        while let Some(c) = self.peek() {
            match c {
                '-' => on = false,
                'i' => f.i = on,
                's' => f.s = on,
                'm' => f.m = on,
                'x' => f.x = on,
                _ => break,
            }
            self.i += 1;
        }
        if self.i == start || !matches!(self.peek(), Some(')') | Some(':')) {
            self.i = start;
            return Ok(None);
        }
        Ok(Some(f))
    }

    fn quant(&mut self, atom: Node, f: Fl) -> Result<Node, String> {
        let mut atom = atom;
        loop {
            self.skip_x(f);
            let (min, max) = match self.peek() {
                Some('{') => match self.braces() {
                    Some(r) => r,
                    None => return Ok(atom),
                },
                Some(c @ ('*' | '+' | '?')) => {
                    self.i += 1;
                    match c {
                        '*' => (0, None),
                        '+' => (1, None),
                        _ => (0, Some(1)),
                    }
                }
                _ => return Ok(atom),
            };
            if matches!(atom, Node::Assert(_) | Node::Empty) {
                return self.err("target of repeat operator is invalid");
            }
            let mut greedy = true;
            let mut possessive = false;
            if self.eat('?') {
                greedy = false;
            } else if self.eat('+') {
                possessive = true;
            }
            if let Some(m) = max {
                if m < min {
                    return self.err("upper bound below lower bound in repeat");
                }
            }
            if min > 100_000 || max.is_some_and(|m| m > 100_000) {
                return self.err("too big number for repeat range");
            }
            atom = Node::Repeat(Box::new(atom), min, max, greedy, possessive);
        }
    }

    /// `{n}`, `{n,}`, `{n,m}`, `{,m}`, consumed through `}`; None (nothing
    /// consumed) when the brace is a literal.
    fn braces(&mut self) -> Option<(u32, Option<u32>)> {
        let save = self.i;
        self.i += 1;
        let num = |p: &mut Self| -> Option<u32> {
            let s = p.i;
            while p.peek().is_some_and(|c| c.is_ascii_digit()) {
                p.i += 1;
            }
            p.c[s..p.i].iter().collect::<String>().parse().ok()
        };
        let lo = num(self);
        let r = if self.eat(',') {
            let hi = num(self);
            if lo.is_none() && hi.is_none() {
                None
            } else {
                Some((lo.unwrap_or(0), hi))
            }
        } else {
            lo.map(|n| (n, Some(n)))
        };
        match r {
            Some(r) if self.eat('}') => Some(r),
            _ => {
                self.i = save;
                None
            }
        }
    }

    fn atom(&mut self, f: &mut Fl) -> Result<Node, String> {
        let c = self.peek().unwrap();
        self.i += 1;
        Ok(match c {
            '.' => Node::Any(f.s),
            '^' => Node::Assert(if f.m { A::LineStart } else { A::Start }),
            '$' => Node::Assert(if f.m { A::LineEnd } else { A::End }),
            '[' => Node::Class(Box::new(self.class()?), f.i),
            '(' => self.group(f)?,
            '\\' => self.escape(*f)?,
            '*' | '+' | '?' => return self.err("target of repeat operator is not specified"),
            c => Node::Char(c, f.i),
        })
    }

    fn group(&mut self, f: &mut Fl) -> Result<Node, String> {
        if self.depth >= MAX_NESTING {
            return self.err("groups nest too deeply");
        }
        self.depth += 1;
        let r = crate::deep(|| self.group_(f));
        self.depth -= 1;
        r
    }

    fn group_(&mut self, f: &mut Fl) -> Result<Node, String> {
        let mut inner = *f;
        let node = if self.eat('?') {
            match self.peek() {
                Some(':') => {
                    self.i += 1;
                    Node::Group(None, Box::new(self.alt(&mut inner)?))
                }
                Some('=') | Some('!') => {
                    let neg = self.peek() == Some('!');
                    self.i += 1;
                    Node::Look(false, neg, Box::new(self.alt(&mut inner)?))
                }
                Some('>') => {
                    self.i += 1;
                    Node::Atomic(Box::new(self.alt(&mut inner)?))
                }
                Some('#') => {
                    while let Some(c) = self.peek() {
                        if c == ')' {
                            break;
                        }
                        self.i += 1;
                    }
                    Node::Empty
                }
                Some('<') if matches!(self.c.get(self.i + 1), Some('=') | Some('!')) => {
                    let neg = self.c[self.i + 1] == '!';
                    self.i += 2;
                    Node::Look(true, neg, Box::new(self.alt(&mut inner)?))
                }
                Some('<') | Some('\'') | Some('P') => {
                    if self.peek() == Some('P') {
                        self.i += 1;
                        if self.peek() != Some('<') {
                            return self.err("undefined group option");
                        }
                    }
                    let close = if self.peek() == Some('\'') { '\'' } else { '>' };
                    self.i += 1;
                    let s = self.i;
                    while self.peek().is_some_and(|c| c != close) {
                        self.i += 1;
                    }
                    let name: String = self.c[s..self.i].iter().collect();
                    if !self.eat(close) || name.is_empty() || !name.chars().all(is_word) {
                        return self.err("invalid group name");
                    }
                    self.groups += 1;
                    let k = self.groups;
                    self.names.push(Some(name));
                    Node::Group(Some(k), Box::new(self.alt(&mut inner)?))
                }
                _ => match self.flag_run(*f)? {
                    Some(nf) if self.eat(':') => {
                        let mut nf = nf;
                        Node::Group(None, Box::new(self.alt(&mut nf)?))
                    }
                    _ => return self.err("undefined group option"),
                },
            }
        } else {
            self.groups += 1;
            let k = self.groups;
            self.names.push(None);
            Node::Group(Some(k), Box::new(self.alt(&mut inner)?))
        };
        if !self.eat(')') {
            return self.err("end pattern with unmatched parenthesis");
        }
        Ok(node)
    }

    fn hex(&mut self, n: usize) -> Result<char, String> {
        let s = self.i;
        while self.i < s + n && self.peek().is_some_and(|c| c.is_ascii_hexdigit()) {
            self.i += 1;
        }
        let t: String = self.c[s..self.i].iter().collect();
        u32::from_str_radix(&t, 16)
            .ok()
            .and_then(char::from_u32)
            .map_or_else(|| self.err("invalid code point value"), Ok)
    }

    /// A character escape (shared by classes), or None for other escapes.
    fn char_escape(&mut self, c: char) -> Result<Option<char>, String> {
        Ok(Some(match c {
            't' => '\t',
            'n' => '\n',
            'r' => '\r',
            'f' => '\x0c',
            'v' => '\x0b',
            'a' => '\x07',
            'e' => '\x1b',
            '0' => {
                let s = self.i;
                while self.i < s + 2 && self.peek().is_some_and(|c| ('0'..='7').contains(&c)) {
                    self.i += 1;
                }
                let t: String = self.c[s..self.i].iter().collect();
                char::from(u8::from_str_radix(if t.is_empty() { "0" } else { &t }, 8).unwrap_or(0))
            }
            'x' => {
                if self.eat('{') {
                    let ch = self.hex(8)?;
                    if !self.eat('}') {
                        return self.err("invalid code point value");
                    }
                    ch
                } else {
                    self.hex(2)?
                }
            }
            'u' => self.hex(4)?,
            c if c.is_ascii_alphanumeric() => return Ok(None),
            c => c,
        }))
    }

    fn escape(&mut self, f: Fl) -> Result<Node, String> {
        let Some(c) = self.peek() else {
            return self.err("end pattern at escape");
        };
        self.i += 1;
        Ok(match c {
            'd' | 'D' | 'w' | 'W' | 's' | 'S' | 'h' | 'H' => Node::Class(
                Box::new(Class {
                    neg: false,
                    items: vec![Item::Perl(c)],
                    and: vec![],
                }),
                false,
            ),
            'b' => Node::Assert(A::Word),
            'B' => Node::Assert(A::NotWord),
            'A' => Node::Assert(A::Start),
            'z' => Node::Assert(A::End),
            'Z' => Node::Assert(A::TextEndNl),
            'G' => Node::Assert(A::SearchStart),
            '1'..='9' => {
                let s = self.i - 1;
                while self.peek().is_some_and(|c| c.is_ascii_digit()) {
                    self.i += 1;
                }
                let Ok(n) = self.c[s..self.i]
                    .iter()
                    .collect::<String>()
                    .parse::<usize>()
                else {
                    return self.err("invalid backref number/name");
                };
                Node::Backref(n, f.i)
            }
            'k' => {
                let close = match self.peek() {
                    Some('<') => '>',
                    Some('\'') => '\'',
                    _ => return self.err("invalid backref"),
                };
                self.i += 1;
                let s = self.i;
                while self.peek().is_some_and(|c| c != close) {
                    self.i += 1;
                }
                let name: String = self.c[s..self.i].iter().collect();
                if !self.eat(close) {
                    return self.err("invalid backref");
                }
                match name.parse::<usize>() {
                    Ok(n) => Node::Backref(n, f.i),
                    Err(_) => Node::NamedRef(name, f.i),
                }
            }
            c => match self.char_escape(c)? {
                Some(ch) => Node::Char(ch, f.i),
                None => return self.err(&format!("undefined escape \\{c}")),
            },
        })
    }

    /// A bracket class, after the `[`.
    fn class(&mut self) -> Result<Class, String> {
        if self.depth >= MAX_NESTING {
            return self.err("classes nest too deeply");
        }
        self.depth += 1;
        let r = crate::deep(|| self.class_());
        self.depth -= 1;
        r
    }

    fn class_(&mut self) -> Result<Class, String> {
        let mut cl = Class {
            neg: self.eat('^'),
            items: vec![],
            and: vec![],
        };
        let mut first = true;
        loop {
            let Some(c) = self.peek() else {
                return self.err("premature end of char-class");
            };
            if c == ']' && !first {
                self.i += 1;
                return Ok(cl);
            }
            first = false;
            if self.rest_starts("&&") {
                self.i += 2;
                let mut rhs = Class {
                    neg: false,
                    items: vec![],
                    and: vec![],
                };
                // the right side runs to the end of this class
                while self.peek().is_some_and(|c| c != ']') && !self.rest_starts("&&") {
                    let it = self.class_item()?;
                    rhs.items.push(it);
                }
                cl.and.push(rhs);
                continue;
            }
            let it = self.class_item()?;
            cl.items.push(it);
        }
    }

    fn class_char(&mut self) -> Result<Result<char, Item>, String> {
        let c = self.peek().unwrap();
        self.i += 1;
        if c != '\\' {
            return Ok(Ok(c));
        }
        let Some(e) = self.peek() else {
            return self.err("premature end of char-class");
        };
        self.i += 1;
        if "dDwWsShH".contains(e) {
            return Ok(Err(Item::Perl(e)));
        }
        if e == 'b' {
            return Ok(Ok('\x08'));
        }
        match self.char_escape(e)? {
            Some(ch) => Ok(Ok(ch)),
            None => self.err(&format!("undefined escape \\{e} in char-class")),
        }
    }

    fn class_item(&mut self) -> Result<Item, String> {
        if self.rest_starts("[:") {
            let s = self.i + 2;
            let mut k = s;
            while k < self.c.len() && self.c[k] != ':' && self.c[k] != ']' {
                k += 1;
            }
            if self.c.get(k) == Some(&':') && self.c.get(k + 1) == Some(&']') {
                let mut name: String = self.c[s..k].iter().collect();
                let neg = name.starts_with('^');
                if neg {
                    name.remove(0);
                }
                self.i = k + 2;
                return Ok(Item::Posix(name, neg));
            }
        }
        if self.peek() == Some('[') {
            self.i += 1;
            return Ok(Item::Sub(self.class()?));
        }
        let lo = match self.class_char()? {
            Ok(c) => c,
            Err(item) => return Ok(item),
        };
        if self.peek() == Some('-') && !matches!(self.c.get(self.i + 1), Some(']') | None) {
            self.i += 1;
            let hi = match self.class_char()? {
                Ok(c) => c,
                Err(_) => return self.err("char-class value at end of range"),
            };
            if hi < lo {
                return self.err("empty range in char class");
            }
            return Ok(Item::Range(lo, hi));
        }
        Ok(Item::Range(lo, lo))
    }
}

impl Class {
    fn has(&self, c: char, icase: bool) -> bool {
        let one = |c: char| {
            self.items.iter().any(|it| it.has(c)) && self.and.iter().all(|k| k.has(c, false))
        };
        let mut r = one(c);
        if !r && icase {
            r = c.to_lowercase().any(one) || c.to_uppercase().any(one);
        }
        r != self.neg
    }
}

impl Item {
    fn has(&self, c: char) -> bool {
        match self {
            Item::Range(a, b) => *a <= c && c <= *b,
            Item::Perl(k) => {
                let r = match k.to_ascii_lowercase() {
                    'd' => c.is_ascii_digit() || (!c.is_ascii() && c.is_numeric()),
                    'w' => is_word(c),
                    's' => c.is_whitespace(),
                    _ => c.is_ascii_hexdigit(),
                };
                r != k.is_ascii_uppercase()
            }
            Item::Posix(n, neg) => {
                let r = match n.as_str() {
                    "alpha" => c.is_alphabetic(),
                    "digit" => c.is_ascii_digit(),
                    "alnum" => c.is_alphanumeric(),
                    "upper" => c.is_uppercase(),
                    "lower" => c.is_lowercase(),
                    "space" => c.is_whitespace(),
                    "blank" => c == ' ' || c == '\t',
                    "punct" => c.is_ascii_punctuation(),
                    "cntrl" => c.is_control(),
                    "xdigit" => c.is_ascii_hexdigit(),
                    "word" => is_word(c),
                    "ascii" => c.is_ascii(),
                    "print" => !c.is_control(),
                    "graph" => !c.is_control() && !c.is_whitespace(),
                    _ => false,
                };
                r != *neg
            }
            Item::Sub(k) => k.has(c, false),
        }
    }
}

// ---------------------------------------------------------------- compiling

struct Comp<'a> {
    insts: Vec<I>,
    classes: Vec<Class>,
    regs: usize,
    names: &'a [Option<String>],
    groups: usize,
}

fn nullable(n: &Node) -> bool {
    crate::deep(|| match n {
        Node::Char(..) | Node::Any(_) | Node::Class(..) => false,
        Node::Group(_, x) | Node::Atomic(x) => nullable(x),
        Node::Repeat(x, min, ..) => *min == 0 || nullable(x),
        Node::Concat(v) => v.iter().all(nullable),
        Node::Alt(v) => v.iter().any(nullable),
        _ => true,
    })
}

/// The width in characters every match of `n` has, if there is one.
fn width(n: &Node) -> Option<usize> {
    crate::deep(|| match n {
        Node::Char(..) | Node::Any(_) | Node::Class(..) => Some(1),
        Node::Empty | Node::Assert(_) | Node::Look(..) => Some(0),
        Node::Group(_, x) | Node::Atomic(x) => width(x),
        Node::Repeat(x, min, Some(max), ..) if min == max => Some(width(x)? * *min as usize),
        Node::Concat(v) => v.iter().map(width).sum(),
        Node::Alt(v) => {
            let w = width(&v[0])?;
            v.iter().all(|x| width(x) == Some(w)).then_some(w)
        }
        _ => None,
    })
}

impl Comp<'_> {
    fn emit(&mut self, i: I) -> Result<usize, String> {
        if self.insts.len() >= MAX_INSTS {
            return Err("regex is too big".into());
        }
        self.insts.push(i);
        Ok(self.insts.len() - 1)
    }

    fn here(&self) -> usize {
        self.insts.len()
    }

    fn node(&mut self, n: &Node) -> Result<(), String> {
        crate::deep(|| {
            match n {
                Node::Empty => {}
                Node::Char(c, false) => {
                    self.emit(I::Char(*c))?;
                }
                Node::Char(c, true) => {
                    self.emit(I::Fold(fold(*c)))?;
                }
                Node::Any(nl) => {
                    self.emit(if *nl { I::AnyNl } else { I::Any })?;
                }
                Node::Class(c, icase) => {
                    self.classes.push((**c).clone());
                    self.emit(I::Class(self.classes.len() - 1, *icase))?;
                }
                Node::Assert(a) => {
                    self.emit(I::Assert(*a))?;
                }
                Node::Group(None, x) => self.node(x)?,
                Node::Group(Some(k), x) => {
                    self.emit(I::Save(2 * k))?;
                    self.node(x)?;
                    self.emit(I::Save(2 * k + 1))?;
                }
                Node::Look(behind, neg, x) => {
                    let len = if *behind { width(x) } else { None };
                    let at = self.emit(I::SubEnd)?;
                    self.node(x)?;
                    self.emit(I::SubEnd)?;
                    let end = self.here();
                    self.insts[at] = I::Look {
                        behind: *behind,
                        neg: *neg,
                        len,
                        end,
                    };
                }
                Node::Atomic(x) => self.atomic(|c| c.node(x))?,
                Node::Repeat(x, min, max, greedy, true) => {
                    let (min, max, greedy) = (*min, *max, *greedy);
                    self.atomic(|c| c.repeat(x, min, max, greedy))?;
                }
                Node::Repeat(x, min, max, greedy, false) => self.repeat(x, *min, *max, *greedy)?,
                Node::Backref(k, icase) => {
                    if *k > self.groups {
                        return Err("invalid backref number/name".into());
                    }
                    self.emit(I::Backref(*k, *icase))?;
                }
                Node::NamedRef(name, icase) => {
                    // the last group of that name, as Oniguruma resolves it
                    let k = self
                        .names
                        .iter()
                        .rposition(|n| n.as_deref() == Some(name.as_str()))
                        .ok_or("undefined name reference")?;
                    self.emit(I::Backref(k + 1, *icase))?;
                }
                Node::Concat(v) => {
                    for x in v {
                        self.node(x)?;
                    }
                }
                Node::Alt(v) => {
                    let mut jumps = Vec::new();
                    for (k, x) in v.iter().enumerate() {
                        if k + 1 < v.len() {
                            let split = self.emit(I::Split(0, 0))?;
                            self.node(x)?;
                            jumps.push(self.emit(I::Jmp(0))?);
                            let next = self.here();
                            self.insts[split] = I::Split(split + 1, next);
                        } else {
                            self.node(x)?;
                        }
                    }
                    let end = self.here();
                    for j in jumps {
                        self.insts[j] = I::Jmp(end);
                    }
                }
            }
            Ok(())
        })
    }

    fn atomic(&mut self, body: impl FnOnce(&mut Self) -> Result<(), String>) -> Result<(), String> {
        let at = self.emit(I::SubEnd)?;
        body(self)?;
        self.emit(I::SubEnd)?;
        let end = self.here();
        self.insts[at] = I::Atomic { end };
        Ok(())
    }

    fn repeat(&mut self, x: &Node, min: u32, max: Option<u32>, greedy: bool) -> Result<(), String> {
        for _ in 0..min {
            self.node(x)?;
        }
        let split = |a, b| {
            if greedy {
                I::Split(a, b)
            } else {
                I::Split(b, a)
            }
        };
        match max {
            None => {
                let guard = nullable(x);
                let top = self.emit(I::Split(0, 0))?;
                let reg = self.regs;
                if guard {
                    self.regs += 1;
                    self.emit(I::RegSet(reg))?;
                }
                self.node(x)?;
                if guard {
                    self.emit(I::RegCheck(reg))?;
                }
                self.emit(I::Jmp(top))?;
                let end = self.here();
                self.insts[top] = split(top + 1, end);
            }
            Some(max) => {
                // x? nested: (x(x(x)?)?)?
                let mut splits = Vec::new();
                for _ in min..max {
                    splits.push(self.emit(I::Split(0, 0))?);
                    self.node(x)?;
                }
                let end = self.here();
                for s in splits {
                    self.insts[s] = split(s + 1, end);
                }
            }
        }
        Ok(())
    }
}

impl Prog {
    /// Compile `pat` with jq's flags: `i` case-insensitive, `x` extended,
    /// `s` dot matches newline, `m` line anchors.
    pub fn new(
        pat: &str,
        icase: bool,
        extended: bool,
        dotall: bool,
        multiline: bool,
    ) -> Result<Prog, String> {
        let mut p = Parser {
            c: pat.chars().collect(),
            i: 0,
            groups: 0,
            names: Vec::new(),
            _src: pat,
            depth: 0,
        };
        let mut f = Fl {
            i: icase,
            s: dotall,
            m: multiline,
            x: extended,
        };
        let node = p.alt(&mut f)?;
        if p.i < p.c.len() {
            return p.err("unmatched close parenthesis");
        }
        let groups = p.groups;
        let mut c = Comp {
            insts: Vec::new(),
            classes: Vec::new(),
            regs: 0,
            names: &p.names,
            groups,
        };
        c.node(&node)?;
        c.emit(I::SubEnd)?;
        let (insts, classes, regs) = (c.insts, c.classes, c.regs);
        let mut names = vec![None];
        names.extend(p.names);
        Ok(Prog {
            insts,
            classes,
            groups,
            slots: 2 * (groups + 1) + regs,
            names,
        })
    }

    /// Group names (index 0, the whole match, has none).
    pub fn names(&self) -> &[Option<String>] {
        &self.names
    }

    /// The first match starting at or after byte `start`.
    pub fn captures_at(&self, text: &str, start: usize) -> Result<Option<Caps>, String> {
        let mut m = Machine {
            p: self,
            t: text,
            start,
            steps: 0,
        };
        let mut slots = vec![None; self.slots];
        let mut s = start;
        loop {
            slots.iter_mut().for_each(|x| *x = None);
            if let Some(e) = m.run(0, s, &mut slots, None)? {
                let mut caps = vec![Some((s, e))];
                for k in 1..=self.groups {
                    caps.push(match (slots[2 * k], slots[2 * k + 1]) {
                        (Some(a), Some(b)) if a <= b => Some((a, b)),
                        _ => None,
                    });
                }
                return Ok(Some(caps));
            }
            match text[s..].chars().next() {
                Some(c) => s += c.len_utf8(),
                None => return Ok(None),
            }
        }
    }
}

// ---------------------------------------------------------------- matching

struct Machine<'a> {
    p: &'a Prog,
    t: &'a str,
    start: usize,
    steps: u64,
}

enum Fr {
    Alt(usize, usize),
    Restore(usize, Option<usize>),
}

impl Machine<'_> {
    fn next_char(&self, pos: usize) -> Option<char> {
        self.t[pos..].chars().next()
    }

    fn prev_char(&self, pos: usize) -> Option<char> {
        self.t[..pos].chars().next_back()
    }

    fn assert(&self, a: A, pos: usize) -> bool {
        let n = self.t.len();
        let word = |c: Option<char>| c.is_some_and(is_word);
        match a {
            A::Start => pos == 0,
            A::End => pos == n,
            A::LineStart => pos == 0 || self.t.as_bytes()[pos - 1] == b'\n',
            A::LineEnd => pos == n || self.t.as_bytes()[pos] == b'\n',
            A::TextEndNl => pos == n || (pos + 1 == n && self.t.as_bytes()[pos] == b'\n'),
            A::Word => word(self.prev_char(pos)) != word(self.next_char(pos)),
            A::NotWord => word(self.prev_char(pos)) == word(self.next_char(pos)),
            A::SearchStart => pos == self.start,
        }
    }

    /// Run the program from `pc` at `pos`; Some(end) on reaching its `SubEnd`
    /// (at `end_at`, when given). On success `slots` hold the match's groups.
    fn run(
        &mut self,
        pc: usize,
        pos: usize,
        slots: &mut [Option<usize>],
        end_at: Option<usize>,
    ) -> Result<Option<usize>, String> {
        let mut stack: Vec<Fr> = Vec::new();
        let (mut pc, mut pos) = (pc, pos);
        loop {
            self.steps += 1;
            if self.steps > STEP_LIMIT {
                return Err("regex match is too complex (backtracking limit reached)".into());
            }
            let ok = match &self.p.insts[pc] {
                I::Char(c) => match self.next_char(pos) {
                    Some(x) if x == *c => {
                        pos += x.len_utf8();
                        true
                    }
                    _ => false,
                },
                I::Fold(c) => match self.next_char(pos) {
                    Some(x) if fold(x) == *c => {
                        pos += x.len_utf8();
                        true
                    }
                    _ => false,
                },
                I::Any | I::AnyNl => match self.next_char(pos) {
                    Some(x) if x != '\n' || matches!(self.p.insts[pc], I::AnyNl) => {
                        pos += x.len_utf8();
                        true
                    }
                    _ => false,
                },
                I::Class(k, icase) => match self.next_char(pos) {
                    Some(x) if self.p.classes[*k].has(x, *icase) => {
                        pos += x.len_utf8();
                        true
                    }
                    _ => false,
                },
                I::Split(a, b) => {
                    stack.push(Fr::Alt(*b, pos));
                    pc = *a;
                    continue;
                }
                I::Jmp(a) => {
                    pc = *a;
                    continue;
                }
                I::Save(k) | I::RegSet(k) => {
                    let k = if matches!(self.p.insts[pc], I::RegSet(_)) {
                        2 * (self.p.groups + 1) + k
                    } else {
                        *k
                    };
                    stack.push(Fr::Restore(k, slots[k]));
                    slots[k] = Some(pos);
                    true
                }
                I::RegCheck(k) => slots[2 * (self.p.groups + 1) + k] != Some(pos),
                I::Assert(a) => self.assert(*a, pos),
                I::Backref(k, icase) => match (slots[2 * k], slots[2 * k + 1]) {
                    (Some(a), Some(b)) if a <= b => {
                        let want = &self.t[a..b];
                        let have = &self.t[pos..];
                        if *icase {
                            let mut h = have.char_indices();
                            let mut used = 0;
                            let mut same = true;
                            for w in want.chars() {
                                match h.next() {
                                    Some((i, x)) if fold(x) == fold(w) => used = i + x.len_utf8(),
                                    _ => {
                                        same = false;
                                        break;
                                    }
                                }
                            }
                            if same {
                                pos += used;
                            }
                            same
                        } else if have.starts_with(want) {
                            pos += want.len();
                            true
                        } else {
                            false
                        }
                    }
                    // a group that did not take part fails, as in Oniguruma
                    _ => false,
                },
                I::Look {
                    behind,
                    neg,
                    len,
                    end,
                } => {
                    let (behind, neg, len, end) = (*behind, *neg, *len, *end);
                    let mut trial = slots.to_vec();
                    let found = if behind {
                        self.behind(pc + 1, pos, len, &mut trial)?
                    } else {
                        self.run(pc + 1, pos, &mut trial, None)?.is_some()
                    };
                    if found && !neg {
                        self.adopt(slots, &trial, &mut stack);
                    }
                    pc = end;
                    if found != neg {
                        continue;
                    }
                    false
                }
                I::Atomic { end } => {
                    let end = *end;
                    let mut trial = slots.to_vec();
                    match self.run(pc + 1, pos, &mut trial, None)? {
                        Some(p) => {
                            self.adopt(slots, &trial, &mut stack);
                            pos = p;
                            pc = end;
                            continue;
                        }
                        None => false,
                    }
                }
                I::SubEnd => {
                    if end_at.is_none_or(|e| e == pos) {
                        return Ok(Some(pos));
                    }
                    false
                }
            };
            if ok {
                pc += 1;
                continue;
            }
            // fail: undo slots back to the last choice point
            loop {
                match stack.pop() {
                    None => return Ok(None),
                    Some(Fr::Restore(k, v)) => slots[k] = v,
                    Some(Fr::Alt(a, p)) => {
                        pc = a;
                        pos = p;
                        break;
                    }
                }
            }
        }
    }

    /// A look-behind body ending exactly at `pos`: from `len` characters back
    /// when its width is fixed, else from each earlier position, nearest first.
    fn behind(
        &mut self,
        pc: usize,
        pos: usize,
        len: Option<usize>,
        slots: &mut [Option<usize>],
    ) -> Result<bool, String> {
        let base = slots.to_vec();
        let mut from = pos;
        let mut back = 0usize;
        loop {
            if len.is_none_or(|l| l == back) {
                slots.copy_from_slice(&base);
                if self.run(pc, from, slots, Some(pos))?.is_some() {
                    return Ok(true);
                }
                if len.is_some() {
                    return Ok(false);
                }
            }
            match self.prev_char(from) {
                Some(c) => {
                    from -= c.len_utf8();
                    back += 1;
                }
                None => return Ok(false),
            }
        }
    }

    /// Take the slots a nested match set, undoably.
    fn adopt(&self, slots: &mut [Option<usize>], trial: &[Option<usize>], stack: &mut Vec<Fr>) {
        for (k, (s, t)) in slots.iter_mut().zip(trial).enumerate() {
            if s != t {
                stack.push(Fr::Restore(k, *s));
                *s = *t;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn find(pat: &str, text: &str) -> Option<Vec<Option<String>>> {
        let p = Prog::new(pat, false, false, false, false).unwrap();
        p.captures_at(text, 0).unwrap().map(|c| {
            c.into_iter()
                .map(|g| g.map(|(a, b)| text[a..b].to_string()))
                .collect()
        })
    }

    fn whole(pat: &str, text: &str) -> Option<String> {
        find(pat, text).and_then(|c| c[0].clone())
    }

    #[test]
    fn basics() {
        assert_eq!(whole("a+b", "xaaab"), Some("aaab".into()));
        assert_eq!(whole("a+?", "aaa"), Some("a".into()));
        assert_eq!(whole("a{2,3}", "aaaa"), Some("aaa".into()));
        assert_eq!(whole("a{2,3}?", "aaaa"), Some("aa".into()));
        assert_eq!(whole("x{,2}y", "xxxy"), Some("xxy".into()));
        assert_eq!(whole("a{x", "a{x"), Some("a{x".into()));
        assert_eq!(whole("[a-c&&[^b]]+", "abcac"), Some("a".into()));
        assert_eq!(whole("[[:digit:]x]+", "ab1x2"), Some("1x2".into()));
        assert_eq!(whole("\\d+\\.\\d", "v 12.5"), Some("12.5".into()));
        assert_eq!(whole("(?i)ÄB", "xäb"), Some("äb".into()));
        assert_eq!(whole("a(?i:b)c", "aBc aBC"), Some("aBc".into()));
        assert_eq!(whole("cat|dog", "hotdog"), Some("dog".into()));
        assert_eq!(whole("^b", "ab"), None);
        assert_eq!(whole("\\bfoo\\b", "afoo foo"), Some("foo".into()));
        assert_eq!(whole("(?x) a b # c\n c", "abc"), Some("abc".into()));
        assert_eq!(whole("(a*)*b", "aab"), Some("aab".into()));
        assert_eq!(whole("(a|)*c", "aac"), Some("aac".into()));
        assert_eq!(whole("\\x41\\u00e9\\x{1F600}", "Aé😀"), Some("Aé😀".into()));
    }

    #[test]
    fn oniguruma_features() {
        // look-ahead and look-behind
        assert_eq!(whole("foo(?=bar)", "foobaz foobar"), Some("foo".into()));
        assert_eq!(
            find("\\w+(?=bar)", "foobaz quxbar").unwrap()[0],
            Some("qux".into())
        );
        assert_eq!(whole("foo(?!bar)", "foobar foobaz"), Some("foo".into()));
        assert_eq!(whole("(?<=\\$)\\d+", "a1 $42"), Some("42".into()));
        assert_eq!(whole("(?<!\\$)\\b\\d+", "$1 22"), Some("22".into()));
        assert_eq!(whole("(?<=ab|c)d", "abd"), Some("d".into()));
        assert_eq!(whole("(?<=a+)b", "aaab"), Some("b".into()));
        // back-references
        assert_eq!(whole("(\\w)\\1", "abccd"), Some("cc".into()));
        assert_eq!(
            whole("(?<q>['\"]).*?\\k<q>", "say \"hi\" 'yo'"),
            Some("\"hi\"".into())
        );
        assert_eq!(whole("(?i)(a)\\1", "aA"), Some("aA".into()));
        assert_eq!(whole("(a)|b\\1", "b"), None);
        // captures made inside a look-ahead are kept
        assert_eq!(
            find("(?=(\\d+))\\d", "x123").unwrap()[1],
            Some("123".into())
        );
        // atomic groups and possessive quantifiers give up no characters
        assert_eq!(whole("(?>a+)b", "aaab"), Some("aaab".into()));
        assert_eq!(whole("(?>a+)a", "aaaa"), None);
        assert_eq!(whole("a++a", "aaaa"), None);
        assert_eq!(whole("a*+b", "aab"), Some("aab".into()));
        // a group that did not take part leaves None
        assert_eq!(find("(a)?b", "b").unwrap()[1], None);
    }

    #[test]
    fn errors_and_limits() {
        for bad in [
            "(a",
            "a)",
            "*a",
            "[a",
            "\\k<nope>",
            "(?<n>a)\\2",
            "a{3,2}",
            "(?Q)",
            "\\99999999999999999999999",
            "\\k<99999999999999999999>",
        ] {
            assert!(Prog::new(bad, false, false, false, false).is_err(), "{bad}");
        }
        let p = Prog::new("(a*)*\\1c", false, false, false, false).unwrap();
        let r = p.captures_at(&"a".repeat(40), 0);
        assert!(r.is_err() || r.unwrap().is_none());
        // a long subject needs no deep call stack
        let long = "ab".repeat(200_000);
        assert_eq!(whole("(?:ab)*(?=$)", &long).map(|s| s.len()), Some(400_000));
    }
    fn flags(pat: &str, text: &str, i: bool, m: bool) -> Option<String> {
        let p = Prog::new(pat, i, false, false, m).unwrap();
        p.captures_at(text, 0)
            .unwrap()
            .and_then(|c| c[0].map(|(a, b)| text[a..b].to_string()))
    }

    #[test]
    fn syntax_corners() {
        // inline flags on and off, scoped and to the end of the group
        assert_eq!(whole("(?i-s:A.)", "xa\nab"), Some("ab".into()));
        assert_eq!(whole("(?s)a.b", "a\nb"), Some("a\nb".into()));
        assert_eq!(whole("(?m)^b$", "a\nb\nc"), Some("b".into()));
        assert_eq!(flags("^b$", "a\nb", false, true), Some("b".into()));
        assert_eq!(flags("B", "ab", true, false), Some("b".into()));
        // comments, named-group spellings, literal braces
        assert_eq!(whole("a(?#note)b", "ab"), Some("ab".into()));
        assert_eq!(
            find("(?P<x>a)(?'y'b)\\k'x'", "aba").unwrap()[2],
            Some("b".into())
        );
        assert_eq!(whole("a{,}", "a{,}"), Some("a{,}".into()));
        // escapes
        assert_eq!(
            whole("\\t\\n\\r\\f\\v\\e\\a", "\t\n\r\x0c\x0b\x1b\x07"),
            Some("\t\n\r\x0c\x0b\x1b\x07".into())
        );
        assert_eq!(whole("\\0\\012\\x41", "\0\nA"), Some("\0\nA".into()));
        assert_eq!(whole("\\.\\*", "a.*"), Some(".*".into()));
        assert_eq!(whole("\\s\\h+", "x 1f"), Some(" 1f".into()));
        assert_eq!(whole("\\S\\H", " zq"), Some("zq".into()));
        // classes
        assert_eq!(
            whole("[\\d\\b\\t\\x41-]+", "x1\x08\tA-"),
            Some("1\x08\tA-".into())
        );
        assert_eq!(whole("[[:^alpha:]]+", "ab12c"), Some("12".into()));
        for (c, text) in [
            ("alnum", "a1"),
            ("upper", "A"),
            ("lower", "a"),
            ("space", " "),
            ("blank", "\t"),
            ("punct", "!"),
            ("cntrl", "\x01"),
            ("xdigit", "f"),
            ("word", "_"),
            ("ascii", "~"),
            ("print", "a"),
            ("graph", "a"),
        ] {
            assert!(whole(&format!("[[:{c}:]]"), text).is_some(), "{c}");
        }
        assert_eq!(whole("[[:nope:]]", "a"), None);
        assert_eq!(whole("[:x]", ":"), Some(":".into()));
        assert_eq!(flags("[a-z]+", "QR", true, false), Some("QR".into()));
        assert_eq!(whole("[\\s]", "x y"), Some(" ".into()));
        // assertions
        assert_eq!(whole("a\\B", "ab a"), Some("a".into()));
        assert_eq!(whole("b\\Z", "ab\n"), Some("b".into()));
        assert_eq!(whole("\\Gb", "ab"), None);
        // look-behind widths through groups, atomic groups, counted repeats
        assert_eq!(whole("(?<=(?:ab){2})c", "ababc"), Some("c".into()));
        assert_eq!(whole("(?<=(?>a)|b)c", "bc"), Some("c".into()));
        assert_eq!(whole("(?<=a|bc)d", "bcd"), Some("d".into()));
        // a back-reference that fails half way, case-blind
        assert_eq!(
            flags("(ab)\\1", "abAc abAB", true, false),
            Some("abAB".into())
        );
        assert_eq!(whole("(a)?\\1b", "b"), None);
    }

    #[test]
    fn syntax_errors() {
        for bad in [
            "a{100001}",
            "(?P=x)",
            "(?<a-b>x)",
            "(?<>x)",
            "\\x{110000}",
            "\\kx",
            "\\k<x",
            "\\q",
            "[\\q]",
            "[\\",
            "[a-\\d]",
            "[z-a]",
            "\\",
            "(?i",
            "\\k<1>",
            "(?:a{1000}){1000}",
        ] {
            assert!(Prog::new(bad, false, false, false, false).is_err(), "{bad}");
        }
    }

    #[test]
    fn nesting_is_limited() {
        let deep = format!("{}x{}", "(".repeat(5000), ")".repeat(5000));
        assert!(Prog::new(&deep, false, false, false, false)
            .err()
            .unwrap()
            .contains("nest too deeply"));
        let deep = format!("{}x{}", "[".repeat(5000), "]".repeat(5000));
        assert!(Prog::new(&deep, false, false, false, false)
            .err()
            .unwrap()
            .contains("nest too deeply"));
        let ok = format!("{}x{}", "(".repeat(500), ")".repeat(500));
        assert!(Prog::new(&ok, false, false, false, false).is_ok());
    }
}
