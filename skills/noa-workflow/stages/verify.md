How this stage works. The objective's own rules win where they differ.

- Run each acceptance command of the objective and the repository check it names, once each. Put them in one script, so that a permission is asked for once, and keep each log.
- `passed` depends on the acceptance criteria and those checks. Review judges the code beside you: do not write probes for defects no criterion covers, and do not review the diff.
- A check that failed on the base in the same way is not a failure of this change: name it with the evidence.
- Take pictures or recordings only for a criterion about something seen. For a web page use the noa-web-preview skill: an annotated screenshot for a look, an annotated recording with stills for steps or motion, one per criterion. Read the picture or the stills before you judge by them. A video or picture over 8 MiB is refused: hand in its stills instead, and name the video's path.
- On a later attempt run the same script again; do not add new checks.
- **Handing in.** Each file named in the result must be a regular file, not empty and at most 8 MiB; copy it beside result.json and cut a longer log to its relevant part. A command that prints nothing gets a log with its exit code in it. `passed: true` with a check whose `exit_code` is not 0 is refused: a command meant to fail goes in the report's text, not in `checks`.
