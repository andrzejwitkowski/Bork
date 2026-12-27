"""lockstep.py BASE NEW : the steps of lockstep.rs before and after `Pv::Many`. Until a sequence has a `Many` both prove the same. From then on NEW may prove less. What it
proves and BASE does not is listed: allowed is only T17, an object with the evidence of a field read through a `Many` holder, which BASE lost at a later join. Exit 1 if there is another,
or if fewer than half of the sequences reach `Many`."""
import collections, sys
rank = {'sp': '01', 'claims': '10', 'instance': '-oc', 'identity': 'UOC'}                       # from proves nothing to proves most
def parts(a): return [('sp', a[0]), ('claims', a[1])] + [('instance', c) for c in a[2:5]] + [('identity', a[5])]
same = less = tagged = steps = 0; bad = []; lost, seqs, kinds = set(), set(), collections.Counter()
with open(sys.argv[1]) as f, open(sys.argv[2]) as g:
    for old, new in zip(f, g, strict=True):
        if old.startswith('END'): assert old == new; break
        a, b = old.split(), new.split(); assert a[:4] == b[:4], (old, new)
        steps += 1; seqs.add(a[0])
        if b[9] == '1' or any(x[6] == '1' for x in b[4:9]): lost.add(a[0])
        for l, x, y in zip('xyhgo', a[4:9], b[4:9]):
            if x[:6] == y[:6]: same += 1; continue
            if a[0] not in lost: bad.append(f'before any Many: {l} {" ".join(a[:4])}: {x} -> {y}'); continue
            up = [k for (k, p), (_, q) in zip(parts(x), parts(y)) if rank[k].index(q) > rank[k].index(p)]
            if not up: less += 1; continue
            if y[8] == '1' and x[7] == '1': tagged += 1; kinds[a[2], ' '.join(sorted(set(up)))] += 1
            else: bad.append(f'proves more: {l} {" ".join(a[:4])}: {x} -> {y} ({" ".join(up)})')
print(f'{len(seqs)} sequences, {steps} steps, {len(lost)} sequences reach Many')
print(f'answers about an object: {same} the same, {less} NEW proves less, {tagged} T17, {len(bad)} NOT EXPLAINED')
for k, n in kinds.most_common(8): print('  T17 at', *k, n)
print('\n'.join(bad[:20])); sys.exit(bool(bad) or 2 * len(lost) < len(seqs))
