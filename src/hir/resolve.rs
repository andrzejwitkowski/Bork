//! Rewrites every type, and optionally every expression, in one function body: used to replace
//! literal inference variables and to substitute type arguments in monomorphized instances.

use super::{ChildMut, HirBlock, HirExpr, HirExprKind, HirPat, HirPatKind, HirStmt, UseKind};
use crate::ast::{BinOp, UnaryOp};
use crate::span::Span;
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
        self.settle_use_with(tcx, |ty| tcx.is_single_owner(ty));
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

/// What a rewrite collects of [`HirExpr::owner_takes`]. Children are visited before their parents, so the read of a field that
/// a `Call` then turns out to call is withdrawn there: calling an `FnMut` leaves it where it is.
#[derive(Default)]
pub(crate) struct OwnerTakes {
    /// In the order found; a withdrawn one leaves a hole.
    found: Vec<Option<(String, Option<Span>)>>,
    /// Where each `FnMut` field read stands in `found`, until the `Call` that calls it asks.
    fields: std::collections::HashMap<*const HirExpr, usize>,
}

impl OwnerTakes {
    pub(crate) fn visit(&mut self, e: &HirExpr, owner: impl Fn(TyId) -> Option<&'static str>) {
        if let HirExprKind::Call { callee, .. } = &e.kind {
            if matches!(&callee.kind, HirExprKind::ObjectField { field_ty, .. } if owner(*field_ty) == Some("FnMut")) {
                if let Some(at) = self.fields.remove(&(&**callee as *const HirExpr)) {
                    #[cfg(test)]
                    takes::touched(1);
                    self.found[at] = None;
                }
            }
        }
        for found in e.owner_takes(&owner) {
            if matches!(e.kind, HirExprKind::ObjectField { .. }) {
                self.fields.insert(e, self.found.len());
            }
            self.found.push(Some(found));
        }
    }

    pub(crate) fn finish(self) -> impl Iterator<Item = (String, Option<Span>)> {
        self.found.into_iter().flatten()
    }
}

impl HirExpr {
    /// Where this expression, without its children, takes an owned `FnOnce` or `FnMut` out of a container, and what to say there. An object, an enum or an optional may have an alias made without
    /// `move`, so nothing proves that it has one owner, and the closure stays inside for the next read (#555, D-M4-1 and D-M4-4). A copy of the container and a view of what it holds are
    /// no way out. Like [`Self::settle_use_with`], this needs the final types: it runs when a body is solved, and again on an instance.
    pub(crate) fn owner_takes(&self, owner: impl Fn(TyId) -> Option<&'static str>) -> Vec<(String, Option<Span>)> {
        let once = |ty| {
            #[cfg(test)]
            takes::count(1, 0);
            owner(ty)
        };
        const KEEP: &str = "nothing proves that it has one owner; keep it in a local or a parameter";
        let mut found = Vec::new();
        #[cfg(test)]
        if takes::OFF.get() {
            return found;
        }
        match &self.kind {
            // What the field holds, not the type of the read: `r?.f` is a `T?` whether it copies the optional that is there or makes one around an `FnOnce`.
            HirExprKind::ObjectField { name, field_ty, .. } => if let Some(k) = once(*field_ty) {
                found.push((format!("cannot take an `{k}` out of field `{name}`: {KEEP}"), self.span));
            }
            HirExprKind::Unary { op: UnaryOp::NotNullAssert, .. } => if let Some(k) = once(self.ty) {
                found.push((format!("cannot take an `{k}` out of an optional with `!!`: {KEEP}"), self.span));
            }
            HirExprKind::Binary { op: BinOp::Elvis, .. } => if let Some(k) = once(self.ty) {
                found.push((format!("cannot take an `{k}` out of an optional with `?:`: {KEEP}"), self.span));
            }
            HirExprKind::Match { arms, .. } => {
                // The pattern of an arm itself is not asked: a name there binds the whole value, which moves it.
                let mut work: Vec<&HirPat> = arms.iter().rev().map(|arm| &arm.pat).collect();
                while let Some(pat) = work.pop() {
                    #[cfg(test)]
                    takes::count(0, 1);
                    let inside = match &pat.kind {
                        HirPatKind::Variant { fields, .. } => fields.as_slice(),
                        HirPatKind::Some(inner) => std::slice::from_ref(&**inner),
                        HirPatKind::Bind { .. } | HirPatKind::Wildcard | HirPatKind::Lit(_) | HirPatKind::None => &[],
                    };
                    for p in inside.iter().rev() {
                        match &p.kind {
                            HirPatKind::Bind { name, binding_ty } => match once(*binding_ty) {
                                Some(k) => found.push((
                                    format!("cannot take an `{k}` out of pattern `{0}`: it is bound by value and nothing proves that it has one owner; match a named value to look at it, or write `_`", name.name),
                                    Some(name.span),
                                )),
                                None => work.push(p),
                            },
                            _ => work.push(p),
                        }
                    }
                }
            }
            _ => {}
        }
        found
    }
}

/// For the tests: what the rule of [`HirExpr::owner_takes`] looked at, and a switch that turns it off, so that the MIR verifier is seen to stand on its own.
#[cfg(test)]
pub(crate) mod takes {
    use std::cell::Cell;
    thread_local! {
        pub(crate) static OFF: Cell<bool> = const { Cell::new(false) };
        /// Types asked about, and patterns looked into.
        pub(crate) static WORK: Cell<(usize, usize)> = const { Cell::new((0, 0)) };
    }
    thread_local! {
        /// Entries a withdrawal looked at.
        pub(crate) static TOUCHED: Cell<usize> = const { Cell::new(0) };
    }
    pub(super) fn touched(entries: usize) {
        TOUCHED.set(TOUCHED.get() + entries);
    }
    pub(super) fn count(types: usize, patterns: usize) {
        WORK.set((WORK.get().0 + types, WORK.get().1 + patterns));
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
        HirExprKind::ObjectField { field_ty, .. } => *field_ty = f(*field_ty),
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

    /// The rule for an `FnOnce` in a container asks one question for each read of a field, `!!`, `?:` and name in a pattern, looks into each pattern once, and asks nothing of a body that
    /// has none of these. No walk is added for it: `a_body_is_settled_in_one_walk_and_each_instance_in_one` counts those.
    #[test]
    fn withdrawing_a_called_field_costs_one_entry_and_keeps_the_order() {
        for n in [10usize, 1000] {
            let lines: String = (0..n).map(|i| format!("    val g{i} = h.cb\n    s = s + h.cb()\n")).collect();
            let source = format!("class H {{ cb: FnMut() -> i32 }}\nfun main(): i32 {{\n    var n = 0\n    val h = H(move (n) {{ -> n = n + 1\n        n }})\n    var s = 0\n{lines}    return s\n}}\n");
            takes::TOUCHED.set(0);
            let checked = crate::typeck::check_with_members(&crate::parse(&source).unwrap());
            assert_eq!(takes::TOUCHED.get(), n, "one entry for each call");
            let at: Vec<usize> = checked.diagnostics.iter().filter(|d| d.message.contains("out of field `cb`")).filter_map(|d| d.span.map(|s| s.start)).collect();
            assert_eq!(at.len(), n, "the reads stay, the calls go");
            assert!(at.windows(2).all(|w| w[0] < w[1]), "in source order");
        }
    }

    #[test]
    fn the_rule_for_an_fnonce_asks_once_for_each_place() {
        use crate::hir::HirArm;
        let head = "class K {\n    o: FnOnce() -> i32\n    n: i32\n}\nclass G<T> {\n    o: T\n    n: i32\n}\nenum E {\n    A(n: i32, f: FnOnce() -> i32),\n    B,\n}\nfun read<T>(g: &G<T>): i32 { return g.n + g.n }\n";
        let body = |lines: String| format!("{head}fun main(): i32 {{\n    val k = K({{ -> 6 }}, 1)\n    val e = E.A(1, {{ -> 6 }})\n    var s = 0\n{lines}    return s\n}}\n");
        let asked = |source: &str| {
            let program = crate::parse(source).unwrap();
            takes::WORK.set((0, 0));
            let mut checked = crate::typeck::check_with_members(&program);
            assert!(checked.diagnostics.is_empty(), "{:?}", checked.diagnostics.first());
            assert!(crate::mono::check_instances(&checked.hir, &mut checked.tcx).is_empty());
            takes::WORK.get()
        };
        let lines = |n: usize, line: &str| body(line.repeat(n));
        let base = asked(&body(String::new()));
        assert_eq!(base, (2, 0), "`g.n + g.n`");
        for n in [100, 1000, 10_000] {
            assert_eq!(asked(&lines(n, "    s = s + 1\n")), base, "numbers, {n}");
            assert_eq!(asked(&lines(n, "    s = s + k.n\n")), (2 + n, 0), "fields, {n}");
            // The four patterns of a `when`, `E.A(m, _)`, `m`, `_` and `E.B`, once each, and one question for the name.
            assert_eq!(asked(&lines(n, "    s = s + when e {\n        E.A(m, _) => { m }\n        E.B => { 0 }\n    }\n")), (2 + n, 4 * n), "arms, {n}");
        }
        for n in [10, 100, 1000] {
            let types: String = (0..n).map(|k| format!("class C{k} {{ id: i32 }}\n")).collect();
            let calls: String = (0..n).map(|k| format!("    val g{k} = G(C{k}(1), 1)\n    s = s + read(&g{k})\n")).collect();
            assert_eq!(asked(&format!("{types}{}", body(calls))), (2 + 2 * n, 0), "instances, {n}");
        }
        // One pattern in another, `n` deep. The parser does not get that far.
        let tcx = TyCtx::new(&crate::defs::DefTable::default());
        let (ty, span) = (tcx.prim_id(Prim::I32), crate::span::Span::default());
        for n in [100, 1000, 10_000] {
            let pat = (0..n).fold(HirPat { kind: HirPatKind::Wildcard, ty, span }, |inner, _| HirPat { kind: HirPatKind::Some(Box::new(inner)), ty, span });
            let e = HirExpr::new(HirExprKind::Match { scrutinee: Box::new(HirExpr::new(HirExprKind::None, ty)), arms: vec![HirArm { pat, body: HirBlock { stmts: Vec::new(), span: None, statement_spans: Vec::new(), unsafe_: false } }] }, ty);
            takes::WORK.set((0, 0));
            assert!(e.owner_takes(|t| tcx.is_fnonce(t).then_some("FnOnce")).is_empty());
            assert_eq!(takes::WORK.get(), (0, n + 1), "nested, {n}");
            // Taken apart from the outside: dropping it whole would recurse as deep.
            let HirExprKind::Match { mut arms, .. } = e.kind else { unreachable!() };
            let mut rest = arms.pop().map(|a| a.pat);
            while let Some(HirPat { kind: HirPatKind::Some(inner), .. }) = rest {
                rest = Some(*inner);
            }
        }
    }
}
