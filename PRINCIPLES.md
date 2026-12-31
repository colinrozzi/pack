# Principles

The decisions that shape pack, with the reason for each, so they don't have to be found
again. Judge a change, and a ticket, by these. When a change makes a new decision of this
kind, add it here in the same PR.

Each one says what was decided, why, what it means in practice, and where it was decided.

## What pack is for

pack is a system like the WebAssembly Component Model, with nice things the component
model lacks, such as recursive data types.

*Colin, 2026-12-25.*

## What packr builds is a pack

The thing `packr` builds is called a **pack**, not a "packr package". A pack is named
`pack:<name>@<version>`, or by its content, `pack:sha256:<hex>`. The app to distribute
packs is [colinrozzi/pack-registry](https://github.com/colinrozzi/pack-registry).

**Why:** "saying packr packages all the time is crazy".

**So:** say "pack" in code, messages and docs. "Package" is for other things that have the
name: a Cargo or nix package, or the `package` in a Pact path (`namespace:package/interface`).
`packr` stays the tool's name, and its crates keep theirs.

*Colin, 2026-12-28.*

## Compose links what has one answer

`packr compose` links an import by itself when exactly one other component exports it. When
several do, it stops and names them. An explicit link always wins.

**Why:** both users of compose, ntwk and wisp, had written code to generate these links,
because every function needed its own. But a guess between two providers would be a wrong
composite that looks right.

**So:** compose never picks by order, or by a bare function name that no pact puts in the
interface. What it can't settle is an error that says what to write, or, when nothing
exports it, an import left for the host.

*Decided in building, ticket t-760c94, 2026-12-29.*

## A small type system

Pact's types describe the data that crosses the boundary between wasm guests: data types,
first-order generics, and interfaces made of function signatures. Traits, higher-kinded
types, coherence and written transforms aren't being built.

**Why:** they aren't needed for the goal above, and the old design that had them described
much more than the code did.

**So:** a type-system feature has to serve the goal, data crossing a boundary. Larger
designs go in [docs/TYPE-SYSTEM-IDEAS.md](docs/TYPE-SYSTEM-IDEAS.md), marked as ideas.
Type parameters can't be constrained: the constraint was never checked, so it was removed,
not enforced (#152).

*Decided 2026-12-25 (tickets t-099d9f, t-fd71c9).*

## Docs describe what exists

[docs/TYPE-SYSTEM.md](docs/TYPE-SYSTEM.md) describes only what is implemented, and a test
parses every `pact` block in it. Retired designs are labelled as such (#151).

**Why:** the old type-system doc described a design that didn't exist, as if it did, and
the README described commands that had been removed.

**So:** when a change removes or changes a feature, its docs change in the same PR. Ideas
are welcome, in a document marked as ideas.

*Decided 2026-12-25 (#151, #152, #154).*

## Doc examples are compiled

Every Rust example in a doc comment, and in the guides `docs/generics.md` and
`docs/INTERFACE-HASHING.md`, is compiled by `cargo test`. None is marked `ignore`, which
`tests/doc_examples.rs` checks.

**Why:** all but one were `ignore`d, so nothing noticed when they named an API that had
been removed, or had never existed.

**So:** an example that can't run in a test is `no_run`, with the lines it needs hidden
behind `# `. One that compiles only for wasm32 is compiled there, in its own CI step.
Design sketches (`docs/DESIGN.md`, `docs/engine-axis.md`) aren't covered.

*Decided in building, ticket t-8c70d6, 2026-12-31. The ticket asked that CI fail when a doc
example stops compiling.*

## A wrong pact fails the build; an unknown one doesn't

If a pack's code can't be what its pact says, the pack doesn't build, and the error shows
both. If the macros can't tell, because a type is `Value` or its conversions are written by
hand, they accept it.

**Why:** a pact that its code doesn't follow is a wrong interface with a valid hash: others
link to it, and it fails at the first call. But an error about correct code would make
people turn the check off or work around it. This follows "generally, I am
open to being more permissive until we need to lock down" (Colin, 2026-12-27).

**So:** a new check of this kind reports only what is certainly wrong, and has a test of
correct code that must keep building (`signatures_that_match_build` in
`tests/signatures.rs`). A new way to define a guest type should say what the type looks
like (`HasShape` in `packr-abi`), so it is checked too.

*Decided in building, 2026-12-29 (tickets t-2671e4, t-c8810b).*

## Each format has one implementation

The Graph ABI is encoded and decoded in `packr-abi`, and a pack's metadata is read in
`packr-core`. The `packr` crate re-exports them, and adds only what they don't have.

**Why:** `packr` had copies of both, so each fix had to be made twice. One wasn't: only
`packr`'s reader kept a pack's interfaces in order, and `packr-core`'s, which Theater uses,
changed the order on every run.

**So:** when `packr` needs something a lower crate lacks, add it there and re-export it.
`tests/one_codec.rs` doesn't compile if `packr` gets a type of its own again.

*Decided in building, 2026-12-31 (ticket t-413c9d).*

## A test that can't run fails

A test whose fixture won't build, or whose tool is missing, fails. It never skips quietly,
or runs against an old build. The tools the tests need, such as binaryen, are pinned in the
dev shell.

**Why:** compose tests used to pass on a stale wasm, or print SKIP and pass, so they could
hide a broken pack.

*Decided 2026-12-25 (tickets t-2b38f4, t-38e611; #153).*

## A performance test asserts what is the same on every run

A test of how decode, or anything else, scales asserts on counts: allocations,
bytes, instructions run. Time may be printed, never asserted.

**Why:** a wall-clock check of decode's linearity turned main red when nothing was wrong.
Time on a shared runner is unreliable.

**So:** when such a test fails on time, don't widen the threshold; find a count that would
catch the problem. `mailbox_decode_bench.rs` counts allocations, and
`tests/decode_instructions.rs` counts a guest's instructions with wasmtime's fuel.

*Decided 2026-12-27 (ticket t-72e694).*

## CI compiles only this repo's code

Its dependencies come compiled, as a Nix derivation: `ciDeps` in flake.nix runs CI's own cargo commands over
empty crates. `tools/ci-cargo.sh` puts the result in `target/`, and cargo compiles the rest.

**Why:** a derivation is kept by what it's made of, so any branch finds it, in cache.colinrozzi.com or in
the run's own cache. Compiling the dependencies was most of the time a run took before its tests.

**So:** `tools/ci-cargo.sh` fails if cargo compiles a dependency again, as that would only show as a slow
run: when CI's commands change, the ones in flake.nix change with them. After a change to a Cargo.toml, a
Cargo.lock or flake.lock, build the shells on the nixos box, or CI compiles the dependencies itself once:
`nix build --no-link .#devShells.x86_64-linux.ci`. A cache that's down makes a run slow, and doesn't fail it.

*That Nix should help with the cargo dependencies: Colin, 2026-12-31. How: decided in building, ticket
t-af228f702f0e, after pack-registry's (t-980a69b23f45).*
