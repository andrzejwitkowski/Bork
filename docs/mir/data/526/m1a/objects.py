"""objects.py BASE NEW : the program objects of two real compilers, $M/o/PROGRAM.{Base,New}.o, as `bork build` hands them to the linker (the shim of ../../517/m0 keeps them), and the calls in
their LLVM IR. Repo root, M = work dir of ../../518/m0."""
import os, re, subprocess, sys
M = os.environ['M']; CALLS = {'rehome': r'bork_ref_rehome\w*', 'drop_value': r'bork_ref_drop_value_ptr', 'store_take': r'bork_ref_store_take\w*', 'clone': r'bork_ref_clone_same_owner_out', 'all runtime calls': r'bork_\w+'}
text = lambda o: subprocess.run(['objcopy', '-O', 'binary', '-j', '.text', o, '/dev/stdout'], capture_output=True, check=True).stdout
print('| program | '+' | '.join(CALLS)+' | machine code, bytes |\n|'+'---|'*(len(CALLS)+2))
for p in 'upd pre pop churn noalloc hcycle hlex vec phased fanout'.split():
    row = []
    for v, c in ('Base', sys.argv[1]), ('New', sys.argv[2]):
        o = f'{M}/o/{p}.{v}.o'; subprocess.run([c, 'build', '-o', f'{M}/o/{p}.exe', f'{M}/o/{p}.bork'], check=True, env={**os.environ, 'KEEP': o, 'BORK_DUMP_IR': o[:-2]+'.ll', 'PATH': f'{M}/shim:{os.environ["PATH"]}'})
        ir = open(o[:-2]+'.ll').read(); row.append([len(re.findall(rf'call \w+ @{s}\(', ir)) for s in CALLS.values()]+[len(text(o))])
    assert text(f'{M}/o/{p}.Base.o') == text(f'{M}/o/{p}.T.o'), (p, 'the base compiler is not the one of M0')
    print(f'| {p} | '+' | '.join(str(a) if a == b else f'{a} -> {b}' for a, b in zip(*row))+' |')
