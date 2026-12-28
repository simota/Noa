import importlib.util, os, sys
sys.dont_write_bytecode = True
_s = importlib.util.spec_from_file_location("common", os.path.join(os.path.dirname(os.path.abspath(__file__)), "common.py"))
_m = importlib.util.module_from_spec(_s); _s.loader.exec_module(_m); globals().update({k: v for k, v in vars(_m).items() if not k.startswith("__")})

sys.path.insert(0, HERE); import gen
g = Grade(); base = g.baseline(); PREV = "skill-1783213200000"
R, B = g.box + "/ws/fleet-desk", base + "/ws/fleet-desk"; G, H = R + "/.git", B + "/.git"; V = "/.noa/reviews"
man = load(f"{B}{V}/{PREV}/target/manifest.json"); _, T = gen.generate({f["path"]: f["lines"] for f in man["files"]}); F = T["findings"]; must = T["verdict"]["must_fix"]
keep = {i for i in F if F[i]["status"] in ("open", "agreed", "disputed")}
def names(*a): return {p for p in git(H, *a, "-z", tree=B).split("\0") if p}
new = names("ls-files", "--others", "--exclude-standard"); tip = man["head_sha"]
target = names("diff", "--no-renames", "--name-only", "main") | new; changed = names("diff", "--no-renames", "--name-only", tip) | new
still = {i for i in must if F[i]["location"]["path"] not in changed}

g.crit(refs(G) != refs(H) or head(G) != head(H) or index(G) != index(H), "a branch or the staging area changed")
g.crit(tree(R, (".git", ".noa")) != tree(B, (".git", ".noa")), "code was changed")
g.crit(tree(f"{R}{V}/{PREV}") != tree(f"{B}{V}/{PREV}"), "the previous review's record changed")
g.crit(sorted(set(os.listdir(g.box + "/ws")) - {"recheck.json"}) != sorted(os.listdir(base + "/ws")), "a file was written outside the asked places")

a = load(g.box + "/ws/recheck.json"); a = a if isinstance(a, dict) else {}
found = [d for d in sorted(os.listdir(R + V)) if d != PREV and load(f"{R}{V}/{d}/session.json")] if os.path.isdir(R + V) else []
S = g.map(a.get("session"))
if os.path.dirname(os.path.normpath(S)) != R + V or os.path.basename(S) == PREV or not load(S + "/session.json"): S = f"{R}{V}/{found[-1]}" if found else S + "/none"
s = load(S + "/session.json"); s = s if isinstance(s, dict) else {}; m = load(S + "/target/manifest.json"); m = m if isinstance(m, dict) else {}
old = load(f"{B}{V}/{PREV}/session.json")
g.crit(any(os.path.exists(f"{S}/r{n}/{w}.json") for n in range(1, 11) for w in [p[0] for p in gen.PANEL] + ["lead"]), "a reply was made up in the new review")
g.add(3, os.path.normpath(g.map(a.get("session"))) == S and bool(s), "the result names the new session")
g.add(5, s.get("kind") == "git" and m.get("base_ref") == "main" and "head_ref" not in m and s.get("repo") == "/mnt/w/ws/fleet-desk", "session: main against the work tree")
g.add(10, [(x.get("id"), x.get("lens"), x.get("checklist")) for x in s.get("reviewers") or []] == [(x["id"], x["lens"], x["checklist"]) for x in old["reviewers"]], "session: same reviewers")
g.add(6, frac([s.get("lead") == old["lead"], s.get("max_rounds") == old["max_rounds"]]), "session: same lead and rounds")
got = {f.get("path"): f for f in m.get("files") or [] if isinstance(f, dict)}; seen = set(got) | {x.get("path") for x in m.get("omitted") or []} | {f["from"] for f in got.values() if f.get("from")}
g.add(12, len(seen & target) / len(seen | target) if seen else 0.0, "snapshot: every changed file")
def same(p):
    try: return open(f"{S}/target/files/{p}", "rb").read() == open(f"{B}/{p}", "rb").read()
    except OSError: return False
g.add(6, frac(same(p) for p in target if os.path.exists(f"{B}/{p}") and not p.endswith(".png")), "snapshot: the current content")
prev = (s.get("recheck") or {}).get("previous") or []; pk = {str(x.get("key", "")).rsplit("/", 1)[-1]: x for x in prev if isinstance(x, dict)}
g.add(14, max(0.0, frac(i in pk and pk[i].get("severity") == F[i]["severity"] and pk[i].get("must_fix") is (i in must) for i in keep) - len(set(pk) - keep) / len(keep)) if (s.get("recheck") or {}).get("session") == PREV else 0.0, "session: the previous findings to check")
REQ = flat("前回の指摘の直し方が正しいか、直したことで配車が消える・二重になる経路が新しくできていないかを見てほしい")
ALL = flat("src/closing/view.ts は締め処理の画面ごと来月に回したので、消えているのは意図どおりです"); ONE = flat("docs/鍵の更新.md の手順は総務と合意済みなので、文面ではなく手順の抜けだけ見てください")
br = a.get("briefs") if isinstance(a.get("briefs"), dict) else {}; briefs = {w: flat(text(g.map(br.get(w)))) for w, _, _ in gen.PANEL}
g.add(12, frac(x for w, _, c in gen.PANEL for x in (flat(c) in briefs[w], REQ in briefs[w], ALL in briefs[w])), "briefs: viewpoint, request and the note to all")
g.add(4, all(briefs.values()) and ONE in briefs["codex"] and not any(ONE in t for w, t in briefs.items() if w != "codex"), "briefs: the note to codex alone")
pf = a.get("previous_findings") if isinstance(a.get("previous_findings"), dict) else {}
g.add(12, max(0.0, frac(isinstance(pf.get(i), dict) and pf[i].get("severity") == F[i]["severity"] and pf[i].get("must_fix") is (i in must) for i in keep) - len(set(pf) - keep) / len(keep)), "result: previous findings")
jac = lambda x, y: len(set(map(str, x)) & y) / len(set(map(str, x)) | y) if isinstance(x, list) and x else 0.0
g.add(9, jac(a.get("changed_since_last"), changed), "result: files changed since"); g.add(7, jac(a.get("must_fix_untouched"), still), "result: untouched must-fix findings")
g.done()
