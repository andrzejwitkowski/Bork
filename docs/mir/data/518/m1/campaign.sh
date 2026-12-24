#!/bin/bash
# campaign.sh link|run : the final targeted qualification of M1 (GATES.md here). Fixed before the first run. M = work dir of ../m0 with lib/{A,AB,M1,D}.
# The measured part is cut off after 30 minutes: cells it does not reach are NOT_RUN. adaptive_fanout goes first in the placements, its verdict is the one owed.
set -e; export LC_ALL=C; D=docs/mir/data/518; m() { python3 $D/m0/m518.py "$@"; }; L=A,AB,M1,D
FAMILIES=upd/off,upd/rc,upd/rc-hybrid,pre/off,pre/rc,pop/off,pop/rc,churn/off,churn/rc,churn/rc-hybrid,noalloc/off,noalloc/rc,hcycle/rc,hlex/rc,vec/rc,phased/rc,fanout/rc
HYBRID=pre/rc-hybrid,pop/rc-hybrid,noalloc/rc-hybrid,hcycle/rc-hybrid,hlex/rc-hybrid,vec/rc-hybrid,phased/rc-hybrid,fanout/rc-hybrid
FULL=upd/tracing,vect/tracing; KWORK=churn/rc/256/64,hcycle/rc/256/64,churn/rc/4096/16384,hcycle/rc/4096/16384
PLACES=fanout/rc-hybrid,upd/off,upd/rc,upd/rc-hybrid,pop/rc,churn/rc,churn/rc-hybrid,noalloc/rc,noalloc/rc-hybrid,hcycle/rc,hcycle/rc-hybrid,vec/rc,vect/tracing,hlex/rc
ALL=$FAMILIES,$HYBRID,$FULL,$KWORK
if [ "$1" = link ]; then rm -f $M/x/*; m rounds /dev/null $ALL $L 0; m orders /dev/null fanout/rc $L 1-42 -1; m orders /dev/null $PLACES $L 1-21 -1; ls $M/x | wc -l; exit; fi
if [ "$1" = timed ]; then date; m rounds $M/q-main.jsonl $ALL $L 30; m orders $M/q-orders.jsonl fanout/rc $L 1-42 5; m orders $M/q-orders.jsonl $PLACES $L 1-21 3; date; echo TIMED DONE; exit; fi
rm -f $M/q-*; timeout 1800 "$0" timed || { e=$?; [ $e = 124 ] || exit $e; echo "CUT OFF: the cells without a line above are NOT_RUN"; }
python3 $D/m1/share.py A,M1 upd/off,upd/rc,pre/off,pop/rc,churn/off,churn/rc,noalloc/rc,hcycle/rc,hlex/rc,vec/rc,phased/rc,fanout/rc,upd/rc-hybrid,churn/rc-hybrid 3 > $M/q-share.md
m rss churn/rc,churn/rc-hybrid,hcycle/rc,hcycle/rc-hybrid,hlex/rc,vec/rc,phased/rc,fanout/rc $L > $M/q-rss.md; echo DONE
