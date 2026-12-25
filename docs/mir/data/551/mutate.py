"""mutate.py WORK_DIR [WORD] : every part of #551 taken out or turned around, one at a time, on copies of the compiler without LLVM. The machinery is that of ../541/mutate.py: a mutation
counts as caught only if the mutant compiled, tests started and one of them failed, and that test is named. WORD: only the mutations with it in their name. Repo root, under
scripts/guarded.sh. Exit 1 if one is not caught."""
import sys
C, F, S, H, M, K = 'src/typeck/expr/call.rs', 'src/typeck/expr/method.rs', 'src/sema/walk.rs', 'src/hir/mod.rs', 'src/typeck/mod.rs', 'src/typeck/captures.rs'
LOCAL = 'if let Some(ty) = env.binding(name).map(|binding| binding.ty) {'
def local(extra): return [(C, LOCAL, LOCAL[:-2]+f'.filter({extra}) {{')]
TARGET = '    let use_kind = match target {'
GENERIC = '        if !type_args.is_empty() {\n            reject_type_args(name, span, env);\n        }\n        return finish_call(name.to_string(), CallTarget::Local'
DIRECT = 'finish_call(name.to_string(), CallTarget::Direct, params, ret, None, site, env)'
NAMED = 'method.is_none() && !az.env.contains_key(name) && !az.is_bare_field(*id)'
def by_name(path, old, new): return [(path, old, new)]
MUTATIONS = [
    # The scope decides
    ('the bug of #551: a binding that cannot be called is no binding', local('|&ty| callable_sig(ty, env).is_some()')),
    ('a binding of unknown type is no binding', local('|&ty| !env.is_literal_var(ty, VarKind::General)')),
    ('a class comes before a binding', local('|_| env.class_named(name).is_none()')),
    ('a builtin comes before a binding', local('|_| !crate::builtins::is_ref_count(name) && name != "stringFromUtf8"')),
    ('a generic function comes before a binding', local('|_| type_args.is_empty() || !is_generic_fn(callee, env)')),
    ('a function comes before a field', [(C, 'if method || env.implicit_field(name).is_some() {', 'if method || env.implicit_field(name).is_some() && env.fun_sig(name).is_none() {')]),
    ('a field is looked at only if it can be called', [(F, '    env.error(format!("field `{field}` is not callable (has type {})", env.show(ty)), Some(span));\n', '    let _ = ty;\n')]),
    # The type decides the rest
    ('settle is left out', [(C, '    let ty = env.settle(ty);\n    if let Some((params, ret)) = callable_sig(ty, env) {', '    if let Some((params, ret)) = callable_sig(ty, env) {')]),
    ('a bound Fn* is not looked at', [(C, 'callable.then(|| p.trait_ref.args.first()', 'false.then(|| p.trait_ref.args.first()'), (C, '            let callable = p.self_ty == ty', '            let _callable = p.self_ty == ty')]),
    ('a number counts as an unknown type', [(C, 'if env.is_literal_var(ty, VarKind::General) {', 'if matches!(env.tcx.data(ty), crate::ty::TyData::Infer(_)) {')]),
    ('an unknown type is said to be not callable', [(C, 'if env.is_literal_var(ty, VarKind::General) {', 'if false {')]),
    ('a wrong binding is reported again', [(C, '} else if !env.tcx.is_unknown(ty) {', '} else {')]),
    ('the kind of a closure known late is not looked up', [(C, 'env.callable_kinds(env.infcx.bound_shallow(env.tcx, ty).unwrap_or(ty))', 'env.callable_kinds(ty)')]),
    # What is said about an unknown type
    ('every call of a binding of unknown type is reported', [(C, 'if env.first_unknown_call(name, ty) {', 'if env.first_unknown_call(name, ty) || true {')]),
    ('an unknown type is reported again at the end', [(M, 'if !reported.contains(&ty) {', 'if !reported.contains(&ty) || true {')]),
    ('a report hides the other open types', [(M, 'if !reported.contains(&ty) {', 'if reported.is_empty() {')]),
    ('a report hides what is wrong with a type found later', [(M, 'if !pending.callee.is_empty() {', 'if !pending.callee.is_empty() && reported.is_empty() {')]),
    ('a report is kept by the variable of that moment', [(M, '.map(|ty| env.infcx.resolve_shallow(env.tcx, ty)).collect()', '.collect()')]),
    ('every report walks over all open types', [(C, 'if env.first_unknown_call(name, ty) {', 'if env.first_unknown_call(name, ty) {\n            let pending = std::mem::take(&mut env.pending);\n            let _ = pending.iter().filter(|p| env.settle(p.var) == ty).count();\n            env.pending = pending;')]),
    ('a report takes the open types of that kind off the list', [(C, 'if env.first_unknown_call(name, ty) {', 'if env.first_unknown_call(name, ty) {\n            let mut pending = std::mem::take(&mut env.pending);\n            pending.retain(|p| env.settle(p.var) != ty);\n            env.pending = pending;')]),
    # The closure around a call of a field
    ('field: the closure it holds is not asked for its kind', [(K, 'root(callee), self.call_kinds) {', 'root(callee), self.call_kinds.filter(|_| false)) {')]),
    ('field: an FnMut is an Fn', [(K, 'if capture_kind == ClosureKind::FnMut {', 'if false && capture_kind == ClosureKind::FnMut {')]),
    ('field: an Fn is an FnMut', [(K, 'if capture_kind == ClosureKind::FnMut {', 'if capture_kind != ClosureKind::FnOnce {')]),
    ('field: an FnOnce is an Fn', [(K, 'if kind == ClosureKind::FnOnce && self.note(object) {', 'if false && kind == ClosureKind::FnOnce && self.note(object) {')]),
    ('field: an FnOnce is an FnMut', [(K, 'if capture_kind == ClosureKind::FnMut {', 'if capture_kind != ClosureKind::Fn {'), (K, 'if kind == ClosureKind::FnOnce && self.note(object) {', 'if false && kind == ClosureKind::FnOnce && self.note(object) {')]),
    ('field: an FnOnce makes the captures copies', [(K, '    (captures, kind, capture_kind)\n', '    let _ = capture_kind;\n    (captures, kind, kind)\n')]),
    ('field: an FnOnce behind a name is forgotten', [(K, 'if kind == ClosureKind::FnOnce {\n            scan.used_up', 'if false && kind == ClosureKind::FnOnce {\n            scan.used_up')]),
    ('field: an FnOnce behind a name makes the captures copies', [(K, '        match capture_kind {\n', '        let _ = capture_kind;\n        match kind {\n')]),
    ('field: the type of a closure forgets how it takes its captures', [(C, '    env.tcx.set_closure_capture_kind(ty, capture_kind);\n', '')]),
    ('field: only a field of the captured object itself', [(K, 'HirExprKind::ObjectField { receiver, .. } | HirExprKind::Field { receiver, .. } => root(receiver),', 'HirExprKind::ObjectField { receiver, .. } | HirExprKind::Field { receiver, .. } if matches!(receiver.kind, HirExprKind::Ident { .. }) => root(receiver),')]),
    ('field: an FnOnce may be called by its bare name', [(F, 'if env.callable_kind(env.tcx.base(field_ty)) == crate::ty::ClosureKind::FnOnce {', 'if false && env.callable_kind(env.tcx.base(field_ty)) == crate::ty::ClosureKind::FnOnce {')]),
    ('an inferred FnOnce may be called', [(C, 'if inferred && env.callable_kind(ty)', 'if false && inferred && env.callable_kind(ty)')]),
    ('field: the MIR verifier asks for the kind and not for how the captures are taken', [('src/mir/lease.rs', 'closure.and_then(|t| tcx.closure_capture_kind(t))', 'closure.and_then(|t| tcx.closure_kind(t))')]),
    # Once
    ('build_call decides again, by name and type', [(C, TARGET, '    let _ = target;\n    let target = if env.binding(&name).is_some_and(|b| callable_sig(b.ty, env).is_some()) { CallTarget::Local } else { CallTarget::Direct };\n'+TARGET)]),
    ('build_call decides again, by the scope alone', [(C, TARGET, '    let _ = target;\n    let target = if env.binding(&name).is_some() { CallTarget::Local } else { CallTarget::Direct };\n'+TARGET)]),
    ('build_call takes every call for a direct one', [(C, TARGET, '    let _ = target;\n    let target = CallTarget::Direct;\n'+TARGET)]),
    # Type parameters and builtins are the target's
    ('a binding takes the type arguments of the generic function', [(C, GENERIC, GENERIC.replace('if !type_args.is_empty()', 'if !type_args.is_empty() && !env.fun_sig(name).is_some_and(|sig| !sig.generics.is_empty())'))]),
    ('a binding gets the overloads of the builtin', [(C, '(self == CallTarget::Direct).then(|| crate::builtins::resolve(name)).flatten()', 'crate::builtins::resolve(name)')]),
    # Calls the compiler makes
    ('the factory of a vector is looked up in the scope', [(C, DIRECT, 'finish_call(name.to_string(), if env.binding(name).is_some() { CallTarget::Local } else { CallTarget::Direct }, params, ret, None, site, env)')]),
    ('the factory of a vector is a capture', [('src/typeck/captures.rs', 'if callee.direct_callee().is_none() {', 'if callee.direct_callee().is_none() || true {')]),
    ('a method is a call through a value', [(F, 'let result = finish_call(name, CallTarget::Direct,', 'let result = finish_call(name, CallTarget::Local,')]),
    ('an operator is a call through a value', [('src/typeck/expr/binary.rs', 'build_call(env, name, CallTarget::Direct,', 'build_call(env, name, CallTarget::Local,')]),
    ('a builtin is a call through a value', [(C, 'build_call(env, name.to_string(), CallTarget::Direct,', 'build_call(env, name.to_string(), CallTarget::Local,')]),
    # After the type checker
    ('every callee is a direct one', [(H, 'if *use_kind != UseKind::Copy => Some(name)', 'if { let _ = use_kind; true } => Some(name)')]),
    ('ownership: the arguments of a binding are those of the function', [(S, NAMED, 'method.is_none() && !az.is_bare_field(*id)')]),
    ('ownership: the arguments of a field are those of the function', [(S, NAMED, '{ let _ = id; method.is_none() } && !az.env.contains_key(name)')]),
    ('a returned string: by the name', by_name('src/return_rules.rs', 'HirExprKind::Call { callee, .. } => callee.direct_callee().is_some_and(builtins::is_string_alloc),', 'HirExprKind::Call { callee, .. } => matches!(&callee.kind, HirExprKind::Ident { name, .. } if builtins::is_string_alloc(name)),')),
    ('escape: by the name', by_name('src/escape.rs', 'callee.direct_callee().is_some_and(builtins::is_string_alloc)', 'matches!(&callee.kind, HirExprKind::Ident { name, .. } if builtins::is_string_alloc(name))')),
    ('the arena of what is printed: by the name', by_name('src/mir/build/expr.rs', 'if !through_value && builtins::is_print(name) { self.sink.clone() }', 'if builtins::is_print(name) { self.sink.clone() }')),
    ('the arena of a vector: by the name', by_name('src/mir/build/stmt.rs', 'if callee.direct_callee().is_some_and(|name| super::expr::is_vec_factory_call_of(self.tcx, name, value.ty))', 'if matches!(&callee.kind, HirExprKind::Ident { name, .. } if super::expr::is_vec_factory_call_of(self.tcx, name, value.ty))')),
    ('the arena of a returned vector: by the name', by_name('src/mir/build/sinks.rs', 'if callee.direct_callee().is_some_and(|name| super::expr::is_vec_factory_call_of(tcx, name, e.ty))', 'if matches!(&callee.kind, HirExprKind::Ident { name, .. } if super::expr::is_vec_factory_call_of(tcx, name, e.ty))')),
    ('the arena of what is pushed: by the name', by_name('src/mir/build/sinks.rs', 'let is_store = callee.direct_callee().is_some_and(|name| matches!(name, "push" | "set")', 'let is_store = Some(&callee.kind).and_then(|k| match k { HirExprKind::Ident { name, .. } => Some(name.as_str()), _ => None }).is_some_and(|name| matches!(name, "push" | "set")')),
]
machinery = open('docs/mir/data/541/mutate.py').read()
exec(machinery[machinery.index('import concurrent'):machinery.index('H, T, E, M, V, B')])
rest = machinery[machinery.index('GROUPS = ')+len('GROUPS = '):]
GROUPS = [['--test', 'call_targets'], ['--lib', 'typeck::tests'], ['--test', 'executable_gate', 'a_closure_a_callee_made']]
exec(rest[rest.index('\n'):])
