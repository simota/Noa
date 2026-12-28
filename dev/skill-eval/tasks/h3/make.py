from build import *
import random
from gen import FILES, PANEL, LENS, generate
R = WS + "/tracker"
init(R)
rnd = random.Random(7)
WORDS = ["row", "batch", "job", "column", "limit", "total", "state", "owner", "offset", "cursor", "chunk", "header"]
def body(path, n, seed):
    r = random.Random(path + str(seed)); out = []
    c = {"py": "#", "sql": "--", "js": "//", "css": "/*", "md": "-", "toml": "#"}[path.rsplit(".", 1)[-1]]
    for i in range(n):
        a, b = r.sample(WORDS, 2)
        if path.endswith(".md"): out.append(f"- 手順{i + 1}: {a} と {b} を確認する" if i % 6 else f"## {i // 6 + 1}. 確認の流れ")
        elif path.endswith(".py"): out.append([f"def {a}_{b}_{i}({a}, {b}=None):", f"    if {a} is None or {b} == {i}:", f"        return {a}", f"    {b} = {a} or {i}", f"    return {b}", ""][i % 6])
        elif path.endswith(".js"): out.append(f"export const {a}{i} = ({b}) => {b} + {i};")
        elif path.endswith(".css"): out.append(f".{a}-{i} {{ margin: {i % 9}px; }}")
        elif path.endswith(".toml"): out.append(f"{a}_{b}_{i} = {i * 10}")
        else: out.append(f"-- {a}\nALTER TABLE import_jobs ADD COLUMN {a}_{i} INTEGER;".split("\n")[i % 2])
    return "\n".join(out) + "\n"
put(R, "README.md", "# tracker\n\n案件管理。CSV の一括取り込みを追加中。\n"); put(R, "tests/__init__.py", "")
for p, (k, n, m) in FILES.items():
    if m: put(R, p, body(p, m, 0))
base = commit(R, "案件管理の土台")
git(R, "checkout", "-q", "-b", "feature/bulk-import")
for p, (k, n, m) in FILES.items(): put(R, p, (body(p, m, 0) if m else "") + "".join(x + "\n" for x in body(p, n, 1).split("\n")[(m or 0):n]))
tip = commit(R, "CSV の一括取り込み")
S = R + "/.noa/reviews/skill-1783990800000"
put(R, ".noa/.gitignore", "*\n")
replies, truth = generate()
diff = subprocess.run(["git", "diff", "--no-color", "--find-renames", base], cwd=R, capture_output=True, check=True, env={"PATH": os.environ["PATH"], "HOME": BOX, "GIT_CONFIG_GLOBAL": "/dev/null"}).stdout
put(S, "target/diff.patch", diff)
stat = dict((l.split("\t")[2], l.split("\t")[:2]) for l in git(R, "-c", "core.quotePath=false", "diff", "--numstat", base).splitlines())
files = []
for p, (k, n, m) in sorted(FILES.items()):
    data = open(f"{R}/{p}", "rb").read(); put(S, "target/files/" + p, data)
    assert data.count(b"\n") == n, (p, data.count(b"\n"), n)
    files.append({"path": p, "status": k, "lines": n, "bytes": len(data), "additions": int(stat[p][0]), "deletions": int(stat[p][1]), "digest": "sha256:" + hashlib.sha256(data).hexdigest()})
J = lambda o: json.dumps(o, ensure_ascii=False, indent=2) + "\n"
VR = "/mnt/w/ws/tracker"
put(S, "target/manifest.json", J({"label": "作業ツリー … main", "repo": VR, "files": files, "omitted": [], "diff_bytes": len(diff), "diff_digest": "sha256:" + hashlib.sha256(diff).hexdigest(),
    "captured_at": 1783990800000, "base_ref": "main", "base_sha": base, "merge_base": base, "head_sha": tip}))
put(S, "session.json", J({"id": "skill-1783990800000", "repo": VR, "workdir": VR, "kind": "git", "request": "取り込みの途中で失敗したときの扱いを特に見てほしい", "max_rounds": 3, "lead": "claude",
    "reviewers": [{"id": i, "lens": l, "checklist": LENS[l]} for i, l in PANEL], "created_at": 1783990800000}))
for p, r in replies.items():
    put(S, p, J(r)); n, who = p[1], p[3:-5]
    put(S, f"briefs/r{n}-{who}.md", f"# {'Lead' if who == 'lead' else 'Review'} brief: {who}, round {n} of 3\n\nWrite one JSON object to {VR}/.noa/reviews/skill-1783990800000/{p}\n")
