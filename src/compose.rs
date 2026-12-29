//! Component composition — Milestone 2.
//!
//! Compose N isolated wasm "components" into ONE multi-memory wasm binary,
//! wiring each consumer's pact import to the providing component's pact export
//! through a statically-generated **bridging shim**.
//!
//! # The model (see `docs/component-composition.md`)
//!
//! The composite is a single module with **one memory per component**: the entry
//! component is memory 0, each other component gets memories 1, 2, …. Each
//! component keeps its own `__stack_pointer`, data and heap in its own memory, so
//! their addresses can never collide — the whole reconciliation bug class the
//! retired fusion suffered is structurally impossible here.
//!
//! # How it works
//!
//! `wasm-merge` (with [`MERGE_FEATURES`]) does the module merge: with the entry module
//! placed FIRST it becomes memory 0 (its exports stay canonical: `memory`,
//! `__pack_alloc`, `__pack_free`, its pact functions — that is what theater
//! loads). Each subsequent component is placed under a unique merge name and gets
//! memories 1, 2, …; its exports are pre-renamed to a component-scoped prefix
//! (`__c_<name>_<export>`) so they survive the merge, are findable by name, and
//! never collide with any other component's.
//!
//! This module is the walrus post-pass that:
//!
//! 1. Pre-renames every non-entry component's exports to `__c_<name>_<export>`,
//!    and moves every component's linked imports (and a non-entry one's host
//!    imports) to a module unique to that component, so an import two components
//!    share is never mistaken for the other's.
//! 2. Shells out to `wasm-merge` to produce the multi-memory module (entry first).
//! 3. For each link, builds a shim (alloc in the provider's memory → copy in →
//!    call the provider's renamed export → copy result out into the consumer's
//!    memory → free) and rewrites every call to the consumer's imported function
//!    to call the shim instead, then deletes the now-dead import.
//! 4. Removes the `__c_*` scaffolding exports so the composite presents only the
//!    entry component's surface (`memory`, `__pack_alloc`/`__pack_free`, pacts).
//!
//! Each shim is pure byte-shuffling over the actor ABI
//! (`fn(in_ptr, in_len, out_ptr_ptr, out_len_ptr) -> status`), copying between
//! the CONSUMER's memory and the PROVIDER's memory (any two of the N memories),
//! so it never needs to know the pact's high-level types.
//!
//! # Which import goes where
//!
//! [`compose`] wires exactly the links it is given. [`compose_auto`] first completes
//! them with [`auto_link`]: an import that exactly one other component exports is
//! linked to it. `packr compose` does the same.
//!
//! # Hash-checking
//!
//! The design says a link is valid iff the consumer's import interface and the
//! provider's export interface have matching Merkle interface hashes. Before
//! wiring, [`verify_link_hashes`] statically reads each component's per-interface
//! hashes from its `__pack_types` (`CGRF`) metadata (via
//! [`crate::metadata::find_cgrf_metadata`] + [`crate::metadata::decode_metadata_with_hashes`],
//! no instantiation) and rejects any link whose two sides disagree — surfacing a
//! signature drift at compose time instead of as a runtime mis-marshal. A link
//! whose components carry no embedded hashes (or a name-remapped link) is left
//! name-wired; the check is an added safety net, not a prerequisite for the
//! transform.

use anyhow::{anyhow, Context, Result};
use std::collections::{HashMap, HashSet};
use walrus::ir::{
    BinaryOp, Binop, Call, Const, IfElse, Instr, InstrSeqType, LoadKind, LocalGet, LocalSet,
    LocalTee, MemArg, MemoryCopy, Select, Store, StoreKind, UnaryOp, Unop, Value as IrValue,
};
use walrus::{
    ExportItem, FunctionBuilder, FunctionId, ImportKind, LocalId, MemoryId, Module, ValType,
};

/// The canonical exports the entry component keeps (and every component has).
const EXPORT_MEMORY: &str = "memory";
const EXPORT_ALLOC: &str = "__pack_alloc";
const EXPORT_FREE: &str = "__pack_free";

/// A component to be composed: a plain actor wasm plus a name and an entry flag.
///
/// Exactly one component in a `compose` call must have `entry = true`; it becomes
/// memory 0 and keeps canonical export names — that is the surface theater loads.
#[derive(Debug, Clone)]
pub struct Component {
    /// A unique name within the composition (used to scope this component's
    /// renamed exports and to reference it from links).
    pub name: String,
    /// The component's wasm bytes.
    pub wasm: Vec<u8>,
    /// Whether this is the entry component (memory 0, canonical exports).
    pub entry: bool,
}

/// A single link in the N-component graph: the `consumer` component's import
/// `(import_module, import_name)` is satisfied by the `provider` component's
/// export `export_name`.
#[derive(Debug, Clone)]
pub struct GraphLink {
    /// The name of the component that declares the import.
    pub consumer: String,
    /// The import module the consumer declares (e.g. `"math"`).
    pub import_module: String,
    /// The import field the consumer declares (e.g. `"double"`).
    pub import_name: String,
    /// The name of the component that provides the export.
    pub provider: String,
    /// The provider's export that satisfies it (e.g. `"double"`).
    pub export_name: String,
}

impl GraphLink {
    /// The module the consumer's own import is moved to before the merge
    /// ([`scope_imports`]), unique to that consumer: after the merge, the link
    /// finds the import of the component it names, never another component's
    /// import of the same function, whatever order the links come in.
    fn linked_module(&self) -> String {
        scoped_module("__l", &self.consumer, &self.import_module)
    }
}

/// A residual host import declared by a NON-ENTRY component that must be
/// bridged through the entry's memory (see [`compose`] and [`emit_host_shim`]).
///
/// The provider calls `(import_module, import_name)` with pointers into its OWN
/// memory; the host reads/writes the composite's canonical (entry) memory. The
/// bridge shim marshals between the two around the real host call.
#[derive(Debug, Clone)]
struct HostBridge {
    /// The non-entry component that declares the residual import.
    component: String,
    /// The residual import's module (e.g. `"host"`).
    import_module: String,
    /// The residual import's field (e.g. `"tick"`).
    import_name: String,
}

impl HostBridge {
    /// The module the component's own import is renamed to before the merge
    /// ([`scope_imports`]), unique to that component: after the merge, only the
    /// component's calls reach it, never the entry's (or another component's)
    /// import of the same host function.
    fn bridged_module(&self) -> String {
        scoped_module("__h", &self.component, &self.import_module)
    }
}

/// A single link between exactly two components (the M1 API).
///
/// Retained for backwards compatibility; `compose_pair` builds a two-component
/// `compose` call from it.
#[derive(Debug, Clone)]
pub struct Link {
    /// The import module the consumer declares (e.g. `"math"`).
    pub import_module: String,
    /// The import field the consumer declares (e.g. `"double"`).
    pub import_name: String,
    /// The provider's export that satisfies it (e.g. `"double"`).
    pub export_name: String,
}

/// Compose a consumer and a provider into one multi-memory composite wasm (M1).
///
/// A thin wrapper over [`compose`] with two components (the consumer as entry,
/// the provider) and one link.
pub fn compose_pair(consumer_wasm: &[u8], provider_wasm: &[u8], link: &Link) -> Result<Vec<u8>> {
    let components = vec![
        Component {
            name: "app".to_string(),
            wasm: consumer_wasm.to_vec(),
            entry: true,
        },
        Component {
            name: "prov".to_string(),
            wasm: provider_wasm.to_vec(),
            entry: false,
        },
    ];
    let links = vec![GraphLink {
        consumer: "app".to_string(),
        import_module: link.import_module.clone(),
        import_name: link.import_name.clone(),
        provider: "prov".to_string(),
        export_name: link.export_name.clone(),
    }];
    compose(components, &links)
}

/// The component-scoped export prefix for a non-entry component's export.
fn scoped_name(component: &str, export: &str) -> String {
    format!("__c_{component}_{export}")
}

/// An import module name unique to `(prefix, component, module)`. The component
/// name's length comes first, so no two (component, module) pairs give the same
/// name (lux: with a plain separator, "a__x"+"y" and "a"+"x__y" would).
fn scoped_module(prefix: &str, component: &str, module: &str) -> String {
    format!("{prefix}_{}_{component}_{module}", component.len())
}

/// Compose N components + a link graph into one multi-memory composite wasm.
///
/// Exactly one component must be the entry; it becomes memory 0 and keeps its
/// canonical exports (`memory`, `__pack_alloc`, `__pack_free`, its pact
/// functions) — the surface theater loads. Every other component is merged with a
/// unique memory (1, 2, …) and its exports pre-renamed `__c_<name>_<export>`.
///
/// For each link, a bridging shim is generated that copies between the consumer
/// component's memory and the provider component's memory (whichever two of the N
/// they are), allocating with the provider's `__pack_alloc`, calling the
/// provider's export, then copying the result back into the consumer's memory.
/// Verify each link connects interfaces whose Merkle hashes agree.
///
/// For a link `consumer.import(module.name) <- provider.export`, both components
/// must declare an interface named `module` in their `__pack_types` metadata, and
/// the consumer's IMPORT hash for it must equal the provider's EXPORT hash. Import
/// and export hashes for the same interface are equal by construction (the guest
/// macro hashes the same structure both ways), so a mismatch means the signatures
/// have genuinely drifted — the shim would then marshal bytes the two sides decode
/// differently. That is a hard error, raised at compose time instead of surfacing
/// as a runtime "failed to convert parameter".
///
/// If either side lacks an embedded hash for the interface — an older/non-packr
/// component with no metadata, or a name-remapped link where the provider exports
/// the interface under a different name than the consumer imports — the link is
/// left name-wired and the check is skipped for it. Hash-checking is an additional
/// safety net, not a prerequisite for the transform.
fn verify_link_hashes(components: &[Component], links: &[GraphLink]) -> Result<()> {
    use crate::metadata::{decode_metadata_with_hashes, find_cgrf_metadata, MetadataWithHashes};
    use std::collections::HashMap;

    // Decode each component's embedded interface metadata once (None if the
    // component carries no CGRF metadata or it fails to decode).
    let mut metas: HashMap<&str, Option<MetadataWithHashes>> = HashMap::new();
    for c in components {
        let meta = find_cgrf_metadata(&c.wasm)
            .ok()
            .flatten()
            .and_then(|bytes| decode_metadata_with_hashes(&bytes).ok());
        metas.insert(c.name.as_str(), meta);
    }

    for link in links {
        // Both components must have decodable metadata to compare.
        let (Some(Some(consumer_meta)), Some(Some(provider_meta))) = (
            metas.get(link.consumer.as_str()),
            metas.get(link.provider.as_str()),
        ) else {
            continue;
        };

        let consumer_hash = consumer_meta
            .import_hashes
            .iter()
            .find(|h| h.name == link.import_module);
        let provider_hash = provider_meta
            .export_hashes
            .iter()
            .find(|h| h.name == link.import_module);

        if let (Some(ci), Some(pi)) = (consumer_hash, provider_hash) {
            if ci.hash != pi.hash {
                // Hashes differ. If one side is a generic interface, the mismatch
                // is expected (a generic `state<s>` never hashes equal to a
                // concrete `state<chat-state>`); try to reconcile by binding the
                // generic parameters from the concrete side before rejecting.
                match reconcile_generic_link(consumer_meta, provider_meta, &link.import_module) {
                    // Reconciled: the generic side, with its parameters bound,
                    // presents exactly the concrete interface. Accept.
                    Some(Ok(())) => {}
                    Some(Err(reason)) => {
                        return Err(anyhow!(
                            "hash-checked link rejected: consumer `{}` imports generic \
                             interface `{}` from provider `{}`, but the parameters could \
                             not be reconciled: {}",
                            link.consumer,
                            link.import_module,
                            link.provider,
                            reason,
                        ));
                    }
                    // Neither side is generic — a genuine signature drift.
                    None => {
                        return Err(anyhow!(
                            "hash-checked link rejected: consumer `{}` imports interface `{}` \
                             (hash {}), but provider `{}` exports it with a different hash ({}). \
                             The interface signatures disagree — rebuild both against the same \
                             pact, or fix the link.",
                            link.consumer,
                            link.import_module,
                            ci.hash,
                            link.provider,
                            pi.hash,
                        ));
                    }
                }
            }
        }
        // Either side missing the interface hash => can't verify; leave the link
        // name-wired (the transform still produces a working composite).
    }

    Ok(())
}

/// Find the arena describing interface `iface` within `section` ("imports" or
/// "exports") of a decoded pack arena.
fn interface_arena<'a>(
    arena: &'a crate::types::Arena,
    section: &str,
    iface: &str,
) -> Option<&'a crate::types::Arena> {
    arena
        .children
        .iter()
        .find(|c| c.name == section)?
        .children
        .iter()
        .find(|c| c.name == iface)
}

/// Attempt to reconcile a link whose interface hashes differ because one side is
/// a GENERIC interface (declares type parameters) and the other pins them to
/// concrete types.
///
/// Returns:
/// - `None` — neither side is generic (the caller reports a plain drift).
/// - `Some(Ok(()))` — the generic side, structurally unified against the
///   concrete side, binds every parameter consistently; substituting those
///   bindings reproduces the concrete signature exactly, so the interfaces
///   agree and the link is sound.
/// - `Some(Err(reason))` — a generic interface that could not be reconciled
///   (unbound/conflicting parameter, arity or function-set mismatch, or a
///   non-parameter structural difference).
///
/// Correctness rests on one-directional unification: if `unify` succeeds on
/// every function's parameters and results, then `substitute(generic) ==
/// concrete`, so the two interfaces hash identically once bound — no host-side
/// re-hash is required, and the structural copy shim marshals correctly.
fn reconcile_generic_link(
    consumer_meta: &crate::metadata::MetadataWithHashes,
    provider_meta: &crate::metadata::MetadataWithHashes,
    iface: &str,
) -> Option<Result<(), String>> {
    use crate::types::Type;
    use std::collections::{HashMap, HashSet};

    let c_generic = !consumer_meta.arena.type_params.is_empty();
    let p_generic = !provider_meta.arena.type_params.is_empty();
    if !c_generic && !p_generic {
        return None;
    }
    if c_generic && p_generic {
        return Some(Err(
            "generic-to-generic interface composition is not supported (v1): \
             one side must pin the type parameters"
                .to_string(),
        ));
    }

    // Orient generic vs concrete. The consumer's copy of the interface lives in
    // its "imports" section, the provider's in its "exports" section.
    let (gen_meta, gen_section, con_meta, con_section) = if p_generic {
        (provider_meta, "exports", consumer_meta, "imports")
    } else {
        (consumer_meta, "imports", provider_meta, "exports")
    };

    let Some(gen_iface) = interface_arena(&gen_meta.arena, gen_section, iface) else {
        return Some(Err(format!(
            "generic side is missing interface `{iface}` structure in metadata"
        )));
    };
    let Some(con_iface) = interface_arena(&con_meta.arena, con_section, iface) else {
        return Some(Err(format!(
            "concrete side is missing interface `{iface}` structure in metadata"
        )));
    };

    let params: HashSet<String> = gen_meta
        .arena
        .type_params
        .iter()
        .map(|tp| tp.name.clone())
        .collect();

    if gen_iface.functions.len() != con_iface.functions.len() {
        return Some(Err(format!(
            "interface `{iface}` has {} function(s) on the generic side but {} on the concrete side",
            gen_iface.functions.len(),
            con_iface.functions.len()
        )));
    }

    let mut bindings: HashMap<String, Type> = HashMap::new();
    for gf in &gen_iface.functions {
        let Some(cf) = con_iface.functions.iter().find(|f| f.name == gf.name) else {
            return Some(Err(format!(
                "interface `{iface}`: generic function `{}` has no concrete counterpart",
                gf.name
            )));
        };
        if gf.params.len() != cf.params.len() || gf.results.len() != cf.results.len() {
            return Some(Err(format!(
                "interface `{iface}`: function `{}` has a different arity on each side",
                gf.name
            )));
        }
        for (gp, cp) in gf.params.iter().zip(&cf.params) {
            if let Err(e) = gp.ty.unify(&cp.ty, &params, &mut bindings) {
                return Some(Err(format!(
                    "interface `{iface}` function `{}` parameter `{}`: {e}",
                    gf.name, gp.name
                )));
            }
        }
        for (gr, cr) in gf.results.iter().zip(&cf.results) {
            if let Err(e) = gr.unify(cr, &params, &mut bindings) {
                return Some(Err(format!(
                    "interface `{iface}` function `{}` result: {e}",
                    gf.name
                )));
            }
        }
    }

    // Every declared parameter must have been inferred from the concrete side.
    for tp in &gen_meta.arena.type_params {
        if !bindings.contains_key(&tp.name) {
            return Some(Err(format!(
                "interface `{iface}`: generic parameter `{}` could not be inferred \
                 from the concrete side (it appears in no function signature)",
                tp.name
            )));
        }
    }

    Some(Ok(()))
}

/// Compose, linking matching imports: [`compose`] with the links [`auto_link`]
/// completes `links` with.
pub fn compose_auto(components: Vec<Component>, links: &[GraphLink]) -> Result<Vec<u8>> {
    let links = auto_link(&components, links)?;
    compose(components, &links)
}

/// What a component imports and exports, as far as linking needs to know.
struct Surface {
    /// Its wasm function imports, `(module, name)`.
    imports: Vec<(String, String)>,
    /// The functions its pact imports, `(interface, name)`: also ones the wasm
    /// doesn't import, because nothing calls them.
    pact_imports: Vec<(String, String)>,
    /// The names of its wasm function exports.
    exports: HashSet<String>,
    /// The functions its pact exports, `(interface, name)`.
    pact_exports: HashSet<(String, String)>,
}

impl Surface {
    fn read(wasm: &[u8]) -> Result<Self> {
        let module = Module::from_buffer(wasm)?;
        let (mut pact_imports, mut pact_exports) = (Vec::new(), Vec::new());
        if let Some(bytes) = crate::metadata::find_cgrf_metadata(wasm)? {
            let arena = crate::metadata::decode_metadata_with_hashes(&bytes)
                .map_err(|e| anyhow!("decoding its metadata: {e}"))?
                .arena;
            pact_imports = arena.imports();
            pact_exports = arena.exports();
        }
        Ok(Surface {
            imports: func_imports(&module),
            pact_imports: pact_imports
                .into_iter()
                .map(|f| (f.interface, f.name))
                .collect(),
            exports: module
                .exports
                .iter()
                .filter(|e| matches!(e.item, ExportItem::Function(_)))
                .map(|e| e.name.clone())
                .collect(),
            pact_exports: pact_exports
                .into_iter()
                .map(|f| (f.interface, f.name))
                .collect(),
        })
    }

    /// The export that is `interface`'s function `name`, if there is one: the one
    /// named `interface.name`, or one named just `name` (a Rust `#[export]`) when
    /// the pact says it belongs to `interface`. A bare name alone says nothing
    /// about the interface, so it never matches.
    fn export_for(&self, interface: &str, name: &str) -> Option<String> {
        let qualified = format!("{interface}.{name}");
        if self.exports.contains(&qualified) {
            return Some(qualified);
        }
        let declared = (interface.to_string(), name.to_string());
        (self.pact_exports.contains(&declared) && self.exports.contains(name))
            .then(|| name.to_string())
    }
}

/// Complete `links`: every import they don't name, and that exactly one other
/// component exports (same interface, same function name), is linked to it.
///
/// `links` come back first, unchanged. An import no other component exports gets no
/// link and stays an import, for the host. One that several export is an error
/// naming them: link it explicitly. A component is never linked to itself, so one
/// that wraps an interface can import what it exports.
///
/// A function only the pact imports (nothing calls it, so the compiler dropped the
/// wasm import) is linked too: there is nothing to wire, but the composite's pact
/// must not ask the host for its interface.
pub fn auto_link(components: &[Component], links: &[GraphLink]) -> Result<Vec<GraphLink>> {
    let surfaces = components
        .iter()
        .map(|c| Surface::read(&c.wasm).with_context(|| format!("reading component `{}`", c.name)))
        .collect::<Result<Vec<_>>>()?;

    let mut all = links.to_vec();
    let mut ambiguous = Vec::new();
    for (i, (consumer, surface)) in components.iter().zip(&surfaces).enumerate() {
        // The imports already looked at, or linked explicitly.
        let mut settled: HashSet<(&str, &str)> = links
            .iter()
            .filter(|l| l.consumer == consumer.name)
            .map(|l| (l.import_module.as_str(), l.import_name.as_str()))
            .collect();
        let in_wasm = surface.imports.iter().map(|import| (import, true));
        let in_pact = surface.pact_imports.iter().map(|import| (import, false));
        for ((module, name), in_wasm) in in_wasm.chain(in_pact) {
            if !settled.insert((module, name)) {
                continue;
            }
            let providers: Vec<(&str, String)> = components
                .iter()
                .zip(&surfaces)
                .enumerate()
                .filter(|(j, _)| *j != i)
                .filter_map(|(_, (c, s))| Some((c.name.as_str(), s.export_for(module, name)?)))
                .collect();
            match &providers[..] {
                [] => {}
                [(provider, export)] => all.push(GraphLink {
                    consumer: consumer.name.clone(),
                    import_module: module.clone(),
                    import_name: name.clone(),
                    provider: provider.to_string(),
                    export_name: export.clone(),
                }),
                several if in_wasm => {
                    let names: Vec<String> =
                        several.iter().map(|(p, _)| format!("`{p}`")).collect();
                    ambiguous.push(format!(
                        "`{}` imports `{module}.{name}`, which {} export",
                        consumer.name,
                        names.join(" and ")
                    ));
                }
                // Nothing would be wired, so there is nothing to choose.
                _ => {}
            }
        }
    }
    if !ambiguous.is_empty() {
        return Err(anyhow!(
            "ambiguous import(s), add an explicit link for each: {}",
            ambiguous.join("; ")
        ));
    }
    Ok(all)
}

/// Check that each link names an import its consumer declares, in its wasm or in
/// its pact, and that no import has two links. After the merge a declared import may
/// be gone, because nothing calls it, so a wrong name has to be caught here.
fn check_linked_imports(components: &[Component], links: &[GraphLink]) -> Result<()> {
    let mut seen = HashSet::new();
    for c in components {
        let linked: Vec<&GraphLink> = links.iter().filter(|l| l.consumer == c.name).collect();
        if linked.is_empty() {
            continue;
        }
        let reading = || format!("reading component `{}`", c.name);
        let imports = component_func_imports(&c.wasm).with_context(reading)?;
        for l in linked {
            let import = (l.import_module.clone(), l.import_name.clone());
            // The pact is read only when the wasm doesn't have it: linking by name
            // works without metadata.
            let declared = imports.contains(&import)
                || Surface::read(&c.wasm)
                    .with_context(reading)?
                    .pact_imports
                    .contains(&import);
            if !declared {
                return Err(anyhow!(
                    "no import `{}.{}` found for consumer `{}`",
                    l.import_module,
                    l.import_name,
                    l.consumer
                ));
            }
            if !seen.insert((&l.consumer, import)) {
                return Err(anyhow!(
                    "two links for the import `{}.{}` of consumer `{}`",
                    l.import_module,
                    l.import_name,
                    l.consumer
                ));
            }
        }
    }
    Ok(())
}

/// Compose N components into one multi-memory composite wasm, wired by exactly the
/// `links` given. [`compose_auto`] also links the imports that match.
///
/// An import no link names stays an import of the composite, for the host. A link
/// for an import nothing calls wires nothing, and is fine.
pub fn compose(components: Vec<Component>, links: &[GraphLink]) -> Result<Vec<u8>> {
    // Exactly one entry.
    let entry_count = components.iter().filter(|c| c.entry).count();
    if entry_count != 1 {
        return Err(anyhow!(
            "exactly one component must have `entry = true`, found {entry_count}"
        ));
    }

    // Names must be unique.
    {
        let mut seen = std::collections::HashSet::new();
        for c in &components {
            if !seen.insert(c.name.as_str()) {
                return Err(anyhow!("duplicate component name `{}`", c.name));
            }
        }
    }

    // Validate links reference known components (consumer + provider).
    let names: std::collections::HashSet<&str> =
        components.iter().map(|c| c.name.as_str()).collect();
    for l in links {
        if !names.contains(l.consumer.as_str()) {
            return Err(anyhow!("link references unknown consumer `{}`", l.consumer));
        }
        if !names.contains(l.provider.as_str()) {
            return Err(anyhow!("link references unknown provider `{}`", l.provider));
        }
    }
    check_linked_imports(&components, links)?;

    // Safety net: reject a link whose two sides disagree on the interface's
    // Merkle hash before we wire it (a mismatch would otherwise silently marshal
    // garbage across the shim at runtime).
    verify_link_hashes(&components, links)?;

    // Step 1: order entry first, pre-rename non-entry exports to `__c_<name>_*`.
    // The entry component keeps canonical export names untouched.
    let mut ordered: Vec<&Component> = Vec::with_capacity(components.len());
    ordered.push(components.iter().find(|c| c.entry).unwrap());
    for c in components.iter().filter(|c| !c.entry) {
        ordered.push(c);
    }

    // Interfaces internalized on the ENTRY component: for each link whose consumer
    // is the entry, that whole import interface (`link.import_module`) is satisfied
    // internally by a bridging shim and its wasm import is deleted. It must NOT
    // remain in the composite's `__pack_types`, or theater (which resolves handlers
    // from that metadata) sees it as an unsatisfied required import and fails actor
    // setup with "No handler provides interface <x> required by actor". We strip it
    // PRE-MERGE from the entry's `__pack_types` metadata (which may live at its own
    // data segment or, under LTO, interior to the merged `.rodata`); the merged
    // composite then inherits the entry's corrected metadata verbatim.
    let entry_name = &ordered[0].name;
    let entry_internalized: Vec<String> = {
        let mut v: Vec<String> = links
            .iter()
            .filter(|l| &l.consumer == entry_name)
            .map(|l| l.import_module.clone())
            .collect();
        v.sort();
        v.dedup();
        v
    };

    // A residual host import declared by a NON-ENTRY component points into that
    // component's own memory (memory 1, 2, …), but the host resolves the guest
    // memory + allocator from the composite's canonical `memory`/`__pack_alloc`
    // exports — i.e. the ENTRY's memory 0. Left alone, the host would read the
    // call's args from the wrong memory ("Invalid magic" on decode). So for each
    // such import we emit a host-bridge shim (memory1↔memory0 marshalling around
    // the real host call) and rewire the component's calls to it — the async M3
    // analogue of the link shim. Collect them here (pre-merge, where each
    // component's imports are unambiguous), skipping any import a link satisfies.
    let mut host_bridges: Vec<HostBridge> = Vec::new();
    for c in ordered.iter().filter(|c| !c.entry) {
        let linked: std::collections::HashSet<(&str, &str)> = links
            .iter()
            .filter(|l| l.consumer == c.name)
            .map(|l| (l.import_module.as_str(), l.import_name.as_str()))
            .collect();
        for (module_name, field) in component_func_imports(&c.wasm)
            .with_context(|| format!("reading imports for component `{}`", c.name))?
        {
            if !linked.contains(&(module_name.as_str(), field.as_str())) {
                host_bridges.push(HostBridge {
                    component: c.name.clone(),
                    import_module: module_name,
                    import_name: field,
                });
            }
        }
    }

    let mut merge_inputs: Vec<(String, Vec<u8>)> = Vec::with_capacity(ordered.len());
    for c in &ordered {
        let bytes = if c.entry {
            strip_internalized_imports_from_metadata(&c.wasm, &entry_internalized).with_context(
                || {
                    format!(
                        "stripping internalized imports from entry component `{}` metadata",
                        c.name
                    )
                },
            )?
        } else {
            rename_component_exports(&c.wasm, &c.name)
                .with_context(|| format!("renaming exports for component `{}`", c.name))?
        };
        let bytes = scope_imports(&bytes, &c.name, links, &host_bridges)
            .with_context(|| format!("scoping imports for component `{}`", c.name))?;
        merge_inputs.push((c.name.clone(), bytes));
    }

    // Step 2: merge with wasm-merge (multi-memory), entry first (→ memory 0).
    let merged = merge_multimemory(&merge_inputs)
        .context("merging components into a multi-memory module")?;

    // Step 3 + 4: locate every component's memory/funcs by name, emit one shim
    // per link, rewire the consumer's import, bridge non-entry residual host
    // imports through memory 0, and strip scaffolding exports.
    let component_names: Vec<String> = ordered.iter().map(|c| c.name.clone()).collect();
    let composite = shim_and_rewire(&merged, entry_name, &component_names, links, &host_bridges)
        .context("emitting shims and rewiring imports")?;

    Ok(composite)
}

/// Strip the given import INTERFACES from the entry component's `__pack_types`
/// CGRF metadata, in place, without shifting any data addresses.
///
/// When a link internalizes one of the consumer's imports, we delete the dead
/// wasm import — but theater resolves actor handlers from the `__pack_types`
/// metadata, not the wasm import section. If the internalized interface stays in
/// the metadata, theater sees it as a still-required import with no host handler
/// and fails actor setup ("No handler provides interface <x> required by actor").
/// So the composite's metadata import surface must equal the RESIDUAL imports —
/// every internalized interface (the whole interface, all its functions — theater
/// resolves by interface, and a consumer may declare more functions than it links)
/// must be removed.
///
/// We do this PRE-MERGE on the entry, before the components share one binary:
///
/// 1. Parse `__pack_types` for its two baked-in `i32.const`s: the FIRST is the
///    metadata data address (DATA_ADDR), the SECOND is the metadata byte length
///    (`old_len`). (`__pack_types` stores DATA_ADDR into `out_ptr_ptr` then
///    `old_len` into `out_len_ptr`.)
/// 2. Find the active data segment whose address range CONTAINS DATA_ADDR, and the
///    offset `rel = DATA_ADDR - base` of the metadata within it. The CGRF may start
///    the segment (`rel == 0`, a dedicated `.rodata`) or sit interior to a merged
///    `.rodata` under LTO (`rel > 0`); `seg.value[rel..rel + old_len]` is the CGRF.
/// 3. Decode those bytes → arena, remove each named interface from the imports,
///    re-encode with hashes (which recomputes the surviving interfaces' hashes and
///    drops the removed one). The re-encode is `new_len <= old_len` bytes.
/// 4. Overwrite `[rel..rel + old_len)` IN PLACE: `[rel..rel + new_len)` = the new
///    CGRF, `[rel + new_len..rel + old_len)` = zero. The segment length/offset and
///    every other byte are untouched, so no address shifts.
/// 5. Patch `__pack_types`'s length constant from `old_len` to `new_len` (the
///    DATA_ADDR constant is left unchanged).
///
/// If `interfaces` is empty, or the component has no CGRF metadata / no
/// `__pack_types`, the wasm is returned re-emitted but semantically unchanged.
fn strip_internalized_imports_from_metadata(
    entry_wasm: &[u8],
    interfaces: &[String],
) -> Result<Vec<u8>> {
    use walrus::ir::Value as IrValue;
    use walrus::ConstExpr;

    if interfaces.is_empty() {
        return Ok(entry_wasm.to_vec());
    }

    let mut module = Module::from_buffer(entry_wasm)?;

    // Locate the exported `__pack_types` function.
    let Some(pack_types_fn) = export_func(&module, "__pack_types") else {
        // No metadata accessor — nothing to strip.
        return Ok(module.emit_wasm());
    };

    // Read its two baked-in i32 constants in body order: [DATA_ADDR, old_len].
    let consts: Vec<i32> = {
        let func = module.funcs.get(pack_types_fn);
        let local = match &func.kind {
            walrus::FunctionKind::Local(l) => l,
            _ => return Ok(module.emit_wasm()),
        };
        let mut collector = ConstCollector { values: Vec::new() };
        let entry = local.entry_block();
        walrus::ir::dfs_in_order(&mut collector, local, entry);
        collector.values
    };
    if consts.len() < 2 {
        return Err(anyhow!(
            "entry `__pack_types` has {} i32.const(s); expected the [DATA_ADDR, len] pair",
            consts.len()
        ));
    }
    let data_addr = consts[0];
    let old_len = consts[1];
    if old_len < 0 {
        return Err(anyhow!("entry `__pack_types` metadata length is negative"));
    }
    let old_len = old_len as usize;

    // Find the active data segment whose address range CONTAINS DATA_ADDR. Under
    // LTO the CGRF metadata is merged into the module's single `.rodata` segment, so
    // DATA_ADDR is an *interior* offset (segment base + `rel`), not the start of a
    // dedicated segment. `rel` is where the metadata begins within `seg.value`; the
    // old exact-offset match was just the `rel == 0` special case.
    let hit = module.data.iter().find_map(|d| match &d.kind {
        walrus::DataKind::Active {
            offset: ConstExpr::Value(IrValue::I32(base)),
            ..
        } => {
            let base = *base;
            let rel = data_addr.checked_sub(base)?;
            (rel >= 0 && (rel as usize) < d.value.len()).then(|| (d.id(), rel as usize))
        }
        _ => None,
    });
    let Some((data_id, rel)) = hit else {
        return Err(anyhow!(
            "no active data segment contains metadata address {data_addr} (for `__pack_types`)"
        ));
    };

    // Decode the current metadata, strip the named interfaces from imports, and
    // re-encode with the surviving interfaces' hashes as decoded: the metadata has no
    // type definitions to recompute them from (encode_metadata_with_given_hashes).
    let new_cgrf = {
        let seg = module.data.get(data_id);
        if seg.value.len() < rel + old_len {
            return Err(anyhow!(
                "entry metadata segment is {} bytes, shorter than the metadata end {} (rel {rel} + len {old_len})",
                seg.value.len(),
                rel + old_len
            ));
        }
        let meta_bytes = &seg.value[rel..rel + old_len];
        let mut meta = crate::metadata::decode_metadata_with_hashes(meta_bytes)
            .map_err(|e| anyhow!("decoding entry `__pack_types` metadata: {e}"))?;
        remove_import_interfaces(&mut meta.arena, interfaces);
        meta.import_hashes.retain(|h| !interfaces.contains(&h.name));
        crate::metadata::encode_metadata_with_given_hashes(
            &meta.arena,
            &meta.import_hashes,
            &meta.export_hashes,
        )
        .map_err(|e| anyhow!("re-encoding stripped entry metadata: {e}"))?
    };

    let new_len = new_cgrf.len();
    if new_len > old_len {
        return Err(anyhow!(
            "stripped metadata grew ({new_len} > {old_len}); refusing to shift data addresses"
        ));
    }

    // Overwrite in place within the segment: [rel..rel+new_len) = new CGRF,
    // [rel+new_len..rel+old_len) = zero.
    {
        let seg = module.data.get_mut(data_id);
        seg.value[rel..rel + new_len].copy_from_slice(&new_cgrf);
        for b in &mut seg.value[rel + new_len..rel + old_len] {
            *b = 0;
        }
    }

    // Patch the `__pack_types` length constant (old_len -> new_len). Leave the
    // DATA_ADDR constant untouched.
    {
        let func = module.funcs.get_mut(pack_types_fn);
        if let walrus::FunctionKind::Local(local) = &mut func.kind {
            let entry = local.entry_block();
            let mut patcher = ConstPatcher {
                from: old_len as i32,
                to: new_len as i32,
                done: false,
            };
            walrus::ir::dfs_pre_order_mut(&mut patcher, local, entry);
            if !patcher.done {
                return Err(anyhow!(
                    "could not find the `__pack_types` length constant {old_len} to patch"
                ));
            }
        }
    }

    Ok(module.emit_wasm())
}

/// Remove each named interface (the whole interface, all functions) from the
/// arena's `imports` child. Interfaces not present are ignored.
fn remove_import_interfaces(arena: &mut crate::types::Arena, interfaces: &[String]) {
    if let Some(imports) = arena.children.iter_mut().find(|c| c.name == "imports") {
        imports
            .children
            .retain(|iface| !interfaces.iter().any(|n| n == &iface.name));
    }
}

/// Collects `i32.const` values from a function body in traversal order.
struct ConstCollector {
    values: Vec<i32>,
}

impl<'instr> walrus::ir::Visitor<'instr> for ConstCollector {
    fn visit_const(&mut self, c: &walrus::ir::Const) {
        if let walrus::ir::Value::I32(v) = c.value {
            self.values.push(v);
        }
    }
}

/// Rewrites the FIRST `i32.const from` to `i32.const to`.
struct ConstPatcher {
    from: i32,
    to: i32,
    done: bool,
}

impl walrus::ir::VisitorMut for ConstPatcher {
    fn visit_instr_mut(&mut self, instr: &mut Instr, _loc: &mut walrus::ir::InstrLocId) {
        if self.done {
            return;
        }
        if let Instr::Const(walrus::ir::Const {
            value: walrus::ir::Value::I32(v),
        }) = instr
        {
            if *v == self.from {
                *v = self.to;
                self.done = true;
            }
        }
    }
}

/// Rename ALL of a non-entry component's exports to `__c_<name>_<orig>` so none
/// collides on merge and each is findable by a unique, component-scoped name.
///
/// The load-bearing three (`__pack_alloc`, `__pack_free`, `memory`) plus every
/// linked export end up as `__c_<name>_<orig>`; the shim looks them up by that
/// name. Every other export (`__pack_types`, `__heap_base`, …) is renamed too so
/// it survives the merge harmlessly and is dropped later.
fn rename_component_exports(component_wasm: &[u8], component: &str) -> Result<Vec<u8>> {
    let mut module = Module::from_buffer(component_wasm)?;

    // Sanity: the three required exports must exist.
    for required in [EXPORT_ALLOC, EXPORT_FREE, EXPORT_MEMORY] {
        if !module.exports.iter().any(|e| e.name == required) {
            return Err(anyhow!(
                "component `{component}` is missing required export `{required}`"
            ));
        }
    }

    let ids: Vec<_> = module.exports.iter().map(|e| e.id()).collect();
    for id in ids {
        let name = module.exports.get(id).name.clone();
        module.exports.get_mut(id).name = scoped_name(component, &name);
    }

    Ok(module.emit_wasm())
}

/// Move each function import of `component` that a link or a host bridge will
/// wire to a module unique to this component, so that after the merge it can't be
/// taken for another component's import of the same function (see
/// [`GraphLink::linked_module`] and [`HostBridge::bridged_module`]). What is left
/// alone is the entry's own host imports.
fn scope_imports(
    component_wasm: &[u8],
    component: &str,
    links: &[GraphLink],
    bridges: &[HostBridge],
) -> Result<Vec<u8>> {
    let mut module = Module::from_buffer(component_wasm)?;
    for imp in module.imports.iter_mut() {
        if !matches!(imp.kind, ImportKind::Function(_)) {
            continue;
        }
        let link = links.iter().find(|l| {
            l.consumer == component && l.import_module == imp.module && l.import_name == imp.name
        });
        let bridge = bridges.iter().find(|b| {
            b.component == component && b.import_module == imp.module && b.import_name == imp.name
        });
        if let Some(own) = link
            .map(GraphLink::linked_module)
            .or_else(|| bridge.map(HostBridge::bridged_module))
        {
            imp.module = own;
        }
    }
    Ok(module.emit_wasm())
}

/// Shell out to `wasm-merge` with [`MERGE_FEATURES`], writing inputs to temp files.
/// `inputs` are `(merge_name, wasm)` in order; the FIRST becomes memory 0.
fn merge_multimemory(inputs: &[(String, Vec<u8>)]) -> Result<Vec<u8>> {
    let dir = std::env::temp_dir();
    let pid = std::process::id();
    // Per-call nonce: two `compose()` calls in the SAME process (e.g. parallel
    // test threads) share the PID, so PID alone is not unique — they would clobber
    // each other's temp inputs/output and wasm-merge would read a half-written
    // file. The monotonic counter makes every call's paths distinct.
    static COMPOSE_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let seq = COMPOSE_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let out_path = dir.join(format!("packr-compose-out-{pid}-{seq}.wasm"));

    // Write each input to a temp file, remembering the paths for cleanup.
    let mut paths: Vec<std::path::PathBuf> = Vec::with_capacity(inputs.len());
    for (i, (_name, wasm)) in inputs.iter().enumerate() {
        let p = dir.join(format!("packr-compose-in-{pid}-{seq}-{i}.wasm"));
        std::fs::write(&p, wasm)?;
        paths.push(p);
    }

    let status = run_wasm_merge(inputs, &paths, &out_path);

    let cleanup = || {
        for p in &paths {
            let _ = std::fs::remove_file(p);
        }
        let _ = std::fs::remove_file(&out_path);
    };

    match status {
        Ok(true) => {}
        Ok(false) => {
            cleanup();
            return Err(anyhow!("wasm-merge failed"));
        }
        Err(e) => {
            cleanup();
            return Err(e);
        }
    }

    let merged = std::fs::read(&out_path)?;
    cleanup();
    Ok(merged)
}

/// The wasm features `wasm-merge` validates and merges with: multi-memory (the composite
/// has one memory per component), and the two that compiled components use: bulk memory
/// (`memory.copy`, Granite and Rust both emit it) and tail calls (Granite's loops are
/// `return_call`). Exactly these, so nothing else is enabled silently; a component
/// that needs another feature fails validation, naming it.
const MERGE_FEATURES: &[&str] = &[
    "--enable-multimemory",
    "--enable-bulk-memory",
    "--enable-tail-call",
];

/// Invoke `wasm-merge <in0> <name0> <in1> <name1> … -o <out>` with [`MERGE_FEATURES`].
///
/// Tries a bare `wasm-merge` first; if that isn't on PATH, retries through
/// `nix shell nixpkgs#binaryen -c wasm-merge ...` so the transform works in the
/// dev environment without a global binaryen install.
fn run_wasm_merge(
    inputs: &[(String, Vec<u8>)],
    paths: &[std::path::PathBuf],
    out: &std::path::Path,
) -> Result<bool> {
    use std::process::Command;

    // Build the positional `<file> <merge-name>` pairs plus the output flags.
    let merge_args: Vec<String> = {
        let mut v = Vec::new();
        for (i, (name, _)) in inputs.iter().enumerate() {
            v.push(paths[i].display().to_string());
            v.push(name.clone());
        }
        v.push("-o".to_string());
        v.push(out.display().to_string());
        v.extend(MERGE_FEATURES.iter().map(|f| f.to_string()));
        v
    };

    // First: bare `wasm-merge`.
    let direct = Command::new("wasm-merge").args(&merge_args).output();
    match direct {
        Ok(o) if o.status.success() => return Ok(true),
        Ok(o) => {
            return Err(anyhow!(
                "wasm-merge failed: {}",
                String::from_utf8_lossy(&o.stderr)
            ));
        }
        Err(_) => { /* not on PATH — fall through to nix */ }
    }

    // Fallback: through nix.
    let nix_args = {
        let mut v = vec![
            "shell".to_string(),
            "nixpkgs#binaryen".to_string(),
            "-c".to_string(),
            "wasm-merge".to_string(),
        ];
        v.extend(merge_args);
        v
    };
    let via_nix = Command::new("nix").args(&nix_args).output().context(
        "could not run wasm-merge directly or via `nix shell nixpkgs#binaryen`; \
         install binaryen or make nix available",
    )?;
    if via_nix.status.success() {
        Ok(true)
    } else {
        Err(anyhow!(
            "wasm-merge (via nix) failed: {}",
            String::from_utf8_lossy(&via_nix.stderr)
        ))
    }
}

/// A component's resolved handles in the merged module.
struct ResolvedComponent {
    memory: MemoryId,
    alloc: FunctionId,
    free: FunctionId,
    /// Exported functions by their ORIGINAL (unscoped) name.
    exports: HashMap<String, FunctionId>,
}

fn shim_and_rewire(
    merged_wasm: &[u8],
    entry_name: &str,
    component_names: &[String],
    links: &[GraphLink],
    host_bridges: &[HostBridge],
) -> Result<Vec<u8>> {
    let mut module = Module::from_buffer(merged_wasm)?;

    // Resolve each component's memory + alloc/free + exported funcs by the unique
    // names we assigned (entry = canonical, others = `__c_<name>_*`).
    let mut resolved: HashMap<String, ResolvedComponent> = HashMap::new();
    for name in component_names {
        let is_entry = name == entry_name;
        let r = resolve_component(&module, name, is_entry)
            .with_context(|| format!("locating component `{name}` in the merged module"))?;
        resolved.insert(name.clone(), r);
    }

    // Bridge each non-entry component's residual host import through memory 0.
    // The host reads/writes the composite's canonical (entry) memory + allocator;
    // the component's call passes pointers into its OWN memory. The bridge copies
    // input component-mem → entry-mem, calls the REAL host import (which the host
    // fills, resolving the entry memory), then copies the result entry-mem →
    // component-mem. The import is KEPT (the host provides it); only the
    // component's own call sites are rewired to the bridge — excluding the
    // bridge itself, so it still calls the real import.
    let entry = resolved
        .get(entry_name)
        .ok_or_else(|| anyhow!("entry component `{entry_name}` not resolved"))?;
    let entry_mem = entry.memory;
    let entry_alloc = entry.alloc;
    let entry_free = entry.free;
    for bridge in host_bridges {
        let component = resolved
            .get(&bridge.component)
            .ok_or_else(|| anyhow!("host-bridge component `{}` not resolved", bridge.component))?;
        let comp_mem = component.memory;
        let comp_alloc = component.alloc;

        // The component's own import (renamed before the merge, so no other
        // component's call reaches it). The merge drops an import nothing calls;
        // then there is nothing to bridge.
        let Some(own_import) =
            find_func_import(&module, &bridge.bridged_module(), &bridge.import_name)
        else {
            continue;
        };
        // The real host import the bridge calls: the entry's own when it declares
        // the same function (its calls keep going straight to the host, in its own
        // memory), otherwise added here, with the component's import's type.
        let host_import =
            match find_func_import(&module, &bridge.import_module, &bridge.import_name) {
                Some(f) => f,
                None => {
                    let ty = module.funcs.get(own_import).ty();
                    module
                        .add_import_func(&bridge.import_module, &bridge.import_name, ty)
                        .0
                }
            };

        let params = HostShimParams {
            comp_mem,
            comp_alloc,
            entry_mem,
            entry_alloc,
            entry_free,
            host_import,
        };
        let shim_id = emit_host_shim(&mut module, &params);

        // Rewire only the component's calls (to its own renamed import) to the
        // bridge, then drop that import: the bridge calls the real one.
        rewire_import_except(&mut module, own_import, shim_id, shim_id);
        let own_import_id = module
            .imports
            .iter()
            .find(|i| matches!(i.kind, ImportKind::Function(f) if f == own_import))
            .map(|i| i.id())
            .expect("the import found above");
        module.imports.delete(own_import_id);
        module.funcs.delete(own_import);
    }

    // For each link, emit a shim bridging the consumer's import to the provider's
    // export, then rewire the consumer's import calls to the shim.
    for link in links {
        let consumer = resolved
            .get(&link.consumer)
            .ok_or_else(|| anyhow!("link consumer `{}` not resolved", link.consumer))?;
        let provider = resolved
            .get(&link.provider)
            .ok_or_else(|| anyhow!("link provider `{}` not resolved", link.provider))?;

        let prov_export = *provider.exports.get(&link.export_name).ok_or_else(|| {
            anyhow!(
                "provider `{}` has no export `{}`",
                link.provider,
                link.export_name
            )
        })?;

        // The consumer's own import (moved before the merge, so no other
        // component's import of the same function is found here). The merge drops an
        // import nothing calls; then there is nothing to wire. (That the consumer
        // declares it was checked before the merge, by check_linked_imports.)
        let Some(import_func) = find_func_import(&module, &link.linked_module(), &link.import_name)
        else {
            continue;
        };

        let params = ShimParams {
            consumer_mem: consumer.memory,
            consumer_alloc: consumer.alloc,
            provider_mem: provider.memory,
            provider_alloc: provider.alloc,
            provider_free: provider.free,
            provider_export: prov_export,
        };
        let shim_id = emit_shim(&mut module, &params);

        rewire_import(&mut module, import_func, shim_id);
    }

    let module = strip_scoped_exports(module, component_names, entry_name);
    let mut module = module;
    Ok(module.emit_wasm())
}

/// Resolve a component's memory, alloc, free and all exported functions by name.
///
/// For the entry component the names are canonical; for others they are
/// `__c_<name>_<orig>`. Exported functions are keyed by their ORIGINAL name so
/// links can reference `export_name` directly.
fn resolve_component(module: &Module, name: &str, is_entry: bool) -> Result<ResolvedComponent> {
    let key = |orig: &str| -> String {
        if is_entry {
            orig.to_string()
        } else {
            scoped_name(name, orig)
        }
    };

    let memory = export_memory(module, &key(EXPORT_MEMORY))
        .ok_or_else(|| anyhow!("component `{name}` memory export not found in merged module"))?;
    let alloc = export_func(module, &key(EXPORT_ALLOC))
        .ok_or_else(|| anyhow!("component `{name}` `__pack_alloc` not found in merged module"))?;
    let free = export_func(module, &key(EXPORT_FREE))
        .ok_or_else(|| anyhow!("component `{name}` `__pack_free` not found in merged module"))?;

    // Every exported function, keyed by ORIGINAL name (strip the scope prefix for
    // non-entry components).
    let mut exports = HashMap::new();
    let prefix = scoped_name(name, "");
    for e in module.exports.iter() {
        if let ExportItem::Function(f) = e.item {
            let orig = if is_entry {
                Some(e.name.clone())
            } else {
                e.name.strip_prefix(&prefix).map(|s| s.to_string())
            };
            if let Some(orig) = orig {
                exports.insert(orig, f);
            }
        }
    }

    Ok(ResolvedComponent {
        memory,
        alloc,
        free,
        exports,
    })
}

/// List a component's function imports as `(module, field)` pairs, in module
/// order. Used pre-merge to identify residual host imports (those a link does
/// not satisfy) that need memory-bridging.
fn component_func_imports(component_wasm: &[u8]) -> Result<Vec<(String, String)>> {
    Ok(func_imports(&Module::from_buffer(component_wasm)?))
}

fn func_imports(module: &Module) -> Vec<(String, String)> {
    module
        .imports
        .iter()
        .filter_map(|imp| match imp.kind {
            ImportKind::Function(_) => Some((imp.module.clone(), imp.name.clone())),
            _ => None,
        })
        .collect()
}

/// Find an imported function by `(module, name)`.
fn find_func_import(module: &Module, imp_module: &str, imp_name: &str) -> Option<FunctionId> {
    module.imports.iter().find_map(|imp| match imp.kind {
        ImportKind::Function(f) if imp.module == imp_module && imp.name == imp_name => Some(f),
        _ => None,
    })
}

fn export_memory(module: &Module, name: &str) -> Option<MemoryId> {
    module.exports.iter().find_map(|e| match e.item {
        ExportItem::Memory(m) if e.name == name => Some(m),
        _ => None,
    })
}

fn export_func(module: &Module, name: &str) -> Option<FunctionId> {
    module.exports.iter().find_map(|e| match e.item {
        ExportItem::Function(f) if e.name == name => Some(f),
        _ => None,
    })
}

/// Rewrite every `Call { func: import_func }` to `Call { func: shim_id }`, then
/// delete the now-dead import (both the import entry and the func stub).
fn rewire_import(module: &mut Module, import_func: FunctionId, shim_id: FunctionId) {
    for (_id, func) in module.funcs.iter_local_mut() {
        let entry = func.entry_block();
        let mut rewriter = CallRewriter {
            from: import_func,
            to: shim_id,
        };
        walrus::ir::dfs_pre_order_mut(&mut rewriter, func, entry);
    }

    let import_id = module
        .imports
        .iter()
        .find(|imp| matches!(imp.kind, ImportKind::Function(f) if f == import_func))
        .map(|imp| imp.id());
    if let Some(id) = import_id {
        module.imports.delete(id);
    }
    module.funcs.delete(import_func);
}

/// Rewrite every `Call { func: import_func }` to `Call { func: shim_id }`,
/// EXCEPT inside `skip` (the bridge itself, which must still call the import),
/// and KEEP the import (the host provides it). Used for host-import bridging,
/// where the residual import survives as the composite's residual surface.
fn rewire_import_except(
    module: &mut Module,
    import_func: FunctionId,
    shim_id: FunctionId,
    skip: FunctionId,
) {
    for (id, func) in module.funcs.iter_local_mut() {
        if id == skip {
            continue;
        }
        let entry = func.entry_block();
        let mut rewriter = CallRewriter {
            from: import_func,
            to: shim_id,
        };
        walrus::ir::dfs_pre_order_mut(&mut rewriter, func, entry);
    }
}

/// A VisitorMut that rewrites `Call{from}` to `Call{to}`.
struct CallRewriter {
    from: FunctionId,
    to: FunctionId,
}

impl walrus::ir::VisitorMut for CallRewriter {
    fn visit_instr_mut(&mut self, instr: &mut Instr, _loc: &mut walrus::ir::InstrLocId) {
        if let Instr::Call(Call { func }) = instr {
            if *func == self.from {
                *func = self.to;
            }
        }
    }
}

/// The handles a shim needs: the consumer's memory + alloc, and the provider's
/// memory + alloc/free + the exported target function.
struct ShimParams {
    consumer_mem: MemoryId,
    consumer_alloc: FunctionId,
    provider_mem: MemoryId,
    provider_alloc: FunctionId,
    provider_free: FunctionId,
    provider_export: FunctionId,
}

/// Emit a bridging shim function and return its id.
///
/// Signature `(in_ptr, in_len, out_ptr_ptr, out_len_ptr) -> status`, all i32,
/// pointers into the CONSUMER's memory. The shim marshals across to the PROVIDER's
/// memory, calls its export, and marshals the result back into the consumer's
/// memory. The two memories may be any two of the composite's N memories.
///
/// The provider's slots are zeroed before the call. A provider that answers < 0
/// and leaves them empty gets nothing copied or freed, and the consumer gets 0/0;
/// one that writes an error message there (a pack-guest export) has it carried
/// across like a result.
fn emit_shim(module: &mut Module, p: &ShimParams) -> FunctionId {
    let i32 = ValType::I32;
    let mut builder = FunctionBuilder::new(&mut module.types, &[i32, i32, i32, i32], &[i32]);
    builder.name("__bridge_shim".to_string());

    // Params (pointers into the consumer's memory).
    let in_ptr = module.locals.add(i32);
    let in_len = module.locals.add(i32);
    let out_ptr_ptr = module.locals.add(i32);
    let out_len_ptr = module.locals.add(i32);

    // Locals.
    let mptr = module.locals.add(i32); // provider input buffer
    let mslots = module.locals.add(i32); // provider out-ptr/out-len slots
    let status = module.locals.add(i32);
    let m_out_ptr = module.locals.add(i32); // provider result ptr
    let m_out_len = module.locals.add(i32); // provider result len
    let aptr = module.locals.add(i32); // consumer result buffer

    let mem_cons = p.consumer_mem;
    let mem_prov = p.provider_mem;
    let prov_alloc = p.provider_alloc;
    let prov_free = p.provider_free;
    let prov_export = p.provider_export;
    let cons_alloc = p.consumer_alloc;

    let mem4 = MemArg {
        align: 2,
        offset: 0,
    };

    // Pre-build the two endings, before the main body takes its mutable borrow
    // of the builder. `returned` copies the provider's result (or the error
    // message a pack-guest export writes on -1) into the consumer and frees it in
    // the provider; `refused` runs when the provider answered < 0 and left the
    // (zeroed) slots empty: there is nothing to copy or free, so the consumer
    // gets empty slots, without an allocation it would never free (0339).
    let returned = {
        let mut seq = builder.dangling_instr_seq(InstrSeqType::Simple(None));
        // aptr = consumer.__pack_alloc(m_out_len)
        seq.instr(LocalGet { local: m_out_len })
            .instr(Call { func: cons_alloc })
            .instr(LocalTee { local: aptr })
            // memory.copy dst=consumer src=provider : dst=aptr, src=m_out_ptr, len
            .instr(LocalGet { local: m_out_ptr })
            .instr(LocalGet { local: m_out_len })
            .instr(MemoryCopy {
                src: mem_prov,
                dst: mem_cons,
            });

        // i32.store consumer [out_ptr_ptr] = aptr
        seq.instr(LocalGet { local: out_ptr_ptr })
            .instr(LocalGet { local: aptr })
            .instr(Store {
                memory: mem_cons,
                kind: StoreKind::I32 { atomic: false },
                arg: mem4,
            });

        // i32.store consumer [out_len_ptr] = m_out_len
        seq.instr(LocalGet { local: out_len_ptr })
            .instr(LocalGet { local: m_out_len })
            .instr(Store {
                memory: mem_cons,
                kind: StoreKind::I32 { atomic: false },
                arg: mem4,
            });

        // provider.__pack_free(m_out_ptr, m_out_len)
        seq.instr(LocalGet { local: m_out_ptr })
            .instr(LocalGet { local: m_out_len })
            .instr(Call { func: prov_free });
        seq.id()
    };
    let refused = {
        let mut seq = builder.dangling_instr_seq(InstrSeqType::Simple(None));
        for slot in [out_ptr_ptr, out_len_ptr] {
            seq.instr(LocalGet { local: slot })
                .instr(Const {
                    value: IrValue::I32(0),
                })
                .instr(Store {
                    memory: mem_cons,
                    kind: StoreKind::I32 { atomic: false },
                    arg: mem4,
                });
        }
        seq.id()
    };

    let mut body = builder.func_body();

    // mptr = provider.__pack_alloc(in_len)
    body.instr(LocalGet { local: in_len })
        .instr(Call { func: prov_alloc })
        .instr(LocalSet { local: mptr });

    // memory.copy dst=provider src=consumer : dst=mptr, src=in_ptr, len=in_len
    body.instr(LocalGet { local: mptr })
        .instr(LocalGet { local: in_ptr })
        .instr(LocalGet { local: in_len })
        .instr(MemoryCopy {
            src: mem_cons,
            dst: mem_prov,
        });

    // mslots = provider.__pack_alloc(8)
    body.instr(Const {
        value: IrValue::I32(8),
    })
    .instr(Call { func: prov_alloc })
    .instr(LocalSet { local: mslots });

    // Zero the slots, so a provider that answers without writing them leaves
    // 0/0 there, never what the provider's allocator left in the block (0339).
    for offset in [0, 4] {
        body.instr(LocalGet { local: mslots })
            .instr(Const {
                value: IrValue::I32(0),
            })
            .instr(Store {
                memory: mem_prov,
                kind: StoreKind::I32 { atomic: false },
                arg: MemArg { align: 2, offset },
            });
    }

    // status = provider.export(mptr, in_len, mslots, mslots+4)
    body.instr(LocalGet { local: mptr })
        .instr(LocalGet { local: in_len })
        .instr(LocalGet { local: mslots })
        .instr(LocalGet { local: mslots })
        .instr(Const {
            value: IrValue::I32(4),
        })
        .instr(Binop {
            op: BinaryOp::I32Add,
        })
        .instr(Call { func: prov_export })
        .instr(LocalSet { local: status });

    // m_out_ptr = i32.load provider [mslots]
    body.instr(LocalGet { local: mslots })
        .instr(walrus::ir::Load {
            memory: mem_prov,
            kind: LoadKind::I32 { atomic: false },
            arg: mem4,
        })
        .instr(LocalSet { local: m_out_ptr });

    // m_out_len = i32.load provider [mslots+4]
    body.instr(LocalGet { local: mslots })
        .instr(walrus::ir::Load {
            memory: mem_prov,
            kind: LoadKind::I32 { atomic: false },
            arg: MemArg {
                align: 2,
                offset: 4,
            },
        })
        .instr(LocalSet { local: m_out_len });

    // status < 0 with empty slots: the provider refused and wrote nothing.
    body.instr(LocalGet { local: status })
        .instr(Const {
            value: IrValue::I32(0),
        })
        .instr(Binop {
            op: BinaryOp::I32LtS,
        })
        .instr(LocalGet { local: m_out_len })
        .instr(Unop {
            op: UnaryOp::I32Eqz,
        })
        .instr(Binop {
            op: BinaryOp::I32And,
        })
        .instr(IfElse {
            consequent: refused,
            alternative: returned,
        });

    // provider.__pack_free(mptr, in_len)
    body.instr(LocalGet { local: mptr })
        .instr(LocalGet { local: in_len })
        .instr(Call { func: prov_free });

    // provider.__pack_free(mslots, 8)
    body.instr(LocalGet { local: mslots })
        .instr(Const {
            value: IrValue::I32(8),
        })
        .instr(Call { func: prov_free });

    // Return the ownership status to the consumer's `__import_impl`. On success
    // return 1 (guest-allocated), NOT the provider export's status: `aptr` lives
    // in the CONSUMER's memory and was allocated by THIS shim via
    // `consumer.__pack_alloc`, so the consumer must free it — and `__import_impl`
    // frees the result buffer only for status == 1. The provider's pact export
    // returns 0 on success; passing that 0 through would leak `aptr` in the
    // consumer's memory on every call. On error (status < 0) propagate unchanged.
    //   result = (status < 0) ? status : 1
    body.instr(LocalGet { local: status }) // select val1 (returned when cond true)
        .instr(Const {
            value: IrValue::I32(1),
        }) // select val2 (returned when cond false)
        .instr(LocalGet { local: status })
        .instr(Const {
            value: IrValue::I32(0),
        })
        .instr(Binop {
            op: BinaryOp::I32LtS,
        }) // cond = status < 0
        .instr(Select { ty: None });

    let args: Vec<LocalId> = vec![in_ptr, in_len, out_ptr_ptr, out_len_ptr];
    builder.finish(args, &mut module.funcs)
}

/// The handles a host-bridge shim needs: the calling COMPONENT's memory + alloc
/// (where the guest's call args live), the ENTRY's memory + alloc/free (which the
/// host reads/writes), and the real host import to invoke.
struct HostShimParams {
    comp_mem: MemoryId,
    comp_alloc: FunctionId,
    entry_mem: MemoryId,
    entry_alloc: FunctionId,
    entry_free: FunctionId,
    host_import: FunctionId,
}

/// Emit a host-bridge shim and return its id.
///
/// Signature `(in_ptr, in_len, out_ptr_ptr, out_len_ptr) -> status`, all i32,
/// pointers into the CALLING COMPONENT's memory (memory 1, 2, …). A residual
/// host import is served by the host against the composite's canonical (entry,
/// memory 0) memory + allocator, so this shim marshals the call across:
///
/// 1. `entry.__pack_alloc(in_len)` → `e_in` (entry memory).
/// 2. copy input: component memory `[in_ptr]` → entry memory `[e_in]`.
/// 3. `entry.__pack_alloc(8)` → `e_slots` for the host's out ptr/len.
/// 4. call the real host import `(e_in, in_len, e_slots, e_slots+4)` — the host
///    reads its args from the entry memory (correct now), writes the result into
///    the entry memory, and stores its ptr/len into the entry slots.
/// 5. read `h_out_ptr`/`h_out_len` from the entry slots.
/// 6. `component.__pack_alloc(h_out_len)` → `c_out` (component memory).
/// 7. copy result: entry memory `[h_out_ptr]` → component memory `[c_out]`.
/// 8. store `c_out`/`h_out_len` into the component's out slots; free the entry
///    scratch; return the host's status.
///
/// Steps 5-7 run only when the host accepted the call: if it refused (status
/// < 0) it wrote nothing to the slots, so the bridge stores 0/0 into the
/// component's out slots instead, frees the entry scratch and returns the status.
///
/// This is exactly [`emit_shim`] with the provider role played by the entry
/// (memory 0) and the "export call" replaced by the residual host import — so a
/// component's residual host call marshals identically to a link call, just in
/// the other direction across the memory gap.
fn emit_host_shim(module: &mut Module, p: &HostShimParams) -> FunctionId {
    let i32 = ValType::I32;
    let mut builder = FunctionBuilder::new(&mut module.types, &[i32, i32, i32, i32], &[i32]);
    builder.name("__host_bridge_shim".to_string());

    // Params (pointers into the calling component's memory).
    let in_ptr = module.locals.add(i32);
    let in_len = module.locals.add(i32);
    let out_ptr_ptr = module.locals.add(i32);
    let out_len_ptr = module.locals.add(i32);

    // Locals.
    let e_in = module.locals.add(i32); // entry input buffer
    let e_slots = module.locals.add(i32); // entry out-ptr/out-len slots
    let status = module.locals.add(i32);
    let h_out_ptr = module.locals.add(i32); // host result ptr (entry mem)
    let h_out_len = module.locals.add(i32); // host result len
    let c_out = module.locals.add(i32); // component result buffer

    let comp_mem = p.comp_mem;
    let comp_alloc = p.comp_alloc;
    let entry_mem = p.entry_mem;
    let entry_alloc = p.entry_alloc;
    let entry_free = p.entry_free;
    let host_import = p.host_import;

    let mem4 = MemArg {
        align: 2,
        offset: 0,
    };

    // Pre-build the dangling sequences, before the main body takes its mutable
    // borrow of the builder. `returned` marshals the host's result back into the
    // component; `refused` runs instead when the host refused the call (status
    // < 0). Inside `returned`, `free_host_buf` frees the host's result buffer and
    // `skip_free` is the empty else-branch, chosen by the host's status.
    let free_host_buf = {
        let mut seq = builder.dangling_instr_seq(InstrSeqType::Simple(None));
        seq.instr(LocalGet { local: h_out_ptr })
            .instr(LocalGet { local: h_out_len })
            .instr(Call { func: entry_free });
        seq.id()
    };
    let skip_free = builder.dangling_instr_seq(InstrSeqType::Simple(None)).id();

    let returned = {
        let mut seq = builder.dangling_instr_seq(InstrSeqType::Simple(None));
        // h_out_ptr = i32.load entry [e_slots]
        seq.instr(LocalGet { local: e_slots })
            .instr(walrus::ir::Load {
                memory: entry_mem,
                kind: LoadKind::I32 { atomic: false },
                arg: mem4,
            })
            .instr(LocalSet { local: h_out_ptr });

        // h_out_len = i32.load entry [e_slots+4]
        seq.instr(LocalGet { local: e_slots })
            .instr(walrus::ir::Load {
                memory: entry_mem,
                kind: LoadKind::I32 { atomic: false },
                arg: MemArg {
                    align: 2,
                    offset: 4,
                },
            })
            .instr(LocalSet { local: h_out_len });

        // c_out = component.__pack_alloc(h_out_len)
        seq.instr(LocalGet { local: h_out_len })
            .instr(Call { func: comp_alloc })
            .instr(LocalTee { local: c_out })
            // memory.copy dst=component src=entry : dst=c_out, src=h_out_ptr, len
            .instr(LocalGet { local: h_out_ptr })
            .instr(LocalGet { local: h_out_len })
            .instr(MemoryCopy {
                src: entry_mem,
                dst: comp_mem,
            });

        // i32.store component [out_ptr_ptr] = c_out
        seq.instr(LocalGet { local: out_ptr_ptr })
            .instr(LocalGet { local: c_out })
            .instr(Store {
                memory: comp_mem,
                kind: StoreKind::I32 { atomic: false },
                arg: mem4,
            });

        // i32.store component [out_len_ptr] = h_out_len
        seq.instr(LocalGet { local: out_len_ptr })
            .instr(LocalGet { local: h_out_len })
            .instr(Store {
                memory: comp_mem,
                kind: StoreKind::I32 { atomic: false },
                arg: mem4,
            });

        // Free the host's result buffer (`h_out_ptr`, entry memory) IFF the host
        // guest-allocated it. The raw host-import ABI signals ownership via the status:
        //   status == 1 => host guest-allocated the return via entry.__pack_alloc, the
        //                  guest (this bridge is that guest-side consumer) owns + frees it;
        //   status == 0 => host wrote its own fixed scratch buffer — must NOT free it
        //                  (that pointer was never handed out by entry.__pack_alloc).
        // See packr-guest `__import_impl`, which frees on exactly the same condition.
        // Without this, `h_out_ptr` leaked on the async / guest-allocated path — a
        // GROWING leak (entry alloc is dlmalloc, not a bump) per residual host call.
        seq.instr(LocalGet { local: status })
            .instr(Const {
                value: IrValue::I32(1),
            })
            .instr(Binop {
                op: BinaryOp::I32Eq,
            })
            .instr(IfElse {
                consequent: free_host_buf,
                alternative: skip_free,
            });
        seq.id()
    };

    // A refused call wrote nothing to the entry's slots: what they hold is
    // whatever the entry's allocator left in that block (for a free-list
    // allocator like dlmalloc, its own pointers). Reading it as the result would allocate
    // and copy a garbage length into the component (trapping, or clobbering its
    // memory so its next call fails too; 0339). Give the component empty slots.
    let refused = {
        let mut seq = builder.dangling_instr_seq(InstrSeqType::Simple(None));
        for slot in [out_ptr_ptr, out_len_ptr] {
            seq.instr(LocalGet { local: slot })
                .instr(Const {
                    value: IrValue::I32(0),
                })
                .instr(Store {
                    memory: comp_mem,
                    kind: StoreKind::I32 { atomic: false },
                    arg: mem4,
                });
        }
        seq.id()
    };

    let mut body = builder.func_body();

    // e_in = entry.__pack_alloc(in_len)
    body.instr(LocalGet { local: in_len })
        .instr(Call { func: entry_alloc })
        .instr(LocalSet { local: e_in });

    // memory.copy dst=entry src=component : dst=e_in, src=in_ptr, len=in_len
    body.instr(LocalGet { local: e_in })
        .instr(LocalGet { local: in_ptr })
        .instr(LocalGet { local: in_len })
        .instr(MemoryCopy {
            src: comp_mem,
            dst: entry_mem,
        });

    // e_slots = entry.__pack_alloc(8)
    body.instr(Const {
        value: IrValue::I32(8),
    })
    .instr(Call { func: entry_alloc })
    .instr(LocalSet { local: e_slots });

    // Zero the slots, so a host that answers without writing them leaves 0/0
    // there, never what the entry's allocator left in the block (0339).
    for offset in [0, 4] {
        body.instr(LocalGet { local: e_slots })
            .instr(Const {
                value: IrValue::I32(0),
            })
            .instr(Store {
                memory: entry_mem,
                kind: StoreKind::I32 { atomic: false },
                arg: MemArg { align: 2, offset },
            });
    }

    // status = host_import(e_in, in_len, e_slots, e_slots+4)
    body.instr(LocalGet { local: e_in })
        .instr(LocalGet { local: in_len })
        .instr(LocalGet { local: e_slots })
        .instr(LocalGet { local: e_slots })
        .instr(Const {
            value: IrValue::I32(4),
        })
        .instr(Binop {
            op: BinaryOp::I32Add,
        })
        .instr(Call { func: host_import })
        .instr(LocalSet { local: status });

    // status < 0: the host refused the call; otherwise marshal its result back.
    body.instr(LocalGet { local: status })
        .instr(Const {
            value: IrValue::I32(0),
        })
        .instr(Binop {
            op: BinaryOp::I32LtS,
        })
        .instr(IfElse {
            consequent: refused,
            alternative: returned,
        });

    // entry.__pack_free(e_in, in_len)
    body.instr(LocalGet { local: e_in })
        .instr(LocalGet { local: in_len })
        .instr(Call { func: entry_free });

    // entry.__pack_free(e_slots, 8)
    body.instr(LocalGet { local: e_slots })
        .instr(Const {
            value: IrValue::I32(8),
        })
        .instr(Call { func: entry_free });

    // Return the ownership status to the calling component's `__import_impl`. On
    // success we return 1 (guest-allocated), NOT the host's raw status: `c_out`
    // lives in the COMPONENT's memory and was allocated by THIS bridge via
    // `comp_alloc`, so the component must free it — and `__import_impl` frees the
    // result buffer only for status == 1. Passing the host's raw 0 through here
    // (host-owned scratch) would leak `c_out` in the component's memory. On error
    // (status < 0) propagate the host's status unchanged.
    //   result = (status < 0) ? status : 1
    body.instr(LocalGet { local: status }) // select val1 (returned when cond true)
        .instr(Const {
            value: IrValue::I32(1),
        }) // select val2 (returned when cond false)
        .instr(LocalGet { local: status })
        .instr(Const {
            value: IrValue::I32(0),
        })
        .instr(Binop {
            op: BinaryOp::I32LtS,
        }) // cond = status < 0
        .instr(Select { ty: None });

    let args: Vec<LocalId> = vec![in_ptr, in_len, out_ptr_ptr, out_len_ptr];
    builder.finish(args, &mut module.funcs)
}

/// Remove the `__c_<name>_*` scaffolding exports so the composite presents only
/// the entry component's surface. Harmless to leave, but cleaner to drop.
fn strip_scoped_exports(
    mut module: Module,
    component_names: &[String],
    entry_name: &str,
) -> Module {
    let prefixes: Vec<String> = component_names
        .iter()
        .filter(|n| *n != entry_name)
        .map(|n| scoped_name(n, ""))
        .collect();

    let to_remove: Vec<_> = module
        .exports
        .iter()
        .filter(|e| prefixes.iter().any(|p| e.name.starts_with(p)))
        .map(|e| e.id())
        .collect();
    for id in to_remove {
        module.exports.delete(id);
    }
    module
}

#[cfg(test)]
mod generic_link_tests {
    /// Stripping an internalized interface keeps every other interface's hash as the
    /// entry carried it. The metadata has no type definitions, so a surviving interface
    /// that uses a named type would hash differently if recomputed, and the host would
    /// refuse the composite (experiment 0305: theater:simple/filesystem and podman in
    /// the Wisp actor, composed with granite-crypto).
    #[test]
    fn stripping_an_import_keeps_the_other_interfaces_hashes() {
        use crate::metadata::{
            decode_metadata_with_hashes, encode_metadata_with_hashes, find_cgrf_metadata,
        };
        use crate::types::{Arena, Field, Function, Param, Type, TypeDef};

        let mut fs = Arena::new("host:fs");
        fs.add_type(TypeDef::record("info", vec![Field::new("size", Type::U64)]));
        fs.add_function(Function::with_signature(
            "stat",
            vec![Param::new("path", Type::String)],
            vec![Type::named("info")],
        ));
        let mut gone = Arena::new("host:gone");
        gone.add_function(Function::with_signature("ping", vec![], vec![]));
        let mut imports = Arena::new("imports");
        imports.add_child(fs);
        imports.add_child(gone);
        let mut pack = Arena::new("package");
        pack.add_child(imports);
        let cgrf = encode_metadata_with_hashes(&pack).unwrap();
        let before = decode_metadata_with_hashes(&cgrf).unwrap();

        // the entry: its metadata at 1024, and __pack_types answering [1024, len]
        let data: String = cgrf.iter().map(|b| format!("\\{b:02x}")).collect();
        let entry = wat::parse_str(format!(
            r#"(module
                 (memory (export "memory") 1)
                 (data (i32.const 1024) "{data}")
                 (func (export "__pack_types") (param i32 i32 i32 i32) (result i32)
                   (i32.store (local.get 2) (i32.const 1024))
                   (i32.store (local.get 3) (i32.const {len}))
                   (i32.const 0)))"#,
            len = cgrf.len()
        ))
        .unwrap();

        let stripped =
            super::strip_internalized_imports_from_metadata(&entry, &["host:gone".to_string()])
                .unwrap();
        let after =
            decode_metadata_with_hashes(&find_cgrf_metadata(&stripped).unwrap().unwrap()).unwrap();
        let fs_hash = |m: &crate::metadata::MetadataWithHashes| {
            m.import_hashes
                .iter()
                .find(|h| h.name == "host:fs")
                .map(|h| h.hash)
        };
        assert_eq!(after.import_hashes.len(), 1, "host:gone is stripped");
        assert_eq!(fs_hash(&after), fs_hash(&before), "host:fs keeps its hash");

        // why: recomputed from the decoded arena (no `info` definition), it differs
        let recomputed =
            decode_metadata_with_hashes(&encode_metadata_with_hashes(&before.arena).unwrap())
                .unwrap();
        assert_ne!(fs_hash(&recomputed), fs_hash(&before));
    }

    /// A component that uses bulk memory and tail calls, as Granite-compiled and Rust
    /// ones do, merges: wasm-merge gets exactly MERGE_FEATURES (experiment 0305).
    /// With only multi-memory enabled, this failed validation on memory.copy.
    #[test]
    fn components_using_bulk_memory_and_tail_calls_merge() {
        let uses_both = wat::parse_str(
            r#"(module
                 (memory (export "memory") 1)
                 (func $copy (param i32 i32 i32) (memory.copy (local.get 0) (local.get 1) (local.get 2)))
                 (func $loop (export "loop") (param i32) (result i32)
                   (if (result i32) (i32.eqz (local.get 0))
                     (then (i32.const 0))
                     (else (return_call $loop (i32.sub (local.get 0) (i32.const 1)))))))"#,
        )
        .unwrap();
        let plain = wat::parse_str(r#"(module (memory (export "lib_memory") 1))"#).unwrap();
        let merged = super::merge_multimemory(&[("app".into(), uses_both), ("lib".into(), plain)])
            .expect("wasm-merge validates bulk memory and tail calls");
        assert!(!merged.is_empty());
        for feature in [
            "--enable-multimemory",
            "--enable-bulk-memory",
            "--enable-tail-call",
        ] {
            assert!(super::MERGE_FEATURES.contains(&feature), "{feature}");
        }
        assert_eq!(
            super::MERGE_FEATURES.len(),
            3,
            "nothing else enabled silently"
        );
    }

    use super::{interface_arena, reconcile_generic_link};
    use crate::metadata::MetadataWithHashes;
    use crate::types::{Arena, Function, Param, Type, TypeParam};

    /// Build a one-interface pack metadata: `section` is "imports"/"exports",
    /// `type_params` are the interface-level generics (empty = concrete).
    fn meta(
        section: &str,
        iface: &str,
        funcs: Vec<Function>,
        type_params: Vec<TypeParam>,
    ) -> MetadataWithHashes {
        let mut iface_arena = Arena::new(iface);
        for f in funcs {
            iface_arena.add_function(f);
        }
        let mut section_arena = Arena::new(section);
        section_arena.add_child(iface_arena);
        let mut arena = Arena::new("package");
        arena.type_params = type_params;
        arena.add_child(section_arena);
        MetadataWithHashes {
            arena,
            import_hashes: Vec::new(),
            export_hashes: Vec::new(),
        }
    }

    // The mesh RSM node<->SM shape, generic over the SM state type `s`.
    fn sm_funcs(state: Type) -> Vec<Function> {
        vec![
            Function::with_signature("initial-state", vec![], vec![state.clone()]),
            Function::with_signature(
                "apply",
                vec![
                    Param::new("event", Type::U64),
                    Param::new("s", state.clone()),
                ],
                vec![state.clone()],
            ),
            Function::with_signature(
                "members",
                vec![Param::new("s", state)],
                vec![Type::list(Type::U32)],
            ),
        ]
    }

    #[test]
    fn reconciles_generic_consumer_with_concrete_provider() {
        // Consumer imports the interface generically (state = s); provider
        // exports it pinned to chat-state.
        let consumer = meta(
            "imports",
            "sm",
            sm_funcs(Type::named("s")),
            vec![TypeParam::new("s")],
        );
        let provider = meta("exports", "sm", sm_funcs(Type::named("chat-state")), vec![]);

        assert_eq!(
            reconcile_generic_link(&consumer, &provider, "sm"),
            Some(Ok(()))
        );
    }

    #[test]
    fn reconciles_generic_provider_with_concrete_consumer() {
        // Symmetric: a generic provider (a reusable node) exporting state<s>,
        // consumed by a concrete side pinning control-state.
        let provider = meta(
            "exports",
            "sm",
            sm_funcs(Type::named("s")),
            vec![TypeParam::new("s")],
        );
        let consumer = meta(
            "imports",
            "sm",
            sm_funcs(Type::named("control-state")),
            vec![],
        );

        assert_eq!(
            reconcile_generic_link(&consumer, &provider, "sm"),
            Some(Ok(()))
        );
    }

    #[test]
    fn non_generic_link_is_not_reconciled_here() {
        // Neither side generic => reconcile declines (None); the caller keeps its
        // plain exact-hash-mismatch error.
        let consumer = meta("imports", "sm", sm_funcs(Type::named("a")), vec![]);
        let provider = meta("exports", "sm", sm_funcs(Type::named("b")), vec![]);
        assert_eq!(reconcile_generic_link(&consumer, &provider, "sm"), None);
    }

    #[test]
    fn inconsistent_binding_is_rejected() {
        // Generic side forces `s` in two positions that the concrete side fills
        // with different types => not reconcilable.
        let g = vec![Function::with_signature(
            "swap",
            vec![
                Param::new("a", Type::named("s")),
                Param::new("b", Type::named("s")),
            ],
            vec![],
        )];
        let c = vec![Function::with_signature(
            "swap",
            vec![Param::new("a", Type::U32), Param::new("b", Type::String)],
            vec![],
        )];
        let consumer = meta("imports", "sm", g, vec![TypeParam::new("s")]);
        let provider = meta("exports", "sm", c, vec![]);
        assert!(matches!(
            reconcile_generic_link(&consumer, &provider, "sm"),
            Some(Err(_))
        ));
    }

    #[test]
    fn unbound_parameter_is_rejected() {
        // `s` is declared but never appears in a signature => cannot be inferred.
        let g = vec![Function::with_signature("ping", vec![], vec![Type::Bool])];
        let c = vec![Function::with_signature("ping", vec![], vec![Type::Bool])];
        let consumer = meta("imports", "sm", g, vec![TypeParam::new("s")]);
        let provider = meta("exports", "sm", c, vec![]);
        assert!(matches!(
            reconcile_generic_link(&consumer, &provider, "sm"),
            Some(Err(_))
        ));
    }

    #[test]
    fn interface_arena_finds_the_interface() {
        let m = meta("exports", "sm", sm_funcs(Type::U32), vec![]);
        assert!(interface_arena(&m.arena, "exports", "sm").is_some());
        assert!(interface_arena(&m.arena, "exports", "nope").is_none());
        assert!(interface_arena(&m.arena, "imports", "sm").is_none());
    }

    /// lux: a component's bridged module is unique to the (component, module) pair,
    /// so two bridges never share one import, whatever the names contain.
    #[test]
    fn bridged_modules_never_collide() {
        use super::HostBridge;
        let bridge = |component: &str, module: &str| HostBridge {
            component: component.into(),
            import_module: module.into(),
            import_name: "f".into(),
        };
        let pairs = [
            ("a__x", "y"),
            ("a", "x__y"),
            ("a_x", "_y"),
            ("a", "x_y"),
            ("ax", "y"),
        ];
        let names: std::collections::BTreeSet<String> = pairs
            .iter()
            .map(|(c, m)| bridge(c, m).bridged_module())
            .collect();
        assert_eq!(names.len(), pairs.len(), "{names:?}");
    }
}
