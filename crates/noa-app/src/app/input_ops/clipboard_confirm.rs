use super::super::*;
use crate::app::host_transfers::Content;

impl App {
    pub(in crate::app) fn copy_selection_to_clipboard(&mut self) {
        let Some((window_id, pane_id)) = self.resolve_pane_command_target(AppCommand::Copy) else {
            return;
        };
        let Some((selected_text, copy_bytes)) = self
            .windows
            .get(&window_id)
            .and_then(|state| state.surfaces.get(&pane_id))
            .map(|surface| {
                let terminal = surface.terminal.lock();
                (
                    terminal.active().selection_snapshot(),
                    application_copy_bytes(&terminal),
                )
            })
        else {
            return;
        };
        if let Some(bytes) = copy_bytes {
            // Native menu accelerators reach this path without a winit key
            // press. Send a complete gesture, including a negotiated release.
            self.mark_pane_user_input(window_id, pane_id);
            self.type_into_pane(window_id, pane_id, bytes);
        } else if let Some(snapshot) = selected_text {
            self.copy_snapshot(snapshot, noa_config::CopyOnSelect::Clipboard);
        }
    }

    pub(in crate::app) fn copy_snapshot(
        &mut self,
        snapshot: noa_grid::SelectionSnapshot,
        target: noa_config::CopyOnSelect,
    ) {
        self.queue_text_work(
            move || snapshot.into_text(),
            move |app, _, text| {
                let Some(text) = text else { return };
                if target.writes_primary()
                    && let Err(err) = app.clipboard.set_primary_text(&text)
                {
                    log::warn!("failed to copy selection to the primary selection: {err}");
                }
                if target.writes_clipboard() {
                    app.write_text_to_clipboard(&text);
                }
            },
        );
    }

    pub(in crate::app) fn write_text_to_clipboard(&mut self, text: &str) {
        if let Err(err) = self.clipboard.set_text(text) {
            log::warn!("failed to copy selection to clipboard: {err}");
        }
    }

    /// Ghostty's `copy-on-select`: a mouse selection finished with a button
    /// release is copied to the PRIMARY selection and/or the system
    /// clipboard without an explicit copy command.
    pub(in crate::app) fn copy_selection_on_select(
        &mut self,
        window_id: WindowId,
        pane_id: PaneId,
    ) {
        let copy_on_select = self.config.copy_on_select;
        if copy_on_select == noa_config::CopyOnSelect::None {
            return;
        }
        let Some(text) = self
            .windows
            .get(&window_id)
            .and_then(|state| state.surfaces.get(&pane_id))
            .and_then(|surface| surface.terminal.lock().active().selection_snapshot())
        else {
            return;
        };
        self.copy_snapshot(text, copy_on_select);
    }

    /// Ghostty's `right-click-action` for a right press with mouse reporting
    /// off. Returns whether the context menu should open. While a modal
    /// owns input the click neither selects, copies nor pastes into the pane
    /// underneath (the menu path keeps its own modal handling).
    pub(in crate::app) fn right_click(&mut self, window_id: WindowId, pane_id: PaneId) -> bool {
        use noa_config::RightClickAction;
        if self.modal_owns_input(window_id) {
            return self.config.right_click_action == RightClickAction::ContextMenu;
        }
        match self.config.right_click_action {
            RightClickAction::Ignore => false,
            RightClickAction::ContextMenu => {
                if self.select_under_right_click(window_id, pane_id) {
                    self.copy_selection_on_select(window_id, pane_id);
                    self.request_window_redraw(window_id);
                }
                true
            }
            RightClickAction::Copy => {
                self.copy_selection_and_clear(window_id, pane_id);
                false
            }
            RightClickAction::CopyOrPaste => {
                if !self.copy_selection_and_clear(window_id, pane_id) {
                    self.paste_clipboard_to_pane(window_id, pane_id);
                }
                false
            }
            RightClickAction::Paste => {
                if let Some(surface) = self
                    .windows
                    .get(&window_id)
                    .and_then(|state| state.surfaces.get(&pane_id))
                {
                    surface.terminal.lock().clear_selection();
                }
                self.request_window_redraw(window_id);
                self.paste_clipboard_to_pane(window_id, pane_id);
                false
            }
        }
    }

    /// `context-menu`'s selection: a right click outside the selection
    /// selects the Cmd-hovered link under it (a single cell for an OSC 8
    /// link, as Ghostty does), else the word. Returns whether it selected.
    fn select_under_right_click(&mut self, window_id: WindowId, pane_id: PaneId) -> bool {
        // Re-derive the link from the live grid: `Surface::hover_link` only
        // re-syncs on pointer/modifier events, so output may have rewritten
        // the row under it since.
        let link = self
            .hover_link_target(window_id)
            .filter(|(link_pane, _)| *link_pane == pane_id)
            .map(|(_, link)| link);
        let Some(surface) = self
            .windows
            .get_mut(&window_id)
            .and_then(|state| state.surfaces.get_mut(&pane_id))
        else {
            return false;
        };
        let Some(cell) = surface.last_mouse_cell else {
            return false;
        };
        let mut terminal = surface.terminal.lock();
        let point = terminal.viewport_point_to_selection_point(cell);
        if terminal
            .active()
            .selection
            .is_some_and(|selection| selection.contains(point))
        {
            return false;
        }
        surface.selection_anchor = None;
        match link {
            Some(HoverLink::Range {
                y_start,
                x_start,
                y_end,
                x_end,
            }) => {
                terminal.set_viewport_selection(
                    Point {
                        x: x_start,
                        y: y_start,
                    },
                    Point { x: x_end, y: y_end },
                );
            }
            Some(HoverLink::Registry(_)) => terminal.set_viewport_selection(cell, cell),
            None => terminal.select_word_at_viewport_point(cell),
        }
        true
    }

    /// Copy the selection to the system clipboard and clear it, as
    /// `right-click-action = copy` does. Returns whether there was one — a
    /// selection of only blanks counts, though it has no text to copy.
    fn copy_selection_and_clear(&mut self, window_id: WindowId, pane_id: PaneId) -> bool {
        let Some(text) = self
            .windows
            .get(&window_id)
            .and_then(|state| state.surfaces.get(&pane_id))
            .and_then(|surface| {
                let mut terminal = surface.terminal.lock();
                let text = terminal.active().selection_snapshot()?;
                terminal.clear_selection();
                Some(text)
            })
        else {
            return false;
        };
        self.copy_snapshot(text, noa_config::CopyOnSelect::Clipboard);
        self.request_window_redraw(window_id);
        true
    }

    /// Ghostty's `middle-click-action` for a middle press with mouse
    /// reporting off. Nothing reaches the pane while a modal owns input.
    pub(in crate::app) fn middle_click(&mut self, window_id: WindowId, pane_id: PaneId) {
        use noa_config::MiddleClickAction;
        if self.modal_owns_input(window_id) {
            return;
        }
        match self.config.middle_click_action {
            // Ghostty only asks for the selection clipboard where the
            // platform has one; macOS has none.
            MiddleClickAction::PrimaryPaste if cfg!(target_os = "macos") => {}
            MiddleClickAction::PrimaryPaste => {
                self.paste_primary_selection_to_pane(window_id, pane_id);
            }
            MiddleClickAction::ClipboardPaste => self.paste_clipboard_to_pane(window_id, pane_id),
            MiddleClickAction::Ignore => {}
        }
    }

    /// A middle click (with mouse reporting off) pastes the PRIMARY
    /// selection, the X11/Wayland convention Ghostty follows.
    pub(in crate::app) fn paste_primary_selection_to_pane(
        &mut self,
        window_id: WindowId,
        pane_id: PaneId,
    ) {
        self.after_pending_text(move |app| {
            let Some(window_id) = app.resolve_pane_window(window_id, pane_id) else {
                return;
            };
            if app.send_kitty_paste_event(
                window_id,
                pane_id,
                noa_grid::kitty_clipboard::ClipboardLocation::Primary,
            ) {
                return;
            }
            match app.clipboard.get_primary_text() {
                Ok(text) if !text.is_empty() => app.paste_text_to_pane(window_id, pane_id, text),
                Ok(_) => {}
                Err(err) => log::warn!("failed to read the primary selection for paste: {err}"),
            }
        });
    }

    pub(in crate::app) fn paste_clipboard_to_pty(&mut self) {
        let Some((window_id, pane_id)) = self.resolve_pane_command_target(AppCommand::Paste) else {
            return;
        };
        self.paste_clipboard_to_pane(window_id, pane_id);
    }

    /// Paste the system clipboard into a specific pane (a mouse paste
    /// targets the clicked pane, not whichever window holds focus).
    pub(in crate::app) fn paste_clipboard_to_pane(&mut self, window_id: WindowId, pane_id: PaneId) {
        self.after_pending_text(move |app| {
            if let Some(window_id) = app.resolve_pane_window(window_id, pane_id) {
                app.paste_system_clipboard_contents(window_id, pane_id);
            }
        });
    }

    fn paste_system_clipboard_contents(&mut self, window_id: WindowId, pane_id: PaneId) {
        if self.send_kitty_paste_event(
            window_id,
            pane_id,
            noa_grid::kitty_clipboard::ClipboardLocation::Standard,
        ) {
            return;
        }
        let mut contents = match self.clipboard.get_paste_contents() {
            Ok(contents) => contents,
            Err(err) => {
                log::warn!("failed to read clipboard for paste: {err}");
                return;
            }
        };
        if self.is_pane_of_a_device(window_id, pane_id) {
            contents = match Content::of_a_paste(contents) {
                Ok(to_send) => return self.paste_at_host(window_id, pane_id, to_send),
                Err(other) => other,
            };
        }
        let text = match contents {
            PasteContents::FileUrls(paths) => clipboard::file_urls_to_paste_string(&paths),
            PasteContents::Image(png_bytes) => match clipboard::write_temp_png(&png_bytes) {
                Ok(path) => clipboard::shell_escape(&path.to_string_lossy()),
                Err(err) => {
                    log::warn!("failed to save pasted image to a temp file: {err}");
                    return;
                }
            },
            PasteContents::Text(text) => text,
            PasteContents::Empty => String::new(),
        };
        self.paste_text_to_pane(window_id, pane_id, text);
    }

    pub(in crate::app) fn paste_file_paths_to_pane(
        &mut self,
        window_id: WindowId,
        pane_id: PaneId,
        paths: &[std::path::PathBuf],
    ) {
        if self.is_pane_of_a_device(window_id, pane_id) {
            let files = paths.iter().cloned().map(Content::File).collect();
            return self.paste_at_host(window_id, pane_id, files);
        }
        let text = clipboard::file_urls_to_paste_string(paths);
        self.paste_text_to_pane(window_id, pane_id, text);
    }

    pub(in crate::app) fn paste_text_to_pane(
        &mut self,
        window_id: WindowId,
        pane_id: PaneId,
        text: String,
    ) {
        self.paste_text_to_pane_with_confirm_window(window_id, window_id, pane_id, text, false);
    }

    pub(in crate::app) fn paste_text_to_pane_with_confirm_window(
        &mut self,
        confirm_window_id: WindowId,
        window_id: WindowId,
        pane_id: PaneId,
        text: String,
        then_enter: bool,
    ) {
        // Paste protection: confirm before sending content that could run a
        // command on its own (a newline), or that tries to break out of
        // bracketed paste. The raw text (not the encoding) is stored on the
        // dialog: encoding is re-derived at confirm time so a mode change
        // while the dialog is open can't produce a stale encoding.
        if self.must_ask_to_paste(window_id, pane_id, &text) {
            self.ask_to_paste(
                confirm_window_id,
                window_id,
                pane_id,
                text,
                then_enter,
                None,
            );
            return;
        }
        self.write_paste_text_to_pane(window_id, pane_id, &text, then_enter);
    }

    pub(in crate::app) fn must_ask_to_paste(
        &self,
        window_id: WindowId,
        pane_id: PaneId,
        text: &str,
    ) -> bool {
        self.config.clipboard_paste_protection
            && input::paste_is_unsafe(text, self.bracketed_paste(window_id, pane_id))
    }

    pub(in crate::app) fn ask_to_paste(
        &mut self,
        confirm_window_id: WindowId,
        window_id: WindowId,
        pane_id: PaneId,
        text: String,
        then_enter: bool,
        armed_at: Option<Instant>,
    ) {
        let lines = text.lines().count().max(1);
        self.open_confirm_dialog_armed(
            confirm_window_id,
            format!("Paste {lines} line(s) of text?"),
            ConfirmAction::Paste {
                window_id,
                pane_id,
                text,
                then_enter,
            },
            armed_at,
        );
    }

    pub(in crate::app) fn write_paste_text_to_pane(
        &mut self,
        window_id: WindowId,
        pane_id: PaneId,
        text: &str,
        then_enter: bool,
    ) {
        if let Some(bytes) = self.begin_paste(window_id, pane_id, text, then_enter) {
            self.type_into_pane(window_id, pane_id, bytes);
        }
    }

    pub(in crate::app) fn begin_paste(
        &mut self,
        window_id: WindowId,
        pane_id: PaneId,
        text: &str,
        then_enter: bool,
    ) -> Option<Vec<u8>> {
        let bracketed_paste = self.bracketed_paste(window_id, pane_id);
        let mut bytes = input::encode_paste(text, bracketed_paste)?;
        // The trailing Enter is appended after the paste encoding — outside
        // the bracketed-paste wrapper, where a newline is inert data — so
        // the pair travels in one queue element and is admitted or dropped
        // atomically. Written separately, a backpressured input queue could
        // drop the large paste yet admit the tiny Enter, executing whatever
        // already sits on the prompt line. It is encoded under the target
        // pane's Kitty flags: a report-all-keys client reads Enter as
        // `CSI 13 u`, not a legacy CR. Skipped entirely when nothing was
        // pasted, for the same run-the-stale-prompt-line reason.
        if then_enter {
            bytes.extend_from_slice(&input::encode_enter_key(
                self.pane_kitty_keyboard_flags(window_id, pane_id),
            ));
        }
        self.take_tab_back(window_id);
        self.mark_pane_paste_input(window_id, pane_id);
        self.snap_pane_viewport_to_bottom(window_id, pane_id);
        Some(bytes)
    }

    /// The target pane's active Kitty keyboard progressive-enhancement flags
    /// (`0` when the pane is gone). Per-pane counterpart of the focused-surface
    /// `App::kitty_keyboard_flags` — the send-selection target need not be the
    /// focused pane.
    fn pane_kitty_keyboard_flags(&self, window_id: WindowId, pane_id: PaneId) -> u8 {
        self.windows
            .get(&window_id)
            .and_then(|state| state.surfaces.get(&pane_id))
            .map(|surface| surface.terminal.lock().kitty_keyboard_flags())
            .unwrap_or(0)
    }

    /// The pane's foreground process name, probed now (`None` for a remote
    /// pane or once its session ended).
    pub(in crate::app) fn pane_foreground_process(
        &self,
        window_id: WindowId,
        pane_id: PaneId,
    ) -> Option<String> {
        self.windows
            .get(&window_id)?
            .surfaces
            .get(&pane_id)?
            .foreground_probe
            .as_ref()?
            .poll()
    }

    pub(in crate::app) fn bracketed_paste(&self, window_id: WindowId, pane_id: PaneId) -> bool {
        self.windows
            .get(&window_id)
            .and_then(|state| state.surfaces.get(&pane_id))
            .map(|surface| surface.terminal.lock().modes.bracketed_paste())
            .unwrap_or(false)
    }

    /// Read the system clipboard and write its OSC 52 base64 reply to the
    /// pane's pty. The reply travels the same route as DA/DSR reports — into
    /// the pty so the requesting program reads it on its input.
    pub(in crate::app) fn fulfill_clipboard_read(
        &mut self,
        window_id: WindowId,
        pane_id: PaneId,
        target: &str,
    ) {
        let text = match self.clipboard.get_text() {
            Ok(text) => text,
            Err(err) => {
                log::warn!("failed to read clipboard for OSC 52 reply: {err}");
                return;
            }
        };
        let reply = Terminal::osc52_read_reply(target, &text);
        self.write_pane_answer(window_id, pane_id, reply);
    }

    /// Raise a confirmation dialog before revealing the clipboard to a program
    /// over OSC 52 (`clipboard-read = ask`). The request comes from terminal
    /// output, so it never displaces a dialog the user is already answering
    /// (it is dropped, i.e. denied) and it ignores keys for
    /// [`CLIPBOARD_READ_ARM_DELAY`] so an Enter typed for the shell can't
    /// confirm it.
    pub(in crate::app) fn prompt_clipboard_read(
        &mut self,
        window_id: WindowId,
        pane_id: PaneId,
        target: String,
    ) {
        if self.confirm_dialog.is_some() {
            log::info!("denying OSC 52 clipboard read: another confirmation is open");
            return;
        }
        self.open_confirm_dialog_armed(
            window_id,
            "A program in this pane wants to read the clipboard. Send it?".to_string(),
            ConfirmAction::ClipboardRead {
                window_id,
                pane_id,
                target,
            },
            Some(Instant::now() + CLIPBOARD_READ_ARM_DELAY),
        );
    }

    pub(in crate::app) fn ask_to_take_over(
        &mut self,
        window_id: WindowId,
        pane_id: PaneId,
        holder: &crate::remote_attach::Holder,
    ) {
        self.open_confirm_dialog_armed(
            window_id,
            format!("Take this pane over from {holder}?"),
            ConfirmAction::TakeOverRemote { window_id, pane_id },
            Some(Instant::now() + CLIPBOARD_READ_ARM_DELAY),
        );
    }

    pub(in crate::app) fn ask_to_close_on_the_device(
        &mut self,
        text: String,
        question: mirror_windows::CloseQuestion,
    ) {
        let tab = question.window_id;
        if self.overview_visible {
            self.hide_tab_overview();
            self.focus_tab(tab);
        } else if self.tab_is_in_front(tab) == Some(false) {
            self.focus_tab(tab);
        }
        self.open_confirm_dialog_armed(
            tab,
            text,
            ConfirmAction::CloseOnDevice { question },
            Some(Instant::now() + CLIPBOARD_READ_ARM_DELAY),
        );
    }

    /// Open the single app-wide confirmation dialog bound to `window_id`. Any
    /// existing dialog is replaced (the newest request wins).
    pub(in crate::app) fn open_confirm_dialog(
        &mut self,
        window_id: WindowId,
        message: String,
        action: ConfirmAction,
    ) {
        self.open_confirm_dialog_armed(window_id, message, action, None);
    }

    fn open_confirm_dialog_armed(
        &mut self,
        window_id: WindowId,
        message: String,
        action: ConfirmAction,
        armed_at: Option<Instant>,
    ) {
        self.open_confirm_dialog_with_hint(
            window_id,
            message,
            "Enter: confirm    Esc: cancel".to_string(),
            action,
            armed_at,
        );
    }

    pub(in crate::app) fn open_confirm_dialog_with_hint(
        &mut self,
        window_id: WindowId,
        message: String,
        hint: String,
        action: ConfirmAction,
        armed_at: Option<Instant>,
    ) {
        self.end_copy_mode_for_window(window_id);
        // A replaced dialog's request still gets its answer, and its window
        // drops the card (it may be another window).
        if let Some(replaced) = self.confirm_dialog.take() {
            self.request_window_redraw(replaced.window_id);
            self.cancel_confirm_action(replaced.action);
        }
        self.confirm_dialog = Some(ConfirmDialogSession {
            window_id,
            message,
            hint,
            action,
            armed_at,
        });
        self.request_window_redraw(window_id);
    }

    /// Ask before applying an OSC 52 write (`clipboard-write = ask`). Raised
    /// by terminal output, so like a read it never displaces an open dialog
    /// (the write is dropped) and ignores keys for a moment.
    pub(in crate::app) fn prompt_clipboard_write(&mut self, window_id: WindowId, text: String) {
        if self.confirm_dialog.is_some() {
            log::info!("dropping OSC 52 clipboard write: another confirmation is open");
            return;
        }
        let mut preview: String = text.chars().take(80).collect();
        if preview.len() < text.len() {
            preview.push('…');
        }
        self.open_confirm_dialog_armed(
            window_id,
            format!("A program in this pane wants to write to the clipboard: {preview:?}. Allow?"),
            ConfirmAction::ClipboardWrite { text },
            Some(Instant::now() + CLIPBOARD_READ_ARM_DELAY),
        );
    }

    /// Keystroke routing for the modal confirmation dialog. Enter (or `y`)
    /// confirms and runs the deferred action; `a` also remembers it when the
    /// dialog offers that (an OSC 5522 request with a password); Escape (or
    /// `n`) cancels; every other key is swallowed.
    pub(in crate::app) fn handle_confirm_dialog_key(
        &mut self,
        event_loop: &ActiveEventLoop,
        window_id: WindowId,
        event: &KeyEvent,
    ) {
        // Prompts that end sessions: a held key's repeat must not answer the
        // next prompt the previous press just opened ("Review Windows" opens
        // one prompt from another, and falls back to the plain quit or
        // close prompt).
        if event.repeat
            && self
                .confirm_dialog
                .as_ref()
                .is_some_and(|session| needs_a_new_key_press(&session.action))
        {
            return;
        }
        // "Review Windows": a bare `T` skips the review and ends every tab
        // now. Not with Ctrl/Alt/Cmd, so a shortcut like `ctrl+shift+t`
        // pressed into the prompt does not.
        if let Key::Character(s) = &event.logical_key
            && s.eq_ignore_ascii_case("t")
            && !(self.modifiers.control_key()
                || self.modifiers.alt_key()
                || self.modifiers.super_key())
            && let Some(session) = self
                .confirm_dialog
                .take_if(|session| matches!(session.action, ConfirmAction::ReviewWindows { .. }))
        {
            if let ConfirmAction::ReviewWindows { review, .. } = session.action {
                self.end_reviewed_tabs(event_loop, review);
            }
            self.request_window_redraw(window_id);
            return;
        }
        let Some((confirm, remember)) = self
            .confirm_dialog
            .as_ref()
            .and_then(|session| session.action.answer_to(&event.logical_key))
        else {
            return;
        };
        if confirm
            && let Some(session) = &self.confirm_dialog
            && !confirm_dialog_armed(session.armed_at, Instant::now())
        {
            return;
        }
        let Some(session) = self.confirm_dialog.take() else {
            return;
        };
        let confirm = confirm && !session.action.is_denied_by(&self.config);
        if confirm && remember {
            self.confirm_kitty_clipboard(session.action, true);
        } else if confirm {
            self.run_confirm_action(event_loop, session.action);
        } else {
            self.cancel_confirm_action(session.action);
        }
        self.request_window_redraw(window_id);
    }

    pub(in crate::app) fn run_confirm_action(
        &mut self,
        event_loop: &ActiveEventLoop,
        action: ConfirmAction,
    ) {
        match action {
            ConfirmAction::AttachRemote {
                window_id,
                endpoint,
            } => self.confirm_remote_warning(window_id, endpoint),
            ConfirmAction::RetryDetachedRemote {
                window_id,
                pane_id,
                endpoint,
            } => self.confirm_detached_remote_retry(window_id, pane_id, endpoint),
            ConfirmAction::TakeOverRemote { window_id, pane_id } => {
                self.take_over_pane(window_id, pane_id)
            }
            ConfirmAction::Paste {
                window_id,
                pane_id,
                text,
                then_enter,
            } => {
                if !self.answer_about_sent_paths(window_id, pane_id, Some(&text)) {
                    self.write_paste_text_to_pane(window_id, pane_id, &text, then_enter);
                }
            }
            ConfirmAction::ClipboardRead {
                window_id,
                pane_id,
                target,
            } => self.fulfill_clipboard_read(window_id, pane_id, &target),
            action @ (ConfirmAction::KittyClipboardRead { .. }
            | ConfirmAction::KittyClipboardWrite { .. }) => {
                self.confirm_kitty_clipboard(action, false)
            }
            ConfirmAction::ClipboardWrite { text } => self.write_text_to_clipboard(&text),
            ConfirmAction::ClosePane { window_id, pane_id } => {
                self.close_pane(event_loop, window_id, pane_id, HostFocus::Follows)
            }
            ConfirmAction::CloseTab { window_id } => {
                self.close_tab(event_loop, window_id, HostFocus::Follows)
            }
            ConfirmAction::CloseOnDevice { question } => {
                self.close_on_the_device_as_agreed(question)
            }
            ConfirmAction::CloseWindow { group } => self.close_group(event_loop, group),
            ConfirmAction::Quit => event_loop.exit(),
            ConfirmAction::ReviewWindows { review, tabs } => {
                self.start_review(event_loop, review, tabs)
            }
            ConfirmAction::ReviewTab {
                review,
                tab,
                rest,
                accepted,
            } => self.accept_reviewed_tab(event_loop, review, tab, rest, accepted),
        }
    }
}

impl ConfirmAction {
    pub(in crate::app) fn answer_to(&self, key: &Key) -> Option<(bool, bool)> {
        match key {
            Key::Named(NamedKey::Enter) => Some((true, false)),
            Key::Named(NamedKey::Escape) => Some((false, false)),
            Key::Character(s) if s.eq_ignore_ascii_case("y") => Some((true, false)),
            Key::Character(s) if s.eq_ignore_ascii_case("n") => Some((false, false)),
            Key::Character(s) if s.eq_ignore_ascii_case("a") => {
                confirm_action_can_remember(self).then_some((true, true))
            }
            _ => None,
        }
    }

    fn is_denied_by(&self, config: &AppConfig) -> bool {
        let access = match self {
            Self::ClipboardRead { .. } | Self::KittyClipboardRead { .. } => config.clipboard_read,
            Self::ClipboardWrite { .. } | Self::KittyClipboardWrite { .. } => {
                config.clipboard_write
            }
            _ => return false,
        };
        access == noa_config::ClipboardAccess::Deny
    }
}

fn needs_a_new_key_press(action: &ConfirmAction) -> bool {
    action.asks_to_close() || matches!(action, ConfirmAction::TakeOverRemote { .. })
}

/// Whether the dialog offers "allow and remember": an OSC 5522 request that
/// carried a password.
fn confirm_action_can_remember(action: &ConfirmAction) -> bool {
    match action {
        ConfirmAction::KittyClipboardRead { read, .. } => !read.pw.is_empty(),
        ConfirmAction::KittyClipboardWrite { write, .. } => !write.pw.is_empty(),
        _ => false,
    }
}

fn application_copy_bytes(terminal: &noa_grid::Terminal) -> Option<Vec<u8>> {
    let flags = terminal.kitty_keyboard_flags();
    if !terminal.active_is_alt || flags == 0 || terminal.active().has_selected_text() {
        return None;
    }
    let key = winit::keyboard::Key::Character("c".into());
    let encode = |pressed| {
        input::encode_key_with_modes(
            &key,
            Some(&key),
            None,
            None,
            winit::keyboard::ModifiersState::SUPER,
            false,
            false,
            false,
            flags,
            false,
            false,
            pressed,
            false,
        )
    };
    let mut bytes = encode(true)?;
    if let Some(release) = encode(false) {
        bytes.extend(release);
    }
    Some(bytes)
}

/// How long an output-raised clipboard-read prompt ignores confirm keys.
pub(in crate::app) const CLIPBOARD_READ_ARM_DELAY: Duration = Duration::from_millis(600);

/// Whether a confirm key may answer a dialog armed at `armed_at`. Cancel keys
/// are always honoured; only confirmation waits for the dialog to arm.
fn confirm_dialog_armed(armed_at: Option<Instant>, now: Instant) -> bool {
    armed_at.is_none_or(|armed_at| now >= armed_at)
}

#[cfg(test)]
mod confirm_tests {
    use super::*;

    #[test]
    fn a_held_key_never_answers_the_question_it_opened() {
        let window_id = WindowId::from(1);
        let pane_id = PaneId::new(1);
        assert!(needs_a_new_key_press(&ConfirmAction::TakeOverRemote {
            window_id,
            pane_id,
        }));
        assert!(needs_a_new_key_press(&ConfirmAction::ClosePane {
            window_id,
            pane_id,
        }));
        assert!(!needs_a_new_key_press(&ConfirmAction::ClipboardWrite {
            text: String::new(),
        }));
    }

    #[test]
    fn a_question_about_the_clipboard_is_void_once_the_settings_deny_it() {
        use noa_config::ClipboardAccess::{Allow, Ask, Deny};
        use noa_grid::kitty_clipboard::KittyClipboardRequest;
        let window_id = WindowId::from(1);
        let pane_id = PaneId::new(1);
        let kitty = |packets: &[u8]| {
            let mut terminal = Terminal::new(GridSize::new(80, 24));
            noa_vt::Stream::new().feed(packets, &mut terminal);
            terminal.take_pending_kitty_clipboard().remove(0)
        };
        let KittyClipboardRequest::Read(read) = kitty(b"\x1b]5522;type=read;Lg==\x07") else {
            panic!("no read");
        };
        let KittyClipboardRequest::Write(write) =
            kitty(b"\x1b]5522;type=write\x07\x1b]5522;type=wdata\x07")
        else {
            panic!("no write");
        };
        let reads = [
            ConfirmAction::ClipboardRead {
                window_id,
                pane_id,
                target: "c".to_owned(),
            },
            ConfirmAction::KittyClipboardRead {
                window_id,
                pane_id,
                read,
                listing: Vec::new(),
                data: Vec::new(),
            },
        ];
        let writes = [
            ConfirmAction::ClipboardWrite {
                text: "hi".to_owned(),
            },
            ConfirmAction::KittyClipboardWrite {
                window_id,
                pane_id,
                write,
            },
        ];
        let startup = noa_config::StartupConfig::default();
        let mut config = AppConfig::from_startup(startup, false, Default::default());
        for (read, write) in [(Ask, Ask), (Deny, Ask), (Ask, Deny), (Allow, Deny)] {
            config.clipboard_read = read;
            config.clipboard_write = write;
            for question in &reads {
                assert_eq!(question.is_denied_by(&config), read == Deny);
            }
            for question in &writes {
                assert_eq!(question.is_denied_by(&config), write == Deny);
            }
            assert!(!ConfirmAction::Quit.is_denied_by(&config));
        }
    }

    #[test]
    fn output_raised_dialog_ignores_confirm_keys_until_armed() {
        let opened = Instant::now();
        let armed_at = Some(opened + CLIPBOARD_READ_ARM_DELAY);
        assert!(!confirm_dialog_armed(armed_at, opened));
        assert!(!confirm_dialog_armed(
            armed_at,
            opened + CLIPBOARD_READ_ARM_DELAY - Duration::from_millis(1)
        ));
        assert!(confirm_dialog_armed(
            armed_at,
            opened + CLIPBOARD_READ_ARM_DELAY
        ));
        assert!(confirm_dialog_armed(None, opened));
    }
}

#[cfg(test)]
mod copy_tests {
    use super::*;

    #[test]
    fn copy_is_forwarded_only_to_negotiated_fullscreen_apps() {
        let mut t = noa_grid::Terminal::new(noa_core::GridSize::new(80, 24));
        let mut stream = noa_vt::Stream::new();
        assert_eq!(application_copy_bytes(&t), None);
        stream.feed(b"\x1b[>1u", &mut t);
        assert_eq!(application_copy_bytes(&t), None);
        stream.feed(b"\x1b[?1049h", &mut t);
        assert_eq!(application_copy_bytes(&t), None);
        stream.feed(b"\x1b[>1u", &mut t);
        assert_eq!(application_copy_bytes(&t), Some(b"\x1b[99;9u".to_vec()));
        stream.feed(b"selected", &mut t);
        t.set_viewport_selection(
            noa_core::Point { x: 0, y: 0 },
            noa_core::Point { x: 2, y: 0 },
        );
        assert!(t.selected_text().is_some());
        assert_eq!(application_copy_bytes(&t), None);
        t.clear_selection();
        stream.feed(b"\x1b[>3u", &mut t);
        assert_eq!(
            application_copy_bytes(&t),
            Some(b"\x1b[99;9u\x1b[99;9:3u".to_vec())
        );
        stream.feed(b"\x1b[?1049l", &mut t);
        assert_eq!(application_copy_bytes(&t), None);
    }
}
