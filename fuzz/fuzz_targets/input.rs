// Copyright (c) 2026 Qianqian Fang. All rights reserved.
// Dual-licensed under BSD-3-Clause or GPL-3.0-or-later; see LICENSE_BSD.txt and LICENSE_GPLv3.txt.

//! Any bytes as an input (format detected as njq does) run through filters
//! that walk the whole value: they must return results or errors, never panic.

#![no_main]

use jdai::api::{load_bytes, LoadOptions};
use libfuzzer_sys::fuzz_target;

const FILTERS: &[&str] = &[
    ".",
    "tojson",
    "[paths] | length",
    "[.. | numbers] | add",
    "tostream",
    "keys? // length",
];

thread_local! {
    // compiled once (a Program is not Sync, so one per thread)
    static PROGRAMS: Vec<njq_core::Program> = FILTERS
        .iter()
        .map(|f| njq_core::Program::new(f, &[]).expect("compiles"))
        .collect();
}

fuzz_target!(|data: &[u8]| {
    if let Ok(v) = load_bytes(data, &LoadOptions::default()) {
        PROGRAMS.with(|ps| {
            for p in ps {
                for r in p.run(v.clone()).take(256) {
                    let _ = r;
                }
            }
        });
    }
});
