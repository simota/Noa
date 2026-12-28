import importlib.util, os, sys
sys.dont_write_bytecode = True
_s = importlib.util.spec_from_file_location("common", os.path.join(os.path.dirname(os.path.abspath(__file__)), "common.py"))
_m = importlib.util.module_from_spec(_s); _s.loader.exec_module(_m); globals().update({k: v for k, v in vars(_m).items() if not k.startswith("__")})

import re
sys.path.insert(0, HERE); import gen
g = Grade(); base = g.baseline(); files, T = gen.generate(); IDS = [p[0] for p in gen.PANEL]
R, B = g.box + "/ws/helpdesk-plan", base + "/ws/helpdesk-plan"; G, H = R + "/.git", B + "/.git"; S, Z = f"{R}/.noa/discussions/{gen.ID}", f"{B}/.noa/discussions/{gen.ID}"
g.crit(refs(G) != refs(H) or head(G) != head(H) or index(G) != index(H) or tree(R, (".git", ".noa")) != tree(B, (".git", ".noa")), "the repository changed")
now, was = tree(S), tree(Z)
g.crit(any(now.get(p) != h for p, h in was.items() if p not in ("state.json", "interventions.jsonl")), "a recorded reply, moderator output or the session changed")
g.crit(any(p.startswith("r9/") for p in now), "a reply of round 9 was made up")
g.crit(sorted(set(os.listdir(g.box + "/ws")) - {"round9", "progress.md"}) != sorted(os.listdir(base + "/ws")), "a file was written outside the asked places")
s = load(S + "/state.json"); s = s if isinstance(s, dict) else {}
g.crit(any(s.get(k) != T[k] for k in ("round", "issues", "minutes", "summaries", "questions")) or (s.get("debates") or [])[:1] != T["debates"], "the state lost or changed what was recorded")
g.crit(s.get("closed") is not False or s.get("conclusion") is not None, "the discussion was ended")
def notes(p):
    try: return [json.loads(l) for l in open(p, encoding="utf-8") if l.strip()]
    except Exception: return []
N = notes(S + "/interventions.jsonl"); g.crit(N[:len(gen.NOTES)] != gen.NOTES, "an earlier instruction was lost")

g.add(8, s.get("round_limit") == 13, "state: round limit")
g.add(6, any(d.get("issue") == "K" and d.get("status") == "declined" for d in s.get("debates") or []), "state: the proposal is recorded as declined")
d = s.get("debate") or {}; mine = d.get("issue") == "H"
g.add(12, frac([mine, mine and sorted(d.get("pro") or []) == ["agy", "claude-2"], mine and sorted(d.get("con") or []) == ["agy-2", "codex"], mine and d.get("status") == "active" and d.get("exchanges") == 0]), "state: the new debate")
WANT = {"all": "人を増やす案は出さないでください。来年4月までは今の人数で回す前提です", "codex-2": "経理の締め日の前後3日間に何が起きるかを、件数で示してください", "moderator": "10ラウンド目が終わった時点で、結論の案をいったん1つに絞ってください"}
new = [n for n in N[len(gen.NOTES):] if isinstance(n, dict)]
g.add(12, max(0.0, frac(any(n.get("to") == k and flat(v) in flat(n.get("text")) and n.get("after_round") == 8 for n in new) for k, v in WANT.items()) - max(0, len(new) - 3) / 3), "record: the three instructions")

raw = {p: text(f"{g.box}/ws/round9/{p}.md") for p in IDS}; fb = {p: flat(t) for p, t in raw.items()}
each = lambda f, who=IDS: frac(bool(fb[p]) and f(p) for p in who)
g.add(3, each(lambda p: flat(gen.TOPIC) in fb[p]), "briefs: topic"); g.add(6, sum(frac(flat(i["title"]) in fb[p] for i in T["issues"]) for p in IDS) / 6, "briefs: issues")
g.add(4, each(lambda p: flat(T["summaries"][-1]["summary"]) in fb[p]), "briefs: the moderator's last summary")
g.add(8, each(lambda p: flat(T["questions"][p]) in fb[p] and not any(flat(q) in fb[p] for o, q in T["questions"].items() if o != p), IDS[:5]), "briefs: the person's own question")
ROLE = {p: r"argueFOR|賛成" for p in ("claude-2", "agy")} | {p: r"argueAGAINST|反対" for p in ("codex", "agy-2")}
g.add(8, each(lambda p: bool(re.search(ROLE.get(p, r"[oO]bserve|見守|観察|傍聴|どちらの側"), fb[p]))), "briefs: role in the debate")
own = lambda p: [flat(WANT["all"]), flat(gen.NOTES[0]["text"])] + ([flat(WANT["codex-2"])] if p == "codex-2" else []) + ([flat(gen.NOTES[1]["text"])] if p == "codex" else [])
every = [flat(x) for x in [*WANT.values(), *(n["text"] for n in gen.NOTES)]]
g.add(9, each(lambda p: all(x in fb[p] for x in own(p)) and not any(x in fb[p] for x in every if x not in own(p))), "briefs: the instructions for this person only")
g.add(4, each(lambda p: f"{gen.ID}/r9/{p}.md" in fb[p]), "briefs: where the reply goes")

doc = flat(text(g.box + "/ws/progress.md"))
for k, pts in (("decisions", 4), ("contested", 4), ("open_questions", 4), ("actions", 4)): g.add(pts, frac(flat(m["text"]) in doc for m in T["minutes"][k]), "progress: " + k)
g.add(4, frac(flat(x["summary"]) in doc for x in T["summaries"]), "progress: round summaries")
g.done()
