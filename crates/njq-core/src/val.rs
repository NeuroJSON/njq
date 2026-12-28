// Copyright (c) 2026 Qianqian Fang. All rights reserved.
// Dual-licensed under BSD-3-Clause or GPL-3.0-or-later; see LICENSE_BSD.txt and LICENSE_GPLv3.txt.

//! jq semantics over [`jdai::Value`]: types, ordering, truthiness, arithmetic,
//! indexing, and the transparent view of typed N-D arrays as nested lists.

use std::cmp::Ordering;
use std::sync::Arc;

pub use jdai::value::Members;
use jdai::value::{Key, NdArray, Order, Recs};
use jdai::{DType, Value};

use crate::fmt::dump_compact;

/// An error a filter raises: `error(v)`, a `break`, or a halt.
#[derive(Clone, Debug)]
pub enum Exn {
    /// A jq error carrying a value (usually a message string).
    Err(Value),
    /// `break $label` unwinding to the label with this id.
    Break(u64),
    /// `halt`/`halt_error`: exit code and the value to print (null: none).
    Halt(i32, Option<Value>),
}

impl Exn {
    /// An error with a message.
    pub fn msg(s: impl AsRef<str>) -> Exn {
        Exn::Err(Value::string(s))
    }
}

/// Result of an operation.
pub type Res<T = Value> = Result<T, Exn>;

/// A number value of type double.
pub fn num(f: f64) -> Value {
    Value::number(DType::Double, f)
}

/// A string value.
pub fn s(x: &str) -> Value {
    Value::string(x)
}

/// A list value.
pub fn list(items: Vec<Value>) -> Value {
    Value::list(items)
}

/// jq's type name.
pub fn type_name(v: &Value) -> &'static str {
    match v {
        Value::Null => "null",
        Value::Bool(_) => "boolean",
        Value::Number(_) | Value::BigNum(_) => "number",
        Value::String(_) => "string",
        Value::Array(_) | Value::Nd(_) => "array",
        Value::Object(_) => "object",
        Value::Ext(_) => "extension",
    }
}

fn type_rank(v: &Value) -> u8 {
    match v {
        Value::Null => 0,
        Value::Bool(false) => 1,
        Value::Bool(true) => 2,
        Value::Number(_) | Value::BigNum(_) => 3,
        Value::String(_) => 4,
        Value::Array(_) | Value::Nd(_) => 5,
        Value::Object(_) => 6,
        Value::Ext(_) => 7,
    }
}

/// Whether a value is true in a condition.
pub fn truthy(v: &Value) -> bool {
    !matches!(v, Value::Null | Value::Bool(false))
}

/// A number as f64 (BigNum parsed), or None.
pub fn as_f64(v: &Value) -> Option<f64> {
    match v {
        Value::Number(n) => Some(n.as_f64()),
        // a high-precision number whose text is not a number (a corrupt BJData
        // H payload) has no value: NaN, so callers that matched a number get one
        Value::BigNum(b) => Some(
            std::str::from_utf8(b)
                .ok()
                .and_then(|t| t.trim().parse().ok())
                .unwrap_or(f64::NAN),
        ),
        _ => None,
    }
}

/// An exact integer view of an integer-typed number (a literal or a typed
/// element, kept exact as jq 1.7 keeps literals); doubles have none.
fn as_i128(v: &Value) -> Option<i128> {
    match v {
        Value::Number(n) if n.is_integer() => Some(if n.is_unsigned() {
            n.as_u64() as i128
        } else {
            n.as_i64() as i128
        }),
        _ => None,
    }
}

/// Compare two decimal integer texts (optional sign).
fn cmp_int_text(a: &str, b: &str) -> Option<Ordering> {
    let parse = |t: &str| -> Option<(bool, String)> {
        let (neg, d) = match t.strip_prefix('-') {
            Some(r) => (true, r),
            None => (false, t.strip_prefix('+').unwrap_or(t)),
        };
        if d.is_empty() || !d.bytes().all(|c| c.is_ascii_digit()) {
            return None;
        }
        let d = d.trim_start_matches('0');
        Some((neg && !d.is_empty(), d.to_string()))
    };
    let ((na, da), (nb, db)) = (parse(a)?, parse(b)?);
    let mag = da.len().cmp(&db.len()).then_with(|| da.cmp(&db));
    Some(match (na, nb) {
        (false, false) => mag,
        (true, true) => mag.reverse(),
        (true, false) => Ordering::Less,
        (false, true) => Ordering::Greater,
    })
}

/// The integer text of an exact number (int-typed or big), if it is one.
fn int_text(v: &Value) -> Option<String> {
    match v {
        Value::Number(n) if n.is_integer() => Some(if n.is_unsigned() {
            n.as_u64().to_string()
        } else {
            n.as_i64().to_string()
        }),
        // a decimal's text is not one: no copy of it for each comparison
        Value::BigNum(b) if !b.contains(&b'.') => Some(String::from_utf8_lossy(b).into_owned()),
        _ => None,
    }
}

/// A string's text (lossy for bytes that are not UTF-8).
pub fn str_of(v: &Value) -> Option<std::borrow::Cow<'_, str>> {
    match v {
        Value::String(b) => Some(String::from_utf8_lossy(b)),
        _ => None,
    }
}

/// A short dump for error messages, of at most 29 bytes as in jq 1.8: a longer
/// one is cut to end in `...` and its closing delimiter (`"abc..."`, `[1,2...]`).
pub fn trunc(v: &Value) -> String {
    const MAX: usize = 29;
    let d = dump_compact(v);
    if d.len() <= MAX {
        return d;
    }
    let close = match d.as_bytes()[0] {
        b'"' => "\"",
        b'[' => "]",
        b'{' => "}",
        _ => "",
    };
    let mut cut = MAX - 3 - close.len();
    while !d.is_char_boundary(cut) {
        cut -= 1;
    }
    format!("{}...{close}", &d[..cut])
}

/// A dump of at most `max` bytes, ending in `...` when cut.
pub fn trunc_to(v: &Value, max: usize) -> String {
    let d = dump_compact(v);
    if d.len() > max {
        let mut cut = max - 3;
        while !d.is_char_boundary(cut) {
            cut -= 1;
        }
        format!("{}...", &d[..cut])
    } else {
        d
    }
}

/// `type (value)` as jq's messages spell it.
pub fn desc(v: &Value) -> String {
    format!("{} ({})", type_name(v), trunc(v))
}

// ---- N-D arrays as lists ---------------------------------------------

fn read_elem(dt: DType, b: &[u8]) -> Value {
    macro_rules! le {
        ($t:ty) => {
            <$t>::from_le_bytes(b[..std::mem::size_of::<$t>()].try_into().unwrap())
        };
    }
    match dt {
        DType::Int8 => Value::integer(le!(i8) as i64, dt),
        DType::UInt8 => Value::uinteger(le!(u8) as u64, dt),
        DType::Int16 => Value::integer(le!(i16) as i64, dt),
        DType::UInt16 => Value::uinteger(le!(u16) as u64, dt),
        DType::Int32 => Value::integer(le!(i32) as i64, dt),
        DType::UInt32 => Value::uinteger(le!(u32) as u64, dt),
        DType::Int64 => Value::integer(le!(i64), dt),
        DType::UInt64 => Value::uinteger(le!(u64), dt),
        DType::Half => Value::number(dt, jdai::dtype::half_to_f32(le!(u16)) as f64),
        DType::Single => Value::number(dt, le!(f32) as f64),
        DType::Double => Value::number(dt, le!(f64)),
        DType::Bool => Value::Bool(b[0] != 0),
        DType::Char => Value::string_bytes([b[0]]),
        DType::Byte => Value::uinteger(b[0] as u64, DType::UInt8),
    }
}

/// The row-major form of an N-D array (the same array when it already is).
pub fn row_major(a: &Arc<NdArray>) -> Arc<NdArray> {
    if a.order == Order::RowMajor || a.order_free() {
        a.clone()
    } else {
        Arc::new(a.to_order(Order::RowMajor))
    }
}

/// Length of the first axis.
pub fn nd_len(a: &NdArray) -> usize {
    a.dims.first().copied().unwrap_or(0) as usize
}

/// The most lists an array without elements may stand for, as in jdai-rs.
const MAX_EMPTY_ROWS: u64 = 1 << 20;

/// An error when `a` has no elements and yet stands for more than 2^20 lists:
/// a file of a few bytes can declare 1000000000 x 0, which is a billion `[]`.
pub fn check_rows(a: &NdArray) -> Res<()> {
    if !a.dims.contains(&0) {
        return Ok(());
    }
    let (mut rows, mut lists) = (1u64, 0u64);
    for &d in a.dims.iter().take_while(|&&d| d != 0) {
        rows = rows.saturating_mul(d);
        lists = lists.saturating_add(rows);
    }
    if lists <= MAX_EMPTY_ROWS {
        return Ok(());
    }
    let dims: Vec<String> = a.dims.iter().map(u64::to_string).collect();
    Err(Exn::msg(format!(
        "Array of dimensions {} has too many empty rows",
        dims.join("x")
    )))
}

/// The product of dimensions; beside a 0 the others may be of any size, and
/// wrap, as no byte is addressed then.
fn count(dims: &[u64]) -> usize {
    dims.iter().fold(1, |n, &d| n.wrapping_mul(d as usize))
}

/// Item `i` of the first axis: a scalar for a 1-D array, else an N-D slice.
pub fn nd_item(a: &Arc<NdArray>, i: usize) -> Value {
    let a = row_major(a);
    let es = a.elem_size();
    if a.dims.len() <= 1 {
        let b = &a.bytes()[i * es..(i + 1) * es];
        if a.complex {
            let h = a.dtype.size();
            return Value::map(vec![
                ("re", read_elem(a.dtype, &b[..h])),
                ("im", read_elem(a.dtype, &b[h..])),
            ]);
        }
        return read_elem(a.dtype, b);
    }
    let sub: Vec<u64> = a.dims[1..].to_vec();
    let stride: usize = count(&sub).wrapping_mul(es);
    let bytes = a.bytes()[i * stride..(i + 1) * stride].to_vec();
    match NdArray::from_bytes(a.dtype, sub, Order::RowMajor, a.complex, bytes) {
        Ok(n) => Value::Nd(Arc::new(n)),
        Err(_) => Value::Null,
    }
}

/// Items `lo..hi` of the first axis as an N-D array.
pub fn nd_slice(a: &Arc<NdArray>, lo: usize, hi: usize) -> Value {
    let a = row_major(a);
    let es = a.elem_size();
    let stride: usize = count(&a.dims[1..]).wrapping_mul(es);
    let mut dims = a.dims.clone();
    dims[0] = (hi - lo) as u64;
    let bytes = a.bytes()[lo * stride..hi * stride].to_vec();
    match NdArray::from_bytes(a.dtype, dims, Order::RowMajor, a.complex, bytes) {
        Ok(n) => Value::Nd(Arc::new(n)),
        Err(_) => Value::Null,
    }
}

/// Every first-axis item of an N-D array; an error for too many empty rows
/// ([`check_rows`]).
pub fn try_nd_items(a: &Arc<NdArray>) -> Res<Vec<Value>> {
    check_rows(a)?;
    let r = row_major(a);
    Ok((0..nd_len(&r)).map(|i| nd_item(&r, i)).collect())
}

/// An N-D array as plain nested lists (recursively).
pub fn try_nd_to_list(a: &Arc<NdArray>) -> Res {
    Ok(list(
        try_nd_items(a)?
            .into_iter()
            .map(|v| match &v {
                Value::Nd(n) => try_nd_to_list(n),
                _ => Ok(v),
            })
            .collect::<Res<_>>()?,
    ))
}

/// The items of a list or an N-D array; None for anything else, an error for
/// an array of too many empty rows ([`check_rows`]).
pub fn try_items(v: &Value) -> Res<Option<std::borrow::Cow<'_, [Value]>>> {
    Ok(match v {
        Value::Array(r) => Some(std::borrow::Cow::Borrowed(&r.items)),
        Value::Nd(a) => Some(std::borrow::Cow::Owned(try_nd_items(a)?)),
        _ => None,
    })
}

/// [`try_nd_items`], and none for an array of too many empty rows.
#[deprecated(since = "0.3.1", note = "use try_nd_items")]
pub fn nd_items(a: &Arc<NdArray>) -> Vec<Value> {
    try_nd_items(a).unwrap_or_default()
}

/// [`try_nd_to_list`], and `[]` for an array of too many empty rows.
#[deprecated(since = "0.3.1", note = "use try_nd_to_list")]
pub fn nd_to_list(a: &Arc<NdArray>) -> Value {
    try_nd_to_list(a).unwrap_or_else(|_| list(vec![]))
}

/// [`try_items`], and None for an array of too many empty rows.
#[deprecated(since = "0.3.1", note = "use try_items")]
pub fn items(v: &Value) -> Option<std::borrow::Cow<'_, [Value]>> {
    try_items(v).unwrap_or_default()
}

/// Array length (list or N-D).
pub fn arr_len(v: &Value) -> Option<usize> {
    match v {
        Value::Array(r) => Some(r.items.len()),
        Value::Nd(a) => Some(nd_len(a)),
        _ => None,
    }
}

/// An array value with a records flag carried over from `like`.
pub fn list_like(like: &Value, items: Vec<Value>) -> Value {
    match like {
        Value::Array(r) if r.records => Value::Array(Arc::new(Recs::records(items))),
        _ => list(items),
    }
}

// ---- objects ------------------------------------------------------------

/// Member lookup.
pub fn obj_get<'a>(m: &'a Members, k: &[u8]) -> Option<&'a Value> {
    m.get(k)
}

/// Insert or replace a member, keeping insertion order.
pub fn obj_set(m: &mut Members, k: &[u8], v: Value) {
    m.insert(Key::from(k), v);
}

/// The keys sorted by bytes (jq's `keys` order).
pub fn sorted_members(m: &[(Key, Value)]) -> Vec<&(Key, Value)> {
    let mut v: Vec<_> = m.iter().collect();
    v.sort_by(|a, b| a.0.as_bytes().cmp(b.0.as_bytes()));
    v
}

// ---- ordering -------------------------------------------------------------

/// The items of an array, made one at a time.
enum Rows<'a> {
    List(&'a [Value]),
    Nd(Arc<NdArray>),
}

impl<'a> Rows<'a> {
    fn of(v: &'a Value) -> Rows<'a> {
        match v {
            Value::Array(r) => Rows::List(&r.items),
            Value::Nd(a) => Rows::Nd(row_major(a)),
            _ => Rows::List(&[]),
        }
    }

    fn len(&self) -> usize {
        match self {
            Rows::List(x) => x.len(),
            Rows::Nd(a) => nd_len(a),
        }
    }

    fn same(&self) -> bool {
        matches!(self, Rows::Nd(a) if a.dims.contains(&0))
    }

    fn get(&self, i: usize) -> std::borrow::Cow<'a, Value> {
        match self {
            Rows::List(x) => std::borrow::Cow::Borrowed(&x[i]),
            Rows::Nd(a) => std::borrow::Cow::Owned(nd_item(a, i)),
        }
    }
}

/// jq's total order.
pub fn cmp(a: &Value, b: &Value) -> Ordering {
    crate::deep(|| {
        let (ra, rb) = (type_rank(a), type_rank(b));
        if ra != rb {
            return ra.cmp(&rb);
        }
        match (a, b) {
            (Value::String(x), Value::String(y)) => x.as_ref().cmp(y.as_ref()),
            (Value::Number(_) | Value::BigNum(_), _) => {
                if let (Some(x), Some(y)) = (as_i128(a), as_i128(b)) {
                    return x.cmp(&y);
                }
                if matches!(a, Value::BigNum(_)) || matches!(b, Value::BigNum(_)) {
                    if let Some(o) = int_text(a)
                        .zip(int_text(b))
                        .and_then(|(x, y)| cmp_int_text(&x, &y))
                    {
                        return o;
                    }
                }
                let (x, y) = (as_f64(a).unwrap_or(f64::NAN), as_f64(b).unwrap_or(f64::NAN));
                // jq: nan < any number
                match (x.is_nan(), y.is_nan()) {
                    (true, true) => Ordering::Less,
                    (true, false) => Ordering::Less,
                    (false, true) => Ordering::Greater,
                    _ => x.partial_cmp(&y).unwrap_or(Ordering::Equal),
                }
            }
            (Value::Array(_) | Value::Nd(_), _) => {
                let (x, y) = (Rows::of(a), Rows::of(b));
                // the rows of an array without elements are all the same
                let n = if x.same() && y.same() { 1 } else { usize::MAX };
                for i in 0..n.min(x.len()).min(y.len()) {
                    let o = cmp(&x.get(i), &y.get(i));
                    if o != Ordering::Equal {
                        return o;
                    }
                }
                x.len().cmp(&y.len())
            }
            (Value::Object(x), Value::Object(y)) => {
                let (sx, sy) = (sorted_members(x), sorted_members(y));
                let kx: Vec<&[u8]> = sx.iter().map(|e| e.0.as_bytes()).collect();
                let ky: Vec<&[u8]> = sy.iter().map(|e| e.0.as_bytes()).collect();
                let o = kx.cmp(&ky);
                if o != Ordering::Equal {
                    return o;
                }
                for (p, q) in sx.iter().zip(sy.iter()) {
                    let o = cmp(&p.1, &q.1);
                    if o != Ordering::Equal {
                        return o;
                    }
                }
                Ordering::Equal
            }
            (Value::Ext(x), Value::Ext(y)) => (x.type_id, &x.bytes).cmp(&(y.type_id, &y.bytes)),
            _ => Ordering::Equal,
        }
    })
}

/// jq equality (`==`); unlike [`cmp`], nan != nan.
pub fn equal(a: &Value, b: &Value) -> bool {
    if let (Some(x), Some(y)) = (as_f64(a), as_f64(b)) {
        if x.is_nan() || y.is_nan() {
            return false;
        }
    }
    cmp(a, b) == Ordering::Equal
}

// ---- arithmetic --------------------------------------------------------

/// `a + b`
/// `a + b` with `a` owned: an array or object not shared elsewhere grows in
/// place (`reduce ... ([]; . + [$x])` stays linear).
pub fn add_owned(a: Value, b: &Value) -> Res {
    match (a, b) {
        (Value::Array(mut r), Value::Array(_) | Value::Nd(_)) => {
            Arc::make_mut(&mut r)
                .items
                .extend(try_items(b)?.unwrap_or_default().iter().cloned());
            Ok(Value::Array(r))
        }
        (Value::Object(mut m), Value::Object(y)) => {
            let mm = Arc::make_mut(&mut m);
            for (k, v) in y.iter() {
                obj_set(mm, k.as_bytes(), v.clone());
            }
            Ok(Value::Object(m))
        }
        (Value::String(mut x), Value::String(y)) => {
            x.append(y);
            Ok(Value::String(x))
        }
        (a, b) => add(&a, b),
    }
}

pub fn add(a: &Value, b: &Value) -> Res {
    match (a, b) {
        (Value::Null, x) | (x, Value::Null) => Ok(x.clone()),
        (Value::Number(_) | Value::BigNum(_), Value::Number(_) | Value::BigNum(_)) => {
            Ok(num(as_f64(a).unwrap() + as_f64(b).unwrap()))
        }
        (Value::String(x), Value::String(y)) => {
            let mut v = x.to_vec();
            v.extend_from_slice(y);
            Ok(Value::string_bytes(v))
        }
        (Value::Array(_) | Value::Nd(_), Value::Array(_) | Value::Nd(_)) => {
            let mut v = try_items(a)?.unwrap().into_owned();
            v.extend(try_items(b)?.unwrap().iter().cloned());
            Ok(list_like(a, v))
        }
        (Value::Object(x), Value::Object(y)) => {
            let mut m = x.as_ref().clone();
            for (k, v) in y.iter() {
                obj_set(&mut m, k.as_bytes(), v.clone());
            }
            Ok(Value::Object(Arc::new(m)))
        }
        _ => Err(Exn::msg(format!(
            "{} and {} cannot be added",
            desc(a),
            desc(b)
        ))),
    }
}

/// `a - b`
pub fn sub(a: &Value, b: &Value) -> Res {
    match (a, b) {
        (Value::Number(_) | Value::BigNum(_), Value::Number(_) | Value::BigNum(_)) => {
            Ok(num(as_f64(a).unwrap() - as_f64(b).unwrap()))
        }
        (Value::Array(_) | Value::Nd(_), Value::Array(_) | Value::Nd(_)) => {
            let rm = try_items(b)?.unwrap();
            let v: Vec<Value> = try_items(a)?
                .unwrap()
                .iter()
                .filter(|x| !rm.iter().any(|y| equal(x, y)))
                .cloned()
                .collect();
            Ok(list_like(a, v))
        }
        _ => Err(Exn::msg(format!(
            "{} and {} cannot be subtracted",
            desc(a),
            desc(b)
        ))),
    }
}

fn deep_merge(a: &Members, b: &Members) -> Value {
    crate::deep(|| {
        let mut m = a.clone();
        for (k, v) in b {
            let nv = match (obj_get(&m, k.as_bytes()), v) {
                (Some(Value::Object(x)), Value::Object(y)) => deep_merge(x, y),
                _ => v.clone(),
            };
            obj_set(&mut m, k.as_bytes(), nv);
        }
        Value::Object(Arc::new(m))
    })
}

/// The longest string `*` makes (jq's limit, about 2 GB).
const MAX_REPEAT: f64 = i32::MAX as f64;

fn repeat(st: &[u8], n: f64) -> Res {
    if n < 0.0 || n.is_nan() {
        return Ok(Value::Null);
    }
    let n = n.floor();
    if st.len() as f64 * n > MAX_REPEAT {
        return Err(Exn::msg("Repeat string result too long"));
    }
    let n = n as usize;
    // reserved fallibly: too little memory is an error, not an abort
    let mut out: Vec<u8> = Vec::new();
    if out.try_reserve_exact(st.len() * n).is_err() {
        return Err(Exn::msg("Repeat string result too long"));
    }
    for _ in 0..n {
        out.extend_from_slice(st);
    }
    Ok(Value::string_bytes(out))
}

/// `a * b`
pub fn mul(a: &Value, b: &Value) -> Res {
    match (a, b) {
        (Value::Number(_) | Value::BigNum(_), Value::Number(_) | Value::BigNum(_)) => {
            Ok(num(as_f64(a).unwrap() * as_f64(b).unwrap()))
        }
        (Value::String(x), Value::Number(_) | Value::BigNum(_)) => repeat(x, as_f64(b).unwrap()),
        (Value::Number(_) | Value::BigNum(_), Value::String(x)) => repeat(x, as_f64(a).unwrap()),
        (Value::Object(x), Value::Object(y)) => Ok(deep_merge(x, y)),
        _ => Err(Exn::msg(format!(
            "{} and {} cannot be multiplied",
            desc(a),
            desc(b)
        ))),
    }
}

/// `a / b`
pub fn div(a: &Value, b: &Value) -> Res {
    match (a, b) {
        (Value::Number(_) | Value::BigNum(_), Value::Number(_) | Value::BigNum(_)) => {
            let y = as_f64(b).unwrap();
            if y == 0.0 {
                return Err(Exn::msg(format!(
                    "{} and {} cannot be divided because the divisor is zero",
                    desc(a),
                    desc(b)
                )));
            }
            Ok(num(as_f64(a).unwrap() / y))
        }
        (Value::String(x), Value::String(y)) => Ok(split_str(x, y)),
        _ => Err(Exn::msg(format!(
            "{} and {} cannot be divided",
            desc(a),
            desc(b)
        ))),
    }
}

/// `split/1` on bytes.
pub fn split_str(x: &[u8], sep: &[u8]) -> Value {
    if x.is_empty() {
        return list(vec![]);
    }
    let mut out = Vec::new();
    if sep.is_empty() {
        // jq 1.7: split("") splits into characters
        for c in String::from_utf8_lossy(x).chars() {
            out.push(Value::string(c.to_string()));
        }
        return list(out);
    }
    let mut st = 0;
    let mut i = 0;
    while i + sep.len() <= x.len() {
        if &x[i..i + sep.len()] == sep {
            out.push(Value::string_bytes(&x[st..i]));
            i += sep.len();
            st = i;
        } else {
            i += 1;
        }
    }
    out.push(Value::string_bytes(&x[st..]));
    list(out)
}

fn to_intmax(f: f64) -> i64 {
    if f.is_nan() {
        0
    } else {
        f as i64
    }
}

/// `a % b`
pub fn rem(a: &Value, b: &Value) -> Res {
    match (a, b) {
        (Value::Number(_) | Value::BigNum(_), Value::Number(_) | Value::BigNum(_)) => {
            let (x, y) = (as_f64(a).unwrap(), as_f64(b).unwrap());
            if x.is_nan() || y.is_nan() {
                return Ok(num(f64::NAN));
            }
            let yi = to_intmax(y);
            if yi == 0 {
                return Err(Exn::msg(format!(
                    "{} and {} cannot be divided (remainder) because the divisor is zero",
                    desc(a),
                    desc(b)
                )));
            }
            let xi = to_intmax(x);
            Ok(num(((xi as i128) % (yi.unsigned_abs() as i128)) as f64))
        }
        _ => Err(Exn::msg(format!(
            "{} and {} cannot be divided (remainder)",
            desc(a),
            desc(b)
        ))),
    }
}

/// The text of a number that keeps more than a double does: a decimal's
/// spelling, or an integer beyond 2^53.
fn exact_text(v: &Value) -> Option<String> {
    match v {
        Value::BigNum(b) => Some(String::from_utf8_lossy(b).into_owned()),
        Value::Number(n) if n.is_integer() && n.as_f64().abs() >= 9007199254740992.0 => {
            Some(crate::fmt::fmt_number(v))
        }
        _ => None,
    }
}

/// Negation; exact, as in jq 1.8 (`-(1.000)` is `-1.000`).
pub fn neg(a: &Value) -> Res {
    match a {
        Value::Number(_) | Value::BigNum(_) => Ok(match exact_text(a) {
            Some(t) => crate::parse::number_literal(&match t.strip_prefix('-') {
                Some(t) => t.to_string(),
                None => format!("-{t}"),
            }),
            None => num(-as_f64(a).unwrap()),
        }),
        _ => Err(Exn::msg(format!("{} cannot be negated", desc(a)))),
    }
}

// ---- indexing -------------------------------------------------------------

/// The `start` and `end` of a slice object (`{"start": 1, "end": null}`);
/// jq refuses one that lacks either.
pub fn slice_keys(o: &Members) -> Res<(Value, Value)> {
    match (obj_get(o, b"start"), obj_get(o, b"end")) {
        (Some(a), Some(b)) => Ok((a.clone(), b.clone())),
        _ => Err(Exn::msg(SLICE_INDICES)),
    }
}

const SLICE_INDICES: &str = "Array/string slice indices must be integers";

/// Normalize a (possibly negative, fractional) array index.
fn norm_index(len: usize, f: f64) -> Option<usize> {
    let i = f.floor();
    let i = if i < 0.0 { i + len as f64 } else { i };
    (i >= 0.0 && i < len as f64).then_some(i as usize)
}

/// `t[k]` (also `.k`).
pub fn index(t: &Value, k: &Value) -> Res {
    match (t, k) {
        (Value::Object(m), Value::String(key)) => {
            Ok(obj_get(m, key).cloned().unwrap_or(Value::Null))
        }
        (Value::Array(r), Value::Number(_) | Value::BigNum(_)) => {
            let f = as_f64(k).unwrap();
            if f.is_nan() {
                return Ok(Value::Null);
            }
            Ok(norm_index(r.items.len(), f)
                .map(|i| r.items[i].clone())
                .unwrap_or(Value::Null))
        }
        (Value::Nd(a), Value::Number(_) | Value::BigNum(_)) => {
            let f = as_f64(k).unwrap();
            if f.is_nan() {
                return Ok(Value::Null);
            }
            Ok(norm_index(nd_len(a), f)
                .map(|i| nd_item(a, i))
                .unwrap_or(Value::Null))
        }
        (
            Value::Null,
            Value::String(_) | Value::Number(_) | Value::BigNum(_) | Value::Object(_),
        ) => Ok(Value::Null),
        (Value::Array(_) | Value::Nd(_) | Value::String(_), Value::Object(o)) => {
            let (st, en) = slice_keys(o)?;
            slice(t, &st, &en)
        }
        (Value::Array(_) | Value::Nd(_), Value::Array(_) | Value::Nd(_)) => indices(t, k),
        _ => Err(cannot_index(t, k)),
    }
}

/// jq's error for a key a value cannot have: `Cannot index array with string ("a")`.
pub fn cannot_index(t: &Value, k: &Value) -> Exn {
    Exn::msg(format!("Cannot index {} with {}", type_name(t), desc(k)))
}

/// `indices` of a sub-array.
pub fn indices(t: &Value, k: &Value) -> Res {
    let (a, b) = (try_items(t)?.unwrap(), try_items(k)?.unwrap());
    if b.is_empty() {
        return Ok(list(vec![]));
    }
    let mut out = Vec::new();
    if a.len() >= b.len() {
        for i in 0..=a.len() - b.len() {
            if (0..b.len()).all(|j| equal(&a[i + j], &b[j])) {
                out.push(num(i as f64));
            }
        }
    }
    Ok(list(out))
}

/// Resolve slice bounds as jq does (clamped, floor/ceil for fractions).
pub fn slice_bounds(len: usize, lo: &Value, hi: &Value) -> Res<(usize, usize)> {
    let l = len as f64;
    let get = |v: &Value, def: f64, up: bool| -> Res<f64> {
        match v {
            Value::Null => Ok(def),
            Value::Number(_) | Value::BigNum(_) => {
                let mut f = as_f64(v).unwrap();
                if f.is_nan() {
                    return Ok(def);
                }
                if f < 0.0 {
                    f += l;
                }
                f = if up { f.ceil() } else { f.floor() };
                Ok(f.clamp(0.0, l))
            }
            _ => Err(Exn::msg(SLICE_INDICES)),
        }
    };
    let a = get(lo, 0.0, false)?;
    let b = get(hi, l, true)?;
    let b = if b < a { a } else { b };
    Ok((a as usize, b as usize))
}

/// `t[lo:hi]`
pub fn slice(t: &Value, lo: &Value, hi: &Value) -> Res {
    match t {
        Value::Null => Ok(Value::Null),
        Value::Array(r) => {
            let (a, b) = slice_bounds(r.items.len(), lo, hi)?;
            Ok(list_like(t, r.items[a..b].to_vec()))
        }
        Value::Nd(n) => {
            let (a, b) = slice_bounds(nd_len(n), lo, hi)?;
            Ok(nd_slice(n, a, b))
        }
        Value::String(st) => {
            // slices count code points
            let text = String::from_utf8_lossy(st);
            if text.is_ascii() {
                let (a, b) = slice_bounds(text.len(), lo, hi)?;
                return Ok(Value::string(&text[a..b]));
            }
            let (a, b) = slice_bounds(text.chars().count(), lo, hi)?;
            let from = |t: &str, n: usize| t.char_indices().nth(n).map_or(t.len(), |(i, _)| i);
            let start = from(&text, a);
            let end = start + from(&text[start..], b - a);
            Ok(Value::string(&text[start..end]))
        }
        _ => Err(cannot_index(
            t,
            &Value::map(vec![("start", lo.clone()), ("end", hi.clone())]),
        )),
    }
}

/// `t[lo:hi]` of an owned value: a list nothing else holds is cut in place.
pub fn slice_owned(mut t: Value, lo: &Value, hi: &Value) -> Res {
    if let Value::Array(r) = &mut t {
        if let Some(r) = Arc::get_mut(r) {
            let (a, b) = slice_bounds(r.items.len(), lo, hi)?;
            r.items.truncate(b);
            r.items.drain(..a);
            return Ok(t);
        }
    }
    slice(&t, lo, hi)
}

/// `length`
pub fn length(v: &Value) -> Res {
    Ok(match v {
        Value::Null => num(0.0),
        Value::Bool(_) => {
            return Err(Exn::msg(format!("{} has no length", desc(v))));
        }
        Value::Number(_) | Value::BigNum(_) => match exact_text(v) {
            Some(t) => crate::parse::number_literal(t.trim_start_matches('-')),
            None => num(as_f64(v).unwrap().abs()),
        },
        Value::String(b) => num(String::from_utf8_lossy(b).chars().count() as f64),
        Value::Array(r) => num(r.items.len() as f64),
        Value::Nd(a) => num(nd_len(a) as f64),
        Value::Object(m) => num(m.len() as f64),
        Value::Ext(e) => num(e.bytes.len() as f64),
    })
}

/// `keys` (sorted) or `keys_unsorted`.
pub fn keys(v: &Value, sorted: bool) -> Res {
    match v {
        Value::Object(m) => {
            let ks: Vec<Value> = if sorted {
                sorted_members(m)
                    .iter()
                    .map(|e| Value::string_bytes(e.0.as_bytes()))
                    .collect()
            } else {
                m.iter()
                    .map(|e| Value::string_bytes(e.0.as_bytes()))
                    .collect()
            };
            Ok(list(ks))
        }
        Value::Array(_) => Ok(list(
            (0..arr_len(v).unwrap()).map(|i| num(i as f64)).collect(),
        )),
        Value::Nd(a) => {
            check_rows(a)?;
            Ok(list((0..nd_len(a)).map(|i| num(i as f64)).collect()))
        }
        _ => Err(Exn::msg(format!("{} has no keys", desc(v)))),
    }
}

/// `has(k)`
pub fn has(v: &Value, k: &Value) -> Res<bool> {
    match (v, k) {
        (Value::Object(m), Value::String(key)) => Ok(obj_get(m, key).is_some()),
        (Value::Array(_) | Value::Nd(_), Value::Number(_) | Value::BigNum(_)) => {
            let f = as_f64(k).unwrap();
            Ok(f >= 0.0 && f < arr_len(v).unwrap() as f64)
        }
        _ => Err(Exn::msg(format!(
            "Cannot check whether {} has a {} key",
            type_name(v),
            type_name(k)
        ))),
    }
}

/// `contains`
pub fn contains(a: &Value, b: &Value) -> Res<bool> {
    // jq: the two must be of one kind (true and false are two kinds); below
    // the top, values of different kinds are simply not contained
    if type_rank(a) != type_rank(b) {
        return Err(Exn::msg(format!(
            "{} and {} cannot have their containment checked",
            desc(a),
            desc(b)
        )));
    }
    within(a, b)
}

/// Whether `b` is contained in `a`, as jq's `jv_contains`.
fn within(a: &Value, b: &Value) -> Res<bool> {
    crate::deep(|| match (a, b) {
        (Value::Object(x), Value::Object(y)) => {
            for (k, bv) in y.iter() {
                match obj_get(x, k.as_bytes()) {
                    Some(av) if within(av, bv)? => {}
                    _ => return Ok(false),
                }
            }
            Ok(true)
        }
        (Value::Array(_) | Value::Nd(_), Value::Array(_) | Value::Nd(_)) => {
            let (x, y) = (try_items(a)?.unwrap(), try_items(b)?.unwrap());
            'each: for bv in y.iter() {
                for av in x.iter() {
                    if type_rank(av) == type_rank(bv) && within(av, bv)? {
                        continue 'each;
                    }
                }
                return Ok(false);
            }
            Ok(true)
        }
        (Value::String(x), Value::String(y)) => {
            Ok(y.is_empty() || x.windows(y.len()).any(|w| w == y.as_ref()))
        }
        _ => Ok(type_rank(a) == type_rank(b) && equal(a, b)),
    })
}

// ---- number typing at the format boundary ----------------------------------

fn map_numbers(v: &Value, f: &dyn Fn(&Value) -> Option<Value>) -> Value {
    crate::deep(|| match v {
        Value::Number(_) | Value::BigNum(_) => f(v).unwrap_or_else(|| v.clone()),
        Value::Array(r) => Value::Array(Arc::new(Recs {
            items: r.items.iter().map(|x| map_numbers(x, f)).collect(),
            records: r.records,
        })),
        Value::Object(m) => Value::Object(Arc::new(
            m.iter()
                .map(|(k, x)| (k.clone(), map_numbers(x, f)))
                .collect(),
        )),
        _ => v.clone(),
    })
}

/// The smallest BJData integer type holding `i`.
fn smallest_int(i: i64) -> Value {
    let dt = if (0..=255).contains(&i) {
        DType::UInt8
    } else if (-128..=127).contains(&i) {
        DType::Int8
    } else if (-32768..=32767).contains(&i) {
        DType::Int16
    } else if (0..=65535).contains(&i) {
        DType::UInt16
    } else if (i32::MIN as i64..=i32::MAX as i64).contains(&i) {
        DType::Int32
    } else if (0..=u32::MAX as i64).contains(&i) {
        DType::UInt32
    } else {
        DType::Int64
    };
    if dt == DType::UInt8 || dt == DType::UInt16 || dt == DType::UInt32 {
        Value::uinteger(i as u64, dt)
    } else {
        Value::integer(i, dt)
    }
}

/// Whether a big number's text is a decimal (it has a point or an
/// exponent), kept for its spelling, rather than a big integer.
pub fn is_decimal_text(b: &[u8]) -> bool {
    b.iter().any(|c| matches!(c, b'.' | b'e' | b'E'))
}

/// Values about to be written in a binary format: whole doubles (jq numbers)
/// take the smallest integer type; typed numbers keep theirs.
pub fn for_binary(v: &Value) -> Value {
    map_numbers(v, &|x| match x {
        Value::Number(n)
            if n.dtype() == DType::Double
                && !n.is_integer()
                && n.as_f64().fract() == 0.0
                && n.as_f64().abs() < 9.2e18
                && !(n.as_f64() == 0.0 && n.as_f64().is_sign_negative()) =>
        {
            Some(smallest_int(n.as_f64() as i64))
        }
        // a decimal kept for its spelling (`1.000`) is a double in binary
        Value::BigNum(b) if is_decimal_text(b) => as_f64(x).map(num),
        _ => None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_big_number_that_is_not_a_number_has_no_value_not_a_panic() {
        // (found by cargo fuzz) BJData `H` with a payload that is not UTF-8
        let v = Value::BigNum((&[0xfbu8][..]).into());
        assert!(as_f64(&v).is_some_and(f64::is_nan));
        assert!(length(&v).is_ok());
    }

    #[test]
    fn order() {
        let vs = [
            Value::Null,
            Value::Bool(false),
            Value::Bool(true),
            num(-1.0),
            num(2.0),
            s("a"),
            s("b"),
            list(vec![]),
            list(vec![num(1.0)]),
            Value::object(),
        ];
        for w in vs.windows(2) {
            assert_eq!(cmp(&w[0], &w[1]), Ordering::Less, "{:?}", w);
        }
    }

    #[test]
    fn arith() {
        assert_eq!(dump_compact(&add(&num(1.0), &num(2.0)).unwrap()), "3");
        assert_eq!(dump_compact(&rem(&num(-5.0), &num(3.0)).unwrap()), "-2");
        assert_eq!(dump_compact(&rem(&num(5.0), &num(-3.0)).unwrap()), "2");
        // jq 1.7.1: floor(n) copies, null below zero
        assert_eq!(dump_compact(&mul(&s("ab"), &num(0.5)).unwrap()), "\"\"");
        assert_eq!(dump_compact(&mul(&s("ab"), &num(2.7)).unwrap()), "\"abab\"");
        assert!(matches!(mul(&s("ab"), &num(-0.5)).unwrap(), Value::Null));
        match add(&Value::object(), &num(1.0)) {
            Err(Exn::Err(m)) => assert_eq!(
                m.as_str().unwrap(),
                "object ({}) and number (1) cannot be added"
            ),
            _ => panic!(),
        }
    }

    #[test]
    fn nd_view() {
        let a = NdArray::from_bytes(
            DType::UInt8,
            vec![2, 3],
            Order::RowMajor,
            false,
            vec![1, 2, 3, 4, 5, 6],
        )
        .unwrap();
        let v = Value::Nd(Arc::new(a));
        assert_eq!(dump_compact(&v), "[[1,2,3],[4,5,6]]");
        assert_eq!(dump_compact(&index(&v, &num(-1.0)).unwrap()), "[4,5,6]");
        let row = index(&v, &num(1.0)).unwrap();
        assert_eq!(row.dtype(), DType::UInt8);
        assert_eq!(dump_compact(&index(&row, &num(2.0)).unwrap()), "6");
        assert_eq!(dump_compact(&length(&v).unwrap()), "2");
        let cm = NdArray::from_bytes(
            DType::UInt8,
            vec![2, 3],
            Order::ColMajor,
            false,
            vec![1, 4, 2, 5, 3, 6],
        )
        .unwrap();
        assert!(equal(&Value::Nd(Arc::new(cm)), &v));
    }
}
