//! #570 (P6 of #569): the fixpoint of the lease pass on a graph on which the old `cap` kept it from ending: from visit 886 the whole state and the
//! queue came back every 101 visits (`docs/mir/data/570/red.txt`). 16 nodes of structure (2 `while`, 6 `if`, 8 copies of a reference), lowered to 25
//! blocks. `fixpoint`, `join` and the copy (`ref_val_pairs`, `set_ref_pv`) are those of the compiler. Only `pv` changes here, so its laws are enough for an
//! end; for a whole program the joins of the other parts of the state have to hold as well.

use super::pv_tests::leq;
use super::*;

type Graph = Vec<(Vec<(u32, u32)>, Vec<usize>)>;
type States = BTreeMap<usize, S>;

enum N {
    If(Vec<N>, Vec<N>),
    While(Vec<N>),
    /// `d = s`: `r0..r2` are 0..2, `a0..a7` are 10..17, each a reference into an arena of its own.
    Copy(u32, u32),
}

/// An `if` makes the blocks then, else, join, a `while` head, body, exit. `flip`: the successors of a branch in the other order.
fn lower(g: &mut Graph, nodes: &[N], mut cur: usize, flip: (bool, bool)) -> usize {
    for n in nodes {
        let new = g.len();
        if let N::Copy(d, s) = n {
            g[cur].0.push((*d, *s));
            continue;
        }
        g.extend([(vec![], vec![]), (vec![], vec![]), (vec![], vec![])]);
        let two = |other: bool, a, b| if other { vec![b, a] } else { vec![a, b] };
        match n {
            N::If(yes, no) => {
                g[cur].1 = two(flip.0, new, new + 1);
                for (part, at) in [(yes, new), (no, new + 1)] {
                    let end = lower(g, part, at, flip);
                    g[end].1.push(new + 2);
                }
            }
            N::While(body) => {
                g[cur].1.push(new);
                g[new].1 = two(flip.1, new + 1, new + 2);
                let end = lower(g, body, new + 1, flip);
                g[end].1.push(new);
            }
            N::Copy(..) => unreachable!(),
        }
        cur = new + 2;
    }
    cur
}

fn graph(flip: (bool, bool)) -> Graph {
    let c = |d: u32, a: u32| N::Copy(d, 10 + a);
    let body = vec![
        N::If(vec![], vec![N::If(vec![], vec![c(0, 1)]), N::If(vec![], vec![N::Copy(1, 0)])]),
        N::If(vec![N::While(vec![c(0, 2), c(1, 3)]), N::If(vec![c(1, 4)], vec![]), N::Copy(2, 0)], vec![N::If(vec![N::Copy(0, 1)], vec![c(1, 5)])]),
    ];
    let mut g = vec![(vec![], vec![])];
    lower(&mut g, &[N::While(body)], 0, flip);
    assert_eq!(g.len(), 25);
    g
}

/// `r0 = a0`, and `r1`, `r2` as given. Every arena has the same protected root.
fn entry(r1: u32, r2: u32) -> S {
    let mut st = S::default();
    for (l, a) in (10..18).map(|a| (a, a)).chain([(0, 10), (1, 10 + r1), (2, 10 + r2)]) {
        st.pv.insert(Local(l), Pv::of_pairs(Some(BTreeMap::from([(Local(100 + a), Root::By(BTreeSet::from([Own::Root])))]))));
    }
    st
}

fn copies(cx: &Ctx, of: &[(u32, u32)], st: &mut S) {
    for (d, s) in of {
        let pv = cx.ref_val_pairs(st, &Operand::Copy(Place::local(Local(*s))));
        cx.set_ref_pv(st, Local(*d), pv);
    }
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum Order {
    Fifo,
    Lifo,
    Random(u64),
}

/// The loop of `fixpoint` in the given order. No entry of a block may grow more than `MAX_ALTS + 2` times once the block has a state, in any order.
fn solve(cx: &Ctx, g: &Graph, entry: S, order: Order) -> (usize, States) {
    let (mut at, mut work, mut visits) = (States::from([(0, entry)]), VecDeque::from([0usize]), 0);
    let mut grown: BTreeMap<(usize, Local), usize> = BTreeMap::new();
    let mut rng = if let Order::Random(s) = order { s.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1 } else { 1 };
    while !work.is_empty() {
        let bi = match order {
            Order::Fifo => work.pop_front().unwrap(),
            Order::Lifo => work.pop_back().unwrap(),
            Order::Random(_) => {
                rng ^= rng << 13;
                rng ^= rng >> 7;
                rng ^= rng << 17;
                work.remove((rng % work.len() as u64) as usize).unwrap()
            }
        };
        visits += 1;
        assert!(visits <= 5000, "{order:?}: no fixpoint after 5000 visits");
        let mut st = at[&bi].clone();
        copies(cx, &g[bi].0, &mut st);
        for n in &g[bi].1 {
            let old = at.get(n);
            let merged = old.map_or(st.clone(), |old| join(old, &st));
            if old != Some(&merged) {
                for (l, v) in &merged.pv {
                    if old.is_some_and(|old| old.pv.get(l) != Some(v)) {
                        let times = grown.entry((*n, *l)).or_default();
                        *times += 1;
                        assert!(*times <= MAX_ALTS + 2, "{order:?}: _{} grew {times} times at block {n}", l.0);
                    }
                }
                at.insert(*n, merged);
                work.push_back(*n);
            }
        }
    }
    (visits, at)
}

/// Asks the frozen result again, over the blocks the graph reaches and not those the solver says it saw, and with `leq` instead of the join: is what the
/// entry and every edge bring in held by the state behind them? And did nothing but `pv` change?
fn replay(cx: &Ctx, g: &Graph, entry: &S, at: &States) {
    let held = |more: &S, st: &S| more.pv.keys().chain(st.pv.keys()).all(|l| leq(more.pv.get(l), st.pv.get(l)));
    assert!(held(entry, &at[&0]), "entry");
    let (mut reached, mut work) = (BTreeSet::from([0usize]), vec![0usize]);
    while let Some(bi) = work.pop() {
        let mut st = at[&bi].clone();
        assert!(S { pv: BTreeMap::new(), ..st.clone() } == S::default(), "block {bi}: more than `pv` changed");
        copies(cx, &g[bi].0, &mut st);
        for n in &g[bi].1 {
            assert!(held(&st, &at[n]), "block {bi} brings in more than block {n} holds");
            if reached.insert(*n) {
                work.push(*n);
            }
        }
    }
    assert!(reached.iter().eq(at.keys()), "a state for a block that is not reached");
}

fn with_ctx<R>(f: impl FnOnce(&Ctx) -> R) -> R {
    let (tcx, bodies, _) = super::tests::check_src_bodies("fun main(): i32 { return 0 }\n");
    let sums = Summaries::default();
    f(&make_ctx(&bodies[0], &tcx, None, &sums))
}

/// The production `solve` as it is; the 5000 visits only stop the test.
#[test]
fn the_production_fixpoint_ends_in_a_state_that_holds_every_edge() {
    with_ctx(|cx| {
        let (g, visits) = (graph((false, false)), std::cell::Cell::new(0));
        let sol = certify::solve(
            entry(6, 7),
            &|bi| g[bi].1.iter().map(|n| BlockId(*n as u32)).collect(),
            &|bi, st: &mut S, _| {
                visits.set(visits.get() + 1);
                assert!(visits.get() <= 5000, "no fixpoint after 5000 visits");
                copies(cx, &g[bi].0, st);
            },
            &|bi, st| vec![Some(Cow::Borrowed(st)); g[bi].1.len()],
            &join,
        );
        let last: States = sol.iter().map(|(bi, st)| (bi, st.clone())).collect();
        replay(cx, &g, &entry(6, 7), &last);
        assert!(last.values().any(|st| st.pv.values().any(|v| matches!(v, Pv::Many { .. }))), "the graph no longer reaches `Many`");
        let (watched, at) = solve(cx, &g, entry(6, 7), Order::Fifo);
        let fifo_visits = std::cell::Cell::new(0);
        let fifo_sol = {
            let _g = certify::order_guard(certify::QueueOrder::Fifo);
            certify::solve(
                entry(6, 7),
                &|bi| g[bi].1.iter().map(|n| BlockId(*n as u32)).collect(),
                &|bi, st: &mut S, _| {
                    fifo_visits.set(fifo_visits.get() + 1);
                    copies(cx, &g[bi].0, st);
                },
                &|bi, st| vec![Some(Cow::Borrowed(st)); g[bi].1.len()],
                &join,
            )
        };
        let fifo_last: States = fifo_sol.iter().map(|(bi, st)| (bi, st.clone())).collect();
        assert!((watched, &at) == (fifo_visits.get(), &fifo_last), "`solve` under FIFO matches the local FIFO model");
    });
}

/// Random orders of every layout and start. A debug build is slow, so all 200 of #569 are taken in release only.
const SEEDS: u64 = if cfg!(debug_assertions) { 25 } else { 200 };

/// 4 layouts, 2 starts, first in first out, last in first out, and random. The settled states of two orders need not be the same, and are not.
#[test]
fn every_order_ends_in_a_state_that_holds_every_edge() {
    for flip in [(false, false), (false, true), (true, false), (true, true)] {
        std::thread::scope(|s| {
            for (r1, r2) in [(1, 2), (6, 7)] {
                s.spawn(move || {
                    with_ctx(|cx| {
                        let g = graph(flip);
                        for order in [Order::Fifo, Order::Lifo].into_iter().chain((569..569 + SEEDS).map(Order::Random)) {
                            let (_, at) = solve(cx, &g, entry(r1, r2), order);
                            replay(cx, &g, &entry(r1, r2), &at);
                        }
                    })
                });
            }
        });
    }
}

/// The graph as a program. The compiler before #570 never finished building it, nor 23 other layouts of its six `if` (`docs/mir/data/570/layouts.py`). All parts of
/// the state are at work here; that the settled one holds every edge is asked of the join, as in the frozen replay.
#[test]
fn the_analysis_of_a_program_ends_in_a_state_that_holds_every_edge() {
    let arenas: String = (0..8).map(|i| format!("    val a{i}: ArenaRef<N> = N({i})\n")).collect();
    let source = format!(
        "class N {{ id: i32 }}\nfun f(c0: bool, c1: bool, c2: bool, c3: bool, c4: bool, c5: bool, c6: bool, c7: bool): i32 {{\n{arenas}    var r0: ArenaRef<N> = None\n    var r1: ArenaRef<N> = None\n    var r2: ArenaRef<N> = None\n\
         r0 = a0\n    r1 = a6\n    r2 = a7\n    while (c0) {{\n        if (c1) {{ }} else {{\n            if (c2) {{ }} else {{ r0 = a1 }}\n            if (c3) {{ }} else {{ r1 = r0 }}\n        }}\n        if (c4) {{\n\
         while (c5) {{\n                r0 = a2\n                r1 = a3\n            }}\n            if (c6) {{ r1 = a4 }} else {{ }}\n            r2 = r0\n        }} else {{\n            if (c7) {{ r0 = r1 }} else {{ r1 = a5 }}\n\
         }}\n    }}\n    return if val x = r2 {{ x.id }} else {{ 0 }}\n}}\nfun main(): i32 {{ return f(false, true, true, true, true, false, true, true) }}\n"
    );
    let mut checked = crate::frontend::check(&source);
    assert!(checked.is_ok(), "{:?}", checked.diagnostics);
    let (hir, report) = (checked.hir.take().unwrap(), checked.report.take().unwrap());
    let mono = crate::mono::monomorphize(&hir, &mut checked.tcx, &report).unwrap();
    let bodies = crate::mir::build::build_program(&mono, &checked.tcx).unwrap();
    // No summaries: making them would analyse the body, which is what may not end.
    let (body, sums) = (bodies.iter().find(|b| b.name == "f").unwrap(), Summaries::default());
    let cx = make_ctx(body, &checked.tcx, None, &sums);
    let mut entry = S::default();
    for l in (0..body.locals.len() as u32).map(Local).filter(|l| body.local(*l).unwrap().kind == LocalKind::Arg) {
        entry.f.insert(l, Own::Param(l));
        entry.placed.insert(l);
    }
    let visits = std::cell::Cell::new(0);
    let sol = certify::solve(
        entry,
        &|bi| cx.succs(bi),
        &|bi, st: &mut S, rep| {
            visits.set(visits.get() + 1);
            assert!(visits.get() <= 5000, "no fixpoint after 5000 visits of {} blocks", body.blocks.len());
            cx.block(bi, st, rep);
        },
        &|bi, st| cx.edges(bi, st),
        &join,
    );
    let last: States = sol.iter().map(|(bi, st)| (bi, st.clone())).collect();
    for (bi, st) in &last {
        let mut st = st.clone();
        let mut found = Vec::new();
        cx.block(*bi, &mut st, &mut |si, m| found.push((BlockId(*bi as u32), si, m)));
        assert_eq!(found, vec![], "the program is right");
        for (n, edge) in cx.succs(*bi).into_iter().zip(cx.edges(*bi, &st)) {
            let Some(edge) = edge else { continue };
            let held = &last[&(n.0 as usize)];
            assert!(join(held, edge.as_ref()) == *held, "block {bi} brings in more than block {} holds", n.0);
        }
    }
}
