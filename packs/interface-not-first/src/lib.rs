//! `math-wrong` with a constant that the linker puts before the interface, for
//! `tests/find_interface.rs`.
//!
//! Where an interface ends up otherwise depends on symbol names that have the
//! checkout's path hashed into them, so it differs from machine to machine.

#![no_std]

extern crate alloc;

use packr_guest::{export, Value};

packr_guest::setup_guest!();

/// Constants are laid out by symbol name. Unmangled, this one's sorts before the
/// interface's, which is mangled (`_ZN...`), whatever the path.
#[used]
#[no_mangle]
static BEFORE_THE_INTERFACE: [u8; 16] = *b"before interface";

packr_guest::pack_types! {
    exports {
        math {
            double: func(n: s32) -> s32,
        }
    }
}

#[export]
fn double(input: Value) -> Value {
    match input {
        Value::S32(n) => Value::S32(n.wrapping_mul(2)),
        other => other,
    }
}
