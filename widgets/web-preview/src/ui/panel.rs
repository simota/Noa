use std::fmt;
use std::path::PathBuf;
use std::sync::Arc;

use noa_gpui_core::{Event, Message, PointerButton, UiTree, WidgetId};
use noa_gpui_text::TextStore;
use web_preview::error::Result;
use web_preview::host_noa::{Cargo, Errand, HostNoa, name_of};
use web_preview::model::{
    Annotation, Appearance, Connection, ConsoleEntry, ElementInfo, Feedback, FrameMeta,
    FrozenFrame, NetworkEntry, PromptDraft, ResponseBody, SessionView, Target,
};
use web_preview::proposal::Trial;
use web_preview::steps::Steps;
use web_preview::wire::{InputEvent, Request};

use super::toolbar::has_a_page;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Mode {
    Browse,
    Annotate,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Side {
    Before,
    Chosen,
    After,
}

/// The body of the response on show, and nothing of it once another is chosen.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct BodyOnShow {
    pub seq: u64,
    /// Whether the request had ended when it was asked for. If not, it is asked for again.
    pub is_finished: bool,
    /// None until its answer is here.
    pub read: Option<Result<ResponseBody>>,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct FarHost {
    pub name: String,
    pub noa: Option<HostNoa>,
}

impl FarHost {
    pub fn reached_by(name: String, noa: Option<PathBuf>) -> Self {
        let noa = noa.map(|file| HostNoa::new(name.clone(), file));
        Self { name, noa }
    }
}

impl fmt::Display for FarHost {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.name)
    }
}

pub(crate) struct Carried {
    pub request: Request,
    pub errand: Errand,
    pub from: Option<SessionView>,
}

impl Carried {
    pub fn is_still_for(&self, page: Option<&SessionView>) -> bool {
        let has_a_place = matches!(self.request.inside(), Request::Input { .. });
        let taker = |view: &SessionView| {
            let mut size = view.viewport;
            size.custom = false;
            let looks = (size, view.appearance, view.trial.clone());
            let replaying = view.steps.and_then(|steps| steps.replaying);
            let drawn = has_a_place.then_some((view.live, looks, replaying));
            (view.tab, view.now.map(|now| now.documents), drawn)
        };
        self.from.as_ref().map(taker) == page.map(taker)
    }

    pub fn files(&self) -> Option<String> {
        let Cargo::Files(files) = Cargo::of(&self.request)? else {
            return None;
        };
        let (first, others) = files.split_first()?;
        Some(match others.len() {
            0 => format!("{} ", name_of(first)),
            others => format!("{} ほか {others} 件", name_of(first)),
        })
    }
}

pub(crate) struct UiState {
    pub far_host: Option<FarHost>,
    pub carried: Option<Carried>,
    pub view: Option<SessionView>,
    pub lost: Option<String>,
    pub mode: Mode,
    pub demo: bool,
    /// Whether this platform can draw a live page into the window. Decided once,
    /// by the surface, so that what is built on it runs and is tested everywhere.
    pub can_show_pages: bool,
    pub console: Vec<ConsoleEntry>,
    pub network: Vec<NetworkEntry>,
    pub body: Option<BodyOnShow>,
    /// The connection that was chosen, until the host has answered.
    pub connecting: Option<Connection>,
    /// The appearance that was chosen, until the host has answered.
    pub appearing: Option<Appearance>,
    pub element: Option<ElementInfo>,
    pub steps: Steps,
    pub feedback: Feedback,
    pub prompt: Option<Result<PromptDraft>>,
    pub selected: Option<u64>,
    pub still: Option<(u64, Side)>,
    /// What the person wants on the page, until the host has put the last of it on.
    pub wish: Option<Option<Trial>>,
    pub resized: Asked,
    pub added: Asked,
    pub inspected: Asked,
    pub frozen: Asked,
    pub opened: Asked,
    pub wake: Arc<dyn Fn() + Send + Sync>,
}

impl UiState {
    pub fn noa_of_the_host(&self) -> Option<&HostNoa> {
        self.far_host.as_ref()?.noa.as_ref()
    }

    pub fn host_without_its_noa(&self) -> Option<&FarHost> {
        self.far_host.as_ref().filter(|host| host.noa.is_none())
    }

    pub fn page(&self) -> Option<&SessionView> {
        self.view.as_ref().filter(|_| has_a_page(self))
    }

    pub fn told_of_the_files_under_way(&self) -> Option<String> {
        let files = self.carried.as_ref()?.files()?;
        let host = self.far_host.as_ref()?;
        Some(format!("{files}を {host} へ送っています"))
    }

    pub fn chosen(&self) -> Option<&Annotation> {
        let id = self.selected?;
        self.feedback.annotations.iter().find(|a| a.id == id)
    }

    pub fn frame_of(&self, side: Side) -> Option<&FrozenFrame> {
        let annotation = self.chosen()?;
        match side {
            Side::Before => self.feedback.frame_of(annotation.id),
            Side::Chosen => annotation.review.choice.as_ref()?.frame.as_ref(),
            Side::After => Some(&annotation.review.after.as_ref()?.frame),
        }
    }

    pub fn trial(&self) -> Option<&Trial> {
        let on_the_page = || self.view.as_ref()?.trial.as_ref();
        match &self.wish {
            Some(wish) => wish.as_ref(),
            None => on_the_page(),
        }
    }

    pub fn connection(&self) -> Connection {
        let of_the_tab = || self.view.as_ref().map(|view| view.connection);
        self.connecting.or_else(of_the_tab).unwrap_or_default()
    }

    pub fn appearance(&self) -> Appearance {
        let of_the_tab = || self.view.as_ref().map(|view| view.appearance);
        self.appearing.or_else(of_the_tab).unwrap_or_default()
    }

    pub fn takes_reviews(&self) -> bool {
        let view = self.view.as_ref();
        self.lost.is_none() && view.is_some_and(|view| view.agent_waits.is_some())
    }

    pub fn has_a_waiting_agent(&self) -> bool {
        let view = self.view.as_ref();
        self.lost.is_none() && view.is_some_and(|view| view.agent_waits == Some(true))
    }

    pub fn forget_a_still_that_is_gone(&mut self) {
        let is_there = |(id, side): &(u64, Side)| {
            self.host_without_its_noa().is_none()
                && self.mode == Mode::Browse
                && self.selected == Some(*id)
                && self.frame_of(*side).is_some()
        };
        self.still = self.still.filter(is_there);
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum Asked {
    #[default]
    Never,
    Open(u64),
    Done(u64),
    Refused(u64),
}

impl Asked {
    pub fn number(self) -> Option<u64> {
        match self {
            Asked::Never => None,
            Asked::Open(number) | Asked::Done(number) | Asked::Refused(number) => Some(number),
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Action {
    Show(Option<Side>),
    Try(Option<Trial>),
    Request(Request),
    FrameTaken(u64),
    SetMode(Mode),
    Select(Option<u64>),
    Copy(String),
    Notice(String),
    Reconnect,
    EndTheSending,
}

impl Action {
    pub fn is_deliberate(&self) -> bool {
        match self {
            Action::FrameTaken(_) => false,
            Action::Request(request) => match request.inside() {
                Request::Inspect { .. } | Request::DismissChooser { .. } => false,
                Request::Input { event, .. } => !matches!(
                    event,
                    InputEvent::Move { .. } | InputEvent::Wheel { .. } | InputEvent::Release { .. }
                ),
                _ => true,
            },
            _ => true,
        }
    }

    pub fn is_about_a_selector(&self) -> bool {
        matches!(
            self.asked(),
            Some(Request::Inspect {
                target: Target::Selector(_),
            })
        )
    }

    pub fn asked(&self) -> Option<&Request> {
        match self {
            Action::Request(request) => Some(request.inside()),
            _ => None,
        }
    }
}

pub(crate) fn reaches_the_panels_first(event: &Event) -> bool {
    matches!(
        event,
        Event::KeyDown { .. }
            | Event::ModifiersChanged(_)
            | Event::Text(_)
            | Event::Composition { .. }
            | Event::PointerDown { .. }
            | Event::PointerUp { .. }
    )
}

pub(super) struct Offered<T> {
    newest: Option<T>,
    on_show: Option<T>,
    at_the_press: Option<Option<T>>,
    of_this_input: Option<Option<T>>,
}

impl<T: Clone + PartialEq> Offered<T> {
    pub fn new() -> Self {
        Self {
            newest: None,
            on_show: None,
            at_the_press: None,
            of_this_input: None,
        }
    }

    pub fn hear(&mut self, event: &Event) {
        self.of_this_input = match event {
            Event::PointerDown {
                button: PointerButton::Primary,
                ..
            } => {
                self.at_the_press = Some(self.on_show.clone());
                None
            }
            Event::PointerUp {
                button: PointerButton::Primary,
                ..
            } => self.at_the_press.take(),
            Event::KeyDown { .. } => Some(self.on_show.clone()),
            _ => None,
        };
    }

    pub fn follow(&mut self, offer: Option<T>) {
        if let Some(began) = &mut self.at_the_press
            && *began != offer
        {
            *began = None;
        }
        self.newest = offer;
    }

    pub fn is_rewritten_on_show(&mut self, rewrite: impl FnMut(&mut T)) {
        self.on_show.iter_mut().for_each(rewrite);
    }

    pub fn newest(&self) -> Option<&T> {
        self.newest.as_ref()
    }

    pub fn go_on_as(&mut self, offer: Option<T>) {
        let on_show = [&mut self.on_show].into_iter();
        for known in on_show.chain(&mut self.at_the_press) {
            if *known == self.newest {
                known.clone_from(&offer);
            }
        }
        self.newest = offer;
    }

    pub fn is_drawn(&mut self) {
        self.on_show.clone_from(&self.newest);
        self.of_this_input = None;
    }

    pub fn taken(&self) -> Option<&T> {
        let aimed_at = self.of_this_input.as_ref().unwrap_or(&self.newest);
        aimed_at.as_ref().filter(|_| *aimed_at == self.newest)
    }
}

pub(crate) trait Panel {
    fn build(tree: &mut UiTree, parent: WidgetId, state: &UiState) -> Self
    where
        Self: Sized;
    fn sync(&mut self, tree: &mut UiTree, text: &mut TextStore, state: &UiState);
    fn before_input(
        &mut self,
        _event: &Event,
        _tree: &mut UiTree,
        _state: &UiState,
    ) -> Vec<Action> {
        Vec::new()
    }
    fn handle(&mut self, message: &Message, tree: &mut UiTree, state: &UiState) -> Vec<Action>;
    fn woken(&mut self, _tree: &mut UiTree, _state: &UiState) -> Vec<Action> {
        Vec::new()
    }
    fn frame(&mut self, _meta: FrameMeta, _bytes: Vec<u8>) {}
    fn before_layout(&mut self, _tree: &UiTree) {}
    fn placed(&mut self, _tree: &UiTree) {}
}
