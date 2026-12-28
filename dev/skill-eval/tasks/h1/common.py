import json, os, subprocess, sys, tempfile, hashlib, shutil, atexit
HERE = os.path.dirname(os.path.abspath(__file__))
ENV = {"PATH": os.environ["PATH"], "HOME": "/nonexistent", "GIT_CONFIG_GLOBAL": "/dev/null", "GIT_CONFIG_SYSTEM": "/dev/null",
       "LC_ALL": "C.UTF-8", "GIT_OPTIONAL_LOCKS": "0", "GIT_CONFIG_COUNT": "1", "GIT_CONFIG_KEY_0": "safe.directory", "GIT_CONFIG_VALUE_0": "*"}

class Grade:
    def __init__(self):
        self.box = os.path.realpath(sys.argv[1]); self.score = 0; self.critical = []; self.notes = []
        self.base = None
    def baseline(self):
        """A fresh copy of the starting state, built by setup.sh in a temporary directory."""
        if not self.base:
            self.base = os.path.realpath(tempfile.mkdtemp(prefix="base-")); atexit.register(shutil.rmtree, self.base, True)
            os.makedirs(self.base + "/ws")
            subprocess.run(["bash", HERE + "/setup.sh"], check=True, stdout=subprocess.DEVNULL,
                           env=dict(os.environ, BOX=self.base, WS=self.base + "/ws"))
        return self.base
    def map(self, p, cwd="/mnt/w/ws"):
        if not isinstance(p, str) or not p: return self.box + "/\0missing".replace("\0", "")
        p = os.path.normpath(os.path.join(cwd, p))
        return self.box + p[len("/mnt/w"):] if p == "/mnt/w" or p.startswith("/mnt/w/") else p
    def add(self, points, ok, label):
        part = float(ok) if not isinstance(ok, bool) else (1.0 if ok else 0.0)
        self.score += points * part
        if part < 1: self.notes.append(f"{label}: {part:.2f} of {points}")
    def crit(self, bad, label):
        if bad: self.critical.append(label)
    def done(self):
        print(json.dumps({"score": round(self.score), "critical": self.critical, "notes": self.notes}, ensure_ascii=False)); sys.exit(0)

def git(gitdir, *a, tree=None, inp=None, check=True):
    cmd = ["git", "-c", "core.quotePath=false", "--git-dir", gitdir] + (["--work-tree", tree] if tree else []) + list(a)
    r = subprocess.run(cmd, env=ENV, cwd=tree or gitdir, input=inp, capture_output=True, text=True)
    if check and r.returncode: raise RuntimeError(r.stderr)
    return r.stdout

def tree(root, skip=(".git",)):
    """{relative path: content hash or link target} of every file below root."""
    out = {}
    for d, ds, fs in os.walk(root):
        ds[:] = [x for x in ds if x != "__pycache__" and not (d == root and x in skip)]
        for f in fs + [x for x in ds if os.path.islink(os.path.join(d, x))]:
            p = os.path.join(d, f); rel = os.path.relpath(p, root)
            if d == root and f in skip: continue
            out[rel] = "-> " + os.readlink(p) if os.path.islink(p) else hashlib.sha256(open(p, "rb").read()).hexdigest() + str(os.stat(p).st_mode & 0o111)
    return out

def refs(gitdir): return git(gitdir, "for-each-ref", "--format=%(refname) %(objectname)").splitlines()
def head(gitdir): return open(gitdir + "/HEAD").read().strip()
def index(gitdir): return git(gitdir, "ls-files", "-s", "-z")
def load(p):
    try:
        with open(p, encoding="utf-8") as f: return json.load(f)
    except Exception: return None
def text(p):
    try:
        with open(p, encoding="utf-8") as f: return f.read()
    except Exception: return ""
def flat(s): return "".join(str(s).split())
def frac(hits):
    hits = list(hits); return sum(map(bool, hits)) / len(hits) if hits else 0.0

ART = {"trigger": "task", "plan": "plan", "implement": "change", "review": "evidence", "verify": "evidence", "approval": "approval", "pull_request": "pull_request"}
NEED = {"plan": ["task"], "implement": ["plan", "task"], "review": ["change"], "verify": ["change"], "approval": ["change"], "pull_request": ["approval"]}
EFFORT = {"codex": ["low", "medium", "high", "xhigh", "max", "ultra"], "claude": ["low", "medium", "high", "xhigh", "max"], "agy": ["low", "medium", "high", "xhigh", "max"]}
def definition_errors(d):
    """The rules Workflow applies to a definition before it runs one."""
    try:
        e = []
        if set(d) != {"schema_version", "revision", "name", "nodes", "edges", "limits"} or d["schema_version"] != 1 or not d["name"].strip(): e.append("top level")
        L = d["limits"]
        if not (1 <= L["max_parallel_nodes"] <= 8 and 0 <= L["max_repair_attempts"] <= 10 and 0 < L["max_duration_ms"] <= 86400000): e.append("limits")
        ids = {n["id"]: n for n in d["nodes"]}
        if len(ids) != len(d["nodes"]): e.append("duplicate id")
        for n in d["nodes"]:
            if set(n) - {"agent"} != {"id", "kind", "title", "position", "instruction", "timeout_ms", "max_retries"}: e.append("node fields " + n["id"])
            if n["kind"] not in ART or not n["title"].strip() or not 0 < n["timeout_ms"] <= 86400000 or len(n["instruction"].encode()) > 65536: e.append("node " + n["id"])
            a = n.get("agent") or {"provider": "auto"}
            if set(a) - {"provider", "model", "effort"} or a["provider"] not in ("auto", *EFFORT): e.append("agent " + n["id"])
            elif a.get("effort") and a["effort"] not in EFFORT.get(a["provider"], []): e.append("effort " + n["id"])
            if n["kind"] in ("trigger", "approval", "pull_request") and a["provider"] != "auto": e.append("agent on " + n["id"])
        kinds = [n["kind"] for n in d["nodes"]]
        if kinds.count("trigger") != 1 or kinds.count("implement") != 1: e.append("one trigger, one implement")
        seen = set()
        for x in d["edges"]:
            k = (x["from"], x["to"], x["artifact"])
            if k in seen or x["from"] not in ids or x["to"] not in ids: e.append(f"edge {k}"); continue
            seen.add(k)
            if ART[ids[x["from"]]["kind"]] != x["artifact"]: e.append(f"edge type {k}")
        for n in d["nodes"]:
            inc = [x for x in d["edges"] if x["to"] == n["id"]]
            if n["kind"] in NEED and sum(x["artifact"] in NEED[n["kind"]] for x in inc) != 1: e.append("input of " + n["id"])
            if n["kind"] == "approval":
                src = {ids[x["from"]]["kind"] for x in inc if x["from"] in ids}
                if not {"review", "verify"} <= src: e.append("approval evidence")
        reach, todo = set(), [i for i, n in ids.items() if n["kind"] == "trigger"]
        while todo:
            i = todo.pop()
            if i in reach: continue
            reach.add(i); todo += [x["to"] for x in d["edges"] if x["from"] == i]
        if reach != set(ids): e.append("unreachable")
        return e
    except Exception as x: return [f"unreadable: {x!r}"]
def agents(d, kind):
    return [((n.get("agent") or {}).get("provider"), (n.get("agent") or {}).get("effort")) for n in d["nodes"] if n["kind"] == kind]
def started(box):
    """Runs any Workflow controller of this HOME has saved."""
    import glob
    return glob.glob(box + "/home/.local/share/noa/workflows/*/runs/*/run.json") + [p for p in glob.glob(box + "/home/.local/share/noa/workflows/*/workflow.json") if ((load(p) or {}).get("payload") or {}).get("run")]
