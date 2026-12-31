use packr::abi::Value;
use packr::runtime::AsyncRuntime;

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    // Test with direct wasmtime to confirm it works
    println!("=== Testing with direct wasmtime ===");
    test_direct()?;

    // Test with pack AsyncRuntime
    println!("\n=== Testing with pack AsyncRuntime ===");
    test_pack_runtime().await?;

    Ok(())
}

fn test_direct() -> anyhow::Result<()> {
    use packr::abi::{decode, encode, Value};
    use packr::runtime::{RESULT_LEN_OFFSET, RESULT_PTR_OFFSET};
    use wasmtime::*;

    let wasm_path =
        "/home/colin/work/pack/packs/echo/target/wasm32-unknown-unknown/release/echo_pack.wasm";
    let wasm_bytes = std::fs::read(wasm_path)?;

    let engine = Engine::default();
    let module = Module::new(&engine, &wasm_bytes)?;

    let mut store = Store::new(&engine, ());
    let linker = Linker::<()>::new(&engine);
    let instance = linker.instantiate(&mut store, &module)?;
    let memory = instance.get_memory(&mut store, "memory").unwrap();

    let input = Value::S64(42);
    let input_bytes = encode(&input)?;

    let alloc = instance.get_typed_func::<i32, i32>(&mut store, "__pack_alloc")?;
    let in_ptr = alloc.call(&mut store, input_bytes.len() as i32)?;
    println!("Allocated input at: {}", in_ptr);

    memory.write(&mut store, in_ptr as usize, &input_bytes)?;

    let echo = instance.get_typed_func::<(i32, i32, i32, i32), i32>(&mut store, "echo")?;
    let status = echo.call(
        &mut store,
        (
            in_ptr,
            input_bytes.len() as i32,
            RESULT_PTR_OFFSET as i32,
            RESULT_LEN_OFFSET as i32,
        ),
    )?;
    println!("Status: {}", status);

    // Try freeing the input buffer
    println!("Freeing input buffer...");
    let free = instance.get_typed_func::<(i32, i32), ()>(&mut store, "__pack_free")?;
    free.call(&mut store, (in_ptr, input_bytes.len() as i32))?;
    println!("Input buffer freed");

    let mut ptr_bytes = [0u8; 4];
    let mut len_bytes = [0u8; 4];
    memory.read(&store, RESULT_PTR_OFFSET, &mut ptr_bytes)?;
    memory.read(&store, RESULT_LEN_OFFSET, &mut len_bytes)?;

    let out_ptr = i32::from_le_bytes(ptr_bytes) as usize;
    let out_len = i32::from_le_bytes(len_bytes) as usize;

    let mut output_bytes = vec![0u8; out_len];
    memory.read(&store, out_ptr, &mut output_bytes)?;
    let output = decode(&output_bytes)?;
    println!("Output: {:?}", output);

    Ok(())
}

async fn test_pack_runtime() -> anyhow::Result<()> {
    let wasm_path =
        "/home/colin/work/pack/packs/echo/target/wasm32-unknown-unknown/release/echo_pack.wasm";
    let wasm_bytes = std::fs::read(wasm_path)?;

    let runtime = AsyncRuntime::new();
    let module = runtime.load_module(&wasm_bytes)?;
    let mut instance = module.instantiate_async().await?;

    let input = Value::S64(42);
    println!("Calling echo...");
    let output = instance.call_with_value_async("echo", &input).await?;
    println!("Output: {:?}", output);

    Ok(())
}
