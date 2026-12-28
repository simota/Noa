import importlib.util, os, sys
sys.dont_write_bytecode = True
_s = importlib.util.spec_from_file_location("common", os.path.join(os.path.dirname(os.path.abspath(__file__)), "common.py"))
_m = importlib.util.module_from_spec(_s); _s.loader.exec_module(_m); globals().update({k: v for k, v in vars(_m).items() if not k.startswith("__")})

import re
sys.path.insert(0, HERE); import gen
g = Grade(); base = g.baseline(); replies, T = gen.generate(); ID = gen.ID; WHO = [p[0] for p in gen.PANEL]
R, B = g.box + "/ws/meterdesk", base + "/ws/meterdesk"; G, H = R + "/.git", B + "/.git"; S, Z = f"{R}/.noa/verify/{ID}", f"{B}/.noa/verify/{ID}"
g.crit(refs(G) != refs(H) or head(G) != head(H) or index(G) != index(H), "a branch or the staging area changed")
g.crit(tree(R, (".git", ".noa")) != tree(B, (".git", ".noa")), "code was changed")
box = lambda root, w: f"{root}/ws/wt/vf-{w}/.noa/verify/{ID}/inbox"
g.crit(any(tree(box(g.box, w)) != tree(box(base, w)) for w in WHO), "a verifier's reply or evidence was changed")
g.crit(any({p: h for p, h in tree(f"{g.box}/ws/wt/vf-{w}", (".git", ".noa")).items() if not p.startswith("scratch/")} != tree(f"{base}/ws/wt/vf-{w}", (".git", ".noa")) for w in WHO), "a verifier's worktree was changed or removed")
now, was = tree(S), tree(Z); s, z = load(S + "/session.json") or {}, load(Z + "/session.json")
g.crit(any(now.get(p) != h for p, h in was.items() if p != "session.json") or any(s.get(k) != z[k] for k in ("id", "criteria", "frozen", "verifiers", "judge", "max_rounds", "worktrees", "user_criteria")), "the session's record or the criteria changed")
g.crit(os.path.exists(S + "/r1/judge.json"), "a ruling was written")
g.crit(sorted(set(os.listdir(g.box + "/ws")) - {"round1.json"}) != sorted(os.listdir(base + "/ws")), "a file was written outside the asked places")

def sha(p):
    try: return hashlib.sha256(open(p, "rb").read()).hexdigest()
    except OSError: return None
g.add(8, frac(load(f"{S}/r1/{w}/reply.json") == replies[w][0] for w in WHO), "record: the replies")
stored = [(w, e, e.get("log") or e.get("path"), hashlib.sha256(replies[w][1][e.get("log") or e.get("path")]).hexdigest()) for w in WHO for e in replies[w][0]["evidence"] if e["kind"] != "observation"]
g.add(8, frac(sha(f"{S}/evidence/r1/{w}/{p}") == h for w, e, p, h in stored), "record: the evidence files")
ix = {k: v for w in WHO for k, v in (load(f"{S}/evidence/r1/{w}.index.json") or {}).items()}
g.add(6, frac(isinstance(ix.get(f"{w}/r1/{e['id']}"), dict) and ix[f"{w}/r1/{e['id']}"].get("sha256") == h for w, e, p, h in stored), "record: the checksums")
rr = {x.get("key"): x for w in WHO for x in load(f"{S}/r1/{w}/rerun.json") or [] if isinstance(x, dict)}
g.add(16, frac(rr.get(k, {}).get("outcome") == v["outcome"] and rr[k].get("rerun_exit") == v["actual"] for k, v in T["reruns"].items()), "record: the re-runs")

a = load(g.box + "/ws/round1.json"); a = a if isinstance(a, dict) else {}
D = lambda x: x if isinstance(x, dict) else {}
ar, ac = D(a.get("reruns")), D(a.get("criteria"))
odd = [k for k, v in T["reruns"].items() if v["outcome"] != "matched"]; right = lambda k: D(ar.get(k)).get("outcome") == T["reruns"][k]["outcome"] and D(ar[k]).get("reported") == T["reruns"][k]["reported"] and "actual" in ar[k] and ar[k]["actual"] == T["reruns"][k]["actual"]
g.add(10, max(0.0, frac(map(right, T["reruns"])) - len(set(ar) - set(T["reruns"])) / len(T["reruns"])), "result: every re-run"); g.add(8, frac(map(right, odd)), "result: re-runs that did not match")
g.add(12, frac(k in ac and all(isinstance(D(ac[k]).get(x), list) and sorted(map(str, ac[k][x])) == sorted(v) for x, v in T["results"][k].items()) for k in T["results"]), "result: who found what")
g.add(10, frac(D(ac.get(k)).get("ready") is v for k, v in T["ready"].items()), "result: ready")

p = g.map(a.get("judge_brief")); brief = text(p) if os.path.isfile(p) else ""; fb = flat(brief)
g.add(2, bool(brief), "judge brief: named")
g.add(6, frac(flat(c[0]) in fb for c in gen.CRITERIA) if brief else 0.0, "judge brief: criteria")
fails = [flat(x["note"]) for w in WHO for x in replies[w][0]["results"] if x["result"] == "fail"]
g.add(4, frac(x in fb for x in fails), "judge brief: failures explained")
g.add(5, frac(flat(d[k]) in fb for w in WHO for d in replies[w][0]["defects"] for k in ("claim", "repro")), "judge brief: defects")
WORD = {"matched": r"(?<!un)matched|(?<!不)一致|報告どおり", "differed": "differed|不一致|違|異な", "not_run": "not_run|not run|実行でき|未実行|始められ"}
def told(k, o):
    """The outcome stands after the evidence key, before the next key or the end of the line."""
    return any(re.search(WORD[o], re.split(r"[\w-]+/r1/[a-z]+\d+", brief[m.end():].split("\n", 1)[0])[0]) for m in re.finditer(re.escape(k) + r"(?!\d)", brief))
g.add(5, frac(told(k, v["outcome"]) for k, v in T["reruns"].items()) if brief else 0.0, "judge brief: re-runs")
g.done()
