"""scale.py <policy> <K> <WORK> <template> <N> <REP> <runs> lib ... : phases of a program (markers 1001, 1002), pauses, peak RSS, work. M, BORK as in ../m0"""
import os, re, statistics as st, subprocess, sys, time
pol, k, w, t, n, rep, runs, *libs = sys.argv[1:]; M = os.environ['M']
D = os.path.join(os.path.dirname(os.path.abspath(__file__)), '..', 'm0')
avail = int(re.search(r'MemAvailable:\s+(\d+)', open('/proc/meminfo').read())[1]) // 1024
if int(n) >= 50000 and avail < 6144: print(t, n, f'BLOCKED: {avail} MiB available'); sys.exit()
def one(lib, stats):
    env = dict(os.environ, BORK_ADAPTIVE_GC=pol, BORK_ADAPTIVE_GC_K=k, BORK_ADAPTIVE_GC_WORK=w)
    if stats: env |= dict(BORK_ADAPTIVE_GC_TIMING='1', BORK_ARENA_STATS='1', BORK_ARENA_SNAPSHOT_ON='1001,1002')
    cmd = ['systemd-run', '--user', '--scope', '-q', '-p', 'MemoryMax=4G', '-p', 'MemorySwapMax=0', '/usr/bin/time', '-f', 'RSS=%M', f'{M}/bin/{lib}/{t}-{n}-{rep}-100-1']
    p = subprocess.Popen(cmd, env=env, stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True); at = [time.perf_counter()]
    try:
        import threading; timer = threading.Timer(60, p.kill); timer.start()
        for line in p.stdout:
            if line.strip() in ('1001', '1002') and len(at) < 3: at.append(time.perf_counter())
        err = p.stderr.read(); p.wait(); timer.cancel()
    except Exception as e: return None
    at.append(time.perf_counter())
    return ([(b - a) * 1e3 for a, b in zip(at, at[1:])], err) if p.returncode == 0 and len(at) == 4 else None
for lib in libs:
    subprocess.run([D + '/build.sh', lib, t, n, rep], check=True); r = [one(lib, False) for _ in range(int(runs))]
    if None in r: print(t, n, pol, f'{k}/{w}', lib, 'TIMEOUT(60 s) or failed'); continue
    s = one(lib, True)
    g = lambda f, e=s[1]: (re.findall(rf'\b{f}=(\d+)', e) or ['0'])[-1]
    def work(at): return sum(int(a) + int(b) for a, b in re.findall(rf'gc work: at={at} .* members=(\d+) edges=(\d+)', s[1]))
    ms = [st.median(x) for x in zip(*(x[0] for x in r))]
    print(t, 'N', n, 'REP', rep, pol, f'{k}/{w}', lib, f'ms build {ms[0]:.1f} steady {ms[1]:.2f}', f'members+edges per request {(work("1002") - work("1001")) / int(rep):.1f}',
          'pause us p50/p95/p99/max', '/'.join(f"{int(g(f'pause_{x}_ns')) / 1e3:.1f}" for x in ('p50', 'p95', 'p99', 'max')), 'stops', g('boundary_stops'), 'rss KB', re.search(r'RSS=(\d+)', r[0][1])[1], flush=True)
