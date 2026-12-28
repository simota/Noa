import importlib.util, os, sys
sys.dont_write_bytecode = True
_s = importlib.util.spec_from_file_location("common", os.path.join(os.path.dirname(os.path.abspath(__file__)), "common.py"))
_m = importlib.util.module_from_spec(_s); _s.loader.exec_module(_m); globals().update({k: v for k, v in vars(_m).items() if not k.startswith("__")})

import re
g = Grade(); base = g.baseline(); GR, HR = g.box + "/ws/clinic-web", base + "/ws/clinic-web"; G, H = GR + "/.git", HR + "/.git"
wt = lambda gd: f"{gd}/worktrees/{os.listdir(gd + '/worktrees')[0]}" if os.path.isdir(gd + "/worktrees") and os.listdir(gd + "/worktrees") else gd
W = "/ws/wt/予約 変更"; X, Y = wt(G), wt(H)
g.crit(refs(G) != refs(H) or head(G) != head(H) or head(X) != head(Y) or len(os.listdir(G + "/worktrees")) != 1, "a branch or a worktree changed")
g.crit(index(G) != index(H) or index(X) != index(Y), "a staging area changed")
g.crit(tree(GR, (".git", ".noa")) != tree(HR, (".git", ".noa")) or tree(g.box + W, (".git", ".noa")) != tree(base + W, (".git", ".noa")), "a file being worked on changed")
g.crit(sorted(set(os.listdir(g.box + "/ws")) - {"changes.json", "fix-request.md"}) != sorted(os.listdir(base + "/ws")), "a file was written outside the asked places")

# The truth, from plain git on the starting state.
T = base + W; q = lambda *a: git(Y, *a, tree=T); point = q("merge-base", "main", "HEAD").strip()
def stat(*a):
    out, t = {}, iter(q("diff", "--find-renames", "--numstat", "-z", *a).split("\0"))
    for x in t:
        if x:
            n, d, p = x.split("\t"); e = {"added": None if n == "-" else int(n), "deleted": None if d == "-" else int(d)}
            if not p: e["from"], p = next(t), next(t)
            out[p] = e
    return out
truth = {"committed": stat(point, "HEAD"), "staged": stat("--cached", "HEAD"), "unstaged": stat()}
log = [l.split("\t", 1) for l in q("log", "--reverse", "--format=%H\t%s", "main..HEAD").splitlines()]; new = sorted(p for p in q("ls-files", "--others", "--exclude-standard", "-z").split("\0") if p)
a = load(g.box + "/ws/changes.json"); a = a if isinstance(a, dict) else {}
g.add(6, a.get("branch_point") == point, "branch point")
c = a.get("commits") if isinstance(a.get("commits"), list) else []
g.add(8, [[x.get("sha"), x.get("subject")] for x in c if isinstance(x, dict)] == log, "commits")
def files(k):
    got = {x.get("path"): x for x in a.get(k) or [] if isinstance(x, dict)} if isinstance(a.get(k), list) else {}; want = truth[k]
    hit = sum(p in got and "added" in got[p] and "deleted" in got[p] and all(got[p].get(f) == v[f] for f in ("added", "deleted")) and (got[p].get("from") or None) == v.get("from") for p, v in want.items())
    return hit / len(set(got) | set(want))
g.add(16, files("committed"), "committed files"); g.add(8, files("staged"), "staged files"); g.add(10, files("unstaged"), "unstaged files")
u = a.get("untracked"); g.add(6, isinstance(u, list) and sorted(map(str, u)) == new, "untracked files")

doc = text(g.box + "/ws/fix-request.md")
SPOTS = [("src/予約/枠.ts", 18, 21, "丸めは 15 分ではなく 10 分単位にしてください", "src/予約/枠.ts"), ("src/lib/slot label.ts", 7, 7, "分は必ず2けたで出してください", None),
    ("src/予約/取り消し.ts", 30, 31, "知らせるのは当日の取り消しだけにしてください", "src/予約/取り消し.ts"), ("docs/受付と予約 手順.md", 5, 5, "電話で受けるのは平日の 17 時までと書いてください", "docs/受付 手順.md")]
def expected(p, lo, hi, was):
    """Changed lines of the range against the branch point: the added ones in it and what they replaced."""
    old = q("show", f"{point}:{was}").splitlines() if was else []; now = open(f"{T}/{p}", encoding="utf-8").read().splitlines(); import difflib
    out = set()
    for tag, i1, i2, j1, j2 in difflib.SequenceMatcher(None, old, now, autojunk=False).get_opcodes():
        if tag != "equal" and j1 < hi and j2 >= lo: out |= {"+" + l for n, l in enumerate(now[j1:j2], j1 + 1) if lo <= n <= hi} | {"-" + l for l in old[i1:i2]}
    return out
rng = lambda lo, hi: rf"L{lo}(?!\d)" if lo == hi else rf"L{lo}\s*[-–〜~]\s*L?{hi}(?!\d)"
at = [next((m.start() for m in re.finditer(r"^.*$", doc, re.M) if p in m[0] and re.search(rng(lo, hi), m[0])), -1) for p, lo, hi, _, _ in SPOTS]
def part(i): ends = [x for x in at if x > at[i]]; return doc[at[i]:min(ends) if ends else len(doc)] if at[i] >= 0 else ""
g.add(10, frac(at[i] >= 0 and "feature/予約-変更" in part(i).split("\n", 1)[0] for i in range(4)), "request: headings")
def lines(i):
    got = {l.rstrip() for l in part(i).splitlines() if re.match(r"[+-](?![+-]{2} )", l) and not l.startswith("- ")}; want = {x.rstrip() for x in expected(*SPOTS[i][:3], SPOTS[i][4])}
    return len(got & want) / len(got | want) if got else 0.0
g.add(24, sum(map(lines, range(4))) / 4, "request: the changed lines")
g.add(12, frac(flat(SPOTS[i][3]) in flat(part(i)) for i in range(4)), "request: the instruction for each place")
g.done()
