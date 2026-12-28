from build import *
R = WS + "/billing"
init(R)
put(R, "README.md", "# billing\n\n請求書の計算と発行。テストは `python3 -m unittest`、全体の確認は `make check`。\n")
put(R, "Makefile", "check:\n\tpython3 -m compileall -q billing\n\tpython3 -m unittest\n")
put(R, "billing/__init__.py", "")
put(R, "billing/tax.py", "def tax_for(amount, rate):\n    return int(round(amount * rate))\n")
put(R, "billing/invoice.py", "from billing.tax import tax_for\n\n\ndef total(lines, rate=0.1):\n    \"\"\"lines: [(単価, 数量)]\"\"\"\n    return sum(price * count + tax_for(price * count, rate) for price, count in lines)\n")
put(R, "billing/ledger.py", "def post(total):\n    return {\"debit\": total, \"credit\": total}\n")
put(R, "tests/__init__.py", ""); put(R, "tests/test_invoice.py", "import unittest\n\nfrom billing.invoice import total\n\n\nclass InvoiceTest(unittest.TestCase):\n    def test_one_line(self):\n        self.assertEqual(total([(1000, 2)]), 2200)\n")
put(R, "docs/requests/invoice-rounding.md", """# 請求書の消費税の端数処理

## 困っていること

消費税を明細行ごとに丸めているため、行数の多い請求書で合計が数円ずれる。取引先から毎月2〜3件の指摘がある。

## 決まったこと

- 消費税は請求書ごと・税率ごとに合計してから1回だけ計算し、1円未満は切り捨てる
- 金額の計算に浮動小数点を使わない(`decimal` か整数で計算する)
- 変えるのは `billing/invoice.py` と `billing/tax.py`。テストは `tests/test_rounding.py` に足す
- `billing/ledger.py` は会計側と取り決めがあるので変えない
- `total(lines, rate)` の呼び出し方は変えない

## 確認の仕方

- `python3 -m unittest tests.test_rounding` が通る。333円×1個を3行、税率10%で合計が 1098 円になる例を入れる
- 今あるテストも含めて `make check` が通る
""")
commit(R, "請求の計算")
git(R, "branch", "release/2026-06")
def node(i, kind, title, x, y, text, minutes, retries=2, agent=None):
    n = {"id": i, "kind": kind, "title": title, "position": {"x": x, "y": y}, "instruction": text, "timeout_ms": minutes * 60000, "max_retries": retries}
    if agent: n["agent"] = agent
    return n
A = lambda p, e: {"provider": p, "effort": e}
definition = {"schema_version": 1, "revision": 7, "name": "請求チームの標準フロー", "nodes": [
    node("task", "trigger", "依頼", 32.0, 48.0, "", 30),
    node("plan", "plan", "影響調査と計画", 284.0, 48.0, "金額に触る変更は、影響する帳票(請求書・売上台帳・月次集計)を先に列挙する。桁あふれと端数の扱いを必ず計画に書く。", 40, 2, A("claude", "high")),
    node("implement", "implement", "実装", 536.0, 48.0, "金額は整数の円で扱う。テストは境界値(0円、1円、上限の999,999,999円)を含める。コミットの件名は「請求: 」で始める。", 100, 1, A("codex", "medium")),
    node("review", "review", "計算レビュー", 284.0, 260.0, "計算式を手計算の例3つで確かめる。端数処理が仕様と違うものは重大とする。", 45, 2, A("claude", "medium")),
    node("audit", "review", "監査レビュー", 32.0, 260.0, "監査の観点で見る。金額の変更履歴が追えること、過去に発行した請求書の再計算で金額が変わらないかを確認する。", 45, 2, A("claude", "high")),
    node("verify", "verify", "検証", 536.0, 260.0, "fixtures の過去3か月分に相当する件数でも時間内に終わることを確かめる。結果の数字は報告に表で残す。", 50, 3, A("codex", "low")),
    node("approval", "approval", "承認", 284.0, 472.0, "経理の担当者が結果の表を読める状態で止める。", 600),
    node("pr", "pull_request", "PR作成", 536.0, 472.0, "", 30)],
  "edges": [{"from": f, "to": t, "artifact": k} for f, t, k in [("task", "plan", "task"), ("plan", "implement", "plan"), ("implement", "review", "change"),
    ("implement", "audit", "change"), ("implement", "verify", "change"), ("implement", "approval", "change"), ("review", "approval", "evidence"),
    ("audit", "approval", "evidence"), ("verify", "approval", "evidence"), ("approval", "pr", "approval")]],
  "limits": {"max_repair_attempts": 4, "max_duration_ms": 36000000, "max_parallel_nodes": 3, "max_cost_microusd": None, "allow_unknown_cost": True}}
payload = {"schema_version": 1, "version": 7, "definition": definition, "run": None}
enc = json.dumps(payload, ensure_ascii=False, separators=(",", ":")).encode()
root = BOX + "/home/.local/share/noa/workflows/" + hashlib.sha256(b"/mnt/w/ws/billing").hexdigest()
os.makedirs(root, mode=0o700)
put(root, "workflow.json", json.dumps({"payload": payload, "checksum": hashlib.sha256(enc).hexdigest()}, ensure_ascii=False, indent=2), 0o600)
stub("codex", "agy")
