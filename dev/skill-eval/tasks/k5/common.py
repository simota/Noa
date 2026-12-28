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
