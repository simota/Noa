//! What a person pastes or drops into a pane of another device is stored
//! there first, and what they type meanwhile waits behind it
//! (`docs/specs/remote-control.md` §6.2).

mod courier;
#[cfg(test)]
mod tests;

use std::collections::VecDeque;
use std::path::PathBuf;

use winit::keyboard::PhysicalKey;

use self::courier::{Cargo, CopiedImage, Stop, Turn, TurnWhenSet};
pub(super) use self::courier::{Content, HostClipboards, HostRoute};
use super::input_ops::CLIPBOARD_READ_ARM_DELAY;
use super::*;

const SLOW_AFTER: Duration = Duration::from_millis(500);
const ROOM_RETRY: Duration = Duration::from_millis(5);
const CTRL_C: u8 = 0x03;
const CTRL_V: u8 = 0x16;
const ESCAPE: u8 = 0x1b;

type Report = Arc<dyn Fn(u64, Result<Vec<String>, String>) + Send + Sync>;

trait PaneThere {
    fn attached_as(&self) -> Option<u64>;
    fn has_room_for(&self, length: usize) -> bool;
    fn write(&mut self, bytes: Vec<u8>, until_read: Option<Turn>);
    fn asks_before_pasting(&mut self, text: &str) -> bool;
    fn begin_paste(&mut self, text: &str) -> Option<Vec<u8>>;
    fn copied_image(&mut self) -> Option<Vec<u8>>;
    fn tell(&mut self, notice: String);
}

struct Errand {
    route: HostRoute,
    cargo: Cargo,
    then: Then,
    report: Report,
}

enum Then {
    PastePaths,
    Press(Vec<u8>, TurnWhenSet),
}

impl Errand {
    fn paste(route: HostRoute, contents: Vec<Content>, report: Report) -> Self {
        Self {
            route,
            cargo: Cargo::Contents(contents),
            then: Then::PastePaths,
            report,
        }
    }

    fn press_ctrl_v(route: HostRoute, key: Vec<u8>, image: CopiedImage, report: Report) -> Self {
        let turn = TurnWhenSet::default();
        Self {
            route,
            cargo: Cargo::Clipboard(image, Arc::clone(&turn)),
            then: Then::Press(key, turn),
            report,
        }
    }

    fn slow_notice(&self) -> String {
        let what = match &self.cargo {
            Cargo::Contents(contents) => match &contents[..] {
                [content] => content.name(),
                several => format!("{} files", several.len()),
            },
            Cargo::Clipboard(..) => "the copied image".to_owned(),
        };
        format!("Sending {what} to {}. Esc stops it.", self.route.device)
    }
}

enum Waiting {
    Input(Vec<u8>, Option<Turn>),
    Errand(Errand),
}

enum UnderWay {
    Transfer(Transfer),
    Question,
}

struct Transfer {
    id: u64,
    then: Then,
    notice_due: Option<(Instant, String)>,
    _stop: StopWhenDropped,
}

struct StopWhenDropped(Arc<Stop>);

impl Drop for StopWhenDropped {
    fn drop(&mut self) {
        self.0.stop();
    }
}

#[derive(Default)]
pub(super) struct Outbox {
    newest_id: u64,
    attached_as: Option<u64>,
    under_way: Option<UnderWay>,
    waiting: VecDeque<Waiting>,
}

impl Outbox {
    fn is_busy(&self) -> bool {
        self.under_way.is_some() || !self.waiting.is_empty()
    }

    fn waits_for_room(&self) -> bool {
        self.under_way.is_none() && !self.waiting.is_empty()
    }

    fn has_a_transfer(&self) -> bool {
        let mut waiting = self.waiting.iter();
        self.under_way.is_some() || waiting.any(|next| matches!(next, Waiting::Errand(_)))
    }

    fn waiting_copy_of(&self, change: i64) -> Option<Arc<Vec<u8>>> {
        self.waiting.iter().find_map(|next| match next {
            Waiting::Errand(Errand {
                cargo: Cargo::Clipboard(image, _),
                ..
            }) if image.change == change => image.png.clone(),
            _ => None,
        })
    }

    pub(super) fn stop(&mut self) {
        self.under_way = None;
        self.waiting.clear();
    }

    /// Input never reaches a later attachment than the one it was typed for
    /// (`docs/specs/remote-control.md` §4.5).
    fn holds_for(&mut self, pane: &mut dyn PaneThere) -> bool {
        if !self.is_busy() {
            return false;
        }
        let is_still_attached = pane.attached_as() == self.attached_as;
        if !is_still_attached {
            pane.tell(if self.has_a_transfer() {
                nothing_pasted("the connection was lost.")
            } else {
                "The connection was lost before all input was sent.".to_owned()
            });
            self.stop();
        }
        is_still_attached
    }

    fn type_in(&mut self, bytes: Vec<u8>, pane: &mut dyn PaneThere) {
        if !self.holds_for(pane) {
            pane.write(bytes, None);
        } else {
            self.waiting.push_back(Waiting::Input(bytes, None));
        }
    }

    fn press(&mut self, key: Option<u8>, bytes: Vec<u8>, pane: &mut dyn PaneThere) -> bool {
        let ends_the_transfer = self.has_a_transfer() && matches!(key, Some(CTRL_C | ESCAPE));
        if ends_the_transfer {
            self.stop();
        }
        let is_used_up = ends_the_transfer && key == Some(ESCAPE);
        if !is_used_up {
            self.type_in(bytes, pane);
        }
        is_used_up
    }

    fn press_ctrl_v(
        &mut self,
        route: HostRoute,
        key: Vec<u8>,
        change: i64,
        report: Report,
        pane: &mut dyn PaneThere,
    ) {
        if !self.holds_for(pane)
            && let Some(turn) = route.clipboard.turn_if_it_shows(change)
        {
            return pane.write(key, Some(turn));
        }
        let waiting = self.waiting_copy_of(change);
        let png = waiting.or_else(|| pane.copied_image().map(Arc::new));
        let image = CopiedImage { change, png };
        self.send(Errand::press_ctrl_v(route, key, image, report), pane);
    }

    fn send(&mut self, errand: Errand, pane: &mut dyn PaneThere) {
        if self.holds_for(pane) {
            self.waiting.push_back(Waiting::Errand(errand));
            return;
        }
        self.attached_as = pane.attached_as();
        if self.attached_as.is_some() {
            self.start(errand);
        } else {
            pane.tell(nothing_pasted(&errand.route.is_away()));
        }
    }

    fn start(&mut self, errand: Errand) {
        self.newest_id += 1;
        let id = self.newest_id;
        let stop = Arc::<Stop>::default();
        let notice_due = Some((Instant::now() + SLOW_AFTER, errand.slow_notice()));
        self.under_way = Some(UnderWay::Transfer(Transfer {
            id,
            then: errand.then,
            notice_due,
            _stop: StopWhenDropped(Arc::clone(&stop)),
        }));
        let (route, cargo, report) = (errand.route, errand.cargo, errand.report);
        std::thread::spawn(move || report(id, route.deliver(cargo, &stop)));
    }

    fn hear(&mut self, id: u64, outcome: Result<Vec<String>, String>, pane: &mut dyn PaneThere) {
        let is_awaited =
            matches!(&self.under_way, Some(UnderWay::Transfer(transfer)) if transfer.id == id);
        if !is_awaited || !self.holds_for(pane) {
            return;
        }
        let Some(UnderWay::Transfer(transfer)) = self.under_way.take() else {
            return;
        };
        match (outcome, transfer.then) {
            (Ok(paths), Then::PastePaths) => {
                let paths: Vec<PathBuf> = paths.into_iter().map(PathBuf::from).collect();
                let text = clipboard::file_urls_to_paste_string(&paths);
                if pane.asks_before_pasting(&text) {
                    self.under_way = Some(UnderWay::Question);
                    return;
                }
                self.put_first(pane.begin_paste(&text));
            }
            (Ok(_), Then::Press(key, turn)) => {
                let turn = turn.lock().take();
                self.waiting.push_front(Waiting::Input(key, turn));
            }
            (Err(reason), _) => pane.tell(nothing_pasted(&reason)),
        }
        self.go_on(pane);
    }

    fn hear_answer(&mut self, agreed: Option<&str>, pane: &mut dyn PaneThere) -> bool {
        if !matches!(self.under_way, Some(UnderWay::Question)) {
            return false;
        }
        if self.holds_for(pane) {
            self.under_way = None;
            if let Some(text) = agreed {
                self.put_first(pane.begin_paste(text));
            }
            self.go_on(pane);
        }
        true
    }

    fn put_first(&mut self, input: Option<Vec<u8>>) {
        if let Some(bytes) = input {
            self.waiting.push_front(Waiting::Input(bytes, None));
        }
    }

    fn go_on(&mut self, pane: &mut dyn PaneThere) {
        while self.waits_for_room() && self.holds_for(pane) {
            if let Some(Waiting::Input(bytes, _)) = self.waiting.front()
                && !pane.has_room_for(bytes.len())
            {
                return;
            }
            match self.waiting.pop_front() {
                Some(Waiting::Input(bytes, until_read)) => pane.write(bytes, until_read),
                Some(Waiting::Errand(errand)) => self.start(errand),
                None => return,
            }
        }
    }

    fn take_notice(&mut self, now: Instant) -> Option<String> {
        let Some(UnderWay::Transfer(transfer)) = &mut self.under_way else {
            return None;
        };
        let notice = transfer.notice_due.take_if(|(due, _)| *due <= now);
        notice.map(|(_, notice)| notice)
    }

    fn next_notice(&self) -> Option<Instant> {
        match &self.under_way {
            Some(UnderWay::Transfer(transfer)) => transfer.notice_due.as_ref().map(|(due, _)| *due),
            _ => None,
        }
    }
}

fn nothing_pasted(reason: &str) -> String {
    let reason: String = reason.chars().filter(|char| !char.is_control()).collect();
    format!("Nothing was pasted: {reason}")
}

pub(super) fn byte_of_key(
    sent: &[u8],
    modifiers: ModifiersState,
    encode_plainly: impl FnOnce() -> Option<Vec<u8>>,
) -> Option<u8> {
    if let [byte] = sent {
        return Some(*byte);
    }
    let is_plain = ModifiersState::CONTROL.contains(modifiers);
    let plain = is_plain.then(encode_plainly).flatten()?;
    <[u8; 1]>::try_from(plain).ok().map(|[byte]| byte)
}

impl Surface {
    pub(super) fn outbox(&mut self) -> Option<&mut Outbox> {
        match &mut self.transport {
            SurfaceTransport::Local(_) => None,
            SurfaceTransport::Remote(remote) => remote.outbox.as_deref_mut(),
        }
    }
}

struct PaneOfApp<'a> {
    app: &'a mut App,
    window_id: WindowId,
    pane_id: PaneId,
}

impl PaneThere for PaneOfApp<'_> {
    fn attached_as(&self) -> Option<u64> {
        let connection = self.app.remote_connection(self.window_id, self.pane_id)?;
        connection.attached_as()
    }

    fn has_room_for(&self, length: usize) -> bool {
        let connection = self.app.remote_connection(self.window_id, self.pane_id);
        connection.is_none_or(|connection| connection.has_room_for(length))
    }

    fn write(&mut self, bytes: Vec<u8>, until_read: Option<Turn>) {
        if ime_trace_enabled() {
            eprintln!("[ime-trace] pty write: {}", ime_trace_text(&bytes));
        }
        let connection = self.app.remote_connection(self.window_id, self.pane_id);
        let held = until_read.map(|turn| Box::new(turn) as _);
        if !connection.is_some_and(|connection| connection.send_input_holding(bytes, held)) {
            log::warn!("dropping input: the pane is not attached");
        }
    }

    fn asks_before_pasting(&mut self, text: &str) -> bool {
        let asks = self
            .app
            .must_ask_to_paste(self.window_id, self.pane_id, text);
        if asks {
            self.app.ask_to_paste(
                self.window_id,
                self.window_id,
                self.pane_id,
                text.to_owned(),
                false,
                Some(Instant::now() + CLIPBOARD_READ_ARM_DELAY),
            );
        }
        asks
    }

    fn begin_paste(&mut self, text: &str) -> Option<Vec<u8>> {
        self.app
            .begin_paste(self.window_id, self.pane_id, text, false)
    }

    fn copied_image(&mut self) -> Option<Vec<u8>> {
        self.app.clipboard.image()
    }

    fn tell(&mut self, notice: String) {
        self.app.show_error_toast(notice);
    }
}

impl App {
    fn outbox(&mut self, window_id: WindowId, pane_id: PaneId) -> Option<&mut Outbox> {
        let state = self.windows.get_mut(&window_id)?;
        state.surfaces.get_mut(&pane_id)?.outbox()
    }

    fn with_outbox<R>(
        &mut self,
        window_id: WindowId,
        pane_id: PaneId,
        act: impl FnOnce(&mut Outbox, &mut dyn PaneThere) -> R,
    ) -> Option<R> {
        let mut outbox = std::mem::take(self.outbox(window_id, pane_id)?);
        let mut pane = PaneOfApp {
            app: self,
            window_id,
            pane_id,
        };
        let done = act(&mut outbox, &mut pane);
        if let Some(place) = self.outbox(window_id, pane_id) {
            *place = outbox;
        }
        Some(done)
    }

    pub(super) fn type_into_pane(&mut self, window_id: WindowId, pane_id: PaneId, bytes: Vec<u8>) {
        if self.holds_input(window_id, pane_id) {
            self.with_outbox(window_id, pane_id, |outbox, pane| {
                outbox.type_in(bytes, pane)
            });
        } else {
            self.write_pane_pty_bytes(window_id, pane_id, bytes);
        }
    }

    pub(super) fn type_key(
        &mut self,
        window_id: WindowId,
        key: PhysicalKey,
        pressed: Option<u8>,
        bytes: Vec<u8>,
    ) {
        let Some(pane_id) = self.windows.get(&window_id).map(|state| state.focused_pane) else {
            return;
        };
        if pressed == Some(CTRL_V) {
            return self.press_ctrl_v(window_id, pane_id, bytes);
        }
        if !self.holds_input(window_id, pane_id) {
            return self.write_pane_pty_bytes(window_id, pane_id, bytes);
        }
        let is_used_up = self.with_outbox(window_id, pane_id, |outbox, pane| {
            outbox.press(pressed, bytes, pane)
        });
        if is_used_up == Some(true) {
            self.held_pane_close_keys.insert(key);
        }
    }

    fn holds_input(&mut self, window_id: WindowId, pane_id: PaneId) -> bool {
        self.outbox(window_id, pane_id)
            .is_some_and(|outbox| outbox.is_busy())
    }

    fn press_ctrl_v(&mut self, window_id: WindowId, pane_id: PaneId, key: Vec<u8>) {
        let route = self.route_to_host(window_id, pane_id);
        let to_send = route.and_then(|route| Some((route, self.clipboard.change_of_lone_image()?)));
        let Some((route, change)) = to_send else {
            return self.type_into_pane(window_id, pane_id, key);
        };
        let report = self.report_of_transfers(window_id, pane_id);
        self.with_outbox(window_id, pane_id, |outbox, pane| {
            outbox.press_ctrl_v(route, key, change, report, pane)
        });
    }

    pub(super) fn is_pane_of_a_device(&mut self, window_id: WindowId, pane_id: PaneId) -> bool {
        self.outbox(window_id, pane_id).is_some()
    }

    pub(super) fn paste_at_host(
        &mut self,
        window_id: WindowId,
        pane_id: PaneId,
        contents: Vec<Content>,
    ) {
        let Some(route) = self.route_to_host(window_id, pane_id) else {
            return self.show_error_toast(nothing_pasted("the pane is not attached."));
        };
        let report = self.report_of_transfers(window_id, pane_id);
        let errand = Errand::paste(route, contents, report);
        self.with_outbox(window_id, pane_id, |outbox, pane| outbox.send(errand, pane));
    }

    fn route_to_host(&self, window_id: WindowId, pane_id: PaneId) -> Option<HostRoute> {
        let (device, link) = self.remote_connection(window_id, pane_id)?.device()?;
        let clipboard = self.host_clipboards.of(&device);
        Some(HostRoute {
            device,
            link,
            clipboard,
        })
    }

    fn report_of_transfers(&self, window_id: WindowId, pane_id: PaneId) -> Report {
        let proxy = self.proxy.clone();
        Arc::new(move |transfer, outcome| {
            let _ = proxy.send_event(UserEvent::HostTransferEnded {
                window_id,
                pane_id,
                transfer,
                outcome,
            });
        })
    }

    pub(super) fn on_host_transfer_ended(
        &mut self,
        window_id: WindowId,
        pane_id: PaneId,
        transfer: u64,
        outcome: Result<Vec<String>, String>,
    ) {
        if let Some(window_id) = self.resolve_pane_window(window_id, pane_id) {
            self.with_outbox(window_id, pane_id, |outbox, pane| {
                outbox.hear(transfer, outcome, pane)
            });
        }
    }

    pub(super) fn answer_about_sent_paths(
        &mut self,
        window_id: WindowId,
        pane_id: PaneId,
        agreed: Option<&str>,
    ) -> bool {
        self.resolve_pane_window(window_id, pane_id)
            .and_then(|window_id| {
                self.with_outbox(window_id, pane_id, |outbox, pane| {
                    outbox.hear_answer(agreed, pane)
                })
            })
            .unwrap_or(false)
    }

    pub(super) fn tick_host_transfers(&mut self) -> Option<Instant> {
        let next_try = self.send_waiting_input();
        let now = Instant::now();
        let mut notices = Vec::new();
        let surfaces = self
            .windows
            .values_mut()
            .flat_map(|state| state.surfaces.values_mut());
        let next = surfaces
            .filter_map(Surface::outbox)
            .filter_map(|outbox| {
                notices.extend(outbox.take_notice(now));
                outbox.next_notice()
            })
            .min();
        for notice in notices {
            self.show_notice_toast(notice);
        }
        next.into_iter().chain(next_try).min()
    }

    fn send_waiting_input(&mut self) -> Option<Instant> {
        let mut waiting = Vec::new();
        for (window_id, state) in &mut self.windows {
            for (pane_id, surface) in &mut state.surfaces {
                if surface
                    .outbox()
                    .is_some_and(|outbox| outbox.waits_for_room())
                {
                    waiting.push((*window_id, *pane_id));
                }
            }
        }
        let mut still_waits = false;
        for (window_id, pane_id) in waiting {
            still_waits |= self.with_outbox(window_id, pane_id, |outbox, pane| {
                outbox.go_on(pane);
                outbox.waits_for_room()
            }) == Some(true);
        }
        still_waits.then(|| Instant::now() + ROOM_RETRY)
    }
}
