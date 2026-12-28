// Copyright (c) 2026 Qianqian Fang. All rights reserved.
// Dual-licensed under BSD-3-Clause or GPL-3.0-or-later; see LICENSE_BSD.txt and LICENSE_GPLv3.txt.

//! Lazy input: files are opened one at a time and their values parsed on
//! demand; standard input is read in chunks, so a value is filtered as soon
//! as it has arrived (`tail -f log | njq .`), and so is a file of many JSON
//! values, so that a long log takes little memory.

use std::collections::VecDeque;
use std::io::Read;
use std::rc::Rc;

use jdai::api::{self, Format};
use jdai::binary_events::BinaryParser;
use jdai::json_events::{Event, EventParser, Step as Got};
use jdai::yaml_events::YamlParser;
use jdai::Value;
use njq_core::plan::{key_of, skeleton, Step};
use njq_core::stream::{close, leaf, Events};

/// One input value: (file label, format, value or parse error).
pub type Item = (Rc<str>, Format, Result<Value, String>);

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

/// `--stream`: a parser of an input into events.
enum Parser {
    Text(EventParser),
    Binary(Box<BinaryParser>),
    Yaml(Box<YamlParser>),
}

impl Parser {
    /// The parser of a format; None for one that is read whole.
    fn of(fmt: Format, decode: bool) -> Option<Parser> {
        let whole: Option<fn(&[u8]) -> bool> = decode.then_some(jdai::jdata::annotation_key);
        Some(match fmt {
            Format::Json => {
                let mut p = EventParser::new(njq_core::builtins::json_read_options());
                p.whole = whole;
                Parser::Text(p)
            }
            Format::Bjdata | Format::Ubjson | Format::MessagePack => {
                let o = binary_options(fmt);
                let mut p = if fmt == Format::MessagePack {
                    BinaryParser::msgpack(o)
                } else {
                    BinaryParser::bjdata(o)
                };
                p.whole = whole;
                Parser::Binary(Box::new(p))
            }
            Format::Yaml => {
                let mut p = YamlParser::new(Default::default());
                p.whole = whole;
                Parser::Yaml(Box::new(p))
            }
            _ => return None,
        })
    }

    fn next(&mut self, buf: &[u8], at: &mut usize, eof: bool) -> jdai::Result<Got> {
        match self {
            Parser::Text(p) => p.next(buf, at, eof),
            Parser::Binary(p) => p.next(buf, at, eof),
            Parser::Yaml(p) => p.next(buf, at, eof),
        }
    }

    fn path(&self) -> &[Value] {
        match self {
            Parser::Text(p) => p.path(),
            Parser::Binary(p) => p.path(),
            Parser::Yaml(p) => p.path(),
        }
    }
}

fn binary_options(fmt: Format) -> jdai::bjdata::ReadOptions {
    let mut o = jdai::bjdata::ReadOptions::new();
    o.ubjson = fmt == Format::Ubjson;
    o.last_duplicate = true;
    o
}

/// The input being read: its bytes so far and where parsing has got to.
struct Reader {
    label: Rc<str>,
    fmt: Format,
    buf: Vec<u8>,
    at: usize,
    src: Option<Box<dyn Read>>,
    /// `src` is a regular file: reading more of it never waits
    file: bool,
    /// a read error met while counting lines, reported by the next read
    broken: Option<String>,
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
    /// just past the last newline counted
    last_nl: usize,
    /// how many bytes were dropped from the front of `buf`
    dropped: usize,
    /// how much to ask for at once: more while a long token is being read
    chunk: usize,
    /// `--stream`: the parser of the input into events
    parser: Option<Parser>,
    /// `--stream`: the events of a value that was read whole
    walk: Option<Events>,
}

impl Reader {
    /// The line count jq gives in error locations: jq hands its parser one
    /// line at a time, so the lines through the one where the last value
    /// ended (a last line without a newline does not count).
    fn line(&mut self) -> usize {
        // the newlines before `end` and the one after it: the search goes on
        // from where the last one stopped, so each byte is looked at once
        loop {
            let end = self.end.min(self.buf.len());
            while self.last_nl <= end && self.next_newline() {}
            if self.last_nl > end || !self.file || self.eof() {
                return self.lines;
            }
            // the newline after the value is not read yet
            if let Err(e) = self.fill(0) {
                self.broken = Some(e);
            }
        }
    }

    /// Count the next newline of the buffer, if there is one.
    fn next_newline(&mut self) -> bool {
        match self.buf[self.counted..].iter().position(|&b| b == b'\n') {
            Some(n) => {
                self.lines += 1;
                self.counted += n + 1;
                self.last_nl = self.counted;
                true
            }
            None => {
                self.counted = self.buf.len();
                false
            }
        }
    }

    fn eof(&self) -> bool {
        self.src.is_none()
    }

    /// Read once more (at least `min` bytes unless the input ends).
    fn fill(&mut self, min: usize) -> Result<(), String> {
        // text is kept from the end of the last value on, so that the lines
        // are counted up to there and no further
        let binary = matches!(
            self.fmt,
            Format::Bjdata | Format::Ubjson | Format::MessagePack
        );
        let cut = if binary {
            self.at
        } else {
            self.end.min(self.at)
        };
        if cut > CHUNK && cut * 2 > self.buf.len() {
            while !binary && self.last_nl <= cut && self.next_newline() {}
            self.buf.drain(..cut);
            self.dropped += cut;
            self.counted -= self.counted.min(cut);
            self.last_nl -= self.last_nl.min(cut);
            self.end -= self.end.min(cut);
            self.scan.pos -= self.scan.pos.min(cut);
            self.at -= cut;
        }
        let target = self.buf.len() + min.max(1);
        while let Some(src) = self.src.as_mut() {
            let n0 = self.buf.len();
            let ask = self.chunk.max(min);
            self.buf.resize(n0 + ask, 0);
            let r = src.read(&mut self.buf[n0..]);
            // a source that gives all it is asked for (a file, not a pipe) is
            // asked for as much as is held, so that a long token is not
            // looked at again for every chunk of it
            self.chunk = match r {
                Ok(n) if n == ask => CHUNK.max(n0 - self.at),
                _ => CHUNK,
            };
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
        lo.json.last_duplicate = true;
        lo.binary.last_duplicate = true;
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
            let len = self.buf.len();
            // a list, object or string that ends before the buffer does is
            // complete; of anything else the end is looked for first
            let early = if !self.eof() && !self.scan.started && b"[{\"".contains(&self.buf[self.at])
            {
                jdai::json::parse_one_at(&self.buf, len, self.at, &o)
                    .ok()
                    .filter(|&(_, next)| next < len)
            } else {
                None
            };
            if early.is_none() && !self.eof() && self.scan.end(&self.buf, self.at).is_none() {
                if let Err(e) = self.fill(0) {
                    return Some(Err(e));
                }
                continue;
            }
            self.scan.started = false;
            return Some(
                match early
                    .map_or_else(|| jdai::json::parse_one_at(&self.buf, len, self.at, &o), Ok)
                {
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
                    Err(e) => Err(self.placed(e)),
                },
            );
        }
    }

    fn next_binary(&mut self, decode: bool) -> Option<Result<Value, String>> {
        let ro = binary_options(self.fmt);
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

    /// The next `--stream` event. Every format gives its events as it is
    /// read, in the memory of the longest token; an object that starts as a
    /// JData annotation is read whole and decoded. An error ends the input; with
    /// `errors` it is a last event, `[message, path]`.
    fn next_event(&mut self, decode: bool, errors: bool) -> Option<Result<Value, String>> {
        loop {
            if let Some(e) = self.walk.as_mut().and_then(|w| w.next()) {
                return Some(Ok(e));
            }
            if let Some(e) = self.walk.take().and_then(|mut w| w.error()) {
                return Some(Err(crate::message(e)));
            }
            if self.done {
                return None;
            }
            let r = match self.parser.take() {
                Some(mut p) => {
                    let r = self.parse_event(&mut p, decode);
                    self.parser = Some(p);
                    r
                }
                None => self.next(decode).map(|r| {
                    r.map(|v| {
                        self.walk = Some(Events::new(Vec::new(), v));
                        None
                    })
                }),
            };
            match r {
                Some(Ok(None)) => continue,
                Some(Ok(Some(v))) => return Some(Ok(v)),
                None => {
                    self.done = true;
                    return None;
                }
                Some(Err(e)) => {
                    self.done = true;
                    if !errors {
                        return Some(Err(e));
                    }
                    let path = self.parser.as_ref().map_or(&[][..], |p| p.path());
                    return Some(Ok(leaf_error(&e, path)));
                }
            }
        }
    }

    /// The next event of the parser; None in it when `walk` has it.
    fn parse_event(
        &mut self,
        p: &mut Parser,
        decode: bool,
    ) -> Option<Result<Option<Value>, String>> {
        while self.first && self.fmt == Format::Json {
            match table_start(&self.buf[self.at..]) {
                None if !self.eof() => {
                    if let Err(e) = self.fill(0) {
                        return Some(Err(e));
                    }
                }
                Some(true) => return self.walk_table(decode),
                _ => self.first = false,
            }
        }
        loop {
            let eof = self.eof();
            let r = p.next(&self.buf, &mut self.at, eof);
            self.end = self.at;
            return match r {
                Ok(Got::More) => match self.fill(0) {
                    Ok(()) => continue,
                    Err(e) => Some(Err(e)),
                },
                Ok(Got::End) => None,
                Ok(Got::Event(Event::Close(path))) => Some(Ok(Some(close(path)))),
                Ok(Got::Event(Event::Leaf(path, v))) => {
                    if self.first && self.dropped == 0 && table_leaf(&path, &v) {
                        self.at = 0;
                        return self.walk_table(decode);
                    }
                    self.first = false;
                    let v = if decode { special(v) } else { v };
                    Some(Ok(Some(leaf(path, v))))
                }
                Ok(Got::Event(Event::Whole(path, v))) => {
                    self.first = false;
                    let v = if decode && may_decode(&v) {
                        jdai::jdata::decode(&v, &Default::default())
                    } else {
                        Ok(v)
                    };
                    match v {
                        Ok(v) => {
                            self.walk = Some(Events::new(path, v));
                            Some(Ok(None))
                        }
                        Err(e) => Some(Err(e.to_string())),
                    }
                }
                Err(e) => Some(Err(self.placed(e))),
            };
        }
    }

    /// The message of a parse error, its position counted from the start of
    /// the input rather than of the buffer.
    fn placed(&self, e: jdai::Error) -> String {
        match e {
            jdai::Error::Malformed {
                msg,
                pos: Some(pos),
            } => jdai::Error::malformed(msg, pos + self.dropped).to_string(),
            e => e.to_string(),
        }
    }

    /// The document behind a JSON-Mmap table, which is read whole.
    fn walk_table(&mut self, decode: bool) -> Option<Result<Option<Value>, String>> {
        self.first = false;
        let v = self.whole(decode, false)?;
        Some(v.map(|v| {
            self.walk = Some(Events::new(Vec::new(), v));
            None
        }))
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
    /// with `stream`: a parse error is an event
    pub stream_errors: bool,
    /// the program's leading path (empty: read every input whole)
    pub lazy: Vec<Step>,
}

/// Every input value of every file, in order, read lazily.
pub struct Feed {
    o: FeedOpts,
    files: VecDeque<String>,
    cur: Option<Reader>,
    /// set once a file could not be opened (exit status 2)
    pub read_errors: bool,
    /// the location of the last input once its reader is done
    last_loc: Option<String>,
    /// and its line count
    last_line: usize,
}

impl Feed {
    pub fn new(files: Vec<String>, o: FeedOpts) -> Self {
        Feed {
            o,
            files: files.into(),
            cur: None,
            read_errors: false,
            last_loc: None,
            last_line: 0,
        }
    }

    fn open(&mut self, name: &str) -> Result<Reader, String> {
        let label = Rc::from(if name == "-" { "<stdin>" } else { name });
        let events = self.o.stream && !self.o.raw;
        let mut r = Reader {
            label,
            fmt: Format::Json,
            buf: Vec::new(),
            at: 0,
            src: None,
            file: false,
            broken: None,
            scan: Scan::default(),
            want: 0,
            first: true,
            done: false,
            lazy: self.o.lazy.clone(),
            end: 0,
            lines: 0,
            counted: 0,
            last_nl: 0,
            dropped: 0,
            chunk: CHUNK,
            parser: None,
            walk: None,
        };
        if name == "-" {
            r.src = Some(Box::new(std::io::stdin()));
            r.fill(0)?;
        } else if events {
            // read as it is parsed, not held whole
            let e = |e: std::io::Error| format!("Could not open {name}: {e}");
            r.src = Some(Box::new(std::fs::File::open(name).map_err(e)?));
            r.fill(0)
                .map_err(|e| format!("Could not open {name}: {e}"))?;
        } else {
            self.open_file(&mut r, name)
                .map_err(|e| format!("Could not open {name}: {e}"))?;
        }
        r.fmt = if self.o.raw {
            Format::Json
        } else {
            crate::detect(&r.buf, name, self.o.in_fmt)
        };
        if r.fmt == Format::Json && !self.o.raw && r.buf.starts_with(crate::BOM) {
            r.at = crate::BOM.len();
        }
        if events {
            r.parser = Parser::of(r.fmt, self.o.decode);
        }
        Ok(r)
    }

    /// Read a file whole, or only its start when it is a long one of lines
    /// (`-R`) or whose first JSON value ends there: the rest is then read as
    /// it is parsed.
    fn open_file(&self, r: &mut Reader, name: &str) -> std::io::Result<()> {
        let mut f = std::fs::File::open(name)?;
        let m = f.metadata()?;
        let len = usize::try_from(m.len()).unwrap_or(0);
        if m.is_file() && len > 2 * CHUNK {
            f.by_ref().take(CHUNK as u64).read_to_end(&mut r.buf)?;
            let at = if r.buf.starts_with(crate::BOM) {
                crate::BOM.len()
            } else {
                0
            };
            if self.o.raw
                || crate::detect(&r.buf, name, self.o.in_fmt) == Format::Json
                    && Scan::default().end(&r.buf, at).is_some()
            {
                // no further than its size now, in case the output goes to it
                r.src = Some(Box::new(f.take((len - r.buf.len()) as u64)));
                r.file = true;
                return Ok(());
            }
        }
        r.buf.reserve_exact(len.saturating_sub(r.buf.len()));
        f.read_to_end(&mut r.buf)?;
        Ok(())
    }

    /// Every value read so far and still to come, as one array (`-s`), or
    /// for `-R -s` every input's text as one string. An error names the
    /// input it came from: (label, message).
    pub fn slurp(&mut self) -> Result<(Format, Value), (Rc<str>, String)> {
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
            _ => r.label.to_string(),
        })
    }
}

impl Iterator for Feed {
    type Item = Item;

    fn next(&mut self) -> Option<Item> {
        loop {
            if let Some(r) = self.cur.as_mut() {
                let v = if let Some(e) = r.broken.take() {
                    r.done = true;
                    Some(Err(e))
                } else if self.o.raw {
                    r.next_line()
                } else if self.o.stream {
                    r.next_event(self.o.decode, self.o.stream_errors)
                } else {
                    r.next(self.o.decode)
                };
                match v {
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

/// The event of a parse error: `[message, path]`.
fn leaf_error(msg: &str, path: &[Value]) -> Value {
    Value::list(vec![Value::string(msg), Value::list(path.to_vec())])
}

/// A JData special string (`_NaN_`, `_Inf_`, `-_Inf_`) as its number.
fn special(v: Value) -> Value {
    match &v {
        Value::String(s) if (5..=6).contains(&s.len()) && s.ends_with(b"_") => {
            jdai::jdata::decode(&v, &Default::default()).unwrap_or(v)
        }
        _ => v,
    }
}

/// Whether the first event of a binary input is that of a JSON-Mmap table.
fn table_leaf(path: &[Value], v: &Value) -> bool {
    path.len() == 2
        && path.iter().all(|k| k.as_double().is_ok_and(|k| k == 0.0))
        && v.as_bytes().is_ok_and(|b| b == b"MmapVersion")
}

/// Whether decoding may change a value: the names of JData annotations and its
/// special strings all end in `_`.
fn may_decode(v: &Value) -> bool {
    match v {
        Value::String(s) => s.ends_with(b"_"),
        Value::Array(r) => r.items.iter().any(may_decode),
        Value::Object(m) => m
            .as_slice()
            .iter()
            .any(|(k, v)| k.as_bytes().ends_with(b"_") || may_decode(v)),
        _ => false,
    }
}

/// Whether JSON text starts with a JSON-Mmap table (`[["MmapVersion", ...`);
/// None when it may, but is too short to tell.
fn table_start(text: &[u8]) -> Option<bool> {
    let mut rest = text;
    for want in [&b"["[..], b"[", b"\"MmapVersion\""] {
        rest = rest.trim_ascii_start();
        let n = want.len().min(rest.len());
        if rest[..n] != want[..n] {
            return Some(false);
        }
        if n < want.len() {
            return None;
        }
        rest = &rest[n..];
    }
    Some(true)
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
