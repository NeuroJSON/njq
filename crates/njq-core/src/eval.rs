// Copyright (c) 2026 Qianqian Fang. All rights reserved.
// Dual-licensed under BSD-3-Clause or GPL-3.0-or-later; see LICENSE_BSD.txt and LICENSE_GPLv3.txt.

//! Compilation (name resolution) and evaluation.
//!
//! A program compiles to an [`Ir`] tree whose variables, parameters and
//! labels are runtime-environment indices and whose calls point at their
//! definitions. Evaluation is lazy: every filter is a generator, an iterator
//! of results. A value travels with its path ([`Pv`]) when a path expression
//! (`path(f)`, assignment, `del`, `paths`) asks for one.

use std::cell::{Cell, OnceCell, RefCell};
use std::rc::Rc;
use std::sync::Arc;

use jdai::Value;

use crate::ast::*;
use crate::builtins::{self, Count, Nat};
use crate::val::*;

// ---- IR -------------------------------------------------------------------

/// A compiled node.
pub type R = Rc<Node>;

/// An expression and how many outputs it can have. A single output need not be
/// kept waiting for more: what computed it is freed before the value is used,
/// so an array or object nothing else holds is changed in place, not copied.
pub struct Node {
    /// The expression.
    pub ir: Ir,
    card: Cell<Card>,
    /// For an array or object, what each of its parts reads (see `split`).
    parts: OnceCell<Option<Parts>>,
}

impl Node {
    fn new(ir: Ir) -> R {
        Rc::new(Node {
            ir,
            card: Cell::new(Card::MANY),
            parts: OnceCell::new(),
        })
    }

    /// At most one output (a value or an error) in this environment.
    pub fn single(&self, env: &Env) -> bool {
        match self.card.get().most {
            Sure::Yes => true,
            Sure::Params => env.params().single,
            Sure::No => false,
        }
    }

    /// One output, never none, in this environment.
    fn exact(&self, env: &Env) -> bool {
        match self.card.get().exact {
            Sure::Yes => true,
            Sure::Params => env.params().exact,
            Sure::No => false,
        }
    }
}

/// Whether something holds of a filter's outputs.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Sure {
    /// Not known to.
    No,
    /// If it holds of the filter parameters in scope.
    Params,
    /// Always.
    Yes,
}

/// What is known of how many outputs a filter has.
#[derive(Clone, Copy, PartialEq, Eq)]
struct Card {
    /// At most one.
    most: Sure,
    /// Exactly one (an error counts).
    exact: Sure,
}

impl Card {
    const ONE: Card = Card {
        most: Sure::Yes,
        exact: Sure::Yes,
    };
    const UP_TO_ONE: Card = Card {
        most: Sure::Yes,
        exact: Sure::No,
    };
    const MANY: Card = Card {
        most: Sure::No,
        exact: Sure::No,
    };
    const PARAM: Card = Card {
        most: Sure::Params,
        exact: Sure::Params,
    };

    /// Of a filter that has an output for each combination of the two's.
    fn and(self, o: Card) -> Card {
        Card {
            most: self.most.min(o.most),
            exact: self.exact.min(o.exact),
        }
    }
}

/// Work out (and store) the cardinality of a node and all below it, from what
/// is known of the definitions it calls.
fn measure(r: &R) -> Card {
    crate::deep(|| {
        let all = |rs: &[&R]| rs.iter().fold(Card::ONE, |c, r| c.and(measure(r)));
        let c = match &r.ir {
            Ir::Id | Ir::Lit(_) | Ir::Var(_) | Ir::Format(_) | Ir::Break(_) => Card::ONE,
            Ir::RecAll => Card::MANY,
            Ir::Param(_) => Card::PARAM,
            Ir::Str(_, ps) => ps.iter().fold(Card::ONE, |c, p| match p {
                IrStr::Lit(_) => c,
                IrStr::Interp(e) => c.and(measure(e)),
            }),
            Ir::Index(a, b, false)
            | Ir::Pipe(a, b)
            | Ir::Bin(_, a, b)
            | Ir::And(a, b)
            | Ir::Or(a, b) => all(&[a, b]),
            Ir::Index(a, b, true) => Card {
                most: all(&[a, b]).most,
                exact: Sure::No,
            },
            Ir::Slice(t, lo, hi, opt) => {
                let c = [lo, hi]
                    .into_iter()
                    .flatten()
                    .fold(measure(t), |c, e| c.and(measure(e)));
                Card {
                    most: c.most,
                    exact: if *opt { Sure::No } else { c.exact },
                }
            }
            Ir::Iter(t, _) => {
                measure(t);
                Card::MANY
            }
            Ir::Try(b, None) => Card {
                most: measure(b).most,
                exact: Sure::No,
            },
            Ir::Try(b, Some(h)) => all(&[b, h]),
            Ir::Array(e) => {
                e.as_ref().map(measure);
                Card::ONE
            }
            Ir::Object(es) => es.iter().fold(Card::ONE, |c, (k, v)| c.and(all(&[k, v]))),
            Ir::Neg(e) => measure(e),
            Ir::Comma(a, b) => {
                all(&[a, b]);
                Card::MANY
            }
            Ir::Alt(a, b) => {
                let (a, b) = (measure(a), measure(b));
                Card {
                    most: a.most.min(b.most),
                    exact: a.most.min(b.exact),
                }
            }
            Ir::Assign(op, l, r) => {
                measure(l);
                let r = measure(r);
                match op {
                    AssignOp::Update => Card::ONE,
                    _ => r,
                }
            }
            Ir::If(c, t, e) => {
                let c = all(&[c, t]);
                e.as_ref().map_or(c, |e| c.and(measure(e)))
            }
            Ir::Reduce(src, pat, _, init, upd) => {
                measure_pat(pat);
                all(&[src, upd]);
                measure(init)
            }
            Ir::Foreach(src, pat, _, init, upd, ext) => {
                measure_pat(pat);
                all(&[src, init, upd]);
                ext.as_ref().map(measure);
                Card::MANY
            }
            Ir::As(src, pats, _, body) => {
                let c = pats
                    .iter()
                    .fold(all(&[src, body]), |c, p| c.and(measure_pat(p)));
                if pats.len() > 1 {
                    // an alternative may fail after some output
                    Card::MANY
                } else {
                    c
                }
            }
            Ir::Call(def, _, args) => {
                let cs: Vec<Card> = args.iter().map(measure).collect();
                let of = |d: Sure, get: fn(&Card) -> Sure| match d {
                    Sure::No => Sure::No,
                    // only the `$` parameters' values multiply
                    Sure::Yes => def
                        .value_params
                        .iter()
                        .map(|&i| get(&cs[i]))
                        .min()
                        .unwrap_or(Sure::Yes),
                    Sure::Params => {
                        let own = cs.iter().map(get).min().unwrap_or(Sure::Yes);
                        // the parameters of a definition around it count too
                        own.min(if def.inner { Sure::Params } else { Sure::Yes })
                    }
                };
                let d = def.card.get();
                Card {
                    most: of(d.most, |c| c.most),
                    exact: of(d.exact, |c| c.exact),
                }
            }
            Ir::Native(n, args) => {
                let c = args.iter().fold(Card::ONE, |c, a| c.and(measure(a)));
                match n {
                    Nat::G(_, Count::Many) => Card::MANY,
                    Nat::G(_, Count::One) => Card::ONE,
                    Nat::G(_, Count::UpToOne) => Card::UP_TO_ONE,
                    _ => c,
                }
            }
            Ir::Label(b) => Card {
                most: measure(b).most,
                exact: Sure::No,
            },
        };
        r.card.set(c);
        c
    })
}

/// The parts of an array (`a, b` in `[a, b]`) or object (its values), each with
/// the members of the input it reads.
type Parts = Vec<(R, Vec<Value>)>;

/// The members of its input a filter reads, added to `out`, if it reads the
/// input only as `.k` or `.[i]` with constant keys: false if it may read more.
fn reads(r: &R, out: &mut Vec<Value>) -> bool {
    crate::deep(|| {
        let mut all = |rs: &[&R]| rs.iter().all(|r| reads(r, out));
        match &r.ir {
            Ir::Lit(_) | Ir::Var(_) | Ir::Break(_) | Ir::Array(None) => true,
            Ir::Index(t, k, _) => match (&t.ir, &k.ir) {
                (Ir::Id, Ir::Lit(k)) => {
                    let ok = match k {
                        Value::String(_) => true,
                        _ => {
                            as_f64(k).is_some_and(|f| f.fract() == 0.0 && (0.0..16.0).contains(&f))
                        }
                    };
                    if ok && !out.iter().any(|o| equal(o, k)) {
                        out.push(k.clone());
                    }
                    ok
                }
                _ => all(&[t, k]),
            },
            Ir::Slice(t, lo, hi, _) => {
                all(&[t]) && [lo, hi].into_iter().flatten().all(|e| reads(e, out))
            }
            Ir::Str(_, ps) => ps.iter().all(|p| match p {
                IrStr::Lit(_) => true,
                IrStr::Interp(e) => reads(e, out),
            }),
            Ir::Object(es) => es.iter().all(|(k, v)| reads(k, out) && reads(v, out)),
            Ir::Array(Some(e)) | Ir::Iter(e, _) | Ir::Neg(e) | Ir::Label(e) => all(&[e]),
            Ir::Comma(a, b) | Ir::Bin(_, a, b) | Ir::And(a, b) | Ir::Or(a, b) | Ir::Alt(a, b) => {
                all(&[a, b])
            }
            Ir::If(c, t, Some(e)) => all(&[c, t, e]),
            // what follows reads what comes before it, not the input
            Ir::Pipe(a, _) | Ir::Try(a, _) => all(&[a]),
            Ir::Reduce(src, _, _, init, _) | Ir::Foreach(src, _, _, init, _, _) => {
                all(&[src, init])
            }
            Ir::As(src, _, _, body) => all(&[src, body]),
            _ => false,
        }
    })
}

/// The input of each part of an array or object, only the members it reads, so
/// that `{l: (.l + [1]), n: (.n + 1)}` can change `.l` in place though `.n` is
/// still to come. None when there is nothing to gain: another holds the input,
/// its members are small, or a part may read all of it.
fn split<'a>(ir: &'a R, v: &mut Value) -> Option<(&'a Parts, Vec<Value>)> {
    const FEW: usize = 16;
    const LARGE: usize = 64;
    let large = |v: &Value| match v {
        Value::Array(r) => r.items.len() > LARGE,
        Value::Object(m) => m.len() > LARGE,
        Value::String(s) => s.len() > 64 * LARGE,
        _ => false,
    };
    let worth = match v {
        Value::Array(r) => {
            Arc::get_mut(r).is_some_and(|r| r.items.len() <= FEW && r.items.iter().any(large))
        }
        Value::Object(m) => {
            Arc::get_mut(m).is_some_and(|m| m.len() <= FEW && m.iter().any(|(_, v)| large(v)))
        }
        _ => false,
    };
    if !worth {
        return None;
    }
    let parts = ir.parts.get_or_init(|| {
        let mut parts: Vec<R> = Vec::new();
        match &ir.ir {
            Ir::Array(Some(e)) => {
                let mut todo = vec![e];
                while let Some(e) = todo.pop() {
                    match &e.ir {
                        Ir::Comma(a, b) => todo.extend([b, a]),
                        _ => parts.push(e.clone()),
                    }
                }
            }
            Ir::Object(es) => parts.extend(es.iter().map(|(_, v)| v.clone())),
            _ => return None,
        }
        let with_reads = |p: R| {
            let mut ks = Vec::new();
            reads(&p, &mut ks).then_some((p, ks))
        };
        parts.into_iter().map(with_reads).collect()
    });
    let parts = parts.as_ref()?;
    let is_array = matches!(v, Value::Array(_));
    if parts
        .iter()
        .flat_map(|p| &p.1)
        .any(|k| is_array == matches!(k, Value::String(_)))
    {
        return None; // an error, which quotes nothing of a part
    }
    let mut inputs = Vec::with_capacity(parts.len());
    for (i, (_, ks)) in parts.iter().enumerate() {
        let mut list_part: Vec<Value> = Vec::new();
        let mut members = jdai::value::Members::new();
        for k in ks {
            // the last part to read a member gets it
            let again = parts[i + 1..]
                .iter()
                .any(|(_, ks)| ks.iter().any(|o| equal(o, k)));
            let take = |x: &mut Value| {
                if again {
                    x.clone()
                } else {
                    std::mem::replace(x, Value::Null)
                }
            };
            match (&mut *v, k) {
                (Value::Array(r), k) => {
                    let at = as_f64(k).unwrap_or(0.0) as usize;
                    let r = Arc::get_mut(r)?;
                    if let Some(x) = r.items.get_mut(at) {
                        if list_part.len() <= at {
                            list_part.resize(at + 1, Value::Null);
                        }
                        list_part[at] = take(x);
                    }
                }
                (Value::Object(m), Value::String(s)) => {
                    let m = Arc::get_mut(m)?;
                    if let Some(at) = m.position(s) {
                        obj_set(&mut members, s, take(m.value_at_mut(at)));
                    }
                }
                _ => {}
            }
        }
        inputs.push(if is_array {
            list(list_part)
        } else {
            Value::Object(Arc::new(members))
        });
    }
    Some((parts, inputs))
}

fn measure_pat(p: &Pat) -> Card {
    crate::deep(|| match p {
        Pat::Var(_) => Card::ONE,
        Pat::Arr(ps) => ps.iter().fold(Card::ONE, |c, p| c.and(measure_pat(p))),
        Pat::Obj(es) => es.iter().fold(Card::ONE, |c, (k, _, _, p)| {
            let c = c.and(measure(k));
            p.as_ref().map_or(c, |p| c.and(measure_pat(p)))
        }),
    })
}

/// Work out the cardinality of these definitions: each is taken to have one
/// output until its body says otherwise, again until nothing changes, so that
/// a recursive one can keep it.
fn settle(defs: &[Rc<FnDef>]) {
    loop {
        let mut changed = false;
        for d in defs {
            let body = d.body.borrow().clone();
            if let Some(b) = body {
                let c = measure(&b);
                changed |= c != d.card.get();
                d.card.set(c);
            }
        }
        if !changed {
            return;
        }
    }
}

/// A compiled function definition; its body is set after the definition is
/// in scope, so it can call itself. A recursive body holds its own definition,
/// a reference cycle the owning [`Compiler`] or [`Program`] breaks when dropped.
pub struct FnDef {
    /// Name, for messages.
    pub name: String,
    /// The body (None before it is compiled and after the cycle is broken).
    pub body: RefCell<Option<R>>,
    /// Indices of the `$` parameters among all parameters.
    pub value_params: Vec<usize>,
    /// Parameter count.
    pub arity: usize,
    /// For each parameter, whether the body calls it as a filter (a `$`
    /// parameter usually is not, and then needs no closure).
    called: RefCell<Vec<bool>>,
    /// Defined where filter parameters of another definition are in scope.
    inner: bool,
    card: Cell<Card>,
}

/// A compiled pattern.
#[derive(Clone)]
pub enum Pat {
    /// Bind slot `i` of the binding list.
    Var(usize),
    /// Destructure an array.
    Arr(Vec<Pat>),
    /// Destructure an object: key, how many slots the key expression sees,
    /// optional slot to bind the member to, sub-pattern.
    Obj(Vec<(R, usize, Option<usize>, Option<Pat>)>),
}

/// A compiled string piece.
pub enum IrStr {
    /// Text.
    Lit(String),
    /// An interpolation.
    Interp(R),
}

/// Compiled expressions.
pub enum Ir {
    /// `.`
    Id,
    /// `..`
    RecAll,
    /// A constant.
    Lit(Value),
    /// A string with interpolations under an optional format.
    Str(Option<String>, Vec<IrStr>),
    /// `@fmt`
    Format(String),
    /// `t[k]`, and whether its error is left out (`t[k]?`)
    Index(R, R, bool),
    /// `t[a:b]`, `t[a:b]?`
    Slice(R, Option<R>, Option<R>, bool),
    /// `t[]`, `t[]?`
    Iter(R, bool),
    /// `try a catch b`
    Try(R, Option<R>),
    /// `[e]`
    Array(Option<R>),
    /// `{k: v, ...}`
    Object(Vec<(R, R)>),
    /// `-e`
    Neg(R),
    /// `a | b`
    Pipe(R, R),
    /// `a, b`
    Comma(R, R),
    /// arithmetic/comparison
    Bin(BinOp, R, R),
    /// `and`
    And(R, R),
    /// `or`
    Or(R, R),
    /// `//`
    Alt(R, R),
    /// assignment
    Assign(AssignOp, R, R),
    /// conditional
    If(R, R, Option<R>),
    /// `reduce`: source, pattern, slot count, init, update
    Reduce(R, Pat, usize, R, R),
    /// `foreach`
    Foreach(R, Pat, usize, R, R, Option<R>),
    /// `as` with alternatives: source, patterns, slot count, body
    As(R, Vec<Pat>, usize, R),
    /// variable at an environment index
    Var(usize),
    /// call a definition: the definition, how many entries to drop from the
    /// caller's environment to reach the definition's, the arguments
    Call(Rc<FnDef>, usize, Vec<R>),
    /// call a filter parameter at an environment index
    Param(usize),
    /// a native builtin
    Native(Nat, Vec<R>),
    /// `label $x | body`
    Label(R),
    /// `break $x`: environment index of the label
    Break(usize),
}

// ---- runtime environment ------------------------------------------------

/// A filter argument: its body and the environment it was written in.
pub struct Closure {
    /// Body.
    pub body: R,
    /// Environment.
    pub env: Env,
}

/// An environment entry.
#[derive(Clone)]
pub enum Ent {
    /// A variable.
    Val(Value),
    /// A filter parameter.
    Clo(Rc<Closure>),
    /// A label's runtime id.
    Label(u64),
}

/// A persistent environment (innermost first).
#[derive(Clone, Default)]
pub struct Env(Option<Rc<(Ent, Env, Params)>>);

/// What holds of every filter parameter in an environment.
#[derive(Clone, Copy)]
struct Params {
    /// Each has at most one output.
    single: bool,
    /// Each has exactly one.
    exact: bool,
}

/// Entries and the environments their closures hold can form a chain as long
/// as a recursion was deep: freed in a loop, not by recursion.
impl Drop for Env {
    fn drop(&mut self) {
        let mut cur = self.0.take();
        let mut more = Vec::new();
        while let Some(n) = cur {
            cur = None;
            if let Ok((ent, mut rest, _)) = Rc::try_unwrap(n) {
                if let Ent::Clo(c) = ent {
                    if let Ok(mut c) = Rc::try_unwrap(c) {
                        more.extend(c.env.0.take());
                    }
                }
                cur = rest.0.take();
            }
            cur = cur.or_else(|| more.pop());
        }
    }
}

impl Env {
    /// With `e` on top.
    pub fn push(&self, e: Ent) -> Env {
        let mut p = self.params();
        if let Ent::Clo(c) = &e {
            p.single &= c.body.single(&c.env);
            p.exact &= c.body.exact(&c.env);
        }
        Env(Some(Rc::new((e, self.clone(), p))))
    }

    fn params(&self) -> Params {
        self.0.as_ref().map_or(
            Params {
                single: true,
                exact: true,
            },
            |n| n.2,
        )
    }

    /// The entry `i` from the top.
    pub fn get(&self, i: usize) -> &Ent {
        let mut cur = self;
        for _ in 0..i {
            cur = &cur.0.as_ref().expect("env index").1;
        }
        &cur.0.as_ref().expect("env index").0
    }

    /// Without the `n` top entries.
    pub fn drop_n(&self, n: usize) -> Env {
        let mut cur = self;
        for _ in 0..n {
            cur = &cur.0.as_ref().expect("env index").1;
        }
        cur.clone()
    }
}

// ---- paths ----------------------------------------------------------------

/// A path as a persistent list (last key on top).
#[derive(Clone, Default)]
pub struct PList(Option<Rc<(Value, PList)>>);

impl PList {
    /// With `k` appended.
    pub fn push(&self, k: Value) -> PList {
        PList(Some(Rc::new((k, self.clone()))))
    }

    /// The keys, first to last.
    pub fn to_vec(&self) -> Vec<Value> {
        let mut v = Vec::new();
        let mut cur = self;
        while let Some(n) = &cur.0 {
            v.push(n.0.clone());
            cur = &n.1;
        }
        v.reverse();
        v
    }

    /// A path from a list of keys.
    pub fn from_slice(ks: &[Value]) -> PList {
        ks.iter().fold(PList::default(), |p, k| p.push(k.clone()))
    }
}

/// Path tracking state of a value.
#[derive(Clone)]
pub enum Pth {
    /// Not tracking.
    No,
    /// This value is at this path of the root.
    At(PList),
    /// Tracking, but the value is not at any path (a constant, a sum...).
    Bad,
}

impl Pth {
    /// The state of a value computed from one in this state.
    pub fn bad(&self) -> Pth {
        match self {
            Pth::No => Pth::No,
            _ => Pth::Bad,
        }
    }
}

/// A value and its path.
#[derive(Clone)]
pub struct Pv {
    /// The value.
    pub v: Value,
    /// Its path.
    pub p: Pth,
}

impl Pv {
    /// An untracked value.
    pub fn val(v: Value) -> Pv {
        Pv { v, p: Pth::No }
    }

    /// A value derived from this one, not at a path.
    pub fn derived(&self, v: Value) -> Pv {
        Pv { v, p: self.p.bad() }
    }

    /// This value, untracked.
    pub fn plain(&self) -> Pv {
        Pv::val(self.v.clone())
    }

    /// The child at key `k` with value `v`.
    pub fn child(&self, k: Value, v: Value) -> Res<Pv> {
        let p = match &self.p {
            Pth::No => Pth::No,
            Pth::At(l) => Pth::At(l.push(k)),
            Pth::Bad => {
                return Err(Exn::msg(format!(
                    "Invalid path expression near attempt to access element {} of {}",
                    crate::fmt::dump_compact(&k),
                    trunc_to(&self.v, 29)
                )))
            }
        };
        Ok(Pv { v, p })
    }
}

/// jq's error for a path expression over a computed value.
pub fn invalid_path(v: &Value) -> Exn {
    Exn::msg(format!("Invalid path expression with result {}", trunc(v)))
}

// ---- context ----------------------------------------------------------------

/// The input source `input`/`inputs` read from.
pub type Inputs = Box<dyn Iterator<Item = Result<Value, String>>>;

/// What a running program shares: its inputs and settings.
pub struct Cx {
    /// Remaining inputs.
    pub inputs: RefCell<Option<Inputs>>,
    /// The current input's file name.
    pub filename: RefCell<Option<String>>,
    /// Label id counter.
    pub labels: Cell<u64>,
    /// Lines written by `debug`/`stderr` go here.
    pub stderr: RefCell<Box<dyn std::io::Write>>,
    /// Format of the current input (njq's `input_format`).
    pub input_format: RefCell<String>,
    /// Module search paths (for `modulemeta`).
    pub lib_paths: RefCell<Vec<std::path::PathBuf>>,
    /// Lines of the current input read so far, as jq counts them
    /// (`input_line_number`).
    pub line_number: Cell<usize>,
    /// The directory of the program file (`get_prog_origin`), when there is one.
    pub prog_origin: RefCell<Option<String>>,
}

impl Default for Cx {
    fn default() -> Self {
        Cx {
            inputs: RefCell::new(None),
            filename: RefCell::new(None),
            labels: Cell::new(0),
            stderr: RefCell::new(Box::new(std::io::stderr())),
            input_format: RefCell::new("json".into()),
            lib_paths: RefCell::new(Vec::new()),
            line_number: Cell::new(0),
            prog_origin: RefCell::new(None),
        }
    }
}

impl Cx {
    /// The next input.
    pub fn next_input(&self) -> Option<Result<Value, String>> {
        self.inputs.borrow_mut().as_mut()?.next()
    }
}

/// A result stream.
pub type Outs = Box<dyn Iterator<Item = Res<Pv>>>;

/// One result.
pub fn one(x: Res<Pv>) -> Outs {
    Box::new(std::iter::once(x))
}

/// No results.
pub fn none() -> Outs {
    Box::new(std::iter::empty())
}

/// Run a deeply nested iterator on a stack that grows as needed.
struct Grow(Outs);

/// A deep chain is dropped as deeply as it was built: each level frees its
/// inner iterator with stack room (no cap: freeing must not fail).
impl Drop for Grow {
    fn drop(&mut self) {
        let inner = std::mem::replace(&mut self.0, Box::new(std::iter::empty()));
        stacker::maybe_grow(RED_ZONE, SEGMENT, move || drop(inner));
    }
}

impl Iterator for Grow {
    type Item = Res<Pv>;
    fn next(&mut self) -> Option<Res<Pv>> {
        on_stack(|| self.0.next()).unwrap_or_else(|| Some(Err(Exn::msg(TOO_DEEP))))
    }
}

/// Values of a filter, untracked, collected (stops at the first error).
pub fn collect(cx: &Rc<Cx>, f: &R, env: &Env, v: Value) -> Res<Vec<Value>> {
    let mut it = run(cx, f, env, Pv::val(v));
    if f.single(env) {
        return it.next().map(|r| r.map(|p| p.v)).into_iter().collect();
    }
    it.map(|r| r.map(|p| p.v)).collect()
}

/// A value for each output of a filter: a filter with a single one gets the
/// value itself, others a copy each.
pub struct Own<T> {
    v: Option<T>,
    single: bool,
}

impl<T: Clone> Own<T> {
    /// `v` for each output of `src`.
    pub fn new(v: T, src: &R, env: &Env) -> Own<T> {
        Own {
            v: Some(v),
            single: src.single(env),
        }
    }

    /// The value for the next output.
    pub fn get(&mut self) -> T {
        let v = if self.single {
            self.v.take()
        } else {
            self.v.clone()
        };
        v.expect("a single output")
    }
}

/// Evaluate `f` over each output of `src` (cartesian, `src` outer). What
/// computed a single output is freed before `f` runs.
pub fn each<F>(cx: &Rc<Cx>, src: &R, env: &Env, pv: Pv, mut f: F) -> Outs
where
    F: FnMut(Pv) -> Outs + 'static,
{
    if !src.single(env) {
        return bind(run(cx, src, env, pv), f);
    }
    let r = run(cx, src, env, pv).next();
    match r {
        None => none(),
        Some(Ok(x)) => f(x),
        Some(Err(e)) => one(Err(e)),
    }
}

/// Evaluate `f` over each output of `src` (cartesian, `src` outer).
fn bind<F>(src: Outs, f: F) -> Outs
where
    F: FnMut(Pv) -> Outs + 'static,
{
    let mut f = f;
    // nested binds recurse through next(): each level checks its stack
    Box::new(Grow(Box::new(src.flat_map(move |r| match r {
        Ok(x) => f(x),
        Err(e) => one(Err(e)),
    }))))
}

/// What evaluating a node comes to.
enum Step {
    /// These outputs.
    Done(Outs),
    /// The outputs of another node, a branch taken.
    Tail(R, Env, Pv),
    /// The same, of a definition or parameter called.
    Call(R, Env, Pv),
}

/// Evaluate a filter. Branches and calls in tail position are a loop here, so
/// a recursion like `def f: if g then . else h | f end` uses no stack.
pub fn run(cx: &Rc<Cx>, ir: &R, env: &Env, pv: Pv) -> Outs {
    let r = on_stack(|| {
        let mut calls = false;
        let mut step = run_step(cx, ir, env, pv);
        loop {
            let (ir, env, pv) = match step {
                Step::Done(o) if calls => return Box::new(Grow(o)) as Outs,
                Step::Done(o) => return o,
                Step::Tail(ir, env, pv) => (ir, env, pv),
                Step::Call(ir, env, pv) => {
                    calls = true;
                    (ir, env, pv)
                }
            };
            step = run_step(cx, &ir, &env, pv);
        }
    });
    r.unwrap_or_else(|| one(Err(Exn::msg(TOO_DEEP))))
}

const RED_ZONE: usize = 64 * 1024;
const SEGMENT: usize = 4 * 1024 * 1024;
/// The most stack segments evaluation may add (64 x 4 MiB): deeper
/// recursion (`def f: [f]; f`) is an error rather than exhausted memory.
const MAX_SEGMENTS: usize = 64;
const TOO_DEEP: &str = "Maximum recursion depth exceeded";

thread_local! {
    static SEGMENTS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// `f`, a recursion whose depth the input sets, with stack room as `on_stack`
/// gives it: past `MAX_SEGMENTS` it is the error jq gives for recursion too
/// deep, never a stack overflow or a failed allocation of stack.
pub(crate) fn deep_res<T>(f: impl FnOnce() -> Res<T>) -> Res<T> {
    on_stack(f).unwrap_or_else(|| Err(Exn::msg(TOO_DEEP)))
}

/// `f` with stack room: on a new segment when this one is nearly used up;
/// None when evaluation already holds `MAX_SEGMENTS` of them.
fn on_stack<T>(f: impl FnOnce() -> T) -> Option<T> {
    let grows = stacker::remaining_stack().is_none_or(|r| r < RED_ZONE);
    if !grows {
        return Some(f());
    }
    let n = SEGMENTS.with(|c| c.get());
    if n >= MAX_SEGMENTS {
        return None;
    }
    SEGMENTS.with(|c| c.set(n + 1));
    let r = stacker::grow(SEGMENT, f);
    SEGMENTS.with(|c| c.set(n));
    Some(r)
}

fn run_step(cx: &Rc<Cx>, ir: &R, env: &Env, pv: Pv) -> Step {
    // the output of a filter that has at most one, or its end
    macro_rules! single {
        ($src:expr, $pv:expr) => {{
            let r = run(cx, $src, env, $pv).next();
            match r {
                Some(Ok(x)) => x,
                Some(Err(e)) => return Step::Done(one(Err(e))),
                None => return Step::Done(none()),
            }
        }};
    }
    let outs =
        match &ir.ir {
            Ir::Id => one(Ok(pv)),
            Ir::RecAll => builtins::recurse_children(pv),
            Ir::Lit(v) => one(Ok(pv.derived(v.clone()))),
            Ir::Var(i) => match env.get(*i) {
                Ent::Val(v) => one(Ok(pv.derived(v.clone()))),
                _ => one(Err(Exn::msg("internal: not a variable"))),
            },
            Ir::Format(name) => one(builtins::format(name, &pv.v).map(|v| pv.derived(v))),
            Ir::Str(_, parts) => interpolate(cx, ir, parts.len(), env, pv, Vec::new()),
            Ir::Index(t, k, opt) => {
                let opt = *opt;
                let (cx2, t, env2) = (cx.clone(), t.clone(), env.clone());
                let plain = pv.plain();
                let mut own = Own::new(pv, k, env);
                each(cx, k, env, plain, move |k| {
                    let k = k.v;
                    each(&cx2, &t, &env2, own.get(), move |tv| {
                        one(if matches!(tv.p, Pth::Bad) {
                            tv.child(k.clone(), Value::Null)
                        } else {
                            match index(&tv.v, &k) {
                                Err(Exn::Err(_)) if opt => return none(),
                                r => r.and_then(|v| tv.child(k.clone(), v)),
                            }
                        })
                    })
                })
            }
            Ir::Slice(t, lo, hi, opt) => {
                let opt = *opt;
                // the start varies slowest, then the end
                let null = Node::new(Ir::Lit(Value::Null));
                measure(&null);
                let lo = lo.as_ref().unwrap_or(&null);
                let hi = hi.as_ref().unwrap_or(&null).clone();
                let (cx2, t, env2) = (cx.clone(), t.clone(), env.clone());
                let plain = pv.plain();
                let mut own = Own::new(pv, lo, env);
                each(cx, lo, env, plain, move |l| {
                    let (cx3, t, env3) = (cx2.clone(), t.clone(), env2.clone());
                    let pv = own.get();
                    let plain = pv.plain();
                    let mut own = Own::new(pv, &hi, &env2);
                    each(&cx2, &hi, &env2, plain, move |h| {
                        let (l, h) = (l.v.clone(), h.v);
                        each(&cx3, &t, &env3, own.get(), move |tv| {
                            if matches!(tv.p, Pth::No) {
                                return match slice_owned(tv.v, &l, &h) {
                                    Err(Exn::Err(_)) if opt => none(),
                                    r => one(r.map(Pv::val)),
                                };
                            }
                            let key = Value::map(vec![("start", l.clone()), ("end", h.clone())]);
                            match slice(&tv.v, &l, &h) {
                                Err(Exn::Err(_)) if opt => none(),
                                r => one(r.and_then(|v| tv.child(key, v))),
                            }
                        })
                    })
                })
            }
            Ir::Iter(t, opt) => {
                let opt = *opt;
                each(cx, t, env, pv, move |x| {
                    let items = matches!(x.v, Value::Array(_) | Value::Object(_) | Value::Nd(_));
                    if opt && !items {
                        return none();
                    }
                    builtins::iterate(x)
                })
            }
            Ir::Try(body, handler) => {
                let (cx2, env2, handler) = (cx.clone(), env.clone(), handler.clone());
                let mut inner = run(cx, body, env, pv);
                let mut done = false;
                let mut tail: Option<Outs> = None;
                Box::new(std::iter::from_fn(move || loop {
                    if let Some(t) = tail.as_mut() {
                        return t.next();
                    }
                    if done {
                        return None;
                    }
                    match inner.next() {
                        Some(Err(Exn::Err(e))) => {
                            done = true;
                            // `error(null)` caught with a handler gives null; break-out
                            // errors from `?` inside nested tries stay errors
                            if let Some(h) = &handler {
                                tail = Some(run(&cx2, h, &env2, Pv::val(e)));
                                continue;
                            }
                            return None;
                        }
                        other => return other,
                    }
                }))
            }
            Ir::Array(e) => {
                let p = pv.p.bad();
                let mut input = pv.v;
                let v = match (e, split(ir, &mut input)) {
                    (None, _) => Ok(vec![]),
                    (Some(e), None) => collect(cx, e, env, input),
                    (_, Some((parts, inputs))) => {
                        let mut out = Vec::with_capacity(parts.len());
                        let r = parts.iter().zip(inputs).try_for_each(|((e, _), v)| {
                            out.extend(collect(cx, e, env, v)?);
                            Ok(())
                        });
                        r.map(|()| out)
                    }
                };
                one(v.map(|v| Pv { v: list(v), p }))
            }
            Ir::Object(ents) => {
                let mut pv = pv;
                // keys that read the input would find members gone from it
                let split = if ents
                    .iter()
                    .all(|(k, v)| matches!(k.ir, Ir::Lit(Value::String(_))) && v.single(env))
                {
                    split(ir, &mut pv.v)
                } else {
                    None
                };
                if let Some((parts, inputs)) = split {
                    let mut m = jdai::value::Members::new();
                    for (((k, _), (v, _)), input) in ents.iter().zip(parts).zip(inputs) {
                        if let Ir::Lit(Value::String(k)) = &k.ir {
                            let x = single!(v, Pv::val(input));
                            obj_set(&mut m, k, x.v);
                        }
                    }
                    let v = Value::Object(Arc::new(m));
                    return Step::Done(one(Ok(Pv { v, p: pv.p.bad() })));
                }
                object(cx, ir, 0, env, pv, jdai::value::Members::new())
            }
            Ir::Neg(e) => {
                let p = pv.p.bad();
                each(cx, e, env, Pv::val(pv.v), move |x| {
                    one(neg(&x.v).map(|v| Pv { v, p: p.clone() }))
                })
            }
            Ir::Pipe(a, b) if a.single(env) => {
                let x = single!(a, pv);
                return Step::Tail(b.clone(), env.clone(), x);
            }
            Ir::Pipe(a, b) => {
                let (cx2, b, env2) = (cx.clone(), b.clone(), env.clone());
                bind(run(cx, a, env, pv), move |x| run(&cx2, &b, &env2, x))
            }
            Ir::Comma(a, b) => {
                let (cx2, b, env2, pv2) = (cx.clone(), b.clone(), env.clone(), pv.clone());
                let first = run(cx, a, env, pv);
                Box::new(first.chain(
                    std::iter::once(()).flat_map(move |_| run(&cx2, &b, &env2, pv2.clone())),
                ))
            }
            Ir::Bin(op, a, b) if matches!(a.ir, Ir::Id) => {
                // `. op r`: the last of r's outputs takes the input itself
                let op = *op;
                let p = pv.p.bad();
                let plain = pv.plain();
                for_each_owned(cx, b, env, plain, pv.v, move |l, r| {
                    let res = match op {
                        BinOp::Add => crate::val::add_owned(l, &r.v),
                        _ => binop(op, &l, &r.v),
                    };
                    one(res.map(|v| Pv { v, p: p.clone() }))
                })
            }
            Ir::Bin(op, a, b) => {
                let op = *op;
                let (cx2, a, env2) = (cx.clone(), a.clone(), env.clone());
                let p = pv.p.bad();
                let plain = pv.plain();
                let mut own = Own::new(pv.v, b, env);
                each(cx, b, env, plain, move |r| {
                    let p = p.clone();
                    each(&cx2, &a, &env2, Pv::val(own.get()), move |l| {
                        let res = match op {
                            BinOp::Add => crate::val::add_owned(l.v, &r.v),
                            _ => binop(op, &l.v, &r.v),
                        };
                        one(res.map(|v| Pv { v, p: p.clone() }))
                    })
                })
            }
            Ir::And(a, b) | Ir::Or(a, b) => {
                let is_and = matches!(ir.ir, Ir::And(..));
                let (cx2, b, env2) = (cx.clone(), b.clone(), env.clone());
                let p = pv.p.bad();
                let plain = pv.plain();
                let mut own = Own::new(pv.v, a, env);
                each(cx, a, env, plain, move |l| {
                    let lt = truthy(&l.v);
                    let p2 = p.clone();
                    if is_and != lt {
                        // false and _ / true or _
                        return one(Ok(Pv {
                            v: Value::Bool(lt),
                            p: p2,
                        }));
                    }
                    each(&cx2, &b, &env2, Pv::val(own.get()), move |r| {
                        one(Ok(Pv {
                            v: Value::Bool(truthy(&r.v)),
                            p: p2.clone(),
                        }))
                    })
                })
            }
            Ir::Alt(a, b) if a.single(env) => {
                let r = run(cx, a, env, pv.clone()).next();
                match r {
                    Some(Ok(x)) if truthy(&x.v) => one(Ok(x)),
                    Some(Err(e)) => one(Err(e)),
                    _ => return Step::Tail(b.clone(), env.clone(), pv),
                }
            }
            Ir::Alt(a, b) => {
                let (cx2, b, env2, pv2) = (cx.clone(), b.clone(), env.clone(), pv.clone());
                let mut first = run(cx, a, env, pv);
                let mut any = false;
                let mut rest: Option<Outs> = None;
                Box::new(std::iter::from_fn(move || loop {
                    if let Some(r) = rest.as_mut() {
                        return r.next();
                    }
                    match first.next() {
                        Some(Ok(x)) if truthy(&x.v) => {
                            any = true;
                            return Some(Ok(x));
                        }
                        Some(Ok(_)) => continue,
                        Some(Err(e)) => return Some(Err(e)),
                        None => {
                            if any {
                                return None;
                            }
                            rest = Some(run(&cx2, &b, &env2, pv2.clone()));
                        }
                    }
                }))
            }
            Ir::If(c, t, e) if c.single(env) => {
                let cv = single!(c, pv.plain());
                let branch = if truthy(&cv.v) { Some(t) } else { e.as_ref() };
                match branch {
                    Some(b) => return Step::Tail(b.clone(), env.clone(), pv),
                    None => one(Ok(pv)),
                }
            }
            Ir::If(c, t, e) => {
                let (cx2, t, e, env2, pv2) =
                    (cx.clone(), t.clone(), e.clone(), env.clone(), pv.clone());
                bind(run(cx, c, env, pv.plain()), move |cv| {
                    if truthy(&cv.v) {
                        run(&cx2, &t, &env2, pv2.clone())
                    } else {
                        match &e {
                            Some(e) => run(&cx2, e, &env2, pv2.clone()),
                            None => one(Ok(pv2.clone())),
                        }
                    }
                })
            }
            Ir::Reduce(src, pat, nslots, init, upd) => {
                let (cx2, src, pat, nslots, upd, env2) = (
                    cx.clone(),
                    src.clone(),
                    pat.clone(),
                    *nslots,
                    upd.clone(),
                    env.clone(),
                );
                let mut own = Own::new(pv.v.clone(), init, env);
                each(cx, init, env, pv, move |acc0| {
                    // an update without output leaves null
                    let mut acc = None;
                    let mut cur = Some(acc0);
                    for s in run(&cx2, &src, &env2, Pv::val(own.get())) {
                        let s = match s {
                            Ok(s) => s.v,
                            Err(e) => return one(Err(e)),
                        };
                        for b in destructure(&cx2, &pat, nslots, &env2, s) {
                            let env3 = match b {
                                Ok(b) => push_binds(&env2, b),
                                Err(e) => return one(Err(e)),
                            };
                            let input = cur.take().unwrap_or_else(|| Pv::val(Value::Null));
                            for r in run(&cx2, &upd, &env3, input) {
                                match r {
                                    Ok(x) => acc = Some(x),
                                    Err(e) => return one(Err(e)),
                                }
                            }
                            cur = acc.take();
                        }
                    }
                    one(Ok(cur.unwrap_or_else(|| Pv::val(Value::Null))))
                })
            }
            Ir::Foreach(src, pat, nslots, init, upd, ext) => {
                let (cx2, src, pat, nslots, upd, ext, env2) = (
                    cx.clone(),
                    src.clone(),
                    pat.clone(),
                    *nslots,
                    upd.clone(),
                    ext.clone(),
                    env.clone(),
                );
                let mut own = Own::new(pv.v.clone(), init, env);
                each(cx, init, env, pv, move |st0| {
                    Box::new(Grow(Box::new(Foreach {
                        src: run(&cx2, &src, &env2, Pv::val(own.get())),
                        cx: cx2.clone(),
                        pat: pat.clone(),
                        nslots,
                        upd: upd.clone(),
                        ext: ext.clone(),
                        env: env2.clone(),
                        state: Some(st0),
                        binds: None,
                        inner: env2.clone(),
                        updating: None,
                        extracting: None,
                        failed: false,
                    })))
                })
            }
            Ir::As(src, pats, nslots, body)
                if src.single(env) && pats.len() == 1 && !matches!(pats[0], Pat::Obj(_)) =>
            {
                let s = single!(src, pv.plain());
                if let Pat::Var(0) = pats[0] {
                    return Step::Tail(body.clone(), env.push(Ent::Val(s.v)), pv);
                }
                run_alternatives(cx, pats, *nslots, body, env, pv, s.v, 0)
            }
            Ir::As(src, pats, nslots, body) => {
                let (cx2, pats, nslots, body, env2) =
                    (cx.clone(), pats.clone(), *nslots, body.clone(), env.clone());
                let plain = pv.plain();
                let mut own = Own::new(pv, src, env);
                each(cx, src, env, plain, move |s| {
                    run_alternatives(&cx2, &pats, nslots, &body, &env2, own.get(), s.v, 0)
                })
            }
            Ir::Call(def, skip, args) => {
                let Some(body) = def.body.borrow().clone() else {
                    return Step::Done(one(Err(Exn::msg(format!(
                        "{}/{} is not defined",
                        def.name, def.arity
                    )))));
                };
                // filter parameters first, then the `$` ones bound in order
                let mut callee = env.drop_n(*skip);
                let called = def.called.borrow();
                for (a, called) in args.iter().zip(called.iter()) {
                    callee = callee.push(match &a.ir {
                        _ if !called => Ent::Val(Value::Null),
                        // a parameter passed on as it is
                        Ir::Param(i) => env.get(*i).clone(),
                        _ => Ent::Clo(Rc::new(Closure {
                            body: a.clone(),
                            env: env.clone(),
                        })),
                    });
                }
                return bind_values(cx, &def.value_params, args, env, pv, callee, body);
            }
            Ir::Param(i) => match env.get(*i) {
                Ent::Clo(c) => return Step::Call(c.body.clone(), c.env.clone(), pv),
                _ => one(Err(Exn::msg("internal: not a closure"))),
            },
            Ir::Native(n, args) => builtins::call(cx, n, args, env, pv),
            Ir::Label(body) => {
                let id = cx.labels.get() + 1;
                cx.labels.set(id);
                let env2 = env.push(Ent::Label(id));
                let mut inner = run(cx, body, &env2, pv);
                let mut done = false;
                Box::new(std::iter::from_fn(move || {
                    if done {
                        return None;
                    }
                    match inner.next() {
                        Some(Err(Exn::Break(b))) if b == id => {
                            done = true;
                            None
                        }
                        other => other,
                    }
                }))
            }
            Ir::Break(i) => match env.get(*i) {
                Ent::Label(id) => one(Err(Exn::Break(*id))),
                _ => one(Err(Exn::msg("$*label-break is not defined"))),
            },
            Ir::Assign(op, lhs, rhs) => assign(cx, *op, lhs, rhs, env, pv),
        };
    Step::Done(outs)
}

/// A string's outputs, given the text of its parts from `n` on (last first).
/// The last interpolation varies slowest, as in jq.
fn interpolate(
    cx: &Rc<Cx>,
    ir: &R,
    mut n: usize,
    env: &Env,
    pv: Pv,
    mut after: Vec<String>,
) -> Outs {
    let Ir::Str(fmt, parts) = &ir.ir else {
        unreachable!()
    };
    let text = |fmt: &Option<String>, v: &Value| -> Res<String> {
        Ok(match fmt {
            Some(f) => str_of(&builtins::format(f, v)?)
                .unwrap_or_default()
                .into_owned(),
            None => builtins::try_tostring(v)?,
        })
    };
    while n > 0 {
        n -= 1;
        match &parts[n] {
            IrStr::Lit(s) => after.push(s.clone()),
            IrStr::Interp(e) if e.single(env) => {
                let r = run(cx, e, env, pv.plain()).next();
                match r.map(|r| r.and_then(|x| text(fmt, &x.v))) {
                    None => return none(),
                    Some(Ok(t)) => after.push(t),
                    Some(Err(e)) => return one(Err(e)),
                }
            }
            IrStr::Interp(e) => {
                let (cx2, ir2, env2) = (cx.clone(), ir.clone(), env.clone());
                let fmt = fmt.clone();
                return bind(run(cx, e, env, pv.plain()), move |x| {
                    let mut after = after.clone();
                    match text(&fmt, &x.v) {
                        Ok(t) => after.push(t),
                        Err(e) => return one(Err(e)),
                    }
                    interpolate(&cx2, &ir2, n, &env2, pv.clone(), after)
                });
            }
        }
    }
    let mut s = String::with_capacity(after.iter().map(String::len).sum());
    after.iter().rev().for_each(|t| s.push_str(t));
    one(Ok(pv.derived(Value::string(s))))
}

/// An object's outputs, given its members before entry `i`. The first entry
/// varies slowest, in an entry the key.
fn object(
    cx: &Rc<Cx>,
    ir: &R,
    mut i: usize,
    env: &Env,
    pv: Pv,
    mut m: jdai::value::Members,
) -> Outs {
    fn put(m: &mut jdai::value::Members, k: &Value, v: Value) -> Res<()> {
        let Value::String(kb) = k else {
            return Err(Exn::msg(format!("Cannot use {} as object key", desc(k))));
        };
        obj_set(m, kb, v);
        Ok(())
    }
    let Ir::Object(ents) = &ir.ir else {
        unreachable!()
    };
    while let Some((k, v)) = ents.get(i) {
        i += 1;
        if !(k.single(env) && v.single(env)) {
            let (cx2, ir2, v, env2) = (cx.clone(), ir.clone(), v.clone(), env.clone());
            return each(cx, k, env, pv.plain(), move |k| {
                let (cx3, ir3, env3, m, pv2) = (
                    cx2.clone(),
                    ir2.clone(),
                    env2.clone(),
                    m.clone(),
                    pv.clone(),
                );
                each(&cx2, &v, &env2, pv.plain(), move |v| {
                    let mut m = m.clone();
                    match put(&mut m, &k.v, v.v) {
                        Ok(()) => object(&cx3, &ir3, i, &env3, pv2.clone(), m),
                        Err(e) => one(Err(e)),
                    }
                })
            });
        }
        let mut vals = [Value::Null, Value::Null];
        for (slot, e) in vals.iter_mut().zip([k, v]) {
            let r = run(cx, e, env, pv.plain()).next();
            match r {
                None => return none(),
                Some(Ok(x)) => *slot = x.v,
                Some(Err(e)) => return one(Err(e)),
            }
        }
        let [k, v] = vals;
        if let Err(e) = put(&mut m, &k, v) {
            return one(Err(e));
        }
    }
    one(Ok(pv.derived(Value::Object(Arc::new(m)))))
}

/// A running `foreach`. The state is handed to the update, not copied for it;
/// an update without output leaves null, as in jq.
struct Foreach {
    cx: Rc<Cx>,
    src: Outs,
    pat: Pat,
    nslots: usize,
    upd: R,
    ext: Option<R>,
    env: Env,
    state: Option<Pv>,
    /// The bindings of the current item.
    binds: Option<Binds>,
    /// The environment of the current binding.
    inner: Env,
    /// Its updates, and the current one's extracts.
    updating: Option<Outs>,
    extracting: Option<Outs>,
    failed: bool,
}

impl Iterator for Foreach {
    type Item = Res<Pv>;
    fn next(&mut self) -> Option<Res<Pv>> {
        if self.failed {
            return None;
        }
        let r = self.step();
        self.failed = matches!(r, Some(Err(_)));
        r
    }
}

impl Foreach {
    fn step(&mut self) -> Option<Res<Pv>> {
        loop {
            if let Some(x) = self.extracting.as_mut().and_then(|e| e.next()) {
                return Some(x);
            }
            self.extracting = None;
            if let Some(u) = self.updating.as_mut() {
                let r = u.next();
                if r.is_none() || self.upd.single(&self.inner) {
                    self.updating = None;
                }
                match r {
                    Some(Ok(x)) => {
                        self.state = Some(x.clone());
                        match &self.ext {
                            Some(e) => {
                                self.extracting = Some(run(&self.cx, e, &self.inner, x));
                            }
                            None => return Some(Ok(x)),
                        }
                    }
                    Some(Err(e)) => return Some(Err(e)),
                    None => {}
                }
                continue;
            }
            match self.binds.as_mut().and_then(|b| b.next()) {
                Some(Ok(b)) => {
                    self.inner = push_binds(&self.env, b);
                    let cur = self.state.take().unwrap_or_else(|| Pv::val(Value::Null));
                    self.updating = Some(run(&self.cx, &self.upd, &self.inner, cur));
                }
                Some(Err(e)) => return Some(Err(e)),
                None => match self.src.next()? {
                    Ok(s) => {
                        self.binds = Some(destructure(
                            &self.cx,
                            &self.pat,
                            self.nslots,
                            &self.env,
                            s.v,
                        ));
                    }
                    Err(e) => return Some(Err(e)),
                },
            }
        }
    }
}

/// Bind a definition's `$` parameters (cartesian, first parameter outer).
fn bind_values(
    cx: &Rc<Cx>,
    mut vps: &[usize],
    args: &[R],
    env: &Env,
    pv: Pv,
    mut callee: Env,
    body: R,
) -> Step {
    while let Some((&i, rest)) = vps.split_first() {
        vps = rest;
        if args[i].single(env) {
            let r = run(cx, &args[i], env, pv.plain()).next();
            match r {
                Some(Ok(a)) => callee = callee.push(Ent::Val(a.v)),
                Some(Err(e)) => return Step::Done(one(Err(e))),
                None => return Step::Done(none()),
            }
            continue;
        }
        let (cx2, rest, args2, env2) = (cx.clone(), rest.to_vec(), args.to_vec(), env.clone());
        return Step::Done(bind(run(cx, &args[i], env, pv.plain()), move |a| {
            let callee = callee.push(Ent::Val(a.v));
            match bind_values(&cx2, &rest, &args2, &env2, pv.clone(), callee, body.clone()) {
                Step::Done(o) => o,
                Step::Tail(b, e, v) | Step::Call(b, e, v) => Box::new(Grow(run(&cx2, &b, &e, v))),
            }
        }));
    }
    Step::Call(body, callee, pv)
}

#[allow(clippy::too_many_arguments)]
fn run_alternatives(
    cx: &Rc<Cx>,
    pats: &[Pat],
    nslots: usize,
    body: &R,
    env: &Env,
    pv: Pv,
    s: Value,
    k: usize,
) -> Outs {
    let last = k + 1 == pats.len();
    if last && keys_single(&pats[k], env) {
        // one binding, which gets the input itself
        let b = destructure(cx, &pats[k], nslots, env, s).next();
        return match b.expect("a binding") {
            Ok(b) => run(cx, body, &push_binds(env, b), pv),
            Err(e) => one(Err(e)),
        };
    }
    let (cx2, body2, env2, pv2) = (cx.clone(), body.clone(), env.clone(), pv.clone());
    let mut main: Outs = Box::new(Grow(Box::new(
        destructure(cx, &pats[k], nslots, env, s.clone()).flat_map(move |b| match b {
            Ok(b) => run(&cx2, &body2, &push_binds(&env2, b), pv2.clone()),
            Err(e) => one(Err(e)),
        }),
    )));
    if last {
        return main;
    }
    // an error in this alternative moves on to the next one
    let (cx3, pats3, body3, env3) = (cx.clone(), pats.to_vec(), body.clone(), env.clone());
    let mut alt: Option<Outs> = None;
    Box::new(std::iter::from_fn(move || {
        if let Some(a) = alt.as_mut() {
            return a.next();
        }
        match main.next() {
            Some(Err(Exn::Err(_))) => {
                let mut a = run_alternatives(
                    &cx3,
                    &pats3,
                    nslots,
                    &body3,
                    &env3,
                    pv.clone(),
                    s.clone(),
                    k + 1,
                );
                let r = a.next();
                alt = Some(a);
                r
            }
            other => other,
        }
    }))
}

fn push_binds(env: &Env, vals: Vec<Value>) -> Env {
    vals.into_iter()
        .fold(env.clone(), |e, v| e.push(Ent::Val(v)))
}

/// The bindings a pattern makes for a value, each the values of its slots.
type Binds = Box<dyn Iterator<Item = Res<Vec<Value>>>>;

/// Whether each key expression of a pattern has exactly one output, so the
/// pattern makes one binding.
fn keys_single(p: &Pat, env: &Env) -> bool {
    match p {
        Pat::Var(_) => true,
        Pat::Arr(ps) => ps.iter().all(|p| keys_single(p, env)),
        Pat::Obj(es) => es
            .iter()
            .all(|(k, _, _, p)| k.exact(env) && p.as_ref().is_none_or(|p| keys_single(p, env))),
    }
}

/// A part of a value still to be bound.
#[derive(Clone)]
enum Todo {
    /// A pattern to match.
    Pat(Pat, Value),
    /// The entries of an object pattern from this one on.
    Entries(Vec<(R, usize, Option<usize>, Option<Pat>)>, usize, Value),
}

/// All bindings a pattern makes for a value (an object key expression with
/// several outputs gives several, made as they are asked for).
fn destructure(cx: &Rc<Cx>, pat: &Pat, nslots: usize, env: &Env, v: Value) -> Binds {
    let mut b = vec![Value::Null; nslots];
    if keys_single(pat, env) {
        let r = destr(cx, pat, env, &v, &mut b).map(|()| b);
        return Box::new(std::iter::once(r));
    }
    destr_many(cx, vec![Todo::Pat(pat.clone(), v)], env, b)
}

/// The member an object pattern's key names.
fn member(v: &Value, k: &Value) -> Res {
    if !matches!(k, Value::String(_)) {
        return Err(Exn::msg(format!(
            "Cannot index {} with {}",
            type_name(v),
            type_name(k)
        )));
    }
    index(v, k)
}

/// An array pattern's value must be an array (or null).
fn need_array(v: &Value) -> Res<()> {
    if matches!(v, Value::Array(_) | Value::Nd(_) | Value::Null) {
        return Ok(());
    }
    Err(Exn::msg(format!(
        "Cannot index {} with number",
        type_name(v)
    )))
}

fn destr_many(cx: &Rc<Cx>, mut todo: Vec<Todo>, env: &Env, mut b: Vec<Value>) -> Binds {
    macro_rules! tri {
        ($r:expr) => {
            match $r {
                Ok(x) => x,
                Err(e) => return Box::new(std::iter::once(Err(e))),
            }
        };
    }
    while let Some(t) = todo.pop() {
        match t {
            Todo::Pat(Pat::Var(i), v) => b[i] = v,
            Todo::Pat(Pat::Arr(ps), v) => {
                tri!(need_array(&v));
                for (i, p) in ps.into_iter().enumerate().rev() {
                    let x = tri!(index(&v, &num(i as f64)));
                    todo.push(Todo::Pat(p, x));
                }
            }
            Todo::Pat(Pat::Obj(es), v) => todo.push(Todo::Entries(es, 0, v)),
            Todo::Entries(es, i, v) => {
                let Some((k, nvis, slot, sub)) = es.get(i).cloned() else {
                    continue;
                };
                todo.push(Todo::Entries(es, i + 1, v.clone()));
                let keys = run(
                    cx,
                    &k,
                    &push_binds(env, b[..nvis].to_vec()),
                    Pv::val(v.clone()),
                );
                let (cx2, env2) = (cx.clone(), env.clone());
                return Box::new(keys.flat_map(move |k| {
                    let x = match k.and_then(|k| member(&v, &k.v)) {
                        Ok(x) => x,
                        Err(e) => return Box::new(std::iter::once(Err(e))) as Binds,
                    };
                    let (mut b, mut todo) = (b.clone(), todo.clone());
                    if let Some(s) = slot {
                        b[s] = x.clone();
                    }
                    if let Some(p) = &sub {
                        todo.push(Todo::Pat(p.clone(), x));
                    }
                    destr_many(&cx2, todo, &env2, b)
                }));
            }
        }
    }
    Box::new(std::iter::once(Ok(b)))
}

/// The one binding of a pattern whose keys are single.
fn destr(cx: &Rc<Cx>, pat: &Pat, env: &Env, v: &Value, b: &mut [Value]) -> Res<()> {
    crate::deep(|| match pat {
        Pat::Var(i) => {
            b[*i] = v.clone();
            Ok(())
        }
        Pat::Arr(ps) => {
            need_array(v)?;
            for (i, p) in ps.iter().enumerate() {
                destr(cx, p, env, &index(v, &num(i as f64))?, b)?;
            }
            Ok(())
        }
        Pat::Obj(ents) => {
            for (k, nvis, slot, sub) in ents {
                let env_b = push_binds(env, b[..*nvis].to_vec());
                let k = run(cx, k, &env_b, Pv::val(v.clone())).next();
                let x = member(v, &k.expect("a key")?.v)?;
                if let Some(s) = slot {
                    b[*s] = x.clone();
                }
                if let Some(p) = sub {
                    destr(cx, p, env, &x, b)?;
                }
            }
            Ok(())
        }
    })
}

/// A binary operator's value.
pub fn binop(op: BinOp, l: &Value, r: &Value) -> Res {
    use std::cmp::Ordering::*;
    Ok(match op {
        BinOp::Add => return add(l, r),
        BinOp::Sub => return sub(l, r),
        BinOp::Mul => return mul(l, r),
        BinOp::Div => return div(l, r),
        BinOp::Mod => return rem(l, r),
        BinOp::Eq => Value::Bool(equal(l, r)),
        BinOp::Ne => Value::Bool(!equal(l, r)),
        BinOp::Lt => Value::Bool(cmp(l, r) == Less),
        BinOp::Le => Value::Bool(cmp(l, r) != Greater),
        BinOp::Gt => Value::Bool(cmp(l, r) == Greater),
        BinOp::Ge => Value::Bool(cmp(l, r) != Less),
    })
}

/// The paths a filter yields on a value.
pub fn paths_of(
    cx: &Rc<Cx>,
    f: &R,
    env: &Env,
    v: &Value,
) -> Box<dyn Iterator<Item = Res<Vec<Value>>>> {
    let start = Pv {
        v: v.clone(),
        p: Pth::At(PList::default()),
    };
    Box::new(run(cx, f, env, start).map(|r| {
        r.and_then(|pv| match pv.p {
            Pth::At(l) => Ok(l.to_vec()),
            _ => Err(invalid_path(&pv.v)),
        })
    }))
}

/// `f(v, r)` for each output `r` of `src`, `v` handed over unshared when it can
/// be: always if `src` has a single output, else for the last one. To know which
/// that is takes looking one output ahead, which is done only for a value too
/// large to copy each time.
fn for_each_owned(
    cx: &Rc<Cx>,
    src: &R,
    env: &Env,
    pv: Pv,
    v: Value,
    mut f: impl FnMut(Value, Pv) -> Outs + 'static,
) -> Outs {
    const SMALL: usize = 64;
    let large = match &v {
        Value::Array(r) => r.items.len() > SMALL,
        Value::Object(m) => {
            m.len() > SMALL
                || m.iter()
                    .any(|(_, v)| matches!(v, Value::Array(_) | Value::Object(_)))
        }
        _ => false,
    };
    if large && !src.single(env) {
        return last_owned(run(cx, src, env, pv), v, f);
    }
    let mut own = Own::new(v, src, env);
    each(cx, src, env, pv, move |r| f(own.get(), r))
}

/// `f(input, r)` for each output `r` of `src`, where the input is a clone of
/// `v` for every output but the last, which gets `v` itself: looking one
/// output ahead lets the last update change an unshared value in place.
fn last_owned(src: Outs, v: Value, f: impl FnMut(Value, Pv) -> Outs + 'static) -> Outs {
    struct It<F> {
        src: Option<Outs>,
        ahead: Option<Res<Pv>>,
        v: Option<Value>,
        f: F,
        cur: Option<Outs>,
    }
    impl<F: FnMut(Value, Pv) -> Outs> Iterator for It<F> {
        type Item = Res<Pv>;
        fn next(&mut self) -> Option<Res<Pv>> {
            loop {
                if let Some(c) = self.cur.as_mut() {
                    if let Some(x) = c.next() {
                        return Some(x);
                    }
                    self.cur = None;
                }
                let item = match self.ahead.take() {
                    Some(i) => i,
                    None => self.src.as_mut()?.next()?,
                };
                let next = self.src.as_mut().and_then(|s| s.next());
                if next.is_none() {
                    self.src = None; // drops r's hold on the input
                }
                self.ahead = next;
                let r = match item {
                    Ok(r) => r,
                    Err(e) => return Some(Err(e)),
                };
                let v = if self.ahead.is_none() {
                    self.v.take()
                } else {
                    self.v.clone()
                };
                self.cur = Some((self.f)(v.unwrap_or(Value::Null), r));
            }
        }
    }
    Box::new(Grow(Box::new(It {
        src: Some(src),
        ahead: None,
        v: Some(v),
        f,
        cur: None,
    })))
}

fn assign(cx: &Rc<Cx>, op: AssignOp, lhs: &R, rhs: &R, env: &Env, pv: Pv) -> Outs {
    let p = pv.p.bad();
    match op {
        AssignOp::Update => {
            // jq's _modify: paths whose update is empty are deleted at the end
            let root = pv.v;
            let paths = match paths_of(cx, lhs, env, &root).collect::<Res<Vec<_>>>() {
                Ok(x) => x,
                Err(e) => return one(Err(e)),
            };
            let mut acc = root;
            let mut dels: Vec<Value> = Vec::new();
            for path in paths {
                if rhs.exact(env) && builtins::exists(&acc, &path) {
                    // the old value is handed over, so it can change in place
                    let r = builtins::modify(acc, &path, |old| {
                        let r = run(cx, rhs, env, Pv::val(old)).next();
                        r.expect("an output").map(|x| x.v)
                    });
                    match r {
                        Ok(x) => acc = x,
                        Err(e) => return one(Err(e)),
                    }
                    continue;
                }
                let old = match builtins::getpath(&acc, &path) {
                    Ok(x) => x,
                    Err(e) => return one(Err(e)),
                };
                let first = run(cx, rhs, env, Pv::val(old)).next();
                match first {
                    Some(Ok(nv)) => match builtins::setpath_owned(acc, &path, nv.v) {
                        Ok(x) => acc = x,
                        Err(e) => return one(Err(e)),
                    },
                    Some(Err(e)) => return one(Err(e)),
                    None => dels.push(list(path)),
                }
            }
            if !dels.is_empty() {
                match builtins::delpaths(acc, &dels) {
                    Ok(x) => acc = x,
                    Err(e) => return one(Err(e)),
                }
            }
            one(Ok(Pv { v: acc, p }))
        }
        _ => {
            let (cx2, lhs, env2) = (cx.clone(), lhs.clone(), env.clone());
            let plain = pv.plain();
            for_each_owned(cx, rhs, env, plain, pv.v, move |root, rv| {
                let paths = match paths_of(&cx2, &lhs, &env2, &root).collect::<Res<Vec<_>>>() {
                    Ok(x) => x,
                    Err(e) => return one(Err(e)),
                };
                let mut acc = root;
                for path in paths {
                    if let (AssignOp::Arith(o), true) = (op, builtins::exists(&acc, &path)) {
                        let r = builtins::modify(acc, &path, |old| match o {
                            BinOp::Add => crate::val::add_owned(old, &rv.v),
                            _ => binop(o, &old, &rv.v),
                        });
                        match r {
                            Ok(x) => acc = x,
                            Err(e) => return one(Err(e)),
                        }
                        continue;
                    }
                    let nv = match op {
                        AssignOp::Set => Ok(rv.v.clone()),
                        AssignOp::Arith(o) => {
                            builtins::getpath(&acc, &path).and_then(|old| binop(o, &old, &rv.v))
                        }
                        AssignOp::Alt => builtins::getpath(&acc, &path).map(|old| {
                            if truthy(&old) {
                                old
                            } else {
                                rv.v.clone()
                            }
                        }),
                        AssignOp::Update => unreachable!(),
                    };
                    match nv.and_then(|nv| builtins::setpath_owned(acc, &path, nv)) {
                        Ok(x) => acc = x,
                        Err(e) => return one(Err(e)),
                    }
                }
                one(Ok(Pv {
                    v: acc,
                    p: p.clone(),
                }))
            })
        }
    }
}

// ---- compilation ----------------------------------------------------------

enum Sc {
    Var(String),
    /// The name and whether it is called.
    Param(String, Cell<bool>),
    Def(String, usize, Rc<FnDef>),
    Label(String),
}

impl Sc {
    fn slots(&self) -> usize {
        match self {
            Sc::Def(..) => 0,
            _ => 1,
        }
    }
}

/// A compile error.
#[derive(Debug, Clone)]
pub struct CompileError(pub String);

impl std::fmt::Display for CompileError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

/// Name resolution: the scope stack, innermost last.
pub struct Compiler {
    scope: Vec<Sc>,
    /// Module search paths (for `import`).
    pub lib_paths: Vec<std::path::PathBuf>,
    /// Data modules loaded by `import "x" as $name`.
    pub data_loader: Option<DataLoader>,
    /// Scope length below which entries are visible to every module (the
    /// standard library and the globals).
    base_len: usize,
    /// Directory of the module being compiled (for `search` paths).
    cur_dir: Option<std::path::PathBuf>,
    /// Every definition compiled, so the reference cycles of recursive ones can
    /// be broken when they are no longer used (they pass to the [`Program`]).
    made: Vec<Rc<FnDef>>,
}

/// Empty the bodies of these definitions: a recursive body refers to its own
/// definition, so without this the definitions never free.
fn break_cycles(defs: &[Rc<FnDef>]) {
    for d in defs {
        d.body.borrow_mut().take();
    }
}

impl Drop for Compiler {
    fn drop(&mut self) {
        break_cycles(&self.made);
    }
}

/// Loads a data module (`import "f" as $name`) from a file path: the array
/// of every value in the file.
pub type DataLoader = Box<dyn Fn(&str) -> Result<Value, String>>;

type C<X> = Result<X, CompileError>;

impl Default for Compiler {
    fn default() -> Self {
        Self::new()
    }
}

impl Compiler {
    /// A compiler with the standard library in scope.
    pub fn new() -> Compiler {
        let mut c = Compiler {
            scope: Vec::new(),
            lib_paths: Vec::new(),
            data_loader: None,
            base_len: 0,
            cur_dir: None,
            made: Vec::new(),
        };
        let std = crate::parse::parse(builtins::STD_JQ).expect("std.jq parses");
        c.define_all(&std.defs).expect("std.jq compiles");
        c
    }

    /// Compile definitions that may call each other in any order (the
    /// standard library): all names come into scope first.
    pub fn define_all(&mut self, defs: &[Def]) -> C<()> {
        let mut made = Vec::new();
        for d in defs {
            let def = self.declare(d);
            self.scope
                .push(Sc::Def(d.name.clone(), d.params.len(), def.clone()));
            self.made.push(def.clone());
            made.push(def);
        }
        for (d, def) in defs.iter().zip(made) {
            self.def_body(d, &def)?;
        }
        settle(&self.made);
        Ok(())
    }

    /// A definition still without its body.
    fn declare(&self, d: &Def) -> Rc<FnDef> {
        Rc::new(FnDef {
            name: d.name.clone(),
            body: RefCell::new(None),
            value_params: value_params(d),
            arity: d.params.len(),
            called: RefCell::new(vec![true; d.params.len()]),
            inner: self.scope.iter().any(|s| matches!(s, Sc::Param(..))),
            card: Cell::new(Card::ONE),
        })
    }

    fn def_body(&mut self, d: &Def, def: &FnDef) -> C<()> {
        let mark = self.scope.len();
        for p in &d.params {
            self.scope.push(Sc::Param(
                p.trim_start_matches('$').to_string(),
                Cell::new(false),
            ));
        }
        for p in &d.params {
            if let Some(v) = p.strip_prefix('$') {
                self.scope.push(Sc::Var(v.to_string()));
            }
        }
        let body = self.expr(&d.body);
        *def.called.borrow_mut() = self.scope[mark..mark + d.params.len()]
            .iter()
            .map(|s| matches!(s, Sc::Param(_, c) if c.get()))
            .collect();
        self.scope.truncate(mark);
        *def.body.borrow_mut() = Some(Node::new(body?));
        Ok(())
    }

    /// Bring global variables (`$ENV`, `$ARGS`, `--arg` names) into scope;
    /// their values go into the run's starting environment in this order.
    pub fn globals(&mut self, names: &[String]) {
        for n in names {
            self.scope.push(Sc::Var(n.clone()));
        }
    }

    fn lookup_var(&self, name: &str) -> Option<usize> {
        let mut idx = 0;
        for s in self.scope.iter().rev() {
            match s {
                Sc::Var(n) if n == name => return Some(idx),
                _ => {}
            }
            idx += s.slots();
        }
        None
    }

    fn lookup_label(&self, name: &str) -> Option<usize> {
        let mut idx = 0;
        for s in self.scope.iter().rev() {
            if let Sc::Label(n) = s {
                if n == name {
                    return Some(idx);
                }
            }
            idx += s.slots();
        }
        None
    }

    fn lookup_fn(&self, name: &str, arity: usize) -> Option<Ir> {
        let mut idx = 0;
        for s in self.scope.iter().rev() {
            match s {
                Sc::Param(n, called) if n == name && arity == 0 => {
                    called.set(true);
                    return Some(Ir::Param(idx));
                }
                Sc::Def(n, a, d) if n == name && *a == arity => {
                    return Some(Ir::Call(d.clone(), idx, Vec::new()))
                }
                _ => {}
            }
            idx += s.slots();
        }
        None
    }

    /// Compile a definition into scope (it stays in scope afterwards).
    pub fn define(&mut self, d: &Def) -> C<()> {
        let def = self.declare(d);
        self.scope
            .push(Sc::Def(d.name.clone(), d.params.len(), def.clone()));
        self.made.push(def.clone());
        self.def_body(d, &def)
    }

    /// Compile a parsed program (its imports, definitions and body).
    pub fn program(&mut self, m: &Module) -> C<R> {
        self.base_len = self.scope.len();
        let first_def = self.made.len();
        check_meta(m.meta.as_ref())?;
        let mark = self.scope.len();
        for imp in &m.imports {
            self.import(imp)?;
        }
        for d in &m.defs {
            self.define(d)?;
        }
        let r = match &m.body {
            Some(b) => self.expr(b)?,
            None => Ir::Id,
        };
        self.scope.truncate(mark);
        settle(&self.made[first_def..]);
        let r = Node::new(r);
        measure(&r);
        Ok(r)
    }

    /// The directories an import searches: its `search` metadata (relative
    /// to the importing module), else the library paths.
    fn search_dirs(&self, imp: &Import) -> Vec<std::path::PathBuf> {
        let meta = imp.meta.as_ref().and_then(const_value);
        let mut dirs = Vec::new();
        if let Some(Value::Object(m)) = &meta {
            let base = self
                .cur_dir
                .clone()
                .unwrap_or_else(|| std::path::PathBuf::from("."));
            let push = |v: &Value, dirs: &mut Vec<std::path::PathBuf>| {
                if let Some(t) = str_of(v) {
                    let p = std::path::PathBuf::from(t.as_ref());
                    dirs.push(if p.is_absolute() { p } else { base.join(p) });
                }
            };
            match obj_get(m, b"search") {
                Some(v @ Value::String(_)) => push(v, &mut dirs),
                Some(Value::Array(a)) => a.items.iter().for_each(|v| push(v, &mut dirs)),
                _ => {}
            }
        }
        dirs.extend(self.lib_paths.iter().cloned());
        dirs
    }

    fn import(&mut self, imp: &Import) -> C<()> {
        check_meta(imp.meta.as_ref())?;
        let dirs = self.search_dirs(imp);
        if let Some(a) = imp.alias.as_ref().and_then(|a| a.strip_prefix('$')) {
            let loader = self
                .data_loader
                .as_ref()
                .ok_or_else(|| CompileError("data modules are not supported here".into()))?;
            // `name` finds name.json, as in jq; a path naming a file as it is
            // (`data.bjd`, `data.msgpack`) is read in its own format
            let v = find_module(&dirs, &imp.path, "json")
                .or_else(|| {
                    dirs.iter()
                        .map(|d| d.join(&imp.path))
                        .find(|p| p.is_file())
                        .map(|p| p.to_string_lossy().into_owned())
                })
                .ok_or_else(|| CompileError(format!("module not found: {}", imp.path)))
                .and_then(|p| loader(&p).map_err(CompileError))?;
            // the loader gives the array of the file's values, as jq binds it
            let val = v;
            let def = self.declare(&Def {
                name: a.to_string(),
                params: vec![],
                body: Ast::Identity,
            });
            *def.body.borrow_mut() = Some(Node::new(Ir::Lit(val)));
            self.scope
                .push(Sc::Def(format!("$data:{a}"), 0, def.clone()));
            self.made.push(def.clone());
            self.scope.push(Sc::Def(format!("$data:{a}::{a}"), 0, def));
            return Ok(());
        }
        let path = find_module(&dirs, &imp.path, "jq")
            .ok_or_else(|| CompileError(format!("module not found: {}", imp.path)))?;
        let src =
            std::fs::read_to_string(&path).map_err(|e| CompileError(format!("{path}: {e}")))?;
        let m = crate::parse::parse(&src).map_err(|e| CompileError(format!("{path}: {e}")))?;
        if m.body.is_some() {
            return Err(CompileError(format!(
                "{path}: a module holds only definitions"
            )));
        }
        check_meta(m.meta.as_ref())?;
        // compile the module on its own: it sees the standard library and the
        // globals, its own imports and its own definitions, nothing of ours
        let tail = self.scope.split_off(self.base_len);
        let saved_dir = self.cur_dir.replace(
            std::path::Path::new(&path)
                .parent()
                .map(|p| p.to_path_buf())
                .unwrap_or_default(),
        );
        let res = (|| -> C<Vec<(String, usize, Rc<FnDef>)>> {
            for i in &m.imports {
                self.import(i)?;
            }
            let mut mine = Vec::new();
            for d in &m.defs {
                self.define(d)?;
                if let Some(Sc::Def(n, a, f)) = self.scope.last() {
                    mine.push((n.clone(), *a, f.clone()));
                }
            }
            Ok(mine)
        })();
        self.cur_dir = saved_dir;
        self.scope.truncate(self.base_len);
        self.scope.extend(tail);
        for (n, a, f) in res? {
            let name = match &imp.alias {
                Some(al) => format!("{al}::{n}"),
                None => n,
            };
            self.scope.push(Sc::Def(name, a, f));
        }
        Ok(())
    }

    fn pattern(&mut self, p: &Pattern, slots: &mut Vec<String>) -> C<Pat> {
        crate::deep(|| {
            Ok(match p {
                Pattern::Var(n) => Pat::Var(slot_of(slots, n)),
                Pattern::Array(ps) => Pat::Arr(
                    ps.iter()
                        .map(|p| self.pattern(p, slots))
                        .collect::<C<_>>()?,
                ),
                Pattern::Object(ents) => {
                    let mut out = Vec::new();
                    for (k, sub) in ents {
                        let nvis = slots.len();
                        let (key, slot) = match k {
                            ObjPatKey::Var(n) => (
                                Node::new(Ir::Lit(Value::string(n))),
                                Some(slot_of(slots, n)),
                            ),
                            ObjPatKey::Expr(e) => {
                                // key expressions see the variables bound so far in
                                // this pattern
                                for s in slots.iter() {
                                    self.scope.push(Sc::Var(s.clone()));
                                }
                                let r = self.expr(e);
                                for _ in slots.iter() {
                                    self.scope.pop();
                                }
                                (Node::new(r?), None)
                            }
                        };
                        let sub = match sub {
                            Some(sp) => Some(self.pattern(sp, slots)?),
                            None => None,
                        };
                        out.push((key, nvis, slot, sub));
                    }
                    Pat::Obj(out)
                }
            })
        })
    }

    fn r(&mut self, a: &Ast) -> C<R> {
        stacker::maybe_grow(64 * 1024, 4 * 1024 * 1024, || Ok(Node::new(self.expr(a)?)))
    }

    fn with_slots<X>(&mut self, slots: &[String], f: impl FnOnce(&mut Self) -> C<X>) -> C<X> {
        for s in slots {
            self.scope.push(Sc::Var(s.clone()));
        }
        let r = f(self);
        for _ in slots {
            self.scope.pop();
        }
        r
    }

    /// Compile an expression.
    pub fn expr(&mut self, a: &Ast) -> C<Ir> {
        Ok(match a {
            Ast::Identity => Ir::Id,
            Ast::RecurseAll => Ir::RecAll,
            Ast::Lit(v) => Ir::Lit(v.clone()),
            Ast::Loc(line) => Ir::Lit(Value::map(vec![
                ("file", Value::string("<top-level>")),
                ("line", num(*line as f64)),
            ])),
            Ast::Str(fmt, parts) => {
                let mut out = Vec::new();
                for p in parts {
                    out.push(match p {
                        StrAst::Lit(s) => IrStr::Lit(s.clone()),
                        StrAst::Interp(e) => IrStr::Interp(self.r(e)?),
                    });
                }
                // an unknown format is a run-time error, as in jq
                Ir::Str(fmt.clone(), out)
            }
            Ast::Format(f) => Ir::Format(f.clone()),
            Ast::Index(t, k) => Ir::Index(self.r(t)?, self.r(k)?, false),
            Ast::Opt(t) => match self.expr(t)? {
                Ir::Index(t, k, _) => Ir::Index(t, k, true),
                Ir::Slice(t, lo, hi, _) => Ir::Slice(t, lo, hi, true),
                Ir::Iter(t, _) => Ir::Iter(t, true),
                _ => unreachable!("an index, a slice or an iteration"),
            },
            Ast::Slice(t, lo, hi) => Ir::Slice(
                self.r(t)?,
                lo.as_ref().map(|e| self.r(e)).transpose()?,
                hi.as_ref().map(|e| self.r(e)).transpose()?,
                false,
            ),
            Ast::Iterate(t) => Ir::Iter(self.r(t)?, false),
            Ast::Try(b, h) => Ir::Try(self.r(b)?, h.as_ref().map(|e| self.r(e)).transpose()?),
            Ast::Array(e) => Ir::Array(e.as_ref().map(|e| self.r(e)).transpose()?),
            Ast::Object(ents) => {
                let mut out = Vec::new();
                for (k, v) in ents {
                    let (kr, vr) = match k {
                        ObjKey::Var(n) => match v {
                            Some(v) => (self.r(&Ast::Var(n.clone()))?, self.r(v)?),
                            None => (
                                Node::new(Ir::Lit(Value::string(n))),
                                self.r(&Ast::Var(n.clone()))?,
                            ),
                        },
                        ObjKey::Expr(ke) => {
                            if let Ast::Lit(k) = ke {
                                if !matches!(k, Value::String(_)) {
                                    return Err(CompileError(format!(
                                        "Cannot use {} as object key",
                                        desc(k)
                                    )));
                                }
                            }
                            let kr = self.r(ke)?;
                            let vr = match v {
                                Some(v) => self.r(v)?,
                                None => Node::new(Ir::Index(Node::new(Ir::Id), kr.clone(), false)),
                            };
                            (kr, vr)
                        }
                    };
                    out.push((kr, vr));
                }
                Ir::Object(out)
            }
            Ast::Neg(e) => Ir::Neg(self.r(e)?),
            Ast::Pipe(a, b) => Ir::Pipe(self.r(a)?, self.r(b)?),
            Ast::Comma(a, b) => Ir::Comma(self.r(a)?, self.r(b)?),
            Ast::Bin(op, a, b) => Ir::Bin(*op, self.r(a)?, self.r(b)?),
            Ast::And(a, b) => Ir::And(self.r(a)?, self.r(b)?),
            Ast::Or(a, b) => Ir::Or(self.r(a)?, self.r(b)?),
            Ast::Alt(a, b) => Ir::Alt(self.r(a)?, self.r(b)?),
            Ast::Assign(op, l, r) => Ir::Assign(*op, self.r(l)?, self.r(r)?),
            Ast::If(c, t, e) => Ir::If(
                self.r(c)?,
                self.r(t)?,
                e.as_ref().map(|e| self.r(e)).transpose()?,
            ),
            Ast::Reduce(src, pat, init, upd) => {
                let srcr = self.r(src)?;
                let initr = self.r(init)?;
                let mut slots = Vec::new();
                let p = self.pattern(pat, &mut slots)?;
                let updr = self.with_slots(&slots, |c| c.r(upd))?;
                Ir::Reduce(srcr, p, slots.len(), initr, updr)
            }
            Ast::Foreach(src, pat, init, upd, ext) => {
                let srcr = self.r(src)?;
                let initr = self.r(init)?;
                let mut slots = Vec::new();
                let p = self.pattern(pat, &mut slots)?;
                let (updr, extr) = self.with_slots(&slots, |c| {
                    Ok((c.r(upd)?, ext.as_ref().map(|e| c.r(e)).transpose()?))
                })?;
                Ir::Foreach(srcr, p, slots.len(), initr, updr, extr)
            }
            Ast::As(src, pats, body) => {
                let srcr = self.r(src)?;
                let mut slots = Vec::new();
                let mut ps = Vec::new();
                for p in pats {
                    ps.push(self.pattern(p, &mut slots)?);
                }
                let bodyr = self.with_slots(&slots, |c| c.r(body))?;
                Ir::As(srcr, ps, slots.len(), bodyr)
            }
            Ast::Def(d, rest) => {
                let mark = self.scope.len();
                self.define(d)?;
                let r = self.expr(rest);
                self.scope.truncate(mark);
                r?
            }
            Ast::Var(n) => {
                if let Some(i) = self.lookup_var(n) {
                    Ir::Var(i)
                } else if let Some(Ir::Call(d, skip, _)) = self.lookup_fn(&format!("$data:{n}"), 0)
                {
                    Ir::Call(d, skip, vec![])
                } else if n == "ENV" {
                    Ir::Native(builtins::lookup("$__env", 0).unwrap(), vec![])
                } else if n == "__prog_args" {
                    Ir::Lit(list(vec![]))
                } else {
                    return Err(CompileError(format!("${n} is not defined")));
                }
            }
            Ast::Call(name, args)
                if name == "env" && args.is_empty() && self.lookup_fn("env", 0).is_none() =>
            {
                self.expr(&Ast::Var("ENV".into()))?
            }
            Ast::Call(name, args) => {
                let argr: Vec<R> = args.iter().map(|a| self.r(a)).collect::<C<_>>()?;
                match self.lookup_fn(name, args.len()) {
                    Some(Ir::Call(d, skip, _)) => Ir::Call(d, skip, argr),
                    Some(Ir::Param(i)) => Ir::Param(i),
                    Some(_) => unreachable!(),
                    None => match builtins::lookup(name, args.len()) {
                        Some(n) => Ir::Native(n, argr),
                        None => {
                            return Err(CompileError(format!(
                                "{name}/{} is not defined",
                                args.len()
                            )))
                        }
                    },
                }
            }
            Ast::Label(name, body) => {
                self.scope.push(Sc::Label(name.clone()));
                let r = self.r(body);
                self.scope.pop();
                Ir::Label(r?)
            }
            Ast::Break(name) => match self.lookup_label(name) {
                Some(i) => Ir::Break(i),
                None => {
                    return Err(CompileError(
                        "$*label-".to_string() + name + " is not defined",
                    ))
                }
            },
        })
    }
}

/// A module file for `rel` under the search directories: `rel.ext`,
/// `rel/<last>.ext`, or `rel/jq/main.ext`.
pub fn find_module(dirs: &[std::path::PathBuf], rel: &str, ext: &str) -> Option<String> {
    let last = rel.rsplit('/').next().unwrap_or(rel);
    for d in dirs {
        let p = d.join(rel);
        for c in [
            d.join(format!("{rel}.{ext}")),
            p.join(format!("{last}.{ext}")),
            p.join("jq").join(format!("main.{ext}")),
        ] {
            if c.is_file() {
                return Some(c.to_string_lossy().into_owned());
            }
        }
    }
    None
}

/// The value of a constant expression (module metadata), if it is one.
pub fn const_value(a: &Ast) -> Option<Value> {
    crate::deep(|| match a {
        Ast::Lit(v) => Some(v.clone()),
        Ast::Neg(e) => match const_value(e)? {
            Value::Number(n) => Some(num(-n.as_f64())),
            _ => None,
        },
        Ast::Array(None) => Some(list(vec![])),
        Ast::Array(Some(e)) => {
            let mut out = Vec::new();
            let mut cur: &Ast = e;
            let mut rest = Vec::new();
            while let Ast::Comma(l, r) = cur {
                rest.push(&**r);
                cur = l;
            }
            out.push(const_value(cur)?);
            for r in rest.into_iter().rev() {
                out.push(const_value(r)?);
            }
            Some(list(out))
        }
        Ast::Object(ents) => {
            let mut m = jdai::value::Members::new();
            for (k, v) in ents {
                let key = match k {
                    ObjKey::Expr(Ast::Lit(Value::String(s))) => s.clone(),
                    _ => return None,
                };
                obj_set(&mut m, &key, const_value(v.as_ref()?)?);
            }
            Some(Value::Object(Arc::new(m)))
        }
        _ => None,
    })
}

fn check_meta(meta: Option<&Ast>) -> C<()> {
    let Some(meta) = meta else { return Ok(()) };
    match const_value(meta) {
        Some(Value::Object(_)) => Ok(()),
        Some(_) => Err(CompileError("Module metadata must be an object".into())),
        None => Err(CompileError("Module metadata must be constant".into())),
    }
}

fn value_params(d: &Def) -> Vec<usize> {
    d.params
        .iter()
        .enumerate()
        .filter(|(_, p)| p.starts_with('$'))
        .map(|(i, _)| i)
        .collect()
}

fn slot_of(slots: &mut Vec<String>, n: &str) -> usize {
    match slots.iter().position(|s| s == n) {
        Some(i) => i,
        None => {
            slots.push(n.to_string());
            slots.len() - 1
        }
    }
}

// ---- the public entry point ---------------------------------------------

/// A compiled program ready to run on inputs.
pub struct Program {
    /// The compiled filter.
    pub ir: R,
    /// Starting environment (globals).
    pub env: Env,
    /// Shared context.
    pub cx: Rc<Cx>,
    /// The definitions the program uses (see [`Compiler`]'s `made`).
    defs: Vec<Rc<FnDef>>,
}

impl Drop for Program {
    fn drop(&mut self) {
        // an iterator from run() still going holds the context, and may still
        // call these definitions: leave them to it then
        if Rc::strong_count(&self.cx) == 1 {
            break_cycles(&self.defs);
        }
    }
}

impl Program {
    /// Compile `src` with these global variables (`name`, value).
    ///
    /// # Errors
    ///
    /// The syntax or compile error as text.
    pub fn new(src: &str, globals: &[(String, Value)]) -> Result<Program, String> {
        Self::with_compiler(src, globals, Compiler::new())
    }

    /// Compile with a prepared compiler (library paths, data loader).
    ///
    /// # Errors
    ///
    /// The syntax or compile error as text.
    pub fn with_compiler(
        src: &str,
        globals: &[(String, Value)],
        mut c: Compiler,
    ) -> Result<Program, String> {
        let m = crate::parse::parse(src).map_err(|e| e.to_string())?;
        let names: Vec<String> = globals.iter().map(|g| g.0.clone()).collect();
        c.globals(&names);
        let ir = c.program(&m).map_err(|e| e.0)?;
        let env = globals
            .iter()
            .fold(Env::default(), |e, g| e.push(Ent::Val(g.1.clone())));
        let cx = Cx::default();
        *cx.lib_paths.borrow_mut() = c.lib_paths.clone();
        Ok(Program {
            ir,
            env,
            cx: Rc::new(cx),
            defs: std::mem::take(&mut c.made),
        })
    }

    /// Run on one input.
    pub fn run(&self, input: Value) -> impl Iterator<Item = Res> {
        run(&self.cx, &self.ir, &self.env, Pv::val(input)).map(|r| r.map(|p| p.v))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A host that binds nothing: $ENV and env read the process
    /// environment, input_filename is null, $__prog_args empty.
    #[test]
    fn library_defaults() {
        let p = Program::new(
            "[($ENV | type), (env | type), input_filename, $__prog_args, ($ENV.PATH | type)]",
            &[],
        )
        .unwrap();
        let out: Vec<_> = p.run(Value::Null).collect();
        let v = out[0].as_ref().unwrap();
        assert_eq!(
            crate::fmt::dump_compact(v),
            r#"["object","object",null,[],"string"]"#
        );
    }
}
