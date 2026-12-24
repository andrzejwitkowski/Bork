"""matrix.py BORK FILE.. : builds each program for the release and the debug runtime and runs it with the collector off, tracing, rc and rc-hybrid, each also EAGER, the debug one under the lease audit.
The exit code and the output must be what the `EXPECTED:` line of the program says, or its `stdout:` and `exit:` lines, in every configuration, and the audit must find nothing and nothing outstanding. Exit 1 otherwise."""
import concurrent.futures as cf, os, re, subprocess, sys, tempfile
CLEAN = {k: v for k, v in os.environ.items() if not k.startswith('BORK_')}
MODES = [('off', '0')]+[(p, e) for p in ('tracing', 'rc', 'rc-hybrid') for e in ('0', '1')]
ZERO = 'self_lease_attempts scoped_escape_attempts ledger_mismatch unmatched_release live_mismatch invariant_aborts outstanding unowned_handles'.split()

def check(bork, source, debug):
    with tempfile.TemporaryDirectory() as t: return run(bork, source, debug, t+'/program')

def run(bork, source, debug, out):
    text = open(source).read(); rows = []
    want = re.search(r'^// EXPECTED: stdout "(?P<out>.*)", exit (?P<code>\d+)', text, re.M) or re.search(r'^// stdout: (?P<out>.*)\n// exit: (?P<code>\d+)', text, re.M)
    b = subprocess.run([bork, 'build', *(['-g'] if debug else []), '-o', out, source], capture_output=True, text=True, env=CLEAN)
    if b.returncode: return [(source, debug, 'build', b.stderr[:300])]
    for policy, eager in MODES:
        r = subprocess.run([out], capture_output=True, text=True, timeout=60, env={**CLEAN, 'BORK_ADAPTIVE_GC': policy, 'BORK_ADAPTIVE_GC_EAGER': eager, 'BORK_ARENA_STATS': '1', **({'BORK_LEASE_AUDIT': '1'} if debug else {})})
        bad = [] if (r.stdout, r.returncode) == (want['out'].replace('\\n', '\n'), int(want['code'])) else [f'exit {r.returncode}, {r.stdout!r} {r.stderr[:200]}']
        if debug:
            line = re.search(r'^BORK_LEASE_AUDIT ordered_leases=.*$', r.stderr, re.M); audit = dict(x.split('=') for x in line[0].split()[1:]) if line else {}
            bad += [f'{k}={audit.get(k)}' for k in ZERO if audit.get(k) != '0']
        gc = re.search(r'^bork gc stats: (.*)$', r.stderr, re.M)
        rows.append((source, debug, f'{policy}{"/eager" if eager == "1" else ""}', '; '.join(bad), re.search(r'collections=\d+', gc[1])[0] if gc else ''))
    return rows

if len(sys.argv) < 3: sys.exit('FAIL: no program')
with cf.ThreadPoolExecutor(4) as ex:
    rows = [r for f in [ex.submit(check, sys.argv[1], s, d) for s in sys.argv[2:] for d in (False, True)] for r in f.result()]
for r in rows: print(os.path.basename(r[0]), 'debug-runtime + audit' if r[1] else 'release', r[2], 'FAIL '+r[3] if r[3] else 'ok', *r[4:], sep=' | ')
bad = sum(bool(r[3]) for r in rows); print(f'{len(rows)} runs, {bad} FAIL'); sys.exit(1 if bad or len(rows) != 2*len(MODES)*len(sys.argv[2:]) else 0)
