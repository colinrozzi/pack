//! Doubles then adds one, importing `math.double` and `math.big`.
//!
//! `crates/pack-wasmtime/tests/end_to_end.rs` builds it as an ordinary module and
//! provides both imports from the host. A `cargo build` in this directory makes a
//! position-independent side module instead (see `.cargo/config.toml` + the `pic`
//! feature), for the shared-memory composition that `packr compose` replaced.

#![no_std]

extern crate alloc;

use packr_guest::{export, import_from, Value};

packr_guest::setup_guest!();

packr_guest::pack_types! {
    imports {
        math {
            double: func(n: s64) -> s64,
            big: func(n: s64) -> value,
        }
    }
    exports {
        process: func(input: value) -> value,
        relay_big: func(input: value) -> value,
    }
}

/// Imported from the "math" module.
#[import_from("math")]
fn double(n: i64) -> i64;

/// Imported large-return function.
#[import_from("math")]
fn big(n: i64) -> Value;

/// Relay a LARGE cross-pack return: call the provider's `big(n)` and return its
/// (big) result. Exercises freeing the provider's result buffer.
#[export]
fn relay_big(input: Value) -> Value {
    match input {
        Value::S64(n) => big(n),
        other => other,
    }
}

/// Process: double the input (via the imported pack), then add 1.
/// process(5) => (5 * 2) + 1 = 11
#[export]
fn process(input: Value) -> Value {
    match input {
        Value::S64(n) => {
            let doubled = double(n);
            Value::S64(doubled + 1)
        }
        other => other,
    }
}
