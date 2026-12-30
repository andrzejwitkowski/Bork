//! #467: the contracts of calls (`calls.rs`): the join of effects and the owner proof.

use super::calls::*;
use super::storage::Store;
use super::{BufKey, Local, Own};
use std::collections::{BTreeMap, BTreeSet};

fn site(n: u32) -> Store {
    Store::Known(BufKey::Site(n))
}

fn field(class: u32) -> Store {
    Store::Known(BufKey::Field { base: Local(1), class, path: 0, nested: false })
}

fn effects(requires: &[((usize, usize), OwnerReq)], relocates: &[usize], fields: FieldGrowth) -> BufEffects {
    BufEffects { requires: requires.iter().copied().collect::<BTreeMap<_, _>>(), relocates: relocates.iter().copied().collect(), fields, adapts: BTreeSet::new() }
}

fn joined(a: &BufEffects, b: &BufEffects) -> BufEffects {
    let mut j = a.clone();
    j.join(b);
    j
}

#[test]
fn a_strict_requirement_wins_in_either_order() {
    let (allow, strict) = (effects(&[((1, 0), OwnerReq::AllowEmpty)], &[], FieldGrowth::NoGrowth), effects(&[((1, 0), OwnerReq::Strict)], &[], FieldGrowth::NoGrowth));
    assert_eq!(joined(&allow, &strict).requires[&(1, 0)], OwnerReq::Strict);
    assert_eq!(joined(&strict, &allow).requires[&(1, 0)], OwnerReq::Strict);
}

#[test]
fn requirements_are_keyed_by_both_argument_positions() {
    let a = effects(&[((1, 0), OwnerReq::Strict)], &[], FieldGrowth::NoGrowth);
    let b = effects(&[((2, 0), OwnerReq::AllowEmpty)], &[], FieldGrowth::NoGrowth);
    let c = effects(&[((0, 1), OwnerReq::AllowEmpty)], &[], FieldGrowth::NoGrowth);
    let j = joined(&joined(&a, &b), &c);
    assert_eq!(j.requires.len(), 3, "(1, 0), (2, 0) and (0, 1) are three requirements");
    assert_eq!(j.requires[&(1, 0)], OwnerReq::Strict, "(2, 0) does not weaken (1, 0)");
    assert_eq!(j.requires[&(2, 0)], OwnerReq::AllowEmpty);
    assert_eq!(j.requires[&(0, 1)], OwnerReq::AllowEmpty, "(0, 1) is not (1, 0)");
}

#[test]
fn effects_join_preserves_all_relocations() {
    let a = effects(&[], &[1], FieldGrowth::NoGrowth);
    let b = effects(&[], &[0, 2], FieldGrowth::NoGrowth);
    assert_eq!(joined(&a, &b).relocates, BTreeSet::from([0, 1, 2]));
    assert_eq!(joined(&b, &a).relocates, BTreeSet::from([0, 1, 2]));
}

#[test]
fn field_growth_join_keeps_the_strongest_effect() {
    use FieldGrowth::*;
    for (x, y, want) in [(NoGrowth, Rebound, Rebound), (Rebound, Unknown, Unknown), (NoGrowth, Unknown, Unknown), (Rebound, Rebound, Rebound), (NoGrowth, NoGrowth, NoGrowth)] {
        assert_eq!(joined(&effects(&[], &[], x), &effects(&[], &[], y)).fields, want, "{x:?} then {y:?}");
        assert_eq!(joined(&effects(&[], &[], y), &effects(&[], &[], x)).fields, want, "{y:?} then {x:?}");
    }
    assert!(NoGrowth < Rebound && Rebound < Unknown && OwnerReq::AllowEmpty < OwnerReq::Strict);
}

// --- the owner proof (RFC 0008 5.5 table) ---

const OWNER: Option<Own> = Some(Own::Dyn(Local(7)));
const OTHER: Option<Own> = Some(Own::Dyn(Local(8)));

fn prove(alts: &[Store], owner: Option<Own>, target: Option<Own>, req: OwnerReq) -> Result<(), OwnerReqFailure> {
    prove_owner(&alts.iter().copied().collect(), owner, target, req)
}

fn both(alts: &[Store], owner: Option<Own>, target: Option<Own>) -> (Result<(), OwnerReqFailure>, Result<(), OwnerReqFailure>) {
    (prove(alts, owner, target, OwnerReq::AllowEmpty), prove(alts, owner, target, OwnerReq::Strict))
}

#[test]
fn the_owner_matrix() {
    use OwnerReqFailure::*;
    let e = Store::Empty(1);
    assert_eq!(both(&[e], None, None), (Ok(()), Err(Empty)), "only empty buffers");
    assert_eq!(both(&[e, site(1)], OWNER, OWNER), (Ok(()), Err(Empty)), "an empty alternative stays even when the owners join to the known one");
    assert_eq!(both(&[site(1)], OWNER, OWNER), (Ok(()), Ok(())));
    assert_eq!(both(&[site(1), site(2)], OWNER, OWNER), (Ok(()), Ok(())), "several sites, one proven arena");
    assert_eq!(both(&[site(1), site(2)], OWNER, OTHER), (Err(OwnerMismatch), Err(OwnerMismatch)));
    assert_eq!(both(&[site(1), site(2)], None, OWNER), (Err(OwnerUnknown), Err(OwnerUnknown)));
    assert_eq!(both(&[field(1), field(2)], OWNER, OWNER), (Err(MultipleAlternatives), Err(MultipleAlternatives)));
    assert_eq!(both(&[Store::Entry(0), site(1)], OWNER, OWNER), (Err(MultipleAlternatives), Err(MultipleAlternatives)));
    assert_eq!(both(&[Store::Unrecorded], None, OWNER), (Err(OwnerUnknown), Err(OwnerUnknown)));
    assert_eq!(both(&[site(1)], Some(Own::Fresh), Some(Own::Fresh)), (Err(OwnerUnknown), Err(OwnerUnknown)), "two `Fresh` arenas are not one");
    assert_eq!(both(&[site(1)], Some(Own::RefArg(0)), Some(Own::RefArg(0))), (Err(OwnerUnknown), Err(OwnerUnknown)), "a `RefArg` is no proof");
    assert_eq!(both(&[site(1)], Some(Own::AnyScoped), Some(Own::AnyScoped)), (Err(OwnerUnknown), Err(OwnerUnknown)));
    assert_eq!(both(&[site(1)], Some(Own::NotScoped), Some(Own::NotScoped)), (Err(OwnerUnknown), Err(OwnerUnknown)));
    assert_eq!(both(&[site(1)], Some(Own::Param(Local(1))), Some(Own::Param(Local(2)))), (Err(OwnerUnknown), Err(OwnerUnknown)), "two parameters' arenas may be one: unknown, not a mismatch");
}

#[test]
fn the_failure_reasons_have_a_fixed_priority() {
    use OwnerReqFailure::*;
    // An empty alternative under `Strict` hides everything behind it.
    assert_eq!(prove(&[Store::Empty(1), field(1), field(2)], None, None, OwnerReq::Strict), Err(Empty));
    // A bad set hides the owner.
    assert_eq!(prove(&[field(1), field(2)], None, None, OwnerReq::AllowEmpty), Err(MultipleAlternatives));
    // An unknown owner hides a mismatch of the other side.
    assert_eq!(prove(&[site(1)], None, OTHER, OwnerReq::AllowEmpty), Err(OwnerUnknown));
}

#[test]
fn a_single_entry_is_judged_by_its_owner_like_any_one_storage() {
    // The deferral of such a requirement to the callers is decided by the body's analysis, not here: locally nothing proves it.
    assert_eq!(prove(&[Store::Entry(1)], None, OWNER, OwnerReq::AllowEmpty), Err(OwnerReqFailure::OwnerUnknown));
}

// --- the contracts of real bodies ---

fn contracts(src: &str) -> super::Summaries {
    let mut checked = crate::frontend::check_allowing_unsafe(src);
    assert!(checked.is_ok(), "{:?}", checked.diagnostics);
    let (hir, report) = (checked.hir.take().unwrap(), checked.report.take().unwrap());
    let mono = crate::mono::monomorphize(&hir, &mut checked.tcx, &report).unwrap();
    let bodies = crate::mir::build::build_program(&mono, &checked.tcx).unwrap();
    super::Summaries::of(&bodies, &checked.tcx)
}

const OWNER_PROGRAM: &str = "class H {\n    n: i32\n\
    unsafe fun fresh(cap: i32): Buf<String> {\n        return bufAlloc::<String>(arenaOf(this), cap)\n    }\n\
    unsafe fun expand(b: Buf<String>): Buf<String> {\n        return bufGrow(&b, 8)\n    }\n\
    unsafe fun write(b: Buf<String>) {\n        slotStore(&b, 0, \"x\")\n    }\n\
    unsafe fun scratch(b: Buf<String>) {\n        val c = bufAlloc::<String>(arenaOf(this), 1)\n        slotStore(&c, 0, \"x\")\n    }\n\
    unsafe fun dispatch(b: Buf<String>, flag: bool) {\n        if (flag) {\n            this.expand(b)\n        } else {\n            this.write(b)\n        }\n    }\n\
    unsafe fun count(b: Buf<String>): i32 {\n        return b.cap()\n    }\n\
}\nfun main(): i32 {\n    unsafe {\n        val h = H(0)\n        val b = h.fresh(2)\n        h.dispatch(b, true)\n        h.scratch(b)\n        val k = h.count(b)\n        return 0\n    }\n}\n";

#[test]
fn the_contracts_of_a_grow_a_store_and_their_dispatcher_are_keyed_by_the_positions_of_the_call() {
    let sums = contracts(OWNER_PROGRAM);
    let (expand, write, dispatch) = (&sums.effects["H.expand"], &sums.effects["H.write"], &sums.effects["H.dispatch"]);
    assert_eq!(expand.requires.get(&(1, 0)), Some(&OwnerReq::AllowEmpty), "a grow accepts an empty buffer");
    assert_eq!(write.requires.get(&(1, 0)), Some(&OwnerReq::Strict), "a store into an arena does not");
    assert_eq!(dispatch.requires.get(&(1, 0)), Some(&OwnerReq::Strict), "the stricter requirement of the two branches");
    assert!(dispatch.relocates.contains(&1) && expand.relocates.contains(&1), "the grow relocates argument 1");
    assert!(!write.relocates.contains(&1), "a store relocates nothing");
    assert_eq!(dispatch.requires.len(), 1, "no other pair is invented: {:?}", dispatch.requires);
}

#[test]
fn a_body_that_reaches_no_arena_operation_has_an_empty_contract_not_a_missing_one() {
    let sums = contracts(OWNER_PROGRAM);
    assert_eq!(sums.effects.get("H.count"), Some(&BufEffects::default()), "a read has a verified, empty contract");
    assert_eq!(sums.effects["H.scratch"], BufEffects::default(), "a buffer of its own needs nothing from its callers and relocates nothing");
    assert!(!sums.effects.contains_key("nowhere"), "an unknown callee has no entry at all");
    assert_eq!(super::Summaries::default().effects.len(), 0);
}

#[test]
fn a_local_grow_of_a_buffer_of_its_own_is_no_growth_through_fields() {
    let sums = contracts(OWNER_PROGRAM);
    assert_eq!(sums.effects["H.scratch"].fields, FieldGrowth::NoGrowth);
    assert_eq!(sums.effects["H.fresh"].fields, FieldGrowth::NoGrowth);
}

#[test]
fn an_owner_requirement_nobody_exports_is_rejected_where_it_arises() {
    // The same body judged with no summaries: nothing carries its contract, so the requirement of its parameter's arena stays a
    // local error with the reason, instead of vanishing.
    let mut checked = crate::frontend::check_allowing_unsafe(OWNER_PROGRAM);
    let (hir, report) = (checked.hir.take().unwrap(), checked.report.take().unwrap());
    let mono = crate::mono::monomorphize(&hir, &mut checked.tcx, &report).unwrap();
    let bodies = crate::mir::build::build_program(&mono, &checked.tcx).unwrap();
    let expand = bodies.iter().find(|b| b.name == "H.expand").unwrap();
    let found = super::check(expand, &checked.tcx, &super::Summaries::default()).expect("certified");
    assert_eq!(found.len(), 1, "{found:?}");
    assert!(found[0].2.contains("BufGrow") && found[0].2.contains("does not export its contract"), "{found:?}");
    // With its contract the same body is clean.
    let sums = super::Summaries::of(&bodies, &checked.tcx);
    assert!(super::check(expand, &checked.tcx, &sums).expect("certified").is_empty());
}

const FIELD_PROGRAM: &str = "class F {\n    buf: Buf<i32>\n    n: i32\n\
    unsafe fun mk(): Buf<i32> {\n        val b = bufAlloc::<i32>(arenaOf(this), 1)\n        return bufGrow(&b, 4)\n    }\n\
    unsafe fun grow() {\n        val o = this.buf\n        this.buf = bufGrow(&o, 8)\n    }\n\
    unsafe fun maybe(flag: bool) {\n        if (flag) {\n            this.grow()\n        }\n    }\n\
    unsafe fun lose() {\n        val o = this.buf\n        val g = bufGrow(&o, 8)\n    }\n\
}\nfun main(): i32 {\n    unsafe {\n        val f = F(bufEmpty::<i32>(), 0)\n        f.grow()\n        f.maybe(true)\n        f.lose()\n        val m = f.mk()\n        return 0\n    }\n}\n";

#[test]
fn growth_through_a_field_is_rebound_only_when_every_path_settles_it() {
    let sums = contracts(FIELD_PROGRAM);
    assert_eq!(sums.effects["F.grow"].fields, FieldGrowth::Rebound, "grown and stored back");
    assert_eq!(sums.effects["F.maybe"].fields, FieldGrowth::Rebound, "a growth on some paths only is the strongest of its paths");
    assert_eq!(sums.effects["F.lose"].fields, FieldGrowth::Unknown, "grown and not stored back");
    assert_eq!(sums.effects["F.mk"].fields, FieldGrowth::NoGrowth, "a buffer of its own is no field's");
}
