"""Tests scripts/smoke/remote-control.py: python3 -I -B scripts/tests/test_remote_control_smoke.py"""

import contextlib
import importlib.util
import io
import os
import signal
import subprocess
import sys
import tempfile
import unittest
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path
from types import SimpleNamespace
from unittest import mock

SCRIPT = Path(__file__).resolve().parents[1] / "smoke/remote-control.py"
SPEC = importlib.util.spec_from_file_location("remote_control", SCRIPT)
smoke = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(smoke)
PROGRAMS = dict.fromkeys(("Noa", "noa-hub", "remote-control"), "/usr/bin/true")


def is_running(pid):
    return pid in smoke.processes()


class RemoteControlSmoke(unittest.TestCase):
    def setUp(self):
        directory = tempfile.TemporaryDirectory(prefix="nrc-", dir="/tmp")
        self.addCleanup(directory.cleanup)
        self.path = Path(directory.name).resolve()

    def orphan(self, command):
        started = subprocess.run(
            ["/bin/sh", "-c", f"{command} >/dev/null 2>&1 & echo $!"], capture_output=True, text=True, check=True,
        )
        return int(started.stdout)

    def says(self, shell, command):
        done = subprocess.run(
            [shell, "-c", command], env={"HOME": str(self.path)}, capture_output=True, text=True, check=True,
        )
        return done.stdout

    def test_only_what_the_run_started_is_ended(self):
        log = self.path / "log"
        log.touch()
        reader = self.orphan(f"tail -f {log}")
        try:
            world = smoke.World(self.path, PROGRAMS)
            parent = subprocess.Popen(
                ["/bin/sh", "-c", f"tail -f {log} & echo $!; wait"], stdout=subprocess.PIPE, text=True,
            )
            child = int(parent.stdout.readline())
            self.assertLessEqual({parent.pid, child}, set(world.running()))
            parent.kill()
            parent.wait()
            parent.stdout.close()
            self.assertEqual(set(world.running()), {child})
            world.kill_all()
            self.assertFalse(is_running(child))
            self.assertTrue(is_running(reader))
        finally:
            os.kill(reader, signal.SIGKILL)

    def test_a_listing_shows_no_listing_also_while_others_are_made(self):
        with ThreadPoolExecutor(8) as threads:
            listings = list(threads.map(lambda _: smoke.processes(), range(40)))
        children = [process for found in listings for process in found.values() if process.parent == os.getpid()]
        self.assertEqual(children, [])

    def test_no_process_that_starts_during_the_end_is_left(self):
        log = self.path / "log"
        log.touch()
        world = smoke.World(self.path, PROGRAMS)
        with subprocess.Popen(["/bin/sh", "-c", f"while :; do tail -f {log} & /bin/sleep 0.02; done"]) as parent:
            smoke.until("some children", lambda: len(world.running()) > 5)
            world.kill_all()
            self.assertEqual(parent.wait(), -signal.SIGKILL)
        left = [process.command for process in smoke.processes().values() if str(log) in process.command]
        self.assertEqual(left, [])

    def test_a_token_in_the_record_is_told_of_without_its_value(self):
        token = "0123456789abcdef" * 4
        record = self.path / "office.dial.1.in"
        record.write_bytes(b"")
        typed = []

        def order(text):
            typed.append(text.removeprefix("type "))
            record.write_text(token + "." * len(text))
        viewer = SimpleNamespace(
            seen=lambda kind: [{"token": token}], mark=lambda: 0, order=order, prints=lambda text, after: None,
        )
        host = SimpleNamespace(mark=lambda: 0, seen=lambda kind, after: [{"text": typed[0]}])
        run = smoke.Smoke(SimpleNamespace(records=lambda *_: [record]))
        run.viewer, run.host = viewer, host
        with self.assertRaises(smoke.Failed) as failure:
            run.the_hub_sees_no_plain_text()
        said = str(failure.exception)
        self.assertEqual(said, "the hub saw 16 parts of a token in office.dial.1.in")

    def test_a_limit_is_compared_with_the_time_as_it_was_measured(self):
        run = smoke.Smoke(None)
        run.home = run.office = None
        for seconds, holds in ((5.0, True), (5.0004, False)):
            run.cut = lambda killed, stops, seconds=seconds: seconds
            with contextlib.nullcontext() if holds else self.assertRaises(smoke.Failed):
                run.the_line_comes_back()

        half = SimpleNamespace(mark=lambda: 0, wait_for=lambda kind, after: {"at": 1002.0004})
        run.viewer = run.host = half
        run.home = SimpleNamespace(remote=lambda *_: None)
        with mock.patch.object(smoke.time, "time", lambda: 1000.0), self.assertRaises(smoke.Failed):
            run.revoke_ends_the_connection()

    def test_a_marker_is_whole_only_in_the_output_of_its_command(self):
        marker = "0123456789abcdef"
        command = f"echo {smoke.typed_apart(marker)}"
        self.assertNotIn(marker, command)
        for shell in ("/bin/sh", "/bin/zsh"):
            self.assertEqual(self.says(shell, command), f"{marker}\n")

    def test_a_shell_of_a_test_reads_no_startup_file_of_the_person_who_runs_it(self):
        theirs = self.path / "theirs"
        theirs.mkdir()
        (theirs / ".zshenv").write_text("echo from-zshenv\n")
        for variable in ("HOME", "ZDOTDIR"):
            with mock.patch.dict(os.environ, {variable: str(theirs)}):
                self.assertEqual(self.says("/bin/zsh", "echo done"), "done\n")

    def test_a_marker_in_the_pane_of_another_is_astray_typed_or_printed(self):
        markers = {1: "aaaaaaaa", 2: "bbbbbbbb"}
        own = {1: "aaaaaaaa", 2: "bbbbbbbb"}
        self.assertEqual(smoke.astray(markers, own), [])
        self.assertEqual(smoke.astray(markers, own | {2: "bbbbbbbb aaaaaaaa"}), [(1, 2)])
        self.assertEqual(smoke.astray(markers, own | {1: 'aaaaaaaa echo bbbb""bbbb'}), [(2, 1)])

    def test_input_that_also_reaches_a_pane_of_another_host_is_astray(self):
        pids = {"home": {1: 1001, 2: 1002}, "mini": {1: 2001}}
        home, mini = (
            SimpleNamespace(name=name, half=SimpleNamespace(pids=lambda panes=panes: panes))
            for name, panes in pids.items()
        )

        class Viewer:
            runs = smoke.ViewerOfWindows.runs

            def __init__(self, copied=None, to=None):
                self.shown = {name: dict.fromkeys(panes, "") for name, panes in pids.items()}
                self.copied, self.to, self.on_the_way = copied, to, {}

            def types(self, host, pane, text):
                for taken in (*self.on_the_way.pop((host.name, pane), ()), text):
                    said = taken.removeprefix("echo ").replace('""', "").replace("$$", str(pids[host.name][pane]))
                    self.shown[host.name][pane] += f"{taken}\n{said}\n"
                if (host.name, pane) == self.copied:
                    self.on_the_way[self.to] = [text]

            def screens(self, host):
                return dict(self.shown[host.name])

            def shows(self, host, pane, text):
                assert text in self.shown[host.name][pane]

        run = smoke.Smoke(None)
        run.office = SimpleNamespace(half=Viewer())
        run.each_pane_takes_its_own_input(home, mini)
        for copied, to in ((("home", 1), ("mini", 1)), (("mini", 1), ("home", 1)), (("home", 2), ("home", 1))):
            run.office.half = Viewer(copied, to)
            with self.assertRaises(smoke.Failed) as failure:
                run.each_pane_takes_its_own_input(home, mini)
            self.assertIn(f"in another: [({copied}, {to})]", str(failure.exception))

    def test_a_process_runs_until_it_ends_and_its_pid_may_be_given_again(self):
        with subprocess.Popen(["/bin/sleep", "600"]) as sleeper:
            try:
                those = smoke.running_now([sleeper.pid])
                self.assertEqual(smoke.still_running(those), those)
                self.assertEqual(smoke.still_running({(sleeper.pid, "another start")}), set())
            finally:
                sleeper.kill()
        self.assertEqual(smoke.still_running(those), set())
        with self.assertRaises(smoke.Failed):
            smoke.running_now([sleeper.pid])

    def test_one_thing_too_many_fails_the_step_and_is_named(self):
        self.assertEqual(smoke.the_only({7: "pid"}, "the panes of mini"), 7)
        with self.assertRaises(smoke.Failed) as failure:
            smoke.the_only([7, 8], "the panes of mini")
        self.assertEqual(str(failure.exception), "the panes of mini: 1 expected, found [7, 8]")

    def test_what_a_viewer_shows_is_the_last_it_said_of_that_host(self):
        def mirror(device, *panes):
            shown = [{"pane": pane, "state": state} for pane, state in panes]
            return {"event": "mirror", "device": device, "tabs": [{"window": 1, "tab": 2, "panes": shown}]}
        viewer = object.__new__(smoke.ViewerOfWindows)
        viewer.events = [
            mirror("home", (1, "connected")), mirror("mini", (1, "reconnecting")),
            mirror("home", (1, "held by laptop"), (2, "connected")),
        ]
        home, mini, other = (SimpleNamespace(name=name) for name in ("home", "mini", "other"))
        self.assertEqual(viewer.states(home), {1: "held by laptop", 2: "connected"})
        self.assertEqual(viewer.states(mini), {1: "reconnecting"})
        self.assertEqual(viewer.states(other), {})
        self.assertEqual(viewer.states_since(0, home, 1), {"connected", "held by laptop"})
        self.assertEqual(viewer.states_since(1, home, 1), {"held by laptop"})

    def run_main(self, *patches):
        said = io.StringIO()
        with contextlib.ExitStack() as stack:
            stack.enter_context(mock.patch.object(sys, "argv", ["remote-control.py"]))
            stack.enter_context(contextlib.redirect_stdout(said))
            for patch in patches:
                stack.enter_context(patch)
            return smoke.main(), said.getvalue()

    def test_a_build_that_takes_too_long_is_ended_and_fails_the_run(self):
        cargo, pids = self.path / "cargo", self.path / "pids"
        cargo.write_text(f"#!/bin/sh\nsleep 600 &\necho $$ $! > {pids}\nwait\n")
        cargo.chmod(0o700)
        code, said = self.run_main(
            mock.patch.object(smoke, "TAKES_AT_MOST", 3),
            mock.patch.dict(os.environ, {"PATH": f"{self.path}:{os.environ['PATH']}"}),
        )
        self.assertEqual(code, 1)
        self.assertIn("FAIL the build: the 3 s that a run may take are over", said)
        build = [int(pid) for pid in pids.read_text().split()]
        smoke.until("the end of the build", lambda: not any(map(is_running, build)))

    def test_the_time_of_the_build_and_the_end_count(self):
        clock = [0.0]

        class World:
            def __init__(self, *_):
                pass

            def kill_all(self):
                clock[0] += 30

        def build():
            clock[0] += 140
            return PROGRAMS
        code, said = self.run_main(
            mock.patch.object(smoke, "built_programs", build), mock.patch.object(smoke, "World", World),
            mock.patch.object(smoke, "run", lambda _: clock.__setitem__(0, clock[0] + 10)),
            mock.patch.object(smoke.time, "monotonic", lambda: clock[0]),
        )
        self.assertEqual((code, said), (1, "FAIL the run took 180.000 s, and less than 180 s are allowed\n"))


if __name__ == "__main__":
    unittest.main()
