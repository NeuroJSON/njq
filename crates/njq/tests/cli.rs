// Copyright (c) 2026 Qianqian Fang. All rights reserved.
// Dual-licensed under BSD-3-Clause or GPL-3.0-or-later; see LICENSE_BSD.txt and LICENSE_GPLv3.txt.

//! The njq command line: jq flags, binary formats and typed arrays.

use std::io::Write;
use std::process::{Command, Stdio};

fn njq(args: &[&str], input: &[u8]) -> (Vec<u8>, String, i32) {
    let mut c = Command::new(env!("CARGO_BIN_EXE_njq"))
        .args(args)
        .env_remove("JQ_COLORS")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("njq runs");
    c.stdin.take().unwrap().write_all(input).unwrap();
    let o = c.wait_with_output().unwrap();
    (
        o.stdout,
        String::from_utf8_lossy(&o.stderr).into_owned(),
        o.status.code().unwrap_or(-1),
    )
}

fn text(args: &[&str], input: &str) -> String {
    String::from_utf8(njq(args, input.as_bytes()).0).unwrap()
}

#[test]
fn jq_flags() {
    assert_eq!(
        text(&["."], r#"{"a":[1,{"b":null}]}"#),
        "{\n  \"a\": [\n    1,\n    {\n      \"b\": null\n    }\n  ]\n}\n"
    );
    assert_eq!(text(&["-c", ".a[]"], r#"{"a":[1,"x"]}"#), "1\n\"x\"\n");
    assert_eq!(text(&["-r", ".a[]"], r#"{"a":[1,"x"]}"#), "1\nx\n");
    assert_eq!(text(&["-j", ".[]"], r#"["a","b"]"#), "ab");
    assert_eq!(text(&["-cs", "."], "1 2 3"), "[1,2,3]\n");
    assert_eq!(text(&["-n", "1+1"], ""), "2\n");
    assert_eq!(text(&["-R", "length"], "ab\ncde\n"), "2\n3\n");
    assert_eq!(text(&["-Rs", "."], "a\nb\n"), "\"a\\nb\\n\"\n");
    assert_eq!(
        text(&["-cS", "."], r#"{"b":1,"a":2}"#),
        "{\"a\":2,\"b\":1}\n"
    );
    assert_eq!(text(&["--tab", "."], "[1]"), "[\n\t1\n]\n");
    assert_eq!(text(&["--indent", "1", "."], "[1]"), "[\n 1\n]\n");
    assert_eq!(text(&["-a", "-c", "."], "\"é\""), "\"\\u00e9\"\n");
    assert_eq!(
        text(
            &[
                "-nc",
                "--arg",
                "x",
                "1",
                "--argjson",
                "y",
                "{\"z\":2}",
                "[$x, $y, $ARGS.named.x]"
            ],
            ""
        ),
        "[\"1\",{\"z\":2},\"1\"]\n"
    );
    assert_eq!(
        text(&["-nc", "--args", "$ARGS.positional", "a", "b"], ""),
        "[\"a\",\"b\"]\n"
    );
    assert_eq!(
        text(&["-c", "--stream", "."], "[1,[2]]"),
        "[[0],1]\n[[1,0],2]\n[[1,0]]\n[[1]]\n"
    );
    assert_eq!(text(&["-nc", "[inputs]"], "1 2"), "[1,2]\n");
    assert_eq!(text(&["-c", "[., input]"], "1 2 3 4"), "[1,2]\n[3,4]\n");
}

#[test]
fn exit_codes_and_errors() {
    assert_eq!(njq(&["-e", "."], b"null").2, 1);
    assert_eq!(njq(&["-e", "."], b"1").2, 0);
    assert_eq!(njq(&["-e", "empty"], b"1").2, 4);
    let (_, err, code) = njq(&[".a"], b"1");
    assert_eq!(code, 5);
    assert!(
        err.contains("Cannot index number with string \"a\""),
        "{err}"
    );
    let (_, err, code) = njq(&["]"], b"1");
    assert_eq!(code, 3);
    assert!(err.contains("syntax error"), "{err}");
    let (_, err, code) = njq(&["-n", "\"bye\\n\" | halt_error(1)"], b"");
    assert_eq!((err.as_str(), code), ("bye\n", 1));
}

#[test]
fn binary_round_trips() {
    let doc = r#"{"name":"s01","n":300,"f":2.5,"big":12345678901234567,"m":[1,-2,70000],"t":[true,null]}"#;
    let want = text(&["-c", "."], doc);
    for fmt in ["bjd", "ubj", "msgpack", "yaml"] {
        let (bin, err, code) = njq(&["-O", fmt, "."], doc.as_bytes());
        assert_eq!(code, 0, "{fmt}: {err}");
        let back = String::from_utf8(njq(&["-c", "-I", fmt, "."], &bin).0).unwrap();
        assert_eq!(back, want, "{fmt}");
        // and auto-detected from the bytes (YAML is text, and UBJSON differs from
        // BJData only in byte order: both need -I or a file extension)
        if fmt == "bjd" || fmt == "msgpack" {
            let auto = String::from_utf8(njq(&["-c", "."], &bin).0).unwrap();
            assert_eq!(auto, want, "{fmt} auto");
        }
    }
    // a BJData stream of several documents is several inputs
    let mut two = njq(&["-O", "bjd", "."], b"1").0;
    two.extend(njq(&["-O", "bjd", "."], b"[2]").0);
    assert_eq!(
        String::from_utf8(njq(&["-c", "."], &two).0).unwrap(),
        "1\n[2]\n"
    );
}

#[test]
fn typed_arrays() {
    let (nd, _, _) = njq(&["-O", "bjd", "ndarray(\"uint16\")"], b"[[1,2,3],[4,5,6]]");
    assert_eq!(&nd[..2], b"[$", "an optimized N-D container");
    let q = |f: &str| String::from_utf8(njq(&["-c", f], &nd).0).unwrap();
    assert_eq!(q("[dtype, shape, ndim, numel]"), "[\"uint16\",[2,3],2,6]\n");
    assert_eq!(q(".[1]"), "[4,5,6]\n");
    assert_eq!(q(".[1] | dtype"), "\"uint16\"\n");
    assert_eq!(q(".[1][-1] | [., dtype]"), "[6,\"uint16\"]\n");
    assert_eq!(q("[.[][]] | add"), "21\n");
    assert_eq!(q("map(add)"), "[6,15]\n");
    assert_eq!(q("[.[] | .[1:]]"), "[[2,3],[5,6]]\n");
    assert_eq!(q("(.[0][0] = 9) | dtype"), "\"uint16\"\n");
    assert_eq!(q("(.[0][0] = -1) | dtype"), "null\n");
    assert_eq!(q("reshape([3,2]) | shape"), "[3,2]\n");
    assert_eq!(q("astype(\"double\") | .[0][0] | dtype"), "\"double\"\n");
    assert_eq!(q("tolist | isnd"), "false\n");
    assert_eq!(q("[paths] | length"), "8\n");
    // unchanged arrays are written back typed
    let (back, _, _) = njq(&["-O", "bjd", "."], &nd);
    assert_eq!(back, nd);
    // JSON output of an array: nested lists, or JData with --jdata
    assert_eq!(q("."), "[[1,2,3],[4,5,6]]\n");
    let jd = String::from_utf8(njq(&["-c", "--jdata", "."], &nd).0).unwrap();
    assert!(jd.contains("\"_ArrayType_\":\"uint16\""), "{jd}");
    assert_eq!(text(&["-c", "."], &jd), "[[1,2,3],[4,5,6]]\n");
}

#[test]
fn stdin_is_read_incrementally() {
    use std::io::{BufRead, BufReader, Write};
    let mut c = Command::new(env!("CARGO_BIN_EXE_njq"))
        .args(["-c", "--unbuffered", ".a"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut w = c.stdin.take().unwrap();
    let mut r = BufReader::new(c.stdout.take().unwrap());
    let mut line = String::new();
    // each value is answered before the next one is written
    for k in 1..=3 {
        writeln!(w, "{{\"a\":{k}}}").unwrap();
        w.flush().unwrap();
        line.clear();
        r.read_line(&mut line).unwrap();
        assert_eq!(line, format!("{k}\n"));
    }
    // a value split across writes
    write!(w, "{{\"a\":[1,").unwrap();
    w.flush().unwrap();
    std::thread::sleep(std::time::Duration::from_millis(50));
    writeln!(w, "2]}}").unwrap();
    drop(w);
    line.clear();
    r.read_line(&mut line).unwrap();
    assert_eq!(line, "[1,2]\n");
    assert!(c.wait().unwrap().success());
    // the first of endless inputs
    assert_eq!(text(&["-n", "-c", "first(inputs)"], "1 2 3"), "1\n");
}

#[test]
fn in_place_edits() {
    let dir = std::env::temp_dir().join(format!("njq-ip-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let j = dir.join("a.json");
    let b = dir.join("a.bjd");
    std::fs::write(&j, "{\"a\":1}").unwrap();
    let (bin, _, rc) = njq(&["-O", "bjd", "."], b"{\"a\":1}");
    assert_eq!(rc, 0);
    std::fs::write(&b, &bin).unwrap();
    let (js, bs) = (j.to_str().unwrap(), b.to_str().unwrap());
    let (_, _, rc) = njq(&["--in-place", "-c", ".a += 1", js, bs], b"");
    assert_eq!(rc, 0);
    assert_eq!(std::fs::read_to_string(&j).unwrap(), "{\"a\":2}\n");
    assert_eq!(text(&["-c", ".", bs], ""), "{\"a\":2}\n");
    // a failing run leaves the file as it was
    let (_, err, rc) = njq(&["--in-place", "error(\"x\")", js], b"");
    assert_eq!(rc, 5);
    assert!(err.contains("left unchanged"));
    assert_eq!(std::fs::read_to_string(&j).unwrap(), "{\"a\":2}\n");
    assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 2);
    let (_, _, rc) = njq(&["--in-place", "."], b"");
    assert_eq!(rc, 2);
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn mmap_inputs_read_only_the_leading_path() {
    use jdai::api::{save_bytes, Format, MmapMode, SaveOptions};
    let v = jdai::json::parse(r#"{"a":{"b":[10,20,{"c":"hit"}]},"z":[123456]}"#).unwrap();
    let so = SaveOptions {
        format: Format::Json,
        mmap: MmapMode::On,
        ..Default::default()
    };
    let mut bytes = save_bytes(&v, &so).unwrap();
    // spoil the member the program does not use, keeping the file's length
    let at = bytes.windows(6).rposition(|w| w == b"123456").unwrap();
    bytes[at] = b'x';
    let f = std::env::temp_dir().join(format!("njq-mm-{}.jmat", std::process::id()));
    std::fs::write(&f, &bytes).unwrap();
    let fs = f.to_str().unwrap();
    assert_eq!(text(&["-c", ".a.b[2] | .c", fs], ""), "\"hit\"\n");
    assert_eq!(text(&["-c", ".a | .b[1]", fs], ""), "20\n");
    // the whole document is parsed without the leading path, or with --no-lazy
    let (_, _, rc) = njq(&["-c", ".a.b[2]", "--no-lazy", fs], b"");
    assert_eq!(rc, 2);
    let (_, _, rc) = njq(&["-c", "length", fs], b"");
    assert_eq!(rc, 2);
    std::fs::remove_file(&f).unwrap();
}

#[test]
fn typed_array_fast_paths() {
    let nd = "[range(12)] | ndarray(\"uint8\") | reshape([3,4])";
    let q = |f: &str| text(&["-nc", &format!("{nd} | {f}")], "");
    assert_eq!(q("flatten | [dtype, shape]"), "[\"uint8\",[12]]\n");
    assert_eq!(q("flatten(0) | shape"), "[3,4]\n");
    assert_eq!(
        q("map(map(. * 2)) | [dtype, shape, .[2][3]]"),
        "[\"uint8\",[3,4],22]\n"
    );
    // results that no longer fit the element type widen to doubles
    assert_eq!(
        q("map(map(. * 100)) | [dtype, .[2][3]]"),
        "[\"double\",1100]\n"
    );
    assert_eq!(q("map(tostring) | isnd"), "false\n");
    assert_eq!(
        q("tolist | [isnd, (.[0] | isnd), .[1][1]]"),
        "[false,false,5]\n"
    );
    // add joins arrays and strings in one pass
    assert_eq!(text(&["-nc", "[[1],null,[2,3]] | add"], ""), "[1,2,3]\n");
    assert_eq!(
        text(&["-nc", "[range(3) | tostring] | add"], ""),
        "\"012\"\n"
    );
}

#[test]
fn in_place_updates_never_touch_shared_values() {
    let cases = [
        ("[1,2] | (. + [3]), .", "[1,2,3]\n[1,2]\n"),
        ("[1] as $a | ($a | . + [2]), $a", "[1,2]\n[1]\n"),
        ("{\"a\":1} | (.b = 2), .", "{\"a\":1,\"b\":2}\n{\"a\":1}\n"),
        ("[[1]] | (.[0][0] = 9), .", "[[9]]\n[[1]]\n"),
        ("[1,2] | . + (.,[3])", "[1,2,1,2]\n[1,2,3]\n"),
        (
            "{\"a\":[1]} as $x | reduce (1,2) as $i ($x; .a += [$i]) | [., $x]",
            "[{\"a\":[1,1,2]},{\"a\":[1]}]\n",
        ),
        ("[1,2] | .[] = (3,4)", "[3,3]\n[4,4]\n"),
    ];
    for (q, want) in cases {
        assert_eq!(text(&["-nc", q], ""), want, "{q}");
    }
    // appending in a loop is linear (it took minutes when each step copied)
    let t = std::time::Instant::now();
    let q = "reduce range(100000) as $i ([]; . + [$i]) | length";
    assert_eq!(text(&["-n", q], ""), "100000\n");
    let q = "reduce range(100000) as $i ([]; .[$i] = $i) | length";
    assert_eq!(text(&["-n", q], ""), "100000\n");
    // and so is building an object key by key (jdai indexes large objects)
    let q = "reduce range(100000) as $i ({}; .[$i|tostring] = $i) | length";
    assert_eq!(text(&["-n", q], ""), "100000\n");
    let q = "[range(100000) | {key: tostring, value: .}] | from_entries | .[\"99999\"]";
    assert_eq!(text(&["-n", q], ""), "99999\n");
    assert!(t.elapsed().as_secs() < 20);
}

#[test]
fn man_page_documents_every_option() {
    let (help, _, _) = njq(&["--help"], b"");
    let help = String::from_utf8(help).unwrap();
    let man = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/../../doc/njq.1"))
        .unwrap()
        .replace("\\-", "-");
    let mut seen = 0;
    for w in help.split(|c: char| c.is_whitespace() || c == ',') {
        if w.starts_with("--") && w.len() > 2 {
            assert!(man.contains(w), "doc/njq.1 does not describe {w}");
            seen += 1;
        }
    }
    assert!(seen > 30, "only {seen} options found in --help");
}

/// Every binary fixture of jdai-rs passes through `njq .` as jdai itself
/// rewrites it (the bytes jdaiconv writes): types, N-D arrays, SoA records,
/// compression and extensions are all kept.
#[test]
fn jdai_fixtures_pass_through_unchanged() {
    use jdai::api::{load_bytes, save_bytes, Format, LoadOptions, SaveOptions};
    let root = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../../jdai-rs/crates/jdai/tests/reference"
    );
    let mut files = Vec::new();
    let mut dirs = vec![std::path::PathBuf::from(root)];
    while let Some(d) = dirs.pop() {
        for e in std::fs::read_dir(&d).unwrap() {
            let p = e.unwrap().path();
            if p.is_dir() {
                dirs.push(p);
            } else if matches!(
                p.extension().and_then(|x| x.to_str()),
                Some("bjd" | "msgpack")
            ) {
                files.push(p);
            }
        }
    }
    assert!(files.len() > 50, "fixtures not found under {root}");
    for p in files {
        let (fmt, name) = match p.extension().and_then(|x| x.to_str()) {
            Some("bjd") => (Format::Bjdata, "bjd"),
            _ => (Format::MessagePack, "msgpack"),
        };
        let bytes = std::fs::read(&p).unwrap();
        let lo = LoadOptions {
            format: fmt,
            ..Default::default()
        };
        let so = SaveOptions {
            format: fmt,
            ..Default::default()
        };
        let want = save_bytes(&load_bytes(&bytes, &lo).unwrap(), &so).unwrap();
        let (got, err, rc) = njq(&["-O", name, ".", p.to_str().unwrap()], b"");
        assert_eq!(rc, 0, "{}: {err}", p.display());
        assert!(
            got == want,
            "{} is not written back as jdai writes it",
            p.display()
        );
    }
}

/// `localtime` and `strflocaltime` follow `TZ` as the C library does: the
/// same text as date(1) for zone files and POSIX rules.
#[test]
fn local_time_follows_tz() {
    let fmt = "%Y-%m-%d %H:%M:%S %z %Z %s";
    let zones = [
        "America/New_York",
        "Australia/Sydney",
        "Asia/Kathmandu",
        "Europe/London",
        "EST5EDT,M3.2.0,M11.1.0",
        "<+0330>-3:30",
        "UTC",
    ];
    let times = [
        0i64, 1710053999, 1710054000, 1730613599, 1730613600, 4102444800,
    ];
    let mut checked = 0;
    for z in zones {
        let file = std::path::Path::new("/usr/share/zoneinfo").join(z);
        if z.contains('/') && !file.exists() {
            continue;
        }
        for t in times {
            let Ok(d) = Command::new("date")
                .env("TZ", z)
                .args(["-d", &format!("@{t}"), &format!("+{fmt}")])
                .output()
            else {
                return; // no date(1) to compare with
            };
            if !d.status.success() {
                return; // not GNU date
            }
            let o = Command::new(env!("CARGO_BIN_EXE_njq"))
                .env("TZ", z)
                .args(["-nr", &format!("({t}) | strflocaltime(\"{fmt}\")")])
                .output()
                .unwrap();
            assert_eq!(
                String::from_utf8_lossy(&o.stdout),
                String::from_utf8_lossy(&d.stdout),
                "TZ={z} t={t}"
            );
            checked += 1;
        }
    }
    assert!(checked > 0);
    // localtime is the broken-down local time; mktime stays UTC, as in jq
    let o = Command::new(env!("CARGO_BIN_EXE_njq"))
        .env("TZ", "EST5EDT,M3.2.0,M11.1.0")
        .args(["-nc", "1700000000 | localtime, (localtime | mktime)"])
        .output()
        .unwrap();
    assert_eq!(
        String::from_utf8_lossy(&o.stdout),
        "[2023,10,14,17,13,20,2,317]\n1699982000\n"
    );
}

/// Errors name the input and the lines jq would have read: through the line
/// where the value ends; `<unknown>` before any input.
#[test]
fn error_locations_count_lines_as_jq() {
    let err = |args: &[&str], input: &str| njq(args, input.as_bytes()).1;
    assert_eq!(
        err(&[".a"], "1\n"),
        "njq: error (at <stdin>:1): Cannot index number with string \"a\"\n"
    );
    assert!(err(&[".+1"], "1\n2\n\"x\"").starts_with("njq: error (at <stdin>:2): "));
    assert!(
        err(&[".[0]"], "{\"a\":\n1}\n\n[2,\n3] 4\n5").starts_with("njq: error (at <stdin>:2): ")
    );
    assert!(err(&["-n", "1|.a"], "").starts_with("njq: error (at <unknown>): "));
    assert!(err(&["-s", ".[0].a"], "1\n").starts_with("njq: error (at <stdin>:1): "));
    assert!(err(&["-R", "tonumber"], "a\nb").starts_with("njq: error (at <stdin>:1): "));
    // binary inputs have no lines
    let bjd = njq(&["-O", "bjd", "."], b"1").0;
    let (_, e, _) = njq(&["-I", "bjd", ".a"], &bjd);
    assert!(e.starts_with("njq: error (at <stdin>): "), "{e}");
    let dir = std::env::temp_dir().join(format!("njq-loc-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let f = dir.join("x.json");
    std::fs::write(&f, "[1]\n\n").unwrap();
    let (_, e, _) = njq(&[".a", f.to_str().unwrap()], b"");
    assert_eq!(
        e,
        format!(
            "njq: error (at {}:1): Cannot index array with string \"a\"\n",
            f.display()
        )
    );
    std::fs::remove_dir_all(&dir).unwrap();
}
