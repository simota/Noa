#!/bin/bash
# grade_all.sh ROUND: grade every run by its opaque id (the grader sees only the box, not the condition)
S=$(cd "$(dirname "$0")" && pwd); cd "$S/runs/$1"
for d in */*/; do d=${d%/}; [ -s "$d/result.json" ] || continue; [ -s "$d/grade.json" ] && continue
 t=${d%%/*}; unshare -m bash -c 'mount --make-rprivate /; exec 8<"$1"; mount -t tmpfs none /mnt; mkdir /mnt/w; mount --bind "$2/box" /mnt/w; exec python3 -I "$1" /mnt/w' _ "$S/tasks/$t/grade.py" "$PWD/$d" >"$d/grade.json" 2>"$d/grade.err" || echo "grader failed $d"
done
