#[cfg(test)]
mod tests;

use noa_ipc::IpcError;

use super::applescript::swallow_held_pane_close_key;
use super::*;
use crate::ipc_bridge::IpcActionReply;

#[derive(Clone, Copy)]
pub(super) enum KeyboardOwner<'a> {
    Question(&'a ConfirmAction),
    RemoteUi,
    SendSelectionPicker(&'a [SendSelectionTarget]),
    TabTitlePrompt,
    SearchPrompt,
    CommandPalette,
    ThemeSettings,
    ProcessMonitor,
    SidebarRename(SessionCardId),
    SidebarMenu(SessionCardId),
    CopyMode,
    ContextMenu,
    Overview,
    Composition,
}

#[derive(Clone, Copy)]
pub(super) struct OpenAtHost<'a> {
    owner: KeyboardOwner<'a>,
    shown_in: WindowId,
}

impl OpenAtHost<'_> {
    fn concerns(&self, place: TabPlace) -> bool {
        let is_about_the_tab = match self.owner {
            KeyboardOwner::Question(action) => asks_about(action, place),
            KeyboardOwner::SendSelectionPicker(targets) => {
                targets.iter().any(|target| target.window_id == place.tab)
            }
            KeyboardOwner::SidebarRename(card) | KeyboardOwner::SidebarMenu(card) => {
                card == App::session_card_id(place.tab, card.pane_id)
            }
            KeyboardOwner::RemoteUi
            | KeyboardOwner::TabTitlePrompt
            | KeyboardOwner::SearchPrompt
            | KeyboardOwner::CommandPalette
            | KeyboardOwner::ThemeSettings
            | KeyboardOwner::ProcessMonitor
            | KeyboardOwner::CopyMode
            | KeyboardOwner::ContextMenu
            | KeyboardOwner::Overview
            | KeyboardOwner::Composition => false,
        };
        is_about_the_tab || self.shown_in == place.tab
    }
}

fn asks_about(action: &ConfirmAction, place: TabPlace) -> bool {
    match action {
        ConfirmAction::AttachRemote { window_id, .. }
        | ConfirmAction::RetryDetachedRemote { window_id, .. }
        | ConfirmAction::TakeOverRemote { window_id, .. }
        | ConfirmAction::Paste { window_id, .. }
        | ConfirmAction::ClipboardRead { window_id, .. }
        | ConfirmAction::KittyClipboardRead { window_id, .. }
        | ConfirmAction::KittyClipboardWrite { window_id, .. }
        | ConfirmAction::ClosePane { window_id, .. }
        | ConfirmAction::CloseTab { window_id } => *window_id == place.tab,
        ConfirmAction::CloseWindow { group } => *group == place.group,
        ConfirmAction::ReviewWindows { review, .. } | ConfirmAction::ReviewTab { review, .. } => {
            match review {
                Review::CloseWindow { group } => *group == place.group,
                Review::Quit => true,
            }
        }
        ConfirmAction::Quit => true,
        ConfirmAction::ClipboardWrite { .. } | ConfirmAction::CloseWithdrawn { .. } => false,
    }
}

impl ConfirmAction {
    fn asks_to_close(&self) -> bool {
        matches!(
            self,
            Self::ReviewWindows { .. }
                | Self::ReviewTab { .. }
                | Self::Quit
                | Self::CloseWindow { .. }
                | Self::CloseTab { .. }
                | Self::ClosePane { .. }
        )
    }

    pub(super) fn ignores_key_repeat(&self) -> bool {
        self.asks_to_close()
            || matches!(
                self,
                Self::TakeOverRemote { .. } | Self::CloseWithdrawn { .. }
            )
    }
}

pub(super) fn withdraw_close_question(
    dialog: &mut Option<ConfirmDialogSession>,
    change: &Result<IpcActionReply, IpcError>,
) {
    let is_carried_out = matches!(
        change,
        Ok(IpcActionReply::NewPane(_) | IpcActionReply::LayoutApplied(_))
    );
    if let Some(question) = dialog
        && is_carried_out
        && question.action.asks_to_close()
    {
        question.message = "The windows changed. Close again if you still want to.".to_string();
        question.hint = "Press any key".to_string();
        question.action = ConfirmAction::CloseWithdrawn { goes_to: None };
    }
}

fn notice(
    dialog: &mut Option<ConfirmDialogSession>,
) -> Option<(&mut WindowId, &mut Option<WindowId>)> {
    let session = dialog.as_mut()?;
    match &mut session.action {
        ConfirmAction::CloseWithdrawn { goes_to } => Some((&mut session.window_id, goes_to)),
        _ => None,
    }
}

pub(super) fn notice_follows(
    dialog: &mut Option<ConfirmDialogSession>,
    asked_from: Option<WindowId>,
    brought_front: Option<WindowId>,
) {
    if let Some((shown_in, goes_to)) = notice(dialog)
        && (asked_from == Some(*shown_in) || asked_from == *goes_to)
    {
        *goes_to = brought_front;
    }
}

fn notice_arrives(dialog: &mut Option<ConfirmDialogSession>, keyboard_is_in: Option<WindowId>) {
    if let Some((shown_in, goes_to)) = notice(dialog)
        && let Some(arrived) = goes_to.take_if(|tab| Some(*tab) == keyboard_is_in)
    {
        *shown_in = arrived;
    }
}

pub(super) fn notice_takes_shortcut(
    dialog: &mut Option<ConfirmDialogSession>,
    keyboard_is_in: Option<WindowId>,
    held_keys: &mut HashSet<PhysicalKey>,
    key: PhysicalKey,
    repeat: bool,
) -> bool {
    if swallow_held_pane_close_key(held_keys, key, true, repeat) {
        return true;
    }
    let is_taken = notice(dialog).is_some_and(|(tab, _)| Some(*tab) == keyboard_is_in);
    if is_taken && !repeat {
        *dialog = None;
        held_keys.insert(key);
    }
    is_taken
}

impl App {
    pub(super) fn sync_notice(&mut self) {
        notice_arrives(&mut self.confirm_dialog, self.os_focused);
        let shown_in = notice(&mut self.confirm_dialog).map(|(tab, _)| *tab);
        let window = shown_in.and_then(|tab| {
            self.drop_ime_composition(tab);
            Some(self.windows.get(&tab)?.window.clone())
        });
        let now_off = window.as_ref().map(Arc::downgrade).unwrap_or_default();
        let before = std::mem::replace(&mut self.ime_off_for_notice, now_off);
        if !before.ptr_eq(&self.ime_off_for_notice) {
            for changed in before.upgrade().iter().chain(&window) {
                changed.set_ime_allowed(true);
                changed.request_redraw();
            }
        }
        if let Some(window) = window {
            window.set_ime_allowed(false);
        }
    }
}

pub(super) trait KeyboardHost {
    fn open_at_host(&self) -> Vec<OpenAtHost<'_>>;
    fn place_of(&self, tab: WindowId) -> Option<TabPlace>;
}

pub(super) fn move_sessions<H: KeyboardHost, R>(
    host: &mut H,
    tabs: &[WindowId],
    carry_out: impl FnOnce(&mut H) -> Result<R, IpcError>,
) -> Result<R, IpcError> {
    let open = host.open_at_host();
    let is_busy = tabs
        .iter()
        .filter_map(|tab| host.place_of(*tab))
        .any(|place| open.iter().any(|open| open.concerns(place)));
    if is_busy {
        return Err(IpcError::HostBusy);
    }
    drop(open);
    carry_out(host)
}

impl KeyboardHost for App {
    fn open_at_host(&self) -> Vec<OpenAtHost<'_>> {
        use KeyboardOwner as Owner;
        let sessions = [
            self.confirm_dialog
                .as_ref()
                .map(|session| (Owner::Question(&session.action), session.window_id)),
            self.remote_ui
                .as_ref()
                .map(|session| (Owner::RemoteUi, session.window_id)),
            self.send_selection_picker.as_ref().map(|session| {
                let owner = Owner::SendSelectionPicker(&session.targets);
                (owner, session.window_id)
            }),
            self.tab_title_prompt
                .as_ref()
                .map(|session| (Owner::TabTitlePrompt, session.window_id)),
            self.search_prompt
                .as_ref()
                .map(|session| (Owner::SearchPrompt, session.window_id)),
            self.command_palette
                .as_ref()
                .map(|session| (Owner::CommandPalette, session.window_id)),
            self.theme_settings
                .as_ref()
                .map(|session| (Owner::ThemeSettings, session.window_id)),
            self.process_monitor
                .as_ref()
                .map(|session| (Owner::ProcessMonitor, session.window_id)),
            self.sidebar_rename
                .as_ref()
                .map(|session| (Owner::SidebarRename(session.card), session.window_id)),
            self.copy_mode
                .as_ref()
                .map(|session| (Owner::CopyMode, session.window_id)),
            self.context_menu
                .as_ref()
                .map(|session| (Owner::ContextMenu, session.window_id)),
            self.overview_host()
                .filter(|host| self.overview_active_for(*host))
                .map(|host| (Owner::Overview, host)),
        ];
        let sidebar_menus = self
            .windows
            .iter()
            .filter_map(|(tab, state)| Some((Owner::SidebarMenu(state.sidebar_menu?), *tab)));
        let compositions = self
            .windows
            .iter()
            .filter(|(_, state)| {
                let mut surfaces = state.surfaces.values();
                surfaces.any(|surface| surface.ime_state.preedit_active())
            })
            .map(|(tab, _)| (Owner::Composition, *tab));
        sessions
            .into_iter()
            .flatten()
            .chain(sidebar_menus)
            .chain(compositions)
            .map(|(owner, shown_in)| OpenAtHost { owner, shown_in })
            .collect()
    }

    fn place_of(&self, tab: WindowId) -> Option<TabPlace> {
        let group = self.windows.get(&tab)?.group;
        Some(TabPlace { tab, group })
    }
}
