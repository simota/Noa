#!/usr/bin/env python3
"""Fail when the workspace's dependency layering is broken.

Reads `cargo metadata` JSON from stdin, or runs cargo itself with `--cargo`, and checks three rules:

1. Layers. Each workspace package has a layer in LAYERS; it may depend
   (normal, build or dev) only on workspace packages of a lower layer.
   A package with no layer fails, so a new crate gets placed on purpose.
2. GUI. Only noa-app and noa-render may depend on wgpu, and only noa-app on
   winit, directly. Packages at the `noa-grid` layer and below must not reach
   wgpu, winit or naga through any normal dependency, however indirect.
3. Fidelity core. The VT parser and terminal model are written from scratch:
   no workspace package depends on vte or alacritty_terminal.
"""

import json
import subprocess
import sys

# The reusable core at the bottom, the platform app at the top.
LAYERS = {
    "noa-core": 0,
    "noa-vt": 1,
    "noa-grid": 2,
    "noa-font": 2,
    "noa-theme": 2,
    "noa-config": 2,
    "noa-pty": 2,
    "noa-ipc": 2,
    "noa-remote": 2,
    "noa-widget": 2,
    "noa-render": 3,
    "noa-app": 4,
    "noa": 5,
    "noa-parity": 5,
    "drain-staircase": 5,
}
GUI_AGNOSTIC_MAX_LAYER = 2
DIRECT_GUI = {"wgpu": {"noa-app", "noa-render"}, "winit": {"noa-app"}}
TRANSITIVE_GUI = {"wgpu", "winit", "naga"}
BANNED = {"vte", "alacritty_terminal"}


def violations(meta):
    out = []
    members = set(meta["workspace_members"])
    packages = {p["id"]: p for p in meta["packages"]}
    workspace = {packages[i]["name"] for i in members}
    for pid in sorted(members, key=lambda i: packages[i]["name"]):
        pkg = packages[pid]
        name = pkg["name"]
        layer = LAYERS.get(name)
        if layer is None:
            out.append(f"{name} has no layer: add it to LAYERS in scripts/check-boundaries.py")
        for dep in pkg["dependencies"]:
            dname = dep["name"]
            if dname in BANNED:
                out.append(f"{name} depends on {dname}: the VT parser and grid are written from scratch")
            if dname in DIRECT_GUI and name not in DIRECT_GUI[dname]:
                out.append(f"{name} depends on {dname}: only {sorted(DIRECT_GUI[dname])} may")
            if dname in workspace and layer is not None:
                dlayer = LAYERS.get(dname)
                if dlayer is not None and dlayer >= layer:
                    out.append(
                        f"{name} (layer {layer}) depends on {dname} (layer {dlayer}): "
                        "a package depends only on lower layers"
                    )
    resolve = meta.get("resolve")
    if resolve:
        nodes = {n["id"]: n for n in resolve["nodes"]}

        def normal_deps(nid):
            for d in nodes[nid]["deps"]:
                kinds = d.get("dep_kinds") or [{"kind": None}]
                if any(k.get("kind") in (None, "normal") for k in kinds):
                    yield d["pkg"]

        for pid in members:
            name = packages[pid]["name"]
            if LAYERS.get(name, 99) > GUI_AGNOSTIC_MAX_LAYER:
                continue
            seen, stack, parent = {pid}, [pid], {}
            while stack:
                cur = stack.pop()
                for nxt in normal_deps(cur):
                    if nxt in seen:
                        continue
                    seen.add(nxt)
                    parent[nxt] = cur
                    if packages[nxt]["name"] in TRANSITIVE_GUI:
                        chain, c = [], nxt
                        while c in parent:
                            chain.append(packages[c]["name"])
                            c = parent[c]
                        path = " -> ".join([name] + chain[::-1])
                        out.append(f"{name} must stay GUI-agnostic but reaches {packages[nxt]['name']}: {path}")
                    else:
                        stack.append(nxt)
    return out


def cargo_metadata(*extra):
    return subprocess.run(
        ["cargo", "metadata", "--format-version", "1", *extra],
        capture_output=True, text=True,
    )


def main():
    if "--cargo" not in sys.argv:
        bad = violations(json.loads(sys.stdin.read()))
    else:
        # Direct rules from the manifests as declared; the transitive GUI rule
        # needs the resolved graph, which a lockfile out of date cannot give.
        direct = cargo_metadata("--no-deps")
        if direct.returncode != 0:
            print(direct.stderr.strip())
            return 1
        bad = violations(json.loads(direct.stdout))
        full = cargo_metadata("--locked")
        if full.returncode != 0:
            bad.append("cannot resolve the dependency graph (--locked): " + full.stderr.strip().splitlines()[-1])
        else:
            bad += [v for v in violations(json.loads(full.stdout)) if v not in bad]
    for line in bad:
        print(line)
    return 1 if bad else 0


if __name__ == "__main__":
    sys.exit(main())
