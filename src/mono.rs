//! Monomorphization (#47): turns the generic HIR into concrete instances.
//!
//! A worklist starts at `main`. Every call to a user function becomes an instance keyed by
//! `(function, type arguments)`; the arguments are recovered by matching the generic signature
//! against the callee's instantiated type, which typeck already resolved. Each instance is a clone of
//! the generic `HirFunction` with its types substituted, called by a mangled name. Classes used with
//! type arguments are emitted as instances too. Escape and memory planning run on the result, so
//! they see concrete types only. Emitting LLVM for the result is a later step (TS-P3-07).

use std::collections::{HashMap, HashSet, VecDeque};

use crate::diag::{Diagnostic, Phase, Severity};
use crate::hir::{self, HirClass, HirClassField, HirEnum, HirExpr, HirExprKind, HirFunction, HirImpl, HirProgram, HirTraitMethod, HirVariant};
use crate::mir::plan::MemoryPlan;
use crate::sema::ArenaReport;
use crate::span::Span;
use crate::ty::{subst, TyCtx, TyData, TyId};

mod lift;

/// Deepest type argument an instance may have. A polymorphic recursion such as
/// `f<T>` calling `f<Vec<T>>` grows without bound, so it hits this instead of looping.
const MAX_TYPE_DEPTH: usize = 32;

/// Largest type argument, counted as printed (a shared child counts each time it is used). Depth
/// alone is not enough: `f<T>` calling `f<Pair<T, T>>` doubles the printed size per level, so a type
/// of depth 32 would print as billions of names.
const MAX_TYPE_SIZE: usize = 4096;

/// Note text on an instantiation error; its span is the generic function's name.
const INSTANTIATED_FROM: &str = "instantiated from this generic definition";

#[derive(Debug, Clone, PartialEq)]
pub struct Instance {
    /// Mangled name, e.g. `id<i32>`; a non-generic function keeps its own name.
    pub name: String,
    /// The generic function this is an instance of.
    pub origin: String,
    pub args: Vec<TyId>,
}

#[derive(Debug)]
pub struct Mono {
    /// Concrete program: no `Param` in any type, no generic class, ids renumbered.
    pub hir: HirProgram,
    /// One root per function of `hir`, cloned from the generic function's root.
    pub report: ArenaReport,
    pub memory_plan: MemoryPlan,
    pub instances: Vec<Instance>,
}

fn error(message: String, span: Option<Span>) -> Diagnostic {
    Diagnostic { phase: Phase::Type, severity: Severity::Error, message, span, notes: Vec::new() }
}

/// A note span is printed against the user's file, so a definition from the prelude gets none.
fn user_span(source: Option<&'static str>, span: Span) -> Option<Span> {
    source.is_none().then_some(span)
}

/// The storing method name (`"push"` / `"set"`) when `callee(args)` is a static call to the
/// prelude's `Vec.{push,set}` or `SegVec.{push,set}` on a verified vector receiver.
fn vec_store_method(tcx: &TyCtx, callee: &HirExpr, args: &[HirExpr]) -> Option<&'static str> {
    let HirExprKind::Ident { name, use_kind } = &callee.kind else { return None };
    if *use_kind == hir::UseKind::Copy {
        return None;
    }
    let recv_ty = tcx.deref_ty(args.first()?.ty);
    if !tcx.is_vec(recv_ty) {
        return None;
    }
    match (tcx.is_segvec(recv_ty), name.as_str()) {
        (false, "Vec.push") | (true, "SegVec.push") if args.len() == 2 => Some("push"),
        (false, "Vec.set") | (true, "SegVec.set") if args.len() == 3 => Some("set"),
        _ => None,
    }
}

fn mangle(base: &str, tcx: &TyCtx, args: &[TyId]) -> String {
    if args.is_empty() {
        return base.to_string();
    }
    let args: Vec<String> = args.iter().map(|&arg| mangle_ty(tcx, arg)).collect();
    format!("{base}<{}>", args.join(","))
}

/// A closure type's id is shared by every instance of its enclosing generic function, so its captures are part of the name.
fn mangle_ty(tcx: &TyCtx, ty: TyId) -> String {
    let shown = tcx.display(ty).to_string().replace(' ', "");
    let mut captures = Vec::new();
    nested_captures(tcx, ty, &mut captures);
    if captures.is_empty() { shown } else { format!("{shown}[{}]", captures.join(",")) }
}

/// `ty` with every callable in it as its signature alone. Which closure it is, what it captured and its kind are left out: one object may be seen with
/// each of them (`mir::verify::compatible`), as a closure fits a function type of any kind that allows as much.
pub(crate) fn signature_name(tcx: &TyCtx, ty: TyId) -> String {
    let show = |t: &TyId| signature_name(tcx, *t);
    let list = |ts: &[TyId]| ts.iter().map(show).collect::<Vec<_>>().join(",");
    match tcx.data(ty) {
        TyData::Func { params, ret, .. } | TyData::Closure { params, ret, .. } => format!("({})->{}", list(params), show(ret)),
        TyData::Class(def, args) | TyData::Enum(def, args) if !args.is_empty() => format!("{}<{}>", tcx.class_name(*def), list(args)),
        TyData::Array { elem, len } => format!("[{};{len}]", show(elem)),
        TyData::Ref(t, rw) => format!("&{}{}", if *rw { "rw " } else { "" }, show(t)),
        TyData::ArenaRef(t) => format!("ArenaRef<{}>", show(t)),
        TyData::AdapRef(t) => format!("Ref<{}>", show(t)),
        _ => tcx.display(ty).to_string(),
    }
}

/// The mangled capture types of every closure in `ty`, at any depth (`Holder<closure>` shows no captures).
fn nested_captures(tcx: &TyCtx, ty: TyId, out: &mut Vec<String>) {
    match tcx.data(ty) {
        TyData::Closure { captures, params, ret, .. } => {
            out.extend(captures.iter().map(|&c| mangle_ty(tcx, c)));
            params.iter().chain([ret]).for_each(|&child| nested_captures(tcx, child, out));
        }
        data => data.children().into_iter().for_each(|child| nested_captures(tcx, child, out)),
    }
}

/// Nesting depth of `ty`. Types are interned DAGs (`Pair<T, T>` shares a child), so it is memoised.
fn depth(tcx: &TyCtx, ty: TyId, memo: &mut HashMap<TyId, usize>) -> usize {
    if let Some(&known) = memo.get(&ty) {
        return known;
    }
    let deepest = tcx.data(ty).children().into_iter().map(|child| depth(tcx, child, memo)).max().unwrap_or(0);
    memo.insert(ty, deepest + 1);
    deepest + 1
}

/// Printed size of `ty`, saturating; memoised like [`depth`].
fn size(tcx: &TyCtx, ty: TyId, memo: &mut HashMap<TyId, usize>) -> usize {
    if let Some(&known) = memo.get(&ty) {
        return known;
    }
    let total = tcx.data(ty).children().into_iter().fold(1usize, |acc, child| acc.saturating_add(size(tcx, child, memo)));
    memo.insert(ty, total);
    total
}

/// Whether an argument is too deep or too big to instantiate with (and to mangle).
fn too_big(tcx: &TyCtx, args: &[TyId]) -> bool {
    let (mut depths, mut sizes) = (HashMap::new(), HashMap::new());
    args.iter().any(|&arg| depth(tcx, arg, &mut depths) > MAX_TYPE_DEPTH || size(tcx, arg, &mut sizes) > MAX_TYPE_SIZE)
}

/// Impl parameters only a `F: Fn(..) -> R` bound's `R` mentions, read off the callable `F` was bound to.
fn bind_callable_rets(tcx: &TyCtx, rets: &[(TyId, TyId)], out: &mut [Option<TyId>]) -> bool {
    // A callable bound by an earlier entry's return type is only known on a later pass, so repeat until nothing new binds.
    loop {
        let before = out.iter().flatten().count();
        let matched = rets.iter().all(|&(callable, ret)| {
            let TyData::Param(idx) = tcx.data(callable) else { return true };
            match out.get(idx.0 as usize).copied().flatten().and_then(|c| tcx.func_sig(c)) {
                Some((_, actual)) => bind(tcx, ret, actual, out),
                None => true,
            }
        });
        if !matched || out.iter().flatten().count() == before {
            return matched;
        }
    }
}

/// One-way match of the generic `pattern` against the concrete `actual`, binding `Param(i)` to
/// `out[i]`. False when the shapes differ or a parameter would get two different types.
fn bind(tcx: &TyCtx, pattern: TyId, actual: TyId, out: &mut [Option<TyId>]) -> bool {
    // A projection says nothing about its base's shape; the other parameters fix it. Before the param-free
    // fast path, or a concrete `Concrete::Output` would be compared unnormalized against `i32`.
    // shortcut: concrete projections are not normalized, so impls differing only by one are not told apart.
    if matches!(tcx.data(pattern), TyData::Projection(..)) {
        return true;
    }
    if !tcx.has_param(pattern) {
        return pattern == actual;
    }
    match (tcx.data(pattern), tcx.data(actual)) {
        (TyData::Param(idx), _) => match out.get_mut(idx.0 as usize) {
            Some(slot) => *slot.get_or_insert(actual) == actual,
            None => false,
        },
        (TyData::Class(d1, a1), TyData::Class(d2, a2)) | (TyData::Enum(d1, a1), TyData::Enum(d2, a2)) => {
            d1 == d2 && a1.len() == a2.len() && a1.iter().zip(a2).all(|(&p, &a)| bind(tcx, p, a, out))
        }
        (TyData::Array { elem: e1, len: l1 }, TyData::Array { elem: e2, len: l2 }) => {
            l1 == l2 && bind(tcx, *e1, *e2, out)
        }
        (TyData::Func { params: p1, ret: r1, .. }, TyData::Func { params: p2, ret: r2, .. } | TyData::Closure { params: p2, ret: r2, .. }) => {
            p1.len() == p2.len() && p1.iter().zip(p2).all(|(&p, &a)| bind(tcx, p, a, out)) && bind(tcx, *r1, *r2, out)
        }
        (TyData::Ref(p, rp), TyData::Ref(a, ra)) if rp == ra => bind(tcx, *p, *a, out),
        (TyData::ArenaRef(p), TyData::ArenaRef(a)) => bind(tcx, *p, *a, out),
        (TyData::AdapRef(p), TyData::AdapRef(a)) => bind(tcx, *p, *a, out),
        _ => false,
    }
}

/// `ty` with each projection `Base::Item` of a concrete `Base` replaced by the `type Item` of the impl
/// whose header fits `Base`. Typeck already rejected a missing or ambiguous impl, so `Err` is only a
/// cycle or a projection no impl of this program defines.
fn normalize_projections(tcx: &mut TyCtx, hir: &HirProgram, ty: TyId) -> Result<TyId, String> {
    let mut ty = ty;
    for _ in 0..=MAX_PROJECTION_DEPTH {
        let mut leaves = Vec::new();
        projection_leaves(tcx, ty, &mut leaves);
        if leaves.is_empty() {
            return Ok(ty);
        }
        let mut replaced = HashMap::new();
        for leaf in leaves {
            let TyData::Projection(base, trait_name, name) = tcx.data(leaf).clone() else { continue };
            let found = hir.impls.iter().filter(|i| trait_name.as_ref().is_none_or(|t| *t == i.trait_name)).find_map(|i| {
                let (_, value) = i.assoc.iter().find(|(n, _)| *n == name)?;
                let mut out = vec![None; i.generics.len()];
                (bind(tcx, i.self_ty, base, &mut out) && bind_callable_rets(tcx, &i.callable_rets, &mut out)).then(|| (*value, out))
            });
            let Some((value, out)) = found else {
                return Err(format!("cannot normalize `{}`: no impl defines the associated type `{name}`", tcx.display(leaf)));
            };
            let shown = tcx.display(leaf).to_string();
            let Some(args) = out.into_iter().collect::<Option<Vec<TyId>>>() else {
                return Err(format!("cannot normalize `{shown}`: a type parameter of the impl is not determined by its type"));
            };
            let Ok(value) = subst(tcx, value, &args) else {
                return Err(format!("cannot normalize `{shown}`: it would make a nullable of a nullable"));
            };
            replaced.insert(leaf, value);
        }
        let Ok(next) = crate::ty::subst_with(tcx, ty, &replaced) else {
            return Err(format!("`{}`: it would make a nullable of a nullable", tcx.display(ty)));
        };
        ty = next;
    }
    Err(format!("cannot normalize `{}`: associated types are followed at most {MAX_PROJECTION_DEPTH} levels deep", tcx.display(ty)))
}

const MAX_PROJECTION_DEPTH: u32 = 32;

/// The innermost projections of `ty`: those whose base holds no other projection.
fn projection_leaves(tcx: &TyCtx, ty: TyId, out: &mut Vec<TyId>) {
    let before = out.len();
    for child in tcx.data(ty).children() {
        projection_leaves(tcx, child, out);
    }
    if matches!(tcx.data(ty), TyData::Projection(..)) && out.len() == before && !out.contains(&ty) {
        out.push(ty);
    }
}

/// Every `Class` or `Enum` type with arguments inside `ty`, outermost first.
fn class_instances(tcx: &TyCtx, ty: TyId, seen: &mut HashSet<TyId>, out: &mut Vec<TyId>) {
    if let TyData::Class(_, args) | TyData::Enum(_, args) = tcx.data(ty) {
        // `Vec<T>` is not an object: it has no `HirClass` and no layout of its own.
        if !args.is_empty() && !tcx.is_intrinsic_class(ty) && seen.insert(ty) {
            out.push(ty);
        }
    }
    for child in tcx.data(ty).children() {
        class_instances(tcx, child, seen, out);
    }
}

struct Collector<'a> {
    hir: &'a HirProgram,
    by_name: HashMap<&'a str, usize>,
    /// `(index in hir.functions, type arguments)` -> index in `instances`.
    keys: HashMap<(usize, Vec<TyId>), usize>,
    instances: Vec<Instance>,
    origins: Vec<usize>,
    /// Where each instance was first called from, for diagnostics about its types.
    spans: Vec<Option<Span>>,
    queue: VecDeque<usize>,
    diagnostics: Vec<Diagnostic>,
}

impl<'a> Collector<'a> {
    /// The instance of function `origin` with `args`, queued for specialisation the first time it is seen.
    fn request_instance(&mut self, tcx: &TyCtx, origin: usize, args: Vec<TyId>, span: Option<Span>) -> Option<String> {
        let function = &self.hir.functions[origin];
        if too_big(tcx, &args) {
            let message = format!("polymorphic recursion: `{}` is instantiated with ever-growing types", function.name);
            self.diagnostics.push(error(message, span));
            return None;
        }
        let key = (origin, args);
        if let Some(&index) = self.keys.get(&key) {
            return Some(self.instances[index].name.clone());
        }
        let name = mangle(&function.name, tcx, &key.1);
        self.instances.push(Instance { name: name.clone(), origin: function.name.clone(), args: key.1.clone() });
        self.origins.push(origin);
        self.spans.push(span);
        self.queue.push_back(self.instances.len() - 1);
        self.keys.insert(key, self.instances.len() - 1);
        Some(name)
    }

    /// Type arguments of a call to `callee` seen at type `callee_ty`, `None` once reported.
    fn infer_type_args(&mut self, tcx: &TyCtx, callee: &HirFunction, callee_ty: TyId, span: Option<Span>) -> Option<Vec<TyId>> {
        let params = callee.params.iter().map(|p| p.ty).collect();
        let sig = GenericSig { name: &callee.name, generics: &callee.generics, params, ret: callee.return_ty, callable_rets: &callee.callable_rets };
        self.bind_signature(tcx, &sig, callee_ty, span)
    }

    /// Matches a generic signature against the call's concrete function type; the value of each
    /// of its parameters, `None` once reported.
    fn bind_signature(&mut self, tcx: &TyCtx, sig: &GenericSig<'_>, callee_ty: TyId, span: Option<Span>) -> Option<Vec<TyId>> {
        if sig.generics.is_empty() {
            return Some(Vec::new());
        }
        let mut out = vec![None; sig.generics.len()];
        let matched = match tcx.data(callee_ty) {
            TyData::Func { params: actual, ret: actual_ret, .. } => {
                sig.params.len() == actual.len()
                    && sig.params.iter().zip(actual).all(|(&p, &a)| bind(tcx, p, a, &mut out))
                    && bind(tcx, sig.ret, *actual_ret, &mut out)
                    && bind_callable_rets(tcx, sig.callable_rets, &mut out)
            }
            _ => false,
        };
        let missing = out.iter().position(Option::is_none);
        if !matched || missing.is_some() {
            let name = sig.name;
            let why = match missing {
                Some(index) if matched => format!(
                    "type parameter `{}` of `{name}` is not determined by its signature, which monomorphization does not support yet",
                    sig.generics[index]
                ),
                _ => format!("cannot determine the type arguments of this call to `{name}`"),
            };
            self.diagnostics.push(error(why, span));
            return None;
        }
        Some(out.into_iter().flatten().collect())
    }

    /// The instance of the impl method that a call of `Trait.method` at the concrete type
    /// `callee_ty` runs. Coherence leaves at most one impl whose header matches `Self` and the trait
    /// arguments, so this is a direct call; no table is consulted at run time. `None` when `name`
    /// is no trait method, or once an error is reported.
    fn resolve_trait_call(&mut self, tcx: &TyCtx, name: &str, callee_ty: TyId, span: Option<Span>) -> Option<String> {
        let hir = self.hir;
        let (trait_name, method) = name.split_once('.')?;
        let declared = find_trait_method(hir, trait_name, method)?;
        let call = self.bind_trait_call(tcx, name, declared, callee_ty, span)?;
        let Some((imp, impl_args)) = select_impl(hir, tcx, trait_name, &call) else {
            self.diagnostics.push(error(format!("no impl of `{trait_name}` for `{}`", tcx.display(call.self_ty)), span));
            return None;
        };
        let mut args = self.impl_arguments(trait_name, imp, impl_args, span)?;
        args.extend(call.method_args);
        let function = &imp.methods.iter().find(|(m, _)| m == method)?.1;
        let origin = *self.by_name.get(function.as_str())?;
        self.request_instance(tcx, origin, args, span)
    }

    /// `Self`, the trait's arguments and the method's own arguments of a call of a trait method.
    fn bind_trait_call(&mut self, tcx: &TyCtx, name: &str, declared: &HirTraitMethod, callee_ty: TyId, span: Option<Span>) -> Option<TraitCall> {
        let sig = GenericSig { name, generics: &declared.generics, params: declared.params.clone(), ret: declared.ret, callable_rets: &[] };
        let bound = self.bind_signature(tcx, &sig, callee_ty, span)?;
        // `bound` lists `Self`, then the trait's parameters, then the method's own.
        let trait_arity = declared.generics.len() - declared.own_generics;
        let (trait_args, method_args) = bound[1..].split_at(trait_arity - 1);
        Some(TraitCall { self_ty: bound[0], trait_args: trait_args.to_vec(), method_args: method_args.to_vec() })
    }

    /// The impl's own type arguments, all of which its header must determine; reported otherwise.
    fn impl_arguments(&mut self, trait_name: &str, imp: &HirImpl, found: Vec<Option<TyId>>, span: Option<Span>) -> Option<Vec<TyId>> {
        if let Some(index) = found.iter().position(Option::is_none) {
            let why = format!(
                "type parameter `{}` of an impl of `{trait_name}` is not determined by its type, which monomorphization does not support yet",
                imp.generics[index]
            );
            self.diagnostics.push(error(why, span));
            return None;
        }
        Some(found.into_iter().flatten().collect())
    }

    /// Points a call, construction or field access at the instance it now refers to.
    fn retarget_expr(&mut self, tcx: &TyCtx, e: &mut HirExpr) {
        match &mut e.kind {
            HirExprKind::Call { callee, .. } => {
                let (callee_ty, span) = (callee.ty, callee.span);
                let HirExprKind::Ident { name, use_kind } = &mut callee.kind else { return };
                // A call through a local closure value is not a call of the global function of that name.
                if *use_kind == hir::UseKind::Copy {
                    return;
                }
                let Some(&origin) = self.by_name.get(name.as_str()) else {
                    if let Some(instance) = self.resolve_trait_call(tcx, name, callee_ty, span) {
                        *name = instance;
                    }
                    return;
                };
                let hir = self.hir;
                let Some(args) = self.infer_type_args(tcx, &hir.functions[origin], callee_ty, span) else { return };
                if let Some(instance) = self.request_instance(tcx, origin, args, span) {
                    *name = instance;
                }
            }
            HirExprKind::ObjectConstruct { class_name, .. } => retarget_class(tcx, e.ty, class_name),
            HirExprKind::EnumConstruct { enum_name, .. } => {
                if let Some(name) = enum_instance_name(tcx, e.ty) {
                    *enum_name = name;
                }
            }
            HirExprKind::ObjectField { receiver, class_name, .. } => retarget_class(tcx, receiver.ty, class_name),
            _ => {}
        }
    }
}

/// A generic signature to match against a call: `Param(i)` in `params`/`ret` is `generics[i]`.
struct GenericSig<'s> {
    name: &'s str,
    generics: &'s [String],
    params: Vec<TyId>,
    ret: TyId,
    callable_rets: &'s [(TyId, TyId)],
}

/// The arguments of one call of a trait method, read off its concrete type.
struct TraitCall {
    self_ty: TyId,
    trait_args: Vec<TyId>,
    method_args: Vec<TyId>,
}

fn find_trait_method<'h>(hir: &'h HirProgram, trait_name: &str, method: &str) -> Option<&'h HirTraitMethod> {
    hir.traits.iter().find(|t| t.name == trait_name)?.methods.iter().find(|m| m.name == method)
}

/// The impl of `trait_name` whose header fits the call's `Self` and trait arguments, with the value
/// each of its parameters takes (`None` where the header does not determine it).
fn select_impl<'h>(hir: &'h HirProgram, tcx: &TyCtx, trait_name: &str, call: &TraitCall) -> Option<(&'h HirImpl, Vec<Option<TyId>>)> {
    hir.impls.iter().filter(|i| i.trait_name == trait_name).find_map(|i| {
        let mut out = vec![None; i.generics.len()];
        let fits = bind(tcx, i.self_ty, call.self_ty, &mut out)
            && i.trait_args.iter().zip(&call.trait_args).all(|(&pattern, &actual)| bind(tcx, pattern, actual, &mut out))
            && bind_callable_rets(tcx, &i.callable_rets, &mut out);
        fits.then_some((i, out))
    })
}

fn retarget_class(tcx: &TyCtx, ty: TyId, class_name: &mut String) {
    if let Some((def, args)) = tcx.class_args(ty).filter(|(_, args)| !too_big(tcx, args)) {
        *class_name = mangle(tcx.class_name(def), tcx, args);
    }
}

/// `TyCtx::record_name` for an instance: the name mono gives the `HirClass` of the object `ty` is,
/// or a borrow of (`Pair<i32,String>`, or just `Point` for a plain class). It reaches exactly as far
/// as `record_name`, so a managed `ArenaRef<Foo>` has none. Codegen looks layouts up by it.
pub(crate) fn class_instance_name(tcx: &TyCtx, ty: TyId) -> Option<String> {
    tcx.record_def(ty)?;
    let (def, args) = tcx.class_args(ty)?;
    Some(mangle(tcx.class_name(def), tcx, args))
}

/// The name mono gives the `HirEnum` of the enum value `ty` (`Option<i32>`, or just `Shape`).
pub(crate) fn enum_instance_name(tcx: &TyCtx, ty: TyId) -> Option<String> {
    let (def, args) = tcx.enum_args(ty)?;
    Some(mangle(tcx.class_name(def), tcx, args))
}

/// Whether the enum value `ty` holds a `Ref` or a closure, directly or through an enum field (nullables included).
/// MIR (what `return` copies) and codegen (how it copies) both ask this, so they cannot disagree (#338).
pub(crate) fn enum_holds_ref(tcx: &TyCtx, enums: &[crate::hir::HirEnum], ty: TyId) -> bool {
    fn walk(tcx: &TyCtx, enums: &[crate::hir::HirEnum], ty: TyId, depth: usize) -> bool {
        // By-value enum fields cannot cycle (a recursive enum goes through a `Ref`); the bound is a backstop.
        let Some(name) = enum_instance_name(tcx, ty).filter(|_| depth < 8) else { return false };
        let Some(decl) = enums.iter().find(|e| e.name == name) else { return false };
        decl.variants.iter().flat_map(|v| &v.fields).any(|f| tcx.is_managed_ref(f.ty) || tcx.is_callable(f.ty) || (tcx.enum_args(f.ty).is_some() && walk(tcx, enums, f.ty, depth + 1)))
    }
    walk(tcx, enums, ty, 0)
}

/// Specialises the program reachable from `main`. `report` is the sema output for `hir`
/// (one root per function, same order), and planning diagnostics come back as errors.
pub fn monomorphize(hir: &HirProgram, tcx: &mut TyCtx, report: &ArenaReport) -> Result<Mono, Vec<Diagnostic>> {
    monomorphize_from(hir, tcx, report, false, true, true)
}

/// [`monomorphize`] with every non-generic function as a root, not only `main`: codegen unit tests
/// emit helpers that `main` never calls.
#[cfg(test)]
pub(crate) fn monomorphize_every_function(hir: &HirProgram, tcx: &mut TyCtx, report: &ArenaReport) -> Result<Mono, Vec<Diagnostic>> {
    monomorphize_from(hir, tcx, report, true, true, true)
}

/// Every non-generic function as a root and no HIR escape check: the MIR escape analysis (#217) needs the
/// concrete program even when the HIR check rejects it.
#[doc(hidden)]
pub fn monomorphize_unchecked(hir: &HirProgram, tcx: &mut TyCtx, report: &ArenaReport) -> Result<Mono, Vec<Diagnostic>> {
    monomorphize_from(hir, tcx, report, true, false, true)
}

/// What `main` reaches (every non-generic function when there is no `main`), without the HIR escape check or the memory
/// plan: the concrete program the MIR analyses of `check` read.
pub(crate) fn specialise_for_analysis(hir: &HirProgram, tcx: &mut TyCtx, report: &ArenaReport) -> Result<Mono, Vec<Diagnostic>> {
    let has_main = hir.functions.iter().any(|f| f.name == "main");
    monomorphize_from(hir, tcx, report, !has_main, false, false)
}

/// `mir` is false when only the diagnostics are wanted (`check_instance_regions`): the plan is then not derived from MIR.
fn monomorphize_from(hir: &HirProgram, tcx: &mut TyCtx, report: &ArenaReport, every_function: bool, escape: bool, mir: bool) -> Result<Mono, Vec<Diagnostic>> {
    ensure_one_root_per_function(hir, report)?;

    let (collector, mut functions, classes, enums) = collect_from(hir, tcx, every_function)?;
    let mut report = collector.report_per_instance(report);
    lift::lift_closures(&mut functions, &mut report, tcx)?;
    let mut program = HirProgram { classes, enums, functions, traits: Vec::new(), impls: Vec::new() };
    debug_assert!(no_params_left(&mut program, tcx), "a type parameter or projection survived monomorphization");
    hir::number_nodes(&mut program);
    let mut mono = Mono { hir: program, report, memory_plan: MemoryPlan::default(), instances: collector.instances };
    plan_instances(&mut mono, tcx, escape, mir)?;
    Ok(mono)
}

/// The user-facing half of monomorphization: collects every instance reachable from `main` and the
/// class instances they use, and reports what cannot be specialised (an instance that makes an
/// ill-formed type, a parameter no signature determines, polymorphic recursion, `T??`).
/// `bork check` runs just this, so it agrees with `bork build` without the planning passes.
pub fn check_instances(hir: &HirProgram, tcx: &mut TyCtx) -> Vec<Diagnostic> {
    collect_instances(hir, tcx).err().unwrap_or_default()
}

/// The region half: runs `bork build`'s escape and memory planning on every instance, so `bork check`
/// rejects what the build would.
pub fn check_instance_regions(hir: &HirProgram, tcx: &mut TyCtx, report: &ArenaReport, escape: bool) -> Vec<Diagnostic> {
    monomorphize_from(hir, tcx, report, false, escape, false).err().unwrap_or_default()
}

fn collect_instances<'a>(hir: &'a HirProgram, tcx: &mut TyCtx) -> Result<Collected<'a>, Vec<Diagnostic>> {
    collect_from(hir, tcx, false)
}

type Collected<'a> = (Collector<'a>, Vec<HirFunction>, Vec<HirClass>, Vec<HirEnum>);

fn collect_from<'a>(hir: &'a HirProgram, tcx: &mut TyCtx, every_function: bool) -> Result<Collected<'a>, Vec<Diagnostic>> {
    let mut collector = Collector::new(hir);
    if every_function {
        for (index, _) in hir.functions.iter().enumerate().filter(|(_, f)| f.generics.is_empty()) {
            collector.request_instance(tcx, index, Vec::new(), None);
        }
    } else if let Some(&main) = collector.by_name.get("main") {
        collector.request_instance(tcx, main, Vec::new(), None);
    }
    let mut functions = collector.specialize_reachable_functions(tcx);
    let (classes, enums) = collector.instantiate_types(tcx, &mut functions);
    if collector.diagnostics.is_empty() {
        Ok((collector, functions, classes, enums))
    } else {
        Err(collector.diagnostics)
    }
}

/// The sema report was built from the generic program, so it must line up with its functions.
fn ensure_one_root_per_function(hir: &HirProgram, report: &ArenaReport) -> Result<(), Vec<Diagnostic>> {
    if report.roots.len() == hir.functions.len() {
        return Ok(());
    }
    let message = format!("HIR has {} functions, report has {}", hir.functions.len(), report.roots.len());
    Err(vec![error(message, None)])
}

impl<'a> Collector<'a> {
    fn new(hir: &'a HirProgram) -> Self {
        let mut by_name = HashMap::new();
        for (index, function) in hir.functions.iter().enumerate() {
            by_name.entry(function.name.as_str()).or_insert(index);
        }
        Collector {
            hir,
            by_name,
            keys: HashMap::new(),
            instances: Vec::new(),
            origins: Vec::new(),
            spans: Vec::new(),
            queue: VecDeque::new(),
            diagnostics: Vec::new(),
        }
    }

    /// Drains the worklist: every requested instance becomes a concrete function, and specialising
    /// it may request more. Returns the functions in instance order.
    fn specialize_reachable_functions(&mut self, tcx: &mut TyCtx) -> Vec<HirFunction> {
        let mut functions = Vec::new();
        while let Some(index) = self.queue.pop_front() {
            functions.push(self.specialize(tcx, index));
        }
        functions
    }

    /// A clone of the generic function behind instance `index`, with its type arguments
    /// substituted and its calls and class names pointing at other instances.
    fn specialize(&mut self, tcx: &mut TyCtx, index: usize) -> HirFunction {
        let instance = self.instances[index].clone();
        let mut function = self.hir.functions[self.origins[index]].clone();
        function.name = instance.name;
        function.generics = Vec::new();
        if !instance.args.is_empty() {
            self.substitute_type_arguments(tcx, &mut function, &instance.args, self.spans[index]);
        }
        hir::rewrite(&mut function.body, &mut |ty| ty, &mut |e| self.retarget_expr(tcx, e));
        function
    }

    /// Replaces `Param(i)` by `args[i]` in the signature and every type of the body.
    /// The instantiated types are checked too: `lower_type` lets a parameter through
    /// (`ArenaRef<T>`, `Vec<T>`), so `T = i32` would otherwise reach codegen as `ArenaRef<i32>`.
    fn substitute_type_arguments(
        &mut self,
        tcx: &mut TyCtx,
        function: &mut HirFunction,
        args: &[TyId],
        call_span: Option<Span>,
    ) {
        let (mut nested_nullable, mut ill_formed) = (false, Vec::<String>::new());
        let mut checked = HashSet::new();
        let (hir, mut unnormalized) = (self.hir, Vec::<String>::new());
        // A read of a `T` is a plain `Local`/`Shared` read (typeck cannot know `T` is a `Ref`); once `T` is a `Ref`
        // it must clone the handle like every other `Ref` read (`RefCopy`).
        // Stored-closure sites are keyed by post-order visit ordinal rather than `e.id`, because
        // `check_instances` runs before `hir::number_nodes` (when every `e.id` is `NodeId::DUMMY`).
        let mut generic_reads = HashSet::new();
        let mut stored_closure_sites = HashMap::new();
        let mut visit = 0usize;
        hir::rewrite(&mut function.body, &mut |ty| ty, &mut |e| {
            let at = visit;
            visit += 1;
            if matches!(e.kind, HirExprKind::Ident { use_kind: hir::UseKind::Local | hir::UseKind::Shared, .. }) && tcx.has_param(e.ty) {
                generic_reads.insert(e.id);
            }
            if let HirExprKind::Call { callee, args } = &e.kind {
                if let Some(method) = vec_store_method(tcx, callee, args)
                    .filter(|_| args.last().is_some_and(|arg| !tcx.is_callable(arg.ty)))
                {
                    stored_closure_sites.insert(at, method);
                }
            }
        });
        let mut substitute = |ty: TyId| {
            let ty = subst(tcx, ty, args).unwrap_or_else(|_| {
                nested_nullable = true;
                tcx.error()
            });
            let ty = normalize_projections(tcx, hir, ty).unwrap_or_else(|message| {
                unnormalized.push(message);
                tcx.error()
            });
            if checked.insert(ty) {
                ill_formed.extend(tcx.ill_formed(ty).filter(|rule| !ill_formed.contains(rule)));
            }
            ty
        };
        function.params.iter_mut().for_each(|param| param.ty = substitute(param.ty));
        function.return_ty = substitute(function.return_ty);
        hir::resolve_types(&mut function.body, &mut substitute);
        let mut stored_closure_errors = Vec::new();
        let mut visit = 0usize;
        hir::rewrite(&mut function.body, &mut |ty| ty, &mut |e| {
            let at = visit;
            visit += 1;
            if let HirExprKind::Ident { use_kind, .. } = &mut e.kind {
                if generic_reads.contains(&e.id) && tcx.is_handle_clone(e.ty) {
                    *use_kind = hir::UseKind::RefCopy;
                }
            }
            if let (Some(&method), HirExprKind::Call { args, .. }) = (stored_closure_sites.get(&at), &e.kind) {
                if let (Some(recv), Some(arg)) = (args.first(), args.last()) {
                    if tcx.is_callable(arg.ty)
                        && !tcx.is_captureless_closure(arg.ty)
                        && tcx.ill_formed(recv.ty).is_none()
                        && tcx.ill_formed(arg.ty).is_none()
                    {
                        stored_closure_errors.push((method, e.span));
                    }
                }
            }
        });
        if nested_nullable {
            let message = format!("type arguments of `{}` would make a nullable of a nullable", function.name);
            self.diagnostics.push(error(message, Some(function.name_span)));
        }
        unnormalized.dedup();
        for message in unnormalized {
            let span = call_span.or(Some(function.name_span));
            self.diagnostics.push(error(format!("`{}`: {message}", function.name), span).with_note(user_span(function.source, function.name_span), INSTANTIATED_FROM));
        }
        for rule in ill_formed {
            let span = call_span.or(Some(function.name_span));
            self.diagnostics.push(error(format!("`{}`: {rule}", function.name), span).with_note(user_span(function.source, function.name_span), INSTANTIATED_FROM));
        }
        for (method, site_span) in stored_closure_errors {
            let span = call_span.or(Some(function.name_span));
            let note_span = site_span.and_then(|s| user_span(function.source, s)).or_else(|| user_span(function.source, function.name_span));
            let message = format!("`{}`: {}", function.name, crate::typeck::STORED_CLOSURE_ERROR);
            self.diagnostics.push(error(message, span).with_note(note_span, format!("`{method}` stores a closure in this generic definition")));
        }
    }

    /// Plain classes and enums are kept; every one applied to type arguments in a signature, a body
    /// or a field becomes an instance, transitively through the fields of instances.
    fn instantiate_types(&mut self, tcx: &mut TyCtx, functions: &mut [HirFunction]) -> (Vec<HirClass>, Vec<HirEnum>) {
        let (mut seen, mut pending) = (HashSet::new(), Vec::new());
        for function in functions {
            function.params.iter().for_each(|param| class_instances(tcx, param.ty, &mut seen, &mut pending));
            class_instances(tcx, function.return_ty, &mut seen, &mut pending);
            hir::resolve_types(&mut function.body, &mut |ty| {
                class_instances(tcx, ty, &mut seen, &mut pending);
                ty
            });
        }
        let mut classes: Vec<HirClass> =
            self.hir.classes.iter().filter(|class| class.generics.is_empty()).cloned().collect();
        for field in classes.iter().flat_map(|class| &class.fields) {
            class_instances(tcx, field.ty, &mut seen, &mut pending);
        }
        let mut enums: Vec<HirEnum> = self.hir.enums.iter().filter(|e| e.generics.is_empty()).cloned().collect();
        let payloads = enums.iter().flat_map(|e| &e.variants).flat_map(|v| &v.fields);
        for field in payloads {
            class_instances(tcx, field.ty, &mut seen, &mut pending);
        }
        while let Some(ty) = pending.pop() {
            if matches!(tcx.data(ty), TyData::Enum(..)) {
                enums.extend(self.instantiate_enum(tcx, ty, &mut seen, &mut pending));
            } else {
                classes.extend(self.instantiate_class(tcx, ty, &mut seen, &mut pending));
            }
        }
        (classes, enums)
    }

    /// The concrete enum for `ty` (an enum applied to arguments); payloads may use further
    /// instances, which are pushed on `pending`.
    fn instantiate_enum(
        &mut self,
        tcx: &mut TyCtx,
        ty: TyId,
        seen: &mut HashSet<TyId>,
        pending: &mut Vec<TyId>,
    ) -> Option<HirEnum> {
        let TyData::Enum(def, args) = tcx.data(ty).clone() else { return None };
        if too_big(tcx, &args) {
            let message = format!("enum `{}` is instantiated with ever-growing types", tcx.class_name(def));
            self.diagnostics.push(error(message, None));
            return None;
        }
        let Some(generic) = self.hir.enums.iter().find(|e| e.name == tcx.class_name(def)) else {
            let message = format!("internal: no definition of enum `{}`", tcx.class_name(def));
            self.diagnostics.push(error(message, None));
            return None;
        };
        let variants = generic
            .variants
            .iter()
            .map(|variant| HirVariant {
                name: variant.name.clone(),
                fields: self.instantiate_fields(tcx, ty, &variant.fields, &args, "payload", seen, pending),
            })
            .collect();
        Some(HirEnum { name: mangle(tcx.class_name(def), tcx, &args), generics: Vec::new(), variants })
    }

    /// The concrete class for `ty` (a class applied to arguments); its fields may use further
    /// instances, which are pushed on `pending`.
    fn instantiate_class(
        &mut self,
        tcx: &mut TyCtx,
        ty: TyId,
        seen: &mut HashSet<TyId>,
        pending: &mut Vec<TyId>,
    ) -> Option<HirClass> {
        let TyData::Class(def, args) = tcx.data(ty).clone() else { return None };
        if too_big(tcx, &args) {
            let message = format!("class `{}` is instantiated with ever-growing types", tcx.class_name(def));
            self.diagnostics.push(error(message, None));
            return None;
        }
        let Some(generic) = self.hir.classes.iter().find(|class| class.name == tcx.class_name(def)) else {
            let message = format!("internal: no definition of class `{}`", tcx.class_name(def));
            self.diagnostics.push(error(message, None));
            return None;
        };
        let fields = self.instantiate_fields(tcx, ty, &generic.fields, &args, "field", seen, pending);
        Some(HirClass { name: mangle(tcx.class_name(def), tcx, &args), generics: Vec::new(), fields })
    }

    /// `fields` of the generic class or enum behind `ty`, with `args` substituted. Each type is
    /// checked, and the instances it uses are pushed on `pending`.
    fn instantiate_fields(
        &mut self,
        tcx: &mut TyCtx,
        ty: TyId,
        fields: &[HirClassField],
        args: &[TyId],
        what: &str,
        seen: &mut HashSet<TyId>,
        pending: &mut Vec<TyId>,
    ) -> Vec<HirClassField> {
        let mut out = Vec::new();
        for field in fields {
            let field_ty = subst(tcx, field.ty, args).unwrap_or_else(|_| {
                let message = format!("type arguments of `{}` would make a nullable of a nullable", tcx.display(ty));
                self.diagnostics.push(error(message, None));
                tcx.error()
            });
            if let Some(rule) = tcx.ill_formed(field_ty) {
                let message = format!("{what} `{}` of `{}`: {rule}", field.name, tcx.display(ty));
                self.diagnostics.push(error(message, None).with_note(user_span(field.source, field.span), "field of a generic type, declared here"));
            }
            class_instances(tcx, field_ty, seen, pending);
            out.push(HirClassField { name: field.name.clone(), ty: field_ty, span: field.span, source: field.source });
        }
        out
    }

    /// One report root per instance: the generic function's root, cloned and relabelled.
    fn report_per_instance(&self, generic: &ArenaReport) -> ArenaReport {
        let roots = self.origins.iter().zip(&self.instances).map(|(&origin, instance)| {
            let mut root = generic.roots[origin].clone();
            root.label = format!("fun {}", instance.name);
            root
        });
        ArenaReport { roots: roots.collect() }
    }
}

/// Ownership and memory planning, now on concrete types: escape, the memory plan and the codegen push
/// stamps. A failure here is not a user error (the generic body was already accepted).
///
/// The plan and the push flags are derived from MIR (RFC 0006 M4b, `mir::plan`).
fn plan_instances(mono: &mut Mono, tcx: &TyCtx, escape: bool, mir: bool) -> Result<(), Vec<Diagnostic>> {
    let mut diagnostics = Vec::new();
    if escape {
        for function in &mono.hir.functions {
            crate::escape::check_function(function, tcx, &mut diagnostics);
        }
    }
    if mir {
        match crate::mir::build::build_program_for_planner(mono, tcx) {
            Ok(bodies) => {
                mono.memory_plan = crate::mir::plan::derive_memory_plan(&bodies, tcx);
                for (root, body) in mono.report.roots.iter_mut().zip(&bodies) {
                    crate::mir::plan::stamp_push(root, &crate::mir::plan::derive_push(body, &bodies));
                }
            }
            // A program MIR cannot lower (closure, `move` of a class object, `==` on objects) keeps the empty plan. It must
            // not fail here: `codegen_gate::gate` needs this `Mono` to report the named capability, and it (and `bork build`)
            // rejects the program before anything reads the plan (every `programs/build` sample lowers, tests/mir_plan.rs).
            Err(crate::mir::build::BuildError::Unsupported(_) | crate::mir::build::BuildError::Unlowered { .. }) => {}
            Err(crate::mir::build::BuildError::Internal(message)) => diagnostics.push(error(format!("internal error: MIR: {message}"), None)),
        }
    }
    if diagnostics.is_empty() { Ok(()) } else { Err(diagnostics) }
}

/// Whether no type of `program` mentions a type parameter.
fn no_params_left(program: &mut HirProgram, tcx: &TyCtx) -> bool {
    let mut clean = true;
    let mut check = |ty: TyId| {
        clean &= !tcx.has_param(ty) && !tcx.has_projection(ty);
        ty
    };
    for class in &program.classes {
        class.fields.iter().for_each(|field| {
            check(field.ty);
        });
    }
    for variant in program.enums.iter().flat_map(|e| &e.variants) {
        variant.fields.iter().for_each(|field| {
            check(field.ty);
        });
    }
    for function in &mut program.functions {
        function.params.iter().for_each(|param| {
            check(param.ty);
        });
        check(function.return_ty);
        hir::resolve_types(&mut function.body, &mut check);
    }
    clean
}

#[cfg(test)]
mod tests;
