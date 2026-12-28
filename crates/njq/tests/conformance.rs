// Copyright (c) 2026 Qianqian Fang. All rights reserved.
// Dual-licensed under BSD-3-Clause or GPL-3.0-or-later; see LICENSE_BSD.txt and LICENSE_GPLv3.txt.

//! Runs jq's own test files (tests/{jq,man,onig,manonig,base64,uri,optional}.test, from jq 1.8.2)
//! and njq's (tests/njq.test)
//! through njq-core. A case is program, input, expected outputs; `%%FAIL`
//! cases must fail to compile. The pass count may not drop below the baseline
//! in tests/conformance_baseline.txt; failing cases are listed in
//! target/conformance-<file>.txt.

use std::fmt::Write as _;
use std::path::Path;

use njq_core::builtins::parse_json_text;
use njq_core::val::equal;
use njq_core::{Compiler, Program};

struct Case {
    line: usize,
    prog: String,
    input: Option<String>,
    expected: Vec<String>,
    fail: bool,
}

fn cases(text: &str) -> Vec<Case> {
    let lines: Vec<&str> = text.lines().collect();
    let mut out = Vec::new();
    let mut i = 0;
    while i < lines.len() {
        let l = lines[i];
        if l.trim().is_empty() || l.starts_with('#') {
            i += 1;
            continue;
        }
        let line = i + 1;
        if l.starts_with("%%FAIL") {
            let prog = lines.get(i + 1).copied().unwrap_or("").to_string();
            i += 2;
            while i < lines.len() && !lines[i].trim().is_empty() {
                i += 1;
            }
            out.push(Case {
                line,
                prog,
                input: None,
                expected: vec![],
                fail: true,
            });
            continue;
        }
        let prog = l.to_string();
        let input = lines.get(i + 1).map(|s| s.to_string());
        i += 2;
        let mut expected = Vec::new();
        while i < lines.len() && !lines[i].trim().is_empty() {
            if !lines[i].starts_with('#') {
                expected.push(lines[i].to_string());
            }
            i += 1;
        }
        out.push(Case {
            line,
            prog,
            input,
            expected,
            fail: false,
        });
    }
    out
}

fn compiler(root: &Path) -> Compiler {
    let mut c = Compiler::new();
    c.lib_paths = vec![root.join("tests/modules")];
    c.data_loader = Some(Box::new(|p: &str| {
        let b = std::fs::read(p).map_err(|e| e.to_string())?;
        let mut out = Vec::new();
        let mut at = 0;
        let o = njq_core::builtins::json_read_options();
        while at < b.len() {
            while at < b.len() && b[at].is_ascii_whitespace() {
                at += 1;
            }
            if at >= b.len() {
                break;
            }
            let (v, n) =
                jdai::json::parse_one_at(&b, b.len(), at, &o).map_err(|e| e.to_string())?;
            out.push(v);
            at = n;
        }
        Ok(jdai::Value::list(out))
    }));
    c
}

fn run_case(root: &Path, c: &Case) -> Result<(), String> {
    let globals = vec![(
        "ENV".to_string(),
        jdai::Value::map(vec![("PAGER", jdai::Value::string("less"))]),
    )];
    let compiled = Program::with_compiler(&c.prog, &globals, compiler(root));
    if c.fail {
        return match compiled {
            Err(_) => Ok(()),
            Ok(_) => Err("compiled, but should fail".into()),
        };
    }
    let p = compiled.map_err(|e| format!("compile: {e}"))?;
    let input = parse_json_text(c.input.as_deref().unwrap_or("null"))
        .map_err(|e| format!("bad input: {e}"))?;
    let mut got = Vec::new();
    for r in p.run(input).take(c.expected.len() + 5) {
        match r {
            Ok(v) => got.push(v),
            Err(e) => {
                // jq's test runner ends the outputs at an uncaught error
                if got.len() < c.expected.len() {
                    got.push(jdai::Value::string(format!("<error: {e:?}>")));
                }
                break;
            }
        }
    }
    let exp: Vec<jdai::Value> = c
        .expected
        .iter()
        .map(|e| {
            parse_json_text(e)
                .unwrap_or_else(|_| jdai::Value::string(format!("<bad expected {e}>")))
        })
        .collect();
    let same = got.len() == exp.len()
        && got.iter().zip(&exp).all(|(a, b)| {
            equal(a, b)
                || matches!((njq_core::val::as_f64(a), njq_core::val::as_f64(b)), (Some(x), Some(y)) if x.is_nan() && y.is_nan())
        });
    if same {
        Ok(())
    } else {
        let g: Vec<String> = got.iter().map(njq_core::fmt::dump_compact).collect();
        Err(format!("expected {:?}\n      got {:?}", c.expected, g))
    }
}

fn run_file(root: &Path, name: &str) -> (usize, usize) {
    let text = std::fs::read_to_string(root.join("tests").join(name)).unwrap();
    let cs = cases(&text);
    let mut report = String::new();
    let mut pass = 0;
    let trace = std::env::var_os("NJQ_CONF_TRACE").is_some();
    for c in &cs {
        if trace {
            eprintln!("{name}:{} {}", c.line, c.prog);
        }
        let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| run_case(root, c)))
            .unwrap_or_else(|_| Err("panic".into()));
        match r {
            Ok(()) => pass += 1,
            Err(e) => {
                let _ = writeln!(report, "{name}:{} {}\n      {e}\n", c.line, c.prog);
            }
        }
    }
    let out = root.join("target").join(format!("conformance-{name}.txt"));
    let _ = std::fs::write(&out, &report);
    println!(
        "{name}: {pass}/{} passed (failures in {})",
        cs.len(),
        out.display()
    );
    (pass, cs.len())
}

#[test]
fn jq_conformance() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let base =
        std::fs::read_to_string(root.join("tests/conformance_baseline.txt")).unwrap_or_default();
    for name in [
        "jq.test",
        "man.test",
        "onig.test",
        "manonig.test",
        "base64.test",
        "uri.test",
        "optional.test",
        "njq.test",
    ] {
        let (pass, _) = run_file(&root, name);
        let floor = base
            .lines()
            .find_map(|l| l.strip_prefix(&format!("{name} ")))
            .and_then(|n| n.trim().parse::<usize>().ok())
            .unwrap_or(0);
        assert!(pass >= floor, "{name}: {pass} passed, baseline {floor}");
    }
}
