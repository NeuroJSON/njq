// Copyright (c) 2026 Qianqian Fang. All rights reserved.
// Dual-licensed under BSD-3-Clause or GPL-3.0-or-later; see LICENSE_BSD.txt and LICENSE_GPLv3.txt.

//! The JSONPath Compliance Test Suite (tests/jsonpath-cts.json, BSD-2; see
//! tests/LICENSE.jsonpath-cts): every query must be rejected when the suite
//! says it is invalid, and otherwise select exactly the expected nodes, in
//! order, at the expected Normalized Paths (or one of the allowed orders).

use jdai::Value;
use njq_core::jsonpath;
use njq_core::val::{equal, obj_get, str_of, try_items};

fn list(v: Option<&Value>) -> Vec<Value> {
    v.and_then(|v| try_items(v).unwrap())
        .map(|c| c.into_owned())
        .unwrap_or_default()
}

fn same_list(a: &[Value], b: &[Value]) -> bool {
    a.len() == b.len() && a.iter().zip(b).all(|(x, y)| equal(x, y))
}

#[test]
fn compliance_suite() {
    let path = concat!(env!("CARGO_MANIFEST_DIR"), "/../../tests/jsonpath-cts.json");
    let text = std::fs::read_to_string(path).unwrap();
    let cts = jdai::json::parse(&text).unwrap();
    let Value::Object(top) = &cts else { panic!() };
    let tests = list(obj_get(top, b"tests"));
    let mut fails = Vec::new();
    for t in &tests {
        let Value::Object(t) = t else { continue };
        let name = obj_get(t, b"name").and_then(str_of).unwrap_or_default();
        let sel = obj_get(t, b"selector").and_then(str_of).unwrap_or_default();
        let parsed = jsonpath::parse(&sel);
        if obj_get(t, b"invalid_selector").is_some() {
            if parsed.is_ok() {
                fails.push(format!("{name}: {sel:?} should be invalid"));
            }
            continue;
        }
        let q = match parsed {
            Ok(q) => q,
            Err(e) => {
                fails.push(format!("{name}: {sel:?} rejected: {e}"));
                continue;
            }
        };
        let doc = obj_get(t, b"document").cloned().unwrap_or(Value::Null);
        let got = q.select(&doc);
        let vals: Vec<Value> = got.iter().map(|n| n.0.clone()).collect();
        let paths: Vec<Value> = got
            .iter()
            .map(|n| Value::string(jsonpath::normalized(&n.1).unwrap()))
            .collect();
        let ok = match obj_get(t, b"result") {
            Some(r) => {
                same_list(&vals, &list(Some(r)))
                    && same_list(&paths, &list(obj_get(t, b"result_paths")))
            }
            None => {
                let rs = list(obj_get(t, b"results"));
                let ps = list(obj_get(t, b"results_paths"));
                rs.iter().zip(ps.iter()).any(|(r, p)| {
                    same_list(&vals, &list(Some(r))) && same_list(&paths, &list(Some(p)))
                })
            }
        };
        if !ok {
            fails.push(format!(
                "{name}: {sel:?} gave {} at {}",
                njq_core::fmt::dump_compact(&Value::list(vals)),
                njq_core::fmt::dump_compact(&Value::list(paths))
            ));
        }
    }
    eprintln!(
        "jsonpath-cts: {}/{} passed",
        tests.len() - fails.len(),
        tests.len()
    );
    assert!(
        fails.is_empty(),
        "{} failures:\n{}",
        fails.len(),
        fails.join("\n")
    );
}

/// Queries of the suite, mutated: parsing and evaluating never panic.
#[test]
fn mutated_queries_never_panic() {
    let path = concat!(env!("CARGO_MANIFEST_DIR"), "/../../tests/jsonpath-cts.json");
    let cts = jdai::json::parse(&std::fs::read_to_string(path).unwrap()).unwrap();
    let Value::Object(top) = &cts else { panic!() };
    let tests = list(obj_get(top, b"tests"));
    let sels: Vec<String> = tests
        .iter()
        .filter_map(|t| match t {
            Value::Object(t) => obj_get(t, b"selector")
                .and_then(str_of)
                .map(|s| s.into_owned()),
            _ => None,
        })
        .collect();
    let doc = jdai::json::parse(
        r#"{"a":[1,"x",null,true,{"b":[2,3],"c":{"d":"e"}}],"f":{"g":[[]],"h":1.5},"":0}"#,
    )
    .unwrap();
    let pieces = [
        "$",
        "@",
        ".",
        "..",
        "[",
        "]",
        "?",
        "(",
        ")",
        "!",
        "&&",
        "||",
        "==",
        "<",
        ",",
        ":",
        "*",
        "'",
        "\"",
        "\\",
        "-",
        "0",
        "9007199254740993",
        "length(",
        "match(",
        "value(",
        "count(",
        " ",
        "\u{1F600}",
        "\\u",
        "e",
    ];
    let mut seed = 0x9e37_79b9_7f4a_7c15u64;
    let mut next = |n: usize| {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        (seed % n as u64) as usize
    };
    for _ in 0..20_000 {
        let mut s: Vec<char> = sels[next(sels.len())].chars().collect();
        for _ in 0..=next(3) {
            let at = next(s.len() + 1);
            match next(3) {
                0 if !s.is_empty() && at < s.len() => {
                    s.remove(at);
                }
                _ => {
                    for (k, c) in pieces[next(pieces.len())].chars().enumerate() {
                        s.insert((at + k).min(s.len()), c);
                    }
                }
            }
        }
        let q: String = s.into_iter().collect();
        if let Ok(p) = jsonpath::parse(&q) {
            let _ = p.select(&doc);
        }
    }
}
