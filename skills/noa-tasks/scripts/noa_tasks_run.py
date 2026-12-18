"""Run launch, Workflow handoff and workspace reads for noa-tasks.sh.

Called by noa-tasks.sh (start, handoff, props); not meant to be run on its
own. Mirrors widgets/tasks: the run brief (runs.rs `brief`), the run log
(`<data>/noa/tasks/<repo-key>/runs.jsonl`, store.rs/runs.rs), the change base
(`links.jsonl`, task_links.rs), the worktree (worktree.rs), prepare_workdir
(store.rs) and the Workflow handoff (workflow_links.rs). Writes to the logs
take the same flock(2) locks the widget takes.
"""

import contextlib
import fcntl
import json
import os
import shutil
import subprocess
import sys
import time

MAX_TASK_BYTES = 1024 * 1024
START_TIMEOUT_MS = 90_000
AGENTS = ("claude", "codex", "agy")
TIERS = ("light", "standard", "deep")


def die(message, code=1):
    print(f"error: {message}", file=sys.stderr)
    sys.exit(code)


def now_ms():
    return time.time_ns() // 1_000_000


def git_env():
    return {k: v for k, v in os.environ.items() if not k.startswith("GIT_")}


def git(cwd, *args, check=True):
    proc = subprocess.run(
        ["git", "-C", cwd, *args],
        env=git_env(),
        stdin=subprocess.DEVNULL,
        capture_output=True,
        text=True,
    )
    if check and proc.returncode != 0:
        die(f"git {' '.join(args)}: {proc.stderr.strip()}")
    return proc


def main_worktree(cwd):
    out = git(cwd, "worktree", "list", "--porcelain", "-z").stdout
    for field in out.split("\0"):
        if field.startswith("worktree "):
            return field[len("worktree "):]
    die("git worktree list returned no worktree")


def resolve_repo(use_main, cwd):
    if use_main:
        return main_worktree(cwd)
    return git(cwd, "rev-parse", "--show-toplevel").stdout.strip()


def data_dir():
    if sys.platform == "darwin":
        return os.path.join(os.path.expanduser("~"), "Library", "Application Support")
    xdg = os.environ.get("XDG_DATA_HOME", "")
    if os.path.isabs(xdg):
        return xdg
    return os.path.join(os.path.expanduser("~"), ".local", "share")


def fnv1a64(data):
    h = 0xCBF29CE484222325
    for b in data:
        h = ((h ^ b) * 0x100000001B3) & 0xFFFFFFFFFFFFFFFF
    return h


def repo_key(repo):
    repo = os.path.normpath(repo) if repo != "/" else repo
    name = os.path.basename(repo) or "repo"
    return f"{name}-{fnv1a64(os.fsencode(repo)):016x}"


def key_dir(repo):
    return os.path.join(data_dir(), "noa", "tasks", repo_key(repo))


@contextlib.contextmanager
def log_lock(log):
    """Holds `<log>.lock` (flock) until the block ends, as the widget does."""
    os.makedirs(os.path.dirname(log), exist_ok=True)
    lock_fd = os.open(log + ".lock", os.O_RDWR | os.O_CREAT | os.O_NOFOLLOW, 0o644)
    try:
        fcntl.flock(lock_fd, fcntl.LOCK_EX)
        yield
    finally:
        os.close(lock_fd)


def append_line(log, event):
    """Appends one JSON line, ending a torn last line first; the caller holds the lock."""
    fd = os.open(log, os.O_RDWR | os.O_APPEND | os.O_CREAT | os.O_NOFOLLOW, 0o644)
    try:
        size = os.fstat(fd).st_size
        torn = size > 0 and os.pread(fd, 1, size - 1) != b"\n"
        line = (b"\n" if torn else b"") + json.dumps(event, ensure_ascii=False).encode() + b"\n"
        os.write(fd, line)
        os.fsync(fd)
    finally:
        os.close(fd)


def locked_append(log, event):
    with log_lock(log):
        append_line(log, event)


def read_jsonl(path):
    try:
        with open(path, "rb") as f:
            lines = f.read().split(b"\n")
    except FileNotFoundError:
        return []
    events = []
    for line in lines:
        if line:
            try:
                events.append(json.loads(line))
            except ValueError:
                pass
    return events


# ------------------------------------------------------------------ tasks


def bare_line(line):
    line = line.removesuffix("\n")
    return line.removesuffix("\r")


def parse_local(path):
    """Header/body split as widgets/tasks/src/local.rs parses it."""
    if os.path.islink(path) or not os.path.isfile(path):
        die(f"task file not found: {path}")
    with open(path, "rb") as f:
        raw = f.read(MAX_TASK_BYTES + 1)
    if len(raw) > MAX_TASK_BYTES:
        die(f"{path} exceeds 1 MiB")
    text = raw.decode("utf-8", errors="replace")
    lines = text.split("\n")
    lines = [l + "\n" for l in lines[:-1]] + ([lines[-1]] if lines[-1] else [])
    if not lines or bare_line(lines[0]) != "---":
        die(f"{path}: line 1 is not ---")
    header, at = {}, len(lines[0])
    for line in lines[1:]:
        at += len(line)
        bare = bare_line(line)
        if bare == "---":
            break
        if not bare.strip():
            continue
        if ":" not in bare:
            die(f"{path}: header line is not key: value: {bare}")
        k, v = bare.split(":", 1)
        header.setdefault(k.strip(), v.strip())
    else:
        die(f"{path}: missing closing ---")
    title = header.get("title", "")
    if not title:
        die(f"{path}: missing title")
    state = header.get("state", "open")
    if state not in ("open", "closed"):
        die(f"{path}: invalid state {state}")
    labels = [l.strip() for l in header.get("labels", "").split(",") if l.strip()]
    return {"title": title, "state": state, "labels": labels, "body": text[at:], "url": None}


def gh_repo(repo):
    proc = subprocess.run(
        ["gh", "repo", "view", "--json", "nameWithOwner", "-q", ".nameWithOwner"],
        cwd=repo, capture_output=True, text=True, stdin=subprocess.DEVNULL,
    )
    if proc.returncode != 0:
        die(f"gh repo view: {proc.stderr.strip()} (never run gh auth login; tell the human)")
    return proc.stdout.strip()


def load_task(repo, selector):
    """(TaskRef as JSON value, select string, task dict)."""
    if selector.startswith("#") and selector[1:].isdigit():
        number = int(selector[1:])
        name = gh_repo(repo)
        proc = subprocess.run(
            ["gh", "issue", "view", str(number), "--repo", name,
             "--json", "title,body,labels,url,state"],
            cwd=repo, capture_output=True, text=True, stdin=subprocess.DEVNULL,
        )
        if proc.returncode != 0:
            die(f"gh issue view {number}: {proc.stderr.strip()}")
        issue = json.loads(proc.stdout)
        task = {
            "title": issue["title"],
            "state": issue["state"].lower(),
            "labels": [l["name"] for l in issue.get("labels") or []],
            "body": issue.get("body") or "",
            "url": issue.get("url"),
        }
        return {"github": {"repo": name, "number": number}}, f"#{number}", task
    task_id = selector[:-3] if selector.endswith(".md") else selector
    if not task_id.startswith("t-") or len(task_id) < 3 or "/" in task_id or ".." in task_id:
        die(f"not a local task id or #N issue: {selector} (code markers: make a local task first)", 2)
    task = parse_local(os.path.join(repo, ".noa", "tasks", task_id + ".md"))
    return {"local": task_id}, task_id, task


def brief(ref, task, workdir, result):
    """runs.rs `brief`, byte for byte."""
    out = f"# {task['title']}\n\n"
    if "local" in ref:
        out += f"- Task: local task `{ref['local']}`\n"
    else:
        g = ref["github"]
        out += f"- Task: GitHub issue {g['repo']}#{g['number']}\n"
    if task["url"]:
        out += f"- URL: {task['url']}\n"
    if task["labels"]:
        out += f"- Labels: {', '.join(task['labels'])}\n"
    out += f"- Work in: {workdir}\n"
    out += f"- Report to: {result} (also in $NOA_RESULT)\n\n"
    out += "## Task\n\n"
    body = task["body"].rstrip()
    out += (body + "\n\n") if body else "(No description beyond the title.)\n\n"
    out += (
        "## How to work\n\n"
        f"- Do the task in {workdir}. If it is a worktree on a branch of its own, commit "
        "your work on that branch. Never push, switch branches or merge.\n"
    )
    if "github" in ref:
        out += (
            f"- Put `Fixes #{ref['github']['number']}` in the commit message only when the work fully "
            "fixes the issue, so it closes when the change is merged.\n"
        )
    out += (
        "- Something you find outside this task: record it as a new local task "
        "(a `t-<millis>.md` file in the main worktree's `.noa/tasks/`, the format "
        "the noa-tasks skill describes) and name it in your report, instead of doing it.\n"
        "- Do not close this task, local or on GitHub: the person decides that after "
        "reading your report.\n\n"
    )
    out += (
        "## Report\n\n"
        f"Before you finish, write your report to {result} ($NOA_RESULT): what you changed "
        "(files, commits), how you checked it (commands and their outcome), and what is left.\n"
    )
    return out


def workspace_meta(repo, ref):
    path = os.path.join(key_dir(repo), "workspace.json")
    try:
        with open(path, "rb") as f:
            data = json.load(f)
    except FileNotFoundError:
        return None
    except ValueError:
        die(f"{path} does not parse")
    key = json.dumps(ref, separators=(",", ":"))
    return (data.get("tasks") or {}).get(key)


def ctl_panes():
    noa = os.environ.get("NOA_BIN")
    if not noa:
        return None
    proc = subprocess.run([noa, "+ctl", "ls"], capture_output=True, text=True, stdin=subprocess.DEVNULL)
    if proc.returncode != 0:
        die(f"Noa +ctl ls failed (exit {proc.returncode}): {proc.stderr.strip()}", 3)
    return [json.loads(l) for l in proc.stdout.splitlines() if l.strip()]


def live_run(log, ref, panes, now):
    """The run on `ref` still live as runs.rs `view`/`may_start` see it, or None."""
    runs = {}
    for ev in read_jsonl(log):
        kind = ev.get("event")
        if kind == "RunStarted":
            runs[ev["run"]] = dict(ev, closed=False)
        elif kind == "RunClosed" and ev.get("run") in runs:
            runs[ev["run"]]["closed"] = True
    mine = [r for r in runs.values() if r.get("task") == ref]
    if not mine:
        return None
    last = max(mine, key=lambda r: r.get("at", 0))
    if last["closed"]:
        return None
    pane = None
    if panes is not None:
        pane = next((p for p in panes if p.get("label") == last.get("label")), None)
    if pane is not None:
        if pane.get("exit"):
            return None
        state = (pane.get("agent") or {}).get("state")
        return None if state in ("finished", "error") else last
    if now < last.get("at", 0) + START_TIMEOUT_MS:
        return last  # Still starting: its pane may not be listed yet.
    if panes is None:
        print(f"warning: cannot see panes without NOA_BIN; assuming run {last['run']} is over",
              file=sys.stderr)
    return None


def prepare_workdir(workdir):
    noa = os.path.join(workdir, ".noa")
    for d in (noa, os.path.join(noa, "tasks")):
        if os.path.islink(d):
            die(f"{d} is a link; refusing to write")
    os.makedirs(os.path.join(noa, "tasks"), exist_ok=True)
    gi = os.path.join(noa, ".gitignore")
    try:
        fd = os.open(gi, os.O_WRONLY | os.O_CREAT | os.O_EXCL | os.O_NOFOLLOW, 0o644)
        os.write(fd, b"*\n")
        os.close(fd)
        return
    except FileExistsError:
        pass

    def ignored():
        code = git(workdir, "check-ignore", "-q", "--", ".noa/tasks", check=False).returncode
        if code not in (0, 1):
            die(f"cannot tell whether git ignores {workdir}/.noa/tasks/")
        return code == 0

    if ignored():
        return
    if os.path.islink(gi) or not os.path.isfile(gi):
        die(f"{gi} is not a regular file")
    with open(gi, "rb+") as f:
        f.seek(0, 2)
        open_line = f.tell() > 0 and (f.seek(-1, 2), f.read(1))[1] != b"\n"
        f.write((b"\n" if open_line else b"") + b"/tasks/\n")
    if not ignored():
        die(f"git still does not ignore {workdir}/.noa/tasks/ after appending to {gi}; refusing to write")


def write_new(path, text):
    fd = os.open(path, os.O_WRONLY | os.O_CREAT | os.O_EXCL | os.O_NOFOLLOW, 0o644)
    with os.fdopen(fd, "w") as f:
        f.write(text)


def cmd_start(args):
    opts = {"main": False, "cwd": ".", "agent": "claude", "tier": None, "here": False, "spawn": True}
    selector = None
    it = iter(args)
    for a in it:
        if a == "--main":
            opts["main"] = True
        elif a == "--here":
            opts["here"] = True
        elif a == "--no-spawn":
            opts["spawn"] = False
        elif a in ("--cwd", "--agent", "--tier"):
            try:
                opts[a[2:]] = next(it)
            except StopIteration:
                die(f"{a} requires a value", 2)
        elif a.startswith("-"):
            die(f"unknown option: {a}", 2)
        elif selector is None:
            selector = a
        else:
            die(f"unexpected argument: {a}", 2)
    if selector is None:
        die("start needs a task: t-<id> or #N", 2)
    if opts["agent"] not in AGENTS:
        die(f"--agent must be one of {', '.join(AGENTS)}", 2)
    if opts["tier"] is not None and opts["tier"] not in TIERS:
        die(f"--tier must be one of {', '.join(TIERS)}", 2)

    repo = resolve_repo(opts["main"], opts["cwd"])
    ref, select, task = load_task(repo, selector)
    meta = workspace_meta(repo, ref) or {}
    if meta.get("workflow") in ("done", "canceled"):
        die(f"{select} is marked {meta['workflow']} in the Tasks workspace; the widget refuses to start it")
    if meta.get("blocked_by"):
        print(f"warning: {select} has prerequisites in the Tasks workspace: {', '.join(meta['blocked_by'])}"
              " (check they are finished; the widget refuses while one is not)", file=sys.stderr)

    log = os.path.join(key_dir(repo), "runs.jsonl")
    with log_lock(log):
        now = now_ms()
        panes = ctl_panes()
        live = live_run(log, ref, panes, now)
        if live is not None:
            die(f"{select} already has a live run {live['run']} (pane label {live['label']})")
        taken = {ev.get("run") for ev in read_jsonl(log) if ev.get("event") == "RunStarted"}
        run, n = f"run-{now}", 1
        while run in taken:
            n += 1
            run = f"run-{now}-{n}"

        branch = None
        if opts["here"]:
            workdir = repo
        else:
            main = os.path.normpath(main_worktree(repo))
            branch = f"task-{run}"
            workdir = os.path.join(main + "-wt", branch)
            git(repo, "worktree", "add", "-b", branch, workdir, "HEAD")

        run_dir = os.path.join(workdir, ".noa", "tasks", "runs", run)
        task_file = os.path.join(run_dir, "task.md")
        result = os.path.join(run_dir, "result.md")
        label = f"task:{run}"
        try:
            prepare_workdir(workdir)
            os.makedirs(run_dir, exist_ok=False)
            write_new(task_file, brief(ref, task, workdir, result))
            append_line(log, {
                "event": "RunStarted", "run": run, "task": ref, "agent": opts["agent"],
                "workdir": workdir, "branch": branch, "label": label, "at": now,
            })
        except BaseException:
            if branch is not None:
                git(repo, "worktree", "remove", "--force", workdir, check=False)
                git(repo, "branch", "-d", branch, check=False)
            raise
        head = git(workdir, "rev-parse", "--verify", "HEAD").stdout.strip()
        locked_append(os.path.join(key_dir(repo), "links.jsonl"),
                      {"event": "ChangeBase", "run": run, "commit": head, "at": now})

        prompt = f"Read {task_file} and do the task it describes. Write your report to $NOA_RESULT."
        out = {"run": run, "task": select, "workdir": workdir, "branch": branch, "base": head,
               "task_file": task_file, "result": result, "label": label, "agent": opts["agent"],
               "prompt": prompt}
        spawn = [os.environ.get("NOA_BIN", "Noa"), "+ctl", "spawn", "--cwd", workdir, "--label", label,
                 "--env", f"NOA_RESULT={result}", "--env", f"NOA_TASKS_PROMPT={prompt}",
                 "--task", prompt, "--timeout", "1"]
        if opts["tier"]:
            spawn += ["--tier", opts["tier"]]
        spawn += ["--", opts["agent"]]
        if not opts["spawn"]:
            out["spawn"] = spawn
            print(json.dumps(out, ensure_ascii=False))
            return
        if not os.environ.get("NOA_BIN"):
            die("NOA_BIN is unset (not in a Noa pane); rerun with --no-spawn", 3)
        proc = subprocess.run(spawn, capture_output=True, text=True, stdin=subprocess.DEVNULL)
        spawned = {}
        for line in proc.stdout.splitlines():
            try:
                first = json.loads(line)
            except ValueError:
                continue
            if isinstance(first, dict) and "paneId" in first:
                spawned = first
                break
        if not spawned:
            if proc.returncode != 3:
                append_line(log, {"event": "RunClosed", "run": run, "at": now_ms()})
            die(f"spawn failed (exit {proc.returncode}): {proc.stderr.strip()}"
                + (" — check `noa ls --children` before retrying" if proc.returncode == 3 else ""),
                proc.returncode or 1)
    out["paneId"] = spawned["paneId"]
    out["ready"] = spawned.get("ready")
    out["sent"] = spawned.get("sent") is True
    if not out["sent"]:
        out["screen"] = spawned.get("screen")
        if proc.returncode not in (0, 2):
            out["spawn_error"] = proc.stderr.strip()
    print(json.dumps(out, ensure_ascii=False))


def cmd_handoff(args):
    use_main, cwd, out_path, selector = False, ".", None, None
    it = iter(args)
    for a in it:
        if a == "--main":
            use_main = True
        elif a in ("--cwd", "--out"):
            try:
                v = next(it)
            except StopIteration:
                die(f"{a} requires a value", 2)
            if a == "--cwd":
                cwd = v
            else:
                out_path = v
        elif a.startswith("-"):
            die(f"unknown option: {a}", 2)
        elif selector is None:
            selector = a
        else:
            die(f"unexpected argument: {a}", 2)
    if selector is None:
        die("handoff needs a task: t-<id> or #N", 2)
    repo = resolve_repo(use_main, cwd)
    ref, select, task = load_task(repo, selector)
    handoff = {
        "schema_version": 1,
        "repo": repo,
        "task": select,
        "task_key": json.dumps(ref, separators=(",", ":"), ensure_ascii=False),
        "title": task["title"],
        "objective": f"# {task['title']}\n\n{task['body']}",
    }
    if len(handoff["title"].encode()) > 4096 or len(handoff["objective"].encode()) > 65536:
        die("Workflow takes a title of at most 4 KiB and an objective of at most 64 KiB; shorten the task first")
    data = json.dumps(handoff, ensure_ascii=False).encode()
    if len(data) > 128 * 1024:
        die("handoff exceeds 128 KiB")
    if out_path is None:
        d = os.path.join(key_dir(repo), "workflow-handoffs")
        os.makedirs(d, exist_ok=True)
        out_path = os.path.join(d, f"{now_ms()}-{os.getpid()}-0.json")
    try:
        fd = os.open(out_path, os.O_WRONLY | os.O_CREAT | os.O_EXCL | os.O_NOFOLLOW, 0o600)
    except FileExistsError:
        die(f"{out_path} exists; a handoff is never overwritten")
    with os.fdopen(fd, "wb") as f:
        f.write(data)
        f.flush()
        os.fsync(f.fileno())
    print(out_path)


def cmd_props(args):
    use_main, cwd, selector = False, ".", None
    it = iter(args)
    for a in it:
        if a == "--main":
            use_main = True
        elif a == "--cwd":
            try:
                cwd = next(it)
            except StopIteration:
                die("--cwd requires a value", 2)
        elif a.startswith("-"):
            die(f"unknown option: {a}", 2)
        elif selector is None:
            selector = a
        else:
            die(f"unexpected argument: {a}", 2)
    repo = resolve_repo(use_main, cwd)
    if selector is None:
        print(json.dumps({"repo_key_dir": key_dir(repo)}))
        return
    if selector.startswith("#") and selector[1:].isdigit():
        ref = {"github": {"repo": gh_repo(repo), "number": int(selector[1:])}}
    else:
        task_id = selector[:-3] if selector.endswith(".md") else selector
        ref = {"local": task_id}
    log = os.path.join(key_dir(repo), "runs.jsonl")
    runs = [ev for ev in read_jsonl(log) if ev.get("event") == "RunStarted" and ev.get("task") == ref]
    print(json.dumps({"task": ref, "meta": workspace_meta(repo, ref), "runs": runs}, ensure_ascii=False))


def main():
    if len(sys.argv) < 2:
        die("usage: noa_tasks_run.py start|handoff|props ...", 2)
    sub, args = sys.argv[1], sys.argv[2:]
    if shutil.which("git") is None:
        die("git not found")
    {"start": cmd_start, "handoff": cmd_handoff, "props": cmd_props}.get(
        sub, lambda _a: die(f"unknown subcommand: {sub}", 2))(args)


if __name__ == "__main__":
    main()
