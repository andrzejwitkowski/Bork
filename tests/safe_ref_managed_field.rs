//! #463: `r?.field` where the field is `Ref<U>` / `ArenaRef<U>` (receiver `Ref<T>` / `ArenaRef<T>`). The result is the flat field
//! type; MIR clones the field, rehomes it into the sink and only then releases the observation.

use bork::frontend::check;
use bork::mir::build::build_function_results;
use bork::mir::print::print_body;
use std::process::Command;

const RECEIVERS: [&str; 2] = ["Ref", "ArenaRef"];
const FIELDS: [&str; 2] = ["Ref", "ArenaRef"];

/// One distinct value per combination, so a mix-up between matrix cells changes the answer.
fn expected(recv: &str, field: &str) -> i32 {
    match (recv, field) {
        ("Ref", "Ref") => 7,
        ("Ref", _) => 11,
        (_, "Ref") => 13,
        _ => 17,
    }
}

/// `get` returns the flat field type with no conversion: a wrong result type is a type error.
fn program(recv: &str, field: &str) -> String {
    let k = expected(recv, field);
    format!(
        "class Parent {{ id: i32 }}\nclass Holder {{ id: i32\n parent: {field}<Parent> }}\n\
         fun get(r: {recv}<Holder>): {field}<Parent> {{ return r?.parent }}\n\
         fun main(): i32 {{\n val h = Holder(1, Parent({k}))\n val r: {recv}<Holder> = h\n val p = get(r)\n \
         val v = if val q = p {{ q.id }} else {{ 0 }}\n println(v)\n return v\n}}\n"
    )
}

/// The observation is the last keeper of the `Holder`: `make()` returns its only handle, `get` consumes it, so the receiver
/// dies when the observation is released. The `Parent` is reachable only through `Holder.parent`, and is read after that
/// (with polling loops in between, so a collecting run would reclaim it if the result did not own it).
fn program_last_keeper(recv: &str, field: &str) -> String {
    let k = expected(recv, field);
    format!(
        "class Parent {{ id: i32 }}\nclass Holder {{ id: i32\n parent: {field}<Parent> }}\n\
         fun make(): {recv}<Holder> {{\n val h = Holder(1, Parent({k}))\n val r: {recv}<Holder> = h\n return r\n}}\n\
         fun get(r: {recv}<Holder>): {field}<Parent> {{ return r?.parent }}\n\
         fun main(): i32 {{\n val p = get(make())\n var i = 0\n while (i < 3) {{\n  i = i + 1\n }}\n \
         val v = if val q = p {{ q.id }} else {{ 0 }}\n println(v)\n return v\n}}\n"
    )
}

fn get_mir(source: &str) -> String {
    let mut result = check(source);
    assert!(result.is_ok(), "frontend rejected: {:?}\n{source}", result.diagnostics);
    let (hir, report) = (result.hir.take().unwrap(), result.report.take().unwrap());
    let mono = bork::mono::monomorphize_unchecked(&hir, &mut result.tcx, &report).unwrap();
    let bodies = build_function_results(&mono, &result.tcx).expect("MIR builds");
    let texts: Vec<String> = bodies.into_iter().map(|b| print_body(&b.expect("body builds"), &result.tcx)).collect();
    texts.into_iter().find(|t| t.starts_with("fn get ")).expect("fn get")
}

#[test]
fn mir_clones_then_rehomes_then_releases_the_observation() {
    for recv in RECEIVERS {
        for field in FIELDS {
            let mir = get_mir(&program(recv, field));
            let line = |needle: &str| mir.lines().position(|l| l.contains(needle)).unwrap_or_else(|| panic!("{recv}/{field}: no `{needle}`:\n{mir}"));
            let rehome = if field == "Ref" { "ref_rehome_adaptive owner=current" } else { "ref_rehome owner=current" };
            let (clone, rehomed, release) = (line("ref_clone"), line(rehome), line("observation_release"));
            assert!(clone < rehomed && rehomed < release, "{recv}/{field}: clone {clone}, rehome {rehomed}, release {release}:\n{mir}");
        }
    }
}

#[test]
fn cli_dump_arenas_succeeds() {
    let dir = std::path::PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("bork-safe-ref-managed-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    for recv in RECEIVERS {
        for field in FIELDS {
            let path = dir.join(format!("{recv}_{field}.bork"));
            std::fs::write(&path, program(recv, field)).unwrap();
            let out = Command::new(env!("CARGO_BIN_EXE_bork")).arg("--dump-arenas").arg(&path).output().unwrap();
            let (stdout, stderr) = (String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
            assert_eq!(out.status.code(), Some(0), "{recv}/{field}: {stderr}");
            assert!(!stderr.contains("panicked"), "{recv}/{field}: {stderr}");
            assert!(!stdout.contains("# semantic errors"), "{recv}/{field}:\n{stdout}");
        }
    }
}

/// Built and run with the collector off, tracing, and tracing + EAGER; each cell has its own exit code.
#[cfg(feature = "codegen")]
#[test]
fn built_programs_keep_the_field_after_the_observation() {
    let dir = std::path::PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("bork-safe-ref-managed-run-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    for (recv, field, shape, source) in RECEIVERS.iter().flat_map(|r| FIELDS.iter().flat_map(move |f| [(*r, *f, "live", program(r, f)), (*r, *f, "last_keeper", program_last_keeper(r, f))])) {
        {
            let (src, bin) = (dir.join(format!("{recv}_{field}_{shape}.bork")), dir.join(format!("{recv}_{field}_{shape}")));
            std::fs::write(&src, source).unwrap();
            let built = Command::new(env!("CARGO_BIN_EXE_bork")).arg("build").arg("-o").arg(&bin).arg(&src).output().unwrap();
            assert!(built.status.success(), "{recv}/{field}/{shape}: {}", String::from_utf8_lossy(&built.stderr));
            let want = expected(recv, field);
            for (gc, eager) in [(None, false), (Some("tracing"), false), (Some("tracing"), true)] {
                let mut run = Command::new(&bin);
                run.env_remove("BORK_ADAPTIVE_GC").env_remove("BORK_ADAPTIVE_GC_EAGER");
                if let Some(gc) = gc {
                    run.env("BORK_ADAPTIVE_GC", gc);
                }
                if eager {
                    run.env("BORK_ADAPTIVE_GC_EAGER", "1");
                }
                let out = run.output().unwrap();
                assert_eq!((out.status.code(), String::from_utf8_lossy(&out.stdout).into_owned()), (Some(want), format!("{want}\n")), "{recv}/{field} {shape} gc={gc:?} eager={eager}: {}", String::from_utf8_lossy(&out.stderr));
            }
        }
    }
}
