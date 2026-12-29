//! Editing a `.pact` file rebuilds the pack whose macros read it.
//!
//! Cargo only knows about a file a macro reads if the macro says so. When one
//! doesn't, `cargo build` after editing just the `.pact` keeps the old interface
//! in the wasm. Each test makes a pack in which one macro alone reads the
//! file, builds it, edits only the file, and builds it again.

#[path = "common/source_pack.rs"]
mod source_pack;

use packr::metadata::{decode_metadata, find_cgrf_metadata};
use source_pack::SourcePack;

struct Pack {
    pack: SourcePack,
    pact: &'static str,
}

impl Pack {
    /// A pack with `source` as its `src/lib.rs`, reading `pact` (a path in
    /// the pack).
    fn new(name: &'static str, source: &str, pact: &'static str, content: &str) -> Self {
        let pack = Pack {
            pack: SourcePack::new(name, source),
            pact,
        };
        pack.edit(content);
        pack
    }

    fn edit(&self, content: &str) {
        self.pack.write(self.pact, content);
    }

    fn build(&self) -> Vec<u8> {
        self.pack.build()
    }

    /// Build after an edit that takes away what the source uses: the build has
    /// to fail, naming it. One that succeeds never read the edit.
    fn assert_build_misses(&self, what: &str) {
        let e = self.pack.build_error();
        assert!(e.contains(what), "failed for another reason:\n{e}");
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
    let pack = Pack::new(
        "rebuild-pack-types",
        r#"packr_guest::pack_types!(file = "actor.pact");
#[packr_guest::export] fn before() -> alloc::string::String { "".into() }
#[packr_guest::export] fn after() -> alloc::string::String { "".into() }"#,
        "actor.pact",
        "exports { before: func() -> string }",
    );
    assert_eq!(exported_functions(&pack.build()), ["before"]);

    pack.edit("exports { after: func() -> string }");
    assert_eq!(exported_functions(&pack.build()), ["after"]);
}

#[test]
fn export_name_from_the_pact_directory() {
    let pack = Pack::new(
        "rebuild-export",
        "#[packr_guest::export]\nfn run(n: i64) -> i64 { n }",
        "pact/world.pact",
        "world w { export before { run: func(n: s64) -> s64 } }",
    );
    let exports = wasm_exports(&pack.build());
    assert!(exports.contains(&"before.run".into()), "{exports:?}");

    pack.edit("world w { export after { run: func(n: s64) -> s64 } }");
    let exports = wasm_exports(&pack.build());
    assert!(exports.contains(&"after.run".into()), "{exports:?}");
}

#[test]
fn import_from_the_pact_directory() {
    let pack = Pack::new(
        "rebuild-import",
        "#[packr_guest::import(pact = \"runtime.before\")]\npub fn before(n: i64);",
        "pact/world.pact",
        "interface runtime { before: func(n: s64) }",
    );
    pack.build();

    pack.edit("interface runtime { after: func(n: s64) }");
    pack.assert_build_misses("'runtime.before' not found");
}

#[test]
fn pact_from_the_pact_directory() {
    let pack = Pack::new(
        "rebuild-pact",
        "packr_guest::pact!();\npub type Uses = Before;",
        "pact/world.pact",
        "world w { record before { x: s64 } }",
    );
    pack.build();

    pack.edit("world w { record after { x: s64 } }");
    pack.assert_build_misses("`Before`");
}

/// In a subdirectory, which `world!()` reads too.
#[test]
fn world_from_the_pact_directory() {
    let pack = Pack::new(
        "rebuild-world",
        "packr_guest::world!();\npub type Uses = Before;",
        "pact/deps/world.pact",
        "world w { record before { x: s64 } }",
    );
    pack.build();

    pack.edit("world w { record after { x: s64 } }");
    pack.assert_build_misses("`Before`");
}
