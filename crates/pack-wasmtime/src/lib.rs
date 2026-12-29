//! # packr-wasmtime
//!
//! The native backend for [`packr_core`]: implements [`WasmEngine`] /
//! [`WasmInstance`] over `wasmtime`. This is the first concrete impl behind the
//! engine-axis traits (`docs/engine-axis.md`); the graph-ABI orchestration in
//! `packr-core` (e.g. [`packr_core::call_with_value`]) runs on top of it without
//! naming `wasmtime`.
//!
//! Covers both directions: the **execution cluster** (host → guest — compile,
//! instantiate, call exports, touch memory, epoch preemption) and the
//! **host-import cluster** (guest → host — [`WasmtimeHostCtx`] implements
//! `packr_core`'s `HostCallCtx`, so a guest's imported functions are satisfied
//! by capture-based [`HostImports`] and run through the shared
//! `dispatch_host_import` trampoline).

use std::sync::Arc;

use async_trait::async_trait;
use packr_core::backend::{EngineError, TrapKind, Val, WasmEngine, WasmInstance};
use packr_core::globals::{expose, Exposed, Global, GlobalValue};
use packr_core::host::{dispatch_host_import, HostCallCtx, HostImports};
use packr_core::CallInterceptor;
use wasmtime::{
    Caller, Config, Engine, Instance, Linker, Memory, Module, Store, Trap, WasmBacktrace,
};

/// The pending/resume async-ABI driver (model B) — see `docs/async-abi.md`.
pub mod model_b;
pub use model_b::call_resume;

/// A never-tripping epoch deadline. NOT `u64::MAX`: `set_epoch_deadline`
/// computes `current_epoch + delta`, which would overflow once the host's epoch
/// ticker has advanced. Mirrors `packr`'s `NO_EPOCH_DEADLINE`.
pub(crate) const NO_EPOCH_DEADLINE: u64 = u64::MAX / 2;

/// The error for a guest call that `wasmtime` ended, keeping the kind of trap.
pub(crate) fn call_error(name: &str, e: &wasmtime::Error) -> EngineError {
    EngineError::Call {
        name: name.to_string(),
        reason: reason(e),
        trap: e.downcast_ref::<Trap>().map(|trap| match trap {
            Trap::UnreachableCodeReached => TrapKind::Unreachable,
            Trap::Interrupt => TrapKind::Deadline,
            Trap::MemoryOutOfBounds => TrapKind::MemoryOutOfBounds,
            Trap::StackOverflow => TrapKind::StackOverflow,
            Trap::IntegerDivisionByZero => TrapKind::DivisionByZero,
            other => TrapKind::Other(other.to_string()),
        }),
    }
}

/// What `wasmtime` says went wrong, with the offsets in its backtrace those of the wasm
/// the host gave. What runs is a little longer: see [`expose`].
pub(crate) fn reason(e: &wasmtime::Error) -> String {
    let text = e.to_string();
    let frames = e.downcast_ref::<WasmBacktrace>().map(|b| b.frames());
    let frames = frames.unwrap_or_default();
    // A store runs one module, so every frame is in it.
    let shift = frames
        .first()
        .and_then(|frame| {
            let mut exports = frame.module().exports();
            exports.find_map(|export| Exposed::parse(export.name()))
        })
        .map_or(0, |global| global.shift);
    if shift == 0 {
        return text;
    }

    // One pass over the text: a stack overflow has hundreds of thousands of frames.
    let mut out = String::with_capacity(text.len());
    let mut rest = text.as_str();
    for (i, frame) in frames.iter().enumerate() {
        let Some(offset) = frame.module_offset() else {
            continue;
        };
        // As `WasmBacktrace` prints a frame.
        let line = |offset: usize| format!("  {i:>3}: {offset:#6x} - ");
        let printed = line(offset);
        let Some(at) = rest.find(&printed) else {
            break;
        };
        out.push_str(&rest[..at]);
        out.push_str(&line(offset.saturating_sub(shift)));
        rest = &rest[at + printed.len()..];
    }
    out + rest
}

/// The native wasm engine, backed by `wasmtime` with async + epoch support.
pub struct WasmtimeEngine {
    engine: Engine,
}

impl WasmtimeEngine {
    /// Create a new engine. Enables async support (fibers), multi-memory (for
    /// composed modules), and epoch interruption (the runaway-guest kill switch).
    pub fn new() -> Self {
        let mut config = Config::new();
        config.async_support(true);
        config.wasm_multi_memory(true);
        config.epoch_interruption(true);
        // An interpreter guest (Wisp) nests real wasm frames per level of
        // non-tail recursion; wasmtime's 512 KiB default allowed ~1,500 levels.
        // 8 MiB allows ~25,000. Measured (theater-repl, 10 sessions): resident
        // memory and speed unchanged, since fiber stack pages are touched only
        // as deep as a call actually goes.
        config.max_wasm_stack(8 << 20);
        config.async_stack_size(9 << 20); // must exceed max_wasm_stack, plus host frames
        let engine = Engine::new(&config).expect("valid wasmtime config");
        Self { engine }
    }

    /// The underlying `wasmtime::Engine` — e.g. for a host epoch ticker that
    /// calls `engine.increment_epoch()`.
    pub fn engine(&self) -> &Engine {
        &self.engine
    }
}

impl Default for WasmtimeEngine {
    fn default() -> Self {
        Self::new()
    }
}

impl WasmEngine for WasmtimeEngine {
    type Module = Module;
    type Instance = WasmtimeInstance;

    async fn compile(&self, bytes: &[u8]) -> Result<Module, EngineError> {
        let wasm = wat::parse_bytes(bytes).map_err(|e| EngineError::Compile(e.to_string()))?;
        Module::new(&self.engine, expose(&wasm)).map_err(|e| EngineError::Compile(e.to_string()))
    }

    async fn instantiate(
        &self,
        module: &Module,
        imports: HostImports,
    ) -> Result<WasmtimeInstance, EngineError> {
        let mut store = Store::new(&self.engine, ());
        // Epoch interruption is engine-wide; default to no deadline so the guest
        // never traps unless a caller arms it via `set_deadline`.
        store.set_epoch_deadline(NO_EPOCH_DEADLINE);

        let interceptor = imports.interceptor().cloned();

        let mut linker = Linker::new(&self.engine);
        register_default_alloc(&mut linker).map_err(|e| EngineError::Instantiate(e.to_string()))?;
        register_host_imports(&mut linker, &imports)?;

        let instance = linker
            .instantiate_async(&mut store, module)
            .await
            .map_err(|e| EngineError::Instantiate(reason(&e)))?;

        // Static-data init: PIC/self-contained modules use a start function
        // (run by wasmtime during instantiation); legacy modules may export
        // `__wasm_call_ctors`. Run it if present.
        if let Ok(ctors) = instance.get_typed_func::<(), ()>(&mut store, "__wasm_call_ctors") {
            ctors
                .call_async(&mut store, ())
                .await
                .map_err(|e| EngineError::Instantiate(reason(&e)))?;
        }

        // The guest's own exports, and the ones `expose` added to read its globals.
        let mut exports = Vec::new();
        let mut globals = Vec::new();
        for name in module.exports().map(|export| export.name()) {
            match Exposed::parse(name) {
                Some(global) => globals.push((name.to_string(), global)),
                None => exports.push(name.to_string()),
            }
        }

        let memory = instance.get_memory(&mut store, "memory");

        Ok(WasmtimeInstance {
            store,
            instance,
            memory,
            exports,
            globals,
            interceptor,
        })
    }
}

/// A live wasmtime instance. Store data is `()` — the capture-based host-import
/// model means host state lives in the host-fn closures, not a typed store.
pub struct WasmtimeInstance {
    store: Store<()>,
    instance: Instance,
    interceptor: Option<Arc<dyn CallInterceptor>>,
    /// The guest's exported "memory". `None` only for exotic modules with no
    /// exported memory (not yet supported by the execution-cluster path).
    memory: Option<Memory>,
    exports: Vec<String>,
    /// The exports that `expose` added, by name, in index order.
    globals: Vec<(String, Exposed)>,
}

impl WasmtimeInstance {
    fn memory(&self) -> Result<Memory, EngineError> {
        self.memory.ok_or(EngineError::NoMemory)
    }
}

impl WasmInstance for WasmtimeInstance {
    async fn call(&mut self, name: &str, args: &[Val]) -> Result<Vec<Val>, EngineError> {
        let func = self
            .instance
            .get_func(&mut self.store, name)
            .ok_or_else(|| EngineError::ExportNotFound(name.to_string()))?;

        let params: Vec<wasmtime::Val> = args
            .iter()
            .map(|v| match v {
                Val::I32(x) => wasmtime::Val::I32(*x),
                Val::I64(x) => wasmtime::Val::I64(*x),
            })
            .collect();

        let n_results = func.ty(&self.store).results().len();
        let mut results = vec![wasmtime::Val::I32(0); n_results];

        func.call_async(&mut self.store, &params, &mut results)
            .await
            .map_err(|e| call_error(name, &e))?;

        let mut out = Vec::with_capacity(results.len());
        for v in &results {
            out.push(match v {
                wasmtime::Val::I32(x) => Val::I32(*x),
                wasmtime::Val::I64(x) => Val::I64(*x),
                _ => {
                    return Err(EngineError::Other(format!(
                        "unexpected non-integer wasm result from '{name}'"
                    )))
                }
            });
        }
        Ok(out)
    }

    fn read_memory(&self, offset: usize, buf: &mut [u8]) -> Result<(), EngineError> {
        let mem = self.memory()?;
        mem.read(&self.store, offset, buf)
            .map_err(|_| EngineError::MemoryOutOfBounds {
                offset,
                len: buf.len(),
            })
    }

    fn write_memory(&mut self, offset: usize, data: &[u8]) -> Result<(), EngineError> {
        let mem = self.memory()?;
        let len = data.len();
        mem.write(&mut self.store, offset, data)
            .map_err(|_| EngineError::MemoryOutOfBounds { offset, len })
    }

    fn memory_size(&self) -> usize {
        self.memory.map(|m| m.data_size(&self.store)).unwrap_or(0)
    }

    fn grow_memory(&mut self, delta_pages: u64) -> Result<(), EngineError> {
        let mem = self.memory()?;
        mem.grow(&mut self.store, delta_pages)
            .map(|_| ())
            .map_err(|e| EngineError::Other(e.to_string()))
    }

    fn globals(&mut self) -> Result<Vec<Global>, EngineError> {
        let mut out = Vec::with_capacity(self.globals.len());
        for (export, exposed) in &self.globals {
            let global = self
                .instance
                .get_global(&mut self.store, export)
                .ok_or_else(|| EngineError::ExportNotFound(export.clone()))?;
            out.push(Global {
                index: exposed.index,
                name: exposed.name.clone(),
                mutable: exposed.mutable,
                value: match global.get(&mut self.store) {
                    wasmtime::Val::I32(x) => GlobalValue::I32(x),
                    wasmtime::Val::I64(x) => GlobalValue::I64(x),
                    wasmtime::Val::F32(bits) => GlobalValue::F32(f32::from_bits(bits)),
                    wasmtime::Val::F64(bits) => GlobalValue::F64(f64::from_bits(bits)),
                    _ => GlobalValue::Other(exposed.ty.clone()),
                },
            });
        }
        Ok(out)
    }

    fn has_export(&self, name: &str) -> bool {
        self.exports.iter().any(|n| n == name)
    }

    fn export_names(&self) -> Vec<String> {
        self.exports.clone()
    }

    fn set_deadline(&mut self, ticks_until_trap: u64) {
        self.store.set_epoch_deadline(ticks_until_trap);
    }

    fn interceptor(&self) -> Option<&Arc<dyn CallInterceptor>> {
        self.interceptor.as_ref()
    }
}

/// Register the default, per-instance `pack:alloc` provider on a linker.
///
/// A raw, non-intercepted `func_wrap` link (never routes through an interceptor
/// / chain log). Per-instance because the linker is built per instantiation, so
/// the captured bump offset is fresh — no cross-instance aliasing even with a
/// cached module.
///
/// This is the bump-allocator proof provider (no real free); self-contained
/// actors bundle their own in-wasm allocator and never use it, and it satisfies
/// legacy `pack:alloc`-importing modules for the execution-cluster bring-up.
pub(crate) fn register_default_alloc<T: 'static>(
    linker: &mut Linker<T>,
) -> Result<(), wasmtime::Error> {
    let next = std::sync::Arc::new(std::sync::Mutex::new(0usize));
    linker.func_wrap(
        "pack:alloc",
        "alloc",
        move |mut caller: Caller<'_, T>, size: i32, align: i32| -> i32 {
            let memory = match caller.get_export("memory").and_then(|e| e.into_memory()) {
                Some(m) => m,
                None => return 0,
            };
            let align = align.max(1) as usize;
            let size = size.max(0) as usize;
            let mut next = next.lock().unwrap();
            // Lazily anchor the heap above the module's static data.
            if *next == 0 {
                *next = memory.data_size(&caller);
            }
            let base = (*next + align - 1) & !(align - 1);
            let end = base + size;
            let cur = memory.data_size(&caller);
            if end > cur {
                let pages = ((end - cur + 0xffff) >> 16) as u64;
                if memory.grow(&mut caller, pages).is_err() {
                    return 0;
                }
            }
            *next = end;
            base as i32
        },
    )?;
    linker.func_wrap(
        "pack:alloc",
        "dealloc",
        move |_caller: Caller<'_, T>, _ptr: i32, _size: i32, _align: i32| {
            // Bump allocator: no-op.
        },
    )?;
    Ok(())
}

/// Register the capture-based [`HostImports`] on the linker. Each becomes a
/// `func_wrap_async` with the pack host-import signature
/// `(in_ptr, in_len, out_ptr_slot, out_len_slot) -> status`; it builds a
/// [`WasmtimeHostCtx`] over the live caller and runs the shared
/// `dispatch_host_import` trampoline — so the marshalling logic lives once, in
/// packr-core, not per backend.
fn register_host_imports(
    linker: &mut Linker<()>,
    imports: &HostImports,
) -> Result<(), EngineError> {
    let interceptor = imports.interceptor().cloned();
    for imp in imports.imports() {
        let func = imp.func.clone();
        let interceptor = interceptor.clone();
        let interface = imp.interface.clone();
        let function = imp.function.clone();
        linker
            .func_wrap_async(
                &imp.interface,
                &imp.function,
                move |mut caller: Caller<'_, ()>,
                      (in_ptr, in_len, out_ptr, out_len): (i32, i32, i32, i32)| {
                    let func = func.clone();
                    let interceptor = interceptor.clone();
                    let interface = interface.clone();
                    let function = function.clone();
                    Box::new(async move {
                        let mut ctx = WasmtimeHostCtx {
                            caller: &mut caller,
                        };
                        dispatch_host_import(
                            &mut ctx,
                            &func,
                            interceptor.as_ref(),
                            &interface,
                            &function,
                            in_ptr as u32,
                            in_len as u32,
                            out_ptr as u32,
                            out_len as u32,
                        )
                        .await
                    })
                },
            )
            .map_err(|e| EngineError::Instantiate(e.to_string()))?;
    }
    Ok(())
}

/// The per-call guest access `packr-core` needs while a host function runs:
/// read/write the caller's exported memory and re-enter the guest allocator via
/// `__pack_alloc` / `__pack_free`. This is the single backend-specific seam in
/// the guest → host path.
struct WasmtimeHostCtx<'a, 'c> {
    caller: &'a mut Caller<'c, ()>,
}

impl WasmtimeHostCtx<'_, '_> {
    fn memory(&mut self) -> Result<Memory, EngineError> {
        self.caller
            .get_export("memory")
            .and_then(|e| e.into_memory())
            .ok_or(EngineError::NoMemory)
    }
}

#[async_trait]
impl HostCallCtx for WasmtimeHostCtx<'_, '_> {
    fn read(&mut self, offset: usize, buf: &mut [u8]) -> Result<(), EngineError> {
        let mem = self.memory()?;
        mem.read(&*self.caller, offset, buf)
            .map_err(|_| EngineError::MemoryOutOfBounds {
                offset,
                len: buf.len(),
            })
    }

    fn write(&mut self, offset: usize, data: &[u8]) -> Result<(), EngineError> {
        let mem = self.memory()?;
        let len = data.len();
        mem.write(&mut *self.caller, offset, data)
            .map_err(|_| EngineError::MemoryOutOfBounds { offset, len })
    }

    async fn alloc(&mut self, size: usize) -> Result<usize, EngineError> {
        let f = self
            .caller
            .get_export("__pack_alloc")
            .and_then(|e| e.into_func())
            .ok_or_else(|| EngineError::ExportNotFound("__pack_alloc".to_string()))?;
        let mut results = [wasmtime::Val::I32(0)];
        f.call_async(
            &mut *self.caller,
            &[wasmtime::Val::I32(size as i32)],
            &mut results,
        )
        .await
        .map_err(|e| EngineError::Other(reason(&e)))?;
        match results[0] {
            wasmtime::Val::I32(p) if p != 0 => Ok(p as usize),
            _ => Err(EngineError::AllocFailed(size)),
        }
    }

    async fn free(&mut self, ptr: usize, size: usize) -> Result<(), EngineError> {
        if let Some(f) = self
            .caller
            .get_export("__pack_free")
            .and_then(|e| e.into_func())
        {
            f.call_async(
                &mut *self.caller,
                &[
                    wasmtime::Val::I32(ptr as i32),
                    wasmtime::Val::I32(size as i32),
                ],
                &mut [],
            )
            .await
            .map_err(|e| EngineError::Other(reason(&e)))?;
        }
        Ok(())
    }
}
