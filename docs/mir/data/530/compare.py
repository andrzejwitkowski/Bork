"""compare.py BASE NEW OUT.tsv : do two compilers do the same with every program of programs/? Repo root. BORK_RUNTIME_LIB names the one runtime archive both link.

  build         both build it, and every section of the executable that is loaded is the same, byte for byte. So it runs the same: nothing is run here.
                The text of the LLVM IR is no criterion: for 168 programs BASE writes another text on every run (which arena slot it names), with the same machine code.
  build_fail, check, check_fail     the exit code and the whole output of `bork build` are the same
  EXPECTED      the only programs that may differ, and exactly so: BASE refuses them with `invalid MIR` and `Conf`, NEW builds them. matrix.py runs them.
ANYTHING else is a FAIL: a program that only one of them builds, a time out, a missing program, an EXPECTED program that does not differ. Exit 1 if there is one."""
import collections, concurrent.futures as cf, hashlib, os, re, subprocess, sys, tempfile
EXPECTED = {'programs/build/adaptive_refs/unrelated_scoped_arena.bork', 'programs/build/adaptive_refs/unrelated_scoped_arena_values.bork', 'programs/build/adaptive_refs/closure_type_argument_flows.bork', 'programs/build/adaptive_refs/closure_of_a_callee_keeps_a_ref.bork'}
CLEAN = {k: v for k, v in os.environ.items() if not k.startswith('BORK_')}

def loaded(exe):
    """Name and bytes of every allocated section, as readelf lists them; symbols and debug information are not loaded."""
    data, out = open(exe, 'rb').read(), []
    for line in subprocess.run(['readelf', '-SW', exe], capture_output=True, text=True, check=True).stdout.splitlines():
        m = re.match(r'\s*\[\s*\d+\]\s+(\S+)\s+(\S+)\s+[0-9a-f]+\s+([0-9a-f]+)\s+([0-9a-f]+)\s+[0-9a-f]+\s+([A-Za-z]*)', line)
        if m and 'A' in m[5] and m[1] != '.note.gnu.build-id': out.append((m[1], m[4] if m[2] == 'NOBITS' else data[int(m[3], 16):int(m[3], 16)+int(m[4], 16)]))
    if not any(n == '.text' for n, _ in out): raise ValueError(f'no .text in {exe}')
    return out

def build(compiler, source, out):
    env = {**CLEAN, 'BORK_RUNTIME_LIB': os.environ['BORK_RUNTIME_LIB']}
    try: r = subprocess.run([compiler, 'build', '-o', out, source], capture_output=True, text=True, errors='replace', env=env, timeout=120)
    except subprocess.TimeoutExpired: return 'timed out', '', None
    ok = r.returncode == 0 and os.path.exists(out)
    return f'exit {r.returncode}' if ok or r.returncode else 'no program', r.stdout+r.stderr, loaded(out) if ok else None

def compare(base, new, source):
    with tempfile.TemporaryDirectory() as t:
        # The same output path for both, one after the other: it may be part of the program.
        a = build(base, source, t+'/p'); [os.remove(t+'/'+f) for f in os.listdir(t)]; b = build(new, source, t+'/p')
    bad = []
    if 'timed out' in (a[0], b[0]): bad.append('timed out')
    if source in EXPECTED:
        if a[2] is not None or 'invalid MIR' not in a[1] or 'Conf' not in a[1]: bad.append('BASE was to refuse it')
        if b[2] is None: bad.append('NEW was to build it: '+b[1][:200])
        return source, a[0], b[0], bad or None, 'expected'
    if a[:2] != b[:2]: bad.append(f'{a[0]} {a[1][:120]!r} and {b[0]} {b[1][:120]!r}')
    if (a[2] is None) != (b[2] is None): bad.append('only one of them builds it')
    if source.startswith('programs/build/') and a[2] is None: bad.append('BASE does not build it, so nothing was compared')
    if a[2] and b[2] and a[2] != b[2]: bad.append('sections '+', '.join(x[0] for x, y in zip(a[2], b[2]) if x != y))
    return source, a[0], b[0], bad or None, 'same code' if a[2] else 'same refusal'

def main(base, new, out):
    corpus = [f for f in subprocess.run(['git', 'ls-files', '-co', '--exclude-standard', 'programs'], capture_output=True, text=True, check=True).stdout.split('\n') if f.endswith('.bork')]
    if not EXPECTED <= set(corpus) or len(corpus) < 800: sys.exit(f'FAIL: a corpus of {len(corpus)}')
    with cf.ThreadPoolExecutor(6) as ex: rows = list(ex.map(lambda f: compare(base, new, f), corpus))
    failed = [r for r in rows if r[3]]
    with open(out, 'w') as o: o.write('program\tBASE\tNEW\tresult\n'); o.writelines(f'{s}\t{a}\t{b}\t{"FAIL: "+"; ".join(bad) if bad else what}\n' for s, a, b, bad, what in rows)
    for r in failed: print('FAIL', *r[:3], '; '.join(r[3])[:400], sep=' | ')
    print(f'runtime {hashlib.sha256(open(os.environ["BORK_RUNTIME_LIB"], "rb").read()).hexdigest()[:16]}; corpus {len(corpus)}: '+', '.join(f'{n} {k}' for k, n in sorted(collections.Counter('FAIL' if r[3] else r[4] for r in rows).items())))
    return 1 if failed or len(rows) != len(corpus) else 0

if __name__ == '__main__': sys.exit(main(*sys.argv[1:4]))
