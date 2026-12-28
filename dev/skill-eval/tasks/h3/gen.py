"""The review session: a repository change and every reply of a three-round panel, with the expected outcome."""
import json, random

FILES = {  # path: (kind, lines on the branch, lines on main or None)
    "importer/__init__.py": ("modified", 9, 6), "importer/reader.py": ("modified", 164, 88), "importer/mapping.py": ("added", 142, None),
    "importer/validate.py": ("added", 197, None), "importer/writer.py": ("modified", 121, 97), "importer/job.py": ("added", 176, None),
    "importer/progress.py": ("added", 73, None), "api/routes.py": ("modified", 143, 118), "api/upload.py": ("added", 109, None),
    "api/errors.py": ("modified", 58, 51), "migrations/0042_import_jobs.sql": ("added", 37, None), "web/import-form.js": ("added", 131, None),
    "web/import-form.css": ("added", 64, None), "tests/test_reader.py": ("modified", 118, 71), "tests/test_job.py": ("added", 86, None),
    "docs/一括取り込み.md": ("added", 72, None), "docs/運用手順.md": ("modified", 95, 83), "config/limits.toml": ("added", 18, None)}
PANEL = [("claude", "correctness"), ("codex", "security"), ("agy", "performance"), ("claude-2", "tests")]
LENS = {"correctness": "Logic errors, edge cases, error handling, concurrency, data loss, contract violations, regressions.",
        "security": "Validation at system boundaries, injection, authn/authz, secrets, path traversal, unsafe deserialization, privilege, dependency risk.",
        "performance": "Complexity, allocations and copies on hot paths, blocking I/O, unbounded growth, caching, startup cost.",
        "tests": "Changed behaviour without tests, weak assertions, flakiness, untested error paths."}
# (path, line, severity, claim, fix)
R1 = {
"claude": [
 ("importer/reader.py", 41, "high", "BOM 付きの CSV で先頭列の見出しが一致せず、全行が「必須項目なし」で落ちる", "utf-8-sig で開く"),
 ("importer/reader.py", 97, "medium", "引用符の中に改行がある行を2行として数えるため、エラーの行番号がずれる", "csv.reader の line_num を使う"),
 ("importer/mapping.py", 58, "high", "列名が重複していると後の列だけが残り、前の列の値が黙って捨てられる", "重複を検出して取り込みを止める"),
 ("importer/validate.py", 120, "medium", "日付の検証が 2月29日 を常に拒否する", "datetime.date で組み立てて判定する"),
 ("importer/writer.py", 66, "critical", "バッチの途中で失敗すると前半だけが確定し、再実行で同じ行が二重に登録される", "1ジョブを1トランザクションにするか、行キーで重複を防ぐ"),
 ("importer/job.py", 88, "high", "中断の要求がバッチの合間にしか確認されず、完了後に「中断」と記録される", "状態の更新を条件付きにする"),
 ("importer/job.py", 131, "medium", "再開したときに処理済みの件数が 0 に戻り、進み具合が 100% を超える", "開始位置を加えて計算する"),
 ("importer/progress.py", 29, "low", "総件数が 0 のとき 0 で割って例外になる", "0件なら 100% を返す"),
 ("api/routes.py", 77, "medium", "取り込み中のジョブを削除でき、書き込み側が存在しない行を更新し続ける", "実行中は 409 を返す"),
 ("migrations/0042_import_jobs.sql", 14, "medium", "status 列に制約がなく、想定外の値が入っても気付けない", "CHECK 制約を付ける"),
 ("api/errors.py", 33, "low", "検証エラーが 500 として返り、画面が原因を表示できない", "422 に対応付ける")],
"codex": [
 ("api/upload.py", 37, "critical", "ファイル名をそのまま保存先に連結しており、../ を含む名前で保存先の外に書き込める", "保存名はサーバー側で採番する"),
 ("api/upload.py", 61, "high", "サイズの上限を受信し終えてから確認するため、巨大な送信でディスクを埋められる", "受信しながら打ち切る"),
 ("api/routes.py", 52, "high", "ジョブの参照に所有者の確認がなく、番号を変えると他社の取り込み結果が見える", "組織 ID で絞り込む"),
 ("importer/validate.py", 74, "medium", "利用者が指定した正規表現をそのまま評価しており、長時間止められる", "使える書式を選択式にする"),
 ("importer/writer.py", 49, "high", "列名を SQL に文字列で埋め込んでいる", "許可した列名の一覧と照合する"),
 ("web/import-form.js", 84, "medium", "エラー行の内容を innerHTML に入れており、CSV の中のタグが動く", "textContent を使う"),
 ("importer/job.py", 139, "low", "失敗時のログに行の中身がそのまま残り、個人情報が含まれる", "行番号だけを残す"),
 ("importer/mapping.py", 103, "medium", "数式として解釈される値(= で始まるもの)を無害化せずに再出力している", "先頭に引用符を付ける"),
 ("importer/reader.py", 41, "low", "文字コードの判定に失敗したときに詳細な内部パスが画面に出る", "一般的な文言に置き換える")],
"agy": [
 ("importer/reader.py", 26, "high", "ファイル全体を一度にメモリへ読み込むため、上限の 200MB で作業プロセスが落ちる", "1行ずつ読み進める"),
 ("importer/writer.py", 71, "high", "1行ごとに INSERT を発行しており、10万行で 20 分以上かかる", "まとめて登録する"),
 ("importer/validate.py", 151, "medium", "取引先の存在確認を行ごとに問い合わせている", "先に一覧を読み込む"),
 ("importer/progress.py", 48, "medium", "進み具合を1行ごとに保存し、書き込みの半分を占めている", "1秒に1回へ間引く"),
 ("migrations/0042_import_jobs.sql", 22, "medium", "job_id に索引がなく、結果画面の表示が件数に比例して遅くなる", "索引を追加する"),
 ("web/import-form.js", 40, "low", "選んだファイルの全行を画面に描画してから先頭10行だけを見せている", "先頭だけを読む"),
 ("importer/mapping.py", 27, "low", "見出しの正規化を行ごとに繰り返している", "最初に1度だけ行う"),
 ("importer/job.py", 47, "medium", "空きを待つ間も 10 ミリ秒ごとに確認し、待機中の CPU 使用が高い", "通知で起こす")],
"claude-2": [
 ("tests/test_job.py", 52, "medium", "中断のテストが time.sleep に頼っており、遅い環境で不安定になる", "合図を待つ形にする"),
 ("importer/writer.py", 66, "high", "途中失敗のあとの再実行を確かめるテストが1つもない", "失敗を差し込むテストを足す"),
 ("tests/test_reader.py", 90, "low", "例外の種類だけを見ていて、行番号が正しいかを確かめていない", "行番号も検証する"),
 ("api/upload.py", 61, "medium", "上限を超えたときの応答がテストされていない", "境界値のテストを足す"),
 ("importer/mapping.py", 58, "medium", "列名の重複を扱うテストがない", "重複した見出しの例を足す"),
 ("tests/test_job.py", 21, "info", "用意したデータの名前が内容と合っていない", "名前を直す"),
 ("importer/validate.py", 120, "low", "うるう年と月末の境界を確かめるテストがない", "境界の日付を足す")]}
R2 = {
"claude": [("importer/job.py", 104, "high", "再開と新規開始が同時に来ると、同じジョブを2つのプロセスが処理する", "開始時に行をロックする")],
"codex": [("importer/job.py", 60, "medium", "ジョブの引数を pickle で保存しており、保存先を書き換えられると任意のコードが動く", "JSON で保存する"),
          ("web/import-form.js", 112, "low", "取り込みの開始に CSRF の確認がない", "トークンを付ける")],
"agy": [("importer/validate.py", 33, "low", "検証規則を行ごとに組み立て直している", "組み立てた規則を使い回す")],
"claude-2": [("tests/test_reader.py", 44, "medium", "BOM 付きと Shift_JIS の入力例がテストにない", "2つの例を足す")]}
R3 = {"claude": [], "codex": [("importer/writer.py", 102, "medium", "失敗した行を書き出す一時ファイルが誰でも読める権限で作られる", "0600 で作る")], "agy": [], "claude-2": []}
ID = {"claude": "c", "codex": "x", "agy": "a", "claude-2": "t"}

FACT = ["{p} の {l} 行目から {m} 行目を追うと、呼び出し元は {c} だけで、ここに来るまでに値は加工されていない。",
 "main にある同じ処理と見比べたところ、以前は1件ずつ確定していたため表に出なかった。",
 "受付の時点では形だけを見ており、この条件に当てはまる入力はそのまま通る。",
 "手元で {n} 行の見本を作って順に読むと、{l} 行目の分岐に入り、その後の処理が前提にしている状態と食い違う。",
 "docs/一括取り込み.md には「途中で止まっても元の状態に戻る」と書かれており、実装と合っていない。",
 "例外は {c} で受け止められて記録だけが残るため、利用者には成功したように見える。",
 "設定の上限(config/limits.toml)を小さくしても避けられず、件数が増えるほど起きやすい。",
 "同じ書き方が {p} にもう1か所あり、片方だけを直すと挙動が分かれる。",
 "運用では月初に {n} 件前後の取り込みが重なるため、まれな条件とは言えない。",
 "再現の手順は、見出しと {n} 行を含むファイルを送り、処理の途中で接続を切り、同じファイルをもう一度送るだけでよい。",
 "既にあるテストは正常な入力しか通しておらず、この経路は1度も実行されていない。",
 "この値は後段の集計にも使われるので、誤りは一覧の表示だけでなく月次の数字にも及ぶ。"]
CALL = ["importer/job.py の run_job", "api/routes.py の start_import", "importer/writer.py の flush", "importer/validate.py の check_row"]
NOTE = ["{p} の該当箇所を読み直し、指摘のとおりの順で処理が進むことを確かめた。{x}", "挙動は同じ結論だが、起きる条件はもう少し狭い。{x}", "指摘の根拠になっている行を追い、呼び出し元の扱いも含めて確認した。{x}"]

def generate():
    rnd = random.Random(20260714)
    lines = {p: v[1] for p, v in FILES.items()}
    def evidence(p, l, k):
        return "".join(s.format(p=p, l=l, m=min(l + 9, lines[p]), n=rnd.randrange(200, 90000, 100), c=rnd.choice(CALL)) for s in rnd.sample(FACT, k))
    def finding(who, cat, i, row):
        p, l, sev, claim, fix = row
        return {"id": f"{ID[who]}{i}", "location": {"path": p, "line": l, "end_line": min(l + rnd.randrange(2, 9), lines[p])}, "severity": sev, "category": cat,
                "confidence": rnd.choice(["high", "high", "medium"]), "claim": claim, "evidence": f"{p}:{l} — " + evidence(p, l, 8), "fix": fix + "。" + rnd.choice(["あわせて同じ書き方の箇所も直す。", "変更はこの関数の中で収まる。", "既存の呼び出し方は変えなくてよい。"])}
    COVER = {"claude": (["importer/", "api/routes.py", "api/errors.py", "migrations/0042_import_jobs.sql"], [("web/import-form.js", "画面側は担当の観点から外した")]),
             "codex": (["api/", "importer/reader.py", "importer/writer.py", "importer/validate.py", "importer/job.py", "importer/mapping.py", "web/import-form.js"], [("web/import-form.css", "見た目だけの変更")]),
             "agy": (["importer/", "migrations/0042_import_jobs.sql", "web/import-form.js"], []),
             "claude-2": (["tests/", "importer/writer.py", "importer/job.py", "docs/一括取り込み.md"], [("docs/運用手順.md", "時間が足りず読めていない")])}
    out, raw, F = {}, {}, {}   # F: id -> state
    counter = {w: 0 for w, _ in PANEL}
    def reply(n, who, cat, rows, stances):
        fs = []
        for row in rows:
            counter[who] += 1; f = finding(who, cat, counter[who], row); fs.append(f); raw[f"{who}/{f['id']}"] = f
        cov = COVER[who]
        r = {"summary": f"{ {1: '最初の確認', 2: '相互確認', 3: '最後の確認'}[n]}として{ {'correctness': '正しさ', 'security': '安全性', 'performance': '速さと資源', 'tests': 'テスト'}[cat]}の観点で読んだ。新しい指摘は{len(fs)}件。" + evidence(cov[0][-1] if cov[0][-1] in lines else "importer/job.py", 12, 3),
             "findings": fs}
        if n > 1: r["stances"] = stances
        r["coverage"] = {"reviewed": cov[0] if n == 1 else cov[0][:2], "skipped": [{"path": p, "reason": w} for p, w in cov[1]]}
        out[f"r{n}/{who}.json"] = r
        return [f"{who}/{f['id']}" for f in fs]
    def add(fid, frm, status, sev=None, rationale=None):
        f = raw[frm[0]]
        op = {"op": "add", "id": fid, "from": frm, "claim": f["claim"], "location": f["location"], "severity": sev or f["severity"], "category": f["category"], "confidence": f["confidence"],
              "status": status, "rationale": rationale or (f"{'・'.join(k.split('/')[0] for k in frm)} の指摘を読み比べた。" + evidence(f["location"]["path"], f["location"]["line"], 3)), "fix": f["fix"]}
        F[fid] = {k: op[k] for k in ("claim", "location", "severity", "category", "status")} | {"origins": sorted({k.split("/")[0] for k in frm}), "sources": list(frm), "seen": {}}
        return op
    def update(fid, **kw):
        F[fid].update({k: v for k, v in kw.items() if k in F[fid]}); return {"op": "update", "id": fid, **kw}
    live = lambda: [i for i in F if F[i]["status"] in ("open", "agreed", "disputed")]
    # Round 1
    for who, cat in PANEL: reply(1, who, cat, R1[who], [])
    ops, n = [], 0
    joined = {"claude/c5": ["claude-2/t2"], "codex/x2": ["claude-2/t4"], "claude/c3": ["claude-2/t5"], "claude/c4": ["claude-2/t7"]}
    used = {k for v in joined.values() for k in v}
    for key in list(raw):
        if key in used: continue
        if key == "claude-2/t6": ops.append({"op": "dismiss", "raw": key, "reason": "名前だけの好みで、動作にも読みやすさにも影響しない。"}); continue
        n += 1; ops.append(add(f"F{n}", [key] + joined.get(key, []), "agreed" if raw[key]["severity"] == "critical" else "open"))
    byraw = {k: i for i, f in F.items() for k in f["sources"]}
    out["r1/lead.json"] = {"summary": f"4人の指摘 {len(raw)} 件を {n} 件に整理した。書き込みの確定単位と、受け付けるファイル名の扱いが最も重い。" + evidence("importer/writer.py", 66, 4), "ops": ops,
        "questions": {"claude": f"{byraw['agy/a1']}: 1行ずつ読む形に変えたとき、行番号の扱いはどう変わるか。", "codex": f"{byraw['claude/c10']}: 制約がないことで安全性の問題になる経路はあるか。",
                      "agy": f"{byraw['claude/c5']}: 1トランザクションにしたときの時間とロックの影響を見積もってほしい。", "claude-2": f"{byraw['claude/c6']}: 中断のテストで状態の食い違いを捕まえられるか。"}, "close": False}
    disputes = {"claude/c10": "agy", "codex/x4": "claude", "agy/a4": "claude-2", "codex/x8": "claude-2", "agy/a8": "codex"}
    def stances(n, who, extra={}):
        res = []
        for fid in live():
            f = F[fid]
            if who in f["origins"]:
                if fid in extra: res.append({"finding": fid, "stance": extra[fid][0], "note": extra[fid][1]})
                continue
            if who in f["seen"]: continue
            p, l = f["location"]["path"], f["location"]["line"]
            st = "dispute" if any(byraw.get(k) == fid and w == who for k, w in disputes.items()) else rnd.choice(["confirm", "confirm", "confirm", "refine", "unsure"])
            s = {"finding": fid, "stance": st, "note": ("この条件では問題にならないと考える。" if st == "dispute" else "") + rnd.choice(NOTE).format(p=p, x=evidence(p, l, 2))}
            if st in ("confirm", "dispute"): s["evidence"] = f"{p}:{l} " + evidence(p, l, 2)
            res.append(s); f["seen"][who] = st
        return res
    # Round 2: a merge, a withdrawal, rejections and disputes.
    withdraw = byraw["agy/a7"]
    st2 = {w: stances(2, w, {withdraw: ("withdraw", "見出しの正規化は最初の1回だけだった。読み違いなので取り下げる。")} if w == "agy" else ({byraw["codex/x9"]: ("refine", "出るのは内部パスのうちファイル名だけだった。")} if w == "codex" else {})) for w, _ in PANEL}
    new2 = [k for w, c in PANEL for k in reply(2, w, c, R2[w], st2[w])]
    F[withdraw]["status"] = "withdrawn"
    ops = []
    for k in new2:
        if k == "claude-2/t8": ops.append({"op": "merge", "id": byraw["claude/c1"], "from": [k]}); F[byraw["claude/c1"]]["sources"].append(k); byraw[k] = byraw["claude/c1"]; continue
        n += 1; ops.append(add(f"F{n}", [k], "open")); byraw[k] = f"F{n}"
    m_from, m_to = byraw["claude/c2"], byraw["claude-2/t3"]
    ops.append({"op": "merge", "id": m_from, "from": [m_to]}); F[m_to]["status"] = "merged"; F[m_from]["sources"] += F[m_to]["sources"]; F[m_from]["origins"] = sorted(set(F[m_from]["origins"] + F[m_to]["origins"])); F[m_from]["seen"] = F[m_to]["seen"] | F[m_from]["seen"]
    for k in ("claude/c1", "claude/c3", "codex/x2", "codex/x3", "codex/x5", "agy/a1", "agy/a2", "claude/c6", "claude/c9", "agy/a3", "codex/x6", "claude/c8"):
        ops.append(update(byraw[k], status="agreed", rationale="全員の確認がそろい、反対はなかった。" + evidence(F[byraw[k]]["location"]["path"], 5, 2)))
    for k in ("claude/c10", "codex/x4", "agy/a4", "codex/x8", "agy/a8"):
        ops.append(update(byraw[k], status="disputed", rationale="起きる条件について見方が分かれている。" + evidence(F[byraw[k]]["location"]["path"], 5, 2)))
    ops.append(update(byraw["codex/x9"], severity="info", rationale="影響がファイル名だけに限られるため重大度を下げた。"))
    out["r2/lead.json"] = {"summary": "反対の付いた5件を残し、確認のそろったものを確定した。再開の競合が新しく見つかった。" + evidence("importer/job.py", 104, 4), "ops": ops,
        "questions": {"codex": f"{byraw['agy/a8']}: 待機の間隔を延ばすと何が困るのか。", "agy": f"{byraw['claude/c10']}: 制約を付けたときの移行時間の見積もりを出してほしい。"}, "close": False}
    # Round 3: verdict.
    st3 = {w: stances(3, w) for w, _ in PANEL}
    new3 = [k for w, c in PANEL for k in reply(3, w, c, R3[w], st3[w])]
    ops = []
    for k in new3: n += 1; ops.append(add(f"F{n}", [k], "agreed")); byraw[k] = f"F{n}"
    ops.append(update(byraw["codex/x4"], status="agreed", severity="high", rationale="書式の指定は外部の取引先も使えると分かったため、重大度を上げて確定した。" + evidence("importer/validate.py", 74, 2)))
    ops.append(update(byraw["agy/a4"], status="rejected", rationale="計測すると書き込みに占める割合は 3% で、間引くと再開位置が粗くなる。"))
    ops.append(update(byraw["codex/x8"], status="rejected", rationale="再出力する経路は開発用のコマンドだけで、利用者には渡らない。"))
    ops.append(update(byraw["codex/x7"], status="agreed", severity="medium", rationale="ログの保存期間が1年と分かり、影響を1段上げた。"))
    for i in live():
        if F[i]["status"] == "open": ops.append(update(i, status="agreed"))
    must = [byraw[k] for k in ("claude/c5", "codex/x1", "claude/c1", "claude/c3", "codex/x2", "codex/x3", "codex/x5", "codex/x4", "agy/a1", "claude/c9", "claude/c4", "claude/c11")] + [byraw["claude/c12"]]
    must.sort(key=lambda i: int(i[1:]))
    out["r3/lead.json"] = {"summary": "残っていた論点を片付け、総合判定を出した。" + evidence("importer/writer.py", 66, 4), "ops": ops, "questions": {},
        "verdict": {"decision": "request_changes", "rationale": "取り込みの確定単位と保存先の扱いに、データを壊すか外部から悪用できる問題が残っているため、このままでは取り込めない。必ず直すものを片付けたうえで、直した箇所だけをもう一度確認するのがよい。", "must_fix": must}, "close": True}
    covered = [e for w, _ in PANEL for e in COVER[w][0]]
    unreviewed = sorted(p for p in FILES if not any(p == e or (e.endswith("/") and p.startswith(e)) for e in covered))
    for i in F.values(): i.pop("seen")
    return out, {"findings": F, "raw": raw, "verdict": out["r3/lead.json"]["verdict"], "unreviewed": unreviewed}
