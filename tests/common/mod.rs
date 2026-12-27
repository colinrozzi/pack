//! Builds the wasm packages under `packages/` that tests run.

use std::path::Path;
use std::process::Command;

/// Build `packages/<dir>` as a self-contained actor (it exports its memory and
/// has no entry point) and return the wasm.
///
/// Panics with cargo's output if the build fails: a broken package or a missing
/// toolchain must fail the test, never skip it or fall back to an old wasm.
pub fn build_package(dir: &str) -> Vec<u8> {
    build(dir, true)
}

/// The same, as a plain `cargo build` makes it, without `--release`.
#[allow(dead_code)] // not every test that includes this file uses it
pub fn build_package_debug(dir: &str) -> Vec<u8> {
    build(dir, false)
}

fn build(dir: &str, release: bool) -> Vec<u8> {
    // The repo root, also when a crate under `crates/` includes this file.
    let root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .ancestors()
        .find(|d| d.join("packages").is_dir())
        .expect("a `packages` directory above the crate");
    let manifest = root.join("packages").join(dir).join("Cargo.toml");
    // One target directory for every package, so what they share is built once.
    let target = root.join("target/fixtures");

    let output = Command::new("cargo")
        .args(["build", "--target", "wasm32-unknown-unknown"])
        .args(release.then_some("--release"))
        .arg("--manifest-path")
        .arg(&manifest)
        .arg("--target-dir")
        .arg(&target)
        .env(
            "RUSTFLAGS",
            "-C link-arg=--export-memory -C link-arg=--no-entry",
        )
        .output()
        .unwrap_or_else(|e| panic!("could not run cargo to build packages/{dir}: {e}"));
    assert!(
        output.status.success(),
        "packages/{dir} did not build:\n{}",
        String::from_utf8_lossy(&output.stderr)
    );

    let text = std::fs::read_to_string(&manifest).expect("read the package's Cargo.toml");
    let name = text
        .lines()
        .find_map(|line| line.strip_prefix("name = \""))
        .and_then(|rest| rest.strip_suffix('"'))
        .expect("the package's name");
    let wasm = target
        .join("wasm32-unknown-unknown")
        .join(if release { "release" } else { "debug" })
        .join(format!("{}.wasm", name.replace('-', "_")));
    std::fs::read(&wasm).unwrap_or_else(|e| panic!("read {}: {e}", wasm.display()))
}
