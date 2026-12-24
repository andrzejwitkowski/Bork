"""inline.py REMARKS_DIR LIBS : why a part of the maps alone looked slow. For every archive: what LLVM decided about inlining SipHash (NAME.txt from
`rustc ... -C remark=inline -C debuginfo=1` on its source), and what the measured archive contains. Repo root, M = work dir with o/pop.base.o."""
import json, os, re, statistics as s, subprocess, sys; M = os.environ['M']; rem, libs = sys.argv[1], sys.argv[2].split(',')
short = {'11write_usize': '`write_usize`, for an `ArenaId`', '9write_[iu]32': '`write_u32`, for the seed', '4Hash4hash.*ArenaId.*|.*7ArenaIdN.*4Hash4hash.*': '`ArenaId::hash`', '5implslN.*': '`i32::hash`, for the seed', '8hash_oneR.*': '`hash_one` of an `ArenaId`', '8hash_onel.*': '`hash_one` of the seed'}
print('Decisions about `<DefaultHasher as Hasher>::write`, the body of SipHash:\n\n| archive | into | decision |\n|---|---|---|')
seen = set()
for l in libs:
    for x in open(f'{rem}/{l}.txt'):
        m = re.search(r"inline \((success|missed)\): '(\w+)' (?:not )?inlined into '(\w+)' (.*?cost=-?\d+, threshold=\d+\))", x)
        if m and re.search(r'DefaultHasher.*6Hasher5write$', m[2]): into = next(v for k, v in short.items() if re.search(f'({k})'+r'(C\w*)?$', m[3])); row = f'| {l} | {into} | {"inlined" if m[1] == "success" else "**not inlined**"}, {re.search("cost=.*", m[4])[0][:-1]} |'; row in seen or print(row); seen.add(row)
print('\nIn `op_ref_pop`, linked with the measured archive:\n\n| archive | instructions of `hash_one` for an `ArenaId`, SipHash | of `DefaultHasher::write` on its own | calls of `write` | calls of that `hash_one` |\n|---|---|---|---|---|')
for l in libs:
    f = f'{M}/x/inline-{l}'; subprocess.run(['clang', '-o', f, f'{M}/o/pop.base.o', f'{M}/lib/{l}/libbork_runtime.a', *'-lgcc_s -lutil -lrt -lpthread -lm -ldl'.split()], check=True)
    o = subprocess.run(['objdump', '-d', '-C', '--no-show-raw-insn', '--no-addresses', f], capture_output=True, text=True, check=True).stdout; fun = {b.split('\n')[0]: b for b in o.split('\n\n')}
    body = lambda key: next((len(b.strip().split('\n'))-1 for n, b in fun.items() if key(n)), 0); sip = lambda n: 'RandomState' in n and 'hash_one::<&bork_runtime::arena::ArenaId>' in n; wr = lambda n: 'DefaultHasher as core::hash::Hasher>::write>' in n
    calls = lambda key: sum(1 for line in o.split('\n') if re.search(r'\b(call|jmp)\b', line) and '+0x' not in line and key(line)); print(f'| {l} | {body(sip) or "-"} | {body(wr) or "-"} | {calls(wr)} | {calls(sip)} |')
