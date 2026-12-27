//! Decoding in a guest takes instructions in proportion to its input.
//!
//! wasmtime's fuel counts the instructions a guest runs, so the result is the same
//! on every run and machine, unlike time. It sees work that allocates nothing,
//! such as rescanning a list for each node. It doesn't see how much a bulk copy
//! copies (`memory.copy` is one instruction): `mailbox_decode_bench.rs` in
//! `crates/pack-abi/tests` counts the bytes decode allocates for its copies.

use packr::abi::{decode, encode, Value, ValueType};
use wasmtime::{Config, Engine, Instance, Module, Store};

mod common;

/// A list of `n` small records, so nodes, not text, are most of the work.
fn messages(n: u64) -> Value {
    let message = |id| Value::Record {
        type_name: "message".into(),
        fields: vec![
            ("id".into(), Value::U64(id)),
            // padded, so every message encodes to the same size
            ("subject".into(), Value::String(format!("Subject {id:08}"))),
            ("read".into(), Value::Bool(id % 2 == 0)),
        ],
    };
    Value::List {
        elem_type: ValueType::Record("message".into()),
        items: (0..n).map(message).collect(),
    }
}

/// The instructions `echo` runs, in a fresh instance, to decode `value` and
/// encode it again.
fn echo_instructions(module: &Module, value: &Value) -> u64 {
    let mut store = Store::new(module.engine(), ());
    store.set_fuel(u64::MAX).unwrap();
    let instance = Instance::new(&mut store, module, &[]).unwrap();
    let memory = instance.get_memory(&mut store, "memory").unwrap();
    let alloc = instance
        .get_typed_func::<i32, i32>(&mut store, "__pack_alloc")
        .unwrap();
    let echo = instance
        .get_typed_func::<(i32, i32, i32, i32), i32>(&mut store, "echo")
        .unwrap();

    let input = encode(value).unwrap();
    let len = input.len() as i32;
    let ptr = alloc.call(&mut store, len).unwrap();
    memory.write(&mut store, ptr as usize, &input).unwrap();
    // where echo writes its output's pointer and length
    let out = alloc.call(&mut store, 8).unwrap();

    let before = store.get_fuel().unwrap();
    let status = echo.call(&mut store, (ptr, len, out, out + 4)).unwrap();
    let used = before - store.get_fuel().unwrap();

    assert_eq!(status, 0, "echo refused its input");
    let word = |at: i32| {
        let bytes = &memory.data(&store)[at as usize..][..4];
        u32::from_le_bytes(bytes.try_into().unwrap()) as usize
    };
    let output = &memory.data(&store)[word(out)..][..word(out + 4)];
    assert_eq!(&decode(output).unwrap(), value);
    used
}

#[test]
fn decode_instructions_are_linear() {
    let engine = Engine::new(Config::new().consume_fuel(true)).unwrap();
    let module = Module::new(&engine, common::build_package("echo")).unwrap();

    // A message costs no more in a long list than in the shortest. Quadratic work
    // would cost up to 64x more.
    let per_message = |n| echo_instructions(&module, &messages(n)) as f64 / n as f64;
    let base = per_message(50);
    eprintln!("     50 messages: {base:.0} instructions each");
    for n in [100, 200, 400, 800, 1600, 3200] {
        let cost = per_message(n);
        eprintln!(" {n:>6} messages: {cost:.0} instructions each");
        assert!(
            cost <= base * 1.05,
            "decode (or encode) super-linear: instructions per message went from \
             {base:.0} at n=50 to {cost:.0} at n={n}"
        );
    }
}
