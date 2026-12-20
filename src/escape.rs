//! Rejects `String` values whose bytes would outlive the arena that holds them.
//!
//! `place` is the same rule as codegen `alloc_sink`: `move`, `promote`, and `concat` land in
//! the consumer's sink when one is set, otherwise in the current region. A plain load keeps
//! the depth already stored on the binding.
//!
//! This stays a standalone HIR pass instead of a `region_walk` visitor: it needs a bottom-up
//! value depth per expression plus a top-down sink, while `RegionVisitor` callbacks return
//! `()`. It shares `peel_to_body` and `Ty::owns_result` with codegen, so block peeling and the
//! sink rule have one definition.

use std::collections::HashMap;

use crate::builtins;
use crate::diag::{Diagnostic, Phase, Severity};
use crate::hir::{
    peel_to_body, HirBlock, HirConditionalBinding, HirConditionalBindings, HirExpr, HirExprKind,
    HirFunction, HirStmt, NodeId, UseKind,
};
use crate::mir::build::sinks::{decl_sinks, Sink};
use crate::span::Span;
use crate::ty::{TyCtx, TyId};

pub fn check_function(function: &HirFunction, tcx: &TyCtx, diagnostics: &mut Vec<Diagnostic>) {
    let params = function
        .params
        .iter()
        .map(|param| {
            let local = Local { decl_depth: 0, value_depth: 0 };
            (param.name.as_str(), local)
        })
        .collect();
    let mut escape = Escape {
        depth: 0,
        in_loop: false,
        loop_call_escape: 0,
        result_sinks: decl_sinks(function, tcx),
        scopes: vec![params],
        tcx,
        diagnostics,
    };
    escape.region(&function.body, false, None);
}


pub(crate) fn reject(diagnostics: &mut Vec<Diagnostic>, message: &str, span: Option<Span>) {
    diagnostics.push(Diagnostic {
        phase: Phase::Ownership,
        severity: Severity::Error,
        message: message.to_owned(),
        span,
        notes: Vec::new(),
    });
}

/// Appended to a `String`-worded rejection when `ty` involves an opaque type parameter.
pub(crate) fn param_note(tcx: &TyCtx, ty: TyId) -> &'static str {
    if tcx.has_param(ty) {
        " (a type parameter is judged as its strictest instance, `String`)"
    } else {
        ""
    }
}

#[derive(Clone, Copy)]
struct Local {
    decl_depth: usize,
    value_depth: usize,
}

struct Escape<'h, 'd> {
    depth: usize,
    in_loop: bool,
    /// Set when a nested callable call inside a `return` construct (`H(wrap(h))`, `Some(H(wrap(h)))`)
    /// takes a loop-local non-Ref arena argument and cannot safely allocate in `result_sink`.
    loop_call_escape: usize,
    /// Which declarations are built in the caller's result arena (`mir::build::sinks`).
    result_sinks: HashMap<NodeId, Sink>,
    scopes: Vec<HashMap<&'h str, Local>>,
    tcx: &'d TyCtx,
    diagnostics: &'d mut Vec<Diagnostic>,
}

impl<'h> Escape<'h, '_> {
    fn region(&mut self, body: &'h HirBlock, yields: bool, sink: Option<usize>) -> usize {
        self.open_scope();
        self.region_body(body, yields, sink)
    }

    /// `if val` / `when` region: binds the guard names first. Later sources are evaluated
    /// inside the region, as in codegen.
    fn presence_region(
        &mut self,
        body: &'h HirBlock,
        sink: Option<usize>,
        bindings: &'h HirConditionalBindings,
    ) -> usize {
        self.open_scope();
        self.bind_guard(&bindings.head);
        for binding in &bindings.tail {
            self.place(&binding.value, None);
            self.bind_guard(binding);
        }
        self.region_body(body, true, sink)
    }

    fn open_scope(&mut self) {
        self.depth += 1;
        self.scopes.push(HashMap::new());
    }

    /// Walks a region body whose scope is already open, then closes it.
    fn region_body(&mut self, body: &'h HirBlock, yields: bool, sink: Option<usize>) -> usize {
        let body = peel_to_body(body);
        let mut value = 0;
        if let Some((last, prefix)) = body.stmts.split_last() {
            for stmt in prefix {
                self.stmt(stmt);
            }
            match last {
                HirStmt::Expr(expr) if yields => {
                    value = self.place(expr, sink);
                    if sink.is_none()
                        && value == self.depth
                        && self.maybe_arena(expr.ty)
                        && !self.tcx.owns_result(expr.ty)
                    {
                        let note = self.param_note(expr.ty);
                        reject(
                            self.diagnostics,
                            &format!(
                                "a `String` moved inside an `if` branch cannot be its value: \
                                 the branch's arena is freed when the branch ends{note}"
                            ),
                            expr.span,
                        );
                    }
                }
                _ => self.stmt(last),
            }
        }
        self.scopes.pop();
        self.depth -= 1;
        if sink.is_some() {
            value
        } else {
            value.min(self.depth)
        }
    }

    fn stmt(&mut self, stmt: &'h HirStmt) {
        match stmt {
            HirStmt::Return { value: Some(value) } => {
                if crate::return_rules::returns_reference(self.tcx, value) {
                    reject(
                        self.diagnostics,
                        "returning a reference is not supported",
                        value.span,
                    );
                    return;
                }
                if !self.maybe_arena(value.ty) {
                    return;
                }
                let prev_loop_call_escape = std::mem::replace(&mut self.loop_call_escape, 0);
                let returned_depth = self.place(value, Some(0)).max(self.loop_call_escape);
                self.loop_call_escape = prev_loop_call_escape;
                if returned_depth > 0 {
                    let note = self.param_note(value.ty);
                    reject(
                        self.diagnostics,
                        &format!(
                            "returning a `{value_ty}` whose bytes live in an inner region is not \
                             supported: that arena is freed before the value is returned{note}",
                            value_ty = if self.tcx.has_param(value.ty) {
                                "generic value".to_string()
                            } else {
                                self.tcx.display(value.ty).to_string()
                            }
                        ),
                        value.span,
                    );
                }
                crate::return_rules::check_return_string_form(self.tcx, self.diagnostics, value);
            }
            HirStmt::Return { value: None } => {}
            HirStmt::Block(body) | HirStmt::MoveBlock { body, .. } => {
                self.region(body, false, None);
            }
            HirStmt::VarDecl { name, value, .. } => {
                // An object built in the caller's result arena lives at depth 0, not in this region.
                let in_result_arena = self.result_sinks.get(&value.id) == Some(&Sink::Result);
                let value_depth = if in_result_arena { 0 } else { self.place(value, None) };
                let local = Local { decl_depth: self.depth, value_depth };
                self.scopes
                    .last_mut()
                    .expect("regions open a scope")
                    .insert(name, local);
            }
            HirStmt::Assign { target, value } => {
                if let Some(receiver) = target.receiver() {
                    self.place(receiver, None);
                }
                let Some(name) = target.binding_name() else {
                    self.place(value, None);
                    return;
                };
                if let Some(index) = target.index() {
                    self.place(index, None);
                }
                let depth = self
                    .lookup(name)
                    .map(|local| local.decl_depth)
                    .unwrap_or(0);
                let value_depth = self.place(value, Some(depth));
                if target.index().is_none() {
                    if let Some(local) = self.lookup_mut(name) {
                        local.value_depth = value_depth.min(depth);
                    }
                }
                let outlives = value_depth > depth;
                if outlives && self.maybe_arena(value.ty) {
                    let note = self.param_note(value.ty);
                    reject(
                        self.diagnostics,
                        &format!(
                            "assigning a value whose bytes live in an inner region to `{name}` \
                             is not supported: that arena is freed before `{name}` goes out of scope{note}"
                        ),
                        value.span,
                    );
                }
            }
            HirStmt::Expr(expr) => {
                self.place(expr, None);
            }
            HirStmt::For { iter, body, .. } => {
                self.place(iter, None);
                let prev = self.in_loop;
                self.in_loop = true;
                self.region(body, false, None);
                self.in_loop = prev;
            }
            HirStmt::While { cond, body } => {
                self.place(cond, None);
                let prev = self.in_loop;
                self.in_loop = true;
                self.region(body, false, None);
                self.in_loop = prev;
            }
            HirStmt::Break { .. } | HirStmt::Continue { .. } => {}
        }
    }

    fn param_note(&self, ty: TyId) -> &'static str {
        param_note(self.tcx, ty)
    }

    /// Whether a value of `ty` may live in an arena. An opaque `T` is judged as its most
    /// restrictive instantiation (`String`), so a generic body accepted here stays accepted for
    /// every instance (RFC 0002 section 4).
    fn maybe_arena(&self, ty: TyId) -> bool {
        self.tcx.uses_arena_storage(ty) || self.tcx.has_param(ty)
    }

    /// Depth of the arena that holds `expr`'s string bytes.
    /// `sink` is the consumer arena (`0` on return, the target's `decl_depth` on assign).
    fn place(&mut self, expr: &'h HirExpr, sink: Option<usize>) -> usize {
        match &expr.kind {
            HirExprKind::Int { .. }
            | HirExprKind::Float { .. }
            | HirExprKind::Bool { .. }
            | HirExprKind::Str { .. }
            | HirExprKind::None => 0,
            HirExprKind::ArrayLit { elements } => {
                let deepest = elements
                    .iter()
                    .map(|element| self.place(element, sink))
                    .max()
                    .unwrap_or(0);
                self.buffer_depth(sink).max(deepest)
            }
            HirExprKind::Index { receiver, index, .. } => {
                self.place(index, None);
                if !self.maybe_arena(expr.ty) {
                    self.place(receiver, None);
                    return 0;
                }
                self.array_value_depth(receiver)
            }
            HirExprKind::Slice { receiver, lo, hi } => {
                let depth = self.place(receiver, None);
                self.place(lo, None);
                self.place(hi, None);
                depth
            }
            HirExprKind::Ident { name, use_kind } => {
                if self.maybe_arena(expr.ty)
                    && matches!(*use_kind, UseKind::Move | UseKind::Promote)
                {
                    match sink {
                        Some(0) => self.lookup(name).map_or(0, |local| local.value_depth),
                        Some(depth) => depth,
                        None => self.depth,
                    }
                } else {
                    self.lookup(name).map_or(0, |local| local.value_depth)
                }
            }
            HirExprKind::Binary { lhs, rhs, .. } => {
                self.place(lhs, None);
                self.place(rhs, None);
                0
            }
            HirExprKind::Call { callee, args, .. } => self.place_call(expr, callee, args, sink),
            HirExprKind::If {
                cond,
                then_block,
                else_block,
            } => {
                self.place(cond, None);
                let then_depth = self.region(then_block, true, sink);
                let else_depth = else_block
                    .as_ref()
                    .map_or(0, |block| self.region(block, true, sink));
                then_depth.max(else_depth)
            }
            HirExprKind::Some(inner)
            | HirExprKind::RefCreate(inner)
            | HirExprKind::ArenaToRef(inner)
            | HirExprKind::RefToArena(inner)
            | HirExprKind::Unary { expr: inner, .. }
            | HirExprKind::Field {
                receiver: inner, ..
            } => self.place(inner, None),
            // A `T?` is `Option<T>`, but for escape it stays transparent as `Some(e)` always was:
            // codegen copies a returned value into the caller's sink arena at the return.
            HirExprKind::EnumConstruct { fields, .. }
                if self.tcx.is_nullable(expr.ty) && !fields.iter().any(|f| self.tcx.holds_object(f.ty)) =>
            {
                fields.iter().map(|field| self.place(field, None)).max().unwrap_or(0)
            }
            HirExprKind::ObjectConstruct { fields, .. } | HirExprKind::EnumConstruct { fields, .. } => {
                for field in fields {
                    self.place(field, sink);
                }
                sink.unwrap_or(self.depth)
            }
            HirExprKind::ObjectField { receiver, .. } => self.place(receiver, None),
            HirExprKind::PresenceMatch {
                bindings,
                some_block,
                none_block,
                ..
            } => self.place_presence(expr, bindings, some_block, none_block.as_ref(), sink),
            // Not lowered yet (#53); the gate rejects it before codegen.
            HirExprKind::Match { .. } => sink.unwrap_or(self.depth),
            HirExprKind::Closure { .. } | HirExprKind::MakeClosure { .. } => sink.unwrap_or(self.depth),
        }
    }

    /// Where a fresh buffer (array literal, `Vec`) is allocated: the consumer's arena, or here.
    fn buffer_depth(&self, sink: Option<usize>) -> usize {
        match sink {
            Some(0) | None => self.depth,
            Some(depth) => depth,
        }
    }

    fn place_call(
        &mut self,
        expr: &'h HirExpr,
        callee: &'h HirExpr,
        args: &'h [HirExpr],
        sink: Option<usize>,
    ) -> usize {
        let concat = matches!(
            &callee.kind,
            HirExprKind::Ident { name, .. } if builtins::is_string_alloc(name)
        );
        self.place(callee, None);
        if self.tcx.is_string(expr.ty) && concat {
            for arg in args {
                self.place(arg, None);
            }
            sink.unwrap_or(self.depth)
        } else {
            let (mut deepest, mut deepest_non_ref) = (0, 0);
            for arg in args {
                let d = self.place(arg, None);
                deepest = deepest.max(d);
                if self.maybe_arena(arg.ty) && !self.tcx.is_managed_ref(arg.ty) {
                    deepest_non_ref = deepest_non_ref.max(d);
                }
            }
            // A directly returned call materializes its result in the caller's result sink (MIR `call_result_sink`),
            // not in an argument's arena; a reference result stays conservative, and a loop-local holder/closure
            // passed to a returned callable call cannot outlive the loop (`mark_decls` does not hoist loop decls).
            let blocked_loop_call = self.in_loop && self.tcx.is_callable(expr.ty) && deepest_non_ref > 0;
            if blocked_loop_call && sink == Some(0) {
                self.loop_call_escape = self.loop_call_escape.max(deepest_non_ref);
            }
            let to_result_sink = sink == Some(0)
                && crate::mir::build::abi_for_return(self.tcx, expr.ty).result_sink
                && !self.tcx.is_ref(expr.ty)
                && !blocked_loop_call;
            if self.maybe_arena(expr.ty) && !to_result_sink {
                deepest
            } else {
                0
            }
        }
    }

    fn place_presence(
        &mut self,
        expr: &'h HirExpr,
        bindings: &'h HirConditionalBindings,
        some_block: &'h HirBlock,
        none_block: Option<&'h HirBlock>,
        sink: Option<usize>,
    ) -> usize {
        self.place(&bindings.head.value, None);
        if self.tcx.is_ref(expr.ty) {
            reject(
                self.diagnostics,
                "a presence guard reference cannot escape its scope",
                expr.span,
            );
        }
        // Both presence arms materialize owned results before releasing observations.
        let result_depth = sink.unwrap_or(self.depth);
        let some_depth = self.presence_region(some_block, Some(result_depth), bindings);
        let none_depth = none_block.map_or(0, |block| self.region(block, true, Some(result_depth)));
        if self.maybe_arena(expr.ty) {
            result_depth
        } else {
            some_depth.max(none_depth)
        }
    }

    fn bind_guard(&mut self, binding: &'h HirConditionalBinding) {
        self.scopes.last_mut().unwrap().insert(
            &binding.name.name,
            Local {
                decl_depth: self.depth,
                value_depth: self.depth,
            },
        );
    }

    fn array_value_depth(&mut self, receiver: &'h HirExpr) -> usize {
        if let HirExprKind::Ident { name, .. } = &receiver.kind {
            self.lookup(name)
                .map(|local| local.value_depth)
                .unwrap_or(0)
        } else {
            self.place(receiver, None)
        }
    }

    fn lookup(&self, name: &str) -> Option<&Local> {
        self.scopes.iter().rev().find_map(|scope| scope.get(name))
    }

    fn lookup_mut(&mut self, name: &str) -> Option<&mut Local> {
        self.scopes
            .iter_mut()
            .rev()
            .find_map(|scope| scope.get_mut(name))
    }
}

#[cfg(test)]
mod tests {
    use crate::diag::Phase;
    use crate::hir::{HirBlock, HirExprKind, HirStmt};

    fn assert_ok(source: &str) {
        let result = crate::frontend::check(source);
        assert!(result.is_ok(), "{:?}", result.diagnostics);
    }

    fn assert_rejects(source: &str, needle: &str) {
        let result = crate::frontend::check(source);
        assert!(
            result.diagnostics.iter().any(|diagnostic| {
                diagnostic.phase == Phase::Ownership
                    && diagnostic.message.contains(needle)
                    && diagnostic.span.is_some()
            }),
            "missing `{needle}` diagnostic: {:?}",
            result.diagnostics
        );
    }

    #[test]
    fn rejects_returning_string_from_inner_region() {
        assert_rejects(
            "fun mk(): String {\n    var s = \"esc\"\n    {\n        val x = move s\n        return x\n    }\n}\nfun main() { println(mk()) }\n",
            "inner region",
        );
    }

    #[test]
    fn rejects_returning_function_local_without_move() {
        assert_rejects(
            "fun mk(): String {\n    var s = \"esc\"\n    val t = move s\n    return t\n}\nfun main() { println(mk()) }\n",
            "inner region",
        );
    }

    /// `move` into an assign sink is legal from an inner block. A plain load of a string
    /// allocated in that block is not, so the RHS use-kind is cleared by hand.
    #[test]
    fn rejects_assigning_inner_move_to_outer_local() {
        let source = "fun main() {\n    var s = \"a\"\n    var src = \"b\"\n    var x = move src\n    s = move x\n    println(s)\n}\n";
        let result = crate::frontend::check(source);
        assert!(result.is_ok(), "{:?}", result.diagnostics);
        let mut hir = result.hir.clone().unwrap();
        let stmts = &mut hir.functions[0].body.stmts;
        let assign = stmts.remove(3);
        let decl = stmts.remove(2);
        let HirStmt::Assign {
            target,
            mut value,
        } = assign
        else {
            panic!("expected assign");
        };
        if let HirExprKind::Ident { use_kind, .. } = &mut value.kind {
            *use_kind = crate::hir::UseKind::Local;
        }
        stmts.insert(
            2,
            HirStmt::Block(HirBlock {
                stmts: vec![decl, HirStmt::Assign { target, value }],
                ..HirBlock::default()
            }),
        );

        let mut diagnostics = Vec::new();
        for function in &hir.functions {
            crate::escape::check_function(function, &result.tcx, &mut diagnostics);
        }

        assert!(
            diagnostics.iter().any(|diagnostic| {
                diagnostic.phase == Phase::Ownership
                    && diagnostic
                        .message
                        .contains("that arena is freed before `s` goes out of scope")
                    && diagnostic.span.is_some()
            }),
            "{diagnostics:?}"
        );
    }

    #[test]
    fn rejects_if_branch_yielding_moved_string() {
        assert_rejects(
            "fun main() {\n    var s = \"a\"\n    val c = 1\n    val t = if (c > 0) { move s } else { \"b\" }\n    println(t)\n}\n",
            "moved inside an `if` branch",
        );
    }

    #[test]
    fn rejects_return_if_branch_yielding_concat() {
        let result = crate::frontend::check(
            "fun f(c: i32): String {\n    return if (c > 0) { concat(\"a\", \"b\") } else { \"x\" }\n}\nfun main() {}\n",
        );
        assert!(
            result.diagnostics.iter().any(|d| {
                d.phase == Phase::Ownership
                    && d.message.contains("concat")
                    && d.message.contains("not supported")
            }),
            "{:?}",
            result.diagnostics
        );
    }

    #[test]
    fn rejects_return_when_branch_yielding_string_from_utf8() {
        assert_rejects(
            "class Box { value: i32 }\n\
             fun make(): String {\n\
                 val bytes: [u8; 1] = [65]\n\
                 val reference: ArenaRef<Box> = Box(1)\n\
                 return when reference {\n\
                     Some(value) => { stringFromUtf8(&bytes, 0, 1) ?: \"x\" }\n\
                     None => { \"x\" }\n\
                 }\n\
             }\n\
             fun main() {}\n",
            "stringFromUtf8",
        );
    }

    #[test]
    fn allows_return_nullable_none_and_elvis() {
        assert_ok(
            r#"
fun guest(name: String?): String {
    return name ?: "Guest"
}
fun empty(): String? {
    return None
}
fun main() {
    println(guest(None))
    val s: String? = None
    println(s ?: "x")
}
"#,
        );
    }

    #[test]
    fn allows_return_some_and_not_null_assert() {
        assert_ok(
            r#"
fun wrapped(): String {
    val s: String? = Some("ok")
    return s!!
}
fun main() {
    {
        val inner: String? = Some("block")
        println(inner!!)
    }
    println(wrapped())
}
"#,
        );
    }

    #[test]
    fn allows_return_move_concat_and_promote() {
        assert_ok(
            r#"
fun lit(): String { return "x" }
fun id(s: String): String { return s }
fun mk(): String {
    var s = "ab"
    return s
}
fun main() {
    var outer = "a"
    {
        var inner = "b"
        outer = move inner
    }
    var left = "L"
    var right = "R"
    outer = concat(left, right)
    {
        var held = "p"
        outer = promote held
    }
    val t = move outer
    val u = id(t)
    val c = 1
    val v = if (c > 0) { u } else { lit() }
    println(v)
}
"#,
        );
    }

    #[test]
    fn rejects_class_handles_that_outlive_guarded_objects() {
        for guard in ["if val (a = r, b = r)", "if val a = r"] {
            for body in [
                format!("val out = {guard} {{ a.child }} else {{ &fallback }}"),
                format!("val out = Wrap({guard} {{ a.child }} else {{ fallback }})"),
                format!("val out = {guard} {{ Wrap(a.child) }} else {{ Wrap(fallback) }}"),
                format!("val out = Wrap(fallback)\n {guard} {{ out.child = a.child }}"),
                format!("{guard} {{ a.child = a.child }}"),
                format!("{guard} {{ consume(a.child) }}"),
                format!("{guard} {{ val child = a.child\n val owned = move child }}"),
                format!("val out = Wrap(fallback)\n return {guard} {{ out.child = a.child\n 1 }} else {{ 0 }}"),
            ] {
                let source = format!("class Leaf {{ value: i32 }}\nclass Node {{ child: Leaf }}\nclass Wrap {{ child: Leaf }}\nfun consume(node: Leaf) {{}}\nfun use(r: ArenaRef<Node>, fallback: Leaf): i32 {{\n {body}\n return 0\n}}");
                let checked = crate::frontend::check(&source);
                assert!(
                    checked.diagnostics.iter().any(|d| {
                        d.message.contains("presence guard reference")
                            || d.message.contains("has type &Leaf")
                            || d.message.contains("it is a borrow")
                            || d.message.contains("is borrow &Leaf")
                    }),
                    "{source}\n{:?}",
                    checked.diagnostics
                );
            }
        }
    }

    #[test]
    fn allows_class_fields_within_guard_and_fresh_owned_results() {
        let checked = crate::frontend::check("class Leaf { value: i32 }\nclass Node { child: Leaf }\nfun use(r: ArenaRef<Node>) {\n val out = if val (a = r, b = r) {\n val child: &Leaf = a.child\n println(child.value)\n Leaf(child.value)\n } else { Leaf(0) }\n println(out.value)\n}");
        assert!(checked.is_ok(), "{:?}", checked.diagnostics);
    }

    #[test]
    fn loop_call_escape_is_isolated_per_return() {
        let header = "class H { cb: () -> i32 }\nclass P { v: i32 }\nfun wrap(h: H): () -> i32 { return move (h) { -> h.cb() } }\n";
        let is_inner_region = |d: &super::Diagnostic| d.phase == super::Phase::Ownership && d.message.contains("inner region");

        // 1. Nested valid return in `else` branch must NOT clear `loop_call_escape` from `then` branch.
        let nested_ok_after_bad = format!(
            "{header}fun mk(flag: bool): H {{\n var i = 0\n while (true) {{\n  val p = P(7)\n  val g: () -> i32 = move (p) {{ -> p.v }}\n  val h = H(g)\n  if (i == 2) {{\n   return if (flag) {{ H(wrap(h)) }} else {{ return H({{ -> 0 }})\n H({{ -> 1 }}) }}\n  }}\n  i = i + 1\n }}\n return H({{ -> 0 }})\n}}"
        );
        let c1 = crate::frontend::check(&nested_ok_after_bad);
        let errs1: Vec<_> = c1.diagnostics.iter().filter(|d| is_inner_region(d)).collect();
        assert_eq!(errs1.len(), 1, "outer return must still be rejected: {:?}", c1.diagnostics);
        if let Some(span1) = errs1[0].span {
            let text1 = &nested_ok_after_bad[span1.start as usize..span1.end as usize];
            assert!(text1.starts_with("if (flag)"), "diagnostic must point at outer return expr, got {text1:?}");
        }
        assert!(errs1[0].message.contains("returning a `H`"), "{:?}", errs1[0]);

        // 2. Reversed branch order: nested valid return in `then` branch, bad `H(wrap(h))` in `else` branch.
        let nested_ok_before_bad = format!(
            "{header}fun mk(flag: bool): H {{\n var i = 0\n while (true) {{\n  val p = P(7)\n  val g: () -> i32 = move (p) {{ -> p.v }}\n  val h = H(g)\n  if (i == 2) {{\n   return if (flag) {{ return H({{ -> 0 }})\n H({{ -> 1 }}) }} else {{ H(wrap(h)) }}\n  }}\n  i = i + 1\n }}\n return H({{ -> 0 }})\n}}"
        );
        let c2 = crate::frontend::check(&nested_ok_before_bad);
        let errs2: Vec<_> = c2.diagnostics.iter().filter(|d| is_inner_region(d)).collect();
        assert_eq!(errs2.len(), 1, "outer return must be rejected regardless of branch order: {:?}", c2.diagnostics);
        if let Some(span2) = errs2[0].span {
            let text2 = &nested_ok_before_bad[span2.start as usize..span2.end as usize];
            assert!(text2.starts_with("if (flag)"), "diagnostic must point at outer return expr, got {text2:?}");
        }
        assert!(errs2[0].message.contains("returning a `H`"), "{:?}", errs2[0]);

        // 3. Nested bad return must NOT pollute a valid outer return.
        let nested_bad_valid_outer = format!(
            "{header}fun mk(flag: bool): H {{\n var i = 0\n while (true) {{\n  val p = P(7)\n  val g: () -> i32 = move (p) {{ -> p.v }}\n  val h = H(g)\n  if (i == 2) {{\n   return if (flag) {{ return H(wrap(h))\n H({{ -> 1 }}) }} else {{ H({{ -> 0 }}) }}\n  }}\n  i = i + 1\n }}\n return H({{ -> 0 }})\n}}"
        );
        let c3 = crate::frontend::check(&nested_bad_valid_outer);
        let errs3: Vec<_> = c3.diagnostics.iter().filter(|d| is_inner_region(d)).collect();
        assert_eq!(errs3.len(), 1, "only nested return should be rejected, not valid outer: {:?}", c3.diagnostics);
        assert!(errs3[0].span.is_some(), "nested return must have a span (unlike outer `if`): {:?}", errs3[0]);
        let span3 = errs3[0].span.unwrap();
        let text3 = &nested_bad_valid_outer[span3.start as usize..span3.end as usize];
        let nested_pos = nested_bad_valid_outer.find("return H(wrap(h))").unwrap() + "return ".len();
        assert_eq!((span3.start as usize, text3), (nested_pos, "H"), "diagnostic must attach to nested return expr, got {text3:?} at {}", span3.start);

        // 4. Valid nested return inside a valid outer return stays accepted.
        let nested_ok_valid_outer = format!(
            "{header}fun mk(flag: bool): H {{\n var i = 0\n while (true) {{\n  if (i == 2) {{\n   return if (flag) {{ return H({{ -> 0 }})\n H({{ -> 1 }}) }} else {{ H({{ -> 2 }}) }}\n  }}\n  i = i + 1\n }}\n return H({{ -> 0 }})\n}}"
        );
        let c4 = crate::frontend::check(&nested_ok_valid_outer);
        assert!(c4.is_ok(), "valid nested return must stay accepted: {:?}", c4.diagnostics);
    }
}
