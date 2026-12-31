//! compose links matching imports by itself (ticket t-760c940827fd): an import
//! that exactly one other component exports is linked to it, more than one is an
//! error, none is left to the host, and an explicit link always wins.

use packr::abi::Value;
use packr::compose::{auto_link, compose, compose_auto, Component, GraphLink};
use packr::metadata::{
    decode_metadata_with_hashes, encode_metadata_with_hashes, find_cgrf_metadata,
};
use packr::runtime::AsyncRuntime;
use packr::types::{Arena, Function};
use std::path::PathBuf;
use std::process::{Command, Output};

mod common;
use common::build_pack;

/// A component in wat. `imports` are declared as `$<name>`; each `exports` entry
/// is (export name, what its function calls); `pact` adds metadata declaring
/// (section, interface, function).
fn component(
    name: &str,
    entry: bool,
    imports: &[(&str, &str)],
    exports: &[(&str, &[&str])],
    pact: &[(&str, &str, &str)],
) -> Component {
    let sig = "(param i32 i32 i32 i32) (result i32)";
    let args = "(local.get 0) (local.get 1) (local.get 2) (local.get 3)";
    let imports: String = imports
        .iter()
        .map(|(module, f)| format!(r#"(import "{module}" "{f}" (func ${f} {sig}))"#))
        .collect();
    let exports: String = exports
        .iter()
        .map(|(export, calls)| {
            let calls: String = calls
                .iter()
                .map(|f| format!("(drop (call ${f} {args}))"))
                .collect();
            format!(r#"(func (export "{export}") {sig} {calls} (i32.const 0))"#)
        })
        .collect();
    let metadata = if pact.is_empty() {
        String::new()
    } else {
        let mut root = Arena::new("package");
        for section in ["imports", "exports"] {
            let mut arena = Arena::new(section);
            for (_, interface, f) in pact.iter().filter(|(s, _, _)| *s == section) {
                let function = Function::with_signature(*f, vec![], vec![]);
                match arena.children.iter_mut().find(|c| c.name == *interface) {
                    Some(child) => child.add_function(function),
                    None => {
                        let mut child = Arena::new(*interface);
                        child.add_function(function);
                        arena.add_child(child);
                    }
                }
            }
            root.add_child(arena);
        }
        let cgrf = encode_metadata_with_hashes(&root).unwrap();
        let data: String = cgrf.iter().map(|b| format!("\\{b:02x}")).collect();
        format!(
            r#"(data (i32.const 1024) "{data}")
  (func (export "__pack_types") {sig}
    (i32.store (local.get 2) (i32.const 1024))
    (i32.store (local.get 3) (i32.const {}))
    (i32.const 0))"#,
            cgrf.len()
        )
    };
    let wat = format!(
        r#"(module {imports}
  (memory (export "memory") 1)
  (func (export "__pack_alloc") (param i32) (result i32) (i32.const 8192))
  (func (export "__pack_free") (param i32 i32))
  {exports}
  {metadata})"#
    );
    Component {
        name: name.into(),
        wasm: wat::parse_str(&wat).unwrap(),
        entry,
    }
}

fn link(consumer: &str, import: (&str, &str), provider: &str, export: &str) -> GraphLink {
    GraphLink {
        consumer: consumer.into(),
        import_module: import.0.into(),
        import_name: import.1.into(),
        provider: provider.into(),
        export_name: export.into(),
    }
}

/// Each link as "consumer: module.name <- provider export", sorted.
fn shown(links: &[GraphLink]) -> Vec<String> {
    let mut out: Vec<String> = links
        .iter()
        .map(|l| {
            format!(
                "{}: {}.{} <- {} {}",
                l.consumer, l.import_module, l.import_name, l.provider, l.export_name
            )
        })
        .collect();
    out.sort();
    out
}

/// The function imports of a wasm, as "module.name".
fn imports(wasm: &[u8]) -> Vec<String> {
    walrus::Module::from_buffer(wasm)
        .unwrap()
        .imports
        .iter()
        .map(|i| format!("{}.{}", i.module, i.name))
        .collect()
}

/// The interfaces the pact of a wasm imports.
fn pact_imports(wasm: &[u8]) -> Vec<String> {
    let cgrf = find_cgrf_metadata(wasm).unwrap().expect("metadata");
    let meta = decode_metadata_with_hashes(&cgrf).unwrap();
    meta.import_hashes.into_iter().map(|h| h.name).collect()
}

#[test]
fn imports_link_to_the_one_component_that_exports_them_and_the_rest_stay() {
    let components = vec![
        component(
            "app",
            true,
            &[("x:a/one", "f"), ("host", "log")],
            &[("run", &["f", "log"]), ("x:app/back.g", &[])],
            &[],
        ),
        // calls back into the entry
        component(
            "a",
            false,
            &[("x:app/back", "g")],
            &[("x:a/one.f", &["g"])],
            &[],
        ),
    ];
    assert_eq!(
        shown(&auto_link(&components, &[]).unwrap()),
        [
            "a: x:app/back.g <- app x:app/back.g",
            "app: x:a/one.f <- a x:a/one.f"
        ]
    );
    let composite = compose_auto(components, &[]).unwrap();
    assert_eq!(imports(&composite), ["host.log"]);
}

/// A Rust `#[export] fn double` of interface `math` is the wasm export `double`:
/// it matches by what the pact says, never by its bare name.
#[test]
fn a_bare_export_matches_only_as_the_interface_its_pact_names() {
    let app = component("app", true, &[("math", "f")], &[("run", &["f"])], &[]);
    let math = component(
        "math",
        false,
        &[],
        &[("f", &[])],
        &[("exports", "math", "f")],
    );
    let other = component(
        "other",
        false,
        &[],
        &[("f", &[])],
        &[("exports", "other", "f")],
    );
    let untyped = component("untyped", false, &[], &[("f", &[])], &[]);
    let links = auto_link(&[app, math, other, untyped], &[]).unwrap();
    assert_eq!(shown(&links), ["app: math.f <- math f"]);
}

#[test]
fn an_import_two_components_export_is_refused_until_a_link_says_which() {
    let components = vec![
        component(
            "app",
            true,
            &[("math", "f"), ("math", "g")],
            &[("run", &["f", "g"])],
            &[],
        ),
        component(
            "x2",
            false,
            &[],
            &[("math.f", &[]), ("math.g", &[]), ("other", &[])],
            &[],
        ),
        component("x3", false, &[], &[("math.f", &[]), ("math.g", &[])], &[]),
    ];
    let err = format!("{:#}", compose_auto(components.clone(), &[]).unwrap_err());
    // every ambiguity at once, each with its candidates
    for part in ["`app`", "math.f", "math.g", "`x2`", "`x3`"] {
        assert!(err.contains(part), "no {part} in: {err}");
    }

    let explicit = [
        link("app", ("math", "f"), "x3", "math.f"),
        link("app", ("math", "g"), "x2", "other"),
    ];
    let links = auto_link(&components, &explicit).unwrap();
    assert_eq!(
        shown(&links),
        ["app: math.f <- x3 math.f", "app: math.g <- x2 other"],
        "explicit links win, and nothing is added for the imports they name"
    );
    assert!(imports(&compose_auto(components, &explicit).unwrap()).is_empty());
}

/// A component that wraps an interface imports what it exports: the entry's calls
/// reach it, and its own go on to the host.
#[test]
fn a_component_is_never_linked_to_itself() {
    let components = vec![
        component("app", true, &[("fs", "read")], &[("run", &["read"])], &[]),
        component(
            "wrap",
            false,
            &[("fs", "read")],
            &[("fs.read", &["read"])],
            &[],
        ),
    ];
    assert_eq!(
        shown(&auto_link(&components, &[]).unwrap()),
        ["app: fs.read <- wrap fs.read"]
    );
    let composite = compose_auto(components, &[]).unwrap();
    assert_eq!(imports(&composite), ["fs.read"]);
}

/// The merge drops an import no code reaches. There is nothing to wire then, for a
/// link compose found or one it was given; it used to be an error.
#[test]
fn a_link_for_an_import_nothing_calls_is_no_error() {
    for consumer_is_entry in [true, false] {
        let components = vec![
            component(
                "app",
                consumer_is_entry,
                &[("math", "f"), ("math", "unused")],
                &[("run", &["f"])],
                &[],
            ),
            component(
                "math",
                !consumer_is_entry,
                &[],
                &[("math.f", &[]), ("math.unused", &[])],
                &[],
            ),
        ];
        let explicit = [
            link("app", ("math", "f"), "math", "math.f"),
            link("app", ("math", "unused"), "math", "math.unused"),
        ];
        let given = compose(components.clone(), &explicit).expect("explicit links");
        let found = compose_auto(components, &[]).expect("found links");
        assert!(imports(&given).is_empty());
        assert!(imports(&found).is_empty());
    }
}

/// Still errors: a link for an import the consumer doesn't have, or an export the
/// provider doesn't.
#[test]
fn a_link_that_names_nothing_is_refused() {
    let components = vec![
        component("app", true, &[("math", "f")], &[("run", &["f"])], &[]),
        component("math", false, &[], &[("math.f", &[])], &[]),
    ];
    for (bad, says) in [
        (
            link("app", ("math", "typo"), "math", "math.f"),
            "no import `math.typo`",
        ),
        (
            link("app", ("math", "f"), "math", "math.typo"),
            "no export `math.typo`",
        ),
    ] {
        for compose in [compose, compose_auto] {
            let err = compose(components.clone(), std::slice::from_ref(&bad)).unwrap_err();
            let err = format!("{err:#}");
            assert!(err.contains(says), "{err}");
        }
    }
}

/// A pact can declare an import the wasm no longer has (the compiler drops one
/// nothing calls). The entry's pact must still lose the interface: a host reads it
/// there, and would refuse the composite for want of a handler.
#[test]
fn an_interface_only_the_pact_imports_is_linked_too() {
    let components = vec![
        component(
            "app",
            true,
            &[],
            &[("run", &[])],
            &[("imports", "math", "f"), ("imports", "host", "log")],
        ),
        component(
            "math",
            false,
            &[],
            &[("math.f", &[])],
            &[("exports", "math", "f")],
        ),
    ];
    let composite = compose_auto(components, &[]).unwrap();
    assert_eq!(pact_imports(&composite), ["host"]);
}

/// Two providers of a function only the pact imports: nothing would be wired, so
/// there is nothing to ask about.
#[test]
fn an_ambiguity_nothing_imports_is_no_error() {
    let provider = |name| component(name, false, &[], &[("math.f", &[])], &[]);
    let components = [
        component(
            "app",
            true,
            &[],
            &[("run", &[])],
            &[("imports", "math", "f")],
        ),
        provider("x2"),
        provider("x3"),
    ];
    assert!(auto_link(&components, &[]).unwrap().is_empty());
}

// ---- the command line ----

struct Dir(PathBuf);

impl Dir {
    fn new(name: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("packr-auto-{name}-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        Dir(dir)
    }

    fn write(&self, file: &str, bytes: impl AsRef<[u8]>) {
        let path = self.0.join(file);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, bytes).unwrap();
    }

    fn compose(&self, args: &str) -> Output {
        Command::new(env!("CARGO_BIN_EXE_packr"))
            .arg("compose")
            .args(args.split_whitespace())
            .current_dir(&self.0)
            .output()
            .unwrap()
    }

    fn composite(&self, args: &str) -> Vec<u8> {
        let output = self.compose(args);
        let err = String::from_utf8_lossy(&output.stderr);
        assert!(output.status.success(), "compose {args}: {err}");
        std::fs::read(self.0.join("out.wasm")).unwrap()
    }
}

impl Drop for Dir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// `run(21)` is inc(double(21)).
async fn assert_runs(composite: &[u8]) {
    let runtime = AsyncRuntime::new();
    let module = runtime.load_module(composite).unwrap();
    let mut instance = module.instantiate_async().await.unwrap();
    let answer = instance
        .call_with_value_async("run", &Value::S64(21))
        .await
        .unwrap();
    assert_eq!(answer, Value::S64(43));
}

#[tokio::test]
async fn the_cli_composes_wasm_files_without_a_manifest() {
    let dir = Dir::new("files");
    dir.write("entry.wasm", build_pack("comp-app2"));
    dir.write("a.wasm", build_pack("math-real"));
    // another file of the same name is another component
    dir.write("other/a.wasm", build_pack("comp-util"));
    assert_runs(&dir.composite("-o out.wasm entry.wasm a.wasm other/a.wasm")).await;
}

#[tokio::test]
async fn a_manifest_needs_links_only_to_override() {
    let dir = Dir::new("manifest");
    dir.write("app.wasm", build_pack("comp-app2"));
    dir.write("math.wasm", build_pack("math-real"));
    dir.write("util.wasm", build_pack("comp-util"));
    let components = r#"
[[component]]
name = "app"
wasm = "app.wasm"
entry = true
[[component]]
name = "math"
wasm = "math.wasm"
[[component]]
name = "util"
wasm = "util.wasm"
"#;
    let math_link = r#"
[[link]]
consumer = "app"
import = "math.double"
provider = "math"
export = "double"
"#;
    dir.write("compose.toml", components);
    assert_runs(&dir.composite("compose.toml -o out.wasm")).await;

    dir.write("compose.toml", format!("{components}{math_link}"));
    assert_runs(&dir.composite("compose.toml -o out.wasm")).await;

    // only the links written down
    dir.write(
        "compose.toml",
        format!("auto_link = false\n{components}{math_link}"),
    );
    let composite = dir.composite("compose.toml -o out.wasm");
    assert_eq!(imports(&composite), ["util.inc"]);
}

#[test]
fn the_cli_reports_an_ambiguous_import() {
    let dir = Dir::new("ambiguous");
    dir.write("app.wasm", build_pack("comp-app"));
    let math = build_pack("math-real");
    dir.write("one.wasm", &math);
    dir.write("two.wasm", &math);
    let output = dir.compose("-o out.wasm app.wasm one.wasm two.wasm");
    assert!(!output.status.success());
    let err = String::from_utf8_lossy(&output.stderr);
    for part in ["math.double", "`one`", "`two`"] {
        assert!(err.contains(part), "no {part} in: {err}");
    }
}
