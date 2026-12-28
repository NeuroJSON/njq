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
    // njq may exit without reading its input (--version, a usage error), so
    // a closed pipe here is not a failure
    if let Err(e) = c.stdin.take().unwrap().write_all(input) {
        assert_eq!(
            e.kind(),
            std::io::ErrorKind::BrokenPipe,
            "writing njq's input: {e}"
        );
    }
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
        err.contains("Cannot index number with string (\"a\")"),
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
        "njq: error (at <stdin>:1): Cannot index number with string (\"a\")\n"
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
            "njq: error (at {}:1): Cannot index array with string (\"a\")\n",
            f.display()
        )
    );
    std::fs::remove_dir_all(&dir).unwrap();
}

/// A fresh scratch directory for one test.
fn scratch(tag: &str) -> std::path::PathBuf {
    let d = std::env::temp_dir().join(format!("njq-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

/// `--slurpfile`, `--rawfile` and data modules read every input format: a
/// JSON file of several values, BJData and MessagePack streams, a JSON-Mmap
/// file; and report a bad or missing file.
#[test]
fn slurpfile_rawfile_and_data_modules() {
    let d = scratch("slurp");
    let p = |n: &str| d.join(n).to_str().unwrap().to_string();
    std::fs::write(p("v.json"), "1 [2] {\"a\":3}\n").unwrap();
    let bjd = njq(&["-O", "bjd", "-c", "."], b"1 [2] {\"a\":3}").0;
    std::fs::write(p("v.bjd"), &bjd).unwrap();
    let mp = njq(&["-O", "msgpack", "-c", "."], b"1 [2] {\"a\":3}").0;
    std::fs::write(p("v.msgpack"), &mp).unwrap();
    let ubj = njq(&["-O", "ubj", "-c", "."], b"1 [2]").0;
    std::fs::write(p("v.ubj"), &ubj).unwrap();
    for f in ["v.json", "v.bjd", "v.msgpack"] {
        assert_eq!(
            text(&["-nc", "--slurpfile", "x", &p(f), "$x"], ""),
            "[1,[2],{\"a\":3}]\n",
            "{f}"
        );
    }
    assert_eq!(
        text(&["-nc", "--slurpfile", "x", &p("v.ubj"), "$x"], ""),
        "[1,[2]]\n"
    );
    assert_eq!(
        text(&["-n", "--rawfile", "x", &p("v.json"), "$x"], ""),
        "\"1 [2] {\\\"a\\\":3}\\n\"\n"
    );
    // a JSON-Mmap file is read whole
    {
        use jdai::api::{save_bytes, Format, MmapMode, SaveOptions};
        let v = jdai::json::parse(r#"{"a":[1,2]}"#).unwrap();
        let so = SaveOptions {
            format: Format::Json,
            mmap: MmapMode::On,
            ..Default::default()
        };
        std::fs::write(p("m.jmat"), save_bytes(&v, &so).unwrap()).unwrap();
        assert_eq!(
            text(&["-nc", "--slurpfile", "x", &p("m.jmat"), "$x[0].a"], ""),
            "[1,2]\n"
        );
    }
    // errors
    std::fs::write(p("bad.json"), "1 {").unwrap();
    let (_, e, c) = njq(&["-n", "--slurpfile", "x", &p("bad.json"), "$x"], b"");
    assert_eq!(c, 2, "{e}");
    assert!(e.contains("bad.json"), "{e}");
    std::fs::write(p("bad.bjd"), b"[$U#U\x05\x01").unwrap();
    assert_eq!(
        njq(&["-n", "--slurpfile", "x", &p("bad.bjd"), "$x"], b"").2,
        2
    );
    assert_eq!(njq(&["-n", "--rawfile", "x", &p("none"), "$x"], b"").2, 2);
    assert_eq!(njq(&["-n", "--slurpfile", "x"], b"").2, 2);
    // data modules, in JSON and in BJData
    std::fs::write(p("data.json"), "{\"k\":1} {\"k\":2}").unwrap();
    std::fs::write(p("bdata.bjd"), &bjd).unwrap();
    assert_eq!(
        text(
            &["-nc", "-L", &p(""), "import \"data\" as $d; $d | map(.k)"],
            ""
        ),
        "[1,2]\n"
    );
    assert_eq!(
        text(
            &[
                "-nc",
                "-L",
                d.to_str().unwrap(),
                "import \"bdata.bjd\" as $b; $b"
            ],
            ""
        ),
        "[1,[2],{\"a\":3}]\n"
    );
    let (_, e, c) = njq(
        &["-n", "-L", d.to_str().unwrap(), "import \"nope\" as $n; $n"],
        b"",
    );
    assert_ne!(c, 0, "{e}");
    std::fs::remove_dir_all(&d).unwrap();
}

/// Options and their errors: output framing, files, compression, colors,
/// version, usage, and failures to read or write.
#[test]
fn options_and_their_errors() {
    let d = scratch("opts");
    let p = |n: &str| d.join(n).to_str().unwrap().to_string();
    // framing
    assert_eq!(njq(&["--seq", "-c", "."], b"1 [2]").0, b"\x1e1\n\x1e[2]\n");
    assert_eq!(njq(&["--raw-output0", "."], b"\"a\" \"b\"").0, b"a\0b\0");
    assert_eq!(text(&["-j", "."], "\"a\" 1"), "a1");
    assert_eq!(text(&["--tab", "."], "[1]"), "[\n\t1\n]\n");
    assert_eq!(text(&["--indent", "1", "."], "[1]"), "[\n 1\n]\n");
    // jq 1.8: no indentation still has the line breaks, -1 is a tab
    assert_eq!(text(&["--indent", "0", "."], "[1, 2]"), "[\n1,\n2\n]\n");
    assert_eq!(
        text(&["--indent", "-1", "."], "[1, 2]"),
        "[\n\t1,\n\t2\n]\n"
    );
    assert_eq!(text(&["--tab", "-c", "."], "[1, 2]"), "[1,2]\n");
    assert_eq!(text(&["-a", "."], "\"é\""), "\"\\u00e9\"\n");
    assert_eq!(
        text(&["-S", "-c", "."], "{\"b\":1,\"a\":2}"),
        "{\"a\":2,\"b\":1}\n"
    );
    let (_, e, c) = njq(&["--indent", "9", "."], b"1");
    assert_eq!(
        (c, e.as_str()),
        (2, "njq: error: --indent takes a number between -1 and 7\n")
    );
    // --jsonargs and --argjson
    assert_eq!(
        text(
            &["-nc", "$ARGS.positional", "--jsonargs", "1", "{\"a\":2}"],
            ""
        ),
        "[1,{\"a\":2}]\n"
    );
    assert_eq!(njq(&["-n", ".", "--jsonargs", "{bad"], b"").2, 2);
    assert_eq!(njq(&["-n", "--argjson", "x", "{bad", "$x"], b"").2, 2);
    // version, usage, unknown options and formats
    let (o, _, c) = njq(&["--version"], b"");
    assert_eq!(c, 0);
    assert!(String::from_utf8(o).unwrap().starts_with("njq-"));
    assert_eq!(njq(&["-V"], b"").2, 0);
    let (_, e, c) = njq(&[], b"");
    assert_eq!(c, 2);
    assert!(e.contains("Usage:"), "{e}");
    let (_, e, c) = njq(&["--bogus", "."], b"");
    assert_eq!(c, 2);
    assert!(e.contains("Unknown option: --bogus"), "{e}");
    let (_, e, c) = njq(&["-I", "nope", "."], b"1");
    assert_eq!(c, 2);
    assert!(e.contains("unknown format: nope"), "{e}");
    // -o picks the format from the extension; compression options pass on
    njq(&["-o", &p("out.bjd"), "."], b"{\"a\":[1,2,3]}");
    assert_eq!(text(&["-c", ".", &p("out.bjd")], ""), "{\"a\":[1,2,3]}\n");
    njq(&["-o", &p("out.txt"), "."], b"[1]");
    assert_eq!(
        std::fs::read_to_string(p("out.txt")).unwrap(),
        "[\n  1\n]\n"
    );
    let big = format!("[{}]", vec!["1.5"; 300].join(","));
    njq(
        &[
            "-O",
            "bjd",
            "-z",
            "zlib",
            "--level",
            "9",
            "-o",
            &p("z.bjd"),
            "ndarray",
        ],
        big.as_bytes(),
    );
    assert_eq!(text(&["-c", "length", &p("z.bjd")], ""), "300\n");
    njq(
        &["-O", "bjd", "--soa", "-o", &p("s.bjd"), "."],
        b"[{\"a\":1,\"b\":2},{\"a\":3,\"b\":4}]",
    );
    assert_eq!(text(&["-c", "map(.a)", &p("s.bjd")], ""), "[1,3]\n");
    let (_, e, c) = njq(&["-o", &p("no/such/dir/x.json"), "."], b"1");
    assert_eq!(c, 2);
    assert!(e.contains("cannot write"), "{e}");
    // colors
    let (o, e, _) = Command::new(env!("CARGO_BIN_EXE_njq"))
        .args(["-C", "-c", "."])
        .env("JQ_COLORS", "garbage!")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map(|mut c| {
            c.stdin
                .take()
                .unwrap()
                .write_all(b"[1,\"a\",null,true,{\"k\":false}]")
                .unwrap();
            let o = c.wait_with_output().unwrap();
            (o.stdout, String::from_utf8_lossy(&o.stderr).into_owned(), 0)
        })
        .unwrap();
    assert!(e.contains("Failed to set $JQ_COLORS"), "{e}");
    assert!(o.starts_with(b"\x1b["), "{o:?}");
    let (o, _, _) = njq(&["-C", "-S", "."], b"{\"b\":[1,{\"a\":\"x\"}],\"a\":null}");
    let s = String::from_utf8(o).unwrap();
    assert!(s.contains("\x1b[") && s.contains("\"a\""), "{s:?}");
    // run-time errors that are not strings, and errors on stderr/debug
    let (_, e, c) = njq(&["-n", "error({\"a\":1})"], b"");
    assert_eq!(c, 5);
    assert_eq!(e, "njq: error (at <unknown>) (not a string): {\"a\":1}\n");
    let (o, e, _) = njq(
        &["-n", "-c", "[1] | stderr, debug, (\"m\" | debug(\"x\"))"],
        b"",
    );
    assert_eq!(String::from_utf8(o).unwrap(), "[1]\n[1]\n\"m\"\n");
    assert!(
        e.contains("[1]") && e.contains("[\"DEBUG:\",[1]]") && e.contains("x"),
        "{e}"
    );
    // halt in the middle of inputs, and a parse error after good input
    assert_eq!(
        njq(&["-c", "if . == 2 then halt else . end"], b"1 2 3").0,
        b"1\n"
    );
    let (o, e, c) = njq(&["-c", "."], b"1 {");
    assert_eq!((o.as_slice(), c), (&b"1\n"[..], 2), "{e}");
    let (_, e, c) = njq(&["-s", "."], b"1 {");
    assert_eq!(c, 2);
    assert!(e.contains("Cannot parse input"), "{e}");
    // --in-place: no files, and a file that cannot be replaced
    assert_eq!(njq(&["--in-place", "."], b"").2, 2);
    std::fs::write(p("ro.json"), "1").unwrap();
    let (_, _, c) = njq(&["--in-place", ".+1", &p("missing.json")], b"");
    assert_eq!(c, 2);
    std::fs::remove_dir_all(&d).unwrap();
}

/// Binary output narrows whole numbers from text to the smallest integer
/// type, keeps a decimal literal a double; text output escapes and colors.
#[test]
fn number_types_escapes_and_lexing() {
    let bjd = njq(
        &["-O", "bjd", "-c", "."],
        b"[200, -100, 40000, -40000, 3000000000, -3000000000, 10000000000, 1.50, 0.5]",
    )
    .0;
    assert_eq!(
        text(
            &["-I", "bjd", "-c", "map(dtype)"],
            std::str::from_utf8(&[]).unwrap()
        ),
        ""
    );
    let (o, _, _) = njq(&["-I", "bjd", "-c", "map(dtype)"], &bjd);
    assert_eq!(
        String::from_utf8(o).unwrap(),
        "[\"uint8\",\"int8\",\"uint16\",\"int32\",\"uint32\",\"int64\",\"int64\",\"double\",\"double\"]\n"
    );
    // escapes in output, and valid colors
    assert_eq!(
        text(&["-c", "."], "\"a\\r\\b\\f\\u0001\""),
        "\"a\\r\\b\\f\\u0001\"\n"
    );
    let o = Command::new(env!("CARGO_BIN_EXE_njq"))
        .args(["-C", "-c", "-n", "[null,false,true,1,\"s\",{\"k\":[]}]"])
        .env("JQ_COLORS", "0;31:0;32:0;33:0;34:0;35:0;36:0;37:1;31")
        .output()
        .unwrap();
    let s = String::from_utf8(o.stdout).unwrap();
    assert!(
        s.contains("\x1b[0;31mnull") && s.contains("\x1b[1;31m"),
        "{s:?}"
    );
    assert!(o.stderr.is_empty());
    // the lexer: errors, escapes, surrogate pairs
    for bad in ["\"abc", "\"\\(1", "\"\\q\"", "\"\\u12\""] {
        assert_eq!(njq(&["-n", bad], b"").2, 3, "{bad}");
    }
    assert_eq!(
        text(
            &[
                "-nc",
                "[\"\\/\", \"\\ud83d\\ude00\", \"\\ud83dx\", \"\\t\\u00e9\"]"
            ],
            ""
        ),
        "[\"/\",\"😀\",\"\u{fffd}x\",\"\\té\"]\n"
    );
}

/// `--stream` gives its events as the text is read: before the input ends,
/// and up to an error; other formats and JData arrays give the same events.
#[test]
fn stream_reads_incrementally() {
    use std::io::{BufRead, BufReader, Write};
    // the events of a document whose end has not been written yet
    let mut c = std::process::Command::new(env!("CARGO_BIN_EXE_njq"))
        .args(["-c", "--stream", "--unbuffered", "."])
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    let mut si = c.stdin.take().unwrap();
    let mut so = BufReader::new(c.stdout.take().unwrap());
    let mut line = String::new();
    si.write_all(b"{\"a\":[1,").unwrap();
    so.read_line(&mut line).unwrap();
    assert_eq!(line, "[[\"a\",0],1]\n");
    si.write_all(b"2]}").unwrap();
    drop(si);
    let rest: Vec<String> = so.lines().map(|l| l.unwrap()).collect();
    assert_eq!(rest, ["[[\"a\",1],2]", "[[\"a\",1]]", "[[\"a\"]]"]);
    assert!(c.wait().unwrap().success());

    // what comes before an error, then the error
    let (o, e, code) = njq(&["-c", "--stream", "."], b"[1,[2,3");
    assert_eq!(String::from_utf8(o).unwrap(), "[[0],1]\n[[1,0],2]\n");
    assert!(e.contains("Cannot parse input"), "{e}");
    assert_eq!(code, 2);
    let (o, e, code) = njq(&["-c", "--stream-errors", "."], b"[\"a\",n]");
    assert_eq!(
        String::from_utf8(o).unwrap(),
        "[[0],\"a\"]\n[\"json: a value was expected at byte 6\",[1]]\n"
    );
    assert_eq!((e.as_str(), code), ("", 0));

    // files longer than the read buffer, error offsets, and line numbers
    let d = scratch("stream");
    let p = |n: &str| d.join(n).to_str().unwrap().to_string();
    let rows: Vec<String> = (0..50_000).map(|i| format!("{{\"i\":{i}}}")).collect();
    let doc = format!("[{}]", rows.join(",\n"));
    std::fs::write(p("big.json"), &doc).unwrap();
    std::fs::write(p("cut.json"), &doc[..doc.len() - 1]).unwrap();
    assert_eq!(
        text(
            &[
                "-n",
                "--stream",
                "reduce (inputs|select(length==2)[1]) as $x (0;.+$x)",
                &p("big.json")
            ],
            ""
        ),
        "1249975000\n"
    );
    assert_eq!(
        text(
            &[
                "-c",
                "--stream",
                "select(.[0][0]==49999 and length==2)|input_line_number",
                &p("big.json")
            ],
            ""
        ),
        "49999\n"
    );
    let (_, e, code) = njq(&["--stream", "empty", &p("cut.json")], b"");
    assert!(e.contains(&format!("at byte {}", doc.len())), "{e}");
    assert_eq!(code, 2);
    assert_eq!(njq(&["--stream", ".", &p("none")], b"").2, 2);

    // JData arrays are decoded, and binary and YAML inputs walked
    let nd = r#"{"x":{"_ArrayType_":"uint8","_ArraySize_":[2],"_ArrayData_":[1,2]},"y":"_Inf_"}"#;
    let want =
        "[[\"x\",0],1]\n[[\"x\",1],2]\n[[\"x\",1]]\n[[\"y\"],1.7976931348623157e+308]\n[[\"y\"]]\n";
    assert_eq!(text(&["-c", "--stream", "."], nd), want);
    assert_eq!(text(&["-c", "tostream"], nd), want);
    let bjd = njq(&["-O", "bjd", "."], nd.as_bytes()).0;
    let walked = njq(&["-c", "--stream", "."], &bjd).0;
    assert_eq!(String::from_utf8(walked).unwrap(), want);
    assert_eq!(
        text(
            &["-c", "--stream", "--raw-jdata", "select(length==2)|.[0]"],
            nd
        )
        .lines()
        .count(),
        5
    );
    assert_eq!(
        text(&["-c", "--stream", "-I", "yaml", "."], "a: 1\n"),
        "[[\"a\"],1]\n[[\"a\"]]\n"
    );
    let bad = r#"[{"_ArrayType_":"uint8","_ArraySize_":[3],"_ArrayData_":[1,2]}]"#;
    assert_eq!(njq(&["--stream", "."], bad.as_bytes()).2, 2);
    std::fs::remove_dir_all(&d).unwrap();
}

#[test]
fn stream_reads_binary_incrementally() {
    use std::io::{BufRead, BufReader, Write};
    // the events of documents whose end has not been written yet
    for (fmt, head, tail) in [
        ("bjd", &b"{U\x01a[$U#U\x02\x01"[..], &b"\x02}"[..]),
        ("ubj", b"{U\x01a[$U#U\x02\x01", b"\x02}"),
        ("msgpack", b"\x81\xa1a\x92\x01", b"\x02"),
    ] {
        let mut c = std::process::Command::new(env!("CARGO_BIN_EXE_njq"))
            .args(["-I", fmt, "-c", "--stream", "--unbuffered", "."])
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        let mut si = c.stdin.take().unwrap();
        let mut so = BufReader::new(c.stdout.take().unwrap());
        let mut line = String::new();
        si.write_all(head).unwrap();
        so.read_line(&mut line).unwrap();
        assert_eq!(line, "[[\"a\",0],1]\n", "{fmt}");
        si.write_all(tail).unwrap();
        drop(si);
        let rest: Vec<String> = so.lines().map(|l| l.unwrap()).collect();
        assert_eq!(rest, ["[[\"a\",1],2]", "[[\"a\",1]]", "[[\"a\"]]"], "{fmt}");
        assert!(c.wait().unwrap().success());
    }

    // a file longer than the read buffer gives the events of its value
    let d = scratch("stream-binary");
    let p = |n: &str| d.join(n).to_str().unwrap().to_string();
    let make = "{t: [range(40000)|{i: ., s: \"n\\(.)\"}], z: [\"_NaN_\", \"x_\"]}";
    for (fmt, more) in [("bjd", ""), ("bjd", "--soa"), ("ubj", ""), ("msgpack", "")] {
        let f = p(&format!("a{more}.{fmt}"));
        let mut a = vec!["-n", "-o", &f, make];
        if !more.is_empty() {
            a.insert(0, more);
        }
        assert_eq!(njq(&a, b"").2, 0);
        let streamed = njq(&["-c", "--stream", ".", &f], b"").0;
        assert!(streamed.len() > 1 << 20);
        assert!(
            streamed == njq(&["-c", "tostream", &f], b"").0,
            "{fmt} {more}"
        );
        // cut short: the events before the cut, then the error
        let b = std::fs::read(&f).unwrap();
        std::fs::write(&f, &b[..b.len() - 1]).unwrap();
        let (o, e, code) = njq(&["-c", "--stream", ".", &f], b"");
        assert!(
            o.len() > 1 << 19 && streamed.starts_with(&o),
            "{fmt} {more}"
        );
        assert!(e.contains("unexpected end of data"), "{e}");
        assert_eq!(code, 2);
        // the offset is that in the file
        assert!(e.contains(&format!("at byte {}", b.len())), "{e}");
    }
    let (o, _, code) = njq(&["-I", "bjd", "-c", "--stream-errors", ".[0]"], b"[U\x01?]");
    assert_eq!(code, 0);
    assert_eq!(
        String::from_utf8(o).unwrap(),
        "[0]\n\"bjdata: an unknown marker 0x3F at byte 4\"\n"
    );

    // records: annotations in them are decoded, and left with --raw-jdata
    let soa = b"[${U\x01v[$S#U\x02U\x05_Inf_U\x01xU\x01bU}#U\x02\x00\x07\x01\x08";
    let get = |more: &[&str]| {
        let mut a = vec!["-I", "bjd", "-c", "--stream", "select(length==2)|.[1]"];
        a.extend(more);
        String::from_utf8(njq(&a, soa).0).unwrap()
    };
    assert_eq!(get(&[]), "1.7976931348623157e+308\n7\n\"x\"\n8\n");
    assert_eq!(get(&["--raw-jdata"]), "\"_Inf_\"\n7\n\"x\"\n8\n");
    std::fs::remove_dir_all(&d).unwrap();
}

#[test]
fn stream_reads_yaml_incrementally() {
    use std::io::{BufRead, BufReader, Write};
    let mut c = std::process::Command::new(env!("CARGO_BIN_EXE_njq"))
        .args(["-I", "yaml", "-c", "--stream", "--unbuffered", "."])
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    let mut si = c.stdin.take().unwrap();
    let mut so = BufReader::new(c.stdout.take().unwrap());
    let mut line = String::new();
    // a line says that the value before it has ended
    si.write_all(b"a:\n  - 1\n  - 2\n").unwrap();
    so.read_line(&mut line).unwrap();
    assert_eq!(line, "[[\"a\",0],1]\n");
    drop(si);
    let rest: Vec<String> = so.lines().map(|l| l.unwrap()).collect();
    assert_eq!(rest, ["[[\"a\",1],2]", "[[\"a\",1]]", "[[\"a\"]]"]);
    assert!(c.wait().unwrap().success());

    let yaml = |a: &[&str], t: &str| {
        let mut v = vec!["-I", "yaml", "-c"];
        v.extend(a);
        text(&v, t)
    };
    // each document is an input
    assert_eq!(
        yaml(&["--stream", "."], "a: 1\n---\n- .inf\n--- x\n"),
        "[[\"a\"],1]\n[[\"a\"]]\n[[0],1.7976931348623157e+308]\n[[0]]\n[[],\"x\"]\n"
    );
    assert_eq!(yaml(&["."], "a: 1\n---\nb: 2\n"), "[{\"a\":1},{\"b\":2}]\n");
    assert_eq!(yaml(&["--stream", "."], ""), "[[],null]\n");
    // aliases and merges
    let t = "d: &d {x: 1, y: 2}\ne:\n  y: 3\n  <<: *d\n  z: *d\n";
    assert_eq!(
        yaml(&["-n", "--stream", "fromstream(inputs)"], t),
        "{\"d\":{\"x\":1,\"y\":2},\"e\":{\"y\":3,\"x\":1,\"z\":{\"x\":1,\"y\":2}}}\n"
    );
    // JData annotations
    let t = "a:\n  _ArrayType_: uint8\n  _ArraySize_: [2]\n  _ArrayData_: [1, 2]\n";
    assert_eq!(
        yaml(&["--stream", "."], t),
        "[[\"a\",0],1]\n[[\"a\",1],2]\n[[\"a\",1]]\n[[\"a\"]]\n"
    );
    assert_eq!(
        yaml(&["--stream", "--raw-jdata", "select(length==2)|.[0][1]"], t),
        "\"_ArrayType_\"\n\"_ArraySize_\"\n\"_ArrayData_\"\n\"_ArrayData_\"\n"
    );

    // a file longer than the read buffer, and where its error is
    let d = scratch("stream-yaml");
    let f = d.join("a.yaml").to_str().unwrap().to_string();
    let make = "[range(20000)|{i: ., s: \"a\\nb: \\(.)\", v: [., 1]}]";
    assert_eq!(njq(&["-n", "-o", &f, make], b"").2, 0);
    let streamed = njq(&["-c", "--stream", ".", &f], b"").0;
    assert!(streamed.len() > 1 << 20);
    assert!(streamed == njq(&["-c", "tostream", &f], b"").0);
    let mut b = std::fs::read(&f).unwrap();
    let lines = b.iter().filter(|&&c| c == b'\n').count();
    b.extend_from_slice(b"- *none\n");
    std::fs::write(&f, &b).unwrap();
    let (o, e, code) = njq(&["-c", "--stream", ".", &f], b"");
    assert!(o.len() > 1 << 20 && streamed.starts_with(&o));
    let at = format!("yaml: line {}: an alias to an unknown anchor", lines + 1);
    assert!(e.contains(&at), "{e}");
    assert_eq!(code, 2);
    std::fs::remove_dir_all(&d).unwrap();
}

/// A run ends when its output cannot be written, and `--in-place` then keeps
/// the file.
#[cfg(target_os = "linux")]
#[test]
fn output_that_cannot_be_written() {
    use std::io::{BufRead, BufReader};
    use std::process::{Command, Stdio};
    let mut c = Command::new(env!("CARGO_BIN_EXE_njq"))
        .args(["-n", "repeat(1)"])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut line = String::new();
    let mut so = BufReader::new(c.stdout.take().unwrap());
    so.read_line(&mut line).unwrap();
    drop(so);
    let r = c.wait_with_output().unwrap();
    assert_eq!((line.as_str(), r.status.code()), ("1\n", Some(141)));
    assert!(r.stderr.is_empty());

    let full = std::fs::OpenOptions::new()
        .write(true)
        .open("/dev/full")
        .unwrap();
    let r = Command::new(env!("CARGO_BIN_EXE_njq"))
        .args(["-n", "1"])
        .stdout(full)
        .output()
        .unwrap();
    assert_eq!(r.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&r.stderr).contains("writing output failed"));

    // a file size limit stands in for a full disk
    let d = scratch("full");
    let f = d.join("a.json");
    let text = format!("[{}1]", "1,".repeat(2000));
    std::fs::write(&f, &text).unwrap();
    let r = Command::new("sh")
        .args([
            "-c",
            "trap '' XFSZ; ulimit -f 1; exec \"$0\" -c --in-place . \"$1\"",
        ])
        .arg(env!("CARGO_BIN_EXE_njq"))
        .arg(&f)
        // under `make coverage` the limit would cut the profile short too
        .env("LLVM_PROFILE_FILE", "/dev/null")
        .output()
        .unwrap();
    assert_eq!(r.status.code(), Some(2));
    assert_eq!(std::fs::read_to_string(&f).unwrap(), text);
    assert_eq!(std::fs::read_dir(&d).unwrap().count(), 1);
    std::fs::remove_dir_all(&d).unwrap();
}

/// Of members with one name the last wins, at the first one's place, in every
/// format; `--stream` shows them all, as jq does.
#[test]
fn duplicate_names_and_byte_order_marks() {
    let t = r#"{"a":1,"b":3,"a":2}"#;
    assert_eq!(
        text(&["-c", "., .a, length, (.a = 9)"], t),
        "{\"a\":2,\"b\":3}\n2\n2\n{\"a\":9,\"b\":3}\n"
    );
    assert_eq!(
        text(&["-c", "fromjson"], &format!("{t:?}")),
        "{\"a\":2,\"b\":3}\n"
    );
    assert_eq!(text(&["-nc", "--argjson", "v", t, "$v.a"], ""), "2\n");
    assert_eq!(
        text(&["-c", "--stream", "select(length==2)[1]"], t),
        "1\n3\n2\n"
    );
    // {"a":1,"a":2} in BJData and MessagePack
    let (o, _, _) = njq(&["-I", "bjd", "-c", "."], b"{i\x01ai\x01i\x01ai\x02}");
    assert_eq!(String::from_utf8(o).unwrap(), "{\"a\":2}\n");
    let (o, _, _) = njq(&["-I", "msgpack", "-c", "."], b"\x82\xa1a\x01\xa1a\x02");
    assert_eq!(String::from_utf8(o).unwrap(), "{\"a\":2}\n");

    assert_eq!(text(&["-c", "."], "\u{feff}[1]"), "[1]\n");
    assert_eq!(
        text(&["-c", "--stream", "."], "\u{feff}[1]"),
        "[[0],1]\n[[0]]\n"
    );
}

/// Modules with metadata and search lists, input_filename, a long stream on
/// standard input, and a raw slurp of a missing file.
#[test]
fn modules_filenames_and_streams() {
    let d = scratch("mods");
    let dir = d.to_str().unwrap();
    std::fs::create_dir_all(d.join("lib")).unwrap();
    std::fs::write(
        d.join("lib/m.jq"),
        "module {name: \"m\", v: [1, -2], o: {k: true}}; def f: 41 + 1;",
    )
    .unwrap();
    std::fs::write(d.join("lib/bad.jq"), "def f: 1; 2").unwrap();
    let lib = d.join("lib");
    let lib = lib.to_str().unwrap();
    // search paths in the import's metadata: a list, and one path
    let prog = format!("import \"m\" as m {{search: [\"/nonexistent\", \"{lib}\"]}}; m::f");
    assert_eq!(text(&["-nc", "-L", dir, &prog], ""), "42\n");
    let prog = format!("import \"m\" as m {{search: \"{lib}\"}}; m::f");
    assert_eq!(text(&["-nc", &prog], ""), "42\n");
    assert_eq!(
        text(
            &[
                "-nc",
                "-L",
                lib,
                "\"m\" | modulemeta | .v, .o, (.defs | length)"
            ],
            ""
        ),
        "[1,-2]\n{\"k\":true}\n1\n"
    );
    let (_, e, c) = njq(&["-n", "-L", lib, "import \"bad\" as b; b::f"], b"");
    assert_eq!(c, 3);
    assert!(e.contains("only definitions"), "{e}");
    // input_filename: "<stdin>", a file's name, null before any input
    assert_eq!(text(&["input_filename"], "1"), "\"<stdin>\"\n");
    std::fs::write(d.join("one.json"), "1").unwrap();
    let one = d.join("one.json");
    assert_eq!(
        text(&["input_filename", one.to_str().unwrap()], ""),
        format!("\"{}\"\n", one.display())
    );
    assert_eq!(text(&["-n", "input_filename"], ""), "null\n");
    // a stream longer than the read buffer: values are read as they come
    let many: String = (0..200_000).map(|i| format!("{{\"i\":{i}}}\n")).collect();
    assert_eq!(text(&["-n", "[inputs.i] | add"], &many), "19999900000\n");
    let raw: String = (0..100_000).map(|i| format!("line {i}\n")).collect();
    assert_eq!(text(&["-R", "-n", "[inputs] | length"], &raw), "100000\n");
    // -R -s of a missing file: an error, and the files that exist
    let (o, e, c) = njq(
        &["-R", "-s", ".", "/nonexistent/x", one.to_str().unwrap()],
        b"",
    );
    assert_eq!((String::from_utf8(o).unwrap().as_str(), c), ("\"1\"\n", 2));
    assert!(e.contains("/nonexistent/x"), "{e}");
    std::fs::remove_dir_all(&d).unwrap();
}

/// input_line_number counts lines as jq does: through the line where the
/// current value ends; 0 before any input.
#[test]
fn input_line_number_counts_as_jq() {
    let jsonl = "{\"id\":1}\n{\"id\":2}\n{\"id\":3}\n";
    assert_eq!(
        text(&["-c", "select(input_line_number == 2)"], jsonl),
        "{\"id\":2}\n"
    );
    assert_eq!(
        text(&["-nc", "[inputs | input_line_number]"], jsonl),
        "[1,2,3]\n"
    );
    assert_eq!(
        text(
            &["-c", "[., input_line_number]"],
            "{\"a\":\n1}\n\n[2,\n3] 4\n5"
        ),
        "[{\"a\":1},2]\n[[2,3],5]\n[4,5]\n[5,5]\n"
    );
    assert_eq!(
        text(&["-R", "-c", "[., input_line_number]"], "a\nb\nc"),
        "[\"a\",1]\n[\"b\",2]\n[\"c\",2]\n"
    );
    assert_eq!(text(&["-n", "input_line_number"], ""), "0\n");
}

/// A program that is a JSONPath query runs as jsonpath("..."); a query of
/// names and indices reads only that member of a JSON-Mmap file.
#[test]
fn jsonpath_programs() {
    use jdai::api::{save_bytes, Format, MmapMode, SaveOptions};
    let doc = r#"{"store":{"book":[{"t":"A","p":8},{"t":"B","p":12}]},"z":[123456]}"#;
    assert_eq!(text(&["-c", "$.store.book[*].t"], doc), "\"A\"\n\"B\"\n");
    assert_eq!(text(&["-c", "$..book[?@.p < 10].t"], doc), "\"A\"\n");
    assert_eq!(text(&["-c", "  $ ['store'] .book[1].p\n"], doc), "12\n");
    assert_eq!(text(&["-c", "$"], "[1]"), "[1]\n");
    assert_eq!(
        text(&["-c", "-s", "$[1]"], "[1,2,3]\n[2,-1,0]\n{\"id\":1}\n"),
        "[2,-1,0]\n"
    );
    // jq variables are not queries
    assert_eq!(text(&["-c", "--arg", "x", "5", "$x"], "null"), "\"5\"\n");
    assert_eq!(text(&["-c", "$__loc__.line"], "null"), "1\n");
    // an invalid query, and a query from a file
    let (_, e, c) = njq(&["$.store["], doc.as_bytes());
    assert_eq!(c, 5, "{e}");
    assert!(e.contains("jsonpath:"), "{e}");
    let d = scratch("jp");
    std::fs::write(d.join("q.jq"), "$.store.book[0].t\n").unwrap();
    assert_eq!(
        text(&["-f", d.join("q.jq").to_str().unwrap()], doc),
        "\"A\"\n"
    );
    // JSON-Mmap: the member the query names is all that is parsed
    let v = jdai::json::parse(doc).unwrap();
    let so = SaveOptions {
        format: Format::Json,
        mmap: MmapMode::On,
        ..Default::default()
    };
    let mut bytes = save_bytes(&v, &so).unwrap();
    let at = bytes.windows(6).rposition(|w| w == b"123456").unwrap();
    bytes[at] = b'x';
    let f = d.join("s.jmat");
    std::fs::write(&f, &bytes).unwrap();
    let fs = f.to_str().unwrap();
    assert_eq!(text(&["-c", "$.store.book[1].t", fs], ""), "\"B\"\n");
    assert_eq!(text(&["-c", "$.store.nope", fs], ""), "");
    assert_eq!(njq(&["-c", "$.store.book[1].t", "--no-lazy", fs], b"").2, 2);
    assert_eq!(njq(&["-c", "$..t", fs], b"").2, 2);
    std::fs::remove_dir_all(&d).unwrap();
}

/// get_prog_origin: the directory of a -f program file.
#[test]
fn prog_origin_is_the_program_files_directory() {
    let d = scratch("origin");
    std::fs::write(d.join("p.jq"), "get_prog_origin").unwrap();
    let want = d.canonicalize().unwrap();
    assert_eq!(
        text(&["-n", "-f", d.join("p.jq").to_str().unwrap()], ""),
        format!("\"{}\"\n", want.display())
    );
    std::fs::remove_dir_all(&d).unwrap();
}

/// The compact output of a program on null input, which must end within
/// `secs`. The programs given to this write little, so the pipes never fill.
fn within(secs: u64, program: &str) -> String {
    let mut c = Command::new(env!("CARGO_BIN_EXE_njq"))
        .args(["-nc", program])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("njq runs");
    let end = std::time::Instant::now() + std::time::Duration::from_secs(secs);
    while c.try_wait().unwrap().is_none() {
        if std::time::Instant::now() > end {
            c.kill().unwrap();
            c.wait().unwrap();
            panic!("still running after {secs} s: {program}");
        }
        std::thread::sleep(std::time::Duration::from_millis(2));
    }
    let o = c.wait_with_output().unwrap();
    assert!(o.status.success(), "{program}: {o:?}");
    String::from_utf8(o.stdout).unwrap().trim_end().to_string()
}

/// An argument with endless outputs is run only as far as they are asked for.
#[test]
fn endless_arguments_are_lazy() {
    for (program, want) in [
        (r#"first({a: repeat(1)})"#, r#"{"a":1}"#),
        (r#"first({(repeat("a")): 1})"#, r#"{"a":1}"#),
        (r#"first({a: 1} as {(repeat("a")): $x} | $x)"#, "1"),
        (r#"first("\(repeat(1))")"#, r#""1""#),
        (r#"first(@json "x\(repeat(1))\(2)")"#, r#""x12""#),
        (r#"first([1,2] | .[repeat(1):])"#, "[2]"),
        (r#"first([1,2] | .[repeat(0):repeat(1)])"#, "[1]"),
        (r#""abc" | first(ltrimstr(repeat("a")))"#, r#""bc""#),
        (r#"first(pow(2; repeat(3)))"#, "8"),
        (r#"first([1] | setpath(repeat([0]); 2))"#, "[2]"),
        (r#"first([1] | getpath(repeat([0])))"#, "1"),
        (r#"first(range(repeat(0); repeat(5)))"#, "0"),
        (r#"[limit(2; limit(repeat(1); 5))]"#, "[5,5]"),
        (r#"[limit(3; foreach 1 as $x (0; repeat(5)))]"#, "[5,5,5]"),
        (
            r#"[limit(3; foreach 1 as $x (0; .; repeat(5)))]"#,
            "[5,5,5]",
        ),
        (r#"first(1 | until(repeat(true); .))"#, "1"),
        (r#"first(1 | while(repeat(true); .))"#, "1"),
    ] {
        assert_eq!(within(60, program), want, "{program}");
    }
}

/// Updating one value in a loop does not copy it each time. With a copy per
/// step these take minutes.
#[test]
fn loops_do_not_copy() {
    let n = 150_000;
    for (program, want) in [
        ("last(foreach range($n) as $x ([]; . + [$x]; length))", n),
        (
            "last(foreach range($n) as $x ({l: []}; .l += [$x]; .l | length))",
            n,
        ),
        (
            "reduce range($n) as $x ({}; setpath([\"a\", $x]; $x)) | .a | length",
            n,
        ),
        (
            "reduce range($n) as $x ({a: []}; .a += [$x]) | .a | length",
            n,
        ),
        (
            "reduce range($n) as $x ({a: []}; .a |= . + [$x]) | .a | length",
            n,
        ),
        (
            "reduce range($n) as $x ([]; if $x % 2 == 0 then . + [$x] else . end) | length",
            n / 2,
        ),
        (
            "reduce range($n) as $x ([range($n)]; del(.[-1])) | length",
            0,
        ),
        (
            "{l: [], n: 0} | until(.n >= $n; .l += [.n] | .n += 1) | .n",
            n,
        ),
        (
            "reduce range($n) as $x (\"\"; . + \"abcdefghij\") | length",
            10 * n,
        ),
        (
            "reduce range($n) as $x ({s: \"\"}; .s += \"\\($x % 10)\") | .s | length",
            n,
        ),
        (
            "def f: if length >= $n then . else . + [1] | f end; [] | f | length",
            n,
        ),
        ("[range($n)] | fromstream(tostream) | length", n),
        ("\"a\" * $n | gsub(\"a\"; \"bc\") | length", 2 * n),
        ("\"é,\" * $n | [splits(\",\")] | length", n + 1),
    ] {
        let program = format!("{n} as $n | {program}");
        assert_eq!(within(60, &program), want.to_string(), "{program}");
    }
}

/// Recursion in tail position is a loop, and what it leaves is freed without
/// recursion too.
#[test]
fn tail_calls() {
    for (program, want) in [
        (
            "def f: if . >= 1000000 then . else .+1 | f end; 0 | f",
            "1000000",
        ),
        (
            "def f($n): if $n == 0 then \"ok\" else f($n-1) end; f(300000)",
            "\"ok\"",
        ),
        (
            "def f(g): if g then . else .+1 | f(g) end; 0 | f(. >= 300000)",
            "300000",
        ),
    ] {
        assert_eq!(within(60, program), want, "{program}");
    }
}

/// Nor does building the next state from parts of the last one.
#[test]
fn rebuilt_states_do_not_copy() {
    let n = 100_000;
    for (program, want) in [
        ("reduce range($n) as $x ([[], 0]; [.[0] + [$x], .[1] + 1]) | [(.[0] | length), .[1]]", "[100000,100000]"),
        ("reduce range($n) as $x ({a: [], n: 0}; {a: (.a + [$x]), n: (.n + 1)}) | [(.a | length), .n]", "[100000,100000]"),
        ("[[], 0] | until(.[1] >= $n; [.[0] + [.[1]], .[1] + 1]) | .[0][-1]", "99999"),
        // a member read twice is whole both times
        ("reduce range(100) as $x ({a: [], n: 0}; {a: (.a + [$x]), n: (.a | length)}) | [(.a | length), .n]", "[100,99]"),
        ("reduce range(100) as $x ([[], 0]; [.[0] + [$x], (.[0] | length), .[0][-1], .[7]]) | [(.[0] | length), .[1:]]", "[100,[99,98,null]]"),
    ] {
        let program = format!("{n} as $n | {program}");
        assert_eq!(within(60, &program), want, "{program}");
    }
}

/// A long file of JSON values is read as it is parsed: the values, line
/// numbers and error positions are those of reading it whole.
#[test]
fn long_files_in_pieces() {
    let p = std::env::temp_dir().join(format!("njq-pieces-{}.jsonl", std::process::id()));
    let f = p.to_str().unwrap();
    let mut t = String::new();
    for i in 0..30_000 {
        // a few values are longer than what is read at once
        let s = if i % 9_000 == 5 { 200_000 } else { i % 50 };
        t += &format!("{{\"id\":{i},\"s\":\"{}\"}}\n", "}".repeat(s));
    }
    let good = t.len();
    std::fs::write(&p, &t).unwrap();
    assert_eq!(
        text(&["-c", "select(.id + 1 != input_line_number)", f], ""),
        ""
    );
    assert_eq!(text(&["-n", "[inputs.id] | add", f], ""), "449985000\n");
    assert_eq!(text(&["-s", "length", f], ""), "30000\n");
    assert_eq!(text(&["-n", "-R", "[inputs] | length", f], ""), "30000\n");
    assert_eq!(text(&["-R", "-s", "length", f], ""), format!("{good}\n"));

    t += "\n\n{\"id\" 1}\n";
    std::fs::write(&p, &t).unwrap();
    let (out, err, code) = njq(&["-c", ".id", f], b"");
    assert_eq!(out.iter().filter(|&&b| b == b'\n').count(), 30_000);
    assert_eq!(code, 2);
    let at = format!("{f}:30000)");
    assert!(err.contains(&at), "{err}");
    assert!(err.contains(&format!("at byte {}", good + 9)), "{err}");
    std::fs::remove_file(&p).unwrap();
}

/// What jq 1.8 changed on the command line.
#[test]
fn jq_1_8_options() {
    // a program may begin with a minus sign
    assert_eq!(text(&["-1"], "null"), "-1\n");
    assert_eq!(text(&["-(.a)"], "{\"a\":2}"), "-2\n");
    // the library path, in all its spellings
    let d = scratch("libpath");
    std::fs::write(d.join("m.jq"), "def f: 7;").unwrap();
    let d = d.to_str().unwrap();
    let prog = "import \"m\" as m; m::f";
    for args in [
        vec!["-n", "-L", d, prog],
        vec!["-n", &format!("-L{d}"), prog],
        vec!["-n", "--library-path", d, prog],
    ] {
        assert_eq!(text(&args, ""), "7\n", "{args:?}");
    }
    // the default colours, and where they start and end
    let (o, _, _) = njq(&["-c", "-C", "."], b"{\"a\":[null]}");
    let want = "\x1b[1;39m{\x1b[0m\x1b[1;34m\"a\"\x1b[0m\x1b[1;39m:\x1b[0m\x1b[1;39m[\x1b[0m\x1b[0;90mnull\x1b[0m\x1b[1;39m]\x1b[0m\x1b[1;39m}\x1b[0m\n";
    assert_eq!(String::from_utf8(o).unwrap(), want);
}
