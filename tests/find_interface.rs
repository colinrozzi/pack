//! packr finds a pack's interface wherever the linker put it.
//!
//! The linker puts a pack's constants in one data segment, in an order of its
//! own, so the interface can be anywhere in it. `find_cgrf_metadata` used to look
//! only at the start of each segment: ntwk's causal pack, whose interface came
//! after other constants, had "no Pack metadata".

use packr::compose::{compose, Component, GraphLink};
use packr::metadata::{decode_metadata_with_hashes, encode_metadata_with_hashes};
use packr::metadata::{find_cgrf_metadata, MetadataWithHashes, CGRF_MAGIC};
use packr::{Arena, Function};
use std::process::Command;
use walrus::{DataKind, Module};

mod common;
use common::build_pack;

/// Where the interface is in its data segment.
fn offset_in_segment(wasm: &[u8]) -> usize {
    let module = Module::from_buffer(wasm).expect("the wasm parses");
    let offset = module
        .data
        .iter()
        .filter(|d| matches!(d.kind, DataKind::Active { .. }))
        .find_map(|d| d.value.windows(4).position(|w| w == CGRF_MAGIC));
    offset.expect("a segment with the interface")
}

fn interface(wasm: &[u8]) -> MetadataWithHashes {
    let bytes = find_cgrf_metadata(wasm)
        .expect("the wasm parses")
        .expect("the interface is found");
    decode_metadata_with_hashes(&bytes).expect("the interface decodes")
}

/// `packs/interface-not-first` has a constant that is laid out before its
/// interface. If a new toolchain puts the interface first all the same, this
/// fails, and the pack needs another way.
#[test]
fn a_linked_pack_whose_interface_is_not_first() {
    let wasm = build_pack("interface-not-first");
    assert_ne!(
        offset_in_segment(&wasm),
        0,
        "the interface comes first in this build, so it no longer tests anything"
    );

    let found = interface(&wasm);
    // The same interface, in a pack without the constant.
    let plain = interface(&build_pack("math-wrong"));
    assert!(!found.export_hashes.is_empty());
    let hashes = |m: &MetadataWithHashes| {
        let all = m.import_hashes.iter().chain(&m.export_hashes);
        all.map(|h| (h.name.clone(), h.hash)).collect::<Vec<_>>()
    };
    assert_eq!(hashes(&found), hashes(&plain));

    let path = std::path::Path::new(env!("CARGO_TARGET_TMPDIR")).join("interface-not-first.wasm");
    std::fs::write(&path, &wasm).expect("write the wasm");
    let out = Command::new(env!("CARGO_BIN_EXE_packr"))
        .arg("inspect")
        .arg(&path)
        .output()
        .expect("run packr");
    assert!(
        out.status.success(),
        "packr inspect: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

/// An interface that exports one function, named `name`.
fn encoded(name: &str) -> Vec<u8> {
    let mut iface = Arena::new("test");
    iface.add_function(Function::with_signature(name, vec![], vec![]));
    let mut exports = Arena::new("exports");
    exports.add_child(iface);
    let mut pack = Arena::new("package");
    pack.add_child(exports);
    encode_metadata_with_hashes(&pack).expect("encode")
}

fn exported(wasm: &[u8]) -> String {
    interface(wasm).arena.exports()[0].name.clone()
}

fn wat_bytes(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("\\{b:02x}")).collect()
}

/// A `__pack_types` that answers `addr` and `len`, writing to memory `memory`.
fn pack_types(memory: u32, addr: usize, len: usize) -> String {
    format!(
        r#"(func (export "__pack_types") (param i32 i32) (result i32)
             (i32.store {memory} (local.get 0) (i32.const {addr}))
             (i32.store {memory} (local.get 1) (i32.const {len}))
             (i32.const 0))"#
    )
}

/// The pack says where its interface is, so other data that looks like one,
/// before it or at the start of a segment, isn't taken for it.
#[test]
fn other_encoded_data_is_not_the_interface() {
    let (decoy, real) = (encoded("decoy"), encoded("real"));
    let wasm = wat::parse_str(format!(
        r#"(module (memory 1)
             (data (i32.const 1024) "{}{}and more")
             {})"#,
        wat_bytes(&decoy),
        wat_bytes(&real),
        pack_types(0, 1024 + decoy.len(), real.len()),
    ))
    .expect("wat");
    assert_eq!(exported(&wasm), "real");
}

/// A composite has a memory per component, whose addresses overlap.
#[test]
fn the_interface_is_looked_for_in_its_own_memory() {
    let (other, real) = (encoded("other"), encoded("real"));
    let wasm = wat::parse_str(format!(
        r#"(module (memory 1) (memory 1)
             (data (memory 0) (i32.const 1024) "{}")
             (data (memory 1) (i32.const 1020) "\00\00\00\00{}")
             {})"#,
        wat_bytes(&other),
        wat_bytes(&real),
        pack_types(1, 1024, real.len()),
    ))
    .expect("wat");
    assert_eq!(exported(&wasm), "real");
}

/// Without a `__pack_types` to say where it is, a segment that starts with an
/// interface is still read.
#[test]
fn a_segment_that_starts_with_the_interface_needs_no_pack_types() {
    let wasm = wat::parse_str(format!(
        r#"(module (memory 1) (data (i32.const 1024) "{}"))"#,
        wat_bytes(&encoded("real")),
    ))
    .expect("wat");
    assert_eq!(exported(&wasm), "real");
}

#[test]
fn a_module_without_an_interface_has_none() {
    let wasm = wat::parse_str(r#"(module (memory 1) (data (i32.const 1024) "no CGRF here"))"#)
        .expect("wat");
    assert!(find_cgrf_metadata(&wasm).expect("parses").is_none());
}

/// Compose checks a link's interface hashes only when it finds both sides'
/// interfaces: one it couldn't find let a mismatched link through.
#[test]
fn a_link_to_a_pack_whose_interface_is_not_first_is_checked() {
    let provider = build_pack("interface-not-first");
    assert_ne!(
        offset_in_segment(&provider),
        0,
        "the interface comes first in this build, so it no longer tests anything"
    );
    let component = |name: &str, wasm, entry| Component {
        name: name.to_string(),
        wasm,
        entry,
    };
    let result = compose(
        vec![
            component("app", build_pack("comp-actor"), true),
            component("math", provider, false),
        ],
        &[GraphLink {
            consumer: "app".to_string(),
            import_module: "math".to_string(),
            import_name: "double".to_string(),
            provider: "math".to_string(),
            export_name: "double".to_string(),
        }],
    );
    let error = format!("{:#}", result.err().expect("the link is refused"));
    assert!(error.contains("hash-checked link rejected"), "{error}");
}
