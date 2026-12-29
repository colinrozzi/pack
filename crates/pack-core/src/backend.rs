//! The wasm-backend traits — the "engine axis" seam.
//!
//! This is the **execution cluster** (host → guest) from `docs/engine-axis.md`
//! §4.1: compile a module, instantiate it, call its exports, and touch its
//! linear memory. Everything here is backend-agnostic; `packr-wasmtime` and
//! `packr-web` implement it. The graph-ABI orchestration in
//! [`crate`] runs *on top* of these primitives and never names a concrete
//! engine.
//!
//! Async-first (locked, 2026-09-06): every backend-crossing call is `async`
//! because JS `WebAssembly` is inherently Promise-based. There is no sync path.

use std::sync::Arc;

use crate::globals::Global;
use crate::host::HostImports;
use crate::interceptor::CallInterceptor;

/// A numeric wasm value at the call boundary.
///
/// packr's guest ABI is entirely `i32`-typed today (the export convention is
/// `(i32,i32,i32,i32) -> i32`, the allocator is `i32 -> i32`, etc.); `I64` is
/// carried for headroom. Floats are intentionally absent — nothing at the pack
/// ABI boundary uses them. Widen only if an export boundary ever demands it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Val {
    I32(i32),
    I64(i64),
}

impl Val {
    /// The `i32` payload, or `None` if this is some other width.
    pub fn as_i32(self) -> Option<i32> {
        match self {
            Val::I32(v) => Some(v),
            _ => None,
        }
    }

    /// The `i32` payload, panicking on a width mismatch. For call sites that
    /// know the ABI signature (which is all of packr's orchestration).
    pub fn unwrap_i32(self) -> i32 {
        self.as_i32()
            .expect("expected an i32 wasm value at the ABI boundary")
    }
}

impl From<i32> for Val {
    fn from(v: i32) -> Self {
        Val::I32(v)
    }
}

impl From<i64> for Val {
    fn from(v: i64) -> Self {
        Val::I64(v)
    }
}

/// Errors from the backend layer. Deliberately string-carrying at the seam:
/// each backend's native error (wasmtime `Trap`, a JS exception) is stringified
/// here so `packr-core` never depends on a backend's error type. What kind of trap
/// it was survives as a [`TrapKind`].
#[derive(Debug, thiserror::Error)]
pub enum EngineError {
    #[error("failed to compile module: {0}")]
    Compile(String),

    #[error("failed to instantiate module: {0}")]
    Instantiate(String),

    #[error("no export named '{0}'")]
    ExportNotFound(String),

    /// A call into the guest did not return, almost always because the guest
    /// trapped. Its state may then be half-written.
    #[error("call to '{name}' failed{}: {reason}", trap_suffix(.trap))]
    Call {
        name: String,
        reason: String,
        /// Which trap it was, or `None` if the backend can't say (`packr-web`
        /// never can) or the engine refused the call before the guest ran.
        trap: Option<TrapKind>,
    },

    #[error("guest memory access out of bounds: offset {offset}, len {len}")]
    MemoryOutOfBounds { offset: usize, len: usize },

    #[error("no guest memory available")]
    NoMemory,

    #[error("guest allocation failed for {0} bytes")]
    AllocFailed(usize),

    #[error("{0}")]
    Other(String),
}

fn trap_suffix(trap: &Option<TrapKind>) -> String {
    trap.as_ref()
        .map(|kind| format!(" ({kind})"))
        .unwrap_or_default()
}

/// Why a guest trapped.
///
/// Wasm has no trap for running out of memory: `memory.grow` returns -1, and what
/// follows is up to the guest. A Rust guest usually panics, which is
/// [`TrapKind::Unreachable`].
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum TrapKind {
    /// The guest ran `unreachable`; a panic in a Rust guest ends this way.
    #[error("unreachable")]
    Unreachable,

    /// The deadline passed (see [`WasmInstance::set_deadline`]).
    #[error("deadline")]
    Deadline,

    #[error("memory access out of bounds")]
    MemoryOutOfBounds,

    #[error("stack overflow")]
    StackOverflow,

    #[error("integer division by zero")]
    DivisionByZero,

    /// Any other trap, in the engine's words.
    #[error("{0}")]
    Other(String),
}

/// A live wasm instance: call its exports and read/write its linear memory.
///
/// The orchestration layer drives this to run the pack ABI: allocate an input
/// buffer via a guest export, write encoded bytes, call the export, read the
/// result ptr/len slots, decode. See `docs/engine-axis.md` §3.
// `async fn` in trait (stable, native) rather than `#[async_trait]`: the future's
// `Send`-ness then FOLLOWS each backend's impl — wasmtime's are `Send` (native
// work-stealing spawns them fine), the browser's are `!Send` (single-threaded JS)
// — with no hard `Send` bound a browser can't satisfy and no cfg-gated MaybeSend.
// Cost: not `dyn`-compatible, which we don't need (backend chosen at compile
// time; `call_with_value` is generic). See `docs/engine-axis.md` §4.
#[allow(async_fn_in_trait)]
pub trait WasmInstance {
    /// Call an exported function with numeric args, returning its numeric
    /// results. Async so both wasmtime (`call_async`) and JS fit, and so an
    /// export can transitively re-enter the guest allocator.
    async fn call(&mut self, name: &str, args: &[Val]) -> Result<Vec<Val>, EngineError>;

    /// Copy `buf.len()` bytes of guest linear memory starting at `offset`.
    fn read_memory(&self, offset: usize, buf: &mut [u8]) -> Result<(), EngineError>;

    /// Write `data` into guest linear memory starting at `offset`.
    fn write_memory(&mut self, offset: usize, data: &[u8]) -> Result<(), EngineError>;

    /// Current size of guest linear memory, in bytes.
    fn memory_size(&self) -> usize;

    /// Grow guest linear memory by `delta_pages` 64 KiB pages.
    fn grow_memory(&mut self, delta_pages: u64) -> Result<(), EngineError>;

    /// Every global of the guest with its value now, in index order, whether or not the
    /// guest exports it. It works after a trap too: with [`read_memory`](Self::read_memory),
    /// it is what a post-mortem needs of a guest that keeps its state in globals, as
    /// Granite's do. Nothing is kept: each call reads the live instance.
    ///
    /// A backend that can't read them says so with an error, which is the default.
    fn globals(&mut self) -> Result<Vec<Global>, EngineError> {
        Err(EngineError::Other(
            "this backend can't read a guest's globals".to_string(),
        ))
    }

    /// Whether the instance exports `name`.
    fn has_export(&self, name: &str) -> bool;

    /// Names of all exported functions.
    fn export_names(&self) -> Vec<String>;

    /// Arm the runaway-guest kill switch: the next call traps after
    /// `ticks_until_trap` of the backend's preemption unit.
    ///
    /// Preemption is a capability, not an assumption (§4.4): wasmtime maps this
    /// to an epoch deadline; a browser driver maps it to `Worker.terminate`;
    /// a backend with no native mechanism makes this a documented no-op.
    fn set_deadline(&mut self, ticks_until_trap: u64);

    /// The record/replay interceptor installed for this instance (from
    /// [`HostImports::with_interceptor`]), if any. `call_with_value` consults it
    /// on the export path, mirroring the guest → host path.
    fn interceptor(&self) -> Option<&Arc<dyn CallInterceptor>>;
}

/// A wasm engine: compiles module bytes and instantiates them.
///
/// v1 has no compile cache (dropped per the 2026-09-06 decisions):
/// [`WasmEngine::compile`] recompiles each time. When the cache returns it will
/// be backend-owned state behind this same method — the trait shape is
/// cache-ready (`Module` is a cheap-clone handle).
#[allow(async_fn_in_trait)]
pub trait WasmEngine {
    /// A compiled-module handle. Cheap to clone (wasmtime's `Module` is an
    /// `Arc` inside; a JS `WebAssembly.Module` is a handle) so a future cache
    /// can hand out clones. No `Send`/`Sync` bound — a JS `Module` is `!Send`.
    type Module: Clone;

    /// A live instance produced by [`WasmEngine::instantiate`].
    type Instance: WasmInstance;

    /// Compile wasm bytes into a module.
    async fn compile(&self, bytes: &[u8]) -> Result<Self::Module, EngineError>;

    /// Instantiate a compiled module, satisfying its host imports from
    /// `imports` (plus the built-in default `pack:alloc`). Pass
    /// [`HostImports::new`] for a self-contained actor that imports only
    /// `pack:alloc`.
    async fn instantiate(
        &self,
        module: &Self::Module,
        imports: HostImports,
    ) -> Result<Self::Instance, EngineError>;
}
