"""Tests for scripts/check-boundaries.py.

Run: python3 -I -B -m unittest discover -s scripts/tests -p 'test_check_boundaries.py'
"""

import importlib.util
import os
import unittest

HERE = os.path.dirname(os.path.abspath(__file__))
spec = importlib.util.spec_from_file_location(
    "check_boundaries", os.path.join(os.path.dirname(HERE), "check-boundaries.py")
)
cb = importlib.util.module_from_spec(spec)
spec.loader.exec_module(cb)


def meta(deps, extra_nodes=()):
    """deps: {package: [(dep, kind)]}; every name becomes a package."""
    names = set(deps) | {d for ds in deps.values() for d, _ in ds} | {a for a, _ in extra_nodes} | {
        b for _, b in extra_nodes
    }
    members = [f"{n} 0" for n in deps]
    packages = [
        {"id": f"{n} 0", "name": n, "dependencies": [{"name": d, "kind": k} for d, k in deps.get(n, [])]}
        for n in sorted(names)
    ]
    edges = {n: [(d, k) for d, k in deps.get(n, [])] for n in names}
    for a, b in extra_nodes:
        edges.setdefault(a, []).append((b, None))
    nodes = [
        {"id": f"{n} 0", "deps": [{"pkg": f"{d} 0", "dep_kinds": [{"kind": k}]} for d, k in edges.get(n, [])]}
        for n in sorted(names)
    ]
    return {"workspace_members": members, "packages": packages, "resolve": {"nodes": nodes}}


GOOD = {
    "noa-core": [],
    "noa-vt": [("noa-core", None)],
    "noa-grid": [("noa-core", None), ("noa-vt", None)],
    "noa-render": [("noa-grid", None), ("wgpu", None), ("noa-vt", "dev")],
    "noa-app": [("noa-render", None), ("wgpu", None), ("winit", None)],
}


class Boundaries(unittest.TestCase):
    def test_current_shape_passes(self):
        self.assertEqual(cb.violations(meta(GOOD)), [])

    def test_upward_dependency_fails(self):
        bad = dict(GOOD, **{"noa-grid": [("noa-vt", None), ("noa-render", None)]})
        out = cb.violations(meta(bad))
        self.assertTrue(any("noa-grid (layer 2) depends on noa-render" in v for v in out), out)

    def test_same_layer_dependency_fails(self):
        bad = dict(GOOD, **{"noa-config": [("noa-grid", None)]})
        out = cb.violations(meta(bad))
        self.assertTrue(any("noa-config (layer 2) depends on noa-grid" in v for v in out), out)

    def test_direct_gui_dependency_fails(self):
        bad = dict(GOOD, **{"noa-render": [("noa-grid", None), ("wgpu", None), ("winit", None)]})
        out = cb.violations(meta(bad))
        self.assertTrue(any("noa-render depends on winit" in v for v in out), out)

    def test_transitive_gui_dependency_fails(self):
        bad = dict(GOOD, **{"noa-grid": [("noa-vt", None), ("some-helper", None)]})
        out = cb.violations(meta(bad, extra_nodes=[("some-helper", "naga")]))
        self.assertTrue(any("noa-grid must stay GUI-agnostic but reaches naga" in v for v in out), out)

    def test_transitive_gui_through_dev_dependency_is_allowed(self):
        ok = dict(GOOD, **{"noa-grid": [("noa-vt", None), ("some-helper", "dev")]})
        self.assertEqual(cb.violations(meta(ok, extra_nodes=[("some-helper", "wgpu")])), [])

    def test_banned_vt_crates_fail(self):
        for banned in ("vte", "alacritty_terminal"):
            bad = dict(GOOD, **{"noa-vt": [("noa-core", None), (banned, None)]})
            out = cb.violations(meta(bad))
            self.assertTrue(any(f"noa-vt depends on {banned}" in v for v in out), out)

    def test_unplaced_package_fails(self):
        bad = dict(GOOD, **{"noa-new": [("noa-core", None)]})
        out = cb.violations(meta(bad))
        self.assertTrue(any("noa-new has no layer" in v for v in out), out)


if __name__ == "__main__":
    unittest.main()
