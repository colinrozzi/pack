//! Regression test for the `#[import_from]` `Result`/`Option` decode fix.
//!
//! `comp-result-app` declares `#[import_from("mathr")] fn checked(n: i64) ->
//! Result<i64, String>` — a `Result`-returning PACK import. Under the old
//! macro (which decoded the import result via `result.try_into()` /
//! `TryFrom<Value>`) that fixture would not even COMPILE, because the composite
//! ABI implements `FromValue` for `Result`/`Option` but not `TryFrom<Value>`;
//! every such consumer needed a hand-written newtype shim (mesh-client hit this).
//! With the macro decoding via `FromValue` (like `#[import]`/`#[export]`), it
//! compiles and round-trips.
//!
//! So building `comp-result-app` at all exercises the fix; composing + running it
//! against `math-result` proves the `Result` actually decodes end-to-end.

use packr::abi::Value;
use packr::compose::{compose, Component, GraphLink};
use packr::runtime::AsyncRuntime;

mod common;
use common::build_pack;

#[tokio::test]
async fn import_from_decodes_a_result_return_without_a_shim() {
    // `comp-result-app` only compiles if `#[import_from]` decodes a `Result`
    // return through `FromValue`, not `TryFrom<Value>`.
    let prov = build_pack("math-result");
    let app = build_pack("comp-result-app");

    let components = vec![
        Component {
            name: "app".to_string(),
            wasm: app,
            entry: true,
        },
        Component {
            name: "mathr".to_string(),
            wasm: prov,
            entry: false,
        },
    ];
    let links = vec![GraphLink {
        consumer: "app".to_string(),
        import_module: "mathr".to_string(),
        import_name: "checked".to_string(),
        provider: "mathr".to_string(),
        export_name: "checked".to_string(),
    }];

    let composite = compose(components, &links).expect("compose");

    let runtime = AsyncRuntime::new();
    let module = runtime.load_module(&composite).expect("load composite");
    let mut instance = module
        .instantiate_async()
        .await
        .expect("instantiate composite");

    // run(21) -> checked(21) -> Ok(42): the Result decoded across the import.
    let ok = instance
        .call_with_value_async("run", &Value::S64(21))
        .await
        .expect("call run(21)");
    match ok {
        Value::Result { value: Ok(v), .. } => assert_eq!(*v, Value::S64(42)),
        other => panic!("run(21) must be Ok(42), got {other:?}"),
    }

    // run(-1) -> checked(-1) -> Err("negative"): the Err arm decodes too.
    let err = instance
        .call_with_value_async("run", &Value::S64(-1))
        .await
        .expect("call run(-1)");
    match err {
        Value::Result { value: Err(e), .. } => {
            assert_eq!(*e, Value::String("negative".to_string()))
        }
        other => panic!("run(-1) must be Err, got {other:?}"),
    }
}
