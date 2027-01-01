//! Safepoint verifier (RFC 0008 8.4, #390): the source of truth for where a collection may run.
//!
//! Two independent halves, neither trusting the builder:
//!
//! - **Placement** (this file): every DFS retreating edge (every loop backedge, `continue` and nested loop) is preceded
//!   by a `CollectionSafepoint` in its own block, each `Return` is preceded by one, **each** `RegionExit`/`RegionReset`
//!   is followed by one before anything else happens, and a body with calls polls on entry. Drop glue, `bork_arena_pop` and
//!   `bork_arena_reset` are runtime code, not MIR, and never contain a poll.
//! - **State** (`lease.rs`, `sp_check`): at each safepoint and each call (a callee may poll before returning) no T1
//!   window, O1 transient state or unfinished construction is open, and every pointer used afterwards (including the
//!   returned value) has a *proven* protection path; missing provenance is a finding. It needs the liveness computed
//!   here.
//!
//! Only executable MIR is checked ([`verify_executable`]); the neutral `Mode::Lifetimes` bodies of the planner are not
//! executable and never reach codegen.

use std::collections::{BTreeSet, HashMap};

use super::body::*;
use super::verify::{VerifyError, VerifyKind};
#[cfg(test)]
use super::verify::verify;
use crate::diag::{Diagnostic, Note, Phase, Severity};
use crate::span::Span;
use crate::ty::TyCtx;

/// User-facing diagnostic message for [`VerifyKind::EnvLifetime`] rejections.
pub const ENV_LIFETIME_MSG: &str = "this closure needs something that is freed before the value that stores it";

/// Locals used later, at each point that can collect.
#[derive(Default)]
pub(super) struct LivePoints {
    /// `CollectionSafepoint` statements, by site id (`lease::site_bases`): locals live after it.
    pub stmts: HashMap<u32, BTreeSet<Local>>,
    /// Call terminators, by block: locals live after the call, plus the arguments it is handed.
    pub calls: HashMap<usize, BTreeSet<Local>>,
}

fn place_locals(p: &Place, out: &mut Vec<Local>) {
    out.push(p.local);
    for pr in &p.proj {
        if let Proj::Index(o) = pr {
            if let Operand::Copy(i) | Operand::Move(i) | Operand::Reborrow(i) = &**o {
                place_locals(i, out);
            }
        }
    }
}

/// `(uses, defs)` of one statement or terminator. A bare `Def` defines, and so does `redef` (a whole class handle written
/// through `Deref` by an `Assign`, #460); any other write needs its base.
fn uses_defs(redef: &dyn Fn(&Place) -> bool, walk: impl FnOnce(&mut dyn FnMut(Use<'_>))) -> (Vec<Local>, Vec<Local>) {
    let (mut uses, mut defs) = (Vec::new(), Vec::new());
    walk(&mut |u| match u {
        Use::Def(p) if p.is_bare() || redef(p) => defs.push(p.local),
        Use::Def(p) | Use::Read(p) | Use::Consume(p) | Use::Op(Operand::Copy(p) | Operand::Move(p) | Operand::Reborrow(p)) => place_locals(p, &mut uses),
        Use::Arena(ArenaTarget::Home(l) | ArenaTarget::ObjectArena(l)) => uses.push(*l),
        // The verifier and the lease pass both read `Use::Local` as a definition (`Observe`'s outputs, a region token).
        Use::Local(l) => defs.push(l),
        _ => {}
    });
    (uses, defs)
}

/// One backward step over a statement or terminator: its definitions end the liveness of a local, its uses start it.
fn step(live: &mut BTreeSet<Local>, redef: &dyn Fn(&Place) -> bool, walk: impl FnOnce(&mut dyn FnMut(Use<'_>))) {
    let (uses, defs) = uses_defs(redef, walk);
    live.retain(|l| !defs.contains(l));
    live.extend(uses);
}

fn successors(body: &Body, b: usize) -> impl Iterator<Item = usize> + '_ {
    body.blocks[b].term.iter().flat_map(|t| t.kind.successors()).map(|s| s.0 as usize)
}

/// `Return` hands the `ret` local to the caller after the final poll, but `walk` reports no read of it.
fn reads_ret(body: &Body, t: &TermKind, live: &mut BTreeSet<Local>) {
    if matches!(t, TermKind::Return) {
        live.insert(body.ret);
    }
}

/// Backward liveness over the CFG, recorded at the points that can collect.
pub(super) fn live_points(body: &Body, tcx: &TyCtx) -> LivePoints {
    let handle = |p: &Place| super::lease::class_handle_slot(body, tcx, p).is_some();
    let (no_redef, assign_redef) = (|_: &Place| false, handle);
    let redef_of = |k: &StmtKind| -> &dyn Fn(&Place) -> bool { if matches!(k, StmtKind::Assign(..)) { &assign_redef } else { &no_redef } };
    let n = body.blocks.len();
    let mut live_in: Vec<BTreeSet<Local>> = vec![BTreeSet::new(); n];
    let out_of = |bi: usize, live_in: &[BTreeSet<Local>]| -> BTreeSet<Local> { successors(body, bi).flat_map(|s| live_in[s].iter().copied()).collect() };
    let mut changed = true;
    while changed {
        changed = false;
        for bi in (0..n).rev() {
            let block = &body.blocks[bi];
            let mut live = out_of(bi, &live_in);
            if let Some(t) = &block.term {
                step(&mut live, &no_redef, |f| t.kind.walk(f));
                reads_ret(body, &t.kind, &mut live);
            }
            for s in block.stmts.iter().rev() {
                step(&mut live, redef_of(&s.kind), |f| s.kind.walk(f));
            }
            if live != live_in[bi] {
                live_in[bi] = live;
                changed = true;
            }
        }
    }
    let bases = super::lease::site_bases(body);
    let mut points = LivePoints::default();
    for (bi, block) in body.blocks.iter().enumerate() {
        let mut live = out_of(bi, &live_in);
        if let Some(t) = &block.term {
            if t.kind.is_call() {
                // The result is defined by the call, so it is not yet a payload to protect; the arguments are.
                let mut at = live.clone();
                step(&mut at, &no_redef, |f| t.kind.walk(f));
                points.calls.insert(bi, at);
            }
            step(&mut live, &no_redef, |f| t.kind.walk(f));
            reads_ret(body, &t.kind, &mut live);
        }
        for (si, s) in block.stmts.iter().enumerate().rev() {
            if s.kind == StmtKind::CollectionSafepoint {
                points.stmts.insert(bases[bi] + si as u32, live.clone());
            }
            step(&mut live, redef_of(&s.kind), |f| s.kind.walk(f));
        }
    }
    points
}

fn is_sp(s: &Statement) -> bool {
    s.kind == StmtKind::CollectionSafepoint
}

/// Placement rules, checked on the CFG alone.
fn placement(body: &Body) -> Vec<VerifyError> {
    let mut errors = Vec::new();
    let mut err = |b: usize, s: Option<usize>, m: String| errors.push(VerifyError::internal(Some(BlockId(b as u32)), s, m));
    let n = body.blocks.len();
    // Blocks reachable from the entry.
    let mut reach = vec![false; n];
    let mut stack = vec![0usize];
    while let Some(b) = stack.pop() {
        if std::mem::replace(&mut reach[b], true) {
            continue;
        }
        stack.extend(successors(body, b));
    }
    // RFC 0008 8.4: a poll on every loop backedge, not merely somewhere on the cycle. Every cycle contains a retreating
    // edge of the DFS from the entry, so polling right before each of them polls every cycle (`continue` and nested loops
    // included) and keeps the poll where the runtime expects it: after the iteration's work, before the jump.
    let (mut color, mut back) = (vec![0u8; n], Vec::new());
    let mut path: Vec<(usize, Vec<usize>)> = vec![(0, successors(body, 0).collect())];
    color[0] = 1;
    while let Some((b, next)) = path.last_mut() {
        let b = *b;
        match next.pop() {
            Some(s) if color[s] == 1 => back.push((b, s)),
            Some(s) if color[s] == 0 => {
                color[s] = 1;
                path.push((s, successors(body, s).collect()));
            }
            Some(_) => {}
            None => {
                color[b] = 2;
                path.pop();
            }
        }
    }
    for (from, to) in back {
        if !body.blocks[from].stmts.last().is_some_and(is_sp) {
            err(from, None, format!("SP: the backedge bb{from} -> bb{to} is not preceded by a CollectionSafepoint"));
        }
    }
    for (bi, block) in body.blocks.iter().enumerate().filter(|(b, _)| reach[*b]) {
        if matches!(block.term.as_ref().map(|t| &t.kind), Some(TermKind::Return)) && !block.stmts.last().is_some_and(is_sp) {
            err(bi, None, "SP: return is not preceded by a CollectionSafepoint".into());
        }
        for (si, s) in block.stmts.iter().enumerate() {
            if !matches!(s.kind, StmtKind::RegionExit(_) | StmtKind::RegionReset { .. }) {
                continue;
            }
            let rest = &block.stmts[si + 1..];
            // Each exit or reset is polled on its own: a second exit in between would delay the first one's collection.
            let polled = rest.iter().find(|x| !matches!(x.kind, StmtKind::StorageDead(_))).is_some_and(is_sp);
            if !polled {
                err(bi, Some(si), "SP: a region exit or reset is not followed by a CollectionSafepoint".into());
            }
        }
    }
    let has_call = body.blocks.iter().enumerate().any(|(b, k)| reach[b] && k.term.as_ref().is_some_and(|t| t.kind.is_call()));
    if has_call {
        let entry = &body.blocks[0].stmts;
        let first = entry.iter().find(|s| !matches!(s.kind, StmtKind::RegionEnter(_) | StmtKind::StorageLive(_)));
        if !first.is_some_and(is_sp) {
            err(0, None, "SP: a body with calls does not poll on entry".into());
        }
    }
    errors
}

/// The safepoint condition alone (RFC 0008 8.4): placement from the CFG plus the `SP:` findings of the lease pass. It is
/// the SP half of [`verify_executable_with`], which codegen runs on every body before lowering (#434).
pub fn verify_safepoints(body: &Body, tcx: &TyCtx) -> Vec<VerifyError> {
    verify_safepoints_with(body, tcx, &super::Summaries::default())
}

/// A whole program whose bodies all passed structural checks, Conf, T1, placement, SP, and certification.
/// Private field: constructed only by [`verify_program`].
pub struct VerifiedProgram(Vec<Body>);

impl VerifiedProgram {
    pub fn bodies(&self) -> &[Body] {
        &self.0
    }

    pub fn into_bodies(self) -> Vec<Body> {
        self.0
    }
}

/// First failure returned by [`verify_program`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Rejected {
    pub function: String,
    pub errors: Vec<VerifyError>,
    pub dump: String,
    /// Source span of the first [`VerifyKind::EnvLifetime`] finding when the rejection contains only those.
    pub span: Option<Span>,
}

impl Rejected {
    /// True only when at least one error exists and every error is [`VerifyKind::EnvLifetime`].
    pub fn is_env_lifetime_only(&self) -> bool {
        !self.errors.is_empty() && self.errors.iter().all(|e| e.kind == VerifyKind::EnvLifetime)
    }

    /// Converts this rejection to a [`Diagnostic`]. Any [`VerifyKind::Internal`] error (or empty list)
    /// wins regardless of order. Bodies not known to come from the user file (`!in_user_source`,
    /// including prelude bodies and unmatched function names) and out-of-bounds spans never attach
    /// a byte offset from another file.
    pub fn into_diagnostic(self, in_user_source: bool, source_text: Option<&str>) -> Diagnostic {
        if self.is_env_lifetime_only() {
            let span = if !in_user_source {
                None
            } else {
                self.span.filter(|sp| {
                    sp.start < sp.end
                        && source_text.is_none_or(|text| {
                            sp.end <= text.len() && text.is_char_boundary(sp.start) && text.is_char_boundary(sp.end)
                        })
                })
            };
            let notes = self.errors[0].note.iter().map(|message| Note { span, message: message.clone() }).collect();
            return Diagnostic { phase: Phase::Codegen, severity: Severity::Error, message: ENV_LIFETIME_MSG.into(), span, notes };
        }
        let message = match self.errors.iter().find(|e| e.kind == VerifyKind::Internal).or(self.errors.first()) {
            Some(first) => format!("internal error: invalid MIR for `{}`: {first}", self.function),
            None => format!("internal error: invalid MIR for `{}`: verification failed", self.function),
        };
        Diagnostic { phase: Phase::Codegen, severity: Severity::Error, message, span: None, notes: Vec::new() }
    }

    pub(super) fn panic(self) -> ! {
        panic_invalid_mir(&self.function, &self.errors, &self.dump)
    }
}

/// True only when `name` matches a function whose source is the user's file (`source.is_none()`).
/// Prelude functions and unmatched names return `false` so foreign byte offsets never leak.
pub(crate) fn in_user_source(functions: &[crate::hir::HirFunction], name: &str) -> bool {
    functions.iter().find(|f| f.name == name).is_some_and(|f| f.source.is_none())
}

/// Source span of `stmt` (or the next non-empty span in the same block), or of the terminator (or
/// the last non-empty statement span in the same block). Returns `None` rather than fabricating `0..0`.
pub(super) fn located_span(body: &Body, block: Option<BlockId>, stmt: Option<usize>) -> Option<Span> {
    let block = body.blocks.get(block?.0 as usize)?;
    let nonempty = |sp: Span| (sp.start < sp.end).then_some(sp);
    match stmt {
        Some(si) => {
            let own = block.stmts.get(si)?.span;
            let later = block.stmts.iter().skip(si + 1).map(|s| s.span).chain(block.term.iter().map(|t| t.span));
            std::iter::once(own).chain(later).find_map(nonempty)
        }
        None => block.term.iter().map(|t| t.span).chain(block.stmts.iter().rev().map(|s| s.span)).find_map(nonempty),
    }
}

fn rejected(body: &Body, tcx: &TyCtx, errors: Vec<VerifyError>) -> Rejected {
    let span = (!errors.is_empty() && errors.iter().all(|e| e.kind == VerifyKind::EnvLifetime))
        .then(|| errors.first().and_then(|e| located_span(body, e.block, e.stmt)))
        .flatten();
    Rejected { function: body.name.clone(), errors, dump: super::print::print_body(body, tcx), span }
}

fn panic_invalid_mir(function: &str, errors: &[VerifyError], dump: &str) -> ! {
    let list: Vec<String> = errors.iter().map(|e| e.to_string()).collect();
    panic!("internal compiler error: invalid MIR for `{function}`:\n  {}\n{dump}", list.join("\n  "));
}

fn cert_error(message: impl Into<String>, at: BlockId) -> VerifyError {
    VerifyError::internal(Some(at), None, message)
}

fn to_verify_errors(found: super::lease::Found) -> Vec<VerifyError> {
    found.into_iter().map(|(b, s, m)| VerifyError::internal(Some(b), s, m)).collect()
}

fn to_env_errors(found: super::lease::EnvFound) -> Vec<VerifyError> {
    found.into_iter().map(|(b, s, m, note)| VerifyError::env_lifetime(Some(b), s, m, note)).collect()
}

fn reject_cert(bodies: &[Body], tcx: &TyCtx, function: String, u: super::lease::Uncertified) -> Rejected {
    let dump = bodies.iter().find(|b| b.name == function).map_or_else(String::new, |b| super::print::print_body(b, tcx));
    Rejected { function, errors: vec![cert_error(u.to_string(), u.at)], dump, span: None }
}

fn check_body(
    body: &Body,
    tcx: &TyCtx,
    sums: &super::Summaries,
    is_closure: Option<bool>,
) -> (Vec<VerifyError>, Option<super::lease::Uncertified>) {
    let (mut errors, mistyped) = super::verify::check_structure(body, tcx, sums);
    if errors.iter().any(|e| e.kind == VerifyKind::Internal) {
        errors.splice(0..0, mistyped);
        return (errors, None);
    }
    let struct_env = errors;
    let live = live_points(body, tcx);
    let (found, env_found, c5) = match is_closure {
        Some(cl) => match super::lease::check_body_and_c5(body, tcx, &live, sums, cl) {
            Ok(ok) => ok,
            Err(u) => {
                let mut errs = vec![cert_error(u.to_string(), u.at)];
                errs.extend(struct_env);
                return (errs, None);
            }
        },
        None => match super::lease::check_split(body, tcx, &live, sums) {
            Ok((f, e)) => (f, e, None),
            Err(u) => {
                let mut errs = vec![cert_error(u.to_string(), u.at)];
                errs.extend(struct_env);
                return (errs, None);
            }
        },
    };
    let mut env_all = struct_env;
    env_all.extend(to_env_errors(env_found));
    let (sp_found, lease_found): (super::lease::Found, super::lease::Found) = found.into_iter().partition(|(_, _, m)| m.starts_with("SP:"));
    let mut out = mistyped;
    out.extend(to_verify_errors(lease_found));
    if !out.is_empty() {
        out.extend(env_all);
        return (out, None);
    }
    let mut sp_errs = placement(body);
    sp_errs.extend(to_verify_errors(sp_found));
    if !env_all.is_empty() {
        // Internal placement, safepoint, or C5 failures must never be masked as EnvLifetime.
        if !sp_errs.is_empty() {
            sp_errs.extend(env_all);
            return (sp_errs, None);
        }
        if let Some(u) = c5 {
            let mut errs = vec![cert_error(u.to_string(), u.at)];
            errs.extend(env_all);
            return (errs, None);
        }
        return (env_all, None);
    }
    (sp_errs, c5)
}

/// Verifies every body of a program against its computed summaries before lowering.
pub fn verify_program(bodies: Vec<Body>, tcx: &TyCtx) -> Result<VerifiedProgram, Rejected> {
    if let Some(body) = bodies.iter().find(|b| b.blocks.is_empty()) {
        return Err(Rejected {
            function: body.name.clone(),
            errors: vec![VerifyError::internal(None, None, "body has no blocks")],
            dump: super::print::print_body(body, tcx),
            span: None,
        });
    }
    let (sums, evidence) = super::Summaries::of_checked(&bodies, tcx).map_err(|(function, u)| reject_cert(&bodies, tcx, function, u))?;
    verify_with_contracts(bodies, tcx, &sums, evidence.as_ref())
}

// `verify_program` is the only non-test caller; tests pass mutated `sums` to check C5.
pub(super) fn verify_with_contracts(
    bodies: Vec<Body>,
    tcx: &TyCtx,
    sums: &super::Summaries,
    evidence: Option<&super::lease::ContainedEvidence>,
) -> Result<VerifiedProgram, Rejected> {
    let closure_bodies = super::lease::closure_body_names(bodies.iter());
    let mut stale: Option<Rejected> = None;
    let mut first_env: Option<Rejected> = None;
    for body in &bodies {
        let (errors, c5) = check_body(body, tcx, sums, Some(closure_bodies.contains(body.name.as_str())));
        if !errors.is_empty() {
            let r = rejected(body, tcx, errors);
            if !r.is_env_lifetime_only() {
                return Err(r);
            }
            if first_env.is_none() {
                first_env = Some(r);
            }
            continue;
        }
        if stale.is_none() {
            if let Some(u) = c5 {
                stale = Some(rejected(body, tcx, vec![cert_error(u.to_string(), u.at)]));
            }
        }
    }
    if let Some(r) = stale {
        return Err(r);
    }
    if let Some((function, u)) = super::lease::check_program_c5(&bodies, tcx, sums, evidence) {
        return Err(reject_cert(&bodies, tcx, function, u));
    }
    if let Some(r) = first_env {
        return Err(r);
    }
    Ok(VerifiedProgram(bodies))
}

pub fn verify_safepoints_with(body: &Body, tcx: &TyCtx, sums: &super::Summaries) -> Vec<VerifyError> {
    let mut errors = placement(body);
    let live = live_points(body, tcx);
    match super::lease::check_split(body, tcx, &live, sums) {
        Ok((found, _)) => errors.extend(to_verify_errors(found.into_iter().filter(|(_, _, m)| m.starts_with("SP:")).collect())),
        Err(u) => errors.push(cert_error(u.to_string(), u.at)),
    }
    errors
}

/// [`verify`] plus [`verify_safepoints`], for `--emit-mir` and tests.
pub fn verify_executable(body: &Body, tcx: &TyCtx) -> Vec<VerifyError> {
    verify_executable_with(body, tcx, &super::Summaries::default())
}

/// [`verify_executable`] with the program's summaries (#434); checks C1, C2 and C6 (no C5, callers may supply another body's contracts).
pub fn verify_executable_with(body: &Body, tcx: &TyCtx, sums: &super::Summaries) -> Vec<VerifyError> {
    check_body(body, tcx, sums, None).0
}

pub fn verify_executable_or_panic(body: &Body, tcx: &TyCtx, sums: &super::Summaries) {
    let errors = verify_executable_with(body, tcx, sums);
    if !errors.is_empty() {
        panic_invalid_mir(&body.name, &errors, &super::print::print_body(body, tcx));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hir::Prim;
    use crate::region_walk::RegionSite;
    use crate::span::Span;
    use crate::ty::TyId;

    const R0: RegionId = RegionId(0);
    const R1: RegionId = RegionId(1);

    struct Env {
        tcx: TyCtx,
        int: TyId,
        unit: TyId,
        boolean: TyId,
        weak: TyId,
        /// A pointer-bearing value type (arena storage) and a two-element array.
        text: TyId,
        arr: TyId,
        /// A class, an array of text, an array of that class, an array of arrays of text, and `ArenaRef<Point>`.
        point: TyId,
        sarr: TyId,
        parr: TyId,
        narr: TyId,
        aref: TyId,
        /// `() -> i32`, the type of a closure value.
        func: TyId,
    }

    fn env() -> Env {
        let program = crate::parse_unnumbered("class Point {\n x: i32\n}\nfun main() {}\n").unwrap();
        let defs = crate::defs::DefTable::build(&program);
        let mut tcx = TyCtx::new(&defs);
        let int = tcx.prim_id(Prim::I32);
        let unit = tcx.prim_id(Prim::Unit);
        let boolean = tcx.prim_id(Prim::Bool);
        let weak = tcx.adap_ref(int);
        let text = tcx.string(false);
        let arr = tcx.array(int, 2);
        let point = tcx.class(defs.lookup_class("Point").unwrap(), Vec::new());
        let sarr = tcx.array(text, 2);
        let parr = tcx.array(point, 2);
        let narr = tcx.array(sarr, 1);
        let aref = tcx.arena_ref(point);
        let func = tcx.func(vec![], int);
        Env { tcx, int, unit, boolean, weak, text, arr, point, sarr, parr, narr, aref, func }
    }

    fn p(n: u32) -> Place {
        Place::local(Local(n))
    }

    fn stmt(kind: StmtKind) -> Statement {
        Statement { span: Span::default(), node: None, kind, debug: None, region: R0 }
    }

    fn local(ty: TyId, kind: LocalKind) -> LocalDecl {
        LocalDecl { ty, kind, name: None, region: R0 }
    }

    /// `_0` int return, `_1` adaptive `Ref<i32>` var, `_2` dynamic arena, `_3` unit obs, `_4` object handle (text), `_5` bool
    /// flag, `_6` two-element array, `_7` a second dynamic arena, `_8` and `_9` more handles (text). One region `r0`.
    fn mk(e: &Env, blocks: Vec<(Vec<StmtKind>, TermKind)>) -> Body {
        mk_ret(e, e.int, blocks)
    }

    fn mk_ret(e: &Env, ret: TyId, blocks: Vec<(Vec<StmtKind>, TermKind)>) -> Body {
        Body {
            name: "f".into(),
            locals: vec![
                local(ret, LocalKind::Return),
                local(e.weak, LocalKind::Var),
                local(e.unit, LocalKind::Hidden(HiddenKind::DynamicArena)),
                local(e.unit, LocalKind::Temp),
                local(e.text, LocalKind::Val),
                local(e.boolean, LocalKind::Temp),
                local(e.arr, LocalKind::Val),
                local(e.unit, LocalKind::Hidden(HiddenKind::DynamicArena)),
                local(e.text, LocalKind::Val),
                local(e.text, LocalKind::Val),
                local(e.sarr, LocalKind::Val),
                local(e.parr, LocalKind::Val),
                local(e.point, LocalKind::Val),
                local(e.point, LocalKind::Val),
                local(e.narr, LocalKind::Val),
                local(e.aref, LocalKind::Var),
                local(e.aref, LocalKind::Var),
                local(e.func, LocalKind::Var),
                local(e.point, LocalKind::Val),
            ],
            blocks: blocks
                .into_iter()
                .map(|(s, t)| Block { stmts: s.into_iter().map(stmt).collect(), term: Some(Terminator { span: Span::default(), node: None, kind: t, region: R0 }) })
                .collect(),
            regions: vec![RegionInfo { parent: None, site: RegionSite::Block, arena: 0 }],
            abi: CallAbi::default(),
            ret: Local(0),
            classes: Default::default(),
            env_modes: Vec::new(),
            openings: Vec::new(),
        }
    }

    const SP: StmtKind = StmtKind::CollectionSafepoint;

    fn go(b: u32) -> TermKind {
        TermKind::Goto(BlockId(b))
    }

    fn branch(then: u32, otherwise: u32) -> TermKind {
        TermKind::Switch { value: Operand::Copy(p(5)), cases: vec![(1, BlockId(then))], otherwise: BlockId(otherwise) }
    }

    fn call(target: u32) -> TermKind {
        TermKind::Call { callee: "g".into(), args: vec![], hidden: vec![], dest: p(0), target: Some(BlockId(target)), ret_borrows: vec![], vec_method: None, ret_origin: Default::default() }
    }

    fn placed(b: &Body) -> Vec<String> {
        placement(b).into_iter().map(|e| e.message).collect()
    }

    fn state(e: &Env, b: &Body) -> Vec<String> {
        let live = live_points(b, &e.tcx);
        super::super::lease::check_split(b, &e.tcx, &live, &super::super::Summaries::default()).expect("certified").0.into_iter().map(|(_, _, m)| m).filter(|m| m.starts_with("SP:")).collect()
    }

    fn has(msgs: &[String], needle: &str) {
        assert!(msgs.iter().any(|m| m.contains(needle)), "expected `{needle}` in {msgs:?}");
    }

    #[test]
    fn a_loop_that_never_polls_is_rejected_and_a_poll_on_the_backedge_fixes_it() {
        let e = env();
        let spin = |poll: bool| mk(&e, vec![(vec![], go(1)), (if poll { vec![SP] } else { vec![] }, go(1))]);
        has(&placed(&spin(false)), "is not preceded by a CollectionSafepoint");
        assert_eq!(placed(&spin(true)), Vec::<String>::new());
        // A poll elsewhere on the cycle (the header) is not a poll on the backedge: the latch still jumps back unpolled.
        let header_only = |latch: bool| mk(&e, vec![(vec![], go(1)), (vec![SP], branch(2, 3)), (if latch { vec![SP] } else { vec![] }, go(1)), (vec![SP], TermKind::Return)]);
        has(&placed(&header_only(false)), "backedge bb2 -> bb1");
        assert_eq!(placed(&header_only(true)), Vec::<String>::new());
    }

    #[test]
    fn an_inner_loop_needs_its_own_poll_even_when_the_outer_loop_has_one() {
        let e = env();
        // bb1 (polls) -> bb2 -> bb2 (inner, `continue` shape) or back to bb1; bb3 returns.
        let nested = |inner: bool| {
            mk(
                &e,
                vec![(vec![], go(1)), (vec![SP], branch(2, 3)), (if inner { vec![SP] } else { vec![] }, branch(2, 1)), (vec![SP], TermKind::Return)],
            )
        };
        has(&placed(&nested(false)), "is not preceded by a CollectionSafepoint");
        assert_eq!(placed(&nested(true)), Vec::<String>::new());
    }

    #[test]
    fn every_return_and_every_region_exit_polls() {
        let e = env();
        has(&placed(&mk(&e, vec![(vec![], TermKind::Return)])), "return is not preceded");
        assert_eq!(placed(&mk(&e, vec![(vec![SP], TermKind::Return)])), Vec::<String>::new());
        let exit = |poll: bool| mk(&e, vec![(vec![StmtKind::RegionEnter(R0), StmtKind::RegionExit(R0)].into_iter().chain(poll.then_some(SP)).chain([StmtKind::Assign(p(0), Rvalue::Use(Operand::Const(Const::Int(1)))), SP]).collect(), TermKind::Return)]);
        assert_eq!(placed(&exit(true)), Vec::<String>::new());
        has(&placed(&exit(false)), "region exit or reset is not followed");
        // A region exit followed by anything but a poll: the trailing poll before `return` does not count for it.
        let late = mk(&e, vec![(vec![StmtKind::RegionEnter(R0), StmtKind::RegionExit(R0), StmtKind::Assign(p(0), Rvalue::Use(Operand::Const(Const::Int(1)))), SP], TermKind::Return)]);
        has(&placed(&late), "region exit or reset is not followed");
        // Two exits in a row (a `return` out of two regions): the first one needs its own poll.
        let two = |mid: bool| mk(&e, vec![(vec![StmtKind::RegionEnter(R0), StmtKind::RegionEnter(R1), StmtKind::RegionExit(R1)].into_iter().chain(mid.then_some(SP)).chain([StmtKind::RegionExit(R0), SP]).collect(), TermKind::Return)]);
        assert_eq!(placed(&two(true)), Vec::<String>::new());
        has(&placed(&two(false)), "region exit or reset is not followed");
    }

    #[test]
    fn a_body_with_a_call_polls_on_entry_for_plain_closure_and_recursive_calls() {
        let e = env();
        let with = |first: Vec<StmtKind>, t: TermKind| mk(&e, vec![(first, t), (vec![SP], TermKind::Return)]);
        has(&placed(&with(vec![StmtKind::RegionEnter(R0)], call(1))), "does not poll on entry");
        assert_eq!(placed(&with(vec![StmtKind::RegionEnter(R0), SP], call(1))), Vec::<String>::new());
        let closure = TermKind::CallClosure { callee: Operand::Copy(p(1)), args: vec![], hidden: vec![], dest: p(0), target: Some(BlockId(1)) };
        has(&placed(&with(vec![], closure)), "does not poll on entry");
        // A body that calls itself is just a body with a call.
        let mut recursive = with(vec![], TermKind::Call { callee: "f".into(), args: vec![], hidden: vec![], dest: p(0), target: Some(BlockId(1)), ret_borrows: vec![], vec_method: None, ret_origin: Default::default() });
        has(&placed(&recursive), "does not poll on entry");
        recursive.blocks[0].stmts.push(stmt(SP));
        assert_eq!(placed(&recursive), Vec::<String>::new());
    }

    #[test]
    fn a_whole_handle_write_through_deref_ends_the_old_handle_but_a_field_write_needs_it() {
        let e = env();
        let (x, y) = (Local(12), Local(13));
        let live_at_poll = |dst: Place, src: Operand| {
            let b = mk(&e, vec![(vec![SP, StmtKind::Assign(dst, Rvalue::Use(src))], TermKind::Return)]);
            live_points(&b, &e.tcx).stmts.remove(&0).expect("a poll at site 0")
        };
        let deref = Place { local: x, proj: vec![Proj::Deref] };
        let handle = live_at_poll(deref, Operand::Copy(Place::local(y)));
        assert!(!handle.contains(&x) && handle.contains(&y), "`*x = y` redefines `x`: {handle:?}");
        let field = live_at_poll(Place { local: x, proj: vec![Proj::Field(0)] }, Operand::Const(Const::Int(1)));
        assert!(field.contains(&x), "a field write needs the live handle: {field:?}");
        let deref_field = live_at_poll(Place { local: x, proj: vec![Proj::Deref, Proj::Field(0)] }, Operand::Const(Const::Int(1)));
        assert!(deref_field.contains(&x), "{deref_field:?}");
    }

    fn observe() -> StmtKind {
        StmtKind::Observe { obs: Local(3), object: Local(4), absent: Local(5), value: Operand::Copy(p(1)) }
    }

    fn assign(dst: u32, src: u32) -> StmtKind {
        StmtKind::Assign(p(dst), Rvalue::Use(Operand::Copy(p(src))))
    }

    fn read_object() -> StmtKind {
        assign(0, 4)
    }

    fn init() -> Vec<StmtKind> {
        // `_1` is left unassigned: the target of the `Ref` is unknown, so the handle proves nothing about its payload.
        vec![StmtKind::RegionEnter(R0)]
    }

    fn create(a: u32) -> StmtKind {
        StmtKind::ArenaCreateDynamic { dst: Local(a), parent: ArenaTarget::Current, scoped: false }
    }

    fn root(owner: ArenaTarget, a: u32) -> StmtKind {
        StmtKind::RegisterStrongRoot { owner, arena: Local(a) }
    }

    fn alloc(dst: u32, arena: ArenaTarget) -> StmtKind {
        StmtKind::Alloc { dst: p(dst), kind: AllocKind::Array, arena }
    }

    /// Both elements of the two-element array `_6`.
    fn fill() -> Vec<StmtKind> {
        (0..2).map(|k| StmtKind::Assign(Place { local: Local(6), proj: vec![Proj::Index(Box::new(Operand::Const(Const::Int(k))))] }, Rvalue::Use(Operand::Const(Const::Int(1))))).collect()
    }

    fn call_with(args: Vec<Operand>, hidden: Vec<ArenaTarget>, target: u32) -> TermKind {
        TermKind::Call { callee: "g".into(), args, hidden, dest: p(0), target: Some(BlockId(target)), ret_borrows: vec![], vec_method: None, ret_origin: Default::default() }
    }

    /// `Observe`, then a switch on the absent flag: bb1 is the present path (runs `mid`, then `tail`), bb2 the absent one.
    fn observed(e: &Env, mid: Vec<StmtKind>, tail: (Vec<StmtKind>, TermKind), rest: Vec<(Vec<StmtKind>, TermKind)>) -> Body {
        let mut s = init();
        s.push(observe());
        let mut present = mid;
        present.extend(tail.0);
        let mut blocks = vec![(s, branch_absent()), (present, tail.1), (vec![SP], TermKind::Return)];
        blocks.extend(rest);
        mk(e, blocks)
    }

    fn branch_absent() -> TermKind {
        // Case 1 is "absent": that edge drops the pin, the other keeps it (`lease::edges`).
        TermKind::Switch { value: Operand::Copy(p(5)), cases: vec![(1, BlockId(2))], otherwise: BlockId(1) }
    }

    #[test]
    fn a_payload_handle_used_after_a_safepoint_needs_its_observation_pinned_or_registered() {
        let e = env();
        let run = |mid: Vec<StmtKind>| observed(&e, mid, (vec![SP, read_object()], TermKind::Return), vec![]);
        // Pinned across the safepoint, then used: protected by the pin.
        assert_eq!(state(&e, &run(vec![])), Vec::<String>::new());
        // Registered in the arena: protected until that arena dies.
        assert_eq!(state(&e, &run(vec![StmtKind::ObservationRegister { arena: ArenaTarget::Current, obs: Local(3) }])), Vec::<String>::new());
        // Released before the safepoint and still used after it: nothing keeps the payload alive.
        has(&state(&e, &run(vec![StmtKind::ObservationRelease(Local(3))])), "payload handle _4");
        // Released and not used after the safepoint: nothing to protect.
        let done = observed(&e, vec![StmtKind::ObservationRelease(Local(3))], (vec![SP], TermKind::Return), vec![]);
        assert_eq!(state(&e, &done), Vec::<String>::new());
        // A copy of the handle depends on the same pin.
        let copy = observed(&e, vec![assign(8, 4), StmtKind::ObservationRelease(Local(3))], (vec![SP, assign(0, 8)], TermKind::Return), vec![]);
        has(&state(&e, &copy), "payload handle _8");
    }

    #[test]
    fn a_payload_handle_across_a_call_is_protected_like_across_a_safepoint() {
        let e = env();
        let across = |release: bool| {
            let mid = if release { vec![StmtKind::ObservationRelease(Local(3))] } else { vec![] };
            observed(&e, mid, (vec![], call(3)), vec![(vec![read_object()], TermKind::Return)])
        };
        assert_eq!(state(&e, &across(false)), Vec::<String>::new());
        has(&state(&e, &across(true)), "after the call");
    }

    #[test]
    fn a_released_observation_does_not_hide_an_independent_strong_root() {
        let e = env();
        // `_4` is observed through a `Ref` whose target is the one dynamic arena `_2`: two independent protection paths.
        let run = |rooted: bool, release: bool| {
            let mut s = init();
            s.push(create(2));
            if rooted {
                s.push(root(ArenaTarget::Current, 2));
            }
            s.push(StmtKind::Ref(RefOp::Create { dst: p(1), source: ArenaTarget::Current, target: ArenaTarget::Fresh(2), object: Operand::Const(Const::None), adaptive: true }));
            s.push(observe());
            let mut present = vec![assign(8, 4)];
            if release {
                present.push(StmtKind::ObservationRelease(Local(3)));
            }
            present.extend([SP, assign(0, 8)]);
            mk(&e, vec![(s, branch_absent()), (present, TermKind::Return), (vec![SP], TermKind::Return)])
        };
        // The pin is released, the arena is rooted: the copy is protected by the root alone.
        assert_eq!(state(&e, &run(true, true)), Vec::<String>::new());
        // Neither path holds: both findings are reported.
        let both = state(&e, &run(false, true));
        has(&both, "strong root");
        has(&both, "may be released");
        // The pin alone still protects it.
        assert_eq!(state(&e, &run(false, false)), Vec::<String>::new());
    }

    #[test]
    fn a_pointer_into_a_dynamic_arena_needs_a_strong_root_that_is_still_open() {
        let e = env();
        let run = |rooted: bool| {
            let mut s = init();
            s.push(create(2));
            if rooted {
                s.push(root(ArenaTarget::Current, 2));
            }
            s.push(alloc(8, ArenaTarget::Fresh(2)));
            s.extend([SP, assign(0, 8)]);
            mk(&e, vec![(s, TermKind::Return)])
        };
        assert_eq!(state(&e, &run(true)), Vec::<String>::new());
        has(&state(&e, &run(false)), "strong root");
    }

    #[test]
    fn a_strong_root_protects_only_while_its_own_owner_is_protected() {
        let e = env();
        let chain = |outer: Option<ArenaTarget>| {
            let mut s = init();
            s.extend([create(2), create(7)]);
            // `_2` is rooted by the dynamic arena `_7`; `_7` is rooted by whatever `outer` says.
            s.push(root(ArenaTarget::Fresh(7), 2));
            s.extend(outer.map(|o| root(o, 7)));
            s.push(alloc(8, ArenaTarget::Fresh(2)));
            s.extend([SP, assign(0, 8)]);
            mk(&e, vec![(s, TermKind::Return)])
        };
        assert_eq!(state(&e, &chain(Some(ArenaTarget::Current))), Vec::<String>::new());
        // The owner of the root has no root of its own: nothing proves the chain.
        has(&state(&e, &chain(None)), "no protected strong root");
        // Two arenas rooting each other protect nothing.
        let mut s = init();
        s.extend([create(2), create(7), root(ArenaTarget::Fresh(7), 2), root(ArenaTarget::Fresh(2), 7), alloc(8, ArenaTarget::Fresh(2)), SP, assign(0, 8)]);
        has(&state(&e, &mk(&e, vec![(s, TermKind::Return)])), "no protected strong root");
    }

    #[test]
    fn a_root_needed_on_one_path_only_is_judged_on_the_paths_that_reach_the_pointer() {
        let e = env();
        // `_8` points into the dynamic arena `_2` (rooted) on one arm and into the lexical arena on the other.
        let arms = |rooted: bool| {
            mk(
                &e,
                vec![
                    (vec![StmtKind::RegionEnter(R0), create(2)], branch(1, 2)),
                    (if rooted { vec![root(ArenaTarget::Current, 2), alloc(8, ArenaTarget::Fresh(2))] } else { vec![alloc(8, ArenaTarget::Fresh(2))] }, go(3)),
                    (vec![alloc(8, ArenaTarget::Current)], go(3)),
                    (vec![SP, assign(0, 8)], TermKind::Return),
                ],
            )
        };
        assert_eq!(state(&e, &arms(true)), Vec::<String>::new());
        has(&state(&e, &arms(false)), "strong root");
    }

    #[test]
    fn a_merged_pointer_keeps_its_owners_through_a_copy() {
        let e = env();
        // `_8` points into `_2` (rooted) or `_7` (not rooted) depending on the path; only the copy `_9` is used after.
        let merged = |both_rooted: bool| {
            mk(
                &e,
                vec![
                    (vec![StmtKind::RegionEnter(R0), create(2), create(7), root(ArenaTarget::Current, 2)], branch(1, 2)),
                    (vec![alloc(8, ArenaTarget::Fresh(2))], go(3)),
                    (if both_rooted { vec![root(ArenaTarget::Current, 7), alloc(8, ArenaTarget::Fresh(7))] } else { vec![alloc(8, ArenaTarget::Fresh(7))] }, go(3)),
                    (vec![assign(9, 8), SP, assign(0, 9)], TermKind::Return),
                ],
            )
        };
        assert_eq!(state(&e, &merged(true)), Vec::<String>::new());
        has(&state(&e, &merged(false)), "strong root");
    }

    #[test]
    fn a_returned_pointer_is_live_at_the_final_poll_and_needs_protection() {
        let e = env();
        let ret = |rooted: bool| {
            let mut s = vec![StmtKind::RegionEnter(R0), create(2)];
            s.extend(rooted.then(|| root(ArenaTarget::Current, 2)));
            s.extend([alloc(0, ArenaTarget::Fresh(2)), SP]);
            mk_ret(&e, e.text, vec![(s, TermKind::Return)])
        };
        assert_eq!(state(&e, &ret(true)), Vec::<String>::new());
        has(&state(&e, &ret(false)), "strong root");
    }

    #[test]
    fn missing_provenance_is_a_finding_never_silently_safe() {
        let e = env();
        // `_8` is read after the poll but nothing ever assigned it.
        has(&state(&e, &mk(&e, vec![(vec![SP, assign(0, 8)], TermKind::Return)])), "no proven protection path");
        // Derived from an unassigned pointer: unproven as well.
        has(&state(&e, &mk(&e, vec![(vec![assign(9, 8), SP, assign(0, 9)], TermKind::Return)])), "no proven protection path");
        // Derived from a lexical allocation: proven.
        assert_eq!(state(&e, &mk(&e, vec![(vec![StmtKind::RegionEnter(R0), alloc(8, ArenaTarget::Current), assign(9, 8), SP, assign(0, 9)], TermKind::Return)])), Vec::<String>::new());
        // A constant is static storage.
        let konst = StmtKind::Assign(p(8), Rvalue::Use(Operand::Const(Const::None)));
        assert_eq!(state(&e, &mk(&e, vec![(vec![konst, SP, assign(0, 8)], TermKind::Return)])), Vec::<String>::new());
    }

    #[test]
    fn a_dynamic_arena_handed_to_a_call_needs_a_protected_root() {
        let e = env();
        let run = |rooted: bool| {
            let mut s = vec![StmtKind::RegionEnter(R0), create(2)];
            s.extend(rooted.then(|| root(ArenaTarget::Current, 2)));
            mk(&e, vec![(s, call_with(vec![], vec![ArenaTarget::Fresh(2)], 1)), (vec![SP], TermKind::Return)])
        };
        assert_eq!(state(&e, &run(true)), Vec::<String>::new());
        has(&state(&e, &run(false)), "handed to the call");
    }

    /// Observe the `Ref` `_1`, copy the payload handle into `_8`, run `between`, poll and read the copy.
    fn observed_copy(e: &Env, setup: Vec<StmtKind>, between: Vec<StmtKind>) -> Body {
        let mut s = init();
        s.extend(setup);
        s.push(observe());
        let mut present = vec![assign(8, 4)];
        present.extend(between);
        present.extend([SP, assign(0, 8)]);
        mk(e, vec![(s, branch_absent()), (present, TermKind::Return), (vec![SP], TermKind::Return)])
    }

    fn release() -> StmtKind {
        StmtKind::ObservationRelease(Local(3))
    }

    #[test]
    fn a_registered_weak_slot_does_not_protect_a_payload_after_the_observation_is_released() {
        let e = env();
        // The slot is registered for release in the arena, which only keeps its metadata: the observation is the pin.
        let reg = StmtKind::RegisterDrop { arena: ArenaTarget::Current, place: p(1), glue: DropGlue::RefSlot };
        has(&state(&e, &observed_copy(&e, vec![reg.clone()], vec![release()])), "payload handle _8");
        assert_eq!(state(&e, &observed_copy(&e, vec![reg], vec![])), Vec::<String>::new());
    }

    #[test]
    fn a_weak_argument_does_not_protect_an_observed_payload_after_release() {
        let e = env();
        let mut b = observed_copy(&e, vec![], vec![release()]);
        b.locals[1].kind = LocalKind::Arg;
        has(&state(&e, &b), "payload handle _8");
    }

    #[test]
    fn a_weak_stored_in_a_protected_object_does_not_protect_its_target_through_the_holder() {
        let e = env();
        // `_9` is a lexical object (protected); its field is the `Ref` being observed.
        let field = Place { local: Local(9), proj: vec![Proj::Field(0)] };
        let run = |rel: bool| {
            let mut s = vec![StmtKind::RegionEnter(R0), alloc(9, ArenaTarget::Current)];
            s.push(StmtKind::Observe { obs: Local(3), object: Local(4), absent: Local(5), value: Operand::Copy(field.clone()) });
            let mut present = vec![assign(8, 4)];
            present.extend(rel.then(release));
            present.extend([SP, assign(0, 8)]);
            mk(&e, vec![(s, branch_absent()), (present, TermKind::Return), (vec![SP], TermKind::Return)])
        };
        has(&state(&e, &run(true)), "payload handle _8");
    }

    #[test]
    fn reassigning_a_reference_does_not_launder_the_protection_of_an_earlier_target() {
        let e = env();
        let create_ref = |target: u32| StmtKind::Ref(RefOp::Create { dst: p(1), source: ArenaTarget::Current, target: ArenaTarget::Fresh(target), object: Operand::Const(Const::None), adaptive: true });
        // `_1` pointed at the unrooted `_2` when observed; pointing it at the rooted `_7` afterwards changes nothing.
        let setup = vec![create(2), create(7), root(ArenaTarget::Current, 7), create_ref(2)];
        has(&state(&e, &observed_copy(&e, setup, vec![release(), create_ref(7)])), "strong root");
    }

    #[test]
    fn a_reused_observation_slot_cannot_protect_a_payload_of_an_earlier_observation() {
        let e = env();
        let again = observe();
        // `_8` came from the first observation; the slot is released, observed again, and `_8` is read after the poll.
        // The earlier pin is revoked, so nothing proves the payload is protected any more.
        has(&state(&e, &observed_copy(&e, vec![], vec![release(), again.clone()])), "SP: _8 has no proven protection path");
        // Without the reuse the first pin still holds.
        assert_eq!(state(&e, &observed_copy(&e, vec![], vec![])), Vec::<String>::new());
    }

    #[test]
    fn a_root_registered_on_one_branch_does_not_protect_after_the_join() {
        let e = env();
        let b = mk(
            &e,
            vec![
                (vec![StmtKind::RegionEnter(R0), create(2)], branch(1, 2)),
                (vec![root(ArenaTarget::Current, 2)], go(3)),
                (vec![], go(3)),
                (vec![alloc(8, ArenaTarget::Fresh(2)), SP, assign(0, 8)], TermKind::Return),
            ],
        );
        has(&state(&e, &b), "strong root");
    }

    #[test]
    fn a_protection_chain_on_one_branch_survives_a_join_with_an_unrelated_pointer() {
        let e = env();
        // The dynamic arena `_2` exists before the branch. Arm 1 roots it lexically, makes `_7` (rooted by `_2`) and points
        // `_8` into `_7`; arm 2 points `_8` into lexical memory. The join must keep each pointer's own chain.
        let b = mk(
            &e,
            vec![
                (vec![StmtKind::RegionEnter(R0), create(2), create(7)], branch(1, 2)),
                (vec![root(ArenaTarget::Current, 2), root(ArenaTarget::Fresh(2), 7), alloc(8, ArenaTarget::Fresh(7))], go(3)),
                (vec![alloc(8, ArenaTarget::Current)], go(3)),
                (vec![SP, assign(0, 8)], TermKind::Return),
            ],
        );
        assert_eq!(state(&e, &b), Vec::<String>::new());
    }

    #[test]
    fn a_pointer_into_an_earlier_instance_of_a_loop_arena_is_not_protected_by_a_later_root() {
        let e = env();
        // Iteration 1 roots `_2` and points `_8` into it; the loop re-creates `_2` (a new instance, rooted from now on).
        let b = mk(
            &e,
            vec![
                (vec![StmtKind::RegionEnter(R0), create(2), root(ArenaTarget::Current, 2), alloc(8, ArenaTarget::Fresh(2))], go(1)),
                (vec![create(2), root(ArenaTarget::Current, 2), SP, assign(0, 8)], TermKind::Return),
            ],
        );
        has(&state(&e, &b), "earlier instance");
    }

    #[test]
    fn an_observation_registered_in_an_unprotected_dynamic_arena_does_not_keep_the_payload_alive() {
        let e = env();
        let run = |rooted: bool| {
            let mut s = init();
            // The target lives in the unrooted dynamic arena `_7`; the observation is registered in `_2`.
            s.extend([create(2), create(7)]);
            s.extend(rooted.then(|| root(ArenaTarget::Current, 2)));
            s.push(StmtKind::Ref(RefOp::Create { dst: p(1), source: ArenaTarget::Current, target: ArenaTarget::Fresh(7), object: Operand::Const(Const::None), adaptive: true }));
            s.push(observe());
            let present = vec![assign(8, 4), StmtKind::ObservationRegister { arena: ArenaTarget::Fresh(2), obs: Local(3) }, SP, assign(0, 8)];
            mk(&e, vec![(s, branch_absent()), (present, TermKind::Return), (vec![SP], TermKind::Return)])
        };
        assert_eq!(state(&e, &run(true)), Vec::<String>::new());
        has(&state(&e, &run(false)), "payload handle _8");
    }

    #[test]
    fn dropping_or_moving_the_reference_neither_adds_nor_removes_protection() {
        let e = env();
        // After `Observe` the observation owns its guard: the `Ref` slot can go without releasing the pin.
        let dropped = StmtKind::Ref(RefOp::Drop(Operand::Copy(p(1))));
        assert_eq!(state(&e, &observed_copy(&e, vec![], vec![dropped.clone()])), Vec::<String>::new());
        has(&state(&e, &observed_copy(&e, vec![], vec![dropped, release()])), "payload handle _8");
        let moved = StmtKind::Ref(RefOp::MoveOut { dst: p(9), src: p(1) });
        has(&state(&e, &observed_copy(&e, vec![], vec![moved, release()])), "payload handle _8");
    }

    #[test]
    fn a_live_weak_handle_without_payload_access_survives_loop_backedges() {
        let e = env();
        // `_1` is a `Ref` kept across a loop whose latch polls; nothing reads a payload through it.
        let b = mk(&e, vec![(init(), go(1)), (vec![], branch(2, 3)), (vec![assign(1, 1), SP], go(1)), (vec![SP], TermKind::Return)]);
        assert_eq!(state(&e, &b), Vec::<String>::new());
        assert_eq!(placed(&b), Vec::<String>::new());
    }

    #[test]
    fn a_projection_that_leaves_the_holders_arena_needs_its_own_proof() {
        let e = env();
        let one = Place { local: Local(6), proj: vec![Proj::Field(0)] };
        let two = Place { local: Local(6), proj: vec![Proj::Field(0), Proj::Field(1)] };
        let load = |from: Place| {
            let s = vec![StmtKind::RegionEnter(R0), alloc(6, ArenaTarget::Current), StmtKind::Assign(p(8), Rvalue::Use(Operand::Copy(from))), SP, assign(0, 8)];
            state(&e, &mk(&e, vec![(s, TermKind::Return)]))
        };
        // One class field of a lexical holder lives in the holder's arena.
        assert!(load(one).iter().all(|m| !m.contains("_8")), "{:?}", load(Place { local: Local(6), proj: vec![Proj::Field(0)] }));
        // A second class field reaches another object whose arena is not known: not protected by the holder.
        has(&load(two), "SP: _8 has no proven protection path");
    }

    #[test]
    fn many_sequential_branches_keep_the_abstract_state_bounded() {
        let e = env();
        // 60 diamonds in a row, each arm pointing `_8` at a different arena: the alternatives per pointer are capped
        // (`MAX_ALTS`), the analysis terminates at once, and the capped state is still sound (unrooted arenas reject).
        let mut blocks = vec![(vec![StmtKind::RegionEnter(R0), create(2), create(7)], go(1))];
        for k in 0..60u32 {
            let head = 1 + 3 * k;
            blocks.push((vec![], branch(head + 1, head + 2)));
            blocks.push((vec![alloc(8, ArenaTarget::Fresh(2))], go(head + 3)));
            blocks.push((vec![alloc(8, ArenaTarget::Fresh(7))], go(head + 3)));
        }
        let end = 1 + 3 * 60;
        blocks.push((vec![SP, assign(0, 8)], TermKind::Return));
        assert_eq!(blocks.len() as u32, end + 1);
        // the last diamond's join is block `end`; fix the final gotos to land there
        let msgs = state(&e, &mk(&e, blocks));
        has(&msgs, "strong root");
    }

    #[test]
    fn a_call_result_that_may_point_into_an_argument_is_judged_by_the_argument() {
        let e = env();
        let run = |borrowed: bool| {
            let t = TermKind::Call { callee: "g".into(), args: vec![Operand::Copy(p(8))], hidden: vec![ArenaTarget::Current], dest: p(9), target: Some(BlockId(1)), ret_borrows: if borrowed { vec![0] } else { vec![] }, vec_method: None, ret_origin: if borrowed { Default::default() } else { RetOrigin::Fresh } };
            mk(&e, vec![(vec![StmtKind::RegionEnter(R0), create(2), alloc(8, ArenaTarget::Fresh(2))], t), (vec![SP, assign(0, 9)], TermKind::Return)])
        };
        // As the verifier stands, the claim is not honoured (#571).
        has(&state(&e, &run(false)), "SP: _9 points into dynamic arena _2");
        // Synthetic premise, not a fact: from here the claim counts as proven (#576 has to prove it).
        let _proven = super::super::lease::AssumeFreshProven::new();
        // An owned result is allocated in the arena the call was given (lexical here); a returned borrow lives wherever its
        // argument does, here in the unrooted dynamic arena.
        // (`Fresh` is the planner's evidence that the callee built the value itself; `Unknown` is what a forwarded owned
        // argument looks like, and is judged by the argument exactly like a borrow.)
        assert!(state(&e, &run(false)).iter().all(|m| !m.contains("_9")), "{:?}", state(&e, &run(false)));
        has(&state(&e, &run(true)), "SP: _9 points into dynamic arena _2");
    }

    #[test]
    fn a_closure_environment_is_only_as_protected_as_the_pointers_it_captured() {
        let e = env();
        let run = |rooted: bool| {
            let mut s = vec![StmtKind::RegionEnter(R0), create(2)];
            s.extend(rooted.then(|| root(ArenaTarget::Current, 2)));
            s.extend([
                alloc(8, ArenaTarget::Fresh(2)),
                StmtKind::Assign(p(9), Rvalue::Closure { function: "k".into(), captures: vec![Operand::Copy(p(8))], modes: vec![crate::hir::CaptureMode::ByValue], owned_refs: vec![false], arena: ArenaTarget::Current }),
                SP,
                assign(0, 9),
            ]);
            state(&e, &mk(&e, vec![(s, TermKind::Return)]))
        };
        assert!(run(true).iter().all(|m| !m.contains("_9")), "{:?}", run(true));
        has(&run(false), "SP: _9 points into dynamic arena _2");
    }

    // --- arena instance identity (#390): evidence about an earlier instance is never rebuilt from a later one ---

    /// `_1` stays unassigned (its target is unknown, so only the observation's registration can protect the payload).
    /// Observes into `_3`, then in the present arm runs `body` before the poll that precedes the read of the copy `_8`.
    fn registered_in_dyn(e: &Env, pre: Vec<StmtKind>, body: Vec<StmtKind>) -> Body {
        let mut s = init();
        s.extend(pre);
        s.push(observe());
        let mut present = vec![assign(8, 4)];
        present.extend(body);
        present.extend([SP, assign(0, 8)]);
        mk(e, vec![(s, branch_absent()), (present, TermKind::Return), (vec![SP], TermKind::Return)])
    }

    fn register_in(a: u32) -> StmtKind {
        StmtKind::ObservationRegister { arena: ArenaTarget::Fresh(a), obs: Local(3) }
    }

    #[test]
    fn an_observation_registered_in_an_earlier_arena_instance_is_not_protected_by_the_new_roots() {
        let e = env();
        // Same instance, rooted: the registry's arena is alive, so the pin lives.
        let ok = registered_in_dyn(&e, vec![create(2), root(ArenaTarget::Current, 2)], vec![register_in(2)]);
        assert_eq!(state(&e, &ok), Vec::<String>::new());
        // `_2` is created again and only the new instance is rooted: the registration belongs to the old one.
        let bad = registered_in_dyn(&e, vec![create(2)], vec![register_in(2), create(2), root(ArenaTarget::Current, 2)]);
        has(&state(&e, &bad), "payload handle _8");
    }

    #[test]
    fn a_stale_cleanup_registration_cannot_protect_a_newer_observation_of_the_same_slot() {
        let e = env();
        // Slot `_3` is registered in `_2`, released, then observed again: the old registry can still consume the new pin
        // when `_2` is destroyed, so the new observation is only as protected as `_2`.
        let reuse = |rooted: bool| {
            let pre = if rooted { vec![create(2), root(ArenaTarget::Current, 2)] } else { vec![create(2)] };
            registered_in_dyn(&e, pre, vec![register_in(2), release(), observe(), assign(8, 4)])
        };
        assert_eq!(state(&e, &reuse(true)), Vec::<String>::new());
        has(&state(&e, &reuse(false)), "payload handle _8");
        // ... and after `_2` is created again the old registry belongs to a different instance of it.
        let again = registered_in_dyn(&e, vec![create(2), root(ArenaTarget::Current, 2)], vec![register_in(2), release(), create(2), root(ArenaTarget::Current, 2), observe(), assign(8, 4)]);
        has(&state(&e, &again), "payload handle _8");
    }

    fn create_ref(target: u32) -> StmtKind {
        StmtKind::Ref(RefOp::Create { dst: p(1), source: ArenaTarget::Current, target: ArenaTarget::Fresh(target), object: Operand::Const(Const::None), adaptive: true })
    }

    /// The `Ref` `_1` targets the arena `_2`; `between` runs, then `_1` is observed and the observation released.
    fn old_ref(e: &Env, between: Vec<StmtKind>) -> Body {
        let mut s = init();
        s.extend([create(2), create_ref(2)]);
        s.extend(between);
        s.push(observe());
        mk(e, vec![(s, branch_absent()), (vec![assign(8, 4), release(), SP, assign(0, 8)], TermKind::Return), (vec![SP], TermKind::Return)])
    }

    #[test]
    fn a_ref_to_an_earlier_arena_instance_is_not_protected_by_the_roots_of_the_new_one() {
        let e = env();
        // Rooted, same instance: protected by the root alone after the pin is released.
        assert_eq!(state(&e, &old_ref(&e, vec![root(ArenaTarget::Current, 2)])), Vec::<String>::new());
        // `_2` is created again and only the new instance is rooted; the `Ref` still targets the old one.
        has(&state(&e, &old_ref(&e, vec![create(2), root(ArenaTarget::Current, 2)])), "earlier instance");
    }

    #[test]
    fn copying_moving_and_rehoming_a_ref_keeps_the_identity_of_its_target() {
        let e = env();
        let again = [create(2), root(ArenaTarget::Current, 2)];
        let via = |op: StmtKind| old_ref(&e, again.iter().cloned().chain([op]).collect());
        has(&state(&e, &via(StmtKind::Ref(RefOp::Clone { dst: p(1), src: Operand::Copy(p(1)) }))), "earlier instance");
        has(&state(&e, &via(StmtKind::Ref(RefOp::MoveOut { dst: p(1), src: p(1) }))), "earlier instance");
        has(&state(&e, &via(StmtKind::Ref(RefOp::Rehome { dst: p(1), owner: ArenaTarget::Current, value: Operand::Copy(p(1)), adaptive: true, keep: false }))), "earlier instance");
        // Pointing the `Ref` at the new instance is a different matter: that one is rooted.
        let fresh = vec![create(2), root(ArenaTarget::Current, 2), create_ref(2)];
        assert_eq!(state(&e, &old_ref(&e, fresh)), Vec::<String>::new());
    }

    #[test]
    fn a_ref_to_an_earlier_instance_stays_old_across_a_join_and_a_loop() {
        let e = env();
        // One arm re-creates (and roots) `_2`, the other does not; the `Ref` is observed after the join.
        let join = mk(
            &e,
            vec![
                (init().into_iter().chain([create(2), create_ref(2)]).collect(), branch(1, 2)),
                (vec![create(2), root(ArenaTarget::Current, 2)], go(3)),
                (vec![root(ArenaTarget::Current, 2)], go(3)),
                (vec![observe()], branch_absent_to(5, 4)),
                (vec![assign(8, 4), release(), SP, assign(0, 8)], TermKind::Return),
                (vec![SP], TermKind::Return),
            ],
        );
        has(&state(&e, &join), "earlier instance");
        // A loop that re-creates `_2` every iteration keeps the previous iteration's `Ref` old.
        let looped = mk(
            &e,
            vec![
                (init().into_iter().chain([create(2), create_ref(2)]).collect(), go(1)),
                (vec![create(2), root(ArenaTarget::Current, 2), observe()], branch_absent_to(3, 2)),
                (vec![assign(8, 4), release(), SP, assign(0, 8)], go(1)),
                (vec![SP], TermKind::Return),
            ],
        );
        has(&state(&e, &looped), "earlier instance");
    }

    fn branch_absent_to(absent: u32, present: u32) -> TermKind {
        TermKind::Switch { value: Operand::Copy(p(5)), cases: vec![(1, BlockId(absent))], otherwise: BlockId(present) }
    }

    #[test]
    fn recreating_an_intermediate_owner_drops_the_edges_it_owned() {
        let e = env();
        let run = |recreate: bool, relink: bool| {
            let mut s = init();
            s.extend([create(2), create(7), root(ArenaTarget::Current, 2), root(ArenaTarget::Fresh(2), 7)]);
            if recreate {
                s.push(create(2));
            }
            if relink {
                s.extend([root(ArenaTarget::Current, 2), root(ArenaTarget::Fresh(2), 7)]);
            }
            s.extend([alloc(8, ArenaTarget::Fresh(7)), SP, assign(0, 8)]);
            state(&e, &mk(&e, vec![(s, TermKind::Return)]))
        };
        assert_eq!(run(false, false), Vec::<String>::new());
        // The new `_2` owns no root edge: a pointer into `_7` taken now has no proven chain.
        has(&run(true, false), "strong root");
        // Registering the owner and the link again for the new instance rebuilds the chain legitimately.
        assert_eq!(run(true, true), Vec::<String>::new());
    }

    #[test]
    fn a_late_root_cannot_revive_protection_of_an_earlier_instance_and_a_join_keeps_both_instances_apart() {
        let e = env();
        let late = mk(&e, vec![(vec![StmtKind::RegionEnter(R0), create(2), alloc(8, ArenaTarget::Fresh(2)), create(2), root(ArenaTarget::Current, 2), SP, assign(0, 8)], TermKind::Return)]);
        has(&state(&e, &late), "earlier instance");
        // `_8` points into the first instance; one arm re-creates and roots `_2`, the other roots the first instance.
        let join = mk(
            &e,
            vec![
                (vec![StmtKind::RegionEnter(R0), create(2), alloc(8, ArenaTarget::Fresh(2))], branch(1, 2)),
                (vec![create(2), root(ArenaTarget::Current, 2)], go(3)),
                (vec![root(ArenaTarget::Current, 2)], go(3)),
                (vec![SP, assign(0, 8)], TermKind::Return),
            ],
        );
        has(&state(&e, &join), "earlier instance");
    }

    #[test]
    fn an_alias_of_itself_keeps_the_provenance_it_had_and_an_arena_ref_join_adds_nothing() {
        let e = env();
        // `_8 = copy _8` just before the poll: the unrooted arena behind `_8` is still the arena behind `_8`.
        let b = mk(&e, vec![(vec![StmtKind::RegionEnter(R0), create(2), alloc(8, ArenaTarget::Fresh(2)), assign(8, 8), SP, assign(0, 8)], TermKind::Return)]);
        let msgs = state(&e, &b);
        has(&msgs, "strong root");
        // The provenance the local had is kept, so the finding names the arena and nothing says the provenance is unknown.
        assert!(msgs.iter().all(|m| !m.contains("no proven protection path")), "{msgs:?}");
        // A self-copy of an unassigned pointer is still unproven, never static storage.
        has(&state(&e, &mk(&e, vec![(vec![assign(8, 8), SP, assign(0, 8)], TermKind::Return)])), "no proven protection path");
    }

    fn at(local: u32, k: i64) -> Place {
        Place { local: Local(local), proj: vec![Proj::Index(Box::new(Operand::Const(Const::Int(k))))] }
    }

    #[test]
    fn a_text_element_of_a_fixed_array_lives_in_the_arrays_arena() {
        let e = env();
        let load = |arena: ArenaTarget, pre: Vec<StmtKind>| {
            let mut s = vec![StmtKind::RegionEnter(R0)];
            s.extend(pre);
            s.extend([alloc(10, arena), StmtKind::Assign(p(8), Rvalue::Use(Operand::Copy(at(10, 0)))), SP, assign(0, 8)]);
            state(&e, &mk(&e, vec![(s, TermKind::Return)]))
        };
        // A lexical array: its strings live in a lexical arena, never collected.
        assert_eq!(load(ArenaTarget::Current, vec![]), Vec::<String>::new());
        // A rooted dynamic array: protected by the root.
        assert_eq!(load(ArenaTarget::Fresh(2), vec![create(2), root(ArenaTarget::Current, 2)]), Vec::<String>::new());
        // An unrooted dynamic array: the element has the array's missing protection.
        has(&load(ArenaTarget::Fresh(2), vec![create(2)]), "strong root");
    }

    #[test]
    fn a_class_handle_in_a_lexical_array_keeps_the_arena_it_was_stored_with() {
        let e = env();
        // `_12` is an object in the unrooted dynamic arena `_2`; the lexical array `_11` holds the handle, and the element is
        // loaded back into `_13`. The array's lifetime says nothing about the object's arena (`materialize` passes class
        // handles through), so `_13` must not be accepted on its account.
        let s = vec![StmtKind::RegionEnter(R0), create(2), alloc(11, ArenaTarget::Current), alloc(12, ArenaTarget::Fresh(2)), StmtKind::Assign(at(11, 0), Rvalue::Use(Operand::Copy(p(12)))), StmtKind::Assign(p(13), Rvalue::Use(Operand::Copy(at(11, 0)))), SP, assign(0, 13)];
        has(&state(&e, &mk(&e, vec![(s, TermKind::Return)])), "SP: _13 has no proven protection path");
        // The handle itself is judged by its own provenance: the object in the unrooted arena is reported where it is read.
        let direct = vec![StmtKind::RegionEnter(R0), create(2), alloc(12, ArenaTarget::Fresh(2)), SP, assign(0, 12)];
        has(&state(&e, &mk(&e, vec![(direct, TermKind::Return)])), "strong root");
    }

    #[test]
    fn nested_arrays_cannot_launder_the_provenance_of_what_they_hold() {
        let e = env();
        let nested = Place { local: Local(14), proj: vec![Proj::Index(Box::new(Operand::Const(Const::Int(0)))), Proj::Index(Box::new(Operand::Const(Const::Int(0))))] };
        let s = vec![StmtKind::RegionEnter(R0), alloc(14, ArenaTarget::Current), StmtKind::Assign(p(8), Rvalue::Use(Operand::Copy(nested))), SP, assign(0, 8)];
        has(&state(&e, &mk(&e, vec![(s, TermKind::Return)])), "SP: _8 has no proven protection path");
    }

    // --- reference targets and arena operands read from objects (#390) ---

    fn field0(local: u32) -> Place {
        Place { local: Local(local), proj: vec![Proj::Field(0)] }
    }

    /// Observe the `ArenaRef` `_15`, copy the payload handle into `_8`, release the observation, poll and read the copy.
    fn observe_ref(e: &Env, setup: Vec<StmtKind>) -> Body {
        let mut s = vec![StmtKind::RegionEnter(R0)];
        s.extend(setup);
        s.push(StmtKind::Observe { obs: Local(3), object: Local(4), absent: Local(5), value: Operand::Copy(p(15)) });
        let mut b = mk(e, vec![(s, branch_absent()), (vec![assign(8, 4), release(), SP, assign(0, 8)], TermKind::Return), (vec![SP], TermKind::Return)]);
        with_point_field(&mut b, e.aref);
        b
    }

    /// The class `Point` of the fixtures has one field of type `field`.
    fn with_point_field(b: &mut Body, field: TyId) {
        b.classes = std::rc::Rc::new(std::collections::HashMap::from([("Point".to_string(), vec![field])]));
    }

    fn create_aref(dst: u32, target: ArenaTarget) -> StmtKind {
        StmtKind::Ref(RefOp::Create { dst: p(dst), source: ArenaTarget::Current, target, object: Operand::Const(Const::None), adaptive: false })
    }

    fn register_clone(local: u32) -> StmtKind {
        // A clone is a counted lease that must be registered for release before the next poll (T1).
        StmtKind::RegisterDrop { arena: ArenaTarget::Current, place: p(local), glue: DropGlue::RefSlot }
    }

    #[test]
    fn an_arena_ref_cloned_out_of_a_dynamic_object_into_a_lexical_temporary_keeps_its_target() {
        let e = env();
        let clone = || StmtKind::Ref(RefOp::Clone { dst: p(15), src: Operand::Copy(field0(12)) });
        // The object lives in the rooted arena `_2`; the clone is a lexical temporary but points where the field pointed.
        let ok = observe_ref(&e, vec![create(2), root(ArenaTarget::Current, 2), alloc(12, ArenaTarget::Fresh(2)), clone(), register_clone(15)]);
        assert_eq!(state(&e, &ok), Vec::<String>::new());
        // The arena is created again and only the new instance is rooted: the clone's declaration region proves nothing.
        let bad = observe_ref(&e, vec![create(2), root(ArenaTarget::Current, 2), alloc(12, ArenaTarget::Fresh(2)), clone(), register_clone(15), create(2), root(ArenaTarget::Current, 2)]);
        has(&state(&e, &bad), "earlier instance");
        // And an unrooted holder gives the clone no protection either.
        let unrooted = observe_ref(&e, vec![create(2), alloc(12, ArenaTarget::Fresh(2)), clone(), register_clone(15)]);
        has(&state(&e, &unrooted), "strong root");
    }

    #[test]
    fn an_arena_ref_initialised_by_create_on_one_branch_and_clone_on_the_other_stays_valid_at_the_join() {
        let e = env();
        let b = |rooted: bool| {
            mk(
                &e,
                vec![
                    (vec![StmtKind::RegionEnter(R0), create(2)].into_iter().chain(rooted.then(|| root(ArenaTarget::Current, 2))).chain([create_aref(16, ArenaTarget::Fresh(2))]).collect(), branch(1, 2)),
                    (vec![create_aref(15, ArenaTarget::Fresh(2))], go(3)),
                    (vec![StmtKind::Ref(RefOp::Clone { dst: p(15), src: Operand::Copy(p(16)) }), register_clone(15)], go(3)),
                    (vec![StmtKind::Observe { obs: Local(3), object: Local(4), absent: Local(5), value: Operand::Copy(p(15)) }], branch_absent_to(5, 4)),
                    (vec![assign(8, 4), release(), SP, assign(0, 8)], TermKind::Return),
                    (vec![SP], TermKind::Return),
                ],
            )
        };
        assert_eq!(state(&e, &b(true)), Vec::<String>::new());
        has(&state(&e, &b(false)), "strong root");
    }

    #[test]
    fn a_reference_created_through_the_arena_of_an_earlier_object_targets_the_earlier_instance() {
        let e = env();
        // Object `_12` is allocated in instance A of `_2`; `_2` is then created again and only B is rooted.
        let stale = |recreate: bool| {
            let mut setup = vec![create(2), root(ArenaTarget::Current, 2), alloc(12, ArenaTarget::Fresh(2))];
            if recreate {
                setup.extend([create(2), root(ArenaTarget::Current, 2)]);
            }
            setup.push(create_aref(15, ArenaTarget::ObjectArena(Local(12))));
            observe_ref(&e, setup)
        };
        // Valid: an independently protected current object.
        assert_eq!(state(&e, &stale(false)), Vec::<String>::new());
        has(&state(&e, &stale(true)), "earlier instance");
        // An object whose arena cannot be named (never assigned): the reference has no provable target.
        let unknown = observe_ref(&e, vec![create_aref(15, ArenaTarget::ObjectArena(Local(12)))]);
        has(&state(&e, &unknown), "SP:");
    }

    #[test]
    fn an_object_whose_provenance_names_other_arenas_than_its_recorded_one_has_no_provable_arena() {
        let e = env();
        // The call is given the rooted arena `_2`; the argument lives in the rooted arena `_7`. An owned result lives in `_2`.
        // A returned borrow of the argument lives in `_7`: `_2` is only where the call was told to allocate, so the object's
        // arena is not `_2`, and a reference created through it has no provable target (both arenas are rooted here, so the
        // only thing that can reject the second case is the missing identity).
        let run = |borrowed: bool| {
            let t = TermKind::Call { callee: "g".into(), args: vec![Operand::Copy(p(8))], hidden: vec![ArenaTarget::Fresh(2)], dest: p(12), target: Some(BlockId(1)), ret_borrows: if borrowed { vec![0] } else { vec![] }, vec_method: None, ret_origin: if borrowed { Default::default() } else { RetOrigin::Fresh } };
            let s = vec![StmtKind::RegionEnter(R0), create(2), root(ArenaTarget::Current, 2), create(7), root(ArenaTarget::Current, 7), alloc(8, ArenaTarget::Fresh(7))];
            let after = vec![create_aref(15, ArenaTarget::ObjectArena(Local(12))), StmtKind::Observe { obs: Local(3), object: Local(4), absent: Local(5), value: Operand::Copy(p(15)) }];
            state(&e, &mk(&e, vec![(s, t), (after, branch_absent_to(3, 2)), (vec![assign(8, 4), release(), SP, assign(0, 8)], TermKind::Return), (vec![SP], TermKind::Return)]))
        };
        // As the verifier stands, the claim is not honoured (#571).
        has(&run(false), "payload handle _8");
        // Synthetic premise, not a fact: from here the claim counts as proven (#576 has to prove it).
        let _proven = super::super::lease::AssumeFreshProven::new();
        assert_eq!(run(false), Vec::<String>::new());
        // No target is provable, so once the pin is released nothing protects the payload.
        has(&run(true), "payload handle _8");
    }

    #[test]
    fn a_root_registered_through_an_earlier_instance_owner_is_only_as_good_as_that_instances_own_root() {
        let e = env();
        let run = |old_rooted: bool| {
            let mut s = vec![StmtKind::RegionEnter(R0), create(2)];
            s.extend(old_rooted.then(|| root(ArenaTarget::Current, 2)));
            s.extend([alloc(12, ArenaTarget::Fresh(2)), create(2), create(7), root(ArenaTarget::ObjectArena(Local(12)), 7), alloc(8, ArenaTarget::Fresh(7)), SP, assign(0, 8)]);
            state(&e, &mk(&e, vec![(s, TermKind::Return)]))
        };
        // The earlier instance was never rooted: the new arena rooted by an object of it has no proven chain.
        has(&run(false), "strong root");
        // It was rooted by the (still open) region: that root persists, so the chain ends there. The proof comes from the
        // earlier instance's own root, never from the new instance's (which has none).
        assert_eq!(run(true), Vec::<String>::new());
    }

    #[test]
    fn an_alias_of_an_unproven_value_stays_unproven_whatever_arena_the_transfer_function_knows() {
        let e = env();
        // `_12` is a returned borrow of the never-assigned `_9`: its recorded arena is the rooted `_2` (the one the call was
        // given) but where it really lives is unproven. A plain copy `_13 = copy _12` records `_2` again and must not turn the
        // unknown into a known, protected arena.
        let t = TermKind::Call { callee: "g".into(), args: vec![Operand::Copy(p(9))], hidden: vec![ArenaTarget::Fresh(2)], dest: p(12), target: Some(BlockId(1)), ret_borrows: vec![0], vec_method: None, ret_origin: Default::default() };
        let b = mk(&e, vec![(vec![StmtKind::RegionEnter(R0), create(2), root(ArenaTarget::Current, 2)], t), (vec![StmtKind::Assign(p(13), Rvalue::Use(Operand::Copy(p(12)))), SP, assign(0, 13)], TermKind::Return)]);
        has(&state(&e, &b), "SP: _13 has no proven protection path");
    }

    #[test]
    fn a_reference_returned_by_a_call_is_not_protected_by_the_arena_the_call_was_given() {
        let e = env();
        // #473: `_15` is an `ArenaRef` returned by a call that was handed the dynamic arena `_2`; it is observed and the pin released.
        // `g` has no summary, and a hidden arena says where the handle was materialised, not where its target lives.
        let run = |rooted: bool, borrowed: bool| {
            let t = TermKind::Call { callee: "g".into(), args: vec![], hidden: vec![ArenaTarget::Fresh(2)], dest: p(15), target: Some(BlockId(1)), ret_borrows: if borrowed { vec![0] } else { vec![] }, vec_method: None, ret_origin: Default::default() };
            let s = vec![StmtKind::RegionEnter(R0), create(2)].into_iter().chain(rooted.then(|| root(ArenaTarget::Current, 2))).collect::<Vec<_>>();
            let after = vec![StmtKind::Observe { obs: Local(3), object: Local(4), absent: Local(5), value: Operand::Copy(p(15)) }];
            state(&e, &mk(&e, vec![(s, t), (after, branch_absent_to(3, 2)), (vec![assign(8, 4), release(), SP, assign(0, 8)], TermKind::Return), (vec![SP], TermKind::Return)]))
        };
        for (rooted, borrowed) in [(true, false), (false, false), (true, true)] {
            has(&run(rooted, borrowed), "payload handle _8");
        }
    }

    #[test]
    fn a_reference_returned_by_a_call_without_a_summary_has_no_proven_target() {
        let e = env();
        // #473: `_15` is returned by `g(arg)` and `g` has no summary, so the result is judged by no argument and no hidden
        // arena: it is unproven whatever the argument is (the `Arg(i)` case is covered with real summaries in `lease.rs` and
        // `tests/executable_gate.rs`).
        let run = |arg: Option<Operand>, rooted: bool| {
            let args: Vec<Operand> = arg.into_iter().collect();
            let t = TermKind::Call { callee: "g".into(), args, hidden: vec![ArenaTarget::Current], dest: p(15), target: Some(BlockId(1)), ret_borrows: vec![], vec_method: None, ret_origin: Default::default() };
            let s = vec![StmtKind::RegionEnter(R0), create(2)].into_iter().chain(rooted.then(|| root(ArenaTarget::Current, 2))).chain([create_aref(16, ArenaTarget::Fresh(2))]).collect::<Vec<_>>();
            let after = vec![StmtKind::Observe { obs: Local(3), object: Local(4), absent: Local(5), value: Operand::Copy(p(15)) }];
            state(&e, &mk(&e, vec![(s, t), (after, branch_absent_to(3, 2)), (vec![assign(8, 4), release(), SP, assign(0, 8)], TermKind::Return), (vec![SP], TermKind::Return)]))
        };
        has(&run(None, false), "payload handle _8");
        has(&run(Some(Operand::Copy(p(16))), true), "payload handle _8");
        has(&run(Some(Operand::Copy(p(16))), false), "payload handle _8");
        has(&run(Some(Operand::Copy(p(12))), true), "payload handle _8");
    }

    /// `_15 = g(arg)` then observe `_15`, release, poll, read the payload; `setup` runs first (after `RegionEnter`).
    fn call_then_observe(e: &Env, setup: Vec<StmtKind>, arg: Option<Operand>, scalar_class: bool) -> Vec<String> {
        let args: Vec<Operand> = arg.into_iter().collect();
        let t = TermKind::Call { callee: "g".into(), args, hidden: vec![ArenaTarget::Current], dest: p(15), target: Some(BlockId(1)), ret_borrows: vec![], vec_method: None, ret_origin: Default::default() };
        let s = std::iter::once(StmtKind::RegionEnter(R0)).chain(setup).collect::<Vec<_>>();
        let after = vec![StmtKind::Observe { obs: Local(3), object: Local(4), absent: Local(5), value: Operand::Copy(p(15)) }];
        let mut b = mk(e, vec![(s, t), (after, branch_absent_to(3, 2)), (vec![assign(8, 4), release(), SP, assign(0, 8)], TermKind::Return), (vec![SP], TermKind::Return)]);
        with_point_field(&mut b, if scalar_class { e.int } else { e.aref });
        state(e, &b)
    }

    #[test]
    fn a_reference_forwarded_into_its_own_local_through_an_unsummarised_call_is_unproven() {
        let e = env();
        // #473: `_15 = g(move _15)` with no summary for `g`: the argument's pre-call target does not carry over.
        let run = |rooted: bool| {
            let setup = [create(2)].into_iter().chain(rooted.then(|| root(ArenaTarget::Current, 2))).chain([create_aref(15, ArenaTarget::Fresh(2))]).collect();
            call_then_observe(&e, setup, Some(Operand::Move(p(15))), false)
        };
        has(&run(true), "payload handle _8");
        has(&run(false), "payload handle _8");
        // An earlier instance of the arena inherits no root of the new one.
        let setup = vec![create(2), root(ArenaTarget::Current, 2), create_aref(15, ArenaTarget::Fresh(2)), create(2)];
        has(&call_then_observe(&e, setup, Some(Operand::Move(p(15))), false), "payload handle _8");
    }

    #[test]
    fn a_handle_free_object_argument_does_not_prove_an_unsummarised_call_result() {
        let e = env();
        let obj = |arena: ArenaTarget| vec![StmtKind::Alloc { dst: p(12), kind: AllocKind::Object { class: "Point".into() }, arena }, StmtKind::Assign(field0(12), Rvalue::Use(Operand::Const(Const::Int(1))))];
        let run = |setup: Vec<StmtKind>| call_then_observe(&e, setup, Some(Operand::Copy(p(12))), true);
        // #473: the object holds no reference, but `g` has no summary: its result is unproven wherever the object lives.
        has(&run(obj(ArenaTarget::Current)), "payload handle _8");
        let dynamic = |rooted: bool, recreate: bool| {
            let mut v = vec![create(2)];
            v.extend(rooted.then(|| root(ArenaTarget::Current, 2)));
            v.extend(obj(ArenaTarget::Fresh(2)));
            v.extend(recreate.then(|| create(2)));
            v
        };
        has(&run(dynamic(true, false)), "payload handle _8");
        has(&run(dynamic(false, false)), "payload handle _8");
        has(&run(dynamic(true, true)), "payload handle _8");
    }

    #[test]
    fn a_hidden_arena_the_body_cannot_identify_is_not_assumed_protected() {
        let e = env();
        // `_12 = g()` is handed the arena of the object `_12` itself, which the call result then overwrites.
        let run = |setup: Vec<StmtKind>| {
            let t = TermKind::Call { callee: "g".into(), args: vec![], hidden: vec![ArenaTarget::ObjectArena(Local(12))], dest: p(12), target: Some(BlockId(1)), ret_borrows: vec![], vec_method: None, ret_origin: Default::default() };
            let s = std::iter::once(StmtKind::RegionEnter(R0)).chain(setup).collect::<Vec<_>>();
            state(&e, &mk(&e, vec![(s, t), (vec![SP], TermKind::Return)]))
        };
        let obj = |arena: ArenaTarget| StmtKind::Alloc { dst: p(12), kind: AllocKind::Object { class: "Point".into() }, arena };
        // Never allocated here: the arena has no provable identity.
        has(&run(vec![]), "identity is not provable");
        // Allocated in a rooted dynamic arena: identified and protected. Unrooted: rejected.
        assert_eq!(run(vec![create(2), root(ArenaTarget::Current, 2), obj(ArenaTarget::Fresh(2))]), Vec::<String>::new());
        has(&run(vec![create(2), obj(ArenaTarget::Fresh(2))]), "strong root");
    }

    // --- one pre-call state for the call transfer (#390, synthetic executable-MIR contract tests: the builder hands a call
    // `ObjectArena`/`Home` of an object it also overwrites only for a few container methods, never two dynamic operands) ---

    /// `_12` is a fully initialised object. `hidden` is handed to a call whose result overwrites `_12`; `middle` runs after it
    /// (the expiry of a root); a poll then reads `_12` through its field.
    fn overwrite(e: &Env, setup: Vec<StmtKind>, hidden: Vec<ArenaTarget>, middle: Vec<StmtKind>) -> Vec<String> {
        let t = TermKind::Call { callee: "g".into(), args: vec![], hidden, dest: p(12), target: Some(BlockId(1)), ret_borrows: vec![], vec_method: None, ret_origin: Default::default() };
        let s = std::iter::once(StmtKind::RegionEnter(R0)).chain(setup).collect::<Vec<_>>();
        let after = middle.into_iter().chain([SP, StmtKind::Assign(p(0), Rvalue::Use(Operand::Copy(field0(12))))]).collect();
        let mut b = mk(e, vec![(s, t), (after, TermKind::Return)]);
        b.regions.push(RegionInfo { parent: Some(R0), site: RegionSite::Block, arena: 1 });
        with_point_field(&mut b, e.int);
        state(e, &b)
    }

    fn object_in(arena: ArenaTarget) -> Vec<StmtKind> {
        vec![StmtKind::Alloc { dst: p(12), kind: AllocKind::Object { class: "Point".into() }, arena }, StmtKind::Assign(field0(12), Rvalue::Use(Operand::Const(Const::Int(1))))]
    }

    #[test]
    fn a_result_written_over_its_own_object_arena_operand_keeps_that_arenas_proof() {
        let e = env();
        // `_2` is rooted by `r1`, `_7` by the open region. The object lives in `_2` and the call is given only that arena.
        let run = |home: bool, expire: bool| {
            let setup = [create(2), create(7), root(ArenaTarget::Current, 7), StmtKind::RegionEnter(R1), root(ArenaTarget::Region(R1), 2)].into_iter().chain(object_in(ArenaTarget::Fresh(2))).collect();
            let op = if home { ArenaTarget::Home(Local(12)) } else { ArenaTarget::ObjectArena(Local(12)) };
            overwrite(&e, setup, vec![op], expire.then_some(StmtKind::RegionExit(R1)).into_iter().collect())
        };
        for home in [false, true] {
            assert_eq!(run(home, false), Vec::<String>::new());
            has(&run(home, true), "strong root");
        }
    }

    #[test]
    fn a_result_of_several_hidden_arenas_needs_every_one_of_them_protected() {
        let e = env();
        // `_7` is created fresh for the call (second operand = the object's own arena `_2`): the result may live in either.
        // Only `_7` stays rooted when `r1` ends; the result must not be accepted under `_7`'s root.
        let run = |expire: bool, second_object: bool| {
            let (first, second) = (ArenaTarget::Fresh(7), ArenaTarget::ObjectArena(Local(12)));
            let hidden = if second_object { vec![first, second] } else { vec![second, first] };
            let setup = [create(2), create(7), root(ArenaTarget::Current, 7), StmtKind::RegionEnter(R1), root(ArenaTarget::Region(R1), 2)].into_iter().chain(object_in(ArenaTarget::Fresh(2))).collect();
            overwrite(&e, setup, hidden, expire.then_some(StmtKind::RegionExit(R1)).into_iter().collect())
        };
        for second_object in [true, false] {
            assert_eq!(run(false, second_object), Vec::<String>::new());
            has(&run(true, second_object), "strong root");
        }
    }

    /// Two incoming paths put `_12` in `_2` or in `_7`; the call is handed `ObjectArena(_12)` and overwrites `_12`.
    fn joined(e: &Env, root2: bool, root7: bool, other: Vec<StmtKind>, middle: Vec<StmtKind>) -> Vec<String> {
        joined_with(e, vec![], root2, root7, other, middle)
    }

    fn joined_with(e: &Env, first: Vec<ArenaTarget>, root2: bool, root7: bool, other: Vec<StmtKind>, middle: Vec<StmtKind>) -> Vec<String> {
        let hidden = first.into_iter().chain([ArenaTarget::ObjectArena(Local(12))]).collect();
        let t = TermKind::Call { callee: "g".into(), args: vec![], hidden, dest: p(12), target: Some(BlockId(4)), ret_borrows: vec![], vec_method: None, ret_origin: Default::default() };
        let head = [StmtKind::RegionEnter(R0), create(2), create(7), StmtKind::RegionEnter(R1)].into_iter().chain(root2.then(|| root(ArenaTarget::Region(R1), 2))).chain(root7.then(|| root(ArenaTarget::Current, 7))).collect();
        let after = middle.into_iter().chain([SP, StmtKind::Assign(p(0), Rvalue::Use(Operand::Copy(field0(12))))]).collect();
        let mut b = mk(e, vec![(head, branch(1, 2)), (object_in(ArenaTarget::Fresh(2)), go(3)), (other, go(3)), (vec![], t), (after, TermKind::Return)]);
        b.regions.push(RegionInfo { parent: Some(R0), site: RegionSite::Block, arena: 1 });
        with_point_field(&mut b, e.int);
        state(e, &b)
    }

    #[test]
    fn an_arena_with_no_unique_identity_is_protected_when_every_arena_it_may_name_is() {
        let e = env();
        let in7 = || object_in(ArenaTarget::Fresh(7));
        // Both arenas rooted: accepted, with or without the result being used later.
        assert_eq!(joined(&e, true, true, in7(), vec![]), Vec::<String>::new());
        // One of them unrooted: rejected at the call.
        has(&joined(&e, true, false, in7(), vec![]), "not every arena it may name is protected");
        has(&joined(&e, false, true, in7(), vec![]), "not every arena it may name is protected");
        // One alternative genuinely unknown (`_12` copied from the never-written `_13`): rejected.
        has(&joined(&e, true, true, vec![assign(12, 13)], vec![]), "not every arena it may name is protected");
        // An earlier instance of `_7` (recreated after `_12` was allocated in it) is no alternative the new root protects.
        has(&joined(&e, true, true, [create(7)].into_iter().chain(in7()).chain([create(7), root(ArenaTarget::Current, 7)]).collect(), vec![]), "not every arena it may name is protected");
    }

    #[test]
    fn a_result_from_one_of_several_possible_arenas_is_unprotected_once_either_root_ends() {
        let e = env();
        let in7 = || object_in(ArenaTarget::Fresh(7));
        // The call result is handed back over `_12`: it may live in `_2` (rooted by `r1`) or in `_7` (rooted by the region).
        assert_eq!(joined(&e, true, true, in7(), vec![]), Vec::<String>::new());
        has(&joined(&e, true, true, in7(), vec![StmtKind::RegionExit(R1)]), "strong root");
        // A second, exactly identified operand (the open region) must not stand in for the unresolved one.
        let lex = || vec![ArenaTarget::Current];
        assert_eq!(joined_with(&e, lex(), true, true, in7(), vec![]), Vec::<String>::new());
        has(&joined_with(&e, lex(), true, true, in7(), vec![StmtKind::RegionExit(R1)]), "strong root");
    }

    // --- a call result inherits protection only from what its lifetime depends on (#390) ---

    /// `_4` (an observed payload, target unknown, pinned by `_3`) is passed to a call that writes `_8` (text) or, for `obj`,
    /// `_12` (an object read through its field). `shape`: `0` one rooted result arena `_7`; `1` two (`_7` and `_2`, joined
    /// into `ObjectArena(_12)`). The root of `_7` ends with `r1` when `expire`; `borrow` marks the result as borrowed from
    /// the argument; `release` drops the pin before the poll.
    fn pinned_arg(e: &Env, shape: u8, expire: bool, borrow: bool, release: bool) -> Vec<String> {
        pinned_call(e, shape, expire, borrow, release, false)
    }

    /// `closure`: the call goes through the closure value `_17` (a `func`-typed local that captured nothing).
    fn pinned_call(e: &Env, shape: u8, expire: bool, borrow: bool, release: bool, closure: bool) -> Vec<String> {
        let dest = if shape == 0 { 8 } else { 12 };
        let hidden = if shape == 0 { ArenaTarget::Fresh(7) } else { ArenaTarget::ObjectArena(Local(12)) };
        let call = if closure {
            TermKind::CallClosure { callee: Operand::Copy(p(17)), args: vec![Operand::Copy(p(4))], hidden: vec![hidden], dest: p(dest), target: Some(BlockId(3)) }
        } else {
            TermKind::Call { callee: "g".into(), args: vec![Operand::Copy(p(4))], hidden: vec![hidden], dest: p(dest), target: Some(BlockId(3)), ret_borrows: if borrow { vec![0] } else { vec![] }, vec_method: None, ret_origin: RetOrigin::Fresh }
        };
        let mut head = vec![StmtKind::RegionEnter(R0), create(7), StmtKind::RegionEnter(R1), root(ArenaTarget::Region(R1), 7)];
        head.extend(closure.then(|| StmtKind::Assign(p(17), Rvalue::Closure { function: "k".into(), captures: vec![], modes: vec![], owned_refs: vec![], arena: ArenaTarget::Current })));
        if shape == 1 {
            head.extend([create(2), root(ArenaTarget::Current, 2)]);
        }
        head.push(observe());
        let mut after: Vec<StmtKind> = expire.then_some(StmtKind::RegionExit(R1)).into_iter().collect();
        after.extend(release.then_some(StmtKind::ObservationRelease(Local(3))));
        after.push(SP);
        after.push(StmtKind::Assign(p(0), Rvalue::Use(Operand::Copy(if shape == 0 { p(8) } else { field0(12) }))));
        let after = (after, TermKind::Return);
        let blocks = if shape == 0 {
            vec![(head, branch_absent()), (vec![], call), (vec![SP], TermKind::Return), after]
        } else {
            let to_call = |stmts| (stmts, go(6));
            vec![
                (head, branch_absent()),
                (vec![StmtKind::Assign(p(0), Rvalue::Use(Operand::Const(Const::Int(0))))], TermKind::Switch { value: Operand::Copy(p(0)), cases: vec![(1, BlockId(4))], otherwise: BlockId(5) }),
                (vec![SP], TermKind::Return),
                after,
                to_call(object_in(ArenaTarget::Fresh(2))),
                to_call(object_in(ArenaTarget::Fresh(7))),
                (vec![], call),
            ]
        };
        let mut b = mk(e, blocks);
        b.regions.push(RegionInfo { parent: Some(R0), site: RegionSite::Block, arena: 1 });
        with_point_field(&mut b, e.int);
        state(e, &b)
    }

    #[test]
    fn an_independent_result_does_not_inherit_an_unrelated_arguments_observation_pin() {
        let e = env();
        // As the verifier stands, the claim is not honoured (#571).
        for shape in [0, 1] {
            for release in [false, true] {
                has(&pinned_arg(&e, shape, false, false, release), "no proven protection path");
            }
        }
        // Synthetic premise, not a fact: from here the claim counts as proven (#576 has to prove it).
        let _proven = super::super::lease::AssumeFreshProven::new();
        for shape in [0, 1] {
            // Controls: the result arenas are rooted: accepted, with the pin held or not.
            assert_eq!(pinned_arg(&e, shape, false, false, false), Vec::<String>::new(), "shape {shape}");
            assert_eq!(pinned_arg(&e, shape, false, false, true), Vec::<String>::new(), "shape {shape} released");
            // The result arena's root ends while the argument's pin is still held: the result is unprotected.
            let msgs = pinned_arg(&e, shape, true, false, false);
            has(&msgs, "that has no protected strong root");
            assert!(!msgs.iter().any(|m| m.contains("observation")), "{msgs:?}");
        }
    }

    #[test]
    fn a_borrowed_result_depends_on_its_argument() {
        let e = env();
        // `ret_borrows`: the result points into the argument, whose provenance here (an observed payload of unknown target)
        // cannot be combined with the result arena's: it stays unproven, with the pin held or released.
        for release in [false, true] {
            has(&pinned_arg(&e, 0, false, true, release), "no proven protection path");
        }
    }

    #[test]
    fn a_closure_call_result_is_never_assumed_independent_of_its_arguments() {
        let e = env();
        // Nothing proves what a closure body returns, so its result keeps every argument's provenance (here an observed
        // payload of unknown target): rejected whether or not the pin is held and whether or not the result arena is rooted.
        for (expire, release) in [(false, false), (true, false), (false, true)] {
            let msgs = pinned_call(&e, 0, expire, false, release, true);
            assert!(msgs.iter().any(|m| m.contains("_8") && !m.contains("_17")), "expire={expire} release={release}: {msgs:?}");
        }
    }

    /// `_2` holds the closure's captured payload `_8`, `_7` the argument `_9`; the closure `_17` captures `_8` and is called
    /// with `_9`, its result written to `_10`.
    fn closure_call(e: &Env, env_rooted: bool, arg_rooted: bool) -> Vec<String> {
        let mut s = vec![StmtKind::RegionEnter(R0), create(2), create(7)];
        s.extend(env_rooted.then(|| root(ArenaTarget::Current, 2)));
        s.extend(arg_rooted.then(|| root(ArenaTarget::Current, 7)));
        s.extend([alloc(8, ArenaTarget::Fresh(2)), alloc(9, ArenaTarget::Fresh(7))]);
        s.push(StmtKind::Assign(p(17), Rvalue::Closure { function: "k".into(), captures: vec![Operand::Copy(p(8))], modes: vec![crate::hir::CaptureMode::ByValue], owned_refs: vec![false], arena: ArenaTarget::Current }));
        let t = TermKind::CallClosure { callee: Operand::Copy(p(17)), args: vec![Operand::Copy(p(9))], hidden: vec![ArenaTarget::Current], dest: p(10), target: Some(BlockId(1)) };
        state(e, &mk(e, vec![(s, t), (vec![SP, assign(0, 10)], TermKind::Return)]))
    }

    #[test]
    fn a_closure_call_needs_its_environment_and_its_argument_protected_and_its_result_depends_on_both() {
        let e = env();
        assert_eq!(closure_call(&e, true, true), Vec::<String>::new());
        // Unprotected environment, protected argument: the call itself reads the closure, and the result inherits it.
        let env_bad = closure_call(&e, false, true);
        has(&env_bad, "SP: _17 points into dynamic arena _2");
        has(&env_bad, "SP: _10 points into dynamic arena _2");
        assert!(!env_bad.iter().any(|m| m.contains("_9")), "{env_bad:?}");
        // Protected environment, unprotected argument.
        let arg_bad = closure_call(&e, true, false);
        has(&arg_bad, "SP: _9 points into dynamic arena _7");
        has(&arg_bad, "SP: _10 points into dynamic arena _7");
        assert!(!arg_bad.iter().any(|m| m.contains("_17")), "{arg_bad:?}");
    }

    // --- the call-result contract (`RetOrigin`): fresh versus forwarded results (#390) ---
    //
    // Source programs cannot reach most of these shapes: the builder lets a callee hand back an argument only through
    // `return move param`, which the planner records as `RetOrigin::Unknown` (`tests/result_origin.rs`), and the call hides
    // behind the planner's promotion of anything it forwards. These are executable-MIR contract tests: whatever MIR reaches
    // the verifier, a result is only ever judged independent of its arguments when its `ret_origin` says `Fresh`.

    /// `_8` (the argument payload) lives in `_2`, rooted by `r1`; the call is handed `_7`, rooted by the open region (by `r1`
    /// when `result_in_r1`). `g(_8)` writes `_9` (or `_8` when `overlap`), then `expire` ends `r1`, a poll runs and the
    /// result is read. `recreate` makes the argument an object of an earlier instance of `_2`. `chain`: `_9` is forwarded
    /// once more by a second call into `_10`.
    #[allow(clippy::too_many_arguments)]
    fn forward(e: &Env, origin: RetOrigin, expire: bool, overlap: bool, recreate: bool, result_in_r1: bool, chain: bool) -> Vec<String> {
        let first_dest = if overlap { 8 } else { 9 };
        let mut s = vec![StmtKind::RegionEnter(R0), create(2), create(7), StmtKind::RegionEnter(R1), root(ArenaTarget::Region(R1), 2)];
        s.push(root(if result_in_r1 { ArenaTarget::Region(R1) } else { ArenaTarget::Current }, 7));
        s.push(alloc(8, ArenaTarget::Fresh(2)));
        if recreate {
            s.extend([create(2), root(ArenaTarget::Region(R1), 2)]);
        }
        let g = |arg: u32, dest: u32, target: u32| TermKind::Call { callee: "g".into(), args: vec![Operand::Move(p(arg))], hidden: vec![ArenaTarget::Fresh(7)], dest: p(dest), target: Some(BlockId(target)), ret_borrows: vec![], vec_method: None, ret_origin: origin };
        let last = if chain { 10 } else { first_dest };
        let mut after: Vec<StmtKind> = expire.then_some(StmtKind::RegionExit(R1)).into_iter().collect();
        after.extend([SP, assign(0, last)]);
        let blocks = if chain {
            vec![(s, g(8, 9, 1)), (vec![], g(9, 10, 2)), (after, TermKind::Return)]
        } else {
            vec![(s, g(8, first_dest, 1)), (after, TermKind::Return)]
        };
        let mut b = mk(e, blocks);
        b.regions.push(RegionInfo { parent: Some(R0), site: RegionSite::Block, arena: 1 });
        state(e, &b)
    }

    #[test]
    fn a_forwarded_argument_is_judged_by_the_argument_not_by_the_result_arena() {
        let e = env();
        // As the verifier stands, the claim is not honoured (#571).
        for (overlap, expire) in [(false, false), (false, true), (true, false), (true, true)] {
            let judged = |origin| forward(&e, origin, expire, overlap, false, false, false);
            assert_eq!(judged(RetOrigin::Fresh), judged(RetOrigin::Unknown), "overlap={overlap} expire={expire}");
        }
        // Synthetic premise, not a fact: from here the claim counts as proven (#576 has to prove it).
        let _proven = super::super::lease::AssumeFreshProven::new();
        for overlap in [false, true] {
            let unknown = |expire| forward(&e, RetOrigin::Unknown, expire, overlap, false, false, false);
            // The argument's root is valid: accepted. It expires while the result arena `_7` stays rooted: rejected, because
            // the result *is* the argument (`return move param`); the pre-call provenance survives `_8 = g(move _8)`.
            assert_eq!(unknown(false), Vec::<String>::new(), "overlap={overlap}");
            has(&unknown(true), "points into dynamic arena _2 that has no protected strong root");
            // A callee that builds its own result is protected by the arena it was handed alone.
            let fresh = |expire| forward(&e, RetOrigin::Fresh, expire, overlap, false, false, false);
            assert_eq!(fresh(false), Vec::<String>::new());
            assert_eq!(fresh(true), Vec::<String>::new(), "overlap={overlap}");
        }
    }

    #[test]
    fn a_fresh_result_is_unprotected_once_its_own_arena_root_expires() {
        let e = env();
        for origin in [RetOrigin::Fresh, RetOrigin::Unknown] {
            let msgs = forward(&e, origin, true, false, false, true, false);
            has(&msgs, "_9 points into dynamic arena _7 that has no protected strong root");
        }
    }

    #[test]
    fn a_forwarded_argument_from_an_earlier_instance_never_gets_the_current_roots() {
        let e = env();
        // As the verifier stands, the claim is not honoured (#571).
        assert_eq!(forward(&e, RetOrigin::Fresh, false, false, true, false, false), forward(&e, RetOrigin::Unknown, false, false, true, false, false));
        // Synthetic premise, not a fact: from here the claim counts as proven (#576 has to prove it).
        let _proven = super::super::lease::AssumeFreshProven::new();
        // `_8` was allocated in `_2` before it was created (and rooted) again: only a result that does not depend on it is fine.
        has(&forward(&e, RetOrigin::Unknown, false, false, true, false, false), "earlier instance");
        // A fresh result does not excuse the argument: it must still be protected *during* the call, and it is not; the result
        // itself carries no finding of its own.
        let fresh = forward(&e, RetOrigin::Fresh, false, false, true, false, false);
        has(&fresh, "SP: _8 points into dynamic arena _2 that belongs to an earlier instance of the arena and has no strong root at the call");
        assert!(!fresh.iter().any(|m| m.contains("_9")), "{fresh:?}");
    }

    #[test]
    fn a_result_forwarded_through_a_second_call_keeps_the_original_payloads_protection() {
        let e = env();
        // As the verifier stands, the claim is not honoured (#571).
        for expire in [false, true] {
            let judged = |origin| forward(&e, origin, expire, false, false, false, true);
            assert_eq!(judged(RetOrigin::Fresh), judged(RetOrigin::Unknown), "expire={expire}");
        }
        // Synthetic premise, not a fact: from here the claim counts as proven (#576 has to prove it).
        let _proven = super::super::lease::AssumeFreshProven::new();
        assert_eq!(forward(&e, RetOrigin::Unknown, false, false, false, false, true), Vec::<String>::new());
        has(&forward(&e, RetOrigin::Unknown, true, false, false, false, true), "_10 points into dynamic arena _2");
        // Two fresh calls: the second one's argument is the first result, which a fresh callee does not retain.
        assert_eq!(forward(&e, RetOrigin::Fresh, true, false, false, false, true), Vec::<String>::new());
    }

    #[test]
    fn a_pin_of_an_observation_with_an_unknown_target_does_not_protect_a_call_result() {
        let e = env();
        // The observation's target is unknown here (`_1` is never assigned), so its pin says nothing about where the result
        // lives. With a root for the result arena: accepted; without: rejected, pin held or not.
        let run = |rooted: bool| {
            let mut s = vec![StmtKind::RegionEnter(R0), create(7)];
            s.extend(rooted.then(|| root(ArenaTarget::Current, 7)));
            s.push(observe());
            let call = TermKind::Call { callee: "g".into(), args: vec![Operand::Copy(p(4))], hidden: vec![ArenaTarget::Fresh(7)], dest: p(8), target: Some(BlockId(3)), ret_borrows: vec![], vec_method: None, ret_origin: RetOrigin::Fresh };
            state(&e, &mk(&e, vec![(s, branch_absent()), (vec![], call), (vec![SP], TermKind::Return), (vec![SP, assign(0, 8)], TermKind::Return)]))
        };
        // As the verifier stands, the claim is not honoured (#571).
        has(&run(true), "_8 has no proven protection path");
        assert!(!run(false).is_empty());
        // Synthetic premise, not a fact: from here the claim counts as proven (#576 has to prove it).
        let _proven = super::super::lease::AssumeFreshProven::new();
        assert_eq!(run(true), Vec::<String>::new());
        has(&run(false), "_8 points into dynamic arena _7 that has no protected strong root");
    }

    // --- owner facts and provenance stay consistent after a call whose result may be a forwarded object (#390) ---
    //
    // Reachability: the builder emits `RetOrigin::Unknown` for `return move param`, so a class object allocated in one
    // dynamic arena can come back from a call that was handed another (`tests/result_origin.rs`); what the verifier does
    // with the result afterwards is exercised here as executable-MIR contract tests with the real class `Point` (`_12`,
    // `_13`, `_18`), initialised fields and a poll after the argument's own root ended.

    /// `_12` is a `Point` in `_2` (rooted by `r1`); `g(move _12)` is handed `_7` (rooted by the open region, or by `r1` when
    /// `b_in_r1`) and returns `_13` with `origin`. `use_it` consumes `_13` after `r1` ended and a poll ran.
    fn forwarded(e: &Env, origin: RetOrigin, expire: bool, use_it: &str) -> Vec<String> {
        forwarded_in(e, origin, expire, use_it, ArenaTarget::Fresh(7), false)
    }

    /// `sink`: the arena the call is handed (`Current` = lexical). `recreate`: `_2` is created and rooted again after `_12`
    /// was allocated in it, so `_12` belongs to an earlier instance.
    fn forwarded_in(e: &Env, origin: RetOrigin, expire: bool, use_it: &str, sink: ArenaTarget, recreate: bool) -> Vec<String> {
        let mut s = vec![StmtKind::RegionEnter(R0), create(2), create(7), StmtKind::RegionEnter(R1), root(ArenaTarget::Region(R1), 2), root(ArenaTarget::Current, 7)];
        s.extend(object_in(ArenaTarget::Fresh(2)));
        if recreate {
            s.extend([create(2), root(ArenaTarget::Region(R1), 2)]);
        }
        let call = |args: Vec<Operand>, dest: u32, target: u32| TermKind::Call { callee: "g".into(), args, hidden: vec![sink.clone()], dest: p(dest), target: Some(BlockId(target)), ret_borrows: vec![], vec_method: None, ret_origin: origin };
        let mut after: Vec<StmtKind> = expire.then_some(StmtKind::RegionExit(R1)).into_iter().collect();
        let mut blocks_tail = vec![];
        match use_it {
            "direct" => after.extend([SP, StmtKind::Assign(p(0), Rvalue::Use(Operand::Copy(field0(13))))]),
            "copy" => after.extend([assign(18, 13), SP, StmtKind::Assign(p(0), Rvalue::Use(Operand::Copy(field0(18))))]),
            "move" => after.extend([StmtKind::Assign(p(18), Rvalue::Use(Operand::Move(p(13)))), SP, StmtKind::Assign(p(0), Rvalue::Use(Operand::Copy(field0(18))))]),
            "second_call" => {
                blocks_tail.push((vec![SP, StmtKind::Assign(p(0), Rvalue::Use(Operand::Copy(field0(18))))], TermKind::Return));
            }
            // The forwarded object's own arena (`ObjectArena`, `Home`) handed to a later call, and a borrow of it.
            "object_arena" | "home" => {
                let hidden = if use_it == "home" { ArenaTarget::Home(Local(13)) } else { ArenaTarget::ObjectArena(Local(13)) };
                let t = TermKind::Call { callee: "h".into(), args: vec![], hidden: vec![hidden], dest: p(18), target: Some(BlockId(2)), ret_borrows: vec![], vec_method: None, ret_origin: RetOrigin::Fresh };
                blocks_tail.push((after, t));
                blocks_tail.push((vec![SP, StmtKind::Assign(p(0), Rvalue::Use(Operand::Copy(field0(18))))], TermKind::Return));
                after = vec![];
            }
            // An allocation made in the forwarded object's own arena lives where the object does.
            "alloc_in_object_arena" => after.extend(object_in(ArenaTarget::ObjectArena(Local(13))).into_iter().map(|k| match k { StmtKind::Alloc { kind, arena, .. } => StmtKind::Alloc { dst: p(18), kind, arena }, StmtKind::Assign(_, r) => StmtKind::Assign(field0(18), r), o => o }).chain([SP, StmtKind::Assign(p(0), Rvalue::Use(Operand::Copy(field0(18))))])),
            "borrow" => after.extend([StmtKind::Assign(p(18), Rvalue::Use(Operand::Reborrow(p(13)))), SP, StmtKind::Assign(p(0), Rvalue::Use(Operand::Copy(field0(18))))]),
            _ => unreachable!(),
        }
        let mut blocks = vec![(s, call(vec![Operand::Move(p(12))], 13, 1))];
        if matches!(use_it, "object_arena" | "home") {
            blocks.extend(blocks_tail);
        } else if use_it == "second_call" {
            blocks.push((after, call(vec![Operand::Move(p(13))], 18, 2)));
            blocks.extend(blocks_tail);
        } else {
            blocks.push((after, TermKind::Return));
        }
        let mut b = mk(e, blocks);
        b.regions.push(RegionInfo { parent: Some(R0), site: RegionSite::Block, arena: 1 });
        with_point_field(&mut b, e.int);
        state(e, &b)
    }

    #[test]
    fn a_forwarded_class_result_keeps_the_protection_of_the_arena_it_really_lives_in() {
        let e = env();
        for use_it in ["direct", "copy", "move", "borrow", "second_call", "object_arena", "home"] {
            // Positive control: the forwarded payload's own root is still held.
            assert_eq!(forwarded(&e, RetOrigin::Unknown, false, use_it), Vec::<String>::new(), "{use_it}");
            // The argument's arena `_2` lost its root while the result arena `_7` is still rooted: the result is `_12`.
            let msgs = forwarded(&e, RetOrigin::Unknown, true, use_it);
            assert!(msgs.iter().any(|m| m.contains("dynamic arena _2")), "{use_it}: {msgs:?}");
        }
    }

    #[test]
    fn a_forwarded_class_result_is_judged_by_its_payload_whatever_sink_or_instance() {
        let e = env();
        // As the verifier stands, the claim is not honoured (#571).
        for use_it in ["direct", "copy"] {
            for expire in [false, true] {
                assert_eq!(forwarded(&e, RetOrigin::Fresh, expire, use_it), forwarded(&e, RetOrigin::Unknown, expire, use_it), "{use_it}");
            }
        }
        // Synthetic premise, not a fact: from here the claim counts as proven (#576 has to prove it).
        let _proven = super::super::lease::AssumeFreshProven::new();
        for use_it in ["direct", "copy", "second_call", "alloc_in_object_arena"] {
            // A lexical result sink with a dynamic forwarded payload: the payload's arena still decides.
            let lex = |expire| forwarded_in(&e, RetOrigin::Unknown, expire, use_it, ArenaTarget::Current, false);
            assert_eq!(lex(false), Vec::<String>::new(), "{use_it}");
            assert!(lex(true).iter().any(|m| m.contains("dynamic arena _2")), "{use_it}: {:?}", lex(true));
            // An earlier instance of the payload's arena is never protected by the roots of the new one.
            let old = forwarded_in(&e, RetOrigin::Unknown, false, use_it, ArenaTarget::Fresh(7), true);
            assert!(old.iter().any(|m| m.contains("earlier instance")), "{use_it}: {old:?}");
        }
        // A result the planner proved fresh is protected by the arena it was handed, whatever the argument's arena does.
        for use_it in ["direct", "copy"] {
            assert_eq!(forwarded(&e, RetOrigin::Fresh, true, use_it), Vec::<String>::new(), "{use_it}");
        }
    }

    #[test]
    fn a_pin_on_the_result_arena_protects_the_observed_payload_but_not_a_call_result_in_the_same_arena() {
        let e = env();
        // Documented precision limit (sound): the observation really targets `_7` (`_15` is an `ArenaRef` into it), the root of
        // `_7` (owned by `r1`) ends after the call while the pin is still held, and the call allocated its result `_8` in `_7`.
        // The pin keeps the *observed payload* `_4` alive; the model has no proof that it keeps other payloads of the same
        // arena instance alive, so `_8` needs a root of its own (the call is handed the pinned payload `_4`, which a result must not
        // borrow the pin from).
        let run = |read: u32, expire: bool| {
            let s = vec![StmtKind::RegionEnter(R0), create(7), StmtKind::RegionEnter(R1), root(ArenaTarget::Region(R1), 7), create_aref(15, ArenaTarget::Fresh(7)), StmtKind::Observe { obs: Local(3), object: Local(4), absent: Local(5), value: Operand::Copy(p(15)) }];
            let call = TermKind::Call { callee: "g".into(), args: vec![Operand::Copy(p(4))], hidden: vec![ArenaTarget::Fresh(7)], dest: p(8), target: Some(BlockId(3)), ret_borrows: vec![], vec_method: None, ret_origin: RetOrigin::Fresh };
            let after: Vec<StmtKind> = expire.then_some(StmtKind::RegionExit(R1)).into_iter().chain([SP, assign(0, read)]).collect();
            let mut b = mk(&e, vec![(s, branch_absent()), (vec![], call), (vec![SP], TermKind::Return), (after, TermKind::Return)]);
            b.regions.push(RegionInfo { parent: Some(R0), site: RegionSite::Block, arena: 1 });
            state(&e, &b)
        };
        // Root held: both fine. Root ended, pin held: the observed payload is still protected, the call result is not.
        assert_eq!(run(4, false), Vec::<String>::new());
        assert_eq!(run(8, false), Vec::<String>::new());
        assert_eq!(run(4, true), Vec::<String>::new());
        has(&run(8, true), "_8 points into dynamic arena _7 that has no protected strong root");
    }

    #[test]
    fn a_root_registered_through_a_result_of_unknown_provenance_is_no_protection() {
        let e = env();
        // `_13 = g(_4)` (origin `Unknown`, handed the lexical arena); `_4` is an observed payload of unknown target, so `_13`
        // may live anywhere. The lexical result sink says where `g` was told to allocate, not which arena owns `_13`: a root
        // registered with `_13` as its owner must not be taken as owned by the lexical arena.
        let run = |owner: ArenaTarget, known: bool| {
            let mut s = vec![StmtKind::RegionEnter(R0), create(7)];
            if known {
                s.extend(object_in(ArenaTarget::Current).into_iter().map(|k| match k { StmtKind::Alloc { kind, arena, .. } => StmtKind::Alloc { dst: p(4), kind, arena }, o => o }));
            } else {
                s.push(observe());
            }
            let call = TermKind::Call { callee: "g".into(), args: vec![Operand::Copy(p(4))], hidden: vec![ArenaTarget::Current], dest: p(13), target: Some(BlockId(if known { 1 } else { 3 })), ret_borrows: vec![], vec_method: None, ret_origin: RetOrigin::Unknown };
            let after = vec![root(owner, 7), alloc(8, ArenaTarget::Fresh(7)), SP, assign(0, 8)];
            if known {
                state(&e, &mk(&e, vec![(s, call), (after, TermKind::Return)]))
            } else {
                state(&e, &mk(&e, vec![(s, branch_absent()), (vec![], call), (vec![SP], TermKind::Return), (after, TermKind::Return)]))
            }
        };
        // Unknown provenance: neither `Home` nor `ObjectArena` of the result proves the root.
        for owner in [ArenaTarget::ObjectArena(Local(13)), ArenaTarget::Home(Local(13))] {
            has(&run(owner, false), "_8 points into dynamic arena _7");
        }
    }

    #[test]
    fn a_reference_read_from_a_field_is_structural_only_for_an_arena_ref() {
        let e = env();
        // `_12` is a lexical object whose field holds a reference to the unrooted dynamic arena `_2`. The `ArenaRef` rule
        // (same arena or an ancestor of the holder) cannot apply to an adaptive `Ref`, which may point anywhere.
        let run = |weak_field: bool| {
            let setup = vec![create(2), alloc(12, ArenaTarget::Current), StmtKind::Ref(RefOp::Clone { dst: p(15), src: Operand::Copy(field0(12)) }), register_clone(15)];
            let mut b = observe_ref(&e, setup);
            if weak_field {
                b.locals[15].ty = e.weak;
                with_point_field(&mut b, e.weak);
            }
            state(&e, &b)
        };
        // Control: an `ArenaRef` field of a lexical holder lives in the holder's arena.
        assert_eq!(run(false), Vec::<String>::new());
        has(&run(true), "payload handle _8");
    }

    #[test]
    fn a_second_recreation_keeps_the_proof_of_the_original_instances_owner() {
        let e = env();
        let run = |extra: bool| {
            let mut s = vec![StmtKind::RegionEnter(R0), create(2), root(ArenaTarget::Current, 2), alloc(12, ArenaTarget::Fresh(2)), create(2)];
            s.extend(extra.then(|| create(2)));
            s.extend([create(7), root(ArenaTarget::ObjectArena(Local(12)), 7), alloc(8, ArenaTarget::Fresh(7)), SP, assign(0, 8)]);
            state(&e, &mk(&e, vec![(s, TermKind::Return)]))
        };
        // The original instance is rooted by the open region and owns the root of `_7`, whatever happens to the local after.
        assert_eq!(run(false), Vec::<String>::new());
        assert_eq!(run(true), Vec::<String>::new());
    }

    #[test]
    fn an_owner_with_one_unprotected_way_is_not_a_proven_link_in_a_root_chain() {
        let e = env();
        // `_12` lives in the rooted `_2` on one arm and in `_7` on the other. The new arena `_9` is rooted through it, so the
        // chain is only as good as its worst way.
        let run = |second_rooted: bool| {
            mk(
                &e,
                vec![
                    (vec![StmtKind::RegionEnter(R0), create(2), create(7), root(ArenaTarget::Current, 2)].into_iter().chain(second_rooted.then(|| root(ArenaTarget::Current, 7))).chain([create(9)]).collect(), branch(1, 2)),
                    (vec![alloc(12, ArenaTarget::Fresh(2))], go(3)),
                    (vec![alloc(12, ArenaTarget::Fresh(7))], go(3)),
                    (vec![root(ArenaTarget::ObjectArena(Local(12)), 9), alloc(8, ArenaTarget::Fresh(9)), SP, assign(0, 8)], TermKind::Return),
                ],
            )
        };
        has(&state(&e, &run(false)), "strong root");
        assert_eq!(state(&e, &run(true)), Vec::<String>::new());
    }

    #[test]
    fn an_observation_registered_in_the_arena_of_an_earlier_object_is_not_protected_by_the_new_roots() {
        let e = env();
        let run = |recreate: bool| {
            let mut pre = vec![create(2), root(ArenaTarget::Current, 2), alloc(12, ArenaTarget::Fresh(2))];
            if recreate {
                pre.extend([create(2), root(ArenaTarget::Current, 2)]);
            }
            let reg = StmtKind::ObservationRegister { arena: ArenaTarget::ObjectArena(Local(12)), obs: Local(3) };
            registered_in_dyn(&e, pre, vec![reg])
        };
        assert_eq!(state(&e, &run(false)), Vec::<String>::new());
        has(&state(&e, &run(true)), "payload handle _8");
    }

    #[test]
    fn handing_the_arena_of_an_earlier_object_to_a_call_is_rejected() {
        let e = env();
        let run = |recreate: bool| {
            let mut s = vec![StmtKind::RegionEnter(R0), create(2), root(ArenaTarget::Current, 2), alloc(12, ArenaTarget::Fresh(2))];
            if recreate {
                s.extend([create(2), root(ArenaTarget::Current, 2)]);
            }
            mk(&e, vec![(s, call_with(vec![], vec![ArenaTarget::ObjectArena(Local(12))], 1)), (vec![SP], TermKind::Return)])
        };
        assert_eq!(state(&e, &run(false)), Vec::<String>::new());
        has(&state(&e, &run(true)), "earlier instance");
    }

    #[test]
    fn object_arena_identity_survives_joins_and_loops() {
        let e = env();
        let observe_created = || vec![create_aref(15, ArenaTarget::ObjectArena(Local(12))), StmtKind::Observe { obs: Local(3), object: Local(4), absent: Local(5), value: Operand::Copy(p(15)) }];
        // One arm creates `_2` again, the other does not: after the join the object may belong to the earlier instance.
        let join = mk(
            &e,
            vec![
                (vec![StmtKind::RegionEnter(R0), create(2), root(ArenaTarget::Current, 2), alloc(12, ArenaTarget::Fresh(2))], branch(1, 2)),
                (vec![create(2), root(ArenaTarget::Current, 2)], go(3)),
                (vec![], go(3)),
                (observe_created(), branch_absent_to(5, 4)),
                (vec![assign(8, 4), release(), SP, assign(0, 8)], TermKind::Return),
                (vec![SP], TermKind::Return),
            ],
        );
        has(&state(&e, &join), "earlier instance");
        // A loop that re-creates the arena every iteration while the object from the previous iteration is still used.
        let looped = mk(
            &e,
            vec![
                (vec![StmtKind::RegionEnter(R0), create(2), root(ArenaTarget::Current, 2), alloc(12, ArenaTarget::Fresh(2))], go(1)),
                (vec![create(2), root(ArenaTarget::Current, 2)].into_iter().chain(observe_created()).collect(), branch_absent_to(3, 2)),
                (vec![assign(8, 4), release(), SP, assign(0, 8), alloc(12, ArenaTarget::Fresh(2))], go(1)),
                (vec![SP], TermKind::Return),
            ],
        );
        has(&state(&e, &looped), "earlier instance");
    }

    // --- adversarial counterexamples (#390 final audit): each must be rejected ---

    #[test]
    fn adversarial_a_root_owned_by_an_ended_region_no_longer_protects() {
        let e = env();
        let r1 = RegionId(1);
        let mut b = mk(&e, vec![(vec![StmtKind::RegionEnter(R0), create(2), StmtKind::RegionEnter(r1), root(ArenaTarget::Region(r1), 2), alloc(8, ArenaTarget::Fresh(2)), StmtKind::RegionExit(r1), SP, assign(0, 8)], TermKind::Return)]);
        b.regions.push(RegionInfo { parent: Some(R0), site: RegionSite::Block, arena: 1 });
        has(&state(&e, &b), "strong root");
    }

    #[test]
    fn adversarial_a_loop_carried_observation_cannot_protect_the_previous_iterations_payload() {
        let e = env();
        // `_8` starts as a valid, lexical value, so the first iteration is accepted. Every iteration observes into the same
        // slot `_3`, polls while the previous iteration's payload `_8` is live, and then replaces `_8` with the new payload.
        let looped = mk(
            &e,
            vec![
                (init().into_iter().chain([alloc(8, ArenaTarget::Current)]).collect(), go(1)),
                (vec![observe()], TermKind::Switch { value: Operand::Copy(p(5)), cases: vec![(1, BlockId(3))], otherwise: BlockId(2) }),
                (vec![SP, assign(0, 8), assign(8, 4)], go(1)),
                (vec![SP], TermKind::Return),
            ],
        );
        // The pin that protected `_8` belongs to the observation of the previous iteration; the new `Observe` revoked it.
        has(&state(&e, &looped), "SP: _8 has no proven protection path");
        // Control: the same body with the observation done once, before the loop. Nothing revokes the pin, `_8` keeps the
        // payload it was given from that single observation and is accepted, so the rejection above comes from the reuse.
        let once = mk(
            &e,
            vec![
                (init().into_iter().chain([alloc(8, ArenaTarget::Current), observe()]).collect(), TermKind::Switch { value: Operand::Copy(p(5)), cases: vec![(1, BlockId(3))], otherwise: BlockId(1) }),
                (vec![assign(8, 4)], go(2)),
                (vec![SP, assign(0, 8)], go(2)),
                (vec![SP], TermKind::Return),
            ],
        );
        assert_eq!(state(&e, &once), Vec::<String>::new());
    }

    #[test]
    fn adversarial_a_pointer_assigned_on_one_path_only_is_not_silently_safe() {
        let e = env();
        // `_8` is lexical on one arm and never assigned on the other, then used after the poll.
        let b = mk(&e, vec![(vec![StmtKind::RegionEnter(R0)], branch(1, 2)), (vec![alloc(8, ArenaTarget::Current)], go(3)), (vec![], go(3)), (vec![SP, assign(0, 8)], TermKind::Return)]);
        let msgs = state(&e, &b);
        has(&msgs, "no proven protection path");
    }

    #[test]
    fn adversarial_a_scoped_dynamic_arena_without_a_root_is_not_protected() {
        let e = env();
        let scoped = StmtKind::ArenaCreateDynamic { dst: Local(2), parent: ArenaTarget::Current, scoped: true };
        let b = mk(&e, vec![(vec![StmtKind::RegionEnter(R0), scoped, alloc(8, ArenaTarget::Fresh(2)), SP, assign(0, 8)], TermKind::Return)]);
        has(&state(&e, &b), "strong root");
    }

    #[test]
    fn adversarial_reassigning_the_copy_does_not_launder_the_original() {
        let e = env();
        // `_9` copies the unrooted `_8`, then is overwritten with a lexical pointer; the original `_8` is read after the poll.
        let b = mk(&e, vec![(vec![StmtKind::RegionEnter(R0), create(2), alloc(8, ArenaTarget::Fresh(2)), assign(9, 8), alloc(9, ArenaTarget::Current), SP, assign(0, 8)], TermKind::Return)]);
        has(&state(&e, &b), "strong root");
    }

    #[test]
    fn adversarial_a_call_argument_that_is_dropped_by_the_callee_is_still_protected_at_the_call() {
        let e = env();
        let t = TermKind::Call { callee: "g".into(), args: vec![Operand::Move(p(8))], hidden: vec![], dest: p(0), target: Some(BlockId(1)), ret_borrows: vec![], vec_method: None, ret_origin: Default::default() };
        let b = mk(&e, vec![(vec![StmtKind::RegionEnter(R0), create(2), alloc(8, ArenaTarget::Fresh(2)), StmtKind::Assign(p(8), Rvalue::Use(Operand::Copy(p(8))))], t), (vec![SP], TermKind::Return)]);
        has(&state(&e, &b), "at the call");
    }

    #[test]
    fn a_weak_handle_never_demands_a_live_target() {
        let e = env();
        // `_1` is an adaptive `Ref<i32>` whose target is unknown, live across a safepoint and a call: no SP finding.
        let mut s = init();
        s.push(SP);
        let b = mk(&e, vec![(s, call(1)), (vec![StmtKind::Assign(p(1), Rvalue::Use(Operand::Copy(p(1))))], TermKind::Return)]);
        assert_eq!(state(&e, &b), Vec::<String>::new());
    }

    #[test]
    fn an_object_is_complete_only_when_every_slot_is_written() {
        let e = env();
        let after = vec![assign(0, 6)];
        let with = |stores: Vec<StmtKind>, term: TermKind| {
            let mut s = vec![StmtKind::RegionEnter(R0), alloc(6, ArenaTarget::Current)];
            s.extend(stores);
            (s, term)
        };
        // Half-built when the call happens and used afterwards: rejected.
        let half: Vec<StmtKind> = fill().into_iter().take(1).collect();
        has(&state(&e, &mk(&e, vec![with(half.clone(), call(1)), (after.clone(), TermKind::Return)])), "under construction");
        // Every element written: complete, so it may cross the call and a safepoint.
        assert_eq!(state(&e, &mk(&e, vec![with(fill(), call(1)), (after.clone(), TermKind::Return)])), Vec::<String>::new());
        let sp = |stores: Vec<StmtKind>| mk(&e, vec![with(stores.into_iter().chain([SP]).collect(), TermKind::Goto(BlockId(1))), (after.clone(), TermKind::Return)]);
        assert_eq!(state(&e, &sp(fill())), Vec::<String>::new());
        has(&state(&e, &sp(half.clone())), "under construction");
        // Half-built on one path only (may-fact, union at the join) and used after the safepoint: rejected.
        let b = mk(
            &e,
            vec![
                (vec![StmtKind::RegionEnter(R0)], branch(1, 2)),
                with(half.clone(), go(3)),
                with(fill(), go(3)),
                (vec![SP].into_iter().chain(after.clone()).collect(), TermKind::Return),
            ],
        );
        has(&state(&e, &b), "under construction");
    }

    #[test]
    fn reading_aliasing_or_passing_an_object_does_not_finish_its_construction() {
        let e = env();
        let half = || -> Vec<StmtKind> { vec![StmtKind::RegionEnter(R0), alloc(6, ArenaTarget::Current), fill().remove(0)] };
        // Read: still unfinished.
        let mut read = half();
        read.extend([assign(0, 6), SP, assign(0, 6)]);
        has(&state(&e, &mk(&e, vec![(read, TermKind::Return)])), "under construction");
        // Aliased: the alias is the same unfinished object.
        let mut alias = half();
        alias.extend([assign(8, 6), SP, assign(0, 8)]);
        has(&state(&e, &mk(&e, vec![(alias, TermKind::Return)])), "(_8) may be under construction");
        // Passed directly to a callee: the callee polls, the object is not finished, and it is not "sealed" by the call.
        let passed = mk(&e, vec![(half(), call_with(vec![Operand::Move(p(6))], vec![], 1)), (vec![SP], TermKind::Return)]);
        has(&state(&e, &passed), "under construction");
    }

    #[test]
    fn construction_state_is_shared_by_every_alias_of_the_allocation() {
        let e = env();
        let elem = |local: u32, k: i64| StmtKind::Assign(Place { local: Local(local), proj: vec![Proj::Index(Box::new(Operand::Const(Const::Int(k))))] }, Rvalue::Use(Operand::Const(Const::Int(1))));
        let run = |stores: Vec<StmtKind>| {
            let mut s = vec![StmtKind::RegionEnter(R0), alloc(6, ArenaTarget::Current), elem(6, 0), assign(8, 6)];
            s.extend(stores);
            s.extend([SP, assign(0, 8)]);
            state(&e, &mk(&e, vec![(s, TermKind::Return)]))
        };
        // Element 1 written through the original after the alias was made: the one object is complete for both names.
        assert_eq!(run(vec![elem(6, 1)]), Vec::<String>::new());
        // ... or through the alias.
        assert_eq!(run(vec![elem(8, 1)]), Vec::<String>::new());
        // Never written: both names see an unfinished object.
        has(&run(vec![]), "under construction");
    }

    #[test]
    fn a_published_unfinished_object_stays_unfinished_after_its_local_is_dead() {
        let e = env();
        let elem0 = StmtKind::Assign(Place { local: Local(6), proj: vec![Proj::Index(Box::new(Operand::Const(Const::Int(0))))] }, Rvalue::Use(Operand::Const(Const::Int(1))));
        // `_6` is half written and stored into a field of `_9`; nothing names `_6` after that.
        let publish = StmtKind::Assign(Place { local: Local(9), proj: vec![Proj::Field(0)] }, Rvalue::Use(Operand::Copy(p(6))));
        let run = |abandon: bool| {
            let mut s = vec![StmtKind::RegionEnter(R0), alloc(9, ArenaTarget::Current), alloc(6, ArenaTarget::Current), elem0.clone()];
            if !abandon {
                s.push(publish.clone());
            }
            s.extend([SP, assign(0, 9)]);
            state(&e, &mk(&e, vec![(s, TermKind::Return)]))
        };
        has(&run(false), "published");
        // Never published and never named again: nothing can reach it (see the RFC A5 audit note).
        assert!(run(true).iter().all(|m| !m.contains("_6")), "{:?}", run(true));
    }

    #[test]
    fn re_allocating_a_site_keeps_an_earlier_unfinished_object_unfinished() {
        let e = env();
        let elem = |k: i64| StmtKind::Assign(Place { local: Local(6), proj: vec![Proj::Index(Box::new(Operand::Const(Const::Int(k))))] }, Rvalue::Use(Operand::Const(Const::Int(1))));
        // The loop allocates `_6` at one site; iteration 1 leaves it half written and the alias `_8` still names it.
        let b = mk(
            &e,
            vec![
                (vec![StmtKind::RegionEnter(R0)], go(1)),
                (vec![alloc(6, ArenaTarget::Current), elem(0), assign(8, 6)], go(2)),
                (vec![alloc(6, ArenaTarget::Current), elem(0), elem(1), SP, assign(0, 8)], branch(1, 3)),
                (vec![SP], TermKind::Return),
            ],
        );
        has(&state(&e, &b), "under construction");
    }

    #[test]
    fn a_store_through_a_name_that_may_be_untracked_storage_completes_nothing() {
        let e = env();
        let elem = |local: u32, k: i64| StmtKind::Assign(Place { local: Local(local), proj: vec![Proj::Index(Box::new(Operand::Const(Const::Int(k))))] }, Rvalue::Use(Operand::Const(Const::Int(1))));
        // `_8` is the array on one arm and untracked storage on the other; element 1 is written through `_8`.
        let b = mk(
            &e,
            vec![
                (vec![StmtKind::RegionEnter(R0), alloc(6, ArenaTarget::Current), elem(6, 0)], branch(1, 2)),
                (vec![assign(8, 6)], go(4)),
                (vec![StmtKind::Assign(p(8), Rvalue::Use(Operand::Const(Const::None)))], go(4)),
                (vec![], go(4)),
                (vec![elem(8, 1), SP, assign(0, 6)], TermKind::Return),
            ],
        );
        has(&state(&e, &b), "under construction");
    }

    #[test]
    fn a_root_registered_for_an_owner_protects_pointers_into_its_descendants() {
        let e = env();
        // `_7` is rooted by `_2`; a pointer into `_7` is taken; only then does `_2` get its (lexical) root.
        let run = |late: bool| {
            let mut s = init();
            s.extend([create(2), create(7), root(ArenaTarget::Fresh(2), 7), alloc(8, ArenaTarget::Fresh(7))]);
            s.extend(late.then(|| root(ArenaTarget::Current, 2)));
            s.extend([SP, assign(0, 8)]);
            state(&e, &mk(&e, vec![(s, TermKind::Return)]))
        };
        assert_eq!(run(true), Vec::<String>::new());
        has(&run(false), "strong root");
    }

    #[test]
    fn a_copy_of_a_handle_to_an_earlier_arena_instance_stays_unprotected() {
        let e = env();
        // `_8` points into the first instance of `_2`; `_2` is then created again and only the new instance is rooted;
        // `_9` is copied from the old handle afterwards and used alone after the poll: it must not look protected.
        let b = mk(
            &e,
            vec![(
                vec![StmtKind::RegionEnter(R0), create(2), alloc(8, ArenaTarget::Fresh(2)), create(2), root(ArenaTarget::Current, 2), assign(9, 8), SP, assign(0, 9)],
                TermKind::Return,
            )],
        );
        has(&state(&e, &b), "earlier instance");
    }

    #[test]
    fn a_root_link_owned_by_an_earlier_arena_instance_is_not_rebuilt_for_the_new_one() {
        let e = env();
        // `_7` is rooted by `_2`, which is rooted only inside a nested region. The pointer into `_7` is observed-pinned
        // style: only the root chain protects it here. After the region ends `_2` is created again and rooted lexically;
        // the old `_7 -> _2` link belonged to the old instance and must not carry the new root over.
        let r1 = RegionId(1);
        let mut b = mk(
            &e,
            vec![(
                vec![
                    StmtKind::RegionEnter(R0),
                    create(2),
                    create(7),
                    StmtKind::RegionEnter(r1),
                    root(ArenaTarget::Region(r1), 2),
                    root(ArenaTarget::Fresh(2), 7),
                    alloc(8, ArenaTarget::Fresh(7)),
                    StmtKind::RegionExit(r1),
                    create(2),
                    root(ArenaTarget::Region(R0), 2),
                    SP,
                    assign(0, 8),
                ],
                TermKind::Return,
            )],
        );
        b.regions.push(RegionInfo { parent: Some(R0), site: RegionSite::Block, arena: 1 });
        has(&state(&e, &b), "strong root");
    }

    #[test]
    fn classes_and_enum_variants_are_complete_when_all_their_fields_are_written() {
        let e = env();
        let field = |i: u32| Place { local: Local(6), proj: vec![Proj::Field(i)] };
        let variant = |v: u32, i: u32| Place { local: Local(6), proj: vec![Proj::Variant(v), Proj::Field(i)] };
        let one = |dst: Place| StmtKind::Assign(dst, Rvalue::Use(Operand::Const(Const::Int(1))));
        let run = |kind: AllocKind, stores: Vec<StmtKind>| {
            let mut s = vec![StmtKind::RegionEnter(R0), StmtKind::Alloc { dst: p(6), kind, arena: ArenaTarget::Current }];
            s.extend(stores);
            s.extend([SP, assign(0, 6)]);
            let mut b = mk(&e, vec![(s, TermKind::Return)]);
            let mut classes = std::collections::HashMap::new();
            classes.insert("C".to_string(), vec![e.int, e.int]);
            classes.insert("E@1".to_string(), vec![e.int]);
            b.classes = std::rc::Rc::new(classes);
            state(&e, &b)
        };
        let class = || AllocKind::Object { class: "C".into() };
        assert_eq!(run(class(), vec![one(field(0)), one(field(1))]), Vec::<String>::new());
        has(&run(class(), vec![one(field(0))]), "under construction");
        let en = || AllocKind::EnumSlot { enum_name: "E".into(), variant: 1 };
        assert_eq!(run(en(), vec![one(variant(1, 0))]), Vec::<String>::new());
        has(&run(en(), vec![]), "under construction");
        // A variant without payload has nothing left to write.
        assert_eq!(run(AllocKind::EnumSlot { enum_name: "E".into(), variant: 0 }, vec![]), Vec::<String>::new());
    }

    #[test]
    fn an_observation_released_on_some_paths_only_is_a_transient_o1_state_at_a_poll() {
        let e = env();
        let b = mk(
            &e,
            vec![
                (init().into_iter().chain([observe()]).collect(), branch_absent()),
                (vec![], TermKind::Switch { value: Operand::Copy(p(0)), cases: vec![(1, BlockId(3))], otherwise: BlockId(4) }),
                (vec![SP], TermKind::Return),
                (vec![StmtKind::ObservationRelease(Local(3))], go(5)),
                (vec![], go(5)),
                (vec![SP], TermKind::Return),
            ],
        );
        has(&state(&e, &b), "released on some paths and still pinned on others");
    }

    #[test]
    fn a_clone_not_yet_registered_is_an_open_t1_window_at_a_safepoint() {
        let e = env();
        let mut s = init();
        s.push(StmtKind::Ref(RefOp::Clone { dst: p(1), src: Operand::Copy(p(1)) }));
        s.push(SP);
        has(&state(&e, &mk(&e, vec![(s, TermKind::Return)])), "T1 window open");
    }

    #[test]
    fn executable_verification_rejects_a_body_the_builder_left_without_a_poll() {
        let e = env();
        let b = mk(&e, vec![(vec![StmtKind::Assign(p(0), Rvalue::Use(Operand::Const(Const::Int(0))))], TermKind::Return)]);
        assert!(verify_executable(&b, &e.tcx).iter().any(|m| m.message.contains("return is not preceded")));
        // Plain `verify` stays the planner's verifier and knows nothing about safepoints.
        assert!(verify(&b, &e.tcx).is_empty());
    }
}
