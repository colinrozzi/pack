//! Builds the wasm packs under `packs/` that tests run.

use std::path::Path;
use std::process::Command;

/// Build `packs/<dir>` as a self-contained actor (it exports its memory and
/// has no entry point) and return the wasm.
///
/// Panics with cargo's output if the build fails: a broken pack or a missing
/// toolchain must fail the test, never skip it or fall back to an old wasm.
pub fn build_pack(dir: &str) -> Vec<u8> {
    // The repo root, also when a crate under `crates/` includes this file.
    let root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .ancestors()
        .find(|d| d.join("packs").is_dir())
        .expect("a `packs` directory above the crate");
    let manifest = root.join("packs").join(dir).join("Cargo.toml");
    // One target directory for every pack, so what they share is built once.
    let target = root.join("target/fixtures");

    let output = Command::new("cargo")
        .args(["build", "--release", "--target", "wasm32-unknown-unknown"])
        .arg("--manifest-path")
        .arg(&manifest)
        .arg("--target-dir")
        .arg(&target)
        .env(
            "RUSTFLAGS",
            "-C link-arg=--export-memory -C link-arg=--no-entry",
        )
        .output()
        .unwrap_or_else(|e| panic!("could not run cargo to build packs/{dir}: {e}"));
    assert!(
        output.status.success(),
        "packs/{dir} did not build:\n{}",
        String::from_utf8_lossy(&output.stderr)
    );

    let text = std::fs::read_to_string(&manifest).expect("read the package's Cargo.toml");
    let name = text
        .lines()
        .find_map(|line| line.strip_prefix("name = \""))
        .and_then(|rest| rest.strip_suffix('"'))
        .expect("the package's name");
    let wasm = target
        .join("wasm32-unknown-unknown/release")
        .join(format!("{}.wasm", name.replace('-', "_")));
    std::fs::read(&wasm).unwrap_or_else(|e| panic!("read {}: {e}", wasm.display()))
}
