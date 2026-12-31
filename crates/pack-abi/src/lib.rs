//! Graph-encoded ABI for Pack runtime
//!
//! This crate provides encoding and decoding for recursive data types
//! using a graph-based binary format. It's `no_std` compatible for use
//! in WASM packs.
//!
//! # Derive Macros
//!
//! Enable the `derive` feature to use `#[derive(GraphValue)]`:
//!
//! ```
//! use packr_abi::{GraphValue, Value};
//!
//! #[derive(GraphValue)]
//! struct Point {
//!     x: i64,
//!     y: i64,
//! }
//!
//! let point = Point { x: 10, y: 20 };
//! let value: Value = point.into();
//! let back: Point = value.try_into().unwrap();
//! assert_eq!((back.x, back.y), (10, 20));
//! ```

#![cfg_attr(not(feature = "std"), no_std)]

extern crate alloc;

mod hash;
mod parse;
mod pattern;
#[doc(hidden)]
pub mod signature;
mod value;

// The pact interface AST (Arena / TypeDef / Type / Function / TypePath …).
// Host-side only — the guest macro bakes metadata to bytes and never needs the
// AST at runtime, so this is gated behind `std` (guests link packr-abi with
// `default-features = false`, i.e. no_std, and must not see `std::` here).
#[cfg(feature = "std")]
pub mod types;

pub use pattern::Pattern;

pub use hash::{
    hash_function,
    hash_interface,
    // Compound hash functions
    hash_list,
    hash_map,
    hash_option,
    hash_record,
    hash_result,
    hash_set,
    hash_tuple,
    hash_variant,
    Binding,
    TypeHash,
    TypeHasher,
    // Primitive hashes
    HASH_BOOL,
    HASH_CHAR,
    HASH_F32,
    HASH_F64,
    HASH_FLAGS,
    HASH_S16,
    HASH_S32,
    HASH_S64,
    HASH_S8,
    HASH_SELF_REF,
    HASH_STRING,
    HASH_U16,
    HASH_U32,
    HASH_U64,
    HASH_U8,
};
pub use parse::{parse_value, ParseError};
pub use value::{FromValue, KnownValueType, Rec, Value, ValueType};

// Re-export derive macro when feature is enabled
#[cfg(feature = "derive")]
pub use packr_derive::GraphValue;

// ============================================================================
// Conversion Error
// ============================================================================

use alloc::boxed::Box;

/// Error type for Value conversions
#[derive(Debug, Clone)]
pub enum ConversionError {
    /// Type mismatch during conversion
    TypeMismatch { expected: String, got: String },
    /// Missing field in record
    MissingField(String),
    /// Missing index in tuple/list
    MissingIndex(usize),
    /// Wrong number of fields
    WrongFieldCount { expected: usize, got: usize },
    /// Expected a record value
    ExpectedRecord(String),
    /// Expected a tuple value
    ExpectedTuple(String),
    /// Expected a variant value
    ExpectedVariant(String),
    /// Expected a list value
    ExpectedList(String),
    /// Expected an option value
    ExpectedOption(String),
    /// Expected a map value
    ExpectedMap(String),
    /// Expected a set value
    ExpectedSet(String),
    /// Unknown variant tag
    UnknownTag { tag: usize, max: usize },
    /// Missing payload for variant
    MissingPayload,
    /// Unexpected payload for unit variant
    UnexpectedPayload,
    /// Error in field conversion
    FieldError(String, Box<ConversionError>),
    /// Error in index conversion
    IndexError(usize, Box<ConversionError>),
    /// Error in payload conversion
    PayloadError(Box<ConversionError>),
}

impl core::fmt::Display for ConversionError {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            Self::TypeMismatch { expected, got } => {
                write!(f, "type mismatch: expected {}, got {}", expected, got)
            }
            Self::MissingField(name) => write!(f, "missing field: {}", name),
            Self::MissingIndex(idx) => write!(f, "missing index: {}", idx),
            Self::WrongFieldCount { expected, got } => {
                write!(f, "wrong field count: expected {}, got {}", expected, got)
            }
            Self::ExpectedRecord(got) => write!(f, "expected record, got {}", got),
            Self::ExpectedTuple(got) => write!(f, "expected tuple, got {}", got),
            Self::ExpectedVariant(got) => write!(f, "expected variant, got {}", got),
            Self::ExpectedList(got) => write!(f, "expected list, got {}", got),
            Self::ExpectedOption(got) => write!(f, "expected option, got {}", got),
            Self::ExpectedMap(got) => write!(f, "expected map, got {}", got),
            Self::ExpectedSet(got) => write!(f, "expected set, got {}", got),
            Self::UnknownTag { tag, max } => {
                write!(f, "unknown variant tag {} (max {})", tag, max)
            }
            Self::MissingPayload => write!(f, "missing payload for variant"),
            Self::UnexpectedPayload => write!(f, "unexpected payload for unit variant"),
            Self::FieldError(name, e) => write!(f, "field '{}': {}", name, e),
            Self::IndexError(idx, e) => write!(f, "index {}: {}", idx, e),
            Self::PayloadError(e) => write!(f, "payload: {}", e),
        }
    }
}

// ============================================================================
// Private module for derive macro internals
// ============================================================================

/// Private module used by the derive macro. Not part of the public API.
#[doc(hidden)]
pub mod __private {
    pub use alloc::boxed::Box;
    pub use alloc::format;
    pub use alloc::string::String;
    pub use alloc::vec;
    pub use alloc::vec::Vec;
    pub use core::convert::From;
    pub use core::convert::TryFrom;
    pub use core::option::Option::{self, None, Some};
    pub use core::result::Result;
    pub use core::result::Result::{Err, Ok};
}

use alloc::format;
use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;
use hashbrown::{HashMap, HashSet};

#[derive(Debug, Clone)]
pub enum AbiError {
    TypeMismatch { expected: String, got: String },
    InvalidEncoding(String),
    BufferTooSmall { need: usize, have: usize },
    InvalidTag(u8),
}

impl core::fmt::Display for AbiError {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            Self::TypeMismatch { expected, got } => {
                write!(f, "Type mismatch: expected {expected}, got {got}")
            }
            Self::InvalidEncoding(why) => write!(f, "Invalid encoding: {why}"),
            Self::BufferTooSmall { need, have } => {
                write!(f, "Buffer too small: need {need} bytes, have {have}")
            }
            Self::InvalidTag(tag) => write!(f, "Invalid variant tag: {tag}"),
        }
    }
}

impl core::error::Error for AbiError {}

const MAGIC: u32 = u32::from_le_bytes(*b"CGRF");

/// How deep a decoded value, or a type tag, may nest. Decoding recurses as the
/// value does, so without a bound a long chain of nested nodes (or of `list`
/// tags) overflows the stack and aborts the process (pack ticket 0321).
/// Measured 2026-12-06: a level takes 1-2 KB of stack in a release build (so
/// 256 levels fit a 2 MB worker thread with room) and 16-32 KB in a debug one.
pub const MAX_DECODE_DEPTH: usize = 256;

/// How many values `decode_shared` may build per node of its input. A shared
/// node is cloned at every reference, so a DAG of N nodes can describe a value
/// of 2^N: past this budget it is refused (lux, 0321).
pub const MAX_SHARED_EXPANSION: usize = 64;
const VERSION: u16 = 3;

#[derive(Debug, Clone, Copy)]
pub struct Limits {
    pub max_buffer_size: usize,
    pub max_node_count: usize,
    pub max_payload_size: usize,
    pub max_sequence_len: usize,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            max_buffer_size: 256 * 1024 * 1024,
            max_node_count: 10_000_000,
            max_payload_size: 128 * 1024 * 1024,
            max_sequence_len: 128 * 1024 * 1024,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NodeKind {
    Bool = 0x01,
    S32 = 0x02,
    S64 = 0x03,
    F32 = 0x04,
    F64 = 0x05,
    String = 0x06,
    List = 0x07,
    Variant = 0x08,
    Record = 0x09,
    Option = 0x0A,
    Tuple = 0x0B,
    U8 = 0x0C,
    U16 = 0x0D,
    U32 = 0x0E,
    U64 = 0x0F,
    S8 = 0x10,
    S16 = 0x11,
    Char = 0x12,
    Flags = 0x13,
    Result = 0x14,
    Array = 0x15,
    Map = 0x16,
    Set = 0x17,
}

#[derive(Debug, Clone)]
pub struct Node {
    pub kind: NodeKind,
    pub payload: Vec<u8>,
}

#[derive(Debug, Clone)]
pub struct GraphBuffer {
    pub nodes: Vec<Node>,
    pub root: u32,
}

pub struct Encoder {
    nodes: Vec<Node>,
}

impl Encoder {
    pub fn new() -> Self {
        Self { nodes: Vec::new() }
    }

    pub fn push_node(&mut self, node: Node) -> u32 {
        let index = self.nodes.len() as u32;
        self.nodes.push(node);
        index
    }

    pub fn finish(self, root: u32) -> GraphBuffer {
        GraphBuffer {
            nodes: self.nodes,
            root,
        }
    }
}

impl Default for Encoder {
    fn default() -> Self {
        Self::new()
    }
}

pub struct Decoder<'a> {
    pub buffer: &'a GraphBuffer,
}

impl<'a> Decoder<'a> {
    pub fn new(buffer: &'a GraphBuffer) -> Self {
        Self { buffer }
    }

    pub fn node(&self, index: u32) -> Option<&'a Node> {
        self.buffer.nodes.get(index as usize)
    }
}

pub trait GraphCodec {
    fn encode_graph(&self, encoder: &mut Encoder) -> Result<u32, AbiError>;
    fn decode_graph(decoder: &Decoder<'_>, root: u32) -> Result<Self, AbiError>
    where
        Self: Sized;
}

/// Encode a value to bytes (graph-encoded ABI)
pub fn encode(value: &Value) -> Result<Vec<u8>, AbiError> {
    let mut encoder = Encoder::new();
    let root = value.encode_graph(&mut encoder)?;
    let buffer = encoder.finish(root);
    Ok(buffer.to_bytes())
}

/// Decode bytes to a value (graph-encoded ABI). The graph must be a tree, as
/// every encoder writes one: a node referenced twice is refused (see
/// [`decode_shared`]).
pub fn decode(bytes: &[u8]) -> Result<Value, AbiError> {
    let limits = Limits::default();
    decode_with_limits(bytes, &limits)
}

/// Decode bytes to a value with custom limits
pub fn decode_with_limits(bytes: &[u8], limits: &Limits) -> Result<Value, AbiError> {
    let buffer = GraphBuffer::from_bytes_with_limits(bytes, limits)?;
    buffer.validate_basic_with_limits(limits)?;
    let decoder = Decoder::new(&buffer);
    Value::decode_graph(&decoder, buffer.root)
}

/// Decode bytes whose graph may share nodes (a DAG), building each shared
/// node's value once per reference, within [`MAX_SHARED_EXPANSION`] values per
/// input node. No encoder writes shared nodes; [`decode`] refuses them.
pub fn decode_shared(bytes: &[u8]) -> Result<Value, AbiError> {
    let limits = Limits::default();
    let buffer = GraphBuffer::from_bytes_with_limits(bytes, &limits)?;
    buffer.validate_basic_with_limits(&limits)?;
    decode_graph_value(&Decoder::new(&buffer), buffer.root, true)
}

/// Decode a value from the *prefix* of `bytes`, returning the value and the
/// number of bytes consumed. Tolerates trailing bytes — useful when the value is
/// embedded in a larger buffer, e.g. pack `__pack_types` metadata that sits at
/// the start of a data segment followed by other static data.
pub fn decode_prefix(bytes: &[u8]) -> Result<(Value, usize), AbiError> {
    let limits = Limits::default();
    let (buffer, consumed) = GraphBuffer::from_bytes_prefix_with_limits(bytes, &limits)?;
    buffer.validate_basic_with_limits(&limits)?;
    let decoder = Decoder::new(&buffer);
    let value = Value::decode_graph(&decoder, buffer.root)?;
    Ok((value, consumed))
}

impl GraphBuffer {
    pub fn to_bytes(&self) -> Vec<u8> {
        let mut out = Vec::new();
        out.extend_from_slice(&MAGIC.to_le_bytes());
        out.extend_from_slice(&VERSION.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&(self.nodes.len() as u32).to_le_bytes());
        out.extend_from_slice(&self.root.to_le_bytes());

        for node in &self.nodes {
            let kind = node.kind as u8;
            out.push(kind);
            out.push(0u8);
            out.extend_from_slice(&0u16.to_le_bytes());
            out.extend_from_slice(&(node.payload.len() as u32).to_le_bytes());
            out.extend_from_slice(&node.payload);
        }

        out
    }

    pub fn from_bytes(bytes: &[u8]) -> Result<Self, AbiError> {
        let limits = Limits::default();
        Self::from_bytes_with_limits(bytes, &limits)
    }

    pub fn from_bytes_with_limits(bytes: &[u8], limits: &Limits) -> Result<Self, AbiError> {
        let (buffer, consumed) = Self::from_bytes_prefix_with_limits(bytes, limits)?;
        if consumed != bytes.len() {
            return Err(AbiError::InvalidEncoding(String::from("Trailing bytes")));
        }
        Ok(buffer)
    }

    /// Parse a graph buffer from the *prefix* of `bytes`, returning it and the
    /// number of bytes consumed. Unlike [`GraphBuffer::from_bytes_with_limits`],
    /// this tolerates trailing bytes — useful when the value is embedded in a
    /// larger buffer, e.g. `__pack_types` metadata that sits at the start of a
    /// data segment followed by other static data.
    pub fn from_bytes_prefix_with_limits(
        bytes: &[u8],
        limits: &Limits,
    ) -> Result<(Self, usize), AbiError> {
        if bytes.len() > limits.max_buffer_size {
            return Err(AbiError::InvalidEncoding(String::from("Buffer too large")));
        }

        let mut cursor = Cursor::new(bytes);
        let magic = cursor.read_u32()?;
        if magic != MAGIC {
            return Err(AbiError::InvalidEncoding(String::from("Invalid magic")));
        }

        let version = cursor.read_u16()?;
        if version != VERSION {
            return Err(AbiError::InvalidEncoding(String::from(
                "Unsupported version",
            )));
        }

        let _flags = cursor.read_u16()?;
        let node_count = cursor.read_u32()? as usize;
        if node_count > limits.max_node_count {
            return Err(AbiError::InvalidEncoding(String::from(
                "Node count exceeds limit",
            )));
        }
        let root = cursor.read_u32()?;
        // every node takes at least its 8-byte header
        if node_count > cursor.remaining() / 8 {
            return Err(AbiError::InvalidEncoding(String::from(
                "Node count exceeds the input",
            )));
        }

        let mut nodes = Vec::with_capacity(node_count);
        for _ in 0..node_count {
            let kind = node_kind_from_u8(cursor.read_u8()?)?;
            let _node_flags = cursor.read_u8()?;
            let _reserved = cursor.read_u16()?;
            let payload_len = cursor.read_u32()? as usize;
            if payload_len > limits.max_payload_size {
                return Err(AbiError::InvalidEncoding(String::from("Payload too large")));
            }
            let payload = cursor.read_bytes(payload_len)?.to_vec();
            nodes.push(Node { kind, payload });
        }

        if (root as usize) >= nodes.len() {
            return Err(AbiError::InvalidEncoding(String::from(
                "Root index out of range",
            )));
        }

        Ok((Self { nodes, root }, cursor.pos))
    }

    pub fn validate_basic(&self) -> Result<(), AbiError> {
        let limits = Limits::default();
        self.validate_basic_with_limits(&limits)
    }

    pub fn validate_basic_with_limits(&self, limits: &Limits) -> Result<(), AbiError> {
        let node_count = self.nodes.len();
        if (self.root as usize) >= node_count {
            return Err(AbiError::InvalidEncoding(String::from(
                "Root index out of range",
            )));
        }
        if node_count > limits.max_node_count {
            return Err(AbiError::InvalidEncoding(String::from(
                "Node count exceeds limit",
            )));
        }

        for (index, node) in self.nodes.iter().enumerate() {
            if node.payload.len() > limits.max_payload_size {
                return Err(AbiError::InvalidEncoding(format!(
                    "Payload too large at node {index}"
                )));
            }
            let mut cursor = Cursor::new(&node.payload);
            match node.kind {
                NodeKind::Bool => {
                    let value = cursor.read_u8()?;
                    if value > 1 {
                        return Err(AbiError::InvalidEncoding(format!(
                            "Invalid bool payload at node {index}"
                        )));
                    }
                }
                NodeKind::S32 | NodeKind::F32 | NodeKind::U32 => {
                    cursor.read_bytes(4)?;
                }
                NodeKind::S64 | NodeKind::F64 | NodeKind::U64 => {
                    cursor.read_bytes(8)?;
                }
                NodeKind::U8 | NodeKind::S8 => {
                    cursor.read_bytes(1)?;
                }
                NodeKind::U16 | NodeKind::S16 => {
                    cursor.read_bytes(2)?;
                }
                NodeKind::Char => {
                    let value = cursor.read_u32()?;
                    if char::from_u32(value).is_none() {
                        return Err(AbiError::InvalidEncoding(format!(
                            "Invalid char scalar at node {index}"
                        )));
                    }
                }
                NodeKind::Flags => {
                    cursor.read_bytes(8)?;
                }
                NodeKind::String => {
                    let len = cursor.read_u32()? as usize;
                    let bytes = cursor.read_bytes(len)?;
                    if core::str::from_utf8(bytes).is_err() {
                        return Err(AbiError::InvalidEncoding(format!(
                            "Invalid UTF-8 string at node {index}"
                        )));
                    }
                }
                NodeKind::Tuple => {
                    // Tuple format unchanged: [count:u32, child_indices:u32*]
                    let count = cursor.read_u32()? as usize;
                    if count > limits.max_sequence_len {
                        return Err(AbiError::InvalidEncoding(format!(
                            "Sequence too large at node {index}"
                        )));
                    }
                    for _ in 0..count {
                        let child = cursor.read_u32()? as usize;
                        if child >= node_count {
                            return Err(AbiError::InvalidEncoding(format!(
                                "Child index out of range at node {index}"
                            )));
                        }
                    }
                }
                // v2 format nodes with variable-length headers - skip detailed validation
                // The actual decode will catch any format errors
                NodeKind::Array => {
                    // Array: [elem_type:u8, count:u32, data:u8*]
                    let elem_type = decode_value_type(&mut cursor)?;
                    let width = fixed_width(&elem_type).ok_or_else(|| {
                        AbiError::InvalidEncoding(format!(
                            "Non-primitive element type in Array at node {index}"
                        ))
                    })?;
                    let count = cursor.read_u32()? as usize;
                    if count > limits.max_sequence_len {
                        return Err(AbiError::InvalidEncoding(format!(
                            "Sequence too large at node {index}"
                        )));
                    }
                    cursor.read_bytes(count * width)?;
                }
                NodeKind::List
                | NodeKind::Option
                | NodeKind::Record
                | NodeKind::Variant
                | NodeKind::Result
                | NodeKind::Map
                | NodeKind::Set => {
                    // These have variable-length type tags or string headers
                    // Skip detailed validation, just ensure payload is not too large (already checked)
                }
            }

            // Don't check for trailing bytes on v2 nodes with variable headers
            if !matches!(
                node.kind,
                NodeKind::List
                    | NodeKind::Option
                    | NodeKind::Record
                    | NodeKind::Variant
                    | NodeKind::Result
                    | NodeKind::Map
                    | NodeKind::Set
            ) && !cursor.is_eof()
            {
                return Err(AbiError::InvalidEncoding(format!(
                    "Trailing payload bytes at node {index}"
                )));
            }
        }

        Ok(())
    }
}

struct Cursor<'a> {
    bytes: &'a [u8],
    pos: usize,
}

impl<'a> Cursor<'a> {
    fn new(bytes: &'a [u8]) -> Self {
        Self { bytes, pos: 0 }
    }

    fn is_eof(&self) -> bool {
        self.pos >= self.bytes.len()
    }

    fn read_bytes(&mut self, len: usize) -> Result<&'a [u8], AbiError> {
        if self.pos + len > self.bytes.len() {
            return Err(AbiError::BufferTooSmall {
                need: self.pos + len,
                have: self.bytes.len(),
            });
        }
        let start = self.pos;
        self.pos += len;
        Ok(&self.bytes[start..self.pos])
    }

    fn read_u8(&mut self) -> Result<u8, AbiError> {
        let bytes = self.read_bytes(1)?;
        Ok(bytes[0])
    }

    fn remaining(&self) -> usize {
        self.bytes.len().saturating_sub(self.pos)
    }

    /// A count of elements that each take at least `min_each` bytes of what is
    /// left. A count is read before the elements, and callers size a buffer
    /// from it, so one the input can't hold is refused here, before anything
    /// is allocated (a crafted ~4G count otherwise asks for hundreds of GB).
    fn read_count(&mut self, min_each: usize) -> Result<usize, AbiError> {
        let count = self.read_u32()? as usize;
        if count > self.remaining() / min_each.max(1) {
            return Err(AbiError::InvalidEncoding(format!(
                "Count {count} exceeds the {} bytes left",
                self.remaining()
            )));
        }
        Ok(count)
    }

    fn read_u16(&mut self) -> Result<u16, AbiError> {
        let bytes = self.read_bytes(2)?;
        Ok(u16::from_le_bytes([bytes[0], bytes[1]]))
    }

    fn read_u32(&mut self) -> Result<u32, AbiError> {
        let bytes = self.read_bytes(4)?;
        Ok(u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]))
    }

    fn read_u64(&mut self) -> Result<u64, AbiError> {
        let bytes = self.read_bytes(8)?;
        Ok(u64::from_le_bytes([
            bytes[0], bytes[1], bytes[2], bytes[3], bytes[4], bytes[5], bytes[6], bytes[7],
        ]))
    }
}

fn node_kind_from_u8(value: u8) -> Result<NodeKind, AbiError> {
    match value {
        0x01 => Ok(NodeKind::Bool),
        0x02 => Ok(NodeKind::S32),
        0x03 => Ok(NodeKind::S64),
        0x04 => Ok(NodeKind::F32),
        0x05 => Ok(NodeKind::F64),
        0x06 => Ok(NodeKind::String),
        0x07 => Ok(NodeKind::List),
        0x08 => Ok(NodeKind::Variant),
        0x09 => Ok(NodeKind::Record),
        0x0A => Ok(NodeKind::Option),
        0x0B => Ok(NodeKind::Tuple),
        0x0C => Ok(NodeKind::U8),
        0x0D => Ok(NodeKind::U16),
        0x0E => Ok(NodeKind::U32),
        0x0F => Ok(NodeKind::U64),
        0x10 => Ok(NodeKind::S8),
        0x11 => Ok(NodeKind::S16),
        0x12 => Ok(NodeKind::Char),
        0x13 => Ok(NodeKind::Flags),
        0x14 => Ok(NodeKind::Result),
        0x15 => Ok(NodeKind::Array),
        0x16 => Ok(NodeKind::Map),
        0x17 => Ok(NodeKind::Set),
        _ => Err(AbiError::InvalidTag(value)),
    }
}

// Type tag bytes for CGRF v2 type encoding
const TYPE_BOOL: u8 = 0x01;
const TYPE_S32: u8 = 0x02;
const TYPE_S64: u8 = 0x03;
const TYPE_F32: u8 = 0x04;
const TYPE_F64: u8 = 0x05;
const TYPE_STRING: u8 = 0x06;
const TYPE_LIST: u8 = 0x07;
const TYPE_VARIANT: u8 = 0x08;
const TYPE_RECORD: u8 = 0x09;
const TYPE_OPTION: u8 = 0x0A;
const TYPE_TUPLE: u8 = 0x0B;
const TYPE_U8: u8 = 0x0C;
const TYPE_U16: u8 = 0x0D;
const TYPE_U32: u8 = 0x0E;
const TYPE_U64: u8 = 0x0F;
const TYPE_S8: u8 = 0x10;
const TYPE_S16: u8 = 0x11;
const TYPE_CHAR: u8 = 0x12;
const TYPE_FLAGS: u8 = 0x13;
const TYPE_RESULT: u8 = 0x14;
const TYPE_MAP: u8 = 0x16;
const TYPE_SET: u8 = 0x17;

/// Returns the byte width of a fixed-size primitive ValueType, or None for compound types.
fn fixed_width(ty: &ValueType) -> Option<usize> {
    match ty {
        ValueType::Bool | ValueType::U8 | ValueType::S8 => Some(1),
        ValueType::U16 | ValueType::S16 => Some(2),
        ValueType::U32 | ValueType::S32 | ValueType::F32 | ValueType::Char => Some(4),
        ValueType::U64 | ValueType::S64 | ValueType::F64 | ValueType::Flags => Some(8),
        _ => None,
    }
}

/// Encode a single primitive value into a contiguous byte buffer (for Array nodes).
fn encode_array_element(
    value: &Value,
    expected: &ValueType,
    out: &mut Vec<u8>,
) -> Result<(), AbiError> {
    match (value, expected) {
        (Value::Bool(v), ValueType::Bool) => out.push(if *v { 1 } else { 0 }),
        (Value::U8(v), ValueType::U8) => out.push(*v),
        (Value::S8(v), ValueType::S8) => out.push(*v as u8),
        (Value::U16(v), ValueType::U16) => out.extend_from_slice(&v.to_le_bytes()),
        (Value::S16(v), ValueType::S16) => out.extend_from_slice(&v.to_le_bytes()),
        (Value::U32(v), ValueType::U32) => out.extend_from_slice(&v.to_le_bytes()),
        (Value::S32(v), ValueType::S32) => out.extend_from_slice(&v.to_le_bytes()),
        (Value::U64(v), ValueType::U64) => out.extend_from_slice(&v.to_le_bytes()),
        (Value::S64(v), ValueType::S64) => out.extend_from_slice(&v.to_le_bytes()),
        (Value::F32(v), ValueType::F32) => out.extend_from_slice(&v.to_le_bytes()),
        (Value::F64(v), ValueType::F64) => out.extend_from_slice(&v.to_le_bytes()),
        (Value::Char(v), ValueType::Char) => out.extend_from_slice(&(*v as u32).to_le_bytes()),
        (Value::Flags(v), ValueType::Flags) => out.extend_from_slice(&v.to_le_bytes()),
        _ => {
            return Err(AbiError::InvalidEncoding(String::from(
                "Array element type mismatch",
            )))
        }
    }
    Ok(())
}

/// Decode a single primitive value from a cursor (for Array nodes).
fn decode_array_element(cursor: &mut Cursor<'_>, elem_type: &ValueType) -> Result<Value, AbiError> {
    Ok(match elem_type {
        ValueType::Bool => Value::Bool(cursor.read_u8()? != 0),
        ValueType::U8 => Value::U8(cursor.read_u8()?),
        ValueType::S8 => Value::S8(cursor.read_u8()? as i8),
        ValueType::U16 => Value::U16(cursor.read_u16()?),
        ValueType::S16 => Value::S16(cursor.read_u16()? as i16),
        ValueType::U32 => Value::U32(cursor.read_u32()?),
        ValueType::S32 => Value::S32(cursor.read_u32()? as i32),
        ValueType::U64 => Value::U64(cursor.read_u64()?),
        ValueType::S64 => Value::S64(cursor.read_u64()? as i64),
        ValueType::F32 => {
            let raw = cursor.read_u32()?;
            Value::F32(f32::from_le_bytes(raw.to_le_bytes()))
        }
        ValueType::F64 => {
            let raw = cursor.read_u64()?;
            Value::F64(f64::from_le_bytes(raw.to_le_bytes()))
        }
        ValueType::Char => {
            let raw = cursor.read_u32()?;
            Value::Char(
                char::from_u32(raw).ok_or_else(|| {
                    AbiError::InvalidEncoding(String::from("Invalid char in array"))
                })?,
            )
        }
        ValueType::Flags => Value::Flags(cursor.read_u64()?),
        _ => {
            return Err(AbiError::InvalidEncoding(String::from(
                "Non-primitive type in array",
            )))
        }
    })
}

/// Encode a ValueType to bytes
fn encode_value_type(ty: &ValueType, out: &mut Vec<u8>) {
    match ty {
        ValueType::Bool => out.push(TYPE_BOOL),
        ValueType::U8 => out.push(TYPE_U8),
        ValueType::U16 => out.push(TYPE_U16),
        ValueType::U32 => out.push(TYPE_U32),
        ValueType::U64 => out.push(TYPE_U64),
        ValueType::S8 => out.push(TYPE_S8),
        ValueType::S16 => out.push(TYPE_S16),
        ValueType::S32 => out.push(TYPE_S32),
        ValueType::S64 => out.push(TYPE_S64),
        ValueType::F32 => out.push(TYPE_F32),
        ValueType::F64 => out.push(TYPE_F64),
        ValueType::Char => out.push(TYPE_CHAR),
        ValueType::String => out.push(TYPE_STRING),
        ValueType::Flags => out.push(TYPE_FLAGS),
        ValueType::List(elem) => {
            out.push(TYPE_LIST);
            encode_value_type(elem, out);
        }
        ValueType::Option(inner) => {
            out.push(TYPE_OPTION);
            encode_value_type(inner, out);
        }
        ValueType::Result { ok, err } => {
            out.push(TYPE_RESULT);
            encode_value_type(ok, out);
            encode_value_type(err, out);
        }
        ValueType::Record(name) => {
            out.push(TYPE_RECORD);
            let bytes = name.as_bytes();
            out.extend_from_slice(&(bytes.len() as u32).to_le_bytes());
            out.extend_from_slice(bytes);
        }
        ValueType::Variant(name) => {
            out.push(TYPE_VARIANT);
            let bytes = name.as_bytes();
            out.extend_from_slice(&(bytes.len() as u32).to_le_bytes());
            out.extend_from_slice(bytes);
        }
        ValueType::Tuple(elems) => {
            out.push(TYPE_TUPLE);
            out.extend_from_slice(&(elems.len() as u32).to_le_bytes());
            for elem in elems {
                encode_value_type(elem, out);
            }
        }
        ValueType::Map { key, value } => {
            out.push(TYPE_MAP);
            encode_value_type(key, out);
            encode_value_type(value, out);
        }
        ValueType::Set(elem) => {
            out.push(TYPE_SET);
            encode_value_type(elem, out);
        }
    }
}

/// Decode a ValueType from a cursor
fn decode_value_type(cursor: &mut Cursor<'_>) -> Result<ValueType, AbiError> {
    decode_value_type_at(cursor, 0)
}

fn decode_value_type_at(cursor: &mut Cursor<'_>, depth: usize) -> Result<ValueType, AbiError> {
    if depth > MAX_DECODE_DEPTH {
        return Err(AbiError::InvalidEncoding(String::from(
            "Type tag nested too deeply",
        )));
    }
    let tag = cursor.read_u8()?;
    match tag {
        TYPE_BOOL => Ok(ValueType::Bool),
        TYPE_U8 => Ok(ValueType::U8),
        TYPE_U16 => Ok(ValueType::U16),
        TYPE_U32 => Ok(ValueType::U32),
        TYPE_U64 => Ok(ValueType::U64),
        TYPE_S8 => Ok(ValueType::S8),
        TYPE_S16 => Ok(ValueType::S16),
        TYPE_S32 => Ok(ValueType::S32),
        TYPE_S64 => Ok(ValueType::S64),
        TYPE_F32 => Ok(ValueType::F32),
        TYPE_F64 => Ok(ValueType::F64),
        TYPE_CHAR => Ok(ValueType::Char),
        TYPE_STRING => Ok(ValueType::String),
        TYPE_FLAGS => Ok(ValueType::Flags),
        TYPE_LIST => {
            let elem = decode_value_type_at(cursor, depth + 1)?;
            Ok(ValueType::List(Box::new(elem)))
        }
        TYPE_OPTION => {
            let inner = decode_value_type_at(cursor, depth + 1)?;
            Ok(ValueType::Option(Box::new(inner)))
        }
        TYPE_RESULT => {
            let ok = decode_value_type_at(cursor, depth + 1)?;
            let err = decode_value_type_at(cursor, depth + 1)?;
            Ok(ValueType::Result {
                ok: Box::new(ok),
                err: Box::new(err),
            })
        }
        TYPE_RECORD => {
            let len = cursor.read_u32()? as usize;
            let bytes = cursor.read_bytes(len)?;
            let name = core::str::from_utf8(bytes).map_err(|_| {
                AbiError::InvalidEncoding(String::from("Invalid UTF-8 in type name"))
            })?;
            Ok(ValueType::Record(String::from(name)))
        }
        TYPE_VARIANT => {
            let len = cursor.read_u32()? as usize;
            let bytes = cursor.read_bytes(len)?;
            let name = core::str::from_utf8(bytes).map_err(|_| {
                AbiError::InvalidEncoding(String::from("Invalid UTF-8 in type name"))
            })?;
            Ok(ValueType::Variant(String::from(name)))
        }
        TYPE_TUPLE => {
            let count = cursor.read_count(1)?;
            let mut elems = Vec::with_capacity(count);
            for _ in 0..count {
                elems.push(decode_value_type_at(cursor, depth + 1)?);
            }
            Ok(ValueType::Tuple(elems))
        }
        TYPE_MAP => {
            let key = decode_value_type_at(cursor, depth + 1)?;
            let value = decode_value_type_at(cursor, depth + 1)?;
            Ok(ValueType::Map {
                key: Box::new(key),
                value: Box::new(value),
            })
        }
        TYPE_SET => {
            let elem = decode_value_type_at(cursor, depth + 1)?;
            Ok(ValueType::Set(Box::new(elem)))
        }
        _ => Err(AbiError::InvalidTag(tag)),
    }
}

impl GraphCodec for Value {
    fn encode_graph(&self, encoder: &mut Encoder) -> Result<u32, AbiError> {
        match self {
            Value::Bool(value) => Ok(encoder.push_node(Node {
                kind: NodeKind::Bool,
                payload: vec![u8::from(*value)],
            })),
            Value::U8(value) => Ok(encoder.push_node(Node {
                kind: NodeKind::U8,
                payload: vec![*value],
            })),
            Value::U16(value) => Ok(encoder.push_node(Node {
                kind: NodeKind::U16,
                payload: value.to_le_bytes().to_vec(),
            })),
            Value::U32(value) => Ok(encoder.push_node(Node {
                kind: NodeKind::U32,
                payload: value.to_le_bytes().to_vec(),
            })),
            Value::U64(value) => Ok(encoder.push_node(Node {
                kind: NodeKind::U64,
                payload: value.to_le_bytes().to_vec(),
            })),
            Value::S8(value) => Ok(encoder.push_node(Node {
                kind: NodeKind::S8,
                payload: value.to_le_bytes().to_vec(),
            })),
            Value::S16(value) => Ok(encoder.push_node(Node {
                kind: NodeKind::S16,
                payload: value.to_le_bytes().to_vec(),
            })),
            Value::S32(value) => Ok(encoder.push_node(Node {
                kind: NodeKind::S32,
                payload: value.to_le_bytes().to_vec(),
            })),
            Value::S64(value) => Ok(encoder.push_node(Node {
                kind: NodeKind::S64,
                payload: value.to_le_bytes().to_vec(),
            })),
            Value::F32(value) => Ok(encoder.push_node(Node {
                kind: NodeKind::F32,
                payload: value.to_le_bytes().to_vec(),
            })),
            Value::F64(value) => Ok(encoder.push_node(Node {
                kind: NodeKind::F64,
                payload: value.to_le_bytes().to_vec(),
            })),
            Value::Char(value) => Ok(encoder.push_node(Node {
                kind: NodeKind::Char,
                payload: (*value as u32).to_le_bytes().to_vec(),
            })),
            Value::Flags(mask) => Ok(encoder.push_node(Node {
                kind: NodeKind::Flags,
                payload: mask.to_le_bytes().to_vec(),
            })),
            Value::String(value) => {
                let bytes = value.as_bytes();
                let mut payload = Vec::with_capacity(4 + bytes.len());
                payload.extend_from_slice(&(bytes.len() as u32).to_le_bytes());
                payload.extend_from_slice(bytes);
                Ok(encoder.push_node(Node {
                    kind: NodeKind::String,
                    payload,
                }))
            }
            Value::Bytes(bytes) => {
                // the same Array node as a List of U8: [elem_type:u8, count:u32, data:u8*]
                let mut payload = Vec::with_capacity(1 + 4 + bytes.len());
                encode_value_type(&ValueType::U8, &mut payload);
                payload.extend_from_slice(&(bytes.len() as u32).to_le_bytes());
                payload.extend_from_slice(bytes);
                Ok(encoder.push_node(Node {
                    kind: NodeKind::Array,
                    payload,
                }))
            }
            Value::List { elem_type, items }
                if fixed_width(elem_type).is_some()
                    && items.iter().all(|v| v.infer_type() == *elem_type) =>
            {
                // Array: contiguous encoding for fixed-size primitive lists
                // Format: [elem_type:u8, count:u32, data:u8*]
                let width = fixed_width(elem_type).unwrap();
                let mut payload = Vec::with_capacity(1 + 4 + items.len() * width);
                encode_value_type(elem_type, &mut payload);
                payload.extend_from_slice(&(items.len() as u32).to_le_bytes());
                for item in items {
                    encode_array_element(item, elem_type, &mut payload)?;
                }
                Ok(encoder.push_node(Node {
                    kind: NodeKind::Array,
                    payload,
                }))
            }
            Value::List { elem_type, items } => {
                // Primitive elem_types must use Array encoding — reject mismatched items
                if fixed_width(elem_type).is_some() {
                    return Err(AbiError::InvalidEncoding(String::from(
                        "List with primitive elem_type contains non-matching items; \
                         fix the elem_type or the items",
                    )));
                }
                // Encode children first
                let mut child_indices = Vec::with_capacity(items.len());
                for item in items {
                    child_indices.push(item.encode_graph(encoder)?);
                }
                // v2 format: [elem_type:type_tag*, count:u32, child_indices:u32*]
                let mut payload = Vec::new();
                encode_value_type(elem_type, &mut payload);
                payload.extend_from_slice(&(child_indices.len() as u32).to_le_bytes());
                for child in child_indices {
                    payload.extend_from_slice(&child.to_le_bytes());
                }
                Ok(encoder.push_node(Node {
                    kind: NodeKind::List,
                    payload,
                }))
            }
            Value::Tuple(items) => {
                let mut child_indices = Vec::with_capacity(items.len());
                for item in items {
                    child_indices.push(item.encode_graph(encoder)?);
                }
                let mut payload = Vec::with_capacity(4 + 4 * child_indices.len());
                payload.extend_from_slice(&(child_indices.len() as u32).to_le_bytes());
                for child in child_indices {
                    payload.extend_from_slice(&child.to_le_bytes());
                }
                Ok(encoder.push_node(Node {
                    kind: NodeKind::Tuple,
                    payload,
                }))
            }
            Value::Map {
                key_type,
                value_type,
                entries,
            } => {
                // Encode children first, in entry order (canonical by construction:
                // entries arrive key-sorted from the From<BTreeMap> path; the encoder
                // preserves order and does NOT re-sort — Value is not Ord).
                let mut child_indices = Vec::with_capacity(entries.len());
                for (k, v) in entries {
                    let kc = k.encode_graph(encoder)?;
                    let vc = v.encode_graph(encoder)?;
                    child_indices.push((kc, vc));
                }
                // Format: [key_type:type_tag*, value_type:type_tag*, count:u32,
                //          (key_child:u32, value_child:u32)*]
                let mut payload = Vec::new();
                encode_value_type(key_type, &mut payload);
                encode_value_type(value_type, &mut payload);
                payload.extend_from_slice(&(child_indices.len() as u32).to_le_bytes());
                for (kc, vc) in child_indices {
                    payload.extend_from_slice(&kc.to_le_bytes());
                    payload.extend_from_slice(&vc.to_le_bytes());
                }
                Ok(encoder.push_node(Node {
                    kind: NodeKind::Map,
                    payload,
                }))
            }
            Value::Set { elem_type, items } => {
                // Canonical by construction: items arrive sorted from From<BTreeSet>;
                // preserve order, do not re-sort.
                let mut child_indices = Vec::with_capacity(items.len());
                for item in items {
                    child_indices.push(item.encode_graph(encoder)?);
                }
                // Format: [elem_type:type_tag*, count:u32, child_indices:u32*]
                let mut payload = Vec::new();
                encode_value_type(elem_type, &mut payload);
                payload.extend_from_slice(&(child_indices.len() as u32).to_le_bytes());
                for child in child_indices {
                    payload.extend_from_slice(&child.to_le_bytes());
                }
                Ok(encoder.push_node(Node {
                    kind: NodeKind::Set,
                    payload,
                }))
            }
            Value::Option { inner_type, value } => {
                // v2 format: [inner_type:type_tag*, presence:u8, child_index?:u32]
                let mut payload = Vec::new();
                encode_value_type(inner_type, &mut payload);
                if let Some(inner) = value {
                    payload.push(1);
                    let child = inner.encode_graph(encoder)?;
                    payload.extend_from_slice(&child.to_le_bytes());
                } else {
                    payload.push(0);
                }
                Ok(encoder.push_node(Node {
                    kind: NodeKind::Option,
                    payload,
                }))
            }
            Value::Result {
                ok_type,
                err_type,
                value,
            } => {
                // v2 format: [ok_type:type_tag*, err_type:type_tag*, tag:u32, has_payload:u8, child_index?:u32]
                let mut payload = Vec::new();
                encode_value_type(ok_type, &mut payload);
                encode_value_type(err_type, &mut payload);
                match value {
                    Ok(inner) => {
                        payload.extend_from_slice(&0u32.to_le_bytes()); // tag 0 = ok
                        payload.push(1);
                        let child = inner.encode_graph(encoder)?;
                        payload.extend_from_slice(&child.to_le_bytes());
                    }
                    Err(inner) => {
                        payload.extend_from_slice(&1u32.to_le_bytes()); // tag 1 = err
                        payload.push(1);
                        let child = inner.encode_graph(encoder)?;
                        payload.extend_from_slice(&child.to_le_bytes());
                    }
                }
                Ok(encoder.push_node(Node {
                    kind: NodeKind::Result,
                    payload,
                }))
            }
            Value::Record { type_name, fields } => {
                // Encode children first
                let mut child_indices = Vec::with_capacity(fields.len());
                for (_, value) in fields {
                    child_indices.push(value.encode_graph(encoder)?);
                }
                // v2 format: [type_name_len:u32, type_name:utf8, field_count:u32, field_names:(len:u32, name:utf8)*, child_indices:u32*]
                let mut payload = Vec::new();
                let name_bytes = type_name.as_bytes();
                payload.extend_from_slice(&(name_bytes.len() as u32).to_le_bytes());
                payload.extend_from_slice(name_bytes);
                payload.extend_from_slice(&(fields.len() as u32).to_le_bytes());
                for (name, _) in fields {
                    let field_name_bytes = name.as_bytes();
                    payload.extend_from_slice(&(field_name_bytes.len() as u32).to_le_bytes());
                    payload.extend_from_slice(field_name_bytes);
                }
                for child in child_indices {
                    payload.extend_from_slice(&child.to_le_bytes());
                }
                Ok(encoder.push_node(Node {
                    kind: NodeKind::Record,
                    payload,
                }))
            }
            Value::Variant {
                type_name,
                case_name,
                tag,
                payload: var_payload,
            } => {
                // Encode children first
                let mut child_indices = Vec::with_capacity(var_payload.len());
                for item in var_payload {
                    child_indices.push(item.encode_graph(encoder)?);
                }
                // v2 format: [type_name_len:u32, type_name:utf8, case_name_len:u32, case_name:utf8, tag:u32, payload_count:u32, child_indices:u32*]
                let mut payload = Vec::new();
                let type_bytes = type_name.as_bytes();
                payload.extend_from_slice(&(type_bytes.len() as u32).to_le_bytes());
                payload.extend_from_slice(type_bytes);
                let case_bytes = case_name.as_bytes();
                payload.extend_from_slice(&(case_bytes.len() as u32).to_le_bytes());
                payload.extend_from_slice(case_bytes);
                payload.extend_from_slice(&(*tag as u32).to_le_bytes());
                payload.extend_from_slice(&(child_indices.len() as u32).to_le_bytes());
                for child in child_indices {
                    payload.extend_from_slice(&child.to_le_bytes());
                }
                Ok(encoder.push_node(Node {
                    kind: NodeKind::Variant,
                    payload,
                }))
            }
        }
    }

    fn decode_graph(decoder: &Decoder<'_>, root: u32) -> Result<Self, AbiError> {
        // Only nodes referenced by more than one parent (the shared nodes of a
        // DAG) need caching. The encoder emits TREES (one node per value), so in
        // the common case this set is empty and no subtree is ever deep-cloned
        // into the cache — decode is O(n) instead of O(n × depth) (a deeply
        // nested value otherwise blows up super-linearly). Shared nodes are still
        // cached, so a genuine DAG never re-decodes or goes exponential.
        decode_graph_value(decoder, root, false)
    }
}

/// Values built so far while decoding, against a cap.
struct Budget {
    used: usize,
    cap: usize,
}

impl Budget {
    fn charge(&mut self, n: usize) -> Result<(), AbiError> {
        self.used = self.used.saturating_add(n);
        if self.used > self.cap {
            return Err(AbiError::InvalidEncoding(String::from(
                "Shared nodes expand past the decode budget",
            )));
        }
        Ok(())
    }
}

/// Decode the graph from `root`. Unless `allow_shared`, a node referenced more
/// than once is refused; with it, shared values are cloned within a budget.
fn decode_graph_value(
    decoder: &Decoder<'_>,
    root: u32,
    allow_shared: bool,
) -> Result<Value, AbiError> {
    let shared = shared_nodes(decoder, root);
    if !allow_shared && !shared.is_empty() {
        return Err(AbiError::InvalidEncoding(String::from(
            "A node is referenced more than once (decode_shared accepts that)",
        )));
    }
    let mut cache = HashMap::new();
    let mut visiting = HashSet::new();
    let mut budget = Budget {
        used: 0,
        cap: decoder
            .buffer
            .nodes
            .len()
            .saturating_mul(MAX_SHARED_EXPANSION),
    };
    decode_value(
        decoder,
        root,
        &shared,
        &mut cache,
        &mut visiting,
        0,
        &mut budget,
    )
}

/// Enumerate a node's child indices from its payload (mirrors `decode_value`'s
/// container layout, without materializing values). Scalars and `Array` (inline
/// data) have none.
fn node_children(node: &Node) -> Result<Vec<u32>, AbiError> {
    let mut cursor = Cursor::new(&node.payload);
    let mut kids = Vec::new();
    match node.kind {
        NodeKind::List => {
            let _ = decode_value_type(&mut cursor)?;
            let count = cursor.read_u32()? as usize;
            for _ in 0..count {
                kids.push(cursor.read_u32()?);
            }
        }
        NodeKind::Record => {
            let nl = cursor.read_u32()? as usize;
            cursor.read_bytes(nl)?;
            let count = cursor.read_u32()? as usize;
            for _ in 0..count {
                let fnl = cursor.read_u32()? as usize;
                cursor.read_bytes(fnl)?;
            }
            for _ in 0..count {
                kids.push(cursor.read_u32()?);
            }
        }
        NodeKind::Tuple => {
            let count = cursor.read_u32()? as usize;
            for _ in 0..count {
                kids.push(cursor.read_u32()?);
            }
        }
        NodeKind::Map => {
            let _ = decode_value_type(&mut cursor)?; // key_type
            let _ = decode_value_type(&mut cursor)?; // value_type
            let count = cursor.read_u32()? as usize;
            for _ in 0..count {
                kids.push(cursor.read_u32()?); // key child
                kids.push(cursor.read_u32()?); // value child
            }
        }
        NodeKind::Set => {
            let _ = decode_value_type(&mut cursor)?;
            let count = cursor.read_u32()? as usize;
            for _ in 0..count {
                kids.push(cursor.read_u32()?);
            }
        }
        NodeKind::Option => {
            let _ = decode_value_type(&mut cursor)?;
            if cursor.read_u8()? == 1 {
                kids.push(cursor.read_u32()?);
            }
        }
        NodeKind::Result => {
            let _ = decode_value_type(&mut cursor)?;
            let _ = decode_value_type(&mut cursor)?;
            let _ = cursor.read_u32()?; // tag
            if cursor.read_u8()? == 1 {
                kids.push(cursor.read_u32()?);
            }
        }
        NodeKind::Variant => {
            let tnl = cursor.read_u32()? as usize;
            cursor.read_bytes(tnl)?;
            let cnl = cursor.read_u32()? as usize;
            cursor.read_bytes(cnl)?;
            let _ = cursor.read_u32()?; // tag
            let pc = cursor.read_u32()? as usize;
            for _ in 0..pc {
                kids.push(cursor.read_u32()?);
            }
        }
        _ => {} // scalars + Array (inline) have no child indices
    }
    Ok(kids)
}

/// The set of nodes referenced by more than one parent — the shared nodes of a
/// DAG. Only these need caching during decode; a tree yields an empty set.
/// Malformed child indices are ignored here (decode itself re-validates).
fn shared_nodes(decoder: &Decoder<'_>, root: u32) -> HashSet<u32> {
    let mut in_ref: HashMap<u32, u32> = HashMap::new();
    let mut traversed: HashSet<u32> = HashSet::new();
    let mut stack = vec![root];
    while let Some(idx) = stack.pop() {
        if !traversed.insert(idx) {
            continue; // a node's children are fixed — enumerate them once
        }
        if let Some(node) = decoder.node(idx) {
            if let Ok(kids) = node_children(node) {
                for k in kids {
                    *in_ref.entry(k).or_insert(0) += 1;
                    stack.push(k);
                }
            }
        }
    }
    in_ref
        .into_iter()
        .filter(|&(_, c)| c > 1)
        .map(|(i, _)| i)
        .collect()
}

fn decode_value(
    decoder: &Decoder<'_>,
    index: u32,
    shared: &HashSet<u32>,
    cache: &mut HashMap<u32, (Value, usize)>,
    visiting: &mut HashSet<u32>,
    depth: usize,
    budget: &mut Budget,
) -> Result<Value, AbiError> {
    if depth > MAX_DECODE_DEPTH {
        return Err(AbiError::InvalidEncoding(String::from(
            "Value nested too deeply",
        )));
    }
    // A shared node's value, built before: clone it, charging every value in it.
    if let Some((value, size)) = cache.get(&index) {
        budget.charge(*size)?;
        return Ok(value.clone());
    }
    budget.charge(1)?;
    let used_before = budget.used;

    if !visiting.insert(index) {
        return Err(AbiError::InvalidEncoding(String::from(
            "Cycle detected in graph buffer",
        )));
    }

    let node = decoder
        .node(index)
        .ok_or_else(|| AbiError::InvalidEncoding(format!("Node index {index} out of range")))?;
    let mut cursor = Cursor::new(&node.payload);
    let value = match node.kind {
        NodeKind::Bool => Value::Bool(cursor.read_u8()? == 1),
        NodeKind::U8 => Value::U8(cursor.read_u8()?),
        NodeKind::U16 => Value::U16(cursor.read_u16()?),
        NodeKind::U32 => Value::U32(cursor.read_u32()?),
        NodeKind::U64 => Value::U64(cursor.read_u64()?),
        NodeKind::S8 => {
            let raw = cursor.read_u8()?;
            Value::S8(i8::from_le_bytes([raw]))
        }
        NodeKind::S16 => {
            let raw = cursor.read_u16()?;
            Value::S16(i16::from_le_bytes(raw.to_le_bytes()))
        }
        NodeKind::S32 => {
            let raw = cursor.read_u32()?;
            Value::S32(i32::from_le_bytes(raw.to_le_bytes()))
        }
        NodeKind::S64 => {
            let raw = cursor.read_u64()?;
            Value::S64(i64::from_le_bytes(raw.to_le_bytes()))
        }
        NodeKind::F32 => {
            let raw = cursor.read_u32()?;
            Value::F32(f32::from_le_bytes(raw.to_le_bytes()))
        }
        NodeKind::F64 => {
            let raw = cursor.read_u64()?;
            Value::F64(f64::from_le_bytes(raw.to_le_bytes()))
        }
        NodeKind::Char => {
            let raw = cursor.read_u32()?;
            let ch = char::from_u32(raw)
                .ok_or_else(|| AbiError::InvalidEncoding(String::from("Invalid char scalar")))?;
            Value::Char(ch)
        }
        NodeKind::Flags => Value::Flags(cursor.read_u64()?),
        NodeKind::String => {
            let len = cursor.read_u32()? as usize;
            let bytes = cursor.read_bytes(len)?;
            let s = core::str::from_utf8(bytes)
                .map_err(|_| AbiError::InvalidEncoding(String::from("Invalid UTF-8")))?;
            Value::String(String::from(s))
        }
        NodeKind::Array => {
            // Array: [elem_type:u8, count:u32, data:u8*]
            let elem_type = decode_value_type(&mut cursor)?;
            let count = cursor.read_count(fixed_width(&elem_type).unwrap_or(1))?;
            if elem_type == ValueType::U8 {
                // one buffer, not one Value per byte (Value::Bytes)
                Value::Bytes(cursor.read_bytes(count)?.to_vec())
            } else {
                let mut items = Vec::with_capacity(count);
                for _ in 0..count {
                    items.push(decode_array_element(&mut cursor, &elem_type)?);
                }
                Value::List { elem_type, items }
            }
        }
        NodeKind::List => {
            // v2 format: [elem_type:type_tag*, count:u32, child_indices:u32*]
            let elem_type = decode_value_type(&mut cursor)?;
            if fixed_width(&elem_type).is_some() {
                return Err(AbiError::InvalidEncoding(String::from(
                    "List node with primitive elem_type; expected Array node",
                )));
            }
            let count = cursor.read_count(4)?; // a child index each
            let mut items = Vec::with_capacity(count);
            for _ in 0..count {
                let child = cursor.read_u32()?;
                items.push(decode_value(
                    decoder,
                    child,
                    shared,
                    cache,
                    visiting,
                    depth + 1,
                    budget,
                )?);
            }
            Value::List { elem_type, items }
        }
        NodeKind::Record => {
            // v2 format: [type_name_len:u32, type_name:utf8, field_count:u32, field_names:(len:u32, name:utf8)*, child_indices:u32*]
            let type_name_len = cursor.read_u32()? as usize;
            let type_name_bytes = cursor.read_bytes(type_name_len)?;
            let type_name = core::str::from_utf8(type_name_bytes).map_err(|_| {
                AbiError::InvalidEncoding(String::from("Invalid UTF-8 in type name"))
            })?;
            let type_name = String::from(type_name);
            let count = cursor.read_count(8)?; // a name length and a child index each
            let mut field_names = Vec::with_capacity(count);
            for _ in 0..count {
                let name_len = cursor.read_u32()? as usize;
                let name_bytes = cursor.read_bytes(name_len)?;
                let name = core::str::from_utf8(name_bytes).map_err(|_| {
                    AbiError::InvalidEncoding(String::from("Invalid UTF-8 in field name"))
                })?;
                field_names.push(String::from(name));
            }
            let mut fields = Vec::with_capacity(count);
            for name in field_names {
                let child = cursor.read_u32()?;
                let value =
                    decode_value(decoder, child, shared, cache, visiting, depth + 1, budget)?;
                fields.push((name, value));
            }
            Value::Record { type_name, fields }
        }
        NodeKind::Tuple => {
            let count = cursor.read_count(4)?;
            let mut items = Vec::with_capacity(count);
            for _ in 0..count {
                let child = cursor.read_u32()?;
                items.push(decode_value(
                    decoder,
                    child,
                    shared,
                    cache,
                    visiting,
                    depth + 1,
                    budget,
                )?);
            }
            Value::Tuple(items)
        }
        NodeKind::Map => {
            // Format: [key_type:type_tag*, value_type:type_tag*, count:u32,
            //          (key_child:u32, value_child:u32)*]
            let key_type = decode_value_type(&mut cursor)?;
            let value_type = decode_value_type(&mut cursor)?;
            let count = cursor.read_count(8)?; // two child indices each
            let mut entries = Vec::with_capacity(count);
            for _ in 0..count {
                let kc = cursor.read_u32()?;
                let vc = cursor.read_u32()?;
                let k = decode_value(decoder, kc, shared, cache, visiting, depth + 1, budget)?;
                let v = decode_value(decoder, vc, shared, cache, visiting, depth + 1, budget)?;
                entries.push((k, v));
            }
            Value::Map {
                key_type,
                value_type,
                entries,
            }
        }
        NodeKind::Set => {
            // Format: [elem_type:type_tag*, count:u32, child_indices:u32*]
            let elem_type = decode_value_type(&mut cursor)?;
            let count = cursor.read_count(4)?;
            let mut items = Vec::with_capacity(count);
            for _ in 0..count {
                let child = cursor.read_u32()?;
                items.push(decode_value(
                    decoder,
                    child,
                    shared,
                    cache,
                    visiting,
                    depth + 1,
                    budget,
                )?);
            }
            Value::Set { elem_type, items }
        }
        NodeKind::Option => {
            // v2 format: [inner_type:type_tag*, presence:u8, child_index?:u32]
            let inner_type = decode_value_type(&mut cursor)?;
            let has_value = cursor.read_u8()?;
            let value = if has_value == 1 {
                let child = cursor.read_u32()?;
                Some(alloc::boxed::Box::new(decode_value(
                    decoder,
                    child,
                    shared,
                    cache,
                    visiting,
                    depth + 1,
                    budget,
                )?))
            } else {
                None
            };
            Value::Option { inner_type, value }
        }
        NodeKind::Result => {
            // v2 format: [ok_type:type_tag*, err_type:type_tag*, tag:u32, has_payload:u8, child_index?:u32]
            let ok_type = decode_value_type(&mut cursor)?;
            let err_type = decode_value_type(&mut cursor)?;
            let tag = cursor.read_u32()?;
            let has_payload = cursor.read_u8()?;
            let value = if has_payload == 1 {
                let child = cursor.read_u32()?;
                let inner =
                    decode_value(decoder, child, shared, cache, visiting, depth + 1, budget)?;
                if tag == 0 {
                    Ok(alloc::boxed::Box::new(inner))
                } else {
                    Err(alloc::boxed::Box::new(inner))
                }
            } else {
                return Err(AbiError::InvalidEncoding(String::from(
                    "Result must have payload",
                )));
            };
            Value::Result {
                ok_type,
                err_type,
                value,
            }
        }
        NodeKind::Variant => {
            // v2 format: [type_name_len:u32, type_name:utf8, case_name_len:u32, case_name:utf8, tag:u32, payload_count:u32, child_indices:u32*]
            let type_name_len = cursor.read_u32()? as usize;
            let type_name_bytes = cursor.read_bytes(type_name_len)?;
            let type_name = core::str::from_utf8(type_name_bytes).map_err(|_| {
                AbiError::InvalidEncoding(String::from("Invalid UTF-8 in type name"))
            })?;
            let type_name = String::from(type_name);
            let case_name_len = cursor.read_u32()? as usize;
            let case_name_bytes = cursor.read_bytes(case_name_len)?;
            let case_name = core::str::from_utf8(case_name_bytes).map_err(|_| {
                AbiError::InvalidEncoding(String::from("Invalid UTF-8 in case name"))
            })?;
            let case_name = String::from(case_name);
            let tag = cursor.read_u32()? as usize;
            let payload_count = cursor.read_count(4)?;
            let mut payload = Vec::with_capacity(payload_count);
            for _ in 0..payload_count {
                let child = cursor.read_u32()?;
                payload.push(decode_value(
                    decoder,
                    child,
                    shared,
                    cache,
                    visiting,
                    depth + 1,
                    budget,
                )?);
            }
            Value::Variant {
                type_name,
                case_name,
                tag,
                payload,
            }
        }
    };

    if !cursor.is_eof() {
        return Err(AbiError::InvalidEncoding(format!(
            "Trailing payload bytes at node {index}"
        )));
    }

    visiting.remove(&index);
    // Only shared (multi-parent) nodes are worth caching — for a tree this is
    // never taken, so no subtree is deep-cloned and decode stays O(n).
    if shared.contains(&index) {
        cache.insert(index, (value.clone(), budget.used - used_before + 1));
    }
    Ok(value)
}

#[cfg(test)]
mod shared_node_tests {
    use super::*;

    /// The encoder only ever emits trees, so the shared-node cache path is
    /// otherwise unexercised. Hand-build a DAG — a Tuple whose two elements are
    /// the SAME child node — and prove (a) `shared_nodes` flags the shared child
    /// (referenced twice) but not the single-referenced root, and (b) decode
    /// still materialises both elements correctly via the cache, through
    /// `decode_shared`.
    #[test]
    fn dag_shared_child_decodes_correctly() {
        let mut enc = Encoder::new();

        // child: String("shared")  — payload [len:u32, bytes]
        let s = b"shared";
        let mut sp = Vec::new();
        sp.extend_from_slice(&(s.len() as u32).to_le_bytes());
        sp.extend_from_slice(s);
        let c = enc.push_node(Node {
            kind: NodeKind::String,
            payload: sp,
        });

        // parent: Tuple[c, c]  — payload [count:u32=2, c, c]
        let mut tp = Vec::new();
        tp.extend_from_slice(&2u32.to_le_bytes());
        tp.extend_from_slice(&c.to_le_bytes());
        tp.extend_from_slice(&c.to_le_bytes());
        let t = enc.push_node(Node {
            kind: NodeKind::Tuple,
            payload: tp,
        });

        let buf = enc.finish(t);

        // (a) shared_nodes: the twice-referenced child is cached, the root isn't.
        let decoder = Decoder::new(&buf);
        let shared = shared_nodes(&decoder, t);
        assert!(
            shared.contains(&c),
            "shared child must be flagged for caching"
        );
        assert!(!shared.contains(&t), "single-referenced root must not be");

        // (b) round-trip through the public byte path that accepts sharing;
        // `decode` refuses it (0321: shared nodes can expand exponentially).
        assert!(decode(&buf.to_bytes()).is_err());
        let value = decode_shared(&buf.to_bytes()).expect("decode DAG");
        assert_eq!(
            value,
            Value::Tuple(alloc::vec![
                Value::String(String::from("shared")),
                Value::String(String::from("shared")),
            ])
        );
    }
}
