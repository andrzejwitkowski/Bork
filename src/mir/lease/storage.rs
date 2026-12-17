//! Buffer-storage facts of the lease pass (#434, RFC 0008 A5): one canonical representation of what storage each buffer
//! local may name, and every transition on it. Replaces four parallel maps (`buf_id`, `may_buf`, `unk`, `deadl`), whose
//! combination kept producing the same defect: a recorded key standing for only some of a local's possible storages.
//!
//! # Domain
//!
//! A buffer local names a **set of possible storages** (`Fact::alts`, never empty) and may be **possibly consumed**
//! (`Fact::consumed`). A storage alternative is one of:
//!
//! - `Known(k)`: the storage of the *newest* instance of the allocation `k` (a `BufAlloc`/`BufGrow`/`SegGrow`/owned call
//!   site), or the storage of the field `k = Field { .. }` once it was published into it (#440 case 4: a field key carries
//!   the conservative alias class `(declaring monomorphized class, terminal field index)` and the exact place `(base, path,
//!   nested)`; only the alias class decides storage relations).
//! - `Earlier(s)`: a storage of an *older* instance of the site `s`, whose key a newer allocation took (a loop re-executes
//!   the site while a name still holds the previous iteration's buffer).
//! - `Empty(s)`: the empty buffer made at the site `s` (`bufEmpty`): no storage at all.
//! - `Entry(i)`: the storage a buffer parameter named at entry; it predates every allocation of the body.
//! - `Unrecorded`: a storage with no recorded identity. **Never evidence of anything**: it is not an allocation, it is not
//!   fresh, it is not unpublished.
//!
//! A local with no entry is `{Unrecorded}`, not consumed. That is the default of the lattice, so a path on which a local was
//! never assigned contributes `Unrecorded` at a join and "missing" can never become "known".
//!
//! # Order and join
//!
//! `Fact` is ordered by `alts` inclusion and `consumed` implication; the join is the union of alternatives and the `or` of
//! `consumed`. The state is the pointwise join over locals (an absent local read as the default), plus three per-storage
//! sets joined by union: `dead` (storage consumed), `published` (storage written into a field) and `born` (a key some
//! allocation really made). The lattice is finite (keys come from statements of the body), so no widening is needed: every
//! transfer below only ever *adds* alternatives or *replaces* a local's whole fact by one derived from the facts it reads.
//!
//! # May-alias
//!
//! Two alternatives *may name the same storage* unless one of these proves otherwise:
//!
//! - an `Empty` has no storage: it aliases only the same `Empty(s)` (a copy);
//! - `Known(Site)` and `Earlier(Site)` are made by distinct allocations whenever they differ, and the newest instance is
//!   never an older one: `Known(Site(a))` vs `Known(Site(b))`, `Earlier(a)` vs `Earlier(b)` alias only for `a == b` (two
//!   older instances of one site may be one), `Known(Site)` vs `Earlier(_)` never alias;
//! - `Known(Field)` aliases another `Known(Field)` exactly for one alias class (no alias analysis between fields of one
//!   class: bases and access paths never prove disjointness; another class or index is another storage), and never a
//!   `Known(Site)` or `Earlier` storage: publication renames every name of a site's storage to the field's key, and an older
//!   instance is never published (publication needs every alternative to be `Known(Site)`);
//! - `Entry` may alias another `Entry`, an `Unrecorded` or a field's storage, and never a `Known(Site)` or an `Earlier`:
//!   it existed before the allocation that made those, and the name is never reassigned without a new fact.
//! - `Unrecorded` may alias every alternative that has storage, and another `Unrecorded`. It is excluded only when the owners
//!   of the two *names* are `provably_disjoint` (different concrete arenas): different abstract owners prove nothing
//!   (`Own::Param(a)` and `Own::Param(b)` may be one arena).
//!
//! # Transitions
//!
//! - **allocate** (`BufAlloc`, `BufGrow`, `SegGrow`, owned call result): every other name holding `Known(k)` takes `Earlier(k)`
//!   instead (it keeps its own, still valid storage) and the new storage is `{Known(k)}`, live, unpublished, born.
//! - **empty**: `{Empty(s)}`; never `born`.
//! - **copy / move / borrow** of a name (`copied`): the fact is copied, with `consumed` or-ed with the source's deadness. A copy of a
//!   field is `{Known(Field)}`; of any other projection `{Unrecorded}`. No key is ever invented.
//! - **publish** (store into a field `f`): allowed only when every alternative is `Known(Site(k))` with `k` born, unpublished
//!   and live, and the name is not consumed. Every name holding `Known(k)` takes `Known(f)` and `k` becomes published.
//! - **relocate** (`BufGrow`/`SegGrow` source): the alternatives of the source are read *before* the statement. Every
//!   `Known`/`Empty` storage among them becomes dead, and an `Unrecorded` one (which may be any field's storage) makes every
//!   field key dead (`any_field_dead`); every other local that may alias any of them becomes consumed; the
//!   source's own name becomes consumed unless the statement redefines it. A result is a new allocation and is never one of
//!   the consumed names.
//! - **redefine** a local: its fact is dropped (back to the default), and dead marks on fields of the old object are moved to
//!   a base no local can name.
//! - **revive** (store into a single-step field after `any_field_dead`): the exact place is `revived`, which only shields
//!   `any_field_dead`; a same-class relocation mark always wins. The lease pass drops every revival on a projected write of a
//!   value that may contain a buffer (a `Vec` included) or of unknown type, `CopyInto`/`Promote`, or a call that may write
//!   fields (`invalidate_revived_fields`), and a base's revivals on its redefinition or consumption; a scalar field write
//!   keeps them. Nested places are never revived.
//! - **returned summary**: a returned buffer is owned only when its fact is exactly one `Known(Site)` that is born,
//!   unpublished and live.

use std::collections::{BTreeMap, BTreeSet};

use super::calls::FieldGrowth;
use super::{BufKey, Local, Own};

/// The one rule for a redefined local `l` (#467): a field key based on `l` named the old object's field, so it moves to a base no
/// local can be (`Local(u32::MAX)`); only the base changes, the alias class, path and nesting stay. Every record that keeps a
/// field key across the redefinition (names, dead marks, call snapshots, grown fields) applies it, never its own copy.
pub(super) fn rebase_key(k: BufKey, l: Local) -> BufKey {
    match k {
        BufKey::Field { base, class, path, nested } if base == l => BufKey::Field { base: Local(u32::MAX), class, path, nested },
        k => k,
    }
}

/// One possible storage of a buffer (see the module docs).
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
pub(super) enum Store {
    Known(BufKey),
    Earlier(u32),
    Empty(u32),
    /// The storage a buffer parameter named at entry: it existed before every allocation of the body, so it is never the
    /// storage of a `Known(Site)` or an `Earlier` instance; it may be a field's storage or another parameter's.
    Entry(usize),
    Unrecorded,
}

/// What a buffer local may name: a non-empty set of storages and whether one of them may have been consumed.
#[derive(Clone, PartialEq, Eq, Debug)]
pub(super) struct Fact {
    pub(super) alts: BTreeSet<Store>,
    pub(super) consumed: bool,
}

impl Fact {
    pub(super) fn unrecorded() -> Fact {
        Fact { alts: BTreeSet::from([Store::Unrecorded]), consumed: false }
    }

    pub(super) fn of(s: Store) -> Fact {
        Fact { alts: BTreeSet::from([s]), consumed: false }
    }

    /// The fact after the local `l` is redefined: a field key based on `l` named the old object's field and moves to a base no
    /// local can be (the one rule `forget` applies to every fact; a snapshot taken before a redefinition uses it too).
    pub(super) fn rebased(mut self, l: Local) -> Fact {
        self.alts = self.alts.into_iter().map(|a| if let Store::Known(k) = a { Store::Known(rebase_key(k, l)) } else { a }).collect();
        self
    }

    fn is_default(&self) -> bool {
        !self.consumed && self.alts.len() == 1 && self.alts.contains(&Store::Unrecorded)
    }

    pub(super) fn join(&self, other: &Fact) -> Fact {
        Fact { alts: self.alts.union(&other.alts).copied().collect(), consumed: self.consumed || other.consumed }
    }
}

/// The storage facts of a state. An absent local is `Fact::unrecorded()`.
#[derive(Clone, Default, PartialEq, Eq, Debug)]
pub(super) struct Bufs {
    names: BTreeMap<Local, Fact>,
    /// Storage consumed by a relocation (field keys by alias class, see `key_dead`).
    dead: BTreeSet<BufKey>,
    /// Storage already written into a field.
    published: BTreeSet<BufKey>,
    /// Keys some allocation really made: the only evidence of a new allocation.
    born: BTreeSet<BufKey>,
    /// Some field's storage may have been consumed: a relocation whose source may name an `Unrecorded` storage may have
    /// consumed any field's storage (an unrecorded storage may be a field's, whatever name reached it), and no field key says
    /// which. Every field is then consumed until the end of the body (a store revives only its own index).
    any_field_dead: bool,
    /// Exact single-step fields (`x.f`: base, alias class, path) stored into since `any_field_dead` was set: their storage is a
    /// new one, not a consumed one. A store into `x.f` says nothing about `y.f`, which may be another object's field. Only
    /// meaningful while `any_field_dead` holds, and never against an explicit relocation mark of the same alias class.
    revived: BTreeSet<BufKey>,
    /// Pairs of locals proven to name the same object: set by a plain copy `a = b`, dropped when either is redefined, kept at a
    /// join only when both paths agree. Only a proof; absence says nothing (identity is never inferred from types or arenas).
    same: BTreeSet<(Local, Local)>,
    /// #467: the exact field keys whose storage a relocation of this body may have consumed. A key whose base local is
    /// redefined moves with `rebase_key` like every other record of that field, so the history of the old object is kept.
    grown_fields: BTreeSet<BufKey>,
    /// #467: a relocation whose source may be any field's storage, or storage nobody recorded, happened on some path.
    unknown_field_growth: bool,
    /// #467: the strongest growth through fields a callee reported (`BufEffects::fields`).
    inherited_fields: FieldGrowth,
}

/// What a relocation consumes, read from the state before the statement.
#[derive(Clone, Debug)]
pub(super) struct Source {
    /// The bare local the statement reads, if the source is one.
    pub(super) name: Option<Local>,
    pub(super) alts: BTreeSet<Store>,
    pub(super) owner: Option<Own>,
}

impl Source {
    /// The source after the local `l` was redefined: a field key based on it names the old object's field (`rebase_key`).
    pub(super) fn rebased(mut self, l: Local) -> Source {
        self.alts = self.alts.into_iter().map(|a| if let Store::Known(k) = a { Store::Known(rebase_key(k, l)) } else { a }).collect();
        self
    }
}

/// Whether two abstract owners are provably two different concrete arenas. Different values prove nothing in general:
/// `Param(a)` and `Param(b)` are the arenas two arguments live in and may be one.
///
/// The cases that are proven, each because one side is created by this body (after every pre-existing arena was made) or is
/// a kind the other can never be:
/// - `Empty` has no storage.
/// - `Dyn(n)` is the current instance of the arena `n` created here: distinct from every other `Dyn`, every pushed `Lex`, and
///   every arena that existed at entry (`Root`, `Sink`, `CallerParent`, `Param`, `RefArg`, `Fresh`).
/// - `Lex(r)` is the arena of a region pushed here: distinct from every other pushed region and every arena that existed at
///   entry.
/// Everything else (two `Param`, `Param` vs `Sink`/`CallerParent`/`Root`, `AnyScoped`, equal owners) may be one arena.
pub(super) fn provably_disjoint(a: Own, b: Own) -> bool {
    use Own::*;
    let created_here = |o: Own| matches!(o, Dyn(_) | Lex(_));
    let existed_at_entry = |o: Own| matches!(o, Root | Sink | CallerParent | Param(_) | RefArg(_) | Fresh);
    match (a, b) {
        (Empty, _) | (_, Empty) => true,
        (Dyn(x), Dyn(y)) => x != y,
        (Lex(x), Lex(y)) => x != y,
        (Dyn(_), Lex(_)) | (Lex(_), Dyn(_)) => true,
        (x, y) if created_here(x) && existed_at_entry(y) => true,
        (x, y) if created_here(y) && existed_at_entry(x) => true,
        _ => false,
    }
}

/// Whether two alternatives may name the same storage, ignoring arenas (see the module docs).
pub(super) fn may_alias(x: Store, y: Store) -> bool {
    use Store::*;
    match (x, y) {
        (Empty(a), Empty(b)) => a == b,
        (Empty(_), _) | (_, Empty(_)) => false,
        // A parameter's storage predates the body: only another parameter, a field or an unrecorded storage may be it.
        // The index only maps a parameter to its call argument: two parameters may be one storage, so it proves no disjointness.
        (Entry(_), Entry(_)) | (Entry(_), Unrecorded) | (Unrecorded, Entry(_)) => true,
        (Entry(_), Known(BufKey::Field { .. })) | (Known(BufKey::Field { .. }), Entry(_)) => true,
        (Entry(_), _) | (_, Entry(_)) => false,
        (Unrecorded, _) | (_, Unrecorded) => true,
        (Known(BufKey::Site(a)), Known(BufKey::Site(b))) => a == b,
        (Known(BufKey::Field { class: a, .. }), Known(BufKey::Field { class: b, .. })) => a == b,
        (Known(_), Known(_)) => false,
        (Earlier(a), Earlier(b)) => a == b,
        (Known(_), Earlier(_)) | (Earlier(_), Known(_)) => false,
    }
}

impl Bufs {
    pub(super) fn fact(&self, l: Local) -> Fact {
        self.names.get(&l).cloned().unwrap_or_else(Fact::unrecorded)
    }

    pub(super) fn set(&mut self, l: Local, f: Fact) {
        if f.is_default() {
            self.names.remove(&l);
        } else {
            self.names.insert(l, f);
        }
    }

    fn mark_consumed(&mut self, l: Local) {
        let mut f = self.fact(l);
        f.consumed = true;
        self.set(l, f);
    }

    /// A local is redefined: its fact is dropped.
    pub(super) fn forget(&mut self, l: Local) {
        self.names.remove(&l);
        // A consumed `l.f` may still be reachable through another name of the object, and `l` is about to name another
        // object, so a later store through `l` must not revive it: the mark moves to a base no local can ever be.
        let moved: Vec<BufKey> = self.dead.iter().filter(|k| matches!(k, BufKey::Field { base, .. } if *base == l)).copied().collect();
        for k in moved {
            self.dead.remove(&k);
            // `key_dead` matches by alias class whatever the base: the rebase only keeps `revive`'s exact-mark removal off it.
            self.dead.insert(rebase_key(k, l));
        }
        // A local that still names the storage of `l.f` (a load or copy made before the redefinition) keeps naming the old
        // object's: a relocation through it must mark the same moved base, or a store into the new `l.f` would revive it.
        let moved_names: Vec<(Local, Fact)> = self.names.iter().filter(|(_, f)| f.alts.iter().any(|a| matches!(a, Store::Known(BufKey::Field { base, .. }) if *base == l))).map(|(n, f)| (*n, f.clone())).collect();
        for (n, f) in moved_names {
            self.names.insert(n, f.rebased(l));
        }
        self.same.retain(|(a, b)| *a != l && *b != l);
        self.grown_fields = std::mem::take(&mut self.grown_fields).into_iter().map(|k| rebase_key(k, l)).collect();
        self.drop_revived_of(l);
    }

    /// Whether `a` and `b` are proven to name the same object right now.
    pub(super) fn same_object(&self, a: Local, b: Local) -> bool {
        a == b || self.same.contains(&(a.min(b), a.max(b)))
    }

    /// `a = b` (a plain copy of a non-buffer value): `a` now names what `b` names.
    pub(super) fn set_same(&mut self, a: Local, b: Local) {
        if a != b {
            self.same.insert((a.min(b), a.max(b)));
        }
    }

    /// A revival is evidence about the object `l` named, not about the one it names next (or another name moved it to).
    pub(super) fn drop_revived_of(&mut self, l: Local) {
        self.revived.retain(|k| !matches!(k, BufKey::Field { base, .. } if *base == l));
    }

    /// A statement or call that may change what a field place names (a projected write of a value that may contain a buffer or
    /// of unknown type, `CopyInto`/`Promote`, a call that may write fields): no revival survives it. Scalar field writes do not
    /// call it.
    pub(super) fn invalidate_revived_fields(&mut self) {
        self.revived.clear();
    }

    /// A write that may replace fields of these alias classes: their revivals go, the others stay.
    pub(super) fn invalidate_revived_classes(&mut self, classes: &BTreeSet<u32>) {
        self.revived.retain(|k| !matches!(k, BufKey::Field { class, .. } if classes.contains(class)));
    }

    // --- queries ---

    pub(super) fn key_dead(&self, k: &BufKey) -> bool {
        match k {
            // An explicit relocation mark of the alias class always wins; `revived` only shields `any_field_dead`.
            BufKey::Field { class, .. } => self.dead.iter().any(|d| matches!(d, BufKey::Field { class: c, .. } if c == class)) || (self.any_field_dead && !self.revived.contains(k)),
            BufKey::Site(_) => self.dead.contains(k),
        }
    }

    fn store_dead(&self, s: &Store) -> bool {
        match s {
            Store::Known(k) => self.key_dead(k),
            Store::Empty(site) => self.key_dead(&BufKey::Site(*site)),
            Store::Earlier(_) | Store::Entry(_) | Store::Unrecorded => false,
        }
    }

    /// Whether the buffer a local names may have been consumed by a relocation.
    pub(super) fn name_dead(&self, l: Local) -> bool {
        let f = self.fact(l);
        f.consumed || f.alts.iter().any(|s| self.store_dead(s))
    }

    /// Whether some field's storage may have been consumed: a buffer reached through a path with no single-field key may be it.
    pub(super) fn some_field_dead(&self) -> bool {
        self.any_field_dead || self.dead.iter().any(|k| matches!(k, BufKey::Field { .. }))
    }

    #[cfg(test)]
    pub(super) fn is_born(&self, k: &BufKey) -> bool {
        self.born.contains(k)
    }

    #[cfg(test)]
    pub(super) fn is_published(&self, k: &BufKey) -> bool {
        self.published.contains(k)
    }

    /// The single key of a name that is exactly one new, unpublished, live allocation of this body: the only shape a
    /// summary or a publication accepts. `Unrecorded`, `Earlier`, `Empty` and every extra alternative say no.
    pub(super) fn single_fresh(&self, l: Local) -> Option<BufKey> {
        let f = self.fact(l);
        let mut it = f.alts.iter();
        let (Some(Store::Known(k @ BufKey::Site(_))), None) = (it.next(), it.next()) else { return None };
        (self.born.contains(k) && !self.published.contains(k) && !self.name_dead(l)).then_some(*k)
    }

    /// Whether a name may be written into a field as a new allocation: every alternative is a born, unpublished, live
    /// `Known(Site)` and the name is not consumed.
    pub(super) fn publishable(&self, l: Local) -> bool {
        let f = self.fact(l);
        !f.alts.is_empty()
            && !self.name_dead(l)
            && f.alts.iter().all(|s| matches!(s, Store::Known(k @ BufKey::Site(_)) if self.born.contains(k) && !self.published.contains(k) && !self.key_dead(k)))
    }

    // --- join ---

    pub(super) fn join(a: &Bufs, b: &Bufs) -> Bufs {
        let mut names = BTreeMap::new();
        for l in a.names.keys().chain(b.names.keys()) {
            let f = a.fact(*l).join(&b.fact(*l));
            if !f.is_default() {
                names.insert(*l, f);
            }
        }
        Bufs {
            names,
            dead: a.dead.union(&b.dead).copied().collect(),
            published: a.published.union(&b.published).copied().collect(),
            born: a.born.union(&b.born).copied().collect(),
            any_field_dead: a.any_field_dead || b.any_field_dead,
            same: a.same.intersection(&b.same).copied().collect(),
            grown_fields: a.grown_fields.union(&b.grown_fields).copied().collect(),
            unknown_field_growth: a.unknown_field_growth || b.unknown_field_growth,
            inherited_fields: a.inherited_fields.max(b.inherited_fields),
            // A field is safe on the join when it is safe on both paths: with the flag clear every field is safe.
            revived: match (a.any_field_dead, b.any_field_dead) {
                (false, false) => BTreeSet::new(),
                (true, false) => a.revived.clone(),
                (false, true) => b.revived.clone(),
                (true, true) => a.revived.intersection(&b.revived).copied().collect(),
            },
        }
    }

    // --- transitions ---

    /// A new allocation under `key`: the new storage of `local`. Every other name of an earlier instance keeps its own valid
    /// storage as `Earlier(key)` (or `Empty`/`Unrecorded` unchanged); none can be published, summarised or revived as the new
    /// storage.
    pub(super) fn allocate(&mut self, local: Local, key: BufKey) {
        let was_dead = self.key_dead(&key);
        let stale: Vec<Local> = self.names.iter().filter(|(l, f)| **l != local && f.alts.contains(&Store::Known(key))).map(|(l, _)| *l).collect();
        for l in stale {
            let mut f = self.fact(l);
            f.alts.remove(&Store::Known(key));
            if let BufKey::Site(site) = key {
                f.alts.insert(Store::Earlier(site));
            }
            // The earlier instance's consumption is remembered by the name: the key is about to be revived.
            f.consumed |= was_dead;
            self.set(l, f);
        }
        self.set(local, Fact::of(Store::Known(key)));
        self.born.insert(key);
        self.dead.remove(&key);
        self.published.remove(&key);
    }

    /// `bufEmpty` at `site`: no storage. Never evidence of an allocation.
    pub(super) fn make_empty(&mut self, local: Local, site: u32) {
        let key = BufKey::Site(site);
        self.set(local, Fact::of(Store::Empty(site)));
        self.dead.remove(&key);
        self.published.remove(&key);
    }

    /// The fact a copy of the name `src` takes: the same alternatives, consumed when the source may be.
    pub(super) fn copied(&self, src: Local) -> Fact {
        let mut f = self.fact(src);
        f.consumed |= self.name_dead(src);
        f
    }

    /// The fact a load from a place takes: a field names its storage by the field's key, any other projection names nothing.
    pub(super) fn loaded(&self, field: Option<BufKey>) -> Fact {
        match field {
            Some(k) => Fact { alts: BTreeSet::from([Store::Known(k)]), consumed: self.key_dead(&k) },
            None => Fact::unrecorded(),
        }
    }

    /// A store into the field `field` of a name for which `publishable` holds: its storage is now the field's.
    pub(super) fn publish(&mut self, src: Local, field: BufKey) {
        debug_assert!(self.publishable(src));
        let keys: Vec<BufKey> = self.fact(src).alts.iter().filter_map(|s| if let Store::Known(k) = s { Some(*k) } else { None }).collect();
        for l in self.names.keys().copied().collect::<Vec<_>>() {
            let mut f = self.fact(l);
            let mut changed = false;
            for k in &keys {
                if f.alts.remove(&Store::Known(*k)) {
                    f.alts.insert(Store::Known(field));
                    changed = true;
                }
            }
            if changed {
                self.set(l, f);
            }
        }
        self.published.extend(keys);
    }

    /// The source of a relocation, read from the current (pre-statement) state.
    pub(super) fn source_of(&self, name: Option<Local>, field: Option<BufKey>, owner: Option<Own>) -> Source {
        let alts = match (name, field) {
            (Some(l), _) => self.fact(l).alts,
            (None, Some(k)) => BTreeSet::from([Store::Known(k)]),
            (None, None) => BTreeSet::from([Store::Unrecorded]),
        };
        Source { name, alts, owner }
    }

    /// Consumes `src`: every `Known`/`Empty` storage it may name becomes dead, every candidate that may alias any of its
    /// alternatives (see `may_alias`, with `provably_disjoint` owners excluding an `Unrecorded` pair) becomes consumed, the
    /// source's own name included (it must be a candidate). Locals in `skip` are redefined by the statement and are never touched.
    ///
    /// Also classifies the source for the callers of this body (#467): a field's storage joins `grown_fields`, unknown storage
    /// sets `unknown_field_growth`, a parameter's storage is returned (the positions in `Call.args`). A local allocation or an
    /// older instance adds nothing: it is no field's storage.
    pub(super) fn relocate(&mut self, src: &Source, candidates: &[(Local, Option<Own>)], skip: &[Local]) -> BTreeSet<usize> {
        let mut entries = BTreeSet::new();
        for s in &src.alts {
            match s {
                Store::Known(k) => {
                    self.dead.insert(*k);
                    if matches!(k, BufKey::Field { .. }) {
                        self.grown_fields.insert(*k);
                    }
                    // A store into a place of this class before the relocation protects nothing.
                    if let BufKey::Field { class, .. } = k {
                        self.revived.retain(|r| !matches!(r, BufKey::Field { class: c, .. } if c == class));
                    }
                }
                Store::Empty(site) => {
                    self.dead.insert(BufKey::Site(*site));
                }
                // An older instance is never in a field (publication renames every name of the newest instance, and an older one
                // is not publishable): its storage is reached only through names, which `aliases` covers.
                Store::Earlier(_) => {}
                // An unrecorded storage, or a parameter's, may be the storage of any field, and a later load names it by the
                // field's key.
                Store::Unrecorded | Store::Entry(_) => {
                    self.any_field_dead = true;
                    // A store before this relocation protects nothing: the field's current storage may be the consumed one.
                    self.revived.clear();
                    match s {
                        Store::Entry(j) => {
                            entries.insert(*j);
                        }
                        _ => self.unknown_field_growth = true,
                    }
                }
            }
        }
        for (l, owner) in candidates {
            if skip.contains(l) {
                continue;
            }
            if self.aliases(*l, *owner, &src.alts, src.owner) {
                self.mark_consumed(*l);
            }
        }
        // The source's own name is consumed whether or not it is a candidate (MIR the verifier rejects elsewhere may name a
        // non-buffer local), unless the statement redefines it.
        if let Some(n) = src.name {
            if !skip.contains(&n) {
                self.mark_consumed(n);
            }
        }
        entries
    }

    // --- growth through fields (#467) ---

    /// How this body grew a buffer a field names, as its callers see it on a normal return (RFC 0008 5.5): unknown when the
    /// source was unknown or a grown field is still dead (`key_dead` is the authority, never the presence of the exact key);
    /// otherwise rebound when a field grew and every grown field names a new storage again, else whatever callees reported.
    pub(super) fn field_growth(&self) -> FieldGrowth {
        if self.unknown_field_growth || self.grown_fields.iter().any(|k| self.key_dead(k)) {
            FieldGrowth::Unknown
        } else if !self.grown_fields.is_empty() {
            self.inherited_fields.max(FieldGrowth::Rebound)
        } else {
            self.inherited_fields
        }
    }

    #[cfg(test)]
    pub(super) fn grown_fields(&self) -> &BTreeSet<BufKey> {
        &self.grown_fields
    }

    /// A callee reported `g`: it joins the growth of this body.
    pub(super) fn inherit(&mut self, g: FieldGrowth) {
        self.inherited_fields = self.inherited_fields.max(g);
    }

    /// A callee relocated field storage and settled it (`Rebound`): every name that may be such a storage is an old alias now.
    /// Nothing is revived and no mark is dropped, so what is already known dead stays dead and a fresh load of a field is fine.
    pub(super) fn consume_field_aliases(&mut self, bufs: impl IntoIterator<Item = Local>) {
        // `bufs` (not `names`): a default `Unrecorded` fact has no `names` entry but may still alias the field.
        let names: Vec<Local> = bufs.into_iter().filter(|l| self.fact(*l).alts.iter().any(|a| matches!(a, Store::Known(BufKey::Field { .. }) | Store::Entry(_) | Store::Unrecorded))).collect();
        for l in names {
            self.mark_consumed(l);
        }
    }

    /// A callee relocated storage nobody can name (`Unknown`, or a call with no summary that may reach a buffer): every field's
    /// storage may be consumed, no store before it protects anything, and every name that may be a field's storage is an old alias.
    /// A local allocation nobody else can name is left alone.
    pub(super) fn invalidate_unknown_fields(&mut self, bufs: impl IntoIterator<Item = Local>) {
        self.any_field_dead = true;
        self.revived.clear();
        self.unknown_field_growth = true;
        self.consume_field_aliases(bufs);
    }

    /// Whether the name `l` may name a storage in `alts` (owners as given).
    pub(super) fn aliases(&self, l: Local, owner: Option<Own>, alts: &BTreeSet<Store>, alts_owner: Option<Own>) -> bool {
        let disjoint_owners = matches!((owner, alts_owner), (Some(a), Some(b)) if provably_disjoint(a, b));
        let f = self.fact(l);
        f.alts.iter().any(|x| alts.iter().any(|y| may_alias(*x, *y) && !((*x == Store::Unrecorded || *y == Store::Unrecorded) && disjoint_owners)))
    }

    /// The field-store revival: a store into a single-step field makes its exact storage live again (its own exact dead mark
    /// only). A nested place is never revived.
    pub(super) fn revive(&mut self, k: &BufKey) {
        if matches!(k, BufKey::Field { nested: true, .. }) {
            return;
        }
        self.dead.remove(k);
        // A store into `x.f` makes that field's storage a new one, whatever an unrecorded relocation may have consumed before.
        if matches!(k, BufKey::Field { .. }) && self.any_field_dead {
            self.revived.insert(*k);
        }
    }

    #[cfg(test)]
    pub(super) fn mark_dead(&mut self, k: BufKey) {
        self.dead.insert(k);
    }

    #[cfg(test)]
    pub(super) fn mark_published(&mut self, k: BufKey) {
        self.published.insert(k);
    }

    #[cfg(test)]
    pub(super) fn mark_fields_dead(&mut self) {
        self.any_field_dead = true;
    }

    #[cfg(test)]
    pub(super) fn mark_born(&mut self, k: BufKey) {
        self.born.insert(k);
    }

    #[cfg(test)]
    pub(super) fn unborn(&mut self, k: &BufKey) {
        self.born.remove(k);
    }

    #[cfg(test)]
    pub(super) fn is_revived(&self, k: &BufKey) -> bool {
        self.revived.contains(k)
    }

    #[cfg(test)]
    pub(super) fn is_dead_key(&self, k: &BufKey) -> bool {
        self.dead.contains(k)
    }

    #[cfg(test)]
    pub(super) fn names(&self) -> Vec<Local> {
        self.names.keys().copied().collect()
    }
}
