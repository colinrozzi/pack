//! A bridged host call the host refuses must leave the composite usable (0339).
//!
//! A non-entry component's residual host import goes through a bridge that
//! copies its arguments into the entry's memory, calls the host, and copies the
//! result back. The host refuses a call (status -1) without writing the result
//! slots (`src/runtime/host.rs`: a decode or type error returns -1 before
//! anything is written). The bridge used to read those slots anyway: they hold
//! whatever the entry's allocator left there, which for a free-list allocator
//! (dlmalloc, Granite's) is its own bookkeeping, a pointer. The bridge took that
//! as a length, allocated it in the component and copied it across, so the
//! refused call trapped or clobbered the component's memory, and its next valid
//! call failed too.
//!
//! Here the entry's allocator reuses freed blocks and leaves its free-list words
//! in them, the way dlmalloc does. One valid call, one the host refuses, then
//! another valid one, all in the same instance: the refusal reaches the
//! component as -1 and the next call works.

use packr::compose::{compose, Component, GraphLink};
use std::sync::{Arc, Mutex};
use wasmtime::{Caller, Config, Engine, Linker, Module, Store};

/// The entry: an allocator of 256-byte blocks (its heap high in memory) whose
/// freed blocks keep a free-list link and a back pointer in their first 8 bytes,
/// as dlmalloc's keep `fd`/`bk`; a reused block still has them. `call(i)` asks
/// the component to send its blob `i` (as the input length: the link copies that
/// many bytes, and `send` reads only the length), then frees the result it owns,
/// as `__import_impl` does.
fn entry_wat() -> String {
    r#"(module
  (import "comp" "send" (func $send (param i32 i32 i32 i32) (result i32)))
  (memory (export "memory") 1)
  (global $bump (mut i32) (i32.const 60000))
  (global $head (mut i32) (i32.const 0))
  (func (export "__pack_alloc") (param $n i32) (result i32) (local $p i32)
    (if (i32.ne (global.get $head) (i32.const 0))
      (then
        (local.set $p (global.get $head))
        (global.set $head (i32.load (local.get $p)))
        (return (local.get $p))))
    (local.set $p (global.get $bump))
    (global.set $bump (i32.add (global.get $bump) (i32.const 256)))
    (local.get $p))
  (func $free (export "__pack_free") (param $p i32) (param i32)
    (if (i32.eqz (local.get $p)) (then (return)))
    (i32.store (local.get $p) (global.get $head))
    (i32.store offset=4 (local.get $p) (local.get $p))
    (global.set $head (local.get $p)))
  (func (export "call") (param $i i32) (result i32) (local $s i32)
    (local.set $s (call $send (i32.const 0) (local.get $i) (i32.const 2048) (i32.const 2052)))
    (if (i32.eq (local.get $s) (i32.const 1))
      (then (call $free (i32.load (i32.const 2048)) (i32.load (i32.const 2052)))))
    (local.get $s)))"#
        .to_string()
}

/// The component: blob 0 (a string) at 1024, blob 1 (not a string) at 1536; a
/// bump allocator; `send(i)` passes blob `i` to `host.note` and returns its status.
fn component_wat(good: &[u8], bad: &[u8]) -> String {
    let hex = |b: &[u8]| -> String { b.iter().map(|b| format!("\\{b:02x}")).collect() };
    format!(
        r#"(module
  (import "host" "note" (func $note (param i32 i32 i32 i32) (result i32)))
  (memory (export "memory") 1)
  (global $bump (mut i32) (i32.const 8192))
  (func (export "__pack_alloc") (param $n i32) (result i32) (local $p i32)
    (local.set $p (global.get $bump))
    (global.set $bump (i32.and (i32.add (i32.add (global.get $bump) (local.get $n)) (i32.const 7)) (i32.const -8)))
    (local.get $p))
  (func (export "__pack_free") (param i32 i32))
  (func (export "send") (param i32) (param $i i32) (param i32 i32) (result i32) (local $s i32)
    (local.set $s
      (if (result i32) (i32.eqz (local.get $i))
        (then (call $note (i32.const 1024) (i32.const {good_len}) (i32.const 2048) (i32.const 2052)))
        (else (call $note (i32.const 1536) (i32.const {bad_len}) (i32.const 2048) (i32.const 2052)))))
    (i32.store (local.get 2) (i32.const 0))
    (i32.store (local.get 3) (i32.const 0))
    (local.get $s))
  (data (i32.const 1024) "{good}")
  (data (i32.const 1536) "{bad}"))"#,
        good_len = good.len(),
        bad_len = bad.len(),
        good = hex(good),
        bad = hex(bad),
    )
}

fn composite() -> Vec<u8> {
    let good = packr::encode(&packr::abi::Value::String("from the component".into())).unwrap();
    let bad = packr::encode(&packr::abi::Value::S64(7)).unwrap();
    let components = vec![
        Component {
            name: "entry".into(),
            wasm: wat::parse_str(entry_wat()).unwrap(),
            entry: true,
        },
        Component {
            name: "comp".into(),
            wasm: wat::parse_str(component_wat(&good, &bad)).unwrap(),
            entry: false,
        },
    ];
    let links = vec![GraphLink {
        consumer: "entry".into(),
        import_module: "comp".into(),
        import_name: "send".into(),
        provider: "comp".into(),
        export_name: "send".into(),
    }];
    compose(components, &links).expect("compose")
}

/// `host.note` takes a string: it records it and answers with an empty result
/// (host-owned, status 0). Anything else it refuses with -1, writing nothing.
#[test]
fn a_valid_bridged_call_after_a_refused_one_still_works() {
    let engine = Engine::new(Config::new().wasm_multi_memory(true)).unwrap();
    let module = Module::new(&engine, composite()).unwrap();
    let seen = Arc::new(Mutex::new(Vec::new()));
    let keep = seen.clone();
    let mut linker = Linker::new(&engine);
    linker
        .func_wrap(
            "host",
            "note",
            move |mut c: Caller<'_, ()>, p: i32, l: i32, out: i32, out_len: i32| -> i32 {
                let memory = c.get_export("memory").unwrap().into_memory().unwrap();
                let mut bytes = vec![0; l as usize];
                memory.read(&c, p as usize, &mut bytes).unwrap();
                let Ok(packr::abi::Value::String(s)) = packr::decode(&bytes) else {
                    return -1;
                };
                keep.lock().unwrap().push(s);
                memory
                    .write(&mut c, out as usize, &0i32.to_le_bytes())
                    .unwrap();
                memory
                    .write(&mut c, out_len as usize, &0i32.to_le_bytes())
                    .unwrap();
                0
            },
        )
        .unwrap();
    let mut store = Store::new(&engine, ());
    let instance = linker.instantiate(&mut store, &module).unwrap();
    let call = instance
        .get_typed_func::<i32, i32>(&mut store, "call")
        .unwrap();

    // the entry's `send` result is the bridge's: 1 (the bridge's buffer) or -1
    assert_eq!(call.call(&mut store, 0).unwrap(), 1, "first valid call");
    assert_eq!(call.call(&mut store, 1).unwrap(), -1, "the refused call");
    assert_eq!(
        call.call(&mut store, 0).unwrap(),
        1,
        "valid call after the refusal"
    );
    assert_eq!(
        call.call(&mut store, 0).unwrap(),
        1,
        "and the one after that"
    );
    assert_eq!(
        *seen.lock().unwrap(),
        [
            "from the component",
            "from the component",
            "from the component"
        ]
    );
}
