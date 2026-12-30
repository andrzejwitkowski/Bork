//! #570, RFC 0009 §2: `Pv::Many`. The laws of the join, what every reader makes of `Many`, and every way into it and out of it.

use super::tests::{alt, check_src_bodies, protected_holder, read_state, run_stmt, with_field_fixture, A, B};
use super::*;

const LOST: [Pv; 2] = [Pv::Many { claims: false }, Pv::Many { claims: true }];

/// What more than eight ways were before #570: one way that proves nothing.
fn marker(claims: bool) -> Pv {
    Pv::one(Alt { poison: claims, ..unproven() })
}

fn by_root() -> Root {
    Root::By(BTreeSet::from([Own::Root]))
}

fn old() -> Root {
    Root::Old(None)
}

fn statement(kind: StmtKind) -> Statement {
    Statement { span: Default::default(), node: None, kind, debug: None, region: RegionId(0) }
}

fn named(body: &Body, name: &str) -> Local {
    Local(body.locals.iter().position(|l| l.name.as_deref() == Some(name)).unwrap_or_else(|| panic!("no local `{name}`")) as u32)
}

/// Whether `more` brings in nothing that `held` does not hold, for one local; `None`: it has no entry. Written apart from `join_pv` on purpose.
pub(super) fn leq(more: Option<&Pv>, held: Option<&Pv>) -> bool {
    let claims = |v: &BTreeSet<Alt>| v.iter().any(|a| a.poison || a.pairs.as_ref().is_some_and(|m| !m.is_empty()));
    match (more, held) {
        (None, None) | (None, Some(Pv::Many { .. })) => true,
        (Some(_), None) | (Some(Pv::Many { .. }), Some(Pv::Ways(_))) => false,
        // A path that gave the local no value is a way that proves nothing.
        (None, Some(Pv::Ways(y))) => y.contains(&unproven()),
        (Some(Pv::Ways(x)), Some(Pv::Ways(y))) => x.is_subset(y),
        (Some(Pv::Ways(x)), Some(Pv::Many { claims: c })) => *c || !claims(x),
        (Some(Pv::Many { claims: x }), Some(Pv::Many { claims: y })) => *y || !x,
    }
}

// --- the join

/// Ten ways: with and without a claim, a pin, an arena, an earlier instance.
fn pool() -> Vec<Alt> {
    let r = |n: u32, r: Root| alt(&[(n, r)], &[]);
    vec![unproven(), alt(&[], &[]), alt(&[], &[1]), alt(&[], &[2]), alt(&[], &[3]), poisoned(), r(A, Root::Unrooted), r(A, old()), r(B, by_root()), alt(&[(A, by_root()), (B, old())], &[1])]
}

/// No entry, no way, one way, seven and eight neighbours of the pool, and both `Many`.
fn values() -> Vec<Option<Pv>> {
    let pool = pool();
    let some = |len: usize| (0..pool.len()).map(move |i| (i, len)).map(|(i, len)| Some((i..i + len).map(|k| pool[k % pool.len()].clone()).collect())).collect::<Vec<_>>();
    [vec![None, Some(Pv::default())], LOST.into_iter().map(Some).collect(), some(1), some(7), some(8)].concat()
}

const L: Local = Local(3);

fn joined(a: &Option<Pv>, b: &Option<Pv>) -> Option<Pv> {
    let map = |v: &Option<Pv>| v.iter().map(|v| (L, v.clone())).collect();
    join_pv(&map(a), &map(b)).remove(&L)
}

#[test]
fn the_join_is_a_semilattice_and_many_absorbs() {
    let all = values();
    for a in &all {
        assert_eq!(joined(a, a), *a, "idempotent");
        for b in &all {
            let ab = joined(a, b);
            assert_eq!(ab, joined(b, a), "commutative: {a:?} {b:?}");
            assert_eq!(leq(a.as_ref(), b.as_ref()), ab == *b, "the order: {a:?} {b:?}");
            assert!(leq(a.as_ref(), ab.as_ref()) && leq(b.as_ref(), ab.as_ref()), "an upper bound: {a:?} {b:?}");
            if let (Some(Pv::Many { .. }), other) | (other, Some(Pv::Many { .. })) = (a, b) {
                let claims = [a, b].iter().any(|v| v.as_ref().is_some_and(Pv::claims));
                assert_eq!(ab, Some(Pv::Many { claims }), "absorbed: {other:?}");
            }
            for c in &all {
                assert_eq!(joined(&ab, c), joined(a, &joined(b, c)), "associative: {a:?} {b:?} {c:?}");
            }
        }
    }
}

#[test]
fn the_join_of_whole_maps_has_the_same_laws() {
    let (all, mut rng) = (values(), 570u64);
    let mut next = |n: usize| {
        rng ^= rng << 13;
        rng ^= rng >> 7;
        rng ^= rng << 17;
        (rng % n as u64) as usize
    };
    let mut keys = BTreeSet::new();
    for _ in 0..4000 {
        let [a, b, c]: [BTreeMap<Local, Pv>; 3] = std::array::from_fn(|_| (0..4).filter_map(|l| Some((Local(l), all[next(all.len() + 8) % all.len()].clone()?))).collect());
        keys.insert([&a, &b, &c].map(|m| m.keys().copied().collect::<Vec<_>>()));
        let ab = join_pv(&a, &b);
        assert!(join_pv(&a, &a) == a && ab == join_pv(&b, &a) && join_pv(&a, &ab) == ab, "{a:?} {b:?}");
        assert_eq!(join_pv(&ab, &c), join_pv(&a, &join_pv(&b, &c)));
        assert!(a.keys().chain(b.keys()).all(|l| ab.contains_key(l)), "an entry is never lost");
    }
    assert!(keys.len() > 50, "maps with different locals");
}

/// The longest way up: ten growths from no entry and from no way, nine from one, one less if a claim comes before the limit.
#[test]
fn an_entry_grows_at_most_ten_times() {
    let rank = |v: &Option<Pv>| match v {
        None => 0,
        Some(Pv::Ways(w)) => w.len(),
        Some(Pv::Many { claims }) => MAX_ALTS + 1 + usize::from(*claims),
    };
    let all = values();
    for (a, b) in all.iter().flat_map(|a| all.iter().map(move |b| (a, b))) {
        assert!(a == b || !leq(a.as_ref(), b.as_ref()) || rank(a) < rank(b), "{a:?} is below {b:?}");
    }
    let plain = |n: u32| Some(Pv::one(alt(&[], &[n])));
    let claim = Some(Pv::one(poisoned()));
    let growths = |start: Option<Pv>, more: Vec<Option<Pv>>| {
        let (mut at, mut n) = (start, 0);
        for m in more {
            let next = joined(&at, &m);
            n += usize::from(next != at);
            at = next;
        }
        assert_eq!(at, Some(Pv::Many { claims: true }));
        n
    };
    let slow = |first: Option<Pv>| std::iter::once(first).chain((1..9).map(plain)).chain([claim.clone()]).collect::<Vec<_>>();
    // No entry joined with no way is one unproven way: neither of the two is below the other.
    assert_eq!(growths(None, slow(Some(Pv::default()))), MAX_ALTS + 2);
    assert_eq!(growths(Some(Pv::default()), slow(plain(0))), MAX_ALTS + 2);
    assert_eq!(growths(Some(Pv::one(unproven())), slow(None)), MAX_ALTS + 1);
    assert_eq!(growths(Some(Pv::default()), std::iter::once(claim.clone()).chain((0..9).map(plain)).collect()), MAX_ALTS + 1);
}

/// `x` is `Many` without a claim before a way with one arrives, in a loop: the blocks behind it are taken up again, and the claim reaches the field
/// `x` is stored into and a copy of a `Vec`.
#[test]
fn a_claim_that_comes_late_still_arrives() {
    let (x, y, z) = (Local(1), Local(2), Local(4));
    for late in [poisoned(), alt(&[(B, Root::Unrooted)], &[])] {
        let mut entry = S::default();
        entry.pv.extend([(x, (0..8).map(|n| alt(&[], &[n])).collect()), (y, Pv::one(alt(&[], &[8]))), (z, Pv::one(late.clone()))]);
        let seen = std::cell::RefCell::new(Vec::new());
        // 0 -> 1 -> 2 (`x` may be `y`, then `y` may be `z`) -> 1, and 1 -> 3.
        let sol = certify::solve(
            entry,
            &|bi| [vec![1], vec![2, 3], vec![1], vec![]][bi].iter().map(|n| BlockId(*n)).collect(),
            &|bi, st: &mut S, _| {
                if bi == 2 {
                    for (d, s) in [(x, y), (y, z)] {
                        let v = st.pv[&d].clone().join(&st.pv[&s]);
                        st.pv.insert(d, v);
                    }
                }
                if bi == 3 {
                    seen.borrow_mut().push(st.pv[&x].clone());
                }
            },
            &|bi, st| vec![Some(Cow::Borrowed(st)); [1, 2, 1, 0][bi]],
            &join,
        );
        if let Some(st) = sol.get(3) {
            seen.borrow_mut().push(st.pv[&x].clone());
        }
        let seen = seen.into_inner();
        assert!(seen.contains(&Pv::Many { claims: false }), "{late:?}: {seen:?}");
        assert_eq!(seen.last(), Some(&Pv::Many { claims: true }), "{late:?}");
    }
    with_field_fixture(|cx, holder, x, _, store| {
        for lost in LOST {
            let mut st = protected_holder(holder, &[7]);
            st.pv.insert(x, lost);
            run_stmt(cx, &mut st, store);
            assert!(st.fo_poison.contains(&(7, 0)) && st.fo.is_empty(), "a field a `Many` value was stored into is marked");
        }
    });
    // The copy is in `a_vec_copy_of_a_many_value_is_marked_by_what_it_shares`.
}

// --- the readers

fn call_with(hidden: Vec<ArenaTarget>) -> TermKind {
    TermKind::Call { callee: "g".into(), args: vec![], hidden, dest: Place::local(Local(0)), target: None, ret_borrows: vec![], vec_method: None, ret_origin: RetOrigin::Fresh }
}

/// `Many` proves nothing to anybody, exactly as the one unproven way that stood for it. An `all` over no ways would be true, and a loop over none silent.
#[test]
fn every_reader_takes_many_as_a_way_that_proves_nothing() {
    with_field_fixture(|cx, holder, x, load, _| {
        for claims in [false, true] {
            let ask = |pv: Pv, own: Own| {
                let mut st = protected_holder(holder, &[7]);
                st.f.insert(x, own);
                st.fv.insert(x, own);
                st.pv.insert(x, pv);
                let object = ArenaTarget::ObjectArena(x);
                let (mut sp, mut arena) = (Vec::new(), Vec::new());
                cx.sp_check(&st, &BTreeSet::from([x]), "call", &mut |_, m| sp.push(m), None);
                cx.arenas_ok(&st, &call_with(vec![object.clone()]), load.region, &mut |_, m| arena.push(m));
                assert!(sp.len() == 1 && sp[0].contains("has no proven protection path"), "{sp:?}");
                assert!(arena.len() == 1 && arena[0].contains("identity is not provable"), "{arena:?}");
                assert!(!Ctx::pv_consistent(&st, x, own));
                assert_eq!((Ctx::owner_fact(&st, x), Ctx::field_owner_fact(&st, x)), (None, None));
                assert_eq!((cx.ident(&object, load.region, &st), cx.ident(&ArenaTarget::Home(x), load.region, &st)), (Ident::Unknown, Ident::Unknown));
                assert_eq!((cx.cur_owner(&st, load.region, x), cx.owner_leaf(&st, &object, load.region)), (None, None));
                assert!(!cx.names_current_instance(&st, &object, load.region));
                st.f.remove(&x);
                assert!(Ctx::claims_unproven(&st, x, holder), "as a value");
                assert!(Ctx::claims_unproven(&st, holder, x), "as a holder");
                (sp, arena)
            };
            for own in [Own::Dyn(Local(A)), Own::Lex(RegionId(0)), Own::Root] {
                assert_eq!(ask(Pv::Many { claims }, own), ask(marker(claims), own), "{claims} {own:?}");
                // Stricter than the marker, and never asked: every caller asks `owner_fact` first.
                let st = S { pv: BTreeMap::from([(x, Pv::Many { claims })]), ..S::default() };
                assert_eq!(Ctx::owner_instance(&st, x, own), None);
            }
        }
    });
}

/// What the state does to a value as time goes by leaves `Many` as it is, and leaves its entry: no entry means something else (`names_current_instance`).
#[test]
fn many_does_not_age() {
    let (tcx, bodies, sums) = check_src_bodies(REFS);
    let body = bodies.iter().find(|b| b.name == "f").unwrap();
    let cx = make_ctx(body, &tcx, None, &sums);
    let (h, r) = (named(body, "h"), named(body, "r"));
    let observe = body.blocks.iter().flat_map(|b| &b.stmts).find(|s| matches!(s.kind, StmtKind::Observe { .. })).unwrap();
    for lost in LOST {
        for kind in [
            StmtKind::ArenaCreateDynamic { dst: Local(A), parent: ArenaTarget::Root, scoped: false },
            StmtKind::RegisterStrongRoot { owner: ArenaTarget::Root, arena: Local(A) },
            StmtKind::RegionExit(RegionId(0)),
            observe.kind.clone(),
        ] {
            let mut st = S::default();
            st.f.insert(h, Own::Dyn(Local(A)));
            st.pv.extend([(h, lost.clone()), (r, Pv::one(unproven()))]);
            run_stmt(&cx, &mut st, &statement(kind.clone()));
            assert_eq!(st.pv.get(&h), Some(&lost), "{kind:?}");
            assert_eq!(st.f.get(&h), Some(&Own::Dyn(Local(A))), "{kind:?}: the entry says that the instance is versioned");
            assert!(!cx.names_current_instance(&st, &ArenaTarget::ObjectArena(h), RegionId(0)));
        }
    }
}

// --- copies of references

const REFS: &str = "class N {\n    id: i32\n    peer: ArenaRef<N>\n    other: Ref<N>\n}\nfun f(r: Ref<N>, q: Ref<N>, h: N): i32 {\n    return if val x = r { x.id } else { 0 }\n}\nfun main(): i32 { return f(None, None, N(1, None, None)) }\n";

#[test]
fn a_copy_of_a_many_reference_is_many() {
    let (tcx, bodies, sums) = check_src_bodies(REFS);
    let body = bodies.iter().find(|b| b.name == "f").unwrap();
    let cx = make_ctx(body, &tcx, None, &sums);
    let (r, q, h) = (named(body, "r"), named(body, "q"), named(body, "h"));
    let (to, from) = (Place::local(r), Place::local(q));
    let copies = |to: Place, from: Place| {
        let owner = ArenaTarget::Current;
        [
            StmtKind::Ref(RefOp::Clone { dst: to.clone(), src: Operand::Copy(from.clone()) }),
            StmtKind::Ref(RefOp::MoveOut { dst: to.clone(), src: from.clone() }),
            StmtKind::Ref(RefOp::Store { slot: to.clone(), owner: owner.clone(), value: Operand::Copy(from.clone()), fresh: false, adaptive: true }),
            StmtKind::Ref(RefOp::Rehome { dst: to.clone(), owner, value: Operand::Copy(from.clone()), adaptive: true, keep: false }),
            StmtKind::Assign(to.clone(), Rvalue::Use(Operand::Copy(from.clone()))),
            StmtKind::Move { dst: to, src: from },
        ]
    };
    let after = |kind: &StmtKind, l: Local, v: &Pv| {
        let mut st = S::default();
        st.pv.insert(l, v.clone());
        run_stmt(&cx, &mut st, &statement(kind.clone()));
        st.pv[&r].clone()
    };
    let (two, one) = (Pv::from([alt(&[(A, by_root())], &[]), alt(&[(B, old())], &[])]), Pv::from([alt(&[(A, old())], &[])]));
    for lost in LOST {
        for kind in copies(to.clone(), from.clone()) {
            assert_eq!(after(&kind, q, &lost), lost, "{kind:?}");
            // Ordinary ways are merged as before: into one, with the arenas of all.
            assert_eq!(after(&kind, q, &two), Pv::from([alt(&[(A, by_root()), (B, old())], &[])]), "{kind:?}");
        }
        for kind in copies(to.clone(), to.clone()) {
            assert_eq!(after(&kind, r, &lost), lost, "onto itself: {kind:?}");
            assert_eq!((after(&kind, r, &one), after(&kind, r, &two)), (one.clone(), Pv::one(unproven())), "onto itself, as before: {kind:?}");
        }
        // Read out of a field: an `ArenaRef` goes where its holder does, an adaptive `Ref` may go anywhere. Neither is evidence against `Many`.
        let field = |i: u32| Place { local: h, proj: vec![Proj::Field(i)] };
        let ask = |i: u32, v: &Pv| cx.ref_val_pairs(&S { pv: BTreeMap::from([(h, v.clone())]), ..S::default() }, &Operand::Copy(field(i)));
        assert!(cx.contained(&field(1)), "the fixture");
        assert_eq!((ask(1, &lost), ask(2, &lost)), (lost.clone(), lost.clone()));
        assert_eq!((ask(1, &one), ask(2, &one)), (one.clone(), Pv::one(unproven())));
    }
    assert_eq!(cx.ref_val_pairs(&S::default(), &Operand::Copy(from)), Pv::one(unproven()), "no entry proves nothing");
    assert_eq!(cx.ref_val_pairs(&S::default(), &Operand::Const(Const::None)), Pv::from([alt(&[], &[])]), "an absent reference points nowhere");
}

/// The payload has a new pin. Where it lives is not known, and what the reference claimed it claims too.
#[test]
fn an_observed_many_reference_gives_a_pin_and_keeps_its_claims() {
    let (tcx, bodies, sums) = check_src_bodies(REFS);
    let body = bodies.iter().find(|b| b.name == "f").unwrap();
    let cx = make_ctx(body, &tcx, None, &sums);
    let r = named(body, "r");
    let StmtKind::Observe { obs, object, absent, .. } = body.blocks.iter().flat_map(|b| &b.stmts).find(|s| matches!(s.kind, StmtKind::Observe { .. })).unwrap().kind.clone() else { unreachable!() };
    let observe = statement(StmtKind::Observe { obs, object, absent, value: Operand::Copy(Place::local(r)) });
    for (v, pairs, poison) in [(Pv::Many { claims: false }, None, false), (Pv::Many { claims: true }, None, true), (Pv::from([alt(&[(A, old())], &[])]), Some(BTreeMap::from([(Local(A), old())])), false), (marker(true), None, false)] {
        let mut st = S::default();
        st.pv.insert(r, v.clone());
        run_stmt(&cx, &mut st, &observe);
        assert_eq!(st.pv[&object], Pv::one(Alt { pairs, obs: BTreeSet::from([Pin::Obs(obs)]), poison }), "{v:?}");
        let live = |st: &S| { let mut found = Vec::new(); cx.sp_check(st, &BTreeSet::from([object]), "call", &mut |_, m| found.push(m), None); found };
        assert_eq!(live(&st), Vec::<String>::new(), "the pin holds");
        st.obs.get_mut(&obs).unwrap().st = BTreeSet::from([ObsSt::Released]);
        assert!(!live(&st).is_empty(), "and is all there is");
    }
}

// --- `derive`

const HOWS: [Derivation; 5] = [Derivation::Alias, Derivation::Capture, Derivation::Bind, Derivation::CallDependent, Derivation::CallFresh];

/// An object `x` made of the local `from` and of these arena operands, in an arena the transfer function named (`own`). `A` has a protected root now.
fn derived(cx: &Ctx, (x, from): (Local, Local), own: Option<Own>, how: Derivation, local: Option<&Pv>, arenas: &[Input], arenas_first: bool) -> Pv {
    let mut st = S::default();
    st.rooted.insert(Local(A), Own::Root);
    st.f.extend(own.map(|o| (x, o)));
    let prev = Snap { pv: local.map(|v| (from, v.clone())).into_iter().collect(), ..Snap::default() };
    let arena = |i: &Input| match i {
        Input::Arena(i) => Input::Arena(*i),
        Input::Alts(v) => Input::Alts(v.clone()),
        Input::Unknown(l) => Input::Unknown(*l),
        Input::Local(l) => Input::Local(*l),
    };
    let mut inputs: Vec<Input> = arenas.iter().map(arena).collect();
    inputs.insert(if arenas_first { inputs.len() } else { 0 }, Input::Local(from));
    if local.is_none() {
        inputs.retain(|i| !matches!(i, Input::Local(_)));
    }
    cx.derive(&mut st, &[x], &inputs, how, &prev);
    st.pv.remove(&x).unwrap()
}

/// What is the same value stays `Many`, whatever arena is known and whatever else it is made of.
#[test]
fn a_value_made_of_a_many_value_is_many() {
    with_field_fixture(|cx, holder, x, _, _| {
        let (dynamic, lexical) = (Own::Dyn(Local(A)), Own::Lex(RegionId(0)));
        for claims in [false, true] {
            let lost = Pv::Many { claims };
            for how in [Derivation::Alias, Derivation::Capture, Derivation::CallDependent] {
                let with = |own, arenas: &[Input]| [true, false].map(|first| derived(cx, (x, holder), own, how, Some(&lost), arenas, first));
                assert_eq!(with(None, &[]), [lost.clone(), lost.clone()], "{how:?}");
                assert_eq!(with(None, &[Input::Unknown(x)]), [lost.clone(), lost.clone()], "{how:?}: with something unknown");
                assert_eq!(with(Some(lexical), &[]), [lost.clone(), lost.clone()], "{how:?}: a known arena does not decide");
                assert_eq!(with(None, &[Input::Arena(Ident::Cur(dynamic))]), [Pv::Many { claims: true }, Pv::Many { claims: true }], "{how:?}: the arena is a claim");
            }
            assert_eq!(derived(cx, (x, holder), Some(dynamic), Derivation::Alias, Some(&lost), &[], true), Pv::Many { claims: true }, "the arena of the result is a claim");
        }
        // A reference says nothing about where a value made of it lives, unless it is `Many`: then the value is too.
        let (tcx, bodies, sums) = check_src_bodies(REFS);
        let body = bodies.iter().find(|b| b.name == "f").unwrap();
        let (refs, h, r) = (make_ctx(body, &tcx, None, &sums), named(body, "h"), named(body, "r"));
        for (v, expected) in [(LOST[0].clone(), LOST[0].clone()), (LOST[1].clone(), LOST[1].clone()), (Pv::from([alt(&[(A, by_root())], &[])]), Pv::one(unproven()))] {
            assert_eq!(derived(&refs, (h, r), None, Derivation::Alias, Some(&v), &[], true), expected, "{v:?}");
        }
        // No way at all is not `Many`, and does not make it less.
        assert_eq!(derived(cx, (x, holder), None, Derivation::Alias, Some(&Pv::default()), &[], true), Pv::one(unproven()));
        assert_eq!(Pv::default().product(&LOST[1]), LOST[1]);
        // The same without `Many`: as before.
        assert_eq!(derived(cx, (x, holder), Some(dynamic), Derivation::Alias, Some(&marker(true)), &[], true), Pv::from([Alt { poison: true, ..alt(&[(A, by_root())], &[]) }, poisoned()]));
    });
}

/// `Bind` in a known arena, with no arena operand against it: a new value, with evidence of its own.
#[test]
fn a_new_value_in_a_known_arena_leaves_many() {
    with_field_fixture(|cx, holder, x, _, _| {
        let bind = |own, claims| derived(cx, (x, holder), own, Derivation::Bind, Some(&Pv::Many { claims }), &[], true);
        let marked = |a: Alt| Pv::one(Alt { poison: true, ..a });
        let dynamic = Some(Own::Dyn(Local(A)));
        // The ways that were given up may have named an earlier instance of A; its root now does not protect that one.
        assert_eq!(bind(dynamic, true), marked(alt(&[(A, old())], &[])));
        assert_eq!(bind(dynamic, false), Pv::from([alt(&[(A, by_root())], &[])]));
        assert_eq!((bind(Some(Own::Root), true), bind(Some(Own::Root), false)), (marked(alt(&[], &[])), Pv::from([alt(&[], &[])])));
        assert_eq!((bind(None, true), bind(None, false)), (Pv::Many { claims: true }, Pv::Many { claims: false }), "no arena, no evidence");
        // What it stands for: before #570 the state could hold the earlier instance next to the marker.
        let before = Pv::from([poisoned(), alt(&[(A, old())], &[])]);
        assert_eq!(derived(cx, (x, holder), dynamic, Derivation::Bind, Some(&before), &[], true), bind(dynamic, true));
        // One defined anew from something else has nothing of the old value.
        assert_eq!(derived(cx, (x, holder), dynamic, Derivation::Alias, None, &[], true), Pv::from([alt(&[(A, by_root())], &[])]));
    });
}

/// The final review of the plan: an arena operand that proves nothing takes the evidence away, so there is no way out of `Many`, a known owner or not. Every
/// claim stays, wherever it comes from, and no later join brings a way back.
#[test]
fn a_known_owner_is_no_evidence_against_an_arena_operand() {
    with_field_fixture(|cx, holder, x, _, _| {
        let against = [Input::Arena(Ident::Unknown), Input::Arena(Ident::Old(Local(A))), Input::Arena(Ident::Old(Local(B))), Input::Alts(Pv::Many { claims: false }), Input::Alts(Pv::Many { claims: true })];
        for how in HOWS {
            for own in [None, Some(Own::Dyn(Local(A))), Some(Own::Lex(RegionId(0)))] {
                for claims in [false, true] {
                    for operand in &against {
                        // `CallFresh` does not look at arguments, so there `Many` comes from an operand alone.
                        let operand_is_many = matches!(operand, Input::Alts(_));
                        if how == Derivation::CallFresh && !operand_is_many {
                            continue;
                        }
                        let from_local = claims && how != Derivation::CallFresh;
                        // An arena is a claim if the result is in it, which `Capture` and `CallDependent` do not let the owner say, or if an operand names it.
                        let of_arena = matches!(own, Some(Own::Dyn(_))) && how.arena_decides() || matches!(operand, Input::Arena(Ident::Old(_)));
                        let expected = Pv::Many { claims: from_local || of_arena || matches!(operand, Input::Alts(Pv::Many { claims: true })) };
                        for first in [true, false] {
                            let got = derived(cx, (x, holder), own, how, Some(&Pv::Many { claims }), std::slice::from_ref(operand), first);
                            assert_eq!(got, expected, "{how:?} {own:?} {claims} {first}");
                            for later in values().into_iter().flatten() {
                                assert!(matches!(got.clone().join(&later), Pv::Many { claims } if claims == (got.claims() || later.claims())));
                            }
                        }
                    }
                }
            }
        }
        // One of several inputs has the claim, at any place.
        for at in 0..3 {
            let operands: Vec<Input> = (0..3).map(|i| Input::Alts(Pv::Many { claims: i == at })).collect();
            for how in HOWS {
                for own in [None, Some(Own::Root)] {
                    assert_eq!(derived(cx, (x, holder), own, how, Some(&LOST[0]), &operands, at == 1), Pv::Many { claims: true }, "{how:?} {own:?} {at}");
                }
            }
        }
        // The operands against ordinary ways: as before.
        let unknown = derived(cx, (x, holder), Some(Own::Dyn(Local(A))), Derivation::Bind, Some(&Pv::from([alt(&[(A, by_root())], &[])])), &[Input::Arena(Ident::Unknown)], true);
        assert_eq!(unknown, Pv::one(unproven()));
        let earlier = derived(cx, (x, holder), Some(Own::Dyn(Local(A))), Derivation::Bind, None, &[Input::Arena(Ident::Old(Local(A)))], true);
        assert_eq!(earlier, Pv::from([alt(&[(A, old())], &[])]));
    });
}

// --- calls

const CALLS: &str = "class N { id: i32 }\nfun mk(n: N, i: i32): N { return N(i) }\nfun main(): i32 {\n    val a = N(1)\n    val s = \"text\"\n    val b = mk(a, 2)\n    println(s)\n    return b.id\n}\n";

/// The state after a call of `mk` that is handed these arenas, and what SP says about them. `a` is `v`; `A` was made and rooted.
fn after_call(hidden: Vec<ArenaTarget>, origin: RetOrigin, v: &Pv, in_sink: bool, argument: bool) -> (Pv, Option<Own>, Vec<String>) {
    let (tcx, bodies, mut sums) = check_src_bodies(CALLS);
    if in_sink { sums.ret_in_sink.insert("mk".into()); } else { sums.ret_in_sink.remove("mk"); }
    let mut body = bodies.iter().find(|b| b.name == "main").unwrap().clone();
    let a = named(&body, "a");
    let bi = body.blocks.iter().position(|b| matches!(&b.term, Some(Terminator { kind: TermKind::Call { callee, .. }, .. }) if callee == "mk")).unwrap();
    body.blocks[bi].stmts.clear();
    let TermKind::Call { args, hidden: h, dest, ret_origin, .. } = &mut body.blocks[bi].term.as_mut().unwrap().kind else { unreachable!() };
    if !argument {
        args[0] = Operand::Const(Const::None);
    }
    // `a` stands for the object the arenas are named by.
    *h = hidden.into_iter().map(|t| match t {
        ArenaTarget::ObjectArena(_) => ArenaTarget::ObjectArena(a),
        ArenaTarget::Home(_) => ArenaTarget::Home(a),
        t => t,
    }).collect();
    *ret_origin = origin;
    let dest = dest.local;
    let term = body.blocks[bi].term.clone().unwrap();
    let cx = make_ctx(&body, &tcx, None, &sums);
    let mut st = S::default();
    st.rooted.insert(Local(A), Own::Root);
    st.f.insert(a, Own::Dyn(Local(A)));
    st.pv.insert(a, v.clone());
    let mut sp = Vec::new();
    cx.arenas_ok(&st, &term.kind, term.region, &mut |_, m| sp.push(m));
    cx.block(bi, &mut st, &mut |_, _| {});
    (st.pv[&dest].clone(), st.f.get(&dest).copied(), sp)
}

/// #571: `placed` says the object is in the arena of its recorded owner, which takes a proof. A claimed `Fresh` is none.
#[test]
fn a_claimed_fresh_result_is_not_placed() {
    let (tcx, bodies, sums) = check_src_bodies(CALLS);
    let mut body = bodies.iter().find(|b| b.name == "main").unwrap().clone();
    let bi = body.blocks.iter().position(|b| matches!(&b.term, Some(Terminator { kind: TermKind::Call { callee, .. }, .. }) if callee == "mk")).unwrap();
    body.blocks[bi].stmts.clear();
    let TermKind::Call { args, hidden, dest, ret_origin, .. } = &mut body.blocks[bi].term.as_mut().unwrap().kind else { unreachable!() };
    args[0] = Operand::Const(Const::None);
    (*hidden, *ret_origin) = (vec![ArenaTarget::Fresh(A)], RetOrigin::Fresh);
    let dest = dest.local;
    let cx = make_ctx(&body, &tcx, None, &sums);
    let mut st = S::default();
    st.rooted.insert(Local(A), Own::Root);
    cx.block(bi, &mut st, &mut |_, _| {});
    // One owner is recorded, so this is the branch that decides `placed`.
    assert_eq!(st.f.get(&dest), Some(&Own::Dyn(Local(A))));
    assert!(!st.placed.contains(&dest), "{:?}", st.placed);
}

/// The arena of a `Many` object, handed to a call as `Home` or `ObjectArena`: the result has no root, no instance, no static storage, and keeps the claims,
/// also if the callee puts its result into another operand that is known (`ret_in_sink`), made again or not.
#[test]
fn a_result_in_the_arena_of_a_many_object_is_many() {
    let nine: Pv = (0..9).map(|n| BTreeMap::from([(L, Pv::from([alt(&[(100 + n, by_root())], &[])]))])).reduce(|a, b| join_pv(&a, &b)).unwrap().remove(&L).unwrap();
    assert_eq!(nine, Pv::Many { claims: true }, "nine branches");
    let (object, home, known) = (ArenaTarget::ObjectArena(L), ArenaTarget::Home(L), ArenaTarget::Fresh(A));
    // As the verifier stands, the claim is not honoured (#571).
    for lost in LOST {
        let judged = |origin| after_call(vec![ArenaTarget::Current, known.clone()], origin, &lost, true, true);
        assert_eq!(judged(RetOrigin::Fresh), judged(RetOrigin::Unknown));
    }
    // Synthetic premise, not a fact: from here the claim counts as proven (#576 has to prove it).
    let _proven = AssumeFreshProven::new();
    for lost in LOST {
        for operand in [&object, &home] {
            for origin in [RetOrigin::Fresh, RetOrigin::Unknown] {
                let (pv, own, sp) = after_call(vec![ArenaTarget::Current, operand.clone()], origin, &lost, true, false);
                // The other operand, `Current`, is lexical: it is no claim.
                assert_eq!((pv, own), (lost.clone(), None), "{operand:?} {origin:?}");
                assert!(sp.iter().any(|m| m.contains("identity is not provable")), "{sp:?}");
                // No compiler makes this one: the sink is known, the first operand is not.
                let (pv, own, sp) = after_call(vec![operand.clone(), known.clone()], origin, &lost, true, false);
                assert_eq!(own, Some(Own::Dyn(Local(A))), "the owner is known");
                assert_eq!(pv, Pv::Many { claims: true }, "and proves nothing: {operand:?} {origin:?}");
                assert!(!sp.is_empty());
            }
        }
        // An ordinary argument of a callee that made its result itself says nothing about it: that is what `RetOrigin::Fresh` claims (#571).
        let (pv, _, sp) = after_call(vec![ArenaTarget::Current, known.clone()], RetOrigin::Fresh, &lost, true, true);
        assert_eq!((pv, sp), (Pv::from([alt(&[(A, by_root())], &[])]), vec![]));
        let (pv, ..) = after_call(vec![ArenaTarget::Current, known.clone()], RetOrigin::Unknown, &lost, true, true);
        assert_eq!(pv, Pv::Many { claims: true }, "one that may be the argument is as unknown as the argument");
    }
    // The current instance and an earlier one, named by an object with few ways: as before.
    let of = |root: Root| after_call(vec![ArenaTarget::Current, object.clone()], RetOrigin::Fresh, &Pv::from([alt(&[(A, root)], &[])]), true, false);
    assert_eq!(of(by_root()).0, Pv::from([alt(&[(A, by_root())], &[])]));
    assert_eq!(of(old()).0, Pv::from([alt(&[(A, old())], &[])]));
    assert_eq!(after_call(vec![ArenaTarget::Current, object.clone()], RetOrigin::Fresh, &marker(true), true, false).0, Pv::one(unproven()), "an ordinary unproven way loses its mark here, as before");
}

/// Text has no arena of its own: `Home` names the one it was declared in, a fact of the body and not of its provenance.
#[test]
fn the_home_of_a_text_is_lexical_whatever_its_ways() {
    let (tcx, bodies, sums) = check_src_bodies(CALLS);
    let body = bodies.iter().find(|b| b.name == "main").unwrap();
    let (cx, s) = (make_ctx(body, &tcx, None, &sums), named(body, "s"));
    for lost in LOST {
        let st = S { pv: BTreeMap::from([(s, lost)]), ..S::default() };
        assert_eq!(cx.ident(&ArenaTarget::Home(s), RegionId(0), &st), Ident::Cur(cx.eff(body.local(s).unwrap().region)));
    }
}

// --- bindings of a match

/// A binding is the handle it was matched out of (`lower.rs` loads it), not something new in the arena of the region.
#[test]
fn a_binding_matched_out_of_a_many_value_is_many() {
    let (tcx, bodies, sums) = check_src_bodies("class N { id: i32 }\nenum E { One(n: N), Two }\nfun f(e: &E): i32 {\n    return when e {\n        One(n) => { n.id }\n        Two => { 0 }\n    }\n}\nfun main(): i32 {\n    val e = E.One(N(1))\n    return f(&e)\n}\n");
    let body = bodies.iter().find(|b| b.name == "f").unwrap();
    let cx = make_ctx(body, &tcx, None, &sums);
    let (bi, scrutinee, bound) = body.blocks.iter().enumerate().find_map(|(i, b)| match &b.term.as_ref()?.kind {
        TermKind::Match { scrutinee, arms } => Some((i, scrutinee.local, arms.iter().flat_map(|a| &a.bindings).next()?.0)),
        _ => None,
    }).unwrap();
    let after = |v: Pv| {
        let mut st = S::default();
        st.pv.insert(scrutinee, v);
        cx.block(bi, &mut st, &mut |_, _| {});
        assert!(!matches!(st.f.get(&bound), Some(Own::Dyn(_))), "a match names no dynamic arena");
        st.pv[&bound].clone()
    };
    for lost in LOST {
        assert_eq!(after(lost.clone()), lost);
    }
    // Ordinary ways: as before.
    assert_eq!((after(marker(false)), after(marker(true))), (Pv::from([alt(&[], &[])]), Pv::one(Alt { poison: true, ..alt(&[], &[]) })));
}

// --- copies of a `Vec`

const VECS: &str = "class Item { n: i32 }\nclass Holder { plain: Vec<i32> }\nfun main(): i32 {\n    val a = Vec::<i32>()\n    val b = Vec::<i32>()\n    val c = Vec::<i32>()\n    val d = Vec::<i32>()\n    val h = Holder(Vec::<i32>())\n    val i = Item(1)\n    return a.len() + b.len() + c.len() + d.len() + h.plain.len() + i.n\n}\n";

/// A copy has a new header and buffer in the arena it names, so that arena and its root are evidence; the elements it shares may be anywhere.
#[test]
fn a_vec_copy_of_a_many_value_is_marked_by_what_it_shares() {
    let (mut tcx, bodies, sums) = check_src_bodies(VECS);
    let mut body = bodies.iter().find(|b| b.name == "main").unwrap().clone();
    let [a, b, c, d, h, item] = ["a", "b", "c", "d", "h", "i"].map(|n| named(&body, n));
    // No program has a `Vec` of class handles today, the MIR can: `c` and `d` are two.
    let TyData::Class(vec, _) = tcx.data(body.locals[c.0 as usize].ty).clone() else { unreachable!() };
    let element = tcx.deref_ty(body.locals[item.0 as usize].ty);
    let of_items = tcx.add(TyData::Class(vec, vec![element]));
    for l in [c, d] {
        body.locals[l.0 as usize].ty = of_items;
    }
    let cx = make_ctx(&body, &tcx, None, &sums);
    let field = |i: u32| Place { local: h, proj: vec![Proj::Field(i)] };
    let copy = |dst: Local, src: Place, arena: ArenaTarget, ways: &[(Local, &Pv)]| {
        let mut st = S::default();
        st.rooted.insert(Local(A), Own::Root);
        // The field holds a value whose owner is proven, so only the holder can spoil it.
        st.pts.insert(h, BTreeSet::from([7]));
        st.fo.insert((7, 0), Own::Root);
        st.pv.extend(ways.iter().map(|(l, v)| (*l, (*v).clone())));
        run_stmt(&cx, &mut st, &statement(StmtKind::CopyInto { dst: Place::local(dst), src, arena }));
        st.pv[&dst].clone()
    };
    let in_a = |poison| Pv::one(Alt { poison, ..alt(&[(A, by_root())], &[]) });
    let clean = Pv::from([alt(&[], &[])]);
    for claims in [false, true] {
        let lost = Pv::Many { claims };
        for v in [&lost, &marker(claims)] {
            let into_a = |dst, src: Place, l| copy(dst, src, ArenaTarget::Fresh(A), &[(l, v)]);
            assert_eq!(into_a(b, Place::local(a), a), in_a(claims), "nothing is shared: {v:?}");
            assert_eq!(into_a(d, Place::local(c), c), in_a(true), "objects of an unproven source are: {v:?}");
            assert_eq!(into_a(b, field(0), h), in_a(claims), "out of a field: {v:?}");
        }
        assert_eq!(copy(d, Place::local(c), ArenaTarget::Fresh(A), &[(c, &clean)]), in_a(false), "a proven source");
        // Into the arena of a `Many` object: no evidence where it is.
        for arena in [ArenaTarget::ObjectArena(h), ArenaTarget::Home(h)] {
            assert_eq!(copy(b, Place::local(a), arena.clone(), &[(a, &clean), (h, &lost)]), lost, "{arena:?}");
            assert_eq!(copy(d, Place::local(c), arena.clone(), &[(c, &lost), (h, &lost)]), Pv::Many { claims: true }, "{arena:?}: marked");
        }
    }
}

// --- fields read through a `Many` holder

/// The proof is that of the field (`fo`). Without a valid one, of the current instance, the value stays `Many`, with the claims of the holder and of the
/// field, and no later join gives it a way. Nothing of the holder ever comes back: no pin, no root, no instance.
#[test]
fn a_field_read_through_a_many_holder_has_the_evidence_of_the_field_alone() {
    with_field_fixture(|cx, holder, x, load, _| {
        for lost in LOST {
            // The field owner, whether it is of an earlier instance, and the arenas with a root. Slot 9 pins the arena of the value.
            let read = |cx: &Ctx, owner: Own, old: bool, rooted: &[u32], change: &dyn Fn(&mut S)| {
                let mut st = read_state(holder, vec![], owner, old, rooted);
                st.pv.insert(holder, lost.clone());
                change(&mut st);
                run_stmt(cx, &mut st, load);
                let mut found = Vec::new();
                cx.sp_check(&st, &BTreeSet::from([x]), "call", &mut |_, m| found.push(m), None);
                (st.pv[&x].clone(), found.is_empty())
            };
            let b = Own::Dyn(Local(B));
            let one = |r: Root| Pv::from([alt(&[(B, r)], &[])]);
            let claims = Pv::Many { claims: true };
            assert_eq!(read(cx, b, false, &[B], &|_| {}), (one(by_root()), true), "a valid proof and a living root");
            assert_eq!(read(cx, Own::Root, false, &[], &|_| {}), (Pv::from([alt(&[], &[])]), true), "an arena that is never freed");
            // The pin of the holder is that of the arena of the value here, and still not inherited: `Many` does not say which instance it pinned.
            assert_eq!(read(cx, b, false, &[], &|_| {}), (one(Root::Unrooted), false), "no root");
            assert_eq!(read(cx, b, true, &[B], &|_| {}), (claims.clone(), false), "an earlier instance");
            assert_eq!(read(cx, b, false, &[B], &|st| { st.fo.clear(); }), (lost.clone(), false), "no proof");
            assert_eq!(read(cx, b, false, &[B], &|st| { st.fo_poison.insert((7, 0)); }), (claims.clone(), false), "a marked field");
            assert_eq!(read(cx, b, false, &[B], &|st| { st.fo.clear(); st.fo_poison_all = true; }), (claims.clone(), false), "every field may be marked");
            assert_eq!(read(cx, b, false, &[B], &|st| { st.fo.clear(); st.fo_poison_closure = true; }), (claims.clone(), false), "a closure may have marked it");
            for later in values().into_iter().flatten() {
                let (read, _) = read(cx, b, false, &[B], &|st| { st.fo.clear(); });
                assert!(matches!(read.join(&later), Pv::Many { .. }), "a way comes back: {later:?}");
            }
            // A field that only ever holds what is in the arena of its holder is where the holder is: not known.
            let mut sums = Summaries::default();
            sums.contained_fields.insert(FieldId { class: "Parent".into(), index: 0 });
            let contained = make_ctx(cx.body, cx.tcx, None, &sums);
            assert_eq!(read(&contained, b, false, &[B], &|st| { st.fo.clear(); }), (lost.clone(), false), "contained");
        }
        // Without `Many`: as before.
        let ordinary = |change: &dyn Fn(&mut S), old: bool| {
            let mut st = read_state(holder, vec![alt(&[(A, by_root())], &[])], Own::Dyn(Local(B)), old, &[B]);
            change(&mut st);
            run_stmt(cx, &mut st, load);
            st.pv[&x].clone()
        };
        assert_eq!((ordinary(&|st| { st.fo.clear(); }, false), ordinary(&|st| { st.fo_poison.insert((7, 0)); }, false), ordinary(&|_| {}, true)), (Pv::one(unproven()), Pv::one(poisoned()), Pv::from([alt(&[(B, old())], &[])])));
        // The same holder with one way that is the current instance hands its pin on: what `Many` must not do.
        let mut st = read_state(holder, vec![alt(&[(B, Root::Unrooted)], &[9])], Own::Dyn(Local(B)), false, &[]);
        run_stmt(cx, &mut st, load);
        assert_eq!(st.pv[&x], Pv::from([alt(&[(B, Root::Unrooted)], &[9])]));
    });
}

// --- reads that go through more than one object

/// `x = q.p.child`, `x = w.q.p.child`, `y = x.next.next`, an enum two fields deep, and a callee that takes an object.
const DEEP: &str = "class C { n: i32 }\nclass P { child: C }\nclass Q { p: P }\nclass W { q: Q }\nclass L {\n    next: C\n    more: P\n}\nenum E { One(c: C), Two }\nclass H { e: E }\nclass K { h: H }\nfun mk(c: C, i: i32): C { return C(i) }\n\
fun main(): i32 {\n    val x = C(1)\n    val p = P(C(2))\n    val q = Q(P(C(3)))\n    val w = W(Q(P(C(4))))\n    val k = K(H(E.One(C(5))))\n    val a = C(6)\n    val b = mk(a, 7)\n    return x.n + p.child.n + q.p.child.n + w.q.p.child.n + b.n\n}\n";

fn deep(l: Local, fields: usize) -> Place {
    Place { local: l, proj: vec![Proj::Field(0); fields] }
}

/// The contract of #570, for a read of any depth. `Many` stays, with its claims, where nothing of its own proves the value. Ordinary ways give the value nothing of
/// their protection as soon as the read leaves the object they are about, as before. A proven field is evidence, one deep: there is none to be had further down.
#[test]
fn a_read_of_any_depth_through_a_many_holder_is_many() {
    let (tcx, bodies, _) = check_src_bodies(DEEP);
    // Without the proof over the whole program that a field holds only what is in the arena of its holder: that one is evidence of its own.
    let sums = Summaries::default();
    let body = bodies.iter().find(|b| b.name == "main").unwrap();
    let cx = make_ctx(body, &tcx, None, &sums);
    let [x, p, q, w] = ["x", "p", "q", "w"].map(|n| named(body, n));
    let read = |holder: Local, depth: usize, v: Option<&Pv>, field: Option<Own>| {
        let mut st = S::default();
        st.rooted.extend([(Local(A), Own::Root), (Local(B), Own::Root)]);
        st.pts.insert(holder, BTreeSet::from([7]));
        st.fo.extend(field.map(|o| ((7, 0), o)));
        st.pv.extend(v.map(|v| (holder, v.clone())));
        st.obs.insert(Local(9), Obs { born: BTreeSet::from([RegionId(0)]), target: BTreeSet::from([Own::Dyn(Local(A))]), st: BTreeSet::from([ObsSt::Pinned]) });
        run_stmt(&cx, &mut st, &statement(StmtKind::Assign(Place::local(x), Rvalue::Use(Operand::Copy(deep(holder, depth))))));
        let mut found = Vec::new();
        cx.sp_check(&st, &BTreeSet::from([x]), "call", &mut |_, m| found.push(m), None);
        (st.pv[&x].clone(), found.is_empty())
    };
    assert_eq!([(p, 1), (q, 2), (w, 3)].map(|(h, d)| cx.contained(&deep(h, d))), [true, false, false], "the fixture");
    let safe = Pv::from([alt(&[(A, by_root())], &[9])]);
    for (holder, depth) in [(p, 1), (q, 2), (w, 3)] {
        for lost in LOST {
            assert_eq!(read(holder, depth, Some(&lost), None), (lost.clone(), false), "{depth} deep, nothing proven");
        }
        // A holder with ways, one that proves nothing, and one nobody knows: nothing of theirs comes with the value.
        for v in [Some(&safe), Some(&marker(true)), None] {
            assert_eq!(read(holder, depth, v, None), (Pv::one(unproven()), false), "{depth} deep, {v:?}");
        }
        // The owner of the first field says where the first object is. That is the value itself one deep, and not further down.
        let own = Some(Own::Dyn(Local(B)));
        for lost in LOST {
            let expected = if depth == 1 { (Pv::from([alt(&[(B, by_root())], &[])]), true) } else { (lost.clone(), false) };
            assert_eq!(read(holder, depth, Some(&lost), own), expected, "{depth} deep, the first field is proven");
        }
    }
}

/// `x = x.p.child` in place: the holder is read before the value takes its place.
#[test]
fn a_deep_read_into_its_own_holder_is_many() {
    let (mut tcx, bodies, sums) = check_src_bodies(DEEP);
    let mut body = bodies.iter().find(|b| b.name == "main").unwrap().clone();
    let (x, q) = (named(&body, "x"), named(&body, "q"));
    let _ = &mut tcx;
    // One local of the type of the holder on both sides; what the field is typed as does not matter to the provenance.
    body.locals[x.0 as usize].ty = body.locals[q.0 as usize].ty;
    let cx = make_ctx(&body, &tcx, None, &sums);
    for lost in LOST {
        let mut st = S::default();
        st.pv.insert(x, lost.clone());
        run_stmt(&cx, &mut st, &statement(StmtKind::Assign(Place::local(x), Rvalue::Use(Operand::Copy(deep(x, 2))))));
        assert_eq!(st.pv.get(&x), Some(&lost));
    }
}

/// What is made of a deep read: `derive` in every category. An argument of a callee that made its result itself does not count, whether it is an object or read out of one.
#[test]
fn a_deep_read_counts_as_the_object_it_came_out_of() {
    with_field_fixture(|cx, holder, x, _, _| {
        for lost in LOST {
            let claims = lost.claims();
            for how in HOWS {
                for own in [None, Some(Own::Dyn(Local(A))), Some(Own::Root)] {
                    let of = |input: Input, v: &Pv| {
                        let mut st = S::default();
                        st.rooted.insert(Local(A), Own::Root);
                        st.f.extend(own.map(|o| (x, o)));
                        let prev = Snap { pv: BTreeMap::from([(holder, v.clone())]), ..Snap::default() };
                        cx.derive(&mut st, &[x], &[input], how, &prev);
                        st.pv.remove(&x).unwrap()
                    };
                    assert_eq!(of(Input::Unknown(holder), &lost), of(Input::Local(holder), &lost), "{how:?} {own:?} {claims}");
                    // Of ordinary ways a deep read has nothing: the same as of a holder nobody knows.
                    assert_eq!(of(Input::Unknown(holder), &Pv::from([alt(&[(A, by_root())], &[9])])), of(Input::Unknown(holder), &Pv::default()), "{how:?} {own:?}");
                }
            }
        }
    });
    let (tcx, bodies, mut sums) = check_src_bodies(DEEP);
    sums.ret_in_sink.insert("mk".into());
    let mut body = bodies.iter().find(|b| b.name == "main").unwrap().clone();
    let q = named(&body, "q");
    let bi = body.blocks.iter().position(|b| matches!(&b.term, Some(Terminator { kind: TermKind::Call { callee, .. }, .. }) if callee == "mk")).unwrap();
    body.blocks[bi].stmts.clear();
    // As the verifier stands, the claim is not honoured (#571).
    for lost in LOST {
        let mut claimed = body.clone();
        let TermKind::Call { args, hidden, dest, ret_origin, .. } = &mut claimed.blocks[bi].term.as_mut().unwrap().kind else { unreachable!() };
        (args[0], *hidden, *ret_origin) = (Operand::Copy(deep(q, 2)), vec![ArenaTarget::Current, ArenaTarget::Fresh(A)], RetOrigin::Fresh);
        let dest = dest.local;
        let cx = make_ctx(&claimed, &tcx, None, &sums);
        let mut st = S::default();
        st.rooted.insert(Local(A), Own::Root);
        st.pv.insert(q, lost);
        cx.block(bi, &mut st, &mut |_, _| {});
        assert_eq!(st.pv[&dest], Pv::Many { claims: true });
    }
    // Synthetic premise, not a fact: from here the claim counts as proven (#576 has to prove it).
    let _proven = AssumeFreshProven::new();
    for (origin, fresh) in [(RetOrigin::Fresh, true), (RetOrigin::Unknown, false)] {
        let mut body = body.clone();
        let TermKind::Call { args, hidden, dest, ret_origin, .. } = &mut body.blocks[bi].term.as_mut().unwrap().kind else { unreachable!() };
        (args[0], *hidden, *ret_origin) = (Operand::Copy(deep(q, 2)), vec![ArenaTarget::Current, ArenaTarget::Fresh(A)], origin);
        let dest = dest.local;
        let cx = make_ctx(&body, &tcx, None, &sums);
        for lost in LOST {
            let mut st = S::default();
            st.rooted.insert(Local(A), Own::Root);
            st.pv.insert(q, lost);
            cx.block(bi, &mut st, &mut |_, _| {});
            assert_eq!(st.pv[&dest], if fresh { Pv::from([alt(&[(A, by_root())], &[])]) } else { Pv::Many { claims: true } }, "{origin:?}");
        }
    }
}

/// `when k.h.e { One(c) => .. }`: the binding is a handle out of an object two fields deep.
#[test]
fn a_binding_matched_deep_in_a_many_holder_is_many() {
    let (tcx, bodies, sums) = check_src_bodies("class C { n: i32 }\nenum E { One(c: C), Two }\nclass H { e: E }\nclass K { h: H }\nfun f(k: K): i32 {\n    return when k.h.e {\n        One(c) => { c.n }\n        Two => { 0 }\n    }\n}\nfun main(): i32 { return f(K(H(E.One(C(1))))) }\n");
    let mut body = bodies.iter().find(|b| b.name == "f").unwrap().clone();
    let k = named(&body, "k");
    let (bi, bound) = body.blocks.iter().enumerate().find_map(|(i, b)| match &b.term.as_ref()?.kind {
        TermKind::Match { arms, .. } => Some((i, arms.iter().flat_map(|a| &a.bindings).next()?.0)),
        _ => None,
    }).unwrap();
    // The builder may match a copy; here the place itself is matched.
    let TermKind::Match { scrutinee, arms } = &mut body.blocks[bi].term.as_mut().unwrap().kind else { unreachable!() };
    let old = scrutinee.clone();
    *scrutinee = deep(k, 2);
    for (_, from) in arms.iter_mut().flat_map(|a| &mut a.bindings) {
        assert_eq!(from.local, old.local);
        *from = Place { local: k, proj: deep(k, 2).proj.into_iter().chain(from.proj[old.proj.len()..].iter().cloned()).collect() };
    }
    let cx = make_ctx(&body, &tcx, None, &sums);
    let after = |v: Pv| {
        let mut st = S::default();
        st.pv.insert(k, v);
        cx.block(bi, &mut st, &mut |_, _| {});
        st.pv[&bound].clone()
    };
    for lost in LOST {
        assert_eq!(after(lost.clone()), lost);
    }
    assert_eq!(after(marker(false)), Pv::from([alt(&[], &[])]), "ordinary ways: as before");
}

/// References out of a field, of any depth, and an observation of a field itself, which no compiler makes: it clones the reference first.
#[test]
fn a_reference_deep_in_a_many_holder_keeps_its_claims() {
    let (tcx, bodies, sums) = check_src_bodies("class N { id: i32 }\nclass P { r: ArenaRef<N> }\nclass Q { p: P }\nfun f(q: Q, h: P): i32 {\n    val a = if val x = h.r { x.id } else { 0 }\n    val b = if val y = q.p.r { y.id } else { 0 }\n    return a + b\n}\nfun main(): i32 { return f(Q(P(None)), P(None)) }\n");
    let body = bodies.iter().find(|b| b.name == "f").unwrap();
    let cx = make_ctx(body, &tcx, None, &sums);
    let StmtKind::Observe { obs, object, absent, .. } = body.blocks.iter().flat_map(|b| &b.stmts).find(|s| matches!(s.kind, StmtKind::Observe { .. })).unwrap().kind.clone() else { unreachable!() };
    for (holder, depth) in [(named(body, "h"), 1), (named(body, "q"), 2)] {
        let from = Operand::Copy(deep(holder, depth));
        let observed = |v: &Pv| {
            let mut st = S { pv: BTreeMap::from([(holder, v.clone())]), ..S::default() };
            assert_eq!(cx.ref_val_pairs(&st, &from).claims(), v.claims() && (depth == 1 || matches!(v, Pv::Many { .. })), "{depth} {v:?}");
            run_stmt(&cx, &mut st, &statement(StmtKind::Observe { obs, object, absent, value: from.clone() }));
            st.pv[&object].clone()
        };
        let pinned = |poison| Pv::one(Alt { pairs: None, obs: BTreeSet::from([Pin::Obs(obs)]), poison });
        for lost in LOST {
            assert_eq!(cx.ref_val_pairs(&S { pv: BTreeMap::from([(holder, lost.clone())]), ..S::default() }, &from), lost, "{depth}");
            assert_eq!(observed(&lost), pinned(lost.claims()), "{depth}");
        }
        assert_eq!(observed(&Pv::from([alt(&[(A, by_root())], &[])])), pinned(false), "{depth}: ordinary ways, as before");
    }
}

/// The domain and its join are what they were, so an entry still grows ten times at most and `pv` ends, whatever a read makes of its holder. This read is monotone besides: a holder
/// that knows less gives a value that knows no more. And in a loop a claim that reaches the holder late arrives at the value.
#[test]
fn a_deep_read_is_monotone_and_ends_in_a_loop() {
    let (tcx, bodies, sums) = check_src_bodies(DEEP);
    let body = bodies.iter().find(|b| b.name == "main").unwrap();
    let cx = make_ctx(body, &tcx, None, &sums);
    let [x, a, q, w] = ["x", "a", "q", "w"].map(|n| named(body, n));
    let read = |st: &mut S, holder: Local, depth: usize| drop(run_stmt(&cx, st, &statement(StmtKind::Assign(Place::local(x), Rvalue::Use(Operand::Copy(deep(holder, depth)))))));
    let all = values();
    for (holder, depth) in [(q, 2), (w, 3)] {
        let made: Vec<Pv> = all.iter().map(|v| {
            let mut st = S { pv: v.iter().map(|v| (holder, v.clone())).collect(), ..S::default() };
            read(&mut st, holder, depth);
            st.pv[&x].clone()
        }).collect();
        for (v, of_v) in all.iter().zip(&made) {
            for (u, of_u) in all.iter().zip(&made) {
                assert!(!leq(v.as_ref(), u.as_ref()) || leq(Some(of_v), Some(of_u)), "{depth}: {v:?} is below {u:?}, {of_v:?} is not below {of_u:?}");
            }
        }
    }
    // 0 -> 1 -> 2 -> 1, 1 -> 3. In the loop `x` is read out of `q`, which may then be `a`, and `a` may be `w`: `q` has its ninth way in the first round and a claim in the second.
    let mut entry = S::default();
    entry.pv.extend([(q, (0..8).map(|n| alt(&[], &[n])).collect()), (a, Pv::one(alt(&[], &[8]))), (w, Pv::one(alt(&[(B, by_root())], &[]))), (x, Pv::one(unproven()))]);
    let (visits, last) = (std::cell::Cell::new(0), std::cell::RefCell::new(Vec::new()));
    let sol = certify::solve(
        entry,
        &|bi| [vec![1], vec![2, 3], vec![1], vec![]][bi].iter().map(|n| BlockId(*n)).collect(),
        &|bi, st: &mut S, _| {
            visits.set(visits.get() + 1);
            assert!(visits.get() < 200, "no end");
            if bi == 2 {
                read(st, q, 2);
                for (d, s) in [(q, a), (a, w)] {
                    let v = st.pv[&d].clone().join(&st.pv[&s]);
                    st.pv.insert(d, v);
                }
            }
            if bi == 3 {
                last.borrow_mut().push(st.pv[&x].clone());
            }
        },
        &|bi, st| vec![Some(Cow::Borrowed(st)); [1, 2, 1, 0][bi]],
        &join,
    );
    if let Some(st) = sol.get(3) {
        last.borrow_mut().push(st.pv[&x].clone());
    }
    let last = last.into_inner();
    assert!(last.contains(&Pv::Many { claims: false }) && last.last() == Some(&Pv::Many { claims: true }), "{last:?}");
}
