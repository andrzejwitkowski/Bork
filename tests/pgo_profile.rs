//! When `build.rs` may use the stored PGO profile (#517): the rules of `build/profile.rs`, and the manifest in the repository.

#[path = "../build/profile.rs"]
mod profile;

use profile::{check, Current, PGO_FLAGS};

fn current() -> Current {
    Current { rustc: "rustc 1".into(), llvm: "22".into(), target: "x86_64".into(), inputs: "aa".into(), profile: "bb".into() }
}

fn manifest() -> String {
    format!("# comment\nformat = 1\nprofile_sha3_256 = bb\ninputs_sha3_256 = aa\nrustc = rustc 1\nllvm = 22\ntarget = x86_64\nflags = {PGO_FLAGS}\nnote = a = b\n")
}

#[test]
fn an_exact_match_is_compatible() {
    assert_eq!(check(&manifest(), &current()), Ok(()));
}

#[test]
fn every_difference_has_its_status() {
    for (from, to, status) in [
        ("format = 1", "format = 2", "INVALID"),
        ("profile_sha3_256 = bb", "profile_sha3_256 = bc", "INVALID"),
        ("rustc = rustc 1", "rustc = rustc 2", "INCOMPATIBLE"),
        ("llvm = 22", "llvm = 21", "INCOMPATIBLE"),
        ("target = x86_64", "target = aarch64", "INCOMPATIBLE"),
        ("codegen-units=1", "codegen-units=16", "INCOMPATIBLE"),
        ("inputs_sha3_256 = aa", "inputs_sha3_256 = ab", "STALE"),
        ("llvm = 22\n", "", "INVALID"),
        ("inputs_sha3_256 = aa\n", "", "INVALID"),
        ("llvm = 22", "llvm = 22\nllvm = 22", "INVALID"),
        ("llvm = 22", "llvm: 22", "INVALID"),
    ] {
        let changed = manifest().replacen(from, to, 1);
        assert_ne!(changed, manifest(), "{from}");
        let reason = check(&changed, &current()).expect_err(to);
        assert!(reason.starts_with(&format!("{status}: ")), "{from} -> {to}: {reason}");
    }
    assert!(check("", &current()).unwrap_err().starts_with("INVALID: "));
}

/// Broken by hand editing, not by a change of the runtime or of rustc: those only make the profile stale.
#[test]
fn the_manifest_in_the_repository_is_complete() {
    let text = include_str!("../crates/bork_runtime/pgo/manifest.txt");
    let value = |key: &str| text.lines().find_map(|line| line.strip_prefix(&format!("{key} = "))).unwrap_or_else(|| panic!("no {key}")).to_string();
    let current = Current { rustc: value("rustc"), llvm: value("llvm"), target: value("target"), inputs: value("inputs_sha3_256"), profile: value("profile_sha3_256") };
    assert_eq!(check(text, &current), Ok(()));
}
