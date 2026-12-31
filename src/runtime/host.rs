//! Host Function Registration API
//!
//! Provides a flexible builder pattern for registering host functions with
//! namespaced interfaces, supporting both raw WASM-level access and typed
//! async functions with automatic Graph ABI encoding/decoding.
//!
//! # Example
//!
//! ```no_run
//! use packr::{AsyncCtx, AsyncRuntime};
//! use std::sync::{Arc, Mutex};
//! use wasmtime::Caller;
//!
//! #[derive(Clone)]
//! struct MyState {
//!     log: Arc<Mutex<Vec<String>>>,
//! }
//!
//! # async fn run(wasm_bytes: Vec<u8>) -> Result<(), Box<dyn std::error::Error>> {
//! let runtime = AsyncRuntime::new();
//! let module = runtime.load_module(&wasm_bytes)?;
//! let state = MyState { log: Default::default() };
//! let instance = module.instantiate_with_host_async(state, |builder| {
//!     builder.interface("theater:simple/runtime")?
//!         .func_async("log", |ctx: AsyncCtx<MyState>, msg: String| async move {
//!             ctx.data().log.lock().unwrap().push(msg);
//!         })?
//!         .func_raw("add", |_caller: Caller<'_, MyState>, a: i32, b: i32| -> i32 {
//!             a + b // plain wasm values, or direct memory access
//!         })?;
//!     Ok(())
//! }).await?;
//! # Ok(())
//! # }
//! ```

use crate::abi::{decode, encode, PackType, Value};
use crate::interface_impl::InterfaceImpl;
use crate::metadata::TypeHash;
use packr_core::CallInterceptor;
use std::future::Future;
use std::marker::PhantomData;
use std::sync::Arc;
use thiserror::Error;
use wasmtime::{Caller, Engine, Linker, Memory};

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
    /// # #[derive(Clone)]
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
    ///     .func_async("log", |_ctx, msg: String| async move { println!("{msg}") })?
    ///     .func_async("add", |_ctx, (a, b): (i32, i32)| async move { a + b })?;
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

/// Hand a `Value` back to the guest: encode it into a buffer from the guest's own
/// `__pack_alloc`, so it can be any size, and write (ptr, len) into the caller's
/// result slots. The guest owns the buffer, and frees it after decoding.
async fn write_host_output<T: Send>(
    caller: &mut Caller<'_, T>,
    memory: Option<Memory>,
    out_ptr_ptr: i32,
    out_len_ptr: i32,
    value: &Value,
) -> Result<(), HostFunctionErrorKind> {
    let bytes = encode(value).map_err(|e| HostFunctionErrorKind::Encode(e.to_string()))?;
    let write_error = |e: String| HostFunctionErrorKind::MemoryWrite(e);
    let memory = resolve_caller_memory(caller, memory)
        .ok_or_else(|| write_error("no guest memory available".into()))?;
    let alloc = caller
        .get_export("__pack_alloc")
        .and_then(|e| e.into_func())
        .ok_or_else(|| write_error("the guest exports no `__pack_alloc`".into()))?
        .typed::<i32, i32>(&*caller)
        .map_err(|e| write_error(e.to_string()))?;
    let data_ptr = alloc
        .call_async(&mut *caller, bytes.len() as i32)
        .await
        .map_err(|e| write_error(e.to_string()))?;
    let len = bytes.len() as i32;
    for (offset, data) in [
        (data_ptr, &bytes[..]),
        (out_ptr_ptr, &data_ptr.to_le_bytes()),
        (out_len_ptr, &len.to_le_bytes()),
    ] {
        memory
            .write(&mut *caller, offset as usize, data)
            .map_err(|e| write_error(e.to_string()))?;
    }
    Ok(())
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
    /// The result is in a buffer from the guest's `__pack_alloc`, which the guest
    /// frees, and the status is 1. On errors, it is -1.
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
                        let call = async {
                            // Read + decode input from the guest memory.
                            let mem = resolve_caller_memory(&mut caller, memory).ok_or_else(|| {
                                HostFunctionErrorKind::MemoryRead("no guest memory available".into())
                            })?;
                            let mut buffer = vec![0u8; in_len as usize];
                            mem.read(&caller, in_ptr as usize, &mut buffer)
                                .map_err(|e| HostFunctionErrorKind::MemoryRead(e.to_string()))?;
                            let input_value = decode(&buffer)
                                .map_err(|e| HostFunctionErrorKind::Decode(e.to_string()))?;

                            // An interceptor can give a recorded output instead (replay)
                            let recorded = match &interceptor {
                                Some(i) => i.before_import(&interface_name, &func_name, &input_value).await,
                                None => None,
                            };
                            let for_interceptor = interceptor.as_ref().map(|i| (i, input_value.clone()));
                            let output_value: Value = match recorded {
                                Some(recorded) => recorded,
                                None => {
                                    let input = P::try_from(input_value).map_err(|e| {
                                        HostFunctionErrorKind::TypeConversion(format!("{:?}", e))
                                    })?;
                                    func(AsyncCtx::new(state), input).await.into()
                                }
                            };
                            if let Some((i, input_value)) = for_interceptor {
                                i.after_import(&interface_name, &func_name, &input_value, &output_value).await;
                            }

                            write_host_output(&mut caller, memory, out_ptr_ptr, out_len_ptr, &output_value).await
                        };
                        match call.await {
                            // the guest owns the output buffer, and frees it
                            Ok(()) => 1,
                            Err(kind) => {
                                let error = HostFunctionError {
                                    interface: interface_name.clone(),
                                    function: func_name.clone(),
                                    kind,
                                };
                                match &error_handler {
                                    Some(handler) => handler(&error),
                                    None => default_error_handler(&error),
                                }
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
        self.func_async(name, move |ctx, input: P| {
            let result = func(ctx, input);
            async move {
                // PackType::value_type() gives the types of both variants, also of
                // the one we have no value for.
                Value::Result {
                    ok_type: R::value_type(),
                    err_type: E::value_type(),
                    value: match result.await {
                        Ok(value) => Ok(Box::new(value.into())),
                        Err(error) => Err(Box::new(error.into())),
                    },
                }
            }
        })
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
/// # #[derive(Clone)]
/// # struct MyState;
///
/// struct LoggingProvider;
///
/// impl HostFunctionProvider<MyState> for LoggingProvider {
///     fn register(&self, builder: &mut HostLinkerBuilder<'_, MyState>) -> Result<(), LinkerError> {
///         builder.interface("logging")?
///             .func_async("log", |_ctx, msg: String| async move { println!("{msg}") })?;
///         Ok(())
///     }
/// }
/// ```
pub trait HostFunctionProvider<T> {
    /// Register this provider's functions with the linker builder.
    fn register(&self, builder: &mut HostLinkerBuilder<'_, T>) -> Result<(), LinkerError>;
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
