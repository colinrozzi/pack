//! A trap in the guest's allocator, while the host allocates a call's input,
//! ends the call: the function must not run in the trapped instance.

use packr::abi::Value;
use packr::runtime::{AsyncRuntime, RuntimeError};

/// Where the guest's `echo` notes that it ran.
const RAN: usize = 32 * 1024;

fn guest() -> Vec<u8> {
    wat::parse_str(format!(
        r#"(module
            (memory (export "memory") 1)
            (func (export "__pack_alloc") (param i32) (result i32) (unreachable))
            (func (export "echo") (param $in i32) (param $len i32) (param $out i32) (param $out_len i32) (result i32)
                (i32.store8 (i32.const {RAN}) (i32.const 1))
                (i32.store (local.get $out) (local.get $in))
                (i32.store (local.get $out_len) (local.get $len))
                (i32.const 0)))"#
    ))
    .expect("wat")
}

fn check(result: Result<Value, RuntimeError>, ran: Vec<u8>) {
    assert_eq!(ran, [0], "echo ran in a trapped instance: {result:?}");
    assert!(
        matches!(result, Err(RuntimeError::WasmError(_))),
        "{result:?}"
    );
}

#[tokio::test]
async fn async_instance() {
    let runtime = AsyncRuntime::new();
    let module = runtime.load_module(&guest()).unwrap();
    let mut instance = module.instantiate_async().await.unwrap();
    let result = instance.call_with_value_async("echo", &Value::S64(5)).await;
    check(result, instance.read_memory(RAN, 1).unwrap());
}
