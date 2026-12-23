//! When `build.rs` may use the stored PGO profile (#517): the rules of `build/profile.rs`, and the manifest in the repository.

#[path = "../build/profile.rs"]
mod profile;

use std::path::{Path, PathBuf};

use profile::{check, one_line, stored, Current, PGO_FLAGS, RUSTC_ARGS};

fn current() -> Current {
    Current { rustc: one_line("rustc 1\ncommit-hash: c0\n"), llvm: "22".into(), target: "x86_64".into(), inputs: "aa".into(), profile: "bb".into() }
}

fn manifest() -> String {
    format!("# comment\nformat = 2\nprofile_sha3_256 = bb\ninputs_sha3_256 = aa\nrustc = rustc 1; commit-hash: c0\nllvm = 22\ntarget = x86_64\nflags = {RUSTC_ARGS} {PGO_FLAGS}\nnote = a = b\n")
}

#[test]
fn an_exact_match_is_compatible() {
    assert_eq!(check(&manifest(), &current()), Ok(()));
}

#[test]
fn every_difference_has_its_status() {
    for (from, to, status) in [
        ("format = 2", "format = 1", "INVALID"),
        ("profile_sha3_256 = bb", "profile_sha3_256 = bc", "INVALID"),
        ("rustc = rustc 1", "rustc = rustc 2", "INCOMPATIBLE"),
        ("commit-hash: c0", "commit-hash: unknown", "INCOMPATIBLE"),
        ("--edition 2021", "--edition 2024", "INCOMPATIBLE"),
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

/// `tempfile` comes with the `codegen` feature, and these tests run without it too.
fn scratch(name: &str) -> PathBuf {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("pgo-profile").join(name);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// Broken by hand editing, not by a change of the runtime or of rustc: those only make the profile stale.
#[test]
fn the_manifest_in_the_repository_is_complete() {
    let text = include_str!("../crates/bork_runtime/pgo/manifest.txt");
    let value = |key: &str| text.lines().find_map(|line| line.strip_prefix(&format!("{key} = "))).unwrap_or_else(|| panic!("no {key}")).to_string();
    let current = Current { rustc: value("rustc"), llvm: value("llvm"), target: value("target"), inputs: value("inputs_sha3_256"), profile: value("profile_sha3_256") };
    assert_eq!(check(text, &current), Ok(()));
}

#[test]
fn a_missing_file_is_reported_as_missing() {
    let dir = scratch("missing");
    let (manifest, profile) = (dir.join("manifest.txt"), dir.join("runtime.profdata"));
    for present in [None, Some((&manifest, &profile)), Some((&profile, &manifest))] {
        for file in [&manifest, &profile] {
            let _ = std::fs::remove_file(file);
        }
        if let Some((there, gone)) = present {
            std::fs::write(there, "x").unwrap();
            let reason = stored(&manifest, &profile).unwrap_err();
            assert!(reason.starts_with("MISSING: ") && reason.contains(gone.to_str().unwrap()), "{reason}");
        } else {
            assert!(stored(&manifest, &profile).unwrap_err().starts_with("MISSING: "));
        }
    }
}

/// What CI does with the state of the profile (`scripts/pgo_ci.sh`): only a stale one may be passed over, only when the change has nothing to do with
/// PGO, and never silently.
#[cfg(unix)]
#[test]
fn ci_passes_over_nothing_but_a_stale_profile_of_an_unrelated_change() {
    use std::os::unix::fs::PermissionsExt;
    let dir = scratch("ci");
    let (bork, changed, output) = (dir.join("bork"), dir.join("changed"), dir.join("output"));
    let runtime = "crates/bork_runtime/src/arena.rs";
    for (status, file, qualify) in [
        ("", runtime, "true"),
        ("STALE", runtime, "false"),
        ("STALE", "crates/bork_runtime/pgo/manifest.txt", "true"),
        ("STALE", "build.rs", "true"),
        ("STALE", "src/codegen/layout/align.rs", "true"),
        ("STALE", "src/codegen/mod.rs", "true"),
        ("STALE", "src/codegen/llvm/mod.rs", "true"),
        ("STALE", "src/main.rs", "true"),
        ("STALE", "tests/layout.rs", "true"),
        ("STALE", ".github/workflows/ci.yml", "true"),
        ("STALE", "src/codegen/llvm/array/mod.rs", "false"),
        ("STALE", "src/mir/main.rs", "false"),
        ("INVALID", runtime, "true"),
        ("INCOMPATIBLE", runtime, "true"),
        ("MISSING", runtime, "true"),
    ] {
        let warning = if status.is_empty() { String::new() } else { format!("echo 'warning: effective layout: none; skipped: pgo (profile {status}: x)' >&2") };
        std::fs::write(&bork, format!("#!/bin/sh\n{warning}\n")).unwrap();
        std::fs::set_permissions(&bork, std::fs::Permissions::from_mode(0o755)).unwrap();
        std::fs::write(&changed, format!("README.md\n{file}\n")).unwrap();
        std::fs::write(&output, "").unwrap();
        let script = concat!(env!("CARGO_MANIFEST_DIR"), "/scripts/pgo_ci.sh");
        let run = std::process::Command::new("bash").arg(script).args([&bork, &changed]).env("GITHUB_OUTPUT", &output).env_remove("GITHUB_STEP_SUMMARY").output().unwrap();
        let text = String::from_utf8_lossy(&run.stdout).into_owned();
        assert!(run.status.success(), "{status} {file}: {}", String::from_utf8_lossy(&run.stderr));
        assert_eq!(std::fs::read_to_string(&output).unwrap(), format!("qualify={qualify}\n"), "{status} {file}");
        assert_eq!(text.contains("::warning title=PGO NOT VALIDATED::"), qualify == "false", "{text}");
    }
}
