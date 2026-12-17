import re,sys,glob,os
def loc(s,l):
    m=re.search(r'_%s\{(.*?)\}(?: _|\s*\||$)'%l,s)
    return m.group(1) if m else ''
def fld(t,k):
    m=re.search(k+r'=(Some\(.*?\)|None|\[.*?\]|\{.*?\})(?= \w+=|$)',t)
    return m.group(1) if m else '?'
for f in sorted(glob.glob(sys.argv[1]+'/*.dump')):
    n=os.path.basename(f)[:-5]
    print('##',n)
    for line in open(f):
        if '[term]' in line: continue
        m=re.match(r'D0DUMP fn=(\S+) defer=\S+ (bb\d+\[\d+\]) region=RegionId\((\d+)\) stmt=(\w+)\(?(\w*)',line)
        if not m: continue
        fn,pos,reg,k1,k2=m.groups()
        if fn.startswith(('Vec.','SegVec.','vec','segVec','Buf','Stack','Option')) : continue
        parts=line.split(' | ')
        ctx=parts[1].strip() if len(parts)>2 else ''
        after=[p for p in parts if p.startswith('AFTER')]
        a=after[0] if after else ''
        # dst = first local in AFTER
        dm=re.search(r'(?:dst|slot|place): Place \{ local: Local\((\d+)\)',line)
        d=dm.group(1) if dm else '?'
        al=loc(a,d) if d!='?' else ''
        short=lambda k: fld(al,k)
        op=k2 if k1=='Ref' else k1
        # pv roots
        pv=re.search(r'pv=(.*?) oid=',al); pvs=pv.group(1) if pv else ''
        pvs=re.sub(r'Alt \{ pairs: ','',pvs); pvs=re.sub(r', obs: \{\} \}','',pvs)
        if op in ('Count','CountWeak'): continue
        print(f"{fn} {pos} r{reg} {op:13s} {ctx} => _{d}: carrier={short('carrier')} registered={short('registered')} pending={short('pending')} cleanup={short('cleanup')} ref_old={short('ref_old')} pv={pvs}")
