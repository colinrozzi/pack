//! Editing a `.pact` file rebuilds the package whose macros read it.
//!
//! Cargo only knows about a file a macro reads if the macro says so. When one
//! doesn't, `cargo build` after editing just the `.pact` keeps the old interface
//! in the wasm. Each test makes a package in which one macro alone reads the
//! file, builds it, edits only the file, and builds it again.

use packr::metadata::{decode_metadata, find_cgrf_metadata};
use std::path::{Path, PathBuf};
use std::process::Command;

struct Package {
    name: &'static str,
    dir: PathBuf,
    pact: &'static str,
}

impl Package {
    /// A package with `source` as its `src/lib.rs`, reading `pact` (a path in
    /// the package).
    fn new(name: &'static str, source: &str, pact: &'static str, content: &str) -> Self {
        let dir = Path::new(env!("CARGO_TARGET_TMPDIR"))
            .join("pact-rebuild")
            .join(name);
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("src")).expect("create the package");
        std::fs::create_dir_all(dir.join(pact).parent().unwrap()).expect("create pact's directory");

        let root = Path::new(env!("CARGO_MANIFEST_DIR"));
        let guest = root.join("crates/pack-guest");
        let manifest = format!(
            "[package]\nname = \"{name}\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n\
             [lib]\ncrate-type = [\"cdylib\"]\n\n\
             [dependencies]\npackr-guest = {{ path = {guest:?} }}\n\n\
             [workspace]\n"
        );
        std::fs::write(dir.join("Cargo.toml"), manifest).expect("write Cargo.toml");
        // The versions the repo uses, which are already downloaded.
        std::fs::copy(root.join("Cargo.lock"), dir.join("Cargo.lock")).expect("copy Cargo.lock");
        let source =
            format!("#![no_std]\nextern crate alloc;\npackr_guest::setup_guest!();\n{source}\n");
        std::fs::write(dir.join("src/lib.rs"), source).expect("write lib.rs");

        let package = Package { name, dir, pact };
        package.edit(content);
        package
    }

    fn edit(&self, content: &str) {
        std::fs::write(self.dir.join(self.pact), content).expect("write the .pact file");
    }

    /// The wasm, or cargo's output if the build fails.
    fn try_build(&self) -> Result<Vec<u8>, String> {
        // Shared with `common::build_package`, so packr-guest is built once.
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

    fn build(&self) -> Vec<u8> {
        self.try_build()
            .unwrap_or_else(|e| panic!("{} did not build:\n{e}", self.name))
    }

    /// Build after an edit that takes away what the source uses: the build has
    /// to fail, naming it. One that succeeds never read the edit.
    fn assert_build_misses(&self, what: &str) {
        match self.try_build() {
            Ok(_) => panic!("{}: the edited .pact wasn't read", self.name),
            Err(e) => assert!(e.contains(what), "failed for another reason:\n{e}"),
        }
    }
}

fn exported_functions(wasm: &[u8]) -> Vec<String> {
    let bytes = find_cgrf_metadata(wasm)
        .expect("the wasm parses")
        .expect("the interface is found");
    let interface = decode_metadata(&bytes).expect("the interface decodes");
    let exports = interface.exports();
    exports.iter().map(|f| f.name.clone()).collect()
}

fn wasm_exports(wasm: &[u8]) -> Vec<String> {
    let module = walrus::Module::from_buffer(wasm).expect("the wasm parses");
    module.exports.iter().map(|e| e.name.clone()).collect()
}

#[test]
fn pack_types_file() {
    let package = Package::new(
        "rebuild-pack-types",
        r#"packr_guest::pack_types!(file = "actor.pact");"#,
        "actor.pact",
        "exports { before: func() -> string }",
    );
    assert_eq!(exported_functions(&package.build()), ["before"]);

    package.edit("exports { after: func() -> string }");
    assert_eq!(exported_functions(&package.build()), ["after"]);
}

#[test]
fn export_name_from_the_pact_directory() {
    let package = Package::new(
        "rebuild-export",
        "#[packr_guest::export]\nfn run(n: i64) -> i64 { n }",
        "pact/world.pact",
        "world w { export before { run: func(n: s64) -> s64 } }",
    );
    let exports = wasm_exports(&package.build());
    assert!(exports.contains(&"before.run".into()), "{exports:?}");

    package.edit("world w { export after { run: func(n: s64) -> s64 } }");
    let exports = wasm_exports(&package.build());
    assert!(exports.contains(&"after.run".into()), "{exports:?}");
}

#[test]
fn import_from_the_pact_directory() {
    let package = Package::new(
        "rebuild-import",
        "#[packr_guest::import(pact = \"runtime.before\")]\npub fn before(n: i64);",
        "pact/world.pact",
        "interface runtime { before: func(n: s64) }",
    );
    package.build();

    package.edit("interface runtime { after: func(n: s64) }");
    package.assert_build_misses("'runtime.before' not found");
}

#[test]
fn pact_from_the_pact_directory() {
    let package = Package::new(
        "rebuild-pact",
        "packr_guest::pact!();\npub type Uses = Before;",
        "pact/world.pact",
        "world w { record before { x: s64 } }",
    );
    package.build();

    package.edit("world w { record after { x: s64 } }");
    package.assert_build_misses("`Before`");
}

/// In a subdirectory, which `world!()` reads too.
#[test]
fn world_from_the_pact_directory() {
    let package = Package::new(
        "rebuild-world",
        "packr_guest::world!();\npub type Uses = Before;",
        "pact/deps/world.pact",
        "world w { record before { x: s64 } }",
    );
    package.build();

    package.edit("world w { record after { x: s64 } }");
    package.assert_build_misses("`Before`");
}
