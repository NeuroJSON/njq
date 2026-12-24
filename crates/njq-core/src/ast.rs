// Copyright (c) 2026 Qianqian Fang. All rights reserved.
// Dual-licensed under BSD-3-Clause or GPL-3.0-or-later; see LICENSE_BSD.txt and LICENSE_GPLv3.txt.

//! The syntax tree of a jq program.

use jdai::Value;

/// Binary operators with value semantics.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BinOp {
    /// `+`
    Add,
    /// `-`
    Sub,
    /// `*`
    Mul,
    /// `/`
    Div,
    /// `%`
    Mod,
    /// `==`
    Eq,
    /// `!=`
    Ne,
    /// `<`
    Lt,
    /// `<=`
    Le,
    /// `>`
    Gt,
    /// `>=`
    Ge,
}

/// Assignment operators.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AssignOp {
    /// `=`
    Set,
    /// `|=`
    Update,
    /// `op=`: arithmetic update with the right side evaluated on `.`
    Arith(BinOp),
    /// `//=`
    Alt,
}

/// A destructuring pattern.
#[derive(Clone, Debug, PartialEq)]
pub enum Pattern {
    /// `$name`
    Var(String),
    /// `[p1, p2, ...]`
    Array(Vec<Pattern>),
    /// `{key: p, $name, ...}`
    Object(Vec<(ObjPatKey, Option<Pattern>)>),
}

/// The key of an object pattern entry.
#[derive(Clone, Debug, PartialEq)]
pub enum ObjPatKey {
    /// `$name` (binds the variable, and with a pattern destructures further)
    Var(String),
    /// A key expression: identifier, string or `(expr)`.
    Expr(Ast),
}

/// An object-construction key.
#[derive(Clone, Debug, PartialEq)]
pub enum ObjKey {
    /// `$name` or `$__loc__` shorthand; the key is the name
    Var(String),
    /// any expression yielding a string
    Expr(Ast),
}

/// A function definition.
#[derive(Clone, Debug, PartialEq)]
pub struct Def {
    /// Name.
    pub name: String,
    /// Parameters; `$x` ones start with `$`.
    pub params: Vec<String>,
    /// Body.
    pub body: Ast,
}

/// A string-literal piece after parsing.
#[derive(Clone, Debug, PartialEq)]
pub enum StrAst {
    /// Literal text.
    Lit(String),
    /// An interpolated expression.
    Interp(Ast),
}

/// An expression.
#[derive(Clone, Debug, PartialEq)]
pub enum Ast {
    /// `.`
    Identity,
    /// `..`
    RecurseAll,
    /// A constant.
    Lit(Value),
    /// A string with interpolations, optionally under a format (`@csv "..."`).
    Str(Option<String>, Vec<StrAst>),
    /// `@name` on its own
    Format(String),
    /// `t[k]`, `t.k`
    Index(Box<Ast>, Box<Ast>),
    /// `t[a:b]`
    Slice(Box<Ast>, Option<Box<Ast>>, Option<Box<Ast>>),
    /// `t[]`
    Iterate(Box<Ast>),
    /// `t.k?`, `t[k]?`, `t[a:b]?`, `t[]?`: that index, slice or iteration
    /// without its own error; one of `t` or of a key is still an error
    Opt(Box<Ast>),
    /// `try a catch b`, `a?` (no handler)
    Try(Box<Ast>, Option<Box<Ast>>),
    /// `[e]`, `[]`
    Array(Option<Box<Ast>>),
    /// `{...}`
    Object(Vec<(ObjKey, Option<Ast>)>),
    /// `-e`
    Neg(Box<Ast>),
    /// `a | b`
    Pipe(Box<Ast>, Box<Ast>),
    /// `a, b`
    Comma(Box<Ast>, Box<Ast>),
    /// arithmetic and comparison
    Bin(BinOp, Box<Ast>, Box<Ast>),
    /// `a and b`
    And(Box<Ast>, Box<Ast>),
    /// `a or b`
    Or(Box<Ast>, Box<Ast>),
    /// `a // b`
    Alt(Box<Ast>, Box<Ast>),
    /// assignments
    Assign(AssignOp, Box<Ast>, Box<Ast>),
    /// `if c then t (elif ...) else e end`
    If(Box<Ast>, Box<Ast>, Option<Box<Ast>>),
    /// `reduce src as pat (init; update)`
    Reduce(Box<Ast>, Pattern, Box<Ast>, Box<Ast>),
    /// `foreach src as pat (init; update; extract)`
    Foreach(Box<Ast>, Pattern, Box<Ast>, Box<Ast>, Option<Box<Ast>>),
    /// `src as p1 ?// p2 ... | body`
    As(Box<Ast>, Vec<Pattern>, Box<Ast>),
    /// `def f: ...; rest`
    Def(Box<Def>, Box<Ast>),
    /// `name(args)`
    Call(String, Vec<Ast>),
    /// `$name`
    Var(String),
    /// `label $name | body`
    Label(String, Box<Ast>),
    /// `break $name`
    Break(String),
    /// `$__loc__` (the line number)
    Loc(usize),
}

/// A module directive (`import`/`include`).
#[derive(Clone, Debug, PartialEq)]
pub struct Import {
    /// The path string.
    pub path: String,
    /// `as name` (code) or `as $name` (data, with the `$`); `None` for include.
    pub alias: Option<String>,
    /// Metadata object, when given.
    pub meta: Option<Ast>,
}

/// A parsed program or module.
#[derive(Clone, Debug, PartialEq)]
pub struct Module {
    /// `module {...};`
    pub meta: Option<Ast>,
    /// Imports and includes, in order.
    pub imports: Vec<Import>,
    /// Top-level definitions (a module) followed by the body.
    pub defs: Vec<Def>,
    /// The main expression; `None` in a library module.
    pub body: Option<Ast>,
}
