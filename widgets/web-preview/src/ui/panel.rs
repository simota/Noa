use std::sync::Arc;

use noa_gpui_core::{Event, Message, PointerButton, UiTree, WidgetId};
use noa_gpui_text::TextStore;
use web_preview::error::Result;
use web_preview::model::{
    ConsoleEntry, ElementInfo, Feedback, FrameMeta, NetworkEntry, PromptDraft, SessionView, Target,
};
use web_preview::wire::{InputEvent, Request};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Mode {
    Browse,
    Annotate,
}

pub(crate) struct UiState {
    pub view: Option<SessionView>,
    pub lost: Option<String>,
    pub mode: Mode,
    pub demo: bool,
    pub console: Vec<ConsoleEntry>,
    pub network: Vec<NetworkEntry>,
    pub element: Option<ElementInfo>,
    pub feedback: Feedback,
    pub prompt: Option<Result<PromptDraft>>,
    pub selected: Option<u64>,
    pub resized: Asked,
    pub added: Asked,
    pub inspected: Asked,
    pub wake: Arc<dyn Fn() + Send + Sync>,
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
    Request(Request),
    FrameTaken(u64),
    SetMode(Mode),
    Select(Option<u64>),
    Copy(String),
    Notice(String),
    Reconnect,
}

impl Action {
    pub fn is_deliberate(&self) -> bool {
        match self {
            Action::FrameTaken(_) => false,
            Action::Request(request) => match request.inside() {
                Request::Inspect { .. } => false,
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

    pub fn is_rewritten(&mut self, rewrite: impl Fn(&mut T)) {
        let before = self.newest.clone();
        for known in [&mut self.newest, &mut self.on_show] {
            known.iter_mut().for_each(&rewrite);
        }
        if let Some(began) = &mut self.at_the_press
            && self.newest != before
        {
            *began = None;
        }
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
    fn placed(&mut self, _tree: &UiTree) {}
}
