//! Exact decompiler output for shapes `luac` makes that are easy to misread.
//!
//! `fixtures/round_trip/<name>.luac` is `src/<name>.lua` compiled with `luac -s`, and
//! `<name>.lua` is what it decompiles to without the idiomatic pass.

mod support;

use std::{
    fs,
    path::{Path, PathBuf},
};

use nw_lua::{DecompOptions, decompile_with_options};
use support::compile_source_bytes;

fn cases() -> Vec<PathBuf> {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/round_trip");
    let mut cases = fs::read_dir(root)
        .expect("fixtures exist")
        .map(|entry| entry.expect("fixture is readable").path())
        .filter(|path| {
            path.extension()
                .is_some_and(|extension| extension == "luac")
        })
        .collect::<Vec<_>>();
    cases.sort();
    assert!(!cases.is_empty());
    cases
}

fn expected(case: &Path) -> String {
    fs::read_to_string(case.with_extension("lua")).expect("expected output exists")
}

#[test]
fn bytecode_decompiles_to_the_expected_source() {
    for case in cases() {
        let bytes = fs::read(&case).expect("fixture is readable");
        let source = decompile_with_options(&bytes, DecompOptions::core())
            .unwrap_or_else(|error| panic!("{}: {error}", case.display()));
        assert_eq!(source, expected(&case), "{}", case.display());
    }
}

#[test]
fn recompiled_output_decompiles_to_itself() {
    // Its extra `do local l1 = ... end` leaves a register that the next local shares.
    let is_stable = |case: &PathBuf| !case.ends_with("unused_varargs.luac");
    for case in cases().into_iter().filter(is_stable) {
        let source = expected(&case);
        let Some(bytes) = compile_source_bytes("round_trip", &source, true) else {
            return;
        };
        let again = decompile_with_options(&bytes, DecompOptions::core())
            .unwrap_or_else(|error| panic!("{}: {error}", case.display()));
        assert_eq!(again, source, "{}", case.display());
    }
}

#[test]
fn idiomatic_pass_keeps_else_locals_out_of_later_code() {
    let bytes = include_bytes!("fixtures/round_trip/else_locals.luac");
    let source = decompile_with_options(bytes, DecompOptions::idiomatic()).expect("decompiles");
    let shadowing = source.split("local function").nth(2).expect(&source);
    let (before, after) = shadowing.rsplit_once("h(a1)").expect(&source);
    assert!(before.contains("h(l2)"), "{source}");
    assert!(before.trim_end().ends_with("end"), "{source}");
    assert!(!after.contains("l2"), "{source}");
}

#[test]
fn debug_information_names_locals_and_scopes() {
    let source = "local total = 0\nfor index, value in ipairs(list) do\n\tlocal total = total + value\n\tprint(index, total)\nend\ndo\n\tlocal unread\nend\nreturn total\n";
    let Some(bytes) = compile_source_bytes("debug_names", source, false) else {
        return;
    };
    let decompiled = decompile_with_options(&bytes, DecompOptions::core()).expect("decompiles");
    assert_eq!(decompiled, source);
}

#[test]
fn multiple_assignment_keeps_a_value_that_needs_no_code() {
    // `next` changes `i`, and storing `i` to itself compiles to nothing.
    let source =
        "local i, t = 1, {}\nlocal function next()\n\ti = i + 1\nend\nt[i], i = next(), i\n";
    let Some(bytes) = compile_source_bytes("kept_value", source, false) else {
        return;
    };
    let decompiled = decompile_with_options(&bytes, DecompOptions::core()).expect("decompiles");
    assert_eq!(decompiled, source);
}

#[test]
fn script_without_effects_decompiles_to_nothing() {
    let Some(bytes) = compile_source_bytes("no_effects", "if false then end", true) else {
        return;
    };
    let source = decompile_with_options(&bytes, DecompOptions::idiomatic()).expect("decompiles");
    assert_eq!(source.trim(), "");
}
