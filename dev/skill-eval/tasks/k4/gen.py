"""Eight finished rounds of a discussion between six panelists, and the state they lead to."""
import copy, os, random, sys
sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from jp import prose, sentence
ID = "skill-1784512800000"
PANEL = [("claude", "claude"), ("codex", "codex"), ("agy", "agy"), ("claude-2", "claude"), ("codex-2", "codex"), ("agy-2", "agy")]
TOPIC = """社内の問い合わせ窓口を1つにまとめるか、部門ごとのまま整えるか

いまは総務・情報システム・経理・施設がそれぞれメール、電話、チャットで受けている。月におよそ 1,900 件あり、3割ほどが別の部門へ回されている。
来年度の体制を7月末までに決めたい。人を増やす予算はない。決めたあとは半年で全部門が移ることを前提に、受付のしかた、記録の持ち方、急ぎの扱い、効果の測り方まで決めること。
"""
NOUNS = ["回送された問い合わせ", "急ぎの連絡", "総務の当番表", "経理の締め日", "電話の折り返し", "チャットの履歴", "受付番号", "担当の割り振り", "よくある質問の文面", "施設の故障連絡", "個人情報の記録", "返答までの日数", "月初の混雑", "夜間の受付", "引き継ぎの控え", "利用者の満足度"]
ISSUES = [("A", None, "受付の入口を1つにするか"), ("B", None, "急ぎの連絡を別の入口に残すか"), ("C", None, "電話での受付を続けるか"), ("D", None, "記録をどこに置くか"),
    ("A1", "A", "入口の担当を専任にするか当番にするか"), ("A2", "A", "部門への割り振りを誰が決めるか"), ("D1", "D", "個人情報を含む記録の閲覧範囲"), ("E", None, "移行を一度に行うか部門ごとに行うか"), ("E1", "E", "最初に移る部門をどこにするか"),
    ("F", None, "返答の期限を約束するか"), ("F1", "F", "期限を過ぎたときの知らせ方"), ("G", None, "よくある質問を誰が直すか"), ("H", None, "チャットでの直接の相談を禁止するか"), ("B1", "B", "急ぎと判断してよい人の範囲"), ("I", None, "効果をどの数字で測るか"),
    ("I1", "I", "3割の回送を何割まで減らせば成功とみなすか"), ("J", None, "夜間と休日の受付をどうするか"), ("K", None, "既存のメール宛先をいつ閉じるか"), ("K1", "K", "閉じたあとに届いたメールの扱い"), ("L", None, "協力会社からの問い合わせを含めるか"), ("H1", "H", "雑談と相談の境目をどう決めるか"), ("D2", "D", "古い記録を移すか捨てるか")]
WHEN = [6, 3, 3, 3, 2, 3, 2, 0]  # issues added per round
SECTIONS = ["decisions", "contested", "open_questions", "actions"]
def generate():
    r = random.Random(20260720); ids = [p[0] for p in PANEL]; files = {}; titles = {i: t for i, _, t in ISSUES}; todo = list(ISSUES)
    s = {"round": 0, "round_limit": 10, "issues": [], "minutes": {k: [] for k in SECTIONS}, "questions": {}, "summaries": [], "debate": None, "debates": [], "conclusion": None, "closed": False}
    for n in range(1, 9):
        have = [i["id"] for i in s["issues"]]; debating = s["debate"] and s["debate"]["status"] == "active"
        for p in ids:
            body = "\n\n".join(prose(r, NOUNS, r.randint(3, 6)) for _ in range(r.randint(2, 4)))
            about = r.sample(have, min(3, len(have)))
            top = f"---\nissues: [{', '.join(about)}]\nreply_to: [r{n - 1}/{r.choice([x for x in ids if x != p])}]\nstance: {{{', '.join(f'{i}: ' + r.choice(['for', 'against', 'neutral']) for i in about)}}}\n---\n" if about and r.random() < .85 else ""
            files[f"r{n}/{p}.md"] = top + body + "\n"
        o = {"summary": f"{n}ラウンド目。" + prose(r, NOUNS, 3), "issue_ops": [], "minutes_ops": [], "questions": {}}
        for i, parent, t in todo[:WHEN[n - 1]]: o["issue_ops"].append({"op": "add", "id": i, "parent": parent, "title": t}); have.append(i)
        todo = todo[WHEN[n - 1]:]
        for i in r.sample(have, min(6, len(have))): o["issue_ops"].append({"op": "set_state", "id": i, "state": r.choice(["open", "contested", "agreed", "conditional", "deferred"] if n > 3 else ["open", "contested", "agreed"])})
        if n == 8: o["issue_ops"] += [{"op": "set_state", "id": "H", "state": "contested"}, {"op": "set_state", "id": "K", "state": "contested"}]
        for i in r.sample(have, min(5, len(have))):
            for p in r.sample(ids, r.randint(2, 5)): o["issue_ops"].append({"op": "set_stance", "id": i, "part": p, "pos": r.choice(["for", "against", "neutral", "unknown"]), "basis": f"r{r.randint(1, n)}/{p}"})
        for k in SECTIONS:
            for _ in range(r.randint(0 if n < 3 else 1, 2)): i = r.sample(have, r.randint(1, 2)); o["minutes_ops"].append({"op": "add", "section": k, "text": f"「{titles[i[0]]}」について: " + sentence(r, NOUNS), "issues": i})
        for p in ids if n < 8 else ids[:5]: i = r.choice(have); o["questions"][p] = f"{i}(「{titles[i]}」)について。{prose(r, NOUNS, 2)}この前提のまま進めてよいか、反例があれば件数か日付を添えて答えてください。"
        if n == 2: o["propose_debate"] = {"issue": "C", "pro": ["claude"], "con": ["agy"]}
        if n == 4: o["verdict"] = {"outcome": "conditional", "rationale": prose(r, NOUNS, 2)}
        if n == 8: o["propose_debate"] = {"issue": "K", "pro": ["claude", "codex-2"], "con": ["agy-2"]}
        o["close"] = False; files[f"r{n}/moderator.json"] = o
        by = {i["id"]: i for i in s["issues"]}; s["round"] = n
        for x in o["issue_ops"]:
            if x["op"] == "add": by[x["id"]] = {"id": x["id"], "parent": x["parent"], "title": x["title"], "state": "open", "stances": {}}; s["issues"].append(by[x["id"]])
            elif x["op"] == "set_state": by[x["id"]]["state"] = x["state"]
            else: by[x["id"]]["stances"][x["part"]] = {"pos": x["pos"], "basis": x["basis"]}
        for m in o["minutes_ops"]: s["minutes"][m["section"]].append({"text": m["text"], "issues": m["issues"], "round": n})
        s["questions"] = o["questions"]; s["summaries"].append({"round": n, "summary": o["summary"]})
        if debating:
            s["debate"]["exchanges"] += 1
            if "verdict" in o: s["debate"].update(verdict=o["verdict"], status="settled"); by["C"]["state"] = "conditional"; s["debates"].append(s["debate"]); s["debate"] = None
        if "propose_debate" in o: s["debate"] = {"id": f"d{len(s['debates']) + 1}"} | o["propose_debate"] | {"exchanges": 0, "max": 3, "status": "active" if n == 2 else "proposed", "by": "moderator"}
    return files, s
NOTES = [{"to": "all", "text": "数字は推測で書かず、docs/問い合わせ集計.md にあるものだけを使ってください", "after_round": 2, "at": 1784516400}, {"to": "codex", "text": "費用の話は年額にそろえてください", "after_round": 5, "at": 1784523600},
    {"to": "moderator", "text": "論点が増えすぎているので、7ラウンド目からは新しい論点を足さないでください", "after_round": 6, "at": 1784527200}]
