//! Regression bench for the mailbox `load_state` decode hang (the mail-spine
//! 0.10.2 prod incident): a mailbox actor restoring a large accumulated
//! `MailboxState { address, messages: Vec<Message> }` from the store hung the
//! whole spine.
//!
//! The old decoder's `cache.insert(value.clone())` deep-cloned EVERY node's
//! subtree into the cache: a storm of allocations and ~2-3x peak bytes. Against a
//! guest's CAPPED dlmalloc heap (internalize disables `memory.grow`) that blowup
//! was the plausible spin. The fixed decoder caches only shared (multi-parent)
//! nodes, so a tree clones NOTHING.
//!
//! The assertions are on what decode allocates, which is the same on every run
//! and machine: how many allocations, their total bytes (decode copies into fresh
//! buffers, so extra copies show up here), and the peak. Time is printed, never
//! asserted: on a shared runner it says more about the runner (t-72e694). Work
//! that allocates nothing, such as rescanning a list, is caught by counting
//! instructions instead, in the root crate's `tests/decode_instructions.rs`.
//!
//! Run: `cargo test -p packr-abi --test mailbox_decode_bench -- --nocapture`

use packr_abi::{decode, encode, Value, ValueType};
use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;
use std::time::Instant;

/// What a thread has allocated. Growing a buffer counts as allocating all of its
/// new size (`GlobalAlloc::realloc`'s default), since that may copy all of it.
#[derive(Clone, Copy)]
struct Counts {
    allocs: u64,
    /// Every byte allocated, whether or not it was freed since.
    bytes: u64,
    /// Bytes allocated and not freed. Negative if this thread freed another's.
    live: i64,
    /// The most `live` has been.
    peak: i64,
}

thread_local! {
    // Per thread, so the test harness's other threads can't change a count.
    static COUNTS: Cell<Counts> = const {
        Cell::new(Counts { allocs: 0, bytes: 0, live: 0, peak: 0 })
    };
}

struct Counting;

unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        let p = System.alloc(layout);
        if !p.is_null() {
            let mut c = COUNTS.get();
            c.allocs += 1;
            c.bytes += layout.size() as u64;
            c.live += layout.size() as i64;
            c.peak = c.peak.max(c.live);
            COUNTS.set(c);
        }
        p
    }
    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        let mut c = COUNTS.get();
        c.live -= layout.size() as i64;
        COUNTS.set(c);
        System.dealloc(ptr, layout);
    }
}

#[global_allocator]
static A: Counting = Counting;

/// Run `f`, and count what it allocates, over what was live before it.
fn counted<T>(f: impl FnOnce() -> T) -> (T, Counts) {
    let before = COUNTS.get();
    COUNTS.set(Counts {
        peak: before.live,
        ..before
    });
    let out = f();
    let after = COUNTS.get();
    let counts = Counts {
        allocs: after.allocs - before.allocs,
        bytes: after.bytes - before.bytes,
        live: after.live - before.live,
        peak: after.peak - before.live,
    };
    (out, counts)
}

fn big_body(body_len: usize) -> String {
    const ALPHABET: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    (0..body_len)
        .map(|i| ALPHABET[i % ALPHABET.len()] as char)
        .collect()
}

/// One `Message` record — the exact field set the inbox mailbox actor persists.
fn message(id: u64, body: &str) -> Value {
    Value::Record {
        type_name: "message".into(),
        fields: vec![
            ("id".into(), Value::U64(id)),
            ("from".into(), Value::String("sender@example.com".into())),
            ("to".into(), Value::String("mailbox@example.com".into())),
            (
                "subject".into(),
                Value::String(format!("Subject line {id}")),
            ),
            ("body".into(), Value::String(body.into())),
            ("received_at".into(), Value::U64(1_700_000_000 + id)),
            (
                "message_id".into(),
                Value::String(format!("<{id}@example.com>")),
            ),
            ("in_reply_to".into(), Value::String(String::new())),
            ("references".into(), Value::String(String::new())),
            (
                "thread_id".into(),
                Value::String(format!("<{id}@example.com>")),
            ),
        ],
    }
}

fn mailbox_state(n: u64, body_len: usize) -> Value {
    let body = big_body(body_len);
    let messages: Vec<Value> = (0..n).map(|id| message(id, &body)).collect();
    Value::Record {
        type_name: "mailbox-state".into(),
        fields: vec![
            (
                "address".into(),
                Value::String("mailbox@example.com".into()),
            ),
            (
                "messages".into(),
                Value::List {
                    elem_type: ValueType::Record("message".into()),
                    items: messages,
                },
            ),
        ],
    }
}

#[test]
fn mailbox_decode_sweep_is_linear() {
    // Without a body the nodes are most of the work; with one, the text is.
    for body in [0, 4096] {
        eprintln!("\n=== mailbox load_state decode sweep (body={body}B) ===");
        eprintln!(
            " {:>6} | {:>10} | {:>10} | {:>8} | {:>10} | {:>11} | {:>9}",
            "msgs", "bytes", "decode", "ns/byte", "allocs", "alloc bytes", "peak"
        );

        let mut smallest: Option<[f64; 3]> = None;
        for n in [50u64, 100, 200, 400, 800, 1600] {
            let value = mailbox_state(n, body);
            let bytes = encode(&value).expect("encode");

            let t = Instant::now();
            let (decoded, counts) = counted(|| decode(&bytes).expect("decode"));
            let elapsed = t.elapsed();

            assert_eq!(decoded, value, "round-trip mismatch at n={n}");
            eprintln!(
                " {:>6} | {:>10} | {:>7} µs | {:>8.2} | {:>10} | {:>11} | {:>6} KB",
                n,
                bytes.len(),
                elapsed.as_micros(),
                elapsed.as_nanos() as f64 / bytes.len() as f64,
                counts.allocs,
                counts.bytes,
                counts.peak / 1024
            );

            // Linear: a message costs no more in a big mailbox than in the
            // smallest. Quadratic work would cost up to 32x more. The 5% is for
            // what isn't per message, such as ids getting longer.
            let costs = [
                counts.allocs as f64,
                counts.bytes as f64,
                counts.peak as f64,
            ]
            .map(|cost| cost / n as f64);
            let smallest = *smallest.get_or_insert(costs);
            for (what, (cost, base)) in ["allocations", "bytes allocated", "peak bytes"]
                .iter()
                .zip(costs.into_iter().zip(smallest))
            {
                assert!(
                    cost <= base * 1.05,
                    "decode super-linear (body={body}): {what} per message went from \
                     {base:.0} at n=50 to {cost:.0} at n={n}"
                );
            }

            // No clones: decode holds the input's nodes and the value it builds
            // from them, about 2x the value, plus some bookkeeping (2.2x in all).
            // Caching every node, as the old decoder did, is linear here too, so
            // only this catches it.
            let ratio = counts.bytes as f64 / counts.live as f64;
            assert!(
                ratio < 2.5,
                "decode allocated {ratio:.1}x the value it built at n={n} (body={body}): \
                 is it cloning subtrees?"
            );
        }
    }
}
