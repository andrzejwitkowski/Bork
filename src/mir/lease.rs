//! Lease ownership of one MIR body (RFC 0008 5.4 Conf, 5.5 T1 and event lemma, 5.6 O1; #412).
//!
//! One forward fixpoint over the CFG with three kinds of fact, each joined the way its use needs:
//!
//! - **Must-owner** (`f`, `buf_id`): which arena an object handle, an `arenaOf` value or a `Buf` belongs to. Used where
//!   equality must be *proven* (buffer grow and store). A join keeps a fact only when both sides agree.
//! - **May-target** (`refs`, the targets of live temporaries and observations): the set of arenas a `Ref` may
//!   point into. A join is the union. A local with no entry, or an entry holding [`Own::AnyScoped`], is *unknown and may
//!   be scoped*; every consumer treats it as every `DynamicScoped` arena of the body. Unknown is never safe. An unknown target of an
//!   adaptive `Ref` is [`Own::NotScoped`] while no such `Ref` can have been made into one of them (`adap_open`, #530).
//! - **Arena order** (`created`, `older`, `maybe`): which arena's *current instance* certainly existed before which, dropped
//!   for an arena the moment it is created again.
//!
//! Facts name stable arena identities, not locals, and every definition of a local drops its facts before the
//! statement's own rule adds new ones.
//!
//! Limits: facts do not cross a call (a `Buf` argument or a call result has no owner and is rejected where one is needed;
//! a `Ref` result is unknown).

use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet, HashSet};
#[cfg(test)]
use std::collections::{HashMap, VecDeque};

use super::body::*;
use super::event::{as_use, ArenaEvent, At, By, Callee, Cell, Depth, Event, LeaseOp, ObserveEvent, Of, Slot, Src, WriteKind};

mod addressed;
#[cfg(test)]
mod addressed_tests;
mod certify;
#[cfg(test)]
mod certify_tests;
mod storage;
mod calls;
mod ends;
mod envs;
#[cfg(test)]
mod envs_tests;
#[cfg(test)]
mod buf_tests;
#[cfg(test)]
mod call_tests;
#[cfg(test)]
mod p6_tests;
#[cfg(test)]
mod pv_tests;
#[cfg(test)]
mod scale_tests;
#[cfg(test)]
mod storage_laws;
#[cfg(test)]
mod storage_model;
use addressed::Addressed;
use calls::{BufEffects, BufResult, Contracts, OwnerReq, Writes};
use ends::{join_ends, unknown_end, End, Ends};
use storage::{Bufs, Fact, Store};
use crate::ty::{TyCtx, TyData, TyId};

/// Receives `(statement, message)` for each violation; the statement is `None` for the terminator.
type Report<'a> = dyn FnMut(Option<usize>, String) + 'a;
/// `(block, statement, message)`.
pub(super) type Found = Vec<(BlockId, Option<usize>, String)>;
/// `(block, statement, message, user_note)` for [`super::verify::VerifyKind::EnvLifetime`] findings.
pub(super) type EnvFound = Vec<(BlockId, Option<usize>, String, String)>;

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
    /// #533 (U2): the caller's arena holding the slot of a captured homed parameter (`ByAddress` or `InPlace`).
    /// Never enters `f`, `refs`, `placed`, or interprocedural contracts; distinct `SlotHome`s are never disjoint.
    SlotHome(Local),
    /// An arena of the caller: where the `Ref` argument at this position (`Call.args` index) points. Never one of this body's
    /// scoped arenas; traceable to the argument, so a callee that returns it can be summarised (#426.1a). Never an owner proof.
    RefArg(usize),
    /// An arena a callee made and re-homed its `Ref` result to (`RefTarget::FreshFree`): not scoped here, not any arena this body can
    /// name, so never an owner proof.
    Fresh,
    /// Unknown, and possibly any `DynamicScoped` arena of this body.
    AnyScoped,
    /// #530: unknown, and proven not to be a `DynamicScoped` arena of this body (RFC 0008 §17.1): what an adaptive `Ref` targets while
    /// `S::adap_open` is false. It names no arena, so it proves no owner, no protection and no freshness.
    NotScoped,
}

/// The arenas a `Ref` may point into. Empty is a definitely absent reference.
type Tg = BTreeSet<Own>;

fn unknown() -> Tg {
    BTreeSet::from([Own::AnyScoped])
}

/// #530: `tg` for a place that someone else may write. That the value there was `NotScoped` says nothing about the next one.
fn rewritable(mut tg: Tg) -> Tg {
    if tg.remove(&Own::NotScoped) {
        tg.insert(Own::AnyScoped);
    }
    tg
}

/// #426.1a: where a callee's `Ref` result may come from.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
enum RefTarget {
    /// The `Ref` argument at this `Call.args` position.
    Arg(usize),
    /// An object the callee allocated in a non-scoped dynamic arena of its own and re-homed to the result sink: never one of
    /// the caller's scoped arenas. Says nothing about protection (SP) or ordering.
    FreshFree,
}

/// A buffer's storage identity: the allocation that made it (`Site`), or the field it was loaded from (`Field`, #440 case 4).
/// `class` is the interned conservative storage alias class `(declaring monomorphized class of the terminal field, terminal
/// field index)`: two field storages may alias iff their `class` is equal (bases and access paths never prove disjointness).
/// `path` is the interned full class-qualified access path, `base` the root local, and `nested` is true when the place has
/// more than one class-field step. `base`/`path`/`nested` are exact bookkeeping only (`revived`, `forget`); nested places are
/// never revived.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
enum BufKey {
    Site(u32),
    Field { base: Local, class: u32, path: u32, nested: bool },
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
    carrier: Ends,
    /// #483: the targets of the lease that come from a `Clone` (directly, or moved on from a temporary that held one); `AnyScoped` when the
    /// cloned source was unknown. Empty for a call result and any other origin. Kept apart from `target`, which also holds the other
    /// paths' targets after a join: only these are judged as a clone when the lease is moved into a variable.
    clone_targets: Tg,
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
    /// #470: this way may be a value read out of a field that was stored with an arena claim nobody proved (`fo_poison`). It is
    /// provenance information, not protection and not ownership: it proves nothing, never makes `pairs` or `obs` stronger, and only
    /// tells a later store of the value to mark its destination field (`claims_unproven`). Combining ways keeps it (`both`, `Pv::Many`,
    /// `derive`); only a store with a proven owner clears the mark of a *field*, never of a value.
    poison: bool,
}

/// Where a pointer local may have got its value. It has no iterator on purpose: over `Many` an `all` would be true and a loop would
/// report nothing, so every reader has to say what `Many` means to it.
#[derive(Clone, PartialEq, Eq, Debug)]
enum Pv {
    /// All the ways, one per distinct path (an empty set: not a pointer, or not assigned yet), at most `MAX_ALTS`. The pointer is
    /// protected only when every way is: missing provenance is never "safe".
    Ways(BTreeSet<Alt>),
    /// More ways than are kept apart (#570, RFC 0009 §2). It proves nothing: no protection, no owner, no current instance. It absorbs
    /// every join, so a value cannot get its ways back; only a new value with valid evidence of its own replaces it. `claims`: one of
    /// the ways was marked (`Alt::poison`) or named a dynamic arena, which is what `claims_unproven` would have seen.
    Many { claims: bool },
}

/// More distinct ways than this become `Pv::Many`: a sound loss of precision that bounds the lattice.
const MAX_ALTS: usize = 8;

impl Default for Pv {
    fn default() -> Pv {
        Pv::Ways(BTreeSet::new())
    }
}

impl Pv {
    fn one(way: Alt) -> Pv {
        Pv::Ways(BTreeSet::from([way]))
    }

    /// One way into these arenas, with no pin and no mark.
    fn of_pairs(pairs: Option<BTreeMap<Local, Root>>) -> Pv {
        Pv::one(Alt { pairs, obs: BTreeSet::new(), poison: false })
    }

    /// The ways, if there are any and they are known. `None` proves nothing.
    fn ways(&self) -> Option<&BTreeSet<Alt>> {
        match self {
            Pv::Ways(v) if !v.is_empty() => Some(v),
            Pv::Ways(_) | Pv::Many { .. } => None,
        }
    }

    /// Whether a way is marked or names a dynamic arena.
    fn claims(&self) -> bool {
        match self {
            Pv::Ways(v) => v.iter().any(|a| a.poison || a.pairs.as_ref().is_some_and(|m| !m.is_empty())),
            Pv::Many { claims } => *claims,
        }
    }

    /// Whether what is made of this value is marked (#470).
    fn poisoned(&self) -> bool {
        match self {
            Pv::Ways(v) => v.iter().any(|a| a.poison),
            Pv::Many { claims } => *claims,
        }
    }

    fn mark(&mut self) {
        match self {
            Pv::Ways(_) => self.map_ways(|a| Alt { poison: true, ..a }),
            Pv::Many { claims } => *claims = true,
        }
    }

    /// Changes every way. `Many` has none left to change: what ages, loses a root or gets one was given up with them.
    fn map_ways(&mut self, f: impl FnMut(Alt) -> Alt) {
        if let Pv::Ways(v) = self {
            *v = std::mem::take(v).into_iter().map(f).collect();
        }
    }

    /// The ways of both. Associative, commutative and idempotent, so a state that only takes joins never goes back (#570).
    fn join(self, other: &Pv) -> Pv {
        match (self, other) {
            (Pv::Ways(mut a), Pv::Ways(b)) => {
                a.extend(b.iter().cloned());
                cap(a)
            }
            (a, b) => Pv::Many { claims: a.claims() || b.claims() },
        }
    }

    /// Every way of the one with every way of the other (`both`): a value made of the two.
    fn product(&self, other: &Pv) -> Pv {
        match (self, other) {
            (Pv::Ways(a), Pv::Ways(b)) => cap(a.iter().flat_map(|x| b.iter().map(|y| both(x, y))).collect()),
            (a, b) => Pv::Many { claims: a.claims() || b.claims() },
        }
    }
}

#[cfg(test)]
impl FromIterator<Alt> for Pv {
    fn from_iter<I: IntoIterator<Item = Alt>>(ways: I) -> Pv {
        Pv::Ways(ways.into_iter().collect())
    }
}

#[cfg(test)]
impl<const N: usize> From<[Alt; N]> for Pv {
    fn from(ways: [Alt; N]) -> Pv {
        ways.into_iter().collect()
    }
}

/// A way of a value read out of a poisoned field (#470): unproven, and marked.
fn poisoned() -> Alt {
    Alt { pairs: None, obs: BTreeSet::new(), poison: true }
}

fn unproven() -> Alt {
    Alt { pairs: None, obs: BTreeSet::new(), poison: false }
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
    Alt { pairs, obs: if a.obs == b.obs { a.obs.clone() } else { BTreeSet::new() }, poison: a.poison || b.poison }
}

fn cap(ways: BTreeSet<Alt>) -> Pv {
    let many = ways.len() > MAX_ALTS;
    let v = Pv::Ways(ways);
    if many { Pv::Many { claims: v.claims() } } else { v }
}

fn join_pv(a: &BTreeMap<Local, Pv>, b: &BTreeMap<Local, Pv>) -> BTreeMap<Local, Pv> {
    let mut out = a.clone();
    for (l, y) in b {
        let e = out.entry(*l).or_default();
        *e = std::mem::take(e).join(y);
    }
    // A pointer given a value on one side only is unassigned on the other path: a use there has no provenance, which is
    // never "safe" (a live read of it is reported; a local dead at the join is not looked at).
    for (l, v) in out.iter_mut() {
        if !a.contains_key(l) || !b.contains_key(l) {
            *v = std::mem::take(v).join(&Pv::one(unproven()));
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
    /// Whose end may end what a `Ref` local, or one that leads to an object, holds (`ends.rs`): the arenas whose kind the handle can have, what keeps the
    /// arena of the object, the observation it was read under. Obligations, never evidence; missing means unknown (#591).
    carrier: BTreeMap<Local, Ends>,
    /// Scoped targets a closure value captured (a missing entry captures none).
    caps: BTreeMap<Local, Tg>,
    /// #482 (A): locals carrying a closure/holder whose captured `Ref` targets may hide a scoped `Ref` from this body.
    caps_opaque: BTreeSet<Local>,
    /// #482 (A): locals carrying an opaque closure/holder inherited only from a parameter or call result (cannot hold
    /// this body's scoped arenas, so `leaves_body` ignores it, but `cap_results` and `call_cap_target` still fail closed).
    caps_param_opaque: BTreeSet<Local>,
    /// #482 (D): per `(allocation site, field)` captured `Ref` targets (may-union; never cleared on re-alloc).
    fcaps: BTreeMap<(u32, u32), Tg>,
    /// #482 (A): `(allocation site, field)` entries that may carry a local opaque closure/holder.
    fcaps_opaque: BTreeSet<(u32, u32)>,
    /// #482 (A): `(allocation site, field)` entries that may carry a param/call-origin opaque closure/holder.
    fcaps_param_opaque: BTreeSet<(u32, u32)>,
    /// #482 (D): per `(allocation site, field)` object allocation sites stored in the field (may-union; `UNTRACKED` if unknown).
    fobjs: BTreeMap<(u32, u32), BTreeSet<u32>>,
    /// #482 (D): class fields possibly written by a call or closure call (applies to `escaped_sites` only; widens `fcaps`, never `AnyScoped`).
    fcaps_poison_fields: BTreeSet<FieldId>,
    fcaps_poison_all: bool,
    fcaps_poison_closure: bool,
    /// #482 (D): extra targets injected by an incomplete `CallClosure` (may land even in untracked holders).
    fcaps_closure_extra: Tg,
    /// #482 (A): opaque poison matching `fcaps_poison_*` (for untracked local opaque stores or calls).
    fcaps_opaque_fields: BTreeSet<FieldId>,
    fcaps_opaque_all: bool,
    fcaps_opaque_closure: bool,
    /// #482 (A): param-only opaque poison for untracked/mixed field stores of param/call-origin holders.
    fcaps_param_opaque_fields: BTreeSet<FieldId>,
    fcaps_param_opaque_all: bool,
    /// #482 (D): sites mutated by a `CallClosure` whose callee captured them, and their injected caps / opacity.
    fcaps_poison_sites: BTreeMap<u32, Tg>,
    fcaps_opaque_sites: BTreeSet<u32>,
    /// #482 (D/B): sites whose `frefs`/`fobjs` were invalidated by a targeted `CallClosure`.
    frefs_poison_sites: BTreeSet<u32>,
    fobjs_poison_sites: BTreeSet<u32>,
    /// #482 (D): `fobjs` invalidation for calls and untracked object stores (applies to `escaped_sites` only).
    fobjs_poison_fields: BTreeSet<FieldId>,
    fobjs_poison_all: bool,
    fobjs_poison_closure: bool,
    /// #482 (D): holder sites captured by a closure local (for targeted `CallClosure` write invalidation).
    closure_targets: BTreeMap<Local, BTreeSet<u32>>,
    /// #482 (D): closure locals whose `closure_targets` set may be missing some writable site.
    closure_targets_incomplete: BTreeSet<Local>,
    /// #482 (D/B): closure locals that may write a class field (absent = proven read-only, preserves `frefs`/`fobjs`).
    closure_may_write: BTreeSet<Local>,
    /// #482 (E/env): locals carrying a closure environment allocated in a body-local region (projected from `envs` in PR 2).
    flocal_env: BTreeSet<(u32, u32)>,
    flocal_env_sites: BTreeSet<u32>,
    flocal_env_all: bool,
    flocal_env_closure: bool,
    /// #482 (D/B): allocation sites that have escaped to a call or closure capture (transitively via `fobjs`).
    escaped_sites: BTreeSet<u32>,
    /// #482 (B): per `(allocation site, field)` targets of every `Ref` stored into that field (may-union; never cleared on re-alloc).
    frefs: BTreeMap<(u32, u32), Tg>,
    /// #482 (B): `(site, field)` poisoned by an unknown `Ref` store.
    frefs_poison: BTreeSet<(u32, u32)>,
    /// #482 (B): class fields possibly written by a call (applies to `escaped_sites` only; fail closed to `unknown()`).
    frefs_poison_fields: BTreeSet<FieldId>,
    frefs_poison_all: bool,
    frefs_poison_closure: bool,
    /// #482 (B): `Ref` fields written through an untracked base (applies to all sites of that field).
    frefs_untracked_fields: BTreeSet<FieldId>,
    frefs_untracked_all: bool,
    /// #434: what every buffer local may name (`storage.rs`): one set of possible storages per local, possibly consumed.
    bufs: Bufs,
    live: BTreeMap<Local, Lease>,
    obs: BTreeMap<Local, Obs>,
    /// `absent` flag local -> its observation.
    flag: BTreeMap<Local, Local>,
    /// Ref slots registered for drop in a lexical arena, until that region ends.
    registered: BTreeMap<Local, RegionId>,
    /// #483: the slots registered on EVERY path to here, in the same arena (must-fact: `registered` is a may-fact, joined by union,
    /// and cannot prove that a `Store` has a release behind it). Set with `registered`, dropped with it when its region ends, `agree`d at a join.
    registered_all: BTreeMap<Local, RegionId>,
    /// Observation slots an arena callback may still read, until that arena dies. Independent of the pin: a consuming
    /// `ObservationRelease` clears the pin but does not unregister the callback.
    cleanup: BTreeSet<(Local, Own)>,
    /// Variables a `Clone` wrote that are not yet registered for release in their own region's arena.
    pending: BTreeSet<(Local, Own)>,
    /// Objects allocated here whose fields may still be uninitialised, and the `Ref` fields written since.
    fresh: BTreeSet<Local>,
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
    /// #434/#440: the allocation site of the object a local names, and that object is the newest instance of the site. Set by
    /// a bare `Alloc`, carried only by `Create` (via `site_of`), `Clone`, `Rehome`, a bare copy and a successful `Observe`;
    /// cleared for every local when the site allocates again, killed on redefinition, kept at a join only where both paths
    /// agree (must-fact). Object identity and nothing else: it says nothing about arenas, pins or SP protection.
    oid: BTreeMap<Local, u32>,
    /// #434: the proven owner of the class value a local read out of a field (`x = h.f`), from `fo`. `Conf` reads it
    /// (`resolve_owner`). #470: the read also gives `x` the provenance of that owner instead of the holder's (`field_read_pv`),
    /// so `pv_consistent` agrees with it; `fv` alone is still no proof of protection: roots and pins come from the instance
    /// facts below, and a current dynamic instance only from a handle `ident` proved current.
    fv: BTreeMap<Local, Own>,
    /// The locals whose `fv` owner came from an `fo_old` entry. Same reading as `fo_old`.
    fv_old: BTreeSet<Local>,
    /// #434: `(site, field)`: the owner of the class value last stored in that field of the newest object allocated at `site`
    /// (must-fact, agree at joins). Dropped by every write that may reach the field, every call, every region exit, the
    /// re-creation of the owning arena and a new allocation at `site`.
    fo: BTreeMap<(u32, u32), Own>,
    /// The `fo` keys whose owner is an *earlier instance* of its arena (the value was written through a handle read before the
    /// arena was created again), or one whose instance `ident` could not prove current (#470: `Unknown` is never `Cur`): still a
    /// fact about scope (the earlier instance keeps its lexical parent), never about the current instance. May-fact: union at
    /// joins; a key without an `fo` entry means nothing.
    fo_old: BTreeSet<(u32, u32)>,
    /// #470: the `fo` keys whose last stored value claimed a dynamic arena (`st.f`) that its provenance did not prove: no field fact
    /// was built, and a read of the field is unproven for SP (never the holder's protection). May-fact: union at joins; kept
    /// (conservatively) until the field is stored with a proven owner or the site allocates again.
    fo_poison: BTreeSet<(u32, u32)>,
    /// #489: a call with `FieldEffects::Unknown` (non-closure) ran on some path to here: any field without a newer strong `fo`
    /// update may have been overwritten with an unproven value. May-fact: OR at joins.
    fo_poison_all: bool,
    /// #489: a `CallClosure` ran on some path to here: clears `fo` and poisons every field unless the whole-program summary
    /// independently proves the field's containment invariant across all closure bodies (`Summaries::contained_fields`).
    fo_poison_closure: bool,
    /// #434: allocation sites that may have run, and the ones that may have run more than once (their objects are not
    /// one identity). May-facts, union at joins.
    alloc_seen: BTreeSet<u32>,
    repeated: BTreeSet<u32>,
    /// #530: an adaptive `Ref` into a scoped arena of this body may exist (may-fact: OR at joins, never cleared). While it is false
    /// none does (RFC 0008 §17.1), which is what `place_targets` narrows an unknown adaptive target with.
    adap_open: bool,
    /// #530: the objects that are in the arena `f` names (must-fact): a parameter, an allocation of this body, a result proven built
    /// by its callee (none before #576). A callee may also hand on an object of a caller's, and `f` then says where it was told to allocate.
    placed: BTreeSet<Local>,
    /// #533: whether a closure of this body may write a variable it captured by address on some path (OR at joins).
    addr_open: bool,
    /// #573 (PR 2): whether a closure environment with unmoved keys may have been stored into a holder (OR at joins).
    unmoved: bool,
    /// #533 (PR 4): allocation sites whose names may lead to an object this body does not know (may-fact, union at joins).
    unsure: BTreeSet<u32>,
    /// #533 (PR 4): objects proven to lie in the current `home(h)` of local `h` (must-fact, intersection at joins).
    homed: BTreeMap<Local, Local>,
    /// #573 (PR 2): per-local closure environment lifetime facts (replaces `local_env`; `flocal_env*` stay until PR 4).
    envs: BTreeMap<Local, envs::EnvCell>,
}

fn agree<V: Copy + PartialEq>(a: &BTreeMap<Local, V>, b: &BTreeMap<Local, V>) -> BTreeMap<Local, V> {
    a.iter().filter_map(|(l, x)| (b.get(l) == Some(x)).then_some((*l, *x))).collect()
}

/// Union of may-sets where a missing entry means "none".
fn union_all<K: Ord + Clone, V: Ord + Copy>(a: &BTreeMap<K, BTreeSet<V>>, b: &BTreeMap<K, BTreeSet<V>>) -> BTreeMap<K, BTreeSet<V>> {
    let mut out = a.clone();
    for (k, t) in b {
        out.entry(k.clone()).or_default().extend(t.iter().copied());
    }
    out
}

/// Returns `l`'s allocation sites only when non-empty and free of `UNTRACKED`.
fn tracked_pts(st: &S, l: Local) -> Option<&BTreeSet<u32>> {
    st.pts.get(&l).filter(|m| !m.is_empty() && !m.contains(&UNTRACKED))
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
    let mut out = union_all(a, b);
    for (l, set) in out.iter_mut() {
        if !a.contains_key(l) || !b.contains_key(l) {
            set.insert(UNTRACKED);
        }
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

/// An order held on one path stays when the other path never created that arena: only that path can have its current instance.
fn join_older(a: &S, b: &S) -> BTreeMap<Own, BTreeSet<Own>> {
    let mut out: BTreeMap<Own, BTreeSet<Own>> = a.older.iter().filter_map(|(k, x)| b.older.get(k).map(|y| (*k, x.intersection(y).copied().collect()))).collect();
    for (side, other) in [(a, b), (b, a)] {
        out.extend(side.older.iter().filter(|(k, _)| !other.older.contains_key(*k) && !other.maybe.contains(*k)).map(|(k, x)| (*k, x.clone())));
    }
    out
}

impl S {
    /// The current instance of `o` ends or is replaced: no order proven for it holds, on either side of the relation.
    fn end_instance(&mut self, o: Own) {
        self.created.remove(&o);
        self.older.remove(&o);
        for earlier in self.older.values_mut() {
            earlier.remove(&o);
        }
    }

    /// Transitively closes `self.unsure` along recorded object-field edges (`fobjs`).
    fn close_unsure(&mut self) {
        if self.unsure.is_empty() {
            return;
        }
        let mut work: Vec<u32> = self.unsure.iter().copied().collect();
        while let Some(s) = work.pop() {
            for next in self.fobjs.range((s, 0)..=(s, u32::MAX)).flat_map(|(_, n)| n) {
                if *next != UNTRACKED && self.unsure.insert(*next) {
                    work.push(*next);
                }
            }
        }
    }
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
        e.clone_targets.extend(x.clone_targets.iter().copied());
    }
    let mut registered = a.registered.clone();
    registered.extend(b.registered.iter().map(|(l, r)| (*l, *r)));
    let fobjs = union_all(&a.fobjs, &b.fobjs);
    let mut escaped_sites: BTreeSet<u32> = a.escaped_sites.union(&b.escaped_sites).copied().collect();
    // Re-close `escaped_sites` over joined `fobjs` so an edge added on one branch under a root escaped on the other is included.
    let mut esc_work: Vec<u32> = escaped_sites.iter().copied().filter(|s| *s != UNTRACKED).collect();
    while let Some(s) = esc_work.pop() {
        for ((fs, _), next) in &fobjs {
            if *fs == s {
                for &ns in next {
                    if ns != UNTRACKED && escaped_sites.insert(ns) {
                        esc_work.push(ns);
                    }
                }
            }
        }
    }
    let closure_targets = union_all(&a.closure_targets, &b.closure_targets);
    let mut closure_targets_incomplete: BTreeSet<Local> = a.closure_targets_incomplete.union(&b.closure_targets_incomplete).copied().collect();
    for &l in closure_targets.keys() {
        if !a.closure_targets.contains_key(&l) || !b.closure_targets.contains_key(&l) {
            closure_targets_incomplete.insert(l);
        }
    }
    let mut st = S {
        f,
        refs,
        carrier: join_ends(&a.carrier, &b.carrier),
        caps: union_all(&a.caps, &b.caps),
        caps_opaque: a.caps_opaque.union(&b.caps_opaque).copied().collect(),
        caps_param_opaque: a.caps_param_opaque.union(&b.caps_param_opaque).copied().collect(),
        fcaps: union_all(&a.fcaps, &b.fcaps),
        fcaps_opaque: a.fcaps_opaque.union(&b.fcaps_opaque).copied().collect(),
        fcaps_param_opaque: a.fcaps_param_opaque.union(&b.fcaps_param_opaque).copied().collect(),
        fobjs,
        fcaps_poison_fields: a.fcaps_poison_fields.union(&b.fcaps_poison_fields).cloned().collect(),
        fcaps_poison_all: a.fcaps_poison_all || b.fcaps_poison_all,
        fcaps_poison_closure: a.fcaps_poison_closure || b.fcaps_poison_closure,
        fcaps_closure_extra: a.fcaps_closure_extra.union(&b.fcaps_closure_extra).copied().collect(),
        fcaps_opaque_fields: a.fcaps_opaque_fields.union(&b.fcaps_opaque_fields).cloned().collect(),
        fcaps_opaque_all: a.fcaps_opaque_all || b.fcaps_opaque_all,
        fcaps_opaque_closure: a.fcaps_opaque_closure || b.fcaps_opaque_closure,
        fcaps_param_opaque_fields: a.fcaps_param_opaque_fields.union(&b.fcaps_param_opaque_fields).cloned().collect(),
        fcaps_param_opaque_all: a.fcaps_param_opaque_all || b.fcaps_param_opaque_all,
        fcaps_poison_sites: union_all(&a.fcaps_poison_sites, &b.fcaps_poison_sites),
        fcaps_opaque_sites: a.fcaps_opaque_sites.union(&b.fcaps_opaque_sites).copied().collect(),
        frefs_poison_sites: a.frefs_poison_sites.union(&b.frefs_poison_sites).copied().collect(),
        fobjs_poison_sites: a.fobjs_poison_sites.union(&b.fobjs_poison_sites).copied().collect(),
        fobjs_poison_fields: a.fobjs_poison_fields.union(&b.fobjs_poison_fields).cloned().collect(),
        fobjs_poison_all: a.fobjs_poison_all || b.fobjs_poison_all,
        fobjs_poison_closure: a.fobjs_poison_closure || b.fobjs_poison_closure,
        closure_targets,
        closure_targets_incomplete,
        closure_may_write: a.closure_may_write.union(&b.closure_may_write).copied().collect(),
        flocal_env: a.flocal_env.union(&b.flocal_env).copied().collect(),
        flocal_env_sites: a.flocal_env_sites.union(&b.flocal_env_sites).copied().collect(),
        flocal_env_all: a.flocal_env_all || b.flocal_env_all,
        flocal_env_closure: a.flocal_env_closure || b.flocal_env_closure,
        escaped_sites,
        frefs: union_all(&a.frefs, &b.frefs),
        frefs_poison: a.frefs_poison.union(&b.frefs_poison).copied().collect(),
        frefs_poison_fields: a.frefs_poison_fields.union(&b.frefs_poison_fields).cloned().collect(),
        frefs_poison_all: a.frefs_poison_all || b.frefs_poison_all,
        frefs_poison_closure: a.frefs_poison_closure || b.frefs_poison_closure,
        frefs_untracked_fields: a.frefs_untracked_fields.union(&b.frefs_untracked_fields).cloned().collect(),
        frefs_untracked_all: a.frefs_untracked_all || b.frefs_untracked_all,
        bufs: Bufs::join(&a.bufs, &b.bufs),
        live,
        obs,
        flag: agree(&a.flag, &b.flag),
        registered,
        registered_all: agree(&a.registered_all, &b.registered_all),
        cleanup: a.cleanup.union(&b.cleanup).copied().collect(),
        pending: a.pending.union(&b.pending).copied().collect(),
        fresh: a.fresh.intersection(&b.fresh).copied().collect(),
        inited: a.inited.union(&b.inited).copied().collect(),
        building: union_all(&a.building, &b.building),
        pts: join_pts(&a.pts, &b.pts),
        ref_old: union_all(&a.ref_old, &b.ref_old),
        stale_reg: a.stale_reg.union(&b.stale_reg).copied().collect(),
        esc: a.esc.union(&b.esc).copied().collect(),
        stale: a.stale.union(&b.stale).copied().collect(),
        rooted: join_rooted(a, b),
        pv: join_pv(&a.pv, &b.pv),
        created: a.created.intersection(&b.created).copied().collect(),
        older: join_older(a, b),
        maybe: a.maybe.union(&b.maybe).copied().collect(),
        oid: agree(&a.oid, &b.oid),
        fv: agree(&a.fv, &b.fv),
        fv_old: a.fv_old.union(&b.fv_old).copied().collect(),
        fo_old: a.fo_old.union(&b.fo_old).copied().collect(),
        fo_poison: a.fo_poison.union(&b.fo_poison).copied().collect(),
        fo_poison_all: a.fo_poison_all || b.fo_poison_all,
        fo_poison_closure: a.fo_poison_closure || b.fo_poison_closure,
        fo: a.fo.iter().filter(|(k, v)| b.fo.get(k) == Some(v)).map(|(k, v)| (*k, *v)).collect(),
        alloc_seen: a.alloc_seen.union(&b.alloc_seen).copied().collect(),
        repeated: a.repeated.union(&b.repeated).copied().collect(),
        adap_open: a.adap_open || b.adap_open,
        placed: a.placed.intersection(&b.placed).copied().collect(),
        addr_open: a.addr_open || b.addr_open,
        unmoved: a.unmoved || b.unmoved,
        unsure: if a.unsure.is_empty() && b.unsure.is_empty() { BTreeSet::new() } else { a.unsure.union(&b.unsure).copied().collect() },
        homed: if a.homed.is_empty() || b.homed.is_empty() { BTreeMap::new() } else { agree(&a.homed, &b.homed) },
        envs: envs::join_envs(&a.envs, &b.envs),
    };
    st.close_unsure();
    st
}

struct Ctx<'a> {
    body: &'a Body,
    tcx: &'a TyCtx,
    /// Regions with a `RegionEnter`: the ones that have an arena (`lower.rs` `region_slots`).
    pushed: BTreeSet<RegionId>,
    /// `DynamicScoped` arenas by their local, with the lexical region of their parent (`None`: not lexical).
    scoped: BTreeMap<Local, Option<RegionId>>,
    /// #426.1a: the dynamic arenas some `ArenaCreateDynamic { scoped: false }` of this body defines.
    unscoped: BTreeSet<Local>,
    /// #530: the variables some closure of this body captures by address. (Those a closure body itself has by address are its `Arg`s.)
    by_address: BTreeSet<Local>,
    /// #533: fixed per-body metadata for R3 addressed captures (`addressed.rs`).
    addressed: Addressed,
    /// Statements before each block: `site_base[bi] + si` names an allocation site uniquely (no bit-packing that a
    /// long block could overflow).
    site_base: Vec<u32>,
    /// #434: the class each object allocation site builds (a write to a field of that class may reach its objects).
    site_class: BTreeMap<u32, SiteClass>,
    /// #434: what callees return (`Owned` buffers only); empty for a body checked alone.
    sums: &'a Summaries,
    /// Whether this body's owner requirements are exported to its callers: a requirement whose only proof is a parameter's
    /// arena is then recorded as a candidate instead of reported. Never true without a summary that carries it.
    defer: bool,
    /// #489: collect whole-program containment audit (only during `Summaries::of` Phase B).
    collect_audit: bool,
    /// Scratchpad of the block being analysed; `Ctx::block` clears it on entry and returns it on exit.
    cur: std::cell::RefCell<BlockOut>,
    /// Liveness at safepoints and calls: present only when checking executable MIR (SP, RFC 0008 8.4).
    sp: Option<&'a super::safepoint::LivePoints>,
    /// #440 case 4 interners of `BufKey::Field`: monomorphized class-instance name -> id; exact (class id, field index, ...)
    /// path -> id; (terminal class id, terminal field index) -> alias class id.
    classes: std::cell::RefCell<BTreeMap<ClassKey, u32>>,
    paths: std::cell::RefCell<BTreeMap<Vec<u32>, u32>>,
    aliases: std::cell::RefCell<BTreeMap<(u32, u32), u32>>,
    /// #573 (PR 2): shared immutable metadata for active bodies (`None` for inactive bodies).
    env_meta: Option<std::rc::Rc<envs::BodyMeta>>,
    /// #573 (PR 2): set once `holder` produces `Key::Of(l)` in this run so `kill` skips scanning otherwise.
    of_made: std::cell::Cell<bool>,
}

/// Statements before each block, so `base[bi] + si` is a unique site id however long a block is.
/// `*x` for a class-value local `x` that is no `Ref`/`ArenaRef` and no buffer (#460); see `Ctx::deref_class_handle_slot`. Free so
/// the liveness pass (`safepoint.rs`) classifies the destination exactly like the lease pass.
pub(super) fn class_handle_slot(body: &Body, tcx: &TyCtx, p: &Place) -> Option<Local> {
    let d = body.local(p.local)?;
    let is_buf = tcx.buf_elem(d.ty).or_else(|| tcx.segbuf_elem(d.ty)).is_some();
    (p.is_deref_only() && !p.is_bare() && !tcx.is_managed_ref(d.ty) && !is_buf && crate::mono::class_instance_name(tcx, tcx.deref_ty(d.ty)).is_some()).then_some(p.local)
}

/// The locals that may name the object `l` names: no alias analysis, so every local of the same type. A closure stored
/// into a field is held by all of them (an alias made before the store included).
pub(super) fn holders_of(body: &Body, l: Local) -> Vec<Local> {
    let Some(ty) = body.local(l).map(|d| d.ty) else { return vec![l] };
    let same = |d: &LocalDecl| d.ty == ty && !matches!(d.kind, LocalKind::Hidden(_));
    let mut out: Vec<Local> = body.locals.iter().enumerate().filter(|(_, d)| same(d)).map(|(i, _)| Local(i as u32)).collect();
    if !out.contains(&l) {
        out.push(l);
    }
    out
}

/// Whether `caps` of the place's base follow a read of the place.
pub(super) fn carries_caps(body: &Body, tcx: &TyCtx, p: &Place) -> bool {
    p.is_bare() || place_ty(body, tcx, p).is_none_or(|t| tcx.is_callable(t))
}

pub(super) fn site_bases(body: &Body) -> Vec<u32> {
    body.blocks.iter().scan(0u32, |n, b| Some(std::mem::replace(n, *n + b.stmts.len() as u32))).collect()
}

#[cfg(test)]
pub(super) fn check(body: &Body, tcx: &TyCtx, sums: &Summaries) -> Result<Found, certify::Uncertified> {
    Ok(run_certified(body, tcx, None, sums, sums.effects.contains_key(&body.name), false, false)?.into_parts().0)
}

pub(super) fn check_typed(body: &Body, tcx: &TyCtx, sums: &Summaries) -> Result<(Found, EnvFound), certify::Uncertified> {
    let (found, env, _) = run_certified(body, tcx, None, sums, sums.effects.contains_key(&body.name), false, false)?.into_typed_parts();
    Ok((found, env))
}

/// [`check`] plus the safepoint condition (RFC 0008 8.4) at every `CollectionSafepoint` and call from one certified run.
/// The caller (`safepoint.rs`) partitions `SP:` messages from the rest.
pub(super) fn check_split(body: &Body, tcx: &TyCtx, live: &super::safepoint::LivePoints, sums: &Summaries) -> Result<(Found, EnvFound), certify::Uncertified> {
    let (found, env, _) = run_certified(body, tcx, Some(live), sums, sums.effects.contains_key(&body.name), false, false)?.into_typed_parts();
    Ok((found, env))
}

/// What a class instance is called where facts about its fields are kept (`Summaries::key`): instances that some flow of the program takes for each
/// other are one (#539). A type of its own, so the name of an instance cannot be used for it.
#[derive(Clone, PartialEq, Eq, PartialOrd, Ord, Debug)]
pub(super) struct ClassKey(String);

/// The class an allocation site makes: the instance, for its layout, and the key of it.
#[derive(Clone)]
struct SiteClass {
    instance: String,
    key: ClassKey,
}

/// For classes that no flow takes for another, whose name is the key.
#[cfg(test)]
impl From<&str> for ClassKey {
    fn from(class: &str) -> ClassKey {
        ClassKey(class.to_string())
    }
}

#[cfg(test)]
impl From<&str> for SiteClass {
    fn from(class: &str) -> SiteClass {
        SiteClass { instance: class.to_string(), key: class.into() }
    }
}

/// #489: canonical identity of a monomorphized class field (class instance, field index).
#[derive(Clone, PartialEq, Eq, PartialOrd, Ord, Debug)]
pub(super) struct FieldId {
    pub(super) class: ClassKey,
    pub(super) index: u32,
}

/// #489: class fields a callee may write directly or transitively.
/// Absent summary = `FieldEffects::Unknown` (fail closed), never empty.
/// `ClosureUnknown` is a verified body whose only unknown effect is a `CallClosure` (still clears `fo`/`fo_old` and poisons
/// every field not independently proven in `Summaries::contained_fields`).
#[derive(Clone, PartialEq, Eq, Debug)]
pub(super) enum FieldEffects {
    Known(BTreeSet<FieldId>),
    ClosureUnknown,
    Unknown,
}

impl FieldEffects {
    pub(super) fn empty() -> FieldEffects {
        FieldEffects::Known(BTreeSet::new())
    }

    pub(super) fn join(&mut self, other: &FieldEffects) {
        match (&mut *self, other) {
            (FieldEffects::Unknown, _) => {}
            (s, FieldEffects::Unknown) => *s = FieldEffects::Unknown,
            (FieldEffects::ClosureUnknown, _) => {}
            (s, FieldEffects::ClosureUnknown) => *s = FieldEffects::ClosureUnknown,
            (FieldEffects::Known(a), FieldEffects::Known(b)) => a.extend(b.iter().cloned()),
        }
    }

    #[cfg(test)]
    pub(super) fn is_empty(&self) -> bool {
        matches!(self, FieldEffects::Known(s) if s.is_empty())
    }

    #[cfg(test)]
    pub(super) fn is_unknown(&self) -> bool {
        matches!(self, FieldEffects::Unknown | FieldEffects::ClosureUnknown)
    }
}

/// #489: independent whole-program containment audit for a single write to a class field.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
enum CallArena {
    Arg(usize),
    ResultSink,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum WriteProof {
    SameArena,
    IfCaller { holder: CallArena, value: CallArena },
    Unproven,
}

#[derive(Clone, Debug, Default)]
struct BlockAudit {
    writes: Vec<(FieldId, WriteProof)>,
    /// `(callee, arg_owners, result_sink_owner)`.
    calls: Vec<(String, Vec<Option<Own>>, Option<Own>)>,
    has_unknown_call: bool,
    has_call_closure: bool,
    has_unclassified_write: bool,
    /// True if any class-value field read in this block lacked a local valid `fo` fact (so `contained_fields` could affect it).
    had_unproven_field_read: bool,
}

#[derive(Clone, Debug, Default)]
struct FieldAudit {
    by_block: BTreeMap<usize, BlockAudit>,
    /// Per `Return` block: whether `body.ret` had proven `owner_fact == Own::Sink` and `owner_instance == Some(false)`.
    ret_sink: BTreeMap<usize, bool>,
}

#[derive(Clone, Default)]
struct RetOut {
    buf: Option<BufResult>,
    refs: Option<BTreeSet<RefTarget>>,
    caps: Option<BTreeSet<RefTarget>>,
    in_sink: bool,
}

#[derive(Default)]
struct BlockOut {
    fx: BufEffects,
    audit: Option<BlockAudit>,
    ret: Option<RetOut>,
    writes: Writes,
    raises: Vec<(Local, addressed::WriteVal)>,
    escapes: BTreeMap<(Local, Own), BlockId>,
    adaptive: BTreeMap<Local, BlockId>,
    env: Option<Box<envs::EnvContract>>,
    /// Typed [`super::verify::VerifyKind::EnvLifetime`] findings drained by `certify::certify` (discarded by `solve`).
    env_errs: Vec<(Option<usize>, String, String)>,
}

/// What a callee's returned `Buf` is, for its callers (#434). Only a buffer the callee allocated itself, never published,
/// consumed or handed to anything else, in the arena of one of its own arguments is `Owned`; everything else is `Unknown`
/// and a call result keeps having no owner. Transitive through acyclic calls (callees are summarised first); recursion is `Unknown`.
#[derive(Clone, Default, Debug)]
pub struct Summaries {
    /// Callee name -> what its returned buffer is for a caller (`BufResult`).
    buf: BTreeMap<String, BufResult>,
    /// #440 case 1: callees whose whole MIR is proven to write no class field of any object (fail closed: absent = unknown).
    field_preserving: BTreeSet<String>,
    /// #489: callee name -> class fields it may write directly or transitively (absent = `FieldEffects::Unknown`).
    field_effects: BTreeMap<String, FieldEffects>,
    /// #489: monomorphized class fields whose containment in their holder's arena is independently proven across the entire
    /// closed program (never circular: does not rely on `derive`).
    contained_fields: BTreeSet<FieldId>,
    /// #489: verified bodies with `abi.result_sink == true` whose every reachable return yields a fresh value whose proven
    /// owner is `Own::Sink` (`ResultSink`). Used to pick `hidden.last()` instead of conflating with `caller_parent`.
    ret_in_sink: BTreeSet<String>,
    /// #426.1a: callee name -> where its `Ref` result may come from (an argument, or `FreshFree`). Empty = the
    /// result is `None` on every reachable return. Absent = unknown (fail closed).
    ref_results: BTreeMap<String, BTreeSet<RefTarget>>,
    /// #482 (A): callee name -> where its returned callable's captured `Ref` targets may come from (an argument, or
    /// `FreshFree`). Empty = captures no scoped `Ref`. Absent = unknown (fail closed).
    cap_results: BTreeMap<String, BTreeSet<RefTarget>>,
    /// #467: the owner requirements and buffer effects of a verified, exported body (`BufEffects`). An absent body is *unknown*,
    /// which is not an empty contract: its calls get the conservative treatment and its requirements stay local errors.
    effects: BTreeMap<String, BufEffects>,
    /// #530: `BufEffects::adapts` of each verified body. Absent = any arena of the caller.
    adapts: Contracts,
    /// #530: no closure body of the program adapts, and none can write a handle its creator holds: no `CallClosure` adapts.
    closures_keep: bool,
    /// #530: the bodies that make no closure with an `ArenaRef` in it, themselves or in what they call. Read off the statements, so it is no premise.
    captures_refs_only: BTreeSet<String>,
    /// #539: the shared name of every class instance that some flow of the program takes for another one (`verify::views`).
    views: BTreeMap<String, String>,
    /// #530: the parameter types and the return type of each uniquely named body (`verify::check_flows`).
    sigs: BTreeMap<String, (Vec<TyId>, TyId)>,
    /// #558: per-capture modes of each lifted closure body (`INV-2.1`, checked by `verify.rs`).
    env_modes: BTreeMap<String, Vec<crate::hir::CaptureMode>>,
    /// #558: whether each capture parameter of a lifted closure body is never written/borrowed `&rw` in that body.
    read_only_captures: BTreeMap<String, Vec<bool>>,
    /// #533: verified writes by address for each closure body (absent = `Unknown` for every capture).
    /// Never read during Phase B; passed separately from `effect_only` so rollback drops it completely.
    closure_writes: BTreeMap<String, Writes>,
    /// #573 (PR 2): closure environment lifetime contracts and shared per-body metadata.
    envs: envs::Cell,
}

impl Summaries {
    /// Per-capture modes recorded for lifted closure `function` (`INV-2.1`, `#558`).
    pub fn env_modes(&self, function: &str) -> Option<&[crate::hir::CaptureMode]> {
        self.env_modes.get(function).map(Vec::as_slice)
    }

    /// Whether capture `i` of lifted closure `function` is never written, mutably borrowed, or passed `ByAddress`.
    pub fn capture_read_only(&self, function: &str, i: usize) -> Option<bool> {
        self.read_only_captures.get(function).and_then(|v| v.get(i).copied())
    }
}

/// Single-pass `O(L + S + C + E)` classifier for the capture parameters of a lifted closure body (#558),
/// where `L = body.locals.len()` (initializing `cap_of` and scanning leading `Arg` locals), `S` = statements +
/// terminators, `C = body.env_modes.len()`, and `E` = operands of nested closures.
///
/// Tracks binding/handle immutability (not deep immutability of object contents): a capture `i` stays
/// `true` only if its local slot is never overwritten, moved/consumed, mutably borrowed (`&rw`),
/// passed `ByAddress` to a nested closure, or mutated through a mutating buffer intrinsic or `&rw`
/// reborrow. Only the leading `body.env_modes.len()` `Arg` locals are classified; ordinary parameters
/// are never added to `cap_of` or inspected as captures. Absent entries remain fail-closed (`false`).
#[cfg_attr(test, allow(dead_code))]
pub(super) fn read_only_captures(body: &Body, tcx: &TyCtx) -> Vec<bool> {
    let capture_count = body.env_modes.len();
    if capture_count == 0 {
        return Vec::new();
    }
    count!(capture_ro_bodies, 1);
    count!(capture_ro_captures, capture_count);
    count!(capture_ro_index_init, body.locals.len());
    // Build `Local -> capture index` directly from `body.locals` (no brittle `Local(i + 1)` assumption).
    let mut cap_of: Vec<Option<usize>> = vec![None; body.locals.len()];
    for (idx, (local_i, _)) in body
        .locals
        .iter()
        .enumerate()
        .filter(|(_, l)| l.kind == LocalKind::Arg)
        .take(capture_count)
        .enumerate()
    {
        cap_of[local_i] = Some(idx);
    }
    let mut ro = vec![true; capture_count];
    let mut mark = |l: Local| {
        count!(capture_ro_ops, 1);
        if let Some(Some(i)) = cap_of.get(l.0 as usize) {
            ro[*i] = false;
        }
    };
    // A call may write through a `&rw` it is lent.
    let lent = |op: &Operand| match op {
        Operand::Reborrow(p) => place_ty(body, tcx, p).is_some_and(|t| tcx.is_rw_ref(t)).then_some(p.local),
        Operand::Copy(_) | Operand::Move(_) | Operand::Const(_) => None,
    };
    // What an instruction writes, takes out, releases, lends or puts the address of; a slot of a buffer counts for its buffer.
    let mut written = |e: Event<'_>| match e {
        Event::Write { to, from, kind } => {
            match to {
                Slot::Place(p) => mark(p.local),
                Slot::Local(l) => mark(l),
                Slot::Cell(c) => c.buf.place().into_iter().for_each(|p| mark(p.local)),
                Slot::Env(_) | Slot::Contents(_) => {}
            }
            if let (WriteKind::Borrow { rw: true }, Some(Src::Place(src))) = (kind, from) {
                mark(src.local);
            }
        }
        Event::Consume { from: Src::Cell(c), .. } => c.buf.place().into_iter().for_each(|p| mark(p.local)),
        Event::Consume { from, .. } => from.place().into_iter().for_each(|p| mark(p.local)),
        Event::Read { from: Src::Cell(Cell { buf, at: At::Lend(_) }), .. } => buf.place().into_iter().for_each(|p| mark(p.local)),
        Event::Expose { capture, .. } => capture.place().into_iter().for_each(|p| mark(p.local)),
        Event::Arena(ArenaEvent::Dynamic(l) | ArenaEvent::Again { dst: l, .. }) => mark(l),
        Event::Observe(ObserveEvent::Take(l)) => mark(l),
        Event::Lease(LeaseOp::Unlink { of: Of::Emptied(Slot::Cell(c)), .. }, _) => c.buf.place().into_iter().for_each(|p| mark(p.local)),
        Event::Lease(LeaseOp::Unlink { of: Of::Value(v), by: By::Drop }, _) => v.place().into_iter().for_each(|p| mark(p.local)),
        Event::Invoke { callee, args, dest, .. } => {
            mark(dest.local);
            let called = match callee {
                Callee::Value(op) => Some(op),
                Callee::Named(_) => None,
            };
            args.iter().chain(called).filter_map(lent).for_each(&mut mark);
        }
        Event::Read { .. }
        | Event::Arena(ArenaEvent::Name(_) | ArenaEvent::Enter(_) | ArenaEvent::End(_) | ArenaEvent::Root(_))
        | Event::Observe(ObserveEvent::Register(_) | ObserveEvent::Release(_))
        | Event::Lease(..)
        | Event::Nothing(_) => {}
    };
    for block in &body.blocks {
        for stmt in &block.stmts {
            count!(capture_ro_stmts, 1);
            stmt.kind.events(&mut written);
        }
        if let Some(term) = &block.term {
            count!(capture_ro_stmts, 1);
            term.kind.events(&mut written);
            for i in 0..term.kind.edge_count() {
                term.kind.edge_events(i, &mut written);
            }
        }
    }
    ro
}

/// #530 / #533: a closure that captures an object by address may replace it; a reference capture counts only if the
/// closure also writes a class field (its own writes are tracked by `addressed.rs`).
fn captures_handle_by_address(body: &Body, tcx: &TyCtx, sums: &Summaries, r: &Rvalue) -> bool {
    let Rvalue::Closure { function, modes, captures, .. } = r else { return false };
    let writes_no_field = matches!(sums.field_effects_ref(function), Some(FieldEffects::Known(fs)) if fs.is_empty());
    let handle = |c: &Operand| c.place().is_none_or(|p| place_ty(body, tcx, p).is_none_or(|t| (tcx.is_managed_ref(t) && !writes_no_field) || tcx.holds_object(t)));
    modes.iter().zip(captures).any(|(m, c)| *m == crate::hir::CaptureMode::ByAddress && handle(c))
}

/// #530: a buffer has no layout to look into, so any may hold one.
fn may_hold_arena_ref(body: &Body, tcx: &TyCtx, ty: TyId) -> bool {
    may_hold(body, tcx, ty, |c, t| c.is_arena_ref(t) || c.any_buf_elem(t).is_some())
}

/// #530 / #558: whether capture `i` stays what it was: never `ByAddress`, and either `ByValue` or proven never written in the closure body.
#[cfg_attr(test, allow(dead_code))]
pub(super) fn capture_fixed(mode: crate::hir::CaptureMode, read_only: bool) -> bool {
    mode != crate::hir::CaptureMode::ByAddress && (mode == crate::hir::CaptureMode::ByValue || read_only)
}

/// #530: a closure that captures an `ArenaRef`, alone or in an object, may write another one there without making a `Ref`; an `Fn` closure
/// not the variable itself, but others may know the object. The body of a closure that is called may make one too, and which body that is, is not known.
#[cfg_attr(test, allow(dead_code))]
pub(super) fn may_capture_arena_ref(body: &Body, tcx: &TyCtx, read_only: &BTreeMap<String, Vec<bool>>) -> bool {
    let ty = |p: &Place| place_ty(body, tcx, p);
    let holds = |fixed: bool, c: &Operand| c.place().is_some_and(|p| ty(p).is_none_or(|t| !(fixed && tcx.is_managed_ref(t)) && may_hold_arena_ref(body, tcx, t)));
    body.blocks.iter().any(|b| {
        matches!(b.term.as_ref().map(|t| &t.kind), Some(TermKind::CallClosure { .. }))
            || b.stmts.iter().any(|s| matches!(&s.kind, StmtKind::Assign(_, Rvalue::Closure { function, captures, modes, .. }) if captures.iter().enumerate().any(|(i, c)| {
                let mode = modes.get(i).copied().unwrap_or(crate::hir::CaptureMode::InPlace);
                let ro = read_only.get(function).and_then(|v| v.get(i)).copied().unwrap_or(false);
                holds(capture_fixed(mode, ro), c)
            })))
    })
}

/// Named `Call` callees (`CallClosure` is unknown, not a graph edge).
fn calls_in_body(body: &Body) -> Vec<&str> {
    body.blocks
        .iter()
        .filter_map(|b| b.term.as_ref())
        .filter_map(|t| match &t.kind {
            TermKind::Call { callee, .. } => Some(callee.as_str()),
            _ => None,
        })
        .collect()
}

/// SCCs of the unique-name call graph, callees before callers. Iterative (explicit stacks): call chains are as deep as
/// the program, the compiler's own stack is not.
fn callee_first_sccs(unique: &BTreeMap<&str, &Body>) -> Vec<Vec<String>> {
    let names: Vec<&str> = unique.keys().copied().collect();
    let index: BTreeMap<&str, usize> = names.iter().enumerate().map(|(i, n)| (*n, i)).collect();
    let mut adj = vec![Vec::new(); names.len()];
    let mut radj = vec![Vec::new(); names.len()];
    for (i, n) in names.iter().enumerate() {
        for c in calls_in_body(unique[n]) {
            if let Some(&j) = index.get(c) {
                adj[i].push(j);
                radj[j].push(i);
            }
        }
    }
    // Kosaraju, pass 1: DFS finish order on the call edges.
    let mut seen = vec![false; names.len()];
    let mut finish = Vec::with_capacity(names.len());
    for root in 0..names.len() {
        if seen[root] {
            continue;
        }
        seen[root] = true;
        let mut stack = vec![(root, 0usize)];
        while let Some(&mut (n, ref mut next)) = stack.last_mut() {
            if let Some(&m) = adj[n].get(*next) {
                *next += 1;
                if !seen[m] {
                    seen[m] = true;
                    stack.push((m, 0));
                }
            } else {
                finish.push(n);
                stack.pop();
            }
        }
    }
    // Pass 2: DFS on the reversed edges in reverse finish order; each tree is one SCC. Components come out callers
    // first (sources of the condensation), so they are reversed at the end.
    let mut done = vec![false; names.len()];
    let mut comps = Vec::new();
    for &root in finish.iter().rev() {
        if done[root] {
            continue;
        }
        done[root] = true;
        let (mut comp, mut stack) = (Vec::new(), vec![root]);
        while let Some(n) = stack.pop() {
            comp.push(names[n].to_string());
            for &m in &radj[n] {
                if !done[m] {
                    done[m] = true;
                    stack.push(m);
                }
            }
        }
        comps.push(comp);
    }
    comps.reverse();
    comps
}

/// Phase B audits and premises kept only until `verify_with_contracts` checks `contained_fields`.
#[derive(Clone, Debug)]
pub(in crate::mir) struct ContainedEvidence {
    audits: BTreeMap<String, BTreeMap<usize, BlockAudit>>,
    field_effects: BTreeMap<String, FieldEffects>,
    adapts: BTreeMap<String, BTreeSet<Option<usize>>>,
    field_preserving: BTreeSet<String>,
    ret_in_sink: BTreeSet<String>,
}

fn is_ret_in_sink(body: &Body, has_ret: bool, all_in_sink: bool) -> bool {
    body.abi.result_sink && has_ret && all_in_sink
}

fn is_exportable(rets: &BTreeMap<usize, Option<BufResult>>, refs: &BTreeMap<usize, Option<BTreeSet<RefTarget>>>, is_closure: bool) -> bool {
    !rets.is_empty() && !refs.is_empty() && !is_closure
}

fn captures_refs_only_ok(body: &Body, tcx: &TyCtx, sums: &Summaries) -> bool {
    !may_capture_arena_ref(body, tcx, &sums.read_only_captures) && calls_in_body(body).iter().all(|c| sums.captures_refs_only.contains(*c))
}

fn has_by_address_capture(body: &Body, tcx: &TyCtx, sums: &Summaries) -> bool {
    body.blocks.iter().flat_map(|k| &k.stmts).any(|s| matches!(&s.kind, StmtKind::Assign(_, r) if captures_handle_by_address(body, tcx, sums, r)))
}

type FoldedOuts = (
    BTreeMap<usize, Option<BufResult>>,
    BTreeMap<usize, Option<BTreeSet<RefTarget>>>,
    BTreeMap<usize, Option<BTreeSet<RefTarget>>>,
    BufEffects,
    bool,
    Writes,
    Option<FieldAudit>,
);

fn fold_outs(outs: BTreeMap<usize, BlockOut>, mut audit: Option<FieldAudit>) -> FoldedOuts {
    let (mut rets, mut refs, mut caps, mut fx, mut all_in_sink, mut writes) = (BTreeMap::new(), BTreeMap::new(), BTreeMap::new(), BufEffects::default(), true, Writes::new());
    for (bi, out) in outs {
        fx.join(&out.fx);
        calls::merge_writes(&mut writes, &out.writes);
        if let Some(r) = out.ret {
            rets.insert(bi, r.buf);
            refs.insert(bi, r.refs);
            caps.insert(bi, r.caps);
            all_in_sink &= r.in_sink;
            if let Some(a) = &mut audit {
                a.ret_sink.insert(bi, r.in_sink);
            }
        }
        if let (Some(a), Some(ba)) = (&mut audit, out.audit) {
            a.by_block.insert(bi, ba);
        }
    }
    (rets, refs, caps, fx, all_in_sink, writes, audit)
}

fn program_index<'a>(bodies: &[&'a Body]) -> (BTreeMap<&'a str, &'a Body>, BTreeSet<&'a str>, bool) {
    let mut counts: BTreeMap<&str, usize> = BTreeMap::new();
    for b in bodies {
        *counts.entry(b.name.as_str()).or_default() += 1;
    }
    let unique: BTreeMap<&str, &Body> = bodies.iter().filter(|b| counts[b.name.as_str()] == 1).map(|b| (b.name.as_str(), *b)).collect();
    // A body a closure value names is called by `CallClosure`, which no call edge checks: it exports no contract.
    let closure_bodies = closure_body_names(bodies.iter().copied());
    let all_names_unique = bodies.len() == unique.len() && closure_bodies.iter().all(|c| unique.contains_key(c));
    (unique, closure_bodies, all_names_unique)
}

pub(super) fn closure_body_names<'a>(bodies: impl IntoIterator<Item = &'a Body>) -> BTreeSet<&'a str> {
    bodies.into_iter().flat_map(|b| b.blocks.iter().flat_map(|bl| bl.stmts.iter())).filter_map(|s| if let StmtKind::Assign(_, Rvalue::Closure { function, .. }) = &s.kind { Some(function.as_str()) } else { None }).collect()
}

fn sig_of(b: &Body) -> Option<(Vec<TyId>, TyId)> {
    Some((b.locals.iter().filter(|l| l.kind == LocalKind::Arg).map(|l| l.ty).collect(), b.local(b.ret)?.ty))
}

pub(super) fn check_body_and_c5(
    body: &Body,
    tcx: &TyCtx,
    live: &super::safepoint::LivePoints,
    sums: &Summaries,
    is_closure: bool,
) -> Result<(Found, EnvFound, Option<certify::Uncertified>), certify::Uncertified> {
    let (found, env, outs) = run_certified(body, tcx, Some(live), sums, sums.effects.contains_key(&body.name), false, true)?.into_typed_parts();
    let c5 = certify::check_body_c5(body, tcx, sums, is_closure, outs);
    Ok((found, env, c5))
}

pub(super) use certify::{check_program_c5, Uncertified};
#[cfg(test)]
pub(super) fn c2_fault_guard() -> impl Drop {
    certify::fault_guard(certify::SolverFault { skip_join: true, ..Default::default() })
}

#[cfg(test)]
impl Summaries {
    pub(super) fn forge_ret_in_sink(&mut self, name: &str) {
        self.ret_in_sink.insert(name.into());
    }
}

impl Summaries {
    pub fn of<'a>(bodies: impl IntoIterator<Item = &'a Body>, tcx: &TyCtx) -> Summaries {
        Self::of_checked(bodies, tcx).unwrap_or_else(|(name, u)| panic!("internal error: invalid MIR for `{name}`: {u}")).0
    }

    pub(super) fn of_checked<'a>(bodies: impl IntoIterator<Item = &'a Body>, tcx: &TyCtx) -> Result<(Summaries, Option<ContainedEvidence>), (String, certify::Uncertified)> {
        let bodies: Vec<&Body> = bodies.into_iter().collect();
        let (unique, closure_bodies, all_names_unique) = program_index(&bodies);
        let mut audits: BTreeMap<String, BTreeMap<usize, BlockAudit>> = BTreeMap::new();
        let sccs = callee_first_sccs(&unique);
        // Phase A (#489): compute transitive `field_effects` once (callee-first, syntax + transitive effects only).
        let sigs = unique.iter().filter_map(|(n, b)| Some((n.to_string(), sig_of(b)?))).collect();
        let mut effect_only = Summaries { sigs, ..Summaries::default() };
        count!(summaries_bodies, bodies.len());
        effect_only.env_modes = closure_bodies
            .iter()
            .filter_map(|&name| {
                let modes = unique.get(name)?.env_modes.clone();
                count!(summaries_env_modes, modes.len());
                Some((name.to_string(), modes))
            })
            .collect();
        effect_only.read_only_captures = closure_bodies
            .iter()
            .filter_map(|&name| {
                let cb = unique.get(name)?;
                Some((name.to_string(), read_only_captures(cb, tcx)))
            })
            .collect();
        effect_only.views = super::verify::views(&bodies, tcx, &effect_only);
        // Check `field_effects` helper on `effect_only` without cloning for production callers.
        for scc in &sccs {
            effect_only.captures_refs_only.extend(scc.iter().cloned());
            if scc.iter().any(|m| !captures_refs_only_ok(unique[m.as_str()], tcx, &effect_only)) {
                for m in scc {
                    effect_only.captures_refs_only.remove(m);
                }
            }
            let name = scc[0].as_str();
            if scc.len() != 1 || calls_in_body(unique[name]).contains(&name) {
                let scc_fx = scc_field_effects(scc, &unique, tcx, &effect_only);
                if !matches!(scc_fx, FieldEffects::Unknown) {
                    for m in scc {
                        effect_only.field_effects.insert(m.clone(), scc_fx.clone());
                    }
                }
                continue;
            }
            let body = unique[name];
            let fx_fields = body_field_effects(body, tcx, &effect_only, true);
            effect_only.field_effects.insert(name.to_string(), fx_fields);
        }
        // Phase B (#489): single callee-first `run_with_audit` pass with `contained_fields` empty (non-circular, fail-closed).
        // Populates `effect_only.ret_in_sink` and `effect_only.field_preserving` only for verified non-recursive bodies that do
        // not carry unexportable deferred buffer requirements. Closures never defer requirements (they cannot export them).
        let mut phase_b: BTreeMap<String, (Run, bool)> = BTreeMap::new();
        let mut contained_fields = BTreeSet::new();
        let mut ret_in_sink = BTreeSet::new();
        let mut closure_writes: BTreeMap<String, Writes> = BTreeMap::new();
        let scc_order = envs::order(&sccs, &unique, &closure_bodies);
        let mut active_bodies: Vec<&Body> = Vec::new();
        let (mut rc_memo, mut rc_classes): (std::collections::HashMap<TyId, bool>, Option<std::rc::Rc<std::collections::HashMap<String, Vec<TyId>>>>) = (std::collections::HashMap::new(), None);
        if all_names_unique {
            for &si in &scc_order {
                for m in &sccs[si] {
                    let b = unique[m.as_str()];
                    if rc_classes.as_ref().is_none_or(|c| !std::rc::Rc::ptr_eq(c, &b.classes)) {
                        rc_memo.clear();
                        rc_classes = Some(b.classes.clone());
                    }
                    if envs::active_memo(b, tcx, &mut rc_memo) {
                        active_bodies.push(b);
                    }
                }
            }
        }
        *effect_only.envs.borrow_mut() = envs::Tab::new(
            effect_only.env_modes.iter().filter_map(|(n, m)| Some((n.as_str(), m.len(), effect_only.sigs.get(n)?))),
            &active_bodies,
            &closure_bodies,
            &unique,
            all_names_unique,
            tcx,
        )?;
        if all_names_unique {
            #[cfg(test)]
            let _phase = certify::phase_guard(certify::Phase::PhaseB);
            for scc in scc_order.iter().map(|&i| &sccs[i]) {
                let is_rec = scc.len() != 1 || calls_in_body(unique[scc[0].as_str()]).contains(&scc[0].as_str());
                let mut runs = Vec::new();
                // #530: a recursive component is first analysed as if no member adapted. The first operation to break that premise would
                // show in the analysis of the member it is in; if one does, they are all analysed again without the premise.
                for premise in if is_rec { [true, false].as_slice() } else { [false].as_slice() } {
                    count!(members, scc.len());
                    if *premise {
                        for m in scc {
                            effect_only.adapts.insert(m, BTreeSet::new());
                        }
                    }
                    runs = scc
                        .iter()
                        .map(|m| run_with_audit(unique[m.as_str()], tcx, None, &effect_only, !is_rec && !closure_bodies.contains(m.as_str()), true).map_err(|u| (m.clone(), u)))
                        .collect::<Result<Vec<_>, _>>()?;
                    if !*premise || runs.iter().all(|r| r.0.is_empty() && r.4.adapts.is_empty()) {
                        break;
                    }
                    count!(reruns, 1);
                    for m in scc {
                        effect_only.adapts.remove(m);
                    }
                }
                for (m, (found, rets, refs, caps, fx, writes, audit)) in scc.iter().zip(runs) {
                    let body = unique[m.as_str()];
                    let is_closure = closure_bodies.contains(m.as_str());
                    if found.is_empty() && !is_rec {
                        effect_only.adapts.insert(m, fx.adapts.clone());
                        if is_closure && fx.requires.is_empty() {
                            closure_writes.insert(m.clone(), writes.clone());
                        }
                    }
                    let mut had_unproven = false;
                    let can_publish = found.is_empty() && !is_rec && (fx.requires.is_empty() || is_exportable(&rets, &refs, is_closure));
                    if let Some(a) = audit {
                        if can_publish {
                            if body_preserves_field_owners(body, &effect_only) {
                                effect_only.field_preserving.insert(m.clone());
                            }
                            if is_ret_in_sink(body, !a.ret_sink.is_empty(), a.ret_sink.values().all(|&ok| ok)) {
                                effect_only.ret_in_sink.insert(m.clone());
                            }
                        }
                        had_unproven = a.by_block.values().any(|ba| ba.had_unproven_field_read);
                        audits.insert(m.clone(), a.by_block);
                    }
                    phase_b.insert(m.clone(), ((found, rets, refs, caps, fx, writes), had_unproven));
                }
            }
            envs::settle(&active_bodies, tcx, &effect_only, Some(&mut phase_b))?;
            ret_in_sink = effect_only.ret_in_sink.clone();
            contained_fields = compute_contained_fields(&audits, &unique, &closure_bodies);
            effect_only.closures_keep = closure_bodies.iter().all(|c| effect_only.adapts.get(*c).is_some_and(BTreeSet::is_empty)) && !unique.values().any(|b| has_by_address_capture(b, tcx, &effect_only));
        }
        // Phase C: transactional export of all summaries. If ANY body fails verification while any premise
        // (`contained_fields`, `ret_in_sink`, `closure_writes`, or `closures_keep`) was active, discard the entire
        // Phase C result and rebuild cleanly without any of them. Certificate errors always propagate.
        #[cfg(test)]
        let _phase = certify::phase_guard(certify::Phase::PhaseC);
        let (sums, all_verified) = build_final_summaries(&sccs, &unique, &closure_bodies, tcx, &effect_only, &contained_fields, &ret_in_sink, &closure_writes, Some(&phase_b))?;
        if all_names_unique {
            envs::settle(&active_bodies, tcx, &sums, None)?;
        }
        envs::close(&sums);
        let premises = !contained_fields.is_empty() || !ret_in_sink.is_empty() || !closure_writes.is_empty() || effect_only.closures_keep;
        if !all_verified && premises {
            #[cfg(test)]
            certify::note_rollback();
            #[cfg(test)]
            let _rollback = certify::phase_guard(certify::Phase::PhaseCRollback);
            let empty_fields = BTreeSet::new();
            let empty_sink = BTreeSet::new();
            let empty_writes = BTreeMap::new();
            *effect_only.envs.borrow_mut() = sums.envs.borrow().reset();
            let sums = build_final_summaries(&sccs, &unique, &closure_bodies, tcx, &effect_only, &empty_fields, &empty_sink, &empty_writes, None)?.0;
            if all_names_unique {
                envs::settle(&active_bodies, tcx, &sums, None)?;
            }
            envs::close(&sums);
            return Ok((sums, None));
        }
        let evidence = (!contained_fields.is_empty()).then(|| ContainedEvidence {
            audits,
            field_effects: effect_only.field_effects,
            adapts: effect_only.adapts.into_entries(),
            field_preserving: effect_only.field_preserving,
            ret_in_sink,
        });
        Ok((sums, evidence))
    }

    /// Whether `callee`'s summary proves it writes no class field (#440 case 1); unknown callees do not.
    pub fn preserves_field_owners(&self, callee: &str) -> bool {
        self.field_preserving.contains(callee)
    }

    /// #530: the parameter types and the return type of `callee`.
    pub(super) fn sig(&self, callee: &str) -> Option<&(Vec<TyId>, TyId)> {
        self.sigs.get(callee)
    }

    /// #489: borrowed class-field effects of `callee` (`None` = absent = `FieldEffects::Unknown`).
    fn field_effects_ref(&self, callee: &str) -> Option<&FieldEffects> {
        self.field_effects.get(callee)
    }

    /// #489: class fields `callee` may write directly or transitively (absent = `FieldEffects::Unknown`).
    #[cfg(test)]
    pub(super) fn field_effects(&self, callee: &str) -> FieldEffects {
        self.field_effects.get(callee).cloned().unwrap_or(FieldEffects::Unknown)
    }

    /// The class of an instance, for facts about its fields.
    fn key(&self, instance: &str) -> ClassKey {
        ClassKey(self.views.get(instance).map_or(instance, String::as_str).to_string())
    }

    /// #489: whether a monomorphized class field is independently proven contained in its holder's arena across the closed program.
    pub(super) fn field_is_contained(&self, field: &FieldId) -> bool {
        self.contained_fields.contains(field)
    }
}

/// Phase C of `Summaries::of`: verifies every body in deterministic callee-first SCC order with the given `contained_fields`
/// and `ret_in_sink`, reusing Phase B results only when provably identical (no unproven field read, no call to a callee with an
/// exported `buf`/`ref_results`/`effects`/`field_preserving` summary, and `found` empty).
#[allow(clippy::too_many_arguments)]
fn build_final_summaries(
    sccs: &[Vec<String>],
    unique: &BTreeMap<&str, &Body>,
    closure_bodies: &BTreeSet<&str>,
    tcx: &TyCtx,
    effect_only: &Summaries,
    contained_fields: &BTreeSet<FieldId>,
    ret_in_sink: &BTreeSet<String>,
    closure_writes: &BTreeMap<String, Writes>,
    phase_b: Option<&BTreeMap<String, (Run, bool)>>,
) -> Result<(Summaries, bool), (String, certify::Uncertified)> {
    let mut sums = Summaries {
        contained_fields: contained_fields.clone(),
        ret_in_sink: ret_in_sink.clone(),
        closure_writes: closure_writes.clone(),
        // Without Phase B its other premises were dropped, and this one with them.
        closures_keep: effect_only.closures_keep && phase_b.is_some(),
        captures_refs_only: effect_only.captures_refs_only.clone(),
        env_modes: effect_only.env_modes.clone(),
        read_only_captures: effect_only.read_only_captures.clone(),
        views: effect_only.views.clone(),
        sigs: effect_only.sigs.clone(),
        envs: std::cell::RefCell::new(effect_only.envs.take()),
        ..Summaries::default()
    };
    let mut all_verified = true;
    let writes_ok = |sums: &Summaries, name: &str, writes: &Writes| sums.closure_writes.get(name).is_none_or(|exp| calls::covers(exp, writes));
    let can_reuse = |body: &Body, calls: &[&str], cur_sums: &Summaries, ((found, _, _, _, fx, _), had_unproven): &(Run, bool)| -> bool {
        let calls_closure = || body.blocks.iter().any(|b| matches!(b.term.as_ref().map(|t| &t.kind), Some(TermKind::CallClosure { .. })));
        found.is_empty()
            && !had_unproven
            // #533: Phase B never saw `closure_writes`, so any body creating a writer must run again in Phase C.
            && !addressed::makes_a_writer(body, tcx, cur_sums)
            // #530: what the body adapts may be known better now, if a callee has another contract or it calls a closure, which Phase B always took
            // for one that adapts. No contract is better than an empty one.
            && (fx.adapts.is_empty() || !calls_closure() && calls.iter().all(|c| cur_sums.adapts.get(c) == effect_only.adapts.get(c)))
            && calls.iter().all(|c| {
                !cur_sums.buf.contains_key(*c)
                    && !cur_sums.ref_results.contains_key(*c)
                    && !cur_sums.cap_results.contains_key(*c)
                    && !cur_sums.effects.contains_key(*c)
                    && cur_sums.field_preserving.contains(*c) == effect_only.field_preserving.contains(*c)
                    && cur_sums.ret_in_sink.contains(*c) == effect_only.ret_in_sink.contains(*c)
                    && cur_sums.field_effects_ref(c) == effect_only.field_effects_ref(c)
            })
    };
    for scc in sccs {
        let name = scc[0].as_str();
        let first_calls = calls_in_body(unique[name]);
        if scc.len() != 1 || first_calls.contains(&name) {
            // Recompute the SCC's field effects against final `sums` (not Phase A `effect_only`), so if any external callee
            // lost its summary in Phase C, the SCC widens conservatively to `Unknown` (PR #490 thread PRRT_kwDOUjWs-c7GifrO).
            let scc_fx = scc_field_effects(scc, unique, tcx, &sums);
            if !matches!(scc_fx, FieldEffects::Unknown) {
                for m in scc {
                    sums.field_effects.insert(m.clone(), scc_fx.clone());
                }
            }
            let reuse = |m: &String, sums: &Summaries| {
                let m_calls = if m == name { first_calls.clone() } else { calls_in_body(unique[m.as_str()]) };
                phase_b.and_then(|pb| pb.get(m)).filter(|run| can_reuse(unique[m.as_str()], &m_calls, sums, run))
            };
            // Whether every member verifies, and whether none adapts (#530), under the same premise as in Phase B.
            let verify_scc = |sums: &Summaries| -> Result<(bool, bool), (String, certify::Uncertified)> {
                count!(members, scc.len());
                let mut keeps = true;
                for m in scc {
                    let (found, none, ok_writes) = match reuse(m, sums) {
                        Some(run) => (Found::new(), run.0 .4.adapts.is_empty(), writes_ok(sums, m, &run.0 .5)),
                        None => {
                            let run = run_with(unique[m.as_str()], tcx, None, sums, false).map_err(|u| (m.clone(), u))?;
                            (run.0, run.4.adapts.is_empty(), writes_ok(sums, m, &run.5))
                        }
                    };
                    if !found.is_empty() || !ok_writes {
                        return Ok((false, false));
                    }
                    keeps &= none;
                }
                Ok((true, keeps))
            };
            // Phase B dropped the premise and nothing it did not know has come up: its result stands.
            let dropped = scc.iter().all(|m| {
                effect_only.adapts.get(m).is_none()
                    && reuse(m, &sums).is_some_and(|r| writes_ok(&sums, m, &r.0 .5))
            });
            let (mut ok, keeps) = if dropped {
                (true, true)
            } else {
                for m in scc {
                    sums.adapts.insert(m, BTreeSet::new());
                }
                verify_scc(&sums)?
            };
            if !keeps {
                count!(reruns, 1);
                for m in scc {
                    sums.adapts.remove(m);
                }
                ok = ok && verify_scc(&sums)?.0;
            }
            if !ok {
                for m in scc {
                    sums.field_effects.remove(m);
                }
                all_verified = false;
            }
            continue; // recursion exports no buf/ref/effects/field_preserving contract
        }
        let body = unique[name];
        if body_preserves_field_owners(body, &sums) {
            sums.field_preserving.insert(name.to_string());
        }
        let fx_fields = match effect_only.field_effects_ref(name) {
            Some(fx) if first_calls.iter().all(|c| sums.field_effects_ref(c) == effect_only.field_effects_ref(c)) => fx.clone(),
            _ => body_field_effects(body, tcx, &sums, true),
        };
        sums.field_effects.insert(name.to_string(), fx_fields);
        let is_closure = closure_bodies.contains(name);
        let (found, rets, refs, caps, fx, writes) = match phase_b.and_then(|pb| pb.get(name)) {
            Some(run) if can_reuse(body, &first_calls, &sums, run) => run.0.clone(),
            _ => run_with(body, tcx, None, &sums, !is_closure).map_err(|u| (name.to_string(), u))?,
        };
        let exportable = is_exportable(&rets, &refs, is_closure);
        let writes_uncovered = is_closure && !writes_ok(&sums, name, &writes);
        if !found.is_empty() || writes_uncovered || (!exportable && !fx.requires.is_empty()) {
            // Re-verify non-exportable bodies with deferral disabled before accepting whole-program premises
            // (PR #490 thread PRRT_kwDOUjWs-c7GifrL).
            let failed = !found.is_empty()
                || writes_uncovered
                || {
                    let rerun = run_with(body, tcx, None, &sums, false).map_err(|u| (name.to_string(), u))?;
                    !rerun.0.is_empty() || (is_closure && !writes_ok(&sums, name, &rerun.5))
                };
            if failed {
                sums.field_effects.remove(name);
                sums.field_preserving.remove(name);
                all_verified = false;
            }
            continue;
        }
        sums.adapts.insert(name, fx.adapts.clone());
        if let Some(r) = buf_result(body, tcx, &sums, &rets) {
            sums.buf.insert(name.to_string(), r);
        }
        if let Some(set) = ref_result(body, tcx, &refs) {
            sums.ref_results.insert(name.to_string(), set);
        }
        if let Some(set) = cap_result(body, tcx, &caps) {
            sums.cap_results.insert(name.to_string(), set);
        }
        if exportable {
            sums.effects.insert(name.to_string(), fx);
        }
    }
    Ok((sums, all_verified))
}

/// #489: canonical field identity for a single-step class-field projection (`x.f` or `(*x).f`).
/// Anything else (bare, nested, index, variant, unknown class) returns `None`.
fn class_field_id(body: &Body, tcx: &TyCtx, sums: &Summaries, p: &Place) -> Option<FieldId> {
    let ([Proj::Field(i)] | [Proj::Deref, Proj::Field(i)]) = p.proj.as_slice() else { return None };
    let class = crate::mono::class_instance_name(tcx, tcx.deref_ty(body.local(p.local)?.ty))?;
    Some(FieldId { class: sums.key(&class), index: *i })
}

/// #489: true for single-step non-class slots (enum variant payload, nullable payload, array element) with a known type.
/// Such writes cannot modify any class-object field.
fn is_non_class_slot(body: &Body, tcx: &TyCtx, p: &Place) -> bool {
    matches!(
        p.proj.as_slice(),
        [Proj::Variant(_)]
            | [Proj::Deref, Proj::Variant(_)]
            | [Proj::Variant(_), Proj::Field(_)]
            | [Proj::Deref, Proj::Variant(_), Proj::Field(_)]
            | [Proj::Some]
            | [Proj::Deref, Proj::Some]
            | [Proj::Index(_)]
            | [Proj::Deref, Proj::Index(_)]
    ) && place_ty(body, tcx, p).is_some()
}

/// #489: class-field write effect of touching place `p` (bare or typed non-class slot = empty, single class field = singleton,
/// anything else = `Unknown`).
pub(super) fn place_field_effect(body: &Body, tcx: &TyCtx, sums: &Summaries, p: &Place) -> FieldEffects {
    if p.is_bare() || is_non_class_slot(body, tcx, p) {
        return FieldEffects::empty();
    }
    class_field_id(body, tcx, sums, p).map_or(FieldEffects::Unknown, |f| FieldEffects::Known(BTreeSet::from([f])))
}

/// #489: class-field write effect of one event of the instruction: what it writes, takes out of or releases.
fn event_field_effect(body: &Body, tcx: &TyCtx, sums: &Summaries, e: Event<'_>) -> FieldEffects {
    let of = |p: &Place| place_field_effect(body, tcx, sums, p);
    match e {
        Event::Write { to: Slot::Place(p), from, kind } => match kind {
            WriteKind::Env { .. } => FieldEffects::Unknown,
            WriteKind::Promote => {
                if p.is_bare() {
                    FieldEffects::empty()
                } else {
                    FieldEffects::Unknown
                }
            }
            // `*x = ..` of an `Assign` on a class handle redefines `x`, it writes no field.
            WriteKind::Assign | WriteKind::Cast | WriteKind::Rvalue | WriteKind::Slice => {
                if class_handle_slot(body, tcx, p).is_some() {
                    FieldEffects::empty()
                } else {
                    of(p)
                }
            }
            WriteKind::Borrow { rw } => {
                let mut fx = of(p);
                if let (true, Some(Src::Place(src))) = (rw, from) {
                    fx.join(&of(src));
                }
                fx
            }
            // The store of the same slot follows.
            WriteKind::Zero => FieldEffects::empty(),
            WriteKind::Move
            | WriteKind::CopyInto
            | WriteKind::Bind
            | WriteKind::Alloc { .. }
            | WriteKind::Create
            | WriteKind::Clone
            | WriteKind::MoveOut
            | WriteKind::Rehome
            | WriteKind::Store
            | WriteKind::Intrinsic(_)
            | WriteKind::Computed
            | WriteKind::Observed
            | WriteKind::CallResult => of(p),
        },
        // Buffer slots are no class-object fields: `place` has none for them.
        Event::Consume { from, .. } => from.place().map_or_else(FieldEffects::empty, of),
        Event::Lease(LeaseOp::Register { slot: Slot::Place(p), .. }, _) => of(p),
        Event::Lease(LeaseOp::Unlink { of: Of::Value(v), by: By::Drop }, _) => v.place().map_or_else(FieldEffects::empty, of),
        Event::Write { .. } | Event::Lease(..) | Event::Read { .. } | Event::Expose { .. } | Event::Arena(_) | Event::Observe(_) | Event::Invoke { .. } | Event::Nothing(_) => FieldEffects::empty(),
    }
}

pub(super) fn stmt_field_effects(body: &Body, tcx: &TyCtx, sums: &Summaries, s: &StmtKind) -> FieldEffects {
    let mut fx = FieldEffects::empty();
    s.events(&mut |e| fx.join(&event_field_effect(body, tcx, sums, e)));
    fx
}

/// What the terminator itself writes. Only a call writes: its result and what it moves out of; a closure call may write anything.
pub(super) fn term_direct_field_effects(t: &TermKind, body: &Body, tcx: &TyCtx, sums: &Summaries) -> FieldEffects {
    let Some(call) = t.invocation() else { return FieldEffects::empty() };
    if matches!(call.callee, Callee::Value(_)) {
        return FieldEffects::ClosureUnknown;
    }
    let mut fx = place_field_effect(body, tcx, sums, call.dest);
    t.events(&mut |e| fx.join(&event_field_effect(body, tcx, sums, e)));
    fx
}

fn term_field_effects(t: &TermKind, body: &Body, tcx: &TyCtx, sums: &Summaries) -> FieldEffects {
    let mut fx = term_direct_field_effects(t, body, tcx, sums);
    if let TermKind::Call { callee, .. } = t {
        match sums.field_effects_ref(callee) {
            Some(c_fx) => fx.join(c_fx),
            None => fx = FieldEffects::Unknown,
        }
    }
    fx
}

/// `callees`: with what the calls of the body write.
fn body_field_effects(body: &Body, tcx: &TyCtx, sums: &Summaries, callees: bool) -> FieldEffects {
    let mut fx = FieldEffects::empty();
    for b in &body.blocks {
        for s in &b.stmts {
            fx.join(&stmt_field_effects(body, tcx, sums, &s.kind));
        }
        if let Some(t) = &b.term {
            let of = if callees { term_field_effects } else { term_direct_field_effects };
            fx.join(&of(&t.kind, body, tcx, sums));
        }
    }
    fx
}

fn call_arena_of(body: &Body, o: Own) -> Option<CallArena> {
    match o {
        Own::Sink => Some(CallArena::ResultSink),
        Own::Param(l) => body.locals.iter().enumerate().filter(|(_, d)| d.kind == LocalKind::Arg).position(|(i, _)| Local(i as u32) == l).map(CallArena::Arg),
        _ => None,
    }
}

fn owner_of_call_arena(ca: &CallArena, args: &[Option<Own>], sink: Option<Own>) -> Option<Own> {
    match ca {
        CallArena::Arg(i) => args.get(*i).copied().flatten(),
        CallArena::ResultSink => sink,
    }
}

fn lex_encloses(body: &Body, inner: RegionId, outer: RegionId) -> bool {
    let mut at = Some(inner);
    while let Some(x) = at {
        if x == outer {
            return true;
        }
        at = body.regions.get(x.0 as usize).and_then(|r| r.parent);
    }
    false
}

fn scc_field_effects(scc: &[String], unique: &BTreeMap<&str, &Body>, tcx: &TyCtx, sums: &Summaries) -> FieldEffects {
    let members: BTreeSet<&str> = scc.iter().map(String::as_str).collect();
    let mut scc_fx = FieldEffects::empty();
    for m in scc {
        let b = unique[m.as_str()];
        scc_fx.join(&body_field_effects(b, tcx, sums, false));
        for t in b.blocks.iter().filter_map(|bl| bl.term.as_ref()) {
            match &t.kind {
                TermKind::Call { callee, .. } => {
                    if !members.contains(callee.as_str()) {
                        match sums.field_effects_ref(callee) {
                            Some(c_fx) => scc_fx.join(c_fx),
                            None => scc_fx = FieldEffects::Unknown,
                        }
                    }
                }
                TermKind::CallClosure { .. } => {
                    scc_fx.join(&FieldEffects::ClosureUnknown);
                }
                _ => {}
            }
        }
    }
    scc_fx
}

/// True when every acyclic call path reaching `(cur, vc)` passes a lexical arena (no closure callers, no cycles).
/// Uses an explicit heap stack with path-local `visiting` cycle detection and non-cycle `memo` so converging diamond
/// call paths succeed without compiler stack recursion (PR #490 threads `PRRT_kwDOUjWs-c7GiJw3`, `PRRT_kwDOUjWs-c7GifrQ`).
fn all_callers_lexical<'a>(
    start_cur: &'a str,
    start_vc: CallArena,
    call_sites: &'a BTreeMap<String, Vec<(String, Vec<Option<Own>>, Option<Own>)>>,
    unique: &BTreeMap<&str, &Body>,
    closure_bodies: &BTreeSet<&str>,
    visiting: &mut BTreeSet<(&'a str, CallArena)>,
    memo: &mut BTreeMap<(&'a str, CallArena), bool>,
) -> (bool, bool) {
    let start = (start_cur, start_vc);
    if let Some(&cached) = memo.get(&start) {
        return (cached, false);
    }
    if !visiting.insert(start) {
        return (false, true);
    }
    let mut stack: Vec<((&'a str, CallArena), usize, bool)> = vec![(start, 0, false)];
    let mut pending: Option<(bool, bool)> = None;
    loop {
        if let Some((sub_ok, sub_cyc)) = pending.take() {
            let (key, idx, hit_cycle) = stack.last_mut().expect("non-empty stack");
            *hit_cycle |= sub_cyc;
            if !sub_ok {
                let (k, hc) = (*key, *hit_cycle);
                stack.pop();
                visiting.remove(&k);
                if !hc {
                    memo.insert(k, false);
                }
                if stack.is_empty() {
                    return (false, hc);
                }
                pending = Some((false, hc));
                continue;
            }
            *idx += 1;
        }
        let (key @ (cur, vc), idx, hit_cycle) = *stack.last().expect("non-empty stack");
        if closure_bodies.contains(cur) {
            stack.pop();
            visiting.remove(&key);
            memo.insert(key, false);
            if stack.is_empty() {
                return (false, false);
            }
            pending = Some((false, false));
            continue;
        }
        let Some(sites) = call_sites.get(cur).filter(|s| !s.is_empty()) else {
            stack.pop();
            visiting.remove(&key);
            memo.insert(key, false);
            if stack.is_empty() {
                return (false, false);
            }
            pending = Some((false, false));
            continue;
        };
        if idx >= sites.len() {
            stack.pop();
            visiting.remove(&key);
            if !hit_cycle {
                memo.insert(key, true);
            }
            if stack.is_empty() {
                return (true, hit_cycle);
            }
            pending = Some((true, hit_cycle));
            continue;
        }
        let (caller, args, sink) = &sites[idx];
        match owner_of_call_arena(&vc, args, *sink) {
            Some(Own::Lex(_)) => {
                stack.last_mut().expect("non-empty stack").1 += 1;
            }
            Some(o @ Own::Param(_)) => {
                let Some(next @ CallArena::Arg(_)) = unique.get(caller.as_str()).and_then(|cb| call_arena_of(cb, o)) else {
                    pending = Some((false, false));
                    continue;
                };
                let child = (caller.as_str(), next);
                if let Some(&cached) = memo.get(&child) {
                    pending = Some((cached, false));
                } else if !visiting.insert(child) {
                    pending = Some((false, true));
                } else {
                    stack.push((child, 0, false));
                }
            }
            _ => {
                pending = Some((false, false));
            }
        }
    }
}

/// Checks `IfCaller(cur, hc, vc)` iteratively across all call sites with an explicit heap stack, path-local cycle
/// detection (`visiting`), and non-cycle memoization (`memo`), so converging acyclic diamond paths succeed without
/// compiler stack overflow (PR #490 threads `PRRT_kwDOUjWs-c7GiJw3`, `PRRT_kwDOUjWs-c7GifrQ`).
#[allow(clippy::too_many_arguments)]
fn resolve_caller_cond<'a>(
    start_cur: &'a str,
    start_hc: CallArena,
    start_vc: CallArena,
    call_sites: &'a BTreeMap<String, Vec<(String, Vec<Option<Own>>, Option<Own>)>>,
    unique: &BTreeMap<&str, &Body>,
    closure_bodies: &BTreeSet<&str>,
    visiting: &mut BTreeSet<(&'a str, CallArena, CallArena)>,
    memo: &mut BTreeMap<(&'a str, CallArena, CallArena), bool>,
    lex_visiting: &mut BTreeSet<(&'a str, CallArena)>,
    lex_memo: &mut BTreeMap<(&'a str, CallArena), bool>,
) -> (bool, bool) {
    let start = (start_cur, start_hc, start_vc);
    if let Some(&cached) = memo.get(&start) {
        return (cached, false);
    }
    if !visiting.insert(start) {
        return (false, true);
    }
    let mut stack: Vec<((&'a str, CallArena, CallArena), usize, bool)> = vec![(start, 0, false)];
    let mut pending: Option<(bool, bool)> = None;
    loop {
        if let Some((sub_ok, sub_cyc)) = pending.take() {
            let (key, idx, hit_cycle) = stack.last_mut().expect("non-empty stack");
            *hit_cycle |= sub_cyc;
            if !sub_ok {
                let (k, hc) = (*key, *hit_cycle);
                stack.pop();
                visiting.remove(&k);
                if !hc {
                    memo.insert(k, false);
                }
                if stack.is_empty() {
                    return (false, hc);
                }
                pending = Some((false, hc));
                continue;
            }
            *idx += 1;
        }
        let (key @ (cur, hc, vc), idx, hit_cycle) = *stack.last().expect("non-empty stack");
        if closure_bodies.contains(cur) {
            stack.pop();
            visiting.remove(&key);
            memo.insert(key, false);
            if stack.is_empty() {
                return (false, false);
            }
            pending = Some((false, false));
            continue;
        }
        let Some(sites) = call_sites.get(cur).filter(|s| !s.is_empty()) else {
            stack.pop();
            visiting.remove(&key);
            memo.insert(key, false);
            if stack.is_empty() {
                return (false, false);
            }
            pending = Some((false, false));
            continue;
        };
        if idx >= sites.len() {
            stack.pop();
            visiting.remove(&key);
            if !hit_cycle {
                memo.insert(key, true);
            }
            if stack.is_empty() {
                return (true, hit_cycle);
            }
            pending = Some((true, hit_cycle));
            continue;
        }
        let (caller, args, sink) = &sites[idx];
        let (Some(ho), Some(vo)) = (owner_of_call_arena(&hc, args, *sink), owner_of_call_arena(&vc, args, *sink)) else {
            pending = Some((false, false));
            continue;
        };
        if ho == vo {
            stack.last_mut().expect("non-empty stack").1 += 1;
            continue;
        }
        let Some(caller_body) = unique.get(caller.as_str()) else {
            pending = Some((false, false));
            continue;
        };
        if let (Own::Lex(rh), Own::Lex(rv)) = (ho, vo) {
            if lex_encloses(caller_body, rh, rv) {
                stack.last_mut().expect("non-empty stack").1 += 1;
                continue;
            }
        }
        if let (Own::Lex(_), Some(next_v @ CallArena::Arg(_))) = (ho, call_arena_of(caller_body, vo)) {
            let (lex_ok, lex_cyc) = all_callers_lexical(caller.as_str(), next_v, call_sites, unique, closure_bodies, lex_visiting, lex_memo);
            pending = Some((lex_ok, lex_cyc));
            continue;
        }
        let (Some(next_h), Some(next_v)) = (call_arena_of(caller_body, ho), call_arena_of(caller_body, vo)) else {
            pending = Some((false, false));
            continue;
        };
        let child = (caller.as_str(), next_h, next_v);
        if let Some(&cached) = memo.get(&child) {
            pending = Some((cached, false));
        } else if !visiting.insert(child) {
            pending = Some((false, true));
        } else {
            stack.push((child, 0, false));
        }
    }
}

/// Resolves independent whole-program containment proofs from settled audits of a closed, fully verified program.
/// Never circular: relies only on concrete same-arena allocations/copies and acyclic caller-site owner agreement.
fn compute_contained_fields(
    audits: &BTreeMap<String, BTreeMap<usize, BlockAudit>>,
    unique: &BTreeMap<&str, &Body>,
    closure_bodies: &BTreeSet<&str>,
) -> BTreeSet<FieldId> {
    let mut writes: BTreeMap<FieldId, Vec<(&str, &WriteProof)>> = BTreeMap::new();
    let mut call_sites: BTreeMap<String, Vec<(String, Vec<Option<Own>>, Option<Own>)>> = BTreeMap::new();
    let mut any_call_closure = false;
    for (body_name, blocks) in audits {
        for ba in blocks.values() {
            if ba.has_unknown_call || ba.has_unclassified_write {
                return BTreeSet::new();
            }
            any_call_closure |= ba.has_call_closure;
            for (f, w) in &ba.writes {
                writes.entry(f.clone()).or_default().push((body_name.as_str(), w));
            }
            for (callee, args, sink) in &ba.calls {
                call_sites.entry(callee.clone()).or_default().push((body_name.clone(), args.clone(), *sink));
            }
        }
    }
    // P0.3: a `CallClosure` in a program with no recorded `Rvalue::Closure` bodies has no complete target set.
    if any_call_closure && closure_bodies.is_empty() {
        return BTreeSet::new();
    }
    let mut visiting = BTreeSet::new();
    let mut memo = BTreeMap::new();
    let mut lex_visiting = BTreeSet::new();
    let mut lex_memo = BTreeMap::new();
    writes
        .into_iter()
        .filter(|(_, ws)| {
            !ws.is_empty()
                && ws.iter().all(|(b, w)| match w {
                    WriteProof::SameArena => true,
                    WriteProof::IfCaller { holder, value } => resolve_caller_cond(b, *holder, *value, &call_sites, unique, closure_bodies, &mut visiting, &mut memo, &mut lex_visiting, &mut lex_memo).0,
                    WriteProof::Unproven => false,
                })
        })
        .map(|(field, _)| field)
        .collect()
}

// #440 case 1 audit table: an exhaustive allowlist (no wildcard, so a new MIR variant fails to compile until classified).
// preserve: StorageLive/Dead (local lifetime); RegionEnter/Exit/Reset (this body's own regions: a callee cannot exit or reset
// a caller region, the caller's own region events clear `fo`); ArenaCreateDynamic (callee-local arena); ObservationRegister/
// Release, RegisterStrongRoot (arena metadata, no class-field slot); CollectionSafepoint (poll); Observe of a preserving
// operand; RegisterDrop/Alloc/Move/Assign/Ref ops/intrinsics on bare places with preserving operands; read-only intrinsics.
// effect: any projected destination, consumed or moved place (a field write or a move out of a field); `&rw` of a projected
// place; CopyInto/Promote; Rvalue::Closure (captures not audited); SlotStore/SlotTake/SlotDrop/BufGrow/SegGrow;
// CallClosure; a Call to a callee absent from `field_preserving` (unknown, external, duplicate, recursive).

/// Whether one event keeps every class field as it was: reading does; writing to a projected place, taking out of one, `CopyInto`, `Promote`, a
/// closure value and a change to a buffer slot do not.
fn event_preserves_fields(e: Event<'_>) -> bool {
    match e {
        Event::Write { to, from, kind } => {
            let bare = match to {
                Slot::Place(p) => p.is_bare(),
                Slot::Local(_) | Slot::Env(_) | Slot::Contents(_) => true,
                Slot::Cell(_) => false,
            };
            match kind {
                WriteKind::CopyInto | WriteKind::Promote | WriteKind::Env { .. } => false,
                WriteKind::Borrow { rw } => bare && (!rw || matches!(from, Some(Src::Place(p)) if p.is_bare())),
                WriteKind::Zero
                | WriteKind::Assign
                | WriteKind::Move
                | WriteKind::Cast
                | WriteKind::Rvalue
                | WriteKind::Slice
                | WriteKind::Bind
                | WriteKind::Alloc { .. }
                | WriteKind::Create
                | WriteKind::Clone
                | WriteKind::MoveOut
                | WriteKind::Rehome
                | WriteKind::Store
                | WriteKind::Intrinsic(_)
                | WriteKind::Computed
                | WriteKind::Observed
                | WriteKind::CallResult => bare,
            }
        }
        Event::Consume { from: Src::Cell(_), .. } => false,
        Event::Consume { from, .. } => from.place().is_none_or(Place::is_bare),
        Event::Lease(LeaseOp::Register { slot: Slot::Place(p), .. }, _) => p.is_bare(),
        Event::Lease(LeaseOp::Unlink { of: Of::Emptied(Slot::Cell(_)), .. }, _) => false,
        Event::Lease(LeaseOp::Unlink { of: Of::Value(v), by: By::Drop }, _) => v.place().is_none_or(Place::is_bare),
        Event::Lease(..) | Event::Read { .. } | Event::Expose { .. } | Event::Arena(_) | Event::Observe(_) | Event::Invoke { .. } | Event::Nothing(_) => true,
    }
}

pub(super) fn stmt_preserves_fields(s: &StmtKind) -> bool {
    let mut kept = true;
    s.events(&mut |e| kept &= event_preserves_fields(e));
    kept
}

/// Whether a terminator keeps every class field as it was: a `Call` only to a `field_preserving` callee, with preserving
/// arguments and a bare destination (a projected one is a field write `block` does not apply to `fo`). Shared by the
/// summary and the caller's transfer, so the two cannot disagree.
pub(super) fn term_preserves_fields(t: &TermKind, sums: &Summaries) -> bool {
    let Some(call) = t.invocation() else { return true };
    let Callee::Named(callee) = call.callee else { return false };
    let mut kept = call.dest.is_bare() && sums.preserves_field_owners(callee);
    t.events(&mut |e| kept &= event_preserves_fields(e));
    kept
}

/// Whole-body fail-closed audit (#440 case 1): every statement and terminator on the allowlist, and (belt) no `Def`,
/// `Consume` or `Move` operand names a projected place.
fn body_preserves_field_owners(body: &Body, sums: &Summaries) -> bool {
    let mut clean = true;
    let mut belt = |u: Use<'_>| {
        if matches!(u, Use::Def(p) | Use::Consume(p) | Use::Op(Operand::Move(p)) if !p.is_bare()) {
            clean = false;
        }
    };
    for b in &body.blocks {
        for s in &b.stmts {
            s.kind.walk(&mut belt);
        }
        if let Some(t) = &b.term {
            t.kind.walk(&mut belt);
        }
    }
    clean
        && body.blocks.iter().all(|b| b.stmts.iter().all(|s| stmt_preserves_fields(&s.kind)) && b.term.as_ref().is_none_or(|t| term_preserves_fields(&t.kind, sums)))
}

/// The buffer a body returns, as its callers see it (`rets` are the per-return results of the settled analysis of `body`).
fn buf_result(body: &Body, tcx: &TyCtx, sums: &Summaries, rets: &BTreeMap<usize, Option<BufResult>>) -> Option<BufResult> {
    let ret_is_buf = body.local(body.ret).is_some_and(|l| tcx.buf_elem(l.ty).or_else(|| tcx.segbuf_elem(l.ty)).is_some());
    if !ret_is_buf {
        return None;
    }
    let results = rets.values().copied().collect::<Option<Vec<BufResult>>>()?;
    let first = *results.first()?;
    // One kind and one index on every reachable return: a mix of `FreshIn` and `Forwarded`, or two indices, has no summary.
    if results.iter().any(|r| *r != first) {
        return None;
    }
    // The returned storage must not leave the body by any route the analysis does not follow.
    let cx = make_ctx(body, tcx, None, sums);
    if cx.buf_leaves(body) {
        return None;
    }
    Some(first)
}

#[cfg(test)]
fn buf_summary(body: &Body, tcx: &TyCtx, sums: &Summaries) -> Option<BufResult> {
    let (found, rets, _, _, _, _) = run_with(body, tcx, None, sums, true).expect("certified");
    // A body the verifier rejects proves nothing.
    if !found.is_empty() {
        return None;
    }
    buf_result(body, tcx, sums, &rets)
}

/// #426.1a: the argument positions a `Ref`/`ArenaRef` result may come from, over every reachable return, or `None` when any
/// return is not proven (a new allocation, a field, a slot, an unknown call, no reachable return) or the body is rejected.
fn ref_result(body: &Body, tcx: &TyCtx, rets: &BTreeMap<usize, Option<BTreeSet<RefTarget>>>) -> Option<BTreeSet<RefTarget>> {
    if !body.local(body.ret).is_some_and(|l| tcx.is_managed_ref(l.ty)) || rets.is_empty() {
        return None;
    }
    let mut all = BTreeSet::new();
    for r in rets.values() {
        all.extend(r.clone()?);
    }
    Some(all)
}

/// #482 (A): the argument positions (or `FreshFree`) a returned callable's captured `Ref` targets may come from, over every
/// reachable return, or `None` when any return is not proven (opaque capture, scoped arena, unknown call, no reachable return).
fn cap_result(body: &Body, tcx: &TyCtx, rets: &BTreeMap<usize, Option<BTreeSet<RefTarget>>>) -> Option<BTreeSet<RefTarget>> {
    if !body.local(body.ret).is_some_and(|l| tcx.is_callable(l.ty)) || rets.is_empty() {
        return None;
    }
    let mut all = BTreeSet::new();
    for r in rets.values() {
        all.extend(r.clone()?);
    }
    Some(all)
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
                site_class.insert(site_base[bi] + si as u32, SiteClass { instance: class.clone(), key: sums.key(class) });
            }
        }
    }
    let env_meta = sums.envs.borrow().meta_for(body, tcx);
    let mut cx = Ctx { body, tcx, pushed, scoped: BTreeMap::new(), unscoped: BTreeSet::new(), by_address: BTreeSet::new(), addressed: Addressed::default(), site_base, site_class, sums, defer: false, collect_audit: false, cur: Default::default(), sp, classes: Default::default(), paths: Default::default(), aliases: Default::default(), env_meta, of_made: std::cell::Cell::new(false) };
    for s in body.blocks.iter().flat_map(|b| &b.stmts) {
        if let StmtKind::ArenaCreateDynamic { dst, parent, scoped: true } = &s.kind {
            let lexical = match cx.resolve(parent, s.region, &S::default()) {
                Some(Own::Lex(r)) => Some(r),
                _ => None,
            };
            cx.scoped.insert(*dst, lexical);
        }
        if let StmtKind::ArenaCreateDynamic { dst, scoped: false, .. } = &s.kind {
            cx.unscoped.insert(*dst);
        }
        if let StmtKind::Assign(_, Rvalue::Closure { modes, captures, .. }) = &s.kind {
            cx.by_address.extend(captures.iter().zip(modes).filter(|(_, m)| **m == crate::hir::CaptureMode::ByAddress).filter_map(|(c, _)| c.place()).map(|p| p.local));
        }
    }
    cx.addressed = Addressed::of(body, tcx, sums, &cx.scoped);
    cx
}

type Run = (Found, BTreeMap<usize, Option<BufResult>>, BTreeMap<usize, Option<BTreeSet<RefTarget>>>, BTreeMap<usize, Option<BTreeSet<RefTarget>>>, BufEffects, Writes);

fn entry_state(cx: &Ctx<'_>) -> S {
    let mut entry = S::default();
    for (i, l) in cx.body.locals.iter().enumerate() {
        if l.kind != LocalKind::Arg {
            continue;
        }
        let local = Local(i as u32);
        // The position of the argument in `Call.args` (receiver included, hidden arguments not).
        let pos = cx.body.locals[..i].iter().filter(|a| a.kind == LocalKind::Arg).count();
        if cx.tcx.is_managed_ref(l.ty) {
            entry.refs.insert(local, BTreeSet::from([Own::RefArg(pos)]));
        } else if !cx.is_buf(l.ty) {
            entry.f.insert(local, Own::Param(local));
            entry.placed.insert(local);
        } else {
            // A buffer parameter names the storage it was handed: a storage that predates every allocation of the body.
            entry.bufs.set(local, Fact::of(Store::Entry(pos)));
        }
        // The caller proves protection of what it passes (every argument is live at the call, and `sp_check` runs there).
        if cx.tcx.uses_arena_storage(l.ty) && !cx.tcx.is_managed_ref(l.ty) {
            entry.pv.insert(local, Pv::of_pairs(Some(BTreeMap::new())));
        }
        // #482 (A): a callable, holder, or `Ref`-holding parameter may carry arbitrary values from the caller
        // (opaque for `cap_results`, but cannot hold scoped arenas belonging to this body).
        if cx.may_hold_callable(l.ty) || cx.may_hold_ref(l.ty) {
            entry.caps_param_opaque.insert(local);
        }
        if cx.addressed.is_written(local) {
            entry.addr_open = true;
            if cx.body.env_modes.get(pos) == Some(&crate::hir::CaptureMode::ByAddress)
                && cx.tcx.holds_object(l.ty)
                && !cx.tcx.is_homed(l.ty)
            {
                entry.homed.insert(local, local);
            }
        }
    }
    if entry.addr_open {
        let sources = cx.addressed.edge_sources();
        cx.addressed.close(&mut entry, sources);
    }
    entry
}

fn run_certified(body: &Body, tcx: &TyCtx, sp: Option<&super::safepoint::LivePoints>, sums: &Summaries, defer: bool, collect_audit: bool, collect_outs: bool) -> Result<certify::LocallyChecked, certify::Uncertified> {
    count!(bodies, 1);
    #[cfg(test)]
    let _body = certify::BodyGuard::enter(&body.name);
    let mut cx = make_ctx(body, tcx, sp, sums);
    cx.collect_audit = collect_audit;
    cx.defer = defer;
    let mut entry = entry_state(&cx);
    if cx.env_active() {
        cx.env_entry(&mut entry);
    }
    #[allow(unused_mut)]
    let mut start = entry.clone();
    #[cfg(test)]
    if certify::active_fault().weaken_entry {
        start = S::default();
    }
    let sol = certify::solve(start, &|bi| cx.succs(bi), &|bi, st, rep| { cx.block(bi, st, rep); }, &|bi, st| cx.edges(bi, st), &|a, b| cx.addressed.join(a, b));
    let out = certify::certify(&cx, &entry, &sol, collect_outs)?;
    if collect_outs && cx.env_active() {
        envs::ran(&cx, out.outs());
    }
    Ok(out)
}

/// `defer`: a requirement that only a parameter's arena can prove is recorded as a candidate of the contract instead of
/// reported (the caller of `Summaries::of`, which then exports it, or the final verification of an exported body).
fn run_with(body: &Body, tcx: &TyCtx, sp: Option<&super::safepoint::LivePoints>, sums: &Summaries, defer: bool) -> Result<Run, certify::Uncertified> {
    let (found, rets, refs, caps, fx, writes, _) = run_with_audit(body, tcx, sp, sums, defer, false)?;
    Ok((found, rets, refs, caps, fx, writes))
}

fn run_with_audit(body: &Body, tcx: &TyCtx, sp: Option<&super::safepoint::LivePoints>, sums: &Summaries, defer: bool, collect_audit: bool) -> Result<(Found, BTreeMap<usize, Option<BufResult>>, BTreeMap<usize, Option<BTreeSet<RefTarget>>>, BTreeMap<usize, Option<BTreeSet<RefTarget>>>, BufEffects, Writes, Option<FieldAudit>), certify::Uncertified> {
    let (found, outs) = run_certified(body, tcx, sp, sums, defer, collect_audit, true)?.into_parts();
    let (rets, refs, caps, fx, _, writes, audit) = fold_outs(outs, collect_audit.then(FieldAudit::default));
    Ok((found, rets, refs, caps, fx, writes, audit))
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
    /// A pointer read out of this local through a projection that leaves its arena (a second class field, an element): where its
    /// payload lives is not known, so nothing is derived from the holder but that it is `Many` (#570).
    Unknown(Local),
    Arena(Ident),
    /// An arena operand with no unique identity whose every feasible arena is named by these alternatives (pre-call state,
    /// observation pins stripped: a pin protects the operand's own payload, not what the callee builds). `Many`: they are not known.
    Alts(Pv),
}

/// How a derived pointer relates to the inputs it is derived from; the one place the combinations of "known arena",
/// "alias of an argument" and "pin inheritance" are decided (`derive`). Input facts that matter per category:
/// - `Alias`: a copy, projection, pattern bind or intrinsic result. It *is* its inputs: the arena the transfer function
///   named (`st.f`) places it, an unproven input poisons it, and a pin every input shares still protects it.
/// - `Capture`: a closure environment. Arena operand and every captured pointer (a `Ref` capture keeps its own target).
/// - `Bind`: a `Vec` copy, and the bindings a `match` terminator introduces. The transfer function names their arena (`st.f`) and that
///   decides even when what was read is unproven; no pin is inherited. A `Vec` copy has a new header in that arena. A binding is
///   the handle it was matched out of, so one out of a `Many` value is an `Alias` (#570); the others keep the behaviour terminators had
///   before the call-result contract.
/// - `CallDependent`: a call result that may be, hold or point into an argument (`ret_borrows`, container method, a
///   closure call, a callee whose result origin is `Unknown`). Arena operands and **every** argument's provenance; the
///   known owner of `st.f` never overrides it.
/// - `CallFresh`: a call result proven to be built by the callee (`fresh_proven`; none before #576). Only the arenas the call
///   was handed; an argument's pin, root state or unknown provenance neither protects nor poisons it.
///
/// A `Ref`/`ArenaRef` call result does not go through `derive`: its `pv` comes from `target_pairs` of its tracked target
/// (`st.refs`), because a hidden result sink says where the handle lives, not where its target does (#473).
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

#[cfg(test)]
thread_local! {
    /// Set by [`AssumeFreshProven`] only.
    static FRESH_PROVEN: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// A synthetic premise for the tests of the `CallFresh` transfer: while it lives, every `RetOrigin::Fresh` of this thread counts as
/// proven. It shows what the transfer does with a proof, never that a program has one. #576 removes it.
#[cfg(test)]
pub(crate) struct AssumeFreshProven(bool);

#[cfg(test)]
impl AssumeFreshProven {
    pub(crate) fn new() -> Self {
        Self(FRESH_PROVEN.replace(true))
    }
}

#[cfg(test)]
impl Drop for AssumeFreshProven {
    fn drop(&mut self) {
        FRESH_PROVEN.set(self.0);
    }
}

/// `fo`, `alloc_seen` and `repeated` after a statement.
type FoNext = (BTreeMap<(u32, u32), Own>, BTreeSet<u32>, BTreeSet<u32>, BTreeSet<(u32, u32)>, BTreeSet<(u32, u32)>);

/// What a definition does to the buffer facts of its local.
enum BufOp {
    /// A new allocation under the key (`BufAlloc`, `BufGrow`, `SegGrow`).
    Alloc(BufKey),
    /// `bufEmpty` at a site: no storage.
    Empty(u32),
    /// The fact of a copy or a load, computed from the state before the statement (`Bufs::copied`, `Bufs::loaded`).
    Set(Fact),
    /// A store into a field of a name for which `publishable` holds.
    Publish(BufKey),
}

/// One definition by a statement: the local and what it now holds.
#[derive(Default)]
struct Gen {
    local: Local,
    own: Option<Own>,
    /// #530: `own` is where the object is (`S::placed`).
    placed: bool,
    tg: Option<Tg>,
    carrier: Option<Ends>,
    caps: Option<Tg>,
    caps_opaque: bool,
    caps_param_opaque: bool,
    local_env: bool,
    /// #434: what the definition does to the buffer facts of the local (`storage.rs`).
    buf: Option<BufOp>,
    /// #434: the allocation site of the object the local now names.
    oid: Option<u32>,
    /// #434: the owner of the class value the local read out of a field.
    fv: Option<Own>,
    fv_old: bool,
    /// #470: the holder the class value was read from, when `fv` is set (`field_read_pv` reads its provenance).
    fv_holder: Option<Local>,
    /// #489: the canonical field identity of the class-value field read (`x = h.f`).
    fv_field: Option<FieldId>,
    /// #470: the field read is of a key in `fo_poison`.
    fv_poison: bool,
}

impl Gen {
    fn new(local: Local) -> Gen {
        Gen { local, ..Gen::default() }
    }
}

/// Whether an access of a statement goes on to what its operand leads to (#591). One that does not takes the bits of a value: a copy keeps what the value
/// depends on (`Ends`), and a handle can be cloned, moved, compared, asked for `None` and dropped when its target is gone, as an expired weak
/// one is (RFC 0008 5.5, `refs.rs`: only `observe`, `rehome`, `store` and the counts read the control of a handle without a lease). An address put
/// into an environment goes on.
fn goes_to_target(e: &Event<'_>) -> bool {
    match e {
        Event::Read { depth, .. } | Event::Consume { depth, .. } => *depth == Depth::Target,
        Event::Expose { .. } => true,
        Event::Write { .. } | Event::Arena(_) | Event::Lease(..) | Event::Observe(_) | Event::Invoke { .. } | Event::Nothing(_) => false,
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

/// Whether a value of `ty` is, or may hold in a class field, an enum payload or an element, a value `wanted` accepts. It looks into no
/// callable and through no managed reference; a type or a layout it does not know may hold anything.
pub(super) fn may_hold(body: &Body, tcx: &TyCtx, ty: TyId, mut wanted: impl FnMut(&TyCtx, TyId) -> bool) -> bool {
    let mut seen: HashSet<TyId> = HashSet::new();
    let mut work = vec![ty];
    while let Some(t) = work.pop() {
        if !seen.insert(t) {
            continue;
        }
        count!(types, 1);
        if wanted(tcx, t) {
            return true;
        }
        match tcx.data(t) {
            TyData::Closure { .. } | TyData::Func { .. } => continue,
            TyData::Ref(inner, _) => {
                work.push(*inner);
                continue;
            }
            TyData::Array { elem, .. } => {
                work.push(*elem);
                continue;
            }
            TyData::Param(_) | TyData::Projection(..) | TyData::Infer(_) | TyData::Error => return true,
            _ => {}
        }
        let name = crate::mono::class_instance_name(tcx, t).or_else(|| crate::mono::enum_instance_name(tcx, t));
        match name.map(|n| body.classes.get(&n)) {
            Some(Some(fs)) => work.extend(fs.iter().copied()),
            Some(None) => return true,
            None => {}
        }
    }
    false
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

    /// Whether `a` names a region around `region` that has an arena of its own, and another one than `region` uses. A region without one is no owner: `eff` finds
    /// that of a region further out, or of the caller.
    fn is_region_around(&self, a: &ArenaTarget, region: RegionId) -> bool {
        matches!(a, ArenaTarget::Region(r) if self.eff(*r) == Own::Lex(*r) && self.eff(region) != Own::Lex(*r) && self.nested(region, *r))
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

    fn intern<K: Ord>(map: &std::cell::RefCell<BTreeMap<K, u32>>, k: K) -> u32 {
        let mut m = map.borrow_mut();
        let n = m.len() as u32;
        *m.entry(k).or_insert(n)
    }

    /// The storage key of a field place: the exact full path, base and nested flag for bookkeeping, and the terminal
    /// (declaring class, index) alias class for storage relations: `this.child.buf` and `c.buf` are both `Child.buf`. A path
    /// with any step that is not a class field (enum payload, `Some`, array element, unknown class) has no key.
    fn field_key(&self, p: &Place) -> Option<BufKey> {
        let mut ty = self.body.local(p.local)?.ty;
        let mut sig: Vec<u32> = Vec::new();
        let mut terminal: Option<(u32, u32)> = None;
        for pr in &p.proj {
            match pr {
                Proj::Deref => {}
                Proj::Field(i) => {
                    let class = crate::mono::class_instance_name(self.tcx, self.tcx.deref_ty(ty))?;
                    let class_id = Self::intern(&self.classes, self.sums.key(&class));
                    ty = *self.body.classes.get(&class)?.get(*i as usize)?;
                    sig.extend([class_id, *i]);
                    terminal = Some((class_id, *i));
                }
                _ => return None,
            }
        }
        let (tc, ti) = terminal?;
        let nested = sig.len() > 2;
        Some(BufKey::Field { base: p.local, class: Self::intern(&self.aliases, (tc, ti)), path: Self::intern(&self.paths, sig), nested })
    }

    /// The exact key a store revives: single class-field steps only, so a holder/prefix replacement can never leave a stale
    /// nested revival.
    fn revive_key(&self, p: &Place) -> Option<BufKey> {
        self.field_key(p).filter(|k| matches!(k, BufKey::Field { nested: false, .. }))
    }

    /// The alias classes a projected write to `p` may replace: the written field's own and, for a class value stored whole,
    /// every field of every class reachable in it. `None` when the destination has no field key or a class is unknown.
    fn write_aliases(&self, p: &Place) -> Option<BTreeSet<u32>> {
        let BufKey::Field { class, .. } = self.field_key(p)? else { return None };
        let mut out = BTreeSet::from([class]);
        let (mut seen, mut work) = (HashSet::new(), vec![self.place_ty(p)?]);
        while let Some(t) = work.pop() {
            if !seen.insert(t) {
                continue;
            }
            if let Some(n) = crate::mono::class_instance_name(self.tcx, self.tcx.deref_ty(t)) {
                let cid = Self::intern(&self.classes, self.sums.key(&n));
                let fs = self.body.classes.get(&n)?;
                out.extend((0..fs.len() as u32).map(|i| Self::intern(&self.aliases, (cid, i))));
                work.extend(fs.iter().copied());
            } else if let Some(n) = crate::mono::enum_instance_name(self.tcx, t) {
                work.extend(self.body.classes.get(&n)?.iter().copied());
            }
        }
        Some(out)
    }

    /// Whether a value of `ty` holds a raw `Buf` that a bitwise copy would share with another arena. Walks the field
    /// types with a visited set, so a recursive class terminates and no type is skipped by a depth limit.
    fn holds_buf(&self, ty: TyId) -> bool {
        self.buf_walk(ty, true)
    }

    /// #440 case 4: whether a value of `ty` may contain a `Buf` anywhere (a `Vec`/`SegVec` included: its storage is a `Buf`
    /// field); a class whose fields are unknown may. A projected write of such a value may change what a field place names.
    fn may_hold_buf(&self, ty: TyId) -> bool {
        self.buf_walk(ty, false)
    }

    fn buf_walk(&self, ty: TyId, copy: bool) -> bool {
        let mut seen: HashSet<TyId> = HashSet::new();
        let mut work = vec![ty];
        while let Some(t) = work.pop() {
            if !seen.insert(t) {
                continue;
            }
            if self.is_buf(t) {
                return true;
            }
            // A call may reach a buffer through what a value points at, holds in its environment, or whose type is not known.
            if !copy {
                match self.tcx.data(t) {
                    TyData::Ref(inner, _) | TyData::ArenaRef(inner) | TyData::AdapRef(inner) => work.push(*inner),
                    TyData::Array { elem, .. } => work.push(*elem),
                    TyData::Closure { captures, .. } => work.extend(captures.iter().copied()),
                    TyData::Func { .. } | TyData::Param(_) | TyData::Projection(..) | TyData::Infer(_) | TyData::Error => return true,
                    _ => {}
                }
            }
            // `Vec` and `SegVec` have their own deep copy; any other class is copied field by field.
            if copy && self.tcx.is_vec(t) {
                continue;
            }
            let name = crate::mono::class_instance_name(self.tcx, t).or_else(|| crate::mono::enum_instance_name(self.tcx, t));
            match name.map(|n| self.body.classes.get(&n)) {
                Some(Some(fs)) => work.extend(fs.iter().copied()),
                Some(None) if !copy => return true,
                _ => {}
            }
        }
        false
    }

    /// #482 (A): whether a value of `ty` may hide a `Ref` inside an object, enum, or array field (callables are tracked
    /// separately via `caps`/`caps_opaque`).
    fn may_hold_ref(&self, ty: TyId) -> bool {
        may_hold(self.body, self.tcx, ty, TyCtx::is_managed_ref)
    }

    /// #482 (A): whether a value of `ty` is or may transitively contain a callable (parameter/field/enum/array).
    fn may_hold_callable(&self, ty: TyId) -> bool {
        may_hold(self.body, self.tcx, ty, TyCtx::is_callable)
    }

    fn is_ref_temp(&self, l: Local) -> bool {
        self.body.local(l).is_some_and(|d| d.kind == LocalKind::Temp && self.tcx.is_managed_ref(d.ty))
    }

    // --- facts ---

    /// The local a buffer place names as a whole: a bare local, or one reached through `Deref` alone, which LLVM lowers to the
    /// same address and type (`lower.rs`, `Proj::Deref => {}`). The one classification every buffer path uses, so a
    /// dereference never hides the storage facts of the local; other analyses keep `Place::is_bare`.
    fn buf_local(&self, p: &Place) -> Option<Local> {
        (p.is_deref_only() && (p.is_bare() || self.place_ty(p).is_some_and(|t| self.is_buf(t)))).then_some(p.local)
    }

    /// `*x` for a class-value local `x` that is no `Ref`/`ArenaRef` and no buffer: LLVM lowers a `Deref`-only place to the handle
    /// `x` itself (`lower.rs`, `Proj::Deref => {}`), so a whole-handle write through it redefines `x` like `x = ..` (#460).
    fn deref_class_handle_slot(&self, p: &Place) -> Option<Local> {
        class_handle_slot(self.body, self.tcx, p)
    }

    /// `Use::Def(p)` of `StmtKind::Assign` whose destination is a whole class handle through `Deref` (#460): a redefinition of
    /// the local `p.local`, not a write through a projection.
    fn handle_redef(&self, s: &Statement, p: &Place) -> bool {
        matches!(&s.kind, StmtKind::Assign(..)) && self.deref_class_handle_slot(p).is_some()
    }

    /// What a place holds: a bare local follows the facts, a field of `x` is in `x`'s arena. A buffer's owner is dropped when
    /// its arena is re-created (`stmt`), and the holder of a field must be a current instance (`cur_owner`).
    fn read(&self, st: &S, region: RegionId, p: &Place) -> Option<Own> {
        if let Some(l) = self.buf_local(p) {
            Self::owner_fact(st, l)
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

    /// #434: the owner `fv` records for a class value read out of a field, under the same provenance check. #470: the read
    /// derives the value's provenance from that owner, so the check no longer compares it with the holder's arena.
    fn field_owner_fact(st: &S, l: Local) -> Option<Own> {
        let o = st.fv.get(&l).copied()?;
        Self::pv_consistent(st, l, o).then_some(o)
    }

    /// #533 (PR 4): current proven arena of an object placed there (`HomeProof`).
    fn home_of(st: &S, l: Local) -> Option<Own> {
        let o = st.f.get(&l).copied()?;
        (st.placed.contains(&l) && Self::owner_instance(st, l, o) == Some(false)).then_some(o)
    }

    fn is_current_object_home(&self, st: &S, h: Local, region: RegionId) -> bool {
        self.body.local(h).is_some_and(|d| self.tcx.holds_object(d.ty) && !self.tcx.is_homed(d.ty))
            && !matches!(self.ident(&ArenaTarget::Home(h), region, st), Ident::Old(_))
            && (!self.is_param(h) || st.homed.get(&h) == Some(&h))
    }

    /// The single allocation site `l` names: the newest instance recorded by `oid` (set at `Alloc`, agreed at joins, cleared
    /// for every local when the site allocates again), or the single `pts` candidate of a site that never ran twice.
    fn site_of(st: &S, l: Local) -> Option<u32> {
        if let Some(site) = st.oid.get(&l) {
            return Some(*site).filter(|s| !st.unsure.contains(s));
        }
        let site = st.pts.get(&l).filter(|m| m.len() == 1).and_then(|m| m.iter().next().copied()).filter(|s| *s != UNTRACKED)?;
        (!st.repeated.contains(&site) && !st.unsure.contains(&site)).then_some(site)
    }

    /// `resolve` for the owner of a counted lease (`Conf`): an `ObjectArena(l)` may also use the owner `fv` proved for a class
    /// value read out of a field. Used nowhere else, so provenance and allocation facts never see it (`field_read_pv` reads `fv`
    /// only when the read statement is derived, under the instance contract documented there).
    fn resolve_owner(&self, a: &ArenaTarget, region: RegionId, st: &S) -> Option<Own> {
        match a {
            ArenaTarget::ObjectArena(l) => Self::owner_fact(st, *l).or_else(|| Self::field_owner_fact(st, *l)),
            _ => self.resolve(a, region, st),
        }
    }

    /// What leads to an object without being a `Ref`: a class object, an enum, a closure and what it captured, an array, a buffer or a borrow of any.
    fn leads_to_object(&self, l: Local) -> bool {
        self.body.local(l).is_some_and(|d| !self.tcx.is_managed_ref(d.ty) && crate::mir::plan::carries(self.tcx, d.ty))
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

    /// The class of the object a place's holder names, for a write to `p` (`None`: not a class field).
    fn holder_class(&self, p: &Place) -> Option<ClassKey> {
        let prefix = Place { local: p.local, proj: p.proj[..p.proj.len().saturating_sub(1)].to_vec() };
        crate::mono::class_instance_name(self.tcx, self.tcx.deref_ty(self.place_ty(&prefix)?)).map(|c| self.sums.key(&c))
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
        fo.retain(|(site, k), _| !(fields.contains(k) && class.as_ref().is_none_or(|c| classes.get(site).is_none_or(|sc| sc.key == *c))));
    }

    /// #489: invalidates `fo`/`fo_old` and marks `fo_poison` for every site (tracked or untracked) that may correspond to `field`.
    /// When a verified callee's `FieldEffects` includes a field whose whole-program containment invariant is independently proven
    /// (`Summaries::field_is_contained`), the exact `fo`/`fo_old` fact is still dropped, while `fo_poison` is not added because every
    /// write to that field in the verified callee preserves the containment invariant.
    fn invalidate_field_id(&self, st: &mut S, field: &FieldId) {
        let matches_site = |site: u32| self.site_class.get(&site).is_none_or(|sc| sc.key == field.class);
        st.fo.retain(|(site, k), _| !(*k == field.index && matches_site(*site)));
        st.fo_old.retain(|(site, k)| !(*k == field.index && matches_site(*site)));
        if self.sums.field_is_contained(field) {
            return;
        }
        for (&site, sc) in &self.site_class {
            if sc.key == field.class {
                st.fo_poison.insert((site, field.index));
            }
        }
        st.fo_poison.insert((Self::untracked_key(&Some(field.class.clone())), field.index));
    }

    /// Proven current, non-poisoned owner of a place (`bare` local or exact single-step class field), for containment audits.
    fn proven_place_owner(&self, st: &S, p: &Place) -> Option<Own> {
        if p.is_bare() {
            return Self::owner_fact(st, p.local).filter(|o| Self::owner_instance(st, p.local, *o) == Some(false));
        }
        let (b, fk) = Self::class_field(p)?;
        let site = Self::site_of(st, b)?;
        (!st.fo_old.contains(&(site, fk)) && !self.field_may_be_poisoned(st, b, &self.holder_class(p), fk))
            .then(|| st.fo.get(&(site, fk)).copied())
            .flatten()
    }

    fn is_vec_copy(&self, dst: &Place, src: &Place) -> bool {
        dst.is_bare() && self.place_ty(dst).is_some_and(|t| self.tcx.is_vec(t)) && self.place_ty(src).is_some_and(|t| self.tcx.is_vec(t))
    }

    /// Records the independent containment status of a class-field write into `self.cur` (only during `Summaries::of`).
    fn audit_field_write(&self, st: &S, dst: &Place, src: Option<&Place>) {
        if !self.collect_audit {
            return;
        }
        let Some(field) = class_field_id(self.body, self.tcx, self.sums, dst) else {
            if !is_non_class_slot(self.body, self.tcx, dst) {
                if let Some(a) = &mut self.cur.borrow_mut().audit {
                    a.has_unclassified_write = true;
                }
            }
            return;
        };
        if !self.place_ty(dst).is_some_and(|t| self.is_class_value(t)) {
            return;
        }
        let holder_own = Self::owner_fact(st, dst.local).filter(|o| Self::owner_instance(st, dst.local, *o) == Some(false));
        let val_own = src.and_then(|sp| self.proven_place_owner(st, sp));
        let proof = match (holder_own, val_own) {
            (Some(ho), Some(vo)) if ho == vo => WriteProof::SameArena,
            (Some(ho), Some(vo)) => match (call_arena_of(self.body, ho), call_arena_of(self.body, vo)) {
                (Some(h), Some(v)) => WriteProof::IfCaller { holder: h, value: v },
                _ => WriteProof::Unproven,
            },
            _ => WriteProof::Unproven,
        };
        let unsure = st.pts.get(&dst.local).is_some_and(|p| p.iter().any(|s| st.unsure.contains(s)));
        if let Some(a) = &mut self.cur.borrow_mut().audit {
            a.writes.push((field, if unsure { WriteProof::Unproven } else { proof }));
        }
    }

    /// The `fo` and allocation counts after a statement, computed against the state before it.
    fn fo_transfer(&self, st: &S, s: &Statement, site: u32) -> FoNext {
        let (mut fo, mut alloc_seen, mut repeated, mut fo_old, mut fo_poison) = (st.fo.clone(), st.alloc_seen.clone(), st.repeated.clone(), st.fo_old.clone(), st.fo_poison.clone());
        match &s.kind {
            StmtKind::RegionExit(_) | StmtKind::RegionReset { .. } | StmtKind::Promote { .. } => {
                fo.clear();
                fo_old.clear();
            }
            // Bare `CopyInto` allocates new storage and writes no existing object field; non-bare `CopyInto` may overwrite a field.
            StmtKind::CopyInto { dst, .. } if !dst.is_bare() => {
                fo.clear();
                fo_old.clear();
            }
            StmtKind::ArenaCreateDynamic { dst, .. } => fo.retain(|_, o| *o != Own::Dyn(*dst)),
            StmtKind::Alloc { .. } => {
                fo.retain(|(site2, _), _| *site2 != site);
                // No `fo_poison.retain` here: an earlier object of the site may still be named by a local, and its mark is about it.
                if !alloc_seen.insert(site) {
                    repeated.insert(site);
                }
            }
            _ => {}
        }
        let mut writes: Vec<&Place> = Vec::new();
        s.kind.walk(&mut |u| {
            if let Use::Def(p) | Use::Consume(p) = u {
                // `*x = ..` on a class handle redefines `x`, it writes no field: what `fo` knows of `x`'s object stays.
                let handle_def = matches!(u, Use::Def(_)) && self.handle_redef(s, p);
                if !p.is_bare() && !handle_def {
                    writes.push(p);
                }
            }
        });
        for p in &writes {
            self.fo_write(st, &mut fo, p);
            if self.collect_audit {
                let copy_src = match &s.kind {
                    StmtKind::Assign(d, Rvalue::Use(Operand::Copy(src) | Operand::Move(src))) | StmtKind::Move { dst: d, src } if d == *p => Some(src),
                    _ => None,
                };
                if matches!(s.kind, StmtKind::Assign(..) | StmtKind::Move { .. }) {
                    self.audit_field_write(st, p, copy_src);
                } else if self.place_ty(p).is_some_and(|t| self.is_class_value(t)) {
                    self.audit_field_write(st, p, None);
                }
            }
        }
        // A class value copied into a field of an object with a proven single site: its owner is what the value's own facts
        // say, never the holder's arena.
        let (dst, src) = match &s.kind {
            StmtKind::Assign(d, Rvalue::Use(Operand::Copy(src) | Operand::Move(src))) | StmtKind::Move { dst: d, src } => (d, src),
            _ => return (fo, alloc_seen, repeated, fo_old, fo_poison),
        };
        if let (Some((base, k)), true) = (Self::class_field(dst), src.is_bare()) {
            if self.place_ty(dst).is_some_and(|t| self.is_class_value(t)) {
                // A handle to an earlier instance still tells the scope its owner lives in, but is no proof about the current one.
                // #470: a dynamic owner is recorded only when `pv` itself says the value lives in exactly that arena
                // (`owner_instance`); a bare `st.f` over missing, empty or unproven provenance is no proof of the arena, so it
                // gives no field fact at all (the write above already dropped the old one).
                let exact = Self::site_of(st, base);
                let class = self.holder_class(dst);
                let proven = Self::owner_fact(st, src.local).and_then(|owner| Some((owner, Self::owner_instance(st, src.local, owner)?)));
                match (exact, proven) {
                    (Some(holder), Some((owner, old))) => {
                        fo.insert((holder, k), owner);
                        // A strong update: only for an object that is the one object of its site (a site that ran twice may still name
                        // an earlier object whose field is poisoned).
                        if !repeated.contains(&holder) {
                            fo_poison.remove(&(holder, k));
                        }
                        if old {
                            fo_old.insert((holder, k));
                        } else {
                            fo_old.remove(&(holder, k));
                        }
                    }
                    // The value claims a dynamic arena its provenance does not prove: no `fo` fact, and the read-back must not borrow
                    // the holder's protection (SP). Every object the holder may be is marked (a may-fact, so a weak write marks, and
                    // never clears); a holder that may be untracked marks the untracked key.
                    (_, None) if Self::claims_unproven(st, src.local, base) => {
                        for h in self.poison_sites(st, base, &class) {
                            fo_poison.insert((h, k));
                        }
                    }
                    _ => {}
                }
            }
        }
        // `h.f = a.child` / `Parent(a.child)`: a class value read straight out of another field (a projected source, never a bare
        // local) keeps the mark of the field it came from.
        if let (Some((base, k)), Some((from, fk)), false) = (Self::class_field(dst), Self::class_field(src), src.is_bare()) {
            if self.place_ty(dst).is_some_and(|t| self.is_class_value(t)) {
                if self.field_may_be_poisoned(st, from, &self.holder_class(src), fk) {
                    for h in self.poison_sites(st, base, &self.holder_class(dst)) {
                        fo_poison.insert((h, k));
                    }
                } else if let (Some(from_site), Some(to_site)) = (Self::site_of(st, from), Self::site_of(st, base)) {
                    // The source field has a proven owner and the destination is one exactly identified object: the owner (and whether it
                    // is an earlier instance) moves with the value, as for a bare local. `fo_write` already dropped the old fact.
                    if let Some(owner) = st.fo.get(&(from_site, fk)).copied() {
                        fo.insert((to_site, k), owner);
                        if st.fo_old.contains(&(from_site, fk)) {
                            fo_old.insert((to_site, k));
                        } else {
                            fo_old.remove(&(to_site, k));
                        }
                        if !repeated.contains(&to_site) {
                            fo_poison.remove(&(to_site, k));
                        }
                    }
                }
            }
        }
        (fo, alloc_seen, repeated, fo_old, fo_poison)
    }

    /// #470: the `fo_poison` site key for fields of untracked objects of one class (a hash of the class name; a collision only marks
    /// more). Real sites are below `TERM_SITE`.
    fn untracked_key(class: &Option<ClassKey>) -> u32 {
        let h = class.as_ref().map_or("", |c| &c.0).bytes().fold(0x811c_9dc5u32, |h, b| (h ^ u32::from(b)).wrapping_mul(0x0100_0193));
        0xC000_0000 | (h & 0x3FFF_FFFF)
    }

    /// #470: the sites a write of an unproven value into a field of `holder` marks, matching what `fo_write` invalidates: the one site of
    /// an exactly identified holder; otherwise every site `holder` may name, every site of the holder's class (all sites when the class
    /// is unknown) and the untracked objects of that class.
    fn poison_sites(&self, st: &S, holder: Local, class: &Option<ClassKey>) -> BTreeSet<u32> {
        if let Some(site) = Self::site_of(st, holder) {
            return BTreeSet::from([site]);
        }
        let mut out: BTreeSet<u32> = st.pts.get(&holder).into_iter().flatten().copied().filter(|s| *s != UNTRACKED).collect();
        out.extend(self.site_class.iter().filter(|(_, c)| class.as_ref().is_none_or(|k| *k == c.key)).map(|(s, _)| *s));
        out.insert(Self::untracked_key(class));
        out
    }

    /// #470: whether field `k` of an object `holder` may name could hold a value that was stored with an arena claim `pv` did not prove:
    /// the exactly identified site, else any site `pts` names, plus the untracked objects of the class when `holder` may be untracked
    /// or has no points-to set.
    fn field_may_be_poisoned(&self, st: &S, holder: Local, class: &Option<ClassKey>, k: u32) -> bool {
        if let Some(site) = Self::site_of(st, holder) {
            return st.fo_poison.contains(&(site, k));
        }
        let pts = st.pts.get(&holder).filter(|m| !m.is_empty());
        if pts.into_iter().flatten().any(|s| *s != UNTRACKED && st.fo_poison.contains(&(*s, k))) {
            return true;
        }
        // A holder that may be untracked (an alias loaded out of a field carries no points-to set) may be any object of its class,
        // tracked ones included: the same footprint as `fo_write`.
        pts.is_none_or(|m| m.contains(&UNTRACKED))
            && (st.fo_poison.contains(&(Self::untracked_key(class), k)) || self.site_class.iter().any(|(site, c)| class.as_ref().is_none_or(|x| *x == c.key) && st.fo_poison.contains(&(*site, k))))
    }

    /// #489: a stored value whose provenance is unproven (missing `pv`, empty `Pv`, `Many`, `pairs: None`, `poison: true`) or that claims
    /// a dynamic arena not provably equal to the holder's single current arena. Static/lexical storage (`pairs: Some({})`, `!poison`)
    /// on every reachable way is not a claim.
    fn claims_unproven(st: &S, l: Local, holder: Local) -> bool {
        if matches!(st.f.get(&l), Some(Own::Dyn(_))) {
            return true;
        }
        // Missing `pv`, empty `Pv` or `Many` is unproven (I1: absence of evidence is not evidence).
        let Some(value) = st.pv.get(&l).and_then(Pv::ways) else { return true };
        if value.iter().any(|a| a.poison || a.pairs.is_none()) {
            return true;
        }
        // Naming a dynamic arena (or an earlier instance of one) is a claim, unless it is provably the holder's own current arena on
        // every path. `pv` is a set of ways per local, not a relation between two locals, so the only relation it proves is: every way of
        // the value and every way of the holder names the same single arena, as a current instance. Anything else (several arenas,
        // an earlier instance, a way that names none beside one that names one) may be a mismatch on some path.
        let names_dyn = value.iter().any(|a| a.pairs.as_ref().is_some_and(|m| !m.is_empty()));
        if !names_dyn {
            return false;
        }
        let single = |v: &BTreeSet<Alt>| -> Option<Local> {
            let mut arena = None;
            for a in v {
                let m = a.pairs.as_ref()?;
                let (n, r) = m.iter().next().filter(|_| m.len() == 1)?;
                if matches!(r, Root::Old(_)) || arena.is_some_and(|x| x != *n) {
                    return None;
                }
                arena = Some(*n);
            }
            arena
        };
        // A holder with no known provenance may be in any arena: the value is a claim against it.
        let Some(holder_pv) = st.pv.get(&holder).and_then(Pv::ways).filter(|v| v.iter().all(|a| a.pairs.is_some())) else { return true };
        !(single(value).is_some() && single(value) == single(holder_pv))
    }

    /// #470: whether the owner `st.f` names for `l` is proven by the provenance of `l` as well, and if so whether it is an earlier
    /// instance. `None`: not proven, no fact may be built on it. A dynamic arena `n` needs a non-empty `pv` whose every way names
    /// exactly `{n}` (an empty set of pairs, an unproven way or another arena proves nothing about `n`); `Some(true)` when some
    /// way is an earlier instance, else `Some(false)` (the same condition `ident` calls `Cur`). Any other owner needs no dynamic
    /// arena (`owner_fact` already required the pairs to be empty, or `pv` to be missing).
    fn owner_instance(st: &S, l: Local, owner: Own) -> Option<bool> {
        // A value marked as unproven (`Alt::poison`) or `Many` proves no owner, whatever `st.f` and the other ways say.
        if st.pv.get(&l).is_some_and(|v| v.poisoned() || matches!(v, Pv::Many { .. })) {
            return None;
        }
        let Own::Dyn(n) = owner else { return Some(false) };
        let alts = st.pv.get(&l).and_then(Pv::ways)?;
        let exact = alts.iter().all(|a| a.pairs.as_ref().is_some_and(|m| m.len() == 1 && m.contains_key(&n)));
        exact.then(|| alts.iter().any(|a| a.pairs.iter().flatten().any(|(_, r)| matches!(r, Root::Old(_)))))
    }

    /// The argument local whose arena owns the buffer this body returns, at a `Return` in state `st` (#434): a new allocation
    /// (`Site`) of this body, unpublished and unconsumed, with no other name that could differ, owned by a parameter.
    fn returned_buf(&self, st: &S) -> Option<BufResult> {
        let r = self.body.ret;
        if !self.body.local(r).is_some_and(|l| self.is_buf(l.ty)) {
            return None;
        }
        let f = st.bufs.fact(r);
        // Forwarded: exactly the storage of one parameter, still live (`consumed` covers every relocation of a storage that may be
        // it). Anything else (`Unrecorded`, `Earlier`, `Empty`, several alternatives) is not an identity a caller can use.
        if let (Some(Store::Entry(i)), 1, false) = (f.alts.iter().next().copied(), f.alts.len(), st.bufs.name_dead(r)) {
            return Some(BufResult::Forwarded(i));
        }
        st.bufs.single_fresh(r)?;
        match Self::owner_fact(st, r)? {
            Own::Param(k) => self.arg_pos(k).map(BufResult::FreshIn),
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
                // A direct buffer argument handed to a callee with a `Forwarded` summary stays tracked: such a body relocates no
                // storage that may be a parameter's (its result would be consumed) and leaks none (`buf_leaves` held for it), and its
                // result takes the fact of the forwarded argument. Any other buffer reaching a call is not followed.
                Some(TermKind::Call { callee, args, .. }) => {
                    let fwd = matches!(self.sums.buf.get(callee), Some(BufResult::Forwarded(_)));
                    // Only a bare buffer local: an object that merely holds a buffer (`H { held: Buf }`) still leaks it.
                    let tracked = |a: &Operand| a.place().is_some_and(|p| self.buf_local(p).is_some() && self.place_ty(p).is_some_and(|t| self.is_buf(t)));
                    args.iter().any(|a| holds(a) && !(fwd && tracked(a)))
                }
                Some(TermKind::CallClosure { callee, args, .. }) => holds(callee) || args.iter().any(holds),
                _ => false,
            };
            stmt || term
        })
    }

    /// #467: what a call returning `Forwarded(i)` hands back, read before the result overwrites its destination: the fact and the
    /// owner of the actual argument, exactly as a plain copy of it (`copy`). Never a new `Site`, `born` entry or freshness.
    fn call_buf_forward(&self, st: &S, region: RegionId, t: &TermKind) -> Option<(Fact, Option<Own>)> {
        let TermKind::Call { callee, args, dest, ret_borrows, vec_method, .. } = t else { return None };
        if !dest.is_bare() || !ret_borrows.is_empty() || vec_method.is_some() || !self.body.local(dest.local).is_some_and(|l| self.is_buf(l.ty)) {
            return None;
        }
        let BufResult::Forwarded(i) = *self.sums.buf.get(callee)? else { return None };
        let p = args.get(i)?.place()?;
        if !self.place_ty(p).is_some_and(|ty| self.is_buf(ty)) {
            return None;
        }
        let fact = match self.buf_local(p) {
            Some(l) => st.bufs.copied(l),
            None => st.bufs.loaded(self.field_key(p)),
        };
        // The destination is redefined by the call: a field key based on it names the old object's field.
        Some((fact.rebased(dest.local), self.read(st, region, p)))
    }

    /// The owner of the buffer a call returns, when the callee's summary names an argument whose arena holds it.
    fn call_buf_owner(&self, st: &S, region: RegionId, t: &TermKind) -> Option<Own> {
        let TermKind::Call { callee, args, dest, ret_borrows, vec_method, .. } = t else { return None };
        if !dest.is_bare() || !ret_borrows.is_empty() || vec_method.is_some() || !self.body.local(dest.local).is_some_and(|l| self.is_buf(l.ty)) {
            return None;
        }
        let BufResult::FreshIn(idx) = *self.sums.buf.get(callee)? else { return None };
        let arg = self.buf_local(args.get(idx)?.place()?)?;
        // The argument's arena, as its *current* instance: a handle read before its arena was re-created owns nothing now.
        self.cur_owner(st, region, arg)
    }

    /// #426.1a: a returned `Ref` target as a summary fact. `FreshFree` needs a dynamic arena this body creates with
    /// `ArenaCreateDynamic { scoped: false }` and a result carried by the result sink (the `Rehome` protocol); the type,
    /// `RetOrigin::Fresh` or the mere absence of a `scoped` entry do not suffice.
    fn ref_target_of(&self, st: &S, o: Own) -> Option<RefTarget> {
        match o {
            Own::RefArg(i) => Some(RefTarget::Arg(i)),
            Own::Dyn(n) if self.unscoped.contains(&n) && st.carrier.get(&self.body.ret).is_some_and(|c| *c == ends::arena(Own::Sink)) => Some(RefTarget::FreshFree),
            _ => None,
        }
    }

    /// #482 (A): maps one `Own` target carried by a returned callable's `caps` to a caller-relative `RefTarget`.
    fn cap_target_of(&self, o: Own) -> Option<RefTarget> {
        match o {
            Own::RefArg(i) => Some(RefTarget::Arg(i)),
            Own::Dyn(n) if self.unscoped.contains(&n) => Some(RefTarget::FreshFree),
            Own::Root | Own::Fresh => Some(RefTarget::FreshFree),
            _ => None,
        }
    }

    /// #482 (A): the union of targets carried by a callee's returned callable; `None` when unproven.
    fn call_cap_target(&self, st: &S, t: &TermKind) -> Option<Tg> {
        let TermKind::Call { callee, args, dest, ret_borrows, vec_method, .. } = t else { return None };
        if !dest.is_bare() || !ret_borrows.is_empty() || vec_method.is_some() {
            return None;
        }
        let mut out = Tg::new();
        for r in self.sums.cap_results.get(callee)? {
            match r {
                RefTarget::Arg(i) => {
                    let arg = args.get(*i)?;
                    if arg.place().is_some_and(|p| self.place_ty(p).is_some_and(|t| self.tcx.is_managed_ref(t))) {
                        out.extend(self.op_targets(st, arg));
                    } else if let Some(p) = arg.place() {
                        let (c, opq) = self.place_caps_full(st, p);
                        if opq || self.place_param_opaque(st, p) {
                            return None;
                        }
                        out.extend(c);
                    }
                }
                RefTarget::FreshFree => {
                    out.insert(Own::Fresh);
                }
            }
        }
        Some(if self.sums.captures_refs_only.contains(callee) { out } else { rewritable(out) })
    }

    /// #482 (D): marks `seeds` and all object sites transitively reachable from them via `fobjs` as escaped.
    fn mark_escaped(&self, st: &mut S, seeds: impl IntoIterator<Item = u32>) {
        let mut work: Vec<u32> = seeds.into_iter().filter(|s| *s != UNTRACKED).collect();
        while let Some(s) = work.pop() {
            if !st.escaped_sites.insert(s) {
                continue;
            }
            for ((fs, _), next) in &st.fobjs {
                if *fs == s {
                    work.extend(next.iter().copied().filter(|ns| *ns != UNTRACKED && !st.escaped_sites.contains(ns)));
                }
            }
        }
    }

    fn site_field_id(&self, site: u32, index: u32) -> Option<FieldId> {
        Some(FieldId { class: self.site_class.get(&site)?.key.clone(), index })
    }

    fn fobjs_poisoned(&self, st: &S, site: u32, field: u32) -> bool {
        if st.fobjs_poison_sites.contains(&site) {
            return true;
        }
        if !st.escaped_sites.contains(&site) {
            return false;
        }
        let fid = self.site_field_id(site, field);
        st.fobjs_poison_all
            || st.fobjs_poison_closure
            || fid.is_some_and(|f| st.fobjs_poison_fields.contains(&f))
    }

    /// #482 (D): object allocation sites stored in class field `(base, k)`, if every site of `base` is tracked and unpoisoned.
    fn field_obj_sites(&self, st: &S, base: Local, k: u32) -> Option<BTreeSet<u32>> {
        let pts = tracked_pts(st, base)?;
        let mut out = BTreeSet::new();
        for s in pts {
            if st.unsure.contains(s) || self.fobjs_poisoned(st, *s, k) {
                return None;
            }
            let entry = st.fobjs.get(&(*s, k))?;
            if entry.contains(&UNTRACKED) {
                return None;
            }
            out.extend(entry.iter().copied());
        }
        (!out.is_empty()).then_some(out)
    }

    /// #482 (D): all `fcaps` matching field `k` (or all fields when `k` is `None`), used when a call may have moved
    /// existing closures between holders without introducing any new scoped `Ref` of this body.
    fn widened_fcaps(&self, st: &S, k: Option<u32>) -> Tg {
        let mut out = Tg::new();
        for ((_, fk), tg) in &st.fcaps {
            if k.is_none_or(|want| *fk == want) {
                out.extend(tg.iter().copied());
            }
        }
        out
    }

    /// #482 (A): collects exact `Ref` targets stored inside tracked object `l` and its nested objects; returns `Err`
    /// with the `Lex`/`DynamicScoped` obligations retained from `frefs` if any reachable site or `Ref` field is untracked,
    /// missing, or poisoned (never recovering positive target knowledge for other arenas).
    fn holder_ref_targets(&self, st: &S, l: Local) -> Result<Tg, Tg> {
        let Some(raw_pts) = st.pts.get(&l).filter(|m| !m.is_empty()) else {
            return Err(Tg::new());
        };
        let mut incomplete = raw_pts.contains(&UNTRACKED);
        let mut seen = BTreeSet::new();
        let mut work: Vec<u32> = raw_pts.iter().copied().filter(|s| *s != UNTRACKED).collect();
        let mut out = Tg::new();
        while let Some(s) = work.pop() {
            if !seen.insert(s) {
                continue;
            }
            if st.unsure.contains(&s) {
                incomplete = true;
            }
            let Some(class) = self.site_class.get(&s) else {
                incomplete = true;
                continue;
            };
            let Some(fields) = self.body.classes.get(&class.instance) else {
                incomplete = true;
                continue;
            };
            for (idx, &fty) in fields.iter().enumerate() {
                let k = idx as u32;
                let fid = FieldId { class: class.key.clone(), index: k };
                if self.tcx.is_managed_ref(fty) {
                    if st.frefs_untracked_all
                        || st.frefs_untracked_fields.contains(&fid)
                        || st.frefs_poison.contains(&(s, k))
                        || st.frefs_poison_sites.contains(&s)
                        || (st.escaped_sites.contains(&s) && (st.frefs_poison_all || st.frefs_poison_closure || st.frefs_poison_fields.contains(&fid)))
                    {
                        incomplete = true;
                    }
                    match st.frefs.get(&(s, k)) {
                        Some(t) => out.extend(t.iter().copied()),
                        None => incomplete = true,
                    }
                } else if self.tcx.holds_object(fty) && !self.tcx.is_callable(fty) {
                    if self.fobjs_poisoned(st, s, k) {
                        incomplete = true;
                    }
                    let Some(next) = st.fobjs.get(&(s, k)) else {
                        incomplete = true;
                        continue;
                    };
                    if next.contains(&UNTRACKED) {
                        incomplete = true;
                    }
                    work.extend(next.iter().copied().filter(|ns| *ns != UNTRACKED && !seen.contains(ns)));
                }
            }
        }
        if incomplete { Err(self.ref_obligations(&out)) } else { Ok(out) }
    }

    fn site_caps_poisoned(&self, st: &S, site: u32, k: u32, out: &mut Tg, opaque: &mut bool) {
        if let Some(tg) = st.fcaps_poison_sites.get(&site) {
            out.extend(tg.iter().copied());
        }
        if st.fcaps_opaque_sites.contains(&site) {
            *opaque = true;
        }
        if !st.escaped_sites.contains(&site) {
            return;
        }
        if st.fcaps_poison_all || st.fcaps_poison_closure {
            out.extend(self.widened_fcaps(st, None));
            if st.fcaps_poison_closure {
                out.extend(st.fcaps_closure_extra.iter().copied());
            }
        }
        if st.fcaps_opaque_all || st.fcaps_opaque_closure {
            *opaque = true;
        }
        if let Some(fid) = self.site_field_id(site, k) {
            if st.fcaps_poison_fields.contains(&fid) {
                out.extend(self.widened_fcaps(st, Some(k)));
            }
            if st.fcaps_opaque_fields.contains(&fid) {
                *opaque = true;
            }
        }
    }

    /// #482 (D/A): captured `Ref` targets and opacity read out of `p` (`h.cb`, `o.h.cb`, `o.h`, or a bare local).
    fn place_caps_full(&self, st: &S, p: &Place) -> (Tg, bool) {
        if p.is_bare() {
            return self.holder_caps_full(st, p.local);
        }
        let ty = self.place_ty(p);
        let is_callable_place = ty.is_none_or(|t| self.tcx.is_callable(t));
        let is_obj_place = !is_callable_place && ty.is_some_and(|t| self.tcx.holds_object(t) && !self.tcx.is_managed_ref(t));
        if !is_callable_place && !is_obj_place {
            return (Tg::new(), false);
        }
        let mut out = st.caps.get(&p.local).cloned().unwrap_or_default();
        let mut opaque = st.caps_opaque.contains(&p.local);
        let Some((&Proj::Field(last), prefix)) = p.proj.split_last() else {
            return (out, opaque);
        };
        let Some(raw_pts) = st.pts.get(&p.local).filter(|m| !m.is_empty()) else {
            if st.fcaps_poison_all || st.fcaps_poison_closure {
                out.extend(self.widened_fcaps(st, None));
                if st.fcaps_poison_closure {
                    out.extend(st.fcaps_closure_extra.iter().copied());
                }
            }
            if st.fcaps_opaque_all || st.fcaps_opaque_closure {
                opaque = true;
            }
            return (out, opaque);
        };
        let has_untracked = raw_pts.contains(&UNTRACKED);
        let mut sites: BTreeSet<u32> = raw_pts.iter().copied().filter(|s| *s != UNTRACKED).collect();
        for step in prefix {
            match step {
                Proj::Deref => {}
                Proj::Field(i) => {
                    let mut next = BTreeSet::new();
                    for s in &sites {
                        if self.fobjs_poisoned(st, *s, *i) {
                            let (hc, ho) = self.holder_caps_full(st, p.local);
                            out.extend(hc);
                            out.extend(self.widened_fcaps(st, None));
                            return (out, opaque || ho || true);
                        }
                        match st.fobjs.get(&(*s, *i)) {
                            Some(entry) => {
                                next.extend(entry.iter().copied().filter(|ns| *ns != UNTRACKED));
                            }
                            None => {
                                let (hc, ho) = self.holder_caps_full(st, p.local);
                                out.extend(hc);
                                return (out, opaque || ho);
                            }
                        }
                    }
                    sites = next;
                }
                _ => return (out, opaque),
            }
        }
        if is_callable_place {
            for s in sites {
                opaque |= st.unsure.contains(&s);
                if let Some(tg) = st.fcaps.get(&(s, last)) {
                    out.extend(tg.iter().copied());
                }
                if st.fcaps_opaque.contains(&(s, last)) {
                    opaque = true;
                }
                self.site_caps_poisoned(st, s, last, &mut out, &mut opaque);
            }
        } else {
            // Projected holder (`o.h`): walk the target object's own sites and nested fields.
            let mut next = BTreeSet::new();
            for s in sites {
                if self.fobjs_poisoned(st, s, last) {
                    out.extend(self.widened_fcaps(st, None));
                    return (out, true);
                }
                match st.fobjs.get(&(s, last)) {
                    Some(entry) => {
                        next.extend(entry.iter().copied().filter(|ns| *ns != UNTRACKED));
                    }
                    None => {}
                }
            }
            let (hc, ho) = self.sites_caps_full(st, next);
            out.extend(hc);
            opaque |= ho;
        }
        if has_untracked {
            if st.fcaps_poison_all || st.fcaps_poison_closure {
                out.extend(self.widened_fcaps(st, None));
                if st.fcaps_poison_closure {
                    out.extend(st.fcaps_closure_extra.iter().copied());
                }
            }
            if st.fcaps_opaque_all || st.fcaps_opaque_closure {
                opaque = true;
            }
            opaque |= st.fcaps_opaque_fields.iter().any(|f| f.index == last);
        }
        (out, opaque)
    }

    /// #482 (A): whether `p` may carry an opaque closure/holder inherited from a parameter or call result.
    /// Does not trigger `leaves_body`, but forces `cap_results` and `call_cap_target` to fail closed.
    fn place_param_opaque(&self, st: &S, p: &Place) -> bool {
        if st.caps_param_opaque.contains(&p.local) || st.fcaps_param_opaque_all {
            return true;
        }
        let Some((&Proj::Field(last), prefix)) = p.proj.split_last() else {
            return false;
        };
        let Some(raw_pts) = st.pts.get(&p.local).filter(|m| !m.is_empty()) else {
            return false;
        };
        let has_untracked = raw_pts.contains(&UNTRACKED);
        let mut sites: BTreeSet<u32> = raw_pts.iter().copied().filter(|s| *s != UNTRACKED).collect();
        for step in prefix {
            match step {
                Proj::Deref => {}
                Proj::Field(i) => {
                    let mut next = BTreeSet::new();
                    for s in &sites {
                        if let Some(entry) = st.fobjs.get(&(*s, *i)) {
                            if entry.contains(&UNTRACKED) {
                                return true;
                            }
                            next.extend(entry.iter().copied().filter(|ns| *ns != UNTRACKED));
                        } else {
                            return true;
                        }
                    }
                    sites = next;
                }
                _ => return true,
            }
        }
        for s in sites {
            if st.fcaps_param_opaque.contains(&(s, last)) {
                return true;
            }
            if let Some(entry) = st.fobjs.get(&(s, last)) {
                if entry.contains(&UNTRACKED) {
                    return true;
                }
            }
            if let Some(fid) = self.site_field_id(s, last) {
                if st.fcaps_param_opaque_fields.contains(&fid) {
                    return true;
                }
            }
        }
        has_untracked && st.fcaps_param_opaque_fields.iter().any(|f| f.index == last)
    }

    fn sites_caps_full(&self, st: &S, initial: BTreeSet<u32>) -> (Tg, bool) {
        let mut out = Tg::new();
        let mut opaque = false;
        let mut seen = BTreeSet::new();
        let mut work: Vec<u32> = initial.into_iter().filter(|s| *s != UNTRACKED).collect();
        while let Some(s) = work.pop() {
            if !seen.insert(s) {
                continue;
            }
            opaque |= st.unsure.contains(&s);
            if let Some(tg) = st.fcaps_poison_sites.get(&s) {
                out.extend(tg.iter().copied());
            }
            if st.fcaps_opaque_sites.contains(&s) {
                opaque = true;
            }
            if st.escaped_sites.contains(&s) {
                if st.fcaps_poison_all || st.fcaps_poison_closure {
                    out.extend(self.widened_fcaps(st, None));
                    if st.fcaps_poison_closure {
                        out.extend(st.fcaps_closure_extra.iter().copied());
                    }
                }
                if st.fcaps_opaque_all || st.fcaps_opaque_closure {
                    opaque = true;
                }
                if let Some(class) = self.site_class.get(&s) {
                    for f in &st.fcaps_poison_fields {
                        if f.class == class.key {
                            out.extend(self.widened_fcaps(st, Some(f.index)));
                        }
                    }
                    if st.fcaps_opaque_fields.iter().any(|f| f.class == class.key) {
                        opaque = true;
                    }
                    if st.fobjs_poison_all || st.fobjs_poison_closure || st.fobjs_poison_fields.iter().any(|f| f.class == class.key) {
                        out.extend(self.widened_fcaps(st, None));
                        if st.fobjs_poison_closure {
                            out.extend(st.fcaps_closure_extra.iter().copied());
                        }
                        opaque = true;
                    }
                }
            }
            for ((fs, _), tg) in &st.fcaps {
                if *fs == s {
                    out.extend(tg.iter().copied());
                }
            }
            for (fs, _) in &st.fcaps_opaque {
                if *fs == s {
                    opaque = true;
                }
            }
            for ((fs, _), next) in &st.fobjs {
                if *fs == s {
                    for ns in next {
                        if *ns != UNTRACKED && !seen.contains(ns) {
                            work.push(*ns);
                        }
                    }
                }
            }
        }
        (out, opaque)
    }

    /// #482 (D/A): captured `Ref` targets and opacity carried by a whole local `l`.
    /// Always walks known sites even when `UNTRACKED` is mixed in (Finding 6).
    fn holder_caps_full(&self, st: &S, l: Local) -> (Tg, bool) {
        let mut out = st.caps.get(&l).cloned().unwrap_or_default();
        let mut opaque = st.caps_opaque.contains(&l);
        if !self.addressed.is_empty() {
            let (reached, hidden) = self.addr_reached(st, l);
            out.extend(reached);
            opaque |= hidden;
        }
        let Some(raw_pts) = st.pts.get(&l).filter(|m| !m.is_empty()) else {
            return (out, opaque);
        };
        let has_untracked = raw_pts.contains(&UNTRACKED);
        let (sc, so) = self.sites_caps_full(st, raw_pts.clone());
        out.extend(sc);
        opaque |= so;
        if has_untracked {
            if st.fcaps_poison_all || st.fcaps_poison_closure {
                out.extend(self.widened_fcaps(st, None));
                if st.fcaps_poison_closure {
                    out.extend(st.fcaps_closure_extra.iter().copied());
                }
            }
            if st.fcaps_opaque_all || st.fcaps_opaque_closure {
                opaque = true;
            }
        }
        (out, opaque)
    }

    /// #482 (D/A): records captured `Ref` targets and opacity stored into `dst`. Known class-field sites write only
    /// `fcaps[(site, k)]`; untracked or mixed bases fall back to `holders_of`.
    fn store_caps_with_param(&self, st: &mut S, dst: &Place, caps: &Tg, opaque: bool, param_opaque: bool, gens: &mut Vec<Gen>) {
        if caps.is_empty() && !opaque && !param_opaque {
            return;
        }
        if dst.is_bare() || self.deref_class_handle_slot(dst).is_some() {
            gens.push(Gen { caps: (!caps.is_empty()).then(|| caps.clone()), caps_opaque: opaque, caps_param_opaque: param_opaque, ..Gen::new(dst.local) });
            return;
        }
        let mut fell_back = true;
        if let Some((base, k)) = Self::class_field(dst) {
            if let Some(raw_pts) = st.pts.get(&base).filter(|m| !m.is_empty()) {
                let has_untracked = raw_pts.contains(&UNTRACKED);
                for s in raw_pts.iter().copied().filter(|s| *s != UNTRACKED).collect::<Vec<_>>() {
                    if !caps.is_empty() {
                        st.fcaps.entry((s, k)).or_default().extend(caps.iter().copied());
                    }
                    if opaque {
                        st.fcaps_opaque.insert((s, k));
                    }
                    if param_opaque {
                        st.fcaps_param_opaque.insert((s, k));
                    }
                }
                fell_back = has_untracked;
            }
        }
        if fell_back {
            if opaque {
                if let Some(fid) = class_field_id(self.body, self.tcx, self.sums, dst) {
                    st.fcaps_opaque_fields.insert(fid);
                } else {
                    st.fcaps_opaque_all = true;
                }
            }
            if param_opaque {
                if let Some(fid) = class_field_id(self.body, self.tcx, self.sums, dst) {
                    st.fcaps_param_opaque_fields.insert(fid);
                } else {
                    st.fcaps_param_opaque_all = true;
                }
            }
            gens.extend(self.holders_of(dst.local).into_iter().map(|l| Gen { caps: (!caps.is_empty()).then(|| caps.clone()), caps_opaque: opaque, caps_param_opaque: param_opaque, ..Gen::new(l) }));
        }
    }

    /// #426.1a: the union of the targets of the arguments a callee's `Ref` result may come from; `None` when unproven.
    fn call_ref_target(&self, st: &S, t: &TermKind) -> Option<Tg> {
        let TermKind::Call { callee, args, dest, ret_borrows, vec_method, .. } = t else { return None };
        if !dest.is_bare() || !ret_borrows.is_empty() || vec_method.is_some() {
            return None;
        }
        let mut out = Tg::new();
        for r in self.sums.ref_results.get(callee)? {
            match r {
                // `op_targets`: a `None` literal has no target, a place nobody proved stays unknown.
                RefTarget::Arg(i) => out.extend(self.op_targets(st, args.get(*i)?)),
                RefTarget::FreshFree => {
                    out.insert(Own::Fresh);
                }
            }
        }
        Some(out)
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

    fn pv_consistent(st: &S, l: Local, o: Own) -> bool {
        st.pv.get(&l).is_none_or(|pv| match pv {
            Pv::Ways(alts) => alts.iter().all(|a| match (&a.pairs, o) {
                (Some(m), Own::Dyn(n)) => m.keys().all(|k| *k == n),
                (Some(m), _) => m.is_empty(),
                // Unproven provenance proves no owner: the result sink is where the callee was told to allocate, nothing more.
                (None, _) => false,
            }),
            Pv::Many { .. } => false,
        })
    }

    /// The arenas a `Ref` operand may point into. A constant is an absent reference; anything not tracked is unknown.
    fn op_targets(&self, st: &S, op: &Operand) -> Tg {
        op.place().map_or_else(Tg::new, |p| self.place_targets(st, p))
    }

    /// The arenas a `Ref` read from `p` may point into. #530, narrowing (RFC 0008 §17.1): an unknown target of an *adaptive* `Ref` is no
    /// scoped arena of this body as long as nothing may have made such a `Ref` (`adap_open`); an `ArenaRef` may point anywhere. After that a
    /// `NotScoped` found before still holds for a value in a local, but a field, or a variable a closure has the address of, may have another now.
    fn place_targets(&self, st: &S, p: &Place) -> Tg {
        let mut tg = self.tracked_targets(st, p);
        let held = || p.is_bare() && !self.by_address.contains(&p.local) && self.body.local(p.local).is_some_and(|d| d.kind != LocalKind::Arg);
        if st.adap_open {
            return if held() { tg } else { rewritable(tg) };
        }
        if self.place_ty(p).is_some_and(|t| self.tcx.is_adap_ref(t)) && tg.remove(&Own::AnyScoped) {
            tg.insert(Own::NotScoped);
        }
        tg
    }

    /// `Lex` and `DynamicScoped` obligations kept even after a field is poisoned (never a positive target proof).
    fn ref_obligations(&self, tg: &Tg) -> Tg {
        tg.iter().copied().filter(|&o| matches!(o, Own::Lex(_)) || matches!(o, Own::Dyn(n) if self.scoped.contains_key(&n))).collect()
    }

    fn tracked_targets(&self, st: &S, p: &Place) -> Tg {
        if p.is_bare() && self.is_ref_local(p.local) {
            return st.refs.get(&p.local).cloned().unwrap_or_else(unknown);
        }
        // #482 (B): a `Ref` read from a class field whose allocation sites all have proven stored targets.
        if let Some((base, k)) = Self::class_field(p).filter(|_| self.place_ty(p).is_some_and(|t| self.tcx.is_managed_ref(t))) {
            let fid = class_field_id(self.body, self.tcx, self.sums, p);
            let Some(raw_pts) = st.pts.get(&base).filter(|m| !m.is_empty()) else {
                return unknown();
            };
            let mut poisoned = raw_pts.contains(&UNTRACKED)
                || st.frefs_untracked_all
                || fid.as_ref().is_some_and(|f| st.frefs_untracked_fields.contains(f));
            let mut out = Tg::new();
            for s in raw_pts.iter().filter(|s| **s != UNTRACKED) {
                if st.unsure.contains(s)
                    || st.frefs_poison.contains(&(*s, k))
                    || st.frefs_poison_sites.contains(s)
                    || (st.escaped_sites.contains(s)
                        && (st.frefs_poison_all || st.frefs_poison_closure || fid.as_ref().is_some_and(|f| st.frefs_poison_fields.contains(f))))
                {
                    poisoned = true;
                }
                match st.frefs.get(&(*s, k)) {
                    Some(t) => out.extend(t.iter().copied()),
                    None => poisoned = true,
                }
            }
            if poisoned {
                let mut lost = unknown();
                lost.extend(self.ref_obligations(&out));
                return lost;
            }
            return out;
        }
        unknown()
    }

    /// #530, establishment (RFC 0008 §17.1): an operation makes an adaptive `Ref` into one of `tg` out of something that is not one. A
    /// scoped arena of this body among them breaks I5'.
    fn establish(&self, st: &mut S, tg: &Tg, what: &str, rep: &mut Report, si: usize) {
        for t in tg.iter().filter(|t| matches!(t, Own::Dyn(n) if self.scoped.contains_key(n))) {
            rep(Some(si), format!("I5': {what}: an adaptive Ref is made into scoped arena {t:?}"));
        }
        self.adapt(st, tg);
    }

    /// #530: an adaptive `Ref` into one of `tg` may exist from here on. A target that may be a scoped arena of this body opens the state:
    /// nothing is rejected for it, and no adaptive target is narrowed any more. An arena of a caller is that caller's to judge.
    fn adapt(&self, st: &mut S, tg: &Tg) {
        st.adap_open |= tg.contains(&Own::AnyScoped) || !self.expand(tg).is_empty();
        let adapts = &mut self.cur.borrow_mut().fx.adapts;
        for t in tg {
            match t {
                Own::Param(l) => adapts.insert(self.arg_pos(*l)),
                Own::RefArg(i) => adapts.insert(Some(*i)),
                Own::Sink | Own::CallerParent | Own::AnyScoped | Own::SlotHome(_) => adapts.insert(None),
                // An arena of this body's own, or one an adaptive `Ref` or a callee's free arena already stood for.
                Own::Empty | Own::Lex(_) | Own::Dyn(_) | Own::Root | Own::Fresh | Own::NotScoped => false,
            };
        }
    }

    /// #530: what a call may make an adaptive `Ref` into, as arenas of this body.
    fn call_adapts(&self, st: &S, region: RegionId, t: &TermKind) -> Tg {
        let (known, args) = match t {
            TermKind::Call { callee, args, .. } => (self.sums.adapts.get(callee), args),
            TermKind::CallClosure { .. } if self.sums.closures_keep => return Tg::new(),
            _ => return unknown(),
        };
        let Some(known) = known else { return unknown() };
        let mut out = Tg::new();
        for arg in known {
            match arg.and_then(|i| args.get(i)).map(Operand::place) {
                Some(Some(p)) if self.place_ty(p).is_some_and(|t| self.tcx.is_managed_ref(t)) => out.extend(self.place_targets(st, p)),
                Some(Some(p)) if st.placed.contains(&p.local) && p.is_bare() => out.extend(self.target_of_arena(&ArenaTarget::ObjectArena(p.local), region, st)),
                Some(None) => {} // A constant is in no arena.
                _ => out.extend(unknown()),
            }
        }
        out
    }

    /// What is recorded for `l`. No fact is unknown, not "no obligations".
    fn ends_of(st: &S, l: Local) -> Ends {
        st.carrier.get(&l).cloned().unwrap_or_else(unknown_end)
    }

    /// The owners whose kind a `Ref` read from `p` may carry. A variable or value slot is in its region's arena.
    fn carriers_of(&self, st: &S, p: &Place) -> Ends {
        if !p.is_bare() {
            // The kind of a handle in a field is that of the object's arena, and a handle without a lease ends with the object.
            let mut c = Self::contained_base(p).and_then(|b| st.f.get(&b).copied()).map_or_else(unknown_end, ends::arena);
            c.extend(self.object_ends(st, p));
            return c;
        }
        let mut c = Self::ends_of(st, p.local);
        if let Some(d) = self.body.local(p.local).filter(|d| matches!(d.kind, LocalKind::Var | LocalKind::Val) && self.tcx.is_managed_ref(d.ty)) {
            c.insert(End::Arena(self.eff(d.region)));
        }
        c
    }

    /// The last object on the way to `p` that is not the one in the variable `p` starts from: a class handle in a field, a payload or an
    /// element leads to an object that may be somewhere else (`materialize` passes it through). So may an array behind a field.
    fn inner_object(&self, p: &Place) -> Option<Place> {
        let to = |n: usize| Place { local: p.local, proj: p.proj[..n].to_vec() };
        let step = |n: &usize| !matches!(p.proj[n - 1], Proj::Deref) || self.place_ty(&to(n - 1)).is_none_or(|t| self.tcx.is_managed_ref(t));
        (1..=p.proj.len()).rev().filter(step).map(to).find(|q| self.place_ty(q).is_none_or(|t| self.is_class_value(t) || self.tcx.is_array(self.tcx.deref_ty(t))))
    }

    /// Whose end may end the object that `p` names, or that has the handle in `p` (#591): what it was made or read from, and its arena, of the
    /// instance it is in. The owner is no reason to leave the rest out: for a payload it is the region of the `when`. What is not proven
    /// ends with the variable, as for a `Ref` variable: an object is taken to live as long as the variable it is reached from, the front
    /// end's rule (`mir::escape`, #578).
    fn object_ends(&self, st: &S, p: &Place) -> Ends {
        // Arenas whose end `outlives` looks for, or that the body cannot see end. A root that keeps a dynamic arena now is no promise for
        // later: what counts is who ends the chain of roots.
        let named = |o: &Own| matches!(o, Own::Lex(_) | Own::Root | Own::Sink | Own::CallerParent | Own::Param(_) | Own::SlotHome(_));
        let kept = |q: &Place| match self.proven_place_owner(st, q)? {
            o @ Own::Dyn(n) => Self::chain(st, n, &mut BTreeSet::new()).filter(|last| last.iter().all(named)).map(|last| ends::arenas(last.into_iter().chain([o]))),
            o => named(&o).then(|| ends::arena(o)),
        };
        let (own, made_from) = (kept(&Place::local(p.local)), st.carrier.get(&p.local));
        let inner = self.inner_object(p).as_ref().map(kept);
        let unproven = own.is_none() && made_from.is_none() || inner.as_ref().is_some_and(Option::is_none);
        let mut c: Ends = own.into_iter().chain(made_from.cloned()).chain(inner.flatten()).flatten().collect();
        if c.remove(&End::Arena(Own::AnyScoped)) || unproven {
            c.extend(self.body.local(p.local).map(|d| End::Arena(self.eff(d.region))));
        }
        c
    }

    /// One use of a handle, or of a closure that may have captured one (#591): is the observation it was read under over? A slot in an object, or
    /// behind a borrow, is read there, so any use needs the object. A variable or a temporary is there itself: only what goes on to the target
    /// needs that (`goes_to_target`). Whether an object itself may still be read is SP's question, on proofs of its own.
    fn needs_kept(&self, st: &S, u: Use<'_>, looks: bool, rep: &mut Report, si: Option<usize>) {
        let p = match u {
            Use::Op(op) => op.place(),
            Use::Read(p) | Use::Consume(p) => Some(p),
            Use::Def(p) => Some(p).filter(|p| !p.is_bare()),
            _ => None,
        };
        let handle = |p: &&Place| self.place_ty(p).map(|t| self.tcx.deref_ty(t)).is_some_and(|t| self.tcx.is_managed_ref(t) || self.tcx.is_callable(t));
        let Some(p) = p.filter(|p| looks || !p.is_bare()).filter(handle) else { return };
        let ends = if p.is_bare() { Self::ends_of(st, p.local) } else { self.object_ends(st, p) };
        for o in ends.iter().filter_map(|e| if let End::Gone(o) = e { Some(o) } else { None }) {
            rep(si, format!("`{p:?}` is read after observation _{} ended, and nothing else is known to keep it", o.0));
        }
    }

    /// The observation in slot `o` ends (`how`): no temporary may still depend on it, and what a variable got from it is no longer kept.
    fn end_observation(st: &mut S, o: Local, how: &str, rep: &mut Report, si: usize) {
        for (l, lease) in &mut st.live {
            if lease.carrier.contains(&End::Pin(o)) {
                rep(Some(si), format!("Ref temporary _{} was read under observation _{} and outlives {how}", l.0, o.0));
            }
            ends::end_pin(&mut lease.carrier, o);
        }
        st.carrier.values_mut().for_each(|c| ends::end_pin(c, o));
    }

    /// Whether arena `c` outlives a holder that lives in `region`: it is not destroyed before the holder is.
    fn outlives_holder(&self, c: Own, region: RegionId) -> bool {
        match c {
            Own::Lex(x) => self.nested(region, x),
            Own::Dyn(_) => self.scoped_parent(c).is_some_and(|q| self.nested(region, q)),
            Own::AnyScoped | Own::NotScoped => false,
            _ => true,
        }
    }

    /// Whether the arena operand `a` provably names the *current* instance of its arena, which is the only instance `S::older`
    /// orders. An object read from an earlier instance (`Ident::Old`), or one whose pointer facts cannot say, is not: an
    /// owner or target without pv facts and an owner from `fv` lose their fact when the arena is created again.
    fn names_current_instance(&self, st: &S, a: &ArenaTarget, region: RegionId) -> bool {
        let (ArenaTarget::ObjectArena(l) | ArenaTarget::Home(l)) = a else { return true };
        match self.ident(a, region, st) {
            Ident::Cur(_) => true,
            Ident::Old(_) => false,
            Ident::Unknown if st.fv_old.contains(l) => false,
            Ident::Unknown => !st.pv.contains_key(l) || (Self::owner_fact(st, *l).is_none() && Self::field_owner_fact(st, *l).is_some()),
        }
    }

    /// The dynamic arenas whose earlier instance the `Ref` operand `op` may still name (`ref_old`), as targets.
    fn old_targets(st: &S, op: &Operand) -> Tg {
        op.place().filter(|p| p.is_bare()).and_then(|p| st.ref_old.get(&p.local)).map(|ns| ns.iter().map(|n| Own::Dyn(*n)).collect()).unwrap_or_default()
    }

    /// L0 and I1 (RFC 5.1, 5.3) for a lease that is counted whatever the arena order (`RegisterStrongRoot`): the owner
    /// is not the target, and a dynamic owner is older than its target. Free and scoped targets alike. An ordinary
    /// `Ref` operation with owner == target is an uncounted `RefKind::Arena` and is not checked here.
    fn counted_order(&self, st: &S, owner: Option<Own>, target: Own, what: &str, rep: &mut Report, si: Option<usize>) {
        if owner == Some(target) {
            rep(si, format!("Conf: {what}: L0, {target:?} holds a counted lease on itself"));
        } else if let Some(o @ Own::Dyn(_)) = owner {
            let older = st.created.contains(&target) && st.older.get(&target).is_some_and(|x| x.contains(&o));
            if !older {
                rep(si, format!("Conf: {what}: I1, counted lease {o:?} -> {target:?} is not proven to go from an older arena to a newer one"));
            }
        }
    }

    /// Conf (RFC 5.4) for a lease `owner -> targets`. `classified`: the lease comes from an ordinary `Ref` operation,
    /// which is `Weak` (not counted) when the owner is the newer arena (5.2) and `Arena` when it is the target itself.
    /// `RegisterStrongRoot` is counted whatever the order, so it gets neither exemption; neither does an `adaptive` op, whose
    /// newer owner is a counted `Back` (RFC 0008 §5.2).
    /// `owner_cur`/`old`: the order facts describe current instances, so the exemptions need an owner operand that names the
    /// current instance and targets that are not (or may not be) an earlier one; `AnyScoped` expands to arenas no single one of
    /// which is proven to be the target.
    #[allow(clippy::too_many_arguments)]
    fn conf(&self, st: &S, owner: Option<Own>, owner_cur: bool, targets: &Tg, old: &Tg, what: &str, classified: bool, rep: &mut Report, si: Option<usize>) {
        let known = owner_cur && !targets.contains(&Own::AnyScoped);
        for t in self.expand(targets) {
            let Some(q) = self.scoped_parent(t) else { continue };
            if classified && known && !old.contains(&t) {
                if owner == Some(t) {
                    continue;
                }
                if owner.is_some_and(|o| st.created.contains(&o) && st.older.get(&o).is_some_and(|x| x.contains(&t))) {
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
    fn outlives(&self, target: &Tg, carrier: &Ends, r: RegionId) -> Option<String> {
        for t in self.expand(target) {
            if self.scoped_parent(t).is_some_and(|q| self.nested(q, r)) {
                return Some(format!("outlives the lexical parent (r{}) of its DynamicScoped target {t:?}", r.0));
            }
        }
        if let Some(t) = target.iter().find(|o| matches!(o, Own::Lex(x) if self.nested(*x, r))) {
            return Some(format!("outlives its target arena {t:?}"));
        }
        carrier.iter().find_map(|e| match e {
            End::Arena(c @ Own::Lex(x)) if self.nested(*x, r) => Some(format!("outlives the arena {c:?} whose kind it carries")),
            _ => None,
        })
    }

    /// Region `r` ends (`reset`: its arena is cleared and reused).
    fn close(&self, st: &mut S, r: RegionId, reset: bool, rep: &mut Report, si: usize) {
        let what = if reset { "reset" } else { "end" };
        for (l, ls) in &st.live {
            if let Some(m) = self.outlives(&ls.target, &ls.carrier, r) {
                rep(Some(si), format!("Ref temporary _{} {m} at the {what} of r{}", l.0, r.0));
            }
        }
        // The handle in the return slot is handed out of every region.
        let ret = self.body.ret;
        if let Some(m) = st.carrier.get(&ret).filter(|_| self.is_ref_local(ret)).and_then(|c| self.outlives(&Tg::new(), c, r)) {
            rep(Some(si), format!("the returned Ref {m} at the {what} of r{}", r.0));
        }
        let ending: Vec<Local> = st.obs.iter().filter(|(_, o)| o.born.iter().any(|b| self.nested(*b, r)) || o.st.iter().any(|s| matches!(s, ObsSt::Registered(a) if self.dies_with(*a, r)))).map(|(l, _)| *l).collect();
        for o in ending {
            Self::end_observation(st, o, &format!("it at the {what} of r{}", r.0), rep, si);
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
                if let Some(m) = self.outlives(&o.target, &Ends::new(), r) {
                    rep(Some(si), format!("observation _{} {m} at the {what} of r{}", l.0, r.0));
                }
            }
        }
        st.registered.retain(|_, q| !self.nested(*q, r));
        st.registered_all.retain(|_, q| !self.nested(*q, r));
        st.rooted.retain(|_, o| !self.dies_with(*o, r));
        // A class value's owner that ends with the region is no evidence after it (`fo` is cleared by `fo_transfer`).
        st.fv.retain(|_, o| !self.dies_with(*o, r));
        if !st.homed.is_empty() {
            st.homed.retain(|_, h| !st.f.get(h).is_some_and(|o| self.dies_with(*o, r)));
        }
        // A pointer whose arena was rooted by an owner that dies here is no longer protected on those paths.
        for pv in st.pv.values_mut() {
            pv.map_ways(|mut alt| {
                for root in alt.pairs.iter_mut().flat_map(|m| m.values_mut()) {
                    if matches!(root, Root::By(os) | Root::Old(Some(os)) if os.iter().any(|o| self.dies_with(*o, r))) {
                        *root = if matches!(root, Root::Old(_)) { Root::Old(None) } else { Root::Unrooted };
                    }
                }
                alt
            });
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
        let gone: BTreeSet<Own> = st
            .created
            .iter()
            .chain(st.older.keys())
            .chain(st.older.values().flat_map(|s| s.iter()))
            .copied()
            .filter(|o| self.dies_with(*o, r))
            .collect();
        for o in gone {
            st.end_instance(o);
        }
    }

    // --- transfer ---

    pub(super) fn push_env_err(&self, stmt: Option<usize>, message: String, note: String) {
        self.cur.borrow_mut().env_errs.push((stmt, message, note));
    }

    /// Analyses one block and returns the effects, audit and `Return` summary produced from its entry state.
    fn block(&self, bi: usize, st: &mut S, rep: &mut Report) -> BlockOut {
        *self.cur.borrow_mut() = BlockOut { audit: self.collect_audit.then(BlockAudit::default), ..BlockOut::default() };
        self.block_body(bi, st, rep);
        std::mem::take(&mut *self.cur.borrow_mut())
    }

    fn block_body(&self, bi: usize, st: &mut S, rep: &mut Report) {
        let block = &self.body.blocks[bi];
        count!(stmts, block.stmts.len());
        let env_on = self.env_active();
        for (si, s) in block.stmts.iter().enumerate() {
            let e = if env_on { self.env_stmt(st, s, si, rep) } else { None };
            self.stmt(st, s, self.site_base[bi] + si as u32, si, rep);
            if let Some((l, e)) = e {
                st.envs.insert(l, std::rc::Rc::new(e));
            }
        }
        let Some(t) = &block.term else { return };
        let e = if env_on { self.env_term(st, t, rep) } else { Vec::new() };
        self.term_body(bi, st, t, rep);
        for (l, e) in e {
            st.envs.insert(l, std::rc::Rc::new(e));
        }
    }

    fn term_body(&self, bi: usize, st: &mut S, t: &Terminator, rep: &mut Report) {
        let mut defs = Vec::new();
        let (mut tdef, mut tcons) = (Vec::new(), Vec::new());
        t.kind.walk(&mut |u| self.collect(u, &mut defs, &mut tdef, &mut tcons));
        t.kind.walk(&mut |u| self.needs_kept(st, u, true, rep, None));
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
        // #489: precise interprocedural class-field invalidation. Absent/unknown summary clears `fo` and sets poison so even
        // fields without a prior `fo` entry fail closed after the call.
        if t.kind.is_call() && self.collect_audit {
            match &t.kind {
                TermKind::Call { callee, args, hidden, dest, .. } => {
                    let arg_owners = args.iter().map(|op| op.place().and_then(|p| self.proven_place_owner(st, p))).collect();
                    let sink_owner = hidden.last().and_then(|target| match self.ident(target, t.region, st) {
                        Ident::Cur(o) => Some(o),
                        _ => None,
                    });
                    if let Some(a) = &mut self.cur.borrow_mut().audit {
                        a.has_unknown_call |= self.sums.field_effects_ref(callee).is_none();
                        a.has_unclassified_write |= !dest.is_bare();
                        a.calls.push((callee.clone(), arg_owners, sink_owner));
                    }
                }
                TermKind::CallClosure { .. } => {
                    if let Some(a) = &mut self.cur.borrow_mut().audit {
                        a.has_call_closure = true;
                    }
                }
                _ => {}
            }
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
            // A buffer handed to a callee is used there: a relocated one is rejected like any other use.
            if let Some(p) = a.place().filter(|p| self.place_ty(p).is_some_and(|t| self.is_buf(t))) {
                if self.is_dead(st, p) {
                    rep(None, format!("T1: `_{}` is passed to a call but names a buffer whose storage may have been relocated by a grow", p.local.0));
                }
            }
        }
        // #440 case 4: a callee that may write fields may replace what a revived place names; its arguments were read before.
        if !term_preserves_fields(&t.kind, self.sums) {
            st.bufs.invalidate_revived_fields();
        }
        // Field invalidation and `escaped_sites` updates run AFTER checking the call's own arguments so a call never poisons its own `leaves_body` check (#482).
        if t.kind.is_call() {
            let mut arg_sites = Vec::new();
            for a in args {
                if let Some(p) = a.place() {
                    if p.is_bare() {
                        if let Some(pts) = st.pts.get(&p.local) {
                            arg_sites.extend(pts.iter().copied());
                        }
                    } else if let Some((base, k)) = Self::class_field(p) {
                        if let Some(sites) = self.field_obj_sites(st, base, k) {
                            arg_sites.extend(sites);
                        }
                    }
                }
            }
            self.mark_escaped(st, arg_sites.iter().copied());
            let adapted = self.call_adapts(st, t.region, &t.kind);
            self.adapt(st, &adapted);
            if let TermKind::CallClosure { callee, .. } = &t.kind {
                let callee_local_env = callee.place().is_some_and(|p| self.has_local_env(st, p));
                let (cc, copq) = callee.place().map_or_else(|| (Tg::new(), false), |p| self.place_caps_full(st, p));
                let known_targets = callee.place().filter(|p| p.is_bare()).and_then(|p| st.closure_targets.get(&p.local).cloned());
                let is_complete = callee.place().filter(|p| p.is_bare()).is_some_and(|p| {
                    st.closure_targets.contains_key(&p.local) && !st.closure_targets_incomplete.contains(&p.local)
                });
                let may_write = !callee.place().filter(|p| p.is_bare()).is_some_and(|p| !st.closure_may_write.contains(&p.local));
                if may_write || !is_complete {
                    // Compute transitive closure of known targets + argument sites via `fobjs` (Finding 4).
                    let mut writable = BTreeSet::new();
                    let mut work: Vec<u32> = arg_sites.into_iter().filter(|s| *s != UNTRACKED).collect();
                    if let Some(targets) = &known_targets {
                        work.extend(targets.iter().copied().filter(|s| *s != UNTRACKED));
                    }
                    while let Some(s) = work.pop() {
                        if !writable.insert(s) {
                            continue;
                        }
                        for ((fs, _), next) in &st.fobjs {
                            if *fs == s {
                                work.extend(next.iter().copied().filter(|ns| *ns != UNTRACKED && !writable.contains(ns)));
                            }
                        }
                    }
                    self.mark_escaped(st, writable.iter().copied());
                    for &s in &writable {
                        if !cc.is_empty() {
                            st.fcaps_poison_sites.entry(s).or_default().extend(cc.iter().copied());
                        }
                        if copq {
                            st.fcaps_opaque_sites.insert(s);
                        }
                        if callee_local_env {
                            st.flocal_env_sites.insert(s);
                        }
                        // #482 (B/D): targeted closure calls may also overwrite `Ref` and object fields on writable sites.
                        st.frefs_poison_sites.insert(s);
                        st.fobjs_poison_sites.insert(s);
                    }
                    if !is_complete {
                        st.fcaps_poison_closure = true;
                        st.frefs_poison_closure = true;
                        st.fobjs_poison_closure = true;
                        if copq {
                            st.fcaps_opaque_closure = true;
                        }
                        if callee_local_env {
                            st.flocal_env_closure = true;
                        }
                        if !cc.is_empty() {
                            st.fcaps_closure_extra.extend(cc.iter().copied());
                            for s in st.escaped_sites.clone() {
                                st.fcaps_poison_sites.entry(s).or_default().extend(cc.iter().copied());
                            }
                        }
                    }
                }
            }
            match term_field_effects(&t.kind, self.body, self.tcx, self.sums) {
                FieldEffects::Known(fields) => {
                    for f in &fields {
                        self.invalidate_field_id(st, f);
                        st.frefs_poison_fields.insert(f.clone());
                        st.fcaps_poison_fields.insert(f.clone());
                        st.fobjs_poison_fields.insert(f.clone());
                    }
                }
                FieldEffects::ClosureUnknown => {
                    st.fo.clear();
                    st.fo_old.clear();
                    st.fo_poison_closure = true;
                    if !matches!(&t.kind, TermKind::CallClosure { .. }) {
                        st.frefs_poison_closure = true;
                        st.fcaps_poison_closure = true;
                        st.fobjs_poison_closure = true;
                    }
                }
                FieldEffects::Unknown => {
                    st.fo.clear();
                    st.fo_old.clear();
                    st.fo_poison_all = true;
                    st.frefs_poison_all = true;
                    st.fcaps_poison_all = true;
                    st.fobjs_poison_all = true;
                }
            }
        }
        if let TermKind::Return = t.kind {
            let in_sink = self.body.abi.result_sink
                && Self::owner_fact(st, self.body.ret) == Some(Own::Sink)
                && Self::owner_instance(st, self.body.ret, Own::Sink) == Some(false);
            let fields = st.bufs.field_growth();
            self.check_returned_buf(st, rep);
            let result = self.returned_buf(st);
            let from_args = st.refs.get(&self.body.ret).and_then(|tg| tg.iter().map(|o| self.ref_target_of(st, *o)).collect::<Option<BTreeSet<RefTarget>>>());
            let from_caps = if self.body.local(self.body.ret).is_some_and(|l| self.tcx.is_callable(l.ty)) {
                let (tg, opq) = self.holder_caps_full(st, self.body.ret);
                if opq || self.place_param_opaque(st, &Place::local(self.body.ret)) { None } else { tg.into_iter().map(|o| self.cap_target_of(o)).collect::<Option<BTreeSet<RefTarget>>>() }
            } else {
                None
            };
            let mut cur = self.cur.borrow_mut();
            cur.fx.fields = fields;
            cur.ret = Some(RetOut { buf: result, refs: from_args, caps: from_caps, in_sink });
            drop(cur);
            if self.body.abi.result_sink
                && self.body.local(self.body.ret).is_some_and(|l| self.may_hold_callable(l.ty))
                && self.has_local_env(st, &Place::local(self.body.ret))
            {
                self.push_env_err(
                    None,
                    "Conf: a closure environment from a local region is returned".to_string(),
                    "the closure environment is allocated in a local region that ends when the function returns".to_string(),
                );
            }
            self.leaves_body(st, &Operand::Copy(Place::local(self.body.ret)), "returned", rep, None);
            t.kind.events(&mut |e| {
                if let Event::Read { from: Src::Ret, depth } = e {
                    self.needs_kept(st, Use::Read(&Place::local(self.body.ret)), depth == Depth::Target, rep, None);
                }
            });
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
        let prev = Self::snap(st, &defs);
        let addressed = self.addr_before(st, &defs);
        let call_home: Option<(Local, Local)> = if self.addressed.has_objects() {
            match &t.kind {
                TermKind::Call { callee, hidden, dest, ret_borrows, vec_method, .. }
                    if (dest.is_bare() || self.deref_class_handle_slot(dest).is_some())
                        && ret_borrows.is_empty()
                        && vec_method.is_none()
                        && self.sums.ret_in_sink.contains(callee)
                        && self.body.local(dest.local).is_some_and(|d| self.tcx.holds_object(d.ty)) =>
                {
                    match hidden.last() {
                        Some(ArenaTarget::Home(h)) if self.is_current_object_home(st, *h, t.region) => Some((dest.local, *h)),
                        _ => None,
                    }
                }
                _ => None,
            }
        } else {
            None
        };
        // #434: the owner a callee's returned buffer has, read before the result overwrites its destination.
        let buf_owner = self.call_buf_owner(st, t.region, &t.kind);
        // #467: the requirements of the callee are checked and its effects named and applied to the storage the operands name
        // *before* the call, while no destination is redefined: a result is never an old alias, and a new `FreshIn` instance of a
        // site never takes the place of the older instance this very call relocates.
        let plan = self.plan_call(st, t.region, &t.kind, rep);
        self.apply_call(st, &plan);
        // A forwarded result is the argument as the relocation left it (a consumed argument stays consumed).
        let buf_fwd = self.call_buf_forward(st, t.region, &t.kind);
        // #426.1a: where a `Ref` result may point, from the targets of the arguments it may come from (read before the result
        // overwrites its destination, `r = f(move r)`).
        // What a callee returns may point anywhere an argument could reach, and it was re-homed into an arena the call was
        // given, so it carries the kind of one of those.
        let exact = hidden_own.iter().all(Option::is_some);
        let mut c: Ends = ends::arenas(hidden_own.iter().flatten().copied());
        if hidden.is_empty() {
            c.insert(End::Arena(self.eff(t.region)));
        }
        if !exact {
            // The known arenas stay lifetime obligations; an operand that is not exactly identified adds an unknown one.
            c.extend(unknown_end());
        }
        // An object a call hands back may be an argument or captured, reached from one, or in an arena the call was given. All of them are there while the
        // call's region is open, and that is all that is known. A payload is where the pattern finds it.
        let object_ends: BTreeMap<Local, Ends> = match &t.kind {
            TermKind::Match { arms, .. } => arms.iter().flat_map(|a| &a.bindings).map(|(d, p)| (*d, self.object_ends(st, p))).collect(),
            _ => {
                let callee = if let TermKind::CallClosure { callee, .. } = &t.kind { Some(callee) } else { None };
                let from = args.iter().chain(callee).filter_map(Operand::place).filter(|p| self.leads_to_object(p.local)).flat_map(|p| self.object_ends(st, p));
                let all: Ends = from.chain([End::Arena(self.eff(t.region))]).collect();
                defs.iter().map(|d| (*d, all.clone())).collect()
            }
        };
        let ref_target = self.call_ref_target(st, &t.kind);
        let cap_target = self.call_cap_target(st, &t.kind);
        // #482 (A/D): conservative targets carried by a non-callable object result from the call's arguments
        // (avoids inventing `AnyScoped` for `mkh()` or `mkbox(non_scoped)` while still rejecting `mkbox(scoped)`).
        let mut call_obj_caps = Tg::new();
        let mut call_obj_local_opq = false;
        if defs.iter().any(|d| self.body.local(*d).is_some_and(|l| !self.tcx.is_callable(l.ty) && !self.is_ref_local(*d) && (self.may_hold_callable(l.ty) || self.may_hold_ref(l.ty)))) {
            for a in args {
                if let Some(p) = a.place() {
                    let ty = self.place_ty(p);
                    if ty.is_some_and(|t| self.tcx.is_managed_ref(t)) {
                        call_obj_caps.extend(self.place_targets(st, p));
                    } else {
                        let (hc, ho) = self.place_caps_full(st, p);
                        call_obj_caps.extend(hc);
                        call_obj_local_opq |= ho;
                        if p.is_bare() && ty.is_some_and(|t| !self.tcx.is_callable(t) && self.may_hold_ref(t)) {
                            match self.holder_ref_targets(st, p.local) {
                                Ok(exact) => call_obj_caps.extend(exact),
                                Err(obs) => {
                                    call_obj_caps.extend(obs);
                                    if !st.caps_param_opaque.contains(&p.local) {
                                        call_obj_local_opq = true;
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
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
                st.bufs.allocate(*d, key);
            }
            if let Some((fact, owner)) = buf_fwd.as_ref().filter(|_| matches!(&t.kind, TermKind::Call { dest, .. } if dest.local == *d)) {
                st.bufs.set(*d, fact.clone());
                if let Some(o) = owner {
                    st.f.insert(*d, *o);
                }
            }
            if self.is_ref_local(*d) {
                let known = ref_target.as_ref().filter(|_| matches!(&t.kind, TermKind::Call { dest, .. } if dest.local == *d));
                st.refs.insert(*d, known.cloned().unwrap_or_else(unknown));
                st.carrier.insert(*d, c.clone());
            } else if self.body.local(*d).is_some_and(|l| self.tcx.is_callable(l.ty)) {
                match &cap_target {
                    Some(tg) => {
                        if !tg.is_empty() {
                            st.caps.insert(*d, tg.clone());
                        }
                    }
                    None => {
                        st.caps.insert(*d, unknown());
                        st.caps_opaque.insert(*d);
                    }
                }
            } else {
                if self.body.local(*d).is_some_and(|l| !self.is_buf(l.ty) && (self.may_hold_callable(l.ty) || self.may_hold_ref(l.ty))) {
                    if !call_obj_caps.is_empty() {
                        let refs_only = matches!(&t.kind, TermKind::Call { callee, .. } if self.sums.captures_refs_only.contains(callee));
                        // This is what the object held when it was made. An `ArenaRef` in it may be another one when it is asked for.
                        let kept = self.body.local(*d).is_some_and(|l| (refs_only || !self.may_hold_callable(l.ty)) && !may_hold_arena_ref(self.body, self.tcx, l.ty));
                        st.caps.insert(*d, if kept { call_obj_caps.clone() } else { rewritable(call_obj_caps.clone()) });
                    }
                    if call_obj_local_opq {
                        st.caps_opaque.insert(*d);
                    }
                    st.caps_param_opaque.insert(*d);
                }
                if let (true, 1, Some(End::Arena(only)), true) = (exact, c.len(), c.iter().next().copied(), self.body.local(*d).is_some_and(|l| !self.is_buf(l.ty))) {
                    if !matches!(only, Own::SlotHome(_)) {
                        // An object or enum result lives in the one arena the call was given.
                        st.f.insert(*d, only);
                        if matches!(t.kind, TermKind::Call { ret_origin: RetOrigin::Fresh, .. }) && self.fresh_proven(&t.kind) {
                            st.placed.insert(*d);
                        }
                    }
                } else if let TermKind::Call { callee, dest, ret_borrows, vec_method, .. } = &t.kind {
                    // #489: a verified callee whose every reachable return has proven `owner_fact == Own::Sink` (`ret_in_sink`) places its
                    // returned object handle itself in `hidden.last()`, even when `hidden` also carries an unused `caller_parent`.
                    // This says where the handle lives, never what its fields reach (`contained_fields` judges fields).
                    if dest.is_bare() && dest.local == *d && ret_borrows.is_empty() && vec_method.is_none() && self.sums.ret_in_sink.contains(callee) && self.body.local(*d).is_some_and(|l| !self.is_buf(l.ty)) {
                        if let Some(Some(sink_own)) = hidden_own.last().copied().filter(|o| !matches!(o, Some(Own::SlotHome(_)))) {
                            st.f.insert(*d, sink_own);
                        }
                    }
                }
            }
        }
        for d in defs.iter().filter(|d| self.leads_to_object(**d)) {
            st.carrier.insert(*d, object_ends.get(d).cloned().unwrap_or_else(unknown_end));
        }
        // What the callee returned lives in an arena the call was given, or is one of its arguments.
        let mut inputs: Vec<Input> = hidden_ids.iter().zip(hidden_alts).map(|(i, alts)| alts.map_or(Input::Arena(*i), Input::Alts)).collect();
        if hidden.is_empty() {
            inputs.push(Input::Arena(Ident::Cur(self.eff(t.region))));
        }
        t.kind.walk(&mut |u| inputs.extend(self.local_input(u)));
        let aliases_args = matches!(&t.kind, TermKind::Call { ret_borrows, vec_method, .. } if !ret_borrows.is_empty() || vec_method.is_some());
        // The result origin is a claim of the planner (`RetOrigin`), honoured only when proven here, never guessed from an empty `ret_borrows`.
        let how = match &t.kind {
            TermKind::Call { ret_origin: RetOrigin::Fresh, .. } if !aliases_args && self.fresh_proven(&t.kind) => Derivation::CallFresh,
            TermKind::Call { .. } | TermKind::CallClosure { .. } => Derivation::CallDependent,
            // A binding is the handle it was matched out of, in no arena of its own: out of a `Many` value it is that value (#570).
            _ if inputs.iter().any(|i| matches!(i, Input::Local(l) | Input::Unknown(l) if matches!(st.pv.get(l), Some(Pv::Many { .. })))) => Derivation::Alias,
            _ => Derivation::Bind,
        };
        self.derive(st, &defs, &inputs, how, &prev);
        self.derive_ref_old(st, &defs, &inputs, &prev);
        // #473: a `Ref`/`ArenaRef` result is judged only by its tracked target (`st.refs`); hidden ABI arguments say where the
        // handle was materialised, not where its target lives (RFC 0008 17.A5). `FreshFree` and no summary prove nothing.
        for d in &defs {
            if !self.is_ref_local(*d) {
                continue;
            }
            let pairs = self.target_pairs(st, Some(*d), st.refs.get(d));
            self.set_ref_pv(st, *d, Pv::of_pairs(pairs));
        }
        for d in tdef {
            let target = self.place_targets(st, &Place::local(d));
            st.live.insert(d, Lease { target, carrier: Self::ends_of(st, d), clone_targets: Tg::new() });
        }
        // #468: a call result written straight into a variable is a lease the variable's arena must release, exactly like a
        // `Clone` into it. Whether the callee's owner is known, or the result may be `None`, does not remove the obligation.
        if let TermKind::Call { dest, .. } | TermKind::CallClosure { dest, .. } = &t.kind {
            if let Some(d) = self.body.local(dest.local).filter(|d| dest.is_bare() && self.is_ref_local(dest.local) && matches!(d.kind, LocalKind::Var | LocalKind::Val)) {
                let owner = self.eff(t.region);
                // Same rule as a `Clone` or a moved lease: the arena that releases the slot must outlive the variable's region.
                if d.kind == LocalKind::Var && !self.outlives_holder(owner, d.region) {
                    rep(None, format!("T1: the call result in `_{}` is held by {owner:?}, which can end before the variable's region", dest.local.0));
                }
                st.pending.insert((dest.local, owner));
            }
        }
        if !self.addressed.is_empty() {
            if let Some((d, h)) = call_home {
                st.homed.insert(d, h);
            }
            if let TermKind::Call { args, .. } | TermKind::CallClosure { args, .. } = &t.kind {
                for a in args {
                    if let Operand::Reborrow(p) = a {
                        if self.place_ty(p).is_some_and(|ty| self.tcx.is_rw_ref(ty)) {
                            self.addr_mark_param_unknown(p.local);
                        }
                    }
                }
            }
            self.addr_defined(st, addressed, false, rep, None);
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
            let Some(alts) = st.pv.get(l).and_then(Pv::ways) else {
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
    /// it or an ancestor of it: it is protected exactly when the holder is, in the same instance. One way with the arenas of all,
    /// unproven if they cannot be proven. A copy of `Many` is `Many`, and so is what is read out of a `Many` holder (#570).
    fn ref_val_pairs(&self, st: &S, src: &Operand) -> Pv {
        let Some(p) = src.place() else { return Pv::of_pairs(Some(BTreeMap::new())) };
        if let Some(many @ Pv::Many { .. }) = st.pv.get(&p.local) {
            return many.clone();
        }
        // Only an `ArenaRef` read from a field is structural (same arena or an ancestor of its holder's). An adaptive `Ref`
        // there may be a Weak/Back handle to a different arena entirely: its target is not the holder's.
        if !p.is_bare() && !(self.contained(p) && self.place_ty(p).is_some_and(|t| self.tcx.is_arena_ref(t))) {
            return Pv::one(unproven());
        }
        let arenas = |alts: &BTreeSet<Alt>| {
            let mut out: BTreeMap<Local, Root> = BTreeMap::new();
            for a in alts {
                for (n, r) in a.pairs.as_ref()? {
                    let r = merge_root(out.get(n), r);
                    out.insert(*n, r);
                }
            }
            Some(out)
        };
        Pv::of_pairs(st.pv.get(&p.local).and_then(Pv::ways).and_then(arenas))
    }

    /// Records where the reference now held by the local `dst` points, so an `Observe` of it is judged by its target.
    fn set_ref_pv(&self, st: &mut S, dst: Local, pv: Pv) {
        st.pv.insert(dst, pv);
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
            // `Ref`, text, callable and plain array values carry no arena of their own: their home is the slot's arena.
            // A captured parameter arriving `ByAddress` or `InPlace` lives in the caller's slot (`Own::SlotHome`).
            ArenaTarget::Home(l) if self.body.local(*l).is_some_and(|d| self.tcx.is_homed(d.ty)) => {
                if self.is_captured_param(*l) {
                    Ident::Cur(Own::SlotHome(*l))
                } else {
                    self.body.local(*l).map_or(Ident::Unknown, |d| Ident::Cur(self.eff(d.region)))
                }
            }
            ArenaTarget::Home(l) | ArenaTarget::ObjectArena(l) => match Self::owner_fact(st, *l) {
                None => Ident::Unknown,
                Some(Own::Dyn(n)) => match st.pv.get(l).and_then(Pv::ways) {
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
        for alt in st.pv.get(l).and_then(Pv::ways)? {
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
                Some(if p.is_bare() || self.contained(p) { Input::Local(p.local) } else { Input::Unknown(p.local) })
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
            // Only arenas a collection never frees end a chain; an owner this body cannot name (`RefArg`, `Fresh`, `AnyScoped`, `NotScoped`, `Empty`)
            // proves nothing.
            o @ (Own::Lex(_) | Own::Root | Own::Sink | Own::CallerParent | Own::Param(_) | Own::SlotHome(_)) => Some(BTreeSet::from([o])),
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

    /// #470: the provenance of a class value `x = holder.f` whose owner `fo` proved (`fv`): the arena of the *value*, not the one
    /// of the holder (`derive` alone would give it the holder's). `fv` is no protection by itself; what it adds, per owner:
    /// - an arena a collection never frees (`arena_alt`'s non-dynamic owners): no dynamic arena;
    /// - a dynamic arena that is the current instance (`old == false`, which `fo_transfer` sets only for `Ident::Cur`): that arena
    ///   with the root state *now* (`root_state`), and the pin of a holder alternative only when that alternative names this same
    ///   arena and no earlier instance of it (a pin protects the payload of the instance it was taken on);
    /// - a dynamic arena that is an earlier or unproven instance (`old`): `Root::Old(None)`. No root of the current instance
    ///   protects it, no pin is inherited, and `Conf` still reads its scope;
    /// - an owner that proves nothing (`Empty`, `Fresh`, `RefArg`, `AnyScoped`, `NotScoped`): `None`, `derive`'s result stands.
    ///
    /// The evidence is the one of the field: a holder that is `Many` gives no pin, no root and no instance.
    fn field_read_pv(st: &S, prev: &Snap, holder: Local, owner: Own, old: bool) -> Option<Pv> {
        let alt = |pairs: BTreeMap<Local, Root>, obs: BTreeSet<Pin>| Alt { pairs: Some(pairs), obs, poison: false };
        match owner {
            Own::Lex(_) | Own::Root | Own::Sink | Own::CallerParent | Own::Param(_) => Some(Pv::one(alt(BTreeMap::new(), BTreeSet::new()))),
            Own::Dyn(n) if old => Some(Pv::one(alt(BTreeMap::from([(n, Root::Old(None))]), BTreeSet::new()))),
            Own::Dyn(n) => {
                let root = Self::root_state(st, n);
                let same_instance = |h: &Alt| h.pairs.as_ref().is_some_and(|m| m.len() == 1 && m.get(&n).is_some_and(|r| !matches!(r, Root::Old(_))));
                let holder_pv = prev.pv.get(&holder).or_else(|| st.pv.get(&holder)).and_then(Pv::ways);
                Some(match holder_pv {
                    None => Pv::one(alt(BTreeMap::from([(n, root)]), BTreeSet::new())),
                    // A pin is inherited only from an observation whose tracked target is exactly this arena: a pin on another arena keeps
                    // nothing of `n` alive.
                    Some(v) => Pv::Ways(v.iter().map(|h| alt(BTreeMap::from([(n, root.clone())]), if same_instance(h) { h.obs.iter().filter(|Pin::Obs(o)| st.obs.get(o).is_some_and(|x| x.target == BTreeSet::from([Own::Dyn(n)]))).copied().collect() } else { BTreeSet::new() })).collect()),
                })
            }
            Own::Empty | Own::Fresh | Own::RefArg(_) | Own::AnyScoped | Own::NotScoped | Own::SlotHome(_) => None,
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

    /// #571: `RetOrigin::Fresh` is a claim of the planner and no fact here proves it, so it is not honoured: the call is judged
    /// like one of an `Unknown` origin. #576 puts the proof here.
    fn fresh_proven(&self, _call: &TermKind) -> bool {
        #[cfg(test)]
        if FRESH_PROVEN.get() {
            return true;
        }
        false
    }

    /// Derives the provenance of `defs` from `inputs` under one [`Derivation`] category.
    ///
    /// #570: what is made of a `Many` input is `Many`, with the claims of all inputs. Only a new value (`Bind`, `CallFresh`) in a known arena
    /// has evidence of its own, and it counts only if no arena operand contradicts it (`arena_override`): a known owner alone is none.
    fn derive(&self, st: &mut S, defs: &[Local], inputs: &[Input], how: Derivation, prev: &Snap) {
        let arena_alt = |st: &S, o: Option<Own>| match o {
            None => unproven(),
            Some(Own::Dyn(n)) => Alt { pairs: Some(BTreeMap::from([(n, Self::root_state(st, n))])), obs: BTreeSet::new(), poison: false },
            Some(_) => Alt { pairs: Some(BTreeMap::new()), obs: BTreeSet::new(), poison: false },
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
            // `Many`, as it was before the statement overwrote anything: what is made of it stays `Many`, whatever else the input says.
            let lost = |l: &Local| prev.pv.get(l).or_else(|| st.pv.get(l)).filter(|v| matches!(v, Pv::Many { .. })).cloned();
            for i in inputs {
                if fresh && matches!(i, Input::Local(_) | Input::Unknown(_)) {
                    continue;
                }
                match i {
                    Input::Arena(id) => match (id, own) {
                        (Ident::Cur(o), None) => parts.push(Pv::one(arena_alt(st, Some(*o)))),
                        (Ident::Old(n), _) => {
                            let alt = Alt { pairs: Some(BTreeMap::from([(*n, Root::Old(None))])), obs: BTreeSet::new(), poison: false };
                            arena_override.push(alt.clone());
                            parts.push(Pv::one(alt));
                        }
                        (Ident::Unknown, _) => {
                            arena_override.push(unproven());
                            parts.push(Pv::one(unproven()));
                        }
                        (Ident::Cur(_), Some(_)) => {}
                    },
                    Input::Unknown(l) => parts.push(lost(l).unwrap_or_else(|| Pv::one(unproven()))),
                    Input::Alts(alts) => {
                        if matches!(alts, Pv::Many { .. }) {
                            arena_override.push(unproven());
                        }
                        parts.push(alts.clone());
                    }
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
                        let known = if is_ref { lost(l) } else { prev.pv.get(l).or_else(|| st.pv.get(l)).filter(|v| **v != Pv::default()).cloned() };
                        parts.push(known.unwrap_or_else(|| Pv::one(unproven())));
                    }
                }
            }
            let many = parts.iter().any(|p| matches!(p, Pv::Many { .. }));
            let new = fresh || how == Derivation::Bind;
            let alts: Pv = match own {
                Some(o) if many && (!new || !arena_override.is_empty()) => Pv::Many { claims: matches!(o, Own::Dyn(_)) || parts.iter().any(Pv::claims) },
                // The transfer function knows the arena: it decides, and a pin the inputs all share still counts.
                Some(o) => {
                    // A call result is built by the callee in that arena: an argument's pin protects the argument's own payload, not it.
                    let ways = || parts.iter().filter_map(Pv::ways).flatten();
                    let obs = if new { BTreeSet::new() } else { ways().map(|a| a.obs.clone()).reduce(|a, b| a.intersection(&b).copied().collect()).unwrap_or_default() };
                    let mut alt = arena_alt(st, Some(o));
                    // An arena operand that names an earlier instance or cannot be proven overrides what `st.f` says.
                    for x in &arena_override {
                        alt = both(&alt, x);
                    }
                    // A copy of a handle keeps the root state the handle already had: a handle to an earlier instance of the
                    // arena stays `Old`, whatever the current instance is rooted by.
                    if let (Own::Dyn(n), Some(m)) = (o, alt.pairs.as_mut()) {
                        // The ways `Many` gave up may have named an earlier instance of it.
                        let lost = parts.iter().any(|p| matches!(p, Pv::Many { claims: true })).then_some(Root::Old(None));
                        let carried = ways().filter_map(|a| a.pairs.as_ref()?.get(&n)).fold(lost, |acc: Option<Root>, r| Some(merge_root(acc.as_ref(), r)));
                        if let Some(r) = carried {
                            m.insert(n, r);
                        }
                    }
                    let mut out = BTreeSet::from([Alt { obs, ..alt }]);
                    // Unknown provenance is not made known by an unrelated arena fact: an alias of an unproven input stays so.
                    if !new && ways().any(|a| a.pairs.is_none() && a.obs.is_empty()) {
                        out.insert(unproven());
                    }
                    // A result derived from a marked value is marked (#470); the known arena decides where it lives, never that it is proven.
                    if !fresh && parts.iter().any(Pv::poisoned) {
                        out = out.into_iter().map(|a| Alt { poison: true, ..a }).collect();
                    }
                    Pv::Ways(out)
                }
                None if parts.is_empty() => Pv::of_pairs(Some(BTreeMap::new())),
                None => parts.into_iter().reduce(|a, b| a.product(&b)).unwrap_or_default(),
            };
            st.pv.insert(*d, alts);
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
                Ident::Unknown if !matches!(self.arena_alts(st, a), Some(Pv::Ways(alts)) if alts.iter().all(|x| x.pairs.iter().flatten().all(|(_, r)| self.root_ok(st, r)))) => rep(None, "SP: the call is handed an arena whose identity is not provable and not every arena it may name is protected".to_string()),
                _ => {}
            }
        }
    }

    /// The alternatives for the arena a `Home`/`ObjectArena` operand may name, from the pointer facts of the object: `None`
    /// unless every way the object got its value names its arenas (a path with unknown provenance has no proof). `Many` stays `Many`:
    /// it names none, and its claims go to what is made there.
    fn arena_alts(&self, st: &S, a: &ArenaTarget) -> Option<Pv> {
        let (ArenaTarget::Home(l) | ArenaTarget::ObjectArena(l)) = a else { return None };
        let pv = st.pv.get(l)?;
        if matches!(pv, Pv::Many { .. }) {
            return Some(pv.clone());
        }
        let alts = pv.ways()?;
        alts.iter().all(|x| x.pairs.is_some()).then(|| Pv::Ways(alts.iter().map(|x| Alt { pairs: x.pairs.clone(), obs: BTreeSet::new(), poison: x.poison }).collect()))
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
                // A whole-buffer definition through `Deref` replaces the local's facts like a bare one: nothing stale survives.
                if let Some(l) = self.buf_local(p).or_else(|| self.deref_class_handle_slot(p)) {
                    defs.push(l);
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
    /// of those flows (P3); this checks it. An unknown target counts as possibly scoped; projected `Ref` fields are
    /// resolved via `place_targets` (`frefs`).
    /// #482 (env): whether `p` may reach a closure environment allocated in a body-local region.
    fn has_local_env(&self, st: &S, p: &Place) -> bool {
        if self.is_local_env(st, p.local) {
            return true;
        }
        let Some(raw_pts) = st.pts.get(&p.local).filter(|m| !m.is_empty()) else {
            return false;
        };
        let mut sites: BTreeSet<u32> = raw_pts.iter().copied().filter(|s| *s != UNTRACKED).collect();
        if let Some((&Proj::Field(last), prefix)) = p.proj.split_last() {
            for step in prefix {
                match step {
                    Proj::Deref => {}
                    Proj::Field(i) => {
                        let mut next = BTreeSet::new();
                        for s in &sites {
                            if let Some(entry) = st.fobjs.get(&(*s, *i)) {
                                next.extend(entry.iter().copied().filter(|ns| *ns != UNTRACKED));
                            }
                        }
                        sites = next;
                    }
                    _ => return false,
                }
            }
            let is_callable = self.place_ty(p).is_none_or(|t| self.tcx.is_callable(t));
            if is_callable {
                return sites.iter().any(|&s| {
                    st.flocal_env.contains(&(s, last))
                        || st.flocal_env_sites.contains(&s)
                        || (st.escaped_sites.contains(&s) && (st.flocal_env_all || st.flocal_env_closure))
                });
            }
            let mut next = BTreeSet::new();
            for s in sites {
                if let Some(entry) = st.fobjs.get(&(s, last)) {
                    next.extend(entry.iter().copied().filter(|ns| *ns != UNTRACKED));
                }
            }
            sites = next;
        }
        let mut seen = BTreeSet::new();
        let mut work: Vec<u32> = sites.into_iter().collect();
        while let Some(s) = work.pop() {
            if !seen.insert(s) {
                continue;
            }
            if st.flocal_env_sites.contains(&s)
                || st.flocal_env.iter().any(|(fs, _)| *fs == s)
                || (st.escaped_sites.contains(&s) && (st.flocal_env_all || st.flocal_env_closure))
            {
                return true;
            }
            for ((fs, _), next) in &st.fobjs {
                if *fs == s {
                    work.extend(next.iter().copied().filter(|ns| *ns != UNTRACKED && !seen.contains(ns)));
                }
            }
        }
        false
    }

    fn store_local_env(&self, st: &mut S, dst: &Place, gens: &mut Vec<Gen>) {
        if dst.is_bare() || self.deref_class_handle_slot(dst).is_some() {
            gens.push(Gen { local_env: true, ..Gen::new(dst.local) });
            return;
        }
        let mut fell_back = true;
        if let Some((base, k)) = Self::class_field(dst) {
            if let Some(raw_pts) = st.pts.get(&base).filter(|m| !m.is_empty()) {
                let has_untracked = raw_pts.contains(&UNTRACKED);
                for s in raw_pts.iter().copied().filter(|s| *s != UNTRACKED).collect::<Vec<_>>() {
                    st.flocal_env.insert((s, k));
                }
                fell_back = has_untracked;
            }
        }
        if fell_back {
            st.flocal_env_all = true;
            gens.extend(self.holders_of(dst.local).into_iter().map(|l| Gen { local_env: true, ..Gen::new(l) }));
        }
    }

    fn leaves_body(&self, st: &S, op: &Operand, how: &str, rep: &mut Report, si: Option<usize>) {
        let Some(p) = op.place() else { return };
        let ty = self.place_ty(p);
        let projected_ref = !p.is_bare() && ty.is_some_and(|t| self.tcx.is_managed_ref(t));
        let is_ref = projected_ref || (p.is_bare() && self.is_ref_local(p.local));
        if !p.is_bare() && !is_ref && !ty.is_none_or(|t| self.may_hold_callable(t)) {
            return;
        }
        let tg = if is_ref {
            self.place_targets(st, p)
        } else {
            let (mut c, opq) = if p.is_bare() { self.holder_caps_full(st, p.local) } else { self.place_caps_full(st, p) };
            // `caps_opaque` tracks unknown targets that may originate in this body (param opacity lives in `caps_param_opaque`).
            // A closure may have written its environment since it captured a target that was only `NotScoped` (`place_targets`).
            if opq && ty.is_none_or(|t| self.may_hold_callable(t)) || st.adap_open && c.contains(&Own::NotScoped) {
                c.extend(unknown());
            }
            c
        };
        if let Some(t) = self.expand(&tg).first() {
            rep(si, format!("Conf: a Ref that may point into scoped arena {t:?} is {how}"));
        }
    }

    /// The locals that may name the object `l` names: no alias analysis, so every local of the same type. A closure stored
    /// into a field is held by all of them (an alias made before the store included).
    fn holders_of(&self, l: Local) -> Vec<Local> {
        holders_of(self.body, l)
    }

    fn kill(&self, st: &mut S, l: Local) {
        self.kill_with(st, l, false);
    }

    /// `kill`; with `same_object` the redefinition provably gives `l` the object it already names (`l = m` with `l` and `m`
    /// proven to name one object), so the storage facts keyed by `l` stay as they are.
    fn kill_with(&self, st: &mut S, l: Local, same_object: bool) {
        st.fresh.remove(&l);
        st.pts.remove(&l);
        st.ref_old.remove(&l);
        st.pv.remove(&l);
        st.rooted.remove(&l);
        st.f.remove(&l);
        st.placed.remove(&l);
        st.oid.remove(&l);
        st.fv.remove(&l);
        if !st.homed.is_empty() {
            st.homed.remove(&l);
            if !same_object {
                st.homed.retain(|_, home| *home != l);
            }
        }
        st.refs.remove(&l);
        st.carrier.remove(&l);
        st.caps.remove(&l);
        st.caps_opaque.remove(&l);
        st.caps_param_opaque.remove(&l);
        st.closure_targets.remove(&l);
        st.closure_targets_incomplete.remove(&l);
        st.closure_may_write.remove(&l);
        if !st.envs.is_empty() {
            st.envs.remove(&l);
            if self.of_made.get() {
                let k = envs::Key::Of(l);
                for e in st.envs.values_mut() {
                    if e.stays.contains(&k) || e.moves.contains(&k) {
                        std::rc::Rc::make_mut(e).forget(k);
                    }
                }
            }
        }
        if !same_object {
            st.bufs.forget(l);
        }
        st.flag.remove(&l);
        // Marks on `l.f` stay: another local may name the same object, so the old storage can still be reachable.
        // Nothing here revives it; only a store into a field does.
    }

    /// Whether the buffer a place names may have been consumed by a relocation. A class-field path (`a.buf`, `a.b.buf`) is dead
    /// by its terminal alias class; a place with no class-field path (enum payload, `Some`, array element, unknown class) is
    /// dead as soon as any field may be, because it may be the storage of one of them.
    fn is_dead(&self, st: &S, p: &Place) -> bool {
        if let Some(l) = self.buf_local(p) {
            st.bufs.name_dead(l)
        } else {
            match self.field_key(p) {
                Some(k) => st.bufs.key_dead(&k),
                None => st.bufs.some_field_dead(),
            }
        }
    }

    /// A buffer returned to the caller must not be a relocated one: the result slot may hold an alias made before a later grow.
    fn check_returned_buf(&self, st: &S, rep: &mut Report) {
        let r = self.body.ret;
        if self.body.local(r).is_some_and(|l| self.is_buf(l.ty)) && st.bufs.name_dead(r) {
            rep(None, "T1: the returned buffer may have been relocated by a grow".to_string());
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
        // Positive evidence only: every alternative the local may name is a recorded, unpublished, live new allocation of this
        // body; a missing, older or unrecorded alternative is never a new allocation (`Bufs::publishable`).
        match (self.buf_local(src), self.field_key(dst)) {
            (Some(l), Some(f)) if st.bufs.publishable(l) => gens.push(Gen { local: l, buf: Some(BufOp::Publish(f)), ..Gen::default() }),
            _ => rep(Some(si), format!("T1: the buffer stored into `{dst:?}` is not proven to be a new allocation that no other field holds")),
        }
    }

    /// #604: an object stored by its handle into a field or a payload has to live as long as the object that stores it: in its
    /// arena, in a newer one that a chain of roots keeps for it, or in a scoped one whose scope it cannot leave. Asked only where
    /// both arenas are proven and current (#533 and #575 have the rest). What is not newer than a holder in a free arena cannot
    /// be rooted in it (I1), so nothing is asked of that either; nor of free content under a holder that is in no free arena of
    /// this body, where which of the two ends first is not told here (#574).
    fn content_kept(&self, st: &S, region: RegionId, dst: &Place, src: &Place, rep: &mut Report, si: usize) {
        let by_handle = self.place_ty(src).is_some_and(|t| self.tcx.holds_object(t) && !self.tcx.is_managed_ref(t) && !self.tcx.is_nullable(t) && !self.tcx.is_callable(t));
        if !by_handle || matches!(dst.proj.last(), Some(Proj::Index(_))) || Self::slot_key(dst).is_none() {
            return;
        }
        let Ident::Cur(holder) = self.ident(&ArenaTarget::ObjectArena(dst.local), region, st) else { return };
        let free = matches!(holder, Own::Dyn(h) if self.unscoped.contains(&h));
        let arenas: BTreeSet<Local> = match src.is_bare().then(|| st.pv.get(&src.local).and_then(Pv::ways)).flatten() {
            Some(alts) => alts
                .iter()
                .filter_map(|a| {
                    let m = a.pairs.as_ref().filter(|m| !a.poison && m.len() == 1)?;
                    let (&n, root) = m.iter().next()?;
                    (!matches!(root, Root::Old(_))).then_some(n)
                })
                .collect(),
            None => match self.proven_place_owner(st, src) {
                Some(Own::Dyn(n)) => BTreeSet::from([n]),
                _ => return,
            },
        };
        for n in arenas {
            if holder == Own::Dyn(n) || (free && !st.older.get(&Own::Dyn(n)).is_some_and(|x| x.contains(&holder))) {
                continue;
            }
            let kept = match self.scoped_parent(Own::Dyn(n)) {
                Some(q) => self.in_scope(holder, q),
                // A root leads to a free holder or does not. Which of two other arenas lives longer is not asked here.
                None => !free || Self::rooted_under(st, n, holder),
            };
            if !kept {
                rep(Some(si), format!("Conf: the object of arena _{} stored into `{dst:?}` can end before the object that holds it", n.0));
            }
        }
    }

    /// Whether the strong roots lead from dynamic arena `n` to `holder`, or to the domain.
    fn rooted_under(st: &S, mut n: Local, holder: Own) -> bool {
        let mut seen = BTreeSet::new();
        while seen.insert(n) {
            match st.rooted.get(&n) {
                Some(&o) if o == holder || o == Own::Root => return true,
                Some(&Own::Dyn(m)) => n = m,
                _ => return false,
            }
        }
        false
    }

    /// `dst = src` for a plain use (assignment, move, borrow): the facts follow the value.
    #[allow(clippy::too_many_arguments)]
    fn copy(&self, st: &mut S, region: RegionId, dst: &Place, src: &Operand, rep: &mut Report, si: usize, gens: &mut Vec<Gen>, revive: &mut Vec<BufKey>) {
        let src_place = src.place();
        let dst_buf = self.place_ty(dst).is_some_and(|t| self.is_buf(t));
        let src_buf = src_place.and_then(|p| self.place_ty(p)).is_some_and(|t| self.is_buf(t));
        if dst_buf || src_buf {
            let Some(sp) = src_place else { return };
            self.live_buf(st, sp, rep, si);
            let owner = self.read(st, region, sp);
            if self.buf_local(dst).is_none() {
                self.field_store(st, region, dst, owner, rep, si);
                revive.extend(self.revive_key(dst));
                self.publish(st, sp, dst, owner, rep, si, gens);
            } else {
                let mut g = Gen::new(dst.local);
                g.own = owner;
                g.carrier = Some(self.object_ends(st, sp));
                // The fact follows the value: a bare source gives its whole fact (alternatives and consumption); a field gives
                // the field's storage; any other projection names no recorded storage. No key is ever invented.
                g.buf = Some(BufOp::Set(if let Some(l) = self.buf_local(sp) { st.bufs.copied(l) } else { st.bufs.loaded(self.field_key(sp)) }));
                gens.push(g);
            }
        } else if !dst.is_bare() && self.deref_class_handle_slot(dst).is_none() {
            if let Some(p) = src_place {
                self.content_kept(st, region, dst, p, rep, si);
                let (c, opq) = self.place_caps_full(st, p);
                let param_opq = self.place_param_opaque(st, p);
                self.store_caps_with_param(st, dst, &c, opq, param_opq, gens);
                if self.has_local_env(st, p) {
                    self.store_local_env(st, dst, gens);
                }
                if let Some((base, k)) = Self::class_field(dst) {
                    let is_obj = self.place_ty(p).is_some_and(|t| self.tcx.holds_object(t) && !self.tcx.is_callable(t) && !self.tcx.is_managed_ref(t));
                    if is_obj {
                        let s_pts = if p.is_bare() {
                            st.pts.get(&p.local).cloned()
                        } else if let Some((sb, sk)) = Self::class_field(p) {
                            self.field_obj_sites(st, sb, sk)
                        } else {
                            None
                        }
                        .unwrap_or_else(|| BTreeSet::from([UNTRACKED]));
                        let mut fell_back = true;
                        let mut newly_escaped = Vec::new();
                        if let Some(raw_d_pts) = st.pts.get(&base).filter(|m| !m.is_empty()) {
                            let has_untracked = raw_d_pts.contains(&UNTRACKED);
                            for ds in raw_d_pts.iter().copied().filter(|s| *s != UNTRACKED).collect::<Vec<_>>() {
                                st.fobjs.entry((ds, k)).or_default().extend(s_pts.iter().copied());
                                if st.escaped_sites.contains(&ds) {
                                    newly_escaped.extend(s_pts.iter().copied());
                                }
                            }
                            fell_back = has_untracked;
                        }
                        if !newly_escaped.is_empty() {
                            self.mark_escaped(st, newly_escaped);
                        }
                        if fell_back {
                            // Any local object stored through an untracked/mixed base escapes through it.
                            self.mark_escaped(st, s_pts.iter().copied());
                            if let Some(fid) = class_field_id(self.body, self.tcx, self.sums, dst) {
                                st.fobjs_poison_fields.insert(fid);
                            } else {
                                st.fobjs_poison_all = true;
                            }
                        }
                    }
                }
            }
        } else {
            // `dst` is bare, or `*x` on a class handle (#460): the facts of `x` follow the source as for `x = src`.
            let mut g = Gen::new(dst.local);
            g.own = src_place.and_then(|p| self.read(st, region, p).filter(|_| p.is_bare()));
            g.placed = src_place.is_some_and(|p| st.placed.contains(&p.local));
            // #434: object identity follows a bare copy; a class value read out of a field takes the owner `fo` proved for it.
            g.oid = src_place.filter(|p| p.is_bare()).and_then(|p| st.oid.get(&p.local).copied());
            if let (Some((base, k)), true) = (src_place.and_then(Self::class_field), self.body.local(dst.local).is_some_and(|d| self.is_class_value(d.ty))) {
                let site = Self::site_of(st, base);
                g.fv = site.and_then(|site| st.fo.get(&(site, k)).copied());
                g.fv_old = site.is_some_and(|site| st.fo_old.contains(&(site, k)));
                g.fv_holder = Some(base);
                g.fv_field = src_place.and_then(|p| class_field_id(self.body, self.tcx, self.sums, p));
                g.fv_poison = self.field_may_be_poisoned(st, base, &src_place.and_then(|p| self.holder_class(p)), k);
            }
            // A closure read out of a holder (`d = holder.callback`) carries what the holder's field captured (or widened if untracked/poisoned).
            // A bare copy of a tracked object inherits its allocation sites via `alias_pts`, so keep only its direct `caps` without flattening `fcaps` across fields (#482 D.3).
            if let Some(p) = src_place.filter(|p| carries_caps(self.body, self.tcx, p)) {
                let (c, opq) = if p.is_bare() && tracked_pts(st, p.local).is_some() {
                    (st.caps.get(&p.local).cloned().unwrap_or_default(), st.caps_opaque.contains(&p.local))
                } else {
                    self.place_caps_full(st, p)
                };
                if !c.is_empty() {
                    g.caps = Some(c);
                }
                if opq {
                    g.caps_opaque = true;
                }
                if self.place_param_opaque(st, p) {
                    g.caps_param_opaque = true;
                }
                let src_local_env = if p.is_bare() && tracked_pts(st, p.local).is_some() {
                    self.is_local_env(st, p.local)
                } else {
                    self.has_local_env(st, p)
                };
                if src_local_env {
                    g.local_env = true;
                }
            }
            if self.is_ref_local(dst.local) {
                g.tg = Some(self.op_targets(st, src));
                g.carrier = Some(src_place.map(|p| self.carriers_of(st, p)).unwrap_or_default());
            } else if let Some(p) = src_place.filter(|_| self.leads_to_object(dst.local)) {
                g.carrier = Some(self.object_ends(st, p));
            }
            gens.push(g);
        }
    }

    /// #468: moving a counted lease out of a `Ref` temporary into a variable hands the variable's arena the obligation to release
    /// it, however many temporaries the value passed through (each `Move` of a live temporary keeps the lease live, see `tdef`).
    /// Same obligation as a `Clone` straight into the variable: `pending` until its `RegisterDrop`.
    #[allow(clippy::too_many_arguments)]
    fn moved_lease(&self, st: &S, region: RegionId, dst: &Place, op: &Operand, rep: &mut Report, si: usize, pend: &mut Vec<(Local, Own)>) {
        let (Operand::Move(src), true) = (op, dst.is_bare()) else { return };
        let Some(d) = self.body.local(dst.local).filter(|d| matches!(d.kind, LocalKind::Var | LocalKind::Val) && self.tcx.is_managed_ref(d.ty)) else { return };
        if !src.is_bare() || !st.live.contains_key(&src.local) {
            return;
        }
        let owner = self.eff(region);
        // The builder never writes a `Clone` straight into a variable: it clones into a temporary and moves that. The checks of a
        // `Clone` into a variable (`ref_op`) therefore apply here to the lease the temporary carries: every arena whose kind it carries
        // outlives the variable, and the lease is a counted lease of `eff(region)` for Conf (`clone_same_owner` keeps the source class).
        if let Some(ct) = st.live.get(&src.local).map(|l| l.clone_targets.clone()).filter(|t| !t.is_empty()) {
            self.conf(st, Some(owner), true, &ct, &Tg::new(), "Clone", false, rep, Some(si));
        }
        if d.kind == LocalKind::Var && !self.outlives_holder(owner, d.region) {
            rep(Some(si), format!("T1: the lease moved into `_{}` is held by {owner:?}, which can end before the variable's region", dst.local.0));
        }
        pend.push((dst.local, owner));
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
            StmtKind::ObservationRelease(o) => Self::end_observation(st, *o, "its release", rep, si),
            // A new observation in the slot keeps its own object, not that of the one before (slot reuse, a loop).
            StmtKind::Observe { obs, .. } => Self::end_observation(st, *obs, "it: the slot is taken again", rep, si),
            _ => {}
        }
        s.kind.events(&mut |e| {
            let looks = goes_to_target(&e);
            as_use(e, &mut |u| self.needs_kept(st, u, looks, rep, Some(si)));
        });
        let mut defs = Vec::new();
        let (mut tdef, mut tcons) = (Vec::new(), Vec::new());
        s.kind.walk(&mut |u| self.collect(u, &mut defs, &mut tdef, &mut tcons));
        let from_clone: Tg = tcons.iter().filter_map(|c| st.live.get(c)).flat_map(|l| l.clone_targets.iter().copied()).collect();
        let mut aliased: Vec<Local> = Vec::new();
        s.kind.walk(&mut |u| Self::note_alias(st, u, &mut aliased));
        for d in &defs {
            if st.pending.iter().any(|(l, _)| l == d) {
                rep(Some(si), format!("T1: the clone in _{} is overwritten before its release registration, so its lease is lost", d.0));
            }
        }
        let mut new_ct: Option<(Local, BTreeSet<u32>, bool)> = None;
        let mut new_may_write: Option<Local> = None;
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
                g.placed = true;
                g.oid = Some(site);
                gens.push(g);
            }
            StmtKind::ArenaCreateDynamic { dst, scoped: true, .. } if self.scoped.get(dst) == Some(&None) => {
                rep(Some(si), "Conf: a DynamicScoped arena needs a lexical parent".into());
            }
            StmtKind::RegisterStrongRoot { owner, arena } => {
                let targets = BTreeSet::from([Own::Dyn(*arena)]);
                let (o, cur) = (self.resolve(owner, region, st), self.names_current_instance(st, owner, region));
                // I1 needs no instance check: an earlier instance of the owner is older than its current one, so the order of
                // the current instance proves it for both.
                self.counted_order(st, o, Own::Dyn(*arena), "RegisterStrongRoot", rep, Some(si));
                self.conf(st, o, cur, &targets, &Tg::new(), "RegisterStrongRoot", false, rep, Some(si));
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
            StmtKind::Assign(dst, Rvalue::Use(op)) => {
                self.copy(st, region, dst, op, rep, si, &mut gens, &mut revive);
                self.moved_lease(st, region, dst, op, rep, si, &mut pend);
            }
            StmtKind::Move { dst, src } => {
                let op = Operand::Move(src.clone());
                self.copy(st, region, dst, &op, rep, si, &mut gens, &mut revive);
                self.moved_lease(st, region, dst, &op, rep, si, &mut pend);
            }
            StmtKind::Borrow { dst, src, .. } => self.copy(st, region, dst, &Operand::Reborrow(src.clone()), rep, si, &mut gens, &mut revive),
            StmtKind::CopyInto { dst, src, arena } if self.is_vec_copy(dst, src) => {
                // `copy_vec_into` always allocates a new `Vec`/`SegVec` header and its buffer in `arena`, returning `(arena, object)`.
                let mut g = Gen::new(dst.local);
                g.own = self.resolve(arena, region, st);
                if self.place_ty(src).is_some_and(|t| self.may_hold_callable(t)) {
                    g.caps_opaque = true;
                }
                gens.push(g);
            }
            StmtKind::CopyInto { src, .. } | StmtKind::Promote { src, .. } if self.place_ty(src).is_some_and(|t| self.holds_buf(t)) => {
                rep(Some(si), "T1: a value holding a raw `Buf` is copied across arenas without its slots being re-homed".into());
            }
            StmtKind::CopyInto { dst, src, arena } | StmtKind::Promote { dst, src, arena } => {
                if self.place_ty(src).is_some_and(|t| self.tcx.is_callable(t) || self.may_hold_callable(t)) {
                    let (c, mut opq) = self.place_caps_full(st, src);
                    let param_opq = self.place_param_opaque(st, src);
                    if self.place_ty(src).is_some_and(|t| self.tcx.is_array(t) || self.tcx.is_vec(t) || (self.tcx.enum_args(t).is_some() && !self.tcx.is_callable(t))) {
                        opq = true;
                    }
                    self.store_caps_with_param(st, dst, &c, opq, param_opq, &mut gens);
                    // `copy_closure_into` re-homes the closure's environment into `arena`, so copying a callable into
                    // `ResultSink` or a captured caller slot (`SlotHome`) leaves no body-local environment behind.
                    let to_caller = *arena == ArenaTarget::ResultSink
                        || (self.place_ty(src).is_some_and(|t| self.tcx.is_callable(t))
                            && matches!(self.ident(arena, region, st), Ident::Cur(Own::SlotHome(_))));
                    if !to_caller && self.has_local_env(st, src) {
                        self.store_local_env(st, dst, &mut gens);
                    }
                    if dst.is_bare() && src.is_bare() {
                        if let Some(m) = st.closure_targets.get(&src.local).cloned() {
                            new_ct = Some((dst.local, m, st.closure_targets_incomplete.contains(&src.local)));
                        } else if st.closure_targets_incomplete.contains(&src.local) {
                            new_ct = Some((dst.local, BTreeSet::new(), true));
                        }
                        if st.closure_may_write.contains(&src.local) {
                            new_may_write = Some(dst.local);
                        }
                    }
                }
            }
            StmtKind::Assign(dst, Rvalue::Slice { base, .. }) if dst.is_bare() => {
                // A view of the array it was cut from.
                gens.extend(base.place().map(|p| Gen { carrier: Some(self.object_ends(st, p)), ..Gen::new(dst.local) }));
            }
            // A captured `Ref` the environment owns is a lease from the environment's arena.
            StmtKind::Assign(dst, Rvalue::Closure { function, captures, owned_refs, arena, modes }) => {
                let owner = self.resolve(arena, region, st);
                let mut is_local_env = !captures.is_empty()
                    && (matches!(owner, Some(Own::Lex(_)))
                        || owner.is_some_and(|o| matches!(o, Own::Dyn(_)) && self.scoped_parent(o).is_some()));
                let mut may_write = !matches!(self.sums.field_effects_ref(function), Some(FieldEffects::Known(fs)) if fs.is_empty());
                let mut caps = Tg::new();
                let mut opaque = false;
                let mut param_opaque = false;
                let mut target_sites = BTreeSet::new();
                let mut ct_incomplete = false;
                for (i, (c, owned)) in captures.iter().zip(owned_refs).enumerate() {
                    let mode = modes.get(i).copied().unwrap_or(crate::hir::CaptureMode::InPlace);
                    let ro = self.sums.read_only_captures.get(function).and_then(|v| v.get(i)).copied().unwrap_or(false);
                    let fixed = capture_fixed(mode, ro);
                    if let Some(p) = c.place() {
                        is_local_env |= self.has_local_env(st, p);
                    }
                    let is_ref = c.place().is_some_and(|p| p.is_bare() && self.is_ref_local(p.local));
                    if is_ref {
                        // A captured `Ref` keeps its targets inside the closure value, owned or by reference. A capture that is not fixed may
                        // write an `ArenaRef` there without making a `Ref`, so `adap_open` would not tell.
                        let (tg, adaptive) = (self.op_targets(st, c), c.place().and_then(|p| self.place_ty(p)).is_some_and(|t| self.tcx.is_adap_ref(t)));
                        caps.extend(if adaptive || fixed { tg } else { rewritable(tg) });
                    } else if let Some(p) = c.place().filter(|p| p.is_bare()) {
                        // A captured closure or holder carries what it captured (nested closures/holders).
                        let (hc, ho) = self.holder_caps_full(st, p.local);
                        caps.extend(hc);
                        opaque |= ho;
                        param_opaque |= st.caps_param_opaque.contains(&p.local);
                        let is_callable = self.body.local(p.local).is_some_and(|d| self.tcx.is_callable(d.ty));
                        if is_callable {
                            may_write |= st.closure_may_write.contains(&p.local);
                            if let Some(ct) = st.closure_targets.get(&p.local) {
                                target_sites.extend(ct.iter().copied());
                                if st.closure_targets_incomplete.contains(&p.local) {
                                    ct_incomplete = true;
                                }
                            } else {
                                ct_incomplete = true;
                            }
                        } else if let Some(pts) = st.pts.get(&p.local) {
                            target_sites.extend(pts.iter().copied().filter(|s| *s != UNTRACKED));
                            if pts.contains(&UNTRACKED) {
                                ct_incomplete = true;
                            }
                        } else if self.body.local(p.local).is_some_and(|d| self.tcx.holds_object(d.ty)) {
                            ct_incomplete = true;
                        }
                        // For a non-callable object that may hold a `Ref`, resolve exact stored `frefs` when tracked; else fail closed
                        // unless it came purely from a parameter or call result (whose argument targets are already in `hc`).
                        if self.body.local(p.local).is_some_and(|d| !self.tcx.is_callable(d.ty) && self.may_hold_ref(d.ty)) {
                            match self.holder_ref_targets(st, p.local) {
                                Ok(exact) => caps.extend(exact),
                                Err(obs) => {
                                    caps.extend(obs);
                                    if st.caps_param_opaque.contains(&p.local) {
                                        param_opaque = true;
                                    } else {
                                        opaque = true;
                                    }
                                }
                            }
                        }
                    }
                    if *owned {
                        let adaptive = c.place().and_then(|p| self.place_ty(p)).is_some_and(|t| self.tcx.is_adap_ref(t));
                        let cur = self.names_current_instance(st, arena, region);
                        self.conf(st, owner, cur, &self.op_targets(st, c), &Self::old_targets(st, c), "closure capture", !adaptive, rep, Some(si));
                    }
                }
                if !target_sites.is_empty() {
                    self.mark_escaped(st, target_sites.iter().copied());
                }
                if dst.is_bare() {
                    // A `Ref` the environment owns is made for the environment's arena; any other capture is still what it was.
                    let kept = captures.iter().zip(owned_refs).filter_map(|(c, owned)| Some((c.place()?, *owned))).flat_map(|(p, owned)| {
                        if owned {
                            owner.map_or_else(unknown_end, ends::arena)
                        } else if self.is_ref_local(p.local) {
                            self.carriers_of(st, p)
                        } else {
                            self.object_ends(st, p)
                        }
                    });
                    gens.push(Gen { carrier: Some(kept.collect()), ..Gen::new(dst.local) });
                    new_ct = Some((dst.local, target_sites, ct_incomplete));
                    if may_write {
                        new_may_write = Some(dst.local);
                    }
                }
                if !caps.is_empty() || opaque || param_opaque {
                    self.store_caps_with_param(st, dst, &caps, opaque, param_opaque, &mut gens);
                }
                if is_local_env {
                    self.store_local_env(st, dst, &mut gens);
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
                g.carrier = Some(BTreeSet::from([End::Pin(*obs)]));
                // #434: observing a reference whose object site is proven names that same object.
                g.oid = value.place().filter(|p| p.is_bare()).and_then(|p| st.oid.get(&p.local).copied());
                // The object's arena is known only when the target is exactly one arena.
                g.own = (target.len() == 1).then(|| target.iter().next().copied()).flatten().filter(|o| !matches!(o, Own::AnyScoped | Own::NotScoped | Own::RefArg(_) | Own::Fresh));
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
                _ => rep(Some(si), format!("O1: observation _{} is released twice, never taken or has no pin on every path", obs.0)),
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
            StmtKind::Assign(dst, Rvalue::Use(Operand::Copy(src) | Operand::Move(src) | Operand::Reborrow(src))) | StmtKind::Borrow { dst, src, .. } | StmtKind::Move { dst, src } if dst.is_bare() || self.deref_class_handle_slot(dst).is_some() => {
                if src.is_bare() {
                    st.pts.get(&src.local).map(|m| (dst.local, m.clone()))
                } else if let Some((base, k)) = Self::class_field(src) {
                    self.field_obj_sites(st, base, k).map(|m| (dst.local, m))
                } else {
                    None
                }
            }
            _ => None,
        };
        let alias_ct = match &s.kind {
            StmtKind::Assign(dst, Rvalue::Use(Operand::Copy(src) | Operand::Move(src) | Operand::Reborrow(src))) | StmtKind::Borrow { dst, src, .. } | StmtKind::Move { dst, src } if dst.is_bare() && src.is_bare() => {
                if let Some(m) = st.closure_targets.get(&src.local) {
                    Some((dst.local, m.clone(), st.closure_targets_incomplete.contains(&src.local)))
                } else if st.closure_targets_incomplete.contains(&src.local) {
                    Some((dst.local, BTreeSet::new(), true))
                } else {
                    None
                }
            }
            _ => None,
        };
        let alias_may_write = match &s.kind {
            StmtKind::Assign(dst, Rvalue::Use(Operand::Copy(src) | Operand::Move(src) | Operand::Reborrow(src))) | StmtKind::Borrow { dst, src, .. } | StmtKind::Move { dst, src } if dst.is_bare() && src.is_bare() && st.closure_may_write.contains(&src.local) => {
                Some(dst.local)
            }
            _ => None,
        };
        // An unfinished object stored into another object, or captured, is reachable through that holder.
        let mut published: Vec<Local> = Vec::new();
        let field_write = {
            let mut w = false;
            s.kind.walk(&mut |u| w |= matches!(u, Use::Def(p) if !p.is_bare() && !self.handle_redef(s, p)));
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
        let addressed = self.addr_before(st, &defs);
        let stmt_home: Option<(Local, Local)> = if self.addressed.has_objects() {
            match &s.kind {
                StmtKind::Alloc { dst, arena: ArenaTarget::Home(h), .. }
                    if (dst.is_bare() || self.deref_class_handle_slot(dst).is_some())
                        && self.is_current_object_home(st, *h, region) =>
                {
                    Some((dst.local, *h))
                }
                StmtKind::Assign(dst, Rvalue::Use(Operand::Copy(x) | Operand::Move(x))) | StmtKind::Move { dst, src: x }
                    if (dst.is_bare() || self.deref_class_handle_slot(dst).is_some()) && x.is_bare() =>
                {
                    st.homed.get(&x.local).copied().map(|h| (dst.local, h))
                }
                _ => None,
            }
        } else {
            None
        };
        // #434: what each relocated buffer may name (and its owner), read from the state *before* the statement: the result may
        // overwrite its own source, and the kill below would then hide the identity being consumed.
        let consumed: Vec<storage::Source> = dead
            .iter()
            .map(|p| self.relocation_source(st, region, p))
            .collect();
        // `x = y` with `x` already proven to name `y`'s object is no redefinition of the object `x` names. The proof is a plain copy
        // (`same_object`), never a match of types, arenas or allocation sites, and never for a buffer value.
        let copied_object = match &s.kind {
            StmtKind::Assign(d, Rvalue::Use(Operand::Copy(sp))) if (d.is_bare() || self.deref_class_handle_slot(d).is_some()) && sp.is_bare() && d.local != sp.local && self.body.local(d.local).is_some_and(|x| !self.is_buf(x.ty)) => Some((d.local, sp.local)),
            _ => None,
        };
        let keep = copied_object.filter(|(x, y)| st.bufs.same_object(*x, *y)).map(|(x, _)| x);
        for d in &defs {
            self.kill_with(st, *d, keep == Some(*d));
        }
        if let Some((x, y)) = copied_object {
            st.bufs.set_same(x, y);
        }
        st.pts.extend(alias_pts);
        if let Some((l, m, inc)) = alias_ct {
            st.closure_targets.insert(l, m);
            if inc {
                st.closure_targets_incomplete.insert(l);
            }
        }
        if let Some((l, m, inc)) = new_ct {
            st.closure_targets.insert(l, m);
            if inc {
                st.closure_targets_incomplete.insert(l);
            }
        }
        if let Some(l) = alias_may_write {
            st.closure_may_write.insert(l);
        }
        if let Some(l) = new_may_write {
            st.closure_may_write.insert(l);
        }
        (st.fo, st.alloc_seen, st.repeated, st.fo_old, st.fo_poison) = fo_next;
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
            // A new instance of the site: no earlier local or handle may keep naming the object `fo[(site, _)]` describes.
            st.oid.retain(|_, o| *o != site);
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
                alts.map_ways(|mut a| { if let Some(r) = a.pairs.as_mut().and_then(|m| m.get_mut(dst)) { *r = Root::Old(match &*r { Root::By(l) => Some(l.clone()), Root::Old(l) => l.clone(), Root::Unrooted => None }); } a });
            }
            // Roots the earlier instance owned belong to that instance: the new one owns none, so a chain through it must not
            // be rebuilt out of them.
            st.rooted.retain(|_, o| *o != Own::Dyn(*dst));
            // The owner of a class value read out of a field of the earlier instance is no evidence for the new one.
            st.fv.retain(|_, o| *o != Own::Dyn(*dst));
            if !st.homed.is_empty() {
                st.homed.retain(|_, h| st.f.get(h) != Some(&Own::Dyn(*dst)));
            }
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
            let unproven_arenas: BTreeSet<Local> = st.pv.values().filter_map(Pv::ways).flatten().flat_map(|a| a.pairs.iter().flat_map(|m| m.iter())).filter(|(_, r)| matches!(r, Root::Unrooted)).map(|(n, _)| *n).collect();
            let fresh: BTreeMap<Local, BTreeSet<Own>> = unproven_arenas.into_iter().filter_map(|n| match Self::root_state(st, n) { Root::By(l) => Some((n, l)), _ => None }).collect();
            for pv in st.pv.values_mut() {
                pv.map_ways(|mut alt| {
                    for (n, root) in alt.pairs.iter_mut().flat_map(|m| m.iter_mut()) {
                        if let (Root::Unrooted, Some(leaves)) = (&*root, fresh.get(n)) {
                            *root = Root::By(leaves.clone());
                        }
                    }
                    alt
                });
            }
        }
        // A relocation consumes every storage its source may name and every local that may name any of them
        // (`Bufs::relocate`). It runs before the definitions of the statement are applied: the result of `b = bufGrow(&b, ..)`
        // is a new storage, never the one consumed.
        if !consumed.is_empty() {
            let candidates = self.buf_candidates(st);
            for src in &consumed {
                let entries = st.bufs.relocate(src, &candidates, &defs);
                self.cur.borrow_mut().fx.relocates.extend(entries);
            }
        }
        let field_reads: Vec<(Local, Local, Option<FieldId>, Option<Own>, bool, bool)> = gens.iter().filter_map(|g| Some((g.local, g.fv_holder?, g.fv_field.clone(), g.fv, g.fv_old, g.fv_poison))).collect();
        for g in gens {
            if let Some(o) = g.own {
                st.f.insert(g.local, o);
                if g.placed {
                    st.placed.insert(g.local);
                }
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
            if g.caps_opaque {
                st.caps_opaque.insert(g.local);
            }
            if g.caps_param_opaque {
                st.caps_param_opaque.insert(g.local);
            }
            if g.local_env {
                envs::mark_legacy_local(st, g.local);
            }
            match g.buf {
                Some(BufOp::Alloc(k)) => st.bufs.allocate(g.local, k),
                Some(BufOp::Empty(site)) => st.bufs.make_empty(g.local, site),
                Some(BufOp::Set(f)) => st.bufs.set(g.local, f),
                Some(BufOp::Publish(field)) => st.bufs.publish(g.local, field),
                None => {}
            }
            if let Some(o) = g.oid {
                st.oid.insert(g.local, o);
            }
            if let Some(o) = g.fv {
                st.fv.insert(g.local, o);
                if g.fv_old {
                    st.fv_old.insert(g.local);
                } else {
                    st.fv_old.remove(&g.local);
                }
            }
        }
        // #473: a by-value copy of text, an array or a `Vec` whose elements hold no handle is new storage in the arena it names: it
        // carries nothing of its source, so the source's pin or provenance neither protects nor poisons the copy.
        let value_copy = matches!(&s.kind, StmtKind::CopyInto { src, .. } if self.place_ty(src).is_some_and(|t| !crate::mir::plan::copy_holds_handles(self.tcx, t)));
        // #489: `copy_vec_into` allocates a fresh `Vec`/`SegVec` header and buffer in `arena`, deep-copying/re-homing `Callable`,
        // `Ref`/`ArenaRef`, and `String` elements, while shallow-copying plain values (including class handles: `value_ops.rs:208-218`).
        // The header itself lives in `arena`, but poison from either a bare or projected source must still propagate — and when a
        // source is projected without a proven non-poisoned field owner, mark the copy as poisoned so storing it cannot forge a fact.
        let vec_copy_src_poison = match &s.kind {
            StmtKind::CopyInto { dst, src, .. } if self.is_vec_copy(dst, src) => {
                // `copy_vec_into` allocates a fresh header and buffer in `arena`, deep-copying/re-homing `Callable`,
                // `Ref`/`ArenaRef`, and `String` elements, and shallow-copying plain values (class/enum handles: `value_ops.rs:208-218`).
                // Missing `fo` on a handle-free container (e.g. `Vec<i32>`/`SegVec<i32>`) must NOT poison the fresh copy
                // (PR #490 thread PRRT_kwDOUjWs-c7GifrS); explicit poison still propagates, and shallow-copied object handles
                // stay poisoned unless the source is bare and proven.
                let shallow_objs = self.place_ty(src).and_then(|t| self.tcx.vec_elem(t)).is_some_and(|e| self.tcx.holds_object(e));
                let poisoned = if src.is_bare() {
                    prev.pv.get(&src.local).or_else(|| st.pv.get(&src.local)).is_some_and(Pv::poisoned)
                } else {
                    match Self::class_field(src) {
                        Some((b, fk)) => {
                            let holder_poison = prev.pv.get(&b).or_else(|| st.pv.get(&b)).is_some_and(Pv::poisoned);
                            let field_poison = self.field_may_be_poisoned(st, b, &self.holder_class(src), fk);
                            let field_unproven = shallow_objs && Self::site_of(st, b).is_none_or(|site| !st.fo.contains_key(&(site, fk)) || st.fo_old.contains(&(site, fk)));
                            holder_poison || field_poison || field_unproven
                        }
                        None => shallow_objs || prev.pv.get(&src.local).or_else(|| st.pv.get(&src.local)).is_some_and(Pv::poisoned),
                    }
                };
                let src_unproven = shallow_objs
                    && (if src.is_bare() {
                        prev.pv.get(&src.local).or_else(|| st.pv.get(&src.local)).and_then(Pv::ways).is_none_or(|v| v.iter().any(|a| a.pairs.is_none()))
                    } else {
                        true
                    });
                Some(poisoned || src_unproven)
            }
            _ => None,
        };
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
            _ if value_copy || vec_copy_src_poison.is_some() => {}
            u => inputs.extend(self.local_input(u)),
        });
        // A statement that names neither a pointer nor an arena (a constant) writes static storage.
        let refs_ok = matches!(&s.kind, StmtKind::Assign(_, Rvalue::Closure { .. }));
        // A closure environment holds what it captured: a raw pointer captured from an unprotected arena is reached through the
        // closure after a poll, whatever arena the environment itself lives in.
        let how = if refs_ok { Derivation::Capture } else if vec_copy_src_poison.is_some() { Derivation::Bind } else { Derivation::Alias };
        self.derive(st, &defs, &inputs, how, &prev);
        if vec_copy_src_poison == Some(true) {
            for d in &defs {
                if let Some(pv) = st.pv.get_mut(d) {
                    pv.mark();
                }
            }
        }
        // #489: sound contained-read rule (RFC 0008 §17.1). Fail-closed: absence of `fo` and `fo_poison` is NOT evidence of containment.
        // Precedence:
        // 1. Valid `fo` (exact site and NOT explicitly poisoned) -> `field_read_pv`.
        // 2. Explicit field poison, or an unverified unknown call (`fo_poison_all`) -> `poisoned()`.
        // 3. `CallClosure` (`fo_poison_closure`) without independent containment proof -> `poisoned()`.
        // 4. Independent whole-program containment proof (`Summaries::field_is_contained`) -> `derive` (`None`).
        // 5. Otherwise -> `unproven()`.
        // #570: only the current owner of 1. is evidence of its own. Without it what is read through a `Many` holder stays `Many`.
        for (d, holder, field, owner, old, poison) in field_reads {
            let contained = field.as_ref().is_some_and(|f| self.sums.field_is_contained(f));
            let valid_owner = owner.filter(|_| !poison);
            if valid_owner.is_none() {
                if let Some(a) = &mut self.cur.borrow_mut().audit {
                    a.had_unproven_field_read = true;
                }
            }
            let pv = match valid_owner {
                Some(o) => Self::field_read_pv(st, &prev, holder, o, old),
                None if poison || st.fo_poison_all => Some(Pv::one(poisoned())),
                None if st.fo_poison_closure && !contained => Some(Pv::one(poisoned())),
                None if contained => None,
                None => Some(Pv::one(unproven())),
            };
            if let Some(mut pv) = pv.filter(|_| st.pv.contains_key(&d)) {
                if valid_owner.is_none() || old {
                    if let Some(many @ Pv::Many { .. }) = prev.pv.get(&holder).or_else(|| st.pv.get(&holder)) {
                        pv = pv.join(many);
                    }
                }
                st.pv.insert(d, pv);
            }
        }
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
                self.set_ref_pv(st, dst.local, Pv::of_pairs(pairs));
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
            let pv = match op.place().filter(|p| p.local == d && p.is_bare()) {
                Some(_) => match prev.pv.get(&d) {
                    Some(many @ Pv::Many { .. }) => many.clone(),
                    pv => Pv::of_pairs(pv.and_then(Pv::ways).filter(|a| a.len() == 1).and_then(|a| a.first()?.pairs.clone())),
                },
                None => self.ref_val_pairs(st, &op),
            };
            self.set_ref_pv(st, d, pv);
        }
        if let StmtKind::Observe { obs, object, value, .. } = &s.kind {
            // A new observation into this slot revokes the pin of every payload an earlier one produced (slot reuse, and
            // a loop's previous iteration): evidence names the slot, not the payload, so it must not outlive the pin.
            for alts in st.pv.values_mut() {
                alts.map_ways(|mut a| { a.obs.remove(&Pin::Obs(*obs)); a });
            }
            // The pin is one protection path next to where the target lives: the holder's arena for an `ArenaRef`, the
            // targets for an adaptive `Ref` (which may be Weak: the handle is no protection at all).
            let local = value.place().filter(|p| p.is_bare()).map(|p| p.local);
            let ty = local.and_then(|l| self.body.local(l)).map(|d| d.ty);
            // Both reference kinds are judged by where their *target* lives (`refs`, with `ref_old` for earlier arena
            // instances), never by where the reference itself is stored: a reference cloned out of a field of a dynamic
            // object into a lexical temporary still points into the dynamic arena. A reference this body cannot name (a
            // projected place, an unknown target) has unproven provenance.
            let (pairs, poison) = match value.place().and_then(|p| st.pv.get(&p.local)) {
                // The pin is new and holds; where the target lives was given up, and its claims stay on the payload (#570).
                Some(Pv::Many { claims }) => (None, *claims),
                _ if ty.is_some_and(|t| self.tcx.is_managed_ref(t)) => (self.ref_val_pairs(st, value).ways().and_then(|v| v.first()?.pairs.clone()), false),
                _ => (None, false),
            };
            st.pv.insert(*object, Pv::one(Alt { obs: BTreeSet::from([Pin::Obs(*obs)]), pairs, poison }));
        }
        // #440 case 4: a projected write (through any alias of a holder) of a value that may hold a buffer, or `CopyInto`/
        // `Promote`, may change what a field place names, so no revival survives it; a scalar field write cannot. A consumed
        // bare local takes its own revivals along. The statement's own store then revives its exact single-step place again.
        // Selective: a write drops only the revivals of the alias classes it may replace (the written field's and the buffer
        // fields of the class values it stores); an unknown destination or type, `CopyInto`/`Promote` drop them all.
        let mut drop_all = matches!(&s.kind, StmtKind::CopyInto { .. } | StmtKind::Promote { .. });
        let mut hit: BTreeSet<u32> = BTreeSet::new();
        let mut consumed_bases: Vec<Local> = Vec::new();
        s.kind.walk(&mut |u| match u {
            // `*x = ..` on a class handle redefines `x` (`kill` drops its facts); it replaces no field place.
            Use::Def(p) if self.handle_redef(s, p) => {}
            Use::Def(p) | Use::Consume(p) | Use::Op(Operand::Move(p)) if !p.is_bare() => match self.place_ty(p) {
                Some(t) if !self.may_hold_buf(t) => {}
                _ => match self.write_aliases(p) {
                    Some(a) => hit.extend(a),
                    None => drop_all = true,
                },
            },
            Use::Consume(p) => consumed_bases.push(p.local),
            _ => {}
        });
        if drop_all {
            st.bufs.invalidate_revived_fields();
        } else {
            st.bufs.invalidate_revived_classes(&hit);
        }
        for l in consumed_bases {
            st.bufs.drop_revived_of(l);
        }
        for k in revive {
            st.bufs.revive(&k);
        }
        let born = match &s.kind {
            StmtKind::RegionEnter(r) => Some(Own::Lex(*r)),
            StmtKind::ArenaCreateDynamic { dst, .. } => Some(Own::Dyn(*dst)),
            _ => None,
        };
        if let Some(o) = born {
            st.maybe.insert(o);
            st.end_instance(o);
            st.older.insert(o, st.created.clone());
            st.created.insert(o);
        }
        for d in tdef {
            let target = self.place_targets(st, &Place::local(d));
            let clone_targets = if matches!(s.kind, StmtKind::Ref(RefOp::Clone { .. })) { target.clone() } else if matches!(s.kind, StmtKind::Assign(_, Rvalue::Use(Operand::Move(_))) | StmtKind::Move { .. }) { from_clone.clone() } else { Tg::new() };
            st.live.insert(d, Lease { target, carrier: Self::ends_of(st, d), clone_targets });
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
            st.registered_all.insert(l, r);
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
        if !self.addressed.is_empty() {
            if let Some((d, h)) = stmt_home {
                st.homed.insert(d, h);
            }
            if let StmtKind::Borrow { src, rw: true, .. } = &s.kind {
                self.addr_mark_param_unknown(src.local);
            }
            self.addr_defined(st, addressed, matches!(s.kind, StmtKind::Ref(RefOp::Store { .. })), rep, Some(si));
            if let StmtKind::Assign(_, Rvalue::Closure { function, captures, modes, .. }) = &s.kind {
                self.addr_closure(st, function, captures, modes);
            }
            st.close_unsure();
        }
    }

    /// Whether `l` arrives by address or in place in a closure environment (its home comes from the caller, not `d.region`).
    fn is_captured_param(&self, l: Local) -> bool {
        let n = self.body.env_modes.len();
        n > 0 && self.body.locals.iter().enumerate().filter(|(_, d)| d.kind == LocalKind::Arg).take(n).enumerate().any(|(i, (li, _))| li == l.0 as usize && self.body.env_modes[i] != crate::hir::CaptureMode::ByValue)
    }

    #[allow(clippy::too_many_arguments)]
    fn ref_op(&self, st: &mut S, op: &RefOp, region: RegionId, rep: &mut Report, si: usize, gens: &mut Vec<Gen>, pend: &mut Vec<(Local, Own)>, wrote: &mut Vec<(Local, u32)>) {
        let owners = |a: &ArenaTarget| self.resolve(a, region, st).map_or_else(unknown_end, ends::arena);
        match op {
            RefOp::Create { dst, source, target, adaptive, object } => {
                let (o, t) = (self.resolve_owner(source, region, st), self.target_of_arena(target, region, st));
                let cur = self.names_current_instance(st, source, region);
                let old = if self.names_current_instance(st, target, region) { Tg::new() } else { t.clone() };
                self.conf(st, o, cur, &t, &old, "Create", !*adaptive, rep, Some(si));
                if dst.is_bare() {
                    // #434: the reference names the object it was created from, when that object's site is exactly known.
                    let oid = object.place().filter(|p| p.is_bare()).and_then(|p| Self::site_of(st, p.local));
                    gens.push(Gen { local: dst.local, tg: Some(t.clone()), carrier: Some(owners(source)), oid, ..Gen::default() });
                }
                if *adaptive {
                    self.establish(st, &t, "Create", rep, si);
                }
                // An object nobody placed may be anywhere, whatever `f` says. The handle need not be adaptive yet: a `Rehome` can make it so.
                if matches!(target, ArenaTarget::ObjectArena(l) | ArenaTarget::Home(l) if !st.placed.contains(l)) {
                    self.adapt(st, &unknown());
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
                        if let Some(c) = from.iter().find_map(|e| if let End::Arena(c) = e { (!self.outlives_holder(*c, d.region)).then_some(c) } else { None }) {
                            rep(Some(si), format!("T1: Clone into `_{}` is not proven to be a same-owner clone: it carries the kind of {c:?}, which can end before the variable", dst.local.0));
                        }
                        // Protected local lease: the clone is a counted lease whose logical owner is `LexicalOwner(eff(region))`,
                        // the arena the slot is registered in. That owner must be in `Scope(parent)` of any scoped target, and
                        // the registration (a `RegisterDrop` in exactly that arena) must follow before the region ends.
                        let owner = self.eff(region);
                        // `clone_same_owner` keeps the source's `RefKind` and does not reclassify it for this owner, so the
                        // Weak/Arena exemptions are not proven: check as if the clone were counted.
                        self.conf(st, Some(owner), true, &self.op_targets(st, src), &Tg::new(), "Clone", false, rep, Some(si));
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
            RefOp::Rehome { dst, owner, value, adaptive, keep } => {
                if *keep && !self.is_region_around(owner, region) {
                    rep(Some(si), format!("T1: a Rehome that keeps the handle names {owner:?}, which is not a region around the statement with an arena of its own"));
                }
                let (o, t) = (self.resolve_owner(owner, region, st), self.op_targets(st, value));
                let cur = self.names_current_instance(st, owner, region);
                // A kept handle is not classified for this owner, so like a clone it is judged as counted.
                self.conf(st, o, cur, &t, &Self::old_targets(st, value), "Rehome", !*adaptive && !*keep, rep, Some(si));
                if dst.is_bare() {
                    let oid = value.place().filter(|p| p.is_bare()).and_then(|p| st.oid.get(&p.local).copied());
                    let mut carrier = owners(owner);
                    if let ArenaTarget::Home(h) = owner {
                        if !self.is_captured_param(*h) {
                            if let Some(d) = self.body.local(*h).filter(|d| self.tcx.is_homed(d.ty)) {
                                carrier.insert(End::Arena(self.eff(d.region)));
                            }
                        }
                    }
                    gens.push(Gen { local: dst.local, tg: Some(t.clone()), carrier: Some(carrier), oid, ..Gen::default() });
                }
                // A value that is adaptive already satisfies I5'; only the conversion of an `ArenaRef` establishes it.
                if *adaptive && !value.place().and_then(|p| self.place_ty(p)).is_some_and(|ty| self.tcx.is_adap_ref(ty)) {
                    self.establish(st, &t, "Rehome", rep, si);
                }
            }
            RefOp::Store { slot, owner, value, fresh, adaptive } => {
                // #483: a `Store` into a local `Ref` variable acquires a lease that only the variable's registration releases. Fields,
                // payloads and elements have their own protocols (drop glue of the holder) and are not checked here.
                // The registration must be in exactly the arena of the slot's own region: an outer arena releases it after the variable's
                // region ended, an inner one before (the slot is then zeroed while still alive).
                if let Some(d) = self.body.local(slot.local).filter(|d| slot.is_bare() && self.is_ref_local(slot.local) && matches!(d.kind, LocalKind::Var | LocalKind::Val)) {
                    match st.registered_all.get(&slot.local) {
                        None => rep(Some(si), format!("T1: Store into the Ref slot _{} whose release is not registered on every path, so the new lease would never be released", slot.local.0)),
                        Some(r) if Own::Lex(*r) != self.eff(d.region) => rep(Some(si), format!("T1: Store into the Ref slot _{} whose release is registered in {:?}, not in the arena of the slot's own region ({:?})", slot.local.0, Own::Lex(*r), self.eff(d.region))),
                        Some(_) => {}
                    }
                }
                let t = self.op_targets(st, value);
                let cur = self.names_current_instance(st, owner, region);
                self.conf(st, self.resolve_owner(owner, region, st), cur, &t, &Self::old_targets(st, value), "Store", !*adaptive, rep, Some(si));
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
                } else if let Some((base, k)) = Self::class_field(slot) {
                    // So may anyone write an `ArenaRef` into the field.
                    let t = if *adaptive { t } else { rewritable(t) };
                    if let Some(pts) = tracked_pts(st, base) {
                        for s in pts.clone() {
                            st.frefs.entry((s, k)).or_default().extend(t.iter().copied());
                            if t.contains(&Own::AnyScoped) {
                                st.frefs_poison.insert((s, k));
                            }
                        }
                    } else if let Some(fid) = class_field_id(self.body, self.tcx, self.sums, slot) {
                        st.frefs_untracked_fields.insert(fid);
                    } else {
                        st.frefs_untracked_all = true;
                    }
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
        let dest_own = dest.filter(|o| !matches!(o, Own::SlotHome(_)));
        let (mut own, mut carrier, mut tg, mut buf) = (None, None, None, None);
        match op {
            IntrinsicOp::BufEmpty => (own, buf) = (Some(Own::Empty), Some(BufOp::Empty(site))),
            IntrinsicOp::ArenaOf => own = dest_own,
            IntrinsicOp::BufAlloc => (own, buf) = (buf_owner.filter(|_| a0.is_some_and(Place::is_bare)), Some(BufOp::Alloc(BufKey::Site(site)))),
            IntrinsicOp::BufGrow | IntrinsicOp::SegGrow if arena.is_some() => {
                if let Some(p) = a0 {
                    self.require_owner(&self.alts_of(st, p), buf_owner, dest, OwnerReq::AllowEmpty, &format!("T1: {op:?}: the source buffer is not proven to be owned by the destination arena"), rep, Some(si));
                }
                match a0 {
                    Some(p) if self.buf_local(p).is_some() || self.field_key(p).is_some() => dead.push(p.clone()),
                    _ => rep(Some(si), format!("T1: {op:?} of a buffer reached through a projection that is not one field, so its relocation cannot be tracked")),
                }
                (own, buf) = (dest_own, Some(BufOp::Alloc(BufKey::Site(site))));
            }
            IntrinsicOp::SlotStore if arena.is_some() => {
                match a0 {
                    Some(p) => self.require_owner(&self.alts_of(st, p), buf_owner, dest, OwnerReq::Strict, "T1: SlotStore: the buffer is not proven to be owned by the destination arena", rep, Some(si)),
                    None => rep(Some(si), "T1: SlotStore: the buffer is not proven to be owned by the destination arena".into()),
                }
                if let Some(v) = args.get(2) {
                    let ty = v.place().and_then(|p| self.place_ty(p)).filter(|t| self.tcx.is_managed_ref(*t));
                    if let Some(ty) = ty {
                        // `dest` is a buffer owner fact, which is dropped when its arena is created again: always the current instance.
                        self.conf(st, dest, true, &self.op_targets(st, v), &Self::old_targets(st, v), "SlotStore", !self.tcx.is_adap_ref(ty), rep, Some(si));
                    }
                }
            }
            IntrinsicOp::SlotLoad | IntrinsicOp::SlotTake => (carrier, tg) = (Some(buf_owner.map_or_else(unknown_end, ends::arena)), Some(unknown())),
            IntrinsicOp::SlotView | IntrinsicOp::SlotViewRw => carrier = Some(Ends::new()),
            _ => {}
        }
        // An element is reached through what the buffer was read from.
        if let (Some(c), Some(p)) = (&mut carrier, a0) {
            c.extend(self.object_ends(st, p));
        }
        let Some(d) = dst else { return };
        if d.is_bare() {
            gens.push(Gen { local: d.local, own, tg, carrier, buf, ..Gen::default() });
        } else if self.place_ty(d).is_some_and(|t| self.is_buf(t)) {
            self.field_store(st, region, d, own, rep, si);
            revive.extend(self.revive_key(d));
        }
    }

    // --- control flow ---

    fn succs(&self, bi: usize) -> Vec<BlockId> {
        self.body.blocks[bi].term.as_ref().map_or_else(Vec::new, |t| t.kind.successors())
    }

    /// One entry per position of `successors()`, in order: `Some(state)` for a feasible edge, `None` for one
    /// the observation flag rules out.
    fn edges<'s>(&self, bi: usize, st: &'s S) -> Vec<Option<Cow<'s, S>>> {
        let Some(term) = &self.body.blocks[bi].term else { return Vec::new() };
        let plain = || vec![Some(Cow::Borrowed(st)); term.kind.edge_count()];
        let TermKind::Switch { value: Operand::Copy(v) | Operand::Move(v), cases, otherwise: _ } = &term.kind else {
            return plain();
        };
        let Some(obs) = v.is_bare().then(|| st.flag.get(&v.local).copied()).flatten() else {
            return plain();
        };
        let refine = |absent: bool| {
            let mut g = st.clone();
            let o = g.obs.get_mut(&obs)?;
            o.st.remove(&if absent { ObsSt::Pinned } else { ObsSt::NoPin });
            (!o.st.is_empty()).then_some(Cow::Owned(g))
        };
        let mut out = Vec::with_capacity(cases.len() + 1);
        for (c, _) in cases {
            out.push(refine(*c != 0));
        }
        out.push(refine(cases.iter().all(|(c, _)| *c == 0)));
        #[cfg(test)]
        {
            let fault = certify::active_fault();
            if fault.drop_edge_entry {
                out.pop();
            } else if fault.skip_feasible_switch_edge {
                if let Some(slot) = out.iter_mut().find(|e| e.is_some()) {
                    *slot = None;
                }
            }
        }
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
        grown.bufs.set(b, Fact::of(Store::Known(k)));
        grown.bufs.mark_dead(k);
        let mut other = s();
        other.bufs.set(b, Fact::of(Store::Known(BufKey::Site(2))));
        for merged in [join(&grown, &other), join(&other, &grown)] {
            assert!(merged.bufs.fact(b).alts.len() == 2, "both possible storages are kept");
            assert!(merged.bufs.name_dead(b), "the path that relocated it still marks the local");
        }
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

    /// `f(k, r, a)` with an adaptive `r`, an `ArenaRef` `a` and one scoped arena, `Dyn(_9)`.
    fn with_refs<R>(f: impl FnOnce(&Ctx, Local, Local) -> R) -> R {
        let src = "class N {\n    id: i32\n    peer: Ref<N>\n}\nfun f(r: Ref<N>, a: ArenaRef<N>): i32 {\n    return if val x = r { x.id } else { 0 }\n}\nfun main(): i32 { return f(None, None) }\n";
        let mut checked = crate::frontend::check(src);
        assert!(checked.is_ok(), "{:?}", checked.diagnostics);
        let (hir, report) = (checked.hir.take().unwrap(), checked.report.take().unwrap());
        let mono = crate::mono::monomorphize(&hir, &mut checked.tcx, &report).unwrap();
        let bodies = crate::mir::build::build_program(&mono, &checked.tcx).unwrap();
        let sums = Summaries::default();
        let mut cx = make_ctx(bodies.iter().find(|b| b.name == "f").unwrap(), &checked.tcx, None, &sums);
        cx.scoped.insert(SCOPED, Some(RegionId(0)));
        f(&cx, Local(1), Local(2))
    }

    const SCOPED: Local = Local(9);

    #[test]
    fn an_unknown_target_is_narrowed_for_an_adaptive_ref_and_only_while_the_state_is_closed() {
        with_refs(|cx, r, a| {
            let (closed, open) = (s(), S { adap_open: true, ..s() });
            let at = |st: &S, l: Local| cx.place_targets(st, &Place::local(l));
            let not_scoped = BTreeSet::from([Own::NotScoped]);
            assert_eq!(at(&closed, r), not_scoped);
            assert_eq!(at(&open, r), unknown());
            assert_eq!((at(&closed, a), at(&open, a)), (unknown(), unknown()), "an ArenaRef may point anywhere");
            assert_eq!((cx.expand(&at(&closed, r)), cx.expand(&at(&open, r))), (vec![], vec![Own::Dyn(SCOPED)]));
            // Once the state is open, what was found before holds for a value in a local of the body's own, and for nothing that others can write.
            let (value, other) = (Local(cx.body.locals.iter().position(|d| d.kind == LocalKind::Temp && cx.tcx.is_adap_ref(d.ty)).unwrap() as u32), S { adap_open: true, refs: [(r, not_scoped.clone())].into(), ..s() });
            let kept = S { refs: [(value, not_scoped.clone())].into(), ..other.clone() };
            assert_eq!((at(&kept, value), at(&other, r)), (not_scoped.clone(), unknown()), "`r` is a parameter: in the body of a closure it may be a variable outside");
            let object = Local(cx.body.locals.iter().position(|d| cx.is_class_value(d.ty)).unwrap() as u32);
            let field = |adap_open| cx.place_targets(&S { adap_open, pts: [(object, [7].into())].into(), frefs: [((7, 1), not_scoped.clone())].into(), ..s() }, &Place { local: object, proj: vec![Proj::Deref, Proj::Field(1)] });
            assert_eq!((field(false), field(true)), (not_scoped.clone(), unknown()));
            // Only the unknown part of a set is narrowed: a scoped arena that was tracked stays.
            let known = S { refs: BTreeMap::from([(r, BTreeSet::from([Own::Dyn(SCOPED), Own::AnyScoped]))]), ..s() };
            assert_eq!(at(&known, r), BTreeSet::from([Own::Dyn(SCOPED), Own::NotScoped]));
        });
    }

    #[test]
    fn a_join_keeps_only_what_every_path_proves_about_an_adaptive_target() {
        with_refs(|cx, _, _| {
            let r = Local(cx.body.locals.iter().position(|d| d.kind == LocalKind::Temp && cx.tcx.is_adap_ref(d.ty)).unwrap() as u32);
            let with = |tg: Option<Tg>, adap_open| S { refs: tg.into_iter().map(|t| (r, t)).collect(), adap_open, ..s() };
            let not_scoped = || Some(BTreeSet::from([Own::NotScoped]));
            let may = |st: &S| !cx.expand(&cx.place_targets(st, &Place::local(r))).is_empty();
            // (one path, the other, whether the target may be scoped after the join)
            for (x, y, want) in [
                (with(not_scoped(), false), with(not_scoped(), false), false),
                (with(None, false), with(not_scoped(), false), false),
                (with(not_scoped(), false), with(Some(unknown()), true), true),
                (with(not_scoped(), false), with(None, true), true),
                (with(not_scoped(), false), with(Some(BTreeSet::from([Own::Dyn(SCOPED)])), false), true),
                // Read before anything was converted on either path: a later conversion does not move the target.
                (with(not_scoped(), false), with(not_scoped(), true), false),
            ] {
                let (xy, yx) = (join(&x, &y), join(&y, &x));
                assert!(xy == yx && join(&x, &x) == x, "symmetric and idempotent");
                assert_eq!(xy.adap_open, x.adap_open || y.adap_open, "an open path is never closed again");
                assert_eq!(may(&xy), want, "{:?} {} with {:?} {}", x.refs, x.adap_open, y.refs, y.adap_open);
                assert!(may(&xy) || !(may(&x) || may(&y)), "the join proves nothing a path does not");
            }
        });
    }

    #[test]
    fn an_object_is_placed_only_if_every_path_placed_the_value_it_has_now() {
        with_refs(|cx, r, _| {
            let placed = || S { placed: BTreeSet::from([r]), ..s() };
            assert!(join(&placed(), &placed()).placed.contains(&r));
            assert!(!join(&placed(), &s()).placed.contains(&r) && !join(&s(), &placed()).placed.contains(&r), "one path is not enough");
            let mut st = placed();
            cx.kill(&mut st, r);
            assert!(st.placed.is_empty(), "a new value has to be placed again");
        });
    }

    #[test]
    fn a_target_that_is_only_not_scoped_proves_no_owner_no_protection_and_no_freshness() {
        with_refs(|cx, r, _| {
            let st = S { refs: BTreeMap::from([(r, BTreeSet::from([Own::NotScoped]))]), ..s() };
            assert_eq!(cx.target_pairs(&st, Some(r), st.refs.get(&r)), None, "SP");
            assert_eq!((cx.ref_target_of(&st, Own::NotScoped), cx.cap_target_of(Own::NotScoped)), (None, None), "freshness of a result");
            assert!(!cx.outlives_holder(Own::NotScoped, RegionId(0)), "lifetime");
            assert!(Ctx::chain(&S { rooted: BTreeMap::from([(SCOPED, Own::NotScoped)]), ..s() }, SCOPED, &mut BTreeSet::new()).is_none(), "root");
            // What an observation of it yields is an object in no arena this body can name.
            let (b, observe) = cx.body.blocks.iter().flat_map(|b| &b.stmts).enumerate().find(|(_, s)| matches!(s.kind, StmtKind::Observe { .. })).unwrap();
            let StmtKind::Observe { obs, object, absent, .. } = observe.kind.clone() else { unreachable!() };
            let observe = Statement { kind: StmtKind::Observe { obs, object, absent, value: Operand::Copy(Place::local(r)) }, ..observe.clone() };
            let mut after = S { refs: BTreeMap::new(), ..s() };
            assert_eq!((run_stmt(cx, &mut after, &observe), b > 0), (vec![], true));
            assert_eq!(after.obs[&obs].target, BTreeSet::from([Own::NotScoped]));
            assert!(!after.f.contains_key(&object), "owner");
            assert!(after.pv[&object].ways().unwrap().iter().all(|a| a.pairs.is_none()), "protection");
        });
    }

    #[test]
    fn a_create_trusts_the_arena_of_an_object_only_if_the_object_is_known_to_be_there() {
        with_refs(|cx, r, _| {
            // The object, which `f` puts into a free arena of this body, and provenance that agrees with that or names the scoped one.
            let (object, free) = (Local(3), Own::Dyn(Local(8)));
            let known = BTreeMap::from([(object, Pv::from([alt(&[(8, Root::Unrooted)], &[])]))]);
            let other = BTreeMap::from([(object, Pv::from([alt(&[(9, Root::Unrooted)], &[])]))]);
            for (pv, placed, open) in [(known.clone(), true, false), (known, false, true), (other, true, true)] {
                for adaptive in [true, false] {
                    *cx.cur.borrow_mut() = BlockOut::default();
                    let mut st = S { f: BTreeMap::from([(object, free)]), pv: pv.clone(), placed: placed.then_some(object).into_iter().collect(), ..s() };
                    let create = RefOp::Create { dst: Place::local(r), source: ArenaTarget::Root, target: ArenaTarget::ObjectArena(object), object: Operand::Copy(Place::local(object)), adaptive };
                    cx.ref_op(&mut st, &create, RegionId(0), &mut |_, _| {}, 0, &mut vec![], &mut vec![], &mut vec![]);
                    // A plain handle establishes nothing, so only an object that may be anywhere counts for it.
                    let open = open && (adaptive || !placed);
                    assert_eq!((st.adap_open, cx.cur.borrow().fx.adapts.contains(&None)), (open, open), "{pv:?} {placed} {adaptive}");
                }
            }
        });
    }

    #[test]
    fn what_a_conversion_does_to_the_state_and_to_the_contract_depends_on_whose_arena_it_targets() {
        with_refs(|cx, r, _| {
            let none = BTreeSet::new;
            for (target, open, adapts, error) in [
                (Own::Dyn(SCOPED), true, none(), true),
                (Own::AnyScoped, true, BTreeSet::from([None]), false),
                (Own::Param(r), false, BTreeSet::from([Some(0)]), false),
                (Own::RefArg(1), false, BTreeSet::from([Some(1)]), false),
                (Own::Sink, false, BTreeSet::from([None]), false),
                (Own::CallerParent, false, BTreeSet::from([None]), false),
                (Own::Dyn(Local(8)), false, none(), false),
                (Own::Lex(RegionId(0)), false, none(), false),
                (Own::Root, false, none(), false),
                (Own::Fresh, false, none(), false),
                (Own::NotScoped, false, none(), false),
            ] {
                *cx.cur.borrow_mut() = BlockOut::default();
                let (mut st, mut found) = (s(), Vec::new());
                cx.establish(&mut st, &BTreeSet::from([target]), "test", &mut |_, m| found.push(m), 0);
                assert_eq!((st.adap_open, cx.cur.borrow().fx.adapts.clone()), (open, adapts), "{target:?}");
                assert_eq!(found.iter().any(|m| m.starts_with("I5'")), error, "{target:?}: {found:?}");
            }
        });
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
        a.bufs.mark_published(BufKey::Site(1));
        assert!(join(&a, &s()).bufs.is_published(&BufKey::Site(1)));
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
        let cx = Ctx { body, tcx: &checked.tcx, pushed: BTreeSet::new(), scoped: BTreeMap::new(), unscoped: BTreeSet::new(), by_address: BTreeSet::new(), addressed: Addressed::default(), site_base: site_bases(body), site_class: BTreeMap::new(), sums: &Summaries::default(), defer: false, collect_audit: false, cur: Default::default(), sp: None, classes: Default::default(), paths: Default::default(), aliases: Default::default(), env_meta: None, of_made: std::cell::Cell::new(false) };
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
        st.pv.insert(l, Pv::from([Alt { pairs: Some(BTreeMap::from([(Local(9), Root::Old(None))])), obs: BTreeSet::new(), poison: false }]));
        assert_eq!(Ctx::field_owner_fact(&st, l), None);
        // Unproven provenance proves no owner either.
        st.pv.insert(l, Pv::from([Alt { pairs: None, obs: BTreeSet::new(), poison: false }]));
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
                    site_class.insert(site_bases(body)[bi] + si as u32, SiteClass::from(class.as_str()));
                }
            }
        }
        let cx = Ctx { body, tcx: &checked.tcx, pushed: BTreeSet::new(), scoped: BTreeMap::new(), unscoped: BTreeSet::new(), by_address: BTreeSet::new(), addressed: Addressed::default(), site_base: site_bases(body), site_class: site_class.clone(), sums: &Summaries::default(), defer: false, collect_audit: false, cur: Default::default(), sp: None, classes: Default::default(), paths: Default::default(), aliases: Default::default(), env_meta: None, of_made: std::cell::Cell::new(false) };
        let site_of_class = |c: &str| *site_class.iter().find(|(_, k)| k.instance == c).map(|(s, _)| s).unwrap();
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

    /// #426.1a: what `Summaries::of` proves about the `Ref` result of each callee.
    /// #426.1a: `FreshFree` needs the `ArenaCreateDynamic` that makes the arena; a `Fresh(n)` naming a hidden local nobody created
    /// proves nothing.
    #[test]
    fn fresh_free_needs_the_arena_creation() {
        let src = "class Node { id: i32 }\nclass Ctx { n: i32 }\nfun make(c: Ctx): ArenaRef<Node> { return Node(4) }\n\
fun main(): i32 {\n    val z = make(Ctx(1))\n    return 0\n}\n";
        let mut checked = crate::frontend::check(src);
        assert!(checked.is_ok(), "{:?}", checked.diagnostics);
        let (hir, report) = (checked.hir.take().unwrap(), checked.report.take().unwrap());
        let mono = crate::mono::monomorphize(&hir, &mut checked.tcx, &report).unwrap();
        let mut bodies = crate::mir::build::build_program(&mono, &checked.tcx).unwrap();
        assert_eq!(Summaries::of(&bodies, &checked.tcx).ref_results.get("make"), Some(&BTreeSet::from([RefTarget::FreshFree])));
        let make = bodies.iter_mut().find(|b| b.name == "make").unwrap();
        let before: usize = make.blocks.iter().map(|b| b.stmts.len()).sum();
        make.blocks.iter_mut().for_each(|b| b.stmts.retain(|s| !matches!(s.kind, StmtKind::ArenaCreateDynamic { .. })));
        assert!(make.blocks.iter().map(|b| b.stmts.len()).sum::<usize>() < before, "the body had an ArenaCreateDynamic to remove");
        assert!(matches!(Summaries::of_checked(&bodies, &checked.tcx), Err((name, u)) if name == "make" && u.rule == certify::Rule::C2 && u.what.contains("rooted")));
    }

    #[test]
    fn ref_results_name_the_arguments_or_a_fresh_arena() {
        let src = "class Node { id: i32 }\nclass Ctx { n: i32 }\n\
fun relay(x: ArenaRef<Node>): ArenaRef<Node> { return x }\n\
fun relay_ref(x: Ref<Node>): Ref<Node> { return x }\n\
fun relay_arg_or_none(x: ArenaRef<Node>, useX: bool): ArenaRef<Node> {\n    if (useX) { return x }\n    return None\n}\n\
fun make(c: Ctx): ArenaRef<Node> { return Node(4) }\n\
fun make0(): ArenaRef<Node> { return Node(4) }\n\
fun make1(v: i32): ArenaRef<Node> { return Node(v) }\n\
fun main(): i32 {\n    val x: ArenaRef<Node> = Node(7)\n    val y = relay(x)\n    val xr: Ref<Node> = x\n    val r = relay_ref(xr)\n    val m = relay_arg_or_none(x, true)\n    val z = make(Ctx(1))\n    val a = make0()\n    val b = make1(4)\n    return 0\n}\n";
        let mut checked = crate::frontend::check(src);
        assert!(checked.is_ok(), "{:?}", checked.diagnostics);
        let (hir, report) = (checked.hir.take().unwrap(), checked.report.take().unwrap());
        let mono = crate::mono::monomorphize(&hir, &mut checked.tcx, &report).unwrap();
        let bodies = crate::mir::build::build_program(&mono, &checked.tcx).unwrap();
        let sums = Summaries::of(&bodies, &checked.tcx);
        assert_eq!(sums.ref_results.get("relay"), Some(&BTreeSet::from([RefTarget::Arg(0)])));
        // #474: a `Ref<Node>` relay and an argument-or-`None` relay both name only the argument.
        for f in ["relay_ref", "relay_arg_or_none"] {
            assert_eq!(sums.ref_results.get(f), Some(&BTreeSet::from([RefTarget::Arg(0)])), "{f}");
        }
        // #473: the no-argument and scalar-argument shapes are `FreshFree` too, so the SP fixtures cover that summary.
        for f in ["make", "make0", "make1"] {
            assert_eq!(sums.ref_results.get(f), Some(&BTreeSet::from([RefTarget::FreshFree])), "{f}");
        }
    }

    #[test]
    fn a_handle_to_an_earlier_instance_is_recorded_as_a_scope_fact_only() {
        let src = "class Child { n: i32 }\nclass Parent { child: Child }\nfun main(): i32 {\n    val parent: ArenaRef<Parent> = Parent(Child(1))\n    return 0\n}\n";
        let mut checked = crate::frontend::check(src);
        assert!(checked.is_ok(), "{:?}", checked.diagnostics);
        let (hir, report) = (checked.hir.take().unwrap(), checked.report.take().unwrap());
        let mono = crate::mono::monomorphize(&hir, &mut checked.tcx, &report).unwrap();
        let bodies = crate::mir::build::build_program(&mono, &checked.tcx).unwrap();
        let body = bodies.iter().find(|b| b.name == "main").unwrap();
        let cx = Ctx { body, tcx: &checked.tcx, pushed: BTreeSet::new(), scoped: BTreeMap::new(), unscoped: BTreeSet::new(), by_address: BTreeSet::new(), addressed: Addressed::default(), site_base: site_bases(body), site_class: BTreeMap::new(), sums: &Summaries::default(), defer: false, collect_audit: false, cur: Default::default(), sp: None, classes: Default::default(), paths: Default::default(), aliases: Default::default(), env_meta: None, of_made: std::cell::Cell::new(false) };
        let local_of = |c: &str| Local(body.locals.iter().position(|l| crate::mono::class_instance_name(&checked.tcx, checked.tcx.deref_ty(l.ty)).as_deref() == Some(c) && l.kind == LocalKind::Temp).unwrap() as u32);
        let (parent_l, child_l) = (local_of("Parent"), local_of("Child"));
        let n = Local(2);
        let mut stmt = body.blocks[0].stmts[0].clone();
        stmt.kind = StmtKind::Assign(Place { local: parent_l, proj: vec![Proj::Deref, Proj::Field(0)] }, Rvalue::Use(Operand::Copy(Place::local(child_l))));
        let state = |root: Root| {
            let mut st = s();
            st.pts.insert(parent_l, BTreeSet::from([7]));
            st.f.insert(child_l, Own::Dyn(n));
            st.pv.insert(child_l, Pv::from([Alt { pairs: Some(BTreeMap::from([(n, root)])), obs: BTreeSet::new(), poison: false }]));
            st
        };
        // The handle names the earlier instance of `_2`: the owner is kept for its scope but marked as no proof about the
        // current instance.
        let old = cx.fo_transfer(&state(Root::Old(None)), &stmt, 9);
        assert_eq!((old.0.get(&(7, 0)), old.3.contains(&(7, 0))), (Some(&Own::Dyn(n)), true));
        // Control: the handle names the current instance.
        let cur = cx.fo_transfer(&state(Root::Unrooted), &stmt, 9);
        assert_eq!((cur.0.get(&(7, 0)), cur.3.contains(&(7, 0))), (Some(&Own::Dyn(n)), false));
    }

    #[test]
    fn a_field_owner_from_an_earlier_instance_keeps_its_scope_but_gets_no_order_exemption() {
        let src = "fun main(): i32 {\n    return 0\n}\n";
        let mut checked = crate::frontend::check(src);
        assert!(checked.is_ok(), "{:?}", checked.diagnostics);
        let (hir, report) = (checked.hir.take().unwrap(), checked.report.take().unwrap());
        let mono = crate::mono::monomorphize(&hir, &mut checked.tcx, &report).unwrap();
        let bodies = crate::mir::build::build_program(&mono, &checked.tcx).unwrap();
        let body = bodies.iter().find(|b| b.name == "main").unwrap();
        // `_2` (target) and `_3` (owner) are scoped arenas of the same lexical parent r0; `_4` is not a scoped arena of this body.
        let scoped = BTreeMap::from([(Local(2), Some(RegionId(0))), (Local(3), Some(RegionId(0)))]);
        let cx = Ctx { body, tcx: &checked.tcx, pushed: BTreeSet::new(), scoped, unscoped: BTreeSet::new(), by_address: BTreeSet::new(), addressed: Addressed::default(), site_base: site_bases(body), site_class: BTreeMap::new(), sums: &Summaries::default(), defer: false, collect_audit: false, cur: Default::default(), sp: None, classes: Default::default(), paths: Default::default(), aliases: Default::default(), env_meta: None, of_made: std::cell::Cell::new(false) };
        let read = Local(5);
        let create = Statement { span: Default::default(), node: None, kind: StmtKind::Ref(RefOp::Create { dst: Place::local(Local(1)), source: ArenaTarget::ObjectArena(read), target: ArenaTarget::Fresh(2), object: Operand::Const(Const::Int(0)), adaptive: false }), debug: None, region: RegionId(0) };
        // `_3` and `_4` were both made after the target `_2` in the current instances: a Weak lease, excused by the order.
        let run = |owner: Local, old: bool| {
            let mut st = s();
            st.created.insert(Own::Dyn(Local(2)));
            for o in [3, 4] {
                st.created.insert(Own::Dyn(Local(o)));
                st.older.insert(Own::Dyn(Local(o)), BTreeSet::from([Own::Dyn(Local(2))]));
            }
            st.fv.insert(read, Own::Dyn(owner));
            if old {
                st.fv_old.insert(read);
            }
            let mut found = Vec::new();
            cx.stmt(&mut st, &create, 0, 0, &mut |_, m| found.push(m));
            found.into_iter().filter(|m| m.starts_with("Conf:")).collect::<Vec<_>>()
        };
        // In the scope of the target's parent the lease is fine whichever instance the owner is: the scope fact survives.
        assert_eq!(run(Local(3), false), Vec::<String>::new());
        assert_eq!(run(Local(3), true), Vec::<String>::new());
        // Outside it only the order of the current instances excuses the lease, so an earlier instance gets no excuse.
        assert_eq!(run(Local(4), false), Vec::<String>::new());
        assert!(run(Local(4), true).iter().any(|m| m.contains("Conf: Create")), "{:?}", run(Local(4), true));
    }

    // #470: the provenance of a class value read out of a field of an object in another arena. Each test runs the real read
    // statement `x = holder.f` through `Ctx::stmt` (`fo_transfer`, the gens, `derive`, `field_read_pv`).

    /// A `Parent { child: Child }` body, its `Parent` handle (`holder`) and `Child` handle (`x`), and the statements `holder.f = x`
    /// and `x = holder.f`. The holder's allocation site is 7.
    pub(super) fn with_field_fixture<R>(f: impl FnOnce(&Ctx, Local, Local, &Statement, &Statement) -> R) -> R {
        with_field_fixture_in(BTreeMap::new(), f)
    }

    /// As `with_field_fixture`, with these allocation sites and the classes they build (`site_class`).
    fn with_field_fixture_in<R>(site_class: BTreeMap<u32, SiteClass>, f: impl FnOnce(&Ctx, Local, Local, &Statement, &Statement) -> R) -> R {
        let src = "class Child { n: i32 }\nclass Parent { child: Child }\nfun main(): i32 {\n    val parent: ArenaRef<Parent> = Parent(Child(1))\n    return 0\n}\n";
        let mut checked = crate::frontend::check(src);
        assert!(checked.is_ok(), "{:?}", checked.diagnostics);
        let (hir, report) = (checked.hir.take().unwrap(), checked.report.take().unwrap());
        let mono = crate::mono::monomorphize(&hir, &mut checked.tcx, &report).unwrap();
        let bodies = crate::mir::build::build_program(&mono, &checked.tcx).unwrap();
        let body = bodies.iter().find(|b| b.name == "main").unwrap();
        let cx = Ctx { body, tcx: &checked.tcx, pushed: BTreeSet::new(), scoped: BTreeMap::new(), unscoped: BTreeSet::new(), by_address: BTreeSet::new(), addressed: Addressed::default(), site_base: site_bases(body), site_class, sums: &Summaries::default(), defer: false, collect_audit: false, cur: Default::default(), sp: None, classes: Default::default(), paths: Default::default(), aliases: Default::default(), env_meta: None, of_made: std::cell::Cell::new(false) };
        let local_of = |c: &str| Local(body.locals.iter().position(|l| crate::mono::class_instance_name(&checked.tcx, checked.tcx.deref_ty(l.ty)).as_deref() == Some(c) && l.kind == LocalKind::Temp).unwrap() as u32);
        let (holder, x) = (local_of("Parent"), local_of("Child"));
        let field = Place { local: holder, proj: vec![Proj::Deref, Proj::Field(0)] };
        let mut store = body.blocks[0].stmts[0].clone();
        store.kind = StmtKind::Assign(field.clone(), Rvalue::Use(Operand::Copy(Place::local(x))));
        let mut load = store.clone();
        load.kind = StmtKind::Assign(Place::local(x), Rvalue::Use(Operand::Copy(field)));
        f(&cx, holder, x, &load, &store)
    }

    pub(super) fn alt(pairs: &[(u32, Root)], obs: &[u32]) -> Alt {
        Alt { pairs: Some(pairs.iter().map(|(n, r)| (Local(*n), r.clone())).collect()), obs: obs.iter().map(|o| Pin::Obs(Local(*o))).collect(), poison: false }
    }

    /// The state `x = holder.f` runs in: the holder is the newest object of site 7 with the given provenance, `fo` says the
    /// field holds a value owned by `owner` (`old`: through a handle to an earlier instance), and `rooted` arenas have a strong root.
    pub(super) fn read_state(holder: Local, holder_pv: Vec<Alt>, owner: Own, old: bool, rooted: &[u32]) -> S {
        let mut st = s();
        st.pts.insert(holder, BTreeSet::from([7]));
        st.fo.insert((7, 0), owner);
        if old {
            st.fo_old.insert((7, 0));
        }
        st.pv.insert(holder, holder_pv.into_iter().collect());
        // Observation slot 9 pins the arena of the value (the only pin a read may inherit).
        st.obs.insert(Local(9), Obs { born: BTreeSet::from([RegionId(0)]), target: BTreeSet::from([owner]), st: BTreeSet::from([ObsSt::Pinned]) });
        for n in rooted {
            st.rooted.insert(Local(*n), Own::Root);
        }
        st
    }

    pub(super) fn run_stmt(cx: &Ctx, st: &mut S, stmt: &Statement) -> Vec<String> {
        let mut found = Vec::new();
        cx.stmt(st, stmt, 0, 0, &mut |_, m| found.push(m));
        found
    }

    pub(super) const A: u32 = 20;
    pub(super) const B: u32 = 21;

    // #604: a stored object has to be kept by the arena of the object that stores it. The holder is in the free arena `A`, the
    // content in `B`, made after `A`; `M` is a third arena between them.

    const M: u32 = 22;

    fn with_content_fixture(f: impl FnOnce(&Ctx, Local, Local, &Statement)) {
        with_field_fixture(|fixture, holder, x, _, store| {
            let cx = Ctx { body: fixture.body, tcx: fixture.tcx, pushed: BTreeSet::new(), scoped: BTreeMap::new(), unscoped: BTreeSet::from([Local(A), Local(B), Local(M)]), by_address: BTreeSet::new(), addressed: Addressed::default(), site_base: site_bases(fixture.body), site_class: BTreeMap::new(), sums: fixture.sums, defer: false, collect_audit: false, cur: Default::default(), sp: None, classes: Default::default(), paths: Default::default(), aliases: Default::default(), env_meta: None, of_made: std::cell::Cell::new(false) };
            f(&cx, holder, x, store)
        })
    }

    /// The state the store of `x` into `holder.f` runs in: each handle with the root state its pointer facts have.
    fn content_state(holder: Local, x: Local, holder_root: Root, value_root: Root, rooted: &[(u32, Own)]) -> S {
        let mut st = s();
        for (l, n, root) in [(holder, A, holder_root), (x, B, value_root)] {
            st.f.insert(l, Own::Dyn(Local(n)));
            st.pv.insert(l, Pv::from([alt(&[(n, root)], &[])]));
        }
        for n in [A, M, B] {
            let before = st.created.clone();
            st.older.insert(Own::Dyn(Local(n)), before);
            st.created.insert(Own::Dyn(Local(n)));
        }
        st.rooted.extend(rooted.iter().map(|(n, o)| (Local(*n), *o)));
        st
    }

    fn refused(cx: &Ctx, st: &mut S, store: &Statement) -> bool {
        run_stmt(cx, st, store).iter().any(|m| m.contains("that holds it"))
    }

    fn arena_made_again(cx: &Ctx, st: &mut S, store: &Statement, n: u32) {
        let create = Statement { kind: StmtKind::ArenaCreateDynamic { dst: Local(n), parent: ArenaTarget::Root, scoped: false }, ..store.clone() };
        run_stmt(cx, st, &create);
    }

    #[test]
    fn a_stored_object_is_kept_only_by_a_chain_of_roots_that_leads_to_its_holder() {
        with_content_fixture(|cx, holder, x, store| {
            let by = || Root::By(BTreeSet::from([Own::Sink]));
            let is_refused = |rooted: &[(u32, Own)]| refused(cx, &mut content_state(holder, x, by(), by(), rooted), store);
            let (sink, a, b, m) = (Own::Sink, Own::Dyn(Local(A)), Own::Dyn(Local(B)), Own::Dyn(Local(M)));
            assert!(is_refused(&[(A, sink), (B, sink)]), "beside the holder");
            assert!(!is_refused(&[(A, sink), (B, a)]), "held by the holder");
            assert!(!is_refused(&[(A, sink), (M, a), (B, m)]), "held through a third arena");
            assert!(is_refused(&[(A, sink), (M, sink), (B, m)]), "a chain that does not reach the holder");
            assert!(is_refused(&[(M, b), (B, m)]), "a cycle of roots");
            assert!(!is_refused(&[(A, sink), (B, Own::Root)]), "never freed");
        });
    }

    /// A root belongs to the instance it was registered for, in both directions.
    #[test]
    fn a_root_of_one_instance_says_nothing_about_another() {
        with_content_fixture(|cx, holder, x, store| {
            let by = || Root::By(BTreeSet::from([Own::Sink]));
            let held = [(A, Own::Sink), (B, Own::Dyn(Local(A)))];
            // The content's arena is made again: the root of the earlier instance is gone, the value is the earlier one.
            let mut st = content_state(holder, x, by(), by(), &held);
            arena_made_again(cx, &mut st, store, B);
            assert_eq!(st.rooted.get(&Local(B)), None);
            // The holder's arena is made again: what it owned is gone, and the old handle of the holder is `Old`.
            let mut st = content_state(holder, x, by(), by(), &held);
            arena_made_again(cx, &mut st, store, A);
            assert_eq!(st.rooted.get(&Local(B)), None);
            assert_eq!(cx.ident(&ArenaTarget::ObjectArena(holder), store.region, &st), Ident::Old(Local(A)));
        });
    }

    /// #604 (#533, PR 2): the value made on one path only is refused from its one-sided `pv` and `older`.
    /// The two earlier-instance cases stay unjudged and are handed to #574 (decision D5, 2026-12-30).
    #[test]
    fn an_earlier_instance_or_a_value_of_one_path_is_not_judged_yet() {
        with_content_fixture(|cx, holder, x, store| {
            let by = || Root::By(BTreeSet::from([Own::Sink]));
            let beside = [(A, Own::Sink), (B, Own::Sink)];
            assert!(!refused(cx, &mut content_state(holder, x, Root::Old(None), by(), &beside), store), "an earlier holder (#574)");
            assert!(!refused(cx, &mut content_state(holder, x, by(), Root::Old(None), &beside), store), "earlier content (#574)");
            let mut made = content_state(holder, x, by(), by(), &beside);
            made.maybe.extend([Own::Dyn(Local(A)), Own::Dyn(Local(M)), Own::Dyn(Local(B))]);
            let mut not_made = content_state(holder, x, by(), by(), &[(A, Own::Sink)]);
            not_made.end_instance(Own::Dyn(Local(B)));
            not_made.maybe.extend([Own::Dyn(Local(A)), Own::Dyn(Local(M))]);
            not_made.f.remove(&x);
            not_made.pv.remove(&x);
            assert!(refused(cx, &mut join(&made, &not_made), store), "made on one path only");
        });
    }

    /// #533 PR 2: a field read, a call result, or a closure capture keeps explicit `Lex`/`scoped` obligations after poison,
    /// without recovering positive target knowledge for free arenas.
    #[test]
    fn a_poisoned_field_keeps_its_lexical_and_scoped_obligations() {
        let src = "class N { id: i32 }\n\
class H { r: ArenaRef<N> }\n\
fun relay(h: H): H { return h }\n\
fun take(f: () -> bool): i32 { return 0 }\n\
fun run(other: H): i32 {\n\
    val h = H(None)\n\
    if (true) {\n\
        val n: ArenaRef<N> = N(1)\n\
        h.r = n\n\
        h.r = other.r\n\
        val x: ArenaRef<N> = h.r\n\
        val y: Ref<N> = x\n\
        val h2 = relay(h)\n\
        val f = { -> if val q = h2.r { true } else { false } }\n\
        return take(f)\n\
    }\n\
    return 0\n\
}\n\
fun main(): i32 { return run(H(None)) }\n";
        let mut checked = crate::frontend::check(src);
        assert!(checked.is_ok(), "{:?}", checked.diagnostics);
        let (hir, report) = (checked.hir.take().unwrap(), checked.report.take().unwrap());
        let mono = crate::mono::monomorphize(&hir, &mut checked.tcx, &report).unwrap();
        let bodies = crate::mir::build::build_program(&mono, &checked.tcx).unwrap();
        let run_findings = |scoped_n: bool| {
            let mut bodies = bodies.clone();
            if scoped_n {
                let b = bodies.iter_mut().find(|b| b.name == "run").unwrap();
                let n_arena = b.blocks.iter().flat_map(|k| &k.stmts).find_map(|s| match &s.kind {
                    StmtKind::Alloc { kind: AllocKind::Object { class }, arena: ArenaTarget::Fresh(n), .. } if class == "N" => Some(*n),
                    _ => None,
                }).unwrap();
                for s in b.blocks.iter_mut().flat_map(|k| &mut k.stmts) {
                    if let StmtKind::ArenaCreateDynamic { dst: Local(n), parent, scoped } = &mut s.kind {
                        if *n == n_arena {
                            (*parent, *scoped) = (ArenaTarget::Current, true);
                        }
                    }
                }
            }
            let sums = Summaries::of(&bodies, &checked.tcx);
            let b = bodies.iter().find(|b| b.name == "run").unwrap();
            crate::mir::safepoint::verify_executable_with(b, &checked.tcx, &sums)
        };
        let clean = run_findings(false);
        assert!(clean.is_empty(), "free arena stays accepted: {clean:?}");
        let bad = run_findings(true);
        assert!(bad.iter().any(|m| m.message.contains("I5': Rehome: an adaptive Ref is made into scoped arena Dyn(")), "tracked_targets: {bad:?}");
        // Direct check on `tracked_targets` and both `holder_ref_targets` callers (`Call` result and closure capture).
        let b = bodies.iter().find(|b| b.name == "run").unwrap();
        let h_local = Local(b.locals.iter().position(|d| d.name.as_deref() == Some("h")).unwrap() as u32);
        let sums = Summaries::of(&bodies, &checked.tcx);
        let h_site_info = site_bases(b);
        let (h_site, h_class) = b.blocks.iter().enumerate().flat_map(|(bi, k)| {
            let base = h_site_info[bi];
            k.stmts.iter().enumerate().map(move |(si, s)| (base + si as u32, s))
        }).find_map(|(id, s)| match &s.kind {
            StmtKind::Alloc { kind: AllocKind::Object { class }, .. } if class == "H" => Some((id, SiteClass { instance: class.clone(), key: ClassKey(class.clone()) })),
            _ => None,
        }).unwrap();
        let (scoped_a, free_a) = (Local(40), Local(41));
        let cx = Ctx { body: b, tcx: &checked.tcx, pushed: BTreeSet::new(), scoped: BTreeMap::from([(scoped_a, Some(RegionId(0)))]), unscoped: BTreeSet::from([free_a]), by_address: BTreeSet::new(), addressed: Addressed::default(), site_base: h_site_info, site_class: BTreeMap::from([(h_site, h_class)]), sums: &sums, defer: false, collect_audit: false, cur: Default::default(), sp: None, classes: Default::default(), paths: Default::default(), aliases: Default::default(), env_meta: None, of_made: std::cell::Cell::new(false) };
        let mut st = s();
        st.pts.insert(h_local, BTreeSet::from([h_site]));
        st.frefs.insert((h_site, 0), BTreeSet::from([Own::Dyn(scoped_a), Own::Dyn(free_a), Own::Lex(RegionId(1))]));
        st.frefs_poison.insert((h_site, 0));
        let field = Place { local: h_local, proj: vec![Proj::Field(0)] };
        assert_eq!(cx.tracked_targets(&st, &field), BTreeSet::from([Own::AnyScoped, Own::Dyn(scoped_a), Own::Lex(RegionId(1))]));
        let relay_bi = b.blocks.iter().position(|k| matches!(&k.term, Some(t) if matches!(&t.kind, TermKind::Call { callee, .. } if callee == "relay"))).unwrap();
        let h2_local = match &b.blocks[relay_bi].term.as_ref().unwrap().kind {
            TermKind::Call { dest, .. } => dest.local,
            _ => unreachable!(),
        };
        let mut st_call = st.clone();
        cx.block_body(relay_bi, &mut st_call, &mut |_, _| {});
        let h2_caps = st_call.caps.get(&h2_local).cloned().unwrap_or_default();
        assert!(h2_caps.contains(&Own::Dyn(scoped_a)) && h2_caps.contains(&Own::Lex(RegionId(1))), "relay call result caps: {h2_caps:?}");
        assert!(!h2_caps.contains(&Own::Dyn(free_a)), "free arena must not be recovered: {h2_caps:?}");
        // Closure capture of `h`: `holder_ref_targets` preserves obligations in `caps`.
        let closure_stmt = b.blocks.iter().flat_map(|k| &k.stmts).find(|s| matches!(s.kind, StmtKind::Assign(_, Rvalue::Closure { .. }))).unwrap().clone();
        let StmtKind::Assign(dst_f, Rvalue::Closure { function, arena, .. }) = closure_stmt.kind else { unreachable!() };
        let cap_stmt = Statement { kind: StmtKind::Assign(dst_f.clone(), Rvalue::Closure { function, captures: vec![Operand::Copy(Place::local(h_local))], modes: vec![crate::hir::CaptureMode::InPlace], owned_refs: vec![false], arena }), ..closure_stmt };
        let mut st_cls = st.clone();
        cx.stmt(&mut st_cls, &cap_stmt, 0, 0, &mut |_, _| {});
        let f_caps = st_cls.caps.get(&dst_f.local).cloned().unwrap_or_default();
        assert!(f_caps.contains(&Own::Dyn(scoped_a)) && f_caps.contains(&Own::Lex(RegionId(1))), "closure capture caps: {f_caps:?}");
        assert!(!f_caps.contains(&Own::Dyn(free_a)), "free arena must not be recovered: {f_caps:?}");
        // Free-only poisoned field yields only unknown/no scoped obligations.
        let mut st_free = s();
        st_free.pts.insert(h_local, BTreeSet::from([h_site]));
        st_free.frefs.insert((h_site, 0), BTreeSet::from([Own::Dyn(free_a)]));
        st_free.frefs_poison.insert((h_site, 0));
        assert_eq!(cx.tracked_targets(&st_free, &field), unknown());
    }

    /// #533 PR 2 (addendum §2): an `older` entry known on one path survives a join only when the other path never created that key,
    /// ends when its region closes (key or value), ends on re-creation of either side, must agree on a loop's second turn, and
    /// never excuses `conf` or `counted_order` without `created`.
    #[test]
    fn an_order_known_on_one_path_ends_with_its_region_and_its_instance() {
        let src = "fun main(): i32 { return 0 }\n";
        let mut checked = crate::frontend::check(src);
        assert!(checked.is_ok(), "{:?}", checked.diagnostics);
        let (hir, report) = (checked.hir.take().unwrap(), checked.report.take().unwrap());
        let mono = crate::mono::monomorphize(&hir, &mut checked.tcx, &report).unwrap();
        let bodies = crate::mir::build::build_program(&mono, &checked.tcx).unwrap();
        let body = bodies.iter().find(|b| b.name == "main").unwrap();
        let (a_loc, b_loc, c_loc) = (Local(20), Local(21), Local(22));
        let (a, b, c) = (Own::Dyn(a_loc), Own::Dyn(b_loc), Own::Dyn(c_loc));
        let scoped = BTreeMap::from([(a_loc, Some(RegionId(0))), (b_loc, Some(RegionId(1)))]);
        let cx = Ctx { body, tcx: &checked.tcx, pushed: BTreeSet::new(), scoped, unscoped: BTreeSet::from([c_loc]), by_address: BTreeSet::new(), addressed: Addressed::default(), site_base: site_bases(body), site_class: BTreeMap::new(), sums: &Summaries::default(), defer: false, collect_audit: false, cur: Default::default(), sp: None, classes: Default::default(), paths: Default::default(), aliases: Default::default(), env_meta: None, of_made: std::cell::Cell::new(false) };
        // Path 1 creates A (r0), B (r1), C (free); Path 2 creates only A (r0).
        let mut p1 = s();
        p1.maybe.extend([a, b, c]);
        p1.created.extend([a, b, c]);
        p1.older.insert(a, BTreeSet::new());
        p1.older.insert(b, BTreeSet::from([a]));
        p1.older.insert(c, BTreeSet::from([a, b]));
        let mut p2 = s();
        p2.maybe.insert(a);
        p2.created.insert(a);
        p2.older.insert(a, BTreeSet::new());
        // Join: one-sided B and C stay in `older`, NOT in `created`.
        let joined = join(&p1, &p2);
        assert_eq!(joined.created, BTreeSet::from([a]));
        assert_eq!(joined.older.get(&b), Some(&BTreeSet::from([a])));
        assert_eq!(joined.older.get(&c), Some(&BTreeSet::from([a, b])));
        // `conf` and `counted_order` refuse one-sided `older` without `created`.
        let mut conf_found = Vec::new();
        cx.conf(&joined, Some(c), true, &BTreeSet::from([a]), &Tg::new(), "Store", true, &mut |_, m| conf_found.push(m), Some(0));
        assert!(conf_found.iter().any(|m| m.contains("Conf: Store")), "conf must ignore one-sided older: {conf_found:?}");
        let mut cnt_found = Vec::new();
        cx.counted_order(&joined, Some(a), b, "RegisterStrongRoot", &mut |_, m| cnt_found.push(m), Some(0));
        assert!(cnt_found.iter().any(|m| m.contains("Conf: RegisterStrongRoot")), "counted_order must ignore one-sided older: {cnt_found:?}");
        // Closing r1 drops B as a key AND as a value inside C's set, even though neither B nor C is in `created`.
        let mut closed = joined.clone();
        cx.close(&mut closed, RegionId(1), false, &mut |_, _| {}, 0);
        assert!(!closed.older.contains_key(&b), "key B ended with r1: {:?}", closed.older);
        assert_eq!(closed.older.get(&c), Some(&BTreeSet::from([a])), "value B inside C ended with r1: {:?}", closed.older);
        // Re-creating either side clears its order entries (`ArenaCreateDynamic` for key C and value A; `RegionEnter` for lexical).
        let dummy = Statement { span: Default::default(), node: None, kind: StmtKind::RegionEnter(RegionId(0)), debug: None, region: RegionId(0) };
        let mut recreated_key = joined.clone();
        run_stmt(&cx, &mut recreated_key, &Statement { kind: StmtKind::ArenaCreateDynamic { dst: b_loc, parent: ArenaTarget::Current, scoped: true }, ..dummy.clone() });
        assert_eq!(recreated_key.older.get(&b), Some(&BTreeSet::from([a])));
        assert_eq!(recreated_key.older.get(&c), Some(&BTreeSet::from([a])), "re-created B removed from C's values");
        let mut recreated_val = joined.clone();
        run_stmt(&cx, &mut recreated_val, &Statement { kind: StmtKind::ArenaCreateDynamic { dst: a_loc, parent: ArenaTarget::Current, scoped: true }, ..dummy.clone() });
        assert!(!recreated_val.older.get(&b).unwrap().contains(&a), "re-created A removed from B's values");
        assert!(!recreated_val.older.get(&c).unwrap().contains(&a), "re-created A removed from C's values");
        let mut lex = s();
        let (r0, r1) = (Own::Lex(RegionId(0)), Own::Lex(RegionId(1)));
        lex.maybe.extend([r0, r1]);
        lex.older.insert(r1, BTreeSet::from([r0]));
        run_stmt(&cx, &mut lex, &Statement { kind: StmtKind::RegionEnter(RegionId(0)), ..dummy });
        assert_eq!(lex.older.get(&r1), Some(&BTreeSet::new()), "RegionEnter clears re-created value");
        // Second turn of a loop: B is now in `maybe` on both paths, so missing `older[B]` on the other side drops it.
        let mut turn2 = p2.clone();
        turn2.maybe.insert(b);
        let loop_join = join(&p1, &turn2);
        assert!(!loop_join.older.contains_key(&b), "both paths know B in maybe: {:?}", loop_join.older);
    }

    #[test]
    fn is_captured_param_excludes_by_address_and_in_place_only() {
        with_content_fixture(|cx, _, _, _| {
            use crate::hir::CaptureMode::{ByAddress, ByValue, InPlace};
            let mut body = cx.body.clone();
            let ty = body.locals[0].ty;
            let decl = |kind| LocalDecl { ty, kind, name: None, region: RegionId(0) };
            body.locals = vec![decl(LocalKind::Return), decl(LocalKind::Arg), decl(LocalKind::Var), decl(LocalKind::Arg), decl(LocalKind::Arg), decl(LocalKind::Arg)];
            body.env_modes = vec![ByAddress, InPlace, ByValue];
            let cx = Ctx { body: &body, tcx: cx.tcx, pushed: BTreeSet::new(), scoped: BTreeMap::new(), unscoped: BTreeSet::new(), by_address: BTreeSet::new(), addressed: Addressed::default(), site_base: site_bases(&body), site_class: BTreeMap::new(), sums: cx.sums, defer: false, collect_audit: false, cur: Default::default(), sp: None, classes: Default::default(), paths: Default::default(), aliases: Default::default(), env_meta: None, of_made: std::cell::Cell::new(false) };
            assert!(cx.is_captured_param(Local(1)), "ByAddress");
            assert!(!cx.is_captured_param(Local(2)), "interleaved Var");
            assert!(cx.is_captured_param(Local(3)), "InPlace");
            assert!(!cx.is_captured_param(Local(4)), "ByValue");
            assert!(!cx.is_captured_param(Local(5)), "ordinary parameter");
        });
    }

    #[test]
    fn a_value_read_from_a_field_lives_in_its_own_arena_not_the_holders() {
        with_field_fixture(|cx, holder, x, load, _| {
            // The holder is in the pinned arena A; the value was stored from arena B, which has its own strong root.
            let mut st = read_state(holder, vec![alt(&[(A, Root::Unrooted)], &[9])], Own::Dyn(Local(B)), false, &[B]);
            assert_eq!(run_stmt(cx, &mut st, load), Vec::<String>::new());
            assert_eq!(st.pv[&x], Pv::from([alt(&[(B, Root::By(BTreeSet::from([Own::Root])))], &[])]), "the pin of A protects nothing in B");
            assert_eq!(Ctx::field_owner_fact(&st, x), Some(Own::Dyn(Local(B))));
            assert!(!st.fv_old.contains(&x));
            // Control, N2: B has no root: the value is not protected, whatever protects A.
            let mut st = read_state(holder, vec![alt(&[(A, Root::By(BTreeSet::from([Own::Root])))], &[9])], Own::Dyn(Local(B)), false, &[]);
            run_stmt(cx, &mut st, load);
            assert_eq!(st.pv[&x], Pv::from([alt(&[(B, Root::Unrooted)], &[])]));
            assert!(!cx.root_ok(&st, &Root::Unrooted));
        });
    }

    #[test]
    fn a_pin_of_the_holder_is_kept_only_for_the_same_current_instance() {
        with_field_fixture(|cx, holder, x, load, _| {
            // T2: holder and value in the current instance of one arena, no strong root: the pin still protects the payload.
            let mut st = read_state(holder, vec![alt(&[(A, Root::Unrooted)], &[9])], Own::Dyn(Local(A)), false, &[]);
            run_stmt(cx, &mut st, load);
            assert_eq!(st.pv[&x], Pv::from([alt(&[(A, Root::Unrooted)], &[9])]));
            // N4: the holder is an earlier instance of A, the value the current one: the pin protected the earlier instance.
            let mut st = read_state(holder, vec![alt(&[(A, Root::Old(None))], &[9])], Own::Dyn(Local(A)), false, &[]);
            run_stmt(cx, &mut st, load);
            assert_eq!(st.pv[&x], Pv::from([alt(&[(A, Root::Unrooted)], &[])]));
            // The holder may be in another arena as well on some path: that alternative gives no pin.
            let mut st = read_state(holder, vec![alt(&[(A, Root::Unrooted), (B, Root::Unrooted)], &[9])], Own::Dyn(Local(A)), false, &[]);
            run_stmt(cx, &mut st, load);
            assert_eq!(st.pv[&x], Pv::from([alt(&[(A, Root::Unrooted)], &[])]));
            // Alternatives are judged one by one: only the one that names the same instance keeps its pin.
            let mut st = read_state(holder, vec![alt(&[(A, Root::Unrooted)], &[9]), alt(&[(B, Root::Unrooted)], &[8])], Own::Dyn(Local(A)), false, &[]);
            run_stmt(cx, &mut st, load);
            assert_eq!(st.pv[&x], Pv::from([alt(&[(A, Root::Unrooted)], &[9]), alt(&[(A, Root::Unrooted)], &[])]));
        });
    }

    #[test]
    fn a_value_of_an_earlier_instance_is_no_one_s_root_or_pin() {
        with_field_fixture(|cx, holder, x, load, _| {
            // N3: the holder is the current instance (pinned, rooted), the value an earlier instance of the same site.
            let mut st = read_state(holder, vec![alt(&[(A, Root::By(BTreeSet::from([Own::Root])))], &[9])], Own::Dyn(Local(A)), true, &[A]);
            run_stmt(cx, &mut st, load);
            assert_eq!(st.pv[&x], Pv::from([alt(&[(A, Root::Old(None))], &[])]));
            assert!(st.fv_old.contains(&x));
            assert_eq!(Ctx::field_owner_fact(&st, x), Some(Own::Dyn(Local(A))), "the scope fact stays for Conf");
            assert!(!cx.names_current_instance(&st, &ArenaTarget::ObjectArena(x), load.region), "no order exemption");
            assert!(!cx.arena_alts(&st, &ArenaTarget::ObjectArena(x)).unwrap().ways().unwrap().iter().all(|a| a.pairs.iter().flatten().all(|(_, r)| cx.root_ok(&st, r))), "SP rejects the use");
            // N5: both the holder and the value are earlier instances of A: nothing says it is the same one, no pin travels.
            let mut st = read_state(holder, vec![alt(&[(A, Root::Old(None))], &[9])], Own::Dyn(Local(A)), true, &[A]);
            run_stmt(cx, &mut st, load);
            assert_eq!(st.pv[&x], Pv::from([alt(&[(A, Root::Old(None))], &[])]));
        });
    }

    #[test]
    fn a_read_without_a_field_owner_fact_keeps_what_the_holder_says() {
        with_field_fixture(|cx, holder, x, load, _| {
            // #489: no `fo`, no `fo_poison`, and no independent containment proof -> fail-closed (`unproven()`), never inheriting the holder's root/pin.
            let holder_pv = Pv::from([alt(&[(A, Root::Unrooted)], &[9])]);
            let mut st = s();
            st.pts.insert(holder, BTreeSet::from([7]));
            st.pv.insert(holder, holder_pv.clone());
            run_stmt(cx, &mut st, load);
            assert_eq!((st.pv.get(&x), st.fv.get(&x)), (Some(&Pv::from([unproven()])), None));
            // An owner that proves nothing gives no new provenance either.
            for o in [Own::Empty, Own::Fresh, Own::RefArg(0), Own::AnyScoped, Own::NotScoped] {
                assert_eq!(Ctx::field_read_pv(&st, &Snap::default(), holder, o, false), None, "{o:?}");
            }
            // An arena a collection never frees needs no dynamic arena; it is not an unknown owner.
            assert_eq!(Ctx::field_read_pv(&st, &Snap::default(), holder, Own::Lex(RegionId(0)), false), Some(Pv::from([alt(&[], &[])])));
        });
    }

    #[test]
    fn a_field_owner_fact_and_its_protection_do_not_survive_the_end_of_the_arena_or_its_recreation() {
        with_field_fixture(|cx, holder, x, load, _| {
            // N9: the strong root of B comes from an owner that ends with the region: the read value loses it.
            let mut st = read_state(holder, vec![alt(&[(A, Root::Unrooted)], &[])], Own::Dyn(Local(B)), false, &[]);
            st.rooted.insert(Local(B), Own::Lex(RegionId(0)));
            run_stmt(cx, &mut st, load);
            assert_eq!(st.pv[&x], Pv::from([alt(&[(B, Root::By(BTreeSet::from([Own::Lex(RegionId(0))])))], &[])]));
            cx.close(&mut st, RegionId(0), false, &mut |_, _| {}, 0);
            assert_eq!(st.pv[&x], Pv::from([alt(&[(B, Root::Unrooted)], &[])]));
            // N10: B is created again: the value read before is an earlier instance, the new root protects only the new one.
            let mut st = read_state(holder, vec![alt(&[(A, Root::Unrooted)], &[])], Own::Dyn(Local(B)), false, &[B]);
            run_stmt(cx, &mut st, load);
            let again = Statement { kind: StmtKind::ArenaCreateDynamic { dst: Local(B), parent: ArenaTarget::Root, scoped: false }, ..load.clone() };
            run_stmt(cx, &mut st, &again);
            assert!(st.fo.is_empty(), "the field owner of the old instance is dropped");
            assert!(st.pv[&x].ways().unwrap().iter().all(|a| matches!(a.pairs.as_ref().and_then(|m| m.get(&Local(B))), Some(Root::Old(_)))), "{:?}", st.pv[&x]);
        });
    }

    #[test]
    fn a_field_owner_of_a_different_provenance_joins_to_no_fact_and_a_pin_on_one_path_is_no_pin() {
        let (l, merged_pins) = (Local(3), |a: &S, b: &S| join(a, b).pv.get(&Local(3)).cloned());
        // N8: the field value is current on one path and an earlier instance on the other: the join keeps both ways.
        let mut cur = s();
        cur.pv.insert(l, Pv::from([alt(&[(A, Root::Unrooted)], &[9])]));
        cur.fv.insert(l, Own::Dyn(Local(A)));
        let mut old = s();
        old.pv.insert(l, Pv::from([alt(&[(A, Root::Old(None))], &[])]));
        old.fv.insert(l, Own::Dyn(Local(A)));
        old.fv_old.insert(l);
        for (x, y) in [(&cur, &old), (&old, &cur)] {
            let j = join(x, y);
            assert!(j.fv_old.contains(&l), "may-fact: one path may be an earlier instance");
            assert_eq!(j.pv[&l].ways().unwrap().len(), 2, "both ways stay, none is strengthened: {:?}", j.pv[&l]);
        }
        // Different owners: no common fact. A pin on one path only protects the pointer on neither alternative's behalf.
        let mut other = cur.clone();
        other.fv.insert(l, Own::Dyn(Local(B)));
        assert!(join(&cur, &other).fv.is_empty());
        let mut unpinned = cur.clone();
        unpinned.pv.insert(l, Pv::from([alt(&[(A, Root::Unrooted)], &[])]));
        let both_ways = Pv::from([alt(&[(A, Root::Unrooted)], &[9]), alt(&[(A, Root::Unrooted)], &[])]);
        assert_eq!(merged_pins(&cur, &unpinned), Some(both_ways.clone()), "the unpinned way stays");
        assert_eq!(merged_pins(&unpinned, &cur), Some(both_ways));
    }

    // #470 P1: a field fact is built only on an owner that `pv` proves, and what it says about the instance is never "current" by default.

    /// Store `holder.f = x` then load `x = holder.f` with `x` owned by `f = Dyn(B)` and provenance `xpv`; returns the state after
    /// the load and the state after the store.
    fn store_then_load(xpv: Option<Vec<Alt>>) -> (S, S) {
        with_field_fixture(|cx, holder, x, load, store| {
            let mut st = s();
            st.pts.insert(holder, BTreeSet::from([7]));
            st.f.insert(x, Own::Dyn(Local(B)));
            if let Some(v) = xpv {
                st.pv.insert(x, v.into_iter().collect());
            }
            st.pv.insert(holder, Pv::from([alt(&[(A, Root::Unrooted)], &[])]));
            run_stmt(cx, &mut st, store);
            let stored = st.clone();
            run_stmt(cx, &mut st, load);
            (st, stored)
        })
    }

    #[test]
    fn an_owner_the_provenance_does_not_prove_builds_no_field_fact() {
        // U1 no provenance, U2 an empty set of arenas, U3 unproven, U4 an earlier instance on one way and no arena at all on the other.
        let none = |pairs: Option<&[(u32, Root)]>| Alt { pairs: pairs.map(|p| p.iter().map(|(n, r)| (Local(*n), r.clone())).collect()), obs: BTreeSet::new(), poison: false };
        let cases: Vec<(&str, Option<Vec<Alt>>)> = vec![
            ("U1", None),
            ("U2", Some(vec![none(Some(&[]))])),
            ("U3", Some(vec![none(None)])),
            ("U4", Some(vec![none(Some(&[(B, Root::Old(None))])), none(Some(&[]))])),
            ("another arena", Some(vec![none(Some(&[(B, Root::Unrooted), (A, Root::Unrooted)]))])),
        ];
        for (id, pv) in cases {
            let (after, stored) = store_then_load(pv);
            assert!(stored.fo.is_empty(), "{id}: no field fact: {:?}", stored.fo);
            assert!(after.fv.is_empty() && after.fv_old.is_empty(), "{id}");
            with_field_fixture(|cx, _, x, load, _| {
                assert_eq!(cx.resolve_owner(&ArenaTarget::ObjectArena(x), load.region, &after), None, "{id}: Conf has no owner");
            });
        }
    }

    #[test]
    fn a_proven_owner_gives_scope_only_unless_every_way_is_the_current_instance() {
        let a = |r: Root| alt(&[(B, r)], &[]);
        // U5 earlier and current ways: scope only. U7 the arena is proven but not its instance: also scope only, no root, no pin.
        for (id, pv, old) in [("U5", vec![a(Root::Old(None)), a(Root::Unrooted)], true), ("U7", vec![a(Root::Old(None))], true), ("U6", vec![a(Root::Unrooted), a(Root::By(BTreeSet::from([Own::Root])))], false)] {
            let (after, stored) = store_then_load(Some(pv));
            assert_eq!((stored.fo.get(&(7, 0)), stored.fo_old.contains(&(7, 0))), (Some(&Own::Dyn(Local(B))), old), "{id}");
            with_field_fixture(|cx, _, x, load, _| {
                assert_eq!(cx.resolve_owner(&ArenaTarget::ObjectArena(x), load.region, &after), Some(Own::Dyn(Local(B))), "{id}: the scope fact reaches Conf");
                assert_eq!(cx.names_current_instance(&after, &ArenaTarget::ObjectArena(x), load.region), !old, "{id}: order exemption only for the current instance");
                // `Ident::Unknown` cannot stand beside an exact pairs set: a proven arena always has a known instance.
                assert!(!matches!(cx.ident(&ArenaTarget::ObjectArena(x), load.region, &stored), Ident::Unknown), "{id}");
            });
        }
    }

    /// `Create` and `Store` of a lease owned by the handle read out of a field (`fv`/`fv_old`/provenance as given), into the scoped
    /// arena `_2` (parent r0); `_3` is another scoped arena of r0, `_4` one that is not. Returns the `Conf` findings of the statement.
    fn conf_findings(store: bool, fv: Option<(u32, bool)>, older: bool, pv: Option<Vec<Alt>>) -> Vec<String> {
        let src = "class Node { value: i32 }\nfun main(): i32 {\n    val n: ArenaRef<Node> = Node(1)\n    return 0\n}\n";
        let mut checked = crate::frontend::check(src);
        assert!(checked.is_ok(), "{:?}", checked.diagnostics);
        let (hir, report) = (checked.hir.take().unwrap(), checked.report.take().unwrap());
        let mono = crate::mono::monomorphize(&hir, &mut checked.tcx, &report).unwrap();
        let bodies = crate::mir::build::build_program(&mono, &checked.tcx).unwrap();
        let body = bodies.iter().find(|b| b.name == "main").unwrap();
        let scoped = BTreeMap::from([(Local(2), Some(RegionId(0))), (Local(3), Some(RegionId(0)))]);
        // A real `Ref` local: the stored value's targets are read from `refs`, never unknown.
        let value = Local(body.locals.iter().position(|l| checked.tcx.is_managed_ref(l.ty)).expect("a Ref local") as u32);
        let cx = Ctx { body, tcx: &checked.tcx, pushed: BTreeSet::new(), scoped, unscoped: BTreeSet::new(), by_address: BTreeSet::new(), addressed: Addressed::default(), site_base: site_bases(body), site_class: BTreeMap::new(), sums: &Summaries::default(), defer: false, collect_audit: false, cur: Default::default(), sp: None, classes: Default::default(), paths: Default::default(), aliases: Default::default(), env_meta: None, of_made: std::cell::Cell::new(false) };
        let read = Local(5);
        let kind = if store {
            StmtKind::Ref(RefOp::Store { slot: Place { local: Local(1), proj: vec![Proj::Field(0)] }, owner: ArenaTarget::ObjectArena(read), value: Operand::Copy(Place::local(value)), fresh: false, adaptive: false })
        } else {
            StmtKind::Ref(RefOp::Create { dst: Place::local(Local(1)), source: ArenaTarget::ObjectArena(read), target: ArenaTarget::Fresh(2), object: Operand::Const(Const::Int(0)), adaptive: false })
        };
        let stmt = Statement { span: Default::default(), node: None, kind, debug: None, region: RegionId(0) };
        let mut st = s();
        st.created.insert(Own::Dyn(Local(2)));
        st.refs.insert(value, BTreeSet::from([Own::Dyn(Local(2))]));
        if older {
            st.created.insert(Own::Dyn(Local(4)));
            st.older.insert(Own::Dyn(Local(4)), BTreeSet::from([Own::Dyn(Local(2))]));
        }
        if let Some((o, old)) = fv {
            st.fv.insert(read, Own::Dyn(Local(o)));
            if old {
                st.fv_old.insert(read);
            }
        }
        if let Some(v) = pv {
            st.pv.insert(read, v.into_iter().collect());
        }
        let mut found = Vec::new();
        cx.stmt(&mut st, &stmt, 0, 0, &mut |_, m| found.push(m));
        found.into_iter().filter(|m| m.starts_with("Conf:")).collect()
    }

    #[test]
    fn a_field_owner_never_loses_the_scope_check_for_create_and_store() {
        for store in [false, true] {
            let what = if store { "Store" } else { "Create" };
            let outside = |f: &[String]| f.iter().any(|m| m.contains(&format!("Conf: {what}")) && m.contains("outside Scope(parent r0)"));
            // A current owner outside the scope, no order fact: rejected. With the order of the current instances: excused.
            assert!(outside(&conf_findings(store, Some((4, false)), false, None)), "{what} current, no order");
            assert_eq!(conf_findings(store, Some((4, false)), true, None), Vec::<String>::new(), "{what} current, ordered");
            // An earlier or unknown instance (both are `fv_old`): the order of the current instances excuses nothing.
            assert!(outside(&conf_findings(store, Some((4, true)), true, None)), "{what} earlier instance, ordered");
            assert!(outside(&conf_findings(store, Some((4, true)), false, None)), "{what} earlier instance, no order");
            // Inside the scope: fine whichever instance.
            assert_eq!(conf_findings(store, Some((3, true)), false, None), Vec::<String>::new(), "{what} inside the scope");
            // No proven owner (nothing, or a fact `pv` contradicts): rejected as not proven.
            assert!(conf_findings(store, None, true, None).iter().any(|m| m.contains("is not proven")), "{what} unproven");
            // A value read out of a poisoned field has no owner either: Conf rejects it, whatever `fv` says.
            assert!(conf_findings(store, None, true, Some(vec![poisoned()])).iter().any(|m| m.contains("is not proven")), "{what} poisoned");
            let two = vec![alt(&[(4, Root::Unrooted), (5, Root::Unrooted)], &[])];
            assert!(conf_findings(store, Some((4, false)), true, Some(two)).iter().any(|m| m.contains("is not proven")), "{what} contradicted");
        }
    }

    // #470: the real safepoint decision (`sp_check`) for a class value read out of a field, `x`, live across a collection.

    /// The SP findings that name `x`, for the state after `x = holder.f` where `fo` proved `owner` (`old`: through an earlier instance),
    /// the holder has `holder_pv`, the dynamic arenas in `rooted` have a strong root from `Own::Root`, and observation slot `_9` is
    /// `pin_state` (`None`: no such observation).
    fn sp_after_read(holder_pv: Vec<Alt>, owner: u32, old: bool, rooted: &[u32], pin_state: Option<ObsSt>) -> Vec<String> {
        with_field_fixture(|cx, holder, x, load, _| {
            let mut st = read_state(holder, holder_pv, Own::Dyn(Local(owner)), old, rooted);
            if let Some(o) = pin_state {
                st.obs.insert(Local(9), Obs { born: BTreeSet::from([RegionId(0)]), target: BTreeSet::from([Own::Dyn(Local(owner))]), st: BTreeSet::from([o]) });
            }
            run_stmt(cx, &mut st, load);
            let mut found = Vec::new();
            cx.sp_check(&st, &BTreeSet::from([x]), "call", &mut |_, m| found.push(m), None);
            found.into_iter().filter(|m| m.contains(&format!("_{} ", x.0)) || m.contains(&format!("handle _{}", x.0))).collect()
        })
    }

    fn mentions(found: &[String], needle: &str) -> bool {
        found.iter().any(|m| m.starts_with("SP: ") && m.contains(needle))
    }

    #[test]
    fn sp_accepts_a_field_value_only_on_the_protection_of_its_own_instance() {
        let by = Root::By(BTreeSet::from([Own::Root]));
        // SP1 the current instance of B has a strong root (the holder, in A, has none).
        assert_eq!(sp_after_read(vec![alt(&[(A, Root::Unrooted)], &[])], B, false, &[B], None), Vec::<String>::new());
        // SP2 no root, but the pin of the same current instance is held.
        assert_eq!(sp_after_read(vec![alt(&[(B, Root::Unrooted)], &[9])], B, false, &[], Some(ObsSt::Pinned)), Vec::<String>::new());
        // SP3 the holder's pin is held, but it was taken on arena A: B is unprotected.
        let f = sp_after_read(vec![alt(&[(A, Root::Unrooted)], &[9])], B, false, &[], Some(ObsSt::Pinned));
        assert!(mentions(&f, &format!("points into dynamic arena _{B} that has no protected strong root")), "{f:?}");
        // SP4 the value is an earlier instance of B; the current B has a root: no protection.
        let f = sp_after_read(vec![alt(&[(B, by.clone())], &[9])], B, true, &[B], Some(ObsSt::Pinned));
        assert!(mentions(&f, &format!("points into dynamic arena _{B} that belongs to an earlier instance")), "{f:?}");
        // SP6 the same pin is accepted while held and rejected once released.
        let held = vec![alt(&[(B, Root::Unrooted)], &[9])];
        assert_eq!(sp_after_read(held.clone(), B, false, &[], Some(ObsSt::Pinned)), Vec::<String>::new());
        let f = sp_after_read(held, B, false, &[], Some(ObsSt::Released));
        assert!(mentions(&f, &format!("points into dynamic arena _{B} that has no protected strong root")), "{f:?}");
        // SP8 a holder with unproven provenance and no field fact protects nothing.
        let f = with_field_fixture(|cx, holder, x, load, _| {
            let mut st = s();
            st.pts.insert(holder, BTreeSet::from([7]));
            st.pv.insert(holder, Pv::from([Alt { pairs: None, obs: BTreeSet::new(), poison: false }]));
            run_stmt(cx, &mut st, load);
            let mut found = Vec::new();
            cx.sp_check(&st, &BTreeSet::from([x]), "call", &mut |_, m| found.push(m), None);
            found
        });
        assert!(mentions(&f, "has no proven protection path"), "{f:?}");
    }

    #[test]
    fn sp_rejects_a_pin_that_only_one_way_of_a_join_has() {
        // SP5: both paths read the field value of B; the holder is pinned on one of them. The pin protects one way only.
        with_field_fixture(|cx, holder, x, load, _| {
            let path = |pin: &[u32]| {
                let mut st = read_state(holder, vec![alt(&[(B, Root::Unrooted)], pin)], Own::Dyn(Local(B)), false, &[]);
                st.obs.insert(Local(9), Obs { born: BTreeSet::from([RegionId(0)]), target: Tg::new(), st: BTreeSet::from([ObsSt::Pinned]) });
                run_stmt(cx, &mut st, load);
                st
            };
            for (a, b) in [(path(&[9]), path(&[])), (path(&[]), path(&[9]))] {
                let joined = join(&a, &b);
                let mut found = Vec::new();
                cx.sp_check(&joined, &BTreeSet::from([x]), "call", &mut |_, m| found.push(m), None);
                assert!(mentions(&found, &format!("points into dynamic arena _{B} that has no protected strong root")), "{found:?}");
            }
        });
    }

    #[test]
    fn sp_loses_a_root_when_the_region_that_roots_the_arena_ends() {
        // SP7: B is rooted by the lexical arena of r0, the end owner of its root chain.
        with_field_fixture(|cx, holder, x, load, _| {
            let mut st = read_state(holder, vec![alt(&[(A, Root::Unrooted)], &[])], Own::Dyn(Local(B)), false, &[]);
            st.rooted.insert(Local(B), Own::Lex(RegionId(0)));
            run_stmt(cx, &mut st, load);
            let check = |st: &S| {
                let mut found = Vec::new();
                cx.sp_check(st, &BTreeSet::from([x]), "call", &mut |_, m| found.push(m), None);
                found
            };
            assert_eq!(check(&st), Vec::<String>::new());
            cx.close(&mut st, RegionId(0), false, &mut |_, _| {}, 0);
            assert!(mentions(&check(&st), &format!("points into dynamic arena _{B} that has no protected strong root")));
        });
    }

    #[test]
    fn sp_rejects_a_value_stored_with_an_owner_its_provenance_does_not_prove() {
        // U4 with a protected holder (review of #487): one way of `x` is an earlier instance of B, the other names no arena. No field
        // fact reaches Conf, and the read-back must not take the holder's root or pin as protection.
        let none = |p: &[(u32, Root)]| alt(p, &[]);
        let ways = [none(&[(B, Root::Old(None))]), none(&[])];
        with_field_fixture(|cx, holder, x, load, store| {
            let mut st = s();
            st.pts.insert(holder, BTreeSet::from([7]));
            st.f.insert(x, Own::Dyn(Local(B)));
            st.pv.insert(x, ways.iter().cloned().collect());
            st.rooted.insert(Local(A), Own::Root);
            st.obs.insert(Local(9), Obs { born: BTreeSet::from([RegionId(0)]), target: Tg::new(), st: BTreeSet::from([ObsSt::Pinned]) });
            st.pv.insert(holder, Pv::from([alt(&[(A, Root::By(BTreeSet::from([Own::Root])))], &[9])]));
            run_stmt(cx, &mut st, store);
            assert!(st.fo.is_empty() && st.fo_poison.contains(&(7, 0)), "no fact, one poison: {:?} {:?}", st.fo, st.fo_poison);
            run_stmt(cx, &mut st, load);
            assert_eq!(st.pv[&x], Pv::from([poisoned()]));
            let mut found = Vec::new();
            cx.sp_check(&st, &BTreeSet::from([x]), "call", &mut |_, m| found.push(m), None);
            assert!(is_unproven_for(&found, x), "{found:?}");
            assert_eq!(cx.resolve_owner(&ArenaTarget::ObjectArena(x), load.region, &st), None);
            // A later store with a proven owner clears the poison.
            st.f.insert(x, Own::Dyn(Local(A)));
            st.pv.insert(x, Pv::from([alt(&[(A, Root::Unrooted)], &[])]));
            run_stmt(cx, &mut st, store);
            assert!(st.fo_poison.is_empty() && st.fo.get(&(7, 0)) == Some(&Own::Dyn(Local(A))));
        });
    }

    // #470 `fo_poison` is a may-fact: a read must consider every holder it may name, not only an exactly identified one.

    /// A state where the holder (pointing at `pts`) has a protected provenance: its arena A is rooted and a pin of A is held.
    pub(super) fn protected_holder(holder: Local, pts: &[u32]) -> S {
        let mut st = s();
        st.pts.insert(holder, pts.iter().copied().collect());
        st.pv.insert(holder, Pv::from([alt(&[(A, Root::By(BTreeSet::from([Own::Root])))], &[9])]));
        st.rooted.insert(Local(A), Own::Root);
        st.obs.insert(Local(9), Obs { born: BTreeSet::from([RegionId(0)]), target: Tg::new(), st: BTreeSet::from([ObsSt::Pinned]) });
        st
    }

    /// `holder.f = x` where `x` claims dynamic arena B but its provenance does not prove it (U4's ways), or proves arena `proven`.
    fn store_claim(cx: &Ctx, st: &mut S, x: Local, store: &Statement, proven: Option<u32>) {
        match proven {
            None => {
                st.f.insert(x, Own::Dyn(Local(B)));
                st.pv.insert(x, Pv::from([alt(&[(B, Root::Old(None))], &[]), alt(&[], &[])]));
            }
            Some(n) => {
                st.f.insert(x, Own::Dyn(Local(n)));
                st.pv.insert(x, Pv::from([alt(&[(n, Root::Unrooted)], &[])]));
            }
        }
        run_stmt(cx, st, store);
    }

    /// An SP finding that says `x` has no proof of protection (an unproven way, or the poison marker, which no observation holds).
    fn is_unproven_for(found: &[String], x: Local) -> bool {
        found.iter().any(|m| m.starts_with("SP: ") && (m.contains(&format!("_{} has no proven protection path", x.0)) || m.contains(&format!("payload handle _{} is used", x.0))))
    }

    /// The SP findings that say the live `x`, read from `holder.f` in `st`, has no proof of protection.
    fn unproven_read(cx: &Ctx, st: &mut S, x: Local, load: &Statement) -> bool {
        run_stmt(cx, st, load);
        let mut found = Vec::new();
        cx.sp_check(st, &BTreeSet::from([x]), "call", &mut |_, m| found.push(m), None);
        let rejected = is_unproven_for(&found, x);
        assert!(rejected || found.iter().all(|m| !m.contains(&format!("_{} ", x.0))), "an unrelated finding for x: {found:?}");
        rejected
    }

    #[test]
    fn a_poisoned_field_is_unproven_for_every_holder_it_may_name() {
        with_field_fixture(|cx, holder, x, load, store| {
            // P1 exact holder.
            let mut st = protected_holder(holder, &[7]);
            store_claim(cx, &mut st, x, store, None);
            assert!(st.fo_poison.contains(&(7, 0)));
            assert!(unproven_read(cx, &mut st, x, load), "P1");
            // P2/P3 join of a poisoned holder (site 7) and another one (site 8), both orders: the join is `pts = {7, 8}`, no exact identity.
            let poisoned = || {
                let mut st = protected_holder(holder, &[7]);
                store_claim(cx, &mut st, x, store, None);
                st
            };
            let other = || protected_holder(holder, &[8]);
            for (a, b) in [(poisoned(), other()), (other(), poisoned())] {
                let mut j = join(&a, &b);
                assert_eq!(j.pts[&holder], BTreeSet::from([7, 8]));
                assert_eq!(Ctx::site_of(&j, holder), None);
                assert!(j.fo_poison.contains(&(7, 0)), "the join keeps the may-fact");
                assert!(unproven_read(cx, &mut j, x, load), "P2/P3");
            }
            // P4 two holders that are not poisoned: #489 fail-closed (no `fo`, no containment proof -> `unproven()`, not `poisoned()`).
            let mut j = join(&other(), &protected_holder(holder, &[9]));
            run_stmt(cx, &mut j, load);
            assert_eq!(j.pv.get(&x), Some(&Pv::from([unproven()])), "P4: not poisoned, still unproven without a proof");
            // P9 another field is poisoned, P10 another holder is poisoned: not poisoned (still unproven without a proof).
            let mut st = protected_holder(holder, &[7]);
            st.fo_poison.insert((7, 1));
            run_stmt(cx, &mut st, load);
            assert_eq!(st.pv.get(&x), Some(&Pv::from([unproven()])), "P9");
            let mut st = protected_holder(holder, &[7]);
            st.fo_poison.insert((8, 0));
            run_stmt(cx, &mut st, load);
            assert_eq!(st.pv.get(&x), Some(&Pv::from([unproven()])), "P10");
        });
    }

    #[test]
    fn an_unproven_store_through_a_may_alias_poisons_every_object_it_may_reach() {
        with_field_fixture(|cx, holder, x, load, store| {
            // P5: the holder may be the object of site 7 or 8: both fields are marked, and a holder that names only one is poisoned.
            let mut st = protected_holder(holder, &[7, 8]);
            store_claim(cx, &mut st, x, store, None);
            assert!(st.fo_poison.is_superset(&BTreeSet::from([(7, 0), (8, 0)])) && st.fo.is_empty());
            st.pts.insert(holder, BTreeSet::from([8]));
            assert!(unproven_read(cx, &mut st, x, load), "P5");
            // An untracked holder: the mark goes to the untracked key, and a holder with no points-to set reads it.
            let mut st = protected_holder(holder, &[UNTRACKED]);
            store_claim(cx, &mut st, x, store, None);
            let key = Ctx::untracked_key(&Some("Parent".into()));
            assert_eq!(st.fo_poison, BTreeSet::from([(key, 0)]));
            st.pts.remove(&holder);
            assert!(unproven_read(cx, &mut st, x, load), "no points-to set is an untracked holder");
            let mut st = protected_holder(holder, &[7]);
            st.fo_poison.insert((Ctx::untracked_key(&Some("Parent".into())), 0));
            run_stmt(cx, &mut st, load);
            assert_eq!(st.pv.get(&x), Some(&Pv::from([unproven()])), "a tracked, unrelated holder is not poisoned (still unproven without a proof)");
            // A positive fact for one possible object does not hide the poison of another.
            let mut st = protected_holder(holder, &[7, 8]);
            st.fo.insert((7, 0), Own::Dyn(Local(A)));
            st.fo_poison.insert((8, 0));
            assert!(unproven_read(cx, &mut st, x, load), "a positive fact for site 7 and a poison for site 8");
        });
    }

    #[test]
    fn poison_goes_only_with_a_proof_that_the_poisoned_value_cannot_be_read() {
        with_field_fixture(|cx, holder, x, load, store| {
            // P6: a proven store into the exactly identified field of an object of a site that ran once removes the mark.
            let mut st = protected_holder(holder, &[7]);
            store_claim(cx, &mut st, x, store, None);
            store_claim(cx, &mut st, x, store, Some(A));
            assert!(st.fo_poison.is_empty() && st.fo.get(&(7, 0)) == Some(&Own::Dyn(Local(A))));
            assert!(!unproven_read(cx, &mut st, x, load), "P6");
            // P7: the same store through a holder that may be site 7 or 8 is a weak update: the mark stays.
            let mut st = protected_holder(holder, &[7]);
            store_claim(cx, &mut st, x, store, None);
            st.pts.insert(holder, BTreeSet::from([7, 8]));
            store_claim(cx, &mut st, x, store, Some(A));
            assert!(st.fo_poison.contains(&(7, 0)), "P7");
            assert!(unproven_read(cx, &mut st, x, load), "P7 read");
            // P8: the site allocates again, an earlier object is still named by another local: the mark stays, and so does the read.
            let mut st = protected_holder(holder, &[7]);
            store_claim(cx, &mut st, x, store, None);
            st.alloc_seen.insert(7);
            st.repeated.insert(7);
            // The holder is the newest object of site 7 (`oid`), so the store is exact, but the site ran twice.
            st.oid.insert(holder, 7);
            assert_eq!(Ctx::site_of(&st, holder), Some(7));
            store_claim(cx, &mut st, x, store, Some(A));
            assert!(st.fo_poison.contains(&(7, 0)), "a proven store into a site that ran twice proves nothing about the earlier object");
            st.oid.clear();
            assert!(unproven_read(cx, &mut st, x, load), "P8");
        });
    }

    #[test]
    fn allocating_a_site_again_keeps_the_poison_of_its_earlier_objects() {
        let src = "class Child { n: i32 }\nclass Parent { child: Child }\nfun main(): i32 {\n    val parent: ArenaRef<Parent> = Parent(Child(1))\n    return 0\n}\n";
        let mut checked = crate::frontend::check(src);
        let (hir, report) = (checked.hir.take().unwrap(), checked.report.take().unwrap());
        let mono = crate::mono::monomorphize(&hir, &mut checked.tcx, &report).unwrap();
        let bodies = crate::mir::build::build_program(&mono, &checked.tcx).unwrap();
        let body = bodies.iter().find(|b| b.name == "main").unwrap();
        let cx = Ctx { body, tcx: &checked.tcx, pushed: BTreeSet::new(), scoped: BTreeMap::new(), unscoped: BTreeSet::new(), by_address: BTreeSet::new(), addressed: Addressed::default(), site_base: site_bases(body), site_class: BTreeMap::new(), sums: &Summaries::default(), defer: false, collect_audit: false, cur: Default::default(), sp: None, classes: Default::default(), paths: Default::default(), aliases: Default::default(), env_meta: None, of_made: std::cell::Cell::new(false) };
        let alloc = body.blocks.iter().flat_map(|b| &b.stmts).find(|s| matches!(s.kind, StmtKind::Alloc { .. })).unwrap();
        let mut st = s();
        st.fo_poison.insert((7, 0));
        run_stmt(&cx, &mut st, alloc);
        let next = cx.fo_transfer(&st, alloc, 7);
        assert!(next.4.contains(&(7, 0)), "P8: the earlier instance of site 7 may still be named by a local");
    }

    #[test]
    fn a_poisoned_value_stays_poisoned_when_it_is_stored_again_or_claims_through_pv() {
        with_field_fixture(|cx, holder, x, load, store| {
            // Review of #487: read `x = a.f` from a poisoned field, then store it into the field of another tracked object (site 8): the
            // second field is poisoned too, though `x` has no `st.f` (its `pv` is unproven).
            let mut st = protected_holder(holder, &[7]);
            store_claim(cx, &mut st, x, store, None);
            run_stmt(cx, &mut st, load);
            assert_eq!(st.pv[&x], Pv::from([poisoned()]));
            assert!(!st.f.contains_key(&x));
            st.pts.insert(holder, BTreeSet::from([8]));
            run_stmt(cx, &mut st, store);
            assert!(st.fo_poison.contains(&(8, 0)), "{:?}", st.fo_poison);
            assert!(unproven_read(cx, &mut st, x, load), "the second read");
            // The claim may be in `pv` alone (a join dropped `f`): a way naming B beside a way naming nothing.
            let mut st = protected_holder(holder, &[7]);
            st.pv.insert(x, Pv::from([alt(&[(B, Root::Unrooted)], &[]), alt(&[], &[])]));
            run_stmt(cx, &mut st, store);
            assert!(st.fo_poison.contains(&(7, 0)) && st.fo.is_empty(), "claim by pv: {:?}", st.fo_poison);
            // A write through a holder that may be site 7 or 8 drops the proven fact of site 7 and poisons it, so the exact holder of site 7
            // does not read the old protection back.
            let mut st = protected_holder(holder, &[7]);
            st.fo.insert((7, 0), Own::Dyn(Local(A)));
            st.pts.insert(holder, BTreeSet::from([7, 8]));
            store_claim(cx, &mut st, x, store, None);
            assert!(st.fo.is_empty() && st.fo_poison.contains(&(7, 0)));
            st.pts.insert(holder, BTreeSet::from([7]));
            assert!(unproven_read(cx, &mut st, x, load), "exact holder of site 7");
            // A value with no provenance claim at all (static storage, or none known) poisons nothing.
            let mut st = protected_holder(holder, &[7]);
            st.pv.insert(x, Pv::from([alt(&[], &[])]));
            run_stmt(cx, &mut st, store);
            assert!(st.fo_poison.is_empty());
        });
    }

    #[test]
    fn the_untracked_poison_is_kept_per_class() {
        with_field_fixture(|cx, _, _, _, _| {
            let mut st = s();
            st.fo_poison.insert((Ctx::untracked_key(&Some("Parent".into())), 0));
            let (holder, parent, other) = (Local(1), Some(ClassKey::from("Parent")), Some(ClassKey::from("Other")));
            assert!(cx.field_may_be_poisoned(&st, holder, &parent, 0));
            assert!(!cx.field_may_be_poisoned(&st, holder, &other, 0), "an untracked object of another class with the same field index");
            assert!(!cx.field_may_be_poisoned(&st, holder, &parent, 1));
        });
    }

    #[test]
    fn a_holder_with_no_points_to_set_may_be_a_poisoned_tracked_object_of_its_class() {
        // Review of #487: `q = outer.parent` carries no `pts`, and `q.child` may be the object of site 7 whose field was marked.
        let classes = BTreeMap::from([(7, "Parent".into()), (5, "Other".into())]);
        with_field_fixture_in(classes, |cx, holder, x, load, _| {
            let mut st = protected_holder(holder, &[7]);
            st.fo_poison.insert((7, 0));
            st.pts.remove(&holder);
            assert!(unproven_read(cx, &mut st, x, load), "an alias with no pts, class Parent");
            // A marked site of another class is not this holder's poison (still unproven without a proof).
            let mut st = protected_holder(holder, &[7]);
            st.fo_poison.insert((5, 0));
            st.pts.remove(&holder);
            run_stmt(cx, &mut st, load);
            assert_eq!(st.pv.get(&x), Some(&Pv::from([unproven()])), "another class is not poisoned");
            // A holder that names tracked sites only keeps the precise answer (not poisoned, unproven without a proof).
            let mut st = protected_holder(holder, &[8]);
            st.fo_poison.insert((7, 0));
            run_stmt(cx, &mut st, load);
            assert_eq!(st.pv.get(&x), Some(&Pv::from([unproven()])), "a tracked holder of another site is not poisoned");
        });
    }

    #[test]
    fn the_poison_marker_survives_the_cap_and_the_combination_of_ways() {
        let ordinary = |n: u32| alt(&[(n, Root::Unrooted)], &[]);
        let nine = std::iter::once(poisoned()).chain((0..8).map(|n| ordinary(100 + n))).collect();
        assert_eq!(cap(nine), Pv::Many { claims: true }, "nine ways, one marked");
        let eight: BTreeSet<Alt> = std::iter::once(poisoned()).chain((0..7).map(|n| ordinary(100 + n))).collect();
        assert_eq!(cap(eight.clone()), Pv::Ways(eight), "eight ways are kept as they are");
        let plain = (0..9).map(|n| alt(&[], &[9 + n])).collect();
        assert_eq!(cap(plain), Pv::Many { claims: false }, "nine ways that name no dynamic arena claim nothing");
        let marked_only = std::iter::once(poisoned()).chain((0..8).map(|n| alt(&[], &[9 + n]))).collect();
        assert_eq!(cap(marked_only), Pv::Many { claims: true }, "nine ways, only the mark makes it a claim");
        let naming = (0..9).map(|n| ordinary(100 + n)).collect();
        assert_eq!(cap(naming), Pv::Many { claims: true }, "nine ways that name arenas keep that claim");
        assert!(both(&poisoned(), &ordinary(1)).poison);
        // And the re-store still marks the destination after the cap: a value of nine ways, one of them marked.
        with_field_fixture(|cx, holder, x, _, store| {
            let mut st = protected_holder(holder, &[7]);
            let mut ways: BTreeSet<Alt> = (0..8).map(|n| ordinary(100 + n)).collect();
            ways.insert(poisoned());
            st.pv.insert(x, cap(ways));
            run_stmt(cx, &mut st, store);
            assert!(st.fo_poison.contains(&(7, 0)));
        });
    }

    #[test]
    fn an_earlier_instance_value_stored_into_a_holder_of_the_same_arena_is_still_a_claim() {
        with_field_fixture(|cx, holder, x, load, store| {
            // Review of #487: `x` names the earlier instance of A and the holder is in A: the keys match, the instances do not.
            let mut st = protected_holder(holder, &[7]);
            st.pv.insert(x, Pv::from([alt(&[(A, Root::Old(None))], &[])]));
            run_stmt(cx, &mut st, store);
            assert!(st.fo_poison.contains(&(7, 0)), "{:?}", st.fo_poison);
            assert!(unproven_read(cx, &mut st, x, load));
            // The ordinary case: the same current instance, no claim.
            let mut st = protected_holder(holder, &[7]);
            st.pv.insert(x, Pv::from([alt(&[(A, Root::Unrooted)], &[])]));
            run_stmt(cx, &mut st, store);
            assert!(st.fo_poison.is_empty());
        });
    }

    #[test]
    fn a_write_through_a_holder_without_one_site_poisons_what_fo_write_would_invalidate() {
        let classes = BTreeMap::from([(7, "Parent".into()), (8, "Parent".into()), (9, "Parent".into()), (5, "Other".into())]);
        with_field_fixture_in(classes, |cx, holder, _, _, _| {
            let mut st = s();
            st.pts.insert(holder, BTreeSet::from([7, 8]));
            let sites = cx.poison_sites(&st, holder, &Some("Parent".into()));
            // Every `Parent` site (9 too: `fo_write` drops its fact), the untracked `Parent` objects, not the other class.
            assert_eq!(sites, BTreeSet::from([7, 8, 9, Ctx::untracked_key(&Some("Parent".into()))]));
            // An exactly identified holder marks its own site only.
            st.pts.insert(holder, BTreeSet::from([7]));
            assert_eq!(cx.poison_sites(&st, holder, &Some("Parent".into())), BTreeSet::from([7]));
        });
    }

    #[test]
    fn a_pin_on_another_arena_is_not_inherited_and_a_projected_source_keeps_the_mark() {
        with_field_fixture(|cx, holder, x, load, store| {
            // Review of #487: the holder's alternative names A only, but its observation targets arena 30. The pin keeps nothing of A alive.
            let mut st = read_state(holder, vec![alt(&[(A, Root::Unrooted)], &[9])], Own::Dyn(Local(A)), false, &[]);
            st.obs.get_mut(&Local(9)).unwrap().target = BTreeSet::from([Own::Dyn(Local(30))]);
            run_stmt(cx, &mut st, load);
            assert_eq!(st.pv[&x], Pv::from([alt(&[(A, Root::Unrooted)], &[])]));
            // A value stored from a holder with a poisoned field: `h.f = a.f` (a projected source) marks the destination field.
            let direct = Statement { kind: StmtKind::Assign(Place { local: holder, proj: vec![Proj::Deref, Proj::Field(0)] }, Rvalue::Use(Operand::Copy(Place { local: x, proj: vec![Proj::Deref, Proj::Field(0)] }))), ..store.clone() };
            let mut st = protected_holder(holder, &[8]);
            st.pts.insert(x, BTreeSet::from([7]));
            st.fo_poison.insert((7, 0));
            run_stmt(cx, &mut st, &direct);
            assert!(st.fo_poison.contains(&(8, 0)), "{:?}", st.fo_poison);
            let mut st = protected_holder(holder, &[8]);
            st.pts.insert(x, BTreeSet::from([7]));
            run_stmt(cx, &mut st, &direct);
            assert!(!st.fo_poison.contains(&(8, 0)), "an unmarked source marks nothing");
        });
    }

    #[test]
    fn a_value_of_the_current_instance_stored_into_an_earlier_instance_holder_is_a_claim() {
        with_field_fixture(|cx, holder, x, _, store| {
            let mut st = protected_holder(holder, &[7]);
            st.pv.insert(holder, Pv::from([alt(&[(A, Root::Old(None))], &[])]));
            st.pv.insert(x, Pv::from([alt(&[(A, Root::Unrooted)], &[])]));
            run_stmt(cx, &mut st, store);
            assert!(st.fo_poison.contains(&(7, 0)), "{:?}", st.fo_poison);
        });
    }

    #[test]
    fn the_message_of_a_marked_value_names_no_observation() {
        with_field_fixture(|cx, holder, x, _, _| {
            let mut st = protected_holder(holder, &[7]);
            st.pv.insert(x, Pv::from([poisoned()]));
            let mut found = Vec::new();
            cx.sp_check(&st, &BTreeSet::from([x]), "call", &mut |_, m| found.push(m), None);
            assert!(found.iter().any(|m| m.contains(&format!("_{} has no proven protection path", x.0))) && found.iter().all(|m| !m.contains("4294967295")), "{found:?}");
        });
    }

    #[test]
    fn a_result_derived_from_a_marked_value_stays_marked() {
        with_field_fixture(|cx, holder, x, _, _| {
            // Review of #487: `y = f(x)` with a known result arena: the marker is no pin, so the pin intersection must not drop it.
            let mut st = s();
            st.f.insert(holder, Own::Dyn(Local(B)));
            st.pv.insert(x, Pv::from([poisoned()]));
            let prev = Ctx::snap(&st, &[holder]);
            let hidden = Input::Alts(Pv::from([alt(&[(B, Root::Unrooted)], &[])]));
            cx.derive(&mut st, &[holder], &[Input::Local(x), hidden], Derivation::Alias, &prev);
            assert!(st.pv[&holder].ways().unwrap().iter().all(|a| a.poison), "{:?}", st.pv[&holder]);
            assert!(st.pv[&holder].ways().unwrap().iter().any(|a| a.pairs.is_none()), "the unproven way is not replaced by the known arena: {:?}", st.pv[&holder]);
            assert!(Ctx::claims_unproven(&st, holder, Local(99)));
        });
    }

    #[test]
    fn a_claim_needs_one_arena_and_one_instance_on_every_way_of_both_sides() {
        // Review: `pv` is a set of ways per local, not a relation between two locals, so equal unions prove nothing.
        let claim = |value: Option<Vec<Alt>>, holder: Option<Vec<Alt>>| {
            let mut st = s();
            if let Some(v) = value {
                st.pv.insert(Local(1), v.into_iter().collect());
            }
            if let Some(h) = holder {
                st.pv.insert(Local(2), h.into_iter().collect());
            }
            Ctx::claims_unproven(&st, Local(1), Local(2))
        };
        let (a, b) = (|r: Root| alt(&[(A, r)], &[]), |r: Root| alt(&[(B, r)], &[]));
        let cur = || Root::Unrooted;
        assert!(!claim(Some(vec![a(cur())]), Some(vec![a(cur())])), "the one current arena on both sides");
        assert!(!claim(Some(vec![alt(&[], &[])]), Some(vec![a(cur())])), "static storage names no dynamic arena");
        assert!(claim(Some(vec![a(cur())]), Some(vec![b(cur())])), "another arena");
        assert!(claim(Some(vec![a(cur()), b(cur())]), Some(vec![a(cur()), b(cur())])), "equal unions of two arenas: a mismatch on some path is not excluded");
        assert!(claim(Some(vec![a(cur()), alt(&[], &[])]), Some(vec![a(cur())])), "a way that names no arena beside one that does");
        assert!(claim(Some(vec![a(Root::Old(None))]), Some(vec![a(cur())])), "an earlier instance of the value");
        assert!(claim(Some(vec![a(cur())]), Some(vec![a(Root::Old(None))])), "an earlier instance of the holder");
        assert!(claim(Some(vec![a(cur())]), None), "a holder with no provenance");
        assert!(claim(Some(vec![a(cur())]), Some(vec![unproven()])), "a holder with an unproven way");
        assert!(claim(None, Some(vec![a(cur())])), "#489: a value with no provenance is unproven");
        // Review: one way per path, no correlation between the locals: the value's arena is among the holder's ways, not on all of them.
        assert!(claim(Some(vec![b(cur())]), Some(vec![a(Root::By(BTreeSet::from([Own::Root]))), b(cur())])), "holder [{A}, {B}], value [{B}]");
    }

    #[test]
    fn poison_is_provenance_not_protection_and_leaves_real_pins_alone() {
        with_field_fixture(|cx, holder, x, _, store| {
            let check = |st: &S| {
                let mut found = Vec::new();
                cx.sp_check(st, &BTreeSet::from([x]), "call", &mut |_, m| found.push(m), None);
                found
            };
            // A marked way proves nothing: SP rejects it on its own.
            let mut st = protected_holder(holder, &[7]);
            st.pv.insert(x, Pv::from([poisoned()]));
            assert!(is_unproven_for(&check(&st), x));
            // A marked way that is also held by a real pin keeps the protection that pin gives, and the mark still says "claim".
            let marked_pinned = Alt { pairs: None, obs: BTreeSet::from([Pin::Obs(Local(9))]), poison: true };
            st.pv.insert(x, Pv::from([marked_pinned]));
            assert_eq!(check(&st), Vec::<String>::new());
            assert!(Ctx::claims_unproven(&st, x, holder));
            // Releasing the pin takes that protection away; the mark does not replace it.
            st.obs.get_mut(&Local(9)).unwrap().st = BTreeSet::from([ObsSt::Released]);
            assert!(!check(&st).is_empty());
            // The mark of a value does not turn into a field fact: a store of it never gives `fo`, and Conf has no owner for it.
            let mut st = protected_holder(holder, &[7]);
            st.pv.insert(x, Pv::from([poisoned()]));
            run_stmt(cx, &mut st, store);
            assert!(st.fo.is_empty() && st.fo_poison.contains(&(7, 0)));
        });
    }

    #[test]
    fn the_marks_of_a_join_never_get_smaller() {
        // Monotonicity: a join keeps every mark of either side, every poisoned way, and the may-instances.
        let mut a = s();
        a.fo_poison.insert((7, 0));
        a.pv.insert(Local(1), Pv::from([poisoned()]));
        let mut b = s();
        b.fo_poison.insert((8, 1));
        b.pv.insert(Local(1), Pv::from([alt(&[(A, Root::Unrooted)], &[])]));
        for j in [join(&a, &b), join(&b, &a)] {
            assert!(j.fo_poison.is_superset(&a.fo_poison) && j.fo_poison.is_superset(&b.fo_poison));
            assert!(j.pv[&Local(1)].ways().unwrap().iter().any(|w| w.poison) && j.pv[&Local(1)].ways().unwrap().len() == 2);
        }
        // The join is idempotent and stable (a fixed point of itself).
        assert_eq!(join(&a, &a).fo_poison, a.fo_poison);
        let j = join(&a, &b);
        assert_eq!((join(&j, &a).fo_poison, join(&j, &b).pv), (j.fo_poison.clone(), j.pv.clone()));
    }

    #[test]
    fn a_marked_value_proves_no_owner_and_a_projected_source_moves_a_proven_owner() {
        with_field_fixture(|cx, holder, x, load, store| {
            // Review: `derive` leaves `{B}` with the flag and `st.f = Dyn(B)`; storing it into an exactly identified object must not read as
            // a proven owner (and must not clear a mark): no `fo`, the field is marked, the read-back is unproven and has no owner.
            let mut st = protected_holder(holder, &[7]);
            st.f.insert(x, Own::Dyn(Local(B)));
            st.pv.insert(x, Pv::from([Alt { pairs: Some(BTreeMap::from([(Local(B), Root::Unrooted)])), obs: BTreeSet::new(), poison: true }]));
            run_stmt(cx, &mut st, store);
            assert!(st.fo.is_empty() && st.fo_poison.contains(&(7, 0)), "{:?} {:?}", st.fo, st.fo_poison);
            assert!(unproven_read(cx, &mut st, x, load));
            assert_eq!(cx.resolve_owner(&ArenaTarget::ObjectArena(x), load.region, &st), None);
            assert_eq!(Ctx::owner_instance(&st, x, Own::Dyn(Local(B))), None);
            // Review: `h.f = a.child` where the source field has a proven owner (B, an earlier instance or not) and `h` is one exactly
            // identified object: the owner moves with the value, and the read-back has it.
            let direct = Statement { kind: StmtKind::Assign(Place { local: holder, proj: vec![Proj::Deref, Proj::Field(0)] }, Rvalue::Use(Operand::Copy(Place { local: x, proj: vec![Proj::Deref, Proj::Field(0)] }))), ..store.clone() };
            for old in [false, true] {
                let mut st = protected_holder(holder, &[8]);
                st.pts.insert(x, BTreeSet::from([7]));
                st.fo.insert((7, 0), Own::Dyn(Local(B)));
                if old {
                    st.fo_old.insert((7, 0));
                }
                st.fo_poison.insert((8, 0));
                run_stmt(cx, &mut st, &direct);
                assert_eq!((st.fo.get(&(8, 0)), st.fo_old.contains(&(8, 0)), st.fo_poison.contains(&(8, 0))), (Some(&Own::Dyn(Local(B))), old, false), "old = {old}");
                st.pts.insert(x, BTreeSet::from([8]));
                run_stmt(cx, &mut st, load);
                assert_eq!(st.fv.get(&x), Some(&Own::Dyn(Local(B))), "the read-back has the owner (old = {old})");
            }
        });
    }

    #[test]
    fn widening_keeps_the_claim_of_ways_that_name_a_dynamic_arena() {
        with_field_fixture(|cx, holder, x, load, store| {
            // Nine ways, none marked, each naming an arena, no `st.f`: the stored value still claims.
            let mut st = protected_holder(holder, &[7]);
            let nine = (0..9).map(|n| alt(&[(100 + n, Root::Unrooted)], &[])).collect();
            st.pv.insert(x, cap(nine));
            run_stmt(cx, &mut st, store);
            assert!(st.fo_poison.contains(&(7, 0)), "{:?}", st.fo_poison);
            assert!(unproven_read(cx, &mut st, x, load));
        });
    }

    // --- #489 sound contained-read rule regression tests ---

    pub(super) fn check_src_bodies(src: &str) -> (crate::ty::TyCtx, Vec<Body>, Summaries) {
        let mut checked = crate::frontend::check(src);
        let (hir, report) = (checked.hir.take().unwrap(), checked.report.take().unwrap());
        let mono = crate::mono::monomorphize(&hir, &mut checked.tcx, &report).unwrap();
        let bodies = crate::mir::build::build_program(&mono, &checked.tcx).unwrap();
        let sums = Summaries::of(&bodies, &checked.tcx);
        (checked.tcx, bodies, sums)
    }

    #[test]
    fn reproducer_a_call_clears_fo_and_prevents_fallback_inheritance() {
        // #489 reproducer A (call case): holder rooted & pinned in A; a real unknown `Call` terminator runs through `block_body`,
        // clearing `fo` and setting `fo_poison_all`; reads afterwards (with or without prior `fo`) return `poisoned()` and SP rejects.
        let src = "class Child { n: i32 }\nclass Parent { child: Child }\nfun main(): i32 {\n    val p = Parent(Child(1))\n    val c = p.child\n    return c.n\n}\n";
        let mut checked = crate::frontend::check(src);
        let (hir, report) = (checked.hir.take().unwrap(), checked.report.take().unwrap());
        let mono = crate::mono::monomorphize(&hir, &mut checked.tcx, &report).unwrap();
        let mut bodies = crate::mir::build::build_program(&mono, &checked.tcx).unwrap();
        let main = bodies.iter_mut().find(|b| b.name == "main").unwrap();
        let load = main.blocks.iter().flat_map(|b| &b.stmts).find(|s| matches!(&s.kind, StmtKind::Assign(dst, Rvalue::Use(Operand::Copy(src) | Operand::Move(src))) if dst.is_bare() && Ctx::class_field(src).is_some())).unwrap().clone();
        let (holder, x) = match &load.kind {
            StmtKind::Assign(dst, Rvalue::Use(Operand::Copy(src) | Operand::Move(src))) => (src.local, dst.local),
            _ => unreachable!(),
        };
        let call_term = Terminator {
            span: Default::default(),
            node: None,
            kind: TermKind::Call { callee: "unknown_external".into(), args: vec![], hidden: vec![], dest: Place::local(Local(0)), target: None, ret_borrows: vec![], vec_method: None, ret_origin: RetOrigin::Unknown },
            region: RegionId(0),
        };
        main.blocks = vec![Block { stmts: vec![], term: Some(call_term) }];
        let cx = Ctx { body: main, tcx: &checked.tcx, pushed: BTreeSet::new(), scoped: BTreeMap::new(), unscoped: BTreeSet::new(), by_address: BTreeSet::new(), addressed: Addressed::default(), site_base: site_bases(main), site_class: BTreeMap::from([(7, "Parent".into())]), sums: &Summaries::default(), defer: false, collect_audit: false, cur: Default::default(), sp: None, classes: Default::default(), paths: Default::default(), aliases: Default::default(), env_meta: None, of_made: std::cell::Cell::new(false) };
        let mut st = protected_holder(holder, &[7]);
        st.fo.insert((7, 0), Own::Dyn(Local(A)));
        cx.block_body(0, &mut st, &mut |_, _| {});
        assert!(st.fo.is_empty() && st.fo_poison_all, "unknown call clears fo and sets fo_poison_all");
        run_stmt(&cx, &mut st, &load);
        assert_eq!(st.pv.get(&x), Some(&Pv::from([poisoned()])));
        assert!(unproven_read(&cx, &mut st, x, &load), "field with prior fo after unknown call must be rejected");
        // Field that never had a prior `fo` entry also fails closed after unknown call.
        let mut st2 = protected_holder(holder, &[7]);
        cx.block_body(0, &mut st2, &mut |_, _| {});
        assert!(st2.fo_poison_all);
        run_stmt(&cx, &mut st2, &load);
        assert_eq!(st2.pv.get(&x), Some(&Pv::from([poisoned()])));
        assert!(unproven_read(&cx, &mut st2, x, &load), "field without prior fo after unknown call must be rejected");
    }

    #[test]
    fn reproducer_b_unproven_store_without_own_dyn_poisons_and_propagates() {
        // #489 reproducer B (unproven-store case): missing `pv` and `pairs: None` (no `Own::Dyn`) poison the field,
        // and propagating `x = h1.f; h2.g = x; y = h2.g` never resurrects provenance.
        with_field_fixture(|cx, holder, x, load, store| {
            // Case 1: missing `pv` (no `st.f`).
            let mut st = protected_holder(holder, &[7]);
            st.pv.remove(&x);
            st.f.remove(&x);
            assert!(Ctx::claims_unproven(&st, x, holder));
            run_stmt(cx, &mut st, store);
            assert!(st.fo_poison.contains(&(7, 0)) && st.fo.is_empty());
            run_stmt(cx, &mut st, load);
            assert_eq!(st.pv.get(&x), Some(&Pv::from([poisoned()])));
            assert!(unproven_read(cx, &mut st, x, load));

            // Case 2: `pairs: None` without `Own::Dyn` in `st.f`.
            let mut st = protected_holder(holder, &[7]);
            st.f.remove(&x);
            st.pv.insert(x, Pv::from([unproven()]));
            assert!(Ctx::claims_unproven(&st, x, holder));
            run_stmt(cx, &mut st, store);
            assert!(st.fo_poison.contains(&(7, 0)) && st.fo.is_empty());
            run_stmt(cx, &mut st, load);
            assert_eq!(st.pv.get(&x), Some(&Pv::from([poisoned()])));

            // Case 3: propagation through a second field (`x = h1.f; h2.g = x; y = h2.g`) never resurrects protection.
            let mut st = protected_holder(holder, &[7]);
            st.f.remove(&x);
            st.pv.remove(&x);
            run_stmt(cx, &mut st, load);
            assert_eq!(st.pv.get(&x), Some(&Pv::from([unproven()])));
            st.pts.insert(holder, BTreeSet::from([8]));
            run_stmt(cx, &mut st, store);
            assert!(st.fo_poison.contains(&(8, 0)));
            run_stmt(cx, &mut st, load);
            assert_eq!(st.pv.get(&x), Some(&Pv::from([poisoned()])));
            assert!(unproven_read(cx, &mut st, x, load));
        });
    }

    #[test]
    fn field_effects_summaries_track_direct_transitive_recursive_and_closure_effects() {
        let src = r#"
class A {
    f: i32
    g: i32
}
class B {
    f: i32
}
fun pure(a: A): i32 { return a.f }
fun write_a_f(a: A) { a.f = 1 }
fun write_a_g(a: A) { a.g = 2 }
fun write_b_f(b: B) { b.f = 3 }
fun wrap1(a: A) { write_a_f(a) }
fun wrap2(a: A) { wrap1(a) }
fun both_ab(a: A, b: B) {
    write_a_f(a)
    write_b_f(b)
}
fun rec_write(a: A, n: i32) {
    if (n > 0) {
        a.f = n
        rec_write(a, n - 1)
    }
}
fun call_cb(a: A, cb: () -> i32): i32 { return cb() }
fun main(): i32 {
    val a = A(0, 0)
    val b = B(0)
    pure(a)
    write_a_g(a)
    wrap2(a)
    both_ab(a, b)
    rec_write(a, 2)
    return call_cb(a, { -> 7 })
}
"#;
        let (_tcx, _bodies, sums) = check_src_bodies(src);
        let fid = |c: &str, i: u32| FieldId { class: c.into(), index: i };
        assert!(sums.field_effects("pure").is_empty(), "pure function has empty field effects");
        assert_eq!(sums.field_effects("write_a_f"), FieldEffects::Known(BTreeSet::from([fid("A", 0)])));
        assert_eq!(sums.field_effects("write_a_g"), FieldEffects::Known(BTreeSet::from([fid("A", 1)])));
        assert_eq!(sums.field_effects("write_b_f"), FieldEffects::Known(BTreeSet::from([fid("B", 0)])));
        assert_eq!(sums.field_effects("wrap2"), FieldEffects::Known(BTreeSet::from([fid("A", 0)])), "two-level wrapper propagates effect");
        assert_eq!(sums.field_effects("both_ab"), FieldEffects::Known(BTreeSet::from([fid("A", 0), fid("B", 0)])), "multiple callees union effects");
        assert_eq!(sums.field_effects("rec_write"), FieldEffects::Known(BTreeSet::from([fid("A", 0)])), "complete recursive SCC converges to exact effect");
        assert_eq!(sums.field_effects("call_cb"), FieldEffects::ClosureUnknown, "CallClosure yields ClosureUnknown");
        assert!(sums.field_effects("call_cb").is_unknown());
        assert_eq!(sums.field_effects("missing_callee"), FieldEffects::Unknown, "absent summary is Unknown, never empty");
    }

    #[test]
    fn field_effects_invalidation_keeps_unrelated_fields_and_classes() {
        let classes = BTreeMap::from([(7, "Parent".into()), (8, "Other".into())]);
        with_field_fixture_in(classes, |cx, holder, x, load, _| {
            let mut st = protected_holder(holder, &[7]);
            st.fo.insert((7, 0), Own::Dyn(Local(A)));
            st.fo.insert((7, 1), Own::Dyn(Local(A)));
            st.fo.insert((8, 0), Own::Dyn(Local(A)));
            // Invalidating `Parent.1` leaves `Parent.0` and `Other.0` intact.
            cx.invalidate_field_id(&mut st, &FieldId { class: "Parent".into(), index: 1 });
            assert_eq!(st.fo.get(&(7, 0)), Some(&Own::Dyn(Local(A))));
            assert!(!st.fo.contains_key(&(7, 1)) && st.fo_poison.contains(&(7, 1)));
            assert_eq!(st.fo.get(&(8, 0)), Some(&Own::Dyn(Local(A))));
            // Invalidating `Other.0` leaves `Parent.0` intact.
            cx.invalidate_field_id(&mut st, &FieldId { class: "Other".into(), index: 0 });
            assert_eq!(st.fo.get(&(7, 0)), Some(&Own::Dyn(Local(A))));
            assert!(!st.fo.contains_key(&(8, 0)) && st.fo_poison.contains(&(8, 0)));
            // Invalidating `Parent.0` drops it and poisons it.
            cx.invalidate_field_id(&mut st, &FieldId { class: "Parent".into(), index: 0 });
            assert!(!st.fo.contains_key(&(7, 0)) && st.fo_poison.contains(&(7, 0)));
            run_stmt(cx, &mut st, load);
            assert_eq!(st.pv.get(&x), Some(&Pv::from([poisoned()])));
        });
    }

    #[test]
    fn poison_takes_precedence_over_fo_and_contained_fields() {
        // Explicit `fo_poison` overrides both a coexisting `fo` entry and `contained_fields`.
        let src = "class Child { n: i32 }\nclass Parent { child: Child }\nfun main(): i32 {\n    val p = Parent(Child(1))\n    val c = p.child\n    return c.n\n}\n";
        let mut checked = crate::frontend::check(src);
        let (hir, report) = (checked.hir.take().unwrap(), checked.report.take().unwrap());
        let mono = crate::mono::monomorphize(&hir, &mut checked.tcx, &report).unwrap();
        let bodies = crate::mir::build::build_program(&mono, &checked.tcx).unwrap();
        let body = bodies.iter().find(|b| b.name == "main").unwrap();
        let mut sums = Summaries::default();
        sums.contained_fields.insert(FieldId { class: "Parent".into(), index: 0 });
        let cx = Ctx { body, tcx: &checked.tcx, pushed: BTreeSet::new(), scoped: BTreeMap::new(), unscoped: BTreeSet::new(), by_address: BTreeSet::new(), addressed: Addressed::default(), site_base: site_bases(body), site_class: BTreeMap::from([(7, "Parent".into())]), sums: &sums, defer: false, collect_audit: false, cur: Default::default(), sp: None, classes: Default::default(), paths: Default::default(), aliases: Default::default(), env_meta: None, of_made: std::cell::Cell::new(false) };
        let load = body.blocks.iter().flat_map(|b| &b.stmts).find(|s| matches!(&s.kind, StmtKind::Assign(dst, Rvalue::Use(Operand::Copy(src) | Operand::Move(src))) if dst.is_bare() && Ctx::class_field(src).is_some())).unwrap();
        let (holder, x) = match &load.kind {
            StmtKind::Assign(dst, Rvalue::Use(Operand::Copy(src) | Operand::Move(src))) => (src.local, dst.local),
            _ => unreachable!(),
        };
        // With `contained_fields` alone (no poison, no `fo_poison_all`), `derive` inherits the holder's protection.
        let mut st = protected_holder(holder, &[7]);
        run_stmt(&cx, &mut st, load);
        assert_eq!(st.pv.get(&x), st.pv.get(&holder));
        // With `fo_poison_closure` and `contained_fields`, global containment survives closure call.
        let mut st = protected_holder(holder, &[7]);
        st.fo_poison_closure = true;
        run_stmt(&cx, &mut st, load);
        assert_eq!(st.pv.get(&x), st.pv.get(&holder));
        // With `fo_poison` coexisting with `fo`, poison WINS over both `fo` and `contained_fields`.
        let mut st = protected_holder(holder, &[7]);
        st.fo.insert((7, 0), Own::Dyn(Local(A)));
        st.fo_poison.insert((7, 0));
        run_stmt(&cx, &mut st, load);
        assert_eq!(st.pv.get(&x), Some(&Pv::from([poisoned()])));
        // With `fo_poison_all`, unknown call WINS over `contained_fields`.
        let mut st = protected_holder(holder, &[7]);
        st.fo_poison_all = true;
        run_stmt(&cx, &mut st, load);
        assert_eq!(st.pv.get(&x), Some(&Pv::from([poisoned()])));
    }

    #[test]
    fn claims_unproven_classifies_empty_none_poison_mixed_and_dyn() {
        let mut st = s();
        let (v, h) = (Local(1), Local(2));
        st.pv.insert(h, Pv::from([alt(&[(A, Root::By(BTreeSet::from([Own::Root])))], &[])]));
        // Missing pv
        assert!(Ctx::claims_unproven(&st, v, h));
        // Empty Pv
        st.pv.insert(v, Pv::default());
        assert!(Ctx::claims_unproven(&st, v, h));
        // `pairs: None` without Own::Dyn
        st.pv.insert(v, Pv::from([unproven()]));
        assert!(Ctx::claims_unproven(&st, v, h));
        // `poison: true`
        st.pv.insert(v, Pv::from([poisoned()]));
        assert!(Ctx::claims_unproven(&st, v, h));
        // Mixed alternatives: safe + unproven -> unproven
        st.pv.insert(v, Pv::from([alt(&[(A, Root::By(BTreeSet::from([Own::Root])))], &[]), unproven()]));
        assert!(Ctx::claims_unproven(&st, v, h));
        // Dynamic value with valid matching owner (accepted by `owner_fact` + `owner_instance`!)
        st.f.insert(v, Own::Dyn(Local(A)));
        st.pv.insert(v, Pv::from([alt(&[(A, Root::By(BTreeSet::from([Own::Root])))], &[])]));
        assert_eq!(Ctx::owner_fact(&st, v), Some(Own::Dyn(Local(A))));
        assert_eq!(Ctx::owner_instance(&st, v, Own::Dyn(Local(A))), Some(false));
        // Static/lexical provenance with no Own::Dyn -> not a claim
        st.f.remove(&v);
        st.pv.insert(v, Pv::from([alt(&[], &[])]));
        assert!(!Ctx::claims_unproven(&st, v, h));
    }

    #[test]
    fn join_preserves_fo_poison_all_and_closure_flags_and_field_effect_lattice() {
        let mut a = s();
        let mut b = s();
        b.fo_poison_all = true;
        b.fo_poison_closure = true;
        b.fo.insert((7, 0), Own::Dyn(Local(A)));
        a.fo.insert((7, 0), Own::Dyn(Local(A)));
        let j1 = join(&a, &b);
        let j2 = join(&b, &a);
        assert!(j1.fo_poison_all && j2.fo_poison_all);
        assert!(j1.fo_poison_closure && j2.fo_poison_closure);
        // FieldEffects lattice: Known < ClosureUnknown < Unknown.
        let mut fx = FieldEffects::empty();
        fx.join(&FieldEffects::Known(BTreeSet::from([FieldId { class: "C".into(), index: 0 }])));
        assert_eq!(fx, FieldEffects::Known(BTreeSet::from([FieldId { class: "C".into(), index: 0 }])));
        fx.join(&FieldEffects::ClosureUnknown);
        assert_eq!(fx, FieldEffects::ClosureUnknown);
        fx.join(&FieldEffects::Known(BTreeSet::from([FieldId { class: "D".into(), index: 1 }])));
        assert_eq!(fx, FieldEffects::ClosureUnknown);
        fx.join(&FieldEffects::Unknown);
        assert_eq!(fx, FieldEffects::Unknown);
        fx.join(&FieldEffects::ClosureUnknown);
        assert_eq!(fx, FieldEffects::Unknown);
    }

    #[test]
    fn end_to_end_containment_proof_for_same_and_cross_arena_fields() {
        // Same-arena field construction in a closed program is independently proven contained.
        let ok_src = r#"
class Inner { n: i32 }
class Outer { inner: Inner }
fun make(): Outer { return Outer(Inner(42)) }
fun main(): i32 {
    val o = make()
    val i = o.inner
    return i.n
}
"#;
        let (tcx, bodies, sums) = check_src_bodies(ok_src);
        assert!(sums.field_is_contained(&FieldId { class: "Outer".into(), index: 0 }), "Outer.inner allocated in same ResultSink");
        for b in &bodies {
            assert!(crate::mir::safepoint::verify_executable_with(b, &tcx, &sums).is_empty(), "fn {}", b.name);
        }

        // Cross-dynamic-arena field write (Parent in A, Child in B) is NOT contained.
        let cross_src = r#"
class Child { n: i32 }
class Parent { child: Child }
fun main(): i32 {
    val c = Child(1)
    val p = Parent(c)
    return p.child.n
}
"#;
        let mut checked = crate::frontend::check(cross_src);
        let (hir, report) = (checked.hir.take().unwrap(), checked.report.take().unwrap());
        let mono = crate::mono::monomorphize(&hir, &mut checked.tcx, &report).unwrap();
        let mut bodies = crate::mir::build::build_program(&mono, &checked.tcx).unwrap();
        // Mutate the MIR plan of `main`: put `Child` in dynamic arena A and `Parent` in dynamic arena B.
        let main = bodies.iter_mut().find(|b| b.name == "main").unwrap();
        let r0 = RegionId(0);
        let a_local = Local(main.locals.len() as u32);
        main.locals.push(LocalDecl { ty: checked.tcx.unit(), kind: LocalKind::Hidden(HiddenKind::DynamicArena), name: None, region: r0 });
        let b_local = Local(main.locals.len() as u32);
        main.locals.push(LocalDecl { ty: checked.tcx.unit(), kind: LocalKind::Hidden(HiddenKind::DynamicArena), name: None, region: r0 });
        let mut alloc_i = 0;
        let mut new_stmts = Vec::new();
        for st in main.blocks[0].stmts.drain(..) {
            if matches!(st.kind, StmtKind::Alloc { kind: AllocKind::Object { .. }, .. }) {
                let (d, mut st) = (if alloc_i == 0 { a_local } else { b_local }, st);
                alloc_i += 1;
                new_stmts.push(Statement { kind: StmtKind::ArenaCreateDynamic { dst: d, parent: ArenaTarget::Root, scoped: false }, ..st.clone() });
                new_stmts.push(Statement { kind: StmtKind::RegisterStrongRoot { owner: ArenaTarget::Current, arena: d }, ..st.clone() });
                if let StmtKind::Alloc { arena, .. } = &mut st.kind {
                    *arena = ArenaTarget::Fresh(d.0);
                }
                new_stmts.push(st);
            } else {
                new_stmts.push(st);
            }
        }
        main.blocks[0].stmts = new_stmts;
        let sums = Summaries::of(&bodies, &checked.tcx);
        assert!(!sums.field_is_contained(&FieldId { class: "Parent".into(), index: 0 }), "Parent.child across two dynamic arenas must NOT be contained");
    }

    #[test]
    fn converging_diamond_call_paths_resolve_if_caller_and_all_callers_lexical() {
        // PR #490 review thread PRRT_kwDOUjWs-c7GiJw3: two acyclic paths converging to the same `(body, cond)`
        // must succeed instead of being rejected as a cycle by a globally shared `seen` set.
        let src = r#"
class Inner { n: i32 }
class Outer { inner: Inner }
fun make(x: Inner): Outer { return Outer(x) }
fun path_a(x: Inner): Outer { return make(x) }
fun path_b(x: Inner): Outer { return make(x) }
fun main(): i32 {
    val i = Inner(1)
    val a = path_a(i)
    val b = path_b(i)
    return a.inner.n + b.inner.n
}
"#;
        let (tcx, bodies, sums) = check_src_bodies(src);
        // In `main`, `i = Inner(1)` is allocated in dynamic arena `_2`, whereas `path_a`/`path_b` receive lexical `r0` as `result_sink`:
        // `IfCaller` correctly rejects the cross-arena pair (Dyn vs Lex).
        assert!(!sums.field_is_contained(&FieldId { class: "Outer".into(), index: 0 }), "cross-arena Dyn/Lex call sites must NOT prove containment");
        for b in &bodies {
            assert!(crate::mir::safepoint::verify_executable_with(b, &tcx, &sums).is_empty(), "fn {}", b.name);
        }

        // Direct unit check for `all_callers_lexical` with converging diamond paths AND a real cycle.
        // `make`'s `Local(1)` is `LocalKind::Arg` (`CallArena::Arg(0)`).
        let body = bodies.iter().find(|b| b.name == "make").unwrap();
        let unique = BTreeMap::from([("leaf", body), ("a", body), ("b", body), ("root", body)]);
        let empty_closures = BTreeSet::new();
        let diamond_sites = BTreeMap::from([
            ("leaf".to_string(), vec![("a".to_string(), vec![Some(Own::Param(Local(1)))], None), ("b".to_string(), vec![Some(Own::Param(Local(1)))], None)]),
            ("a".to_string(), vec![("root".to_string(), vec![Some(Own::Lex(RegionId(0)))], None)]),
            ("b".to_string(), vec![("root".to_string(), vec![Some(Own::Lex(RegionId(0)))], None)]),
        ]);
        let (mut v, mut m) = (BTreeSet::new(), BTreeMap::new());
        assert!(all_callers_lexical("leaf", CallArena::Arg(0), &diamond_sites, &unique, &empty_closures, &mut v, &mut m).0);
        // Same diamond via `resolve_caller_cond` (a -> leaf and b -> leaf share `leaf`).
        let cond_sites = BTreeMap::from([
            ("leaf".to_string(), vec![("a".to_string(), vec![Some(Own::Param(Local(1)))], Some(Own::Sink)), ("b".to_string(), vec![Some(Own::Param(Local(1)))], Some(Own::Sink))]),
            ("a".to_string(), vec![("root".to_string(), vec![Some(Own::Lex(RegionId(0)))], Some(Own::Lex(RegionId(0))))]),
            ("b".to_string(), vec![("root".to_string(), vec![Some(Own::Lex(RegionId(0)))], Some(Own::Lex(RegionId(0))))]),
        ]);
        let (mut cv, mut cm, mut lv, mut lm) = (BTreeSet::new(), BTreeMap::new(), BTreeSet::new(), BTreeMap::new());
        assert!(resolve_caller_cond("leaf", CallArena::ResultSink, CallArena::Arg(0), &cond_sites, &unique, &empty_closures, &mut cv, &mut cm, &mut lv, &mut lm).0);
        // Real cycle must be rejected (I7).
        let cyclic_sites = BTreeMap::from([
            ("leaf".to_string(), vec![("a".to_string(), vec![Some(Own::Param(Local(1)))], None)]),
            ("a".to_string(), vec![("leaf".to_string(), vec![Some(Own::Param(Local(1)))], None)]),
        ]);
        let (mut v, mut m) = (BTreeSet::new(), BTreeMap::new());
        assert!(!all_callers_lexical("leaf", CallArena::Arg(0), &cyclic_sites, &unique, &empty_closures, &mut v, &mut m).0);
        // Mixed call sites (one lexical, one dynamic) must be rejected.
        let mixed_sites = BTreeMap::from([
            ("leaf".to_string(), vec![("a".to_string(), vec![Some(Own::Lex(RegionId(0)))], None), ("b".to_string(), vec![Some(Own::Dyn(Local(1)))], None)]),
        ]);
        let (mut v, mut m) = (BTreeSet::new(), BTreeMap::new());
        assert!(!all_callers_lexical("leaf", CallArena::Arg(0), &mixed_sites, &unique, &empty_closures, &mut v, &mut m).0);
    }

    #[test]
    fn projected_vec_copy_into_preserves_source_poison_and_does_not_forge_fo() {
        // PR #490 review thread PRRT_kwDOUjWs-c7GiJw7: `CopyInto` of a `Vec`/`SegVec` read from a field (`!src.is_bare()`)
        // must propagate `fo_poison` / missing field proof instead of dropping it on the floor.
        let src = r#"
class Holder { items: Vec<i32> }
fun main(): i32 {
    val h = Holder(Vec::<i32>())
    val c = h.items
    return c.len()
}
"#;
        let mut checked = crate::frontend::check(src);
        let (hir, report) = (checked.hir.take().unwrap(), checked.report.take().unwrap());
        let mono = crate::mono::monomorphize(&hir, &mut checked.tcx, &report).unwrap();
        let bodies = crate::mir::build::build_program(&mono, &checked.tcx).unwrap();
        let body = bodies.iter().find(|b| b.name == "main").unwrap();
        let holder = body.locals.iter().position(|d| crate::mono::class_instance_name(&checked.tcx, checked.tcx.deref_ty(d.ty)).as_deref() == Some("Holder")).map(|i| Local(i as u32)).unwrap();
        let dst = body.locals.iter().position(|d| checked.tcx.is_vec(d.ty)).map(|i| Local(i as u32)).unwrap();
        let proj_copy = Statement {
            span: Default::default(),
            node: None,
            kind: StmtKind::CopyInto { dst: Place::local(dst), src: Place { local: holder, proj: vec![Proj::Deref, Proj::Field(0)] }, arena: ArenaTarget::Current },
            debug: None,
            region: RegionId(0),
        };
        let cx = Ctx { body, tcx: &checked.tcx, pushed: BTreeSet::from([RegionId(0)]), scoped: BTreeMap::new(), unscoped: BTreeSet::new(), by_address: BTreeSet::new(), addressed: Addressed::default(), site_base: site_bases(body), site_class: BTreeMap::from([(7, "Holder".into())]), sums: &Summaries::default(), defer: false, collect_audit: false, cur: Default::default(), sp: None, classes: Default::default(), paths: Default::default(), aliases: Default::default(), env_meta: None, of_made: std::cell::Cell::new(false) };
        // Case 1: poisoned field -> copy keeps `poison: true` (and `claims_unproven` stays true).
        let mut st = protected_holder(holder, &[7]);
        st.fo_poison.insert((7, 0));
        run_stmt(&cx, &mut st, &proj_copy);
        assert!(st.pv[&dst].ways().unwrap().iter().any(|a| a.poison), "poisoned projected Vec copy must stay poisoned: {:?}", st.pv[&dst]);
        assert!(Ctx::claims_unproven(&st, dst, holder));
        // Case 2: unpoisoned handle-free `Vec<i32>` field with NO `fo` -> fresh header/buffer in `arena` stays clean (PRRT_kwDOUjWs-c7GifrS).
        let mut st2 = protected_holder(holder, &[7]);
        run_stmt(&cx, &mut st2, &proj_copy);
        assert!(st2.pv[&dst].ways().unwrap().iter().all(|a| !a.poison), "unpoisoned projected Vec<i32> copy stays clean: {:?}", st2.pv[&dst]);
        assert_eq!(st2.f.get(&dst), Some(&Own::Lex(RegionId(0))));
        // Case 3: exact non-poisoned field with valid `fo` -> clean header provenance in `arena`.
        let mut st3 = protected_holder(holder, &[7]);
        st3.fo.insert((7, 0), Own::Lex(RegionId(0)));
        run_stmt(&cx, &mut st3, &proj_copy);
        assert!(st3.pv[&dst].ways().unwrap().iter().all(|a| !a.poison), "proven projected Vec copy stays clean: {:?}", st3.pv[&dst]);
        assert_eq!(st3.f.get(&dst), Some(&Own::Lex(RegionId(0))));
    }

    #[test]
    fn summaries_of_invalidates_dependent_summaries_and_is_order_independent() {
        // P0.2: if a body fails verification in Pass 2 while `contained_fields` / `ret_in_sink` were non-empty,
        // `Summaries::of` discards Pass 2 and rebuilds with both empty — no summary may depend on an invalidated premise,
        // and input order of `bodies` must not change the result.
        let src = r#"
class Inner { n: i32 }
class Outer { inner: Inner }
fun good_make(): Outer { return Outer(Inner(1)) }
fun bad_fn(): i32 { return 0 }
fun main(): i32 {
    val o = good_make()
    val x = o.inner
    return x.n + bad_fn()
}
"#;
        let mut checked = crate::frontend::check(src);
        let (hir, report) = (checked.hir.take().unwrap(), checked.report.take().unwrap());
        let mono = crate::mono::monomorphize(&hir, &mut checked.tcx, &report).unwrap();
        let mut bodies = crate::mir::build::build_program(&mono, &checked.tcx).unwrap();
        // Inject a real T1 violation into `bad_fn` (a registered Ref slot overwritten without Store).
        let unit = checked.tcx.unit();
        let ref_ty = checked.tcx.arena_ref(unit);
        let bad = bodies.iter_mut().find(|b| b.name == "bad_fn").unwrap();
        let rlocal = Local(bad.locals.len() as u32);
        bad.locals.push(LocalDecl { ty: ref_ty, kind: LocalKind::Var, name: Some("bad_r".into()), region: RegionId(0) });
        let reg = Statement { span: Default::default(), node: None, kind: StmtKind::RegisterDrop { arena: ArenaTarget::Current, place: Place::local(rlocal), glue: DropGlue::RefSlot }, debug: None, region: RegionId(0) };
        let bad_write = Statement { span: Default::default(), node: None, kind: StmtKind::Assign(Place::local(rlocal), Rvalue::Use(Operand::Const(Const::Int(0)))), debug: None, region: RegionId(0) };
        bad.blocks[0].stmts.insert(0, bad_write);
        bad.blocks[0].stmts.insert(0, reg);
        let sums_fwd = Summaries::of(&bodies, &checked.tcx);
        let mut rev = bodies.clone();
        rev.reverse();
        let sums_rev = Summaries::of(&rev, &checked.tcx);
        assert!(sums_fwd.contained_fields.is_empty() && sums_fwd.ret_in_sink.is_empty(), "invalid body must clear contained_fields and ret_in_sink");
        assert!(!sums_fwd.field_effects.contains_key("bad_fn"), "invalid body must not export field_effects");
        assert!(!sums_fwd.field_preserving.contains("bad_fn"), "invalid body must not export field_preserving");
        assert_eq!(sums_fwd.contained_fields, sums_rev.contained_fields, "order independent");
        assert_eq!(sums_fwd.ret_in_sink, sums_rev.ret_in_sink, "order independent");
        assert_eq!(sums_fwd.field_effects, sums_rev.field_effects, "order independent");
        assert_eq!(sums_fwd.field_preserving, sums_rev.field_preserving, "order independent");
    }

    #[test]
    fn closure_unknown_disqualifies_containment_when_closure_set_incomplete_or_mutating() {
        // P0.3a: a `CallClosure` in a program with no `Rvalue::Closure` bodies has no complete target set -> empty `contained_fields`.
        let src = r#"
class Inner { n: i32 }
class Outer { inner: Inner }
fun make(): Outer { return Outer(Inner(1)) }
fun main(): i32 {
    val o = make()
    return o.inner.n
}
"#;
        let mut checked = crate::frontend::check(src);
        let (hir, report) = (checked.hir.take().unwrap(), checked.report.take().unwrap());
        let mono = crate::mono::monomorphize(&hir, &mut checked.tcx, &report).unwrap();
        let mut bodies = crate::mir::build::build_program(&mono, &checked.tcx).unwrap();
        let unit = checked.tcx.unit();
        let fn_ty = checked.tcx.add(TyData::Func { params: vec![], ret: unit, kind: crate::hir::ClosureKind::Fn });
        let main = bodies.iter_mut().find(|b| b.name == "main").unwrap();
        let _cb = Local(main.locals.len() as u32);
        main.locals.push(LocalDecl { ty: fn_ty, kind: LocalKind::Arg, name: Some("cb".into()), region: RegionId(0) });
        let mut ba = BlockAudit::default();
        ba.has_call_closure = true;
        ba.writes.push((FieldId { class: "Outer".into(), index: 0 }, WriteProof::SameArena));
        let audits = BTreeMap::from([("main".to_string(), BTreeMap::from([(0usize, ba)]))]);
        let unique = BTreeMap::from([("main", &*main)]);
        let out = compute_contained_fields(&audits, &unique, &BTreeSet::new());
        assert!(out.is_empty(), "CallClosure with empty closure_bodies must yield empty contained_fields");

        // P0.3b: a closure body that allocates directly in `object_arena(x)` preserves `SameArena` containment,
        // while a closure body that writes an external parameter `v` into `x.inner` disqualifies `Outer.inner` from `contained_fields`.
        let same_arena_src = r#"
class Inner { n: i32 }
class Outer { inner: Inner }
fun apply(o: Outer, f: (Outer) -> i32): i32 { return f(o) }
fun main(): i32 {
    val o = Outer(Inner(1))
    return apply(o, { x ->
        x.inner = Inner(2)
        x.inner.n
    })
}
"#;
        let (_tcx, bodies, same_sums) = check_src_bodies(same_arena_src);
        assert!(same_sums.field_is_contained(&FieldId { class: "Outer".into(), index: 0 }), "closure allocating in object_arena(x) preserves SameArena");

        // A closure body performing an `IfCaller` write into `Outer.inner` MUST disqualify `Outer.inner`
        // even when every call site has matching lexical arenas, because `resolve_caller_cond` rejects closure bodies.
        let mut cba = BlockAudit::default();
        cba.writes.push((FieldId { class: "Outer".into(), index: 0 }, WriteProof::IfCaller { holder: CallArena::Arg(0), value: CallArena::Arg(1) }));
        let mut call_ba = BlockAudit::default();
        call_ba.calls.push(("main$closure0".to_string(), vec![Some(Own::Lex(RegionId(0))), Some(Own::Lex(RegionId(0)))], None));
        let audits = BTreeMap::from([
            ("main$closure0".to_string(), BTreeMap::from([(0usize, cba)])),
            ("main".to_string(), BTreeMap::from([(0usize, call_ba)])),
        ]);
        let closure_body = bodies.iter().find(|b| b.name == "main$closure0").unwrap();
        let main_body = bodies.iter().find(|b| b.name == "main").unwrap();
        let unique = BTreeMap::from([("main$closure0", closure_body), ("main", main_body)]);
        let cset = BTreeSet::from(["main$closure0"]);
        assert!(compute_contained_fields(&audits, &unique, &cset).is_empty(), "IfCaller write inside a closure body must disqualify containment");
    }

    #[test]
    fn ret_in_sink_rejects_mixed_or_non_sink_returns() {
        // P0.4: a body returning `ResultSink` on one branch and a parameter on the other must NOT enter `ret_in_sink`.
        let src = r#"
class Box { n: i32 }
fun pick(flag: bool, arg: Box): Box {
    if (flag) {
        return Box(1)
    }
    return arg
}
fun main(): i32 {
    val b = Box(2)
    val r = pick(true, b)
    return r.n
}
"#;
        let (_tcx, _bodies, sums) = check_src_bodies(src);
        assert!(!sums.ret_in_sink.contains("pick"), "mixed ResultSink/Param return must not enter ret_in_sink");
        // Pure fresh factory returning from `ResultSink` on every path DOES enter `ret_in_sink`.
        let ok_src = r#"
class Box { n: i32 }
fun make(): Box { return Box(42) }
fun main(): i32 { return make().n }
"#;
        let (_tcx, _bodies, ok_sums) = check_src_bodies(ok_src);
        assert!(ok_sums.ret_in_sink.contains("make"), "fresh ResultSink factory enters ret_in_sink");
    }

    #[test]
    fn region_reset_clears_fo_keeps_poison_and_lex_encloses_is_directional() {
        let src = r#"
class Child { n: i32 }
class Parent { child: Child }
fun main(): i32 {
    val p = Parent(Child(1))
    {
        val c = p.child
        return c.n
    }
    return 0
}
"#;
        let mut checked = crate::frontend::check(src);
        let (hir, report) = (checked.hir.take().unwrap(), checked.report.take().unwrap());
        let mono = crate::mono::monomorphize(&hir, &mut checked.tcx, &report).unwrap();
        let bodies = crate::mir::build::build_program(&mono, &checked.tcx).unwrap();
        let body = bodies.iter().find(|b| b.name == "main").unwrap();
        assert!(body.regions.len() >= 2, "expected nested regions: {:?}", body.regions);
        // Inner region (1) is enclosed by outer region (0), never the reverse.
        assert!(lex_encloses(body, RegionId(1), RegionId(0)));
        assert!(!lex_encloses(body, RegionId(0), RegionId(1)));
        // `IfCaller` accepts inner holder / outer value (`lex_encloses`), rejects inverted outer holder / inner value.
        let unique = BTreeMap::from([("caller", body), ("callee", body)]);
        let empty_closures = BTreeSet::new();
        let ok_sites = BTreeMap::from([("callee".to_string(), vec![("caller".to_string(), vec![Some(Own::Lex(RegionId(1))), Some(Own::Lex(RegionId(0)))], None)])]);
        let bad_sites = BTreeMap::from([("callee".to_string(), vec![("caller".to_string(), vec![Some(Own::Lex(RegionId(0))), Some(Own::Lex(RegionId(1)))], None)])]);
        let (mut cv, mut cm, mut lv, mut lm) = (BTreeSet::new(), BTreeMap::new(), BTreeSet::new(), BTreeMap::new());
        assert!(resolve_caller_cond("callee", CallArena::Arg(0), CallArena::Arg(1), &ok_sites, &unique, &empty_closures, &mut cv, &mut cm, &mut lv, &mut lm).0);
        let (mut cv, mut cm, mut lv, mut lm) = (BTreeSet::new(), BTreeMap::new(), BTreeSet::new(), BTreeMap::new());
        assert!(!resolve_caller_cond("callee", CallArena::Arg(0), CallArena::Arg(1), &bad_sites, &unique, &empty_closures, &mut cv, &mut cm, &mut lv, &mut lm).0);

        // Post-`RegionReset` field-read tests WITH `Parent.0` globally proven in `contained_fields`.
        let holder = body.locals.iter().position(|d| crate::mono::class_instance_name(&checked.tcx, checked.tcx.deref_ty(d.ty)).as_deref() == Some("Parent")).map(|i| Local(i as u32)).unwrap();
        let x = body.locals.iter().position(|d| crate::mono::class_instance_name(&checked.tcx, checked.tcx.deref_ty(d.ty)).as_deref() == Some("Child")).map(|i| Local(i as u32)).unwrap();
        let load = Statement { span: Default::default(), node: None, kind: StmtKind::Assign(Place::local(x), Rvalue::Use(Operand::Copy(Place { local: holder, proj: vec![Proj::Deref, Proj::Field(0)] }))), debug: None, region: RegionId(1) };
        let reset_r1 = Statement { span: Default::default(), node: None, kind: StmtKind::RegionReset { region: RegionId(1), dst: Local(0) }, debug: None, region: RegionId(1) };
        let mut sums = Summaries::default();
        sums.contained_fields.insert(FieldId { class: "Parent".into(), index: 0 });
        let cx = Ctx { body, tcx: &checked.tcx, pushed: BTreeSet::from([RegionId(0), RegionId(1)]), scoped: BTreeMap::new(), unscoped: BTreeSet::new(), by_address: BTreeSet::new(), addressed: Addressed::default(), site_base: site_bases(body), site_class: BTreeMap::from([(7, "Parent".into())]), sums: &sums, defer: false, collect_audit: false, cur: Default::default(), sp: None, classes: Default::default(), paths: Default::default(), aliases: Default::default(), env_meta: None, of_made: std::cell::Cell::new(false) };

        // Case 1: dynamic holder rooted by `r1` loses its root at `RegionReset(r1)`; subsequent read via `contained_fields`
        // inherits `Root::Unrooted` (NOT a root!) and SP rejects it.
        let mut st = s();
        st.pts.insert(holder, BTreeSet::from([7]));
        st.f.insert(holder, Own::Dyn(Local(A)));
        st.rooted.insert(Local(A), Own::Lex(RegionId(1)));
        st.pv.insert(holder, Pv::from([alt(&[(A, Root::By(BTreeSet::from([Own::Lex(RegionId(1))])))], &[])]));
        st.fo.insert((7, 0), Own::Dyn(Local(A)));
        run_stmt(&cx, &mut st, &reset_r1);
        assert!(st.fo.is_empty() && st.fo_old.is_empty());
        assert_eq!(st.pv.get(&holder), Some(&Pv::from([alt(&[(A, Root::Unrooted)], &[])])));
        run_stmt(&cx, &mut st, &load);
        assert_eq!(st.pv.get(&x), Some(&Pv::from([alt(&[(A, Root::Unrooted)], &[])])), "post-reset read must stay Unrooted");
        let mut msgs = Vec::new();
        cx.sp_check(&st, &BTreeSet::from([x]), "call", &mut |_, m| msgs.push(m), None);
        assert!(msgs.iter().any(|m| m.starts_with("SP:") && m.contains("no protected strong root")), "expected SP unrooted rejection, got {msgs:?}");

        // Case 2: poisoned field stays `poisoned()` across `RegionReset(r1)` even when the holder's root in `r0` survives.
        let mut st2 = s();
        st2.pts.insert(holder, BTreeSet::from([7]));
        st2.f.insert(holder, Own::Dyn(Local(A)));
        st2.rooted.insert(Local(A), Own::Lex(RegionId(0)));
        st2.pv.insert(holder, Pv::from([alt(&[(A, Root::By(BTreeSet::from([Own::Lex(RegionId(0))])))], &[])]));
        st2.fo.insert((7, 0), Own::Dyn(Local(A)));
        st2.fo_old.insert((7, 0));
        st2.fo_poison.insert((7, 0));
        run_stmt(&cx, &mut st2, &reset_r1);
        assert!(st2.fo.is_empty() && st2.fo_old.is_empty());
        assert!(st2.fo_poison.contains(&(7, 0)), "RegionReset must preserve fo_poison");
        run_stmt(&cx, &mut st2, &load);
        assert_eq!(st2.pv.get(&x), Some(&Pv::from([poisoned()])), "poisoned field must stay poisoned after RegionReset");
        let mut msgs2 = Vec::new();
        cx.sp_check(&st2, &BTreeSet::from([x]), "call", &mut |_, m| msgs2.push(m), None);
        assert!(msgs2.iter().any(|m| m.starts_with("SP:")), "expected SP rejection for poisoned post-reset read, got {msgs2:?}");

        // Case 3: unpoisoned `SameArena` holder whose root in `r0` survives `RegionReset(r1)` cleanly keeps `Root::By([Lex(r0)])`.
        let mut st3 = s();
        st3.pts.insert(holder, BTreeSet::from([7]));
        st3.f.insert(holder, Own::Dyn(Local(A)));
        st3.rooted.insert(Local(A), Own::Lex(RegionId(0)));
        st3.pv.insert(holder, Pv::from([alt(&[(A, Root::By(BTreeSet::from([Own::Lex(RegionId(0))])))], &[])]));
        run_stmt(&cx, &mut st3, &reset_r1);
        run_stmt(&cx, &mut st3, &load);
        assert_eq!(st3.pv.get(&x), Some(&Pv::from([alt(&[(A, Root::By(BTreeSet::from([Own::Lex(RegionId(0))])))], &[])])), "surviving outer root remains valid");
        let mut msgs3 = Vec::new();
        cx.sp_check(&st3, &BTreeSet::from([x]), "call", &mut |_, m| msgs3.push(m), None);
        assert!(msgs3.is_empty(), "surviving outer root must pass SP, got {msgs3:?}");

        // Case 4: earlier-instance holder (`Root::Old(Some([Lex(r1)]))`) downgrades to `Root::Old(None)` at `RegionReset(r1)`
        // and the post-reset read stays `Root::Old(None)` (never upgraded to a current root).
        let mut st4 = s();
        st4.pts.insert(holder, BTreeSet::from([7]));
        st4.f.insert(holder, Own::Dyn(Local(A)));
        st4.pv.insert(holder, Pv::from([alt(&[(A, Root::Old(Some(BTreeSet::from([Own::Lex(RegionId(1))]))))], &[])]));
        run_stmt(&cx, &mut st4, &reset_r1);
        run_stmt(&cx, &mut st4, &load);
        assert_eq!(st4.pv.get(&x), Some(&Pv::from([alt(&[(A, Root::Old(None))], &[])])), "earlier instance must never upgrade on post-reset read");
        let mut msgs4 = Vec::new();
        cx.sp_check(&st4, &BTreeSet::from([x]), "call", &mut |_, m| msgs4.push(m), None);
        assert!(msgs4.iter().any(|m| m.starts_with("SP:")), "expected SP rejection for earlier-instance post-reset read, got {msgs4:?}");
    }

    #[test]
    fn generic_instances_produce_distinct_field_ids_and_vec_of_class_stays_poisoned() {
        let src = r#"
class A { x: i32 }
class B { y: i32 }
class Box<T> { value: T }
class Holder { items: Vec<i32> }
fun write_a(b: Box<A>) { b.value = A(3) }
fun write_b(b: Box<B>) { b.value = B(4) }
fun main(): i32 {
    val a = A(1)
    val b = B(2)
    val ba: Box<A> = Box(a)
    val bb: Box<B> = Box(b)
    write_a(ba)
    write_b(bb)
    val h = Holder(Vec::<i32>())
    val c = h.items
    return c.len()
}
"#;
        let (mut tcx, bodies, sums) = {
            let mut checked = crate::frontend::check(src);
            let (hir, report) = (checked.hir.take().unwrap_or_else(|| panic!("diags: {:?}", checked.diagnostics)), checked.report.take().unwrap());
            let mono = crate::mono::monomorphize(&hir, &mut checked.tcx, &report).unwrap();
            let bodies = crate::mir::build::build_program(&mono, &checked.tcx).unwrap();
            let sums = Summaries::of(&bodies, &checked.tcx);
            (checked.tcx, bodies, sums)
        };
        let fx_a = sums.field_effects("write_a");
        let fx_b = sums.field_effects("write_b");
        assert_ne!(fx_a, fx_b, "monomorphized Box<A>.value and Box<B>.value must have distinct FieldIds");
        assert!(!fx_a.is_unknown() && !fx_b.is_unknown());

        // MIR-level guard: a bare `CopyInto` of `Vec<A>` (shallow-copied object handles) with unproven source `pv` stays poisoned.
        let mut body = bodies.iter().find(|b| b.name == "main").unwrap().clone();
        let a_ty = body.locals.iter().find(|d| crate::mono::class_instance_name(&tcx, tcx.deref_ty(d.ty)).as_deref() == Some("A")).map(|d| tcx.deref_ty(d.ty)).unwrap();
        let dst = body.locals.iter().position(|d| tcx.is_vec(d.ty)).map(|i| Local(i as u32)).unwrap();
        let TyData::Class(vec_def, _) = tcx.data(body.locals[dst.0 as usize].ty).clone() else { panic!("expected Vec class") };
        let vec_a_ty = tcx.add(TyData::Class(vec_def, vec![a_ty]));
        let src_l = Local(body.locals.len() as u32);
        body.locals[dst.0 as usize].ty = vec_a_ty;
        body.locals.push(LocalDecl { ty: vec_a_ty, kind: LocalKind::Var, name: Some("src_va".into()), region: RegionId(0) });
        let bare_copy = Statement {
            span: Default::default(),
            node: None,
            kind: StmtKind::CopyInto { dst: Place::local(dst), src: Place::local(src_l), arena: ArenaTarget::Current },
            debug: None,
            region: RegionId(0),
        };
        let cx = Ctx { body: &body, tcx: &tcx, pushed: BTreeSet::from([RegionId(0)]), scoped: BTreeMap::new(), unscoped: BTreeSet::new(), by_address: BTreeSet::new(), addressed: Addressed::default(), site_base: site_bases(&body), site_class: BTreeMap::new(), sums: &Summaries::default(), defer: false, collect_audit: false, cur: Default::default(), sp: None, classes: Default::default(), paths: Default::default(), aliases: Default::default(), env_meta: None, of_made: std::cell::Cell::new(false) };
        let mut st = s();
        run_stmt(&cx, &mut st, &bare_copy);
        assert!(st.pv[&dst].ways().unwrap().iter().any(|a| a.poison), "Vec<Class> copy (shallow object handles) from unproven source must stay poisoned: {:?}", st.pv[&dst]);
    }

    #[test]
    fn deep_acyclic_call_chain_does_not_overflow_stack() {
        // PR #490 thread PRRT_kwDOUjWs-c7GifrQ: iterative DFS handles a 5,000-node acyclic chain without compiler stack overflow.
        let src = "class Inner { n: i32 }\nfun f(x: Inner): i32 { return x.n }\nfun main(): i32 { return f(Inner(1)) }\n";
        let (_tcx, bodies, _sums) = check_src_bodies(src);
        let body = bodies.iter().find(|b| b.name == "f").unwrap();
        let depth = 5000usize;
        let names: Vec<String> = (0..depth).map(|i| format!("fn_{i}")).collect();
        let mut unique: BTreeMap<&str, &Body> = BTreeMap::new();
        let mut sites: BTreeMap<String, Vec<(String, Vec<Option<Own>>, Option<Own>)>> = BTreeMap::new();
        let mut cond_sites: BTreeMap<String, Vec<(String, Vec<Option<Own>>, Option<Own>)>> = BTreeMap::new();
        for i in 0..depth {
            unique.insert(names[i].as_str(), body);
        }
        for i in 0..(depth - 1) {
            sites.insert(names[i].clone(), vec![(names[i + 1].clone(), vec![Some(Own::Param(Local(1)))], None)]);
            cond_sites.insert(names[i].clone(), vec![(names[i + 1].clone(), vec![Some(Own::Param(Local(1)))], Some(Own::Sink))]);
        }
        sites.insert(names[depth - 1].clone(), vec![("root".to_string(), vec![Some(Own::Lex(RegionId(0)))], None)]);
        cond_sites.insert(names[depth - 1].clone(), vec![("root".to_string(), vec![Some(Own::Lex(RegionId(0)))], Some(Own::Lex(RegionId(0))))]);
        let empty_closures = BTreeSet::new();
        let (mut v, mut m) = (BTreeSet::new(), BTreeMap::new());
        assert!(all_callers_lexical(names[0].as_str(), CallArena::Arg(0), &sites, &unique, &empty_closures, &mut v, &mut m).0);
        let (mut cv, mut cm, mut lv, mut lm) = (BTreeSet::new(), BTreeMap::new(), BTreeSet::new(), BTreeMap::new());
        assert!(resolve_caller_cond(names[0].as_str(), CallArena::ResultSink, CallArena::Arg(0), &cond_sites, &unique, &empty_closures, &mut cv, &mut cm, &mut lv, &mut lm).0);
    }

    #[test]
    fn recursive_scc_widens_to_unknown_when_external_callee_fails() {
        // PR #490 thread PRRT_kwDOUjWs-c7GifrO: when an external callee loses its summary in Phase C,
        // a recursive SCC calling it must widen to `Unknown` instead of keeping Phase A's `Known`.
        let src = r#"
class A { n: i32 }
fun bad_ext(a: A) { a.n = 1 }
fun rec_fn(a: A, k: i32) {
    if (k > 0) {
        bad_ext(a)
        rec_fn(a, k - 1)
    }
}
fun main(): i32 {
    val a = A(0)
    rec_fn(a, 1)
    return a.n
}
"#;
        let mut checked = crate::frontend::check(src);
        let (hir, report) = (checked.hir.take().unwrap(), checked.report.take().unwrap());
        let mono = crate::mono::monomorphize(&hir, &mut checked.tcx, &report).unwrap();
        let mut bodies = crate::mir::build::build_program(&mono, &checked.tcx).unwrap();
        let unit = checked.tcx.unit();
        let ref_ty = checked.tcx.arena_ref(unit);
        let bad = bodies.iter_mut().find(|b| b.name == "bad_ext").unwrap();
        let rlocal = Local(bad.locals.len() as u32);
        bad.locals.push(LocalDecl { ty: ref_ty, kind: LocalKind::Var, name: Some("bad_r".into()), region: RegionId(0) });
        let reg = Statement { span: Default::default(), node: None, kind: StmtKind::RegisterDrop { arena: ArenaTarget::Current, place: Place::local(rlocal), glue: DropGlue::RefSlot }, debug: None, region: RegionId(0) };
        let bad_write = Statement { span: Default::default(), node: None, kind: StmtKind::Assign(Place::local(rlocal), Rvalue::Use(Operand::Const(Const::Int(0)))), debug: None, region: RegionId(0) };
        bad.blocks[0].stmts.insert(0, bad_write);
        bad.blocks[0].stmts.insert(0, reg);
        let sums = Summaries::of(&bodies, &checked.tcx);
        assert_eq!(sums.field_effects("bad_ext"), FieldEffects::Unknown);
        assert_eq!(sums.field_effects("rec_fn"), FieldEffects::Unknown, "recursive SCC must widen to Unknown when external callee failed");
    }

    #[test]
    fn cap_results_track_clean_fresh_arg_and_fail_closed_for_opaque_captures() {
        let src = r#"
class Node { id: i32 }
class Box { r: ArenaRef<Node> }
fun clean(): () -> i32 { return { -> 1 } }
fun fresh(): () -> i32 {
    val n: ArenaRef<Node> = Node(2)
    return move (n) { -> n?.id ?: 0 }
}
fun wrap(r: ArenaRef<Node>): () -> i32 {
    return move (r) { -> r?.id ?: 0 }
}
fun grab(o: Box): () -> i32 {
    return move (o) { -> o.r?.id ?: 0 }
}
fun main(): i32 {
    val a: ArenaRef<Node> = Node(1)
    val o = Box(a)
    val f1 = clean()
    val f2 = fresh()
    val f3 = wrap(a)
    val f4 = grab(o)
    return f1() + f2() + f3() + f4()
}
"#;
        let (_tcx, _bodies, sums) = check_src_bodies(src);
        assert_eq!(sums.cap_results.get("clean"), Some(&BTreeSet::new()));
        assert_eq!(sums.cap_results.get("fresh"), Some(&BTreeSet::from([RefTarget::FreshFree])));
        assert_eq!(sums.cap_results.get("wrap"), Some(&BTreeSet::from([RefTarget::Arg(0)])));
        assert!(!sums.cap_results.contains_key("grab"), "opaque object capture must fail closed: {:?}", sums.cap_results);
    }

    /// Builds `src` and forces only dynamic arenas whose allocation span starts with an entry in `only` to be scoped,
    /// returning `(found, summaries, main_body)`. When `only` is empty, all dynamic arenas created in `main` are forced scoped.
    fn check_main_with_only_scoped(src: &str, only: &[&str]) -> (Found, Summaries, Body) {
        let mut checked = crate::frontend::check(src);
        assert!(checked.is_ok(), "{:?}", checked.diagnostics);
        let (hir, report) = (checked.hir.take().unwrap(), checked.report.take().unwrap());
        let mono = crate::mono::monomorphize_unchecked(&hir, &mut checked.tcx, &report).unwrap();
        let mut bodies = crate::mir::build::build_program(&mono, &checked.tcx).unwrap();
        let main = bodies.iter_mut().find(|b| b.name == "main").unwrap();
        for s in main.blocks.iter_mut().flat_map(|b| &mut b.stmts) {
            if let StmtKind::ArenaCreateDynamic { scoped, parent, .. } = &mut s.kind {
                let text = &src[s.span.start as usize..(s.span.start as usize + 8).min(src.len())];
                if only.is_empty() || only.iter().any(|o| text.contains(o)) {
                    *scoped = true;
                    *parent = ArenaTarget::Current;
                }
            }
        }
        let sums = Summaries::of(&bodies, &checked.tcx);
        let main = bodies.into_iter().find(|b| b.name == "main").unwrap();
        let found = check(&main, &checked.tcx, &sums).expect("certified");
        (found, sums, main)
    }

    fn call_block(body: &Body, callee_name: &str) -> BlockId {
        body.blocks
            .iter()
            .enumerate()
            .find(|(_, b)| matches!(&b.term, Some(Terminator { kind: TermKind::Call { callee, .. }, .. }) if callee == callee_name))
            .map(|(i, _)| BlockId(i as u32))
            .unwrap_or_else(|| panic!("no call to `{callee_name}` in `{}`", body.name))
    }

    #[test]
    fn cap_results_reject_returned_closure_capturing_scoped_arg() {
        // Negative A: `Conf` must fire specifically on the `read(f)` block (not merely `wrap(a)`).
        let src = r#"
class Node { id: i32 }
fun read(f: () -> i32): i32 { return f() }
fun wrap(r: ArenaRef<Node>): () -> i32 { return move (r) { -> r?.id ?: 0 } }
fun main(): i32 {
    val a: ArenaRef<Node> = Node(1)
    val f = wrap(a)
    return read(f)
}
"#;
        let (found, sums, main) = check_main_with_only_scoped(src, &["Node(1"]);
        let read_bb = call_block(&main, "read");
        assert_eq!(sums.cap_results.get("wrap"), Some(&BTreeSet::from([RefTarget::Arg(0)])));
        assert!(
            found.iter().any(|f| f.0 == read_bb && f.2.contains("Conf: a Ref that may point into scoped arena") && f.2.contains("passed to a call")),
            "expected Conf on read(f) block {read_bb:?}, got {found:?}"
        );

        // Control: unrelated scoped arena in `main` must not cause `read(f)` to fail.
        let ctl = r#"
class Node { id: i32 }
fun read(f: () -> i32): i32 { return f() }
fun wrap(r: ArenaRef<Node>): () -> i32 { return move (r) { -> r?.id ?: 0 } }
fun main(): i32 {
    val other: ArenaRef<Node> = Node(9)
    val a: ArenaRef<Node> = Node(1)
    val f = wrap(a)
    return read(f)
}
"#;
        let (ctl_found, _, _) = check_main_with_only_scoped(ctl, &["Node(9"]);
        assert!(ctl_found.is_empty(), "unrelated scoped arena must not poison wrap(a): {ctl_found:?}");
    }

    #[test]
    fn field_read_ref_rejects_scoped_and_mutated_fields() {
        // Negative B1: reading a `Ref` from a field whose stored target IS scoped must fail Conf in `id(k)`'s block.
        let scoped_src = r#"
class Node { id: i32 }
class R { r: ArenaRef<Node> }
fun id(a: ArenaRef<Node>): i32 { return 1 }
fun main(): i32 {
    val a: ArenaRef<Node> = Node(8)
    val x = R(a)
    val k = x.r
    return id(k)
}
"#;
        let (found, _, main) = check_main_with_only_scoped(scoped_src, &["Node(8"]);
        let id_bb = call_block(&main, "id");
        assert!(found.iter().any(|f| f.0 == id_bb && f.2.contains("Conf: a Ref that may point into scoped arena") && f.2.contains("passed to a call")), "got {found:?}");

        // Negative B2: scoped only the NEW target `b = Node(1)`: with `mutate(&rw x, b)` expect Conf in `id(k)`'s block;
        // without `mutate`, expect no error.
        let mutated_src = r#"
class Node { id: i32 }
class R { r: ArenaRef<Node> }
fun mutate(x: &rw R, b: ArenaRef<Node>) { x.r = b }
fun id(a: ArenaRef<Node>): i32 { return 1 }
fun main(): i32 {
    val a: ArenaRef<Node> = Node(8)
    val b: ArenaRef<Node> = Node(1)
    var x = R(a)
    mutate(&rw x, b)
    val k = x.r
    return id(k)
}
"#;
        let (found, _, main) = check_main_with_only_scoped(mutated_src, &["Node(1"]);
        let id_bb = call_block(&main, "id");
        assert!(found.iter().any(|f| f.0 == id_bb && f.2.contains("Conf: a Ref that may point into scoped arena") && f.2.contains("passed to a call")), "expected Conf in id(k) block {id_bb:?}, got {found:?}");

        let nomut_src = r#"
class Node { id: i32 }
class R { r: ArenaRef<Node> }
fun id(a: ArenaRef<Node>): i32 { return 1 }
fun main(): i32 {
    val a: ArenaRef<Node> = Node(8)
    val b: ArenaRef<Node> = Node(1)
    var x = R(a)
    val k = x.r
    return id(k)
}
"#;
        let (nomut_found, _, _) = check_main_with_only_scoped(nomut_src, &["Node(1"]);
        assert!(nomut_found.is_empty(), "without mutate, x.r holds only unscoped Node(8): {nomut_found:?}");
    }

    #[test]
    fn pr491_review_regressions_cap_results_copyinto_fobjs_fcaps_joins_and_callclosure() {
        // 1. cap_results fail-closed for callable/holder parameter and field-stored opaque.
        let wrap_holder = r#"
class Node { id: i32 }
class Box { r: ArenaRef<Node> }
class H { cb: () -> i32 }
fun read(f: () -> i32): i32 { return f() }
fun wrap(h: H): () -> i32 { return move (h) { -> h.cb() } }
fun main(): i32 {
    val a: ArenaRef<Node> = Node(8)
    val o = Box(a)
    val g = move (o) { -> o.r?.id ?: 0 }
    val h = H(g)
    val f = wrap(h)
    return read(f)
}
"#;
        let (found, sums, main) = check_main_with_only_scoped(wrap_holder, &["Node(8"]);
        assert!(!sums.cap_results.contains_key("wrap"), "wrap(h: H) must fail closed: {:?}", sums.cap_results);
        let read_bb = call_block(&main, "read");
        assert!(found.iter().any(|f| f.0 == read_bb && f.2.contains("Conf:")), "expected Conf in read(f) block {read_bb:?}, got {found:?}");

        // 2. Opaque Box captured by closure stored in holder passed to rh(h).
        let opaque_arg = r#"
class Node { id: i32 }
class Box { r: ArenaRef<Node> }
class H { cb: () -> i32 }
fun rh(h: H): i32 { return h.cb() }
fun main(): i32 {
    val a: ArenaRef<Node> = Node(8)
    val o = Box(a)
    val g = move (o) { -> o.r?.id ?: 0 }
    val h = H(g)
    return rh(h)
}
"#;
        let (found, _, main) = check_main_with_only_scoped(opaque_arg, &["Node(8"]);
        let rh_bb = call_block(&main, "rh");
        assert!(found.iter().any(|f| f.0 == rh_bb && f.2.contains("Conf:") && f.2.contains("passed to a call")), "opaque arg must fail Conf in rh(h) block {rh_bb:?}, got {found:?}");

        // 3. CopyInto from loop preserves cap_results ({Arg(0)} for mk, absent for grab).
        let copyinto_arg = r#"
class Node { id: i32 }
fun read(f: () -> i32): i32 { return f() }
fun mk(a: ArenaRef<Node>): () -> i32 { return move (a) { -> a?.id ?: 0 } }
fun outer(a: ArenaRef<Node>): () -> i32 {
    var i = 0
    while (true) {
        val f = mk(a)
        if (i == 2) { return f }
        i = i + 1
    }
    return { -> 0 }
}
fun main(): i32 {
    val a: ArenaRef<Node> = Node(8)
    val f = outer(a)
    return read(f)
}
"#;
        let (found, sums, main) = check_main_with_only_scoped(copyinto_arg, &["Node(8"]);
        assert_eq!(sums.cap_results.get("outer"), Some(&BTreeSet::from([RefTarget::Arg(0)])), "outer CopyInto must keep Arg(0)");
        let read_bb = call_block(&main, "read");
        assert!(found.iter().any(|f| f.0 == read_bb && f.2.contains("Conf:")), "got {found:?}");

        let copyinto_opaque = r#"
class Node { id: i32 }
class Box { r: ArenaRef<Node> }
fun read(f: () -> i32): i32 { return f() }
fun grab(o: Box): () -> i32 { return move (o) { -> o.r?.id ?: 0 } }
fun outer(o: Box): () -> i32 {
    var i = 0
    while (true) {
        val f = grab(o)
        if (i == 2) { return f }
        i = i + 1
    }
    return { -> 0 }
}
fun main(): i32 {
    val a: ArenaRef<Node> = Node(8)
    val o = Box(a)
    val f = outer(o)
    return read(f)
}
"#;
        let (found, sums, main) = check_main_with_only_scoped(copyinto_opaque, &["Node(8"]);
        assert!(!sums.cap_results.contains_key("outer"), "outer with opaque grab must fail closed: {:?}", sums.cap_results);
        let read_bb = call_block(&main, "read");
        assert!(found.iter().any(|f| f.0 == read_bb && f.2.contains("Conf:")), "got {found:?}");

        // 4. CallClosure storing `g` into `h.cb` must be rejected at `read(h.cb)`, `rh(move h)`, and alias `read(h2.cb)`.
        let cc_read = r#"
class Node { id: i32 }
class H { cb: () -> i32 }
fun read(f: () -> i32): i32 { return f() }
fun main(): i32 {
    val k: ArenaRef<Node> = Node(8)
    val g: () -> i32 = move (k) { -> k?.id ?: 0 }
    var h = H({ -> 1 })
    val put = { -> h.cb = move g }
    put()
    return read(h.cb)
}
"#;
        let (found, _, main) = check_main_with_only_scoped(cc_read, &["Node(8"]);
        let read_bb = call_block(&main, "read");
        assert!(found.iter().any(|f| f.0 == read_bb && f.2.contains("Conf:")), "CallClosure store must fail read(h.cb): {found:?}");

        let cc_whole = r#"
class Node { id: i32 }
class H { cb: () -> i32 }
fun rh(h: H): i32 { return 1 }
fun main(): i32 {
    val k: ArenaRef<Node> = Node(8)
    val g: () -> i32 = move (k) { -> k?.id ?: 0 }
    var h = H({ -> 1 })
    val put = { -> h.cb = move g }
    put()
    return rh(move h)
}
"#;
        let (found, _, main) = check_main_with_only_scoped(cc_whole, &["Node(8"]);
        let rh_bb = call_block(&main, "rh");
        assert!(found.iter().any(|f| f.0 == rh_bb && f.2.contains("Conf:")), "CallClosure store must fail rh(move h): {found:?}");

        let cc_alias = r#"
class Node { id: i32 }
class H { cb: () -> i32 }
fun read(f: () -> i32): i32 { return f() }
fun main(): i32 {
    val k: ArenaRef<Node> = Node(8)
    val g: () -> i32 = move (k) { -> k?.id ?: 0 }
    val h = H({ -> 1 })
    val h2 = h
    val put = move (h, g) { -> h.cb = g }
    put()
    return read(h2.cb)
}
"#;
        let (found, _, main) = check_main_with_only_scoped(cc_alias, &["Node(8"]);
        let read_bb = call_block(&main, "read");
        assert!(found.iter().any(|f| f.0 == read_bb && f.2.contains("Conf:")), "CallClosure move+alias store must fail read(h2.cb): {found:?}");

        // 5. Nested field invalidation: terminal field (`cp`), `fobjs` (`swap`), whole holder (`swap`), projected source (`o.h = src.h`).
        let a1_nested = r#"
class Node { id: i32 }
class H { cb: () -> i32 }
class OH { h: H }
fun read(f: () -> i32): i32 { return f() }
fun cp(a: &rw H, b: &H) { a.cb = b.cb }
fun main(): i32 {
    val k: ArenaRef<Node> = Node(8)
    val g: () -> i32 = move (k) { -> k?.id ?: 0 }
    val bad = H(g)
    var h = H({ -> 1 })
    val o = OH(h)
    cp(&rw h, &bad)
    return read(o.h.cb)
}
"#;
        let (found, _, main) = check_main_with_only_scoped(a1_nested, &["Node(8"]);
        let read_bb = call_block(&main, "read");
        assert!(found.iter().any(|f| f.0 == read_bb && f.2.contains("Conf:")), "nested o.h.cb after cp must fail in read: {found:?}");

        let c2_swap = r#"
class Node { id: i32 }
class Box { r: ArenaRef<Node> }
class O { b: Box }
fun id(a: ArenaRef<Node>): i32 { return 1 }
fun swap(o: &rw O, n: Box) { o.b = move n }
fun main(): i32 {
    val a: ArenaRef<Node> = Node(8)
    val b: ArenaRef<Node> = Node(1)
    val r1 = Box(a)
    val r2 = Box(b)
    var o = O(r1)
    swap(&rw o, move r2)
    val x = o.b
    val k = x.r
    return id(k)
}
"#;
        let (found, _, main) = check_main_with_only_scoped(c2_swap, &["Node(1"]);
        let id_bb = call_block(&main, "id");
        assert!(found.iter().any(|f| f.0 == id_bb && f.2.contains("Conf:")), "swap must poison fobjs so id(k) fails: {found:?}");

        let c4_swap = r#"
class Node { id: i32 }
class H { cb: () -> i32 }
class OH { h: H }
fun ro(o: OH): i32 { return 1 }
fun swap(o: &rw OH, n: H) { o.h = move n }
fun main(): i32 {
    val k: ArenaRef<Node> = Node(8)
    val g: () -> i32 = move (k) { -> k?.id ?: 0 }
    val clean = H({ -> 1 })
    val bad = H(g)
    var o = OH(clean)
    swap(&rw o, move bad)
    return ro(move o)
}
"#;
        let (found, _, main) = check_main_with_only_scoped(c4_swap, &["Node(8"]);
        let ro_bb = call_block(&main, "ro");
        assert!(found.iter().any(|f| f.0 == ro_bb && f.2.contains("Conf:")), "swap must fail ro(move o): {found:?}");

        let c5_proj = r#"
class Node { id: i32 }
class H { cb: () -> i32 }
class OH { h: H }
fun ro(o: OH): i32 { return 1 }
fun main(): i32 {
    val k: ArenaRef<Node> = Node(8)
    val g: () -> i32 = move (k) { -> k?.id ?: 0 }
    val clean = H({ -> 1 })
    val bad = H(g)
    val src = OH(bad)
    var o = OH(clean)
    o.h = src.h
    return ro(move o)
}
"#;
        let (found, _, main) = check_main_with_only_scoped(c5_proj, &["Node(8"]);
        let ro_bb = call_block(&main, "ro");
        assert!(found.iter().any(|f| f.0 == ro_bb && f.2.contains("Conf:")), "projected source o.h = src.h must fail ro(move o): {found:?}");

        // 6. Join of known site with UNTRACKED must keep known site's fcaps.
        let c6_join = r#"
class Node { id: i32 }
class H { cb: () -> i32 }
fun id(a: ArenaRef<Node>): i32 { return 1 }
fun rh(h: H): i32 { return 1 }
fun mkh(): H { return H({ -> 1 }) }
fun main(): i32 {
    val k: ArenaRef<Node> = Node(8)
    val g: () -> i32 = move (k) { -> k?.id ?: 0 }
    var h = H(g)
    if (id(None) == 2) { h = mkh() }
    return rh(move h)
}
"#;
        let (found, _, main) = check_main_with_only_scoped(c6_join, &["Node(8"]);
        let rh_bb = call_block(&main, "rh");
        assert!(found.iter().any(|f| f.0 == rh_bb && f.2.contains("Conf:")), "join with UNTRACKED must keep known fcaps: {found:?}");

        // 7. Projected holder `rh(o.h)` must match `val z = o.h; rh(z)`.
        let c8_proj = r#"
class Node { id: i32 }
class H { cb: () -> i32 }
class OH { h: H }
fun rh(h: H): i32 { return 1 }
fun main(): i32 {
    val k: ArenaRef<Node> = Node(8)
    val g: () -> i32 = move (k) { -> k?.id ?: 0 }
    val h = H(g)
    val o = OH(h)
    return rh(o.h)
}
"#;
        let (found, _, main) = check_main_with_only_scoped(c8_proj, &["Node(8"]);
        let rh_bb = call_block(&main, "rh");
        assert!(found.iter().any(|f| f.0 == rh_bb && f.2.contains("Conf:")), "projected holder rh(o.h) must fail Conf: {found:?}");

        // 8. `closure_targets` must survive `kill_with` on closure assignment, so calling a closure capturing only `h`
        // does not poison `frefs` of an unrelated `Box` object.
        let ct_survives = r#"
class Node { id: i32 }
class Box { r: ArenaRef<Node> }
class H { cb: () -> i32 }
fun id(a: ArenaRef<Node>): i32 { return 1 }
fun main(): i32 {
    val a: ArenaRef<Node> = Node(1)
    val other: ArenaRef<Node> = Node(2)
    val b = Box(a)
    var h = H({ -> 1 })
    val put = move (h) { -> h.cb() }
    put()
    val k = b.r
    return id(k)
}
"#;
        let (found, _, main) = check_main_with_only_scoped(ct_survives, &["Node(2"]);
        let id_bb = call_block(&main, "id");
        assert!(!found.iter().any(|f| f.0 == id_bb && f.2.contains("Conf:")), "targeted closure call must not poison unrelated Box.r: {found:?}");

        // 9. Aliasing a callable parameter (`val g = f`) must preserve param-only opacity: `read(g)` must not
        // report `Conf` against a local scoped arena, while `return g` must still omit `cap_results`.
        let param_alias = r#"
class Node { id: i32 }
class H { cb: () -> i32 }
fun read(f: () -> i32): i32 { return f() }
fun pass_alias(f: () -> i32): i32 {
    val local_scoped: ArenaRef<Node> = Node(1)
    val g = f
    return read(g)
}
fun ret_alias(h: H): () -> i32 {
    return move (h) { -> h.cb() }
}
fun main(): i32 {
    return pass_alias({ -> 1 })
}
"#;
        let mut checked = crate::frontend::check(param_alias);
        assert!(checked.is_ok(), "{:?}", checked.diagnostics);
        let (hir, report) = (checked.hir.take().unwrap(), checked.report.take().unwrap());
        let mono = crate::mono::monomorphize_unchecked(&hir, &mut checked.tcx, &report).unwrap();
        let mut bodies = crate::mir::build::build_program(&mono, &checked.tcx).unwrap();
        let mut forced = false;
        for b in &mut bodies {
            if b.name == "pass_alias" {
                for s in b.blocks.iter_mut().flat_map(|bl| &mut bl.stmts) {
                    if let StmtKind::ArenaCreateDynamic { scoped, parent, .. } = &mut s.kind {
                        *scoped = true;
                        *parent = ArenaTarget::Current;
                        forced = true;
                    }
                }
            }
        }
        assert!(forced, "pass_alias must allocate a dynamic arena");
        let sums = Summaries::of(&bodies, &checked.tcx);
        assert!(!sums.cap_results.contains_key("ret_alias"), "ret_alias must remain opaque in cap_results: {:?}", sums.cap_results);
        let pa = bodies.iter().find(|b| b.name == "pass_alias").unwrap();
        let found = check(pa, &checked.tcx, &sums).expect("certified");
        let read_bb = call_block(pa, "read");
        assert!(!found.iter().any(|f| f.0 == read_bb && f.2.contains("Conf:")), "pass_alias read(g) must not treat param alias as locally scoped: {found:?}");
    }

    #[test]
    fn pr491_r2_review_regressions() {
        // 1. `cap_results` must fail closed for param projection (`h.cb`) and call-returned holders (`mkh().cb`, `idh(h).cb`).
        let po1 = r#"
class Node { id: i32 }
class H { cb: () -> i32 }
fun read(f: () -> i32): i32 { return f() }
fun mkh(): H { return H({ -> 1 }) }
fun idh(h: H): H { return h }
fun get(h: H): () -> i32 { return h.cb }
fun getv(h: H): () -> i32 { val z = h.cb
 return z }
fun getcall(): () -> i32 { val z = mkh()
 return z.cb }
fun getid(h: H): () -> i32 { val z = idh(h)
 return z.cb }
fun main(): i32 {
    val k: ArenaRef<Node> = Node(8)
    val g: () -> i32 = move (k) { -> k?.id ?: 0 }
    val h = H(g)
    val f = get(h)
    return read(f)
}
"#;
        let (found, sums, main) = check_main_with_only_scoped(po1, &["Node(8"]);
        for name in ["get", "getv", "getcall", "getid"] {
            assert!(!sums.cap_results.contains_key(name), "{name} must omit cap_results: {:?}", sums.cap_results);
        }
        let read_bb = call_block(&main, "read");
        assert!(found.iter().any(|f| f.0 == read_bb && f.2.contains("Conf:")), "read(get(h)) must fail Conf: {found:?}");

        // 2. Unrelated scoped arena with `mkbox(a)` must NOT cause a false `Conf` on `rh(h)`.
        let opq_unrelated = r#"
class Node { id: i32 }
class Box { r: ArenaRef<Node> }
class H { cb: () -> i32 }
fun rh(h: H): i32 { return h.cb() }
fun mkbox(r: ArenaRef<Node>): Box { return Box(r) }
fun main(): i32 {
    val a: ArenaRef<Node> = Node(8)
    val z: ArenaRef<Node> = Node(5)
    val o = mkbox(a)
    val g = move (o) { -> o.r?.id ?: 0 }
    val h = H(g)
    return rh(h)
}
"#;
        let (found, _, main) = check_main_with_only_scoped(opq_unrelated, &["Node(5"]);
        let rh_bb = call_block(&main, "rh");
        assert!(!found.iter().any(|f| f.0 == rh_bb && f.2.contains("Conf:")), "unrelated scoped arena must not fail rh(h): {found:?}");

        // 3. `escaped_sites` must include children attached after the root escaped (even without re-passing the root).
        let esroot_after = r#"
class Node { id: i32 }
class Box { r: ArenaRef<Node> }
class O { b: Box }
fun id(a: ArenaRef<Node>): i32 { return a?.id ?: 0 }
fun main(): i32 {
    val a: ArenaRef<Node> = Node(8)
    val b: ArenaRef<Node> = Node(1)
    val x = Box(a)
    val src = O(x)
    val o = O(Box(None))
    val oa = o
    val w = move (o, b) { -> o.b.r = b
        0 }
    val put = move (w) { -> w() }
    oa.b = src.b
    val n = put()
    return id(x.r)
}
"#;
        let (found, _, main) = check_main_with_only_scoped(esroot_after, &["Node(1"]);
        let id_bb = call_block(&main, "id");
        assert!(found.iter().any(|f| f.0 == id_bb && f.2.contains("Conf:")), "esroot_after must fail Conf on id(x.r): {found:?}");

        // 4. `CallClosure` writing into nested holder `o.h.cb` must poison `o.h.cb` at `read`.
        let nest_fcaps = r#"
class Node { id: i32 }
class H { cb: () -> i32 }
class OH { h: H }
fun read(f: () -> i32): i32 { return f() }
fun main(): i32 {
    val k: ArenaRef<Node> = Node(8)
    val g: () -> i32 = move (k) { -> k?.id ?: 0 }
    val h = H({ -> 1 })
    val o = OH(h)
    val put = { -> o.h.cb = move g }
    put()
    return read(o.h.cb)
}
"#;
        let (found, _, main) = check_main_with_only_scoped(nest_fcaps, &["Node(8"]);
        let read_bb = call_block(&main, "read");
        assert!(found.iter().any(|f| f.0 == read_bb && f.2.contains("Conf:")), "nest_fcaps_place must fail Conf on read: {found:?}");

        // 5. `CallClosure` writing through a `&rw H` parameter alongside another captured holder `y`.
        let param_known = r#"
class Node { id: i32 }
class H { cb: () -> i32 }
fun read(f: () -> i32): i32 { return f() }
fun main(): i32 {
    val k: ArenaRef<Node> = Node(8)
    val g: () -> i32 = move (k) { -> k?.id ?: 0 }
    var h = H({ -> 1 })
    val y = H({ -> 2 })
    val put: FnMut(&rw H) -> i32 = move (g, y) { x -> x.cb = g
        y.cb() }
    val n = put(&rw h)
    return read(h.cb)
}
"#;
        let (found, _, main) = check_main_with_only_scoped(param_known, &["Node(8"]);
        let read_bb = call_block(&main, "read");
        assert!(found.iter().any(|f| f.0 == read_bb && f.2.contains("Conf:")), "param_known_rw must fail Conf on read: {found:?}");

        // 6. Untracked holder `h = mkh()` written by closure must fail `Conf` at `read(h.cb)`.
        let ut_only = r#"
class Node { id: i32 }
class H { cb: () -> i32 }
fun read(f: () -> i32): i32 { return f() }
fun mkh(): H { return H({ -> 1 }) }
fun main(): i32 {
    val k: ArenaRef<Node> = Node(8)
    val g: () -> i32 = move (k) { -> k?.id ?: 0 }
    var h = mkh()
    val put = { -> h.cb = move g }
    put()
    return read(h.cb)
}
"#;
        let (found, _, main) = check_main_with_only_scoped(ut_only, &["Node(8"]);
        let read_bb = call_block(&main, "read");
        assert!(found.iter().any(|f| f.0 == read_bb && f.2.contains("Conf:")), "ut_only must fail Conf on read: {found:?}");

        // 7. Mixed base object store (`o2 = o1 | mko(); o2.b = src.b`) must fail `Conf` on alias read `keep.b.r`.
        let fo_mixed = r#"
class Node { id: i32 }
class Box { r: ArenaRef<Node> }
class O { b: Box }
fun id(a: ArenaRef<Node>): i32 { return a?.id ?: 0 }
fun one(a: ArenaRef<Node>): i32 { return 1 }
fun mko(): O { return O(Box(None)) }
fun main(): i32 {
    val a: ArenaRef<Node> = Node(8)
    val b: ArenaRef<Node> = Node(1)
    val r1 = Box(a)
    val r2 = Box(b)
    val src = O(r2)
    val o1 = O(r1)
    val keep = o1
    var o2 = move o1
    if (one(None) == 2) { o2 = mko() }
    o2.b = src.b
    val x = keep.b
    return id(x.r)
}
"#;
        let (found, _, main) = check_main_with_only_scoped(fo_mixed, &["Node(1"]);
        let id_bb = call_block(&main, "id");
        assert!(found.iter().any(|f| f.0 == id_bb && f.2.contains("Conf:")), "fo_mixed_base must fail Conf on id: {found:?}");

        // 8. Incomplete `closure_targets` join must still fail `Conf` on `read(h2.cb)`.
        let ct_join = r#"
class Node { id: i32 }
class H { cb: () -> i32 }
fun one(a: ArenaRef<Node>): i32 { return 1 }
fun read(f: () -> i32): i32 { return f() }
fun main(): i32 {
    val k: ArenaRef<Node> = Node(8)
    val g: () -> i32 = move (k) { -> k?.id ?: 0 }
    val h = H({ -> 1 })
    val h2 = h
    val y = H({ -> 2 })
    val w = move (h, g) { -> h.cb = g
        0 }
    var put: FnMut() -> i32 = move (y) { -> y.cb() }
    if (one(None) == 1) { put = move (w) { -> w() } }
    val n = put()
    return read(h2.cb)
}
"#;
        let (found, _, main) = check_main_with_only_scoped(ct_join, &["Node(8"]);
        let read_bb = call_block(&main, "read");
        assert!(found.iter().any(|f| f.0 == read_bb && f.2.contains("Conf:")), "ct_join_known_unknown must fail Conf on read: {found:?}");

        // 9. Returning a closure wrapping a loop-local holder/closure env is cleanly rejected by `escape.rs`
        // before MIR verification (no LLVM ICE and no `--emit-mir` panic).
        let loop_env = r#"
class Node { id: i32 }
class H { cb: () -> i32 }
fun wrap(h: H): () -> i32 { return move (h) { -> h.cb() } }
fun mk(): () -> i32 {
    var i = 0
    while (true) {
        val a: ArenaRef<Node> = Node(8)
        val g = move (a) { -> a?.id ?: 0 }
        val h = H(g)
        if (i == 2) { return wrap(h) }
        i = i + 1
    }
    return { -> 0 }
}
fun main(): i32 { return 0 }
"#;
        let checked = crate::frontend::check(loop_env);
        assert!(!checked.is_ok(), "sk_loop_ref must be rejected by frontend escape check");
        assert!(
            checked.diagnostics.iter().any(|d| d.message.contains("inner region")),
            "expected ownership diagnostic for loop-local env return, got {:?}",
            checked.diagnostics
        );
    }

    #[test]
    fn pr491_hardening_lattice_laws_and_matrix() {
        // --- 1. Abstract lattice laws for `(closure_targets, closure_targets_incomplete)` ---
        let mk_ct = |l: Local, val: Option<(BTreeSet<u32>, bool)>| {
            let mut s = S::default();
            if let Some((sites, inc)) = val {
                s.closure_targets.insert(l, sites);
                if inc {
                    s.closure_targets_incomplete.insert(l);
                }
            }
            s
        };
        let ct_eq = |a: &S, b: &S| {
            a.closure_targets == b.closure_targets
                && a.closure_targets_incomplete == b.closure_targets_incomplete
        };
        let l = Local(1);
        let states = [
            mk_ct(l, None),                                     // Unknown
            mk_ct(l, Some((BTreeSet::new(), false))),           // Known empty {}
            mk_ct(l, Some((BTreeSet::from([1]), false))),       // Known {1}
            mk_ct(l, Some((BTreeSet::from([2]), false))),       // Known {2}
            mk_ct(l, Some((BTreeSet::from([1]), true))),        // Incomplete {1}
            mk_ct(l, Some((BTreeSet::from([1, 2]), true))),     // Incomplete {1, 2}
        ];
        // Idempotence: x ⊔ x = x
        for x in &states {
            assert!(ct_eq(&join(x, x), x), "idempotence failed");
        }
        // Commutativity: x ⊔ y = y ⊔ x
        for x in &states {
            for y in &states {
                assert!(ct_eq(&join(x, y), &join(y, x)), "commutativity failed");
            }
        }
        // Associativity: (x ⊔ y) ⊔ z = x ⊔ (y ⊔ z)
        for x in &states {
            for y in &states {
                for z in &states {
                    let lhs = join(&join(x, y), z);
                    let rhs = join(x, &join(y, z));
                    assert!(ct_eq(&lhs, &rhs), "associativity failed");
                }
            }
        }
        // Specific semantic checks:
        // Join of proven empty {} and Known {1} stays COMPLETE {1}.
        let emp_one = join(&states[1], &states[2]);
        assert_eq!(emp_one.closure_targets.get(&l), Some(&BTreeSet::from([1])));
        assert!(!emp_one.closure_targets_incomplete.contains(&l));
        // Join of Unknown and Known {1} becomes Incomplete {1} in both orders.
        for j in [join(&states[0], &states[2]), join(&states[2], &states[0])] {
            assert_eq!(j.closure_targets.get(&l), Some(&BTreeSet::from([1])));
            assert!(j.closure_targets_incomplete.contains(&l));
        }

        // --- 2. Join of `caps_param_opaque` with local `caps_opaque` keeps both (local wins in `leaves_body`) ---
        let mut p_only = S::default();
        p_only.caps_param_opaque.insert(l);
        let mut l_only = S::default();
        l_only.caps_opaque.insert(l);
        let mixed = join(&p_only, &l_only);
        assert!(mixed.caps_opaque.contains(&l) && mixed.caps_param_opaque.contains(&l));

        // --- 3. `escaped_sites` re-closure across `join` with multi-level chain and cycle ---
        let mut br_a = S::default();
        br_a.escaped_sites.insert(1);
        let mut br_b = S::default();
        br_b.fobjs.insert((1, 0), BTreeSet::from([2]));
        br_b.fobjs.insert((2, 0), BTreeSet::from([3]));
        br_b.fobjs.insert((3, 0), BTreeSet::from([1])); // cycle!
        let joined = join(&br_a, &br_b);
        assert_eq!(joined.escaped_sites, BTreeSet::from([1, 2, 3]));

        // --- 4. A.2: Closure mutating nested object `o.b = move r2` invalidates `fobjs` ---
        let fo_clos = r#"
class Node { id: i32 }
class Box { r: ArenaRef<Node> }
class O { b: Box }
fun id(a: ArenaRef<Node>): i32 { return a?.id ?: 0 }
fun main(): i32 {
    val a: ArenaRef<Node> = Node(8)
    val b: ArenaRef<Node> = Node(1)
    val r1 = Box(a)
    val r2 = Box(b)
    var o = O(r1)
    val put = { -> o.b = move r2 }
    put()
    val x = o.b
    return id(x.r)
}
"#;
        let (found, _, main) = check_main_with_only_scoped(fo_clos, &["Node(1"]);
        let id_bb = call_block(&main, "id");
        assert!(found.iter().any(|f| f.0 == id_bb && f.2.contains("Conf:")), "fo_clos must fail Conf on id: {found:?}");

        // --- 5. A.4: Already-escaped independent `Box` stays clean after targeted `put()` touching only `h` ---
        let ct_prec_escaped = r#"
class Node { id: i32 }
class Box { r: ArenaRef<Node> }
class H { cb: () -> i32 }
fun peek(b: &Box): i32 { return 1 }
fun id(a: ArenaRef<Node>): i32 { return 1 }
fun main(): i32 {
    val a: ArenaRef<Node> = Node(1)
    val other: ArenaRef<Node> = Node(2)
    val b = Box(a)
    peek(&b)
    var h = H({ -> 1 })
    val put = move (h) { -> h.cb() }
    put()
    val k = b.r
    return id(k)
}
"#;
        let (found, _, main) = check_main_with_only_scoped(ct_prec_escaped, &["Node(2"]);
        let id_bb = call_block(&main, "id");
        assert!(!found.iter().any(|f| f.0 == id_bb && f.2.contains("Conf:")), "escaped unrelated Box must stay clean after targeted CallClosure: {found:?}");

        // --- 6. C.13/C.14/C.15: Param holder stored in nested object and read back alongside unrelated scoped arena ---
        let param_field_unrelated = r#"
class Node { id: i32 }
class H { cb: () -> i32 }
class OH { h: H }
fun read(f: () -> i32): i32 { return f() }
fun rh(h: H): i32 { return h.cb() }
fun go(h: H): i32 {
    val local_scoped: ArenaRef<Node> = Node(9)
    val o = OH(h)
    return read(h.cb) + rh(o.h) + (local_scoped?.id ?: 0)
}
fun main(): i32 { return go(H({ -> 1 })) }
"#;
        let mut checked = crate::frontend::check(param_field_unrelated);
        assert!(checked.is_ok(), "{:?}", checked.diagnostics);
        let (hir, report) = (checked.hir.take().unwrap(), checked.report.take().unwrap());
        let mono = crate::mono::monomorphize_unchecked(&hir, &mut checked.tcx, &report).unwrap();
        let mut bodies = crate::mir::build::build_program(&mono, &checked.tcx).unwrap();
        let mut forced = false;
        for b in &mut bodies {
            if b.name == "go" {
                for s in b.blocks.iter_mut().flat_map(|bl| &mut bl.stmts) {
                    if let StmtKind::ArenaCreateDynamic { scoped, parent, .. } = &mut s.kind {
                        *scoped = true;
                        *parent = ArenaTarget::Current;
                        forced = true;
                    }
                }
            }
        }
        assert!(forced);
        let sums = Summaries::of(&bodies, &checked.tcx);
        let go = bodies.iter().find(|b| b.name == "go").unwrap();
        let found = check(go, &checked.tcx, &sums).expect("certified");
        assert!(found.iter().all(|f| !f.2.contains("Conf:")), "param callable in field/nested object must not trigger Conf: {found:?}");

        // --- 7. B.11/B.12: Loop back-edge propagation of `closure_targets` + `fcaps` ---
        let loop_ct = r#"
class Node { id: i32 }
class H { cb: () -> i32 }
fun read(f: () -> i32): i32 { return f() }
fun main(): i32 {
    val k: ArenaRef<Node> = Node(8)
    var h = H({ -> 1 })
    val put = { ->
        val k2 = k
        h.cb = move (k2) { -> k2?.id ?: 0 }
    }
    var i = 0
    while (i < 2) {
        put()
        i = i + 1
    }
    return read(h.cb)
}
"#;
                // #589: through a local of the writing body the environment stays in that body's region and dies with the call.
        let through_local = loop_ct.replace("h.cb = move (k2) { -> k2?.id ?: 0 }", "val g: () -> i32 = move (k2) { -> k2?.id ?: 0 }\n        h.cb = move g");
        let refused = crate::frontend::check(&through_local);
        assert!(refused.diagnostics.iter().any(|d| d.message.contains("`g` is freed before the value that stores it")), "{:?}", refused.diagnostics);
        let (found, _, main) = check_main_with_only_scoped(loop_ct, &["Node(8"]);
        let read_bb = call_block(&main, "read");
        assert!(found.iter().any(|f| f.0 == read_bb && f.2.contains("Conf:")), "loop back-edge CallClosure must fail Conf on read: {found:?}");

        // --- 8. D.20: Multi-level transitive escape (o -> m -> x) without re-passing root ---
        let multi_escape = r#"
class Node { id: i32 }
class Box { r: ArenaRef<Node> }
class Mid { b: Box }
class Top { m: Mid }
fun id(a: ArenaRef<Node>): i32 { return a?.id ?: 0 }
fun main(): i32 {
    val a: ArenaRef<Node> = Node(8)
    val b: ArenaRef<Node> = Node(1)
    val x = Box(a)
    val m = Mid(x)
    val src = Top(m)
    val t = Top(Mid(Box(None)))
    val ta = t
    val w = move (t, b) { -> t.m.b.r = b
        0 }
    val put = move (w) { -> w() }
    ta.m = src.m
    val n = put()
    return id(x.r)
}
"#;
        let (found, _, main) = check_main_with_only_scoped(multi_escape, &["Node(1"]);
        let id_bb = call_block(&main, "id");
        assert!(found.iter().any(|f| f.0 == id_bb && f.2.contains("Conf:")), "multi-level transitive escape must fail Conf on id: {found:?}");

        // --- 9. E.24: Exact D2 (closure passed alongside a separate `ArenaRef` argument) ---
        let d2_exact = r#"
class Node { id: i32 }
fun take(f: () -> i32, r: ArenaRef<Node>): i32 { return f() + (r?.id ?: 0) }
fun main(): i32 {
    val a: ArenaRef<Node> = Node(7)
    val b: ArenaRef<Node> = Node(8)
    val g: () -> i32 = move (a) { -> a?.id ?: 0 }
    return take(g, b)
}
"#;
        let (found, _, main) = check_main_with_only_scoped(d2_exact, &["Node(7"]);
        let take_bb = call_block(&main, "take");
        assert!(found.iter().any(|f| f.0 == take_bb && f.2.contains("Conf:")), "exact D2 must fail Conf on take for captured a: {found:?}");

        // --- 10. Read-only closure capturing `Box` preserves `frefs` even with an unrelated scoped arena ---
        let readonly_clos = r#"
class Node { id: i32 }
class Box { r: ArenaRef<Node> }
fun id(a: ArenaRef<Node>): i32 { return a?.id ?: 0 }
fun main(): i32 {
    val a: ArenaRef<Node> = Node(8)
    val other: ArenaRef<Node> = Node(5)
    val b = Box(a)
    val b2 = b
    val read_box = move (b) { -> b.r?.id ?: 0 }
    val n = read_box()
    return id(b2.r) + n + (other?.id ?: 0)
}
"#;
        let (found, _, main) = check_main_with_only_scoped(readonly_clos, &["Node(5"]);
        let id_bb = call_block(&main, "id");
        assert!(!found.iter().any(|f| f.0 == id_bb && f.2.contains("Conf:")), "read-only closure must preserve Box.r frefs: {found:?}");

        // --- 11. P2 (`fobjs_poison` precision): param field write must NOT poison fresh or unescaped independent OH ---
        let param_write_fresh = r#"
class Node { id: i32 }
class H { cb: () -> i32 }
class OH { h: H }
fun read(f: () -> i32): i32 { return f() }
fun go(p: OH): i32 {
    val n: ArenaRef<Node> = Node(9)
    val before = OH(H({ -> 3 }))
    p.h = H({ -> 1 })
    val fresh = OH(H({ -> 2 }))
    return read(before.h.cb) + read(fresh.h.cb) + (n?.id ?: 0)
}
fun main(): i32 { return go(OH(H({ -> 0 }))) }
"#;
        let mut checked = crate::frontend::check(param_write_fresh);
        assert!(checked.is_ok(), "{:?}", checked.diagnostics);
        let (hir, report) = (checked.hir.take().unwrap(), checked.report.take().unwrap());
        let mono = crate::mono::monomorphize_unchecked(&hir, &mut checked.tcx, &report).unwrap();
        let mut bodies = crate::mir::build::build_program(&mono, &checked.tcx).unwrap();
        let mut forced = false;
        for b in &mut bodies {
            if b.name == "go" {
                for s in b.blocks.iter_mut().flat_map(|bl| &mut bl.stmts) {
                    if let StmtKind::ArenaCreateDynamic { scoped, parent, .. } = &mut s.kind {
                        *scoped = true;
                        *parent = ArenaTarget::Current;
                        forced = true;
                    }
                }
            }
        }
        assert!(forced);
        let sums = Summaries::of(&bodies, &checked.tcx);
        let go = bodies.iter().find(|b| b.name == "go").unwrap();
        let found = check(go, &checked.tcx, &sums).expect("certified");
        assert!(found.iter().all(|f| !f.2.contains("Conf:")), "param write must not poison unescaped independent OH: {found:?}");

        // --- 12. P2 (`fobjs_poison` soundness): escaped OH written via param MUST still fail `Conf` ---
        let param_write_escaped = r#"
class Node { id: i32 }
class H { cb: () -> i32 }
class OH { h: H }
fun peek(o: &OH): i32 { return 1 }
fun read(f: () -> i32): i32 { return f() }
fun go(p: OH): i32 {
    val k: ArenaRef<Node> = Node(9)
    val g: () -> i32 = move (k) { -> k?.id ?: 0 }
    val o = OH(H({ -> 3 }))
    peek(&o)
    p.h = H({ -> 1 })
    return read(o.h.cb)
}
fun main(): i32 { return go(OH(H({ -> 0 }))) }
"#;
        let mut checked = crate::frontend::check(param_write_escaped);
        assert!(checked.is_ok(), "{:?}", checked.diagnostics);
        let (hir, report) = (checked.hir.take().unwrap(), checked.report.take().unwrap());
        let mono = crate::mono::monomorphize_unchecked(&hir, &mut checked.tcx, &report).unwrap();
        let mut bodies = crate::mir::build::build_program(&mono, &checked.tcx).unwrap();
        for b in &mut bodies {
            if b.name == "go" {
                for s in b.blocks.iter_mut().flat_map(|bl| &mut bl.stmts) {
                    if let StmtKind::ArenaCreateDynamic { scoped, parent, .. } = &mut s.kind {
                        *scoped = true;
                        *parent = ArenaTarget::Current;
                    }
                }
            }
        }
        let sums = Summaries::of(&bodies, &checked.tcx);
        let go = bodies.iter().find(|b| b.name == "go").unwrap();
        let found = check(go, &checked.tcx, &sums).expect("certified");
        let read_bb = call_block(go, "read");
        assert!(found.iter().any(|f| f.0 == read_bb && f.2.contains("Conf:")), "escaped OH after param write must fail Conf on read: {found:?}");
    }

}
