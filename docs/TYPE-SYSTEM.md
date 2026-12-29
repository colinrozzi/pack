# Pact Type System

This is what Pact's type system **is today**. Everything here is implemented,
and every `pact` block below is parsed by a test
(`tests/type_system_doc.rs`). Larger designs that were considered but aren't
being built are in [`TYPE-SYSTEM-IDEAS.md`](TYPE-SYSTEM-IDEAS.md).

The goal is a system like the WebAssembly Component Model, with nice things like
recursive data types. So the type system is small: data types, first-order
generics, and interfaces made of function signatures.

## What a type describes

Pact only has types. Values live in the wasm guests, which are written in Rust,
Wisp or anything else, and a Pact file describes the **data** that crosses the
boundary between them. There is no expression language, and no computation on
types beyond expanding aliases and filling in type arguments.

Functions, handles and resources aren't data: a function appears in an
interface, never inside a record or as a parameter.

## Primitive types

| Pact | Rust |
|---|---|
| `bool` | `bool` |
| `u8` `u16` `u32` `u64` | the same |
| `s8` `s16` `s32` `s64` | `i8` `i16` `i32` `i64` |
| `f32` `f64` | the same |
| `char` | `char` |
| `string` | `String` |
| `value` | `Value`: any value at all, checked by nobody |

`value` is the escape hatch for data whose type isn't known when the interface
is written.

## Built-in generic types

| Pact | Rust |
|---|---|
| `list<T>` | `Vec<T>` |
| `option<T>` | `Option<T>` |
| `result<T, E>` | `Result<T, E>` |
| `tuple<T, U, ...>` | `(T, U, ...)` |
| `map<K, V>` | `BTreeMap<K, V>` |
| `set<T>` | `BTreeSet<T>` |

In a `result`, `_` stands for "nothing interesting": `result<_, string>`. In
metadata and hashes it is written down as `bool` in the ok position and as
`string` in the error position, so `result<_, E>` and `result<bool, E>` are the
same type to a link check.

`map` and `set` are types of their own on the wire, in metadata and in hashes:
a `map<K, V>` is not a `list<tuple<K, V>>`, and a `set<T>` is not a `list<T>`.
Their entries are in key order, because that's how a `BTreeMap` or `BTreeSet`
iterates, and the encoder keeps the order it's given. Equal maps built that way
encode to equal bytes, which is what a replicated state machine needs of its
state.

## Defining types

```pact
// Alias: another name for a type
type id = string

// Record: named fields
record point {
    x: f64,
    y: f64,
}

// Variant: one of several cases, each with or without a payload
variant shape {
    circle(f64),
    segment(tuple<point, point>),
    empty,
}

// Enum: a variant where no case has a payload
enum color { red, green, blue }

// Flags: a set of named bits, at most 64
flags permissions { read, write, execute }
```

A case has at most one payload type; use a `tuple` or a record for more.

## Recursive types

A type may contain itself. This is Pact's main addition to WIT, and it needs no
special syntax:

```pact
variant sexpr {
    sym(string),
    num(s64),
    lst(list<sexpr>),
}
```

Types may also be mutually recursive:

```pact
variant expr {
    literal(lit),
    neg(expr),
}

variant lit {
    number(f64),
    quoted(expr),
}
```

`self` names the type being defined, so `lst(list<self>)` is the same as
`lst(list<sexpr>)` above. See [`generics.md`](generics.md#recursive-types) for
how recursion maps to Rust (`Rec<T>`).

In `pack_types!`, a type used in a signature can only refer to itself as `self`.
Recursion by name, and so mutual recursion too, is a known gap there: the macro
overflows the stack.

## Generic types

Records, variants and aliases can take type parameters:

```pact
record pair<a, b> {
    first: a,
    second: b,
}

variant tree<t> {
    leaf(t),
    branch(tuple<tree<t>, tree<t>>),
}

type boxed<t> = list<t>
type int-string = pair<u32, string>
```

Generics are **first-order and fully applied**: a parameter stands for a type,
and a use gives every argument. Giving the wrong number of arguments is an
error. A parameter can't stand for a type constructor (`list` without its
argument), and there are no numeric parameters. Enums and flags have no payload,
so they take no parameters. Type arguments are always written out; nothing is
inferred.

A generic type is only a way to write other types. `pair<u32, string>` encodes
and hashes exactly like a record with those two fields written by hand.

## Interfaces

An interface is a named set of function signatures, and the types they use:

```pact
interface calculator {
    @version: string = "1.0.0"

    record point { x: s32, y: s32 }

    exports {
        add: func(a: s32, b: s32) -> s32
        divide: func(a: s32, b: s32) -> result<s32, string>
        move: func(p: point) -> point
        reset: func()
    }
}
```

A file holds either one interface like this, or the body of one (types, `use`s,
nested interfaces), which is then named after the file.

`@name: type = literal` attaches metadata to the interface. Interfaces nest, and
`use` brings in another interface's types:

```pact
interface shop {
    interface types {
        record item { name: string, price: u64 }
        type item-id = u64
    }

    interface catalog {
        use types.{item, item-id}
        exports {
            find: func(id: item-id) -> option<item>
        }
    }
}
```

### Generic interfaces

An interface can take a type parameter, declared with `type` and a name:

```pact
interface state-machine {
    type s
    exports {
        initial-state: func() -> s
        apply: func(event: string, state: s) -> s
    }
}
```

There is no syntax for applying one, like `state-machine<u64>`. The parameter is
filled in when packs are composed: the generic side of a link is matched
against a concrete implementation, and each parameter must come out as the same
type everywhere it's used. One side of the link has to be concrete. See
[`generics.md`](generics.md#generic-interfaces--composition).

A parameter **can't be constrained**: `type s: serializable` is an error. Any
Pact type can fill any parameter, and every Pact type can be serialized, so
there is nothing for a constraint to rule out.

### Interface transforms

`rpc(calculator)` is `calculator` with every result `T` turned into
`result<T, rpc-error>`, for callers who reach it over something that can fail:

```pact
interface caller {
    use rpc(calculator)
}
```

```pact
interface aliases {
    interface calc-client = rpc(calculator)
}
```

`rpc` is the one built-in transform. Transforms are Rust code: a host can add
its own by implementing `InterfaceTransform` and registering it in a
`TransformRegistry` (`src/transform.rs`). They can't be written in Pact, and in
Pact syntax a transform's argument is an interface name, not another transform.
`pact check` and `pact check-dir` apply the built-in one to find the types it adds.

## Compatibility

Two packs can be linked if their interfaces have the same hash. The hash is
structural:

- Names of records, variants and aliases don't count. Field, case, function and
  interface names do.
- An enum hashes as a variant without payloads.
- Aliases and generic types are expanded first.
- All flags types hash the same: their names and bits aren't compared.

There is no subtyping. A record with an extra field is a different type. See
[`INTERFACE-HASHING.md`](INTERFACE-HASHING.md).

## Where Pact is parsed

Three front ends read Pact, and they don't accept the same things around the
types:

| Front end | Used by | Reads |
|---|---|---|
| `parse_pact` (`src/parser/pact.rs`) | host, `pact` CLI | everything on this page |
| `pack_types!` | guests | type definitions, `type s` parameters, and `imports` / `exports` blocks with signatures |
| `pact!`, `world!` | guests | type definitions, interfaces, `world`s, `use "file.pact".{...}`, and the `@forward-compatible` / `@default` record annotations; not interface parameters or transforms |

An unknown type name, or a wrong number of type arguments, is a compile error in
`pack_types!`. `parse_pact` only checks syntax; `check_names` finds unknown names in what
it parsed, and `pact check` and `pact check-dir` report them with their line and column.
Without that check, an unknown name shows up later: as a hash that matches nothing, or
an error when a value is checked against its type.

## Where Pact and Rust are compared

A guest's functions are compared with its pact while it compiles. The build fails if:

- a function that `pack_types!` or `world!` exports has no `#[export]` of that name, or
- the parameters or result of an `#[export]`, `#[import]` or `#[import_from]` function
  can't be what the pact says.

Types are compared by what they look like on the wire: record fields by name, in any
order, and variant cases by position and name. `not-found`, `not_found` and `NotFound`
are one name.

What can't be known is accepted: `value`, an interface's `type s`, a `_` in a `result`,
`Value` in Rust, and Rust types that convert to and from `Value` with code written by
hand rather than `#[derive(GraphValue)]`. So is a function that the pact doesn't mention.
An actor's state (`#[export(state = "...")]`) isn't compared, and the pact may leave it
out of the result.

## Not in the type system

Traits and bounds, higher-kinded types, const generics, function types,
transforms written in Pact, type inference, subtyping, and dependent or
refinement types. [`TYPE-SYSTEM-IDEAS.md`](TYPE-SYSTEM-IDEAS.md) has the designs
for some of these, and the reasons against others.
