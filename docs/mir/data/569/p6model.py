"""Model of `fixpoint`, `cap`, `join_pv` and the copy of a reference (`ref_val_pairs` + `set_ref_pv`), rules read from src/mir/lease.rs @ 6e9944c.
References only, every root the same. Not the compiler. A way is (arenas | None, poison)."""
import random
from collections import deque
MAX, UN, PO, MANY = 8, (None, False), (None, True), frozenset(['MANY'])

def cap(v, absorb):
    if absorb: return MANY if 'MANY' in v or len(v) > MAX else v
    return v if len(v) <= MAX else frozenset([PO if any(p or m for m, p in v) else UN])
def join(a, b, absorb):
    out = {}
    for l in set(a) | set(b):
        v = cap(a.get(l, frozenset()) | b.get(l, frozenset()), absorb)
        out[l] = v if l in a and l in b else cap(v | {UN}, absorb)
    return out
def copy(st, src):
    if 'MANY' in st[src]: return MANY
    if any(m is None for m, _ in st[src]): return frozenset([UN])
    return frozenset([(frozenset().union(*(m for m, _ in st[src])), False)])

# 16 structural nodes: 2 while, 6 if, 8 copies
P = [('while', [('if', [], [('if', [], [('r0', 'a1')]), ('if', [], [('r1', 'r0')])]),
                ('if', [('while', [('r0', 'a2'), ('r1', 'a3')]), ('if', [('r1', 'a4')], []), ('r2', 'r0')],
                       [('if', [('r0', 'r1')], [('r1', 'a5')])])])]
def lower(ns, then_first=True, body_first=True):
    B = [([], [])]
    def new(): B.append(([], [])); return len(B) - 1
    def go(ns, cur):
        for n in ns:
            if n[0] == 'if':
                t, e, j = new(), new(), new()
                B[cur][1].extend([t, e] if then_first else [e, t])
                B[go(n[1], t)][1].append(j); B[go(n[2], e)][1].append(j); cur = j
            elif n[0] == 'while':
                h, b, x = new(), new(), new()
                B[cur][1].append(h); B[h][1].extend([b, x] if body_first else [x, b])
                B[go(n[1], b)][1].append(h); cur = x
            else: B[cur][0].append(n)
        return cur
    go(ns, 0); return B
def step(B, i, st):
    st = dict(st)
    for d, s in B[i][0]: st[d] = copy(st, s)
    return st
def solve(B, entry, order, rng=None, absorb=False, limit=5000):
    at, work, seen, visits = {0: entry}, deque([0]), {}, 0
    while work:
        if order != 'random':                      # the whole state and the queue, no hash alone
            key = (frozenset((i, frozenset(s.items())) for i, s in at.items()), tuple(work))
            if key in seen: return f'cycle(start={seen[key]}, period={visits - seen[key]}, blocks={len(B)})', None
            seen[key] = visits
        if visits == limit: return f'limit {limit}', None
        i = work.popleft() if order == 'fifo' else work.pop() if order == 'lifo' else (work.rotate(-rng.randrange(len(work))) or work.popleft())
        visits += 1
        out = step(B, i, at[i])
        for n in B[i][1]:
            m = out if n not in at else join(at[n], out, absorb)
            if at.get(n) != m: at[n] = m; work.append(n)
    return f'settles after {visits}', at
def replay(B, at, absorb): return sum(join(at[n], step(B, i, at[i]), absorb) != at[n] for i in at for n in B[i][1])

one = lambda a: frozenset([(frozenset([a]), False)])
def entry(r1, r2): return {**{f'a{i}': one(f'a{i}') for i in range(8)}, 'r0': one('a0'), 'r1': one(r1), 'r2': one(r2)}
B, E = lower(P), entry('a6', 'a7')
for absorb in (False, True):
    print('absorbing Many' if absorb else 'cap of main')
    for order in ('fifo', 'lifo'):
        r, at = solve(B, E, order, absorb=absorb)
        print(' ', order, r, '' if at is None else f'replay violations {replay(B, at, absorb)}')
    runs = [solve(B, E, 'random', random.Random(s), absorb)[1] for s in range(200)]
    done = [a for a in runs if a is not None]
    print('  random, seeds 0-199: settled', len(done), 'not a fixpoint', sum(replay(B, a, absorb) > 0 for a in done),
          'distinct final states', len({frozenset((i, frozenset(s.items())) for i, s in a.items()) for a in done}))
