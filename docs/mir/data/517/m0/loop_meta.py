"""loop_meta.py IN.ll OUT.ll : llvm.loop.align = 64 on every loop of optimised IR, the local alternative to -align-loops=64. A latch is a branch to a block at or before it;
all latches of one header get the same loop id, otherwise LLVM ignores it. Existing loop ids keep their other properties."""
import re, sys
t = open(sys.argv[1]).read(); nxt = max(map(int, re.findall(r'^!(\d+) =', t, re.M)), default=-1)+1
al = nxt; nxt += 1; extra = [f'!{al} = !{{!"llvm.loop.align", i32 64}}']; old = new = 0
for m in sorted(set(re.findall(r'!llvm\.loop !(\d+)', t))): t = re.sub(rf'^(!{m} = distinct !\{{!{m}\b.*)\}}$', rf'\1, !{al}}}', t, flags=re.M); old += 1
out = []
for fn in re.split(r'(?=^define)', t, flags=re.M):
    lines = fn.split('\n'); at = {}; ids = {}
    for i, l in enumerate(lines):
        b = re.match(r'^("[^"]+"|[-\w.$]+):', l)
        if b: at[b[1].strip('"')] = i
    for i, l in enumerate(lines):
        if re.match(r'\s+(br|switch) ', l) and '!llvm.loop' not in l:
            back = [x.strip('"') for x in re.findall(r'label %("[^"]+"|[-\w.$]+)', l) if at.get(x.strip('"'), 1 << 30) <= i]
            if back:
                if back[0] not in ids: ids[back[0]] = nxt; extra.append(f'!{nxt} = distinct !{{!{nxt}, !{al}}}'); nxt += 1; new += 1
                lines[i] = l+f', !llvm.loop !{ids[back[0]]}'
    out.append('\n'.join(lines))
open(sys.argv[2], 'w').write(''.join(out)+'\n'+'\n'.join(extra)+'\n'); print(f'loops with an id before: {old}, tagged: {new}')
