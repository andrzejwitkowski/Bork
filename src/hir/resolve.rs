//! Rewrites every type, and optionally every expression, in one function body: used to replace
//! literal inference variables and to substitute type arguments in monomorphized instances.

use super::{ChildMut, HirBlock, HirExpr, HirExprKind, HirPat, HirPatKind, HirStmt, UseKind};
use crate::ty::{TyCtx, TyId};

/// Applies `f` to the type of every expression, declaration and presence binding in `body`.
pub fn resolve_types(body: &mut HirBlock, f: &mut impl FnMut(TyId) -> TyId) {
    rewrite(body, f, &mut |_| {});
}

/// Like [`resolve_types`], and calls `on_expr` on every expression after its children (and its own
/// type) were rewritten, so a callee's type is already final when the call is visited.
pub fn rewrite(body: &mut HirBlock, f: &mut impl FnMut(TyId) -> TyId, on_expr: &mut impl FnMut(&mut HirExpr)) {
    block(body, f, on_expr);
}

impl HirExpr {
    /// Decides what a use of a name does if the name is a reference: a read clones the handle, a `move` or `promote` takes it out of the variable (#541). The type of
    /// the name has to be the final one, so this runs when a body's inference variables are solved, and again when an instance replaces its type
    /// parameters. A type that is not known yet, or is no reference, leaves the use as the program asked for it, and a use that is decided stays.
    pub fn settle_use(&mut self, tcx: &TyCtx) {
        self.settle_use_with(tcx, |ty| tcx.is_fnonce(ty));
    }

    /// Like [`Self::settle_use`], with a caller-supplied `is_fnonce` predicate so pre-mono `settle_body`
    /// can also recognize `F: FnOnce` bounds (`INV-3.7`, monotonic: never downgrades `Move`).
    pub fn settle_use_with(&mut self, tcx: &TyCtx, is_fnonce: impl Fn(TyId) -> bool) {
        #[cfg(test)]
        tests::add(0, 1);
        let HirExprKind::Ident { use_kind, .. } = &mut self.kind else { return };
        if tcx.is_handle_clone(self.ty) {
            match use_kind {
                UseKind::Local | UseKind::Shared => *use_kind = UseKind::RefCopy,
                // A `promote` is a move to a variable of an outer region (docs/memory-model.md), and the store there makes the handle for that region.
                UseKind::Move | UseKind::Promote => *use_kind = UseKind::RefMove,
                UseKind::Copy | UseKind::Borrow | UseKind::RefCopy | UseKind::RefMove => {}
            }
        } else if is_fnonce(self.ty) {
            match use_kind {
                UseKind::Local | UseKind::Shared => *use_kind = UseKind::Move,
                UseKind::Copy | UseKind::Move | UseKind::Promote | UseKind::Borrow | UseKind::RefCopy | UseKind::RefMove => {}
            }
        }
    }
}

fn block(b: &mut HirBlock, f: &mut impl FnMut(TyId) -> TyId, g: &mut impl FnMut(&mut HirExpr)) {
    for stmt in &mut b.stmts {
        if let HirStmt::VarDecl { ty, .. } = stmt {
            *ty = f(*ty);
        }
        stmt.children_mut().into_iter().for_each(|c| child(c, f, g));
    }
}

fn child(c: ChildMut<'_>, f: &mut impl FnMut(TyId) -> TyId, g: &mut impl FnMut(&mut HirExpr)) {
    match c {
        ChildMut::Expr(e) => expr(e, f, g),
        ChildMut::Block(b) => block(b, f, g),
    }
}

fn pat(p: &mut HirPat, f: &mut impl FnMut(TyId) -> TyId) {
    p.ty = f(p.ty);
    match &mut p.kind {
        HirPatKind::Bind { binding_ty, .. } => *binding_ty = f(*binding_ty),
        HirPatKind::Variant { fields, .. } => fields.iter_mut().for_each(|x| pat(x, f)),
        HirPatKind::Some(inner) => pat(inner, f),
        HirPatKind::Wildcard | HirPatKind::Lit(_) | HirPatKind::None => {}
    }
}

/// The types an expression holds besides its children's.
fn own_types(e: &mut HirExpr, f: &mut impl FnMut(TyId) -> TyId) {
    e.ty = f(e.ty);
    match &mut e.kind {
        HirExprKind::PresenceMatch { bindings, .. } => {
            for b in std::iter::once(&mut *bindings.head).chain(&mut bindings.tail) {
                b.binding_ty = f(b.binding_ty);
            }
        }
        HirExprKind::Match { arms, .. } => arms.iter_mut().for_each(|arm| pat(&mut arm.pat, f)),
        HirExprKind::Closure { params, captures, .. } => {
            params.iter_mut().for_each(|p| p.ty = f(p.ty));
            captures.iter_mut().for_each(|c| c.ty = f(c.ty));
        }
        _ => {}
    }
}

fn expr(e: &mut HirExpr, f: &mut impl FnMut(TyId) -> TyId, g: &mut impl FnMut(&mut HirExpr)) {
    #[cfg(test)]
    tests::add(1, 0);
    own_types(e, f);
    e.children_mut().into_iter().for_each(|c| child(c, f, g));
    g(e);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hir::{HirProgram, Prim};
    use std::cell::Cell;

    thread_local! {
        /// Uses asked about, and expressions visited by every rewrite of a body.
        static WORK: Cell<(usize, usize)> = const { Cell::new((0, 0)) };
    }

    pub(super) fn add(visited: usize, asked: usize) {
        WORK.set((WORK.get().0 + asked, WORK.get().1 + visited));
    }

    const KINDS: [UseKind; 8] = [UseKind::Local, UseKind::Shared, UseKind::Copy, UseKind::Move, UseKind::Promote, UseKind::Borrow, UseKind::RefCopy, UseKind::RefMove];

    fn settled(tcx: &TyCtx, ty: TyId, use_kind: UseKind, times: usize) -> UseKind {
        let mut e = HirExpr::new(HirExprKind::Ident { name: "x".into(), use_kind }, ty);
        (0..times).for_each(|_| e.settle_use(tcx));
        let HirExprKind::Ident { use_kind, .. } = e.kind else { unreachable!() };
        use_kind
    }

    /// The whole table: what the program asked for is never lost, a decided use is not decided again, and without the type of a reference nothing is.
    #[test]
    fn a_use_is_decided_once_and_only_for_a_reference() {
        let mut tcx = TyCtx::new(&crate::defs::DefTable::default());
        let node = tcx.prim_id(Prim::I32);
        let references = [tcx.arena_ref(node), tcx.adap_ref(node)];
        for ty in references {
            use UseKind::*;
            let want = [RefCopy, RefCopy, Copy, RefMove, RefMove, Borrow, RefCopy, RefMove];
            for (asked, want) in KINDS.into_iter().zip(want) {
                assert_eq!(settled(&tcx, ty, asked, 1), want, "{asked:?} of `{}`", tcx.display(ty));
                assert_eq!(settled(&tcx, ty, asked, 2), want, "{asked:?} of `{}`, twice", tcx.display(ty));
            }
        }
        let mut infcx = crate::infer::InferCtxt::new();
        let others = [node, tcx.string(false), tcx.param(crate::ty::ParamIdx(0)), infcx.new_var(&mut tcx, crate::infer::VarKind::General), tcx.ref_to(references[0]), tcx.array(references[1], 2), tcx.func(vec![references[0]], node), tcx.error()];
        for ty in others {
            for asked in KINDS {
                assert_eq!(settled(&tcx, ty, asked, 1), asked, "`{}`", tcx.display(ty));
            }
        }
    }

    fn nodes(program: &mut HirProgram) -> usize {
        WORK.set((0, 0));
        program.functions.iter_mut().for_each(|f| rewrite(&mut f.body, &mut |ty| ty, &mut |_| {}));
        WORK.get().1
    }

    /// The front end (with the instances it checks) and the monomorphization of `source`: expressions in the program and its instances, uses
    /// asked about, expressions visited.
    fn measure(source: &str) -> (usize, usize, usize) {
        WORK.set((0, 0));
        let mut result = crate::frontend::check(source);
        assert!(result.is_ok(), "{:?}", result.diagnostics.first());
        let (mut hir, report) = (result.hir.take().unwrap(), result.report.take().unwrap());
        let mut mono = crate::mono::monomorphize(&hir, &mut result.tcx, &report).unwrap();
        let (asked, visited) = WORK.get();
        (nodes(&mut hir) + nodes(&mut mono.hir), asked, visited)
    }

    const HEAD: &str = "class Node { id: i32 }\nclass Cell<T> { value: T }\nfun one(r: Ref<Node>): i32 { return 1 }\nfun call(f: () -> i32): i32 { return f() }\nfun give<T>(x: T): i32 {\n    val y = move x\n    return 1\n}\n";

    /// Programs with `n` of each thing that has to be decided, and the sizes to try.
    fn programs() -> Vec<(&'static str, [usize; 3], Box<dyn Fn(usize) -> String>)> {
        fn main(decls: &str, body: &str) -> String {
            format!("{HEAD}{decls}fun main(): i32 {{\n    val a: Ref<Node> = Node(1)\n    var s = 0\n{body}    return s\n}}\n")
        }
        fn lines(n: usize, line: impl Fn(usize) -> String) -> String {
            (0..n).map(line).collect()
        }
        fn late(body: &str) -> String {
            main("", &format!("    val c = Cell({{ r ->\n        var t = 0\n{body}        t\n    }})\n    s = c.value(a)\n"))
        }
        vec![
            ("uses of a reference", [100, 1000, 10_000], Box::new(|n| main("", &"    s = s + one(a)\n".repeat(n)))),
            ("uses of a late reference", [100, 1000, 10_000], Box::new(|n| late(&"        t = t + one(r)\n".repeat(n)))),
            ("calls of one instance", [100, 1000, 10_000], Box::new(|n| main("", &"    s = s + give(a)\n".repeat(n)))),
            ("numbers only", [100, 1000, 10_000], Box::new(|n| main("", &"    s = s + 1\n".repeat(n)))),
            ("instances of one function", [10, 100, 1000], Box::new(|n| main(&lines(n, |k| format!("class C{k} {{ id: i32 }}\n")), &lines(n, |k| format!("    val b{k}: Ref<C{k}> = C{k}(1)\n    s = s + give(b{k})\n"))))),
            ("closures", [10, 100, 1000], Box::new(|n| main("", &lines(n, |k| format!("    val c{k} = Cell({{ r -> one(r) }})\n    s = s + c{k}.value(a)\n"))))),
            ("closures in closures", [2, 6, 12], Box::new(|n| late(&format!("        t = {}\n", nested(n))))),
        ]
    }

    /// The type checker walks a body once for its types and once for its uses, however many uses there are and however late their types are known. An
    /// instance is walked a fixed number of times too, and only an instance: a function without type parameters was decided by the type checker.
    #[test]
    fn a_body_is_settled_in_one_walk_and_each_instance_in_one() {
        for (shape, sizes, make) in programs() {
            let mut instances = Vec::new();
            for n in sizes {
                let program = crate::parse(&make(n)).unwrap();
                WORK.set((0, 0));
                let mut checked = crate::typeck::check_with_members(&program);
                assert!(checked.diagnostics.is_empty(), "{shape} {n}: {:?}", checked.diagnostics.first());
                let ((asked, visited), size) = (WORK.get(), nodes(&mut checked.hir));
                assert_eq!((asked, visited), (size, 2 * size), "{shape} {n}");
                WORK.set((0, 0));
                assert!(crate::mono::check_instances(&checked.hir, &mut checked.tcx).is_empty(), "{shape} {n}");
                let (again, walked) = WORK.get();
                eprintln!("{shape}, {n}: {size} expressions, {asked} asked, {visited} visited; instances: {again} asked, {walked} visited");
                assert!(walked <= 8 * (size + again), "{shape} {n}: {walked} visited");
                instances.push(again);
            }
            // `give` is one instance, however often it is called; with `n` types it is `n` instances of one size.
            let each = if shape == "instances of one function" { instances[0] / sizes[0] } else { 0 };
            let calls = usize::from(shape == "calls of one instance") * instances[0];
            assert_eq!(instances, sizes.map(|n| each * n + calls), "{shape}");
            assert_eq!(each + calls > 0, shape.contains("instance"), "{shape}");
        }
    }

    /// The same for the whole front end, the plan of the memory and the checks of the regions, which make the instances again.
    #[test]
    fn the_work_of_the_whole_compiler_grows_with_the_program() {
        for (shape, sizes, make) in programs() {
            let n = sizes[0];
            let each = [n, 2 * n].map(|n| {
                let (nodes, asked, visited) = measure(&make(n));
                eprintln!("{shape}, {n}: {nodes} expressions, {asked} asked, {visited} visited");
                assert!(asked <= nodes && visited <= 14 * nodes, "{shape} {n}: {asked} asked, {visited} visited, {nodes} expressions");
                visited as f64 / nodes as f64
            });
            assert!(each[1] <= 1.1 * each[0], "{shape}: {each:?} visits of an expression");
        }
    }

    /// `depth` closures in each other; the innermost uses the late `r`.
    fn nested(depth: usize) -> String {
        (0..depth).fold("one(r)".to_string(), |body, _| format!("call({{ -> {body} }})"))
    }
}
