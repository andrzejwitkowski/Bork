"""corpus.py BORK OUT.tsv: what a compiler says about every .bork file of `programs/`: exit code, SHA-256 of the executable MIR (`--emit-mir`), first error line.
Run it in the root of the repository. Two versions agree on the corpus if the files are the same."""
import concurrent.futures, hashlib, pathlib, re, subprocess, sys, tempfile
bork, out = sys.argv[1:]
files = sorted(str(p) for p in pathlib.Path('programs').rglob('*.bork'))
with tempfile.TemporaryDirectory(dir='target') as tmp:
    def one(item):
        i, f = item
        mir = pathlib.Path(tmp, f'{i}.mir')
        r = subprocess.run([bork, 'build', '--emit-mir', '-o', str(mir), f], capture_output=True, text=True, timeout=120)
        said = next((l for l in r.stderr.split('\n') if re.search(r'error|panicked', l)), '-').replace('\t', ' ')
        return f'{f}\t{r.returncode}\t{hashlib.sha256(mir.read_bytes()).hexdigest() if mir.exists() else "-"}\t{said}'
    with concurrent.futures.ThreadPoolExecutor(6) as pool: lines = list(pool.map(one, enumerate(files)))
pathlib.Path(out).write_text('\n'.join(lines) + f'\nEND\t{len(files)}\n')
print(len(files), 'files,', sum(l.split('\t')[2] != '-' for l in lines), 'with MIR')
