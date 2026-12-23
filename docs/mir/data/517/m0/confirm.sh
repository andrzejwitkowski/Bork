#!/bin/bash
# confirm.sh : the confirmation of M0, one process at a time. Definitions: GATES.md
set -e; D=docs/mir/data/517/m0
python3 $D/m0.py aligned upd,pop,churn,noalloc,fanout,phased,scc,vec,vect,hread,hcycle,hwrite,arena,sort,smallfns,bigcode
python3 $D/m0.py link gnu upd,pop,churn,noalloc,fanout,phased,scc,vec,vect,hread,hcycle,hwrite,arena,sort,smallfns,bigcode A,B,C,D,A:l64,D:l64 0
python3 $D/m0.py link pad upd,pop,churn,noalloc,fanout,phased,scc,vec,vect,hread,hcycle,hwrite,arena,sort,smallfns,bigcode A,A:l64,D,D:l64 0,16,32,48,64,80,96,112,128,144,160,176
python3 $D/m0.py link shuf upd,pop,churn,noalloc,fanout,phased,scc,vec,vect,hread,hcycle,hwrite,arena,sort,smallfns,bigcode A,B,C,D 1-21
rm -f $M/c_std.jsonl $M/c_pad.jsonl $M/c_shuf.jsonl
python3 $D/m0.py measure $M/c_std.jsonl gnu upd/off,upd/rc,upd/rc-hybrid,upd/tracing,pop/rc,churn/rc,churn/rc-hybrid,noalloc/rc,noalloc/rc-hybrid,fanout/rc,phased/rc,scc/rc,vec/rc,vect/tracing,hread/rc,hcycle/rc,hwrite/rc,arena/off,sort/off,smallfns/off,bigcode/off A,B,C,D,A:l64,D:l64 0 11
python3 $D/m0.py measure $M/c_pad.jsonl pad arena/off,sort/off,smallfns/off,bigcode/off,upd/rc,churn/rc,noalloc/rc,hcycle/rc,vec/rc,scc/rc A,A:l64,D,D:l64 0,16,32,48,64,80,96,112,128,144,160,176 5
python3 $D/m0.py measure $M/c_shuf.jsonl shuf upd/off,upd/rc,upd/rc-hybrid,upd/tracing,pop/rc,churn/rc,churn/rc-hybrid,noalloc/rc,noalloc/rc-hybrid,fanout/rc,phased/rc,scc/rc,vec/rc,vect/tracing,hread/rc,hcycle/rc,hwrite/rc,arena/off,sort/off,smallfns/off,bigcode/off A,B,C,D 1-21 5
echo CONFIRM DONE
