"""compare.py BASE NEW OUT.tsv : do two compilers do the same with every program of programs/? The comparison is the one of ../530/compare.py: every section that is loaded, byte for byte, or the same
refusal. BORK_RUNTIME_LIB names the one runtime archive both link. Repo root, under scripts/guarded.sh.
EXPECTED are the programs whose code has to differ, with the reason: both compilers build them, the program BASE builds stops in the runtime, the one of NEW ends as its first lines say.
Exit 1 if any other program differs, if one of these does not, or if a program is missing."""
import collections, concurrent.futures as cf, hashlib, os, re, subprocess, sys, tempfile
sys.dont_write_bytecode = True
sys.path.insert(0, os.path.dirname(os.path.abspath(__file__))+'/../530')
import compare as same
EXPECTED = {
    'programs/build/adaptive_refs/inferred_parameter_passed_on.bork': 'the program of #541: a closure passes its inferred `Ref` parameter on without a clone',
    'programs/build/closures/inferred_arena_ref_parameter.bork': '#541 with an `ArenaRef`: a closure that copies, one that moves, a generic `move`, a late variable',
    'programs/build/adaptive_refs/promote_of_a_reference.bork': '#547: a `promote` of a `Ref` left the handle in the variable as well',
}
same.EXPECTED = set()

def fixed(base, new, source):
    text = open(source).read(); bad, ends = [], []
    exit, out = re.search(r'^// .*\bexit:? (\d+)', text, re.M), re.search(r'^// (?:EXPECTED: )?stdout:? "?(.*?)"?(?:, exit.*)?$', text, re.M)
    with tempfile.TemporaryDirectory(dir=os.environ.get('TMPDIR')) as t:
        built = [same.build(c, source, f'{t}/{i}') for i, c in enumerate((base, new))]
        if any(b[2] is None for b in built): return source, built[0][0], built[1][0], ['both were to build it'], ''
        if built[0][2] == built[1][2]: bad.append('the code was to differ')
        for i in (0, 1): ends.append(subprocess.run([f'{t}/{i}'], capture_output=True, text=True, timeout=60, env=same.CLEAN))
    if ends[0].returncode != -6 or not re.search('strong_count underflow|unknown arena handle', ends[0].stderr): bad.append(f'the program of BASE was to stop in the runtime: {ends[0].returncode}, {ends[0].stderr[:200]!r}')
    if ends[1].returncode != int(exit[1]) or out and ends[1].stdout != out[1].replace('\\n', '\n'): bad.append(f'the program of NEW ends with {ends[1].returncode}, {ends[1].stdout!r}')
    return source, built[0][0], built[1][0], bad or None, 'expected: '+EXPECTED[source]

def main(base, new, out):
    corpus = [f for f in subprocess.run(['git', 'ls-files', '-co', '--exclude-standard', 'programs'], capture_output=True, text=True, check=True).stdout.split('\n') if f.endswith('.bork')]
    if not set(EXPECTED) <= set(corpus) or len(corpus) < 820 or len(set(corpus)) != len(corpus): sys.exit(f'FAIL: a corpus of {len(corpus)}')
    with cf.ThreadPoolExecutor(6) as ex: rows = list(ex.map(lambda f: (fixed if f in EXPECTED else same.compare)(base, new, f), corpus))
    with open(out, 'w') as o: o.write('program\tBASE\tNEW\tresult\n'); o.writelines(f'{s}\t{a}\t{b}\t{"FAIL: "+"; ".join(bad) if bad else what}\n' for s, a, b, bad, what in rows)
    failed = [r for r in rows if r[3]]
    for r in failed: print('FAIL', *r[:3], '; '.join(r[3])[:400], sep=' | ')
    print(f'runtime {hashlib.sha256(open(os.environ["BORK_RUNTIME_LIB"], "rb").read()).hexdigest()[:16]}; corpus {len(corpus)}: '+', '.join(f'{n} {k}' for k, n in sorted(collections.Counter('FAIL' if r[3] else r[4].split(':')[0] for r in rows).items())))
    return 1 if failed or len(rows) != len(corpus) else 0

if __name__ == '__main__': sys.exit(main(*sys.argv[1:4]))
