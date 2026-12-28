#!/bin/bash
# drive.sh SEED "TASKS" "CONDS" "REPS" (env ROUND MODEL FORCE): shuffled, 4 parallel
cd "$(dirname "$0")"
for t in $2; do for c in $3; do for r in $4; do echo "$t $c $r"; done; done; done |
 python3 -c 'import sys,random;l=sys.stdin.readlines();random.Random(int(sys.argv[1])).shuffle(l);sys.stdout.writelines(l)' $1 |
 xargs -P 4 -L1 ./run.sh
