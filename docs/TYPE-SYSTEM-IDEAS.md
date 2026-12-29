# Pact Type System: Ideas

**None of this is implemented, and none of it is planned.** What Pact has is in
[`TYPE-SYSTEM.md`](TYPE-SYSTEM.md).

This is a larger design for Pact: function types, kinds, traits, constraint
profiles, and transforms written in Pact. In December 2026 it was set aside.
pack's goal is a system like the WebAssembly Component Model, with nice things
like recursive data types, and that doesn't need any of this. The design is kept
so that whoever wants one of these pieces later can start from the thinking
already done. The syntax in the examples is a sketch, and Pact's parsers reject
most of it.

The last part, [a formal core](#a-formal-core), comes from a spec draft for the
same design (PR #1).

## The idea

Pact only sees interface boundaries, never runtime values. But it could compute
over what it does see: types, interfaces, names, and how they're put together.
The larger design makes the type system a small functional language over those,
from four pieces:

- **Hindley-Milner** polymorphism, with type arguments inferred.
- **Traits**, to name what a type parameter must support.
- **Kinds**, to abstract over type constructors like `list` and `option`, not
  only over types.
- **Structural compatibility** by hash, which pack already has.

The motive was one type system for two kinds of deployment. Packs in one
process could pass each other functions and handles; actors can only send each
other data. A rich type system would describe both, and a constraint like
`serializable` would mark the interfaces that may cross an actor boundary.

That's also why it isn't needed: Pact interfaces today carry only data, so every
interface already meets the constraint.

### Left out even of this design

- **Subtyping / inheritance.** Fights with structural hashing, variance is a tar
  pit, and traits give you everything subtyping does without the complexity.
- **Dependent types.** No access to values. Incoherent in a pure type space.
- **Refinement types.** Same reason. Can't predicate on invisible values.
- **Const generics.** `Array<N>` where N is a number requires value-level
  reasoning.
- **General recursion in the type language.** Recursive *data types* yes.
  Recursive *type computation* no. This is what keeps type checking total.

## Function types

A function type describes a callable signature that can be passed across interface
boundaries:

```pact
// Function types as type expressions
type predicate<T> = func(T) -> bool
type mapper<A, B> = func(A) -> B
type reducer<T, R> = func(R, T) -> R
type effect = func()
```

Function types can appear anywhere a type can — in records, variants, parameters,
return types:

```pact
record callback-pair<T> {
    on-success: func(T),
    on-error: func(string),
}

interface filter<T> {
    exports {
        filter: func(items: list<T>, pred: func(T) -> bool) -> list<T>
        map: func(items: list<T>, f: func(T) -> T) -> list<T>
    }
}
```

In deployment contexts where function references cannot cross the boundary (e.g.,
serialized actor messages), trait bounds enforce the restriction — the type system
itself does not limit what types can contain.

## Higher-kinded type parameters

First-order parameters (`pair<a, b>`) exist. This would add parameters that
stand for type constructors:

```pact
record wrapped<F: * -> *, T> {
    value: F<T>,
}

type optional-int = wrapped<option, s32>
```

### Kinds

Kinds classify types by arity:

- `*` — a concrete, inhabited type. `s32`, `string`, `point`, `list<s32>`.
- `* -> *` — a type constructor taking one argument. `list`, `option`.
- `* -> * -> *` — a type constructor taking two arguments. `result`, `pair`.
- And so on for higher arities.

Kind checking ensures type constructors are applied correctly:

```pact
// list has kind * -> *
// list<s32> has kind * (fully applied)
// list alone cannot appear where kind * is expected

// result has kind * -> * -> *
// result<s32, string> has kind * (fully applied)
// result<_, string> has kind * -> * (partially applied)
```

Partial application of type constructors is supported. `result<_, string>` is a
type constructor of kind `* -> *` — it takes one more type argument to become
concrete. This enables patterns like:

```pact
// result<_, rpc-error> is kind * -> *, just like option
type rpc-result = result<_, rpc-error>

// Can be used anywhere a * -> * constructor is expected
transform wrap<I, F: * -> *> {
    map exports {
        func({params}) -> {R} => func({params}) -> F<{R}>
    }
}

// These are equivalent:
interface calc-client-a = wrap(calculator, result<_, rpc-error>)
interface calc-client-b = wrap(calculator, rpc-result)
```

## Traits

### Trait definitions

Traits name a set of structural requirements on a type:

```pact
trait serializable<T> {
    encode: func(value: T) -> list<u8>
    decode: func(bytes: list<u8>) -> result<T, string>
}

trait hashable<T> {
    hash: func(value: T) -> u64
}

trait eq<T> {
    equals: func(a: T, b: T) -> bool
}
```

A trait is not a type — it's a *constraint on* a type. You cannot have a value of
type `serializable`; you can only require that a type variable satisfies
`serializable`.

### Supertraits

Traits can extend other traits:

```pact
trait ordered<T> : eq<T> {
    compare: func(a: T, b: T) -> s32
}
```

`ordered<T>` implies `eq<T>` — any type satisfying `ordered` must also satisfy
`eq`. The supertrait graph must be acyclic.

### Higher-kinded trait bounds

Traits can constrain type constructors, not just concrete types:

```pact
trait mappable<F: * -> *> {
    map: func(value: F<A>, f: func(A) -> B) -> F<B>
}

trait flat-mappable<F: * -> *> : mappable<F> {
    flat-map: func(value: F<A>, f: func(A) -> F<B>) -> F<B>
}

impl mappable<list> {
    map: func(value: list<A>, f: func(A) -> B) -> list<B>
}

impl mappable<option> {
    map: func(value: option<A>, f: func(A) -> B) -> option<B>
}
```

This enables abstracting over computational contexts — "any type constructor
that supports mapping."

### Trait bounds

Type parameters can be constrained by trait bounds:

```pact
// Single bound
record cache<K: hashable, V> {
    entries: list<pair<K, V>>,
}

// Multiple bounds
interface channel<T: serializable + eq> {
    exports {
        send: func(msg: T)
        recv: func() -> option<T>
    }
}

// Higher-kinded bound
interface stream-processor<F: * -> * + mappable, T> {
    exports {
        process: func(input: F<T>) -> F<T>
    }
}
```

Bounds are checked at instantiation: `channel<my-msg>` is valid only if `my-msg`
satisfies both `serializable` and `eq`.

### Trait implementations

Types satisfy traits via `impl` declarations:

```pact
impl serializable<point> {
    encode: func(value: point) -> list<u8>
    decode: func(bytes: list<u8>) -> result<point, string>
}
```

An `impl` is a claim that a concrete type meets a trait's requirements. The type
checker verifies that the function signatures match. The actual *implementations*
of those functions live in Wasm — the IDL only checks the shapes.

### Blanket implementations

Blanket impls apply to parameterized types:

```pact
// Any list of serializable elements is itself serializable
impl<T: serializable> serializable<list<T>> {
    encode: func(value: list<T>) -> list<u8>
    decode: func(bytes: list<u8>) -> result<list<T>, string>
}

// Any pair of serializable elements is serializable
impl<A: serializable, B: serializable> serializable<pair<A, B>> {
    encode: func(value: pair<A, B>) -> list<u8>
    decode: func(bytes: list<u8>) -> result<pair<A, B>, string>
}
```

### Coherence

Trait implementation resolution must be deterministic:

- At most one applicable impl per fully concrete trait predicate.
- Overlapping impl heads are rejected. No specialization.
- Orphan rule: either the trait or the type must be defined in the current
  pack. This prevents downstream coherence breakage when packs are
  composed independently.

## The old constraint syntax

The trait syntax above would replace an older form, `type s: serializable`,
which named an interface the parameter's type "must satisfy". It was parsed and
stored in pack metadata but never checked, and nothing defined what it means
for a *type* to satisfy an *interface*. It is now an error.

## Deployment Constraints

Different deployment contexts restrict what can cross interface boundaries. These
restrictions are expressed as trait bounds on interfaces, not as language-level
limitations.

### The `serializable` constraint

Theater requires all data crossing actor boundaries to be serializable:

```pact
// serializable is just a trait
trait serializable<T> {
    encode: func(value: T) -> list<u8>
    decode: func(bytes: list<u8>) -> result<T, string>
}

// Primitive types are inherently serializable
impl serializable<bool> { ... }
impl serializable<s32> { ... }
impl serializable<string> { ... }
// ... etc for all primitives

// Compound types propagate serializability
impl<T: serializable> serializable<list<T>> { ... }
impl<T: serializable> serializable<option<T>> { ... }
impl<A: serializable, B: serializable> serializable<result<A, B>> { ... }
```

Function types are NOT serializable — `func(A) -> B` has no `serializable` impl.
This is what naturally excludes functions from actor interfaces without any
special-case logic in the language.

### Constraint profiles

A constraint profile is a meta-level assertion that an entire interface satisfies
a set of requirements:

```pact
// All types in this interface must be serializable
constraint actor-safe<I: interface> =
    forall T in I.param-types + I.return-types: serializable<T>

// Assert that calculator can be used across actor boundaries
assert actor-safe<calculator>

// This would fail — filter passes function values
// assert actor-safe<filter<s32>>  // ERROR: func(s32) -> bool is not serializable
```

Constraint profiles make deployment requirements checkable and explicit. An
interface that type-checks in the general system can be validated against a
specific deployment context.

### Theater as a constraint profile

Theater interfaces are general pack interfaces with the `actor-safe` constraint:

```pact
// A theater handler is a handler where state is serializable
interface handler<S: serializable> {
    exports {
        init: func() -> S
        handle-message: func(state: S, msg: list<u8>) -> S
        handle-request: func(state: S, msg: list<u8>) -> tuple<S, list<u8>>
    }
}

// This works — counter-state is serializable, all params/returns are data
interface counter = handler<counter-state>

// A general-purpose interface with function passing
interface transformer<A, B> {
    exports {
        apply: func(f: func(A) -> B, items: list<A>) -> list<B>
    }
}

// transformer can be used between in-process packs
// transformer CANNOT be used across actor boundaries (func is not serializable)
// The type system catches this at interface instantiation, not at runtime
```

## Interface operations

### Instantiation

Generic interfaces exist, but their parameter is only filled in by composition.
This would let Pact apply one, with bounds:

```pact
interface handler<State: serializable, Message: serializable> {
    exports {
        init: func() -> State
        handle: func(state: State, msg: Message) -> tuple<State, option<Message>>
    }
}
```

Instantiation:

```pact
// Explicit
interface my-handler = handler<my-state, my-msg>

// Via use (type arguments inferred from context or explicit)
interface caller {
    use handler<my-state, my-msg>
}
```

### Union and extension

Interfaces can be combined algebraically:

```pact
// Union: all exports from both interfaces
interface full = handler<S, M> + lifecycle

// Extension: add exports to an existing interface
interface extended = calculator + {
    exports {
        history: func() -> list<string>
    }
}
```

Union requires that overlapping function names have identical signatures (checked
via structural hash). Conflicting signatures are a type error.

## Transforms written in Pact

One transform, `rpc`, exists, and a host can add more in Rust. This would let
them be composed and defined in Pact:

```pact
// Composition: applies rpc first, then traced
interface traced-calc = traced(rpc(calculator))
```

### Transform definition syntax

A transform declares how it modifies an interface's exports:

```pact
transform traced<I> {
    // Adds a span-id parameter to every export
    map exports {
        func({params}) -> {R} => func(span-id: string, {params}) -> {R}
    }
}

transform fallible<I, E> {
    // Wraps every return type in result<T, E>
    map exports {
        func({params}) -> {R} => func({params}) -> result<{R}, E>
        func({params})         => func({params}) -> result<_, E>
    }
}
```

The `map exports` block is pattern matching over function signatures. `{params}`
captures the parameter list, `{R}` captures the return type. This is type-level
computation — it operates on the *structure of signatures*, not on values.

### Generic wrapper transforms

Higher-kinded type parameters make transforms fully generic over wrapping
strategy:

```pact
transform wrap<I, F: * -> *> {
    map exports {
        func({params}) -> {R} => func({params}) -> F<{R}>
        func({params})         => func({params}) -> F<unit>
    }
}

// rpc is wrap with result<_, rpc-error>, plus the error type definition
transform rpc<I> = wrap<I, result<_, rpc-error>> + {
    type rpc-error = variant {
        timeout,
        actor-not-found(string),
        function-not-found(string),
        shutting-down,
        channel-closed,
        call-failed(string),
    }
}

// async wraps in future — for in-process packs
transform async<I> = wrap<I, future>

// observable wraps in a stream
transform observable<I> = wrap<I, stream>
```

One generic `wrap` transform, many specific wrappers. The kind system is what
makes this possible — `F: * -> *` says "any single-argument type constructor."

### Transform safety

Transforms must be total and terminating:

- Rewrites cannot inspect runtime values.
- Rewrites are structurally recursive over finite interface structure.
- Rewrites must be hygienic — inserted identifiers that collide with existing
  names in the base interface are a type error at transform application time.

## Type Inference

Hindley-Milner inference means users rarely need to write type annotations
explicitly. The system infers types from usage:

```pact
// The type parameter T is inferred from the argument
type points = list<point>          // list<T> instantiated with T = point

// Interface type arguments inferred from use context
interface my-handler = handler<my-state, my-msg>

// Trait bounds propagate through inference
// If handler requires State: serializable, then my-state
// must satisfy serializable — checked at this use site
```

Type inference is complete for HM: if a valid typing exists, the system finds it.
No annotations needed except at definition sites (where you declare the
parameters).

### Where annotations are required

- Type parameter declarations: `record pair<A, B>` — you must name the parameters
- Kind annotations on higher-kinded parameters: `<F: * -> *>` — kinds are not
  inferred
- Trait bound declarations: `<T: serializable>` — you must state the constraints
- Top-level definitions: function signatures, type aliases — the public API is
  explicit

### Where annotations are inferred

- Type arguments at use sites: `pair<s32, s32>` can often be inferred
- Intermediate types in transform chains
- Trait satisfaction — if `T: serializable` is required and `my-type` has an
  impl, it's found automatically

## Interaction with hashing, the ABI and codegen

- Only concrete types would be hashed. Kinds and trait bounds wouldn't count:
  the hash says *what* crosses the boundary, not what *may*.
- Function types would hash by their parameter and return types.
- A transformed interface would hash as the interface it produces. An interface
  written by hand that matches the output of `rpc(calculator)` is compatible
  with it.
- All polymorphism would be instantiated before the ABI. In one process a
  function reference would be a wasm `funcref` or table index; across actors,
  `serializable` would rule functions out.
- Rust has no higher-kinded types, so codegen for `F: * -> *` would need an
  encoding such as GATs.

## Example: a higher-order interface

A pack that operates on functions — only usable in-process:

```pact
interface combinators<A, B, C> {
    exports {
        compose: func(f: func(A) -> B, g: func(B) -> C) -> func(A) -> C
        apply: func(f: func(A) -> B, value: A) -> B
        map-all: func(items: list<A>, f: func(A) -> B) -> list<B>
        filter: func(items: list<A>, pred: func(A) -> bool) -> list<A>
    }
}

// This is valid for in-process use
// assert actor-safe<combinators<s32, s32, s32>> would FAIL
// because func types are not serializable
```

## A formal core

A first draft of a formal specification of this design. It was never finished
or agreed on.

### Goals

1. Specify a **total, terminating** type checker over interface declarations.
2. Support **parametric polymorphism** for types and interfaces.
3. Support **trait-constrained generics** with explicit coherence rules.
4. Specify **interface transforms** as typed, terminating rewrites.
5. Preserve **structural ABI compatibility** via canonicalized concrete forms.

### Core Semantic Model

Pact type-checking operates over declaration environments:

- **Type environment**: named type constructors and aliases.
- **Trait environment**: trait declarations and supertrait edges.
- **Impl environment**: trait implementation instances.
- **Interface environment**: interface declarations and transformed interfaces.

There is no term typing judgment for expressions because Pact has no value-term
language. The spec only types declarations and interface signatures.

### Syntactic Categories (Core)

This section defines a reduced, formal core independent of surface syntax.

- `τ` types: primitive | constructor application | tuple | list | option | result
- `σ` schemes: `∀ᾱ. C ⇒ τ`
- `C` constraints: conjunction of trait predicates `Trait(τ)`
- `I` interfaces: finite map from function names to signatures
- `f` signatures: parameter type list × optional return type

#### Kinds (initial)

Draft 0 adopts a minimal kind system:

- `*` for inhabited concrete types.
- Type constructors have arrow kinds, e.g. `list : * -> *`, `result : * -> * -> *`.

Kind checking is required before type checking.

### Static Semantics

#### Well-formed types

Judgment form: `Γ ⊢ τ : κ`

- Primitive types are kind `*`.
- Type variables are looked up in `Γ`.
- Constructor application requires argument kinds matching constructor domain.
- Fully applied constructors that check kind-wise produce kind `*`.

#### Type declarations

Judgment form: `Δ; Γ ⊢ decl ok`

- Record/variant/enum/flags declarations produce type constructors.
- Recursive declarations are permitted if all referenced names resolve in `Δ`.
- Alias declarations are expanded during normalization (see [Normalization](#normalization-and-structural-equivalence)).

#### Trait declarations

Judgment form: `Θ; Γ ⊢ trait decl ok`

- Trait parameters must be kind-correct.
- Supertrait graph must be acyclic.
- Trait members are signature-level contracts only.

#### Interface declarations

Judgment form: `Δ; Θ; Γ ⊢ interface I ok`

- Export names are unique.
- Each export signature is kind-correct and well-formed.
- Parameterized interfaces introduce universally quantified type variables.
- Trait-bounded parameters add constraints to the interface scheme.

### Constraint System and Inference

Pact adopts HM-style inference for declaration-level polymorphism with
trait constraints.

Judgment form: `Δ; Θ; Ψ ⊢ use-site ⇒ (substitution, obligations)`

Where `Ψ` is the current set of in-scope assumptions.

#### Inference principles

1. Generate type equations from constructor/interface use.
2. Unify equations (occurs-check required).
3. Accumulate trait obligations from bounds and required traits.
4. Discharge obligations using impl resolution (see [Coherence](#trait-implementations-and-coherence)).

Inference completeness claim in this spec is limited to the HM core. For
trait-constrained programs, determinism depends on coherence guarantees.

### Trait Implementations and Coherence

#### Candidate rule (proposed)

- At most one applicable impl per fully concrete trait predicate.
- Overlapping impl heads are rejected unless one is strictly more specific and
  an unambiguous specialization rule is later adopted (not included in Draft 0).
- Blanket impls are allowed only if they do not create overlap under any
  satisfiable substitution.

#### Orphan-style locality (open)

Open decision: whether to require that either trait or target type constructor is
owned by the current pack/module to prevent downstream coherence breakage.

### Interfaces as Algebraic Objects

Treat interfaces as finite maps `Name -> Signature`.

#### Union `I1 + I2`

- Domain is the union of names.
- If a name appears in both, signatures must be equivalent after normalization.
- Otherwise: type error with both normalized forms reported.

#### Extension

`I + {exports...}` is sugar for union with an anonymous interface literal.

### Normalization and Structural Equivalence

Structural comparisons must use a canonical normalized form:

1. Expand aliases.
2. Canonicalize declaration references.
3. Canonicalize generic binders (alpha-normalization).
4. Canonicalize record/variant/enum metadata ordering where required by ABI.

Two signatures/types are structurally equivalent iff their normalized forms are
syntactically equal.

### Transforms as Typed Rewrites

A transform `T` is a total function from interfaces to interfaces:

`T : Interface -> Interface`

Transforms are defined by terminating pattern rewrites over normalized export
signatures.

#### Safety constraints

1. Rewrites cannot inspect runtime values.
2. Rewrites must be structurally recursive over finite interface structure.
3. Rewrites must be hygienic (inserted identifiers must avoid collisions).

#### Composition

`T2(T1(I))` applies `T1` first, then `T2`.

### ABI Boundary Rule

All polymorphism is fully instantiated before ABI lowering.

- ABI encoding only sees concrete types and concrete interfaces.
- Trait bounds do not change ABI shape directly; only resulting type structure
  contributes to compatibility/hashing.

### Soundness Targets (informal, for future proof work)

1. **Termination:** type checking and transform evaluation terminate.
2. **Coherence:** successful resolution yields a unique impl per concrete
   obligation.
3. **Boundary consistency:** equivalent normalized interfaces produce identical
   ABI compatibility identity.

### Open questions

1. Coherence model: strict global coherence vs scoped instances.
2. Orphan/locality restrictions for impls.
3. Precise overlap algorithm for blanket impl detection.
4. Canonicalization details that feed hashing identity.
5. Transform hygiene, especially parameter-name collisions.
6. Whether interface inheritance syntax is retained or reduced to algebraic union.
