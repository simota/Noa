use std::sync::Arc;

use noa_gpui_core::{Event, Message, UiTree, WidgetId};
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
            Action::Request(request) => match request {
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
            self,
            Action::Request(Request::Inspect {
                target: Target::Selector(_),
            })
        )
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
