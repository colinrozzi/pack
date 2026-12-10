//! A linked call the provider refuses without writing its result slots must
//! leave the composite usable (0339, lux's follow-up to #142).
//!
//! A link's shim gives the provider's export a pair of result slots in the
//! provider's memory, then reads them back. A pack-guest export writes an error
//! message there when it answers -1, but nothing in the ABI makes every provider
//! do that. One that doesn't left the slots holding whatever its allocator had
//! put in the block (a free-list allocator's own pointers), and the shim copied
//! and freed that as if it were the result. The shim now zeroes the slots before
//! the call, and a refusal with empty slots gives the consumer empty slots.
//!
//! The provider's allocator reuses freed blocks and leaves a link and a back
//! pointer in them, as dlmalloc does. One valid call, one the provider refuses,
//! then two valid ones, all in the same instance.

use packr::compose::{compose, Component, GraphLink};
use wasmtime::{Config, Engine, Linker, Module, Store};

/// The entry: a bump allocator; `call(i)` calls the provider's `answer` with
/// input length `i` (`answer` reads only the length) and frees a result it owns,
/// as `__import_impl` does. It returns the status, or 100 + the result's first
/// byte on success, so the test sees the result arrived.
const ENTRY: &str = r#"(module
  (import "prov" "answer" (func $answer (param i32 i32 i32 i32) (result i32)))
  (memory (export "memory") 1)
  (global $bump (mut i32) (i32.const 8192))
  (func (export "__pack_alloc") (param $n i32) (result i32) (local $p i32)
    (local.set $p (global.get $bump))
    (global.set $bump (i32.and (i32.add (i32.add (global.get $bump) (local.get $n)) (i32.const 7)) (i32.const -8)))
    (local.get $p))
  (func (export "__pack_free") (param i32 i32))
  (func (export "call") (param $i i32) (result i32) (local $s i32)
    (local.set $s (call $answer (i32.const 0) (local.get $i) (i32.const 2048) (i32.const 2052)))
    (if (result i32) (i32.eq (local.get $s) (i32.const 1))
      (then (i32.add (i32.const 100) (i32.load8_u (i32.load (i32.const 2048)))))
      (else (local.get $s)))))"#;

/// The provider: 256-byte blocks high in memory, freed blocks keeping a
/// free-list link and a back pointer (stale once reused). `answer` refuses an
/// input of length 1 with -1, writing nothing; otherwise it answers one byte, 7,
/// in a block of its own.
const PROVIDER: &str = r#"(module
  (memory (export "memory") 1)
  (global $bump (mut i32) (i32.const 60000))
  (global $head (mut i32) (i32.const 0))
  (func $alloc (export "__pack_alloc") (param $n i32) (result i32) (local $p i32)
    (if (i32.ne (global.get $head) (i32.const 0))
      (then
        (local.set $p (global.get $head))
        (global.set $head (i32.load (local.get $p)))
        (return (local.get $p))))
    (local.set $p (global.get $bump))
    (global.set $bump (i32.add (global.get $bump) (i32.const 256)))
    (local.get $p))
  (func (export "__pack_free") (param $p i32) (param i32)
    (if (i32.eqz (local.get $p)) (then (return)))
    (i32.store (local.get $p) (global.get $head))
    (i32.store offset=4 (local.get $p) (local.get $p))
    (global.set $head (local.get $p)))
  (func (export "answer") (param i32) (param $len i32) (param $out i32) (param $out_len i32) (result i32) (local $r i32)
    (if (i32.eq (local.get $len) (i32.const 1)) (then (return (i32.const -1))))
    (local.set $r (call $alloc (i32.const 1)))
    (i32.store8 (local.get $r) (i32.const 7))
    (i32.store (local.get $out) (local.get $r))
    (i32.store (local.get $out_len) (i32.const 1))
    (i32.const 0)))"#;

#[test]
fn a_valid_linked_call_after_a_refused_one_still_works() {
    let components = vec![
        Component {
            name: "entry".into(),
            wasm: wat::parse_str(ENTRY).unwrap(),
            entry: true,
        },
        Component {
            name: "prov".into(),
            wasm: wat::parse_str(PROVIDER).unwrap(),
            entry: false,
        },
    ];
    let links = vec![GraphLink {
        consumer: "entry".into(),
        import_module: "prov".into(),
        import_name: "answer".into(),
        provider: "prov".into(),
        export_name: "answer".into(),
    }];
    let composite = compose(components, &links).expect("compose");

    let engine = Engine::new(Config::new().wasm_multi_memory(true)).unwrap();
    let module = Module::new(&engine, composite).unwrap();
    let mut store = Store::new(&engine, ());
    let instance = Linker::new(&engine)
        .instantiate(&mut store, &module)
        .unwrap();
    let call = instance
        .get_typed_func::<i32, i32>(&mut store, "call")
        .unwrap();

    assert_eq!(call.call(&mut store, 0).unwrap(), 107, "first valid call");
    assert_eq!(call.call(&mut store, 1).unwrap(), -1, "the refused call");
    assert_eq!(
        call.call(&mut store, 0).unwrap(),
        107,
        "valid call after the refusal"
    );
    assert_eq!(
        call.call(&mut store, 0).unwrap(),
        107,
        "and the one after that"
    );
}
