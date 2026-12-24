"""counts_table.py : hashes per iteration of every variant, from $M/counts-*.md (`m518.py count`)."""
import os
M=os.environ['M']; d={}; V=['A','B1','B2','B3x4','B','X','BX']
for l in V:
    for r in open(f'{M}/counts-{l}.md'):
        w=[x.strip() for x in r.split('|')]
        if len(w)>10 and '/' in w[1]: d[w[1],l]=(float(w[3]),float(w[4]),float(w[12]))
print('Hashes per iteration (all maps, growth included) and borrows of `RUNTIME`.\n\n| cell | A | B1 | B2 | B3 | B | X | BX | B/A | BX/A | borrows A | borrows B |\n|'+'---|'*12)
for c in dict.fromkeys(k[0] for k in d):
    f=lambda l: d[c,l][1]
    print(f"| {c} | "+' | '.join(f'{f(l):.0f}' for l in V)+f" | {f('B')/f('A'):.2f} | {f('BX')/f('A'):.2f} | {d[c,'A'][2]:.0f} | {d[c,'B'][2]:.0f} |")
