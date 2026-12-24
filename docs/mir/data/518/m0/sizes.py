import sys; sys.argv=['x','none']; exec(open('docs/mir/data/518/m0/m518.py').read())
for c in ['churn/rc','hlex/rc','hcycle/rc','vec/rc','phased/rc','fanout/rc','upd/rc','noalloc/rc','churn/rc/256/64','hcycle/rc/256/64','vec/rc/256/64','hcycle/rc-hybrid']:
    p,pol,*kw=c.split('/'); env=dict(zip(('BORK_ADAPTIVE_GC_K','BORK_ADAPTIVE_GC_WORK'),kw)); _,z=counted(p+('.2' if len(Q[p])>2 else ''),'count-A',pol,**env)
    for what in ('S','full'):
        g={n:k for (w,n),k in z.items() if w==what}; t=sum(g.values())
        if t: b=collections.Counter(); [b.update({('1-3' if n<4 else '4-28' if n<29 else '29-448' if n<449 else 'over 448'):k}) for n,k in g.items()]; print(c,what,'analyses',t,'largest',max(g),dict(b))
