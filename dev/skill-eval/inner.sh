#!/bin/bash
# runs in private mount+pid namespace: inner.sh RUNDIR MAXTURNS TOKENFILE_COPY
set -e
run=$1
mount --make-rprivate /
mkdir -p /mnt/w0 2>/dev/null || true
mount -t tmpfs none /mnt; mkdir -p /mnt/w; mount --bind "$run/box" /mnt/w
exec 9<"$run/prompt.txt"
mount -t tmpfs none /home/user; mount -t tmpfs none /root/.claude; mount -t tmpfs none /root/.local 
mount -t tmpfs none /tmp; chmod 1777 /tmp
export HOME=/mnt/w/home; cd /mnt/w/ws
prompt=$(cat <&9)
keep=(PATH="/mnt/w/bin:$PATH" HOME=/mnt/w/home LANG=C.UTF-8 TERM=dumb GIT_AUTHOR_NAME=dev GIT_AUTHOR_EMAIL=dev@example.com GIT_COMMITTER_NAME=dev GIT_COMMITTER_EMAIL=dev@example.com)
for v in ANTHROPIC_BASE_URL HTTPS_PROXY https_proxy NO_PROXY no_proxy NODE_EXTRA_CA_CERTS SSL_CERT_FILE CLAUDE_SESSION_INGRESS_TOKEN_FILE CLAUDE_CODE_PROVIDER_MANAGED_BY_HOST; do [ -n "${!v:-}" ] && keep+=("$v=${!v}"); done
[ -f /mnt/w/env ] && while IFS= read -r l; do keep+=("$l"); done </mnt/w/env
exec env -i "${keep[@]}" timeout 600 claude -p "$prompt" --model "$MODEL" --effort medium --output-format stream-json --verbose --max-turns 60 --tools "Bash,Read,Glob,Grep,Skill,Edit,Write" --allowedTools "Bash Read Glob Grep Skill Edit Write" </dev/null
