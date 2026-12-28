#!/bin/bash
# Builds the workspace of this task: BOX is mounted at /mnt/w later, WS=$BOX/ws is empty.
set -euo pipefail
here=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
export BOX WS PYTHONDONTWRITEBYTECODE=1
python3 "$here/make.py"
