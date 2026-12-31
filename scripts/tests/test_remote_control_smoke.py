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
