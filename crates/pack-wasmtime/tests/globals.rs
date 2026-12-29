//! The host can read an instance's globals, exported or not, also after a trap.

use packr_core::{EngineError, Global, GlobalValue, HostImports, Val, WasmEngine, WasmInstance};
use packr_wasmtime::{WasmtimeEngine, WasmtimeInstance};

async fn instance_of(wasm: &[u8]) -> WasmtimeInstance {
    let engine = WasmtimeEngine::new();
    let module = engine.compile(wasm).await.expect("compile");
    engine
        .instantiate(&module, HostImports::new())
        .await
        .expect("instantiate")
}

fn value(globals: &[Global], name: &str) -> GlobalValue {
    globals
        .iter()
        .find(|global| global.name.as_deref() == Some(name))
        .unwrap_or_else(|| panic!("no global '{name}' in {globals:?}"))
        .value
        .clone()
}

/// State as Granite keeps it: in globals that aren't exported, here a pointer to the
/// current value, with older values still in the heap.
const ACTOR: &str = r#"(module
    (memory (export "memory") 1)
    (global $__heap_ptr (mut i32) (i32.const 1024))
    (global $state (mut i32) (i32.const 0))
    (func (export "step") (param $v i32)
        (i32.store (global.get $__heap_ptr) (local.get $v))
        (global.set $state (global.get $__heap_ptr))
        (global.set $__heap_ptr (i32.add (global.get $__heap_ptr) (i32.const 4)))
        (if (i32.eq (local.get $v) (i32.const 13)) (then unreachable))))"#;

#[tokio::test]
async fn a_dead_actors_globals_say_which_value_is_current() {
    let mut instance = instance_of(&wat::parse_str(ACTOR).unwrap()).await;
    instance.call("step", &[Val::I32(7)]).await.unwrap();
    instance
        .call("step", &[Val::I32(13)])
        .await
        .expect_err("step(13) traps");

    let globals = instance.globals().unwrap();

    assert_eq!(value(&globals, "__heap_ptr"), GlobalValue::I32(1032));
    let GlobalValue::I32(state) = value(&globals, "state") else {
        panic!("{globals:?}");
    };
    let mut current = [0; 4];
    instance.read_memory(state as usize, &mut current).unwrap();
    assert_eq!(i32::from_le_bytes(current), 13);
}

#[tokio::test]
async fn every_global_is_there_in_order() {
    let wasm = wat::parse_str(
        r#"(module
            (memory (export "memory") 1)
            (global $a (mut i32) (i32.const -1))
            (global $b i64 (i64.const -9000000000))
            (global $c (mut f32) (f32.const 1.5))
            (global (export "d") (mut f64) (f64.const -2.25))
            (global $e (mut funcref) (ref.null func))
            (global (mut i32) (i32.const 5)))"#,
    )
    .unwrap();

    let globals = instance_of(&wasm).await.globals().unwrap();

    let global = |index, name: Option<&str>, mutable, value| Global {
        index,
        name: name.map(String::from),
        mutable,
        value,
    };
    assert_eq!(
        globals,
        [
            global(0, Some("a"), true, GlobalValue::I32(-1)),
            global(1, Some("b"), false, GlobalValue::I64(-9_000_000_000)),
            global(2, Some("c"), true, GlobalValue::F32(1.5)),
            global(3, Some("d"), true, GlobalValue::F64(-2.25)),
            global(4, Some("e"), true, GlobalValue::Other("funcref".into())),
            global(5, None, true, GlobalValue::I32(5)),
        ]
    );
}

#[tokio::test]
async fn a_module_with_no_globals_has_none() {
    let wasm = wat::parse_str(r#"(module (memory (export "memory") 1))"#).unwrap();
    assert_eq!(instance_of(&wasm).await.globals().unwrap(), []);
}

/// With no export section, the exports for the globals need one of their own, in its
/// place among the other sections.
#[tokio::test]
async fn a_module_that_exports_nothing() {
    for rest in [
        "",
        "(func $f) (start $f)",
        "(func)",
        "(table 1 funcref) (func $f) (elem (i32.const 0) $f)",
        r#"(memory 1) (data (i32.const 0) "x")"#,
        r#"(memory 1) (data $d "x") (func (data.drop $d))"#,
    ] {
        let wasm = wat::parse_str(format!("(module (global $g i32 (i32.const 3)) {rest})"));
        let globals = instance_of(&wasm.unwrap()).await.globals().unwrap();
        assert_eq!(value(&globals, "g"), GlobalValue::I32(3), "{rest}");
    }
}

/// `compile` takes the text format too, as wasmtime does.
#[tokio::test]
async fn a_module_given_as_text() {
    let globals = instance_of(ACTOR.as_bytes()).await.globals().unwrap();
    assert_eq!(value(&globals, "state"), GlobalValue::I32(0));
}

#[tokio::test]
async fn the_instance_exports_only_what_the_guest_does() {
    let mut names = instance_of(&wat::parse_str(ACTOR).unwrap())
        .await
        .export_names();
    names.sort();
    assert_eq!(names, ["memory", "step"]);
}

/// The offset in a trap's message is one in the wasm the host was given, so it can
/// be looked up there.
#[tokio::test]
async fn a_trap_is_reported_where_it_is_in_the_guests_wasm() {
    let wasm = wat::parse_str(
        r#"(module
            (memory (export "memory") 1)
            (global $depth (mut i32) (i32.const 3))
            (func $down (export "down")
                (if (i32.eqz (global.get $depth)) (then unreachable))
                (global.set $depth (i32.sub (global.get $depth) (i32.const 1)))
                (call $down)))"#,
    )
    .unwrap();

    // What wasmtime says about the module when packr isn't involved.
    let engine = wasmtime::Engine::default();
    let module = wasmtime::Module::new(&engine, &wasm).unwrap();
    let mut store = wasmtime::Store::new(&engine, ());
    let plain = wasmtime::Instance::new(&mut store, &module, &[]).unwrap();
    let down = plain.get_typed_func::<(), ()>(&mut store, "down").unwrap();
    let expected = down.call(&mut store, ()).unwrap_err().to_string();
    assert_eq!(expected.matches("0x").count(), 4, "{expected}");

    let mut instance = instance_of(&wasm).await;
    match instance.call("down", &[]).await {
        Err(EngineError::Call { reason, .. }) => assert_eq!(reason, expected),
        other => panic!("{other:?}"),
    }
}

/// Its backtrace has hundreds of thousands of frames, each with an offset to put right.
#[tokio::test]
async fn a_stack_overflow_in_a_guest_with_globals() {
    let wasm = wat::parse_str(
        r#"(module
            (memory (export "memory") 1)
            (global $g (mut i32) (i32.const 3))
            (func $f (export "f") (call $f)))"#,
    )
    .unwrap();
    // The function's body is no locals (0), `call 0` (0x10 0) and `end` (0x0b).
    let body = wasm
        .windows(4)
        .position(|bytes| bytes == [0, 0x10, 0, 0x0b])
        .unwrap();
    let call = format!("{:#x} - ", body + 1);

    let mut instance = instance_of(&wasm).await;
    let Err(EngineError::Call { reason, .. }) = instance.call("f", &[]).await else {
        panic!("f overflows the stack");
    };

    let frames = reason.lines().filter(|line| line.contains(" - "));
    let (right, wrong): (Vec<_>, Vec<_>) = frames.partition(|line| line.contains(&call));
    assert!(right.len() > 10_000, "{}", right.len());
    // The innermost frame trapped on entry to the function, not at the call.
    assert!(wrong.len() <= 1, "{:?}", &wrong[..2]);
}
