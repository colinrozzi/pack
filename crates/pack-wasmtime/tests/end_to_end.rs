//! End-to-end proof of the engine axis: real actors driven entirely through the
//! backend-agnostic `packr_core` orchestration on the `packr-wasmtime` backend —
//! no `wasmtime` types named at the call site.
//!
//! Packs are built fresh from the workspace so the guest's `packr-abi` always
//! matches `packr-core`'s (a prebuilt fixture would go stale on any wire change).
//! Built with `--export-memory --no-entry` they export their own memory.

use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use packr_core::{
    call_with_value, host_fn, typed_host_fn, CallInterceptor, HostError, HostImports, Value,
    WasmEngine,
};
use packr_wasmtime::WasmtimeEngine;

#[path = "../../../tests/common/mod.rs"]
mod common;
use common::build_pack;

/// A self-contained actor (imports nothing) — exercises the execution cluster.
/// `math-real` exports `double`, where `double(S64(n)) = 2n`.
#[tokio::test]
async fn self_contained_actor_roundtrips_through_the_backend() {
    let wasm = build_pack("math-real");

    let engine = WasmtimeEngine::new();
    let module = engine.compile(&wasm).await.expect("compile");
    let mut instance = engine
        .instantiate(&module, HostImports::new())
        .await
        .expect("instantiate");

    let result = call_with_value(&mut instance, "double", &Value::S64(5))
        .await
        .expect("call double(5)");
    assert_eq!(result, Value::S64(10), "double(5) = 10 through the backend");

    let result2 = call_with_value(&mut instance, "double", &Value::S64(20))
        .await
        .expect("call double(20)");
    assert_eq!(result2, Value::S64(40), "double(20) = 40");
}

/// A host-import actor — exercises the guest → host cluster. `adder-pic` imports
/// `math.double`; we satisfy it with a capture-based host fn (`n -> 2n`), so
/// `process(n) = double(n) + 1`, running the full guest→host→guest round trip
/// (input marshalled out, host fn invoked, output guest-allocated back).
#[tokio::test]
async fn host_import_actor_runs_through_the_backend() {
    let wasm = build_pack("adder-pic");

    let engine = WasmtimeEngine::new();
    let module = engine.compile(&wasm).await.expect("compile");

    // adder-pic imports math.double AND math.big; provide both (big is unused
    // by `process` but must be satisfied at instantiate).
    let mut imports = HostImports::new();
    imports
        // `double` via the TYPED sugar: i64 -> i64, converted from/to Value.
        .define(
            "math",
            "double",
            typed_host_fn(|n: i64| async move { Ok::<i64, HostError>(n * 2) }),
        )
        // `big` via the raw Value path (unused by `process`, but must be defined).
        .define(
            "math",
            "big",
            host_fn(|v| async move { Ok::<Value, HostError>(v) }),
        );

    let mut instance = engine
        .instantiate(&module, imports)
        .await
        .expect("instantiate with host imports");

    // process(5) = double(5) + 1 = 11, where double is our HOST function.
    let result = call_with_value(&mut instance, "process", &Value::S64(5))
        .await
        .expect("call process(5)");
    assert_eq!(
        result,
        Value::S64(11),
        "process(5) = 2*5 + 1 = 11 via the host fn"
    );

    let result2 = call_with_value(&mut instance, "process", &Value::S64(50))
        .await
        .expect("call process(50)");
    assert_eq!(result2, Value::S64(101), "process(50) = 2*50 + 1 = 101");
}

/// Records every export call it sees.
#[derive(Default)]
struct Recorder {
    exports: Mutex<Vec<(String, Value)>>, // (function, output)
}

#[async_trait]
impl CallInterceptor for Recorder {
    async fn before_import(&self, _: &str, _: &str, _: &Value) -> Option<Value> {
        None
    }
    async fn after_import(&self, _: &str, _: &str, _: &Value, _: &Value) {}
    async fn before_export(&self, _: &str, _: &Value) -> Option<Value> {
        None
    }
    async fn after_export(&self, function: &str, _: &Value, output: &Value) {
        self.exports
            .lock()
            .unwrap()
            .push((function.to_string(), output.clone()));
    }
}

/// An interceptor installed via `HostImports::with_interceptor` observes export
/// calls on the guest → export path.
#[tokio::test]
async fn export_interceptor_records_calls() {
    let wasm = build_pack("math-real");

    let engine = WasmtimeEngine::new();
    let module = engine.compile(&wasm).await.expect("compile");

    let recorder = Arc::new(Recorder::default());
    let mut imports = HostImports::new();
    imports.with_interceptor(recorder.clone());
    let mut instance = engine
        .instantiate(&module, imports)
        .await
        .expect("instantiate");

    let result = call_with_value(&mut instance, "double", &Value::S64(7))
        .await
        .expect("call double(7)");
    assert_eq!(result, Value::S64(14));

    let recorded = recorder.exports.lock().unwrap();
    assert_eq!(recorded.len(), 1, "one export call recorded");
    assert_eq!(recorded[0].0, "double");
    assert_eq!(recorded[0].1, Value::S64(14), "recorded output value");
}

/// A replay interceptor short-circuits the export: `before_export` returns a
/// recorded value, so the guest is never called.
struct Replay(Value);

#[async_trait]
impl CallInterceptor for Replay {
    async fn before_import(&self, _: &str, _: &str, _: &Value) -> Option<Value> {
        None
    }
    async fn after_import(&self, _: &str, _: &str, _: &Value, _: &Value) {}
    async fn before_export(&self, _: &str, _: &Value) -> Option<Value> {
        Some(self.0.clone())
    }
    async fn after_export(&self, _: &str, _: &Value, _: &Value) {}
}

#[tokio::test]
async fn export_interceptor_replays_without_calling_guest() {
    let wasm = build_pack("math-real");

    let engine = WasmtimeEngine::new();
    let module = engine.compile(&wasm).await.expect("compile");

    let mut imports = HostImports::new();
    imports.with_interceptor(Arc::new(Replay(Value::S64(999))));
    let mut instance = engine
        .instantiate(&module, imports)
        .await
        .expect("instantiate");

    // double(7) would be 14, but the replay interceptor returns 999 and the
    // guest is never invoked.
    let result = call_with_value(&mut instance, "double", &Value::S64(7))
        .await
        .expect("call double(7)");
    assert_eq!(result, Value::S64(999), "replayed value, guest not called");
}
