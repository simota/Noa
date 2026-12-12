//! Scripted input for headless snapshots: `--keys=SEQ` and `--click=X,Y`.
//! Included as source (`#[path]`) so widgets keep their independent Cargo
//! workspaces, like `appearance.rs`.
//!
//! A script is a list of platform events, sent through the screen's own
//! `dispatch` (the path the live window uses) before the snapshot is laid out
//! and rendered. `--keys` and `--click` may repeat and mix; they run in the
//! order given on the command line.

use noa_gpui_core::{Event, Key, Modifiers, PointerButton};
use noa_gpui_platform::Screen;
use noa_gpui_scene::{Point, Size};
use noa_gpui_text::TextStore;

/// The `--keys` and `--click` arguments, in command-line order. Kept as the
/// text given (checked when taken), so a widget's `Args` stays `Eq`.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Script {
    args: Vec<String>,
}

impl Script {
    /// Takes `arg` if it is `--keys=SEQ` or `--click=X,Y`.
    pub fn arg(&mut self, arg: &str) -> Result<bool, String> {
        if !(arg.starts_with("--keys=") || arg.starts_with("--click=")) {
            return Ok(false);
        }
        events_of(arg)?;
        self.args.push(arg.to_owned());
        Ok(true)
    }

    /// `--keys` and `--click` only make sense with `--snapshot`, and only on
    /// demo data: a live or stored screen can reach a running Noa, an agent or
    /// the person's files, so scripted input never drives one. Pass
    /// `Shot { snapshot, demo }`; a bare `bool` is a snapshot that always shows
    /// demo data.
    pub fn needs_snapshot(&self, shot: impl Into<Shot>) -> Result<(), String> {
        let shot = shot.into();
        if self.args.is_empty() {
            return Ok(());
        }
        if !shot.snapshot {
            return Err("--keys and --click go with --snapshot".to_owned());
        }
        if !shot.demo {
            return Err(NEEDS_DEMO.to_owned());
        }
        Ok(())
    }

    /// Lays the screen out, sends each event through `dispatch` and lays it
    /// out again after every one, as the live window does between events.
    pub fn run(&self, screen: &mut dyn Screen, text: &mut TextStore, viewport: Size) {
        screen.prepare(viewport, text);
        for arg in &self.args {
            for event in events_of(arg).expect("checked when taken") {
                screen.dispatch(event, text);
                screen.prepare(viewport, text);
            }
        }
    }
}

/// Why scripted input is refused without demo data, worded once for every widget.
const NEEDS_DEMO: &str = "--keys and --click need demo data: scripted input never drives a live \
                          or stored screen, which could act on a running Noa or your files";

/// The snapshot a script would run on: whether there is one, and whether it
/// shows demo data (nothing it does can reach a running Noa, an agent, a
/// repository or the person's files).
#[derive(Clone, Copy, Debug)]
pub struct Shot {
    pub snapshot: bool,
    pub demo: bool,
}

impl From<bool> for Shot {
    /// For an entry point whose snapshot always shows demo data.
    fn from(snapshot: bool) -> Self {
        Self {
            snapshot,
            demo: true,
        }
    }
}

fn events_of(arg: &str) -> Result<Vec<Event>, String> {
    match arg.split_once('=') {
        Some(("--keys", seq)) => parse_keys(seq),
        Some(("--click", pos)) => parse_click(pos),
        _ => Err(format!("not a script argument: {arg:?}")),
    }
}

/// `"120,48"` as a click there: the pointer moves, presses and releases the
/// primary button, as the platform reports a click.
pub fn parse_click(arg: &str) -> Result<Vec<Event>, String> {
    let bad = || format!("bad --click {arg:?}, expected X,Y in logical pixels");
    let (x, y) = arg.split_once(',').ok_or_else(bad)?;
    let coord = |s: &str| {
        s.trim()
            .parse::<f32>()
            .ok()
            .filter(|v| v.is_finite() && *v >= 0.0)
            .ok_or_else(bad)
    };
    let pos = Point::new(coord(x)?, coord(y)?);
    let button = PointerButton::Primary;
    Ok(vec![
        Event::PointerMove { pos },
        Event::PointerDown { pos, button },
        Event::PointerUp { pos, button },
    ])
}

/// Each US-layout symbol typed with Shift, followed by its unshifted key.
const SHIFT_PAIRS: &str = "~`!1@2#3$4%5^6&7*8(9)0_-+={[}]|\\:;\"'<,>.?/";

/// The US-layout key that types `c` with Shift held, as the key itself
/// (unshifted, lowercase), which is what the platform layer reports.
fn shifted_base(c: char) -> Option<char> {
    if c.is_ascii_uppercase() {
        return Some(c.to_ascii_lowercase());
    }
    let mut it = SHIFT_PAIRS.chars();
    while let (Some(top), Some(base)) = (it.next(), it.next()) {
        if top == c {
            return Some(base);
        }
    }
    None
}

/// What the unshifted key `base` types with Shift held: `1` types `!`, `a`
/// types `A`; a key with no shifted form types itself.
fn shifted_text(base: char) -> char {
    if base.is_ascii_lowercase() {
        return base.to_ascii_uppercase();
    }
    let mut it = SHIFT_PAIRS.chars();
    while let (Some(top), Some(key)) = (it.next(), it.next()) {
        if key == base {
            return top;
        }
    }
    base
}

/// The modifier keys held, in the order the platform sees them go down.
#[derive(Clone, Copy, Default)]
struct Held {
    shift: bool,
    ctrl: bool,
    alt: bool,
    cmd: bool,
}

impl Held {
    /// As the platform reports them: `command` is Cmd on Apple platforms and
    /// Ctrl elsewhere, and every key carries `command_is_meta`.
    fn modifiers(self) -> Modifiers {
        let apple = noa_gpui_platform::command_is_meta();
        let (ctrl, meta) = if apple {
            (self.ctrl, self.cmd)
        } else {
            (self.ctrl || self.cmd, false)
        };
        Modifiers {
            shift: self.shift,
            ctrl,
            alt: self.alt,
            meta,
            command: if apple { meta } else { ctrl },
            command_is_meta: apple,
        }
    }

    /// Each prefix of the modifiers going down, then the same going up.
    fn steps(self) -> (Vec<Held>, Vec<Held>) {
        let mut down = Vec::new();
        let mut now = Held::default();
        if self.shift {
            now.shift = true;
            down.push(now);
        }
        if self.ctrl {
            now.ctrl = true;
            down.push(now);
        }
        if self.alt {
            now.alt = true;
            down.push(now);
        }
        if self.cmd {
            now.cmd = true;
            down.push(now);
        }
        let mut up = Vec::new();
        let mut now = self;
        if now.cmd {
            now.cmd = false;
            up.push(now);
        }
        if now.alt {
            now.alt = false;
            up.push(now);
        }
        if now.ctrl {
            now.ctrl = false;
            up.push(now);
        }
        if now.shift {
            now.shift = false;
            up.push(now);
        }
        (down, up)
    }
}

/// A named key and the text it types (`None`: a control character or none).
fn named_key(name: &str) -> Option<(Key, Option<&'static str>)> {
    Some(match name {
        "Enter" => (Key::Enter, None),
        "Esc" => (Key::Escape, None),
        "Space" => (Key::Space, Some(" ")),
        "Tab" => (Key::Tab, None),
        "Backspace" => (Key::Backspace, None),
        "Delete" => (Key::Delete, None),
        "Up" => (Key::ArrowUp, None),
        "Down" => (Key::ArrowDown, None),
        "Left" => (Key::ArrowLeft, None),
        "Right" => (Key::ArrowRight, None),
        "Home" => (Key::Home, None),
        "End" => (Key::End, None),
        "PageUp" => (Key::PageUp, None),
        "PageDown" => (Key::PageDown, None),
        _ => return None,
    })
}

/// One key press as the platform sends it: `ModifiersChanged` for each
/// modifier going down, the `KeyDown`, the `Text` it types (none while Ctrl or
/// Cmd is held: a shortcut types nothing), then each modifier going up.
fn press(key: Key, text: Option<String>, held: Held, events: &mut Vec<Event>) {
    let (down, up) = held.steps();
    events.extend(
        down.into_iter()
            .map(|h| Event::ModifiersChanged(h.modifiers())),
    );
    let modifiers = held.modifiers();
    events.push(Event::KeyDown { key, modifiers });
    if let Some(text) = text
        && !(modifiers.ctrl || modifiers.meta)
    {
        events.push(Event::Text(text));
    }
    events.extend(
        up.into_iter()
            .map(|h| Event::ModifiersChanged(h.modifiers())),
    );
}

/// `Cmd-S-Tab` (modifiers `Cmd`, `Ctrl`, `Alt`, `S` or `Shift`, then a named
/// key or one character) as the held modifiers, key and text.
fn chord(name: &str) -> Option<(Held, Key, Option<String>)> {
    let mut parts: Vec<&str> = name.split('-').collect();
    let last = parts.pop().filter(|k| !k.is_empty())?;
    if parts.is_empty() {
        return None;
    }
    let mut held = Held::default();
    for word in parts {
        match word {
            "S" | "Shift" => held.shift = true,
            "Ctrl" => held.ctrl = true,
            "Alt" => held.alt = true,
            "Cmd" => held.cmd = true,
            _ => return None,
        }
    }
    if let Some((key, text)) = named_key(last) {
        return Some((held, key, text.map(str::to_owned)));
    }
    let mut chars = last.chars();
    let c = chars.next()?;
    if chars.next().is_some() {
        return None;
    }
    // A letter names its key in either case (`<Cmd-K>` is Cmd and k). A
    // symbol typed with Shift (`<Ctrl-?>`) is its unshifted key with Shift
    // held, as the platform reports it, the same as typing it plainly.
    let base = if c.is_ascii_alphabetic() {
        c.to_ascii_lowercase()
    } else if let Some(base) = shifted_base(c) {
        held.shift = true;
        base
    } else {
        c
    };
    let text = if held.shift { shifted_text(base) } else { base };
    Some((held, Key::Char(base), Some(text.to_string())))
}

/// SEQ as the events the real app produces for those key presses on a US/JIS
/// layout. Named keys (`<Enter> <Esc> <Space> <Tab> <Up> <Down> <Left> <Right>
/// <Backspace> <Delete> <Home> <End> <PageUp> <PageDown>`) and chords
/// (`<S-Tab> <Cmd-K> <Cmd-Enter> <Ctrl-X> <Alt-Left> <Cmd-S-Z>`) are keys; a
/// space is `<Space>`; any other `<` is the character `<`, so `Vec<T>` types
/// those six characters. A character with Shift types its shifted symbol
/// (`<S-1>` types `!`, as on the keyboard). A control character anywhere, a
/// `<...>` key included, is an error.
pub fn parse_keys(seq: &str) -> Result<Vec<Event>, String> {
    if let Some(c) = seq.chars().find(|c| c.is_control()) {
        return Err(format!(
            "control character U+{:04X} in --keys; use <Enter>, <Tab>, <Esc>, <Space> ...",
            c as u32
        ));
    }
    let mut events = Vec::new();
    let mut rest = seq;
    while let Some(c) = rest.chars().next() {
        if c == '<'
            && let Some(end) = rest.find('>')
        {
            let name = &rest[1..end];
            if let Some((key, text)) = named_key(name) {
                press(key, text.map(str::to_owned), Held::default(), &mut events);
                rest = &rest[end + 1..];
                continue;
            }
            if let Some((held, key, text)) = chord(name) {
                press(key, text, held, &mut events);
                rest = &rest[end + 1..];
                continue;
            }
        }
        if c == ' ' {
            press(
                Key::Space,
                Some(" ".to_owned()),
                Held::default(),
                &mut events,
            );
        } else if let Some(base) = shifted_base(c) {
            let held = Held {
                shift: true,
                ..Held::default()
            };
            press(Key::Char(base), Some(c.to_string()), held, &mut events);
        } else {
            press(
                Key::Char(c),
                Some(c.to_string()),
                Held::default(),
                &mut events,
            );
        }
        rest = &rest[c.len_utf8()..];
    }
    Ok(events)
}

#[cfg(test)]
mod script_tests {
    use super::*;

    fn apple() -> bool {
        noa_gpui_platform::command_is_meta()
    }

    fn mods(shift: bool, ctrl: bool, alt: bool, meta: bool) -> Modifiers {
        let (ctrl, meta) = if apple() {
            (ctrl, meta)
        } else {
            (ctrl || meta, false)
        };
        Modifiers {
            shift,
            ctrl,
            alt,
            meta,
            command: if apple() { meta } else { ctrl },
            command_is_meta: apple(),
        }
    }

    fn key_down(key: Key, modifiers: Modifiers) -> Event {
        Event::KeyDown { key, modifiers }
    }

    fn keys(seq: &str) -> String {
        format!("{:?}", parse_keys(seq).unwrap())
    }

    fn events(events: Vec<Event>) -> String {
        format!("{events:?}")
    }

    fn plain(c: char) -> Vec<Event> {
        vec![
            key_down(Key::Char(c), mods(false, false, false, false)),
            Event::Text(c.to_string()),
        ]
    }

    #[test]
    fn plain_characters_type_text() {
        let mut expected = Vec::new();
        for c in ['j', '/', 'c'] {
            expected.extend(plain(c));
        }
        expected.push(key_down(Key::Enter, mods(false, false, false, false)));
        assert_eq!(keys("j/c<Enter>"), events(expected));
    }

    #[test]
    fn named_keys_send_what_the_platform_sends() {
        let none = mods(false, false, false, false);
        for (seq, key) in [
            ("<Enter>", Key::Enter),
            ("<Esc>", Key::Escape),
            ("<Tab>", Key::Tab),
            ("<Backspace>", Key::Backspace),
            ("<Up>", Key::ArrowUp),
            ("<Down>", Key::ArrowDown),
            ("<Left>", Key::ArrowLeft),
            ("<Right>", Key::ArrowRight),
        ] {
            assert_eq!(keys(seq), events(vec![key_down(key, none)]), "{seq}");
        }
        let space = events(vec![key_down(Key::Space, none), Event::Text(" ".into())]);
        assert_eq!(keys("<Space>"), space);
        assert_eq!(keys(" "), space, "a literal space is the Space key");
    }

    #[test]
    fn shift_tab_holds_shift_around_the_key() {
        let shift = mods(true, false, false, false);
        assert_eq!(
            keys("<S-Tab>"),
            events(vec![
                Event::ModifiersChanged(shift),
                key_down(Key::Tab, shift),
                Event::ModifiersChanged(mods(false, false, false, false)),
            ])
        );
    }

    #[test]
    fn command_chords_type_no_text() {
        let cmd = mods(false, false, false, true);
        let none = mods(false, false, false, false);
        for (seq, key) in [
            ("<Cmd-K>", Key::Char('k')),
            ("<Cmd-k>", Key::Char('k')),
            ("<Cmd-Enter>", Key::Enter),
            ("<Cmd-L>", Key::Char('l')),
            ("<Cmd-F>", Key::Char('f')),
        ] {
            assert_eq!(
                keys(seq),
                events(vec![
                    Event::ModifiersChanged(cmd),
                    key_down(key, cmd),
                    Event::ModifiersChanged(none),
                ]),
                "{seq}"
            );
        }
        let down = parse_keys("<Cmd-K>").unwrap();
        assert!(matches!(
            down[1],
            Event::KeyDown { modifiers, .. } if modifiers.command && modifiers.command_is_meta == apple()
        ));
    }

    #[test]
    fn stacked_modifiers_go_down_in_order_and_up_in_reverse() {
        let got = parse_keys("<Cmd-S-Z>").unwrap();
        let held = mods(true, false, false, true);
        assert_eq!(
            events(got),
            events(vec![
                Event::ModifiersChanged(mods(true, false, false, false)),
                Event::ModifiersChanged(held),
                key_down(Key::Char('z'), held),
                Event::ModifiersChanged(mods(true, false, false, false)),
                Event::ModifiersChanged(mods(false, false, false, false)),
            ])
        );
    }

    #[test]
    fn shifted_characters_report_their_unshifted_key() {
        let shift = mods(true, false, false, false);
        let none = mods(false, false, false, false);
        let shifted = |base, text: &str| {
            events(vec![
                Event::ModifiersChanged(shift),
                key_down(Key::Char(base), shift),
                Event::Text(text.into()),
                Event::ModifiersChanged(none),
            ])
        };
        assert_eq!(keys("?"), shifted('/', "?"));
        assert_eq!(keys("J"), shifted('j', "J"));
        assert_eq!(keys("<S-j>"), shifted('j', "J"));
    }

    #[test]
    fn a_shifted_key_types_its_shifted_symbol() {
        // Shift+1 types `!` on US and JIS keyboards: `<S-1>` is `!` typed.
        for (chord, typed) in [("<S-1>", "!"), ("<S-/>", "?"), ("<Shift-2>", "@")] {
            assert_eq!(keys(chord), keys(typed), "{chord}");
        }
        // A shifted symbol in a chord is its key with Shift held.
        let held = mods(true, true, false, false);
        assert_eq!(
            keys("<Ctrl-?>"),
            events(vec![
                Event::ModifiersChanged(mods(true, false, false, false)),
                Event::ModifiersChanged(held),
                key_down(Key::Char('/'), held),
                Event::ModifiersChanged(mods(true, false, false, false)),
                Event::ModifiersChanged(mods(false, false, false, false)),
            ])
        );
        // Without Shift a digit stays a digit.
        assert_eq!(keys("<Alt-1>").matches("Text(\"1\")").count(), 1);
    }

    #[test]
    fn a_name_that_is_no_key_is_typed() {
        let typed = |s: &str| {
            let mut e = Vec::new();
            for c in s.chars() {
                e.extend(parse_keys(&c.to_string()).unwrap());
            }
            events(e)
        };
        for seq in [
            "<enter>", "<F5>", "<>", "<T>", "<Cmd->", "<Foo-K>", "a<b", "Vec<T>",
        ] {
            assert_eq!(keys(seq), typed(seq), "{seq}");
        }
        assert_eq!(keys("<<Enter>"), {
            let mut e = parse_keys("<").unwrap();
            e.extend(parse_keys("<Enter>").unwrap());
            events(e)
        });
    }

    #[test]
    fn control_characters_are_rejected() {
        for seq in [
            "/a\tb",
            "a\nb",
            "\r",
            "\u{1b}",
            "\u{7f}",
            // Inside a `<...>` key as well: a chord on a newline is no key.
            "<Cmd-\n>",
            "<S-\t>",
            "<Enter>\u{0}",
        ] {
            let err = parse_keys(seq).unwrap_err();
            assert!(err.contains("control character"), "{seq:?}: {err}");
        }
    }

    #[test]
    fn a_click_moves_presses_and_releases() {
        let pos = Point::new(120.0, 48.5);
        let button = PointerButton::Primary;
        assert_eq!(
            events(parse_click("120,48.5").unwrap()),
            events(vec![
                Event::PointerMove { pos },
                Event::PointerDown { pos, button },
                Event::PointerUp { pos, button },
            ])
        );
        for bad in ["", "1", "a,b", "-1,2", "1,2,3", "nan,1"] {
            assert!(parse_click(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn keys_and_clicks_keep_command_line_order() {
        let mut script = Script::default();
        assert!(script.arg("--keys=a").unwrap());
        assert!(script.arg("--click=1,2").unwrap());
        assert!(script.arg("--keys=<Esc>").unwrap());
        assert!(!script.arg("--size=1x1").unwrap());
        let kinds: Vec<&str> = script
            .args
            .iter()
            .flat_map(|a| events_of(a).unwrap())
            .map(|e| match e {
                Event::KeyDown { .. } => "key",
                Event::Text(_) => "text",
                Event::PointerMove { .. } => "move",
                Event::PointerDown { .. } => "down",
                Event::PointerUp { .. } => "up",
                _ => "other",
            })
            .collect();
        assert_eq!(kinds, ["key", "text", "move", "down", "up", "key"]);
        assert!(script.needs_snapshot(false).is_err());
        assert!(script.needs_snapshot(true).is_ok());
        assert!(Script::default().needs_snapshot(false).is_ok());
    }

    #[test]
    fn scripted_input_is_refused_on_a_screen_without_demo_data() {
        let mut script = Script::default();
        assert!(script.arg("--click=1,2").unwrap());
        let shot = |snapshot, demo| Shot { snapshot, demo };
        let err = script.needs_snapshot(shot(true, false)).unwrap_err();
        assert_eq!(err, NEEDS_DEMO);
        assert!(script.needs_snapshot(shot(true, true)).is_ok());
        let err = script.needs_snapshot(shot(false, true)).unwrap_err();
        assert!(err.contains("--snapshot"), "{err}");
        // No script: a live snapshot is fine.
        assert!(Script::default().needs_snapshot(shot(true, false)).is_ok());
    }
}
