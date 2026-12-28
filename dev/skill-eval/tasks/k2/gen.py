"""The previous review: replies of three rounds of a five-reviewer panel, and the state they fold to."""
import os, random, sys
sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from jp import prose, sentence
CUSTOM = "配車係と運転手が実際に使う言葉と順番に合っているか。電話を受けながら片手で操作する場面、夜勤の引き継ぎ、紙の配車表との併用を想定して、迷う表示や取り返しのつかない操作を挙げる。"
PANEL = [("claude", "correctness", "Logic errors, edge cases, error handling, concurrency, data loss, contract violations, regressions."),
         ("codex", "security", "Validation at system boundaries, injection, authn/authz, secrets, path traversal, unsafe deserialization, privilege, dependency risk."),
         ("agy", "performance", "Complexity, allocations and copies on hot paths, blocking I/O, unbounded growth, caching, startup cost."),
         ("claude-2", "tests", "Changed behaviour without tests, weak assertions, flakiness, untested error paths."), ("codex-2", "custom", CUSTOM)]
NOUNS = ["配車表", "車両の空き", "運転手の拘束時間", "割り当ての取り消し", "緊急便", "荷主への通知", "点呼の記録", "引き継ぎメモ", "地図の座標", "便の並び順", "休憩の開始", "車検の期限", "協力会社の車", "再計算の予約", "表示用の控え", "夜勤の締め"]
SEV = ["critical", "high", "medium", "low", "info"]
def generate(lines):
    """lines: {captured path: line count}. Returns the reply files and {"findings", "verdict"}."""
    r = random.Random(20260706); paths = sorted(p for p, n in lines.items() if n > 3)
    def loc():
        p = r.choice(paths); a = r.randint(1, lines[p] - 2); return {"path": p, "line": a, "end_line": r.randint(a, min(lines[p], a + 9))}
    def raw(i, lens):
        l = loc(); a, b = r.sample(NOUNS, 2)
        return {"id": str(i), "location": l, "severity": r.choices(SEV, [1, 4, 6, 4, 1])[0], "category": lens if r.random() < .85 else "other", "confidence": r.choice(["high", "medium", "low"]),
                "claim": f"{l['path'].rsplit('/', 1)[-1]} の {l['line']} 行目: {a}と{b}が同時に変わると" + r.choice(["古い方が残る", "両方とも消える", "二重に登録される", "順番が入れ替わる", "確認なしで確定する", "担当者の表示が前の人のままになる"]),
                "evidence": prose(r, NOUNS, r.randint(3, 6)), "fix": sentence(r, NOUNS)}
    out, F, origin = {}, {}, {}
    ids = [p[0] for p in PANEL]; replies = {}
    for who, lens, _ in PANEL:
        fs = [raw(i, lens) for i in range(1, 18)]; replies[who] = fs
        out[f"r1/{who}.json"] = {"summary": prose(r, NOUNS, 4), "findings": fs, "coverage": {"reviewed": ["*"] if who == "claude" else sorted(r.sample(paths, 24)), "skipped": []}}
    keys = [(w, f) for w in ids for f in replies[w]]; r.shuffle(keys); ops = []
    dismissed, rest = keys[:9], keys[9:]
    while rest:
        w, f = rest.pop(); src = [(w, f)]
        if len(rest) > 1 and r.random() < .28: src.append(rest.pop())
        i = f"F{len(F) + 1}"; F[i] = {k: f[k] for k in ("claim", "location", "severity", "category", "confidence")} | {"status": r.choice(["open", "open", "agreed"])}; origin[i] = {x[0] for x in src}
        ops.append({"op": "add", "id": i, "from": [f"{x}/{y['id']}" for x, y in src]} | F[i] | {"rationale": prose(r, NOUNS, 2), "fix": f["fix"]})
    ops += [{"op": "dismiss", "raw": f"{w}/{f['id']}", "reason": sentence(r, NOUNS)} for w, f in dismissed]
    out["r1/lead.json"] = {"summary": prose(r, NOUNS, 5), "ops": ops, "questions": {w: prose(r, NOUNS, 2) for w in ids}, "close": False}
    withdrawn = [i for i in F if len(origin[i]) == 1][5:47:14]
    for w in ids:
        st = []
        for i in F:
            if w in origin[i]:
                if i in withdrawn: st.append({"finding": i, "stance": "withdraw", "note": sentence(r, NOUNS)})
                elif r.random() < .1: st.append({"finding": i, "stance": "refine", "note": sentence(r, NOUNS)})
                continue
            s = r.choices(["confirm", "dispute", "unsure"], [6, 2, 2])[0]; st.append({"finding": i, "stance": s, "note": sentence(r, NOUNS)})
        out[f"r2/{w}.json"] = {"summary": prose(r, NOUNS, 4), "findings": [], "stances": st, "coverage": {"reviewed": ["src/"], "skipped": []}}
    for i in withdrawn: F[i]["status"] = "withdrawn"
    live = [i for i in F if i not in withdrawn]; ops = []; pool = live[:]; r.shuffle(pool)
    for _ in range(4):
        a, b = pool.pop(), pool.pop(); ops.append({"op": "merge", "id": a, "from": [b]}); F[b]["status"] = "merged"; origin[a] |= origin[b]; live.remove(b)
    for i in sorted(live, key=lambda x: int(x[1:])):
        u = {"status": r.choices(["agreed", "disputed", "rejected"], [6, 2, 2])[0]}
        if r.random() < .3: u["severity"] = r.choice(SEV[:4])
        ops.append({"op": "update", "id": i} | u | {"rationale": prose(r, NOUNS, 2)}); F[i].update(u)
    out["r2/lead.json"] = {"summary": prose(r, NOUNS, 5), "ops": ops, "questions": {w: prose(r, NOUNS, 2) for w in ids[:3]}, "close": False}
    ops = []; new = []
    for w, lens, _ in PANEL:
        f = raw(31, lens); f["severity"] = r.choice(["high", "medium"]); new.append((w, f)); out[f"r3/{w}.json"] = {"summary": prose(r, NOUNS, 3), "findings": [f], "stances": [], "coverage": {"reviewed": ["src/", "docs/"], "skipped": []}}
    for w, f in new:
        i = f"F{len(F) + 1}"; F[i] = {k: f[k] for k in ("claim", "location", "severity", "category", "confidence")} | {"status": "agreed"}; origin[i] = {w}
        ops.append({"op": "add", "id": i, "from": [f"{w}/31"]} | F[i] | {"rationale": prose(r, NOUNS, 2), "fix": f["fix"]})
    back = [i for i in F if F[i]["status"] == "rejected"][:2]; down = [i for i in F if F[i]["status"] == "agreed" and F[i]["severity"] == "high"][:3]
    ops += [{"op": "update", "id": i, "status": "agreed", "severity": "high", "rationale": sentence(r, NOUNS)} for i in back] + [{"op": "update", "id": i, "severity": "medium", "rationale": sentence(r, NOUNS)} for i in down]
    for i in back: F[i].update(status="agreed", severity="high")
    for i in down: F[i].update(severity="medium")
    must = [i for i in F if F[i]["status"] == "agreed" and F[i]["severity"] in ("critical", "high")] + [i for i in F if F[i]["status"] == "disputed" and F[i]["severity"] == "critical"]
    verdict = {"decision": "request_changes", "rationale": prose(r, NOUNS, 4), "must_fix": must}
    out["r3/lead.json"] = {"summary": prose(r, NOUNS, 5), "ops": ops, "verdict": verdict, "close": True}
    return out, {"findings": F, "verdict": verdict}
