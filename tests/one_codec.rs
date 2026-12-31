//! `packr` has no codec and no metadata reader of its own: they are packr-abi's and
//! packr-core's, so a fix is made once. It used to have copies, which had drifted:
//! only `packr`'s reader kept a pack's interfaces in order.

use packr::metadata::encode_metadata_with_hashes;
use packr::types::{Arena, Function, Type};

/// These compile only if both names are one type.
#[allow(dead_code)]
fn one_type_each(
    error: packr::abi::AbiError,
    buffer: packr::abi::GraphBuffer,
    hash: packr::TypeHash,
    metadata: packr::MetadataWithHashes,
    metadata_error: packr::MetadataError,
) -> (
    packr_abi::AbiError,
    packr_abi::GraphBuffer,
    packr_abi::TypeHash,
    packr_core::metadata::MetadataWithHashes,
    packr_core::metadata::MetadataError,
) {
    (error, buffer, hash, metadata, metadata_error)
}

/// The error of `encode` and `decode` works with `?` and `anyhow`, as `packr`'s did.
#[test]
fn a_codec_error_is_an_error() {
    let error: Box<dyn std::error::Error + Send + Sync> =
        packr_abi::decode(b"nope").unwrap_err().into();
    assert_eq!(
        error.to_string(),
        "Invalid encoding: Invalid magic",
        "the message packr's own error had"
    );
}

#[test]
fn packr_core_keeps_interfaces_in_the_order_they_were_written() {
    let names = ["e:one", "a:two", "d:three", "b:four", "c:five", "f:six"];
    let mut arena = Arena::new("package");
    for section in ["imports", "exports"] {
        let mut section = Arena::new(section);
        for name in names {
            let mut interface = Arena::new(name);
            interface.add_function(Function::with_signature("f", vec![], vec![Type::U32]));
            section.add_child(interface);
        }
        arena.add_child(section);
    }
    let bytes = encode_metadata_with_hashes(&arena).unwrap();

    let plain = packr_core::metadata::decode_metadata(&bytes).unwrap();
    let hashed = packr_core::metadata::decode_metadata_with_hashes(&bytes).unwrap();
    for arena in [plain, hashed.arena] {
        for section in &arena.children {
            let read: Vec<_> = section.children.iter().map(|i| i.name.as_str()).collect();
            assert_eq!(read, names, "{}", section.name);
        }
    }
}
