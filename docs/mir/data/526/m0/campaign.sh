#!/bin/bash
# campaign.sh link|run : the estimate of M0 (GATES.md here), fixed before its first run. M = work dir of ../../518/m0 with lib/M2 (cd74967) and the objects of sites.py.
set -e; export LC_ALL=C; m() { python3 docs/mir/data/518/m0/m518.py "$@"; }; L=M2:T,M2:Ra,M2:Rb
REST=upd/off,upd/rc,upd/rc-hybrid,pre/off,pre/rc,churn/off,churn/rc,churn/rc-hybrid,noalloc/off,noalloc/rc,hcycle/rc,hlex/rc,vec/rc,phased/rc,fanout/rc; ALL=$REST,pop/off,pop/rc
if [ "$1" = link ]; then rm -f $M/x/*; m rounds /dev/null $ALL $L 0; m orders /dev/null $REST $L 1-21 -1; ls $M/x | wc -l; exit; fi
if [ "$1" = timed ]; then date; m orders $M/w-orders.jsonl $REST $L 1-21 3; date; m rounds $M/w-main.jsonl $ALL $L 30; date; echo TIMED DONE; exit; fi
rm -f $M/w-*.jsonl; timeout 900 "$0" timed || { e=$?; [ $e = 124 ] || exit $e; echo "CUT OFF: cells without a line above are NOT_RUN"; }
sed -i 's/"M2:/"/' $M/w-main.jsonl $M/w-orders.jsonl; m rss upd/rc,churn/rc,hcycle/rc,hlex/rc,vec/rc,phased/rc M2:T,M2:Ra,M2:Rb > $M/w-rss.md; echo DONE
