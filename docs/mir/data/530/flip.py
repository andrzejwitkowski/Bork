"""flip.py BASE.tsv NEW.tsv : where two versions of the verifier answer differently about a planner mistake (flip.rs). Every line where BASE refuses and NEW accepts has to be explained: NEW is right only
if the edited arena is one the reference of the finding cannot point at."""
import collections, re, sys
def load(f): return {tuple(l.rstrip('\n').split('\t')[1:5]): l.rstrip('\n').split('\t')[5:] for l in open(f) if l.startswith('FLIP')}
a, b = load(sys.argv[1]), load(sys.argv[2]); assert a.keys() == b.keys(), (len(a), len(b), list(a.keys() ^ b.keys())[:3])
print(f'{len(a)} arenas:', ', '.join(f'{n} {x} by BASE and {y} by NEW' for (x, y), n in sorted(collections.Counter((a[k][0], b[k][0]) for k in a).items())))
for k in sorted(a):
    if a[k][0] != b[k][0]: print('\t'.join((*k, f'{a[k][0]} -> {b[k][0]}', (a[k][1] or b[k][1])[:170])))
