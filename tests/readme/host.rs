use packr::{abi::Value, AsyncRuntime};

pub async fn call_run(wasm: &[u8]) -> Result<Value, Box<dyn std::error::Error>> {
    let runtime = AsyncRuntime::new();
    let module = runtime.load_module(wasm)?;
    let mut instance = module.instantiate_async().await?;
    // run(20) = double(20) + 1 = 41
    Ok(instance
        .call_with_value_async("run", &Value::S64(20))
        .await?)
}
