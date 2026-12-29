//! `HasShape` for a derived type: what it looks like on the wire, as a constant the
//! guest macros compare with the pact (`packr_abi::signature`).

use proc_macro2::{TokenStream, TokenTree};
use quote::{quote, ToTokens};
use syn::{Data, DeriveInput, Fields, GenericParam};

use crate::{get_rename, get_tag, has_forward_compatible};

pub fn derive_shape(input: &DeriveInput, krate: &TokenStream) -> TokenStream {
    let sig = quote! { #krate::signature };
    let name = &input.ident;
    let field = |ty: &syn::Type| field_shape(input, ty, &sig);

    let shape = match &input.data {
        Data::Struct(data) => {
            let open = has_forward_compatible(&input.attrs);
            match &data.fields {
                Fields::Named(_) => record(&data.fields, open, &sig, &field),
                // A tuple struct that takes any number of fields isn't a pact type.
                Fields::Unnamed(_) if open => quote! { #sig::Shape::Any },
                fields => {
                    let items = fields.iter().map(|f| field(&f.ty));
                    quote! { #sig::Shape::Tuple(&[#(#items),*]) }
                }
            }
        }
        Data::Enum(data) => {
            let cases = data.variants.iter().enumerate().map(|(i, variant)| {
                let tag = get_tag(&variant.attrs).unwrap_or(i);
                let name = plain(variant.ident.to_string());
                let payload = match &variant.fields {
                    Fields::Unit => quote! { None },
                    Fields::Unnamed(f) if f.unnamed.len() == 1 => {
                        let shape = field(&f.unnamed[0].ty);
                        quote! { Some(#shape) }
                    }
                    // Pact has no case with several payloads, so it can't say this.
                    Fields::Unnamed(_) => quote! { Some(&#sig::Shape::Any) },
                    fields => {
                        let shape = record(fields, false, &sig, &field);
                        quote! { Some(&#shape) }
                    }
                };
                quote! {
                    #sig::Case { tag: #tag, name: #name, payload: ::core::option::Option::#payload }
                }
            });
            quote! { #sig::Shape::Variant(&[#(#cases),*]) }
        }
        Data::Union(_) => return quote! {},
    };

    // A static may refer to itself, so it can describe a recursive type; a constant
    // can't. But a static can't be generic.
    let value = if input.generics.params.is_empty() {
        quote! {{
            static SHAPE: #sig::Shape = #shape;
            const NAMED: #sig::Shape = #sig::Shape::Named(#sig::Named::new(&SHAPE));
            &NAMED
        }}
    } else {
        quote! { &#shape }
    };

    let mut generics = input.generics.clone();
    for param in generics.type_params_mut() {
        param.bounds.push(syn::parse_quote!(#sig::HasShape));
    }
    let (impl_generics, ty_generics, where_clause) = generics.split_for_impl();
    quote! {
        impl #impl_generics #sig::HasShape for #name #ty_generics #where_clause {
            const SHAPE: &'static #sig::Shape = {
                #[allow(unused_imports)]
                use #sig::Unknown as _;
                #value
            };
        }
    }
}

fn record(
    fields: &Fields,
    open: bool,
    sig: &TokenStream,
    field: &impl Fn(&syn::Type) -> TokenStream,
) -> TokenStream {
    let fields = fields.iter().map(|f| {
        let ident = f.ident.as_ref().expect("a named field").to_string();
        let name = get_rename(&f.attrs).unwrap_or_else(|| plain(ident));
        let shape = field(&f.ty);
        quote! { (#name, #shape) }
    });
    quote! { #sig::Shape::Record { fields: &[#(#fields),*], open: #open } }
}

/// `r#type` is `type`.
fn plain(ident: String) -> String {
    ident.trim_start_matches("r#").to_string()
}

fn field_shape(input: &DeriveInput, ty: &syn::Type, sig: &TokenStream) -> TokenStream {
    let known = input.generics.params.is_empty() || is_std(ty.to_token_stream(), input);
    if known {
        let ty = replace_self(ty.to_token_stream(), input);
        quote! { #sig::Probe::<#ty>::SHAPE }
    } else {
        // It may lead back to the type itself, which a constant can't follow.
        quote! { &#sig::Shape::Any }
    }
}

/// Whether a field of a generic type is made only of its parameters and types that
/// can't contain it.
fn is_std(ty: TokenStream, input: &DeriveInput) -> bool {
    const STD: &[&str] = &[
        "alloc",
        "std",
        "core",
        "string",
        "vec",
        "option",
        "result",
        "boxed",
        "collections",
        "String",
        "Vec",
        "Option",
        "Result",
        "Box",
        "BTreeMap",
        "BTreeSet",
        "bool",
        "char",
        "u8",
        "u16",
        "u32",
        "u64",
        "i8",
        "i16",
        "i32",
        "i64",
        "f32",
        "f64",
    ];
    ty.into_iter().all(|token| match token {
        TokenTree::Ident(ident) => {
            STD.iter().any(|name| ident == name)
                || input.generics.params.iter().any(|param| match param {
                    GenericParam::Type(t) => t.ident == ident,
                    GenericParam::Const(c) => c.ident == ident,
                    GenericParam::Lifetime(_) => false,
                })
        }
        TokenTree::Group(group) => is_std(group.stream(), input),
        // A lifetime is a `'` and an ident; a static can't name one.
        TokenTree::Punct(punct) => punct.as_char() != '\'',
        TokenTree::Literal(_) => true,
    })
}

/// `Self`, which a static in the impl can't use, as the type's name.
fn replace_self(ty: TokenStream, input: &DeriveInput) -> TokenStream {
    ty.into_iter()
        .map(|token| match token {
            TokenTree::Ident(ident) if ident == "Self" => TokenTree::Ident(input.ident.clone()),
            TokenTree::Group(group) => {
                let stream = replace_self(group.stream(), input);
                let mut new = proc_macro2::Group::new(group.delimiter(), stream);
                new.set_span(group.span());
                TokenTree::Group(new)
            }
            token => token,
        })
        .collect()
}
