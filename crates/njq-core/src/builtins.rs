// Copyright (c) 2026 Qianqian Fang. All rights reserved.
// Dual-licensed under BSD-3-Clause or GPL-3.0-or-later; see LICENSE_BSD.txt and LICENSE_GPLv3.txt.

//! Native builtins, the path primitives (getpath/setpath/delpaths) and the
//! `@format` encoders. The builtins defined in jq itself are in `std.jq`.

use std::rc::Rc;
use std::sync::Arc;

use jdai::Value;

use crate::eval::{collect, each, none, one, paths_of, run, Cx, Env, Outs, Own, Pth, Pv, R};
use crate::fmt::{dump_compact, fmt_number, try_dump_compact};
use crate::val::*;

/// The jq-defined builtins.
pub const STD_JQ: &str = include_str!("std.jq");

/// A native builtin.
#[derive(Clone, Copy)]
pub enum Nat {
    /// `f`: input only.
    F0(fn(&Value) -> Res),
    /// `f(a)`: value arguments, all combinations (the last argument outermost).
    F1(fn(&Value, &Value) -> Res),
    /// `f(a; b)`
    F2(fn(&Value, &Value, &Value) -> Res),
    /// `f(a; b; c)`
    F3(fn(&Value, &Value, &Value, &Value) -> Res),
    /// `f(a)` given the input itself, to change in place when nothing else has it.
    O1(fn(Value, &Value) -> Res),
    /// `f(a; b)` given the input itself.
    O2(fn(Value, &Value, &Value) -> Res),
    /// Anything else: gets the argument filters. With how many outputs it has.
    G(fn(&Rc<Cx>, &[R], &Env, Pv) -> Outs, Count),
}

/// How many outputs a native that gets the argument filters has.
#[derive(Clone, Copy)]
pub enum Count {
    /// Any number.
    Many,
    /// Exactly one.
    One,
    /// None or one.
    UpToOne,
    /// One for each combination of the arguments'.
    Args,
}

/// Call a native.
pub fn call(cx: &Rc<Cx>, n: &Nat, args: &[R], env: &Env, pv: Pv) -> Outs {
    match n {
        Nat::G(f, _) => f(cx, args, env, pv),
        _ => call_values(cx, *n, args, env, pv, Default::default(), args.len()),
    }
}

/// Call a native on values, given those of its arguments from `i` on: the
/// others are evaluated last to first, so the last varies slowest, as in jq.
fn call_values(
    cx: &Rc<Cx>,
    n: Nat,
    args: &[R],
    env: &Env,
    pv: Pv,
    mut vals: [Value; 3],
    mut i: usize,
) -> Outs {
    while i > 0 {
        i -= 1;
        let arg = &args[i];
        if !arg.single(env) {
            let (cx2, args, env2) = (cx.clone(), args.to_vec(), env.clone());
            return each(cx, arg, env, pv.plain(), move |x| {
                let mut vals = vals.clone();
                vals[i] = x.v;
                call_values(&cx2, n, &args, &env2, pv.clone(), vals, i)
            });
        }
        let r = run(cx, arg, env, pv.plain()).next();
        match r {
            None => return none(),
            Some(Ok(x)) => vals[i] = x.v,
            Some(Err(e)) => return one(Err(e)),
        }
    }
    let p = pv.p.bad();
    let [a, b, c] = &vals;
    let r = match n {
        Nat::F0(f) => f(&pv.v),
        Nat::F1(f) => f(&pv.v, a),
        Nat::F2(f) => f(&pv.v, a, b),
        Nat::F3(f) => f(&pv.v, a, b, c),
        Nat::O1(f) => f(pv.v, a),
        Nat::O2(f) => f(pv.v, a, b),
        Nat::G(..) => unreachable!(),
    };
    one(r.map(|v| Pv { v, p }))
}

// ---- paths ----------------------------------------------------------------

/// `.[]` with paths.
pub fn iterate(pv: Pv) -> Outs {
    if matches!(pv.p, Pth::Bad) && matches!(pv.v, Value::Array(_) | Value::Object(_) | Value::Nd(_))
    {
        return one(Err(Exn::msg(format!(
            "Invalid path expression near attempt to iterate through {}",
            trunc_to(&pv.v, 29)
        ))));
    }
    let mut pv = pv;
    if matches!(pv.p, Pth::No) {
        // the items of a list or object nothing else holds are handed over,
        // so what follows can change each in place
        match &mut pv.v {
            Value::Array(r) => {
                if let Some(r) = Arc::get_mut(r) {
                    let items = std::mem::take(&mut r.items);
                    return Box::new(items.into_iter().map(|x| Ok(Pv::val(x))));
                }
            }
            Value::Object(m) => {
                if let Some(m) = Arc::get_mut(m) {
                    let members = std::mem::take(m).into_vec();
                    return Box::new(members.into_iter().map(|(_, x)| Ok(Pv::val(x))));
                }
            }
            _ => {}
        }
    }
    match &pv.v {
        Value::Array(r) => {
            let r = r.clone();
            Box::new((0..r.items.len()).map(move |i| pv.child(num(i as f64), r.items[i].clone())))
        }
        Value::Nd(a) => {
            let it = match try_nd_items(a) {
                Ok(it) => it,
                Err(e) => return one(Err(e)),
            };
            Box::new(
                it.into_iter()
                    .enumerate()
                    .map(move |(i, x)| pv.child(num(i as f64), x)),
            )
        }
        Value::Object(m) => {
            let m = m.clone();
            Box::new(
                (0..m.len())
                    .map(move |i| pv.child(Value::string_bytes(m[i].0.as_bytes()), m[i].1.clone())),
            )
        }
        v => one(Err(Exn::msg(format!(
            "Cannot iterate over {}",
            iter_desc(v)
        )))),
    }
}

fn iter_desc(v: &Value) -> String {
    match v {
        Value::Null => "null".into(),
        _ => desc(v),
    }
}

/// `..`: the value and all its descendants, depth-first, with paths.
pub fn recurse_children(pv: Pv) -> Outs {
    let mut stack: Vec<Outs> = vec![one(Ok(pv))];
    Box::new(std::iter::from_fn(move || loop {
        let top = stack.last_mut()?;
        match top.next() {
            Some(Ok(x)) => {
                if matches!(x.v, Value::Array(_) | Value::Object(_) | Value::Nd(_)) {
                    stack.push(iterate(x.clone()));
                }
                return Some(Ok(x));
            }
            Some(Err(e)) => return Some(Err(e)),
            None => {
                stack.pop();
            }
        }
    }))
}

fn recurse_f(cx: &Rc<Cx>, args: &[R], env: &Env, pv: Pv) -> Outs {
    let (cx, f, env) = (cx.clone(), args[0].clone(), env.clone());
    let mut stack: Vec<Outs> = vec![one(Ok(pv))];
    // the value given last: `f` runs on it only when more is asked for
    let mut last: Option<Pv> = None;
    Box::new(std::iter::from_fn(move || loop {
        if let Some(x) = last.take() {
            stack.push(run(&cx, &f, &env, x));
        }
        let mut top = stack.pop()?;
        if let Some(r) = top.next() {
            if !f.single(&env) {
                stack.push(top);
            }
            if let Ok(x) = &r {
                last = Some(x.clone());
            }
            return Some(r);
        }
    }))
}

/// `getpath(p)`
pub fn getpath(v: &Value, path: &[Value]) -> Res {
    let mut cur = v.clone();
    for k in path {
        if matches!(cur, Value::Null) {
            return Ok(Value::Null);
        }
        cur = index(&cur, k)?;
    }
    Ok(cur)
}

/// The item a number names in a list of `len`, if there is one.
fn plain_index(len: usize, k: &Value) -> Option<usize> {
    let mut i = as_f64(k)?.floor();
    if i < 0.0 {
        i += len as f64;
    }
    (i >= 0.0 && i < len as f64).then_some(i as usize)
}

/// Whether a path leads through objects and lists to a member or item that is
/// there (`modify` and `delete` then cannot fail on the way).
pub fn exists(v: &Value, path: &[Value]) -> bool {
    let mut cur = v;
    path.iter().all(|k| {
        let next = match (cur, k) {
            (Value::Object(m), Value::String(s)) => obj_get(m, s),
            (Value::Array(r), Value::Number(_) | Value::BigNum(_)) => {
                plain_index(r.items.len(), k).map(|i| &r.items[i])
            }
            _ => None,
        };
        next.is_some_and(|n| {
            cur = n;
            true
        })
    })
}

/// The value at a path that `exists` replaced by `f` of it. `f` gets it
/// unshared if nothing outside `v` holds it.
pub fn modify(mut v: Value, path: &[Value], f: impl FnOnce(Value) -> Res) -> Res {
    let mut slot = &mut v;
    for k in path {
        slot = match (slot, k) {
            (Value::Object(m), Value::String(s)) => {
                let m = Arc::make_mut(m);
                let i = m.position(s).expect("a member");
                m.value_at_mut(i)
            }
            (Value::Array(r), k) => {
                let i = plain_index(r.items.len(), k).expect("an item");
                &mut Arc::make_mut(r).items[i]
            }
            _ => unreachable!("the path exists"),
        };
    }
    let old = std::mem::replace(slot, Value::Null);
    *slot = f(old)?;
    Ok(v)
}

/// The value without the member or item at a path that `exists`.
fn delete(v: Value, path: &[Value]) -> Res {
    let Some((k, dir)) = path.split_last() else {
        return Ok(Value::Null);
    };
    modify(v, dir, |mut c| {
        match (&mut c, k) {
            (Value::Object(m), Value::String(s)) => {
                let m = Arc::make_mut(m);
                let i = m.position(s).expect("a member");
                m.remove(i);
            }
            (Value::Array(r), k) => {
                let i = plain_index(r.items.len(), k).expect("an item");
                Arc::make_mut(r).items.remove(i);
            }
            _ => unreachable!("the path exists"),
        }
        Ok(c)
    })
}

/// `setpath(p; x)` on an owned value: the objects and lists along the path
/// that are not shared elsewhere are changed in place, so a loop of
/// assignments into one value stays linear. Other cases are `setpath`'s.
pub fn setpath_owned(v: Value, path: &[Value], x: Value) -> Res {
    crate::eval::deep_res(|| {
        let Some((k, rest)) = path.split_first() else {
            return Ok(x);
        };
        match (v, k) {
            (v @ (Value::Object(_) | Value::Null), Value::String(key)) => {
                let mut m = match v {
                    Value::Object(m) => m,
                    _ => Arc::new(Members::new()),
                };
                let mm = Arc::make_mut(&mut m);
                match mm.position(&key[..]) {
                    Some(i) => {
                        let slot = mm.value_at_mut(i);
                        let old = std::mem::replace(slot, Value::Null);
                        *slot = setpath_owned(old, rest, x)?;
                    }
                    None => {
                        let nv = setpath_owned(Value::Null, rest, x)?;
                        mm.push((jdai::value::Key::from(&key[..]), nv));
                    }
                }
                Ok(Value::Object(m))
            }
            (Value::Array(mut r), Value::Number(_) | Value::BigNum(_)) => {
                let f = as_f64(k).unwrap();
                let len = r.items.len() as f64;
                let i = f.floor();
                if f.is_nan() || i >= 100_000_000.0 || (i < 0.0 && i + len < 0.0) {
                    return setpath(&Value::Array(r), path, x);
                }
                let i = if i < 0.0 { i + len } else { i } as usize;
                let items = &mut Arc::make_mut(&mut r).items;
                if i >= items.len() {
                    if items.try_reserve_exact(i + 1 - items.len()).is_err() {
                        return Err(Exn::msg("Out of memory"));
                    }
                    items.resize(i + 1, Value::Null);
                }
                let old = std::mem::replace(&mut items[i], Value::Null);
                items[i] = setpath_owned(old, rest, x)?;
                Ok(Value::Array(r))
            }
            (v, _) => setpath(&v, path, x),
        }
    })
}

/// `setpath(p; x)`
pub fn setpath(v: &Value, path: &[Value], x: Value) -> Res {
    crate::eval::deep_res(|| {
        let Some((k, rest)) = path.split_first() else {
            return Ok(x);
        };
        match (v, k) {
            (Value::Object(_) | Value::Null, Value::String(key)) => {
                let mut m = match v {
                    Value::Object(m) => m.as_ref().clone(),
                    _ => Members::new(),
                };
                let old = obj_get(&m, key).cloned().unwrap_or(Value::Null);
                let nv = setpath(&old, rest, x)?;
                obj_set(&mut m, key, nv);
                Ok(Value::Object(Arc::new(m)))
            }
            (Value::Array(_) | Value::Nd(_) | Value::Null, Value::Number(_) | Value::BigNum(_)) => {
                let mut items = try_items(v)?.map(|c| c.into_owned()).unwrap_or_default();
                let f = as_f64(k).unwrap();
                if f.is_nan() {
                    return Err(Exn::msg("Cannot set array element at NaN index"));
                }
                let mut i = f.floor();
                if i < 0.0 {
                    i += items.len() as f64;
                    if i < 0.0 {
                        return Err(Exn::msg("Out of bounds negative array index"));
                    }
                }
                let i = i as usize;
                // jq's limit (INT_MAX >> 2); the padding is reserved
                // fallibly, so too little memory is an error, not an abort
                if i > 536_870_911 {
                    return Err(Exn::msg("Array index too large"));
                }
                if i >= items.len() {
                    if items.try_reserve_exact(i + 1 - items.len()).is_err() {
                        return Err(Exn::msg("Out of memory"));
                    }
                    items.resize(i + 1, Value::Null);
                }
                items[i] = setpath(&items[i], rest, x)?;
                Ok(repack(v, items))
            }
            (Value::Array(_) | Value::Nd(_) | Value::Null, Value::Object(o)) => {
                let all = try_items(v)?.map(|c| c.into_owned()).unwrap_or_default();
                let (st, en) = slice_keys(o)?;
                let (a, b) = slice_bounds(all.len(), &st, &en)?;
                let old = list(all[a..b].to_vec());
                let nv = setpath(&old, rest, x)?;
                let Some(ins) = try_items(&nv)? else {
                    return Err(Exn::msg(
                        "A slice of an array can only be assigned another array",
                    ));
                };
                let mut out = all[..a].to_vec();
                out.extend(ins.iter().cloned());
                out.extend(all[b..].iter().cloned());
                Ok(repack(v, out))
            }
            (Value::String(_), Value::Object(_)) => Err(Exn::msg("Cannot update string slices")),
            (Value::Array(_) | Value::Nd(_), Value::Array(_) | Value::Nd(_)) => {
                Err(Exn::msg("Cannot update field at array index of array"))
            }
            _ => Err(cannot_index(v, k)),
        }
    })
}

/// The items written back: an N-D array stays one (same element type) when
/// the items still fit it, a list keeps its records flag.
fn repack(orig: &Value, items: Vec<Value>) -> Value {
    if let Value::Nd(a) = orig {
        if let Some(v) = crate::nd::pack_like(a, &items) {
            return v;
        }
        return list(items);
    }
    list_like(orig, items)
}

/// `delpaths(ps)`: the paths sorted, then deleted level by level, each level's
/// deletions at once relative to the original indices (jq's `jv_dels`).
pub fn delpaths(v: Value, paths: &[Value]) -> Res {
    let mut ps: Vec<Vec<Value>> = Vec::with_capacity(paths.len());
    for p in paths {
        let Some(path) = try_items(p)? else {
            return Err(Exn::msg("Path must be specified as an array"));
        };
        ps.push(path.into_owned());
    }
    // in jq's order of paths (as arrays: element by element, then length)
    ps.sort_by(|a, b| {
        a.iter()
            .zip(b.iter())
            .map(|(x, y)| cmp(x, y))
            .find(|o| o.is_ne())
            .unwrap_or_else(|| a.len().cmp(&b.len()))
    });
    let refs: Vec<&[Value]> = ps.iter().map(|p| p.as_slice()).collect();
    del_sorted(v, &refs)
}

fn del_sorted(v: Value, ps: &[&[Value]]) -> Res {
    crate::eval::deep_res(|| {
        if ps.iter().any(|p| p.is_empty()) {
            return Ok(Value::Null);
        }
        if matches!(v, Value::Null) || ps.is_empty() {
            return Ok(v);
        }
        // deeper paths first (into children, original indices), then this level
        let mut cur = v;
        let mut here: Vec<Value> = Vec::new();
        let mut i = 0;
        while i < ps.len() {
            let k = &ps[i][0];
            // at least this one: nan is not equal to itself
            let mut j = i + 1;
            while j < ps.len() && equal(&ps[j][0], k) {
                j += 1;
            }
            let (short, long): (Vec<&[Value]>, Vec<&[Value]>) =
                ps[i..j].iter().partition(|p| p.len() == 1);
            if !short.is_empty() {
                here.push(k.clone());
            } else {
                // the rest of each path, as slices: no copy per level
                let tails: Vec<&[Value]> = long.iter().map(|p| &p[1..]).collect();
                let key = std::slice::from_ref(k);
                let child = if exists(&cur, key) {
                    cur = modify(cur, key, |old| del_sorted(old, &tails))?;
                    Value::Null
                } else {
                    index(&cur, k)?
                };
                if !matches!(child, Value::Null) {
                    let nc = del_sorted(child, &tails)?;
                    // in place: the first change copies the container, the rest
                    // write into that copy (no copy per child)
                    let owned = std::mem::replace(&mut cur, Value::Null);
                    cur = setpath_owned(owned, std::slice::from_ref(k), nc)?;
                }
            }
            i = j;
        }
        if here.is_empty() {
            return Ok(cur);
        }
        match &mut cur {
            Value::Object(m) => {
                let mut drop = Vec::new();
                for k in &here {
                    match k {
                        Value::String(s) => drop.push(s.clone()),
                        _ => {
                            return Err(Exn::msg(format!(
                                "Cannot delete {} field of object",
                                type_name(k)
                            )))
                        }
                    }
                }
                if let Some(m) = Arc::get_mut(m) {
                    m.retain(|(x, _)| !drop.iter().any(|d| d[..] == *x.as_bytes()));
                    return Ok(cur);
                }
                let m2: Vec<_> = m
                    .iter()
                    .filter(|(x, _)| !drop.iter().any(|d| d.as_ref() == x.as_bytes()))
                    .cloned()
                    .collect();
                Ok(Value::Object(Arc::new(m2.into())))
            }
            Value::Array(_) | Value::Nd(_) => {
                if let Value::Nd(a) = &cur {
                    check_rows(a)?;
                }
                let n = arr_len(&cur).unwrap_or(0);
                let mut gone = vec![false; n];
                for k in &here {
                    match k {
                        Value::Number(_) | Value::BigNum(_) => {
                            let mut f = as_f64(k).unwrap().floor();
                            if f < 0.0 {
                                f += n as f64;
                            }
                            if f >= 0.0 && (f as usize) < n {
                                gone[f as usize] = true;
                            }
                        }
                        Value::Object(o) => {
                            let (st, en) = slice_keys(o)?;
                            let (a, b) = slice_bounds(n, &st, &en)?;
                            gone[a..b].iter_mut().for_each(|g| *g = true);
                        }
                        _ => {
                            return Err(Exn::msg(format!(
                                "Cannot delete {} element of array",
                                type_name(k)
                            )))
                        }
                    }
                }
                if let Value::Array(r) = &mut cur {
                    if let Some(r) = Arc::get_mut(r) {
                        let mut gone = gone.iter();
                        r.items.retain(|_| gone.next() != Some(&true));
                        return Ok(cur);
                    }
                }
                let it = try_items(&cur)?.unwrap().into_owned();
                let kept: Vec<Value> = it
                    .into_iter()
                    .zip(gone)
                    .filter(|(_, g)| !g)
                    .map(|(x, _)| x)
                    .collect();
                Ok(repack(&cur, kept))
            }
            _ => Err(Exn::msg(format!(
                "Cannot delete fields from {}",
                type_name(&cur)
            ))),
        }
    })
}

fn path_list(v: &Value) -> Res<Vec<Value>> {
    try_items(v)?
        .map(|c| c.into_owned())
        .ok_or_else(|| Exn::msg("Path must be specified as an array"))
}

/// `jsonpath($query)`: the nodes an RFC 9535 query selects in the input,
/// each at its path (so `path(jsonpath(...))` and updates work).
fn g_jsonpath(cx: &Rc<Cx>, args: &[R], env: &Env, pv: Pv) -> Outs {
    let plain = pv.plain();
    let mut own = Own::new(pv, &args[0], env);
    each(cx, &args[0], env, plain, move |q| {
        let pv = own.get();
        let Some(src) = str_of(&q.v) else {
            return one(Err(Exn::msg(format!(
                "jsonpath query must be a string, not {}",
                desc(&q.v)
            ))));
        };
        let query = match crate::jsonpath::compiled(&src) {
            Ok(q) => q,
            Err(e) => return one(Err(Exn::msg(e))),
        };
        let found = match query.try_select(&pv.v) {
            Ok(f) => f,
            Err(e) => return one(Err(e)),
        };
        Box::new(found.into_iter().map(move |(v, path)| {
            let p = match &pv.p {
                Pth::No => Pth::No,
                Pth::At(l) => Pth::At(path.into_iter().fold(l.clone(), |l, k| l.push(k))),
                Pth::Bad => Pth::Bad,
            };
            Ok(Pv { v, p })
        }))
    })
}

/// `tojsonpath`: a path array as an RFC 9535 Normalized Path.
fn f_tojsonpath(v: &Value) -> Res {
    let ks = try_items(v)?.ok_or_else(|| Exn::msg(format!("{} is not a path array", desc(v))))?;
    crate::jsonpath::normalized(&ks)
        .map(Value::string)
        .ok_or_else(|| Exn::msg(format!("{} is not a path array", desc(v))))
}

fn g_getpath(cx: &Rc<Cx>, args: &[R], env: &Env, pv: Pv) -> Outs {
    let plain = pv.plain();
    let mut own = Own::new(pv, &args[0], env);
    each(cx, &args[0], env, plain, move |p| {
        let pv = own.get();
        one((|| {
            let path = path_list(&p.v)?;
            let v = getpath(&pv.v, &path)?;
            let pth = match &pv.p {
                Pth::No => Pth::No,
                Pth::At(l) => Pth::At(path.iter().fold(l.clone(), |l, k| l.push(k.clone()))),
                Pth::Bad => return Err(crate::eval::invalid_path(&pv.v)),
            };
            Ok(Pv { v, p: pth })
        })())
    })
}

fn f_setpath(v: Value, p: &Value, x: &Value) -> Res {
    setpath_owned(v, &path_list(p)?, x.clone())
}

fn f_delpaths(v: Value, ps: &Value) -> Res {
    let ps = try_items(ps)?.ok_or_else(|| Exn::msg("Paths must be specified as an array"))?;
    if let [p] = &ps[..] {
        let path = path_list(p)?;
        if exists(&v, &path) {
            return delete(v, &path);
        }
    }
    delpaths(v, &ps)
}

fn g_path(cx: &Rc<Cx>, args: &[R], env: &Env, pv: Pv) -> Outs {
    let p = pv.p.bad();
    Box::new(paths_of(cx, &args[0], env, &pv.v).map(move |r| {
        r.map(|ks| Pv {
            v: list(ks),
            p: p.clone(),
        })
    }))
}

fn g_paths_all(cx: &Rc<Cx>, _args: &[R], _env: &Env, pv: Pv) -> Outs {
    let _ = cx;
    let start = Pv {
        v: pv.v.clone(),
        p: Pth::At(Default::default()),
    };
    let p = pv.p.bad();
    Box::new(recurse_children(start).filter_map(move |r| match r {
        Ok(Pv { p: Pth::At(l), .. }) => {
            let ks = l.to_vec();
            (!ks.is_empty()).then(|| {
                Ok(Pv {
                    v: list(ks),
                    p: p.clone(),
                })
            })
        }
        Ok(_) => None,
        Err(e) => Some(Err(e)),
    }))
}

/// `tostream`: the input as `[path, leaf]` and `[path]` events.
fn g_tostream(_: &Rc<Cx>, _: &[R], _: &Env, pv: Pv) -> Outs {
    let p = pv.p.bad();
    let mut events = crate::stream::Events::new(Vec::new(), pv.v);
    Box::new(std::iter::from_fn(move || match events.next() {
        Some(v) => Some(Ok(Pv { v, p: p.clone() })),
        None => events.error().map(Err),
    }))
}

// ---- generators and control ---------------------------------------------

fn g_empty(_: &Rc<Cx>, _: &[R], _: &Env, _: Pv) -> Outs {
    none()
}

fn g_error0(_: &Rc<Cx>, _: &[R], _: &Env, pv: Pv) -> Outs {
    one(Err(Exn::Err(pv.v)))
}

fn g_not(_: &Rc<Cx>, _: &[R], _: &Env, pv: Pv) -> Outs {
    let v = Value::Bool(!truthy(&pv.v));
    one(Ok(pv.derived(v)))
}

fn g_recurse0(_: &Rc<Cx>, _: &[R], _: &Env, pv: Pv) -> Outs {
    recurse_children(pv)
}

fn g_limit(cx: &Rc<Cx>, args: &[R], env: &Env, pv: Pv) -> Outs {
    let (cx2, f, env2) = (cx.clone(), args[1].clone(), env.clone());
    let plain = pv.plain();
    let mut own = Own::new(pv, &args[0], env);
    each(cx, &args[0], env, plain, move |n| {
        let n = match count(&n.v, "limit") {
            Ok(n) => n,
            Err(e) => return one(Err(e)),
        };
        if n > 0.0 {
            Box::new(run(&cx2, &f, &env2, own.get()).take(n.ceil() as usize))
        } else {
            none()
        }
    })
}

/// The count of `limit` and `skip`: a number that is not negative.
fn count(n: &Value, who: &str) -> Res<f64> {
    match as_f64(n) {
        Some(f) if f >= 0.0 => Ok(f),
        None if cmp(n, &num(0.0)).is_gt() => crate::val::sub(n, &num(1.0)).map(|_| 0.0),
        _ => Err(Exn::msg(format!("{who} doesn't support negative count"))),
    }
}

/// `skip(n; g)`: the outputs of `g` after its first `n`.
fn g_skip(cx: &Rc<Cx>, args: &[R], env: &Env, pv: Pv) -> Outs {
    let (cx2, f, env2) = (cx.clone(), args[1].clone(), env.clone());
    let plain = pv.plain();
    let mut own = Own::new(pv, &args[0], env);
    each(cx, &args[0], env, plain, move |n| {
        let mut left = match count(&n.v, "skip") {
            Ok(n) => n.floor(),
            Err(e) => return one(Err(e)),
        };
        // an error among the skipped outputs still counts
        Box::new(run(&cx2, &f, &env2, own.get()).filter(move |r| {
            let skip = r.is_ok() && left > 0.0;
            left -= 1.0;
            !skip
        }))
    })
}

/// `last(g)`: the last output, and none when `g` has none.
fn g_last(cx: &Rc<Cx>, args: &[R], env: &Env, pv: Pv) -> Outs {
    let mut last = None;
    for r in run(cx, &args[0], env, pv) {
        let stop = r.is_err();
        last = Some(r);
        if stop {
            break;
        }
    }
    last.map_or_else(none, one)
}

/// `first(g)`: the first output, after which `g` is not run any further.
fn g_first(cx: &Rc<Cx>, args: &[R], env: &Env, pv: Pv) -> Outs {
    let r = run(cx, &args[0], env, pv).next();
    r.map_or_else(none, one)
}

/// `range/3` on values that are not all numbers, as jq defines it:
/// `if $by > 0 then $from | while(. < $upto; . + $by) elif $by < 0 then
/// $from | while(. > $upto; . + $by) else empty end`.
fn range_any(f: Value, t: Value, b: Value, p: Pth) -> Outs {
    use std::cmp::Ordering::{Greater, Less};
    let dir = cmp(&b, &num(0.0));
    let mut x = Some(Ok(f));
    Box::new(std::iter::from_fn(move || {
        let cur = match x.take()? {
            Ok(v) => v,
            Err(e) => return Some(Err(e)),
        };
        let go = match dir {
            Greater => cmp(&cur, &t) == Less,
            Less => cmp(&cur, &t) == Greater,
            _ => false,
        };
        if !go {
            return None;
        }
        x = Some(add(&cur, &b));
        Some(Ok(Pv {
            v: cur,
            p: p.clone(),
        }))
    }))
}

fn g_range(cx: &Rc<Cx>, args: &[R], env: &Env, pv: Pv) -> Outs {
    // `$from` outermost, then `$upto`, then `$by` (jq's `def range($from; $upto; $by)`)
    let p = pv.p.bad();
    let v = pv.v;
    let (cx2, upto, by, env2) = (
        cx.clone(),
        args[1].clone(),
        args.get(2).cloned(),
        env.clone(),
    );
    each(cx, &args[0], env, Pv::val(v.clone()), move |from| {
        let (cx3, by, env3, v2, p) = (cx2.clone(), by.clone(), env2.clone(), v.clone(), p.clone());
        each(&cx2, &upto, &env2, Pv::val(v.clone()), move |upto| {
            let (from, p) = (from.v.clone(), p.clone());
            match &by {
                None => range_of(from, upto.v, None, p),
                Some(by) => each(&cx3, by, &env3, Pv::val(v2.clone()), move |by| {
                    range_of(from.clone(), upto.v.clone(), Some(by.v), p.clone())
                }),
            }
        })
    })
}

/// `range(f; t; b)` of values.
fn range_of(f: Value, t: Value, b: Option<Value>, p: Pth) -> Outs {
    let step = b.as_ref().map_or(Some(1.0), as_f64);
    let (Some(mut x), Some(t), Some(b)) = (as_f64(&f), as_f64(&t), step) else {
        return match b {
            None => one(Err(Exn::msg("Range bounds must be numeric"))),
            Some(b) => range_any(f, t, b, p),
        };
    };
    Box::new(std::iter::from_fn(move || {
        let go = if b > 0.0 {
            x < t
        } else if b < 0.0 {
            x > t
        } else {
            false
        };
        if !go {
            return None;
        }
        let r = x;
        x += b;
        Some(Ok(Pv {
            v: num(r),
            p: p.clone(),
        }))
    }))
}

/// `repeat(f)`: `def _repeat: f, _repeat;` -- `f` again and again on the same input.
fn g_repeat(cx: &Rc<Cx>, args: &[R], env: &Env, pv: Pv) -> Outs {
    let (cx, f, env) = (cx.clone(), args[0].clone(), env.clone());
    let mut cur = run(&cx, &f, &env, pv.clone());
    Box::new(std::iter::from_fn(move || loop {
        match cur.next() {
            Some(r) => return Some(r),
            None => cur = run(&cx, &f, &env, pv.clone()),
        }
    }))
}

enum Work {
    /// Values to test.
    Process(Outs),
    /// A value and the outputs of its test.
    Tested(Outs, Pv),
    Emit(Pv),
    Step(Pv),
}

/// `while`/`until` without deep recursion: each value's condition outputs
/// decide, in order, whether it is emitted and whether `update` continues.
fn guarded(cx: &Rc<Cx>, args: &[R], env: &Env, pv: Pv, is_while: bool) -> Outs {
    let (cx, c, u, env) = (cx.clone(), args[0].clone(), args[1].clone(), env.clone());
    let mut stack: Vec<Work> = vec![Work::Process(one(Ok(pv)))];
    Box::new(std::iter::from_fn(move || loop {
        match stack.pop()? {
            Work::Emit(x) => return Some(Ok(x)),
            Work::Step(x) => {
                let mut it = run(&cx, &u, &env, x);
                if u.single(&env) {
                    // keep nothing of the finished step
                    it = it.next().map_or_else(none, one);
                }
                stack.push(Work::Process(it));
            }
            Work::Process(mut it) => match it.next() {
                None => {}
                Some(Err(e)) => return Some(Err(e)),
                Some(Ok(x)) => {
                    if !u.single(&env) {
                        stack.push(Work::Process(it));
                    }
                    let tests = run(&cx, &c, &env, x.plain());
                    stack.push(Work::Tested(tests, x));
                }
            },
            Work::Tested(mut tests, x) => {
                let yes = match tests.next() {
                    None => continue,
                    Some(Err(e)) => return Some(Err(e)),
                    Some(Ok(t)) => truthy(&t.v),
                };
                let x = if c.single(&env) {
                    drop(tests);
                    x
                } else {
                    stack.push(Work::Tested(tests, x.clone()));
                    x
                };
                match (is_while, yes) {
                    (true, true) => {
                        stack.push(Work::Step(x.clone()));
                        stack.push(Work::Emit(x));
                    }
                    (true, false) => {}
                    (false, true) => stack.push(Work::Emit(x)),
                    (false, false) => stack.push(Work::Step(x)),
                }
            }
        }
    }))
}

fn g_while(cx: &Rc<Cx>, args: &[R], env: &Env, pv: Pv) -> Outs {
    guarded(cx, args, env, pv, true)
}

fn g_until(cx: &Rc<Cx>, args: &[R], env: &Env, pv: Pv) -> Outs {
    guarded(cx, args, env, pv, false)
}

fn g_input(cx: &Rc<Cx>, _: &[R], _: &Env, _pv: Pv) -> Outs {
    match cx.next_input() {
        Some(Ok(v)) => one(Ok(Pv::val(v))),
        Some(Err(e)) => one(Err(Exn::msg(e))),
        None => one(Err(Exn::msg("No more inputs"))),
    }
}

fn g_inputs(cx: &Rc<Cx>, _: &[R], _: &Env, _pv: Pv) -> Outs {
    let cx = cx.clone();
    Box::new(std::iter::from_fn(move || {
        cx.next_input().map(|r| r.map(Pv::val).map_err(Exn::msg))
    }))
}

fn g_debug(cx: &Rc<Cx>, _: &[R], _: &Env, pv: Pv) -> Outs {
    let line = format!("[\"DEBUG:\",{}]\n", dump_compact(&pv.v));
    let _ = cx.stderr.borrow_mut().write_all(line.as_bytes());
    one(Ok(pv))
}

fn g_stderr(cx: &Rc<Cx>, _: &[R], _: &Env, pv: Pv) -> Outs {
    let _ = cx
        .stderr
        .borrow_mut()
        .write_all(dump_compact(&pv.v).as_bytes());
    one(Ok(pv))
}

/// `input_line_number`: the lines of the current input read so far.
fn g_input_line_number(cx: &Rc<Cx>, _: &[R], _: &Env, pv: Pv) -> Outs {
    one(Ok(pv.derived(num(cx.line_number.get() as f64))))
}

fn g_input_filename(cx: &Rc<Cx>, _: &[R], _: &Env, pv: Pv) -> Outs {
    let v = match cx.filename.borrow().as_ref() {
        Some(f) => Value::string(f),
        None => Value::Null,
    };
    one(Ok(pv.derived(v)))
}

fn g_input_format(cx: &Rc<Cx>, _: &[R], _: &Env, pv: Pv) -> Outs {
    let v = Value::string(cx.input_format.borrow().as_str());
    one(Ok(pv.derived(v)))
}

fn g_halt(_: &Rc<Cx>, _: &[R], _: &Env, _: Pv) -> Outs {
    one(Err(Exn::Halt(0, None)))
}

fn g_halt_error(cx: &Rc<Cx>, args: &[R], env: &Env, pv: Pv) -> Outs {
    let code = run(cx, &args[0], env, pv.plain()).next();
    match code {
        None => none(),
        Some(Err(e)) => one(Err(e)),
        Some(Ok(Pv {
            v: Value::Number(n),
            ..
        })) => one(Err(Exn::Halt(n.as_f64() as i32, Some(pv.v)))),
        _ => one(Err(Exn::msg(format!(
            "{} halt_error/1: number required",
            desc(&pv.v)
        )))),
    }
}

fn g_sort_by_impl(cx: &Rc<Cx>, args: &[R], env: &Env, pv: Pv) -> Outs {
    by_impl(cx, args, env, pv, |pairs| {
        Ok(list(pairs.into_iter().map(|(_, v)| v).collect()))
    })
}

fn g_group_by_impl(cx: &Rc<Cx>, args: &[R], env: &Env, pv: Pv) -> Outs {
    by_impl(cx, args, env, pv, |pairs| {
        let mut groups: Vec<Value> = Vec::new();
        let mut cur: Vec<Value> = Vec::new();
        let mut last: Option<Value> = None;
        for (k, v) in pairs {
            if let Some(l) = &last {
                if cmp(l, &k) != std::cmp::Ordering::Equal {
                    groups.push(list(std::mem::take(&mut cur)));
                }
            }
            cur.push(v);
            last = Some(k);
        }
        if !cur.is_empty() {
            groups.push(list(cur));
        }
        Ok(list(groups))
    })
}

fn g_min_by_impl(cx: &Rc<Cx>, args: &[R], env: &Env, pv: Pv) -> Outs {
    minmax_impl(cx, args, env, pv, false)
}

fn g_max_by_impl(cx: &Rc<Cx>, args: &[R], env: &Env, pv: Pv) -> Outs {
    minmax_impl(cx, args, env, pv, true)
}

/// The (key, item) pairs of `_X_by_impl(map([f]))`. The keys are computed
/// first, as in jq, so a string input fails in `map`; an object input, whose
/// values `map` takes, fails here with jq's message (`what`: "sorted" or
/// "iterated over").
fn keyed(cx: &Rc<Cx>, args: &[R], env: &Env, pv: &Pv, what: &str) -> Res<Vec<(Value, Value)>> {
    let ks = collect(cx, &args[0], env, pv.v.clone())?;
    let Some(xs) = try_items(&pv.v)? else {
        let k = ks.first().cloned().unwrap_or(Value::Null);
        return Err(Exn::msg(if what == "sorted" {
            format!(
                "{} and {} cannot be sorted, as they are not both arrays",
                desc(&pv.v),
                desc(&k)
            )
        } else {
            format!("{} and {} cannot be iterated over", desc(&pv.v), desc(&k))
        }));
    };
    let Some(k) = ks.first().map(try_items).transpose()?.flatten() else {
        return Err(Exn::msg("internal: _by_impl keys"));
    };
    if k.len() != xs.len() {
        return Err(Exn::msg("internal: _by_impl key count"));
    }
    Ok(k.iter().cloned().zip(xs.iter().cloned()).collect())
}

fn by_impl(cx: &Rc<Cx>, args: &[R], env: &Env, pv: Pv, f: fn(Vec<(Value, Value)>) -> Res) -> Outs {
    let r = keyed(cx, args, env, &pv, "sorted").and_then(|mut pairs| {
        pairs.sort_by(|a, b| cmp(&a.0, &b.0));
        f(pairs)
    });
    one(r.map(|v| pv.derived(v)))
}

fn minmax_impl(cx: &Rc<Cx>, args: &[R], env: &Env, pv: Pv, max: bool) -> Outs {
    let r = keyed(cx, args, env, &pv, "iterated over").map(|pairs| {
        let mut best: Option<(Value, Value)> = None;
        for (k, v) in pairs {
            let take = match &best {
                None => true,
                Some((bk, _)) => {
                    let o = cmp(&k, bk);
                    if max {
                        o != std::cmp::Ordering::Less
                    } else {
                        o == std::cmp::Ordering::Less
                    }
                }
            };
            if take {
                best = Some((k, v));
            }
        }
        best.map(|b| b.1).unwrap_or(Value::Null)
    });
    one(r.map(|v| pv.derived(v)))
}

use std::io::Write;

fn g_builtins(_: &Rc<Cx>, _: &[R], _: &Env, pv: Pv) -> Outs {
    // natives, std.jq's definitions, and env (which the compiler provides)
    let mut names: Vec<String> = NATIVES
        .iter()
        .filter(|(n, _, _)| !n.starts_with(['_', '$']))
        .map(|(n, a, _)| format!("{n}/{a}"))
        .collect();
    if let Ok(m) = crate::parse::parse(STD_JQ) {
        for d in m.defs {
            if !d.name.starts_with('_') {
                names.push(format!("{}/{}", d.name, d.params.len()));
            }
        }
    }
    names.push("env/0".into());
    names.sort();
    names.dedup();
    one(Ok(pv.derived(list(
        names.into_iter().map(Value::string).collect(),
    ))))
}

/// IEEE 754 remainder (C's `remainder`, `drem`): x - n y with n the nearest
/// integer to x / y, ties to even; computed from the exact `fmod`.
fn ieee_remainder(x: f64, y: f64) -> f64 {
    if y == 0.0 || x.is_infinite() || x.is_nan() || y.is_nan() {
        return f64::NAN;
    }
    if y.is_infinite() {
        return x;
    }
    let r = x % y;
    let (ar, ay) = (r.abs(), y.abs());
    let odd = ((x - r) / y).abs() % 2.0 == 1.0;
    if 2.0 * ar > ay || (2.0 * ar == ay && odd) {
        r - ay.copysign(r)
    } else {
        r
    }
}

/// `format($name)`: the input in the named @format, as `@name` gives it.
fn f_format(v: &Value, name: &Value) -> Res {
    match str_of(name) {
        Some(n) => format(&n, v),
        None => Err(Exn::msg(format!("{} is not a valid format", desc(name)))),
    }
}

/// `get_jq_origin`: the directory of the njq executable.
fn f_get_jq_origin(_: &Value) -> Res {
    Ok(std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|d| Value::string(d.to_string_lossy())))
        .unwrap_or(Value::Null))
}

/// `get_prog_origin`: the directory of the program file, else the current one.
fn g_get_prog_origin(cx: &Rc<Cx>, _: &[R], _: &Env, pv: Pv) -> Outs {
    let v = match cx.prog_origin.borrow().as_ref() {
        Some(d) => Value::string(d),
        None => std::env::current_dir()
            .map(|d| Value::string(d.to_string_lossy()))
            .unwrap_or(Value::Null),
    };
    one(Ok(pv.derived(v)))
}

/// `modulemeta`: a module's metadata, dependencies and definitions.
fn g_modulemeta(cx: &Rc<Cx>, _: &[R], _: &Env, pv: Pv) -> Outs {
    let r = (|| -> Res {
        let Some(name) = str_of(&pv.v) else {
            return Err(Exn::msg("modulemeta input module name must be a string"));
        };
        let dirs = cx.lib_paths.borrow().clone();
        let path = crate::eval::find_module(&dirs, &name, "jq")
            .ok_or_else(|| Exn::msg(format!("module not found: {name}")))?;
        let src = std::fs::read_to_string(&path).map_err(|e| Exn::msg(e.to_string()))?;
        let m = crate::parse::parse(&src).map_err(|e| Exn::msg(e.to_string()))?;
        let mut out = match m.meta.as_ref().and_then(crate::eval::const_value) {
            Some(Value::Object(o)) => o.as_ref().clone(),
            _ => Members::new(),
        };
        let mut deps = Vec::new();
        for imp in &m.imports {
            let mut d = match imp.meta.as_ref().and_then(crate::eval::const_value) {
                Some(Value::Object(o)) => o.as_ref().clone(),
                _ => Members::new(),
            };
            let alias = imp.alias.clone().unwrap_or_default();
            let is_data = alias.starts_with('$');
            if imp.alias.is_some() {
                obj_set(&mut d, b"as", s(alias.trim_start_matches('$')));
            }
            obj_set(&mut d, b"is_data", Value::Bool(is_data));
            obj_set(&mut d, b"relpath", s(&imp.path));
            deps.push(Value::Object(Arc::new(d)));
        }
        obj_set(&mut out, b"deps", list(deps));
        let defs = m
            .defs
            .iter()
            .map(|d| s(&format!("{}/{}", d.name, d.params.len())))
            .collect();
        obj_set(&mut out, b"defs", list(defs));
        Ok(Value::Object(Arc::new(out)))
    })();
    one(r.map(|v| pv.derived(v)))
}

fn g_add0(_: &Rc<Cx>, _: &[R], _: &Env, pv: Pv) -> Outs {
    let r = match &pv.v {
        Value::Nd(a) => crate::nd::sum(a),
        Value::Object(m) => add_all(m.iter().map(|(_, v)| v)),
        v => match try_items(v) {
            Ok(Some(xs)) => add_all(xs.iter()),
            Err(e) => Err(e),
            Ok(None) => Err(Exn::msg(format!("Cannot iterate over {}", desc(v)))),
        },
    };
    one(r.map(|v| pv.derived(v)))
}

/// The sum of values, left to right. Runs of arrays, strings or objects are
/// joined into one buffer, not copied once per term (`add` of many arrays
/// would otherwise take quadratic time).
fn add_all<'a>(xs: impl Iterator<Item = &'a Value>) -> Res {
    enum Acc {
        V(Value),
        A(Vec<Value>),
        S(Vec<u8>),
        O(Members),
    }
    let done = |acc: Acc| match acc {
        Acc::V(v) => v,
        Acc::A(a) => list(a),
        Acc::S(s) => Value::string_bytes(&s),
        Acc::O(m) => Value::Object(Arc::new(m)),
    };
    let mut acc = Acc::V(Value::Null);
    for x in xs {
        acc = match (acc, x) {
            (acc, Value::Null) => acc,
            (Acc::A(mut a), x) if matches!(x, Value::Array(_) | Value::Nd(_)) => {
                a.extend(try_items(x)?.unwrap_or_default().iter().cloned());
                Acc::A(a)
            }
            (Acc::S(mut b), Value::String(s)) => {
                b.extend_from_slice(s);
                Acc::S(b)
            }
            (Acc::O(mut m), Value::Object(y)) => {
                for (k, v) in y.iter() {
                    m.insert(k.clone(), v.clone());
                }
                Acc::O(m)
            }
            (Acc::V(Value::Null), Value::Object(y)) => Acc::O(y.as_ref().clone()),
            (Acc::V(Value::Null), Value::Array(r)) => Acc::A(r.items.to_vec()),
            (Acc::V(Value::Null), Value::String(s)) => Acc::S(s.to_vec()),
            (acc, x) => Acc::V(add(&done(acc), x)?),
        };
    }
    Ok(done(acc))
}

/// `map(f)` of an N-D array: `[.[] | f]`, packed back into an N-D array
/// when the results are numbers (or arrays) of one shape.
fn g_map_nd(cx: &Rc<Cx>, args: &[R], env: &Env, pv: Pv) -> Outs {
    let r = (|| {
        let Value::Nd(a) = &pv.v else {
            let mut outs = Vec::new();
            for x in try_items(&pv.v)?.unwrap_or_default().iter() {
                outs.extend(collect(cx, &args[0], env, x.clone())?);
            }
            return Ok(list(outs));
        };
        let mut outs = Vec::new();
        for x in try_nd_items(a)? {
            outs.extend(collect(cx, &args[0], env, x)?);
        }
        Ok(crate::nd::pack_any(a, outs))
    })();
    one(r.map(|v| pv.derived(v)))
}

/// `tolist`: every N-D array, wherever it is, as nested plain arrays.
fn f_tolist(v: &Value) -> Res {
    crate::eval::deep_res(|| {
        Ok(match v {
            Value::Nd(a) => try_nd_to_list(a)?,
            Value::Array(r) => list_like(v, r.items.iter().map(f_tolist).collect::<Res<_>>()?),
            Value::Object(m) => Value::map(
                m.iter()
                    .map(|(k, x)| Ok((k.clone(), f_tolist(x)?)))
                    .collect::<Res<_>>()?,
            ),
            _ => v.clone(),
        })
    })
}

/// `_flatten(d)`: nested arrays spliced in, down to depth `d` (all when
/// negative); an N-D array is reshaped.
fn f_flatten(v: &Value, d: &Value) -> Res {
    let depth = as_f64(d).ok_or_else(|| Exn::msg("flatten depth must be a number"))?;
    if let Value::Nd(a) = v {
        return crate::nd::flatten(a, depth);
    }
    fn into(xs: &[Value], depth: f64, out: &mut Vec<Value>) -> Res<()> {
        crate::deep(|| {
            for x in xs {
                match x {
                    Value::Array(_) | Value::Nd(_) if depth != 0.0 => {
                        into(&try_items(x)?.unwrap_or_default(), depth - 1.0, out)?
                    }
                    _ => out.push(x.clone()),
                }
            }
            Ok(())
        })
    }
    let xs: Vec<Value> = match v {
        Value::Object(m) => m.iter().map(|(_, x)| x.clone()).collect(),
        _ => match try_items(v)? {
            Some(xs) => xs.to_vec(),
            None => return Err(Exn::msg(format!("Cannot iterate over {}", desc(v)))),
        },
    };
    let mut out = Vec::new();
    into(&xs, depth, &mut out)?;
    Ok(list(out))
}

// ---- value builtins -------------------------------------------------------

fn f_length(v: &Value) -> Res {
    length(v)
}

fn f_utf8bytelength(v: &Value) -> Res {
    match v {
        Value::String(b) => Ok(num(b.len() as f64)),
        _ => Err(Exn::msg(format!(
            "{} only strings have UTF-8 byte length",
            desc(v)
        ))),
    }
}

/// `to_entries`: [{key, value}] for an object's members or an array's
/// elements, as jq's `[keys_unsorted[] as $k | {key: $k, value: .[$k]}]`.
fn f_to_entries(v: &Value) -> Res {
    let entry = |k: Value, x: Value| Value::map(vec![("key", k), ("value", x)]);
    match v {
        Value::Object(m) => Ok(list(
            m.iter()
                .map(|(k, x)| entry(Value::string_bytes(k.as_bytes()), x.clone()))
                .collect(),
        )),
        Value::Array(_) | Value::Nd(_) => Ok(list(
            try_items(v)?
                .unwrap()
                .iter()
                .enumerate()
                .map(|(i, x)| entry(num(i as f64), x.clone()))
                .collect(),
        )),
        _ => f_keys_unsorted(v),
    }
}

fn f_keys(v: &Value) -> Res {
    keys(v, true)
}

fn f_keys_unsorted(v: &Value) -> Res {
    keys(v, false)
}

fn f_has(v: &Value, k: &Value) -> Res {
    has(v, k).map(Value::Bool)
}

fn f_contains(v: &Value, b: &Value) -> Res {
    if type_name(v) != type_name(b) {
        return Err(Exn::msg(format!(
            "{} and {} cannot have their containment checked",
            desc(v),
            desc(b)
        )));
    }
    contains(v, b).map(Value::Bool)
}

fn f_type(v: &Value) -> Res {
    Ok(s(type_name(v)))
}

/// `tostring`
pub fn tostring(v: &Value) -> String {
    match v {
        Value::String(b) => String::from_utf8_lossy(b).into_owned(),
        _ => dump_compact(v),
    }
}

/// `tostring`, with the errors of [`crate::fmt::try_dump_into`].
pub(crate) fn try_tostring(v: &Value) -> Res<String> {
    match v {
        Value::String(_) => Ok(tostring(v)),
        _ => try_dump_compact(v),
    }
}

fn f_tostring(v: &Value) -> Res {
    match v {
        Value::String(_) => Ok(v.clone()),
        _ => try_dump_compact(v).map(Value::string),
    }
}

fn f_tojson(v: &Value) -> Res {
    try_dump_compact(v).map(Value::string)
}

/// How njq reads JSON text: whole numbers stay exact integers (beyond 64
/// bits as big numbers), as jq 1.7 keeps number literals.
pub fn json_read_options() -> jdai::json::JsonReadOptions {
    jdai::json::JsonReadOptions {
        allow_nan: true,
        nan_literals: true,
        // whole numbers read as doubles (jq's numbers), exact as 64-bit
        // integers beyond 2^53, and as big numbers beyond 64 bits
        big_integers: true,
        big_literals: true,
        decimal_literals: true,
        // jq 1.8's limit
        max_depth: 10_000,
        // of members with one name, jq keeps the last
        last_duplicate: true,
        ..Default::default()
    }
}

/// Parse JSON text as jq's `fromjson` does (NaN/Infinity literals allowed).
pub fn parse_json_text(t: &str) -> Result<Value, String> {
    let o = json_read_options();
    let tt = t.trim();
    if tt == "nan" || tt == "-nan" {
        return Ok(num(f64::NAN));
    }
    let b = t.strip_prefix('\u{feff}').unwrap_or(t).as_bytes();
    // one value: parse_bytes() would give several as a list
    let blank = |b: &[u8]| {
        b.iter()
            .position(|c| !b" \t\r\n".contains(c))
            .unwrap_or(b.len())
    };
    let (v, end) = jdai::json::parse_one_at(b, b.len(), blank(b), &o).map_err(|e| e.to_string())?;
    let end = end + blank(&b[end..]);
    if end < b.len() {
        return Err(format!("Unexpected extra JSON values at byte {end}"));
    }
    Ok(v)
}

fn f_fromjson(v: &Value) -> Res {
    let Some(t) = str_of(v) else {
        return Err(Exn::msg(format!("{} only strings can be parsed", desc(v))));
    };
    parse_json_text(&t).map_err(|e| Exn::msg(format!("{e} (while parsing '{t}')")))
}

fn f_tonumber(v: &Value) -> Res {
    match v {
        Value::Number(_) | Value::BigNum(_) => Ok(v.clone()),
        Value::String(b) => {
            // digits, or a name in any case (`nan`, `-Infinity`), with no white
            // space around them: jq 1.8 refuses it
            let t = String::from_utf8_lossy(b);
            match t.parse::<f64>() {
                Ok(f) if t.bytes().any(|c| c.is_ascii_digit()) && f.is_finite() => {
                    // a literal is spelled without its plus sign
                    Ok(crate::parse::number_literal(
                        t.strip_prefix('+').unwrap_or(&t),
                    ))
                }
                Ok(f) => Ok(num(f)),
                Err(_) => Err(Exn::msg(format!(
                    "{} cannot be parsed as a number",
                    desc(v)
                ))),
            }
        }
        _ => Err(Exn::msg(format!(
            "{} cannot be parsed as a number",
            desc(v)
        ))),
    }
}

fn f_toboolean(v: &Value) -> Res {
    match v {
        Value::Bool(_) => Ok(v.clone()),
        Value::String(b) if &b[..] == b"true" => Ok(Value::Bool(true)),
        Value::String(b) if &b[..] == b"false" => Ok(Value::Bool(false)),
        _ => Err(Exn::msg(format!(
            "{} cannot be parsed as a boolean",
            desc(v)
        ))),
    }
}

/// `bsearch(x)` in a sorted array: the index of `x`, or `-1 - i` with `i` the
/// place to insert it.
fn f_bsearch(v: &Value, x: &Value) -> Res {
    let (Value::Array(_) | Value::Nd(_), Some(n)) = (v, arr_len(v)) else {
        return Err(Exn::msg(format!("{} cannot be searched from", desc(v))));
    };
    let (mut lo, mut hi) = (0, n);
    while lo < hi {
        let mid = lo + (hi - lo) / 2;
        match cmp(x, &index(v, &num(mid as f64))?) {
            std::cmp::Ordering::Equal => return Ok(num(mid as f64)),
            std::cmp::Ordering::Less => hi = mid,
            std::cmp::Ordering::Greater => lo = mid + 1,
        }
    }
    Ok(num(-1.0 - lo as f64))
}

fn f_ascii_downcase(v: &Value) -> Res {
    match v {
        Value::String(b) => Ok(Value::string_bytes(b.to_ascii_lowercase())),
        _ => Err(Exn::msg("explode input must be a string")),
    }
}

fn f_ascii_upcase(v: &Value) -> Res {
    match v {
        Value::String(b) => Ok(Value::string_bytes(b.to_ascii_uppercase())),
        _ => Err(Exn::msg("explode input must be a string")),
    }
}

fn f_explode(v: &Value) -> Res {
    match str_of(v) {
        Some(t) => Ok(list(t.chars().map(|c| num(c as u32 as f64)).collect())),
        None => Err(Exn::msg("explode input must be a string")),
    }
}

fn f_implode(v: &Value) -> Res {
    let Some(xs) = try_items(v)? else {
        return Err(Exn::msg("implode input must be an array"));
    };
    let mut out = String::new();
    for x in xs.iter() {
        let f = match as_f64(x) {
            Some(f) if !f.is_nan() => f,
            _ => {
                return Err(Exn::msg(format!(
                    "{} can't be imploded, unicode codepoint needs to be numeric",
                    desc(x)
                )))
            }
        };
        let c = if (0.0..=1114111.0).contains(&f) {
            char::from_u32(f as u32).unwrap_or('\u{FFFD}')
        } else {
            '\u{FFFD}'
        };
        out.push(c);
    }
    Ok(Value::string(out))
}

fn f_ltrimstr(v: &Value, p: &Value) -> Res {
    match (v, p) {
        (Value::String(a), Value::String(b)) => Ok(match a.strip_prefix(&b[..]) {
            Some(t) if !b.is_empty() => Value::string_bytes(t),
            _ => v.clone(),
        }),
        _ => f_startswith(v, p),
    }
}

fn f_rtrimstr(v: &Value, p: &Value) -> Res {
    match (v, p) {
        (Value::String(a), Value::String(b)) => Ok(match a.strip_suffix(&b[..]) {
            Some(t) if !b.is_empty() => Value::string_bytes(t),
            _ => v.clone(),
        }),
        _ => f_endswith(v, p),
    }
}

fn f_startswith(v: &Value, p: &Value) -> Res {
    match (v, p) {
        (Value::String(a), Value::String(b)) => Ok(Value::Bool(a.starts_with(b))),
        _ => Err(Exn::msg("startswith() requires string inputs")),
    }
}

fn f_endswith(v: &Value, p: &Value) -> Res {
    match (v, p) {
        (Value::String(a), Value::String(b)) => Ok(Value::Bool(a.ends_with(b))),
        _ => Err(Exn::msg("endswith() requires string inputs")),
    }
}

fn trim_with(v: &Value, l: bool, r: bool) -> Res {
    match str_of(v) {
        Some(t) => {
            let mut x: &str = &t;
            if l {
                x = x.trim_start();
            }
            if r {
                x = x.trim_end();
            }
            Ok(Value::string(x))
        }
        None => Err(Exn::msg("trim input must be a string")),
    }
}

fn f_trim(v: &Value) -> Res {
    trim_with(v, true, true)
}

fn f_ltrim(v: &Value) -> Res {
    trim_with(v, true, false)
}

fn f_rtrim(v: &Value) -> Res {
    trim_with(v, false, true)
}

fn f_split1(v: &Value, sep: &Value) -> Res {
    match (v, sep) {
        (Value::String(a), Value::String(b)) => Ok(split_str(a, b)),
        _ => Err(Exn::msg("split input and separator must be strings")),
    }
}

/// `join($x)` of a list of strings, numbers, booleans and nulls by a string;
/// null for anything else, which `join` then does (or fails on) as jq defines it.
fn f_join(v: &Value, sep: &Value) -> Res {
    let (Value::Array(r), Value::String(sep)) = (v, sep) else {
        return Ok(Value::Null);
    };
    let mut out: Vec<u8> = Vec::new();
    for (i, x) in r.items.iter().enumerate() {
        if i > 0 {
            out.extend_from_slice(sep);
        }
        match x {
            Value::Null => {}
            Value::String(s) => out.extend_from_slice(s),
            Value::Bool(_) | Value::Number(_) | Value::BigNum(_) => {
                out.extend_from_slice(tostring(x).as_bytes())
            }
            _ => return Ok(Value::Null),
        }
    }
    Ok(Value::string_bytes(out))
}

/// `from_entries` of a list of objects with string keys; null for anything
/// else, which `from_entries` then does (or fails on) as jq defines it.
fn f_from_entries(v: &Value) -> Res {
    let Value::Array(r) = v else {
        return Ok(Value::Null);
    };
    let mut out = Members::with_capacity(r.items.len());
    for e in r.items.iter() {
        let Value::Object(e) = e else {
            return Ok(Value::Null);
        };
        let key = [&b"key"[..], b"Key", b"name", b"Name"]
            .iter()
            .find_map(|k| obj_get(e, k).filter(|k| truthy(k)));
        let Some(Value::String(key)) = key else {
            return Ok(Value::Null);
        };
        let value = obj_get(e, b"value").or_else(|| obj_get(e, b"Value"));
        obj_set(&mut out, key, value.cloned().unwrap_or(Value::Null));
    }
    Ok(Value::Object(Arc::new(out)))
}

/// `_rows`: the input, or an error for an array of too many empty rows, before
/// a definition takes them one by one.
fn f_rows(v: &Value) -> Res {
    if let Value::Nd(a) = v {
        check_rows(a)?;
    }
    Ok(v.clone())
}

/// `_gaps($matches)`: the text before each match, from the end of the one
/// before, and the text after the last. In one pass over the text.
fn f_gaps(v: &Value, ms: &Value) -> Res {
    let (Some(text), Some(ms)) = (str_of(v), try_items(ms)?) else {
        return Err(Exn::msg("internal: _gaps"));
    };
    // a character offset and its byte offset, moved on (matches are in order)
    let mut at = (0, 0);
    let mut byte = |c: usize| {
        if c < at.0 {
            at = (0, 0);
        }
        let rest = &text[at.1..];
        let b = rest
            .char_indices()
            .nth(c - at.0)
            .map_or(rest.len(), |(b, _)| b);
        at = (c, at.1 + b);
        at.1
    };
    let mut out = Vec::with_capacity(ms.len() + 1);
    let mut prev = 0;
    for m in ms.iter() {
        let get = |k: &str| index(m, &s(k)).map(|n| as_f64(&n).unwrap_or(0.0) as usize);
        let (from, len) = (get("offset")?, get("length")?);
        let start = byte(prev);
        out.push(s(&text[start..byte(from.max(prev))]));
        prev = from + len;
    }
    out.push(s(&text[byte(prev)..]));
    Ok(list(out))
}

fn f_strindices(v: &Value, i: &Value) -> Res {
    let Some(a) = str_of(v) else {
        return Err(Exn::msg(format!(
            "{} cannot be searched, as it is not a string",
            desc(v)
        )));
    };
    let Some(b) = str_of(i) else {
        return Err(Exn::msg(format!("{} is not a string", desc(i))));
    };
    if b.is_empty() {
        return Ok(list(vec![]));
    }
    // offsets in characters (jq 1.8), counted on from one match to the next;
    // matches may overlap
    let ascii = a.is_ascii();
    let (mut at, mut chars) = (0, 0);
    let step = b.chars().next().map_or(1, char::len_utf8);
    let mut out = Vec::new();
    let mut from = 0;
    while let Some(k) = a[from..].find(&*b) {
        let k = from + k;
        chars += if ascii {
            k - at
        } else {
            a[at..k].chars().count()
        };
        at = k;
        out.push(num(chars as f64));
        from = k + step;
    }
    Ok(list(out))
}

fn f_sort(v: &Value) -> Res {
    match try_items(v)? {
        Some(xs) => {
            let mut xs = xs.into_owned();
            xs.sort_by(cmp);
            Ok(list(xs))
        }
        None => Err(Exn::msg(format!(
            "{} cannot be sorted, as it is not an array",
            desc(v)
        ))),
    }
}

fn f_unique(v: &Value) -> Res {
    match try_items(v)? {
        Some(xs) => {
            let mut xs = xs.into_owned();
            xs.sort_by(cmp);
            xs.dedup_by(|a, b| cmp(a, b) == std::cmp::Ordering::Equal);
            Ok(list(xs))
        }
        None => Err(Exn::msg(format!(
            "{} cannot be sorted, as it is not an array",
            desc(v)
        ))),
    }
}

fn f_min(v: &Value) -> Res {
    if let Value::Nd(a) = v {
        return crate::nd::minmax(a, false);
    }
    match try_items(v)? {
        Some(xs) => Ok(xs
            .iter()
            .fold(None::<&Value>, |m, x| match m {
                Some(m) if cmp(x, m) != std::cmp::Ordering::Less => Some(m),
                _ => Some(x),
            })
            .cloned()
            .unwrap_or(Value::Null)),
        None => Err(Exn::msg(format!(
            "{} and {} cannot be iterated over",
            desc(v),
            desc(v)
        ))),
    }
}

fn f_max(v: &Value) -> Res {
    if let Value::Nd(a) = v {
        return crate::nd::minmax(a, true);
    }
    match try_items(v)? {
        Some(xs) => Ok(xs
            .iter()
            .fold(None::<&Value>, |m, x| match m {
                Some(m) if cmp(x, m) == std::cmp::Ordering::Less => Some(m),
                _ => Some(x),
            })
            .cloned()
            .unwrap_or(Value::Null)),
        None => Err(Exn::msg(format!(
            "{} and {} cannot be iterated over",
            desc(v),
            desc(v)
        ))),
    }
}

fn f_infinite(_: &Value) -> Res {
    Ok(num(f64::INFINITY))
}

fn f_nan(_: &Value) -> Res {
    Ok(num(f64::NAN))
}

fn numarg(v: &Value, what: &str) -> Res<f64> {
    as_f64(v).ok_or_else(|| {
        Exn::msg(format!("{} number required", desc(v)).replace("number required", what))
    })
}

// jq 1.7.1: anything but a number is not infinite, not nan, not normal
fn f_isinfinite(v: &Value) -> Res {
    Ok(Value::Bool(as_f64(v).is_some_and(f64::is_infinite)))
}

fn f_isnan(v: &Value) -> Res {
    Ok(Value::Bool(as_f64(v).is_some_and(f64::is_nan)))
}

fn f_isnormal(v: &Value) -> Res {
    Ok(Value::Bool(as_f64(v).is_some_and(f64::is_normal)))
}

fn f_now(_: &Value) -> Res {
    let d = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0);
    Ok(num(d))
}

fn f_significand(v: &Value) -> Res {
    let x = numarg(v, "number required")?;
    if x == 0.0 || !x.is_finite() {
        return Ok(num(x));
    }
    let e = x.abs().log2().floor();
    Ok(num(x / 2f64.powf(e)))
}

fn f_logb(v: &Value) -> Res {
    let x = numarg(v, "number required")?;
    Ok(num(if x == 0.0 {
        f64::NEG_INFINITY
    } else {
        x.abs().log2().floor()
    }))
}

fn f_frexp(v: &Value) -> Res {
    let x = numarg(v, "number required")?;
    if x == 0.0 || !x.is_finite() {
        return Ok(list(vec![num(x), num(0.0)]));
    }
    let e = x.abs().log2().floor() + 1.0;
    Ok(list(vec![num(x / 2f64.powf(e)), num(e)]))
}

fn f_modf(v: &Value) -> Res {
    let x = numarg(v, "number required")?;
    Ok(list(vec![num(x.fract()), num(x.trunc())]))
}

/// The Lanczos series (g = 7, n = 9) for x >= 0.5: (a, t) with
/// Γ(x) = √(2π) · t^(x − ½) · e^(−t) · a.
fn lanczos(x: f64) -> (f64, f64) {
    const C: [f64; 9] = [
        0.999_999_999_999_809_9,
        676.520_368_121_885_1,
        -1_259.139_216_722_402_8,
        771.323_428_777_653_1,
        -176.615_029_162_140_6,
        12.507_343_278_686_905,
        -0.138_571_095_265_720_12,
        9.984_369_578_019_572e-6,
        1.505_632_735_149_311_6e-7,
    ];
    let x = x - 1.0;
    let mut a = C[0];
    for (i, c) in C.iter().enumerate().skip(1) {
        a += c / (x + i as f64);
    }
    (a, x + 7.5)
}

/// ln|Γ(x)|, as C's lgamma: exactly 0 at 1 and 2, +inf at the poles.
fn lgamma(x: f64) -> f64 {
    if x.is_nan() {
        return x;
    }
    if x.is_infinite() {
        return f64::INFINITY;
    }
    if x == 1.0 || x == 2.0 {
        return 0.0;
    }
    if x <= 0.0 && x.fract() == 0.0 {
        return f64::INFINITY;
    }
    if x < 0.5 {
        let pi = std::f64::consts::PI;
        return (pi / (pi * x).sin()).abs().ln() - lgamma(1.0 - x);
    }
    let (a, t) = lanczos(x);
    0.5 * (2.0 * std::f64::consts::PI).ln() + (x - 0.5) * t.ln() - t + a.ln()
}

/// Γ(x), as C's tgamma: factorials for whole x up to 171, nan at the
/// negative integers, ±inf at ±0.
fn tgamma(x: f64) -> f64 {
    if x == 0.0 {
        return if x.is_sign_negative() {
            f64::NEG_INFINITY
        } else {
            f64::INFINITY
        };
    }
    if x.is_nan() || x == f64::NEG_INFINITY || (x < 0.0 && x.fract() == 0.0) {
        return f64::NAN;
    }
    if x.fract() == 0.0 && x <= 171.0 {
        return factorials()[x as usize - 1];
    }
    if x > 171.7 {
        return f64::INFINITY;
    }
    let pi = std::f64::consts::PI;
    if x < 0.5 {
        return pi / ((pi * x).sin() * tgamma(1.0 - x));
    }
    let (a, t) = lanczos(x);
    // t^(x − ½) in two halves, so it does not overflow before e^(−t) scales it
    let h = t.powf((x - 0.5) / 2.0);
    (2.0 * pi).sqrt() * h * (h * (-t).exp()) * a
}

/// n! for n in 0..=170, each correctly rounded: computed exactly in base
/// 10^9 and read back through Rust's correctly rounded decimal parser.
fn factorials() -> &'static [f64; 171] {
    static T: std::sync::OnceLock<[f64; 171]> = std::sync::OnceLock::new();
    T.get_or_init(|| {
        let mut t = [1.0; 171];
        let mut big: Vec<u64> = vec![1]; // little-endian limbs of 10^9
        for (n, slot) in t.iter_mut().enumerate().skip(1) {
            let mut carry = 0u64;
            for limb in big.iter_mut() {
                let v = *limb * n as u64 + carry;
                *limb = v % 1_000_000_000;
                carry = v / 1_000_000_000;
            }
            while carry > 0 {
                big.push(carry % 1_000_000_000);
                carry /= 1_000_000_000;
            }
            let mut text = big.last().unwrap().to_string();
            for limb in big.iter().rev().skip(1) {
                text.push_str(&format!("{limb:09}"));
            }
            *slot = text.parse().unwrap_or(f64::INFINITY);
        }
        t
    })
}

/// `lgamma_r`: [ln|Γ(x)|, the sign of Γ(x)]
fn f_lgamma_r(v: &Value) -> Res {
    let x = numarg(v, "number required")?;
    let sign = if x < 0.0 && x.fract() != 0.0 && (x.floor() as i64) % 2 != 0 {
        -1.0
    } else {
        1.0
    };
    Ok(list(vec![num(lgamma(x)), num(sign)]))
}

macro_rules! math1 {
    ($($name:ident => $e:expr),* $(,)?) => {
        $(fn $name(v: &Value) -> Res {
            let x = numarg(v, "number required")?;
            let f: fn(f64) -> f64 = $e;
            Ok(num(f(x)))
        })*
    };
}

math1! {
    m_floor => f64::floor, m_ceil => f64::ceil, m_round => f64::round, m_sqrt => f64::sqrt,
    m_fabs => f64::abs, m_exp => f64::exp, m_exp2 => f64::exp2, m_exp10 => |x| 10f64.powf(x),
    m_log => f64::ln, m_log2 => f64::log2, m_log10 => f64::log10, m_log1p => f64::ln_1p,
    m_expm1 => f64::exp_m1, m_sin => f64::sin, m_cos => f64::cos, m_tan => f64::tan,
    m_asin => f64::asin, m_acos => f64::acos, m_atan => f64::atan, m_sinh => f64::sinh,
    m_cosh => f64::cosh, m_tanh => f64::tanh, m_asinh => f64::asinh, m_acosh => f64::acosh,
    m_atanh => f64::atanh, m_cbrt => f64::cbrt, m_trunc => f64::trunc,
    m_rint => |x| { let r = x.round(); if (x - x.trunc()).abs() == 0.5 { 2.0 * (x / 2.0).round() } else { r } },
    m_lgamma => lgamma, m_tgamma => tgamma,
    m_erf => crate::special::erf, m_erfc => crate::special::erfc,
    m_j0 => crate::special::j0, m_j1 => crate::special::j1,
    m_y0 => crate::special::y0, m_y1 => crate::special::y1,
    m_gamma => lgamma,
}

macro_rules! math2 {
    ($($name:ident => $e:expr),* $(,)?) => {
        $(fn $name(_v: &Value, a: &Value, b: &Value) -> Res {
            let x = numarg(a, "number required")?;
            let y = numarg(b, "number required")?;
            let f: fn(f64, f64) -> f64 = $e;
            Ok(num(f(x, y)))
        })*
    };
}

math2! {
    m_pow => f64::powf, m_atan2 => f64::atan2, m_fmod => |x, y| x % y, m_hypot => f64::hypot,
    m_ldexp => |x, e| x * 2f64.powf(e.trunc()), m_scalb => |x, e| x * 2f64.powf(e),
    m_copysign => f64::copysign, m_fmin => f64::min, m_fmax => f64::max,
    m_fdim => |x, y| if x > y { x - y } else { 0.0 },
    m_nextafter => |x, y| if x == y { y } else if x.is_nan() || y.is_nan() { f64::NAN } else {
        let b = x.to_bits();
        if x == 0.0 { f64::from_bits(1).copysign(y) }
        else if (y > x) == (x > 0.0) { f64::from_bits(b + 1) } else { f64::from_bits(b - 1) } },
    m_drem => ieee_remainder, m_remainder => ieee_remainder,
    // jn(n; x), yn(n; x): the order is truncated to an integer, as C's int
    m_jn => |n, x| crate::special::jn(n as i64, x),
    m_yn => |n, x| crate::special::yn(n as i64, x),
}

fn m_fma(_v: &Value, a: &Value, b: &Value, c: &Value) -> Res {
    Ok(num(numarg(a, "number required")?.mul_add(
        numarg(b, "number required")?,
        numarg(c, "number required")?,
    )))
}

fn g_env(_: &Rc<Cx>, _: &[R], _: &Env, pv: Pv) -> Outs {
    let m: Vec<(String, Value)> = std::env::vars()
        .map(|(k, v)| (k, Value::string(v)))
        .collect();
    one(Ok(pv.derived(Value::map(m))))
}

fn f_match_impl(v: &Value, re: &Value, flags: &Value, test: &Value) -> Res {
    crate::re::match_impl(v, re, flags, truthy(test))
}

/// The natives: name, arity, implementation.
pub static NATIVES: &[(&str, usize, Nat)] = &[
    ("empty", 0, Nat::G(g_empty, Count::UpToOne)),
    ("error", 0, Nat::G(g_error0, Count::One)),
    ("not", 0, Nat::G(g_not, Count::One)),
    ("path", 1, Nat::G(g_path, Count::Args)),
    ("_paths_all", 0, Nat::G(g_paths_all, Count::Many)),
    ("tostream", 0, Nat::G(g_tostream, Count::Many)),
    ("getpath", 1, Nat::G(g_getpath, Count::Args)),
    ("jsonpath", 1, Nat::G(g_jsonpath, Count::Many)),
    ("tojsonpath", 0, Nat::F0(f_tojsonpath)),
    ("setpath", 2, Nat::O2(f_setpath)),
    ("delpaths", 1, Nat::O1(f_delpaths)),
    ("recurse", 0, Nat::G(g_recurse0, Count::Many)),
    ("recurse", 1, Nat::G(recurse_f, Count::Many)),
    ("repeat", 1, Nat::G(g_repeat, Count::Many)),
    ("while", 2, Nat::G(g_while, Count::Many)),
    ("until", 2, Nat::G(g_until, Count::Args)),
    ("first", 1, Nat::G(g_first, Count::UpToOne)),
    ("_join", 1, Nat::F1(f_join)),
    ("_gaps", 1, Nat::F1(f_gaps)),
    ("_rows", 0, Nat::F0(f_rows)),
    ("_from_entries", 0, Nat::F0(f_from_entries)),
    ("limit", 2, Nat::G(g_limit, Count::Many)),
    ("skip", 2, Nat::G(g_skip, Count::Many)),
    ("last", 1, Nat::G(g_last, Count::UpToOne)),
    ("bsearch", 1, Nat::F1(f_bsearch)),
    ("toboolean", 0, Nat::F0(f_toboolean)),
    ("range", 2, Nat::G(g_range, Count::Many)),
    ("range", 3, Nat::G(g_range, Count::Many)),
    ("input", 0, Nat::G(g_input, Count::One)),
    ("inputs", 0, Nat::G(g_inputs, Count::Many)),
    ("debug", 0, Nat::G(g_debug, Count::One)),
    ("stderr", 0, Nat::G(g_stderr, Count::One)),
    ("input_filename", 0, Nat::G(g_input_filename, Count::One)),
    (
        "input_line_number",
        0,
        Nat::G(g_input_line_number, Count::One),
    ),
    ("input_format", 0, Nat::G(g_input_format, Count::One)),
    ("halt", 0, Nat::G(g_halt, Count::One)),
    ("halt_error", 1, Nat::G(g_halt_error, Count::UpToOne)),
    ("builtins", 0, Nat::G(g_builtins, Count::One)),
    ("$__env", 0, Nat::G(g_env, Count::One)),
    ("add", 0, Nat::G(g_add0, Count::One)),
    ("modulemeta", 0, Nat::G(g_modulemeta, Count::One)),
    ("_sort_by_impl", 1, Nat::G(g_sort_by_impl, Count::One)),
    ("_group_by_impl", 1, Nat::G(g_group_by_impl, Count::One)),
    ("_min_by_impl", 1, Nat::G(g_min_by_impl, Count::One)),
    ("_max_by_impl", 1, Nat::G(g_max_by_impl, Count::One)),
    ("length", 0, Nat::F0(f_length)),
    ("utf8bytelength", 0, Nat::F0(f_utf8bytelength)),
    ("keys", 0, Nat::F0(f_keys)),
    ("keys_unsorted", 0, Nat::F0(f_keys_unsorted)),
    ("to_entries", 0, Nat::F0(f_to_entries)),
    ("has", 1, Nat::F1(f_has)),
    ("contains", 1, Nat::F1(f_contains)),
    ("type", 0, Nat::F0(f_type)),
    ("tostring", 0, Nat::F0(f_tostring)),
    ("tojson", 0, Nat::F0(f_tojson)),
    ("fromjson", 0, Nat::F0(f_fromjson)),
    ("tonumber", 0, Nat::F0(f_tonumber)),
    ("ascii_downcase", 0, Nat::F0(f_ascii_downcase)),
    ("ascii_upcase", 0, Nat::F0(f_ascii_upcase)),
    ("explode", 0, Nat::F0(f_explode)),
    ("implode", 0, Nat::F0(f_implode)),
    ("ltrimstr", 1, Nat::F1(f_ltrimstr)),
    ("rtrimstr", 1, Nat::F1(f_rtrimstr)),
    ("startswith", 1, Nat::F1(f_startswith)),
    ("endswith", 1, Nat::F1(f_endswith)),
    ("trim", 0, Nat::F0(f_trim)),
    ("ltrim", 0, Nat::F0(f_ltrim)),
    ("rtrim", 0, Nat::F0(f_rtrim)),
    ("split", 1, Nat::F1(f_split1)),
    ("_match_impl", 3, Nat::F3(f_match_impl)),
    ("_strindices", 1, Nat::F1(f_strindices)),
    ("sort", 0, Nat::F0(f_sort)),
    ("unique", 0, Nat::F0(f_unique)),
    ("min", 0, Nat::F0(f_min)),
    ("max", 0, Nat::F0(f_max)),
    ("infinite", 0, Nat::F0(f_infinite)),
    ("nan", 0, Nat::F0(f_nan)),
    ("isinfinite", 0, Nat::F0(f_isinfinite)),
    ("isnan", 0, Nat::F0(f_isnan)),
    ("isnormal", 0, Nat::F0(f_isnormal)),
    ("now", 0, Nat::F0(f_now)),
    ("significand", 0, Nat::F0(f_significand)),
    ("logb", 0, Nat::F0(f_logb)),
    ("frexp", 0, Nat::F0(f_frexp)),
    ("modf", 0, Nat::F0(f_modf)),
    ("floor", 0, Nat::F0(m_floor)),
    ("ceil", 0, Nat::F0(m_ceil)),
    ("round", 0, Nat::F0(m_round)),
    ("sqrt", 0, Nat::F0(m_sqrt)),
    ("fabs", 0, Nat::F0(m_fabs)),
    ("exp", 0, Nat::F0(m_exp)),
    ("exp2", 0, Nat::F0(m_exp2)),
    ("exp10", 0, Nat::F0(m_exp10)),
    ("log", 0, Nat::F0(m_log)),
    ("log2", 0, Nat::F0(m_log2)),
    ("log10", 0, Nat::F0(m_log10)),
    ("log1p", 0, Nat::F0(m_log1p)),
    ("expm1", 0, Nat::F0(m_expm1)),
    ("sin", 0, Nat::F0(m_sin)),
    ("cos", 0, Nat::F0(m_cos)),
    ("tan", 0, Nat::F0(m_tan)),
    ("asin", 0, Nat::F0(m_asin)),
    ("acos", 0, Nat::F0(m_acos)),
    ("atan", 0, Nat::F0(m_atan)),
    ("sinh", 0, Nat::F0(m_sinh)),
    ("cosh", 0, Nat::F0(m_cosh)),
    ("tanh", 0, Nat::F0(m_tanh)),
    ("asinh", 0, Nat::F0(m_asinh)),
    ("acosh", 0, Nat::F0(m_acosh)),
    ("atanh", 0, Nat::F0(m_atanh)),
    ("cbrt", 0, Nat::F0(m_cbrt)),
    ("trunc", 0, Nat::F0(m_trunc)),
    ("rint", 0, Nat::F0(m_rint)),
    ("nearbyint", 0, Nat::F0(m_rint)),
    ("lgamma", 0, Nat::F0(m_lgamma)),
    ("tgamma", 0, Nat::F0(m_tgamma)),
    ("gamma", 0, Nat::F0(m_gamma)),
    ("lgamma_r", 0, Nat::F0(f_lgamma_r)),
    ("pow", 2, Nat::F2(m_pow)),
    ("atan2", 2, Nat::F2(m_atan2)),
    ("fmod", 2, Nat::F2(m_fmod)),
    ("hypot", 2, Nat::F2(m_hypot)),
    ("ldexp", 2, Nat::F2(m_ldexp)),
    ("scalb", 2, Nat::F2(m_scalb)),
    ("scalbln", 2, Nat::F2(m_ldexp)),
    ("copysign", 2, Nat::F2(m_copysign)),
    ("fmin", 2, Nat::F2(m_fmin)),
    ("fmax", 2, Nat::F2(m_fmax)),
    ("fdim", 2, Nat::F2(m_fdim)),
    ("nextafter", 2, Nat::F2(m_nextafter)),
    ("nexttoward", 2, Nat::F2(m_nextafter)),
    ("drem", 2, Nat::F2(m_drem)),
    ("remainder", 2, Nat::F2(m_remainder)),
    ("erf", 0, Nat::F0(m_erf)),
    ("erfc", 0, Nat::F0(m_erfc)),
    ("j0", 0, Nat::F0(m_j0)),
    ("j1", 0, Nat::F0(m_j1)),
    ("y0", 0, Nat::F0(m_y0)),
    ("y1", 0, Nat::F0(m_y1)),
    ("jn", 2, Nat::F2(m_jn)),
    ("yn", 2, Nat::F2(m_yn)),
    ("pow10", 0, Nat::F0(m_exp10)),
    ("format", 1, Nat::F1(f_format)),
    ("get_jq_origin", 0, Nat::F0(f_get_jq_origin)),
    ("get_prog_origin", 0, Nat::G(g_get_prog_origin, Count::One)),
    ("fma", 3, Nat::F3(m_fma)),
    ("mktime", 0, Nat::F0(crate::date::mktime)),
    ("gmtime", 0, Nat::F0(crate::date::gmtime)),
    ("localtime", 0, Nat::F0(crate::date::localtime)),
    ("strftime", 1, Nat::F1(crate::date::strftime)),
    ("strflocaltime", 1, Nat::F1(crate::date::strflocaltime)),
    ("strptime", 1, Nat::F1(crate::date::strptime)),
    ("dtype", 0, Nat::F0(crate::nd::f_dtype)),
    ("shape", 0, Nat::F0(crate::nd::f_shape)),
    ("ndim", 0, Nat::F0(crate::nd::f_ndim)),
    ("numel", 0, Nat::F0(crate::nd::f_numel)),
    ("isnd", 0, Nat::F0(crate::nd::f_isnd)),
    ("isext", 0, Nat::F0(crate::nd::f_isext)),
    ("ndarray", 1, Nat::F1(crate::nd::f_ndarray)),
    ("_map_nd", 1, Nat::G(g_map_nd, Count::One)),
    ("_flatten", 1, Nat::F1(f_flatten)),
    ("tolist", 0, Nat::F0(f_tolist)),
    ("ndarray", 0, Nat::F0(crate::nd::f_ndarray0)),
    ("astype", 1, Nat::F1(crate::nd::f_astype)),
    ("reshape", 1, Nat::F1(crate::nd::f_reshape)),
    ("ext", 2, Nat::F2(crate::nd::f_ext)),
    ("exttype", 0, Nat::F0(crate::nd::f_exttype)),
    ("extdata", 0, Nat::F0(crate::nd::f_extdata)),
];

/// Look up a native by name and arity.
pub fn lookup(name: &str, arity: usize) -> Option<Nat> {
    if name == "env" && arity == 0 {
        return Some(Nat::G(g_env, Count::One));
    }
    NATIVES
        .iter()
        .find(|(n, a, _)| *n == name && *a == arity)
        .map(|e| e.2)
}

// ---- formats ----------------------------------------------------------------

const B64: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

fn b64enc(b: &[u8]) -> String {
    let mut out = String::new();
    for c in b.chunks(3) {
        let n = (c[0] as u32) << 16
            | (*c.get(1).unwrap_or(&0) as u32) << 8
            | *c.get(2).unwrap_or(&0) as u32;
        for i in 0..4 {
            if i <= c.len() {
                out.push(B64[(n >> (18 - 6 * i) & 63) as usize] as char);
            } else {
                out.push('=');
            }
        }
    }
    out
}

/// Decoded base64, or what is wrong with it.
fn b64dec(t: &str) -> Result<Vec<u8>, &'static str> {
    let mut out = Vec::new();
    let mut acc = 0u32;
    let mut bits = 0;
    let mut n = 0;
    for c in t.bytes() {
        if c == b'=' {
            break;
        }
        let Some(v) = B64.iter().position(|&x| x == c) else {
            return Err("is not valid base64 data");
        };
        let v = v as u32;
        acc = acc << 6 | v;
        bits += 6;
        n += 1;
        if bits >= 8 {
            bits -= 8;
            out.push((acc >> bits & 0xff) as u8);
        }
    }
    if n % 4 == 1 {
        return Err("trailing base64 byte found");
    }
    Ok(out)
}

const B32: &[u8; 32] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZ234567";

fn b32enc(b: &[u8]) -> String {
    let mut out = String::new();
    for c in b.chunks(5) {
        let mut buf = [0u8; 5];
        buf[..c.len()].copy_from_slice(c);
        let n = buf.iter().fold(0u64, |a, &x| a << 8 | x as u64);
        let chars = (c.len() * 8).div_ceil(5);
        for i in 0..8 {
            if i < chars {
                out.push(B32[(n >> (35 - 5 * i) & 31) as usize] as char);
            } else {
                out.push('=');
            }
        }
    }
    out
}

fn b32dec(t: &str) -> Option<Vec<u8>> {
    let mut out = Vec::new();
    let mut acc = 0u64;
    let mut bits = 0;
    for c in t.bytes() {
        if c == b'=' {
            break;
        }
        let v = B32.iter().position(|&x| x == c)? as u64;
        acc = acc << 5 | v;
        bits += 5;
        if bits >= 8 {
            bits -= 8;
            out.push((acc >> bits & 0xff) as u8);
        }
    }
    Some(out)
}

fn scalar_text(v: &Value) -> Res<String> {
    match v {
        Value::String(b) => Ok(String::from_utf8_lossy(b).into_owned()),
        Value::Number(_) | Value::BigNum(_) => Ok(fmt_number(v)),
        Value::Bool(b) => Ok(b.to_string()),
        Value::Null => Ok(String::new()),
        _ => Err(Exn::msg(format!(
            // jq 1.7.1 says csv for @tsv too
            "{} is not valid in a csv row",
            desc(v)
        ))),
    }
}

/// Apply `@name` to a value.
pub fn format(name: &str, v: &Value) -> Res {
    let text = || try_tostring(v);
    let out = match name {
        "text" => text()?,
        "json" => try_dump_compact(v)?,
        "html" => {
            let mut o = String::new();
            for c in text()?.chars() {
                match c {
                    '<' => o.push_str("&lt;"),
                    '>' => o.push_str("&gt;"),
                    '&' => o.push_str("&amp;"),
                    '\'' => o.push_str("&apos;"),
                    '"' => o.push_str("&quot;"),
                    c => o.push(c),
                }
            }
            o
        }
        "uri" => {
            let mut o = String::new();
            for b in text()?.bytes() {
                if b.is_ascii_alphanumeric() || b"-_.~".contains(&b) {
                    o.push(b as char);
                } else {
                    o.push_str(&format!("%{b:02X}"));
                }
            }
            o
        }
        "urid" => {
            let t = text()?;
            let bad = || Exn::msg(format!("{} is not a valid uri encoding", desc(v)));
            let mut o = Vec::with_capacity(t.len());
            let mut b = t.bytes();
            while let Some(c) = b.next() {
                if c != b'%' {
                    o.push(c);
                    continue;
                }
                let mut hex = || b.next().and_then(|c| (c as char).to_digit(16));
                let (Some(hi), Some(lo)) = (hex(), hex()) else {
                    return Err(bad());
                };
                o.push((hi << 4 | lo) as u8);
            }
            String::from_utf8(o).map_err(|_| bad())?
        }
        "csv" | "tsv" => {
            let Some(xs) = try_items(v)? else {
                return Err(Exn::msg(format!(
                    "{} cannot be {}-formatted, only array",
                    desc(v),
                    name
                )));
            };
            let mut cells = Vec::new();
            for x in xs.iter() {
                let t = scalar_text(x)?;
                cells.push(if name == "csv" {
                    if matches!(x, Value::String(_)) {
                        format!("\"{}\"", t.replace('"', "\"\""))
                    } else {
                        t
                    }
                } else if matches!(x, Value::String(_)) {
                    t.replace('\\', "\\\\")
                        .replace('\t', "\\t")
                        .replace('\n', "\\n")
                        .replace('\r', "\\r")
                } else {
                    t
                });
            }
            cells.join(if name == "csv" { "," } else { "\t" })
        }
        "sh" => {
            let quote = |x: &Value| -> Res<String> {
                match x {
                    Value::String(b) => Ok(format!(
                        "'{}'",
                        String::from_utf8_lossy(b).replace('\'', "'\\''")
                    )),
                    Value::Array(_) | Value::Object(_) | Value::Nd(_) => Err(Exn::msg(format!(
                        "{} can not be escaped for shell",
                        desc(x)
                    ))),
                    _ => try_dump_compact(x),
                }
            };
            match v {
                Value::Array(_) | Value::Nd(_) => try_items(v)?
                    .unwrap()
                    .iter()
                    .map(quote)
                    .collect::<Res<Vec<_>>>()?
                    .join(" "),
                _ => quote(v)?,
            }
        }
        "base64" => b64enc(text()?.as_bytes()),
        "base64d" => match b64dec(&text()?) {
            Ok(b) => String::from_utf8_lossy(&b).into_owned(),
            Err(e) => return Err(Exn::msg(format!("{} {e}", desc(v)))),
        },
        "base32" => b32enc(text()?.as_bytes()),
        "base32d" => match b32dec(&text()?) {
            Some(b) => String::from_utf8_lossy(&b).into_owned(),
            None => return Err(Exn::msg(format!("{} is not valid base32 data", desc(v)))),
        },
        _ => return Err(Exn::msg(format!("{name} is not a valid format"))),
    };
    Ok(Value::string(out))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn base64() {
        assert_eq!(b64enc(b"hello"), "aGVsbG8=");
        assert_eq!(b64dec("aGVsbG8=").unwrap(), b"hello");
        assert_eq!(b32enc(b"hi"), "NBUQ====");
        assert_eq!(b32dec("NBUQ====").unwrap(), b"hi");
    }
}
