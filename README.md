# Pack

Pack builds, composes and runs **packs**: WebAssembly modules that carry their typed
interface. Interfaces are written in Pact, which extends WIT with recursive data types.

A pack is named `pack:<name>@<version>`, or by its content, `pack:sha256:<hex>`.
`packr` is the tool that makes them. The app to distribute them,
[pack-registry](https://github.com/colinrozzi/pack-registry), isn't built yet.

**[PRINCIPLES.md](PRINCIPLES.md)** holds the decisions that shape this project, with the reason for each. Read it before changing how things work.

## Motivation

The WebAssembly Component Model's WIT interface definition language doesn't support recursive types. This is a reasonable constraint for shared-memory scenarios where fixed-layout ABIs are desirable, but it's limiting for use cases involving tree-structured data:

- Abstract Syntax Trees (ASTs)
- S-expressions
- JSON/DOM-like structures
- File system trees
- Any recursive data structure

The standard workaround is to use **resources** (opaque handles) and manipulate trees through indirection. This works but is awkward for message-passing architectures where data is serialized anyway.

**Pack** defines a Pact dialect with recursion allowed by default and a
graph-encoded ABI that naturally handles arbitrary-depth structures.

## Design Goals

1. **Pact dialect** - Recursion is allowed by default
2. **Simple authoring** - No `rec` keywords or blocks
3. **Compatible execution** - Runs on standard WASM engines (wasmtime, or a browser)
4. **Single ABI** - Graph-encoded schema-aware serialization for all values

## Pact Syntax

Pact is a superset of the Component Model's WIT: standard WIT definitions are
valid Pact, and Pact adds recursion (and `map<K, V>`) on top.

<!-- pact -->
```pact
// Standard WIT syntax - valid Pact, unchanged
record point {
    x: s32,
    y: s32,
}

variant color {
    rgb(tuple<u8, u8, u8>),
    named(string),
}

// Recursive types (implicit)
variant sexpr {
    sym(string),
    num(s64),
    flt(f64),
    str(string),
    lst(list<sexpr>),  // Self-reference allowed
}

// Mutually recursive types
variant expr {
    literal(lit),
    binary(tuple<string, expr, expr>),
}

variant lit {
    number(f64),
    quoted(expr),  // Cross-reference across types
}
```

See [docs/TYPE-SYSTEM.md](docs/TYPE-SYSTEM.md) for the whole type system, and
[docs/generics.md](docs/generics.md) for generics.

## Architecture

```
┌─────────────────────────────────────────────────────────────┐
│                       Pack Runtime                           │
│                                                             │
│  ┌─────────────────────────────────────────────────────┐   │
│  │                  Pack Layer                          │   │
│  │                                                      │   │
│  │   • Pact parsing (standard + recursive)             │   │
│  │   • Pack instantiation and linking                  │   │
│  │   • Host function binding                           │   │
│  └─────────────────────────────────────────────────────┘   │
│                           │                                 │
│  ┌─────────────────────────────────────────────────────┐   │
│  │                    ABI Layer                         │   │
│  │                                                      │   │
│  │   Graph-encoded ABI for all values                  │   │
│  │   (schema-aware arena encoding)                     │   │
│  └─────────────────────────────────────────────────────┘   │
│                           │                                 │
│  ┌─────────────────────────────────────────────────────┐   │
│  │              WASM Execution (pluggable)              │   │
│  │                                                      │   │
│  │   wasmtime / the browser's WebAssembly              │   │
│  └─────────────────────────────────────────────────────┘   │
└─────────────────────────────────────────────────────────────┘
```

## ABI for Pact

All values use a schema-aware graph encoding. The runtime:
1. Encodes the value into a graph buffer
2. Writes bytes to linear memory
3. Passes (pointer, length) to the WASM function
4. Decodes the buffer using the expected schema

The same encoding covers nested and recursive values. Decoding refuses input that
nests more than 256 levels deep or claims more data than it holds.

## Interface Hashing

Pack uses **Merkle-tree hashing** for O(1) interface compatibility checking. Every type, function, and interface has a content-addressed hash:

```
Actor A                              Actor B
   │                                    │
   │ import-hashes:                     │ export-hashes:
   │ "math/ops" → a1b2c3d4...           │ "math/ops" → a1b2c3d4...
   │                                    │
   └──────────── hashes match ──────────┘
                    ✓ compatible!
```

Key design decisions:
- **Type names excluded**: `Point` and `Vec2` with same structure have same hash (structural typing)
- **Field names included**: `{x: s32}` ≠ `{y: s32}` (access patterns matter)
- **Interface bindings included**: Interface hash includes name→type mappings

See [docs/INTERFACE-HASHING.md](docs/INTERFACE-HASHING.md) for details.

## Crates

| Crate | Description |
|---|---|
| `packr` | Host runtime, composition, and the `packr` and `pact` CLIs |
| `packr-abi` | Shared ABI types (`Value`, `GraphValue` derive) — `no_std` compatible |
| `packr-core` | Environment-agnostic runtime: the wasm-backend traits and the graph-ABI call path |
| `packr-wasmtime` | Native backend (wasmtime) |
| `packr-web` | Browser backend (JS `WebAssembly`), tested in Node; not on crates.io yet |
| `packr-derive` | Derive macros for automatic Value conversion |
| `packr-guest` | Guest-side helpers for writing WASM packs |
| `packr-guest-macros` | Proc macros (`#[export]`, `#[import]`, `pack_types!`) |

## Getting started

You will write two packs, build them, look at their interfaces, and compose
them into one wasm. CI follows these steps (`tests/readme`), so they work as
written.

You need Rust with the `wasm32-unknown-unknown` target, the `packr` CLI, and
`wasm-merge` from [binaryen](https://github.com/WebAssembly/binaryen), which
`packr compose` runs:

```sh
rustup target add wasm32-unknown-unknown
cargo install packr    # wasm-merge must be on your PATH
```

With nix, `nix profile install github:colinrozzi/pack` installs `packr` with
`wasm-merge` included.

### Write two packs

A pack is written as a `no_std` Rust crate, built as a `cdylib`. `pack_types!` declares its
interface, which is embedded in the wasm. `math` exports a function:

<!-- file: math/Cargo.toml -->
```toml
[package]
name = "math"
version = "0.1.0"
edition = "2021"

[lib]
crate-type = ["cdylib"]

[dependencies]
packr-guest = "0.26"

[profile.release]
opt-level = "s"
lto = true
```

<!-- file: math/src/lib.rs -->
```rust
#![no_std]
extern crate alloc;

use packr_guest::export;

// The allocator and panic handler. Call it once, at the crate root.
packr_guest::setup_guest!();

packr_guest::pack_types! {
    exports {
        math {
            double: func(n: s64) -> s64,
        }
    }
}

#[export]
fn double(n: i64) -> i64 {
    n * 2
}
```

`app` imports it:

<!-- file: app/Cargo.toml -->
```toml
[package]
name = "app"
version = "0.1.0"
edition = "2021"

[lib]
crate-type = ["cdylib"]

[dependencies]
packr-guest = "0.26"

[profile.release]
opt-level = "s"
lto = true
```

<!-- file: app/src/lib.rs -->
```rust
#![no_std]
extern crate alloc;

use packr_guest::{export, import_from};

packr_guest::setup_guest!();

packr_guest::pack_types! {
    imports {
        math {
            double: func(n: s64) -> s64,
        }
    }
    exports {
        run: func(n: s64) -> s64,
    }
}

#[import_from("math")]
fn double(n: i64) -> i64;

#[export]
fn run(n: i64) -> i64 {
    double(n) + 1
}
```

### Build and inspect them

Each pack is a plain `cargo build`:

<!-- run -->
```sh
(cd math && cargo build --release --target wasm32-unknown-unknown)
(cd app && cargo build --release --target wasm32-unknown-unknown)
```

`packr inspect` prints the interface a wasm carries. Add `--hashes` for the
interface hashes, or `--json` for JSON.

<!-- run -->
```sh
packr inspect app/target/wasm32-unknown-unknown/release/app.wasm
```

<!-- output -->
```text
imports:
  math.double: (n: s64) -> s64
exports:
  .run: (n: s64) -> s64
```

### Compose them

The first file is the entry, whose exports become the composite's:

<!-- run -->
```sh
packr compose -o composite.wasm \
  app/target/wasm32-unknown-unknown/release/app.wasm \
  math/target/wasm32-unknown-unknown/release/math.wasm
```

`composite.wasm` is one module. Each component keeps its own memory inside it. An
import that exactly one other component exports (the same interface and function) is
linked to it. If several export it, `packr compose` stops and names them, and if none
does, it stays an import, for the host to provide. A link is refused if the two sides'
interface hashes differ. For a
[Theater](https://github.com/colinrozzi/theater) actor,
`packr verify --host-only composite.wasm` checks that only Theater's host functions
are left.

To choose between several providers, or link an import to an export of another name,
write a manifest with a `[[link]]` for that import. The other imports are still linked
by themselves, unless the manifest starts with `auto_link = false`. Wasm paths are
relative to the manifest:

<!-- file: compose.toml -->
```toml
[[component]]
name = "app"
wasm = "app/target/wasm32-unknown-unknown/release/app.wasm"
entry = true

[[component]]
name = "math"
wasm = "math/target/wasm32-unknown-unknown/release/math.wasm"

[[link]]
consumer = "app"
import = "math.double"
provider = "math"
export = "double"
```

<!-- run -->
```sh
packr compose compose.toml -o composite.wasm
```

As a library, `packr::compose::compose_auto` does the same, and
`packr::compose::compose` wires only the links it is given.

### Run it from a host

With the `packr` crate as a library:

<!-- host -->
```rust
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
```

For a pack that imports host functions, use `instantiate_with_host_async`, and register
them with `func_async`.

## Your own types

Declare a type in `pack_types!`, before the functions that use it, and derive
`GraphValue` on the matching Rust type. A type refers to itself as `self`:

<!-- file: tree/src/lib.rs -->
```rust
#![no_std]
extern crate alloc;

use alloc::{string::String, vec::Vec};
use packr_guest::{export, GraphValue};

packr_guest::setup_guest!();

packr_guest::pack_types! {
    record leaf {
        name: string,
        size: u64,
    }

    variant tree {
        file(leaf),
        dir(list<self>),
    }

    exports {
        total: func(t: tree) -> u64,
    }
}

#[derive(GraphValue)]
#[graph(crate = "packr_guest::composite_abi")]
pub struct Leaf {
    pub name: String,
    pub size: u64,
}

#[derive(GraphValue)]
#[graph(crate = "packr_guest::composite_abi")]
pub enum Tree {
    File(Leaf),
    Dir(Vec<Tree>),
}

#[export]
fn total(t: Tree) -> u64 {
    size(&t)
}

fn size(t: &Tree) -> u64 {
    match t {
        Tree::File(leaf) => leaf.size,
        Tree::Dir(entries) => entries.iter().map(size).sum(),
    }
}
```

The build fails if a function here doesn't match its pact, or if nothing implements one
that the pact exports
([details](docs/TYPE-SYSTEM.md#where-pact-and-rust-are-compared)). To check a `.pact` file
by itself, run `pact check FILE`.

In `pack_types!`, a type that refers to itself by name, or two types that refer to
each other, currently crash the compiler. Use `self` for the first; the second has no
workaround yet.

More examples, all built in CI: [`packs/hello`](packs/hello) (a host import),
[`packs/message-server-actor`](packs/message-server-actor) (a stateful Theater
actor), [`packs/pact-from-file`](packs/pact-from-file) (an interface kept in
its own `.pact` file), and [docs/generics.md](docs/generics.md) for generic types and
interfaces.

## Project structure

```
pack/
├── src/                    # packr: host runtime, compose, and the CLIs
│   ├── main.rs             # packr (inspect, compose, verify)
│   ├── bin/pact.rs         # pact (works on .pact files)
│   ├── compose.rs          # composition
│   ├── abi/                # graph-encoded ABI (CGRF format)
│   └── runtime/            # running packs and binding host functions
├── crates/                 # the crates in the table above
├── packs/                  # wasm packs, mostly test fixtures
├── tests/                  # integration tests
├── tools/                  # one-off tools
└── docs/                   # design docs; docs/history holds retired ones
```

To work on Pack, run `nix develop`, then `cargo test --workspace`. CI runs the same
commands with the dependencies already compiled (`tools/ci-cargo.sh`, in `nix develop .#ci`).

## Status

Pack is a working prototype. The API and the wire format still change between minor
versions: see [CHANGELOG.md](CHANGELOG.md).

Done:

- Pact parser, with recursive, mutually recursive and generic types
- Graph ABI, with first-class `map` and `set`, and limits when decoding untrusted input
- Guest macros: `pack_types!`, `#[export]`, `#[import]`, `#[import_from]`, `#[derive(GraphValue)]`
- Embedded interface metadata, and Merkle hashes for compatibility checks
- Composition into one wasm, with isolated memories and hash-checked links ([design](docs/component-composition.md))
- Async host functions, with an interceptor for record and replay
- Backends for wasmtime and the browser ([design](docs/engine-axis.md))

Not done:

- Generating guest code for languages other than Rust (Granite implements the ABI itself)
- Checking the constraints on generic parameters

## Related projects

- [Theater](https://github.com/colinrozzi/theater) — an actor runtime built on Pack
- [Wisp and Granite](https://github.com/colinrozzi/wisp) — languages that compile to packs
- [WebAssembly Component Model](https://github.com/WebAssembly/component-model)

## Licence

MIT or Apache-2.0, at your option.
