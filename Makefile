# njq quality gates
#   make pretty    cargo fmt --all (run before every commit)
#   make check     fmt --check, clippy -D warnings, tests
#   make conform   run the jq conformance suite (tests/jq.test)
#   make coverage  line coverage of the whole test suite; fails below 95%
#   make fuzz      cargo fuzz (nightly) on each target of fuzz/ for FUZZ_TIME seconds
#   make bench     time njq against a reference jq (JQ=..., RUNS=5, SCALE=1)
#   make package   Linux packages (.tar.gz, .deb, .rpm where the tools are) in dist/
#                  (needs cargo-llvm-cov and the llvm-tools component)
#
# When the system cargo has no fmt/clippy, set TOOLCHAIN_HOME (a directory with
# rustup/ and cargo-home/) in local.mk, which git ignores.

SYSTEM_HAS_FMT := $(shell cargo fmt --version >/dev/null 2>&1 && echo yes)
-include local.mk
TOOLCHAIN_HOME ?=
ifneq ($(SYSTEM_HAS_FMT),yes)
  ifneq ($(and $(TOOLCHAIN_HOME),$(wildcard $(TOOLCHAIN_HOME)/cargo-home/bin/cargo)),)
    export RUSTUP_HOME := $(TOOLCHAIN_HOME)/rustup
    export CARGO_HOME := $(TOOLCHAIN_HOME)/cargo-home
    export PATH := $(TOOLCHAIN_HOME)/cargo-home/bin:$(PATH)
  endif
endif

.PHONY: fuzz difftest man pretty check fmt clippy test conform release coverage bench package

pretty:
	cargo fmt --all

fmt:
	cargo fmt --all -- --check

clippy:
	cargo clippy --all-targets -- -D warnings

test:
	cargo test --workspace

check: fmt clippy test man

# njq against a reference jq (JQ=/path/to/jq) on programs in tests/diff
difftest: release
	sh tests/diff/difftest.sh $(or $(JQ),jq)

# the man page renders without groff warnings (skipped when groff is absent)
man:
	@if command -v groff >/dev/null; then groff -man -ww -z doc/njq.1; fi

conform:
	cargo test -p njq --test conformance -- --nocapture

release:
	cargo build --release

coverage:
	cargo llvm-cov --workspace --ignore-filename-regex 'jdai-rs' --summary-only --fail-under-lines 95

bench: release
	python3 bench/bench.py --jq $(or $(JQ),jq) --runs $(or $(RUNS),5) --scale $(or $(SCALE),1)

package: release
	packaging/linux/build.sh target/release/njq dist

# cargo fuzz (nightly and cargo-fuzz): each target for FUZZ_TIME seconds; a
# crash, a leak or a hang is written to fuzz/artifacts/<target>/ and fails
FUZZ_TIME ?= 60
fuzz:
	cd fuzz && for t in $$(cargo +nightly fuzz list); do \
		cargo +nightly fuzz run --target $$(rustc +nightly -vV | sed -n "s/^host: //p") $$t -- -max_total_time=$(FUZZ_TIME) -rss_limit_mb=2048 -timeout=10 || exit 1; \
	done
