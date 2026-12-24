#!/bin/bash
# campaign.sh link|run : the limited A/B of M1b, the runtime of its parent (P, 9e04e69, with M1a) against the one of this change (M1b).
# Fixed before the first run. Gates and method: ../m0/GATES.md. M = work dir of ../m0.
# A step stays if it removes work and no cell FAILs; it needs no 3% of its own. Where copies and random orders disagree, both are reported.
set -e; export LC_ALL=C; m() { python3 docs/mir/data/518/m0/m518.py "$@"; }
CELLS=upd/off,upd/rc,upd/tracing,pop/rc,churn/off,churn/rc,noalloc/rc,hcycle/rc,hlex/rc,vec/rc,phased/rc,fanout/rc; ORDERS=upd/rc,churn/rc,noalloc/rc,hcycle/rc; PADS=0,16,32,48,64,80,96,112,128,144,160,176
if [ "$1" = link ]; then rm -f $M/x/*; m rounds /dev/null $CELLS P,M1b 0; m orders /dev/null $ORDERS P,M1b 1-21 -1; m pads /dev/null arena/rc P,M1b $PADS -1; exit; fi
rm -f $M/b-*.jsonl; m rounds $M/b-main.jsonl $CELLS P,M1b 30; m orders $M/b-orders.jsonl $ORDERS P,M1b 1-21 3; m pads $M/b-pads.jsonl arena/rc P,M1b $PADS 3
python3 docs/mir/data/518/m0/pause.py P,M1b 30 > $M/b-pause.md; # Added after the first run had shown a longer Full: a program of 5,404 of them, the longest pauses, and a million arenas.
m rounds $M/b-main.jsonl vect/tracing P,M1b 30; m orders $M/b-orders.jsonl vect/tracing P,M1b 1-21 3
for p in hcycle vec; do echo; echo "$p"; echo; python3 docs/mir/data/518/m0/pause.py P,M1b 60 $p; done >> $M/b-pause.md
m rss churn/rc,hcycle/rc,hlex/rc,vec/rc,fanout/rc P,M1b > $M/b-rss.md; python3 docs/mir/data/518/m1b/million.py P,M1b 7 > $M/b-million.md; echo DONE
