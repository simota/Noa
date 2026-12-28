#!/bin/bash
# run.sh TASK COND REP  -> runs/TASK/<opaque id>/
S=$(cd "$(dirname "$0")" && pwd); t=$1 c=$2 r=$3; export MODEL=${MODEL:?the model to test}
id=$(printf '%s' "$t/$c/$r/${ROUND:-dev}" | sha256sum | cut -c1-12); d=$S/runs/${ROUND:-dev}/$t/$id
[ -s "$d/result.json" ] && exit 0
rm -rf "$d"; mkdir -p "$d/box/home/.claude/skills" "$d/box/ws" "$d/box/bin"
[ "$c" = C ] || cp -rL "$S/cond/$c/." "$d/box/home/.claude/skills/"
BOX="$d/box" WS="$d/box/ws" bash "$S/tasks/$t/setup.sh" >"$d/setup.log" 2>&1 || { echo "setup failed $t"; exit 1; }
cp "$S/tasks/$t/prompt.txt" "$d/prompt.txt"
[ -z "${FORCE:-}" ] || { f=$(cat "$S/tasks/$t/skill"); [ "$c" = C ] || sed -i "1i Use the $f skill." "$d/prompt.txt"; }
s=$(date +%s); unshare -m -p -f --mount-proc "$S/inner.sh" "$d" >"$d/out.jsonl" 2>"$d/err.txt"; rc=$?
jq -c 'select(.type=="result")' "$d/out.jsonl" | tail -1 >"$d/result.json"
jq -nc --arg t "$t" --arg c "$c" --arg r "$r" --arg id "$id" --argjson rc $rc --argjson wall $(( $(date +%s)-s )) '{task:$t,cond:$c,rep:$r,id:$id,rc:$rc,wall:$wall}' >>"$S/runs/${ROUND:-dev}/key.jsonl"
