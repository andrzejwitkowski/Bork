#!/bin/bash
# campaign.sh link|run|final : the limited comparison of M1c. Fixed before the first run. Gates and method: ../m0/GATES.md. M = work dir of ../m0.
# P the parent (e25aecf, with M1a and M1b); each step alone on it: G room for D at the gate, E one hash for S, R bounded growth of S; M1c all three.
# Second form: the first FAILed in churn, hlex and upd because of G, so G is measured alone in the guard cells too, and hlex over the orders.
# A step stays if it removes work and no cell FAILs. Memory: at most max(1 MiB, 5%) over the parent at EVERY size below, the sizes chosen where the tables differ most.
# final: after the review the path of a full table was changed. G, E and R alone are what they were, so only P and M1c are measured again, in every cell; the
# protected adaptive_churn_noalloc joins the placements. Also fixed before its run.
set -e; export LC_ALL=C; D=docs/mir/data/518; m() { python3 $D/m0/m518.py "$@"; }
LARGE=hcycle/rc,vec/rc,fanout/rc; GUARD=upd/off,upd/rc,churn/rc,noalloc/rc,hlex/rc,vect/tracing; PADS=0,16,32,48,64,80,96,112,128,144,160,176
if [ "$1" = link ]; then rm -f $M/x/*; m rounds /dev/null $LARGE P,E,R,M1c 0; m rounds /dev/null $GUARD P,G,M1c 0; m orders /dev/null hcycle/rc,vec/rc P,E,R,M1c 1-21 -1; m orders /dev/null upd/rc,churn/rc,hlex/rc,vect/tracing P,G,M1c 1-21 -1; m pads /dev/null arena/rc P,M1c $PADS -1; exit; fi
if [ "$1" = final ]; then A=$LARGE,$GUARD; Z=hcycle/rc,vec/rc,upd/rc,churn/rc,hlex/rc,noalloc/rc,vect/tracing; rm -f $M/x/*M1c* $M/f-*.jsonl
  m rounds /dev/null $A P,M1c 0; m orders /dev/null $Z P,M1c 1-21 -1; m pads /dev/null arena/rc P,M1c $PADS -1
  m rounds $M/f-main.jsonl $A P,M1c 30; m orders $M/f-orders.jsonl $Z P,M1c 1-21 3; m pads $M/f-pads.jsonl arena/rc P,M1c $PADS 3; m gate $M/f-gate.jsonl P,M1c 1000,10000,100000,1000000,1258000 1 5
  python3 $D/m1c/retain.py P,M1c 3000,10000,14337,28673,57345,60000,100000,240000,1000000 5 > $M/f-retain.md
  m rss churn/rc,hcycle/rc,hlex/rc,vec/rc,fanout/rc P,M1c > $M/f-rss.md; for p in churn hcycle vec; do echo; echo "$p"; echo; python3 $D/m0/pause.py P,M1c 60 $p; done > $M/f-pause.md
  python3 $D/m1b/million.py P,M1c 7 > $M/f-million.md; echo DONE; exit; fi
rm -f $M/c-*.jsonl; m rounds $M/c-main.jsonl $LARGE P,E,R,M1c 30; m rounds $M/c-main.jsonl $GUARD P,G,M1c 30
m orders $M/c-orders.jsonl hcycle/rc,vec/rc P,E,R,M1c 1-21 3; m orders $M/c-orders.jsonl upd/rc,churn/rc,hlex/rc,vect/tracing P,G,M1c 1-21 3; m pads $M/c-pads.jsonl arena/rc P,M1c $PADS 3
m gate $M/c-gate.jsonl P,G,M1c 1000,1230,9830,10000,78600,100000,629000,1000000,1258000 1 5
python3 $D/m1c/retain.py P,E,R,M1c 3000,10000,14337,28673,57345,60000,100000,240000,1000000 5 > $M/c-retain.md
m rss churn/rc,hcycle/rc,hlex/rc,vec/rc,fanout/rc P,M1c > $M/c-rss.md; python3 $D/m1b/million.py P,M1c 5 > $M/c-million.md; echo DONE
