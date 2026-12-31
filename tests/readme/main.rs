//! Follows the README: writes its files, runs its commands, and runs its host code.
//!
//! An HTML comment before a code block says what the block is:
//! `<!-- file: path -->` a file to write, `<!-- run -->` commands to run,
//! `<!-- output -->` what the commands before it print, `<!-- host -->` the code in
//! `host.rs`, and `<!-- pact -->` an interface that `pact check` accepts.

mod host;

use packr::abi::Value;
use std::path::{Path, PathBuf};
use std::process::Command;

const README: &str = include_str!("../../README.md");

/// The marked code blocks, in order, as (marker, contents).
fn blocks() -> Vec<(&'static str, &'static str)> {
    README
        .split("<!-- ")
        .skip(1)
        .map(|part| {
            let (marker, rest) = part
                .split_once(" -->\n```")
                .expect("a block after a marker");
            let (_language, rest) = rest.split_once('\n').unwrap();
            let (contents, _) = rest.split_once("\n```").expect("the end of the block");
            (marker, contents)
        })
        .collect()
}

/// A directory of its own, removed at the end (also when the test fails).
struct TempDir(PathBuf);

impl TempDir {
    fn new(name: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("packr-{name}-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("create a temp dir");
        Self(dir)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Point the README's `packr-guest` at this repo, checking the version it names.
fn use_local_guest(cargo_toml: &str) -> String {
    let (major_minor, _) = env!("CARGO_PKG_VERSION").rsplit_once('.').unwrap();
    let published = format!("packr-guest = \"{major_minor}\"");
    assert!(
        cargo_toml.contains(&published),
        "the README should name the current version: `{published}`"
    );
    let guest = Path::new(env!("CARGO_MANIFEST_DIR")).join("crates/pack-guest");
    cargo_toml.replace(&published, &format!("packr-guest = {{ path = {guest:?} }}"))
}

fn write(path: &Path, contents: &str) {
    std::fs::create_dir_all(path.parent().unwrap()).expect("create the directory");
    std::fs::write(path, contents).expect("write the file");
}

/// Run shell commands in `dir`, with this build's `packr` and `pact` first on the PATH.
fn run(dir: &Path, commands: &str) -> String {
    let bin = Path::new(env!("CARGO_BIN_EXE_packr")).parent().unwrap();
    let path = format!("{}:{}", bin.display(), std::env::var("PATH").unwrap());
    let output = Command::new("sh")
        .args(["-ec", commands])
        .current_dir(dir)
        .env("PATH", path)
        .env_remove("CARGO_TARGET_DIR")
        .output()
        .expect("run sh");
    assert!(
        output.status.success(),
        "`{commands}` failed:\n{}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).expect("utf-8 output")
}

#[tokio::test]
async fn getting_started_works() {
    let dir = TempDir::new("readme");
    let mut printed = String::new();

    for (marker, contents) in blocks() {
        if let Some(file) = marker.strip_prefix("file: ") {
            if file.starts_with("tree/") {
                continue; // `your_own_types_build`
            }
            let contents = match file.ends_with("Cargo.toml") {
                true => use_local_guest(contents),
                false => contents.to_string(),
            };
            write(&dir.0.join(file), &contents);
        } else if marker == "run" {
            printed = run(&dir.0, contents);
        } else if marker == "output" {
            assert_eq!(printed.trim_end(), contents);
        } else if marker == "pact" {
            write(&dir.0.join("syntax.pact"), contents);
            run(&dir.0, "pact check syntax.pact");
        } else if marker == "host" {
            assert_eq!(contents, include_str!("host.rs").trim_end());
        } else {
            panic!("unknown marker `{marker}`");
        }
    }

    let wasm = std::fs::read(dir.0.join("composite.wasm")).expect("the composite");
    assert_eq!(
        host::call_run(&wasm).await.expect("call run"),
        Value::S64(41)
    );
}

#[test]
fn your_own_types_build() {
    let dir = TempDir::new("readme-types");
    let find = |name: &str| {
        let marker = format!("file: {name}");
        let found = blocks().into_iter().find(|(m, _)| *m == marker);
        found.unwrap_or_else(|| panic!("no `{marker}` block")).1
    };
    let cargo_toml = use_local_guest(find("math/Cargo.toml"));
    write(
        &dir.0.join("tree/Cargo.toml"),
        &cargo_toml.replace("name = \"math\"", "name = \"tree\""),
    );
    write(&dir.0.join("tree/src/lib.rs"), find("tree/src/lib.rs"));

    let printed = run(
        &dir.0,
        "cd tree && cargo build --release --target wasm32-unknown-unknown
         packr inspect target/wasm32-unknown-unknown/release/tree.wasm",
    );
    assert_eq!(printed.trim_end(), "exports:\n  .total: (t: tree) -> u64");
}
