"""memory.py : peak RSS of A and P over the number of arenas and of threads (GATES.md, 5). The program of a thread is an ordinary Bork program whose `main` was renamed."""
import os, pathlib, re, statistics as s, subprocess, sys
sys.path.insert(0, os.path.join(os.path.dirname(os.path.abspath(__file__)), '../m0')); from m0 import LL, M, NATIVE, W, sh
def rss(f, pol='rc', *a):
    v = []
    for _ in range(5):
        r = subprocess.run(['/usr/bin/time', '-f', '%M', str(f), *map(str, a)], capture_output=True, text=True, timeout=60, env={**os.environ, 'BORK_ADAPTIVE_GC': pol})
        assert r.returncode == 0, (f, a, r.stderr[-300:]); v.append(int(r.stderr.split()[-1]))
    return s.median(v)
def obj(name, text, rename=False):
    src, o = M/f'o/{name}.bork', M/f'o/{name}.base.o'; src.write_text(text)
    sh(['target/release/bork', 'build', src, '-o', M/f'o/{name}.exe'], KEEP=str(o), PATH=f'{M}/shim:{os.environ["PATH"]}')
    if rename: sh([LL/'llvm-objcopy', '--redefine-sym', 'main=bork_program', o])
    return o
def row(label, a, p): print(f'| {label} | {a:.0f} | {p:.0f} | {p-a:+.0f} | {100*(p/a-1):+.1f}% | {"PASS" if p-a <= max(1024, .05*a) else "FAIL"} |', flush=True)
print('| program | A, KB | P, KB | difference KB | relative | gate |\n|---|---|---|---|---|---|')
for prog in ('adaptive_scc', 'adaptive_fanout'):
    text = open(W+prog+'.bork.in').read()
    for n in (1000, 10000, 100000, 300000):
        o = obj('mem', text.replace('val n = 100000', f'val n = {n}'))
        for l in 'AP': sh(['clang', '-o', M/f'x/mem-{l}', o, M/f'lib/{l}/libbork_runtime.a', *NATIVE])
        row(f'{prog}, {n} arenas', *(rss(M/f'x/mem-{l}') for l in 'AP'))
c = M/'o/threads.c'; c.write_text('''#include <pthread.h>
#include <stdlib.h>
int bork_program(void); static pthread_barrier_t b;
static void *one(void *x) { pthread_barrier_wait(&b); bork_program(); pthread_barrier_wait(&b); return x; }
int main(int c, char **v) { int n = atoi(v[1]); pthread_t t[256]; pthread_barrier_init(&b, 0, n);
  for (int i = 0; i < n; i++) pthread_create(&t[i], 0, one, 0); for (int i = 0; i < n; i++) pthread_join(t[i], 0); return 0; }''')
# The collector runs in one domain per process only (the runtime aborts otherwise), so several domains exist only with `off`.
o = obj('thr', open(W+'adaptive_scc.bork.in').read().replace('val n = 100000', 'val n = 1000'), True)
for l in 'AP': sh(['clang', '-O2', '-pthread', '-o', M/f'x/thr-{l}', c, o, M/f'lib/{l}/libbork_runtime.a', *NATIVE])
for n in (1, 4, 16, 64): row(f'adaptive_scc off, {n} threads of 1000 arenas', *(rss(M/f'x/thr-{l}', 'off', n) for l in 'AP'))
