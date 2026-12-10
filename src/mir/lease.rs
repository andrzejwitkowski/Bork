//! Lease ownership of one MIR body (RFC 0008 5.4 Conf, 5.5 T1 and event lemma, 5.6 O1; #412).
//!
//! One forward fixpoint over the CFG with three kinds of fact, each joined the way its use needs:
//!
//! - **Must-owner** (`f`, `buf_id`): which arena an object handle, an `arenaOf` value or a `Buf` belongs to. Used where
//!   equality must be *proven* (buffer grow and store). A join keeps a fact only when both sides agree.
//! - **May-target** (`refs`, `carrier`, the targets of live temporaries and observations): the set of arenas a `Ref` may
//!   point into. A join is the union. A local with no entry, or an entry holding [`Own::AnyScoped`], is *unknown and may
//!   be scoped*; every consumer treats it as every `DynamicScoped` arena of the body. Unknown is never safe.
//! - **Arena order** (`created`, `older`, `maybe`, `multi`): which arena certainly existed before which, valid only for
//!   sites that run at most once (`multi` marks the ones that may run again).
//!
//! Facts name stable arena identities, not locals, and every definition of a local drops its facts before the
//! statement's own rule adds new ones.
//!
//! Limits: facts do not cross a call (a `Buf` argument or a call result has no owner and is rejected where one is needed;
//! a `Ref` result is unknown).

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};

use super::body::*;
use crate::ty::{TyCtx, TyId};

/// Receives `(statement, message)` for each violation; the statement is `None` for the terminator.
type Report<'a> = dyn FnMut(Option<usize>, String) + 'a;
/// The state on each outgoing edge of a block.
type Edges<S> = Vec<(BlockId, S)>;
/// `(block, statement, message)`.
pub(super) type Found = Vec<(BlockId, Option<usize>, String)>;

/// A forward fixpoint from the entry block (unreachable blocks are never analysed): `step` advances a block's state,
/// `edges` gives the state on each outgoing edge, `join` merges two states at a block entry. Returns the violations
/// of the settled states, once per block in order.
fn fixpoint<S: Clone + PartialEq>(
    entry: S,
    step: &dyn Fn(usize, &mut S, &mut Report),
    edges: &dyn Fn(usize, &S) -> Edges<S>,
    join: &dyn Fn(&S, &S) -> S,
) -> Found {
    let mut at: HashMap<usize, S> = HashMap::from([(0, entry)]);
    let mut work = VecDeque::from([0usize]);
    while let Some(bi) = work.pop_front() {
        let mut st = at[&bi].clone();
        step(bi, &mut st, &mut |_, _| {});
        for (next, edge) in edges(bi, &st) {
            let n = next.0 as usize;
            let merged = at.get(&n).map_or(edge.clone(), |old| join(old, &edge));
            if at.get(&n) != Some(&merged) {
                at.insert(n, merged);
                work.push_back(n);
            }
        }
    }
    let mut reached: Vec<usize> = at.keys().copied().collect();
    reached.sort_unstable();
    let mut found = Vec::new();
    for bi in reached {
        let mut st = at[&bi].clone();
        step(bi, &mut st, &mut |si, m| found.push((BlockId(bi as u32), si, m)));
    }
    found
}

/// A stable arena identity.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
enum Own {
    /// A `Buf` with no slots (`bufEmpty`): compatible with every owner.
    Empty,
    /// The arena of a pushed region.
    Lex(RegionId),
    /// The dynamic arena made by the `ArenaCreateDynamic` that defines this local.
    Dyn(Local),
    Root,
    Sink,
    CallerParent,
    /// The arena of the object an argument held at entry.
    Param(Local),
    /// An arena of the caller: where a `Ref` argument points. Never one of this body's scoped arenas.
    Foreign,
    /// Unknown, and possibly any `DynamicScoped` arena of this body.
    AnyScoped,
}

/// The arenas a `Ref` may point into. Empty is a definitely absent reference.
type Tg = BTreeSet<Own>;

fn unknown() -> Tg {
    BTreeSet::from([Own::AnyScoped])
}

/// A buffer's storage identity: the allocation that made it, or the field `x.f` it was loaded from.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
enum BufKey {
    Site(u32),
    Field(Local, u32),
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
enum ObsSt {
    Pinned,
    /// Observed an absent target: nothing to release.
    NoPin,
    /// Registered in an arena: its drop registry releases the pin when that arena is destroyed.
    Registered(Own),
    Released,
    /// This path never reached the `Observe`.
    Unborn,
}

#[derive(Clone, PartialEq, Eq, Debug)]
struct Obs {
    /// The regions the observation was taken in (more than one only when paths disagree).
    born: BTreeSet<RegionId>,
    target: Tg,
    st: BTreeSet<ObsSt>,
}

/// A counted `Ref` temporary: where it may point and whose kind (`Arena`/`Borrow`, not counted) it may carry.
#[derive(Clone, PartialEq, Eq, Debug)]
struct Lease {
    target: Tg,
    carrier: Tg,
}

/// SP (#390): what keeps a dynamic arena alive for a pointer into it, on the paths that pointer came from.
#[derive(Clone, PartialEq, Eq, PartialOrd, Ord, Debug)]
enum Root {
    /// Some path reaches the pointer with no protected root for the arena.
    Unrooted,
    /// An earlier instance of the arena (its creating statement ran again): a root of the current instance never protects
    /// it, and no pointer, observation or reference is accepted on its account. `Some(leaves)`: the end owners that rooted
    /// *that* instance before it was replaced; they are used only to prove the chain of an arena the instance owns (an
    /// object read from it names it as owner), never as protection of a payload in it.
    Old(Option<BTreeSet<Own>>),
    /// The arena has a strong root whose whole owner chain was proven protected when the pointer was derived. These are
    /// the chain's end owners (never dynamic: lexical, root, ...): the proof stands exactly while none of them ends
    /// (`close`). Several only when paths disagree.
    By(BTreeSet<Own>),
}

/// SP (#390): something other than the arena that can keep a payload alive while it holds.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
enum Pin {
    /// An observation whose pin or registration is still held. It names the slot, so a new `Observe` into the same
    /// slot revokes it for every payload an earlier observation produced.
    Obs(Local),
}

/// SP (#390): one way a pointer local may have got its value, and what keeps the payload alive on that way.
#[derive(Clone, PartialEq, Eq, PartialOrd, Ord, Debug)]
struct Alt {
    /// The dynamic arenas the payload may live in, each with its root on the paths that reached it (none: lexical,
    /// caller or static storage, which a collection never frees). `None`: the arena is not proven.
    pairs: Option<BTreeMap<Local, Root>>,
    /// Observations whose pin keeps the payload alive: any one that is still held protects it.
    obs: BTreeSet<Pin>,
}

/// All the ways, one per distinct path (an empty set: not a pointer, or not assigned yet). The pointer is protected
/// only when every way is: missing provenance is never "safe".
type Pv = BTreeSet<Alt>;

/// More distinct ways than this collapse to "unproven": a sound loss of precision that bounds the lattice.
const MAX_ALTS: usize = 8;

fn unproven() -> Alt {
    Alt { pairs: None, obs: BTreeSet::new() }
}

fn merge_root(a: Option<&Root>, b: &Root) -> Root {
    match (a, b) {
        (None, b) => b.clone(),
        (Some(Root::By(p)), Root::By(q)) => Root::By(p.union(q).copied().collect()),
        // Two ways to an earlier instance, or an earlier instance and a current one: the owners both ways rely on.
        (Some(Root::Old(Some(p))), Root::Old(Some(q)) | Root::By(q)) | (Some(Root::By(p)), Root::Old(Some(q))) => Root::Old(Some(p.union(q).copied().collect())),
        (Some(Root::Old(_)), _) | (_, Root::Old(_)) => Root::Old(None),
        _ => Root::Unrooted,
    }
}

/// Both of two requirements: the arenas of both; one pin only when both rely on the same observations.
fn both(a: &Alt, b: &Alt) -> Alt {
    let pairs = match (&a.pairs, &b.pairs) {
        (Some(x), Some(y)) => {
            let mut m = x.clone();
            for (n, r) in y {
                let r = merge_root(m.get(n), r);
                m.insert(*n, r);
            }
            Some(m)
        }
        _ => None,
    };
    Alt { pairs, obs: if a.obs == b.obs { a.obs.clone() } else { BTreeSet::new() } }
}

fn cap(mut v: Pv) -> Pv {
    if v.len() > MAX_ALTS {
        v = BTreeSet::from([unproven()]);
    }
    v
}

fn join_pv(a: &BTreeMap<Local, Pv>, b: &BTreeMap<Local, Pv>) -> BTreeMap<Local, Pv> {
    let mut out = a.clone();
    for (l, y) in b {
        let e = out.entry(*l).or_default();
        e.extend(y.iter().cloned());
        *e = cap(std::mem::take(e));
    }
    // A pointer given a value on one side only is unassigned on the other path: a use there has no provenance, which is
    // never "safe" (a live read of it is reported; a local dead at the join is not looked at).
    for (l, alts) in out.iter_mut() {
        if !a.contains_key(l) || !b.contains_key(l) {
            alts.insert(unproven());
            *alts = cap(std::mem::take(alts));
        }
    }
    out
}

#[derive(Clone, PartialEq, Eq, Default)]
struct S {
    /// Must-owner of an object handle, an `arenaOf` value or a buffer.
    f: BTreeMap<Local, Own>,
    /// May-targets of a `Ref` local. Missing means unknown.
    refs: BTreeMap<Local, Tg>,
    /// May-carried owners of a `Ref` local (the arenas whose kind the handle can have).
    carrier: BTreeMap<Local, Tg>,
    /// Scoped targets a closure value captured (a missing entry captures none).
    caps: BTreeMap<Local, Tg>,
    buf_id: BTreeMap<Local, BufKey>,
    /// Storage a local may name when its identity differs between paths (a join drops `buf_id` then): a relocation of
    /// any of these keys still reaches the local.
    may_buf: BTreeSet<(Local, BufKey)>,
    /// Storage consumed by a relocation.
    dead: BTreeSet<BufKey>,
    /// Locals whose buffer may be consumed: survives a join that loses the identity, and a copy.
    deadl: BTreeSet<Local>,
    live: BTreeMap<Local, Lease>,
    obs: BTreeMap<Local, Obs>,
    /// `absent` flag local -> its observation.
    flag: BTreeMap<Local, Local>,
    /// Ref slots registered for drop in a lexical arena, until that region ends.
    registered: BTreeMap<Local, RegionId>,
    /// Observation slots an arena callback may still read, until that arena dies. Independent of the pin: a consuming
    /// `ObservationRelease` clears the pin but does not unregister the callback.
    cleanup: BTreeSet<(Local, Own)>,
    /// Variables a `Clone` wrote that are not yet registered for release in their own region's arena.
    pending: BTreeSet<(Local, Own)>,
    /// Objects allocated here whose fields may still be uninitialised, and the `Ref` fields written since.
    fresh: BTreeSet<Local>,
    /// Buffer storage already written into a field: a second field (or a copy from a field) would alias it.
    published: BTreeSet<BufKey>,
    /// #434: storage keys that positively name an allocation (`BufAlloc`, `BufGrow`, `SegGrow`, an owned call result). A key
    /// invented for a copy whose source had no identity is never in it: a missing identity is not evidence of a new allocation.
    born: BTreeSet<BufKey>,
    /// #434: buffer locals that may name a storage with no recorded identity on some path (a join of a recorded storage with
    /// an unrecorded one, and copies of such a local). The recorded keys of such a local are only some of its alternatives.
    unk: BTreeSet<Local>,
    inited: BTreeSet<(Local, u32)>,
    /// SP (#390): for each allocation site, the slots (`slot_key`) of its object not written yet on some path (a
    /// may-fact, union at joins; a completely written object has no entry). The identity is the site, not a local, so
    /// every alias shares it. Only stores complete an object: a read, an alias or a call that receives it proves nothing.
    building: BTreeMap<u32, BTreeSet<u32>>,
    /// SP (#390): arena instance identity. A fact that names `Own::Dyn(n)` means the *current* instance of `n`; creating `n`
    /// again moves the facts that named the earlier instance into these shadows (may-facts, never cleared by the new
    /// instance), so evidence about an earlier instance can never be rebuilt from the roots of a later one.
    /// `ref_old[r]`: dynamic arenas whose earlier instance the targets of the `Ref` local `r` may still name.
    ref_old: BTreeMap<Local, BTreeSet<Local>>,
    /// `(observation slot, arena)`: the slot has a release registration in an earlier instance of that arena, which may
    /// consume whatever the slot holds when that instance is destroyed.
    stale_reg: BTreeSet<(Local, Local)>,
    /// SP (#390): the allocation sites whose object each local may name (may-fact).
    pts: BTreeMap<Local, BTreeSet<u32>>,
    /// SP (#390): sites whose possibly unfinished object was stored into another object or captured: reachable through
    /// that holder whatever happens to the local that built it.
    esc: BTreeSet<u32>,
    /// SP (#390): sites allocated again while an earlier object of the site was possibly unfinished: that object is
    /// never proven complete.
    stale: BTreeSet<u32>,
    /// SP (#390): dynamic arenas with a counted strong root from an owner that is still open (must-fact).
    rooted: BTreeMap<Local, Own>,
    /// SP (#390): the proven provenance of each pointer local (a missing entry: not a pointer, or not assigned yet).
    pv: BTreeMap<Local, Pv>,
    /// Arenas that exist on every path to here.
    created: BTreeSet<Own>,
    /// For each arena, the ones that certainly existed before it did.
    older: BTreeMap<Own, BTreeSet<Own>>,
    /// Sites that may already have run on some path to here.
    maybe: BTreeSet<Own>,
    /// Sites that may have more than one live instance (they run again): their order facts prove nothing.
    multi: BTreeSet<Own>,
    /// #434: the allocation site of the object a `Ref` or object-handle local names, proven only through `Create` (from an
    /// object whose site is exactly known), `Clone`, a bare copy and a successful `Observe` (must-fact, agree at joins).
    /// Object identity and nothing else: it says nothing about arenas, pins or SP protection.
    oid: BTreeMap<Local, u32>,
    /// #434: the proven owner of the class value a local read out of a field (`x = h.f`), from `fo`. Read only by `Conf`
    /// (`resolve_owner`), never by `derive`, so it cannot change any pointer provenance.
    fv: BTreeMap<Local, Own>,
    /// #434: `(site, field)`: the owner of the class value last stored in that field of the object allocated at `site`
    /// (must-fact, agree at joins). Dropped by every write that may reach the field, every call, every region exit and
    /// the re-creation of the owning arena.
    fo: BTreeMap<(u32, u32), Own>,
    /// #434: allocation sites that may have run, and the ones that may have run more than once (their objects are not
    /// one identity). May-facts, union at joins.
    alloc_seen: BTreeSet<u32>,
    repeated: BTreeSet<u32>,
}

fn agree<V: Copy + PartialEq>(a: &BTreeMap<Local, V>, b: &BTreeMap<Local, V>) -> BTreeMap<Local, V> {
    a.iter().filter_map(|(l, x)| (b.get(l) == Some(x)).then_some((*l, *x))).collect()
}

/// Union on the locals both sides know. A local known on one side only has no entry after the join, and no entry means
/// unknown: a known fact joined with an unknown one is unknown.
fn union_known(a: &BTreeMap<Local, Tg>, b: &BTreeMap<Local, Tg>) -> BTreeMap<Local, Tg> {
    a.iter().filter_map(|(l, x)| b.get(l).map(|y| (*l, x.union(y).copied().collect()))).collect()
}

/// Union of may-sets where a missing entry means "none" (captured scoped targets).
fn union_all(a: &BTreeMap<Local, Tg>, b: &BTreeMap<Local, Tg>) -> BTreeMap<Local, Tg> {
    let mut out = a.clone();
    for (l, t) in b {
        out.entry(*l).or_default().extend(t.iter().copied());
    }
    out
}

/// The arena an observation was registered in when it cannot be named: a `stale_reg` entry nothing ever clears.
const UNKNOWN_ARENA: Local = Local(u32::MAX);

/// Allocation site standing for storage this body does not track (an argument, a call result, a path that never named
/// the local): a store through a name that may be it completes nothing.
const UNTRACKED: u32 = u32::MAX;
/// `BufKey::Site` ids at or above this belong to call terminators (statement sites are small block-relative counts).
const TERM_SITE: u32 = 1 << 30;

/// Union of the may-points-to sets; a local named on one side only may be anything on the other.
fn join_pts(a: &BTreeMap<Local, BTreeSet<u32>>, b: &BTreeMap<Local, BTreeSet<u32>>) -> BTreeMap<Local, BTreeSet<u32>> {
    let mut out = union_sets_u32(a, b);
    for (l, set) in out.iter_mut() {
        if !a.contains_key(l) || !b.contains_key(l) {
            set.insert(UNTRACKED);
        }
    }
    out
}

fn union_sets(a: &BTreeMap<Local, BTreeSet<Local>>, b: &BTreeMap<Local, BTreeSet<Local>>) -> BTreeMap<Local, BTreeSet<Local>> {
    let mut out = a.clone();
    for (l, t) in b {
        out.entry(*l).or_default().extend(t.iter().copied());
    }
    out
}

fn union_sets_u32<K: Ord + Copy>(a: &BTreeMap<K, BTreeSet<u32>>, b: &BTreeMap<K, BTreeSet<u32>>) -> BTreeMap<K, BTreeSet<u32>> {
    let mut out = a.clone();
    for (l, t) in b {
        out.entry(*l).or_default().extend(t.iter().copied());
    }
    out
}

/// A root held on one path stays when the other path never created that arena: nothing there can point into it.
fn join_rooted(a: &S, b: &S) -> BTreeMap<Local, Own> {
    let mut out = agree(&a.rooted, &b.rooted);
    for (side, other) in [(a, b), (b, a)] {
        out.extend(side.rooted.iter().filter(|(n, _)| !other.maybe.contains(&Own::Dyn(**n))).map(|(n, o)| (*n, *o)));
    }
    out
}

fn join(a: &S, b: &S) -> S {
    let f = a
        .f
        .iter()
        .filter_map(|(l, x)| match (x, b.f.get(l)?) {
            (Own::Empty, y) | (y, Own::Empty) => Some((*l, *y)),
            (x, y) => (x == y).then_some((*l, *x)),
        })
        .collect();
    // A local with a target set on one side only is unknown on the other: it is dropped, and unknown wins.
    let refs = a.refs.iter().filter_map(|(l, x)| b.refs.get(l).map(|y| (*l, x.union(y).copied().collect()))).collect();
    let mut obs = a.obs.clone();
    for (l, o) in &b.obs {
        match obs.get_mut(l) {
            Some(e) => {
                e.st.extend(o.st.iter().copied());
                e.born.extend(o.born.iter().copied());
                e.target.extend(o.target.iter().copied());
            }
            None => {
                let mut o = o.clone();
                o.st.insert(ObsSt::Unborn);
                obs.insert(*l, o);
            }
        }
    }
    for (l, o) in obs.iter_mut() {
        if !b.obs.contains_key(l) {
            o.st.insert(ObsSt::Unborn);
        }
    }
    let mut live = a.live.clone();
    for (l, x) in &b.live {
        let e = live.entry(*l).or_insert_with(|| x.clone());
        e.target.extend(x.target.iter().copied());
        e.carrier.extend(x.carrier.iter().copied());
    }
    let mut registered = a.registered.clone();
    registered.extend(b.registered.iter().map(|(l, r)| (*l, *r)));
    let mut may_buf: BTreeSet<(Local, BufKey)> = a.may_buf.union(&b.may_buf).copied().collect();
    for (side, other) in [(a, b), (b, a)] {
        for (l, k) in &side.buf_id {
            if other.buf_id.get(l) != Some(k) {
                may_buf.insert((*l, *k));
            }
        }
    }
    // A buffer relocated on either path stays relocated, even when its identity is lost at the join.
    let mut deadl: BTreeSet<Local> = a.deadl.union(&b.deadl).copied().collect();
    for side in [a, b] {
        deadl.extend(side.buf_id.iter().filter(|(_, k)| side.dead.contains(k)).map(|(l, _)| *l));
        deadl.extend(side.may_buf.iter().filter(|(_, k)| Ctx::key_dead(side, k)).map(|(l, _)| *l));
    }
    S {
        f,
        refs,
        carrier: union_known(&a.carrier, &b.carrier),
        caps: union_all(&a.caps, &b.caps),
        buf_id: agree(&a.buf_id, &b.buf_id),
        may_buf,
        dead: a.dead.union(&b.dead).copied().collect(),
        deadl,
        live,
        obs,
        flag: agree(&a.flag, &b.flag),
        registered,
        cleanup: a.cleanup.union(&b.cleanup).copied().collect(),
        pending: a.pending.union(&b.pending).copied().collect(),
        fresh: a.fresh.intersection(&b.fresh).copied().collect(),
        published: a.published.union(&b.published).copied().collect(),
        // A key is only ever given by the statement that allocates it (one site, one operation), so `born` is a fact about the
        // key, not about a path: it is united, and a path that never reached the site simply has no name with that key.
        born: a.born.union(&b.born).copied().collect(),
        unk: {
            let mut unk: BTreeSet<Local> = a.unk.union(&b.unk).copied().collect();
            let named = |st: &S, l: &Local| st.buf_id.contains_key(l) || st.may_buf.iter().any(|(x, _)| x == l);
            for (side, other) in [(a, b), (b, a)] {
                unk.extend(side.buf_id.keys().chain(side.may_buf.iter().map(|(l, _)| l)).filter(|l| !named(other, l)).copied());
            }
            unk
        },
        inited: a.inited.union(&b.inited).copied().collect(),
        building: union_sets_u32(&a.building, &b.building),
        pts: join_pts(&a.pts, &b.pts),
        ref_old: union_sets(&a.ref_old, &b.ref_old),
        stale_reg: a.stale_reg.union(&b.stale_reg).copied().collect(),
        esc: a.esc.union(&b.esc).copied().collect(),
        stale: a.stale.union(&b.stale).copied().collect(),
        rooted: join_rooted(a, b),
        pv: join_pv(&a.pv, &b.pv),
        created: a.created.intersection(&b.created).copied().collect(),
        older: a.older.iter().filter_map(|(k, x)| b.older.get(k).map(|y| (*k, x.intersection(y).copied().collect()))).collect(),
        maybe: a.maybe.union(&b.maybe).copied().collect(),
        multi: a.multi.union(&b.multi).copied().collect(),
        oid: agree(&a.oid, &b.oid),
        fv: agree(&a.fv, &b.fv),
        fo: a.fo.iter().filter(|(k, v)| b.fo.get(k) == Some(v)).map(|(k, v)| (*k, *v)).collect(),
        alloc_seen: a.alloc_seen.union(&b.alloc_seen).copied().collect(),
        repeated: a.repeated.union(&b.repeated).copied().collect(),
    }
}

struct Ctx<'a> {
    body: &'a Body,
    tcx: &'a TyCtx,
    /// Regions with a `RegionEnter`: the ones that have an arena (`lower.rs` `region_slots`).
    pushed: BTreeSet<RegionId>,
    /// `DynamicScoped` arenas by their local, with the lexical region of their parent (`None`: not lexical).
    scoped: BTreeMap<Local, Option<RegionId>>,
    /// Statements before each block: `site_base[bi] + si` names an allocation site uniquely (no bit-packing that a
    /// long block could overflow).
    site_base: Vec<u32>,
    /// #434: the class each object allocation site builds (a write to a field of that class may reach its objects).
    site_class: BTreeMap<u32, String>,
    /// #434: what callees return (`Owned` buffers only); empty for a body checked alone.
    sums: &'a Summaries,
    /// #434: per `Return` block, the argument local that owns the buffer the body returns (`None`: not proven). Overwritten on
    /// every visit, so after the fixpoint it holds the settled states.
    ret_buf: std::cell::RefCell<BTreeMap<usize, Option<Local>>>,
    /// Liveness at safepoints and calls: present only when checking executable MIR (SP, RFC 0008 8.4).
    sp: Option<&'a super::safepoint::LivePoints>,
}

/// Statements before each block, so `base[bi] + si` is a unique site id however long a block is.
pub(super) fn site_bases(body: &Body) -> Vec<u32> {
    body.blocks.iter().scan(0u32, |n, b| Some(std::mem::replace(n, *n + b.stmts.len() as u32))).collect()
}

pub(super) fn check(body: &Body, tcx: &TyCtx, sums: &Summaries) -> Found {
    run(body, tcx, None, sums).0
}

/// [`check`] plus the safepoint condition (RFC 0008 8.4) at every `CollectionSafepoint` and call.
pub(super) fn check_sp(body: &Body, tcx: &TyCtx, live: &super::safepoint::LivePoints, sums: &Summaries) -> Found {
    run(body, tcx, Some(live), sums).0
}

/// What a callee's returned `Buf` is, for its callers (#434). Only a buffer the callee allocated itself, never published,
/// consumed or handed to anything else, in the arena of one of its own arguments is `Owned`; everything else is `Unknown`
/// and a call result keeps having no owner. Not transitive: a callee that returns another call's buffer is `Unknown`.
#[derive(Clone, Default, Debug)]
pub struct Summaries {
    /// Callee name -> index (among its arguments) of the argument whose arena holds the returned buffer.
    buf: BTreeMap<String, usize>,
}

impl Summaries {
    pub fn of<'a>(bodies: impl IntoIterator<Item = &'a Body>, tcx: &TyCtx) -> Summaries {
        let bodies: Vec<&Body> = bodies.into_iter().collect();
        let mut names: BTreeMap<&str, usize> = BTreeMap::new();
        for b in &bodies {
            *names.entry(b.name.as_str()).or_default() += 1;
        }
        let none = Summaries::default();
        let mut buf = BTreeMap::new();
        for b in bodies.iter().filter(|b| names[b.name.as_str()] == 1) {
            if let Some(i) = buf_summary(b, tcx, &none) {
                buf.insert(b.name.clone(), i);
            }
        }
        Summaries { buf }
    }
}

fn buf_summary(body: &Body, tcx: &TyCtx, sums: &Summaries) -> Option<usize> {
    let ret_is_buf = body.local(body.ret).is_some_and(|l| tcx.buf_elem(l.ty).or_else(|| tcx.segbuf_elem(l.ty)).is_some());
    if !ret_is_buf {
        return None;
    }
    let (found, rets) = run(body, tcx, None, sums);
    // A body the verifier rejects proves nothing.
    if !found.is_empty() {
        return None;
    }
    let owner = rets.values().copied().collect::<Option<Vec<Local>>>()?;
    let first = *owner.first()?;
    if owner.iter().any(|o| *o != first) {
        return None;
    }
    // The returned storage must not leave the body by any route the analysis does not follow.
    let cx = make_ctx(body, tcx, None, sums);
    if cx.buf_leaves(body) {
        return None;
    }
    body.locals.iter().enumerate().filter(|(_, l)| l.kind == LocalKind::Arg).position(|(i, _)| Local(i as u32) == first)
}

fn make_ctx<'a>(body: &'a Body, tcx: &'a TyCtx, sp: Option<&'a super::safepoint::LivePoints>, sums: &'a Summaries) -> Ctx<'a> {
    let mut pushed = BTreeSet::new();
    for s in body.blocks.iter().flat_map(|b| &b.stmts) {
        if let StmtKind::RegionEnter(r) = s.kind {
            pushed.insert(r);
        }
    }
    let site_base = site_bases(body);
    let mut site_class = BTreeMap::new();
    for (bi, b) in body.blocks.iter().enumerate() {
        for (si, st) in b.stmts.iter().enumerate() {
            if let StmtKind::Alloc { kind: AllocKind::Object { class }, .. } = &st.kind {
                site_class.insert(site_base[bi] + si as u32, class.clone());
            }
        }
    }
    let mut cx = Ctx { body, tcx, pushed, scoped: BTreeMap::new(), site_base, site_class, sums, ret_buf: Default::default(), sp };
    for s in body.blocks.iter().flat_map(|b| &b.stmts) {
        if let StmtKind::ArenaCreateDynamic { dst, parent, scoped: true } = &s.kind {
            let lexical = match cx.resolve(parent, s.region, &S::default()) {
                Some(Own::Lex(r)) => Some(r),
                _ => None,
            };
            cx.scoped.insert(*dst, lexical);
        }
    }
    cx
}

fn run(body: &Body, tcx: &TyCtx, sp: Option<&super::safepoint::LivePoints>, sums: &Summaries) -> (Found, BTreeMap<usize, Option<Local>>) {
    let cx = make_ctx(body, tcx, sp, sums);
    let mut entry = S::default();
    for (i, l) in body.locals.iter().enumerate() {
        if l.kind != LocalKind::Arg {
            continue;
        }
        let local = Local(i as u32);
        if tcx.is_managed_ref(l.ty) {
            entry.refs.insert(local, BTreeSet::from([Own::Foreign]));
        } else if !cx.is_buf(l.ty) {
            entry.f.insert(local, Own::Param(local));
        }
        // The caller proves protection of what it passes (every argument is live at the call, and `sp_check` runs there).
        if tcx.uses_arena_storage(l.ty) && !tcx.is_managed_ref(l.ty) {
            entry.pv.insert(local, BTreeSet::from([Alt { pairs: Some(BTreeMap::new()), obs: BTreeSet::new() }]));
        }
    }
    let found = fixpoint(entry, &|bi, st, rep| cx.block(bi, st, rep), &|bi, st| cx.edges(bi, st), &join);
    let rets = cx.ret_buf.borrow().clone();
    (found, rets)
}

/// The SP facts of the locals a statement is about to overwrite: `derive` reads what the statement reads, and a statement
/// such as `x = copy x` reads the local it writes.
#[derive(Default)]
struct Snap {
    pv: BTreeMap<Local, Pv>,
    ref_old: BTreeMap<Local, BTreeSet<Local>>,
}

/// SP (#390): which instance of an arena an operand names.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Ident {
    /// The arena as this body's facts name it now.
    Cur(Own),
    /// An earlier instance of the dynamic arena `_n` (the object it was read from was allocated before `_n` was created
    /// again): no root of the current instance protects it.
    Old(Local),
    /// Not provable: never the basis of a protection proof.
    Unknown,
}

/// What a pointer local's provenance is derived from.
enum Input {
    Local(Local),
    /// A pointer read through a projection that leaves the holder's arena (a second class field, an element): where its
    /// payload lives is not known, so nothing is derived from the holder.
    Unknown,
    Arena(Ident),
    /// An arena operand with no unique identity whose every feasible arena is named by these alternatives (pre-call state,
    /// observation pins stripped: a pin protects the operand's own payload, not what the callee builds).
    Alts(Pv),
}

/// How a derived pointer relates to the inputs it is derived from; the one place the combinations of "known arena",
/// "alias of an argument" and "pin inheritance" are decided (`derive`). Input facts that matter per category:
/// - `Alias`: a copy, projection, pattern bind or intrinsic result. It *is* its inputs: the arena the transfer function
///   named (`st.f`) places it, an unproven input poisons it, and a pin every input shares still protects it.
/// - `Capture`: a closure environment. Arena operand and every captured pointer (a `Ref` capture keeps its own target).
/// - `Bind`: the bindings a `match` terminator introduces. The transfer function names their arena (`st.f`) and that decides
///   even when the scrutinee read is unproven (the binding is copied into the arena the transfer names); no pin is inherited.
///   This is the behaviour terminators had before the call-result contract and is kept unchanged.
/// - `CallDependent`: a call result that may be, hold or point into an argument (`ret_borrows`, container method, a
///   closure call, a callee whose result origin is `Unknown`). Arena operands and **every** argument's provenance; the
///   known owner of `st.f` never overrides it.
/// - `CallFresh`: a call result the callee built itself (`RetOrigin::Fresh`). Only the arenas the call was handed; an
///   argument's pin, root state or unknown provenance neither protects nor poisons it.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Derivation {
    Alias,
    Capture,
    Bind,
    CallDependent,
    CallFresh,
}

impl Derivation {
    /// A `Ref` input keeps its own target alive and hands no raw pointer to what it is derived into.
    fn refs_ok(self) -> bool {
        !matches!(self, Derivation::Alias)
    }

    /// Whether the transfer function's known arena (`st.f`) places the result: an alias of an argument lives wherever that
    /// argument does, so it does not.
    fn arena_decides(self) -> bool {
        matches!(self, Derivation::Alias | Derivation::Bind | Derivation::CallFresh)
    }
}

/// `fo`, `alloc_seen` and `repeated` after a statement.
type FoNext = (BTreeMap<(u32, u32), Own>, BTreeSet<u32>, BTreeSet<u32>);

/// One definition by a statement: the local and what it now holds.
#[derive(Default)]
struct Gen {
    local: Local,
    own: Option<Own>,
    tg: Option<Tg>,
    carrier: Option<Tg>,
    caps: Option<Tg>,
    buf: Option<BufKey>,
    /// The buffer is a new allocation: its storage is live even if the site ran before.
    fresh: bool,
    /// The buffer is a copy of one that was relocated.
    dead: bool,
    /// Storage this definition has just written into a field.
    publish: Vec<BufKey>,
    /// #434: the storage `buf` is a positively identified allocation.
    born: bool,
    /// #434: storages the source of a copy may name (it lost its single identity at a join): the copy keeps the obligation.
    may: Vec<BufKey>,
    /// #434: the source of the copy may also name a storage with no recorded identity.
    unk: bool,
    /// #434: the allocation site of the object the local now names.
    oid: Option<u32>,
    /// #434: the owner of the class value the local read out of a field.
    fv: Option<Own>,
}

impl Gen {
    fn new(local: Local) -> Gen {
        Gen { local, ..Gen::default() }
    }
}

/// The type a place names: a local, then class fields, enum payloads and `Some` payloads.
pub(crate) fn place_ty(body: &Body, tcx: &TyCtx, p: &Place) -> Option<TyId> {
    let mut ty = body.local(p.local)?.ty;
    let mut variant: Option<u32> = None;
    for pr in &p.proj {
        match pr {
            Proj::Deref if !tcx.is_managed_ref(ty) => {}
            Proj::Field(i) if variant.is_some() => {
                let name = crate::mono::enum_instance_name(tcx, tcx.deref_ty(ty))?;
                ty = *body.classes.get(&format!("{name}@{}", variant.take()?))?.get(*i as usize)?;
            }
            Proj::Field(i) => {
                let name = crate::mono::class_instance_name(tcx, tcx.deref_ty(ty))?;
                ty = *body.classes.get(&name)?.get(*i as usize)?;
            }
            // An enum payload: the variant's own field types (`Enum@index`), or a nullable's `T`.
            Proj::Variant(v) => variant = Some(*v),
            Proj::Some => {
                let (_, args) = tcx.enum_args(tcx.deref_ty(ty))?;
                ty = *args.first()?;
            }
            // An element of an array, `Vec` or buffer: its element type.
            Proj::Index(_) if variant.is_none() => {
                let c = tcx.deref_ty(ty);
                ty = tcx.array_elem(c).or_else(|| tcx.vec_elem(c)).or_else(|| tcx.buf_elem(c)).or_else(|| tcx.segbuf_elem(c))?;
            }
            _ => return None,
        }
    }
    // A variant projection not followed by a field names the payload as a whole: not a typed place.
    if variant.is_some() {
        return None;
    }
    Some(ty)
}

impl Ctx<'_> {
    // --- identities ---

    /// The arena a region's allocations and registrations go to: its nearest pushed ancestor, as `arena_of` in lowering.
    fn eff(&self, r: RegionId) -> Own {
        let mut at = Some(r);
        while let Some(x) = at {
            if self.pushed.contains(&x) {
                return Own::Lex(x);
            }
            at = self.body.regions[x.0 as usize].parent;
        }
        Own::CallerParent
    }

    fn nested(&self, r: RegionId, p: RegionId) -> bool {
        let mut at = Some(r);
        while let Some(x) = at {
            if x == p {
                return true;
            }
            at = self.body.regions[x.0 as usize].parent;
        }
        false
    }

    /// The lexical parent region when `o` is a `DynamicScoped` arena.
    fn scoped_parent(&self, o: Own) -> Option<RegionId> {
        match o {
            Own::Dyn(n) => self.scoped.get(&n).copied().flatten(),
            _ => None,
        }
    }

    /// The `DynamicScoped` arenas a target set may name: each one, and every one of this body for `AnyScoped`.
    fn expand(&self, tg: &Tg) -> Vec<Own> {
        let mut out = Vec::new();
        for o in tg {
            match o {
                Own::AnyScoped => out.extend(self.scoped.keys().map(|n| Own::Dyn(*n))),
                Own::Dyn(n) if self.scoped.contains_key(n) => out.push(*o),
                _ => {}
            }
        }
        out
    }

    /// `Scope(p)` (RFC 5.4): the arenas whose lifetime lies inside region `p`.
    fn in_scope(&self, o: Own, p: RegionId) -> bool {
        match o {
            Own::Lex(r) => self.nested(r, p),
            Own::Dyn(_) => self.scoped_parent(o).is_some_and(|q| self.nested(q, p)),
            _ => false,
        }
    }

    /// Whether arena `o` is destroyed when region `r` ends.
    fn dies_with(&self, o: Own, r: RegionId) -> bool {
        match o {
            Own::Lex(x) => self.nested(x, r),
            Own::Dyn(_) => self.scoped_parent(o).is_some_and(|q| self.nested(q, r)),
            _ => false,
        }
    }

    /// The arena an operand names at a statement of `region`, mirroring `arena_ref` in lowering.
    fn resolve(&self, a: &ArenaTarget, region: RegionId, st: &S) -> Option<Own> {
        match a {
            ArenaTarget::Current => Some(self.eff(region)),
            ArenaTarget::Region(r) => Some(self.eff(*r)),
            ArenaTarget::Fresh(n) => Some(Own::Dyn(Local(*n))),
            ArenaTarget::ObjectArena(l) => Self::owner_fact(st, *l),
            ArenaTarget::Home(_) => None,
            ArenaTarget::ResultSink => Some(Own::Sink),
            ArenaTarget::CallerParent => Some(Own::CallerParent),
            ArenaTarget::Root => Some(Own::Root),
        }
    }

    /// The targets an arena operand stands for as a `Ref` target: unknown when it is not resolved.
    fn target_of_arena(&self, a: &ArenaTarget, region: RegionId, st: &S) -> Tg {
        self.resolve(a, region, st).map_or_else(unknown, |o| BTreeSet::from([o]))
    }

    // --- types ---

    fn is_buf(&self, ty: TyId) -> bool {
        self.tcx.buf_elem(ty).or_else(|| self.tcx.segbuf_elem(ty)).is_some()
    }

    fn is_ref_local(&self, l: Local) -> bool {
        self.body.local(l).is_some_and(|d| self.tcx.is_managed_ref(d.ty))
    }

    fn place_ty(&self, p: &Place) -> Option<TyId> {
        place_ty(self.body, self.tcx, p)
    }

    /// `x.f` or `x.*.f`: a field of the object `x` names, so it lives in `x`'s arena.
    fn field_base(p: &Place) -> Option<Local> {
        matches!(p.proj.as_slice(), [Proj::Field(_)] | [Proj::Deref, Proj::Field(_)]).then_some(p.local)
    }

    /// The local whose arena holds the value `p` names, when `p` stays inside one object: at most one class field, then
    /// enum payloads, which are copied into the arena of the object that holds them. A step through a second class field
    /// reaches another object, whose arena is not known.
    fn contained_base(p: &Place) -> Option<Local> {
        let mut classes = 0;
        let mut after_enum = false;
        for pr in &p.proj {
            match pr {
                Proj::Deref => {}
                Proj::Variant(_) | Proj::Some => after_enum = true,
                Proj::Field(_) if after_enum => after_enum = false,
                Proj::Field(_) => classes += 1,
                Proj::Index(_) => return None,
            }
        }
        (classes <= 1 && !after_enum).then_some(p.local)
    }

    /// Whether the value `p` names lives in the arena of the local it starts from, so it inherits that local's protection:
    /// `contained_base` for fields and payloads, and an element of a fixed-size array **local**, whose elements the builder
    /// materialises into the array's own arena (`array_lit`, `assign_index`). Elements of other containers and of an array
    /// reached through a field are not covered by any guarantee here: they are unproven, never silently inherited.
    fn contained(&self, p: &Place) -> bool {
        let (mut classes, mut after_enum) = (0, false);
        for (i, pr) in p.proj.iter().enumerate() {
            match pr {
                Proj::Deref => {}
                Proj::Variant(_) | Proj::Some => after_enum = true,
                Proj::Field(_) if after_enum => after_enum = false,
                Proj::Field(_) => classes += 1,
                Proj::Index(_) => {
                    let prefix = Place { local: p.local, proj: p.proj[..i].to_vec() };
                    let array = self.place_ty(&prefix).is_some_and(|t| self.tcx.is_array(self.tcx.deref_ty(t)));
                    // `materialize` copies a `String`, a nullable, an array and a `Vec` into the destination arena but passes a
                    // class handle (and the handle inside a nullable) through with its own arena, so only the element type
                    // decides: a `String` element, last in the place, lives in the array's arena. Anything else keeps the
                    // arena it was stored with, which the array's protection says nothing about.
                    let string_elem = i + 1 == p.proj.len() && self.place_ty(p).is_some_and(|t| self.tcx.is_string(t));
                    if classes != 0 || after_enum || !array || !string_elem {
                        return false;
                    }
                }
            }
        }
        classes <= 1 && !after_enum
    }

    /// The object and slot index a `Ref` slot place names: a class field, or a payload field of an enum variant.
    fn slot_key(p: &Place) -> Option<(Local, u32)> {
        match p.proj.as_slice() {
            [Proj::Field(i)] | [Proj::Deref, Proj::Field(i)] => Some((p.local, *i)),
            [Proj::Variant(v)] | [Proj::Deref, Proj::Variant(v)] => Some((p.local, (*v + 1) << 16)),
            // The payload of a nullable (`Option` variant 0), written by a safe navigation: the slot `Variant(0).Field(0)` names.
            [Proj::Some] | [Proj::Deref, Proj::Some] => Some((p.local, 1 << 16)),
            [Proj::Variant(v), Proj::Field(i)] | [Proj::Deref, Proj::Variant(v), Proj::Field(i)] => Some((p.local, ((*v + 1) << 16) | *i)),
            // An element of an array literal, at a constant index.
            [Proj::Index(i)] => match **i {
                Operand::Const(Const::Int(k)) if (0..1 << 30).contains(&k) => Some((p.local, (1 << 30) | k as u32)),
                _ => None,
            },
            _ => None,
        }
    }

    /// The storage key of the field `x.f`, for a buffer-typed place.
    fn field_key(p: &Place) -> Option<BufKey> {
        match (Self::field_base(p), p.proj.last()) {
            (Some(b), Some(Proj::Field(i))) => Some(BufKey::Field(b, *i)),
            _ => None,
        }
    }

    /// Whether a value of `ty` holds a raw `Buf` that a bitwise copy would share with another arena. Walks the field
    /// types with a visited set, so a recursive class terminates and no type is skipped by a depth limit.
    fn holds_buf(&self, ty: TyId) -> bool {
        let mut seen: HashSet<TyId> = HashSet::new();
        let mut work = vec![ty];
        while let Some(t) = work.pop() {
            if !seen.insert(t) {
                continue;
            }
            if self.is_buf(t) {
                return true;
            }
            // `Vec` and `SegVec` have their own deep copy; any other class is copied field by field.
            if self.tcx.is_vec(t) {
                continue;
            }
            let name = crate::mono::class_instance_name(self.tcx, t).or_else(|| crate::mono::enum_instance_name(self.tcx, t));
            if let Some(fs) = name.and_then(|n| self.body.classes.get(&n)) {
                work.extend(fs.iter().copied());
            }
        }
        false
    }

    fn is_ref_temp(&self, l: Local) -> bool {
        self.body.local(l).is_some_and(|d| d.kind == LocalKind::Temp && self.tcx.is_managed_ref(d.ty))
    }

    // --- facts ---

    /// What a place holds: a bare local follows the facts, a field of `x` is in `x`'s arena. A buffer's owner is dropped when
    /// its arena is re-created (`stmt`), and the holder of a field must be a current instance (`cur_owner`).
    fn read(&self, st: &S, region: RegionId, p: &Place) -> Option<Own> {
        if p.is_bare() {
            Self::owner_fact(st, p.local)
        } else {
            Self::contained_base(p).and_then(|b| self.cur_owner(st, region, b))
        }
    }

    /// The arena `st.f` names for `l`, as a *payload owner*: only while the pointer facts of `l` do not contradict it. A call
    /// result is given its result sink as `st.f` (where the callee was told to allocate, which the lifetime checks use), but
    /// a forwarded object handle lives where its argument does: when `pv` says `l` may point into a dynamic arena other than
    /// `st.f`, (or into any when `st.f` is not dynamic), the owner is unknown and every copy, borrow and projection of `l`
    /// must read `pv`, never `st.f`.
    fn owner_fact(st: &S, l: Local) -> Option<Own> {
        let o = st.f.get(&l).copied()?;
        Self::pv_consistent(st, l, o).then_some(o)
    }

    /// #434: the owner `fv` records for a class value read out of a field, under the same provenance check.
    fn field_owner_fact(st: &S, l: Local) -> Option<Own> {
        let o = st.fv.get(&l).copied()?;
        Self::pv_consistent(st, l, o).then_some(o)
    }

    /// The single allocation site `l` names, when proven and when that site never has two instances.
    fn site_of(st: &S, l: Local) -> Option<u32> {
        let site = st.oid.get(&l).copied().or_else(|| st.pts.get(&l).filter(|m| m.len() == 1).and_then(|m| m.iter().next().copied()).filter(|s| *s != UNTRACKED))?;
        (!st.repeated.contains(&site)).then_some(site)
    }

    /// `resolve` for the owner of a counted lease (`Conf`): an `ObjectArena(l)` may also use the owner `fv` proved for a class
    /// value read out of a field. Used nowhere else, so provenance and allocation facts never see it.
    fn resolve_owner(&self, a: &ArenaTarget, region: RegionId, st: &S) -> Option<Own> {
        match a {
            ArenaTarget::ObjectArena(l) => Self::owner_fact(st, *l).or_else(|| Self::field_owner_fact(st, *l)),
            _ => self.resolve(a, region, st),
        }
    }

    fn is_class_value(&self, ty: TyId) -> bool {
        crate::mono::class_instance_name(self.tcx, self.tcx.deref_ty(ty)).is_some()
    }

    /// `x.f` with `x` a bare local and `f` one class field: the base and the field index.
    fn class_field(p: &Place) -> Option<(Local, u32)> {
        match p.proj.as_slice() {
            [Proj::Field(i)] | [Proj::Deref, Proj::Field(i)] => Some((p.local, *i)),
            _ => None,
        }
    }

    /// The class name of the object a place's holder names, for a write to `p` (`None`: not a class field).
    fn holder_class(&self, p: &Place) -> Option<String> {
        let prefix = Place { local: p.local, proj: p.proj[..p.proj.len().saturating_sub(1)].to_vec() };
        crate::mono::class_instance_name(self.tcx, self.tcx.deref_ty(self.place_ty(&prefix)?))
    }

    /// Drops what a write to `p` may change in `fo`. A write whose holder has a proven single site changes only that field of
    /// that object; any other write may reach every object of the holder's class (any class when the holder is not a class).
    fn fo_write(&self, st: &S, fo: &mut BTreeMap<(u32, u32), Own>, p: &Place) {
        let fields: Vec<u32> = p.proj.iter().filter_map(|x| if let Proj::Field(i) = x { Some(*i) } else { None }).collect();
        if fields.is_empty() {
            // A whole-object, element or payload write: no field is named.
            fo.clear();
            return;
        }
        if let Some((b, k)) = Self::class_field(p) {
            if let Some(site) = Self::site_of(st, b) {
                fo.remove(&(site, k));
                return;
            }
        }
        let class = self.holder_class(p);
        let classes = &self.site_class;
        fo.retain(|(site, k), _| !(fields.contains(k) && class.as_ref().is_none_or(|c| classes.get(site).is_none_or(|sc| sc == c))));
    }

    /// The `fo` and allocation counts after a statement, computed against the state before it.
    fn fo_transfer(&self, st: &S, s: &Statement, site: u32) -> FoNext {
        let (mut fo, mut alloc_seen, mut repeated) = (st.fo.clone(), st.alloc_seen.clone(), st.repeated.clone());
        match &s.kind {
            StmtKind::RegionExit(_) | StmtKind::RegionReset { .. } | StmtKind::CopyInto { .. } | StmtKind::Promote { .. } => fo.clear(),
            StmtKind::ArenaCreateDynamic { dst, .. } => fo.retain(|_, o| *o != Own::Dyn(*dst)),
            StmtKind::Alloc { .. } => {
                fo.retain(|(site2, _), _| *site2 != site);
                if !alloc_seen.insert(site) {
                    repeated.insert(site);
                }
            }
            _ => {}
        }
        let mut writes: Vec<&Place> = Vec::new();
        s.kind.walk(&mut |u| {
            if let Use::Def(p) | Use::Consume(p) = u {
                if !p.is_bare() {
                    writes.push(p);
                }
            }
        });
        for p in &writes {
            self.fo_write(st, &mut fo, p);
        }
        // A class value copied into a field of an object with a proven single site: its owner is what the value's own facts
        // say, never the holder's arena.
        let (dst, src) = match &s.kind {
            StmtKind::Assign(d, Rvalue::Use(Operand::Copy(src) | Operand::Move(src))) | StmtKind::Move { dst: d, src } => (d, src),
            _ => return (fo, alloc_seen, repeated),
        };
        if let (Some((base, k)), true) = (Self::class_field(dst), src.is_bare()) {
            if self.place_ty(dst).is_some_and(|t| self.is_class_value(t)) {
                if let (Some(holder), Some(owner)) = (Self::site_of(st, base), Self::owner_fact(st, src.local)) {
                    fo.insert((holder, k), owner);
                }
            }
        }
        (fo, alloc_seen, repeated)
    }

    /// The argument local whose arena owns the buffer this body returns, at a `Return` in state `st` (#434): a new allocation
    /// (`Site`) of this body, unpublished and unconsumed, with no other name that could differ, owned by a parameter.
    fn returned_buf_owner(&self, st: &S) -> Option<Local> {
        let r = self.body.ret;
        if !self.body.local(r).is_some_and(|l| self.is_buf(l.ty)) {
            return None;
        }
        let key = st.buf_id.get(&r).copied().filter(|k| matches!(k, BufKey::Site(_)))?;
        if !st.born.contains(&key) || st.unk.contains(&r) || st.may_buf.iter().any(|(l, _)| *l == r) || st.published.contains(&key) || self.is_dead(st, &Place::local(r)) {
            return None;
        }
        match Self::owner_fact(st, r)? {
            Own::Param(k) => Some(k),
            _ => None,
        }
    }

    /// Whether a buffer of this body reaches something the analysis does not follow: a call argument, a closure capture, or a
    /// copy of a container that holds one. Then no summary is given (fail closed).
    fn buf_leaves(&self, body: &Body) -> bool {
        let holds = |op: &Operand| op.place().and_then(|p| self.place_ty(p)).is_some_and(|t| self.is_buf(t) || self.holds_buf(t));
        body.blocks.iter().any(|b| {
            let stmt = b.stmts.iter().any(|s| match &s.kind {
                StmtKind::Assign(_, Rvalue::Closure { captures, .. }) => captures.iter().any(holds),
                StmtKind::CopyInto { src, .. } | StmtKind::Promote { src, .. } => self.place_ty(src).is_some_and(|t| self.is_buf(t) || self.holds_buf(t)),
                _ => false,
            });
            let term = match b.term.as_ref().map(|t| &t.kind) {
                Some(TermKind::Call { args, .. }) => args.iter().any(holds),
                Some(TermKind::CallClosure { callee, args, .. }) => holds(callee) || args.iter().any(holds),
                _ => false,
            };
            stmt || term
        })
    }

    /// The owner of the buffer a call returns, when the callee's summary names an argument whose arena holds it.
    fn call_buf_owner(&self, st: &S, region: RegionId, t: &TermKind) -> Option<Own> {
        let TermKind::Call { callee, args, dest, ret_borrows, vec_method, .. } = t else { return None };
        if !dest.is_bare() || !ret_borrows.is_empty() || vec_method.is_some() || !self.body.local(dest.local).is_some_and(|l| self.is_buf(l.ty)) {
            return None;
        }
        let idx = *self.sums.buf.get(callee)?;
        let arg = args.get(idx)?.place().filter(|p| p.is_bare())?;
        // The argument's arena, as its *current* instance: a handle read before its arena was re-created owns nothing now.
        self.cur_owner(st, region, arg.local)
    }

    /// The arena of the object `l` names, only when it is provably the *current* instance (`Ident::Cur`): an earlier instance
    /// of a re-created dynamic arena, and an object whose arena the pointer facts cannot name, have no owner for a T1 proof.
    fn cur_owner(&self, st: &S, region: RegionId, l: Local) -> Option<Own> {
        match self.ident(&ArenaTarget::ObjectArena(l), region, st) {
            Ident::Cur(o) => Some(o),
            _ => None,
        }
    }

    /// `resolve` for T1 owner comparisons: an arena named through an object must be its current instance.
    fn resolve_cur(&self, a: &ArenaTarget, region: RegionId, st: &S) -> Option<Own> {
        match self.ident(a, region, st) {
            Ident::Cur(o) => Some(o),
            _ => None,
        }
    }

    /// The one initialisation of a new storage instance, for every path that allocates (an allocating intrinsic and an owned
    /// call result): every other name of an earlier storage under the same key (a copy that survived the previous execution of
    /// the site, whether `buf_id` or `may_buf` records it) loses the key and keeps only its liveness; the new storage is live,
    /// unpublished and recorded as a real allocation.
    fn new_storage(st: &mut S, local: Local, key: BufKey) {
        let stale: Vec<Local> = st
            .buf_id
            .iter()
            .filter(|(l, k)| **k == key && **l != local)
            .map(|(l, _)| *l)
            .chain(st.may_buf.iter().filter(|(l, k)| *k == key && *l != local).map(|(l, _)| *l))
            .collect();
        // A stale name keeps its (still valid, separate) storage but loses the identity: it can no longer be published, summarised
        // or revived as the new storage. A name whose storage was already consumed stays consumed (`deadl`).
        // A name that loses one of several alternatives still may hold the value of the lost one: it is `unk`.
        for l in stale {
            st.buf_id.remove(&l);
            st.unk.insert(l);
        }
        st.may_buf.retain(|(l, k)| *k != key || *l == local);
        st.unk.remove(&local);
        st.buf_id.insert(local, key);
        st.born.insert(key);
        st.dead.remove(&key);
        st.published.remove(&key);
    }

    /// Every storage the buffer a place names may be: the one identity, the alternatives a join kept, or a field's key.
    fn storages_of(&self, st: &S, p: &Place) -> BTreeSet<BufKey> {
        if p.is_bare() {
            st.buf_id.get(&p.local).copied().into_iter().chain(st.may_buf.iter().filter(|(l, _)| *l == p.local).map(|(_, k)| *k)).collect()
        } else {
            Self::field_key(p).into_iter().collect()
        }
    }

    fn pv_consistent(st: &S, l: Local, o: Own) -> bool {
        st.pv.get(&l).is_none_or(|alts| {
            alts.iter().all(|a| match (&a.pairs, o) {
                (Some(m), Own::Dyn(n)) => m.keys().all(|k| *k == n),
                (Some(m), _) => m.is_empty(),
                // Unproven provenance proves no owner: the result sink is where the callee was told to allocate, nothing more.
                (None, _) => false,
            })
        })
    }

    /// The arenas a `Ref` operand may point into. A constant is an absent reference; anything not tracked is unknown.
    fn op_targets(&self, st: &S, op: &Operand) -> Tg {
        op.place().map_or_else(Tg::new, |p| self.place_targets(st, p))
    }

    fn place_targets(&self, st: &S, p: &Place) -> Tg {
        if p.is_bare() && self.is_ref_local(p.local) {
            st.refs.get(&p.local).cloned().unwrap_or_else(unknown)
        } else {
            unknown()
        }
    }

    /// The owners whose kind a `Ref` read from `p` may carry. A variable or value slot is in its region's arena.
    fn carriers_of(&self, st: &S, p: &Place) -> Tg {
        if !p.is_bare() {
            return Self::contained_base(p).and_then(|b| st.f.get(&b).copied()).map_or_else(unknown, |o| BTreeSet::from([o]));
        }
        // No fact is unknown, not "no obligations".
        let mut c = st.carrier.get(&p.local).cloned().unwrap_or_else(unknown);
        if let Some(d) = self.body.local(p.local).filter(|d| matches!(d.kind, LocalKind::Var | LocalKind::Val) && self.tcx.is_managed_ref(d.ty)) {
            c.insert(self.eff(d.region));
        }
        c
    }

    /// Whether arena `c` outlives a holder that lives in `region`: it is not destroyed before the holder is.
    fn outlives_holder(&self, c: Own, region: RegionId) -> bool {
        match c {
            Own::Lex(x) => self.nested(region, x),
            Own::Dyn(_) => self.scoped_parent(c).is_some_and(|q| self.nested(region, q)),
            Own::AnyScoped => false,
            _ => true,
        }
    }

    /// L0 and I1 (RFC 5.1, 5.3) for a lease that is counted whatever the arena order (`RegisterStrongRoot`): the owner
    /// is not the target, and a dynamic owner is older than its target. Free and scoped targets alike. An ordinary
    /// `Ref` operation with owner == target is an uncounted `RefKind::Arena` and is not checked here.
    fn counted_order(&self, st: &S, owner: Option<Own>, target: Own, what: &str, rep: &mut Report, si: Option<usize>) {
        if owner == Some(target) {
            rep(si, format!("Conf: {what}: L0, {target:?} holds a counted lease on itself"));
        } else if let Some(o @ Own::Dyn(_)) = owner {
            let older = !st.multi.contains(&o) && !st.multi.contains(&target) && st.older.get(&target).is_some_and(|x| x.contains(&o));
            if !older {
                rep(si, format!("Conf: {what}: I1, counted lease {o:?} -> {target:?} is not proven to go from an older arena to a newer one"));
            }
        }
    }

    /// Conf (RFC 5.4) for a lease `owner -> targets`. `classified`: the lease comes from an ordinary `Ref` operation,
    /// which is `Weak` (not counted) when the owner is the newer arena (5.2) and `Arena` when it is the target itself.
    /// `RegisterStrongRoot` is counted whatever the order, so it gets neither exemption; neither does an `adaptive` op, whose
    /// newer owner is a counted `Back` (RFC 0008 §5.2).
    #[allow(clippy::too_many_arguments)]
    fn conf(&self, st: &S, owner: Option<Own>, targets: &Tg, what: &str, classified: bool, rep: &mut Report, si: Option<usize>) {
        for t in self.expand(targets) {
            let Some(q) = self.scoped_parent(t) else { continue };
            if classified {
                if owner == Some(t) {
                    continue;
                }
                let single = |o: Own| !st.multi.contains(&o) && !st.multi.contains(&t);
                if owner.is_some_and(|o| single(o) && st.older.get(&o).is_some_and(|x| x.contains(&t))) {
                    continue;
                }
            }
            match owner {
                Some(o) if self.in_scope(o, q) => {}
                Some(o) => rep(si, format!("Conf: {what}: counted lease {o:?} -> scoped arena {t:?} is outside Scope(parent r{})", q.0)),
                None => rep(si, format!("Conf: {what}: the owner of a counted lease into scoped arena {t:?} is not proven")),
            }
        }
    }

    /// Why a lease with these targets and carriers cannot be live where region `r` ends.
    fn outlives(&self, target: &Tg, carrier: &Tg, r: RegionId) -> Option<String> {
        for t in self.expand(target) {
            if self.scoped_parent(t).is_some_and(|q| self.nested(q, r)) {
                return Some(format!("outlives the lexical parent (r{}) of its DynamicScoped target {t:?}", r.0));
            }
        }
        if let Some(t) = target.iter().find(|o| matches!(o, Own::Lex(x) if self.nested(*x, r))) {
            return Some(format!("outlives its target arena {t:?}"));
        }
        carrier.iter().find(|o| matches!(o, Own::Lex(x) if self.nested(*x, r))).map(|c| format!("outlives the arena {c:?} whose kind it carries"))
    }

    /// Region `r` ends (`reset`: its arena is cleared and reused).
    fn close(&self, st: &mut S, r: RegionId, reset: bool, rep: &mut Report, si: usize) {
        let what = if reset { "reset" } else { "end" };
        for (l, ls) in &st.live {
            if let Some(m) = self.outlives(&ls.target, &ls.carrier, r) {
                rep(Some(si), format!("Ref temporary _{} {m} at the {what} of r{}", l.0, r.0));
            }
        }
        for (l, o) in st.obs.iter_mut() {
            if o.born.contains(&r) && o.st.contains(&ObsSt::Pinned) {
                rep(Some(si), format!("observation _{} outlives the region it was taken in (r{})", l.0, r.0));
                o.st.remove(&ObsSt::Pinned);
            }
            let released: Vec<ObsSt> = o.st.iter().copied().filter(|s| matches!(s, ObsSt::Registered(a) if self.dies_with(*a, r))).collect();
            for s in released {
                o.st.remove(&s);
                o.st.insert(ObsSt::Released);
            }
            if o.st.iter().any(|s| matches!(s, ObsSt::Pinned | ObsSt::Registered(_))) {
                if let Some(m) = self.outlives(&o.target, &Tg::new(), r) {
                    rep(Some(si), format!("observation _{} {m} at the {what} of r{}", l.0, r.0));
                }
            }
        }
        st.registered.retain(|_, q| !self.nested(*q, r));
        st.rooted.retain(|_, o| !self.dies_with(*o, r));
        // A class value's owner that ends with the region is no evidence after it (`fo` is cleared by `fo_transfer`).
        st.fv.retain(|_, o| !self.dies_with(*o, r));
        // A pointer whose arena was rooted by an owner that dies here is no longer protected on those paths.
        for pv in st.pv.values_mut() {
            *pv = std::mem::take(pv)
                .into_iter()
                .map(|mut alt| {
                    for root in alt.pairs.iter_mut().flat_map(|m| m.values_mut()) {
                        if matches!(root, Root::By(os) | Root::Old(Some(os)) if os.iter().any(|o| self.dies_with(*o, r))) {
                            *root = if matches!(root, Root::Old(_)) { Root::Old(None) } else { Root::Unrooted };
                        }
                    }
                    alt
                })
                .collect();
        }
        st.cleanup.retain(|(_, a)| !self.dies_with(*a, r));
        st.stale_reg.retain(|(_, n)| !self.dies_with(Own::Dyn(*n), r));
        for (l, _) in &st.pending {
            if self.body.local(*l).is_some_and(|d| self.nested(d.region, r)) {
                rep(Some(si), format!("T1: Clone into `_{}` was never registered for release before its region ends", l.0));
            }
        }
        st.pending.retain(|(l, _)| !self.body.local(*l).is_some_and(|d| self.nested(d.region, r)));
        // The arenas that die here no longer order against anything: a later instance of the same site is a new arena.
        let gone: Vec<Own> = st.created.iter().copied().filter(|o| self.dies_with(*o, r)).collect();
        for o in gone {
            st.created.remove(&o);
            st.older.remove(&o);
        }
    }

    // --- transfer ---

    fn block(&self, bi: usize, st: &mut S, rep: &mut Report) {
        let block = &self.body.blocks[bi];
        for (si, s) in block.stmts.iter().enumerate() {
            self.stmt(st, s, self.site_base[bi] + si as u32, si, rep);
        }
        let Some(t) = &block.term else { return };
        let mut defs = Vec::new();
        let (mut tdef, mut tcons) = (Vec::new(), Vec::new());
        t.kind.walk(&mut |u| self.collect(u, &mut defs, &mut tdef, &mut tcons));
        // A callee may initialise the fields of, or publish, an object it is handed: it is no longer provably fresh.
        let mut aliased: Vec<Local> = Vec::new();
        t.kind.walk(&mut |u| Self::note_alias(st, u, &mut aliased));
        for l in aliased {
            st.fresh.remove(&l);
        }
        let args: &[Operand] = match &t.kind {
            TermKind::Call { args, .. } | TermKind::CallClosure { args, .. } => args,
            _ => &[],
        };
        // A callee may write any field of any object it can reach: no field-owner fact survives a call.
        if t.kind.is_call() {
            st.fo.clear();
        }
        // SP (amendment 3): a callee may poll before it returns, so every call is a possible collection point for the
        // caller's values and protocol state. A value handed to the call is sealed (its construction is the callee's).
        if let Some(sp) = self.sp.filter(|_| t.kind.is_call()) {
            self.arenas_ok(st, &t.kind, t.region, rep);
            if let Some(live) = sp.calls.get(&bi) {
                self.sp_check(st, live, "call", rep, None);
            }
        }
        for a in args {
            self.leaves_body(st, a, "passed to a call", rep, None);
        }
        if let TermKind::Return = t.kind {
            let owner = self.returned_buf_owner(st);
            self.ret_buf.borrow_mut().insert(bi, owner);
            self.leaves_body(st, &Operand::Copy(Place::local(self.body.ret)), "returned", rep, None);
            for (l, _) in &st.pending {
                rep(None, format!("T1: returns with the clone in _{} still waiting for its release registration", l.0));
            }
            for (l, o) in &st.obs {
                if o.st.iter().any(|s| matches!(s, ObsSt::Pinned | ObsSt::Registered(_))) {
                    rep(None, format!("observation _{} still holds its pin or a registration at return (no arena released it)", l.0));
                }
            }
        }
        for c in tcons {
            st.live.remove(&c);
        }
        let hidden: &[ArenaTarget] = match &t.kind {
            TermKind::Call { hidden, .. } | TermKind::CallClosure { hidden, .. } => hidden,
            _ => &[],
        };
        // Every operand is read as it was before the result overwrote its destination (`_r = f(move _r)`).
        let hidden_ids: Vec<Ident> = hidden.iter().map(|a| self.ident(a, t.region, st)).collect();
        // The result's owner facts come from the same pre-call identities: an operand that is not exactly identified makes the
        // owner unknown (never a unique owner from the operands that happen to resolve), and every alternative is kept.
        let hidden_own: Vec<Option<Own>> = hidden_ids.iter().map(|i| if let Ident::Cur(o) = i { Some(*o) } else { None }).collect();
        let hidden_alts: Vec<Option<Pv>> = hidden.iter().zip(&hidden_ids).map(|(a, i)| if *i == Ident::Unknown { self.arena_alts(st, a) } else { None }).collect();
        let arg_reach: Vec<Option<BTreeMap<Local, Root>>> = match &t.kind {
            TermKind::Call { args, .. } | TermKind::CallClosure { args, .. } => args.iter().filter(|a| a.place().is_some()).map(|a| self.arg_reach(st, a, t.region)).collect(),
            _ => Vec::new(),
        };
        let prev = Self::snap(st, &defs);
        // #434: the owner a callee's returned buffer has, read before the result overwrites its destination.
        let buf_owner = self.call_buf_owner(st, t.region, &t.kind);
        for d in &defs {
            if st.pending.iter().any(|(l, _)| l == d) {
                rep(None, format!("T1: the clone in _{} is overwritten by a call result before its release registration", d.0));
            }
            if st.registered.contains_key(d) {
                rep(None, format!("T1: registered Ref slot _{} is overwritten by a call result without releasing its lease", d.0));
            }
            self.kill(st, *d);
            if let Some(o) = buf_owner.filter(|_| matches!(&t.kind, TermKind::Call { dest, .. } if dest.is_bare() && dest.local == *d)) {
                // A new allocation of this call: its storage is live and unpublished, in the arena of the argument.
                let key = BufKey::Site(TERM_SITE + bi as u32);
                st.f.insert(*d, o);
                Self::new_storage(st, *d, key);
            }
            // What a callee returns may point anywhere an argument could reach, and it was re-homed into an arena the call
            // was given, so it carries the kind of one of those.
            let exact = hidden_own.iter().all(Option::is_some);
            let mut c: Tg = hidden_own.iter().flatten().copied().collect();
            if hidden.is_empty() {
                c.insert(self.eff(t.region));
            }
            if self.is_ref_local(*d) {
                st.refs.insert(*d, unknown());
                // The known arenas stay lifetime obligations; an operand that is not exactly identified adds an unknown one.
                let mut carrier = c.clone();
                if !exact {
                    carrier.extend(unknown());
                }
                st.carrier.insert(*d, carrier);
            } else if self.body.local(*d).is_some_and(|l| self.tcx.is_callable(l.ty)) {
                // No interprocedural proof that a returned closure holds no scoped `Ref` (an object argument may hold one in a
                // field), so it is treated as possibly capturing any scoped arena of this body.
                st.caps.insert(*d, unknown());
            } else if let (true, 1, Some(only), true) = (exact, c.len(), c.iter().next().copied(), self.body.local(*d).is_some_and(|l| !self.is_buf(l.ty))) {
                // An object or enum result lives in the one arena the call was given.
                st.f.insert(*d, only);
            }
        }
        // What the callee returned lives in an arena the call was given, or is one of its arguments.
        let mut inputs: Vec<Input> = hidden_ids.iter().zip(hidden_alts).map(|(i, alts)| alts.map_or(Input::Arena(*i), Input::Alts)).collect();
        if hidden.is_empty() {
            inputs.push(Input::Arena(Ident::Cur(self.eff(t.region))));
        }
        t.kind.walk(&mut |u| inputs.extend(self.local_input(u)));
        let aliases_args = matches!(&t.kind, TermKind::Call { ret_borrows, vec_method, .. } if !ret_borrows.is_empty() || vec_method.is_some());
        // The result origin is evidence from the planner (`RetOrigin`), never guessed from an empty `ret_borrows`.
        let how = match &t.kind {
            TermKind::Call { ret_origin: RetOrigin::Fresh, .. } if !aliases_args => Derivation::CallFresh,
            TermKind::Call { .. } | TermKind::CallClosure { .. } => Derivation::CallDependent,
            _ => Derivation::Bind,
        };
        self.derive(st, &defs, &inputs, how, &prev);
        self.derive_ref_old(st, &defs, &inputs, &prev);
        // A reference returned by a call may point into an arena the call was given to build it in, **or** at anything an
        // argument can reach (`ret_borrows` is empty for ordinary calls, and a `Ref` argument can be returned or rehomed with
        // its target unchanged). So the target is known only when every argument is a scalar, a text, or a `Ref` whose own
        // target is known; an object, a closure or an array an argument holds may carry a reference, which is unproven.
        for d in &defs {
            if !self.body.local(*d).is_some_and(|l| self.tcx.is_managed_ref(l.ty)) {
                continue;
            }
            let mut pairs: Option<BTreeMap<Local, Root>> = if aliases_args { None } else { Some(BTreeMap::new()) };
            let join_in = |pairs: &mut Option<BTreeMap<Local, Root>>, add: Option<BTreeMap<Local, Root>>| {
                *pairs = match (pairs.take(), add) {
                    (Some(mut m), Some(x)) => {
                        for (n, r) in x {
                            let r = merge_root(m.get(&n), &r);
                            m.insert(n, r);
                        }
                        Some(m)
                    }
                    _ => None,
                };
            };
            for i in &inputs {
                let id = match i {
                    Input::Arena(id) => id,
                    Input::Alts(alts) => {
                        for a in alts {
                            join_in(&mut pairs, a.pairs.clone());
                        }
                        continue;
                    }
                    _ => continue,
                };
                let add = match id {
                    Ident::Cur(Own::Dyn(n)) => Some(BTreeMap::from([(*n, Self::root_state(st, *n))])),
                    Ident::Old(n) => Some(BTreeMap::from([(*n, Root::Old(None))])),
                    Ident::Cur(_) => Some(BTreeMap::new()),
                    Ident::Unknown => None,
                };
                join_in(&mut pairs, add);
            }
            for add in &arg_reach {
                join_in(&mut pairs, add.clone());
            }
            if let TermKind::CallClosure { callee, .. } = &t.kind {
                // The closure's environment may hold references too.
                if callee.place().is_some() {
                    join_in(&mut pairs, None);
                }
            }
            self.set_ref_pv(st, *d, pairs);
        }
        for d in tdef {
            st.live.insert(d, Lease { target: unknown(), carrier: Tg::new() });
        }
    }

    /// The safepoint condition (RFC 0008 8.4) at a `CollectionSafepoint` or a call, which may collect: no open T1
    /// window (a clone not yet registered for release), no object under construction, and every local that is used
    /// afterwards and reaches its payload directly has a *proven* protection path: its observation is still held, or
    /// everything it may point into is protected (see `derive`). Missing provenance is a finding, never "safe". `Ref`
    /// handles protect themselves (Strong/Back by their own counted lease, Arena/Borrow structurally) and a Weak needs
    /// nothing: it never demands a live target.
    fn sp_check(&self, st: &S, live: &BTreeSet<Local>, what: &str, rep: &mut Report, si: Option<usize>) {
        for (l, _) in &st.pending {
            rep(si, format!("SP: T1 window open at the {what}: the clone in _{} is not registered for release", l.0));
        }
        // O1 (RFC 5.6): an observation whose slot may already be consumed on one path and still holds its pin on another
        // is in a transient state: nothing proves whether the next release (or the registry) frees it.
        for (o, x) in &st.obs {
            if x.st.contains(&ObsSt::Released) && x.st.iter().any(|s| matches!(s, ObsSt::Pinned | ObsSt::Registered(_))) {
                rep(si, format!("SP: observation _{} is released on some paths and still pinned on others at the {what}", o.0));
            }
        }
        // Only an object still used afterwards matters: one that is never named again cannot be seen half-built.
        // An object stays visible after the local that built it is dead when it was stored into another object, and a
        // stale one is never proven complete. An unpublished one that no live local names cannot be reached by anything.
        for (site, missing) in st.building.iter().filter(|(site, _)| st.esc.contains(site) || st.stale.contains(site) || st.pts.iter().any(|(l, ss)| live.contains(l) && ss.contains(site))) {
            let named: Vec<String> = st.pts.iter().filter(|(l, ss)| live.contains(l) && ss.contains(site)).map(|(l, _)| format!("_{}", l.0)).collect();
            rep(si, format!("SP: the object allocated at site {site} ({}) may be under construction at the {what} ({} slot(s) unwritten)", if named.is_empty() { "published".to_string() } else { named.join(", ") }, missing.len()));
        }
        for site in st.stale.iter().filter(|site| !st.building.contains_key(site) && st.pts.iter().any(|(l, ss)| live.contains(l) && ss.contains(site))) {
            rep(si, format!("SP: an earlier object allocated at site {site} may still be under construction at the {what}"));
        }
        for l in live {
            let Some(d) = self.body.local(*l) else { continue };
            if matches!(d.kind, LocalKind::Hidden(_)) || !self.tcx.uses_arena_storage(d.ty) || self.tcx.is_managed_ref(d.ty) {
                continue;
            }
            // Two independent protection paths per way the pointer got its value: an observation pin that is still held,
            // or every arena the payload may live in being protected.
            let held = |p: &Pin| self.held(st, p);
            let Some(alts) = st.pv.get(l).filter(|a| !a.is_empty()) else {
                rep(si, format!("SP: _{} has no proven protection path at the {what} (its provenance is unknown)", l.0));
                continue;
            };
            for alt in alts.iter().filter(|a| !a.obs.iter().any(held)) {
                match &alt.pairs {
                    None => match alt.obs.iter().map(|Pin::Obs(o)| o).next() {
                        Some(o) => rep(si, format!("SP: payload handle _{} is used after the {what} but observation _{} may be released there", l.0, o.0)),
                        None => rep(si, format!("SP: _{} has no proven protection path at the {what} (its provenance is unknown)", l.0)),
                    },
                    Some(m) => {
                        for (n, r) in m.iter().filter(|(_, r)| !self.root_ok(st, r)) {
                            let why = if matches!(r, Root::Old(_)) { "belongs to an earlier instance of the arena and has no strong root" } else { "has no protected strong root" };
                            rep(si, format!("SP: _{} points into dynamic arena _{} that {why} at the {what}", l.0, n.0));
                            if let Some(Pin::Obs(o)) = alt.obs.iter().next() {
                                rep(si, format!("SP: payload handle _{} is used after the {what} but observation _{} may be released there", l.0, o.0));
                            }
                        }
                    }
                }
            }
        }
    }

    // --- SP provenance ---

    /// The dynamic arenas a reference value read from `src` may point into, with the identity of each (`Old` stays `Old`).
    /// A reference held in a **local** is judged by that local's own tracked target (`pv`, filled at `Create`, `Clone`,
    /// `MoveOut`, `Store`, `Rehome` and copies), never by where the local is declared. A reference read from a **field**
    /// of an object is, by the structural rule of RFC 0008 8.4, an `ArenaRef`/borrow into the arena of the object that holds
    /// it or an ancestor of it: it is protected exactly when the holder is, in the same instance. `None`: not provable.
    fn ref_val_pairs(&self, st: &S, src: &Operand) -> Option<BTreeMap<Local, Root>> {
        let Some(p) = src.place() else { return Some(BTreeMap::new()) };
        let alts = st.pv.get(&p.local).filter(|a| !a.is_empty())?;
        // Only an `ArenaRef` read from a field is structural (same arena or an ancestor of its holder's). An adaptive `Ref`
        // there may be a Weak/Back handle to a different arena entirely: its target is not the holder's.
        if !p.is_bare() && !(self.contained(p) && self.place_ty(p).is_some_and(|t| self.tcx.is_arena_ref(t))) {
            return None;
        }
        let mut out: BTreeMap<Local, Root> = BTreeMap::new();
        for a in alts {
            for (n, r) in a.pairs.as_ref()? {
                let r = merge_root(out.get(n), r);
                out.insert(*n, r);
            }
        }
        Some(out)
    }

    /// Where a reference a callee returns may point because of the call argument `a`, as it stands in `st` (before the call
    /// result is written): a `Ref` by its own target; text and scalars nowhere; an object whose class holds no handle only at
    /// its own payload, in its own arena (the callee may hand back a reference to it); anything else is unproven.
    fn arg_reach(&self, st: &S, a: &Operand, region: RegionId) -> Option<BTreeMap<Local, Root>> {
        let p = a.place()?;
        let ty = self.place_ty(p)?;
        if self.tcx.is_managed_ref(ty) {
            return self.ref_val_pairs(st, a);
        }
        if !self.tcx.uses_arena_storage(ty) || self.tcx.is_text(ty) {
            return Some(BTreeMap::new());
        }
        // shortcut: only a bare local of a class with no handle-carrying field; nested objects, arrays, enums stay unproven.
        let fields = crate::mono::class_instance_name(self.tcx, self.tcx.deref_ty(ty)).and_then(|n| self.body.classes.get(&n))?;
        if !p.is_bare() || self.tcx.is_array(self.tcx.deref_ty(ty)) || fields.iter().any(|f| crate::mir::plan::carries(self.tcx, *f)) {
            return None;
        }
        match self.ident(&ArenaTarget::Home(p.local), region, st) {
            Ident::Cur(Own::Dyn(n)) => Some(BTreeMap::from([(n, Self::root_state(st, n))])),
            Ident::Old(n) => Some(BTreeMap::from([(n, Root::Old(None))])),
            Ident::Cur(_) => Some(BTreeMap::new()),
            Ident::Unknown => None,
        }
    }

    /// Records where the reference now held by the local `dst` points, so an `Observe` of it is judged by its target.
    fn set_ref_pv(&self, st: &mut S, dst: Local, pairs: Option<BTreeMap<Local, Root>>) {
        st.pv.insert(dst, BTreeSet::from([Alt { pairs, obs: BTreeSet::new() }]));
    }

    /// The dynamic arenas an adaptive `Ref` with these targets may point into. The static type does not say whether the
    /// runtime kind is Strong, Back or Weak, so the handle itself proves nothing: only where the target lives.
    fn target_pairs(&self, st: &S, local: Option<Local>, tg: Option<&Tg>) -> Option<BTreeMap<Local, Root>> {
        let mut out = BTreeMap::new();
        let old = local.and_then(|l| st.ref_old.get(&l));
        for o in tg? {
            match o {
                Own::Dyn(n) => {
                    // The target may be an earlier instance of the arena: the roots of the current one say nothing about it.
                    let r = if old.is_some_and(|x| x.contains(n)) { Root::Old(None) } else { Self::root_state(st, *n) };
                    let r = merge_root(out.get(n), &r);
                    out.insert(*n, r);
                }
                Own::Empty | Own::Lex(_) | Own::Root | Own::Sink | Own::CallerParent | Own::Param(_) => {}
                _ => return None,
            }
        }
        Some(out)
    }

    /// Whether a pin still holds: the observation it names is pinned or registered on every path.
    fn held(&self, st: &S, p: &Pin) -> bool {
        match p {
            // The slot is pinned or registered on every path, **and** every release registration the slot has ever had
            // (it survives `ObservationRelease` and slot reuse) belongs to an arena that is itself protected, in its
            // current instance: when that arena is destroyed its registry consumes whatever the slot holds then.
            Pin::Obs(o) => {
                st.obs.get(o).is_some_and(|x| !x.st.is_empty() && x.st.iter().all(|s| matches!(s, ObsSt::Pinned | ObsSt::NoPin | ObsSt::Registered(_))))
                    && st.stale_reg.iter().all(|(slot, _)| slot != o)
                    && st.cleanup.iter().filter(|(slot, _)| slot == o).all(|(_, a)| match a {
                        Own::Dyn(n) => self.root_ok(st, &Self::root_state(st, *n)),
                        _ => true,
                    })
            }
        }
    }

    /// The arena an operand names **and which instance of it**. `Home(l)` and `ObjectArena(l)` are read from the handle in
    /// `l` at run time (`arena_target_ptr`), not from the region `l` was declared in, so they inherit the identity of the
    /// object `l` names: its arena `st.f` says which arena, the provenance `pv` says whether it is still the current
    /// instance. An object that was allocated before its arena local was created again names an earlier instance.
    fn ident(&self, a: &ArenaTarget, region: RegionId, st: &S) -> Ident {
        match a {
            // `Ref`, text and array values carry no arena of their own: lowering gives them the arena of the region they were
            // declared in (`ref_homes`, `declare_local`), a static, lexical fact of the body.
            ArenaTarget::Home(l) if self.body.local(*l).is_some_and(|d| self.tcx.is_managed_ref(d.ty) || self.tcx.is_text(d.ty) || self.tcx.is_array(self.tcx.deref_ty(d.ty))) => {
                self.body.local(*l).map_or(Ident::Unknown, |d| Ident::Cur(self.eff(d.region)))
            }
            ArenaTarget::Home(l) | ArenaTarget::ObjectArena(l) => match Self::owner_fact(st, *l) {
                None => Ident::Unknown,
                Some(Own::Dyn(n)) => match st.pv.get(l).filter(|v| !v.is_empty()) {
                    Some(v) if v.iter().any(|a| matches!(a.pairs.as_ref().and_then(|m| m.get(&n)), Some(Root::Old(_)))) => Ident::Old(n),
                    // Known only when every way the object got its value names this one arena and no other dynamic arena: an
                    // object that may live elsewhere (a returned borrow of an argument from another arena) has no provable arena.
                    Some(v) if v.iter().all(|a| a.pairs.as_ref().is_some_and(|m| m.contains_key(&n) && m.len() == 1)) => Ident::Cur(Own::Dyn(n)),
                    _ => Ident::Unknown,
                },
                Some(o) => Ident::Cur(o),
            },
            _ => self.resolve(a, region, st).map_or(Ident::Unknown, Ident::Cur),
        }
    }

    /// The one arena that holds a root registered through `owner`, as a link of the root chain: the current arena it names,
    /// or the end owner when the owner is an object read from an earlier instance (or one of several arenas) whose own
    /// chain was proven: the registration then lasts as long as that end owner. `None`: not provable, no root is added.
    fn owner_leaf(&self, st: &S, owner: &ArenaTarget, region: RegionId) -> Option<Own> {
        if let Ident::Cur(o) = self.ident(owner, region, st) {
            return Some(o);
        }
        let (ArenaTarget::Home(l) | ArenaTarget::ObjectArena(l)) = owner else { return None };
        let mut leaves: BTreeSet<Own> = BTreeSet::new();
        for alt in st.pv.get(l).filter(|v| !v.is_empty())? {
            let pairs = alt.pairs.as_ref().filter(|m| !m.is_empty())?;
            for r in pairs.values() {
                match r {
                    Root::By(ls) | Root::Old(Some(ls)) => leaves.extend(ls.iter().copied()),
                    _ => return None,
                }
            }
        }
        (leaves.len() == 1).then(|| leaves.into_iter().next()).flatten()
    }

    /// A pointer local a statement reads, as an input of the provenance it derives. Hidden locals (arenas, scopes) carry
    /// no payload.
    fn local_input(&self, u: Use<'_>) -> Option<Input> {
        match u {
            Use::Read(p) | Use::Consume(p) | Use::Op(Operand::Copy(p) | Operand::Move(p) | Operand::Reborrow(p)) => {
                // Protection of a holder is not protection of every payload reachable from it: only a read that stays inside
                // the holder's own arena (`contained_base`) inherits it.
                // A projected read of a value with no pointer (an `i32` element) carries nothing to derive from.
                if !p.is_bare() && self.place_ty(p).is_some_and(|t| !self.tcx.uses_arena_storage(t) && !self.tcx.is_managed_ref(t)) {
                    return None;
                }
                Some(if p.is_bare() || self.contained(p) { Input::Local(p.local) } else { Input::Unknown })
            }
            _ => None,
        }
    }

    /// The root state of arena `n` for a pointer that flows into it now.
    fn root_state(st: &S, n: Local) -> Root {
        Self::chain(st, n, &mut BTreeSet::new()).map_or(Root::Unrooted, Root::By)
    }

    /// The end owners of the root chain of dynamic arena `n`, when every link is rooted: a dynamic owner needs its own
    /// root in turn. Facts are read from the state of the path being analysed, so a join cannot mix the links of
    /// different paths. A cycle of owners has no end owner and protects nothing.
    fn chain(st: &S, n: Local, seen: &mut BTreeSet<Local>) -> Option<BTreeSet<Own>> {
        if !seen.insert(n) {
            return None;
        }
        match *st.rooted.get(&n)? {
            Own::Dyn(m) => Self::chain(st, m, seen),
            // Only arenas a collection never frees end a chain; an owner this body cannot name (`Foreign`, `AnyScoped`, `Empty`)
            // proves nothing.
            o @ (Own::Lex(_) | Own::Root | Own::Sink | Own::CallerParent | Own::Param(_)) => Some(BTreeSet::from([o])),
            _ => None,
        }
    }

    /// A pointer local `d` written by a statement lives where its inputs live: what a copy, borrow, field load, slice,
    /// pattern bind or call result points into is protected exactly when everything it was derived from is. An input
    /// whose provenance is unknown, or a `Ref`, makes the result unknown. When the arena of the result is known
    /// (`st.f`, set by the transfer function) that arena decides.
    fn snap(st: &S, defs: &[Local]) -> Snap {
        Snap {
            pv: defs.iter().filter_map(|d| st.pv.get(d).map(|a| (*d, a.clone()))).collect(),
            ref_old: defs.iter().filter_map(|d| st.ref_old.get(d).map(|a| (*d, a.clone()))).collect(),
        }
    }

    /// A `Ref` local defined by a statement inherits which of its target arenas may be earlier instances from the `Ref`
    /// locals the statement reads (clone, move, store, rehome, copy).
    fn derive_ref_old(&self, st: &mut S, defs: &[Local], inputs: &[Input], prev: &Snap) {
        for d in defs {
            if !self.body.local(*d).is_some_and(|l| self.tcx.is_managed_ref(l.ty)) {
                continue;
            }
            let mut old: BTreeSet<Local> = BTreeSet::new();
            for i in inputs {
                if let Input::Local(l) = i {
                    old.extend(prev.ref_old.get(l).or_else(|| st.ref_old.get(l)).into_iter().flatten().copied());
                }
            }
            if old.is_empty() {
                st.ref_old.remove(d);
            } else {
                st.ref_old.insert(*d, old);
            }
        }
    }

    /// Derives the provenance of `defs` from `inputs` under one [`Derivation`] category.
    fn derive(&self, st: &mut S, defs: &[Local], inputs: &[Input], how: Derivation, prev: &Snap) {
        let arena_alt = |st: &S, o: Option<Own>| match o {
            None => unproven(),
            Some(Own::Dyn(n)) => Alt { pairs: Some(BTreeMap::from([(n, Self::root_state(st, n))])), obs: BTreeSet::new() },
            Some(_) => Alt { pairs: Some(BTreeMap::new()), obs: BTreeSet::new() },
        };
        for d in defs {
            let Some(decl) = self.body.local(*d) else { continue };
            if matches!(decl.kind, LocalKind::Hidden(_)) || !self.tcx.uses_arena_storage(decl.ty) || self.tcx.is_managed_ref(decl.ty) {
                continue;
            }
            // `from_inputs`: the result may point into an argument whatever arena the call was given (a returned borrow, an
            // element of a container), so the arena the transfer function derived does not decide.
            // A callable result is never `CallFresh`: its environment may hold captures.
            let how = if how == Derivation::CallFresh && self.tcx.is_callable(decl.ty) { Derivation::CallDependent } else { how };
            let fresh = how == Derivation::CallFresh;
            let own = st.f.get(d).copied().filter(|_| how.arena_decides());
            // What each input says on its own: its ways (a pointer), or the arena itself.
            let mut parts: Vec<Pv> = Vec::new();
            // Arena operands that name an earlier instance or cannot be proven: they override what `st.f` says.
            let mut arena_override: Vec<Alt> = Vec::new();
            let mut seen: BTreeSet<Local> = BTreeSet::new();
            for i in inputs {
                if fresh && matches!(i, Input::Local(_) | Input::Unknown) {
                    continue;
                }
                match i {
                    Input::Arena(id) => match (id, own) {
                        (Ident::Cur(o), None) => parts.push(BTreeSet::from([arena_alt(st, Some(*o))])),
                        (Ident::Old(n), _) => {
                            let alt = Alt { pairs: Some(BTreeMap::from([(*n, Root::Old(None))])), obs: BTreeSet::new() };
                            arena_override.push(alt.clone());
                            parts.push(BTreeSet::from([alt]));
                        }
                        (Ident::Unknown, _) => {
                            arena_override.push(unproven());
                            parts.push(BTreeSet::from([unproven()]));
                        }
                        (Ident::Cur(_), Some(_)) => {}
                    },
                    Input::Unknown => parts.push(BTreeSet::from([unproven()])),
                    Input::Alts(alts) => parts.push(alts.clone()),
                    Input::Local(l) if !seen.insert(*l) => {}
                    Input::Local(l) => {
                        let Some(ld) = self.body.local(*l) else { continue };
                        let is_ref = self.tcx.is_managed_ref(ld.ty);
                        if matches!(ld.kind, LocalKind::Hidden(_)) || !(self.tcx.uses_arena_storage(ld.ty) || is_ref) {
                            continue;
                        }
                        // A `Ref` argument or capture keeps its own target alive and hands no raw pointer to a callee's result
                        // or a closure's environment; anywhere else it says nothing about where the result lives.
                        if is_ref && how.refs_ok() {
                            continue;
                        }
                        parts.push(if is_ref { BTreeSet::from([unproven()]) } else { prev.pv.get(l).or_else(|| st.pv.get(l)).filter(|a| !a.is_empty()).cloned().unwrap_or_else(|| BTreeSet::from([unproven()])) });
                    }
                }
            }
            let alts: Pv = match own {
                // The transfer function knows the arena: it decides, and a pin the inputs all share still counts.
                Some(o) => {
                    // A call result is built by the callee in that arena: an argument's pin protects the argument's own payload, not it.
                    let obs = if fresh || how == Derivation::Bind { BTreeSet::new() } else { parts.iter().flat_map(|p| p.iter().map(|a| a.obs.clone())).reduce(|a, b| a.intersection(&b).copied().collect()).unwrap_or_default() };
                    let mut alt = arena_alt(st, Some(o));
                    // An arena operand that names an earlier instance or cannot be proven overrides what `st.f` says.
                    for x in &arena_override {
                        alt = both(&alt, x);
                    }
                    // A copy of a handle keeps the root state the handle already had: a handle to an earlier instance of the
                    // arena stays `Old`, whatever the current instance is rooted by.
                    if let (Own::Dyn(n), Some(m)) = (o, alt.pairs.as_mut()) {
                        let carried = parts.iter().flatten().filter_map(|a| a.pairs.as_ref()?.get(&n)).fold(None, |acc: Option<Root>, r| Some(merge_root(acc.as_ref(), r)));
                        if let Some(r) = carried {
                            m.insert(n, r);
                        }
                    }
                    let mut out = BTreeSet::from([Alt { obs, ..alt }]);
                    // Unknown provenance is not made known by an unrelated arena fact: an alias of an unproven input stays so.
                    if !fresh && how != Derivation::Bind && parts.iter().flatten().any(|a| a.pairs.is_none() && a.obs.is_empty()) {
                        out.insert(unproven());
                    }
                    out
                }
                None if parts.is_empty() => BTreeSet::from([Alt { pairs: Some(BTreeMap::new()), obs: BTreeSet::new() }]),
                None => parts.into_iter().reduce(|a, b| cap(a.iter().flat_map(|x| b.iter().map(|y| both(x, y))).collect())).unwrap_or_default(),
            };
            st.pv.insert(*d, cap(alts));
        }
    }

    /// Every dynamic arena a call is handed to allocate its result in must be protected there: the callee polls, and its
    /// result pointer lives in that arena.
    fn arenas_ok(&self, st: &S, t: &TermKind, region: RegionId, rep: &mut Report) {
        let hidden: &[ArenaTarget] = match t {
            TermKind::Call { hidden, .. } | TermKind::CallClosure { hidden, .. } => hidden,
            _ => return,
        };
        for a in hidden {
            match self.ident(a, region, st) {
                Ident::Cur(Own::Dyn(n)) if !self.root_ok(st, &Self::root_state(st, n)) => rep(None, format!("SP: dynamic arena _{} handed to the call has no protected strong root", n.0)),
                Ident::Old(n) => rep(None, format!("SP: the call is handed an earlier instance of dynamic arena _{} that has no protected strong root", n.0)),
                // The callee polls while it allocates there: an arena this body cannot identify has no proof of protection.
                // No unique identity is not unknown protection: every arena the operand may name must be rooted (pv alternatives).
                Ident::Unknown if !self.arena_alts(st, a).is_some_and(|alts| alts.iter().all(|x| x.pairs.iter().flatten().all(|(_, r)| self.root_ok(st, r)))) => rep(None, "SP: the call is handed an arena whose identity is not provable and not every arena it may name is protected".to_string()),
                _ => {}
            }
        }
    }

    /// The alternatives for the arena a `Home`/`ObjectArena` operand may name, from the pointer facts of the object: `None`
    /// unless every way the object got its value names its arenas (a path with unknown provenance has no proof).
    fn arena_alts(&self, st: &S, a: &ArenaTarget) -> Option<Pv> {
        let (ArenaTarget::Home(l) | ArenaTarget::ObjectArena(l)) = a else { return None };
        let alts = st.pv.get(l).filter(|v| !v.is_empty())?;
        alts.iter().all(|x| x.pairs.is_some()).then(|| alts.iter().map(|x| Alt { pairs: x.pairs.clone(), obs: BTreeSet::new() }).collect())
    }

    fn root_ok(&self, _st: &S, r: &Root) -> bool {
        matches!(r, Root::By(_))
    }

    /// The slots an allocation leaves unwritten: every field of an object, every payload field of the variant an enum
    /// slot holds, every element of an array. A string is written by the intrinsic that allocates it.
    fn alloc_slots(&self, l: Local, kind: &AllocKind) -> BTreeSet<u32> {
        // A unit field holds nothing, so no store writes it.
        let unit = self.tcx.prim_id(crate::hir::Prim::Unit);
        let slots = |name: &str| -> Vec<u32> { self.body.classes.get(name).into_iter().flatten().enumerate().filter(|(_, t)| **t != unit).map(|(i, _)| i as u32).collect() };
        match kind {
            AllocKind::Object { class } => slots(class).into_iter().collect(),
            AllocKind::EnumSlot { enum_name, variant } => slots(&format!("{enum_name}@{variant}")).into_iter().map(|i| ((variant + 1) << 16) | i).collect(),
            AllocKind::Array => {
                let len = self.body.local(l).and_then(|d| self.tcx.array_len(d.ty)).unwrap_or(0);
                (0..len).map(|k| (1 << 30) | k).collect()
            }
            AllocKind::String => BTreeSet::new(),
        }
    }

    fn collect(&self, u: Use<'_>, defs: &mut Vec<Local>, tdef: &mut Vec<Local>, tcons: &mut Vec<Local>) {
        let temp = |p: &Place| (p.is_bare() && self.is_ref_temp(p.local)).then_some(p.local);
        match u {
            Use::Def(p) => {
                if p.is_bare() {
                    defs.push(p.local);
                }
                tdef.extend(temp(p));
            }
            Use::Local(l) => defs.push(l),
            Use::Consume(p) | Use::Op(Operand::Move(p)) => tcons.extend(temp(p)),
            _ => {}
        }
    }

    /// A `Ref` whose target may be a `DynamicScoped` arena may not leave the body by a call or a return, and neither may a
    /// closure value that captured one: the callee or the caller could store it under an owner outside `Scope(parent)`.
    /// Capturing it inside the body is allowed (see the Conf rule for owned captures). The planner keeps such groups out
    /// of those flows (P3); this checks it. An unknown target, and a projected `Ref` place, count as possibly scoped.
    fn leaves_body(&self, st: &S, op: &Operand, how: &str, rep: &mut Report, si: Option<usize>) {
        let Some(p) = op.place() else { return };
        // A projected callable (`holder.callback`, or a place whose type is unknown) leaves with every capture its holder
        // carries. Other projected places are not tracked here.
        if !p.is_bare() && !self.place_ty(p).is_none_or(|t| self.tcx.is_callable(t) || self.tcx.is_managed_ref(t)) {
            return;
        }
        // A `Ref` by its targets; a closure value by the scoped targets it captured.
        // A projected `Ref` (`obj.ref_field`) has unknown targets, as `place_targets` says.
        let projected_ref = !p.is_bare() && self.place_ty(p).is_some_and(|t| self.tcx.is_managed_ref(t));
        let tg = if projected_ref || (p.is_bare() && self.is_ref_local(p.local)) { self.place_targets(st, p) } else { st.caps.get(&p.local).cloned().unwrap_or_default() };
        if let Some(t) = self.expand(&tg).first() {
            rep(si, format!("Conf: a Ref that may point into scoped arena {t:?} is {how}"));
        }
    }

    /// The locals that may name the object `l` names: no alias analysis, so every local of the same type. A closure stored
    /// into a field is held by all of them (an alias made before the store included).
    fn holders_of(&self, l: Local) -> Vec<Local> {
        let Some(ty) = self.body.local(l).map(|d| d.ty) else { return vec![l] };
        let same = |d: &LocalDecl| d.ty == ty && !matches!(d.kind, LocalKind::Hidden(_));
        let mut out: Vec<Local> = self.body.locals.iter().enumerate().filter(|(_, d)| same(d)).map(|(i, _)| Local(i as u32)).collect();
        if !out.contains(&l) {
            out.push(l);
        }
        out
    }

    fn kill(&self, st: &mut S, l: Local) {
        st.fresh.remove(&l);
        st.pts.remove(&l);
        st.ref_old.remove(&l);
        st.pv.remove(&l);
        st.rooted.remove(&l);
        st.f.remove(&l);
        st.oid.remove(&l);
        st.fv.remove(&l);
        st.unk.remove(&l);
        st.refs.remove(&l);
        st.carrier.remove(&l);
        st.caps.remove(&l);
        st.buf_id.remove(&l);
        st.may_buf.retain(|(x, _)| *x != l);
        st.flag.remove(&l);
        st.deadl.remove(&l);
        // A consumed `l.f` may still be reachable through another name of the object, and `l` is about to name another
        // object, so a later store through `l` must not revive it: the mark moves to a base no local can ever be.
        let moved: Vec<BufKey> = st.dead.iter().filter(|k| matches!(k, BufKey::Field(b, _) if *b == l)).copied().collect();
        for k in moved {
            st.dead.remove(&k);
            if let BufKey::Field(_, i) = k {
                st.dead.insert(BufKey::Field(Local(u32::MAX), i));
            }
        }
        // Marks on `l.f` stay: another local may name the same object, so the old storage can still be reachable.
        // Nothing here revives it; only a store into a field does.
    }

    /// Whether the buffer a place names may have been consumed by a relocation.
    fn is_dead(&self, st: &S, p: &Place) -> bool {
        if p.is_bare() {
            st.deadl.contains(&p.local) || st.buf_id.get(&p.local).is_some_and(|k| Self::key_dead(st, k)) || st.may_buf.iter().any(|(l, k)| *l == p.local && Self::key_dead(st, k))
        } else {
            Self::field_key(p).is_some_and(|k| Self::key_dead(st, &k))
        }
    }

    /// `x.f` and `y.f` may be the same storage (two locals can name one object; no alias analysis is used), so a
    /// consumed field is consumed under every base local until a store revives the exact path that consumed it.
    fn key_dead(st: &S, k: &BufKey) -> bool {
        match k {
            BufKey::Field(_, i) => st.dead.iter().any(|d| matches!(d, BufKey::Field(_, j) if j == i)),
            BufKey::Site(_) => st.dead.contains(k),
        }
    }

    fn live_buf(&self, st: &S, p: &Place, rep: &mut Report, si: usize) {
        if self.is_dead(st, p) {
            rep(Some(si), format!("T1: `_{}` names a buffer whose storage may have been relocated by a grow", p.local.0));
        }
    }

    /// A buffer written into a field of the object `x`: `x`'s arena must own it.
    fn field_store(&self, st: &S, region: RegionId, dst: &Place, owner: Option<Own>, rep: &mut Report, si: usize) {
        // The holder's owner as a *payload* owner (`owner_fact`): a forwarded or call-result object has its result sink as `st.f`.
        let expected = Self::field_base(dst).and_then(|b| self.cur_owner(st, region, b));
        let ok = match (owner, expected) {
            (Some(Own::Empty), _) => true,
            (Some(o), Some(e)) => o == e,
            _ => false,
        };
        if !ok {
            rep(Some(si), format!("T1: a buffer is stored into `{dst:?}` without a proof that its owner is that object's arena"));
        }
    }

    /// A buffer local written into a field. `field_store` proves the arena only, not that the storage has one name, so
    /// the storage must be a fresh allocation, not yet published, and the local then names the field (a later grow of
    /// that field relocates it). A copy of a field, or a second publication, would alias one storage under two fields.
    /// No alias analysis: anything not provably unique is rejected. `bufEmpty` has no storage.
    #[allow(clippy::too_many_arguments)]
    fn publish(&self, st: &S, src: &Place, dst: &Place, owner: Option<Own>, rep: &mut Report, si: usize, gens: &mut Vec<Gen>) {
        if owner == Some(Own::Empty) {
            return;
        }
        let key = src.is_bare().then(|| st.buf_id.get(&src.local).copied()).flatten();
        // Positive evidence only: the storage is a recorded allocation, and the local names no other storage on any path.
        let single = src.is_bare() && !st.may_buf.iter().any(|(l, _)| *l == src.local) && !st.unk.contains(&src.local);
        // A join of fresh allocations (`b = alloc A; if c { b = alloc B }`) leaves no single identity but several, and it is
        // still a new unpublished allocation on every path when each alternative is a recorded, unpublished, live `Site`.
        let alts: Vec<BufKey> = if key.is_none() && src.is_bare() { st.may_buf.iter().filter(|(l, _)| *l == src.local).map(|(_, k)| *k).collect() } else { Vec::new() };
        // A possible alternative with no recorded identity (`unk`) is not provably fresh: the recorded keys are only some of them.
        let all_fresh = !alts.is_empty() && !st.unk.contains(&src.local) && alts.iter().all(|k| matches!(k, BufKey::Site(_)) && st.born.contains(k) && !st.published.contains(k) && !Self::key_dead(st, k));
        match (key, Self::field_key(dst)) {
            (Some(k @ BufKey::Site(_)), Some(f)) if single && st.born.contains(&k) && !st.published.contains(&k) => {
                gens.push(Gen { local: src.local, buf: Some(f), publish: vec![k], ..Gen::default() });
            }
            (None, Some(f)) if all_fresh => {
                gens.push(Gen { local: src.local, buf: Some(f), publish: alts, ..Gen::default() });
            }
            _ => rep(Some(si), format!("T1: the buffer stored into `{dst:?}` is not proven to be a new allocation that no other field holds")),
        }
    }

    /// `dst = src` for a plain use (assignment, move, borrow): the facts follow the value.
    #[allow(clippy::too_many_arguments)]
    fn copy(&self, st: &S, region: RegionId, dst: &Place, src: &Operand, site: u32, rep: &mut Report, si: usize, gens: &mut Vec<Gen>, revive: &mut Vec<BufKey>) {
        let src_place = src.place();
        let dst_buf = self.place_ty(dst).is_some_and(|t| self.is_buf(t));
        let src_buf = src_place.and_then(|p| self.place_ty(p)).is_some_and(|t| self.is_buf(t));
        if dst_buf || src_buf {
            let Some(sp) = src_place else { return };
            self.live_buf(st, sp, rep, si);
            let owner = self.read(st, region, sp);
            if !dst.is_bare() {
                self.field_store(st, region, dst, owner, rep, si);
                revive.extend(Self::field_key(dst));
                self.publish(st, sp, dst, owner, rep, si, gens);
            } else {
                let mut g = Gen::new(dst.local);
                g.own = owner;
                // The same storage keeps one identity however often it is loaded; a copy of a consumed buffer is consumed.
                // A source without a single identity (lost at a join, or never known) gives the copy none either, and the copy
                // keeps every storage the source may name: no key is invented, so nothing can later read it as a new allocation.
                g.buf = if sp.is_bare() { st.buf_id.get(&sp.local).copied() } else { Self::field_key(sp) };
                if sp.is_bare() {
                    g.may = st.may_buf.iter().filter(|(l, _)| *l == sp.local).map(|(_, k)| *k).collect();
                    g.unk = st.unk.contains(&sp.local);
                }
                g.dead = self.is_dead(st, sp);
                gens.push(g);
            }
        } else if !dst.is_bare() {
            if let Some(c) = src_place.filter(|p| p.is_bare()).and_then(|p| st.caps.get(&p.local)) {
                gens.extend(self.holders_of(dst.local).into_iter().map(|l| Gen { caps: Some(c.clone()), ..Gen::new(l) }));
            }
        } else if dst.is_bare() {
            let mut g = Gen::new(dst.local);
            g.own = src_place.and_then(|p| self.read(st, region, p).filter(|_| p.is_bare()));
            // #434: object identity follows a bare copy; a class value read out of a field takes the owner `fo` proved for it.
            g.oid = src_place.filter(|p| p.is_bare()).and_then(|p| st.oid.get(&p.local).copied());
            if let (Some((base, k)), true) = (src_place.and_then(Self::class_field), self.body.local(dst.local).is_some_and(|d| self.is_class_value(d.ty))) {
                g.fv = Self::site_of(st, base).and_then(|site| st.fo.get(&(site, k)).copied());
            }
            // A closure read out of a holder (`d = holder.callback`) carries what the holder's closures captured: no
            // per-field tracking, so any callable read from a holder with captures is treated as carrying all of them.
            let callable = |p: &Place| p.is_bare() || self.place_ty(p).is_none_or(|t| self.tcx.is_callable(t));
            if let Some(c) = src_place.filter(|p| callable(p)).and_then(|p| st.caps.get(&p.local)) {
                g.caps = Some(c.clone());
            }
            if self.is_ref_local(dst.local) {
                g.tg = Some(self.op_targets(st, src));
                g.carrier = Some(src_place.map(|p| self.carriers_of(st, p)).unwrap_or_default());
            }
            gens.push(g);
        }
    }

    /// A use of a bare fresh object's handle: the object may now be reached some other way.
    fn note_alias(st: &S, u: Use<'_>, out: &mut Vec<Local>) {
        let place = match u {
            Use::Read(p) | Use::Consume(p) | Use::Op(Operand::Copy(p) | Operand::Move(p) | Operand::Reborrow(p)) => Some(p),
            _ => None,
        };
        out.extend(place.filter(|p| p.is_bare() && st.fresh.contains(&p.local)).map(|p| p.local));
    }

    fn stmt(&self, st: &mut S, s: &Statement, site: u32, si: usize, rep: &mut Report) {
        let region = s.region;
        // Field-owner facts are computed against the state before the statement (and read by `copy` from it).
        let fo_next = self.fo_transfer(st, s, site);
        if let (StmtKind::CollectionSafepoint, Some(sp)) = (&s.kind, self.sp) {
            if let Some(live) = sp.stmts.get(&site) {
                self.sp_check(st, live, "safepoint", rep, Some(si));
            }
        }
        match &s.kind {
            StmtKind::RegionExit(r) => self.close(st, *r, false, rep, si),
            StmtKind::RegionReset { region: r, .. } => self.close(st, *r, true, rep, si),
            _ => {}
        }
        let mut defs = Vec::new();
        let (mut tdef, mut tcons) = (Vec::new(), Vec::new());
        s.kind.walk(&mut |u| self.collect(u, &mut defs, &mut tdef, &mut tcons));
        let mut aliased: Vec<Local> = Vec::new();
        s.kind.walk(&mut |u| Self::note_alias(st, u, &mut aliased));
        for d in &defs {
            if st.pending.iter().any(|(l, _)| l == d) {
                rep(Some(si), format!("T1: the clone in _{} is overwritten before its release registration, so its lease is lost", d.0));
            }
        }
        let mut gens: Vec<Gen> = Vec::new();
        let mut dead: Vec<Place> = Vec::new();
        let mut revive: Vec<BufKey> = Vec::new();
        let mut pend: Vec<(Local, Own)> = Vec::new();
        let mut fresh_obj: Option<Local> = None;
        let mut wrote: Vec<(Local, u32)> = Vec::new();
        let mut after: Option<(Local, Obs)> = None;
        let mut flag: Option<(Local, Local)> = None;
        let mut registered: Option<(Local, RegionId)> = None;
        let mut obs_edit: Option<(Local, ObsSt, Vec<ObsSt>)> = None;
        let mut registered_obs: Option<(Local, Own)> = None;
        let mut stale_reg: Vec<(Local, Local)> = Vec::new();
        let mut rooted_add: Option<(Local, Own)> = None;
        let ref_field = |dst: &Place| !dst.is_bare() && self.place_ty(dst).is_some_and(|t| self.tcx.is_managed_ref(t));
        match &s.kind {
            StmtKind::Alloc { dst, arena, .. } if dst.is_bare() => {
                fresh_obj = Some(dst.local);
                let mut g = Gen::new(dst.local);
                g.own = self.resolve(arena, region, st);
                gens.push(g);
            }
            StmtKind::ArenaCreateDynamic { dst, scoped: true, .. } if self.scoped.get(dst) == Some(&None) => {
                rep(Some(si), "Conf: a DynamicScoped arena needs a lexical parent".into());
            }
            StmtKind::RegisterStrongRoot { owner, arena } => {
                let targets = BTreeSet::from([Own::Dyn(*arena)]);
                let o = self.resolve(owner, region, st);
                self.counted_order(st, o, Own::Dyn(*arena), "RegisterStrongRoot", rep, Some(si));
                self.conf(st, o, &targets, "RegisterStrongRoot", false, rep, Some(si));
                // The root is held by the arena the owner operand names *now*: `Home`/`ObjectArena` are read from the object's
                // handle, so an owner that is an earlier instance, or cannot be proven, holds no root we can rely on.
                if let Some(o) = self.owner_leaf(st, owner, region) {
                    rooted_add = Some((*arena, o));
                }
            }
            // A field holding a `Ref` is written only by `Store` (acquire, then release): a plain write drops a lease unreleased.
            StmtKind::Assign(dst, Rvalue::Use(op)) if ref_field(dst) => {
                // Initialising an empty slot is not an overwrite: a constant into a field of an object allocated here that
                // nothing has written yet. Anything else drops a lease unreleased.
                match Self::slot_key(dst) {
                    Some((b, i)) if op.place().is_none() && st.fresh.contains(&b) && !st.inited.contains(&(b, i)) => {} // `None` holds no lease: the slot stays empty, so a later `fresh` Store is still proven.
                    _ => rep(Some(si), format!("T1: the Ref slot `{dst:?}` is written without `Store`, so its old lease may not be released")),
                }
            }
            StmtKind::Move { dst, .. } if ref_field(dst) => {
                rep(Some(si), format!("T1: the Ref slot `{dst:?}` is written without `Store`, so its old lease is not released"));
            }
            StmtKind::Assign(dst, Rvalue::Use(op)) => self.copy(st, region, dst, op, site, rep, si, &mut gens, &mut revive),
            StmtKind::Move { dst, src } => self.copy(st, region, dst, &Operand::Move(src.clone()), site, rep, si, &mut gens, &mut revive),
            StmtKind::Borrow { dst, src, .. } => self.copy(st, region, dst, &Operand::Reborrow(src.clone()), site, rep, si, &mut gens, &mut revive),
            StmtKind::CopyInto { src, .. } | StmtKind::Promote { src, .. } if self.place_ty(src).is_some_and(|t| self.holds_buf(t)) => {
                rep(Some(si), "T1: a value holding a raw `Buf` is copied across arenas without its slots being re-homed".into());
            }
            // A captured `Ref` the environment owns is a lease from the environment's arena.
            StmtKind::Assign(dst, Rvalue::Closure { captures, owned_refs, arena, .. }) => {
                let owner = self.resolve(arena, region, st);
                let mut caps = Tg::new();
                for (c, owned) in captures.iter().zip(owned_refs) {
                    let is_ref = c.place().is_some_and(|p| p.is_bare() && self.is_ref_local(p.local));
                    if is_ref {
                        // A captured `Ref` keeps its targets inside the closure value, owned or by reference.
                        caps.extend(self.op_targets(st, c));
                    }
                    // A captured closure carries what it captured (nested closures).
                    if let Some(inner) = c.place().filter(|p| p.is_bare()).and_then(|p| st.caps.get(&p.local)) {
                        caps.extend(inner.iter().copied());
                    }
                    if *owned {
                        let adaptive = c.place().and_then(|p| self.place_ty(p)).is_some_and(|t| self.tcx.is_adap_ref(t));
                        self.conf(st, owner, &self.op_targets(st, c), "closure capture", !adaptive, rep, Some(si));
                    }
                }
                if !caps.is_empty() {
                    // Into a field the object holds it: the base local carries the captures (it is passed or returned whole).
                    if dst.is_bare() {
                        let mut g = Gen::new(dst.local);
                        g.caps = Some(caps);
                        gens.push(g);
                    } else {
                        gens.extend(self.holders_of(dst.local).into_iter().map(|l| Gen { caps: Some(caps.clone()), ..Gen::new(l) }));
                    }
                }
            }
            StmtKind::Ref(op) => self.ref_op(st, op, region, rep, si, &mut gens, &mut pend, &mut wrote),
            StmtKind::RegisterDrop { arena, place, glue: DropGlue::RefSlot } if place.is_bare() => {
                let a = self.resolve(arena, region, st);
                if st.registered.contains_key(&place.local) {
                    rep(Some(si), format!("T1: Ref slot _{} is registered for release twice, so its lease would be released twice", place.local.0));
                }
                // A cloned slot is released by exactly the arena that owns it: an inner arena releases it too early, an outer
                // one too late (past the variable's region).
                for (_, owner) in st.pending.iter().filter(|(l, _)| *l == place.local) {
                    if a != Some(*owner) {
                        rep(Some(si), format!("T1: the clone in _{} is registered for release in {a:?}, not in the arena that owns it ({owner:?})", place.local.0));
                    }
                }
                if let Some(Own::Lex(r)) = a {
                    registered = Some((place.local, r));
                }
            }
            StmtKind::Observe { obs, object, absent, value } => {
                let target = self.op_targets(st, value);
                for (_, a) in st.cleanup.iter().filter(|(l, _)| l == obs) {
                    rep(Some(si), format!("observation _{} is reused while its earlier registration in {a:?} can still consume the slot", obs.0));
                }
                if st.obs.get(obs).is_some_and(|o| o.st.iter().any(|x| matches!(x, ObsSt::Pinned | ObsSt::Registered(_)))) {
                    rep(Some(si), format!("observation _{} is taken again while its pin is still held", obs.0));
                }
                let born = match self.eff(region) {
                    Own::Lex(r) => BTreeSet::from([r]),
                    _ => BTreeSet::new(),
                };
                let mut g = Gen::new(*object);
                // #434: observing a reference whose object site is proven names that same object.
                g.oid = value.place().filter(|p| p.is_bare()).and_then(|p| st.oid.get(&p.local).copied());
                // The object's arena is known only when the target is exactly one arena.
                g.own = (target.len() == 1).then(|| target.iter().next().copied()).flatten().filter(|o| !matches!(o, Own::AnyScoped | Own::Foreign));
                gens.push(g);
                after = Some((*obs, Obs { born, target, st: BTreeSet::from([ObsSt::Pinned, ObsSt::NoPin]) }));
                flag = Some((*absent, *obs));
            }
            StmtKind::ObservationRegister { arena, obs } => match st.obs.get(obs) {
                Some(o) if o.st == BTreeSet::from([ObsSt::Pinned]) => match match self.ident(arena, region, st) {
                    Ident::Cur(a) => Some(a),
                    // The registry belongs to an earlier instance of the arena: it can consume the pin, and nothing the
                    // current instance holds protects it.
                    Ident::Old(n) => {
                        stale_reg.push((*obs, n));
                        Some(Own::Dyn(n))
                    }
                    Ident::Unknown => None,
                } {
                    None => {
                        rep(Some(si), format!("observation _{} is registered in an arena that is not proven", obs.0));
                        // Which arena will release the pin is unknown, so it protects nothing (`held`).
                        stale_reg.push((*obs, UNKNOWN_ARENA));
                    }
                    Some(a) => {
                        // The registry reads the slot when `a` is destroyed: that must happen before the slot's region ends.
                        let cleans = matches!(a, Own::Lex(_) | Own::Dyn(_)) && o.born.iter().all(|b| self.in_scope(a, *b));
                        if !cleans {
                            rep(Some(si), format!("observation _{} is registered in {a:?}, which can outlive the slot it must release", obs.0));
                        }
                        for q in self.expand(&o.target).into_iter().filter_map(|t| self.scoped_parent(t)) {
                            if !self.in_scope(a, q) {
                                rep(Some(si), format!("Conf: observation _{} is registered in {a:?}, outside Scope(parent r{}) of its target", obs.0, q.0));
                            }
                        }
                        registered_obs = Some((*obs, a));
                        // The registration is applied even when the T1/Conf checks above reject it (codegen does not enforce
                        // them): what protects the payload is then only as good as the arena that will release the pin, which
                        // `held` and `close` model, never the pin state as if it were not registered.
                        obs_edit = Some((*obs, ObsSt::Registered(a), vec![ObsSt::Pinned]));
                    }
                },
                _ => rep(Some(si), format!("observation _{} is registered without a pin on every path", obs.0)),
            },
            StmtKind::ObservationRelease(obs) => match st.obs.get(obs) {
                Some(o) if !o.st.is_empty() && o.st.iter().all(|x| matches!(x, ObsSt::Pinned | ObsSt::Registered(_))) => {
                    obs_edit = Some((*obs, ObsSt::Released, o.st.iter().copied().collect()));
                }
                _ => rep(Some(si), format!("observation _{} is released twice, never taken or has no pin on every path", obs.0)),
            },
            StmtKind::Intrinsic { dst, op, args, arena } => self.intrinsic(st, dst.as_ref(), *op, args, arena.as_ref(), region, site, rep, si, &mut gens, &mut dead, &mut revive),
            _ => {}
        }
        // Event lemma (RFC 5.5): a slot registered for drop owns a lease, so only `Store` (acquire, then release) may write it.
        if !matches!(s.kind, StmtKind::Ref(RefOp::Store { .. })) {
            for d in &defs {
                if st.registered.contains_key(d) {
                    rep(Some(si), format!("T1: registered Ref slot _{} is overwritten without releasing its lease (only `Store` may write it)", d.0));
                }
            }
        }
        for c in tcons {
            st.live.remove(&c);
        }
        // SP: the slots this statement writes. Only a store completes an object under construction.
        let mut written: Vec<(Local, u32)> = Vec::new();
        s.kind.walk(&mut |u| {
            if let Use::Def(p) = u {
                written.extend(Self::slot_key(p));
            }
        });
        written.extend(wrote.iter().copied());
        // A bare copy, move or borrow names the same allocation under another name.
        let alias_pts = match &s.kind {
            StmtKind::Assign(dst, Rvalue::Use(Operand::Copy(src) | Operand::Move(src) | Operand::Reborrow(src))) | StmtKind::Borrow { dst, src, .. } | StmtKind::Move { dst, src } if dst.is_bare() && src.is_bare() => {
                st.pts.get(&src.local).map(|m| (dst.local, m.clone()))
            }
            _ => None,
        };
        // An unfinished object stored into another object, or captured, is reachable through that holder.
        let mut published: Vec<Local> = Vec::new();
        let field_write = {
            let mut w = false;
            s.kind.walk(&mut |u| w |= matches!(u, Use::Def(p) if !p.is_bare()));
            w || matches!(&s.kind, StmtKind::Assign(_, Rvalue::Closure { .. }) | StmtKind::CopyInto { .. } | StmtKind::Promote { .. })
        };
        if field_write {
            s.kind.walk(&mut |u| published.extend(self.local_input(u).and_then(|i| if let Input::Local(l) = i { Some(l) } else { None })));
        }
        for l in published {
            if let Some(m) = st.pts.get(&l) {
                st.esc.extend(m.iter().copied());
            }
        }
        let prev = Self::snap(st, &defs);
        // #434: the storages each relocated buffer may name, read from the state *before* the statement (the result may
        // overwrite its own source, and `kill` and the new allocation's key would then hide the identity being consumed).
        // `unk` and the owner are read there too: `kill` clears the source's own `unk` when the statement overwrites it.
        let consumed: Vec<(Place, BTreeSet<BufKey>, bool, Option<Own>)> = dead.iter().map(|p| (p.clone(), self.storages_of(st, p), p.is_bare() && st.unk.contains(&p.local), self.read(st, region, p))).collect();
        for d in &defs {
            self.kill(st, *d);
        }
        st.pts.extend(alias_pts);
        (st.fo, st.alloc_seen, st.repeated) = fo_next;
        // A store through a name that stands for exactly one allocation completes that slot; with several candidates the
        // slot may still be unwritten in some of them.
        for (b, k) in written {
            if let Some(only) = st.pts.get(&b).filter(|m| m.len() == 1).and_then(|m| m.iter().next().copied()) {
                if let Some(m) = st.building.get_mut(&only) {
                    m.remove(&k);
                    if m.is_empty() {
                        st.building.remove(&only);
                    }
                }
            }
        }
        if let StmtKind::Alloc { dst, kind, .. } = &s.kind {
            if dst.is_bare() {
                if st.building.contains_key(&site) {
                    st.stale.insert(site);
                }
                st.esc.remove(&site);
                st.pts.insert(dst.local, BTreeSet::from([site]));
                let missing = self.alloc_slots(dst.local, kind);
                if missing.is_empty() {
                    st.building.remove(&site);
                } else {
                    st.building.insert(site, missing);
                }
            }
        }
        if let StmtKind::ArenaCreateDynamic { dst, .. } = &s.kind {
            // A new instance of the arena: pointers into the previous instance are not protected by its roots.
            for alts in st.pv.values_mut() {
                *alts = std::mem::take(alts).into_iter().map(|mut a| { if let Some(r) = a.pairs.as_mut().and_then(|m| m.get_mut(dst)) { *r = Root::Old(match &*r { Root::By(l) => Some(l.clone()), Root::Old(l) => l.clone(), Root::Unrooted => None }); } a }).collect();
            }
            // Roots the earlier instance owned belong to that instance: the new one owns none, so a chain through it must not
            // be rebuilt out of them.
            st.rooted.retain(|_, o| *o != Own::Dyn(*dst));
            // The owner of a class value read out of a field of the earlier instance is no evidence for the new one.
            st.fv.retain(|_, o| *o != Own::Dyn(*dst));
            // A buffer's owner names the arena *instance* it was allocated in, and `Own::Dyn(n)` would now read as the new
            // one: the owner of every buffer local in the earlier instance is dropped (an owner is only ever proof).
            // The same holds for an `arenaOf` value cached as `f`, and for any local whose owner no pointer fact versions (`pv`):
            // only objects carry the instance in `pv` (`ident`), so everything else loses its owner here.
            let stale: Vec<Local> = st.f.iter().filter(|(l, o)| **o == Own::Dyn(*dst) && (self.body.local(**l).is_some_and(|d| self.is_buf(d.ty)) || !st.pv.contains_key(*l))).map(|(l, _)| *l).collect();
            for l in stale {
                st.f.remove(&l);
            }
            // Facts that named the earlier instance move to the shadows (see `S::ref_old`, `S::stale_reg`).
            let named: Vec<Local> = st.refs.iter().filter(|(_, t)| t.contains(&Own::Dyn(*dst))).map(|(l, _)| *l).collect();
            for l in named {
                st.ref_old.entry(l).or_default().insert(*dst);
            }
            let regs: Vec<Local> = st.cleanup.iter().filter(|(_, a)| *a == Own::Dyn(*dst)).map(|(o, _)| *o).collect();
            st.stale_reg.extend(regs.into_iter().map(|o| (o, *dst)));
        }
        st.rooted.extend(rooted_add);
        if rooted_add.is_some() {
            // A new root can complete the chain of any arena below it (`A` rooted after `B` was rooted by `A`): refresh every
            // pair still unproven from the current chain, whatever arena the registration named.
            let unproven_arenas: BTreeSet<Local> = st.pv.values().flatten().flat_map(|a| a.pairs.iter().flat_map(|m| m.iter())).filter(|(_, r)| matches!(r, Root::Unrooted)).map(|(n, _)| *n).collect();
            let fresh: BTreeMap<Local, BTreeSet<Own>> = unproven_arenas.into_iter().filter_map(|n| match Self::root_state(st, n) { Root::By(l) => Some((n, l)), _ => None }).collect();
            for pv in st.pv.values_mut() {
                *pv = std::mem::take(pv)
                    .into_iter()
                    .map(|mut alt| {
                        for (n, root) in alt.pairs.iter_mut().flat_map(|m| m.iter_mut()) {
                            if let (Root::Unrooted, Some(leaves)) = (&*root, fresh.get(n)) {
                                *root = Root::By(leaves.clone());
                            }
                        }
                        alt
                    })
                    .collect();
            }
        }
        // A relocation consumes every storage its source may name and every local that may name any of them, whichever of
        // `buf_id` and `may_buf` records it. It runs before the definitions of the statement are applied: the result of
        // `b = bufGrow(&b, ..)` is a new storage, never the one consumed, and a key the same site allocates again is
        // revived by that allocation (`g.fresh`) and not by anything here.
        for (p, keys, unknown, src_owner) in &consumed {
            st.dead.extend(keys.iter().copied());
            let same = |x: &BufKey| keys.iter().any(|k| match (x, k) {
                (BufKey::Field(_, i), BufKey::Field(_, j)) => i == j,
                _ => x == k,
            });
            let mut aliases: Vec<Local> = st.buf_id.iter().filter(|(_, x)| same(x)).map(|(a, _)| *a).collect();
            aliases.extend(st.may_buf.iter().filter(|(_, x)| same(x)).map(|(a, _)| *a));
            st.deadl.extend(aliases);
            // A source that names no recorded storage: its aliases cannot be told apart, so every other buffer local without a
            // recorded storage is treated as possibly sharing it.
            // The same holds for a source that may *also* name an unrecorded storage (`unk`): its recorded keys are only some of
            // the alternatives. The result of this statement is a new storage and is never one of the anonymous names.
            if keys.is_empty() || *unknown {
                let anon: Vec<Local> = self
                    .body
                    .locals
                    .iter()
                    .enumerate()
                    .filter(|(_, l)| self.is_buf(l.ty))
                    .map(|(i, _)| Local(i as u32))
                    .filter(|l| !defs.contains(l) && (st.unk.contains(l) || (!st.buf_id.contains_key(l) && !st.may_buf.iter().any(|(m, _)| m == l))))
                    // A buffer an arena other than the source's provably owns (or one with no storage at all) is not an alias.
                    .filter(|l| match (Self::owner_fact(st, *l), src_owner) {
                        (Some(Own::Empty), _) => false,
                        (Some(o), Some(so)) => o == *so,
                        _ => true,
                    })
                    .collect();
                st.deadl.extend(anon);
            }
            // The source's own name is consumed, unless this statement gives it a new buffer.
            if p.is_bare() && !defs.contains(&p.local) {
                st.deadl.insert(p.local);
            }
        }
        for g in gens {
            if let Some(o) = g.own {
                st.f.insert(g.local, o);
            }
            if let Some(t) = g.tg {
                st.refs.insert(g.local, t);
            }
            if let Some(c) = g.carrier {
                st.carrier.insert(g.local, c);
            }
            if let Some(c) = g.caps {
                st.caps.entry(g.local).or_default().extend(c);
            }
            if let Some(b) = g.buf {
                // Publishing renames the storage from its allocation to the field: every earlier copy of it (`y = x`
                // before `this.f = x`) names the same storage, so it moves to the field key too, or a later grow of the
                // field would miss it.
                for k in &g.publish {
                    for v in st.buf_id.values_mut().filter(|v| **v == *k) {
                        *v = b;
                    }
                    st.may_buf = st.may_buf.iter().map(|(l, x)| (*l, if *x == *k { b } else { *x })).collect();
                }
                // Every alternative of the source is now the field's storage: its own alternatives collapse into that one.
                if !g.publish.is_empty() {
                    st.may_buf.retain(|(l, _)| *l != g.local);
                }
                // A new allocation under a key that earlier allocations of the same site also got: every other name of the
                // earlier storage is a stale alias. It is marked relocated, so any later use is rejected, and it keeps neither
                // the key nor the evidence of the new storage (the next instance never revives or transfers theirs).
                if g.born && g.fresh {
                    Self::new_storage(st, g.local, b);
                } else {
                    st.buf_id.insert(g.local, b);
                    if g.fresh {
                        st.dead.remove(&b);
                        st.published.remove(&b);
                    }
                }
            }
            if g.dead {
                st.deadl.insert(g.local);
            }
            st.may_buf.extend(g.may.iter().map(|k| (g.local, *k)));
            if g.unk {
                st.unk.insert(g.local);
            }
            if let Some(o) = g.oid {
                st.oid.insert(g.local, o);
            }
            if let Some(o) = g.fv {
                st.fv.insert(g.local, o);
            }
            st.published.extend(g.publish.iter().copied());
        }
        let mut inputs: Vec<Input> = Vec::new();
        s.kind.walk(&mut |u| match u {
            Use::Arena(a) => {
                // No unique identity is not unknown provenance: an object joined from rooted arenas (or forwarded from one)
                // keeps its alternatives, exactly as for a call's hidden operands.
                let id = self.ident(a, region, st);
                inputs.push(match (id, self.arena_alts(st, a)) {
                    (Ident::Unknown, Some(alts)) => Input::Alts(alts),
                    _ => Input::Arena(id),
                });
                // An allocation in the arena of an object lives wherever that object does.
                if let ArenaTarget::ObjectArena(l) = a {
                    inputs.push(Input::Local(*l));
                }
            }
            u => inputs.extend(self.local_input(u)),
        });
        // A statement that names neither a pointer nor an arena (a constant) writes static storage.
        let refs_ok = matches!(&s.kind, StmtKind::Assign(_, Rvalue::Closure { .. }));
        // A closure environment holds what it captured: a raw pointer captured from an unprotected arena is reached through the
        // closure after a poll, whatever arena the environment itself lives in.
        self.derive(st, &defs, &inputs, if refs_ok { Derivation::Capture } else { Derivation::Alias }, &prev);
        self.derive_ref_old(st, &defs, &inputs, &prev);
        // A reference created through an object's arena targets the arena that *object* belongs to: an earlier instance
        // when the object was allocated before the arena local was created again, and nothing provable when that is unknown.
        if let StmtKind::Ref(RefOp::Create { dst, target, .. }) = &s.kind {
            if dst.is_bare() {
                match self.ident(target, region, st) {
                    Ident::Old(n) => {
                        st.ref_old.entry(dst.local).or_default().insert(n);
                    }
                    Ident::Unknown => {
                        st.refs.insert(dst.local, unknown());
                    }
                    Ident::Cur(_) => {}
                }
                let pairs = self.target_pairs(st, Some(dst.local), st.refs.get(&dst.local));
                self.set_ref_pv(st, dst.local, pairs);
            }
        }
        // A reference copied, moved or stored keeps the target of its source; a constant `None` points nowhere.
        let ref_dst = |d: &Place| d.is_bare() && self.body.local(d.local).is_some_and(|l| self.tcx.is_managed_ref(l.ty));
        let moved: Option<(Local, Operand)> = match &s.kind {
            StmtKind::Ref(RefOp::Clone { dst, src }) | StmtKind::Ref(RefOp::Rehome { dst, value: src, .. }) if ref_dst(dst) => Some((dst.local, src.clone())),
            StmtKind::Ref(RefOp::MoveOut { dst, src }) if ref_dst(dst) => Some((dst.local, Operand::Move(src.clone()))),
            StmtKind::Ref(RefOp::Store { slot, value, .. }) if ref_dst(slot) => Some((slot.local, value.clone())),
            StmtKind::Assign(dst, Rvalue::Use(op)) if ref_dst(dst) => Some((dst.local, op.clone())),
            StmtKind::Move { dst, src } if ref_dst(dst) => Some((dst.local, Operand::Move(src.clone()))),
            _ => None,
        };
        if let Some((d, op)) = moved {
            // Read the source before the destination was cleared (`x = clone x`).
            let pairs = match op.place().filter(|p| p.local == d && p.is_bare()) {
                Some(_) => prev.pv.get(&d).and_then(|a| a.iter().next().and_then(|x| x.pairs.clone())).filter(|_| prev.pv.get(&d).is_some_and(|a| a.len() == 1)),
                None => self.ref_val_pairs(st, &op),
            };
            self.set_ref_pv(st, d, pairs);
        }
        if let StmtKind::Observe { obs, object, value, .. } = &s.kind {
            // A new observation into this slot revokes the pin of every payload an earlier one produced (slot reuse, and
            // a loop's previous iteration): evidence names the slot, not the payload, so it must not outlive the pin.
            for alts in st.pv.values_mut() {
                *alts = std::mem::take(alts).into_iter().map(|mut a| { a.obs.remove(&Pin::Obs(*obs)); a }).collect();
            }
            // The pin is one protection path next to where the target lives: the holder's arena for an `ArenaRef`, the
            // targets for an adaptive `Ref` (which may be Weak: the handle is no protection at all).
            let local = value.place().filter(|p| p.is_bare()).map(|p| p.local);
            let ty = local.and_then(|l| self.body.local(l)).map(|d| d.ty);
            // Both reference kinds are judged by where their *target* lives (`refs`, with `ref_old` for earlier arena
            // instances), never by where the reference itself is stored: a reference cloned out of a field of a dynamic
            // object into a lexical temporary still points into the dynamic arena. A reference this body cannot name (a
            // projected place, an unknown target) has unproven provenance.
            let via = match ty {
                Some(t) if self.tcx.is_managed_ref(t) => self.ref_val_pairs(st, value),
                _ => None,
            };
            st.pv.insert(*object, BTreeSet::from([Alt { obs: BTreeSet::from([Pin::Obs(*obs)]), pairs: via }]));
        }
        for k in revive {
            st.dead.remove(&k);
        }
        let born = match &s.kind {
            StmtKind::RegionEnter(r) => Some(Own::Lex(*r)),
            StmtKind::ArenaCreateDynamic { dst, .. } => Some(Own::Dyn(*dst)),
            _ => None,
        };
        if let Some(o) = born {
            if !st.maybe.insert(o) {
                st.multi.insert(o);
            }
            st.older.insert(o, st.created.clone());
            st.created.insert(o);
        }
        for d in tdef {
            let target = st.refs.get(&d).cloned().unwrap_or_else(unknown);
            st.live.insert(d, Lease { target, carrier: st.carrier.get(&d).cloned().unwrap_or_default() });
        }
        if let Some((l, o)) = after {
            // A reused observation local: every flag that described its previous observation is stale.
            st.flag.retain(|_, v| *v != l);
            st.obs.insert(l, o);
        }
        if let Some((a, o)) = flag {
            st.flag.insert(a, o);
        }
        if let Some((l, r)) = registered {
            st.registered.insert(l, r);
            // Registered in the arena that owns the slot (a mismatch was reported above): that arena releases the lease.
            st.pending.retain(|(x, _)| *x != l);
        }
        st.pending.extend(pend);
        st.cleanup.extend(registered_obs);
        st.stale_reg.extend(stale_reg);
        for l in aliased {
            st.fresh.remove(&l);
        }
        if let Some(l) = fresh_obj {
            st.fresh.insert(l);
            st.inited.retain(|(b, _)| *b != l);
        }
        st.inited.extend(wrote);
        if let Some((l, add, remove)) = obs_edit {
            if let Some(o) = st.obs.get_mut(&l) {
                for r in remove {
                    o.st.remove(&r);
                }
                o.st.insert(add);
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn ref_op(&self, st: &S, op: &RefOp, region: RegionId, rep: &mut Report, si: usize, gens: &mut Vec<Gen>, pend: &mut Vec<(Local, Own)>, wrote: &mut Vec<(Local, u32)>) {
        let owners = |a: &ArenaTarget| self.resolve(a, region, st).map_or_else(unknown, |o| BTreeSet::from([o]));
        match op {
            RefOp::Create { dst, source, target, adaptive, object } => {
                let (o, t) = (self.resolve_owner(source, region, st), self.target_of_arena(target, region, st));
                self.conf(st, o, &t, "Create", !*adaptive, rep, Some(si));
                if dst.is_bare() {
                    // #434: the reference names the object it was created from, when that object's site is exactly known.
                    let oid = object.place().filter(|p| p.is_bare()).and_then(|p| Self::site_of(st, p.local));
                    gens.push(Gen { local: dst.local, tg: Some(t), carrier: Some(owners(source)), oid, ..Gen::default() });
                }
            }
            RefOp::Clone { dst, src } => {
                if let (true, Some(p)) = (dst.is_bare(), src.place()) {
                    let from = self.carriers_of(st, p);
                    // A clone into a variable is held until its region ends: every arena whose (uncounted) kind the copy
                    // carries must outlive that region. A temporary is protected by the live-temporary check instead.
                    if st.registered.contains_key(&dst.local) {
                        rep(Some(si), format!("T1: registered Ref slot _{} is overwritten by a Clone without releasing its lease", dst.local.0));
                    }
                    if let Some(d) = self.body.local(dst.local).filter(|d| matches!(d.kind, LocalKind::Var | LocalKind::Val)) {
                        if let Some(c) = from.iter().find(|c| !self.outlives_holder(**c, d.region)) {
                            rep(Some(si), format!("T1: Clone into `_{}` is not proven to be a same-owner clone: it carries the kind of {c:?}, which can end before the variable", dst.local.0));
                        }
                        // Protected local lease: the clone is a counted lease whose logical owner is `LexicalOwner(eff(region))`,
                        // the arena the slot is registered in. That owner must be in `Scope(parent)` of any scoped target, and
                        // the registration (a `RegisterDrop` in exactly that arena) must follow before the region ends.
                        let owner = self.eff(region);
                        // `clone_same_owner` keeps the source's `RefKind` and does not reclassify it for this owner, so the
                        // Weak/Arena exemptions are not proven: check as if the clone were counted.
                        self.conf(st, Some(owner), &self.op_targets(st, src), "Clone", false, rep, Some(si));
                        // The owner arena releases the slot, so it must not die before the variable's region does. A `Val` is
                        // initialised once, where it is bound (its declared region is the enclosing one), so only a `Var`,
                        // which another region may assign, can outlive the arena it was cloned in.
                        if d.kind == LocalKind::Var && !self.outlives_holder(owner, d.region) {
                            rep(Some(si), format!("T1: Clone into `_{}` is made in {owner:?}, which can end before the variable's region", dst.local.0));
                        }
                        pend.push((dst.local, owner));
                    }
                    let oid = src.place().filter(|p| p.is_bare()).and_then(|p| st.oid.get(&p.local).copied());
                    gens.push(Gen { local: dst.local, tg: Some(self.op_targets(st, src)), carrier: Some(from), oid, ..Gen::default() });
                }
            }
            RefOp::MoveOut { dst, src } => {
                if dst.is_bare() {
                    gens.push(Gen { local: dst.local, tg: Some(self.place_targets(st, src)), carrier: Some(self.carriers_of(st, src)), ..Gen::default() });
                }
            }
            RefOp::Rehome { dst, owner, value, adaptive } => {
                let (o, t) = (self.resolve_owner(owner, region, st), self.op_targets(st, value));
                self.conf(st, o, &t, "Rehome", !*adaptive, rep, Some(si));
                if dst.is_bare() {
                    let oid = value.place().filter(|p| p.is_bare()).and_then(|p| st.oid.get(&p.local).copied());
                    gens.push(Gen { local: dst.local, tg: Some(t), carrier: Some(owners(owner)), oid, ..Gen::default() });
                }
            }
            RefOp::Store { slot, owner, value, fresh, adaptive } => {
                let t = self.op_targets(st, value);
                self.conf(st, self.resolve_owner(owner, region, st), &t, "Store", !*adaptive, rep, Some(si));
                // `fresh` zeroes the slot before the store, so it must be proven empty: a field of an object allocated in
                // this body that nothing has written (nor any alias of the object, which is dropped from `fresh` on a copy).
                if *fresh {
                    if !Self::slot_key(slot).is_some_and(|(b, i)| st.fresh.contains(&b) && !st.inited.contains(&(b, i))) {
                        rep(Some(si), format!("T1: a fresh Store into `{slot:?}` is not proven to hit an empty slot, so it may discard a lease without Release"));
                    }
                }
                // The slot now holds the stored value: its targets and its owner follow.
                wrote.extend(Self::slot_key(slot));
                if slot.is_bare() {
                    gens.push(Gen { local: slot.local, tg: Some(t), carrier: Some(owners(owner)), ..Gen::default() });
                }
            }
            _ => {}
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn intrinsic(&self, st: &S, dst: Option<&Place>, op: IntrinsicOp, args: &[Operand], arena: Option<&ArenaTarget>, region: RegionId, site: u32, rep: &mut Report, si: usize, gens: &mut Vec<Gen>, dead: &mut Vec<Place>, revive: &mut Vec<BufKey>) {
        // A view is `(receiver, buf, i)`: the buffer is the second operand.
        let a0 = args.get(usize::from(matches!(op, IntrinsicOp::SlotView | IntrinsicOp::SlotViewRw))).and_then(Operand::place);
        if matches!(op, IntrinsicOp::SlotLoad | IntrinsicOp::SlotStore | IntrinsicOp::SlotTake | IntrinsicOp::SlotDrop | IntrinsicOp::SlotView | IntrinsicOp::SlotViewRw | IntrinsicOp::BufGrow | IntrinsicOp::SegGrow | IntrinsicOp::BufCap) {
            if let Some(p) = a0 {
                self.live_buf(st, p, rep, si);
            }
        }
        let buf_owner = a0.and_then(|p| self.read(st, region, p));
        // A T1 owner comparison needs the *current* instance of the destination arena (`resolve_cur`).
        let dest = arena.and_then(|a| self.resolve_cur(a, region, st));
        let (mut own, mut carrier, mut tg, mut buf) = (None, None, None, None);
        match op {
            IntrinsicOp::BufEmpty => (own, buf) = (Some(Own::Empty), Some(BufKey::Site(site))),
            IntrinsicOp::ArenaOf => own = dest,
            IntrinsicOp::BufAlloc => (own, buf) = (buf_owner.filter(|_| a0.is_some_and(Place::is_bare)), Some(BufKey::Site(site))),
            IntrinsicOp::BufGrow | IntrinsicOp::SegGrow if arena.is_some() => {
                if !matches!((buf_owner, dest), (Some(Own::Empty), _)) && !matches!((buf_owner, dest), (Some(b), Some(d)) if b == d) {
                    rep(Some(si), format!("T1: {op:?}: the source buffer is not proven to be owned by the destination arena"));
                }
                match a0 {
                    Some(p) if p.is_bare() || Self::field_key(p).is_some() => dead.push(p.clone()),
                    _ => rep(Some(si), format!("T1: {op:?} of a buffer reached through a projection that is not one field, so its relocation cannot be tracked")),
                }
                (own, buf) = (dest, Some(BufKey::Site(site)));
            }
            IntrinsicOp::SlotStore if arena.is_some() => {
                if !matches!((buf_owner, dest), (Some(b), Some(d)) if b == d) {
                    rep(Some(si), "T1: SlotStore: the buffer is not proven to be owned by the destination arena".into());
                }
                if let Some(v) = args.get(2) {
                    let ty = v.place().and_then(|p| self.place_ty(p)).filter(|t| self.tcx.is_managed_ref(*t));
                    if let Some(ty) = ty {
                        self.conf(st, dest, &self.op_targets(st, v), "SlotStore", !self.tcx.is_adap_ref(ty), rep, Some(si));
                    }
                }
            }
            IntrinsicOp::SlotLoad | IntrinsicOp::SlotTake => (carrier, tg) = (Some(buf_owner.map_or_else(unknown, |o| BTreeSet::from([o]))), Some(unknown())),
            _ => {}
        }
        let Some(d) = dst else { return };
        if d.is_bare() {
            // `BufEmpty` has no storage to name; every other buffer intrinsic that makes a key allocates or relocates one.
            let born = buf.is_some() && !matches!(op, IntrinsicOp::BufEmpty);
            gens.push(Gen { local: d.local, own, tg, carrier, buf, fresh: buf.is_some(), born, ..Gen::default() });
        } else if self.place_ty(d).is_some_and(|t| self.is_buf(t)) {
            self.field_store(st, region, d, own, rep, si);
            revive.extend(Self::field_key(d));
        }
    }

    // --- control flow ---

    /// The state on each outgoing edge. A switch on an `absent` flag splits the observation's states: `1` is absent
    /// (no pin), `0` present. An edge the state rules out is infeasible and is not followed.
    fn edges(&self, bi: usize, st: &S) -> Edges<S> {
        let Some(term) = &self.body.blocks[bi].term else { return Vec::new() };
        let TermKind::Switch { value: Operand::Copy(v) | Operand::Move(v), cases, otherwise } = &term.kind else {
            return term.kind.successors().into_iter().map(|t| (t, st.clone())).collect();
        };
        let Some(obs) = v.is_bare().then(|| st.flag.get(&v.local).copied()).flatten() else {
            return term.kind.successors().into_iter().map(|t| (t, st.clone())).collect();
        };
        let refine = |absent: bool| {
            let mut g = st.clone();
            let o = g.obs.get_mut(&obs)?;
            o.st.remove(&if absent { ObsSt::Pinned } else { ObsSt::NoPin });
            (!o.st.is_empty()).then_some(g)
        };
        let mut out = Vec::new();
        for (c, t) in cases {
            out.extend(refine(*c != 0).map(|g| (*t, g)));
        }
        out.extend(refine(cases.iter().all(|(c, _)| *c == 0)).map(|g| (*otherwise, g)));
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s() -> S {
        S::default()
    }

    #[test]
    fn a_join_that_loses_a_buffer_identity_keeps_it_relocated() {
        let (b, k) = (Local(3), BufKey::Site(1));
        let mut grown = s();
        grown.buf_id.insert(b, k);
        grown.dead.insert(k);
        let mut other = s();
        other.buf_id.insert(b, BufKey::Site(2));
        let merged = join(&grown, &other);
        assert!(!merged.buf_id.contains_key(&b), "the identity differs between the paths");
        assert!(merged.deadl.contains(&b), "but the path that relocated it still marks the local");
        let merged = join(&other, &grown);
        assert!(merged.deadl.contains(&b));
    }

    #[test]
    fn a_join_unites_ref_targets_and_forgets_a_local_known_on_one_side_only() {
        let (r, x, y) = (Local(1), Own::Dyn(Local(2)), Own::Dyn(Local(3)));
        let (mut a, mut b) = (s(), s());
        a.refs.insert(r, BTreeSet::from([x]));
        b.refs.insert(r, BTreeSet::from([y]));
        assert_eq!(join(&a, &b).refs[&r], BTreeSet::from([x, y]));
        // Known on one side, unknown on the other: no entry, and no entry means unknown.
        b.refs.remove(&r);
        assert!(!join(&a, &b).refs.contains_key(&r));
    }

    #[test]
    fn a_join_never_calls_a_path_that_missed_the_observation_pinned() {
        let o = Local(5);
        let mut a = s();
        a.obs.insert(o, Obs { born: BTreeSet::new(), target: Tg::new(), st: BTreeSet::from([ObsSt::Pinned]) });
        let merged = join(&a, &s());
        assert_eq!(merged.obs[&o].st, BTreeSet::from([ObsSt::Pinned, ObsSt::Unborn]));
    }

    #[test]
    fn a_join_keeps_registration_and_pending_facts_of_either_path() {
        // May-facts: a slot registered (or awaiting registration) on one path only must still be treated as such.
        let (l, r) = (Local(4), RegionId(1));
        let mut a = s();
        a.registered.insert(l, r);
        a.pending.insert((l, Own::Lex(r)));
        for merged in [join(&a, &s()), join(&s(), &a)] {
            assert_eq!(merged.registered.get(&l), Some(&r));
            assert!(merged.pending.contains(&(l, Own::Lex(r))));
        }
    }

    #[test]
    fn a_join_publishes_a_buffer_when_either_path_did() {
        let mut a = s();
        a.published.insert(BufKey::Site(1));
        assert!(join(&a, &s()).published.contains(&BufKey::Site(1)));
    }

    #[test]
    fn place_ty_resolves_the_payload_field_of_the_variant_a_place_names() {
        // `Held(node: ArenaRef<Node>, tag: i32)` is variant 1, `Other(flag: bool, n: ArenaRef<Node>)` variant 2: the same field index
        // is a different type in each, so the variant must pick the table (the flat list cannot).
        let src = "class Node {\n    id: i32\n}\nenum Slot {\n    Empty,\n    Held(node: ArenaRef<Node>, tag: i32),\n    Other(flag: bool, n: ArenaRef<Node>),\n}\n\
fun main(): i32 {\n    val n = Node(7)\n    val a: ArenaRef<Node> = n\n    val s = Slot.Held(a, 4)\n    val t = Slot.Other(true, a)\n    return 0\n}\n";
        let mut checked = crate::frontend::check(src);
        assert!(checked.is_ok(), "{:?}", checked.diagnostics);
        let (hir, report) = (checked.hir.take().unwrap(), checked.report.take().unwrap());
        let mono = crate::mono::monomorphize(&hir, &mut checked.tcx, &report).unwrap();
        let bodies = crate::mir::build::build_program(&mono, &checked.tcx).unwrap();
        let body = bodies.iter().find(|b| b.name == "main").unwrap();
        let slot = body.blocks.iter().flat_map(|b| &b.stmts).find_map(|s| match &s.kind {
            StmtKind::Ref(RefOp::Store { slot, .. }) if slot.proj.iter().any(|p| matches!(p, Proj::Variant(_))) => Some(slot.clone()),
            _ => None,
        });
        let slot = slot.expect("a Ref payload store into a variant");
        let cx = Ctx { body, tcx: &checked.tcx, pushed: BTreeSet::new(), scoped: BTreeMap::new(), site_base: site_bases(body), site_class: BTreeMap::new(), sums: &Summaries::default(), ret_buf: Default::default(), sp: None };
        let at = |variant: u32, field: u32| cx.place_ty(&Place { local: slot.local, proj: vec![Proj::Variant(variant), Proj::Field(field)] });
        let (held_node, held_tag, other_flag, other_n) = (at(1, 0), at(1, 1), at(2, 0), at(2, 1));
        assert!(held_node.is_some_and(|t| checked.tcx.is_arena_ref(t)), "Held.node is a Ref: {held_node:?}");
        assert!(held_tag.is_some_and(|t| !checked.tcx.is_arena_ref(t)), "Held.tag is an i32: {held_tag:?}");
        // Field 0 is a Ref in `Held` and a bool in `Other`: the variant disambiguates.
        assert!(other_flag.is_some_and(|t| !checked.tcx.is_arena_ref(t)), "Other.flag is a bool: {other_flag:?}");
        assert!(other_n.is_some_and(|t| checked.tcx.is_arena_ref(t)), "Other.n is a Ref: {other_n:?}");
        // A variant projection with no field names the payload as a whole: not a typed place.
        assert_eq!(cx.place_ty(&Place { local: slot.local, proj: vec![Proj::Variant(1)] }), None);
    }

    #[test]
    fn a_join_keeps_only_the_object_facts_both_paths_agree_on() {
        let (l, m) = (Local(3), Local(4));
        let mut a = s();
        a.fo.insert((7, 0), Own::Dyn(Local(5)));
        a.fo.insert((7, 1), Own::Dyn(Local(5)));
        a.oid.insert(l, 7);
        a.fv.insert(m, Own::Dyn(Local(5)));
        a.alloc_seen.insert(7);
        let mut b = s();
        b.fo.insert((7, 0), Own::Dyn(Local(6)));
        b.oid.insert(l, 8);
        b.fv.insert(m, Own::Dyn(Local(6)));
        b.repeated.insert(7);
        for merged in [join(&a, &b), join(&b, &a)] {
            assert!(merged.fo.is_empty(), "an owner that differs, or a field known on one path only, is no fact: {:?}", merged.fo);
            assert!(!merged.oid.contains_key(&l) && !merged.fv.contains_key(&m));
            assert!(merged.alloc_seen.contains(&7) && merged.repeated.contains(&7), "may-facts are united");
        }
        let kept = join(&a, &a.clone());
        assert_eq!((kept.fo.len(), kept.oid.get(&l), kept.fv.get(&m)), (2, Some(&7), Some(&Own::Dyn(Local(5)))));
    }

    #[test]
    fn a_site_that_may_run_twice_names_no_single_object() {
        let l = Local(3);
        let mut st = s();
        st.pts.insert(l, BTreeSet::from([4]));
        assert_eq!(Ctx::site_of(&st, l), Some(4));
        st.repeated.insert(4);
        assert_eq!(Ctx::site_of(&st, l), None);
        st.repeated.clear();
        st.pts.insert(l, BTreeSet::from([4, 5]));
        assert_eq!(Ctx::site_of(&st, l), None, "two candidate objects");
        st.pts.insert(l, BTreeSet::from([UNTRACKED]));
        assert_eq!(Ctx::site_of(&st, l), None);
    }

    #[test]
    fn the_field_owner_is_judged_against_the_pointer_provenance_like_any_owner() {
        let (l, n) = (Local(3), Local(5));
        let mut st = s();
        st.fv.insert(l, Own::Dyn(n));
        assert_eq!(Ctx::field_owner_fact(&st, l), Some(Own::Dyn(n)));
        // The pointer may also point into another dynamic arena: the owner is unknown.
        st.pv.insert(l, BTreeSet::from([Alt { pairs: Some(BTreeMap::from([(Local(9), Root::Old(None))])), obs: BTreeSet::new() }]));
        assert_eq!(Ctx::field_owner_fact(&st, l), None);
        // Unproven provenance proves no owner either.
        st.pv.insert(l, BTreeSet::from([Alt { pairs: None, obs: BTreeSet::new() }]));
        assert_eq!(Ctx::field_owner_fact(&st, l), None);
        // `fv` is not `f`: nothing that reads the allocation owner sees it.
        assert_eq!(Ctx::owner_fact(&st, l), None);
    }

    #[test]
    fn a_write_drops_only_the_field_owner_facts_it_may_reach() {
        let src = "class Node { value: i32 }\nclass Child { next: ArenaRef<Node> }\nclass Parent { child: Child }\n\
fun main(): i32 {\n    val parent: ArenaRef<Parent> = Parent(Child())\n    if val (a = parent, b = parent) { a.child.next = Node(1) }\n    return 0\n}\n";
        let mut checked = crate::frontend::check(src);
        assert!(checked.is_ok(), "{:?}", checked.diagnostics);
        let (hir, report) = (checked.hir.take().unwrap(), checked.report.take().unwrap());
        let mono = crate::mono::monomorphize(&hir, &mut checked.tcx, &report).unwrap();
        let bodies = crate::mir::build::build_program(&mono, &checked.tcx).unwrap();
        let body = bodies.iter().find(|b| b.name == "main").unwrap();
        let mut site_class = BTreeMap::new();
        for (bi, b) in body.blocks.iter().enumerate() {
            for (si, st) in b.stmts.iter().enumerate() {
                if let StmtKind::Alloc { kind: AllocKind::Object { class }, .. } = &st.kind {
                    site_class.insert(site_bases(body)[bi] + si as u32, class.clone());
                }
            }
        }
        let cx = Ctx { body, tcx: &checked.tcx, pushed: BTreeSet::new(), scoped: BTreeMap::new(), site_base: site_bases(body), site_class: site_class.clone(), sums: &Summaries::default(), ret_buf: Default::default(), sp: None };
        let site_of_class = |c: &str| *site_class.iter().find(|(_, k)| k.as_str() == c).map(|(s, _)| s).unwrap();
        let (parent, child) = (site_of_class("Parent"), site_of_class("Child"));
        let local_of = |c: &str| Local(body.locals.iter().position(|l| crate::mono::class_instance_name(&checked.tcx, checked.tcx.deref_ty(l.ty)).as_deref() == Some(c) && l.kind == LocalKind::Temp).unwrap() as u32);
        let (parent_l, child_l) = (local_of("Parent"), local_of("Child"));
        let owner = Own::Dyn(Local(2));
        let facts = || BTreeMap::from([((parent, 0), owner), ((child, 0), owner)]);
        let write = |l: Local, st: &S| {
            let mut fo = facts();
            cx.fo_write(st, &mut fo, &Place { local: l, proj: vec![Proj::Deref, Proj::Field(0)] });
            fo
        };
        // A write to field 0 of a `Child` through a name with no proven site: field 0 of a `Parent` is another field.
        assert_eq!(write(child_l, &s()).keys().copied().collect::<Vec<_>>(), [(parent, 0)]);
        assert_eq!(write(parent_l, &s()).keys().copied().collect::<Vec<_>>(), [(child, 0)]);
        // A name with a proven single site changes that object's field only.
        let mut known = s();
        known.pts.insert(parent_l, BTreeSet::from([parent]));
        assert_eq!(write(parent_l, &known).keys().copied().collect::<Vec<_>>(), [(child, 0)]);
        // A write that names no field (a whole object or an element) may change any of them.
        let mut fo = facts();
        cx.fo_write(&s(), &mut fo, &Place { local: parent_l, proj: vec![Proj::Deref] });
        assert!(fo.is_empty());
    }

    /// A context over a body with one buffer-typed return local, for `returned_buf_owner`.
    fn with_returned_buf(f: impl FnOnce(&Ctx<'_>)) {
        let src = "class H {\n    n: i32\n    unsafe fun fresh(cap: i32): Buf<i32> {\n        return bufAlloc::<i32>(arenaOf(this), cap)\n    }\n}\nfun main(): i32 {\n    unsafe {\n        val h = H(0)\n        val b = h.fresh(1)\n        return 0\n    }\n}\n";
        let mut checked = crate::frontend::check_allowing_unsafe(src);
        assert!(checked.is_ok(), "{:?}", checked.diagnostics);
        let (hir, report) = (checked.hir.take().unwrap(), checked.report.take().unwrap());
        let mono = crate::mono::monomorphize(&hir, &mut checked.tcx, &report).unwrap();
        let bodies = crate::mir::build::build_program(&mono, &checked.tcx).unwrap();
        let body = bodies.iter().find(|b| b.name == "H.fresh").unwrap();
        let sums = Summaries::default();
        let cx = make_ctx(body, &checked.tcx, None, &sums);
        f(&cx);
    }

    #[test]
    fn a_returned_buffer_is_owned_only_when_new_unpublished_unconsumed_and_param_owned() {
        with_returned_buf(|cx| {
            let (r, k, site) = (cx.body.ret, Local(1), BufKey::Site(3));
            let mut st = s();
            st.buf_id.insert(r, site);
            st.f.insert(r, Own::Param(k));
            // A key nobody recorded as an allocation is not evidence of one.
            assert_eq!(cx.returned_buf_owner(&st), None);
            st.born.insert(site);
            assert_eq!(cx.returned_buf_owner(&st), Some(k));
            // Stored into a field (the key follows the storage), or a copy of a field.
            let mut published = st.clone();
            published.buf_id.insert(r, BufKey::Field(Local(1), 0));
            assert_eq!(cx.returned_buf_owner(&published), None);
            let mut again = st.clone();
            again.published.insert(site);
            assert_eq!(cx.returned_buf_owner(&again), None);
            // Consumed by a relocation, or only one of several possible storages.
            let mut dead = st.clone();
            dead.dead.insert(site);
            assert_eq!(cx.returned_buf_owner(&dead), None);
            let mut maybe = st.clone();
            maybe.may_buf.insert((r, BufKey::Site(4)));
            assert_eq!(cx.returned_buf_owner(&maybe), None);
            // A local that may also name an unrecorded storage is not provably the new allocation.
            let mut unrecorded = st.clone();
            unrecorded.unk.insert(r);
            assert_eq!(cx.returned_buf_owner(&unrecorded), None);
            // Owned by something that is not a parameter's arena, or by nothing proven.
            let mut local = st.clone();
            local.f.insert(r, Own::Dyn(Local(2)));
            assert_eq!(cx.returned_buf_owner(&local), None);
            let mut unknown = st.clone();
            unknown.f.remove(&r);
            assert_eq!(cx.returned_buf_owner(&unknown), None);
            // The pointer facts may contradict the owner: it is unknown.
            let mut unproven = st;
            unproven.pv.insert(r, BTreeSet::from([Alt { pairs: None, obs: BTreeSet::new() }]));
            assert_eq!(cx.returned_buf_owner(&unproven), None);
        });
    }

    fn program_bodies(src: &str) -> (crate::ty::TyCtx, Vec<Body>) {
        let mut checked = crate::frontend::check_allowing_unsafe(src);
        assert!(checked.is_ok(), "{:?}", checked.diagnostics);
        let (hir, report) = (checked.hir.take().unwrap(), checked.report.take().unwrap());
        let mono = crate::mono::monomorphize(&hir, &mut checked.tcx, &report).unwrap();
        let bodies = crate::mir::build::build_program(&mono, &checked.tcx).unwrap();
        (checked.tcx, bodies)
    }

    const WRAPPED: &str = "class H {\n    n: i32\n    unsafe fun fresh(cap: i32): Buf<i32> {\n        return bufAlloc::<i32>(arenaOf(this), cap)\n    }\n}\n\
unsafe fun wrap(h: H): Buf<i32> {\n    return h.fresh(2)\n}\nfun main(): i32 {\n    unsafe {\n        val h = H(0)\n        val b = wrap(h)\n        return 0\n    }\n}\n";

    #[test]
    fn a_summary_names_the_argument_whose_arena_holds_the_buffer_and_is_never_transitive() {
        let (tcx, bodies) = program_bodies(WRAPPED);
        fn named(s: &Summaries) -> Vec<(&str, usize)> {
            s.buf.iter().map(|(k, v)| (k.as_str(), *v)).collect()
        }
        assert_eq!(named(&Summaries::of(&bodies, &tcx)), [("H.fresh", 0)]);
        // Whatever the order of the bodies, `wrap` (which returns another call's buffer) has none.
        let mut reversed = bodies.clone();
        reversed.reverse();
        assert_eq!(named(&Summaries::of(&reversed, &tcx)), [("H.fresh", 0)]);
    }

    #[test]
    fn a_name_that_two_bodies_share_gets_no_summary() {
        let (tcx, mut bodies) = program_bodies(WRAPPED);
        let fresh = bodies.iter().find(|b| b.name == "H.fresh").unwrap().clone();
        bodies.push(fresh);
        assert!(Summaries::of(&bodies, &tcx).buf.is_empty());
    }

    fn buf_store_findings(cx: &Ctx<'_>, st: &S, holder: Local, owner: Own) -> Vec<String> {
        let mut found = Vec::new();
        let dst = Place { local: holder, proj: vec![Proj::Field(0)] };
        cx.field_store(st, RegionId(0), &dst, Some(owner), &mut |_, m| found.push(m), 0);
        found
    }

    #[test]
    fn a_holder_known_only_by_its_result_sink_is_not_the_owner_of_what_is_stored_in_it() {
        with_returned_buf(|cx| {
            let (holder, owner) = (Local(1), Own::Sink);
            let mut st = s();
            st.f.insert(holder, owner);
            // Provenance consistent with the fact: the holder's arena is the owner.
            assert!(buf_store_findings(cx, &st, holder, owner).is_empty());
            // A forwarded handle (its provenance is unproven) has the sink as `f` but lives elsewhere: no proof, same as
            // the source side of the comparison.
            st.pv.insert(holder, BTreeSet::from([Alt { pairs: None, obs: BTreeSet::new() }]));
            assert_eq!(buf_store_findings(cx, &st, holder, owner).len(), 1);
        });
    }

    #[test]
    fn re_creating_an_arena_drops_the_owner_of_the_buffers_of_the_earlier_instance() {
        let (tcx, bodies) = program_bodies(WRAPPED);
        let body = bodies.iter().find(|b| b.name == "H.fresh").unwrap();
        let mut bufs = body.locals.iter().enumerate().filter(|(_, l)| tcx.buf_elem(l.ty).is_some()).map(|(i, _)| Local(i as u32));
        let (buf, other) = (bufs.next().unwrap(), bufs.next().unwrap());
        let arena = Local(body.locals.len() as u32);
        let create = Statement { span: Default::default(), node: None, kind: StmtKind::ArenaCreateDynamic { dst: arena, parent: ArenaTarget::Current, scoped: false }, debug: None, region: RegionId(0) };
        let sums = Summaries::default();
        let cx = make_ctx(body, &tcx, None, &sums);
        let mut st = s();
        st.f.insert(buf, Own::Dyn(arena));
        st.f.insert(other, Own::Dyn(Local(1)));
        cx.stmt(&mut st, &create, 0, 0, &mut |_, _| {});
        assert!(!st.f.contains_key(&buf), "the buffer was allocated in the earlier instance");
        assert_eq!(st.f.get(&other), Some(&Own::Dyn(Local(1))), "buffers of other arenas keep theirs");
    }

    fn buf_locals(body: &Body, tcx: &crate::ty::TyCtx) -> Vec<Local> {
        body.locals.iter().enumerate().filter(|(_, l)| tcx.buf_elem(l.ty).is_some()).map(|(i, _)| Local(i as u32)).collect()
    }

    fn mv(dst: Local, src: Local) -> Statement {
        Statement { span: Default::default(), node: None, kind: StmtKind::Move { dst: Place::local(dst), src: Place::local(src) }, debug: None, region: RegionId(0) }
    }

    #[test]
    fn a_copy_of_a_buffer_that_lost_its_identity_at_a_join_keeps_the_obligation_and_invents_no_allocation() {
        let (tcx, bodies) = program_bodies(WRAPPED);
        let body = bodies.iter().find(|b| b.name == "H.fresh").unwrap();
        let bufs = buf_locals(body, &tcx);
        let (src, dst) = (bufs[0], bufs[1]);
        let sums = Summaries::default();
        let cx = make_ctx(body, &tcx, None, &sums);
        // On one path the storage was published into a field, on the other it is still the allocation: the join keeps
        // no single identity, only the alternatives.
        let (alloc, field) = (BufKey::Site(1), BufKey::Field(Local(1), 0));
        let mut st = s();
        st.born.insert(alloc);
        st.may_buf.extend([(src, alloc), (src, field)]);
        st.published.insert(alloc);
        st.f.insert(src, Own::Param(Local(1)));
        cx.stmt(&mut st, &mv(dst, src), 7, 0, &mut |_, _| {});
        assert!(!st.buf_id.contains_key(&dst), "no key is invented for a copy of an unidentified buffer: {:?}", st.buf_id);
        assert!(st.may_buf.contains(&(dst, alloc)) && st.may_buf.contains(&(dst, field)), "the copy keeps the alternatives");
        assert!(!st.born.contains(&BufKey::Site(7)));
        // It is no fresh return value either.
        let mut ret = st.clone();
        ret.f.insert(cx.body.ret, Own::Param(Local(1)));
        ret.may_buf.insert((cx.body.ret, alloc));
        assert_eq!(cx.returned_buf_owner(&ret), None);
    }

    #[test]
    fn a_copy_of_a_buffer_with_no_identity_at_all_is_not_a_new_allocation() {
        let (tcx, bodies) = program_bodies(WRAPPED);
        let body = bodies.iter().find(|b| b.name == "H.fresh").unwrap();
        let bufs = buf_locals(body, &tcx);
        let (src, dst) = (bufs[0], bufs[1]);
        let sums = Summaries::default();
        let cx = make_ctx(body, &tcx, None, &sums);
        let mut st = s();
        st.f.insert(src, Own::Param(Local(1)));
        cx.stmt(&mut st, &mv(dst, src), 7, 0, &mut |_, _| {});
        assert!(!st.buf_id.contains_key(&dst) && !st.born.contains(&BufKey::Site(7)));
    }

    #[test]
    fn a_new_allocation_under_a_reused_key_retires_the_other_names_of_the_earlier_storage() {
        let (tcx, bodies) = program_bodies(WRAPPED);
        let body = bodies.iter().find(|b| b.name == "H.fresh").unwrap();
        let bufs = buf_locals(body, &tcx);
        let (old, new) = (bufs[0], bufs[1]);
        let sums = Summaries::default();
        let cx = make_ctx(body, &tcx, None, &sums);
        let mut st = s();
        // The same site allocates again, for `new`, while `old` still names the earlier storage.
        let alloc = Statement { span: Default::default(), node: None, kind: StmtKind::Intrinsic { dst: Some(Place::local(new)), op: IntrinsicOp::BufAlloc, args: vec![Operand::Copy(Place::local(Local(1))), Operand::Const(Const::Int(1))], arena: None }, debug: None, region: RegionId(0) };
        st.buf_id.insert(old, BufKey::Site(0));
        st.born.insert(BufKey::Site(0));
        st.published.insert(BufKey::Site(0));
        st.f.insert(Local(1), Own::Param(Local(1)));
        cx.stmt(&mut st, &alloc, 0, 0, &mut |_, _| {});
        assert!(!st.buf_id.contains_key(&old), "the earlier name loses the identity: {:?}", st.buf_id);
        assert!(!st.deadl.contains(&old), "but its own storage is still valid and separate: {:?}", st.deadl);
        assert_eq!(st.buf_id.get(&new), Some(&BufKey::Site(0)));
        assert!(!st.published.contains(&BufKey::Site(0)), "the new storage starts unpublished");
    }

    fn stmt_of(kind: StmtKind) -> Statement {
        Statement { span: Default::default(), node: None, kind, debug: None, region: RegionId(0) }
    }

    #[test]
    fn field_owner_evidence_does_not_outlive_the_arena_instance_or_region_it_names() {
        let (tcx, bodies) = program_bodies(WRAPPED);
        let body = bodies.iter().find(|b| b.name == "H.fresh").unwrap();
        let sums = Summaries::default();
        let cx = make_ctx(body, &tcx, None, &sums);
        let (x, y, arena) = (Local(1), Local(2), Local(body.locals.len() as u32));
        let mut base = s();
        base.fv.insert(x, Own::Dyn(arena));
        base.fv.insert(y, Own::Dyn(Local(9)));
        base.fo.insert((3, 0), Own::Dyn(arena));
        base.fo.insert((4, 0), Own::Dyn(Local(9)));
        // The arena is created again: what was read out of a field and owned by the earlier instance proves nothing.
        let mut st = base.clone();
        cx.stmt(&mut st, &stmt_of(StmtKind::ArenaCreateDynamic { dst: arena, parent: ArenaTarget::Current, scoped: false }), 0, 0, &mut |_, _| {});
        assert!(!st.fv.contains_key(&x) && !st.fo.values().any(|o| *o == Own::Dyn(arena)), "{:?} {:?}", st.fv, st.fo);
        assert_eq!(st.fv.get(&y), Some(&Own::Dyn(Local(9))), "other arenas keep their facts");
        // A region exit and a reset drop every field-owner fact (`fo`) and the values owned by the dying region (`fv`).
        for kind in [StmtKind::RegionExit(RegionId(0)), StmtKind::RegionReset { region: RegionId(0), dst: Local(1) }] {
            let mut st = base.clone();
            st.fv.insert(Local(3), Own::Lex(RegionId(0)));
            cx.stmt(&mut st, &stmt_of(kind), 0, 0, &mut |_, _| {});
            assert!(st.fo.is_empty(), "{:?}", st.fo);
            assert!(!st.fv.contains_key(&Local(3)), "{:?}", st.fv);
        }
    }

    #[test]
    fn redefining_a_local_drops_its_object_identity_and_field_owner() {
        let (tcx, bodies) = program_bodies(WRAPPED);
        let body = bodies.iter().find(|b| b.name == "H.fresh").unwrap();
        let sums = Summaries::default();
        let cx = make_ctx(body, &tcx, None, &sums);
        let l = Local(1);
        let mut st = s();
        st.oid.insert(l, 3);
        st.fv.insert(l, Own::Dyn(Local(9)));
        cx.kill(&mut st, l);
        // An observation slot or object local that is taken again names another object.
        assert!(!st.oid.contains_key(&l) && !st.fv.contains_key(&l));
    }

    const HOLDER: &str = "class H {\n    n: i32\n    unsafe fun fresh(cap: i32): Buf<i32> {\n        return bufAlloc::<i32>(arenaOf(this), cap)\n    }\n}\nclass S {\n    buf: Buf<i32>\n    n: i32\n}\n\
fun main(): i32 {\n    unsafe {\n        val h = H(0)\n        val s = S(h.fresh(2), 0)\n        return s.n\n    }\n}\n";

    #[test]
    fn only_a_recorded_allocation_may_be_published_into_a_field() {
        let (tcx, bodies) = program_bodies(HOLDER);
        let body = bodies.iter().find(|b| b.name == "main").unwrap();
        let holder = body.locals.iter().position(|l| crate::mono::class_instance_name(&tcx, tcx.deref_ty(l.ty)).as_deref() == Some("S")).map(|i| Local(i as u32)).unwrap();
        let buf = buf_locals(body, &tcx)[0];
        let sums = Summaries::default();
        let cx = make_ctx(body, &tcx, None, &sums);
        let store = stmt_of(StmtKind::Assign(Place { local: holder, proj: vec![Proj::Field(0)] }, Rvalue::Use(Operand::Move(Place::local(buf)))));
        let findings = |born: bool| {
            let mut st = s();
            let owner = cx.eff(RegionId(0));
            st.f.insert(holder, owner);
            st.f.insert(buf, owner);
            st.buf_id.insert(buf, BufKey::Site(5));
            if born {
                st.born.insert(BufKey::Site(5));
            }
            let mut found = Vec::new();
            cx.stmt(&mut st, &store, 0, 0, &mut |_, m| found.push(m));
            found
        };
        assert_eq!(findings(true), Vec::<String>::new());
        assert!(findings(false).iter().any(|m| m.contains("not proven to be a new allocation")), "{:?}", findings(false));
    }

    #[test]
    fn a_call_result_takes_the_owner_of_the_current_instance_of_the_argument_arena_only() {
        let (tcx, bodies) = program_bodies(HOLDER);
        let body = bodies.iter().find(|b| b.name == "main").unwrap();
        let (arg, dest) = (Local(1), buf_locals(body, &tcx)[0]);
        let sums = Summaries { buf: BTreeMap::from([("H.fresh".to_string(), 0)]) };
        let cx = make_ctx(body, &tcx, None, &sums);
        let call = TermKind::Call { callee: "H.fresh".into(), args: vec![Operand::Copy(Place::local(arg))], hidden: vec![], dest: Place::local(dest), target: None, ret_borrows: vec![], vec_method: None, ret_origin: Default::default() };
        let mut st = s();
        st.f.insert(arg, Own::Dyn(Local(9)));
        let current = Alt { pairs: Some(BTreeMap::from([(Local(9), Root::By(BTreeSet::new()))])), obs: BTreeSet::new() };
        st.pv.insert(arg, BTreeSet::from([current]));
        assert_eq!(cx.call_buf_owner(&st, RegionId(0), &call), Some(Own::Dyn(Local(9))));
        // The handle was read before its arena was re-created: `owner_fact` still names `Dyn(9)`, the current instance is not it.
        let old = Alt { pairs: Some(BTreeMap::from([(Local(9), Root::Old(None))])), obs: BTreeSet::new() };
        st.pv.insert(arg, BTreeSet::from([old]));
        assert_eq!(Ctx::owner_fact(&st, arg), Some(Own::Dyn(Local(9))));
        assert_eq!(cx.call_buf_owner(&st, RegionId(0), &call), None);
    }

    fn alt(root: Root) -> Pv {
        BTreeSet::from([Alt { pairs: Some(BTreeMap::from([(Local(9), root)])), obs: BTreeSet::new() }])
    }

    #[test]
    fn a_buffer_with_a_second_possible_storage_is_not_published_as_a_new_allocation() {
        let (tcx, bodies) = program_bodies(HOLDER);
        let body = bodies.iter().find(|b| b.name == "main").unwrap();
        let holder = body.locals.iter().position(|l| crate::mono::class_instance_name(&tcx, tcx.deref_ty(l.ty)).as_deref() == Some("S")).map(|i| Local(i as u32)).unwrap();
        let buf = buf_locals(body, &tcx)[0];
        let sums = Summaries::default();
        let cx = make_ctx(body, &tcx, None, &sums);
        let store = stmt_of(StmtKind::Assign(Place { local: holder, proj: vec![Proj::Field(0)] }, Rvalue::Use(Operand::Move(Place::local(buf)))));
        let mut st = s();
        let owner = cx.eff(RegionId(0));
        st.f.insert(holder, owner);
        st.f.insert(buf, owner);
        st.buf_id.insert(buf, BufKey::Site(5));
        st.born.insert(BufKey::Site(5));
        st.may_buf.insert((buf, BufKey::Field(Local(1), 0)));
        let mut found = Vec::new();
        cx.stmt(&mut st, &store, 0, 0, &mut |_, m| found.push(m));
        assert!(found.iter().any(|m| m.contains("not proven to be a new allocation")), "{found:?}");
    }

    #[test]
    fn the_owner_of_a_holder_in_an_earlier_arena_instance_is_no_proof_for_a_store_into_it() {
        with_returned_buf(|cx| {
            let (holder, owner) = (Local(1), Own::Dyn(Local(9)));
            let mut st = s();
            st.f.insert(holder, owner);
            st.pv.insert(holder, alt(Root::By(BTreeSet::new())));
            assert!(buf_store_findings(cx, &st, holder, owner).is_empty());
            st.pv.insert(holder, alt(Root::Old(None)));
            assert_eq!(Ctx::owner_fact(&st, holder), Some(owner), "`owner_fact` alone cannot tell");
            assert_eq!(buf_store_findings(cx, &st, holder, owner).len(), 1);
        });
    }

    #[test]
    fn a_relocation_into_an_earlier_arena_instance_is_rejected() {
        let (tcx, bodies) = program_bodies(HOLDER);
        let body = bodies.iter().find(|b| b.name == "main").unwrap();
        let (src, dst) = (buf_locals(body, &tcx)[0], Local(1));
        let sums = Summaries::default();
        let cx = make_ctx(body, &tcx, None, &sums);
        let grow = stmt_of(StmtKind::Intrinsic { dst: Some(Place::local(src)), op: IntrinsicOp::BufGrow, args: vec![Operand::Copy(Place::local(src)), Operand::Const(Const::Int(4))], arena: Some(ArenaTarget::ObjectArena(dst)) });
        let findings = |root: Root| {
            let mut st = s();
            st.f.insert(src, Own::Dyn(Local(9)));
            st.f.insert(dst, Own::Dyn(Local(9)));
            st.pv.insert(dst, alt(root));
            st.buf_id.insert(src, BufKey::Site(2));
            let mut found = Vec::new();
            cx.stmt(&mut st, &grow, 0, 0, &mut |_, m| found.push(m));
            found
        };
        assert!(!findings(Root::By(BTreeSet::new())).iter().any(|m| m.contains("not proven to be owned by the destination arena")));
        assert!(findings(Root::Old(None)).iter().any(|m| m.contains("not proven to be owned by the destination arena")), "{:?}", findings(Root::Old(None)));
    }

    fn grow(dst: Local, src: Local) -> Statement {
        stmt_of(StmtKind::Intrinsic { dst: Some(Place::local(dst)), op: IntrinsicOp::BufGrow, args: vec![Operand::Copy(Place::local(src)), Operand::Const(Const::Int(4))], arena: Some(ArenaTarget::ObjectArena(Local(1))) })
    }

    /// A state in which `Local(1)` is an object of the current instance of arena `Dyn(9)` that owns every buffer.
    fn grow_state(bufs: &[Local]) -> S {
        let mut st = s();
        st.f.insert(Local(1), Own::Dyn(Local(9)));
        st.pv.insert(Local(1), alt(Root::By(BTreeSet::new())));
        for b in bufs {
            st.f.insert(*b, Own::Dyn(Local(9)));
        }
        st
    }

    #[test]
    fn a_relocation_consumes_every_storage_the_source_may_name_and_every_alias_of_them() {
        let (tcx, bodies) = program_bodies(HOLDER);
        let body = bodies.iter().find(|b| b.name == "main").unwrap();
        let sums = Summaries::default();
        let cx = make_ctx(body, &tcx, None, &sums);
        let extra: Vec<Local> = (0..3).map(|i| Local(body.locals.len() as u32 + i)).collect();
        let bufs = buf_locals(body, &tcx);
        let (src, dst) = (bufs[0], bufs[0]);
        let _ = dst;
        let (ka, kb) = (BufKey::Site(1), BufKey::Site(2));
        // `src` lost its identity at a join and may name `ka` or `kb`; one alias names each, one only through its own `may_buf`.
        let (alias_a, alias_b, alias_m) = (extra[0], extra[1], extra[2]);
        let mut st = grow_state(&[src]);
        st.may_buf.extend([(src, ka), (src, kb), (alias_m, ka)]);
        st.buf_id.extend([(alias_a, ka), (alias_b, kb)]);
        cx.stmt(&mut st, &grow(Local(0), src), 3, 0, &mut |_, _| {});
        for l in [src, alias_a, alias_b, alias_m] {
            assert!(st.deadl.contains(&l), "{l:?} may name consumed storage: {:?}", st.deadl);
        }
        assert!(st.dead.contains(&ka) && st.dead.contains(&kb));
    }

    #[test]
    fn a_relocation_that_overwrites_its_source_consumes_the_old_storage_and_not_the_new_result() {
        let (tcx, bodies) = program_bodies(HOLDER);
        let body = bodies.iter().find(|b| b.name == "main").unwrap();
        let sums = Summaries::default();
        let cx = make_ctx(body, &tcx, None, &sums);
        let src = buf_locals(body, &tcx)[0];
        let alias = Local(body.locals.len() as u32);
        // The same site (the grow itself) allocated the storage `src` names: the new result gets that very key again.
        let key = BufKey::Site(3);
        let mut st = grow_state(&[src]);
        st.buf_id.extend([(src, key), (alias, key)]);
        st.born.insert(key);
        cx.stmt(&mut st, &grow(src, src), 3, 0, &mut |_, _| {});
        assert_eq!(st.buf_id.get(&src), Some(&key), "the result names the new storage");
        assert!(!st.deadl.contains(&src), "the new result is live: {:?}", st.deadl);
        assert!(!st.dead.contains(&key), "the new storage starts live");
        // The old storage was consumed through `src`: its alias is consumed with it (and has no identity left).
        assert!(st.deadl.contains(&alias) && !st.buf_id.contains_key(&alias), "the alias of the consumed storage is dead");
    }

    #[test]
    fn a_relocation_of_a_buffer_with_no_recorded_storage_consumes_the_other_unrecorded_buffers() {
        let (tcx, bodies) = program_bodies(HOLDER);
        let body = bodies.iter().find(|b| b.name == "main").unwrap();
        let sums = Summaries::default();
        let cx = make_ctx(body, &tcx, None, &sums);
        let src = buf_locals(body, &tcx)[0];
        let other = Local(body.locals.len() as u32);
        let mut st = grow_state(&[src]);
        let mut with_alias = body.clone();
        with_alias.locals.push(LocalDecl { ty: body.locals[src.0 as usize].ty, kind: LocalKind::Temp, name: None, region: RegionId(0) });
        let cx2 = make_ctx(&with_alias, &tcx, None, &sums);
        let _ = cx;
        cx2.stmt(&mut st, &grow(Local(0), src), 3, 0, &mut |_, _| {});
        assert!(st.deadl.contains(&other), "an anonymous buffer may share the storage: {:?}", st.deadl);
    }

    #[test]
    fn a_projected_source_is_tracked_by_its_field_key() {
        let (tcx, bodies) = program_bodies(HOLDER);
        let body = bodies.iter().find(|b| b.name == "main").unwrap();
        let sums = Summaries::default();
        let cx = make_ctx(body, &tcx, None, &sums);
        let (alias, field) = (buf_locals(body, &tcx)[0], Place { local: Local(1), proj: vec![Proj::Field(0)] });
        let key = BufKey::Field(Local(1), 0);
        let mut st = grow_state(&[alias]);
        st.f.insert(Local(1), Own::Dyn(Local(9)));
        st.buf_id.insert(alias, key);
        let g = stmt_of(StmtKind::Intrinsic { dst: Some(Place::local(Local(0))), op: IntrinsicOp::BufGrow, args: vec![Operand::Copy(field), Operand::Const(Const::Int(4))], arena: Some(ArenaTarget::ObjectArena(Local(1))) });
        cx.stmt(&mut st, &g, 3, 0, &mut |_, _| {});
        assert!(st.dead.contains(&key) && st.deadl.contains(&alias), "{:?} {:?}", st.dead, st.deadl);
    }

    #[test]
    fn an_owned_call_result_retires_the_alias_that_survived_the_previous_execution_of_the_call_site() {
        let (tcx, bodies) = program_bodies(HOLDER);
        let body = bodies.iter().find(|b| b.name == "main").unwrap();
        let (dest, arg) = (buf_locals(body, &tcx)[0], Local(1));
        let keep = Local(body.locals.len() as u32);
        let sums = Summaries { buf: BTreeMap::from([("H.fresh".to_string(), 0)]) };
        let cx = make_ctx(body, &tcx, None, &sums);
        let bi = body.blocks.iter().position(|b| matches!(&b.term.as_ref().map(|t| &t.kind), Some(TermKind::Call { callee, .. }) if callee == "H.fresh")).unwrap();
        let key = BufKey::Site(TERM_SITE + bi as u32);
        // A copy of the previous result is still named, through `buf_id` and through `may_buf`.
        let mut st = grow_state(&[]);
        st.f.insert(arg, Own::Dyn(Local(9)));
        st.buf_id.insert(keep, key);
        st.born.insert(key);
        st.published.insert(key);
        st.dead.insert(key);
        let kept_m = Local(keep.0 + 1);
        st.may_buf.insert((kept_m, key));
        cx.block(bi, &mut st, &mut |_, _| {});
        assert_eq!(st.buf_id.get(&dest), Some(&key));
        assert!(!st.buf_id.contains_key(&keep) && !st.deadl.contains(&keep), "{:?}", st.buf_id);
        assert!(!st.deadl.contains(&kept_m) && !st.may_buf.iter().any(|(l, k)| *l == kept_m && *k == key), "keyless, still live");
        assert!(!st.dead.contains(&key) && !st.published.contains(&key), "the new result starts live and unpublished");
    }

    #[test]
    fn a_cached_arena_of_value_does_not_survive_the_re_creation_of_its_arena() {
        let (tcx, bodies) = program_bodies(HOLDER);
        let body = bodies.iter().find(|b| b.name == "main").unwrap();
        let sums = Summaries::default();
        let cx = make_ctx(body, &tcx, None, &sums);
        let (handle, object, arena) = (Local(2), Local(3), Local(9));
        let mut st = s();
        // `handle` is an `arenaOf` value (no pointer facts), `object` a handle whose instance `pv` tracks.
        st.f.insert(handle, Own::Dyn(arena));
        st.f.insert(object, Own::Dyn(arena));
        st.pv.insert(object, alt(Root::By(BTreeSet::new())));
        cx.stmt(&mut st, &stmt_of(StmtKind::ArenaCreateDynamic { dst: arena, parent: ArenaTarget::Current, scoped: false }), 0, 0, &mut |_, _| {});
        assert!(!st.f.contains_key(&handle), "a cached arenaOf value names the earlier instance");
        assert_eq!(st.f.get(&object), Some(&Own::Dyn(arena)), "an object keeps it: `ident` reads the instance from `pv`");
    }

    #[test]
    fn a_relocation_leaves_the_buffers_with_another_recorded_storage_alive() {
        let (tcx, bodies) = program_bodies(HOLDER);
        let body = bodies.iter().find(|b| b.name == "main").unwrap();
        let sums = Summaries::default();
        let cx = make_ctx(body, &tcx, None, &sums);
        let src = buf_locals(body, &tcx)[0];
        let (other, joined) = (Local(body.locals.len() as u32), Local(body.locals.len() as u32 + 1));
        let mut st = grow_state(&[src]);
        st.buf_id.extend([(src, BufKey::Site(1)), (other, BufKey::Site(2))]);
        st.may_buf.insert((joined, BufKey::Site(2)));
        cx.stmt(&mut st, &grow(Local(0), src), 3, 0, &mut |_, _| {});
        assert!(st.dead.contains(&BufKey::Site(1)) && !st.dead.contains(&BufKey::Site(2)));
        assert!(st.deadl.contains(&src));
        assert!(!st.deadl.contains(&other) && !st.deadl.contains(&joined), "unrelated storage stays live: {:?}", st.deadl);
    }

    /// Stores the buffer local `buf` into field 0 of `holder` in a state where `buf` may name `alts`.
    fn store_with_alternatives(alts: &[BufKey], setup: impl Fn(&mut S)) -> (S, Vec<String>) {
        let (tcx, bodies) = program_bodies(HOLDER);
        let body = bodies.iter().find(|b| b.name == "main").unwrap();
        let holder = body.locals.iter().position(|l| crate::mono::class_instance_name(&tcx, tcx.deref_ty(l.ty)).as_deref() == Some("S")).map(|i| Local(i as u32)).unwrap();
        let buf = buf_locals(body, &tcx)[0];
        let sums = Summaries::default();
        let cx = make_ctx(body, &tcx, None, &sums);
        let store = stmt_of(StmtKind::Assign(Place { local: holder, proj: vec![Proj::Field(0)] }, Rvalue::Use(Operand::Move(Place::local(buf)))));
        let mut st = s();
        let owner = cx.eff(RegionId(0));
        st.f.insert(holder, owner);
        st.f.insert(buf, owner);
        for k in alts {
            st.may_buf.insert((buf, *k));
            st.born.insert(*k);
        }
        setup(&mut st);
        let mut found = Vec::new();
        cx.stmt(&mut st, &store, 0, 0, &mut |_, m| found.push(m));
        (st, found)
    }

    #[test]
    fn a_join_of_fresh_allocations_is_published_only_when_every_alternative_is_fresh() {
        let (k1, k2) = (BufKey::Site(1), BufKey::Site(2));
        let (st, found) = store_with_alternatives(&[k1, k2], |_| {});
        assert!(found.is_empty(), "{found:?}");
        assert!(st.published.contains(&k1) && st.published.contains(&k2), "every alternative is now the field's storage");
        // One alternative already published, consumed, or never recorded as an allocation: rejected.
        for (name, setup) in [
            ("published", Box::new(|st: &mut S| { st.published.insert(BufKey::Site(2)); }) as Box<dyn Fn(&mut S)>),
            ("consumed", Box::new(|st: &mut S| { st.dead.insert(BufKey::Site(2)); })),
            ("not born", Box::new(|st: &mut S| { st.born.remove(&BufKey::Site(2)); })),
            ("a field", Box::new(|st: &mut S| { st.may_buf.insert((st.may_buf.iter().next().unwrap().0, BufKey::Field(Local(1), 0))); })),
        ] {
            let (_, found) = store_with_alternatives(&[k1, k2], &setup);
            assert!(found.iter().any(|m| m.contains("not proven to be a new allocation")), "{name}: {found:?}");
        }
    }

    #[test]
    fn the_born_set_is_united_at_a_join() {
        let (mut a, mut b) = (s(), s());
        a.born.insert(BufKey::Site(1));
        b.born.insert(BufKey::Site(2));
        let m = join(&a, &b);
        assert!(m.born.contains(&BufKey::Site(1)) && m.born.contains(&BufKey::Site(2)));
    }

    #[test]
    fn a_call_result_object_has_no_site_identity_so_no_field_owner_carries_over_a_loop() {
        let src = "class P {\n    n: i32\n}\nfun mk(): P {\n    return P(1)\n}\nfun main(): i32 {\n    val p = mk()\n    return p.n\n}\n";
        let (tcx, bodies) = program_bodies(src);
        let body = bodies.iter().find(|b| b.name == "main").unwrap();
        let sums = Summaries::default();
        let cx = make_ctx(body, &tcx, None, &sums);
        let bi = body.blocks.iter().position(|b| matches!(&b.term.as_ref().map(|t| &t.kind), Some(TermKind::Call { callee, .. }) if callee == "mk")).unwrap();
        let TermKind::Call { dest, .. } = &body.blocks[bi].term.as_ref().unwrap().kind else { unreachable!() };
        let mut st = s();
        cx.block(bi, &mut st, &mut |_, _| {});
        assert_eq!(Ctx::site_of(&st, dest.local), None, "`oid`/`pts` never name a call result: {:?} {:?}", st.oid, st.pts);
        assert!(st.fo.is_empty() && st.fv.is_empty());
    }

    #[test]
    fn a_join_of_a_recorded_storage_with_an_unrecorded_one_keeps_the_unknown_alternative() {
        let (l, k) = (Local(5), BufKey::Site(1));
        let (mut recorded, unrecorded) = (s(), s());
        recorded.buf_id.insert(l, k);
        for m in [join(&recorded, &unrecorded), join(&unrecorded, &recorded)] {
            assert!(m.may_buf.contains(&(l, k)) && m.unk.contains(&l), "{:?} {:?}", m.may_buf, m.unk);
        }
        // Two recorded paths, or none, leave nothing unknown.
        let mut other = s();
        other.buf_id.insert(l, BufKey::Site(2));
        assert!(!join(&recorded, &other).unk.contains(&l) && !join(&unrecorded, &unrecorded.clone()).unk.contains(&l));
        // The flag follows a copy and ends at a new storage.
        let mut st = join(&recorded, &unrecorded);
        Ctx::new_storage(&mut st, l, BufKey::Site(9));
        assert!(!st.unk.contains(&l));
    }

    #[test]
    fn a_relocation_of_a_source_that_may_also_name_an_unrecorded_storage_consumes_the_unrecorded_aliases() {
        let (tcx, bodies) = program_bodies(HOLDER);
        let body = bodies.iter().find(|b| b.name == "main").unwrap();
        let src = buf_locals(body, &tcx)[0];
        let (anon, extra) = (Local(body.locals.len() as u32), Local(body.locals.len() as u32 + 1));
        let mut with_extra = body.clone();
        for _ in 0..2 {
            with_extra.locals.push(LocalDecl { ty: body.locals[src.0 as usize].ty, kind: LocalKind::Temp, name: None, region: RegionId(0) });
        }
        let sums = Summaries::default();
        let cx = make_ctx(&with_extra, &tcx, None, &sums);
        let mut st = grow_state(&[src]);
        // `src` is recorded on one path and unrecorded on the other; `anon` names no recorded storage at all.
        st.may_buf.insert((src, BufKey::Site(1)));
        st.unk.insert(src);
        cx.stmt(&mut st, &grow(extra, src), 3, 0, &mut |_, _| {});
        assert!(st.deadl.contains(&anon), "the unrecorded alias may share the storage: {:?}", st.deadl);
        assert!(!st.deadl.contains(&extra), "the fresh result of the statement is never consumed: {:?}", st.deadl);
        // With a single recorded storage and nothing unknown, the unrecorded buffers are untouched.
        let mut known = grow_state(&[src]);
        known.buf_id.insert(src, BufKey::Site(1));
        cx.stmt(&mut known, &grow(extra, src), 3, 0, &mut |_, _| {});
        assert!(!known.deadl.contains(&anon));
    }

    #[test]
    fn the_result_of_a_grow_of_an_unrecorded_buffer_is_live() {
        let (tcx, bodies) = program_bodies(HOLDER);
        let body = bodies.iter().find(|b| b.name == "main").unwrap();
        let src = buf_locals(body, &tcx)[0];
        let dst = Local(body.locals.len() as u32);
        let mut with_dst = body.clone();
        with_dst.locals.push(LocalDecl { ty: body.locals[src.0 as usize].ty, kind: LocalKind::Temp, name: None, region: RegionId(0) });
        let sums = Summaries::default();
        let cx = make_ctx(&with_dst, &tcx, None, &sums);
        let mut st = grow_state(&[src]);
        cx.stmt(&mut st, &grow(dst, src), 3, 0, &mut |_, _| {});
        assert!(st.buf_id.contains_key(&dst) && !st.deadl.contains(&dst), "{:?} {:?}", st.buf_id, st.deadl);
    }

    #[test]
    fn a_copy_of_a_buffer_that_may_name_an_unrecorded_storage_may_too() {
        let (tcx, bodies) = program_bodies(HOLDER);
        let body = bodies.iter().find(|b| b.name == "main").unwrap();
        let src = buf_locals(body, &tcx)[0];
        let dst = Local(body.locals.len() as u32);
        let mut with_dst = body.clone();
        with_dst.locals.push(LocalDecl { ty: body.locals[src.0 as usize].ty, kind: LocalKind::Temp, name: None, region: RegionId(0) });
        let sums = Summaries::default();
        let cx = make_ctx(&with_dst, &tcx, None, &sums);
        let mut st = grow_state(&[src]);
        st.may_buf.insert((src, BufKey::Site(1)));
        st.unk.insert(src);
        cx.stmt(&mut st, &mv(dst, src), 4, 0, &mut |_, _| {});
        assert!(st.unk.contains(&dst) && st.may_buf.contains(&(dst, BufKey::Site(1))), "{:?} {:?}", st.unk, st.may_buf);
    }

    #[test]
    fn a_join_with_a_live_unrecorded_alternative_is_not_published_as_a_new_allocation() {
        let (k1, k2) = (BufKey::Site(1), BufKey::Site(2));
        // Every recorded alternative is fresh, but the local may also name a live storage that lost its key.
        let (st, found) = store_with_alternatives(&[k1, k2], |st| {
            let l = st.may_buf.iter().next().unwrap().0;
            st.unk.insert(l);
        });
        assert!(found.iter().any(|m| m.contains("not proven to be a new allocation")), "{found:?}");
        assert!(!st.published.contains(&k1) && !st.published.contains(&k2));
    }

    #[test]
    fn a_join_of_a_fresh_buffer_with_a_keyless_one_keeps_the_keyless_alias_under_a_later_grow() {
        let (tcx, bodies) = program_bodies(HOLDER);
        let body = bodies.iter().find(|b| b.name == "main").unwrap();
        let src = buf_locals(body, &tcx)[0];
        let (alias, dst) = (Local(body.locals.len() as u32), Local(body.locals.len() as u32 + 1));
        let mut with_extra = body.clone();
        for _ in 0..2 {
            with_extra.locals.push(LocalDecl { ty: body.locals[src.0 as usize].ty, kind: LocalKind::Temp, name: None, region: RegionId(0) });
        }
        let sums = Summaries::default();
        let cx = make_ctx(&with_extra, &tcx, None, &sums);
        // Both paths hold `alias` keyless; one path gave `src` a fresh recorded buffer, the other left it keyless.
        let mut fresh_path = grow_state(&[src]);
        fresh_path.buf_id.insert(src, BufKey::Site(1));
        fresh_path.born.insert(BufKey::Site(1));
        let keyless_path = grow_state(&[src]);
        let mut st = join(&fresh_path, &keyless_path);
        assert!(st.unk.contains(&src));
        cx.stmt(&mut st, &grow(dst, src), 3, 0, &mut |_, _| {});
        assert!(st.deadl.contains(&alias), "the alias that kept the earlier buffer is consumed: {:?}", st.deadl);
        assert!(!st.deadl.contains(&dst));
    }

    #[test]
    fn a_single_identity_does_not_publish_when_an_unrecorded_alternative_is_possible() {
        let site = BufKey::Site(5);
        // Directly: one recorded, born, unpublished storage, and `unk`.
        let (tcx, bodies) = program_bodies(HOLDER);
        let body = bodies.iter().find(|b| b.name == "main").unwrap();
        let holder = body.locals.iter().position(|l| crate::mono::class_instance_name(&tcx, tcx.deref_ty(l.ty)).as_deref() == Some("S")).map(|i| Local(i as u32)).unwrap();
        let buf = buf_locals(body, &tcx)[0];
        let sums = Summaries::default();
        let cx = make_ctx(body, &tcx, None, &sums);
        let store = stmt_of(StmtKind::Assign(Place { local: holder, proj: vec![Proj::Field(0)] }, Rvalue::Use(Operand::Move(Place::local(buf)))));
        for unk in [false, true] {
            let mut st = s();
            let owner = cx.eff(RegionId(0));
            st.f.extend([(holder, owner), (buf, owner)]);
            st.buf_id.insert(buf, site);
            st.born.insert(site);
            if unk {
                st.unk.insert(buf);
            }
            let mut found = Vec::new();
            cx.stmt(&mut st, &store, 0, 0, &mut |_, m| found.push(m));
            assert_eq!(found.is_empty(), !unk, "unk = {unk}: {found:?}");
        }
    }

    #[test]
    fn a_grow_that_overwrites_its_unrecorded_source_still_consumes_the_unrecorded_aliases() {
        let (tcx, bodies) = program_bodies(HOLDER);
        let body = bodies.iter().find(|b| b.name == "main").unwrap();
        let src = buf_locals(body, &tcx)[0];
        let anon = Local(body.locals.len() as u32);
        let mut with_anon = body.clone();
        with_anon.locals.push(LocalDecl { ty: body.locals[src.0 as usize].ty, kind: LocalKind::Temp, name: None, region: RegionId(0) });
        let sums = Summaries::default();
        let cx = make_ctx(&with_anon, &tcx, None, &sums);
        let mut st = grow_state(&[src]);
        st.may_buf.insert((src, BufKey::Site(1)));
        st.unk.insert(src);
        // `src = bufGrow(&src, ..)`: the result goes to the very local that is read.
        cx.stmt(&mut st, &grow(src, src), 3, 0, &mut |_, _| {});
        assert!(st.deadl.contains(&anon), "{:?}", st.deadl);
        assert!(!st.deadl.contains(&src), "the new result is live");
    }

    #[test]
    fn a_name_that_loses_one_of_several_alternatives_to_a_new_allocation_may_still_hold_the_lost_one() {
        let (l, other) = (Local(5), Local(6));
        let (k1, k2) = (BufKey::Site(1), BufKey::Site(2));
        let mut st = s();
        st.may_buf.extend([(l, k1), (l, k2)]);
        Ctx::new_storage(&mut st, other, k1);
        assert!(st.may_buf.contains(&(l, k2)) && !st.may_buf.contains(&(l, k1)));
        assert!(st.unk.contains(&l), "the value of the lost alternative is still possible");
        assert!(!st.unk.contains(&other));
    }

    #[test]
    fn the_unrecorded_scan_skips_buffers_another_arena_provably_owns() {
        let (tcx, bodies) = program_bodies(HOLDER);
        let body = bodies.iter().find(|b| b.name == "main").unwrap();
        let src = buf_locals(body, &tcx)[0];
        let (same, other) = (Local(body.locals.len() as u32), Local(body.locals.len() as u32 + 1));
        let mut with_two = body.clone();
        for _ in 0..2 {
            with_two.locals.push(LocalDecl { ty: body.locals[src.0 as usize].ty, kind: LocalKind::Temp, name: None, region: RegionId(0) });
        }
        let sums = Summaries::default();
        let cx = make_ctx(&with_two, &tcx, None, &sums);
        let mut st = grow_state(&[src]);
        st.f.insert(same, Own::Dyn(Local(9)));
        st.f.insert(other, Own::Dyn(Local(8)));
        cx.stmt(&mut st, &grow(Local(0), src), 3, 0, &mut |_, _| {});
        assert!(st.deadl.contains(&same), "same arena, no recorded storage: may alias");
        assert!(!st.deadl.contains(&other), "another arena owns it: growing `src` cannot relocate it: {:?}", st.deadl);
    }

    #[test]
    fn the_unrecorded_scan_skips_an_empty_buffer_that_has_no_storage() {
        let (tcx, bodies) = program_bodies(HOLDER);
        let body = bodies.iter().find(|b| b.name == "main").unwrap();
        let src = buf_locals(body, &tcx)[0];
        let empty = Local(body.locals.len() as u32);
        let mut with_empty = body.clone();
        with_empty.locals.push(LocalDecl { ty: body.locals[src.0 as usize].ty, kind: LocalKind::Temp, name: None, region: RegionId(0) });
        let sums = Summaries::default();
        let cx = make_ctx(&with_empty, &tcx, None, &sums);
        // The source's owner is not proven (the grow is rejected separately), so the owner rule cannot exclude anything.
        let mut st = grow_state(&[]);
        st.f.insert(empty, Own::Empty);
        cx.stmt(&mut st, &grow(Local(0), src), 3, 0, &mut |_, _| {});
        assert!(!st.deadl.contains(&empty), "`bufEmpty` has no storage to share: {:?}", st.deadl);
    }
}
