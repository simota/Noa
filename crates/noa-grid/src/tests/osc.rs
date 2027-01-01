#[test]
fn title_from_osc() {
    let t = run(b"\x1b]0;my title\x07");
    assert_eq!(t.title, "my title");
}

// agent-orchestration D1: the status slot keeps only the latest report, but
// every report must still be counted, or `Panel.agent.seq` undercounts two
// reports that arrive in one pty batch.
#[test]
fn agent_reports_in_one_batch_are_each_counted() {
    let mut t = run(b"\x1b]777;noa-agent;running;\x07\x1b]777;noa-agent;finished;\x07");
    assert_eq!(
        t.take_pending_agent_status().unwrap().unwrap().state,
        crate::AgentState::Finished
    );
    assert_eq!(t.take_pending_agent_reports(), 2);
    assert_eq!(t.take_pending_agent_reports(), 0);

    let mut cleared = run(b"\x1b]777;noa-agent;input;q\x07\x1b]777;noa-agent;clear;\x07");
    assert_eq!(cleared.take_pending_agent_status(), Some(None));
    assert_eq!(cleared.take_pending_agent_reports(), 2);
}

#[test]
fn explicit_agent_status_is_bounded_and_separate_from_notifications() {
    let mut t = run(b"\x1b]777;noa-agent;permission;Edit\x1b\\");
    let report = t.take_pending_agent_status().unwrap().unwrap();
    assert_eq!(report.state, crate::AgentState::Permission);
    assert_eq!(report.detail, "Edit");
    assert!(t.take_pending_notifications().is_empty());
    assert!(t.take_pending_writes().is_empty());
    assert!(t.take_pending_agent_status().is_none());

    let mut invalid = run(b"\x1b]777;noa-agent;approved;anything\x07");
    assert!(invalid.take_pending_agent_status().is_none());
    let mut clear = run(b"\x1b]777;noa-agent;clear;\x07");
    assert_eq!(clear.take_pending_agent_status(), Some(None));
    let source = format!("\x1b]777;noa-agent;input;{}\x1b\\", "あ".repeat(300));
    let mut bounded = run(source.as_bytes());
    assert_eq!(
        bounded
            .take_pending_agent_status()
            .unwrap()
            .unwrap()
            .detail
            .chars()
            .count(),
        160
    );
}

#[test]
fn resetting_the_terminal_clears_reported_agent_state() {
    let mut t = run(b"\x1b]777;noa-agent;permission;Edit\x1b\\\x1bc");
    assert_eq!(t.take_pending_agent_status(), Some(None));
}

// tab-title REQ-TTL-5: a title set within a prompt cycle binds to the cwd
// reported at that cycle's end, regardless of whether the shell's title hook
// fires before or after its cwd hook. Both orders leave the fingerprint equal
// to the live cwd, so the resolver keeps the fresh title.
#[test]
fn osc_title_fingerprint_is_independent_of_title_cwd_hook_order() {
    // Title hook BEFORE cwd hook (zsh appends its cwd hook after user precmd):
    // OSC 2 for /b lands while cwd is still the previous /a, then OSC 7 reports
    // /b and re-binds the fingerprint to /b.
    let title_then_cwd = run(b"\x1b]7;file://localhost/a\x07\
          \x1b]2;build\x07\
          \x1b]7;file://localhost/b\x07");
    assert_eq!(title_then_cwd.title, "build");
    assert_eq!(title_then_cwd.cwd.as_deref(), Some("/b"));
    assert_eq!(title_then_cwd.title_cwd.as_deref(), Some("/b"));

    // Cwd hook BEFORE title hook: OSC 7 reports /b, then OSC 2 binds directly
    // to the fresh /b.
    let cwd_then_title = run(b"\x1b]7;file://localhost/b\x07\x1b]2;build\x07");
    assert_eq!(cwd_then_title.title, "build");
    assert_eq!(cwd_then_title.cwd.as_deref(), Some("/b"));
    assert_eq!(cwd_then_title.title_cwd.as_deref(), Some("/b"));
}

// tab-title REQ-TTL-5 (#34): a title set once at launch and never re-emitted
// stays pinned to its original cwd; a later `cd` (OSC 7 with no intervening
// OSC 2) diverges from it, so the resolver treats the startup title as stale.
#[test]
fn osc_title_fingerprint_goes_stale_when_cwd_moves_without_a_new_title() {
    let t = run(b"\x1b]2;/repo\x07\
          \x1b]7;file://localhost/repo\x07\
          \x1b]7;file://localhost/repo/sub\x07");
    assert_eq!(t.title, "/repo");
    assert_eq!(t.cwd.as_deref(), Some("/repo/sub"));
    // Fingerprint stayed at the launch cwd — diverged from the live cwd.
    assert_eq!(t.title_cwd.as_deref(), Some("/repo"));
}

// tab-title REQ-TTL-5 (P2): the title→cwd rebind window is bounded to a single
// prompt cycle by the OSC 133 prompt boundary. A startup title whose cwd hook
// ran *before* it (fingerprint provisionally bound, rebind pending) must not
// keep re-binding to later prompts' cwds — the 133 mark expires the pending
// rebind, so a subsequent `cd` leaves the startup title stale.
#[test]
fn osc133_prompt_boundary_expires_the_pending_title_cwd_rebind() {
    let t = run(b"\x1b]7;file://localhost/a\x07\
          \x1b]2;startup\x07\
          \x1b]133;A\x07\
          \x1b]7;file://localhost/b\x07");
    assert_eq!(t.title, "startup");
    assert_eq!(t.cwd.as_deref(), Some("/b"));
    // The 133 mark cleared the pending flag, so the /b report did not re-bind:
    // the fingerprint stays at /a and the title is stale at /b.
    assert_eq!(t.title_cwd.as_deref(), Some("/a"));
}

// tab-title REQ-TTL-5 (P1): the rebind window must survive OSC 133;D and only
// close at 133;A, matching our zsh integration's per-precmd emission order
// (`133;D → OSC 7 → 133;A`, shell-integration/zsh/.zshrc:23). A title set by a
// user precmd hook that runs *before* the cwd hook must still fingerprint the
// post-cd cwd, so the fresh title stays live after `cd`.
#[test]
fn osc133_rebind_window_survives_command_end_and_closes_at_prompt_start() {
    // Prior prompt at /a, then a cd: user title hook fires first (OSC 2 while
    // cwd is still /a), then the noa precmd emits D → OSC 7 /b → A → B.
    let t = run(b"\x1b]7;file://localhost/a\x07\x1b]133;A\x07\
          \x1b]2;cargo b\x07\
          \x1b]133;D;0\x07\
          \x1b]7;file://localhost/b\x07\
          \x1b]133;A\x07\x1b]133;B\x07");
    assert_eq!(t.title, "cargo b");
    assert_eq!(t.cwd.as_deref(), Some("/b"));
    // D did not expire the rebind; the /b report re-bound the fingerprint.
    assert_eq!(t.title_cwd.as_deref(), Some("/b"));
}

// A 133 boundary between the title and an unchanged cwd report is harmless:
// the pending rebind is expired but the fingerprint already matches the live
// cwd, so the fresh title stays live.
#[test]
fn osc133_boundary_leaves_a_same_cwd_title_live() {
    let t = run(b"\x1b]7;file://localhost/x\x07\
          \x1b]2;build\x07\
          \x1b]133;A\x07\
          \x1b]7;file://localhost/x\x07");
    assert_eq!(t.title, "build");
    assert_eq!(t.cwd.as_deref(), Some("/x"));
    assert_eq!(t.title_cwd.as_deref(), Some("/x"));
}

// tab-title REQ-TTL-5 (P2): bash emits `133;D → OSC 7 → 133;A → 133;B → user
// OSC 2` (shell-integration/bash/noa.bash:30-41 runs `_noa_prompt` first in
// PROMPT_COMMAND), so a one-shot user title lands AFTER A and the A-only expiry
// never closed its window. 133;C (command start) must also expire, so a later
// `cd` cannot re-bind the stale title's fingerprint.
#[test]
fn osc133_command_start_expires_a_post_prompt_title_rebind() {
    let t = run(b"\x1b]7;file://localhost/a\x07\
          \x1b]133;A\x07\x1b]133;B\x07\
          \x1b]2;startup\x07\
          \x1b]133;C\x07\
          \x1b]133;D;0\x07\
          \x1b]7;file://localhost/b\x07\
          \x1b]133;A\x07");
    assert_eq!(t.title, "startup");
    assert_eq!(t.cwd.as_deref(), Some("/b"));
    // C expired the window before the /b report, so the fingerprint stayed /a.
    assert_eq!(t.title_cwd.as_deref(), Some("/a"));
}

// A title set mid-command (after 133;C) still binds to the cwd its command
// reports on exit: C precedes the OSC 2, so the window it opens is consumed by
// the following OSC 7 rather than being expired by C.
#[test]
fn osc133_mid_command_title_rebinds_to_the_reported_cwd() {
    let t = run(b"\x1b]133;C\x07\
          \x1b]2;ssh box\x07\
          \x1b]133;D;0\x07\
          \x1b]7;file://localhost/b\x07");
    assert_eq!(t.title, "ssh box");
    assert_eq!(t.cwd.as_deref(), Some("/b"));
    assert_eq!(t.title_cwd.as_deref(), Some("/b"));
}

// tab-title REQ-TTL-5 (P2): a shell with no OSC 133 integration still bounds
// the rebind window by an executed LF/CR — the Enter echo (or command output)
// that always intervenes between one prompt's title/cwd burst and the next
// prompt's OSC 7. So a startup title does not re-bind across the boundary.
#[test]
fn markless_line_control_expires_the_title_cwd_rebind() {
    let t = run(b"\x1b]7;file://localhost/a\x07\
          \x1b]2;startup\x07\
          \r\n\
          \x1b]7;file://localhost/b\x07");
    assert_eq!(t.title, "startup");
    assert_eq!(t.cwd.as_deref(), Some("/b"));
    // The CR/LF closed the window before the /b report — fingerprint stays /a.
    assert_eq!(t.title_cwd.as_deref(), Some("/a"));
}

// tab-title REQ-TTL-5 (P2): within a single prompt's contiguous escape burst
// (no CR/LF), a markless shell's OSC 2 then OSC 7 still rebinds — the zsh
// cwd-hook-after-title order after a `cd`, with no 133 marks.
#[test]
fn markless_same_burst_title_then_cwd_rebinds() {
    let t = run(b"\x1b]2;build\x07\x1b]7;file://localhost/b\x07");
    assert_eq!(t.title, "build");
    assert_eq!(t.cwd.as_deref(), Some("/b"));
    assert_eq!(t.title_cwd.as_deref(), Some("/b"));
}

#[test]
fn osc8_hyperlink_state_is_stored_on_printed_cells() {
    let t = run(b"\x1b]8;id=docs;https://example.test/docs\x1b\\AB\
          \x1b]8;;\x1b\\C");

    let link_id = cell(&t, 0, 0).hyperlink.expect("A should carry link");
    assert_eq!(cell(&t, 1, 0).hyperlink, Some(link_id));
    assert_eq!(cell(&t, 2, 0).hyperlink, None);
    assert_eq!(t.hyperlinks[link_id.get()].uri, "https://example.test/docs");
    assert_eq!(t.hyperlinks[link_id.get()].id.as_deref(), Some("docs"));
}

#[test]
fn osc8_repeated_link_dedupes_and_registry_growth_is_capped() {
    // The same target sent twice reuses one registry slot.
    let t = run(b"\x1b]8;;https://example.test\x07A\x1b]8;;\x07\
          \x1b]8;;https://example.test\x07B");
    assert_eq!(t.hyperlinks.len(), 1);
    assert_eq!(cell(&t, 0, 0).hyperlink, cell(&t, 1, 0).hyperlink);

    // Streaming unique URIs stops growing the registry at the cap; cells
    // printed past it carry no link instead of a bogus index.
    let mut t = Terminal::new(GridSize::new(20, 4));
    let mut s = Stream::new();
    for i in 0..(crate::terminal::HYPERLINK_REGISTRY_CAP + 10) {
        s.feed(format!("\x1b]8;;https://u{i}.test\x07x").as_bytes(), &mut t);
    }
    assert_eq!(t.hyperlinks.len(), crate::terminal::HYPERLINK_REGISTRY_CAP);
    assert_eq!(t.active().cursor.hyperlink, None);
}

#[test]
fn shell_mark_recording_is_capped() {
    let mut t = Terminal::new(GridSize::new(20, 4));
    let mut s = Stream::new();
    for _ in 0..(crate::terminal::SHELL_MARK_CAP + 50) {
        s.feed(b"\x1b]133;A\x07", &mut t);
    }
    assert_eq!(t.shell_marks.len(), crate::terminal::SHELL_MARK_CAP);
}

/// Past the cap the *oldest* mark is the one evicted, and the survivors keep
/// their recording order: the newest `SHELL_MARK_CAP` marks, oldest first.
#[test]
fn shell_mark_cap_evicts_oldest_first_and_keeps_order() {
    let cap = crate::terminal::SHELL_MARK_CAP;
    let extra = 50;
    let mut t = Terminal::new(GridSize::new(20, 4));
    let mut s = Stream::new();
    for status in 0..(cap + extra) {
        s.feed(format!("\x1b]133;D;{status}\x07").as_bytes(), &mut t);
    }
    let statuses: Vec<_> = t
        .shell_marks
        .iter()
        .map(|mark| mark.exit_status.unwrap() as usize)
        .collect();
    let expected: Vec<_> = (extra..cap + extra).collect();
    assert_eq!(statuses, expected);
}

#[test]
fn osc8_malformed_payload_is_ignored_without_mutating_active_link() {
    let t = run(b"\x1b]8;;https://example.test\x07A\x1b]8;missing-separator\x07B");

    assert_eq!(cell(&t, 0, 0).hyperlink, cell(&t, 1, 0).hyperlink);
    assert_eq!(t.hyperlinks.len(), 1);
    assert_eq!(t.hyperlinks[0].uri, "https://example.test");
}

#[test]
fn osc7_cwd_updates_from_file_uri_and_rejects_malformed_payloads() {
    let t = run(b"\x1b]7;file://localhost/Users/noa%20dev/project\x07\
          \x1b]7;file://localhost/%zz\x07");

    assert_eq!(t.cwd.as_deref(), Some("/Users/noa dev/project"));
}

#[test]
fn osc7_empty_value_resets_cwd_rather_than_ignoring_it() {
    // AC-OSC-1: `OSC 7 ; ST` (empty value) is a pwd reset, not `Malformed` —
    // it must clear an already-set cwd rather than leave it untouched.
    let t = run(b"\x1b]7;file://localhost/tmp\x07\x1b]7;\x07");

    assert!(t.cwd.is_none());
}

#[test]
fn osc7_non_local_host_is_ignored_leaving_prior_cwd_unchanged() {
    // AC-OSC-2: a hostname that can't possibly match this test-running
    // machine is rejected; the earlier accepted cwd survives untouched.
    let t = run(b"\x1b]7;file://localhost/first\x07\
          \x1b]7;file://evil-remote-host/tmp\x07");

    assert_eq!(t.cwd.as_deref(), Some("/first"));
}

#[test]
fn osc7_empty_and_localhost_hosts_are_always_accepted() {
    // AC-OSC-3: empty host and `localhost` both bypass hostname resolution
    // entirely, so this holds regardless of the real machine's name.
    let empty_host = run(b"\x1b]7;file:///Users/x\x07");
    let localhost = run(b"\x1b]7;file://localhost/Users/x\x07");

    assert_eq!(empty_host.cwd.as_deref(), Some("/Users/x"));
    assert_eq!(localhost.cwd.as_deref(), Some("/Users/x"));
}

#[test]
fn osc7_kitty_shell_cwd_scheme_is_accepted_as_a_raw_path() {
    // AC-OSC-4: the empty-host form.
    let t = run(b"\x1b]7;kitty-shell-cwd:///Users/x\x07");

    assert_eq!(t.cwd.as_deref(), Some("/Users/x"));
}

#[test]
fn osc7_kitty_shell_cwd_with_localhost_host_is_accepted() {
    let t = run(b"\x1b]7;kitty-shell-cwd://localhost/Users/x\x07");

    assert_eq!(t.cwd.as_deref(), Some("/Users/x"));
}

#[test]
fn osc7_kitty_shell_cwd_non_local_host_is_ignored_leaving_prior_cwd_unchanged() {
    // The host is validated through the same gate as `file://` (REQ-OSC-2).
    let t = run(b"\x1b]7;kitty-shell-cwd://localhost/first\x07\
          \x1b]7;kitty-shell-cwd://evil-remote-host/tmp\x07");

    assert_eq!(t.cwd.as_deref(), Some("/first"));
}

#[test]
fn osc7_kitty_shell_cwd_path_is_taken_raw_without_percent_decoding() {
    // kitty semantics (REQ-OSC-3): unlike `file://`, `%20` in the path stays
    // literal rather than being decoded to a space.
    let t = run(b"\x1b]7;kitty-shell-cwd:///Users/noa%20dev\x07");

    assert_eq!(t.cwd.as_deref(), Some("/Users/noa%20dev"));
}

#[test]
fn hostname_matches_local_accepts_case_insensitive_full_or_short_label_shapes() {
    // Pure-function coverage (REQ-OSC-2's match rule) that does not depend
    // on the real machine's hostname: a machine named `SG-H-0001` must match
    // itself, an FQDN, a differently-cased short form, and vice versa.
    use crate::osc::hostname_matches_local;

    assert!(hostname_matches_local("sg-h-0001", "SG-H-0001"));
    assert!(hostname_matches_local("SG-H-0001.local", "sg-h-0001"));
    assert!(hostname_matches_local("sg-h-0001", "SG-H-0001.local"));
    assert!(hostname_matches_local("", "SG-H-0001"));
    assert!(hostname_matches_local("localhost", "SG-H-0001"));
    assert!(!hostname_matches_local("evil-remote-host", "SG-H-0001"));
    assert!(!hostname_matches_local(
        "sg-h-0002.local",
        "SG-H-0001.local"
    ));
}

#[test]
fn hostname_matches_any_local_accepts_names_the_machine_went_by_earlier() {
    // macOS renames the host on every network change (DHCP reverse-DNS name
    // online, `<name>.local` offline) while a shell's `$HOST` is frozen at
    // its own startup. A shell started under either name must still be
    // treated as local, or new-tab cwd inheritance silently breaks.
    use crate::osc::hostname_matches_any_local;

    let seen = [
        "MacBook-Air.local",
        "ip-192-168-0-64.ap-northeast-1.compute.internal",
    ];
    assert!(hostname_matches_any_local("MacBook-Air.local", seen));
    assert!(hostname_matches_any_local("macbook-air", seen));
    assert!(hostname_matches_any_local("ip-192-168-0-64", seen));
    assert!(hostname_matches_any_local("localhost", seen));
    assert!(!hostname_matches_any_local("build-box.example.com", seen));
    // No observed name at all still honours the empty/localhost shortcuts.
    assert!(hostname_matches_any_local("", []));
    assert!(!hostname_matches_any_local("MacBook-Air.local", []));
}

#[test]
fn osc133_prompt_marks_record_cursor_positions_and_exit_status() {
    let t = run(b"\x1b]133;A\x07$ \x1b]133;B\x07cmd\x1b]133;C\x07\x1b]133;D;7\x07");

    assert_eq!(t.shell_marks.len(), 4);
    assert_eq!(t.shell_marks[0].kind, ShellIntegrationMarkKind::PromptStart);
    assert_eq!(t.shell_marks[0].point, crate::SelectionPoint { x: 0, y: 0 });
    assert_eq!(t.shell_marks[1].kind, ShellIntegrationMarkKind::InputStart);
    assert_eq!(t.shell_marks[1].point, crate::SelectionPoint { x: 2, y: 0 });
    assert_eq!(
        t.shell_marks[2].kind,
        ShellIntegrationMarkKind::CommandStart
    );
    assert_eq!(t.shell_marks[2].point, crate::SelectionPoint { x: 5, y: 0 });
    assert_eq!(t.shell_marks[3].kind, ShellIntegrationMarkKind::CommandEnd);
    assert_eq!(t.shell_marks[3].exit_status, Some(7));
}

#[test]
fn osc133_latest_command_start_marks_running_program() {
    assert!(!run(b"plain shell output").has_running_program());
    assert!(!run(b"\x1b]133;A\x07$ \x1b]133;B\x07").has_running_program());
    assert!(run(b"\x1b]133;A\x07$ \x1b]133;B\x07cmd\x1b]133;C\x07").has_running_program());
    assert!(
        !run(b"\x1b]133;A\x07$ \x1b]133;B\x07cmd\x1b]133;C\x07\x1b]133;D;0\x07")
            .has_running_program()
    );
    assert!(
        !run(b"\x1b]133;A\x07$ \x1b]133;B\x07cmd\x1b]133;C\x07\x1b]133;A\x07")
            .has_running_program()
    );
}

#[test]
fn scroll_to_prompt_jumps_between_prompt_marks() {
    // A 3-row screen with three prompts (OSC 133;A) separated by output, so
    // history scrolls and the prompts land at known absolute rows:
    // history = [p0, a, b, p1, c, d, p2] (indices 0..=6), prompts at 0/3/6.
    let mut t = Terminal::new(GridSize::new(20, 3));
    let mut s = Stream::new();
    s.feed(b"\x1b]133;A\x07p0\r\na\r\nb\r\n", &mut t);
    s.feed(b"\x1b]133;A\x07p1\r\nc\r\nd\r\n", &mut t);
    s.feed(b"\x1b]133;A\x07p2", &mut t);

    let prompt_rows: Vec<usize> = t
        .shell_marks
        .iter()
        .filter(|mark| mark.kind == ShellIntegrationMarkKind::PromptStart)
        .map(|mark| mark.point.y)
        .collect();
    assert_eq!(prompt_rows, vec![0, 3, 6]);

    // First cell pair of the top visible row, to identify which prompt line
    // is at the viewport top after a jump.
    let top_line = |t: &Terminal| -> String {
        let rows = t.primary.visible_rows();
        let row = &rows[0];
        row.cells[0]
            .text_chars()
            .chain(row.cells[1].text_chars())
            .collect()
    };

    t.scroll_viewport_to_bottom();
    assert_eq!(t.viewport_offset(), 0);

    // Prev from the bottom lands on the prompt just above the viewport top (p1).
    assert!(t.scroll_to_prompt(PromptJump::Prev));
    assert_eq!(t.viewport_offset(), 1);
    assert_eq!(top_line(&t), "p1");

    // Another Prev climbs to the oldest prompt (p0), clamped to the top.
    assert!(t.scroll_to_prompt(PromptJump::Prev));
    assert_eq!(t.viewport_offset(), 4);
    assert_eq!(top_line(&t), "p0");

    // No prompt above the top: no-op, viewport unchanged.
    assert!(!t.scroll_to_prompt(PromptJump::Prev));
    assert_eq!(t.viewport_offset(), 4);

    // Next walks back down through the prompts.
    assert!(t.scroll_to_prompt(PromptJump::Next));
    assert_eq!(t.viewport_offset(), 1);
    assert_eq!(top_line(&t), "p1");
}

#[test]
fn scroll_to_prompt_skips_continuation_prompts() {
    // history = [p0, k1, k2, x, p1, y] on a 2-row screen: p0's two
    // continuation lines (`133;A;k=s`) are not jump targets.
    let mut t = Terminal::new(GridSize::new(20, 2));
    let mut s = Stream::new();
    s.feed(
        b"\x1b]133;A\x07p0\r\n\x1b]133;A;k=s\x07k1\r\n\x1b]133;A;k=s\x07k2\r\nx\r\n",
        &mut t,
    );
    s.feed(b"\x1b]133;A\x07p1\r\ny", &mut t);
    t.scroll_viewport_to_bottom();
    assert!(t.scroll_to_prompt(PromptJump::Prev));
    assert_eq!(t.viewport_offset(), 4, "lands on p0, not k2");
    assert!(t.scroll_to_prompt(PromptJump::Next));
    assert_eq!(t.viewport_offset(), 0, "skips k1/k2 on the way back to p1");
}

#[test]
fn scroll_to_prompt_without_marks_is_a_noop() {
    let mut t = run_size(20, 3, b"hello\r\nworld\r\nfoo\r\nbar\r\n");
    let before = t.viewport_offset();
    assert!(!t.scroll_to_prompt(PromptJump::Prev));
    assert!(!t.scroll_to_prompt(PromptJump::Next));
    assert_eq!(t.viewport_offset(), before);
}

#[test]
fn osc_protocol_state_clears_on_full_reset() {
    let mut t = run(b"\x1b]7;file://localhost/tmp\x07\
          \x1b]8;;https://example.test\x07A\
          \x1b]133;A\x07\
          \x1b]9;4;1;42\x07\
          \x1bc");

    assert!(t.cwd.is_none());
    assert!(t.hyperlinks.is_empty());
    assert!(t.shell_marks.is_empty());
    assert_eq!(t.progress(), None);
    assert_eq!(
        t.take_pending_progress_update(),
        Some(crate::ProgressUpdate::Clear)
    );
    assert_eq!(cell(&t, 0, 0).hyperlink, None);
}

#[test]
fn osc9_queues_a_notification_with_no_title() {
    let mut t = run(b"\x1b]9;build finished\x07");

    let notifications = t.take_pending_notifications();
    assert_eq!(notifications.len(), 1);
    assert_eq!(notifications[0].title, None);
    assert_eq!(notifications[0].body, "build finished");
}

#[test]
fn osc9_body_keeps_embedded_semicolons() {
    let mut t = run(b"\x1b]9;a;b;c\x1b\\");

    let notifications = t.take_pending_notifications();
    assert_eq!(notifications[0].body, "a;b;c");
}

#[test]
fn osc9_empty_body_queues_nothing() {
    let mut t = run(b"\x1b]9;\x07");
    assert!(t.take_pending_notifications().is_empty());
}

#[test]
fn osc9_4_progress_report_updates_typed_state_without_notification() {
    let mut t = run(b"\x1b]9;4;1;50\x07");
    assert!(t.take_pending_notifications().is_empty());
    let progress = t.progress().unwrap();
    assert!(matches!(progress, crate::TerminalProgress::Normal(_)));
    assert_eq!(progress.value().unwrap().get(), 50);
    assert_eq!(
        t.take_pending_progress_update(),
        Some(crate::ProgressUpdate::Set(progress))
    );
    assert_eq!(t.take_pending_progress_update(), None);
}

#[test]
fn osc9_4_progress_clear_is_not_a_notification() {
    let mut t = run(b"\x1b]9;4;1;50\x07\x1b]9;4;0;0\x07");
    assert!(t.take_pending_notifications().is_empty());
    assert_eq!(t.progress(), None);
    assert_eq!(
        t.take_pending_progress_update(),
        Some(crate::ProgressUpdate::Clear)
    );
}

#[test]
fn osc9_4_supports_all_states_and_last_write_wins() {
    let mut t = run(b"\x1b]9;4;3\x07\x1b]9;4;4;20\x07\x1b]9;4;2;75\x07");
    let progress = t.progress().unwrap();
    assert!(matches!(progress, crate::TerminalProgress::Error(_)));
    assert_eq!(progress.value().unwrap().get(), 75);
    assert_eq!(
        t.take_pending_progress_update(),
        Some(crate::ProgressUpdate::Set(progress))
    );
}

#[test]
fn osc9_4_error_and_pause_accept_optional_percentages() {
    let mut t = run(b"\x1b]9;4;2\x07");
    assert_eq!(t.progress(), Some(crate::TerminalProgress::Error(None)));

    t = run(b"\x1b]9;4;2;\x07");
    assert_eq!(t.progress(), Some(crate::TerminalProgress::Error(None)));

    t = run(b"\x1b]9;4;4\x07");
    assert_eq!(t.progress(), Some(crate::TerminalProgress::Paused(None)));

    t = run(b"\x1b]9;4;4;\x07");
    assert_eq!(t.progress(), Some(crate::TerminalProgress::Paused(None)));
}

#[test]
fn osc9_4_state_four_is_paused() {
    let mut t = run(b"\x1b]9;4;4;20\x07");
    let progress = t.progress().unwrap();
    assert!(matches!(progress, crate::TerminalProgress::Paused(Some(_))));
    assert_eq!(progress.value().unwrap().get(), 20);
    assert_eq!(
        t.take_pending_progress_update(),
        Some(crate::ProgressUpdate::Set(progress))
    );
}

#[test]
fn osc9_4_completion_survives_a_trailing_clear_in_the_same_feed() {
    let mut t = run(b"\x1b]9;4;1;100\x07\x1b]9;4;0\x07");
    assert_eq!(t.progress(), None);
    assert_eq!(
        t.take_pending_progress_update(),
        Some(crate::ProgressUpdate::Clear)
    );
    assert_eq!(
        t.take_pending_progress_cue(),
        Some(crate::ProgressCue::Complete)
    );
    assert_eq!(t.take_pending_progress_cue(), None);
}

#[test]
fn osc9_4_error_transition_survives_a_trailing_clear_in_the_same_feed() {
    let mut t = run(b"\x1b]9;4;2\x07\x1b]9;4;0\x07");
    assert_eq!(t.progress(), None);
    assert_eq!(
        t.take_pending_progress_update(),
        Some(crate::ProgressUpdate::Clear)
    );
    assert_eq!(
        t.take_pending_progress_cue(),
        Some(crate::ProgressCue::Error)
    );
    assert_eq!(t.take_pending_progress_cue(), None);
}

#[test]
fn osc9_4_error_then_completion_keeps_only_the_last_cue() {
    let mut t = run(b"\x1b]9;4;2\x07\x1b]9;4;1;100\x07");
    assert_eq!(
        t.take_pending_progress_cue(),
        Some(crate::ProgressCue::Complete)
    );
}

#[test]
fn osc9_4_completion_then_error_keeps_only_the_last_cue() {
    let mut t = run(b"\x1b]9;4;1;100\x07\x1b]9;4;2\x07");
    assert_eq!(
        t.take_pending_progress_cue(),
        Some(crate::ProgressCue::Error)
    );
}

#[test]
fn osc9_4_rejects_invalid_percentages_without_changing_state() {
    let mut t = run(b"\x1b]9;4;1;101\x07\x1b]9;4;2;nope\x07");
    assert_eq!(t.progress(), None);
    assert_eq!(t.take_pending_progress_update(), None);
    assert!(t.take_pending_notifications().is_empty());
}

#[test]
fn osc9_4x_body_is_still_a_notification() {
    // Starts with `4` but is not the `9;4;` progress form, so it notifies.
    let mut t = run(b"\x1b]9;4x\x07");
    let notifications = t.take_pending_notifications();
    assert_eq!(notifications.len(), 1);
    assert_eq!(notifications[0].body, "4x");
}

#[test]
fn osc777_notify_queues_title_and_body() {
    let mut t = run(b"\x1b]777;notify;Title;the body\x1b\\");

    let notifications = t.take_pending_notifications();
    assert_eq!(notifications.len(), 1);
    assert_eq!(notifications[0].title.as_deref(), Some("Title"));
    assert_eq!(notifications[0].body, "the body");
}

#[test]
fn osc777_notify_body_keeps_embedded_semicolons() {
    let mut t = run(b"\x1b]777;notify;T;a;b\x07");

    let notifications = t.take_pending_notifications();
    assert_eq!(notifications[0].title.as_deref(), Some("T"));
    assert_eq!(notifications[0].body, "a;b");
}

#[test]
fn osc777_ignores_non_notify_subcommands() {
    let mut t = run(b"\x1b]777;precmd;foo\x07");
    assert!(t.take_pending_notifications().is_empty());
}

#[test]
fn osc777_without_a_body_queues_nothing() {
    let mut t = run(b"\x1b]777;notify;just a title\x07");
    assert!(t.take_pending_notifications().is_empty());
}

#[test]
fn notification_queue_drops_the_oldest_past_the_cap() {
    let mut t = Terminal::new(GridSize::new(80, 24));
    let mut s = Stream::new();
    // 40 notifications into a queue capped at 32: the first 8 are evicted, so
    // the survivors are bodies 8..=39, oldest first.
    for i in 0..40 {
        s.feed(format!("\x1b]9;n{i}\x07").as_bytes(), &mut t);
    }

    let notifications = t.take_pending_notifications();
    assert_eq!(notifications.len(), 32);
    assert_eq!(notifications.first().unwrap().body, "n8");
    assert_eq!(notifications.last().unwrap().body, "n39");
}

#[test]
fn osc52_write_is_decoded_and_queued() {
    let mut t = run(b"\x1b]52;c;aGVsbG8=\x07");

    assert_eq!(t.take_pending_clipboard_writes(), vec!["hello".to_string()]);
    assert!(t.pending_writes.is_empty());
}

#[test]
fn osc52_rejects_query_by_default() {
    let mut t = run(b"\x1b]52;c;?\x07");

    assert!(t.take_pending_clipboard_writes().is_empty());
    assert!(t.take_pending_clipboard_reads().is_empty());
    assert!(t.pending_writes.is_empty());
}

#[test]
fn osc52_query_queues_a_read_request_when_allowed() {
    let mut t = Terminal::new(GridSize::new(80, 24));
    t.osc52_policy.allow_read = true;
    let mut s = Stream::new();
    s.feed(b"\x1b]52;c;?\x07", &mut t);

    // The grid queues a read request rather than replying inline (it can't
    // read the system clipboard); no bytes go to the pty yet.
    assert_eq!(t.take_pending_clipboard_reads(), vec!["c".to_string()]);
    assert!(t.pending_writes.is_empty());
}

#[test]
fn osc52_read_reply_base64_encodes_the_clipboard_text() {
    // "hi" -> "aGk=", full ST-terminated OSC 52 reply.
    assert_eq!(
        Terminal::osc52_read_reply("c", "hi"),
        b"\x1b]52;c;aGk=\x1b\\".to_vec()
    );
    // Round-trips the write test's payload ("hello" -> "aGVsbG8=").
    assert_eq!(
        Terminal::osc52_read_reply("c", "hello"),
        b"\x1b]52;c;aGVsbG8=\x1b\\".to_vec()
    );
}

#[test]
fn osc52_primary_and_secondary_targets_map_to_the_clipboard() {
    // macOS has one system clipboard; `p`/`s` writes land there instead of
    // being silently dropped (Ghostty's fallback behavior).
    let mut t = run(b"\x1b]52;p;aGVsbG8=\x07");
    assert_eq!(t.take_pending_clipboard_writes(), vec!["hello".to_string()]);

    // A `p` query queues a read echoing the requested target.
    let mut t = Terminal::new(GridSize::new(80, 24));
    t.osc52_policy.allow_read = true;
    let mut s = Stream::new();
    s.feed(b"\x1b]52;p;?\x07", &mut t);
    assert_eq!(t.take_pending_clipboard_reads(), vec!["p".to_string()]);

    // A target without any known selection char is still ignored.
    let mut t = run(b"\x1b]52;q;aGVsbG8=\x07");
    assert!(t.take_pending_clipboard_writes().is_empty());
}

#[test]
fn osc52_write_accepts_unpadded_base64() {
    // "hi" -> "aGk" without the trailing `=`.
    let mut t = run(b"\x1b]52;c;aGk\x07");
    assert_eq!(t.take_pending_clipboard_writes(), vec!["hi".to_string()]);

    // "hello" -> "aGVsbG8" without padding.
    let mut t = run(b"\x1b]52;c;aGVsbG8\x07");
    assert_eq!(t.take_pending_clipboard_writes(), vec!["hello".to_string()]);

    // A single leftover symbol can never encode a byte: still rejected.
    let mut t = run(b"\x1b]52;c;aGkA1\x07");
    assert!(t.take_pending_clipboard_writes().is_empty());
}

#[test]
fn osc52_default_limit_accepts_multi_kilobyte_payloads() {
    // A 64 KiB payload (well past the old 3 KiB cap) decodes and queues.
    let raw = vec![b'x'; 64 * 1024];
    let mut encoded = Vec::new();
    crate::osc::encode_base64(&raw, &mut encoded);
    let mut seq = b"\x1b]52;c;".to_vec();
    seq.extend_from_slice(&encoded);
    seq.push(0x07);

    let mut t = run(&seq);
    let writes = t.take_pending_clipboard_writes();
    assert_eq!(writes.len(), 1);
    assert_eq!(writes[0].len(), 64 * 1024);
}

#[test]
fn osc52_flood_within_one_feed_keeps_only_the_last_write() {
    // Many OSC 52 writes delivered in a single feed (mirrors a large pty
    // batch coalescing tens of thousands of minimal writes): only the final
    // one should survive the queue, so the app layer never issues more than
    // one pasteboard syscall per drained batch.
    let mut bytes = Vec::new();
    for i in 0..500 {
        bytes.extend_from_slice(format!("\x1b]52;c;{}\x07", encode(&format!("n{i}"))).as_bytes());
    }
    let mut t = run(&bytes);
    assert_eq!(t.take_pending_clipboard_writes(), vec!["n499".to_string()]);

    fn encode(s: &str) -> String {
        let mut out = Vec::new();
        crate::osc::encode_base64(s.as_bytes(), &mut out);
        String::from_utf8(out).unwrap()
    }
}

#[test]
fn osc52_flood_does_not_affect_read_requests() {
    // Reads must never be coalesced away — each one owes its requester a pty
    // reply. Interleave writes and reads and confirm every read survives.
    let mut t = Terminal::new(GridSize::new(80, 24));
    t.osc52_policy.allow_read = true;
    let mut s = Stream::new();
    s.feed(b"\x1b]52;c;aGVsbG8=\x07", &mut t);
    s.feed(b"\x1b]52;c;?\x07", &mut t);
    s.feed(b"\x1b]52;c;d29ybGQ=\x07", &mut t);
    s.feed(b"\x1b]52;p;?\x07", &mut t);

    assert_eq!(t.take_pending_clipboard_writes(), vec!["world".to_string()]);
    assert_eq!(
        t.take_pending_clipboard_reads(),
        vec!["c".to_string(), "p".to_string()]
    );
}

#[test]
fn osc52_policy_can_disable_writes_and_limit_payloads() {
    let mut t = Terminal::new(GridSize::new(80, 24));
    t.osc52_policy.allow_write = false;
    let mut s = Stream::new();
    s.feed(b"\x1b]52;c;aGk=\x07", &mut t);
    assert!(t.take_pending_clipboard_writes().is_empty());

    t.osc52_policy.allow_write = true;
    t.osc52_policy.max_decoded_bytes = 1;
    s.feed(b"\x1b]52;c;aGk=\x07", &mut t);
    assert!(t.take_pending_clipboard_writes().is_empty());
}

#[test]
fn osc_palette_set_query_and_selected_reset() {
    let t = run(b"\x1b]4;1;#112233\x07\
          \x1b]4;1;?\x07\
          \x1b]104;1\x07\
          \x1b]4;1;?\x07");

    assert_eq!(t.colors.palette(1), None);
    assert_eq!(
        t.pending_writes,
        b"\x1b]4;1;rgb:1111/2222/3333\x1b\\\
          \x1b]4;1;rgb:cdcd/0000/0000\x1b\\"
    );
}

#[test]
fn osc_palette_accepts_multiple_pairs_and_resets_all() {
    let t = run(b"\x1b]4;1;#010203;2;rgb:0404/0505/0606\x07\
          \x1b]104\x07");

    assert_eq!(t.colors.palette(1), None);
    assert_eq!(t.colors.palette(2), None);
}

#[test]
fn osc_default_slots_set_query_and_reset() {
    let t = run(b"\x1b]10;#112233\x07\
          \x1b]11;rgb:4444/5555/6666\x07\
          \x1b]12;rgb:a/b/c\x07\
          \x1b]10;?\x07\
          \x1b]11;?\x07\
          \x1b]12;?\x07\
          \x1b]110\x07\
          \x1b]111\x07\
          \x1b]112\x07");

    assert_eq!(t.colors.default_fg(), None);
    assert_eq!(t.colors.default_bg(), None);
    assert_eq!(t.colors.cursor(), None);
    assert_eq!(
        t.pending_writes,
        b"\x1b]10;rgb:1111/2222/3333\x1b\\\
          \x1b]11;rgb:4444/5555/6666\x1b\\\
          \x1b]12;rgb:aaaa/bbbb/cccc\x1b\\"
    );
}

#[test]
fn osc_default_queries_use_theme_defaults() {
    let t = run(b"\x1b]10;?\x07\x1b]11;?\x07\x1b]12;?\x07");

    assert_eq!(
        t.pending_writes,
        b"\x1b]10;rgb:e0e0/e0e0/e0e0\x1b\\\
          \x1b]11;rgb:1e1e/1e1e/1e1e\x1b\\\
          \x1b]12;rgb:e0e0/e0e0/e0e0\x1b\\"
    );
}

#[test]
fn terminal_colors_default_base_layer_matches_legacy_defaults() {
    let colors = crate::TerminalColors::default();

    assert_eq!(colors.base_default_fg(), DEFAULT_FG);
    assert_eq!(colors.base_default_bg(), DEFAULT_BG);
    assert_eq!(colors.base_cursor(), DEFAULT_CURSOR);
    assert_eq!(colors.base_palette(1), xterm_palette_color(1));
    assert_eq!(colors.default_fg(), None);
    assert_eq!(colors.default_bg(), None);
    assert_eq!(colors.cursor(), None);
    assert_eq!(colors.palette(1), None);
}

#[test]
fn terminal_set_base_colors_seeds_colors_without_clearing_dynamic_overrides() {
    let mut palette = xterm_palette();
    palette[1] = Rgb::new(0x10, 0x20, 0x30);
    let dynamic_fg = Rgb::new(0x01, 0x02, 0x03);
    let dynamic_palette = Rgb::new(0x04, 0x05, 0x06);
    let mut t = Terminal::new(GridSize::new(80, 24));
    t.colors.set_default_fg(dynamic_fg);
    t.colors.set_palette(1, dynamic_palette);

    t.set_base_colors(
        Rgb::new(0xaa, 0xbb, 0xcc),
        Rgb::new(0x11, 0x22, 0x33),
        Rgb::new(0x44, 0x55, 0x66),
        palette,
    );

    assert_eq!(t.colors.base_default_fg(), Rgb::new(0xaa, 0xbb, 0xcc));
    assert_eq!(t.colors.base_default_bg(), Rgb::new(0x11, 0x22, 0x33));
    assert_eq!(t.colors.base_cursor(), Rgb::new(0x44, 0x55, 0x66));
    assert_eq!(t.colors.base_palette(1), Rgb::new(0x10, 0x20, 0x30));
    assert_eq!(t.colors.default_fg(), Some(dynamic_fg));
    assert_eq!(t.colors.palette(1), Some(dynamic_palette));
    assert_eq!(t.colors.default_bg(), None);
    assert_eq!(t.colors.cursor(), None);
}

#[test]
fn osc_11_and_color_queries_report_active_base_colors() {
    let mut palette = xterm_palette();
    palette[1] = Rgb::new(0x10, 0x20, 0x30);
    let mut t = run_with_base_colors(
        b"\x1b]4;1;?\x07\
          \x1b]10;?\x07\
          \x1b]11;?\x07\
          \x1b]12;?\x07",
        Rgb::new(0x0a, 0x0b, 0x0c),
        Rgb::new(0xaa, 0xbb, 0xcc),
        Rgb::new(0x44, 0x55, 0x66),
        palette,
    );

    assert_eq!(
        t.take_pending_writes(),
        b"\x1b]4;1;rgb:1010/2020/3030\x1b\\\
          \x1b]10;rgb:0a0a/0b0b/0c0c\x1b\\\
          \x1b]11;rgb:aaaa/bbbb/cccc\x1b\\\
          \x1b]12;rgb:4444/5555/6666\x1b\\"
    );
}

#[test]
fn color_queries_take_the_answer_colors_until_the_program_sets_its_own() {
    const ASK_ALL: &[u8] = b"\x1b]4;1;?\x07\x1b]10;?\x07\x1b]11;?\x07\x1b]12;?\x07";
    let answers = |colors: [&str; 4]| {
        let [palette, fg, bg, cursor] = colors;
        format!(
            "\x1b]4;1;rgb:{palette}\x1b\\\x1b]10;rgb:{fg}\x1b\\\
             \x1b]11;rgb:{bg}\x1b\\\x1b]12;rgb:{cursor}\x1b\\"
        )
        .into_bytes()
    };
    let mut palette = xterm_palette();
    palette[1] = Rgb::new(4, 4, 4);
    let elsewhere = crate::AnswerColors {
        foreground: Rgb::new(1, 1, 1),
        background: Rgb::new(2, 2, 2),
        cursor: Rgb::new(3, 3, 3),
        palette: Box::new(palette),
    };
    let mut t = Terminal::new(GridSize::new(80, 24));
    Stream::new().feed(ASK_ALL, &mut t);
    let own = t.take_pending_writes();
    let shown = t.colors.clone();

    t.set_answer_colors(Some(std::sync::Arc::new(elsewhere)));
    assert_eq!(t.colors, shown);
    Stream::new().feed(ASK_ALL, &mut t);
    let told = ["0404/0404/0404", "0101/0101/0101", "0202/0202/0202"];
    let [palette, fg, bg] = told;
    assert_eq!(
        t.take_pending_writes(),
        answers([palette, fg, bg, "0303/0303/0303"])
    );

    Stream::new().feed(b"\x1b]11;#090909\x07\x1b]4;1;#080808\x07", &mut t);
    Stream::new().feed(ASK_ALL, &mut t);
    assert_eq!(
        t.take_pending_writes(),
        answers(["0808/0808/0808", fg, "0909/0909/0909", "0303/0303/0303"])
    );

    Stream::new().feed(b"\x1b]111\x07\x1b]104\x07", &mut t);
    t.set_answer_colors(None);
    Stream::new().feed(ASK_ALL, &mut t);
    assert_eq!(t.take_pending_writes(), own);
}

#[test]
fn the_color_scheme_is_that_of_the_background_the_program_is_told() {
    const DARK: &[u8] = b"\x1b[?997;1n";
    const LIGHT: &[u8] = b"\x1b[?997;2n";
    let mut t = Terminal::new(GridSize::new(80, 24));
    let scheme_after = |bytes: &[u8], t: &mut Terminal| {
        let mut stream = Stream::new();
        stream.feed(bytes, t);
        stream.feed(b"\x1b[?996n", t);
        t.take_pending_writes()
    };
    assert_eq!(scheme_after(b"", &mut t), DARK);

    t.set_answer_colors(Some(std::sync::Arc::new(crate::AnswerColors {
        foreground: Rgb::new(0, 0, 0),
        background: Rgb::new(250, 250, 250),
        cursor: Rgb::new(0, 0, 0),
        palette: Box::new(xterm_palette()),
    })));
    assert_eq!(scheme_after(b"", &mut t), LIGHT);
    assert_eq!(scheme_after(b"\x1b]11;#101010\x07", &mut t), DARK);
    assert_eq!(scheme_after(b"\x1b]111\x07", &mut t), LIGHT);

    t.set_answer_colors(None);
    assert_eq!(scheme_after(b"", &mut t), DARK);
}

#[test]
fn osc_resets_restore_active_base_colors() {
    let mut palette = xterm_palette();
    palette[1] = Rgb::new(0x12, 0x34, 0x56);
    let mut t = run_with_base_colors(
        b"\x1b]4;1;#010203\x07\
          \x1b]10;#040506\x07\
          \x1b]11;#070809\x07\
          \x1b]12;#0a0b0c\x07\
          \x1b]104;1\x07\
          \x1b]110\x07\
          \x1b]111\x07\
          \x1b]112\x07\
          \x1b]4;1;?\x07\
          \x1b]10;?\x07\
          \x1b]11;?\x07\
          \x1b]12;?\x07",
        Rgb::new(0xde, 0xad, 0xbe),
        Rgb::new(0x13, 0x57, 0x9b),
        Rgb::new(0x24, 0x68, 0xac),
        palette,
    );

    assert_eq!(t.colors.palette(1), None);
    assert_eq!(t.colors.default_fg(), None);
    assert_eq!(t.colors.default_bg(), None);
    assert_eq!(t.colors.cursor(), None);
    assert_eq!(
        t.take_pending_writes(),
        b"\x1b]4;1;rgb:1212/3434/5656\x1b\\\
          \x1b]10;rgb:dede/adad/bebe\x1b\\\
          \x1b]11;rgb:1313/5757/9b9b\x1b\\\
          \x1b]12;rgb:2424/6868/acac\x1b\\"
    );
}

#[test]
fn full_reset_preserves_active_base_colors() {
    let mut palette = xterm_palette();
    palette[2] = Rgb::new(0x21, 0x43, 0x65);
    let mut t = run_with_base_colors(
        b"\x1b]4;2;#010203\x07\
          \x1b]10;#040506\x07\
          \x1b]11;#070809\x07\
          \x1b]12;#0a0b0c\x07\
          \x1bc\
          \x1b]4;2;?\x07\
          \x1b]10;?\x07\
          \x1b]11;?\x07\
          \x1b]12;?\x07",
        Rgb::new(0x90, 0x91, 0x92),
        Rgb::new(0x30, 0x31, 0x32),
        Rgb::new(0x70, 0x71, 0x72),
        palette,
    );

    assert_eq!(t.colors.palette(2), None);
    assert_eq!(t.colors.default_fg(), None);
    assert_eq!(t.colors.default_bg(), None);
    assert_eq!(t.colors.cursor(), None);
    assert_eq!(
        t.take_pending_writes(),
        b"\x1b]4;2;rgb:2121/4343/6565\x1b\\\
          \x1b]10;rgb:9090/9191/9292\x1b\\\
          \x1b]11;rgb:3030/3131/3232\x1b\\\
          \x1b]12;rgb:7070/7171/7272\x1b\\"
    );
}

#[test]
fn osc_color_rejects_malformed_without_mutation_or_reply() {
    // `#bad` (three hex digits) and `OSC 10 ; a ; b` (foreground then
    // background) are valid per XParseColor and xterm; these are not.
    let t = run(b"\x1b]4;256;#112233\x07\
          \x1b]4;1;#ba\x07\
          \x1b]10;#01020g;#0405\x07\
          \x1b]11;rgb:12//34\x07\
          \x1b]12;not-a-color\x07\
          \x1b]110;unexpected\x07");

    assert_eq!(t.colors.palette(1), None);
    assert_eq!(t.colors.default_fg(), None);
    assert_eq!(t.colors.default_bg(), None);
    assert_eq!(t.colors.cursor(), None);
    assert!(t.pending_writes.is_empty());
}

#[test]
fn program_status_probe_is_answered() {
    let mut t = run(b"\x1b]7501;?\x1b\\");
    assert_eq!(t.take_pending_writes(), b"\x1b]7501;?\x1b\\");
    assert!(t.take_pending_agent_status().is_none());
}

#[test]
fn program_status_reports_map_onto_agent_state() {
    // title=base64("Edit main.rs")
    let mut t = run(b"\x1b]7501;state=working:app=claude-code:title=RWRpdCBtYWluLnJz\x1b\\");
    let report = t.take_pending_agent_status().unwrap().unwrap();
    assert_eq!(report.state, crate::AgentState::Running);
    assert_eq!(report.detail, "Edit main.rs");

    let mut t = run(b"\x1b]7501;state=blocked:app=claude-code:kind=permission\x1b\\");
    assert_eq!(
        t.take_pending_agent_status().unwrap().unwrap().state,
        crate::AgentState::Permission
    );
    let mut t = run(b"\x1b]7501;state=blocked:app=codex\x1b\\");
    assert_eq!(
        t.take_pending_agent_status().unwrap().unwrap().state,
        crate::AgentState::Input
    );

    let mut t = run(b"\x1b]7501;state=clear\x1b\\");
    assert_eq!(t.take_pending_agent_status(), Some(None));
    assert!(t.take_pending_notifications().is_empty());
}

// AU-01: an `OSC 7501` blocked report says whether it is a permission
// prompt or a question; `kind=auth` stays an error and is neither. Hook
// reports (`OSC 777`) never say.
#[test]
fn program_status_blocked_says_what_it_waits_on() {
    let blocked = |bytes: &[u8]| run(bytes).take_pending_agent_status().unwrap().unwrap();

    let report = blocked(b"\x1b]7501;state=blocked:app=claude-code:kind=permission\x1b\\");
    assert_eq!(report.blocked, Some(crate::AgentBlock::Permission));
    let report = blocked(b"\x1b]7501;state=blocked:app=codex:kind=question\x1b\\");
    assert_eq!(report.state, crate::AgentState::Input);
    assert_eq!(report.blocked, Some(crate::AgentBlock::Question));
    let report = blocked(b"\x1b]7501;state=blocked:app=codex\x1b\\");
    assert_eq!(report.blocked, Some(crate::AgentBlock::Question));
    let report = blocked(b"\x1b]7501;state=blocked:app=claude-code:kind=auth\x1b\\");
    assert_eq!(report.state, crate::AgentState::Error);
    assert_eq!(report.blocked, None);

    assert_eq!(
        blocked(b"\x1b]7501;state=working:app=codex\x1b\\").blocked,
        None
    );
    let hook = blocked(b"\x1b]777;noa-agent;input;\x1b\\");
    assert_eq!((hook.blocked, hook.app), (None, None));
}

// The board needs to know which agent a pane runs even when no foreground
// process was sampled: the report names its app.
#[test]
fn program_status_carries_the_reporting_app() {
    let app = |bytes: &[u8]| run(bytes).take_pending_agent_status().unwrap().unwrap().app;

    assert_eq!(
        app(b"\x1b]7501;state=working:app=claude-code\x1b\\").as_deref(),
        Some("claude-code")
    );
    assert_eq!(
        app(b"\x1b]7501;state=blocked:kind=permission:app=antigravity\x07").as_deref(),
        Some("antigravity")
    );
    assert_eq!(
        app(b"\x1b]7501;state=working:app=codex\x1b\\\x1b]7501;state=idle:app=codex\x1b\\")
            .as_deref(),
        Some("codex")
    );
    assert_eq!(app(b"\x1b]7501;state=working\x1b\\"), None);
    assert_eq!(app(b"\x1b]7501;state=working:app=a b\x1b\\"), None);
}

#[test]
fn program_status_idle_is_finished_only_after_activity() {
    let mut fresh = run(b"\x1b]7501;state=idle:app=codex\x1b\\");
    assert_eq!(fresh.take_pending_agent_status(), Some(None));

    let mut t = run(b"\x1b]7501;state=working:app=codex\x1b\\\x1b]7501;state=idle:app=codex\x1b\\");
    assert_eq!(
        t.take_pending_agent_status().unwrap().unwrap().state,
        crate::AgentState::Finished
    );
}

// Claude Code ends a completed turn with `state=done` and a failed one with
// `state=error` (`idle` only after a stopped turn); both were ignored, so a
// finished worker stayed `running`.
#[test]
fn program_status_done_and_error_end_the_turn() {
    // msg=base64("All tests pass")
    let mut t = run(
        b"\x1b]7501;state=working:app=claude-code\x1b\\\x1b]7501;state=done:app=claude-code:msg=QWxsIHRlc3RzIHBhc3M=\x1b\\",
    );
    let report = t.take_pending_agent_status().unwrap().unwrap();
    assert_eq!(report.state, crate::AgentState::Finished);
    assert_eq!(report.detail, "All tests pass");

    // msg=base64("API error")
    let mut t = run(
        b"\x1b]7501;state=working:app=claude-code\x1b\\\x1b]7501;state=error:app=claude-code:msg=QVBJIGVycm9y\x1b\\",
    );
    let report = t.take_pending_agent_status().unwrap().unwrap();
    assert_eq!(report.state, crate::AgentState::Error);
    assert_eq!(report.detail, "API error");
}

// Review finding: a full reset (RIS, `ESC c`) clears the agent state but is
// not a report, yet it advanced the report count.
#[test]
fn a_full_reset_clears_the_agent_state_without_counting_a_report() {
    let mut t = run(b"\x1bc");
    assert_eq!(t.take_pending_agent_status(), Some(None));
    assert_eq!(t.take_pending_agent_reports(), 0);
}

#[test]
fn program_status_subagent_entries_do_not_touch_the_card() {
    let mut t = run(b"\x1b]7501;state=working:app=claude-code:id=agent-1\x1b\\\x1b]7501;state=clear:id=agent-1\x1b\\");
    assert!(t.take_pending_agent_status().is_none());
    assert!(t.take_pending_writes().is_empty());
}

#[test]
fn osc22_sets_and_resets_the_pointer_shape() {
    let mut t = run(b"\x1b]22;pointer\x1b\\");
    assert_eq!(t.mouse_shape(), Some("pointer"));
    assert!(t.take_mouse_shape_changed());
    assert!(!t.take_mouse_shape_changed());

    Stream::new().feed(b"\x1b]22;pointer\x07", &mut t);
    assert!(!t.take_mouse_shape_changed(), "same shape is not a change");

    Stream::new().feed(b"\x1b]22;evil;name\x07\x1b]22;\xe3\x81\x82\x07", &mut t);
    assert_eq!(
        t.mouse_shape(),
        Some("pointer"),
        "invalid names are ignored"
    );

    Stream::new().feed(b"\x1b]22;default\x07", &mut t);
    assert_eq!(t.mouse_shape(), None);
    assert!(t.take_mouse_shape_changed());

    Stream::new().feed(b"\x1b]22;text\x07\x1bc", &mut t);
    assert_eq!(t.mouse_shape(), None, "RIS restores the default pointer");
}

#[test]
fn file_uri_path_on_accepts_only_the_named_host() {
    for host in ["", "localhost", "home-mini", "Home-Mini.local"] {
        let uri = format!("file://{host}/tmp/a%20b.txt#L10");
        let path = crate::file_uri_path_on(&uri, "home-mini");
        assert_eq!(path.as_deref(), Some("/tmp/a b.txt"), "{host}");
    }
    for uri in ["file://home/tmp/a", "file://relative", "https://home-mini/"] {
        assert_eq!(crate::file_uri_path_on(uri, "home-mini"), None, "{uri}");
    }
}

#[test]
fn local_file_uri_path_accepts_only_this_host() {
    assert_eq!(
        crate::local_file_uri_path("file:///tmp/a%20b.txt").as_deref(),
        Some("/tmp/a b.txt")
    );
    assert_eq!(
        crate::local_file_uri_path("file://localhost/etc/hosts").as_deref(),
        Some("/etc/hosts")
    );
    assert_eq!(
        crate::local_file_uri_path("file://evil-remote-host/etc/hosts"),
        None
    );
    assert_eq!(crate::local_file_uri_path("https://example.com/"), None);
    assert_eq!(crate::local_file_uri_path("file://relative"), None);
    assert_eq!(
        crate::local_file_uri_path("file:///tmp/notes.txt#L10").as_deref(),
        Some("/tmp/notes.txt")
    );
    assert_eq!(
        crate::local_file_uri_path("file:///tmp/a%23b?x=1").as_deref(),
        Some("/tmp/a#b")
    );
}

#[test]
fn synthetic_seed_restores_the_pointer_shape() {
    let source = run(b"\x1b]22;pointer\x1b\\");
    let mut replica = run(b"");
    replica.set_seed_input(true);
    Stream::new().feed(&source.synthetic_seed(), &mut replica);
    replica.set_seed_input(false);
    assert_eq!(replica.mouse_shape(), Some("pointer"));
}

#[test]
fn a_title_over_ghosttys_osc_limit_is_ignored() {
    // Ghostty 1.4.0 drops an OSC whose payload passes 2048 bytes.
    let title = |len: usize| {
        let mut input = b"\x1b]2;kept\x07\x1b]2;".to_vec();
        input.extend(std::iter::repeat_n(b'a', len));
        input.push(0x07);
        run(&input).title
    };
    assert_eq!(title(2048), "a".repeat(2048));
    assert_eq!(title(2049), "kept");
}

#[test]
fn a_hyperlink_over_ghosttys_osc_limit_leaves_the_open_link() {
    let mut input =
        b"\x1b]8;;https://example.test/first\x1b\\A\x1b]8;;https://example.test/".to_vec();
    input.extend(std::iter::repeat_n(b'a', 2048));
    input.extend(b"\x1b\\B");
    let t = run(&input);
    assert!(cell(&t, 0, 0).hyperlink.is_some());
    assert_eq!(cell(&t, 1, 0).hyperlink, cell(&t, 0, 0).hyperlink);
}

#[test]
fn oversized_hyperlink_uri_prints_as_plain_text() {
    let mut input = b"\x1b]8;;https://example.test/".to_vec();
    input.extend(std::iter::repeat_n(
        b'a',
        crate::osc::MAX_HYPERLINK_URI_BYTES,
    ));
    input.extend(b"\x1b\\A\x1b]8;;\x1b\\");
    let t = run(&input);
    assert_eq!(cell(&t, 0, 0).hyperlink, None);
    assert!(t.hyperlinks.is_empty());
}

// ── OSC 133 options and `click_events` prompt clicks ─────────────────

#[test]
fn osc133_marks_accept_options() {
    let t = run(
        b"\x1b]133;A;aid=1;click_events=1\x07$ \x1b]133;B;x=y\x07cmd\
          \x1b]133;C;cmdline=ls\x07\x1b]133;D;3;aid=1\x07",
    );
    let kinds: Vec<_> = t.shell_marks.iter().map(|mark| mark.kind).collect();
    assert_eq!(
        kinds,
        [
            ShellIntegrationMarkKind::PromptStart,
            ShellIntegrationMarkKind::InputStart,
            ShellIntegrationMarkKind::CommandStart,
            ShellIntegrationMarkKind::CommandEnd,
        ]
    );
    assert_eq!(t.shell_marks[3].exit_status, Some(3));
}

#[test]
fn osc133_d_with_a_non_numeric_status_still_ends_the_command() {
    let t = run(b"\x1b]133;C\x07\x1b]133;D;err\x07");
    assert_eq!(
        t.shell_marks
            .back()
            .map(|mark| (mark.kind, mark.exit_status)),
        Some((ShellIntegrationMarkKind::CommandEnd, None))
    );
}

/// A two-row prompt (`p1` / `$ `) starting on viewport row 1 after one row
/// of output, with the shell asking for `click_events=<mode>`.
fn prompt_click_terminal(mode: &str) -> Terminal {
    run(format!("out\r\n\x1b]133;A;click_events={mode}\x07p1\r\n$ \x1b]133;B\x07").as_bytes())
}

#[test]
fn prompt_click_reports_absolute_rows_for_click_events_1() {
    let t = prompt_click_terminal("1");
    assert_eq!(
        t.prompt_click_report(Point { x: 4, y: 2 }).as_deref(),
        Some("\x1b[<0;5;3M")
    );
}

#[test]
fn prompt_click_reports_rows_relative_to_the_prompt_for_click_events_2() {
    let t = prompt_click_terminal("2");
    assert_eq!(
        t.prompt_click_report(Point { x: 4, y: 2 }).as_deref(),
        Some("\x1b[<0;5;2M")
    );
    assert_eq!(
        t.prompt_click_report(Point { x: 0, y: 1 }).as_deref(),
        Some("\x1b[<0;1;1M")
    );
    assert_eq!(
        t.prompt_click_report(Point { x: 7, y: 5 }).as_deref(),
        Some("\x1b[<0;8;5M"),
        "clicks below the prompt go to the shell to validate"
    );
}

#[test]
fn prompt_click_ignores_rows_above_the_prompt() {
    // Like Ghostty, the prompt starts at column 0 of its first row.
    let t = run(b"out\r\nab\x1b]133;A;click_events=2\x07$ \x1b]133;B\x07");
    assert_eq!(
        t.prompt_click_report(Point { x: 0, y: 0 }),
        None,
        "earlier row"
    );
    assert_eq!(
        t.prompt_click_report(Point { x: 1, y: 1 }).as_deref(),
        Some("\x1b[<0;2;1M")
    );
}

#[test]
fn prompt_click_measures_from_the_primary_prompt_above_continuations() {
    let t = run(b"\x1b]133;A;click_events=2\x07p1\r\n\x1b]133;A;k=s\x07> \x1b]133;B\x07");
    assert_eq!(
        t.prompt_click_report(Point { x: 1, y: 0 }).as_deref(),
        Some("\x1b[<0;2;1M"),
        "the primary prompt's row stays clickable"
    );
    assert_eq!(
        t.prompt_click_report(Point { x: 3, y: 1 }).as_deref(),
        Some("\x1b[<0;4;2M")
    );
}

#[test]
fn prompt_click_needs_click_events_and_a_prompt_cursor() {
    let plain = run(b"\x1b]133;A\x07$ \x1b]133;B\x07");
    assert_eq!(
        plain.prompt_click_report(Point { x: 3, y: 0 }),
        None,
        "no click_events"
    );
    let off = run(b"\x1b]133;A;click_events=0\x07$ \x1b]133;B\x07");
    assert_eq!(
        off.prompt_click_report(Point { x: 3, y: 0 }),
        None,
        "click_events=0"
    );
    let running = run(b"\x1b]133;A;click_events=1\x07$ \x1b]133;B\x07ls\x1b]133;C\x07\r\n");
    assert_eq!(
        running.prompt_click_report(Point { x: 0, y: 0 }),
        None,
        "command running"
    );
    let alt = run(b"\x1b]133;A;click_events=1\x07$ \x1b]133;B\x07\x1b[?1049h");
    assert_eq!(
        alt.prompt_click_report(Point { x: 3, y: 0 }),
        None,
        "alternate screen"
    );
}

#[test]
fn prompt_click_mode_persists_across_prompts_and_ris_clears_it() {
    let mut t = run(
        b"\x1b]133;A;click_events=2\x07$ \x1b]133;B\x07\x1b]133;C\x07\r\n\
          \x1b]133;D;0\x07\x1b]133;A\x07$ \x1b]133;B\x07",
    );
    assert_eq!(
        t.prompt_click_report(Point { x: 2, y: 1 }).as_deref(),
        Some("\x1b[<0;3;1M"),
        "a prompt without click_events keeps the earlier mode"
    );
    Stream::new().feed(b"\x1bc\x1b]133;A\x07$ \x1b]133;B\x07", &mut t);
    assert_eq!(t.prompt_click_report(Point { x: 2, y: 0 }), None);
}

/// The one-symbol-at-a-time decoder the whole-group path must agree with.
fn decode_base64_per_symbol(input: &[u8], max: usize) -> Option<Vec<u8>> {
    fn push(q: [u8; 4], out: &mut Vec<u8>) -> Option<()> {
        if q[0] == 64 || q[1] == 64 {
            return None;
        }
        out.push((q[0] << 2) | (q[1] >> 4));
        match (q[2], q[3]) {
            (64, 64) => {}
            (64, _) => return None,
            (c, 64) => out.push((q[1] << 4) | (c >> 2)),
            (c, d) => out.extend_from_slice(&[(q[1] << 4) | (c >> 2), (c << 6) | d]),
        }
        Some(())
    }
    let mut out = Vec::new();
    let mut q = [0u8; 4];
    let mut n = 0;
    let mut padded = false;
    for &b in input {
        if b.is_ascii_whitespace() {
            continue;
        }
        let value = match b {
            b'A'..=b'Z' => b - b'A',
            b'a'..=b'z' => b - b'a' + 26,
            b'0'..=b'9' => b - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            b'=' => {
                padded = true;
                64
            }
            _ => return None,
        };
        if padded && value != 64 {
            return None;
        }
        q[n] = value;
        n += 1;
        if n == 4 {
            push(q, &mut out)?;
            if out.len() > max {
                return None;
            }
            n = 0;
        }
    }
    match n {
        0 => {}
        1 => return None,
        _ => {
            q[n..].fill(64);
            push(q, &mut out)?;
            if out.len() > max {
                return None;
            }
        }
    }
    Some(out)
}

#[test]
fn base64_group_decoding_matches_symbol_decoding() {
    let alphabet = b"ABCDwxyz0189+/ABCDwxyz0189+/ABCDwxyz0189+/== \n\r!";
    let mut seed = 0x9e37_79b9_u32;
    let mut next = move || {
        seed ^= seed << 13;
        seed ^= seed >> 17;
        seed ^= seed << 5;
        seed as usize
    };
    let mut decoded = 0;
    for _ in 0..20000 {
        let len = next() % 40;
        let input: Vec<u8> = (0..len)
            .map(|_| {
                // Mostly symbols, so plenty of inputs decode to the end.
                let range = if next() % 8 == 0 { alphabet.len() } else { 42 };
                alphabet[next() % range]
            })
            .collect();
        let max = if next() % 4 == 0 {
            next() % 24
        } else {
            usize::MAX
        };
        let expected = decode_base64_per_symbol(&input, max);
        decoded += usize::from(expected.is_some());
        assert_eq!(
            crate::osc::decode_base64_limited(&input, max),
            expected,
            "{:?} max {max}",
            String::from_utf8_lossy(&input)
        );
    }
    assert!(decoded > 1000, "only {decoded} inputs decoded");
}

// agy 1.5 (`app=antigravity`) ends its reports with BEL and carries the
// dialog text in `msg=`; Codex 0.163+ reports without probing first.
#[test]
fn program_status_accepts_agy_and_codex_forms() {
    // msg=base64("Trust this folder?")
    let mut t = run(
        b"\x1b]7501;state=blocked:kind=permission:app=antigravity:msg=VHJ1c3QgdGhpcyBmb2xkZXI/\x07",
    );
    let report = t.take_pending_agent_status().unwrap().unwrap();
    assert_eq!(report.state, crate::AgentState::Permission);
    assert_eq!(report.detail, "Trust this folder?");

    let mut t = run(b"\x1b]7501;state=blocked:app=codex:kind=question\x1b\\");
    assert_eq!(
        t.take_pending_agent_status().unwrap().unwrap().state,
        crate::AgentState::Input
    );
}

// Auto-approve asks whether the agent says it waits on an answer; the drain
// that feeds the session card must not erase that.
#[test]
fn agent_awaits_answer_follows_the_latest_report() {
    let mut t = run(b"\x1b]7501;state=blocked:app=antigravity:kind=permission\x07");
    let _ = t.take_pending_agent_status();
    assert!(t.agent_awaits_answer());

    let t = run(b"\x1b]777;noa-agent;input;\x1b\\");
    assert!(t.agent_awaits_answer());

    let t = run(
        b"\x1b]7501;state=blocked:app=codex:kind=permission\x1b\\\x1b]7501;state=working:app=codex\x1b\\",
    );
    assert!(!t.agent_awaits_answer());

    let t = run(b"\x1b]7501;state=blocked:app=codex:kind=permission\x1b\\\x1bc");
    assert!(!t.agent_awaits_answer());
}

// Review finding: an agent that dies while blocked never reports again, so
// the flag outlived it and vouched for its leftover dialog. The shell taking
// back the terminal (OSC 133 prompt or command end) ends any wait.
#[test]
fn the_shell_taking_back_the_terminal_ends_an_agent_wait() {
    for mark in [&b"\x1b]133;D;137\x07"[..], b"\x1b]133;A\x07"] {
        let mut input = b"\x1b]7501;state=blocked:app=antigravity:kind=permission\x07".to_vec();
        input.extend_from_slice(mark);
        let t = run(&input);
        assert!(!t.agent_awaits_answer(), "{mark:?}");
    }
}

#[test]
fn osc_dynamic_colors_take_xparsecolor_specs_and_several_parameters() {
    // `#` with 1-4 hex digits per component holds the high bits (`#fff` is
    // f0f0f0), names come from the X11 table, and each further parameter
    // applies to the next dynamic colour (xterm, checked with the parity
    // oracle).
    let mut t = run(b"\x1b]10;#fff;#123456\x1b\\\x1b]10;?;?\x1b\\");
    assert_eq!(
        t.take_pending_writes(),
        b"\x1b]10;rgb:f0f0/f0f0/f0f0\x1b\\\x1b]11;rgb:1212/3434/5656\x1b\\".to_vec()
    );
    let mut t = run(b"\x1b]11;DarkSlateGray\x1b\\\x1b]12;#123456789abc\x1b\\\x1b]11;?;?\x1b\\");
    assert_eq!(
        t.take_pending_writes(),
        b"\x1b]11;rgb:2f2f/4f4f/4f4f\x1b\\\x1b]12;rgb:1212/5656/9a9a\x1b\\".to_vec()
    );
    // Palette entries take the same specs.
    let mut t = run(b"\x1b]4;1;#abc;2;navy\x1b\\\x1b]4;1;?;2;?\x1b\\");
    assert_eq!(
        t.take_pending_writes(),
        b"\x1b]4;1;rgb:a0a0/b0b0/c0c0\x1b\\\x1b]4;2;rgb:0000/0000/8080\x1b\\".to_vec()
    );
    // Malformed specs change nothing.
    let mut t = run(b"\x1b]10;#ffff\x1b\\\x1b]10;nosuchcolor\x1b\\\x1b]10;?\x1b\\");
    let reply = t.take_pending_writes();
    let fresh = run(b"\x1b]10;?\x1b\\").take_pending_writes();
    assert_eq!(reply, fresh);
}

const RESUME_MAC: &str = "9dbb99bfb856749a87563839d7ce9062818d78cf25909db93f309e0cd3b1909b";

fn resume_report(osc: &str) -> Option<crate::ProgramResumeReport> {
    run(format!("\x1b]{osc}\x1b\\").as_bytes())
        .take_pending_program_resumes()
        .pop()
}

// Program Resume Protocol rev 0.6, "Syntax": the specification's Neovim example.
#[test]
fn program_resume_report_parses_the_specification_example() {
    let body = "pid=74877:time=1795543200:argv=bnZpbQ==,LVM=,L2hvbWUvdXNlci8ubG9jYWwvc3RhdGUvbnZpbS9zZXNzaW9ucy84ZjJjMWQudmlt";
    let report = resume_report(&format!("7577;{body}:mac={RESUME_MAC}")).unwrap();
    assert_eq!(report.signed, body);
    assert_eq!(report.mac, RESUME_MAC);
    assert_eq!(report.pid, 74877);
    assert_eq!(report.time, 1_795_543_200);
    assert_eq!(
        report.action,
        crate::ProgramResumeAction::Set {
            argv: vec![
                "nvim".to_string(),
                "-S".to_string(),
                "/home/user/.local/state/nvim/sessions/8f2c1d.vim".to_string(),
            ],
            cwd: None,
        }
    );
}

#[test]
fn program_resume_report_in_the_osc_777_envelope_is_not_a_notification() {
    let mut t = run(format!(
        "\x1b]777;noa-resume;pid=7:time=1:argv=Y2xhdWRl:cwd=L3RtcA==:mac={RESUME_MAC}\x1b\\"
    )
    .as_bytes());
    let report = t.take_pending_program_resumes().pop().unwrap();
    assert_eq!(
        report.action,
        crate::ProgramResumeAction::Set {
            argv: vec!["claude".to_string()],
            cwd: Some("/tmp".to_string()),
        }
    );
    assert!(t.take_pending_notifications().is_empty());
    assert!(t.take_pending_agent_status().is_none());
}

#[test]
fn program_resume_clear_report_parses() {
    let report = resume_report(&format!("7577;pid=74877:time=1:clear=1:mac={RESUME_MAC}")).unwrap();
    assert_eq!(report.action, crate::ProgramResumeAction::Clear);
}

#[test]
fn program_resume_reports_breaking_the_grammar_are_dropped() {
    let mac = RESUME_MAC;
    for (case, body) in [
        ("no mac", "pid=1:time=1:argv=Y2xhdWRl".to_string()),
        (
            "short mac",
            "pid=1:time=1:argv=Y2xhdWRl:mac=abc".to_string(),
        ),
        (
            "uppercase mac",
            format!("pid=1:time=1:argv=Y2xhdWRl:mac={}", mac.to_uppercase()),
        ),
        (
            "argv and clear",
            format!("pid=1:time=1:argv=Y2xhdWRl:clear=1:mac={mac}"),
        ),
        ("neither argv nor clear", format!("pid=1:time=1:mac={mac}")),
        ("no pid", format!("time=1:argv=Y2xhdWRl:mac={mac}")),
        ("pid 0", format!("pid=0:time=1:argv=Y2xhdWRl:mac={mac}")),
        (
            "pid with a leading 0",
            format!("pid=01:time=1:argv=Y2xhdWRl:mac={mac}"),
        ),
        ("no time", format!("pid=1:argv=Y2xhdWRl:mac={mac}")),
        (
            "duplicated key",
            format!("pid=1:pid=2:time=1:argv=Y2xhdWRl:mac={mac}"),
        ),
        (
            "key outside [a-z]",
            format!("pid=1:time=1:Argv=Y2xhdWRl:mac={mac}"),
        ),
        (
            "value outside its set",
            format!("pid=1:time=1:argv=Y2xh;dWRl:mac={mac}"),
        ),
        (
            "needs an unimplemented key",
            format!("pid=1:time=1:argv=Y2xhdWRl:need=env:mac={mac}"),
        ),
        (
            "relative program bin/claude",
            format!("pid=1:time=1:argv=YmluL2NsYXVkZQ==:mac={mac}"),
        ),
        (
            "option as program -x",
            format!("pid=1:time=1:argv=LXg=:mac={mac}"),
        ),
        (
            "relative cwd tmp",
            format!("pid=1:time=1:argv=Y2xhdWRl:cwd=dG1w:mac={mac}"),
        ),
        (
            "control character in an argument",
            format!("pid=1:time=1:argv=Y2xhdWRl,YQo=:mac={mac}"),
        ),
    ] {
        assert!(
            resume_report(&format!("7577;{body}")).is_none(),
            "{case}: {body}"
        );
    }
}

#[test]
fn program_resume_report_ignores_unknown_keys_and_takes_need_it_implements() {
    let report = resume_report(&format!(
        "7577;pid=1:time=1:argv=Y2xhdWRl:future=x:need=cwd,argv:mac={RESUME_MAC}"
    ))
    .unwrap();
    assert_eq!(
        report.signed,
        "pid=1:time=1:argv=Y2xhdWRl:future=x:need=cwd,argv"
    );
}

#[test]
fn program_resume_report_holds_at_most_64_arguments() {
    let args = |n: usize| vec!["Y2xhdWRl"; n].join(",");
    assert!(
        resume_report(&format!(
            "7577;pid=1:time=1:argv={}:mac={RESUME_MAC}",
            args(64)
        ))
        .is_some()
    );
    assert!(
        resume_report(&format!(
            "7577;pid=1:time=1:argv={}:mac={RESUME_MAC}",
            args(65)
        ))
        .is_none()
    );
}

#[test]
fn program_resume_reports_in_one_batch_are_each_kept_in_order() {
    let mut t = run(format!(
        "\x1b]7577;pid=1:time=1:argv=Y2xhdWRl:mac={RESUME_MAC}\x1b\\\x1b]7577;pid=2:time=1:clear=1:mac={RESUME_MAC}\x1b\\"
    )
    .as_bytes());
    let reports = t.take_pending_program_resumes();
    assert_eq!(
        reports.iter().map(|report| report.pid).collect::<Vec<_>>(),
        [1, 2]
    );
    assert!(t.take_pending_program_resumes().is_empty());
}

#[test]
fn a_program_resume_report_over_2_kib_reaches_the_parser() {
    let argument = "YWFhYWFhYWFhYWFhYWFhYWFhYWFhYWFhYWFhYWFhYWFhYWFhYWFhYWFhYWFhYWFh";
    let argv = std::iter::once("Y2xhdWRl")
        .chain(std::iter::repeat_n(argument, 39))
        .collect::<Vec<_>>()
        .join(",");
    let osc = format!("7577;pid=1:time=1:argv={argv}:mac={RESUME_MAC}");
    assert!(osc.len() > 2048, "{}", osc.len());
    let report = resume_report(&osc).expect("the report is parsed");
    assert!(
        matches!(report.action, crate::ProgramResumeAction::Set { ref argv, .. } if argv.len() == 40)
    );
}

#[test]
fn program_resume_numbers_are_plain_decimal_digits() {
    let mac = RESUME_MAC;
    for body in [
        format!("pid=+5:time=1:argv=Y2xhdWRl:mac={mac}"),
        format!("pid=+05:time=1:argv=Y2xhdWRl:mac={mac}"),
        format!("pid=5:time=+1795543200:argv=Y2xhdWRl:mac={mac}"),
    ] {
        assert!(resume_report(&format!("7577;{body}")).is_none(), "{body}");
    }
}

#[test]
fn a_program_resume_clear_with_a_relative_cwd_is_dropped() {
    assert!(
        resume_report(&format!(
            "7577;pid=1:time=1:clear=1:cwd=dG1w:mac={RESUME_MAC}"
        ))
        .is_none()
    );
}
