![njq](https://neurojson.org/wiki/upload/neurojson_banner_long.png)

# njq (neojq): the jq language for JSON, binary JSON (BJData, UBJSON, MessagePack), YAML and JSONPath

- **Copyright:** (C) 2026 Qianqian Fang \<q.fang at neu.edu\>
- **License:** BSD 3-Clause License or GNU General Public License version 3 or later, at your
  choice; see LICENSE_BSD.txt and LICENSE_GPLv3.txt
- **Version:** 0.3.1 (Douglas Fir)
- **URL:** https://neurojson.org/Page/njq
- **Github:** https://github.com/NeuroJSON/njq
- **Crates.io:** https://crates.io/crates/njq (library: https://crates.io/crates/njq-core)
- **Acknowledgement:** This project is part of the [NeuroJSON project](https://neurojson.org)
  supported by US National Institute of Health (NIH)
  grant [U24-NS124027](https://reporter.nih.gov/project-details/10308329)

[![CI](https://github.com/NeuroJSON/njq/actions/workflows/ci.yml/badge.svg)](https://github.com/NeuroJSON/njq/actions/workflows/ci.yml)
[![crates.io](https://img.shields.io/crates/v/njq.svg)](https://crates.io/crates/njq)
[![docs.rs](https://docs.rs/njq-core/badge.svg)](https://docs.rs/njq-core)
[![MSRV](https://img.shields.io/crates/msrv/njq.svg)](https://github.com/NeuroJSON/njq/blob/main/Cargo.toml)
[![License](https://img.shields.io/badge/license-BSD--3--Clause%20OR%20GPL--3.0--or--later-blue.svg)](https://github.com/NeuroJSON/njq/blob/main/LICENSE_BSD.txt)

[![codecov](https://codecov.io/gh/NeuroJSON/njq/graph/badge.svg)](https://codecov.io/gh/NeuroJSON/njq)
[![OpenSSF Scorecard](https://api.scorecard.dev/projects/github.com/NeuroJSON/njq/badge)](https://scorecard.dev/viewer/?uri=github.com/NeuroJSON/njq)
[![unsafe forbidden](https://img.shields.io/badge/unsafe-forbidden-success.svg)](#limits-and-safety)

[![jq.test 532/550](https://img.shields.io/badge/jq.test-532%2F550-brightgreen.svg)](#compatibility-with-jq)
[![man.test 231/231](https://img.shields.io/badge/man.test-231%2F231-brightgreen.svg)](#compatibility-with-jq)
[![onig.test 47/47](https://img.shields.io/badge/onig.test-47%2F47-brightgreen.svg)](#compatibility-with-jq)
[![JSONPath CTS 753/753](https://img.shields.io/badge/JSONPath%20CTS-753%2F753-brightgreen.svg)](#jsonpath-rfc-9535)

## Table of Contents

- [What's New](#whats-new)
- [Introduction](#introduction)
- [Installation](#installation)
- [Quick start](#quick-start)
- [The jq language in njq](#the-jq-language-in-njq)
  - [Filters, paths and iteration](#filters-paths-and-iteration)
  - [Pipes, commas and building values](#pipes-commas-and-building-values)
  - [Operators and conditionals](#operators-and-conditionals)
  - [Variables, reduce and foreach](#variables-reduce-and-foreach)
  - [Defining functions, and modules](#defining-functions-and-modules)
  - [Paths and assignment](#paths-and-assignment)
  - [Errors](#errors)
  - [Strings and regular expressions](#strings-and-regular-expressions)
  - [Formats](#formats)
  - [Dates and times](#dates-and-times)
  - [Inputs and streaming](#inputs-and-streaming)
  - [Builtin reference](#builtin-reference)
- [Command line options](#command-line-options)
- [Binary JSON and JData](#binary-json-and-jdata)
  - [Formats and conversion](#formats-and-conversion)
  - [Typed N-D arrays](#typed-n-d-arrays)
  - [JData annotations and compression](#jdata-annotations-and-compression)
  - [Streams of documents](#streams-of-documents)
  - [Editing files in place](#editing-files-in-place)
  - [JSON-Mmap: reading one member of a large file](#json-mmap-reading-one-member-of-a-large-file)
  - [Numbers and types](#numbers-and-types)
- [JSONPath (RFC 9535)](#jsonpath-rfc-9535)
- [Compatibility with jq](#compatibility-with-jq)
- [Performance](#performance)
- [Limits and safety](#limits-and-safety)
- [Compile and test njq](#compile-and-test-njq)
- [Contribution and Feedback](#contribution-and-feedback)
- [Acknowledgement](#acknowledgement)

## What's New

njq 0.3.1 (Douglas Fir) streams files of any size and fixes bugs; upgrading is recommended for all
users. It is 0.3.0 with one fix: a file of a few bytes that declares an array of 1000000000 x 0 gives an
error where njq ran out of memory. Compared to 0.2.0:

- **`--stream` in constant memory**, for JSON, BJData, UBJSON, MessagePack and YAML: a file is read as
  it is parsed, in a few MB whatever its size, where 0.2.0 held all of it. `--stream-errors` is new.
- **Faster loops**: `reduce`, `foreach`, `|=`, `del`, `join`, `gsub` and strings built piece by piece
  change values in place, so their time no longer grows with the square of the data.
- **Faster binary output**: records are converted to BJData or MessagePack 1.3 to 1.5 times faster
  (jdai-rs 0.3.0), and YAML is read faster.
- **Closer to jq**: the last of duplicate keys wins, `.a.b?` hides the errors of its last step only,
  and arguments are evaluated lazily and in jq's order.
- **Safer output and input**: a failed write is an error, so `--in-place` on a full disk keeps the
  original file, and small hostile files can no longer ask for gigabytes of memory.

The next release, on `main`, follows **jq 1.8.2** instead of 1.7.1: `skip`, `trimstr`, `toboolean`,
`@urid`, `add(f)`, and jq 1.8's changes of behavior.

[CHANGELOG.md](https://github.com/NeuroJSON/njq/blob/main/CHANGELOG.md) has the details, and the
changes of earlier releases.

## Introduction

[jq](https://jqlang.org) is the standard tool for querying and transforming JSON on the command
line: a small functional language in which a program is a *filter* that turns each input value
into zero or more output values. njq ("neo-jq") implements the same language, so programs and
habits carry over unchanged, and extends it where jq stops: at the edge of JSON text.

Scientific and engineering data in the [NeuroJSON](https://neurojson.org) ecosystem are often
stored in [BJData](https://neurojson.org/bjdata/draft4) (a binary JSON with typed N-D arrays),
in JSON with [JData](https://neurojson.org/jdata/draft3) annotations (compressed arrays,
complex numbers, tables), or in MessagePack. njq reads all of them into the same values, so
one query works on all of them:

```sh
njq '.subjects[] | select(.age > 30) | .id' study.json
njq '.subjects[] | select(.age > 30) | .id' study.bjd       # the same query, binary input
njq -c '.img | [dtype, shape]' scan.bnii                     # e.g. ["uint8",[256,256,128]]
njq -O bjd . study.json > study.bjd                          # JSON to BJData
njq '$.subjects[?@.age > 30].id' study.json                  # a JSONPath query
```

njq is a single executable with no runtime dependencies. It is built on
[jdai-rs](https://github.com/NeuroJSON/jdai-rs), the Rust implementation of the jdai readers and
writers, which also provides the format detection, the compression codecs and JSON-Mmap.

## Installation

### Prebuilt packages

Each release has packages for Linux, macOS and Windows:
[register and download](https://neurojson.org/wiki/index.cgi?keywords=registration&tool=njq&ref=github)
them, or get them from [SourceForge](https://sourceforge.net/projects/neurojson/files/njq/); the
[releases page](https://github.com/NeuroJSON/njq/releases) lists their checksums. Every commit on `main` that
passes the tests is packaged the same way (the `release` workflow's artifacts, and the
`njq/` subfolder of the NeuroJSON nightly folder, as `njq-<platform>-github-latest.*`):

| Platform | Packages | Installs |
|---|---|---|
| Linux x86_64, aarch64 (glibc 2.17 or later: RHEL/CentOS 7+, Debian 8+, Ubuntu 14.04+) | `.deb`, `.rpm`, `.tar.gz` | `/usr/bin/njq` and its manual page (`man njq`) |
| macOS (one universal binary: Apple Silicon and Intel) | `.pkg`, `.tar.gz` | `/usr/local/bin/njq` and its manual page |
| Windows x86_64 | `-setup.exe` (Inno Setup), `.zip` | for the current user (no administrator rights needed), and adds njq to the PATH |

```shell
sudo apt install ./njq_0.3.1_amd64.deb             # Debian, Ubuntu
sudo dnf install ./njq-0.3.1-1.x86_64.rpm          # RHEL, Rocky, Fedora
sudo installer -pkg njq-0.3.1-macos-universal.pkg -target /    # macOS
```

The packages are not signed: on macOS, allow the installer under System Settings, Privacy &
Security; on Windows, choose "More info" and "Run anyway" if SmartScreen asks.

### From crates.io

With Rust 1.88 or newer, `cargo install` builds njq and puts it in `~/.cargo/bin`:

```shell
cargo install njq
```

### From source

njq is built from source with Rust 1.88 or newer. It needs
[jdai-rs](https://github.com/NeuroJSON/jdai-rs) checked out beside it:

```shell
git clone https://github.com/NeuroJSON/jdai-rs.git
git clone https://github.com/NeuroJSON/njq.git
cd njq
cargo build --release          # or: make release
```

The executable is `target/release/njq`; copy it to a directory in your `PATH`. The manual page
is `doc/njq.1`: read it with `man -l doc/njq.1`, or install it as
`$PREFIX/share/man/man1/njq.1`. `njq --help` lists the options.

## Quick start

The examples in this README use this file, `study.json`:

```json
{"name": "demo", "subjects": [
  {"id": "s01", "age": 34, "group": "ctl", "scores": [3, 5, 4]},
  {"id": "s02", "age": 27, "group": "pat", "scores": [2, 2, 3]},
  {"id": "s03", "age": 45, "group": "pat", "scores": [5, 4, 5]}
]}
```

```sh
$ njq -c '.subjects[0].id' study.json
"s01"
$ njq -c '[.subjects[] | select(.age > 30) | .id]' study.json
["s01","s03"]
$ njq -c '.subjects | map({id, mean: (.scores | add / length)})' study.json
[{"id":"s01","mean":4},{"id":"s02","mean":2.3333333333333335},{"id":"s03","mean":4.666666666666667}]
$ njq -c '.subjects | group_by(.group) | map({group: .[0].group, n: length})' study.json
[{"group":"ctl","n":1},{"group":"pat","n":2}]
$ njq -r '.subjects[] | [.id, .age, .group] | @csv' study.json
"s01",34,"ctl"
"s02",27,"pat"
"s03",45,"pat"
```

`-c` writes each result on one line, `-r` writes strings without quotes, and `-n` runs the
program once with `null` as its input instead of reading any.

## The jq language in njq

This section is a tour of the language, with njq's output. Everything here is jq 1.8.2's
language; njq's additions are marked as such. jq's own manual
(https://jqlang.org/manual/v1.8/) is the complete reference, and njq follows it.

A program is a **filter**: it takes one value as input and produces a stream of zero, one or
more outputs. `.` is the identity filter: it outputs its input. Simple filters combine into
larger ones with `|` and `,`, and every construct below is itself a filter.

### Filters, paths and iteration

| Syntax | Meaning | Example and output |
|---|---|---|
| `.` | the input | |
| `.key`, `."key with spaces"`, `.["key"]` | an object's member (`null` if absent) | `.name` → `"demo"` |
| `.[n]`, `.[-1]` | an array element; negative counts from the end | `.subjects[0].id` → `"s01"` |
| `.[a:b]`, `.[a:]`, `.[:b]` | a slice of an array or string | `.subjects[-1].scores[1:]` → `[4,5]` |
| `.[]` | every element (or member value): one output each | `.subjects[].id` → `"s01"` `"s02"` `"s03"` |
| `.key?`, `.[]?` | the same, without an error when the input has another type | `1 \| .a?` → (nothing) |
| `..` | the input and every value inside it, recursively | `[.. \| numbers] \| length` → `12` |

### Pipes, commas and building values

- `A | B` runs B on every output of A; `A, B` outputs A's outputs, then B's.
- `[ ... ]` collects the outputs of a filter into an array; `{...}` builds an object, where
  `{id}` is short for `{id: .id}`, `{(.k): v}` computes a key, and `{$x}` uses a variable.
- `"\( expr )"` interpolates a value into a string.

```sh
$ njq -r '.subjects[] | "\(.id)\t\(.age)"' study.json
s01	34
s02	27
s03	45
$ njq -c '.subjects | sort_by(-.age) | map(.id)' study.json
["s03","s01","s02"]
```

### Operators and conditionals

- **Arithmetic** `+ - * / %`. Beyond numbers: `+` joins strings and arrays and merges objects,
  `-` removes elements from an array, `*` merges objects recursively and repeats strings, `/`
  splits a string (`"a,b" / ","`), and `null` is the identity of `+`.
- **Comparison** `== != < <= > >=` work on any two values, in jq's order: `null` < `false` <
  `true` < numbers < strings < arrays < objects.
- **Logic** `and`, `or`, `not`: only `false` and `null` are false.
- **Alternative** `a // b`: the outputs of `a` that are not `false` or `null`, or else `b`.
- **Conditionals** `if c then a elif d then b else e end` (the `else` is optional).

```sh
$ njq -c '.missing // "default"' study.json
"default"
$ njq -c '{"a":1} * {"b":{"c":2}}' -n
{"a":1,"b":{"c":2}}
$ njq -c '[.subjects[].age] | min, max, add' study.json
27
45
106
```

### Variables, reduce and foreach

`expr as $x | body` binds each output of `expr` to `$x` in `body`. Patterns destructure arrays
and objects (`. as [$a, {b: $c}]`), and `?//` tries alternative patterns. `--arg name value`
and `--argjson name json` define variables from the command line; `$ENV` is the environment
and `$__loc__` the current file and line.

```sh
$ njq -c --arg g pat '[.subjects[] | select(.group == $g) | .id]' study.json
["s02","s03"]
$ njq -c '.subjects as [$first, $second] | $second.id' study.json
"s02"
$ njq -c 'reduce .subjects[] as $s ({}; .[$s.group] += [$s.id])' study.json
{"ctl":["s01"],"pat":["s02","s03"]}
```

`reduce EXPR as $x (INIT; UPDATE)` folds a stream into one value; `foreach EXPR as $x (INIT;
UPDATE; EXTRACT)` outputs every intermediate state. `label $out | ... break $out` stops a
generator early, which `limit(n; f)`, `first(f)`, `until` and `isempty` use.

### Defining functions, and modules

```sh
$ njq -c 'def mean: add / length; [.subjects[].scores | mean]' study.json
[4,2.3333333333333335,4.666666666666667]
```

`def name: body;` defines a function; parameters are filters (`def f(g): ...`, which may be
called with a generator) or values (`def f($x): ...`). Functions may recurse (non-tail
recursion up to about 100,000 levels). Definitions can be shared in **modules**:
`import "mylib" as lib; lib::fn` finds `mylib.jq` in the `-L` directories (and `~/.jq`),
`include "mylib";` pastes the definitions in, and `import "data" as $d;` binds the values of
`data.json` to `$d`. In njq a data module may be any input format, named with its extension
(`import "scan.bjd" as $s;`).

### Paths and assignment

A *path expression* such as `.subjects[1].age` names a location. `path(f)` outputs the paths
`f` refers to, `paths` and `paths(f)` list the paths in a value, and `getpath`, `setpath`,
`delpaths`, `to_entries`, `from_entries` and `with_entries` work with them directly.
Assignment returns the whole input with the change made:

| Form | Meaning |
|---|---|
| `.a = v` | set every path `.a` refers to, to `v` (evaluated on the input) |
| `.a \|= f` | update every path from its old value |
| `.a += v`, `-=`, `*=`, `/=`, `%=`, `//=` | arithmetic update |
| `del(.a, .b[0])` | delete paths |

```sh
$ njq -c '.subjects[1].age += 1 | .subjects[1]' study.json
{"id":"s02","age":28,"group":"pat","scores":[2,2,3]}
$ njq -c 'del(.subjects[].scores) | .subjects[0]' study.json
{"id":"s01","age":34,"group":"ctl"}
```

### Errors

`error(msg)` raises an error; `try f catch g` handles it (`.` in `g` is the message), and
`f?` is `try f`. An uncaught error ends the current input with exit status 5 and a message that
names the input and line, as jq's does (`njq: error (at data.json:3): ...`).

```sh
$ njq -c 'try error("bad") catch "caught: \(.)"' -n
"caught: bad"
```

### Strings and regular expressions

String builtins include `length` (code points), `utf8bytelength`, `ascii_downcase`,
`ascii_upcase`, `ltrimstr`, `rtrimstr`, `startswith`, `endswith`, `split`, `join`, `explode`,
`implode`, `tostring`, `tonumber`, `tojson`, `fromjson`, `toboolean`, `indices`, `trimstr`, `trim`,
`ltrim`, `rtrim`. The regular-expression builtins `test`, `match`, `capture`, `scan`, `splits`, `sub`
and `gsub` take jq's (Oniguruma's) syntax and flags (`g` global, `i` case-insensitive, `x`
extended, `n` no empty matches, `s` single line, `p` dot matches newlines too, `l` longest):

```sh
$ njq -c '.subjects[] | select(.id | test("0[12]$")) | .id' study.json
"s01"
"s02"
$ njq -c '"x" | test("(?<=x)"), ("aa" | test("(a)\\1"))' -n     # look-behind, back-reference
true
true
```

Most patterns run on the Rust `regex` engine; those it does not support (look-ahead and
look-behind, back-references, atomic groups, possessive quantifiers) run on njq's own
backtracking engine, which gives up with an error, rather than hanging, after 10^8 steps.

### Formats

`@text`, `@json`, `@html`, `@uri`, `@csv`, `@tsv`, `@sh`, `@base64`, `@base64d`, and njq's
`@base32` and `@base32d`, format a value as text. Before a string literal they format each
interpolated value: `@uri "q=\(.name)"`. `format("csv")` is `@csv` by name.

### Dates and times

`now`, `todate`/`todateiso8601`, `fromdate`/`fromdateiso8601`, `gmtime`, `mktime`,
`strftime`, `strptime`, `localtime` and `strflocaltime`. Broken-down times are
`[year, month(0-11), day, hours, minutes, seconds, weekday, yearday]`. `localtime` and
`strflocaltime` use the zone the `TZ` variable names (a zone name such as `Europe/Paris`, a
zone file, or a POSIX rule such as `EST5EDT,M3.2.0,M11.1.0`), else the system's; njq reads the
zone files itself.

```sh
$ njq -r '1700000000 | todate, strftime("%A, %B %d %Y")' -n
2023-11-14T22:13:20Z
Tuesday, November 14 2023
```

### Inputs and streaming

njq runs the program once per input value. A file may hold many values, and with several
files they follow one another. `-n` starts with `null`, and then `input` reads the next value
and `inputs` all the rest; `-s` reads all inputs into one array first. `input_filename` and
`input_line_number` tell where the current value came from.

```sh
$ printf '[1,2,3]\n[2,-1,0]\n{"id":1,"v":2}\n' > m.jsonl
$ njq -c -n 'nth(1; inputs)' m.jsonl                 # the second value; stops reading there
[2,-1,0]
$ njq -c -s '.[1]' m.jsonl                           # the same, from an array of all values
[2,-1,0]
$ njq -c 'select(input_line_number == 2)' m.jsonl
[2,-1,0]
```

Inputs are read as they arrive: `tail -f app.log | njq -c 'select(.level == "error")'`
filters a live stream, and `first(inputs)` does not read past the first value. A long file of
JSON values (JSON Lines) is read in pieces too, so it takes no more memory than its longest value.
`tostream`, `fromstream` and `truncate_stream` turn values into `[path, leaf]` events and back;
`--seq` writes RFC 7464 record separators.

`--stream` reads an input of any format as such events without holding the document, for
documents too large for memory: njq keeps no more than the longest string and the current path,
gives each event as soon as it is read, and stops reading when the program stops asking.

```sh
$ echo '{"a":[1,{"b":2}]}' | njq -c --stream .
[["a",0],1]
[["a",1,"b"],2]
[["a",1,"b"]]
[["a",1]]
[["a"]]
$ njq -n --stream 'first(inputs | select(.[0] == ["features",10000,"id"]))[1]' huge.json
```

An object whose first member is a JData array annotation (`_ArrayType_`, ...) is read whole and
gives the events of the decoded array; `--raw-jdata` gives those of its members. A typed array
is given item by item and a table (`--soa`) record by record; column-major arrays and columnar
tables are first read into memory, as packed as they are in the file. After a parse
error, `--stream-errors` gives `[message, path]` as the last event of that input instead of
failing.

In YAML, block mappings and lists are given entry by entry; a flow collection (`[...]`,
`{...}`), a node with an anchor (`&a`) and a mapping that starts with `<<` are read whole first.
Each document of a YAML file is an input of its own under `--stream`, where otherwise a file of
several is one array of them. A member that replaces one merged before it is given as well as
that one, as the members of a repeated name are in every format.

### Builtin reference

njq has every builtin of jq 1.8.2, and a few more. `njq -n 'builtins'` lists them all.

| Category | Builtins |
|---|---|
| Types | `type`, `arrays`, `objects`, `iterables`, `booleans`, `numbers`, `strings`, `nulls`, `values`, `scalars`, `finites`, `normals`, `isfinite`, `isinfinite`, `isnan`, `isnormal` |
| Arrays and objects | `length`, `keys`, `keys_unsorted`, `has`, `in`, `map`, `map_values`, `add`, `any`, `all`, `flatten`, `min`, `max`, `min_by`, `max_by`, `sort`, `sort_by`, `group_by`, `unique`, `unique_by`, `reverse`, `contains`, `inside`, `indices`, `index`, `rindex`, `bsearch`, `transpose`, `combinations`, `walk`, `pick`, `to_entries`, `from_entries`, `with_entries`, `INDEX`, `IN`, `JOIN` |
| Paths | `path`, `paths`, `leaf_paths`, `getpath`, `setpath`, `delpaths`, `del`, `tostream`, `fromstream`, `truncate_stream` |
| Generators | `empty`, `range`, `limit`, `skip`, `first`, `last`, `nth`, `until`, `while`, `repeat`, `recurse`, `isempty`, `input`, `inputs`, `splits`, `scan` |
| Strings | see [Strings and regular expressions](#strings-and-regular-expressions) and [Formats](#formats) |
| Math | `abs`, `floor`, `ceil`, `round`, `trunc`, `rint`, `nearbyint`, `sqrt`, `cbrt`, `pow`, `log`, `log2`, `log10`, `log1p`, `exp`, `exp2`, `exp10`, `expm1`, `pow10`, `sin`, `cos`, `tan`, `asin`, `acos`, `atan`, `atan2`, `sinh`, `cosh`, `tanh`, `asinh`, `acosh`, `atanh`, `fabs`, `fmod`, `fdim`, `fmax`, `fmin`, `fma`, `hypot`, `ldexp`, `scalb`, `scalbln`, `significand`, `logb`, `frexp`, `modf`, `gamma`, `lgamma`, `tgamma`, `lgamma_r`, `erf`, `erfc`, `j0`, `j1`, `jn`, `y0`, `y1`, `yn`, `drem`, `remainder`, `nextafter`, `nexttoward`, `copysign`, `infinite`, `nan` |
| Program and environment | `env`, `$ENV`, `$__loc__`, `input_filename`, `input_line_number`, `builtins`, `debug`, `stderr`, `halt`, `halt_error`, `error`, `get_search_list`, `get_prog_origin`, `get_jq_origin`, `modulemeta`, `now`, `have_literal_numbers`, `have_decnum` |
| njq additions | `dtype`, `shape`, `ndim`, `numel`, `isnd`, `isext`, `ndarray`, `astype`, `reshape`, `tolist`, `ext`, `exttype`, `extdata`, `input_format`, `jsonpath`, `tojsonpath`, `toarray`, `@base32d`; kept from earlier versions of jq: `leaf_paths`, `pow10`, `ascii`, `dateadd`, `datesub`, `date` |

## Command line options

```
njq [OPTIONS] FILTER [FILES...]
njq [OPTIONS] --args FILTER [ARGUMENTS...]
njq [OPTIONS] --jsonargs FILTER [JSON_VALUES...]
```

The FILTER may also come from a file (`-f`). With no FILES, standard input is read.

**jq's options**, with jq's meaning:

| Option | Meaning |
|---|---|
| `-n`, `--null-input` | run once with `null` as the input (use `input`/`inputs` to read) |
| `-R`, `--raw-input` | each line of the input is a string |
| `-s`, `--slurp` | read all inputs into one array (with `-R`: all text into one string) |
| `-c`, `--compact-output` | one line per result |
| `-r`, `--raw-output` / `-j`, `--join-output` / `--raw-output0` | strings without quotes; also without newlines; followed by NUL |
| `-a`, `--ascii-output` | escape characters outside ASCII |
| `-S`, `--sort-keys` | sort object keys |
| `-C` / `-M` | colors on / off (colors follow `JQ_COLORS`; `NO_COLOR` turns them off by default) |
| `--tab`, `--indent n` | indentation (0-7 spaces; 0 still breaks the lines, -1 is a tab) |
| `--unbuffered`, `--seq` | flush each result; RFC 7464 output |
| `--stream`, `--stream-errors` | read inputs as `[path, leaf]` events, without holding them; parse errors as events |
| `-f file`, `--from-file file` | read the filter from a file |
| `-L dir`, `--library-path dir` | search modules in `dir` |
| `--arg n v`, `--argjson n json` | define `$n` (also in `$ARGS.named`) |
| `--slurpfile n file`, `--rawfile n file` | `$n` = the file's values as an array / its text (any input format for `--slurpfile`) |
| `--args`, `--jsonargs` | the remaining arguments are `$ARGS.positional` (strings / JSON) |
| `-e`, `--exit-status` | exit 1 if the last result was `false` or `null`, 4 if there was none |
| `-V`, `--version`, `-h`, `--help` | version, help |

**njq's options**:

| Option | Meaning |
|---|---|
| `-I`, `--input-format fmt` | `auto` (default: from the file name, then the content), `json`, `bjd`, `ubj`, `msgpack`, `yaml` |
| `-O`, `--output-format fmt` | `json` (default), `bjd`, `ubj`, `msgpack`, `yaml` |
| `-o`, `--output file` | write to a file; its extension gives the format |
| `-K`, `--keep-format` | write each result in its input's format |
| `-z`, `--compress m`, `--level n` | compress arrays on output: `zlib`, `gzip`, `zstd`, `lz4`, `lzma`, … |
| `--jdata` | in JSON output, write typed arrays as JData annotations (lossless) |
| `--raw-jdata` | do not decode JData annotations on input |
| `--soa` | write arrays of records as structure-of-arrays (BJData) |
| `--in-place` | replace each FILE by the results, in its own format |
| `--no-lazy` | read JSON-Mmap files whole |
| `--force-tty` | allow binary output to a terminal |

**Exit status**: 0 success; 1 or 4 with `-e` (see above); 2 usage error, or an input that could
not be read or parsed; 3 the filter did not compile; 5 an error at run time.

## Binary JSON and JData

### Formats and conversion

| Format | Extensions | Notes |
|---|---|---|
| JSON | `.json`, `.jdt`, `.jnii`, `.jmsh`, `.jbids`, ... | accepts `NaN`, `Infinity`, jq's `nan` |
| BJData | `.bjd`, `.jdb`, `.bnii`, `.bmsh`, `.pmat`, `.jbat` | typed N-D arrays, SoA records, extensions |
| UBJSON | `.ubj` | read as BJData with big-endian numbers; needs `-I ubj` or the extension |
| MessagePack | `.msgpack`, `.mpk` | |
| YAML | `.yaml`, `.yml` | |

Without an extension (or from standard input) the format is told from the content. Output is
JSON unless `-O` or `-o` says otherwise, so converting is the identity filter:

```sh
njq -O bjd . study.json > study.bjd        # JSON to BJData
njq -o study.msgpack . study.json          # JSON to MessagePack, format from the name
njq . study.bjd                            # BJData to JSON
njq -c 'input_format' study.msgpack        # "msgpack"
```

njq refuses to write binary output to a terminal unless `--force-tty` is given.

### Typed N-D arrays

BJData stores numeric arrays as typed, packed, N-dimensional blocks, and JData describes them
in JSON with `_ArrayType_`/`_ArraySize_` annotations. To a filter such an array is a nested
array, and every builtin works on it, but njq keeps it packed and typed wherever it can. With
a small 2x3x4 `uint8` array (made by the last example of this section):

```sh
$ njq -c '.img | dtype, shape, ndim, numel' scan.bjd
"uint8"
[2,3,4]
3
24
$ njq -c '.img[1][2]' scan.bjd               # a slice is still typed
[20,21,22,23]
$ njq -c '.img[1][2] | dtype' scan.bjd
"uint8"
$ njq -c '.img | flatten | add' scan.bjd     # the sum of all elements
276
$ njq -c '.img | reshape([6, -1]) | shape' scan.bjd
[6,4]
$ njq -c '.img[0] | tolist' scan.bjd
[[0,1,2,3],[4,5,6,7],[8,9,10,11]]
```

- Indexing, slicing, `.[]`, `length`, `keys`, `paths`, comparisons and `tojson` treat the array
  as nested lists. `add` follows jq: on a 3-D array it adds the 2-D slices (joining their
  rows), so `flatten | add` sums the elements.
- `map(f)` keeps the array typed when the results are numbers (or typed arrays of one shape):
  in the same element type when they fit it, else as doubles. An assignment that stores values
  of the element type keeps the array typed; otherwise the array becomes a plain list.
- On output, an array that was not changed is written back as it was read: same element type,
  same dimensions, no conversion.

njq's typed-array builtins:

| Builtin | Result |
|---|---|
| `dtype` | the element type of an array, or the type of a typed number: `int8` `uint8` `int16` `uint16` `int32` `uint32` `int64` `uint64` `half` `single` `double` `bool` `char` `byte`; `null` otherwise |
| `shape`, `ndim`, `numel` | the dimensions, their count, the number of elements |
| `isnd` | whether the value is a typed array |
| `ndarray`, `ndarray($t)` | pack a rectangular nested list into a typed array (of the common type, or of `$t`) |
| `astype($t)` | convert to another element type (integers saturate; `bool` is nonzero) |
| `reshape($dims)` | the same elements in new dimensions; one may be `-1` |
| `tolist` | plain nested lists |
| `isext`, `ext($id; $bytes)`, `exttype`, `extdata` | BJData extension values: test, build, read |

```sh
$ njq -c '[[1,2],[3,4]] | ndarray("int16") | dtype, shape' -n
"int16"
[2,2]
$ njq -n -O bjd '{"img": ([range(24)] | ndarray("uint8") | reshape([2,3,4]))}' > scan.bjd
```

### JData annotations and compression

JData annotations in JSON input are decoded: `{"_ArrayType_":"uint8","_ArraySize_":[2,2],
"_ArrayData_":[1,2,3,4]}` is a 2x2 `uint8` array to a filter, and compressed arrays
(`_ArrayZipType_`: zlib, gzip, zstd, lz4, lzma, ...) are decompressed. `--raw-jdata` keeps the
annotation objects instead. In JSON output, typed arrays are plain nested lists, unless
`--jdata` writes them as annotations, which keeps their type; `-z` (with `--level`) compresses
them, in JSON (`--jdata`) or BJData output alike; arrays too small to gain are left as they are.

```sh
$ njq -c '.img | dtype, tolist' <<< '{"img":{"_ArrayType_":"uint8","_ArraySize_":[2,2],"_ArrayData_":[1,2,3,4]}}'
"uint8"
[[1,2],[3,4]]
$ njq -c --jdata '.img[0]' scan.bjd
{"_ArrayType_":"uint8","_ArraySize_":[3,4],"_ArrayData_":[0,1,2,3,4,5,6,7,8,9,10,11]}
$ njq -c --jdata -z zlib '.' big.bjd > big.jdt      # compressed, annotated JSON
```

`--soa` writes an array of records (objects with the same keys) as one BJData
structure-of-arrays container, which is smaller and faster to read.

### Streams of documents

A file of several concatenated BJData or MessagePack documents is a stream of inputs, as a
JSON file of several values (or JSON Lines) is:

```sh
$ njq -n -O bjd '{"id":1},{"id":2},{"id":3}' > stream.bjd
$ njq -c '.id' stream.bjd
1
2
3
```

### Editing files in place

`--in-place` writes each file's results back to it, in its own format (or `-O`'s): the results
go to a temporary file beside it, which replaces the original only when the run succeeds, with
its permissions kept.

```sh
njq --in-place '.meta.subject = "s02"' scan.bjd      # still BJData, the image untouched
```

### JSON-Mmap: reading one member of a large file

A [JSON-Mmap](https://neurojson.org/jsonmmap/draft1) file (`.jmat`, `.pmat`, or any JSON or
BJData document that starts with a JSON-Mmap table) records where each member is. When the
filter starts with a plain path, `.frames[100].meta | ...`, or is a JSONPath query of names and
indices, `$.frames[100].meta`, njq parses only that member; the rest of the file is not read.
`--no-lazy` reads the whole file.

### Numbers and types

- A filter sees jq's numbers: arithmetic is in double precision. Whole numbers beyond 2^53,
  64-bit integers from binary input, and very long integer literals stay exact while
  unchanged (`12345678901234567890` prints as written).
- As in jq 1.8.2, a decimal literal keeps its spelling until arithmetic changes it:
  `1.000` prints `1.000`, and `100e-2` prints `1.00`.
- `NaN` is written as `null` and the infinities as the largest doubles, as jq writes them.
- On binary output, the results of a text input (JSON, YAML, or `-n`) write whole numbers in
  the smallest integer type that holds them; the results of a binary input keep the types they
  were read with; numbers computed by the filter are doubles.

## JSONPath (RFC 9535)

[JSONPath](https://www.rfc-editor.org/rfc/rfc9535) is a standard query syntax for selecting
values in a JSON document. njq supports all of RFC 9535, as a builtin and as a whole filter:

```sh
$ njq -c '$.subjects[?@.age > 30].id' study.json          # a filter that is a query
"s01"
"s03"
$ njq -c '$..scores[0]' study.json
3
2
5
$ njq -c '[jsonpath("$.subjects[*].id")]' study.json      # the builtin, inside a program
["s01","s02","s03"]
```

A filter that starts with `$` followed by `.`, `[` or nothing is a JSONPath query (no jq
program starts that way: a jq variable is `$name`), and runs as `jsonpath("...")`.

| JSONPath | Selects | jq equivalent |
|---|---|---|
| `$` | the root | `.` |
| `$.a`, `$['a']` | a member | `.a`, `.["a"]` |
| `$[0]`, `$[-1]` | an element | `.[0]`, `.[-1]` |
| `$[1:5:2]`, `$[::-1]` | a slice, with a step | `.[1:5]` (no step) |
| `$[*]`, `$.*` | all children | `.[]` |
| `$[0,2]`, `$['a','b']` | several | `.[0], .[2]` |
| `$..a`, `$..*` | descendants, at any depth | `.. \| .a?` |
| `$[?@.age > 30]` | children that pass a filter | `.[] \| select(.age > 30)` |

Filters compare with `== != < <= > >=`, combine with `&&`, `||`, `!` and parentheses, test
existence (`$[?@.isbn]`), and call the five standard functions: `length(v)`, `count(nodes)`,
`value(nodes)`, `match(s, re)` and `search(s, re)`. The patterns of `match` and `search` are
I-Regexp (RFC 9485): `match` must match the whole string, `search` any part, and `^` and `$`
are ordinary characters. A query that is not valid, or not well-typed (`$[?length(@.*) > 1]`),
is an error that points at the problem.

Every selected node keeps its path, so queries work with jq's path machinery:

```sh
$ njq -c '[path(jsonpath("$..age")) | tojsonpath]' study.json
["$['subjects'][0]['age']","$['subjects'][1]['age']","$['subjects'][2]['age']"]
$ njq -c 'jsonpath("$..age") |= . + 1 | [.subjects[].age]' study.json
[35,28,46]
```

`tojsonpath` writes a jq path array as an RFC 9535 Normalized Path.

**JSON Lines and streams.** A query applies to one input value at a time. To index the values
of a JSON Lines file, or of a stream of binary documents, as one array, as jsonlab's
`jsonpath.m` does, add `-s`:

```sh
$ njq -c '$[1]' m.jsonl          # element 1 of each line
2
-1
$ njq -c -s '$[1]' m.jsonl       # the second line
[2,-1,0]
```

## Compatibility with jq

njq follows jq 1.8.2, and is tested against jq's own test files on every commit (they are in
`tests/`, under jq's MIT license, `tests/LICENSE.jq`):

| Test file | Cases passed |
|---|---|
| `jq.test` (the language and builtins) | 532 of 550 |
| `man.test` (the manual's examples) | 231 of 231 |
| `onig.test`, `manonig.test` (regular expressions) | 47 of 47, 19 of 19 |
| `base64.test`, `uri.test`, `optional.test` | 10 of 10, 20 of 20, 2 of 2 |
| `njq.test` (njq's own cases; jq builtins checked against jq 1.8.2's output) | 396 of 396 |
| `jsonpath-cts.json` (the JSONPath Compliance Test Suite) | 753 of 753 |

A differential test also runs 124 programs through a reference jq and njq and compares the
outputs; against jq 1.8.2 the only differences are the known ones below.

Where njq differs from jq 1.8.2:

| Difference | Why |
|---|---|
| `erf`, `erfc` and the Bessel functions (`j0` … `yn`) agree with glibc's to 13 significant digits or more, not always to the last digit | they are njq's own code; Rust has no such functions |
| values may nest to any depth in a filter; jq has errors such as `Path too deep` and `Comparison too deep` beyond 10,000 levels (12 `jq.test` cases) | njq needs no such limit to be safe |
| `input` with no input left reports `No more inputs` (one `jq.test` case) | jq's command line says the same; its test harness says `break` |
| a decimal literal in exponent form (`1e2`) prints as a double (`100`), not decNumber's `1E+2`, and `1E+1000` is the largest double (3 cases); `-0` in a program is `-0`, not `0` | njq keeps plain spellings only |
| the text of JSON parse errors differs, and `NaN1` is read as `NaN` (2 cases) | njq reads JSON with jdai-rs |
| non-tail recursion stops at about 100,000 levels (`Maximum recursion depth exceeded`), and a program nests at most 10,000 levels | an error, never a crash |
| `leaf_paths`, `pow10`, `ascii` and a few more that jq removed are kept | scripts written for earlier versions |
| `strptime` refuses text left over after the format | jq appends the leftover text |
| `tgamma` of whole numbers is exact (`tgamma(13)` is `479001600`) | glibc's is a few ulps off |
| njq's additions (typed arrays, JSONPath, `@base32d`, ...) are extra builtins | no jq program uses those names |

## Performance

`make bench` (`bench/bench.py`) runs the same programs through a reference jq and njq on
generated data, and checks that both print the same output. The table below compares njq with
jq 1.8.2 (built from its release source with the default `-O2`), on an AMD Ryzen 9 5900X
(Linux 6.8) with nothing else running; times are the median of 5 runs, memory is the peak
resident size. The data are 200,000 records (18.7 MB of JSON; the same as JSON Lines),
2,000,000 numbers (7.8 MB), and a map of 50,000 shapes whose coordinates have 18 digits
(23.8 MB of GeoJSON).

| case | jq 1.8.2 (s) | njq (s) | speedup | jq MB | njq MB |
|---|---:|---:|---:|---:|---:|
| parse and print (`.`) | 0.958 | 0.566 | 1.69x | 415 | 352 |
| compact print (`-c .`) | 0.811 | 0.524 | 1.55x | 415 | 335 |
| `length` | 0.654 | 0.305 | 2.15x | 396 | 317 |
| `map(select(.v > 500)) \| length` | 0.780 | 0.428 | 1.82x | 402 | 320 |
| `map(.v) \| add` | 0.804 | 0.453 | 1.77x | 407 | 318 |
| `sort_by(.v)` | 1.183 | 0.592 | 2.00x | 418 | 365 |
| `group_by(.nested.a.b)` | 1.142 | 0.678 | 1.68x | 418 | 365 |
| `unique_by(.name[0:3])` | 1.014 | 0.599 | 1.69x | 422 | 371 |
| `reduce` building an object | 1.303 | 0.479 | 2.72x | 396 | 317 |
| `from_entries` | 1.152 | 0.734 | 1.57x | 480 | 328 |
| `test(regex)` on each record | 1.063 | 0.604 | 1.76x | 398 | 319 |
| string functions | 1.410 | 0.586 | 2.41x | 408 | 322 |
| `[paths] \| length` | 2.214 | 0.889 | 2.49x | 674 | 767 |
| `tojson` | 0.997 | 0.536 | 1.86x | 445 | 353 |
| `map(.v \|= . * 2)` | 1.388 | 0.557 | 2.49x | 478 | 322 |
| `del(.[].tags)` | 1.043 | 0.561 | 1.86x | 463 | 375 |
| `to_entries` on each record | 1.670 | 0.767 | 2.18x | 453 | 345 |
| JSON Lines, filtered line by line | 0.396 | 0.267 | 1.48x | 10 | 10 |
| JSON Lines, slurped (`-s`) | 0.685 | 0.314 | 2.18x | 396 | 300 |
| JSON Lines, first line only | 0.004 | 0.003 | 1.10x | 10 | 10 |
| `--stream`, every event | 1.821 | 1.675 | 1.09x | 10 | 10 |
| `--stream`, up to the first match | 0.010 | 0.012 | 0.82x | 10 | 10 |
| 2M numbers: `add` | 0.770 | 0.124 | 6.23x | 186 | 58 |
| 2M numbers: `min, max` | 0.536 | 0.123 | 4.37x | 186 | 58 |
| 2M numbers: `map(. * 2)` | 0.820 | 0.354 | 2.32x | 248 | 104 |
| 18-digit decimals: `length` | 0.482 | 0.327 | 1.48x | 246 | 198 |
| 18-digit decimals: print (`-c .`) | 0.678 | 0.510 | 1.33x | 285 | 218 |
| 18-digit decimals: `min, max` of a coordinate | 0.651 | 0.540 | 1.21x | 259 | 212 |
| recursive functions: types of the records | 8.560 | 4.293 | 1.99x | 396 | 317 |
| recursive functions: types of the map data | 3.658 | 2.624 | 1.39x | 246 | 198 |
| **geometric mean** | | | **1.86x** | | |

Every case printed exactly the same output with both tools. Against jq 1.7.1, which is
faster than 1.8.2 in most cases, the geometric mean was 1.66x (njq 0.3.0). The gain is smallest where
a run is mostly reading or streaming: `--stream`, long decimals and the first line of a file
take about as long as in jq, and a very short `--stream` run a little longer. `[paths]` is the
one case that takes more memory than in jq.

Run it on your machine with `make bench JQ=/path/to/jq` (`RUNS=` and `SCALE=` change the number
of runs and the size of the data).

### Binary JSON versus JSON

`bench/formats.py` runs the same programs with njq on the same data stored as JSON, BJData and
MessagePack, with JSON output and with output in the input's own format, and checks that all
of them give the same result. The data: the 200,000 records and 2,000,000 numbers above, and a
128 x 128 x 128 volume of 8-bit values (an image). In the binary files the numbers are one
typed array of doubles and the volume one typed `uint8` array; MessagePack has no typed
arrays, so it stores them element by element. Times are the median of 5 runs, in seconds; the
speedup over JSON to JSON is in parentheses.

| file | JSON | BJData | MessagePack |
|---|---:|---:|---:|
| records | 18.8 MB | 16.0 MB | 12.4 MB |
| numbers | 7.8 MB | 16.0 MB | 18.0 MB |
| volume | 7.5 MB | 2.1 MB | 3.2 MB |

| data | program | JSON→JSON | BJData→JSON | BJData→BJData | MsgPack→JSON | MsgPack→MsgPack |
|---|---|---:|---:|---:|---:|---:|
| records | `.` (convert) | 0.537 | 0.520 (1.0x) | 0.567 (0.9x) | 0.445 (1.2x) | 0.373 (1.4x) |
| records | `map(select(.v > 500))` | 0.611 | 0.616 (1.0x) | 0.647 (0.9x) | 0.551 (1.1x) | 0.521 (1.2x) |
| records | `map(.v \|= . * 2)` | 0.645 | 0.628 (1.0x) | 0.687 (0.9x) | 0.556 (1.2x) | 0.483 (1.3x) |
| records | `group_by(.nested.a.b) \| map(length)` | 0.689 | 0.719 (1.0x) | 0.719 (1.0x) | 0.621 (1.1x) | 0.614 (1.1x) |
| records | `map(.v) \| add` | 0.451 | 0.471 (1.0x) | 0.471 (1.0x) | 0.403 (1.1x) | 0.402 (1.1x) |
| numbers | `.` (convert) | 0.339 | 0.315 (1.1x) | 0.052 (6.6x) | 0.414 (0.8x) | 0.173 (2.0x) |
| numbers | `add` | 0.127 | 0.035 (3.6x) | 0.035 (3.6x) | 0.135 (0.9x) | 0.134 (0.9x) |
| numbers | `[min, max]` | 0.125 | 0.042 (3.0x) | 0.042 (3.0x) | 0.145 (0.9x) | 0.146 (0.9x) |
| numbers | `map(. * 2)` | 0.608 | 0.623 (1.0x) | 0.353 (1.7x) | 0.734 (0.8x) | 0.474 (1.3x) |
| numbers | `.[1000:2000]` | 0.088 | 0.027 (3.3x) | 0.026 (3.4x) | 0.127 (0.7x) | 0.126 (0.7x) |
| volume | `.` (convert) | 0.368 | 0.090 (4.1x) | 0.013 (27.8x) | 0.207 (1.8x) | 0.137 (2.7x) |
| volume | `.[64]` (one slice) | 0.103 | 0.008 (12.4x) | 0.008 (13.4x) | 0.125 (0.8x) | 0.127 (0.8x) |
| volume | `flatten \| add` | 0.168 | 0.024 (6.9x) | 0.024 (6.9x) | 0.140 (1.2x) | 0.137 (1.2x) |
| volume | `flatten \| max` | 0.152 | 0.018 (8.3x) | 0.018 (8.4x) | 0.136 (1.1x) | 0.136 (1.1x) |
| volume | dimensions | 0.099 | 0.007 (14.2x) | 0.007 (13.6x) | 0.124 (0.8x) | 0.126 (0.8x) |

What this shows:

- **Typed arrays are where binary JSON pays off.** A BJData typed array is read as one block
  and stays packed: copying, slicing and reducing it work on the block, so a volume is
  converted 28x faster, and sliced or measured 12-14x faster, than the same data as JSON text.
  Computing on every element (`map(. * 2)`) still gains 1.7x when the result is written back
  as BJData.
- **For records** (many small objects) the formats are close: with JSON output, binary input
  is 1.0-1.2x as fast as JSON input, because most of the time goes to building and evaluating
  the objects, which is the same whatever their source. Writing records as BJData costs slightly
  more than JSON, because njq lays out arrays of uniform records as structure-of-arrays, which is
  usually smaller.
- **MessagePack** has no typed arrays: it gains 1.1-1.4x on records, whose files are smaller,
  and 2.0-2.7x when an array is converted to MessagePack again, but a large array read element
  by element can take longer than the same array as JSON (0.7-1.2x; 1.8x to convert the volume).
- File size depends on the data: the volume is 3.6x smaller in BJData than in JSON, but the
  doubles are 2x larger, because JSON writes `1.5` in 3 bytes and a double takes 8.

Run it with `python3 bench/formats.py` (`--runs`, `--scale`).

## Limits and safety

njq is written in safe Rust: both crates forbid `unsafe` code, so a hostile program or file
cannot corrupt memory. What remains is making sure that no input crashes njq or exhausts the
machine, which the tests (`crates/njq/tests/fuzz.rs`) check under memory and time limits:

- **Deep values.** Values nested deeper than the stack (`reduce range(1000000) as $i (null;
  [.])`) are built, printed, compared, converted and freed without overflowing the stack.
  Recursion in the program itself stops with `Maximum recursion depth exceeded` (about 100,000
  levels of non-tail calls), as do operations on paths millions of steps long.
- **Nesting in text.** A program nests at most 10,000 levels; a regular expression 1,000
  groups or classes; a JSONPath filter 500 expressions. JSON text nests at
  most 10,000 levels, as in jq; BJData, MessagePack and YAML inputs about a thousand (jdai-rs's
  readers).
- **Large results.** `"x" * n` stops with `Repeat string result too long` beyond 2 GB; an
  array index beyond 536,870,911 is `Array index too large` (both as in jq); where memory for
  a large array or string cannot be had, the result is an error, not a crash.
- **Hostile files.** Counts and lengths longer than the data, dimensions whose product
  overflows, compressed arrays that inflate beyond their declared size ("zip bombs"), and YAML
  aliases or nested keys that expand exponentially ("billion laughs") are errors, found before
  anything large is allocated. So is a count of more than 2^20 items that take no bytes, such as
  the nulls of a UBJSON array. An array without elements may declare any dimensions (1000000000 x 0)
  and has a `length` and `shape`; to print it or go through its rows is an error above 2^20 rows.
- **Runaway matching.** The backtracking regular-expression engine gives up after 10^8 steps.
- **Arithmetic.** Sizes and dates are computed with checked arithmetic: `reshape` to
  dimensions whose product overflows, or `mktime` of fields beyond a C `int`, is an error.

Programs that are infinite or enormous by design (`range(1e18)`, `[paths]` of a value nested
100,000 deep) still run until they are stopped, as in jq; run untrusted programs under a time
and memory limit (`timeout`, `ulimit -v`).

## Compile and test njq

```shell
make release      # target/release/njq
make check        # rustfmt --check, clippy -D warnings, all tests, man page lint
make conform      # jq's test files and njq.test, with their pass counts
make difftest     # compare with a reference jq: make difftest JQ=/path/to/jq-1.8.2
make coverage     # line coverage of all tests (cargo-llvm-cov); fails below 95%
make bench        # time njq against a reference jq: make bench JQ=/path/to/jq
make pretty       # cargo fmt
```

The tests cover the language (jq's test files), the command line (`crates/njq/tests/cli.rs`),
the binary formats (jdai-rs's reference files must pass through unchanged), JSONPath, time
zones (against `date`), and fuzzing of programs, binary inputs, regular expressions and
JSONPath queries with memory and time limits (`NJQ_FUZZ_N` and `NJQ_FUZZ_SEED` set the number
of cases and the seed). The continuous integration runs all of them, a differential test
against jq 1.8.2, and the coverage check, on every push.

## Contribution and Feedback

njq is an open-source project. You can not only use it and modify it as you wish, but also
contribute your changes back so that everyone else can enjoy the improvement. To contribute,
get the source code with

```shell
git clone https://github.com/NeuroJSON/njq.git njq
```

or browse the github site at https://github.com/NeuroJSON/njq. Make your changes, run
`make pretty` and `make check`, and submit them as a "pull request" on github. The project
maintainer, Dr. Qianqian Fang, will review the changes and choose to accept the patch.

We appreciate any suggestions and feedback from you. Please use the NeuroJSON forum to report
any questions you may have regarding njq:

[NeuroJSON forum](https://github.com/orgs/NeuroJSON/discussions)

## Acknowledgement

njq's language implementation, regular-expression backtracker, JSONPath engine and time-zone
reader are its own. It is built on, and includes test data from, the projects below:

1. **jdai-rs**: https://github.com/NeuroJSON/jdai-rs
   - Copyright (C) 2026 Qianqian Fang
   - License: BSD 3-Clause or GPL version 3 or later
   - Used for: reading and writing JSON, BJData, UBJSON, MessagePack, YAML, JData and JSON-Mmap
2. **regex**, **stacker** and **ryu** (Rust crates): https://crates.io
   - License: MIT or Apache License 2.0
   - Used for: regular expressions, deep recursion, number formatting
3. **jq**: https://github.com/jqlang/jq (version 1.8.2)
   - Copyright (C) 2012 Stephen Dolan and the jq contributors
   - License: MIT License (tests/LICENSE.jq)
   - Used for: the language njq implements, and its test files `tests/jq.test`, `man.test`,
     `onig.test`, `manonig.test`, `base64.test`, `uri.test`, `optional.test`
4. **JSONPath Compliance Test Suite**: https://github.com/jsonpath-standard/jsonpath-compliance-test-suite
   - Copyright 2020 VMware, Inc.
   - License: BSD 2-Clause License (tests/LICENSE.jsonpath-cts)
   - Used for: `tests/jsonpath-cts.json`
