//! ABI: Type Encoding and Decoding
//!
//! Handles marshaling data between host and WASM packs. All types use a graph-encoded
//! ABI (schema-aware). The codec is `packr-abi`'s, which guests use too; this module
//! re-exports it, and adds [`PackType`].

use packr_abi::KnownValueType;
pub use packr_abi::{
    decode, decode_prefix, encode, AbiError, ConversionError, Decoder, Encoder, FromValue,
    GraphBuffer, GraphCodec, Limits, Node, NodeKind, Value, ValueType, MAX_DECODE_DEPTH,
};

/// Trait for types that can provide their `ValueType` at compile time.
///
/// This is used by `func_async_result` to determine the correct type tags for
/// `Result` encoding, even when we only have a value for one variant (Ok or Err).
///
/// It is a thin wrapper over `KnownValueType`, which guests use too: anything that's
/// `Into<Value> + KnownValueType` is automatically a `PackType`.
pub trait PackType: Into<Value> + KnownValueType {
    /// Returns the `ValueType` for this type. Defaults to
    /// `KnownValueType::known_value_type`.
    fn value_type() -> ValueType {
        <Self as KnownValueType>::known_value_type()
    }
}

impl<T: Into<Value> + KnownValueType> PackType for T {}
