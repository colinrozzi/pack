//! The CGRF decoder bounds what it allocates and how deep it recurses by the
//! input it was given (ticket 0321). It used to size buffers from counts read
//! out of the input before checking them: a node claiming ~4G record fields
//! asked for ~265 GB and, where memory isn't overcommitted (server2, server3),
//! aborted the whole process. And it recursed as deep as the value nested, so a
//! long chain of nodes overflowed the stack.
//!
//! Both decoders are tested: packr-abi's (what Theater uses, via packr-core)
//! and the umbrella crate's own copy in `packr::abi`.
//!
//! These tests must run where a huge allocation fails rather than being
//! granted lazily: CI's runners. Locally, `ulimit -v 8000000` first.

use packr::abi::{encode, GraphBuffer, Node, NodeKind, Value, ValueType, MAX_DECODE_DEPTH};

type Decode = fn(&[u8]) -> Result<Value, String>;

/// packr-abi's decoder and the umbrella's, by name.
fn decoders() -> [(&'static str, Decode); 2] {
    [
        ("packr_abi", |b| {
            packr_abi::decode(b).map_err(|e| format!("{e:?}"))
        }),
        ("packr::abi", |b| {
            packr::abi::decode(b).map_err(|e| format!("{e:?}"))
        }),
    ]
}

/// Every decoder refuses `bytes`.
fn all_refuse(bytes: &[u8], label: &str) {
    for (name, decode) in decoders() {
        assert!(decode(bytes).is_err(), "{name}: {label}");
    }
}

/// Every decoder reads `bytes` as `value`.
fn all_read(bytes: &[u8], value: &Value) {
    for (name, decode) in decoders() {
        assert_eq!(decode(bytes).as_ref(), Ok(value), "{name}");
    }
}

fn graph(root: u32, nodes: Vec<(NodeKind, Vec<u8>)>) -> Vec<u8> {
    GraphBuffer {
        root,
        nodes: nodes
            .into_iter()
            .map(|(kind, payload)| Node { kind, payload })
            .collect(),
    }
    .to_bytes()
}

fn u32s(xs: &[u32]) -> Vec<u8> {
    xs.iter().flat_map(|x| x.to_le_bytes()).collect()
}

const HUGE: u32 = u32::MAX;

// A count no input this size could hold is refused before anything is
// allocated, for every node kind that carries one.
#[test]
fn rejects_counts_the_input_cannot_hold() {
    let string = |s: &str| [u32s(&[s.len() as u32]), s.as_bytes().to_vec()].concat();
    let cases: Vec<(&str, NodeKind, Vec<u8>)> = vec![
        // [elem tag][count][data]
        (
            "array of s32",
            NodeKind::Array,
            [vec![0x02], u32s(&[HUGE])].concat(),
        ),
        (
            "array of u8",
            NodeKind::Array,
            [vec![0x0C], u32s(&[HUGE])].concat(),
        ),
        // [elem tag][count][children]
        ("list", NodeKind::List, [vec![0x06], u32s(&[HUGE])].concat()),
        // [name][count][names][children]
        (
            "record",
            NodeKind::Record,
            [string("r"), u32s(&[HUGE])].concat(),
        ),
        // [count][children]
        ("tuple", NodeKind::Tuple, u32s(&[HUGE])),
        // [key tag][value tag][count][pairs]
        (
            "map",
            NodeKind::Map,
            [vec![0x06, 0x02], u32s(&[HUGE])].concat(),
        ),
        // [elem tag][count][children]
        ("set", NodeKind::Set, [vec![0x02], u32s(&[HUGE])].concat()),
        // [type name][case name][tag][count][children]
        (
            "variant",
            NodeKind::Variant,
            [string("v"), string("c"), u32s(&[0, HUGE])].concat(),
        ),
        // a tuple type tag inside a list's element type: [0x0B][count][tags]
        (
            "tuple type tag",
            NodeKind::List,
            [vec![0x0B], u32s(&[HUGE])].concat(),
        ),
    ];
    for (label, kind, payload) in cases {
        all_refuse(&graph(0, vec![(kind, payload)]), label);
    }
}

// A header claiming more nodes than the input has room for (8 bytes each).
#[test]
fn rejects_a_node_count_the_input_cannot_hold() {
    let mut bytes = graph(0, vec![(NodeKind::Bool, vec![1])]);
    bytes[8..12].copy_from_slice(&5_000_000u32.to_le_bytes());
    all_refuse(&bytes, "node count");
}

// A count that does fit still decodes: the bound is on the input, not a limit
// on real values.
#[test]
fn decodes_counts_that_fit() {
    for value in [
        Value::List {
            elem_type: ValueType::String,
            items: (0..1000).map(|i| Value::String(i.to_string())).collect(),
        },
        Value::Bytes(vec![7; 100_000]),
        Value::List {
            elem_type: ValueType::S64,
            items: (0..1000).map(Value::S64).collect(),
        },
        Value::Tuple(vec![]),
        Value::Record {
            type_name: "r".into(),
            fields: (0..100).map(|i| (format!("f{i}"), Value::S32(i))).collect(),
        },
    ] {
        all_read(&encode(&value).unwrap(), &value);
    }
}

/// Run `f` on a thread with a large stack: at the depth limit, a debug build's
/// frames (16-32 KB a level) outgrow the test harness's 2 MB threads, though a
/// release build's fit easily.
fn deep(f: impl FnOnce() + Send + 'static) {
    std::thread::Builder::new()
        .stack_size(64 << 20)
        .spawn(f)
        .unwrap()
        .join()
        .unwrap();
}

fn nested_lists(depth: usize) -> Value {
    let mut v = Value::S32(1);
    let mut ty = ValueType::S32;
    for _ in 0..depth {
        v = Value::List {
            elem_type: ty.clone(),
            items: vec![v],
        };
        ty = ValueType::List(Box::new(ty));
    }
    v
}

// Nesting up to the limit decodes; past it is refused, not a stack overflow.
#[test]
fn bounds_value_depth() {
    deep(bounds_value_depth_inner);
}

fn bounds_value_depth_inner() {
    let tuples = |depth: usize| {
        let mut v = Value::S32(1);
        for _ in 0..depth {
            v = Value::Tuple(vec![v]);
        }
        v
    };
    let ok = tuples(MAX_DECODE_DEPTH);
    all_read(&encode(&ok).unwrap(), &ok);
    all_refuse(
        &encode(&tuples(MAX_DECODE_DEPTH + 1)).unwrap(),
        "one too deep",
    );
    // A chain far past the limit, built by hand (each tuple holds the node before
    // it): this is the shape that overflowed the stack.
    let n = 200_000u32;
    let mut nodes = vec![(NodeKind::S32, 1i32.to_le_bytes().to_vec())];
    for i in 1..n {
        nodes.push((NodeKind::Tuple, u32s(&[1, i - 1])));
    }
    all_refuse(&graph(n - 1, nodes), "a 200k chain");
}

// Type tags nest too (`list<list<...>>`); a deep one is refused.
#[test]
fn bounds_type_tag_depth() {
    deep(bounds_type_tag_depth_inner);
}

fn bounds_type_tag_depth_inner() {
    // a list node whose element type is 100k nested list tags, then s32
    let mut tag = vec![0x07u8; 100_000];
    tag.push(0x02);
    all_refuse(
        &graph(0, vec![(NodeKind::List, [tag, u32s(&[0])].concat())]),
        "deep tag",
    );
    // nested values whose type tags grow with them still decode near the limit
    let ok = nested_lists(MAX_DECODE_DEPTH / 2);
    all_read(&encode(&ok).unwrap(), &ok);
}

// ---- fuzzing ------------------------------------------------------------------
//
// Random values, then random mutations of their encodings. decode must answer,
// Ok or Err: never panic, overflow the stack, or ask for memory the input
// can't account for (which aborts the test on CI). Every unmutated value
// round-trips. FUZZ_SEED and FUZZ_CASES override.

struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        // xorshift64*
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        self.0.wrapping_mul(0x2545F4914F6CDD1D)
    }
    fn below(&mut self, n: usize) -> usize {
        (self.next() % n.max(1) as u64) as usize
    }
}

fn random_value(rng: &mut Rng, depth: usize) -> Value {
    let leaf = depth >= 4 || rng.below(3) == 0;
    if leaf {
        return match rng.below(7) {
            0 => Value::S32(rng.next() as i32),
            1 => Value::S64(rng.next() as i64),
            2 => Value::Bool(rng.below(2) == 1),
            3 => Value::String(["", "a", "λ🌍", "hello"][rng.below(4)].into()),
            4 => Value::U8(rng.next() as u8),
            5 => Value::F64(rng.below(1000) as f64 / 8.0),
            _ => Value::Bytes((0..rng.below(20)).map(|_| rng.next() as u8).collect()),
        };
    }
    match rng.below(6) {
        0 => Value::Tuple(
            (0..rng.below(4))
                .map(|_| random_value(rng, depth + 1))
                .collect(),
        ),
        1 => Value::List {
            elem_type: ValueType::String,
            items: (0..rng.below(4))
                .map(|i| Value::String(format!("s{i}")))
                .collect(),
        },
        2 => Value::Record {
            type_name: "r".into(),
            fields: (0..rng.below(4))
                .map(|i| (format!("f{i}"), random_value(rng, depth + 1)))
                .collect(),
        },
        3 => Value::Option {
            inner_type: ValueType::S32,
            value: (rng.below(2) == 1).then(|| Box::new(Value::S32(rng.next() as i32))),
        },
        4 => Value::Result {
            ok_type: ValueType::S32,
            err_type: ValueType::String,
            value: if rng.below(2) == 1 {
                Ok(Box::new(Value::S32(1)))
            } else {
                Err(Box::new(Value::String("e".into())))
            },
        },
        _ => Value::Variant {
            type_name: "v".into(),
            case_name: "c".into(),
            tag: rng.below(3),
            payload: (0..rng.below(3))
                .map(|_| random_value(rng, depth + 1))
                .collect(),
        },
    }
}

fn mutate(rng: &mut Rng, good: &[u8]) -> Vec<u8> {
    let mut b = good.to_vec();
    for _ in 0..1 + rng.below(3) {
        let n = b.len().max(1);
        match rng.below(5) {
            0 if !b.is_empty() => {
                let i = rng.below(n);
                b[i] ^= 1 << rng.below(8);
            }
            1 if !b.is_empty() => {
                let i = rng.below(n);
                b[i] = rng.next() as u8;
            }
            2 => b.truncate(rng.below(n + 1)),
            3 => b.extend((0..1 + rng.below(8)).map(|_| rng.next() as u8)),
            _ if b.len() >= 4 => {
                // counts, lengths and indices are u32s: the interesting values
                let i = rng.below(b.len() - 3);
                let len = b.len() as u32;
                let v = [0, 1, 2, len, u32::MAX, u32::MAX / 4, 0x8000_0000][rng.below(7)];
                b[i..i + 4].copy_from_slice(&v.to_le_bytes());
            }
            _ => {}
        }
    }
    b
}

#[test]
fn fuzz_decode_always_answers() {
    let seed: u64 = std::env::var("FUZZ_SEED")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(0x0321_c0de);
    let cases: usize = std::env::var("FUZZ_CASES")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(20_000);
    let mut rng = Rng(seed);
    for case in 0..cases {
        let value = random_value(&mut rng, 0);
        let good = encode(&value).unwrap();
        let bad = mutate(&mut rng, &good);
        for (name, decode) in decoders() {
            assert_eq!(
                decode(&good).as_ref(),
                Ok(&value),
                "{name} case {case} (FUZZ_SEED={seed}) round trip"
            );
            // Ok or Err are both fine; returning at all is the point
            let _ = decode(&bad);
        }
    }
}

// ---- shared nodes (lux on #138) -------------------------------------------
//
// A node referenced twice was decoded once and cloned at each reference, so 40
// tuples each holding the previous one twice describe 2^40 values: an abort.
// `decode` refuses shared nodes (no encoder writes them); `decode_shared`
// accepts them within a budget of values per input node.

/// Node 0 a string; node i a tuple holding node i-1 twice.
fn doubling_dag(levels: u32) -> Vec<u8> {
    let mut nodes = vec![(NodeKind::String, [u32s(&[1]), b"x".to_vec()].concat())];
    for i in 1..=levels {
        nodes.push((NodeKind::Tuple, u32s(&[2, i - 1, i - 1])));
    }
    graph(levels, nodes)
}

#[test]
fn refuses_shared_nodes() {
    all_refuse(&doubling_dag(40), "a 40-level doubling DAG");
    all_refuse(&doubling_dag(1), "one shared node");
}

#[test]
fn decode_shared_bounds_the_expansion() {
    // 2^40 values from 41 nodes: past the budget, refused without building them
    assert!(packr_abi::decode_shared(&doubling_dag(40)).is_err());
    // a small DAG within the budget decodes, each reference a full copy
    let x = || Value::String("x".into());
    let pair = |v: Value| Value::Tuple(vec![v.clone(), v]);
    assert_eq!(
        packr_abi::decode_shared(&doubling_dag(2)).unwrap(),
        pair(pair(x()))
    );
}
