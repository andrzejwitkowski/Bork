import sys,re
for l in sys.stdin:
    g=lambda k,i=0:(re.findall(r'(?<![\w])'+k+r'=(\S+)',l) or ['?'])[i]
    tot=lambda k:sum(map(int,re.findall(r'(?<![\w])'+k+r'=(\d+)',l)))
    w=re.search(r'gc witness.*?chron_n=\d+',l); w=w.group(0) if w else ''
    gw=lambda k:(re.findall(r' '+k+r'=(\S+)',w) or ['?'])[0]
    print(f"{g('prog'):13} {g('n'):>5} {g('policy'):9} {g('k')}/{g('work')} {g('label'):8} x={g('exit')} an={tot('analyses')-tot('executed_analyses') if 0 else sum(map(int,re.findall(r' analyses=(\d+)',l))):5} work={tot('members')+tot('edges'):9} slots={tot('visited_slots'):9} pu={g('scanned_units'):>6} wu={gw('units'):>6} max={gw('max_units')} acc={gw('accepted')} seeds={gw('wseeds')} chain={gw('chain')} depth={gw('depth')} solved={gw('solved')}/{gw('xgens')} bad={gw('bad')} lost={gw('lost')} wrong={gw('bad_owner')},{gw('wrong_proof')} chron={gw('chron')[:6]}/{gw('chron_n')} destr={g('arenas_destroyed')}")
