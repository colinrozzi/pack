//! Milestone 1 acceptance test for component composition.
//!
//! Composes `comp-app` (imports `math.double`, exports `run`) against
//! `math-real` (exports `math.double`) into one multi-memory binary, loads it in
//! the packr runtime, calls `run(21)`, and asserts:
//!   - the result is `42` (the call crossed the memory gap and doubled), and
//!   - the composite has exactly TWO memories (the components stayed isolated).

use packr::abi::Value;
use packr::compose::{compose_pair, Link};
use packr::runtime::AsyncRuntime;

mod common;
use common::build_pack;

/// Count the memories in a wasm module via walrus (a dependency already present).
fn memory_count(wasm: &[u8]) -> usize {
    let module = walrus::Module::from_buffer(wasm).expect("composite parses");
    module.memories.iter().count()
}

#[tokio::test]
async fn compose_pair_double_across_two_memories() {
    let consumer = build_pack("comp-app");
    let provider = build_pack("math-real");

    // `math-real` exports `double` under the bare name `double`.
    let link = Link {
        import_module: "math".to_string(),
        import_name: "double".to_string(),
        export_name: "double".to_string(),
    };

    let composite = compose_pair(&consumer, &provider, &link).expect("compose");

    // Isolation proof: the composite has exactly two memories.
    assert_eq!(
        memory_count(&composite),
        2,
        "composite must keep the two components in separate memories"
    );

    // Correctness proof: load, instantiate, call run(21) -> 42.
    let runtime = AsyncRuntime::new();
    let module = runtime
        .load_module(&composite)
        .expect("load composite module");
    let mut instance = module
        .instantiate_async()
        .await
        .expect("instantiate composite");

    let result = instance
        .call_with_value_async("run", &Value::S64(21))
        .await
        .expect("call run on composite");

    assert_eq!(
        result,
        Value::S64(42),
        "run(21) must return 42 (double, marshalled across the memory gap)"
    );
}
