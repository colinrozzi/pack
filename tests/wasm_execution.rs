//! Basic WASM execution tests
//!
//! These tests verify that we can load and run WASM modules through the runtime.

use packr::abi::{Value, ValueType};
use packr::AsyncRuntime;

mod common;
use common::build_pack;

/// A minimal WAT module that exports an `add` function
const ADD_MODULE: &str = r#"
(module
    (func $add (param $a i32) (param $b i32) (result i32)
        local.get $a
        local.get $b
        i32.add
    )
    (export "add" (func $add))
)
"#;

#[tokio::test]
async fn run_add_module() {
    // Parse WAT to WASM bytes
    let wasm_bytes = wat::parse_str(ADD_MODULE).expect("failed to parse WAT");

    // Create the runtime and load the module
    let runtime = AsyncRuntime::new();
    let module = runtime
        .load_module(&wasm_bytes)
        .expect("failed to load module");

    // Instantiate and run
    let mut instance = module
        .instantiate_async()
        .await
        .expect("failed to instantiate");

    // Call the add function
    let result = instance
        .call_i32_i32_to_i32_async("add", 2, 3)
        .await
        .expect("failed to call add");
    assert_eq!(result, 5);

    // Try a few more values
    assert_eq!(
        instance
            .call_i32_i32_to_i32_async("add", 0, 0)
            .await
            .unwrap(),
        0
    );
    assert_eq!(
        instance
            .call_i32_i32_to_i32_async("add", -1, 1)
            .await
            .unwrap(),
        0
    );
    assert_eq!(
        instance
            .call_i32_i32_to_i32_async("add", 100, 200)
            .await
            .unwrap(),
        300
    );
}

/// Test calling a non-existent function
#[tokio::test]
async fn call_missing_function() {
    let wasm_bytes = wat::parse_str(ADD_MODULE).expect("failed to parse WAT");

    let runtime = AsyncRuntime::new();
    let module = runtime
        .load_module(&wasm_bytes)
        .expect("failed to load module");
    let mut instance = module
        .instantiate_async()
        .await
        .expect("failed to instantiate");

    let err = instance
        .call_i32_i32_to_i32_async("nonexistent", 1, 2)
        .await;
    assert!(err.is_err());
}

// ============================================================================
// Memory access tests
// ============================================================================

/// A module with memory - sums bytes in a range
const SUM_BYTES_MODULE: &str = r#"
(module
    (memory (export "memory") 1)

    ;; Sum bytes from ptr to ptr+len
    (func $sum_bytes (param $ptr i32) (param $len i32) (result i32)
        (local $sum i32)
        (local $end i32)

        ;; end = ptr + len
        (local.set $end (i32.add (local.get $ptr) (local.get $len)))

        ;; while ptr < end
        (block $break
            (loop $continue
                ;; if ptr >= end, break
                (br_if $break (i32.ge_u (local.get $ptr) (local.get $end)))

                ;; sum += *ptr
                (local.set $sum
                    (i32.add
                        (local.get $sum)
                        (i32.load8_u (local.get $ptr))))

                ;; ptr++
                (local.set $ptr (i32.add (local.get $ptr) (i32.const 1)))

                (br $continue)
            )
        )

        (local.get $sum)
    )
    (export "sum_bytes" (func $sum_bytes))
)
"#;

#[tokio::test]
async fn memory_read_write() {
    let wasm_bytes = wat::parse_str(SUM_BYTES_MODULE).expect("failed to parse WAT");

    let runtime = AsyncRuntime::new();
    let module = runtime
        .load_module(&wasm_bytes)
        .expect("failed to load module");
    let mut instance = module
        .instantiate_async()
        .await
        .expect("failed to instantiate");

    // Write some bytes to memory
    let data = [1u8, 2, 3, 4, 5];
    instance
        .write_memory(0, &data)
        .expect("failed to write memory");

    // Call sum_bytes(0, 5) - should return 1+2+3+4+5 = 15
    let result = instance
        .call_i32_i32_to_i32_async("sum_bytes", 0, 5)
        .await
        .expect("failed to call sum_bytes");
    assert_eq!(result, 15);

    // Read the bytes back
    let read_back = instance.read_memory(0, 5).expect("failed to read memory");
    assert_eq!(read_back, data);
}

#[tokio::test]
async fn memory_string_roundtrip() {
    let wasm_bytes = wat::parse_str(SUM_BYTES_MODULE).expect("failed to parse WAT");

    let runtime = AsyncRuntime::new();
    let module = runtime
        .load_module(&wasm_bytes)
        .expect("failed to load module");
    let mut instance = module
        .instantiate_async()
        .await
        .expect("failed to instantiate");

    // Write a string to memory
    let message = "Hello, WebAssembly!";
    instance
        .write_memory(100, message.as_bytes())
        .expect("failed to write string");

    // Read it back
    let read_back = instance
        .read_memory(100, message.len())
        .expect("failed to read string");

    let read_string = String::from_utf8(read_back).expect("invalid utf8");
    assert_eq!(read_string, message);

    // Sum the bytes (just to prove the module can read our string)
    let sum: i32 = message.as_bytes().iter().map(|&b| b as i32).sum();
    let result = instance
        .call_i32_i32_to_i32_async("sum_bytes", 100, message.len() as i32)
        .await
        .expect("failed to call sum_bytes");
    assert_eq!(result, sum);
}

/// A module that reverses bytes in place
const REVERSE_MODULE: &str = r#"
(module
    (memory (export "memory") 1)

    ;; Reverse bytes from ptr to ptr+len in place, and return len
    (func $reverse (param $ptr i32) (param $len i32) (result i32)
        (local $left i32)
        (local $right i32)
        (local $tmp i32)

        (local.set $left (local.get $ptr))
        (local.set $right (i32.sub (i32.add (local.get $ptr) (local.get $len)) (i32.const 1)))

        (block $break
            (loop $continue
                ;; if left >= right, break
                (br_if $break (i32.ge_u (local.get $left) (local.get $right)))

                ;; swap *left and *right
                (local.set $tmp (i32.load8_u (local.get $left)))
                (i32.store8 (local.get $left) (i32.load8_u (local.get $right)))
                (i32.store8 (local.get $right) (local.get $tmp))

                ;; left++, right--
                (local.set $left (i32.add (local.get $left) (i32.const 1)))
                (local.set $right (i32.sub (local.get $right) (i32.const 1)))

                (br $continue)
            )
        )
        (local.get $len)
    )
    (export "reverse" (func $reverse))
)
"#;

#[tokio::test]
async fn memory_reverse_string() {
    let wasm_bytes = wat::parse_str(REVERSE_MODULE).expect("failed to parse WAT");

    let runtime = AsyncRuntime::new();
    let module = runtime
        .load_module(&wasm_bytes)
        .expect("failed to load module");
    let mut instance = module
        .instantiate_async()
        .await
        .expect("failed to instantiate");

    // Write a string
    let message = "Hello";
    instance
        .write_memory(0, message.as_bytes())
        .expect("failed to write");

    // Call the WASM reverse function
    instance
        .call_i32_i32_to_i32_async("reverse", 0, message.len() as i32)
        .await
        .expect("failed to call reverse");

    // Read back the reversed string
    let result = instance.read_memory(0, 5).expect("read back");
    assert_eq!(result, b"olleH");
}

// ============================================================================
// Graph ABI tests
// ============================================================================

/// An echo module using the Pack ABI guest-allocates convention.
/// Calling convention: (in_ptr, in_len, out_ptr_ptr, out_len_ptr) -> status
/// Guest copies input to a fixed output location and writes ptr/len to provided slots.
const ECHO_MODULE: &str = r#"
(module
    (memory (export "memory") 1)

    ;; Fixed output buffer location (after result slots at 16KB+8)
    (global $output_offset i32 (i32.const 16392))

    ;; Echo: copy input to output buffer and write ptr/len to result slots
    ;; Returns 0 on success
    (func $echo (param $in_ptr i32) (param $in_len i32) (param $out_ptr_ptr i32) (param $out_len_ptr i32) (result i32)
        ;; Copy input to output buffer
        (memory.copy (global.get $output_offset) (local.get $in_ptr) (local.get $in_len))

        ;; Write output pointer to the ptr slot
        (i32.store (local.get $out_ptr_ptr) (global.get $output_offset))

        ;; Write output length to the len slot
        (i32.store (local.get $out_len_ptr) (local.get $in_len))

        ;; Return 0 (success)
        (i32.const 0)
    )
    (export "echo" (func $echo))
)
"#;

#[tokio::test]
async fn graph_abi_echo_roundtrip() {
    let wasm_bytes = wat::parse_str(ECHO_MODULE).expect("failed to parse WAT");

    let runtime = AsyncRuntime::new();
    let module = runtime
        .load_module(&wasm_bytes)
        .expect("failed to load module");
    let mut instance = module
        .instantiate_async()
        .await
        .expect("failed to instantiate");

    // Test with a simple integer
    let input = Value::S64(42);
    let output = instance
        .call_with_value_async("echo", &input)
        .await
        .expect("failed to call echo");
    assert_eq!(output, input);
}

#[tokio::test]
async fn graph_abi_echo_string() {
    let wasm_bytes = wat::parse_str(ECHO_MODULE).expect("failed to parse WAT");

    let runtime = AsyncRuntime::new();
    let module = runtime
        .load_module(&wasm_bytes)
        .expect("failed to load module");
    let mut instance = module
        .instantiate_async()
        .await
        .expect("failed to instantiate");

    let input = Value::String("Hello, Graph ABI!".to_string());
    let output = instance
        .call_with_value_async("echo", &input)
        .await
        .expect("failed to call echo");
    assert_eq!(output, input);
}

#[tokio::test]
async fn graph_abi_echo_list() {
    let wasm_bytes = wat::parse_str(ECHO_MODULE).expect("failed to parse WAT");

    let runtime = AsyncRuntime::new();
    let module = runtime
        .load_module(&wasm_bytes)
        .expect("failed to load module");
    let mut instance = module
        .instantiate_async()
        .await
        .expect("failed to instantiate");

    let input = Value::List {
        elem_type: ValueType::S64,
        items: vec![Value::S64(1), Value::S64(2), Value::S64(3)],
    };
    let output = instance
        .call_with_value_async("echo", &input)
        .await
        .expect("failed to call echo");
    assert_eq!(output, input);
}

#[tokio::test]
async fn graph_abi_echo_variant() {
    let wasm_bytes = wat::parse_str(ECHO_MODULE).expect("failed to parse WAT");

    let runtime = AsyncRuntime::new();
    let module = runtime
        .load_module(&wasm_bytes)
        .expect("failed to load module");
    let mut instance = module
        .instantiate_async()
        .await
        .expect("failed to instantiate");

    // This is like a simple S-expression node
    let input = Value::Variant {
        type_name: "node".to_string(),
        case_name: "sym".to_string(),
        tag: 1,
        payload: vec![Value::String("symbol".to_string())],
    };
    let output = instance
        .call_with_value_async("echo", &input)
        .await
        .expect("failed to call echo");
    assert_eq!(output, input);
}

#[tokio::test]
async fn graph_abi_echo_nested() {
    let wasm_bytes = wat::parse_str(ECHO_MODULE).expect("failed to parse WAT");

    let runtime = AsyncRuntime::new();
    let module = runtime
        .load_module(&wasm_bytes)
        .expect("failed to load module");
    let mut instance = module
        .instantiate_async()
        .await
        .expect("failed to instantiate");

    // A nested structure like (list (sym "a") (num 42))
    let input = Value::List {
        elem_type: ValueType::Variant("node".to_string()),
        items: vec![
            Value::Variant {
                type_name: "node".to_string(),
                case_name: "sym".to_string(),
                tag: 0,
                payload: vec![Value::String("list".to_string())],
            },
            Value::List {
                elem_type: ValueType::Variant("node".to_string()),
                items: vec![
                    Value::Variant {
                        type_name: "node".to_string(),
                        case_name: "sym".to_string(),
                        tag: 0,
                        payload: vec![Value::String("a".to_string())],
                    },
                    Value::Variant {
                        type_name: "node".to_string(),
                        case_name: "num".to_string(),
                        tag: 1,
                        payload: vec![Value::S64(42)],
                    },
                ],
            },
        ],
    };
    let output = instance
        .call_with_value_async("echo", &input)
        .await
        .expect("failed to call echo");
    assert_eq!(output, input);
}

// ============================================================================
// Rust pack tests
// ============================================================================

/// Load the Rust-compiled echo pack
fn load_rust_echo_pack() -> Vec<u8> {
    build_pack("echo")
}

#[tokio::test]
async fn rust_pack_echo_roundtrip() {
    let wasm_bytes = load_rust_echo_pack();

    let runtime = AsyncRuntime::new();
    let module = runtime
        .load_module(&wasm_bytes)
        .expect("failed to load Rust pack");
    let mut instance = module
        .instantiate_async()
        .await
        .expect("failed to instantiate");

    // Test with a simple integer
    let input = Value::S64(42);
    let output = instance
        .call_with_value_async("echo", &input)
        .await
        .expect("failed to call echo");
    assert_eq!(output, input);
}

#[tokio::test]
async fn rust_pack_echo_complex() {
    let wasm_bytes = load_rust_echo_pack();

    let runtime = AsyncRuntime::new();
    let module = runtime
        .load_module(&wasm_bytes)
        .expect("failed to load Rust pack");
    let mut instance = module
        .instantiate_async()
        .await
        .expect("failed to instantiate");

    // Test with a nested structure
    let input = Value::List {
        elem_type: ValueType::String, // Mixed types, use String as placeholder
        items: vec![
            Value::String("hello".to_string()),
            Value::Variant {
                type_name: "node".to_string(),
                case_name: "list".to_string(),
                tag: 2,
                payload: vec![Value::List {
                    elem_type: ValueType::S64,
                    items: vec![Value::S64(1), Value::S64(2), Value::S64(3)],
                }],
            },
            Value::Option {
                inner_type: ValueType::Bool,
                value: Some(Box::new(Value::Bool(true))),
            },
        ],
    };

    let output = instance
        .call_with_value_async("echo", &input)
        .await
        .expect("failed to call echo");
    assert_eq!(output, input);
}

#[tokio::test]
async fn rust_pack_transform_doubles_s64() {
    let wasm_bytes = load_rust_echo_pack();

    let runtime = AsyncRuntime::new();
    let module = runtime
        .load_module(&wasm_bytes)
        .expect("failed to load Rust pack");
    let mut instance = module
        .instantiate_async()
        .await
        .expect("failed to instantiate");

    // Test transform doubles S64
    let input = Value::S64(21);
    let output = instance
        .call_with_value_async("transform", &input)
        .await
        .expect("failed to call transform");
    assert_eq!(output, Value::S64(42));
}

#[tokio::test]
async fn rust_pack_transform_nested() {
    let wasm_bytes = load_rust_echo_pack();

    let runtime = AsyncRuntime::new();
    let module = runtime
        .load_module(&wasm_bytes)
        .expect("failed to load Rust pack");
    let mut instance = module
        .instantiate_async()
        .await
        .expect("failed to instantiate");

    // Test transform on nested structure - doubles all S64 values
    let input = Value::List {
        elem_type: ValueType::Variant("node".to_string()),
        items: vec![
            Value::S64(10),
            Value::S64(20),
            Value::Variant {
                type_name: "node".to_string(),
                case_name: "num".to_string(),
                tag: 1,
                payload: vec![Value::S64(50)],
            },
        ],
    };

    let expected = Value::List {
        elem_type: ValueType::Variant("node".to_string()),
        items: vec![
            Value::S64(20), // 10 * 2
            Value::S64(40), // 20 * 2
            Value::Variant {
                type_name: "node".to_string(),
                case_name: "num".to_string(),
                tag: 1,
                payload: vec![Value::S64(100)], // 50 * 2
            },
        ],
    };

    let output = instance
        .call_with_value_async("transform", &input)
        .await
        .expect("failed to call transform");
    assert_eq!(output, expected);
}

#[tokio::test]
async fn rust_pack_transform_preserves_strings() {
    let wasm_bytes = load_rust_echo_pack();

    let runtime = AsyncRuntime::new();
    let module = runtime
        .load_module(&wasm_bytes)
        .expect("failed to load Rust pack");
    let mut instance = module
        .instantiate_async()
        .await
        .expect("failed to instantiate");

    // Strings should pass through unchanged
    let input = Value::String("hello world".to_string());
    let output = instance
        .call_with_value_async("transform", &input)
        .await
        .expect("failed to call transform");
    assert_eq!(output, input);
}

// ============================================================================
// Host imports tests
// ============================================================================

use packr::runtime::{AsyncInstance, HostLinkerBuilder, LinkerError};
use std::sync::{Arc, Mutex};
use wasmtime::Caller;

type Logs = Arc<Mutex<Vec<String>>>;

/// The logger pack's raw imports, `host.log` and `host.alloc`.
fn host(builder: &mut HostLinkerBuilder<'_, Logs>) -> Result<(), LinkerError> {
    builder
        .interface("host")?
        .func_raw("log", |mut caller: Caller<'_, Logs>, ptr: i32, len: i32| {
            let memory = caller.get_export("memory").unwrap().into_memory().unwrap();
            let mut message = vec![0; len as usize];
            memory.read(&caller, ptr as usize, &mut message).unwrap();
            let message = String::from_utf8(message).unwrap();
            caller.data().lock().unwrap().push(message);
        })?
        .func_raw("alloc", |_: Caller<'_, Logs>, _size: i32| -> i32 {
            panic!("only test_alloc calls it")
        })?;
    Ok(())
}

/// The logger pack, and what it logs.
async fn logger() -> (AsyncInstance<Logs>, Logs) {
    let logs = Logs::default();
    let runtime = AsyncRuntime::new();
    let module = runtime.load_module(&build_pack("logger")).expect("load");
    let instance = module
        .instantiate_with_host_async(logs.clone(), host)
        .await
        .expect("instantiate");
    (instance, logs)
}

#[tokio::test]
async fn host_imports_logging() {
    let (mut instance, logs) = logger().await;

    // Call process with a value - this should log messages
    let input = Value::S64(42);
    let output = instance
        .call_with_value_async("process", &input)
        .await
        .expect("failed to call process");

    // The transform doubles S64 values
    assert_eq!(output, Value::S64(84));

    // Check that we captured log messages
    let logs = logs.lock().unwrap();
    assert!(!logs.is_empty(), "Expected log messages");

    // Verify specific log messages
    assert!(
        logs.iter().any(|m| m.contains("starting")),
        "Expected 'starting' log"
    );
    assert!(
        logs.iter().any(|m| m.contains("got S64")),
        "Expected S64 type log"
    );
    assert!(
        logs.iter().any(|m| m.contains("done")),
        "Expected 'done' log"
    );
}

#[tokio::test]
async fn host_imports_logging_with_string() {
    let (mut instance, logs) = logger().await;

    // Call with a string value
    let input = Value::String("test message".to_string());
    let output = instance
        .call_with_value_async("process", &input)
        .await
        .expect("failed to call process");

    // Strings pass through unchanged
    assert_eq!(output, input);

    let logs = logs.lock().unwrap();
    assert!(
        logs.iter().any(|m| m.contains("got String")),
        "Expected String type log"
    );
    assert!(
        logs.iter().any(|m| m.contains("test message")),
        "Expected the actual string in logs"
    );
}

#[tokio::test]
async fn host_imports_transform_nested() {
    let (mut instance, logs) = logger().await;

    // Test with a list of S64 values
    let input = Value::List {
        elem_type: ValueType::S64,
        items: vec![Value::S64(10), Value::S64(20), Value::S64(30)],
    };

    let expected = Value::List {
        elem_type: ValueType::S64,
        items: vec![Value::S64(20), Value::S64(40), Value::S64(60)],
    };

    let output = instance
        .call_with_value_async("process", &input)
        .await
        .expect("failed to call process");

    assert_eq!(output, expected);

    // Verify logging happened
    let logs = logs.lock().unwrap();
    assert!(
        logs.iter().any(|m| m.contains("got List")),
        "Expected List type log"
    );
}

// ============================================================================
// S-expression evaluator tests
// ============================================================================

/// Load the Rust-compiled sexpr pack
fn load_rust_sexpr_pack() -> Vec<u8> {
    build_pack("sexpr")
}

/// Helper to create an SExpr value for testing
#[allow(dead_code)]
mod sexpr {
    use packr::abi::Value;

    pub fn sym(s: &str) -> Value {
        Value::Variant {
            type_name: "expr".to_string(),
            case_name: "sym".to_string(),
            tag: 0,
            payload: vec![Value::String(s.to_string())],
        }
    }

    pub fn num(n: i64) -> Value {
        Value::Variant {
            type_name: "expr".to_string(),
            case_name: "num".to_string(),
            tag: 1,
            payload: vec![Value::S64(n)],
        }
    }

    pub fn float(f: f64) -> Value {
        Value::Variant {
            type_name: "expr".to_string(),
            case_name: "float".to_string(),
            tag: 2,
            payload: vec![Value::F64(f)],
        }
    }

    pub fn boolean(b: bool) -> Value {
        Value::Variant {
            type_name: "expr".to_string(),
            case_name: "bool".to_string(),
            tag: 4,
            payload: vec![Value::Bool(b)],
        }
    }

    pub fn nil() -> Value {
        Value::Variant {
            type_name: "expr".to_string(),
            case_name: "nil".to_string(),
            tag: 5,
            payload: vec![],
        }
    }

    pub fn cons(head: Value, tail: Value) -> Value {
        Value::Variant {
            type_name: "expr".to_string(),
            case_name: "cons".to_string(),
            tag: 6,
            payload: vec![Value::Tuple(vec![head, tail])],
        }
    }

    pub fn list(items: Vec<Value>) -> Value {
        let mut result = nil();
        for item in items.into_iter().rev() {
            result = cons(item, result);
        }
        result
    }

    pub fn err(msg: &str) -> Value {
        Value::Variant {
            type_name: "expr".to_string(),
            case_name: "err".to_string(),
            tag: 7,
            payload: vec![Value::String(msg.to_string())],
        }
    }
}

#[tokio::test]
async fn sexpr_eval_simple_addition() {
    let wasm_bytes = load_rust_sexpr_pack();

    let runtime = AsyncRuntime::new();
    let module = runtime
        .load_module(&wasm_bytes)
        .expect("failed to load sexpr pack");
    let mut instance = module
        .instantiate_async()
        .await
        .expect("failed to instantiate");

    // (+ 1 2 3) => 6
    let input = sexpr::list(vec![
        sexpr::sym("+"),
        sexpr::num(1),
        sexpr::num(2),
        sexpr::num(3),
    ]);

    let output = instance
        .call_with_value_async("evaluate", &input)
        .await
        .expect("failed to call evaluate");

    assert_eq!(output, sexpr::num(6));
}

#[tokio::test]
async fn sexpr_eval_nested_arithmetic() {
    let wasm_bytes = load_rust_sexpr_pack();

    let runtime = AsyncRuntime::new();
    let module = runtime
        .load_module(&wasm_bytes)
        .expect("failed to load sexpr pack");
    let mut instance = module
        .instantiate_async()
        .await
        .expect("failed to instantiate");

    // (* (+ 2 3) (- 10 4)) => 5 * 6 = 30
    let input = sexpr::list(vec![
        sexpr::sym("*"),
        sexpr::list(vec![sexpr::sym("+"), sexpr::num(2), sexpr::num(3)]),
        sexpr::list(vec![sexpr::sym("-"), sexpr::num(10), sexpr::num(4)]),
    ]);

    let output = instance
        .call_with_value_async("evaluate", &input)
        .await
        .expect("failed to call evaluate");

    assert_eq!(output, sexpr::num(30));
}

#[tokio::test]
async fn sexpr_eval_comparison() {
    let wasm_bytes = load_rust_sexpr_pack();

    let runtime = AsyncRuntime::new();
    let module = runtime
        .load_module(&wasm_bytes)
        .expect("failed to load sexpr pack");
    let mut instance = module
        .instantiate_async()
        .await
        .expect("failed to instantiate");

    // (< 5 10) => true
    let input = sexpr::list(vec![sexpr::sym("<"), sexpr::num(5), sexpr::num(10)]);

    let output = instance
        .call_with_value_async("evaluate", &input)
        .await
        .expect("failed to call evaluate");

    assert_eq!(output, sexpr::boolean(true));
}

#[tokio::test]
async fn sexpr_eval_if_true() {
    let wasm_bytes = load_rust_sexpr_pack();

    let runtime = AsyncRuntime::new();
    let module = runtime
        .load_module(&wasm_bytes)
        .expect("failed to load sexpr pack");
    let mut instance = module
        .instantiate_async()
        .await
        .expect("failed to instantiate");

    // (if (> 10 5) 42 0) => 42
    let input = sexpr::list(vec![
        sexpr::sym("if"),
        sexpr::list(vec![sexpr::sym(">"), sexpr::num(10), sexpr::num(5)]),
        sexpr::num(42),
        sexpr::num(0),
    ]);

    let output = instance
        .call_with_value_async("evaluate", &input)
        .await
        .expect("failed to call evaluate");

    assert_eq!(output, sexpr::num(42));
}

#[tokio::test]
async fn sexpr_eval_if_false() {
    let wasm_bytes = load_rust_sexpr_pack();

    let runtime = AsyncRuntime::new();
    let module = runtime
        .load_module(&wasm_bytes)
        .expect("failed to load sexpr pack");
    let mut instance = module
        .instantiate_async()
        .await
        .expect("failed to instantiate");

    // (if (< 10 5) 42 0) => 0
    let input = sexpr::list(vec![
        sexpr::sym("if"),
        sexpr::list(vec![sexpr::sym("<"), sexpr::num(10), sexpr::num(5)]),
        sexpr::num(42),
        sexpr::num(0),
    ]);

    let output = instance
        .call_with_value_async("evaluate", &input)
        .await
        .expect("failed to call evaluate");

    assert_eq!(output, sexpr::num(0));
}

#[tokio::test]
async fn sexpr_eval_list_operations() {
    let wasm_bytes = load_rust_sexpr_pack();

    let runtime = AsyncRuntime::new();
    let module = runtime
        .load_module(&wasm_bytes)
        .expect("failed to load sexpr pack");
    let mut instance = module
        .instantiate_async()
        .await
        .expect("failed to instantiate");

    // (car (list 1 2 3)) => 1
    let input = sexpr::list(vec![
        sexpr::sym("car"),
        sexpr::list(vec![
            sexpr::sym("list"),
            sexpr::num(1),
            sexpr::num(2),
            sexpr::num(3),
        ]),
    ]);

    let output = instance
        .call_with_value_async("evaluate", &input)
        .await
        .expect("failed to call evaluate");

    assert_eq!(output, sexpr::num(1));
}

#[tokio::test]
async fn sexpr_eval_length() {
    let wasm_bytes = load_rust_sexpr_pack();

    let runtime = AsyncRuntime::new();
    let module = runtime
        .load_module(&wasm_bytes)
        .expect("failed to load sexpr pack");
    let mut instance = module
        .instantiate_async()
        .await
        .expect("failed to instantiate");

    // (length (list 1 2 3 4 5)) => 5
    let input = sexpr::list(vec![
        sexpr::sym("length"),
        sexpr::list(vec![
            sexpr::sym("list"),
            sexpr::num(1),
            sexpr::num(2),
            sexpr::num(3),
            sexpr::num(4),
            sexpr::num(5),
        ]),
    ]);

    let output = instance
        .call_with_value_async("evaluate", &input)
        .await
        .expect("failed to call evaluate");

    assert_eq!(output, sexpr::num(5));
}

#[tokio::test]
async fn sexpr_eval_complex_expression() {
    let wasm_bytes = load_rust_sexpr_pack();

    let runtime = AsyncRuntime::new();
    let module = runtime
        .load_module(&wasm_bytes)
        .expect("failed to load sexpr pack");
    let mut instance = module
        .instantiate_async()
        .await
        .expect("failed to instantiate");

    // (if (and (> 10 5) (< 3 7))
    //     (+ (* 2 3) (/ 10 2))
    //     0)
    // => (6 + 5) = 11
    let input = sexpr::list(vec![
        sexpr::sym("if"),
        sexpr::list(vec![
            sexpr::sym("and"),
            sexpr::list(vec![sexpr::sym(">"), sexpr::num(10), sexpr::num(5)]),
            sexpr::list(vec![sexpr::sym("<"), sexpr::num(3), sexpr::num(7)]),
        ]),
        sexpr::list(vec![
            sexpr::sym("+"),
            sexpr::list(vec![sexpr::sym("*"), sexpr::num(2), sexpr::num(3)]),
            sexpr::list(vec![sexpr::sym("/"), sexpr::num(10), sexpr::num(2)]),
        ]),
        sexpr::num(0),
    ]);

    let output = instance
        .call_with_value_async("evaluate", &input)
        .await
        .expect("failed to call evaluate");

    assert_eq!(output, sexpr::num(11));
}
