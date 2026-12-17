//! The laws of the buffer-storage lattice and of its transitions (#434), checked exhaustively on small universes and on
//! deterministic pseudo-random operation sequences. The statement-level regressions are in `buf_tests.rs`.

use std::collections::{BTreeMap, BTreeSet};

use super::storage::{may_alias, provably_disjoint, Bufs, Fact, Source, Store};
use super::{BufKey, Local, Own};

/// A field key of alias class `class` (#440 case 4).
const fn fk(base: u32, class: u32, path: u32, nested: bool) -> BufKey {
    BufKey::Field { base: Local(base), class, path, nested }
}

// Different fields: different alias classes.
const FIELD: BufKey = fk(90, 0, 0, false);
const FIELD2: BufKey = fk(90, 1, 1, false);

/// The alternatives of the exhaustive universe: every kind of storage, two sites.
fn universe() -> Vec<Store> {
    vec![Store::Known(BufKey::Site(1)), Store::Known(BufKey::Site(2)), Store::Known(FIELD), Store::Earlier(1), Store::Empty(1), Store::Entry(0), Store::Entry(1), Store::Unrecorded]
}

fn all_facts() -> Vec<Fact> {
    let u = universe();
    let mut out = Vec::new();
    for mask in 1u32..(1 << u.len()) {
        for consumed in [false, true] {
            out.push(Fact { alts: u.iter().enumerate().filter(|(i, _)| mask >> i & 1 == 1).map(|(_, s)| *s).collect(), consumed });
        }
    }
    out
}

#[test]
fn the_fact_join_is_commutative_associative_and_idempotent_on_every_small_fact() {
    let facts = all_facts();
    assert_eq!(facts.len(), 510);
    for a in &facts {
        assert_eq!(a.join(a), *a, "idempotent");
        for b in &facts {
            assert_eq!(a.join(b), b.join(a), "commutative");
            let j = a.join(b);
            assert!(j.alts.is_superset(&a.alts) && j.alts.is_superset(&b.alts), "an upper bound: no alternative is lost");
            assert!(j.consumed >= a.consumed && j.consumed >= b.consumed, "consumption is never forgotten");
        }
    }
    // Associativity on every triple of a coarser universe (2M triples of the full one would add nothing).
    let coarse: Vec<&Fact> = facts.iter().step_by(5).collect();
    for a in &coarse {
        for b in &coarse {
            for c in &coarse {
                assert_eq!(a.join(b).join(c), a.join(&b.join(c)), "associative");
            }
        }
    }
}

// --- a small deterministic generator ---

struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        self.0 >> 33
    }

    fn pick(&mut self, n: usize) -> usize {
        self.next() as usize % n
    }

    fn chance(&mut self, num: usize, den: usize) -> bool {
        self.pick(den) < num
    }
}

const LOCALS: [Local; 4] = [Local(1), Local(2), Local(3), Local(4)];
const KEYS: [BufKey; 3] = [BufKey::Site(1), BufKey::Site(2), BufKey::Site(3)];

fn owner_of(rng: &mut Rng) -> Option<Own> {
    [None, Some(Own::Dyn(Local(1))), Some(Own::Dyn(Local(2))), Some(Own::Param(Local(1))), Some(Own::Param(Local(2))), Some(Own::Lex(crate::mir::body::RegionId(0))), Some(Own::Sink)][rng.pick(7)]
}

fn random_fact(rng: &mut Rng) -> Fact {
    let u = universe();
    let mut alts = BTreeSet::new();
    for s in &u {
        if rng.chance(1, 3) {
            alts.insert(*s);
        }
    }
    if alts.is_empty() {
        alts.insert(u[rng.pick(u.len())]);
    }
    Fact { alts, consumed: rng.chance(1, 4) }
}

fn random_bufs(rng: &mut Rng) -> Bufs {
    let mut b = Bufs::default();
    for l in LOCALS {
        if rng.chance(2, 3) {
            b.set(l, random_fact(rng));
        }
    }
    for k in [KEYS[0], KEYS[1], KEYS[2], FIELD, FIELD2] {
        if rng.chance(1, 4) {
            b.mark_dead(k);
        }
        if rng.chance(1, 4) {
            b.mark_published(k);
        }
        if rng.chance(1, 2) {
            b.mark_born(k);
        }
    }
    // A coherent state: a name only holds the newest instance of a site some allocation made.
    for l in LOCALS {
        for s in b.fact(l).alts {
            if let Store::Known(k @ BufKey::Site(_)) = s {
                b.mark_born(k);
            }
        }
    }
    b
}

#[test]
fn the_state_join_is_commutative_associative_idempotent_and_loses_nothing() {
    let mut rng = Rng(7);
    for _ in 0..20_000 {
        let (a, b, c) = (random_bufs(&mut rng), random_bufs(&mut rng), random_bufs(&mut rng));
        assert_eq!(Bufs::join(&a, &a), a, "idempotent");
        assert_eq!(Bufs::join(&a, &b), Bufs::join(&b, &a), "commutative");
        assert_eq!(Bufs::join(&Bufs::join(&a, &b), &c), Bufs::join(&a, &Bufs::join(&b, &c)), "associative");
        let j = Bufs::join(&a, &b);
        for l in LOCALS {
            let (fa, fb, fj) = (a.fact(l), b.fact(l), j.fact(l));
            assert!(fj.alts.is_superset(&fa.alts) && fj.alts.is_superset(&fb.alts), "{l:?}: an alternative disappeared at a join");
            assert!(fj.consumed >= fa.consumed && fj.consumed >= fb.consumed);
            // `Unrecorded` is never lost, and a path that never assigned the local contributes it.
            assert!(!fa.alts.contains(&Store::Unrecorded) || fj.alts.contains(&Store::Unrecorded));
            if a.names().contains(&l) != b.names().contains(&l) {
                assert!(fj.alts.contains(&Store::Unrecorded), "{l:?}: absent on one path means unrecorded there");
            }
        }
    }
}

#[test]
fn an_absent_local_is_the_default_so_missing_information_never_becomes_known() {
    let known = Fact::of(Store::Known(BufKey::Site(1)));
    let (mut a, b) = (Bufs::default(), Bufs::default());
    a.set(Local(1), known.clone());
    let j = Bufs::join(&a, &b);
    assert_eq!(j.fact(Local(1)).alts, BTreeSet::from([Store::Known(BufKey::Site(1)), Store::Unrecorded]));
    assert_eq!(b.fact(Local(1)), Fact::unrecorded());
    assert!(b.names().is_empty(), "the default is stored as an absence");
    let mut c = Bufs::default();
    c.set(Local(1), Fact::unrecorded());
    assert!(c.names().is_empty(), "an explicit default is normalised away, so equal states compare equal");
}

// --- the alias relation ---

#[test]
fn the_alias_relation_is_symmetric_reflexive_on_storage_and_never_lets_an_empty_buffer_alias_anything_else() {
    let mut all = universe();
    all.extend([Store::Known(BufKey::Site(3)), Store::Earlier(2), Store::Empty(2), Store::Known(FIELD2), Store::Entry(2)]);
    for &x in &all {
        for &y in &all {
            assert_eq!(may_alias(x, y), may_alias(y, x), "{x:?} {y:?}");
        }
        assert!(may_alias(x, x), "{x:?} may name itself");
    }
    let (s1, s2) = (Store::Known(BufKey::Site(1)), Store::Known(BufKey::Site(2)));
    assert!(!may_alias(s1, s2), "two allocation sites make two storages");
    assert!(!may_alias(s1, Store::Earlier(1)), "the newest instance is not an older one");
    assert!(!may_alias(Store::Earlier(1), Store::Earlier(2)) && may_alias(Store::Earlier(1), Store::Earlier(1)));
    assert!(!may_alias(s1, Store::Known(FIELD)), "an unpublished allocation is in no field");
    assert!(may_alias(Store::Known(FIELD), Store::Known(fk(7, 0, 5, false))), "a field is one storage under every base");
    assert!(!may_alias(Store::Known(FIELD), Store::Known(FIELD2)));
    // A parameter's storage predates every allocation of the body: it is never the newest or an older instance of a site, and
    // it may be another parameter's, an unrecorded one or a field's.
    let entry = Store::Entry(0);
    assert!(may_alias(entry, Store::Entry(1)), "the index proves no disjointness");
    assert!(may_alias(entry, entry) && may_alias(entry, Store::Unrecorded) && may_alias(entry, Store::Known(FIELD)));
    assert!(!may_alias(entry, s1) && !may_alias(entry, Store::Earlier(1)) && !may_alias(entry, Store::Empty(1)));
    // `Unrecorded` may be any storage, but an empty buffer has none.
    for &x in &all {
        match x {
            Store::Empty(_) => assert!(!may_alias(x, Store::Unrecorded)),
            _ => assert!(may_alias(x, Store::Unrecorded), "{x:?}"),
        }
        if let Store::Empty(a) = x {
            for &y in &all {
                assert_eq!(may_alias(x, y), y == Store::Empty(a), "{y:?}");
            }
        }
    }
}

// --- the transitions, as operation sequences ---

#[derive(Clone, Debug)]
enum Op {
    Allocate(Local, BufKey),
    Empty(Local, u32),
    Copy(Local, Local),
    LoadField(Local, BufKey),
    LoadOther(Local),
    Publish(Local, BufKey),
    Relocate { src: Option<Local>, field: Option<BufKey>, result: Option<Local> },
    Forget(Local),
    Revive(BufKey),
}

fn random_op(rng: &mut Rng) -> Op {
    let l = LOCALS[rng.pick(4)];
    let m = LOCALS[rng.pick(4)];
    match rng.pick(11) {
        0 | 1 => Op::Allocate(l, KEYS[rng.pick(3)]),
        2 => Op::Empty(l, 1 + rng.pick(2) as u32),
        3 | 4 => Op::Copy(l, m),
        5 => Op::LoadField(l, [FIELD, FIELD2][rng.pick(2)]),
        6 => Op::LoadOther(l),
        7 => Op::Publish(l, [FIELD, FIELD2][rng.pick(2)]),
        8 | 9 => {
            if rng.chance(1, 5) {
                Op::Relocate { src: None, field: Some([FIELD, FIELD2][rng.pick(2)]), result: rng.chance(1, 2).then_some(m) }
            } else {
                Op::Relocate { src: Some(l), field: None, result: rng.chance(1, 2).then_some(if rng.chance(1, 2) { l } else { m }) }
            }
        }
        _ => {
            if rng.chance(1, 2) {
                Op::Forget(l)
            } else {
                Op::Revive([FIELD, FIELD2][rng.pick(2)])
            }
        }
    }
}

/// The state transition, exactly as the lease pass applies it (a copy or load reads the state before, a relocation reads its
/// source before the result is defined, then the result is a new allocation).
fn apply(b: &mut Bufs, op: &Op, owners: &BTreeMap<Local, Option<Own>>) {
    match op {
        Op::Allocate(l, k) => b.allocate(*l, *k),
        Op::Empty(l, s) => b.make_empty(*l, *s),
        Op::Copy(d, s) => {
            let f = b.copied(*s);
            b.forget(*d);
            b.set(*d, f);
        }
        Op::LoadField(d, k) => {
            let f = b.loaded(Some(*k));
            b.forget(*d);
            b.set(*d, f);
        }
        Op::LoadOther(d) => {
            let f = b.loaded(None);
            b.forget(*d);
            b.set(*d, f);
        }
        Op::Publish(l, f) => {
            if b.publishable(*l) {
                b.publish(*l, *f);
            }
        }
        Op::Relocate { src, field, result } => {
            let source = b.source_of(*src, *field, src.and_then(|l| owners[&l]));
            let defs: Vec<Local> = result.iter().copied().collect();
            let candidates: Vec<(Local, Option<Own>)> = LOCALS.iter().map(|l| (*l, owners[l])).collect();
            // The call's effects hit the storage its operands name now; only then is the destination redefined (`lease.rs`).
            b.relocate(&source, &candidates, &[]);
            for d in &defs {
                b.forget(*d);
            }
            if let Some(r) = result {
                b.allocate(*r, BufKey::Site(100));
            }
        }
        Op::Forget(l) => b.forget(*l),
        Op::Revive(k) => b.revive(k),
    }
}

/// The locals an operation redefines.
fn defined(op: &Op) -> Vec<Local> {
    match op {
        Op::Allocate(l, _) | Op::Empty(l, _) | Op::LoadField(l, _) | Op::LoadOther(l) | Op::Forget(l) => vec![*l],
        Op::Copy(d, _) => vec![*d],
        Op::Publish(..) | Op::Revive(_) => Vec::new(),
        Op::Relocate { result, .. } => result.iter().copied().collect(),
    }
}

fn invariants(before: &Bufs, after: &Bufs, op: &Op, owners: &BTreeMap<Local, Option<Own>>) {
    let redefined = defined(op);
    for l in LOCALS {
        let (fb, fa) = (before.fact(l), after.fact(l));
        // I1: a name no operation redefines keeps `Unrecorded` and stays consumed.
        if !redefined.contains(&l) {
            if fb.alts.contains(&Store::Unrecorded) {
                assert!(fa.alts.contains(&Store::Unrecorded), "{op:?}: {l:?} lost an unrecorded alternative");
            }
            assert!(fa.consumed >= fb.consumed, "{op:?}: {l:?} was un-consumed");
            // I2: an `Earlier` or `Empty` alternative never turns into something else behind a name's back.
            for s in &fb.alts {
                if matches!(s, Store::Earlier(_) | Store::Empty(_)) {
                    assert!(fa.alts.contains(s), "{op:?}: {l:?} lost {s:?}");
                }
            }
        }
        // I3: only a name that is exactly new allocations can be published or summarised.
        let a = after.fact(l);
        if a.alts.iter().any(|s| !matches!(s, Store::Known(BufKey::Site(_)))) {
            assert!(!after.publishable(l) && after.single_fresh(l).is_none(), "{op:?}: {l:?} {a:?} is no allocation");
        }
        // I4: no `Known(Site)` alternative exists without an allocation having made its key.
        for s in &a.alts {
            if let Store::Known(k @ BufKey::Site(_)) = s {
                assert!(after.is_born(k) || before.fact(l).alts.contains(s) || matches!(op, Op::Empty(..)), "{op:?}: {l:?} names {k:?}, which no allocation made");
            }
        }
    }
    match op {
        Op::Allocate(l, k) => {
            assert_eq!(after.fact(*l), Fact::of(Store::Known(*k)), "the new storage is exactly the key");
            assert!(after.is_born(k) && !after.is_published(k) && !after.is_dead_key(k));
            for other in LOCALS.iter().filter(|o| *o != l) {
                assert!(!after.fact(*other).alts.contains(&Store::Known(*k)), "only the new allocation is the newest instance");
                if before.fact(*other).alts.contains(&Store::Known(*k)) {
                    assert!(after.fact(*other).alts.contains(&Store::Earlier(match k { BufKey::Site(s) => *s, _ => unreachable!() })), "an older instance is kept");
                }
            }
        }
        Op::Copy(d, s) if d != s => {
            assert_eq!(after.fact(*d).alts, before.fact(*s).alts, "a copy names every storage its source does");
            assert!(after.fact(*d).consumed >= before.name_dead(*s), "a copy of a consumed buffer, by flag or by its storage, is consumed");
        }
        Op::LoadField(d, k) => assert_eq!(after.fact(*d).consumed, before.key_dead(k), "a load from a consumed field is consumed"),
        Op::Empty(l, s) => {
            let key = BufKey::Site(*s);
            assert_eq!(after.is_born(&key), before.is_born(&key), "an empty buffer is no allocation");
            assert_eq!(after.fact(*l), Fact::of(Store::Empty(*s)));
        }
        Op::Publish(l, f) => {
            if before.publishable(*l) {
                for k in before.fact(*l).alts.iter().filter_map(|s| if let Store::Known(k) = s { Some(*k) } else { None }) {
                    assert!(after.is_published(&k));
                    for n in LOCALS {
                        assert!(!after.fact(n).alts.contains(&Store::Known(k)), "{n:?} still names the published allocation");
                        if before.fact(n).alts.contains(&Store::Known(k)) {
                            assert!(after.fact(n).alts.contains(&Store::Known(*f)), "{n:?} was renamed to the field");
                        }
                    }
                }
            } else {
                assert_eq!(before, after, "a rejected publication changes nothing");
            }
        }
        Op::Relocate { src, field, result } => {
            let source = before.source_of(*src, *field, src.and_then(|l| owners[&l]));
            for l in LOCALS {
                if result == &Some(l) {
                    continue;
                }
                let name = before.fact(l);
                let owner = owners[&l];
                let disjoint = matches!((owner, source.owner), (Some(a), Some(b)) if provably_disjoint(a, b));
                // The oracle, in terms of the documented rules and not of `may_alias`.
                let shares = name.alts.iter().any(|x| source.alts.iter().any(|y| match (x, y) {
                    (Store::Known(BufKey::Site(a)), Store::Known(BufKey::Site(b))) => a == b,
                    (Store::Known(BufKey::Field { class: i, .. }), Store::Known(BufKey::Field { class: j, .. })) => i == j,
                    (Store::Earlier(a), Store::Earlier(b)) | (Store::Empty(a), Store::Empty(b)) => a == b,
                    _ => false,
                }));
                let via_unrecorded = !disjoint
                    && (name.alts.contains(&Store::Unrecorded) && source.alts.iter().any(|y| !matches!(y, Store::Empty(_)))
                        || source.alts.contains(&Store::Unrecorded) && name.alts.iter().any(|x| !matches!(x, Store::Empty(_))));
                if shares || via_unrecorded || *src == Some(l) {
                    assert!(after.fact(l).consumed, "{op:?}: {l:?} {name:?} may name consumed {:?}", source.alts);
                }
                // Precision: two names of different recorded allocations are not related by a relocation.
                let only_sites = |f: &Fact| f.alts.iter().all(|s| matches!(s, Store::Known(BufKey::Site(_)) | Store::Earlier(_)));
                if only_sites(&name) && source.alts.iter().all(|s| matches!(s, Store::Known(BufKey::Site(_)) | Store::Earlier(_))) && !shares && *src != Some(l) {
                    assert_eq!(after.name_dead(l), before.name_dead(l), "{op:?}: {l:?} is unrelated to the consumed storage");
                }
            }
            if let Some(r) = result {
                assert!(!after.name_dead(*r), "the result of a relocation is a new live storage");
            }
        }
        _ => {}
    }
}

#[test]
fn every_transition_keeps_its_laws_on_random_operation_sequences() {
    let mut rng = Rng(42);
    for _ in 0..4_000 {
        let owners: BTreeMap<Local, Option<Own>> = LOCALS.iter().map(|l| (*l, owner_of(&mut rng))).collect();
        let mut state = random_bufs(&mut rng);
        for _ in 0..14 {
            let op = random_op(&mut rng);
            let before = state.clone();
            apply(&mut state, &op, &owners);
            invariants(&before, &state, &op, &owners);
        }
    }
}

#[test]
fn a_diamond_of_two_operation_sequences_joins_into_a_state_that_over_approximates_both() {
    let mut rng = Rng(99);
    for _ in 0..3_000 {
        let owners: BTreeMap<Local, Option<Own>> = LOCALS.iter().map(|l| (*l, owner_of(&mut rng))).collect();
        let base = random_bufs(&mut rng);
        let (mut left, mut right) = (base.clone(), base);
        for _ in 0..6 {
            let op = random_op(&mut rng);
            apply(&mut left, &op, &owners);
            let op = random_op(&mut rng);
            apply(&mut right, &op, &owners);
        }
        let j = Bufs::join(&left, &right);
        assert_eq!(j, Bufs::join(&right, &left));
        for l in LOCALS {
            for side in [&left, &right] {
                assert!(j.fact(l).alts.is_superset(&side.fact(l).alts), "{l:?}");
                assert!(j.name_dead(l) >= side.name_dead(l), "{l:?}: a consumed buffer on one path is consumed after the join");
            }
            // A join never makes an unknown thing publishable or summarisable.
            if !left.publishable(l) || !right.publishable(l) {
                assert!(!j.publishable(l) || (left.publishable(l) && right.publishable(l)), "{l:?}");
            }
        }
        // The next transition on the joined state still keeps its laws.
        let mut state = j;
        for _ in 0..4 {
            let op = random_op(&mut rng);
            let before = state.clone();
            apply(&mut state, &op, &owners);
            invariants(&before, &state, &op, &owners);
        }
    }
}

#[test]
fn a_source_read_before_the_statement_names_the_consumed_storage_even_when_the_statement_overwrites_it() {
    // `x = bufGrow(&x, ..)`: the source's alternatives are taken first, the result is then a new storage.
    let x = Local(1);
    let mut b = Bufs::default();
    b.mark_born(BufKey::Site(1));
    b.set(x, Fact { alts: BTreeSet::from([Store::Known(BufKey::Site(1)), Store::Unrecorded]), consumed: false });
    let alias = Local(2);
    b.set(alias, Fact::of(Store::Known(BufKey::Site(1))));
    let owners = BTreeMap::from([(Local(1), None), (Local(2), None), (Local(3), None), (Local(4), None)]);
    let op = Op::Relocate { src: Some(x), field: None, result: Some(x) };
    let before = b.clone();
    apply(&mut b, &op, &owners);
    invariants(&before, &b, &op, &owners);
    assert!(b.fact(alias).consumed && b.fact(Local(3)).consumed, "the aliases of the old alternatives are consumed");
    assert_eq!(b.fact(x), Fact::of(Store::Known(BufKey::Site(100))));
}

// Keep the import of `Source` meaningful for readers: the pre-statement read is part of the API under test.
#[allow(dead_code)]
fn _source_type(_: &Source) {}

#[test]
fn a_field_is_consumed_under_every_base_and_only_by_its_index() {
    let mut b = Bufs::default();
    b.mark_dead(fk(5, 0, 0, false));
    assert!(b.key_dead(&fk(6, 0, 0, false)), "`x.f` and `y.f` may be one storage");
    assert!(!b.key_dead(&fk(5, 1, 1, false)));
    assert!(!b.key_dead(&BufKey::Site(0)));
}

#[test]
fn a_local_the_statement_redefines_is_never_consumed_by_its_own_relocation() {
    // `y = bufGrow(&x, ..)`: `y` is redefined; whatever the alias rules say, the relocation leaves it alone (the statement gives
    // it its new fact afterwards, or none, and the default must not turn into `consumed`).
    let (x, y) = (Local(1), Local(2));
    let mut b = Bufs::default();
    b.set(x, Fact::of(Store::Known(BufKey::Site(1))));
    let owners = BTreeMap::from([(x, None), (y, None), (Local(3), None), (Local(4), None)]);
    let source = b.source_of(Some(x), None, None);
    let candidates: Vec<(Local, Option<Own>)> = LOCALS.iter().map(|l| (*l, owners[l])).collect();
    b.relocate(&source, &candidates, &[y]);
    assert_eq!(b.fact(y), Fact::unrecorded(), "a redefined local is untouched");
    assert!(b.fact(x).consumed && b.fact(Local(3)).consumed, "the source and what may alias it are consumed");
}

#[test]
fn a_copy_of_a_buffer_whose_storage_is_dead_is_consumed_even_when_the_name_is_not_flagged() {
    let (x, y) = (Local(1), Local(2));
    let mut b = Bufs::default();
    b.set(x, Fact::of(Store::Known(BufKey::Site(1))));
    b.mark_dead(BufKey::Site(1));
    assert!(!b.fact(x).consumed && b.name_dead(x));
    assert!(b.copied(x).consumed);
    let _ = y;
}

#[test]
fn a_stale_name_of_a_consumed_storage_stays_consumed_when_the_key_is_revived_by_a_new_allocation() {
    let (x, y) = (Local(1), Local(2));
    let k = BufKey::Site(1);
    let mut b = Bufs::default();
    b.set(x, Fact::of(Store::Known(k)));
    b.mark_dead(k);
    assert!(!b.fact(x).consumed);
    b.allocate(y, k);
    assert!(b.fact(x).consumed && b.fact(x).alts == BTreeSet::from([Store::Earlier(1)]));
    assert!(!b.name_dead(y), "the new storage is live");
}

#[test]
fn a_new_instance_of_a_site_replaces_the_older_instance_a_call_relocated() {
    // `r = f(a)`: `f` relocates `a` (and its alias `c`, instance 1 of site 7) and returns a new `FreshIn` buffer of the same site.
    let (a, c, r, other) = (Local(1), Local(2), Local(3), Local(4));
    let k = BufKey::Site(7);
    let mut b = Bufs::default();
    b.allocate(a, k);
    b.set(c, b.copied(a));
    b.allocate(other, BufKey::Site(8));
    let source = b.source_of(Some(a), None, None);
    let candidates: Vec<(Local, Option<Own>)> = [a, c, r, other].iter().map(|l| (*l, None)).collect();
    // The order of the call: effects on the old instance, then the result.
    b.relocate(&source, &candidates, &[]);
    b.forget(r);
    b.allocate(r, k);
    assert!(b.name_dead(a) && b.name_dead(c), "every old alias stays consumed");
    assert!(!b.name_dead(r), "the new instance is live");
    assert!(!b.name_dead(other), "an independent allocation stays live");
    assert!(!b.key_dead(&k), "the key names the new instance");
    // The reverse order (what the verifier did before) kills the new instance and leaves the old aliases unconsumed.
    let mut w = Bufs::default();
    w.allocate(a, k);
    w.set(c, w.copied(a));
    let source = w.source_of(Some(a), None, None);
    w.allocate(r, k);
    w.relocate(&source, &candidates, &[]);
    assert!(w.name_dead(r), "allocating first marks the new instance dead");
    assert!(!w.name_dead(c), "and leaves the old alias unconsumed: the unsound half");
}

#[test]
fn a_rebound_effect_before_the_result_is_defined_does_not_consume_it() {
    let (old, res) = (Local(1), Local(2));
    let field = fk(5, 3, 0, false);
    let mut b = Bufs::default();
    b.set(old, Fact::of(Store::Known(field)));
    b.consume_field_aliases([old, res]);
    b.forget(res);
    b.set(res, Fact::of(Store::Known(field)));
    assert!(b.name_dead(old), "the old alias is consumed");
    assert!(!b.name_dead(res), "the result is defined after the effect: a fresh load of the field");
    assert!(!b.key_dead(&field) && !b.some_field_dead() , "Rebound marks no field dead");
}

#[test]
fn the_revived_fields_of_a_possibly_consumed_field_set_are_joined_by_intersection() {
    let (k0, k1) = (fk(5, 0, 0, false), fk(5, 1, 1, false));
    let mut a = Bufs::default();
    a.mark_fields_dead();
    a.revive(&k0);
    a.revive(&k1);
    let mut b = Bufs::default();
    b.mark_fields_dead();
    b.revive(&k0);
    let j = Bufs::join(&a, &b);
    assert!(!j.key_dead(&k0) && j.key_dead(&k1), "a field is live on the join only when it is live on both paths");
    // A path where no field was consumed contributes every field as live.
    let clean = Bufs::default();
    let j = Bufs::join(&a, &clean);
    assert!(!j.key_dead(&k0) && !j.key_dead(&k1));
    let j = Bufs::join(&b, &clean);
    assert!(!j.key_dead(&k0) && j.key_dead(&k1));
    assert_eq!(Bufs::join(&a, &b), Bufs::join(&b, &a));
    // The same index under another base is another object's field.
    assert!(a.key_dead(&fk(6, 0, 0, false)) && !a.key_dead(&k0));
    // A storage reached again by an unrecorded relocation forgets what was stored before it.
    let mut c = Bufs::default();
    c.mark_fields_dead();
    c.revive(&k0);
    let source = c.source_of(None, None, None);
    c.relocate(&source, &[], &[]);
    assert!(c.key_dead(&k0));
}

// --- #440 case 4: alias class vs exact path ---

#[test]
fn fields_of_different_alias_classes_never_alias() {
    // `H.buf` and `Other.buf` share the index but not the declaring class: two alias classes.
    for (a, b) in [(fk(1, 0, 0, false), fk(1, 1, 1, false)), (fk(1, 0, 0, false), fk(2, 1, 0, false)), (fk(1, 3, 7, true), fk(1, 4, 7, true))] {
        assert!(!may_alias(Store::Known(a), Store::Known(b)), "{a:?} {b:?}");
        let mut st = Bufs::default();
        st.mark_dead(a);
        assert!(!st.key_dead(&b), "a relocation of {a:?} does not consume {b:?}");
    }
}

#[test]
fn fields_of_the_same_alias_class_may_alias_under_any_base_and_path() {
    let k = fk(1, 2, 0, false);
    for other in [fk(1, 2, 0, false), fk(9, 2, 0, false), fk(1, 2, 4, true), fk(u32::MAX, 2, 5, true)] {
        assert!(may_alias(Store::Known(k), Store::Known(other)) && may_alias(Store::Known(other), Store::Known(k)), "{other:?}");
        let mut st = Bufs::default();
        st.mark_dead(other);
        assert!(st.key_dead(&k), "a relocation of {other:?} consumes {k:?}");
    }
}

#[test]
fn relocation_dead_marks_match_by_alias_class_and_override_revived() {
    let (x, y) = (fk(1, 0, 0, false), fk(2, 0, 0, false));
    let mut b = Bufs::default();
    b.mark_fields_dead();
    b.revive(&x);
    assert!(!b.key_dead(&x) && b.key_dead(&y), "the revival shields only the exact place from `any_field_dead`");
    // An explicit relocation mark of the alias class beats the revival.
    b.mark_dead(y);
    assert!(b.key_dead(&x), "explicit relocation wins over `revived`");
    // `relocate` of a same-class field drops the revival as well.
    let mut c = Bufs::default();
    c.mark_fields_dead();
    c.revive(&x);
    let source = c.source_of(None, Some(y), None);
    c.relocate(&source, &[], &[]);
    assert!(c.key_dead(&x));
    // A relocation of another class leaves it alone.
    let mut d = Bufs::default();
    d.mark_fields_dead();
    d.revive(&x);
    let source = d.source_of(None, Some(fk(2, 1, 1, false)), None);
    d.relocate(&source, &[], &[]);
    assert!(!d.key_dead(&x));
}

#[test]
fn revived_intersection_is_exact() {
    // Same alias class, other base or path: other exact places.
    let (x, other_base, other_path) = (fk(1, 0, 0, false), fk(2, 0, 0, false), fk(1, 0, 3, false));
    let mut a = Bufs::default();
    a.mark_fields_dead();
    a.revive(&x);
    let mut b = Bufs::default();
    b.mark_fields_dead();
    b.revive(&other_base);
    b.revive(&other_path);
    let j = Bufs::join(&a, &b);
    assert!(j.key_dead(&x) && j.key_dead(&other_base) && j.key_dead(&other_path), "no exact place is revived on both paths: {j:?}");
    b.revive(&x);
    let j = Bufs::join(&a, &b);
    assert!(!j.key_dead(&x) && j.key_dead(&other_base), "only the exact place revived on both paths survives: {j:?}");
}

#[test]
fn nested_revive_is_a_noop() {
    let nested = fk(1, 0, 4, true);
    let mut b = Bufs::default();
    b.mark_fields_dead();
    b.revive(&nested);
    assert!(b.key_dead(&nested), "a nested place is never revived");
    let mut c = Bufs::default();
    c.mark_dead(nested);
    c.revive(&nested);
    assert!(c.key_dead(&nested), "nor is its dead mark removed");
}

/// #440 Task 7 (H-439-1 killer): a published key is no allocation, even while a name still holds it. `publish` renames every
/// holder to the field, so no transfer reaches this state today; the `published` guard is what keeps it so.
#[test]
fn a_published_key_is_neither_single_fresh_nor_publishable() {
    let (l, k) = (Local(1), BufKey::Site(5));
    let mut b = Bufs::default();
    b.allocate(l, k);
    assert!(b.single_fresh(l) == Some(k) && b.publishable(l), "a new, unpublished allocation is fresh");
    b.mark_published(k);
    assert!(b.single_fresh(l).is_none() && !b.publishable(l), "a published key is no allocation");
}

// --- growth through fields and parameters (#467) ---

use super::calls::FieldGrowth;

fn source(alts: &[Store], name: Option<Local>) -> Source {
    Source { name, alts: alts.iter().copied().collect(), owner: None }
}

#[test]
fn a_relocation_is_classified_by_the_storage_it_consumes() {
    let mut b = Bufs::default();
    // A local allocation and an empty or older storage are no field's storage: no growth through fields, nothing to export.
    for alts in [vec![Store::Known(BufKey::Site(1))], vec![Store::Empty(2)], vec![Store::Earlier(3)]] {
        let entries = b.relocate(&source(&alts, None), &[], &[]);
        assert!(entries.is_empty());
        assert_eq!(b.field_growth(), FieldGrowth::NoGrowth, "{alts:?}");
    }
    // A parameter's storage is reported by position and may be any field's.
    assert_eq!(b.relocate(&source(&[Store::Entry(2)], None), &[], &[]), BTreeSet::from([2]));
    // A field's storage grows through that field; it is settled only while the field's key is live again.
    let mut f = Bufs::default();
    f.relocate(&source(&[Store::Known(FIELD)], None), &[], &[]);
    assert_eq!(f.field_growth(), FieldGrowth::Unknown, "the grown field is still dead");
    f.revive(&FIELD);
    assert_eq!(f.field_growth(), FieldGrowth::Rebound, "stored into again: a new storage");
    // Storage nobody recorded may be any field's.
    let mut u = Bufs::default();
    u.relocate(&source(&[Store::Unrecorded], None), &[], &[]);
    assert_eq!(u.field_growth(), FieldGrowth::Unknown);
}

#[test]
fn a_same_class_relocation_keeps_a_field_dead_through_another_key_of_the_class() {
    // `key_dead` decides, not the presence of the exact grown key: a dead mark of another key of the class counts.
    let mut b = Bufs::default();
    let (grown, other) = (fk(1, 7, 0, false), fk(2, 7, 0, false));
    b.relocate(&source(&[Store::Known(grown)], None), &[], &[]);
    b.revive(&grown);
    assert_eq!(b.field_growth(), FieldGrowth::Rebound);
    b.relocate(&source(&[Store::Known(other)], None), &[], &[]);
    assert_eq!(b.field_growth(), FieldGrowth::Unknown, "another key of the class is dead and covers the grown one");
}

#[test]
fn inherited_growth_joins_and_never_decreases() {
    let mut b = Bufs::default();
    b.inherit(FieldGrowth::Rebound);
    b.inherit(FieldGrowth::NoGrowth);
    assert_eq!(b.field_growth(), FieldGrowth::Rebound);
    let mut c = Bufs::default();
    c.inherit(FieldGrowth::Unknown);
    for j in [Bufs::join(&b, &c), Bufs::join(&c, &b)] {
        assert_eq!(j.field_growth(), FieldGrowth::Unknown);
    }
    assert_eq!(Bufs::join(&b, &b), b, "idempotent");
}

#[test]
fn a_rebound_callee_consumes_old_aliases_and_keeps_every_dead_mark() {
    let (alias, local, field) = (Local(1), Local(2), fk(5, 3, 0, false));
    let mut b = Bufs::default();
    b.set(alias, Fact::of(Store::Known(field)));
    b.set(local, Fact::of(Store::Known(BufKey::Site(1))));
    b.mark_dead(BufKey::Site(9));
    let before = b.clone();
    b.consume_field_aliases([alias, local]);
    assert!(b.name_dead(alias), "an old alias of a field's storage is dead");
    assert!(!b.name_dead(local), "a local allocation is no field's storage");
    assert!(!b.key_dead(&field), "the field itself is not marked dead: a fresh load of it is fine");
    assert!(b.key_dead(&BufKey::Site(9)), "an earlier mark stays");
    assert_eq!(b.names().len(), before.names().len());
    // A field that was already dead stays dead: Rebound never revives.
    let mut d = Bufs::default();
    d.mark_fields_dead();
    d.consume_field_aliases([]);
    assert!(d.key_dead(&field), "any_field_dead survives");
}

#[test]
fn a_local_with_the_default_fact_is_consumed_by_a_relocation_of_field_storage() {
    // No `names` entry: the default `Unrecorded` fact may still alias a field (a result of a call with no summary).
    let (unnamed, local) = (Local(1), Local(2));
    let (mut b, mut u) = (Bufs::default(), Bufs::default());
    b.set(local, Fact::of(Store::Known(BufKey::Site(1))));
    u.set(local, Fact::of(Store::Known(BufKey::Site(1))));
    b.consume_field_aliases([unnamed, local]);
    u.invalidate_unknown_fields([unnamed, local]);
    for x in [&b, &u] {
        assert!(x.name_dead(unnamed), "an unrecorded buffer may be the relocated field storage");
        assert!(!x.name_dead(local), "a local allocation stays live");
    }
}

#[test]
fn an_unknown_callee_invalidates_every_field_and_drops_every_revival() {
    let (alias, local, field) = (Local(1), Local(2), fk(5, 3, 0, false));
    let mut b = Bufs::default();
    b.set(alias, Fact::of(Store::Known(field)));
    b.set(local, Fact::of(Store::Known(BufKey::Site(1))));
    b.mark_fields_dead();
    b.revive(&field);
    assert!(!b.key_dead(&field), "revived");
    b.invalidate_unknown_fields([alias, local]);
    assert!(b.key_dead(&field), "the revival is gone");
    assert!(b.name_dead(alias) && !b.name_dead(local));
    assert_eq!(b.field_growth(), FieldGrowth::Unknown);
}

#[test]
fn the_grown_fields_of_a_redefined_base_keep_the_history_of_the_old_object() {
    let base = Local(5);
    let mine = fk(5, 3, 0, false);
    let mut b = Bufs::default();
    b.relocate(&source(&[Store::Known(mine)], None), &[], &[]);
    b.revive(&mine);
    b.forget(base);
    // The new object named by `base` has the history of none: a store into `base.f` revives only its own key, and the old
    // object's grown field stays accounted under a base nobody can name.
    assert_eq!(b.field_growth(), FieldGrowth::Rebound, "the settled growth of the old object is not forgotten, nor unsettled");
    // Dead marks are by alias class, so the verdict alone cannot tell a rebased key from a stale one: the record itself must
    // follow the one rebase rule, or a later change to the key's use would hand the old history to the new object.
    assert_eq!(b.grown_fields(), &BTreeSet::from([fk(u32::MAX, 3, 0, false)]));
    let mut c = Bufs::default();
    c.relocate(&source(&[Store::Known(mine)], None), &[], &[]);
    c.forget(base);
    c.revive(&mine);
    assert_eq!(c.field_growth(), FieldGrowth::Unknown, "a store into the new object's field does not settle the old one's");
}
