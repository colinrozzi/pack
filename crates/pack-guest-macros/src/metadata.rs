//! Compile-time metadata encoding for pack_types!() macro.
//!
//! Converts type descriptors to `packr_abi::Value` and encodes to CGRF bytes.
//! Also computes Merkle-tree hashes for type compatibility checking.

use crate::pact_parser::{Type, TypeDef};
use packr_abi::{
    encode, hash_function, hash_interface, hash_list, hash_map, hash_option, hash_record,
    hash_result, hash_set, hash_tuple, hash_variant, Binding, TypeHash, Value, ValueType,
    HASH_BOOL, HASH_CHAR, HASH_F32, HASH_F64, HASH_FLAGS, HASH_S16, HASH_S32, HASH_S64, HASH_S8,
    HASH_SELF_REF, HASH_STRING, HASH_U16, HASH_U32, HASH_U64, HASH_U8,
};
use std::collections::HashMap;

/// A function signature for metadata.
pub struct FuncSig {
    pub interface: String,
    pub name: String,
    pub params: Vec<(String, TypeDesc)>,
    pub results: Vec<TypeDesc>,
    /// The same signature, for the compiler to compare with the Rust function.
    pub signature: proc_macro2::TokenStream,
}

/// An interface-level generic type parameter (e.g. `type s`), embedded so
/// composition can tell which signature type-references are generic parameters.
pub struct TypeParam {
    pub name: String,
}

/// A type descriptor for metadata encoding.
pub enum TypeDesc {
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
    List(Box<TypeDesc>),
    Option(Box<TypeDesc>),
    Result {
        ok: Box<TypeDesc>,
        err: Box<TypeDesc>,
    },
    Record {
        name: std::string::String,
        fields: Vec<(std::string::String, TypeDesc)>,
    },
    Variant {
        name: std::string::String,
        cases: Vec<(std::string::String, Option<TypeDesc>)>,
    },
    Tuple(Vec<TypeDesc>),
    /// First-class `map<K, V>` — its own metadata tag and hash (distinct from
    /// `list<tuple<K, V>>`), matching the host.
    Map {
        key: Box<TypeDesc>,
        value: Box<TypeDesc>,
    },
    /// First-class `set<T>` — its own metadata tag and hash (distinct from
    /// `list<T>`), matching the host.
    Set(Box<TypeDesc>),
    /// A named type reference — used for interface-level generic parameters
    /// (e.g. `s`). The host decodes this as `Type::Ref(name)`; compose then
    /// binds it if `name` is a declared type parameter.
    Ref(std::string::String),
    Value,
}

impl TypeDesc {
    /// Convert to a packr_abi::Value variant representing a type-desc.
    pub fn to_value(&self) -> Value {
        match self {
            TypeDesc::Bool => variant_no_payload("bool", 0),
            TypeDesc::U8 => variant_no_payload("u8", 1),
            TypeDesc::U16 => variant_no_payload("u16", 2),
            TypeDesc::U32 => variant_no_payload("u32", 3),
            TypeDesc::U64 => variant_no_payload("u64", 4),
            TypeDesc::S8 => variant_no_payload("s8", 5),
            TypeDesc::S16 => variant_no_payload("s16", 6),
            TypeDesc::S32 => variant_no_payload("s32", 7),
            TypeDesc::S64 => variant_no_payload("s64", 8),
            TypeDesc::F32 => variant_no_payload("f32", 9),
            TypeDesc::F64 => variant_no_payload("f64", 10),
            TypeDesc::Char => variant_no_payload("char", 11),
            TypeDesc::String => variant_no_payload("string", 12),
            TypeDesc::Flags => variant_no_payload("flags", 13),
            TypeDesc::List(inner) => Value::Variant {
                type_name: "type-desc".into(),
                case_name: "list".into(),
                tag: 14,
                payload: vec![inner.to_value()],
            },
            TypeDesc::Option(inner) => Value::Variant {
                type_name: "type-desc".into(),
                case_name: "option".into(),
                tag: 15,
                payload: vec![inner.to_value()],
            },
            TypeDesc::Result { ok, err } => Value::Variant {
                type_name: "type-desc".into(),
                case_name: "result".into(),
                tag: 16,
                payload: vec![Value::Record {
                    type_name: "result-desc".into(),
                    fields: vec![("ok".into(), ok.to_value()), ("err".into(), err.to_value())],
                }],
            },
            TypeDesc::Record { name, fields } => Value::Variant {
                type_name: "type-desc".into(),
                case_name: "record".into(),
                tag: 17,
                payload: vec![Value::Record {
                    type_name: "record-desc".into(),
                    fields: vec![
                        ("name".into(), Value::String(name.clone())),
                        (
                            "fields".into(),
                            Value::List {
                                elem_type: ValueType::Record("".into()),
                                items: fields
                                    .iter()
                                    .map(|(n, t)| Value::Record {
                                        type_name: "field-desc".into(),
                                        fields: vec![
                                            ("name".into(), Value::String(n.clone())),
                                            ("type".into(), t.to_value()),
                                        ],
                                    })
                                    .collect(),
                            },
                        ),
                    ],
                }],
            },
            TypeDesc::Variant { name, cases } => Value::Variant {
                type_name: "type-desc".into(),
                case_name: "variant".into(),
                tag: 18,
                payload: vec![Value::Record {
                    type_name: "variant-desc".into(),
                    fields: vec![
                        ("name".into(), Value::String(name.clone())),
                        (
                            "cases".into(),
                            Value::List {
                                elem_type: ValueType::Record("".into()),
                                items: cases
                                    .iter()
                                    .map(|(n, t)| Value::Record {
                                        type_name: "case-desc".into(),
                                        fields: vec![
                                            ("name".into(), Value::String(n.clone())),
                                            (
                                                "payload".into(),
                                                match t {
                                                    Some(td) => Value::Option {
                                                        inner_type: ValueType::Variant("".into()),
                                                        value: Some(Box::new(td.to_value())),
                                                    },
                                                    None => Value::Option {
                                                        inner_type: ValueType::Variant("".into()),
                                                        value: None,
                                                    },
                                                },
                                            ),
                                        ],
                                    })
                                    .collect(),
                            },
                        ),
                    ],
                }],
            },
            TypeDesc::Tuple(items) => Value::Variant {
                type_name: "type-desc".into(),
                case_name: "tuple".into(),
                tag: 19,
                payload: vec![Value::List {
                    elem_type: ValueType::Variant("".into()),
                    items: items.iter().map(|t| t.to_value()).collect(),
                }],
            },
            // Mirrors the host's `encode_type_value` for `Type::Map` exactly
            // (TAG_MAP=22 with a `MapPayload` record carrying key/value), so the
            // host decodes it back as `Type::Map`.
            TypeDesc::Map { key, value } => Value::Variant {
                type_name: "type-desc".into(),
                case_name: "map".into(),
                tag: 22,
                payload: vec![Value::Record {
                    type_name: "MapPayload".into(),
                    fields: vec![
                        ("key".into(), key.to_value()),
                        ("value".into(), value.to_value()),
                    ],
                }],
            },
            // Mirrors the host's `encode_type_value` for `Type::Set` (TAG_SET=23
            // with the element type as the sole payload).
            TypeDesc::Set(elem) => Value::Variant {
                type_name: "type-desc".into(),
                case_name: "set".into(),
                tag: 23,
                payload: vec![elem.to_value()],
            },
            // Mirrors the host's `Type::Ref` encoding exactly (TAG_VARIANT with a
            // `TypeRef` record carrying just the name), so the host decodes it
            // back as `Type::Ref(name)`.
            TypeDesc::Ref(name) => Value::Variant {
                type_name: "type-desc".into(),
                case_name: "ref".into(),
                tag: 18,
                payload: vec![Value::Record {
                    type_name: "TypeRef".into(),
                    fields: vec![("name".into(), Value::String(name.clone()))],
                }],
            },
            TypeDesc::Value => variant_no_payload("value", 20),
        }
    }

    /// Compute the Merkle-tree hash of this type.
    ///
    /// Type names are NOT included (structural hashing).
    /// Field/case names ARE included.
    pub fn to_hash(&self) -> TypeHash {
        match self {
            TypeDesc::Bool => HASH_BOOL,
            TypeDesc::U8 => HASH_U8,
            TypeDesc::U16 => HASH_U16,
            TypeDesc::U32 => HASH_U32,
            TypeDesc::U64 => HASH_U64,
            TypeDesc::S8 => HASH_S8,
            TypeDesc::S16 => HASH_S16,
            TypeDesc::S32 => HASH_S32,
            TypeDesc::S64 => HASH_S64,
            TypeDesc::F32 => HASH_F32,
            TypeDesc::F64 => HASH_F64,
            TypeDesc::Char => HASH_CHAR,
            TypeDesc::String => HASH_STRING,
            TypeDesc::Flags => HASH_FLAGS,
            TypeDesc::List(inner) => hash_list(&inner.to_hash()),
            TypeDesc::Option(inner) => hash_option(&inner.to_hash()),
            TypeDesc::Result { ok, err } => hash_result(&ok.to_hash(), &err.to_hash()),
            TypeDesc::Tuple(items) => {
                let hashes: Vec<_> = items.iter().map(|t| t.to_hash()).collect();
                hash_tuple(&hashes)
            }
            TypeDesc::Map { key, value } => hash_map(&key.to_hash(), &value.to_hash()),
            TypeDesc::Set(elem) => hash_set(&elem.to_hash()),
            TypeDesc::Record { fields, .. } => {
                // Sort fields by name for canonical ordering
                let mut sorted: Vec<_> = fields
                    .iter()
                    .map(|(n, t)| (n.as_str(), t.to_hash()))
                    .collect();
                sorted.sort_by(|a, b| a.0.cmp(b.0));
                hash_record(&sorted)
            }
            TypeDesc::Variant { cases, .. } => {
                // Sort cases by name for canonical ordering
                let mut sorted: Vec<_> = cases
                    .iter()
                    .map(|(n, t)| (n.as_str(), t.as_ref().map(|td| td.to_hash())))
                    .collect();
                sorted.sort_by(|a, b| a.0.cmp(b.0));
                hash_variant(&sorted)
            }
            // A generic parameter reference — a stable placeholder hash. The
            // guest's generic interface hash is EXPECTED to differ from the
            // concrete side (that mismatch is what triggers compose-time
            // reconciliation, which is unify-based and does not use this hash).
            TypeDesc::Ref(_) => HASH_SELF_REF,
            TypeDesc::Value => HASH_SELF_REF, // Treat 'value' as self-ref for now
        }
    }
}

/// Compute the hash for a function signature.
pub fn hash_func_sig(sig: &FuncSig) -> TypeHash {
    let param_hashes: Vec<_> = sig.params.iter().map(|(_, t)| t.to_hash()).collect();
    let result_hashes: Vec<_> = sig.results.iter().map(|t| t.to_hash()).collect();
    hash_function(&param_hashes, &result_hashes)
}

/// An interface with its computed hash.
pub struct InterfaceHash {
    pub name: String,
    pub hash: TypeHash,
}

/// Compute per-interface hashes from function signatures.
///
/// Groups functions by interface name and computes a hash for each interface.
pub fn compute_interface_hashes(funcs: &[FuncSig]) -> Vec<InterfaceHash> {
    // Group functions by interface
    let mut by_interface: HashMap<&str, Vec<&FuncSig>> = HashMap::new();
    for sig in funcs {
        by_interface.entry(&sig.interface).or_default().push(sig);
    }

    // Compute hash for each interface
    let mut result: Vec<InterfaceHash> = by_interface
        .into_iter()
        .map(|(iface_name, funcs)| {
            // Create bindings for each function (sorted by name)
            let mut bindings: Vec<_> = funcs
                .iter()
                .map(|f| Binding {
                    name: f.name.as_str(),
                    hash: hash_func_sig(f),
                })
                .collect();
            bindings.sort_by(|a, b| a.name.cmp(b.name));

            let iface_hash = hash_interface(
                iface_name,
                &[], // No type bindings for now (types are inlined)
                &bindings,
            );

            InterfaceHash {
                name: iface_name.to_string(),
                hash: iface_hash,
            }
        })
        .collect();

    // Sort by interface name for deterministic output
    result.sort_by(|a, b| a.name.cmp(&b.name));
    result
}

fn variant_no_payload(case_name: &str, tag: usize) -> Value {
    Value::Variant {
        type_name: "type-desc".into(),
        case_name: case_name.into(),
        tag,
        payload: vec![],
    }
}

fn func_sig_to_value(sig: &FuncSig) -> Value {
    Value::Record {
        type_name: "function-sig".into(),
        fields: vec![
            ("interface".into(), Value::String(sig.interface.clone())),
            ("name".into(), Value::String(sig.name.clone())),
            (
                "params".into(),
                Value::List {
                    elem_type: ValueType::Record("".into()),
                    items: sig
                        .params
                        .iter()
                        .map(|(name, ty)| Value::Record {
                            type_name: "param-sig".into(),
                            fields: vec![
                                ("name".into(), Value::String(name.clone())),
                                ("type".into(), ty.to_value()),
                            ],
                        })
                        .collect(),
                },
            ),
            (
                "results".into(),
                Value::List {
                    elem_type: ValueType::Variant("".into()),
                    items: sig.results.iter().map(|t| t.to_value()).collect(),
                },
            ),
        ],
    }
}

/// Convert an InterfaceHash to a Value for encoding.
fn interface_hash_to_value(ih: &InterfaceHash) -> Value {
    let (a, b, c, d) = ih.hash.to_u64s();
    Value::Record {
        type_name: "interface-hash".into(),
        fields: vec![
            ("name".into(), Value::String(ih.name.clone())),
            (
                "hash".into(),
                Value::Tuple(vec![
                    Value::U64(a),
                    Value::U64(b),
                    Value::U64(c),
                    Value::U64(d),
                ]),
            ),
        ],
    }
}

/// Encode metadata (imports, exports, and interface hashes) into CGRF bytes.
pub fn encode_metadata(
    imports: &[FuncSig],
    exports: &[FuncSig],
    type_params: &[TypeParam],
) -> Vec<u8> {
    // Compute interface hashes
    let import_hashes = compute_interface_hashes(imports);
    let export_hashes = compute_interface_hashes(exports);

    let mut fields = vec![
        (
            "imports".into(),
            Value::List {
                elem_type: ValueType::Record("".into()),
                items: imports.iter().map(func_sig_to_value).collect(),
            },
        ),
        (
            "exports".into(),
            Value::List {
                elem_type: ValueType::Record("".into()),
                items: exports.iter().map(func_sig_to_value).collect(),
            },
        ),
        (
            "import-hashes".into(),
            Value::List {
                elem_type: ValueType::Record("".into()),
                items: import_hashes.iter().map(interface_hash_to_value).collect(),
            },
        ),
        (
            "export-hashes".into(),
            Value::List {
                elem_type: ValueType::Record("".into()),
                items: export_hashes.iter().map(interface_hash_to_value).collect(),
            },
        ),
    ];

    // Interface-level generic parameters. Emitted only when present, so a
    // non-generic pack encodes byte-identically to before this field existed.
    // Format matches the host decoder (`decode_type_param_list` in
    // crates/pack-core/src/metadata.rs): a list of `{name}` records.
    if !type_params.is_empty() {
        fields.push((
            "type-params".into(),
            Value::List {
                elem_type: ValueType::Record("".into()),
                items: type_params.iter().map(type_param_to_value).collect(),
            },
        ));
    }

    let metadata = Value::Record {
        type_name: "package-metadata".into(),
        fields,
    };

    encode(&metadata).expect("failed to encode metadata")
}

fn type_param_to_value(tp: &TypeParam) -> Value {
    Value::Record {
        type_name: "type-param".into(),
        fields: vec![("name".into(), Value::String(tp.name.clone()))],
    }
}

/// Find the definition of `name` applied to `args` type arguments. A name that
/// isn't declared, or is declared with another number of parameters, is an
/// error: publishing it as anything else would publish the wrong interface.
fn resolve_typedef<'a>(
    name: &str,
    args: usize,
    types: &'a [TypeDef],
    params: &[std::string::String],
) -> Result<&'a TypeDef, std::string::String> {
    if let Some(td) = types
        .iter()
        .find(|td| td.name() == name && td.type_params().len() == args)
    {
        return Ok(td);
    }
    let declared = types.iter().find(|td| td.name() == name);
    let arity = match declared {
        Some(td) => td.type_params().len(),
        None if name == "value" || params.iter().any(|p| p == name) => 0,
        None => return Err(format!("unknown type `{name}`")),
    };
    let s = if arity == 1 { "" } else { "s" };
    Err(format!(
        "type `{name}` takes {arity} type argument{s}, got {args}"
    ))
}

/// Check that every type named in `td`'s body is declared, whether or not a
/// function uses `td`. `types` and `params` are what's in scope around it.
pub fn check_typedef(
    td: &TypeDef,
    types: &[TypeDef],
    params: &[std::string::String],
) -> Result<(), std::string::String> {
    let mut scope = td.type_params().to_vec();
    scope.extend_from_slice(params);
    let checked = match td {
        TypeDef::Alias { ty, .. } => check_type(ty, types, &scope),
        TypeDef::Record { fields, .. } => fields
            .iter()
            .try_for_each(|(_, t)| check_type(t, types, &scope)),
        TypeDef::Variant { cases, .. } => cases
            .iter()
            .filter_map(|c| c.payload.as_ref())
            .try_for_each(|t| check_type(t, types, &scope)),
        TypeDef::Enum { .. } | TypeDef::Flags { .. } => Ok(()),
    };
    checked.map_err(|e| format!("in type `{}`: {e}", td.name()))
}

/// Check the names in `ty` without expanding the definitions they refer to, so
/// this terminates on recursive types.
fn check_type(
    ty: &Type,
    types: &[TypeDef],
    params: &[std::string::String],
) -> Result<(), std::string::String> {
    match ty {
        Type::List(t) | Type::Option(t) | Type::Set(t) => check_type(t, types, params),
        Type::Result { ok, err } => [ok, err]
            .into_iter()
            .flatten()
            .try_for_each(|t| check_type(t, types, params)),
        Type::Tuple(items) => items.iter().try_for_each(|t| check_type(t, types, params)),
        Type::Map { key, value } => {
            check_type(key, types, params)?;
            check_type(value, types, params)
        }
        Type::Named(name) if name == "value" || params.contains(name) => Ok(()),
        Type::Named(name) => resolve_typedef(name, 0, types, params).map(|_| ()),
        Type::App { name, args } => {
            resolve_typedef(name, args.len(), types, params)?;
            args.iter().try_for_each(|t| check_type(t, types, params))
        }
        Type::Bool
        | Type::U8
        | Type::U16
        | Type::U32
        | Type::U64
        | Type::S8
        | Type::S16
        | Type::S32
        | Type::S64
        | Type::F32
        | Type::F64
        | Type::Char
        | Type::String
        | Type::SelfRef => Ok(()),
    }
}

/// Convert a type in a function signature to a TypeDesc. A type name that isn't
/// declared, or a generic with the wrong number of arguments, is an error.
///
/// A `Named` whose name is one of `params` (the enclosing interface's generic
/// parameters) becomes a `TypeDesc::Ref` preserving the name, so the host
/// decodes it as `Type::Ref(name)` and compose-time unification can bind it.
pub fn signature_type_to_type_desc(
    ty: &Type,
    types: &[TypeDef],
    params: &[std::string::String],
) -> Result<TypeDesc, std::string::String> {
    // Before expanding: this also sees arguments that expansion would drop.
    check_type(ty, types, params).map_err(|e| {
        if e.starts_with("unknown type") {
            format!("{e} (a type must be declared before the function that uses it)")
        } else {
            e
        }
    })?;
    pact_type_to_type_desc(ty, types, params)
}

fn pact_type_to_type_desc(
    ty: &Type,
    types: &[TypeDef],
    params: &[std::string::String],
) -> Result<TypeDesc, std::string::String> {
    Ok(match ty {
        Type::Bool => TypeDesc::Bool,
        Type::U8 => TypeDesc::U8,
        Type::U16 => TypeDesc::U16,
        Type::U32 => TypeDesc::U32,
        Type::U64 => TypeDesc::U64,
        Type::S8 => TypeDesc::S8,
        Type::S16 => TypeDesc::S16,
        Type::S32 => TypeDesc::S32,
        Type::S64 => TypeDesc::S64,
        Type::F32 => TypeDesc::F32,
        Type::F64 => TypeDesc::F64,
        Type::Char => TypeDesc::Char,
        Type::String => TypeDesc::String,
        Type::List(inner) => {
            TypeDesc::List(Box::new(pact_type_to_type_desc(inner, types, params)?))
        }
        Type::Option(inner) => {
            TypeDesc::Option(Box::new(pact_type_to_type_desc(inner, types, params)?))
        }
        Type::Result { ok, err } => TypeDesc::Result {
            // `_` maps to Bool for ok / String for err to match the handler-side
            // pact parser's convention (see `parse_result` in pack/src/parser/pact.rs).
            // Semantically odd, but the two sides must agree on the hash.
            ok: Box::new(match ok {
                Some(t) => pact_type_to_type_desc(t, types, params)?,
                None => TypeDesc::Bool,
            }),
            err: Box::new(match err {
                Some(t) => pact_type_to_type_desc(t, types, params)?,
                None => TypeDesc::String,
            }),
        },
        Type::Tuple(items) => TypeDesc::Tuple(
            items
                .iter()
                .map(|t| pact_type_to_type_desc(t, types, params))
                .collect::<Result<_, _>>()?,
        ),
        Type::Map { key, value } => TypeDesc::Map {
            // First-class in metadata — its own tag/hash (matching the host).
            key: Box::new(pact_type_to_type_desc(key, types, params)?),
            value: Box::new(pact_type_to_type_desc(value, types, params)?),
        },
        Type::Set(elem) => TypeDesc::Set(Box::new(
            // First-class in metadata — its own tag/hash (matching the host).
            pact_type_to_type_desc(elem, types, params)?,
        )),
        // An in-scope generic parameter survives as a named ref.
        Type::Named(name) if params.contains(name) => TypeDesc::Ref(name.clone()),
        Type::Named(name) if name == "value" => TypeDesc::Value,
        Type::Named(name) => {
            typedef_to_type_desc(resolve_typedef(name, 0, types, params)?, types, params)?
        }
        // A generic instantiation describes (and hashes) as its instantiated
        // structure — erasure means `pair<u32, string>` is metadata-identical
        // to a plain record of the same shape, which keeps host and guest
        // hashes in agreement.
        Type::App { name, args } => {
            let td = resolve_typedef(name, args.len(), types, params)?;
            typedef_to_type_desc(&td.instantiate(args), types, params)?
        }
        Type::SelfRef => TypeDesc::Value,
    })
}

/// Convert a Pact TypeDef to a TypeDesc.
fn typedef_to_type_desc(
    td: &TypeDef,
    types: &[TypeDef],
    params: &[std::string::String],
) -> Result<TypeDesc, std::string::String> {
    Ok(match td {
        TypeDef::Alias { ty, .. } => pact_type_to_type_desc(ty, types, params)?,
        TypeDef::Record { name, fields, .. } => TypeDesc::Record {
            name: name.clone(),
            fields: fields
                .iter()
                .map(|(n, t)| Ok((n.clone(), pact_type_to_type_desc(t, types, params)?)))
                .collect::<Result<_, std::string::String>>()?,
        },
        TypeDef::Variant { name, cases, .. } => TypeDesc::Variant {
            name: name.clone(),
            cases: cases
                .iter()
                .map(|c| {
                    let payload = c
                        .payload
                        .as_ref()
                        .map(|t| pact_type_to_type_desc(t, types, params))
                        .transpose()?;
                    Ok((c.name.clone(), payload))
                })
                .collect::<Result<_, std::string::String>>()?,
        },
        TypeDef::Enum { name, cases } => TypeDesc::Variant {
            name: name.clone(),
            cases: cases.iter().map(|c| (c.clone(), None)).collect(),
        },
        TypeDef::Flags { .. } => TypeDesc::Flags,
    })
}
