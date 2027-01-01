"""Tests scripts/bench/remote-feel.py: python3 -I -B scripts/tests/test_remote_feel.py"""

import contextlib
import copy
import importlib.util
import io
import json
import os
import select
import socket
import tempfile
import time
import unittest
from pathlib import Path
from types import FunctionType, SimpleNamespace
from unittest import mock

SCRIPT = Path(__file__).resolve().parents[1] / "bench/remote-feel.py"
SPEC = importlib.util.spec_from_file_location("remote_feel", SCRIPT)
feel = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(feel)


def used(milliseconds, of_the_loop=0.0):
    woke = {feel.LOOP_FOR_ORDERS: {"threads": 1, "milliseconds": of_the_loop}} if of_the_loop else {}
    return {"milliseconds": milliseconds, "switches": 1, "threads": 1, "woke": woke}


def pass_on(source, target):
    with contextlib.suppress(OSError):
        while data := source.recv(4096):
            target.sendall(data)
        target.shutdown(socket.SHUT_WR)


class RemoteFeel(unittest.TestCase):
    def test_a_missed_limit_is_never_passed_and_is_not_judged_on_a_loaded_machine(self):
        self.assertEqual(feel.verdict(True, 50.0, 10), "passed")
        self.assertEqual(feel.verdict(False, 10.0, 10), "missed")
        self.assertEqual(feel.verdict(False, 10.1, 10), "not judged")
        for verdicts, code in (
            (["passed", "passed"], 0), (["passed", "not judged"], 2), (["not judged", "missed", "passed"], 1),
        ):
            self.assertEqual(feel.exit_code(verdicts), code)

    def test_a_percentile_is_a_value_that_was_measured(self):
        values = list(range(500, 0, -1))
        self.assertEqual(feel.percentile(values, 95), 475)
        self.assertEqual(feel.percentile(values, 50), 250)
        self.assertEqual(feel.percentile([7], 95), 7)

    def test_every_way_in_which_two_pictures_can_differ_is_found(self):
        bold = "fg Default bg Default underline None CellAttrs(BOLD) link None"
        local = {
            "size": [10, 2], "cursor": [3, 1],
            "rows": [
                {"wrapped": False, "endsWithWidePad": False, "runs": [[3, "one", bold], [7, " " * 7, ""]]},
                {"wrapped": True, "endsWithWidePad": True, "runs": [[10, "two" + " " * 7, ""]]},
            ],
        }
        self.assertIsNone(feel.first_difference(local, copy.deepcopy(local)))
        changes = {
            "size [10, 3] for [10, 2]": lambda it: it.update(size=[10, 3]),
            "cursor [4, 1] for [3, 1]": lambda it: it.update(cursor=[4, 1]),
            "1 rows for 2": lambda it: it["rows"].pop(),
            "row 1 of 2 is wrapped on one side": lambda it: it["rows"][1].update(wrapped=False),
            "row 1 of 2 ends with the filler of a wide character on one side":
                lambda it: it["rows"][1].update(endsWithWidePad=False),
            "row 1 of 2: [10, 'twO       ', ''] for [10, 'two       ', '']":
                lambda it: it["rows"][1]["runs"][0].__setitem__(1, "twO       "),
            f"row 0 of 2: [3, 'one', ''] for [3, 'one', '{bold}']":
                lambda it: it["rows"][0]["runs"][0].__setitem__(2, ""),
            "row 0 of 2: None for [7, '       ', '']": lambda it: it["rows"][0]["runs"].pop(),
        }
        for said, change in changes.items():
            mirrored = copy.deepcopy(local)
            change(mirrored)
            self.assertEqual(feel.first_difference(local, mirrored), said)

    def test_the_loop_that_stands_in_for_the_app_is_not_counted(self):
        runs = {"viewer": used(108.0, of_the_loop=100.0), "host": used(12.0), "local": used(2.0)}
        self.assertEqual(feel.times_the_local_without_the_loop_for_orders(runs), 10.0)

    def test_the_cpu_time_and_the_threads_of_a_process_are_those_it_used(self):
        before, spent = feel.usage(os.getpid()), time.process_time()
        while time.process_time() - spent < 0.1:
            pass
        now = feel.used_between(before, feel.usage(os.getpid()))
        self.assertGreaterEqual(now["milliseconds"], 99)
        self.assertGreaterEqual(sum(of["milliseconds"] for of in now["woke"].values()), 99)

    def test_a_slow_line_keeps_the_bytes_and_takes_the_time_of_the_line(self):
        line = object.__new__(feel.SlowLine)
        near, source = socket.socketpair()
        target, far = socket.socketpair()
        with near, source, target, far:
            sent = bytes(range(256)) * 400
            started = time.monotonic()
            feel.threading.Thread(target=line.carry, args=(source, target), daemon=True).start()
            feel.threading.Thread(target=lambda: (near.sendall(sent), near.shutdown(socket.SHUT_WR))).start()
            arrived = b"".join(iter(lambda: far.recv(65536), b""))
            took = time.monotonic() - started
        self.assertEqual(arrived, sent)
        self.assertGreaterEqual(took, line.one_way + len(sent) / line.bytes_per_second - feel.LATE_WAKE)

    def test_a_lone_key_takes_the_whole_way_of_the_slow_line_also_after_a_rest(self):
        line = object.__new__(feel.SlowLine)
        near, source = socket.socketpair()
        target, far = socket.socketpair()
        with near, source, target, far:
            feel.threading.Thread(target=line.carry, args=(source, target), daemon=True).start()
            for key in (b"a", b"b"):
                started = time.monotonic()
                near.sendall(key)
                self.assertEqual(far.recv(1), key)
                self.assertGreaterEqual(time.monotonic() - started, line.one_way)
                time.sleep(2 * feel.LATE_WAKE)

    def test_four_passages_of_the_slow_line_are_the_round_trip_of_the_spec(self):
        self.assertAlmostEqual(4 * feel.SlowLine.one_way, 0.030)
        self.assertEqual(feel.SlowLine.bytes_per_second * 8, 20_000_000)

    def checks_of_the_echo(self, *added):
        rows = iter([row for more in added for row in (0.2, 0.2 + more, 0.7)])

        def ask(event, verb, rest=""):
            return {"milliseconds": [next(rows)] * rest}
        pane = SimpleNamespace(types=lambda text: None, shows=lambda text: None, ask=ask)
        run = feel.Feel(None)
        run.local = run.mirrored = pane
        run.bare_way = lambda: pane
        with contextlib.redirect_stdout(io.StringIO()):
            run.echo()
            return run.judge_echo(run.runs)

    def test_the_echo_is_judged_by_what_the_remote_way_adds_to_a_local_key(self):
        [check] = self.checks_of_the_echo(*[2.9] * 10)
        self.assertTrue(check.holds())
        [check] = self.checks_of_the_echo(*[2.9] * 9, 12.9)
        self.assertFalse(check.holds())
        self.assertAlmostEqual(check.measured, 12.9)

    def test_the_bare_way_echoes_every_key_it_times(self):
        far = feel.BareWay.start("far-echo", stdout=feel.subprocess.PIPE)
        self.addCleanup(lambda: (far.kill(), far.wait(), far.stdout.close()))
        told, _, _ = select.select([far.stdout], [], [], feel.smoke.READY)
        self.assertTrue(told, "the far end names no port")
        line = socket.create_connection(("127.0.0.1", int(far.stdout.readline())))
        directory = tempfile.TemporaryDirectory()
        self.addCleanup(directory.cleanup)
        entrance = Path(directory.name) / "bare"
        listener = socket.socket(socket.AF_UNIX)
        listener.bind(str(entrance))
        listener.listen()
        listener.settimeout(feel.smoke.READY)
        way = object.__new__(feel.BareWay)
        way.near = feel.BareWay.start(
            "near-keys", entrance, stdin=feel.subprocess.PIPE, stdout=feel.subprocess.PIPE,
        )
        self.addCleanup(lambda: way.near.communicate())
        viewer, _ = listener.accept()
        for used in (listener, viewer, line):
            self.addCleanup(used.close)
        for ends in ((viewer, line), (line, viewer)):
            feel.threading.Thread(target=pass_on, args=ends, daemon=True).start()
        for keys in (3, 2):
            self.assertEqual(len(way.ask("echoed", "echo", keys)["milliseconds"]), keys)

    def run_main(self, *arguments, parts, load):
        directory = tempfile.TemporaryDirectory()
        self.addCleanup(directory.cleanup)
        said, file = io.StringIO(), Path(directory.name) / "feel.json"

        @contextlib.contextmanager
        def no_world(*_):
            yield SimpleNamespace(path=Path(directory.name))
        with (
            mock.patch.object(feel.sys, "argv", ["remote-feel.py", "--json", str(file), *arguments]),
            mock.patch.object(feel.smoke, "built_programs", lambda *_: {}),
            mock.patch.object(feel.smoke, "temporary_world", no_world),
            mock.patch.object(feel.Feel, "devices_join", lambda _: None),
            mock.patch.object(feel.Feel, "PARTS", {name: (None, *part) for name, part in parts.items()}),
            mock.patch.object(feel.os, "getloadavg", lambda: (load, 0, 0)),
            mock.patch.object(feel, "CORES", 10),
            contextlib.redirect_stdout(said),
        ):
            code = feel.main()
        return code, said.getvalue(), json.loads(file.read_text())

    def test_a_part_runs_alone_and_one_that_breaks_off_does_not_stop_the_others(self):
        def breaks_off(_):
            raise feel.smoke.Failed("office: nothing is shown")
        parts = {
            "echo": (breaks_off, feel.Feel.judge_echo),
            "idle": (
                lambda run: run.runs.update(all=[1.0, 2.0]),
                lambda runs: [feel.Check("the larger", max(runs["all"]), 3.0, "ms")],
            ),
        }
        code, said, written = self.run_main(parts=parts, load=4.0)
        self.assertEqual(code, 1)
        self.assertIn("echo: 1-minute load 4.0, 10 cores\n", said)
        self.assertIn("  broken off after the runs above: office: nothing is shown\n", said)
        self.assertRegex(said, r"echo: broken off +– +0 +4\.0–4\.0 +missed\n")
        self.assertRegex(said, r"the larger +2\.00 ms +3 ms +4\.0–4\.0 +passed\n")
        self.assertEqual([part["part"] for part in written["parts"]], ["echo", "idle"])
        self.assertEqual(written["parts"][1]["runs"], {"all": [1.0, 2.0]})
        self.assertEqual(self.run_main(parts=parts, load=40.0)[0], 2)

        def takes_too_long(_):
            raise feel.subprocess.TimeoutExpired("Noa", 30)
        code, said, _ = self.run_main(parts=parts | {"echo": (takes_too_long, feel.Feel.judge_echo)}, load=4.0)
        self.assertEqual(code, 1)
        self.assertRegex(said, "the larger .* passed")
        code, _, written = self.run_main("idle", parts=parts, load=4.0)
        self.assertEqual((code, [part["part"] for part in written["parts"]]), (0, ["idle"]))

    def broken_off(self, part, **stands_in):
        _, *measured_and_judged = feel.Feel.PARTS[part]

        def with_stand_ins(run):
            vars(run).update(stands_in)
            measured_and_judged[0](run)
        code, said, written = self.run_main(parts={part: (with_stand_ins, measured_and_judged[1])}, load=4.0)
        self.assertEqual(code, 1)
        self.assertRegex(said, rf"{part}: broken off +– +0 +4\.0–4\.0 +missed\n")
        self.assertEqual(written["parts"][0]["brokenOff"], "no prompt")
        return said, written["parts"][0]

    def test_the_tries_of_an_interrupt_before_one_that_breaks_off_are_told_and_judged(self):
        half = SimpleNamespace(wait_for=lambda *_: None)
        pane = SimpleNamespace(ask=lambda *_: {"milliseconds": [31.0]})
        for tries, missed in (([140.0, 95.0], ["⌃C, began while mirrored: until still"]), ([95.0], [])):
            stops = mock.Mock(side_effect=[(1.0, 1.0), *((it, 1.0) for it in tries), feel.smoke.Failed("no prompt")])
            said, part = self.broken_off(
                "interrupt", office=SimpleNamespace(half=half), mirrored=pane, flood=lambda *_: None,
                stop_from_the_viewer=stops,
            )
            self.assertIn(f"  began while mirrored: {feel.listed(tries)} ms\n  began before: none\n", said)
            self.assertEqual(part["runs"]["began while mirrored"], tries)
            self.assertEqual([check["what"] for check in part["checks"]], [*missed, "interrupt: broken off"])
            self.assertEqual({check["verdict"] for check in part["checks"]}, {"missed"})

    def test_the_keys_before_a_row_that_breaks_off_are_told_and_judged(self):
        row = {"milliseconds": [0.1] * feel.KEYS_IN_A_ROW}
        slow = {"milliseconds": [9.1] * feel.KEYS_IN_A_ROW}
        pane = SimpleNamespace(
            types=lambda _: None, shows=lambda _: None,
            ask=mock.Mock(side_effect=[row, slow, row, row, feel.smoke.Failed("no prompt")]),
        )
        said, part = self.broken_off("echo", local=pane, mirrored=pane, bare_way=lambda: pane)
        self.assertIn("  local: p50 0.10, p95 0.10, max 0.10 ms of 100 keys\n", said)
        self.assertRegex(said, r"echo: p95 added to 50 keys +9\.00 ms +3 ms +4\.0–4\.0 +missed\n")
        self.assertEqual([len(part["runs"][name]) for name in ("local", "mirrored")], [100, 50])

    def test_the_pictures_before_one_that_breaks_off_are_told_and_judged(self):
        pane = SimpleNamespace(types=lambda _: None, shows=lambda _: None, resizes=lambda _: None)
        pictures = mock.Mock(side_effect=[(30, "1 rows for 30"), feel.smoke.Failed("no prompt")])
        said, part = self.broken_off("screen", local=pane, mirrored=pane, picture=pictures)
        self.assertIn("  alternate screen: 1 rows for 30, 30 rows\n", said)
        self.assertRegex(said, r"same screen: pictures that differ, of 1 +1\.00 +0 +4\.0–4\.0 +missed\n")
        self.assertEqual(part["runs"], {"alternate screen": [30, "1 rows for 30"]})

    def test_the_cpu_times_before_a_process_that_is_gone_are_told(self):
        process = SimpleNamespace(pid=1)
        half = SimpleNamespace(
            process=process, order=lambda _: None, reaches=lambda *_: None, mirrors=lambda _: None,
        )
        device = SimpleNamespace(half=half)
        nothing_used = feel.Usage(0.0, 0, {})
        with (
            mock.patch.object(feel, "usage", side_effect=[nothing_used] * 4 + [feel.smoke.Failed("no prompt")]),
            mock.patch.object(feel, "SETTLES_FOR", 0), mock.patch.object(feel, "IDLE_FOR", 0),
        ):
            said, part = self.broken_off("idle", home=device, mini=device, office=device)
        self.assertIn("  viewer: 0.0 ms CPU and 0 context switches", said)
        self.assertEqual(list(part["runs"]), ["viewer"])

    def test_what_measures_and_judges_a_part_is_callable_in_every_version_of_python(self):
        for name, (_, *measured_and_judged) in feel.Feel.PARTS.items():
            for function in measured_and_judged:
                self.assertIsInstance(function, FunctionType, name)

    def test_every_part_may_break_off_before_its_first_run(self):
        for name, (_, _, judge) in feel.Feel.PARTS.items():
            with self.subTest(name), contextlib.redirect_stdout(io.StringIO()):
                self.assertTrue(all(check.holds() for check in judge({})))


if __name__ == "__main__":
    unittest.main()
