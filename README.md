# njq (neojq): jq for JSON and binary JSON

- **Copyright:** (C) 2026 Qianqian Fang \<q.fang at neu.edu\>
- **License:** BSD 3-Clause or GNU GPL version 3 or later, at your choice
- **Version:** 0.1.0

njq is a from-scratch Rust implementation of the [jq](https://jqlang.org) language
that queries, transforms and converts **JSON, BJData, UBJSON, MessagePack and YAML**
alike. It reads and writes these formats through
[jdai-rs](https://github.com/NeuroJSON/jdai-rs), so [JData](https://neurojson.org/jdata/draft3)
annotations are decoded on input. Typed N-D arrays (BJData optimized containers,
`_ArrayType_`/`_ArraySize_` annotations, compressed arrays) look like nested arrays to
a filter but stay typed and zero-copy when passed through.

```sh
njq '.subjects[] | select(.age > 30) | .id' study.json      # jq as usual
njq -c '.data | [dtype, shape]' volume.bnii                 # query binary JSON
njq -O bjd . big.json > big.bjd                             # convert JSON -> BJData
njq '.meta.subject = "s02"' -o out.jdb in.jdb               # edit and keep binary
njq -c --jdata '.img' scan.bnii                             # typed array as JData JSON
```

## Compatibility with jq

njq targets jq 1.7.1. The jq 1.7.1 test suites run on every `make check`:
446 of 447 cases of `tests/jq.test` pass, and all of `tests/man.test` (224) and of the
regex suites `tests/onig.test` (40) and `tests/manonig.test` (17). These test files are
jq's own, under its MIT licence (`tests/LICENSE.jq`). `tests/njq.test` adds 345 cases
of njq's: jq builtins and error messages whose expected outputs come from jq 1.7.1, and
njq's typed-array and extension builtins.
The one case that differs is `input` at the end of input: it reports
`No more inputs` (as the jq CLI does) rather than the test harness's `break`.

As in jq 1.7.1, a decimal literal in the input or the program keeps its
spelling until arithmetic changes it (`1.000` prints `1.000`, `100e-2` prints
`1.00`); exponent forms such as `1e2` are written as doubles (`100`). In binary
output such a literal is a double.

### JSONPath

`jsonpath($query)` runs a JSONPath query (RFC 9535) on the input and outputs the
selected nodes. All of the RFC is supported, and all 753 cases of the JSONPath
Compliance Test Suite pass (`tests/jsonpath-cts.json`, BSD-2). The nodes keep their
paths, so the query also works for updates:

```sh
njq '[jsonpath("$.store.book[?@.price < 10].author")]' store.json
njq 'jsonpath("$..price") |= . * 2' store.json
njq '[path(jsonpath("$..price")) | tojsonpath]' store.json   # ["$['store']['book'][0]['price']", ...]
```

A filter that is itself a JSONPath query (it starts with `$` then `.`, `[` or nothing,
which no jq program does) runs as `jsonpath("…")`, and a query of names and indices
alone reads only that member of a JSON-Mmap file:

```sh
njq '$.store.book[*].author' store.json
njq -s '$[1]' records.jsonl          # the second line, as jsonlab's $[1]
njq '$.frames[100].meta' run.pmat     # parses only that member
```

In `match()` and `search()` the patterns are I-Regexp (RFC 9485): `match` is anchored
to the whole string, and `^`/`$` are ordinary characters.

`localtime` and `strflocaltime` use the zone `TZ` names (a zoneinfo name, a file, or a
POSIX rule), else `/etc/localtime`; njq reads the zone files itself.

Regular expressions run on the Rust `regex` crate; a pattern it does not support
(look-ahead and look-behind, back-references `\1` and `\k<name>`, atomic groups `(?>…)`,
possessive quantifiers) runs on njq's own backtracking engine instead, so Oniguruma's
syntax works as in jq. A backtracking match that runs away stops with an error after
10^8 steps.

Other known differences: recursion that is
not a tail call is limited (about 100,000 levels, then `Maximum recursion depth
exceeded`), and programs nest at most 10,000 levels deep.

All jq options are supported (`-n -r -j -a -c -s -e -S -C -M -R --tab --indent --arg
--argjson --slurpfile --rawfile --args --jsonargs -f -L --seq --stream --raw-output0`),
with jq's exit codes (1/4 with `-e`, 2 usage, 3 compile, 5 runtime).

## Binary JSON options

| option | meaning |
|---|---|
| `-I, --input-format fmt` | `auto` (extension, then content), `json`, `bjd`, `ubj`, `msgpack`, `yaml` |
| `-O, --output-format fmt` | `json` (default), `bjd`, `ubj`, `msgpack`, `yaml` |
| `-o, --output file` | write to a file, format from its extension |
| `-K, --keep-format` | write each result in its input's format |
| `-z, --compress m`, `--level n` | compress arrays on output (zlib, gzip, zstd, lz4, lzma, ...) |
| `--jdata` | write typed arrays as JData annotations in JSON output (lossless) |
| `--raw-jdata` | keep JData annotation objects on input instead of decoding them |
| `--soa` | write arrays of records as structure-of-arrays (BJData) |
| `--force-tty` | allow binary output to a terminal |
| `--in-place` | replace each FILE by the results, in its own format (or `-O`'s) |
| `--no-lazy` | read JSON-Mmap inputs whole, not only the path the filter starts with |

Inputs are read lazily: `first(inputs)` stops reading early, and standard input is
filtered value by value as it arrives (`tail -f log.ndjson | njq -c .msg`).
`--in-place` writes each file's results to a temporary file beside it and renames it over
the original only when the run succeeds; permissions are kept.

JSON-Mmap inputs (`.jmat`, `.pmat`, any JSON or BJData document led by a JSON-Mmap
table): when the filter starts with a plain path (`.a.b[2] | ...`), only that member is
parsed, through the table, and the filter sees it inside an otherwise empty document.

A file of several concatenated BJData/MessagePack documents is a stream of inputs, as a
JSON file of several values is. UBJSON differs from BJData only in byte order, so it needs
`-I ubj` or a `.ubj` extension.

Numbers: a filter sees jq numbers. Whole numbers beyond 2^53 and typed integers stay
exact. On binary output, results of a JSON or YAML input (or `-n`) write whole numbers in
the smallest integer type; results of a binary input keep every type they were read with
(a whole `double` stays a double), and numbers the filter computed are doubles.

## Typed arrays

`.[i]`, `.[a:b]`, `.[]`, `length`, `add`, `min`, `max`, `paths`, assignments and every
other builtin treat an N-D array as nested lists. An assignment whose values still fit the
element type keeps the array typed; otherwise the result is a plain list. `map(f)` keeps
the array typed when the results are numbers (or arrays of one shape): in the same element
type when they fit it, else as doubles. `flatten` reshapes without unpacking, and `add`,
`min` and `max` work on the packed elements. Extra builtins:

| builtin | result |
|---|---|
| `dtype` | element type of an array or a typed number (`"uint8"`, `"single"`, ...) |
| `shape`, `ndim`, `numel` | dimensions, their count, the element count |
| `isnd`, `isext` | whether the value is a typed array / a BJData extension |
| `ndarray`, `ndarray($t)` | pack a rectangular nested list into a typed array |
| `astype($t)` | convert an array or number to another element type |
| `reshape($dims)` | same elements, new dimensions (`-1` infers one) |
| `tolist` | plain nested lists |
| `ext($id; $bytes)`, `exttype`, `extdata` | build and inspect BJData extensions |
| `input_format` | the format of the current input |

## Building

```sh
make release      # target/release/njq
make check        # rustfmt --check, clippy -D warnings, unit + CLI + conformance tests, man page lint
make coverage     # line coverage of all tests (cargo-llvm-cov); fails below 95%
make difftest     # compare with a reference jq (JQ=/path/to/jq-1.7.1)
```

njq needs `../jdai-rs` beside it (path dependency). The manual is `doc/njq.1`
(`man -l doc/njq.1`); install it as `$PREFIX/share/man/man1/njq.1`.
