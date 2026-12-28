#!/bin/bash
# drive_sel.sh SETFILE "CONDS" "REPS": shuffled, 4 parallel
cd "$(dirname "$0")"
for i in $(jq -r .id "$1"); do for c in $2; do for r in $3; do echo "$1 $c $r $i"; done; done; done | shuf --random-source=<(yes 7) | xargs -P 4 -L1 ./sel.sh
