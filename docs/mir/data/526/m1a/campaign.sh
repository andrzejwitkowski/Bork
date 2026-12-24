#!/bin/bash
# campaign.sh link|run : the qualification of M1a, fixed before its first run. Gates: ../m0/GATES.md, unchanged. M = work dir of ../../518/m0 with lib/M2 (cd74967) and the objects of objects.py.
# Base: the compiler of 2aae2d1, before #526. New: this change. Two real compilers, one archive of the runtime. The cells of the gates, and BESIDE them rc-hybrid where it does other work than rc,
# the Fulls of op_ref_update and other K/WORK; those do not enter the aggregate, but a FAIL there counts.
set -e; export LC_ALL=C; m() { python3 docs/mir/data/518/m0/m518.py "$@"; }; L=M2:Base,M2:New
REST=upd/off,upd/rc,upd/rc-hybrid,pre/off,pre/rc,churn/off,churn/rc,churn/rc-hybrid,noalloc/off,noalloc/rc,hcycle/rc,hlex/rc,vec/rc,phased/rc,fanout/rc
BESIDE=hcycle/rc-hybrid,hlex/rc-hybrid,vec/rc-hybrid,upd/tracing,upd/rc/256/64,churn/rc/256/64,churn/rc/4096/16384; ALL=$REST,pop/off,pop/rc
if [ "$1" = link ]; then rm -f $M/x/*; m rounds /dev/null $ALL,$BESIDE $L 0; m orders /dev/null $REST,$BESIDE $L 1-21 -1; ls $M/x | wc -l; exit; fi
if [ "$1" = timed ]; then date; m orders $M/v-orders.jsonl $REST,$BESIDE $L 1-21 3; date; m rounds $M/v-main.jsonl $ALL,$BESIDE $L 30; date; echo TIMED DONE; exit; fi
# Budget: 15 minutes (GATES.md). A run that is cut off ends here with an error: its raw files stay as they are, and no table is made of them.
rm -f $M/v-main.jsonl $M/v-orders.jsonl; timeout 900 "$0" timed || { e=$?; [ $e = 124 ] && echo "INCOMPLETE: cut off after 15 minutes. Cells without a line above are NOT_RUN, the last one is short of samples"; exit $e; }
sed -i 's/"M2:/"/' $M/v-main.jsonl $M/v-orders.jsonl; m rss upd/rc,churn/rc,hcycle/rc,hlex/rc,vec/rc,phased/rc,fanout/rc $L > $M/v-rss.md; echo DONE
