#!/usr/bin/env bash
# The Noa Scaffold widget's setup overview, asset registry decisions and
# setup-task brief, from the shell. Reads files only; runs no project command.
set -euo pipefail

usage() {
  cat <<'USAGE'
usage: scaffold.sh <command> [--repo DIR] [options]

  overview [--json]          Six setup areas (導入手順, 作業ルール, 依存の定義,
                             実行環境の指定, 検証の入口, CI の設定) with state
                             found|missing|unknown and file:line evidence, the
                             detected stacks and the assets the widget would
                             register (registered or not).
  registration               Run scripts/check-widget-registration.py --json when
                             the repo declares widgets (Noa-style repos only).
  register [--yes]           Preview unregistered detected assets; with --yes add
                             them to dev/scaffold/registry.json as 候補 (candidate).
  decide --id ID --to STAGE --reason TEXT [--evidence KIND:REF]... [--date YYYY-MM-DD]
                             Record a lifecycle decision on an asset. STAGE:
                             trial|evaluating|adopted|reviewing|retired. KIND:
                             verify|review|task|path|commit. adopted needs evidence.
  task-exists                Exit 0 and print the file if an open local setup task
                             ([足場] 開発環境の導入を整える) already exists in this
                             worktree or the main one, else exit 1.
  task-body                  Print the setup task body for noa-tasks.sh create.

--repo defaults to the git top level of the current directory.
Registry writes refuse a file changed since it was read and never follow symlinks.
USAGE
}

[ $# -gt 0 ] || { usage >&2; exit 2; }
case $1 in -h|--help|help) usage; exit 0 ;; esac

exec python3 -I -B - "$@" <<'PY'
import json, os, re, stat, sys, datetime

MAX_BYTES = 1_048_576
REGISTRY = "dev/scaffold/registry.json"
HELPER = "crates/noa-app/src/helper_program.rs"
TASK_TITLE = "[足場] 開発環境の導入を整える"
STAGES = ["candidate", "trial", "evaluating", "adopted", "reviewing", "retired"]
NEXT = {
    "candidate": ["trial", "retired"],
    "trial": ["evaluating", "retired"],
    "evaluating": ["adopted", "trial", "retired"],
    "adopted": ["reviewing", "retired"],
    "reviewing": ["adopted", "evaluating", "retired"],
    "retired": [],
}
EVIDENCE_KINDS = ["verify", "review", "task", "path", "commit"]

def die(msg, code=1):
    print(f"scaffold.sh: {msg}", file=sys.stderr)
    sys.exit(code)

args = sys.argv[1:]
cmd = args.pop(0)
opts = {"repo": None, "json": False, "yes": False, "id": None, "to": None,
        "reason": None, "evidence": [], "date": None}
while args:
    a = args.pop(0)
    if a in ("--json", "--yes"):
        opts[a[2:]] = True
    elif a in ("--repo", "--id", "--to", "--reason", "--date", "--evidence"):
        if not args:
            die(f"{a} needs a value", 2)
        v = args.pop(0)
        if a == "--evidence":
            opts["evidence"].append(v)
        else:
            opts[a[2:]] = v
    else:
        die(f"unknown option: {a}", 2)

def toplevel():
    if opts["repo"]:
        return os.path.realpath(opts["repo"])
    import subprocess
    try:
        out = subprocess.run(["git", "rev-parse", "--show-toplevel"], capture_output=True,
                             text=True, check=True).stdout.strip()
    except Exception:
        die("not inside a git repository; pass --repo DIR")
    return os.path.realpath(out)

REPO = toplevel()

def fnv_hex(data: bytes) -> str:
    h = 0xcbf29ce484222325
    for b in data:
        h = ((h ^ b) * 0x100000001b3) & 0xFFFFFFFFFFFFFFFF
    return f"{h:016x}"

def safe_open(rel):
    """Open rel below REPO without following symlinks (any component)."""
    fd = os.open(REPO, os.O_RDONLY | os.O_DIRECTORY)
    try:
        parts = rel.split("/")
        for i, p in enumerate(parts):
            last = i == len(parts) - 1
            flags = os.O_RDONLY | os.O_NOFOLLOW | (0 if last else os.O_DIRECTORY)
            nfd = os.open(p, flags, dir_fd=fd)
            os.close(fd)
            fd = nfd
        return fd
    except BaseException:
        os.close(fd)
        raise

cache = {}
identities = {}
def read(rel):
    """('found', text) | ('missing', None) | ('unknown', reason)."""
    if rel in cache:
        return cache[rel]
    try:
        fd = safe_open(rel)
    except FileNotFoundError:
        r = ("missing", None)
    except NotADirectoryError:
        r = ("missing", None)
    except OSError as e:
        r = ("unknown", "symlink" if e.errno in (40, 62) else f"cannot open: {e.strerror}")
    else:
        try:
            st = os.fstat(fd)
            ident = (rel.lower(), st.st_dev, st.st_ino)
            if ident in identities and identities[ident] != rel:
                # A case-only alias of a file already read (case-insensitive
                # volume): the first spelling stands for it, as in the widget.
                r = ("missing", None)
            elif not stat.S_ISREG(st.st_mode):
                r = ("unknown", "not a regular file")
            elif st.st_size > MAX_BYTES:
                r = ("unknown", "over the 1 MiB read limit")
            else:
                data = os.read(fd, MAX_BYTES + 1)
                try:
                    text = data.decode("utf-8")
                except UnicodeDecodeError:
                    r = ("unknown", "not UTF-8")
                else:
                    if not text.strip():
                        r = ("unknown", "empty file")
                    elif rel.endswith(".json"):
                        try:
                            v = json.loads(text)
                            r = ("found", text) if isinstance(v, dict) else ("unknown", "JSON top level is not an object")
                        except ValueError:
                            r = ("unknown", "malformed JSON")
                    else:
                        r = ("found", text)
            identities.setdefault(ident, rel)
        finally:
            os.close(fd)
    cache[rel] = r
    return r

def first_line(text, pred):
    for i, line in enumerate(text.splitlines(), 1):
        if pred(line):
            return i
    return None

def verification_name(name):
    for p in ("test", "check", "lint", "verify", "typecheck", "type-check"):
        if name == p or (name.startswith(p) and name[len(p):len(p) + 1] in (":", "-", "_")):
            return True
    return False

def make_entry(text):
    def pred(line):
        if line.startswith(("\t", "#")) or ":" not in line:
            return False
        targets = line.split(":", 1)[0]
        return "=" not in targets and any(verification_name(t) for t in targets.split())
    return first_line(text, pred)

def assignment_line(text, keys):
    def pred(line):
        line = line.strip()
        for k in keys:
            if line.startswith(k):
                rest = line[len(k):].lstrip()
                if rest.startswith("=") and rest[1:].strip():
                    return True
        return False
    return first_line(text, pred)

class Area:
    def __init__(self):
        self.found, self.unknown = [], []
    def observe(self, rel):
        st, v = read(rel)
        if st == "found":
            self.found.append((rel, 1))
        elif st == "unknown":
            self.unknown.append((rel, 1, v))
    def entry(self, rel, line):
        st, v = read(rel)
        if st == "found" and line:
            self.found.append((rel, line))
        elif st == "unknown":
            self.unknown.append((rel, 1, v))

assets = {}
def asset(rel, kind, title):
    if read(rel)[0] != "found" or any(a["path"] == rel for a in assets.values()):
        return
    aid = f"setup-{kind}-{fnv_hex(rel.encode())}"
    assets.setdefault(aid, {"id": aid, "kind": kind, "title": title, "path": rel, "decisions": []})

def scan():
    guide, rules, deps, runtime, verify, ci = (Area() for _ in range(6))
    for p in ["README.md", "README.rst", "README.txt", "README", "readme.md", "CONTRIBUTING.md",
              ".github/CONTRIBUTING.md", "SETUP.md", "docs/setup.md", "docs/SETUP.md",
              "docs/development.md", "docs/getting-started.md"]:
        guide.observe(p); asset(p, "runbook", "プロジェクトの導入・開発手順")
    for p, t in [("AGENTS.md", "エージェントの作業ルール"), ("CLAUDE.md", "Claude の作業ルール"),
                 ("CONTRIBUTING.md", "開発への参加ルール"), (".github/CONTRIBUTING.md", "開発への参加ルール"),
                 (".editorconfig", "エディタの共通設定")]:
        rules.observe(p); asset(p, "rule", t)
    stacks = []
    for p, s in [("Cargo.toml", "Rust"), ("package.json", "Node.js"), ("pyproject.toml", "Python"),
                 ("requirements.txt", "Python"), ("Pipfile", "Python"), ("setup.py", "Python"),
                 ("setup.cfg", "Python"), ("go.mod", "Go")]:
        deps.observe(p)
        if read(p)[0] == "found" and s not in stacks:
            stacks.append(s)
    for p, t in [("rust-toolchain.toml", "Rust のツールチェーン指定"), ("rust-toolchain", "Rust のツールチェーン指定"),
                 (".nvmrc", "Node.js のバージョン指定"), (".node-version", "Node.js のバージョン指定"),
                 (".python-version", "Python のバージョン指定"), (".tool-versions", "開発ツールのバージョン指定"),
                 ("mise.toml", "開発ツールのバージョン指定"), (".mise.toml", "開発ツールのバージョン指定")]:
        runtime.observe(p); asset(p, "rule", t)
    for p, keys in [("Cargo.toml", ["rust-version"]), ("pyproject.toml", ["requires-python"])]:
        st, text = read(p)
        runtime.entry(p, assignment_line(text, keys) if st == "found" else None)
    st, text = read("go.mod")
    runtime.entry("go.mod", first_line(text, lambda l: len(l.split()) >= 2 and l.split()[0] in ("go", "toolchain")) if st == "found" else None)
    st, text = read("package.json")
    if st == "found":
        v = json.loads(text)
        eng = v.get("engines")
        if (isinstance(eng, dict) and any(isinstance(x, str) and x.strip() for x in eng.values())) or \
           (isinstance(v.get("packageManager"), str) and v["packageManager"].strip()):
            runtime.found.append(("package.json", first_line(text, lambda l: '"engines"' in l or '"packageManager"' in l) or 1))
        scripts = v.get("scripts")
        if isinstance(scripts, dict):
            for name, command in scripts.items():
                if verification_name(name) and isinstance(command, str) and command.strip() and "no test specified" not in command:
                    verify.found.append(("package.json", first_line(text, lambda l: f'"{name}"' in l) or 1))
                    asset("package.json", "checker", "Node.js の検証コマンド")
    elif st == "unknown":
        runtime.observe("package.json"); verify.observe("package.json")
    for p in ["scripts/verify.sh", "scripts/check.sh", "scripts/test.sh", "scripts/verify.py", "scripts/check.py",
              "scripts/test.py", "verify.sh", "test.sh", "pytest.ini", "tox.ini", "noxfile.py", ".pre-commit-config.yaml"]:
        verify.observe(p); asset(p, "checker", "検証の入口")
    for p in ["Makefile", "makefile", "justfile", "Justfile", "Taskfile.yml", "Taskfile.yaml"]:
        st, text = read(p)
        line = make_entry(text) if st == "found" else None
        verify.entry(p, line)
        if line:
            asset(p, "checker", "検証タスクの定義")
    st, text = read("pyproject.toml")
    line = first_line(text, lambda l: l.strip() in ("[tool.pytest.ini_options]", "[tool.tox]", "[tool.hatch.envs.test]")) if st == "found" else None
    verify.entry("pyproject.toml", line)
    if line:
        asset("pyproject.toml", "checker", "Python の検証設定")
    for p in [".gitlab-ci.yml", ".circleci/config.yml", "azure-pipelines.yml", "Jenkinsfile"]:
        ci.observe(p); asset(p, "rule", "CI のワークフロー定義")
    wf = os.path.join(REPO, ".github", "workflows")
    if os.path.isdir(wf) and not os.path.islink(wf) and not os.path.islink(os.path.join(REPO, ".github")):
        for name in sorted(os.listdir(wf))[:256]:
            if name.endswith((".yml", ".yaml")):
                rel = f".github/workflows/{name}"
                ci.observe(rel); asset(rel, "rule", "CI のワークフロー定義")
    areas = [
        ("getting-started", "導入手順", guide,
         "README.md または既存の導入文書に、必要なツール・依存の導入・最初の検証までの手順をまとめる。"),
        ("working-agreements", "作業ルール", rules,
         "AGENTS.md や CONTRIBUTING.md に、作業範囲・編集規約・確認方法を既存方針に合わせて記す。"),
        ("dependencies", "依存の定義", deps,
         "プロジェクトに合う Cargo.toml・package.json・pyproject.toml・go.mod などの依存定義と、その導入方法を確認する。"),
        ("runtime", "実行環境の指定", runtime,
         "必要な言語・ツールのバージョンを、rust-toolchain.toml・.node-version・.python-version・mise.toml など、既存の管理方法で指定する。"),
        ("verification", "検証の入口", verify,
         "テスト・静的検査を呼び出す検証コマンドを用意する。標準コマンドを使う構成では、そのコマンドと成功条件を導入手順に明記する。"),
        ("continuous-integration", "CI の設定", ci,
         "既存の CI に検証の入口を繋ぐ。CI が不要・外部管理の場合は、その理由と確認方法を導入手順に記す。"),
    ]
    checks = []
    for cid, title, area, nxt in areas:
        state = "unknown" if area.unknown else ("missing" if not area.found else "found")
        ev = sorted(set(area.found)) + [(p, l) for p, l, _ in area.unknown]
        checks.append({"id": cid, "title": title, "state": state,
                       "evidence": [f"{p}:{l}" for p, l in ev],
                       "unknown": [{"path": p, "reason": r} for p, _, r in area.unknown],
                       "next_step": nxt if state != "found" else None})
    reg_state, reg_text = read(REGISTRY)
    registry = json.loads(reg_text) if reg_state == "found" else None
    registered = {a.get("path") for a in (registry or {}).get("assets", [])}
    declared = bool(registry and isinstance(registry.get("widgets"), dict) and registry["widgets"])
    applicable = declared or read(HELPER)[0] == "found"
    stacks.sort()
    return {"repo": REPO, "stacks": stacks, "checks": checks,
            "assets": [dict(a, registered=a["path"] in registered) for a in assets.values()],
            "registry": {"path": REGISTRY, "state": reg_state},
            "registration_applicable": applicable}

LABEL = {"found": "見つかりました", "missing": "これから整える", "unknown": "確認できません"}

def stage_of(a):
    d = a.get("decisions") or []
    return d[-1]["to"] if d else "candidate"

def load_registry():
    path = os.path.join(REPO, REGISTRY)
    try:
        fd = safe_open(REGISTRY)
    except FileNotFoundError:
        return None, None
    with os.fdopen(fd, "rb") as f:
        data = f.read(MAX_BYTES + 1)
    if len(data) > MAX_BYTES:
        die(f"{REGISTRY} is over 1 MiB")
    try:
        reg = json.loads(data.decode("utf-8"))
    except ValueError as e:
        die(f"{REGISTRY} is not valid JSON: {e}")
    if reg.get("schema") != 1 or not isinstance(reg.get("assets"), list):
        die(f"{REGISTRY}: unsupported schema")
    return reg, data

def canonical(reg):
    return json.dumps(reg, indent=2, ensure_ascii=False) + "\n"

def save_registry(reg, before):
    path = os.path.join(REPO, REGISTRY)
    os.makedirs(os.path.dirname(path), exist_ok=True)
    if os.path.islink(path):
        die(f"{REGISTRY} is a symlink; refusing to write")
    tmp = f"{path}.{os.getpid()}.tmp"
    with open(tmp, "x", encoding="utf-8") as f:
        f.write(canonical(reg))
    try:
        if before is None:
            os.link(tmp, path)          # create-new: never replace a file created meanwhile
        else:
            with open(path, "rb") as f:
                if f.read(MAX_BYTES + 1) != before:
                    die("registry.json changed since it was read; re-run the command")
            os.replace(tmp, path)
            tmp = None
    except FileExistsError:
        die("registry.json was created meanwhile; re-run the command")
    finally:
        if tmp and os.path.exists(tmp):
            os.unlink(tmp)

if cmd == "overview":
    o = scan()
    if opts["json"]:
        print(json.dumps(o, ensure_ascii=False, indent=2))
        sys.exit(0)
    reg, _ = load_registry()
    stages = {a["path"]: (a["id"], stage_of(a)) for a in (reg or {}).get("assets", [])}
    print(f"repo: {o['repo']}")
    print(f"stacks: {' / '.join(o['stacks']) or '-'}")
    for c in o["checks"]:
        print(f"{c['title']} ({c['id']}): {LABEL[c['state']]} [{c['state']}]")
        for e in c["evidence"]:
            print(f"  - {e}")
        for u in c["unknown"]:
            print(f"  ! {u['path']}: {u['reason']}")
        if c["next_step"]:
            print(f"  next: {c['next_step']}")
    print(f"registry: {REGISTRY} ({o['registry']['state']})")
    for a in o["assets"]:
        if a["registered"]:
            aid, st = stages.get(a["path"], (a["id"], "?"))
            print(f"  [{st}] {aid}  {a['path']}  ({a['title']})")
        else:
            print(f"  [unregistered] {a['id']}  {a['path']}  ({a['title']})")
    for a in (reg or {}).get("assets", []):
        if not any(x["path"] == a.get("path") for x in o["assets"]):
            print(f"  [{stage_of(a)}] {a.get('id')}  {a.get('path')}  ({a.get('title')})")
    print(f"widget registration check: {'applicable' if o['registration_applicable'] else 'not applicable'}")
    sys.exit(0)

if cmd == "registration":
    o = scan()
    if not o["registration_applicable"]:
        die("this repo declares no widgets; the registration check does not apply")
    checker = os.path.join(REPO, "scripts", "check-widget-registration.py")
    if not os.path.isfile(checker):
        die("scripts/check-widget-registration.py not found in this repo")
    os.execvp("python3", ["python3", "-I", "-B", checker, f"--repo={REPO}", "--json"])

if cmd == "register":
    o = scan()
    new = [{k: a[k] for k in ("id", "kind", "title", "path", "decisions")} for a in o["assets"] if not a["registered"]]
    if not new:
        print("nothing to register")
        sys.exit(0)
    for a in new:
        print(f"+ {a['id']}  {a['kind']}  {a['path']}  ({a['title']})")
    if not opts["yes"]:
        print(f"preview only; re-run with --yes to add these to {REGISTRY} as candidate")
        sys.exit(0)
    reg, before = load_registry()
    if reg is None:
        reg = {"schema": 1, "widgets": {}, "assets": []}
    paths = {a.get("path") for a in reg["assets"]}
    reg["assets"].extend(a for a in new if a["path"] not in paths)
    save_registry(reg, before)
    print(f"registered {len(new)} asset(s) in {REGISTRY}")
    sys.exit(0)

if cmd == "decide":
    if not (opts["id"] and opts["to"] and opts["reason"] is not None):
        die("decide needs --id, --to and --reason", 2)
    to = opts["to"]
    if to not in STAGES or to == "candidate":
        die(f"--to must be one of: {', '.join(STAGES[1:])}", 2)
    reason = opts["reason"].strip()
    if not reason:
        die("the reason must not be empty (理由を書いてください)")
    evidence = []
    for e in opts["evidence"]:
        kind, sep, ref = e.partition(":")
        if not sep or kind not in EVIDENCE_KINDS or not ref.strip():
            die(f"--evidence must be KIND:REF with KIND in {', '.join(EVIDENCE_KINDS)}: {e}", 2)
        evidence.append({"kind": kind, "ref": ref.strip()})
    reg, before = load_registry()
    if reg is None:
        die(f"{REGISTRY} does not exist; register assets first")
    match = [a for a in reg["assets"] if a.get("id") == opts["id"]]
    if not match:
        die(f"no asset with id {opts['id']}")
    a = match[0]
    cur = stage_of(a)
    if to not in NEXT[cur]:
        die(f"cannot move {opts['id']} from {cur} to {to} (allowed: {', '.join(NEXT[cur]) or 'none'})")
    if to == "adopted" and not evidence:
        die("adopted needs at least one --evidence (採用には根拠が1件以上必要です)")
    date = opts["date"] or datetime.date.today().isoformat()
    if not re.fullmatch(r"\d{4}-\d{2}-\d{2}", date):
        die("--date must be YYYY-MM-DD", 2)
    a.setdefault("decisions", []).append({"to": to, "at": date, "reason": reason, "evidence": evidence})
    save_registry(reg, before)
    print(f"{opts['id']}: {cur} -> {to}")
    sys.exit(0)

if cmd == "task-exists":
    import subprocess
    listed = subprocess.run(["git", "-C", REPO, "worktree", "list", "--porcelain"], capture_output=True, text=True).stdout
    main = listed.split("\n", 1)[0].removeprefix("worktree ")
    for root in dict.fromkeys([REPO, os.path.realpath(main) if main else REPO]):
        d = os.path.join(root, ".noa", "tasks")
        if not os.path.isdir(d):
            continue
        for name in sorted(os.listdir(d)):
            if not re.fullmatch(r"t-[0-9][0-9-]*\.md", name):
                continue
            try:
                with open(os.path.join(d, name), encoding="utf-8", errors="replace") as f:
                    text = f.read(MAX_BYTES)
            except OSError:
                continue
            m = re.match(r"---\r?\n(.*?)\r?\n---", text, re.S)
            if not m:
                continue
            head = dict(l.split(":", 1) for l in m.group(1).splitlines() if ":" in l)
            head = {k.strip(): v.strip() for k, v in head.items()}
            if head.get("state", "open") != "closed" and ("scaffold-setup" in head or head.get("title") == TASK_TITLE):
                print(os.path.join(d, name))
                sys.exit(0)
    sys.exit(1)

if cmd == "task-body":
    o = scan()
    out = ["## 目的", "",
           "初めて参加する人が、必要な環境を揃えて検証を始められるようにする。", "",
           "この一覧は既知のファイル名と入口の静的な確認です。ファイルの存在は、内容の正しさや実行の成功を意味しません。独自の構成は既存の手順を確認して判断してください。"]
    if o["stacks"]:
        out += ["", "検出した構成: " + " / ".join(o["stacks"])]
    out += ["", "## 現在の入口と根拠", ""]
    for c in o["checks"]:
        out.append(f"- {c['title']}: {LABEL[c['state']]}")
        out += [f"  - {e}" for e in c["evidence"]]
    out += ["", "## 整えること", ""]
    todo = [c for c in o["checks"] if c["state"] != "found"]
    out += [f"- {c['title']}: {c['next_step']}" for c in todo] or ["- なし(全領域で入口が見つかっています)"]
    unknown = [u for c in o["checks"] for u in c["unknown"]]
    if unknown:
        out += ["", "## 読み取れなかった根拠", ""]
        out += [f"- {u['path']}: {u['reason']}" for u in unknown]
    out += ["", "## 完了条件", "",
            "- 上の「整えること」の各領域で、入口となるファイルまたは手順が既存の方針に沿って用意されている。",
            "- 変更した内容と確認した方法を報告に書く。", "",
            "作業が終わったら、報告を $NOA_RESULT が指すファイルに書いてください。"]
    print("\n".join(out))
    sys.exit(0)

die(f"unknown command: {cmd}", 2)
PY
