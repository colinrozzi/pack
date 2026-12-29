//! Pack CLI - tools for working with packs
//!
//! Commands:
//!   packr inspect <wasm>       - Display a pack's metadata

use clap::{Parser, Subcommand};
use packr::compose::{auto_link, compose, Component, GraphLink};
use packr::{decode_metadata_with_hashes, Arena, Function, Param, Type};
use serde::Deserialize;
use std::path::{Path, PathBuf};

#[derive(Parser)]
#[command(name = "packr", version)]
#[command(about = "Tools for working with packs", long_about = None)]
struct Cli {
    #[command(subcommand)]
    command: Commands,
}

#[derive(Subcommand)]
enum Commands {
    /// Inspect a WASM pack and display its metadata
    Inspect {
        /// Path to the WASM file
        wasm_file: PathBuf,

        /// Show interface hashes
        #[arg(long, short = 'H')]
        hashes: bool,

        /// Output as JSON
        #[arg(long)]
        json: bool,
    },

    /// Compose packs into one multi-memory composite wasm
    ///
    /// An import that exactly one other component exports is linked to it. One that
    /// several export is an error, until a manifest's [[link]] says which. The rest
    /// stay imports, for the host.
    Compose {
        /// The components' wasm files, the entry first; or one compose manifest
        /// (TOML), to name the components and write links. A manifest's `wasm` paths
        /// are resolved relative to THAT file's directory, not the cwd.
        #[arg(required = true)]
        inputs: Vec<PathBuf>,

        /// Output path for the composite wasm
        #[arg(long, short = 'o')]
        output: PathBuf,
    },

    /// Verify a composite / self-contained actor wasm meets a property
    Verify {
        /// Path to the wasm to verify
        wasm_file: PathBuf,

        /// Assert every import is a host function (module under `theater:simple/`).
        /// Exits non-zero and lists the offenders otherwise — use it in a build
        /// pipeline to gate that a composite is deployable (nothing cross-component
        /// left unsatisfied).
        #[arg(long)]
        host_only: bool,
    },
}

/// The compose manifest: `[[component]]` entries + `[[link]]` entries.
#[derive(Debug, Deserialize)]
struct ComposeManifest {
    /// Link the imports no `[[link]]` names and exactly one other component exports.
    /// `false` wires only the links written down.
    #[serde(default = "yes")]
    auto_link: bool,
    #[serde(default, rename = "component")]
    components: Vec<ManifestComponent>,
    #[serde(default, rename = "link")]
    links: Vec<ManifestLink>,
}

fn yes() -> bool {
    true
}

#[derive(Debug, Deserialize)]
struct ManifestComponent {
    name: String,
    /// Path to a prebuilt `.wasm`, relative to the manifest file.
    wasm: String,
    #[serde(default)]
    entry: bool,
}

#[derive(Debug, Deserialize)]
struct ManifestLink {
    /// Name of the consumer component.
    consumer: String,
    /// The consumer's import, formatted `"module.name"`.
    import: String,
    /// Name of the provider component.
    provider: String,
    /// The provider's export name.
    export: String,
}

fn main() -> anyhow::Result<()> {
    let cli = Cli::parse();

    match cli.command {
        Commands::Inspect {
            wasm_file,
            hashes,
            json,
        } => inspect_command(&wasm_file, hashes, json),
        Commands::Compose { inputs, output } => compose_command(&inputs, &output),
        Commands::Verify {
            wasm_file,
            host_only,
        } => verify_command(&wasm_file, host_only),
    }
}

/// `packr verify <wasm> --host-only`: assert every import is a host function.
fn verify_command(wasm_file: &PathBuf, host_only: bool) -> anyhow::Result<()> {
    let wasm = std::fs::read(wasm_file)
        .map_err(|e| anyhow::anyhow!("Failed to read {}: {}", wasm_file.display(), e))?;

    if host_only {
        let offenders = packr::verify::non_host_imports(&wasm, packr::verify::HOST_MODULE_PREFIX)
            .map_err(|e| anyhow::anyhow!("Failed to parse WASM: {}", e))?;
        if !offenders.is_empty() {
            let list = offenders
                .iter()
                .map(|(m, n)| format!("  {m} {n}"))
                .collect::<Vec<_>>()
                .join("\n");
            anyhow::bail!(
                "{} is NOT host-only — {} non-host import(s) remain (an unsatisfied \
                 link, or an unexpected dependency):\n{}",
                wasm_file.display(),
                offenders.len(),
                list
            );
        }
        println!(
            "OK: {} is host-only (every import is under `{}`).",
            wasm_file.display(),
            packr::verify::HOST_MODULE_PREFIX
        );
    }

    Ok(())
}

/// `packr compose -o <out> <entry.wasm> <wasm>...`, or `packr compose -o <out>
/// <manifest>`: compose, and write the composite. A single input that isn't wasm is a
/// manifest.
fn compose_command(inputs: &[PathBuf], output: &Path) -> anyhow::Result<()> {
    let mut files = Vec::with_capacity(inputs.len());
    for path in inputs {
        let bytes = std::fs::read(path)
            .map_err(|e| anyhow::anyhow!("Failed to read {}: {}", path.display(), e))?;
        files.push((path.as_path(), bytes));
    }
    let is_wasm = |bytes: &[u8]| bytes.starts_with(b"\0asm");
    let (components, mut links, auto) = match &files[..] {
        [(path, bytes)] if !is_wasm(bytes) => read_manifest(path, bytes)?,
        _ => {
            if let Some((path, _)) = files.iter().find(|(_, bytes)| !is_wasm(bytes)) {
                anyhow::bail!(
                    "{} is not a wasm file (a manifest has to be the only input)",
                    path.display()
                );
            }
            (components_of_files(files), Vec::new(), true)
        }
    };

    let failed = |e| anyhow::anyhow!("Composition failed: {:#}", e);
    if auto {
        links = auto_link(&components, &links).map_err(failed)?;
    }
    let count = components.len();
    let composite = compose(components, &links).map_err(failed)?;

    std::fs::write(output, &composite)
        .map_err(|e| anyhow::anyhow!("Failed to write {}: {}", output.display(), e))?;

    println!(
        "Composed {} component(s), {} link(s) -> {}",
        count,
        links.len(),
        output.display()
    );
    for l in &links {
        println!(
            "  {}: {}.{} <- {}",
            l.consumer, l.import_module, l.import_name, l.provider
        );
    }
    Ok(())
}

/// A component for each wasm file, the first the entry, named by its file name. A
/// name already taken gets a number.
fn components_of_files(files: Vec<(&Path, Vec<u8>)>) -> Vec<Component> {
    let mut components: Vec<Component> = Vec::with_capacity(files.len());
    for (path, wasm) in files {
        let stem = path.file_stem().unwrap_or_default().to_string_lossy();
        let name = std::iter::once(stem.to_string())
            .chain((2..).map(|n| format!("{stem}-{n}")))
            .find(|name| components.iter().all(|c| c.name != *name))
            .expect("a free name");
        components.push(Component {
            name,
            wasm,
            entry: components.is_empty(),
        });
    }
    components
}

/// A manifest's components (their wasm read, relative to the manifest), its links,
/// and whether to link the matching imports it doesn't name.
fn read_manifest(
    manifest_path: &Path,
    bytes: &[u8],
) -> anyhow::Result<(Vec<Component>, Vec<GraphLink>, bool)> {
    let text = std::str::from_utf8(bytes).map_err(|_| {
        anyhow::anyhow!(
            "{} is neither a wasm file nor a manifest",
            manifest_path.display()
        )
    })?;
    let manifest: ComposeManifest =
        toml::from_str(text).map_err(|e| anyhow::anyhow!("Failed to parse manifest: {}", e))?;

    // Component wasm paths are relative to the manifest's directory.
    let base = manifest_path
        .parent()
        .unwrap_or_else(|| std::path::Path::new("."));

    let mut components = Vec::with_capacity(manifest.components.len());
    for c in &manifest.components {
        let wasm_path = base.join(&c.wasm);
        let wasm = std::fs::read(&wasm_path).map_err(|e| {
            anyhow::anyhow!(
                "Failed to read component `{}` wasm {}: {} \
                 (component `wasm` paths are resolved relative to the manifest \
                 directory `{}`, not the cwd)",
                c.name,
                wasm_path.display(),
                e,
                base.display(),
            )
        })?;
        components.push(Component {
            name: c.name.clone(),
            wasm,
            entry: c.entry,
        });
    }

    let mut links = Vec::with_capacity(manifest.links.len());
    for l in &manifest.links {
        let (import_module, import_name) = l.import.split_once('.').ok_or_else(|| {
            anyhow::anyhow!("link import `{}` must be formatted `module.name`", l.import)
        })?;
        links.push(GraphLink {
            consumer: l.consumer.clone(),
            import_module: import_module.to_string(),
            import_name: import_name.to_string(),
            provider: l.provider.clone(),
            export_name: l.export.clone(),
        });
    }

    Ok((components, links, manifest.auto_link))
}

fn inspect_command(wasm_file: &PathBuf, show_hashes: bool, json: bool) -> anyhow::Result<()> {
    // Read the WASM file
    let wasm_bytes = std::fs::read(wasm_file)
        .map_err(|e| anyhow::anyhow!("Failed to read {}: {}", wasm_file.display(), e))?;

    // Find the CGRF metadata in the WASM binary (no instantiation needed).
    let metadata_bytes = packr::metadata::find_cgrf_metadata(&wasm_bytes)
        .map_err(|e| anyhow::anyhow!("Failed to parse WASM: {}", e))?
        .ok_or_else(|| anyhow::anyhow!("No Pack metadata found in WASM file"))?;

    // Decode the metadata
    let metadata = decode_metadata_with_hashes(&metadata_bytes)
        .map_err(|e| anyhow::anyhow!("Failed to decode metadata: {}", e))?;

    if json {
        if show_hashes {
            print_json_with_hashes(
                &metadata.arena,
                &metadata.import_hashes,
                &metadata.export_hashes,
            )?;
        } else {
            print_json(&metadata.arena)?;
        }
    } else if show_hashes {
        print_metadata_with_hashes(
            &metadata.arena,
            &metadata.import_hashes,
            &metadata.export_hashes,
        );
    } else {
        print_metadata(&metadata.arena);
    }

    Ok(())
}

fn print_metadata(arena: &Arena) {
    // Print imports
    let imports = arena.imports();
    if !imports.is_empty() {
        println!("imports:");
        print_functions(&imports, "  ");
    }

    // Print exports
    let exports = arena.exports();
    if !exports.is_empty() {
        println!("exports:");
        print_functions(&exports, "  ");
    }
}

fn print_metadata_with_hashes(
    arena: &Arena,
    import_hashes: &[packr::InterfaceHash],
    export_hashes: &[packr::InterfaceHash],
) {
    // Print imports with hashes
    let imports = arena.imports();
    if !imports.is_empty() {
        println!("imports:");
        print_functions(&imports, "  ");

        if !import_hashes.is_empty() {
            println!("  interface-hashes:");
            for hash in import_hashes {
                println!("    {}: {}", hash.name, hash.hash);
            }
        }
    }

    // Print exports with hashes
    let exports = arena.exports();
    if !exports.is_empty() {
        println!("exports:");
        print_functions(&exports, "  ");

        if !export_hashes.is_empty() {
            println!("  interface-hashes:");
            for hash in export_hashes {
                println!("    {}: {}", hash.name, hash.hash);
            }
        }
    }
}

fn print_functions(functions: &[Function], indent: &str) {
    // Group functions by interface
    let mut by_interface: std::collections::BTreeMap<&str, Vec<&Function>> =
        std::collections::BTreeMap::new();

    for func in functions {
        by_interface.entry(&func.interface).or_default().push(func);
    }

    for (interface, funcs) in by_interface {
        for func in funcs {
            let params = format_params(&func.params);
            let results = format_results(&func.results);
            println!(
                "{}{}.{}: ({}) -> {}",
                indent, interface, func.name, params, results
            );
        }
    }
}

fn format_params(params: &[Param]) -> String {
    params
        .iter()
        .map(|p| format!("{}: {}", p.name, format_type(&p.ty)))
        .collect::<Vec<_>>()
        .join(", ")
}

fn format_results(results: &[Type]) -> String {
    if results.is_empty() {
        "unit".to_string()
    } else if results.len() == 1 {
        format_type(&results[0])
    } else {
        format!(
            "({})",
            results
                .iter()
                .map(format_type)
                .collect::<Vec<_>>()
                .join(", ")
        )
    }
}

fn format_type(ty: &Type) -> String {
    match ty {
        Type::Unit => "unit".to_string(),
        Type::Bool => "bool".to_string(),
        Type::U8 => "u8".to_string(),
        Type::U16 => "u16".to_string(),
        Type::U32 => "u32".to_string(),
        Type::U64 => "u64".to_string(),
        Type::S8 => "s8".to_string(),
        Type::S16 => "s16".to_string(),
        Type::S32 => "s32".to_string(),
        Type::S64 => "s64".to_string(),
        Type::F32 => "f32".to_string(),
        Type::F64 => "f64".to_string(),
        Type::Char => "char".to_string(),
        Type::String => "string".to_string(),
        Type::List(inner) => format!("list<{}>", format_type(inner)),
        Type::Option(inner) => format!("option<{}>", format_type(inner)),
        Type::Result { ok, err } => {
            format!("result<{}, {}>", format_type(ok), format_type(err))
        }
        Type::Tuple(types) => {
            if types.is_empty() {
                "unit".to_string()
            } else {
                format!(
                    "tuple<{}>",
                    types.iter().map(format_type).collect::<Vec<_>>().join(", ")
                )
            }
        }
        Type::Map { key, value } => {
            format!("map<{}, {}>", format_type(key), format_type(value))
        }
        Type::Set(elem) => format!("set<{}>", format_type(elem)),
        Type::Ref(path) => path.to_string(),
        Type::App { path, args } => format!(
            "{}<{}>",
            path,
            args.iter().map(format_type).collect::<Vec<_>>().join(", ")
        ),
        Type::Value => "value".to_string(),
    }
}

fn print_json(arena: &Arena) -> anyhow::Result<()> {
    let output = serde_json::json!({
        "imports": arena.imports().iter().map(func_to_json).collect::<Vec<_>>(),
        "exports": arena.exports().iter().map(func_to_json).collect::<Vec<_>>(),
    });
    println!("{}", serde_json::to_string_pretty(&output)?);
    Ok(())
}

fn print_json_with_hashes(
    arena: &Arena,
    import_hashes: &[packr::InterfaceHash],
    export_hashes: &[packr::InterfaceHash],
) -> anyhow::Result<()> {
    let output = serde_json::json!({
        "imports": arena.imports().iter().map(func_to_json).collect::<Vec<_>>(),
        "exports": arena.exports().iter().map(func_to_json).collect::<Vec<_>>(),
        "import_hashes": import_hashes.iter().map(|h| serde_json::json!({
            "interface": h.name,
            "hash": h.hash.to_string(),
        })).collect::<Vec<_>>(),
        "export_hashes": export_hashes.iter().map(|h| serde_json::json!({
            "interface": h.name,
            "hash": h.hash.to_string(),
        })).collect::<Vec<_>>(),
    });
    println!("{}", serde_json::to_string_pretty(&output)?);
    Ok(())
}

fn func_to_json(func: &Function) -> serde_json::Value {
    serde_json::json!({
        "interface": func.interface,
        "name": func.name,
        "params": func.params.iter().map(|p| serde_json::json!({
            "name": p.name,
            "type": format_type(&p.ty),
        })).collect::<Vec<_>>(),
        "results": func.results.iter().map(format_type).collect::<Vec<_>>(),
    })
}
