// Copyright (c) 2026 Qianqian Fang. All rights reserved.
// Dual-licensed under BSD-3-Clause or GPL-3.0-or-later; see LICENSE_BSD.txt and LICENSE_GPLv3.txt.

//! Mutation fuzzing without extra tools: programs from the jq test corpus and
//! the jdai binary fixtures, with bytes flipped, cut, duplicated and spliced,
//! are run through the njq binary. A Rust panic (exit 101, "panicked") is a
//! failure anywhere; for binary inputs a hang is one too. Each case runs under
//! a memory cap and a time limit. NJQ_FUZZ_N sets the cases per kind
//! (default 300) and NJQ_FUZZ_SEED the seed.

use std::io::Write;
use std::process::{Command, Stdio};

struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        // xorshift64*
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        self.0.wrapping_mul(0x2545_f491_4f6c_dd1d)
    }

    fn below(&mut self, n: usize) -> usize {
        (self.next() % n.max(1) as u64) as usize
    }
}

const TOKENS: &[&[u8]] = &[
    b"[",
    b"]",
    b"{",
    b"}",
    b"(",
    b")",
    b"|",
    b",",
    b".",
    b"..",
    b"?",
    b"//",
    b"$x",
    b"as $x",
    b"reduce",
    b"foreach",
    b"if",
    b"then",
    b"else",
    b"end",
    b"try",
    b"catch",
    b"def f:",
    b";",
    b"\"",
    b"\\(",
    b"@base64",
    b"-1",
    b"1e309",
    b"nan",
    b"null",
    b"label $l",
    b"break $l",
    b"path(",
    b"getpath([0])",
    b"setpath([0];1)",
    b"limit(2;",
    b"[.[]?]",
    b"..|=1",
    b"$__loc__",
];

fn mutate(r: &mut Rng, src: &[u8], corpus: &[Vec<u8>], text: bool) -> Vec<u8> {
    let mut v = src.to_vec();
    for _ in 0..=r.below(4) {
        let at = r.below(v.len() + 1);
        match r.below(6) {
            0 if !v.is_empty() => {
                let i = r.below(v.len());
                v[i] = r.next() as u8;
            }
            1 if !v.is_empty() => {
                let n = r.below(v.len() - at.min(v.len()) + 1);
                v.drain(at.min(v.len())..(at + n).min(v.len()));
            }
            2 => {
                let other = &corpus[r.below(corpus.len())];
                let a = r.below(other.len() + 1);
                let b = (a + r.below(16)).min(other.len());
                v.splice(at..at, other[a..b].iter().copied());
            }
            3 if text => {
                let t = TOKENS[r.below(TOKENS.len())];
                v.splice(at..at, t.iter().copied());
            }
            4 if !v.is_empty() => {
                let a = r.below(v.len());
                let b = (a + r.below(8)).min(v.len());
                let dup: Vec<u8> = v[a..b].to_vec();
                v.splice(at..at, dup);
            }
            _ => v.truncate(at),
        }
    }
    v
}

/// Runs njq under a memory cap and a time limit: (exit code, stderr); code
/// 124 is a timeout.
fn run(args: &[&str], input: &[u8], secs: u32) -> (i32, String) {
    let bin = env!("CARGO_BIN_EXE_njq");
    let mut cmd = Command::new("sh");
    cmd.arg("-c")
        .arg(format!(
            "ulimit -v 2000000 2>/dev/null; exec timeout {secs} \"$0\" \"$@\""
        ))
        .arg(bin)
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped());
    let mut c = cmd.spawn().unwrap();
    let mut w = c.stdin.take().unwrap();
    let data = input.to_vec();
    let t = std::thread::spawn(move || {
        let _ = w.write_all(&data);
    });
    let out = c.wait_with_output().unwrap();
    let _ = t.join();
    (
        out.status.code().unwrap_or(-1),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}

fn settings() -> (usize, u64) {
    let n = std::env::var("NJQ_FUZZ_N")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(300);
    let seed = std::env::var("NJQ_FUZZ_SEED")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(0x5eed_1234_abcd_0001);
    (n, seed)
}

fn panicked(code: i32, err: &str) -> bool {
    code == 101 || err.contains("panicked")
}

#[test]
fn fuzz_programs() {
    let (n, seed) = settings();
    let text = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/../../tests/jq.test"))
        .unwrap();
    let corpus: Vec<Vec<u8>> = text
        .lines()
        .filter(|l| !l.trim().is_empty() && !l.starts_with('#'))
        .map(|l| l.as_bytes().to_vec())
        .collect();
    let mut r = Rng(seed);
    let mut fails = Vec::new();
    // the program goes through a file: it may hold NULs or bytes that are not UTF-8
    let file = std::env::temp_dir().join(format!("njq-fuzz-{}.jq", std::process::id()));
    let path = file.to_str().unwrap().to_string();
    for _ in 0..n {
        let src = &corpus[r.below(corpus.len())];
        let bytes = mutate(&mut r, src, &corpus, true);
        std::fs::write(&file, &bytes).unwrap();
        let prog = String::from_utf8_lossy(&bytes).into_owned();
        let input = &corpus[r.below(corpus.len())];
        // a mutated program may loop forever: a timeout is not a failure
        let (code, err) = run(&["-c", "-f", &path], input, 3);
        if panicked(code, &err) {
            fails.push(format!(
                "program {prog:?} on {:?}: {err}",
                String::from_utf8_lossy(input)
            ));
        }
    }
    assert!(
        fails.is_empty(),
        "{} panics:\n{}",
        fails.len(),
        fails.join("\n")
    );
}

/// Pieces of Oniguruma patterns, joined and mutated into regexes; most land
/// on the backtracking engine (look-around, back-references, atomic groups).
const RE_PARTS: &[&str] = &[
    "a",
    "b",
    "\\d",
    "\\w+",
    ".",
    "(?=",
    "(?!",
    "(?<=",
    "(?<!",
    "(?>",
    "(",
    "(?:",
    "(?<n>",
    ")",
    "|",
    "*",
    "+",
    "?",
    "*?",
    "++",
    "{2,3}",
    "{,2}",
    "\\1",
    "\\k<n>",
    "[a-c]",
    "[^x&&[a-z]]",
    "[[:alpha:]]",
    "^",
    "$",
    "\\b",
    "\\A",
    "\\z",
    "(?i)",
    "(?x) ",
    "é",
    "\\x{1F600}",
    "{",
    "]",
    "\\",
];

#[test]
fn fuzz_regex() {
    let (n, seed) = settings();
    let mut r = Rng(seed ^ 0x7e57);
    let mut fails = Vec::new();
    for _ in 0..n {
        let mut pat = String::new();
        for _ in 0..=r.below(8) {
            pat.push_str(RE_PARTS[r.below(RE_PARTS.len())]);
        }
        let subject: String = (0..r.below(40))
            .map(|_| ['a', 'b', 'c', '1', ' ', 'x', '\n', 'é', 'A'][r.below(9)])
            .collect();
        let flags = ["", "g", "gi", "x", "gn", "s"][r.below(6)];
        let input = json_quote(&subject);
        let (code, err) = run(
            &[
                "-c",
                "--arg",
                "p",
                &pat,
                "--arg",
                "f",
                flags,
                "try [match($p; $f)] catch \"err\", try gsub($p; \"-\") catch \"err\"",
            ],
            input.as_bytes(),
            10,
        );
        if panicked(code, &err) || code == 124 {
            fails.push(format!(
                "pattern {pat:?} flags {flags:?} on {subject:?}: {code} {err}"
            ));
        }
    }
    assert!(
        fails.is_empty(),
        "{} failures:\n{}",
        fails.len(),
        fails.join("\n")
    );
}

/// A JSON string literal.
fn json_quote(s: &str) -> String {
    let mut o = String::from("\"");
    for c in s.chars() {
        match c {
            '"' => o.push_str("\\\""),
            '\\' => o.push_str("\\\\"),
            '\n' => o.push_str("\\n"),
            c => o.push(c),
        }
    }
    o.push('"');
    o
}

#[test]
fn fuzz_binary_inputs() {
    let (n, seed) = settings();
    let root = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../../jdai-rs/crates/jdai/tests/reference"
    );
    let mut corpus: Vec<(Vec<u8>, &str)> = Vec::new();
    let mut dirs = vec![std::path::PathBuf::from(root)];
    while let Some(d) = dirs.pop() {
        for e in std::fs::read_dir(&d).unwrap() {
            let p = e.unwrap().path();
            if p.is_dir() {
                dirs.push(p);
                continue;
            }
            let fmt = match p.extension().and_then(|x| x.to_str()) {
                Some("bjd") => "bjd",
                Some("msgpack") => "msgpack",
                Some("json") => "json",
                _ => continue,
            };
            corpus.push((std::fs::read(&p).unwrap(), fmt));
        }
    }
    assert!(corpus.len() > 50, "fixtures not found under {root}");
    let bytes: Vec<Vec<u8>> = corpus.iter().map(|(b, _)| b.clone()).collect();
    let mut r = Rng(seed ^ 0xb1_0a7);
    let mut fails = Vec::new();
    for _ in 0..n {
        let (src, fmt) = &corpus[r.below(corpus.len())];
        let data = mutate(&mut r, src, &bytes, *fmt == "json");
        let forced = if r.below(2) == 0 { *fmt } else { "auto" };
        let prog = [".", "[paths] | length", "tojson | length", "..|numbers"][r.below(4)];
        let (code, err) = run(&["-I", forced, "-c", prog], &data, 10);
        if panicked(code, &err) || code == 124 {
            let hex: String = data.iter().take(64).map(|b| format!("{b:02x}")).collect();
            fails.push(format!(
                "{fmt} as {forced}, {prog}: exit {code}, {err} (first bytes {hex})"
            ));
        }
    }
    assert!(
        fails.is_empty(),
        "{} failures:\n{}",
        fails.len(),
        fails.join("\n")
    );
}

/// Inputs that random mutation rarely reaches: deep nesting and unbounded
/// recursion end in an error, never in a crash.
#[test]
fn hostile_programs_and_inputs() {
    let deep = |n: usize| format!("{}{}", "[".repeat(n), "]".repeat(n));
    let file = std::env::temp_dir().join(format!("njq-hostile-{}.jq", std::process::id()));
    let path = file.to_str().unwrap().to_string();
    let prog = |src: String| {
        std::fs::write(&file, src).unwrap();
        run(&["-nc", "-f", &path], b"", 30)
    };
    // nesting within the limit runs; beyond it is a syntax error
    assert_eq!(prog(format!("{} | flatten | length", deep(9000))).0, 0);
    let (code, err) = prog(deep(50_000));
    assert_eq!(code, 3, "{err}");
    assert!(err.contains("nests too deeply"), "{err}");
    let interp = |n: usize| format!("\"{}x{}\"", "\\(\"".repeat(n), "\")".repeat(n));
    assert_eq!(prog(interp(5000)).0, 0);
    assert_eq!(prog(interp(20_000)).0, 3);
    assert_eq!(prog(vec!["1"; 9000].join("+")).0, 0);
    // unbounded recursion is a jq error (exit 5), bounded recursion is fine
    let (code, err) = prog("def f: [f]; f".into());
    assert_eq!(code, 5, "{err}");
    assert!(err.contains("Maximum recursion depth exceeded"), "{err}");
    assert_eq!(
        prog("def f: if . < 100000 then .+1|f else . end; 0|f".into()).0,
        0
    );
    let _ = std::fs::remove_file(&file);
    // a deeply nested input is refused by the reader, not a crash
    let (code, _) = run(&["-c", "length"], deep(200_000).as_bytes(), 30);
    assert_eq!(code, 2);
    // binary lengths larger than the data
    let (code, _) = run(
        &["-I", "bjd", "."],
        b"[$U#L\x7f\xff\xff\xff\xff\xff\xff\xff",
        10,
    );
    assert_eq!(code, 2);
    let (code, _) = run(&["-I", "msgpack", "."], b"\xdd\xff\xff\xff\xff", 10);
    assert_eq!(code, 2);
}

/// A few bytes can declare an array of 1000000000 x 0. It loads, and has a
/// length; what would make a billion empty rows of it is an error.
#[test]
fn arrays_of_too_many_empty_rows() {
    let bjd = b"[$U#[l\x00\xCA\x9A\x3BU\x00]";
    let mp = b"\xc1\xCC\x02\x3B\x9A\xCA\x00\x00\x00\x00\x00";
    let json = br#"{"_ArrayType_":"uint8","_ArraySize_":[1000000000,0],"_ArrayData_":[]}"#;
    let inputs: [(&str, &[u8]); 3] = [("bjd", bjd), ("msgpack", mp), ("json", json)];
    let mut fails = Vec::new();
    let mut check = |args: &[&str], input: &[u8], want: i32| {
        let (code, err) = run(args, input, 20);
        if code != want || (code != 0 && !err.contains("too many empty rows")) {
            fails.push(format!("{args:?}: exit {code}: {err}"));
        }
    };
    for (f, input) in inputs {
        for p in [
            ".",
            "{a: [.]}",
            "tojson",
            "tostring",
            "\"\\(.)\"",
            "@json",
            "@html",
            "@csv",
            "[.[]]",
            "[..]",
            "[paths]",
            "[tostream]",
            "[tolist]",
            "{a: .} | tolist",
            "keys",
            "to_entries",
            "map(1)",
            "sort",
            "group_by(.)",
            "unique",
            "reverse",
            "min",
            "max_by(.)",
            "transpose",
            "[.] | flatten",
            ". + [1]",
            "[1] + .",
            "[[1], .] | add",
            ". - [1]",
            "del(.[0])",
            ".[0] = 1",
            ".[0:1] = [1]",
            "indices([1])",
            "contains([[]])",
            "walk(.)",
            "jsonpath(\"$[0]\")",
            "jsonpath(\"$..*\")",
            "implode",
            "mktime",
        ] {
            check(&["-I", f, p], input, 5);
        }
        for p in [
            "length",
            ".[0]",
            ".[5:7]",
            ".[0:0]",
            ". == .",
            ". == []",
            ". < [[1]]",
            "[., .] | sort | length",
            "flatten | length",
            "add",
            "has(7)",
            "shape",
            "try tojson catch .",
            "[debug, stderr] | length",
            "jsonpath(\"$[?length(@) > 1]\")?",
        ] {
            check(&["-I", f, p], input, 0);
        }
        check(&["-I", f, "-O", "bjd", "."], input, 0);
        check(&["-I", f, "--jdata", "."], input, 0);
        let (code, err) = run(&["-I", f, "-c", "--stream", "."], input, 20);
        assert!(
            (1..=5).contains(&code) && err.contains("too many empty rows"),
            "{f}: exit {code}: {err}"
        );
    }
    // dimensions beside the 0 whose product is beyond 64 bits
    for p in [
        "length",
        "add | length",
        "flatten | length",
        "flatten(0) | length",
        ".[0:0]",
        ".[1] | length",
    ] {
        let big =
            br#"{"_ArrayType_":"uint8","_ArraySize_":[0,4294967296,4294967296],"_ArrayData_":[]}"#;
        let (code, err) = run(&["-c", p], big, 20);
        assert!(!panicked(code, &err) && code <= 5, "{p}: {code}: {err}");
    }
    assert!(fails.is_empty(), "{}", fails.join("\n"));
}

/// Programs that once crashed njq (a stack overflow, an abort on a huge
/// allocation, an integer overflow) end with an answer or an error.
#[test]
fn hardening_cases_end_cleanly() {
    let file = std::env::temp_dir().join(format!("njq-harden-{}.jq", std::process::id()));
    let path = file.to_str().unwrap().to_string();
    let cases: &[(&str, Option<&str>)] = &[
        // values nested deeper than the stack: freed, printed, compared, walked
        ("reduce range(150000) as $i (null; [.]) | 1", None),
        (
            "reduce range(150000) as $i (null; [.]) | tojson | length",
            None,
        ),
        ("reduce range(150000) as $i (null; {a: .}) | . == .", None),
        (
            "reduce range(150000) as $i (null; [.]) | flatten | length",
            None,
        ),
        (
            "reduce range(150000) as $i (null; [.]) | tolist | length",
            None,
        ),
        (
            "reduce range(150000) as $i (null; [.]) | . * 1",
            Some("cannot be multiplied"),
        ),
        (
            "reduce range(150000) as $i (null; {a: .}) | contains(.)",
            None,
        ),
        (
            "reduce range(150000) as $i (null; [.]) | ndarray? // 1",
            None,
        ),
        // paths a million steps long
        ("setpath([range(1000000) | 0]; 1) | 1", None),
        (
            "[range(1000000) | 0] as $p | null | setpath($p; 1) | delpaths([$p]) | length",
            None,
        ),
        // patterns and queries nested too deeply: errors
        (
            "\"x\" | test(\"(\" * 200000 + \"x\" + \")\" * 200000)",
            Some("is not a valid regex"),
        ),
        (
            "\"x\" | test(\"[\" * 200000 + \"x\" + \"]\" * 200000)",
            Some("is not a valid regex"),
        ),
        (
            "jsonpath(\"$[?\" + (\"(\" * 200000) + \"@\" + (\")\" * 200000) + \"]\")",
            Some("nest too deeply"),
        ),
        // huge results and indices: errors, not aborts
        ("\"x\" * 1e12", Some("Repeat string result too long")),
        ("\"x\" * infinite", Some("Repeat string result too long")),
        ("null | setpath([536870911]; 1) | length", None),
        ("[1] | .[1e12] = 1", Some("Array index too large")),
        (
            "[range(10)] | ndarray | reshape([4294967296, 4294967296, 0])",
            Some("cannot reshape"),
        ),
        (
            "[1e18,0,1,0,0,0,0,0] | mktime",
            Some("requires parsed datetime inputs"),
        ),
        (
            "jn(2147483647; 1), jn(-2147483648; 1), yn(2147483647; 1)",
            None,
        ),
    ];
    let mut fails = Vec::new();
    for (src, want) in cases {
        std::fs::write(&file, src).unwrap();
        let (code, err) = run(&["-nc", "-f", &path], b"", 120);
        let crashed = panicked(code, &err) || !(0..=5).contains(&code);
        let wrong = want.is_some_and(|w| !err.contains(w));
        if crashed || wrong {
            fails.push(format!(
                "{src}: exit {code}: {}",
                err.lines().next().unwrap_or("")
            ));
        }
    }
    let _ = std::fs::remove_file(&file);
    assert!(fails.is_empty(), "{}", fails.join("\n"));
}
