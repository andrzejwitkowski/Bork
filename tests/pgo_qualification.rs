//! That `--layout=pgo` really links the profiled runtime (#517). Ignored in an ordinary `cargo test`, because a change of the runtime makes the profile
//! stale and must not fail for that. The PGO job of CI runs it, and so does whoever qualifies a profile:
//!
//!     cargo test --features codegen --test pgo_qualification -- --include-ignored
//!
//! There is no way to pass without PGO: an unusable profile fails.
#![cfg(feature = "codegen")]

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

/// The archives and the state of the profile as `build.rs` left them, independent of what `bork` says.
const ORDINARY: &str = env!("BORK_RUNTIME_LIB");
const PROFILED: &str = env!("BORK_RUNTIME_PGO_LIB");
const STATUS: &str = env!("BORK_RUNTIME_PGO_STATUS");

fn programs() -> Vec<(&'static str, String)> {
    vec![
        ("sort", include_str!("../tools/bench/sort_loop.bork").to_string()),
        ("churn", include_str!("../tools/bench_adaptive/adaptive_churn.bork.in").replace("@REP@", "2000")),
        ("noalloc", include_str!("../tools/bench_adaptive/adaptive_churn_noalloc.bork.in").replace("@REP@", "5000")),
        ("update", include_str!("../tools/bench_adaptive/op_ref_update.bork.in").replace("@L@", "2000")),
        ("scc", include_str!("../tools/bench_adaptive/adaptive_scc.bork.in").replace("val n = 100000", "val n = 1000")),
    ]
}

/// Builds with `runtime` in `BORK_RUNTIME_LIB`, or without the variable, as a user would.
fn build(dir: &Path, name: &str, args: &[&str], runtime: Option<&str>) -> PathBuf {
    let output = dir.join(format!("{name}{}{}", args.join(""), if runtime.is_some() { ".explicit" } else { "" }));
    let mut command = Command::new(env!("CARGO_BIN_EXE_bork"));
    command.arg("build").args(args).arg("-o").arg(&output).arg(dir.join(name).with_extension("bork")).env_remove("BORK_RUNTIME_LIB");
    if let Some(runtime) = runtime {
        command.env("BORK_RUNTIME_LIB", runtime);
    }
    let result = command.output().unwrap();
    assert!(result.status.success() && result.stderr.is_empty(), "{name} {args:?}: {}", String::from_utf8_lossy(&result.stderr));
    output
}

fn run(binary: &Path, policy: &str) -> Output {
    Command::new(binary).env("BORK_ADAPTIVE_GC", policy).output().unwrap()
}

fn tool(name: &str, args: &[&str], file: &Path) -> String {
    let output = Command::new(name).args(args).arg(file).output().unwrap();
    assert!(output.status.success(), "{name} {}", file.display());
    String::from_utf8_lossy(&output.stdout).into_owned()
}

/// The functions of the C interface that an archive or a program defines.
fn interface(file: &Path) -> BTreeSet<String> {
    tool("nm", &[], file).lines().filter_map(|line| line.split_once(" T bork_")).map(|(_, name)| name.to_string()).collect()
}

#[test]
#[ignore = "needs a compatible profile; run by the PGO job of CI"]
fn the_profile_is_compatible_and_its_archive_is_optimised_not_instrumented() {
    assert_eq!(STATUS, "COMPATIBLE");
    let (ordinary, profiled) = (Path::new(ORDINARY), Path::new(PROFILED));
    // Only a compiler that used a profile knows hot functions.
    let hot = |file: &Path| tool("readelf", &["-SW"], file).matches(".text.hot.").count();
    assert_eq!(hot(ordinary), 0);
    assert!(hot(profiled) > 20, "{} hot sections", hot(profiled));
    assert!(!tool("nm", &[], profiled).contains("__llvm_prof"), "counters in the archive");
    let (before, after) = (interface(ordinary), interface(profiled));
    assert!(before.len() > 20 && before == after, "{:?}", before.symmetric_difference(&after).collect::<Vec<_>>());
}

#[test]
#[ignore = "needs a compatible profile; run by the PGO job of CI"]
fn strict_builds_link_the_profiled_archive_and_behave_like_ordinary_ones() {
    let temporary = tempfile::tempdir().unwrap();
    let dir = temporary.path();
    for (name, source) in programs() {
        fs::write(dir.join(name).with_extension("bork"), source).unwrap();
        let plain = build(dir, name, &[], None);
        let pgo = build(dir, name, &["--layout=pgo", "--layout-strict"], None);
        let both = build(dir, name, &["--layout=align,pgo", "--layout-strict"], None);
        let align = build(dir, name, &["--layout=align", "--layout-strict"], None);

        // The proof of what was linked: the same bytes as a build that names the archive itself, and others than without it.
        let read = |file: &Path| fs::read(file).unwrap();
        assert!(read(&pgo) == read(&build(dir, name, &[], Some(PROFILED))), "{name}: `pgo` did not link {PROFILED}");
        assert!(read(&both) == read(&build(dir, name, &["--layout=align"], Some(PROFILED))), "{name}: `align,pgo` is not both");
        assert!(read(&pgo) != read(&plain) && read(&both) != read(&align), "{name}: `pgo` changed nothing");
        assert!(name != "sort" || read(&both) != read(&pgo), "{name}: `align` changed nothing");

        for binary in [&pgo, &both] {
            assert!(interface(binary) == interface(&plain), "{name}");
            assert!(!tool("nm", &[], binary).contains("__llvm_prof"), "{name}: counters in the program");
            for policy in ["off", "rc", "rc-hybrid", "tracing"] {
                let expected = run(&plain, policy);
                assert!(expected.status.success() && !expected.stdout.is_empty(), "{name} {policy}");
                assert_eq!(run(binary, policy), expected, "{name} {policy}");
            }
        }
    }
}
