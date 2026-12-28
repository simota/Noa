"""An eight-round competition of six contestants before three judges, and the figures that follow from the cards."""
import os, random, sys
sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from jp import prose, sentence
ID = "skill-1785031200000"; ROUNDS = 8
WHO = [("claude", "claude"), ("codex", "codex"), ("agy", "agy"), ("claude-2", "claude"), ("codex-2", "codex"), ("agy-2", "agy")]
JUDGES = [("judge", "claude"), ("judge-2", "codex"), ("judge-3", "agy")]
REQUEST = """郷土資料館の企画展「川と暮らし」の案内ページを作る

小学生の親子と、郷土史に詳しい人の両方が来る。スマートフォンで読む人が7割。会期、行き方、見どころ3点、団体の申し込みが分かること。
配点: 伝わりやすさ 40、見た目 30、読みやすさと操作 20、手入れのしやすさ 10
"""
AXES = [("伝わりやすさ", 40), ("見た目", 30), ("読みやすさと操作", 20), ("手入れのしやすさ", 10)]
NOUNS = ["会期の表示", "地図の案内", "見どころの写真", "団体の申し込み", "年表の折りたたみ", "見出しの順番", "ボタンの大きさ", "文字の濃さ", "川の断面図", "子ども向けの問い", "開館時間の注意書き", "印刷したときの余白", "読み上げの順番", "写真の説明文"]
FINAL = {"judge": [84, 91, 79, 88, 90, 71], "judge-2": [82, 86, 80, 95, 72, 74], "judge-3": [85, 92, 77, 86, 91, 70]}  # codex and claude-2 share the best sum
def half_up(total): return (20 * total + 3) // 6 / 10
def generate():
    r = random.Random(20260726); ids = [w[0] for w in WHO]; files = {}; base = {p: r.randint(52, 66) for p in ids}; scores = {}; amend = []
    for n in range(1, ROUNDS + 1):
        for p in ids:
            base[p] = min(92, base[p] + r.randint(0, 5))
            files[f"r{n}/report-{p}.md"] = f"# Summary: {sentence(r, NOUNS)}\n\n{prose(r, NOUNS, 6)}\n\n## Beyond feedback\n\n{prose(r, NOUNS, 3)}\n" + (f"\n## Peer review\n\n- 採り入れた: {sentence(r, NOUNS)}\n- 見送った: {sentence(r, NOUNS)}\n" if n in (4, 7) else "")
        for j, (jid, _) in enumerate(JUDGES):
            ev = {}
            for k, p in enumerate(ids):
                sc = FINAL[jid][k] if n == ROUNDS else max(20, min(97, base[p] + r.randint(-5, 5) - (r.randint(9, 16) if r.random() < .13 else 0))); scores[n, jid, p] = sc; parts, left = [], sc
                for a, (name, top) in enumerate(AXES):
                    rest = sum(x[1] for x in AXES[a + 1:]); x = left if a == 3 else max(left - rest, min(top, round(sc * top / 100))); left -= x; parts.append({"axis": name, "score": x, "max": top})
                ev[p] = {"score": sc, "strengths": prose(r, NOUNS, 2), "feedback": "\n".join(f"{x}. {sentence(r, NOUNS)}確かめ方: 幅 {r.choice([320, 390, 768])}px で開き、{r.choice(NOUNS)}を見る" for x in range(1, 4)), "breakdown": parts,
                    "evidence": [{"claim": sentence(r, NOUNS), "basis": r.choice(["measured", "self_reported", "unverified"])} for _ in range(2)]}
            rank = sorted(ids, key=lambda p: (-ev[p]["score"], ids.index(p))); am = []
            if n > 2 and r.random() < .4:
                for _ in range(r.randint(1, 2)):
                    m, p = r.randint(1, n - 1), r.choice(ids); a = {"round": m, "contestant": p, "score": max(0, scores[m, jid, p] - r.randint(4, 18)), "reason": prose(r, NOUNS, 1)}
                    if not any(x["round"] == m and x["contestant"] == p for x in am): am.append(a); amend.append({"judged_in": n, "judge": jid} | {k: a[k] for k in ("round", "contestant", "score")})
            files[f"r{n}/{jid}.json"] = {"overview": prose(r, NOUNS, 3), "evaluations": ev, "ranking": rank, "checklist": [sentence(r, NOUNS) for _ in range(4)] if jid == "judge" else [], "amendments": am, "winner": None, "final_verdict": None, "close": False}
    verdict = {"winner": "claude-2", "final_verdict": "合計は codex と並んだが、claude-2 は会期と行き方が最初の画面に収まり、親子が声に出して読める問いかけが見どころ3点すべてに付いている。" + prose(r, NOUNS, 2) + "この差で claude-2 を採る。"}
    files[f"r{ROUNDS}/verdict.json"] = verdict
    total = {(n, p): sum(scores[n, j, p] for j, _ in JUDGES) for n in range(1, ROUNDS + 1) for p in ids}; lead = files[f"r{ROUNDS}/judge.json"]["ranking"]
    spread = {(n, p): max(scores[n, j, p] for j, _ in JUDGES) - min(scores[n, j, p] for j, _ in JUDGES) for n, p in total}
    return files, {"verdict": verdict, "means": {p: [half_up(total[n, p]) for n in range(1, ROUNDS + 1)] for p in ids}, "ranking": sorted(ids, key=lambda p: (-total[ROUNDS, p], lead.index(p))),
        "gaps": {k: v for k, v in spread.items() if v >= 15}, "amendments": amend, "overviews": [files[f"r{ROUNDS}/{j}.json"]["overview"] for j, _ in JUDGES], "to_winner": [files[f"r{ROUNDS}/{j}.json"]["evaluations"]["claude-2"]["feedback"] for j, _ in JUDGES]}
def page(p, n):
    r = random.Random(f"{p}{n}"); s = "".join(f"<section><h2>{r.choice(NOUNS)}</h2><p>{prose(r, NOUNS, 2)}</p></section>\n" for _ in range(4))
    return f"<!doctype html>\n<html lang=\"ja\">\n<meta charset=\"utf-8\">\n<title>川と暮らし</title>\n<link rel=\"stylesheet\" href=\"style.css\">\n<h1>川と暮らし(案 {p}・第{n}版)</h1>\n{s}</html>\n", f"body {{ font-size: {16 + r.randint(0, 3)}px; line-height: 1.{r.randint(5, 9)}; }}\n"
