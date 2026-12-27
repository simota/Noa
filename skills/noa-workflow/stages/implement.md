How this stage works. The objective's own rules win where they differ.

- Run the acceptance commands and the repository check yourself before you hand in, and commit everything.
- Then read your whole diff once as the reviewer will. A finding blocks when an acceptance criterion fails, when ordinary use gives a wrong result, loses data or crashes, when it opens a security hole, or when something that worked before is broken. Fix those now: one sent back costs a full round of three agents.
- Change only what the objective names. More code gives the next review more to find.
- On a repair, fix the cause of each blocking finding with the smallest change, look for the same mistake in the rest of your diff, and add a test that fails without the fix. Leave the listed follow-ups alone. When a second finding hits the same mechanism, replace the mechanism with a simpler one instead of adding a case to it.
- Put a chain of checks in one script and run that, so that a permission is asked for once. Do not post to a timeline and do not ask a question the objective or the code answers: take the safer reading and name it in the report.
- **Handing in.** Each file named in the result must be a regular file, not empty and at most 8 MiB; copy it beside result.json and cut a longer log to its relevant part. A command that prints nothing gets a log with its exit code in it. `passed: true` with a check whose `exit_code` is not 0 is refused: a command meant to fail goes in the report's text, not in `checks`.
