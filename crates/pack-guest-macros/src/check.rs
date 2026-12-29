//! What the macros emit so the compiler can check Rust signatures against the pact:
//! constants, and lookups by name, for `packr_abi::signature` (`packr_guest`'s
//! `__signature`), which explains how the sides find each other.

use proc_macro2::TokenStream;
use quote::{quote, ToTokens};

use crate::codegen::format_function_signature;
use crate::metadata::FuncSig;
use crate::pact_parser::{Function, Type, TypeDef};

/// The key of an export or import. Two names with one hash would be compared with
/// each other; at 64 bits that won't happen.
fn key(kind: &str, name: &str) -> u64 {
    // FNV-1a
    let mut hash = 0xcbf2_9ce4_8422_2325_u64;
    for byte in kind.bytes().chain([b' ']).chain(name.bytes()) {
        hash = (hash ^ u64::from(byte)).wrapping_mul(0x0100_0000_01b3);
    }
    hash
}

pub fn full_name(interface: &str, name: &str) -> String {
    if interface.is_empty() {
        name.to_string()
    } else {
        format!("{interface}.{name}")
    }
}

/// Wrap checks so that their names don't leak into the pack.
fn hidden(body: TokenStream) -> TokenStream {
    quote! {
        const _: () = {
            #[allow(unused_imports)]
            use packr_guest::__signature::{self as sig, Found as _, Missing as _, Unknown as _};
            #body
        };
    }
}

/// Make `signature` the one `kind name` is found by. `n` tells several in one block apart.
fn declare(kind: &str, name: &str, signature: &TokenStream, n: usize) -> TokenStream {
    let key = key(kind, name);
    let by = quote::format_ident!("Declared{}", n);
    quote! {
        pub struct #by;
        impl sig::Signed for #by {
            const SIGNATURE: ::core::option::Option<&'static sig::Signature> =
                ::core::option::Option::Some(&#signature);
        }
        impl sig::Found<#by> for sig::Item<#key> {}
    }
}

/// `#[export]`: this pack exports `name`.
pub fn declare_export(name: &str, rust: &TokenStream) -> TokenStream {
    hidden(declare("export", name, rust, 0))
}

/// `pack_types!`: the pact imports these.
pub fn declare_imports<'a>(imports: impl Iterator<Item = Declared<'a>>) -> TokenStream {
    let mut seen = std::collections::HashSet::new();
    let declared = imports
        .map(|i| (full_name(i.interface, i.name), i.signature))
        .filter(|(name, _)| seen.insert(name.clone()))
        .enumerate()
        .map(|(n, (name, signature))| declare("import", &name, signature, n));
    hidden(quote! { #(#declared)* })
}

/// A function the pact declares.
pub struct Declared<'a> {
    /// Empty if it isn't in an interface.
    pub interface: &'a str,
    pub name: &'a str,
    pub signature: &'a TokenStream,
}

impl<'a> From<&'a FuncSig> for Declared<'a> {
    fn from(sig: &'a FuncSig) -> Self {
        Declared {
            interface: &sig.interface,
            name: &sig.name,
            signature: &sig.signature,
        }
    }
}

/// `pack_types!` and `world!`: each of these is exported, with its signature.
pub fn check_exports<'a>(exports: impl Iterator<Item = Declared<'a>>) -> TokenStream {
    // One constant each, so that every mistake is reported.
    let checks = exports.map(|e| {
        let name = full_name(e.interface, e.name);
        let (full, bare) = (key("export", &name), key("export", e.name));
        let pact = e.signature;
        hidden(quote! {
            sig::check_export(
                #name,
                &#pact,
                &|| sig::Item::<#full>.find(),
                &|| sig::Item::<#bare>.find(),
            );
        })
    });
    quote! { #(#checks)* }
}

/// `#[import]`: if `pack_types!` declares this import, it is the same.
pub fn check_import(module: &str, name: &str, rust: &TokenStream) -> TokenStream {
    let name = full_name(module, name);
    let key = key("import", &name);
    hidden(quote! { sig::check_import(#name, &#rust, &|| sig::Item::<#key>.find()); })
}

/// The macro has both sides itself.
pub fn check(name: &str, rust: &TokenStream, pact: &TokenStream) -> TokenStream {
    hidden(quote! { sig::check(#name, &#rust, &#pact); })
}

/// A Rust function's signature. No `output` means that nobody looks at the result.
pub fn rust_signature(
    name: &syn::Ident,
    params: &[(syn::Ident, syn::Type)],
    output: Option<&syn::Type>,
    state: bool,
) -> TokenStream {
    let shape = |ty: &syn::Type| quote! { sig::Probe::<#ty>::SHAPE };
    let params_text: Vec<String> = params
        .iter()
        .map(|(name, ty)| format!("{name}: {}", type_text(ty)))
        .collect();
    let mut text = format!("fn {name}({})", params_text.join(", "));
    if let Some(ty) = output {
        text.push_str(&format!(" -> {}", type_text(ty)));
    }
    let result = output.map_or(quote! { &sig::Shape::Any }, shape);
    let params = params.iter().map(|(_, ty)| shape(ty));
    quote! {
        sig::Signature { params: &[#(#params),*], result: #result, state: #state, text: #text }
    }
}

/// The signature of a function as written.
pub fn rust_fn_signature(sig: &syn::Signature) -> TokenStream {
    let params: Vec<_> = sig
        .inputs
        .iter()
        .filter_map(|input| match input {
            syn::FnArg::Typed(param) => {
                let name = match &*param.pat {
                    syn::Pat::Ident(pat) => pat.ident.clone(),
                    _ => quote::format_ident!("_"),
                };
                Some((name, (*param.ty).clone()))
            }
            syn::FnArg::Receiver(_) => None,
        })
        .collect();
    let unit = syn::parse_quote!(());
    let output = match &sig.output {
        syn::ReturnType::Default => &unit,
        syn::ReturnType::Type(_, ty) => ty,
    };
    rust_signature(&sig.ident, &params, Some(output), false)
}

/// A type as people write it: tokens print with spaces between all of them.
fn type_text(ty: &syn::Type) -> String {
    let tokens = ty.to_token_stream().to_string();
    let is_word = |c: char| c.is_alphanumeric() || c == '_';
    let mut text = String::new();
    let mut chars = tokens.chars().peekable();
    while let Some(c) = chars.next() {
        let between_words =
            text.chars().last().is_some_and(is_word) && chars.peek().is_some_and(|c| is_word(*c));
        if c != ' ' || between_words {
            text.push(c);
        }
        if matches!(c, ',' | ';') && chars.peek().is_some() {
            text.push(' ');
        }
    }
    text
}

/// A pact function's signature. `types` and `params` (the interface's type parameters)
/// are what is in scope.
pub fn pact_signature(func: &Function, types: &[TypeDef], params: &[String]) -> TokenStream {
    let mut shapes = Shapes {
        types,
        params,
        inside: Vec::new(),
    };
    let text = format_function_signature(func);
    let param_shapes: Vec<_> = func.params.iter().map(|(_, t)| shapes.of(t)).collect();
    let results: Vec<_> = func.results.iter().map(|t| shapes.of(t)).collect();
    let result = match &results[..] {
        [one] => one.clone(),
        _ => quote! { &sig::Shape::Tuple(&[#(#results),*]) },
    };
    quote! {
        sig::Signature {
            params: &[#(#param_shapes),*],
            result: #result,
            state: false,
            text: #text,
        }
    }
}

struct Shapes<'a> {
    types: &'a [TypeDef],
    params: &'a [String],
    /// The definitions being expanded, so a recursive type ends.
    inside: Vec<String>,
}

impl Shapes<'_> {
    /// A reference to the `Shape` of a type. What can't be known is `Any`.
    fn of(&mut self, ty: &Type) -> TokenStream {
        let shape = match ty {
            Type::Bool => quote! { Bool },
            Type::U8 => quote! { U8 },
            Type::U16 => quote! { U16 },
            Type::U32 => quote! { U32 },
            Type::U64 => quote! { U64 },
            Type::S8 => quote! { S8 },
            Type::S16 => quote! { S16 },
            Type::S32 => quote! { S32 },
            Type::S64 => quote! { S64 },
            Type::F32 => quote! { F32 },
            Type::F64 => quote! { F64 },
            Type::Char => quote! { Char },
            Type::String => quote! { String },
            Type::List(t) => {
                let t = self.of(t);
                quote! { List(#t) }
            }
            Type::Option(t) => {
                let t = self.of(t);
                quote! { Option(#t) }
            }
            Type::Set(t) => {
                let t = self.of(t);
                quote! { Set(#t) }
            }
            Type::Map { key, value } => {
                let (key, value) = (self.of(key), self.of(value));
                quote! { Map(#key, #value) }
            }
            Type::Result { ok, err } => {
                // `_` is a result nobody is interested in.
                let mut arm = |t: &Option<Box<Type>>| match t {
                    Some(t) => self.of(t),
                    None => quote! { &sig::Shape::Any },
                };
                let (ok, err) = (arm(ok), arm(err));
                quote! { Result(#ok, #err) }
            }
            Type::Tuple(items) => {
                let items = items.iter().map(|t| self.of(t));
                quote! { Tuple(&[#(#items),*]) }
            }
            Type::Named(name) => return self.named(name, &[]),
            Type::App { name, args } => return self.named(name, args),
            Type::SelfRef => quote! { Any },
        };
        quote! { &sig::Shape::#shape }
    }

    fn named(&mut self, name: &str, args: &[Type]) -> TokenStream {
        let types = self.types;
        let def = types
            .iter()
            .find(|td| td.name() == name && td.type_params().len() == args.len());
        let is_param = self.params.iter().any(|p| p == name);
        let (Some(def), false) = (def, is_param || self.inside.iter().any(|n| n == name)) else {
            return quote! { &sig::Shape::Any };
        };
        self.inside.push(name.to_string());
        let shape = self.def(&def.instantiate(args));
        self.inside.pop();
        shape
    }

    fn def(&mut self, def: &TypeDef) -> TokenStream {
        let case = |(tag, name, payload): (usize, &String, Option<TokenStream>)| {
            let payload = match payload {
                Some(shape) => quote! { ::core::option::Option::Some(#shape) },
                None => quote! { ::core::option::Option::None },
            };
            quote! { sig::Case { tag: #tag, name: #name, payload: #payload } }
        };
        let shape = match def {
            TypeDef::Alias { ty, .. } => return self.of(ty),
            TypeDef::Record { fields, .. } => {
                let fields = fields.iter().map(|(name, ty)| {
                    let shape = self.of(ty);
                    quote! { (#name, #shape) }
                });
                quote! { Record { fields: &[#(#fields),*], open: false } }
            }
            TypeDef::Variant { cases, .. } => {
                let cases = cases.iter().enumerate().map(|(tag, c)| {
                    let payload = c.payload.as_ref().map(|t| self.of(t));
                    case((tag, &c.name, payload))
                });
                quote! { Variant(&[#(#cases),*]) }
            }
            TypeDef::Enum { cases, .. } => {
                let cases = cases.iter().enumerate();
                let cases = cases.map(|(tag, name)| case((tag, name, None)));
                quote! { Variant(&[#(#cases),*]) }
            }
            TypeDef::Flags { .. } => quote! { Flags },
        };
        quote! { &sig::Shape::#shape }
    }
}
