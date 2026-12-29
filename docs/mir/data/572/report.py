"""report.py OUT: the medians of `measure.sh run`. BLOCKED: the two copies of the base differ by more than 2.5 %, so there is no result. over: more
than 5 % above the base."""
import collections
import pathlib
import statistics
import sys

out = pathlib.Path(sys.argv[1])
seen = collections.defaultdict(list)
for line in (out / 'stage.tsv').read_text().splitlines():
    v, _, inp, what, x = line.split('\t')
    seen['stage', inp, what, v].append(float(x))
for line in (out / 'build.tsv').read_text().splitlines():
    v, _, inp, wall, cpu, rss = line.split('\t')
    for what, x in (('wall_s', wall), ('cpu_s', cpu), ('rss_kb', rss)):
        seen['build', inp, what, v].append(float(x))
print('kind   input      what          base        new      delta  new/base   A/A  verdict  n')
for kind, inp, what in sorted({k[:3] for k in seen}):
    base, new, again = (statistics.median(seen[kind, inp, what, v]) for v in ('base', 'new', 'again'))
    noise, ratio = abs(again - base) / base, new / base
    verdict = 'BLOCKED' if noise > 0.025 else 'over' if ratio > 1.05 else 'ok'
    print(f'{kind:6} {inp:10} {what:7} {base:10.2f} {new:10.2f} {new - base:+10.2f}    {ratio:6.3f} {noise:5.1%}  {verdict:7}  {len(seen[kind, inp, what, "new"])}')
