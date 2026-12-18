// Copyright (c) 2026 Qianqian Fang. All rights reserved.
// Dual-licensed under BSD-3-Clause or GPL-3.0-or-later; see LICENSE_BSD.txt and LICENSE_GPLv3.txt.

//! The lexer: jq program text to tokens. A string literal's interpolations are
//! lexed here too, each into its own token list for the parser.

/// A piece of a string literal.
#[derive(Clone, Debug, PartialEq)]
pub enum StrPart {
    /// Literal text, escapes already resolved.
    Lit(String),
    /// `\( ... )`: the tokens of the expression.
    Interp(Vec<Tok>),
}

/// A token, with the byte offset it starts at.
#[derive(Clone, Debug, PartialEq)]
pub struct Tok {
    /// What it is.
    pub kind: T,
    /// Byte offset in the program.
    pub pos: usize,
}

/// Token kinds.
#[derive(Clone, Debug, PartialEq)]
pub enum T {
    /// An identifier or keyword (`foo`, `if`, `mod::name`).
    Ident(String),
    /// `.foo`
    Field(String),
    /// `$name`
    Var(String),
    /// `@name`
    Format(String),
    /// A number literal, as written.
    Num(String),
    /// A string literal.
    Str(Vec<StrPart>),
    /// Punctuation and operators.
    Op(&'static str),
}

/// A lexing or parsing error.
#[derive(Clone, Debug, PartialEq)]
pub struct SyntaxError {
    /// The message.
    pub msg: String,
    /// Byte offset.
    pub pos: usize,
}

impl std::fmt::Display for SyntaxError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{} at offset {}", self.msg, self.pos)
    }
}

const OPS: [&str; 33] = [
    "?//", "|=", "+=", "-=", "*=", "/=", "%=", "//=", "==", "!=", "<=", ">=", "//", "..", "and",
    "or", "|", ",", "+", "-", "*", "/", "%", "=", "<", ">", "(", ")", "[", "]", "{", "}", ":",
];

fn is_id_start(c: u8) -> bool {
    c.is_ascii_alphabetic() || c == b'_'
}

fn is_id(c: u8) -> bool {
    c.is_ascii_alphanumeric() || c == b'_'
}

struct Lexer<'a> {
    s: &'a [u8],
    src: &'a str,
    i: usize,
}

fn err<X>(msg: impl Into<String>, pos: usize) -> Result<X, SyntaxError> {
    Err(SyntaxError {
        msg: msg.into(),
        pos,
    })
}

impl<'a> Lexer<'a> {
    fn skip_ws(&mut self) {
        while self.i < self.s.len() {
            let c = self.s[self.i];
            if c == b'#' {
                // a comment runs to the end of the line; an odd number of
                // backslashes before the newline continues it (jq 1.7)
                while self.i < self.s.len() && self.s[self.i] != b'\n' {
                    if self.s[self.i] == b'\\' && self.i + 1 < self.s.len() {
                        self.i += 1;
                    }
                    self.i += 1;
                }
            } else if c.is_ascii_whitespace() {
                self.i += 1;
            } else {
                break;
            }
        }
    }

    fn ident(&mut self) -> String {
        let st = self.i;
        while self.i < self.s.len() {
            if is_id(self.s[self.i]) {
                self.i += 1;
            } else if self.s[self.i] == b':'
                && self.i + 2 < self.s.len()
                && self.s[self.i + 1] == b':'
                && is_id_start(self.s[self.i + 2])
            {
                self.i += 2;
            } else {
                break;
            }
        }
        self.src[st..self.i].to_string()
    }

    fn number(&mut self) -> String {
        let st = self.i;
        while self.i < self.s.len() && self.s[self.i].is_ascii_digit() {
            self.i += 1;
        }
        if self.i < self.s.len() && self.s[self.i] == b'.' {
            self.i += 1;
            while self.i < self.s.len() && self.s[self.i].is_ascii_digit() {
                self.i += 1;
            }
        }
        if self.i < self.s.len() && (self.s[self.i] == b'e' || self.s[self.i] == b'E') {
            let save = self.i;
            self.i += 1;
            if self.i < self.s.len() && (self.s[self.i] == b'+' || self.s[self.i] == b'-') {
                self.i += 1;
            }
            if self.i < self.s.len() && self.s[self.i].is_ascii_digit() {
                while self.i < self.s.len() && self.s[self.i].is_ascii_digit() {
                    self.i += 1;
                }
            } else {
                self.i = save;
            }
        }
        self.src[st..self.i].to_string()
    }

    /// A string literal; `self.i` is just past the opening quote.
    fn string(&mut self) -> Result<Vec<StrPart>, SyntaxError> {
        let start = self.i - 1;
        let mut parts = Vec::new();
        let mut cur = String::new();
        loop {
            if self.i >= self.s.len() {
                return err("unterminated string literal", start);
            }
            let c = self.s[self.i];
            match c {
                b'"' => {
                    self.i += 1;
                    break;
                }
                b'\\' => {
                    self.i += 1;
                    let Some(&e) = self.s.get(self.i) else {
                        return err("unterminated string literal", start);
                    };
                    self.i += 1;
                    match e {
                        b'"' => cur.push('"'),
                        b'\\' => cur.push('\\'),
                        b'/' => cur.push('/'),
                        b'b' => cur.push('\u{8}'),
                        b'f' => cur.push('\u{c}'),
                        b'n' => cur.push('\n'),
                        b'r' => cur.push('\r'),
                        b't' => cur.push('\t'),
                        b'u' => {
                            let cp = self.hex4()?;
                            if (0xD800..0xDC00).contains(&cp)
                                && self.s.get(self.i) == Some(&b'\\')
                                && self.s.get(self.i + 1) == Some(&b'u')
                            {
                                let save = self.i;
                                self.i += 2;
                                let lo = self.hex4()?;
                                if (0xDC00..0xE000).contains(&lo) {
                                    let c = 0x10000 + ((cp - 0xD800) << 10) + (lo - 0xDC00);
                                    cur.push(char::from_u32(c).unwrap_or('\u{FFFD}'));
                                } else {
                                    cur.push('\u{FFFD}');
                                    self.i = save;
                                }
                            } else {
                                cur.push(char::from_u32(cp).unwrap_or('\u{FFFD}'));
                            }
                        }
                        b'(' => {
                            if !cur.is_empty() {
                                parts.push(StrPart::Lit(std::mem::take(&mut cur)));
                            }
                            let toks = self.tokens(Some(b')'))?;
                            parts.push(StrPart::Interp(toks));
                        }
                        _ => return err("invalid escape in string literal", self.i - 2),
                    }
                }
                _ => {
                    // copy a run of plain bytes (UTF-8 kept whole)
                    let st = self.i;
                    while self.i < self.s.len() && self.s[self.i] != b'"' && self.s[self.i] != b'\\'
                    {
                        self.i += 1;
                    }
                    cur.push_str(&self.src[st..self.i]);
                }
            }
        }
        if !cur.is_empty() || parts.is_empty() {
            parts.push(StrPart::Lit(cur));
        }
        Ok(parts)
    }

    fn hex4(&mut self) -> Result<u32, SyntaxError> {
        let h = self.s.get(self.i..self.i + 4).and_then(|h| {
            std::str::from_utf8(h)
                .ok()
                .and_then(|h| u32::from_str_radix(h, 16).ok())
        });
        match h {
            Some(v) => {
                self.i += 4;
                Ok(v)
            }
            None => err("invalid \\u escape", self.i),
        }
    }

    /// Tokens up to the end, or up to the unmatched `close` (consumed).
    fn tokens(&mut self, close: Option<u8>) -> Result<Vec<Tok>, SyntaxError> {
        // interpolations nest: a string's tokens are lexed by a call within
        stacker::maybe_grow(64 * 1024, 4 * 1024 * 1024, || self.tokens_(close))
    }

    fn tokens_(&mut self, close: Option<u8>) -> Result<Vec<Tok>, SyntaxError> {
        let mut out = Vec::new();
        let mut depth = 0usize;
        loop {
            self.skip_ws();
            if self.i >= self.s.len() {
                if close.is_some() {
                    return err("unterminated string interpolation", self.i);
                }
                return Ok(out);
            }
            let pos = self.i;
            let c = self.s[self.i];
            if Some(c) == close && depth == 0 {
                self.i += 1;
                return Ok(out);
            }
            let kind = if c == b'"' {
                self.i += 1;
                T::Str(self.string()?)
            } else if c == b'.' {
                let n = self.s.get(self.i + 1).copied();
                match n {
                    Some(d) if d.is_ascii_digit() => T::Num(self.number()),
                    Some(d) if is_id_start(d) => {
                        self.i += 1;
                        let st = self.i;
                        while self.i < self.s.len() && is_id(self.s[self.i]) {
                            self.i += 1;
                        }
                        T::Field(self.src[st..self.i].to_string())
                    }
                    Some(b'.') => {
                        self.i += 2;
                        T::Op("..")
                    }
                    _ => {
                        self.i += 1;
                        T::Op(".")
                    }
                }
            } else if c.is_ascii_digit() {
                T::Num(self.number())
            } else if c == b'$' {
                self.i += 1;
                self.skip_ws();
                if self.i < self.s.len() && is_id_start(self.s[self.i]) {
                    T::Var(self.ident())
                } else {
                    return err("syntax error: $ needs a name", pos);
                }
            } else if c == b'@' {
                self.i += 1;
                if self.i < self.s.len() && is_id_start(self.s[self.i]) {
                    T::Format(self.ident())
                } else {
                    return err("syntax error: @ needs a format name", pos);
                }
            } else if is_id_start(c) {
                T::Ident(self.ident())
            } else if c == b'?' {
                if self.s[self.i..].starts_with(b"?//") {
                    self.i += 3;
                    T::Op("?//")
                } else {
                    self.i += 1;
                    T::Op("?")
                }
            } else if c == b';' {
                self.i += 1;
                T::Op(";")
            } else {
                let rest = &self.s[self.i..];
                match OPS
                    .iter()
                    .filter(|o| o.as_bytes()[0].is_ascii_punctuation())
                    .find(|o| rest.starts_with(o.as_bytes()))
                {
                    Some(o) => {
                        self.i += o.len();
                        match *o {
                            "(" | "[" | "{" => depth += 1,
                            ")" | "]" | "}" => depth = depth.saturating_sub(1),
                            _ => {}
                        }
                        T::Op(o)
                    }
                    None => {
                        return err(
                            format!(
                                "syntax error: unexpected character '{}'",
                                self.src[self.i..].chars().next().unwrap_or('?')
                            ),
                            pos,
                        )
                    }
                }
            };
            out.push(Tok { kind, pos });
        }
    }
}

/// Lex a whole program.
///
/// # Errors
///
/// A [`SyntaxError`] for an unterminated string, a bad escape or a stray character.
pub fn lex(src: &str) -> Result<Vec<Tok>, SyntaxError> {
    Lexer {
        s: src.as_bytes(),
        src,
        i: 0,
    }
    .tokens(None)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn kinds(s: &str) -> Vec<T> {
        lex(s).unwrap().into_iter().map(|t| t.kind).collect()
    }

    #[test]
    fn basic() {
        assert_eq!(
            kinds(".a | .[0] // 1.5e3"),
            vec![
                T::Field("a".into()),
                T::Op("|"),
                T::Op("."),
                T::Op("["),
                T::Num("0".into()),
                T::Op("]"),
                T::Op("//"),
                T::Num("1.5e3".into()),
            ]
        );
        assert_eq!(
            kinds("$x ?// .."),
            vec![T::Var("x".into()), T::Op("?//"), T::Op("..")]
        );
        assert_eq!(
            kinds("a::b # c\n@csv"),
            vec![T::Ident("a::b".into()), T::Format("csv".into())]
        );
    }

    #[test]
    fn interpolation() {
        let k = kinds(r#""a\(1 + (2))b\u00e9""#);
        match &k[0] {
            T::Str(p) => {
                assert_eq!(p.len(), 3);
                assert_eq!(p[0], StrPart::Lit("a".into()));
                assert_eq!(p[2], StrPart::Lit("bé".into()));
            }
            _ => panic!(),
        }
    }
}
