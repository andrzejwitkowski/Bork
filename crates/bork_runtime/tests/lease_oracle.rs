//! Graph oracle for the lease/collection model of RFC 0008 (§5, §8, §11.3 A).
//!
//! An independent model: nodes are arenas, edges are counted leases with an
//! owner. It does not call the runtime. Level-B differential tests compare the
//! runtime against it later. After every step `Model::check` verifies the
//! structural invariants (L0, I1, I2', I3, I5', Conf, I6); after `collect` the
//! surviving set must equal reachability from the true roots.

use std::collections::{HashMap, HashSet};

type Id = usize;
type LeaseId = usize;

#[derive(Clone, Copy, PartialEq, Debug)]
enum Kind {
    Lexical,
    Free,
    Scoped,
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum Owner {
    External,
    Lexical(Id),
    Temp(usize),
    Obs(usize),
    Dynamic(Id),
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum Class {
    Ordered,
    Backward,
    External,
}

#[derive(Clone, Copy, Debug)]
struct Lease {
    owner: Owner,
    target: Id,
    class: Class,
}

#[derive(Clone)]
struct Node {
    kind: Kind,
    alive: bool,
    parent: Option<Id>,
    rc: u32, // cached; I3 compares it with a recount
}

#[derive(Clone)]
struct Scope {
    lexical: Id,
    open: bool,
}

/// `Reject`: the operation's precondition does not hold, the model is unchanged.
/// `Violation`: the model reached a state the RFC forbids.
#[derive(Debug)]
#[allow(dead_code)] // the reason is shown by Debug when a test unwraps a Reject
enum E {
    Reject(&'static str),
    Violation(String),
}

#[derive(Default, Clone)]
struct Model {
    nodes: Vec<Node>,
    leases: Vec<Option<Lease>>,
    owned_by: Vec<Vec<LeaseId>>, // leases whose owner is Dynamic(node)
    scopes: Vec<Scope>,
    stack: Vec<Id>, // open lexical arenas; stack[0] is R0
    /// Candidate buffer of policy R (RFC §9.2): targets of a decrement that left rc > 0.
    pending: HashSet<Id>,
    /// Observation slots (O1): `Some(lease)` while the guard is held, `None` once released.
    slots: Vec<Option<LeaseId>>,
}

impl Model {
    fn new() -> Self {
        let mut m = Model::default();
        let r0 = m.add_node(Kind::Lexical, None);
        m.stack.push(r0);
        m
    }

    fn add_node(&mut self, kind: Kind, parent: Option<Id>) -> Id {
        self.nodes.push(Node {
            kind,
            alive: true,
            parent,
            rc: 0,
        });
        self.owned_by.push(Vec::new());
        self.nodes.len() - 1 // ids are monotonic and never reused
    }

    fn top(&self) -> Id {
        *self.stack.last().unwrap()
    }

    fn is_dynamic(&self, n: Id) -> bool {
        self.nodes[n].kind != Kind::Lexical
    }

    /// `x` is `l` or a lexical descendant of `l`.
    fn within(&self, mut x: Id, l: Id) -> bool {
        loop {
            if x == l {
                return true;
            }
            match self.nodes[x].parent {
                Some(p) if self.nodes[x].kind == Kind::Lexical => x = p,
                _ => return false,
            }
        }
    }

    /// Scope(L) of RFC §5.4.
    fn in_scope(&self, owner: Owner, l: Id) -> bool {
        match owner {
            Owner::External => false,
            Owner::Lexical(x) => self.within(x, l),
            Owner::Temp(s) | Owner::Obs(s) => self.within(self.scopes[s].lexical, l),
            Owner::Dynamic(b) => {
                self.nodes[b].kind == Kind::Scoped && self.within(self.nodes[b].parent.unwrap(), l)
            }
        }
    }

    fn classify(&self, owner: Owner, target: Id) -> Class {
        match owner {
            Owner::Dynamic(o) if o < target => Class::Ordered,
            Owner::Dynamic(_) => Class::Backward,
            _ => Class::External,
        }
    }

    fn push_raw(&mut self, lease: Lease) -> LeaseId {
        self.nodes[lease.target].rc += 1;
        if let Owner::Dynamic(o) = lease.owner {
            self.owned_by[o].push(self.leases.len());
        }
        self.leases.push(Some(lease));
        self.leases.len() - 1
    }

    /// Checked `Acquire(owner, target)`.
    fn acquire(&mut self, owner: Owner, target: Id) -> Result<LeaseId, E> {
        if !self.nodes[target].alive || !self.is_dynamic(target) {
            return Err(E::Reject("target is not a live dynamic arena")); // I6
        }
        match owner {
            Owner::Dynamic(o) if !self.nodes[o].alive || !self.is_dynamic(o) => {
                return Err(E::Reject("owner is not a live dynamic arena"))
            }
            Owner::Dynamic(o) if o == target => return Err(E::Reject("L0")),
            Owner::Lexical(l) if !self.nodes[l].alive || self.nodes[l].kind != Kind::Lexical => {
                return Err(E::Reject("owner lexical arena is gone"))
            }
            Owner::Temp(s) | Owner::Obs(s) if !self.scopes[s].open => {
                return Err(E::Reject("scope is closed"))
            }
            _ => {}
        }
        let class = self.classify(owner, target);
        if class == Class::Backward && self.nodes[target].kind != Kind::Free {
            return Err(E::Reject("I5': backward target must be DynamicFree"));
        }
        if self.nodes[target].kind == Kind::Scoped
            && !self.in_scope(owner, self.nodes[target].parent.unwrap())
        {
            return Err(E::Reject("Conf: lease escapes the scoped arena"));
        }
        Ok(self.push_raw(Lease {
            owner,
            target,
            class,
        }))
    }

    /// Creates a dynamic arena together with its first lease, as `construct_arena` does.
    fn create(&mut self, kind: Kind, owner: Owner) -> Result<Id, E> {
        let parent = if kind == Kind::Scoped { self.top() } else { 0 };
        let n = self.add_node(kind, Some(parent));
        match self.acquire(owner, n) {
            Ok(_) => Ok(n),
            Err(e) => {
                self.nodes.pop();
                self.owned_by.pop();
                debug_assert_eq!(self.nodes.len(), self.owned_by.len());
                Err(e)
            }
        }
    }

    fn open_scope(&mut self) -> usize {
        self.scopes.push(Scope {
            lexical: self.top(),
            open: true,
        });
        self.scopes.len() - 1
    }

    fn push_lexical(&mut self) -> Id {
        let n = self.add_node(Kind::Lexical, Some(self.top()));
        self.stack.push(n);
        n
    }

    /// `Release`. Releasing a missing lease is O1 (double release).
    fn release(&mut self, l: LeaseId) -> Result<(), E> {
        let lease = self.leases[l]
            .take()
            .ok_or_else(|| E::Violation(format!("O1: lease {l} released twice")))?;
        if let Owner::Dynamic(o) = lease.owner {
            self.owned_by[o].retain(|x| *x != l);
        }
        self.nodes[lease.target].rc -= 1;
        self.cascade(vec![lease.target]);
        Ok(())
    }

    /// `observe`: pins `target` in a slot owned by `scope`.
    fn observe(&mut self, scope: usize, target: Id) -> Result<usize, E> {
        let l = self.acquire(Owner::Obs(scope), target)?;
        self.slots.push(Some(l));
        Ok(self.slots.len() - 1)
    }

    /// Both the explicit `ObservationRelease` and the registered drop call this.
    /// It consumes the slot, so a second call is a no-op (RFC §5.6).
    fn release_slot(&mut self, slot: usize) -> Result<(), E> {
        match self.slots[slot].take() {
            Some(l) if self.leases[l].is_some() => self.release(l),
            _ => Ok(()), // already released, or the scope ended and released the pin
        }
    }

    /// `Clone`: `Acquire` for the same owner and target.
    fn clone_lease(&mut self, l: LeaseId) -> Result<LeaseId, E> {
        let lease = self.leases[l].ok_or(E::Reject("no such lease"))?;
        self.acquire(lease.owner, lease.target)
    }

    /// T1(b): `Acquire(new); Release(old)`.
    fn transfer(&mut self, l: LeaseId, new_owner: Owner) -> Result<(), E> {
        let old = self.leases[l].ok_or(E::Reject("no such lease"))?;
        self.acquire(new_owner, old.target)?;
        self.release(l)
    }

    /// RC destruction with a worklist (RFC §10.1); never recursive.
    fn cascade(&mut self, mut work: Vec<Id>) {
        while let Some(n) = work.pop() {
            if !self.nodes[n].alive || !self.is_dynamic(n) {
                continue;
            }
            if self.nodes[n].rc == 0 {
                self.kill(n, &mut work);
            } else {
                self.pending.insert(n); // on_decrement_nonzero
            }
        }
    }

    fn kill(&mut self, n: Id, work: &mut Vec<Id>) {
        self.nodes[n].alive = false;
        for l in std::mem::take(&mut self.owned_by[n]) {
            if let Some(lease) = self.leases[l].take() {
                self.nodes[lease.target].rc -= 1;
                work.push(lease.target);
            }
        }
    }

    /// Pops the innermost lexical arena (never R0).
    fn pop(&mut self) -> Result<(), E> {
        let l = self.top();
        if l == 0 {
            return Err(E::Reject("R0 is never popped"));
        }
        let mut touched = Vec::new();
        for s in 0..self.scopes.len() {
            if self.scopes[s].open && self.scopes[s].lexical == l {
                self.scopes[s].open = false;
            }
        }
        for i in 0..self.leases.len() {
            let Some(lease) = self.leases[i] else {
                continue;
            };
            let gone = match lease.owner {
                Owner::Lexical(x) => x == l,
                Owner::Temp(s) | Owner::Obs(s) => !self.scopes[s].open,
                _ => false,
            };
            if gone {
                self.leases[i] = None;
                self.nodes[lease.target].rc -= 1;
                touched.push(lease.target);
            }
        }
        self.nodes[l].alive = false;
        self.stack.pop();
        self.cascade(touched);
        // Lemma S2: RC alone destroys every DynamicScoped child of l.
        match (0..self.nodes.len()).find(|&n| {
            self.nodes[n].kind == Kind::Scoped
                && self.nodes[n].alive
                && self.nodes[n].parent == Some(l)
        }) {
            Some(n) => Err(E::Violation(format!(
                "scoped dynamic child {n} outlived its parent {l}"
            ))),
            None => Ok(()),
        }
    }

    /// Dynamic arenas reachable from the true roots (RFC §8.1).
    fn reachable(&self) -> HashSet<Id> {
        let mut edges: HashMap<Id, Vec<Id>> = HashMap::new();
        let mut seen = HashSet::new();
        let mut work = Vec::new();
        for lease in self.leases.iter().flatten() {
            match lease.owner {
                Owner::Dynamic(o) => edges.entry(o).or_default().push(lease.target),
                Owner::Lexical(x) if !self.nodes[x].alive => {}
                _ => work.push(lease.target),
            }
        }
        while let Some(n) = work.pop() {
            if seen.insert(n) {
                work.extend(edges.get(&n).into_iter().flatten().copied());
            }
        }
        seen
    }

    fn alive_dynamic(&self) -> HashSet<Id> {
        (0..self.nodes.len())
            .filter(|&n| self.nodes[n].alive && self.is_dynamic(n))
            .collect()
    }

    /// Reference collection: destroys exactly `Garbage(D)`.
    /// Returns the order in which the garbage arenas were destroyed.
    fn collect(&mut self, order: usize) -> Vec<Id> {
        let live = self.reachable();
        let mut sink = Vec::new();
        let mut garbage: Vec<Id> = self
            .alive_dynamic()
            .into_iter()
            .filter(|n| !live.contains(n))
            .collect();
        garbage.sort_unstable(); // deterministic base, then a seeded destruction order
        if !garbage.is_empty() {
            // Rotation only: `order` and `order + 1` always differ when there are >= 2 arenas.
            let k = order % garbage.len();
            garbage.rotate_left(k);
        }
        for &n in &garbage {
            self.kill(n, &mut sink);
        }
        self.pending.clear(); // full collection: nothing is garbage any more
        garbage
    }

    /// Deliberately naive fixed point, independent of `reachable`'s worklist closure.
    fn reachable_naive(&self) -> HashSet<Id> {
        let mut live = HashSet::new();
        loop {
            let before = live.len();
            for lease in self.leases.iter().flatten() {
                let rooted = match lease.owner {
                    Owner::Dynamic(o) => live.contains(&o),
                    Owner::Lexical(x) => self.nodes[x].alive,
                    Owner::Temp(sc) | Owner::Obs(sc) => self.scopes[sc].open,
                    Owner::External => true,
                };
                if rooted {
                    live.insert(lease.target);
                }
            }
            if live.len() == before {
                return live;
            }
        }
    }

    /// Structural invariants of RFC §5.3.
    fn check(&self) -> Result<(), String> {
        let mut recount = vec![0u32; self.nodes.len()];
        let mut counted: HashMap<Id, Vec<Id>> = HashMap::new(); // non-Backward Dynamic edges
        for (i, lease) in self.leases.iter().enumerate() {
            let Some(l) = lease else { continue };
            if let Owner::Temp(sc) | Owner::Obs(sc) = l.owner {
                if !self.scopes[sc].open {
                    return Err(format!("lease {i} outlived its closed scope {sc}"));
                }
            }
            if let Owner::Lexical(x) = l.owner {
                if !self.nodes[x].alive {
                    return Err(format!("lease {i} is owned by popped lexical arena {x}"));
                }
            }
            if !self.is_dynamic(l.target) {
                return Err(format!("lease {i} targets lexical arena {}", l.target));
            }
            recount[l.target] += 1;
            if !self.nodes[l.target].alive {
                return Err(format!("I6: lease {i} targets dead arena {}", l.target));
            }
            if l.class == Class::Backward && self.nodes[l.target].kind != Kind::Free {
                return Err(format!(
                    "I5': backward lease {i} targets a non-DynamicFree arena"
                ));
            }
            if self.nodes[l.target].kind == Kind::Scoped
                && !self.in_scope(l.owner, self.nodes[l.target].parent.unwrap())
            {
                return Err(format!("Conf: lease {i} escapes scoped arena {}", l.target));
            }
            if let Owner::Dynamic(o) = l.owner {
                if !self.nodes[o].alive {
                    return Err(format!("lease {i} is owned by dead arena {o}"));
                }
                if o == l.target {
                    return Err(format!("L0: self-lease {i} on {o}"));
                }
                if l.class == Class::Ordered && o >= l.target {
                    return Err(format!(
                        "I1: ordered lease {i} goes from {o} to {}",
                        l.target
                    ));
                }
                if l.class != Class::Backward {
                    counted.entry(o).or_default().push(l.target);
                }
            }
        }
        for (n, node) in self.nodes.iter().enumerate() {
            if node.kind != Kind::Lexical && node.rc != recount[n] {
                return Err(format!(
                    "I3: rc({n}) = {} but {} leases target it",
                    node.rc, recount[n]
                ));
            }
        }
        // I2': a cycle without a Backward lease means the non-Backward edges are cyclic.
        let mut state = vec![0u8; self.nodes.len()]; // 0 new, 1 on path, 2 done
        for start in 0..self.nodes.len() {
            let mut path = vec![(start, 0usize)];
            while let Some(&mut (n, ref mut i)) = path.last_mut() {
                if *i == 0 {
                    if state[n] == 2 {
                        path.pop();
                        continue;
                    }
                    state[n] = 1;
                }
                match counted.get(&n).and_then(|v| v.get(*i)).copied() {
                    Some(t) => {
                        *i += 1;
                        match state[t] {
                            1 => {
                                return Err(format!(
                                    "I2': cycle of counted edges through {t} has no Backward lease"
                                ))
                            }
                            0 => path.push((t, 0)),
                            _ => {}
                        }
                    }
                    None => {
                        state[n] = 2;
                        path.pop();
                    }
                }
            }
        }
        // CI (RFC §9.2): ResidualGarbage ⊆ ForwardClosure(Pending).
        let mut forward: HashMap<Id, Vec<Id>> = HashMap::new();
        for lease in self.leases.iter().flatten() {
            if let Owner::Dynamic(o) = lease.owner {
                forward.entry(o).or_default().push(lease.target);
            }
        }
        let mut covered = HashSet::new();
        let mut work: Vec<Id> = self
            .pending
            .iter()
            .copied()
            .filter(|&n| self.nodes[n].alive)
            .collect();
        while let Some(n) = work.pop() {
            if covered.insert(n) {
                work.extend(forward.get(&n).into_iter().flatten().copied());
            }
        }
        let live = self.reachable();
        if let Some(n) = self
            .alive_dynamic()
            .into_iter()
            .find(|n| !live.contains(n) && !covered.contains(n))
        {
            return Err(format!(
                "CI: garbage arena {n} is not covered by the candidate buffer"
            ));
        }
        Ok(())
    }

    /// Observable state: arena liveness and rc, the lease table and the candidate buffer.
    fn fingerprint(&self) -> String {
        let nodes: Vec<_> = self.nodes.iter().map(|n| (n.alive, n.rc)).collect();
        let mut pending: Vec<_> = self.pending.iter().collect();
        pending.sort();
        format!("{nodes:?} {:?} {pending:?}", self.leases)
    }

    fn check_collect(&mut self, order: usize) -> Result<(), String> {
        let reach = self.reachable();
        if reach != self.reachable_naive() {
            return Err("reachable() disagrees with the naive reference".into());
        }
        // Destruction order must not be observable: collect clones in two different orders.
        let (mut a, mut b) = (self.clone(), self.clone());
        a.collect(order);
        b.collect(order + 1);
        if a.fingerprint() != b.fingerprint() {
            return Err("collect result depends on the destruction order".into());
        }
        self.collect(order);
        if self.alive_dynamic() != reach {
            return Err(format!(
                "collect: alive {:?} != reachable {:?}",
                self.alive_dynamic(),
                reach
            ));
        }
        self.check()
    }
}

struct Rng(u64);

impl Rng {
    fn below(&mut self, n: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 % n as u64) as usize
    }
}

fn random_owner(m: &Model, r: &mut Rng) -> Owner {
    let mut dynamic: Vec<Id> = m.alive_dynamic().into_iter().collect();
    dynamic.sort_unstable(); // HashSet order varies per run; the seed must replay
                             // Mostly dynamic owners: rooted-only graphs would leave collect nothing to reclaim.
    match r.below(12) {
        0 => Owner::External,
        1 => Owner::Lexical(m.stack[r.below(m.stack.len())]),
        2 if !m.scopes.is_empty() => {
            let s = r.below(m.scopes.len());
            if r.below(2) == 0 {
                Owner::Temp(s)
            } else {
                Owner::Obs(s)
            }
        }
        _ if !dynamic.is_empty() => Owner::Dynamic(dynamic[r.below(dynamic.len())]),
        _ => Owner::External,
    }
}

#[derive(Default)]
struct Stats {
    accepted: usize,
    rejected: usize,
    free: usize,
    scoped: usize,
    clones: usize,
    slot_releases: usize,
    collected: usize,
    popped: usize,
}

fn run_seed(seed: u64, steps: usize) -> Stats {
    let mut st = Stats::default();
    let (mut m, mut r) = (
        Model::new(),
        Rng(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1),
    );
    for step in 0..steps {
        let live_leases: Vec<LeaseId> = (0..m.leases.len())
            .filter(|&i| m.leases[i].is_some())
            .collect();
        let res: Result<(), E> = match r.below(16) {
            0 | 1 => {
                let kind = if r.below(2) == 0 {
                    Kind::Free
                } else {
                    Kind::Scoped
                };
                let owner = random_owner(&m, &mut r);
                let res = m.create(kind, owner).map(|_| ());
                if res.is_ok() {
                    match kind {
                        Kind::Free => st.free += 1,
                        _ => st.scoped += 1,
                    }
                }
                res
            }
            2..=4 => {
                let mut dynamic: Vec<Id> = m.alive_dynamic().into_iter().collect();
                dynamic.sort_unstable(); // HashSet order varies per run; the seed must replay
                if dynamic.is_empty() {
                    continue;
                }
                let (owner, t) = (random_owner(&m, &mut r), dynamic[r.below(dynamic.len())]);
                m.acquire(owner, t).map(|_| ())
            }
            5 | 6 if !live_leases.is_empty() => m.release(live_leases[r.below(live_leases.len())]),
            7 if !live_leases.is_empty() => {
                let new_owner = random_owner(&m, &mut r);
                m.transfer(live_leases[r.below(live_leases.len())], new_owner)
            }
            8 => {
                if r.below(2) == 0 {
                    m.push_lexical();
                } else {
                    m.open_scope();
                }
                Ok(())
            }
            9 => {
                let before = m.alive_dynamic().len();
                let res = m.pop();
                if res.is_ok() {
                    st.popped += before - m.alive_dynamic().len();
                }
                res
            }
            10 | 14 | 15 => {
                let before = m.alive_dynamic().len();
                let res = m.check_collect(r.below(1 << 16)).map_err(E::Violation);
                st.collected += before - m.alive_dynamic().len();
                res
            }
            11 if !live_leases.is_empty() => {
                let res = m
                    .clone_lease(live_leases[r.below(live_leases.len())])
                    .map(|_| ());
                st.clones += res.is_ok() as usize;
                res
            }
            12 if !m.scopes.is_empty() => {
                let mut dynamic: Vec<Id> = m.alive_dynamic().into_iter().collect();
                dynamic.sort_unstable();
                if dynamic.is_empty() {
                    continue;
                }
                let (sc, t) = (r.below(m.scopes.len()), dynamic[r.below(dynamic.len())]);
                m.observe(sc, t).map(|_| ())
            }
            13 if !m.slots.is_empty() => {
                // Explicit release, then the registered drop on the same slot (RFC §5.6).
                let slot = r.below(m.slots.len());
                st.slot_releases += 1;
                m.release_slot(slot).and_then(|_| m.release_slot(slot))
            }
            _ => continue,
        };
        match res {
            Ok(()) => st.accepted += 1,
            Err(E::Reject(_)) => st.rejected += 1,
            Err(E::Violation(v)) => panic!("seed {seed} step {step}: {v}"),
        }
        if let Err(v) = m.check() {
            panic!("seed {seed} step {step}: {v}");
        }
    }
    st
}

#[test]
fn random_sequences_keep_invariants_and_collect_exactly_the_garbage() {
    let mut t = Stats::default();
    for seed in 1..=300 {
        let st = run_seed(seed, 400);
        t.accepted += st.accepted;
        t.rejected += st.rejected;
        t.free += st.free;
        t.scoped += st.scoped;
        t.clones += st.clones;
        t.slot_releases += st.slot_releases;
        t.collected += st.collected;
        t.popped += st.popped;
    }
    // Guards against a generator that proves nothing: every operation kind must really run.
    assert!(t.accepted > 20_000, "only {} accepted ops", t.accepted);
    assert!(
        t.rejected > 100,
        "only {} rejected ops: preconditions untested",
        t.rejected
    );
    assert!(
        t.free > 1_000 && t.scoped > 500,
        "free {} scoped {}",
        t.free,
        t.scoped
    );
    assert!(t.clones > 500, "only {} clones", t.clones);
    assert!(
        t.slot_releases > 100,
        "only {} slot releases",
        t.slot_releases
    );
    assert!(t.collected > 100, "collect reclaimed only {}", t.collected);
    assert!(t.popped > 200, "pop freed only {}", t.popped);
}

#[test]
fn same_seed_replays_identically() {
    let (a, b) = (run_seed(42, 400), run_seed(42, 400));
    assert_eq!(
        (
            a.accepted,
            a.rejected,
            a.free,
            a.scoped,
            a.clones,
            a.collected,
            a.popped
        ),
        (
            b.accepted,
            b.rejected,
            b.free,
            b.scoped,
            b.clones,
            b.collected,
            b.popped
        )
    );
}

#[test]
fn scoped_arena_rejects_an_owner_outside_its_parent_scope() {
    let mut m = Model::new();
    m.create(Kind::Free, Owner::External).unwrap();
    m.push_lexical();
    m.create(Kind::Scoped, Owner::Lexical(m.top())).unwrap();
    assert!(matches!(
        m.create(Kind::Scoped, Owner::External),
        Err(E::Reject(_))
    )); // Conf
    assert_eq!(m.alive_dynamic().len(), 2);
}

/// RFC §11.3: A -Back-> B -Strong-> C -Strong-> A, root only on C.
fn three_cycle(m: &mut Model) -> (Id, Id, Id, LeaseId) {
    let b = m.create(Kind::Free, Owner::External).unwrap();
    let c = m.create(Kind::Free, Owner::External).unwrap();
    let a = m.create(Kind::Free, Owner::External).unwrap();
    // ids: b < c < a, so A -> B is Backward, B -> C and C -> A are Ordered.
    m.acquire(Owner::Dynamic(a), b).unwrap();
    m.acquire(Owner::Dynamic(b), c).unwrap();
    m.acquire(Owner::Dynamic(c), a).unwrap();
    let root_c = m
        .leases
        .iter()
        .position(
            |l| matches!(l, Some(Lease { owner: Owner::External, target, .. }) if *target == c),
        )
        .unwrap();
    for t in [a, b] {
        let l = m
            .leases
            .iter()
            .position(
                |l| matches!(l, Some(Lease { owner: Owner::External, target, .. }) if *target == t),
            )
            .unwrap();
        m.release(l).unwrap();
    }
    m.check().unwrap();
    (a, b, c, root_c)
}

#[test]
fn rooted_cycle_survives_and_rootless_cycle_is_collected() {
    let mut m = Model::new();
    let (a, b, c, root_c) = three_cycle(&mut m);
    m.check_collect(0).unwrap();
    assert_eq!(m.alive_dynamic(), HashSet::from([a, b, c]));
    m.release(root_c).unwrap();
    m.check().unwrap(); // CI: the cycle is covered by the buffered target
                        // The cycle keeps every rc above zero: only collect reclaims it.
    assert_eq!(m.alive_dynamic().len(), 3);
    m.check_collect(0).unwrap();
    assert!(m.alive_dynamic().is_empty());
}

#[test]
fn observation_pin_keeps_garbage_alive_until_released() {
    let mut m = Model::new();
    let (a, b, c, root_c) = three_cycle(&mut m);
    let s = m.open_scope();
    let pin = m.acquire(Owner::Obs(s), a).unwrap();
    m.release(root_c).unwrap();
    m.check_collect(0).unwrap();
    assert_eq!(m.alive_dynamic(), HashSet::from([a, b, c]));
    m.release(pin).unwrap();
    m.check_collect(0).unwrap();
    assert!(m.alive_dynamic().is_empty());
}

#[test]
fn observation_slot_is_consumed_by_the_first_release() {
    let mut m = Model::new();
    let n = m.create(Kind::Free, Owner::External).unwrap();
    let other = m.leases.len() - 1;
    let sc = m.open_scope();
    let slot = m.observe(sc, n).unwrap();
    m.acquire(Owner::Temp(sc), n).unwrap(); // a second, independent lease on the same target
    m.release_slot(slot).unwrap(); // explicit ObservationRelease
    m.release_slot(slot).unwrap(); // registered drop on the same slot: must not release again
    m.check().unwrap();
    assert_eq!(m.nodes[n].rc, 2); // root + temp; a double release would have taken the temp's count
    m.release(other).unwrap();
    assert!(m.nodes[n].alive);
}

#[test]
fn double_raw_lease_release_is_flagged() {
    let mut m = Model::new();
    let n = m.create(Kind::Free, Owner::External).unwrap();
    let s = m.open_scope();
    let pin = m.acquire(Owner::Obs(s), n).unwrap();
    m.release(pin).unwrap();
    assert!(matches!(m.release(pin), Err(E::Violation(v)) if v.contains("O1")));
}

#[test]
fn scoped_arenas_die_by_rc_when_their_lexical_parent_pops() {
    let mut m = Model::new();
    let l = m.push_lexical();
    let s = m.create(Kind::Scoped, Owner::Lexical(l)).unwrap();
    let t = m.create(Kind::Scoped, Owner::Dynamic(s)).unwrap();
    assert!(t > s);
    m.pop().unwrap();
    assert!(m.alive_dynamic().is_empty());
    m.check().unwrap();
}

#[test]
fn long_chain_is_destroyed_without_recursion() {
    const N: usize = 1_000_000;
    let mut m = Model::new();
    let first = m.create(Kind::Free, Owner::External).unwrap();
    let root = m.leases.len() - 1;
    let mut prev = first;
    for _ in 1..N {
        let next = m.create(Kind::Free, Owner::Dynamic(prev)).unwrap();
        prev = next;
    }
    m.check().unwrap();
    m.release(root).unwrap();
    assert!(m.alive_dynamic().is_empty());
    m.check().unwrap();
}

#[test]
fn every_invariant_check_can_fail() {
    let fresh = || {
        let mut m = Model::new();
        let a = m.create(Kind::Free, Owner::External).unwrap();
        let b = m.create(Kind::Free, Owner::External).unwrap();
        (m, a, b)
    };
    let raw = |m: &mut Model, owner, target, class| {
        m.push_raw(Lease {
            owner,
            target,
            class,
        })
    };

    let (mut m, a, _) = fresh();
    raw(&mut m, Owner::Dynamic(a), a, Class::Ordered);
    assert!(m.check().unwrap_err().starts_with("L0"));

    let (mut m, a, b) = fresh();
    raw(&mut m, Owner::Dynamic(b), a, Class::Ordered);
    assert!(m.check().unwrap_err().starts_with("I1"));

    let (mut m, a, b) = fresh();
    raw(&mut m, Owner::Dynamic(a), b, Class::Ordered);
    raw(&mut m, Owner::Dynamic(b), a, Class::External); // closes the cycle without Backward
    assert!(m.check().unwrap_err().starts_with("I2'"));

    let (mut m, a, _) = fresh();
    m.nodes[a].rc += 1;
    assert!(m.check().unwrap_err().starts_with("I3"));

    let (mut m, _, b) = fresh();
    m.push_lexical();
    let s = m.create(Kind::Scoped, Owner::Lexical(m.top())).unwrap();
    raw(&mut m, Owner::Dynamic(b), s, Class::Ordered);
    assert!(m.check().unwrap_err().starts_with("Conf"));

    let (mut m, a, b) = fresh();
    m.push_lexical();
    let s = m.create(Kind::Scoped, Owner::Lexical(m.top())).unwrap();
    raw(&mut m, Owner::Dynamic(s), a, Class::Backward);
    raw(&mut m, Owner::Dynamic(b), s, Class::Backward);
    assert!(m.check().unwrap_err().starts_with("I5'"));

    let (mut m, a, _) = fresh();
    m.nodes[a].alive = false;
    assert!(m.check().unwrap_err().starts_with("I6"));
}

#[test]
fn ci_fails_when_the_buffer_misses_a_dead_cycle() {
    let mut m = Model::new();
    let (_, _, _, root_c) = three_cycle(&mut m);
    m.release(root_c).unwrap();
    m.pending.clear(); // simulate a lost candidate
    assert!(m.check().unwrap_err().starts_with("CI"));
}

#[test]
fn naive_reachability_agrees_on_the_fixed_cases() {
    let mut m = Model::new();
    let (_, _, _, root_c) = three_cycle(&mut m);
    assert_eq!(m.reachable(), m.reachable_naive());
    m.release(root_c).unwrap();
    assert_eq!(m.reachable(), m.reachable_naive());
}

#[test]
fn clone_keeps_the_target_until_both_leases_are_released() {
    let mut m = Model::new();
    let n = m.create(Kind::Free, Owner::External).unwrap();
    let first = m.leases.len() - 1;
    let copy = m.clone_lease(first).unwrap();
    m.release(first).unwrap();
    assert!(m.nodes[n].alive);
    m.release(copy).unwrap();
    assert!(!m.nodes[n].alive);
}

#[test]
fn check_rejects_leases_the_model_must_never_hold() {
    let mut m = Model::new();
    let n = m.create(Kind::Free, Owner::External).unwrap();
    m.push_raw(Lease {
        owner: Owner::External,
        target: 0,
        class: Class::External,
    });
    assert!(m.check().unwrap_err().contains("targets lexical arena"));
    m.leases.pop();
    m.nodes[0].rc = 0;
    let sc = m.open_scope();
    m.push_raw(Lease {
        owner: Owner::Temp(sc),
        target: n,
        class: Class::External,
    });
    m.scopes[sc].open = false; // the scope ended but its pin stayed
    assert!(m.check().unwrap_err().contains("outlived its closed scope"));
}

#[test]
fn two_garbage_arenas_are_destroyed_in_distinct_orders() {
    let mut m = Model::new();
    let (_, _, _, root_c) = three_cycle(&mut m);
    m.release(root_c).unwrap();
    let (first, second) = (m.clone().collect(0), m.clone().collect(1));
    assert_eq!(first.len(), 3);
    assert_ne!(first, second);
    let mut sorted = first.clone();
    sorted.sort_unstable();
    assert_eq!(first, sorted); // order 0 = ascending ids; order 1 = rotated by one
    assert_eq!(second, [sorted[1], sorted[2], sorted[0]]);
}
