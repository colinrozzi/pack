//! A pack whose Rust functions don't match its pact doesn't build.
//!
//! `pack_types!` publishes an interface, and the hash others link against. If the
//! code implements something else, that is a lie which used to show only when a
//! call failed to decode.

#[path = "common/source_pack.rs"]
mod source_pack;

use source_pack::SourcePack;

/// What every one of these packs starts with.
const USE: &str = "
use alloc::{boxed::Box, collections::{BTreeMap, BTreeSet}, string::String, vec::Vec};
use packr_guest::{export, import, import_from, pack_types, GraphValue, Value};
";

fn pack(name: &'static str, source: &str) -> SourcePack {
    SourcePack::new(name, &format!("{USE}\n{source}"))
}

/// The build fails, with one error for each of `messages` and no other.
#[track_caller]
fn assert_errors(error: &str, messages: &[&str]) {
    for message in messages {
        assert!(error.contains(message), "no `{message}` in:\n{error}");
    }
    let count = error.matches("error[E").count();
    assert_eq!(count, messages.len(), "other errors too:\n{error}");
}

#[test]
fn an_export_that_does_not_match_the_pact_is_an_error() {
    let pack = pack(
        "signatures-export",
        r#"
pack_types! {
    record point { x: s32, y: s32 }
    record line { from: point, to: point }
    variant shape { circle(f64), empty }
    enum color { red, green }
    exports {
        one: func(n: string) -> string,
        ret: func(n: s64) -> string,
        few: func(a: s64, b: s64) -> s64,
        deep: func(a: list<list<string>>) -> s64,
        m { grouped: func(n: s64) -> s64 }
        ns:pkg/iface.dotted: func(n: s64) -> s64,
        no-result: func(n: s64),
        field-type: func(p: point) -> s64,
        field-name: func(p: point) -> s64,
        nested: func(l: line) -> s64,
        case-payload: func(s: shape) -> s64,
        case-order: func(c: color) -> s64,
        fine: func(n: s64) -> s64,
    }
}
#[export] fn one(n: i64) -> i64 { n }
#[export] fn ret(n: i64) -> i64 { n }
#[export] fn few(a: i64) -> i64 { a }
#[export] fn deep(a: Vec<Vec<i64>>) -> i64 { 0 }
#[export] fn grouped(n: i32) -> i64 { 0 }
#[export(name = "ns:pkg/iface.dotted")] fn dotted(n: i32) -> i64 { 0 }
#[export(name = "no-result")] fn no_result(n: i64) -> i64 { n }
#[export] fn fine(n: i64) -> i64 { n }

#[derive(GraphValue)] #[graph(crate = "packr_guest::composite_abi")]
struct WrongType { x: i32, y: i64 }
#[derive(GraphValue)] #[graph(crate = "packr_guest::composite_abi")]
struct WrongName { x: i32, z: i32 }
#[derive(GraphValue)] #[graph(crate = "packr_guest::composite_abi")]
struct Line { from: WrongType, to: WrongType }
#[derive(GraphValue)] #[graph(crate = "packr_guest::composite_abi")]
enum Shape { Circle(f32), Empty }
#[derive(GraphValue)] #[graph(crate = "packr_guest::composite_abi")]
enum Color { Green, Red }

#[export(name = "field-type")] fn field_type(p: WrongType) -> i64 { 0 }
#[export(name = "field-name")] fn field_name(p: WrongName) -> i64 { 0 }
#[export] fn nested(l: Line) -> i64 { 0 }
#[export(name = "case-payload")] fn case_payload(s: Shape) -> i64 { 0 }
#[export(name = "case-order")] fn case_order(c: Color) -> i64 { 0 }
"#,
    );
    assert_errors(
        &pack.build_error(),
        &[
            "`one` doesn't match the pact: the pact says `func(n: string) -> string`, \
             but the Rust function is `fn one(n: i64) -> i64`",
            "`ret` doesn't match",
            "`few` doesn't match",
            "`deep` doesn't match",
            "`m.grouped` doesn't match",
            "`ns:pkg/iface.dotted` doesn't match",
            "`no-result` doesn't match",
            "`field-type` doesn't match",
            "`field-name` doesn't match",
            "`nested` doesn't match",
            "`case-payload` doesn't match",
            "`case-order` doesn't match",
        ],
    );
}

#[test]
fn an_export_that_nothing_implements_is_an_error() {
    let pack = pack(
        "signatures-missing",
        r#"
pack_types! {
    exports {
        here: func() -> s64,
        gone: func() -> s64,
        math { double: func(n: s64) -> s64 }
        ns:pkg/iface.kebab-name: func() -> s64,
    }
}
#[export] fn here() -> i64 { 1 }
// Exported as `kebab_name`, which isn't what the pact calls it.
#[export] fn kebab_name() -> i64 { 1 }
"#,
    );
    assert_errors(
        &pack.build_error(),
        &[
            "the pact exports `gone`, but no #[export] function has that name",
            "the pact exports `math.double`, but no #[export] function has that name",
            "the pact exports `ns:pkg/iface.kebab-name`, but no #[export] function has that name",
        ],
    );
}

#[test]
fn an_import_that_does_not_match_the_pact_is_an_error() {
    let pack = pack(
        "signatures-import",
        r#"
pack_types! {
    imports {
        ns:pkg/host { log: func(msg: string), now: func() -> u64 }
        math { double: func(n: s64) -> s64 }
    }
}
#[import(module = "ns:pkg/host", name = "log")] fn log(msg: i64);
#[import(module = "ns:pkg/host")] fn now() -> i64;
#[import_from("math", name = "double")] fn twice(n: i64, m: i64) -> i64;
"#,
    );
    assert_errors(
        &pack.build_error(),
        &[
            "`ns:pkg/host.log` doesn't match the pact: the pact says `func(msg: string)`, \
             but the Rust function is `fn log(msg: i64)`",
            "`ns:pkg/host.now` doesn't match",
            "`math.double` doesn't match",
        ],
    );
}

/// Everything here says what its pact says, or doesn't say enough to tell.
#[test]
fn signatures_that_match_build() {
    pack(
        "signatures-match",
        r#"
pack_types! {
    type s
    type id = string
    record point { x: s32, y-pos: s32 }
    record pair<a, b> { first: a, second: b }
    variant tree { leaf(point), dir(list<self>), pair-of(tuple<s64, s64>), empty }
    enum color { red, dark-green }
    flags perms { read, write }
    imports {
        host {
            log: func(msg: string),
            send: func(to: string, data: list<u8>) -> result<_, string>,
            get: func(x: s) -> s,
            never-used: func() -> s64,
        }
    }
    exports {
        scalars: func(a: bool, b: u8, c: u16, d: u32, e: u64, f: s8, g: s16, h: s32, i: s64, j: f32, k: f64, l: char) -> string,
        containers: func(a: list<u8>, b: option<string>, c: map<string, s32>, d: set<string>, e: tuple<u8, string>, f: list<u8>) -> result<_, string>,
        types: func(p: point, t: tree, c: color, g: pair<s64, string>, i: id) -> result<tree, color>,
        dynamic: func(x: s64) -> string,
        whole-list: func(a: s64, b: string) -> s64,
        as-tuple: func(a: s64, b: string) -> s64,
        any-pact: func(a: value) -> value,
        by-hand: func(a: point, b: list<point>, c: perms) -> point,
        nothing: func(),
        generic: func(x: s) -> s,
        lenient: func(p: point) -> s64,
        a.init: func() -> s64,
        b.init: func() -> string,
        elsewhere: func(n: s64) -> s64,
    }
}
macro_rules! graph { ($($item:item)*) => { $(
    #[derive(GraphValue)] #[graph(crate = "packr_guest::composite_abi")] $item
)* } }
graph! {
    pub struct Point { x: i32, y_pos: i32 }
    pub struct Pair<A, B> { first: A, second: B }
    pub enum Tree { Leaf(Point), Dir(Vec<Tree>), PairOf((i64, i64)), Empty }
    pub enum Color { Red, DarkGreen }
    // Types that refer to each other are fine too.
    pub enum Expr { Lit(Lit), Neg(Box<Expr>) }
    pub struct Lit { quoted: Vec<Expr> }
}
/// Reads a record with fields it doesn't know, and defaults ones that are missing.
#[derive(GraphValue)] #[graph(crate = "packr_guest::composite_abi", forward_compatible)]
pub struct Lenient { x: i32, added: Option<String> }

/// A type whose conversions are written by hand: nothing says what it looks like.
pub struct ByHand(Value);
impl From<ByHand> for Value { fn from(v: ByHand) -> Value { v.0 } }
impl TryFrom<Value> for ByHand {
    type Error = packr_guest::ConversionError;
    fn try_from(v: Value) -> Result<Self, Self::Error> { Ok(ByHand(v)) }
}

#[export] fn scalars(a: bool, b: u8, c: u16, d: u32, e: u64, f: i8, g: i16, h: i32, i: i64, j: f32, k: f64, l: char) -> String { String::new() }
#[export] fn containers(a: Vec<u8>, b: Value, c: BTreeMap<String, i32>, d: BTreeSet<String>, e: (u8, String), f: [u8; 4]) -> Result<(), String> { Ok(()) }
#[export] fn types(p: Point, t: Tree, c: Color, g: Pair<i64, String>, i: String) -> Value { p.into() }
#[export] fn dynamic(x: Value) -> Value { x }
#[export(name = "whole-list")] fn whole_list(all: Value) -> i64 { 0 }
#[export(name = "as-tuple")] fn as_tuple(all: (i64, String)) -> i64 { 0 }
#[export(name = "any-pact")] fn any_pact(a: i64) -> Expr { Expr::Lit(Lit { quoted: Vec::new() }) }
#[export(name = "by-hand")] fn by_hand(a: ByHand, b: ByHand, c: ByHand) -> ByHand { a }
#[export] fn nothing() -> () {}
#[export] fn generic(x: i64) -> i64 { x }
#[export] fn lenient(p: Lenient) -> i64 { 0 }
#[export(name = "a.init")] fn a_init() -> i64 { 0 }
#[export(name = "b.init")] fn b_init() -> String { String::new() }
mod inner {
    #[packr_guest::export] fn elsewhere(n: i64) -> i64 { n }
}
#[export] fn not_in_the_pact(n: i64) -> i64 { n }

#[import(module = "host", name = "log")] fn log(msg: &str);
#[import(module = "host", name = "log")] fn log_again(msg: String);
/// Drops the result.
#[import_from("host")] fn send(to: String, data: Vec<u8>);
#[import_from("host")] fn get(x: i64) -> i64;
#[import(module = "host")] fn undeclared(x: i64) -> i64;
"#,
    )
    .build();
}

/// `state = "..."`: the state is the actor's own, and the pact may leave it out of
/// the result.
#[test]
fn state_exports_are_checked() {
    let source = |result: &str| {
        format!(
            r#"
pack_types! {{ exports {{
    whole: func(state: value, n: s64) -> result<tuple<value, string>, string>,
    output: func(state: value, n: s64) -> {result},
}} }}
#[derive(GraphValue)] #[graph(crate = "packr_guest::composite_abi")]
struct St {{ n: i64 }}
#[export(state = "St")] fn whole(s: St, n: i64) -> Result<(St, String), String> {{ Ok((s, String::new())) }}
#[export(state = "St")] fn output(s: St, n: i64) -> Result<(St, String), String> {{ Ok((s, String::new())) }}
"#
        )
    };
    pack("signatures-state", &source("result<string, string>")).build();
    let error = pack("signatures-state-wrong", &source("result<s64, string>")).build_error();
    assert_errors(&error, &["`output` doesn't match"]);
}

#[test]
fn async_exports_count_as_implementations() {
    SourcePack::new(
        "signatures-async",
        "packr_guest::pack_types! { exports { run: func(n: s64) -> s64 } }
         const _: () = ();
         mod actor {
             #[packr_guest::async_export]
             async fn run(input: packr_guest::Value) -> packr_guest::Value { input }
         }",
    )
    .build();
}

/// The macros that read the `pact/` directory check against it.
#[test]
fn the_pact_directory_is_checked() {
    let source = r#"
#[export] fn run(n: i64) -> i64 { n }
#[export(pact = "actor.stop")] fn stop(why: i64) -> bool { true }
#[import(pact = "host.log")] fn log(msg: i64);
"#;
    let pact = |run: &str, stop: &str, log: &str| {
        format!(
            "interface actor {{ variant why {{ bad, nested(list<why>) }} run: func(n: {run}) -> {run} stop: func(w: {stop}) -> bool }}
             interface host {{ log: func(msg: {log}) }}
             world w {{ import host export actor }}"
        )
    };
    let good = pack("signatures-dir", source);
    good.write("pact/world.pact", &pact("s64", "s64", "s64"));
    good.build();

    let bad = pack("signatures-dir-wrong", source);
    bad.write("pact/world.pact", &pact("string", "why", "string"));
    assert_errors(
        &bad.build_error(),
        &[
            "`actor.run` doesn't match",
            "`actor.stop` doesn't match",
            "`host.log` doesn't match",
        ],
    );
}

#[test]
fn a_world_export_that_nothing_implements_is_an_error() {
    let pack = pack(
        "signatures-world",
        "packr_guest::world! { world w { export run: func(n: s64) -> s64 export stop: func() -> bool } }
         #[export] fn run(n: i64) -> i64 { n }",
    );
    assert_errors(
        &pack.build_error(),
        &["the pact exports `stop`, but no #[export] function has that name"],
    );
}
