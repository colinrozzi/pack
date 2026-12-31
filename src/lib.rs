//! Composite: A runtime for packs, with extended Pact support
//!
//! This runtime extends the WebAssembly Component Model with support for
//! recursive data types, enabling natural representation of tree structures
//! like ASTs, S-expressions, and other recursive data.
//!
//! ## Architecture
//!
//! ```text
//! ┌─────────────────────────────────────────┐
//! │           Composite Runtime             │
//! │                                         │
//! │  types     - Unified type system        │
//! │  parser    - Extended Pact parsing       │
//! │  abi       - Type encoding/decoding     │
//! │  runtime   - Pack instantiation         │
//! │                                         │
//! ├─────────────────────────────────────────┤
//! │       WASM Execution (wasmtime)         │
//! └─────────────────────────────────────────┘
//! ```
//!
//! ## Extended Pact Types
//!
//! Pact allows recursive types by default:
//!
//! ```pact
//! variant sexpr {
//!     sym(string),
//!     num(s64),
//!     lst(list<sexpr>),
//! }
//! ```
//!
//! ## Async Support
//!
//! For async host functions, use `AsyncRuntime`:
//!
//! ```no_run
//! use packr::{AsyncCtx, AsyncRuntime};
//!
//! # async fn fetch(url: &str) -> String { url.to_string() }
//! # async fn run(wasm_bytes: Vec<u8>) -> Result<(), Box<dyn std::error::Error>> {
//! let runtime = AsyncRuntime::new();
//! let module = runtime.load_module(&wasm_bytes)?;
//!
//! let instance = module.instantiate_with_host_async((), |builder| {
//!     builder.interface("theater:runtime")?
//!         .func_async("fetch", |_ctx: AsyncCtx<()>, url: String| async move {
//!             fetch(&url).await
//!         })?;
//!     Ok(())
//! }).await?;
//! # Ok(())
//! # }
//! ```

// Compiles the Rust examples in the document, with the doc examples here.
#[cfg(doctest)]
#[doc = include_str!("../docs/INTERFACE-HASHING.md")]
mod interface_hashing_doc {}

pub mod abi;
pub mod codegen;
pub mod compose;
pub mod interface_impl;
pub mod metadata;
pub mod parser;
pub mod runtime;
pub mod transform;
// The pact interface AST now lives in packr-abi (single-sourced with the value
// ABI). Re-exported so `crate::types::*` keeps resolving for umbrella code.
pub use packr_abi::types;
pub mod verify;

pub use abi::{decode, encode};
pub use interface_impl::{FuncSignature, HostFunc, InterfaceImpl, PackParams, PackType};
pub use metadata::{
    compute_interface_hash, compute_interface_hashes, decode_metadata, decode_metadata_with_hashes,
    encode_metadata, encode_metadata_with_hashes, hash_function, hash_function_from_sig,
    hash_function_from_sig_in, hash_interface, hash_list, hash_option, hash_record, hash_result,
    hash_tuple, hash_type, hash_type_in, hash_variant, validate_value_in_type_space, Binding,
    CaseDesc, FieldDesc, FunctionSignature, InterfaceHash, MetadataError, MetadataWithHashes,
    PackMetadata, ParamSignature, TypeDesc, TypeHash, TypeValidationError, HASH_BOOL, HASH_CHAR,
    HASH_F32, HASH_F64, HASH_FLAGS, HASH_S16, HASH_S32, HASH_S64, HASH_S8, HASH_STRING, HASH_U16,
    HASH_U32, HASH_U64, HASH_U8,
};
// The old name, until 0.28.0.
#[allow(deprecated)]
pub use metadata::PackageMetadata;
pub use parser::{
    check_file_names, check_names, parse_pact, parse_pact_dir, parse_pact_dir_with_registry,
    parse_pact_file, Interface, InterfaceAlias, InterfacePath, InterfaceTypes, Metadata,
    MetadataValue, NameError, PactExport, PactFileError, PactImport, PactInterface, PactUse,
    Position, ResolvedScope, ResolvedUse, TypeDef, TypeName, TypeParam, TypeRegistry, World,
    WorldItem,
};
pub use runtime::{
    validate_instance_implements_interface, AsyncCompiledModule, AsyncCtx, AsyncInstance,
    AsyncRuntime, CallInterceptor, CompiledModule, Ctx, DefaultHostProvider, Engine, ErrorHandler,
    HostFunctionError, HostFunctionErrorKind, HostFunctionProvider, HostLinkerBuilder, Instance,
    InterfaceBuilder, InterfaceError, LinkerError, Module, Runtime,
};
pub use transform::{InterfaceTransform, RpcTransform, TransformRegistry};
pub use types::{Arena, Case, Field, Function, Param, Type, TypePath};

pub use codegen::generate_rust;
pub use compose::{compose_pair, Link};
