#!/bin/sh
# Install this repository's agent skills (every skills/*/SKILL.md) by linking
# each one into the skills directory of Claude Code, Codex and agy, so they
# follow this checkout as it updates.
#
#   scripts/install-agent-skill.sh                 # claude, codex and agy
#   scripts/install-agent-skill.sh --agent codex   # only that agent (repeatable)
#   scripts/install-agent-skill.sh --dir DIR       # only DIR (e.g. a project's .claude/skills)
#   scripts/install-agent-skill.sh --uninstall     # remove the links again
#
# Skills directories: claude ~/.claude/skills, codex ~/.codex/skills,
# agy ~/.gemini/antigravity-cli/skills. An agent whose home directory
# (~/.claude, ~/.codex, ~/.gemini/antigravity-cli) does not exist is skipped.
# Anything already at a destination that is not this link is left alone.
set -eu

here=$(cd "$(dirname "$0")/.." && pwd -P)
uninstall=0
explicit_targets=0

agent_dir() {
  case $1 in
    claude) printf '%s\n' "$HOME/.claude/skills" ;;
    codex) printf '%s\n' "$HOME/.codex/skills" ;;
    agy) printf '%s\n' "$HOME/.gemini/antigravity-cli/skills" ;;
    *) echo "unknown agent: $1 (claude, codex or agy)" >&2; exit 2 ;;
  esac
}

# Validate every argument before writing, and find --uninstall regardless of
# its position. A function keeps the original argument boundaries for later:
# a quoted directory may contain glob characters or even a newline.
validate_args() {
  while [ $# -gt 0 ]; do
    case $1 in
      --agent) [ $# -ge 2 ] || { echo "--agent needs a name" >&2; exit 2; }; agent_dir "$2" >/dev/null; explicit_targets=1; shift 2 ;;
      --dir) [ $# -ge 2 ] && [ -n "$2" ] || { echo "--dir needs a non-empty directory" >&2; exit 2; }; explicit_targets=1; shift 2 ;;
      --uninstall) uninstall=1; shift ;;
      -h | --help) sed -n '2,14p' "$0" | sed 's/^# \{0,1\}//'; exit 0 ;;
      *) echo "unknown argument: $1" >&2; exit 2 ;;
    esac
  done
}
validate_args "$@"

found_skill=0
for manifest in "$here"/skills/*/SKILL.md; do
  if [ -f "$manifest" ]; then found_skill=1; break; fi
done
[ "$found_skill" = 1 ] || { echo "no skills found under $here/skills" >&2; exit 1; }

status=0
install_dir() {
  destination=$1
  # Keep relative paths beginning with '-' from becoming utility options.
  case $destination in -*) destination="./$destination" ;; esac
  for manifest in "$here"/skills/*/SKILL.md; do
    [ -f "$manifest" ] || continue
    source=${manifest%/SKILL.md}
    name=${source##*/}
    link="$destination/$name"
    if [ -L "$link" ] && [ "$(readlink "$link")" = "$source" ]; then
      if [ "$uninstall" = 1 ]; then
        rm "$link"
        echo "removed $link"
      else
        echo "already installed: $link -> $source"
      fi
    elif [ -e "$link" ] || [ -L "$link" ]; then
      echo "$link already exists and is not a link to $source; left alone" >&2
      status=1
    elif [ "$uninstall" = 1 ]; then
      echo "$link is not installed"
    else
      mkdir -p "$destination"
      ln -s "$source" "$link"
      echo "installed: $link -> $source"
    fi
  done
}

if [ "$explicit_targets" = 0 ]; then
  # With neither --agent nor --dir, every agent installed on this machine.
  for agent in claude codex agy; do
    dir=$(agent_dir "$agent")
    if [ ! -d "$(dirname "$dir")" ]; then
      echo "skip $agent ($(dirname "$dir") not found)"
      continue
    fi
    install_dir "$dir"
  done
else
  while [ $# -gt 0 ]; do
    case $1 in
      --agent) install_dir "$(agent_dir "$2")"; shift 2 ;;
      --dir) install_dir "$2"; shift 2 ;;
      --uninstall) shift ;;
    esac
  done
fi
exit "$status"
