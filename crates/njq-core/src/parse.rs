// Copyright (c) 2026 Qianqian Fang. All rights reserved.
// Dual-licensed under BSD-3-Clause or GPL-3.0-or-later; see LICENSE_BSD.txt and LICENSE_GPLv3.txt.

//! The parser: tokens to [`Module`]. Precedence, loosest first, as jq's grammar:
//! `|` (right), `,` (left), `//` (right), `=` `|=` `+=` ... (none), `or`, `and`,
//! comparisons (none), `+ -`, `* / %`, unary `-`, postfix (`?`, `.k`, `[..]`).

use jdai::{DType, Value};

use crate::ast::*;
use crate::lex::{lex, StrPart, SyntaxError, Tok, T};

struct P<'a> {
    toks: &'a [Tok],
    i: usize,
    src: &'a str,
    end: usize,
    /// how deeply the expression being parsed nests (see `MAX_DEPTH`)
    depth: usize,
}

/// The deepest nesting a program may have (jq's parser stops at 10000 too):
/// deeper programs would overflow the stack in the passes that recurse.
const MAX_DEPTH: usize = 10_000;

type R<X> = Result<X, SyntaxError>;

const KEYWORDS: [&str; 20] = [
    "def",
    "if",
    "then",
    "elif",
    "else",
    "end",
    "as",
    "reduce",
    "foreach",
    "try",
    "catch",
    "label",
    "import",
    "include",
    "and",
    "or",
    "not_kw_placeholder",
    "__loc__",
    "module",
    "break",
];

fn is_keyword(s: &str) -> bool {
    KEYWORDS.contains(&s) && s != "not_kw_placeholder"
}

/// A number literal as a value: integers beyond 2^53 stay exact (int64,
/// uint64), as jq 1.7 keeps the literal; everything else is a double.
pub fn number_literal(s: &str) -> Value {
    if !s.contains(['.', 'e', 'E']) {
        if let Ok(i) = s.parse::<i64>() {
            if i.unsigned_abs() > (1u64 << 53) {
                return Value::integer(i, DType::Int64);
            }
        } else if let Ok(u) = s.parse::<u64>() {
            return Value::uinteger(u, DType::UInt64);
        } else if s
            .strip_prefix('-')
            .unwrap_or(s)
            .bytes()
            .all(|c| c.is_ascii_digit())
        {
            return Value::bignum(s);
        }
    }
    let d = s.parse::<f64>().unwrap_or(f64::INFINITY);
    // jq 1.7 keeps a literal's spelling (`1.000`) until arithmetic touches it
    match jdai::json::decimal_spelling(s.as_bytes()) {
        Some(t) if t.trim_start_matches('-').starts_with("0.0000") || t != format!("{d}") => {
            Value::bignum(t)
        }
        _ => Value::number(DType::Double, d),
    }
}

impl<'a> P<'a> {
    fn peek(&self) -> Option<&'a T> {
        self.toks.get(self.i).map(|t| &t.kind)
    }

    fn pos(&self) -> usize {
        self.toks.get(self.i).map(|t| t.pos).unwrap_or(self.end)
    }

    fn line(&self) -> usize {
        let p = self.pos().min(self.src.len());
        1 + self.src.as_bytes()[..p]
            .iter()
            .filter(|&&c| c == b'\n')
            .count()
    }

    fn err<X>(&self, what: &str) -> R<X> {
        let found = match self.peek() {
            None => "end of program".to_string(),
            Some(T::Op(o)) => format!("'{o}'"),
            Some(T::Ident(s)) => format!("'{s}'"),
            Some(T::Field(s)) => format!("'.{s}'"),
            Some(T::Var(s)) => format!("'${s}'"),
            Some(T::Format(s)) => format!("'@{s}'"),
            Some(T::Num(s)) => format!("'{s}'"),
            Some(T::Str(_)) => "string".to_string(),
        };
        Err(SyntaxError {
            msg: format!("syntax error: expected {what}, found {found}"),
            pos: self.pos(),
        })
    }

    fn err_msg<X>(&self, msg: &str) -> R<X> {
        Err(SyntaxError {
            msg: format!("syntax error: {msg}"),
            pos: self.pos(),
        })
    }

    fn is_op(&self, o: &str) -> bool {
        matches!(self.peek(), Some(T::Op(x)) if *x == o)
    }

    fn is_kw(&self, k: &str) -> bool {
        matches!(self.peek(), Some(T::Ident(x)) if x == k)
    }

    fn eat_op(&mut self, o: &str) -> bool {
        if self.is_op(o) {
            self.i += 1;
            true
        } else {
            false
        }
    }

    fn eat_kw(&mut self, k: &str) -> bool {
        if self.is_kw(k) {
            self.i += 1;
            true
        } else {
            false
        }
    }

    fn expect_op(&mut self, o: &str) -> R<()> {
        if self.eat_op(o) {
            Ok(())
        } else {
            self.err(&format!("'{o}'"))
        }
    }

    fn expect_kw(&mut self, k: &str) -> R<()> {
        if self.eat_kw(k) {
            Ok(())
        } else {
            self.err(&format!("'{k}'"))
        }
    }

    fn at_end(&self) -> bool {
        self.i >= self.toks.len()
    }

    // ---- expressions --------------------------------------------------

    /// One level deeper: an error past `MAX_DEPTH`.
    fn bump(&mut self) -> R<()> {
        self.depth += 1;
        if self.depth > MAX_DEPTH {
            return self.err_msg("the program nests too deeply");
        }
        Ok(())
    }

    /// `f` one level deeper, on a stack with room for it.
    fn nested<X>(&mut self, f: impl FnOnce(&mut Self) -> R<X>) -> R<X> {
        let d0 = self.depth;
        let r = self
            .bump()
            .and_then(|_| stacker::maybe_grow(64 * 1024, 4 * 1024 * 1024, || f(self)));
        self.depth = d0;
        r
    }

    fn pipe(&mut self, no_comma: bool) -> R<Ast> {
        stacker::maybe_grow(64 * 1024, 4 * 1024 * 1024, || self.pipe_(no_comma))
    }

    fn pipe_(&mut self, no_comma: bool) -> R<Ast> {
        if self.is_kw("def") {
            let d = self.def()?;
            let rest = self.nested(|p| p.pipe(no_comma))?;
            return Ok(Ast::Def(Box::new(d), Box::new(rest)));
        }
        let lhs = if no_comma {
            self.binding(no_comma)?
        } else {
            self.comma()?
        };
        if self.eat_op("|") {
            let rhs = self.nested(|p| p.pipe(no_comma))?;
            return Ok(Ast::Pipe(Box::new(lhs), Box::new(rhs)));
        }
        Ok(lhs)
    }

    fn comma(&mut self) -> R<Ast> {
        let d0 = self.depth;
        let r = self.comma_();
        self.depth = d0;
        r
    }

    fn comma_(&mut self) -> R<Ast> {
        let mut l = self.binding(false)?;
        while self.eat_op(",") {
            self.bump()?;
            let r = self.binding(false)?;
            l = Ast::Comma(Box::new(l), Box::new(r));
        }
        Ok(l)
    }

    /// An expression, or `expression as patterns | body`: a binding takes all
    /// of the expression before it (jq 1.8; `1 + 2 as $x` binds 3), and its
    /// body all that follows.
    fn binding(&mut self, no_comma: bool) -> R<Ast> {
        let e = self.alt()?;
        if !self.eat_kw("as") {
            return Ok(e);
        }
        let mut pats = vec![self.pattern()?];
        while self.eat_op("?//") {
            pats.push(self.pattern()?);
        }
        self.expect_op("|")?;
        let body = self.nested(|p| p.pipe(no_comma))?;
        Ok(Ast::As(Box::new(e), pats, Box::new(body)))
    }

    fn alt(&mut self) -> R<Ast> {
        stacker::maybe_grow(64 * 1024, 4 * 1024 * 1024, || self.alt_())
    }

    fn alt_(&mut self) -> R<Ast> {
        let l = self.assign()?;
        if self.eat_op("//") {
            let r = self.nested(|p| p.alt())?;
            return Ok(Ast::Alt(Box::new(l), Box::new(r)));
        }
        Ok(l)
    }

    fn assign(&mut self) -> R<Ast> {
        let l = self.or()?;
        let op = match self.peek() {
            Some(T::Op("=")) => AssignOp::Set,
            Some(T::Op("|=")) => AssignOp::Update,
            Some(T::Op("+=")) => AssignOp::Arith(BinOp::Add),
            Some(T::Op("-=")) => AssignOp::Arith(BinOp::Sub),
            Some(T::Op("*=")) => AssignOp::Arith(BinOp::Mul),
            Some(T::Op("/=")) => AssignOp::Arith(BinOp::Div),
            Some(T::Op("%=")) => AssignOp::Arith(BinOp::Mod),
            Some(T::Op("//=")) => AssignOp::Alt,
            _ => return Ok(l),
        };
        self.i += 1;
        // the right side of an assignment may itself hold `//` (jq: `.a = .b // 1`
        // assigns `.b // 1`, since the nonassoc '=' rule takes an Exp)
        let r = self.alt()?;
        Ok(Ast::Assign(op, Box::new(l), Box::new(r)))
    }

    fn or(&mut self) -> R<Ast> {
        let d0 = self.depth;
        let r = self.or_();
        self.depth = d0;
        r
    }

    fn or_(&mut self) -> R<Ast> {
        let mut l = self.and()?;
        while self.eat_kw("or") {
            self.bump()?;
            let r = self.and()?;
            l = Ast::Or(Box::new(l), Box::new(r));
        }
        Ok(l)
    }

    fn and(&mut self) -> R<Ast> {
        let d0 = self.depth;
        let r = self.and_();
        self.depth = d0;
        r
    }

    fn and_(&mut self) -> R<Ast> {
        let mut l = self.cmp()?;
        while self.eat_kw("and") {
            self.bump()?;
            let r = self.cmp()?;
            l = Ast::And(Box::new(l), Box::new(r));
        }
        Ok(l)
    }

    fn cmp(&mut self) -> R<Ast> {
        let l = self.add()?;
        let op = match self.peek() {
            Some(T::Op("==")) => BinOp::Eq,
            Some(T::Op("!=")) => BinOp::Ne,
            Some(T::Op("<")) => BinOp::Lt,
            Some(T::Op("<=")) => BinOp::Le,
            Some(T::Op(">")) => BinOp::Gt,
            Some(T::Op(">=")) => BinOp::Ge,
            _ => return Ok(l),
        };
        self.i += 1;
        let r = self.add()?;
        Ok(Ast::Bin(op, Box::new(l), Box::new(r)))
    }

    fn add(&mut self) -> R<Ast> {
        let d0 = self.depth;
        let r = self.add_();
        self.depth = d0;
        r
    }

    fn add_(&mut self) -> R<Ast> {
        let mut l = self.mul()?;
        loop {
            let op = match self.peek() {
                Some(T::Op("+")) => BinOp::Add,
                Some(T::Op("-")) => BinOp::Sub,
                _ => return Ok(l),
            };
            self.i += 1;
            self.bump()?;
            let r = self.mul()?;
            l = Ast::Bin(op, Box::new(l), Box::new(r));
        }
    }

    fn mul(&mut self) -> R<Ast> {
        let d0 = self.depth;
        let r = self.mul_();
        self.depth = d0;
        r
    }

    fn mul_(&mut self) -> R<Ast> {
        let mut l = self.unary()?;
        loop {
            let op = match self.peek() {
                Some(T::Op("*")) => BinOp::Mul,
                Some(T::Op("/")) => BinOp::Div,
                Some(T::Op("%")) => BinOp::Mod,
                _ => return Ok(l),
            };
            self.i += 1;
            self.bump()?;
            let r = self.unary()?;
            l = Ast::Bin(op, Box::new(l), Box::new(r));
        }
    }

    fn unary(&mut self) -> R<Ast> {
        stacker::maybe_grow(64 * 1024, 4 * 1024 * 1024, || self.unary_())
    }

    fn unary_(&mut self) -> R<Ast> {
        if self.eat_op("-") {
            let e = self.nested(|p| p.unary())?;
            return Ok(Ast::Neg(Box::new(e)));
        }
        self.postfix()
    }

    fn postfix(&mut self) -> R<Ast> {
        // `(.a)?` covers all of the term, `.a?` its last step
        let mut whole = matches!(self.peek(), Some(T::Op("(")));
        let mut t = self.term()?;
        loop {
            if !matches!(self.peek(), Some(T::Op("?"))) {
                whole = false;
            }
            match self.peek() {
                Some(T::Field(f)) => {
                    let f = f.clone();
                    self.i += 1;
                    t = Ast::Index(Box::new(t), Box::new(Ast::Lit(Value::string(&f))));
                }
                Some(T::Op(".")) => {
                    // `t."k"` and `t.[e]`
                    match self.toks.get(self.i + 1).map(|t| &t.kind) {
                        Some(T::Str(_)) => {
                            self.i += 1;
                            let k = self.term()?;
                            t = Ast::Index(Box::new(t), Box::new(k));
                        }
                        Some(T::Op("[")) => {
                            self.i += 1;
                        }
                        _ => return self.err("a field name, string or '[' after '.'"),
                    }
                }
                Some(T::Op("[")) => {
                    self.i += 1;
                    t = self.bracket(t)?;
                }
                Some(T::Op("?")) => {
                    self.i += 1;
                    let step = matches!(t, Ast::Index(..) | Ast::Slice(..) | Ast::Iterate(_));
                    t = if step && !whole {
                        Ast::Opt(Box::new(t))
                    } else {
                        Ast::Try(Box::new(t), None)
                    };
                }
                _ => return Ok(t),
            }
        }
    }

    /// After `t[`: index, iterate or slice.
    fn bracket(&mut self, t: Ast) -> R<Ast> {
        let t = Box::new(t);
        if self.eat_op("]") {
            return Ok(Ast::Iterate(t));
        }
        if self.eat_op(":") {
            let hi = self.pipe(false)?;
            self.expect_op("]")?;
            return Ok(Ast::Slice(t, None, Some(Box::new(hi))));
        }
        let e = self.pipe(false)?;
        if self.eat_op(":") {
            if self.eat_op("]") {
                return Ok(Ast::Slice(t, Some(Box::new(e)), None));
            }
            let hi = self.pipe(false)?;
            self.expect_op("]")?;
            return Ok(Ast::Slice(t, Some(Box::new(e)), Some(Box::new(hi))));
        }
        self.expect_op("]")?;
        Ok(Ast::Index(t, Box::new(e)))
    }

    fn string(&mut self, parts: &[StrPart], fmt: Option<String>) -> R<Ast> {
        let mut out = Vec::new();
        for p in parts {
            match p {
                StrPart::Lit(s) => out.push(StrAst::Lit(s.clone())),
                StrPart::Interp(toks) => {
                    let mut sub = P {
                        toks,
                        i: 0,
                        src: self.src,
                        end: self.pos(),
                        depth: self.depth,
                    };
                    let e = sub.pipe(false)?;
                    if !sub.at_end() {
                        return sub.err("')' to close the interpolation");
                    }
                    out.push(StrAst::Interp(e));
                }
            }
        }
        if fmt.is_none() {
            if let [StrAst::Lit(s)] = out.as_slice() {
                return Ok(Ast::Lit(Value::string(s)));
            }
        }
        Ok(Ast::Str(fmt, out))
    }

    fn term(&mut self) -> R<Ast> {
        self.nested(|p| p.term_())
    }

    fn term_(&mut self) -> R<Ast> {
        // borrowed, not cloned: a string token holds its interpolations' tokens
        let Some(tok) = self.peek() else {
            return self.err("an expression");
        };
        match tok {
            T::Op(".") => {
                self.i += 1;
                if let Some(T::Str(_)) = self.peek() {
                    let k = self.term()?;
                    return Ok(Ast::Index(Box::new(Ast::Identity), Box::new(k)));
                }
                Ok(Ast::Identity)
            }
            T::Op("..") => {
                self.i += 1;
                Ok(Ast::RecurseAll)
            }
            T::Field(f) => {
                self.i += 1;
                Ok(Ast::Index(
                    Box::new(Ast::Identity),
                    Box::new(Ast::Lit(Value::string(f))),
                ))
            }
            T::Num(n) => {
                self.i += 1;
                Ok(Ast::Lit(number_literal(n)))
            }
            T::Str(parts) => {
                self.i += 1;
                self.string(parts, None)
            }
            T::Format(f) => {
                self.i += 1;
                if let Some(T::Str(parts)) = self.peek().cloned() {
                    self.i += 1;
                    return self.string(&parts, Some(f.clone()));
                }
                Ok(Ast::Format(f.clone()))
            }
            T::Op("(") => {
                self.i += 1;
                let e = self.pipe(false)?;
                self.expect_op(")")?;
                Ok(e)
            }
            T::Op("[") => {
                self.i += 1;
                if self.eat_op("]") {
                    return Ok(Ast::Array(None));
                }
                let e = self.pipe(false)?;
                self.expect_op("]")?;
                Ok(Ast::Array(Some(Box::new(e))))
            }
            T::Op("{") => {
                self.i += 1;
                self.object()
            }
            T::Var(v) => {
                self.i += 1;
                if v == "__loc__" {
                    return Ok(Ast::Loc(self.line()));
                }
                Ok(Ast::Var(v.clone()))
            }
            T::Ident(k) => match k.as_str() {
                "if" => {
                    self.i += 1;
                    self.if_rest()
                }
                "try" => {
                    self.i += 1;
                    let body = self.postfix_try()?;
                    let handler = if self.eat_kw("catch") {
                        Some(Box::new(self.postfix_try()?))
                    } else {
                        None
                    };
                    Ok(Ast::Try(Box::new(body), handler))
                }
                "reduce" => {
                    self.i += 1;
                    let src = self.alt()?;
                    self.expect_kw("as")?;
                    let pat = self.pattern()?;
                    self.expect_op("(")?;
                    let init = self.pipe(false)?;
                    self.expect_op(";")?;
                    let upd = self.pipe(false)?;
                    self.expect_op(")")?;
                    Ok(Ast::Reduce(
                        Box::new(src),
                        pat,
                        Box::new(init),
                        Box::new(upd),
                    ))
                }
                "foreach" => {
                    self.i += 1;
                    let src = self.alt()?;
                    self.expect_kw("as")?;
                    let pat = self.pattern()?;
                    self.expect_op("(")?;
                    let init = self.pipe(false)?;
                    self.expect_op(";")?;
                    let upd = self.pipe(false)?;
                    let ext = if self.eat_op(";") {
                        Some(Box::new(self.pipe(false)?))
                    } else {
                        None
                    };
                    self.expect_op(")")?;
                    Ok(Ast::Foreach(
                        Box::new(src),
                        pat,
                        Box::new(init),
                        Box::new(upd),
                        ext,
                    ))
                }
                "label" => {
                    self.i += 1;
                    let Some(T::Var(name)) = self.peek().cloned() else {
                        return self.err("'$name' after label");
                    };
                    self.i += 1;
                    self.expect_op("|")?;
                    let body = self.pipe(false)?;
                    Ok(Ast::Label(name, Box::new(body)))
                }
                "break" => {
                    self.i += 1;
                    let Some(T::Var(name)) = self.peek().cloned() else {
                        return self.err("'$name' after break");
                    };
                    self.i += 1;
                    Ok(Ast::Break(name))
                }
                "def" => {
                    let d = self.def()?;
                    let rest = self.pipe(false)?;
                    Ok(Ast::Def(Box::new(d), Box::new(rest)))
                }
                "null" | "true" | "false"
                    if !matches!(self.toks.get(self.i + 1).map(|t| &t.kind), Some(T::Op("("))) =>
                {
                    self.i += 1;
                    Ok(Ast::Lit(match k.as_str() {
                        "null" => Value::Null,
                        "true" => Value::Bool(true),
                        _ => Value::Bool(false),
                    }))
                }
                _ if is_keyword(k) => self.err("an expression"),
                _ => {
                    self.i += 1;
                    let mut args = Vec::new();
                    if self.eat_op("(") {
                        loop {
                            args.push(self.pipe(false)?);
                            if self.eat_op(";") {
                                continue;
                            }
                            self.expect_op(")")?;
                            break;
                        }
                    }
                    Ok(Ast::Call(k.clone(), args))
                }
            },
            _ => self.err("an expression"),
        }
    }

    /// The body of `try` or `catch`: a postfix term, unary minus allowed.
    fn postfix_try(&mut self) -> R<Ast> {
        if self.eat_op("-") {
            let e = self.postfix_try()?;
            return Ok(Ast::Neg(Box::new(e)));
        }
        self.postfix()
    }

    fn if_rest(&mut self) -> R<Ast> {
        let c = self.pipe(false)?;
        self.expect_kw("then")?;
        let t = self.pipe(false)?;
        let e = if self.eat_kw("elif") {
            Some(Box::new(self.if_rest()?))
        } else if self.eat_kw("else") {
            let e = self.pipe(false)?;
            self.expect_kw("end")?;
            Some(Box::new(e))
        } else {
            self.expect_kw("end")?;
            None
        };
        Ok(Ast::If(Box::new(c), Box::new(t), e))
    }

    fn object(&mut self) -> R<Ast> {
        let mut ents = Vec::new();
        if self.eat_op("}") {
            return Ok(Ast::Object(ents));
        }
        loop {
            let key = match self.peek().cloned() {
                Some(T::Var(v)) => {
                    self.i += 1;
                    if v == "__loc__" {
                        let line = self.line();
                        ents.push((
                            ObjKey::Expr(Ast::Lit(Value::string("__loc__"))),
                            Some(Ast::Object(vec![
                                (
                                    ObjKey::Expr(Ast::Lit(Value::string("file"))),
                                    Some(Ast::Lit(Value::string("<top-level>"))),
                                ),
                                (
                                    ObjKey::Expr(Ast::Lit(Value::string("line"))),
                                    Some(Ast::Lit(Value::number(DType::Double, line as f64))),
                                ),
                            ])),
                        ));
                        if self.eat_op(",") {
                            continue;
                        }
                        self.expect_op("}")?;
                        break;
                    }
                    ObjKey::Var(v)
                }
                Some(T::Ident(k)) => {
                    self.i += 1;
                    ObjKey::Expr(Ast::Lit(Value::string(&k)))
                }
                Some(T::Num(n)) => {
                    // jq refuses numeric keys; parse and report at run time
                    self.i += 1;
                    ObjKey::Expr(Ast::Lit(number_literal(&n)))
                }
                Some(T::Str(parts)) => {
                    self.i += 1;
                    ObjKey::Expr(self.string(&parts, None)?)
                }
                Some(T::Format(f)) => {
                    self.i += 1;
                    match self.peek().cloned() {
                        Some(T::Str(parts)) => {
                            self.i += 1;
                            ObjKey::Expr(self.string(&parts, Some(f))?)
                        }
                        _ => ObjKey::Expr(Ast::Format(f)),
                    }
                }
                Some(T::Op("(")) => {
                    self.i += 1;
                    let e = self.pipe(false)?;
                    self.expect_op(")")?;
                    ObjKey::Expr(e)
                }
                _ => return self.err("an object key"),
            };
            let val = if self.eat_op(":") {
                Some(self.objval()?)
            } else {
                None
            };
            ents.push((key, val));
            if self.eat_op(",") {
                continue;
            }
            self.expect_op("}")?;
            break;
        }
        Ok(Ast::Object(ents))
    }

    /// An object value: an expression without a top-level comma; pipes allowed.
    fn objval(&mut self) -> R<Ast> {
        self.pipe(true)
    }

    fn pattern(&mut self) -> R<Pattern> {
        match self.peek().cloned() {
            Some(T::Var(v)) => {
                self.i += 1;
                Ok(Pattern::Var(v))
            }
            Some(T::Op("[")) => {
                self.i += 1;
                let mut ps = Vec::new();
                if self.eat_op("]") {
                    return self.err("a pattern in '[ ]'");
                }
                loop {
                    ps.push(self.pattern()?);
                    if self.eat_op(",") {
                        continue;
                    }
                    self.expect_op("]")?;
                    break;
                }
                Ok(Pattern::Array(ps))
            }
            Some(T::Op("{")) => {
                self.i += 1;
                let mut ents = Vec::new();
                loop {
                    let key = match self.peek().cloned() {
                        Some(T::Var(v)) => {
                            self.i += 1;
                            ObjPatKey::Var(v)
                        }
                        Some(T::Ident(k)) => {
                            self.i += 1;
                            ObjPatKey::Expr(Ast::Lit(Value::string(&k)))
                        }
                        Some(T::Str(parts)) => {
                            self.i += 1;
                            ObjPatKey::Expr(self.string(&parts, None)?)
                        }
                        Some(T::Op("(")) => {
                            self.i += 1;
                            let e = self.pipe(false)?;
                            self.expect_op(")")?;
                            ObjPatKey::Expr(e)
                        }
                        _ => return self.err("an object pattern key"),
                    };
                    let sub = if self.eat_op(":") {
                        Some(self.pattern()?)
                    } else {
                        if !matches!(key, ObjPatKey::Var(_)) {
                            return self.err("':' and a pattern");
                        }
                        None
                    };
                    ents.push((key, sub));
                    if self.eat_op(",") {
                        continue;
                    }
                    self.expect_op("}")?;
                    break;
                }
                Ok(Pattern::Object(ents))
            }
            _ => self.err("a pattern ($name, [...] or {...})"),
        }
    }

    fn def(&mut self) -> R<Def> {
        self.expect_kw("def")?;
        let name = match self.peek().cloned() {
            Some(T::Ident(n)) if !is_keyword(&n) || n == "not" => n,
            Some(T::Ident(n)) => n,
            _ => return self.err("a function name"),
        };
        self.i += 1;
        let mut params = Vec::new();
        if self.eat_op("(") {
            loop {
                match self.peek().cloned() {
                    Some(T::Ident(p)) => params.push(p),
                    Some(T::Var(p)) => params.push(format!("${p}")),
                    _ => return self.err("a parameter name"),
                }
                self.i += 1;
                if self.eat_op(";") {
                    continue;
                }
                self.expect_op(")")?;
                break;
            }
        }
        self.expect_op(":")?;
        let body = self.pipe(false)?;
        self.expect_op(";")?;
        Ok(Def { name, params, body })
    }

    fn module(&mut self) -> R<Module> {
        let mut m = Module {
            meta: None,
            imports: Vec::new(),
            defs: Vec::new(),
            body: None,
        };
        if self.eat_kw("module") {
            m.meta = Some(self.postfix()?);
            self.expect_op(";")?;
        }
        loop {
            let include = if self.eat_kw("import") {
                false
            } else if self.eat_kw("include") {
                true
            } else {
                break;
            };
            let Some(T::Str(parts)) = self.peek().cloned() else {
                return self.err("a module path string");
            };
            self.i += 1;
            let path = match self.string(&parts, None)? {
                Ast::Lit(v) => v.as_str().unwrap_or_default().to_string(),
                _ => return self.err("a constant module path"),
            };
            let alias = if include {
                None
            } else {
                self.expect_kw("as")?;
                match self.peek().cloned() {
                    Some(T::Ident(a)) => {
                        self.i += 1;
                        Some(a)
                    }
                    Some(T::Var(a)) => {
                        self.i += 1;
                        Some(format!("${a}"))
                    }
                    _ => return self.err("a module alias"),
                }
            };
            let meta = if self.is_op(";") {
                None
            } else {
                Some(self.postfix()?)
            };
            self.expect_op(";")?;
            m.imports.push(Import { path, alias, meta });
        }
        // top-level defs are kept apart so a library module (no body) parses
        while self.is_kw("def") {
            let save = self.i;
            let d = self.def()?;
            if self.at_end() {
                m.defs.push(d);
                return Ok(m);
            }
            // defs followed by an expression: keep them as module-level defs
            m.defs.push(d);
            let _ = save;
        }
        if self.at_end() {
            return Ok(m);
        }
        let body = self.pipe(false)?;
        if !self.at_end() {
            return self.err("end of program");
        }
        m.body = Some(body);
        Ok(m)
    }
}

/// Parse a jq program or module.
///
/// # Errors
///
/// A [`SyntaxError`] with the offset of the offending token.
pub fn parse(src: &str) -> R<Module> {
    let toks = lex(src)?;
    let mut p = P {
        toks: &toks,
        i: 0,
        src,
        end: src.len(),
        depth: 0,
    };
    stacker::maybe_grow(64 * 1024, 16 * 1024 * 1024, || p.module())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn body(s: &str) -> Ast {
        parse(s).unwrap().body.unwrap()
    }

    #[test]
    fn precedence() {
        // 1 + 2 * 3
        match body("1 + 2 * 3") {
            Ast::Bin(BinOp::Add, _, r) => assert!(matches!(*r, Ast::Bin(BinOp::Mul, _, _))),
            e => panic!("{e:?}"),
        }
        // a, b | c  ==  (a, b) | c
        assert!(matches!(body(".a, .b | .c"), Ast::Pipe(_, _)));
        // `as` binds the rest of the pipe
        match body("1, 2 as $x | $x") {
            Ast::Comma(_, r) => assert!(matches!(*r, Ast::As(..))),
            e => panic!("{e:?}"),
        }
        assert!(matches!(body(".a = 1 // 2"), Ast::Assign(..)));
        assert!(matches!(body("try error catch . | 1"), Ast::Pipe(..)));
    }

    #[test]
    fn forms() {
        for s in [
            ".",
            "..",
            ".a.b[0][1:2][]?",
            r#"."a-b".c"#,
            "{a, $x, \"b\": 1, (.c): 2, @base64: 3}",
            "reduce .[] as [$a, {b: $c}] (0; . + $a)",
            "foreach .[] as $x (0; .+1; [$x, .])",
            "def f(g; $x): g + $x; f(.; 1)",
            "if . then 1 elif 2 then 3 end",
            "label $out | 1, break $out",
            "@csv \"\\(.)\"",
            "[.[] | {a: .b | length}]",
            ". as [$a] ?// $a | $a",
            ".a += 1 | .b |= . * 2",
            "-1 - -.x",
            "$__loc__",
            "import \"a\" as b; include \"c\"; b::f",
            "def f: 1; def g: 2; f + g",
            ".[-1:]",
            "{if: 1, then: 2}",
            ".a.[0]",
        ] {
            parse(s).unwrap_or_else(|e| panic!("{s}: {e}"));
        }
    }

    #[test]
    fn errors() {
        for s in ["(", ".a |", "{a:}", "[1,]", "if 1 then 2", "1 +"] {
            assert!(parse(s).is_err(), "{s}");
        }
    }
}
