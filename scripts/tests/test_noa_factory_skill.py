"""Tests for the helper scripts of the noa-factory and noa-workflow skills.

Run: python3 -I -B -m unittest discover -s scripts/tests -p 'test_noa_factory_skill.py'
"""

import json
import os
import re
import shutil
import subprocess
import tempfile
import time
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
FACTORY = ROOT / "skills/noa-factory/scripts/factory.sh"
HELPER = ROOT / "skills/noa-workflow/scripts/wfc-helper.sh"
NO_CHANGES = "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
TRUST = "Trust this folder? Codex can read files here.\n1. Trust and continue"

CONTROL = r'''#!/usr/bin/env python3
import json, os, sys, time
from pathlib import Path
home = Path(os.environ["FAKE_HOME"])
command, rest = sys.argv[1], sys.argv[2:]
rest = rest[: rest.index("--")] if "--" in rest else rest
options = {a: b for a, b in zip(rest, rest[1:]) if a.startswith("--")}
with open(home / "calls.jsonl", "a") as log:
    log.write(json.dumps([command, options]) + "\n")
def load(name): return json.loads((home / name).read_text())
def say(value): print(json.dumps(value))
if command == "status":
    say({"view": load("view.json")})
elif command == "wait":
    if "--help" in rest: sys.exit(0)
    if int(options["--timeout-secs"]) < 1:
        print("invalid arguments", file=sys.stderr); sys.exit(2)
    time.sleep(0.2)
    say(load("wait.json"))
elif command == "submit":
    request = json.loads(Path(options["--file"]).read_text())
    with open(home / "submitted.jsonl", "a") as log: log.write(json.dumps(request) + "\n")
    if request["intent"]["kind"] == "cancel":
        view = load("view.json"); view["run"]["state"] = "canceled"
        for node in view["run"]["nodes"].values(): node["state"] = "canceled"
        (home / "view.json").write_text(json.dumps(view))
        (home / "wait.json").write_text(json.dumps({"reason": "ended", "state": "canceled"}))
    say({"receipt": {"status": "completed"}})
elif command == "start":
    request = Path(options["--request"])
    if not request.exists(): request.write_text("{}")
    say({"receipt": {"status": "completed", "run_id": "run-new"}})
elif command == "paths":
    say({"state_root": str(home / "state"), "run_dir": str(home / "state/run")})
elif command in ("run", "evidence"):
    say(load(f"{command}.{options['--run-id']}.json"))
elif command == "queue":
    if (home / "queue.broken").exists():
        say({"error": {"code": "storage", "message": "queue is unreadable"}}); sys.exit(1)
    say(load("queue.json"))
elif command == "integrate":
    if (home / "queue.broken").exists():
        say({"error": {"code": "storage", "message": "queue is unreadable"}}); sys.exit(1)
    queue = load("queue.json")
    waiting = [e for e in queue["entries"] if e["state"] == "waiting"]
    if not waiting:
        say({"outcome": "idle", "entry": None, "waiting": 0}); sys.exit(0)
    waiting[0]["state"] = "returned" if waiting[0].get("bad") else "merged"
    (home / "queue.json").write_text(json.dumps(queue))
    say({"outcome": waiting[0]["state"], "entry": waiting[0], "waiting": len(waiting) - 1})
elif command == "enqueue":
    say({"entry": {"state": "waiting"}})
else:
    say({"closed": []})
'''

NOA = r'''#!/usr/bin/env python3
import os, sys
from pathlib import Path
home = Path(os.environ["FAKE_HOME"])
print((home / ("panes.jsonl" if sys.argv[2] == "ls" else "screen.txt")).read_text())
'''

CLOCK = r'''#!/bin/sh
[ "$1" = +%s ] || exec /bin/date "$@"
echo $(($(/bin/date +%s) + $(cat "$FAKE_HOME/clock")))
'''


def node(name, state, attempt=1, **more):
    return {"node_id": name, "state": state, "attempt": attempt, "started_at": 1000, "external_ref": None, **more}


def view(run_id, state, **nodes):
    kinds = {"task": "trigger"}
    return {
        "version": 3,
        "can_control": True,
        "run": {
            "id": run_id,
            "state": state,
            "definition": {"nodes": [{"id": n, "kind": kinds.get(n, n)} for n in nodes]},
            "nodes": nodes,
        },
        "definition": {
            "nodes": [
                {"id": n, "kind": k, "instruction": ""}
                for n, k in (("task", "trigger"), ("plan", "plan"), ("implement", "implement"), ("review", "review"),
                             ("verify", "verify"), ("approval", "approval"), ("pr", "pull_request"))
            ],
            "edges": [],
            "limits": {},
        },
    }


class SkillScripts(unittest.TestCase):
    def setUp(self):
        self.tmp = Path(tempfile.mkdtemp()).resolve()
        self.addCleanup(shutil.rmtree, self.tmp)
        self.home = self.tmp / "fake"
        self.bin = self.tmp / "bin"
        self.scratch = self.tmp / "scratch"
        self.cwd = self.tmp / "cwd"
        for directory in (self.home / "state/run", self.bin, self.scratch, self.cwd):
            directory.mkdir(parents=True)
        for name, text in (("workflow-control", CONTROL), ("Noa", NOA), ("date", CLOCK)):
            self.program(name, text)
        for name in ("jq", "git", "python3"):
            os.symlink(shutil.which(name), self.bin / name)
        self.write("clock", "0")
        self.write("queue.json", {"entries": []})
        self.write("panes.jsonl", "")
        self.write("screen.txt", "")
        self.env = {
            "PATH": f"{self.bin}:/usr/bin:/bin",
            "HOME": str(self.tmp),
            "TMPDIR": str(self.scratch),
            "FAKE_HOME": str(self.home),
            "WFC_BIN": str(self.bin / "workflow-control"),
            "NOA_BIN": str(self.bin / "Noa"),
        }

    def program(self, name, text):
        (self.bin / name).write_text(text)
        (self.bin / name).chmod(0o755)

    def write(self, name, value):
        (self.home / name).write_text(value if isinstance(value, str) else json.dumps(value))

    def call(self, script, *args):
        return subprocess.run(
            [str(script), *map(str, args)], capture_output=True, text=True, env=self.env, timeout=60, cwd=self.cwd
        )

    def helper(self, *args):
        return self.call(HELPER, *args)

    def factory(self, *args):
        return self.call(FACTORY, *args)

    def submitted(self):
        log = self.home / "submitted.jsonl"
        return [json.loads(line)["intent"] for line in log.read_text().splitlines()] if log.exists() else []

    def calls(self, command):
        log = (self.home / "calls.jsonl").read_text().splitlines()
        return [options for name, options in map(json.loads, log) if name == command]

    def git(self, *args, at=None):
        identity = ["-c", "user.name=t", "-c", "user.email=t@example.com"]
        done = subprocess.run(["git", *identity, *args], cwd=at or self.repo, capture_output=True, text=True, check=True)
        return done.stdout.strip()

    def make_factory(self):
        self.repo = self.tmp / "repo"
        self.repo.mkdir()
        self.git("init", "-q", "-b", "main", ".")
        self.git("commit", "-q", "--allow-empty", "-m", "base")
        for agent in ("claude", "codex"):
            self.program(agent, "#!/bin/sh\n")
        self.write("view.json", view("run-old", "succeeded", task=node("task", "succeeded")))
        done = self.factory("init", "--repo", self.repo, "--slug", "s", "--lanes", "1")
        self.assertEqual(done.returncode, 0, done.stderr)
        self.dir = Path(done.stdout.strip())

    def attempt(self, key, number, run_id=None):
        (self.dir / f"{key}.objective.{number}.md").write_text("Do it.\n")
        if run_id:
            (self.dir / f"{key}.start.{number}.json").write_text("{}")
            (self.dir / f"{key}.start.{number}.lane").write_text("1\n")
            (self.dir / f"{key}.started.{number}.json").write_text(json.dumps({"receipt": {"run_id": run_id}}))

    def a_running_agent(self, state="running", seq=4):
        self.write("panes.jsonl", {"paneId": "9", "agent": {"seq": seq, "state": state}})

    def verified_run(self, run_id, state):
        base = self.git("rev-parse", "main")
        self.git("checkout", "-q", "-b", f"noa-workflow/{run_id}", "main")
        self.git("commit", "-q", "--allow-empty", "-m", run_id)
        tip = self.git("rev-parse", "HEAD")
        self.git("checkout", "-q", "main")
        saved = view(run_id, state, approval=node("approval", "waiting" if state == "waiting" else state))["run"]
        saved["target"] = {"dirty_digest": NO_CHANGES, "head_sha": tip, "base_sha": base}
        self.write(f"run.{run_id}.json", {"run": saved})
        self.write(f"evidence.{run_id}.json", {
            "bundles": [{"node_id": k, "kind": k, "attempt": 1, "passed": True} for k in ("review", "verify")]
        })


class Answers(SkillScripts):
    def waiting_for(self, sequence, key):
        self.write("view.json", view("run-1", "waiting", implement=node(
            "implement", "waiting", input_sequence=sequence, request_id="q", external_ref="pane:9")))
        self.write("wait.json", {"reason": "waiting", "state": "waiting", "waiting": [
            {"node_id": "implement", "key": key, "kind": "input", "input_sequence": sequence}]})

    def test_an_answer_names_the_question_it_was_read_for(self):
        self.waiting_for(7, "new")
        done = self.helper("answer", "--repo", self.tmp, "--node", "implement", "--answer", "y")
        self.assertNotEqual(done.returncode, 0)
        self.assertEqual(self.submitted(), [])

    def test_an_answer_to_a_replaced_question_is_refused(self):
        self.waiting_for(7, "new")
        done = self.helper("answer", "--repo", self.tmp, "--node", "implement", "--key", "old", "--answer", "y")
        self.assertEqual(done.returncode, 1)
        self.assertEqual(self.submitted(), [])

    def test_an_answer_to_the_open_question_is_sent_even_when_it_is_only_enter(self):
        self.waiting_for(7, "new")
        done = self.helper("answer", "--repo", self.tmp, "--node", "implement", "--key", "new", "--answer", "")
        self.assertEqual(done.returncode, 0, done.stderr)
        self.assertEqual([(i["input_sequence"], i["answer"]) for i in self.submitted()], [(7, "")])


    def test_nothing_is_written_or_sent_without_a_temporary_directory(self):
        self.waiting_for(7, "new")
        self.program("mktemp", "#!/bin/sh\nexit 1\n")
        done = self.helper("answer", "--repo", self.tmp, "--node", "implement", "--key", "new", "--answer", "y")
        self.assertNotEqual(done.returncode, 0)
        self.assertEqual((list(self.cwd.iterdir()), self.submitted()), ([], []))


    def test_an_answer_that_was_taken_leaves_no_file(self):
        self.waiting_for(7, "new")
        self.helper("answer", "--repo", self.tmp, "--node", "implement", "--key", "new", "--answer", "y")
        self.assertEqual((len(self.submitted()), list(self.scratch.iterdir())), (1, []))


class CheckStart(SkillScripts):
    def check(self, *more):
        return self.helper("check-start", "--repo", self.tmp, "--run-id", "run-1", *more)

    def test_a_working_agent_has_started(self):
        self.write("view.json", view("run-1", "running", implement=node("implement", "running", external_ref="pane:9")))
        self.a_running_agent()
        done = self.check()
        self.assertEqual((done.returncode, json.loads(done.stdout)["reason"]), (0, "started"))

    def test_a_stage_that_already_waits_has_not_started(self):
        self.write("view.json", view("run-1", "waiting", implement=node(
            "implement", "waiting", input_sequence=1, external_ref="pane:9")))
        self.a_running_agent("permission", 1)
        self.write("screen.txt", TRUST)
        done = self.check()
        self.assertEqual(done.returncode, 1, done.stdout)
        self.assertEqual([(s["pane"], s["trust_prompt"]) for s in json.loads(done.stdout)["stopped"]], [("9", True)])

    def test_a_run_that_failed_at_once_has_not_started(self):
        self.write("view.json", view("run-1", "failed", implement=node("implement", "failed")))
        self.assertEqual(self.check().returncode, 1)

    def test_an_agent_that_reported_its_trust_prompt_has_not_started(self):
        self.write("view.json", view("run-1", "running", implement=node("implement", "running", external_ref="pane:9")))
        self.a_running_agent("input", 1)
        self.write("screen.txt", TRUST)
        done = self.check()
        self.assertEqual((done.returncode, json.loads(done.stdout)["reason"]), (1, "pane_stopped"))

    def test_it_writes_through_no_link_that_was_there_before(self):
        self.write("view.json", view("run-1", "running", implement=node("implement", "running", external_ref="pane:9")))
        self.a_running_agent(seq=0)
        self.write("screen.txt", TRUST)
        victim = self.tmp / "victim"
        victim.write_text("precious")
        planted = f'ln -s "{victim}" "$TMPDIR/wfc-start.$$"; exec /bin/sh "{HELPER}" check-start --repo x --run-id run-1'
        subprocess.run(["/bin/sh", "-c", planted], env=self.env, capture_output=True, timeout=60)
        self.assertEqual(victim.read_text(), "precious")


class Follow(SkillScripts):
    def follow(self, secs, *more):
        return self.helper("follow", "--repo", self.tmp, "--run-id", "run-1", "--timeout-secs", secs, *more)

    def test_a_short_uncertain_state_at_the_deadline_is_reported(self):
        self.write("view.json", view("run-1", "uncertain", implement=node("implement", "uncertain")))
        self.write("wait.json", {"reason": "stalled", "state": "uncertain", "deferred": False})
        done = self.follow(2)
        self.assertEqual(done.returncode, 0, done.stderr)
        self.assertEqual(json.loads(done.stdout)["state"], "uncertain")

    def test_an_ignored_answer_is_noticed_over_several_calls(self):
        self.write("view.json", view("run-1", "waiting", implement=node("implement", "waiting", external_ref="pane:9")))
        self.write("wait.json", {"reason": "timeout", "state": "waiting", "open_waits": ["k1"], "waiting": []})
        self.assertEqual(json.loads(self.follow(1, "--handled-waits", "k1").stdout)["reason"], "timeout")
        self.write("clock", "400")
        self.assertEqual(json.loads(self.follow(1, "--handled-waits", "k1").stdout)["reason"], "answer_ignored")


    def a_stage_at_a_prompt(self):
        self.write("view.json", view("run-1", "running", review=node("review", "running", external_ref="pane:9")))
        self.write("wait.json", {"reason": "timeout", "state": "running", "open_waits": [], "waiting": []})
        self.a_running_agent("permission")
        self.write("screen.txt", "May I?")

    def reason(self):
        return json.loads(self.follow(3).stdout)["reason"]

    def test_the_run_directory_is_looked_up_once(self):
        self.a_stage_at_a_prompt()
        self.a_running_agent()
        self.follow(3)
        self.assertGreater(len(self.calls("wait")), 1)
        self.assertEqual(len(self.calls("paths")), 1)

    def test_an_unchanged_stop_is_told_once_in_ten_minutes(self):
        self.a_stage_at_a_prompt()
        self.assertEqual(self.reason(), "pane_stopped")
        again = json.loads(self.follow(3).stdout)
        self.assertEqual((again["reason"], again["unresolved"]), ("timeout", "pane_stopped"))
        self.write("clock", "700")
        self.assertEqual(self.reason(), "pane_stopped")

    def test_another_prompt_is_told_at_once(self):
        self.a_stage_at_a_prompt()
        self.assertEqual(self.reason(), "pane_stopped")
        self.write("screen.txt", "May I do something else?")
        self.assertEqual(self.reason(), "pane_stopped")


class Factory(SkillScripts):
    def setUp(self):
        super().setUp()
        self.make_factory()

    def test_landing_one_run_never_approves_another(self):
        self.attempt("a", 1, "run-a")
        self.verified_run("run-a", "canceled")
        self.write("view.json", view("run-b", "waiting", approval=node("approval", "waiting", approval_digest="b")))
        self.write("wait.json", {"reason": "replaced", "state": None})
        done = self.factory("land", self.dir, "a", 1)
        self.assertEqual(done.returncode, 1)
        self.assertEqual(self.submitted(), [])

    def test_a_verified_run_is_approved_and_queued(self):
        self.attempt("a", 1, "run-a")
        self.verified_run("run-a", "waiting")
        self.write("view.json", view("run-a", "waiting", approval=node("approval", "waiting", approval_digest="a")))
        self.write("wait.json", {"reason": "ended", "state": "succeeded"})
        done = self.factory("land", self.dir, "a", 1)
        self.assertEqual(done.returncode, 0, done.stderr)
        self.assertEqual([i["digest"] for i in self.submitted()], ["a"])
        self.assertEqual(len(self.calls("enqueue")), 1)

    def test_a_lane_is_a_number(self):
        self.attempt("a", 1)
        self.git("checkout", "-q", "-b", "elsewhere", at=self.dir / "check")
        done = self.factory("start", self.dir, "a", 1, "../check")
        self.assertEqual(done.returncode, 2)
        self.assertEqual(self.git("branch", "--show-current", at=self.dir / "check"), "elsewhere")

    def test_an_unreadable_queue_is_not_an_empty_one(self):
        self.write("queue.broken", "")
        done = self.factory("integrate", self.dir, "--", "true")
        self.assertEqual(done.returncode, 1)
        self.assertIn("queue is unreadable", done.stderr)

    def test_a_rejected_run_frees_its_lane(self):
        self.attempt("a", 1, "run-a")
        self.attempt("a", 2)
        self.write("view.json", view("run-a", "waiting", approval=node("approval", "waiting", approval_digest="a")))
        self.assertIn("busy", self.factory("start", self.dir, "a", 2, 1).stderr)
        done = self.factory("reject", self.dir, "a", 1)
        self.assertEqual(done.returncode, 0, done.stderr)
        self.assertEqual([i["kind"] for i in self.submitted()], ["cancel"])
        self.factory("start", self.dir, "a", 2, 1)
        self.assertEqual(len(self.calls("start")), 1)

    def test_rejecting_one_run_never_cancels_another(self):
        self.attempt("a", 1, "run-a")
        self.write("view.json", view("run-b", "waiting", approval=node("approval", "waiting", approval_digest="b")))
        self.assertEqual(self.factory("reject", self.dir, "a", 1).returncode, 1)
        self.assertEqual(self.submitted(), [])

    def test_a_lane_with_an_unfinished_run_takes_no_other(self):
        for state, stage in (("paused", "pending"), ("running", "pending"), ("failed", "running")):
            with self.subTest(state=state):
                self.attempt(state, 1)
                self.write("view.json", view("run-old", state, implement=node("implement", stage)))
                self.assertEqual(self.factory("start", self.dir, state, 1, 1).returncode, 1)
                self.assertEqual(self.calls("start"), [])

    def test_init_repeats_without_the_default_agents(self):
        (self.bin / "claude").unlink()
        done = self.factory("init", "--repo", self.repo, "--slug", "s", "--lanes", "1")
        self.assertEqual(done.returncode, 0, done.stderr)

    def test_no_run_starts_that_could_open_a_pull_request(self):
        self.attempt("a", 1)
        definition = self.dir / "with-pr.json"
        definition.write_text(json.dumps({"nodes": [{"id": "pr", "kind": "pull_request"}]}))
        done = self.factory("start", self.dir, "a", 1, 1, "--definition", definition)
        self.assertEqual(done.returncode, 2)
        self.assertEqual(self.calls("start"), [])

    def test_a_saved_request_is_replayed_without_its_objective(self):
        self.attempt("a", 1, "run-new")
        (self.dir / "a.objective.1.md").unlink()
        self.write("view.json", view("run-new", "running", implement=node("implement", "running", external_ref="pane:9")))
        self.a_running_agent()
        done = self.factory("start", self.dir, "a", 1, 1)
        self.assertEqual(done.returncode, 0, done.stderr)

    def saved_runs(self, *states):
        for state in states:
            self.attempt(state, 1, f"run-{state}")
            self.write(f"run.run-{state}.json", {"run": view(f"run-{state}", state, implement=node("implement", state))["run"]})

    def test_only_runs_that_can_still_change_are_read_again(self):
        self.saved_runs("succeeded", "canceled", "failed", "running")
        first = self.factory("status", self.dir).stdout
        read = len(self.calls("run"))
        self.assertEqual(self.factory("status", self.dir).stdout, first)
        self.assertEqual([c["--run-id"] for c in self.calls("run")[read:]], ["run-failed", "run-running"])

    def test_a_kept_line_shows_the_queue_as_it_is_now(self):
        self.saved_runs("succeeded")
        self.factory("status", self.dir)
        self.write("queue.json", {"entries": [{"run_id": "run-succeeded", "state": "returned", "reason": "conflict"}]})
        self.assertIn("returned(conflict)", self.factory("status", self.dir).stdout)

    def test_a_queue_longer_than_a_command_line_is_shown(self):
        self.saved_runs("succeeded")
        self.write("queue.json", {"entries": [
            {"run_id": "run-succeeded", "state": "merged", "reason": None, "conflicts": ["x" * 1500000]}]})
        done = self.factory("status", self.dir)
        self.assertEqual(done.returncode, 0, done.stderr)
        self.assertIn("merged", done.stdout)

    def test_all_runs_start_before_the_first_agent_is_waited_for(self):
        self.git("worktree", "add", "-q", "--detach", str(self.dir / "lanes/2"), "factory/s")
        self.attempt("a", 1)
        self.attempt("b", 1)
        done = self.factory("start", self.dir, "a", 1, 1, "b", 1, 2)
        self.assertEqual(done.returncode, 1)
        order = [json.loads(line)[0] for line in (self.home / "calls.jsonl").read_text().splitlines()]
        starts = [at for at, name in enumerate(order) if name == "start"]
        self.assertEqual(len(starts), 2)
        self.assertEqual(order[starts[0]:starts[1]].count("status"), 1, "only the second lane's own check")

    def test_a_refused_unit_does_not_keep_the_next_from_starting(self):
        self.attempt("b", 1)
        done = self.factory("start", self.dir, "without-objective", 1, 1, "b", 1, 1)
        self.assertEqual(done.returncode, 2)
        self.assertEqual([Path(c["--request"]).name for c in self.calls("start")], ["b.start.1.json"])

    def test_a_unit_that_twice_got_no_report_is_not_started_again(self):
        self.attempt("a", 3)
        (self.dir / "a.infra.1").touch()
        (self.dir / "a.infra.2").touch()
        self.assertEqual(self.factory("start", self.dir, "a", 3, 1).returncode, 1)
        self.assertEqual(self.calls("start"), [])

    def test_each_merge_is_told_before_the_next_begins(self):
        self.write("queue.json", {"entries": [{"run_id": "r1", "state": "waiting"}, {"run_id": "r2", "state": "waiting", "bad": True}]})
        seen = [self.factory("integrate", self.dir, "--", "true") for _ in range(3)]
        self.assertEqual([(d.returncode, json.loads(d.stdout)["outcome"], json.loads(d.stdout)["waiting"]) for d in seen],
                         [(0, "merged", 1), (1, "returned", 0), (0, "idle", 0)])

    def state_shown(self):
        return self.factory("status", self.dir).stdout.splitlines()[1].split("\t")[3]

    def test_a_failed_run_that_still_works_is_shown_as_running(self):
        self.attempt("a", 1, "run-a")
        self.write("run.run-a.json", {"run": view("run-a", "failed", review=node("review", "failed"),
                                                  verify=node("verify", "running"))["run"]})
        self.assertEqual(self.state_shown(), "running")

    def test_the_recovery_table_knows_an_aborted_attempt(self):
        self.attempt("a", 1, "run-a")
        (self.dir / "a.start.1.json").rename(self.dir / "a.start.1.aborted.json")
        self.write("run.run-a.json", {"run": view("run-a", "succeeded", approval=node("approval", "succeeded"))["run"]})
        shown = self.state_shown()
        skill = (ROOT / "skills/noa-factory/SKILL.md").read_text()
        recovery = skill[skill.index("## After an interruption"):skill.index("## Hard limits")]
        self.assertTrue(re.search(r"^\| .*/aborted`", recovery, re.M), f"no row for {shown}")

    def test_stopping_closes_the_boards_of_the_repository(self):
        self.assertEqual(self.factory("stop", self.dir).returncode, 0)
        self.assertEqual([c["--repo"] for c in self.calls("close-boards")], [str(self.repo)])


if __name__ == "__main__":
    unittest.main()
