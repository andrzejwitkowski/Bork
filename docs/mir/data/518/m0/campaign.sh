#!/bin/bash
# campaign.sh link | run : the programs of GATES.md, one process at a time. M = work dir with lib/{A,B1,B2,B3,B,BX,C,D,DX}.
set -e; m() { python3 docs/mir/data/518/m0/m518.py "$@"; }; D=docs/mir/data/518/m0
MAIN=upd/off,upd/rc,upd/rc-hybrid,upd/tracing,pre/off,pre/rc,pop/off,pop/rc,churn/off,churn/rc,churn/rc-hybrid,noalloc/off,noalloc/rc,hcycle/rc,hlex/rc,vec/rc,phased/rc,fanout/rc,churn/rc/256/64,hcycle/rc/256/64,vec/rc/256/64,churn/rc/4096/16384,hcycle/rc/4096/16384
ORDERS=upd/off,upd/rc,pop/rc,churn/rc,noalloc/rc,hcycle/rc; PADS=0,16,32,48,64,80,96,112,128,144,160,176
if [ "$1" = link ]; then rm -f $M/x/*; m orders /dev/null $ORDERS A,B,C,D 1-21 -1; m pads /dev/null arena/rc A,B,D $PADS -1
  m rounds /dev/null $MAIN A,B,C,D,B1,B2,B3,BX,DX 0; ls $M/x | wc -l; exit; fi
rm -f $M/{main,steps,orders,pads}.jsonl; date
m rounds $M/main.jsonl $MAIN A,B,C,D 30
m orders $M/orders.jsonl $ORDERS A,B,C,D 1-21 3
m pads $M/pads.jsonl arena/rc A,B,D $PADS 3
m rounds $M/steps.jsonl upd/off,pre/off,pop/rc A,B1 30
m rounds $M/steps.jsonl noalloc/rc,hlex/rc A,B1,B2 30
m rounds $M/steps.jsonl upd/rc,churn/rc A,B1,B2,B,BX,DX 30
m rounds $M/steps.jsonl hcycle/rc,vec/rc A,B2,B3,B,BX,DX 30
m rounds $M/steps.jsonl churn/off A,B,BX,DX 30
date; echo CAMPAIGN DONE
