//! T16 and T17 of #570: random sequences of the transfers of the lease pass, the same ones in the compiler before and after `Pv::Many`, and after every step what
//! the state proves about every object. lockstep.sh puts this file into both versions, lockstep.py compares what they write.
//!
//! Nothing here looks at the state to choose the next step, so every run of a sequence takes the same ones. Each is run again with one cause taken away, which is
//! what lockstep.py takes for a proof that this cause, and nothing else, makes the difference:
//! - before: with the limit of ways as it is, and with none (`FREE`);
//! - after: as it is, with no way out of `Many` through a proven field (`Shut::All`), and with each single one of these closed.
//!
//! `HEAD lockstep SIDE NAME SEQUENCES STEPS`, a line for each step, `END LINES`. A line is `sequence step operation state` and a cell for each object:
//! before `answer,answer without the limit,step of the last collapse`, after `answer,answer with the fields shut,step of the field that makes the difference,1 if Many`; at the end
//! 1 if anything is `Many`. An answer is `sp protected claims instances identity`: 1 if SP accepts the state with the object live at a call, that is `sp_check` finds nothing at all; 1 if it
//! finds nothing about the protection of this object (`protected`), whatever else is wrong with the state; 1 if storing it is a claim, for the arenas A and B and the root whether it
//! is known to be the current (c) or an earlier (o) instance, what `ident` says. `?`: more than `FREE` ways, so nothing is known without the limit.

use super::tests::{alt, check_src_bodies};
use super::*;

const PROGRAM: &str = "class C { n: i32 }\nclass P { child: C }\nclass Q { p: P }\nfun main(): i32 {\n    val x = C(1)\n    val y = C(2)\n    val h = P(C(3))\n    val g = P(C(4))\n    val w = Q(P(C(7)))\n    var r: ArenaRef<C> = C(5)\n    var q: ArenaRef<C> = C(6)\n    val a = Vec::<i32>()\n    val b = Vec::<i32>()\n    val n = if val o = r { o.n } else { 0 }\n    r = q\n    return x.n + y.n + h.child.n + g.child.n + w.p.child.n + a.len() + b.len() + n\n}\n";

const ARENAS: [u32; 3] = [200, 201, 202];

struct Rng(u64);

impl Rng {
    fn to(&mut self, n: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        ((self.0 >> 11) % n as u64) as usize
    }

    fn one<T: Clone>(&mut self, of: &[T]) -> T {
        of[self.to(of.len())].clone()
    }
}

/// Ways enough to stand for no limit.
const FREE: usize = 512;

#[derive(Clone, Copy, PartialEq)]
enum Shut {
    None,
    All,
    One(usize),
}

thread_local! {
    static LIMIT: std::cell::Cell<usize> = const { std::cell::Cell::new(MAX_ALTS) };
    static SHUT: std::cell::Cell<Shut> = const { std::cell::Cell::new(Shut::None) };
    /// How often a value had too many ways, and how often a proven field was read through a `Many` holder.
    static WIDE: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    static EXITS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// In place of the comparison with `MAX_ALTS` (lockstep.sh).
pub(super) fn over(ways: usize) -> bool {
    let hit = ways > LIMIT.get();
    WIDE.set(WIDE.get() + usize::from(hit));
    hit
}

/// Asked where a field with a proven owner is read through a `Many` holder (lockstep.sh): whether that is no way out this time.
#[allow(dead_code)]
pub(super) fn shut() -> bool {
    let n = EXITS.replace(EXITS.get() + 1);
    match SHUT.get() {
        Shut::None => false,
        Shut::All => true,
        Shut::One(k) => k == n,
    }
}

/// The pins of the observations that hold in `proven`, each of an object in the first arena.
const PINS: [u32; 5] = [60, 61, 62, 63, 64];

/// A way, mostly one that protects: into the arena `n`, or some other.
fn way(r: &mut Rng, n: Option<u32>) -> Alt {
    let root = |r: &mut Rng| match r.to(12) {
        0 => Root::Unrooted,
        1 => Root::Old(None),
        2 => Root::Old(Some(BTreeSet::from([Own::Root]))),
        k => Root::By([Own::Root, Own::Lex(RegionId(0)), Own::Sink, Own::CallerParent].into_iter().enumerate().filter(|(i, _)| k >> i & 1 == 1).map(|(_, o)| o).chain([Own::Root]).collect()),
    };
    let pins: Vec<u32> = PINS.into_iter().filter(|_| r.to(4) == 0).collect();
    let mut a = alt(&[], &pins);
    a.pairs = match r.to(30) {
        0 => None,
        1 | 2 => Some(BTreeMap::new()),
        3 | 4 => Some((0..2).map(|_| (Local(r.one(&ARENAS)), root(r))).collect()),
        _ => Some(BTreeMap::from([(Local(n.unwrap_or_else(|| r.one(&ARENAS))), root(r))])),
    };
    a.poison = r.to(40) == 0;
    a
}

/// Every arena has a root, every object, field and reference is known to be in one, and the observations hold. A field may be marked all the same: a proven store does not
/// take the mark away if the site ran twice.
fn proven(r: &mut Rng, objects: &[Local; 4], refs: &[Local], vecs: &[Local]) -> S {
    let mut st = S::default();
    st.rooted.extend(ARENAS.map(|n| (Local(n), Own::Root)));
    let here = |n: u32| make(BTreeSet::from([alt(&[(n, Root::By(BTreeSet::from([Own::Root])))], &[])]));
    for (i, l) in objects.iter().enumerate() {
        let n = r.one(&ARENAS[..2]);
        st.f.insert(*l, Own::Dyn(Local(n)));
        st.pv.insert(*l, here(n));
        st.pts.insert(*l, BTreeSet::from([10 + i as u32]));
        st.fo.insert((10 + i as u32, 0), Own::Dyn(Local(ARENAS[r.to(4) / 3])));
        if r.to(5) == 0 {
            st.fo_poison.insert((10 + i as u32, 0));
        }
    }
    st.pv.extend(refs.iter().map(|l| (*l, here(r.one(&ARENAS)))));
    st.pv.extend(vecs.iter().map(|l| (*l, make(BTreeSet::from([alt(&[], &[])])))));
    st.obs.extend(PINS.map(|p| (Local(p), Obs { born: BTreeSet::from([RegionId(0)]), target: BTreeSet::from([Own::Dyn(Local(ARENAS[0]))]), st: BTreeSet::from([ObsSt::Pinned]) })));
    st
}

fn field(l: Local) -> Place {
    Place { local: l, proj: vec![Proj::Field(0)] }
}

fn copy(p: Place) -> Rvalue {
    Rvalue::Use(Operand::Copy(p))
}

fn act(cx: &Ctx, st: &mut S, kind: StmtKind, site: u32) {
    cx.stmt(st, &Statement { span: Default::default(), node: None, kind, debug: None, region: RegionId(0) }, site, 0, &mut |_, _| {});
}

struct Names {
    x: Local,
    y: Local,
    h: Local,
    g: Local,
    /// Its field holds an object whose field is read: two class fields deep.
    w: Local,
    o: Local,
    r: Local,
    q: Local,
    a: Local,
    b: Local,
    obs: Local,
    absent: Local,
}

impl Names {
    fn of(body: &Body) -> Names {
        let named = |n: &str| Local(body.locals.iter().position(|l| l.name.as_deref() == Some(n)).unwrap() as u32);
        let StmtKind::Observe { obs, object: o, absent, .. } = body.blocks.iter().flat_map(|b| &b.stmts).find(|s| matches!(s.kind, StmtKind::Observe { .. })).unwrap().kind.clone() else { unreachable!() };
        Names { x: named("x"), y: named("y"), h: named("h"), g: named("g"), w: named("w"), o, r: named("r"), q: named("q"), a: named("a"), b: named("b"), obs, absent }
    }

    fn proven(&self, rng: &mut Rng) -> S {
        let mut st = proven(rng, &[self.x, self.y, self.h, self.g], &[self.r, self.q, self.w], &[self.a, self.b]);
        let at = rng.one(&ARENAS[..2]);
        st.f.insert(self.w, Own::Dyn(Local(at)));
        st.pv.insert(self.w, make(BTreeSet::from([alt(&[(at, Root::By(BTreeSet::from([Own::Root])))], &[])])));
        st.pts.insert(self.w, BTreeSet::from([14]));
        st
    }
}

/// How much `sp_check` finds with these objects live at a call. None: SP accepts.
fn findings(cx: &Ctx, st: &S, live: &[Local]) -> usize {
    let mut found = 0;
    cx.sp_check(st, &live.iter().copied().collect(), "call", &mut |_, _| found += 1, None);
    found
}

/// Whether SP finds the object protected, apart from everything else it asks: that nothing is half built, and what it finds with nothing live.
fn protected(cx: &Ctx, st: &S, l: Local) -> bool {
    let built = S { building: Default::default(), stale: Default::default(), ..st.clone() };
    findings(cx, &built, &[l]) == findings(cx, &built, &[])
}

/// One run: what was done, what each step let the state prove, and at which steps something collapsed and a field was a way out.
#[derive(Default)]
struct Run {
    steps: Vec<(String, usize)>,
    answers: Vec<[(String, bool); 5]>,
    hidden: Vec<bool>,
    wide: Vec<usize>,
    exits: Vec<usize>,
}

impl Run {
    /// `f` is the next step, on the state `lane`.
    fn step(&mut self, cx: &Ctx, n: &Names, op: &str, lane: usize, st: &mut S, f: impl FnOnce(&mut S)) {
        let (wide, exits, at) = (WIDE.get(), EXITS.get(), self.steps.len());
        f(st);
        self.wide.extend((wide..WIDE.get()).map(|_| at));
        self.exits.extend((exits..EXITS.get()).map(|_| at));
        self.steps.push((op.to_string(), lane));
        self.answers.push([n.x, n.y, n.h, n.g, n.o].map(|l| {
            let sp = findings(cx, st, &[l]) == 0;
            let protected = protected(cx, st, l);
            let instance = |o: Own| match Ctx::owner_fact(st, l).filter(|f| *f == o).and_then(|_| Ctx::owner_instance(st, l, o)) { Some(false) => 'c', Some(true) => 'o', None => '-' };
            let instances: String = [Own::Dyn(Local(ARENAS[0])), Own::Dyn(Local(ARENAS[1])), Own::Root].map(instance).iter().collect();
            let ident = match cx.ident(&ArenaTarget::ObjectArena(l), RegionId(0), st) { Ident::Cur(_) => 'C', Ident::Old(_) => 'O', Ident::Unknown => 'U' };
            (format!("{}{}{}{instances}{ident}", sp as u8, protected as u8, Ctx::claims_unproven(st, l, n.h) as u8), st.pv.get(&l).is_some_and(many))
        }));
        self.hidden.push(st.pv.values().any(many));
    }
}

/// Runs `f` with one cause taken away. A context of its own each time: it numbers classes and paths as it meets them.
fn with(body: &Body, tcx: &TyCtx, sums: &Summaries, limit: usize, shut: Shut, f: &dyn Fn(&Ctx) -> Run) -> Run {
    (LIMIT.set(limit), SHUT.set(shut), WIDE.set(0), EXITS.set(0));
    let run = f(&make_ctx(body, tcx, None, sums));
    (LIMIT.set(MAX_ALTS), SHUT.set(Shut::None));
    run
}

fn lines(body: &Body, tcx: &TyCtx, sums: &Summaries, name: &str, f: &dyn Fn(&Ctx) -> Run) -> Vec<String> {
    let run = with(body, tcx, sums, MAX_ALTS, Shut::None, f);
    let last = |at: &[usize], step: usize| at.iter().rev().find(|s| **s <= step).map_or("-".into(), usize::to_string);
    let cells: Vec<[String; 5]> = if SIDE == "before" {
        let free = with(body, tcx, sums, FREE, Shut::None, f);
        assert!(free.steps == run.steps, "{name}: the steps depend on the state");
        (0..run.steps.len()).map(|s| std::array::from_fn(|i| {
            let known = free.wide.iter().all(|w| *w > s);
            format!("{},{},{}", run.answers[s][i].0, if known { &free.answers[s][i].0 } else { "?" }, last(&run.wide, s))
        })).collect()
    } else {
        let shut = with(body, tcx, sums, MAX_ALTS, Shut::All, f);
        let single: Vec<Run> = (0..run.exits.len()).map(|k| with(body, tcx, sums, MAX_ALTS, Shut::One(k), f)).collect();
        assert!(single.iter().chain([&shut]).all(|r| r.steps == run.steps), "{name}: the steps depend on the state");
        (0..run.steps.len()).map(|s| std::array::from_fn(|i| {
            let (now, without) = (&run.answers[s][i].0, &shut.answers[s][i].0);
            // The field whose reading alone makes the difference; `*` if there are several and each is enough.
            let field = if now == without { "-".to_string() } else { single.iter().position(|r| r.answers[s][i].0 != *now).map_or("*".into(), |k| run.exits[k].to_string()) };
            format!("{now},{without},{field},{}", run.answers[s][i].1 as u8)
        })).collect()
    };
    run.steps.iter().zip(cells).zip(&run.hidden).enumerate().map(|(s, (((op, lane), c), hidden))| format!("{name} {s} {op} {lane} {} {}", c.join(" "), *hidden as u8)).collect()
}

fn sequence(cx: &Ctx, seed: u64, steps: usize) -> Run {
    let n = Names::of(cx.body);
    let Names { x, y, h, g, w, o, r, q, a, b, obs, absent } = n;
    let (objects, all) = ([x, y, h, g, w, o], [x, y, h, g, w, w, o, r, q, a, b]);
    let mut rng = Rng(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1);
    let rng = &mut rng;
    let mut lanes: Vec<S> = (0..3).map(|_| n.proven(rng)).collect();
    let mut run = Run::default();
    for _ in 0..steps {
        let (i, j) = (rng.to(3), rng.to(3));
        let (mut lane, other) = (lanes[i].clone(), lanes[j].clone());
        let arena = |rng: &mut Rng| rng.one(&[ArenaTarget::Fresh(ARENAS[0]), ArenaTarget::Fresh(ARENAS[1]), ArenaTarget::Current, ArenaTarget::ObjectArena(h), ArenaTarget::ObjectArena(x), ArenaTarget::Home(y)]);
        let site = 1 + rng.to(4) as u32;
        let op = rng.to(29);
        let name = ["set", "set", "set", "set", "join", "join", "join", "join", "join", "clone", "clone", "alias", "alias", "store", "load", "load", "create", "root", "observe", "end", "vec", "alloc", "derive", "derive", "proven", "proven", "field", "deep", "deep"][op];
        run.step(cx, &n, name, i, &mut lane, |st| match op {
            // What T17 is about: more ways of a holder than are kept, some more, a read of its field, and more ways of what was read.
            26 => {
                let mut more = |st: &mut S, l: Local, n: usize| {
                    let mut other = st.clone();
                    other.pv.insert(l, make((0..n).map(|_| way(rng, Some(ARENAS[0]))).collect()));
                    *st = join(st, &other);
                };
                for n in [8, 8, 5] { more(st, h, n) }
                act(cx, st, StmtKind::Assign(Place::local(x), copy(field(h))), site);
                more(st, x, 3);
            }
            24 | 25 => *st = n.proven(rng),
            27 | 28 => act(cx, st, StmtKind::Assign(Place::local(rng.one(&[x, y])), copy(Place { local: w, proj: vec![Proj::Field(0), Proj::Field(0)] })), site),
            // Up to eight ways at once: with a join the limit is near.
            0..=3 => {
                let (l, n) = (rng.one(&all), 1 + rng.to(8));
                let arena = (rng.to(3) > 0).then(|| rng.one(&ARENAS[..2]));
                st.pv.insert(l, make((0..n).map(|_| way(rng, arena)).collect()));
                if objects.contains(&l) {
                    match (arena, rng.to(8)) {
                        (_, 0) => { st.f.remove(&l); }
                        (Some(n), _) => { st.f.insert(l, Own::Dyn(Local(n))); }
                        (None, k) => { st.f.insert(l, [Own::Root, Own::Lex(RegionId(0)), Own::Dyn(Local(ARENAS[0]))][k % 3]); }
                    }
                }
            }
            4..=8 => *st = join(st, &other),
            9 | 10 => {
                let (d, s) = rng.one(&[(r, q), (q, r), (r, r)]);
                act(cx, st, StmtKind::Ref(RefOp::Clone { dst: Place::local(d), src: Operand::Copy(Place::local(s)) }), site);
            }
            11 | 12 => {
                let (d, s) = rng.one(&[(x, y), (y, x), (h, g), (g, h), (x, o), (y, o)]);
                act(cx, st, StmtKind::Assign(Place::local(d), copy(Place::local(s))), site);
            }
            13 => {
                let (holder, v) = rng.one(&[(h, x), (h, y), (g, x), (h, o)]);
                act(cx, st, StmtKind::Assign(field(holder), copy(Place::local(v))), site);
            }
            14 | 15 => {
                let (d, holder) = rng.one(&[(x, h), (y, h), (y, g)]);
                act(cx, st, StmtKind::Assign(Place::local(d), copy(field(holder))), site);
            }
            16 => act(cx, st, StmtKind::ArenaCreateDynamic { dst: Local(rng.one(&ARENAS)), parent: ArenaTarget::Root, scoped: false }, site),
            17 => {
                let owner = rng.one(&[ArenaTarget::Root, ArenaTarget::Current, ArenaTarget::Fresh(ARENAS[2]), ArenaTarget::ObjectArena(h)]);
                act(cx, st, StmtKind::RegisterStrongRoot { owner, arena: Local(rng.one(&ARENAS)) }, site);
            }
            18 => {
                let s = rng.one(&[r, q]);
                act(cx, st, StmtKind::Observe { obs, object: o, absent, value: Operand::Copy(Place::local(s)) }, site);
            }
            19 => act(cx, st, rng.one(&[StmtKind::ObservationRelease(obs), StmtKind::RegionExit(RegionId(0))]), site),
            20 => act(cx, st, StmtKind::CopyInto { dst: Place::local(b), src: Place::local(a), arena: arena(rng) }, site),
            21 => {
                let (d, class) = rng.one(&[(x, "C"), (h, "P"), (g, "P")]);
                act(cx, st, StmtKind::Alloc { dst: Place::local(d), kind: AllocKind::Object { class: class.into() }, arena: arena(rng) }, site);
                // One time in four its field stays unwritten, and SP refuses it.
                if rng.to(4) > 0 {
                    act(cx, st, StmtKind::Assign(field(d), if class == "C" { Rvalue::Use(Operand::Const(Const::Int(1))) } else { copy(Place::local(y)) }), site);
                }
            }
            _ => {
                let how = rng.one(&[Derivation::Alias, Derivation::Capture, Derivation::Bind, Derivation::CallDependent, Derivation::CallFresh]);
                let n = Local(rng.one(&ARENAS[..2]));
                let mut inputs = Vec::new();
                for _ in 0..1 + rng.to(3) {
                    inputs.push(match rng.to(8) {
                        0 => deep_in(rng.one(&[w, h])),
                        1 => Input::Arena(Ident::Cur(Own::Dyn(n))),
                        2 => Input::Arena(Ident::Old(n)),
                        3 => Input::Arena(Ident::Unknown),
                        // As the statements and calls ask it: what an object names that is not one arena.
                        4 => { let l = rng.one(&[y, h, g]); let object = ArenaTarget::ObjectArena(l); match (cx.ident(&object, RegionId(0), st), cx.arena_alts(st, &object)) { (Ident::Unknown, Some(v)) => Input::Alts(v), (id, _) => Input::Arena(id) } }
                        _ => Input::Local(rng.one(&[y, h, g, o])),
                    });
                }
                cx.kill(st, x);
                match rng.one(&[None, Some(Own::Dyn(n)), Some(Own::Dyn(Local(ARENAS[0]))), Some(Own::Lex(RegionId(0)))]) {
                    Some(o) => { st.f.insert(x, o); }
                    None => {}
                }
                cx.derive(st, &[x], &inputs, how, &Snap::default());
            }
        });
        lanes[i] = lane;
    }
    run
}

/// Short sequences with a known right answer, each about one way in which the evidence of a difference could be mistaken. In every one a proven field was read through a `Many`
/// holder, so a mark that is too coarse excuses anything. The last step of the wrong ones plants a mistake of the new version: it proves `y`, or `x`, without evidence. lockstep.py has to
/// explain every difference of the first two and none that is planted.
const SCENARIOS: [&str; 9] = ["right:read", "right:stored-and-read-again", "wrong:unrelated-field", "wrong:unknown-points-to", "wrong:overwritten-field", "wrong:site-used-again", "wrong:join-of-origins", "wrong:ordinary-unproven", "wrong:limit-forgotten"];

fn scenario(cx: &Ctx, name: &str) -> Run {
    let (n, mut run, mut st) = (Names::of(cx.body), Run::default(), S::default());
    let (first, second) = (ARENAS[0], ARENAS[1]);
    let safe = |n: u32, pins: &[u32]| alt(&[(n, Root::By(BTreeSet::from([Own::Root])))], pins);
    // Ways that all protect: their pins tell them apart.
    let ways_of = |n: u32, from: u32| -> BTreeSet<Alt> { (from..from + 8).map(|bits| safe(n, &PINS.into_iter().enumerate().filter(|(i, _)| bits >> i & 1 == 1).map(|(_, p)| p).collect::<Vec<_>>())).collect() };
    let more = |st: &mut S, l: Local, ways: BTreeSet<Alt>| {
        let mut other = st.clone();
        other.pv.insert(l, make(ways));
        *st = join(st, &other);
    };
    macro_rules! step { ($op:expr, $f:expr) => { run.step(cx, &n, $op, 0, &mut st, $f) } }
    let y_is_child_of = |l: Local| StmtKind::Assign(Place::local(n.y), copy(field(l)));
    step!("proven", |st| {
        *st = n.proven(&mut Rng(1));
        for (l, site) in [(n.x, 10), (n.y, 11), (n.h, 12), (n.g, 13)] {
            st.f.insert(l, Own::Dyn(Local(first)));
            st.pv.insert(l, make(BTreeSet::from([safe(first, &[])])));
            st.fo.insert((site, 0), Own::Dyn(Local(first)));
            st.fo_poison.clear();
        }
    });
    // The holder `h` loses its ways, and gets some again where that is possible. Its field is proven, and `x` is read out of it.
    step!("holder", |st| for (from, k) in [(0, 8), (8, 8), (16, 7)] { more(st, n.h, ways_of(first, from).into_iter().take(k).collect()) });
    step!("read", |st| act(cx, st, StmtKind::Assign(Place::local(n.x), copy(field(n.h))), 1));
    // `x` may be something else: too much for what the old version made of the pins of the holder.
    step!("more", |st| more(st, n.x, BTreeSet::from([safe(first, &[]), safe(second, &[])])));
    let stored = |st: &mut S| act(cx, st, StmtKind::Assign(field(n.g), copy(Place::local(n.x))), 2);
    // The mistake: the new version proves what nothing proves. The old one is right that it does not know.
    let plant = |st: &mut S, l: Local| {
        st.f.insert(l, Own::Dyn(Local(first)));
        st.pv.insert(l, make(BTreeSet::from([if SIDE == "before" { unproven() } else { safe(first, &[]) }])));
    };
    match name {
        "right:read" => {}
        "right:stored-and-read-again" => {
            step!("store", stored);
            step!("load", |st| act(cx, st, y_is_child_of(n.g), 3));
        }
        "wrong:unrelated-field" => {
            step!("store", stored);
            // `y` comes out of a field of another object that nothing is known about.
            step!("load", |st| { st.fo.remove(&(12, 0)); act(cx, st, y_is_child_of(n.h), 3) });
            step!("planted", |st| plant(st, n.y));
        }
        "wrong:unknown-points-to" => {
            step!("store", stored);
            step!("load", |st| { st.pts.remove(&n.h); st.oid.remove(&n.h); act(cx, st, y_is_child_of(n.h), 3) });
            step!("planted", |st| plant(st, n.y));
        }
        "wrong:overwritten-field" => {
            step!("store", stored);
            step!("overwrite", |st| { st.pv.insert(n.o, make(BTreeSet::from([unproven()]))); act(cx, st, StmtKind::Assign(field(n.g), copy(Place::local(n.o))), 3) });
            step!("load", |st| act(cx, st, y_is_child_of(n.g), 4));
            step!("planted", |st| plant(st, n.y));
        }
        "wrong:site-used-again" => {
            step!("store", stored);
            step!("alloc", |st| act(cx, st, StmtKind::Alloc { dst: Place::local(n.g), kind: AllocKind::Object { class: "P".into() }, arena: ArenaTarget::Fresh(first) }, 13));
            step!("load", |st| act(cx, st, y_is_child_of(n.g), 4));
            step!("planted", |st| plant(st, n.y));
        }
        "wrong:join-of-origins" => {
            // On the other branch `x` is something nothing is known about. The mistake is a join that forgets it: what stays has the best evidence there is.
            step!("planted", |st| if SIDE == "before" { more(st, n.x, BTreeSet::from([unproven()])) });
        }
        "wrong:ordinary-unproven" => step!("planted", |st| plant(st, n.y)),
        "wrong:limit-forgotten" => {
            // Without a limit the old version proves it too. But no field is the reason that the new one does.
            step!("many", |st| more(st, n.y, ways_of(first, 0)));
            step!("planted", |st| {
                let ways: BTreeSet<Alt> = ways_of(first, 0).into_iter().chain(ways_of(first, 8)).collect();
                if SIDE == "before" { more(st, n.y, ways_of(first, 8)) } else { st.pv.insert(n.y, make(ways)); }
            });
        }
        _ => unreachable!("{name}"),
    }
    run
}

/// An object whose field is not written yet is protected where it lives, and SP refuses it all the same. The finding names it as `(_N)`: a search for `_N ` in the messages took it for accepted.
#[test]
fn a_half_built_object_is_not_accepted() {
    let (tcx, bodies, sums) = check_src_bodies(PROGRAM);
    let cx = make_ctx(bodies.iter().find(|b| b.name == "main").unwrap(), &tcx, None, &sums);
    let n = Names::of(cx.body);
    let mut st = n.proven(&mut Rng(1));
    act(&cx, &mut st, StmtKind::Alloc { dst: Place::local(n.x), kind: AllocKind::Object { class: "C".into() }, arena: ArenaTarget::Fresh(ARENAS[0]) }, 1);
    let mut said = Vec::new();
    cx.sp_check(&st, &BTreeSet::from([n.x]), "call", &mut |_, m| said.push(m), None);
    assert!(said.len() == 1 && said[0].contains("under construction") && !said[0].contains(&format!("_{} ", n.x.0)), "{said:?}");
    let answer = |st: &S, l: Local| (findings(&cx, st, &[l]) == 0, protected(&cx, st, l));
    assert_eq!((answer(&st, n.x), answer(&st, n.y)), ((false, true), (true, true)), "half built, and an object beside it");
    act(&cx, &mut st, StmtKind::Assign(field(n.x), Rvalue::Use(Operand::Const(Const::Int(1)))), 1);
    assert_eq!(answer(&st, n.x), (true, true), "built");
    // The other way round: whole, and in an arena that nothing keeps.
    st.rooted.clear();
    st.pv.insert(n.x, make(BTreeSet::from([alt(&[(ARENAS[0], Root::Unrooted)], &[])])));
    assert_eq!(answer(&st, n.x), (false, false), "not protected");
}

#[test]
fn lockstep() {
    let var = |k: &str| std::env::var(k).unwrap_or_else(|_| panic!("{k} is not set"));
    let (n, steps, out): (u64, usize, _) = (var("SEQUENCES").parse().unwrap(), var("STEPS").parse().unwrap(), std::path::PathBuf::from(var("OUT")));
    let write = |name: &str, sequences: u64, steps: usize, lines: Vec<String>| {
        std::fs::write(out.join(name.replace(':', "-") + ".txt"), format!("HEAD lockstep {SIDE} {name} {sequences} {steps}\n{}\nEND {}\n", lines.join("\n"), lines.len())).unwrap();
    };
    let ask = || check_src_bodies(PROGRAM);
    let (next, done) = (std::sync::atomic::AtomicU64::new(1), std::sync::Mutex::new(BTreeMap::new()));
    std::thread::scope(|s| {
        for _ in 0..16 {
            s.spawn(|| {
                let (tcx, bodies, sums) = ask();
                let body = bodies.iter().find(|b| b.name == "main").unwrap();
                loop {
                    let seed = next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    if seed > n { break }
                    let of = lines(body, &tcx, &sums, &seed.to_string(), &|cx| sequence(cx, seed, steps));
                    done.lock().unwrap().insert(seed, of);
                }
            });
        }
    });
    write("random", n, steps, done.into_inner().unwrap().into_values().flatten().collect());
    let (tcx, bodies, sums) = ask();
    let body = bodies.iter().find(|b| b.name == "main").unwrap();
    for name in SCENARIOS {
        let of = lines(body, &tcx, &sums, "1", &|cx| scenario(cx, name));
        write(name, 1, of.len(), of);
    }
}
