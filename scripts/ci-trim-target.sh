#!/usr/bin/env bash
# Trim the shared target directory before CI saves it as a cache.
#
# CI caches the target directory between runs so that the registry
# dependencies of the workspace and of the widget crates are not compiled from
# scratch every time. Two kinds of artifacts in it are of no use to a later run:
#   - Noa's own packages (the workspace members and the widget crates): a fresh
#     checkout makes their sources newer than any cached artifact, so they are
#     rebuilt on every run. The final binaries and incremental state likewise.
#   - What a restored, older cache brought along and this run did not use, such
#     as the previous version of a dependency. Without this each lockfile
#     change would add to the cache and nothing would ever leave it.
# This keeps the cache small enough to restore quickly and to fit the
# repository's cache quota.
#
# Run it right after scripts/verify.sh passed: .verify/manifests names what that
# run built, and Cargo, for which all of it is fresh, lists the artifacts.
# This is not a check and changes nothing that scripts/verify.sh tests.
set -euo pipefail
cd "$(dirname "$0")/.."
target=${CARGO_TARGET_DIR:-target}
[ -d "$target/debug" ] || exit 0

used=.verify/artifacts.json
: >"$used"
while IFS= read -r m; do
  if [ "$m" = Cargo.toml ]; then
    [ "$(uname -s)" = Linux ] &&
      cargo clippy --workspace --all-targets --locked --message-format=json >>"$used"
    cargo build --workspace --locked --message-format=json >>"$used"
    cargo test --workspace --locked --no-run --message-format=json >>"$used"
  else
    cargo build --manifest-path "$m" --locked --all-targets --message-format=json >>"$used"
    cargo test --manifest-path "$m" --locked --no-run --message-format=json >>"$used"
  fi
done < <(sort -u .verify/manifests)

for m in Cargo.toml widgets/*/Cargo.toml; do
  cargo metadata --manifest-path "$m" --no-deps --format-version 1 --offline
done | python3 -I -c '
import json, os, re, shutil, sys

def size(path):
    total = 0
    for root, _, files in os.walk(path):
        for f in files:
            try: total += os.lstat(os.path.join(root, f)).st_size
            except OSError: pass
    return total

# The names of Noa own packages and their targets, from the manifests.
dec = json.JSONDecoder(); s = sys.stdin.read(); i = 0; names = set()
while i < len(s):
    if s[i].isspace(): i += 1; continue
    doc, i = dec.raw_decode(s, i)
    for p in doc["packages"]:
        for n in [p["name"]] + [t["name"] for t in p["targets"]]:
            names.update({n, n.replace("-", "_")})

# The hash of every unit that this run used. Cargo names a file, the directory
# of a build script and the fingerprint of a unit by the same hash.
used = set()
for line in open(sys.argv[2]):
    message = json.loads(line)
    for path in message.get("filenames", []) + [message.get("out_dir", "")]:
        used.update(re.findall(r"-([0-9a-f]{16})(?=[./]|$)", path))
if not used: sys.exit("ci-trim-target: Cargo listed no artifact")

target = sys.argv[1]; profile = os.path.join(target, "debug")
before = size(target)
def remove(path):
    if os.path.isdir(path) and not os.path.islink(path): shutil.rmtree(path)
    elif os.path.lexists(path): os.remove(path)

# Final binaries, examples and incremental state: rebuilt on every run.
for e in os.scandir(profile):
    if e.is_file(follow_symlinks=False) or e.name in ("examples", "incremental"):
        remove(e.path)
# A unit is <name>-<16 hex digits>[.ext]; the name must match exactly, so a
# registry crate whose name merely starts with one of Noa is kept.
unit = re.compile(r"(.+)-([0-9a-f]{16})(\..*)?$")
for sub in ("deps", ".fingerprint", "build"):
    d = os.path.join(profile, sub)
    if not os.path.isdir(d): continue
    for e in os.scandir(d):
        m = unit.match(e.name)
        if m and (m.group(1) in names or m.group(2) not in used): remove(e.path)
print(f"ci-trim-target: {before >> 20} MiB -> {size(target) >> 20} MiB")
' "$target" "$used"
