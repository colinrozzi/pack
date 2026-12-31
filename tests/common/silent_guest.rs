//! A guest that can fail without a word.

/// Where `__pack_free` counts the times the block at [`RESULT`] was freed.
pub const FREES: usize = 32 * 1024;

/// Where `echo` puts its result.
const RESULT: usize = 40 * 1024;

/// `echo` answers with its input, in a block at `RESULT`. `fail` returns -1 and
/// writes no result slots, as compiled Granite's exports did.
pub fn guest() -> Vec<u8> {
    wat::parse_str(format!(
        r#"(module
            (memory (export "memory") 1)
            (func (export "__pack_alloc") (param i32) (result i32) (i32.const 1024))
            (func (export "__pack_free") (param $ptr i32) (param i32)
                (if (i32.eq (local.get $ptr) (i32.const {RESULT}))
                    (then (i32.store8 (i32.const {FREES})
                        (i32.add (i32.load8_u (i32.const {FREES})) (i32.const 1))))))
            (func (export "echo") (param $in i32) (param $len i32) (param $out i32) (param $out_len i32) (result i32)
                (memory.copy (i32.const {RESULT}) (local.get $in) (local.get $len))
                (i32.store (local.get $out) (i32.const {RESULT}))
                (i32.store (local.get $out_len) (local.get $len))
                (i32.const 0))
            (func (export "fail") (param i32 i32 i32 i32) (result i32) (i32.const -1)))"#
    ))
    .expect("wat")
}
