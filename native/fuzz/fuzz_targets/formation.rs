//! Any text through the formation translator: the JS parser, the WGSL generator and the
//! work estimate. Formations are shared code, so a panic or a stack overflow here is a
//! daemon that crashes at start; a WGSL that naga refuses is fine (it's reported).
#![no_main]
#![allow(dead_code, unused_imports)]

#[path = "../../src/js.rs"]
mod js;
#[path = "../../src/wgsl.rs"]
mod wgsl;

use libfuzzer_sys::fuzz_target;
use std::collections::HashMap;

fuzz_target!(|data: &[u8]| {
    let Ok(src) = std::str::from_utf8(data) else { return };
    let Ok(stmts) = js::parse(src) else { return };
    let _ = wgsl::work::cost(&stmts);
    let params = HashMap::from([("radius".to_string(), 20.0)]);
    let consts = HashMap::from([("COUNT".to_string(), 1000.0)]);
    for compat in [false, true] {
        let _ = wgsl::compile(&stmts, &params, &consts, compat);
    }
});
