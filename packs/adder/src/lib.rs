//! A pack that processes numbers by doubling then adding one.
//!
//! Demonstrates importing from another pack using #[import_from].

#![no_std]

extern crate alloc;

use packr_guest::{export, import_from, Value};

// Set up allocator and panic handler
packr_guest::setup_guest!();

packr_guest::pack_types! {
    imports {
        math {
            double: func(n: s64) -> s64,
        }
    }
    exports {
        process: func(input: value) -> value,
    }
}

/// Import the double function from the "math" module.
/// `packr compose` links it to the pack that exports `math.double`; otherwise it stays
/// an import, for the host to provide.
#[import_from("math")]
fn double(n: i64) -> i64;

/// Process: double the input, then add 1.
/// Result for input 5 should be: (5 * 2) + 1 = 11
#[export]
fn process(input: Value) -> Value {
    match input {
        Value::S64(n) => {
            let doubled = double(n);
            Value::S64(doubled + 1)
        }
        other => other, // Pass through non-i64 values unchanged
    }
}
