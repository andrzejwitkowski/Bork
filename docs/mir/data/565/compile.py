#!/usr/bin/env python3
"""#565: the whole `bork build` on the programs of cost.rs, base against new.
`compile.py BASE_BORK NEW_BORK`, both release builds with codegen; the fastest of five runs, in turns, on one core."""
import pathlib
import subprocess
import sys
import tempfile
import time


def program(kind, n):
    s = "class N { id: i32 }\nclass M { id: i32\n    link: ArenaRef<N> }\nfun use(a: ArenaRef<N>): i32 { return if val x = a { x.id } else { 0 } }\n"
    bodies = {
        "read": "    var c = 0\n    if (k > 0) {\n        val n: ArenaRef<N> = N(k)\n        val g = { -> c = c + use(n) }\n        g()\n    }\n    return c\n",
        "write": "    var w: ArenaRef<N> = None\n    if (k > 0) {\n        val n: ArenaRef<N> = N(k)\n        val g = { -> w = n }\n        g()\n    }\n    return use(w)\n",
        "nest": "    var w: ArenaRef<N> = None\n    if (k > 0) {\n        val n: ArenaRef<N> = N(k)\n        val a = { -> w = n }\n        val b = { -> a() }\n        val c = { -> b() }\n        c()\n    }\n    return use(w)\n",
    }
    for i in range(n):
        s += f"fun f{i}(k: i32): i32 {{\n{bodies[kind]}}}\n"
    s += "fun main(): i32 {\n    var s = 0\n" + "".join(f"    s = s + f{i}({i % 5})\n" for i in range(n)) + "    return s\n}\n"
    return s


def main():
    base, new = sys.argv[1:3]
    print("# input N: milliseconds of the whole `bork build`, the fastest of 5 runs")
    print("input\tN\tbase\tnew\tnew to base")
    with tempfile.TemporaryDirectory(dir=".") as work:
        for kind in ("read", "write", "nest"):
            for n in (100, 400, 1600):
                source = pathlib.Path(work, f"{kind}{n}.bork")
                source.write_text(program(kind, n))
                best = {}
                for _ in range(5):
                    for side, bork in (("base", base), ("new", new)):
                        start = time.perf_counter()
                        subprocess.run(["taskset", "-c", "2", bork, "build", "-o", str(pathlib.Path(work, "a.out")), str(source)], check=True, capture_output=True, timeout=300)
                        best[side] = min(best.get(side, 1e12), (time.perf_counter() - start) * 1000)
                print(f"{kind}\t{n}\t{best['base']:.0f}\t{best['new']:.0f}\t{(best['new'] / best['base'] - 1) * 100:+.1f}%", flush=True)


main()
