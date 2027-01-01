#!/usr/bin/env python3
"""Usage: python3 -I -B scripts/bench/remote-feel.py [echo] [interrupt] [idle] [screen] [--json FILE]

The feel of a mirrored pane beside a local one (docs/specs/remote-control.md §9, S3), on one Mac.
"""

import argparse
import contextlib
import ctypes
import importlib.util
import json
import math
import os
import queue
import re
import pty
import secrets
import select
import signal
import socket
import subprocess
import sys
import termios
import threading
import time
from pathlib import Path
from typing import NamedTuple

ROOT = Path(__file__).resolve().parents[2]
SPEC = importlib.util.spec_from_file_location("remote_control", ROOT / "scripts/smoke/remote-control.py")
smoke = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(smoke)

TAKES_AT_MOST = 240
CORES = os.cpu_count()
KEYS = 500
KEYS_IN_A_ROW = 50
REST_BETWEEN_KEYS = 0.02
SLOW_KEYS = (3.0, 10.0)
ECHO_ADDS_AT_MOST = 3.0
ROUND_TRIP = 0.030
LINES_OF_A_ROUND_TRIP = 4
BYTES_PER_SECOND = 20_000_000 / 8
PACKET = 4096
LATE_WAKE = 0.005
INTERRUPTS = 10
KEYS_OVER_THE_SLOW_LINE = 5
STOPS_WITHIN = 130.0
FLOODS_FOR = 0.5
TIMES_THE_FLOOD_REPEATS = 2000
PANES = 20
IDLE_FOR = 30
SETTLES_FOR = 3
SAME_ORDER = 10.0
SMALLEST_CPU_TIME = 0.01
LOOP_FOR_ORDERS = "main"
SCREEN = (100, 30)
SCREEN_AFTER_THE_RESIZE = (91, 37)
FLOOD_ROWS = 8000
EQUAL_WITHIN = 15
FLOOD_LINE = re.compile(r"\d{7} flood ")


SEQUENCE_PROGRAM = """stty -echo
cat '{styles}'
cat '{alternate}'
read go
printf '\\033[?1049lresize me\\n'
until [ "$(stty size)" = '{size}' ]; do sleep 0.05; done
echo resized
read go
cat '{flood}'
: > '{flooded}'
stty echo
"""


def styles():
    clear = "\x1b[H\x1b[2J\x1b[3J"
    attributes = "".join(f"\x1b[{number}mattribute {number}\x1b[0m\n" for number in (1, 2, 3, 4, 5, 7, 8, 9, 21, 53))
    underlines = "".join(f"\x1b[4:{kind};58;2;9;8;{kind}munderline {kind}\x1b[0m " for kind in range(1, 6))
    palette = "".join(f"\x1b[38;5;{number};48;5;{255 - number}m{number:4}\x1b[0m" for number in range(256))
    direct = "".join(f"\x1b[38;2;{red};90;200mred {red} \x1b[0m" for red in range(0, 256, 15))
    texts = "日本語の全角文字、한글、e\u0301 n\u0303、👩\u200d💻 👍🏽 🇯🇵\n" + "幅の広い文字が行の端で折り返す。" * 12
    links = "".join(
        f"\x1b]8;id=link-{number};https://example.com/{number}\x1b\\link {number}\x1b]8;;\x1b\\ "
        for number in range(30)
    )
    return f"{clear}{attributes}{underlines}\n{palette}\n{direct}\n{texts}\n{links}\n\x1b[45mpainted\x1b[K\x1b[0m\n"


def alternate():
    boxes = "".join(f"\x1b[{row};{row * 2}H\x1b[4{row % 8}m box {row} \x1b[0m" for row in range(3, 25))
    return f"\x1b[?1049h\x1b[2J\x1b[H{boxes}\x1b[30;1H\x1b[1;35min the alternate screen\x1b[0m"


def flood():
    def line(number):
        link = f"\x1b]8;;https://example.com/{number}\x1b\\link\x1b]8;;\x1b\\" if number % 50 == 0 else "text"
        return f"\x1b[3{number % 8}m{number:07} flood \x1b[{1 + number % 4}mof {link} 日本 e\u0301\x1b[0m\n"
    return "".join(map(line, range(FLOOD_ROWS)))


SEQUENCE = {"styles": styles, "alternate": alternate, "flood": flood}


class SlowLine(smoke.LineToTheHub):
    one_way = ROUND_TRIP / LINES_OF_A_ROUND_TRIP
    bytes_per_second = BYTES_PER_SECOND

    def carry(self, source, target):
        wire = queue.SimpleQueue()
        threading.Thread(target=self.deliver, args=(wire, target, source), daemon=True).start()
        free_at = 0.0
        with contextlib.suppress(OSError):
            while data := source.recv(PACKET):
                now, takes = time.monotonic(), len(data) / self.bytes_per_second
                free_at = max(free_at, now - LATE_WAKE) + takes
                wire.put((max(free_at, now + takes) + self.one_way, data))
                time.sleep(max(0.0, free_at - time.monotonic()))
        wire.put((free_at + self.one_way, b""))

    @staticmethod
    def deliver(wire, *ends):
        with contextlib.suppress(OSError):
            while True:
                at, data = wire.get()
                time.sleep(max(0.0, at - time.monotonic()))
                if not data:
                    break
                ends[0].sendall(data)
        for end in ends:
            with contextlib.suppress(OSError):
                end.shutdown(smoke.socket.SHUT_RDWR)


class World(smoke.World):
    looks_every = 5

    def put_the_recorder_before_noa_hub(self):
        pass


class SlowWorld(World):
    line_to_the_hub = SlowLine


class Check(NamedTuple):
    what: str
    measured: float
    limit: float
    unit: str

    def holds(self):
        return self.measured <= self.limit


def percentile(values, percent):
    return sorted(values)[math.ceil(len(values) * percent / 100) - 1]


def verdict(holds, load, cores):
    if holds:
        return "passed"
    return "not judged" if load > cores else "missed"


def exit_code(verdicts):
    if "missed" in verdicts:
        return 1
    return 2 if "not judged" in verdicts else 0


class Pane:
    def __init__(self, half, pane, host=None):
        self.half, self.pane = half, pane
        self.at = f"{host.name} {pane}" if host else str(pane)

    def ask(self, event, verb, rest=""):
        mark = self.half.mark()
        self.half.order(f"{verb} {self.at} {rest}")
        return self.half.wait_for(event, mark)

    def types(self, text):
        smoke.check(self.ask("typed", "type", text)["accepted"], f"{self.half.name}: pane {self.at} takes no input")

    def pastes(self, text):
        smoke.check(self.ask("typed", "paste", json.dumps(text))["accepted"], f"{self.half.name}: nothing is pasted")

    def text(self):
        return self.ask("text", "text")["text"]

    def shows(self, pattern):
        pattern = re.compile(pattern)
        self.half.reaches(f"showing {pattern.pattern!r} in pane {self.at}", lambda: pattern.search(self.text()))

    def resizes(self, size):
        self.half.order("resize {} {}".format(*size))

    def cells(self):
        return self.ask("cells", "cells")


class BareWay:
    """A terminal that echoes at the far end of the same two SSH connections, without Noa."""

    def __init__(self, viewer):
        mirror = smoke.the_only((viewer.home / "r").rglob("s"), f"the way of {viewer.name} to a host")
        self.entrance = mirror.with_name("bare")
        self.far = self.start("far-echo", stdout=subprocess.PIPE)
        port = self.far.stdout.readline().strip()
        smoke.check(port, "the far end of the bare way did not start")
        subprocess.run(
            [smoke.SSH, "-F", "none", "-S", mirror.with_name("c"), "-O", "forward",
             "-L", f"{self.entrance}:localhost:{port}", "host"],
            check=True, capture_output=True, timeout=smoke.READY,
        )
        self.near = self.start("near-keys", self.entrance, stdin=subprocess.PIPE, stdout=subprocess.PIPE)

    @staticmethod
    def start(*arguments, **streams):
        return subprocess.Popen([sys.executable, "-I", "-B", __file__, *arguments], text=True, **streams)

    def ask(self, _, verb, keys):
        smoke.check(verb == "echo", f"the bare way knows no {verb}")
        self.near.stdin.write(f"{keys}\n")
        self.near.stdin.flush()
        answer = self.near.stdout.readline()
        smoke.check(answer, "the bare way broke off")
        return json.loads(answer)


def far_echo():
    with socket.create_server(("127.0.0.1", 0)) as server:
        print(server.getsockname()[1], flush=True)
        line, _ = server.accept()
    line.setsockopt(socket.IPPROTO_TCP, socket.TCP_NODELAY, 1)
    child, terminal = pty.fork()
    if child == 0:
        os.execv("/bin/sh", ["sh", "-c", "exec cat > /dev/null"])
    modes = termios.tcgetattr(terminal)
    modes[3] &= ~termios.ICANON
    termios.tcsetattr(terminal, termios.TCSANOW, modes)
    with line:
        while True:
            ready, _, _ = select.select([line, terminal], [], [])
            if line in ready:
                if not (keys := line.recv(4096)):
                    return
                os.write(terminal, keys)
            if terminal in ready:
                line.sendall(os.read(terminal, 4096))


def near_keys(entrance):
    def echo_time(line):
        time.sleep(REST_BETWEEN_KEYS)
        pressed = time.monotonic()
        line.sendall(b"k")
        smoke.check(line.recv(4096) == b"k", "the bare way does not echo the key")
        return (time.monotonic() - pressed) * 1000

    with socket.socket(socket.AF_UNIX) as line:
        line.connect(entrance)
        for keys in sys.stdin:
            print(json.dumps({"milliseconds": [echo_time(line) for _ in range(int(keys))]}), flush=True)


class Usage(NamedTuple):
    milliseconds: float
    switches: int
    threads: dict


class TaskInfo(ctypes.Structure):
    _fields_ = [
        *((name, ctypes.c_uint64) for name in ("virtual", "resident", "user", "system", "user_now", "system_now")),
        *((name, ctypes.c_int32) for name in (
            "policy", "faults", "pageins", "cow_faults", "sent", "received", "mach", "unix", "switches", "threads",
            "running", "priority",
        )),
    ]


class ThreadInfo(ctypes.Structure):
    _fields_ = [
        ("user", ctypes.c_uint64), ("system", ctypes.c_uint64), ("numbers", ctypes.c_int32 * 8),
        ("name", ctypes.c_char * 64),
    ]


class Timebase(ctypes.Structure):
    _fields_ = [("numerator", ctypes.c_uint32), ("denominator", ctypes.c_uint32)]


# Flavors of proc_pidinfo in <sys/proc_info.h>.
PROC_PIDTASKINFO = 4
PROC_PIDTHREADINFO = 5
PROC_PIDLISTTHREADS = 6


def usage(pid):
    system = ctypes.CDLL(None, use_errno=True)
    system.proc_pidinfo.argtypes = [
        ctypes.c_int, ctypes.c_int, ctypes.c_uint64, ctypes.c_void_p, ctypes.c_int,
    ]
    timebase = Timebase()
    system.mach_timebase_info(ctypes.byref(timebase))

    def ask(flavor, answer, about=0):
        size = system.proc_pidinfo(pid, flavor, about, ctypes.byref(answer), ctypes.sizeof(answer))
        return size
    task = TaskInfo()
    smoke.check(ask(PROC_PIDTASKINFO, task) == ctypes.sizeof(task), f"no CPU time of process {pid}")
    handles = (ctypes.c_uint64 * 4096)()
    count = ask(PROC_PIDLISTTHREADS, handles) // ctypes.sizeof(ctypes.c_uint64)
    threads = {}
    for handle in handles[:count]:
        thread = ThreadInfo()
        if ask(PROC_PIDTHREADINFO, thread, handle) == ctypes.sizeof(thread):
            threads[handle] = (thread.name.decode() or "unnamed", (thread.user + thread.system) / 1e6)
    ticks = (task.user + task.system) * timebase.numerator / timebase.denominator
    return Usage(ticks / 1e6, task.switches, threads)


def used_between(before, after):
    woke = {}
    for handle, (name, milliseconds) in after.threads.items():
        used = milliseconds - before.threads.get(handle, (name, 0.0))[1]
        if used > 0:
            count, total = woke.get(name, (0, 0.0))
            woke[name] = (count + 1, total + used)
    return {
        "milliseconds": round(after.milliseconds - before.milliseconds, 2),
        "switches": after.switches - before.switches,
        "threads": len(after.threads),
        "woke": {name: {"threads": count, "milliseconds": round(total, 2)} for name, (count, total) in woke.items()},
    }


def times_the_local_without_the_loop_for_orders(runs):
    used = {
        name: used["milliseconds"] - used["woke"].get(LOOP_FOR_ORDERS, {"milliseconds": 0.0})["milliseconds"]
        for name, used in runs.items()
    }
    return (used["viewer"] + used["host"]) / max(used["local"], SMALLEST_CPU_TIME)


def first_difference(local, mirrored):
    for what in ("size", "cursor"):
        if local[what] != mirrored[what]:
            return f"{what} {mirrored[what]} for {local[what]}"
    rows = len(local["rows"]), len(mirrored["rows"])
    if rows[0] != rows[1]:
        return f"{rows[1]} rows for {rows[0]}"
    for number, (there, here) in enumerate(zip(local["rows"], mirrored["rows"])):
        for mark, said in (("wrapped", "is wrapped"), ("endsWithWidePad", "ends with the filler of a wide character")):
            if there[mark] != here[mark]:
                return f"row {number} of {rows[0]} {said} on one side"
        if there["runs"] != here["runs"]:
            pairs = zip(there["runs"] + [None], here["runs"] + [None])
            run = next((pair for pair in pairs if pair[0] != pair[1]))
            return f"row {number} of {rows[0]}: {run[1]} for {run[0]}"
    return None


class Feel(smoke.Smoke):
    def __init__(self, world):
        super().__init__(world)
        self.runs = {}

    def devices_join(self):
        self.home, self.mini, self.office = (smoke.Device(self.world, name) for name in ("home", "mini", "office"))
        for device in (self.home, self.mini, self.office):
            device.join()
        for host in (self.home, self.mini):
            host.start_host_of_windows()
        self.office.start_viewer_of_windows()
        self.open_windows(self.office, self.home)
        self.office.half.mirrors(self.home)
        pane = smoke.the_only(self.home.half.pids(), "the panes of home")
        self.mirrored = Pane(self.office.half, pane, self.home)
        self.at_home = Pane(self.home.half, pane)
        self.local = Pane(self.mini.half, smoke.the_only(self.mini.half.pids(), "the panes of mini"))
        for shown in (self.mirrored, self.local):
            shown.shows(r"(?m)^%\s*$")
            shown.resizes(SCREEN)
            shown.types("until [ \"$(stty size)\" = '{1} {0}' ]; do sleep 0.05; done; echo resi\"\"zed".format(*SCREEN))
            shown.shows("resized")

    def bare_way(self):
        return BareWay(self.office)

    def echo(self):
        ways = {"local": self.local, "mirrored": self.mirrored, "bare": self.bare_way()}
        ready = secrets.token_hex(4)
        for pane in (self.local, self.mirrored):
            pane.types(f"stty -icanon; echo {smoke.typed_apart(ready)}; cat > /dev/null")
            pane.shows(ready)
        self.runs |= {name: [] for name in ways}
        for _ in range(KEYS // KEYS_IN_A_ROW):
            for name, pane in ways.items():
                self.runs[name] += pane.ask("echoed", "echo", KEYS_IN_A_ROW)["milliseconds"]

    @staticmethod
    def judge_echo(times):
        adds = [mirrored - local for mirrored, local in zip(times.get("mirrored", []), times.get("local", []))]
        for name, values in (times | {"adds": adds}).items():
            if values:
                print(
                    f"  {name}: p50 {percentile(values, 50):.2f}, p95 {percentile(values, 95):.2f}, "
                    f"max {max(values):.2f} ms of {len(values)} keys"
                )
                over = ", ".join(f"{sum(value > limit for value in values)} over {limit:g} ms" for limit in SLOW_KEYS)
                print(f"    p99 {percentile(values, 99):.2f} ms, {over}")
        if not adds:
            return []
        rows = [percentile(adds[at:at + KEYS_IN_A_ROW], 95) for at in range(0, len(adds), KEYS_IN_A_ROW)]
        print(f"  p95 added in each row of {KEYS_IN_A_ROW} keys: {listed(rows)} ms")
        return [Check(f"echo: p95 added to {len(adds)} keys", percentile(adds, 95), ECHO_ADDS_AT_MOST, "ms")]

    def flood(self, pane, seen_in):
        pane.types(f"sh {self.flood_program}")
        seen_in.shows(FLOOD_LINE)
        time.sleep(FLOODS_FOR)

    def stop_from_the_viewer(self):
        home = self.home.half
        mark = home.mark()
        home.order(f"watch {self.at_home.at}")
        viewer = self.mirrored.ask("stopped", "interrupt")
        host = home.wait_for("stopped", mark)
        for half, stopped in ((home, host), (self.office.half, viewer)):
            smoke.check(stopped["isAtAPrompt"], f"{half.name} shows no prompt after ⌃C:\n{stopped['text']}")
        smoke.check(
            viewer["text"] == host["text"], f"after ⌃C home shows\n{host['text']}\nand office\n{viewer['text']}",
        )
        since = viewer["since"]
        return (viewer["changed"] - since) * 1000, (host["changed"] - since) * 1000

    def interrupt(self):
        lines, self.flood_program = self.world.path / "lines", self.world.path / "flood"
        lines.write_text("".join(
            f"\x1b[3{number % 8}m{number:07} flood \x1b[0m{'of a long build log ' * 3}\n" for number in range(80_000)
        ))
        self.flood_program.write_text(f"exec cat {f'{lines} ' * TIMES_THE_FLOOD_REPEATS}\n")
        office = self.office.half
        runs = self.runs
        keys = self.mirrored.ask("echoed", "echo", KEYS_OVER_THE_SLOW_LINE)["milliseconds"]
        runs["a key and its echo over the slow line"] = keys
        self.stop_from_the_viewer()
        smoke.check(min(keys) >= ROUND_TRIP * 1000, "the line is faster than it says")
        runs |= {"began while mirrored": [], "began before": [], "host after ⌃C": [], "next one": []}
        for _ in range(INTERRUPTS):
            self.flood(self.mirrored, self.mirrored)
            runs["began while mirrored"].append(self.stop_from_the_viewer()[0])
        for _ in range(INTERRUPTS):
            office.order(f"close-window {self.mirrored.at}")
            office.reaches("closing its window of home", lambda: not office.tabs(self.home))
            self.flood(self.at_home, self.at_home)
            office.order("open home")
            office.mirrors(self.home)
            self.mirrored.shows(FLOOD_LINE)
            viewer, host = self.stop_from_the_viewer()
            runs["began before"].append(viewer - host)
            runs["host after ⌃C"].append(host)
            self.flood(self.mirrored, self.mirrored)
            runs["next one"].append(self.stop_from_the_viewer()[0])

    @staticmethod
    def judge_interrupt(runs):
        for name, values in runs.items():
            print(f"  {name}: {listed(values)} ms" if values else f"  {name}: none")
        limited = {
            "began while mirrored": "⌃C, began while mirrored: until still",
            "began before": "⌃C, began before: after the host",
            "next one": "⌃C, the one after it: until still",
        }
        return [Check(what, max(runs[name]), STOPS_WITHIN, "ms") for name, what in limited.items() if runs.get(name)]

    def idle(self):
        for host in (self.home.half, self.mini.half):
            for _ in range(PANES - 1):
                host.order("new-tab")
            host.reaches(f"{PANES} panes", lambda host=host: len(host.pids()) == PANES)
        self.office.half.mirrors(self.home)
        time.sleep(SETTLES_FOR)
        halves = {"viewer": self.office.half, "host": self.home.half, "local": self.mini.half}
        before = {name: usage(half.process.pid) for name, half in halves.items()}
        time.sleep(IDLE_FOR)
        for name, half in halves.items():
            self.runs[name] = used_between(before[name], usage(half.process.pid))

    @staticmethod
    def judge_idle(runs):
        for name, used in runs.items():
            woke = ", ".join(
                f"{thread} ×{of['threads']} {of['milliseconds']} ms"
                for thread, of in sorted(used["woke"].items(), key=lambda it: -it[1]["milliseconds"])
            )
            print(
                f"  {name}: {used['milliseconds']} ms CPU and {used['switches']} context switches in {IDLE_FOR} s, "
                f"{used['threads']} threads; woke: {woke or 'none'}"
            )
        if len(runs) < 3:
            return []
        times = times_the_local_without_the_loop_for_orders(runs)
        return [Check(f"idle: CPU of {PANES} mirrored panes to local", times, SAME_ORDER, "×")]

    def screen(self):
        flooded, program = self.world.path / "flooded", self.world.path / "sequence"
        pieces = {name: self.world.path / name for name in ("styles", "alternate", "flood")}
        for name, piece in pieces.items():
            piece.write_text(SEQUENCE[name]())
        program.write_text(SEQUENCE_PROGRAM.format(
            **pieces, flooded=flooded, size="{1} {0}".format(*SCREEN_AFTER_THE_RESIZE),
        ))
        both, pictures = (self.local, self.mirrored), self.runs
        for pane in both:
            pane.types(f"sh {program}")
            pane.shows("in the alternate screen")
        pictures["alternate screen"] = self.picture()
        for pane in both:
            pane.types("")
            pane.shows("resize me")
            pane.resizes(SCREEN_AFTER_THE_RESIZE)
            pane.shows("resized")
        pictures["after the resize"] = self.picture()
        for pane in both:
            pane.types("")
            pane.shows(FLOOD_LINE)
            pane.ask("scrolled", "scroll", 20)
            smoke.until("the end of the flood", flooded.exists)
            flooded.unlink()
            pane.ask("scrolled", "scroll", 0)
            pane.shows(r"(?m)^%\s*$")
            pane.pastes("echo 'pasted é 日本'\necho 'and a second line'")
            pane.shows("and a second line")
            pane.types("")
            pane.shows(r"(?m)^and a second line\s*$")
        pictures["flood, scrolling, paste"] = self.picture()

    @staticmethod
    def judge_screen(pictures):
        found = [difference for _, difference in pictures.values() if difference]
        for when, (rows, difference) in pictures.items():
            print(f"  {when}: {difference or 'equal'}, {rows} rows")
        return [Check(f"same screen: pictures that differ, of {len(pictures)}", len(found), 0, "")]

    def picture(self):
        def compare():
            local, mirrored = self.local.cells(), self.mirrored.cells()
            return len(local["rows"]), first_difference(local, mirrored)
        with contextlib.suppress(smoke.Failed):
            smoke.until("equal screens", lambda: compare()[1] is None, EQUAL_WITHIN)
        return compare()


Feel.PARTS = {
    "echo": (World, Feel.echo, Feel.judge_echo), "interrupt": (SlowWorld, Feel.interrupt, Feel.judge_interrupt),
    "idle": (World, Feel.idle, Feel.judge_idle), "screen": (SlowWorld, Feel.screen, Feel.judge_screen),
}


def listed(values):
    return " ".join(f"{value:.1f}" for value in values)


def measure(name, programs, deadline):
    kind, part, judge = Feel.PARTS[name]
    load = os.getloadavg()[0]
    print(f"{name}: 1-minute load {load:.1f}, {CORES} cores", flush=True)
    runs, broken_off = {}, None
    try:
        signal.setitimer(signal.ITIMER_REAL, max(0.001, deadline - time.monotonic()))
        with smoke.temporary_world(kind, programs) as world:
            feel = Feel(world)
            runs = feel.runs
            feel.devices_join()
            part(feel)
    except (smoke.Failed, smoke.OutOfTime, OSError, subprocess.SubprocessError) as failure:
        broken_off = str(failure)
    finally:
        signal.setitimer(signal.ITIMER_REAL, 0)
    checks = judge(runs)
    if broken_off is not None:
        print(f"  broken off after the runs above: {broken_off}")
        checks = [check for check in checks if not check.holds()] + [Check(f"{name}: broken off", math.inf, 0, "")]
    load_after = os.getloadavg()[0]
    print(f"  1-minute load after it {load_after:.1f}", flush=True)
    verdicts = [verdict(check.holds(), max(load, load_after), CORES) for check in checks]
    return {
        "part": name, "load": load, "loadAfter": load_after, "runs": runs, "brokenOff": broken_off,
        "checks": [
            {"what": check.what, "measured": None if math.isinf(check.measured) else check.measured,
             "limit": check.limit, "unit": check.unit, "verdict": said}
            for check, said in zip(checks, verdicts)
        ],
    }


def table(parts):
    rows = [("what", "measured", "limit", "load", "verdict")]
    for part in parts:
        load = f"{part['load']:.1f}–{part['loadAfter']:.1f}"
        for check in part["checks"]:
            measured = "–" if check["measured"] is None else f"{check['measured']:.2f} {check['unit']}".strip()
            rows.append((check["what"], measured, f"{check['limit']:g} {check['unit']}".strip(), load, check["verdict"]))
    widths = [max(map(len, column)) for column in zip(*rows)]
    return "\n".join("  ".join(cell.ljust(width) for cell, width in zip(row, widths)).rstrip() for row in rows)


def out_of_time(*_):
    raise smoke.OutOfTime(f"the {TAKES_AT_MOST} s that a run may take are over")


def main():
    parser = argparse.ArgumentParser(description="The feel of a mirrored pane beside a local one, on one Mac.")
    parser.add_argument("parts", nargs="*", metavar="PART", help=f"{', '.join(Feel.PARTS)}; all of them without one")
    parser.add_argument("--json", type=Path, default=ROOT / "target/remote-feel.json", metavar="FILE")
    options = parser.parse_args()
    if unknown := set(options.parts) - set(Feel.PARTS):
        parser.error(f"no part {', '.join(sorted(unknown))}")
    signal.signal(signal.SIGTERM, lambda *_: sys.exit(1))
    signal.signal(signal.SIGALRM, out_of_time)
    try:
        programs = smoke.built_programs("--release")
    except smoke.Failed as failure:
        print(failure)
        return 1
    started = time.monotonic()
    names = [name for name in Feel.PARTS if not options.parts or name in options.parts]
    parts = [measure(name, programs, started + TAKES_AT_MOST) for name in names]
    took = time.monotonic() - started
    print(f"\n{table(parts)}\n{took:.0f} s without the build")
    options.json.write_text(json.dumps({"cores": CORES, "seconds": round(took, 1), "parts": parts}, indent=1) + "\n")
    print(f"written to {options.json}")
    return exit_code([check["verdict"] for part in parts for check in part["checks"]])


if __name__ == "__main__":
    if sys.argv[1:] == ["far-echo"]:
        sys.exit(far_echo())
    if sys.argv[1:2] == ["near-keys"]:
        sys.exit(near_keys(*sys.argv[2:]))
    sys.exit(main())
