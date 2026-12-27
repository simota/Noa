"""Print a hash of what decides the build of the registry dependencies.

CI keys its build cache on this. It covers every lockfile and manifest of the
workspace and the widgets, except the versions of Noa's own packages: these
are rebuilt on every run, and a release raises them in every lockfile without
changing one dependency.
"""

import glob
import hashlib
import re
import sys

OWN_VERSION = re.compile(r'(\[\[package\]\]\nname = "[^"]+"\n)version = "[^"]+"\n(?!source = )')
WORKSPACE_VERSION = re.compile(r'(?m)^(\[workspace\.package\]\n(?:(?!\[).*\n)*?)version = "[^"]+"\n')


def main() -> None:
    names = ["Cargo.toml", "Cargo.lock"]
    names += sorted(glob.glob("widgets/*/Cargo.toml") + glob.glob("widgets/*/Cargo.lock"))
    digest = hashlib.sha256()
    for name in names:
        with open(name, encoding="utf-8") as file:
            text = file.read()
        pattern = OWN_VERSION if name.endswith(".lock") else WORKSPACE_VERSION
        digest.update(f"{name}\n{pattern.sub(r'\1', text)}\n".encode())
    sys.stdout.write(digest.hexdigest() + "\n")


if __name__ == "__main__":
    main()
