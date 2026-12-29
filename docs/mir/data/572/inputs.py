"""The inputs of `cost.rs` for a whole compilation: the files of `corpus0`, and its two graphs as source programs."""
import pathlib
import sys

out = pathlib.Path(sys.argv[1])
files = sorted(str(p) for p in pathlib.Path('programs/build').rglob('*.bork') if 'unrelated_scoped' not in str(p))[::6]
(out / 'corpus0.txt').write_text('\n'.join(files) + '\n')

HEAD = 'class N { id: i32 }\n'
chain = ''.join(f'fun f{k:05}(a: Ref<N>, i: i32): Ref<N> {{ return f{k + 1:05}(a, i) }}\n' for k in range(3999))
chain += 'fun f03999(a: Ref<N>, i: i32): Ref<N> { return a }\n'
(out / 'chain4000.bork').write_text(HEAD + chain + 'fun main(): i32 {\n    val x = f00000(None, 1)\n    return 0\n}\n')
selfs = ''.join(f'fun c{k:05}(a: ArenaRef<N>, i: i32): Ref<N> {{\n    if (i > 0) {{ return c{k:05}(a, i - 1) }}\n    return a\n}}\n' for k in range(1000))
calls = ''.join(f'    val x{k} = c{k:05}(None, 1)\n' for k in range(1000))
(out / 'self1000.bork').write_text(HEAD + selfs + 'fun main(): i32 {\n' + calls + '    return 0\n}\n')
