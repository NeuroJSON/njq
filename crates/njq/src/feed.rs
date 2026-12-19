// Copyright (c) 2026 Qianqian Fang. All rights reserved.
// Dual-licensed under BSD-3-Clause or GPL-3.0-or-later; see LICENSE_BSD.txt and LICENSE_GPLv3.txt.

//! Lazy input: files are opened one at a time and their values parsed on
//! demand; standard input is read in chunks, so a value is filtered as soon
//! as it has arrived (`tail -f log | njq .`).

use std::collections::VecDeque;
use std::io::Read;

use jdai::api::{self, Format};
use jdai::Value;
use njq_core::plan::{key_of, skeleton, Step};
use njq_core::Program;

/// One input value: (file label, format, value or parse error).
pub type Item = (String, Format, Result<Value, String>);

const CHUNK: usize = 1 << 16;

/// Where a value of a JSON text ends, found incrementally so that waiting
/// for more of standard input never re-scans what has been seen.
#[derive(Default)]
struct Scan {
    pos: usize,
    depth: u32,
    in_str: bool,
    esc: bool,
    scalar: bool,
    started: bool,
}

impl Scan {
    /// The end of the value starting at `at`, if all of it is in `buf`.
    fn end(&mut self, buf: &[u8], at: usize) -> Option<usize> {
        if !self.started {
            *self = Scan {
                pos: at,
                started: true,
                ..Default::default()
            };
        }
        while self.pos < buf.len() {
            let c = buf[self.pos];
            self.pos += 1;
            if self.in_str {
                if self.esc {
                    self.esc = false;
                } else if c == b'\\' {
                    self.esc = true;
                } else if c == b'"' {
                    self.in_str = false;
                    if self.depth == 0 {
                        return Some(self.pos);
                    }
                }
                continue;
            }
            if self.scalar {
                if c.is_ascii_whitespace() || b"[]{},\":".contains(&c) {
                    return Some(self.pos - 1);
                }
                continue;
            }
            match c {
                b'"' => self.in_str = true,
                b'[' | b'{' => self.depth += 1,
                b']' | b'}' => {
                    self.depth = self.depth.saturating_sub(1);
                    if self.depth == 0 {
                        return Some(self.pos);
                    }
                }
                _ if self.depth == 0 => {
                    if c.is_ascii_whitespace() {
                        continue;
                    }
                    self.scalar = true;
                }
                _ => {}
            }
        }
        None
    }
}

/// The input being read: its bytes so far and where parsing has got to.
struct Reader {
    label: String,
    fmt: Format,
    buf: Vec<u8>,
    at: usize,
    src: Option<Box<dyn Read>>,
    scan: Scan,
    /// bytes still needed before parsing a binary value is retried
    want: usize,
    first: bool,
    done: bool,
    /// the leading path of the program, for a keyed read of a JSON-Mmap input
    lazy: Vec<Step>,
    /// where the last value ended in `buf`, for error locations
    end: usize,
    /// newlines in `buf[..counted]` plus those of bytes already dropped
    lines: usize,
    counted: usize,
}

impl Reader {
    /// The line count jq gives in error locations: jq hands its parser one
    /// line at a time, so the lines through the one where the last value
    /// ended (a last line without a newline does not count).
    fn line(&mut self) -> usize {
        let end = self.end.min(self.buf.len());
        self.line_upto(end) + usize::from(self.buf[end..].contains(&b'\n'))
    }

    /// Count newlines up to `k` (before bytes there are dropped).
    fn line_upto(&mut self, k: usize) -> usize {
        if k > self.counted {
            self.lines += self.buf[self.counted..k]
                .iter()
                .filter(|&&b| b == b'\n')
                .count();
            self.counted = k;
        }
        self.lines
    }

    fn eof(&self) -> bool {
        self.src.is_none()
    }

    /// Read once more (at least `min` bytes unless the input ends).
    fn fill(&mut self, min: usize) -> Result<(), String> {
        if self.at > CHUNK && self.at * 2 > self.buf.len() {
            let _ = self.line_upto(self.at);
            self.buf.drain(..self.at);
            self.counted -= self.counted.min(self.at);
            self.end -= self.end.min(self.at);
            self.scan.pos -= self.scan.pos.min(self.at);
            self.at = 0;
        }
        let target = self.buf.len() + min.max(1);
        while let Some(src) = self.src.as_mut() {
            let n0 = self.buf.len();
            self.buf.resize(n0 + CHUNK.max(min), 0);
            let r = src.read(&mut self.buf[n0..]);
            match r {
                Ok(0) => {
                    self.buf.truncate(n0);
                    self.src = None;
                }
                Ok(n) => self.buf.truncate(n0 + n),
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {
                    self.buf.truncate(n0);
                }
                Err(e) => {
                    self.buf.truncate(n0);
                    self.src = None;
                    return Err(e.to_string());
                }
            }
            if self.buf.len() >= target {
                break;
            }
        }
        Ok(())
    }

    fn read_rest(&mut self) -> Result<(), String> {
        if let Some(mut s) = self.src.take() {
            s.read_to_end(&mut self.buf).map_err(|e| e.to_string())?;
        }
        Ok(())
    }

    /// The whole remaining input through jdai's loader; `table` when it
    /// starts with a JSON-Mmap table.
    fn whole(&mut self, decode: bool, table: bool) -> Option<Result<Value, String>> {
        self.done = true;
        if let Err(e) = self.read_rest() {
            return Some(Err(e));
        }
        let mut lo = api::LoadOptions {
            format: self.fmt,
            decode,
            ..Default::default()
        };
        let bytes = &self.buf[self.at..];
        // a JSON-Mmap table: read only the member the program starts with
        if table && !self.lazy.is_empty() {
            let key = key_of(&self.lazy);
            lo.keys = vec![key.clone()];
            if let Ok(Value::Object(m)) = api::load_bytes(bytes, &lo) {
                if let Some((_, v)) = m.iter().find(|(k, _)| k.as_bytes() == key.as_bytes()) {
                    return Some(Ok(skeleton(&self.lazy, v.clone())));
                }
            }
            lo.keys.clear();
        }
        Some(api::load_bytes(bytes, &lo).map_err(|e| e.to_string()))
    }

    /// Decode JData annotations, unless the value's bytes show it has none.
    fn finish(v: Value, decode: bool, bytes: &[u8]) -> Result<Value, String> {
        if decode && may_hold_jdata(bytes) {
            jdai::jdata::decode(&v, &Default::default()).map_err(|e| e.to_string())
        } else {
            Ok(v)
        }
    }

    /// The next value, or None at the end of this input.
    fn next(&mut self, decode: bool) -> Option<Result<Value, String>> {
        if self.done {
            return None;
        }
        let r = self.step(decode);
        if matches!(r, None | Some(Err(_))) {
            self.done = true;
        }
        r
    }

    fn step(&mut self, decode: bool) -> Option<Result<Value, String>> {
        match self.fmt {
            Format::Json => self.next_json(decode),
            Format::Bjdata | Format::Ubjson | Format::MessagePack => self.next_binary(decode),
            _ => self.whole(decode, false),
        }
    }

    fn next_json(&mut self, decode: bool) -> Option<Result<Value, String>> {
        let o = njq_core::builtins::json_read_options();
        loop {
            while self.at < self.buf.len() && self.buf[self.at].is_ascii_whitespace() {
                self.at += 1;
            }
            if self.at >= self.buf.len() {
                if self.eof() {
                    return None;
                }
                if let Err(e) = self.fill(0) {
                    return Some(Err(e));
                }
                continue;
            }
            if !self.eof() && self.scan.end(&self.buf, self.at).is_none() {
                if let Err(e) = self.fill(0) {
                    return Some(Err(e));
                }
                continue;
            }
            self.scan.started = false;
            let len = self.buf.len();
            return Some(
                match jdai::json::parse_one_at(&self.buf, len, self.at, &o) {
                    Ok((v, next)) => {
                        if self.first && jdai::replace::mmap_table_value(&v) {
                            return self.whole(decode, true);
                        }
                        self.first = false;
                        let mut e = next;
                        while e > self.at && self.buf[e - 1].is_ascii_whitespace() {
                            e -= 1;
                        }
                        self.end = e;
                        let start = self.at;
                        self.at = next;
                        Self::finish(v, decode, &self.buf[start..next])
                    }
                    Err(e) => Err(e.to_string()),
                },
            );
        }
    }

    fn next_binary(&mut self, decode: bool) -> Option<Result<Value, String>> {
        let mut ro = jdai::bjdata::ReadOptions::new();
        ro.ubjson = self.fmt == Format::Ubjson;
        let msgpack = self.fmt == Format::MessagePack;
        loop {
            let rest = &self.buf[self.at..];
            // trailing no-ops end a BJData stream
            if rest.is_empty() || (!msgpack && rest.iter().all(|&c| c == b'N')) {
                if self.eof() {
                    return None;
                }
                if let Err(e) = self.fill(0) {
                    return Some(Err(e));
                }
                continue;
            }
            let r = if msgpack {
                jdai::msgpack::parse_at(rest, &ro)
            } else {
                jdai::bjdata::parse_at(rest, &ro)
            };
            match r {
                Ok((v, n)) => {
                    if self.first && jdai::replace::mmap_table_value(&v) {
                        return self.whole(decode, true);
                    }
                    self.first = false;
                    self.want = 0;
                    if n == 0 {
                        self.done = true;
                    }
                    let start = self.at;
                    self.at += n;
                    return Some(Self::finish(v, decode, &self.buf[start..self.at]));
                }
                Err(_) if !self.eof() => {
                    // a value cut short: wait for as much again before retrying
                    self.want = (self.buf.len() - self.at).max(self.want).max(CHUNK);
                    if let Err(e) = self.fill(self.want) {
                        return Some(Err(e));
                    }
                }
                Err(e) => return Some(Err(e.to_string())),
            }
        }
    }

    /// The next line of a raw (`-R`) input, without its newline.
    fn next_line(&mut self) -> Option<Result<Value, String>> {
        let mut from = self.at;
        loop {
            if let Some(k) = self.buf[from..].iter().position(|&c| c == b'\n') {
                let line = Value::string_bytes(&self.buf[self.at..from + k]);
                self.end = from + k;
                self.at = from + k + 1;
                return Some(Ok(line));
            }
            if self.eof() {
                self.done = true;
                if self.at < self.buf.len() {
                    let line = Value::string_bytes(&self.buf[self.at..]);
                    self.at = self.buf.len();
                    self.end = self.at;
                    return Some(Ok(line));
                }
                return None;
            }
            let seen = self.buf.len() - self.at;
            if let Err(e) = self.fill(0) {
                return Some(Err(e));
            }
            from = self.at + seen;
        }
    }
}

/// Settings of the input side.
pub struct FeedOpts {
    pub in_fmt: Option<Format>,
    pub decode: bool,
    pub raw: bool,
    pub stream: bool,
    /// the program's leading path (empty: read every input whole)
    pub lazy: Vec<Step>,
}

/// Every input value of every file, in order, read lazily.
pub struct Feed {
    o: FeedOpts,
    files: VecDeque<String>,
    cur: Option<Reader>,
    events: VecDeque<Item>,
    tostream: Option<Program>,
    /// set once a file could not be opened (exit status 2)
    pub read_errors: bool,
    /// the location of the last input once its reader is done
    last_loc: Option<String>,
    /// and its line count
    last_line: usize,
}

impl Feed {
    pub fn new(files: Vec<String>, o: FeedOpts) -> Self {
        let tostream = o
            .stream
            .then(|| Program::new("tostream", &[]).expect("tostream compiles"));
        Feed {
            o,
            files: files.into(),
            cur: None,
            events: VecDeque::new(),
            tostream,
            read_errors: false,
            last_loc: None,
            last_line: 0,
        }
    }

    fn open(&mut self, name: &str) -> Result<Reader, String> {
        let label = if name == "-" {
            "<stdin>".to_string()
        } else {
            name.to_string()
        };
        let mut r = Reader {
            label,
            fmt: Format::Json,
            buf: Vec::new(),
            at: 0,
            src: None,
            scan: Scan::default(),
            want: 0,
            first: true,
            done: false,
            lazy: self.o.lazy.clone(),
            end: 0,
            lines: 0,
            counted: 0,
        };
        if name == "-" {
            r.src = Some(Box::new(std::io::stdin()));
            r.fill(0)?;
        } else {
            r.buf = crate::read_file(name)?;
        }
        r.fmt = if self.o.raw {
            Format::Json
        } else {
            crate::detect(&r.buf, name, self.o.in_fmt)
        };
        Ok(r)
    }

    /// Every value read so far and still to come, as one array (`-s`), or
    /// for `-R -s` every input's text as one string. An error names the
    /// input it came from: (label, message).
    pub fn slurp(&mut self) -> Result<(Format, Value), (String, String)> {
        if self.o.raw {
            let mut text = Vec::new();
            while let Some(name) = self.files.pop_front() {
                match self.open(&name) {
                    Ok(mut r) => {
                        r.read_rest().map_err(|e| (r.label.clone(), e))?;
                        text.extend_from_slice(&r.buf);
                    }
                    Err(e) => {
                        eprintln!("njq: error: {e}");
                        self.read_errors = true;
                    }
                }
            }
            return Ok((Format::Json, Value::string_bytes(&text)));
        }
        let mut vals = Vec::new();
        let mut f0 = Format::Json;
        for (label, f, v) in self.by_ref() {
            f0 = f;
            vals.push(v.map_err(|e| (label, e))?);
        }
        Ok((f0, Value::list(vals)))
    }
}

impl Feed {
    /// The lines of the current text input read so far (jq's
    /// `input_line_number`); 0 for binary inputs.
    pub fn line_number(&mut self) -> usize {
        match self.cur.as_mut() {
            Some(r) if matches!(r.fmt, Format::Json | Format::Yaml | Format::Auto) => r.line(),
            Some(_) => 0,
            None => self.last_line,
        }
    }

    /// Where the last input came from, as jq writes it in errors: the label
    /// and the newlines read so far for text, the label alone for binary.
    pub fn location(&mut self) -> Option<String> {
        let Some(r) = self.cur.as_mut() else {
            return self.last_loc.clone();
        };
        Some(match r.fmt {
            Format::Json | Format::Yaml | Format::Auto => {
                let n = r.line();
                format!("{}:{n}", r.label)
            }
            _ => r.label.clone(),
        })
    }
}

impl Iterator for Feed {
    type Item = Item;

    fn next(&mut self) -> Option<Item> {
        loop {
            if let Some(ev) = self.events.pop_front() {
                return Some(ev);
            }
            if let Some(r) = self.cur.as_mut() {
                let v = if self.o.raw {
                    r.next_line()
                } else {
                    r.next(self.o.decode)
                };
                match v {
                    Some(Ok(v)) if self.tostream.is_some() => {
                        let (label, f) = (r.label.clone(), r.fmt);
                        let p = self.tostream.as_ref().expect("stream program");
                        for ev in p.run(v).filter_map(|e| e.ok()) {
                            self.events.push_back((label.clone(), f, Ok(ev)));
                        }
                        continue;
                    }
                    Some(v) => return Some((r.label.clone(), r.fmt, v)),
                    None => {
                        self.last_loc = self.location();
                        self.last_line = self.line_number();
                        self.cur = None;
                    }
                }
            }
            let name = self.files.pop_front()?;
            match self.open(&name) {
                Ok(r) => self.cur = Some(r),
                Err(e) => {
                    eprintln!("njq: error: {e}");
                    self.read_errors = true;
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::Scan;

    fn ends(s: &str) -> Option<usize> {
        Scan::default().end(s.as_bytes(), 0)
    }

    #[test]
    fn scan_finds_value_ends() {
        assert_eq!(ends(r#"{"a":[1,"]}"]} 2"#), Some(14));
        assert_eq!(ends(r#""x\"y" 1"#), Some(6));
        assert_eq!(ends("123 4"), Some(3));
        assert_eq!(ends("123"), None);
        assert_eq!(ends(r#"{"a":"#), None);
        assert_eq!(ends("  true,"), Some(6));
    }
}

/// Whether a value's bytes may hold a JData annotation: every annotation key
/// (`_ArrayType_`, `_DataInfo_`, `_MapData_`, ...) is `_`, a capital, more
/// letters and `_`; JSON text may also spell `_` as `\u005f`. When neither
/// shows, decoding would change nothing, and is skipped.
fn may_hold_jdata(bytes: &[u8]) -> bool {
    let mut i = 0;
    while let Some(p) = bytes[i..].iter().position(|&b| b == b'_' || b == b'\\') {
        let k = i + p;
        let next = bytes.get(k + 1).copied().unwrap_or(0);
        if bytes[k] == b'_' {
            // `_Name_`: a capital, three or more letters, a closing `_`
            if next.is_ascii_uppercase() {
                let word = bytes[k + 1..]
                    .iter()
                    .take(41)
                    .take_while(|c| c.is_ascii_alphabetic())
                    .count();
                if (3..=40).contains(&word) && bytes.get(k + 1 + word) == Some(&b'_') {
                    return true;
                }
            }
        } else if next == b'u'
            && bytes.len() >= k + 6
            && bytes[k + 2..k + 6].eq_ignore_ascii_case(b"005f")
        {
            return true;
        }
        i = k + 1;
    }
    false
}

#[cfg(test)]
mod jdata_scan_tests {
    use super::may_hold_jdata;

    #[test]
    fn finds_annotation_keys() {
        assert!(may_hold_jdata(br#"{"_ArrayType_":"uint8"}"#));
        assert!(may_hold_jdata(br#"{"\u005fArrayType_":"uint8"}"#));
        assert!(may_hold_jdata(b"{U\x0b_ArraySize_"));
        assert!(!may_hold_jdata(br#"{"first_name":"a_b","x":[1,2]}"#));
        assert!(!may_hold_jdata(br#"{"a":"\n\t"}"#));
        // binary bytes: 0x5F then a capital, but no annotation key
        assert!(!may_hold_jdata(b"U_UU_iZ_Ab_"));
        assert!(may_hold_jdata(b"i\x0b_ArrayType_"));
    }
}
