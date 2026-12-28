// Copyright (c) 2026 Qianqian Fang. All rights reserved.
// Dual-licensed under BSD-3-Clause or GPL-3.0-or-later; see LICENSE_BSD.txt and LICENSE_GPLv3.txt.

//! Typed N-D arrays: packing lists back into arrays, fast reductions, and the
//! njq builtins that expose element types and shapes.

use std::sync::Arc;

use jdai::value::{Extension, NdArray, Order};
use jdai::{DType, Value};

use crate::val::*;

/// Write `v` as one element of `dt` into `out`, if it fits without loss.
fn put_elem(dt: DType, v: &Value, out: &mut Vec<u8>) -> bool {
    match (dt, v) {
        (DType::Bool, Value::Bool(b)) => {
            out.push(*b as u8);
            true
        }
        (DType::Char, Value::String(s)) if s.len() == 1 => {
            out.push(s[0]);
            true
        }
        (_, Value::Number(n)) => {
            let f = n.as_f64();
            macro_rules! int {
                ($t:ty) => {{
                    let i: i128 = if n.is_integer() {
                        if n.is_unsigned() {
                            n.as_u64() as i128
                        } else {
                            n.as_i64() as i128
                        }
                    } else if f.fract() == 0.0 && f.is_finite() {
                        f as i128
                    } else {
                        return false;
                    };
                    match <$t>::try_from(i) {
                        Ok(x) => {
                            out.extend_from_slice(&x.to_le_bytes());
                            true
                        }
                        Err(_) => false,
                    }
                }};
            }
            match dt {
                DType::Int8 => int!(i8),
                DType::UInt8 | DType::Byte => int!(u8),
                DType::Int16 => int!(i16),
                DType::UInt16 => int!(u16),
                DType::Int32 => int!(i32),
                DType::UInt32 => int!(u32),
                DType::Int64 => int!(i64),
                DType::UInt64 => int!(u64),
                DType::Double => {
                    out.extend_from_slice(&f.to_le_bytes());
                    true
                }
                DType::Single => {
                    let x = f as f32;
                    if (x as f64) == f || f.is_nan() {
                        out.extend_from_slice(&x.to_le_bytes());
                        true
                    } else {
                        false
                    }
                }
                DType::Half => {
                    let h = jdai::dtype::f32_to_half(f as f32);
                    if jdai::dtype::half_to_f32(h) as f64 == f || f.is_nan() {
                        out.extend_from_slice(&h.to_le_bytes());
                        true
                    } else {
                        false
                    }
                }
                _ => false,
            }
        }
        _ => false,
    }
}

/// Pack `items` (the first-axis items of what was `like`) back into an array
/// of `like`'s element type, when they still fit it.
pub fn pack_like(like: &NdArray, items: &[Value]) -> Option<Value> {
    if like.complex {
        return None;
    }
    pack(like.dtype, &like.dims[1..], items)
}

/// Pack items into an N-D array of `dt` whose items have dimensions `sub`.
pub fn pack(dt: DType, sub: &[u64], items: &[Value]) -> Option<Value> {
    crate::deep(|| {
        let mut bytes = Vec::with_capacity(items.len() * dt.size());
        for it in items {
            if sub.is_empty() {
                if !put_elem(dt, it, &mut bytes) {
                    return None;
                }
            } else {
                match it {
                    Value::Nd(a) if a.dtype == dt && !a.complex && a.dims.as_slice() == sub => {
                        let a = row_major(a);
                        bytes.extend_from_slice(a.bytes());
                    }
                    Value::Array(r) => match pack(dt, &sub[1..], &r.items) {
                        Some(Value::Nd(a)) if a.dims[0] == sub[0] => {
                            bytes.extend_from_slice(a.bytes())
                        }
                        _ => return None,
                    },
                    _ => return None,
                }
            }
        }
        let mut dims = vec![items.len() as u64];
        dims.extend_from_slice(sub);
        NdArray::from_bytes(dt, dims, Order::RowMajor, false, bytes)
            .ok()
            .map(|a| Value::Nd(Arc::new(a)))
    })
}

/// Results computed from the items of `like` (`map`): an N-D array of
/// `like`'s element type when they fit it, else of the first result's
/// type, else of doubles; a list when they are not numbers of one shape.
pub fn pack_any(like: &NdArray, outs: Vec<Value>) -> Value {
    if !like.complex && !outs.is_empty() {
        let (sub, first) = match &outs[0] {
            Value::Nd(b) => (b.dims.clone(), Some(b.dtype)),
            _ => (Vec::new(), None),
        };
        let mut tried = Vec::new();
        for dt in [Some(like.dtype), first, Some(DType::Double)]
            .into_iter()
            .flatten()
        {
            if tried.contains(&dt) {
                continue;
            }
            tried.push(dt);
            if let Some(v) = pack(dt, &sub, &outs) {
                return v;
            }
        }
    }
    Value::list(outs)
}

/// The product of dimensions, None when it is beyond a u64.
fn product(dims: &[u64]) -> Option<u64> {
    dims.iter().try_fold(1u64, |p, &d| p.checked_mul(d))
}

/// `flatten(d)` of an N-D array: its first `d + 1` dimensions merged into
/// one (every dimension when `d` is negative).
pub fn flatten(a: &Arc<NdArray>, depth: f64) -> Res {
    let a = row_major(a);
    let nd = a.dims.len();
    let k = if depth < 0.0 {
        nd
    } else {
        (depth as usize).saturating_add(1).min(nd)
    };
    // checked: beside a 0, the other dimensions may be of any size
    let merged = if a.dims[..k].contains(&0) {
        Some(0)
    } else {
        product(&a.dims[..k])
    };
    let mut dims = vec![merged.ok_or_else(|| Exn::msg("flatten: the array is too long"))?];
    dims.extend_from_slice(&a.dims[k..]);
    NdArray::from_bytes(
        a.dtype,
        dims,
        Order::RowMajor,
        a.complex,
        a.bytes().to_vec(),
    )
    .map(|x| Value::Nd(Arc::new(x)))
    .map_err(|e| Exn::msg(e.to_string()))
}

/// `add` of an N-D array: the element sum of a vector; for more dimensions,
/// the rows concatenated (as `add` of nested lists does).
pub fn sum(a: &Arc<NdArray>) -> Res {
    if a.dims.len() > 1 {
        if a.dims[0] == 0 {
            return Ok(Value::Null);
        }
        let r = row_major(a);
        let mut dims = r.dims[1..].to_vec();
        dims[0] = product(&r.dims[..2]).ok_or_else(|| Exn::msg("add: the array is too long"))?;
        return Ok(NdArray::from_bytes(
            r.dtype,
            dims,
            Order::RowMajor,
            r.complex,
            r.bytes().to_vec(),
        )
        .map(|x| Value::Nd(Arc::new(x)))
        .unwrap_or(Value::Null));
    }
    if a.dims[0] == 0 {
        return Ok(Value::Null);
    }
    if a.complex || matches!(a.dtype, DType::Bool | DType::Char) {
        return try_nd_items(a)?
            .iter()
            .try_fold(Value::Null, |acc, x| add(&acc, x));
    }
    if a.dtype.is_integer() {
        let mut s: i128 = 0;
        for i in 0..a.numel() {
            match nd_item(a, i) {
                Value::Number(n) if n.is_unsigned() => s += n.as_u64() as i128,
                Value::Number(n) => s += n.as_i64() as i128,
                _ => {}
            }
        }
        return Ok(if s.unsigned_abs() <= 1 << 53 {
            num(s as f64)
        } else if let Ok(x) = i64::try_from(s) {
            Value::integer(x, DType::Int64)
        } else {
            num(s as f64)
        });
    }
    Ok(num((0..a.numel()).map(|i| a.get(i)).sum()))
}

/// `min`/`max` of an N-D array.
pub fn minmax(a: &Arc<NdArray>, max: bool) -> Res {
    // a 1-D array of a type a double holds exactly: compare the elements in
    // place, and make a value of the winner alone
    let exact = matches!(
        a.dtype,
        DType::Int8
            | DType::UInt8
            | DType::Int16
            | DType::UInt16
            | DType::Int32
            | DType::UInt32
            | DType::Half
            | DType::Single
            | DType::Double
    );
    if a.dims.len() == 1 && exact {
        let n = a.numel();
        if n == 0 {
            return Ok(Value::Null);
        }
        // jq's order: nan sorts below every number
        let less = |x: f64, y: f64| x.is_nan() || (!y.is_nan() && x < y);
        let mut best = 0;
        let mut b = a.get(0);
        for k in 1..n {
            let x = a.get(k);
            if (max && !less(x, b)) || (!max && less(x, b)) {
                best = k;
                b = x;
            }
        }
        return Ok(crate::val::nd_item(a, best));
    }
    let xs = try_nd_items(a)?;
    let mut best: Option<&Value> = None;
    for x in &xs {
        best = match best {
            None => Some(x),
            Some(b) => {
                let o = cmp(x, b);
                if (max && o != std::cmp::Ordering::Less) || (!max && o == std::cmp::Ordering::Less)
                {
                    Some(x)
                } else {
                    Some(b)
                }
            }
        };
    }
    Ok(best.cloned().unwrap_or(Value::Null))
}

/// `dtype`: an N-D array's or a number's element type.
pub fn f_dtype(v: &Value) -> Res {
    Ok(match v {
        Value::Nd(a) => s(a.dtype.name()),
        Value::Number(n) => s(n.dtype().name()),
        Value::BigNum(b) if crate::val::is_decimal_text(b) => s("double"),
        Value::BigNum(_) => s("bignum"),
        _ => Value::Null,
    })
}

/// `shape`: an N-D array's dimensions; a list's length (`[n]`); `[]` otherwise.
pub fn f_shape(v: &Value) -> Res {
    Ok(match v {
        Value::Nd(a) => list(a.dims.iter().map(|&d| num(d as f64)).collect()),
        Value::Array(r) => list(vec![num(r.items.len() as f64)]),
        _ => list(vec![]),
    })
}

/// `ndim`
pub fn f_ndim(v: &Value) -> Res {
    Ok(num(match v {
        Value::Nd(a) => a.dims.len(),
        Value::Array(_) => 1,
        _ => 0,
    } as f64))
}

/// `numel`
pub fn f_numel(v: &Value) -> Res {
    Ok(num(match v {
        Value::Nd(a) => a.numel(),
        Value::Array(r) => r.items.len(),
        _ => 1,
    } as f64))
}

/// `isnd`
pub fn f_isnd(v: &Value) -> Res {
    Ok(Value::Bool(matches!(v, Value::Nd(_))))
}

/// `isext`
pub fn f_isext(v: &Value) -> Res {
    Ok(Value::Bool(matches!(v, Value::Ext(_))))
}

/// The dimensions of a rectangular nested list, or None.
fn rect_dims(v: &Value) -> Option<Vec<u64>> {
    crate::deep(|| match v {
        Value::Array(r) => {
            if r.items.is_empty() {
                return Some(vec![0]);
            }
            let first = rect_dims(&r.items[0]);
            let mut d = vec![r.items.len() as u64];
            match first {
                Some(sub) => {
                    for it in &r.items[1..] {
                        if rect_dims(it).as_ref() != Some(&sub) {
                            return None;
                        }
                    }
                    d.extend(sub);
                    Some(d)
                }
                None => None,
            }
        }
        Value::Nd(a) => Some(a.dims.clone()),
        Value::Number(_) | Value::BigNum(_) | Value::Bool(_) => Some(vec![]),
        _ => None,
    })
}

fn leaves(v: &Value, out: &mut Vec<Value>) {
    crate::deep(|| match v {
        Value::Array(r) => r.items.iter().for_each(|x| leaves(x, out)),
        Value::Nd(a) => {
            let r = row_major(a);
            for i in 0..r.numel() {
                let flat = NdArray::from_bytes(
                    r.dtype,
                    vec![r.numel() as u64],
                    Order::RowMajor,
                    r.complex,
                    r.bytes().to_vec(),
                );
                if let Ok(f) = flat {
                    out.push(nd_item(&Arc::new(f), i));
                }
            }
        }
        x => out.push(x.clone()),
    })
}

fn to_nd(v: &Value, dt: DType) -> Res {
    let dims = rect_dims(v)
        .filter(|d| !d.is_empty())
        .ok_or_else(|| Exn::msg(format!("{} is not a rectangular numeric array", desc(v))))?;
    let mut ls = Vec::new();
    leaves(v, &mut ls);
    let mut bytes = Vec::with_capacity(ls.len() * dt.size());
    for x in &ls {
        let ok = put_elem(dt, x, &mut bytes)
            || match x {
                // a lossy conversion was asked for: round/saturate as a cast
                Value::Number(_) | Value::BigNum(_) => {
                    put_elem(dt, &cast(dt, as_f64(x).unwrap()), &mut bytes)
                }
                Value::Bool(b) => put_elem(dt, &num(*b as u8 as f64), &mut bytes),
                _ => false,
            };
        if !ok {
            return Err(Exn::msg(format!(
                "{} cannot be stored as {}",
                desc(x),
                dt.name()
            )));
        }
    }
    NdArray::from_bytes(dt, dims, Order::RowMajor, false, bytes)
        .map(|a| Value::Nd(Arc::new(a)))
        .map_err(|e| Exn::msg(e.to_string()))
}

fn cast(dt: DType, f: f64) -> Value {
    let t = f.trunc();
    let clamp = |lo: f64, hi: f64| num(if f.is_nan() { 0.0 } else { t.clamp(lo, hi) });
    match dt {
        DType::Int8 => clamp(i8::MIN as f64, i8::MAX as f64),
        DType::UInt8 | DType::Byte => clamp(0.0, u8::MAX as f64),
        DType::Int16 => clamp(i16::MIN as f64, i16::MAX as f64),
        DType::UInt16 => clamp(0.0, u16::MAX as f64),
        DType::Int32 => clamp(i32::MIN as f64, i32::MAX as f64),
        DType::UInt32 => clamp(0.0, u32::MAX as f64),
        DType::Int64 => Value::integer(f as i64, DType::Int64),
        DType::UInt64 => Value::uinteger(f.max(0.0) as u64, DType::UInt64),
        DType::Single => num((f as f32) as f64),
        DType::Half => num(jdai::dtype::half_to_f32(jdai::dtype::f32_to_half(f as f32)) as f64),
        // as numpy casts: anything but zero is true
        DType::Bool => Value::Bool(f != 0.0),
        _ => num(f),
    }
}

fn dtype_arg(t: &Value) -> Res<DType> {
    str_of(t)
        .and_then(|n| DType::from_name(&n))
        .ok_or_else(|| Exn::msg(format!("{} is not an element type", desc(t))))
}

/// The element type `ndarray/0` picks: the numbers' shared type, else double.
fn infer_dtype(v: &Value) -> DType {
    let mut ls = Vec::new();
    leaves(v, &mut ls);
    let mut dt: Option<DType> = None;
    for x in &ls {
        let d = match x {
            Value::Bool(_) => DType::Bool,
            Value::Number(n) => n.dtype(),
            _ => DType::Double,
        };
        match dt {
            None => dt = Some(d),
            Some(p) if p != d => return DType::Double,
            _ => {}
        }
    }
    dt.unwrap_or(DType::Double)
}

/// `ndarray`: a rectangular nested list as a typed N-D array.
pub fn f_ndarray0(v: &Value) -> Res {
    to_nd(v, infer_dtype(v))
}

/// `ndarray($dtype)`
pub fn f_ndarray(v: &Value, t: &Value) -> Res {
    to_nd(v, dtype_arg(t)?)
}

/// `astype($dtype)`: an array or a number converted (C-style casts).
pub fn f_astype(v: &Value, t: &Value) -> Res {
    let dt = dtype_arg(t)?;
    match v {
        Value::Number(_) | Value::BigNum(_) => {
            let mut b = Vec::new();
            let x = cast(dt, as_f64(v).unwrap());
            if put_elem(dt, &x, &mut b) {
                Ok(read_back(dt, &b))
            } else {
                Ok(x)
            }
        }
        _ => to_nd(v, dt),
    }
}

fn read_back(dt: DType, b: &[u8]) -> Value {
    let a = NdArray::from_bytes(dt, vec![1], Order::RowMajor, false, b.to_vec()).unwrap();
    nd_item(&Arc::new(a), 0)
}

/// `reshape(dims)`
pub fn f_reshape(v: &Value, d: &Value) -> Res {
    let a = match v {
        Value::Nd(a) => row_major(a),
        _ => match f_ndarray0(v)? {
            Value::Nd(a) => a,
            _ => unreachable!(),
        },
    };
    let Some(ds) = try_items(d)? else {
        return Err(Exn::msg("reshape needs an array of dimensions"));
    };
    let mut dims = Vec::new();
    let mut infer = None;
    for (i, x) in ds.iter().enumerate() {
        let f = as_f64(x).ok_or_else(|| Exn::msg("reshape dimensions must be numbers"))?;
        if f < 0.0 {
            infer = Some(i);
            dims.push(1);
        } else {
            dims.push(f as u64);
        }
    }
    let n = a.numel() as u64;
    if let Some(i) = infer {
        let rest: u64 = dims
            .iter()
            .try_fold(1u64, |p, &d| p.checked_mul(d))
            .unwrap_or(0);
        if rest == 0 || !n.is_multiple_of(rest) {
            return Err(Exn::msg("reshape: cannot infer the dimension"));
        }
        dims[i] = n / rest;
    }
    // checked: a product that overflowed could otherwise wrap to n
    if dims.iter().try_fold(1u64, |p, &d| p.checked_mul(d)) != Some(n) {
        return Err(Exn::msg(format!(
            "cannot reshape an array of {n} elements to {}",
            crate::fmt::dump_compact(d)
        )));
    }
    NdArray::from_bytes(
        a.dtype,
        dims,
        Order::RowMajor,
        a.complex,
        a.bytes().to_vec(),
    )
    .map(|x| Value::Nd(Arc::new(x)))
    .map_err(|e| Exn::msg(e.to_string()))
}

/// `ext($type; $bytes)`: a BJData extension value.
pub fn f_ext(_v: &Value, t: &Value, b: &Value) -> Res {
    let id = as_f64(t).ok_or_else(|| Exn::msg("ext type id must be a number"))? as u64;
    let bytes: Vec<u8> = match b {
        Value::String(s) => s.to_vec(),
        _ => try_items(b)?
            .ok_or_else(|| Exn::msg("ext payload must be a string or a byte array"))?
            .iter()
            .map(|x| as_f64(x).unwrap_or(0.0) as u8)
            .collect(),
    };
    Ok(Value::Ext(Arc::new(Extension { type_id: id, bytes })))
}

/// `exttype`
pub fn f_exttype(v: &Value) -> Res {
    match v {
        Value::Ext(e) => Ok(num(e.type_id as f64)),
        _ => Ok(Value::Null),
    }
}

/// `extdata`: the payload bytes as a uint8 array.
pub fn f_extdata(v: &Value) -> Res {
    match v {
        Value::Ext(e) => Ok(NdArray::from_bytes(
            DType::UInt8,
            vec![e.bytes.len() as u64],
            Order::RowMajor,
            false,
            e.bytes.clone(),
        )
        .map(|a| Value::Nd(Arc::new(a)))
        .unwrap_or(Value::Null)),
        _ => Ok(Value::Null),
    }
}
