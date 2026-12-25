//! #551: what a call calls is decided once, by the scope or by the construct that makes the call, and never by a type. A program must not change when a
//! local binding gets a name that a function, a method, a class or a builtin has too: each program of `fixtures/call_targets.txt` is taken with such a name and
//! with a name nothing has, and both must be refused with the same words, or have the same MIR and end with the same exit code.

use bork::frontend::check;
use bork::mir::build::build_function_results;
use bork::mir::print::print_body;
use bork::mir::safepoint::verify_executable_with;
use bork::mir::{Body, Summaries, TermKind};

#[cfg(feature = "codegen")]
mod common;

struct Case {
    name: &'static str,
    /// The name of the binding or the field, which something else has as well.
    taken: &'static str,
    want: Want,
    text: &'static str,
}

#[derive(Clone, Copy)]
#[cfg_attr(not(feature = "codegen"), allow(dead_code))] // Without LLVM no program runs, so nobody asks for the exit code.
enum Want {
    Exit(i32),
    Error(&'static str),
}

fn cases() -> Vec<Case> {
    let case = |section: &'static str| {
        let (header, text) = section.split_once('\n').unwrap();
        let [name, taken, want] = header.splitn(3, ' ').collect::<Vec<_>>()[..] else { panic!("{header}") };
        let want = match want.split_once('=') {
            Some(("exit", code)) => Want::Exit(code.parse().unwrap()),
            Some(("error", text)) => Want::Error(text),
            _ => panic!("{header}"),
        };
        Case { name, taken, want, text }
    };
    let cases: Vec<Case> = include_str!("fixtures/call_targets.txt").split("\n=== ").skip(1).map(case).collect();
    assert!(cases.len() >= 118, "{} cases", cases.len());
    cases
}

impl Case {
    /// A name of the same length, so lines and columns agree, that nothing has.
    fn free(&self) -> String {
        "q".repeat(self.taken.len())
    }

    /// `text` with `@` for both names.
    fn unnamed(&self, text: &str) -> String {
        let (free, in_word) = (self.free(), |c: char| c.is_alphanumeric() || c == '_');
        let word = |w: &str| match w.strip_prefix(self.taken).or(w.strip_prefix(&free)) {
            Some(end) if !end.contains(in_word) => format!("@{end}"),
            _ => w.to_string(),
        };
        text.split_inclusive(|c| !in_word(c)).map(word).collect()
    }
}

type Refusal = Vec<(String, Option<bork::span::Span>)>;

/// The MIR of a program, or what is said about it and where.
fn compile(source: &str) -> Result<(Vec<Body>, bork::ty::TyCtx), Refusal> {
    let mut result = check(source);
    if !result.is_ok() {
        return Err(result.diagnostics.into_iter().map(|d| (d.message, d.span)).collect());
    }
    let (hir, report) = (result.hir.take().unwrap(), result.report.take().unwrap());
    let mono = bork::mono::monomorphize(&hir, &mut result.tcx, &report).unwrap();
    let bodies = build_function_results(&mono, &result.tcx).unwrap().into_iter().map(Result::unwrap).collect();
    Ok((bodies, result.tcx))
}

#[test]
fn a_binding_with_the_name_of_something_else_gives_the_same_program() {
    let mut wrong = Vec::new();
    for case in cases() {
        let sources = [case.taken.to_string(), case.free()].map(|name| case.text.replace('@', &name));
        let [taken, free] = [0, 1].map(|i| match compile(&sources[i]) {
            Ok((bodies, tcx)) => Ok(bodies.iter().map(|b| case.unnamed(&print_body(b, &tcx))).collect::<Vec<_>>()),
            Err(diagnostics) => Err(diagnostics.into_iter().map(|(message, span)| (case.unnamed(&message), span)).collect::<Vec<_>>()),
        });
        let mut fail = |why: String| wrong.push(format!("{}: {why}", case.name));
        match (&taken, case.want) {
            (Ok(_), Want::Exit(_)) if taken == free => {}
            (Ok(_), Want::Exit(_)) => fail(format!("another program with another name\n{taken:#?}\n{free:#?}")),
            (Err(all), Want::Error(want)) => {
                if taken != free {
                    fail(format!("another refusal with another name\n{taken:?}\n{free:?}"));
                }
                if let Some((other, _)) = all.iter().find(|(message, _)| !message.contains(want)) {
                    fail(format!("not about `{want}`: {other}"));
                }
                // What is wrong with the binding is said once, where it is called.
                if want.contains("callable") || want.starts_with("cannot call") {
                    let called: Vec<_> = all.iter().map(|(_, span)| span.map(|s| &sources[0][s.start..])).collect();
                    let at_the_call = |text: &str| text.strip_prefix(case.taken).is_some_and(|rest| rest.starts_with(['(', ':']));
                    if !matches!(called[..], [Some(text)] if at_the_call(text)) {
                        fail(format!("expected one report, at the call: {all:?}"));
                    }
                }
            }
            _ => fail(format!("neither run nor refused as expected\n{taken:?}\n{free:?}")),
        }
    }
    assert!(wrong.is_empty(), "{} wrong:\n{}", wrong.len(), wrong.iter().map(|w| w.chars().take(1500).collect::<String>()).collect::<Vec<_>>().join("\n\n"));
}

/// The names the other test compares could both be wrong. In a program that calls its binding the MIR has a call through a value, and none of the function,
/// the constructor or the builtin with the binding's name.
#[test]
fn a_call_of_a_binding_is_a_call_through_a_value() {
    let mut seen = 0;
    for case in cases() {
        // The programs about the vector factories and `fold` call the function as well, on purpose.
        let calls_it = case.text.contains("@(") && !["vec", "segVec", "fold"].iter().any(|p| case.taken.starts_with(p));
        if !matches!(case.want, Want::Exit(_)) || !calls_it {
            continue;
        }
        let (bodies, tcx) = compile(&case.text.replace('@', case.taken)).unwrap_or_else(|e| panic!("{}: {e:?}", case.name));
        let terms: Vec<&TermKind> = bodies.iter().filter(|b| b.name != case.taken).flat_map(|b| &b.blocks).filter_map(|b| Some(&b.term.as_ref()?.kind)).collect();
        assert!(terms.iter().any(|t| matches!(t, TermKind::CallClosure { .. })), "{}: no call through a value", case.name);
        let named = |callee: &str| callee.split('<').next() == Some(case.taken);
        assert!(!terms.iter().any(|t| matches!(t, TermKind::Call { callee, .. } if named(callee))), "{}: calls the function `{}`", case.name, case.taken);
        let summaries = Summaries::of(bodies.iter(), &tcx);
        assert!(bodies.iter().all(|b| verify_executable_with(b, &tcx, &summaries).is_empty()), "{}", case.name);
        seen += 1;
    }
    assert!(seen >= 40, "{seen} programs");
}

/// `bork FILE`, `bork build` and the program: the exit codes are what the header says, also with the debug runtime under the lease audit, and both commands
/// refuse with the same words, before there is any LLVM.
#[cfg(feature = "codegen")]
#[test]
fn every_program_runs_or_is_refused_by_both_commands() {
    use std::process::Command;
    let dir = std::path::Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("call-targets-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let run = |case: &Case| {
        let file = dir.join(format!("{}.bork", case.name));
        std::fs::write(&file, case.text.replace('@', case.taken)).unwrap();
        let bork = |args: &[&str]| Command::new(env!("CARGO_BIN_EXE_bork")).args(args).arg(&file).output().unwrap();
        let checked = bork(&[]);
        for debug in [false, true] {
            let bin = dir.join(format!("{}-{debug}", case.name));
            let mut args = vec!["build", "-o", bin.to_str().unwrap()];
            args.extend(debug.then_some("-g"));
            let built = bork(&args);
            assert_eq!(checked.status.success(), built.status.success(), "{}: {}", case.name, String::from_utf8_lossy(&built.stderr));
            let Want::Exit(exit) = case.want else {
                assert!(!built.status.success() && checked.stderr == built.stderr, "{}: {}", case.name, String::from_utf8_lossy(&built.stderr));
                continue;
            };
            let mut command = Command::new(&bin);
            command.env_remove("BORK_ADAPTIVE_GC").env_remove("BORK_LEASE_AUDIT");
            if debug {
                command.env("BORK_LEASE_AUDIT", "1");
            }
            let out = command.output().unwrap();
            let stderr = String::from_utf8_lossy(&out.stderr);
            assert_eq!(out.status.code(), Some(exit), "{}, debug={debug}: {stderr}", case.name);
            if debug {
                let report = common::parse_audit_report(&stderr).unwrap_or_else(|e| panic!("{}: {e}\n{stderr}", case.name));
                assert_eq!(report["outstanding"], 0, "{}", case.name);
            }
            std::fs::remove_file(&bin).unwrap();
        }
    };
    let all = cases();
    std::thread::scope(|scope| all.chunks(all.len().div_ceil(4)).for_each(|part| drop(scope.spawn(|| part.iter().for_each(run)))));
    std::fs::remove_dir_all(&dir).unwrap();
}
