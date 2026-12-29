//! The names from before "package" became "pack" still work. They are removed in
//! 0.28.0, and this file with them.
#![allow(deprecated)]

/// Built against the old name, as a host that hasn't moved is.
fn takes_old(metadata: packr::PackageMetadata) -> packr::metadata::PackageMetadata {
    metadata
}

#[test]
fn package_metadata_is_pack_metadata() {
    let new: packr::PackMetadata = packr::Arena::new("package");
    let back: packr::metadata::PackMetadata = takes_old(new.clone());
    assert_eq!(back, new);
}
