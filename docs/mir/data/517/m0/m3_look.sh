#!/bin/bash
# m3_look.sh build|measure : a first look at LLD symbol ordering and BOLT, profiles from the training programs only
set -e; D=docs/mir/data/517/m0; BB=$M/tools/bolt/usr/lib/llvm-22/bin; export LD_LIBRARY_PATH=$HOME/llvm23-prefix/usr/lib/x86_64-linux-gnu
NL="-lgcc_s -lutil -lrt -lpthread -lm -ldl"; L="clang -fuse-ld=lld -B$M/lld"; PR="upd churn noalloc"; SEEDS=$(seq 8)
F="-reorder-blocks=ext-tsp -reorder-functions=cdsort -split-functions -split-all-cold"
if [ $1 = build ]; then
  mkdir -p $M/b; : > $M/b/time
  for l in ${LIBS:-B D}; do
    for t in cycles mixed1 mixed50 weak small; do for p in off rc tracing; do
      $L -Wl,-q -o $M/b/t_$t-$l $M/o/t_$t.base.o $M/lib/$l/libbork_runtime.a $NL
      BORK_ADAPTIVE_GC=$p taskset -c 4 perf record -q -e cycles:u -j any,u -c 200003 -o $M/b/$l-$t-$p.data $M/b/t_$t-$l > /dev/null 2>> $M/b/perf.err
      $BB/perf2bolt -p $M/b/$l-$t-$p.data -o $M/b/$l-$t-$p.fdata $M/b/t_$t-$l >> $M/b/perf2bolt.log 2>&1
      perf script --no-demangle -i $M/b/$l-$t-$p.data -F ip,sym 2>/dev/null | awk "NF==2{print \$2}" | sort | uniq -c | awk -v n=1 '{c[$2]=$1; s+=$1} END{for(k in c) print c[k]/s, k}' > $M/b/$l-$t-$p.sym
    done; done
    $BB/merge-fdata $M/b/$l-*.fdata > $M/b/$l.fdata 2>> $M/b/perf2bolt.log
    cat $M/b/$l-*.sym | awk '{c[$2]+=$1} END{for(k in c) if (c[k]>0.0005) print c[k], k}' | sort -rn | awk '$2!="main"{print $2}' > $M/b/$l.names
    nm $M/lib/$l/libbork_runtime.a 2>/dev/null | awk 'NF==3{print $3}' | sort -u > $M/b/$l.all
    grep -Fxf $M/b/$l.all $M/b/$l.names > $M/b/$l.ord || true
    echo "$l hot names $(wc -l < $M/b/$l.names), in the archive $(wc -l < $M/b/$l.ord)"
    for q in $PR; do for i in $SEEDS; do x=$M/x/$q
      A="$M/o/$q.base.o $M/lib/$l/libbork_runtime.a $NL"; S="-Wl,--shuffle-sections=.text*=$i"
      $L $S -Wl,-q -o $x-$l+q-shuf-$i $A
      $L $S -Wl,--no-warn-symbol-ordering -Wl,--symbol-ordering-file=$M/b/$l.ord -o $x-$l+ord-shuf-$i $A
      t=$(date +%s%N); $BB/llvm-bolt $x-$l+q-shuf-$i -o $x-$l+bolt-shuf-$i -data $M/b/$l.fdata $F > $M/b/bolt.log 2>&1 || { tail $M/b/bolt.log; exit 1; }; echo "bolt $q $l $i $(( ($(date +%s%N)-t)/1000000 )) ms" >> $M/b/time
    done; for k in gnu lld; do [ $k = gnu ] && c=clang || c=$L; $c -o $x-$l-$k-0 $A; done; done
  done
else
  python3 $D/m0.py measure $M/l_shuf.jsonl shuf upd/rc,churn/rc,noalloc/rc B,B+q,B+ord,B+bolt,D,D+q,D+ord,D+bolt 1-8 4
  python3 $D/m0.py measure $M/l_std.jsonl lld upd/rc,churn/rc,noalloc/rc A,B,D 0 11
fi
