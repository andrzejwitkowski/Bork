"""Checks Theorem F and Corollary F3 (RFC 0008 §9.7) on random small multigraphs, and that every premise is needed. usage: model.py [seconds]"""
import random, sys, time

def reach(start, succ):
    seen, stack = set(start), list(start)
    while stack:
        for w in succ[stack.pop()]:
            if w not in seen: seen.add(w); stack.append(w)
    return seen

def analyse(K, edges, S, cut, bug=None):
    """`policy::analyze`: visits grow in the order of discovery; a target in `cut` that is not in the set yet is not added."""
    F, at, E = [], {}, []
    for k in K: at[k] = len(F); F.append(k)
    i = 0
    while i < len(F):
        u = F[i]; i += 1
        for w in edges[u]:
            if w not in at:
                if w in cut: continue
                at[w] = len(F); F.append(w)
            elif bug == 'edge_to_live_seed' and w in cut: continue
            E.append((u, w))
    internal = dict.fromkeys(F, 0)
    for _, w in E: internal[w] += 1
    if bug == 'subtract_unvisited':  # counts every lease of D, not only those of visited owners
        internal = {v: sum(t == v for u in range(len(edges)) for t in edges[u]) for v in F}
    succ = {v: [] for v in F}
    for u, w in E: succ[u].append(w)
    marked = reach([v for v in F if S[v] > internal[v]], succ)
    return [v for v in F if v not in marked], len(F) + len(E)

rng = random.Random(502); end = time.time() + float(sys.argv[1] if len(sys.argv) > 1 else 20)
n_cases = cut_cases = garbage_cases = live_seed_in_cut = 0; caught = {}
while time.time() < end:
    n = rng.randint(1, 8); p = rng.choice([.1, .2, .35])
    edges = [[w for w in range(n) for _ in range(rng.choice([1, 1, 2])) if w != u and rng.random() < p] for u in range(n)]
    for e in edges: rng.shuffle(e)
    ext = [rng.choice([0, 0, 0, 1, 2]) for _ in range(n)]
    S = [ext[v] + sum(t == v for e in edges for t in e) for v in range(n)]
    live = reach([v for v in range(n) if ext[v]], edges); dead = set(range(n)) - live
    K = [v for v in range(n) if rng.random() < .5]; rng.shuffle(K)
    for g in dead:                                   # CI: some seed reaches every dead arena
        if g not in reach(K, edges): K.append(g)
    L = {v for v in live if rng.random() < rng.choice([.3, 1])}
    full, work = analyse(K, edges, S, set()); got, less = analyse(K, edges, S, L)
    assert set(full) == dead == set(got), (edges, ext, K, L)
    assert full == got, 'order'
    assert less <= work
    n_cases += 1; cut_cases += less < work; garbage_cases += bool(dead); live_seed_in_cut += bool(L & set(K))
    def bad(name, g):
        if set(g) != dead:
            kind = 'destroys a live arena' if set(g) - dead else 'leaks'
            caught.setdefault(name, {}).setdefault(kind, 0); caught[name][kind] += 1
    if dead: bad('cut at a dead arena', analyse(K, edges, S, L | {rng.choice(sorted(dead))})[0])
    bad('leases of unvisited owners subtracted', analyse(K, edges, S, L, 'subtract_unvisited')[0])
    bad('edge to a live seed not recorded', analyse(K, edges, S, L, 'edge_to_live_seed')[0])
    if K: bad('a seed lost (CI broken)', analyse(K[1:], edges, S, L)[0])
    bad('a live seed in the cut set dropped as well (Lemma P)', analyse([k for k in K if k not in L], edges, S, L)[0])
print(f'cases {n_cases}, smaller {cut_cases}, with garbage {garbage_cases}, with a seed in L {live_seed_in_cut}: same set, same order')
for name in ('cut at a dead arena', 'leases of unvisited owners subtracted', 'edge to a live seed not recorded', 'a seed lost (CI broken)', 'a live seed in the cut set dropped as well (Lemma P)'):
    print(f'{name}: {caught.get(name, "never wrong")}')
