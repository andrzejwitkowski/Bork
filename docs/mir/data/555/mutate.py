"""mutate.py WORK_DIR [WORD] : every part of M4 and M6 of #555 taken out or turned around, one at a time, on copies of the compiler without LLVM. The machinery is that of ../541/mutate.py: a mutation
counts as caught only if the mutant compiled, tests started and one of them failed, and that test is named. WORD: only the mutations with it in their name. Repo root, under
scripts/guarded.sh. Exit 1 if one is not caught. That the verifier stands without the rule of the type checker is a test of its own (mir::tests::fnonce)."""
import sys
H, T, M, V, B, F, C = 'src/hir/resolve.rs', 'src/typeck/mod.rs', 'src/mono.rs', 'src/mir/verify.rs', 'src/mir/build/own.rs', 'src/typeck/expr/field.rs', 'src/typeck/expr/call.rs'
FIELD, HELD, BIND = 'HirExprKind::ObjectField { name, field_ty, .. } if once(*field_ty) => {', '            safe,\n            field_ty,\n', 'HirPatKind::Bind { name, binding_ty } if once(*binding_ty) =>'
OP, READ, TAKES = '            Use::Op(op) => op.place()?,\n', '            Use::Read(p) if reads_take => p,\n', 'matches!(s.kind, StmtKind::CopyInto { .. } | StmtKind::Promote { .. });'
BARE, MOVED = 'StmtKind::CopyInto { src, .. } | StmtKind::Promote { src, .. } if self.is_fnonce_bare(src) => {', 'if let StmtKind::CopyInto { src, .. } | StmtKind::Promote { src, .. } = &self'
EDGE = 'Cow::Owned(self.edge_state(&st, &arms[i])),'
def edge(change): return [(V, EDGE, 'Cow::Owned({ let mut s = self.edge_state(&st, &arms[i]); '+change+' s }),')]
def without(kind): return OP.replace('op.place()?', f'if matches!(op, Operand::{kind}(_)) {{ return None }} else {{ op.place()? }}')
MUTATIONS = [
    # The rule on HIR: each way out
    ('rule: a field is fine', [(H, FIELD, FIELD.replace('..', 'safe: true, ..'))]),
    ('rule: `?.` is fine', [(H, FIELD, FIELD.replace('..', 'safe: false, ..'))]),
    ('rule: `!!` is fine', [(H, 'op: UnaryOp::NotNullAssert, .. } if once(self.ty)', 'op: UnaryOp::NotNullAssert, .. } if once(self.ty) && false')]),
    ('rule: `?:` is fine', [(H, 'op: BinOp::Elvis, .. } if once(self.ty)', 'op: BinOp::Elvis, .. } if once(self.ty) && false')]),
    ('rule: a payload bound by value is fine', [(H, BIND, BIND.replace(' =>', ' && false =>'))]),
    ('rule: a payload in a payload is fine', [(H, '                            _ => work.push(p),', '                            _ => {}')]),
    # .. and what is none
    ('rule: a view of a payload is refused', [(H, BIND, BIND.replace('once(*binding_ty)', '{ let _ = binding_ty; once(p.ty) }'))]),
    ('rule: the copy of an optional is refused', [(F, HELD, HELD.replace('field_ty,', 'field_ty: env.tcx.base(field_ty),'))]),
    ('rule: `?.` goes by the type of the read', [(F, HELD, HELD.replace('field_ty,', 'field_ty: if safe { env.tcx.base(result_ty) } else { field_ty },'))]),
    ('rule: a field has the type its class writes', [(F, HELD, HELD.replace('field_ty,', 'field_ty: field.ty,'))]),
    ('rule: the type of a field stays as it was checked', [(H, 'HirExprKind::ObjectField { field_ty, .. } => *field_ty = f(*field_ty),', 'HirExprKind::ObjectField { field_ty, .. } => { let _ = field_ty; }')]),
    ('rule: a pattern for the whole value is refused', [(H, '                let mut work: Vec<&HirPat> =', '                for arm in arms {\n                    if let HirPatKind::Bind { binding_ty, .. } = &arm.pat.kind {\n                        if once(*binding_ty) {\n                            found.push((KEEP.to_string(), self.span));\n                        }\n                    }\n                }\n                let mut work: Vec<&HirPat> =')]),
    # Where it is asked
    ('call: not when a body is solved', [(T, '        fnonce_takes.extend(e.fnonce_takes(is_fnonce));\n', '        if false { fnonce_takes.extend(e.fnonce_takes(is_fnonce)); }\n')]),
    ('call: not on an instance', [(M, '            fnonce_takes.extend(e.fnonce_takes(|ty| tcx.is_fnonce(ty)));\n', '            if false { fnonce_takes.extend(e.fnonce_takes(|ty| tcx.is_fnonce(ty))); }\n')]),
    ('call: the bound of a type parameter is forgotten', [(T, 'e.fnonce_takes(is_fnonce)', 'e.fnonce_takes(|ty| tcx_ref.is_fnonce(ty))')]),
    ('build: a comparison with None binds the FnOnce', [(B, 'let bound = (!self.tcx.is_fnonce(payload)).then_some(lx);', 'let bound = Some(lx);')]),
    # M6: a name with an inferred type
    ('inferred: the refusal of #556 is back', [(C, '    let ty = env.settle(ty);\n    if let Some((params, ret)) = callable_sig(ty, env) {\n', '    let inferred = matches!(env.tcx.data(ty), crate::ty::TyData::Infer(_));\n    let ty = env.settle(ty);\n    if inferred && env.callable_kind(ty) == crate::ty::ClosureKind::FnOnce {\n        env.record_call(id, PendingCall::Poisoned);\n        env.error("not supported yet", Some(span));\n        return super::method::poisoned(args, span, return_ty, env);\n    }\n    if let Some((params, ret)) = callable_sig(ty, env) {\n')]),
    ('inferred: the call does not use the name up', [(C, '    let ty = env.settle(ty);\n    if let Some((params, ret)) = callable_sig(ty, env) {\n', '    let inferred = matches!(env.tcx.data(ty), crate::ty::TyData::Infer(_));\n    let ty = env.settle(ty);\n    if let Some((params, ret)) = callable_sig(ty, env) {\n'), (C, 'param_tys: params.clone(), is_field: false }', 'param_tys: params.clone(), is_field: inferred }')]),
    ('inferred: no call uses a name up', [(T, 'consumes_callee: !is_field && is_fnonce(callee_ty),', 'consumes_callee: !is_field && is_fnonce(callee_ty) && false,')]),
    # The verifier: each operation that takes one out
    *[(f'verifier: Operand::{k} of a projection is fine', [(V, OP, without(k))]) for k in ('Copy', 'Move', 'Reborrow')],
    ('verifier: a move statement is fine', [(V, '            Use::Consume(p) => p,\n', '            Use::Consume(_) => return None,\n')]),
    ('verifier: CopyInto is fine', [(V, TAKES, 'matches!(s.kind, StmtKind::Promote { .. });')]),
    ('verifier: Promote is fine', [(V, TAKES, 'matches!(s.kind, StmtKind::CopyInto { .. });')]),
    ('verifier: Promote of a variable is fine', [(V, BARE, BARE.replace('=> {', '&& matches!(kind, StmtKind::CopyInto { .. }) => {'))]),
    ('verifier: Promote leaves its temporary', [(V, MOVED, 'if let StmtKind::CopyInto { src, .. } = &self')]),
    ('verifier: a borrow makes an owner', [(V, 'StmtKind::Borrow { dst, .. } if self.place_ty(dst).is_some_and(|t| self.tcx.is_fnonce(t))', 'StmtKind::Borrow { dst, .. } if self.place_ty(dst).is_some_and(|t| self.tcx.is_fnonce(t) && false)')]),
    ('verifier: a slot is fine', [(V, '                if self.place_ty(dst).is_some_and(|t| self.tcx.is_fnonce(t)) =>\n', '                if self.place_ty(dst).is_some_and(|t| self.tcx.is_fnonce(t) && false) =>\n')]),
    ('verifier: a view is called', [(V, 'if self.is_fnonce_view(callee.place().and_then(|p| self.place_ty(p))) {', 'if self.is_fnonce_view(callee.place().and_then(|p| self.place_ty(p))) && false {')]),
    ('verifier: a view flows into an owner', [(V, 'if dst.is_some_and(|t| tcx.is_fnonce(t)) && self.is_fnonce_view(src) {', 'if dst.is_some_and(|t| tcx.is_fnonce(t)) && self.is_fnonce_view(src) && false {')]),
    ('verifier: a payload is bound by value', [(V, 'if !self.is_ref_binding(*l) && self.fnonce_projection(p) {', 'if !self.is_ref_binding(*l) && self.fnonce_projection(p) && false {')]),
    ('verifier: the type of the base is asked', [(V, '        self.place_ty(p).is_some_and(|t| self.tcx.is_fnonce(t))\n', '        self.body.local(p.local).is_some_and(|d| self.tcx.is_fnonce(d.ty))\n')]),
    # .. and what does not
    ('verifier: any read takes it out', [(V, READ, '            Use::Read(p) => { let _ = reads_take; p }\n')]),
    ('verifier: the registration of a drop takes it out', [(V, TAKES, TAKES.replace(');', ' | StmtKind::RegisterDrop { .. });'))]),
    ('verifier: a Borrow takes it out', [(V, TAKES, TAKES.replace(');', ' | StmtKind::Borrow { .. });'))]),
    ('verifier: the scrutinee is taken out', [(V, 'taken.extend(self.fnonce_taken(&u, false));', 'taken.extend(self.fnonce_taken(&u, true));')]),
    ('verifier: a write takes it out', [(V, '            Use::Consume(p) => p,\n', '            Use::Consume(p) | Use::Def(p) => p,\n')]),
    # The whole value
    ('match: a binding only reads its source', [(V, '        st.moved.extend(self.owned_sources(arm));\n', '        let _ = self.owned_sources(arm);\n')]),
    ('match: every arm loses what one arm binds', edge('s.moved.extend(arms.iter().flat_map(|a| self.owned_sources(a)));')),
    ('match: every arm has what one arm binds', edge('s.init.extend(arms.iter().flat_map(|a| a.bindings.iter().map(|(l, _)| *l)));')),
    ('match: what one arm binds is back in every arm', edge('arms.iter().flat_map(|a| &a.bindings).for_each(|(l, _)| { s.moved.remove(l); });')),
    ('match: the walk of the terminator assigns every binding, as it did', [(V, 'if !(is_match && matches!(u, Use::Local(_))) {', 'if !(is_match && matches!(u, Use::Local(_)) && false) {')]),
    ('match: a binding is not assigned in its arm', [(V, '            st.init.insert(*l);\n        }\n        st\n', '        }\n        st\n')]),
    ('match: a binding that was used up stays so in its arm', [(V, '            st.moved.remove(l);\n            st.init.insert(*l);\n', '            st.init.insert(*l);\n')]),
    ('match: a view moves its source', [(V, 'self.is_fnonce_bare(p) && !self.is_ref_binding(*l)', '{ let _ = l; self.is_fnonce_bare(p) }')]),
    ('match: one arm binds it twice', [(V, 'if !seen.insert(l) {', 'if !seen.insert(l) && false {')]),
    # The work
    ('work: every place is asked twice', [(H, '            is_fnonce(ty)\n', '            #[cfg(test)]\n            takes::count(1, 0);\n            is_fnonce(ty)\n')]),
    ('work: every operand is typed twice', [(V, '                    taken.extend(self.fnonce_taken(&u, reads_take));\n', '                    let _ = self.fnonce_taken(&u, reads_take);\n                    taken.extend(self.fnonce_taken(&u, reads_take));\n')]),
]
machinery = open('docs/mir/data/541/mutate.py').read()
exec(machinery[machinery.index('import concurrent'):machinery.index('H, T, E, M, V, B')])
rest = machinery[machinery.index('GROUPS = ')+len('GROUPS = '):]
GROUPS = [['--lib', 'fnonce'], ['--test', 'fnonce_fields'], ['--lib', 'typeck::tests::calls'], ['--test', 'm3_fnonce_call_effects']]
exec(rest[rest.index('\n'):])
