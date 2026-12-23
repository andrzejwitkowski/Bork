"""m4.py build | measure OUT | table OUT : GATES.md. M = work dir of ../m0. Uses tools/pgo_runtime.sh on the changed copies."""
import collections, json, os, pathlib, random, re, shutil, statistics as s, subprocess, sys
sys.path.insert(0, os.path.join(os.path.dirname(os.path.abspath(__file__)), '../m2')); import files
from m0 import M, ENV, NATIVE, each, exe, sh
ROOT = pathlib.Path.cwd(); V = M/'v'; CHANGES = ['none', 'cold', 'newfn', 'order', 'analyze', 'prev']
CELLS = ['upd/off', 'upd/rc', 'churn/rc', 'noalloc/rc', 'phased/rc', 'scc/rc']
block = lambda n, tag: ''.join(f'        eprintln!("{tag} {i} {{}}", {i}u64.wrapping_mul(std::process::id() as u64));\n' for i in range(n))
def edit(d, change):
    src = d/'crates/bork_runtime/src'
    def sub(f, a, b):
        t = (src/f).read_text(); assert t.count(a) == 1, (f, a, t.count(a)); (src/f).write_text(t.replace(a, b))
    if change == 'cold': sub('lib.rs', 'pub extern "C" fn bork_print_i64(value: i64) {\n', 'pub extern "C" fn bork_print_i64(value: i64) {\n    if value == i64::MIN + 7 {\n'+block(150, 'cold')+'    }\n')
    if change == 'newfn':
        with open(src/'arena/collector.rs', 'a') as o:
            for i in range(6): o.write(f'\n#[no_mangle]\npub extern "C" fn bork_m4_{i}(x: u64) {{\n    if x > {i} {{\n{block(25, f"new{i}")}    }}\n}}\n')
    if change == 'analyze': sub('arena/policy.rs', '    let seeds = d.map_or(0, |_| s.ids.len());\n', '    if controls.len() == usize::MAX - 1 {\n'+block(150, 'analyze')+'    }\n    let seeds = d.map_or(0, |_| s.ids.len());\n')
    if change == 'order':
        t = (src/'lib.rs').read_text(); f = '#[no_mangle]\npub extern "C" fn bork_print_i64'; i = t.index(f); j = t.index('#[no_mangle]', i+5); one = t[i:j]
        t = t[:i]+t[j:]; k = t.index('#[cfg(test)]\nmod tests'); t = t[:k]+one+t[k:]; t = t.replace('mod arena;\nmod refs;\n', '').replace('mod text;\n', 'mod text;\nmod refs;\nmod arena;\n', 1); (src/'lib.rs').write_text(t)
def rustc(d, name, *args):
    out = M/f'lib/{name}'; out.mkdir(parents=True, exist_ok=True)
    r = subprocess.run(['rustc', '--crate-name', 'bork_runtime', '--crate-type', 'staticlib', '--edition', '2021', *args, '-o', out/'libbork_runtime.a', 'crates/bork_runtime/src/lib.rs'], cwd=d, capture_output=True, text=True)
    assert r.returncode == 0, r.stderr[-2000:]; return r.stderr.count('warning')
def build():
    shutil.rmtree(V, ignore_errors=True); PG = ['-C', 'opt-level=2', '-C', 'codegen-units=1', '-C']
    def one(c):
        d = V/c; d.mkdir(parents=True)
        for x in ('crates', 'build', 'tools'): shutil.copytree(ROOT/x, d/x)
        if c == 'prev':
            shutil.rmtree(d/'crates'); subprocess.run(f'git archive de6f979 crates | tar x -C {d}', shell=True, check=True)
        edit(d, c)
        if c == 'none': shutil.copytree(d/'crates/bork_runtime/pgo', d/'p')
        else: print(c, subprocess.run([d/'tools/pgo_runtime.sh', ROOT/'target/release/bork', 'p'], cwd=d, env=ENV, capture_output=True, text=True, check=True).stdout.splitlines()[0], flush=True)
        w = [rustc(d, f'A-{c}', '-C', 'opt-level=2'), rustc(d, f'P-{c}', *PG, f'profile-use={d}/p/runtime.profdata')]
        if c != 'none': w.append(rustc(d, f'S-{c}', *PG, f'profile-use={ROOT}/crates/bork_runtime/pgo/runtime.profdata'))
        print(c, 'compiler warnings A, P, S:', w, flush=True)
    each(one, CHANGES, 3)
    libs = [f'{k}-{c}' for c in CHANGES for k in 'APS' if (k, c) != ('S', 'none')]
    files.link('gnu', sorted({c.split('/')[0] for c in CELLS}), libs, [0]); files.link('gnu', ['arena'], [f'A-{c}{v}' for c in CHANGES for v in ('', ':l64')], [0])
    hot = ['release_lease', 'retain_lease', 'bork_ref_store_take_adaptive_ptr', 'analyze', 'poll']
    for k in 'APS':
        ref = None
        for c in CHANGES:
            if (k, c) == ('S', 'none'): continue
            f = exe('gnu', 'upd', f'{k}-{c}', 0); t = subprocess.run(['nm', '-C', '-S', f], capture_output=True, text=True).stdout
            at = {l.split(maxsplit=3)[3]: int(l.split()[0], 16) for l in t.splitlines() if 'bork_' in l and len(l.split(maxsplit=3)) == 4 and l.split()[2] in 'tT'}
            size = next(int(l.split()[1]) for l in subprocess.run(['size', '-A', f], capture_output=True, text=True).stdout.splitlines() if l.startswith('.text')); ref = ref or at
            both = [n for n in ref if n in at]; print(f'{k}-{c}: .text {size}, functions of the runtime {len(at)}, moved against the first {sum(at[n] != ref[n] for n in both)} of {len(both)}, other offset in 64 bytes {sum(at[n] % 64 != ref[n] % 64 for n in both)}')
def measure(out):
    with open(out, 'w') as o:
        for c in CELLS+['arena/off']:
            libs = [f'A-{x}{v}' for x in CHANGES for v in ('', ':l64')] if c == 'arena/off' else [f'{k}-{x}' for x in CHANGES for k in 'APS' if (k, x) != ('S', 'none')]; jobs = []
            for l in libs:
                for k in range(10): g = M/f'x/m4-{l.replace(":", "_")}-{k}'; shutil.copy(exe('gnu', c.split('/')[0], l, 0), g); jobs.append(((c, l, k), g))
            files.measure(o, jobs, 3); print(c, flush=True)
def table(out):
    d = collections.defaultdict(lambda: collections.defaultdict(list))
    for l in open(out): c, a, k, v = json.loads(l); d[c, a][k].append(v[0])
    m = {k: [s.median(v) for v in g.values()] for k, g in d.items()}; med = {k: s.median(v) for k, v in m.items()}; same = CHANGES[:5]
    print('Median of 10 copies / A-none, in brackets the slowest copy\n\n| cell | archive | '+' | '.join(CHANGES)+' | spread over the first five | worst change against none |\n|'+'---|'*10)
    for c in CELLS:
        b = med[c, 'A-none']
        for k in 'APS':
            row = [f'{med[c, f"{k}-{x}"]/b:.3f} ({max(m[c, f"{k}-{x}"])/b:.3f})' if (c, f'{k}-{x}') in med else '-' for x in CHANGES]; v = [med[c, f'{k}-{x}'] for x in same if (c, f'{k}-{x}') in med]
            n = med.get((c, f'{k}-none'), med[c, 'P-none']); print(f'| {c} | {k} | '+' | '.join(row)+f' | {100*(max(v)-min(v))/s.median(v):.1f}% | {max(v)/n:.3f} |')
    print('\n`arena_baseline` / A-none\n\n| program | '+' | '.join(CHANGES)+' | spread |\n|'+'---|'*8); b = med['arena/off', 'A-none']
    for v in ('', ':l64'): r = [med['arena/off', f'A-{x}{v}']/b for x in CHANGES]; print(f'| {"align" if v else "none"} | '+' | '.join(f'{x:.3f}' for x in r)+f' | {100*(max(r[:5])-min(r[:5]))/s.median(r[:5]):.1f}% |')
    print('\nStale against fresh profile, S-x / P-x\n\n| cell | '+' | '.join(CHANGES[1:])+' |\n|'+'---|'*6)
    for c in CELLS: print(f'| {c} | '+' | '.join(f'{med[c, f"S-{x}"]/med[c, f"P-{x}"]:.3f}' for x in CHANGES[1:])+' |')
    for k in 'APS': v = [(x > 1.05*med[key]) for key, g in m.items() if key[1][0] == k and key[0] != 'arena/off' for x in g]; w = files.wilson(sum(v), len(v)); print(f'\n{k}: slow copies {sum(v)} of {len(v)}, {100*sum(v)/len(v):.1f}% (95% {100*w[0]:.1f}-{100*w[1]:.1f}%)')
if __name__ == '__main__': {'build': build, 'measure': measure, 'table': table}[sys.argv[1]](*sys.argv[2:])
