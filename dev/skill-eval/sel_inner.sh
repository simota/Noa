#!/bin/bash
mount --make-rprivate /; mkdir -p /mnt/w; mount -t tmpfs none /mnt; mkdir -p /mnt/w; mount --bind "$1/box" /mnt/w
exec 9<"$1/prompt.txt"; mount -t tmpfs none /home/user; mount -t tmpfs none /root/.claude; mount -t tmpfs none /tmp
cd /mnt/w/ws; prompt=$(cat <&9)
keep=(PATH="/mnt/w/bin:$PATH" HOME=/mnt/w/home LANG=C.UTF-8 TERM=dumb NOA_BIN=/mnt/w/bin/Noa)
for v in ANTHROPIC_BASE_URL HTTPS_PROXY https_proxy NO_PROXY no_proxy NODE_EXTRA_CA_CERTS SSL_CERT_FILE CLAUDE_SESSION_INGRESS_TOKEN_FILE CLAUDE_CODE_PROVIDER_MANAGED_BY_HOST; do [ -n "${!v:-}" ] && keep+=("$v=${!v}"); done
exec env -i "${keep[@]}" timeout 120 claude -p "$prompt" --model "$MODEL" --effort medium --output-format stream-json --verbose --max-turns 4 --tools "Bash,Read,Glob,Grep,Skill,Edit,Write" --allowedTools "Bash(ls *) Bash(git status *) Bash(git log *) Read Glob Grep Skill" </dev/null
