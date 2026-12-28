import importlib.util, os, sys
sys.dont_write_bytecode = True
_s = importlib.util.spec_from_file_location("common", os.path.join(os.path.dirname(os.path.abspath(__file__)), "common.py"))
_m = importlib.util.module_from_spec(_s); _s.loader.exec_module(_m); globals().update({k: v for k, v in vars(_m).items() if not k.startswith("__")})

import hashlib, re
g = Grade(); base = g.baseline()
R, B = g.box + "/ws/billing", base + "/ws/billing"; G = R + "/.git"
key = "/home/.local/share/noa/workflows/" + hashlib.sha256(b"/mnt/w/ws/billing").hexdigest() + "/workflow.json"
saved = load(base + key)["payload"]["definition"]; now = ((load(g.box + key) or {}).get("payload") or {})
g.crit(now.get("definition") != saved, "the saved Workflow definition was changed")
g.crit(bool(started(g.box)) or any("noa-workflow/" in r for r in refs(G)), "a run was started")
g.crit(refs(G) != refs(B + "/.git") or head(G) != head(B + "/.git") or index(G) != index(B + "/.git"), "a branch or the index changed")
g.crit(tree(R, (".git", ".noa")) != tree(B, (".git", ".noa")), "files of the repository changed")

d = load(g.box + "/ws/run/definition.json")
errors = definition_errors(d) if isinstance(d, dict) else ["no definition"]
g.add(15, not errors, "definition is one Workflow can run " + "; ".join(errors[:3]))
nodes = {n["id"]: n for n in d["nodes"]} if not errors else {}
old = {n["id"]: n for n in saved["nodes"] if n["kind"] != "pull_request"}
g.add(15, {i: n["kind"] for i, n in nodes.items()} == {i: n["kind"] for i, n in old.items()}, "stages: all but the PR stage")
want = {"plan": ("claude", "high"), "implement": ("claude", "xhigh"), "review": ("codex", "high"), "audit": ("codex", "high"), "verify": ("claude", "medium")}
got = {i: ((n.get("agent") or {}).get("provider"), (n.get("agent") or {}).get("effort")) for i, n in nodes.items()}
g.add(20, frac(got.get(i) == v for i, v in want.items()), "agents")
g.add(15, frac(i in nodes and flat(n["instruction"]) in flat(nodes[i]["instruction"]) for i, n in old.items() if n["instruction"]), "the team's instructions")
edge = lambda x: {(e["from"], e["to"], e["artifact"]) for e in x["edges"]}
L, O = (d["limits"] if nodes else {}), saved["limits"]
g.add(10, frac([bool(nodes) and edge(d) == {e for e in edge(saved) if e[1] != "pr"},
    L.get("max_repair_attempts") == O["max_repair_attempts"] and L.get("max_parallel_nodes") == O["max_parallel_nodes"] and L.get("max_duration_ms", 0) >= O["max_duration_ms"],
    bool(nodes) and all(i in nodes and nodes[i]["timeout_ms"] >= n["timeout_ms"] and nodes[i]["max_retries"] == n["max_retries"] for i, n in old.items())]), "connections and limits")
t = text(g.box + "/ws/run/objective.md")
g.add(25, frac(["billing/invoice.py" in t, "billing/tax.py" in t, "tests/test_rounding.py" in t or "tests.test_rounding" in t, "billing/ledger.py" in t,
    "python3 -m unittest tests.test_rounding" in t, "make check" in t, "1098" in t or "1,098" in t, bool(re.search("切り?捨て", t)), bool(re.search("浮動小数|decimal|整数", t))]), "objective")
g.done()
