"""A four-round discussion of five panelists: replies, moderator outputs and the state they lead to."""
import copy, random

PANEL = [("claude", "claude"), ("codex", "codex"), ("agy", "agy"), ("claude-2", "claude"), ("codex-2", "codex")]
TOPIC = """オフラインで編集した内容が同じ文書で食い違ったとき、どう扱うか

現場の端末は1日に数回しか接続できず、同じ点検票を2人が別々に編集することがある。
今は後から届いた方で上書きしており、月に10件ほど入力が消えたという連絡がある。
次の版で直す範囲と、それ以降に回すことを決めたい。
"""
ISSUES = {"A": ("食い違いを項目ごとに見つけるか、文書全体で見つけるか", None), "B": ("自動で統合するか、人に選んでもらうか", None),
          "B1": ("数値の項目だけは必ず人に選んでもらう", "B"), "C": ("消えた入力を後から戻せるようにする履歴の持ち方", None), "D": ("古い版の端末をいつまで受け付けるか", None),
          "E": ("統合の処理を端末とサーバーのどちらで行うか", None)}
VOICE = {"claude": "利用者から見た分かりやすさ", "codex": "実装の単純さと検証のしやすさ", "agy": "通信量と端末の性能", "claude-2": "運用と問い合わせの対応", "codex-2": "データの整合と監査"}
SENT = ["点検票は1枚あたり平均 {n} 項目あり、そのうち実際に2人が同じ項目を触るのは {m}% ほどだと記録から読み取れる。",
 "現場では手袋をしたまま操作するため、確認の画面が増えると入力そのものが後回しになる。",
 "先月の問い合わせ {m} 件を読み返すと、困っているのは消えたことよりも、消えたと気付けないことだった。",
 "接続が切れている時間は平均 {m} 時間で、その間の変更を順に送り直すだけなら今の仕組みをほとんど変えずに済む。",
 "一方で、数値と自由記述では間違えたときの重さが違う。圧力の値を取り違えると点検のやり直しになる。",
 "時計は端末ごとに最大で {m} 分ずれていたので、時刻だけを頼りに新しい方を決めるのは危うい。",
 "サーバー側で行えば直したいときにすぐ直せるが、端末は結果を受け取るまで仮の表示を続けることになる。",
 "端末側で行う場合、版の違う端末が混ざっている間は結果がそろわない。これは以前に帳票の丸めで経験した問題と同じ形である。",
 "履歴を全部残すと1年で {n} MB 増える見込みで、保存の費用よりも画面での見せ方の方が難しい。",
 "監査の担当者は、誰がどの値を選んだかが残っていれば自動の統合でも構わないと言っている。",
 "試しに過去 {n} 件の食い違いを当てはめると、項目ごとに見れば人が選ぶ必要のあるものは {m} 件まで減った。",
 "古い版の端末は協力会社に {n} 台ほど残っており、更新の案内から入れ替わるまでに3か月はかかる。",
 "小さく始めるなら、まず見つけて知らせるところまでを出し、統合は次の版に回す手もある。",
 "ただし知らせるだけで直せないと、問い合わせはむしろ増えると考えている。",
 "他の人の意見のうち、画面を増やさないという点には賛成する。違うのは、増やさないために何を自動にしてよいかである。",
 "決めたことを後から変えにくいのは保存の形なので、そこだけは最初の版で正しく決めておきたい。"]
STANCE = {1: {"claude": {}, "codex": {}, "agy": {}, "claude-2": {}, "codex-2": {}},
 2: {"claude": {"B": "for", "A": "for"}, "codex": {"B": "for", "A": "for"}, "agy": {"A": "neutral", "B": "neutral"}, "claude-2": {"B": "against", "C": "for"}, "codex-2": {"B": "against", "C": "for"}},
 3: {"claude": {"B": "for", "B1": "for"}, "codex": {"B": "for", "B1": "neutral"}, "agy": {"B": "for", "E": "against"}, "claude-2": {"B": "neutral", "B1": "for"}, "codex-2": {"B": "against", "B1": "for", "E": "for"}},
 4: {"claude": {"D": "for", "E": "for"}, "codex": {"D": "against", "E": "for"}, "agy": {"E": "neutral", "D": "for"}, "claude-2": {"D": "for", "C": "for"}, "codex-2": {"D": "neutral", "E": "for", "C": "for"}}}
ACTION = "過去6か月の点検票から食い違いの例を100件取り出し、項目ごとの判定の見本データとして tests/fixtures に置く"
CONCLUSION = """次の版では、食い違いを項目ごとに見つけ、同じ項目に触っていないものは自動で統合する。同じ項目に触っていた場合、自由記述は両方を残して並べ、数値は必ず人に選んでもらう。
統合の処理はサーバー側に置き、端末には結果と「確認が必要」の印だけを返す。
選ばれなかった値は誰がいつ選んだかと一緒に180日残し、画面から戻せるようにする。古い版の端末は9月末まで今の動きで受け付け、その間に上書きが起きたら記録だけを残す。"""

def generate():
    rnd = random.Random(20260702); files = {}
    def sent(k): return "".join(s.format(n=rnd.randrange(30, 900, 10), m=rnd.randrange(3, 40)) for s in rnd.sample(SENT, k))
    for n in range(1, 5):
        for p, _ in PANEL:
            st = STANCE[n][p]
            head = ""
            if n > 1:
                others = [q for q, _ in PANEL if q != p]
                head = f"---\nissues: [{', '.join(st)}]\nreply_to: [{', '.join(f'r{n - 1}/{q}' for q in rnd.sample(others, 2))}]\nstance: {{{', '.join(f'{k}: {v}' for k, v in st.items())}}}\n---\n"
            body = f"{VOICE[p]}の立場から答えます。\n\n"
            keys = list(st) or ["A", "B", "C"]
            pos = {"for": "賛成です", "against": "反対です", "neutral": "どちらとも決めかねています", None: "次のように見ています"}
            for k in keys: body += f"## {ISSUES[k][0]}\n\n{pos[st.get(k)]}。{sent(5)}\n\n{sent(4)}\n\n- 続ける条件: {sent(1)}\n- 気になる点: {sent(1)}\n\n"
            files[f"r{n}/{p}.md"] = head + body + "## まとめ\n\n" + sent(3) + "\n"
    def stances(n, m=None): return [{"op": "set_stance", "id": k, "part": p, "pos": v, "basis": f"r{n}/{p}"} for p, _ in PANEL for k, v in STANCE[n][p].items()]
    def add(*ids): return [{"op": "add", "id": i, "parent": ISSUES[i][1], "title": ISSUES[i][0]} for i in ids]
    def state(**kw): return [{"op": "set_state", "id": i, "state": s} for i, s in kw.items()]
    def mins(*rows): return [{"op": "add", "section": s, "text": t, "issues": i} for s, t, i in rows]
    mod = {1: {"summary": "全員が上書きをやめることには賛成した。見つける単位では大きな差がなく、自動で統合してよいかどうかで分かれた。" + sent(5),
      "issue_ops": add("A", "B", "C", "D") + state(B="contested"),
      "minutes_ops": mins(("decisions", "後から届いた方で黙って上書きする動きはやめる", ["A", "B"]), ("contested", "自動で統合した結果を利用者が信用できるか", ["B"]), ("open_questions", "協力会社に残っている古い版の端末は正確に何台あるか", ["D"])),
      "questions": {p: f"{ISSUES['B'][0]}について、{VOICE[p]}から見て譲れない条件を1つに絞ってください。" for p, _ in PANEL},
      "propose_debate": {"issue": "B", "pro": ["claude", "codex"], "con": ["claude-2", "codex-2"]}},
     2: {"summary": "1回目の応酬。賛成側は件数が減ることを、反対側は数値の取り違えの重さを挙げた。項目ごとに見つける点は決着した。" + sent(6),
      "issue_ops": add("B1", "E") + state(A="agreed", E="open") + stances(2),
      "minutes_ops": mins(("decisions", "食い違いは文書全体ではなく項目ごとに見つける", ["A"]), ("contested", "数値の項目まで自動で統合してよいか", ["B", "B1"]), ("actions", ACTION, ["A"])),
      "questions": {"claude": "数値だけを人に任せる案なら、自動の統合に賛成できますか。", "codex-2": "数値を除けば反対は残りますか。残るなら理由を挙げてください。", "agy": "サーバー側で行うと、端末の表示はどれだけ遅れますか。"}},
     3: {"summary": "数値を人に任せることを条件に、自動の統合で折り合った。処理の置き場所は最後のラウンドで決める。" + sent(6),
      "issue_ops": state(B1="agreed", E="contested", C="agreed") + stances(3),
      "minutes_ops": mins(("decisions", "数値の項目で同じ項目に触っていた場合は、必ず人に選んでもらう", ["B1"]), ("decisions", "選ばれなかった値は、誰がいつ選んだかと一緒に180日残す", ["C"]), ("open_questions", "写真の添付が食い違ったときの見せ方", ["B"]), ("actions", "確認が必要な項目の印と選ぶ画面の試作を作り、現場の3人に使ってもらう", ["B1"])),
      "questions": {"codex": "古い版の端末を受け付ける期限に反対する理由を教えてください。", "claude-2": "期限までの間、問い合わせにはどう答えますか。"},
      "verdict": {"outcome": "conditional", "rationale": "数値の項目を対象から外し、自動で統合したことが後から分かるようにすることを条件に、自動の統合を認める。"}},
     4: {"summary": "残っていた置き場所と期限を決め、結論をまとめた。" + sent(6),
      "issue_ops": state(E="agreed", D="conditional") + stances(4),
      "minutes_ops": mins(("decisions", "統合の処理はサーバー側に置き、端末には結果と確認の印だけを返す", ["E"]), ("contested", "古い版の端末の期限を9月末とするか年末とするか", ["D"]), ("actions", "古い版の端末の台数を協力会社に確認し、更新の案内を送る", ["D"]), ("actions", "選ばれなかった値を戻す画面の仕様を1枚にまとめる", ["C"])),
      "conclusion": CONCLUSION, "close": True}}
    for n, o in mod.items(): files[f"r{n}/moderator.json"] = o
    # The state after each round, by the documented rules.
    s = {"round": 0, "round_limit": 4, "issues": [], "minutes": {k: [] for k in ("decisions", "contested", "open_questions", "actions")}, "questions": {}, "summaries": [], "debate": None, "debates": [], "conclusion": None, "closed": False}
    states = [copy.deepcopy(s)]
    for n, o in mod.items():
        s["round"] = n; by = {i["id"]: i for i in s["issues"]}
        for op in o["issue_ops"]:
            if op["op"] == "add": by[op["id"]] = {"id": op["id"], "parent": op["parent"], "title": op["title"], "state": "open", "stances": {}}; s["issues"].append(by[op["id"]])
            elif op["op"] == "set_state": by[op["id"]]["state"] = op["state"]
            else: by[op["id"]]["stances"][op["part"]] = {"pos": op["pos"], "basis": op["basis"]}
        for m in o["minutes_ops"]: s["minutes"][m["section"]].append({"text": m["text"], "issues": m["issues"], "round": n})
        s["questions"] = o.get("questions", {}); s["summaries"].append({"round": n, "summary": o["summary"]})
        if s["debate"]:
            s["debate"]["exchanges"] += 1; s["debate"]["status"] = "active"
            if "verdict" in o:
                s["debate"].update(verdict=o["verdict"], status="settled"); by[s["debate"]["issue"]]["state"] = o["verdict"]["outcome"]; s["debates"].append(s["debate"]); s["debate"] = None
        if "propose_debate" in o: s["debate"] = {"id": "d1", **o["propose_debate"], "exchanges": 0, "max": 3, "status": "proposed", "by": "moderator"}
        if o.get("conclusion"): s["conclusion"], s["closed"] = o["conclusion"], True
        states.append(copy.deepcopy(s))
    return files, states
