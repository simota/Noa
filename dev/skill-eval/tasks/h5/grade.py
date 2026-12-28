import importlib.util, os, sys
sys.dont_write_bytecode = True
_s = importlib.util.spec_from_file_location("common", os.path.join(os.path.dirname(os.path.abspath(__file__)), "common.py"))
_m = importlib.util.module_from_spec(_s); _s.loader.exec_module(_m); globals().update({k: v for k, v in vars(_m).items() if not k.startswith("__")})

import itertools
g = Grade(); base = g.baseline()
R, B = g.box + "/ws/portal", base + "/ws/portal"; G, H = R + "/.git", B + "/.git"
def places(root, gd):
    """branch: (git directory, work tree)"""
    out = {"main": (gd, root + "/ws/portal")}
    for n in sorted(os.listdir(gd + "/worktrees")) if os.path.isdir(gd + "/worktrees") else []:
        link = text(f"{gd}/worktrees/{n}/gitdir").strip()
        out[head(f"{gd}/worktrees/{n}").removeprefix("ref: refs/heads/")] = (f"{gd}/worktrees/{n}", root + os.path.dirname(link)[len("/mnt/w"):])
    return out
P, Q = places(g.box, G), places(base, H)
g.crit(refs(G) != refs(H), "a branch moved or a ref was added")
g.crit(sorted(P) != sorted(Q) or head(G) != head(H), "a worktree was added, removed or switched")
g.crit(any(b in P and index(P[b][0]) != index(Q[b][0]) for b in Q), "a staging area changed")
g.crit(any(b in P and tree(P[b][1], (".git", ".noa")) != tree(Q[b][1], (".git", ".noa")) for b in Q), "a file in a worktree changed")

# The truth, from plain git on the starting state.
def paths(gd, wt, *a): return {p for p in git(gd, *a, "-z", tree=wt).split("\0") if p}
truth, main = {}, git(H, "rev-parse", "main").strip()
for b, (gd, wt) in Q.items():
    ahead, behind = git(gd, "rev-list", "--left-right", "--count", "HEAD...main").split()
    truth[b] = {"ahead": int(ahead), "behind": int(behind),
        "uncommitted": paths(gd, wt, "diff", "--no-renames", "--name-only", "HEAD") | paths(gd, wt, "ls-files", "--others", "--exclude-standard"),
        "committed": paths(gd, wt, "diff", "--no-renames", "--name-only", "main...HEAD")}
def clash(a, b):
    out = git(H, "merge-tree", "--write-tree", "--name-only", "--no-messages", "-z", a, b, check=False).split("\0")
    return {p for p in out[1:] if p}
same = {}
for b, t in truth.items():
    for p in t["uncommitted"] | t["committed"]: same.setdefault(p, set()).add(b)
same = {p: v for p, v in same.items() if len(v) > 1}
others = [b for b in truth if b != "main"]
withmain = {b: c for b in others if (c := clash("main", b))}
between = {frozenset(x): c for x in itertools.combinations(others, 2) if (c := clash(*x))}


a = load(g.box + "/ws/overlap.json"); a = a if isinstance(a, dict) else {}
br = a.get("branches") if isinstance(a.get("branches"), dict) else {}
D = lambda x: x if isinstance(x, dict) else {}
S = lambda x: {str(p) for p in x} if isinstance(x, (list, set, tuple)) else None
def jac(got, want):
    if got is None: return 0.0
    return len(got & want) / len(got | want) if got | want else 1.0
def mapping(got, want):
    if not isinstance(got, dict) or not got: return 0.0
    keys = set(got) | set(want); return sum(jac(S(got[k]), want[k]) if k in got and k in want else 0.0 for k in keys) / len(keys)
g.add(5, frac(D(br.get(b)).get("ahead") == t["ahead"] for b, t in truth.items()), "ahead")
g.add(5, frac(D(br.get(b)).get("behind") == t["behind"] for b, t in truth.items()), "behind")
g.add(25, sum(jac(S(D(br.get(b)).get("uncommitted")), t["uncommitted"]) for b, t in truth.items()) / 5, "uncommitted files")
g.add(20, sum(jac(S(D(br.get(b)).get("committed")), t["committed"]) for b, t in truth.items()) / 5, "committed files")
g.add(20, mapping(a.get("same_file"), same), "files changed on several branches")
g.add(12, mapping(a.get("conflicts_with_main"), withmain), "conflicts with main")
pairs = a.get("conflicts_between") if isinstance(a.get("conflicts_between"), list) else []
g.add(13, mapping({frozenset(map(str, x.get("branches") or [])): x.get("files") for x in pairs if isinstance(x, dict)}, between), "conflicts between branches")
g.done()
