"""programs.py BASE NEW : what two compilers make of every program of tests/fixtures/call_targets.txt, with the name something else has. `wrong` is anything but what the header of the program
says; `another program` ends right, but its MIR is not that of the program with a free name. Repo root, under scripts/guarded.sh. Exit 1 unless NEW is right with every one."""
import concurrent.futures as cf, os, re, subprocess, sys, tempfile
sys.dont_write_bytecode = True; sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from verdict import verdict
CLEAN = {k: v for k, v in os.environ.items() if not k.startswith('BORK_') or k.endswith('_LIB')}

def cases():
    for section in open('tests/fixtures/call_targets.txt').read().split('\n=== ')[1:]:
        header, text = section.split('\n', 1); yield *header.split(' ', 2), text

def outcome(compiler, case):
    name, taken, want, text = case; free = 'q'*len(taken)
    unnamed = lambda s: re.sub(rf'\b({taken}|{free})\b', '@', s)
    with tempfile.TemporaryDirectory(dir=os.environ.get('TMPDIR')) as t:
        def bork(called, *args):
            open(t+'/p.bork', 'w').write(text.replace('@', called)); return subprocess.run([compiler, 'build', *args, t+'/p.bork'], capture_output=True, text=True, env=CLEAN)
        built = bork(taken, '-o', t+'/p'); end = verdict(built.returncode, built.stderr); said = [unnamed(re.sub(r'^\S+?p\.bork:?', '', l)).strip() for l in built.stderr.strip().splitlines()]
        if built.returncode:
            # What a panic says has thread numbers and addresses in it, so it is another text on every run.
            shown = 'refused: '+' / '.join(said)[:150] if end == 'refused' else 'LLVM panics' if 'panicked' in built.stderr else end
            right = want.startswith('error=') and end == 'refused' and all(want[6:] in l for l in said)
        else:
            shown = f'exit {(r := subprocess.run([t+"/p"], capture_output=True, text=True, timeout=30, env=CLEAN)).returncode}'; right = want == f'exit={r.returncode}'
        # The MIR of both names, or the refusal of both: a compiler that dies, or says nothing, has shown neither.
        a, b = bork(taken, '--emit-mir'), bork(free, '--emit-mir'); shown_by_both = {verdict(r.returncode, r.stderr) for r in (a, b)} == {'accepted' if want.startswith('exit=') else 'refused'} and (a.stdout+a.stderr).strip() != ''
        same = shown_by_both and unnamed(a.stdout+a.stderr) == unnamed(b.stdout+b.stderr)
    return 'right' if right and same else ('wrong, ' if not right else 'another program, ')+shown

if __name__ == '__main__':
    every = list(cases())
    with cf.ThreadPoolExecutor(8) as ex: got = [list(ex.map(lambda c: outcome(compiler, c), every)) for compiler in sys.argv[1:3]]
    print('program\tname\texpected\tBASE\tNEW')
    for case, *r in zip(every, *got): print(*case[:3], *r, sep='\t')
    wrong = [sum(x != 'right' for x in g) for g in got]
    print(f'# {len(every)} programs. Not right: BASE {wrong[0]}, NEW {wrong[1]}'); sys.exit(1 if wrong[1] else 0)
