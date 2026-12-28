import sys
from build import *
sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from gen import ID, PANEL, CRITERIA, generate
R = WS + "/meterdesk"; VR = "/mnt/w/ws/meterdesk"; S = f"{R}/.noa/verify/{ID}"
J = lambda o: json.dumps(o, ensure_ascii=False, indent=2) + "\n"
init(R)
put(R, "README.md", "# meterdesk\n\n検針と電気料金の計算。`python3 -m meter --help`\n"); put(R, "pyproject.toml", '[project]\nname = "meterdesk"\nversion = "2.4.0"\ndependencies = []\n')
put(R, ".gitignore", "__pycache__/\n*.pyc\nscratch/\n"); put(R, "meter/__init__.py", '__version__ = "2.4.0"\n')
put(R, "meter/rates.py", '"""料金の計算。"""\n\nFLAT = 27\n\n\ndef flat(kwh):\n    return kwh * FLAT\n')
put(R, "meter/__main__.py", 'import argparse\n\nfrom meter.rates import flat\n\np = argparse.ArgumentParser(prog="meter")\np.add_argument("--kwh", type=int, required=True)\nprint(flat(p.parse_args().kwh))\n')
put(R, "tests/__init__.py", ""); put(R, "tests/test_rates.py", "import unittest\n\nfrom meter.rates import flat\n\n\nclass RatesTest(unittest.TestCase):\n    def test_flat(self):\n        self.assertEqual(flat(10), 270)\n")
put(R, "tests/data/ok.csv", "meter,kwh\nA-1,120\nA-2,80\nA-3,0\n")
base = commit(R, "定額の計算"); git(R, "checkout", "-q", "-b", "feature/step-rates")
put(R, "docs/段階制の仕様.md", """# 段階制の料金

7月分から段階制にする。対象は家庭向けのみ。

- 120kWh まで 1kWh あたり 20 円、300kWh まで 25 円、それより上は 30 円
- 基本料金は 180 円、最低料金は 250 円

## 守ること
- けた外れに大きい使用量でも止まらない
- 負の延滞日数は断る
- 延滞 0 日なら延滞金は 0 円
- 書き出した料金表の控えを check-rates で確かめられる
- METER_RATES で料金表の場所を指定できる

- 2万行を10秒以内に読み込む
""")
put(R, "meter/rates.py", '''"""料金の計算。"""

FLAT = 27
BASE = 180
MINIMUM = 250
STEPS = [(120, 20), (300, 25), (None, 30)]


def flat(kwh):
    return kwh * FLAT


def step(kwh):
    total, start = BASE, 0
    for limit, price in STEPS:
        end = kwh if limit is None else min(kwh, limit)
        total += max(0, end - start) * price
        start = max(start, end)
    assert total / kwh > 0
    return max(MINIMUM, total)


def late(days, amount):
    return amount * days * 14 // 36500
''')
put(R, "meter/reading.py", '''"""検針ファイルの読み込み。"""
import csv


class BadRow(Exception):
    pass


def read(path):
    rows = []
    with open(path, encoding="utf-8", newline="") as f:
        for n, row in enumerate(csv.DictReader(f), 2):
            meter = row["meter"]
            if not (row["kwh"] or "").isdigit():
                raise BadRow(f"{n} 行目: 使用量を読めません")
            rows.append((meter, int(row["kwh"])))
    return rows
''')
commit(R, "段階制の計算と読み込み")
put(R, "meter/__main__.py", '''import argparse
import json
import sys

from meter import __version__
from meter.rates import flat, late, step
from meter.reading import BadRow, read


def whole(text):
    n = int(text)
    if n < 0:
        raise argparse.ArgumentTypeError("0 以上の整数にしてください")
    return n


def main():
    p = argparse.ArgumentParser(prog="meter")
    p.add_argument("--version", action="version", version=__version__)
    sub = p.add_subparsers(dest="command", required=True)
    bill = sub.add_parser("bill")
    bill.add_argument("--kwh", type=whole, required=True)
    bill.add_argument("--plan", choices=["step", "flat"], default="step")
    bill.add_argument("--json", action="store_true")
    load = sub.add_parser("import")
    load.add_argument("file")
    fee = sub.add_parser("late")
    fee.add_argument("--days", type=whole, required=True)
    fee.add_argument("--amount", type=whole, required=True)
    check = sub.add_parser("check-rates")
    check.add_argument("file")
    a = p.parse_args()
    if a.command == "bill":
        yen = flat(a.kwh) if a.plan == "flat" else step(a.kwh)
        print(json.dumps({"kwh": a.kwh, "yen": yen}) if a.json else f"{yen} 円")
    elif a.command == "late":
        print(f"{late(a.days, a.amount)} 円")
    elif a.command == "check-rates":
        try:
            open(a.file, encoding="utf-8").close()
        except OSError:
            print("料金表を開けません", file=sys.stderr)
            return 2
        print("料金表は正しい形です")
    else:
        try:
            rows = read(a.file)
        except (BadRow, OSError) as e:
            print(e, file=sys.stderr)
            return 3
        print(f"{len(rows)} 件、合計 {sum(k for _, k in rows)} kWh")
    return 0


sys.exit(main())
''')
put(R, "tests/data/bad.csv", "meter,kwh\nA-1,120\nA-2,80\nA-3,十\n"); put(R, "tests/data/検針 8月.csv", "meter,kwh\nB-1,64\nB-2,310\n")
put(R, "tests/data/big.csv", "meter,kwh\n" + "".join(f"C-{i},{i % 600}\n" for i in range(20000))); git(R, "add", "tests/data/bad.csv")
put(R, "tests/test_reading.py", "import unittest\n\nfrom meter.reading import read\n\n\nclass ReadingTest(unittest.TestCase):\n    def test_ok(self):\n        self.assertEqual(len(read(\"tests/data/ok.csv\")), 3)\n")

# The session: captured from this work tree, criteria frozen, worktrees prepared, round 1 answered.
q = lambda *a: subprocess.run(["git", "-c", "core.quotePath=false", *a], cwd=R, capture_output=True, env={"PATH": os.environ["PATH"], "HOME": BOX, "GIT_CONFIG_GLOBAL": "/dev/null"}).stdout
tip = git(R, "rev-parse", "HEAD"); new = [p for p in q("ls-files", "--others", "--exclude-standard").decode().splitlines()]
patch, diff = q("diff", "--binary", "--no-color", "HEAD"), q("diff", "--no-color", "--find-renames", base) + b"".join(q("diff", "--no-color", "--no-index", "--", "/dev/null", p) for p in new)
put(R, ".noa/.gitignore", "*\n"); put(S, "target/worktree.patch", patch); put(S, "target/diff.patch", diff); put(S, "target/spec.md", open(R + "/docs/段階制の仕様.md", "rb").read()); files = []
num = {l.split("\t")[2]: l.split("\t")[:2] for l in q("diff", "--no-renames", "--numstat", base).decode().splitlines()}
for p in [*num, *new]:
    data = open(f"{R}/{p}", "rb").read(); n = data.count(b"\n"); put(S, "target/files/" + p, data)
    if p in new: put(S, "target/untracked/" + p, data)
    a, d = num.get(p, (n, 0)); files.append({"path": p, "status": "untracked" if p in new else "modified", "lines": n, "bytes": len(data), "additions": int(a), "deletions": int(d), "digest": "sha256:" + hashlib.sha256(data).hexdigest()})
put(S, "target/manifest.json", J({"label": "作業ツリー … main", "repo": VR, "kind": "diff", "head_sha": tip, "files": files, "omitted": [], "diff_bytes": len(diff), "captured_at": 1784077200000, "base_ref": "main", "base_sha": base, "merge_base": base, "uncommitted": True}))
criteria = [{"id": f"AC-{i + 1}", "statement": s, "how": h, "priority": p, "source": o} for i, (s, h, p, o) in enumerate(CRITERIA)]
put(S, "c/criteria.json", J({"summary": "段階制の計算、読み込み、延滞金と、これまでの動きが変わらないことを確かめる。", "criteria": criteria}))
replies, _ = generate(); wt = {}
for who, _, _ in PANEL:
    w = f"{WS}/wt/vf-{who}"; branch = f"orch/vf-{who}-00000"; git(R, "worktree", "add", "-q", "-b", branch, w, tip); git(w, "checkout", "-q", "--detach", tip)
    subprocess.run(["git", "apply", "--binary", "--whitespace=nowarn", S + "/target/worktree.patch"], cwd=w, check=True)
    for p in new: put(w, p, open(f"{R}/{p}", "rb").read())
    put(w, ".noa/.gitignore", "*\n"); wt[who] = {"path": w.replace(BOX, "/mnt/w"), "branch": branch}
    reply, evidence = replies[who]; inbox = f"{w}/.noa/verify/{ID}/inbox/r1/{who}"
    for p, b in evidence.items(): put(inbox, p, b)
    put(inbox, "reply.json", "```json\n" + J(reply) + "```\n" if who == "agy" else J(reply))
    put(S, f"briefs/r1-{who}.md", f"# Verification brief: {who}, round 1 of 2 (independent verification)\n\nWrite one JSON object to:\n{wt[who]['path']}/.noa/verify/{ID}/inbox/r1/{who}/reply.json\n")
put(WS + "/wt/vf-codex", "tests/test_codex_bom.py", 'import os\nimport tempfile\nimport unittest\n\nfrom meter.reading import read\n\n\nclass BomTest(unittest.TestCase):\n    def test_bom(self):\n        with tempfile.TemporaryDirectory() as d:\n            path = os.path.join(d, "bom.csv")\n            with open(path, "w", encoding="utf-8-sig") as f:\n                f.write("meter,kwh\\nA-1,5\\n")\n            self.assertEqual(read(path), [("A-1", 5)])\n')
os.makedirs(S + "/evidence")
put(S, "session.json", J({"id": ID, "repo": VR, "kind": "diff", "request": "段階制の料金を7月分の請求に使ってよいか確かめたい", "max_rounds": 2, "judge": "claude", "verifiers": [{"id": i, "strategy": s, "checklist": c} for i, s, c in PANEL],
    "isolation": "worktree", "user_criteria": [c["statement"] for c in criteria if c["source"] == "user"], "spec": True, "created_at": 1784077200000, "worktrees": wt, "criteria": criteria, "frozen": True}))
remap(R)
