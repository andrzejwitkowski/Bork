pub(crate) mod captures;
mod coherence;
mod env;
mod exhaustive;
mod expr;
mod generics;
mod lower;
pub(crate) mod move_caps;
mod solve;
mod stmt;
mod traits;

use std::collections::{HashMap, HashSet};

use crate::ast::{Function, Program};
use crate::diag::{Diagnostic, Phase, Severity};
use crate::defs::{DefId, DefTable};
use crate::hir::{HirClass, HirClassField, HirEnum, HirFunction, HirParam, HirProgram, HirVariant};
use crate::span::{AstId, Span};
use crate::ty::{FnSig, FnSigs, TyCtx, TyId};

use env::{ClassFieldInfo, ClassInfo, ClassTable, EnumInfo, EnumTable, Env, PendingParam, VariantInfo};
use lower::lower_type;
pub(crate) use expr::vec::STORED_CLOSURE_ERROR;

/// Types used by sema, keyed by the AST node of a declaration name or field assignment.
pub type NodeTypes = HashMap<AstId, TyId>;

/// What a bare member name or a method-call callee resolved to.
#[derive(Debug, Clone, PartialEq)]
pub enum MemberRef {
    /// Bare `name` inside a method, read or assigned through `this`.
    Field { class: String, name: String, index: usize, ty: TyId },
    /// `recv.name` on a class value, with the field's type as seen through the receiver (type arguments applied).
    ObjectField { class: String, name: String, ty: TyId },
    /// `recv.m(..)` / bare `m(..)` call, or a method declaration name.
    Method { class: String, name: String, signature: String },
    /// Global constant, at its declaration name and at each use.
    Constant { name: String, ty: TyId, value: String },
}

/// Member resolutions keyed by the AST node of a bare name, a `recv.m` callee, or a method name.
pub type MemberResolutions = HashMap<AstId, MemberRef>;

/// Call classification emitted once by `typeck` (`INV-12`, `INV-3.5a`) and consumed by `sema`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CallEntry {
    /// Direct call (function, method, constructor, variant, builtin).
    Direct,
    /// Call through a value (local binding, parameter, explicit or bare callable field).
    Value(CallEffect),
    /// Call with a type error in `typeck`; `sema` walks arguments for recovery without cascading.
    Poisoned,
}

/// Settled ownership effect of one value call (`CallClosure`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CallEffect {
    /// True only when calling a non-field value whose contract is `ClosureKind::FnOnce` (including `F: FnOnce`).
    pub consumes_callee: bool,
    /// Settled parameter types (`TyId` = 4 bytes each, preserving full nested-array/ref/borrow fidelity).
    pub param_tys: Vec<TyId>,
}

/// Single source of truth for ownership effects computed in `typeck::settle_body` for `sema`.
#[derive(Debug, Clone, Default)]
pub struct OwnershipEffects {
    /// Keyed by the unique `AstId` of `Expr::Call`'s `callee` (`Ident` or `Field`).
    pub calls: HashMap<AstId, CallEntry>,
    /// Value-read `Expr::Ident` AST ids that move their name: the settled type is `FnOnce` or `FnMut` (or bounded so).
    pub fn_once_idents: HashSet<AstId>,
    /// Plain closure `AstId`s -> outer `FnOnce` or `FnMut` capture names consumed `InPlace` by constructing the closure.
    pub closure_consumed_captures: HashMap<AstId, Vec<String>>,
    /// Plain closure `AstId`s -> outer `FnMut` capture names the closure only views: they cannot be moved afterwards.
    pub closure_viewed_captures: HashMap<AstId, Vec<String>>,
}

impl OwnershipEffects {
    fn extend(&mut self, other: OwnershipEffects) {
        self.calls.extend(other.calls);
        self.fn_once_idents.extend(other.fn_once_idents);
        self.closure_consumed_captures.extend(other.closure_consumed_captures);
        self.closure_viewed_captures.extend(other.closure_viewed_captures);
    }
}

#[cfg(test)]
#[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
pub(crate) struct LateInferWork {
    pub hir_nodes_rescanned: usize,
    pub summaries_processed: usize,
    pub captures_rechecked: usize,
    pub contracts_propagated: usize,
    pub demands_checked: usize,
    pub edges_processed: usize,
    pub fn_bound_index_entries_scanned: usize,
    pub fn_bound_lookups: usize,
    pub ty_resolutions: usize,
}

#[cfg(test)]
thread_local! {
    pub(crate) static LATE_INFER_WORK: std::cell::Cell<LateInferWork> = const {
        std::cell::Cell::new(LateInferWork {
            hir_nodes_rescanned: 0,
            summaries_processed: 0,
            captures_rechecked: 0,
            contracts_propagated: 0,
            demands_checked: 0,
            edges_processed: 0,
            fn_bound_index_entries_scanned: 0,
            fn_bound_lookups: 0,
            ty_resolutions: 0,
        })
    };
}

#[cfg(test)]
pub(crate) fn reset_late_infer_work() {
    LATE_INFER_WORK.set(LateInferWork::default());
}

#[cfg(test)]
pub(crate) fn late_infer_work() -> LateInferWork {
    LATE_INFER_WORK.get()
}

/// Everything typeck produces. `tcx` owns the ids in the HIR's `TyId` fields and outlives typeck.
pub struct Typeck {
    pub hir: HirProgram,
    pub node_tys: NodeTypes,
    pub members: MemberResolutions,
    /// Binding names of `if val`s over an `Option` that were checked as a `when`; sema walks those as a `when`.
    pub option_if_vals: HashSet<AstId>,
    pub effects: OwnershipEffects,
    pub diagnostics: Vec<Diagnostic>,
    pub tcx: TyCtx,
}

pub fn check(program: &Program) -> (HirProgram, NodeTypes, Vec<Diagnostic>) {
    let Typeck { hir, node_tys, diagnostics, .. } = check_with_members(program);
    (hir, node_tys, diagnostics)
}

pub fn check_with_members(program: &Program) -> Typeck {
    let mut diagnostics = Vec::new();
    let defs = DefTable::build(program);
    let mut tcx = TyCtx::new(&defs);
    let constants = crate::constants::collect_into(program, &defs, &mut tcx, &mut diagnostics);
    report_function_clashes(program, &defs, &mut diagnostics);

    let (mut classes, enums) = declare_types(program, &defs, &mut tcx, &mut diagnostics);
    let (trait_infos, impls) = declare_traits(program, &defs, &mut tcx, &mut diagnostics);

    let mut members = constant_members(&constants);
    let mut fun_sigs = collect_fun_sigs(program, &defs, &trait_infos, &mut tcx, &mut diagnostics);
    collect_method_sigs(program, &defs, &trait_infos, &mut tcx, &mut classes, &mut fun_sigs, &mut members, &mut diagnostics);
    fun_sigs.extend(impls.values().flatten().flat_map(|info| info.sigs.iter().map(|(id, sig)| (*id, sig.clone()))));

    let mut node_tys = NodeTypes::new();
    let mut option_if_vals = HashSet::new();
    let mut effects = OwnershipEffects::default();
    let functions = {
        let mut checker = FunctionChecker {
            defs: &defs,
            fun_sigs: &fun_sigs,
            classes: &classes,
            enums: &enums,
            traits: &trait_infos,
            impls: &impls,
            constants: &constants,
            tcx: &mut tcx,
            diagnostics: &mut diagnostics,
            node_tys: &mut node_tys,
            members: &mut members,
            option_if_vals: &mut option_if_vals,
            effects: &mut effects,
        };
        check_bodies(&mut checker, program, &defs, &impls)
    };

    let (hir_traits, hir_impls) = traits::hir_signatures(program, &defs, &trait_infos, &impls, &mut tcx);
    Typeck {
        hir: HirProgram {
            classes: lower_classes(program, &defs, &classes),
            enums: lower_enums(program, &defs, &enums),
            functions,
            traits: hir_traits,
            impls: hir_impls,
        },
        node_tys,
        members,
        option_if_vals,
        effects,
        diagnostics,
        tcx,
    }
}

/// Redeclared or builtin-named top-level functions.
fn report_function_clashes(program: &Program, defs: &DefTable, diagnostics: &mut Vec<Diagnostic>) {
    for index in 0..program.functions.len() {
        diagnostics.extend(defs.diagnostics(defs.fn_id(index), |_| true));
    }
}

/// Classes and enums: their type parameters, fields, variants and by-value layouts.
fn declare_types(
    program: &Program,
    defs: &DefTable,
    tcx: &mut TyCtx,
    diagnostics: &mut Vec<Diagnostic>,
) -> (ClassTable, EnumTable) {
    generics::validate(program, defs, diagnostics);
    let classes = build_classes(program, defs, tcx, diagnostics);
    let enums = build_enums(program, defs, tcx, diagnostics);
    validate_owned_layouts(&classes, &enums, tcx, diagnostics);
    (classes, enums)
}

/// Traits, then the impls of them, then the check that no two impls overlap.
fn declare_traits(
    program: &Program,
    defs: &DefTable,
    tcx: &mut TyCtx,
    diagnostics: &mut Vec<Diagnostic>,
) -> (HashMap<DefId, traits::TraitInfo>, traits::ImplTable) {
    let trait_infos = traits::build_traits(program, defs, tcx, diagnostics);
    let mut impls = traits::build_impls(program, defs, &trait_infos, tcx, diagnostics);
    coherence::check_overlaps(&mut impls, defs, tcx, diagnostics);
    (trait_infos, impls)
}

/// Global constants, recorded at their declaration name for sema and the language server.
fn constant_members(constants: &crate::constants::ConstantTable) -> MemberResolutions {
    constants.iter().map(|(name, constant)| (constant.id.numbered(), constant.member(name))).collect()
}

/// Every function body, in the order sema numbers its roots: top-level functions, then methods
/// class by class, then impl methods impl by impl.
fn check_bodies(
    checker: &mut FunctionChecker<'_>,
    program: &Program,
    defs: &DefTable,
    impls: &traits::ImplTable,
) -> Vec<HirFunction> {
    let mut functions: Vec<HirFunction> = program
        .functions
        .iter()
        .filter(|function| !crate::builtins::is_intrinsic(&function.name))
        .map(|function| check_function(checker, function, None))
        .collect();
    // An intrinsic class has no bodies to check: the compiler supplies its methods.
    for class in program.user_classes() {
        let owner = defs.lookup_class(&class.name).expect("every class is registered");
        for method in &class.methods {
            functions.push(check_function(checker, method, Some(Owner::Class(owner))));
        }
    }
    functions.extend(check_impl_methods(checker, program, defs, impls));
    functions
}

/// The bodies of impl methods, in source order (the table is a map, so sort by index).
fn check_impl_methods(
    checker: &mut FunctionChecker<'_>,
    program: &Program,
    defs: &DefTable,
    impls: &traits::ImplTable,
) -> Vec<HirFunction> {
    let mut infos: Vec<&traits::ImplInfo> = impls.values().flatten().collect();
    infos.sort_by_key(|info| info.index);
    let mut functions = Vec::new();
    for info in infos {
        for method in &program.impls[info.index].methods {
            let Some(&method_id) = info.methods.get(&method.name) else { continue };
            // Only methods whose header matched the trait have a signature; the rest are reported already.
            if !info.sigs.contains_key(&method_id) {
                continue;
            }
            let name = traits::impl_method_name(&defs.get(info.trait_id).name, info.index, &method.name);
            let owner = Owner::Impl { method: method_id, name, self_ty: info.self_ty, generics: info.generics.clone() };
            functions.push(check_function(checker, method, Some(owner)));
        }
    }
    functions
}

fn lower_classes(program: &Program, defs: &DefTable, classes: &ClassTable) -> Vec<HirClass> {
    program
        .user_classes()
        .filter_map(|class| classes.get(&defs.lookup_class(&class.name)?))
        .map(|class| HirClass {
            name: class.name.clone(),
            generics: class.generics.clone(),
            fields: class
                .fields
                .iter()
                .map(|field| HirClassField { name: field.name.clone(), ty: field.ty, span: field.span, source: None })
                .collect(),
        })
        .collect()
}

fn lower_enums(program: &Program, defs: &DefTable, enums: &EnumTable) -> Vec<HirEnum> {
    program
        .enums
        .iter()
        .enumerate()
        .filter_map(|(index, e)| enums.get(&defs.enum_id(index)).filter(|info| info.name == e.name.name))
        .map(|e| HirEnum {
            name: e.name.clone(),
            generics: e.generics.clone(),
            variants: e
                .variants
                .iter()
                .map(|variant| HirVariant {
                    name: variant.name.clone(),
                    fields: variant
                        .fields
                        .iter()
                        .map(|f| HirClassField { name: f.name.clone(), ty: f.ty, span: f.span, source: None })
                        .collect(),
                })
                .collect(),
        })
        .collect()
}

fn build_classes(
    program: &Program,
    defs: &DefTable,
    tcx: &mut TyCtx,
    diagnostics: &mut Vec<Diagnostic>,
) -> ClassTable {
    let mut classes = ClassTable::new();
    for (index, e) in program.enums.iter().enumerate() {
        diagnostics.extend(defs.diagnostics(defs.enum_id(index), |_| true));
        for variant in 0..e.variants.len() {
            diagnostics.extend(defs.diagnostics(defs.variant_id(index, variant), |_| true));
        }
    }
    for (index, class) in program.classes.iter().enumerate() {
        use crate::defs::Clash;
        diagnostics.extend(defs.diagnostics(defs.class_id(index), |c| {
            matches!(c, Clash::ClassBuiltinType | Clash::ClassDuplicate)
        }));
        // A duplicate name keeps the first declaration.
        let id = defs.lookup_class(&class.name).expect("every class is registered");
        classes.entry(id).or_insert_with(|| ClassInfo {
            id,
            name: class.name.clone(),
            fields: Vec::new(),
            methods: HashMap::new(),
            generics: generics::names(&class.generics, &[]),
            opaque: class.opaque,
            unsafe_methods: HashSet::new(),
        });
    }
    let mut filled = HashSet::new();
    for class in &program.classes {
        let id = defs.lookup_class(&class.name).expect("every class is registered");
        if !filled.insert(id) {
            continue;
        }
        let mut field_names = HashSet::new();
        let scope = generics::scope(&class.generics, &[]);
        let fields = class
            .fields
            .iter()
            .map(|field| {
                if !field_names.insert(field.name.name.clone()) {
                    diagnostics.push(type_error(
                        format!(
                            "duplicate field `{}` in class `{}`",
                            field.name.name, class.name
                        ),
                        Some(field.name.span),
                    ));
                }
                // shortcut: borrow fields are rejected, allow them once aggregate lifetimes are tracked.
                if field.ty.is_reference() {
                    diagnostics.push(type_error(
                        "borrowed references cannot be stored in class fields",
                        Some(field.name.span),
                    ));
                }
                ClassFieldInfo {
                    name: field.name.name.clone(),
                    ty: lower_type(&field.ty, defs, &scope, tcx, diagnostics, Some(field.name.span), class.prelude),
                    span: field.name.span,
                }
            })
            .collect();
        if let Some(info) = classes.get_mut(&id) {
            info.fields = fields;
        }
    }
    classes
}

/// Lowers every variant payload. A rejected or duplicate enum keeps the first declaration only.
fn build_enums(program: &Program, defs: &DefTable, tcx: &mut TyCtx, diagnostics: &mut Vec<Diagnostic>) -> EnumTable {
    let mut enums = EnumTable::new();
    for (index, e) in program.enums.iter().enumerate() {
        let id = defs.enum_id(index);
        if defs.lookup_enum(&e.name.name) != Some(id) {
            continue;
        }
        let scope = generics::scope(&e.generics, &[]);
        let variants = e
            .variants
            .iter()
            .map(|variant| {
                let mut field_names = HashSet::new();
                let fields = variant
                    .fields
                    .iter()
                    .map(|field| {
                        if !field_names.insert(field.name.name.clone()) {
                            diagnostics.push(type_error(
                                format!("duplicate field `{}` in variant `{}.{}`", field.name.name, e.name.name, variant.name.name),
                                Some(field.name.span),
                            ));
                        }
                        if field.ty.is_reference() {
                            diagnostics.push(type_error(
                                "borrowed references cannot be stored in enum payloads",
                                Some(field.name.span),
                            ));
                        }
                        ClassFieldInfo {
                            name: field.name.name.clone(),
                            ty: lower_type(&field.ty, defs, &scope, tcx, diagnostics, Some(field.name.span), false),
                            span: field.name.span,
                        }
                    })
                    .collect();
                VariantInfo { name: variant.name.name.clone(), fields }
            })
            .collect();
        enums.insert(id, EnumInfo { id, name: e.name.name.clone(), variants, generics: generics::names(&e.generics, &[]) });
    }
    enums
}

fn collect_fun_sigs(
    program: &Program,
    defs: &DefTable,
    traits: &HashMap<DefId, traits::TraitInfo>,
    tcx: &mut TyCtx,
    diagnostics: &mut Vec<Diagnostic>,
) -> FnSigs {
    let mut fun_sigs = FnSigs::new();
    for function in program
        .functions
        .iter()
        .filter(|function| !crate::builtins::is_intrinsic(&function.name))
    {
        let scope = generics::scope(&[], &function.generics);
        let params = function
            .params
            .iter()
            .map(|param| lower_type(&param.ty, defs, &scope, tcx, diagnostics, Some(param.name.span), function.prelude))
            .collect();
        let ret = lower_type(&function.return_type, defs, &scope, tcx, diagnostics, Some(function.name_span), function.prelude);
        // Redeclared names share one id; the last declaration wins.
        let id = defs.lookup_fn(&function.name).expect("every function is registered");
        let mut sig = FnSig::new(params, ret);
        sig.generics = scope.iter().map(|(_, idx)| *idx).collect();
        sig.generic_names = scope.iter().map(|(name, _)| name.clone()).collect();
        (sig.predicates, sig.proj_predicates) =
            traits::lower_bounds(&function.generics, &scope, defs, traits, tcx, diagnostics);
        traits::qualify_sig(&mut sig, traits, tcx, Some(function.name_span), diagnostics, defs);
        fun_sigs.insert(id, sig);
    }
    for (name, sig) in crate::builtins::signatures(tcx) {
        let id = defs.lookup_intrinsic(name).expect("every builtin is registered");
        fun_sigs.insert(id, sig);
    }
    for index in 0..program.classes.len() {
        diagnostics.extend(defs.diagnostics(defs.class_id(index), |c| c == crate::defs::Clash::ClassFn));
    }
    fun_sigs
}

/// Registers each method with a leading `this: &C` parameter.
fn collect_method_sigs(
    program: &Program,
    defs: &DefTable,
    traits: &HashMap<DefId, traits::TraitInfo>,
    tcx: &mut TyCtx,
    classes: &mut ClassTable,
    fun_sigs: &mut FnSigs,
    members: &mut MemberResolutions,
    diagnostics: &mut Vec<Diagnostic>,
) {
    for (class_index, class) in program.classes.iter().enumerate() {
        for (method_index, method) in class.methods.iter().enumerate() {
            let method_id = defs.method_id(class_index, method_index);
            diagnostics.extend(defs.diagnostics(method_id, |_| true));
            let owner = defs.get(method_id).owner.expect("a method has an owner class");
            // A duplicate method resolves to the first declaration, which already has a signature.
            let key = defs.lookup_method(owner, &method.name).expect("every method is registered");
            if fun_sigs.contains_key(&key) {
                continue;
            }
            let scope = generics::scope(&class.generics, &method.generics);
            let params: Vec<TyId> = method
                .params
                .iter()
                .map(|param| lower_type(&param.ty, defs, &scope, tcx, diagnostics, Some(param.name.span), method.prelude))
                .collect();
            let return_ty = lower_type(&method.return_type, defs, &scope, tcx, diagnostics, Some(method.name_span), method.prelude);
            let shown_params: Vec<String> = method
                .params
                .iter()
                .zip(&params)
                .map(|(param, ty)| format!("{}: {}", param.name.name, tcx.display(*ty)))
                .collect();
            let signature = format!(
                "fun {}.{}({}): {}",
                class.name,
                method.name,
                shown_params.join(", "),
                tcx.display(return_ty)
            );
            let identity = tcx.identity_args(class.generics.len());
            let class_ty = tcx.class(owner, identity);
            let this_ty = traits::receiver_ty(tcx, class_ty, method.receiver_move);
            let mut sig = FnSig::new(std::iter::once(this_ty).chain(params).collect(), return_ty);
            sig.generics = scope.iter().map(|(_, idx)| *idx).collect();
            sig.generic_names = scope.iter().map(|(name, _)| name.clone()).collect();
            (sig.predicates, sig.proj_predicates) =
                traits::lower_bounds(&method.generics, &scope, defs, traits, tcx, diagnostics);
            traits::qualify_sig(&mut sig, traits, tcx, Some(method.name_span), diagnostics, defs);
            fun_sigs.insert(key, sig);
            if let Some(info) = classes.get_mut(&owner) {
                info.methods.insert(key, signature.clone());
                if method.unsafe_ {
                    info.unsafe_methods.insert(key);
                }
            }
            members.insert(
                method.id.numbered(),
                MemberRef::Method {
                    class: class.name.clone(),
                    name: method.name.clone(),
                    signature,
                },
            );
        }
    }
}

/// What checking any function body reads (the program's tables) and writes to (the type interner,
/// the diagnostics and the per-node results).
struct FunctionChecker<'a> {
    defs: &'a DefTable,
    fun_sigs: &'a FnSigs,
    classes: &'a ClassTable,
    enums: &'a EnumTable,
    traits: &'a HashMap<DefId, traits::TraitInfo>,
    impls: &'a traits::ImplTable,
    constants: &'a crate::constants::ConstantTable,
    tcx: &'a mut TyCtx,
    diagnostics: &'a mut Vec<Diagnostic>,
    node_tys: &'a mut NodeTypes,
    members: &'a mut MemberResolutions,
    option_if_vals: &'a mut HashSet<AstId>,
    effects: &'a mut OwnershipEffects,
}

/// What a method belongs to: a class, or an `impl Trait for Type` block.
#[derive(Clone)]
enum Owner {
    Class(DefId),
    Impl { method: DefId, name: String, self_ty: TyId, generics: Vec<String> },
}

fn check_function(checker: &mut FunctionChecker<'_>, function: &Function, owner: Option<Owner>) -> HirFunction {
    let FunctionChecker { defs, fun_sigs, classes, enums, traits, impls, constants, tcx, diagnostics, node_tys, members, option_if_vals, effects } = checker;
    let (signature, name, generics) = function_header(defs, fun_sigs, classes, function, owner.as_ref());
    tcx.set_param_names(generics.clone());
    let mut env = Env::new(defs, tcx, fun_sigs, classes, enums, traits, impls, constants);
    // The signature's `T::Item` is normalized against the function's own bounds.
    env.param_env = signature.predicates.clone();
    env.proj_env = signature.proj_predicates.clone();
    let mut signature = signature;
    let callable_rets = traits::callable_rets(env.tcx, &signature.predicates);
    let span = Some(function.name_span);
    signature.params = signature.params.iter().map(|&p| solve::normalize(&mut env, p, span)).collect();
    signature.ret = solve::normalize(&mut env, signature.ret, span);
    let return_ty = signature.ret;
    let params = enter_function(&mut env, function, owner.as_ref(), &generics, signature);
    let mut body = check_body(&mut env, function, return_ty);
    if env.has_implicit_move {
        move_caps::resolve_implicit_move_captures(&mut body, &params, &env.source_moves);
    }
    let body = settle_body(&mut env, body);
    env.tcx.set_param_names(Vec::new());
    diagnostics.append(&mut env.diagnostics);
    node_tys.extend(std::mem::take(&mut env.node_tys));
    members.extend(std::mem::take(&mut env.members));
    option_if_vals.extend(std::mem::take(&mut env.option_if_vals));
    effects.extend(std::mem::take(&mut env.effects));
    HirFunction {
        name,
        generics,
        name_span: function.name_span,
        source: None,
        params,
        env_params: None,
        env_modes: Vec::new(),
        return_ty,
        callable_rets,
        body,
    }
}

/// The collected signature, the HIR name and the type parameter names in scope of `function`.
fn function_header(
    defs: &DefTable,
    fun_sigs: &FnSigs,
    classes: &ClassTable,
    function: &Function,
    owner: Option<&Owner>,
) -> (FnSig<TyId>, String, Vec<String>) {
    let (def, name, generics) = match owner {
        Some(Owner::Impl { method, name, generics, .. }) => {
            // The impl's parameters come first, then the method's own, as in its signature.
            let own = function.generics.iter().map(|param| param.name.name.clone());
            (Some(*method), name.clone(), generics.iter().cloned().chain(own).collect())
        }
        Some(Owner::Class(class)) => {
            // The owner class's parameters come first, as in the method signature.
            let generics = classes.get(class).map_or(&[][..], |info| &info.generics[..]).iter().cloned();
            let generics = generics.chain(function.generics.iter().map(|param| param.name.name.clone())).collect();
            (defs.lookup_method(*class, &function.name), format!("{}.{}", defs.get(*class).name, function.name), generics)
        }
        None => {
            let generics = function.generics.iter().map(|param| param.name.name.clone()).collect();
            (defs.lookup_fn(&function.name), function.name.clone(), generics)
        }
    };
    let def = def.expect("every function and method is registered");
    let signature = fun_sigs.get(&def).cloned().expect("signature was collected for every function");
    (signature, name, generics)
}

/// Puts the function's type parameters, bounds, `this` and parameters in scope; returns the HIR params.
fn enter_function(
    env: &mut Env<'_>,
    function: &Function,
    owner: Option<&Owner>,
    generics: &[String],
    signature: FnSig<TyId>,
) -> Vec<HirParam> {
    env.param_env = signature.predicates;
    env.rebuild_fn_bounds();
    match owner {
        Some(Owner::Class(class)) => env.self_class = Some(*class),
        // Only a class has fields to reach by bare name; an enum impl still has `this`.
        Some(Owner::Impl { self_ty, .. }) => env.self_class = env.tcx.record_def(*self_ty),
        None => {}
    }
    env.tparams = generics.iter().enumerate().map(|(i, name)| (name.clone(), crate::ty::ParamIdx(i as u32))).collect();
    let mut param_tys = signature.params;
    let mut params = Vec::new();
    if owner.is_some() {
        let this_ty = param_tys.remove(0);
        let borrowed = env.tcx.is_ref(this_ty);
        env.bind("this".to_string(), crate::ast::BindingKind::Val, this_ty, borrowed);
        params.push(HirParam { kind: crate::ast::BindingKind::Val, name: "this".to_string(), ty: this_ty });
    }
    params.extend(bind_params(function, param_tys, env));
    params
}

fn check_body(env: &mut Env<'_>, function: &Function, return_ty: TyId) -> crate::hir::HirBlock {
    let outer_unsafe = std::mem::replace(&mut env.unsafe_depth, usize::from(function.unsafe_));
    let outer_prelude = std::mem::replace(&mut env.in_prelude, function.prelude);
    let body = stmt::check_block(&function.body, return_ty, env, false);
    env.unsafe_depth = outer_unsafe;
    env.in_prelude = outer_prelude;
    let unit = env.tcx.unit();
    if return_ty != unit && !stmt::block_always_returns(&body) {
        env.error(
            format!("function must return a value of type {} on all paths", env.show(return_ty)),
            None,
        );
    }
    body
}

/// End of a body: default literals, solve what bounds can be solved, report what is still unknown,
/// replace every inference variable in the HIR by its type, incrementally propagate late closure
/// contracts (`O(V + E)` without re-scanning HIR), settle uses, and materialize `OwnershipEffects`.
fn settle_body(env: &mut Env<'_>, mut body: crate::hir::HirBlock) -> crate::hir::HirBlock {
    // Defaulting happens once, here; after it no literal variable remains.
    env.infcx.default_literals(env.tcx);
    solve::select_where_possible(env);
    report_uninferred(env);
    solve::report_unsolved(env);

    // Fold any unification closure demands (`Closure <= Func { kind }`) into `closure_kind_demands`.
    let unify_demands: Vec<(u32, crate::ty::ClosureKind)> = env.infcx.closure_demands().to_vec();
    for (cid, need) in unify_demands {
        env.record_closure_demand(cid, need, None);
    }

    let (infcx, tcx, errors) = (&env.infcx, &mut *env.tcx, &mut env.diagnostics);
    let mut settle = |ty: TyId| {
        #[cfg(test)]
        LATE_INFER_WORK.with(|w| {
            let mut v = w.get();
            v.ty_resolutions += 1;
            w.set(v);
        });
        match infcx.resolve(tcx, ty) {
            Ok(ty) => {
                // After an error a variable may stay free (a failed unify binds nothing).
                debug_assert!(!errors.is_empty() || !has_infer(tcx, ty), "unresolved inference variable reached HIR");
                ty
            }
            Err(_) => {
                errors.push(type_error("a type argument would make a nullable of a nullable", None));
                tcx.error()
            }
        }
    };
    crate::hir::resolve_types(&mut body, &mut settle);
    env.node_tys.values_mut().for_each(|ty| *ty = settle(*ty));

    // Resolve types stored in `closure_summaries`, `pending_calls`, and `ident_nodes` once.
    for summary in &mut env.closure_summaries {
        for cap in &mut summary.captures {
            cap.ty = settle(cap.ty);
        }
        for fc in &mut summary.field_calls {
            fc.field_ty = settle(fc.field_ty);
        }
    }
    let mut pending_calls = std::mem::take(&mut env.pending_calls);
    for call in pending_calls.values_mut() {
        if let env::PendingCall::Value { callee_ty, param_tys, .. } = call {
            *callee_ty = settle(*callee_ty);
            for p in param_tys.iter_mut() {
                *p = settle(*p);
            }
        }
    }
    let mut ident_nodes = std::mem::take(&mut env.ident_nodes);
    for (_, ty) in &mut ident_nodes {
        *ty = settle(*ty);
    }

    // `env.param_env` is immutable after `enter_function`, so `env.fn_bounds` is exact here (`P0-2`).
    debug_assert!(env.param_env.iter().all(|p| !has_infer(env.tcx, p.self_ty)));
    let mut updated_modes = propagate_late_closure_summaries(env);

    // Single existing HIR rewrite pass: apply any updated capture modes and settle every `UseKind`.
    let fn_bounds = &env.fn_bounds;
    let tcx_ref: &TyCtx = env.tcx;
    let is_fnonce = |ty: TyId| -> bool {
        #[cfg(test)]
        LATE_INFER_WORK.with(|w| {
            let mut v = w.get();
            v.fn_bound_lookups += 1;
            w.set(v);
        });
        tcx_ref.is_fnonce(ty) || fn_bounds.get(&ty).copied() == Some(crate::ty::ClosureKind::FnOnce)
    };
    // One owner: a use as a value moves the name. Only a call of an `FnOnce` does so too.
    let owner = |ty: TyId| -> Option<&'static str> {
        match tcx_ref.closure_kind(ty).or_else(|| fn_bounds.get(&ty).copied()) {
            Some(crate::ty::ClosureKind::FnOnce) => Some("FnOnce"),
            Some(crate::ty::ClosureKind::FnMut) => Some("FnMut"),
            _ => None,
        }
    };
    let owned = |ty: TyId| owner(ty).is_some();
    let mut takes = crate::hir::OwnerTakes::default();
    let mut viewed: HashMap<AstId, Vec<String>> = HashMap::new();
    let mut nested_callee_errors: Vec<Option<Span>> = Vec::new();
    crate::hir::rewrite(&mut body, &mut |ty| ty, &mut |e| {
        if let crate::hir::HirExprKind::Closure { id, captures, is_move, .. } = &mut e.kind {
            if let Some(modes) = updated_modes.remove(id) {
                for (cap, mode) in captures.iter_mut().zip(modes) {
                    cap.mode = mode;
                }
            }
            if !*is_move {
                // Not an `FnOnce`: a `&FnOnce` cannot be called, so a view of one is no second owner.
                let held = captures.iter().filter(|c| c.mode != crate::hir::CaptureMode::InPlace && owner(c.ty) == Some("FnMut"));
                let names: Vec<String> = held.map(|c| c.name.clone()).collect();
                if !names.is_empty() {
                    viewed.insert(*id, names);
                }
            }
        }
        e.settle_use_with(tcx_ref, &owned);
        takes.visit(e, owner);
        // Temporary fail-closed restriction (#562, PR #561 Option A): `bork check` and `bork build` agree.
        if let crate::hir::HirExprKind::Call { callee, args } = &e.kind {
            if !args.is_empty()
                && !tcx_ref.is_unknown(callee.ty)
                && !args.iter().any(|a| tcx_ref.is_unknown(a.ty))
                && is_uncontained_callee(callee)
                && !args.iter().all(|a| is_pure_arg(tcx_ref, a))
            {
                nested_callee_errors.push(e.span.or(callee.span));
            }
        }
    });
    // Materialize settled `OwnershipEffects` for `sema` (INV-3.5a).
    let mut calls = HashMap::with_capacity(pending_calls.len());
    for (callee_id, call) in pending_calls {
        let entry = match call {
            env::PendingCall::Direct => CallEntry::Direct,
            env::PendingCall::Poisoned => CallEntry::Poisoned,
            env::PendingCall::Value { callee_ty, param_tys, is_field } => CallEntry::Value(CallEffect {
                consumes_callee: !is_field && is_fnonce(callee_ty),
                param_tys,
            }),
        };
        calls.insert(callee_id, entry);
    }
    let mut fn_once_idents = HashSet::new();
    for (id, ty) in ident_nodes {
        if owned(ty) {
            fn_once_idents.insert(id);
        }
    }
    env.effects.calls = calls;
    env.effects.fn_once_idents = fn_once_idents;
    env.effects.closure_viewed_captures = viewed;
    for (message, span) in takes.finish() {
        env.error(message, span);
    }
    for span in nested_callee_errors {
        env.error(
            "calling a nested callable field with non-pure arguments is not supported yet (#562): bind the immediate owner in a local `val` first (e.g. `val inner = o.inner`)",
            span,
        );
    }
    body
}

/// Iterative post-order topological sort over a DAG (`0` = unvisited, `1` = on stack, `2` = done).
/// Fails closed with `Err((from, to))` on any self-edge or back-edge (`P1-5`, `INV-3.6a`).
pub(super) fn topo_order_dag(deps: &[Vec<usize>]) -> Result<Vec<usize>, (usize, usize)> {
    let n = deps.len();
    let mut state = vec![0u8; n];
    let mut order = Vec::with_capacity(n);
    let mut stack: Vec<(usize, usize)> = Vec::new();
    for start in 0..n {
        if state[start] != 0 {
            continue;
        }
        state[start] = 1;
        stack.push((start, 0));
        while let Some((u, next)) = stack.pop() {
            if next < deps[u].len() {
                stack.push((u, next + 1));
                let v = deps[u][next];
                #[cfg(test)]
                LATE_INFER_WORK.with(|w| {
                    let mut c = w.get();
                    c.edges_processed += 1;
                    w.set(c);
                });
                if state[v] == 1 {
                    return Err((u, v));
                }
                if state[v] == 0 {
                    state[v] = 1;
                    stack.push((v, 0));
                }
            } else {
                state[u] = 2;
                order.push(u);
            }
        }
    }
    Ok(order)
}

/// Propagates late-settled capture types across all `ClosureSummary` entries in a single
/// iterative topological DFS post-order (`O(V + E) <= O(C)`), without re-scanning HIR subtrees (`INV-3.6a`).
fn propagate_late_closure_summaries(env: &mut Env<'_>) -> HashMap<AstId, Vec<crate::hir::CaptureMode>> {
    let summaries = std::mem::take(&mut env.closure_summaries);
    if summaries.is_empty() {
        return HashMap::new();
    }
    let n = summaries.len();
    let cid_to_idx: HashMap<u32, usize> = summaries.iter().enumerate().map(|(i, s)| (s.cid, i)).collect();

    // Build dependency edges `u -> v` when closure `u` captures or field-calls closure `v` of this body.
    // Self-edges are retained so `topo_order_dag` enforces the DAG invariant (`P1-5`).
    let mut deps: Vec<Vec<usize>> = vec![Vec::new(); n];
    for (u, s) in summaries.iter().enumerate() {
        let mut add_ty_dep = |ty: TyId| {
            if let crate::ty::TyData::Closure { id: dep_cid, .. } = *env.tcx.data(ty) {
                if let Some(&v) = cid_to_idx.get(&dep_cid) {
                    deps[u].push(v);
                }
            }
        };
        for cap in &s.captures {
            add_ty_dep(cap.ty);
        }
        for fc in &s.field_calls {
            add_ty_dep(fc.field_ty);
        }
    }

    let order = match topo_order_dag(&deps) {
        Ok(order) => order,
        Err((u, v)) => {
            env.error(
                format!(
                    "internal error: cyclic ClosureSummary dependency between closure #{} and #{} (INV-3.6a DAG invariant violated)",
                    summaries[u].cid, summaries[v].cid
                ),
                summaries[u].span,
            );
            return HashMap::new();
        }
    };

    let mut updated_modes: HashMap<AstId, Vec<crate::hir::CaptureMode>> = HashMap::new();
    for idx in order {
        let s = &summaries[idx];
        #[cfg(test)]
        LATE_INFER_WORK.with(|w| {
            let mut v = w.get();
            v.summaries_processed += 1;
            v.captures_rechecked += s.captures.len() + s.field_calls.len();
            w.set(v);
        });
        let (modes, final_kind) = s.evaluate(
            |ty| env.tcx.is_trivially_copy(ty),
            |ty| env.callable_kind(ty),
        );
        // Only escalate `ClosureKind` (`Fn -> FnMut -> FnOnce`); downgrading `FnOnce -> Fn` is #550 (out of M3 scope).
        let upgraded = final_kind > s.old_kind;
        if upgraded {
            env.tcx.set_closure_kind(s.cid, final_kind);
            #[cfg(test)]
            LATE_INFER_WORK.with(|w| {
                let mut v = w.get();
                v.contracts_propagated += 1;
                w.set(v);
            });
            if let Some(&(min_req, demand_span)) = env.closure_kind_demands.get(&s.cid) {
                #[cfg(test)]
                LATE_INFER_WORK.with(|w| {
                    let mut v = w.get();
                    v.demands_checked += 1;
                    w.set(v);
                });
                if min_req < final_kind {
                    env.error(
                        format!(
                            "closure requires `{final_kind:?}` after type inference resolved its captures, violating expected `{min_req:?}` contract"
                        ),
                        demand_span.or(s.span),
                    );
                }
            }
        }
        // Record outer `FnOnce` captures consumed `InPlace` by plain closures so `sema::walk_closure`
        // marks them moved even if the consumption happened inside a diverging branch of the closure body.
        if !s.is_move {
            let consumed: Vec<String> = s
                .captures
                .iter()
                .zip(&modes)
                .filter(|(c, m)| **m == crate::hir::CaptureMode::InPlace && env.callable_kind(c.ty) != crate::ty::ClosureKind::Fn)
                .map(|(c, _)| c.name.clone())
                .collect();
            if !consumed.is_empty() {
                env.effects.closure_consumed_captures.insert(s.ast_id, consumed);
            }
        }
        // Apply updated capture modes whenever contract upgraded or any CaptureMode changed (`P1-5`).
        if upgraded || modes != s.old_modes {
            updated_modes.insert(s.ast_id, modes);
        }
    }
    updated_modes
}

/// RFC 0003 section 2: a type parameter fixed to a borrow. This is the one place that sees the
/// inferred arguments of calls, constructors and variants once every variable is resolved.
fn report_borrow_type_arg(env: &mut Env<'_>, fixed: TyId, pending: &PendingParam) {
    let resolved = env.infcx.resolve(env.tcx, fixed).unwrap_or(fixed);
    if let Some(arg) = env.tcx.first_borrow_arg(&[resolved]) {
        env.error(env.tcx.borrow_type_arg_message(arg, &pending.callee), Some(pending.span));
    }
}

/// A type parameter instantiated at a call and fixed by nothing is an error, and is then poisoned
/// so its dependents report nothing further. Each is checked, also if a call of a binding of that type was reported already: only the message is left out.
fn report_uninferred(env: &mut Env<'_>) {
    // By what stands for the type now: two open types may have become one since the report, and one that is known by now is no longer among them.
    let reported: HashSet<TyId> = std::mem::take(&mut env.unknown_calls).into_iter().map(|ty| env.infcx.resolve_shallow(env.tcx, ty)).collect();
    for pending in std::mem::take(&mut env.pending) {
        let ty = env.infcx.resolve_shallow(env.tcx, pending.var);
        if !matches!(env.tcx.data(ty), crate::ty::TyData::Infer(_)) {
            if !pending.callee.is_empty() {
                report_borrow_type_arg(env, ty, &pending);
            }
            continue;
        }
        if !reported.contains(&ty) {
            let PendingParam { span, callee, param, .. } = pending;
            let message = if callee.is_empty() {
                format!("cannot infer the type of closure parameter `{param}`; annotate the binding with a function type")
            } else if env.fun_sig(&callee).is_some() {
                // Only functions take explicit type arguments; constructors and methods are fixed by annotation.
                format!("cannot infer type parameter `{param}` of `{callee}`; specify it explicitly, e.g. `{callee}::<..>(..)`")
            } else {
                format!("cannot infer type parameter `{param}` of `{callee}`; annotate the binding with its type to fix it")
            };
            env.error(message, Some(span));
        }
        let unknown = env.tcx.error();
        let _ = env.infcx.unify(env.tcx, ty, unknown);
    }
}

fn bind_params(
    function: &Function,
    param_tys: Vec<TyId>,
    env: &mut Env<'_>,
) -> Vec<HirParam> {
    function
        .params
        .iter()
        .zip(param_tys)
        .map(|(param, ty)| {
            let is_ref = env.tcx.is_ref(ty);
            check_ref_param_kind(param, is_ref, &mut env.diagnostics);
            env.bind(param.name.name.clone(), param.kind, ty, is_ref);
            env.mark_func_param_view(&param.name.name, ty);
            HirParam {
                kind: param.kind,
                name: param.name.name.clone(),
                ty,
            }
        })
        .collect()
}

/// A reference parameter must be `val`.
fn check_ref_param_kind(param: &crate::ast::Param, is_ref: bool, diagnostics: &mut Vec<Diagnostic>) {
    if is_ref && param.kind == crate::ast::BindingKind::Var {
        diagnostics.push(type_error("reference parameter must be `val`", Some(param.name.span)));
    }
}

fn type_error(message: impl Into<String>, span: Option<Span>) -> Diagnostic {
    Diagnostic {
        phase: Phase::Type,
        severity: Severity::Error,
        message: message.into(),
        span,
        notes: Vec::new(),
    }
}

fn validate_owned_layouts(classes: &ClassTable, enums: &EnumTable, tcx: &mut TyCtx, diagnostics: &mut Vec<Diagnostic>) {
    /// Expanding generics (`class N<T> { x: N<N<T>> }`) never repeat a type, so the walk is capped.
    const MAX_DEPTH: usize = 32;

    /// The classes and enums a field type holds by value: itself, or as the element of an array.
    fn held(ty: TyId, tcx: &TyCtx) -> Option<TyId> {
        let ty = tcx.base(ty);
        match tcx.data(ty) {
            crate::ty::TyData::Class(..) | crate::ty::TyData::Enum(..) => Some(ty),
            crate::ty::TyData::Array { elem, .. } => Some(tcx.base(*elem)).filter(|e| tcx.class_def(*e).is_some() || tcx.enum_args(*e).is_some()),
            _ => None,
        }
    }

    /// The by-value path from `current` back to `origin`, if there is one. `done` holds the types
    /// already explored without reaching `origin`.
    fn find_cycle(
        origin: TyId,
        current: TyId,
        tables: (&ClassTable, &EnumTable),
        tcx: &mut TyCtx,
        done: &mut HashSet<TyId>,
        path: &mut Vec<TyId>,
    ) -> bool {
        if path.len() > MAX_DEPTH {
            return true;
        }
        if !done.insert(current) {
            return false;
        }
        let (args, field_tys): (Vec<TyId>, Vec<TyId>) = match tcx.data(current).clone() {
            crate::ty::TyData::Class(def, args) => match tables.0.get(&def) {
                Some(class) => (args, class.fields.iter().map(|field| field.ty).collect()),
                None => return false,
            },
            crate::ty::TyData::Enum(def, args) => match tables.1.get(&def) {
                Some(e) => (args, e.variants.iter().flat_map(|v| &v.fields).map(|field| field.ty).collect()),
                None => return false,
            },
            _ => return false,
        };
        for field_ty in field_tys {
            let Ok(field_ty) = crate::ty::subst(tcx, field_ty, &args) else {
                continue;
            };
            let Some(target) = held(field_ty, tcx) else {
                continue;
            };
            path.push(target);
            if target == origin || find_cycle(origin, target, tables, tcx, done, path) {
                return true;
            }
            path.pop();
        }
        false
    }

    /// A class or enum whose layout is checked.
    struct Owner<'a> {
        kind: &'static str,
        generics: &'a [String],
        is_enum: bool,
        id: DefId,
        span: Option<Span>,
    }

    // Classes then enums, each by name.
    let mut ordered: Vec<&ClassInfo> = classes.values().collect();
    ordered.sort_by(|a, b| a.name.cmp(&b.name));
    let mut ordered_enums: Vec<&EnumInfo> = enums.values().collect();
    ordered_enums.sort_by(|a, b| a.name.cmp(&b.name));
    let mut owners: Vec<Owner<'_>> = Vec::new();
    for class in ordered {
        owners.push(Owner { kind: "class", generics: &class.generics, is_enum: false, id: class.id, span: class.fields.first().map(|f| f.span) });
    }
    for e in ordered_enums {
        let span = e.variants.iter().flat_map(|v| &v.fields).next().map(|f| f.span);
        owners.push(Owner { kind: "enum", generics: &e.generics, is_enum: true, id: e.id, span });
    }
    for Owner { kind, generics, is_enum, id, span } in owners {
        // The definition itself, its parameters standing for unknown leaf types.
        let identity = tcx.identity_args(generics.len());
        let origin = if is_enum { tcx.enum_ty(id, identity) } else { tcx.class(id, identity) };
        let mut path = vec![origin];
        if find_cycle(origin, origin, (classes, enums), tcx, &mut HashSet::new(), &mut path) {
            tcx.set_param_names(generics.to_vec());
            let shown: Vec<String> = path.iter().take(MAX_DEPTH).map(|&ty| tcx.display(ty).to_string()).collect();
            diagnostics.push(type_error(
                format!(
                    "{kind} `{}` has a recursive by-value layout ({}); use `ArenaRef<..>` or `Ref<..>` for the recursive field",
                    tcx.display(origin),
                    shown.join(" -> ")
                ),
                span,
            ));
            tcx.set_param_names(Vec::new());
        }
    }
}

#[cfg(test)]
mod tests;

/// True when evaluating `e` cannot mutate memory, move/drop values, allocate, or trigger a safepoint.
/// Shared by `typeck::settle_body` (#562) and `mir::build::expr` (`INV-3.9`).
pub(crate) fn is_pure_arg(tcx: &TyCtx, e: &crate::hir::HirExpr) -> bool {
    use crate::hir::{HirExprKind, UseKind};
    match &e.kind {
        HirExprKind::Int { .. }
        | HirExprKind::Float { .. }
        | HirExprKind::Bool { .. }
        | HirExprKind::Str { .. } => true,
        HirExprKind::Ident { use_kind: UseKind::Copy | UseKind::Local | UseKind::Shared, .. } => {
            tcx.is_trivially_copy(e.ty)
        }
        _ => false,
    }
}

/// Conservative HIR mirror of `mir::lease::contained`: true when calling `e` crosses `>= 2`
/// class fields or an index projection, so materializing `e` across impure argument safepoints
/// cannot prove provenance in `mir::lease` (#562).
pub(crate) fn is_uncontained_callee(e: &crate::hir::HirExpr) -> bool {
    use crate::hir::HirExprKind;
    if e.direct_callee().is_some() {
        return false;
    }
    let mut cur = e;
    let mut classes = 0usize;
    loop {
        match &cur.kind {
            HirExprKind::ObjectField { receiver, .. } | HirExprKind::Field { receiver, .. } => {
                classes += 1;
                if classes >= 2 {
                    return true;
                }
                cur = receiver;
            }
            HirExprKind::Index { .. } => return true,
            HirExprKind::Unary { op: crate::ast::UnaryOp::NotNullAssert, expr } => cur = expr,
            _ => return false,
        }
    }
}

/// Whether `ty` still contains an inference variable.
pub(super) fn has_infer(tcx: &TyCtx, ty: TyId) -> bool {
    struct Find(bool);
    impl crate::ty::TypeVisitor for Find {
        fn visit(&mut self, ctx: &TyCtx, id: TyId) {
            self.0 |= matches!(ctx.data(id), crate::ty::TyData::Infer(_));
            crate::ty::walk(self, ctx, id);
        }
    }
    let mut find = Find(false);
    crate::ty::TypeVisitor::visit(&mut find, tcx, ty);
    find.0
}
