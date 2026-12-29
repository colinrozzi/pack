//! Regression test for `pact!` type codegen.
//!
//! Builds the `pact-types` fixture, whose `pact!` block declares a record (with an
//! `option` and a `list` field), a variant (with a record payload), and a C-like
//! enum, plus an exported function that uses the record. Before the codegen
//! switched to `#[derive(GraphValue)]`, the generated code built tuple-form
//! `Value::Record(..)` / `Value::Variant { tag, payload }` against the
//! struct-variant `Value` and failed to compile. If this fixture builds, the
//! generated types and their marshalling are correct.

mod common;
use common::build_pack;

#[test]
fn pact_generated_record_variant_enum_compile() {
    build_pack("pact-types");
}

/// The `pact!(from "path")` file form: `packs/pact-from-file` sources its Pact
/// definition from a SHARED file outside the crate (`packs/shared-api.pact`)
/// rather than an inline block or a `pact/` dir. If it builds, the macro resolved
/// the path (relative to `CARGO_MANIFEST_DIR`), read the file, generated the
/// types.
#[test]
fn pact_from_file_path_compiles() {
    build_pack("pact-from-file");
}
