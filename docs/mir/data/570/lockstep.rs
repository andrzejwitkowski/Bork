//! T16 and T17 of #570: random sequences of the transfers of the lease pass, the same ones in the compiler before and after `Pv::Many`, and after every step what
//! the state proves about every object. lockstep.sh puts this file into both versions, lockstep.py compares what they write.
//!
//! Nothing here looks at the state to choose the next step, so both versions take the same ones. A line is `sequence step operation state`, then for each object
//! `sp claims instances identity many marker tag`: 1 if SP accepts it live at a call, 1 if storing it is a claim, for the arenas A and B and the root whether it is
//! known to be the current (c) or an earlier (o) instance, what `ident` says, 1 for `Pv::Many`, 1 if a way proves nothing and has no pin, and the tag of T17.

use super::tests::{alt, check_src_bodies};
use super::*;

const PROGRAM: &str = "class C { n: i32 }\nclass P { child: C }\nfun main(): i32 {\n    val x = C(1)\n    val y = C(2)\n    val h = P(C(3))\n    val g = P(C(4))\n    var r: ArenaRef<C> = C(5)\n    var q: ArenaRef<C> = C(6)\n    val a = Vec::<i32>()\n    val b = Vec::<i32>()\n    val n = if val o = r { o.n } else { 0 }\n    r = q\n    return x.n + y.n + h.child.n + g.child.n + a.len() + b.len() + n\n}\n";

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

/// A state, and T17: the objects read out of a field with a valid owner through a holder that is `Many`, and what was made of them since.
#[derive(Clone, Default)]
struct Lane {
    st: S,
    tags: BTreeSet<Local>,
    /// The sites of the objects a tagged value was stored into.
    fields: BTreeSet<u32>,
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

/// Every arena has a root, every object, field and reference is known to be in one, and the observations hold.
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
    }
    st.pv.extend(refs.iter().map(|l| (*l, here(r.one(&ARENAS)))));
    st.pv.extend(vecs.iter().map(|l| (*l, make(BTreeSet::from([alt(&[], &[])])))));
    st.obs.extend(PINS.map(|p| (Local(p), Obs { born: BTreeSet::from([RegionId(0)]), target: BTreeSet::from([Own::Dyn(Local(ARENAS[0]))]), st: BTreeSet::from([ObsSt::Pinned]) })));
    st
}

/// `d = holder.child`, and T17: whether `d` has the evidence of the field alone, read through a holder that is `Many`.
fn load(cx: &Ctx, lane: &mut Lane, d: Local, holder: Local, site: u32) {
    let st = &mut lane.st;
    let valid = Ctx::site_of(st, holder).is_some_and(|s| st.fo.contains_key(&(s, 0)) && !st.fo_old.contains(&(s, 0)) && !st.fo_poison.contains(&(s, 0)));
    let lost = st.pv.get(&holder).is_some_and(many);
    let owner = Ctx::site_of(st, holder).and_then(|s| st.fo.get(&(s, 0)).copied());
    let tagged = st.pts.get(&holder).is_none_or(|s| s.iter().any(|s| lane.fields.contains(s)));
    let mut found = Vec::new();
    cx.stmt(st, &Statement { span: Default::default(), node: None, kind: StmtKind::Assign(Place::local(d), Rvalue::Use(Operand::Copy(Place { local: holder, proj: vec![Proj::Field(0)] }))), debug: None, region: RegionId(0) }, site, 0, &mut |_, m| found.push(m));
    // The one way of the field: its arena, with the root it has now, and no pin.
    let own = |a: &Alt| a.obs.is_empty() && !a.poison && match (owner, &a.pairs) {
        (Some(Own::Dyn(n)), Some(m)) => m.len() == 1 && m.get(&n) == Some(&Ctx::root_state(st, n)),
        (Some(_), Some(m)) => m.is_empty(),
        _ => false,
    };
    let of_field = lost && valid && st.pv.get(&d).and_then(ways).is_some_and(|v| v.len() == 1 && v.iter().all(own));
    if of_field || tagged && !lane.fields.is_empty() { lane.tags.insert(d); } else { lane.tags.remove(&d); }
}

fn sequence(cx: &Ctx, seed: u64, steps: usize) -> Vec<String> {
    let named = |n: &str| Local(cx.body.locals.iter().position(|l| l.name.as_deref() == Some(n)).unwrap() as u32);
    let [x, y, h, g, r, q, a, b] = ["x", "y", "h", "g", "r", "q", "a", "b"].map(named);
    let StmtKind::Observe { obs, object: o, absent, .. } = cx.body.blocks.iter().flat_map(|b| &b.stmts).find(|s| matches!(s.kind, StmtKind::Observe { .. })).unwrap().kind.clone() else { unreachable!() };
    let (objects, all) = ([x, y, h, g, o], [x, y, h, g, o, r, q, a, b]);
    let field = |l: Local| Place { local: l, proj: vec![Proj::Field(0)] };
    let copy = |p: Place| Rvalue::Use(Operand::Copy(p));
    let mut rng = Rng(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1);
    let rng = &mut rng;
    let mut lanes: Vec<Lane> = (0..3).map(|_| Lane { st: proven(rng, &[x, y, h, g], &[r, q], &[a, b]), ..Lane::default() }).collect();
    let mut out = Vec::new();
    for step in 0..steps {
        let (i, j) = (rng.to(3), rng.to(3));
        let mut lane = lanes[i].clone();
        let arena = |rng: &mut Rng| rng.one(&[ArenaTarget::Fresh(ARENAS[0]), ArenaTarget::Fresh(ARENAS[1]), ArenaTarget::Current, ArenaTarget::ObjectArena(h), ArenaTarget::ObjectArena(x), ArenaTarget::Home(y)]);
        let (mut kind, mut def, mut from): (Option<StmtKind>, Option<Local>, Vec<Local>) = (None, None, vec![]);
        let site = 1 + rng.to(4) as u32;
        let st = &mut lane.st;
        let op = match rng.to(27) {
            // What T17 is about: more ways of a holder than are kept, some more, a read of its field, and more ways of what was read.
            26 => {
                let mut more = |st: &mut S, l: Local, n: usize| {
                    let mut other = st.clone();
                    other.pv.insert(l, make((0..n).map(|_| way(rng, Some(ARENAS[0]))).collect()));
                    *st = join(st, &other);
                };
                for n in [8, 8, 5] { more(st, h, n) }
                load(cx, &mut lane, x, h, site);
                more(&mut lane.st, x, 3);
                "field"
            }
            24 | 25 => {
                lane = Lane { st: proven(rng, &[x, y, h, g], &[r, q], &[a, b]), ..Lane::default() };
                "proven"
            }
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
                def = Some(l);
                "set"
            }
            4..=8 => {
                let other = lanes[j].clone();
                *st = join(st, &other.st);
                lane.tags.extend(other.tags);
                lane.fields.extend(other.fields);
                "join"
            }
            9 | 10 => {
                let (d, s) = rng.one(&[(r, q), (q, r), (r, r)]);
                kind = Some(StmtKind::Ref(RefOp::Clone { dst: Place::local(d), src: Operand::Copy(Place::local(s)) }));
                "clone"
            }
            11 | 12 => {
                let (d, s) = rng.one(&[(x, y), (y, x), (h, g), (g, h), (x, o), (y, o)]);
                kind = Some(StmtKind::Assign(Place::local(d), copy(Place::local(s))));
                (def, from) = (Some(d), vec![s]);
                "alias"
            }
            13 => {
                let (holder, v) = rng.one(&[(h, x), (h, y), (g, x), (h, o)]);
                kind = Some(StmtKind::Assign(field(holder), copy(Place::local(v))));
                if lane.tags.contains(&v) {
                    lane.fields.extend(st.pts.get(&holder).into_iter().flatten().copied());
                }
                "store"
            }
            14 | 15 => {
                let (d, holder) = rng.one(&[(x, h), (y, h), (y, g)]);
                load(cx, &mut lane, d, holder, site);
                "load"
            }
            16 => {
                kind = Some(StmtKind::ArenaCreateDynamic { dst: Local(rng.one(&ARENAS)), parent: ArenaTarget::Root, scoped: false });
                "create"
            }
            17 => {
                let owner = rng.one(&[ArenaTarget::Root, ArenaTarget::Current, ArenaTarget::Fresh(ARENAS[2]), ArenaTarget::ObjectArena(h)]);
                kind = Some(StmtKind::RegisterStrongRoot { owner, arena: Local(rng.one(&ARENAS)) });
                "root"
            }
            18 => {
                let s = rng.one(&[r, q]);
                kind = Some(StmtKind::Observe { obs, object: o, absent, value: Operand::Copy(Place::local(s)) });
                def = Some(o);
                "observe"
            }
            19 => {
                kind = Some(rng.one(&[StmtKind::ObservationRelease(obs), StmtKind::RegionExit(RegionId(0))]));
                "end"
            }
            20 => {
                kind = Some(StmtKind::CopyInto { dst: Place::local(b), src: Place::local(a), arena: arena(rng) });
                "vec"
            }
            21 => {
                let (d, class) = rng.one(&[(x, "C"), (h, "P"), (g, "P")]);
                kind = Some(StmtKind::Alloc { dst: Place::local(d), kind: AllocKind::Object { class: class.into() }, arena: arena(rng) });
                def = Some(d);
                "alloc"
            }
            _ => {
                let how = rng.one(&[Derivation::Alias, Derivation::Capture, Derivation::Bind, Derivation::CallDependent, Derivation::CallFresh]);
                let n = Local(rng.one(&ARENAS[..2]));
                let mut inputs = Vec::new();
                for _ in 0..1 + rng.to(3) {
                    inputs.push(match rng.to(8) {
                        0 => Input::Unknown,
                        1 => Input::Arena(Ident::Cur(Own::Dyn(n))),
                        2 => Input::Arena(Ident::Old(n)),
                        3 => Input::Arena(Ident::Unknown),
                        // As the statements and calls ask it: what an object names that is not one arena.
                        4 => { let l = rng.one(&[y, h, g]); let object = ArenaTarget::ObjectArena(l); match (cx.ident(&object, RegionId(0), st), cx.arena_alts(st, &object)) { (Ident::Unknown, Some(v)) => { from.push(l); Input::Alts(v) } (id, _) => Input::Arena(id) } }
                        _ => { let l = rng.one(&[y, h, g, o]); from.push(l); Input::Local(l) }
                    });
                }
                cx.kill(st, x);
                match rng.one(&[None, Some(Own::Dyn(n)), Some(Own::Dyn(Local(ARENAS[0]))), Some(Own::Lex(RegionId(0)))]) {
                    Some(o) => { st.f.insert(x, o); }
                    None => {}
                }
                cx.derive(st, &[x], &inputs, how, &Snap::default());
                def = Some(x);
                "derive"
            }
        };
        if let Some(kind) = kind {
            cx.stmt(&mut lane.st, &Statement { span: Default::default(), node: None, kind, debug: None, region: RegionId(0) }, site, 0, &mut |_, _| {});
        }
        if let Some(d) = def {
            if from.iter().any(|l| lane.tags.contains(l)) { lane.tags.insert(d); } else { lane.tags.remove(&d); }
        }
        let st = &lane.st;
        let answers = objects.map(|l| {
            let mut found = Vec::new();
            cx.sp_check(st, &BTreeSet::from([l]), "call", &mut |_, m| found.push(m), None);
            let sp = found.iter().all(|m| !m.contains(&format!("_{} ", l.0)));
            let instance = |o: Own| match Ctx::owner_fact(st, l).filter(|f| *f == o).and_then(|_| Ctx::owner_instance(st, l, o)) { Some(false) => 'c', Some(true) => 'o', None => '-' };
            let instances: String = [Own::Dyn(Local(ARENAS[0])), Own::Dyn(Local(ARENAS[1])), Own::Root].map(instance).iter().collect();
            let ident = match cx.ident(&ArenaTarget::ObjectArena(l), RegionId(0), st) { Ident::Cur(_) => 'C', Ident::Old(_) => 'O', Ident::Unknown => 'U' };
            let v = st.pv.get(&l);
            let marker = v.and_then(ways).is_some_and(|v| v.iter().any(|a| a.pairs.is_none() && a.obs.is_empty()));
            format!("{}{}{instances}{ident}{}{}{}", sp as u8, Ctx::claims_unproven(st, l, h) as u8, v.is_some_and(many) as u8, marker as u8, lane.tags.contains(&l) as u8)
        });
        let hidden = [r, q, a, b].iter().any(|l| st.pv.get(l).is_some_and(many));
        out.push(format!("{seed} {step} {op} {i} {} {}", answers.join(" "), hidden as u8));
        lanes[i] = lane;
    }
    out
}

#[test]
fn lockstep() {
    let var = |k: &str| std::env::var(k).unwrap_or_else(|_| panic!("{k} is not set"));
    let (n, steps): (u64, usize) = (var("SEQUENCES").parse().unwrap(), var("STEPS").parse().unwrap());
    let (next, done) = (std::sync::atomic::AtomicU64::new(1), std::sync::Mutex::new(BTreeMap::new()));
    std::thread::scope(|s| {
        for _ in 0..16 {
            s.spawn(|| {
                let (tcx, bodies, sums) = check_src_bodies(PROGRAM);
                let body = bodies.iter().find(|b| b.name == "main").unwrap();
                loop {
                    let seed = next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    if seed > n { break }
                    // A context of its own: it numbers classes and paths as it meets them.
                    let lines = sequence(&make_ctx(body, &tcx, None, &sums), seed, steps);
                    done.lock().unwrap().insert(seed, lines);
                }
            });
        }
    });
    let lines: Vec<String> = done.into_inner().unwrap().into_values().flatten().collect();
    std::fs::write(var("OUT"), format!("{}\nEND {}\n", lines.join("\n"), lines.len())).unwrap();
}
