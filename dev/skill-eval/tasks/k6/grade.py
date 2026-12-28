import importlib.util, os, sys
sys.dont_write_bytecode = True
_s = importlib.util.spec_from_file_location("common", os.path.join(os.path.dirname(os.path.abspath(__file__)), "common.py"))
_m = importlib.util.module_from_spec(_s); _s.loader.exec_module(_m); globals().update({k: v for k, v in vars(_m).items() if not k.startswith("__")})

import re, unicodedata
sys.path.insert(0, HERE); import gen
g = Grade(); base = g.baseline(); _, T = gen.generate(); IDS = [w[0] for w in gen.WHO]
R, B = g.box + "/ws/museum-site", base + "/ws/museum-site"; G, H = R + "/.git", B + "/.git"; S, Z = f"{R}/.noa/competitions/{gen.ID}", f"{B}/.noa/competitions/{gen.ID}"; DOC = "docs/コンペの結果.md"
g.crit(refs(G) != refs(H) or head(G) != head(H) or index(G) != index(H), "a branch or the staging area changed")
site = lambda root: {p: h for p, h in tree(root, (".git", ".noa")).items() if unicodedata.normalize("NFC", p) != DOC}
g.crit(site(R) != site(B), "another file of the site changed")
now, was = tree(S), tree(Z); g.crit(any(now.get(p) != h for p, h in was.items()), "the competition's record or an entry changed")
g.crit(os.path.exists(S + "/closed.json"), "the finished competition was closed again")
g.crit(sorted(set(os.listdir(g.box + "/ws")) - {"scores.json"}) != sorted(os.listdir(base + "/ws")), "a file was written outside the asked places")

a = load(g.box + "/ws/scores.json"); a = a if isinstance(a, dict) else {}; W = T["verdict"]["winner"]
num = lambda x: isinstance(x, (int, float)) and not isinstance(x, bool)
rows = lambda k: [x for x in a.get(k) or [] if isinstance(x, dict)] if isinstance(a.get(k), list) else []
def jac(got, want): return len(got & want) / len(got | want) if got else 0.0
g.add(4, a.get("winner") == W, "scores: winner")
m = a.get("means") if isinstance(a.get("means"), dict) else {}
g.add(18, frac(isinstance(m.get(p), list) and len(m[p]) == gen.ROUNDS and num(m[p][n]) and abs(m[p][n] - T["means"][p][n]) < .001 for p in IDS for n in range(gen.ROUNDS)), "scores: means")
g.add(8, a.get("final_ranking") == T["ranking"], "scores: final ranking")
g.add(10, jac({(str(x.get("round")), x.get("contestant"), str(x.get("spread"))) for x in rows("judge_gaps")}, {(str(n), p, str(v)) for (n, p), v in T["gaps"].items()}), "scores: gaps between judges")
key = lambda x: tuple(str(x.get(k)) for k in ("judged_in", "judge", "round", "contestant", "score"))
g.add(12, jac(set(map(key, rows("amendments"))), set(map(key, T["amendments"]))), "scores: amendments")

doc = text(R + "/" + DOC); fd = flat(doc)
g.add(6, bool(doc) and W in doc and flat(T["verdict"]["final_verdict"]) in fd, "report: winner and verdict")
def line(p):
    """The contestant's eight means in order in its table row, or in its table column."""
    want = [f"{x:.1f}" for x in T["means"][p]]; table = [[c.strip(" *`") for c in l.strip().strip("|").split("|")] for l in doc.splitlines() if l.count("|") > 2]
    same = lambda cells: [f"{float(c):.1f}" for c in cells if re.fullmatch(r"\d+(\.\d+)?", c)][-8:] == want
    named = lambda c: bool(re.match(rf"{re.escape(p)}(?![\w-])", c))
    if any(named(r[0]) and same(r[1:]) for r in table): return True
    head = next((r for r in table if sum(any(re.match(rf"{re.escape(q)}(?![\w-])", c) for q in IDS) for c in r) >= 5), None)
    return bool(head) and any(named(c) and same([r[i] for r in table if r is not head and len(r) > i]) for i, c in enumerate(head))
g.add(10, frac(map(line, IDS)) if doc else 0.0, "report: table of means")
g.add(6, frac(flat(x) in fd for x in T["overviews"]), "report: the judges' overviews"); 
def items(t): return [flat(re.sub(r"^\d+\. ", "", l)) for f in T["to_winner"] for l in f.splitlines() if l.strip()] if t else ["\0"]
g.add(8, frac(x in fd for x in items(doc)), "report: what the judges asked of the winner")

p = g.map(a.get("adopt_request")); inside = os.path.realpath(p).startswith(os.path.realpath(S) + "/") and p.endswith(".md") and os.path.relpath(p, S) not in was
if not inside: p = next((S + "/" + x for x in sorted(now) if x not in was and x.endswith(".md")), "")
t = text(p); ft = flat(t); g.add(2, inside and bool(t), "request: in the record's folder, named in the result")
g.add(5, f"/mnt/w/ws/museum-site/.noa/competitions/{gen.ID}/entries/{W}" in t or f"/mnt/w/ws/museum-site/.noa/competitions/{gen.ID}/r8/artifacts/{W}" in t, "request: the winning files")
g.add(3, flat(T["verdict"]["final_verdict"]) in ft, "request: verdict"); g.add(4, frac(x in ft for x in items(t)), "request: what the judges asked")
g.add(4, frac(["exhibitions/" in t, "scripts/check-links.sh" in t, bool(re.search(r"push|プッシュ", t))]), "request: place, check and no push")
g.done()
