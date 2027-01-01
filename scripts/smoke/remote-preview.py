#!/usr/bin/env python3
"""Usage: python3 -I -B scripts/smoke/remote-preview.py [--json]

The acceptance criterion of the stage S4 in docs/specs/remote-control.md, on one machine.
It ends with 2 where no browser is installed.
"""

import contextlib
import hashlib
import http.server
import importlib.util
import json
import os
import queue
import re
import shlex
import signal
import socket
import statistics
import sys
import threading
import time
from pathlib import Path
from types import SimpleNamespace

SPEC = importlib.util.spec_from_file_location("remote_control", Path(__file__).with_name("remote-control.py"))
remote_control = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(remote_control)
check, until = remote_control.check, remote_control.until

TAKES_AT_MOST = 120
NO_BROWSER = 2
ONE_WAY = 0.015
BYTES_PER_SECOND = 20e6 / 8
TIMES = 10

BLUE, RED, GREEN = (20, 90, 200), (200, 30, 30), (20, 140, 60)
LAMPS = (RED, GREEN)
TOLERANCE = 24
GROUND, CLICKED_LAMP, TYPED_LAMP = (1000, 700), (700, 140), (700, 440)
BUTTON, FIELD, CHOOSER = (190, 120), (190, 180), (190, 300)
VIEWPORT = {"width": 1280, "height": 800, "mobile": False, "custom": False}
OUTSIDE = (VIEWPORT["width"], 0)
PAGE = f"""<!doctype html><html lang=ja><meta charset=utf-8><link rel=icon href='data:,'><title>開発中</title>
<style>
body {{ margin: 0; background: rgb{BLUE}; color: white }}
body > * {{ position: absolute; margin: 0; left: 40px; width: 300px; height: 40px; box-sizing: border-box }}
.lamp {{ left: 600px; width: 200px; height: 200px }}
</style>
<p id=told style='top: 40px'></p>
<button id=change style='top: 100px'>押す</button>
<input id=typed style='top: 160px' autocomplete=off>
<p id=echoed style='top: 220px'></p>
<input id=file type=file style='top: 280px'>
<p id=received style='top: 340px'></p>
<div id=clickedLamp class=lamp style='top: 40px'></div>
<div id=typedLamp class=lamp style='top: 340px'></div>
<script>
const LAMPS = ['rgb{RED}', 'rgb{GREEN}'];
const light = (lamp, count) => {{ lamp.style.background = LAMPS[count % 2] }};
let clicks = Number(location.search.slice(1));
const tell = () => {{ told.textContent = `押した回数 ${{clicks}}`; light(clickedLamp, clicks) }};
const echo = () => {{ echoed.textContent = typed.value; light(typedLamp, [...typed.value].length) }};
change.onclick = () => {{ clicks += 1; tell() }};
typed.oninput = echo;
file.onchange = () => {{ received.textContent = `${{file.files[0].name}} ${{file.files[0].size}}` }};
tell();
echo();
</script></html>
"""


class NoBrowser(Exception):
    pass


def serve_the_page():
    class Site(http.server.BaseHTTPRequestHandler):
        def do_GET(self):
            page = PAGE.encode()
            self.send_response(200)
            self.send_header("Content-Type", "text/html; charset=utf-8")
            self.send_header("Content-Length", str(len(page)))
            self.end_headers()
            self.wfile.write(page)

        def log_message(self, *_):
            pass
    server = http.server.ThreadingHTTPServer(("127.0.0.1", 0), Site)
    print(f"http://localhost:{server.server_port}/", flush=True)
    server.serve_forever()


def sleep_until(then):
    time.sleep(max(0, then - time.monotonic()))


class SlowLine(remote_control.LineToTheHub):
    def __init__(self, *arguments):
        self.sending = threading.Lock()
        self.free_at = {"up": 0, "down": 0}
        super().__init__(*arguments)

    def carry(self, source, target):
        way = "up" if source.family == socket.AF_UNIX else "down"
        arriving = queue.SimpleQueue()

        def deliver():
            with contextlib.suppress(OSError):
                while item := arriving.get():
                    arrives_at, data = item
                    sleep_until(arrives_at)
                    self.works.wait()
                    target.sendall(data)
            for end in (source, target):
                with contextlib.suppress(OSError):
                    end.shutdown(socket.SHUT_RDWR)
        threading.Thread(target=deliver, daemon=True).start()
        with contextlib.suppress(OSError):
            while data := source.recv(8 * 1024):
                with self.sending:
                    on_the_line = max(time.monotonic(), self.free_at[way]) + len(data) / BYTES_PER_SECOND
                    self.free_at[way] = on_the_line
                sleep_until(on_the_line)
                arriving.put((on_the_line + ONE_WAY, data))
        arriving.put(None)


class World(remote_control.World):
    def __init__(self, path, programs):
        app, self.runtime = path / "app", path / "run"
        for directory in (app, app / "MacOS", app / "Helpers", self.runtime):
            directory.mkdir(mode=0o700)
        noa, half = (app / "MacOS" / name for name in ("Noa", "remote-control"))
        control = app / "Helpers/web-preview-control"
        for link, name in ((noa, "Noa"), (half, "remote-control"), (control, "web-preview-control")):
            link.symlink_to(programs[name])
        self.service = Path(programs["web-preview-control"]).resolve()
        super().__init__(path, programs | {"Noa": noa, "remote-control": half})

        self.orders, self.window_errors = path / "orders", path / "window.log"
        words = shlex.join(map(str, (programs["far_window"], self.orders)))
        self.write_program(app / "Helpers/Noa Web Preview", f"exec {words} \"$@\" 2>>{self.window_errors}")
        variables = {"NOA_WEB_PREVIEW_RUNTIME_DIR": self.runtime, "TMPDIR": path / "home"}
        with contextlib.suppress(KeyError):
            variables["NOA_WEB_PREVIEW_BROWSER"] = os.environ["NOA_WEB_PREVIEW_BROWSER"]
        exports = "\n".join(f"export {name}={shlex.quote(str(value))}" for name, value in variables.items())
        self.write_program(self.host_program, f"{exports}\nexec {shlex.quote(str(noa))} \"$@\"")
        self.slow_line = SlowLine(self.hub / "slow-line", self.hub / "sshd_config", self.hub / "sshd.log")

    def is_an_orphan_of_ours(self, command):
        return command.startswith(f"{self.service} serve --repo={self.path}/")

    def commands(self, *words):
        running = {pid: process.command for pid, process in self.running().items()}
        return {pid: command for pid, command in running.items() if any(word in command for word in words)}


class Window(remote_control.Half):
    def __init__(self, line, errors):
        line.settimeout(None)
        self.line = line
        self.name = "the far window"
        self.events = []
        self.news = threading.Condition()
        self.errors = errors.open("rb")
        self.process = SimpleNamespace(
            stdin=line.makefile("w", encoding="utf-8"), stdout=line.makefile("r", encoding="utf-8"),
        )
        self.reader = threading.Thread(target=self.read, daemon=True)
        self.reader.start()

    def gives(self, **order):
        self.order(json.dumps(order, ensure_ascii=False))

    def view(self):
        views = self.seen("session")
        return views[-1]["view"] if views else None

    def asks(self, request, after=None):
        mark = self.mark() if after is None else after
        if after is None:
            self.gives(ask=request)
        asked = self.wait(
            f"carrying {request}", lambda event: event["event"] in ("asked", "not_carried"), mark,
        )
        check(asked["event"] == "asked", f"{request} was not carried: {asked}")
        result = self.wait_for("reply", mark, id=asked["id"])["result"]
        check("Ok" in result, f"{request} was refused: {result}")
        return result["Ok"].get("data")

    def evaluates(self, expression):
        return self.asks({"evaluate": {"expression": expression}})

    def text_of(self, element):
        return self.evaluates(f"document.getElementById('{element}').textContent")

    def reads(self, element, text):
        self.reaches(f"{element} of the page is {text!r}", lambda: self.text_of(element) == text)

    def shows_the_live_page(self):
        frames, view = self.seen("frame"), self.view()
        return frames and not view["frozen"] and frames[-1]["meta"]["live"] == view["live"]

    def input(self, **event):
        self.reaches("a frame of the live page", self.shows_the_live_page)
        mark = self.mark()
        self.gives(input=event)
        return mark

    def presses(self, place):
        x, y = place
        at = {"x": x, "y": y, "button": "left", "count": 1, "mods": NO_KEYS}
        mark = self.input(press=at | {"held": ["left"]})
        self.input(release=at | {"held": []})
        return mark

    def types(self, text):
        if len(text) == 1 and text.isascii():
            code = ord(text.upper())
            key = {"key": text, "code": f"Key{text.upper()}", "key_code": code, "text": text, "command": None}
            return self.input(key=key | {"mods": NO_KEYS})
        return self.input(insert={"text": text})

    def frame(self, what, after, **colours):
        def matches(event):
            return event["event"] == "frame" and all(
                near(colour, event["colours"]["Ok"][PLACES.index(place)]) for place, colour in colours.items()
            )
        return self.wait(f"a frame of {what}", matches, after)

    def end(self):
        with contextlib.suppress(OSError):
            self.line.shutdown(socket.SHUT_WR)
        self.reader.join(remote_control.READY)
        check(not self.reader.is_alive(), f"{self.name} did not end")


NO_KEYS = {"shift": False, "ctrl": False, "alt": False, "meta": False}
PLACES = ("ground", "clicked", "typed")


def near(colour, shown):
    return shown is not None and all(abs(one - other) <= TOLERANCE for one, other in zip(colour, shown, strict=True))


class Smoke(remote_control.Smoke):
    def a_page_is_served_at_home(self):
        self.home, self.office = (remote_control.Device(self.world, name) for name in ("home", "office"))
        self.office.entrance = self.world.slow_line.path
        for device in (self.home, self.office):
            device.join()
        self.home.start_host_of_windows()
        self.office.start_viewer_of_windows()
        self.open_windows(self.office, self.home)
        self.office.half.mirrors(self.home)
        self.pane = remote_control.the_only(self.home.half.pids(), "the panes of home")
        self.site = self.home.home / "site"
        self.site.mkdir()
        tells_its_directory = "printf '\\033]7;file://%s\\007' \"$PWD\""
        serves = shlex.join([sys.executable, "-I", "-B", str(Path(__file__).resolve()), "serve"])
        self.office.half.types(self.home, self.pane, f"cd {self.site}; {tells_its_directory}; clear; {serves}")

        def address():
            shown = self.office.half.screens(self.home).get(self.pane, "")
            return re.search(r"^http://localhost:\d+/", shown, re.M)
        self.address = self.office.half.reaches("the address in the pane", address)[0]
        return f"the pane of home that office mirrors says {self.address}"

    def opens(self, clicks):
        window, mark = self.window, self.window.mark()
        window.gives(ask={"open": {"url": f"{self.address}?{clicks}", "viewport": VIEWPORT}})
        shown = window.frame(f"the page after {clicks} clicks", mark, ground=BLUE, clicked=LAMPS[clicks % 2])
        return mark, shown

    def the_page_is_shown(self):
        with socket.socket(socket.AF_UNIX) as orders:
            orders.bind(str(self.world.orders))
            orders.listen()
            self.office.half.order(f"web-preview home {self.pane}")
            orders.settimeout(remote_control.READY)
            try:
                line, _ = orders.accept()
            except TimeoutError:
                raise self.office.half.failure("opening the Web Preview", remote_control.READY) from None
        self.world.orders.unlink()
        window = self.window = Window(line, self.world.window_errors)
        window.gives(look_at=[GROUND, CLICKED_LAMP, TYPED_LAMP, OUTSIDE])

        def begun():
            phase = (window.view() or {"phase": {"state": "starting"}})["phase"]
            if phase["state"] == "no_browser":
                raise NoBrowser(", ".join(phase["searched"]))
            return phase["state"] == "ready"
        window.reaches("the browser of home", begun)
        check(window.view()["identity"] == str(self.site), f"the window is of {window.view()['identity']}")
        self.clicks = 0
        _, shown = self.opens(self.clicks)
        check(shown["colours"]["Ok"][-1] is None, f"{OUTSIDE} is in the picture: {shown}")
        window.reads("told", "押した回数 0")
        return f"{window.view()['title']!r} of {self.site.name} at {GROUND} is {shown['colours']['Ok'][0]}"

    def clicks_once(self):
        mark = self.window.presses(BUTTON)
        self.clicks += 1
        return mark, self.window.frame(f"the page after {self.clicks} clicks", mark, clicked=LAMPS[self.clicks % 2])

    def a_click_changes_it(self):
        before = self.window.seen("frame")[-1]
        _, after = self.clicks_once()
        self.window.reads("told", f"押した回数 {self.clicks}")
        return f"{CLICKED_LAMP} was {before['colours']['Ok'][1]} and is {after['colours']['Ok'][1]}"

    def typed_text_reaches_it(self):
        self.window.presses(FIELD)
        self.window.reaches(
            "the field has the focus", lambda: self.window.evaluates("document.activeElement.id") == "typed",
        )
        self.typed = ""
        for text in ("n", "o", "a", "日本語入力"):
            self.types_once(text)
            self.window.reads("echoed", self.typed)
        return f"the page has {self.typed!r}"

    def types_once(self, text):
        mark = self.window.types(text)
        self.typed += text
        return mark, self.window.frame(f"{self.typed!r}", mark, typed=LAMPS[len(self.typed) % 2])

    def each_is_timed(self):
        took = {"open": [], "click": [], "key": [], "japanese": []}

        def times(kind, act, *arguments):
            started = time.time()
            _, shown = act(*arguments)
            took[kind].append(round((shown["at"] - started) * 1000, 1))
        for _ in range(TIMES):
            self.clicks += 1
            times("open", self.opens, self.clicks)
            self.typed = ""
            times("click", self.clicks_once)
            self.window.presses(FIELD)
            times("key", self.types_once, "a")
            times("japanese", self.types_once, "日本語")
        self.times["toTheFrameMs"] = took
        rows = [f"  {'':>8}" + "".join(f"{kind:>10}" for kind in took)]
        for name, pick in [(number + 1, lambda of, at=number: of[at]) for number in range(TIMES)] + [
            ("median", statistics.median), ("most", max),
        ]:
            rows.append(f"  {name:>8}" + "".join(f"{pick(of):>10.1f}" for of in took.values()))
        return "ms until the changed frame is there\n" + "\n".join(rows)

    def an_annotation_and_its_still_arrive(self):
        window = self.window
        window.asks("freeze")
        frozen = window.reaches("the page stands still", lambda: window.view()["frozen"])
        comment, (x, y) = "もう少し大きく", BUTTON
        mark = {"element": {"point": {"x": x, "y": y}}}
        window.asks({"feedback_add": {"frame": frozen["id"], "mark": mark, "comment": comment}})
        listed = window.asks("feedback_list")
        annotation = remote_control.the_only(listed["annotations"], "the annotations")
        check(
            annotation["comment"] == comment and "change" in json.dumps(annotation["mark"]),
            f"the annotation is {annotation}",
        )
        still = Path(remote_control.the_only(listed["frames"], "the stills")["path"])
        check(still.is_relative_to(self.home.home), f"the still of home is at {still}")
        after = window.mark()
        window.gives(picture=str(still))
        arrived = window.wait_for("picture", after)["result"]
        here = still.read_bytes()
        expected = {"Ok": {"bytes": len(here), "sha256": hashlib.sha256(here).hexdigest()}}
        check(arrived == expected, f"the still is {expected} at home and {arrived} at the office")
        window.asks("unfreeze")
        window.reaches("the page goes on", lambda: not window.view()["frozen"])
        return f"{comment!r} on the button, {len(here)} equal bytes of its still"

    def a_file_of_the_office_reaches_it(self):
        window = self.window
        file = self.office.home / "見積 2027.csv"
        file.write_text("品名,数量\n" * 20_000)
        content = file.read_bytes()
        window.presses(CHOOSER)
        chooser = window.reaches("the page asks for a file", lambda: window.view()["file_chooser"])
        mark = window.mark()
        window.gives(ask={"upload": {"to": {"chooser": chooser["id"]}, "files": [str(file)]}})
        window.asks("the upload", mark)
        told = f"{file.name} {len(content)}"
        window.reads("received", told)
        stored = remote_control.the_only(self.home.home.rglob(file.name), "the copies at home")
        check(stored.read_bytes() == content, "the file of home has another content")
        return f"the page says {told!r}"

    def the_page_comes_back_after_a_cut(self):
        window, line = self.window, self.world.slow_line
        address = window.view()["url"]
        window.evaluates("window.keptSince = 'before the cut'")
        mark = window.mark()
        line.works.clear()
        os.kill(self.office.outer_ssh(), signal.SIGKILL)
        window.wait_for("lost", mark)
        line.works.set()
        works_at = time.time()

        def is_back():
            if back := window.seen("connected", mark):
                return back[-1]["number"]
            refused = len(window.seen("lost", mark))
            window.gives(reconnect=None)
            window.reaches(
                "an answer", lambda: window.seen("connected", mark) or len(window.seen("lost", mark)) > refused,
            )
            return None
        shown = window.wait_for("session", until("the service of home", is_back))
        check(window.view()["url"] == address, f"{address} was open, and now {window.view()['url']!r}")
        kept = window.evaluates("window.keptSince")
        check(kept == "before the cut", "the page was loaded anew")
        self.clicks_once()
        window.reads("told", f"押した回数 {self.clicks}")
        seconds = shown["at"] - works_at
        self.times["backSeconds"] = round(seconds, 3)
        return f"the same page after {seconds:.1f} s, and a click works"

    def nothing_is_left(self):
        world, window = self.world, self.window
        mark = window.mark()
        window.gives(ask="close")
        window.wait_for("lost", mark)
        window.end()
        programs = ("web-preview-control", "far_window", "--user-data-dir", "--far=")
        with contextlib.suppress(remote_control.Failed):
            until("the end of the Web Preview", lambda: not world.commands(*programs))
        left = world.commands(*programs)
        check(not left, f"of the Web Preview is left: {left}")
        for device in (self.office, self.home):
            device.half.end()
        with contextlib.suppress(remote_control.Failed):
            until("the end of all processes", lambda: not world.running())
        left = world.commands("")
        check(not left, f"processes are left: {left}")
        for line in (world.line, world.slow_line):
            line.end()
        world.line = None
        sockets = world.sockets()
        check(not sockets, f"sockets are left: {sockets}")
        kept = [str(entry) for device in (self.office, self.home) for entry in (device.home / "r").iterdir()]
        check(not kept, f"runtime directories are left: {kept}")
        return f"none of {len(world.started)} processes, no socket, no directory of a connection"

    STEPS = (
        a_page_is_served_at_home, the_page_is_shown, a_click_changes_it, typed_text_reaches_it, each_is_timed,
        an_annotation_and_its_still_arrive, a_file_of_the_office_reaches_it, the_page_comes_back_after_a_cut,
        nothing_is_left,
    )


def built_programs():
    manifest = remote_control.ROOT / "widgets/web-preview/Cargo.toml"
    names = ["web-preview-control", "far_window"]
    return remote_control.built_programs() | remote_control.built([
        "cargo", "build", "--locked", "--release", "--no-default-features", "--manifest-path", str(manifest),
        "--bin", names[0], "--example", names[1],
    ], names)


def main():
    try:
        return remote_control.main(Smoke, World, built_programs, TAKES_AT_MOST)
    except NoBrowser as searched:
        print(f"NOT RUN: home has no Chrome, Chromium, Edge or Brave: {searched}", flush=True)
        return NO_BROWSER


if __name__ == "__main__":
    if sys.argv[1:] == ["serve"]:
        serve_the_page()
    sys.exit(main())
