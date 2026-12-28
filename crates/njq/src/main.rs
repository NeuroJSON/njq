// Copyright (c) 2026 Qianqian Fang. All rights reserved.
// Dual-licensed under BSD-3-Clause or GPL-3.0-or-later; see LICENSE_BSD.txt and LICENSE_GPLv3.txt.

//! njq (neojq): jq for JSON, BJData, UBJSON, MessagePack and YAML.

#![forbid(unsafe_code)]

use std::io::{IsTerminal, Read, Write};
use std::path::PathBuf;
use std::process::ExitCode;

use jdai::api::{self, Format, SaveOptions};
use jdai::Value;
use njq_core::fmt::{try_dump_into, DumpOpts};
use njq_core::{Compiler, Exn, Program};

mod feed;

const USAGE: &str = "Usage:\tnjq [OPTIONS] FILTER [FILES...]
\tnjq [OPTIONS] --args FILTER [ARGUMENTS...]
\tnjq [OPTIONS] --jsonargs FILTER [JSON_VALUES...]

njq is jq for JSON and binary JSON: it applies FILTER to each input value
(JSON, BJData, UBJSON, MessagePack or YAML) and writes the results as JSON
or, with -O, in a binary format.

jq options:
  -n, --null-input          use null as the single input value
  -R, --raw-input           read each line as a string
  -s, --slurp               read all inputs into an array
  -c, --compact-output      compact instead of pretty output
  -r, --raw-output          write strings without quotes
  -j, --join-output         -r without newlines
      --raw-output0         -r with NUL after each output
  -a, --ascii-output        escape non-ASCII characters
  -S, --sort-keys           sort object keys
  -C, --color-output        colorize JSON
  -M, --monochrome-output   do not colorize JSON
      --tab                 indent with tabs
      --indent n            indent with n spaces (0-7; -1: a tab)
      --unbuffered          flush after each output
      --stream              parse inputs as [path, leaf] events, as they are read
      --stream-errors       --stream, with a parse error as an event [message, path]
      --seq                 RS-prefixed output (RFC 7464)
  -f, --from-file file      read the filter from a file
  -L directory              search modules here
      --arg name value      $name = value (string)
      --argjson name text   $name = parsed JSON
      --slurpfile name file $name = array of the file's values
      --rawfile name file   $name = the file's text
      --args                remaining arguments are positional strings
      --jsonargs            remaining arguments are positional JSON values
  -e, --exit-status         exit 1 if the last output was false/null, 4 if none
  -V, --version             show the version
  -h, --help                show this help

njq options (binary JSON):
  -I, --input-format fmt    auto (default), json, bjd, ubj, msgpack, yaml
  -O, --output-format fmt   json (default), bjd, ubj, msgpack, yaml
  -o, --output file         write to a file (format from its extension)
  -K, --keep-format         write results in each input's format
  -z, --compress method     compress arrays on output (zlib, gzip, zstd, lz4, lzma...)
      --level n             compression level
      --jdata               annotate typed arrays as JData in JSON output
      --raw-jdata           do not decode JData annotations on input
      --soa                 store records as structure-of-arrays (BJData)
      --force-tty           write binary output to a terminal
      --in-place            replace each FILE by the results, in its own format
      --no-lazy             read JSON-Mmap inputs whole, not just the path used
";

struct Opts {
    /// the -f program file, for get_prog_origin
    prog_file: Option<String>,
    null_input: bool,
    raw_input: bool,
    slurp: bool,
    raw_output: bool,
    join: bool,
    nul: bool,
    seq: bool,
    stream: bool,
    stream_errors: bool,
    exit_status: bool,
    unbuffered: bool,
    dump: DumpOpts,
    color: Option<bool>,
    in_fmt: Option<Format>,
    out_fmt: Option<Format>,
    keep_fmt: bool,
    out_file: Option<String>,
    compress: String,
    level: i32,
    jdata: bool,
    decode: bool,
    soa: bool,
    force_tty: bool,
    in_place: bool,
    lazy: bool,
    lazy_path: Vec<njq_core::plan::Step>,
}

fn fail(msg: &str, code: u8) -> ExitCode {
    eprintln!("njq: error: {msg}");
    ExitCode::from(code)
}

/// UTF-8's byte order mark, skipped at the start of JSON text as jq does.
pub(crate) const BOM: &[u8] = b"\xef\xbb\xbf";

pub(crate) fn read_file(p: &str) -> Result<Vec<u8>, String> {
    if p == "-" {
        let mut b = Vec::new();
        std::io::stdin()
            .read_to_end(&mut b)
            .map_err(|e| e.to_string())?;
        return Ok(b);
    }
    std::fs::read(p).map_err(|e| format!("Could not open {p}: {e}"))
}

/// The format of an input: the option, else the extension, else the bytes.
pub(crate) fn detect(bytes: &[u8], name: &str, forced: Option<Format>) -> Format {
    if let Some(f) = forced {
        if f != Format::Auto {
            return f;
        }
    }
    let f = api::format_of_path(name);
    if f != Format::Auto {
        return f;
    }
    match api::format_of_bytes(bytes) {
        Format::Auto => Format::Json,
        f => f,
    }
}

/// Every top-level value in a buffer.
fn parse_all(bytes: &[u8], f: Format, decode: bool) -> Vec<Result<Value, String>> {
    let mut lo = api::LoadOptions {
        format: f,
        decode,
        ..Default::default()
    };
    lo.json.last_duplicate = true;
    lo.binary.last_duplicate = true;
    let whole = || vec![api::load_bytes(bytes, &lo).map_err(|e| e.to_string())];
    let finish = |v: Value| -> Result<Value, String> {
        if decode {
            jdai::jdata::decode(&v, &Default::default()).map_err(|e| e.to_string())
        } else {
            Ok(v)
        }
    };
    let mut out = Vec::new();
    let mut at = 0usize;
    match f {
        Format::Json => {
            if bytes.starts_with(BOM) {
                at = BOM.len();
            }
            let o = njq_core::builtins::json_read_options();
            loop {
                while at < bytes.len() && bytes[at].is_ascii_whitespace() {
                    at += 1;
                }
                if at >= bytes.len() {
                    break;
                }
                match jdai::json::parse_one_at(bytes, bytes.len(), at, &o) {
                    Ok((v, next)) => {
                        if out.is_empty() && jdai::replace::mmap_table_value(&v) {
                            return whole();
                        }
                        out.push(finish(v));
                        at = next;
                    }
                    Err(e) => {
                        out.push(Err(e.to_string()));
                        break;
                    }
                }
            }
        }
        Format::Bjdata | Format::Ubjson | Format::MessagePack => {
            let mut ro = jdai::bjdata::ReadOptions::new();
            ro.ubjson = f == Format::Ubjson;
            ro.last_duplicate = true;
            while at < bytes.len() {
                // trailing no-ops end a BJData stream
                if f != Format::MessagePack && bytes[at..].iter().all(|&c| c == b'N') {
                    break;
                }
                let r = if f == Format::MessagePack {
                    jdai::msgpack::parse_at(&bytes[at..], &ro)
                } else {
                    jdai::bjdata::parse_at(&bytes[at..], &ro)
                };
                match r {
                    Ok((v, n)) => {
                        if out.is_empty() && jdai::replace::mmap_table_value(&v) {
                            return whole();
                        }
                        out.push(finish(v));
                        if n == 0 {
                            break;
                        }
                        at += n;
                    }
                    Err(e) => {
                        out.push(Err(e.to_string()));
                        break;
                    }
                }
            }
        }
        _ => return whole(),
    }
    out
}

fn fmt_name(f: Format) -> &'static str {
    match f {
        Format::Json | Format::Auto => "json",
        Format::Bjdata => "bjdata",
        Format::Ubjson => "ubjson",
        Format::MessagePack => "msgpack",
        Format::Yaml => "yaml",
    }
}

struct Out<'a> {
    o: &'a Opts,
    w: Box<dyn Write>,
    fmt: Format,
    last: Option<Value>,
    /// a write failed: nothing more can be output
    broken: Option<std::io::Error>,
}

impl Out<'_> {
    fn emit(&mut self, v: &Value, in_fmt: Format) -> Result<(), String> {
        self.last = Some(v.clone());
        let fmt = if self.o.keep_fmt { in_fmt } else { self.fmt };
        let mut buf = Vec::new();
        if fmt == Format::Json || fmt == Format::Auto {
            if self.o.seq {
                buf.push(0x1e);
            }
            match v {
                Value::String(s) if self.o.raw_output => buf.extend_from_slice(s),
                _ if self.o.jdata => {
                    let e = jdai::jdata::encode(
                        v,
                        &jdai::jdata::EncodeOptions {
                            annotate: true,
                            base64: true,
                            compression: self.o.compress.clone(),
                            level: self.o.level,
                            ..Default::default()
                        },
                    )
                    .map_err(|e| e.to_string())?;
                    try_dump_into(&e, &self.o.dump, &mut buf).map_err(message)?;
                }
                _ => try_dump_into(v, &self.o.dump, &mut buf).map_err(message)?,
            }
            if self.o.nul {
                buf.push(0);
            } else if !self.o.join {
                buf.push(b'\n');
            }
        } else {
            let mut so = SaveOptions {
                format: fmt,
                ..Default::default()
            };
            so.jdata.compression = self.o.compress.clone();
            so.jdata.level = self.o.level;
            if self.o.soa {
                so.binary.soa = jdai::bjwrite::SoA::Row;
            }
            // numbers from text input are jq's doubles: whole ones take the
            // smallest integer type; values from binary input keep their types
            let text_in = matches!(in_fmt, Format::Json | Format::Yaml | Format::Auto);
            let v = if text_in {
                njq_core::val::for_binary(v)
            } else {
                v.clone()
            };
            buf = api::save_bytes(&v, &so).map_err(|e| e.to_string())?;
        }
        if let Err(e) = self.w.write_all(&buf) {
            self.broken = Some(e);
        } else if self.o.unbuffered {
            self.flush();
        }
        Ok(())
    }

    fn flush(&mut self) {
        if let Err(e) = self.w.flush() {
            self.broken = Some(e);
        }
    }

    /// The exit status once the output cannot be written: 2, or that of a
    /// program killed by SIGPIPE, without a message, when its reader has gone
    /// (`njq ... | head`).
    fn failed(&self) -> Option<ExitCode> {
        let e = self.broken.as_ref()?;
        if e.kind() == std::io::ErrorKind::BrokenPipe {
            return Some(ExitCode::from(141));
        }
        eprintln!("njq: error: writing output failed: {e}");
        Some(ExitCode::from(2))
    }
}

/// The text of an error that has a message.
fn message(e: Exn) -> String {
    match e {
        Exn::Err(v) => njq_core::builtins::tostring(&v),
        _ => "break".into(),
    }
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let mut o = Opts {
        null_input: false,
        raw_input: false,
        slurp: false,
        raw_output: false,
        join: false,
        nul: false,
        seq: false,
        stream: false,
        stream_errors: false,
        exit_status: false,
        unbuffered: false,
        dump: DumpOpts::default(),
        color: None,
        in_fmt: None,
        out_fmt: None,
        keep_fmt: false,
        out_file: None,
        compress: String::new(),
        level: 0,
        jdata: false,
        decode: true,
        soa: false,
        force_tty: false,
        in_place: false,
        lazy: true,
        lazy_path: Vec::new(),
        prog_file: None,
    };
    let mut filter: Option<String> = None;
    let mut files: Vec<String> = Vec::new();
    let mut named: Vec<(String, Value)> = Vec::new();
    let mut positional: Vec<Value> = Vec::new();
    let mut lib_paths: Vec<PathBuf> = Vec::new();
    let mut from_file: Option<String> = None;
    let mut rest_mode: Option<bool> = None; // Some(false): --args, Some(true): --jsonargs
    let mut i = 0;
    let mut no_more_opts = false;

    macro_rules! need {
        ($n:expr) => {{
            if i + $n >= args.len() {
                return fail(&format!("{} takes {} parameter(s)", args[i], $n), 2);
            }
        }};
    }

    while i < args.len() {
        let a = args[i].clone();
        // `-1`, `-(.a)` and the like are programs, as in jq
        let opt = a
            .strip_prefix('-')
            .is_some_and(|r| r.starts_with(|c: char| c == '-' || c.is_ascii_alphabetic()));
        if no_more_opts || !opt {
            if filter.is_none() && from_file.is_none() {
                filter = Some(a);
            } else if let Some(js) = rest_mode {
                if js {
                    match njq_core::builtins::parse_json_text(&a) {
                        Ok(v) => positional.push(v),
                        Err(e) => {
                            return fail(&format!("Invalid JSON text passed to --jsonargs: {e}"), 2)
                        }
                    }
                } else {
                    positional.push(Value::string(&a));
                }
            } else {
                files.push(a);
            }
            i += 1;
            continue;
        }
        // the directory may be part of the flag: -Ldir
        if let Some(d) = a.strip_prefix("-L").filter(|d| !d.is_empty()) {
            lib_paths.push(PathBuf::from(d));
            i += 1;
            continue;
        }
        // short flags may be combined: -nr
        let shorts: Vec<String> = if !a.starts_with("--") && a.len() > 2 {
            a[1..].chars().map(|c| format!("-{c}")).collect()
        } else {
            vec![a.clone()]
        };
        for f in shorts {
            match f.as_str() {
                "--" => no_more_opts = true,
                "-n" | "--null-input" => o.null_input = true,
                "-R" | "--raw-input" => o.raw_input = true,
                "-s" | "--slurp" => o.slurp = true,
                "-c" | "--compact-output" => {
                    o.dump.indent = 0;
                    o.dump.tab = false;
                    o.dump.lines = false;
                }
                "-r" | "--raw-output" => o.raw_output = true,
                "-j" | "--join-output" => {
                    o.raw_output = true;
                    o.join = true;
                }
                "--raw-output0" => {
                    o.raw_output = true;
                    o.nul = true;
                }
                "-a" | "--ascii-output" => o.dump.ascii = true,
                "-S" | "--sort-keys" => o.dump.sort_keys = true,
                "-C" | "--color-output" => o.color = Some(true),
                "-M" | "--monochrome-output" => o.color = Some(false),
                "--tab" => {
                    o.dump.tab = true;
                    o.dump.indent = 1;
                }
                "--indent" => {
                    need!(1);
                    i += 1;
                    match args[i].parse::<i32>() {
                        // -1 is a tab, and 0 line breaks without an indent
                        Ok(n @ -1..=7) => {
                            o.dump.indent = n.unsigned_abs() as usize;
                            o.dump.tab = n < 0;
                            o.dump.lines = true;
                        }
                        _ => return fail("--indent takes a number between -1 and 7", 2),
                    }
                }
                "--unbuffered" => o.unbuffered = true,
                "--stream" => o.stream = true,
                "--stream-errors" => {
                    o.stream = true;
                    o.stream_errors = true;
                }
                "--seq" => o.seq = true,
                "-e" | "--exit-status" => o.exit_status = true,
                "-f" | "--from-file" => {
                    need!(1);
                    i += 1;
                    from_file = Some(args[i].clone());
                    if let Some(f) = filter.take() {
                        files.push(f);
                    }
                }
                "-L" | "--library-path" => {
                    need!(1);
                    i += 1;
                    lib_paths.push(PathBuf::from(&args[i]));
                }
                "--arg" => {
                    need!(2);
                    named.push((args[i + 1].clone(), Value::string(&args[i + 2])));
                    i += 2;
                }
                "--argjson" => {
                    need!(2);
                    match njq_core::builtins::parse_json_text(&args[i + 2]) {
                        Ok(v) => named.push((args[i + 1].clone(), v)),
                        Err(_) => return fail("Invalid JSON text passed to --argjson", 2),
                    }
                    i += 2;
                }
                "--slurpfile" | "--rawfile" => {
                    need!(2);
                    let b = match read_file(&args[i + 2]) {
                        Ok(b) => b,
                        Err(e) => return fail(&e, 2),
                    };
                    let v = if f == "--rawfile" {
                        Value::string_bytes(&b)
                    } else {
                        let fm = detect(&b, &args[i + 2], None);
                        let vals: Result<Vec<Value>, String> =
                            parse_all(&b, fm, o.decode).into_iter().collect();
                        match vals {
                            Ok(v) => Value::list(v),
                            Err(e) => return fail(&format!("{}: {e}", args[i + 2]), 2),
                        }
                    };
                    named.push((args[i + 1].clone(), v));
                    i += 2;
                }
                "--args" => rest_mode = Some(false),
                "--jsonargs" => rest_mode = Some(true),
                "-h" | "--help" => {
                    print!("{USAGE}");
                    return ExitCode::SUCCESS;
                }
                "-V" | "--version" => {
                    println!("njq-{}", env!("CARGO_PKG_VERSION"));
                    return ExitCode::SUCCESS;
                }
                "-I" | "--input-format" | "-O" | "--output-format" => {
                    need!(1);
                    i += 1;
                    let Some(fm) = api::format_from_name(&args[i]) else {
                        return fail(&format!("unknown format: {}", args[i]), 2);
                    };
                    if f == "-I" || f == "--input-format" {
                        o.in_fmt = Some(fm);
                    } else {
                        o.out_fmt = Some(fm);
                    }
                }
                "-o" | "--output" => {
                    need!(1);
                    i += 1;
                    o.out_file = Some(args[i].clone());
                }
                "-K" | "--keep-format" => o.keep_fmt = true,
                "-z" | "--compress" => {
                    need!(1);
                    i += 1;
                    o.compress = args[i].clone();
                }
                "--level" => {
                    need!(1);
                    i += 1;
                    o.level = args[i].parse().unwrap_or(0);
                }
                "--jdata" => o.jdata = true,
                "--raw-jdata" | "--no-decode" => o.decode = false,
                "--soa" => o.soa = true,
                "--force-tty" => o.force_tty = true,
                "--in-place" => o.in_place = true,
                "--no-lazy" => o.lazy = false,
                _ => return fail(&format!("Unknown option: {f}\n{USAGE}"), 2),
            }
        }
        i += 1;
    }

    o.prog_file = from_file.clone();
    let src = match (&from_file, &filter) {
        (Some(f), _) => match std::fs::read_to_string(f) {
            Ok(s) => s,
            Err(e) => return fail(&format!("Could not open {f}: {e}"), 2),
        },
        (None, Some(f)) => f.clone(),
        (None, None) => {
            eprint!("{USAGE}");
            return ExitCode::from(2);
        }
    };

    // a program that is a JSONPath query runs as jsonpath("...")
    let jsonpath_query = njq_core::jsonpath::shortcut(&src);
    let src = match &jsonpath_query {
        Some((prog, _)) => prog.clone(),
        None => src,
    };

    // output target and format
    let to_tty = o.out_file.is_none() && std::io::stdout().is_terminal();
    let out_fmt = match (o.out_fmt, &o.out_file) {
        (Some(f), _) => f,
        (None, Some(p)) => match api::format_of_path(p) {
            Format::Auto => Format::Json,
            f => f,
        },
        (None, None) => Format::Json,
    };
    o.dump.color = o
        .color
        .unwrap_or(to_tty && std::env::var_os("NO_COLOR").is_none());
    if let Ok(c) = std::env::var("JQ_COLORS") {
        if !o.dump.set_colors(&c) {
            eprintln!("Failed to set $JQ_COLORS");
        }
    }

    // globals: $ENV, $ARGS, --arg names
    let env_obj = Value::map(
        std::env::vars()
            .map(|(k, v)| (k, Value::string(v)))
            .collect::<Vec<_>>(),
    );
    let named_obj = Value::map(
        named
            .iter()
            .map(|(k, v)| (k.as_str(), v.clone()))
            .collect::<Vec<_>>(),
    );
    let mut globals = vec![
        ("ENV".to_string(), env_obj),
        (
            "ARGS".to_string(),
            Value::map(vec![
                ("positional", Value::list(positional)),
                ("named", named_obj),
            ]),
        ),
    ];
    globals.extend(named);

    let mut comp = Compiler::new();
    comp.lib_paths = if lib_paths.is_empty() {
        let mut v = vec![PathBuf::from(".")];
        if let Some(h) = std::env::var_os("HOME") {
            v.push(PathBuf::from(h).join(".jq"));
        }
        v
    } else {
        lib_paths
    };
    let decode = o.decode;
    comp.data_loader = Some(Box::new(move |p: &str| {
        let b = read_file(p)?;
        let f = detect(&b, p, None);
        Ok(Value::list(
            parse_all(&b, f, decode)
                .into_iter()
                .collect::<Result<Vec<_>, _>>()?,
        ))
    }));
    let prog = match Program::with_compiler(&src, &globals, comp) {
        Ok(p) => p,
        Err(e) => {
            eprintln!("njq: error: {e}\nnjq: 1 compile error");
            return ExitCode::from(3);
        }
    };

    // inputs are read lazily, one value at a time
    if o.lazy && !(o.slurp || o.null_input || o.stream || o.raw_input || o.in_place) {
        o.lazy_path = match &jsonpath_query {
            Some((_, q)) => njq_core::jsonpath::lazy_steps(q).unwrap_or_default(),
            None => njq_core::plan::leading_path(&src),
        };
    }
    let files_given = files.len();
    if files_given < 2 {
        // jdai keeps the memory of freed large arrays for the next ones: with one
        // input there are few, and keeping it takes longer than it saves
        jdai::set_buffer_cache(0);
    }
    let sources: Vec<String> = if files.is_empty() {
        vec!["-".to_string()]
    } else {
        files
    };
    if o.in_place {
        if o.out_file.is_some() || o.null_input || files_given == 0 {
            return fail("--in-place needs FILE arguments, and not -n or -o", 2);
        }
        o.keep_fmt |= o.out_fmt.is_none();
        o.dump.color = false;
        return in_place(&prog, &o, sources);
    }
    if out_fmt != Format::Json && to_tty && !o.force_tty {
        return fail(
            "refusing to write binary output to a terminal (use -o, a pipe, or --force-tty)",
            2,
        );
    }
    let w: Box<dyn Write> = match &o.out_file {
        Some(p) => match std::fs::File::create(p) {
            Ok(f) => Box::new(std::io::BufWriter::new(f)),
            Err(e) => return fail(&format!("cannot write {p}: {e}"), 2),
        },
        None => Box::new(std::io::BufWriter::new(std::io::stdout().lock())),
    };
    let r = run(&prog, &o, sources, w, out_fmt);
    if let Some(c) = r.halt {
        return c;
    }
    if o.exit_status && r.code == 0 {
        return ExitCode::from(match &r.last {
            None => 4,
            Some(Value::Null) | Some(Value::Bool(false)) => 1,
            Some(_) => 0,
        });
    }
    ExitCode::from(r.code)
}

/// What running the filter over some inputs came to.
struct Ran {
    code: u8,
    halt: Option<ExitCode>,
    last: Option<Value>,
}

/// Run the filter over the inputs of `sources`, writing results to `w`.
fn run(prog: &Program, o: &Opts, sources: Vec<String>, w: Box<dyn Write>, out_fmt: Format) -> Ran {
    let feed = std::rc::Rc::new(std::cell::RefCell::new(feed::Feed::new(
        sources,
        feed::FeedOpts {
            in_fmt: o.in_fmt,
            decode: o.decode,
            raw: o.raw_input,
            stream: o.stream,
            stream_errors: o.stream_errors,
            lazy: o.lazy_path.clone(),
        },
    )));
    let mut slurped: Option<feed::Item> = None;
    if o.slurp && !o.null_input {
        let r = feed.borrow_mut().slurp();
        match r {
            Ok((f, v)) => slurped = Some(("<stdin>".into(), f, Ok(v))),
            Err((at, e)) => {
                eprintln!("njq: error (at {at}:0): Cannot parse input: {e}");
                return Ran {
                    code: 2,
                    halt: None,
                    last: None,
                };
            }
        }
    }

    if let Some(f) = &o.prog_file {
        let dir = std::path::Path::new(f)
            .canonicalize()
            .ok()
            .and_then(|p| p.parent().map(|d| d.to_string_lossy().into_owned()));
        *prog.cx.prog_origin.borrow_mut() = dir;
    }
    let cx = prog.cx.clone();
    let cur_fmt = std::rc::Rc::new(std::cell::Cell::new(Format::Json));
    // the last input's name; errors give the reader's line too (`<stdin>:3`),
    // and `<unknown>` before any input (as with -n)
    let loc: std::rc::Rc<std::cell::RefCell<Option<String>>> = Default::default();
    {
        let (cx2, cur2, feed2, loc2) = (cx.clone(), cur_fmt.clone(), feed.clone(), loc.clone());
        *cx.inputs.borrow_mut() = Some(Box::new(std::iter::from_fn(move || {
            let (name, f, v) = match slurped.take() {
                Some(it) => it,
                None => feed2.borrow_mut().next()?,
            };
            cx2.line_number.set(feed2.borrow_mut().line_number());
            // the name and format, when they are not the last input's
            let known = loc2.borrow().as_deref() == Some(&*name) && cur2.get() == f;
            if !known {
                // jq 1.7.1 names standard input "<stdin>" (null only with -n)
                *cx2.filename.borrow_mut() = Some(name.to_string());
                *cx2.input_format.borrow_mut() = fmt_name(f).to_string();
                *loc2.borrow_mut() = Some(name.to_string());
                cur2.set(f);
            }
            Some(v)
        })));
    }

    let mut out = Out {
        o,
        w,
        fmt: out_fmt,
        last: None,
        broken: None,
    };

    let mut code: u8 = 0;
    let mut run_one = |input: Value, out: &mut Out| -> Option<ExitCode> {
        let f = cur_fmt.get();
        for r in prog.run(input) {
            match r {
                Ok(v) => {
                    if let Err(e) = out.emit(&v, f) {
                        eprintln!("njq: error: {e}");
                        code = 5;
                    }
                    if let Some(c) = out.failed() {
                        return Some(c);
                    }
                }
                Err(Exn::Err(e)) => {
                    let at = feed
                        .borrow_mut()
                        .location()
                        .or_else(|| loc.borrow().clone())
                        .unwrap_or_else(|| "<unknown>".into());
                    match &e {
                        Value::String(s) => {
                            eprintln!("njq: error (at {at}): {}", String::from_utf8_lossy(s))
                        }
                        _ => eprintln!(
                            "njq: error (at {at}) (not a string): {}",
                            njq_core::fmt::dump_compact(&e)
                        ),
                    }
                    code = 5;
                    break;
                }
                Err(Exn::Break(_)) => {
                    eprintln!("njq: error: break");
                    code = 5;
                    break;
                }
                Err(Exn::Halt(c, v)) => {
                    let _ = out.w.flush();
                    if let Some(v) = v {
                        match &v {
                            Value::String(s) => {
                                let _ = std::io::stderr().write_all(s);
                            }
                            _ => eprintln!("{}", njq_core::fmt::dump_compact(&v)),
                        }
                    }
                    return Some(ExitCode::from(c.clamp(0, 255) as u8));
                }
            }
        }
        None
    };

    if o.null_input {
        if let Some(c) = run_one(Value::Null, &mut out) {
            return Ran {
                code: 0,
                halt: Some(c),
                last: None,
            };
        }
    } else {
        while let Some(v) = cx.next_input() {
            match v {
                Ok(v) => {
                    if let Some(c) = run_one(v, &mut out) {
                        return Ran {
                            code: 0,
                            halt: Some(c),
                            last: None,
                        };
                    }
                }
                Err(e) => {
                    let at = feed
                        .borrow_mut()
                        .location()
                        .or_else(|| loc.borrow().clone())
                        .unwrap_or_else(|| "<unknown>".into());
                    eprintln!("njq: error (at {at}): Cannot parse input: {e}");
                    code = 2;
                    break;
                }
            }
        }
    }
    out.flush();
    if let Some(c) = out.failed() {
        return Ran {
            code: 0,
            halt: Some(c),
            last: None,
        };
    }
    if feed.borrow().read_errors && code == 0 {
        code = 2;
    }
    Ran {
        code,
        halt: None,
        last: out.last,
    }
}

/// `--in-place`: each file is replaced by the filter's results over it,
/// written in its own format (or -O's) to a temporary file that is then
/// renamed over it. A file whose run fails is left unchanged.
fn in_place(prog: &Program, o: &Opts, files: Vec<String>) -> ExitCode {
    use std::path::Path;
    let mut worst = 0u8;
    for f in files {
        if f == "-" {
            return fail("--in-place needs file arguments", 2);
        }
        let p = Path::new(&f);
        let dir = p
            .parent()
            .filter(|d| !d.as_os_str().is_empty())
            .unwrap_or(Path::new("."));
        let base = p
            .file_name()
            .map(|n| n.to_string_lossy())
            .unwrap_or_default();
        let tmp = dir.join(format!(".{base}.njq-{}", std::process::id()));
        let file = match std::fs::File::create(&tmp) {
            Ok(h) => h,
            Err(e) => {
                eprintln!("njq: error: cannot write {}: {e}", tmp.display());
                worst = worst.max(2);
                continue;
            }
        };
        let w = Box::new(std::io::BufWriter::new(file));
        let r = run(
            prog,
            o,
            vec![f.clone()],
            w,
            o.out_fmt.unwrap_or(Format::Json),
        );
        if r.halt.is_some() || r.code != 0 {
            let _ = std::fs::remove_file(&tmp);
            eprintln!("njq: {f} left unchanged");
            if let Some(c) = r.halt {
                return c;
            }
            worst = worst.max(r.code);
            continue;
        }
        if let Ok(m) = std::fs::metadata(&f) {
            let _ = std::fs::set_permissions(&tmp, m.permissions());
        }
        if let Err(e) = std::fs::rename(&tmp, &f) {
            let _ = std::fs::remove_file(&tmp);
            eprintln!("njq: error: cannot replace {f}: {e}");
            worst = worst.max(2);
        }
    }
    ExitCode::from(worst)
}
