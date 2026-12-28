//! Lexical environment and shadow stack for region analysis.

use super::report::SemaError;
use crate::ast::{BindingKind, Type};
use crate::span::Span;
use std::collections::{HashMap, HashSet};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum BindingOrigin {
    Declared,
    Captured,
    View,
}

#[derive(Clone, Debug, PartialEq)]
pub(super) enum Ty {
    Known(Type),
    Unknown,
}

impl Ty {
    pub(super) fn as_option(&self) -> Option<Type> {
        match self {
            Ty::Known(t) => Some(t.clone()),
            Ty::Unknown => None,
        }
    }

    pub(super) fn is_copy(&self) -> bool {
        matches!(self, Ty::Known(t) if t.is_copy())
    }

    pub(super) fn is_handle_clone(&self) -> bool {
        matches!(self, Ty::Known(Type::ArenaRef { .. } | Type::AdapRef { .. }))
    }
}

#[derive(Clone)]
pub(super) struct EnvBinding {
    pub(super) arena_id: usize,
    pub(super) arena_label: String,
    pub(super) ty: Ty,
    pub(super) kind: BindingKind,
    pub(super) moved: bool,
    /// A closure that borrows its captures holds this `FnOnce` or `FnMut`: a move would leave it as a second owner.
    /// Set on the binding, never cleared, so it also holds after a branch or a block that made the closure.
    pub(super) viewed: bool,
    pub(super) origin: BindingOrigin,
    /// Direct slot in the owning `ArenaNode::bindings` (`None` if not tracked there), avoiding `O(N)` scans (`P0-1`).
    pub(super) binding_index: Option<usize>,
    /// Loop nesting depth at which this lexical binding was created (`O(1)` loop move ban by identity).
    pub(super) loop_depth: usize,
}

pub(super) fn moved_names(env: &HashMap<String, EnvBinding>) -> HashSet<String> {
    env.iter()
        .filter(|(_, b)| b.moved)
        .map(|(n, _)| n.clone())
        .collect()
}

pub(super) fn restore_moved_flags(env: &mut HashMap<String, EnvBinding>, moved: &HashSet<String>) {
    for (name, binding) in env.iter_mut() {
        binding.moved = moved.contains(name);
    }
}

/// Moved names at the end of one branch of an `if` / `if val`.
pub(super) struct BranchEnd {
    pub(super) falls_through: bool,
    pub(super) moved: HashSet<String>,
}

/// Maybe-moved join: a name stays moved if any branch that falls through moved it. If no
/// branch falls through, the code after the `if` is unreachable and nothing is moved.
pub(super) fn join_branch_moves(env: &mut HashMap<String, EnvBinding>, ends: &[BranchEnd]) {
    for (name, binding) in env.iter_mut() {
        binding.moved = ends
            .iter()
            .any(|end| end.falls_through && end.moved.contains(name));
    }
}

#[cfg(test)]
#[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
pub(crate) struct SemaWork {
    pub call_lookups: usize,
    pub value_calls: usize,
    pub fnonce_checks: usize,
    pub binding_visits: usize,
    pub obs_dedup_ops: usize,
}

#[cfg(test)]
thread_local! {
    pub(crate) static SEMA_WORK: std::cell::Cell<SemaWork> = const {
        std::cell::Cell::new(SemaWork { call_lookups: 0, value_calls: 0, fnonce_checks: 0, binding_visits: 0, obs_dedup_ops: 0 })
    };
}

#[cfg(test)]
pub(crate) fn reset_sema_work() {
    SEMA_WORK.set(SemaWork::default());
}

#[cfg(test)]
pub(crate) fn sema_work() -> SemaWork {
    SEMA_WORK.get()
}

pub(super) struct Analyzer<'a> {
    pub(super) tcx: &'a crate::ty::TyCtx,
    pub(super) next_id: usize,
    pub(super) errors: Vec<SemaError>,
    pub(super) env: HashMap<String, EnvBinding>,
    pub(super) fun_sigs: HashMap<String, Vec<BindingKind>>,
    pub(super) fun_param_tys: HashMap<String, Vec<crate::ast::Type>>,
    pub(super) classes: HashMap<String, crate::ast::Class>,
    /// Declaration and field assignment types from typeck, keyed by AST node.
    pub(super) node_tys: HashMap<crate::span::AstId, Ty>,
    /// Current loop nesting depth (`for` body / `while` cond+body); bindings with `loop_depth < az.loop_depth`
    /// cannot be moved (`O(1)` by binding identity, allowing fresh shadowed bindings inside loops).
    pub(super) loop_depth: usize,
    /// Member resolutions from typeck (bare fields, method calls).
    pub(super) members: crate::typeck::MemberResolutions,
    /// Binding names of `if val`s over an `Option`, which typeck checked as a `when`.
    pub(super) option_if_vals: HashSet<crate::span::AstId>,
    /// Settled ownership effects from `typeck::settle_body` (`INV-3.5a`).
    pub(super) effects: crate::typeck::OwnershipEffects,
    /// `O(1)` observation deduplication index: `(node_id, name, ownership_disc, span_if_local)`.
    pub(super) obs_seen: HashSet<(usize, String, std::mem::Discriminant<super::report::Ownership>, Option<Span>)>,
}

impl<'a> Analyzer<'a> {
    pub(super) fn new(tcx: &'a crate::ty::TyCtx) -> Self {
        Self {
            tcx,
            next_id: 0,
            errors: Vec::new(),
            env: HashMap::new(),
            fun_sigs: HashMap::new(),
            fun_param_tys: HashMap::new(),
            classes: HashMap::new(),
            node_tys: HashMap::new(),
            loop_depth: 0,
            members: Default::default(),
            option_if_vals: HashSet::new(),
            effects: Default::default(),
            obs_seen: HashSet::new(),
        }
    }

    pub(super) fn is_constant(&self, id: crate::span::AstId) -> bool {
        matches!(self.members.get(&id), Some(crate::typeck::MemberRef::Constant { .. }))
    }

    /// Typeck resolved the name at node `id` to a field of the enclosing class (read through `this`).
    pub(super) fn is_bare_field(&self, id: crate::span::AstId) -> bool {
        matches!(self.members.get(&id), Some(crate::typeck::MemberRef::Field { .. }))
    }

    pub(super) fn alloc_id(&mut self) -> usize {
        let id = self.next_id;
        self.next_id += 1;
        id
    }

    pub(super) fn error(
        &mut self,
        message: impl Into<String>,
        name: Option<String>,
        span: Option<Span>,
    ) {
        self.errors.push(SemaError {
            message: message.into(),
            name,
            span,
        });
    }

    pub(super) fn error_move_in_loop(&mut self, name: &str, span: Option<Span>) {
        self.error(
            format!(
                "cannot move `{name}` inside a loop: it would already be moved on later iterations"
            ),
            Some(name.to_string()),
            span,
        );
    }
}

pub(super) struct Shadow(pub(super) String, pub(super) Option<EnvBinding>);

pub(super) fn shadow_insert(az: &mut Analyzer<'_>, name: String, binding: EnvBinding) -> Shadow {
    let prev = az.env.insert(name.clone(), binding);
    Shadow(name, prev)
}

pub(super) fn bind_with(
    az: &mut Analyzer<'_>,
    name: &str,
    arena_id: usize,
    arena_label: &str,
    ty: Ty,
    kind: BindingKind,
    origin: BindingOrigin,
    binding_index: Option<usize>,
) -> Shadow {
    let loop_depth = az.loop_depth;
    shadow_insert(
        az,
        name.to_string(),
        EnvBinding {
            arena_id,
            arena_label: arena_label.to_string(),
            ty,
            kind,
            moved: false,
            viewed: false,
            origin,
            binding_index,
            loop_depth,
        },
    )
}

pub(super) fn shadow_restore(az: &mut Analyzer<'_>, Shadow(name, prev): Shadow) {
    match prev {
        Some(prev) => {
            az.env.insert(name, prev);
        }
        None => {
            az.env.remove(&name);
        }
    }
}

pub(super) fn restore_shadows(az: &mut Analyzer<'_>, shadows: Vec<Shadow>) {
    for s in shadows.into_iter().rev() {
        shadow_restore(az, s);
    }
}

/// Isolated `O(1)` loop-depth ban benchmark at nesting depth `n` (zero chunking, `W17`).
#[cfg(test)]
pub(crate) fn bench_loop_depth(tcx: &crate::ty::TyCtx, n: usize) -> (usize, usize) {
    let mut az = Analyzer::new(tcx);
    for d in 0..n {
        az.loop_depth = d;
        bind_with(&mut az, &format!("v{d}"), 0, "root", Ty::Unknown, BindingKind::Val, BindingOrigin::Declared, None);
    }
    az.loop_depth = n;
    let banned = (0..n)
        .filter(|d| matches!(super::policy::move_source(&az, &format!("v{d}")), Err(super::policy::MoveSourceErr::InLoop)))
        .count();
    bind_with(&mut az, "v0", 0, "inner", Ty::Unknown, BindingKind::Val, BindingOrigin::Declared, None);
    let allowed = usize::from(super::policy::move_source(&az, "v0").is_ok());
    (banned, allowed)
}
