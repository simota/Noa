"""Tests scripts/smoke/remote-preview.py: python3 -I -B scripts/tests/test_remote_preview_smoke.py"""

import contextlib
import importlib.util
import os
import shlex
import signal
import subprocess
import tempfile
import unittest
from pathlib import Path

SCRIPT = Path(__file__).resolve().parents[1] / "smoke/remote-preview.py"
SPEC = importlib.util.spec_from_file_location("remote_preview", SCRIPT)
smoke = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(smoke)
processes, until = smoke.remote_control.processes, smoke.until
NAMES = ("Noa", "noa-hub", "remote-control", "web-preview-control", "far_window")
PROGRAMS = dict.fromkeys(NAMES, "/usr/bin/true")


class RemotePreviewSmoke(unittest.TestCase):
    def orphan(self, command):
        started = subprocess.run(
            ["/bin/bash", "-c", f"{command} >/dev/null 2>&1 & echo $!"], capture_output=True, text=True, check=True,
        )
        pid = int(started.stdout)
        self.addCleanup(self.end, pid)
        return pid

    def end(self, pid):
        with contextlib.suppress(ProcessLookupError):
            os.kill(pid, signal.SIGKILL)

    def service_of(self, directory):
        name = f"{Path(PROGRAMS['web-preview-control']).resolve()} serve --repo={directory}/home/site"
        pid = self.orphan(f"exec -a {shlex.quote(name)} /bin/sleep 600")
        until("the service", lambda: processes()[pid].command.startswith(name))
        return pid

    def test_a_service_without_a_parent_is_ended_and_a_reader_of_a_log_is_not(self):
        with tempfile.TemporaryDirectory(prefix="nrc-", dir="/tmp") as directory:
            path = Path(directory).resolve()
            log = path / "window.log"
            log.touch()
            reader = self.orphan(f"/bin/sh -c 'tail -f {log} & wait'")
            child = until("the child of the reader", lambda: [
                pid for pid, process in processes().items() if process.parent == reader
            ])[0]
            self.addCleanup(self.end, child)
            service, of_another_run = self.service_of(path), self.service_of(f"{path}-other")
            self.assertEqual(processes()[service].parent, 1)
            world = smoke.World(path, PROGRAMS)
            self.assertEqual(set(world.running()), {service})
            world.kill_all()
            left = processes()
            self.assertNotIn(service, left)
            self.assertLessEqual({reader, child, of_another_run}, set(left))


if __name__ == "__main__":
    unittest.main()
