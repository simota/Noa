import contextlib
import importlib.util
import io
import json
from pathlib import Path
import subprocess
import sys
import unittest
from unittest import mock

spec = importlib.util.spec_from_file_location("noa_agent_hook", Path(__file__).with_name("noa-agent-hook.py"))
hook = importlib.util.module_from_spec(spec)
spec.loader.exec_module(hook)


class AgentHookTests(unittest.TestCase):
    def setUp(self):
        environment = mock.patch.dict(hook.os.environ)
        environment.start()
        self.addCleanup(environment.stop)
        hook.os.environ.pop("OSC7577_TOKEN", None)

    def test_lifecycle_does_not_claim_task_completion(self):
        self.assertEqual(hook.report({"hook_event_name": "Stop"}), b"\x1b]777;noa-agent;finished;\x1b\\")
        self.assertEqual(hook.report({"hook_event_name": "SessionEnd"}), b"\x1b]777;noa-agent;clear;\x1b\\")

    def test_permission_is_explicit_and_does_not_leak_arguments(self):
        payload = hook.report({"hook_event_name": "PermissionRequest", "tool_name": "Bash", "tool_input": {"command": "private contents"}})
        self.assertEqual(payload, b"\x1b]777;noa-agent;permission;Bash\x1b\\")

    def test_unrelated_notifications_are_not_interpreted_as_waiting(self):
        self.assertIsNone(hook.report({"hook_event_name": "Notification", "notification_type": "other"}))
        self.assertIsNone(hook.report([]))

    def test_tool_names_cannot_inject_terminal_commands(self):
        payload = hook.report({"hook_event_name": "PreToolUse", "tool_name": "X\x1b\x07\nY"})
        self.assertEqual(payload, b"\x1b]777;noa-agent;running;XY\x1b\\")

    def test_session_start_reports_the_resume_command_signed_with_the_token(self):
        event = {"hook_event_name": "SessionStart", "session_id": "bfda9389-8b18-4867-89cf-48b0109d2b82", "cwd": "/Users/me/project"}
        payload = hook.resume_report(event, "abcdefghijklmnopqrstuv", 4411, 1795543200)
        self.assertEqual(
            payload,
            b"\x1b]777;noa-resume;pid=4411:time=1795543200:argv=Y2xhdWRl,LS1yZXN1bWU=,"
            b"YmZkYTkzODktOGIxOC00ODY3LTg5Y2YtNDhiMDEwOWQyYjgy:cwd=L1VzZXJzL21lL3Byb2plY3Q=:"
            b"mac=282cad482cba29d9c5e72d36f096a4990c84eba92fb48641ad0c2d541149a2e4\x1b\\",
        )
        with mock.patch.dict(hook.os.environ, {"OSC7577_TOKEN": "abcdefghijklmnopqrstuv"}):
            self.assertTrue(hook.report(event).startswith(b"\x1b]777;noa-resume;pid="))

    def test_session_start_without_a_usable_token_or_session_only_clears(self):
        event = {"hook_event_name": "SessionStart", "session_id": "bfda9389", "cwd": "/a"}
        for token in [None, "short", "x" * 22 + ";"]:
            with self.subTest(token=token):
                self.assertIsNone(hook.resume_report(event, token, 1, 1))
        for bad in [{"session_id": "a;b"}, {"session_id": ""}, {"cwd": "relative"}, {"cwd": "/a\nb"}, {"cwd": None}]:
            with self.subTest(bad=bad):
                self.assertIsNone(hook.resume_report({**event, **bad}, "abcdefghijklmnopqrstuv", 1, 1))
        with mock.patch.dict(hook.os.environ, {}, clear=True):
            self.assertEqual(hook.report(event), b"\x1b]777;noa-agent;clear;\x1b\\")

    def test_session_end_clears_the_resume_command(self):
        event = {"hook_event_name": "SessionEnd", "session_id": "bfda9389", "cwd": "/a"}
        with mock.patch.dict(hook.os.environ, {"OSC7577_TOKEN": "abcdefghijklmnopqrstuv"}):
            payload = hook.report(event)
        self.assertTrue(payload.startswith(b"\x1b]777;noa-resume;pid="), payload)
        self.assertIn(b":clear=1:mac=", payload)

    def test_url_elicitation_waits_for_input(self):
        payload = hook.report({"hook_event_name": "Notification", "notification_type": "elicitation_url_dialog"})
        self.assertEqual(payload, b"\x1b]777;noa-agent;input;\x1b\\")

    def test_without_a_terminal_the_sequence_goes_back_to_claude_code(self):
        out = io.StringIO()
        with mock.patch.object(hook.os, "open", side_effect=OSError(6, "Device not configured")), contextlib.redirect_stdout(out):
            hook.deliver(b"\x1b]777;noa-agent;finished;\x1b\\")
        self.assertEqual(json.loads(out.getvalue()), {"terminalSequence": "\x1b]777;noa-agent;finished;\x1b\\"})

    def run_hook(self, data):
        return subprocess.run(
            [sys.executable, "-I", "-B", hook.__file__],
            input=data,
            capture_output=True,
            start_new_session=True,
            timeout=5,
        )

    def test_cli_reports_without_a_controlling_terminal(self):
        result = self.run_hook(b'{"hook_event_name":"Stop"}')
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(result.stderr, b"")
        self.assertEqual(json.loads(result.stdout), {"terminalSequence": "\x1b]777;noa-agent;finished;\x1b\\"})

    def test_cli_ignores_unreadable_or_unusable_input(self):
        for data in [b"{", b"[]", b"x" * (1024 * 1024 + 1)]:
            with self.subTest(bytes=len(data)):
                result = self.run_hook(data)
                self.assertEqual(result.returncode, 0, result.stderr)
                self.assertEqual(result.stdout, b"")
                self.assertEqual(result.stderr, b"")

    def test_cli_handles_the_runtime_json_nesting_limit(self):
        deep_input = (
            b'{"hook_event_name":"PreToolUse","tool_name":"Read","tool_input":'
            + b"[" * 10000 + b"0" + b"]" * 10000 + b"}"
        )
        # Some Python runtimes accept this depth. Only decoder rejection is
        # ignored; a successfully decoded event must still be reported.
        try:
            json.loads(deep_input)
        except RecursionError:
            decodable = False
        else:
            decodable = True
        result = self.run_hook(deep_input)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(result.stderr, b"")
        if decodable:
            self.assertEqual(json.loads(result.stdout), {"terminalSequence": "\x1b]777;noa-agent;running;Read\x1b\\"})
        else:
            self.assertEqual(result.stdout, b"")

    def test_json_decoder_recursion_error_is_ignored(self):
        out, err = io.StringIO(), io.StringIO()
        stdin = io.TextIOWrapper(io.BytesIO(b'{"hook_event_name":"Stop"}'))
        with mock.patch.object(hook.sys, "stdin", stdin), \
                mock.patch.object(hook.json, "loads", side_effect=RecursionError("JSON nesting limit")), \
                mock.patch.object(hook, "deliver") as deliver, \
                contextlib.redirect_stdout(out), contextlib.redirect_stderr(err):
            hook.main()
        deliver.assert_not_called()
        self.assertEqual(out.getvalue(), "")
        self.assertEqual(err.getvalue(), "")


if __name__ == "__main__":
    unittest.main()
