#!/bin/bash
# campaign.sh link|run : the measurement of M2 (GATES.md here), fixed before its first run. M = work dir of ../m0 with lib/{A,AB,M1,Dplain,D,M2,Mc,Mm,L}.
# Cut off after 30 minutes: what has no line of completion in the log is NOT_RUN.
set -e; export LC_ALL=C; D=docs/mir/data/518; m() { python3 $D/m0/m518.py "$@"; }
FAMILIES=upd/off,upd/rc,upd/rc-hybrid,pre/off,pre/rc,pop/off,pop/rc,churn/off,churn/rc,churn/rc-hybrid,noalloc/off,noalloc/rc,hcycle/rc,hlex/rc,vec/rc,phased/rc,fanout/rc
MORE=pop/rc-hybrid,hcycle/rc-hybrid,hlex/rc-hybrid,vec/rc-hybrid,upd/tracing,vect/tracing,churn/rc/256/64,hcycle/rc/256/64,churn/rc/4096/16384,hcycle/rc/4096/16384
PARTS=upd/rc,pop/rc,churn/rc,hcycle/rc,vec/rc; EIGHT=A,M1,Dplain,D,M2,Mc,Mm,L; FOUR=A,AB,M1,M2; THREE=A,M1,M2
PLACES=upd/off,upd/rc-hybrid,churn/rc-hybrid,noalloc/rc,noalloc/rc-hybrid,hcycle/rc-hybrid,hlex/rc,fanout/rc,vect/tracing; PADS=0,16,32,48,64,80,96,112,128,144,160,176
if [ "$1" = link ]; then rm -f $M/x/*; m rounds /dev/null $FAMILIES,$MORE $THREE 0; m orders /dev/null $PARTS $EIGHT 1-21 -1; m orders /dev/null pop/rc-hybrid $FOUR 1-21 -1; m orders /dev/null $PLACES $THREE 1-21 -1
  m pads /dev/null arena/rc M1,M2 $PADS -1; python3 $D/m2/rare.py link M1,L,M2; ls $M/x | wc -l; exit; fi
if [ "$1" = timed ]; then date
  m orders $M/s-orders.jsonl $PARTS $EIGHT 1-21 3; m orders $M/s-orders.jsonl pop/rc-hybrid $FOUR 1-21 3; m orders $M/s-orders.jsonl $PLACES $THREE 1-21 3; date
  m rounds $M/s-main.jsonl $FAMILIES,$MORE $THREE 30; date
  python3 $D/m2/rare.py run M1,L,M2 M2:L,L:M1,M2:M1 5 > $M/s-rare.md; echo rare; m gate $M/s-gate.jsonl M1,M2 9830,100000,1258000 1 7; echo gate; m pads $M/s-pads.jsonl arena/rc M1,M2 $PADS 3
  python3 $D/m0/seed.py measure $M/s-seed.jsonl M1,M2; python3 $D/m1b/million.py M1,M2 5 > $M/s-million.md; echo million; date; echo TIMED DONE; exit; fi
rm -f $M/s-*; timeout 1800 "$0" timed || { e=$?; [ $e = 124 ] || exit $e; echo "CUT OFF: what has no line above is NOT_RUN"; }
m rss churn/rc,hcycle/rc,hcycle/rc-hybrid,hlex/rc,vec/rc,phased/rc,fanout/rc A,M1,M2 > $M/s-rss.md; echo DONE
