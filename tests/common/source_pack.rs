//! A pack whose source is in the test that builds it.

use std::path::{Path, PathBuf};
use std::process::Command;

pub struct SourcePack {
    name: &'static str,
    dir: PathBuf,
}

impl SourcePack {
    /// A pack with `source` as its `src/lib.rs`, after the setup every pack has.
    /// The name has to be unique among the tests.
    pub fn new(name: &'static str, source: &str) -> Self {
        let dir = Path::new(env!("CARGO_TARGET_TMPDIR"))
            .join("source-packs")
            .join(name);
        let _ = std::fs::remove_dir_all(&dir);

        let root = Path::new(env!("CARGO_MANIFEST_DIR"));
        let guest = root.join("crates/pack-guest");
        let manifest = format!(
            "[package]\nname = \"{name}\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n\
             [lib]\ncrate-type = [\"cdylib\"]\n\n\
             [dependencies]\npackr-guest = {{ path = {guest:?} }}\n\n\
             [workspace]\n"
        );
        let pack = Self { name, dir };
        pack.write("Cargo.toml", &manifest);
        // The versions the repo uses, which are already downloaded.
        let lock = std::fs::read_to_string(root.join("Cargo.lock")).expect("read Cargo.lock");
        pack.write("Cargo.lock", &lock);
        pack.write(
            "src/lib.rs",
            &format!("#![no_std]\nextern crate alloc;\npackr_guest::setup_guest!();\n{source}\n"),
        );
        pack
    }

    /// Write a file of the pack; `path` is relative to it.
    pub fn write(&self, path: &str, content: &str) {
        let path = self.dir.join(path);
        std::fs::create_dir_all(path.parent().unwrap()).expect("create the directory");
        std::fs::write(&path, content).unwrap_or_else(|e| panic!("write {}: {e}", path.display()));
    }

    /// The wasm, or cargo's output if the build fails.
    pub fn try_build(&self) -> Result<Vec<u8>, String> {
        // One for all these packs, so packr-guest is built once.
        let target = Path::new(env!("CARGO_MANIFEST_DIR")).join("target/fixtures");
        let output = Command::new("cargo")
            .args(["build", "--target", "wasm32-unknown-unknown"])
            .arg("--manifest-path")
            .arg(self.dir.join("Cargo.toml"))
            .arg("--target-dir")
            .arg(&target)
            .env(
                "RUSTFLAGS",
                "-C link-arg=--export-memory -C link-arg=--no-entry",
            )
            .output()
            .expect("run cargo");
        if !output.status.success() {
            return Err(String::from_utf8_lossy(&output.stderr).into_owned());
        }
        let wasm = target
            .join("wasm32-unknown-unknown/debug")
            .join(format!("{}.wasm", self.name.replace('-', "_")));
        Ok(std::fs::read(wasm).expect("read the wasm"))
    }

    /// The wasm; panics with cargo's output if the build fails.
    pub fn build(&self) -> Vec<u8> {
        self.try_build()
            .unwrap_or_else(|e| panic!("{} did not build:\n{e}", self.name))
    }

    /// Cargo's output for a build that has to fail.
    pub fn build_error(&self) -> String {
        match self.try_build() {
            Ok(_) => panic!("{} built, and shouldn't have", self.name),
            Err(e) => e,
        }
    }
}
