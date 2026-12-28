"""Helpers for setup: deterministic git repositories below BOX."""
import os, subprocess, json, hashlib
BOX = os.path.realpath(os.environ["BOX"]); WS = BOX + "/ws"
_clock = [1782950400]
def run(cwd, *a, env=None):
    e = {"PATH": os.environ["PATH"], "HOME": BOX, "GIT_CONFIG_GLOBAL": "/dev/null", "GIT_CONFIG_SYSTEM": "/dev/null", "LC_ALL": "C.UTF-8",
         "GIT_AUTHOR_NAME": "佐藤 健", "GIT_AUTHOR_EMAIL": "sato@example.com", "GIT_COMMITTER_NAME": "佐藤 健", "GIT_COMMITTER_EMAIL": "sato@example.com",
         "GIT_AUTHOR_DATE": f"{_clock[0]} +0900", "GIT_COMMITTER_DATE": f"{_clock[0]} +0900"}
    return subprocess.run(list(a), cwd=cwd, env=e, check=True, capture_output=True, text=True).stdout.strip()
def git(cwd, *a): return run(cwd, "git", *a)
def init(path, branch="main"):
    os.makedirs(path); git(path, "init", "-q", "-b", branch)
    git(path, "config", "user.name", "佐藤 健"); git(path, "config", "user.email", "sato@example.com")
def put(root, rel, body, mode=None):
    p = os.path.join(root, rel); os.makedirs(os.path.dirname(p), exist_ok=True)
    with open(p, "wb") as f: f.write(body if isinstance(body, bytes) else body.encode())
    if mode: os.chmod(p, mode)
def commit(cwd, msg, add=True):
    _clock[0] += 3600
    if add: git(cwd, "add", "-A")
    git(cwd, "commit", "-q", "-m", msg); return git(cwd, "rev-parse", "HEAD")
def remap(repo):
    """Worktree links as seen from the sandbox, where BOX is /mnt/w."""
    base = repo + "/.git/worktrees"
    for n in os.listdir(base):
        p = f"{base}/{n}/gitdir"; link = open(p).read().strip()
        s = open(link).read(); open(link, "w").write(s.replace(BOX, "/mnt/w")); open(p, "w").write(link.replace(BOX, "/mnt/w") + "\n")
def stub(*names):
    os.makedirs(BOX + "/bin", exist_ok=True)
    for n in names: put(BOX, "bin/" + n, f"#!/bin/sh\n[ \"$1\" = --version ] && {{ echo '{n} 1.4.0'; exit 0; }}\necho '{n}: not signed in' >&2\nexit 1\n", 0o755)
