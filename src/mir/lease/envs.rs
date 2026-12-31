//! Closure environment lifetime domain, transfer, and contracts (RFC 0009 §6, #573 PR 2/5).
//!
//! Contracts live in [`Summaries`] and are collected during Phase B/C, settled for any reader whose
//! input contract grew, then frozen before final verification. In PR 2, judgments are computed for
//! tests only and never emitted into production diagnostics; `flocal_env*` and `EnvHomes` stay until PR 4.

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::rc::Rc;

use super::*;
use crate::hir::CaptureMode;
use crate::ty::TyData;

/// Lifetime key of a closure environment (plan §3).
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
pub(super) enum Key {
    /// Arena in the current instance (`Root`, `Sink`, `CallerParent`, `Lex`, `Dyn`, `Param`, `SlotHome`).
    At(Own),
    /// Argument position (0-based `Call.args` index) in an exported `EnvContract.result`.
    Param(usize),
    /// Arena of the object `Local` currently names; owner unknown.
    Of(Local),
    /// Of what is in argument `i`, what a copy does not move.
    Rest(usize),
    /// Of the object in argument `i`, what rooting its arena does not keep.
    Glue(usize),
    /// In a class contract: the called closure environment itself.
    Env,
    /// In a class contract: what a copy of the called closure environment leaves behind.
    EnvRest,
    /// Unprovable (earlier instance, redefined name); usable until something ends, outlives nothing.
    Old,
    /// Ended; never comes back.
    Dead,
}

fn is_rest(k: Key) -> bool {
    matches!(k, Key::Rest(_) | Key::Glue(_))
}

/// Abstract environment facts for one local or return value.
/// `moves` is moved by copy glue; `stays` remains in place.
#[derive(Clone, PartialEq, Eq, Default, Debug)]
pub(super) struct Envs {
    pub(super) moves: BTreeSet<Key>,
    pub(super) stays: BTreeSet<Key>,
    /// Body may place a new object into a `T?`/enum slot in the environment, where it lives at call time.
    pub(super) refills: bool,
    /// PR 2 bridge for legacy `flocal_env*` provenance loaded from a holder field (fits in padding, 0 B growth).
    /// Cleared before `EnvContract.result`, ignored by E2D/C5, and removed in PR 4 alongside `flocal_env*`.
    pub(super) legacy_local: bool,
}

pub(super) type EnvCell = Rc<Envs>;

/// `(value_envs, rest_envs, is_callable, glue_envs)` for one call argument.
type ArgEnv = (Envs, Envs, bool, Envs);

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
pub(super) enum From {
    Whole(usize),
    Rest(usize),
    Glue(usize),
    Env,
    EnvRest,
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
pub(super) enum Into {
    Arg(usize),
    Env,
    Sink,
    Anywhere,
}

/// Per-body environment lifetime contract (plan §6).
/// `None` for `keeps` or `result` means unknown (strictly wider than any concrete value).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct EnvContract {
    pub(super) keeps: Option<BTreeSet<(From, Into)>>,
    pub(super) result: Option<Envs>,
    pub(super) unmoved: bool,
}

impl Default for EnvContract {
    /// Least element while contracts are open.
    fn default() -> Self {
        EnvContract { keeps: Some(BTreeSet::new()), result: Some(Envs::default()), unmoved: false }
    }
}

impl EnvContract {
    /// Contract for a body containing no callable values: proven empty `keeps`, unknown `result`.
    fn inert() -> Self {
        EnvContract { keeps: Some(BTreeSet::new()), result: None, unmoved: false }
    }

    pub(super) fn add(&mut self, o: &EnvContract) {
        match (&mut self.keeps, &o.keeps) {
            (Some(a), Some(b)) => a.extend(b.iter().copied()),
            _ => self.keeps = None,
        }
        match (&mut self.result, &o.result) {
            (Some(a), Some(b)) => a.add(b),
            _ => self.result = None,
        }
        self.unmoved |= o.unmoved;
    }

    pub(super) fn keeps_covers(&self, o: &EnvContract) -> bool {
        match (&self.keeps, &o.keeps) {
            (None, _) => true,
            (Some(a), Some(b)) => b.is_subset(a),
            (Some(_), None) => false,
        }
    }

    pub(super) fn result_covers(&self, o: &EnvContract) -> bool {
        match (&self.result, &o.result) {
            (None, _) => true,
            (Some(a), Some(b)) => a.covers(b),
            (Some(_), None) => false,
        }
    }

    pub(super) fn covers(&self, o: &EnvContract) -> bool {
        self.keeps_covers(o) && self.result_covers(o) && self.unmoved >= o.unmoved
    }

    fn grow(this: &mut Rc<EnvContract>, o: &EnvContract) -> bool {
        if this.covers(o) {
            return false;
        }
        Rc::make_mut(this).add(o);
        true
    }
}

/// Immutable per-body metadata for active bodies, computed once per compilation (plan §8, PR 2 §4A).
#[derive(Clone, Debug)]
pub(super) struct BodyMeta {
    lits: BTreeMap<Local, String>,
    views: BTreeMap<Local, Local>,
    slots: BTreeSet<Local>,
}

impl BodyMeta {
    fn of(body: &Body, tcx: &TyCtx) -> Self {
        BodyMeta { lits: literals(body), views: views(body), slots: slots(body, tcx) }
    }
}

#[cfg(test)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct EnvStats {
    pub(super) active: usize,
    pub(super) closures: usize,
    pub(super) classes: usize,
    pub(super) commits: usize,
    pub(super) reruns: usize,
    pub(super) rounds: usize,
    pub(super) meta_builds: usize,
}

#[derive(Clone, Debug)]
pub(super) struct Tab {
    pub(super) open: bool,
    pub(super) set: bool,
    pub(super) by: BTreeMap<String, (Rc<EnvContract>, u32)>,
    /// `(contract, last_growth_tick, has_member)` per erased signature class.
    pub(super) class: Vec<(Rc<EnvContract>, u32, bool)>,
    pub(super) class_of: BTreeMap<String, (u32, usize)>,
    keys: BTreeMap<String, u32>,
    tys: HashMap<TyId, u32>,
    tick: u32,
    ran: BTreeMap<String, u32>,
    meta: BTreeMap<String, Rc<BodyMeta>>,
    pub(super) refills: BTreeMap<String, BTreeSet<usize>>,
    nothing: Rc<EnvContract>,
    #[cfg(test)]
    pub(super) stats: EnvStats,
}

impl Default for Tab {
    fn default() -> Self {
        Tab {
            open: false,
            set: false,
            by: BTreeMap::new(),
            class: Vec::new(),
            class_of: BTreeMap::new(),
            keys: BTreeMap::new(),
            tys: HashMap::new(),
            tick: 0,
            ran: BTreeMap::new(),
            meta: BTreeMap::new(),
            refills: BTreeMap::new(),
            nothing: Rc::new(EnvContract::inert()),
            #[cfg(test)]
            stats: EnvStats::default(),
        }
    }
}

pub(super) type Cell = RefCell<Tab>;

/// Equal for two callable types whenever `verify::compatible` accepts one for the other.
fn erase(tcx: &TyCtx, t: TyId, out: &mut String, depth: usize) {
    use std::fmt::Write;
    if depth > 40 {
        out.push('^');
        return;
    }
    let many = |head: &str, xs: &[TyId], out: &mut String| {
        out.push_str(head);
        out.push('(');
        for x in xs {
            erase(tcx, *x, out, depth + 1);
            out.push(',');
        }
        out.push(')');
    };
    match tcx.data(t) {
        TyData::Func { params, ret, .. } | TyData::Closure { params, ret, .. } => {
            many("F", params, out);
            erase(tcx, *ret, out, depth + 1);
        }
        TyData::Class(d, xs) => {
            let _ = write!(out, "C{d:?}");
            many("", xs, out);
        }
        TyData::Enum(d, xs) => {
            let _ = write!(out, "E{d:?}");
            many("", xs, out);
        }
        TyData::Array { elem, len } => {
            let _ = write!(out, "A{len:?}");
            many("", &[*elem], out);
        }
        TyData::Ref(x, m) => {
            let _ = write!(out, "R{m:?}");
            many("", &[*x], out);
        }
        TyData::ArenaRef(x) => many("AR", &[*x], out),
        TyData::AdapRef(x) => many("AD", &[*x], out),
        _ => {
            let _ = write!(out, "{t:?}");
        }
    }
}

/// Canonical erased signature class key for a closure body (`params[n..]` and `ret`).
fn closure_class_key(tcx: &TyCtx, params: &[TyId], n: usize, ret: TyId) -> Option<String> {
    let rest = params.get(n..)?;
    let mut k = String::from("F(");
    for p in rest {
        erase(tcx, *p, &mut k, 1);
        k.push(',');
    }
    k.push(')');
    erase(tcx, ret, &mut k, 1);
    Some(k)
}

impl Tab {
    #[allow(clippy::too_many_arguments)]
    pub(super) fn new<'a>(
        closures: impl Iterator<Item = (&'a str, usize, &'a (Vec<TyId>, TyId))>,
        active_bodies: &[&Body],
        closure_bodies: &BTreeSet<&str>,
        unique: &BTreeMap<&str, &Body>,
        all_names_unique: bool,
        tcx: &TyCtx,
    ) -> Result<Tab, (String, certify::Uncertified)> {
        let mut t = Tab { open: true, set: all_names_unique, ..Tab::default() };
        if !all_names_unique {
            return Ok(t);
        }
        let mut meta = BTreeMap::new();
        for &b in active_bodies {
            meta.insert(b.name.clone(), Rc::new(BodyMeta::of(b, tcx)));
            #[cfg(test)]
            {
                t.stats.meta_builds += 1;
            }
        }
        t.meta = meta;
        for (name, n, (params, ret)) in closures {
            let Some(k) = closure_class_key(tcx, params, n, *ret) else {
                return Err((
                    name.to_string(),
                    certify::Uncertified {
                        rule: certify::Rule::C5,
                        at: BlockId(0),
                        to: None,
                        what: format!("env capture count {n} exceeds parameter count {} for `{name}`", params.len()),
                    },
                ));
            };
            let c = t.class_id(k);
            t.class[c as usize].2 = true;
            t.class_of.insert(name.to_string(), (c, n));
            // An inert closure is never run by `settle`, so fold its `inert` contract (`result = None`) into its class now.
            if !t.meta.contains_key(name) {
                let seen = seen_from_outside(&t.nothing, n);
                EnvContract::grow(&mut t.class[c as usize].0, &seen);
            }
        }
        t.refills = closure_bodies
            .iter()
            .filter_map(|&n| {
                let rs = refills(unique.get(n)?);
                (!rs.is_empty()).then(|| (n.to_string(), rs))
            })
            .collect();
        #[cfg(test)]
        {
            t.stats.active = t.meta.len();
            t.stats.closures = t.class_of.len();
            t.stats.classes = t.class.len();
        }
        Ok(t)
    }

    /// Returns a fresh open table keeping immutable program metadata (used on rollback).
    pub(super) fn reset(&self) -> Tab {
        let mut t = Tab {
            open: true,
            set: self.set,
            by: BTreeMap::new(),
            class: self.class.iter().map(|(_, _, m)| (Rc::new(EnvContract::default()), 0, *m)).collect(),
            class_of: self.class_of.clone(),
            keys: self.keys.clone(),
            tys: self.tys.clone(),
            tick: 0,
            ran: BTreeMap::new(),
            meta: self.meta.clone(),
            refills: self.refills.clone(),
            nothing: self.nothing.clone(),
            #[cfg(test)]
            stats: EnvStats {
                active: self.meta.len(),
                closures: self.class_of.len(),
                classes: self.class.len(),
                meta_builds: self.stats.meta_builds,
                ..EnvStats::default()
            },
        };
        for (name, &(c, n)) in &self.class_of {
            if !self.meta.contains_key(name) {
                let seen = seen_from_outside(&self.nothing, n);
                EnvContract::grow(&mut t.class[c as usize].0, &seen);
            }
        }
        t
    }

    /// Shared immutable metadata for `body`, or `None` when the body contains no callable values.
    pub(super) fn meta_for(&self, body: &Body, tcx: &TyCtx) -> Option<Rc<BodyMeta>> {
        if self.set {
            return self.meta.get(&body.name).cloned();
        }
        active(body, tcx).then(|| Rc::new(BodyMeta::of(body, tcx)))
    }

    fn class_id(&mut self, k: String) -> u32 {
        let n = self.keys.len() as u32;
        let c = *self.keys.entry(k).or_insert(n);
        if c as usize == self.class.len() {
            self.class.push((Rc::new(EnvContract::default()), 0, false));
        }
        c
    }

    fn class_of_ty(&mut self, tcx: &TyCtx, t: TyId) -> u32 {
        if let Some(&c) = self.tys.get(&t) {
            return c;
        }
        let mut k = String::new();
        erase(tcx, t, &mut k, 0);
        let c = self.class_id(k);
        self.tys.insert(t, c);
        c
    }

    /// Commits one run's contract; grows the body and its signature class if wider.
    fn commit(&mut self, name: &str, c: EnvContract) {
        #[cfg(test)]
        {
            self.stats.commits += 1;
        }
        let next = self.tick + 1;
        let e = self.by.entry(name.to_string()).or_insert_with(|| (Rc::new(EnvContract::default()), 0));
        if EnvContract::grow(&mut e.0, &c) {
            e.1 = next;
            self.tick = next;
        }
        let body_contract = e.0.clone();
        if let Some(&(k, n)) = self.class_of.get(name) {
            let seen = seen_from_outside(&body_contract, n);
            let cls = &mut self.class[k as usize];
            if EnvContract::grow(&mut cls.0, &seen) {
                cls.1 = next;
                self.tick = next;
            }
        }
    }

    fn get(&self, name: &str) -> Option<Rc<EnvContract>> {
        if self.set && !self.meta.contains_key(name) {
            return Some(self.nothing.clone());
        }
        self.by.get(name).map(|e| e.0.clone())
    }
}

/// Folds a closure body's captures (`0..n`) into `From::Env` / `From::EnvRest` / `Into::Env` / `Key::Env` / `Key::EnvRest`.
pub(super) fn seen_from_outside(c: &EnvContract, n: usize) -> EnvContract {
    let map_from = |f: From| match f {
        From::Whole(i) if i < n => From::Env,
        From::Rest(i) | From::Glue(i) if i < n => From::EnvRest,
        From::Whole(i) => From::Whole(i - n),
        From::Rest(i) => From::Rest(i - n),
        From::Glue(i) => From::Glue(i - n),
        other => other,
    };
    let map_into = |t: Into| match t {
        Into::Arg(i) if i < n => Into::Env,
        Into::Arg(i) => Into::Arg(i - n),
        other => other,
    };
    // Calls moving values between captures are judged at the literal.
    let keeps = c.keeps.as_ref().map(|ks| {
        ks.iter()
            .map(|&(f, t)| (map_from(f), map_into(t)))
            .filter(|p| !matches!(p, (From::Env | From::EnvRest, Into::Env)))
            .collect()
    });
    let result = c.result.as_ref().map(|r| {
        let map_key = |&k: &Key| match k {
            Key::Param(i) if i < n => Key::Env,
            Key::Param(i) => Key::Param(i - n),
            Key::Rest(i) | Key::Glue(i) if i < n => Key::EnvRest,
            Key::Rest(i) => Key::Rest(i - n),
            Key::Glue(i) => Key::Glue(i - n),
            other => other,
        };
        let mut moves: BTreeSet<Key> = r.moves.iter().map(map_key).collect();
        let mut stays: BTreeSet<Key> = r.stays.iter().map(map_key).collect();
        if moves.remove(&Key::Env) {
            stays.insert(Key::Env);
        }
        Envs { moves, stays, refills: r.refills, legacy_local: false }
    });
    EnvContract { keeps, result, unmoved: c.unmoved }
}

/// Whether any contract read by `body` has grown since `body` last ran.
fn stale(tab: &mut Tab, body: &Body, tcx: &TyCtx) -> bool {
    let Some(&ran) = tab.ran.get(&body.name) else {
        return true;
    };
    if ran == tab.tick {
        return false;
    }
    for b in &body.blocks {
        for s in &b.stmts {
            if let StmtKind::Assign(_, Rvalue::Closure { function, .. }) = &s.kind {
                if tab.by.get(function.as_str()).is_some_and(|e| e.1 > ran) {
                    return true;
                }
            }
        }
        match b.term.as_ref().map(|t| &t.kind) {
            Some(TermKind::Call { callee, .. }) => {
                if tab.by.get(callee.as_str()).is_some_and(|e| e.1 > ran) {
                    return true;
                }
            }
            Some(TermKind::CallClosure { callee, .. }) => {
                if let Some(ty) = callee.place().and_then(|p| place_ty(body, tcx, p)) {
                    let c = tab.class_of_ty(tcx, ty);
                    if tab.class[c as usize].1 > ran {
                        return true;
                    }
                }
            }
            _ => {}
        }
    }
    false
}

/// Re-runs every active body whose contract inputs grew since its last run.
/// When `phase_b` is given, any re-run body is evicted from it so Phase C does not reuse a stale run.
pub(super) fn settle(
    order: &[&Body],
    tcx: &TyCtx,
    sums: &Summaries,
    mut phase_b: Option<&mut BTreeMap<String, (Run, bool)>>,
) -> Result<(), (String, certify::Uncertified)> {
    if order.is_empty() {
        return Ok(());
    }
    loop {
        let mut again = false;
        for b in order {
            if !stale(&mut sums.envs.borrow_mut(), b, tcx) {
                continue;
            }
            again = true;
            #[cfg(test)]
            {
                sums.envs.borrow_mut().stats.reruns += 1;
            }
            if let Some(pb) = phase_b.as_deref_mut() {
                pb.remove(&b.name);
            }
            run_with(b, tcx, None, sums, false).map_err(|u| (b.name.clone(), u))?;
        }
        if !again {
            return Ok(());
        }
        #[cfg(test)]
        {
            sums.envs.borrow_mut().stats.rounds += 1;
        }
    }
}

/// Records the outcome of one certified run: grows the contract while open.
pub(super) fn ran(cx: &Ctx<'_>, outs: &BTreeMap<usize, BlockOut>) {
    let mut tab = cx.sums.envs.borrow_mut();
    if !tab.open || !tab.set {
        return;
    }
    let mut c = EnvContract::default();
    for o in outs.values().filter_map(|o| o.env.as_deref()) {
        c.add(o);
    }
    let now = tab.tick;
    let name = &cx.body.name;
    tab.commit(name, c);
    tab.ran.insert(name.clone(), now);
}

/// Freezes all contracts after Phase C (or rollback).
pub(super) fn close(sums: &Summaries) {
    sums.envs.borrow_mut().open = false;
}

/// In PR 2, E2D findings are never emitted into production diagnostics.
/// Tests may install a collector via [`collect_e2d_guard`] to inspect the new judgment.
pub(super) fn filter(cx: &Ctx<'_>, found: &mut Found) {
    if !cx.env_active() {
        return;
    }
    #[cfg(test)]
    E2D_COLLECT.with(|slot| {
        if let Some(out) = slot.borrow_mut().as_mut() {
            for (b, si, m) in found.iter().filter(|f| f.2.starts_with("E2D")) {
                out.push((cx.body.name.clone(), *b, *si, m.clone()));
            }
        }
    });
    found.retain(|f| !f.2.starts_with("E2D"));
}

/// C5 per-body check for the frozen `EnvContract` (checks `keeps`, `result`, and `unmoved` separately).
pub(super) fn check_body_c5(body: &Body, sums: &Summaries, outs: &BTreeMap<usize, BlockOut>) -> Option<certify::Uncertified> {
    let tab = sums.envs.borrow();
    if !tab.set || tab.open || !tab.meta.contains_key(&body.name) {
        return None;
    }
    let mut got = EnvContract::default();
    for o in outs.values().filter_map(|o| o.env.as_deref()) {
        got.add(o);
    }
    let Some((exp, _)) = tab.by.get(&body.name) else {
        return Some(certify::Uncertified {
            rule: certify::Rule::C5,
            at: BlockId(0),
            to: None,
            what: format!("env contract missing for active body `{}`", body.name),
        });
    };
    if !exp.keeps_covers(&got) {
        return Some(certify::Uncertified {
            rule: certify::Rule::C5,
            at: BlockId(0),
            to: None,
            what: format!("env keeps contract for `{}` is not confirmed", body.name),
        });
    }
    if !exp.result_covers(&got) {
        return Some(certify::Uncertified {
            rule: certify::Rule::C5,
            at: BlockId(0),
            to: None,
            what: format!("env result contract for `{}` is not confirmed", body.name),
        });
    }
    if exp.unmoved < got.unmoved {
        return Some(certify::Uncertified {
            rule: certify::Rule::C5,
            at: BlockId(0),
            to: None,
            what: format!("env unmoved contract for `{}` is not confirmed", body.name),
        });
    }
    None
}

/// C5 program-level check for `Summaries::envs`: independently recomputes active bodies, closure membership,
/// capture counts, canonical signature classes, `tys`, `nothing`, `refills`, and class contract coverage.
pub(super) fn check_program_c5(
    unique: &BTreeMap<&str, &Body>,
    closure_bodies: &BTreeSet<&str>,
    sums: &Summaries,
    all_names_unique: bool,
    tcx: &TyCtx,
) -> Option<(String, certify::Uncertified)> {
    let fail = |name: &str, what: String| {
        Some((name.to_string(), certify::Uncertified { rule: certify::Rule::C5, at: BlockId(0), to: None, what }))
    };
    let tab = sums.envs.borrow();
    let first = unique.keys().next().copied().unwrap_or("");
    if let Some(k) = tab.by.keys().find(|k| !unique.contains_key(k.as_str())) {
        return fail(k, format!("env contract names uncertified body `{k}`"));
    }
    if let Some(k) = tab.class_of.keys().find(|k| !unique.contains_key(k.as_str())) {
        return fail(k, format!("env class_of names uncertified body `{k}`"));
    }
    if !all_names_unique {
        return None;
    }
    if !tab.set || tab.open {
        return fail(first, "env contracts must be initialized and frozen".into());
    }
    let inert = EnvContract::inert();
    if tab.nothing.as_ref() != &inert {
        return fail(first, "env inert contract does not match canonical inert contract".into());
    }
    let mut rc_memo = HashMap::new();
    let expected_active: BTreeSet<&str> = unique
        .iter()
        .filter(|(_, b)| active_memo(b, tcx, &mut rc_memo))
        .map(|(&n, _)| n)
        .collect();
    if tab.meta.len() != expected_active.len() || !tab.meta.keys().all(|k| expected_active.contains(k.as_str())) {
        return fail(first, "env active body metadata set does not match MIR".into());
    }
    if let Some(k) = tab.by.keys().find(|k| !expected_active.contains(k.as_str())) {
        return fail(k, format!("env contract present for inert body `{k}`"));
    }
    if let Some(&n) = expected_active.iter().find(|&&n| !tab.by.contains_key(n)) {
        return fail(n, format!("env contract missing for active body `{n}`"));
    }
    if tab.class_of.len() != closure_bodies.len() || !tab.class_of.keys().all(|k| closure_bodies.contains(k.as_str())) {
        return fail(first, "env class_of does not match closure bodies".into());
    }
    if tab.keys.len() != tab.class.len() {
        return fail(first, "env class keys length does not match class table".into());
    }
    let mut key_seen = vec![false; tab.class.len()];
    for (k, &c) in &tab.keys {
        let Some(slot) = key_seen.get_mut(c as usize) else {
            return fail(first, format!("env key `{k}` maps to out-of-range class index {c}"));
        };
        if std::mem::replace(slot, true) {
            return fail(first, format!("env key `{k}` shares duplicate class index {c}"));
        }
    }
    for (&ty, &c) in &tab.tys {
        let mut k = String::new();
        erase(tcx, ty, &mut k, 0);
        if tab.keys.get(&k) != Some(&c) {
            return fail(first, format!("env type mapping for {ty:?} does not match canonical class key"));
        }
    }
    let expected_refills: BTreeMap<String, BTreeSet<usize>> = closure_bodies
        .iter()
        .filter_map(|&n| {
            let rs = refills(unique.get(n)?);
            (!rs.is_empty()).then(|| (n.to_string(), rs))
        })
        .collect();
    if tab.refills != expected_refills {
        return fail(first, "env refills contract does not match closure bodies".into());
    }
    let mut recomputed: Vec<(EnvContract, bool)> = vec![(EnvContract::default(), false); tab.class.len()];
    for (name, &(c, n)) in &tab.class_of {
        let b = unique[name.as_str()];
        if n != b.env_modes.len() {
            return fail(name, format!("env capture count {n} for `{name}` does not match env_modes"));
        }
        let Some((params, ret)) = sig_of(b) else {
            return fail(name, format!("env closure `{name}` has no signature"));
        };
        if n > params.len() {
            return fail(name, format!("env capture count {n} exceeds parameter count for `{name}`"));
        }
        let Some(expected_key) = closure_class_key(tcx, &params, n, ret) else {
            return fail(name, format!("env capture count {n} exceeds parameter count for `{name}`"));
        };
        if tab.keys.get(&expected_key) != Some(&c) {
            return fail(name, format!("env class index {c} for `{name}` does not match canonical signature"));
        }
        let Some(slot) = recomputed.get_mut(c as usize) else {
            return fail(name, format!("env class index {c} out of range"));
        };
        slot.1 = true;
        let body_contract = if !expected_active.contains(name.as_str()) {
            &inert
        } else {
            match tab.by.get(name) {
                Some((e, _)) => e.as_ref(),
                None => return fail(name, format!("active closure `{name}` has no env contract")),
            }
        };
        slot.0.add(&seen_from_outside(body_contract, n));
    }
    for (i, ((exp, _, has_member), (got, got_member))) in tab.class.iter().zip(recomputed.iter()).enumerate() {
        if has_member != got_member || !exp.covers(got) {
            return fail(first, format!("env class {i} contract is not confirmed"));
        }
    }
    None
}

impl Envs {
    fn unknown() -> Self {
        Envs::stay(Key::Old)
    }

    fn stay(k: Key) -> Self {
        Envs { stays: BTreeSet::from([k]), ..Envs::default() }
    }

    pub(super) fn add(&mut self, o: &Envs) {
        self.moves.extend(o.moves.iter().copied());
        self.stays.extend(o.stays.iter().copied());
        self.refills |= o.refills;
        self.legacy_local |= o.legacy_local;
    }

    /// Strict product order `(moves ⊆, stays ⊆, refills <=)` matching `add` (join semilattice).
    /// Stronger than `moves ⊑ stays` so C5 forbids moving a key from `moves` to `stays` in `result`
    /// (which could shift keys across `From::Whole`/`From::Rest` when another key stays in `moves`);
    /// semantically, moving a key into `stays` only adds refusals.
    fn covers(&self, o: &Envs) -> bool {
        o.moves.is_subset(&self.moves) && o.stays.is_subset(&self.stays) && self.refills >= o.refills && self.legacy_local >= o.legacy_local
    }

    pub(super) fn keys(&self) -> impl Iterator<Item = Key> + '_ {
        self.moves.iter().chain(&self.stays).copied()
    }

    /// What a refilling closure body writes into a slot stays where the environment was (`mine`: an arena of this body).
    fn pin(&mut self, mine: impl Fn(Key) -> bool) {
        if self.refills || self.stays.iter().any(|k| is_rest(*k)) {
            let was: Vec<Key> = self.moves.iter().copied().filter(|k| mine(*k)).collect();
            self.stays.extend(was);
        }
    }

    /// `k` stops naming what it named.
    pub(super) fn forget(&mut self, k: Key) {
        if self.moves.remove(&k) | self.stays.remove(&k) {
            self.stays.insert(Key::Old);
        }
    }

    fn is_unknown(&self) -> bool {
        self.stays.contains(&Key::Old)
    }

    fn all_stay(&self) -> Self {
        Envs { moves: BTreeSet::new(), stays: self.keys().collect(), refills: self.refills, legacy_local: self.legacy_local }
    }
}

/// Propagates legacy `flocal_env*` provenance from `apply_gens` (removed in PR 4 alongside `flocal_env*`).
pub(super) fn mark_legacy_local(st: &mut S, l: Local) {
    if let Some(e) = st.envs.get_mut(&l) {
        if !e.legacy_local {
            Rc::make_mut(e).legacy_local = true;
        }
    } else {
        st.envs.insert(l, Rc::new(Envs { legacy_local: true, ..Envs::unknown() }));
    }
}

pub(super) fn join_envs(a: &BTreeMap<Local, EnvCell>, b: &BTreeMap<Local, EnvCell>) -> BTreeMap<Local, EnvCell> {
    if a.is_empty() && b.is_empty() {
        return BTreeMap::new();
    }
    let mut out = a.clone();
    for (l, e) in b {
        let x = out.entry(*l).or_insert_with(|| Rc::new(Envs::unknown()));
        if !Rc::ptr_eq(x, e) && x != e {
            Rc::make_mut(x).add(e);
        }
    }
    for (l, e) in &mut out {
        if !b.contains_key(l) && !e.is_unknown() {
            Rc::make_mut(e).stays.insert(Key::Old);
        }
    }
    out
}

impl Ctx<'_> {
    fn pos_of(&self, o: Own) -> Option<usize> {
        match o {
            Own::Param(l) | Own::SlotHome(l) => self.arg_pos(l),
            _ => None,
        }
    }

    pub(super) fn env_active(&self) -> bool {
        self.env_meta.is_some()
    }

    fn judged(&self) -> bool {
        !self.sums.envs.borrow().open
    }

    /// Whether `k` names an arena belonging to this body's lexical or scoped lifetime (used by `local_env` projection in PR 2).
    fn is_body_local_key(&self, k: Key) -> bool {
        match k {
            Key::At(Own::Lex(_)) | Key::Dead => true,
            Key::At(o @ Own::Dyn(_)) => self.scoped_parent(o).is_some(),
            _ => false,
        }
    }

    /// PR 2 projection replacing `S::local_env` while `flocal_env*` and `EnvHomes` stay until PR 4.
    pub(super) fn is_local_env(&self, st: &S, l: Local) -> bool {
        st.envs.get(&l).is_some_and(|e| e.legacy_local || e.keys().any(|k| self.is_body_local_key(k)))
    }

    /// `a` does not end before `b`, whatever later prolongs `b` (Lemma 1).
    fn env_outlives(&self, st: &S, a: Key, b: Key) -> bool {
        if matches!(a, Key::Dead | Key::Old) {
            return false;
        }
        if a == b {
            return true;
        }
        let lexical = |k: Key| match k {
            Key::At(Own::Lex(_)) => true,
            Key::At(o) => self.scoped_parent(o).is_some(),
            _ => false,
        };
        let own_b = match b {
            Key::At(o) => Some(o),
            _ => None,
        };
        match a {
            Key::At(Own::Root) => true,
            Key::At(Own::Sink | Own::CallerParent) | Key::Rest(_) | Key::Glue(_) => lexical(b),
            Key::Of(_) => false,
            Key::At(Own::Param(x) | Own::SlotHome(x)) => {
                lexical(b) || matches!(b, Key::At(Own::Param(y) | Own::SlotHome(y)) if x == y)
            }
            Key::At(Own::Lex(x)) => match own_b {
                Some(Own::Lex(y)) => self.nested(y, x),
                Some(ob) => self.scoped_parent(ob).is_some_and(|q| self.nested(q, x)),
                None => false,
            },
            Key::At(oa @ Own::Dyn(mut n)) => {
                let mut seen = BTreeSet::new();
                while seen.insert(n) {
                    match st.rooted.get(&n) {
                        Some(&Own::Dyn(m)) if own_b == Some(Own::Dyn(m)) => return true,
                        Some(&Own::Dyn(m)) => n = m,
                        Some(&o) => return self.env_outlives(st, Key::At(o), b),
                        None => break,
                    }
                }
                self.scoped_parent(oa).is_some_and(|q| match own_b {
                    Some(Own::Lex(y)) => self.nested(y, q),
                    Some(ob) => self.scoped_parent(ob).is_some_and(|p| self.nested(p, q)),
                    None => false,
                })
            }
            _ => false,
        }
    }

    fn holder(&self, st: &S, l: Local, region: RegionId) -> Option<Key> {
        if let Some(&h) = st.homed.get(&l) {
            return Some(Key::At(Own::Param(h)))
                .filter(|_| self.is_captured_param(h))
                .or_else(|| Self::owner_fact(st, h).map(Key::At));
        }
        match self.ident(&ArenaTarget::ObjectArena(l), region, st) {
            Ident::Cur(o) => Some(Key::At(o)),
            _ => {
                if let Some(meta) = &self.env_meta {
                    if let Some(&s) = meta.views.get(&l) {
                        return self.holder(st, s, region);
                    }
                }
                self.of_made.set(true);
                Some(Key::Of(l))
            }
        }
    }

    fn arena_key(&self, st: &S, a: &ArenaTarget, region: RegionId) -> Option<Key> {
        match (self.ident(a, region, st), a) {
            (Ident::Cur(o), _) => Some(Key::At(o)),
            (_, ArenaTarget::ObjectArena(l)) => self.holder(st, *l, region),
            _ => None,
        }
    }

    fn owner_env(&self, st: &S, l: Local, region: RegionId) -> Envs {
        let ty = self.body.local(l).map(|d| self.tcx.deref_ty(d.ty));
        let inner = ty.map(|t| {
            if self.tcx.is_nullable(t) {
                self.tcx.data(t).children().into_iter().next().unwrap_or(t)
            } else {
                t
            }
        });
        let copied = ty.is_some_and(|t| {
            self.tcx.is_vec(t) && self.tcx.vec_elem(t).is_some_and(|e| self.is_plain(e))
                || self.tcx.is_nullable(t) && inner.is_some_and(|i| self.is_plain(i))
        });
        let leaf = ty.is_some_and(|t| self.leaf(t) || self.whole(st, l, t));
        match self.holder(st, l, region) {
            Some(k) if ty.is_some_and(|t| self.tcx.vec_elem(t).is_some_and(|e| self.tcx.is_callable(e))) => {
                self.read_out(st, Some(k))
            }
            Some(k) if copied => Envs { moves: BTreeSet::from([k]), ..Envs::default() },
            Some(k) if ty.is_some_and(|t| self.tcx.is_nullable(t)) && inner.is_some_and(|i| self.tcx.is_callable(i) || self.leaf(i)) => {
                self.read_out(st, Some(k))
            }
            Some(k @ Key::At(Own::Dyn(n))) if self.unscoped.contains(&n) => {
                if leaf {
                    return Envs { moves: BTreeSet::from([k]), ..Envs::default() };
                }
                match Self::chain(st, n, &mut BTreeSet::new()) {
                    Some(ends) => Envs {
                        moves: BTreeSet::from([k]),
                        stays: ends.into_iter().map(Key::At).collect(),
                        refills: false,
                        legacy_local: false,
                    },
                    None => Envs::unknown(),
                }
            }
            Some(k @ Key::At(Own::Param(p))) if self.arg_pos(p).is_some() && ty.is_some_and(|t| self.tcx.holds_object(t) && !self.tcx.is_vec(t)) => {
                Envs { moves: BTreeSet::from([k]), stays: self.arg_pos(p).map(Key::Glue).into_iter().collect(), refills: false, legacy_local: false }
            }
            Some(k) => Envs::stay(k),
            None => Envs::unknown(),
        }
    }

    fn is_plain(&self, t: TyId) -> bool {
        !crate::mir::plan::carries(self.tcx, t)
            || self.tcx.is_managed_ref(t)
            || (!self.tcx.holds_object(t)
                && !self.tcx.is_callable(t)
                && !self.tcx.data(t).children().into_iter().any(|c| !self.is_plain(c)))
    }

    /// Every field that leads anywhere is proven to be in the object's own arena, and leads no further (R4).
    fn whole(&self, st: &S, l: Local, t: TyId) -> bool {
        let (Some(site), Some(o)) = (Self::site_of(st, l), Self::owner_fact(st, l)) else {
            return false;
        };
        let Some(fs) = crate::mono::class_instance_name(self.tcx, t).and_then(|n| self.body.classes.get(&n)) else {
            return false;
        };
        let class = self.holder_class(&Place { local: l, proj: vec![Proj::Field(0)] });
        fs.iter().enumerate().all(|(k, &f)| {
            let k = k as u32;
            self.is_plain(f)
                || self.is_fun(f) && !self.is_opt(f)
                || (self.leaf(f)
                    && st.fo.get(&(site, k)).is_some_and(|&c| self.env_outlives(st, Key::At(c), Key::At(o)))
                    && !st.fo_old.contains(&(site, k))
                    && !self.field_may_be_poisoned(st, l, &class, k))
        })
    }

    /// A class or enum none of whose fields leads anywhere.
    fn leaf(&self, t: TyId) -> bool {
        let name = crate::mono::class_instance_name(self.tcx, t).or_else(|| crate::mono::enum_instance_name(self.tcx, t));
        name.and_then(|n| self.body.classes.get(&n)).is_some_and(|fs| {
            fs.iter().all(|&f| !may_hold(self.body, self.tcx, f, |c, t| !c.is_managed_ref(t) && (c.holds_object(t) || c.vec_elem(t).is_some())))
        })
    }

    fn is_fun(&self, t: TyId) -> bool {
        self.tcx.is_callable(t) || self.is_opt(t)
    }

    fn is_opt(&self, t: TyId) -> bool {
        self.tcx.is_nullable(t) && self.tcx.data(t).children().into_iter().any(|c| self.tcx.is_callable(c))
    }

    fn opt(&self, l: Local) -> bool {
        self.body.local(l).is_some_and(|d| self.is_opt(d.ty))
    }

    /// What must stay alive for the value in `p`.
    fn env_of(&self, st: &S, p: &Place, region: RegionId) -> Envs {
        let Some(t) = self.place_ty(p) else { return Envs::unknown() };
        if self.is_plain(t) {
            return Envs::default();
        }
        if p.is_bare() && self.is_fun(t) {
            let mut e = st.envs.get(&p.local).map_or_else(Envs::unknown, |e| (**e).clone());
            if self.by_address.contains(&p.local) {
                if let Some(d) = self.body.local(p.local) {
                    e.stays.insert(Key::At(if d.kind == LocalKind::Arg { Own::Param(p.local) } else { self.eff(d.region) }));
                }
            }
            return e;
        }
        if self.is_fun(t) {
            return match st.envs.get(&p.local) {
                Some(e) if self.opt(p.local) => (**e).clone(),
                Some(e) => e.all_stay(),
                None => self.read_out_place(st, p, region),
            };
        }
        if let Some(e) = st.envs.get(&p.local) {
            return (**e).clone();
        }
        self.owner_env(st, p.local, region)
    }

    pub(super) fn env_entry(&self, st: &mut S) {
        for (i, d) in self.body.locals.iter().enumerate() {
            if d.kind == LocalKind::Arg && self.is_fun(d.ty) {
                let l = Local(i as u32);
                st.envs.insert(
                    l,
                    Rc::new(Envs {
                        moves: BTreeSet::from([Key::At(Own::Param(l))]),
                        stays: self.arg_pos(l).map(Key::Rest).into_iter().collect(),
                        refills: false,
                        legacy_local: false,
                    }),
                );
            }
        }
    }

    /// Operand a callee may read a closure out of (also through a managed reference).
    fn env_seen(&self, st: &S, p: &Place, region: RegionId) -> Envs {
        let Some(t) = self.place_ty(p) else { return Envs::unknown() };
        if self.tcx.is_managed_ref(t) && self.env_active() {
            if !reaches_callable(self.body, self.tcx, self.tcx.deref_ty(t))
                && !self.tcx.data(t).children().into_iter().any(|c| reaches_callable(self.body, self.tcx, c))
            {
                return Envs::default();
            }
            let tg = self.place_targets(st, p);
            return Envs {
                stays: tg
                    .iter()
                    .map(|&o| match o {
                        Own::RefArg(_) => Key::At(Own::Param(p.local)),
                        Own::AnyScoped | Own::NotScoped | Own::Fresh => Key::Old,
                        other => Key::At(other),
                    })
                    .collect(),
                ..Envs::default()
            };
        }
        self.env_of(st, p, region)
    }

    /// What a copy of the value in `a` (or of anything read out of it) does not move.
    fn rest_of(&self, st: &S, a: &Operand, x: &Envs) -> Envs {
        if a.place().and_then(|p| self.place_ty(p)).is_some_and(|t| self.is_fun(t)) {
            let mut stays = x.stays.clone();
            if x.refills {
                stays.extend(x.moves.iter().copied());
            }
            return Envs { moves: BTreeSet::new(), stays, refills: x.refills, legacy_local: false };
        }
        let mut stays: BTreeSet<Key> = x.keys().filter_map(|k| match k { Key::At(o) => self.pos_of(o), _ => None }).map(Key::Rest).collect();
        if st.unmoved {
            stays.extend(x.keys());
        } else {
            stays.extend(x.stays.iter().copied().filter(|&k| is_rest(k) || k == Key::Old));
        }
        Envs { moves: BTreeSet::new(), stays, refills: st.unmoved, legacy_local: false }
    }

    /// A closure read out of a holder in `h` (Lemma 2).
    fn read_out(&self, st: &S, h: Option<Key>) -> Envs {
        let Some(h) = h else { return Envs::unknown() };
        let mut stays: BTreeSet<Key> = match h { Key::At(o) => self.pos_of(o), _ => None }.map(Key::Rest).into_iter().collect();
        if st.unmoved {
            stays.insert(h);
        }
        Envs { moves: BTreeSet::from([h]), stays, refills: st.unmoved, legacy_local: false }
    }

    /// Reads a callable from holder place `p`, keeping legacy `flocal_env*` provenance until PR 4 enforces N12 at stores.
    fn read_out_place(&self, st: &S, p: &Place, region: RegionId) -> Envs {
        let mut e = self.read_out(st, self.holder(st, p.local, region));
        if self.has_local_env(st, p) {
            e.legacy_local = true;
        }
        e
    }

    fn env_op(&self, st: &S, o: &Operand, region: RegionId) -> Envs {
        o.place().map_or_else(Envs::default, |p| self.env_of(st, p, region))
    }

    fn note(&self, f: From, t: Into) {
        let mut cur = self.cur.borrow_mut();
        if let Some(ks) = &mut cur.env.get_or_insert_with(|| Box::new(EnvContract::default())).keeps {
            ks.insert((f, t));
        }
    }

    /// Records that `e` enters a holder living in `holder` (`None`: anywhere).
    /// Every key must outlive `holder`, enter the contract, or be refused (PR 2: test-only judgment).
    fn env_kept(&self, st: &mut S, e: &Envs, holder: Option<Key>, what: &dyn Fn() -> String, rep: &mut Report, si: Option<usize>) {
        if e.refills || e.stays.iter().any(|&k| !is_rest(k) && k != Key::At(Own::Root)) {
            st.unmoved = true;
        }
        for k in e.keys() {
            if holder.map_or(k == Key::At(Own::Root), |h| self.env_outlives(st, k, h)) {
                continue;
            }
            let to = match holder {
                None => Some(Into::Anywhere),
                Some(Key::At(Own::Sink)) => Some(Into::Sink),
                Some(Key::At(h)) => self.pos_of(h).map(Into::Arg),
                Some(_) => None,
            };
            let from = match k {
                Key::Rest(i) => Some(From::Rest(i)),
                Key::Glue(i) => Some(From::Glue(i)),
                Key::At(o) => self.pos_of(o).map(From::Whole),
                _ => None,
            };
            if let (Some(f), Some(t)) = (from, to) {
                if let (From::Rest(i), Into::Arg(j)) = (f, t) {
                    if i == j {
                        continue;
                    }
                }
                self.note(f, t);
                continue;
            }
            if self.judged() {
                rep(si, format!("E2D short: {}: {k:?} can end before {holder:?}", what()));
            }
        }
    }

    fn env_used(&self, e: &Envs, what: &str, rep: &mut Report, si: Option<usize>) {
        if self.judged() && e.keys().any(|k| k == Key::Dead) {
            rep(si, format!("E2D dead: {what}: {e:?}"));
        }
    }

    /// What a call returns under contract `k` (`None` or missing `result` = conservative bound).
    #[allow(clippy::too_many_arguments)]
    fn result_of(&self, k: Option<&EnvContract>, args: &[ArgEnv], callee: Option<&Envs>, sink: Option<Key>, leaf: bool, clos: bool) -> Envs {
        let mut e = Envs::default();
        let Some(res) = k.and_then(|c| c.result.as_ref()) else {
            if leaf {
                if let Some(Key::At(Own::Dyn(n))) = sink {
                    if self.unscoped.contains(&n) {
                        e.moves.insert(Key::At(Own::Dyn(n)));
                    }
                }
            }
            if e.moves.is_empty() {
                e.stays.insert(sink.unwrap_or(Key::Old));
            }
            if clos {
                e.refills = true;
                e.moves.extend(sink);
            }
            for (x, r, _, _) in args {
                if leaf {
                    e.add(x);
                } else {
                    e.add(&x.all_stay());
                    e.add(r);
                }
            }
            if let Some(c) = callee {
                e.add(&c.all_stay());
            }
            return e;
        };
        for (set, mv) in [(&res.moves, true), (&res.stays, false)] {
            for &key in set {
                let put = |e: &mut Envs, k: Key| {
                    if mv {
                        e.moves.insert(k);
                    } else {
                        e.stays.insert(k);
                    }
                };
                match key {
                    Key::At(Own::Sink) => put(&mut e, sink.unwrap_or(Key::Old)),
                    Key::Env => {
                        if let Some(c) = callee {
                            e.add(&c.all_stay());
                        }
                    }
                    Key::Param(i) => {
                        if let Some((x, _, _, _)) = args.get(i) {
                            e.refills |= x.refills;
                            for &o in if x.moves.is_empty() { &x.stays } else { &x.moves } {
                                if o == Key::Old {
                                    e.stays.insert(Key::Old);
                                } else {
                                    put(&mut e, o);
                                }
                            }
                            if !mv {
                                e.stays.extend(x.stays.iter().copied());
                            }
                        }
                    }
                    Key::EnvRest => {
                        if let Some(c) = callee {
                            e.refills |= c.refills;
                            e.stays.extend(c.stays.iter().copied());
                        }
                    }
                    Key::Glue(i) => {
                        if let Some(a) = args.get(i) {
                            e.add(&a.3);
                        }
                    }
                    Key::Rest(i) => {
                        if let Some((_, r, _, _)) = args.get(i) {
                            e.add(r);
                        }
                    }
                    other => {
                        e.stays.insert(other);
                    }
                }
            }
        }
        e.refills |= res.refills;
        e
    }

    #[allow(clippy::too_many_arguments)]
    fn call_pairs(
        &self,
        st: &mut S,
        k: Option<&EnvContract>,
        ops: &[Operand],
        args: &[ArgEnv],
        callee: Option<&Envs>,
        sink: Option<Key>,
        name: &str,
        region: RegionId,
        rep: &mut Report,
    ) {
        let Some(keeps) = k.and_then(|c| c.keeps.as_ref()) else {
            st.unmoved = true;
            for (i, (x, _, _, _)) in args.iter().enumerate() {
                if x.keys().next().is_some() {
                    self.env_kept(st, &x.all_stay(), None, &|| format!("argument {i} of {name}, of which nothing is known"), rep, None);
                }
            }
            return;
        };
        st.unmoved |= k.is_some_and(|c| c.unmoved);
        for &(f, t) in keeps {
            let x = match f {
                From::Whole(i) => args.get(i).map(|a| {
                    if a.2 || !a.0.moves.is_empty() {
                        Envs { moves: a.0.moves.clone(), stays: BTreeSet::new(), refills: false, legacy_local: false }
                    } else {
                        a.0.clone()
                    }
                }),
                From::Rest(i) => args.get(i).map(|a| a.1.clone()),
                From::Glue(i) => args.get(i).map(|a| a.3.clone()),
                From::Env => callee.map(Envs::all_stay),
                From::EnvRest => callee.map(|c| Envs { moves: BTreeSet::new(), stays: c.stays.clone(), refills: false, legacy_local: false }),
            };
            let Some(x) = x else { continue };
            let what = || format!("{f:?} -> {t:?} of {name}");
            match t {
                Into::Anywhere => self.env_kept(st, &x, None, &what, rep, None),
                Into::Sink => self.env_kept(st, &x, sink, &what, rep, None),
                Into::Arg(j) => {
                    let h = ops.get(j).and_then(Operand::place).map(|p| {
                        if self.place_ty(p).is_some_and(|ty| self.tcx.is_managed_ref(ty)) {
                            Key::Old
                        } else {
                            self.holder(st, p.local, region).unwrap_or(Key::Old)
                        }
                    });
                    self.env_kept(st, &x, Some(h.unwrap_or(Key::Old)), &what, rep, None);
                }
                Into::Env => {
                    for h in callee.map(|c| c.keys().collect::<Vec<_>>()).unwrap_or_default() {
                        self.env_kept(st, &x, Some(h), &what, rep, None);
                    }
                }
            }
        }
    }

    fn args_of(&self, st: &S, args: &[Operand], region: RegionId) -> Vec<ArgEnv> {
        args.iter()
            .map(|a| {
                let x = a.place().map_or_else(Envs::default, |p| self.env_seen(st, p, region));
                let r = self.rest_of(st, a, &x);
                let g = a
                    .place()
                    .filter(|p| self.place_ty(p).is_some_and(|t| self.tcx.holds_object(t) && !self.is_fun(t)))
                    .map_or_else(Envs::default, |p| Envs { moves: BTreeSet::new(), stays: self.env_of(st, p, region).stays, refills: false, legacy_local: false });
                let is_call = a.place().is_some_and(|p| self.place_ty(p).is_some_and(|t| self.is_fun(t)));
                (x, r, is_call, g)
            })
            .collect()
    }

    pub(super) fn env_stmt(&self, st: &mut S, s: &Statement, si: usize, rep: &mut Report) -> Option<(Local, Envs)> {
        let region = s.region;
        let at = Some(si);
        let to = |st: &mut S, dst: &Place, e: Envs, rep: &mut Report| -> Option<(Local, Envs)> {
            if dst.is_bare() {
                if self.by_address.contains(&dst.local) {
                    let h = self.body.local(dst.local).map(|d| {
                        Key::At(if d.kind == LocalKind::Arg { Own::SlotHome(dst.local) } else { self.eff(d.region) })
                    });
                    self.env_kept(st, &e, h, &|| "write of an exposed variable".into(), rep, at);
                }
                return Some((dst.local, e));
            }
            if self.opt(dst.local) {
                let mut x = st.envs.get(&dst.local).map_or_else(Envs::unknown, |e| (**e).clone());
                let mut e = e;
                e.pin(|k| match k { Key::At(o) => self.pos_of(o).is_none(), _ => true });
                x.add(&e);
                st.envs.insert(dst.local, Rc::new(x));
                return None;
            }
            let h = self.holder(st, dst.local, region);
            self.env_kept(st, &e, h, &|| "field store".into(), rep, at);
            None
        };
        let fun = |p: &Place| self.place_ty(p).is_some_and(|t| self.is_fun(t));
        match &s.kind {
            StmtKind::RegionExit(r) | StmtKind::RegionReset { region: r, .. } => {
                if st.envs.is_empty() {
                    return None;
                }
                #[cfg(test)]
                ENV_REGION_EXIT_RUNS.with(|c| c.set(c.get() + 1));
                let dies = |k: Key| -> bool {
                    match k {
                        Key::Old | Key::Of(_) => true,
                        Key::At(Own::Dyn(n)) if self.unscoped.contains(&n) => {
                            Self::chain(st, n, &mut BTreeSet::new()).is_none_or(|ends| ends.iter().any(|&o| self.dies_with(o, *r)))
                        }
                        Key::At(o) => self.dies_with(o, *r),
                        Key::Dead | Key::Param(_) | Key::Rest(_) | Key::Glue(_) | Key::Env | Key::EnvRest => false,
                    }
                };
                let hit: Vec<(Local, Key)> = st
                    .envs
                    .iter()
                    .flat_map(|(&l, e)| {
                        e.keys()
                            .filter(|&k| {
                                #[cfg(test)]
                                ENV_REGION_SCANS.with(|c| c.set(c.get() + 1));
                                k != Key::Dead && dies(k)
                            })
                            .map(move |k| (l, k))
                    })
                    .collect();
                for (l, k) in hit {
                    if let Some(e) = st.envs.get_mut(&l) {
                        let e = Rc::make_mut(e);
                        if e.moves.remove(&k) {
                            e.moves.insert(Key::Dead);
                        }
                        if e.stays.remove(&k) {
                            e.stays.insert(Key::Dead);
                        }
                    }
                }
                None
            }
            StmtKind::ArenaCreateDynamic { dst, .. } => {
                let target = Key::At(Own::Dyn(*dst));
                for e in st.envs.values_mut() {
                    if e.moves.contains(&target) || e.stays.contains(&target) {
                        Rc::make_mut(e).forget(target);
                    }
                }
                None
            }
            StmtKind::Assign(dst, Rvalue::Closure { function, captures, arena, modes, .. }) => {
                if captures.is_empty() {
                    return to(st, dst, Envs::default(), rep);
                }
                let own = self.arena_key(st, arena, region).unwrap_or(Key::Old);
                let by_addr = modes.contains(&CaptureMode::ByAddress);
                let slot = |p: &Place| {
                    self.body.local(p.local).map_or(Key::Old, |d| {
                        Key::At(if d.kind == LocalKind::Arg { Own::Param(p.local) } else { self.eff(d.region) })
                    })
                };
                let mut e = Envs::default();
                let caps: Vec<Envs> = captures
                    .iter()
                    .zip(modes)
                    .map(|(c, m)| match c.place() {
                        None => Envs::default(),
                        Some(p) if *m == CaptureMode::ByAddress => Envs::stay(slot(p)),
                        Some(p) => self.env_of(st, p, region),
                    })
                    .collect();
                for c in &caps {
                    e.add(c);
                }
                e.moves.insert(own);
                let has_refill = self.sums.envs.borrow().refills.get(function).is_some_and(|r| {
                    r.iter().any(|&i| {
                        modes.get(i) != Some(&CaptureMode::ByAddress)
                            && captures.get(i).and_then(Operand::place).and_then(|p| self.place_ty(p)).is_some_and(|t| {
                                !self.is_plain(t)
                                    && !self.tcx.is_callable(t)
                                    && (self.tcx.is_nullable(t) || crate::mono::class_instance_name(self.tcx, t).is_none())
                            })
                    })
                });
                if has_refill {
                    e.refills = true;
                }
                if by_addr {
                    e = e.all_stay();
                }
                let (k, open) = {
                    let t = self.sums.envs.borrow();
                    (t.get(function).filter(|c| c.keeps.is_some()), t.open)
                };
                match k {
                    None if open => {}
                    None => {
                        for (i, c) in caps.iter().enumerate() {
                            self.env_kept(st, &c.all_stay(), None, &|| format!("capture {i} of {function}, of which nothing is known"), rep, at);
                        }
                    }
                    Some(k) => {
                        for &(f, t) in k.keeps.as_ref().expect("checked above") {
                            let (From::Whole(i) | From::Rest(i) | From::Glue(i)) = f else { continue };
                            let Into::Arg(j) = t else {
                                if t == Into::Anywhere && i < captures.len() {
                                    self.env_kept(st, &caps[i], None, &|| format!("{f:?} -> {t:?} of {function}"), rep, at);
                                }
                                continue;
                            };
                            if i >= captures.len() || j >= captures.len() {
                                continue;
                            }
                            let Some(p) = captures[j].place() else { continue };
                            let ty = self.place_ty(p);
                            let h = if modes[j] == CaptureMode::ByAddress && ty.is_some_and(|t| self.tcx.is_homed(t)) {
                                slot(p)
                            } else if ty.is_some_and(|t| self.is_fun(t)) {
                                own
                            } else {
                                self.holder(st, p.local, region).unwrap_or(Key::Old)
                            };
                            let mut c = captures[i].place().map_or_else(|| caps[i].clone(), |p| {
                                if self.place_ty(p).is_some_and(|t| self.tcx.is_managed_ref(t)) {
                                    self.env_seen(st, p, region)
                                } else if modes[i] == CaptureMode::ByAddress {
                                    let mut c = self.env_of(st, p, region);
                                    c.stays.insert(slot(p));
                                    c
                                } else {
                                    caps[i].clone()
                                }
                            });
                            c = match f {
                                From::Glue(_) => Envs { moves: BTreeSet::new(), stays: c.stays, refills: false, legacy_local: false },
                                From::Rest(_) => self.rest_of(st, &captures[i], &c),
                                _ if modes[i] != CaptureMode::ByAddress && captures[i].place().is_some_and(fun) => {
                                    Envs { moves: c.moves, stays: BTreeSet::new(), refills: false, legacy_local: false }
                                }
                                _ => c,
                            };
                            self.env_kept(st, &c, Some(h), &|| format!("capture {i} -> {j} of {function}"), rep, at);
                        }
                    }
                }
                to(st, dst, e, rep)
            }
            StmtKind::Alloc { dst, arena, .. } if dst.is_bare() && self.opt(dst.local) => {
                let a = self.arena_key(st, arena, region).unwrap_or(Key::Old);
                let mut e = Envs::default();
                if a == Key::Old {
                    e.stays.insert(a);
                } else {
                    e.moves.insert(a);
                }
                Some((dst.local, e))
            }
            StmtKind::Assign(dst, Rvalue::Use(op))
                if !dst.is_bare()
                    && self.body.local(dst.local).is_some_and(|d| self.tcx.is_nullable(d.ty) && !self.is_plain(d.ty) && !self.is_opt(d.ty))
                    && op.place().and_then(|p| self.place_ty(p)).is_some_and(|t| self.tcx.holds_object(t)) =>
            {
                let mut e = self.env_op(st, op, region);
                match self.holder(st, dst.local, region) {
                    Some(k) if !matches!(k, Key::Old | Key::Of(_)) => {
                        e.moves.insert(k);
                    }
                    _ => {
                        e.stays.insert(Key::Old);
                    }
                }
                Some((dst.local, e))
            }
            StmtKind::Assign(dst, Rvalue::Use(op)) if fun(dst) => {
                let e = self.env_op(st, op, region);
                to(st, dst, e, rep)
            }
            StmtKind::Move { dst, src }
                if fun(dst)
                    && src.is_bare()
                    && self.arg_pos(src.local).is_some_and(|i| self.body.env_modes.get(i) == Some(&CaptureMode::InPlace)) =>
            {
                let e = self.env_of(st, src, region);
                st.envs.insert(src.local, Rc::default());
                to(st, dst, e, rep)
            }
            StmtKind::Move { dst, src } | StmtKind::Borrow { dst, src, .. } if fun(dst) => {
                let e = self.env_of(st, src, region);
                to(st, dst, e, rep)
            }
            StmtKind::CopyInto { dst, src, arena } if fun(dst) => {
                let mut e = self.env_of(st, src, region);
                self.env_used(&e, "copied", rep, at);
                let to_caller = *arena == ArenaTarget::ResultSink
                    || (self.place_ty(src).is_some_and(|t| self.tcx.is_callable(t))
                        && matches!(self.ident(arena, region, st), Ident::Cur(Own::SlotHome(_))));
                if to_caller {
                    e.legacy_local = false;
                }
                if e.keys().next().is_some() {
                    let is_fresh_slot = src.is_bare() && self.env_meta.as_ref().is_some_and(|m| m.slots.contains(&src.local));
                    if !is_fresh_slot {
                        e.pin(|k| match k { Key::At(o) => self.pos_of(o).is_none(), _ => true });
                    }
                    e.moves.clear();
                    match self.ident(arena, region, st) {
                        Ident::Cur(o) => {
                            e.moves.insert(Key::At(o));
                        }
                        _ => {
                            e.stays.insert(Key::Old);
                        }
                    }
                }
                to(st, dst, e, rep)
            }
            StmtKind::CopyInto { dst, src, arena }
                if dst.is_bare() && self.place_ty(src).is_some_and(|t| self.tcx.is_vec(t) || self.tcx.is_nullable(t)) =>
            {
                let a = self.arena_key(st, arena, region)?;
                let t = self.place_ty(src)?;
                if self.tcx.data(t).children().into_iter().all(|c| self.is_plain(c)) {
                    return Some((dst.local, Envs { moves: BTreeSet::from([a]), ..Envs::default() }));
                }
                if reaches_callable(self.body, self.tcx, t) {
                    let x = self.env_of(st, src, region);
                    let r = self.rest_of(st, &Operand::Copy(src.clone()), &x);
                    self.env_kept(st, &r, Some(a), &|| "copy of a container".into(), rep, at);
                }
                None
            }
            StmtKind::Assign(dst, Rvalue::Use(Operand::Copy(src) | Operand::Move(src) | Operand::Reborrow(src)))
            | StmtKind::Move { dst, src }
            | StmtKind::Borrow { dst, src, .. }
                if dst.is_bare() && src.is_bare() && st.envs.contains_key(&src.local) =>
            {
                Some((dst.local, (*st.envs[&src.local]).clone()))
            }
            StmtKind::Intrinsic { dst: Some(dst), op: IntrinsicOp::SlotLoad | IntrinsicOp::SlotTake, args, .. } if fun(dst) => {
                let o = args.first().and_then(Operand::place).and_then(|p| self.read(st, region, p)).map(Key::At);
                let e = self.read_out(st, o);
                to(st, dst, e, rep)
            }
            StmtKind::Intrinsic { op: IntrinsicOp::SlotStore, args, .. }
                if args.get(2).and_then(Operand::place).is_some_and(|p| {
                    self.place_ty(p).is_some_and(|t| !self.is_plain(t) && reaches_callable(self.body, self.tcx, t))
                }) =>
            {
                let e = self.env_op(st, &args[2], region);
                let h = args[0].place().and_then(|p| self.read(st, region, p)).map(Key::At);
                self.env_kept(st, &e, Some(h.unwrap_or(Key::Old)), &|| "SlotStore".into(), rep, at);
                None
            }
            StmtKind::Assign(dst, _) | StmtKind::Intrinsic { dst: Some(dst), .. } if dst.is_bare() && fun(dst) => {
                Some((dst.local, Envs::unknown()))
            }
            _ => None,
        }
    }

    pub(super) fn env_term(&self, st: &mut S, t: &Terminator, rep: &mut Report) -> Vec<(Local, Envs)> {
        let region = t.region;
        let fun = |p: &Place| self.place_ty(p).is_some_and(|t| self.is_fun(t));
        let sink_of = |st: &S, hidden: &[ArenaTarget]| {
            hidden.last().map_or_else(
                || Some(Key::At(self.eff(region))),
                |h| match self.ident(h, region, st) {
                    Ident::Cur(o) => Some(Key::At(o)),
                    _ => Some(Key::Old),
                },
            )
        };
        match &t.kind {
            TermKind::Return => {
                for (i, d) in self.body.locals.iter().enumerate() {
                    let l = Local(i as u32);
                    if d.kind == LocalKind::Arg && self.is_captured_param(l) && self.is_fun(d.ty) {
                        if let Some(e) = st.envs.get(&l).map(|e| (**e).clone()) {
                            self.env_kept(st, &e, Some(Key::At(Own::SlotHome(l))), &|| format!("left in captured _{i}"), rep, None);
                        }
                    }
                }
                let ret = Place::local(self.body.ret);
                if self.body.local(self.body.ret).is_some_and(|d| !self.is_plain(d.ty)) {
                    let e = self.env_of(st, &ret, region);
                    let map_key = |k: Key, rep: &mut Report| -> Key {
                        match k {
                            Key::Rest(_) | Key::Glue(_) | Key::Param(_) => k,
                            Key::At(o) if self.pos_of(o).is_some() => Key::Param(self.pos_of(o).expect("checked above")),
                            _ if self.env_outlives(st, k, Key::At(Own::Sink)) => Key::At(Own::Sink),
                            _ if fun(&ret) => {
                                if self.judged() {
                                    rep(None, format!("E2D returned: {k:?} {e:?}"));
                                }
                                Key::At(Own::Sink)
                            }
                            _ => Key::Old,
                        }
                    };
                    let mut r = Envs {
                        moves: e.moves.iter().map(|&k| map_key(k, rep)).collect(),
                        stays: e.stays.iter().map(|&k| map_key(k, rep)).collect(),
                        refills: e.refills,
                        legacy_local: false,
                    };
                    if r.moves.remove(&Key::Old) {
                        r.stays.insert(Key::Old);
                    }
                    let mut cur = self.cur.borrow_mut();
                    let out = cur.env.get_or_insert_with(|| Box::new(EnvContract::default()));
                    match &mut out.result {
                        Some(res) => res.add(&r),
                        None => {}
                    }
                }
                self.cur.borrow_mut().env.get_or_insert_with(|| Box::new(EnvContract::default())).unmoved |= st.unmoved;
                vec![]
            }
            TermKind::Call { callee, args, hidden, dest, .. } => {
                let envs = self.args_of(st, args, region);
                for x in &envs {
                    if x.2 {
                        self.env_used(&x.0, "passed", rep, None);
                    }
                }
                let (k, open) = {
                    let t = self.sums.envs.borrow();
                    (t.get(callee), t.open)
                };
                let k = if open { Some(k.unwrap_or_default()) } else { k };
                self.env_called(st, k.as_deref(), args, &envs, None, sink_of(st, hidden), callee, dest, region, rep)
            }
            TermKind::CallClosure { callee, args, hidden, dest, .. } => {
                let c = self.env_op(st, callee, region);
                self.env_used(&c, "called", rep, None);
                let envs = self.args_of(st, args, region);
                for x in &envs {
                    if x.2 {
                        self.env_used(&x.0, "passed to a closure", rep, None);
                    }
                }
                let known = callee
                    .place()
                    .filter(|p| p.is_bare())
                    .and_then(|p| self.env_meta.as_ref()?.lits.get(&p.local).cloned());
                let (k, open) = {
                    let mut t = self.sums.envs.borrow_mut();
                    match known {
                        Some(f) => (
                            t.get(&f).map(|e| Rc::new(seen_from_outside(&e, t.class_of.get(&f).map_or(0, |c| c.1)))),
                            t.open,
                        ),
                        None => (
                            callee.place().and_then(|p| self.place_ty(p)).and_then(|ty| {
                                if !t.set {
                                    return None;
                                }
                                let ci = t.class_of_ty(self.tcx, ty);
                                let (ref contract, _, has_member) = t.class[ci as usize];
                                has_member.then(|| contract.clone())
                            }),
                            // A memberless class (or `!t.set`) can never gain members while open; treat it as unknown (`None`) in both phases.
                            false,
                        ),
                    }
                };
                let k = if open { Some(k.unwrap_or_default()) } else { k };
                self.env_called(st, k.as_deref(), args, &envs, Some(&c), sink_of(st, hidden), "a closure", dest, region, rep)
            }
            TermKind::Match { arms, .. } => arms
                .iter()
                .flat_map(|a| &a.bindings)
                .filter(|(d, _)| fun(&Place::local(*d)))
                .map(|(d, p)| {
                    (
                        *d,
                        match st.envs.get(&p.local) {
                            Some(e) if self.opt(p.local) => (**e).clone(),
                            Some(e) => e.all_stay(),
                            None => self.read_out_place(st, p, region),
                        },
                    )
                })
                .collect(),
            _ => vec![],
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn env_called(
        &self,
        st: &mut S,
        k: Option<&EnvContract>,
        ops: &[Operand],
        args: &[ArgEnv],
        callee: Option<&Envs>,
        sink: Option<Key>,
        name: &str,
        dest: &Place,
        region: RegionId,
        rep: &mut Report,
    ) -> Vec<(Local, Envs)> {
        self.call_pairs(st, k, ops, args, callee, sink, name, region, rep);
        let fun = self.place_ty(dest).is_some_and(|t| self.is_fun(t));
        if !fun && self.place_ty(dest).is_none_or(|t| self.is_plain(t)) {
            return vec![];
        }
        let leaf = !fun && self.place_ty(dest).is_some_and(|t| self.leaf(t));
        let clos = fun || self.place_ty(dest).is_some_and(|t| reaches_callable(self.body, self.tcx, t));
        let mut e = self.result_of(k, args, callee, sink, leaf, clos);
        if self.place_ty(dest).is_some_and(|t| (self.tcx.is_vec(t) || self.tcx.is_nullable(t)) && self.tcx.data(t).children().into_iter().all(|c| self.is_plain(c))) {
            e = Envs { moves: e.keys().collect(), stays: BTreeSet::new(), refills: false, legacy_local: e.legacy_local };
        }
        if !dest.is_bare() {
            if fun {
                let h = self.holder(st, dest.local, region);
                self.env_kept(st, &e, Some(h.unwrap_or(Key::Old)), &|| "call result into a field".into(), rep, None);
            }
            return vec![];
        }
        if fun && self.by_address.contains(&dest.local) {
            let h = self.body.local(dest.local).map(|d| {
                Key::At(if d.kind == LocalKind::Arg { Own::SlotHome(dest.local) } else { self.eff(d.region) })
            });
            self.env_kept(st, &e, h, &|| "call result into an exposed variable".into(), rep, None);
        }
        if fun || st.f.get(&dest.local).is_none() {
            vec![(dest.local, e)]
        } else {
            vec![]
        }
    }
}

/// Outgoing type edges for [`reaches_callable_memo`]; `Err(())` means `t` itself reaches a callable or is unknown.
fn callable_edges(body: &Body, tcx: &TyCtx, t: TyId) -> Result<Vec<TyId>, ()> {
    count!(types, 1);
    if tcx.is_callable(t) {
        return Err(());
    }
    let mut edges = Vec::new();
    for e in [tcx.any_buf_elem(t), tcx.vec_elem(t)].into_iter().flatten() {
        if e != t {
            edges.push(e);
        }
    }
    match tcx.data(t) {
        TyData::Closure { .. } | TyData::Func { .. } => return Err(()),
        TyData::Ref(inner, _) => {
            edges.push(*inner);
            return Ok(edges);
        }
        TyData::Array { elem, .. } => {
            edges.push(*elem);
            return Ok(edges);
        }
        TyData::Param(_) | TyData::Projection(..) | TyData::Infer(_) | TyData::Error => return Err(()),
        _ => {}
    }
    let name = crate::mono::class_instance_name(tcx, t).or_else(|| crate::mono::enum_instance_name(tcx, t));
    match name.map(|n| body.classes.get(&n)) {
        Some(Some(fs)) => edges.extend(fs.iter().copied()),
        Some(None) => return Err(()),
        None => {}
    }
    Ok(edges)
}

/// A callable (or unknown/generic type) anywhere below `t`, including as an element of a buffer or `Vec`.
pub(super) fn reaches_callable(body: &Body, tcx: &TyCtx, t: TyId) -> bool {
    let mut memo = HashMap::new();
    reaches_callable_memo(body, tcx, t, &mut memo)
}

/// Iterative Tarjan SCC over the type graph (including `Buf`/`Vec` elements): terminates on cycles,
/// is order-independent, and runs in O(V + E) amortized across calls sharing `memo`.
pub(super) fn reaches_callable_memo(body: &Body, tcx: &TyCtx, root: TyId, memo: &mut HashMap<TyId, bool>) -> bool {
    if let Some(&res) = memo.get(&root) {
        return res;
    }
    struct Frame {
        ty: TyId,
        idx: usize,
        low: usize,
        hit: bool,
        edges: Vec<TyId>,
        next: usize,
    }
    let root_edges = match callable_edges(body, tcx, root) {
        Ok(edges) => edges,
        Err(()) => {
            memo.insert(root, true);
            return true;
        }
    };
    let mut next_idx = 1usize;
    let mut on_stack: HashMap<TyId, usize> = HashMap::from([(root, 0)]);
    let mut scc_stack: Vec<TyId> = vec![root];
    let mut call_stack: Vec<Frame> = vec![Frame { ty: root, idx: 0, low: 0, hit: false, edges: root_edges, next: 0 }];
    while let Some(top) = call_stack.last_mut() {
        if top.next < top.edges.len() {
            let v = top.edges[top.next];
            top.next += 1;
            if let Some(&res) = memo.get(&v) {
                top.hit |= res;
            } else if let Some(&v_idx) = on_stack.get(&v) {
                top.low = top.low.min(v_idx);
            } else {
                match callable_edges(body, tcx, v) {
                    Err(()) => {
                        memo.insert(v, true);
                        top.hit = true;
                    }
                    Ok(edges) => {
                        let idx = next_idx;
                        next_idx += 1;
                        on_stack.insert(v, idx);
                        scc_stack.push(v);
                        call_stack.push(Frame { ty: v, idx, low: idx, hit: false, edges, next: 0 });
                    }
                }
            }
            continue;
        }
        let f = call_stack.pop().expect("non-empty");
        if let Some(parent) = call_stack.last_mut() {
            parent.low = parent.low.min(f.low);
            parent.hit |= f.hit;
        }
        if f.low == f.idx {
            while let Some(u) = scc_stack.pop() {
                on_stack.remove(&u);
                memo.insert(u, f.hit);
                if u == f.ty {
                    break;
                }
            }
        }
    }
    memo[&root]
}

pub(super) fn active(b: &Body, tcx: &TyCtx) -> bool {
    let mut memo = HashMap::new();
    active_memo(b, tcx, &mut memo)
}

pub(super) fn active_memo(b: &Body, tcx: &TyCtx, memo: &mut HashMap<TyId, bool>) -> bool {
    b.locals.iter().any(|d| reaches_callable_memo(b, tcx, d.ty, memo))
}

/// Locals that only ever receive one closure literal: the target of a call through them is known.
/// Worklist visits and processed copy edges are linear in body size (`ENV_LITERAL_OPS`);
/// individual `BTreeMap`/`BTreeSet` lookups add `O(log |locals|)`, so visit counts alone do not prove strict `O(N)` wall time.
pub(super) fn literals(body: &Body) -> BTreeMap<Local, String> {
    if !body.blocks.iter().any(|b| matches!(b.term.as_ref().map(|t| &t.kind), Some(TermKind::CallClosure { .. }))) {
        return BTreeMap::new();
    }
    let (mut one, mut many): (BTreeMap<Local, String>, BTreeSet<Local>) = Default::default();
    let mut defs = vec![0usize; body.locals.len()];
    let mut copies: Vec<(Local, Local)> = Vec::new();
    let mut many_lit: BTreeSet<Local> = body
        .blocks
        .iter()
        .filter_map(|b| b.term.as_ref())
        .filter_map(|t| t.kind.invocation())
        .map(|c| c.dest.local)
        .collect();
    for s in body.blocks.iter().flat_map(|b| &b.stmts) {
        #[cfg(test)]
        ENV_LITERAL_OPS.with(|c| c.set(c.get() + 1));
        let lit = if let StmtKind::Assign(d, Rvalue::Closure { function, .. }) = &s.kind {
            d.is_bare().then_some((d.local, function.clone()))
        } else {
            None
        };
        if let StmtKind::Assign(d, Rvalue::Use(Operand::Copy(p) | Operand::Move(p))) | StmtKind::Move { dst: d, src: p } = &s.kind {
            if d.is_bare() && p.is_bare() {
                copies.push((d.local, p.local));
            }
        }
        s.kind.events(&mut |e| match e {
            Event::Write { to: Slot::Place(p), .. } => {
                if p.is_bare() {
                    defs[p.local.0 as usize] += 1;
                }
                if p.is_bare() && lit.as_ref().is_none_or(|l| l.0 != p.local) {
                    many.insert(p.local);
                }
            }
            // A local captured by address may be replaced through the nested closure; drop it and copy chains through it.
            Event::Expose { capture, .. } => {
                if let Some(p) = capture.place().filter(|p| p.is_bare()) {
                    many_lit.insert(p.local);
                    many.insert(p.local);
                }
            }
            _ => {}
        });
        if let Some((l, f)) = lit {
            if one.insert(l, f).is_some() {
                many.insert(l);
            }
        }
    }
    for t in body.blocks.iter().filter_map(|b| b.term.as_ref()) {
        if let Some(c) = t.kind.invocation() {
            many.insert(c.dest.local);
        }
    }
    let single = |l: Local| defs.get(l.0 as usize) == Some(&1);
    let mut copy_succ: HashMap<Local, Vec<Local>> = HashMap::new();
    for (d, p) in copies {
        #[cfg(test)]
        ENV_LITERAL_OPS.with(|c| c.set(c.get() + 1));
        if !one.contains_key(&d) && single(d) && single(p) && !many_lit.contains(&d) && !many_lit.contains(&p) {
            copy_succ.entry(p).or_default().push(d);
        }
    }
    let mut work: Vec<Local> = one.keys().copied().filter(|&p| single(p) && !many_lit.contains(&p)).collect();
    while let Some(p) = work.pop() {
        #[cfg(test)]
        ENV_LITERAL_OPS.with(|c| c.set(c.get() + 1));
        let Some(f) = one.get(&p).cloned() else { continue };
        if let Some(succs) = copy_succ.remove(&p) {
            for d in succs {
                #[cfg(test)]
                ENV_LITERAL_OPS.with(|c| c.set(c.get() + 1));
                if !one.contains_key(&d) {
                    many.remove(&d);
                    one.insert(d, f.clone());
                    work.push(d);
                }
            }
        }
    }
    one.retain(|l, _| !many.contains(l) && !many_lit.contains(l) && body.local(*l).is_some_and(|d| d.kind != LocalKind::Arg));
    one
}

/// A borrow of an object by its only name: `dst` is written once.
fn views(body: &Body) -> BTreeMap<Local, Local> {
    if !body.blocks.iter().flat_map(|b| &b.stmts).any(|s| matches!(s.kind, StmtKind::Borrow { .. })) {
        return BTreeMap::new();
    }
    let mut defs = vec![0u32; body.locals.len()];
    for s in body.blocks.iter().flat_map(|b| &b.stmts) {
        s.kind.events(&mut |e| {
            if let Event::Write { to: Slot::Place(p), .. } = e {
                if p.is_bare() {
                    defs[p.local.0 as usize] += 1;
                }
            }
        });
    }
    body.blocks
        .iter()
        .flat_map(|b| &b.stmts)
        .filter_map(|s| match &s.kind {
            StmtKind::Borrow { dst, src, .. } if dst.is_bare() && src.is_bare() && dst.local != src.local && defs[dst.local.0 as usize] == 1 => {
                Some((dst.local, src.local))
            }
            _ => None,
        })
        .collect()
}

/// SCC order that also places a closure body before its creator where that keeps callees first.
pub(super) fn order(sccs: &[Vec<String>], unique: &BTreeMap<&str, &Body>, closure_bodies: &BTreeSet<&str>) -> Vec<usize> {
    if closure_bodies.is_empty() {
        return (0..sccs.len()).collect();
    }
    let of: BTreeMap<&str, usize> = sccs.iter().enumerate().flat_map(|(i, c)| c.iter().map(move |m| (m.as_str(), i))).collect();
    let (mut calls, mut lits) = (vec![BTreeSet::new(); sccs.len()], vec![BTreeSet::new(); sccs.len()]);
    for (i, c) in sccs.iter().enumerate() {
        for m in c {
            let b = unique[m.as_str()];
            for n in calls_in_body(b) {
                if let Some(&j) = of.get(n) {
                    if i != j {
                        calls[i].insert(j);
                    }
                }
            }
            for s in b.blocks.iter().flat_map(|b| &b.stmts) {
                if let StmtKind::Assign(_, Rvalue::Closure { function, .. }) = &s.kind {
                    if let Some(&j) = of.get(function.as_str()) {
                        if i != j {
                            lits[i].insert(j);
                        }
                    }
                }
            }
        }
    }
    let (mut out, mut done) = (Vec::with_capacity(sccs.len()), vec![false; sccs.len()]);
    for root in 0..sccs.len() {
        let mut stack = vec![root];
        let mut open = BTreeSet::new();
        while let Some(&i) = stack.last() {
            if done[i] {
                stack.pop();
                continue;
            }
            open.insert(i);
            if let Some(&j) = lits[i].iter().find(|j| !done[**j] && !open.contains(j) && calls[**j].iter().all(|k| !open.contains(k))) {
                stack.push(j);
                continue;
            }
            if let Some(&j) = calls[i].iter().find(|j| !done[**j]) {
                if !open.contains(&j) {
                    stack.push(j);
                    continue;
                }
                return (0..sccs.len()).collect();
            }
            done[i] = true;
            out.push(i);
            stack.pop();
        }
    }
    out
}

/// Capture indices whose slot the body may give a new value (computed for all closure bodies, even inert ones).
pub(super) fn refills(b: &Body) -> BTreeSet<usize> {
    let pos: BTreeMap<Local, usize> = b
        .locals
        .iter()
        .enumerate()
        .filter(|(_, l)| l.kind == LocalKind::Arg)
        .take(b.env_modes.len())
        .enumerate()
        .map(|(i, (l, _))| (Local(l as u32), i))
        .collect();
    if pos.is_empty() {
        return BTreeSet::new();
    }
    let mut out = BTreeSet::new();
    let mut ev = |e: Event<'_>| match e {
        Event::Write { to: Slot::Place(p), .. } if p.is_bare() => {
            out.extend(pos.get(&p.local).copied());
        }
        Event::Write { to: Slot::Local(l), .. } => {
            out.extend(pos.get(&l).copied());
        }
        Event::Expose { capture, .. } => {
            out.extend(capture.place().and_then(|p| pos.get(&p.local).copied()));
        }
        Event::Invoke { dest, .. } if dest.is_bare() => {
            out.extend(pos.get(&dest.local).copied());
        }
        _ => {}
    };
    for k in &b.blocks {
        for s in &k.stmts {
            s.kind.events(&mut ev);
        }
        if let Some(t) = &k.term {
            t.kind.events(&mut ev);
            for i in 0..t.kind.edge_count() {
                t.kind.edge_events(i, &mut ev);
            }
        }
    }
    out
}

/// The `T?` locals a statement allocates in this body.
fn slots(b: &Body, tcx: &TyCtx) -> BTreeSet<Local> {
    b.blocks
        .iter()
        .flat_map(|k| &k.stmts)
        .filter_map(|s| match &s.kind {
            StmtKind::Alloc { dst, .. } if dst.is_bare() && b.local(dst.local).is_some_and(|d| tcx.is_nullable(d.ty)) => Some(dst.local),
            _ => None,
        })
        .collect()
}

#[cfg(test)]
impl Tab {
    /// Drops selected contract properties across all entries (and optionally marks inert bodies unknown) for monotonicity tests.
    pub(super) fn drop_props(&mut self, drop_keeps: bool, drop_result: bool, drop_inert: bool, active_names: &[String]) {
        for c in self.by.values_mut().map(|e| &mut e.0).chain(self.class.iter_mut().map(|e| &mut e.0)) {
            let c0 = Rc::make_mut(c);
            if drop_keeps {
                c0.keeps = None;
            }
            if drop_result {
                c0.result = None;
            }
        }
        if drop_inert {
            for name in active_names {
                if !self.by.contains_key(name) {
                    self.by.insert(name.clone(), (Rc::new(EnvContract { keeps: None, result: None, unmoved: true }), 0));
                }
            }
            self.set = false;
        }
    }

    /// Moves every key in `result.moves` into `result.stays` (for semantic monotonicity tests).
    pub(super) fn move_results_to_stays(&mut self) {
        for c in self.by.values_mut().map(|e| &mut e.0).chain(self.class.iter_mut().map(|e| &mut e.0)) {
            if let Some(res) = &mut Rc::make_mut(c).result {
                let moved = std::mem::take(&mut res.moves);
                res.stays.extend(moved);
            }
        }
    }

    /// Exposes internal metadata tampering hooks exclusively for C5 independence tests.
    pub(super) fn tamper_meta_remove(&mut self, name: &str) {
        self.meta.remove(name);
    }
    pub(super) fn tamper_meta_insert(&mut self, name: String) {
        self.meta.insert(name, Rc::new(BodyMeta { lits: BTreeMap::new(), views: BTreeMap::new(), slots: BTreeSet::new() }));
    }
    pub(super) fn tamper_keys_corrupt(&mut self) {
        if let Some((_, v)) = self.keys.iter_mut().next() {
            *v = self.class.len() as u32;
        }
    }
    pub(super) fn tamper_tys_insert(&mut self, ty: TyId, cls: u32) {
        self.tys.insert(ty, cls);
    }
    pub(super) fn tamper_nothing(&mut self) {
        self.nothing = Rc::new(EnvContract::default());
    }
}

#[cfg(test)]
thread_local! {
    static E2D_COLLECT: RefCell<Option<Vec<(String, BlockId, Option<usize>, String)>>> = const { RefCell::new(None) };
    pub(super) static ENV_REGION_SCANS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    pub(super) static ENV_REGION_EXIT_RUNS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    pub(super) static ENV_LITERAL_OPS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[cfg(test)]
pub(super) struct E2dGuard;

#[cfg(test)]
impl E2dGuard {
    pub(super) fn start() -> Self {
        E2D_COLLECT.with(|s| *s.borrow_mut() = Some(Vec::new()));
        E2dGuard
    }

    pub(super) fn take(self) -> Vec<(String, BlockId, Option<usize>, String)> {
        E2D_COLLECT.with(|s| s.borrow_mut().take().unwrap_or_default())
    }
}

#[cfg(test)]
impl Drop for E2dGuard {
    fn drop(&mut self) {
        E2D_COLLECT.with(|s| *s.borrow_mut() = None);
    }
}
