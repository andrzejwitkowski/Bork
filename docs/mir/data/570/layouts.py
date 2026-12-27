"""layouts.py BORK DIR [SECONDS] : T5 of #570. Builds the 64 layouts of p6_source (many.py) and runs them; DIR for the files. One line for what became of them, one with those that did not end."""
import collections, concurrent.futures as cf, json, os, pathlib, subprocess, sys
bork, tmp, limit = sys.argv[1], sys.argv[2], float((sys.argv + ['15'])[3]); os.makedirs(tmp, exist_ok=True)
subprocess.run([sys.executable, '-I', pathlib.Path(__file__).with_name('many.py'), 'layouts', f'{tmp}/layouts.json'], check=True, capture_output=True)
def one(c):
    f = f'{tmp}/{c[0][3:]}'; open(f + '.bork', 'w').write(c[1])
    try: r = subprocess.run([bork, 'build', '-o', f + '.exe', f + '.bork'], capture_output=True, text=True, timeout=limit)
    except subprocess.TimeoutExpired: return c[0][3:], f'not built after {limit:g} seconds'
    return c[0][3:], f'refused or crashed, exit {r.returncode}' if r.returncode else f'built, exit {subprocess.run([f + ".exe"], timeout=10).returncode}'
with cf.ThreadPoolExecutor(8) as pool: done = list(pool.map(one, json.load(open(f'{tmp}/layouts.json'))))
print(dict(collections.Counter(how for _, how in done))); print('not built:', ' '.join(n for n, how in done if how.startswith('not')) or '-')
