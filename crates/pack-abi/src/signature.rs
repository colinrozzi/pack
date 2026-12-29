//! Compares a Rust function with its pact while the pack compiles.
//!
//! This is what the guest macros expand to; it isn't an API. The macros can't
//! compare the two themselves: `pack_types!` sees the pact, `#[export]` and
//! `#[import]` see the Rust function, and none of them see what a Rust type is. So
//! each side becomes a constant ([`Signature`], made of [`Shape`]s), and the compiler
//! compares the constants. Nothing here ends up in the wasm.
//!
//! The two sides find each other by name, through the trait solver. `#[export]`
//! implements [`Found`] for the [`Item`] whose key is the hash of its export name,
//! and `pack_types!` calls `Item::<KEY>.find()`: see [`Missing`]. Imports go the other
//! way, since one import may be bound by several functions.

use crate::{Rec, Value};
use alloc::{
    boxed::Box,
    collections::{BTreeMap, BTreeSet},
    string::String,
    vec::Vec,
};
use core::marker::PhantomData;

/// What a type looks like on the wire.
#[derive(Debug)]
pub enum Shape {
    /// Nothing is known, or anything goes. Fits everything.
    Any,
    Bool,
    U8,
    U16,
    U32,
    U64,
    S8,
    S16,
    S32,
    S64,
    F32,
    F64,
    Char,
    String,
    Flags,
    List(&'static Shape),
    Option(&'static Shape),
    Set(&'static Shape),
    Map(&'static Shape, &'static Shape),
    Result(&'static Shape, &'static Shape),
    Tuple(&'static [&'static Shape]),
    Record {
        fields: &'static [(&'static str, &'static Shape)],
        /// `#[graph(forward_compatible)]`: other fields may be missing or extra.
        open: bool,
    },
    Variant(&'static [Case]),
    Named(Named),
}

/// The shape of a type that may refer to itself, kept in a `static`: a constant
/// can't be cyclic. The compiler follows every reference in a constant to check it,
/// which would be a cycle again, but it doesn't follow a pointer.
#[derive(Debug)]
pub struct Named(*const Shape);

// SAFETY: it is only made from a `&'static Shape`, and nothing writes through it.
unsafe impl Sync for Named {}

impl Named {
    pub const fn new(shape: &'static Shape) -> Self {
        Named(shape)
    }
}

impl Shape {
    /// This, or what it names.
    const fn get(&self) -> &Shape {
        match self {
            // SAFETY: `new` took it from a `&'static Shape`.
            Shape::Named(named) => unsafe { &*named.0 },
            shape => shape,
        }
    }
}

/// A case of a [`Shape::Variant`].
#[derive(Debug)]
pub struct Case {
    pub tag: usize,
    pub name: &'static str,
    pub payload: Option<&'static Shape>,
}

/// A function, as its pact or as Rust has it.
#[derive(Debug)]
pub struct Signature {
    pub params: &'static [&'static Shape],
    /// The empty tuple if there is none.
    pub result: &'static Shape,
    /// `#[export(state = "...")]`: the first parameter is the actor's own state,
    /// and the function returns `Result<(State, Output), E>`.
    pub state: bool,
    /// The signature as written, for the error message.
    pub text: &'static str,
}

// ---------------------------------------------------------------------------
// The shape of a Rust type
// ---------------------------------------------------------------------------

/// A Rust type whose [`Shape`] is known. `#[derive(GraphValue)]` implements it.
pub trait HasShape {
    const SHAPE: &'static Shape;
}

/// `Probe::<T>::SHAPE` is `T`'s shape, or [`Shape::Any`] if it has none (its
/// conversions are written by hand). It works because an inherent constant is
/// preferred to a trait's, and [`Unknown`] has to be in scope.
pub struct Probe<T: ?Sized>(PhantomData<T>);

impl<T: HasShape + ?Sized> Probe<T> {
    pub const SHAPE: &'static Shape = T::SHAPE;
}

pub trait Unknown {
    const SHAPE: &'static Shape = &Shape::Any;
}

impl<T: ?Sized> Unknown for Probe<T> {}

macro_rules! shapes {
    ($([$($generics:tt)*] $ty:ty = $shape:expr;)*) => { $(
        impl<$($generics)*> HasShape for $ty {
            const SHAPE: &'static Shape = &$shape;
        }
    )* };
}

shapes! {
    [] Value = Shape::Any;
    [] bool = Shape::Bool;
    [] u8 = Shape::U8;
    [] u16 = Shape::U16;
    [] u32 = Shape::U32;
    [] u64 = Shape::U64;
    [] i8 = Shape::S8;
    [] i16 = Shape::S16;
    [] i32 = Shape::S32;
    [] i64 = Shape::S64;
    [] f32 = Shape::F32;
    [] f64 = Shape::F64;
    [] char = Shape::Char;
    [] String = Shape::String;
    [] &str = Shape::String;
    [T: HasShape] Vec<T> = Shape::List(T::SHAPE);
    [T: HasShape, const N: usize] [T; N] = Shape::List(T::SHAPE);
    [T: HasShape] Option<T> = Shape::Option(T::SHAPE);
    [T: HasShape] BTreeSet<T> = Shape::Set(T::SHAPE);
    [K: HasShape, V: HasShape] BTreeMap<K, V> = Shape::Map(K::SHAPE, V::SHAPE);
    [T: HasShape, E: HasShape] Result<T, E> = Shape::Result(T::SHAPE, E::SHAPE);
    [] () = Shape::Tuple(&[]);
    [A: HasShape] (A,) = Shape::Tuple(&[A::SHAPE]);
    [A: HasShape, B: HasShape] (A, B) = Shape::Tuple(&[A::SHAPE, B::SHAPE]);
    [A: HasShape, B: HasShape, C: HasShape] (A, B, C) =
        Shape::Tuple(&[A::SHAPE, B::SHAPE, C::SHAPE]);
    [A: HasShape, B: HasShape, C: HasShape, D: HasShape] (A, B, C, D) =
        Shape::Tuple(&[A::SHAPE, B::SHAPE, C::SHAPE, D::SHAPE]);
}

impl<T: HasShape> HasShape for Box<T> {
    const SHAPE: &'static Shape = T::SHAPE;
}

impl<T: HasShape> HasShape for Rec<T> {
    const SHAPE: &'static Shape = T::SHAPE;
}

// ---------------------------------------------------------------------------
// Finding the other side
// ---------------------------------------------------------------------------

/// An import or export; `KEY` is the hash of its name.
pub struct Item<const KEY: u64>;

/// Implemented for the [`Item`] a macro declares. `By` is a type of the crate that
/// declares it, which is what lets that crate implement this; the caller leaves it to
/// inference.
pub trait Found<By: Signed>: Sized {
    fn find(self) -> By {
        unreachable!("only its type is used")
    }
}

/// What `find` is for an [`Item`] nothing declares. Method lookup tries `self` before
/// `&self`, so this one is chosen only if [`Found`] doesn't apply.
pub trait Missing {
    fn find(&self) -> Nothing {
        unreachable!("only its type is used")
    }
}

impl<const KEY: u64> Missing for Item<KEY> {}

/// What `find` returns. The signature is in its type, because a trait's method can't
/// be called in a constant.
pub trait Signed {
    const SIGNATURE: Option<&'static Signature>;
}

pub struct Nothing;

impl Signed for Nothing {
    const SIGNATURE: Option<&'static Signature> = None;
}

/// Check that an exported function exists and is what the pact says. It may be
/// exported under its full name (`math.double`) or its bare one (`double`).
pub const fn check_export<A: Signed, B: Signed>(
    name: &str,
    pact: &Signature,
    _full: &impl Fn() -> A,
    _bare: &impl Fn() -> B,
) {
    match (A::SIGNATURE, B::SIGNATURE) {
        (Some(rust), _) | (None, Some(rust)) => check(name, rust, pact),
        (None, None) => fail(&[
            "the pact exports `",
            name,
            "`, but no #[export] function has that name",
        ]),
    }
}

/// Check an import against its pact, if the pact has it.
pub const fn check_import<A: Signed>(name: &str, rust: &Signature, _pact: &impl Fn() -> A) {
    if let Some(pact) = A::SIGNATURE {
        check(name, rust, pact);
    }
}

pub const fn check(name: &str, rust: &Signature, pact: &Signature) {
    if !(params_fit(rust, pact) && result_fits(rust, pact)) {
        fail(&[
            "`",
            name,
            "` doesn't match the pact: the pact says `",
            pact.text,
            "`, but the Rust function is `",
            rust.text,
            "`",
        ]);
    }
}

/// Panic with all of `parts`: a panic in a constant can only print one string.
const fn fail(parts: &[&str]) -> ! {
    let mut text = [0; 4096];
    let mut len = 0;
    let mut p = 0;
    while p < parts.len() {
        let part = parts[p].as_bytes();
        if part.len() > text.len() - len {
            break;
        }
        let mut i = 0;
        while i < part.len() {
            text[len] = part[i];
            len += 1;
            i += 1;
        }
        p += 1;
    }
    match core::str::from_utf8(text.split_at(len).0) {
        Ok(text) => panic!("{}", text),
        Err(_) => unreachable!(),
    }
}

// ---------------------------------------------------------------------------
// Comparing
// ---------------------------------------------------------------------------

const fn params_fit(rust: &Signature, pact: &Signature) -> bool {
    let (mut rust_params, mut pact_params) = (rust.params, pact.params);
    if rust.state {
        // The first is the actor's state, which is the actor's own business.
        if rust_params.is_empty() || pact_params.is_empty() {
            return false;
        }
        rust_params = rust_params.split_at(1).1;
        pact_params = pact_params.split_at(1).1;
    }
    if rust_params.len() == pact_params.len() {
        return all_fit(rust_params, pact_params);
    }
    // One parameter takes several arguments as a tuple, or as a `Value`.
    let [one] = rust_params else {
        return false;
    };
    match one.get() {
        Shape::Any => true,
        Shape::Tuple(items) => all_fit(items, pact_params),
        _ => false,
    }
}

const fn result_fits(rust: &Signature, pact: &Signature) -> bool {
    if !rust.state {
        return fits(rust.result, pact.result);
    }
    let (Shape::Result(rust_ok, _), Shape::Result(ok, err)) = (rust.result, pact.result) else {
        return matches!(rust.result, Shape::Any) || matches!(pact.result, Shape::Any);
    };
    // `#[export]` turns the error into a string. The pact may leave out the state,
    // which the runtime keeps.
    let output = match rust_ok {
        Shape::Tuple([_, output]) => output,
        _ => rust_ok,
    };
    fits(&Shape::String, err) && (fits(rust_ok, ok) || fits(output, ok))
}

/// The same number of shapes, which all fit.
const fn all_fit(rust: &[&Shape], pact: &[&Shape]) -> bool {
    if rust.len() != pact.len() {
        return false;
    }
    let mut i = 0;
    while i < rust.len() {
        if !fits(rust[i], pact[i]) {
            return false;
        }
        i += 1;
    }
    true
}

/// Whether a Rust type can be what the pact says. `rust` may be cyclic; `pact` never
/// is, so this ends.
const fn fits(rust: &Shape, pact: &Shape) -> bool {
    use Shape::*;
    match (rust.get(), pact) {
        (Any, _) | (_, Any) => true,
        (Bool, Bool)
        | (U8, U8)
        | (U16, U16)
        | (U32, U32)
        | (U64, U64)
        | (S8, S8)
        | (S16, S16)
        | (S32, S32)
        | (S64, S64)
        | (F32, F32)
        | (F64, F64)
        | (Char, Char)
        | (String, String)
        | (Flags, Flags) => true,
        (List(r), List(p)) | (Option(r), Option(p)) | (Set(r), Set(p)) => fits(r, p),
        (Map(rk, rv), Map(pk, pv)) => fits(rk, pk) && fits(rv, pv),
        (Result(ro, re), Result(po, pe)) => fits(ro, po) && fits(re, pe),
        (Tuple(r), Tuple(p)) => all_fit(r, p),
        (Record { fields, open }, Record { fields: pact, .. }) => fields_fit(fields, pact, *open),
        (Variant(r), Variant(p)) => cases_fit(r, p),
        _ => false,
    }
}

/// Fields are found by name, so their order doesn't matter.
const fn fields_fit(rust: &[(&str, &Shape)], pact: &[(&str, &Shape)], open: bool) -> bool {
    if !open && rust.len() != pact.len() {
        return false;
    }
    let mut i = 0;
    while i < rust.len() {
        let mut found = open;
        let mut j = 0;
        while j < pact.len() {
            if same_name(rust[i].0, pact[j].0) {
                if !fits(rust[i].1, pact[j].1) {
                    return false;
                }
                found = true;
            }
            j += 1;
        }
        if !found {
            return false;
        }
        i += 1;
    }
    true
}

/// Cases are found by tag, which in a pact is their position.
const fn cases_fit(rust: &[Case], pact: &[Case]) -> bool {
    if rust.len() != pact.len() {
        return false;
    }
    let mut i = 0;
    while i < rust.len() {
        if rust[i].tag >= pact.len() {
            return false;
        }
        let case = &pact[rust[i].tag];
        let payload = match (rust[i].payload, case.payload) {
            (Some(r), Some(p)) => fits(r, p),
            (None, None) => true,
            _ => false,
        };
        if !payload || !same_name(rust[i].name, case.name) {
            return false;
        }
        i += 1;
    }
    true
}

/// `not-found`, `not_found` and `NotFound` are one name.
const fn same_name(a: &str, b: &str) -> bool {
    let (a, b) = (a.as_bytes(), b.as_bytes());
    let (mut i, mut j) = (0, 0);
    loop {
        while i < a.len() && matches!(a[i], b'-' | b'_') {
            i += 1;
        }
        while j < b.len() && matches!(b[j], b'-' | b'_') {
            j += 1;
        }
        if i == a.len() || j == b.len() {
            return i == a.len() && j == b.len();
        }
        if !a[i].eq_ignore_ascii_case(&b[j]) {
            return false;
        }
        i += 1;
        j += 1;
    }
}
