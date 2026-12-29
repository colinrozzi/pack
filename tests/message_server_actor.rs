//! CI guard for the canonical stateful message-server actor
//! (`packs/message-server-actor`) — the reference for a typed-actor-state
//! guest with state-threaded handlers, including the multi-return shape
//! (`Result<(State, (Response,)), String>`).
//!
//! Building it here keeps the shape honest — the state-mode return spelling
//! can't silently drift.

mod common;
use common::build_pack;

#[test]
fn message_server_actor_compiles() {
    build_pack("message-server-actor");
}
