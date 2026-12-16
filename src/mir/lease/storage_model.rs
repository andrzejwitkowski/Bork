//! An independent semantic model of the buffer-storage abstraction (#434): the abstract transitions of `storage.rs` are run in
//! lock-step with a *concrete* execution over real storage identities, and every concrete fact that matters for soundness must
//! be covered by the abstract state.
//!
//! The model never consults `may_alias`, `provably_disjoint` or `Store`: it only knows concrete storages (numbers), concrete
//! arenas (numbers), a heap of class fields (field index -> storage) and the sets of consumed and published storages. The
//! abstraction is checked against it, not re-derived from it.
//!
//! # What is modelled
//!
//! - Names (locals) hold a concrete storage, an arena-bound number. `EMPTY` is the storage of `bufEmpty`: no storage at all.
//! - Every execution of an allocation makes a *new* storage; a repeated site gives a new storage each time.
//! - A copy gives the same storage; a load from a field gives the heap's storage of that field (an unknown one is made on first
//!   use: it existed before the body); a load from an untracked place gives *any* unconsumed storage of the arena or a new
//!   pre-existing one.
//! - Publication writes a storage into a field; a relocation consumes the source's storage (the one named, or the field's) and
//!   gives the result a new storage in the same arena.
//! - Two runs from one initial state are joined (a diamond), and the joined abstract state must cover both runs.
//! - Arenas: a local lives in a fixed concrete arena; the abstract owner of a local is one of `None`, `Param(1)`, `Param(2)`,
//!   `Dyn(1)`, `Dyn(2)`. `Param(1)` and `Param(2)` are concretely the same arena in some trials, which is what makes
//!   `provably_disjoint` testable: an owner pair it calls disjoint must never be concretely one arena.
//!
//! # Soundness obligations checked after every operation and after every join
//!
//! - **C1 consumption**: a name whose concrete storage was consumed is `name_dead` in the abstract state.
//! - **C2 freshness**: a name the abstract state calls `publishable` or `single_fresh` concretely holds a storage that an
//!   allocation of this execution made, that is not in a field and not consumed.
//!
//! # Assumptions (invariants of the trusted MIR)
//!
//! Two fields never hold one storage: a buffer is published once, and `publish` refuses a published or a not-new storage.
//!
//! One class: every object has the two fields of one class, so a field's alias class is its index (#440 case 4).
//!
//! The second assumption is tested in `buf_tests.rs`:
//!
//! A load from an untracked place never yields a storage that was already consumed. A buffer is stored only into a class field
//! (`field_store` rejects every other destination unless the buffer is empty), and a consumed storage that was stored is
//! consumed under its field key, so it is reached again only through a field load.

use std::collections::{BTreeMap, BTreeSet};

use super::storage::{Bufs, Fact, Store};
use super::{BufKey, Local, Own};

const LOCALS: [Local; 4] = [Local(1), Local(2), Local(3), Local(4)];
const EMPTY: u32 = 0;
const ARENAS: u32 = 4;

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

#[derive(Clone)]
struct Conc {
    names: BTreeMap<Local, u32>,
    /// Field index -> the storage the field holds.
    heap: BTreeMap<u32, u32>,
    consumed: BTreeSet<u32>,
    /// Storages an allocation of this execution made and that are not in a field.
    fresh: BTreeSet<u32>,
    arena_of: BTreeMap<u32, u32>,
    next: u32,
    /// The object each base slot (`x` in `x.f`) names now; a reassignment of the base changes it.
    obj: [u32; 2],
}

/// The fixed frame of one trial: where every name and every field lives, and what the abstraction is told about the owners.
struct Frame {
    name_arena: BTreeMap<Local, u32>,
    /// The arena of each field of each object: index `base * 2 + field`.
    field_arena: [u32; 4],
    owner: BTreeMap<Local, Option<Own>>,
}

impl Conc {
    fn new_storage(&mut self, arena: u32, fresh: bool) -> u32 {
        self.next += 1;
        let id = self.next;
        self.arena_of.insert(id, arena);
        if fresh {
            self.fresh.insert(id);
        }
        id
    }

    fn arena(&self, s: u32) -> Option<u32> {
        self.arena_of.get(&s).copied()
    }

    fn field_storage(&mut self, f: u32, farena: u32) -> u32 {
        if let Some(s) = self.heap.get(&f) {
            return *s;
        }
        let s = self.new_storage(farena, false);
        self.heap.insert(f, s);
        s
    }
}

fn frame(rng: &mut Rng) -> Frame {
    // Concrete arenas: Param(1) is arena 0, Param(2) is arena 0 or 1, Dyn(1) is 2 and Dyn(2) is 3, so a `Dyn` is never a `Param`.
    let param2 = if rng.chance(1, 2) { 0 } else { 1 };
    let sink = if rng.chance(1, 2) { 0 } else { 1 };
    let root = if rng.chance(1, 2) { 0 } else { 1 };
    let choices: [(Option<Own>, u32); 7] = [
        (Some(Own::Param(Local(1))), 0),
        (Some(Own::Param(Local(2))), param2),
        (Some(Own::Dyn(Local(1))), 2),
        (Some(Own::Dyn(Local(2))), 3),
        (Some(Own::Sink), sink),
        (Some(Own::Root), root),
        (None, rng.pick(ARENAS as usize) as u32),
    ];
    let mut name_arena = BTreeMap::new();
    let mut owner = BTreeMap::new();
    for l in LOCALS {
        let (o, a) = choices[rng.pick(7)];
        // An unknown owner is concretely any arena, chosen per local.
        let a = if o.is_none() { rng.pick(ARENAS as usize) as u32 } else { a };
        owner.insert(l, o);
        name_arena.insert(l, a);
    }
    Frame { name_arena, field_arena: [rng.pick(ARENAS as usize) as u32, rng.pick(ARENAS as usize) as u32, rng.pick(ARENAS as usize) as u32, rng.pick(ARENAS as usize) as u32], owner }
}

fn initial(rng: &mut Rng, fr: &Frame) -> Conc {
    let mut c = Conc { names: BTreeMap::new(), heap: BTreeMap::new(), consumed: BTreeSet::new(), fresh: BTreeSet::new(), arena_of: BTreeMap::new(), next: 0, obj: [0, 1] };
    // Storages that existed before the body: shared between names and fields at random.
    let mut pool: Vec<u32> = Vec::new();
    for l in LOCALS {
        let a = fr.name_arena[&l];
        let reuse: Vec<u32> = pool.iter().copied().filter(|s| c.arena(*s) == Some(a)).collect();
        let s = if !reuse.is_empty() && rng.chance(1, 2) { reuse[rng.pick(reuse.len())] } else { c.new_storage(a, false) };
        pool.push(s);
        c.names.insert(l, s);
    }
    // Two fields never hold one storage: a buffer is published once (`published`), so the trusted verifier never builds that.
    // A name may share a field's storage (it was loaded from it, or reached it by an untracked path).
    for f in 0..4u32 {
        if rng.chance(2, 3) {
            let fa = fr.field_arena[f as usize];
            let taken: Vec<u32> = c.heap.values().copied().collect();
            let reuse: Vec<u32> = pool.iter().copied().filter(|s| c.arena(*s) == Some(fa) && !taken.contains(s)).collect();
            let s = if !reuse.is_empty() && rng.chance(1, 2) { reuse[rng.pick(reuse.len())] } else { c.new_storage(fa, false) };
            c.heap.insert(f, s);
        }
    }
    c
}

#[derive(Clone, Debug)]
enum Step {
    Allocate(Local, u32),
    Empty(Local, u32),
    Copy(Local, Local),
    LoadField(Local, u32, u32),
    LoadOther(Local),
    /// `d = f(.., s, ..)` for a callee with no summary that returns its argument: an unrecorded name of the argument's storage.
    CallThrough(Local, Local),
    Publish(Local, u32, u32),
    /// A new allocation stored straight into a field (`this.f = bufAlloc(..)` / `this.f = bufGrow(..)`).
    StoreFresh(u32, u32),
    RelocateName { src: Local, result: Option<Local> },
    RelocateField { field: u32, base: u32, result: Option<Local> },
    Forget(Local),
    /// `x = y` for the base slots: `x` names the object `y` names. The abstraction sees a redefinition of the base.
    Rebase(u32, u32),
}

fn random_step(rng: &mut Rng) -> Step {
    let l = LOCALS[rng.pick(4)];
    let m = LOCALS[rng.pick(4)];
    let base = rng.pick(2) as u32;
    match rng.pick(16) {
        0 | 1 => Step::Allocate(l, 1 + rng.pick(3) as u32),
        2 => Step::Empty(l, 10 + rng.pick(2) as u32),
        3 | 4 | 5 => Step::Copy(l, m),
        6 | 7 => Step::LoadField(l, rng.pick(2) as u32, base),
        8 => Step::LoadOther(l),
        9 => Step::CallThrough(l, m),
        10 => Step::Publish(l, rng.pick(2) as u32, base),
        11 => Step::StoreFresh(rng.pick(2) as u32, base),
        12 | 13 => {
            if rng.chance(1, 4) {
                Step::RelocateField { field: rng.pick(2) as u32, base, result: rng.chance(1, 2).then_some(m) }
            } else {
                Step::RelocateName { src: l, result: rng.chance(2, 3).then_some(if rng.chance(1, 2) { l } else { m }) }
            }
        }
        14 => Step::Forget(l),
        _ => Step::Rebase(base, rng.pick(2) as u32),
    }
}

/// The concrete field `f` of the object `obj`: two objects have two fields of the same index.
fn fid(f: u32, obj: u32) -> u32 {
    obj * 2 + f
}

/// The abstract key of `x.f`. The model has one class, so the alias class `(class, f)` is the index `f`: the two fields stay
/// two alias classes, and objects of the class cannot be told apart (#440 case 4).
fn field_key(f: u32, base: u32) -> BufKey {
    BufKey::Field { base: Local(90 + base), class: f, path: f, nested: false }
}

/// Applies one step to both states. Returns false when the step is infeasible in the concrete execution or is rejected by the
/// rules the lease pass enforces anyway (so the program would not reach the collector): then neither state is changed.
fn step(fr: &Frame, c: &mut Conc, a: &mut Bufs, s: &Step) -> bool {
    let arena = |l: &Local| fr.name_arena[l];
    match s {
        Step::Allocate(l, k) => {
            let id = c.new_storage(arena(l), true);
            c.names.insert(*l, id);
            a.allocate(*l, BufKey::Site(*k));
        }
        Step::Empty(l, site) => {
            c.names.insert(*l, EMPTY);
            a.make_empty(*l, *site);
        }
        Step::Copy(d, src) => {
            if a.name_dead(*src) {
                return false; // the use of a consumed buffer is rejected (`live_buf`)
            }
            let s_src = c.names[src];
            // `T1` stores a buffer only in the arena that owns it, and a name has one arena: a copy stays inside it.
            if s_src != EMPTY && c.arena(s_src) != Some(arena(d)) {
                return false;
            }
            let f = a.copied(*src);
            a.forget(*d);
            a.set(*d, f);
            c.names.insert(*d, s_src);
        }
        Step::LoadField(d, f, base) => {
            let fa = fr.field_arena[fid(*f, c.obj[*base as usize]) as usize];
            if fa != arena(d) {
                return false;
            }
            let s_f = c.field_storage(fid(*f, c.obj[*base as usize]), fa);
            let fact = a.loaded(Some(field_key(*f, *base)));
            a.forget(*d);
            a.set(*d, fact);
            c.names.insert(*d, s_f);
        }
        Step::LoadOther(d) => {
            // Any storage that is not consumed and lives in the name's arena, or one that existed before the body.
            let here: Vec<u32> = c.arena_of.iter().filter(|(s, ar)| **ar == arena(d) && !c.consumed.contains(s)).map(|(s, _)| *s).collect();
            // An untracked path reaches storages that exist outside the names (pre-existing, or a field's), never a new allocation
            // that only names hold.
            let outside: Vec<u32> = here.iter().copied().filter(|s| !c.fresh.contains(s) || c.heap.values().any(|h| h == s)).collect();
            let s_new = if !outside.is_empty() && c.next % 3 != 0 { outside[c.next as usize % outside.len()] } else { c.new_storage(arena(d), false) };
            let fact = a.loaded(None);
            a.forget(*d);
            a.set(*d, fact);
            c.names.insert(*d, s_new);
        }
        Step::CallThrough(d, src) => {
            if a.name_dead(*src) {
                return false; // a consumed buffer cannot be handed to a call
            }
            let s_src = c.names[src];
            if s_src != EMPTY && c.arena(s_src) != Some(arena(d)) {
                return false;
            }
            a.forget(*d);
            a.set(*d, a.loaded(None));
            c.names.insert(*d, s_src);
        }
        Step::Publish(l, f, base) => {
            if !a.publishable(*l) {
                return false; // rejected by the lease pass
            }
            let s_l = c.names[l];
            let fa = fr.field_arena[fid(*f, c.obj[*base as usize]) as usize];
            if s_l == EMPTY || c.arena(s_l) != Some(fa) {
                return false;
            }
            // C2 at the point of use: the abstraction accepted this publication, so the storage must be a new allocation.
            assert!(c.fresh.contains(&s_l) && !c.consumed.contains(&s_l), "the abstraction published {s_l}, which is not a live new allocation");
            a.publish(*l, field_key(*f, *base));
            c.heap.insert(fid(*f, c.obj[*base as usize]), s_l);
            c.fresh.remove(&s_l);
        }
        Step::StoreFresh(f, base) => {
            let fa = fr.field_arena[fid(*f, c.obj[*base as usize]) as usize];
            let id = c.new_storage(fa, false);
            c.heap.insert(fid(*f, c.obj[*base as usize]), id);
            a.revive(&field_key(*f, *base));
        }
        Step::RelocateName { src, result } => {
            if a.name_dead(*src) {
                return false; // relocating a consumed buffer is a use of it
            }
            let s_src = c.names[src];
            if let Some(r) = result {
                if s_src != EMPTY && c.arena(s_src) != Some(arena(r)) {
                    return false;
                }
            }
            let source = a.source_of(Some(*src), None, fr.owner[src]);
            let defs: Vec<Local> = result.iter().copied().collect();
            relocate(fr, c, a, &source, s_src, &defs, *result);
        }
        Step::RelocateField { field, base, result } => {
            let fa = fr.field_arena[fid(*field, c.obj[*base as usize]) as usize];
            if let Some(r) = result {
                if arena(r) != fa {
                    return false;
                }
            }
            let s_src = c.field_storage(fid(*field, c.obj[*base as usize]), fa);
            let source = a.source_of(None, Some(field_key(*field, *base)), None);
            let defs: Vec<Local> = result.iter().copied().collect();
            relocate(fr, c, a, &source, s_src, &defs, *result);
        }
        Step::Rebase(x, y) => {
            c.obj[*x as usize] = c.obj[*y as usize];
            a.forget(Local(90 + *x));
        }
        Step::Forget(l) => {
            a.forget(*l);
            c.names.remove(l);
            // A non-buffer local no longer names a storage: keep the frame total by giving it a private empty storage.
            c.names.insert(*l, EMPTY);
        }
    }
    true
}

fn relocate(fr: &Frame, c: &mut Conc, a: &mut Bufs, source: &super::storage::Source, s_src: u32, defs: &[Local], result: Option<Local>) {
    // Concrete: the source's storage is consumed (an empty buffer has none).
    if s_src != EMPTY {
        c.consumed.insert(s_src);
    }
    for d in defs {
        a.forget(*d);
    }
    let candidates: Vec<(Local, Option<Own>)> = LOCALS.iter().map(|l| (*l, fr.owner[l])).collect();
    a.relocate(source, &candidates, defs);
    if let Some(r) = result {
        let id = c.new_storage(fr.name_arena[&r], true);
        c.names.insert(r, id);
        a.allocate(r, BufKey::Site(100));
    }
}

/// The two soundness obligations. `what` names the context for the failure message.
fn check(c: &Conc, a: &Bufs, what: &str) {
    for l in LOCALS {
        let s = c.names[&l];
        if s == EMPTY {
            continue;
        }
        // C1
        if c.consumed.contains(&s) {
            assert!(a.name_dead(l), "{what}: {l:?} holds the consumed storage {s} but the abstraction says it is live: {:?} dead-keys={:?}", a.fact(l), a);
        }
        // C2
        if a.publishable(l) || a.single_fresh(l).is_some() {
            assert!(c.fresh.contains(&s) && !c.consumed.contains(&s), "{what}: {l:?} is publishable/single_fresh but holds {s}, which is not a live new allocation: {:?}", a.fact(l));
        }
    }
    check_fields(c, a, what);
}

/// C3: a field whose concrete storage was consumed is dead under the key of every base slot that names its object.
fn check_fields(c: &Conc, a: &Bufs, what: &str) {
    for slot in 0..2u32 {
        for f in 0..2u32 {
            if let Some(s) = c.heap.get(&fid(f, c.obj[slot as usize])) {
                if c.consumed.contains(s) {
                    assert!(a.key_dead(&field_key(f, slot)), "{what}: field {f} of slot {slot} holds the consumed storage {s} but the abstraction says it is live: {a:?}");
                }
            }
        }
    }
}

/// The abstract state at entry: some names are buffer parameters (`Entry`), the rest are not known at all (`Unrecorded`).
fn entry_bufs(rng: &mut Rng) -> Bufs {
    let mut a = Bufs::default();
    for l in LOCALS {
        if rng.chance(1, 2) {
            a.set(l, Fact::of(Store::Entry(l.0 as usize)));
        }
    }
    a
}

fn trial(seed: u64, steps: usize) {
    let mut rng = Rng(seed);
    let fr = frame(&mut rng);
    let mut c = initial(&mut rng, &fr);
    let mut a = entry_bufs(&mut rng);
    check(&c, &a, "initial");
    for i in 0..steps {
        let s = random_step(&mut rng);
        let before = (c.clone(), a.clone());
        if !step(&fr, &mut c, &mut a, &s) {
            c = before.0;
            a = before.1;
            continue;
        }
        check(&c, &a, &format!("seed {seed} step {i} {s:?}"));
    }
}

#[test]
fn the_abstraction_covers_a_concrete_execution_of_random_operation_sequences() {
    for seed in 0..12_000 {
        trial(seed, 24);
    }
}

#[test]
fn the_join_of_two_abstract_paths_covers_both_concrete_paths() {
    for seed in 0..8_000u64 {
        let mut rng = Rng(seed.wrapping_mul(7919) + 13);
        let fr = frame(&mut rng);
        let start = initial(&mut rng, &fr);
        let (mut ca, mut cb) = (start.clone(), start);
        let start_abs = entry_bufs(&mut rng);
        let (mut aa, mut ab) = (start_abs.clone(), start_abs);
        for _ in 0..8 {
            for (c, a) in [(&mut ca, &mut aa), (&mut cb, &mut ab)] {
                let s = random_step(&mut rng);
                let before = (c.clone(), a.clone());
                if !step(&fr, c, a, &s) {
                    *c = before.0;
                    *a = before.1;
                }
            }
        }
        let j = Bufs::join(&aa, &ab);
        check(&ca, &j, &format!("seed {seed} join, left path"));
        check(&cb, &j, &format!("seed {seed} join, right path"));
        // The joined state continues soundly on either path's concrete execution.
        for (c0, abs0) in [(&ca, &j), (&cb, &j)] {
            let (mut c, mut a) = (c0.clone(), abs0.clone());
            for i in 0..4 {
                let s = random_step(&mut rng);
                let before = (c.clone(), a.clone());
                if !step(&fr, &mut c, &mut a, &s) {
                    c = before.0;
                    a = before.1;
                    continue;
                }
                check(&c, &a, &format!("seed {seed} after the join, step {i} {s:?}"));
            }
        }
    }
}

/// The scenario of the audit: an unrecorded source (it may be a field's storage) is relocated, then the field is read directly.
#[test]
fn relocating_an_unrecorded_source_then_reading_a_field_directly_is_consumed() {
    let (x, y) = (Local(1), Local(2));
    let mut a = Bufs::default();
    // `x` came through an untracked path and *is* field 0's storage; `y` is a later direct read of that field.
    let source = a.source_of(Some(x), None, None);
    let candidates = [(x, None), (y, None)];
    a.relocate(&source, &candidates, &[]);
    let load = a.loaded(Some(field_key(0, 0)));
    assert!(load.consumed, "the field may be the storage that was just consumed: {a:?}");
    let _: Fact = load;
}
