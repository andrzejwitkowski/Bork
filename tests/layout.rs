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
        (&["--emit-mir", "--layout-report", "x"], "--emit-mir"),
        (&["--layout-report", "a.txt", "--layout-report", "b.txt"], "given twice"),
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

/// Holds with any profile: `pgo` is applied without a word, or it is skipped with its status and a strict build fails.
/// That it is really applied is the business of `tests/pgo_qualification.rs`.
#[test]
fn pgo_is_applied_or_says_why_not() {
    let dir = dir("pgo");
    let strict = bork(&dir, &["--layout=pgo", "--layout-strict"]);
    let build = bork(&dir, &["--layout=pgo"]);
    assert_eq!(build.status.code(), Some(0), "{}", stderr(&build));
    if strict.status.success() {
        assert_eq!((stderr(&strict), stderr(&build)), (String::new(), String::new()));
        return;
    }
    assert_eq!(strict.status.code(), Some(2));
    for message in [stderr(&strict), stderr(&build)] {
        assert!(["MISSING", "INVALID", "INCOMPATIBLE", "STALE"].iter().any(|status| message.contains(&format!("pgo (profile {status}: "))), "{message}");
    }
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

/// The report says what was linked, for every way to choose the runtime.
#[test]
fn the_report_names_the_linked_archive_and_every_skipped_layout() {
    let dir = dir("report");
    let report = |args: &[&str], runtime: Option<&str>| {
        let path = dir.join("report.txt");
        let _ = fs::remove_file(&path);
        let mut command = Command::new(env!("CARGO_BIN_EXE_bork"));
        command.arg("build").args(args).arg("--layout-report").arg(&path).arg("-o").arg(dir.join("main")).arg(dir.join("main.bork")).env_remove("BORK_RUNTIME_LIB");
        if let Some(runtime) = runtime {
            command.env("BORK_RUNTIME_LIB", runtime);
        }
        let output = command.output().unwrap();
        assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
        let text = fs::read_to_string(&path).unwrap();
        move |key: &str| text.lines().find_map(|line| line.strip_prefix(&format!("{key} = "))).unwrap_or_else(|| panic!("no {key}: {text}")).to_string()
    };
    let plain = report(&[], None);
    // The alias, and what it stands for. A change of the default changes `resolved` here, and nothing in the harness.
    assert_eq!([plain("requested"), plain("resolved"), plain("effective"), plain("skipped"), plain("strict")], ["default", "none", "none", "none", "false"]);
    assert_eq!(report(&["--layout=default"], None)("requested"), "default");
    let none = report(&["--layout=none"], None);
    assert_eq!([none("requested"), none("resolved")], ["none", "none"]);
    assert_eq!([plain("runtime_archive"), plain("runtime_origin")], [env!("BORK_RUNTIME_LIB"), "build.rs"]);

    let mine = dir.join("mine.a");
    fs::copy(env!("BORK_RUNTIME_LIB"), &mine).unwrap();
    let mine = mine.to_str().unwrap();
    let own = report(&["--layout=pgo"], Some(mine));
    assert_eq!([own("requested"), own("effective"), own("runtime_archive")], ["pgo", "none", mine]);
    assert_eq!([own("runtime_codegen_units"), own("runtime_rustc")], ["unknown", "unknown"]);
    assert!(own("skipped").contains("BORK_RUNTIME_LIB"));

    let pgo = report(&["--layout=pgo"], None);
    let applied = pgo("effective") == "pgo";
    assert_eq!(pgo("pgo_profile_status") == "COMPATIBLE", applied);
    assert_eq!(pgo("runtime_archive"), if applied { env!("BORK_RUNTIME_PGO_LIB") } else { env!("BORK_RUNTIME_LIB") });
    assert_eq!(pgo("runtime_codegen_units"), if applied { "1" } else { "default" });

    // A failed build leaves no report behind.
    let path = dir.join("none.txt");
    let failed = bork(&dir, &["-g", "--layout=align", "--layout-strict", "--layout-report", path.to_str().unwrap()]);
    assert!(failed.status.code() == Some(2) && !path.exists());
}

/// The report never lands on the source or on the program, however the path is written, and whether or not the files exist yet.
#[cfg(unix)]
#[test]
fn the_report_overwrites_neither_the_source_nor_the_program() {
    use std::os::unix::fs::symlink;
    let dir = dir("report-paths");
    let real = dir.join("real");
    let _ = fs::remove_dir_all(&real);
    fs::create_dir_all(real.join("sub")).unwrap();
    let (source, program) = (real.join("p.bork"), real.join("p"));
    fs::write(&source, SOURCE).unwrap();
    for (link, target) in [("alias", "real"), ("to-program", "real/p"), ("to-source", "real/p.bork"), ("chain", "to-program"), ("hard-source", ""), ("hard-program", "")] {
        let _ = fs::remove_file(dir.join(link));
        if !target.is_empty() {
            symlink(target, dir.join(link)).unwrap();
        }
    }
    fs::hard_link(&source, dir.join("hard-source")).unwrap();
    let build = |report: &Path, output: &Path| {
        Command::new(env!("CARGO_BIN_EXE_bork")).current_dir(&real).args(["build", "-o"]).arg(output).arg("--layout-report").arg(report).arg(&source).output().unwrap()
    };
    let refused = |report: &Path, output: &Path| {
        let before = fs::read(&program).ok();
        let result = build(report, output);
        assert!(result.status.code() == Some(2) && stderr(&result).contains("would overwrite"), "{} on {}: {}", report.display(), output.display(), stderr(&result));
        assert_eq!(fs::read_to_string(&source).unwrap(), SOURCE);
        assert_eq!(fs::read(&program).ok(), before);
    };
    for exists in [false, true] {
        assert_eq!(program.exists(), exists);
        for report in ["real/p", "real/./p", "real/sub/../p", "alias/p", "to-program", "chain", "real/p.bork", "alias/sub/../p.bork", "to-source", "hard-source"] {
            refused(&dir.join(report), &program);
        }
        refused(Path::new("p"), &program);
        refused(&program, Path::new("p"));
        refused(Path::new("./p"), &dir.join("chain"));
        if !exists {
            // Another name in the same directory is fine, through a link too, and so is a file that is already there.
            for report in ["real/r.txt", "alias/r.txt"] {
                let result = build(&dir.join(report), &program);
                assert_eq!(result.status.code(), Some(0), "{}", stderr(&result));
                assert!(fs::read_to_string(real.join("r.txt")).unwrap().starts_with("requested = "));
            }
        }
    }
    fs::hard_link(&program, dir.join("hard-program")).unwrap();
    refused(&dir.join("hard-program"), &program);
    assert!(Command::new(&program).output().unwrap().status.success());
}
