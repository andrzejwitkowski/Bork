//! Tests for typed `VerifyError` classification, `Diagnostic` conversion, mixed-error precedence,
//! and span location (#573 PR 3/5).

#[cfg(feature = "codegen")]
use std::path::Path;

use crate::mir::body::*;
use crate::mir::safepoint::{located_span, verify_program, verify_with_contracts, Rejected, ENV_LIFETIME_MSG};
use crate::mir::verify::{VerifyError, VerifyKind};
use crate::mir::Summaries;
use crate::span::Span;

const RETURN_LOCAL_ENV_SRC: &str = "\
class H { f: () -> i32 }\n\
fun mk(h: H): () -> i32 {\n\
    var i = 0\n\
    while (i < 2) {\n\
        val k = i\n\
        val t = H(move (k) { -> k })\n\
        h.f = t.f\n\
        i = i + 1\n\
    }\n\
    return h.f\n\
}\n\
fun main(): i32 {\n\
    val c = mk(H({ -> 0 }))\n\
    return c()\n\
}\n";

const GENERIC_RETURN_LOCAL_ENV_SRC: &str = "\
class H { f: () -> i32 }\n\
fun mk<T>(h: H, seed: T): () -> i32 {\n\
    var i = 0\n\
    while (i < 2) {\n\
        val k = i\n\
        val t = H(move (k) { -> k })\n\
        h.f = t.f\n\
        i = i + 1\n\
    }\n\
    return h.f\n\
}\n\
fun main(): i32 {\n\
    val c = mk(H({ -> 0 }), 1)\n\
    return c()\n\
}\n";

const VALID_CLOSURE_SRC: &str = "\
class H { f: () -> i32 }\n\
fun get(h: H): () -> i32 { return h.f }\n\
fun main(): i32 {\n\
    val k = 5\n\
    val h = H(move (k) { -> k })\n\
    val c = get(h)\n\
    return c()\n\
}\n";

fn build_mono_and_bodies(src: &str) -> (crate::frontend::CheckResult, crate::mono::Mono, Vec<Body>) {
    let mut checked = crate::frontend::check(src);
    assert!(checked.is_ok(), "{:?}", checked.diagnostics);
    let (hir, report) = (checked.hir.take().unwrap(), checked.report.take().unwrap());
    let mono = crate::mono::monomorphize(&hir, &mut checked.tcx, &report).expect("mono");
    let bodies = crate::mir::build::build_program(&mono, &checked.tcx).expect("mir build");
    (checked, mono, bodies)
}

fn line_of(src: &str, sp: Span) -> &str {
    let start = src[..sp.start].rfind('\n').map_or(0, |i| i + 1);
    let end = src[sp.end..].find('\n').map_or(src.len(), |i| sp.end + i);
    &src[start..end]
}

#[test]
fn env_lifetime_emits_diagnostic_without_internal_error_and_blocks_lowering() {
    for (label, src) in [("plain", RETURN_LOCAL_ENV_SRC), ("generic", GENERIC_RETURN_LOCAL_ENV_SRC)] {
        let (checked, mono, bodies) = build_mono_and_bodies(src);
        let rej = verify_program(bodies.clone(), &checked.tcx).err().expect("must reject local env return");
        assert!(rej.is_env_lifetime_only(), "{label}: expected EnvLifetime only, got {:?}", rej.errors);
        assert!(rej.errors.iter().all(|e| e.kind == VerifyKind::EnvLifetime));
        assert!(rej.errors[0].note.is_some(), "{label}: expected note");
        let sp = rej.span.expect("env lifetime rejection must carry a source span");
        assert!(sp.start < sp.end && sp.end <= src.len(), "{label}: span out of bounds: {sp:?}");
        assert!(line_of(src, sp).contains("h.f = t.f"), "{label}: unexpected line {:?} for {sp:?}", line_of(src, sp));

        #[cfg(feature = "codegen")]
        {
            crate::codegen::llvm::lower_calls_reset();
            let ctx = inkwell::context::Context::create();
            let diag = crate::codegen::llvm::emit_module_from(
                &ctx,
                &mono,
                &checked.tcx,
                Some((src, Path::new("repro.bork"))),
                bodies.into_iter().map(Ok).collect(),
            )
            .expect_err("emit_module_from must reject");
            assert_eq!(crate::codegen::llvm::lower_calls(), 0, "{label}: lowering must not start");
            assert_eq!(diag.message, ENV_LIFETIME_MSG, "{label}");
            assert!(!diag.message.contains("internal error"), "{label}: {diag:?}");
            assert_eq!(diag.span, Some(sp), "{label}");
            assert_eq!(diag.notes.len(), 1, "{label}: {diag:?}");
            assert!(!diag.notes[0].message.contains("internal error"), "{label}: {diag:?}");
        }
        #[cfg(not(feature = "codegen"))]
        let _ = mono;

        // `emit_mir_with_source` returns a normal Diagnostic instead of panicking on EnvLifetime-only rejections.
        let checked_emit = crate::frontend::check(src);
        let diags = crate::mir::emit::emit_mir_with_source(&checked_emit, Some(src)).err().expect("emit_mir must reject");
        assert_eq!(diags.len(), 1, "{label}: {diags:?}");
        assert_eq!(diags[0].message, ENV_LIFETIME_MSG, "{label}");
        assert!(!diags[0].message.contains("internal error"), "{label}: {diags:?}");
        assert_eq!(diags[0].span, Some(sp), "{label}");
        assert_eq!(diags[0].notes.len(), 1, "{label}: {diags:?}");

        #[cfg(feature = "codegen")]
        {
            // Non-debug `bork build` (`debug: false` with `SourceContext`) must validate spans identically to `-g`.
            let checked_rel = crate::frontend::check(src);
            let err_rel = crate::codegen::emit_ir_with_source(
                &checked_rel,
                crate::codegen::BuildOptions { debug: false, ..Default::default() },
                Some(crate::codegen::SourceContext { path: Path::new("repro.bork"), text: src }),
            )
            .err()
            .expect("non-debug build must reject");
            let crate::codegen::BuildError::Diagnostics(ds_rel) = err_rel else { panic!("expected Diagnostics") };
            assert_eq!(ds_rel.len(), 1, "{label}: {ds_rel:?}");
            assert_eq!(ds_rel[0].message, ENV_LIFETIME_MSG, "{label}");
            assert_eq!(ds_rel[0].span, Some(sp), "{label}");
            assert_eq!(ds_rel[0].notes.len(), 1, "{label}");

            // Passing a shorter `SourceContext` with `debug: false` proves `diag_source` is enforced even without `-g`.
            let checked_short = crate::frontend::check(src);
            let err_short = crate::codegen::emit_ir_with_source(
                &checked_short,
                crate::codegen::BuildOptions { debug: false, ..Default::default() },
                Some(crate::codegen::SourceContext { path: Path::new("repro.bork"), text: "x" }),
            )
            .err()
            .expect("short-source non-debug build must reject");
            let crate::codegen::BuildError::Diagnostics(ds_short) = err_short else { panic!("expected Diagnostics") };
            assert_eq!(ds_short[0].span, None, "{label}: non-debug build must drop out-of-bounds span: {ds_short:?}");
        }
    }

    // Multibyte UTF-8 source: `emit_mir_with_source` preserves exact byte span on char boundaries.
    let utf8_src = format!("// ąęćłńóśźż\n{RETURN_LOCAL_ENV_SRC}");
    let checked_utf8 = crate::frontend::check(&utf8_src);
    let diags_utf8 = crate::mir::emit::emit_mir_with_source(&checked_utf8, Some(&utf8_src)).err().expect("utf8 reject");
    let sp_utf8 = diags_utf8[0].span.expect("utf8 span");
    assert!(utf8_src.is_char_boundary(sp_utf8.start) && utf8_src.is_char_boundary(sp_utf8.end), "{sp_utf8:?}");
    assert!(line_of(&utf8_src, sp_utf8).contains("h.f = t.f"), "{:?}", line_of(&utf8_src, sp_utf8));
}

#[test]
fn lifted_closure_env_home_is_env_lifetime_while_invalid_home_local_stays_internal() {
    let src = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/closure_writes/two_homes.bork")).unwrap();
    let (checked, mono, mut bodies) = build_mono_and_bodies(&src);
    let target_body = bodies.iter_mut().find(|b| b.name == "main$closure4").expect("lifted closure");
    let (literal_arena, captured_name) = {
        let stmt = target_body
            .blocks
            .iter()
            .flat_map(|b| &b.stmts)
            .find(|s| matches!(&s.kind, StmtKind::Assign(_, Rvalue::Closure { captures, .. }) if !captures.is_empty()))
            .expect("closure literal with captures");
        let StmtKind::Assign(_, Rvalue::Closure { arena: ArenaTarget::Home(x), .. }) = &stmt.kind else {
            panic!("expected homed closure literal");
        };
        (*x, target_body.local(*x).and_then(|d| d.name.clone()).expect("captured var has user name"))
    };
    let mut env_bodies = bodies.clone();
    {
        let b = env_bodies.iter_mut().find(|b| b.name == "main$closure4").unwrap();
        let arena = b
            .blocks
            .iter_mut()
            .flat_map(|k| &mut k.stmts)
            .find_map(|s| match &mut s.kind {
                StmtKind::Assign(_, Rvalue::Closure { captures, arena, .. }) if !captures.is_empty() => Some(arena),
                _ => None,
            })
            .unwrap();
        *arena = ArenaTarget::Current;
    }
    let rej = verify_program(env_bodies.clone(), &checked.tcx).err().expect("must reject wrong env home");
    assert!(rej.is_env_lifetime_only(), "{:?}", rej.errors);
    let sp = rej.span.expect("env home rejection must have a span");
    assert!(sp.start < sp.end && sp.end <= src.len(), "{sp:?}");
    let note = rej.errors[0].note.as_deref().expect("note");
    assert!(note.contains(&format!("`{captured_name}`")), "note should use user name `{captured_name}`: {note}");
    assert!(!note.contains(&format!("_{}", literal_arena.0)), "note must not expose MIR id: {note}");
    let diag = rej.into_diagnostic(true, Some(&src));
    assert_eq!(diag.message, ENV_LIFETIME_MSG);
    assert!(!diag.message.contains("internal error"));
    assert_eq!(diag.span, Some(sp));

    // Structural `home(l)` error (where `l` is not captured by address/env) MUST remain Internal.
    let non_captured = {
        let b = bodies.iter().find(|b| b.name == "main$closure4").unwrap();
        (0..b.locals.len() as u32)
            .map(Local)
            .find(|&l| b.local(l).is_some_and(|d| d.kind == LocalKind::Temp))
            .expect("temp local")
    };
    let b = bodies.iter_mut().find(|b| b.name == "main$closure4").unwrap();
    let arena = b
        .blocks
        .iter_mut()
        .flat_map(|k| &mut k.stmts)
        .find_map(|s| match &mut s.kind {
            StmtKind::Assign(_, Rvalue::Closure { captures, arena, .. }) if !captures.is_empty() => Some(arena),
            _ => None,
        })
        .unwrap();
    *arena = ArenaTarget::Home(non_captured);
    let rej = verify_program(bodies.clone(), &checked.tcx).err().expect("invalid home(l) must reject");
    assert!(!rej.is_env_lifetime_only(), "structural home(l) must stay Internal: {:?}", rej.errors);
    assert!(rej.errors.iter().any(|e| e.kind == VerifyKind::Internal && e.message.contains("env home:")));
    let diag = rej.into_diagnostic(true, Some(&src));
    assert!(diag.message.contains("internal error: invalid MIR"), "{diag:?}");
    assert_eq!(diag.span, None);

    #[cfg(feature = "codegen")]
    {
        crate::codegen::llvm::lower_calls_reset();
        let ctx = inkwell::context::Context::create();
        let diag = crate::codegen::llvm::emit_module_from(
            &ctx,
            &mono,
            &checked.tcx,
            Some((&src, Path::new("two_homes.bork"))),
            bodies.into_iter().map(Ok).collect(),
        )
        .expect_err("emit_module_from must reject invalid home(l)");
        assert_eq!(crate::codegen::llvm::lower_calls(), 0);
        assert!(diag.message.contains("internal error: invalid MIR"), "{diag:?}");
    }
    #[cfg(not(feature = "codegen"))]
    let _ = mono;

    // Empty body is structural -> Internal.
    let empty = Body {
        name: "empty".into(),
        locals: Vec::new(),
        blocks: Vec::new(),
        regions: Vec::new(),
        abi: CallAbi::default(),
        ret: Local(0),
        classes: Default::default(),
        env_modes: Vec::new(),
        openings: Vec::new(),
    };
    let rej = verify_program(vec![empty], &checked.tcx).err().expect("empty body");
    assert!(!rej.is_env_lifetime_only());
    assert_eq!(rej.errors[0].kind, VerifyKind::Internal);
    assert!(rej.into_diagnostic(true, None).message.contains("internal error: invalid MIR"));
}

#[test]
fn certification_and_placement_errors_stay_internal_and_beat_env_lifetime() {
    let (checked, _mono, mut bodies) = build_mono_and_bodies(RETURN_LOCAL_ENV_SRC);
    // Strip a CollectionSafepoint from `mk`: now BOTH placement (Internal) and return local env (EnvLifetime) fail.
    let mk = bodies.iter_mut().find(|b| b.name == "mk").unwrap();
    let before = mk.blocks.iter().map(|b| b.stmts.len()).sum::<usize>();
    for blk in &mut mk.blocks {
        blk.stmts.retain(|s| s.kind != StmtKind::CollectionSafepoint);
    }
    assert!(mk.blocks.iter().map(|b| b.stmts.len()).sum::<usize>() < before, "must strip at least one safepoint");
    let rej = verify_program(bodies.clone(), &checked.tcx).err().expect("must reject");
    assert!(!rej.is_env_lifetime_only(), "placement Internal must beat EnvLifetime: {:?}", rej.errors);
    assert!(rej.errors.iter().any(|e| e.kind == VerifyKind::Internal));
    assert!(rej.errors.iter().any(|e| e.kind == VerifyKind::EnvLifetime));
    assert!(rej.into_diagnostic(true, Some(RETURN_LOCAL_ENV_SRC)).message.contains("internal error: invalid MIR"));

    // C5 failure combined with EnvLifetime must also stay Internal.
    let (checked2, _mono2, bodies2) = build_mono_and_bodies(RETURN_LOCAL_ENV_SRC);
    let mut forged = Summaries::of(&bodies2, &checked2.tcx);
    forged.forge_ret_in_sink("mk");
    let rej_c5 = verify_with_contracts(bodies2, &checked2.tcx, &forged, None).err().expect("forged ret_in_sink");
    assert!(!rej_c5.is_env_lifetime_only(), "C5 must stay Internal: {:?}", rej_c5.errors);
    assert!(rej_c5.errors.iter().any(|e| e.kind == VerifyKind::Internal && e.message.contains("(C5)")), "{:?}", rej_c5.errors);
    assert!(rej_c5.errors.iter().any(|e| e.kind == VerifyKind::EnvLifetime), "{:?}", rej_c5.errors);
    assert!(rej_c5.into_diagnostic(true, Some(RETURN_LOCAL_ENV_SRC)).message.contains("internal error: invalid MIR"));

    // Certifier C2 error must stay Internal even when injected via SolverFault.
    const LOOP_C2_SRC: &str = "\
class N { id: i32 }\n\
fun id(x: ArenaRef<N>): ArenaRef<N> { return x }\n\
fun main(): i32 {\n\
    var a: ArenaRef<N> = N(1)\n\
    var b: ArenaRef<N> = N(2)\n\
    var i = 0\n\
    while (i < 2) {\n\
        val t = a\n\
        a = id(b)\n\
        b = t\n\
        i = i + 1\n\
    }\n\
    return if val x = a { x.id } else { 0 }\n\
}\n";
    let (checked3, _mono3, bodies3) = build_mono_and_bodies(LOOP_C2_SRC);
    let _g = crate::mir::lease::c2_fault_guard();
    let rej_c2 = verify_program(bodies3, &checked3.tcx).err().expect("broken certificate must fail C2");
    assert!(!rej_c2.is_env_lifetime_only(), "C2 must stay Internal: {:?}", rej_c2.errors);
    assert_eq!(rej_c2.errors[0].kind, VerifyKind::Internal);
    assert!(rej_c2.errors[0].message.contains("(C2)"), "{:?}", rej_c2.errors);
    assert!(rej_c2.into_diagnostic(true, Some(LOOP_C2_SRC)).message.contains("internal error: invalid MIR"));
}

#[test]
fn mixed_errors_stay_internal_regardless_of_order_and_independent_of_text() {
    let sp = Span::new(0, 5);
    let env_weird_text = VerifyError::env_lifetime(Some(BlockId(0)), Some(0), "unrelated message text", "env note");
    let internal_env_like_text = VerifyError::internal(Some(BlockId(0)), Some(1), "env home: fake Conf: a closure environment from a local region is returned");

    // EnvLifetime with arbitrary text -> normal Diagnostic, no internal error.
    let only_env = Rejected { function: "f".into(), errors: vec![VerifyError { note: None, ..env_weird_text.clone() }], dump: String::new(), span: Some(sp) };
    assert!(only_env.is_env_lifetime_only());
    let d_env = only_env.into_diagnostic(true, Some("hello world"));
    assert_eq!(d_env.message, ENV_LIFETIME_MSG);
    assert!(!d_env.message.contains("internal error"));
    assert_eq!(d_env.span, Some(sp));
    assert!(d_env.notes.is_empty());

    // Internal with EnvLifetime-like wording -> Internal diagnostic.
    let only_int = Rejected { function: "f".into(), errors: vec![internal_env_like_text.clone()], dump: String::new(), span: Some(sp) };
    assert!(!only_int.is_env_lifetime_only());
    let d_int = only_int.into_diagnostic(true, Some("hello world"));
    assert!(d_int.message.contains("internal error: invalid MIR for `f`"), "{d_int:?}");
    assert_eq!(d_int.span, None);

    // Mixed in both orders -> ALWAYS Internal, and names the Internal error.
    for errors in [vec![internal_env_like_text.clone(), env_weird_text.clone()], vec![env_weird_text, internal_env_like_text]] {
        let rej = Rejected { function: "f".into(), errors, dump: String::new(), span: Some(sp) };
        assert!(!rej.is_env_lifetime_only());
        let d = rej.into_diagnostic(true, Some("hello world"));
        assert!(d.message.contains("internal error: invalid MIR for `f`"), "{d:?}");
        assert!(d.message.contains("env home: fake"), "must report Internal error, got {d:?}");
        assert_eq!(d.span, None);
    }

    // Empty error list defaults to Internal.
    let empty = Rejected { function: "f".into(), errors: Vec::new(), dump: String::new(), span: Some(sp) };
    assert!(!empty.is_env_lifetime_only());
    assert!(empty.into_diagnostic(true, Some("hello world")).message.contains("internal error: invalid MIR"));
}

#[test]
fn located_span_and_source_bounds_never_fabricate_or_leak_prelude_spans() {
    let stmt = |span: Span| Statement { span, node: None, kind: StmtKind::CollectionSafepoint, debug: None, region: RegionId(0) };
    let term = |span: Span| Some(Terminator { span, node: None, kind: TermKind::Return, region: RegionId(0) });
    let body = Body {
        name: "b".into(),
        locals: Vec::new(),
        blocks: vec![
            Block { stmts: vec![stmt(Span::default()), stmt(Span::new(10, 15)), stmt(Span::new(20, 25))], term: term(Span::new(30, 35)) },
            Block { stmts: vec![stmt(Span::default())], term: term(Span::new(40, 45)) },
            Block { stmts: vec![stmt(Span::new(50, 55))], term: term(Span::default()) },
            Block { stmts: vec![stmt(Span::default())], term: term(Span::default()) },
        ],
        regions: Vec::new(),
        abi: CallAbi::default(),
        ret: Local(0),
        classes: Default::default(),
        env_modes: Vec::new(),
        openings: Vec::new(),
    };
    assert_eq!(located_span(&body, Some(BlockId(0)), Some(1)), Some(Span::new(10, 15)));
    assert_eq!(located_span(&body, Some(BlockId(0)), Some(0)), Some(Span::new(10, 15)));
    assert_eq!(located_span(&body, Some(BlockId(1)), Some(0)), Some(Span::new(40, 45)));
    assert_eq!(located_span(&body, Some(BlockId(1)), None), Some(Span::new(40, 45)));
    assert_eq!(located_span(&body, Some(BlockId(2)), None), Some(Span::new(50, 55)));
    assert_eq!(located_span(&body, Some(BlockId(3)), Some(0)), None);
    assert_eq!(located_span(&body, Some(BlockId(3)), None), None);
    assert_eq!(located_span(&body, None, None), None);
    assert_eq!(located_span(&body, Some(BlockId(99)), Some(0)), None);
    assert_eq!(located_span(&body, Some(BlockId(0)), Some(99)), None);

    // Prelude or unmatched function body (`in_user_source = false`) never leaks a span or note span into user source.
    let (_, mono_u, _) = build_mono_and_bodies(VALID_CLOSURE_SRC);
    assert!(crate::mir::safepoint::in_user_source(&mono_u.hir.functions, "main"));
    assert!(!crate::mir::safepoint::in_user_source(&mono_u.hir.functions, "nonexistent_fn"));
    if let Some(pre) = mono_u.hir.functions.iter().find(|f| f.source.is_some()) {
        assert!(!crate::mir::safepoint::in_user_source(&mono_u.hir.functions, &pre.name));
    }
    let err = VerifyError::env_lifetime(Some(BlockId(0)), Some(0), "m", "n");
    let prelude_rej = Rejected { function: "Vec.push".into(), errors: vec![err.clone()], dump: String::new(), span: Some(Span::new(0, 4)) };
    let d_pre = prelude_rej.into_diagnostic(false, Some("fun main() {}"));
    assert_eq!(d_pre.span, None);
    assert_eq!(d_pre.notes[0].span, None);

    // Out-of-bounds, inverted, and non-char-boundary spans are dropped rather than pointing outside source.
    for bad in [Span::new(0, 999), Span::new(5, 5), Span::new(5, 2), Span::new(1, 3)] {
        let r = Rejected { function: "f".into(), errors: vec![err.clone()], dump: String::new(), span: Some(bad) };
        let d = r.into_diagnostic(true, Some("ąb"));
        assert_eq!(d.span, None, "bad span {bad:?} must not survive");
    }

    #[cfg(feature = "codegen")]
    {
        // Both `debug: false` and `debug: true` drop out-of-bounds spans identically when `diag_source` is given.
        let (checked, mono, mut bodies) = build_mono_and_bodies(RETURN_LOCAL_ENV_SRC);
        let mk = bodies.iter_mut().find(|b| b.name == "mk").unwrap();
        for blk in &mut mk.blocks {
            for s in &mut blk.stmts {
                s.span = Span::new(RETURN_LOCAL_ENV_SRC.len() + 10, RETURN_LOCAL_ENV_SRC.len() + 20);
            }
            if let Some(t) = &mut blk.term {
                t.span = Span::new(RETURN_LOCAL_ENV_SRC.len() + 10, RETURN_LOCAL_ENV_SRC.len() + 20);
            }
        }
        let ctx = inkwell::context::Context::create();
        let d_rel = crate::codegen::llvm::emit_module_from_with_diag_source(
            &ctx,
            &mono,
            &checked.tcx,
            None,
            Some(RETURN_LOCAL_ENV_SRC),
            bodies.clone().into_iter().map(Ok).collect(),
        )
        .err()
        .expect("non-debug must reject");
        let d_dbg = crate::codegen::llvm::emit_module_from_with_diag_source(
            &ctx,
            &mono,
            &checked.tcx,
            Some((RETURN_LOCAL_ENV_SRC, Path::new("repro.bork"))),
            Some(RETURN_LOCAL_ENV_SRC),
            bodies.into_iter().map(Ok).collect(),
        )
        .err()
        .expect("debug must reject");
        assert_eq!(d_rel.span, None, "non-debug must drop out-of-bounds span: {d_rel:?}");
        assert_eq!(d_dbg.span, None, "debug must drop out-of-bounds span: {d_dbg:?}");
        assert_eq!(d_rel.notes[0].span, None);
        assert_eq!(d_dbg.notes[0].span, None);
    }
}

#[test]
fn valid_program_still_passes_emit_mir_and_build() {
    let checked = crate::frontend::check(VALID_CLOSURE_SRC);
    let mir = crate::mir::emit::emit_mir(&checked).expect("emit_mir must accept valid program");
    assert!(mir.contains("fn main"));

    #[cfg(feature = "codegen")]
    {
        let (checked2, mono, bodies) = build_mono_and_bodies(VALID_CLOSURE_SRC);
        crate::codegen::llvm::lower_calls_reset();
        let ctx = inkwell::context::Context::create();
        crate::codegen::llvm::emit_module_from(
            &ctx,
            &mono,
            &checked2.tcx,
            Some((VALID_CLOSURE_SRC, Path::new("ok.bork"))),
            bodies.into_iter().map(Ok).collect(),
        )
        .expect("emit_module_from must accept valid program");
        assert!(crate::codegen::llvm::lower_calls() > 0);
    }
}

#[test]
fn verify_with_and_verify_executable_with_keep_env_lifetime_verdict() {
    let (checked, _mono, bodies) = build_mono_and_bodies(RETURN_LOCAL_ENV_SRC);
    let sums = Summaries::of(&bodies, &checked.tcx);
    let mk = bodies.iter().find(|b| b.name == "mk").unwrap();
    let v = crate::mir::verify::verify_with(mk, &checked.tcx, &sums);
    let vx = crate::mir::safepoint::verify_executable_with(mk, &checked.tcx, &sums);
    assert!(v.iter().any(|e| e.kind == VerifyKind::EnvLifetime), "verify_with must keep EnvLifetime: {v:?}");
    assert!(vx.iter().any(|e| e.kind == VerifyKind::EnvLifetime), "verify_executable_with must keep EnvLifetime: {vx:?}");
}

#[test]
fn cross_body_stale_c5_beats_later_env_lifetime() {
    let src = "\
class H { f: () -> i32 }\n\
fun good(): i32 { return 1 }\n\
fun mk(h: H): () -> i32 {\n\
    var i = 0\n\
    while (i < 2) {\n\
        val k = i\n\
        val t = H(move (k) { -> k })\n\
        h.f = t.f\n\
        i = i + 1\n\
    }\n\
    return h.f\n\
}\n\
fun main(): i32 {\n\
    val c = mk(H({ -> 0 }))\n\
    return good() + c()\n\
}\n";
    let (checked, _mono, mut bodies) = build_mono_and_bodies(src);
    // Ensure `good` (stale C5 = Internal) is visited before `mk` (EnvLifetime).
    let good_i = bodies.iter().position(|b| b.name == "good").unwrap();
    let mk_i = bodies.iter().position(|b| b.name == "mk").unwrap();
    bodies.swap(0, good_i);
    if mk_i == 0 {
        // swapped with good
    } else if mk_i == 1 {
    } else {
        let cur_mk = bodies.iter().position(|b| b.name == "mk").unwrap();
        bodies.swap(1, cur_mk);
    }
    let mut forged = Summaries::of(&bodies, &checked.tcx);
    forged.forge_ret_in_sink("good");
    let rej = verify_with_contracts(bodies, &checked.tcx, &forged, None).err().expect("must reject");
    assert!(!rej.is_env_lifetime_only(), "earlier stale C5 must beat later EnvLifetime: {:?}", rej.errors);
    assert_eq!(rej.function, "good", "must report earlier Internal C5 body: {rej:?}");
    assert!(rej.errors.iter().any(|e| e.kind == VerifyKind::Internal && e.message.contains("(C5)")), "{:?}", rej.errors);
}

#[test]
fn env_home_env_lifetime_does_not_hide_internal_errors_in_same_body() {
    let src = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/closure_writes/two_homes.bork")).unwrap();
    let (checked, _mono, mut bodies) = build_mono_and_bodies(&src);
    let b = bodies.iter_mut().find(|b| b.name == "main$closure4").unwrap();
    let arena = b
        .blocks
        .iter_mut()
        .flat_map(|k| &mut k.stmts)
        .find_map(|s| match &mut s.kind {
            StmtKind::Assign(_, Rvalue::Closure { captures, arena, .. }) if !captures.is_empty() => Some(arena),
            _ => None,
        })
        .unwrap();
    *arena = ArenaTarget::Current;
    // Also strip a CollectionSafepoint in the same body so placement (Internal) fires alongside env home (EnvLifetime).
    let before = b.blocks.iter().map(|k| k.stmts.len()).sum::<usize>();
    for blk in &mut b.blocks {
        blk.stmts.retain(|s| s.kind != StmtKind::CollectionSafepoint);
    }
    assert!(b.blocks.iter().map(|k| k.stmts.len()).sum::<usize>() < before, "must strip a safepoint");
    let rej = verify_program(bodies, &checked.tcx).err().expect("must reject");
    assert!(!rej.is_env_lifetime_only(), "Internal error in same body must beat env home EnvLifetime: {:?}", rej.errors);
    assert!(rej.errors.iter().any(|e| e.kind == VerifyKind::Internal), "{:?}", rej.errors);
    assert!(rej.errors.iter().any(|e| e.kind == VerifyKind::EnvLifetime), "{:?}", rej.errors);
}
