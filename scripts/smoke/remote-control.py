#!/usr/bin/env python3
"""Usage: python3 -I -B scripts/smoke/remote-control.py [--json]

The acceptance criteria of the stages S1 and S2 in docs/specs/remote-control.md, on one machine.
"""

import argparse
import contextlib
import json
import os
import re
import secrets
import shlex
import shutil
import signal
import socket
import stat
import subprocess
import sys
import tempfile
import threading
import time
from pathlib import Path
from typing import NamedTuple

ROOT = Path(__file__).resolve().parents[2]
USER = subprocess.run(["/usr/bin/id", "-un"], capture_output=True, text=True, check=True).stdout.strip()
SSH = "/usr/bin/ssh"
SSHD = "/usr/sbin/sshd"
SSH_KEYGEN = "/usr/bin/ssh-keygen"
HUB = "hub.test"
READY = 30
BACK_WITHIN = 5
REVOKED_WITHIN = 2
LINE_STOPS_FOR = 3
TAKES_AT_MOST = 180
LOOKS_EVERY = 0.2
PANES = 30
PANES_OF_A_FULL_TAB = 9
PART = 8
SWAP_HIDDEN_FROM_OFFICE = "swap-hidden-from-office"
OTHER_KEY = "the device has another key than the one that was approved"


class Process(NamedTuple):
    parent: int
    start: str
    command: str


class Failed(Exception):
    pass


class OutOfTime(Exception):
    pass


def check(condition, message):
    if not condition:
        raise Failed(message)


def until(what, ready, within=READY):
    deadline = time.monotonic() + within
    while not (value := ready()):
        check(time.monotonic() < deadline, f"{what}: not within {within} s")
        time.sleep(0.02)
    return value


def the_only(found, what):
    found = list(found)
    check(len(found) == 1, f"{what}: 1 expected, found {found}")
    return found[0]


def typed_apart(marker):
    return f'{marker[:4]}""{marker[4:]}'


def astray(markers, screens):
    return [
        (pane, other) for pane, marker in markers.items() for other, text in screens.items()
        if other != pane and (marker in text or typed_apart(marker) in text)
    ]


def record_noa_hub(program, hub, *arguments):
    device = arguments[arguments.index("--device") + 1]
    command = os.environ.get("SSH_ORIGINAL_COMMAND", "")
    verb = (command.split() + ["none", "none"])[1]
    base = f"{hub}/record/{device}.{verb}.{time.time_ns()}.{os.getpid()}"
    Path(f"{base}.command").write_text(command)
    child = subprocess.Popen([program, *arguments], stdin=subprocess.PIPE, stdout=subprocess.PIPE)

    def copy(source, target, kept):
        hidden_swap = Path(hub, SWAP_HIDDEN_FROM_OFFICE)
        with open(kept, "wb", buffering=0) as kept, contextlib.suppress(OSError):
            while data := os.read(source, 65536):
                if (device, verb) == ("office", "list") and hidden_swap.exists():
                    named_key, approved_key = hidden_swap.read_bytes().split()
                    data = data.replace(named_key, approved_key)
                kept.write(data)
                while data:
                    data = data[os.write(target, data):]

    def feed():
        copy(0, child.stdin.fileno(), f"{base}.in")
        child.stdin.close()

    threading.Thread(target=feed, daemon=True).start()
    copy(child.stdout.fileno(), 1, f"{base}.out")
    child.stdout.close()
    with contextlib.suppress(OSError), socket.socket(fileno=os.dup(1)) as output:
        output.shutdown(socket.SHUT_WR)
    os.close(1)
    os._exit(child.wait() % 256)


ONE_LISTING = threading.Lock()


def processes():
    with ONE_LISTING, subprocess.Popen(
        ["ps", "-A", "-ww", "-o", "pid=,ppid=,stat=,lstart=,command="],
        stdout=subprocess.PIPE, text=True, errors="replace", env={"LC_ALL": "C", "PATH": "/usr/bin:/bin"},
    ) as listing:
        listed = listing.stdout.read()
    check(listing.returncode == 0, f"ps exits {listing.returncode}")
    found = {}
    for line in listed.splitlines():
        pid, parent, state, *start = line.split(None, 8)
        if not state.startswith("Z") and int(pid) != listing.pid:
            found[int(pid)] = Process(int(parent), " ".join(start[:5]), "".join(start[5:]))
    return found


def running_now(pids):
    found = processes()
    missing = [pid for pid in pids if pid not in found]
    check(not missing, f"the processes {missing} do not run")
    return {(pid, found[pid].start) for pid in pids}


def still_running(those):
    return those & {(pid, process.start) for pid, process in processes().items()}


class LineToTheHub:
    def __init__(self, path, config, log):
        self.works = threading.Event()
        self.works.set()
        self.path, self.config, self.log = path, config, log
        self.sshds = []
        self.listener = socket.socket(socket.AF_UNIX)
        self.listener.bind(str(path))
        self.listener.listen()
        threading.Thread(target=self.serve, daemon=True).start()

    def serve(self):
        with contextlib.suppress(OSError):
            while True:
                outside, _ = self.listener.accept()
                # OpenSSH audit-bsm.c: sshd ends a login whose stdin has no IP address.
                with socket.create_server(("127.0.0.1", 0)) as server:
                    inside = socket.create_connection(server.getsockname())
                    theirs, _ = server.accept()
                with theirs, open(self.log, "ab") as log:
                    self.sshds.append(subprocess.Popen(
                        [SSHD, "-i", "-e", "-f", self.config], stdin=theirs, stdout=theirs, stderr=log,
                    ))
                for ends in ((outside, inside), (inside, outside)):
                    threading.Thread(target=self.carry, args=ends, daemon=True).start()

    def carry(self, source, target):
        with contextlib.suppress(OSError):
            while data := source.recv(65536):
                self.works.wait()
                target.sendall(data)
        self.works.wait()
        for end in (source, target):
            with contextlib.suppress(OSError):
                end.shutdown(socket.SHUT_RDWR)

    def end(self):
        self.works.set()
        self.listener.close()
        os.unlink(self.path)
        for sshd in self.sshds:
            sshd.terminate()
        for sshd in self.sshds:
            sshd.wait(READY)


class Half:
    def __init__(self, name, command, environment):
        self.name = name
        self.events = []
        self.news = threading.Condition()
        self.errors = tempfile.TemporaryFile()
        self.process = subprocess.Popen(
            command, env=environment, stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=self.errors, text=True,
        )
        self.reader = threading.Thread(target=self.read, daemon=True)
        self.reader.start()

    def read(self):
        for line in self.process.stdout:
            with self.news:
                self.events.append(json.loads(line) | {"at": time.time(), "number": len(self.events) + 1})
                self.news.notify_all()
        with self.news:
            self.news.notify_all()

    def mark(self):
        return len(self.events)

    def seen(self, kind, after=0):
        return [event for event in self.events[after:] if event["event"] == kind]

    def wait(self, what, matches, after=0, within=READY):
        deadline = time.monotonic() + within
        with self.news:
            while True:
                for event in self.events[after:]:
                    if matches(event):
                        return event
                after = max(after, len(self.events))
                left = deadline - time.monotonic()
                if left <= 0 or not self.reader.is_alive():
                    break
                self.news.wait(left)
        raise self.failure(what, within)

    def reaches(self, what, ready, within=READY):
        deadline = time.monotonic() + within
        while not (value := ready()):
            if time.monotonic() >= deadline or not self.reader.is_alive():
                raise self.failure(what, within)
            with self.news:
                self.news.wait(0.05)
        return value

    def failure(self, what, within):
        self.errors.seek(0)
        last = [
            str({key: value for key, value in event.items() if key != "token"})[:300]
            for event in self.events if event["event"] not in ("output", "typed", "screens")
        ][-4:]
        return Failed(
            f"{self.name}: {what}: not within {within} s; last events {last} "
            f"{self.errors.read().decode(errors='replace')[-400:]}"
        )

    def wait_for(self, kind, after=0, **fields):
        def matches(event):
            return event["event"] == kind and all(event[key] == value for key, value in fields.items())
        return self.wait(f"{kind} {fields or ''}".strip(), matches, after)

    def order(self, text):
        self.process.stdin.write(text + "\n")
        self.process.stdin.flush()

    def prints(self, text, after):
        printed = ""

        def matches(event):
            nonlocal printed
            printed += event["text"] if event["event"] == "output" else ""
            return text in printed
        return self.wait(f"printing {text[:40]!r}", matches, after)

    def end(self):
        self.process.stdin.close()
        try:
            code = self.process.wait(READY)
        except subprocess.TimeoutExpired:
            raise Failed(f"{self.name} did not end within {READY} s") from None
        self.reader.join()
        check(code == 0, f"{self.name} ended with {code}")


class HostOfWindows(Half):
    def tabs(self):
        return self.seen("windows")[-1]["tabs"]

    def pids(self):
        return {pane["pane"]: pane["pid"] for tab in self.tabs() for pane in tab["panes"]}


class ViewerOfWindows(Half):
    def tabs(self, host):
        mirrors = [event for event in self.seen("mirror") if event["device"] == host.name]
        return mirrors[-1]["tabs"] if mirrors else []

    def states(self, host):
        return {pane["pane"]: pane["state"] for tab in self.tabs(host) for pane in tab["panes"]}

    def states_since(self, mark, host, pane):
        mirrors = [event for event in self.seen("mirror", mark) if event["device"] == host.name]
        panes = [shown for event in mirrors for tab in event["tabs"] for shown in tab["panes"]]
        return {shown["state"] for shown in panes if shown["pane"] == pane}

    def screens(self, host):
        mark = self.mark()
        self.order(f"screens {host.name}")
        shown = self.wait_for("screens", mark, device=host.name)["panes"]
        return {int(pane): text for pane, text in shown.items()}

    def types(self, host, pane, text):
        mark = self.mark()
        self.order(f"type {host.name} {pane} {text}")
        check(self.wait_for("typed", mark)["accepted"], f"{self.name}: pane {pane} of {host.name} takes no input")

    def shows(self, host, pane, text):
        self.reaches(
            f"showing {text!r} in pane {pane} of {host.name}", lambda: text in self.screens(host).get(pane, ""),
        )

    def runs(self, host, pane, command="echo {}"):
        marker = secrets.token_hex(8)
        self.types(host, pane, command.format(typed_apart(marker)))
        self.shows(host, pane, marker)
        return marker

    def mirrors(self, host, state="connected"):
        def matches():
            states = self.states(host).values()
            return places(self.tabs(host)) == places(host.half.tabs()) and all(now == state for now in states)
        self.reaches(f"showing the windows of {host.name} as they are there, every pane {state}", matches)


def places(tabs):
    by_window = sorted(tabs, key=lambda tab: tab["window"])
    return [(tab["window"], tab["tab"], [pane["pane"] for pane in tab["panes"]]) for tab in by_window]


class Device:
    def __init__(self, world, name, home=None):
        self.world, self.name = world, name
        self.entrance = world.entrance
        self.home = world.path / (home or name)
        self.home.mkdir(mode=0o700)
        (self.home / ".ssh").mkdir(mode=0o700)
        shutil.copy(world.known_hosts, self.home / ".ssh/known_hosts")
        (self.home / ".zshrc").write_text("PS1='%% '\n")
        self.environment = {
            "HOME": str(self.home), "USER": USER, "LOGNAME": USER, "LANG": "C.UTF-8", "SHELL": "/bin/zsh",
            "TMPDIR": str(self.home), "PATH": f"{world.path / 'bin'}:/usr/bin:/bin:/usr/sbin:/sbin",
        }

    def remote(self, *arguments):
        done = subprocess.run(
            [self.world.noa, "+remote", *arguments],
            env=self.environment, stdin=subprocess.DEVNULL, capture_output=True, text=True, timeout=READY,
        )
        said = done.stderr.strip()
        check(done.returncode == 0, f"{self.name}: Noa +remote {' '.join(arguments)} exits {done.returncode}: {said}")
        return done.stdout

    def devices(self):
        return json.loads(self.remote("devices", "--json"))

    def fingerprint(self):
        return self.devices()["fingerprint"]

    def pending(self, name):
        return [request for request in self.devices()["pending"] if request["name"] == name]

    def approve(self, role, other):
        until(f"{self.name}: a request of {other.name}", lambda: self.pending(other.name))
        self.remote("approve", role, other.name, "--fingerprint", other.fingerprint())

    def data(self):
        return next(self.home.rglob("device_ed25519")).parent

    def public_key(self):
        done = subprocess.run(
            [SSH_KEYGEN, "-y", "-f", self.data() / "device_ed25519"], capture_output=True, text=True, check=True,
        )
        return done.stdout.split()[1]

    def join(self):
        joined = self.remote("join", f"{USER}@{HUB}", "--name", self.name, "--noa-hub", str(self.world.noa_hub))
        config = Path(re.search(r"^Add these lines to (.*):$", joined, re.M)[1])
        check(config.is_relative_to(self.home), f"{self.name}: join names the config {config}")
        config.parent.mkdir(parents=True)
        lines = re.findall(r"^  (remote-.*)$", joined, re.M)
        config.write_text("\n".join(lines) + "\n")
        self.hub = dict(line.split(" = ") for line in lines)["remote-hub"]
        check(self.devices()["name"] == self.name, f"{self.name}: its config does not name it")
        self.world.put_the_recorder_before_noa_hub()

    def start(self, role, *arguments, kind=Half):
        return kind(
            f"{self.home.name} ({role})",
            [self.world.half, role, self.hub, str(self.entrance), *arguments],
            self.environment,
        )

    def start_host(self):
        return self.start("host", self.name, self.world.host_program)

    def start_viewer(self, host):
        return self.start("viewer", host.name)

    def start_host_of_windows(self):
        self.half = self.start("host-of-windows", self.name, self.world.host_program, kind=HostOfWindows)
        self.half.wait_for("online")

    def start_viewer_of_windows(self):
        self.half = self.start("viewer-of-windows", self.name, kind=ViewerOfWindows)

    def outer_ssh(self):
        mark = f"{self.home}/r/"
        found = [
            pid for pid, process in self.world.running().items()
            if process.command.startswith(f"{SSH} ") and mark in process.command
            and "ControlMaster=yes" in process.command and process.command.endswith(f" -- {HUB}")
        ]
        check(len(found) == 1, f"{self.name}: its outer ssh is {found}")
        return found[0]


class World:
    line_to_the_hub = LineToTheHub
    looks_every = LOOKS_EVERY

    def __init__(self, path, programs):
        self.path = path
        self.noa, self.noa_hub, self.half = (programs[name] for name in ("Noa", "noa-hub", "remote-control"))
        self.line = None
        self.started = set()
        self.looking = threading.Lock()
        self.ended = threading.Event()
        self.watch = threading.Thread(target=self.keep_looking, daemon=True)
        self.session_homes = path / "session-homes"
        self.host_program = path / "session-program"
        self.write_program(
            self.host_program,
            f"printf '%s\\n' \"$HOME\" >> {self.session_homes}\nexec {shlex.quote(str(self.noa))} \"$@\"",
        )

        self.hub = path / "hub"
        for directory in (self.hub, self.hub / ".ssh", self.hub / "record", path / "bin", path / "admin"):
            directory.mkdir(mode=0o700)
        self.keys = self.hub / ".ssh/authorized_keys"
        self.entrance = self.hub / "line"
        self.known_hosts = self.hub / "known_hosts"
        hub_key, admin_key = self.new_key("hub/host_key"), self.new_key("admin/key")
        self.write(self.keys, f"{admin_key}\n")
        self.known_hosts.write_text(f"{HUB} {hub_key}\n")
        config = self.hub / "sshd_config"
        config.write_text(
            f"HostKey {self.hub}/host_key\nAuthorizedKeysFile {self.keys}\nStrictModes no\nPidFile none\n"
            f"AuthenticationMethods publickey\nPermitUserRC no\nMaxSessions 64\nSetEnv HOME={self.hub}\n"
        )
        recorder = self.hub / "recorder"
        words = (sys.executable, "-I", "-B", __file__, "record", self.noa_hub, self.hub)
        self.write_program(recorder, f"exec {shlex.join(map(str, words))} \"$@\"")
        self.recorder = recorder

        admin_config = path / "admin/config"
        admin_config.write_text(
            f"Host {HUB}\nIdentityFile {path}/admin/key\nIdentitiesOnly yes\nIdentityAgent none\nBatchMode yes\n"
            f"UserKnownHostsFile {self.known_hosts}\nGlobalKnownHostsFile /dev/null\n"
            f"ProxyCommand /usr/bin/nc -U {self.entrance}\n"
        )
        self.write_program(path / "bin/ssh", f"exec {SSH} -F {admin_config} \"$@\"")
        self.line = self.line_to_the_hub(self.entrance, config, self.hub / "sshd.log")
        self.watch.start()

    def new_key(self, name):
        file = self.path / name
        subprocess.run([SSH_KEYGEN, "-q", "-t", "ed25519", "-N", "", "-C", "", "-f", file], check=True)
        return Path(f"{file}.pub").read_text().strip()

    @staticmethod
    def write(file, text):
        new = Path(f"{file}.new")
        new.write_text(text)
        new.chmod(0o600)
        new.rename(file)

    @staticmethod
    def write_program(file, line):
        file.write_text(f"#!/bin/sh\n{line}\n")
        file.chmod(0o700)

    def put_the_recorder_before_noa_hub(self):
        text = self.keys.read_text()
        self.write(self.keys, re.sub(r"command=\"(?:'[^']*'|\S+) session ", f'command="{self.recorder} session ', text))

    def records(self, device="*", verb="*", kind="*"):
        return sorted((self.hub / "record").glob(f"{device}.{verb}.*.{kind}"))

    def count(self, device, verb):
        return len(self.records(device, verb, "command"))

    def is_an_orphan_of_ours(self, command):
        return False

    def running(self):
        with self.looking:
            found = processes()
            ours = {os.getpid()} | {
                pid for pid, process in found.items()
                if (pid, process.start) in self.started or self.is_an_orphan_of_ours(process.command)
            }
            while more := {pid for pid, process in found.items() if process.parent in ours} - ours:
                ours |= more
            ours = {pid: found[pid] for pid in ours - {os.getpid()}}
            self.started |= {(pid, process.start) for pid, process in ours.items()}
            return ours

    def keep_looking(self):
        while not self.ended.wait(self.looks_every):
            self.running()

    def sockets(self):
        return [str(file) for file in self.path.rglob("*") if stat.S_ISSOCK(file.lstat().st_mode)]

    def send_to_all(self, number):
        running = self.running()
        for pid in running:
            with contextlib.suppress(ProcessLookupError):
                os.kill(pid, number)
        return set(running)

    def kill_all(self):
        stopped = set()
        while more := self.send_to_all(signal.SIGSTOP) - stopped:
            stopped |= more
        until("the end of all processes", lambda: not self.send_to_all(signal.SIGKILL))
        if self.line:
            self.line.end()
        self.ended.set()
        self.watch.join()


def connect_once_listed(viewer, may_be_refused=False):
    def answer():
        mark = viewer.mark()
        viewer.order("connect")
        asked = viewer.wait_for("asked", mark)
        return None if "does not list" in (asked["error"] or "") else asked
    asked = until(f"{viewer.name}: the hub's list", answer)
    if not may_be_refused:
        check(asked["error"] is None, f"{viewer.name}: {asked['error']}")
    return asked["error"]


def connect_anew(viewer):
    mark = viewer.mark()
    viewer.order("disconnect")
    connect_once_listed(viewer)
    return viewer.wait_for("attached", mark)


class Smoke:
    def __init__(self, world):
        self.world = world
        self.times = {}

    def two_devices_join(self):
        self.home, self.office = (Device(self.world, name) for name in ("home", "office"))
        for device in (self.home, self.office):
            device.join()
        self.host = self.home.start_host()
        self.host.wait_for("online")
        self.viewer = self.office.start_viewer(self.home)
        refused = connect_once_listed(self.viewer, may_be_refused=True)
        check(refused and "is not trusted" in refused, f"office connects without an approval: {refused}")
        self.office.approve("host", self.home)
        connect_once_listed(self.viewer)
        self.home.approve("viewer", self.office)
        shown = self.home.devices()["viewers"], self.office.devices()["hosts"]
        expected = [{"name": device.name, "fingerprint": device.fingerprint()} for device in (self.office, self.home)]
        check(shown == ([expected[0]], [expected[1]]), f"the approved devices are {shown}")
        return f"home approved office {expected[0]['fingerprint']}, office approved home {expected[1]['fingerprint']}"

    def a_pane_is_attached(self):
        seed = connect_anew(self.viewer)["seed"]
        check(seed == "seed 80x24\r\n", f"the seed is {seed!r}")
        text = secrets.token_hex(8)
        mark, host_mark = self.viewer.mark(), self.host.mark()
        typed = time.time()
        self.viewer.order(f"type {text}")
        self.host.wait_for("typed", host_mark, text=text)
        self.times["echoMs"] = round((self.viewer.prints(text, mark)["at"] - typed) * 1000, 1)
        self.viewer.order("resize 101 37")
        self.viewer.prints("size 101x37\r\n", mark)
        for device, verb in (("office", "dial"), ("home", "accept")):
            inner = self.world.records(device, verb, "in")[-1].read_bytes()
            check(inner.startswith(b"SSH-2.0-"), f"no inner SSH in the {verb} of {device}")
        homes = set(self.world.session_homes.read_text().splitlines())
        check(homes == {str(self.home.home)}, f"the sessions of home ran in {len(homes)} homes, not in its own alone")
        return f"seed 80x24, {text} typed and echoed in {self.times['echoMs']} ms, resized to 101x37"

    def an_unapproved_device_reaches_nothing(self):
        stranger = Device(self.world, "stranger")
        stranger.join()
        mark, accepts = self.host.mark(), self.world.count("home", "accept")
        viewer = stranger.start_viewer(self.home)
        connect_once_listed(viewer, may_be_refused=True)
        stranger.approve("host", self.home)
        connect_once_listed(viewer)
        self.host.wait("a decision about stranger", lambda event: event.get("device") == "stranger", mark)
        opened = self.host.seen("opened", mark)
        accepted = self.world.count("home", "accept") - accepts
        check(not opened and not accepted, f"home opened {opened} and accepted {accepted} for stranger")
        pending = self.home.devices()["pending"]
        asked = [(request["role"], request["name"], request["fingerprint"]) for request in pending]
        check(asked == [("viewer", "stranger", stranger.fingerprint())], f"home has the requests {asked}")
        dials = self.world.records("stranger", "dial", "out")
        came_back = sum(file.stat().st_size for file in dials)
        check(len(dials) == 1 and came_back == 0, f"{len(dials)} dials of stranger got {came_back} bytes")
        viewer.end()
        check(not viewer.seen("up"), "stranger was connected")
        self.home.remote("dismiss", "viewer", "stranger")
        return "1 dial got 0 bytes, 0 accepts, 0 ports, 1 pending request"

    def swapped_keys_are_refused(self):
        attacker = Device(self.world, "home", "attacker")
        attacker.hub = self.home.hub
        attacker.fingerprint()
        swaps = self.world.keys.read_text()
        theirs = attacker.public_key()
        trust = attacker.data() / "trust.json"

        mark, host_mark = self.viewer.mark(), self.host.mark()
        self.world.write(self.world.keys, swaps.replace(self.home.public_key(), theirs))
        said = self.viewer.wait_for("down", mark, reason=OTHER_KEY)["reason"]
        shutil.copy(self.home.data() / "trust.json", trust)
        impostor = attacker.start_host()
        impostor.wait_for("online")
        self.host.wait_for("replaced", host_mark)
        mark, hidden_swap = self.viewer.mark(), self.world.hub / SWAP_HIDDEN_FROM_OFFICE
        hidden_swap.write_text(f"{theirs} {self.home.public_key()}")
        impostor.end()
        dialled = impostor.seen("opened") + impostor.seen("request")
        check(not dialled, f"office dialled the key that the hub names: {dialled}")

        self.viewer.wait_for("down", mark, reason="the device is offline")
        impostor = attacker.start_host()
        impostor.wait_for("opened", device="office")
        end = self.viewer.wait(
            "the end of the dial", lambda event: event["event"] == "up" or event.get("reason") == OTHER_KEY, mark,
        )
        check(end["event"] == "down", "office is connected to the attacker")
        hidden_swap.unlink()
        self.viewer.order("disconnect")
        impostor.end()
        check(not impostor.seen("login"), "office logged in to the attacker")

        self.world.write(self.world.keys, swaps.replace(self.office.public_key(), theirs))
        mark, accepts = self.host.mark(), self.world.count("home", "accept")
        self.host.order("wake")
        self.host.wait_for("online", mark)
        shutil.copy(self.office.data() / "trust.json", trust)
        impostor = attacker.start_viewer(self.home)
        connect_once_listed(impostor)
        self.host.wait("a decision about office", lambda event: event.get("device") == "office", mark)
        opened, accepted = self.host.seen("opened", mark), self.world.count("home", "accept") - accepts
        check(not opened and not accepted, f"home opened {opened} and accepted {accepted} for the attacker")
        request = self.host.wait_for("request", mark, device="office")
        check(request["keyChanged"], "home does not say that the key of office changed")
        [pending] = self.home.pending("office")
        check(pending["previouslyApproved"] == self.office.fingerprint(), f"home shows the request {pending}")
        impostor.end()
        check(not impostor.seen("up"), "the attacker was connected")

        self.home.remote("dismiss", "viewer", "office")
        self.world.write(self.world.keys, swaps)
        connect_anew(self.viewer)
        return f"office: \"{said}\"; home: key of office changed, {pending['previouslyApproved']} was approved"

    def the_hub_sees_no_plain_text(self):
        marker = secrets.token_hex(16)
        tokens = [event["token"] for event in self.viewer.seen("attached")]
        typed = marker * 1024
        dial = {kind: self.world.records("office", "dial", kind)[-1] for kind in ("in", "out")}
        before = {kind: file.stat().st_size for kind, file in dial.items()}
        mark, host_mark = self.viewer.mark(), self.host.mark()
        self.viewer.order(f"type {typed}")
        self.viewer.prints(typed, mark)
        inner = "".join(event["text"] for event in self.host.seen("typed", host_mark)).encode()
        grown = {kind: file.stat().st_size - before[kind] for kind, file in dial.items()}
        check(min(grown.values()) >= len(typed), f"{len(typed)} bytes typed, recorded: {grown}")

        def parts_of(secret):
            return {secret[at:at + PART].encode() for at in range(len(secret) - PART + 1)}
        own = parts_of(marker)
        parts = {"marker": own, "token": set().union(*map(parts_of, tokens))}
        check(all(part in inner for part in own), "the control does not find the marker on the inner side")
        records = self.world.records()
        seen = []
        for file in records:
            data = file.read_bytes()
            for kind, of_kind in parts.items():
                if count := sum(part in data for part in of_kind):
                    seen.append(f"{count} parts of a {kind} in {file.name}")
        check(not seen, f"the hub saw {', '.join(seen)}")
        size = sum(file.stat().st_size for file in records)
        return (
            f"none of {sum(map(len, parts.values()))} parts of the marker and {len(tokens)} tokens in {size} bytes "
            f"of {len(records)} records; "
            f"all {len(own)} of the marker on the inner side"
        )

    def cut(self, killed, stops):
        line, mark = self.world.line, self.viewer.mark()
        cut_at = time.time()
        if stops:
            line.works.clear()
            cut_at = time.time()
        if killed:
            os.kill(killed.outer_ssh(), signal.SIGKILL)
        if stops:
            time.sleep(max(0, cut_at + LINE_STOPS_FOR - time.time()))
        works_at = time.time()
        line.works.set()

        def printed_since(moment, event):
            ticks = re.findall(r"tick (\d+\.\d+)\r\n", event.get("text", ""))
            return any(float(tick) > moment for tick in ticks)
        since = self.viewer.wait_for("detached", mark)["number"] if killed else mark
        back = self.viewer.wait("new output", lambda event: printed_since(works_at, event), since)
        if stops:
            early = [
                event for event in self.viewer.events[mark:]
                if event["at"] < works_at and printed_since(cut_at, event)
            ]
            check(not early, f"the stopped line carried {early}")
        return back["at"] - works_at

    def the_line_comes_back(self):
        cuts = [
            (self.office, False), (self.home, False), (None, True), (self.office, True), (self.home, True),
        ] * 2
        self.times["backSeconds"] = took = []
        for killed, stops in cuts:
            seconds = self.cut(killed, stops)
            took.append(round(seconds, 3))
            check(seconds <= BACK_WITHIN, f"back after {took} s, and at most {BACK_WITHIN} s are allowed")
        return f"{len(took)} cuts, back after at most {max(took)} s: {took}"

    def revoke_ends_the_connection(self):
        self.times["revokedSeconds"] = took = []
        for left in reversed(range(5)):
            mark, host_mark, started = self.viewer.mark(), self.host.mark(), time.time()
            self.home.remote("revoke", "viewer", "office")
            ends = self.viewer.wait_for("detached", mark), self.host.wait_for("closed", host_mark)
            seconds = max(end["at"] for end in ends) - started
            took.append(round(seconds, 3))
            check(seconds <= REVOKED_WITHIN, f"ended after {took} s, and at most {REVOKED_WITHIN} s are allowed")
            if left:
                self.viewer.order("disconnect")
                connect_once_listed(self.viewer)
                self.home.approve("viewer", self.office)
                connect_anew(self.viewer)
        return f"{len(took)} of 5 ended, after at most {max(took)} s: {took}"

    def open_windows(self, viewer, *hosts):
        for host in hosts:
            viewer.half.order(f"open {host.name}")
            fingerprint = host.fingerprint()

            def trusts():
                viewer.half.order(f"approve {host.name} {fingerprint}")
                return fingerprint in [known["fingerprint"] for known in viewer.devices()["hosts"]]
            until(f"{viewer.name} trusts {host.name}", trusts)
            host.approve("viewer", viewer)
        viewer.half.order("wake")

    def pane_made_by(self, order, pane):
        host, viewer = self.home.half, self.office.half
        before = set(host.pids())
        viewer.order(f"{order} home {pane}")
        made = the_only(
            host.reaches(f"a pane made by {order}", lambda: set(host.pids()) - before), f"the panes that {order} made",
        )
        viewer.reaches(f"showing the pane that {order} made", lambda: made in viewer.states(self.home))
        return made

    def is_closed(self, pane, processes_of_it):
        host = self.home.half
        host.reaches(f"pane {pane} is closed", lambda: pane not in host.pids())
        until(f"the end of the processes of pane {pane}", lambda: not still_running(processes_of_it))
        self.office.half.mirrors(self.home)

    def two_hosts_are_mirrored(self):
        for half in (self.viewer, self.host):
            half.end()
        self.mini, self.laptop = (Device(self.world, name) for name in ("mini", "laptop"))
        for device in (self.mini, self.laptop):
            device.join()
        for host in (self.home, self.mini):
            host.start_host_of_windows()
        self.office.start_viewer_of_windows()
        self.open_windows(self.office, self.home, self.mini)
        for host in (self.home, self.mini):
            self.office.half.mirrors(host)
            pane = the_only(host.half.pids(), f"the panes of {host.name}")
            self.office.half.runs(host, pane)
        return "home and mini list 1 window each, and office shows both"

    def a_new_tab_and_a_split_reach_their_host_alone(self):
        home, mini = self.home.half, self.mini.half
        mark, listed = mini.mark(), places(mini.tabs())
        window, tab, [first] = the_only(places(home.tabs()), "the tabs of home")
        other = the_only(mini.pids(), "the panes of mini")
        opened = self.pane_made_by("new-tab", first)
        split = self.pane_made_by("split-right", opened)
        now = places(home.tabs())
        check(
            len(now) == 2 and now[0] == (window, tab, [first]) and now[1][::2] == (window, [opened, split]),
            f"home has the tabs {now} after a new tab and a split of it",
        )
        self.office.half.mirrors(self.home)
        self.office.half.runs(self.mini, other)
        shown = places(self.office.half.tabs(self.mini))
        check(
            not mini.seen("windows", mark) and shown == listed,
            f"what was ordered from home changed mini from {listed} to {places(mini.tabs())}",
        )
        self.full_tab = [opened, split]
        return f"home and its mirror have the tabs {now}, mini still has {listed}"

    def each_pane_takes_its_own_input(self, *hosts):
        office = self.office.half
        panes = {(host.name, pane): (host, pid) for host in hosts for pane, pid in host.half.pids().items()}
        markers = {place: secrets.token_hex(8) for place in panes}
        for (name, pane), marker in markers.items():
            office.types(panes[name, pane][0], pane, f"echo {typed_apart(marker)}-$$")

        def screens():
            return {(host.name, pane): text for host in hosts for pane, text in office.screens(host).items()}

        def without_their_marker():
            shown = screens()
            return [
                place for place, (_, pid) in panes.items() if f"{markers[place]}-{pid}" not in shown.get(place, "")
            ]
        with contextlib.suppress(Failed):
            until("the markers", lambda: not without_their_marker())
        silent = without_their_marker()
        check(not silent, f"the panes {silent} do not show the marker and the pid of their own shell")
        for (_, pane), (host, _) in panes.items():
            office.runs(host, pane)
        strays = astray(markers, screens())
        check(not strays, f"what was typed into one pane is in another: {strays}")

    def many_panes_take_their_own_input(self):
        home, office = self.home.half, self.office.half
        self.full_tab.append(self.pane_made_by("split-right", self.full_tab[-1]))
        for pane in self.full_tab:
            self.pane_made_by("split-down", self.pane_made_by("split-down", pane))
        while len(home.pids()) < PANES:
            order = "new-tab" if len({tab["window"] for tab in home.tabs()}) > 1 else "new-window"
            pane = self.pane_made_by(order, self.full_tab[0])
            for _ in range(min(2, PANES - len(home.pids()))):
                pane = self.pane_made_by("split-right", pane)
        office.mirrors(self.home)
        pids = home.pids()
        sizes = sorted(len(panes) for _, _, panes in places(office.tabs(self.home)))
        check(
            len(pids) == PANES and sizes[-1] == PANES_OF_A_FULL_TAB and sizes[-2] < PANES_OF_A_FULL_TAB,
            f"the tabs of home hold {sizes} panes",
        )
        self.each_pane_takes_its_own_input(self.home, self.mini)
        return (
            f"{len(pids)} panes in 2 windows with tabs of {sizes}; each of them and the pane of mini has "
            f"its own marker alone, from its own shell"
        )

    def a_closed_pane_ends_on_its_host(self):
        home, office = self.home.half, self.office.half
        idle, busy = [panes for _, _, panes in places(home.tabs()) if len(panes) == 3][0][:2]
        shell = running_now([home.pids()[idle]])
        office.order(f"close-pane home {idle}")
        self.is_closed(idle, shell)

        marker = office.runs(self.home, busy, "sh -c 'echo {}-$$; exec sleep 600'")
        program = office.reaches(
            "the pid of the program", lambda: re.search(rf"{marker}-(\d+)\s", office.screens(self.home).get(busy, "")),
        )
        running = running_now([home.pids()[busy], int(program[1])])
        mark = office.mark()
        office.order(f"close-pane home {busy}")
        question = office.wait(
            f"asking before pane {busy} closes with its program",
            lambda event: event["event"] == "question" and event["device"] == "home", mark,
        )["text"]
        check(
            busy in home.pids() and still_running(running) == running,
            f"pane {busy} or its program ended before the close was confirmed",
        )
        office.order("agree home")
        self.is_closed(busy, running)

        mini = self.mini.half
        last, pid = the_only(mini.pids().items(), "the panes of mini")
        shell, mark = running_now([pid]), office.mark()
        office.order(f"close-pane mini {last}")
        notice = office.wait(
            "saying that the last pane of mini stays open",
            lambda event: event["event"] == "notice" and "last pane of mini stays open" in event["text"], mark,
        )["text"]
        office.reaches("closing its window of mini", lambda: not office.tabs(self.mini))
        office.order("open mini")
        office.mirrors(self.mini)
        office.runs(self.mini, last)
        check(mini.pids() == {last: pid} and still_running(shell) == shell, f"mini lost its last pane: {mini.pids()}")
        return f"pane {idle} ended; pane {busy} ended after {question!r}; mini: {notice!r}"

    def prints_while_away(self, leaves, comes_back):
        home = self.home.half
        pane = next(iter(home.pids()))
        go, done = (self.world.path / f"{name}-{secrets.token_hex(4)}" for name in ("go", "done"))
        marker = secrets.token_hex(8)
        self.office.half.runs(
            self.home, pane,
            f"echo {{}}; until [ -e {go} ]; do sleep 0.05; done; echo {typed_apart(marker)}; touch {done}",
        )
        listed, shells = places(home.tabs()), running_now(home.pids().values())
        leaves(pane)
        go.touch()
        until(f"pane {pane} of home goes on without a viewer", done.exists)
        check(places(home.tabs()) == listed, f"home had the tabs {listed} and has {places(home.tabs())}")
        check(still_running(shells) == shells, f"these shells of home ended: {shells - still_running(shells)}")
        comes_back()
        self.office.half.mirrors(self.home)
        self.office.half.shows(self.home, pane, marker)
        return len(shells)

    def panes_outlive_their_mirror(self):
        office = self.office

        def close_the_window(pane):
            tabs = places(self.home.half.tabs())
            window = next(window for window, _, panes in tabs if pane in panes)
            others = [tab for tab in tabs if tab[0] != window]
            office.half.order(f"close-window home {pane}")
            office.half.reaches(
                f"closing its window {window} of home alone", lambda: places(office.half.tabs(self.home)) == others,
            )

        def end_the_viewer(_):
            mark = self.home.half.mark()
            office.half.end()
            self.home.half.wait(
                "noticing that office left",
                lambda event: event["event"] == "gone" and event["device"] == "office", mark, 2 * READY,
            )

        def start_again():
            office.start_viewer_of_windows()
            office.half.order("open home")
        after_the_window = self.prints_while_away(close_the_window, lambda: office.half.order("open home"))
        after_the_viewer = self.prints_while_away(end_the_viewer, start_again)
        return (
            f"{after_the_window} shells ran on without the window and {after_the_viewer} without the viewer, "
            f"and what they printed is shown"
        )

    def exit_removes_a_pane_on_both_sides(self):
        home = self.home.half
        listed = places(home.tabs())
        pane = next(panes for _, _, panes in listed if len(panes) == 3)[1]
        shell = running_now([home.pids()[pane]])
        self.office.half.types(self.home, pane, "exit")
        self.is_closed(pane, shell)
        left = [(window, tab, [other for other in panes if other != pane]) for window, tab, panes in listed]
        check(places(home.tabs()) == left, f"home has the tabs {places(home.tabs())} after the exit in pane {pane}")
        return f"pane {pane} is gone at home and in the mirror"

    def a_second_viewer_takes_a_pane_over(self):
        home, office = self.home, self.office
        self.laptop.start_viewer_of_windows()
        laptop = self.laptop.half
        self.open_windows(self.laptop, home)
        laptop.mirrors(home, "held by office")
        office.half.mirrors(home)
        pane = next(iter(home.half.pids()))
        laptop.order(f"take-over home {pane}")
        laptop.reaches(f"taking pane {pane} over", lambda: laptop.states(home).get(pane) == "connected")
        office.half.reaches(
            f"saying that pane {pane} was taken", lambda: office.half.states(home).get(pane, "").startswith("held by"),
        )
        mark, laptop_mark = office.half.mark(), laptop.mark()
        others = [other for other in home.half.pids() if other != pane]

        def all_others(are_connected):
            states = office.half.states(home)
            return all((states.get(other) == "connected") == are_connected for other in others)
        os.kill(office.outer_ssh(), signal.SIGKILL)
        office.half.reaches("losing its connection", lambda: all_others(False))
        office.half.reaches("connecting its other panes again", lambda: all_others(True))
        laptop.runs(home, pane)
        here, there = office.half.states_since(mark, home, pane), laptop.states_since(laptop_mark, home, pane)
        check(
            here and all(state.startswith("held by") for state in here),
            f"office did not leave pane {pane} to laptop: {here}",
        )
        check(there <= {"connected"}, f"laptop lost pane {pane} again: {there}")
        return f"laptop was refused, took pane {pane}, and kept it while office connected {len(others)} others again"

    def nothing_is_left(self):
        world = self.world
        world.running()
        devices = self.office, self.laptop, self.home, self.mini
        for device in devices:
            device.half.end()
        with contextlib.suppress(Failed):
            until("the end of all processes", lambda: not world.running())
        left = {pid: process.command for pid, process in world.running().items()}
        check(not left, f"processes are left: {left}")
        world.line.end()
        world.line = None
        sockets = world.sockets()
        check(not sockets, f"sockets are left: {sockets}")
        kept = [str(entry) for device in devices for entry in (device.home / "r").iterdir()]
        check(not kept, f"runtime directories are left: {kept}")
        shutil.rmtree(world.path)
        check(not world.path.exists(), f"{world.path} is left")
        return f"none of {len(world.started)} processes, no socket, no directory"

    STEPS = (
        two_devices_join, a_pane_is_attached, an_unapproved_device_reaches_nothing, swapped_keys_are_refused,
        the_hub_sees_no_plain_text, the_line_comes_back, revoke_ends_the_connection, two_hosts_are_mirrored,
        a_new_tab_and_a_split_reach_their_host_alone, many_panes_take_their_own_input,
        a_closed_pane_ends_on_its_host, panes_outlive_their_mirror, exit_removes_a_pane_on_both_sides,
        a_second_viewer_takes_a_pane_over, nothing_is_left,
    )


def built_programs(*options):
    names = ["Noa", "noa-hub", "remote-control"]
    return built([
        "cargo", "build", "--locked", *options, "-p", "noa", "-p", "noa-remote", "-p", "noa-app",
        "--bin", names[0], "--bin", names[1], "--example", names[2],
    ], names)


def built(command, names):
    build = subprocess.Popen(
        [*command, "--message-format=json-render-diagnostics"],
        cwd=ROOT, stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True, start_new_session=True,
        env={"RUSTUP_TOOLCHAIN": "1.92.0"} | os.environ,
    )
    try:
        out, errors = build.communicate()
    except OutOfTime as late:
        raise OutOfTime(f"FAIL the build: {late}; to build before a run: {shlex.join(command)}") from None
    finally:
        if build.returncode is None:
            os.killpg(build.pid, signal.SIGKILL)
            build.communicate()
    check(build.returncode == 0, f"cargo build fails: {errors[-2000:]}")
    artifacts = [json.loads(line) for line in out.splitlines()]
    found = {it["target"]["name"]: it["executable"] for it in artifacts if it.get("executable")}
    return {name: found[name] for name in names}


def run(smoke):
    for number, step in enumerate(smoke.STEPS, 1):
        name = step.__name__.replace("_", " ")
        started = time.monotonic()
        try:
            evidence = step(smoke)
        except (Failed, OutOfTime, OSError, subprocess.SubprocessError) as failure:
            raise Failed(f"FAIL {number} {name}: {failure}") from None
        print(f"ok {number} {name} ({time.monotonic() - started:.1f} s): {evidence}", flush=True)


@contextlib.contextmanager
def temporary_world(kind, programs):
    path = Path(tempfile.mkdtemp(prefix="nrc-", dir="/tmp")).resolve()
    world = None
    try:
        world = kind(path, programs)
        yield world
    finally:
        signal.setitimer(signal.ITIMER_REAL, 0)
        if world:
            world.kill_all()
        if path.exists():
            shutil.rmtree(path)


def main(smoke_of=Smoke, world_of=None, build=None, at_most=None):
    started = time.monotonic()
    at_most = at_most or TAKES_AT_MOST

    def out_of_time(*_):
        raise OutOfTime(f"the {at_most} s that a run may take are over")
    parser = argparse.ArgumentParser(description="The acceptance criteria of a remote connection, on one machine.")
    parser.add_argument("--json", action="store_true", help="write the measured times as a last line of JSON")
    options = parser.parse_args()
    signal.signal(signal.SIGTERM, lambda *_: sys.exit(1))
    signal.signal(signal.SIGALRM, out_of_time)
    try:
        signal.setitimer(signal.ITIMER_REAL, at_most)
        programs = (build or built_programs)()
        built = time.monotonic()
        with temporary_world(world_of or World, programs) as world:
            smoke = smoke_of(world)
            run(smoke)
    except (Failed, OutOfTime) as failure:
        print(failure, flush=True)
        return 1
    finally:
        signal.setitimer(signal.ITIMER_REAL, 0)
    total = time.monotonic() - started
    if total >= at_most:
        print(f"FAIL the run took {total:.3f} s, and less than {at_most} s are allowed", flush=True)
        return 1
    if options.json:
        print(json.dumps(smoke.times | {"buildSeconds": round(built - started, 1), "totalSeconds": round(total, 1)}))
    return 0


if __name__ == "__main__":
    if sys.argv[1:2] == ["record"]:
        record_noa_hub(*sys.argv[2:])
    sys.exit(main())
