//! # packr-web
//!
//! The browser backend for [`packr_core`]: implements `WasmEngine` /
//! `WasmInstance` over the JS `WebAssembly` API via `js-sys` /
//! `wasm-bindgen-futures`. Same traits as `packr-wasmtime`, different substrate —
//! the graph-ABI orchestration in `packr-core` runs on top unchanged.
//!
//! Two ways to run an actor:
//!
//! - [`WebEngine`] / [`WebInstance`] — the **execution cluster** (host → guest) for
//!   self-contained actors: compile, instantiate, call exports, touch memory.
//!   `instantiate` rejects host imports for now.
//! - [`call_resume`] — an actor **with host imports**, sync or async, under the
//!   pending/resume async ABI (`docs/async-abi.md`). It needs no JSPI, but it
//!   instantiates afresh for each call, so no guest state carries over.
//!
//! The tests run in Node: `cargo test -p packr-web --target wasm32-unknown-unknown`
//! inside `nix develop`.

use std::sync::Arc;

use js_sys::{Array, Function, Object, Reflect, Uint8Array, WebAssembly};
use packr_core::backend::{EngineError, Val, WasmEngine, WasmInstance};
use packr_core::globals::{expose, Exposed, Global, GlobalValue};
use packr_core::host::HostImports;
use packr_core::CallInterceptor;
use wasm_bindgen::{JsCast, JsValue};
use wasm_bindgen_futures::JsFuture;

/// The pending/resume async-ABI driver (model B) for the browser — no JSPI.
pub mod model_b;
pub use model_b::call_resume;

fn jserr(ctx: &str, e: JsValue) -> EngineError {
    EngineError::Other(format!("{ctx}: {e:?}"))
}

/// The browser wasm engine (JS `WebAssembly`).
pub struct WebEngine;

impl WebEngine {
    pub fn new() -> Self {
        WebEngine
    }
}

impl Default for WebEngine {
    fn default() -> Self {
        Self::new()
    }
}

impl WasmEngine for WebEngine {
    type Module = WebAssembly::Module;
    type Instance = WebInstance;

    async fn compile(&self, bytes: &[u8]) -> Result<WebAssembly::Module, EngineError> {
        let bytes = expose(bytes);
        let arr = Uint8Array::new_with_length(bytes.len() as u32);
        arr.copy_from(&bytes);
        let module = JsFuture::from(WebAssembly::compile(&arr))
            .await
            .map_err(|e| jserr("compile", e))?;
        module
            .dyn_into::<WebAssembly::Module>()
            .map_err(|e| jserr("compile: result is not a Module", e))
    }

    async fn instantiate(
        &self,
        module: &WebAssembly::Module,
        imports: HostImports,
    ) -> Result<WebInstance, EngineError> {
        // Execution cluster: self-contained actors import nothing → empty import
        // object. Host imports / default pack:alloc need async wasm imports
        // (JSPI) and are the next slice.
        if !imports.imports().is_empty() {
            return Err(EngineError::Other(
                "packr-web: host imports not yet supported (needs JSPI)".to_string(),
            ));
        }

        let import_object = Object::new();
        let instance = JsFuture::from(WebAssembly::instantiate_module(module, &import_object))
            .await
            .map_err(|e| jserr("instantiate", e))?;
        let instance: WebAssembly::Instance = instance
            .dyn_into()
            .map_err(|e| jserr("instantiate: result is not an Instance", e))?;

        let exports = instance.exports();
        let memory = Reflect::get(&exports, &JsValue::from_str("memory"))
            .ok()
            .and_then(|m| m.dyn_into::<WebAssembly::Memory>().ok())
            .ok_or(EngineError::NoMemory)?;

        let mut export_names = Vec::new();
        let mut globals = Vec::new();
        for name in Object::keys(&exports).iter().filter_map(|k| k.as_string()) {
            match Exposed::parse(&name) {
                Some(global) => globals.push((name, global)),
                None => export_names.push(name),
            }
        }
        globals.sort_by_key(|(_, global)| global.index);

        Ok(WebInstance {
            exports,
            memory,
            export_names,
            globals,
            interceptor: imports.interceptor().cloned(),
        })
    }
}

/// A live JS `WebAssembly.Instance`.
pub struct WebInstance {
    exports: Object,
    memory: WebAssembly::Memory,
    export_names: Vec<String>,
    /// The exports that `expose` added, by name, in index order.
    globals: Vec<(String, Exposed)>,
    interceptor: Option<Arc<dyn CallInterceptor>>,
}

impl WebInstance {
    /// A fresh `Uint8Array` view over the current memory buffer. Re-created each
    /// access because the buffer detaches on `memory.grow`.
    fn mem_view(&self) -> Uint8Array {
        Uint8Array::new(&self.memory.buffer())
    }

    /// The value of an exported global of wasm type `ty`.
    fn global_value(&self, export: &str, ty: &str) -> Result<GlobalValue, EngineError> {
        // JS throws on reading some of the other types, such as a v128.
        if !matches!(ty, "i32" | "i64" | "f32" | "f64") {
            return Ok(GlobalValue::Other(ty.to_string()));
        }
        let value = Reflect::get(&self.exports, &JsValue::from_str(export))
            .and_then(|global| Reflect::get(&global, &JsValue::from_str("value")))
            .map_err(|e| jserr("read a global", e))?;
        if ty == "i64" {
            return i64::try_from(value)
                .map(GlobalValue::I64)
                .map_err(|e| jserr("an i64 global isn't a BigInt", e));
        }
        let number = value
            .as_f64()
            .ok_or_else(|| jserr("a global isn't a number", value))?;
        Ok(match ty {
            "i32" => GlobalValue::I32(number as i32),
            "f32" => GlobalValue::F32(number as f32),
            _ => GlobalValue::F64(number),
        })
    }
}

impl WasmInstance for WebInstance {
    async fn call(&mut self, name: &str, args: &[Val]) -> Result<Vec<Val>, EngineError> {
        let func = Reflect::get(&self.exports, &JsValue::from_str(name))
            .ok()
            .and_then(|f| f.dyn_into::<Function>().ok())
            .ok_or_else(|| EngineError::ExportNotFound(name.to_string()))?;

        let js_args = Array::new();
        for a in args {
            let n = match a {
                Val::I32(x) => *x as f64,
                Val::I64(x) => *x as f64,
            };
            js_args.push(&JsValue::from_f64(n));
        }

        // wasm calls are synchronous in JS.
        let result = func
            .apply(&JsValue::NULL, &js_args)
            .map_err(|e| EngineError::Call {
                name: name.to_string(),
                reason: format!("{e:?}"),
                trap: None,
            })?;

        // A single numeric return, or undefined (no return → empty).
        let mut out = Vec::new();
        if let Some(n) = result.as_f64() {
            out.push(Val::I32(n as i32));
        }
        Ok(out)
    }

    fn read_memory(&self, offset: usize, buf: &mut [u8]) -> Result<(), EngineError> {
        let view = self.mem_view();
        let end = offset + buf.len();
        if end as u32 > view.length() {
            return Err(EngineError::MemoryOutOfBounds {
                offset,
                len: buf.len(),
            });
        }
        view.subarray(offset as u32, end as u32).copy_to(buf);
        Ok(())
    }

    fn write_memory(&mut self, offset: usize, data: &[u8]) -> Result<(), EngineError> {
        let view = self.mem_view();
        if (offset + data.len()) as u32 > view.length() {
            return Err(EngineError::MemoryOutOfBounds {
                offset,
                len: data.len(),
            });
        }
        let src = Uint8Array::new_with_length(data.len() as u32);
        src.copy_from(data);
        view.set(&src, offset as u32);
        Ok(())
    }

    fn memory_size(&self) -> usize {
        self.mem_view().length() as usize
    }

    fn grow_memory(&mut self, delta_pages: u64) -> Result<(), EngineError> {
        self.memory.grow(delta_pages as u32);
        Ok(())
    }

    fn globals(&mut self) -> Result<Vec<Global>, EngineError> {
        self.globals
            .iter()
            .map(|(export, global)| {
                Ok(Global {
                    index: global.index,
                    name: global.name.clone(),
                    mutable: global.mutable,
                    value: self.global_value(export, &global.ty)?,
                })
            })
            .collect()
    }

    fn has_export(&self, name: &str) -> bool {
        self.export_names.iter().any(|n| n == name)
    }

    fn export_names(&self) -> Vec<String> {
        self.export_names.clone()
    }

    fn set_deadline(&mut self, _ticks_until_trap: u64) {
        // Browser preemption is Worker.terminate (driver-level), not
        // per-instance — a documented no-op here.
    }

    fn interceptor(&self) -> Option<&Arc<dyn CallInterceptor>> {
        self.interceptor.as_ref()
    }
}
