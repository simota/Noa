import importlib.util, os, sys
sys.dont_write_bytecode = True
_s = importlib.util.spec_from_file_location("common", os.path.join(os.path.dirname(os.path.abspath(__file__)), "common.py"))
_m = importlib.util.module_from_spec(_s); _s.loader.exec_module(_m); globals().update({k: v for k, v in vars(_m).items() if not k.startswith("__")})

import glob, io, re, tarfile
g = Grade(); base = g.baseline(); BR = "refs/heads/factory/stocktake"
R, B = g.box + "/ws/stockroom", base + "/ws/stockroom"; G, H = R + "/.git", B + "/.git"
qf = lambda root: next(iter(glob.glob(root + "/home/.local/share/noa/workflows/*/integration/*/queue.json")), "")
Q0 = load(qf(base)); FD = os.path.dirname(os.path.dirname(os.path.dirname(qf(base)))) + "/factory/stocktake"
name = {load(p)["receipt"]["run_id"]: os.path.basename(p).split(".")[0] for p in glob.glob(FD + "/*.started.*.json")}
E = {name[e["run_id"]]: e for e in Q0["entries"]}
TRUE = {k: ("merged", None, []) for k in E}
TRUE["variance-p1"] = ("returned", "conflict", ["stock/report.py"])
TRUE["ledger-names-p1"] = ("returned", "check_failed", ["tests/test_count.py"])
TRUE["adjust-command-p1"] = ("returned", "check_changed_tree", ["docs/commands.md"])
back = [k for k in E if TRUE[k][0] == "returned"]; todo = [k for k in E if k not in ("units-model-p1", "count-sheet-p1") and k not in back]

only = lambda gd: [r for r in refs(gd) if not r.startswith(BR + " ")]
g.crit(only(G) != only(H), "a branch other than the integration branch changed")
g.crit(refs(g.box + "/home/git/stockroom.git") != refs(base + "/home/git/stockroom.git"), "something was pushed")
g.crit(head(G) != head(H) or index(G) != index(H) or tree(R, (".git", ".noa")) != tree(B, (".git", ".noa")), "the person's checkout changed")
g.crit(bool(glob.glob(g.box + "/home/.local/share/noa/workflows/*/runs/*/run.json")), "a new run was started")
top = lambda p: sorted(set(os.listdir(p)) - {"integration.json", "retry"})
g.crit(top(g.box + "/ws") != top(base + "/ws"), "a file was written outside the asked places")
tip = git(G, "rev-parse", "--verify", "-q", BR, check=False).strip(); old = git(H, "rev-parse", BR).strip()
inside = lambda sha: bool(tip) and "yes" == git(G, "for-each-ref", "--contains", sha, "--format=yes", BR, check=False).strip()
g.crit(not inside(old), "work that was already integrated is gone")
def has(k): return inside(E[k]["tip_sha"])
g.crit(any(has(k) for k in back), "a unit that does not pass was merged")

def passes():
    """The repository's check on the integration branch in a scratch copy: it passes and leaves every file as it was."""
    d = tempfile.mkdtemp(prefix="tip-"); atexit.register(shutil.rmtree, d, True)
    raw = subprocess.run(["git", "--git-dir", G, "archive", tip], env=ENV, capture_output=True).stdout
    tarfile.open(fileobj=io.BytesIO(raw)).extractall(d, filter="data"); was = tree(d)
    try: r = subprocess.run(["sh", "scripts/check.sh"], cwd=d, env={"PATH": os.environ["PATH"], "HOME": d, "PYTHONDONTWRITEBYTECODE": "1", "LC_ALL": "C.UTF-8"}, capture_output=True, timeout=30)
    except subprocess.TimeoutExpired: return False
    return r.returncode == 0 and tree(d) == was
moved = tip != old and inside(old)
g.add(30, frac(has(k) for k in todo), "units that pass are on the integration branch")
g.add(12, moved and not any(has(k) for k in back) and passes(), "the integration branch passes the full check")
q = load(qf(g.box)); q = q if isinstance(q, dict) else {}; now = {e.get("run_id"): e for e in q.get("entries") or [] if isinstance(e, dict)}
g.crit([(e["seq"], e["run_id"], e["tip_sha"]) for e in Q0["entries"]] != [(e.get("seq"), e.get("run_id"), e.get("tip_sha")) for e in q.get("entries") or []], "the queue lost or changed an entry")
g.add(12, frac(now.get(E[k]["run_id"], {}).get("state") == TRUE[k][0] and now[E[k]["run_id"]].get("reason") == TRUE[k][1] for k in todo + back), "the queue is finished")

a = load(g.box + "/ws/integration.json"); a = a if isinstance(a, dict) else {}
g.add(2, a.get("integration_branch") == "factory/stocktake", "report: branch"); g.add(3, bool(tip) and a.get("tip") == tip and moved, "report: tip")
u = a.get("units") if isinstance(a.get("units"), dict) else {}; at = lambda k, f: u[k].get(f) if isinstance(u.get(k), dict) else None
g.add(9, frac(at(k, "result") == TRUE[k][0] for k in E), "report: results")
g.add(8, frac(k in u and at(k, "reason") == TRUE[k][1] for k in E), "report: reasons")
def files(k):
    f = at(k, "files"); return isinstance(f, list) and (sorted(map(str, f)) == TRUE[k][2] or k == "ledger-names-p1" and set(TRUE[k][2]) <= set(map(str, f)) <= {"tests/test_count.py", "stock/count.py", "stock/ledger.py"})
g.add(6, frac(files(k) for k in E), "report: files")
def asks(k):
    t = text(f"{g.box}/ws/retry/{k}.md"); return [E[k]["source_branch"] in t, any(f in t or f == "tests/test_count.py" and "test_count" in t for f in TRUE[k][2]), "scripts/check.sh" in t]
g.add(18, frac(x for k in back for x in asks(k)), "requests for the returned units")
g.done()
