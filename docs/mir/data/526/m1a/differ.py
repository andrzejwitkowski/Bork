"""differ.py BASE NEW OUT.tsv [FILES] : do two compilers make the same programs? Repo root. BORK_RUNTIME_LIB names the one runtime both link.

Every program of the corpus (programs/build from git, or FILES) is built by both and run under off, tracing, rc, rc-hybrid and EAGER at K = 1, WORK = 0, whatever the caller's environment says.
A program is `same` only if both build it, every run ends in time with the same exit, output and counters, and the IR has one drop less for every rehome less and as many stores and clones.
ANYTHING else is a FAIL: BASE builds and NEW does not, the other way round, neither builds (then it was not compared), a time out, a missing program. Exit 1 if there is one, 0 if there is none.
  may be lower in NEW, never higher   the epoch, its invalidations, those by an attribution, adaptive_backward (../m0/PROOF.md)
  the rest of stderr                  the same, word for word. The two exceptions hold only for values in the lines of the runtime, `bork arena ...:` and `bork gc ...:`
  not compared                        capacities and meta_bytes, which depend on the random seed of the maps, and times
OUT.tsv: one line for every program with the status of both builds."""
import collections, concurrent.futures as cf, hashlib, os, re, subprocess, sys, tempfile
LOWER = {'epoch', 'invalidations', 'invalidations_attribute', 'adaptive_backward'}; SKIP = re.compile(r'capacity|_ns$|^meta_bytes$')
STATISTICS = re.compile(r'bork (arena|gc) \w+: ')
MODES = [('off', '0')]+[(p, e) for p in ('tracing', 'rc', 'rc-hybrid') for e in ('0', '1')]; LIMIT = int(os.environ.get('DIFFER_LIMIT', '20'))
CALLS = {'rehome': r'bork_ref_rehome\w*', 'drop': r'bork_ref_drop_value_ptr', 'store': r'bork_ref_store_take\w*', 'clone': r'bork_ref_clone_same_owner_out'}
CLEAN = {k: v for k, v in os.environ.items() if not k.startswith('BORK_')}

def build(compiler, source, out):
    """The number of calls of each kind in the IR, or why there is no program."""
    env = {**CLEAN, 'BORK_RUNTIME_LIB': os.environ['BORK_RUNTIME_LIB'], 'BORK_DUMP_IR': out+'.ll'}
    try: r = subprocess.run([compiler, 'build', '-o', out, source], capture_output=True, text=True, errors='replace', env=env, timeout=120)
    except subprocess.TimeoutExpired: return None, 'timed out'
    if r.returncode or not os.path.exists(out): return None, f'exit {r.returncode}: '+' '.join(r.stderr.split())[:120]
    ir = open(out+'.ll').read(); return {k: len(re.findall(rf'call void @{v}\(', ir)) for k, v in CALLS.items()}, 'ok'

def run(program, policy, eager):
    env = {**CLEAN, 'BORK_ADAPTIVE_GC': policy, 'BORK_ADAPTIVE_GC_EAGER': eager, 'BORK_ADAPTIVE_GC_K': '1', 'BORK_ADAPTIVE_GC_WORK': '0', 'BORK_ARENA_STATS': '1'}
    try: r = subprocess.run([program], capture_output=True, text=True, errors='replace', env=env, timeout=LIMIT)
    except subprocess.TimeoutExpired: return None
    counters, text, at = {}, [], collections.Counter()
    for line in r.stderr.splitlines():
        if not STATISTICS.match(line): text.append(line); continue
        shape = re.sub(r'(\w+)=\S*', r'\1=', line); at[shape] += 1; text.append(shape); counters.update({(shape, at[shape], k, i): v for i, (k, v) in enumerate(re.findall(r'(\w+)=(\S*)', line))})
    return r.returncode, r.stdout, text, counters

def differences(a, b):
    if a is None or b is None: return [f'no result in {LIMIT} s: '+' and '.join(n for n, x in (('BASE', a), ('NEW', b)) if x is None)]
    out = [f'{what}: {str(x)[:60]!r} and {str(y)[:60]!r}' for what, x, y in zip(('exit', 'stdout', 'lines on stderr'), a, b) if x != y]
    for key in a[3].keys() | b[3].keys():
        x, y, name = a[3].get(key), b[3].get(key), key[2]
        if x == y or SKIP.search(name): continue
        if not (name in LOWER and x and y and x.isdigit() and y.isdigit() and int(y) < int(x)): out.append(f'{key[0].split("=")[0]}: {name}: {x} and {y}')
    return out

def compare(base, new, source):
    """(source, status of BASE, status of NEW, calls left out, what differs)."""
    with tempfile.TemporaryDirectory() as t:
        (a, sa), (b, sb) = build(base, source, t+'/a'), build(new, source, t+'/b')
        if a is None or b is None: return source, sa, sb, None, ['only one of them builds it' if (a is None) != (b is None) else 'neither builds it, so nothing was compared']
        less = {k: a[k]-b[k] for k in CALLS}; bad = []
        if less['rehome'] != less['drop'] or less['rehome'] < 0 or less['store'] or less['clone']: bad.append(f'calls less in NEW: {less}')
        for m in MODES: bad += [f'{"/".join(m)}: {d}' for d in differences(run(t+'/a', *m), run(t+'/b', *m))]
        return source, sa, sb, less, bad

def main(base, new, out, files):
    corpus = files or [f for f in subprocess.run(['git', 'ls-files', 'programs/build'], capture_output=True, text=True, check=True).stdout.split('\n') if f.endswith('.bork')]
    if not corpus or len(set(corpus)) != len(corpus): sys.exit('FAIL: no corpus, or a program twice')
    with cf.ThreadPoolExecutor(4) as ex: rows = list(ex.map(lambda f: compare(base, new, f), corpus))
    failed = [r for r in rows if r[4]]; missing = set(corpus)-{r[0] for r in rows}; changed = [r for r in rows if r[3] and r[3]['rehome']]
    with open(out, 'w') as o:
        o.write('program\tBASE\tNEW\trehomes and drops left out\tresult\n'); o.writelines(f'{s}\t{a}\t{b}\t{less["rehome"] if less else "-"}\t{"FAIL: "+"; ".join(bad) if bad else "same"}\n' for s, a, b, less, bad in rows)
    for r in failed: print('FAIL', r[0], '| BASE', r[1], '| NEW', r[2], '|', '; '.join(r[4])[:400])
    print(f'runtime {hashlib.sha256(open(os.environ["BORK_RUNTIME_LIB"], "rb").read()).hexdigest()[:16]}, K=1 WORK=0, {len(MODES)} modes')
    print(f'corpus {len(corpus)}: BASE builds {sum(r[1] == "ok" for r in rows)}, NEW builds {sum(r[2] == "ok" for r in rows)}, same {len(rows)-len(failed)}, FAIL {len(failed)}, missing {len(missing)}; {sum(r[3]["rehome"] for r in changed)} rehomes with their drops left out in {len(changed)} programs')
    return 1 if failed or missing or len(rows) != len(corpus) else 0

if __name__ == '__main__': sys.exit(main(*sys.argv[1:4], sys.argv[4:]))
