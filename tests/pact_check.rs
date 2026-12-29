//! `pact check` and `pact check-dir` report names that aren't defined, with where
//! they are, and fail.

use std::path::{Path, PathBuf};
use std::process::Command;

/// A directory with `files` in it, run through `pact`.
fn dir(name: &str, files: &[(&str, &str)]) -> PathBuf {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR"))
        .join("pact-check")
        .join(name);
    let _ = std::fs::remove_dir_all(&dir);
    for (file, text) in files {
        let path = dir.join(file);
        std::fs::create_dir_all(path.parent().unwrap()).expect("create the directory");
        std::fs::write(path, text).expect("write the file");
    }
    dir
}

/// Whether the command succeeded, its stdout, and its stderr.
fn pact(command: &str, path: &Path) -> (bool, String, String) {
    let output = Command::new(env!("CARGO_BIN_EXE_pact"))
        .arg(command)
        .arg(path)
        .output()
        .expect("run pact");
    let text = |bytes| String::from_utf8(bytes).expect("utf-8 output");
    (
        output.status.success(),
        text(output.stdout),
        text(output.stderr),
    )
}

/// `pact check` on `text` fails with exactly these errors, each `LINE:COL: message`.
#[track_caller]
fn assert_errors(name: &str, text: &str, errors: &[&str]) {
    let file = dir(name, &[("t.pact", text)]).join("t.pact");
    let (ok, stdout, stderr) = pact("check", &file);
    assert!(!ok, "succeeded:\n{stdout}");
    assert!(!stdout.contains('✓'), "ticked it:\n{stdout}");
    let prefix = format!("{}:", file.display());
    let found: Vec<&str> = stderr
        .lines()
        .filter_map(|line| line.strip_prefix(&prefix))
        .collect();
    assert_eq!(found, errors, "in:\n{stderr}");
}

#[track_caller]
fn assert_ok(name: &str, text: &str) {
    let file = dir(name, &[("t.pact", text)]).join("t.pact");
    let (ok, stdout, stderr) = pact("check", &file);
    assert!(ok, "{stderr}");
    assert!(stdout.contains('✓'), "{stdout}");
}

#[test]
fn an_unknown_type_is_an_error() {
    assert_errors(
        "ticket",
        "interface t { exports { f: func(x: strng) -> s64 } }",
        &["1:36: unknown type `strng`"],
    );
}

#[test]
fn every_place_that_names_a_type_is_checked() {
    assert_errors(
        "places",
        "interface t {
    @version: strin = \"1\"
    type alias = a1
    record r { ok: string, x: list<a2> }
    variant v { c(option<a3>) }
    record g<p> { x: p, y: a4 }
    exports {
        f: func(x: map<string, a5>) -> result<a6, g<a7>>
        named: a8
    }
    interface inner { exports { f: func(x: p) } }
}
",
        &[
            "2:15: unknown type `strin`",
            "3:18: unknown type `a1`",
            "4:36: unknown type `a2`",
            "5:26: unknown type `a3`",
            "6:28: unknown type `a4`",
            "8:32: unknown type `a5`",
            "8:47: unknown type `a6`",
            "8:53: unknown type `a7`",
            "9:16: unknown type `a8`",
            "11:44: unknown type `p`",
        ],
    );
}

#[test]
fn a_file_without_an_interface_is_checked() {
    assert_errors(
        "bare",
        "record r {\n  x: nope,\n}\n",
        &["2:6: unknown type `nope`"],
    );
}

#[test]
fn the_wrong_number_of_type_arguments_is_an_error() {
    assert_errors(
        "arity",
        "record pair<a, b> { first: a, second: b }\ntype x = pair<u8>\ntype y = pair\ntype z = x<u8>",
        &[
            "2:10: type `pair` takes 2 type arguments, got 1",
            "3:10: type `pair` takes 2 type arguments, got 0",
            "4:10: type `x` takes 0 type arguments, got 1",
        ],
    );
}

#[test]
fn defined_names_are_fine() {
    assert_ok(
        "defined",
        "interface t {
    type s
    variant expr { literal(lit), neg(expr), many(list<self>) }
    variant lit { number(f64), quoted(expr) }
    record pair<a, b> { first: a, second: b }
    exports {
        point: tuple<s32, s32>
        f: func(x: s, e: expr, v: value) -> result<_, pair<point, s>>
    }
    interface types { record item { name: string } }
    interface shop { use types.{item} exports { find: func() -> item } }
    interface all { use types exports { find: func() -> item } }
}",
    );
}

#[test]
fn an_unknown_name_in_a_use_is_an_error() {
    assert_errors(
        "use",
        "interface t {
    interface types { record item { name: string } }
    interface a { use types.{item, itm} exports { f: func(x: itm) -> item } }
    interface b { use nowhere.{thing} exports { f: func(x: thing) } }
    interface c { use nope(types) }
    interface d = rpc(gone)
}",
        &[
            "3:23: interface `types` has no type `itm`",
            "4:23: unknown interface `nowhere`",
            "5:23: unknown transform `nope`",
            "6:19: unknown interface `gone`",
        ],
    );
}

const TYPES: &str = "interface types { record item { name: string } }";
const SHOP: &str = "interface shop { use types.{item} exports { find: func() -> item } }";
const REMOTE: &str =
    "interface remote { use rpc(shop) exports { last: func() -> option<rpc-error> } }";

#[test]
fn a_use_finds_the_file_beside_it() {
    let files = [
        ("types.pact", TYPES),
        ("shop.pact", SHOP),
        ("remote.pact", REMOTE),
    ];
    let dir = dir("beside", &files);
    for file in ["shop.pact", "remote.pact"] {
        let (ok, _, stderr) = pact("check", &dir.join(file));
        assert!(ok, "{file}: {stderr}");
    }
}

#[test]
fn check_dir_checks_types_too() {
    let good = [
        ("types.pact", TYPES),
        ("sub/shop.pact", SHOP),
        ("remote.pact", REMOTE),
    ];
    let (ok, stdout, stderr) = pact("check-dir", &dir("dir-good", &good));
    assert!(ok, "{stdout}{stderr}");

    let bad = "interface bad {\n  use types.{itm}\n  exports { f: func(x: strng) }\n}";
    let dir = dir("dir-bad", &[("types.pact", TYPES), ("sub/bad.pact", bad)]);
    let (ok, stdout, stderr) = pact("check-dir", &dir);
    assert!(!ok, "{stdout}");
    let file = dir.join("sub/bad.pact");
    for error in [
        format!(
            "{}:2:7: interface `types` has no type `itm`",
            file.display()
        ),
        format!("{}:3:24: unknown type `strng`", file.display()),
    ] {
        assert!(
            stderr.lines().any(|line| line == error),
            "no `{error}` in:\n{stderr}"
        );
    }
}
