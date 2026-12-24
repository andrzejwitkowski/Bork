"""sites.py: which rehomes could go, premise by premise (plan of #526, section 3), read from the MIR text.
  sites.py report              the measured programs ($M/o/*.bork of ../../518/m0) and programs/build
  sites.py build PROGRAMS      objects $M/o/PROGRAM.{T,Ra,Rb}.o from the dumped LLVM IR: T today; Ra without the rehomes of M1a; Rb as Ra, and those with only allocations in between.
                               The same opt and llc for all three; only the calls of the chosen sites differ.
Repo root, target/release/bork, M = work dir."""
import collections, concurrent.futures as cf, glob, os, pathlib, re, subprocess, sys
M = pathlib.Path(os.environ['M']); LL = pathlib.Path(os.path.expanduser('~/llvm23-prefix/usr/lib/llvm-23/bin'))
word = lambda x: rf'(?<![\w.]){re.escape(x)}(?!\w)'
def functions(path):
    out = f'target/mir526/{str(path).replace("/", "_")}.mir'; os.makedirs('target/mir526', exist_ok=True); subprocess.run(['timeout', '20', 'target/release/bork', 'build', '--emit-mir', '-o', out, path], check=True, capture_output=True)
    for part in re.split(r'(?m)^(?=fn )', open(out).read())[1:]: yield part.split('(')[0][3:].strip(), [re.sub(r'\s*//.*', '', l).strip() for l in part.splitlines()[1:]]
def lexical(L, ty, local, seen=()):
    """The local is no parameter and no capture (both are `Arg`), and every definition makes its handle for a lexical arena, or is a clone or move of one that does."""
    if '[Arg' in ty.get(local, '') or local in seen: return False
    defs = [l for l in L if re.match(rf'{re.escape(local)} = |ref_store\w* {re.escape(local)} ', l)] + [l for l in L if re.search(rf'\) = observe|dest={re.escape(local)}\b', l) and re.search(word(local), l.split('=')[0])]
    home = lambda l: (lambda m: bool(m) and bool(re.search(r'\[(Var|Val)', ty.get(m[1], ''))) and 'Ref<' in ty[m[1]])(re.search(r'(?:source|owner)=home\((_\d+)\) ', l))  # a named Ref local of this body: its region's arena
    ok = lambda l: l.endswith(' = none') or bool(re.match(r'\S+ = ref_(create|rehome)\w* (source|owner)=(current|r\d+) ', l)) or bool(re.match(r'\S+ = ref_(create|rehome)|ref_store', l)) and home(l) or (lambda m: bool(m) and lexical(L, ty, m[1], (*seen, local)))(re.match(r'\S+ = (?:move|ref_move_out|ref_clone copy) (_\d+)$', l))
    return bool(defs) and all(map(ok, defs))
def sites(path):
    """Every rehome in the order of the MIR text, which is that of the calls in the IR: (adaptive, reasons against M1a or None if it goes elsewhere)."""
    for fn, L in functions(path):
        ty = dict(m.groups() for l in L if (m := re.match(r'let (_\d+): (.*)$', l)))
        for i, l in enumerate(L):
            if ' = ref_rehome' not in l: continue
            t2, a, owner, value = re.match(r'(\S+) = ref_rehome(_adaptive)? owner=(\S+) (.*)$', l).groups(); no = []
            j = next((j for j in range(i+1, len(L)) if re.match(r'bb\d+:', L[j]) or re.search(word(t2), L[j])), None); s = j and re.match(r'ref_store(?:_fresh)?(_adaptive)? (\S+) owner=(\S+) move (\S+)$', L[j])
            if not s or s[4] != t2: yield fn, bool(a), None, l; continue
            between, m = L[i+1:j], re.match(r'move (_\d+)$', value); t1 = m and m[1]
            if (s[1], s[3]) != (a, owner): no.append('other owner or class')
            if not a: no.append('plain class')
            if sum(bool(re.search(word(t2), x)) for x in L if not x.startswith('let ')) != 2: no.append('t2 used elsewhere')
            if not t1 or sum(bool(re.search(word(t1), x)) for x in L if not x.startswith('let ')) != 2 or not re.match(rf'{t1} = ref_(clone|move_out) ', L[i-1]): no.append('t1 is not a clone or move made just before, for this')
            if t1 and (re.search(word(t1), s[2]) or re.search(word(t2), s[2])): no.append('the slot depends on t1 or t2')
            if t1 and not ty.get(t1, '').startswith('ArenaRef<'): no.append('t1 is no ArenaRef')
            src = re.match(r'\S+ = ref_(?:clone copy|move_out) (_\d+)$', L[i-1])
            if not src or not lexical(L, ty, src[1]): no.append('source is not a local of a lexical arena')
            if between: no.append('not adjacent' if all(re.match(r'\S+ = (alloc |-?\d|"|true|false|copy _\d+$|move _\d+$|\w+\()', x) and 'call' not in x for x in between) else 'not adjacent, and more than allocations between')
            yield fn, bool(a), no, l
CHOSEN = {'T': lambda no: False, 'Ra': lambda no: no == [], 'any source': lambda no: no is not None and not set(no)-{'source is not a local of a lexical arena'}, 'Rb': lambda no: no is not None and not set(no)-{'not adjacent'}}
def build(p):
    s = list(sites(M/f'o/{p}.bork')); ir = (M/f'o/{p}.ll').read_text().split('\n'); at = [k for k, l in enumerate(ir) if re.search(r'call void @bork_ref_rehome(_adaptive)?_out\(', l)]
    assert [bool(re.search('_adaptive_out', ir[k])) for k in at] == [a for _, a, _, _ in s], (p, 'the IR has other rehomes than the MIR'); out = [p]
    for v, pick in ((v, CHOSEN[v]) for v in ('T', 'Ra', 'Rb')):
        new, n = list(ir), 0
        for k, (_, _, no, l) in zip(at, s):
            if not pick(no): continue
            o, i = re.search(r'\(ptr (\S+), ptr \S+, ptr (\S+)\)', ir[k]).groups(); d = next(x for x in range(k, k+6) if 'call void @bork_ref_drop_value_ptr(' in ir[x]); n += 1
            if 'not adjacent' not in no: assert 'bork_ref_store_take_adaptive_ptr' in next(x for x in ir[d+1:] if ' call ' in x), (p, l)
            new[k] = f'  %w526.{k} = load {{ ptr, ptr, i8 }}, ptr {i}, align 8\n  store {{ ptr, ptr, i8 }} %w526.{k}, ptr {o}, align 8'; new[d] = ''
        f = M/f'o/{p}.{v}'; pathlib.Path(f'{f}.ll').write_text('\n'.join(new))
        subprocess.run([LL/'opt', '-mcpu=native', '-passes=default<O3>,mergefunc,function-attrs,globaldce', f'{f}.ll', '-o', f'{f}.bc'], check=True); subprocess.run([LL/'llc', '-mcpu=native', '-O2', '-relocation-model=pic', '-filetype=obj', f'{f}.bc', '-o', f'{f}.o'], check=True); out.append(f'{v}: {n}')
    return ' '.join(out)
def report(name, files, each):
    with cf.ThreadPoolExecutor(4) as ex: rows = list(ex.map(lambda f: (os.path.basename(f), list(sites(f))), files))
    every = [(n, *s) for n, r in rows for s in r]; c = collections.Counter('goes elsewhere' if no is None else 'QUALIFIES for M1a' if not no else '; '.join(no) for _, _, _, no, _ in every); print(f'== {name}: {len(files)} programs, {len(every)} rehomes'); [print(f'{v:5}  {k}') for k, v in c.most_common()]
    if each: [print(f'       {n}: M1a {sum(CHOSEN["Ra"](s[2]) for s in r)}, any source {sum(CHOSEN["any source"](s[2]) for s in r)}, not adjacent too {sum(CHOSEN["Rb"](s[2]) for s in r)}, into a store {sum(s[2] is not None for s in r)}, all {len(r)}') for n, r in rows]
    else: [print(f'       {n} {fn}: {"; ".join(no)}') for n, fn, _, no, _ in every if no]
if __name__ == '__main__':
    if sys.argv[1] == 'build':
        with cf.ThreadPoolExecutor(4) as ex: print('\n'.join(ex.map(build, sys.argv[2].split(','))))
    else:
        report('measured programs', [f for f in sorted(glob.glob(f'{M}/o/*.bork')) if not re.search(r'\.[12]\.bork$|fan\.bork|million|vect', f)], True)
        report('programs/build', subprocess.run(['git', 'ls-files', 'programs/build/*.bork'], capture_output=True, text=True).stdout.split(), False)
