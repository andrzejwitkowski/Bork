//! The truncated closure (#502, RFC 0008 §9.7, Theorem F): where an analysis may stop, that it finds the same garbage, and where it must
//! not stop at all. Every collection here also passes the `Full` oracle, which checks each arena the closure stopped at.

use super::collector::{self, collect_once, Entry, Outcome};
use super::collector_tests::{assert_aborts, collector_test, handle, pending};
use super::gc_config::{GcConfig, GcMode};
use super::memo_tests::{certified, cfg, churn, poll, MODES};
use super::policy::{Batch, Membership, CANDIDATE_CAP};
use super::policy_tests::{alive, dynamic, Rng};
use super::propagate_tests::{batch, both, buffer, chain, decoy, open, release, run, settle};
use super::*;
use crate::refs::*;

type Arena = *mut c_void;

fn id(a: Arena) -> ArenaId {
    ArenaId::from_token(a)
}

/// (members, edges) of all incremental analyses.
fn visited() -> (u64, u64) {
    let w = collector::work_totals()[collector::WORK_INCREMENTAL];
    (w.members, w.edges)
}

#[derive(Debug, PartialEq)]
struct Seen {
    outcome: Outcome,
    members: u64,
    edges: u64,
    tests: u64,
    stops: u64,
}

/// What one poll did and what its analysis visited.
fn step(entry: Entry) -> Seen {
    RUNTIME.with(|r| r.borrow_mut().count_work = true);
    let ((m, e), (t, s)) = (visited(), collector::boundary_stats());
    let seeds = collector::work_totals()[collector::WORK_INCREMENTAL].seeds;
    let outcome = collect_once(entry);
    let ((m1, e1), (t1, s1)) = (visited(), collector::boundary_stats());
    if t1 > t {
        let joined = collector::work_totals()[collector::WORK_INCREMENTAL].seeds - seeds + (t1 - t) - (s1 - s);
        assert_eq!(m1 - m, joined, "every member is a seed or a target tested once that was no boundary");
    }
    Seen { outcome, members: m1 - m, edges: e1 - e, tests: t1 - t, stops: s1 - s }
}

/// A chain of `n` arenas linked both ways, each with a root of its own: a cache in a lexical `Vec`. Nothing is pending.
unsafe fn cache(n: usize) -> Vec<Arena> {
    let xs = chain(n);
    xs.windows(2).for_each(|w| {
        handle(w[1], w[0]);
    });
    settle();
    xs
}

/// A pair of arenas that hold each other, and `a` also `to`. Once released it is a dead cycle.
unsafe fn request(to: &[Arena]) -> (Arena, Arena) {
    let (a, b) = (dynamic(), dynamic());
    handle(a, b);
    handle(b, a);
    to.iter().for_each(|&t| {
        handle(a, t);
    });
    (a, b)
}

/// Settles whatever is pending, by an analysis if it takes one.
unsafe fn drain() {
    while pending() {
        poll();
    }
}

fn pure(f: fn()) {
    run(GcMode::Rc, f);
}

fn full_analyses() -> collector::WorkTotals {
    collector::work_totals()[collector::WORK_FULL]
}

// ---- what is not visited --------------------------------------------------------------------------------------------

#[test]
fn a_dead_cycle_that_points_at_a_rooted_graph_is_collected_without_visiting_it() {
    both(|| unsafe {
        open();
        let xs = cache(50);
        let (a, b) = request(&[xs[25]]);
        release(a);
        release(b);
        let s = step(Entry::PollTracked);
        assert_eq!(s, Seen { outcome: Outcome::Collected(2), members: 2, edges: 2, tests: 1, stops: 1 });
        assert!(!alive(a) && !alive(b) && xs.iter().all(|&x| alive(x)));
        assert!(pending(), "the release of xs[25] is a generation of its own");
        drain();
        assert!(xs.iter().all(|&x| alive(x)));
    });
}

/// Every lease onto a boundary is tested, and none of them is an edge of the analysis.
#[test]
fn parallel_leases_onto_a_boundary_stay_outside_the_analysis() {
    both(|| unsafe {
        open();
        let r = dynamic();
        let (a, b) = request(&[r, r, r]);
        release(a);
        release(b);
        assert_eq!(step(Entry::PollTracked), Seen { outcome: Outcome::Collected(2), members: 2, edges: 2, tests: 3, stops: 3 });
        assert!(alive(r));
    });
}

// ---- residual counts at the boundary --------------------------------------------------------------------------------

/// `x` is visited from a candidate and lives only through an arena the closure stopped at: the lease that was not subtracted keeps it.
#[test]
fn what_a_boundary_holds_survives_when_a_candidate_reaches_it_too() {
    both(|| unsafe {
        open();
        let (r, x) = (dynamic(), dynamic());
        handle(r, x);
        handle(x, r);
        let (a, b) = request(&[x]);
        decoy();
        [x, a, b].iter().for_each(|&v| release(v));
        // x is reached, has no root of its own and is visited; it points at r, where the closure stops.
        let s = step(Entry::PollTracked);
        assert_eq!((s.outcome, s.members, s.stops), (Outcome::Collected(2), 3, 1));
        assert!(alive(r) && alive(x));
        release(r);
        assert_eq!(poll(), Outcome::Collected(2), "without the root both die at the next safepoint");
        assert!(!alive(r) && !alive(x));
    });
}

/// r -> c1 -> c2 -> r with the root at r: the analysis enters at c1 and stops at r, in the middle of the cycle.
#[test]
fn a_cycle_across_the_boundary_lives() {
    both(|| unsafe {
        open();
        let (r, c1, c2) = (dynamic(), dynamic(), dynamic());
        for (f, t) in [(r, c1), (c1, c2), (c2, r)] {
            handle(f, t);
        }
        settle();
        decoy();
        release(c1);
        release(c2);
        let s = step(Entry::PollTracked);
        assert_eq!((s.outcome, s.members, s.edges, s.stops), (Outcome::Collected(0), 2, 1, 1));
        assert!(alive(c1) && alive(c2));
    });
}

/// With pruning off the rooted arena stays a seed: it is visited like any other, whichever edge reaches it first.
#[test]
fn a_boundary_that_is_itself_a_seed_is_visited() {
    pure(|| unsafe {
        open();
        let (r, below) = (dynamic(), dynamic());
        handle(r, below);
        let (a, b) = request(&[r]);
        release(below);
        drain();
        tests_hooks::PRUNE_DISABLED.set(true);
        dynamic(); // voids the certificate
        release(a);
        release(b);
        churn(r);
        let s = step(Entry::PollTracked);
        // a, b, r and what hangs from r; a -> r is an edge between members.
        assert_eq!((s.outcome, s.members, s.edges, s.stops), (Outcome::Collected(2), 4, 4, 0));
        assert!(alive(r) && alive(below));
    });
}

/// A candidate that pruning took out is no seed any more. Reached by an edge it is a boundary only if it has a root of its own.
#[test]
fn a_pruned_candidate_is_treated_like_any_other_arena() {
    pure(|| unsafe {
        open();
        let (r, x) = (dynamic(), dynamic());
        handle(r, x);
        let (a, b) = request(&[r, x]);
        settle();
        batch(&[r]);
        [x, a, b].iter().for_each(|&v| release(v));
        // r is pruned by its root and proves x. The dead pair reaches both: it stops at r and visits x.
        let s = step(Entry::PollTracked);
        assert_eq!((s.outcome, s.members, s.tests, s.stops), (Outcome::Collected(2), 3, 2, 1));
        assert!(alive(r) && alive(x));
    });
}

#[test]
fn an_unknown_bound_is_no_boundary() {
    both(|| unsafe {
        open();
        let xs = cache(5);
        with_control_mut(xs[2], |c| c.internal_max = InternalMax::UNKNOWN);
        let (a, b) = request(&[xs[2]]);
        release(a);
        release(b);
        let s = step(Entry::PollTracked);
        assert_eq!((s.outcome, s.members, s.stops), (Outcome::Collected(2), 3, 2), "xs[2] is visited, its two neighbours are not");
    });
}

// ---- where nothing can stop it: the ordinary analysis ---------------------------------------------------------------

/// A cache that only a dynamic holder keeps: no node has a root, so the whole graph is visited, as before #502.
#[test]
fn a_cache_in_a_dynamic_holder_is_analysed_as_before() {
    let visit = |truncate: bool| {
        move |mode: GcMode| {
            let (tx, rx) = std::sync::mpsc::channel();
            run(mode, move || unsafe {
                open();
                let h = dynamic();
                let xs = cache(20);
                for &x in &xs {
                    buffer(h, 1, Some(x));
                }
                let (a, b) = request(&[xs[10]]);
                decoy();
                tests_hooks::PRUNE_DISABLED.set(true);
                tests_hooks::TRUNCATION_DISABLED.set(!truncate);
                [a, b].iter().chain(&xs).for_each(|&x| release(x));
                tx.send(step(Entry::PollTracked)).unwrap();
            });
            rx.recv().unwrap()
        }
    };
    for mode in MODES {
        let (cut, whole) = (visit(true)(mode), visit(false)(mode));
        assert_eq!((cut.members, cut.edges, cut.stops), (22, 41, 0));
        assert_eq!((cut.outcome, cut.members, cut.edges), (whole.outcome, whole.members, whole.edges));
        assert_eq!(whole.tests, 0);
    }
}

// ---- roots that go --------------------------------------------------------------------------------------------------

/// Nothing is remembered: an arena that was a boundary at one safepoint dies at the next if its root is gone, by a release (E1) or by an
/// internalization that changes no count (E2).
#[test]
fn a_boundary_that_lost_its_root_dies_at_the_next_safepoint() {
    for internalize in [false, true] {
        for mode in MODES {
            run(mode, move || unsafe {
                open();
                let (s, r) = (dynamic(), dynamic()); // a strong root needs the older owner
                handle(r, s);
                handle(s, r);
                release(s);
                drain();
                let (a, b) = request(&[r]);
                release(a);
                release(b);
                let stops = step(Entry::PollTracked).stops;
                assert!(stops == 1 || mode == GcMode::RcHybrid, "a Full may be due for R-hybrid");
                drain();
                if internalize {
                    bork_arena_register_strong_root(s, r);
                } else {
                    release(r);
                }
                assert_eq!(poll(), Outcome::Collected(2));
                assert!(!alive(r) && !alive(s));
            });
        }
    }
}

// ---- where it must not stop -----------------------------------------------------------------------------------------

#[test]
fn only_an_incremental_of_a_tracked_poll_is_truncated() {
    for (mode, eager, entry) in [
        (GcMode::Rc, false, Entry::Poll),
        (GcMode::RcHybrid, false, Entry::Poll),
        (GcMode::Rc, false, Entry::Force),
        (GcMode::Rc, true, Entry::PollTracked),
        (GcMode::RcHybrid, true, Entry::PollTracked),
        (GcMode::Tracing, false, Entry::PollTracked),
    ] {
        collector_test(GcConfig { eager, ..cfg(mode, 1, 0) }, move || unsafe {
            let xs: Vec<Arena> = (0..10).map(|_| dynamic()).collect();
            xs.windows(2).for_each(|w| {
                handle(w[0], w[1]);
                handle(w[1], w[0]);
            });
            while pending() {
                collect_once(entry);
            }
            let (a, b) = (dynamic(), dynamic());
            for (f, t) in [(a, b), (b, a), (a, xs[5])] {
                handle(f, t);
            }
            release(a);
            release(b);
            let full = collector::work_totals()[collector::WORK_FULL].members;
            let s = step(entry);
            let full = collector::work_totals()[collector::WORK_FULL].members - full;
            assert_eq!((s.outcome, s.tests, s.stops), (Outcome::Collected(2), 0, 0), "{mode:?} eager={eager} {entry:?}");
            assert_eq!(s.members + full, 12, "all of the live graph is visited: {mode:?} eager={eager} {entry:?}");
        });
    }
}

/// The soft cap, and for R-hybrid `spent > budget`: the due `Full` runs, and over all of D.
#[test]
fn a_full_that_is_due_is_not_truncated() {
    let check = |xs: &[Arena], more: &[Arena]| unsafe {
        let (a, b) = request(&[xs[0]]);
        release(a);
        release(b);
        more.iter().for_each(|&m| churn(m));
        let live = RUNTIME.with(|r| r.borrow().policy.membership().unwrap().ids().len() as u64);
        assert!(RUNTIME.with(|r| r.borrow().policy.full_due()));
        let before = full_analyses();
        let s = step(Entry::PollTracked);
        let after = full_analyses();
        assert_eq!((s.outcome, s.members, s.tests), (Outcome::Collected(2), 0, 0));
        assert_eq!((after.analyses - before.analyses, after.members - before.members), (1, live));
    };
    run(GcMode::Rc, move || unsafe {
        open();
        let xs = cache(20);
        let many: Vec<Arena> = (0..CANDIDATE_CAP).map(|_| dynamic()).collect();
        check(&xs, &many);
    });
    run(GcMode::RcHybrid, move || unsafe {
        open();
        let xs = cache(20);
        drain();
        while !RUNTIME.with(|r| r.borrow().policy.full_due()) {
            let (a, b) = request(&[xs[0]]);
            release(a);
            release(b);
            assert_eq!(step(Entry::PollTracked).stops, 1, "an Incremental that ran is truncated");
            // The release of xs[0] is pruned, which spends nothing and cancels no Full.
            if !RUNTIME.with(|r| r.borrow().policy.full_due()) {
                assert_eq!(poll(), Outcome::PrunedNoop);
            }
        }
        check(&xs, &[]);
        assert_eq!(RUNTIME.with(|r| r.borrow().policy.spent()), 0);
    });
}

// ---- the certificate ------------------------------------------------------------------------------------------------

/// Corollary F5: an empty truncated analysis certifies all of D, the arenas it never visited included, and changes behind the boundary count.
#[test]
fn a_certificate_from_a_truncated_analysis_covers_what_it_did_not_visit() {
    for change in ["root lost", "edge dropped", "edge added", "new arena"] {
        run(GcMode::Rc, move || unsafe {
            open();
            let far = cache(10);
            // far[9] hangs from far[8] alone, behind the boundary far[0]..far[8].
            let tail = handle(far[8], far[9]);
            let (x, y) = (dynamic(), dynamic());
            for (f, t) in [(x, y), (y, x), (x, far[0])] {
                handle(f, t);
            }
            let keeper = dynamic();
            handle(keeper, x);
            settle();
            decoy();
            release(x);
            release(y);
            // x and y live through `keeper`, which nobody visits.
            let s = step(Entry::PollTracked);
            assert_eq!((s.outcome, s.stops), (Outcome::Collected(0), 1), "{change}");
            assert!(certified(), "{change}");
            churn(far[4]);
            assert_eq!(poll(), Outcome::CertifiedNoop, "{change}: an unvisited arena changed and came back");
            match change {
                // The count of an arena the analysis never saw falls below its base.
                "root lost" => release(far[4]),
                "edge dropped" => bork_ref_drop(tail),
                "edge added" => {
                    handle(far[1], far[5]);
                    churn(far[1]);
                }
                _ => churn(dynamic()),
            }
            let outcome = poll();
            assert_ne!(outcome, Outcome::CertifiedNoop, "{change}");
            assert!(far.iter().all(|&f| alive(f)) && alive(x) && alive(y));
            // Everything behind the boundary goes at the safepoint after its last root.
            far.iter().enumerate().for_each(|(i, &f)| {
                if !(change == "root lost" && i == 4) {
                    release(f);
                }
            });
            while pending() {
                poll();
            }
            assert!(alive(far[0]) && alive(far[9]), "{change}: x still holds the cache");
            release(keeper);
            while pending() {
                poll();
            }
            assert!(!alive(x) && !alive(y) && far.iter().all(|&f| !alive(f)), "{change}");
        });
    }
}

// ---- equivalence ----------------------------------------------------------------------------------------------------

/// The arenas of a batch in the order an analysis of it reports them dead.
fn garbage(batch: Batch, truncate: bool) -> (Vec<usize>, usize) {
    let a = policy::analyze_batch(batch, truncate).unwrap();
    (a.garbage.iter().map(|g| g.as_usize()).collect(), a.stats.members + a.stats.edges)
}

/// Random graphs with random candidates: a truncated analysis reports the same arenas in the same order as the whole closure and visits no
/// more. Both agree with a model that knows only the edges and roots this test made: `Full` shares its code with what is tested here, so it is
/// checked against the model too. The state is only analysed, so one graph serves many batches.
#[test]
fn a_truncated_analysis_equals_the_whole_closure_on_random_graphs() {
    let (mut smaller, mut dead) = (0, 0);
    for seed in 1..=150u64 {
        let (tx, rx) = std::sync::mpsc::channel();
        collector_test(cfg(GcMode::Rc, u64::MAX, u64::MAX), move || unsafe {
            let mut rng = Rng(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1);
            let (first, second) = (dynamic(), dynamic());
            handle(second, first); // opens the gate; nothing polls
            let xs: Vec<Arena> = (0..24).map(|_| dynamic()).collect();
            let mut edges = Vec::new();
            for _ in 0..20 + rng.below(50) {
                let (f, t) = (rng.below(xs.len()), rng.below(xs.len()));
                if f != t {
                    handle(xs[f], xs[t]);
                    edges.push((f, t));
                }
            }
            // Each keeps its creator count with a probability that differs between graphs.
            let keep = rng.below(4);
            let mut reached: Vec<bool> = xs.iter().map(|_| rng.below(6) < keep).collect();
            xs.iter().zip(&reached).filter(|(_, &kept)| !kept).for_each(|(&x, _)| release(x));
            for _ in 0..xs.len() {
                edges.iter().for_each(|&(f, t)| reached[t] |= reached[f]);
            }
            let live: Vec<Arena> = xs.iter().copied().filter(|&x| alive(x)).collect();
            let full = {
                let mut g = garbage(Batch::Full, false).0;
                g.sort_unstable();
                g
            };
            // Reference counting has already freed what is dead and on no cycle.
            let model: Vec<usize> = xs.iter().zip(&reached).filter(|(&x, &r)| !r && alive(x)).map(|(x, _)| x.addr()).collect();
            assert_eq!(full, model, "seed {seed}");
            assert!(xs.iter().zip(&reached).all(|(&x, &r)| !r || alive(x)), "seed {seed}");
            for _ in 0..8 {
                // CI: the batch holds every dead arena; the live ones are a random choice in a random place.
                let mut ids: Vec<Arena> = live.iter().copied().filter(|&x| full.contains(&x.addr()) || rng.below(3) == 0).collect();
                for i in (1..ids.len()).rev() {
                    ids.swap(i, rng.below(i + 1));
                }
                // Dead arenas that another dead one reaches may be missing.
                let seeds = |ids: &[Arena]| {
                    let mut m = Membership::default();
                    ids.iter().for_each(|&x| m.insert(id(x)));
                    m
                };
                if let Some(at) = ids.iter().position(|&x| full.contains(&x.addr())) {
                    let mut fewer = ids.clone();
                    fewer.remove(at);
                    let mut g = garbage(Batch::Incremental(seeds(&fewer)), false).0;
                    g.sort_unstable();
                    if g == full {
                        ids = fewer;
                    }
                }
                let (whole, work) = garbage(Batch::Incremental(seeds(&ids)), false);
                let (cut, less) = garbage(Batch::Incremental(seeds(&ids)), true);
                assert_eq!(whole, cut, "seed {seed}");
                let mut sorted = cut.clone();
                sorted.sort_unstable();
                assert_eq!(sorted, full, "seed {seed}");
                assert!(less <= work);
                tx.send((less < work, !cut.is_empty())).unwrap();
            }
        });
        for (s, d) in rx.try_iter() {
            smaller += usize::from(s);
            dead += usize::from(d);
        }
    }
    assert!(smaller > 100 && dead > 100, "the graphs do not exercise it: smaller={smaller} dead={dead}");
}

/// One poll: what it did, the arenas alive, whether work is left, the trigger state, and for a collection its garbage in order.
type Step = (i64, Vec<bool>, bool, (u64, bool, Option<u64>, u64));

/// A random program of requests against caches with and without roots of their own, with roots and links that come and go.
unsafe fn requests(seed: u64, truncate: bool) -> (Vec<Step>, (u64, u64), u64, (u64, u64)) {
    tests_hooks::TRUNCATION_DISABLED.set(!truncate);
    RUNTIME.with(|r| r.borrow_mut().count_work = true);
    let mut rng = Rng(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1);
    let mut nodes: Vec<Arena> = (0..12).map(|_| dynamic()).collect();
    let mut roots = vec![1usize; 12];
    let mut links: Vec<(usize, *mut RefHandle)> = Vec::new();
    let mut steps = Vec::new();
    for _ in 0..220 {
        let held: Vec<usize> = (0..nodes.len()).filter(|&i| roots[i] > 0).collect();
        let pick = |rng: &mut Rng| held[rng.below(held.len())];
        match rng.below(16) {
            0..=2 if held.len() >= 2 => {
                let (f, t) = (pick(&mut rng), pick(&mut rng));
                if f != t {
                    links.push((f, handle(nodes[f], nodes[t])));
                }
            }
            3 if !links.is_empty() => {
                let (f, slot) = links.swap_remove(rng.below(links.len()));
                if alive(nodes[f]) {
                    bork_ref_drop(slot);
                }
            }
            4 if held.len() > 3 => {
                let i = pick(&mut rng);
                roots[i] -= 1;
                release(nodes[i]);
            }
            5 if nodes.len() < 40 => {
                nodes.push(dynamic());
                roots.push(1);
            }
            6..=8 if !held.is_empty() => {
                // A request: a cycle that points at the cache and dies.
                let (a, b) = (dynamic(), dynamic());
                for (f, t) in [(a, b), (b, a), (a, nodes[pick(&mut rng)])] {
                    handle(f, t);
                }
                release(a);
                release(b);
            }
            9 if !held.is_empty() => {
                // `churn` insists on an open gate.
                let x = nodes[pick(&mut rng)];
                bork_arena_retain_strong(x);
                release(x);
            }
            _ => {
                let done = match collect_once(Entry::PollTracked) {
                    Outcome::Collected(n) => n as i64,
                    Outcome::CertifiedNoop | Outcome::PrunedNoop => 0,
                    Outcome::Deferred => -1,
                    Outcome::Skipped => -2,
                    Outcome::PreGate => -3,
                    other => panic!("{other:?}"),
                };
                let trigger = RUNTIME.with(|r| {
                    let t = &r.borrow().trigger;
                    (t.safepoints, t.active, t.pending_since, t.work())
                });
                steps.push((done, nodes.iter().map(|&n| alive(n)).collect(), pending(), trigger));
            }
        }
    }
    assert_eq!(tests_hooks::ORACLE_SKIPPED.get(), 0);
    assert_eq!(check_internal_max(), Ok(()));
    let full = collector::work_totals()[collector::WORK_FULL].analyses;
    (steps, visited(), full, collector::boundary_stats())
}

/// The same arenas at the same safepoint, the same generation left behind and the same age of what is pending, under every trigger
/// configuration. For R-hybrid the number of `Full`s may differ, and nothing else.
#[test]
fn truncation_changes_neither_what_is_reclaimed_nor_when() {
    for mode in MODES {
        let (mut cut, mut whole, mut fulls) = (0, 0, (0, 0));
        for (k, work) in [(1, 0), (256, 64), (3, 2), (5, 0)] {
            for seed in 1..=60u64 {
                let run = |truncate: bool| {
                    let (tx, rx) = std::sync::mpsc::channel();
                    // SAFETY: the script uses the runtime ABI as generated code does.
                    collector_test(cfg(mode, k, work), move || tx.send(unsafe { requests(seed, truncate) }).unwrap());
                    rx.recv().unwrap()
                };
                let (a, visited, full, (tests, stops)) = run(true);
                let (b, all, full_all, none) = run(false);
                assert_eq!(a, b, "{mode:?} K={k} WORK={work} seed {seed}");
                assert_eq!(none, (0, 0));
                assert!(stops <= tests);
                if mode == GcMode::Rc {
                    assert_eq!(full, full_all, "only the hybrid budget depends on what was visited");
                    assert!(visited.0 <= all.0 && visited.1 <= all.1);
                }
                cut += visited.0 + visited.1;
                whole += all.0 + all.1;
                fulls = (fulls.0 + full, fulls.1 + full_all);
            }
        }
        assert!(cut < whole, "{mode:?}: nothing was truncated: {cut} of {whole}");
        assert_eq!(fulls.0 != fulls.1, mode == GcMode::RcHybrid, "{mode:?}: {fulls:?}");
    }
}

/// R-hybrid with a budget that truncation keeps from running out: a dead cycle still waits exactly K counted safepoints.
#[test]
fn a_dead_cycle_waits_no_longer_when_fewer_fulls_run() {
    for (k, work) in [(1, 0), (3, u64::MAX)] {
        collector_test(cfg(GcMode::RcHybrid, k, work), move || unsafe {
            let xs: Vec<Arena> = (0..30).map(|_| dynamic()).collect();
            xs.windows(2).for_each(|w| {
                handle(w[0], w[1]);
                handle(w[1], w[0]);
            });
            while pending() {
                poll();
            }
            for round in 0..40 {
                let (a, b) = (dynamic(), dynamic());
                for (f, t) in [(a, b), (b, a), (a, xs[round % 30])] {
                    handle(f, t);
                }
                while pending() {
                    poll();
                }
                release(a);
                release(b);
                let mut polls = 0;
                while alive(a) {
                    poll();
                    polls += 1;
                    assert!(polls <= k, "round {round}: K={k}");
                }
                assert_eq!(polls, k, "round {round}");
                while pending() {
                    poll();
                }
            }
        });
    }
}

// ---- the oracle notices ---------------------------------------------------------------------------------------------

/// The closure stops at an arena without a root: the dead pair would leak. The check of the boundary itself runs before that of the result.
#[test]
fn the_oracle_aborts_on_a_false_boundary() {
    for policy in ["rc", "rc-hybrid"] {
        let err = assert_aborts(&format!("truncate_false:{policy}"), &[], false, &[collector::COLLECTOR_MARKER, "garbage oracle: the closure stopped at garbage"]);
        assert!(!err.contains("SURVIVED"), "{err}");
    }
}

pub(super) fn child_case(case: &str) {
    let mode = if case.contains("rc-hybrid") { GcMode::RcHybrid } else { GcMode::Rc };
    super::gc_config::with_config(cfg(mode, 1, 0), || unsafe {
        open();
        let (a, b) = request(&[]);
        release(a);
        RUNTIME.with(|r| r.borrow_mut().policy.consume_settled());
        release(b);
        tests_hooks::FALSE_BOUNDARY.set(true);
        poll();
        eprintln!("SURVIVED");
    });
}
