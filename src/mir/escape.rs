//! Object-lifetime rules on MIR (RFC 0006 M4a, #217): a handle to an object allocated in an inner region that is
//! stored into an object that outlives that region. Run by `check` on the MIR `bork build` lowers.
//!
//! Not here, and staying in `escape.rs`: `return_via_var`, an alias returned, and the rest of "returning a value whose
//! bytes live in an inner region". MIR sees those objects allocated in the result sink, which is correct for the
//! lifetime, so rejecting them is a language rule, not a lifetime fact.

use std::collections::{BTreeSet, HashMap, HashSet};

use super::body::*;
use super::lease::place_ty;
use super::plan::{carries, copy_holds_handles};
use crate::region_walk::RegionSite;
use crate::span::Span;
use crate::ty::TyCtx;

/// For each body (by name): the pairs `(i, j)` such that it stores the handle held by argument `i` into an object reached
/// from argument `j`, directly or through the calls it makes. Flow-insensitive (aliases: copies and borrows of an argument).
/// A call is then a store of its caller's argument: the same lifetime rule as a direct store applies to it.
pub type Stores = HashMap<String, HashSet<(usize, usize)>>;

/// A statement that copies or moves one place into another: `dst = src`, `dst = move src`, `CopyInto`.
fn copy_like(k: &StmtKind) -> Option<(&Place, &Place)> {
    match k {
        StmtKind::Assign(d, Rvalue::Use(Operand::Copy(x) | Operand::Move(x))) | StmtKind::Move { dst: d, src: x } | StmtKind::CopyInto { dst: d, src: x, .. } => Some((d, x)),
        _ => None,
    }
}

/// Whether the statement leaves the destination holding something of the source's lifetime. `CopyInto` makes new storage
/// (arrays, `Vec`s, text, enum slots): the copy keeps only the handles its *elements* hold, never the source's own storage.
fn retains(body: &Body, tcx: &TyCtx, k: &StmtKind, src: &Place) -> bool {
    let Some(ty) = place_ty(body, tcx, src) else { return true };
    if !matches!(k, StmtKind::CopyInto { .. }) {
        return carries(tcx, ty);
    }
    copy_holds_handles(tcx, ty)
}

pub fn stores_of(bodies: &[&Body], tcx: &TyCtx) -> Stores {
    let mut out: Stores = bodies.iter().map(|b| (b.name.clone(), HashSet::new())).collect();
    loop {
        let mut grew = false;
        for body in bodies {
            // May-origins: a local that two paths join may name several arguments; sets only grow.
            let mut alias: HashMap<Local, BTreeSet<usize>> = HashMap::new();
            for (k, i) in body.locals.iter().enumerate().filter(|(_, d)| d.kind == LocalKind::Arg).map(|(i, _)| i).enumerate() {
                alias.entry(Local(i as u32)).or_default().insert(k);
            }
            let flows = |alias: &mut HashMap<Local, BTreeSet<usize>>| {
                let mut changed = false;
                for s in body.blocks.iter().flat_map(|b| &b.stmts) {
                    let (dst, src) = match (copy_like(&s.kind), &s.kind) {
                        // A projected source (`x = a.field`) is reached from `a`: it keeps `a`'s origins (#424).
                        (Some((d, x)), _) if d.is_bare() && retains(body, tcx, &s.kind, x) => (d, x),
                        (_, StmtKind::Borrow { dst, src, .. }) if dst.is_bare() => (dst, src),
                        _ => continue,
                    };
                    if let Some(from) = alias.get(&src.local).cloned() {
                        let to = alias.entry(dst.local).or_default();
                        let before = to.len();
                        to.extend(from);
                        changed |= to.len() != before;
                    }
                }
                changed
            };
            while flows(&mut alias) {}
            let mut found: HashSet<(usize, usize)> = HashSet::new();
            for s in body.blocks.iter().flat_map(|b| &b.stmts) {
                if let Some((dst, src)) = copy_like(&s.kind) {
                    // Only a value that can hold a handle is a store of one (`dst.id = src.id` copies an `i32`).
                    if !retains(body, tcx, &s.kind, src) {
                        continue;
                    }
                    if let (false, Some(js), Some(is)) = (dst.is_bare(), alias.get(&dst.local), alias.get(&src.local)) {
                        found.extend(is.iter().flat_map(|i| js.iter().map(move |j| (*i, *j))).filter(|(i, j)| i != j));
                    }
                }
            }
            // Creating a closure that stores one capture into another is such a store, whenever it is called.
            for s in body.blocks.iter().flat_map(|b| &b.stmts) {
                if let StmtKind::Assign(_, Rvalue::Closure { function, captures, .. }) = &s.kind {
                    for &(k, l) in out.get(function).into_iter().flatten() {
                        let at = |n: usize| captures.get(n).and_then(|a| a.place()).and_then(|p| alias.get(&p.local)).cloned().unwrap_or_default();
                        let (is, js) = (at(k), at(l));
                        found.extend(is.iter().flat_map(|i| js.iter().map(move |j| (*i, *j))).filter(|(i, j)| i != j));
                    }
                }
            }
            for t in body.blocks.iter().filter_map(|b| b.term.as_ref()) {
                if let TermKind::Call { callee, args, .. } = &t.kind {
                    for &(k, l) in out.get(callee).into_iter().flatten() {
                        let at = |n: usize| arg_local(body, tcx, args.get(n)).and_then(|l| alias.get(&l)).cloned().unwrap_or_default();
                        let (is, js) = (at(k), at(l));
                        found.extend(is.iter().flat_map(|i| js.iter().map(move |j| (*i, *j))).filter(|(i, j)| i != j));
                    }
                }
            }
            // A closure called here stores the caller's captured owners / actual arguments. Two captures: stored at creation.
            let callees = callees_of(body);
            for (bi, block) in body.blocks.iter().enumerate() {
                if let (Some(held), Some(Terminator { kind: TermKind::CallClosure { callee, args, .. }, .. })) = (callees.get(&BlockId(bi as u32)), &block.term) {
                    for (src, dst) in closure_call_pairs(held, callee.place().map(|p| p.local), args, &out, body, tcx) {
                        if let (Some(is), Some(js)) = (alias.get(&src), alias.get(&dst)) {
                            found.extend(is.iter().flat_map(|i| js.iter().map(move |j| (*i, *j))).filter(|(i, j)| i != j));
                        }
                    }
                }
            }
            let mine = out.get_mut(&body.name).expect("every body is listed");
            for f in found {
                grew |= mine.insert(f);
            }
        }
        if !grew {
            return out;
        }
    }
}

type Closures = Vec<(String, Vec<Option<Local>>)>;

/// What a local may hold as a callable: closure literals it was bound to, and whether it may also hold something
/// unseen (a parameter, a call result, a field read). Unseen never means "no effects" (#420 review).
#[derive(Clone, PartialEq)]
struct Held {
    known: Closures,
    unknown: bool,
}

impl Held {
    fn unseen() -> Held {
        Held { known: Vec::new(), unknown: true }
    }
}

type Flow = HashMap<Local, Held>;

fn join_flow(into: &mut Flow, from: &Flow) -> bool {
    let mut changed = false;
    let keys: Vec<Local> = into.keys().chain(from.keys()).copied().collect();
    for l in keys {
        let mut m = into.get(&l).cloned().unwrap_or_else(Held::unseen);
        let b = from.get(&l).cloned().unwrap_or_else(Held::unseen);
        m.unknown |= b.unknown;
        for c in b.known {
            if !m.known.contains(&c) {
                m.known.push(c);
            }
        }
        if into.get(&l) != Some(&m) {
            into.insert(l, m);
            changed = true;
        }
    }
    changed
}

/// For each block ending in a `CallClosure`: what its callee may be there. Forward dataflow over the CFG: an assignment
/// replaces what a local held (strong update), paths join by union.
fn callees_of(body: &Body) -> HashMap<BlockId, Held> {
    let mut entry: HashMap<BlockId, Flow> = HashMap::from([(BlockId(0), Flow::new())]);
    let mut out = HashMap::new();
    let mut work = vec![BlockId(0)];
    while let Some(id) = work.pop() {
        let mut st = entry[&id].clone();
        let block = &body.blocks[id.0 as usize];
        for s in &block.stmts {
            let held = match &s.kind {
                StmtKind::Assign(d, Rvalue::Closure { function, captures, .. }) if d.is_bare() => {
                    Some((d.local, Held { known: vec![(function.clone(), captures.iter().map(|c| c.place().map(|p| p.local).filter(|_| c.place().is_some_and(|p| p.is_bare()))).collect())], unknown: false }))
                }
                StmtKind::Assign(d, Rvalue::Use(Operand::Copy(x) | Operand::Move(x))) | StmtKind::Borrow { dst: d, src: x, .. } | StmtKind::Move { dst: d, src: x } | StmtKind::CopyInto { dst: d, src: x, .. }
                    if d.is_bare() && x.is_bare() =>
                {
                    Some((d.local, st.get(&x.local).cloned().unwrap_or_else(Held::unseen)))
                }
                _ => None,
            };
            if let Some((l, h)) = held {
                st.insert(l, h);
                continue;
            }
            s.kind.walk(&mut |u| {
                if let Use::Def(p) = u {
                    if p.is_bare() {
                        st.insert(p.local, Held::unseen());
                    }
                }
            });
        }
        if let Some(t) = &block.term {
            if let TermKind::CallClosure { callee, .. } = &t.kind {
                out.insert(id, callee.place().filter(|p| p.is_bare()).and_then(|p| st.get(&p.local).cloned()).unwrap_or_else(Held::unseen));
            }
            t.kind.walk(&mut |u| match u {
                Use::Def(p) if p.is_bare() => {
                    st.insert(p.local, Held::unseen());
                }
                Use::Local(l) => {
                    st.insert(l, Held::unseen());
                }
                _ => {}
            });
            for next in t.kind.successors() {
                let changed = match entry.get_mut(&next) {
                    Some(e) => join_flow(e, &st),
                    None => {
                        entry.insert(next, st.clone());
                        true
                    }
                };
                if changed {
                    work.push(next);
                }
            }
        }
    }
    out
}

/// The actual `(source, destination)` locals a closure call may store: the stores of every known closure it may run,
/// and, when it may be something unseen, any actual argument into any other (a callback can do anything with them).
fn closure_call_pairs(held: &Held, callee: Option<Local>, args: &[Operand], stores: &Stores, body: &Body, tcx: &TyCtx) -> Vec<(Local, Local)> {
    let mut out = Vec::new();
    for (function, caps) in &held.known {
        let mut pairs: Vec<_> = stores.get(function).into_iter().flatten().copied().filter(|(k, l)| *k >= caps.len() || *l >= caps.len()).collect();
        pairs.sort_unstable();
        out.extend(pairs.into_iter().filter_map(|(k, l)| Some((closure_arg(k, caps, args, body, tcx)?, closure_arg(l, caps, args, body, tcx)?))));
    }
    if held.unknown {
        for n in 0..args.len() {
            for m in 0..args.len() {
                if let (true, Some(src), Some(dst)) = (n != m, closure_arg(n, &[], args, body, tcx), closure_arg(m, &[], args, body, tcx)) {
                    out.push((src, dst));
                }
            }
            // ... or into the closure's own environment.
            out.extend(callee.zip(closure_arg(n, &[], args, body, tcx)).map(|(c, a)| (a, c)));
        }
    }
    out
}

/// The local an actual argument reaches, when what it passes can hold a handle. A place whose type cannot be resolved
/// is assumed to (never silently dropped); `inner.id` passes an `i32`, which no callee can store as an object.
fn carrying(body: &Body, tcx: &TyCtx, p: &Place) -> bool {
    place_ty(body, tcx, p).is_none_or(|ty| carries(tcx, ty))
}

fn arg_local(body: &Body, tcx: &TyCtx, a: Option<&Operand>) -> Option<Local> {
    a.and_then(|a| a.place()).filter(|p| carrying(body, tcx, p)).map(|p| p.local)
}

/// The local a closure body's argument `n` is at a `CallClosure`: its captures come first, then the actual arguments.
fn closure_arg(n: usize, caps: &[Option<Local>], args: &[Operand], body: &Body, tcx: &TyCtx) -> Option<Local> {
    match n.checked_sub(caps.len()) {
        None => caps[n],
        Some(m) => arg_local(body, tcx, args.get(m)),
    }
}

/// `(span of the storing statement, message)` in the wording of `escape.rs`.
pub fn check(body: &Body, stores: &Stores, tcx: &TyCtx) -> Vec<(Span, String)> {
    let mut found = Vec::new();
    // shortcut: one visit per block and one depth per local (no join of paths), enough for the corpus; redo as dataflow when #243 moves the remaining rules.
    // depth of the arena a local's object was allocated in (0 = outlives every region) and whether that is a loop.
    let mut alloc: HashMap<Local, BTreeSet<(usize, bool)>> = HashMap::new();
    // the source name a temporary carries, for the message of a store through a call.
    let mut named: HashMap<Local, String> = HashMap::new();
    let stored_msg = |name: &str, in_loop: bool| {
        if in_loop {
            format!("`{name}` is declared inside a loop, so it is freed on every iteration; {LOOP_HINT}")
        } else {
            format!("`{name}` is freed before the value that stores it, but that value would still point at it; build it directly in the constructor, or declare it at the top level of the function")
        }
    };
    let callees = callees_of(body);
    // A DFS visits a join before the other branch assigned its alternative: repeat until the may-maps stop growing.
    loop {
        let before = (alloc.values().map(BTreeSet::len).sum::<usize>(), named.len());
        let mut seen = HashSet::new();
        let mut work = vec![(BlockId(0), Vec::<RegionId>::new())];
        while let Some((id, mut stack)) = work.pop() {
            if !seen.insert(id) {
                continue;
            }
            let block = &body.blocks[id.0 as usize];
            for (si, s) in block.stmts.iter().enumerate() {
                match &s.kind {
                    StmtKind::RegionEnter(r) => stack.push(*r),
                    StmtKind::RegionExit(r) => stack.retain(|x| x != r),
                    StmtKind::Alloc { dst, kind: AllocKind::Object { .. } | AllocKind::EnumSlot { .. }, arena } if dst.is_bare() => {
                        let depth = match arena {
                            ArenaTarget::Current => stack.len(),
                            ArenaTarget::Region(r) => stack.iter().position(|x| x == r).map_or(0, |i| i + 1),
                            _ => 0,
                        };
                        let in_loop = stack.iter().any(|r| matches!(body.regions[r.0 as usize].site, RegionSite::For | RegionSite::While));
                        alloc.entry(dst.local).or_default().insert((depth, in_loop));
                    }
                    StmtKind::Assign(dst, Rvalue::Use(Operand::Copy(src) | Operand::Move(src))) | StmtKind::Move { dst, src } | StmtKind::CopyInto { dst, src, .. } if src.is_bare() && retains(body, tcx, &s.kind, src) => {
                        if dst.is_bare() && dst.local == body.ret {
                            // `return a` of an object declared in a loop body: freed on every iteration.
                            if let (true, Some(name)) = (alloc.get(&src.local).is_some_and(|a| a.iter().any(|(_, l)| *l)), body.local(src.local).and_then(|l| l.name.clone())) {
                                found.push((s.span, format!("`{name}` is declared inside a loop, so it is freed on every iteration; {LOOP_HINT}")));
                            }
                        } else if dst.is_bare() {
                            // `val n = <temp>` keeps the allocation's depth.
                            if let Some(a) = alloc.get(&src.local).cloned() {
                                alloc.entry(dst.local).or_default().extend(a);
                            }
                            if let Some(n) = body.local(src.local).and_then(|l| l.name.clone()).or_else(|| named.get(&src.local).cloned()) {
                                named.insert(dst.local, n);
                            }
                        } else if let (Some(owners), Some(values)) = (alloc.get(&dst.local), alloc.get(&src.local)) {
                            let name = body.local(src.local).and_then(|l| l.name.clone());
                            if let (Some(in_loop), Some(name)) = (violation(owners, values), name) {
                                found.push((s.span, stored_msg(&name, in_loop)));
                            }
                        }
                    }
                    StmtKind::Assign(dst, Rvalue::Closure { function, captures, arena, .. }) => {
                        // A captureless closure's environment is a constant (codegen/llvm/lower.rs): it outlives every region.
                        if dst.is_bare() && !captures.is_empty() {
                            let at = |r: &RegionId| stack.iter().position(|x| x == r).map_or(0, |i| i + 1);
                            let depth = match arena {
                                ArenaTarget::Current => stack.len(),
                                ArenaTarget::Region(r) => at(r),
                                // #565: the home of a captured variable is judged here as the region of its local. Homes of two
                                // variables cannot be compared by depth, so the store is refused as it was before the builder
                                // named them.
                                ArenaTarget::Home(h) => at(&body.locals[h.0 as usize].region),
                                _ => 0,
                            };
                            let in_loop = stack.iter().any(|r| matches!(body.regions[r.0 as usize].site, RegionSite::For | RegionSite::While));
                            alloc.entry(dst.local).or_default().insert((depth, in_loop));
                        }
                        let mut pairs: Vec<_> = stores.get(function).into_iter().flatten().copied().collect();
                        pairs.sort_unstable();
                        for (k, l) in pairs {
                            let local = |n: usize| captures.get(n).and_then(|a| a.place()).map(|p| p.local);
                            let (Some(src), Some(dst)) = (local(k), local(l)) else { continue };
                            if let (Some(owners), Some(values)) = (alloc.get(&dst), alloc.get(&src)) {
                                let name = body.local(src).and_then(|d| d.name.clone()).or_else(|| named.get(&src).cloned());
                                if let (Some(in_loop), Some(name)) = (violation(owners, values), name) {
                                    // A closure literal has no span of its own: point at the next statement that has one.
                                    let at = std::iter::once(s.span).chain(block.stmts[si + 1..].iter().map(|n| n.span)).chain(block.term.iter().map(|t| t.span)).find(|sp| sp.start != sp.end).unwrap_or(s.span);
                                    found.push((at, stored_msg(&name, in_loop)));
                                }
                            }
                        }
                    }
                    // `&rw h` is the object `h` itself.
                    StmtKind::Borrow { dst, src, .. } if dst.is_bare() && src.is_bare() => {
                        if let Some(a) = alloc.get(&src.local).cloned() {
                            alloc.entry(dst.local).or_default().extend(a);
                        }
                    }
                    _ => {}
                }
            }
            if let Some(t) = &block.term {
                // A callable returned by a call owns its environment from the region it lands in.
                if let TermKind::Call { dest, .. } | TermKind::CallClosure { dest, .. } = &t.kind {
                    if dest.is_bare() && body.local(dest.local).is_some_and(|d| tcx.is_callable(d.ty)) {
                        let in_loop = stack.iter().any(|r| matches!(body.regions[r.0 as usize].site, RegionSite::For | RegionSite::While));
                        alloc.entry(dest.local).or_default().insert((stack.len(), in_loop));
                    }
                }
                // A callee that stores one argument into another is a store of the caller's objects.
                if let TermKind::Call { callee, args, .. } = &t.kind {
                    let mut pairs: Vec<_> = stores.get(callee).into_iter().flatten().copied().collect();
                    pairs.sort_unstable();
                    for (k, l) in pairs {
                        let local = |n: usize| arg_local(body, tcx, args.get(n));
                        let (Some(src), Some(dst)) = (local(k), local(l)) else { continue };
                        if let (Some(owners), Some(values)) = (alloc.get(&dst), alloc.get(&src)) {
                            let name = body.local(src).and_then(|d| d.name.clone()).or_else(|| named.get(&src).cloned());
                            if let (Some(in_loop), Some(name)) = (violation(owners, values), name) {
                                found.push((t.span, stored_msg(&name, in_loop)));
                            }
                        }
                    }
                }
                if let (TermKind::CallClosure { callee, args, .. }, Some(held)) = (&t.kind, callees.get(&id)) {
                    for (src, dst) in closure_call_pairs(held, callee.place().map(|p| p.local), args, stores, body, tcx) {
                        if let (Some(owners), Some(values)) = (alloc.get(&dst), alloc.get(&src)) {
                            let name = body.local(src).and_then(|d| d.name.clone()).or_else(|| named.get(&src).cloned());
                            if let (Some(in_loop), Some(name)) = (violation(owners, values), name) {
                                found.push((t.span, stored_msg(&name, in_loop)));
                            }
                        }
                    }
                }
                for next in t.kind.successors() {
                    work.push((next, stack.clone()));
                }
            }
        }
        if before == (alloc.values().map(BTreeSet::len).sum::<usize>(), named.len()) {
            break;
        }
    }
    let mut once = HashSet::new();
    found.retain(|(sp, m)| once.insert((sp.start, sp.end, m.clone())));
    found
}

/// Whether some possible value is declared in a region that closes before some possible owner's; the value's loop flag.
fn violation(owners: &BTreeSet<(usize, bool)>, values: &BTreeSet<(usize, bool)>) -> Option<bool> {
    values.iter().filter(|(v, _)| owners.iter().any(|(o, _)| v > o)).map(|(_, l)| *l).max()
}

const LOOP_HINT: &str = "declare it before the loop and return it from inside, or build the returned value outside the loop";
