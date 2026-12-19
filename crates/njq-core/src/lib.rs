// Copyright (c) 2026 Qianqian Fang. All rights reserved.
// Dual-licensed under BSD-3-Clause or GPL-3.0-or-later; see LICENSE_BSD.txt and LICENSE_GPLv3.txt.

//! # njq-core
//!
//! The language of njq (neojq): a jq-compatible lexer, parser, compiler and
//! lazy evaluator working directly on [`jdai::Value`], so JSON and binary JSON
//! (BJData, UBJSON, MessagePack) are queried alike and typed N-D arrays stay
//! typed.

#![forbid(unsafe_code)]

pub mod ast;
pub mod bt;
pub mod builtins;
pub mod date;
pub mod eval;
pub mod fmt;
pub mod jsonpath;
pub mod lex;
pub mod nd;
pub mod parse;
pub mod plan;
pub mod re;
pub mod special;
pub mod tz;
pub mod val;

pub use eval::{Compiler, Program};
pub use val::Exn;

/// Runs `f`, on a new stack segment when the current one is nearly used up:
/// for the recursions whose depth the input sets (a value nested a million
/// deep, a long path), so they cannot overflow the stack.
#[inline]
pub(crate) fn deep<R>(f: impl FnOnce() -> R) -> R {
    stacker::maybe_grow(128 * 1024, 4 * 1024 * 1024, f)
}
