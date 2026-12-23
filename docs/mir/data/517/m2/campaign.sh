#!/bin/bash
# campaign.sh : M2, one process at a time (GATES.md). M = work dir of ../m0 with lib/A and lib/P.
set -e; D=docs/mir/data/517; PADS=0,16,32,48,64,80,96,112,128,144,160,176
python3 $D/m2/files.py copies $M/f_copies.jsonl
python3 $D/m2/files.py slow $M/f_slow.jsonl
python3 $D/m0/m0.py measure $M/p_pad.jsonl pad arena/off,sort/off,smallfns/off,bigcode/off,upd/rc,churn/rc,noalloc/rc,hcycle/rc,vec/rc,scc/rc A,A:l64,P,P:l64 $PADS 5
python3 $D/m0/m0.py measure $M/p_shuf.jsonl shuf upd/off,upd/rc,upd/rc-hybrid,upd/tracing,pop/rc,churn/rc,churn/rc-hybrid,noalloc/rc,noalloc/rc-hybrid,fanout/rc,phased/rc,scc/rc,vec/rc,vect/tracing,hread/rc,hcycle/rc,hwrite/rc,arena/off,sort/off,smallfns/off,bigcode/off A,P 1-21 5
echo CAMPAIGN DONE
