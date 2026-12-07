//! Object-lifetime rules on MIR (RFC 0006 M4a, #217): a handle to an object allocated in an inner region that is
//! stored into an object that outlives that region. Run by `check` on the MIR `bork build` lowers.
//!
//! Not here, and staying in `escape.rs`: `return_via_var`, an alias returned, and the rest of "returning a value whose
//! bytes live in an inner region". MIR sees those objects allocated in the result sink, which is correct for the
//! lifetime, so rejecting them is a language rule, not a lifetime fact.

use std::collections::{BTreeSet, HashMap, HashSet};

use super::body::*;
use crate::region_walk::RegionSite;
use crate::span::Span;

/// For each body (by name): the pairs `(i, j)` such that it stores the handle held by argument `i` into an object reached
/// from argument `j`, directly or through the calls it makes. Flow-insensitive (aliases: copies and borrows of an argument).
/// A call is then a store of its caller's argument: the same lifetime rule as a direct store applies to it.
pub type Stores = HashMap<String, HashSet<(usize, usize)>>;

pub fn stores_of(bodies: &[&Body]) -> Stores {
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
                    let (dst, src) = match &s.kind {
                        // A projected source (`x = a.field`) is reached from `a`: it keeps `a`'s origins (#424).
                        StmtKind::Assign(d, Rvalue::Use(Operand::Copy(x) | Operand::Move(x))) if d.is_bare() => (d, x),
                        StmtKind::Borrow { dst, src, .. } if dst.is_bare() => (dst, src),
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
                if let StmtKind::Assign(dst, Rvalue::Use(Operand::Copy(src) | Operand::Move(src))) = &s.kind {
                    if let (false, Some(js), Some(is)) = (dst.is_bare(), alias.get(&dst.local), alias.get(&src.local)) {
                        found.extend(is.iter().flat_map(|i| js.iter().map(move |j| (*i, *j))).filter(|(i, j)| i != j));
                    }
                }
            }
            // Creating a closure that stores one capture into another is such a store, whenever it is called.
            for s in body.blocks.iter().flat_map(|b| &b.stmts) {
                if let StmtKind::Assign(_, Rvalue::Closure { function, captures, .. }) = &s.kind {
                    for &(k, l) in out.get(function).into_iter().flatten() {
                        let at = |n: usize| captures.get(n).and_then(|a| a.place()).filter(|p| p.is_bare()).and_then(|p| alias.get(&p.local)).cloned().unwrap_or_default();
                        let (is, js) = (at(k), at(l));
                        found.extend(is.iter().flat_map(|i| js.iter().map(move |j| (*i, *j))).filter(|(i, j)| i != j));
                    }
                }
            }
            for t in body.blocks.iter().filter_map(|b| b.term.as_ref()) {
                if let TermKind::Call { callee, args, .. } = &t.kind {
                    for &(k, l) in out.get(callee).into_iter().flatten() {
                        let at = |n: usize| args.get(n).and_then(|a| a.place()).filter(|p| p.is_bare()).and_then(|p| alias.get(&p.local)).cloned().unwrap_or_default();
                        let (is, js) = (at(k), at(l));
                        found.extend(is.iter().flat_map(|i| js.iter().map(move |j| (*i, *j))).filter(|(i, j)| i != j));
                    }
                }
            }
            // A closure called here stores the caller's captured owners / actual arguments. Two captures: stored at creation.
            let closures = closures_of(body);
            for t in body.blocks.iter().filter_map(|b| b.term.as_ref()) {
                if let TermKind::CallClosure { callee, args, .. } = &t.kind {
                    for (function, caps) in callee.place().filter(|p| p.is_bare()).and_then(|p| closures.get(&p.local)).into_iter().flatten() {
                        for &(k, l) in out.get(function).into_iter().flatten().filter(|(k, l)| *k >= caps.len() || *l >= caps.len()) {
                            let at = |n: usize| closure_arg(n, caps, args).and_then(|l| alias.get(&l)).cloned().unwrap_or_default();
                            let (is, js) = (at(k), at(l));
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

/// The closures a local may hold: `(function, bare capture locals)`, followed through copies. Flow-insensitive, sets only grow.
fn closures_of(body: &Body) -> HashMap<Local, Vec<(String, Vec<Option<Local>>)>> {
    let mut out: HashMap<Local, Vec<(String, Vec<Option<Local>>)>> = HashMap::new();
    loop {
        let mut changed = false;
        for s in body.blocks.iter().flat_map(|b| &b.stmts) {
            let (dst, add): (Local, Vec<_>) = match &s.kind {
                StmtKind::Assign(d, Rvalue::Closure { function, captures, .. }) if d.is_bare() => {
                    (d.local, vec![(function.clone(), captures.iter().map(|c| c.place().filter(|p| p.is_bare()).map(|p| p.local)).collect())])
                }
                StmtKind::Assign(d, Rvalue::Use(Operand::Copy(x) | Operand::Move(x))) if d.is_bare() && x.is_bare() => (d.local, out.get(&x.local).cloned().unwrap_or_default()),
                _ => continue,
            };
            let to = out.entry(dst).or_default();
            for c in add {
                if !to.contains(&c) {
                    to.push(c);
                    changed = true;
                }
            }
        }
        if !changed {
            return out;
        }
    }
}

/// The local a closure body's argument `n` is at a `CallClosure`: its captures come first, then the actual arguments.
fn closure_arg(n: usize, caps: &[Option<Local>], args: &[Operand]) -> Option<Local> {
    match n.checked_sub(caps.len()) {
        None => caps[n],
        Some(m) => args.get(m).and_then(|a| a.place()).filter(|p| p.is_bare()).map(|p| p.local),
    }
}

/// `(span of the storing statement, message)` in the wording of `escape.rs`.
pub fn check(body: &Body, stores: &Stores) -> Vec<(Span, String)> {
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
    let closures = closures_of(body);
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
                    StmtKind::Assign(dst, Rvalue::Use(Operand::Copy(src) | Operand::Move(src))) if src.is_bare() => {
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
                    StmtKind::Assign(_, Rvalue::Closure { function, captures, .. }) => {
                        let mut pairs: Vec<_> = stores.get(function).into_iter().flatten().copied().collect();
                        pairs.sort_unstable();
                        for (k, l) in pairs {
                            let local = |n: usize| captures.get(n).and_then(|a| a.place()).filter(|p| p.is_bare()).map(|p| p.local);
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
                // A callee that stores one argument into another is a store of the caller's objects.
                if let TermKind::Call { callee, args, .. } = &t.kind {
                    let mut pairs: Vec<_> = stores.get(callee).into_iter().flatten().copied().collect();
                    pairs.sort_unstable();
                    for (k, l) in pairs {
                        let local = |n: usize| args.get(n).and_then(|a| a.place()).filter(|p| p.is_bare()).map(|p| p.local);
                        let (Some(src), Some(dst)) = (local(k), local(l)) else { continue };
                        if let (Some(owners), Some(values)) = (alloc.get(&dst), alloc.get(&src)) {
                            let name = body.local(src).and_then(|d| d.name.clone()).or_else(|| named.get(&src).cloned());
                            if let (Some(in_loop), Some(name)) = (violation(owners, values), name) {
                                found.push((t.span, stored_msg(&name, in_loop)));
                            }
                        }
                    }
                }
                if let TermKind::CallClosure { callee, args, .. } = &t.kind {
                    for (function, caps) in callee.place().filter(|p| p.is_bare()).and_then(|p| closures.get(&p.local)).into_iter().flatten() {
                        let mut pairs: Vec<_> = stores.get(function).into_iter().flatten().copied().filter(|(k, l)| *k >= caps.len() || *l >= caps.len()).collect();
                        pairs.sort_unstable();
                        for (k, l) in pairs {
                            let (Some(src), Some(dst)) = (closure_arg(k, caps, args), closure_arg(l, caps, args)) else { continue };
                            if let (Some(owners), Some(values)) = (alloc.get(&dst), alloc.get(&src)) {
                                let name = body.local(src).and_then(|d| d.name.clone()).or_else(|| named.get(&src).cloned());
                                if let (Some(in_loop), Some(name)) = (violation(owners, values), name) {
                                    found.push((t.span, stored_msg(&name, in_loop)));
                                }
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
