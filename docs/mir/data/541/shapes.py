"""shapes.py BASE NEW : what two compilers make of every shape of tests/fixtures/late_types.txt, with the type known late and with it written down, for `Ref` and `ArenaRef`. Each program is built for
the debug runtime and run under the lease audit. Repo root, under scripts/guarded.sh. Exit 1 unless every program is right with NEW and every one with its type written down with BASE."""
import collections, concurrent.futures as cf, os, re, subprocess, sys, tempfile
CLEAN = {k: v for k, v in os.environ.items() if not k.startswith('BORK_') or k.endswith('_LIB')}

ZERO = 'self_lease_attempts scoped_escape_attempts ledger_mismatch unmatched_release live_mismatch invariant_aborts outstanding unowned_handles'.split()

def shapes():
    """`(name, exit, late text, typed text)`, with `@R` for the kind of the reference."""
    head, *rest = open('tests/fixtures/late_types.txt').read().split('\n=== ')[1:]
    for section in rest:
        first, text = section.split('\n', 1); name, exit = first.split()[:2]
        yield name, int(exit[5:]), *(head.split('\n', 1)[1]+re.sub('«([^|»]*)\\|([^»]*)»', lambda m: m[side], text) for side in (1, 2))

def outcome(compiler, source, exit):
    with tempfile.TemporaryDirectory(dir=os.environ.get('TMPDIR')) as t:
        open(t+'/p.bork', 'w').write(source)
        if (b := subprocess.run([compiler, 'build', '-g', '-o', t+'/p', t+'/p.bork'], capture_output=True, text=True, env=CLEAN)).returncode:
            return 'refused: '+re.sub(r'^\S+: ', '', b.stderr.strip())[:120]
        r = subprocess.run([t+'/p'], capture_output=True, text=True, timeout=60, env={**CLEAN, 'BORK_LEASE_AUDIT': '1'})
    if found := re.search(r'^BORK_LEASE_AUDIT (?:violation|mismatch|unmatched)[^:\d]*|^.*underflow', r.stderr, re.M): return f'exit {r.returncode}, {found[0].strip()}'
    report = re.search(r'^BORK_LEASE_AUDIT ordered_leases=.*$', r.stderr, re.M); audit = dict(kv.split('=') for kv in report[0].split()[1:]) if report else {}
    return 'right' if r.returncode == exit and all(audit.get(k) == '0' for k in ZERO) else f'exit {r.returncode}, {r.stderr[-120:]!r}'

if __name__ == '__main__':
    jobs = [(name, kind, version, who, text.replace('@R', kind), exit) for name, exit, *texts in shapes() for kind in ('Ref', 'ArenaRef') for version, text in zip(('late', 'typed'), texts) for who in (1, 2)]
    with cf.ThreadPoolExecutor(6) as ex: results = list(ex.map(lambda j: outcome(sys.argv[j[3]], j[4], j[5]), jobs))
    table = collections.defaultdict(dict)
    for j, r in zip(jobs, results): table[j[:2]][j[2:4]] = r
    print('shape\treference\tBASE, late\tBASE, typed\tNEW, late\tNEW, typed')
    for (name, kind), r in table.items(): print(name, kind, r['late', 1], r['typed', 1], r['late', 2], r['typed', 2], sep='\t')
    wrong = [collections.Counter(r[v, who] != 'right' for r in table.values())[True] for who in (1, 2) for v in ('late', 'typed')]
    print(f'# {len(table)} programs. Not right: BASE {wrong[0]} late and {wrong[1]} typed, NEW {wrong[2]} late and {wrong[3]} typed')
    sys.exit(1 if any(wrong[1:]) or len(table) < 116 else 0)
