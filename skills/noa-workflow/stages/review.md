How this stage works. A bar or scope stated in the objective wins over this one.

**What blocks** (`passed: false`), and nothing else does:
1. an acceptance criterion of the objective is not met;
2. ordinary use of the change, by its user or its caller, gives a wrong result, loses data or crashes;
3. a security hole or an exposed secret;
4. something that worked on the base is broken.

For 2 and 4 write the steps an ordinary user or caller takes. When a finding needs a rare order of events, a lost connection, an update arriving between two frames, assistive technology that no criterion names, or a caller that breaks the contract, it does not block, unless it loses data, crashes or opens a security hole. Style, wording, structure and missing tests do not block. List all of these under `## Follow-ups` in review.md with their steps, and pass.

**Once, completely.** Report every blocking finding you can find in this review. One held back or found later costs another full round.

**A later attempt** ("Previous repair feedback" is not empty) checks two things: that each blocking finding there is fixed, and that the commits made since that review broke nothing. A new finding in code that has not changed since then blocks only as data loss, a crash in ordinary use or a security hole.

**Verify runs beside you** and runs the acceptance commands and the repository check. Do not run them, or a full test suite, again. Read the code; run a command only to reproduce one suspected finding, inside your sandbox. When the sandbox refuses it, write "not executed" and judge from the code: do not ask for permission.

**Handing in.** Each file named in the result must be a regular file, not empty and at most 8 MiB; copy it beside result.json and cut a longer log to its relevant part. A command that prints nothing gets a log with its exit code in it. `passed: true` with a check whose `exit_code` is not 0 is refused: a command meant to fail goes in the report's text, not in `checks`.

The summary names the number of blocking findings and of follow-ups.
