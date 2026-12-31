# User-defined generics

Pact supports **user-defined generic types** — parameterized records, variants,
and aliases — and **generic interfaces** that composition can bind to concrete
implementations. This is the reference for what actually ships (as of v0.13.0);
[`TYPE-SYSTEM.md`](TYPE-SYSTEM.md) describes the rest of the type system.

## The key property: type-parameter erasure

Pact's ABI is *structural and schema-driven* — a value on the wire is a tree of
self-describing nodes (a record is `type_name + field names + child nodes`), and
the field *types* are never written. Type parameters are just placeholders for
field types, so they are **erased on the wire**: a value of `pair<u32, string>`
encodes byte-identically to the equivalent hand-written monomorphic record.

Two consequences:

- **No wire-format change.** Generics ship as a backward-compatible minor.
  Existing packs and non-generic code are byte-for-byte unaffected.
- **No monomorphization.** A pact generic maps 1:1 onto a Rust generic; there is
  no `pair_u32_string` type explosion.

## Generic type definitions

Records, variants, and aliases can take type parameters:

```pact
record pair<a, b> {
    first: a,
    second: b,
}

variant tree<t> {
    leaf(t),
    branch(tuple<tree<t>, tree<t>>),   // recursion + generics
}

type boxed<t> = list<t>
```

Instantiate them by applying type arguments:

```pact
type int-string = pair<u32, string>
handle-request: func(t: tree<u32>) -> pair<string, list<u8>>
```

The resolver checks arity (a `pair<u32>` — one argument for two parameters — is
rejected) and substitutes the arguments through the definition, including
recursive uses. Only **first-order, fully-applied** generics are supported;
higher-kinded parameters and const generics are not.

### On the guest (Rust) side

A generic pact type lowers to a generic Rust type, and `#[derive(GraphValue)]`
works on generic types directly:

```rust
use packr_guest::GraphValue;

#[derive(GraphValue)]
#[graph(crate = "packr_guest::composite_abi")]
struct Pair<A, B> {
    first: A,
    second: B,
}
```

The derive injects the bounds each parameter needs to round-trip through the
ABI (`A: Into<Value> + FromValue + KnownValueType`),
so a generic type Just Works. packr ships the *machinery*, not a data-structure
library: you write your own `OrSet<T>`, `Either<T, E>`, etc. and derive
`GraphValue` on them.

A generic `Option<T>` field works like any other: fields are decoded through
`FromValue`, which covers `Option`. (Before 0.13.1 they were not supported.)

## Generic interfaces + composition

An interface can be parameterized over a type, declared at interface scope:

```pact
type s
exports {
    initial-state: func() -> s
    apply: func(event: sm-event, state: s) -> s
    members: func(state: s) -> list<pubkey>
}
```

A parameter can't be constrained: `type s: serializable` is an error. Up to
v0.25 it was accepted, but nothing checked it. Any Pact type can fill `s`.

### Composing a generic interface with a concrete one

Composition can wire a **generic** side (a component written against `s`) to a
**concrete** side that pins `s` to an actual type — for example an RSM node
generic over its state machine's state, composed with a concrete SM:

```text
node   imports  sm   over   s          (generic)
sm     exports  sm   over   chat-state (concrete)
```

Their interface hashes differ (a generic `s` never hashes equal to a concrete
`chat-state`), so composition does **compose-time unification**: it structurally
unifies the generic signatures against the concrete ones, binds `s := chat-state`
consistently across every function, and — because unification succeeds only when
`substitute(generic) == concrete` — the interfaces are guaranteed to agree once
bound. No runtime cost: the cross-memory copy shim was already structural, so it
marshals the concrete values unchanged.

Only **generic ↔ concrete** is supported (one side must pin the parameters);
generic ↔ generic is rejected.

### Authoring the guest side

Declare an interface parameter at the top level of a `pack_types!` block:

```rust
packr_guest::pack_types! {
    type s

    record sm-event {
        payload: list<u8>,
    }

    imports {
        sm {
            apply: func(event: sm-event, state: s) -> s,
        }
    }
}
```

The guest embeds the parameter (and the references to it in signatures) into the
pack's `__pack_types` metadata, which is what composition reads to reconcile
the link. A hand-written generic component needs nothing more than this.

## Recursive types

A type can refer to itself with `self`. Recursion through a list needs no
wrapper (the `Vec` already provides the indirection); a *direct* self-reference
is wrapped in `Rec<T>` — a packr-owned heap indirection that round-trips through
`Value`:

```pact
variant sexpr {
    sym(string),
    num(s64),
    neg(self),          // -> Rec<Sexpr>
    lst(list<self>),    // -> Vec<Sexpr>
}

record cons {
    head: s64,
    tail: option<self>, // -> Option<Rec<Cons>>  (a recursive struct)
}
```

`Rec<T>` exists because std `Box<T>` is `#[fundamental]` and can therefore never
carry the ABI codec traits — so it cannot round-trip when nested in a container
(the shape a recursive *struct* needs). `Rec<T>` is a transparent wrapper over
`Box<T>`: it derefs to `T`, constructs with `Rec::new(x)` or `x.into()`, and
encodes byte-identically to the inner value (no wire cost). The `pact!` codegen
emits it for you; a hand-written `#[derive(GraphValue)]` type uses it directly:

```rust
use packr_guest::{GraphValue, Rec};

#[derive(GraphValue)]
#[graph(crate = "packr_guest::composite_abi")]
struct Cons {
    head: i64,
    tail: Option<Rec<Cons>>,
}
```

(A *direct* `Box<Self>` field also works, via a special case in the derive; but
`Box` nested in a container does not — use `Rec<T>`.)

## What is not (yet) implemented

- `pact!`-macro codegen of a generic component *trait* (hand-written components
  work today; macro-generated ones do not).

Higher-kinded parameters, const generics and constraints aren't planned: see
[`TYPE-SYSTEM-IDEAS.md`](TYPE-SYSTEM-IDEAS.md).
