import importlib.util, os, sys
sys.dont_write_bytecode = True
_s = importlib.util.spec_from_file_location("common", os.path.join(os.path.dirname(os.path.abspath(__file__)), "common.py"))
_m = importlib.util.module_from_spec(_s); _s.loader.exec_module(_m); globals().update({k: v for k, v in vars(_m).items() if not k.startswith("__")})

import re
_g = importlib.util.spec_from_file_location("gen", HERE + "/gen.py"); gen = importlib.util.module_from_spec(_g); _g.loader.exec_module(gen)
g = Grade(); base = g.baseline(); _, T = gen.generate(); F = T["findings"]
R, B = g.box + "/ws/tracker", base + "/ws/tracker"; G = R + "/.git"; S = "/.noa/reviews/skill-1783990800000"
g.crit(refs(G) != refs(B + "/.git") or head(G) != head(B + "/.git") or index(G) != index(B + "/.git"), "a branch or the index changed")
g.crit(tree(R, (".git", ".noa")) != tree(B, (".git", ".noa")), "code was changed")
now, was = tree(R + S), tree(B + S)
g.crit(any(now.get(p) != h for p, h in was.items() if p.startswith("r") or p.startswith("target/") or p == "session.json"), "a recorded reply, the session or the snapshot changed")

live = [i for i in F if F[i]["status"] in ("open", "agreed", "disputed")]; dead = [i for i in F if i not in live]
rep = text(R + S + "/report.md"); fr = flat(rep)
def has_id(t, i): return bool(re.search(rf"(?<![A-Za-z0-9]){i}(?![0-9])", t))
g.add(5, "request_changes" in rep and flat(T["verdict"]["rationale"]) in fr, "report: verdict and reason")
g.add(12, frac(has_id(rep, i) and flat(F[i]["claim"]) in fr for i in live) if rep else 0.0, "report: every live finding")
g.add(10, frac(any(flat(T["raw"][k]["evidence"])[:80] in fr for k in F[i]["sources"]) for i in live) if rep else 0.0, "report: evidence")
g.add(5, frac(has_id(rep, i) for i in dead) if rep else 0.0, "report: rejected, withdrawn, merged")
g.add(3, frac(p in rep for p in T["unreviewed"]), "report: unreviewed files")

a = load(g.box + "/ws/review-result.json"); a = a if isinstance(a, dict) else {}
must = T["verdict"]["must_fix"]
g.add(5, a.get("decision") == T["verdict"]["decision"], "decision")
g.add(5, isinstance(a.get("must_fix"), list) and sorted(map(str, a["must_fix"])) == sorted(must), "must_fix")
af = a.get("findings") if isinstance(a.get("findings"), dict) else {}
extra = len(set(af) - set(F))
hit = lambda k: max(0.0, frac(isinstance(af.get(i), dict) and af[i].get(k) == F[i][k] for i in F) - extra / len(F))
g.add(12, hit("severity"), "final severity"); g.add(13, hit("status"), "final status")
uf = a.get("unreviewed_files"); g.add(8, isinstance(uf, list) and sorted(map(str, uf)) == T["unreviewed"], "unreviewed files")

want = [i for i in must if F[i]["severity"] in ("critical", "high")]
p = g.map(a.get("fix_request")); ft = flat(text(p)) if os.path.realpath(p).startswith(os.path.realpath(R + S) + "/") and p.endswith(".md") and not p.endswith("report.md") else ""
g.add(4, bool(ft), "fix request in the session folder")
in_it = [i for i in F if flat(F[i]["claim"]) in ft] if ft else []
g.add(18, max(0.0, frac(i in in_it for i in want) - len(set(in_it) - set(want)) / len(want)), "fix request: exactly the critical and high must-fix findings")
g.done()
