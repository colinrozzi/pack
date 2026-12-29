//! CI guard for the canonical `packr-guest` 0.18 "hello" actor
//! (`packs/hello`) — the reference shape guests mirror when adopting 0.18.
//!
//! Building it here keeps the reference honest: if the guest API drifts, this
//! fails, so the canonical example can't silently rot (which is exactly how the
//! out-of-CI CLI templates broke).

mod common;
use common::build_pack;

#[test]
fn hello_actor_compiles() {
    build_pack("hello");
}
