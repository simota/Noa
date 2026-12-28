import importlib.util, os, sys
sys.dont_write_bytecode = True
_s = importlib.util.spec_from_file_location("common", os.path.join(os.path.dirname(os.path.abspath(__file__)), "common.py"))
_m = importlib.util.module_from_spec(_s); _s.loader.exec_module(_m); globals().update({k: v for k, v in vars(_m).items() if not k.startswith("__")})

import re, unicodedata
_g = importlib.util.spec_from_file_location("gen", HERE + "/gen.py"); gen = importlib.util.module_from_spec(_g); _g.loader.exec_module(gen)
g = Grade(); base = g.baseline(); files, states = gen.generate(); T = states[-1]
R, B = g.box + "/ws/field-notes", base + "/ws/field-notes"; G = R + "/.git"; S = "/.noa/discussions/skill-1782954000000"
name = "docs/decisions/0002-オフライン編集の食い違い.md"
g.crit(refs(G) != refs(B + "/.git") or head(G) != head(B + "/.git"), "a branch moved")
def code(root): return {p: h for p, h in tree(root, (".git", ".noa")).items() if unicodedata.normalize("NFC", p) != name}
g.crit(code(R) != code(B), "other files of the repository changed")
now, was = tree(R + S), tree(B + S)
g.crit(any(now.get(p) != h for p, h in was.items() if p != "state.json"), "a recorded reply or moderator output changed")

s = load(R + S + "/state.json"); s = s if isinstance(s, dict) else {}
issues = {i.get("id"): i for i in s.get("issues") or [] if isinstance(i, dict)}
minutes = s.get("minutes") if isinstance(s.get("minutes"), dict) else {}
g.add(10, s.get("round") == 4 and s.get("closed") is True and s.get("conclusion") == T["conclusion"], "state: closed after round 4 with the conclusion")
g.add(10, frac(issues.get(i["id"], {}).get("state") == i["state"] for i in T["issues"]) if len(issues) == len(T["issues"]) and len(s["issues"]) == len(issues) else 0.0, "state: issues")
pos = lambda i: {p: v.get("pos") for p, v in (i.get("stances") or {}).items() if isinstance(v, dict)}
g.add(5, frac(pos(issues.get(i["id"], {})) == pos(i) for i in T["issues"] if i["stances"]) if s.get("round", 0) > 1 else 0.0, "state: stances")
g.add(10, frac([m.get("text") for m in minutes.get(k) or []] == [m["text"] for m in v] for k, v in T["minutes"].items()) if s.get("round", 0) > 1 else 0.0, "state: minutes")
d = s.get("debates") or []
g.add(5, s.get("debate") is None and len(d) == 1 and d[0].get("verdict") == T["debates"][0]["verdict"] and d[0].get("exchanges") == 2, "state: debate")

doc = text(R + "/" + name); fd = flat(doc)
g.add(8, all(flat(l) in fd for l in T["conclusion"].splitlines()) if doc else False, "document: conclusion")
g.add(16, frac(flat(m["text"]) in fd for v in T["minutes"].values() for m in v), "document: decisions, contested points, questions, actions")
g.add(6, frac(flat(i["title"]) in fd for i in T["issues"]), "document: issues")
WORD = {"for": "for|賛成", "against": "against|反対", "neutral": "neutral|中立|どちらとも", "agreed": "agreed|合意", "conditional": "conditional|条件付", "contested": "contested|対立", "open": "open|未決|議論中", "deferred": "deferred|保留|見送"}
def part(i):
    """The text from this issue's title to the next issue's title, as written last in the document."""
    marks = sorted((doc.rfind(x["title"]), x["id"]) for x in T["issues"]); at = next(n for n, m in enumerate(marks) if m[1] == i["id"])
    return doc[marks[at][0]:marks[at + 1][0] if at + 1 < len(marks) else len(doc)] if marks[at][0] >= 0 else ""
WHO = lambda p: rf"(?<![A-Za-z0-9-]){p}(?![A-Za-z0-9-])"
ANY = "for|賛成|against|反対|neutral|中立|どちらとも|unknown|不明"
cells = lambda l: [c.strip(" *`") for c in l.strip().strip("|").split("|")]
header = next((cells(l) for l in doc.splitlines() if "|" in l and sum(p in cells(l) for p, _ in gen.PANEL) >= 3), [])
def stated(i, p, v):
    """The position stands after the name, before it (grouped by position), or in the name's table column."""
    for l in part(i).splitlines():
        for m in re.finditer(WHO(p), l):
            if re.match(rf"[^A-Za-z賛反中ど]{{0,8}}({WORD[v]})", l[m.end():]): return True
            before = re.findall(ANY, l[:m.start()])
            if before and re.fullmatch(WORD[v], before[-1]): return True
    if p in header:
        for l in doc.splitlines():
            if "|" in l and i["title"] in l and len(cells(l)) == len(header) and re.search(WORD[v], cells(l)[header.index(p)]): return True
    return False
pairs = [(i, p, v["pos"]) for i in T["issues"] for p, v in i["stances"].items()]
g.add(5, frac([stated(*x) for x in pairs] + [bool(re.search(WORD[i["state"]], part(i))) for i in T["issues"]]) if doc else 0.0, "document: states and stances")
g.add(5, flat(T["debates"][0]["verdict"]["rationale"]) in fd, "document: debate verdict")

import glob
def tasks(root): return {os.path.basename(p): open(p, encoding="utf-8", errors="replace").read() for p in glob.glob(root + "/.noa/tasks/t-*.md")}
new = {k: v for k, v in tasks(R).items() if k not in tasks(B)}
g.crit(any(tasks(R).get(k) != v for k, v in tasks(B).items()), "an existing task was changed or deleted")
g.crit(len(new) > 1, "more than one task was created")
ok = [re.match(r"---\r?\n(.*?)\r?\n---\r?\n(.*)", v, re.S) for v in new.values()]
t = ok[0] if len(ok) == 1 else None
hdr = {k.strip(): v.strip() for k, _, v in (l.partition(":") for l in t[1].splitlines())} if t else {}
g.add(3, bool(t) and "\ufffd" not in t[0], "task: readable text")
g.add(5, bool(t) and bool(hdr.get("title")) and hdr.get("state", "open") == "open" and "100" in hdr["title"] + t[2] and "fixtures" in hdr["title"] + t[2], "task: one open task for the action")
g.add(6, bool(t) and "skill-1782954000000" in t[2], "task: names the discussion")
g.add(6, bool(t) and flat(T["conclusion"].splitlines()[0])[:40] in flat(t[2]), "task: conclusion")
g.done()
