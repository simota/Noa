from build import *
import sys
import random
sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from gen import PANEL, generate
R = WS + "/fleet-desk"; VR = "/mnt/w/ws/fleet-desk"; ID = "skill-1783213200000"; S = f"{R}/.noa/reviews/{ID}"
J = lambda o: json.dumps(o, ensure_ascii=False, indent=2) + "\n"
init(R)
MOD = ["board", "shift", "driver", "vehicle", "route", "notice", "rollcall", "handover", "geo", "rest", "partner", "closing"]
r = random.Random(11)
def code(path, n, tag):
    q = random.Random(path + tag); W = ["便", "車両", "担当", "時刻", "区間", "控え", "点呼", "件数"]
    if path.endswith(".md"): return [f"- {q.choice(W)}と{q.choice(W)}を{q.choice(['確認する', '書き写す', '電話で伝える'])}({tag}{i})" for i in range(n)]
    if path.endswith(".sql"): return [f"ALTER TABLE dispatch ADD COLUMN {tag}_{i} INTEGER; -- {q.choice(W)}" for i in range(n)]
    if path.endswith(".css"): return [f".{tag}-{i} {{ margin: {q.randint(0, 24)}px; }}" for i in range(n)]
    return [f"export const {tag}{i} = (x: number) => x + {q.randint(1, 900)}; // {q.choice(W)}" for i in range(n)]
def save(rel, ls): put(R, rel, "\n".join(ls) + "\n")
def read(rel): return open(f"{R}/{rel}", encoding="utf-8").read().splitlines()
save("README.md", ["# fleet-desk", "", "配車の割り当てと点呼を扱う。"]); save(".gitignore", ["dist/", "*.log", ".env"])
old = {f"src/{m}/index.ts": 60 + 7 * i for i, m in enumerate(MOD)} | {f"src/{m}/store.ts": 90 + 5 * i for i, m in enumerate(MOD)} | {"docs/配車の流れ.md": 40, "docs/点呼 手順.md": 30, "src/legacy/print.ts": 45, "src/util/時刻.ts": 38}
for p, n in old.items(): save(p, code(p, n, "a"))
commit(R, "配車の土台"); base = git(R, "rev-parse", "HEAD")
git(R, "checkout", "-q", "-b", "feature/dispatch-board")
for p in list(old)[:22]:
    ls = read(p); at = r.randrange(5, len(ls) - 5); ls[at:at + 3] = code(p, r.randint(4, 40), "b"); save(p, ls)
commit(R, "割り当て画面の下ごしらえ")
new = {f"src/{m}/view.ts": 50 + 9 * i for i, m in enumerate(MOD)} | {f"src/{m}/rules.ts": 70 + 6 * i for i, m in enumerate(MOD[:9])} | {f"tests/{m}.test.ts": 40 + 3 * i for i, m in enumerate(MOD[:8])} | \
      {"src/board/割り当て 画面.ts": 180, "src/board/board.css": 66, "migrations/0031_dispatch.sql": 28, "docs/鍵の更新.md": 24, "docs/夜勤の引き継ぎ.md": 33}
for p, n in new.items(): save(p, code(p, n, "c"))
put(R, "docs/img/画面.png", b"\x89PNG\r\n\x1a\n" + bytes(range(256)) * 20)
git(R, "mv", "src/util/時刻.ts", "src/util/時刻と時差.ts"); git(R, "rm", "-q", "src/legacy/print.ts")
tip = commit(R, "割り当て画面")

# The previous session, captured at this commit.
put(R, ".noa/.gitignore", "*\n")
q = lambda *a: subprocess.run(["git", "-c", "core.quotePath=false", *a], cwd=R, capture_output=True, check=True, env={"PATH": os.environ["PATH"], "HOME": BOX, "GIT_CONFIG_GLOBAL": "/dev/null"}).stdout
diff = q("diff", "--no-color", "--find-renames", base); put(S, "target/diff.patch", diff)
num = {l.split("\t")[2]: l.split("\t")[:2] for l in q("diff", "--no-renames", "--numstat", base).decode().splitlines()}
KIND = {"A": "added", "M": "modified", "D": "deleted", "R": "renamed"}; files, omitted = [], []
for l in q("diff", "--find-renames", "--name-status", base).decode().splitlines():
    k, *p = l.split("\t"); path = p[-1]; e = {"path": path, "status": KIND[k[0]]}
    if k[0] == "D": files.append(e | {"lines": 0, "bytes": 0, "additions": 0, "deletions": int(num[path][1]), "digest": ""}); continue
    data = open(f"{R}/{path}", "rb").read()
    if b"\0" in data: omitted.append({"path": path, "reason": "binary or not UTF-8"}); continue
    put(S, "target/files/" + path, data)
    files.append(e | {"lines": data.count(b"\n"), "bytes": len(data), "additions": 0 if k[0] == "R" else int(num[path][0]), "deletions": 0 if k[0] == "R" else int(num[path][1]), "digest": "sha256:" + hashlib.sha256(data).hexdigest()} | ({"from": p[0]} if k[0] == "R" else {}))
put(S, "target/manifest.json", J({"label": "作業ツリー … main", "repo": VR, "files": files, "omitted": omitted, "diff_bytes": len(diff), "diff_digest": "sha256:" + hashlib.sha256(diff).hexdigest(),
    "captured_at": 1783213200000, "base_ref": "main", "base_sha": base, "merge_base": base, "head_sha": tip}))
replies, truth = generate({f["path"]: f["lines"] for f in files})
put(S, "session.json", J({"id": ID, "repo": VR, "workdir": VR, "kind": "git", "request": "割り当て画面を7月の繁忙期前に出したい。データが消える・二重になる経路を最優先で見てほしい", "max_rounds": 4, "lead": "codex",
    "reviewers": [{"id": i, "lens": l, "checklist": c} for i, l, c in PANEL], "created_at": 1783213200000}))
for p, o in replies.items():
    put(S, p, J(o)); put(S, f"briefs/{p[:2]}-{p[3:-5]}.md", f"# Review brief: {p[3:-5]}, round {p[1]} of 4\n\nWrite one JSON object to:\n{VR}/.noa/reviews/{ID}/{p}\n")
put(S, "report.md", f"# レビュー結果\n\n## 総合判定\n\n**{truth['verdict']['decision']}**\n\n{truth['verdict']['rationale']}\n\nMust fix: {', '.join(truth['verdict']['must_fix'])}\n")

# What was fixed since: some of the files the must-fix findings name, two commits and work in progress.
must = sorted({truth["findings"][i]["location"]["path"] for i in truth["verdict"]["must_fix"]}); r.shuffle(must)
def touch(p, tag): ls = read(p); at = r.randrange(1, len(ls)); ls[at:at + 2] = code(p, 5, tag); save(p, ls)
for p in must[:len(must) // 3]: touch(p, "d")
save("src/board/取り消しの記録.ts", code("undo", 44, "d")); commit(R, "レビューの指摘を反映(その1)")
for p in must[len(must) // 3:len(must) // 2]: touch(p, "e")
git(R, "rm", "-q", "src/closing/view.ts"); commit(R, "レビューの指摘を反映(その2)")
touch(must[len(must) // 2], "f"); touch("docs/夜勤の引き継ぎ.md", "f"); git(R, "add", "docs/夜勤の引き継ぎ.md")
save("tests/取り消し 記録.test.ts", code("undo-test", 31, "f")); save("dist/bundle.js", ["ignored"]); save(".env", ["TOKEN=dummy"])
