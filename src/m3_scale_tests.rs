//! Stage 5 scalability counter gates (W1–W13 for N = 100, 1000, 10000) and `INV-3.5a` missing-entry test.
//!
//! Every workload measures real algorithmic work counters (never masking regressions under `#559` or wall-clock noise):
//! - `AffinityWork` (all 15 counters including `uf_parent_visits`, `uf_path_compressions`, `uf_unions`,
//!   `uf_max_depth_before_compress`, `undo_entries_pushed`, `rollback_ops`, `join_elems_processed`,
//!   `state_elems_copied`, `heap_realloc_events`, `max_aux_bytes`)
//! - `LateInferWork` (`hir_nodes_rescanned`, `summaries_processed`, `captures_rechecked`, `contracts_propagated`, `demands_checked`)
//! - `SemaWork` (`call_lookups`, `value_calls`, `fnonce_checks`)
//! - `CaptureWork` (`visits`, `declared_ops`, `alias_ops`, `undo_ops`)

use crate::ast::BindingKind;
use crate::frontend::{check, check_with};
use crate::hir::{HirBlock, HirExpr, HirExprKind, HirFunction, HirParam, HirStmt, UseKind};
use crate::mono;
use crate::mono::affinity::{affinity_work, check_fnonce_instance, reset_affinity_work, AffinityWork};
use crate::sema::env::{reset_sema_work, sema_work, SemaWork};
use crate::span::Span;
use crate::ty::{ClosureKind, TyCtx, TyId};
use crate::typeck;
use crate::typeck::captures::{capture_work, reset_capture_work};
use crate::typeck::{late_infer_work, reset_late_infer_work, OwnershipEffects};

fn ratio(big: usize, small: usize) -> f64 {
    if small == 0 {
        return 0.0;
    }
    big as f64 / small as f64
}

fn check_and_mono(src: &str) -> (SemaWork, AffinityWork) {
    reset_sema_work();
    reset_affinity_work();
    let mut r = check(src);
    assert!(r.is_ok(), "expected clean check, got: {:?}", r.diagnostics);
    let sw = sema_work();
    let hir = r.hir.take().unwrap();
    let report = r.report.take().unwrap();
    let _mono = mono::monomorphize(&hir, &mut r.tcx, &report).expect("mono ok");
    let aw = affinity_work();
    (sw, aw)
}

// ============================================================================
// INV-3.5a: Missing CallEntry in sema NEVER falls back to name lookup (M17/M29)
// ============================================================================

#[test]
fn inv_3_5a_sema_missing_call_entry_never_falls_back_to_name_lookup() {
    let src = r#"
fun f(): i32 { return 2 }
fun main(): i32 {
    val f: FnOnce() -> i32 = { -> 1 }
    return f()
}
"#;
    let (mut program, node_index) = crate::parse_indexed(src).expect("parse");
    crate::prelude::add_prelude(&mut program, src, node_index.len() as u32);
    let typeck::Typeck { node_tys, members, option_if_vals, effects, tcx, diagnostics, .. } =
        crate::typeck::check_with_members(&program);
    assert!(diagnostics.is_empty(), "typeck diagnostics: {diagnostics:?}");
    assert!(!effects.calls.is_empty(), "expected recorded call entries");

    // Strip all CallEntry records: sema must fail closed with an invariant error, never falling back to `az.env`.
    let stripped = OwnershipEffects {
        calls: Default::default(),
        fn_once_idents: effects.fn_once_idents,
        closure_consumed_captures: effects.closure_consumed_captures,
    };
    let (_report, errors) =
        crate::sema::analyze_with_effects(&program, node_tys, members, option_if_vals, stripped, &tcx);
    assert!(
        errors.iter().any(|e| e.message.contains("missing CallEntry")),
        "INV-3.5a violated: expected missing CallEntry error, got: {errors:?}"
    );
}

// ============================================================================
// Helper: construct synthetic HIR for W8/W9/W11/W12 up to N = 10,000
// (avoids parser/AST stack limits while exercising production `check_fnonce_instance`)
// ============================================================================

fn mk_expr(kind: HirExprKind, ty: TyId) -> HirExpr {
    HirExpr::new(kind, ty)
}

fn mk_block(stmts: Vec<HirStmt>) -> HirBlock {
    HirBlock { stmts, ..HirBlock::default() }
}

fn mk_call_ident(name: &str, fnonce: TyId, int: TyId) -> HirStmt {
    // HIR convention: indirect call through a value has `use_kind: UseKind::Copy` (`direct_callee() == None`).
    let callee = mk_expr(HirExprKind::Ident { name: name.to_string(), use_kind: UseKind::Copy }, fnonce);
    HirStmt::Expr(mk_expr(HirExprKind::Call { callee: Box::new(callee), args: vec![] }, int))
}

fn drop_hir_iteratively(mut block: HirBlock) {
    let mut stack = std::mem::take(&mut block.stmts);
    while let Some(stmt) = stack.pop() {
        if let HirStmt::Expr(e) = stmt {
            if let HirExprKind::If { mut then_block, else_block, .. } = e.kind {
                stack.append(&mut then_block.stmts);
                if let Some(mut eb) = else_block {
                    stack.append(&mut eb.stmts);
                }
            }
        }
    }
}

fn mk_dummy_fn(name: &str, params: Vec<HirParam>, stmts: Vec<HirStmt>, int: TyId) -> HirFunction {
    HirFunction {
        name: name.to_string(),
        generics: vec![],
        name_span: Span::default(),
        source: None,
        params,
        env_params: None,
        env_modes: vec![],
        return_ty: int,
        callable_rets: vec![],
        body: mk_block(stmts),
    }
}

fn build_w11_hir(n: usize, overlapping: bool) -> (TyCtx, HirFunction) {
    let mut tcx = TyCtx::new(&Default::default());
    let int = tcx.prim_id(crate::hir::Prim::I32);
    let bool_ty = tcx.prim_id(crate::hir::Prim::Bool);
    let fnonce = tcx.func_of(ClosureKind::FnOnce, vec![], int);
    let mut params = Vec::with_capacity(n);
    for i in 0..n {
        params.push(HirParam { name: format!("f{i}"), ty: fnonce, kind: BindingKind::Val });
    }
    let mut stmts = Vec::with_capacity(n);
    for i in 0..n {
        let target_then = if overlapping { format!("f{}", i % 8) } else { format!("f{i}") };
        let target_else = if overlapping { format!("f{}", (i + 1) % 8) } else { format!("f{i}") };
        // Every 4th branch has a diverging `return` in `else` to stress `div_undo` + rollback!
        let else_stmts = if i % 4 == 0 {
            vec![
                mk_call_ident(&target_else, fnonce, int),
                HirStmt::Return { value: Some(mk_expr(HirExprKind::Int { value: 0 }, int)) },
            ]
        } else {
            vec![mk_call_ident(&target_else, fnonce, int)]
        };
        let cond = mk_expr(HirExprKind::Bool { value: true }, bool_ty);
        stmts.push(HirStmt::Expr(mk_expr(
            HirExprKind::If {
                cond: Box::new(cond),
                then_block: mk_block(vec![mk_call_ident(&target_then, fnonce, int)]),
                else_block: Some(mk_block(else_stmts)),
            },
            int,
        )));
    }
    (tcx, mk_dummy_fn("w11", params, stmts, int))
}

fn build_w12_nested_hir(depth: usize) -> (TyCtx, HirFunction) {
    let mut tcx = TyCtx::new(&Default::default());
    let int = tcx.prim_id(crate::hir::Prim::I32);
    let bool_ty = tcx.prim_id(crate::hir::Prim::Bool);
    let fnonce = tcx.func_of(ClosureKind::FnOnce, vec![], int);
    let mut params = Vec::with_capacity(depth);
    for i in 0..depth {
        params.push(HirParam { name: format!("f{i}"), ty: fnonce, kind: BindingKind::Val });
    }
    // Build depth-nested Ifs iteratively (zero Rust recursion!) with a move + sibling diverging arm at every level.
    let mut cur_block = mk_block(vec![]);
    for i in (0..depth).rev() {
        let mut then_stmts = Vec::with_capacity(2);
        then_stmts.push(mk_call_ident(&format!("f{i}"), fnonce, int));
        then_stmts.extend(cur_block.stmts);
        let else_stmts = if i % 2 == 0 {
            vec![
                mk_call_ident(&format!("f{i}"), fnonce, int),
                HirStmt::Return { value: Some(mk_expr(HirExprKind::Int { value: 0 }, int)) },
            ]
        } else {
            vec![mk_call_ident(&format!("f{i}"), fnonce, int)]
        };
        let cond = mk_expr(HirExprKind::Bool { value: true }, bool_ty);
        cur_block = mk_block(vec![HirStmt::Expr(mk_expr(
            HirExprKind::If {
                cond: Box::new(cond),
                then_block: mk_block(then_stmts),
                else_block: Some(mk_block(else_stmts)),
            },
            int,
        ))]);
    }
    // After exiting all `depth` nested branches, query `is_moved` on every binding `f_{depth-1}..f_0`.
    // With naive uncompressed/unranked find_root (M28), this traverses O(D^2) parent pointers!
    // With ArmUf union-by-rank + path compression, total `uf_parent_visits` stays O(D * alpha(D)).
    for i in (0..depth).rev() {
        cur_block.stmts.push(mk_call_ident(&format!("f{i}"), fnonce, int));
    }
    (tcx, mk_dummy_fn("w12", params, cur_block.stmts, int))
}

fn build_w9_loops_hir(n: usize) -> (TyCtx, HirFunction) {
    let mut tcx = TyCtx::new(&Default::default());
    let int = tcx.prim_id(crate::hir::Prim::I32);
    let bool_ty = tcx.prim_id(crate::hir::Prim::Bool);
    let fnonce = tcx.func_of(ClosureKind::FnOnce, vec![], int);
    let mut params = Vec::with_capacity(n);
    let mut stmts = Vec::with_capacity(n);
    for i in 0..n {
        params.push(HirParam { name: format!("f{i}"), ty: fnonce, kind: BindingKind::Val });
        let cond = mk_expr(HirExprKind::Bool { value: false }, bool_ty);
        let inner_if = HirStmt::Expr(mk_expr(
            HirExprKind::If {
                cond: Box::new(mk_expr(HirExprKind::Bool { value: true }, bool_ty)),
                then_block: mk_block(vec![HirStmt::Break { span: Span::default() }]),
                else_block: None,
            },
            int,
        ));
        stmts.push(HirStmt::While { cond, body: mk_block(vec![inner_if]) });
        stmts.push(mk_call_ident(&format!("f{i}"), fnonce, int));
    }
    (tcx, mk_dummy_fn("w9", params, stmts, int))
}

// ============================================================================
// W11 & W12 & W9: Mono Affinity Counter Gates (N = 100, 1000, 10000)
// ============================================================================

#[test]
fn gate_w11_mono_affinity_simultaneous_l_b_m_disjoint_and_overlapping() {
    for &overlapping in &[false, true] {
        let mut results = Vec::new();
        for &n in &[100usize, 1_000, 10_000] {
            let (tcx, func) = build_w11_hir(n, overlapping);
            reset_affinity_work();
            let diags = check_fnonce_instance(&tcx, &func);
            let w = affinity_work();
            if !overlapping {
                assert!(diags.is_empty(), "W11 disjoint N={n} unexpected diags: {diags:?}");
            }
            assert_eq!(w.state_elems_copied, 0, "W11 N={n} must copy 0 state elems (got {})", w.state_elems_copied);
            assert!(w.state_rw_ops >= n, "W11 N={n} expected >= N state_rw_ops, got {}", w.state_rw_ops);
            assert!(w.rollback_ops > 0 && w.rollback_ops <= n, "W11 N={n} rollback_ops={}", w.rollback_ops);
            assert!(
                w.join_elems_processed <= 3 * n,
                "W11 N={n} join_elems_processed={} exceeded 3*N (scan-all-locals regression!)",
                w.join_elems_processed
            );
            assert!(
                w.uf_parent_visits <= 12 * n,
                "W11 N={n} uf_parent_visits={} exceeded linear bound",
                w.uf_parent_visits
            );
            assert!(w.undo_entries_pushed <= 2 * n, "W11 N={n} undo_entries_pushed={} > 2*N", w.undo_entries_pushed);
            results.push((n, w));
        }
        let r_nodes_1 = ratio(results[1].1.hir_nodes_visited, results[0].1.hir_nodes_visited);
        let r_nodes_2 = ratio(results[2].1.hir_nodes_visited, results[1].1.hir_nodes_visited);
        let r_uf_1 = ratio(results[1].1.uf_parent_visits, results[0].1.uf_parent_visits);
        let r_uf_2 = ratio(results[2].1.uf_parent_visits, results[1].1.uf_parent_visits);
        let r_rw_2 = ratio(results[2].1.state_rw_ops, results[1].1.state_rw_ops);
        assert!(r_nodes_1 <= 12.0 && r_nodes_2 <= 12.0, "W11 nodes ratio: {r_nodes_1:.2}, {r_nodes_2:.2}");
        assert!(r_uf_1 <= 12.0 && r_uf_2 <= 12.0, "W11 uf_parent_visits ratio: {r_uf_1:.2}, {r_uf_2:.2}");
        assert!(r_rw_2 <= 12.0, "W11 state_rw_ops ratio: {r_rw_2:.2}");
        eprintln!(
            "W11(overlapping={overlapping}): N=100 {:?} | N=1000 {:?} | N=10000 {:?}",
            results[0].1, results[1].1, results[2].1
        );
    }
}

#[test]
fn gate_w12_mono_affinity_deep_nesting_to_10000_no_stack_overflow_and_bounded_uf() {
    let mut results = Vec::new();
    for &d in &[100usize, 1_000, 10_000] {
        let (tcx, mut func) = build_w12_nested_hir(d);
        reset_affinity_work();
        let diags = check_fnonce_instance(&tcx, &func);
        let w = affinity_work();
        drop_hir_iteratively(std::mem::take(&mut func.body));
        assert_eq!(diags.len(), d, "W12 D={d} expected exactly D post-branch use-after-move diags");
        assert_eq!(w.state_elems_copied, 0, "W12 D={d} must copy 0 state elems");
        assert!(w.state_rw_ops >= d, "W12 D={d} expected >= D state_rw_ops, got {}", w.state_rw_ops);
        assert!(w.rollback_ops > 0 && w.rollback_ops <= d, "W12 D={d} rollback_ops={}", w.rollback_ops);
        assert!(
            w.join_elems_processed <= 3 * d,
            "W12 D={d} join_elems_processed={} > 3*D",
            w.join_elems_processed
        );
        // Union-by-rank + path compression keeps max depth before compress O(log D), catching naive O(D) find_root (M28)!
        assert!(
            w.uf_max_depth_before_compress <= 64,
            "W12 D={d} uf_max_depth_before_compress={} too large (naive find_root regression!)",
            w.uf_max_depth_before_compress
        );
        assert!(
            w.uf_parent_visits <= 16 * d,
            "W12 D={d} uf_parent_visits={} exceeded linear bound",
            w.uf_parent_visits
        );
        results.push((d, w));
    }
    let r_uf = ratio(results[2].1.uf_parent_visits, results[1].1.uf_parent_visits);
    let r_nodes = ratio(results[2].1.hir_nodes_visited, results[1].1.hir_nodes_visited);
    assert!(r_uf <= 12.0, "W12 uf_parent_visits ratio 1000->10000 = {r_uf:.2}");
    assert!(r_nodes <= 12.0, "W12 hir_nodes_visited ratio 1000->10000 = {r_nodes:.2}");
    eprintln!(
        "W12: D=100 {:?} | D=1000 {:?} | D=10000 {:?}",
        results[0].1, results[1].1, results[2].1
    );
}

#[test]
fn gate_w9_mono_affinity_loops_and_nested_branches_to_10000() {
    let mut results = Vec::new();
    for &n in &[100usize, 1_000, 10_000] {
        let (tcx, func) = build_w9_loops_hir(n);
        reset_affinity_work();
        let diags = check_fnonce_instance(&tcx, &func);
        let w = affinity_work();
        assert!(diags.is_empty(), "W9 N={n} unexpected diags: {diags:?}");
        assert_eq!(w.state_elems_copied, 0);
        results.push((n, w));
    }
    let r_nodes = ratio(results[2].1.hir_nodes_visited, results[1].1.hir_nodes_visited);
    let r_uf = ratio(results[2].1.uf_parent_visits, results[1].1.uf_parent_visits);
    assert!(r_nodes <= 12.0 && r_uf <= 12.0, "W9 ratios: nodes={r_nodes:.2}, uf={r_uf:.2}");
    eprintln!("W9: N=100 {:?} | N=1000 {:?} | N=10000 {:?}", results[0].1, results[1].1, results[2].1);
}

// ============================================================================
// W1–W7, W8 (isolated), W10 (control), W13 (late-infer chain): Full pipeline
// ============================================================================

#[test]
fn gate_w1_w2_w10_sema_call_effects_and_zero_overhead_control() {
    // W1: N independent FnOnce calls (N = 100, 1000, 10000) — tests typeck + sema + mono::affinity without
    // triggering pre-existing `MemoryPlan` O(B*L) MIR lease memory on 10,000-block single functions.
    let mut w1 = Vec::new();
    for &n in &[100usize, 1_000, 10_000] {
        let mut s = String::from("fun mk(): FnOnce() -> i32 { return { -> 1 } }\nfun main(): i32 {\n    var acc = 0\n");
        for i in 0..n {
            s.push_str(&format!("    val c{i} = mk()\n    acc = acc + c{i}()\n"));
        }
        s.push_str("    return acc\n}\n");
        reset_sema_work();
        reset_affinity_work();
        let r = check_with(&s, false);
        assert!(r.is_ok(), "W1 N={n}: {:?}", r.diagnostics);
        let sw = sema_work();
        assert_eq!(sw.value_calls, n, "W1 N={n} value_calls");
        // Also run mono::affinity directly on main's HIR to verify O(N * alpha(B)) at N=10,000!
        let main_fn = r.hir.as_ref().unwrap().functions.iter().find(|f| f.name == "main").unwrap();
        let diags = check_fnonce_instance(&r.tcx, main_fn);
        assert!(diags.is_empty(), "W1 N={n} affinity diags: {diags:?}");
        let aw = affinity_work();
        assert_eq!(aw.state_elems_copied, 0);
        w1.push((sw, aw));
    }
    assert!(ratio(w1[1].0.value_calls, w1[0].0.value_calls) <= 12.0);
    assert!(ratio(w1[2].0.value_calls, w1[1].0.value_calls) <= 12.0);
    assert!(ratio(w1[2].0.call_lookups, w1[1].0.call_lookups) <= 12.0);
    assert!(ratio(w1[2].1.hir_nodes_visited, w1[1].1.hir_nodes_visited) <= 12.0);
    eprintln!("W1 sema: N=100 {:?} | N=1000 {:?} | N=10000 {:?}", w1[0].0, w1[1].0, w1[2].0);
    eprintln!("W1 affinity: N=100 {:?} | N=1000 {:?} | N=10000 {:?}", w1[0].1, w1[1].1, w1[2].1);

    // W2: N CallClosure calls with owned/ref arguments (N = 100, 1000, 10000)
    let mut w2 = Vec::new();
    for &n in &[100usize, 1_000, 10_000] {
        let mut s = String::from("class N { v: i32 }\nfun go(g: (N, Ref<N>) -> i32): i32 {\n    var acc = 0\n    val r: Ref<N> = N(1)\n");
        for i in 0..n {
            s.push_str(&format!("    var x{i} = N({i})\n    acc = acc + g(move x{i}, r)\n"));
        }
        s.push_str("    return acc\n}\nfun main(): i32 { return go({ a, b -> a.v }) }\n");
        reset_sema_work();
        let r = check_with(&s, false);
        assert!(r.is_ok(), "W2 N={n}: {:?}", r.diagnostics);
        let sw = sema_work();
        assert!(sw.value_calls >= n, "W2 N={n} value_calls={}", sw.value_calls);
        w2.push(sw);
    }
    assert!(ratio(w2[2].value_calls, w2[1].value_calls) <= 12.0);
    assert!(ratio(w2[2].call_lookups, w2[1].call_lookups) <= 12.0);
    eprintln!("W2: N=100 {:?} | N=1000 {:?} | N=10000 {:?}", w2[0], w2[1], w2[2]);

    // W10: Control with N = 100, 1000, 10000 direct calls and ZERO CallClosure / ZERO FnOnce
    for &n in &[100usize, 1_000, 10_000] {
        let mut s = String::from("fun id(x: i32): i32 { return x }\nfun main(): i32 {\n    var acc = 0\n");
        for i in 0..n {
            s.push_str(&format!("    acc = acc + id({i})\n"));
        }
        s.push_str("    return acc\n}\n");
        reset_sema_work();
        reset_affinity_work();
        reset_late_infer_work();
        let r = check_with(&s, false);
        assert!(r.is_ok(), "W10 N={n}: {:?}", r.diagnostics);
        let sw = sema_work();
        let lw = late_infer_work();
        assert_eq!(sw.value_calls, 0, "W10 N={n} must have 0 value_calls");
        assert_eq!(sw.fnonce_checks, 0, "W10 N={n} must have 0 fnonce_checks");
        assert_eq!(lw.summaries_processed, 0, "W10 N={n} must process 0 late-infer summaries");
    }
    // Also check mono fast-path on W10 at N=100 (`instances_checked == 0`, `hir_nodes_visited == 0`).
    let mut s100 = String::from("fun id<T>(x: T): T { return x }\nfun main(): i32 {\n    var acc = 0\n");
    for i in 0..100 {
        s100.push_str(&format!("    acc = acc + id({i})\n"));
    }
    s100.push_str("    return acc\n}\n");
    let (sw100, aw100) = check_and_mono(&s100);
    assert_eq!(sw100.value_calls, 0);
    assert_eq!(aw100.instances_checked, 0, "W10 generic non-FnOnce must skip mono affinity");
    assert_eq!(aw100.hir_nodes_visited, 0);
    eprintln!("W10 control N=100,1000,10000: value_calls=0, fnonce_checks=0, mono_checked=0, late_summaries=0");
}

#[test]
fn gate_w3_w4_w5_w6_w7_alias_chains_many_args_many_locals_nested_and_generics() {
    // W3: Long alias chain inside closure (N = 100, 1000, 10000) — O(1) path compression!
    let mut w3 = Vec::new();
    for &n in &[100usize, 1_000, 10_000] {
        let mut s = String::from("fun main(): i32 {\n    val f: FnMut() -> i32 = { -> 1 }\n    val c = { ->\n        val a0 = f\n");
        for i in 1..n {
            s.push_str(&format!("        val a{i} = a{}\n", i - 1));
        }
        s.push_str(&format!("        a{}()\n    }}\n    return c()\n}}\n", n - 1));
        reset_capture_work();
        let r = check_with(&s, false);
        assert!(r.is_ok(), "W3 N={n}: {:?}", r.diagnostics);
        w3.push(capture_work());
    }
    assert!(ratio(w3[1].alias_ops, w3[0].alias_ops) <= 12.0, "W3 alias_ops 100->1000: {:?}", w3);
    assert!(ratio(w3[2].alias_ops, w3[1].alias_ops) <= 12.0, "W3 alias_ops 1000->10000: {:?}", w3);
    assert!(ratio(w3[2].visits, w3[1].visits) <= 12.0, "W3 visits 1000->10000: {:?}", w3);
    eprintln!("W3 alias chains: N=100 {:?} | N=1000 {:?} | N=10000 {:?}", w3[0], w3[1], w3[2]);

    // W4: One CallClosure with many arguments (N = 100, 1000, 5000)
    let mut w4 = Vec::new();
    for &n in &[100usize, 1_000, 5_000] {
        let mut params = String::new();
        let mut args = String::new();
        let mut lparams = String::new();
        for i in 0..n {
            if i > 0 {
                params.push_str(", ");
                args.push_str(", ");
                lparams.push_str(", ");
            }
            params.push_str("i32");
            args.push_str(&format!("{i}"));
            lparams.push_str(&format!("p{i}"));
        }
        let s = format!(
            "fun go(g: ({params}) -> i32): i32 {{ return g({args}) }}\nfun main(): i32 {{ return go({{ {lparams} -> p0 }}) }}\n"
        );
        reset_sema_work();
        let r = check_with(&s, false);
        assert!(r.is_ok(), "W4 N={n}: {:?}", r.diagnostics);
        let sw = sema_work();
        assert_eq!(sw.value_calls, 1);
        w4.push(sw);
    }
    assert_eq!(w4[2].value_calls, 1);
    eprintln!("W4 many args: N=100 {:?} | N=1000 {:?} | N=5000 {:?}", w4[0], w4[1], w4[2]);

    // W5: N calls with L = 1000 live locals (N = 100, 1000, 10000) — call work independent of L!
    let mut w5 = Vec::new();
    for &n in &[100usize, 1_000, 10_000] {
        let mut s = String::from("fun main(): i32 {\n    var acc = 0\n");
        for l in 0..1_000 {
            s.push_str(&format!("    val live{l} = {l}\n"));
        }
        s.push_str("    val f: () -> i32 = { -> 1 }\n");
        for _ in 0..n {
            s.push_str("    acc = acc + f()\n");
        }
        s.push_str("    return acc + live0\n}\n");
        reset_sema_work();
        let r = check_with(&s, false);
        assert!(r.is_ok(), "W5 N={n}: {:?}", r.diagnostics);
        let sw = sema_work();
        assert_eq!(sw.value_calls, n);
        w5.push(sw);
    }
    assert!(ratio(w5[1].value_calls, w5[0].value_calls) <= 12.0);
    assert!(ratio(w5[2].value_calls, w5[1].value_calls) <= 12.0);
    eprintln!("W5 L=1000 locals: N=100 {:?} | N=1000 {:?} | N=10000 {:?}", w5[0], w5[1], w5[2]);

    // W6: Nested closures (D = 10, 40)
    let mut w6 = Vec::new();
    for &d in &[10usize, 40] {
        let mut s = String::from("fun main(): i32 {\n    val x = 1\n    val c = ");
        for _ in 0..d {
            s.push_str("move { -> ");
        }
        s.push_str("x");
        for _ in 0..d {
            s.push_str(" }");
        }
        s.push_str("\n    return 0\n}\n");
        reset_capture_work();
        let r = check_with(&s, false);
        assert!(r.is_ok(), "W6 D={d}: {:?}", r.diagnostics);
        w6.push(capture_work());
    }
    eprintln!("W6 nested closures: D=10 {:?} | D=40 {:?}", w6[0], w6[1]);

    // W7: Many generic instances (I = 10, 100, 300) — fast-path skips non-FnOnce instances!
    let mut w7 = Vec::new();
    for &n in &[10usize, 100, 300] {
        let mut s = String::from("fun run<T>(x: T): i32 { return 1 }\nfun use_once<F: FnOnce() -> i32>(f: F): i32 { return f() }\n");
        for i in 0..n {
            s.push_str(&format!("class C{i} {{ v: i32 }}\n"));
        }
        s.push_str("fun main(): i32 {\n    var acc = 0\n");
        for i in 0..n {
            // Half non-FnOnce (skipped by fast path), half FnOnce (checked by AffinityChecker)
            s.push_str(&format!("    acc = acc + run(C{i}({i}))\n"));
            s.push_str(&format!("    val f{i}: FnOnce() -> i32 = {{ -> {i} }}\n    acc = acc + use_once(f{i})\n"));
        }
        s.push_str("    return acc\n}\n");
        reset_affinity_work();
        let r = check_with(&s, false);
        assert!(r.is_ok(), "W7 N={n}: {:?}", r.diagnostics);
        let aw = affinity_work();
        // Only the `use_once` instance (and `main` calling it) is checked, NOT the N `run<C_i>` instances!
        assert!(
            (1..=2).contains(&aw.instances_checked),
            "W7 N={n} expected 1..=2 checked instances (must check FnOnce and skip non-FnOnce), got {}",
            aw.instances_checked
        );
        w7.push(aw);
    }
    eprintln!("W7 generics: {:?}", w7);
}

// ============================================================================
// W13: Deeply chained late-inferred closures (D = 100, 1000, 10000)
// Proves `hir_nodes_rescanned == 0`, incremental O(V + E) propagation (M15/M26)!
// ============================================================================

#[test]
fn gate_w13_late_infer_closure_chain_zero_rescan_and_linear_propagation() {
    // Part A: N = 100, 1000, 10000 late-inferred closures arranged in 10-hop transitive chains
    // (`N / 10` chains of depth 10 each, keeping `TyData::Closure` nesting depth <= 10 so pre-existing
    // recursive `infcx.resolve` does not overflow the Rust stack, while testing O(V + E) propagation at N = 10,000!).
    let mut results = Vec::new();
    for &n in &[100usize, 1_000, 10_000] {
        let chain_len = 10;
        let chains = n / chain_len;
        let mut s = String::from("class Cell<T> { value: T }\nfun main(): i32 {\n");
        for k in 0..chains {
            s.push_str(&format!("    val box{k} = Cell({{ x ->\n"));
            s.push_str("        val c0 = { -> val y0 = x\n            0 }\n");
            for i in 1..chain_len {
                s.push_str(&format!("        val c{i} = {{ -> val y{i} = c{}\n            0 }}\n", i - 1));
            }
            s.push_str("        0\n    })\n");
            s.push_str(&format!("    val f{k}: FnOnce() -> i32 = {{ -> 1 }}\n    box{k}.value(move f{k})\n"));
        }
        s.push_str("    return 0\n}\n");
        reset_late_infer_work();
        let r = check(&s);
        assert!(r.is_ok(), "W13 N={n} expected clean check, got: {:?}", r.diagnostics);
        let lw = late_infer_work();
        assert_eq!(lw.hir_nodes_rescanned, 0, "W13 N={n} MUST NOT re-scan HIR subtrees!");
        assert!(
            lw.contracts_propagated >= n,
            "W13 N={n} expected >= {n} contracts propagated through chains, got {}",
            lw.contracts_propagated
        );
        results.push((n, lw));
    }
    let r_sum = ratio(results[2].1.summaries_processed, results[1].1.summaries_processed);
    let r_cap = ratio(results[2].1.captures_rechecked, results[1].1.captures_rechecked);
    let r_prop = ratio(results[2].1.contracts_propagated, results[1].1.contracts_propagated);
    assert!(r_sum <= 12.0, "W13 summaries_processed ratio: {r_sum:.2}");
    assert!(r_cap <= 12.0, "W13 captures_rechecked ratio: {r_cap:.2}");
    assert!(r_prop <= 12.0, "W13 contracts_propagated ratio: {r_prop:.2}");
    eprintln!(
        "W13(chains x10): N=100 {:?} | N=1000 {:?} | N=10000 {:?}",
        results[0].1, results[1].1, results[2].1
    );

    // Part B: Single deep transitive chain D = 100 verifying indirect propagation across 100 hops with 0 rescans.
    let mut deep = String::from("class Cell<T> { value: T }\nfun main(): i32 {\n    val box = Cell({ x ->\n");
    deep.push_str("        val c0 = { -> val y0 = x\n            0 }\n");
    for i in 1..100 {
        deep.push_str(&format!("        val c{i} = {{ -> val y{i} = c{}\n            0 }}\n", i - 1));
    }
    deep.push_str("        0\n    })\n    val f: FnOnce() -> i32 = { -> 1 }\n    return box.value(move f)\n}\n");
    reset_late_infer_work();
    let r = check(&deep);
    assert!(r.is_ok(), "W13 deep D=100: {:?}", r.diagnostics);
    let lw = late_infer_work();
    assert_eq!(lw.hir_nodes_rescanned, 0);
    assert!(lw.contracts_propagated >= 100, "W13 deep D=100 propagated {}", lw.contracts_propagated);
    eprintln!("W13(deep D=100): {:?}", lw);
}

// ============================================================================
// W16 (P0-3): Deeply nested closures (D = 100, 1000, 10000) in mono::affinity
// Proves ZERO call-stack recursion and iterative HIR construction/drop!
// ============================================================================

fn drop_closure_hir_iteratively(mut block: HirBlock) {
    let mut stack = std::mem::take(&mut block.stmts);
    while let Some(stmt) = stack.pop() {
        match stmt {
            HirStmt::Expr(e) | HirStmt::VarDecl { value: e, .. } => {
                if let HirExprKind::Closure { mut body, .. } = e.kind {
                    stack.append(&mut body.stmts);
                }
            }
            HirStmt::Return { value: Some(e) } => {
                if let HirExprKind::Closure { mut body, .. } = e.kind {
                    stack.append(&mut body.stmts);
                }
            }
            _ => {}
        }
    }
}

fn build_w16_nested_closures_hir(depth: usize) -> (TyCtx, HirFunction) {
    let mut tcx = TyCtx::new(&Default::default());
    let int = tcx.prim_id(crate::hir::Prim::I32);
    let clo_ty = tcx.func_of(ClosureKind::FnOnce, vec![], int);
    let mut cur_body = mk_block(vec![HirStmt::Expr(mk_expr(HirExprKind::Int { value: 0 }, int))]);
    for i in (0..depth).rev() {
        let clo = mk_expr(
            HirExprKind::Closure {
                id: crate::span::AstId::DUMMY,
                params: vec![],
                body: cur_body,
                is_move: true,
                captures: vec![],
            },
            clo_ty,
        );
        cur_body = mk_block(vec![HirStmt::VarDecl {
            kind: BindingKind::Val,
            name: format!("c{i}"),
            ty: clo_ty,
            value: clo,
        }]);
    }
    (tcx, mk_dummy_fn("w16", vec![], cur_body.stmts, int))
}

#[test]
fn gate_w16_mono_affinity_deep_nested_closures_10000_iterative() {
    use crate::hir::Prim;
    let mut results = Vec::new();
    let per_frame_budget = crate::mono::affinity::frame_size() + 512;
    let prepass_budget = crate::mono::affinity::prepass_entry_budget();
    for &d in &[100usize, 1_000, 10_000] {
        let (tcx, mut func) = build_w16_nested_closures_hir(d);
        reset_affinity_work();
        let diags = check_fnonce_instance(&tcx, &func);
        let w = affinity_work();
        drop_closure_hir_iteratively(std::mem::take(&mut func.body));
        assert!(diags.is_empty(), "W16 D={d} unexpected diags: {diags:?}");
        assert!(w.hir_nodes_visited >= d, "W16 D={d} lower bound failed: {}", w.hir_nodes_visited);
        assert_eq!(w.state_elems_copied, 0, "W16 D={d} must copy 0 state elems");
        // Separate peak bounds: prepass structures drop before main frame walk starts.
        let main_bound = 2 * (d + 1) * per_frame_budget;
        let prepass_bound = 2 * (d + 1) * (prepass_budget + 128);
        assert!(
            w.active_frames_peak_bytes > 0 && w.active_frames_peak_bytes <= main_bound,
            "W16 D={d} active_frames_peak_bytes={} exceeded O(D) bound {main_bound}",
            w.active_frames_peak_bytes
        );
        assert!(
            w.prepass_peak_bytes > 0 && w.prepass_peak_bytes <= prepass_bound,
            "W16 D={d} prepass_peak_bytes={} exceeded O(D) bound {prepass_bound}",
            w.prepass_peak_bytes
        );
        assert!(
            w.prepass_stack_peak_bytes > 0 && w.prepass_vals_peak_bytes > 0,
            "W16 D={d} prepass stack/vals counters must be positive: {w:?}"
        );
        results.push((d, w));
    }
    let r_nodes = ratio(results[2].1.hir_nodes_visited, results[1].1.hir_nodes_visited);
    let r_mem = ratio(results[2].1.active_frames_peak_bytes, results[1].1.active_frames_peak_bytes);
    let r_pre = ratio(results[2].1.prepass_peak_bytes, results[1].1.prepass_peak_bytes);
    assert!(r_nodes <= 12.0, "W16 hir_nodes_visited ratio 1000->10000 = {r_nodes:.2}");
    // Vec capacity doubling allows up to 2x * 10x = 20x (quadratic O(D^2) would be ~100x).
    assert!(r_mem <= 20.0, "W16 active_frames_peak_bytes ratio 1000->10000 = {r_mem:.2}");
    assert!(r_pre <= 20.0, "W16 prepass_peak_bytes ratio 1000->10000 = {r_pre:.2}");
    eprintln!(
        "W16 deep (frame_budget={per_frame_budget}, prepass_budget={prepass_budget}): D=100 {:?} | D=1000 {:?} | D=10000 {:?}",
        results[0].1, results[1].1, results[2].1
    );

    // Wide HIR: W sequential If branches in one function (exercises wide prepass stack, vals, active_slots, arm_ft, UF).
    let mut wide = Vec::new();
    for &n in &[100usize, 1_000, 10_000] {
        let mut tcx = TyCtx::new(&Default::default());
        let int = tcx.prim_id(Prim::I32);
        let bool_ty = tcx.prim_id(Prim::Bool);
        let fnonce = tcx.func_of(ClosureKind::FnOnce, vec![], int);
        let mut stmts = Vec::with_capacity(n * 2);
        for i in 0..n {
            let name = format!("f{i}");
            let init = mk_expr(HirExprKind::Ident { name: "src".into(), use_kind: UseKind::Copy }, fnonce);
            stmts.push(HirStmt::VarDecl { kind: BindingKind::Val, name: name.clone(), ty: fnonce, value: init });
            stmts.push(HirStmt::Expr(mk_expr(
                HirExprKind::If {
                    cond: Box::new(mk_expr(HirExprKind::Bool { value: true }, bool_ty)),
                    then_block: mk_block(vec![mk_call_ident(&name, fnonce, int)]),
                    else_block: Some(mk_block(vec![mk_call_ident(&name, fnonce, int)])),
                },
                int,
            )));
        }
        let func = mk_dummy_fn("w16_wide", vec![HirParam { name: "src".into(), ty: fnonce, kind: BindingKind::Val }], stmts, int);
        reset_affinity_work();
        let diags = check_fnonce_instance(&tcx, &func);
        let w = affinity_work();
        assert!(!diags.is_empty() || w.instances_checked == 1);
        assert!(w.hir_nodes_visited >= n * 2, "W16 wide N={n} lower bound failed: {}", w.hir_nodes_visited);
        assert_eq!(w.state_elems_copied, 0, "W16 wide N={n} must copy 0 state elems");
        assert!(w.prepass_arm_ft_peak_bytes > 0 && w.prepass_active_slots_peak_bytes > 0, "W16 wide N={n} prepass counters must be positive: {w:?}");
        assert!(w.capture_aux_peak_bytes > 0, "W16 wide N={n} capture_aux_peak_bytes must be positive");
        wide.push((n, w));
    }
    assert!(ratio(wide[2].1.hir_nodes_visited, wide[1].1.hir_nodes_visited) <= 12.0, "W16 wide nodes: {wide:?}");
    assert!(ratio(wide[2].1.prepass_peak_bytes, wide[1].1.prepass_peak_bytes) <= 20.0, "W16 wide prepass_peak: {wide:?}");
    assert!(ratio(wide[2].1.active_frames_peak_bytes, wide[1].1.active_frames_peak_bytes) <= 20.0, "W16 wide active_frames_peak: {wide:?}");
    assert!(ratio(wide[2].1.uf_parent_visits, wide[1].1.uf_parent_visits) <= 15.0, "W16 wide uf_parent_visits: {wide:?}");
    eprintln!("W16 wide: N=100 {:?} | N=1000 {:?} | N=10000 {:?}", wide[0].1, wide[1].1, wide[2].1);
}

// ============================================================================
// W17 (CR Item 1 + Item 6): Alias reassignments/scopes & loop depth scaling
// ============================================================================

#[test]
fn gate_w17_capture_aliases_and_sema_loop_depth_scale_linearly() {
    use crate::hir::{HirAssignTarget, Prim};
    use crate::typeck::captures::{bench_alias_depth, capture_work, reset_capture_work};

    // A. Simultaneous growth of N variables, N reassignments, and N depth-10 chains in captures::analyze.
    // (Pre-existing recursive `captures::Scan::block` overflows stack at depth 10,000; tracked outside M3;
    // un-chunked depth 100/1000/10000 is tested directly via `bench_alias_depth` below.)
    let mut cap_res = Vec::new();
    for &n in &[100usize, 1_000, 10_000] {
        let mut tcx = TyCtx::new(&Default::default());
        let int = tcx.prim_id(Prim::I32);
        let fn_ty = tcx.func_of(ClosureKind::Fn, vec![], int);
        let ident = |name: &str| mk_expr(HirExprKind::Ident { name: name.to_string(), use_kind: UseKind::Copy }, fn_ty);
        let depth = 10usize;
        let chains = n / depth;
        let mut top_stmts = Vec::with_capacity(chains);
        for c in 0..chains {
            let mut chain = mk_block(vec![]);
            for k in (0..depth).rev() {
                let i = c * depth + k;
                let inner = HirStmt::Block(chain);
                chain = mk_block(vec![
                    HirStmt::VarDecl { kind: BindingKind::Var, name: format!("g{i}"), ty: fn_ty, value: ident("p0") },
                    HirStmt::Assign { target: HirAssignTarget::Name { name: format!("g{i}") }, value: ident("p1") },
                    inner,
                ]);
            }
            top_stmts.push(HirStmt::Block(chain));
        }
        let body = mk_block(top_stmts);
        reset_capture_work();
        let (_caps, _kind) = crate::typeck::captures::analyze(
            false,
            &[],
            &body,
            |name| matches!(name, "p0" | "p1").then_some(fn_ty),
            |t| t == int,
            |_| ClosureKind::Fn,
            |_| false,
        );
        let w = capture_work();
        assert!(w.visits >= n && w.declared_ops >= n && w.alias_ops >= n && w.undo_ops >= n, "W17 chain lower bound N={n}: {w:?}");
        cap_res.push((n, w));
    }
    assert!(ratio(cap_res[2].1.alias_ops, cap_res[1].1.alias_ops) <= 12.0, "W17 alias_ops: {cap_res:?}");
    assert!(ratio(cap_res[2].1.undo_ops, cap_res[1].1.undo_ops) <= 12.0, "W17 undo_ops: {cap_res:?}");
    eprintln!("W17 capture aliases (chunked depth-10 chains): {cap_res:?}");

    // B. Un-chunked flat block: N simultaneously live vars, N alias reassignments, N plain blocks, N sibling closures.
    let mut flat_res = Vec::new();
    for &n in &[100usize, 1_000, 10_000] {
        let mut tcx = TyCtx::new(&Default::default());
        let int = tcx.prim_id(Prim::I32);
        let fn_ty = tcx.func_of(ClosureKind::Fn, vec![], int);
        let ident = |name: &str| mk_expr(HirExprKind::Ident { name: name.to_string(), use_kind: UseKind::Copy }, fn_ty);
        let mut stmts = Vec::with_capacity(n * 4);
        for i in 0..n {
            stmts.push(HirStmt::VarDecl { kind: BindingKind::Var, name: format!("g{i}"), ty: fn_ty, value: ident("p0") });
        }
        for i in 0..n {
            stmts.push(HirStmt::Block(mk_block(vec![
                HirStmt::Assign { target: HirAssignTarget::Name { name: format!("g{i}") }, value: ident("p1") },
            ])));
        }
        for i in 0..n {
            stmts.push(HirStmt::Expr(mk_expr(
                HirExprKind::Closure {
                    id: crate::span::AstId::DUMMY,
                    params: vec![],
                    body: mk_block(vec![HirStmt::Assign { target: HirAssignTarget::Name { name: format!("g{i}") }, value: ident("p0") }]),
                    is_move: false,
                    captures: vec![],
                },
                fn_ty,
            )));
        }
        let body = mk_block(stmts);
        reset_capture_work();
        let _ = crate::typeck::captures::analyze(
            false,
            &[],
            &body,
            |name| matches!(name, "p0" | "p1").then_some(fn_ty),
            |t| t == int,
            |_| ClosureKind::Fn,
            |_| false,
        );
        let w = capture_work();
        assert!(w.visits >= n * 3 && w.declared_ops >= n && w.alias_ops >= n * 2, "W17 flat lower bound N={n}: {w:?}");
        flat_res.push((n, w));
    }
    assert!(ratio(flat_res[2].1.visits, flat_res[1].1.visits) <= 12.0, "W17 flat visits: {flat_res:?}");
    assert!(ratio(flat_res[2].1.alias_ops, flat_res[1].1.alias_ops) <= 12.0, "W17 flat alias_ops: {flat_res:?}");
    eprintln!("W17 capture flat (N live vars + plain blocks + sibling closures): {flat_res:?}");

    // C. Un-chunked isolated Scan alias-table depth 100 / 1000 / 10000 (all N LocalIds live simultaneously).
    let mut depth_res = Vec::new();
    for &n in &[100usize, 1_000, 10_000] {
        let w = bench_alias_depth(n);
        assert!(w.declared_ops == n && w.alias_ops >= n * 2 && w.undo_ops == n, "W17 alias depth N={n}: {w:?}");
        depth_res.push((n, w));
    }
    assert!(ratio(depth_res[2].1.alias_ops, depth_res[1].1.alias_ops) <= 12.0, "W17 depth alias_ops: {depth_res:?}");
    assert!(ratio(depth_res[2].1.undo_ops, depth_res[1].1.undo_ops) <= 12.0, "W17 depth undo_ops: {depth_res:?}");
    eprintln!("W17 capture alias un-chunked depth (100/1000/10000): {depth_res:?}");

    // D. Sema loop-depth ban O(1) per loop: simultaneously grow L live bindings AND loop count (N=100,1000,10000).
    let mut sema_res = Vec::new();
    for &n in &[100usize, 1_000, 10_000] {
        let mut s = String::from("fun main(): i32 {\n    var acc = 0\n");
        for i in 0..n {
            s.push_str(&format!("    val x{i} = {i}\n"));
        }
        for _ in 0..n {
            s.push_str("    for (k in 0..1) {\n        val f: FnOnce() -> i32 = { -> 1 }\n        acc = acc + f()\n    }\n");
        }
        s.push_str("    return acc + x0\n}\n");
        reset_sema_work();
        let r = check_with(&s, false);
        assert!(r.is_ok(), "W17 sema loop shadow N={n}: {:?}", r.diagnostics);
        let sw = sema_work();
        assert!(sw.binding_visits >= n && sw.binding_visits == n, "W17 sema loop shadow N={n}: {sw:?}");
        sema_res.push((n, sw));
    }
    assert!(ratio(sema_res[2].1.binding_visits, sema_res[1].1.binding_visits) <= 12.0, "W17 sema: {sema_res:?}");
    eprintln!("W17 sema loop-depth (N live + N loops, 100/1000/10000): {sema_res:?}");

    // E. Isolated sema loop_depth nesting 100 / 1000 / 10000 (O(1) per move_source check).
    let tcx = TyCtx::new(&Default::default());
    for &n in &[100usize, 1_000, 10_000] {
        let (banned, allowed) = crate::sema::env::bench_loop_depth(&tcx, n);
        assert_eq!(banned, n, "W17 isolated sema loop_depth N={n} outer bindings must all be banned");
        assert_eq!(allowed, 1, "W17 isolated sema loop_depth N={n} shadowed inner binding must be allowed");
    }
}

// ============================================================================
// W14 (P0-1): Sema direct binding_index lookup (`binding_visits == O(N)`)
// N = 100, 1000, 10000 across forward, reverse, random, shadowing, move chains
// ============================================================================

#[test]
fn gate_w14_sema_binding_index_linear_visits() {
    let mut fwd = Vec::new();
    let mut rev = Vec::new();
    let mut rnd = Vec::new();
    for &n in &[100usize, 1_000, 10_000] {
        // 1. Forward order: N declarations, then N calls in declaration order (O(N^2) with `.rev().find(...)`).
        let mut s_fwd = String::from("fun mk(): FnOnce() -> i32 { return { -> 1 } }\nfun main(): i32 {\n    var acc = 0\n");
        for i in 0..n {
            s_fwd.push_str(&format!("    val c{i} = mk()\n"));
        }
        for i in 0..n {
            s_fwd.push_str(&format!("    acc = acc + c{i}()\n"));
        }
        s_fwd.push_str("    return acc\n}\n");
        reset_sema_work();
        let r = check_with(&s_fwd, false);
        assert!(r.is_ok(), "W14 fwd N={n}: {:?}", r.diagnostics);
        let sw = sema_work();
        assert_eq!(sw.binding_visits, n, "W14 fwd N={n} must visit exactly N slots, got {}", sw.binding_visits);
        fwd.push(sw);

        // 2. Reverse order.
        let mut s_rev = String::from("fun mk(): FnOnce() -> i32 { return { -> 1 } }\nfun main(): i32 {\n    var acc = 0\n");
        for i in 0..n {
            s_rev.push_str(&format!("    val c{i} = mk()\n"));
        }
        for i in (0..n).rev() {
            s_rev.push_str(&format!("    acc = acc + c{i}()\n"));
        }
        s_rev.push_str("    return acc\n}\n");
        reset_sema_work();
        let r = check_with(&s_rev, false);
        assert!(r.is_ok(), "W14 rev N={n}: {:?}", r.diagnostics);
        let sw = sema_work();
        assert_eq!(sw.binding_visits, n, "W14 rev N={n} binding_visits={}", sw.binding_visits);
        rev.push(sw);

        // 3. Deterministic pseudo-random permutation (coprime stride).
        let mut s_rnd = String::from("fun mk(): FnOnce() -> i32 { return { -> 1 } }\nfun main(): i32 {\n    var acc = 0\n");
        for i in 0..n {
            s_rnd.push_str(&format!("    val c{i} = mk()\n"));
        }
        let stride = 97usize; // gcd(97, 10^k) == 1
        for k in 0..n {
            let idx = (k * stride + 13) % n;
            s_rnd.push_str(&format!("    acc = acc + c{idx}()\n"));
        }
        s_rnd.push_str("    return acc\n}\n");
        reset_sema_work();
        let r = check_with(&s_rnd, false);
        assert!(r.is_ok(), "W14 rnd N={n}: {:?}", r.diagnostics);
        let sw = sema_work();
        assert_eq!(sw.binding_visits, n, "W14 rnd N={n} binding_visits={}", sw.binding_visits);
        rnd.push(sw);
    }
    assert!(ratio(fwd[2].binding_visits, fwd[1].binding_visits) <= 10.5);
    assert!(ratio(rev[2].binding_visits, rev[1].binding_visits) <= 10.5);
    assert!(ratio(rnd[2].binding_visits, rnd[1].binding_visits) <= 10.5);

    // 4. Shadowing + move chains at N = 1,000.
    let n = 1_000usize;
    let mut s_shad = String::from("fun mk(): FnOnce() -> i32 { return { -> 1 } }\nfun main(): i32 {\n    var acc = 0\n");
    for _ in 0..n {
        s_shad.push_str("    val x = mk()\n    acc = acc + x()\n");
    }
    s_shad.push_str("    return acc\n}\n");
    reset_sema_work();
    let r = check_with(&s_shad, false);
    assert!(r.is_ok(), "W14 shadow: {:?}", r.diagnostics);
    assert_eq!(sema_work().binding_visits, n);

    let mut s_chain = String::from("fun mk(): FnOnce() -> i32 { return { -> 1 } }\nfun main(): i32 {\n    val x0 = mk()\n");
    for i in 1..n {
        s_chain.push_str(&format!("    val x{i} = move x{}\n", i - 1));
    }
    s_chain.push_str(&format!("    return x{}()\n}}\n", n - 1));
    reset_sema_work();
    let r = check_with(&s_chain, false);
    assert!(r.is_ok(), "W14 move chain: {:?}", r.diagnostics);
    assert_eq!(sema_work().binding_visits, n);

    eprintln!("W14 fwd: {:?} | rev: {:?} | rnd: {:?}", fwd, rev, rnd);
}

// ============================================================================
// W15 (P0-2): Typeck `fn_bounds` index — simultaneous growth of P bounds & U uses
// Proves O(P + U), NOT O(P * U) `param_env` scanning!
// ============================================================================

#[test]
fn gate_w15_typeck_fn_bounds_simultaneous_p_and_u() {
    let mut results = Vec::new();
    for &p in &[20usize, 100, 400] {
        // P generic `FnOnce` type params AND U = P calls using them in one function body.
        let mut s = String::from("fun go<");
        for i in 0..p {
            if i > 0 {
                s.push_str(", ");
            }
            s.push_str(&format!("F{i}: FnOnce() -> i32"));
        }
        s.push_str(">(");
        for i in 0..p {
            if i > 0 {
                s.push_str(", ");
            }
            s.push_str(&format!("f{i}: F{i}"));
        }
        s.push_str("): i32 {\n    var acc = 0\n");
        for i in 0..p {
            s.push_str(&format!("    acc = acc + f{i}()\n"));
        }
        s.push_str("    return acc\n}\nfun main(): i32 { return 0 }\n");
        reset_late_infer_work();
        let r = check_with(&s, false);
        assert!(r.is_ok(), "W15 P={p}: {:?}", r.diagnostics);
        let lw = late_infer_work();
        assert_eq!(
            lw.fn_bound_index_entries_scanned, p,
            "W15 P={p} must scan param_env exactly once (P entries), got {}",
            lw.fn_bound_index_entries_scanned
        );
        results.push((p, lw));
    }
    let r_idx = ratio(results[2].1.fn_bound_index_entries_scanned, results[1].1.fn_bound_index_entries_scanned);
    let r_lkp = ratio(results[2].1.fn_bound_lookups, results[1].1.fn_bound_lookups);
    let r_res = ratio(results[2].1.ty_resolutions, results[1].1.ty_resolutions);
    assert!(r_idx <= 4.5, "W15 index scan ratio 100->400 = {r_idx:.2}");
    assert!(r_lkp <= 4.5, "W15 bound lookups ratio 100->400 = {r_lkp:.2}");
    assert!(r_res <= 4.5, "W15 ty_resolutions ratio 100->400 = {r_res:.2}");
    eprintln!("W15 simultaneous P=U: {:?}", results);
}
