//! End-to-end acceptance test for interface-level generics through composition.
//!
//! Composes TWO components:
//!   - `gen-node` (entry): imports the `sm` interface GENERICALLY, over an
//!     interface-level parameter `s` (`type s`), and exports
//!     `run(n) = sm.apply(n)`.
//!   - `gen-sm`: exports the SAME `sm` interface with `s` pinned to `s64`,
//!     `apply(x) = x + 1`.
//!
//! Because one side is generic (`apply(x: s) -> s`) and the other concrete
//! (`apply(x: s64) -> s64`), their interface hashes DIFFER — so this compose
//! succeeds only because compose-time unification (M4b) binds `s := s64` and
//! reconciles the link instead of rejecting it. The whole chain is exercised on
//! real wasm: the guest embeds `type_params` in `__pack_types` (M4-guest), the
//! host decodes them, and `reconcile_generic_link` accepts the link.
//!
//! Then it loads the composite and calls `run(41)`, asserting `42` — proving the
//! value crossed the memory gap through the reconciled generic link.

use packr::abi::Value;
use packr::compose::{compose, Component, GraphLink};
use packr::runtime::AsyncRuntime;

mod common;
use common::build_pack;

/// Count the memories in a wasm module via walrus.
fn memory_count(wasm: &[u8]) -> usize {
    let module = walrus::Module::from_buffer(wasm).expect("composite parses");
    module.memories.iter().count()
}

#[tokio::test]
async fn compose_generic_node_with_concrete_sm() {
    let node = build_pack("gen-node");
    let sm = build_pack("gen-sm");

    let components = vec![
        Component {
            name: "node".to_string(),
            wasm: node,
            entry: true,
        },
        Component {
            name: "sm".to_string(),
            wasm: sm,
            entry: false,
        },
    ];
    let links = vec![GraphLink {
        consumer: "node".to_string(),
        import_module: "sm".to_string(),
        import_name: "apply".to_string(),
        provider: "sm".to_string(),
        export_name: "apply".to_string(),
    }];

    // The load-bearing assertion: this compose must SUCCEED even though the
    // node imports `sm` generically and gen-sm exports it concretely. Without
    // compose-time unification the differing interface hashes would reject it.
    let composite = compose(components, &links)
        .expect("the generic import binds s := s64 and the link is accepted");

    // Isolation preserved: two components, two memories.
    assert_eq!(
        memory_count(&composite),
        2,
        "the composite must keep the two components in separate memories"
    );

    // Correctness: the value crossed the reconciled generic boundary.
    let runtime = AsyncRuntime::new();
    let module = runtime
        .load_module(&composite)
        .expect("load composite module");
    let mut instance = module
        .instantiate_async()
        .await
        .expect("instantiate composite");
    let result = instance
        .call_with_value_async("run", &Value::S64(41))
        .await
        .expect("call run on composite");
    assert_eq!(
        result,
        Value::S64(42),
        "run(41) = sm.apply(41) = 42, marshalled across the reconciled generic link"
    );
}
