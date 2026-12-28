# njq (neojq)

A from-scratch Rust reimplementation of jq that queries, transforms and
converts JSON and binary JSON (BJData, UBJSON, MessagePack, YAML). All format
I/O goes through the `jdai` crate of `../jdai-rs` (path dependency).

## Working rules

- Incremental commits: commit each unit of work as soon as it builds and its
  tests pass; never leave the tree dirty. Never `git push` without explicit
  approval for that push.
- Gates before every commit, from the repo root: `cargo fmt --all`,
  `cargo clippy --all-targets -- -D warnings`, `cargo test --workspace`.
- `njq-core` is `#![forbid(unsafe_code)]`.
- jq 1.8.2 is the behavioural reference (tests/jq.test from its source, MIT).
  Do not change semantics to match older versions (the system /usr/bin/jq) where 1.8 differs.
- Missing format features belong in jdai-rs (as commits there), not here.
- Commit style: `[type] <component>: <lowercase description>`, where the type says what kind of change it is: `bug`, `feat`, `perf`, `test`, `doc`, `ci`, `build`, `security`, `clean` (refactor/tidy-up), `bench`; the component is optional (`[bug] mmap: ...`, `[feat] jsonpath builtin`). Not the project name as the tag (user, 2026-12-19).

## Layout

```
crates/njq-core/src/  lex, parse, ast -> eval (compile + lazy evaluator with paths)
                      val (jq semantics on jdai::Value), builtins + std.jq,
                      fmt (jq-style JSON output), nd (typed arrays), re, date
crates/njq/src/       the CLI (jq flags + -I/-O/-o/-K/-z/--jdata/--raw-jdata/--soa)
tests/                conformance runner over jq.test-format files
```

Plan: `~/.claude/plans/jq-is-a-widely-humble-pizza.md`.
