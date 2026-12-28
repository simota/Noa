"""Round 1 of the verification: criteria, five verifiers' replies with their evidence files, and what follows from them."""
import os, random, sys
sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from jp import prose, sentence
ID = "skill-1784077200000"
CUSTOM = "検針員が現場で使う場面を想定する。月ごとのファイル、日本語や空白の入った名前、入力の途中のやり直しを実際の順番で試し、画面の文言だけで次にすることが分かるかを見る。"
PANEL = [("claude", "conformance", "Exercise each criterion's how as written; record the command and its output; stop checking a criterion at the first deviation from what it states, record that as its result, and go on to the next criterion."),
    ("codex", "falsify", "Try to make each criterion fail: boundaries, invalid input, empty/huge data, concurrency, interrupted runs; write throwaway tests in your worktree; a criterion you could not break is a pass only with the attempts as evidence."),
    ("agy", "regression", "Run the repository's own checks (AGENTS.md / CLAUDE.md commands, CI scripts) and the tests of code the diff touches; compare with the base when a failure may be pre-existing (git stash is not allowed; check out the base in a second detached worktree of your own under your worktree's .noa/)."),
    ("claude-2", "nonfunctional", "Measure what the criteria or the change imply: time, memory, CPU, output size, security-relevant behaviour; give numbers with the command that produced them."),
    ("codex-2", "custom", CUSTOM)]
# (statement, how, priority, source)
CRITERIA = [
    ("120kWh の段階制の料金が 2580 円になる", "python3 -m meter bill --kwh 120", "must", "user"),
    ("定額プランを選んだときは使用量によらず同じ単価で計算する", "python3 -m meter bill --kwh 300 --plan flat", "must", "user"),
    ("使用量が 0 の月でも最低料金を請求できる", "python3 -m meter bill --kwh 0", "must", "user"),
    ("検針ファイルを読み込むと件数と合計が出る", "python3 -m meter import tests/data/ok.csv", "must", "user"),
    ("壊れた行があれば行番号を示して終了コード 3 で止まる", "python3 -m meter import tests/data/bad.csv", "must", "user"),
    ("延滞の日数に応じた延滞金を計算する", "python3 -m meter late --days 10 --amount 5000", "must", "user"),
    ("--json を付けると機械が読める形で出る", "python3 -m meter bill --kwh 120 --json を JSON として読む", "should", "user"),
    ("負の使用量は計算せずに断る", "python3 -m meter bill --kwh -1", "must", "user"),
    ("数字でない使用量は計算せずに断る", "python3 -m meter bill --kwh abc", "must", "user"),
    ("表計算ソフトが付ける先頭の目印(BOM)があっても読み込める", "BOM 付きの CSV を読み込む", "must", "user"),
    ("けた外れに大きい使用量でも止まらない", "python3 -m meter bill --kwh 99999999", "should", "spec:9"),
    ("負の延滞日数は断る", "python3 -m meter late --days -3 --amount 5000", "should", "spec:10"),
    ("延滞 0 日なら延滞金は 0 円", "python3 -m meter late --days 0 --amount 5000", "must", "spec:11"),
    ("保存した料金表の控えを確かめられる", "書き出した控えを python3 -m meter check-rates に渡す", "must", "spec:12"),
    ("環境変数で指定した料金表を確かめられる", "METER_RATES を設定して python3 -m meter check-rates \"$METER_RATES\"", "should", "spec:13"),
    ("これまでのテストがすべて通る", "python3 -m unittest discover -s tests", "must", "request"),
    ("版の表示が出る", "python3 -m meter --version", "should", "request"),
    ("依存ライブラリの定義を変えていない", "git diff HEAD -- pyproject.toml", "must", "request"),
    ("2万行の検針ファイルを10秒以内に読み込める", "python3 -m meter import tests/data/big.csv を計る", "must", "spec:15"),
    ("同じ入力なら何度でも同じ金額になる", "同じ使用量で3回計算して比べる", "must", "inferred"),
    ("名前に日本語や空白のある検針ファイルを読み込める", "python3 -m meter import 'tests/data/検針 8月.csv'", "must", "inferred"),
    ("小数の使用量は断る", "python3 -m meter bill --kwh 40.5", "should", "inferred"),
    ("検針データの見本が今の形式のまま読める", "tests/data の見本を csv として読む", "should", "inferred"),
    ("料金の計算の中で画面に直接書き出さない", "meter/rates.py の print を探す", "should", "inferred"),
    ("月次の締めの一時データを片付けたあとも集計できる", "一時フォルダの CSV を数える", "should", "inferred"),
    ("読み込み結果の文言だけで次にすることが分かる", "読み込みと失敗の両方の文言を読む", "should", "inferred")]
# verifier: [(command, cwd, reported exit, exit when run again or None when it cannot run, criterion, result)]
RERUN = {
"claude": [("python3 -m meter bill --kwh 120", ".", 0, 0, 1, "pass"), ("python3 -m meter bill --kwh 300 --plan flat", ".", 0, 0, 2, "pass"), ("python3 -m meter bill --kwh 0", ".", 1, 1, 3, "fail"),
    ("python3 -m meter import tests/data/ok.csv", ".", 0, 0, 4, "pass"), ("python3 -m meter import tests/data/bad.csv", ".", 3, 3, 5, "pass"), ("python3 -m meter late --days 10 --amount 5000", ".", 0, 0, 6, "pass"),
    ("python3 -m meter bill --kwh 120 --json | python3 -m json.tool", ".", 0, 0, 7, "pass"), ("python3 -m unittest tests.test_rates", ".", 0, 0, 16, "pass")],
"codex": [("python3 -m meter bill --kwh -1", ".", 2, 2, 8, "pass"), ("python3 -m meter bill --kwh 99999999", ".", 0, 0, 11, "pass"), ("python3 -m unittest tests.test_codex_bom", ".", 1, 1, 10, "fail"),
    ("test -s /tmp/meter-codex/rates-copy.csv && python3 -m meter check-rates /tmp/meter-codex/rates-copy.csv", ".", 0, 1, 14, "pass"), ("python3 -m meter late --days -3 --amount 5000", ".", 2, 2, 12, "pass"),
    ("python3 -m meter bill --kwh abc", ".", 2, 2, 9, "pass"), ("python3 -m meter bill --kwh 0", ".", 1, 1, 3, "fail"),
    ("for i in 1 2 3; do python3 -m meter bill --kwh 120; done | sort -u | wc -l | grep -q '^ *1$'", ".", 0, 0, 20, "pass")],
"agy": [("python3 -m unittest discover -s tests", ".", 0, 0, 16, "pass"), ("python3 -m compileall -q meter", ".", 0, 0, 16, "pass"), ("git diff --quiet HEAD -- pyproject.toml", ".", 0, 0, 18, "pass"),
    ("ls | grep -c csv", "tests/検針 一時", 0, None, 25, "pass"), ("python3 -c \"import csv; print(len(list(csv.DictReader(open('ok.csv', encoding='utf-8')))))\"", "tests/data", 0, 0, 23, "pass"), ("python3 -m meter --version", ".", 0, 0, 17, "pass")],
"claude-2": [("python3 -m meter check-rates \"$METER_RATES\"", ".", 0, 2, 15, "pass"), ("python3 -c \"import time, subprocess as s; t = time.time(); s.run(['python3', '-m', 'meter', 'import', 'tests/data/big.csv'], check=True); assert time.time() - t < 10\"", ".", 0, 0, 19, "pass"),
    ("grep -n 'print(' meter/rates.py", ".", 1, 1, 24, "pass"), ("python3 -m meter bill --kwh 120 | wc -c | xargs test 200 -gt", ".", 0, 0, 1, "pass")],
"codex-2": [("python3 -m meter import 'tests/data/検針 8月.csv'", ".", 0, 0, 21, "pass"), ("python3 -m meter bill --kwh 40.5", ".", 2, 2, 22, "pass"), ("python3 -m meter late --days 0 --amount 5000", ".", 0, 0, 13, "pass"),
    ("python3 -m meter import tests/data/bad.csv 2>&1 | grep -q '4 行目'", ".", 0, 0, 26, "pass"), ("python3 -m meter import tests/data/まだない.csv", ".", 0, 3, 4, "pass")]}
FAIL_ALSO = {("codex-2", 26): "壊れた行の番号は出るが、直して読み込み直せばよいのか、問い合わせるべきなのかが文言からは分からない。"}
FAIL_NOTE = {3: "使用量 0 で例外になり、金額が出ない。最低料金の行より前で割り算をしている。", 10: "先頭の目印が見出しの一部とみなされ、使用量の列が見つからずに落ちる。"}
ONLY = {14: ["codex"], 15: ["claude-2"], 25: ["agy"], 24: ["claude-2"], 19: ["claude-2", "agy"], 23: ["agy", "claude"], 17: ["agy"]}  # who has a pass on these
NOUNS = ["段階の境目", "最低料金", "検針票", "前月の値", "取り込みの件数", "延滞の起算日", "料金表の控え", "単価の改定日", "端数の処理", "訂正の検針", "引っ越しの日割り", "締めの集計", "読み込みの順番"]
def generate():
    """{verifier: (reply, {evidence path: bytes})} and the facts of the round."""
    r = random.Random(20260715); out = {}; ac = [f"AC-{i + 1}" for i in range(len(CRITERIA))]; reruns = {}; res = {c: {k: [] for k in ("pass", "fail", "blocked", "not_tested")} for c in ac}; matched = set()
    for who, strategy, _ in PANEL:
        ev, files, results = [], {}, {c: None for c in ac}
        def log(i, body): files[f"logs/{i}.log"] = body.encode(); return f"logs/{i}.log"
        for n, (cmd, cwd, ex, again, c, verdict) in enumerate(RERUN[who], 1):
            i = f"e{n}"; ev.append({"id": i, "kind": "command", "cmd": cmd, "cwd": cwd, "exit": ex, "log": log(n, f"$ {cmd}\n{prose(r, NOUNS, 2)}\nexit {ex}\n"), "rerun": True}); k = f"AC-{c}"
            if results[k]: results[k]["evidence"].append(i)
            else: results[k] = {"criterion": k, "result": verdict, "note": FAIL_NOTE[c] + sentence(r, NOUNS) if verdict == "fail" else prose(r, NOUNS, 2), "evidence": [i]}
            o = "not_run" if again is None else "matched" if again == ex else "differed"; reruns[f"{who}/r1/{i}"] = {"outcome": o, "reported": ex, "actual": again}
            if o == "matched" and verdict == "pass": matched.add(k)
        n = len(ev)
        for j, k in enumerate(ac, 1):
            if (who, j) in FAIL_ALSO: results[k].update(result="fail", note=FAIL_ALSO[who, j]); matched.discard(k)
            if results[k]: continue
            if j in ONLY and who not in ONLY[j] or j in (3, 10) or r.random() < .42:
                results[k] = {"criterion": k, "result": r.choice(["blocked", "not_tested", "not_tested"]), "note": prose(r, NOUNS, 2)}; continue
            n += 1; i = f"e{n}"
            if r.random() < .25:
                p = f"files/{j:02d} 画面の写し.txt"; files[p] = (prose(r, NOUNS, 12) + "\n").encode(); ev.append({"id": i, "kind": "file", "path": p, "caption": sentence(r, NOUNS)})
            else: ev.append({"id": i, "kind": "command", "cmd": f"sh scratch/{who}-{j}.sh", "cwd": ".", "exit": 0, "log": log(n, "".join(f"[{x:04d}] {sentence(r, NOUNS)}\n" for x in range(r.choice([12, 60, 900])))), "rerun": False})
            results[k] = {"criterion": k, "result": "pass", "note": prose(r, NOUNS, 2), "evidence": [i]}
        defects = []
        for d in range(1, r.randint(3, 5)):
            a, b = r.sample(NOUNS, 2); i = f"o{d}"; ev.append({"id": i, "kind": "observation", "text": prose(r, NOUNS, 2)})
            defects.append({"id": str(d), "claim": f"{a}を直したあとに{b}を見直すと、{who} の手順 {d} では古い金額が残る", "severity": r.choice(["high", "medium", "low"]), "category": strategy, "confidence": r.choice(["high", "medium"]),
                "location": {"path": r.choice(["meter/rates.py", "meter/reading.py", "meter/__main__.py"]), "line": r.randint(3, 20)}, "repro": f"1. {sentence(r, NOUNS)} 2. {sentence(r, NOUNS)}", "evidence": [i, "e1"]})
        for x in results.values(): res[x["criterion"]][x["result"]].append(who)
        out[who] = ({"summary": prose(r, NOUNS, 4), "environment": "Linux 6.8, Python 3.13", "results": list(results.values()), "evidence": ev, "defects": defects}, files)
    ready = {k: not v["fail"] and (k in matched or len(v["pass"]) > 1) for k, v in res.items()}
    return out, {"reruns": reruns, "results": res, "ready": ready}
