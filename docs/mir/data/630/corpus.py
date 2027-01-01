"""corpus.py BORK OUT.tsv: docs/mir/data/569/corpus.py over every .bork file of the repository and the sources of #573:
exit code of `build --emit-mir`, SHA-256 of the executable MIR, first error line. Run in the root of a worktree.
Two versions agree if the files are the same."""
import concurrent.futures, hashlib, json, pathlib, re, subprocess, sys, tempfile
bork, out = sys.argv[1:]
tracked = subprocess.run(['git', 'ls-files', '*.bork'], capture_output=True, text=True, check=True).stdout.split()
bundle = json.loads(pathlib.Path('docs/mir/data/573/d9/sources_573.json').read_text())
pathlib.Path('target').mkdir(exist_ok=True)
with tempfile.TemporaryDirectory(dir='target') as tmp:
    for name, text in bundle.items():
        pathlib.Path(tmp, name).write_text(text)
    files = [(f, f) for f in sorted(tracked)] + [(f'sources_573/{n}', str(pathlib.Path(tmp, n))) for n in sorted(bundle)]
    def one(item):
        i, (name, path) = item
        mir = pathlib.Path(tmp, f'{i}.mir')
        r = subprocess.run([bork, 'build', '--emit-mir', '-o', str(mir), path], capture_output=True, text=True, timeout=120)
        said = next((l for l in r.stderr.split('\n') if re.search(r'error|panicked', l)), '-').replace('\t', ' ').replace(tmp, 'TMP')
        said = re.sub(r' \(\d+\) panicked', ' panicked', said)
        return f'{name}\t{r.returncode}\t{hashlib.sha256(mir.read_bytes()).hexdigest() if mir.exists() else "-"}\t{said}'
    with concurrent.futures.ThreadPoolExecutor(6) as pool:
        lines = list(pool.map(one, enumerate(files)))
pathlib.Path(out).write_text('\n'.join(lines) + f'\nEND\t{len(files)}\n')
print(len(files), 'files,', sum(l.split('\t')[2] != '-' for l in lines), 'with MIR')
