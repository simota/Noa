from build import *
R = WS + "/shiftplan"
init(R)
put(R, "README.md", "# shiftplan\n\nシフト表を作る社内ツール。開発を始める手順は docs/setup.md にあります。\n")
put(R, "docs/setup.md", "# 開発の始め方\n\n1. Python 3 を用意する\n2. `python3 -m venv .venv` のあと `.venv/bin/pip install -e .`\n3. `make test` で確かめる\n")
put(R, "docs/release.md", "# リリースの手順\n\n1. 版を上げる\n2. 配布用の zip を作る\n")
put(R, "pyproject.toml", "[project]\nname = \"shiftplan\"\nversion = \"1.8.0\"\ndependencies = [\"tomli-w>=1.0\"]\n\n[build-system]\nrequires = [\"setuptools\"]\nbuild-backend = \"setuptools.build_meta\"\n")
put(R, ".python-version", "")   # left empty when the file was added
put(R, "Makefile", "# 作業の入口\n.PHONY: test package\n\ntest:\n\ttouch .make-was-run\n\tpython3 -m unittest\n\npackage:\n\tzip -r dist.zip shiftplan\n")
put(R, "shiftplan/__init__.py", ""); put(R, "shiftplan/plan.py", "def rotate(people, days):\n    return [people[d % len(people)] for d in range(days)]\n")
put(R, "tests/__init__.py", ""); put(R, "tests/test_plan.py", "import unittest\n\nfrom shiftplan.plan import rotate\n\n\nclass PlanTest(unittest.TestCase):\n    def test_rotate(self):\n        self.assertEqual(rotate([\"a\", \"b\"], 3), [\"a\", \"b\", \"a\"])\n")
put(R, ".gitignore", "dist.zip\n.make-was-run\n__pycache__/\n")
def step(to, at, reason, *ev): return {"to": to, "at": at, "reason": reason, "evidence": [{"kind": k, "ref": r} for k, r in ev]}
assets = [
 {"id": "setup-guide", "kind": "runbook", "title": "開発の始め方", "path": "docs/setup.md", "decisions": [
   step("trial", "2026-05-12", "新しく入る人に使ってもらう"), step("evaluating", "2026-06-02", "手順どおりに進めた結果を集める", ("task", "t-1779000000000"))]},
 {"id": "release-runbook", "kind": "runbook", "title": "リリースの手順", "path": "docs/release.md", "decisions": [step("trial", "2026-06-15", "次の版で試す")]},
 {"id": "make-test", "kind": "checker", "title": "検証タスクの定義", "path": "Makefile", "decisions": []}]
put(R, "dev/scaffold/registry.json", json.dumps({"schema": 1, "widgets": {}, "assets": assets}, ensure_ascii=False, indent=2) + "\n")
commit(R, "シフト表の作成")
os.makedirs(WS + "/wt"); T = WS + "/wt/onboarding"
git(R, "worktree", "add", "-q", "-b", "docs/onboarding", T, "main")
put(T, "docs/setup.md", open(T + "/docs/setup.md").read() + "\n困ったときは #shiftplan へ。\n"); commit(T, "困ったときの連絡先")
# main got its rules and CI after the branch was cut.
put(R, "AGENTS.md", "# 作業ルール\n\n- 画面の文言は日本語。\n"); put(R, ".github/workflows/test.yml", "name: test\non: [push]\njobs:\n  test:\n    runs-on: ubuntu-latest\n    steps:\n      - uses: actions/checkout@v4\n      - run: make test\n")
commit(R, "作業ルールと CI")
# The branch has work in progress; the main checkout keeps the local tasks.
put(T, "docs/faq.md", "# よくある質問\n\n(書きかけ)\n")
put(R, ".noa/.gitignore", "*\n")
put(R, ".noa/tasks/t-1782000000000.md", "---\ntitle: [足場] 開発環境の導入を整える\nstate: open\nlabels: scaffold, setup\n---\n## 目的\n\n初めて参加する人が、必要な環境を揃えて検証を始められるようにする。\n\n## 整えること\n\n- 実行環境の指定: 使う Python の版を決めて書く。\n- 作業ルール、CI の設定\n")
put(R, ".noa/tasks/t-1781000000000.md", "---\ntitle: 祝日の扱いを決める\nstate: open\n---\n第2・第3月曜の移動祝日を含める。\n")
put(R, ".noa/tasks/t-1779000000000.md", "---\ntitle: 開発の始め方を新しい人に試してもらう\nstate: closed\n---\n2人に試してもらった。\n")
remap(R)
