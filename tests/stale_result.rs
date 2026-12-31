//! A guest that fails without writing its result slots: the host must not take
//! what an earlier call left in them for this call's error text, nor free it
//! again. `packr_core::call_with_value` has the same test, in
//! `crates/pack-wasmtime/tests/stale_result.rs`.

use packr::abi::Value;
use packr::runtime::{AsyncRuntime, RuntimeError};

#[path = "common/silent_guest.rs"]
mod silent_guest;
use silent_guest::{guest, FREES};

fn check(first: Result<Value, RuntimeError>, second: Result<Value, RuntimeError>, frees: Vec<u8>) {
    assert_eq!(first.unwrap(), Value::String("a secret".into()));
    match second {
        Err(RuntimeError::WasmError(message)) => {
            assert_eq!(message, "function 'fail' returned error: ")
        }
        other => panic!("{other:?}"),
    }
    assert_eq!(frees, [1], "times the first call's result was freed");
}

#[tokio::test]
async fn async_instance() {
    let runtime = AsyncRuntime::new();
    let module = runtime.load_module(&guest()).unwrap();
    let mut instance = module.instantiate_async().await.unwrap();
    let input = Value::String("a secret".into());
    let first = instance.call_with_value_async("echo", &input).await;
    let second = instance.call_with_value_async("fail", &input).await;
    check(first, second, instance.read_memory(FREES, 1).unwrap());
}
