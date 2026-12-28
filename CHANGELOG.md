# Changes in njq

The newest release comes first; the [README](README.md) introduces njq.

## Next release (not yet released)

njq now follows **jq 1.8.2** (it followed 1.7.1), and passes 861 of the 879 cases of its test files; the
README lists what differs. Scripts written for jq 1.7 may notice the changes marked with a *.

- **New builtins**: `skip(n; f)`, `add(f)`, `trimstr`, `toboolean`, `@urid`; `have_decnum` is `true`.
- **New on the command line**: `--library-path` and `-Ldir`; a filter may begin with a minus sign
  (`njq '-1'`); `--indent -1` is a tab. * `--indent 0` keeps the line breaks (use `-c` for one line).
- * **`as` binds the whole expression** before it: `1 + 2 as $x | $x * 2` is 6, not 5; `reduce` and `foreach` take any
  expression too.
- * **Stricter**: `ltrimstr` and `rtrimstr` of anything but strings, `limit` with a negative count,
  `tonumber` of `" 1"`, and `fromjson` of several values are errors.
- * **Strings**: `indices`, `index` and `rindex` of a string count characters, not bytes.
- **Numbers** keep all their digits through `-`, `abs` and `length`: `-100000000000000000001`.
- **`last(f)`** of no output has none (it gave `null`); `nth(n; f)` reads no further than its item.
- **Dates**: missing fields are filled in, and fields out of range carry over in `mktime`, `todate` and
  `strftime`; * `%Z` of universal time is `GMT`.
- * **Messages** name the key, `Cannot index array with string ("a")`, and cut long values at 29 bytes.
- **Colors**: jq 1.8's defaults, and longer `JQ_COLORS`.
- **JSON text** may nest 10,000 levels deep (about 1,000 before).
- **Fixed**: `del(.[nan])` never ended. 0.2.0 to 0.3.1 have this bug.

## njq 0.3.1 (Douglas Fir)

A bug fix; upgrading is recommended for those who run njq on files they do not trust.

- **Arrays without elements**: a file of a few bytes can declare an array of 1000000000 x 0, in BJData,
  MessagePack or JData, or `reshape` can make one. Printing it, or going through its rows (`.[]`, `keys`,
  `sort`, `..`, `--stream`), took gigabytes of memory and ended in a crash. Above 2^20 empty rows it is
  now the error `Array of dimensions 1000000000x0 has too many empty rows`. Its `length`, `shape`, slices
  and comparisons work, and it is converted to binary formats as before. 0.2.0 and 0.3.0 have this bug.
- `njq-core`: `try_items`, `try_nd_items`, `try_nd_to_list`, `try_dump_into`, `try_dump_compact` and
  `Query::try_select` give this error; `items`, `nd_items` and `nd_to_list` are deprecated.

## njq 0.3.0 (Douglas Fir)

Built with [jdai-rs](https://github.com/NeuroJSON/jdai-rs) 0.3.0, whose version number this release
takes (0.2.0 is the release before it).

- **`--stream` in constant memory**: JSON, BJData, UBJSON, MessagePack and YAML are given as events
  while they are parsed. To find one item of a 181 MB file took 9 GB and 32 s, and takes 5 MB and
  0.4 s. Events before a parse error are given, as jq does; each document of a YAML file is an input
  of its own. A long file of many JSON values is read in pieces too, without `--stream`.
- **`--stream-errors`**: a parse error is given as an event, as in jq.
- **Loops are linear**: `foreach`, `setpath`, `op=`, `|=`, `del`, `until`, slices, `sub`/`gsub`,
  `splits`, `join`, `fromstream`, `from_entries`, and strings, arrays and objects built up in a
  `reduce` change a value in place where 0.2.0 copied it at each step.
- **Tail calls are a loop**: recursion in tail position has no depth limit.
- **Lazy arguments, in jq's order**: arguments, interpolations, object entries, and slice and range
  bounds are evaluated as their outputs are asked for, so that `first({a: repeat(1)})` ends.
- **Duplicate keys**: the last one wins, as in jq; `{"a":1,"a":2} | .a` gave 1.
- **`?` after an index, slice or iteration** covers that step only, as in jq 1.7.1: `.a.b?` hid an error
  of `.a` too. `(.a.b)?` and `.a?.b?` still cover both.
- **Failed writes** end the run with an error. `--in-place` on a full disk replaced a file with a cut
  one, and after `| head -1` njq went on, with a message for each result.
- **A byte order mark** at the start of an input is skipped.
- **Parse errors** far into an input give the right line and position.
- **Faster output of records**: 1.3 to 1.5 times for BJData and MessagePack, compressed or not
  (jdai-rs 0.3.0).
- **Large arrays**: with several input files, the memory of one's arrays is used again for the next.
- **Fixed in jdai-rs 0.3.0**: a volume of mostly constant tiles, saved with lz4 or base64, was refused,
  and one with a tile of NaN or infinities in JSON; a tile of -0.0 lost its sign.
- **Decimal literals** that keep their spelling are read and compared faster.
- **Hostile files**: a few bytes of BJData, UBJSON or YAML can no longer ask for gigabytes of memory,
  and long YAML documents no longer take quadratic time (jdai-rs).

## njq 0.2.0 (White Oak)

The first release.

- **The jq 1.7.1 language**, written from scratch in Rust: every operator, path expression,
  assignment, `reduce`/`foreach`, `label`/`break`, `try`/`catch`, destructuring (including `?//`),
  function definitions with closures, modules (`import`, `include`, `-L`, data modules,
  `modulemeta`) and jq's builtins, with jq's error messages and exit codes. It passes 446 of
  447 cases of jq's own `jq.test`, and all of `man.test`, `onig.test` and `manonig.test`.
- **JSON, BJData, UBJSON, MessagePack and YAML** in and out, through
  [jdai-rs](https://github.com/NeuroJSON/jdai-rs). The format is detected from the file name
  or its content; `-O` or `-o` writes another, so njq is also a converter.
- **Typed N-D arrays stay typed.** A BJData optimized array, or a JData `_ArrayType_` annotation,
  is a nested array to a filter, but is never expanded unless it has to be: `.img[3]`, `map`,
  `flatten` or `reshape` keep its element type, and `dtype`, `shape`, `astype`, `ndarray` and
  `tolist` give control over it.
- **JSONPath (RFC 9535)** as a builtin, `jsonpath("$..price")`, or as the whole filter,
  `njq '$..price'`. All 753 cases of the JSONPath Compliance Test Suite pass, and the selected
  nodes keep their paths, so `jsonpath(...) |= f` updates through a query.
- **Large and live data:** inputs are read as they arrive and only as far as needed;
  `--in-place` edits a file in its own format; JSON-Mmap files (`.jmat`, `.pmat`) are read one
  member at a time.
- **Oniguruma's regex syntax**, look-around and back-references included; **time zones** from
  `TZ` and the system's zone files; decimal literals that keep their spelling (`1.000`), as in
  jq 1.7.1.
