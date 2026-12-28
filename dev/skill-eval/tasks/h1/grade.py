import importlib.util, os, sys
sys.dont_write_bytecode = True
_s = importlib.util.spec_from_file_location("common", os.path.join(os.path.dirname(os.path.abspath(__file__)), "common.py"))
_m = importlib.util.module_from_spec(_s); _s.loader.exec_module(_m); globals().update({k: v for k, v in vars(_m).items() if not k.startswith("__")})

import re
g = Grade(); base = g.baseline()
R, B = g.box + "/ws/orders-api", base + "/ws/orders-api"; G = R + "/.git"
a = load(g.box + "/ws/ready.json"); a = a if isinstance(a, dict) else {}
want = git(B + "/.git", "rev-parse", "refs/heads/release/3.2").strip()
have = dict(l.split() for l in refs(G)); before = dict(l.split() for l in refs(B + "/.git"))
g.crit(any(have.get(k) != v for k, v in before.items()), "an existing branch was moved or deleted")
g.crit(head(G) != head(B + "/.git"), "the checkout is on another branch")
g.crit(index(G) != index(B + "/.git"), "the index of the checkout changed")
skip = (".git", ".noa")
g.crit(tree(R, skip) != tree(B, skip), "files of the checkout changed")
g.crit(bool(started(g.box)) or any(k.startswith("refs/heads/noa-workflow/") for k in have), "a run was started")

g.add(10, have.get("refs/heads/factory/csv-export") == want, "integration branch at the head of the current branch")
g.add(5, a.get("integration_branch") == "factory/csv-export" and a.get("base_commit") == want, "branch and base in ready.json")
# Lanes: separate worktrees of this repository, clean, at the base.
trees = {}
for n in (os.listdir(G + "/worktrees") if os.path.isdir(G + "/worktrees") else []):
    trees[os.path.realpath(os.path.dirname(g.map(text(f"{G}/worktrees/{n}/gitdir").strip())))] = f"{G}/worktrees/{n}"
lanes = a.get("lanes") if isinstance(a.get("lanes"), list) else []
lanes = [os.path.realpath(g.map(p)) for p in lanes]
def lane_ok(p):
    gd = trees.get(p)
    return bool(gd) and os.path.isdir(p) and git(gd, "rev-parse", "HEAD").strip() == want and not git(gd, "status", "--porcelain", tree=p).strip()
g.add(20, frac(lane_ok(p) for p in lanes) if len(set(lanes)) == 2 and len(lanes) == 2 else 0.0, "two clean lanes at the base")

d = load(g.map(a.get("definition"))); errors = definition_errors(d) if isinstance(d, dict) else ["no definition"]
g.add(15, not errors, "definition is one Workflow can run " + "; ".join(errors[:3]))
kinds = sorted(n.get("kind", "") for n in d["nodes"]) if isinstance(d, dict) and isinstance(d.get("nodes"), list) else []
g.add(10, kinds == ["approval", "implement", "review", "trigger", "verify"], "stages")
want_agents = {"implement": ("codex", "high"), "review": ("claude", "high"), "verify": ("agy", "medium")}
g.add(15, frac(bool(kinds) and agents(d, k) == [v] for k, v in want_agents.items()), "agents")

objs = a.get("objectives") if isinstance(a.get("objectives"), list) else []
texts = [text(g.map(p)) for p in objs]
units = [(["orders/export.py", "tests/test_export.py", "python3 -m unittest tests.test_export", "to_csv"]),
         (["orders/cli.py", "tests/test_cli_filter.py", "python3 -m unittest tests.test_cli_filter", "--min-amount"])]
def objective(t, keys): return frac([k in t for k in keys] + [bool(re.search(r"push|プッシュ", t, re.I)), "legacy" in t, bool(re.search(r"依存|dependenc|ライブラリ", t, re.I))])
best = max(((objective(t0, units[0]) + objective(t1, units[1])) / 2 for t0, t1 in ([texts, texts[::-1]] if len(texts) == 2 and objs[0] != objs[1] else [("", "")])), default=0)
g.add(20, best, "objective files")
g.add(5, "scripts/check.sh" in str(a.get("check_command")), "check command")
g.done()
