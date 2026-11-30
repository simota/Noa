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
