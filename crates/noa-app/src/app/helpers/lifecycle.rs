//! Pane io-thread shutdown, running-program counting, close-confirm text.

use super::*;

pub(crate) fn shutdown_pane_io_threads<'a>(surfaces: impl IntoIterator<Item = &'a mut Surface>) {
    for surface in surfaces {
        surface.shutdown();
    }
}

pub(crate) fn surface_has_running_program(surface: &Surface) -> bool {
    !surface.is_remote() && program_still_running(surface.exited, &surface.terminal.lock())
}

/// Whether a local pane's program still runs. A pane held open after its
/// process exited (`wait after command`) runs nothing, whatever shell
/// integration last marked — an `exit` typed at the prompt leaves its
/// OSC 133;C command-start as the final mark.
pub(crate) fn program_still_running(exited: bool, terminal: &Terminal) -> bool {
    !exited && terminal.has_running_program()
}

pub(crate) fn running_program_count<'a>(surfaces: impl IntoIterator<Item = &'a Surface>) -> usize {
    surfaces
        .into_iter()
        .filter(|surface| surface_has_running_program(surface))
        .count()
}

pub(crate) fn close_confirm_message(target: CloseConfirmTarget, running_programs: usize) -> String {
    match target {
        CloseConfirmTarget::Pane => {
            "A program is still running in this pane. Close it?".to_string()
        }
        CloseConfirmTarget::Session => {
            close_confirm_plural(running_programs, "this session", "Close this session?")
        }
        CloseConfirmTarget::Window => {
            close_confirm_plural(running_programs, "this window", "Close this window?")
        }
        CloseConfirmTarget::App => close_confirm_plural(running_programs, "Noa", "Quit Noa?"),
    }
}

pub(crate) fn close_pane_confirm_message(own_program: usize, float_programs: usize) -> String {
    match (own_program, float_programs) {
        (0, 0) => "Close this pane and its floating panes?".to_string(),
        (_, 0) => close_confirm_message(CloseConfirmTarget::Pane, 1),
        _ => close_confirm_plural(
            own_program + float_programs,
            "this pane and its floating panes",
            "Close them?",
        ),
    }
}

pub(crate) fn close_confirm_plural(running_programs: usize, scope: &str, question: &str) -> String {
    if running_programs == 0 {
        return question.to_string();
    }
    if running_programs == 1 {
        format!("A program is still running in {scope}. {question}")
    } else {
        format!("{running_programs} programs are still running in {scope}. {question}")
    }
}

/// Whether ⌘W (`CloseTab`) closes only the focused pane, `focused_is_float`
/// when that pane is a float, in a tab of `pane_count` split panes: a
/// focused float closes alone (floating-panes REQ-012), a split pane closes
/// alone, and the last split pane closes the tab. The menu names the same
/// target.
pub(crate) fn close_targets_pane(focused_is_float: bool, pane_count: usize) -> bool {
    focused_is_float || pane_count > 1
}

pub(crate) fn close_command_names_a_pane(
    in_mirror: bool,
    focused_is_float: bool,
    pane_count: usize,
) -> bool {
    in_mirror || close_targets_pane(focused_is_float, pane_count)
}

pub(crate) fn quits_without_a_question(
    confirm_quit: bool,
    windows_are_mirrors: impl IntoIterator<Item = bool>,
) -> bool {
    !confirm_quit || windows_are_mirrors.into_iter().all(|is_mirror| is_mirror)
}

/// A tab's own panes that close with it, from its panes (`true` for a
/// float) and `closing_floats`, the floats that close along: every split
/// pane, and only those floats (a window float carried to another tab is
/// not lost).
pub(crate) fn panes_closing_with_tab(
    panes: impl IntoIterator<Item = (PaneId, bool)>,
    closing_floats: &[PaneId],
) -> Vec<PaneId> {
    panes
        .into_iter()
        .filter(|(pane, float)| !float || closing_floats.contains(pane))
        .map(|(pane, _)| pane)
        .collect()
}

/// The close-tab confirmation: what stops first, then which tab, so a card
/// cut at its right edge still shows what will be lost. `programs` has one
/// entry per running program that ends, its name when known (a pane whose
/// process name is not resolved yet is `None` and still counts).
pub(crate) fn close_tab_confirm_message(title: &str, programs: &[Option<String>]) -> String {
    let running_programs = programs.len();
    const TITLE_CHARS: usize = 32;
    let mut shown: String = title.chars().take(TITLE_CHARS).collect();
    if title.chars().nth(TITLE_CHARS).is_some() {
        shown.push('\u{2026}');
    }
    let tab = if shown.trim().is_empty() {
        "this tab".to_string()
    } else {
        format!("tab \u{201C}{shown}\u{201D}")
    };
    let mut names: Vec<&str> = Vec::new();
    for name in programs.iter().flatten() {
        if !names.contains(&name.as_str()) {
            names.push(name);
        }
    }
    let stops = match (running_programs, names.as_slice()) {
        (0, _) => return format!("Close {tab}?"),
        (1, [name]) => format!("Stops {name}."),
        (count, [one]) if count > 1 => format!("Stops {one} and {} more.", count - 1),
        (2, [first, second]) => format!("Stops {first} and {second}."),
        (count, [first, second, ..]) => {
            format!("Stops {first}, {second} and {} more.", count - 2)
        }
        (1, _) => "Stops 1 running program.".to_string(),
        (count, _) => format!("Stops {count} running programs."),
    };
    format!("{stops} Close {tab}?")
}
