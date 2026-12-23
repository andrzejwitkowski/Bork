//! `bork build --layout` (#517): the command line, the code it produces, and that one build does not influence the next.
#![cfg(feature = "codegen")]

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

const SOURCE: &str = include_str!("../tools/bench/sort_loop.bork");

fn dir(name: &str) -> PathBuf {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("layout").join(name);
    fs::create_dir_all(&dir).unwrap();
    fs::write(dir.join("main.bork"), SOURCE).unwrap();
    let _ = fs::remove_file(dir.join("main"));
    dir
}

fn bork(dir: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_bork")).arg("build").args(args).arg("-o").arg(dir.join("main")).arg(dir.join("main.bork")).output().unwrap()
}

fn stderr(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

/// Addresses in the linked program's `main` that a later jump goes back to and that are multiples of 64: aligned loops.
fn aligned_loops(binary: &Path) -> usize {
    let output = Command::new("objdump").args(["-d", "--no-show-raw-insn", "--disassemble=main"]).arg(binary).output().unwrap();
    let text = String::from_utf8(output.stdout).unwrap();
    let hex = |s: &str| u64::from_str_radix(s, 16).ok();
    let targets: BTreeSet<u64> = text
        .lines()
        .filter_map(|line| {
            let (at, rest) = line.trim().split_once(':')?;
            let mut words = rest.split_whitespace();
            let jump = words.next()?.starts_with('j');
            let (at, to) = (hex(at)?, hex(words.next()?)?);
            (jump && to <= at && to % 64 == 0).then_some(to)
        })
        .collect();
    targets.len()
}

#[test]
fn none_is_the_default_and_changes_nothing() {
    let mut binaries = Vec::new();
    for (i, args) in [&[][..], &["--layout=none"], &["--layout=default"], &["--layout=none", "--layout-strict"]].into_iter().enumerate() {
        let dir = dir(&format!("none{i}"));
        let build = bork(&dir, args);
        assert_eq!((build.status.code(), stderr(&build)), (Some(0), String::new()));
        binaries.push(fs::read(dir.join("main")).unwrap());
    }
    assert!(binaries.windows(2).all(|pair| pair[0] == pair[1]));
}

#[cfg(target_arch = "x86_64")]
#[test]
fn align_aligns_the_loops_of_the_linked_program_and_keeps_its_output() {
    let (plain, aligned) = (dir("plain"), dir("aligned"));
    assert_eq!(bork(&plain, &[]).status.code(), Some(0));
    let build = bork(&aligned, &["--layout=align", "--layout-strict"]);
    assert_eq!((build.status.code(), stderr(&build)), (Some(0), String::new()));
    let (before, after) = (aligned_loops(&plain.join("main")), aligned_loops(&aligned.join("main")));
    assert!(after >= 4 && after > before, "aligned loops: {before} without, {after} with `align`");
    let run = |dir: &Path| Command::new(dir.join("main")).output().unwrap();
    let (a, b) = (run(&plain), run(&aligned));
    assert_eq!((a.status, a.stdout), (b.status, b.stdout));
}

/// Several builds in one process: `align` must not reach the next build through global state of LLVM.
#[cfg(target_arch = "x86_64")]
#[test]
fn a_build_does_not_inherit_the_layout_of_the_previous_one() {
    use bork::codegen::{build_with_options, layout::Request, BuildOptions};
    let dir = dir("sequence");
    let checked = bork::frontend::check(SOURCE);
    let build = |list: &str| {
        let output = dir.join("main");
        let plan = build_with_options(&checked, &output, BuildOptions { layout: Request::parse(list, true).unwrap(), ..Default::default() }, None).unwrap();
        assert_eq!(plan.effective(), list);
        fs::read(output).unwrap()
    };
    let builds: Vec<_> = ["align", "none", "align", "none", "none"].into_iter().map(build).collect();
    assert_ne!(builds[0], builds[1]);
    assert_eq!(builds[0], builds[2]);
    assert!(builds[1] == builds[3] && builds[3] == builds[4]);
}

#[test]
fn invalid_layouts_exit_two_and_build_nothing() {
    for list in ["fast", "", "align,", "align,align", "pgo,align,pgo", "none,align", "default,pgo"] {
        let dir = dir("invalid");
        let build = bork(&dir, &[&format!("--layout={list}")]);
        assert_eq!(build.status.code(), Some(2), "{list}: {}", stderr(&build));
        assert!(!dir.join("main").exists());
    }
}

/// Nothing the user says about the layout is dropped silently.
#[test]
fn contradicting_or_pointless_layout_options_exit_two() {
    for (args, part) in [
        (&["--layout=align", "--layout=none"][..], "given twice"),
        (&["--layout=align", "--layout=align"], "given twice"),
        (&["--emit-mir", "--layout=align"], "--emit-mir"),
        (&["--layout=nonsense", "--emit-mir"], "--emit-mir"),
        (&["--emit-mir", "--layout-strict"], "--emit-mir"),
        (&["--layout", "align"], "unknown flag"),
    ] {
        let dir = dir("contradicting");
        let build = bork(&dir, args);
        assert_eq!(build.status.code(), Some(2), "{args:?}: {}", stderr(&build));
        assert!(stderr(&build).contains(part) && !dir.join("main").exists(), "{args:?}: {}", stderr(&build));
    }
    // `--layout-strict` alone is a promise that is kept: nothing was asked for, so nothing can be skipped.
    assert_eq!(bork(&dir("strict-alone"), &["--layout-strict"]).status.code(), Some(0));
}

#[test]
fn a_debug_build_skips_align_with_a_warning_or_fails_when_strict() {
    let dir = dir("debug");
    let strict = bork(&dir, &["-g", "--layout=align", "--layout-strict"]);
    assert_eq!(strict.status.code(), Some(2));
    assert!(stderr(&strict).contains("align (not available with -g)") && !dir.join("main").exists(), "{}", stderr(&strict));
    let build = bork(&dir, &["-g", "--layout=align"]);
    assert_eq!(build.status.code(), Some(0));
    assert!(stderr(&build).contains("effective layout: none; skipped: align"), "{}", stderr(&build));
}

/// Whether this compiler was built with a usable profile: with another rustc than that of the manifest it is not, and then `pgo` has to say so.
fn pgo_usable(dir: &Path) -> bool {
    let strict = bork(dir, &["--layout=pgo", "--layout-strict"]);
    let build = bork(dir, &["--layout=pgo"]);
    assert_eq!(build.status.code(), Some(0), "{}", stderr(&build));
    if strict.status.success() {
        assert_eq!((stderr(&strict), stderr(&build)), (String::new(), String::new()));
        return true;
    }
    assert_eq!(strict.status.code(), Some(2));
    for message in [stderr(&strict), stderr(&build)] {
        assert!(["MISSING", "INVALID", "INCOMPATIBLE", "STALE"].iter().any(|status| message.contains(&format!("pgo (profile {status}"))), "{message}");
    }
    eprintln!("SKIPPED, no usable profile: {}", stderr(&build));
    false
}

/// Functions of the C interface in a linked program or an archive, and whether it holds profiling counters.
fn symbols(file: &Path) -> (BTreeSet<String>, bool) {
    let output = Command::new("nm").arg(file).output().unwrap();
    let text = String::from_utf8_lossy(&output.stdout).into_owned();
    let interface = text.lines().filter_map(|line| line.split_once(" T bork_")).map(|(_, name)| name.to_string()).collect();
    (interface, text.contains("__llvm_prf") || text.contains("__llvm_profile"))
}

#[test]
fn pgo_links_the_profiled_archive_with_the_same_interface_and_no_counters() {
    let (plain, pgo) = (dir("pgo-plain"), dir("pgo"));
    if !pgo_usable(&pgo) {
        return;
    }
    assert_eq!(bork(&plain, &[]).status.code(), Some(0));
    let (a, b) = (plain.join("main"), pgo.join("main"));
    assert_ne!(fs::read(&a).unwrap(), fs::read(&b).unwrap());
    let ((before, _), (after, counters)) = (symbols(&a), symbols(&b));
    assert!(before.len() > 20 && before == after, "{:?}", before.symmetric_difference(&after));
    assert!(!counters);
    let run = |binary: &Path| Command::new(binary).output().unwrap();
    assert_eq!(run(&a), run(&b));

    // The order of the list has no meaning, and every build gives the same bytes.
    let mut both = Vec::new();
    for list in ["--layout=align,pgo", "--layout=pgo,align", "--layout=pgo,align"] {
        assert_eq!(bork(&pgo, &[list]).status.code(), Some(0));
        both.push(fs::read(&b).unwrap());
    }
    assert!(both[0] == both[1] && both[1] == both[2]);
}

#[test]
fn a_runtime_of_the_user_comes_before_pgo_but_not_before_align() {
    let dir = dir("override");
    let runtime = dir.join("mine.a");
    let build = |args: &[&str]| {
        let (main, source) = (dir.join("main"), dir.join("main.bork"));
        Command::new(env!("CARGO_BIN_EXE_bork")).arg("build").args(args).arg("-o").arg(main).arg(source).env("BORK_RUNTIME_LIB", &runtime).output().unwrap()
    };
    let strict = build(&["--layout=pgo", "--layout-strict"]);
    assert_eq!(strict.status.code(), Some(2));
    assert!(stderr(&strict).contains("BORK_RUNTIME_LIB names another runtime"), "{}", stderr(&strict));
    // The archive does not exist, so the error shows which one `bork` wanted to link.
    let build = build(&["--layout=pgo,align"]);
    assert_eq!(build.status.code(), Some(2));
    assert!(stderr(&build).contains("mine.a"), "{}", stderr(&build));
}

#[test]
fn a_debug_build_skips_pgo() {
    let build = bork(&dir("debug-pgo"), &["-g", "--layout=pgo"]);
    assert_eq!(build.status.code(), Some(0));
    assert!(stderr(&build).contains("effective layout: none; skipped: pgo (not available with -g)"), "{}", stderr(&build));
}
