#!/bin/bash
# campaign.sh link|run : the limited A/B of M1a, today's archive (A, bb07167) against the one of this commit (M1a). Gates and method: ../m0/GATES.md. M = work dir of ../m0.
set -e; export LC_ALL=C; m() { python3 docs/mir/data/518/m0/m518.py "$@"; }
CELLS=upd/off,upd/rc,pre/off,pop/off,pop/rc,churn/off,churn/rc,noalloc/rc,hcycle/rc,hlex/rc; ORDERS=upd/off,upd/rc,pop/rc,churn/rc; PADS=0,16,32,48,64,80,96,112,128,144,160,176
if [ "$1" = link ]; then m rounds /dev/null $CELLS A,M1a 0; m orders /dev/null $ORDERS A,M1a 1-21 -1; m pads /dev/null arena/rc A,M1a $PADS -1; exit; fi
rm -f $M/a-*.jsonl; m rounds $M/a-main.jsonl $CELLS A,M1a 30; m orders $M/a-orders.jsonl $ORDERS A,M1a 1-21 3; m pads $M/a-pads.jsonl arena/rc A,M1a $PADS 3; echo DONE
