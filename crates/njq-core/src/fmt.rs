// Copyright (c) 2026 Qianqian Fang. All rights reserved.
// Dual-licensed under BSD-3-Clause or GPL-3.0-or-later; see LICENSE_BSD.txt and LICENSE_GPLv3.txt.

//! jq-style JSON text output: jq's number format, indentation, key sorting,
//! ASCII escaping and colors. Typed N-D arrays print as nested arrays.

use jdai::Value;

use crate::val::{sorted_members, try_nd_items, Exn, Res};

/// How values are printed.
#[derive(Clone, Debug)]
pub struct DumpOpts {
    /// Spaces per level; 0 prints compact.
    pub indent: usize,
    /// Indent with tabs.
    pub tab: bool,
    /// Sort object keys.
    pub sort_keys: bool,
    /// ANSI colors.
    pub color: bool,
    /// Escape non-ASCII as `\uXXXX`.
    pub ascii: bool,
    /// Line breaks also with an indent of 0 (`--indent 0`), where compact
    /// output has none.
    pub lines: bool,
    /// Colors: null, false, true, numbers, strings, arrays, objects, keys.
    pub colors: [String; 8],
}

/// jq's default colors.
pub const DEFAULT_COLORS: [&str; 8] = [
    "0;90", "0;39", "0;39", "0;39", "0;32", "1;39", "1;39", "1;34",
];

impl Default for DumpOpts {
    fn default() -> Self {
        DumpOpts {
            indent: 2,
            tab: false,
            sort_keys: false,
            color: false,
            ascii: false,
            lines: false,
            colors: DEFAULT_COLORS.map(String::from),
        }
    }
}

impl DumpOpts {
    /// Compact output (`-c`, `tojson`).
    pub fn compact() -> DumpOpts {
        DumpOpts {
            indent: 0,
            ..Default::default()
        }
    }

    /// Apply a `JQ_COLORS` spec (colon-separated, partial allowed).
    pub fn set_colors(&mut self, spec: &str) -> bool {
        // the eight colors, and what follows them ignored; an empty last one
        // keeps its default
        let mut parts: Vec<&str> = spec.splitn(9, ':').take(8).collect();
        if parts.last() == Some(&"") {
            parts.pop();
        }
        if parts
            .iter()
            .any(|p| !p.bytes().all(|c| c.is_ascii_digit() || c == b';'))
        {
            return false;
        }
        for (i, p) in parts.iter().enumerate() {
            self.colors[i] = p.to_string();
        }
        true
    }
}

/// A double in jq's format (jvp_dtoa_fmt: shortest digits; exponent form
/// when the decimal point is far from the digits).
pub fn fmt_f64(f: f64) -> String {
    if f.is_nan() {
        return "null".into();
    }
    if f.is_infinite() {
        return if f > 0.0 {
            "1.7976931348623157e+308".into()
        } else {
            "-1.7976931348623157e+308".into()
        };
    }
    if f == 0.0 {
        return if f.is_sign_negative() { "-0" } else { "0" }.into();
    }
    let mut buf = ryu::Buffer::new();
    let r = buf.format_finite(f.abs());
    // split ryu's text into digits and a decimal exponent
    let (mant, exp) = match r.find(['e', 'E']) {
        Some(p) => (&r[..p], r[p + 1..].parse::<i32>().unwrap_or(0)),
        None => (r, 0),
    };
    let (ip, fp) = match mant.find('.') {
        Some(p) => (&mant[..p], &mant[p + 1..]),
        None => (mant, ""),
    };
    let mut digits: String = format!("{ip}{fp}");
    let mut decpt = ip.len() as i32 + exp;
    let lead = digits.len() - digits.trim_start_matches('0').len();
    digits.drain(..lead);
    decpt -= lead as i32;
    let digits = digits.trim_end_matches('0').to_string();
    let n = digits.len() as i32;
    let mut out = String::new();
    if f < 0.0 {
        out.push('-');
    }
    if decpt <= -4 || decpt > n + 15 {
        out.push_str(&digits[..1]);
        if n > 1 {
            out.push('.');
            out.push_str(&digits[1..]);
        }
        let e = decpt - 1;
        out.push('e');
        out.push(if e < 0 { '-' } else { '+' });
        out.push_str(&format!("{:02}", e.abs()));
    } else if decpt <= 0 {
        out.push_str("0.");
        out.push_str(&"0".repeat((-decpt) as usize));
        out.push_str(&digits);
    } else if decpt >= n {
        out.push_str(&digits);
        out.push_str(&"0".repeat((decpt - n) as usize));
    } else {
        out.push_str(&digits[..decpt as usize]);
        out.push('.');
        out.push_str(&digits[decpt as usize..]);
    }
    out
}

/// A number's text.
pub fn fmt_number(v: &Value) -> String {
    match v {
        Value::Number(n) if n.is_integer() => {
            if n.is_unsigned() {
                n.as_u64().to_string()
            } else {
                n.as_i64().to_string()
            }
        }
        Value::Number(n) => fmt_f64(n.as_f64()),
        Value::BigNum(b) => String::from_utf8_lossy(b).into_owned(),
        _ => String::new(),
    }
}

/// Append a JSON string literal.
pub fn quote_into(out: &mut Vec<u8>, b: &[u8], ascii: bool) {
    out.push(b'"');
    let text = String::from_utf8_lossy(b);
    for c in text.chars() {
        match c {
            '"' => out.extend_from_slice(b"\\\""),
            '\\' => out.extend_from_slice(b"\\\\"),
            '\n' => out.extend_from_slice(b"\\n"),
            '\t' => out.extend_from_slice(b"\\t"),
            '\r' => out.extend_from_slice(b"\\r"),
            '\u{8}' => out.extend_from_slice(b"\\b"),
            '\u{c}' => out.extend_from_slice(b"\\f"),
            c if (c as u32) < 0x20 || c == '\u{7f}' => {
                out.extend_from_slice(format!("\\u{:04x}", c as u32).as_bytes())
            }
            c if ascii && (c as u32) > 0x7e => {
                let mut u = [0u16; 2];
                for w in c.encode_utf16(&mut u) {
                    out.extend_from_slice(format!("\\u{:04x}", w).as_bytes());
                }
            }
            c => {
                let mut t = [0u8; 4];
                out.extend_from_slice(c.encode_utf8(&mut t).as_bytes());
            }
        }
    }
    out.push(b'"');
}

struct W<'a> {
    o: &'a DumpOpts,
    out: &'a mut Vec<u8>,
    /// an array that could not be written: `...` stands for its rows
    failed: Option<Exn>,
}

impl W<'_> {
    fn col(&mut self, i: usize) {
        if self.o.color {
            self.out.extend_from_slice(b"\x1b[");
            self.out.extend_from_slice(self.o.colors[i].as_bytes());
            self.out.push(b'm');
        }
    }

    fn reset(&mut self) {
        if self.o.color {
            self.out.extend_from_slice(b"\x1b[0m");
        }
    }

    fn nl(&mut self, level: usize) {
        if !self.pretty() {
            return;
        }
        self.out.push(b'\n');
        if self.o.tab {
            self.out.extend(std::iter::repeat_n(b'\t', level));
        } else {
            self.out
                .extend(std::iter::repeat_n(b' ', level * self.o.indent));
        }
    }

    fn pretty(&self) -> bool {
        self.o.indent > 0 || self.o.tab || self.o.lines
    }

    fn val(&mut self, v: &Value, level: usize) {
        crate::deep(|| match v {
            Value::Null => {
                self.col(0);
                self.out.extend_from_slice(b"null");
                self.reset();
            }
            Value::Bool(b) => {
                self.col(if *b { 2 } else { 1 });
                self.out
                    .extend_from_slice(if *b { b"true" as &[u8] } else { b"false" });
                self.reset();
            }
            Value::Number(_) => {
                self.col(3);
                self.out.extend_from_slice(fmt_number(v).as_bytes());
                self.reset();
            }
            Value::BigNum(b) => {
                if b.iter().all(|c| c.is_ascii_digit() || b"+-.eE".contains(c)) && !b.is_empty() {
                    self.col(3);
                    self.out.extend_from_slice(b);
                } else {
                    self.col(4);
                    quote_into(self.out, b, self.o.ascii);
                }
                self.reset();
            }
            Value::String(b) => {
                self.col(4);
                quote_into(self.out, b, self.o.ascii);
                self.reset();
            }
            Value::Array(r) => self.arr(&r.items, level),
            Value::Nd(a) => match try_nd_items(a) {
                Ok(xs) => self.arr(&xs, level),
                Err(e) => {
                    self.out.extend_from_slice(b"[...]");
                    self.failed.get_or_insert(e);
                }
            },
            Value::Object(m) => {
                let ms: Vec<&(jdai::value::Key, Value)> = if self.o.sort_keys {
                    sorted_members(m)
                } else {
                    m.iter().collect()
                };
                self.obj(&ms, level);
            }
            Value::Ext(e) => {
                let m = Value::map(vec![
                    ("_ExtType_", Value::uinteger(e.type_id, jdai::DType::UInt64)),
                    (
                        "_ExtData_",
                        Value::list(
                            e.bytes
                                .iter()
                                .map(|&b| Value::uinteger(b as u64, jdai::DType::UInt8))
                                .collect(),
                        ),
                    ),
                ]);
                self.val(&m, level);
            }
        })
    }

    fn arr(&mut self, xs: &[Value], level: usize) {
        self.col(5);
        self.out.push(b'[');
        if xs.is_empty() {
            self.out.push(b']');
            self.reset();
            return;
        }
        for (i, x) in xs.iter().enumerate() {
            if i > 0 {
                self.col(5);
                self.out.push(b',');
            }
            self.reset();
            self.nl(level + 1);
            self.val(x, level + 1);
        }
        self.nl(level);
        self.col(5);
        self.out.push(b']');
        self.reset();
    }

    fn obj(&mut self, ms: &[&(jdai::value::Key, Value)], level: usize) {
        self.col(6);
        self.out.push(b'{');
        if ms.is_empty() {
            self.out.push(b'}');
            self.reset();
            return;
        }
        for (i, (k, x)) in ms.iter().map(|e| (&e.0, &e.1)).enumerate() {
            if i > 0 {
                self.col(6);
                self.out.push(b',');
            }
            self.reset();
            self.nl(level + 1);
            if self.o.color {
                self.col(7);
                quote_into(self.out, k.as_bytes(), self.o.ascii);
                self.reset();
                self.col(6);
                self.out.push(b':');
                self.reset();
            } else {
                quote_into(self.out, k.as_bytes(), self.o.ascii);
                self.out.push(b':');
            }
            if self.pretty() {
                self.out.push(b' ');
            }
            self.val(x, level + 1);
        }
        self.nl(level);
        self.col(6);
        self.out.push(b'}');
        self.reset();
    }
}

/// Append a value's text; an error when it holds an array of too many empty
/// rows ([`crate::val::check_rows`]).
pub fn try_dump_into(v: &Value, o: &DumpOpts, out: &mut Vec<u8>) -> Res<()> {
    let mut w = W {
        o,
        out,
        failed: None,
    };
    w.val(v, 0);
    w.failed.map_or(Ok(()), Err)
}

/// Append a value's text, for messages: an array of too many empty rows is
/// `[...]` ([`try_dump_into`] gives an error for it).
pub fn dump_into(v: &Value, o: &DumpOpts, out: &mut Vec<u8>) {
    let _ = try_dump_into(v, o, out);
}

/// A value's text.
pub fn dump(v: &Value, o: &DumpOpts) -> String {
    let mut out = Vec::new();
    dump_into(v, o, &mut out);
    String::from_utf8(out).unwrap_or_default()
}

thread_local! {
    static COMPACT: DumpOpts = DumpOpts::compact();
}

/// Compact text, for messages as [`dump_into`].
pub fn dump_compact(v: &Value) -> String {
    COMPACT.with(|o| dump(v, o))
}

/// Compact text (`tojson`), with the errors of [`try_dump_into`].
pub fn try_dump_compact(v: &Value) -> Res<String> {
    let mut out = Vec::new();
    COMPACT.with(|o| try_dump_into(v, o, &mut out))?;
    Ok(String::from_utf8(out).unwrap_or_default())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numbers() {
        for (f, s) in [
            (1.0, "1"),
            (2.5e-3, "0.0025"),
            (1e17, "1e+17"),
            (1e-5, "1e-05"),
            (0.0001, "0.0001"),
            (123456789012345678901.0, "123456789012345680000"),
            (1.5e300, "1.5e+300"),
            (-0.0, "-0"),
            (100.0, "100"),
            (0.1, "0.1"),
            (-2.5, "-2.5"),
            (1e16, "1e+16"),
            (12345678901234567.0, "12345678901234568"),
        ] {
            assert_eq!(fmt_f64(f), s, "{f}");
        }
    }

    #[test]
    fn pretty() {
        let v = jdai::json::parse(r#"{"a":[1,{"b":[]},{}],"c":"é\u0001"}"#).unwrap();
        assert_eq!(
            dump(&v, &DumpOpts::default()),
            "{\n  \"a\": [\n    1,\n    {\n      \"b\": []\n    },\n    {}\n  ],\n  \"c\": \"é\\u0001\"\n}"
        );
        assert_eq!(dump_compact(&v), r#"{"a":[1,{"b":[]},{}],"c":"é\u0001"}"#);
    }
}
