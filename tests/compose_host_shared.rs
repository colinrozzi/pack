//! A host function imported by both the entry and a non-entry component.
//!
//! A non-entry component's residual host import is bridged through the entry's
//! memory (the host reads the composite's canonical `memory`). When the entry
//! imports the same host function, the bridge used to find that one shared import
//! after the merge and rewire *every* call to it, the entry's included: the
//! entry's own call then went through the bridge, which copied its arguments out
//! of the component's memory, so the host got the component's bytes (or garbage).
//!
//! Here both modules keep a different CGRF string at the same address (1024) in
//! their own memories and pass it to `host.note`. The host records what it reads
//! from the composite's memory. Each call must deliver its caller's own string:
//! the component's through its bridge, the entry's straight to the host.

use packr::compose::{compose, Component, GraphLink};
use std::sync::{Arc, Mutex};
use wasmtime::{Caller, Config, Engine, Linker, Module, Store};

/// A module with the Pack exports compose needs (memory, a bump `__pack_alloc`,
/// a no-op `__pack_free`), `blob` at 1024, and `body` (its own imports and funcs).
fn module_wat(blob: &[u8], body: &str) -> String {
    let data: String = blob.iter().map(|b| format!("\\{b:02x}")).collect();
    format!(
        r#"(module
  (import "host" "note" (func $note (param i32 i32 i32 i32) (result i32)))
  {body}
  (memory (export "memory") 1)
  (global $bump (mut i32) (i32.const 8192))
  (func (export "__pack_alloc") (param $n i32) (result i32) (local $p i32)
    (local.set $p (global.get $bump))
    (global.set $bump (i32.and (i32.add (i32.add (global.get $bump) (local.get $n)) (i32.const 7)) (i32.const -8)))
    (local.get $p))
  (func (export "__pack_free") (param i32 i32))
  (data (i32.const 1024) "{data}"))"#
    )
}

fn compose_both() -> Vec<u8> {
    let entry_blob = packr::encode(&packr::abi::Value::String("from the entry".into())).unwrap();
    let comp_blob = packr::encode(&packr::abi::Value::String("from the component".into())).unwrap();
    let entry = module_wat(
        &entry_blob,
        &format!(
            r#"(import "comp" "poke" (func $poke (param i32 i32 i32 i32) (result i32)))
  (func (export "run-entry") (result i32)
    (call $note (i32.const 1024) (i32.const {n}) (i32.const 2048) (i32.const 2052)))
  (func (export "run-component") (result i32)
    (call $poke (i32.const 0) (i32.const 0) (i32.const 2048) (i32.const 2052)))"#,
            n = entry_blob.len()
        ),
    );
    let component = module_wat(
        &comp_blob,
        &format!(
            r#"(func (export "poke") (param i32 i32 i32 i32) (result i32)
    (drop (call $note (i32.const 1024) (i32.const {n}) (i32.const 2048) (i32.const 2052)))
    (i32.store (local.get 2) (i32.const 0))
    (i32.store (local.get 3) (i32.const 0))
    (i32.const 0))"#,
            n = comp_blob.len()
        ),
    );
    let components = vec![
        Component {
            name: "entry".into(),
            wasm: wat::parse_str(&entry).unwrap(),
            entry: true,
        },
        Component {
            name: "comp".into(),
            wasm: wat::parse_str(&component).unwrap(),
            entry: false,
        },
    ];
    let links = vec![GraphLink {
        consumer: "entry".into(),
        import_module: "comp".into(),
        import_name: "poke".into(),
        provider: "comp".into(),
        export_name: "poke".into(),
    }];
    compose(components, &links).expect("compose")
}

/// Run `func` in the composite with a recording `host.note`; what the host read.
fn notes(composite: &[u8], funcs: &[&str]) -> Vec<String> {
    let engine = Engine::new(Config::new().wasm_multi_memory(true)).unwrap();
    let module = Module::new(&engine, composite).unwrap();
    let seen = Arc::new(Mutex::new(Vec::new()));
    let mut linker = Linker::new(&engine);
    let keep = seen.clone();
    linker
        .func_wrap(
            "host",
            "note",
            move |mut c: Caller<'_, ()>, p: i32, l: i32, out: i32, out_len: i32| -> i32 {
                let memory = c.get_export("memory").unwrap().into_memory().unwrap();
                let mut bytes = vec![0; l as usize];
                memory.read(&c, p as usize, &mut bytes).unwrap();
                keep.lock().unwrap().push(match packr::decode(&bytes) {
                    Ok(packr::abi::Value::String(s)) => s,
                    other => format!("not a string: {other:?}"),
                });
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
    for f in funcs {
        instance
            .get_typed_func::<(), i32>(&mut store, f)
            .unwrap()
            .call(&mut store, ())
            .unwrap();
    }
    let out = seen.lock().unwrap().clone();
    out
}

/// Both calls to the shared host function work: each delivers its caller's bytes.
#[test]
fn a_host_function_imported_by_the_entry_and_a_component_serves_both() {
    let composite = compose_both();
    assert_eq!(
        notes(&composite, &["run-component", "run-entry"]),
        ["from the component", "from the entry"]
    );
}

/// tova: the entry's own call never goes through a component's bridge (it reads
/// the entry's memory, not the component's), whichever runs first.
#[test]
fn the_entrys_own_host_call_never_goes_through_a_components_bridge() {
    let composite = compose_both();
    assert_eq!(notes(&composite, &["run-entry"]), ["from the entry"]);
    // the composite keeps exactly one `host.note` import: the bridge calls the
    // entry's, and the component's renamed one is gone
    let module = walrus::Module::from_buffer(&composite).unwrap();
    let imports: Vec<String> = module
        .imports
        .iter()
        .map(|i| format!("{}.{}", i.module, i.name))
        .collect();
    assert_eq!(imports, ["host.note"], "{imports:?}");
}
