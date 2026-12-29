//! The host can read an instance's globals on the browser backend, run in Node.

#![cfg(target_arch = "wasm32")]

use packr_core::{Global, GlobalValue, HostImports, Val, WasmEngine, WasmInstance};
use packr_web::WebEngine;
use wasm_bindgen_test::wasm_bindgen_test;

#[wasm_bindgen_test]
async fn a_dead_instances_globals() {
    let wasm = wat::parse_str(
        r#"(module
            (memory (export "memory") 1)
            (global $a (mut i32) (i32.const 0))
            (global $b (mut i64) (i64.const -9007199254740993))
            (global $c f32 (f32.const 1.5))
            (global (export "d") (mut f64) (f64.const -2.25))
            (global $e (mut funcref) (ref.null func))
            (func (export "die") (param i32) (global.set $a (local.get 0)) unreachable))"#,
    )
    .unwrap();
    let engine = WebEngine::new();
    let module = engine.compile(&wasm).await.expect("compile");
    let mut instance = engine
        .instantiate(&module, HostImports::new())
        .await
        .expect("instantiate");
    instance
        .call("die", &[Val::I32(-7)])
        .await
        .expect_err("die traps");

    let global = |index, name: &str, mutable, value| Global {
        index,
        name: Some(name.into()),
        mutable,
        value,
    };
    assert_eq!(
        instance.globals().unwrap(),
        [
            global(0, "a", true, GlobalValue::I32(-7)),
            global(1, "b", true, GlobalValue::I64(-9_007_199_254_740_993)),
            global(2, "c", false, GlobalValue::F32(1.5)),
            global(3, "d", true, GlobalValue::F64(-2.25)),
            global(4, "e", true, GlobalValue::Other("funcref".into())),
        ]
    );

    let mut names = instance.export_names();
    names.sort();
    assert_eq!(names, ["d", "die", "memory"]);
}
