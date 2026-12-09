#!/usr/bin/env python3
"""Report Claude Code lifecycle events to the owning Noa terminal."""

import base64
import hashlib
import json
import os
import re
import sys
import time
import unicodedata

SESSION_ID = re.compile(r"[A-Za-z0-9-]{1,128}")
TOKEN = re.compile(r"[A-Za-z0-9_-]{22,64}")


def resume_report(event, token, pid, now):
    """The Program Resume Protocol (rev 0.6) report that brings this Claude
    Code session back as `claude --resume <session_id>` in its directory,
    in Noa's OSC 777 envelope: a hook's `terminalSequence` may not be OSC
    7577."""
    session_id = event.get("session_id")
    cwd = event.get("cwd")
    if not (
        isinstance(token, str) and TOKEN.fullmatch(token)
        and isinstance(session_id, str) and SESSION_ID.fullmatch(session_id)
        and isinstance(cwd, str) and cwd.startswith("/")
        and not any(unicodedata.category(c) == "Cc" for c in cwd)
    ):
        return None

    def b64(text):
        return base64.b64encode(text.encode("utf-8")).decode("ascii")

    argv = ",".join(b64(word) for word in ("claude", "--resume", session_id))
    signed = f"pid={pid}:time={now}:argv={argv}:cwd={b64(cwd)}"
    mac = hashlib.sha256(f"{signed}:{token}".encode("utf-8")).hexdigest()
    return f"\033]777;noa-resume;{signed}:mac={mac}\033\\".encode("utf-8")


def resume_clear_report(token, pid, now):
    """The Program Resume Protocol report that drops this Claude Code
    session's resume command once it ends, so a later restore does not
    bring back a conversation the user closed."""
    if not (isinstance(token, str) and TOKEN.fullmatch(token)):
        return None
    signed = f"pid={pid}:time={now}:clear=1"
    mac = hashlib.sha256(f"{signed}:{token}".encode("utf-8")).hexdigest()
    return f"\033]777;noa-resume;{signed}:mac={mac}\033\\".encode("utf-8")


def report(event):
    if not isinstance(event, dict):
        return None
    name = event.get("hook_event_name")
    claude_code_pid = os.getppid()
    token = os.environ.get("OSC7577_TOKEN")
    if name == "SessionStart":
        resume = resume_report(event, token, claude_code_pid, int(time.time()))
        if resume is not None:
            return resume
    if name == "SessionEnd":
        clear = resume_clear_report(token, claude_code_pid, int(time.time()))
        if clear is not None:
            return clear
    state = {
        "SessionStart": "clear",
        "SessionEnd": "clear",
        "UserPromptSubmit": "running",
        "PreToolUse": "running",
        "PostToolUse": "running",
        "PermissionRequest": "permission",
        "Stop": "finished",
        "StopFailure": "error",
    }.get(name)
    if name == "Notification":
        state = {
            "permission_prompt": "permission",
            "idle_prompt": "input",
            "elicitation_dialog": "input",
            "elicitation_url_dialog": "input",
        }.get(event.get("notification_type"))
    if state is None:
        return None
    # Tool names identify the operation without exposing prompts, arguments,
    # file contents, transcripts, or credentials in the sidebar.
    detail = event.get("tool_name", "") if name in {
        "PreToolUse", "PostToolUse", "PermissionRequest"
    } else ""
    if not isinstance(detail, str):
        detail = ""
    detail = "".join(c for c in detail if not unicodedata.category(c).startswith("C"))[:160]
    return f"\033]777;noa-agent;{state};{detail}\033\\".encode("utf-8")


def main():
    try:
        data = sys.stdin.buffer.read(1024 * 1024 + 1)
        if len(data) > 1024 * 1024:
            return
        payload = report(json.loads(data))
        if payload is None:
            return
        deliver(payload)
    except (OSError, ValueError, TypeError, RecursionError):
        # Even an input under the byte limit can exceed JSON's nesting limit.
        return


def deliver(payload):
    """Write to the controlling terminal, or hand the sequence back to
    Claude Code: on macOS and Linux it runs hooks in a new session with no
    controlling terminal, and emits a hook's `terminalSequence` (OSC 777 is on
    its allowlist) for it. Claude Code honours that only for hooks in user
    settings."""
    try:
        fd = os.open("/dev/tty", os.O_WRONLY | os.O_NOCTTY)
    except OSError:
        sys.stdout.write(json.dumps({"terminalSequence": payload.decode("utf-8")}))
        sys.stdout.flush()
        return
    try:
        os.write(fd, payload)
    finally:
        os.close(fd)


if __name__ == "__main__":
    main()
