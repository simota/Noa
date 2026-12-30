"""Tests for the helper scripts of the skills that work without Noa.

They run with the jq on PATH; the scripts have to work with jq 1.6 (Debian 12),
1.7 (Ubuntu 24.04, macOS) and later. Another skills directory: NOA_SKILLS_DIR.

Run: python3 -I -B -m unittest discover -s scripts/tests -p 'test_skill_scripts.py'
"""

import json
import os
import random
import re
import shutil
import subprocess
import tempfile
import unittest
from pathlib import Path

SKILLS = Path(os.environ.get("NOA_SKILLS_DIR") or Path(__file__).resolve().parents[2] / "skills")
WORDS = "label and or not if then elif else end def as try catch import include reduce foreach module".split()


class Case(unittest.TestCase):
    def setUp(self):
        self.tmp = Path(tempfile.mkdtemp()).resolve()
        self.addCleanup(shutil.rmtree, self.tmp)
        self.env = {k: v for k, v in os.environ.items() if not k.startswith(("GIT_", "NOA_"))}
        for role in ("AUTHOR", "COMMITTER"):
            self.env |= {f"GIT_{role}_NAME": "t", f"GIT_{role}_EMAIL": "t@example.com"}
        self.repo = self.tmp / "repo"
        self.git("init", "-q", "-b", "main", self.repo, at=self.tmp)

    def run_in(self, at, *args, ok=True):
        done = subprocess.run([str(a) for a in args], cwd=at, env=self.env, capture_output=True, text=True, timeout=120)
        if ok:
            self.assertEqual(done.returncode, 0, f"{args[1:3]}: {done.stdout[-500:]}{done.stderr[-500:]}")
        return done

    def git(self, *args, at=None):
        return self.run_in(at or self.repo, "git", *args).stdout

    def commit(self, at=None):
        self.git("add", "-A", at=at)
        self.git("commit", "-q", "--allow-empty", "-m", "c", at=at)

    def script(self, skill, name, *args, at=None, ok=True):
        return self.run_in(at or self.repo, SKILLS / skill / "scripts" / name, *args, ok=ok)


class JqPrograms(unittest.TestCase):
    """What newer versions of jq accept and older ones refuse."""

    def lines(self):
        for path in sorted(SKILLS.glob("*/scripts/*.sh")):
            for number, line in enumerate(path.read_text().splitlines(), 1):
                yield f"{path.parent.parent.name}/{path.name}:{number}", line

    def test_a_product_bound_to_a_name_is_in_parentheses(self):
        # Before 1.8, `a * b as $x | f` means `a * (b as $x | f)`.
        bad = [at for at, line in self.lines() if re.search(r"[-+*/%] [\w.$]+ as \$", line)]
        self.assertEqual(bad, [])

    def test_no_variable_has_the_name_of_a_keyword(self):
        # 1.6 refuses `$label`.
        named = re.compile(r"--(?:arg|argjson|slurpfile|rawfile) (?:%s) " % "|".join(WORDS))
        self.assertEqual([at for at, line in self.lines() if named.search(line)], [])


class FrontMatter(unittest.TestCase):
    def test_a_description_on_one_line_is_valid_yaml(self):
        # Claude Code reads `: ` in a plain value, a strict YAML parser refuses the file.
        for path in sorted(SKILLS.glob("*/SKILL.md")):
            with self.subTest(skill=path.parent.name):
                head = path.read_text(encoding="utf-8").split("\n---\n")[0]
                value = re.search(r"^description: (.*)$", head, re.M).group(1)
                self.assertTrue(value in (">", ">-", "|", "|-") or value[0] in "\"'" or not re.search(r": | #|:$", value))
                self.assertIn(f"\nname: {path.parent.name}\n", f"{head}\n")


class TimelinePosts(unittest.TestCase):
    """An escalated post waits for an approval nobody gives; a sandboxed one is queued."""

    def test_a_brief_keeps_the_post_inside_the_sandbox(self):
        posts = [
            (f"{path.parent.parent.name}:{number}", line)
            for path in sorted(SKILLS.glob("*/scripts/*.sh"))
            for number, line in enumerate(path.read_text(encoding="utf-8").splitlines(), 1)
            if "[noa-timeline …] line, run the command in it" in line
        ]
        self.assertEqual(
            {at.split(":")[0] for at, _ in posts},
            {"noa-competition", "noa-discussion", "noa-review", "noa-verify"},
        )
        self.assertEqual([at for at, line in posts if "run the command in it inside your sandbox" not in line], [])

    def test_a_skill_that_sends_ctl_calls_outside_the_sandbox_exempts_a_workers_post(self):
        checked = []
        for path in sorted(SKILLS.glob("*/SKILL.md")):
            text = " ".join(path.read_text(encoding="utf-8").split())
            if not re.search(r"every (?:shell call that uses )?`\+ctl`[^.]*? outside", text):
                continue
            checked.append(path.parent.name)
            with self.subTest(skill=path.parent.name):
                self.assertRegex(text, r"`\[noa-timeline …\]` line[^.]* inside the sandbox")
        self.assertIn("noa-discussion", checked)
        self.assertIn("noa-orchestration", checked)


class LargeSessions(Case):
    """Replies within the documented limits, larger than one argument may be."""

    TEXT = "日本語の根拠。" * 150  # 3 KB

    def write(self, path, value):
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(json.dumps(value, ensure_ascii=False))
        return path

    def commit_change(self):
        (self.repo / "設計.md").write_text("a\n")
        self.commit()
        (self.repo / "設計.md").write_text("a\nb\n")

    def test_review(self):
        self.commit_change()
        rv = lambda *a: self.script("noa-review", "noa-review.sh", *a).stdout.strip()
        s = Path(rv("init", "--request", "x", "--max-rounds", "1"))
        place = {"location": {"path": "設計.md", "line": 1}, "severity": "high", "category": "correctness", "confidence": "high"}
        ids = range(1, 51)
        panel = ("claude", "codex", "agy")
        for who in panel:
            found = [{"id": str(i), **place, "claim": f"c{i}", "evidence": self.TEXT} for i in ids]
            reply = self.write(s / f"r1/{who}.json", {"summary": "s", "findings": found})
            rv("validate-reviewer", "--session", s, "--round", "1", "--reviewer", who, reply)
        rv("brief", "--session", s, "--round", "1", "--part", "lead")
        ops = [{"op": "add", "id": f"F{i}", "from": [f"{w}/{i}" for w in panel], **place, "claim": f"claim-{i}.",
                "status": "agreed", "rationale": self.TEXT} for i in ids]
        verdict = {"decision": "request_changes", "rationale": "r", "must_fix": ["F1"]}
        lead = self.write(s / "r1/lead.json", {"summary": "s", "ops": ops, "verdict": verdict})
        rv("validate-lead", "--session", s, "--round", "1", lead)
        report = Path(rv("report", "--session", s)).read_text()
        self.assertEqual([i for i in ids if f"claim-{i}." not in report], [])
        self.assertIn("claim-1.", Path(rv("fix-task", "--session", s, "--ids", "F1")).read_text())

    def test_verify(self):
        self.commit_change()
        vf = lambda *a: self.script("noa-verify", "noa-verify.sh", *a).stdout.strip()
        s = Path(vf("init", "--max-rounds", "1", "--panel", "claude=conformance,codex=falsify", "--isolation", "shared", "--request", "x"))
        ids = [f"AC-{i}" for i in range(1, 31)]
        criteria = [{"id": i, "statement": i, "how": "h", "priority": "must", "source": "inferred"} for i in ids]
        self.write(s / "c/criteria.json", {"summary": "s", "criteria": criteria})
        vf("validate-criteria", "--session", s)
        vf("freeze", "--session", s)
        for who in ("claude", "codex"):
            reply = Path(vf("reply-path", "--session", s, "--round", "1", "--verifier", who))
            evidence = [{"id": "e1", "kind": "command", "cmd": "true", "cwd": ".", "exit": 0, "log": "l.log", "rerun": False}]
            results = [{"criterion": i, "result": "pass", "note": self.TEXT, "evidence": ["e1"]} for i in ids]
            self.write(reply, {"summary": "s", "environment": "e", "results": results, "evidence": evidence})
            (reply.parent / "l.log").write_text("ok\n")
            vf("ingest", "--session", s, "--round", "1", "--verifier", who)
        vf("brief", "--session", s, "--part", "judge", "--round", "1")
        keys = ["claude/r1/e1", "codex/r1/e1"]
        rulings = [{"criterion": i, "ruling": "verified", "rationale": self.TEXT, "evidence": keys} for i in ids]
        self.write(s / "r1/judge.json", {"summary": "s", "rulings": rulings,
                                         "verdict": {"decision": "pass", "rationale": "r", "blocking": []}})
        vf("validate-judge", "--session", s, "--round", "1")
        report = Path(vf("report", "--session", s)).read_text()
        self.assertEqual([i for i in ids if i not in report], [])

    def test_competition(self):
        cp = lambda *a: self.script("noa-competition", "noa-competition.sh", *a).stdout
        (self.tmp / "request").write_text("x")
        s = Path(cp("init", "--request-file", self.tmp / "request", "--contestants", "claude,codex,agy,claude,codex,agy",
                    "--judges", "claude,codex,agy", "--rounds", "1").strip())
        ids = [c["id"] for c in json.loads((s / "session.json").read_text())["contestants"]]
        for judge in ("judge", "judge-2", "judge-3"):
            card = {i: {"score": 50 + n, "strengths": self.TEXT * 2, "feedback": self.TEXT * 2} for n, i in enumerate(ids)}
            self.write(s / f"r1/{judge}.json", {"overview": "o", "evaluations": card, "ranking": ids[::-1]})
            cp("validate-judge", s, "1", judge)
        self.assertEqual(json.loads(cp("aggregate", s, "1"))["ranking"], ids[::-1])

    def test_discussion(self):
        s, ds = self.discussion(rounds=12)
        for r in range(1, 13):
            for who in ("claude", "codex"):
                (s / f"r{r}").mkdir(exist_ok=True)
                (s / f"r{r}/{who}.md").write_text("x")
            said = {"summary": self.TEXT, "minutes_ops": [
                {"op": "add", "section": "decisions", "text": f"{r}-{n}. {self.TEXT}"} for n in range(6)]}
            self.write(s / f"r{r}/moderator.json", said | ({"conclusion": "done"} if r == 12 else {}))
            ds("apply", s, r)
        self.assertTrue(json.loads((s / "state.json").read_text())["closed"])
        self.assertIn("1-0. ", ds("report", s).stdout)

    def discussion(self, rounds):
        ds = lambda *a, **k: self.script("noa-discussion", "noa-discussion.sh", *a, **k)
        (self.tmp / "topic").write_text("x")
        made = ds("init", "--topic-file", self.tmp / "topic", "--panel", "claude,codex", "--moderator", "claude", "--rounds", rounds)
        return Path(made.stdout.strip()), ds

    def test_the_title_of_a_task_is_cut_between_characters(self):
        s, ds = self.discussion(rounds=3)
        action = "6" + "か月の点検" * 40
        ds("task", s, "--action", action)
        made = [p.read_text(encoding="utf-8") for p in (self.repo / ".noa/tasks").glob("*.md")]
        self.assertIn(f"title: {action[:120]}\n", made[0])

    def test_a_failed_update_keeps_the_state_of_a_discussion(self):
        s, ds = self.discussion(rounds=3)
        before = (s / "state.json").read_text()
        # A jq that fails where the new state is made.
        fake = self.tmp / "bin"
        fake.mkdir()
        (fake / "jq").write_text(f'#!/bin/sh\ncase "$*" in *round_limit*) exit 5 ;; esac\nexec {shutil.which("jq")} "$@"\n')
        (fake / "jq").chmod(0o755)
        self.env["PATH"] = f"{fake}:{self.env['PATH']}"
        self.assertNotEqual(ds("extend", s, "1", ok=False).returncode, 0)
        self.assertEqual((s / "state.json").read_text(), before)


class RepoBrowser(Case):
    NAMES = ["設計 メモ.md", "src/a b.txt", "src/core.txt", "docs/手順.md", "x y/z.txt", "plain", "src/深い/階層/名前.rs", 'q"uote.txt']

    def setUp(self):
        super().setUp()
        for name in self.NAMES:
            self.put(self.repo, name, [f"{name} {n}" for n in range(30)])
        self.commit()
        self.trees = [self.tmp / "w 1", self.tmp / "作業2", self.tmp / "w3"]
        for n, tree in enumerate(self.trees):
            self.git("worktree", "add", "-q", "-b", f"b{n}", tree)

    def put(self, tree, name, lines):
        path = tree / name
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text("\n".join(lines) + "\n")

    def rows(self, *args):
        return [line.split("\t") for line in self.script("noa-repo-browser", "repo.sh", *args).stdout.splitlines()]

    def edit_at_random(self, rng, tree, tag):
        """A series of edits; what it touched, however it is recorded in git."""
        touched, here = set(), list(self.NAMES)
        for step in range(rng.randint(1, 5)):
            kind = rng.choice(["edit", "edit", "new", "rename", "delete"])
            if kind == "new":
                name = f"新規 {rng.randint(0, 3)}.txt"
                self.put(tree, name, [f"{tag} {step}"])
            else:
                name = rng.choice(here)
                if kind == "edit":
                    lines = (tree / name).read_text().splitlines()
                    lines[rng.randrange(len(lines))] = f"{tag} {step}"
                    self.put(tree, name, lines)
                else:
                    here.remove(name)
                    if kind == "delete":
                        (tree / name).unlink()
                    else:
                        moved = f"moved/{tag} {step}.txt"
                        (tree / "moved").mkdir(exist_ok=True)
                        (tree / name).rename(tree / moved)
                        touched.add(moved)
            touched.add(name)
            how = rng.choice(["commit", "stage", "leave"])
            if how != "leave":
                self.git("add", "-A", at=tree)
            if how == "commit":
                self.commit(at=tree)
        return touched

    def state(self):
        kept = [self.git("for-each-ref")]
        for tree in [self.repo, *self.trees]:
            index = Path(self.git("rev-parse", "--path-format=absolute", "--git-path", "index", at=tree).strip())
            kept += [self.git("--no-optional-locks", "status", "--porcelain", at=tree), index.read_bytes()]
        return kept + [sorted(p for p in (self.repo / ".git/objects").rglob("*"))]

    def test_random_edits(self):
        for seed in range(8):
            with self.subTest(seed=seed):
                self.setUp()
                rng = random.Random(seed)
                touched = {f"b{n}@{t}": self.edit_at_random(rng, t, f"t{n}") for n, t in enumerate(self.trees)}
                before = self.state()
                every = set().union(*touched.values())
                shared = {p: {w for w in touched if p in touched[w]} for p in every}
                shared = {p: w for p, w in shared.items() if len(w) > 1}
                found = {p: set(w.split(",")) for p, w in self.rows("overlap")[1:]}
                self.assertEqual(found, shared)
                self.assertEqual({tuple(sorted((r[0].removesuffix("+uncommitted"), r[1].removesuffix("+uncommitted"))))
                                  for r in self.rows("conflicts")[1:] if r[2] == "conflict"}, self.merged_conflicts())
                for tree in self.trees:
                    self.rows("changes", "--worktree", tree)
                    self.rows("diff", "--worktree", tree)
                self.assertEqual(self.state(), before, "the repository changed")

    def merged_conflicts(self):
        """The pairs that git merge refuses once everything is committed, in a copy."""
        copy, heads = self.tmp / f"copy{random.random()}", {}
        self.git("clone", "-q", self.repo, copy, at=self.tmp)
        for n, tree in enumerate(self.trees):
            self.git("checkout", "-q", "--detach", f"origin/b{n}", at=copy)
            for old in copy.iterdir():
                if old.name != ".git":
                    shutil.rmtree(old) if old.is_dir() else old.unlink()
            shutil.copytree(tree, copy, dirs_exist_ok=True, ignore=shutil.ignore_patterns(".git"))
            self.commit(at=copy)
            heads[f"b{n}@{tree}"] = self.git("rev-parse", "HEAD", at=copy).strip()
        refused, names = set(), list(heads)
        for i, a in enumerate(names):
            for b in names[i + 1:]:
                self.git("checkout", "-q", "--detach", heads[a], at=copy)
                if self.run_in(copy, "git", "merge", "-q", "--no-edit", heads[b], ok=False).returncode:
                    refused.add(tuple(sorted((a, b))))
                    self.run_in(copy, "git", "merge", "--abort", ok=False)
        return refused

    def test_an_uncommitted_change_is_shown_without_an_option(self):
        tree = self.trees[0]
        self.put(tree, "src/core.txt", ["changed"])
        self.put(tree, "新規.md", ["new"])
        self.assertIn("新規.md", [r[2] for r in self.rows("changes", "--worktree", tree)])
        shown = self.script("noa-repo-browser", "repo.sh", "diff", "--worktree", tree).stdout
        self.assertIn("+changed", shown)
        self.assertIn("+new", shown)
        self.assertEqual(self.rows("diff", "--worktree", tree, "--mode", "base"), [])
        quote = self.script("noa-repo-browser", "repo.sh", "quote", "--worktree", tree, "--path", "src/core.txt", "--lines", "1").stdout
        self.assertIn("```diff", quote)
        self.assertIn("+changed", quote)


class Scaffold(Case):
    def test_a_setup_task_of_the_main_worktree_is_found_from_a_linked_one(self):
        self.commit()
        tree = self.tmp / "w"
        self.git("worktree", "add", "-q", "-b", "b", tree)
        exists = lambda at: self.script("noa-scaffold", "scaffold.sh", "task-exists", at=at, ok=False)
        self.assertEqual(exists(tree).returncode, 1)
        self.script("noa-tasks", "noa-tasks.sh", "create", "--main", "--title", "[足場] 開発環境の導入を整える", at=tree)
        for at in (self.repo, tree):
            self.assertEqual(exists(at).returncode, 0)


if __name__ == "__main__":
    unittest.main()
