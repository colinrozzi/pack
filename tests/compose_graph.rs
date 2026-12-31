//! Milestone 2 acceptance test for N-component composition.
//!
//! Composes THREE components:
//!   - `comp-app2` (entry): imports `math.double` AND `util.inc`, exports
//!     `run(n) = inc(double(n))`.
//!   - `math-real`: exports `math.double` (double).
//!   - `comp-util`: exports `util.inc` (n + 1).
//!
//! with TWO links, loads the composite in the packr runtime, calls `run(21)`,
//! and asserts:
//!   - the result is `43` (double(21)=42, inc(42)=43 — both calls crossed the
//!     memory gap), and
//!   - the composite has exactly THREE memories (the components stayed isolated).
//!
//! It exercises both the direct `compose(...)` API and the manifest/CLI path.

use packr::abi::Value;
use packr::compose::{compose, Component, GraphLink};
use packr::runtime::AsyncRuntime;
use std::process::Command;

mod common;
use common::build_pack;

/// Count the memories in a wasm module via walrus.
fn memory_count(wasm: &[u8]) -> usize {
    let module = walrus::Module::from_buffer(wasm).expect("composite parses");
    module.memories.iter().count()
}

/// Build the three fixtures.
fn build_all() -> (Vec<u8>, Vec<u8>, Vec<u8>) {
    (
        build_pack("comp-app2"),
        build_pack("math-real"),
        build_pack("comp-util"),
    )
}

/// Load the composite, call `run(21)`, assert `43`.
async fn assert_runs(composite: &[u8]) {
    let runtime = AsyncRuntime::new();
    let module = runtime
        .load_module(composite)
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
        Value::S64(43),
        "run(21) must return 43 (inc(double(21)) = inc(42) = 43, both marshalled \
         across the memory gap)"
    );
}

#[tokio::test]
async fn compose_graph_three_components_two_links() {
    let (app, math, util) = build_all();

    let components = vec![
        Component {
            name: "app".to_string(),
            wasm: app,
            entry: true,
        },
        Component {
            name: "math".to_string(),
            wasm: math,
            entry: false,
        },
        Component {
            name: "util".to_string(),
            wasm: util,
            entry: false,
        },
    ];
    let links = vec![
        GraphLink {
            consumer: "app".to_string(),
            import_module: "math".to_string(),
            import_name: "double".to_string(),
            provider: "math".to_string(),
            export_name: "double".to_string(),
        },
        GraphLink {
            consumer: "app".to_string(),
            import_module: "util".to_string(),
            import_name: "inc".to_string(),
            provider: "util".to_string(),
            export_name: "inc".to_string(),
        },
    ];

    let composite = compose(components, &links).expect("compose");

    // Isolation proof: exactly three memories.
    assert_eq!(
        memory_count(&composite),
        3,
        "composite must keep the three components in separate memories"
    );

    // Correctness proof.
    assert_runs(&composite).await;
}

/// Exercise the manifest/CLI path: write a manifest pointing at the prebuilt
/// fixtures, run `packr compose <manifest> -o <out>`, and validate the output.
#[tokio::test]
async fn compose_graph_via_manifest_cli() {
    let (app, math, util) = build_all();
    let dir = std::env::temp_dir().join(format!("packr-compose-cli-{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("create a temp dir");
    std::fs::write(dir.join("app.wasm"), app).expect("write app wasm");
    std::fs::write(dir.join("math.wasm"), math).expect("write math wasm");
    std::fs::write(dir.join("util.wasm"), util).expect("write util wasm");
    let manifest_path = dir.join("compose.toml");
    let out_path = dir.join("composite.wasm");

    let manifest = r#"
[[component]]
name = "app"
wasm = "app.wasm"
entry = true

[[component]]
name = "math"
wasm = "math.wasm"

[[component]]
name = "util"
wasm = "util.wasm"

[[link]]
consumer = "app"
import = "math.double"
provider = "math"
export = "double"

[[link]]
consumer = "app"
import = "util.inc"
provider = "util"
export = "inc"
"#;
    std::fs::write(&manifest_path, manifest).expect("write manifest");

    let output = Command::new(env!("CARGO_BIN_EXE_packr"))
        .args([
            "compose",
            manifest_path.to_str().unwrap(),
            "-o",
            out_path.to_str().unwrap(),
        ])
        .output()
        .expect("run packr compose");
    assert!(
        output.status.success(),
        "packr compose failed:\n{}",
        String::from_utf8_lossy(&output.stderr)
    );

    let composite = std::fs::read(&out_path).expect("read cli composite");
    let _ = std::fs::remove_dir_all(&dir);

    assert_eq!(
        memory_count(&composite),
        3,
        "cli composite must have 3 memories"
    );
    assert_runs(&composite).await;
}
