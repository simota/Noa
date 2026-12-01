use super::*;
use noa_grid::{
    KITTY_DISAMBIGUATE, KITTY_REPORT_ALL_KEYS, KITTY_REPORT_ALTERNATE_KEYS,
    KITTY_REPORT_ASSOCIATED_TEXT, KITTY_REPORT_EVENT_TYPES,
};
use winit::event::Ime;
use winit::keyboard::{Key, KeyCode, ModifiersState, NamedKey, PhysicalKey};

/// Bolt perf harness (text-input hot path): per-keystroke encoding cost for
/// the legacy and Kitty-protocol paths. `#[ignore]`d so `cargo test` stays
/// fast; run explicitly with:
/// `cargo test -p noa-app --offline input::tests::bench_encode_key_with_modes -- --ignored --nocapture`
#[test]
#[ignore]
fn bench_encode_key_with_modes() {
    const ITERS: u32 = 200_000;

    let printable = Key::Character("a".into());
    let ctrl_c = Key::Character("c".into());
    let arrow = Key::Named(NamedKey::ArrowRight);

    let cases: &[(&str, &Key, Option<&str>, ModifiersState, u8)] = &[
        (
            "legacy printable 'a'",
            &printable,
            Some("a"),
            ModifiersState::empty(),
            0,
        ),
        (
            "legacy ctrl+c",
            &ctrl_c,
            Some("c"),
            ModifiersState::CONTROL,
            0,
        ),
        (
            "legacy arrow-right",
            &arrow,
            None,
            ModifiersState::empty(),
            0,
        ),
        (
            "kitty printable 'a'",
            &printable,
            Some("a"),
            ModifiersState::empty(),
            KITTY_DISAMBIGUATE,
        ),
        (
            "kitty arrow-right",
            &arrow,
            None,
            ModifiersState::empty(),
            KITTY_DISAMBIGUATE,
        ),
    ];

    for (label, key, text, mods, kitty_flags) in cases.iter().copied() {
        let start = std::time::Instant::now();
        for _ in 0..ITERS {
            let _ = std::hint::black_box(encode_key_with_modes(
                key,
                Some(key),
                Some(PhysicalKey::Code(KeyCode::KeyA)),
                text,
                mods,
                true,
                false,
                false,
                kitty_flags,
                false,
                false,
                true,
                false,
            ));
        }
        let elapsed = start.elapsed();
        eprintln!(
            "bench_encode_key_with_modes[{label}]: {:.1} ns/op ({ITERS} iters, {elapsed:?} total)",
            elapsed.as_nanos() as f64 / f64::from(ITERS)
        );
    }
}

#[test]
fn paste_protection_flags_unbracketed_control_characters() {
    // Newline outside bracketed paste can submit a command → unsafe.
    assert!(paste_is_unsafe("git push\n", false));
    assert!(paste_is_unsafe("a\rb", false));
    // Bracketed paste frames the data itself → safe even with newlines.
    assert!(!paste_is_unsafe("git push\n", true));
    // Single-line paste has nothing to auto-submit.
    assert!(!paste_is_unsafe("just some words", false));
    assert!(!paste_is_unsafe("", false));
    assert!(!paste_is_unsafe("a\tb", false));
    for control in ["ls\x0f", "x\x18\x05", "\x1b[201~", "rm\x7f", "a\u{9b}b"] {
        assert!(
            paste_is_unsafe(control, false),
            "{control:?} must be confirmed"
        );
        assert!(!paste_is_unsafe(control, true));
    }
}

#[test]
fn printable_uses_text() {
    let key = Key::Character("a".into());
    assert_eq!(
        encode_key(&key, Some("a"), ModifiersState::empty(), false),
        Some(b"a".to_vec())
    );
}

#[test]
fn alt_printable_uses_escape_prefix() {
    let key = Key::Character("a".into());
    assert_eq!(
        encode_key(&key, Some("a"), ModifiersState::ALT, false),
        Some(b"\x1ba".to_vec())
    );
}

#[test]
fn ctrl_alt_letter_sends_esc_prefixed_c0_byte() {
    // Ctrl wins the byte (ETX, not text), and Alt-as-modifier still adds
    // the ESC prefix (xterm metaSendsEscape / Ghostty legacy encoding).
    let key = Key::Character("c".into());
    assert_eq!(
        encode_key(
            &key,
            Some("c"),
            ModifiersState::CONTROL | ModifiersState::ALT,
            false
        ),
        Some(vec![0x1b, 0x03])
    );
}

#[test]
fn named_text_key_falls_back_to_text() {
    let key = Key::Named(NamedKey::Space);
    assert_eq!(
        encode_key(&key, Some(" "), ModifiersState::empty(), false),
        Some(b" ".to_vec())
    );
}

#[test]
fn committed_ime_text_is_utf8() {
    assert_eq!(encode_text("日本語"), Some("日本語".as_bytes().to_vec()));
    assert_eq!(encode_text(""), None);
}

#[test]
fn ime_commit_emits_text_without_leaking_preedit() {
    let mut state = ImeState::default();

    assert_eq!(state.handle_event(&Ime::Enabled), None);
    assert!(!state.preedit_active());
    assert_eq!(
        state.handle_event(&Ime::Preedit("nihongo".into(), None)),
        None
    );
    assert!(state.preedit_active());
    assert_eq!(
        state.handle_event(&Ime::Commit("日本語".into())),
        Some("日本語".as_bytes().to_vec())
    );
    assert!(!state.preedit_active());
    assert_eq!(state.preedit_text(), "");
}

#[test]
fn ime_commit_preedit_clears_composition_without_encoding_it() {
    // Mirrors the focus-loss path (`WindowEvent::Focused(false)`): unlike
    // `Ime::Commit`, there is no committed text to encode — only the
    // half-typed composition is discarded so it doesn't keep swallowing
    // keys via `keyboard_preedit_should_swallow_key` once focus returns.
    let mut state = ImeState::default();

    state.handle_event(&Ime::Preedit("にほん".into(), Some((0, 9))));
    assert!(state.preedit_active());

    state.commit_preedit();

    assert!(!state.preedit_active());
    assert_eq!(state.preedit_text(), "");
    assert_eq!(state.preedit_cursor(), None);
}

#[test]
fn ime_preedit_retains_text_and_cursor_range() {
    let mut state = ImeState::default();

    assert_eq!(
        state.handle_event(&Ime::Preedit("にほ".into(), Some((3, 6)))),
        None
    );
    assert!(state.preedit_active());
    assert_eq!(state.preedit_text(), "にほ");
    assert_eq!(state.preedit_cursor(), Some((3, 6)));

    // A later Preedit replaces the retained text and range wholesale.
    assert_eq!(
        state.handle_event(&Ime::Preedit("にほん".into(), None)),
        None
    );
    assert_eq!(state.preedit_text(), "にほん");
    assert_eq!(state.preedit_cursor(), None);
}

#[test]
fn ime_commit_clears_retained_preedit_text() {
    let mut state = ImeState::default();

    state.handle_event(&Ime::Preedit("にほん".into(), Some((0, 9))));
    assert_eq!(
        state.handle_event(&Ime::Commit("日本".into())),
        Some("日本".as_bytes().to_vec())
    );
    assert_eq!(state.preedit_text(), "");
    assert_eq!(state.preedit_cursor(), None);
}

#[test]
fn ime_commit_suppresses_matching_keyboard_text_echo_once() {
    let mut state = ImeState::default();

    assert_eq!(
        state.handle_event(&Ime::Commit("無".into())),
        Some("無".as_bytes().to_vec())
    );
    assert!(state.consume_commit_echo(Some("無")));
    assert!(!state.consume_commit_echo(Some("無")));
}

#[test]
fn ime_commit_echo_survives_empty_preedit_clear() {
    // macOS emits `Commit` → `Preedit("")` (marked-text clear) → the
    // commit's `KeyboardInput.text` echo; the guard must outlive the
    // empty preedit or the committed text is sent twice.
    let mut state = ImeState::default();

    assert_eq!(
        state.handle_event(&Ime::Commit("出".into())),
        Some("出".as_bytes().to_vec())
    );
    assert_eq!(state.handle_event(&Ime::Preedit(String::new(), None)), None);
    assert!(state.consume_commit_echo(Some("出")));
}

#[test]
fn ime_new_composition_drops_stale_commit_echo_guard() {
    let mut state = ImeState::default();

    state.handle_event(&Ime::Commit("出".into()));
    state.handle_event(&Ime::Preedit("に".into(), Some((0, 3))));
    assert!(!state.consume_commit_echo(Some("出")));
}

#[test]
fn ime_commit_echo_mismatch_does_not_suppress_text() {
    let mut state = ImeState::default();

    state.handle_event(&Ime::Commit("無".into()));
    assert!(!state.consume_commit_echo(Some("効")));
    assert!(!state.consume_commit_echo(Some("無")));
}

#[test]
fn ime_disabled_clears_preedit_state() {
    let mut state = ImeState::default();

    assert_eq!(
        state.handle_event(&Ime::Preedit("a".into(), Some((0, 1)))),
        None
    );
    assert!(state.preedit_active());
    assert_eq!(state.preedit_cursor(), Some((0, 1)));
    assert_eq!(state.handle_event(&Ime::Disabled), None);
    assert!(!state.preedit_active());
    assert_eq!(state.preedit_text(), "");
    assert_eq!(state.preedit_cursor(), None);
}

#[test]
fn enter_is_cr() {
    let key = Key::Named(NamedKey::Enter);
    assert_eq!(
        encode_key(&key, Some("\r"), ModifiersState::empty(), false),
        Some(vec![0x0d])
    );
}

#[test]
fn shift_enter_is_esc_cr() {
    let key = Key::Named(NamedKey::Enter);
    assert_eq!(
        encode_key(&key, Some("\r"), ModifiersState::SHIFT, false),
        Some(b"\x1b\r".to_vec())
    );
    // Shift with anything else follows Ghostty's table.
    assert_eq!(
        encode_key(
            &key,
            Some("\r"),
            ModifiersState::SHIFT | ModifiersState::CONTROL,
            false
        ),
        Some(b"\x1b[27;6;13~".to_vec())
    );
    assert_eq!(
        encode_key(
            &key,
            Some("\r"),
            ModifiersState::SHIFT | ModifiersState::ALT,
            true
        ),
        Some(b"\x1b[27;4;13~".to_vec())
    );
}

#[test]
fn backspace_is_del() {
    let key = Key::Named(NamedKey::Backspace);
    assert_eq!(
        encode_key(&key, None, ModifiersState::empty(), false),
        Some(vec![0x7f])
    );
}

/// Encode a Backspace press with DECBKM (mode 67) set or reset.
fn backspace_with_decbkm(mods: ModifiersState, kitty_flags: u8, decbkm: bool) -> Option<Vec<u8>> {
    encode_key_with_modes(
        &Key::Named(NamedKey::Backspace),
        None,
        None,
        None,
        mods,
        true,
        false,
        false,
        kitty_flags,
        false,
        decbkm,
        true,
        false,
    )
}

#[test]
fn decbkm_swaps_bare_and_ctrl_backspace() {
    let none = ModifiersState::empty();
    let ctrl = ModifiersState::CONTROL;
    assert_eq!(backspace_with_decbkm(none, 0, false), Some(vec![0x7f]));
    assert_eq!(backspace_with_decbkm(none, 0, true), Some(vec![0x08]));
    assert_eq!(backspace_with_decbkm(ctrl, 0, false), Some(vec![0x08]));
    assert_eq!(backspace_with_decbkm(ctrl, 0, true), Some(vec![0x7f]));
}

#[test]
fn decbkm_leaves_other_backspace_combinations_alone() {
    // Ghostty's DECBKM sequences exist only for bare and Ctrl-only Backspace.
    for (mods, expected) in [
        (ModifiersState::ALT, vec![0x1b, 0x7f]),
        (
            ModifiersState::ALT | ModifiersState::CONTROL,
            vec![0x1b, 0x08],
        ),
        (ModifiersState::SHIFT, vec![0x7f]),
        (ModifiersState::CONTROL | ModifiersState::SHIFT, vec![0x08]),
    ] {
        assert_eq!(
            backspace_with_decbkm(mods, 0, true),
            Some(expected),
            "{mods:?}"
        );
    }
}

#[test]
fn decbkm_does_not_change_kitty_backspace() {
    let flags = KITTY_DISAMBIGUATE | KITTY_REPORT_ALL_KEYS;
    assert_eq!(
        backspace_with_decbkm(ModifiersState::empty(), flags, true),
        backspace_with_decbkm(ModifiersState::empty(), flags, false)
    );
    assert_eq!(
        backspace_with_decbkm(ModifiersState::empty(), KITTY_DISAMBIGUATE, true),
        Some(vec![0x7f])
    );
}

#[test]
fn tab_and_escape() {
    assert_eq!(
        encode_key(
            &Key::Named(NamedKey::Tab),
            None,
            ModifiersState::empty(),
            false
        ),
        Some(vec![b'\t'])
    );
    assert_eq!(
        encode_key(
            &Key::Named(NamedKey::Escape),
            None,
            ModifiersState::empty(),
            false
        ),
        Some(vec![0x1b])
    );
}

#[test]
fn shift_tab_is_backtab() {
    assert_eq!(
        encode_key(
            &Key::Named(NamedKey::Tab),
            None,
            ModifiersState::SHIFT,
            false
        ),
        Some(b"\x1b[Z".to_vec())
    );
}

#[test]
fn ctrl_space_is_nul() {
    // winit may report Space as a named key or a character key.
    assert_eq!(
        encode_key(
            &Key::Named(NamedKey::Space),
            Some(" "),
            ModifiersState::CONTROL,
            false
        ),
        Some(vec![0x00])
    );
    assert_eq!(
        encode_key(
            &Key::Character(" ".into()),
            Some(" "),
            ModifiersState::CONTROL,
            false
        ),
        Some(vec![0x00])
    );
}

#[test]
fn ctrl_symbols_and_digits_send_c0_bytes() {
    // Classic xterm mappings: Ctrl+[ = ESC, Ctrl+\ = FS, … Ctrl+2..8
    // mirror the symbol column.
    let cases: [(&str, u8); 13] = [
        ("@", 0x00),
        ("2", 0x00),
        ("[", 0x1b),
        ("3", 0x1b),
        ("\\", 0x1c),
        ("4", 0x1c),
        ("]", 0x1d),
        ("5", 0x1d),
        ("^", 0x1e),
        ("6", 0x1e),
        ("_", 0x1f),
        ("/", 0x1f),
        ("?", 0x7f),
    ];
    for (s, byte) in cases {
        assert_eq!(
            encode_key(
                &Key::Character(s.into()),
                Some(s),
                ModifiersState::CONTROL,
                false
            ),
            Some(vec![byte]),
            "ctrl+{s}"
        );
    }
}

#[test]
fn modified_backspace_and_enter() {
    // Alt+Backspace = ESC DEL (readline word delete), Ctrl+Backspace = BS.
    assert_eq!(
        encode_key(
            &Key::Named(NamedKey::Backspace),
            None,
            ModifiersState::ALT,
            false
        ),
        Some(vec![0x1b, 0x7f])
    );
    assert_eq!(
        encode_key(
            &Key::Named(NamedKey::Backspace),
            None,
            ModifiersState::CONTROL,
            false
        ),
        Some(vec![0x08])
    );
    assert_eq!(
        encode_key(
            &Key::Named(NamedKey::Enter),
            Some("\r"),
            ModifiersState::ALT,
            false
        ),
        Some(vec![0x1b, 0x0d])
    );
}

#[test]
fn composed_option_text_passes_through_without_esc() {
    // macOS Option composed a character (macos-option-as-alt off): the
    // caller passes alt_sends_esc = false and the composed text must not
    // gain an ESC prefix.
    assert_eq!(
        encode_key_with_modes(
            &Key::Character("å".into()),
            Some(&Key::Character("a".into())),
            None,
            Some("å"),
            ModifiersState::ALT,
            false,
            false,
            false,
            0,
            false,
            false,
            true,
            false,
        ),
        Some("å".as_bytes().to_vec())
    );
}

#[test]
fn ctrl_c_is_0x03() {
    let key = Key::Character("c".into());
    assert_eq!(
        encode_key(&key, Some("c"), ModifiersState::CONTROL, false),
        Some(vec![0x03])
    );
}

#[test]
fn ctrl_d_is_0x04() {
    let key = Key::Character("d".into());
    assert_eq!(
        encode_key(&key, Some("d"), ModifiersState::CONTROL, false),
        Some(vec![0x04])
    );
}

#[test]
fn arrow_up_csi_by_default() {
    let key = Key::Named(NamedKey::ArrowUp);
    assert_eq!(
        encode_key(&key, None, ModifiersState::empty(), false),
        Some(vec![0x1b, b'[', b'A'])
    );
}

#[test]
fn arrow_up_ss3_when_app_cursor_keys() {
    let key = Key::Named(NamedKey::ArrowUp);
    assert_eq!(
        encode_key(&key, None, ModifiersState::empty(), true),
        Some(vec![0x1b, b'O', b'A'])
    );
}

#[test]
fn application_keypad_uses_ss3_for_numpad_digits_and_enter() {
    assert_eq!(
        encode_key_with_modes(
            &Key::Character("1".into()),
            None,
            Some(PhysicalKey::Code(KeyCode::Numpad1)),
            Some("1"),
            ModifiersState::empty(),
            true,
            false,
            true,
            0,
            false,
            false,
            true,
            false,
        ),
        Some(b"\x1bOq".to_vec())
    );
    assert_eq!(
        encode_key_with_modes(
            &Key::Named(NamedKey::Enter),
            None,
            Some(PhysicalKey::Code(KeyCode::NumpadEnter)),
            Some("\r"),
            ModifiersState::empty(),
            true,
            false,
            true,
            0,
            false,
            false,
            true,
            false,
        ),
        Some(b"\x1bOM".to_vec())
    );
}

#[test]
fn numeric_keypad_uses_text_or_standard_enter() {
    assert_eq!(
        encode_key_with_modes(
            &Key::Character("1".into()),
            None,
            Some(PhysicalKey::Code(KeyCode::Numpad1)),
            Some("1"),
            ModifiersState::empty(),
            true,
            false,
            false,
            0,
            false,
            false,
            true,
            false,
        ),
        Some(b"1".to_vec())
    );
    assert_eq!(
        encode_key_with_modes(
            &Key::Named(NamedKey::Enter),
            None,
            Some(PhysicalKey::Code(KeyCode::NumpadEnter)),
            Some("\r"),
            ModifiersState::empty(),
            true,
            false,
            false,
            0,
            false,
            false,
            true,
            false,
        ),
        Some(vec![0x0d])
    );
}

#[test]
fn unmodified_special_keys_use_standard_sequences() {
    let cases = [
        (NamedKey::ArrowUp, b"\x1b[A".as_slice()),
        (NamedKey::ArrowDown, b"\x1b[B"),
        (NamedKey::ArrowRight, b"\x1b[C"),
        (NamedKey::ArrowLeft, b"\x1b[D"),
        (NamedKey::Home, b"\x1b[H"),
        (NamedKey::End, b"\x1b[F"),
        (NamedKey::Insert, b"\x1b[2~"),
        (NamedKey::Delete, b"\x1b[3~"),
        (NamedKey::PageUp, b"\x1b[5~"),
        (NamedKey::PageDown, b"\x1b[6~"),
        (NamedKey::F1, b"\x1bOP"),
        (NamedKey::F2, b"\x1bOQ"),
        (NamedKey::F3, b"\x1bOR"),
        (NamedKey::F4, b"\x1bOS"),
        (NamedKey::F5, b"\x1b[15~"),
        (NamedKey::F6, b"\x1b[17~"),
        (NamedKey::F7, b"\x1b[18~"),
        (NamedKey::F8, b"\x1b[19~"),
        (NamedKey::F9, b"\x1b[20~"),
        (NamedKey::F10, b"\x1b[21~"),
        (NamedKey::F11, b"\x1b[23~"),
        (NamedKey::F12, b"\x1b[24~"),
    ];

    for (named, expected) in cases {
        assert_eq!(
            encode_key(&Key::Named(named), None, ModifiersState::empty(), false),
            Some(expected.to_vec()),
            "{named:?}"
        );
    }
}

#[test]
fn modified_final_special_keys_use_xterm_modify_key_sequences() {
    let mods = ModifiersState::SHIFT | ModifiersState::ALT | ModifiersState::CONTROL;
    let cases = [
        (NamedKey::ArrowUp, b"\x1b[1;8A".as_slice()),
        (NamedKey::ArrowDown, b"\x1b[1;8B"),
        (NamedKey::ArrowRight, b"\x1b[1;8C"),
        (NamedKey::ArrowLeft, b"\x1b[1;8D"),
        (NamedKey::Home, b"\x1b[1;8H"),
        (NamedKey::End, b"\x1b[1;8F"),
        (NamedKey::F1, b"\x1b[1;8P"),
        (NamedKey::F2, b"\x1b[1;8Q"),
        (NamedKey::F3, b"\x1b[1;8R"),
        (NamedKey::F4, b"\x1b[1;8S"),
    ];

    for (named, expected) in cases {
        assert_eq!(
            encode_key(&Key::Named(named), None, mods, false),
            Some(expected.to_vec()),
            "{named:?}"
        );
    }
}

#[test]
fn modified_tilde_special_keys_use_xterm_modify_key_sequences() {
    let cases = [
        (
            NamedKey::Insert,
            ModifiersState::SHIFT,
            b"\x1b[2;2~".as_slice(),
        ),
        (NamedKey::Delete, ModifiersState::ALT, b"\x1b[3;3~"),
        (NamedKey::PageUp, ModifiersState::CONTROL, b"\x1b[5;5~"),
        (
            NamedKey::PageDown,
            ModifiersState::SHIFT | ModifiersState::CONTROL,
            b"\x1b[6;6~",
        ),
        (
            NamedKey::F5,
            ModifiersState::SHIFT | ModifiersState::ALT | ModifiersState::CONTROL,
            b"\x1b[15;8~",
        ),
        (NamedKey::F6, ModifiersState::SHIFT, b"\x1b[17;2~"),
        (NamedKey::F7, ModifiersState::ALT, b"\x1b[18;3~"),
        (NamedKey::F8, ModifiersState::CONTROL, b"\x1b[19;5~"),
        (NamedKey::F9, ModifiersState::SHIFT, b"\x1b[20;2~"),
        (NamedKey::F10, ModifiersState::ALT, b"\x1b[21;3~"),
        (NamedKey::F11, ModifiersState::CONTROL, b"\x1b[23;5~"),
        (
            NamedKey::F12,
            ModifiersState::SHIFT | ModifiersState::ALT,
            b"\x1b[24;4~",
        ),
    ];

    for (named, mods, expected) in cases {
        assert_eq!(
            encode_key(&Key::Named(named), None, mods, false),
            Some(expected.to_vec()),
            "{named:?}"
        );
    }
}

#[cfg(target_os = "macos")]
#[test]
fn alt_left_right_send_readline_word_motion_escapes() {
    // Ghostty macOS default keybinds: alt+left = esc:b, alt+right = esc:f.
    assert_eq!(
        encode_key(
            &Key::Named(NamedKey::ArrowLeft),
            None,
            ModifiersState::ALT,
            false
        ),
        Some(b"\x1bb".to_vec())
    );
    assert_eq!(
        encode_key(
            &Key::Named(NamedKey::ArrowRight),
            None,
            ModifiersState::ALT,
            false
        ),
        Some(b"\x1bf".to_vec())
    );
    // The keybind wins even in DECCKM application-cursor mode.
    assert_eq!(
        encode_key(
            &Key::Named(NamedKey::ArrowLeft),
            None,
            ModifiersState::ALT,
            true
        ),
        Some(b"\x1bb".to_vec())
    );
}

#[cfg(target_os = "macos")]
#[test]
fn alt_with_extra_modifiers_keeps_modified_arrow_encoding() {
    assert_eq!(
        encode_key(
            &Key::Named(NamedKey::ArrowLeft),
            None,
            ModifiersState::ALT | ModifiersState::SHIFT,
            false
        ),
        Some(b"\x1b[1;4D".to_vec())
    );
    // Alt+up/down have no word-motion binding and stay modified arrows.
    assert_eq!(
        encode_key(
            &Key::Named(NamedKey::ArrowUp),
            None,
            ModifiersState::ALT,
            false
        ),
        Some(b"\x1b[1;3A".to_vec())
    );
}

#[test]
fn home_and_end_follow_application_cursor_mode() {
    for (named, app, normal) in [
        (NamedKey::Home, b"\x1bOH".as_slice(), b"\x1b[H".as_slice()),
        (NamedKey::End, b"\x1bOF", b"\x1b[F"),
    ] {
        let key = Key::Named(named);
        assert_eq!(
            encode_key(&key, None, ModifiersState::empty(), true),
            Some(app.to_vec()),
            "{named:?} under DECCKM"
        );
        assert_eq!(
            encode_key(&key, None, ModifiersState::empty(), false),
            Some(normal.to_vec()),
            "{named:?} normal"
        );
        // A modifier still forces the CSI 1;m form.
        assert_eq!(
            encode_key(&key, None, ModifiersState::SHIFT, true),
            Some(
                format!(
                    "\x1b[1;2{}",
                    if named == NamedKey::Home { 'H' } else { 'F' }
                )
                .into_bytes()
            )
        );
    }
}

#[test]
fn modified_arrow_uses_csi_even_in_app_cursor_mode() {
    let key = Key::Named(NamedKey::ArrowUp);
    assert_eq!(
        encode_key(&key, None, ModifiersState::SHIFT, true),
        Some(b"\x1b[1;2A".to_vec())
    );
}

#[test]
fn paste_is_plain_without_bracketed_paste() {
    // Unbracketed, newlines become CR (Enter), as in xterm and Ghostty.
    assert_eq!(
        encode_paste("echo hi\n", false),
        Some(b"echo hi\r".to_vec())
    );
    assert_eq!(
        encode_paste("a\nb\r\nc", false),
        Some(b"a\rb\r\rc".to_vec())
    );
}

#[test]
fn paste_is_wrapped_when_bracketed_paste_is_enabled() {
    assert_eq!(
        encode_paste("echo hi\n", true),
        Some(b"\x1b[200~echo hi\n\x1b[201~".to_vec())
    );
}

#[test]
fn empty_paste_emits_no_bytes() {
    assert_eq!(encode_paste("", false), None);
    assert_eq!(encode_paste("", true), None);
}

#[test]
fn paste_strips_nested_bracket_markers_from_payload() {
    assert_eq!(
        encode_paste("a\x1b[201~b\x1b[200~c", true),
        Some(b"\x1b[200~abc\x1b[201~".to_vec())
    );
    assert_eq!(
        encode_paste("a\x1b[201~b\x1b[200~c", false),
        Some(b"abc".to_vec())
    );
}

#[test]
fn paste_strips_bracket_markers_reassembled_by_removal() {
    for marker in ["\x1b[200~", "\x1b[201~"] {
        for nested in ["\x1b[200~", "\x1b[201~"] {
            for split in 1..marker.len() {
                let text = format!(
                    "日本{}{}{}echo harmless\n",
                    &marker[..split],
                    nested,
                    &marker[split..]
                );
                // Unbracketed, the newline is sent as Enter (CR).
                assert_eq!(
                    encode_paste(&text, false),
                    Some("日本echo harmless\r".as_bytes().to_vec()),
                    "{text:?}"
                );
                assert_eq!(
                    encode_paste(&text, true),
                    Some("\x1b[200~日本echo harmless\n\x1b[201~".as_bytes().to_vec()),
                    "{text:?}"
                );
            }
        }
    }
}

#[test]
fn paste_strips_deeply_nested_bracket_markers() {
    let text = format!("{}{}", "\x1b[20".repeat(4096), "1~".repeat(4096));
    assert!(encode_paste(&text, true).is_none());
    assert!(encode_paste(&text, false).is_none());
}

#[test]
fn paste_with_only_bracket_markers_emits_no_bytes() {
    assert_eq!(encode_paste("\x1b[200~\x1b[201~", true), None);
}

// applescript AC-8: `input text` bytes match the clipboard-paste encoding —
// raw on the primary screen, ESC[200~/201~-wrapped under DECSET 2004.
#[test]
fn applescript_input_matches_paste_encoding() {
    // Like a paste, unbracketed text sends its newline as Enter (CR).
    assert_eq!(
        applescript_input_bytes("echo hi\n", false),
        Some(b"echo hi\r".to_vec())
    );
    assert_eq!(
        applescript_input_bytes("echo hi\n", true),
        Some(b"\x1b[200~echo hi\n\x1b[201~".to_vec())
    );
    assert_eq!(applescript_input_bytes("", false), None);
}

// applescript Amendment 1.5: an oversized `input text` payload is truncated to
// the cap on a UTF-8 boundary before encoding, never split mid-codepoint.
#[test]
fn applescript_input_caps_oversized_payload_on_char_boundary() {
    let cap = super::paste::APPLESCRIPT_INPUT_TEXT_CAP;
    // Multi-byte trailing chars: the cut must land on a boundary, so the
    // encoded length is at most the cap and always valid UTF-8.
    let text = "a".repeat(cap - 1) + "あ"; // 'あ' is 3 bytes, straddling the cap
    let bytes = applescript_input_bytes(&text, false).expect("non-empty");
    assert!(bytes.len() <= cap);
    assert!(std::str::from_utf8(&bytes).is_ok());
    // The final 'あ' is dropped whole (its bytes cross the cap), leaving only
    // the ASCII run.
    assert_eq!(bytes.len(), cap - 1);
}

// A payload cut to the cap must still fit the pty writer's whole-queue
// budget *with* the bracketed-paste frame, or the writer rejects it outright.
#[test]
fn applescript_input_bracketed_frame_fits_within_pty_budget() {
    let cap = super::paste::APPLESCRIPT_INPUT_TEXT_CAP;
    let text = "a".repeat(cap + 100);
    let bytes = applescript_input_bytes(&text, true).expect("non-empty");
    assert_eq!(bytes.len(), noa_pty::WRITE_BYTE_CAP);
    assert!(bytes.starts_with(b"\x1b[200~") && bytes.ends_with(b"\x1b[201~"));
    assert!(
        noa_pty::PtyWriteBudget::default().reserve(&bytes).is_ok(),
        "framed paste at the cap must be reservable on an empty queue"
    );
    let raw = applescript_input_bytes(&text, false).expect("non-empty");
    assert_eq!(raw.len(), noa_pty::WRITE_BYTE_CAP);
}

// noa-server sendText paste:false: bytes pass through untouched, unlike the
// paste path which strips embedded bracket markers and can wrap in ESC[200~.
#[test]
fn raw_input_bytes_writes_text_unwrapped() {
    use super::paste::raw_input_bytes;
    assert_eq!(raw_input_bytes("\r"), Some(b"\r".to_vec()));
    assert_eq!(raw_input_bytes("echo hi\n"), Some(b"echo hi\n".to_vec()));
    // Unlike encode_paste, embedded bracket markers are left alone — this is
    // keyboard-like input, not a paste, so nothing sanitizes them.
    assert_eq!(
        raw_input_bytes("a\x1b[201~b"),
        Some(b"a\x1b[201~b".to_vec())
    );
    assert_eq!(raw_input_bytes(""), None);
}

#[test]
fn raw_input_bytes_caps_oversized_payload_on_char_boundary() {
    use super::paste::raw_input_bytes;
    let cap = super::paste::APPLESCRIPT_INPUT_TEXT_CAP;
    let text = "a".repeat(cap - 1) + "あ";
    let bytes = raw_input_bytes(&text).expect("non-empty");
    assert!(bytes.len() <= cap);
    assert!(std::str::from_utf8(&bytes).is_ok());
    assert_eq!(bytes.len(), cap - 1);
}

// ── Kitty keyboard protocol encoding ───────────────────────────────

/// Encode a press with the given Kitty flags (no physical key, not repeat).
fn kitty_press(
    logical: &Key,
    text: Option<&str>,
    mods: ModifiersState,
    flags: u8,
) -> Option<Vec<u8>> {
    encode_key_with_modes(
        logical, None, None, text, mods, true, false, false, flags, false, false, true, false,
    )
}

#[test]
fn kitty_disambiguate_escape_key() {
    // Escape always uses the CSI-u form once any flag is set.
    assert_eq!(
        kitty_press(
            &Key::Named(NamedKey::Escape),
            None,
            ModifiersState::empty(),
            1
        ),
        Some(b"\x1b[27u".to_vec())
    );
}

#[test]
fn kitty_disambiguate_ctrl_c_is_csi_u() {
    // Ctrl+C legacy-collides with 0x03; disambiguate sends CSI 99 ; 5 u.
    assert_eq!(
        kitty_press(
            &Key::Character("c".into()),
            Some("c"),
            ModifiersState::CONTROL,
            1
        ),
        Some(b"\x1b[99;5u".to_vec())
    );
}

#[test]
fn kitty_disambiguate_plain_char_stays_text() {
    // A bare or shift-only printable is still sent as legacy text.
    assert_eq!(
        kitty_press(
            &Key::Character("a".into()),
            Some("a"),
            ModifiersState::empty(),
            1
        ),
        Some(b"a".to_vec())
    );
    assert_eq!(
        kitty_press(
            &Key::Character("A".into()),
            Some("A"),
            ModifiersState::SHIFT,
            1
        ),
        Some(b"A".to_vec())
    );
}

#[test]
fn kitty_disambiguate_named_space_stays_text() {
    // winit can report Space as a named key rather than a character key.
    // A bare printable still takes the legacy text path when report-all is
    // disabled.
    assert_eq!(
        kitty_press(
            &Key::Named(NamedKey::Space),
            Some(" "),
            ModifiersState::empty(),
            KITTY_DISAMBIGUATE
        ),
        Some(b" ".to_vec())
    );
}

#[test]
fn kitty_disambiguate_modified_named_space_is_csi_u() {
    // Ctrl+Space has no printable legacy byte that preserves the modifier,
    // so Kitty disambiguation reports it as CSI 32;5u.
    assert_eq!(
        kitty_press(
            &Key::Named(NamedKey::Space),
            Some(" "),
            ModifiersState::CONTROL,
            KITTY_DISAMBIGUATE
        ),
        Some(b"\x1b[32;5u".to_vec())
    );
}

#[test]
fn kitty_disambiguate_modified_arrow() {
    // Ctrl+Shift+Up: modifier value = 1 + shift(1) + ctrl(4) = 6.
    assert_eq!(
        kitty_press(
            &Key::Named(NamedKey::ArrowUp),
            None,
            ModifiersState::SHIFT | ModifiersState::CONTROL,
            1,
        ),
        Some(b"\x1b[1;6A".to_vec())
    );
}

#[test]
fn kitty_unmodified_arrow_collapses_to_bare_csi() {
    // With no modifier/event/text the letter-final form drops the leading 1.
    assert_eq!(
        kitty_press(
            &Key::Named(NamedKey::ArrowUp),
            None,
            ModifiersState::empty(),
            1
        ),
        Some(b"\x1b[A".to_vec())
    );
}

#[test]
fn kitty_report_all_keys_encodes_enter_and_char() {
    // Report-all-keys escape-encodes even text-producing keys.
    assert_eq!(
        kitty_press(
            &Key::Named(NamedKey::Enter),
            Some("\r"),
            ModifiersState::empty(),
            8
        ),
        Some(b"\x1b[13u".to_vec())
    );
    assert_eq!(
        kitty_press(
            &Key::Character("a".into()),
            Some("a"),
            ModifiersState::empty(),
            8
        ),
        Some(b"\x1b[97u".to_vec())
    );
}

#[test]
fn kitty_report_all_keys_encodes_named_space() {
    // winit reports Space as a named key on some platforms. Under Kitty
    // report-all it must still emit a CSI-u space instead of being ignored.
    assert_eq!(
        kitty_press(
            &Key::Named(NamedKey::Space),
            Some(" "),
            ModifiersState::empty(),
            KITTY_REPORT_ALL_KEYS
        ),
        Some(b"\x1b[32u".to_vec())
    );
}

#[test]
fn kitty_alternate_keys_report_shifted_code() {
    // Ctrl+Shift+A with alternate-keys flag: 97:65 base:shifted, mods 6.
    assert_eq!(
        kitty_press(
            &Key::Character("A".into()),
            Some("A"),
            ModifiersState::SHIFT | ModifiersState::CONTROL,
            KITTY_REPORT_ALTERNATE_KEYS,
        ),
        Some(b"\x1b[97:65;6u".to_vec())
    );
}

#[test]
fn kitty_shifted_symbol_reports_unshifted_base_key() {
    // Ctrl+Shift+1 produces '!' but the Kitty base key code must be the
    // unshifted layout key '1' (49), with '!' (33) as the shifted
    // alternate under the alternate-keys flag.
    assert_eq!(
        encode_key_with_modes(
            &Key::Character("!".into()),
            Some(&Key::Character("1".into())),
            None,
            Some("!"),
            ModifiersState::SHIFT | ModifiersState::CONTROL,
            true,
            false,
            false,
            KITTY_REPORT_ALTERNATE_KEYS,
            false,
            false,
            true,
            false,
        ),
        Some(b"\x1b[49:33;6u".to_vec())
    );
}

#[test]
fn kitty_associated_text_appended_for_shifted_char() {
    // Report-all + associated-text: shift+a -> CSI 97 ; 2 ; 65 u.
    assert_eq!(
        kitty_press(
            &Key::Character("A".into()),
            Some("A"),
            ModifiersState::SHIFT,
            KITTY_REPORT_ALL_KEYS | KITTY_REPORT_ASSOCIATED_TEXT,
        ),
        Some(b"\x1b[97;2;65u".to_vec())
    );
    // Plain 'a' keeps an empty modifier field before the text field.
    assert_eq!(
        kitty_press(
            &Key::Character("a".into()),
            Some("a"),
            ModifiersState::empty(),
            KITTY_REPORT_ALL_KEYS | KITTY_REPORT_ASSOCIATED_TEXT,
        ),
        Some(b"\x1b[97;;97u".to_vec())
    );
}

#[test]
fn kitty_event_types_report_release_and_repeat() {
    // Release of a bare arrow: event 3 forces the modifier field (1:3).
    assert_eq!(
        encode_key_with_modes(
            &Key::Named(NamedKey::ArrowUp),
            None,
            None,
            None,
            ModifiersState::empty(),
            true,
            false,
            false,
            KITTY_REPORT_EVENT_TYPES,
            false,
            false,
            false,
            // released
            false,
        ),
        Some(b"\x1b[1;1:3A".to_vec())
    );
    // Repeat of the same key: event 2.
    assert_eq!(
        encode_key_with_modes(
            &Key::Named(NamedKey::ArrowUp),
            None,
            None,
            None,
            ModifiersState::empty(),
            true,
            false,
            false,
            KITTY_REPORT_EVENT_TYPES,
            false,
            false,
            true,
            true, // repeat
        ),
        Some(b"\x1b[1;1:2A".to_vec())
    );
}

#[test]
fn kitty_release_of_text_key_without_report_all_is_dropped() {
    // A plain char release is not reported under event-types alone.
    assert_eq!(
        encode_key_with_modes(
            &Key::Character("a".into()),
            None,
            None,
            Some("a"),
            ModifiersState::empty(),
            true,
            false,
            false,
            KITTY_REPORT_EVENT_TYPES,
            false,
            false,
            false,
            false,
        ),
        None
    );
}

#[test]
fn kitty_modifier_key_alone_reported_only_with_report_all() {
    // Left Shift pressed alone with report-all: dedicated code 57441,
    // modifier value 2 (shift now active).
    assert_eq!(
        encode_key_with_modes(
            &Key::Named(NamedKey::Shift),
            None,
            Some(PhysicalKey::Code(KeyCode::ShiftLeft)),
            None,
            ModifiersState::SHIFT,
            true,
            false,
            false,
            KITTY_REPORT_ALL_KEYS,
            false,
            false,
            true,
            false,
        ),
        Some(b"\x1b[57441;2u".to_vec())
    );
    // Without report-all the lone modifier is silent.
    assert_eq!(
        encode_key_with_modes(
            &Key::Named(NamedKey::Shift),
            None,
            Some(PhysicalKey::Code(KeyCode::ShiftLeft)),
            None,
            ModifiersState::SHIFT,
            true,
            false,
            false,
            KITTY_DISAMBIGUATE,
            false,
            false,
            true,
            false,
        ),
        None
    );
}

#[test]
fn legacy_release_sends_nothing() {
    // flags=0: a released non-text key must not re-encode its press bytes
    // (Enter/Backspace/Ctrl+C would otherwise double-send).
    let cases: [(Key, Option<&str>, ModifiersState); 3] = [
        (
            Key::Named(NamedKey::Enter),
            Some("\r"),
            ModifiersState::empty(),
        ),
        (
            Key::Named(NamedKey::Backspace),
            None,
            ModifiersState::empty(),
        ),
        (
            Key::Character("c".into()),
            Some("c"),
            ModifiersState::CONTROL,
        ),
    ];
    for (logical, text, mods) in cases {
        assert!(
            encode_key_with_modes(
                &logical, None, None, text, mods, true, false, false, 0, false, false, true, false
            )
            .is_some(),
            "press {logical:?} should still send"
        );
        assert_eq!(
            encode_key_with_modes(
                &logical, None, None, text, mods, true, false, false, 0, false, false, false, false
            ),
            None,
            "release {logical:?} should send nothing"
        );
    }
}

#[test]
fn kitty_event_types_repeat_legacy_keys_but_drop_their_release() {
    // Event-types on, report-all off: keys that keep legacy/text encoding
    // must still repeat on OS auto-repeat, while their release is dropped.
    let flags = KITTY_DISAMBIGUATE | KITTY_REPORT_EVENT_TYPES; // 3
    assert_eq!(
        encode_key_with_modes(
            &Key::Character("a".into()),
            None,
            None,
            Some("a"),
            ModifiersState::empty(),
            true,
            false,
            false,
            flags,
            false,
            false,
            true,
            true, // repeat
        ),
        Some(b"a".to_vec())
    );
    assert_eq!(
        encode_key_with_modes(
            &Key::Named(NamedKey::Backspace),
            None,
            None,
            None,
            ModifiersState::empty(),
            true,
            false,
            false,
            flags,
            false,
            false,
            true,
            true, // repeat
        ),
        Some(vec![0x7f])
    );
    // Release of the same legacy keys stays silent.
    assert_eq!(
        encode_key_with_modes(
            &Key::Character("a".into()),
            None,
            None,
            Some("a"),
            ModifiersState::empty(),
            true,
            false,
            false,
            flags,
            false,
            false,
            false,
            false,
        ),
        None
    );
    assert_eq!(
        encode_key_with_modes(
            &Key::Named(NamedKey::Backspace),
            None,
            None,
            None,
            ModifiersState::empty(),
            true,
            false,
            false,
            flags,
            false,
            false,
            false,
            false,
        ),
        None
    );
    // A CSI-u key (Ctrl+A) still reports its repeat with the :2 suffix.
    assert_eq!(
        encode_key_with_modes(
            &Key::Character("a".into()),
            None,
            None,
            Some("a"),
            ModifiersState::CONTROL,
            true,
            false,
            false,
            flags,
            false,
            false,
            true,
            true,
        ),
        Some(b"\x1b[97;5:2u".to_vec())
    );
}

#[test]
fn kitty_keypad_uses_dedicated_codes_under_report_all() {
    assert_eq!(
        encode_key_with_modes(
            &Key::Character("1".into()),
            None,
            Some(PhysicalKey::Code(KeyCode::Numpad1)),
            Some("1"),
            ModifiersState::empty(),
            true,
            false,
            false,
            KITTY_REPORT_ALL_KEYS,
            false,
            false,
            true,
            false,
        ),
        Some(b"\x1b[57400u".to_vec())
    );
}

// The send-selection trailing Enter must match what a typed Enter sends: a
// report-all-keys client reads `CSI 13 u`, everything else the legacy CR.
#[test]
fn encode_enter_key_follows_kitty_flags() {
    assert_eq!(encode_enter_key(0), b"\r".to_vec());
    assert_eq!(encode_enter_key(KITTY_DISAMBIGUATE), b"\r".to_vec());
    assert_eq!(
        encode_enter_key(KITTY_REPORT_ALL_KEYS),
        b"\x1b[13u".to_vec()
    );
    assert_eq!(
        encode_enter_key(KITTY_REPORT_ALL_KEYS | KITTY_REPORT_EVENT_TYPES),
        b"\x1b[13u".to_vec()
    );
}

#[test]
fn ctrl_alt_letter_keeps_the_alt_esc_prefix() {
    // Ctrl+Alt+A with Alt acting as a modifier: ESC then the C0 byte, not a
    // bare Ctrl+A.
    let bytes = encode_key_with_modes(
        &Key::Character("a".into()),
        Some(&Key::Character("a".into())),
        None,
        None,
        ModifiersState::CONTROL | ModifiersState::ALT,
        true,
        false,
        false,
        0,
        false,
        false,
        true,
        false,
    );
    assert_eq!(bytes, Some(vec![0x1b, 0x01]));
    // Option composing text (alt_sends_esc = false): the C0 byte alone.
    let bytes = encode_key_with_modes(
        &Key::Character("a".into()),
        Some(&Key::Character("a".into())),
        None,
        None,
        ModifiersState::CONTROL | ModifiersState::ALT,
        false,
        false,
        false,
        0,
        false,
        false,
        true,
        false,
    );
    assert_eq!(bytes, Some(vec![0x01]));
}

#[test]
fn modify_other_keys_2_reports_modified_characters() {
    let enc = |key: &str, mods: ModifiersState| {
        encode_key_with_modes(
            &Key::Character(key.into()),
            Some(&Key::Character(key.to_ascii_lowercase().into())),
            None,
            Some(key),
            mods,
            true,
            false,
            false,
            0,
            true,
            false,
            true,
            false,
        )
    };
    // Ctrl+I is distinguishable from Tab.
    assert_eq!(
        enc("i", ModifiersState::CONTROL),
        Some(b"\x1b[27;5;105~".to_vec())
    );
    // Shift is reported in both the modifier value and the resulting character.
    assert_eq!(
        enc("A", ModifiersState::CONTROL | ModifiersState::SHIFT),
        Some(b"\x1b[27;6;65~".to_vec())
    );
    assert_eq!(
        enc("x", ModifiersState::ALT),
        Some(b"\x1b[27;3;120~".to_vec())
    );
    // Shift alone reports U+0040..U+007F and Space (xterm's
    // `IsControlInput`); other shifted text and unmodified keys stay legacy.
    assert_eq!(
        enc("A", ModifiersState::SHIFT),
        Some(b"\x1b[27;2;65~".to_vec())
    );
    assert_eq!(enc("!", ModifiersState::SHIFT), Some(b"!".to_vec()));
    assert_eq!(enc("a", ModifiersState::empty()), Some(b"a".to_vec()));
}

#[test]
fn modify_other_keys_2_preserves_shifted_symbols_and_layout_characters() {
    for (logical, unmodified, ctrl_expected, alt_expected) in [
        ("!", "1", "\x1b[27;6;33~", "\x1b[27;4;33~"),
        ("?", "/", "\x1b[27;6;63~", "\x1b[27;4;63~"),
        ("+", ";", "\x1b[27;6;43~", "\x1b[27;4;43~"),
        ("£", "3", "\x1b[27;6;163~", "\x1b[27;4;163~"),
        ("Ä", "ä", "\x1b[27;6;196~", "\x1b[27;4;196~"),
    ] {
        for (mods, expected) in [
            (
                ModifiersState::CONTROL | ModifiersState::SHIFT,
                ctrl_expected,
            ),
            (ModifiersState::ALT | ModifiersState::SHIFT, alt_expected),
        ] {
            let bytes = encode_key_with_modes(
                &Key::Character(logical.into()),
                Some(&Key::Character(unmodified.into())),
                None,
                Some(logical),
                mods,
                true,
                false,
                false,
                0,
                true,
                false,
                true,
                false,
            );
            assert_eq!(
                bytes,
                Some(expected.as_bytes().to_vec()),
                "{logical}, {mods:?}"
            );
        }
    }
}

#[test]
fn modify_other_keys_full_reset_restores_legacy_ctrl_bytes() {
    let mut terminal = noa_grid::Terminal::new(noa_core::GridSize::new(80, 24));
    let mut stream = noa_vt::Stream::new();
    let encode_ctrl_c = |terminal: &noa_grid::Terminal| {
        encode_key_with_modes(
            &Key::Character("c".into()),
            Some(&Key::Character("c".into())),
            None,
            None,
            ModifiersState::CONTROL,
            true,
            terminal.modes.app_cursor_keys(),
            terminal.modes.keypad_application_keys(),
            terminal.kitty_keyboard_flags(),
            terminal.modify_other_keys_2,
            false,
            true,
            false,
        )
    };

    stream.feed(b"\x1b[>4;2m", &mut terminal);
    assert_eq!(encode_ctrl_c(&terminal), Some(b"\x1b[27;5;99~".to_vec()));

    stream.feed(b"\x1bc", &mut terminal);
    assert_eq!(encode_ctrl_c(&terminal), Some(vec![0x03]));
}

#[test]
fn modify_other_keys_off_keeps_legacy_ctrl_bytes() {
    let bytes = encode_key_with_modes(
        &Key::Character("i".into()),
        Some(&Key::Character("i".into())),
        None,
        None,
        ModifiersState::CONTROL,
        true,
        false,
        false,
        0,
        false,
        false,
        true,
        false,
    );
    assert_eq!(bytes, Some(vec![0x09]));
}

#[test]
fn kitty_flags_take_precedence_over_modify_other_keys() {
    let bytes = encode_key_with_modes(
        &Key::Character("i".into()),
        Some(&Key::Character("i".into())),
        None,
        None,
        ModifiersState::CONTROL,
        true,
        false,
        false,
        1,
        true,
        false,
        true,
        false,
    );
    assert_eq!(bytes, Some(b"\x1b[105;5u".to_vec()));
}

// N09: a macOS Option that composed the delivered character (`alt_sends_esc`
// false) is not Alt for the Kitty escape decision — Ghostty's
// `effectiveMods` strips a consumed modifier — so the composed text passes
// through as text under disambiguate, and under report-all the sequence
// keeps the modifier bit but still carries the associated text.
#[test]
fn kitty_composing_option_is_not_alt() {
    let press = |flags: u8, alt_sends_esc: bool| {
        encode_key_with_modes(
            &Key::Character("å".into()),
            Some(&Key::Character("a".into())),
            None,
            Some("å"),
            ModifiersState::ALT,
            alt_sends_esc,
            false,
            false,
            flags,
            false,
            false,
            true,
            false,
        )
    };
    assert_eq!(
        press(KITTY_DISAMBIGUATE, false),
        Some("å".as_bytes().to_vec())
    );
    // Option claimed as Alt (`macos-option-as-alt`): a real Alt+a chord.
    assert_eq!(
        press(KITTY_DISAMBIGUATE, true),
        Some(b"\x1b[97;3u".to_vec())
    );
    assert_eq!(
        press(KITTY_REPORT_ALL_KEYS | KITTY_REPORT_ASSOCIATED_TEXT, false),
        Some(b"\x1b[97;3;229u".to_vec())
    );
    assert_eq!(
        press(KITTY_REPORT_ALL_KEYS | KITTY_REPORT_ASSOCIATED_TEXT, true),
        Some(b"\x1b[97;3u".to_vec())
    );
    // winit omits text on release; it must retain the press's composition
    // classification so a legacy text press has no unpaired Kitty release.
    assert_eq!(
        encode_key_with_modes(
            &Key::Character("å".into()),
            Some(&Key::Character("a".into())),
            Some(PhysicalKey::Code(KeyCode::KeyA)),
            None,
            ModifiersState::ALT,
            false,
            false,
            false,
            KITTY_DISAMBIGUATE | KITTY_REPORT_EVENT_TYPES,
            false,
            false,
            false,
            false,
        ),
        None
    );
}

#[test]
fn option_classification_survives_repeat_and_release_per_physical_key() {
    let mut state = KeyModifierState::default();
    let composed = PhysicalKey::Code(KeyCode::KeyA);
    let alt = PhysicalKey::Code(KeyCode::KeyB);
    assert!(!state.alt_sends_esc(composed, true, false, false));
    assert!(state.alt_sends_esc(alt, true, false, true));
    // Missing/different repeat text must not reclassify the held key.
    assert!(!state.alt_sends_esc(composed, true, true, true));
    let flags = KITTY_DISAMBIGUATE | KITTY_REPORT_EVENT_TYPES;
    let release = |state: &mut KeyModifierState, physical, flags| {
        encode_key_with_modes(
            &Key::Character("a".into()),
            None,
            Some(physical),
            None,
            ModifiersState::ALT,
            state.alt_sends_esc(physical, false, false, true),
            false,
            false,
            flags,
            false,
            false,
            false,
            false,
        )
    };
    assert_eq!(release(&mut state, composed, flags), None);
    assert_eq!(
        release(&mut state, alt, flags),
        Some(b"\x1b[97;3:3u".to_vec())
    );
    // Report-all still pairs its encoded press with an encoded release.
    assert!(!state.alt_sends_esc(composed, true, false, false));
    assert_eq!(
        release(&mut state, composed, flags | KITTY_REPORT_ALL_KEYS),
        Some(b"\x1b[97;3:3u".to_vec())
    );
    assert!(!state.alt_sends_esc(composed, true, false, false));
    state.clear();
    assert!(state.alt_sends_esc(composed, false, false, true));
    // Reusing the same key starts a fresh classification.
    assert!(state.alt_sends_esc(composed, true, false, true));
}

// N11: the keypad Enter is a distinct Kitty key (57414), reachable even
// though winit reports its *logical* key as plain `Enter`.
#[test]
fn kitty_keypad_enter_uses_its_dedicated_code() {
    let press = |flags: u8, mods: ModifiersState| {
        encode_key_with_modes(
            &Key::Named(NamedKey::Enter),
            None,
            Some(PhysicalKey::Code(KeyCode::NumpadEnter)),
            Some("\r"),
            mods,
            true,
            false,
            false,
            flags,
            false,
            false,
            true,
            false,
        )
    };
    assert_eq!(
        press(KITTY_REPORT_ALL_KEYS, ModifiersState::empty()),
        Some(b"\x1b[57414u".to_vec())
    );
    // Non-text keypad keys escape-encode under disambiguate too (Ghostty
    // keys its table on the physical key, so KP_Enter never takes Enter's
    // bare-CR exemption).
    assert_eq!(
        press(KITTY_DISAMBIGUATE, ModifiersState::empty()),
        Some(b"\x1b[57414u".to_vec())
    );
    assert_eq!(
        press(KITTY_DISAMBIGUATE, ModifiersState::CONTROL),
        Some(b"\x1b[57414;5u".to_vec())
    );
    // A bare keypad digit is still text under disambiguate; a modified one
    // reports its keypad code, not the main-block digit's.
    let digit = |flags: u8, mods: ModifiersState| {
        encode_key_with_modes(
            &Key::Character("5".into()),
            None,
            Some(PhysicalKey::Code(KeyCode::Numpad5)),
            Some("5"),
            mods,
            true,
            false,
            false,
            flags,
            false,
            false,
            true,
            false,
        )
    };
    assert_eq!(
        digit(KITTY_DISAMBIGUATE, ModifiersState::empty()),
        Some(b"5".to_vec())
    );
    assert_eq!(
        digit(KITTY_DISAMBIGUATE, ModifiersState::CONTROL),
        Some(b"\x1b[57404;5u".to_vec())
    );
}

// ── Ghostty 1.4.0 legacy table (Backspace/Tab/Enter/Escape, keypad) ──

/// A legacy press with `modify_other_keys` (xterm level 2) on or off.
fn legacy_key(
    key: Key,
    physical: Option<PhysicalKey>,
    text: Option<&str>,
    mods: ModifiersState,
    app_keypad: bool,
    modify_other_keys: bool,
) -> Option<Vec<u8>> {
    encode_key_with_modes(
        &key,
        None,
        physical,
        text,
        mods,
        true,
        false,
        app_keypad,
        0,
        modify_other_keys,
        false,
        true,
        false,
    )
}

fn named(key: NamedKey, mods: ModifiersState, mok: bool) -> Option<Vec<u8>> {
    legacy_key(Key::Named(key), None, None, mods, false, mok)
}

#[test]
fn ctrl_alt_shift_backspace_matches_ghostty() {
    let mods = ModifiersState::CONTROL | ModifiersState::ALT | ModifiersState::SHIFT;
    assert_eq!(
        named(NamedKey::Backspace, mods, false),
        Some(b"\x1b\x08".to_vec())
    );
    assert_eq!(
        named(NamedKey::Backspace, mods, true),
        Some(b"\x1b[27;8;127~".to_vec())
    );
}

#[test]
fn modify_other_keys_2_reports_modified_backspace_except_bare_ctrl() {
    let shift = ModifiersState::SHIFT;
    let ctrl = ModifiersState::CONTROL;
    let alt = ModifiersState::ALT;
    assert_eq!(
        named(NamedKey::Backspace, shift, true),
        Some(b"\x1b[27;2;127~".to_vec())
    );
    assert_eq!(
        named(NamedKey::Backspace, alt, true),
        Some(b"\x1b[27;3;127~".to_vec())
    );
    assert_eq!(named(NamedKey::Backspace, ctrl, true), Some(vec![0x08]));
    assert_eq!(
        named(NamedKey::Backspace, ModifiersState::empty(), true),
        Some(vec![0x7f])
    );
    // Without it, Shift and Super leave DEL alone and Alt prefixes ESC.
    assert_eq!(named(NamedKey::Backspace, shift, false), Some(vec![0x7f]));
    assert_eq!(
        named(NamedKey::Backspace, alt | shift, false),
        Some(b"\x1b\x7f".to_vec())
    );
    assert_eq!(
        named(NamedKey::Backspace, ctrl | shift, false),
        Some(vec![0x08])
    );
}

#[test]
fn escape_follows_ghosttys_table() {
    let alt = ModifiersState::ALT;
    assert_eq!(
        named(NamedKey::Escape, ModifiersState::empty(), true),
        Some(vec![0x1b])
    );
    assert_eq!(
        named(NamedKey::Escape, alt, false),
        Some(b"\x1b\x1b".to_vec())
    );
    assert_eq!(
        named(NamedKey::Escape, alt, true),
        Some(b"\x1b[27;3;27~".to_vec())
    );
    for mok in [false, true] {
        assert_eq!(
            named(NamedKey::Escape, ModifiersState::SHIFT, mok),
            Some(b"\x1b[27;2;27~".to_vec())
        );
        assert_eq!(
            named(NamedKey::Escape, ModifiersState::CONTROL, mok),
            Some(b"\x1b[27;5;27~".to_vec())
        );
    }
}

#[test]
fn tab_and_enter_follow_ghosttys_table() {
    let shift = ModifiersState::SHIFT;
    let alt = ModifiersState::ALT;
    let ctrl = ModifiersState::CONTROL;
    assert_eq!(named(NamedKey::Tab, shift, false), Some(b"\x1b[Z".to_vec()));
    assert_eq!(
        named(NamedKey::Tab, shift, true),
        Some(b"\x1b[27;2;9~".to_vec())
    );
    assert_eq!(named(NamedKey::Tab, alt, false), Some(b"\x1b\t".to_vec()));
    assert_eq!(
        named(NamedKey::Tab, alt, true),
        Some(b"\x1b[27;3;9~".to_vec())
    );
    assert_eq!(named(NamedKey::Enter, alt, false), Some(b"\x1b\r".to_vec()));
    assert_eq!(
        named(NamedKey::Enter, alt, true),
        Some(b"\x1b[27;3;13~".to_vec())
    );
    for mok in [false, true] {
        assert_eq!(
            named(NamedKey::Tab, ctrl, mok),
            Some(b"\x1b[27;5;9~".to_vec())
        );
        assert_eq!(
            named(NamedKey::Enter, ctrl, mok),
            Some(b"\x1b[27;5;13~".to_vec())
        );
        assert_eq!(
            named(NamedKey::Enter, ModifiersState::SUPER, mok),
            Some(b"\x1b[27;9;13~".to_vec())
        );
    }
}

#[test]
fn modified_keypad_keys_follow_ghosttys_table() {
    let kp1 = |mods, app_keypad, mok| {
        legacy_key(
            Key::Character("1".into()),
            Some(PhysicalKey::Code(KeyCode::Numpad1)),
            Some("1"),
            mods,
            app_keypad,
            mok,
        )
    };
    let ctrl = ModifiersState::CONTROL;
    // A modifier never makes a keypad key a C0 byte or a CSI 27 report.
    assert_eq!(kp1(ctrl, false, true), Some(b"1".to_vec()));
    assert_eq!(kp1(ModifiersState::ALT, false, false), Some(b"1".to_vec()));
    assert_eq!(kp1(ctrl, true, true), Some(b"\x1bO5q".to_vec()));
    assert_eq!(
        kp1(ModifiersState::empty(), true, false),
        Some(b"\x1bOq".to_vec())
    );
    let kp_enter = legacy_key(
        Key::Named(NamedKey::Enter),
        Some(PhysicalKey::Code(KeyCode::NumpadEnter)),
        Some("\r"),
        ctrl,
        false,
        true,
    );
    assert_eq!(kp_enter, Some(b"\r".to_vec()));
    // Shift+Enter's ESC CR applies to the keypad Enter as well.
    for app_keypad in [false, true] {
        assert_eq!(
            legacy_key(
                Key::Named(NamedKey::Enter),
                Some(PhysicalKey::Code(KeyCode::NumpadEnter)),
                Some("\r"),
                ModifiersState::SHIFT,
                app_keypad,
                false,
            ),
            Some(b"\x1b\r".to_vec())
        );
    }
}

#[test]
fn alt_prefixes_the_whole_non_ascii_text() {
    for text in ["é", "ő", "界", "😀", "ф"] {
        let mut expected = vec![0x1b];
        expected.extend_from_slice(text.as_bytes());
        assert_eq!(
            legacy_key(
                Key::Character(text.into()),
                None,
                Some(text),
                ModifiersState::ALT,
                false,
                false
            ),
            Some(expected),
            "{text}"
        );
    }
}

#[test]
fn kitty_flags_turn_off_modify_other_keys() {
    let shift_a = |kitty_flags| {
        encode_key_with_modes(
            &Key::Character("A".into()),
            Some(&Key::Character("a".into())),
            Some(PhysicalKey::Code(KeyCode::KeyA)),
            Some("A"),
            ModifiersState::SHIFT,
            true,
            false,
            false,
            kitty_flags,
            true,
            false,
            true,
            false,
        )
    };
    assert_eq!(shift_a(0), Some(b"\x1b[27;2;65~".to_vec()));
    assert_eq!(shift_a(KITTY_DISAMBIGUATE), Some(b"A".to_vec()));
}

#[test]
fn deckpam_keypad_sends_digits_until_mode_1035_is_reset() {
    let mut terminal = noa_grid::Terminal::new(noa_core::GridSize::new(80, 24));
    let mut stream = noa_vt::Stream::new();
    let kp1 = |terminal: &noa_grid::Terminal| {
        legacy_key(
            Key::Character("1".into()),
            Some(PhysicalKey::Code(KeyCode::Numpad1)),
            Some("1"),
            ModifiersState::empty(),
            terminal.modes.keypad_application_keys(),
            false,
        )
    };
    stream.feed(b"\x1b=", &mut terminal);
    assert_eq!(kp1(&terminal), Some(b"1".to_vec()));
    stream.feed(b"\x1b[?1035l", &mut terminal);
    assert_eq!(kp1(&terminal), Some(b"\x1bOq".to_vec()));
}

// With Num Lock off a keypad digit types a navigation key, which the Kitty
// protocol reports with its keypad code point (KP_UP 57419 ...), not the
// digit's (KP_8 57407).
#[test]
fn kitty_keypad_navigation_keys_use_their_keypad_codes() {
    let press = |logical: NamedKey, physical: KeyCode| {
        encode_key_with_modes(
            &Key::Named(logical),
            None,
            Some(PhysicalKey::Code(physical)),
            None,
            ModifiersState::empty(),
            true,
            false,
            false,
            KITTY_DISAMBIGUATE,
            false,
            false,
            true,
            false,
        )
    };
    for (logical, physical, code) in [
        (NamedKey::ArrowUp, KeyCode::Numpad8, 57419),
        (NamedKey::ArrowLeft, KeyCode::Numpad4, 57417),
        (NamedKey::Home, KeyCode::Numpad7, 57423),
        (NamedKey::PageDown, KeyCode::Numpad3, 57422),
        (NamedKey::Insert, KeyCode::Numpad0, 57425),
        (NamedKey::Delete, KeyCode::NumpadDecimal, 57426),
        (NamedKey::Clear, KeyCode::Numpad5, 57427),
    ] {
        assert_eq!(
            press(logical, physical),
            Some(format!("\x1b[{code}u").into_bytes()),
            "{logical:?}"
        );
    }
    // The main-block arrow keeps its own encoding.
    assert_eq!(
        press(NamedKey::ArrowUp, KeyCode::ArrowUp),
        Some(b"\x1b[A".to_vec())
    );
}
