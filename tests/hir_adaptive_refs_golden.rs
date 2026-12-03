//! Frozen baseline: how `ArenaRef<T>` <-> `Ref<T>` conversions look in typed HIR (RFC 0008 section 3.3). They must stay
//! explicit nodes so the planner and MIR can tell an ownership-changing conversion from a copy.
//! Refresh with `BORK_BLESS=1 cargo test --test hir_adaptive_refs_golden` after an intended change.

use std::fs;
use std::path::PathBuf;

use bork::frontend::check;
use bork::hir::{ChildMut, HirBlock, HirExpr, HirExprKind};

fn root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

fn walk_block(b: &mut HirBlock, f: &mut impl FnMut(&mut HirExpr)) {
    for stmt in &mut b.stmts {
        for child in stmt.children_mut() {
            walk_child(child, f);
        }
    }
}

fn walk_child(c: ChildMut<'_>, f: &mut impl FnMut(&mut HirExpr)) {
    match c {
        ChildMut::Expr(e) => walk_expr(e, f),
        ChildMut::Block(b) => walk_block(b, f),
    }
}

fn walk_expr(e: &mut HirExpr, f: &mut impl FnMut(&mut HirExpr)) {
    f(e);
    for child in e.children_mut() {
        walk_child(child, f);
    }
}

fn render() -> String {
    let rel = "programs/check/adaptive_refs/conversions.bork";
    let mut result = check(&fs::read_to_string(root().join(rel)).unwrap());
    assert!(result.is_ok(), "{:?}", result.diagnostics);
    let tcx = result.tcx.clone();
    let mut out = String::new();
    for function in &mut result.hir.as_mut().expect("hir").functions {
        walk_block(&mut function.body, &mut |e| {
            let (name, source) = match &e.kind {
                HirExprKind::ArenaToRef(inner) => ("ArenaToRef", inner),
                HirExprKind::RefToArena(inner) => ("RefToArena", inner),
                HirExprKind::RefCreate(inner) => ("RefCreate", inner),
                _ => return,
            };
            out.push_str(&format!("{rel}::{}: {name}({}) -> {}\n", function.name, tcx.display(source.ty), tcx.display(e.ty)));
        });
    }
    out
}

#[test]
fn golden_adaptive_ref_conversions_match_snapshot() {
    let snapshot = root().join("tests/golden/hir_adaptive_refs.txt");
    let actual = render();
    assert!(actual.contains("ArenaToRef(ArenaRef<Node>) -> Ref<Node>") && actual.contains("RefToArena(Ref<Node>) -> ArenaRef<Node>"), "{actual}");
    if std::env::var_os("BORK_BLESS").is_some() {
        fs::write(&snapshot, &actual).unwrap();
        return;
    }
    let expected = fs::read_to_string(&snapshot).unwrap_or_else(|_| panic!("{} missing; run with BORK_BLESS=1", snapshot.display()));
    assert_eq!(actual, expected, "conversion HIR changed; if intended, rerun with BORK_BLESS=1");
}
