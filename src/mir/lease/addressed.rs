//! #533 (E2b): R3 facts for variables whose address a closure has (both flow directions) and `HomeProof`/`unsure` for objects.
//!
//! Pure lattice operations (`grow`, `close`, `join`, `leq`, `fact_of`, `fact_leq`) live on [`Addressed`]
//! and take no `Ctx`, `Report`, or `BlockOut`. Block transfers record every raw edge contribution in
//! `BlockOut::raises` and every direct parameter write in `BlockOut::writes`; `certify` checks C3/C4 and
//! judges obligations independently from the solver.

use std::collections::{BTreeMap, BTreeSet};

use super::calls::{CaptureWrite, Writes};
use super::ends::{unknown_end, Ends};
use super::super::event::{Event, When};
use super::{
    may_hold, merge_root, unproven, unknown, Alt, BlockId, Body, Ctx, Local, LocalKind, Operand,
    Own, Place, Pv, RefTarget, RegionId, Report, Root, Summaries, Tg, TyCtx, S,
};
use crate::hir::CaptureMode;
use crate::mir::StmtKind;

/// Limit on non-`Lex` witness targets per addressed variable; `Lex` targets are never capped (D1).
pub(super) const MAX_ADDR: usize = 8;

/// What an addressed variable holds.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Held {
    Ref,
    Callable,
    Object,
    /// A container holding handles (e.g. `Vec<ArenaRef<N>>`, arrays/enums of handles).
    Elements,
}

#[derive(Clone, Debug)]
pub(super) struct Var {
    pub(super) held: Held,
    pub(super) written: bool,
    elements: bool,
    at: BlockId,
}

/// The full fact transferred along an edge (final addendum §1): targets, earlier-instance marks, and `pv` pairs.
/// Pins and `Ends` never travel along edges.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct WriteVal {
    pub(super) tg: Tg,
    pub(super) old: BTreeSet<Local>,
    pub(super) pairs: Option<BTreeMap<Local, Root>>,
}

impl WriteVal {
    pub(super) fn unknown() -> WriteVal {
        WriteVal { tg: unknown(), old: BTreeSet::new(), pairs: None }
    }

    pub(super) fn none() -> WriteVal {
        WriteVal { tg: Tg::new(), old: BTreeSet::new(), pairs: Some(BTreeMap::new()) }
    }

    fn fresh() -> WriteVal {
        WriteVal { tg: BTreeSet::from([Own::Fresh]), old: BTreeSet::new(), pairs: None }
    }
}

/// Snapshot of a variable's facts read before a statement/call kills it.
pub(super) struct BeforeFact {
    tg: Option<Tg>,
    old: BTreeSet<Local>,
    carrier: Option<Ends>,
    pv: Option<Pv>,
    caps_param_opaque: bool,
    env: Option<super::envs::EnvCell>,
    pts: Option<BTreeSet<u32>>,
    has_home: bool,
}

fn mark_unsure_sites(st: &mut S, sites: &BTreeSet<u32>) {
    let mut added = false;
    for &s in sites {
        if s != super::UNTRACKED {
            added |= st.unsure.insert(s);
        }
    }
    if added {
        st.close_unsure();
    }
}

/// Drops identity proofs of a replaced object; when `!keep_home`, also discards `f`, `placed`, `homed`, and `pv` proofs.
fn replace_object(st: &mut S, l: Local, keep_home: bool) {
    st.oid.remove(&l);
    st.fv.remove(&l);
    st.fv_old.remove(&l);
    if keep_home {
        if let Some(pv) = st.pv.get_mut(&l) {
            pv.map_ways(|mut a| {
                a.obs.clear();
                a
            });
        }
    } else {
        st.f.remove(&l);
        st.placed.remove(&l);
        st.homed.remove(&l);
        st.homed.retain(|_, home| *home != l);
        let next = match st.pv.get(&l) {
            Some(many @ Pv::Many { .. }) => many.clone(),
            _ => Pv::one(unproven()),
        };
        st.pv.insert(l, next);
    }
}

/// Drops positive identity proofs of a callable local when its slot may hold a different closure.
fn invalidate_callable(st: &mut S, v: Local) -> bool {
    st.closure_targets.remove(&v).is_some()
        | st.closure_targets_incomplete.insert(v)
        | st.closure_may_write.insert(v)
}

/// Fixed per-body metadata for addressed-capture analysis. Contains no mutable state or solver history.
#[derive(Default)]
pub(super) struct Addressed {
    vars: BTreeMap<Local, Var>,
    edges: BTreeMap<Local, Vec<Local>>,
    scoped: BTreeSet<Local>,
    inner: Option<RegionId>,
    has_address: BTreeMap<Local, BTreeSet<Local>>,
    objects: bool,
}

fn handles(tcx: &TyCtx, t: crate::ty::TyId) -> bool {
    tcx.is_managed_ref(t) || tcx.is_callable(t)
}

fn is_container(body: &Body, tcx: &TyCtx, ty: crate::ty::TyId) -> bool {
    may_hold(body, tcx, ty, |tcx, t| tcx.any_buf_elem(t).is_some_and(|e| may_hold(body, tcx, e, handles)))
}

impl Held {
    pub(super) fn of(body: &Body, tcx: &TyCtx, ty: crate::ty::TyId) -> Option<Held> {
        if tcx.is_managed_ref(ty) {
            Some(Held::Ref)
        } else if tcx.is_callable(ty) {
            Some(Held::Callable)
        } else if is_container(body, tcx, ty) {
            Some(Held::Elements)
        } else if tcx.holds_object(ty) {
            Some(Held::Object)
        } else if may_hold(body, tcx, ty, handles) {
            Some(Held::Elements)
        } else {
            None
        }
    }
}

/// Collects every `Event::Expose` across the body: `(block_idx, function, capture_index, capture_operand, home)`.
pub(super) fn expose_events<'a>(body: &'a Body) -> Vec<(usize, &'a str, usize, &'a Operand, Option<(Local, When<'a>)>)> {
    let mut out = Vec::new();
    for (bi, b) in body.blocks.iter().enumerate() {
        for s in &b.stmts {
            s.kind.events(&mut |e| {
                if let Event::Expose { capture, function, index, home } = e {
                    out.push((bi, function, index as usize, capture, home));
                }
            });
        }
    }
    out
}

/// Collects the `ByAddress` capture operands of each closure creation statement via `Event::Expose`.
fn closure_exposes<'a>(stmts: &'a [crate::mir::Statement]) -> Vec<(&'a str, BTreeMap<usize, &'a Operand>)> {
    let mut out = Vec::new();
    for s in stmts {
        let mut func = None;
        let mut caps = BTreeMap::new();
        s.kind.events(&mut |e| {
            if let Event::Expose { capture, function, index, .. } = e {
                func = Some(function);
                caps.insert(index as usize, capture);
            }
        });
        if let Some(f) = func {
            out.push((f, caps));
        }
    }
    out
}

/// Independently derives `(src, dst)` copy edges from `Event::Expose` and `sums.closure_writes` (used by `certify` for C4).
pub(super) fn edges_of(body: &Body, tcx: &TyCtx, sums: &Summaries) -> Vec<(Local, Local)> {
    let mut out = BTreeSet::new();
    for block in &body.blocks {
        for (function, by_addr) in closure_exposes(&block.stmts) {
            let Some(writes) = sums.closure_writes.get(function) else { continue };
            for (&i, &dst_op) in &by_addr {
                if sums.capture_read_only(function, i) == Some(true) {
                    continue;
                }
                let Some(dst) = dst_op.place().filter(|p| p.is_bare()).map(|p| p.local) else { continue };
                if !body.local(dst).is_some_and(|d| matches!(Held::of(body, tcx, d.ty), Some(Held::Ref | Held::Callable))) {
                    continue;
                }
                let Some(CaptureWrite::Targets(from)) = writes.get(&i) else { continue };
                for t in from {
                    if let RefTarget::Arg(j) = t {
                        if let Some(src) = by_addr.get(j).and_then(|op| op.place()).filter(|p| p.is_bare()).map(|p| p.local) {
                            if body.local(src).is_some_and(|d| matches!(Held::of(body, tcx, d.ty), Some(Held::Ref | Held::Callable))) {
                                out.insert((src, dst));
                            }
                        }
                    }
                }
            }
        }
    }
    out.into_iter().collect()
}

/// Whether `body` creates a closure that may write an addressed variable tracked by `Addressed`.
pub(super) fn makes_a_writer(body: &Body, tcx: &TyCtx, sums: &Summaries) -> bool {
    expose_events(body).into_iter().any(|(_, function, i, cap, _)| {
        sums.capture_read_only(function, i) != Some(true)
            && cap.place().is_some_and(|p| body.local(p.local).is_some_and(|d| Held::of(body, tcx, d.ty).is_some()))
    })
}

fn params(body: &Body) -> impl Iterator<Item = (Local, CaptureMode)> + '_ {
    body.locals
        .iter()
        .enumerate()
        .filter(|(_, l)| l.kind == LocalKind::Arg)
        .map(|(i, _)| Local(i as u32))
        .zip(body.env_modes.iter().copied())
}

/// Merges `pv` ways into a single pair map (the weakest root per dynamic arena); `None` if empty, `Many`, or any way has `None`.
pub(super) fn pairs_of(pv: Option<&Pv>) -> Option<BTreeMap<Local, Root>> {
    let mut out = BTreeMap::new();
    for a in pv?.ways()? {
        merge_pairs(&mut out, a.pairs.as_ref()?);
    }
    Some(out)
}

pub(super) fn merge_pairs(into: &mut BTreeMap<Local, Root>, from: &BTreeMap<Local, Root>) {
    for (&n, r) in from {
        let merged = merge_root(into.get(&n), r);
        into.insert(n, merged);
    }
}

/// `a <= b` under `merge_root`, where `None` is top (unproven).
pub(super) fn pairs_leq(a: &Option<BTreeMap<Local, Root>>, b: &Option<BTreeMap<Local, Root>>) -> bool {
    match (a, b) {
        (_, None) => true,
        (None, Some(_)) => false,
        (Some(a), Some(b)) => {
            let mut merged = b.clone();
            merge_pairs(&mut merged, a);
            &merged == b
        }
    }
}

/// Normalizes `Ways` into one way with merged pairs and OR'd `poison` (no pins). `Pv::Many` absorbs untouched.
pub(super) fn normalize_pv_for(pv: Pv, has_any_scoped: bool) -> Pv {
    match pv {
        Pv::Many { claims } => Pv::Many { claims },
        Pv::Ways(ref v) if v.is_empty() => pv,
        Pv::Ways(ref v) => {
            let poison = v.iter().any(|a| a.poison);
            let pairs = if has_any_scoped { None } else { pairs_of(Some(&pv)) };
            Pv::one(Alt { pairs, obs: BTreeSet::new(), poison })
        }
    }
}

fn count_lex_max(tg: &Tg) {
    #[cfg(test)]
    {
        let n = tg.iter().filter(|o| matches!(o, Own::Lex(_))).count();
        let mut work = crate::mir::WORK.get();
        if n > work.addr_lex_max {
            work.addr_lex_max = n;
            crate::mir::WORK.set(work);
        }
    }
    let _ = tg;
}

impl Addressed {
    pub(super) fn of(body: &Body, tcx: &TyCtx, sums: &Summaries, scoped_map: &BTreeMap<Local, Option<RegionId>>) -> Addressed {
        let exposes = expose_events(body);
        if exposes.is_empty() && !body.env_modes.contains(&CaptureMode::ByAddress) {
            return Addressed::default();
        }
        let mut vars: BTreeMap<Local, Var> = BTreeMap::new();
        let mut edges: BTreeMap<Local, Vec<Local>> = BTreeMap::new();
        let mut add = |bi: usize, l: Local, written: bool| {
            let Some(held) = body.local(l).and_then(|d| Held::of(body, tcx, d.ty)) else { return };
            let elements = held == Held::Elements || body.local(l).is_some_and(|d| is_container(body, tcx, d.ty));
            let v = vars.entry(l).or_insert_with(|| Var { held, written: false, elements, at: BlockId(bi as u32) });
            v.written |= written;
        };
        for (bi, function, i, cap, _) in &exposes {
            let Some(l) = cap.place().map(|p| p.local) else { continue };
            let is_cont = body.local(l).is_some_and(|d| is_container(body, tcx, d.ty));
            let is_obj = body.local(l).is_some_and(|d| Held::of(body, tcx, d.ty) == Some(Held::Object));
            if is_cont {
                add(*bi, l, true);
            }
            if sums.capture_read_only(function, *i) == Some(true) {
                continue;
            }
            // Absent key in an existing contract means proven `Never`.
            if matches!(sums.closure_writes.get(*function).map(|w| w.get(i)), Some(None)) {
                // A field-mutating closure still requires `unsure` when the creator replaces the object (`b_rebound`).
                if is_obj {
                    add(*bi, l, false);
                }
                continue;
            }
            add(*bi, l, true);
        }
        for (src, dst) in edges_of(body, tcx, sums) {
            add(0, src, false);
            add(0, dst, true);
            let list = edges.entry(src).or_default();
            if !list.contains(&dst) {
                list.push(dst);
            }
        }
        for (l, _) in params(body).filter(|(_, m)| *m == CaptureMode::ByAddress) {
            add(0, l, true);
        }
        // Transitive map of closure/holder locals -> variables whose address they carry (Direction B).
        let mut has_address: BTreeMap<Local, BTreeSet<Local>> = BTreeMap::new();
        loop {
            let before: usize = has_address.values().map(BTreeSet::len).sum();
            for block in &body.blocks {
                for s in &block.stmts {
                    let (dst, from): (&Place, BTreeSet<Local>) = match &s.kind {
                        StmtKind::Assign(d, crate::mir::Rvalue::Closure { captures, modes, .. }) => {
                            let held = captures.iter().zip(modes).filter_map(|(c, m)| {
                                let l = c.place()?.local;
                                let mut of = has_address.get(&l).cloned().unwrap_or_default();
                                if *m == CaptureMode::ByAddress {
                                    of.insert(l);
                                }
                                Some(of)
                            });
                            (d, held.flatten().collect())
                        }
                        StmtKind::Assign(d, crate::mir::Rvalue::Use(Operand::Copy(x) | Operand::Move(x)))
                        | StmtKind::Move { dst: d, src: x }
                        | StmtKind::CopyInto { dst: d, src: x, .. }
                        | StmtKind::Borrow { dst: d, src: x, .. } => (d, has_address.get(&x.local).cloned().unwrap_or_default()),
                        _ => continue,
                    };
                    if !from.is_empty() {
                        has_address.entry(dst.local).or_default().extend(from);
                    }
                }
            }
            if before == has_address.values().map(BTreeSet::len).sum::<usize>() {
                break;
            }
        }
        let encloses = |r: RegionId, p: RegionId| std::iter::successors(Some(r), |x| body.regions[x.0 as usize].parent).any(|x| x == p);
        let parents: Option<BTreeSet<RegionId>> = scoped_map.values().copied().collect();
        let inner = parents.and_then(|ps| ps.iter().copied().find(|r| ps.iter().all(|p| encloses(*r, *p))));
        let scoped = scoped_map.keys().copied().collect();
        let objects = vars.values().any(|v| v.held == Held::Object);
        Addressed { vars, edges, scoped, inner, has_address, objects }
    }

    pub(super) fn has_objects(&self) -> bool {
        self.objects
    }

    pub(super) fn is_empty(&self) -> bool {
        self.vars.is_empty() && self.has_address.is_empty()
    }

    pub(super) fn is_written(&self, l: Local) -> bool {
        self.vars.get(&l).is_some_and(|v| v.written)
    }

    pub(super) fn edge_sources(&self) -> Vec<Local> {
        self.edges.keys().copied().collect()
    }

    fn edges_from(&self, src: Local) -> &[Local] {
        self.edges.get(&src).map_or(&[], Vec::as_slice)
    }

    fn is_scoped(&self, o: Own) -> bool {
        matches!(o, Own::Dyn(n) if self.scoped.contains(&n))
    }

    fn is_cov(&self, o: Own) -> bool {
        o != Own::AnyScoped && !matches!(o, Own::Lex(_)) && !self.is_scoped(o)
    }

    /// Adds target `o` without capping `Lex` (D1). Up to `MAX_ADDR` scoped witnesses stay alongside `AnyScoped`.
    pub(super) fn add_target(&self, tg: &mut Tg, o: Own) -> bool {
        if matches!(o, Own::Lex(_)) {
            let grew = tg.insert(o);
            count_lex_max(tg);
            return grew;
        }
        if self.is_scoped(o) {
            if tg.contains(&o) {
                return false;
            }
            let count = tg.iter().filter(|x| self.is_scoped(**x)).count();
            return if count < MAX_ADDR { tg.insert(o) } else { tg.insert(Own::AnyScoped) };
        }
        if o == Own::AnyScoped {
            return tg.insert(Own::AnyScoped);
        }
        if tg.contains(&o) || tg.contains(&Own::AnyScoped) {
            return false;
        }
        let count = tg.iter().filter(|x| self.is_cov(**x)).count();
        if count < MAX_ADDR { tg.insert(o) } else { tg.insert(Own::AnyScoped) }
    }

    pub(super) fn add_facts(&self, into: &mut Tg, old: &mut BTreeSet<Local>, from_tg: &Tg, from_old: &BTreeSet<Local>) -> bool {
        let mut grew = false;
        for &o in from_tg {
            grew |= self.add_target(into, o);
        }
        for &d in from_old {
            if into.contains(&Own::Dyn(d)) {
                grew |= old.insert(d);
            }
        }
        grew
    }

    /// Current fact of `l` (without pins or `Ends`), or `None` if unassigned (`Ref`) / not tracked.
    pub(super) fn fact_of(&self, st: &S, l: Local) -> Option<WriteVal> {
        match self.vars.get(&l)?.held {
            Held::Elements | Held::Object => None,
            Held::Callable => {
                let mut tg = st.caps.get(&l).cloned().unwrap_or_default();
                if st.caps_opaque.contains(&l) || st.caps_param_opaque.contains(&l) {
                    tg.extend(unknown());
                }
                Some(WriteVal { tg, old: BTreeSet::new(), pairs: None })
            }
            Held::Ref => {
                let tg = st.refs.get(&l)?.clone();
                let old = st.ref_old.get(&l).cloned().unwrap_or_default();
                let pairs = if tg.contains(&Own::AnyScoped) { None } else { pairs_of(st.pv.get(&l)) };
                Some(WriteVal { tg, old, pairs })
            }
        }
    }

    fn tg_leq(&self, a: &Tg, b: &Tg) -> bool {
        let has_u = b.contains(&Own::AnyScoped);
        let sc_full = has_u && b.iter().filter(|x| self.is_scoped(**x)).count() >= MAX_ADDR;
        a.iter().all(|&o| b.contains(&o) || (self.is_cov(o) && has_u) || (self.is_scoped(o) && sc_full))
    }

    /// Exact partial order matching `add_facts` and `merge_root` (no `Lex` cap, `MAX_ADDR` scoped witnesses).
    pub(super) fn fact_leq(&self, a: &WriteVal, b: &WriteVal) -> bool {
        let old_ok = a.old.iter().filter(|d| b.tg.contains(&Own::Dyn(**d))).all(|d| b.old.contains(d));
        self.tg_leq(&a.tg, &b.tg) && old_ok && pairs_leq(&a.pairs, &b.pairs)
    }

    fn caps_cover(&self, st: &S, a_tg: &Tg, a_opq: bool, v: Local) -> bool {
        let v_opq = st.caps_opaque.contains(&v) || st.caps_param_opaque.contains(&v);
        if a_opq && !v_opq {
            return false;
        }
        let v_tg = st.caps.get(&v);
        let has_u = v_opq || v_tg.is_some_and(|t| t.contains(&Own::AnyScoped));
        let sc_full = has_u && v_tg.is_some_and(|t| t.iter().filter(|x| self.is_scoped(**x)).count() >= MAX_ADDR);
        a_tg.iter().all(|&o| v_tg.is_some_and(|t| t.contains(&o)) || (self.is_cov(o) && has_u) || (self.is_scoped(o) && sc_full))
    }

    /// Zero-allocation C4 check that `st[a] <= st[v]`. Returns `Ok(true)` if `a` has a fact, `Ok(false)` if not, `Err(())` if C4 fails.
    pub(super) fn check_edge(&self, st: &S, a: Local, v: Local) -> Result<bool, ()> {
        let Some(va) = self.vars.get(&a) else { return Ok(false) };
        if matches!(va.held, Held::Elements | Held::Object) {
            return Ok(false);
        }
        let Some(vv) = self.vars.get(&v) else { return Err(()) };
        match (va.held, vv.held) {
            (Held::Elements | Held::Object, _) => unreachable!(),
            (_, Held::Elements | Held::Object) => Err(()),
            // `Callable -> Ref` is unreachable in well-typed Bork MIR (`Own::RefArg` is only created for `is_managed_ref` params); fail closed.
            (Held::Callable, Held::Ref) => Err(()),
            (Held::Callable, Held::Callable) => {
                let a_opq = st.caps_opaque.contains(&a) || st.caps_param_opaque.contains(&a);
                let Some(a_tg) = st.caps.get(&a) else {
                    let v_opq = st.caps_opaque.contains(&v) || st.caps_param_opaque.contains(&v);
                    return if a_opq && !v_opq { Err(()) } else { Ok(a_opq) };
                };
                if self.caps_cover(st, a_tg, a_opq || a_tg.contains(&Own::AnyScoped), v) { Ok(true) } else { Err(()) }
            }
            // `Ref -> Callable` projects `st.refs[a]` targets into `st.caps[v]` (matching `grow`); `ref_old`/`pv` do not exist on callables.
            (Held::Ref, Held::Callable) => {
                let Some(a_tg) = st.refs.get(&a) else { return Ok(false) };
                if self.caps_cover(st, a_tg, a_tg.contains(&Own::AnyScoped), v) { Ok(true) } else { Err(()) }
            }
            (Held::Ref, Held::Ref) => {
                let Some(a_tg) = st.refs.get(&a) else { return Ok(false) };
                let Some(v_tg) = st.refs.get(&v) else { return Err(()) };
                if !self.tg_leq(a_tg, v_tg) {
                    return Err(());
                }
                if let Some(a_old) = st.ref_old.get(&a) {
                    let v_old = st.ref_old.get(&v);
                    if a_old.iter().any(|d| v_tg.contains(&Own::Dyn(*d)) && !v_old.is_some_and(|s| s.contains(d))) {
                        return Err(());
                    }
                }
                if !v_tg.contains(&Own::AnyScoped) {
                    if a_tg.contains(&Own::AnyScoped) {
                        return Err(());
                    }
                    if st.pv.get(&a) != st.pv.get(&v) && !pairs_leq(&pairs_of(st.pv.get(&a)), &pairs_of(st.pv.get(&v))) {
                        return Err(());
                    }
                }
                Ok(true)
            }
        }
    }

    /// Pure monotone update of `v` with `x` (final addendum §1). Never touches `Ctx`, `Report`, or `BlockOut`.
    /// Always adds `unknown_end()` to `carrier(v)`, even when nothing grew.
    pub(super) fn grow(&self, st: &mut S, v: Local, x: &WriteVal) -> bool {
        let Some(var) = self.vars.get(&v) else { return false };
        match var.held {
            Held::Object => false,
            Held::Elements => {
                st.caps_opaque.insert(v);
                false
            }
            Held::Callable => {
                let tg = st.caps.entry(v).or_default();
                let mut grew = false;
                for &o in &x.tg {
                    grew |= self.add_target(tg, o);
                }
                if tg.contains(&Own::AnyScoped) {
                    st.caps_opaque.insert(v);
                }
                // Replacing a callable invalidates positive proofs from its previous value, even if `caps` is unchanged.
                grew |= invalidate_callable(st, v);
                st.carrier.entry(v).or_default().extend(unknown_end());
                count!(addr_grow, usize::from(grew));
                grew
            }
            Held::Ref => {
                let assigned = st.refs.contains_key(&v);
                let mut tg = st.refs.get(&v).cloned().unwrap_or_default();
                let mut old = st.ref_old.get(&v).cloned().unwrap_or_default();
                let mut grew = !assigned;
                grew |= self.add_facts(&mut tg, &mut old, &x.tg, &x.old);
                let has_u = tg.contains(&Own::AnyScoped);
                let (cur_pairs, is_many, prev_poison) = match st.pv.get(&v) {
                    Some(Pv::Many { claims }) => (None, true, *claims),
                    Some(pv @ Pv::Ways(ws)) if !ws.is_empty() => (pairs_of(Some(pv)), false, ws.iter().any(|a| a.poison)),
                    _ if !assigned => (Some(BTreeMap::new()), false, false),
                    _ => (None, false, false),
                };
                if is_many {
                    let claims = prev_poison
                        || x.pairs.as_ref().is_some_and(|m| !m.is_empty())
                        || x.tg.iter().any(|o| matches!(o, Own::Dyn(_) | Own::AnyScoped));
                    if claims != prev_poison {
                        st.pv.insert(v, Pv::Many { claims });
                        grew = true;
                    }
                } else {
                    let new_pairs = if has_u {
                        None
                    } else {
                        match (cur_pairs.clone(), &x.pairs) {
                            (Some(mut into), Some(from)) => {
                                merge_pairs(&mut into, from);
                                Some(into)
                            }
                            _ => None,
                        }
                    };
                    let pairs_grew = !assigned || new_pairs != cur_pairs;
                    if pairs_grew {
                        st.pv.insert(v, Pv::one(Alt { pairs: new_pairs, obs: BTreeSet::new(), poison: prev_poison }));
                        grew = true;
                    }
                }
                if grew {
                    st.oid.remove(&v);
                }
                st.refs.insert(v, tg);
                if old.is_empty() {
                    st.ref_old.remove(&v);
                } else {
                    st.ref_old.insert(v, old);
                }
                // Always record unknown carrier obligation, even when targets/old/pairs did not grow.
                st.carrier.entry(v).or_default().extend(unknown_end());
                count!(addr_grow, usize::from(grew));
                grew
            }
        }
    }

    /// Pure fixpoint closure along `self.edges` starting from `work`.
    pub(super) fn close(&self, st: &mut S, mut work: Vec<Local>) {
        if !st.addr_open {
            return;
        }
        #[cfg(test)]
        if super::certify::active_fault().skip_edge_close {
            return;
        }
        while let Some(a) = work.pop() {
            let Some(val) = self.fact_of(st, a) else { continue };
            for &v in self.edges_from(a) {
                count!(addr_edges, 1);
                if self.grow(st, v, &val) {
                    work.push(v);
                }
            }
        }
    }

    /// Pure join for addressed variables (U1). Never takes `Ctx`, `Report`, or `BlockOut`.
    pub(super) fn join(&self, a: &S, b: &S) -> S {
        let mut st = super::join(a, b);
        if self.is_empty() {
            return st;
        }
        count!(addr_joins, 1);
        for (&l, var) in &self.vars {
            match var.held {
                Held::Elements | Held::Object => {}
                Held::Callable => {
                    if a.caps.contains_key(&l) || b.caps.contains_key(&l) {
                        let mut tg = a.caps.get(&l).cloned().unwrap_or_default();
                        for &o in b.caps.get(&l).into_iter().flatten() {
                            self.add_target(&mut tg, o);
                        }
                        if tg.contains(&Own::AnyScoped) {
                            st.caps_opaque.insert(l);
                        }
                        st.caps.insert(l, tg);
                    }
                }
                Held::Ref => match (a.refs.get(&l), b.refs.get(&l)) {
                    (Some(ra), Some(rb)) => {
                        let mut tg = ra.clone();
                        let mut old = a.ref_old.get(&l).cloned().unwrap_or_default();
                        self.add_facts(&mut tg, &mut old, rb, &b.ref_old.get(&l).cloned().unwrap_or_default());
                        let has_u = tg.contains(&Own::AnyScoped);
                        st.refs.insert(l, tg);
                        if old.is_empty() {
                            st.ref_old.remove(&l);
                        } else {
                            st.ref_old.insert(l, old);
                        }
                        if st.addr_open {
                            if let Some(pv) = st.pv.remove(&l) {
                                st.pv.insert(l, normalize_pv_for(pv, has_u));
                            }
                        }
                    }
                    (Some(_), None) | (None, Some(_)) => {
                        let side = if a.refs.contains_key(&l) { a } else { b };
                        let tg = side.refs[&l].clone();
                        let has_u = tg.contains(&Own::AnyScoped);
                        st.refs.insert(l, tg);
                        if let Some(old) = side.ref_old.get(&l) {
                            st.ref_old.insert(l, old.clone());
                        } else {
                            st.ref_old.remove(&l);
                        }
                        if let Some(c) = side.carrier.get(&l) {
                            st.carrier.insert(l, c.clone());
                        } else {
                            st.carrier.remove(&l);
                        }
                        if let Some(pv) = side.pv.get(&l) {
                            let pv = if st.addr_open { normalize_pv_for(pv.clone(), has_u) } else { pv.clone() };
                            st.pv.insert(l, pv);
                        } else {
                            st.pv.remove(&l);
                        }
                    }
                    (None, None) => {}
                },
            }
        }
        if a.addr_open != b.addr_open {
            let (closed, open) = if b.addr_open { (a, b) } else { (b, a) };
            let work: Vec<Local> = self
                .edges
                .keys()
                .copied()
                .filter(|&v| match self.fact_of(closed, v) {
                    None => false,
                    Some(fc) => !self.fact_of(open, v).is_some_and(|fo| self.fact_leq(&fc, &fo)),
                })
                .collect();
            self.close(&mut st, work);
        }
        st
    }
}

impl Ctx<'_> {
    pub(super) fn addr_before(&self, st: &S, defs: &[Local]) -> Vec<(Local, BeforeFact)> {
        if self.addressed.is_empty() {
            return Vec::new();
        }
        defs.iter()
            .filter(|d| self.addressed.vars.contains_key(d))
            .map(|&d| {
                let held = self.addressed.vars[&d].held;
                let fact = match held {
                    Held::Ref => BeforeFact {
                        tg: st.refs.get(&d).cloned(),
                        old: st.ref_old.get(&d).cloned().unwrap_or_default(),
                        carrier: st.carrier.get(&d).cloned(),
                        pv: st.pv.get(&d).cloned(),
                        caps_param_opaque: false,
                        env: None,
                        pts: None,
                        has_home: false,
                    },
                    Held::Callable => {
                        let mut tg = st.caps.get(&d).cloned().unwrap_or_default();
                        if st.caps_opaque.contains(&d) {
                            tg.extend(unknown());
                        }
                        BeforeFact {
                            tg: Some(tg),
                            old: BTreeSet::new(),
                            carrier: None,
                            pv: None,
                            caps_param_opaque: st.caps_param_opaque.contains(&d),
                            env: st.envs.get(&d).cloned(),
                            pts: None,
                            has_home: false,
                        }
                    }
                    Held::Object => BeforeFact {
                        tg: None,
                        old: BTreeSet::new(),
                        carrier: None,
                        pv: None,
                        caps_param_opaque: false,
                        env: None,
                        pts: st.pts.get(&d).cloned(),
                        has_home: Self::home_of(st, d).is_some()
                            || (self.is_param(d)
                                && st.homed.get(&d) == Some(&d)
                                && !matches!(self.ident(&super::ArenaTarget::Home(d), RegionId(0), st), super::Ident::Old(_))),
                    },
                    Held::Elements => BeforeFact {
                        tg: None,
                        old: BTreeSet::new(),
                        carrier: None,
                        pv: None,
                        caps_param_opaque: false,
                        env: None,
                        pts: None,
                        has_home: false,
                    },
                };
                (d, fact)
            })
            .collect()
    }

    pub(super) fn is_param(&self, l: Local) -> bool {
        self.body.local(l).is_some_and(|d| d.kind == LocalKind::Arg)
    }

    pub(super) fn made_at(&self, l: Local) -> BlockId {
        self.addressed.vars.get(&l).map_or(BlockId(0), |v| v.at)
    }

    /// Whether variable `l` lives inside the scope of every scoped arena of this body.
    pub(super) fn inside_every_scope(&self, l: Local) -> bool {
        self.scoped.is_empty() || self.addressed.inner.is_some_and(|p| self.home_in_scope(l, p))
    }

    fn home_in_scope(&self, l: Local, p: RegionId) -> bool {
        self.body.local(l).is_some_and(|d| d.kind != LocalKind::Arg && self.in_scope(self.eff(d.region), p))
    }

    /// Checks whether a closure may store `tg` into `l` (Conf, RFC 5.4), deferring `AnyScoped` on adaptive `Ref`s until body end.
    pub(super) fn check_store(
        &self,
        l: Local,
        tg: &Tg,
        escapes: &mut BTreeMap<(Local, Own), BlockId>,
        adaptive: &mut BTreeMap<Local, BlockId>,
    ) {
        for &t in tg {
            let esc = match t {
                Own::AnyScoped if self.body.local(l).is_some_and(|d| self.tcx.is_adap_ref(d.ty)) => {
                    adaptive.entry(l).or_insert_with(|| self.made_at(l));
                    false
                }
                Own::AnyScoped => !self.inside_every_scope(l),
                Own::Dyn(n) => self.scoped.get(&n).is_some_and(|p| !p.is_some_and(|p| self.home_in_scope(l, p))),
                _ => false,
            };
            if esc {
                escapes.entry((l, t)).or_insert_with(|| self.made_at(l));
            }
        }
    }

    pub(super) fn format_escape(&self, l: Local, t: Own) -> String {
        let (what, scope) = match t {
            Own::Dyn(n) => (
                format!("a reference into scoped arena {t:?}"),
                self.scoped.get(&n).copied().flatten().map_or("its scope".to_string(), |p| format!("Scope(parent r{})", p.0)),
            ),
            _ => ("a reference that may point into a scoped arena".to_string(), "the scope of every one".to_string()),
        };
        format!("Conf: a closure may store {what} into `_{}`, which lives outside {scope}", l.0)
    }

    pub(super) fn note_write(&self, l: Local, tg: &Tg, writes: &mut Writes) {
        let Some(i) = self.arg_pos(l) else { return };
        let mapped: Option<BTreeSet<RefTarget>> = tg.iter().map(|&o| self.cap_target_of(o)).collect();
        let entry = match mapped {
            Some(s) if s.len() <= MAX_ADDR => CaptureWrite::Targets(s),
            _ => CaptureWrite::Unknown,
        };
        writes.entry(i).and_modify(|e| e.join(entry.clone())).or_insert(entry);
    }

    /// Frozen judgment for an edge contribution `(v, tg)`: checks Conf and updates `writes` when `v` is a parameter.
    pub(super) fn judge(
        &self,
        v: Local,
        tg: &Tg,
        escapes: &mut BTreeMap<(Local, Own), BlockId>,
        adaptive: &mut BTreeMap<Local, BlockId>,
        writes: &mut Writes,
    ) {
        self.check_store(v, tg, escapes, adaptive);
        if self.is_param(v) {
            self.note_write(v, tg, writes);
        }
    }

    /// Zero-allocation judgment for a C4 edge `(a, v)` in `st` (borrows `st.refs`/`st.caps` directly).
    pub(super) fn judge_edge(
        &self,
        st: &S,
        a: Local,
        v: Local,
        escapes: &mut BTreeMap<(Local, Own), BlockId>,
        adaptive: &mut BTreeMap<Local, BlockId>,
        writes: &mut Writes,
    ) {
        let Some(va) = self.addressed.vars.get(&a) else { return };
        match va.held {
            Held::Elements | Held::Object => {}
            Held::Ref => {
                if let Some(tg) = st.refs.get(&a) {
                    self.judge(v, tg, escapes, adaptive, writes);
                }
            }
            Held::Callable => {
                if let Some(tg) = st.caps.get(&a) {
                    self.judge(v, tg, escapes, adaptive, writes);
                }
                if st.caps_opaque.contains(&a) || st.caps_param_opaque.contains(&a) {
                    self.judge(v, &unknown(), escapes, adaptive, writes);
                }
            }
        }
    }

    /// Transfer raise (U1): always records `(v, x)` in `BlockOut::raises`, even when `grow` returns `false`.
    fn raise(&self, st: &mut S, v: Local, x: &WriteVal) {
        self.cur.borrow_mut().raises.push((v, x.clone()));
        #[cfg(test)]
        if super::certify::active_fault().drop_addr_grow {
            return;
        }
        if self.addressed.grow(st, v, x) {
            self.addressed.close(st, vec![v]);
        }
    }

    /// Opens `st.addr_open` on the first closure exposing a handle address and raises all currently known edges.
    fn open_addr(&self, st: &mut S) {
        if st.addr_open {
            return;
        }
        st.addr_open = true;
        for (&l, var) in &self.addressed.vars {
            if !var.written {
                continue;
            }
            match var.held {
                Held::Ref => {
                    st.oid.remove(&l);
                    if let Some(pv) = st.pv.remove(&l) {
                        let has_u = st.refs.get(&l).is_some_and(|t| t.contains(&Own::AnyScoped));
                        st.pv.insert(l, normalize_pv_for(pv, has_u));
                    }
                }
                Held::Callable => {
                    invalidate_callable(st, l);
                }
                Held::Elements | Held::Object => {}
            }
        }
        let sources = self.addressed.edge_sources();
        for a in sources {
            if let Some(val) = self.addressed.fact_of(st, a) {
                for &v in self.addressed.edges_from(a) {
                    self.raise(st, v, &val);
                }
            }
        }
    }

    /// Marks a `ByAddress` parameter as having an unknown write (e.g. mutable borrow `&rw` inside a closure body).
    /// Object handles are borrowed by value (`lower.rs`), so `&rw` mutates fields rather than rebinding the slot.
    pub(super) fn addr_mark_param_unknown(&self, l: Local) {
        if !self.is_param(l) || matches!(self.addressed.vars.get(&l).map(|v| v.held), None | Some(Held::Object)) {
            return;
        }
        if let Some(i) = self.arg_pos(l) {
            self.cur.borrow_mut().writes.insert(i, CaptureWrite::Unknown);
        }
    }

    pub(super) fn addr_defined(&self, st: &mut S, before: Vec<(Local, BeforeFact)>, stored: bool, _rep: &mut Report, si: Option<usize>) {
        for (l, was) in before {
            let Some(var) = self.addressed.vars.get(&l) else { continue };
            let (held, written, elements) = (var.held, var.written, var.elements);
            if elements && st.addr_open {
                st.caps_opaque.insert(l);
            }
            if held == Held::Object {
                if self.is_param(l) {
                    if let Some(i) = self.arg_pos(l) {
                        let entry = if st.homed.get(&l) == Some(&l) { CaptureWrite::InHome } else { CaptureWrite::Unknown };
                        self.cur.borrow_mut().writes.entry(i).and_modify(|e| e.join(entry.clone())).or_insert(entry);
                    }
                }
                if st.addr_open {
                    if let Some(pts) = &was.pts {
                        mark_unsure_sites(st, pts);
                    }
                    if let Some(pts) = st.pts.get(&l).cloned() {
                        mark_unsure_sites(st, &pts);
                    }
                    if written {
                        replace_object(st, l, was.has_home);
                    }
                }
                continue;
            }
            if held == Held::Elements {
                continue;
            }
            if self.is_param(l) {
                let direct_tg = match held {
                    Held::Ref if stored => st.refs.get(&l).cloned().unwrap_or_else(unknown),
                    Held::Ref => unknown(),
                    Held::Callable => {
                        let mut tg = st.caps.get(&l).cloned().unwrap_or_default();
                        if st.caps_opaque.contains(&l) || st.caps_param_opaque.contains(&l) {
                            tg.extend(unknown());
                        }
                        tg
                    }
                    Held::Elements | Held::Object => unreachable!(),
                };
                {
                    let mut cur = self.cur.borrow_mut();
                    let cur = &mut *cur;
                    self.note_write(l, &direct_tg, &mut cur.writes);
                    self.check_store(l, &direct_tg, &mut cur.escapes, &mut cur.adaptive);
                }
                if self.is_local_env(st, l) {
                    let note = match self.body.local(l).and_then(|d| d.name.as_deref()).filter(|n| !n.is_empty()) {
                        Some(name) => format!("the closure environment is allocated in a local region that ends before `{name}`"),
                        None => "the closure environment is allocated in a local region that ends before the caller variable that stores it".to_string(),
                    };
                    self.push_env_err(
                        si,
                        format!("Conf: a closure environment from a local region is stored in `_{}`, a variable of the caller", l.0),
                        note,
                    );
                }
            }
            if st.addr_open && written {
                match held {
                    Held::Ref => {
                        let assigned = was.tg.is_some();
                        let now_tg = st.refs.get(&l).cloned().unwrap_or_else(unknown);
                        let now_old = st.ref_old.get(&l).cloned().unwrap_or_default();
                        let now_carrier = st.carrier.get(&l).cloned().unwrap_or_else(unknown_end);
                        let now_pv = st.pv.get(&l).cloned().unwrap_or_else(|| Pv::one(unproven()));
                        let mut tg = was.tg.unwrap_or_default();
                        let mut old = was.old;
                        self.addressed.add_facts(&mut tg, &mut old, &now_tg, &now_old);
                        let has_u = tg.contains(&Own::AnyScoped);
                        let mut carrier = if assigned { was.carrier.unwrap_or_else(unknown_end) } else { Ends::new() };
                        carrier.extend(now_carrier);
                        carrier.extend(unknown_end());
                        let pv = if !assigned {
                            normalize_pv_for(now_pv, has_u)
                        } else {
                            let was_pv = was.pv.unwrap_or_else(|| Pv::one(unproven()));
                            normalize_pv_for(was_pv.join(&now_pv), has_u)
                        };
                        st.oid.remove(&l);
                        st.refs.insert(l, tg);
                        if old.is_empty() {
                            st.ref_old.remove(&l);
                        } else {
                            st.ref_old.insert(l, old);
                        }
                        st.carrier.insert(l, carrier);
                        st.pv.insert(l, pv);
                    }
                    Held::Callable => {
                        let now_tg = st.caps.get(&l).cloned().unwrap_or_default();
                        let mut tg = was.tg.unwrap_or_default();
                        for &o in &now_tg {
                            self.addressed.add_target(&mut tg, o);
                        }
                        if tg.contains(&Own::AnyScoped) {
                            st.caps_opaque.insert(l);
                        }
                        if was.caps_param_opaque {
                            st.caps_param_opaque.insert(l);
                        }
                        if let Some(was_env) = was.env {
                            let entry = st.envs.entry(l).or_insert_with(|| was_env.clone());
                            if !std::rc::Rc::ptr_eq(entry, &was_env) && *entry != was_env {
                                std::rc::Rc::make_mut(entry).add(&was_env);
                            }
                        }
                        if !tg.is_empty() {
                            st.caps.insert(l, tg);
                        }
                        invalidate_callable(st, l);
                    }
                    Held::Elements | Held::Object => unreachable!(),
                }
            } else if held == Held::Ref {
                st.refs.entry(l).or_insert_with(unknown);
            }
            if st.addr_open {
                if let Some(val) = self.addressed.fact_of(st, l) {
                    for &to in self.addressed.edges_from(l) {
                        self.raise(st, to, &val);
                    }
                }
            }
        }
    }

    pub(super) fn addr_closure(&self, st: &mut S, function: &str, captures: &[Operand], modes: &[CaptureMode]) {
        if self.addressed.is_empty() {
            return;
        }
        for (i, (c, m)) in captures.iter().zip(modes).enumerate() {
            if *m != CaptureMode::ByAddress {
                continue;
            }
            let Some(l) = c.place().map(|p| p.local) else { continue };
            let is_cont = self.body.local(l).is_some_and(|d| is_container(self.body, self.tcx, d.ty));
            if is_cont {
                self.open_addr(st);
                st.caps_opaque.insert(l);
            }
            if self.sums.capture_read_only(function, i) == Some(true) {
                continue;
            }
            let Some(var) = self.addressed.vars.get(&l) else { continue };
            let (held, written, elements) = (var.held, var.written, var.elements);
            if held == Held::Object {
                self.open_addr(st);
                let write = self.sums.closure_writes.get(function).map(|w| w.get(&i));
                if !matches!(write, Some(None)) {
                    let kept = matches!(write, Some(Some(CaptureWrite::InHome)));
                    replace_object(st, l, kept);
                    if let Some(pts) = st.pts.get(&l).cloned() {
                        mark_unsure_sites(st, &pts);
                    }
                    // Phase B sees no nested `closure_writes`, so record `Unknown` when a nested closure may write `l`.
                    if let Some(pos) = self.arg_pos(l) {
                        self.cur.borrow_mut().writes.insert(pos, CaptureWrite::Unknown);
                    }
                }
                continue;
            }
            if !written {
                continue;
            }
            if matches!(self.sums.closure_writes.get(function).map(|w| w.get(&i)), Some(None)) {
                continue;
            }
            let was_open = st.addr_open;
            self.open_addr(st);
            if elements {
                st.caps_opaque.insert(l);
            }
            if matches!(held, Held::Ref | Held::Callable) {
                match self.sums.closure_writes.get(function).map(|w| w.get(&i)) {
                    None | Some(Some(CaptureWrite::Unknown | CaptureWrite::InHome)) => {
                        self.raise(st, l, &WriteVal::unknown());
                    }
                    Some(None) => {}
                    Some(Some(CaptureWrite::Targets(from))) if from.is_empty() => {
                        self.raise(st, l, &WriteVal::none());
                    }
                    Some(Some(CaptureWrite::Targets(from))) => {
                        for t in from {
                            match t {
                                RefTarget::FreshFree => self.raise(st, l, &WriteVal::fresh()),
                                RefTarget::Arg(j) => {
                                    if modes.get(*j) == Some(&CaptureMode::ByAddress) {
                                        if let Some(p) = captures.get(*j).and_then(Operand::place).filter(|p| p.is_bare()) {
                                            if was_open {
                                                if let Some(val) = self.addressed.fact_of(st, p.local) {
                                                    self.raise(st, l, &val);
                                                }
                                            }
                                        } else {
                                            self.raise(st, l, &WriteVal::unknown());
                                        }
                                    } else if self.sums.capture_read_only(function, *j) == Some(true) {
                                        let val = captures.get(*j).map_or_else(WriteVal::unknown, |op| self.value_of(st, op));
                                        self.raise(st, l, &val);
                                    } else {
                                        self.raise(st, l, &WriteVal::unknown());
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    fn value_of(&self, st: &S, c: &Operand) -> WriteVal {
        match c.place() {
            None => WriteVal::none(),
            Some(p) if p.is_bare() => match self.body.local(p.local).and_then(|d| Held::of(self.body, self.tcx, d.ty)) {
                Some(Held::Ref) => {
                    let Some(tg) = st.refs.get(&p.local).cloned() else { return WriteVal::unknown() };
                    let old = st.ref_old.get(&p.local).cloned().unwrap_or_default();
                    let pairs = if tg.contains(&Own::AnyScoped) { None } else { pairs_of(st.pv.get(&p.local)) };
                    WriteVal { tg, old, pairs }
                }
                Some(Held::Callable) => {
                    let mut tg = st.caps.get(&p.local).cloned().unwrap_or_default();
                    if st.caps_opaque.contains(&p.local) || st.caps_param_opaque.contains(&p.local) {
                        tg.extend(unknown());
                    }
                    WriteVal { tg, old: BTreeSet::new(), pairs: None }
                }
                _ => WriteVal::unknown(),
            },
            Some(_) => WriteVal::unknown(),
        }
    }

    /// Direction B: what variables whose address `closure` has hold right now.
    pub(super) fn addr_reached(&self, st: &S, closure: Local) -> (Tg, bool) {
        let (mut out, mut opaque) = (Tg::new(), false);
        for l in self.addressed.has_address.get(&closure).into_iter().flatten() {
            if self.is_ref_local(*l) {
                out.extend(self.place_targets(st, &Place::local(*l)));
            } else {
                out.extend(st.caps.get(l).into_iter().flatten().copied());
                opaque |= st.caps_opaque.contains(l);
            }
        }
        (out, opaque)
    }
}
