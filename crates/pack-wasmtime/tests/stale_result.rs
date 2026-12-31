//! A guest that fails without writing its result slots: `call_with_value` must not
//! take what an earlier call left in them for this call's error text, nor free it
//! again. `packr`'s own instances have the same test, in `tests/stale_result.rs`.

use packr_core::{call_with_value, HostImports, Value, WasmEngine, WasmInstance};
use packr_wasmtime::WasmtimeEngine;

#[path = "../../../tests/common/silent_guest.rs"]
mod silent_guest;
use silent_guest::{guest, FREES};

#[tokio::test]
async fn a_silent_failure_does_not_show_the_last_result() {
    let engine = WasmtimeEngine::new();
    let module = engine.compile(&guest()).await.unwrap();
    let mut instance = engine
        .instantiate(&module, HostImports::new())
        .await
        .unwrap();
    let input = Value::String("a secret".into());

    let first = call_with_value(&mut instance, "echo", &input).await;
    assert_eq!(first.unwrap(), input);

    let error = call_with_value(&mut instance, "fail", &input)
        .await
        .unwrap_err();
    assert_eq!(
        error.to_string(),
        "guest function 'fail' returned an error: "
    );
    let mut frees = [0];
    instance.read_memory(FREES, &mut frees).unwrap();
    assert_eq!(frees, [1], "times the first call's result was freed");
}
