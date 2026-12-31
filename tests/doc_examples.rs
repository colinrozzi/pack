//! Every Rust example in the docs is compiled. `cargo test` compiles the ones in doc
//! comments, and in the documents below, which `packr` and `packr-guest` include for it,
//! unless they are marked `ignore`. So nothing may be: that is how examples of a
//! removed API stayed. (`packr-guest` has a few that only compile for wasm32, where CI
//! compiles them; it says so with `cfg_attr`.)

use std::path::{Path, PathBuf};

fn rust_files(dir: &Path, found: &mut Vec<PathBuf>) {
    for entry in std::fs::read_dir(dir).expect("read a source directory") {
        let path = entry.expect("read an entry").path();
        if path.is_dir() {
            rust_files(&path, found);
        } else if path.extension().is_some_and(|ext| ext == "rs") {
            found.push(path);
        }
    }
}

/// Whether a line opens a code block that rustdoc won't compile, though it is Rust.
fn is_ignored(line: &str) -> bool {
    let line = line.trim_start();
    let doc = line
        .strip_prefix("///")
        .or_else(|| line.strip_prefix("//!"))
        .unwrap_or(line);
    doc.trim_start()
        .strip_prefix("```")
        .is_some_and(|info| info.contains("ignore"))
}

#[test]
fn no_doc_example_is_ignored() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let mut files = vec![
        root.join("docs/generics.md"),
        root.join("docs/INTERFACE-HASHING.md"),
    ];
    rust_files(&root.join("src"), &mut files);
    for entry in std::fs::read_dir(root.join("crates")).expect("read crates/") {
        let src = entry.expect("read an entry").path().join("src");
        if src.is_dir() {
            rust_files(&src, &mut files);
        }
    }

    let mut ignored = Vec::new();
    for file in files {
        let text = std::fs::read_to_string(&file).expect("read a file");
        for (n, line) in text.lines().enumerate() {
            if is_ignored(line) {
                let file = file.strip_prefix(root).unwrap().display();
                ignored.push(format!("{file}:{}", n + 1));
            }
        }
    }
    assert!(
        ignored.is_empty(),
        "these examples aren't compiled. Use `no_run` for one that can't run here, and \
         `# ` to hide the lines it needs:\n{}",
        ignored.join("\n")
    );
}
