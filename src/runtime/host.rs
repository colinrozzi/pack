//! Host Function Registration API
//!
//! Provides a flexible builder pattern for registering host functions with
//! namespaced interfaces, supporting both raw WASM-level access and typed
//! functions with automatic Graph ABI encoding/decoding.
//!
//! # Example
//!
//! ```no_run
//! use packr::Runtime;
//! use wasmtime::Caller;
//!
//! struct MyState {
//!     log: Vec<String>,
//! }
//!
//! # fn run(wasm_bytes: Vec<u8>) -> Result<(), Box<dyn std::error::Error>> {
//! let runtime = Runtime::new();
//! let module = runtime.load_module(&wasm_bytes)?;
//! let instance = module.instantiate_with_host(MyState { log: vec![] }, |builder| {
//!     builder.interface("theater:simple/runtime")?
//!         .func_typed("log", |ctx, msg: String| {
//!             ctx.data_mut().log.push(msg);
//!         })?
//!         .func_raw("add", |_caller: Caller<'_, MyState>, a: i32, b: i32| -> i32 {
//!             a + b // plain wasm values, or direct memory access
//!         })?;
//!     Ok(())
//! })?;
//! # Ok(())
//! # }
//! ```

use crate::abi::{decode, encode, PackType, Value};
use crate::interface_impl::InterfaceImpl;
use crate::metadata::TypeHash;
use crate::runtime::interceptor::CallInterceptor;
use crate::runtime::RuntimeError;
use std::future::Future;
use std::marker::PhantomData;
use std::sync::Arc;
use thiserror::Error;
use wasmtime::{Caller, Engine, Linker, Memory};

/// Drive an interceptor future to completion from a sync host-function bridge.
///
/// `CallInterceptor` is async (so impls can apply back-pressure on slow
/// subscribers via `.await`). The sync `func_typed` / `func_typed_result`
/// bridges register a sync wasmtime closure, so they need to block on the
/// interceptor future. We require a tokio multi-thread runtime to be present
/// — `Handle::current()` panics otherwise, and `block_in_place` releases the
/// current worker thread so the blocked future can make progress.
fn block_on_interceptor<F: Future>(fut: F) -> F::Output {
    let handle = tokio::runtime::Handle::current();
    tokio::task::block_in_place(|| handle.block_on(fut))
}

// ============================================================================
// Calling Convention Constants
// ============================================================================

/// Default input buffer offset (0-16KB)
pub const INPUT_BUFFER_OFFSET: usize = 0;

/// Offset for result pointer slot (4 bytes at 16KB)
/// Used by new guest-allocates ABI: guest writes output ptr here
pub const RESULT_PTR_OFFSET: usize = 16 * 1024;

/// Offset for result length slot (4 bytes at 16KB + 4)
/// Used by new guest-allocates ABI: guest writes output len here
pub const RESULT_LEN_OFFSET: usize = 16 * 1024 + 4;

// Legacy constants - kept for backward compatibility during transition
/// Default output buffer offset (16KB) - DEPRECATED: use RESULT_PTR_OFFSET
pub const OUTPUT_BUFFER_OFFSET: usize = 16 * 1024;

/// Max size of a host-function return written to the fixed, host-owned scratch
/// buffer (`OUTPUT_BUFFER_OFFSET+8`). Only the SYNC host-fn path uses that buffer
/// and it lives in low memory below the PIC pack base, so this stays a
/// conservative fail-safe. The ASYNC path guest-allocates on the heap and is
/// UNBOUNDED — that is where theater's large returns ride.
pub const OUTPUT_BUFFER_CAPACITY: usize = 32 * 1024;

// ============================================================================
// Error Handling Infrastructure
// ============================================================================

/// Error that occurred during host function execution.
///
/// This provides context about where and why an error occurred,
/// useful for debugging and logging.
#[derive(Debug, Clone)]
pub struct HostFunctionError {
    /// The interface/module name (e.g., "theater:simple/runtime")
    pub interface: String,
    /// The function name (e.g., "log")
    pub function: String,
    /// The kind of error that occurred
    pub kind: HostFunctionErrorKind,
}

impl std::fmt::Display for HostFunctionError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "host function error in {}::{}: {}",
            self.interface, self.function, self.kind
        )
    }
}

impl std::error::Error for HostFunctionError {}

/// The specific kind of error that occurred in a host function.
#[derive(Debug, Clone)]
pub enum HostFunctionErrorKind {
    /// Failed to read from WASM memory
    MemoryRead(String),
    /// Failed to decode Graph ABI data
    Decode(String),
    /// Failed to convert Value to the expected type
    TypeConversion(String),
    /// Failed to write to WASM memory
    MemoryWrite(String),
    /// Failed to encode output as Graph ABI
    Encode(String),
}

impl std::fmt::Display for HostFunctionErrorKind {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::MemoryRead(e) => write!(f, "memory read failed: {}", e),
            Self::Decode(e) => write!(f, "decode failed: {}", e),
            Self::TypeConversion(e) => write!(f, "type conversion failed: {}", e),
            Self::MemoryWrite(e) => write!(f, "memory write failed: {}", e),
            Self::Encode(e) => write!(f, "encode failed: {}", e),
        }
    }
}

/// Handler function for host function errors.
///
/// This is called whenever an error occurs in a typed host function,
/// allowing for logging, metrics, or other error handling.
pub type ErrorHandler = Arc<dyn Fn(&HostFunctionError) + Send + Sync>;

/// Default error handler that logs to stderr.
fn default_error_handler(err: &HostFunctionError) {
    eprintln!("[composite] {}", err);
}

/// Errors from linker operations
#[derive(Error, Debug)]
pub enum LinkerError {
    #[error("Function registration failed: {0}")]
    FunctionRegistration(String),

    #[error("Memory error: {0}")]
    MemoryError(String),

    #[error("Encoding error: {0}")]
    EncodingError(String),

    #[error("Decoding error: {0}")]
    DecodingError(String),

    #[error("Type conversion error: {0}")]
    ConversionError(String),
}

impl From<RuntimeError> for LinkerError {
    fn from(e: RuntimeError) -> Self {
        LinkerError::MemoryError(e.to_string())
    }
}

/// Context wrapper providing ergonomic access to store data and memory.
///
/// Used by typed host functions to access state and perform memory operations.
pub struct Ctx<'a, T> {
    caller: Caller<'a, T>,
    /// The host-owned shared memory. PIC packs don't export their memory, so
    /// the loader provides it here. `None` falls back to the exported "memory".
    memory: Option<Memory>,
}

impl<'a, T> Ctx<'a, T> {
    /// Create a new context from a Caller (legacy: memory via export).
    pub fn new(caller: Caller<'a, T>) -> Self {
        Self {
            caller,
            memory: None,
        }
    }

    /// Create a context with an explicit host-owned memory (the PIC path).
    pub fn new_with_memory(caller: Caller<'a, T>, memory: Option<Memory>) -> Self {
        Self { caller, memory }
    }

    /// Resolve the guest linear memory: the host-owned handle if present,
    /// otherwise the instance's exported "memory".
    fn resolve_memory(&mut self) -> Result<Memory, LinkerError> {
        self.memory
            .or_else(|| {
                self.caller
                    .get_export("memory")
                    .and_then(|e| e.into_memory())
            })
            .ok_or_else(|| LinkerError::MemoryError("no guest memory available".into()))
    }

    /// Get a reference to the store data
    pub fn data(&self) -> &T {
        self.caller.data()
    }

    /// Get a mutable reference to the store data
    pub fn data_mut(&mut self) -> &mut T {
        self.caller.data_mut()
    }

    /// Get the underlying wasmi Caller for advanced operations
    pub fn caller(&self) -> &Caller<'a, T> {
        &self.caller
    }

    /// Get the underlying wasmi Caller mutably
    pub fn caller_mut(&mut self) -> &mut Caller<'a, T> {
        &mut self.caller
    }

    /// Read a Value from WASM memory using the Graph ABI
    pub fn read_value(&mut self, ptr: i32, len: i32) -> Result<Value, LinkerError> {
        let memory = self.resolve_memory()?;

        let ptr = ptr as usize;
        let len = len as usize;
        let mut buffer = vec![0u8; len];
        memory
            .read(&self.caller, ptr, &mut buffer)
            .map_err(|e| LinkerError::MemoryError(e.to_string()))?;

        decode(&buffer).map_err(|e| LinkerError::DecodingError(e.to_string()))
    }

    /// Write a Value to WASM memory at the specified location.
    /// Returns the number of bytes written.
    ///
    /// The caller provides the output buffer location and capacity.
    /// Returns an error if the encoded data exceeds the capacity.
    pub fn write_value_at(
        &mut self,
        out_ptr: i32,
        out_cap: i32,
        value: &Value,
    ) -> Result<i32, LinkerError> {
        let bytes = encode(value).map_err(|e| LinkerError::EncodingError(e.to_string()))?;

        if bytes.len() > out_cap as usize {
            return Err(LinkerError::MemoryError(format!(
                "output buffer too small: need {} bytes, have {} capacity",
                bytes.len(),
                out_cap
            )));
        }

        let memory = self.resolve_memory()?;

        memory
            .write(&mut self.caller, out_ptr as usize, &bytes)
            .map_err(|e| LinkerError::MemoryError(e.to_string()))?;

        Ok(bytes.len() as i32)
    }

    /// Write a Value to WASM memory using the Graph ABI (legacy method).
    /// Returns (ptr, len) of the written data.
    ///
    /// **Deprecated**: Prefer `write_value_at()` with explicit buffer location.
    /// Uses a fixed offset (16KB) for backward compatibility.
    pub fn write_value(&mut self, value: &Value) -> Result<(i32, i32), LinkerError> {
        let out_ptr = OUTPUT_BUFFER_OFFSET as i32;
        let out_cap = OUTPUT_BUFFER_CAPACITY as i32;
        let len = self.write_value_at(out_ptr, out_cap, value)?;
        Ok((out_ptr, len))
    }

    /// Read a string from WASM memory
    pub fn read_string(&mut self, ptr: i32, len: i32) -> Result<String, LinkerError> {
        let memory = self.resolve_memory()?;

        let ptr = ptr as usize;
        let len = len as usize;
        let mut buffer = vec![0u8; len];
        memory
            .read(&self.caller, ptr, &mut buffer)
            .map_err(|e| LinkerError::MemoryError(e.to_string()))?;

        String::from_utf8(buffer).map_err(|e| LinkerError::DecodingError(e.to_string()))
    }
}

/// Builder for registering host functions with a Linker.
///
/// Generic over `T` which is the store data type.
pub struct HostLinkerBuilder<'a, T> {
    linker: &'a mut Linker<T>,
    engine: &'a Engine,
    error_handler: Option<ErrorHandler>,
    interceptor: Option<Arc<dyn CallInterceptor>>,
    /// Host-owned shared memory for PIC packs (they don't export memory).
    memory: Option<Memory>,
    _marker: PhantomData<T>,
}

impl<'a, T> HostLinkerBuilder<'a, T> {
    /// Create a new builder wrapping a wasmtime Linker
    pub fn new(engine: &'a Engine, linker: &'a mut Linker<T>) -> Self {
        Self {
            linker,
            engine,
            error_handler: None,
            interceptor: None,
            memory: None,
            _marker: PhantomData,
        }
    }

    /// Provide the host-owned shared memory used for host-function arg/return
    /// marshalling. Required for PIC packs (which do not export memory);
    /// applies uniformly to every typed host function registered here.
    pub fn with_memory(&mut self, memory: Memory) -> &mut Self {
        self.memory = Some(memory);
        self
    }

    /// Set a call interceptor for recording/replaying host function calls.
    ///
    /// The interceptor is passed to all interface builders created from this
    /// linker builder, enabling automatic interception of every host function.
    pub fn set_interceptor(&mut self, interceptor: Arc<dyn CallInterceptor>) -> &mut Self {
        self.interceptor = Some(interceptor);
        self
    }

    /// Get the current interceptor, if any.
    pub fn interceptor(&self) -> Option<&Arc<dyn CallInterceptor>> {
        self.interceptor.as_ref()
    }

    /// Set a custom error handler for host function errors.
    ///
    /// The handler is called whenever an error occurs in a typed host function
    /// (e.g., decode failure, type conversion error, memory write failure).
    ///
    /// # Example
    ///
    /// ```no_run
    /// # struct MyState;
    /// # fn register(builder: &mut packr::HostLinkerBuilder<'_, MyState>) {
    /// builder.on_error(|err| eprintln!("Host function error: {err:?}"));
    /// # }
    /// ```
    pub fn on_error<F>(&mut self, handler: F) -> &mut Self
    where
        F: Fn(&HostFunctionError) + Send + Sync + 'static,
    {
        self.error_handler = Some(Arc::new(handler));
        self
    }

    /// Start defining an interface with the given name.
    ///
    /// Interface names follow Pact conventions:
    /// - Simple: `"host"`
    /// - Namespaced: `"theater:simple/runtime"`
    ///
    /// # Example
    ///
    /// ```no_run
    /// # use wasmtime::Caller;
    /// # struct MyState;
    /// # fn register(builder: &mut packr::HostLinkerBuilder<'_, MyState>) -> Result<(), packr::LinkerError> {
    /// builder.interface("theater:simple/runtime")?
    ///     .func_raw("log", |_caller: Caller<'_, MyState>, ptr: i32, len: i32| {
    ///         println!("{len} bytes at {ptr}");
    ///     })?;
    /// # Ok(())
    /// # }
    /// ```
    pub fn interface(&mut self, name: &str) -> Result<InterfaceBuilder<'_, 'a, T>, LinkerError> {
        let error_handler = self.error_handler.clone();
        let interceptor = self.interceptor.clone();
        let memory = self.memory;
        Ok(InterfaceBuilder {
            linker: self,
            module_name: name.to_string(),
            error_handler,
            interceptor,
            memory,
        })
    }

    /// Start defining an interface from an `InterfaceImpl`, returning the interface hash.
    ///
    /// This method combines interface declaration with registration:
    /// - The `InterfaceImpl` declares the interface structure and computes its hash
    /// - The returned `InterfaceBuilder` is used to register the actual function implementations
    ///
    /// # Example
    ///
    /// ```no_run
    /// # use packr::InterfaceImpl;
    /// # struct MyState;
    /// # fn register(builder: &mut packr::HostLinkerBuilder<'_, MyState>) -> Result<(), packr::LinkerError> {
    /// // Declare interface structure (for hashing)
    /// let interface = InterfaceImpl::new("theater:simple/runtime")
    ///     .func("log", |_msg: String| {})
    ///     .func("add", |_a: i32, _b: i32| -> i32 { 0 });
    ///
    /// // Register implementations and get the hash
    /// let (mut iface, hash) = builder.interface_from_impl(&interface)?;
    /// iface
    ///     .func_typed("log", |_ctx, msg: String| println!("{msg}"))?
    ///     .func_typed("add", |_ctx, (a, b): (i32, i32)| a + b)?;
    ///
    /// // Use hash for compatibility checking
    /// println!("Interface hash: {hash}");
    /// # Ok(())
    /// # }
    /// ```
    pub fn interface_from_impl(
        &mut self,
        interface: &InterfaceImpl,
    ) -> Result<(InterfaceBuilder<'_, 'a, T>, TypeHash), LinkerError> {
        let hash = interface.hash();
        let builder = self.interface(interface.name())?;
        Ok((builder, hash))
    }

    /// Register a provider's functions.
    ///
    /// Providers implement `HostFunctionProvider` and can register
    /// multiple interfaces and functions.
    pub fn register_provider<P: HostFunctionProvider<T>>(
        &mut self,
        provider: &P,
    ) -> Result<&mut Self, LinkerError> {
        provider.register(self)?;
        Ok(self)
    }

    /// Get the underlying wasmtime Linker for advanced operations
    pub fn inner(&mut self) -> &mut Linker<T> {
        self.linker
    }

    /// Get the engine reference
    pub fn engine(&self) -> &Engine {
        self.engine
    }
}

/// Builder for registering functions within a specific interface/namespace.
pub struct InterfaceBuilder<'a, 'b, T> {
    linker: &'a mut HostLinkerBuilder<'b, T>,
    module_name: String,
    error_handler: Option<ErrorHandler>,
    interceptor: Option<Arc<dyn CallInterceptor>>,
    memory: Option<Memory>,
}

/// Resolve the guest memory for a host-function call: the host-owned handle if
/// present (PIC packs don't export memory), else the caller's exported one.
fn resolve_caller_memory<T>(
    caller: &mut Caller<'_, T>,
    provided: Option<Memory>,
) -> Option<Memory> {
    provided.or_else(|| caller.get_export("memory").and_then(|e| e.into_memory()))
}

/// Hand a `Value` back to the guest: encode it into the reserved host-return
/// buffer and write (ptr, len) into the caller's result slots. The buffer sits
/// at a fixed low offset that is safe for both legacy modules (their reserved
/// I/O region) and PIC packs (the guard region *below* the pack's
/// `__memory_base`, so it can't corrupt pack or allocator state). Host calls
/// are sequential — the guest reads each result before its next host call — so
/// one buffer suffices. Bounded by `OUTPUT_BUFFER_CAPACITY`.
///
/// A fixed buffer (rather than a guest `__pack_alloc` call) is required because
/// a *sync* host function cannot call a guest export in an async store.
fn write_host_output<T>(
    caller: &mut Caller<'_, T>,
    memory: Option<Memory>,
    out_ptr_ptr: i32,
    out_len_ptr: i32,
    value: &Value,
) -> Result<(), HostFunctionErrorKind> {
    let bytes = encode(value).map_err(|e| HostFunctionErrorKind::Encode(e.to_string()))?;
    let memory = resolve_caller_memory(caller, memory)
        .ok_or_else(|| HostFunctionErrorKind::MemoryWrite("no guest memory available".into()))?;
    if bytes.len() > OUTPUT_BUFFER_CAPACITY {
        return Err(HostFunctionErrorKind::MemoryWrite(format!(
            "host return {} bytes exceeds capacity {}",
            bytes.len(),
            OUTPUT_BUFFER_CAPACITY
        )));
    }
    let data_ptr = (OUTPUT_BUFFER_OFFSET + 8) as i32;
    memory
        .write(&mut *caller, data_ptr as usize, &bytes)
        .map_err(|e| HostFunctionErrorKind::MemoryWrite(e.to_string()))?;
    memory
        .write(&mut *caller, out_ptr_ptr as usize, &data_ptr.to_le_bytes())
        .map_err(|e| HostFunctionErrorKind::MemoryWrite(e.to_string()))?;
    memory
        .write(
            &mut *caller,
            out_len_ptr as usize,
            &(bytes.len() as i32).to_le_bytes(),
        )
        .map_err(|e| HostFunctionErrorKind::MemoryWrite(e.to_string()))?;
    Ok(())
}

/// Async variant of [`write_host_output`]: guest-allocates the return buffer by
/// awaiting the guest's `__pack_alloc`, so it is UNBOUNDED. theater's large
/// returns (get-chain, wat-to-wasm, store.get, message-server responses) all go
/// here — they are registered as async host functions, which can re-enter the
/// guest in an async store to allocate.
///
/// Returns `Ok(true)` when the buffer was guest-allocated (the guest owns it and
/// MUST free it via `__pack_free` after decoding), or `Ok(false)` when it fell
/// back to the fixed, host-owned scratch buffer (the guest must NOT free it).
/// The caller relays this ownership bit to the guest through the import status
/// code so `__import_impl` frees exactly the buffers it owns.
async fn write_host_output_async<T: Send>(
    caller: &mut Caller<'_, T>,
    memory: Option<Memory>,
    out_ptr_ptr: i32,
    out_len_ptr: i32,
    value: &Value,
) -> Result<bool, HostFunctionErrorKind> {
    let bytes = encode(value).map_err(|e| HostFunctionErrorKind::Encode(e.to_string()))?;
    let memory = resolve_caller_memory(caller, memory)
        .ok_or_else(|| HostFunctionErrorKind::MemoryWrite("no guest memory available".into()))?;
    // Prefer guest allocation (unbounded — theater's large returns). Fall back
    // to the fixed reserved buffer for legacy modules that don't export
    // `__pack_alloc` (bounded by OUTPUT_BUFFER_CAPACITY).
    let (data_ptr, guest_allocated) = match caller
        .get_export("__pack_alloc")
        .and_then(|e| e.into_func())
    {
        Some(f) => {
            let typed = f
                .typed::<i32, i32>(&*caller)
                .map_err(|e| HostFunctionErrorKind::MemoryWrite(e.to_string()))?;
            let ptr = typed
                .call_async(&mut *caller, bytes.len() as i32)
                .await
                .map_err(|e| HostFunctionErrorKind::MemoryWrite(e.to_string()))?;
            (ptr, true)
        }
        None => {
            if bytes.len() > OUTPUT_BUFFER_CAPACITY {
                return Err(HostFunctionErrorKind::MemoryWrite(format!(
                    "host return {} bytes exceeds capacity {}",
                    bytes.len(),
                    OUTPUT_BUFFER_CAPACITY
                )));
            }
            ((OUTPUT_BUFFER_OFFSET + 8) as i32, false)
        }
    };
    memory
        .write(&mut *caller, data_ptr as usize, &bytes)
        .map_err(|e| HostFunctionErrorKind::MemoryWrite(e.to_string()))?;
    memory
        .write(&mut *caller, out_ptr_ptr as usize, &data_ptr.to_le_bytes())
        .map_err(|e| HostFunctionErrorKind::MemoryWrite(e.to_string()))?;
    memory
        .write(
            &mut *caller,
            out_len_ptr as usize,
            &(bytes.len() as i32).to_le_bytes(),
        )
        .map_err(|e| HostFunctionErrorKind::MemoryWrite(e.to_string()))?;
    Ok(guest_allocated)
}

impl<T: 'static> InterfaceBuilder<'_, '_, T> {
    /// Register a raw host function with direct WASM-level parameters.
    ///
    /// Use this for functions that need direct memory access or don't
    /// use the Graph ABI (like allocators).
    ///
    /// # Example
    ///
    /// ```no_run
    /// # use std::sync::Mutex;
    /// # use wasmtime::Caller;
    /// struct MyState {
    ///     alloc_offset: Mutex<usize>,
    /// }
    ///
    /// # fn register(interface: &mut packr::InterfaceBuilder<'_, '_, MyState>) -> Result<(), packr::LinkerError> {
    /// interface.func_raw("alloc", |caller: Caller<'_, MyState>, size: i32| -> i32 {
    ///     let mut offset = caller.data().alloc_offset.lock().unwrap();
    ///     let ptr = *offset;
    ///     *offset += size as usize;
    ///     ptr as i32
    /// })?;
    /// # Ok(())
    /// # }
    /// ```
    pub fn func_raw<Params, Results>(
        &mut self,
        name: &str,
        func: impl wasmtime::IntoFunc<T, Params, Results>,
    ) -> Result<&mut Self, LinkerError> {
        self.linker
            .linker
            .func_wrap(&self.module_name, name, func)
            .map_err(|e| LinkerError::FunctionRegistration(e.to_string()))?;
        Ok(self)
    }

    /// Register a typed host function with automatic Graph ABI encode/decode.
    ///
    /// The parameter type `P` must implement `TryFrom<Value>` and the return
    /// type `R` must implement `Into<Value>`. Use `#[derive(GraphValue)]` to
    /// automatically implement these traits.
    ///
    /// The WASM function signature is `(in_ptr, in_len, out_ptr_ptr, out_len_ptr) -> status`:
    /// - Input: in_ptr/in_len point to Graph ABI encoded input value
    /// - Output: host writes data to OUTPUT_BUFFER_OFFSET, then writes ptr/len to the provided slots
    /// - Returns 0 on success, -1 on error
    ///
    /// Errors during decode/encode are logged via the error handler (see
    /// `HostLinkerBuilder::on_error`). On error, returns -1.
    ///
    /// # Example
    ///
    /// ```no_run
    /// use packr::Ctx;
    /// use packr_abi::GraphValue;
    /// # struct MyState;
    ///
    /// #[derive(GraphValue)]
    /// struct Point { x: i64, y: i64 }
    ///
    /// # fn register(interface: &mut packr::InterfaceBuilder<'_, '_, MyState>) -> Result<(), packr::LinkerError> {
    /// interface.func_typed("translate", |_ctx: &mut Ctx<'_, MyState>, point: Point| {
    ///     Point { x: point.x + 10, y: point.y + 10 }
    /// })?;
    /// # Ok(())
    /// # }
    /// ```
    pub fn func_typed<P, R, F>(&mut self, name: &str, func: F) -> Result<&mut Self, LinkerError>
    where
        P: TryFrom<Value> + 'static,
        <P as TryFrom<Value>>::Error: std::fmt::Debug,
        R: Into<Value> + 'static,
        F: Fn(&mut Ctx<'_, T>, P) -> R + Send + Sync + 'static,
    {
        let func = Arc::new(func);
        let error_handler = self.error_handler.clone();
        let interceptor = self.interceptor.clone();
        let interface_name = self.module_name.clone();
        let func_name = name.to_string();
        let memory = self.memory;

        self.linker
            .linker
            .func_wrap(
                &self.module_name,
                name,
                move |caller: Caller<'_, T>,
                      in_ptr: i32,
                      in_len: i32,
                      out_ptr_ptr: i32,
                      out_len_ptr: i32|
                      -> i32 {
                    let func = func.clone();
                    let error_handler = error_handler.clone();
                    let interceptor = interceptor.clone();
                    let interface_name = interface_name.clone();
                    let func_name = func_name.clone();

                    // Helper to report errors
                    let report = |kind: HostFunctionErrorKind| {
                        let error = HostFunctionError {
                            interface: interface_name.clone(),
                            function: func_name.clone(),
                            kind,
                        };
                        if let Some(handler) = &error_handler {
                            handler(&error);
                        } else {
                            default_error_handler(&error);
                        }
                    };

                    // Encode a Value and hand it back to the guest. PIC-safe:
                    // guest-allocated buffer, no fixed output-buffer offset.
                    let write_output = |ctx: &mut Ctx<'_, T>, value: &Value| -> i32 {
                        match write_host_output(
                            &mut ctx.caller,
                            memory,
                            out_ptr_ptr,
                            out_len_ptr,
                            value,
                        ) {
                            Ok(()) => 0,
                            Err(kind) => {
                                report(kind);
                                -1
                            }
                        }
                    };

                    // Create context - we keep ownership throughout
                    let mut ctx = Ctx::new_with_memory(caller, memory);

                    // Read and decode input
                    let input_value = match ctx.read_value(in_ptr, in_len) {
                        Ok(v) => v,
                        Err(e) => {
                            report(HostFunctionErrorKind::Decode(e.to_string()));
                            return -1;
                        }
                    };

                    // Check interceptor for short-circuit (replay)
                    if let Some(ref interceptor) = interceptor {
                        if let Some(recorded_output) = block_on_interceptor(
                            interceptor.before_import(&interface_name, &func_name, &input_value),
                        ) {
                            block_on_interceptor(interceptor.after_import(
                                &interface_name,
                                &func_name,
                                &input_value,
                                &recorded_output,
                            ));
                            return write_output(&mut ctx, &recorded_output);
                        }
                    }

                    // Clone input_value for after_import notification if interceptor exists
                    let input_value_for_interceptor =
                        interceptor.as_ref().map(|_| input_value.clone());

                    // Convert to user type
                    let input: P = match P::try_from(input_value) {
                        Ok(p) => p,
                        Err(e) => {
                            report(HostFunctionErrorKind::TypeConversion(format!("{:?}", e)));
                            return -1;
                        }
                    };

                    // Call user function
                    let output: R = func(&mut ctx, input);

                    // Convert result to Value and encode
                    let output_value: Value = output.into();

                    // Notify interceptor of completed call
                    if let Some(ref interceptor) = interceptor {
                        if let Some(ref iv) = input_value_for_interceptor {
                            block_on_interceptor(interceptor.after_import(
                                &interface_name,
                                &func_name,
                                iv,
                                &output_value,
                            ));
                        }
                    }

                    write_output(&mut ctx, &output_value)
                },
            )
            .map_err(|e| LinkerError::FunctionRegistration(e.to_string()))?;

        Ok(self)
    }

    /// Register a typed host function that returns a Result.
    ///
    /// Both the success and error types must implement `Into<Value>`.
    /// The result is encoded as a Pact result type:
    /// - `Ok(value)` → `Variant { tag: 0, payload: Some(value) }`
    /// - `Err(error)` → `Variant { tag: 1, payload: Some(error) }`
    ///
    /// The WASM function signature is `(in_ptr, in_len, out_ptr_ptr, out_len_ptr) -> status`.
    /// On decode/encode errors, returns -1.
    ///
    /// # Example
    ///
    /// ```no_run
    /// # struct MyState;
    /// # fn register(interface: &mut packr::InterfaceBuilder<'_, '_, MyState>) -> Result<(), packr::LinkerError> {
    /// interface.func_typed_result("parse", |_ctx, input: String| -> Result<i64, String> {
    ///     input.parse::<i64>().map_err(|e| e.to_string())
    /// })?;
    /// # Ok(())
    /// # }
    /// ```
    pub fn func_typed_result<P, R, E, F>(
        &mut self,
        name: &str,
        func: F,
    ) -> Result<&mut Self, LinkerError>
    where
        P: TryFrom<Value> + 'static,
        <P as TryFrom<Value>>::Error: std::fmt::Debug,
        R: PackType + 'static,
        E: PackType + 'static,
        F: Fn(&mut Ctx<'_, T>, P) -> Result<R, E> + Send + Sync + 'static,
    {
        let func = Arc::new(func);
        let error_handler = self.error_handler.clone();
        let interceptor = self.interceptor.clone();
        let interface_name = self.module_name.clone();
        let func_name = name.to_string();
        let memory = self.memory;

        self.linker
            .linker
            .func_wrap(
                &self.module_name,
                name,
                move |caller: Caller<'_, T>,
                      in_ptr: i32,
                      in_len: i32,
                      out_ptr_ptr: i32,
                      out_len_ptr: i32|
                      -> i32 {
                    let func = func.clone();
                    let error_handler = error_handler.clone();
                    let interceptor = interceptor.clone();
                    let interface_name = interface_name.clone();
                    let func_name = func_name.clone();

                    // Helper to report errors
                    let report = |kind: HostFunctionErrorKind| {
                        let error = HostFunctionError {
                            interface: interface_name.clone(),
                            function: func_name.clone(),
                            kind,
                        };
                        if let Some(handler) = &error_handler {
                            handler(&error);
                        } else {
                            default_error_handler(&error);
                        }
                    };

                    // Encode a Value and hand it back to the guest. PIC-safe:
                    // guest-allocated buffer, no fixed output-buffer offset.
                    let write_output = |ctx: &mut Ctx<'_, T>, value: &Value| -> i32 {
                        match write_host_output(
                            &mut ctx.caller,
                            memory,
                            out_ptr_ptr,
                            out_len_ptr,
                            value,
                        ) {
                            Ok(()) => 0,
                            Err(kind) => {
                                report(kind);
                                -1
                            }
                        }
                    };

                    let mut ctx = Ctx::new_with_memory(caller, memory);

                    // Read and decode input
                    let input_value = match ctx.read_value(in_ptr, in_len) {
                        Ok(v) => v,
                        Err(e) => {
                            report(HostFunctionErrorKind::Decode(e.to_string()));
                            return -1;
                        }
                    };

                    // Check interceptor for short-circuit (replay)
                    if let Some(ref interceptor) = interceptor {
                        if let Some(recorded_output) = block_on_interceptor(
                            interceptor.before_import(&interface_name, &func_name, &input_value),
                        ) {
                            block_on_interceptor(interceptor.after_import(
                                &interface_name,
                                &func_name,
                                &input_value,
                                &recorded_output,
                            ));
                            return write_output(&mut ctx, &recorded_output);
                        }
                    }

                    // Clone input_value for after_import notification if interceptor exists
                    let input_value_for_interceptor =
                        interceptor.as_ref().map(|_| input_value.clone());

                    // Convert to user type
                    let input: P = match P::try_from(input_value) {
                        Ok(p) => p,
                        Err(e) => {
                            report(HostFunctionErrorKind::TypeConversion(format!("{:?}", e)));
                            return -1;
                        }
                    };

                    // Call user function
                    let result = func(&mut ctx, input);

                    // Encode result as Pact result type
                    // Use PackType::value_type() to get correct types for both variants
                    let output_value: Value = match result {
                        Ok(value) => Value::Result {
                            ok_type: R::value_type(),
                            err_type: E::value_type(),
                            value: Ok(Box::new(value.into())),
                        },
                        Err(error) => Value::Result {
                            ok_type: R::value_type(),
                            err_type: E::value_type(),
                            value: Err(Box::new(error.into())),
                        },
                    };

                    // Notify interceptor of completed call
                    if let Some(ref interceptor) = interceptor {
                        if let Some(ref iv) = input_value_for_interceptor {
                            block_on_interceptor(interceptor.after_import(
                                &interface_name,
                                &func_name,
                                iv,
                                &output_value,
                            ));
                        }
                    }

                    write_output(&mut ctx, &output_value)
                },
            )
            .map_err(|e| LinkerError::FunctionRegistration(e.to_string()))?;

        Ok(self)
    }

    /// Get the module/interface name
    pub fn name(&self) -> &str {
        &self.module_name
    }
}

// ============================================================================
// Async Host Functions (require T: Send)
// ============================================================================

impl<T: Send + Clone + 'static> InterfaceBuilder<'_, '_, T> {
    /// Register an async host function with automatic Graph ABI encode/decode.
    ///
    /// The closure receives an `AsyncCtx` containing a cloned copy of the store
    /// state, plus the decoded input parameter. The state is cloned before
    /// entering the async block to avoid lifetime issues.
    ///
    /// **Important**: This requires an async-enabled runtime (`AsyncRuntime`).
    ///
    /// The WASM function signature is `(in_ptr, in_len, out_ptr_ptr, out_len_ptr) -> status`.
    /// On decode/encode errors, returns -1.
    ///
    /// # Example
    ///
    /// ```no_run
    /// use packr::AsyncCtx;
    ///
    /// # async fn fetch_url(url: &str) -> String { url.to_string() }
    /// #[derive(Clone)]
    /// struct MyState { base_url: String }
    ///
    /// # fn register(builder: &mut packr::HostLinkerBuilder<'_, MyState>) -> Result<(), packr::LinkerError> {
    /// builder.interface("theater:runtime")?
    ///     .func_async("fetch", |ctx: AsyncCtx<MyState>, url: String| async move {
    ///         // Access state through ctx.data()
    ///         fetch_url(&format!("{}/{}", ctx.data().base_url, url)).await
    ///     })?;
    /// # Ok(())
    /// # }
    /// ```
    pub fn func_async<P, R, F, Fut>(
        &mut self,
        name: &str,
        func: F,
    ) -> Result<&mut Self, LinkerError>
    where
        P: TryFrom<Value> + Send + 'static,
        <P as TryFrom<Value>>::Error: std::fmt::Debug,
        R: Into<Value> + Send + 'static,
        F: Fn(AsyncCtx<T>, P) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = R> + Send + 'static,
    {
        let func = Arc::new(func);
        let error_handler = self.error_handler.clone();
        let interceptor = self.interceptor.clone();
        let interface_name = self.module_name.clone();
        let func_name = name.to_string();
        let memory = self.memory;

        self.linker
            .linker
            .func_wrap_async(
                &self.module_name,
                name,
                move |mut caller: Caller<'_, T>,
                      (in_ptr, in_len, out_ptr_ptr, out_len_ptr): (i32, i32, i32, i32)| {
                    let func = func.clone();
                    let error_handler = error_handler.clone();
                    let interceptor = interceptor.clone();
                    let interface_name = interface_name.clone();
                    let func_name = func_name.clone();

                    // Clone state before entering async block
                    let state = caller.data().clone();

                    Box::new(async move {
                        // Helper to report errors
                        let report = |kind: HostFunctionErrorKind| {
                            let error = HostFunctionError {
                                interface: interface_name.clone(),
                                function: func_name.clone(),
                                kind,
                            };
                            if let Some(handler) = &error_handler {
                                handler(&error);
                            } else {
                                default_error_handler(&error);
                            }
                        };

                        // Read + decode input from the shared guest memory.
                        let mem = match resolve_caller_memory(&mut caller, memory) {
                            Some(m) => m,
                            None => {
                                report(HostFunctionErrorKind::MemoryRead(
                                    "no guest memory available".to_string(),
                                ));
                                return -1;
                            }
                        };

                        let mut buffer = vec![0u8; in_len as usize];
                        if let Err(e) = mem.read(&caller, in_ptr as usize, &mut buffer) {
                            report(HostFunctionErrorKind::MemoryRead(e.to_string()));
                            return -1;
                        }

                        // Decode input
                        let input_value = match decode(&buffer) {
                            Ok(v) => v,
                            Err(e) => {
                                report(HostFunctionErrorKind::Decode(e.to_string()));
                                return -1;
                            }
                        };

                        // Check interceptor for short-circuit (replay)
                        if let Some(ref interceptor) = interceptor {
                            if let Some(recorded_output) = interceptor.before_import(&interface_name, &func_name, &input_value).await {
                                interceptor.after_import(&interface_name, &func_name, &input_value, &recorded_output).await;
                                // Hand the recorded output back to the guest.
                                match write_host_output_async(
                                    &mut caller,
                                    memory,
                                    out_ptr_ptr,
                                    out_len_ptr,
                                    &recorded_output,
                                )
                                .await
                                {
                                    // 1 = guest owns the buffer (must free after
                                    // decode), 0 = host-owned fixed scratch.
                                    Ok(guest_owned) => return i32::from(guest_owned),
                                    Err(kind) => {
                                        report(kind);
                                        return -1;
                                    }
                                }
                            }
                        }

                        // Clone input_value for after_import notification if interceptor exists
                        let input_value_for_interceptor = interceptor.as_ref().map(|_| input_value.clone());

                        let input: P = match P::try_from(input_value) {
                            Ok(p) => p,
                            Err(e) => {
                                report(HostFunctionErrorKind::TypeConversion(format!("{:?}", e)));
                                return -1;
                            }
                        };

                        // Create async context with cloned state
                        let ctx = AsyncCtx::new(state);

                        // Call async function
                        let output: R = func(ctx, input).await;

                        // Encode output
                        let output_value: Value = output.into();

                        // Notify interceptor of completed call
                        if let Some(ref interceptor) = interceptor {
                            if let Some(ref iv) = input_value_for_interceptor {
                                interceptor.after_import(&interface_name, &func_name, iv, &output_value).await;
                            }
                        }

                        // Encode + hand the output back to the guest (PIC-safe).
                        match write_host_output_async(
                            &mut caller,
                            memory,
                            out_ptr_ptr,
                            out_len_ptr,
                            &output_value,
                        )
                        .await
                        {
                            // 1 = guest owns the buffer (must free after decode),
                            // 0 = host-owned fixed scratch.
                            Ok(guest_owned) => i32::from(guest_owned),
                            Err(kind) => {
                                report(kind);
                                -1
                            }
                        }
                    })
                },
            )
            .map_err(|e| LinkerError::FunctionRegistration(e.to_string()))?;

        Ok(self)
    }

    /// Register an async host function that returns a Result.
    ///
    /// Both success and error types are encoded as Pact result variants.
    /// The `AsyncCtx` contains a cloned copy of the store state.
    ///
    /// The WASM function signature is `(in_ptr, in_len, out_ptr_ptr, out_len_ptr) -> status`.
    /// On decode/encode errors, returns -1.
    ///
    /// # Example
    ///
    /// ```no_run
    /// use packr::AsyncCtx;
    ///
    /// # async fn fetch_url(url: &str) -> std::io::Result<String> { Ok(url.to_string()) }
    /// #[derive(Clone)]
    /// struct MyState { base_url: String }
    ///
    /// # fn register(builder: &mut packr::HostLinkerBuilder<'_, MyState>) -> Result<(), packr::LinkerError> {
    /// builder.interface("theater:runtime")?
    ///     .func_async_result("fetch", |ctx: AsyncCtx<MyState>, url: String| async move {
    ///         let url = format!("{}/{}", ctx.data().base_url, url);
    ///         fetch_url(&url).await.map_err(|e| e.to_string())
    ///     })?;
    /// # Ok(())
    /// # }
    /// ```
    pub fn func_async_result<P, R, E, F, Fut>(
        &mut self,
        name: &str,
        func: F,
    ) -> Result<&mut Self, LinkerError>
    where
        P: TryFrom<Value> + Send + 'static,
        <P as TryFrom<Value>>::Error: std::fmt::Debug,
        R: PackType + Send + 'static,
        E: PackType + Send + 'static,
        F: Fn(AsyncCtx<T>, P) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<R, E>> + Send + 'static,
    {
        let func = Arc::new(func);
        let error_handler = self.error_handler.clone();
        let interceptor = self.interceptor.clone();
        let interface_name = self.module_name.clone();
        let func_name = name.to_string();
        let memory = self.memory;

        self.linker
            .linker
            .func_wrap_async(
                &self.module_name,
                name,
                move |mut caller: Caller<'_, T>,
                      (in_ptr, in_len, out_ptr_ptr, out_len_ptr): (i32, i32, i32, i32)| {
                    let func = func.clone();
                    let error_handler = error_handler.clone();
                    let interceptor = interceptor.clone();
                    let interface_name = interface_name.clone();
                    let func_name = func_name.clone();

                    // Clone state before entering async block
                    let state = caller.data().clone();

                    Box::new(async move {
                        // Helper to report errors
                        let report = |kind: HostFunctionErrorKind| {
                            let error = HostFunctionError {
                                interface: interface_name.clone(),
                                function: func_name.clone(),
                                kind,
                            };
                            if let Some(handler) = &error_handler {
                                handler(&error);
                            } else {
                                default_error_handler(&error);
                            }
                        };

                        // Read + decode input from the shared guest memory.
                        let mem = match resolve_caller_memory(&mut caller, memory) {
                            Some(m) => m,
                            None => {
                                report(HostFunctionErrorKind::MemoryRead(
                                    "no guest memory available".to_string(),
                                ));
                                return -1;
                            }
                        };

                        let mut buffer = vec![0u8; in_len as usize];
                        if let Err(e) = mem.read(&caller, in_ptr as usize, &mut buffer) {
                            report(HostFunctionErrorKind::MemoryRead(e.to_string()));
                            return -1;
                        }

                        // Decode input
                        let input_value = match decode(&buffer) {
                            Ok(v) => v,
                            Err(e) => {
                                report(HostFunctionErrorKind::Decode(e.to_string()));
                                return -1;
                            }
                        };

                        // Check interceptor for short-circuit (replay)
                        if let Some(ref interceptor) = interceptor {
                            if let Some(recorded_output) = interceptor.before_import(&interface_name, &func_name, &input_value).await {
                                interceptor.after_import(&interface_name, &func_name, &input_value, &recorded_output).await;
                                // Hand the recorded output back to the guest.
                                match write_host_output_async(
                                    &mut caller,
                                    memory,
                                    out_ptr_ptr,
                                    out_len_ptr,
                                    &recorded_output,
                                )
                                .await
                                {
                                    // 1 = guest owns the buffer (must free after
                                    // decode), 0 = host-owned fixed scratch.
                                    Ok(guest_owned) => return i32::from(guest_owned),
                                    Err(kind) => {
                                        report(kind);
                                        return -1;
                                    }
                                }
                            }
                        }

                        // Clone input_value for after_import notification if interceptor exists
                        let input_value_for_interceptor = interceptor.as_ref().map(|_| input_value.clone());

                        let input: P = match P::try_from(input_value) {
                            Ok(p) => p,
                            Err(e) => {
                                report(HostFunctionErrorKind::TypeConversion(format!("{:?}", e)));
                                return -1;
                            }
                        };

                        // Create async context with cloned state
                        let ctx = AsyncCtx::new(state);

                        // Call async function
                        let result = func(ctx, input).await;

                        // Encode result as Pact result type
                        // Use PackType::value_type() to get correct types for both variants
                        let output_value: Value = match result {
                            Ok(value) => Value::Result {
                                ok_type: R::value_type(),
                                err_type: E::value_type(),
                                value: Ok(Box::new(value.into())),
                            },
                            Err(error) => Value::Result {
                                ok_type: R::value_type(),
                                err_type: E::value_type(),
                                value: Err(Box::new(error.into())),
                            },
                        };

                        // Notify interceptor of completed call
                        if let Some(ref interceptor) = interceptor {
                            if let Some(ref iv) = input_value_for_interceptor {
                                interceptor.after_import(&interface_name, &func_name, iv, &output_value).await;
                            }
                        }

                        // Encode + hand the output back to the guest (PIC-safe).
                        match write_host_output_async(
                            &mut caller,
                            memory,
                            out_ptr_ptr,
                            out_len_ptr,
                            &output_value,
                        )
                        .await
                        {
                            // 1 = guest owns the buffer (must free after decode),
                            // 0 = host-owned fixed scratch.
                            Ok(guest_owned) => i32::from(guest_owned),
                            Err(kind) => {
                                report(kind);
                                -1
                            }
                        }
                    })
                },
            )
            .map_err(|e| LinkerError::FunctionRegistration(e.to_string()))?;

        Ok(self)
    }
}

/// Async context for async host functions.
///
/// Provides access to a cloned copy of the store state for use in async
/// operations. Since async functions can't hold references across await
/// points, state is cloned before the async block.
///
/// # Example
///
/// ```no_run
/// use packr::{abi::Value, AsyncCtx};
///
/// # async fn process_with_config(_config: &str, input: Value) -> Value { input }
/// #[derive(Clone)]
/// struct MyState { config: String }
///
/// # fn register(builder: &mut packr::HostLinkerBuilder<'_, MyState>) -> Result<(), packr::LinkerError> {
/// builder.interface("theater:runtime")?
///     .func_async("process", |ctx: AsyncCtx<MyState>, input: Value| async move {
///         // The state is a clone, so it can be held across an await
///         process_with_config(&ctx.data().config, input).await
///     })?;
/// # Ok(())
/// # }
/// ```
pub struct AsyncCtx<T> {
    state: T,
}

impl<T> AsyncCtx<T> {
    /// Create a new async context with the given state.
    pub fn new(state: T) -> Self {
        Self { state }
    }

    /// Get a reference to the store state.
    pub fn data(&self) -> &T {
        &self.state
    }

    /// Get a mutable reference to the store state.
    ///
    /// Note: Changes to state in async contexts are isolated to this
    /// cloned copy and won't affect the original store state.
    pub fn data_mut(&mut self) -> &mut T {
        &mut self.state
    }

    /// Consume the context and return the owned state.
    pub fn into_inner(self) -> T {
        self.state
    }
}

/// Trait for types that provide host functions.
///
/// Implement this to create reusable sets of host functions that can
/// be registered with multiple instances.
///
/// # Example
///
/// ```
/// use packr::{HostFunctionProvider, HostLinkerBuilder, LinkerError};
/// # struct MyState;
///
/// struct LoggingProvider;
///
/// impl HostFunctionProvider<MyState> for LoggingProvider {
///     fn register(&self, builder: &mut HostLinkerBuilder<'_, MyState>) -> Result<(), LinkerError> {
///         builder.interface("logging")?
///             .func_typed("log", |_ctx, msg: String| println!("{msg}"))?;
///         Ok(())
///     }
/// }
/// ```
pub trait HostFunctionProvider<T> {
    /// Register this provider's functions with the linker builder.
    fn register(&self, builder: &mut HostLinkerBuilder<'_, T>) -> Result<(), LinkerError>;
}

// ============================================================================
// Default Host Provider (backward compatibility)
// ============================================================================

use crate::runtime::HostState;

/// Default host function provider for backward compatibility.
///
/// Provides the "host" module with:
/// - `log(ptr, len)` - Log a string message
/// - `alloc(size) -> ptr` - Bump allocate memory
///
/// This provider is used internally by `instantiate_with_imports()` to maintain
/// compatibility with existing code.
pub struct DefaultHostProvider;

impl HostFunctionProvider<HostState> for DefaultHostProvider {
    fn register(&self, builder: &mut HostLinkerBuilder<'_, HostState>) -> Result<(), LinkerError> {
        builder
            .interface("host")?
            .func_raw(
                "log",
                |mut caller: Caller<'_, HostState>, ptr: i32, len: i32| {
                    let memory = caller
                        .get_export("memory")
                        .and_then(|e| e.into_memory())
                        .expect("memory export");

                    let ptr = ptr as usize;
                    let len = len as usize;
                    let mut buffer = vec![0u8; len];
                    memory.read(&caller, ptr, &mut buffer).expect("read memory");

                    if let Ok(msg) = String::from_utf8(buffer) {
                        caller.data().log_messages.lock().unwrap().push(msg);
                    }
                },
            )?
            .func_raw("alloc", |caller: Caller<'_, HostState>, size: i32| -> i32 {
                let mut offset = caller.data().alloc_offset.lock().unwrap();
                let ptr = *offset;
                *offset += size as usize;
                // Align to 8 bytes
                *offset = (*offset + 7) & !7;
                ptr as i32
            })?;

        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_interface_builder_creation() {
        let engine = Engine::default();
        let mut linker = Linker::<()>::new(&engine);
        let mut builder = HostLinkerBuilder::new(&engine, &mut linker);

        // Should accept various interface name formats
        assert!(builder.interface("host").is_ok());
        assert!(builder.interface("theater:simple/runtime").is_ok());
        assert!(builder.interface("wasi:cli/args").is_ok());
    }

    #[test]
    fn test_func_raw_registration() -> Result<(), LinkerError> {
        let engine = Engine::default();
        let mut linker = Linker::<()>::new(&engine);
        let mut builder = HostLinkerBuilder::new(&engine, &mut linker);

        builder
            .interface("test")?
            .func_raw("add", |_caller: Caller<'_, ()>, a: i32, b: i32| a + b)?;

        Ok(())
    }

    struct TestProvider;

    impl HostFunctionProvider<()> for TestProvider {
        fn register(&self, builder: &mut HostLinkerBuilder<'_, ()>) -> Result<(), LinkerError> {
            builder
                .interface("test")?
                .func_raw("noop", |_: Caller<'_, ()>| {})?;
            Ok(())
        }
    }

    #[test]
    fn test_provider_registration() {
        let engine = Engine::default();
        let mut linker = Linker::<()>::new(&engine);
        let mut builder = HostLinkerBuilder::new(&engine, &mut linker);

        let result = builder.register_provider(&TestProvider);
        assert!(result.is_ok());
    }
}
