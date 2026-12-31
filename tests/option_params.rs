//! An `#[export]` parameter can be any type its pact can say, `option` and
//! `result` included, at the top or inside another type.
//!
//! The macro used to decode parameters with `TryFrom<Value>`, which `Option` and
//! `Result` can't implement, so such an export didn't compile.

mod common;
#[allow(dead_code)]
#[path = "common/source_pack.rs"]
mod source_pack;

use common::build_pack;
use packr::abi::{FromValue, Value, ValueType};
use packr::AsyncRuntime;
use source_pack::SourcePack;
use std::sync::{Arc, Mutex};

/// Call `name` with `args`, as a host does: in a tuple.
async fn call(wasm: &[u8], name: &str, args: Vec<Value>) -> Value {
    let runtime = AsyncRuntime::new();
    let module = runtime.load_module(wasm).expect("load");
    module
        .instantiate_async()
        .await
        .expect("instantiate")
        .call_with_value_async(name, &Value::Tuple(args))
        .await
        .unwrap_or_else(|e| panic!("call {name}: {e}"))
}

fn none() -> Value {
    Value::from(None::<i64>)
}

#[tokio::test]
async fn an_option_parameter() {
    let wasm = SourcePack::new(
        "option-param",
        "packr_guest::pack_types! { exports { or-zero: func(n: option<s64>) -> s64 } }
         #[packr_guest::export(name = \"or-zero\")]
         fn or_zero(n: Option<i64>) -> i64 { n.unwrap_or(0) }",
    )
    .build();
    assert_eq!(
        call(&wasm, "or-zero", vec![Some(7i64).into()]).await,
        Value::S64(7)
    );
    assert_eq!(call(&wasm, "or-zero", vec![none()]).await, Value::S64(0));
}

/// Every place the macro decodes a parameter, and every type an option can be in.
#[tokio::test]
async fn options_and_results_anywhere_in_the_parameters() {
    let wasm = SourcePack::new(
        "option-param-anywhere",
        r#"
use alloc::{collections::{BTreeMap, BTreeSet}, string::String, vec::Vec};
use packr_guest::{export, pack_types, GraphValue};
pack_types! {
    record maybe { n: option<s64>, all: list<option<s64>> }
    record pair<a, b> { first: a, second: b }
    exports {
        several: func(a: option<s64>, b: s64, c: result<s64, string>) -> s64,
        one-result: func(r: result<s64, string>) -> s64,
        in-list: func(l: list<option<s64>>) -> s64,
        in-record: func(m: maybe) -> s64,
        in-generic: func(p: pair<option<s64>, s64>) -> s64,
        in-tuple: func(t: tuple<option<s64>, s64>) -> s64,
        in-map: func(m: map<string, option<s64>>) -> s64,
        in-set: func(s: set<option<s64>>) -> s64,
        nested: func(o: option<option<s64>>) -> s64,
        state-only: func(s: option<s64>) -> result<tuple<option<s64>, s64>, string>,
        state-one: func(s: option<s64>, a: option<s64>) -> result<tuple<option<s64>, s64>, string>,
        state-two: func(s: option<s64>, a: option<s64>, b: s64) -> result<tuple<option<s64>, s64>, string>,
    }
}
#[derive(GraphValue)] #[graph(crate = "packr_guest::composite_abi")]
struct Maybe { n: Option<i64>, all: Vec<Option<i64>> }
#[derive(GraphValue)] #[graph(crate = "packr_guest::composite_abi")]
struct Pair<A, B> { first: A, second: B }

fn sum(all: impl IntoIterator<Item = Option<i64>>) -> i64 { all.into_iter().flatten().sum() }

#[export] fn several(a: Option<i64>, b: i64, c: Result<i64, String>) -> i64 { a.unwrap_or(0) + b + c.unwrap_or(0) }
#[export(name = "one-result")] fn one_result(r: Result<i64, String>) -> i64 { r.unwrap_or(-1) }
#[export(name = "in-list")] fn in_list(l: Vec<Option<i64>>) -> i64 { sum(l) }
#[export(name = "in-record")] fn in_record(m: Maybe) -> i64 { m.n.unwrap_or(0) + sum(m.all) }
#[export(name = "in-generic")] fn in_generic(p: Pair<Option<i64>, i64>) -> i64 { p.first.unwrap_or(0) + p.second }
#[export(name = "in-tuple")] fn in_tuple(t: (Option<i64>, i64)) -> i64 { t.0.unwrap_or(0) + t.1 }
#[export(name = "in-map")] fn in_map(m: BTreeMap<String, Option<i64>>) -> i64 { sum(m.into_values()) }
#[export(name = "in-set")] fn in_set(s: BTreeSet<Option<i64>>) -> i64 { sum(s) }
#[export] fn nested(o: Option<Option<i64>>) -> i64 { match o { None => 0, Some(None) => 1, Some(Some(n)) => n } }

type S = Option<i64>;
#[export(name = "state-only", state = "S")]
fn state_only(s: S) -> Result<(S, i64), String> { Ok((s, 0)) }
#[export(name = "state-one", state = "S")]
fn state_one(s: S, a: Option<i64>) -> Result<(S, i64), String> { Ok((s, a.unwrap_or(0))) }
#[export(name = "state-two", state = "S")]
fn state_two(s: S, a: Option<i64>, b: i64) -> Result<(S, i64), String> { Ok((s, a.unwrap_or(0) + b)) }
"#,
    )
    .build();

    let some = |n: i64| Value::from(Some(n));
    let ok = |n: i64| Value::from(Ok::<i64, String>(n));
    let options = || vec![Some(1i64), None, Some(2)];
    let record = |name: &str, fields: Vec<(&str, Value)>| Value::Record {
        type_name: name.into(),
        fields: fields.into_iter().map(|(n, v)| (n.into(), v)).collect(),
    };

    for (name, args, expected) in [
        ("several", vec![some(1), 2i64.into(), ok(3)], 6),
        (
            "several",
            vec![none(), 2i64.into(), Err::<i64, _>("no".to_string()).into()],
            2,
        ),
        ("one-result", vec![ok(3)], 3),
        ("in-list", vec![options().into()], 3),
        (
            "in-record",
            vec![record(
                "maybe",
                vec![("n", some(4)), ("all", options().into())],
            )],
            7,
        ),
        (
            "in-generic",
            vec![record(
                "pair",
                vec![("first", some(4)), ("second", 5i64.into())],
            )],
            9,
        ),
        ("in-tuple", vec![(Some(4i64), 5i64).into()], 9),
        (
            "in-map",
            vec![std::collections::BTreeMap::from([
                ("a".to_string(), Some(4i64)),
                ("b".into(), None),
            ])
            .into()],
            4,
        ),
        (
            "in-set",
            vec![std::collections::BTreeSet::from([None, Some(4i64)]).into()],
            4,
        ),
        ("nested", vec![none_of_option()], 0),
        ("nested", vec![Some(None::<i64>).into()], 1),
        ("nested", vec![Some(Some(5i64)).into()], 5),
    ] {
        assert_eq!(
            call(&wasm, name, args).await,
            Value::S64(expected),
            "{name}"
        );
    }

    for (name, args, output) in [
        ("state-only", vec![some(9)], 0i64),
        ("state-one", vec![some(9), some(1)], 1),
        ("state-two", vec![some(9), some(1), 2i64.into()], 3),
    ] {
        let Value::Result { value: Ok(got), .. } = call(&wasm, name, args).await else {
            panic!("{name} did not return ok");
        };
        assert_eq!(*got, (Some(9i64), output).into(), "{name}");
    }
}

fn none_of_option() -> Value {
    Value::Option {
        inner_type: ValueType::Option(Box::new(ValueType::S64)),
        value: None,
    }
}

/// `packs/typed-actor`, the example of `world!`, builds and runs.
#[tokio::test]
async fn typed_actor_takes_its_state_as_an_option() {
    let runtime = AsyncRuntime::new();
    let module = runtime
        .load_module(&build_pack("typed-actor"))
        .expect("load");
    let logged = Arc::new(Mutex::new(Vec::new()));
    let log = logged.clone();
    let mut actor = module
        .instantiate_with_host_async((), move |builder| {
            builder
                .interface("runtime")?
                .func_async("log", move |_: packr::AsyncCtx<()>, msg: Value| {
                    log.lock().unwrap().push(format!("{msg:?}"));
                    async {}
                })?
                .func_async("get-time", |_: packr::AsyncCtx<()>, _: Value| async {
                    42u64
                })?;
            Ok(())
        })
        .await
        .expect("instantiate");

    let state = Some(vec![1u8, 2]);
    let init = actor
        .call_with_value_async(
            "actor.init",
            &Value::Tuple(vec![state.clone().into(), "me".to_string().into()]),
        )
        .await
        .expect("init");
    let Value::Result {
        value: Ok(init), ..
    } = init
    else {
        panic!("init failed: {init:?}");
    };
    assert_eq!(bytes(*init), state);

    let handled = actor
        .call_with_value_async(
            "actor.handle",
            &Value::Tuple(vec![None::<Vec<u8>>.into(), vec![3u8].into()]),
        )
        .await
        .expect("handle");
    assert_eq!(bytes(handled), Some(vec![3u8]));

    let logged = logged.lock().unwrap().join("\n");
    assert!(logged.contains("Current time: 42"), "{logged}");
    assert!(logged.contains("Actor ID: me"), "{logged}");
}

fn bytes(value: Value) -> Option<Vec<u8>> {
    FromValue::from_value(value).expect("an option<list<u8>>")
}
