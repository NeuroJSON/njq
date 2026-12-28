// Copyright (c) 2026 Qianqian Fang. All rights reserved.
// Dual-licensed under BSD-3-Clause or GPL-3.0-or-later; see LICENSE_BSD.txt and LICENSE_GPLv3.txt.

//! The events of a value (`tostream`, `--stream`): `[path, leaf]` for each
//! scalar and empty container, `[path]` at the end of each container that has
//! members. One event is made at a time.

use std::sync::Arc;

use jdai::value::{Members, NdArray, Recs};
use jdai::Value;

use crate::val::{check_rows, list, nd_item, nd_len, num, row_major, Exn, Res};

enum Kids {
    List(Arc<Recs>),
    Nd(Arc<NdArray>),
    Object(Arc<Members>),
}

impl Kids {
    /// The members of a container that has any.
    fn of(v: &Value) -> Res<Option<Kids>> {
        Ok(match v {
            Value::Array(r) if !r.items.is_empty() => Some(Kids::List(r.clone())),
            Value::Nd(a) if nd_len(a) > 0 => {
                check_rows(a)?;
                Some(Kids::Nd(row_major(a)))
            }
            Value::Object(m) if !m.is_empty() => Some(Kids::Object(m.clone())),
            _ => None,
        })
    }

    /// Member `i`: its key and value.
    fn get(&self, i: usize) -> Option<(Value, Value)> {
        match self {
            Kids::List(r) => r.items.get(i).map(|v| (num(i as f64), v.clone())),
            Kids::Nd(a) => (i < nd_len(a)).then(|| (num(i as f64), nd_item(a, i))),
            Kids::Object(m) => m
                .as_slice()
                .get(i)
                .map(|(k, v)| (Value::String(k.shared().clone().into()), v.clone())),
        }
    }
}

/// The events of one value, in order.
pub struct Events {
    path: Vec<Value>,
    root: Option<Value>,
    stack: Vec<(Kids, usize)>,
    failed: Option<Exn>,
}

impl Events {
    /// The events of `v`, a value at `path` of its document.
    pub fn new(path: Vec<Value>, v: Value) -> Events {
        Events {
            path,
            root: Some(v),
            stack: Vec::new(),
            failed: None,
        }
    }

    /// Why the events ended early, once there are no more: an array of too
    /// many empty rows ([`check_rows`]).
    pub fn error(&mut self) -> Option<Exn> {
        self.failed.take()
    }

    /// The first event of `v` at the current path, or None when it has
    /// members, which are next.
    fn enter(&mut self, v: Value) -> Option<Value> {
        match Kids::of(&v) {
            Ok(Some(k)) => {
                self.stack.push((k, 0));
                None
            }
            Ok(None) => Some(leaf(self.path.clone(), v)),
            Err(e) => {
                self.stack.clear();
                self.failed = Some(e);
                None
            }
        }
    }
}

/// `[path, leaf]`
pub fn leaf(path: Vec<Value>, v: Value) -> Value {
    list(vec![list(path), v])
}

/// `[path]`
pub fn close(path: Vec<Value>) -> Value {
    list(vec![list(path)])
}

impl Iterator for Events {
    type Item = Value;

    fn next(&mut self) -> Option<Value> {
        if let Some(v) = self.root.take() {
            if let Some(e) = self.enter(v) {
                return Some(e);
            }
        }
        loop {
            let (kids, i) = self.stack.last_mut()?;
            let n = *i;
            *i += 1;
            let kid = kids.get(n);
            if n > 0 {
                // the member before this one has ended
                let last = kid.is_none().then(|| self.path.clone());
                self.path.pop();
                if let Some(p) = last {
                    self.stack.pop();
                    return Some(close(p));
                }
            }
            let (k, v) = kid?;
            self.path.push(k);
            if let Some(e) = self.enter(v) {
                return Some(e);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::builtins::parse_json_text;
    use crate::fmt::dump_compact;

    fn ev(path: &str, t: &str) -> String {
        let p = crate::val::try_items(&parse_json_text(path).unwrap())
            .unwrap()
            .unwrap()
            .into_owned();
        Events::new(p, parse_json_text(t).unwrap())
            .map(|e| dump_compact(&e))
            .collect::<Vec<_>>()
            .join(" ")
    }

    #[test]
    fn events_of_values() {
        assert_eq!(ev("[]", "3"), "[[],3]");
        assert_eq!(ev("[]", "{}"), "[[],{}]");
        assert_eq!(
            ev("[]", r#"{"a":[1,{"b":2}],"c":[]}"#),
            r#"[["a",0],1] [["a",1,"b"],2] [["a",1,"b"]] [["a",1]] [["c"],[]] [["c"]]"#
        );
        assert_eq!(ev(r#"["x"]"#, "[1]"), r#"[["x",0],1] [["x",0]]"#);
        assert_eq!(ev(r#"["x"]"#, "null"), r#"[["x"],null]"#);
    }
}
