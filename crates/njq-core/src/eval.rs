// Copyright (c) 2026 Qianqian Fang. All rights reserved.
// Dual-licensed under BSD-3-Clause or GPL-3.0-or-later; see LICENSE_BSD.txt and LICENSE_GPLv3.txt.

//! Compilation (name resolution) and evaluation.
//!
//! A program compiles to an [`Ir`] tree whose variables, parameters and
//! labels are runtime-environment indices and whose calls point at their
//! definitions. Evaluation is lazy: every filter is a generator, an iterator
//! of results. A value travels with its path ([`Pv`]) when a path expression
//! (`path(f)`, assignment, `del`, `paths`) asks for one.

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::Arc;

use jdai::Value;

use crate::ast::*;
use crate::builtins::{self, Nat};
use crate::val::*;

// ---- IR -------------------------------------------------------------------

/// A compiled node.
pub type R = Rc<Ir>;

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
    /// `t[k]`
    Index(R, R),
    /// `t[a:b]`
    Slice(R, Option<R>, Option<R>),
    /// `t[]`
    Iter(R),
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
pub struct Env(Option<Rc<(Ent, Env)>>);

impl Env {
    /// With `e` on top.
    pub fn push(&self, e: Ent) -> Env {
        Env(Some(Rc::new((e, self.clone()))))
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
pub fn collect(cx: &Rc<Cx>, f: &R, env: &Env, v: &Value) -> Res<Vec<Value>> {
    run(cx, f, env, Pv::val(v.clone()))
        .map(|r| r.map(|p| p.v))
        .collect()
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

/// Evaluate a filter.
pub fn run(cx: &Rc<Cx>, ir: &R, env: &Env, pv: Pv) -> Outs {
    match on_stack(|| run_inner(cx, ir, env, pv)) {
        Some(o) => o,
        None => one(Err(Exn::msg(TOO_DEEP))),
    }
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

fn run_inner(cx: &Rc<Cx>, ir: &R, env: &Env, pv: Pv) -> Outs {
    match &**ir {
        Ir::Id => one(Ok(pv)),
        Ir::RecAll => builtins::recurse_children(pv),
        Ir::Lit(v) => one(Ok(pv.derived(v.clone()))),
        Ir::Var(i) => match env.get(*i) {
            Ent::Val(v) => one(Ok(pv.derived(v.clone()))),
            _ => one(Err(Exn::msg("internal: not a variable"))),
        },
        Ir::Format(name) => one(builtins::format(name, &pv.v).map(|v| pv.derived(v))),
        Ir::Str(fmt, parts) => {
            // the last interpolation varies slowest (jq's string concatenation order)
            let mut acc: Vec<String> = vec![String::new()];
            for part in parts {
                match part {
                    IrStr::Lit(s) => {
                        for a in acc.iter_mut() {
                            a.push_str(s);
                        }
                    }
                    IrStr::Interp(e) => {
                        let vals = match collect(cx, e, env, &pv.v) {
                            Ok(v) => v,
                            Err(e) => return one(Err(e)),
                        };
                        let mut next = Vec::with_capacity(acc.len() * vals.len());
                        for v in &vals {
                            let t = match fmt {
                                Some(f) => match builtins::format(f, v) {
                                    Ok(t) => str_of(&t).unwrap_or_default().into_owned(),
                                    Err(e) => return one(Err(e)),
                                },
                                None => builtins::tostring(v),
                            };
                            for a in &acc {
                                next.push(format!("{a}{t}"));
                            }
                        }
                        acc = next;
                    }
                }
            }
            let p = pv.p.bad();
            Box::new(acc.into_iter().map(move |s| {
                Ok(Pv {
                    v: Value::string(s),
                    p: p.clone(),
                })
            }))
        }
        Ir::Index(t, k) => {
            let (cx2, t, env2, pv2) = (cx.clone(), t.clone(), env.clone(), pv.clone());
            bind(run(cx, k, env, pv.plain()), move |k| {
                let k = k.v;
                bind(run(&cx2, &t, &env2, pv2.clone()), move |tv| {
                    one(if matches!(tv.p, Pth::Bad) {
                        tv.child(k.clone(), Value::Null)
                    } else {
                        index(&tv.v, &k).and_then(|v| tv.child(k.clone(), v))
                    })
                })
            })
        }
        Ir::Slice(t, lo, hi) => {
            let lo_v = match lo {
                Some(e) => collect(cx, e, env, &pv.v),
                None => Ok(vec![Value::Null]),
            };
            let hi_v = match hi {
                Some(e) => collect(cx, e, env, &pv.v),
                None => Ok(vec![Value::Null]),
            };
            let (lo_v, hi_v) = match (lo_v, hi_v) {
                (Ok(a), Ok(b)) => (a, b),
                (Err(e), _) | (_, Err(e)) => return one(Err(e)),
            };
            let mut outs: Vec<Outs> = Vec::new();
            for h in &hi_v {
                for l in &lo_v {
                    let (l, h) = (l.clone(), h.clone());
                    outs.push(bind(run(cx, t, env, pv.clone()), move |tv| {
                        let key = Value::map(vec![("start", l.clone()), ("end", h.clone())]);
                        one(slice(&tv.v, &l, &h).and_then(|v| tv.child(key, v)))
                    }));
                }
            }
            Box::new(outs.into_iter().flatten())
        }
        Ir::Iter(t) => bind(run(cx, t, env, pv), builtins::iterate),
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
            let v = match e {
                None => Ok(vec![]),
                Some(e) => collect(cx, e, env, &pv.v),
            };
            one(v.map(|v| pv.derived(list(v))))
        }
        Ir::Object(ents) => {
            let mut acc: Vec<jdai::value::Members> = vec![jdai::value::Members::new()];
            for (k, v) in ents {
                let ks = match collect(cx, k, env, &pv.v) {
                    Ok(x) => x,
                    Err(e) => return one(Err(e)),
                };
                let vs = match collect(cx, v, env, &pv.v) {
                    Ok(x) => x,
                    Err(e) => return one(Err(e)),
                };
                let mut next = Vec::new();
                for a in &acc {
                    for kk in &ks {
                        let Value::String(kb) = kk else {
                            return one(Err(Exn::msg(format!(
                                "Cannot use {} as object key",
                                desc(kk)
                            ))));
                        };
                        for vv in &vs {
                            let mut m = a.clone();
                            obj_set(&mut m, kb, vv.clone());
                            next.push(m);
                        }
                    }
                }
                acc = next;
            }
            let p = pv.p.bad();
            Box::new(acc.into_iter().map(move |m| {
                Ok(Pv {
                    v: Value::Object(Arc::new(m)),
                    p: p.clone(),
                })
            }))
        }
        Ir::Neg(e) => bind(run(cx, e, env, pv.plain()), {
            let p = pv.p.bad();
            move |x| one(neg(&x.v).map(|v| Pv { v, p: p.clone() }))
        }),
        Ir::Pipe(a, b) => {
            let (cx2, b, env2) = (cx.clone(), b.clone(), env.clone());
            Box::new(Grow(bind(run(cx, a, env, pv), move |x| {
                run(&cx2, &b, &env2, x)
            })))
        }
        Ir::Comma(a, b) => {
            let (cx2, b, env2, pv2) = (cx.clone(), b.clone(), env.clone(), pv.clone());
            let first = run(cx, a, env, pv);
            Box::new(
                first.chain(
                    std::iter::once(()).flat_map(move |_| run(&cx2, &b, &env2, pv2.clone())),
                ),
            )
        }
        Ir::Bin(op, a, b) if matches!(**a, Ir::Id) => {
            // `. op r`: the last of r's outputs takes the input itself
            let op = *op;
            let p = pv.p.bad();
            let v = pv.v.clone();
            let rhs = run(cx, b, env, pv.plain());
            last_owned(rhs, v, move |l, r| {
                let res = match op {
                    BinOp::Add => crate::val::add_owned(l, &r.v),
                    _ => binop(op, &l, &r.v),
                };
                one(res.map(|v| Pv { v, p: p.clone() }))
            })
        }
        Ir::Bin(op, a, b) => {
            let op = *op;
            let (cx2, a, env2, v) = (cx.clone(), a.clone(), env.clone(), pv.v.clone());
            let p = pv.p.bad();
            bind(run(cx, b, env, pv.plain()), move |r| {
                let p = p.clone();
                bind(run(&cx2, &a, &env2, Pv::val(v.clone())), move |l| {
                    one(binop(op, &l.v, &r.v).map(|v| Pv { v, p: p.clone() }))
                })
            })
        }
        Ir::And(a, b) | Ir::Or(a, b) => {
            let is_and = matches!(&**ir, Ir::And(..));
            let (cx2, b, env2, v) = (cx.clone(), b.clone(), env.clone(), pv.v.clone());
            let p = pv.p.bad();
            bind(run(cx, a, env, pv.plain()), move |l| {
                let lt = truthy(&l.v);
                let p2 = p.clone();
                if is_and != lt {
                    // false and _ / true or _
                    return one(Ok(Pv {
                        v: Value::Bool(lt),
                        p: p2,
                    }));
                }
                Box::new(run(&cx2, &b, &env2, Pv::val(v.clone())).map(move |r| {
                    r.map(|r| Pv {
                        v: Value::Bool(truthy(&r.v)),
                        p: p2.clone(),
                    })
                }))
            })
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
            let (cx2, src, pat, nslots, upd, env2, v) = (
                cx.clone(),
                src.clone(),
                pat.clone(),
                *nslots,
                upd.clone(),
                env.clone(),
                pv.v.clone(),
            );
            bind(run(cx, init, env, pv), move |acc0| {
                let mut acc = Some(acc0);
                for s in run(&cx2, &src, &env2, Pv::val(v.clone())) {
                    let s = match s {
                        Ok(s) => s.v,
                        Err(e) => return one(Err(e)),
                    };
                    let binds = match destructure(&cx2, &pat, nslots, &env2, &s) {
                        Ok(b) => b,
                        Err(e) => return one(Err(e)),
                    };
                    for b in binds {
                        let env3 = push_binds(&env2, b);
                        let cur = acc.take().unwrap_or_else(|| Pv::val(Value::Null));
                        let mut last = None;
                        for r in run(&cx2, &upd, &env3, cur) {
                            match r {
                                Ok(x) => last = Some(x),
                                Err(e) => return one(Err(e)),
                            }
                        }
                        acc = last;
                    }
                }
                match acc {
                    Some(a) => one(Ok(a)),
                    None => one(Ok(Pv::val(Value::Null))),
                }
            })
        }
        Ir::Foreach(src, pat, nslots, init, upd, ext) => {
            let (cx2, src, pat, nslots, upd, ext, env2, v) = (
                cx.clone(),
                src.clone(),
                pat.clone(),
                *nslots,
                upd.clone(),
                ext.clone(),
                env.clone(),
                pv.v.clone(),
            );
            bind(run(cx, init, env, pv), move |st0| {
                let (cx3, pat, upd, ext, env3) = (
                    cx2.clone(),
                    pat.clone(),
                    upd.clone(),
                    ext.clone(),
                    env2.clone(),
                );
                let state = Rc::new(RefCell::new(st0));
                bind(run(&cx2, &src, &env2, Pv::val(v.clone())), move |s| {
                    let binds = match destructure(&cx3, &pat, nslots, &env3, &s.v) {
                        Ok(b) => b,
                        Err(e) => return one(Err(e)),
                    };
                    let mut outs: Vec<Res<Pv>> = Vec::new();
                    for b in binds {
                        let env4 = push_binds(&env3, b);
                        let cur = state.borrow().clone();
                        for r in run(&cx3, &upd, &env4, cur) {
                            match r {
                                Ok(x) => {
                                    *state.borrow_mut() = x.clone();
                                    match &ext {
                                        Some(e) => outs.extend(run(&cx3, e, &env4, x)),
                                        None => outs.push(Ok(x)),
                                    }
                                }
                                Err(e) => {
                                    outs.push(Err(e));
                                    return Box::new(outs.into_iter());
                                }
                            }
                        }
                    }
                    Box::new(outs.into_iter())
                })
            })
        }
        Ir::As(src, pats, nslots, body) => {
            let (cx2, pats, nslots, body, env2, pv2) = (
                cx.clone(),
                pats.clone(),
                *nslots,
                body.clone(),
                env.clone(),
                pv.clone(),
            );
            bind(run(cx, src, env, pv.plain()), move |s| {
                run_alternatives(&cx2, &pats, nslots, &body, &env2, &pv2, &s.v, 0)
            })
        }
        Ir::Call(def, skip, args) => {
            let Some(body) = def.body.borrow().clone() else {
                return one(Err(Exn::msg(format!(
                    "{}/{} is not defined",
                    def.name, def.arity
                ))));
            };
            let base = env.drop_n(*skip);
            // filter parameters first, then the `$` ones bound in order
            let mut callee = base;
            for a in args {
                callee = callee.push(Ent::Clo(Rc::new(Closure {
                    body: a.clone(),
                    env: env.clone(),
                })));
            }
            if def.value_params.is_empty() {
                return Box::new(Grow(run(cx, &body, &callee, pv)));
            }
            bind_values(cx, &def.value_params, args, env, &pv, callee, body)
        }
        Ir::Param(i) => match env.get(*i) {
            Ent::Clo(c) => {
                let c = c.clone();
                Box::new(Grow(run(cx, &c.body, &c.env, pv)))
            }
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
    }
}

/// Bind a definition's `$` parameters (cartesian, first parameter outer).
fn bind_values(
    cx: &Rc<Cx>,
    vps: &[usize],
    args: &[R],
    env: &Env,
    pv: &Pv,
    callee: Env,
    body: R,
) -> Outs {
    crate::deep(|| -> Outs {
        let Some((&first, rest)) = vps.split_first() else {
            return Box::new(Grow(run(cx, &body, &callee, pv.clone())));
        };
        let (cx2, rest, args2, env2, pv2) = (
            cx.clone(),
            rest.to_vec(),
            args.to_vec(),
            env.clone(),
            pv.clone(),
        );
        bind(run(cx, &args[first], env, pv.plain()), move |a| {
            let callee = callee.push(Ent::Val(a.v));
            bind_values(&cx2, &rest, &args2, &env2, &pv2, callee, body.clone())
        })
    })
}

#[allow(clippy::too_many_arguments)]
fn run_alternatives(
    cx: &Rc<Cx>,
    pats: &[Pat],
    nslots: usize,
    body: &R,
    env: &Env,
    pv: &Pv,
    s: &Value,
    k: usize,
) -> Outs {
    let last = k + 1 == pats.len();
    let binds = match destructure(cx, &pats[k], nslots, env, s) {
        Ok(b) => b,
        Err(e) => {
            if last {
                return one(Err(e));
            }
            return run_alternatives(cx, pats, nslots, body, env, pv, s, k + 1);
        }
    };
    let (cx2, body2, env2, pv2) = (cx.clone(), body.clone(), env.clone(), pv.clone());
    let main: Outs = bind(
        Box::new(binds.into_iter().map(|b| {
            Ok(Pv {
                v: list(b),
                p: Pth::No,
            })
        })),
        move |b| {
            let vals = items(&b.v).unwrap().into_owned();
            run(&cx2, &body2, &push_binds(&env2, vals), pv2.clone())
        },
    );
    if last {
        return main;
    }
    // an error in this alternative moves on to the next one
    let (cx3, pats3, body3, env3, pv3, s3) = (
        cx.clone(),
        pats.to_vec(),
        body.clone(),
        env.clone(),
        pv.clone(),
        s.clone(),
    );
    let mut main = main;
    let mut alt: Option<Outs> = None;
    Box::new(std::iter::from_fn(move || {
        if let Some(a) = alt.as_mut() {
            return a.next();
        }
        match main.next() {
            Some(Err(Exn::Err(_))) => {
                let mut a = run_alternatives(&cx3, &pats3, nslots, &body3, &env3, &pv3, &s3, k + 1);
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

/// All bindings a pattern makes for a value (an object key expression with
/// several outputs gives several).
fn destructure(
    cx: &Rc<Cx>,
    pat: &Pat,
    nslots: usize,
    env: &Env,
    v: &Value,
) -> Res<Vec<Vec<Value>>> {
    let mut out = vec![vec![Value::Null; nslots]];
    destr(cx, pat, env, v, &mut out)?;
    Ok(out)
}

fn destr(cx: &Rc<Cx>, pat: &Pat, env: &Env, v: &Value, out: &mut Vec<Vec<Value>>) -> Res<()> {
    crate::deep(|| match pat {
        Pat::Var(i) => {
            for b in out.iter_mut() {
                b[*i] = v.clone();
            }
            Ok(())
        }
        Pat::Arr(ps) => {
            if !matches!(v, Value::Array(_) | Value::Nd(_) | Value::Null) {
                return Err(Exn::msg(format!(
                    "Cannot index {} with number",
                    type_name(v)
                )));
            }
            for (i, p) in ps.iter().enumerate() {
                let x = index(v, &num(i as f64))?;
                destr(cx, p, env, &x, out)?;
            }
            Ok(())
        }
        Pat::Obj(ents) => {
            for (k, nvis, slot, sub) in ents {
                let mut next = Vec::new();
                for b in out.iter() {
                    let env_b = push_binds(env, b[..*nvis].to_vec());
                    for kv in collect(cx, k, &env_b, v)? {
                        if !matches!(kv, Value::String(_)) {
                            return Err(Exn::msg(format!(
                                "Cannot index {} with {}",
                                type_name(v),
                                type_name(&kv)
                            )));
                        }
                        let x = index(v, &kv)?;
                        let mut nb = vec![b.clone()];
                        if let Some(s) = slot {
                            nb[0][*s] = x.clone();
                        }
                        if let Some(sp) = sub {
                            destr(cx, sp, env, &x, &mut nb)?;
                        }
                        next.extend(nb);
                    }
                }
                *out = next;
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
                match builtins::delpaths(&acc, &dels) {
                    Ok(x) => acc = x,
                    Err(e) => return one(Err(e)),
                }
            }
            one(Ok(Pv { v: acc, p }))
        }
        _ => {
            let (cx2, lhs, env2) = (cx.clone(), lhs.clone(), env.clone());
            let root = pv.v.clone();
            let rhs = run(cx, rhs, env, pv.plain());
            last_owned(rhs, root, move |root, rv| {
                let paths = match paths_of(&cx2, &lhs, &env2, &root).collect::<Res<Vec<_>>>() {
                    Ok(x) => x,
                    Err(e) => return one(Err(e)),
                };
                let mut acc = root;
                for path in paths {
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
    Param(String),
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
            let def = Rc::new(FnDef {
                name: d.name.clone(),
                body: RefCell::new(None),
                value_params: value_params(d),
                arity: d.params.len(),
            });
            self.scope
                .push(Sc::Def(d.name.clone(), d.params.len(), def.clone()));
            self.made.push(def.clone());
            made.push(def);
        }
        for (d, def) in defs.iter().zip(made) {
            let body = self.def_body(d)?;
            *def.body.borrow_mut() = Some(Rc::new(body));
        }
        Ok(())
    }

    fn def_body(&mut self, d: &Def) -> C<Ir> {
        let mark = self.scope.len();
        for p in &d.params {
            self.scope
                .push(Sc::Param(p.trim_start_matches('$').to_string()));
        }
        for p in &d.params {
            if let Some(v) = p.strip_prefix('$') {
                self.scope.push(Sc::Var(v.to_string()));
            }
        }
        let body = self.expr(&d.body);
        self.scope.truncate(mark);
        body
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
                Sc::Param(n) if n == name && arity == 0 => return Some(Ir::Param(idx)),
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
        let def = Rc::new(FnDef {
            name: d.name.clone(),
            body: RefCell::new(None),
            value_params: value_params(d),
            arity: d.params.len(),
        });
        self.scope
            .push(Sc::Def(d.name.clone(), d.params.len(), def.clone()));
        self.made.push(def.clone());
        let body = self.def_body(d)?;
        *def.body.borrow_mut() = Some(Rc::new(body));
        Ok(())
    }

    /// Compile a parsed program (its imports, definitions and body).
    pub fn program(&mut self, m: &Module) -> C<R> {
        self.base_len = self.scope.len();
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
        Ok(Rc::new(r))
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
            let def = Rc::new(FnDef {
                name: a.to_string(),
                body: RefCell::new(None),
                value_params: vec![],
                arity: 0,
            });
            *def.body.borrow_mut() = Some(Rc::new(Ir::Lit(val)));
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
                            ObjPatKey::Var(n) => {
                                (Rc::new(Ir::Lit(Value::string(n))), Some(slot_of(slots, n)))
                            }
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
                                (Rc::new(r?), None)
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
        stacker::maybe_grow(64 * 1024, 4 * 1024 * 1024, || Ok(Rc::new(self.expr(a)?)))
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
            Ast::Index(t, k) => Ir::Index(self.r(t)?, self.r(k)?),
            Ast::Slice(t, lo, hi) => Ir::Slice(
                self.r(t)?,
                lo.as_ref().map(|e| self.r(e)).transpose()?,
                hi.as_ref().map(|e| self.r(e)).transpose()?,
            ),
            Ast::Iterate(t) => Ir::Iter(self.r(t)?),
            Ast::Try(b, h) => Ir::Try(self.r(b)?, h.as_ref().map(|e| self.r(e)).transpose()?),
            Ast::Array(e) => Ir::Array(e.as_ref().map(|e| self.r(e)).transpose()?),
            Ast::Object(ents) => {
                let mut out = Vec::new();
                for (k, v) in ents {
                    let (kr, vr) = match k {
                        ObjKey::Var(n) => match v {
                            Some(v) => (self.r(&Ast::Var(n.clone()))?, self.r(v)?),
                            None => (
                                Rc::new(Ir::Lit(Value::string(n))),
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
                                None => Rc::new(Ir::Index(Rc::new(Ir::Id), kr.clone())),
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
