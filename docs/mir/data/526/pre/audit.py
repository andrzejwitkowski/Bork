"""audit.py: where does the result of a `ref_rehome` go? Static, over the MIR of the measured programs ($M/o/*.bork of ../../518/m0) and of programs/build. Repo root, target/release/bork."""
import collections, concurrent.futures as cf, glob, os, re, subprocess
OUT = 'target/mir526'; os.makedirs(OUT, exist_ok=True)
def audit(f):
    mir = f'{OUT}/{f.replace("/", "_")}.mir'; subprocess.run(['timeout', '20', 'target/release/bork', 'build', '--emit-mir', '-o', mir, f], check=True, capture_output=True)
    L = [re.sub(r'\s*//.*', '', x).strip() for x in open(mir)]; c = collections.Counter(stores=sum(l.startswith('ref_store') for l in L))
    for i, l in enumerate(L):
        m = re.match(r'(\S+) = ref_rehome(_adaptive)? owner=(\S+) (?:(?:move|copy) (\S+)|none)$', l)
        assert m or 'ref_rehome' not in l, l
        if not m: continue
        d, a, o, src = m.groups(); c['rehomes'] += 1; to = 'not used in this block'; name = rf'(?<![\w.]){re.escape(d)}(?!\w)'
        for j in range(i+1, len(L)):  # the first use of the result in the same block
            if re.match(r'bb\d+:', L[j]): break
            if re.search(name, L[j]):
                s = re.match(r'ref_store(_fresh)?(_adaptive)? (\S+) owner=(\S+) move (\S+)$', L[j]); call = re.search(r'call (\w+)', L[j])
                to = (f'a store, {"the same" if s[4] == o else "ANOTHER"} owner, {"the same" if s[2] == a else "ANOTHER"} class' if s and s[5] == d else f'a call of {call[1]}' if call else 'a move into a local or the result'); break
        c['into '+to] += 1
        if to.startswith('a store'): c['   of those: statements between', j-i-1] += 1; c['   of those: the source is a clone made just before'] += bool(src) and L[i-1].startswith(f'{src} = ref_clone')
    return os.path.basename(f), c
def report(name, files, each=False):
    with cf.ThreadPoolExecutor(4) as ex: rows = list(ex.map(audit, files))
    print(f'== {name}, {len(files)} programs'); [print(f'{v:6}  {k if isinstance(k, str) else f"{k[0]}: {k[1]}"}') for k, v in sum((c for _, c in rows), collections.Counter()).most_common()]
    if each: [print(f'        {n}: {c["rehomes"]} rehomes, {sum(v for k, v in c.items() if str(k).startswith("into a store"))} into a store') for n, c in rows]
report('measured programs', [f for f in sorted(glob.glob(os.environ['M']+'/o/*.bork')) if not re.search(r'\.[12]\.bork$|fan\.bork|million|vect', f)], True)
report('programs/build', subprocess.run(['git', 'ls-files', 'programs/build/*.bork'], capture_output=True, text=True).stdout.split())
