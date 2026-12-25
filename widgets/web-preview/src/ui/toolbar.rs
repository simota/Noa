use std::sync::Arc;

use noa_gpui_core::style::{AlignItems, FlexDirection, FlexWrap, Size as LayoutSize, length};
use noa_gpui_core::widgets::{
    Button, ButtonClicked, Container, ControlSize, NumberInput, SegmentMode, SegmentedControl,
    SelectionChanged, TextChanged, TextField, TextSubmitted, ValueChanged, parse_number,
};
use noa_gpui_core::{
    Event, ImeContext, Key, Length, Message, PointerButton, Shortcut, ShortcutPressed, Style,
    StylePatch, UiTree, WidgetId,
};
use noa_gpui_scene::Rect;
use noa_gpui_text::TextStore;
use web_preview::model::{Load, Phase, SessionView, Viewport};
use web_preview::wire::{HistoryStep, Request};

use super::panel::{Action, Asked, Mode, Panel, UiState};
use super::preview::{flush_the_page_area, take_the_input_that_waits};
use crate::chrome::controls::control_size;
use crate::chrome::text::Text;

const ADDRESS_MIN_WIDTH: f32 = 180.0;
const FIELD_MAX_WIDTH: f32 = 4_000.0;
const SIDE_FIELD_WIDTH: f32 = 84.0;
const SHORTEST_SIDE: f64 = 200.0;
const ARROWS_WIDTH: f32 = 16.0;
const ARROWS_INSET: f32 = 3.0;
const GAP: f32 = 8.0;
const PRESETS: [(&str, Viewport); 3] = [
    ("モバイル", Viewport::MOBILE),
    ("タブレット", Viewport::TABLET),
    ("デスクトップ", Viewport::DESKTOP),
];
const CUSTOM: &str = "カスタム";
const CUSTOM_SEGMENT: usize = PRESETS.len();
const RELOAD: &str = "再読み込み";
const STOP: &str = "中止";
const FROZEN: &str = "ページは注釈のために止まっています。注釈を終えてから操作してください";

fn is_live(state: &UiState) -> bool {
    state.mode == Mode::Browse
        && state.lost.is_none()
        && state
            .view
            .as_ref()
            .is_some_and(|view| view.phase == Phase::Ready && view.frozen.is_none())
}

pub(super) fn reopen(view: &SessionView) -> Option<Request> {
    (!view.url.is_empty()).then(|| Request::Open {
        url: view.url.clone(),
        viewport: None,
    })
}

fn reload(state: &UiState) -> Option<Request> {
    let view = state.view.as_ref()?;
    match (&view.phase, &view.load) {
        (Phase::Crashed { .. }, _) => reopen(view),
        (Phase::Ready, _) if !is_live(state) => None,
        (Phase::Ready, Load::Failed { .. }) => reopen(view),
        (Phase::Ready, Load::Loaded | Load::Loading) => Some(Request::History {
            step: HistoryStep::Reload,
        }),
        _ => None,
    }
}

fn step(state: &UiState, step: HistoryStep) -> Option<Request> {
    let view = state.view.as_ref().filter(|_| is_live(state))?;
    let possible = match step {
        HistoryStep::Back => view.can_go_back,
        HistoryStep::Forward => view.can_go_forward,
        HistoryStep::Stop => view.load == Load::Loading,
        HistoryStep::Reload => return reload(state),
    };
    possible.then_some(Request::History { step })
}

fn preset_of(viewport: Viewport) -> Option<usize> {
    PRESETS.iter().position(|(_, preset)| *preset == viewport)
}

fn resize(width: Option<u32>, height: Option<u32>) -> Action {
    Action::Request(Request::Resize { width, height })
}

fn resize_if_any(width: Option<u32>, height: Option<u32>) -> Vec<Action> {
    let has_a_side = width.or(height).is_some();
    has_a_side
        .then(|| resize(width, height))
        .into_iter()
        .collect()
}

struct Side {
    field: WidgetId,
    of: fn(Viewport) -> u32,
    typed: Option<String>,
    is_undone: bool,
    counts_from: u32,
    follows_once_left: bool,
}

impl Side {
    fn is_edited(&self, tree: &UiTree) -> bool {
        tree.get::<NumberInput>(self.field)
            .is_some_and(NumberInput::is_editing)
    }

    fn is_typed(&self, tree: &UiTree) -> bool {
        let input = tree.get::<NumberInput>(self.field);
        self.is_edited(tree) && input.map(NumberInput::text) == self.typed.as_deref()
    }

    fn is_left(&self, tree: &UiTree) -> bool {
        self.is_edited(tree) && tree.focused() != Some(self.field)
    }

    fn length(&self, tree: &UiTree) -> Option<u32> {
        let input = tree.get::<NumberInput>(self.field)?;
        Some(input.value() as u32)
    }

    fn shows(&self, tree: &UiTree, length: u32) -> bool {
        tree.get::<NumberInput>(self.field).is_some_and(|input| {
            input.value() == f64::from(length) && input.text() == length.to_string()
        })
    }

    fn show(&mut self, tree: &mut UiTree, length: u32) {
        self.typed = None;
        self.is_undone = false;
        self.counts_from = length;
        if !self.shows(tree, length) {
            tree.update::<NumberInput, _>(self.field, |input, cx| {
                input.set_value(cx, length.into());
            });
        }
    }

    fn show_as_a_whole(&mut self, tree: &mut UiTree, text: &mut TextStore, length: u32) {
        self.show(tree, length);
        tree.dispatch(Event::ImeSelect(0..length.to_string().len()), text);
    }

    fn show_beneath_a_composition(&mut self, tree: &mut UiTree, text: &mut TextStore, length: u32) {
        let composition = composition_in(tree, text);
        if composition.is_some() {
            let nothing = Event::Composition {
                text: String::new(),
                cursor: None,
            };
            tree.dispatch(nothing, text);
        }
        self.show_as_a_whole(tree, text, length);
        if let Some(composition) = composition {
            tree.dispatch(composition, text);
        }
    }

    fn is_selected_as_a_whole(&self, tree: &UiTree, text: &TextStore) -> bool {
        let is_whole = |context: ImeContext| {
            let replaced = context.composition.unwrap_or(context.selection);
            replaced == (0..context.text.len())
        };
        tree.focused() == Some(self.field) && tree.ime_context(text).is_some_and(is_whole)
    }

    fn is_stepped_by(&self, event: &Event, tree: &UiTree) -> bool {
        match event {
            Event::KeyDown { key, .. } => matches!(
                key,
                Key::ArrowUp | Key::ArrowDown | Key::PageUp | Key::PageDown
            ),
            Event::PointerDown {
                pos,
                button: PointerButton::Primary,
            } => {
                // NumberInput::stepper_rect of noa-gpui-core 0.4.0.
                let arrows = tree.window_rect(self.field).map(|field| {
                    let left = field.right() - ARROWS_WIDTH - ARROWS_INSET;
                    let height = field.height - 2.0 * ARROWS_INSET;
                    Rect::new(left, field.y + ARROWS_INSET, ARROWS_WIDTH, height)
                });
                arrows.is_some_and(|arrows| arrows.contains(*pos))
                    && tree.hit_test(*pos) == Some(self.field)
            }
            _ => false,
        }
    }

    fn before_the_field_has(&mut self, event: &Event, tree: &mut UiTree, text: &mut TextStore) {
        let Some(typed) = self.typed.clone().filter(|_| self.is_typed(tree)) else {
            return;
        };
        if tree.focused() != Some(self.field) || composition_in(tree, text).is_some() {
            return;
        }
        let is_key = |wanted| matches!(event, Event::KeyDown { key, .. } if *key == wanted);
        let is_a_number = parse_number(&typed, "").is_some();
        let is_replaced = self.is_stepped_by(event, tree) || !is_a_number && is_key(Key::Enter);
        if is_key(Key::Escape) {
            self.show_as_a_whole(tree, text, self.counts_from);
        } else if is_replaced && self.length(tree) != Some(self.counts_from) {
            self.show_as_a_whole(tree, text, self.counts_from);
            tree.dispatch(Event::Text(typed), text);
        }
    }

    fn has_typed(&mut self, typed: &str, is_undone: bool, tree: &UiTree) {
        let before = self.length(tree);
        let before = before.filter(|before| is_undone && before.to_string() == typed);
        self.is_undone = before.is_some();
        match before {
            Some(before) => {
                self.typed = None;
                self.counts_from = before;
            }
            None => self.typed = Some(typed.to_owned()),
        }
    }

    fn takes(&mut self, length: u32) -> Option<u32> {
        self.typed = None;
        self.is_undone = false;
        let counted_from = std::mem::replace(&mut self.counts_from, length);
        (length != counted_from).then_some(length)
    }

    fn takes_what_is_typed(&mut self, tree: &mut UiTree) -> Option<u32> {
        let typed = self.typed.take()?;
        if parse_number(&typed, "").is_none() {
            self.show(tree, self.counts_from);
            return None;
        }
        self.takes(self.length(tree)?)
    }

    fn drop_what_is_typed(&mut self, tree: &mut UiTree) {
        self.follows_once_left = false;
        self.show(tree, self.counts_from);
    }

    fn has_to_follow(&self, tree: &UiTree) -> bool {
        self.follows_once_left && !self.is_edited(tree)
    }
}

fn composition_in(tree: &UiTree, text: &TextStore) -> Option<Event> {
    let context = tree.ime_context(text)?;
    let composed = context.composition?;
    let from_its_start = |place: usize| place - composed.start;
    let cursor = (
        from_its_start(context.selection.start),
        from_its_start(context.selection.end),
    );
    Some(Event::Composition {
        text: context.text[composed].to_owned(),
        cursor: Some(cursor),
    })
}

pub(crate) struct Toolbar {
    back: WidgetId,
    forward: WidgetId,
    reload: WidgetId,
    address: WidgetId,
    annotate: WidgetId,
    viewports: WidgetId,
    sides: WidgetId,
    width: Side,
    height: Side,
    shown_url: String,
    edited: bool,
    is_undoing: bool,
    resized: Asked,
    wake: Arc<dyn Fn() + Send + Sync>,
}

impl Toolbar {
    pub(super) fn has_left_a_side(&self, tree: &UiTree) -> bool {
        self.width.is_left(tree) || self.height.is_left(tree)
    }

    pub(super) fn before_a_field_has(
        &mut self,
        event: &Event,
        tree: &mut UiTree,
        text: &mut TextStore,
    ) {
        self.is_undoing = matches!(
            event,
            Event::KeyDown { key: Key::Char('z'), modifiers }
                if modifiers.command && !modifiers.shift
        );
        for side in [&mut self.width, &mut self.height] {
            side.before_the_field_has(event, tree, text);
        }
    }

    pub(super) fn ask_for_what_was_left(&mut self, tree: &mut UiTree) -> Vec<Action> {
        let mut left = |side: &mut Side| {
            if side.is_edited(tree) {
                return None;
            }
            side.is_undone = false;
            side.takes_what_is_typed(tree)
        };
        let (width, height) = (left(&mut self.width), left(&mut self.height));
        let asked = resize_if_any(width, height);
        if asked.is_empty() {
            return asked;
        }
        flush_the_page_area(tree).into_iter().chain(asked).collect()
    }

    fn follow_url(&mut self, tree: &mut UiTree, url: &str) {
        if self.shown_url == url {
            return;
        }
        self.shown_url = url.to_owned();
        if self.edited && tree.focused() == Some(self.address) {
            return;
        }
        self.edited = false;
        tree.update::<TextField, _>(self.address, |field, cx| field.set_text(cx, url));
    }

    fn follow_viewport(
        &mut self,
        tree: &mut UiTree,
        text: &mut TextStore,
        viewport: Viewport,
        state: &UiState,
    ) {
        let preset = preset_of(viewport);
        let segment = preset.unwrap_or(CUSTOM_SEGMENT);
        tree.update::<SegmentedControl, _>(self.viewports, |choice, cx| {
            if !choice.selected()[segment] {
                choice.set_selected(cx, &[segment]);
            }
        });
        tree.set_hidden(self.sides, preset.is_some());

        let answered = std::mem::replace(&mut self.resized, state.resized) != state.resized;
        let is_refused = answered && matches!(state.resized, Asked::Refused(_));
        let at_once = preset.is_some() || !is_live(state);
        let is_open = matches!(state.resized, Asked::Open(_));
        for side in [&mut self.width, &mut self.height] {
            let length = (side.of)(viewport);
            let is_held = !at_once && (side.is_edited(tree) || side.typed.is_some());
            if !is_held {
                if at_once || !is_open {
                    side.show(tree, length);
                }
            } else if !is_open {
                if side.is_typed(tree) {
                    side.counts_from = length;
                } else if is_refused && !side.is_undone && side.is_selected_as_a_whole(tree, text) {
                    side.show_beneath_a_composition(tree, text, length);
                }
            }
            side.follows_once_left = is_held && !is_open && !side.shows(tree, length);
        }
    }

    fn choose_viewport(&mut self, segment: usize, tree: &mut UiTree) -> Action {
        match PRESETS.get(segment) {
            Some(&(_, viewport)) => {
                self.end_the_editing(tree);
                Action::Request(Request::SetViewport { viewport })
            }
            None => resize(None, None),
        }
    }

    fn end_the_editing(&mut self, tree: &mut UiTree) {
        for side in [&mut self.width, &mut self.height] {
            side.drop_what_is_typed(tree);
        }
        // noa-gpui-core 0.4.0 repeats the step of a held arrow until its field loses the pointer.
        tree.set_enabled(self.sides, false);
    }

    fn open(&mut self, address: &str, state: &UiState) -> Vec<Action> {
        let address = address.trim();
        if address.is_empty() {
            return Vec::new();
        }
        let frozen = state.view.as_ref().is_some_and(|v| v.frozen.is_some());
        if state.mode == Mode::Annotate || frozen {
            return vec![Action::Notice(FROZEN.into())];
        }
        self.edited = false;
        vec![Action::Request(Request::Open {
            url: address.to_owned(),
            viewport: None,
        })]
    }

    fn edit_address(&self, tree: &mut UiTree) {
        tree.set_focus(Some(self.address));
        tree.update::<TextField, _>(self.address, |field, cx| {
            let all = 0..field.text().len();
            field.select(cx, all);
        });
    }

    fn act_on(&mut self, message: &Message, tree: &mut UiTree, state: &UiState) -> Vec<Action> {
        let source = message.source;
        if let Some(TextSubmitted(address)) = message.downcast_ref()
            && source == self.address
        {
            return self.open(address, state);
        }
        if let Some(TextChanged(text)) = message.downcast_ref() {
            self.edited |= source == self.address;
            for side in [&mut self.width, &mut self.height] {
                if source == side.field {
                    side.has_typed(text, self.is_undoing, tree);
                }
            }
            return Vec::new();
        }
        if message.downcast_ref::<TextSubmitted>().is_some() {
            let mut taken = |side: &mut Side| {
                let is_submitted = source == side.field;
                is_submitted
                    .then(|| side.takes_what_is_typed(tree))
                    .flatten()
            };
            return resize_if_any(taken(&mut self.width), taken(&mut self.height));
        }
        if let Some(SelectionChanged(segment)) = message.downcast_ref()
            && source == self.viewports
        {
            return vec![self.choose_viewport(*segment, tree)];
        }
        if let Some(ValueChanged(value)) = message.downcast_ref() {
            let length = *value as u32;
            let changed = |side: &mut Side| {
                let is_changed = source == side.field;
                is_changed.then(|| side.takes(length)).flatten()
            };
            return resize_if_any(changed(&mut self.width), changed(&mut self.height));
        }
        if message.downcast_ref::<ShortcutPressed>().is_some() {
            if source == self.address {
                self.edit_address(tree);
                return Vec::new();
            }
            let request = if source == self.reload {
                reload(state).map(Action::Request)
            } else {
                self.press(source, state)
            };
            return request.into_iter().collect();
        }
        if message.downcast_ref::<ButtonClicked>().is_some() {
            return self.press(source, state).into_iter().collect();
        }
        Vec::new()
    }

    fn press(&self, source: WidgetId, state: &UiState) -> Option<Action> {
        if source == self.annotate {
            return can_switch_mode(state).then_some(Action::SetMode(match state.mode {
                Mode::Browse => Mode::Annotate,
                Mode::Annotate => Mode::Browse,
            }));
        }
        let request = if source == self.back {
            step(state, HistoryStep::Back)
        } else if source == self.forward {
            step(state, HistoryStep::Forward)
        } else if source == self.reload {
            step(state, HistoryStep::Stop).or_else(|| reload(state))
        } else {
            None
        };
        request.map(Action::Request)
    }
}

fn can_switch_mode(state: &UiState) -> bool {
    state.mode == Mode::Annotate
        || (is_live(state)
            && state
                .view
                .as_ref()
                .is_some_and(|view| matches!(view.load, Load::Loaded | Load::Loading)))
}

fn group() -> Container {
    Container::row()
        .align_items(AlignItems::CENTER)
        .gap(crate::appearance::space(GAP))
}

pub(super) fn full_width_field(
    tree: &mut UiTree,
    parent: WidgetId,
    hint: &str,
    label: &str,
) -> WidgetId {
    let field = tree.insert(Some(parent), TextField::new(hint, FIELD_MAX_WIDTH));
    let mut fills = StylePatch::default();
    fills.width = Some(Length::Percent(1.0));
    tree.set_inline_style(field, fills);
    tree.set_accessible_label(field, label);
    field
}

impl Panel for Toolbar {
    fn build(tree: &mut UiTree, parent: WidgetId, state: &UiState) -> Self {
        let bar = tree.insert(
            Some(parent),
            Container::new(Style {
                flex_direction: FlexDirection::Row,
                flex_wrap: FlexWrap::Wrap,
                align_items: AlignItems::CENTER,
                gap: LayoutSize::length(crate::appearance::space(GAP)),
                padding: noa_gpui_core::style::Rect {
                    left: length(12.0),
                    right: length(12.0),
                    top: length(crate::appearance::space(6.0)),
                    bottom: length(crate::appearance::space(6.0)),
                },
                ..Default::default()
            }),
        );
        let button = |tree: &mut UiTree, parent, label: &str| {
            tree.insert(
                Some(parent),
                Button::new(label).control_size(ControlSize::Small),
            )
        };
        let steps = tree.insert(Some(bar), group());
        let back = button(tree, steps, "戻る");
        let forward = button(tree, steps, "進む");
        let reload = button(tree, steps, RELOAD);

        let address_slot = tree.insert(
            Some(bar),
            Container::new(Style {
                flex_direction: FlexDirection::Row,
                flex_grow: 1.0,
                flex_shrink: 1.0,
                flex_basis: length(ADDRESS_MIN_WIDTH),
                min_size: LayoutSize {
                    width: length(ADDRESS_MIN_WIDTH),
                    height: length(0.0),
                },
                ..Default::default()
            }),
        );
        let address = full_width_field(tree, address_slot, "http://localhost:3000", "アドレス");
        let annotate = button(tree, bar, "注釈");

        let sizes = tree.insert(Some(bar), group());
        let viewports = tree.insert(
            Some(sizes),
            SegmentedControl::new(
                PRESETS.map(|(label, _)| label).into_iter().chain([CUSTOM]),
                SegmentMode::SelectOne,
            )
            .control_size(control_size(ControlSize::Small)),
        );
        tree.set_accessible_label(viewports, "画面サイズ");
        let sides = tree.insert(Some(sizes), group());
        let side = |tree: &mut UiTree, longest: f64, label: &str, of| {
            let field = tree.insert(
                Some(sides),
                NumberInput::new(SHORTEST_SIDE, longest, SHORTEST_SIDE)
                    .width(SIDE_FIELD_WIDTH)
                    .scrubbable(false),
            );
            tree.set_accessible_label(field, label);
            Side {
                field,
                of,
                typed: None,
                is_undone: false,
                counts_from: SHORTEST_SIDE as u32,
                follows_once_left: false,
            }
        };
        let width = side(tree, 3840.0, "幅", |viewport| viewport.width);
        tree.insert(Some(sides), Text::Note.label("×"));
        let height = side(tree, 2160.0, "高さ", |viewport| viewport.height);
        tree.set_hidden(sides, true);

        tree.add_shortcut(Shortcut::command('l'), address);
        tree.add_shortcut(Shortcut::command('r'), reload);
        tree.add_shortcut(Shortcut::command('['), back);
        tree.add_shortcut(Shortcut::command(']'), forward);
        Self {
            back,
            forward,
            reload,
            address,
            annotate,
            viewports,
            sides,
            width,
            height,
            shown_url: String::new(),
            edited: false,
            is_undoing: false,
            resized: Asked::Never,
            wake: state.wake.clone(),
        }
    }

    fn sync(&mut self, tree: &mut UiTree, text: &mut TextStore, state: &UiState) {
        let loading = step(state, HistoryStep::Stop).is_some();
        tree.update::<Button, _>(self.reload, |button, cx| {
            button.set_label(cx, if loading { STOP } else { RELOAD });
        });
        for (button, enabled) in [
            (self.back, step(state, HistoryStep::Back).is_some()),
            (self.forward, step(state, HistoryStep::Forward).is_some()),
            (self.reload, loading || reload(state).is_some()),
            (self.annotate, can_switch_mode(state)),
            (self.viewports, is_live(state)),
            (self.sides, is_live(state)),
        ] {
            tree.set_enabled(button, enabled);
        }
        tree.update::<Button, _>(self.annotate, |button, cx| {
            button.set_selected(cx, state.mode == Mode::Annotate);
        });
        if let Some(view) = &state.view {
            self.follow_url(tree, &view.url);
            self.follow_viewport(tree, text, view.viewport, state);
        } else {
            self.width.drop_what_is_typed(tree);
            self.height.drop_what_is_typed(tree);
        }
    }

    fn handle(&mut self, message: &Message, tree: &mut UiTree, state: &UiState) -> Vec<Action> {
        let actions = self.act_on(message, tree, state);
        let ends_the_period = |action: &Action| matches!(action, Action::SetMode(_));
        if actions.iter().any(ends_the_period) {
            return actions;
        }
        let mut in_order = take_the_input_that_waits(message, tree);
        in_order.extend(actions);
        in_order
    }

    fn placed(&mut self, tree: &UiTree) {
        if self.width.has_to_follow(tree) || self.height.has_to_follow(tree) {
            (self.wake)();
        }
    }
}

#[cfg(test)]
mod tests {
    use std::collections::VecDeque;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};

    use noa_gpui_core::widgets::Container;
    use noa_gpui_core::{
        Event, Key, Modifiers, PointerButton, access_id, access_item_id, accesskit,
    };
    use noa_gpui_scene::{Point, Size};
    use web_preview::model::{Feedback, FrozenFrame};

    use super::super::preview::dice::Dice;
    use super::*;

    const WINDOW: Size = Size::new(900.0, 200.0);

    struct Bench {
        tree: UiTree,
        text: TextStore,
        toolbar: Toolbar,
        state: UiState,
        woken: Arc<AtomicBool>,
        requests: u64,
    }

    impl Bench {
        fn new() -> Self {
            Self::with(TextStore::new(Default::default()))
        }

        fn with(text: TextStore) -> Self {
            let mut tree = UiTree::new();
            let root = tree.insert(None, Container::column());
            let woken = Arc::new(AtomicBool::new(false));
            let wake = woken.clone();
            let state = UiState {
                view: Some(view()),
                lost: None,
                mode: Mode::Browse,
                demo: false,
                console: Vec::new(),
                network: Vec::new(),
                element: None,
                feedback: Feedback::default(),
                prompt: None,
                selected: None,
                resized: Asked::Never,
                inspected: Asked::Never,
                wake: Arc::new(move || wake.store(true, Ordering::Relaxed)),
            };
            let toolbar = Toolbar::build(&mut tree, root, &state);
            let mut bench = Self {
                tree,
                text,
                toolbar,
                state,
                woken,
                requests: 0,
            };
            bench.sync();
            bench.settle();
            bench
        }

        fn custom(width: u32, height: u32) -> Self {
            let mut bench = Self::new();
            bench.change(|view| view.viewport = size(width, height));
            bench
        }

        fn sync(&mut self) {
            self.toolbar
                .sync(&mut self.tree, &mut self.text, &self.state);
        }

        fn settle(&mut self) {
            assert_eq!(self.lay_out(), []);
        }

        fn lay_out(&mut self) -> Vec<Action> {
            self.tree.prepare(WINDOW, &mut self.text);
            let actions = self.handle_messages();
            self.tree.prepare(WINDOW, &mut self.text);
            self.toolbar.placed(&self.tree);
            if self.woken.swap(false, Ordering::Relaxed) {
                self.sync();
                self.tree.prepare(WINDOW, &mut self.text);
                self.toolbar.placed(&self.tree);
                assert!(!self.woken.load(Ordering::Relaxed));
            }
            actions
        }

        fn view(&mut self) -> &mut SessionView {
            self.state.view.as_mut().unwrap()
        }

        fn change(&mut self, change: impl FnOnce(&mut SessionView)) {
            change(self.view());
            self.sync();
            self.settle();
        }

        fn ask(&mut self, actions: &[Action]) {
            for action in actions {
                if let Action::Request(Request::SetViewport { .. } | Request::Resize { .. }) =
                    action
                {
                    self.requests += 1;
                    self.state.resized = Asked::Open(self.requests);
                }
            }
        }

        fn answer(&mut self, viewport: Viewport) {
            self.state.resized = Asked::Done(self.requests);
            self.change(|view| view.viewport = viewport);
        }

        fn refuse(&mut self) {
            self.state.resized = Asked::Refused(self.requests);
            self.sync();
            self.settle();
        }

        fn send(&mut self, event: Event) -> Vec<Action> {
            self.toolbar
                .before_a_field_has(&event, &mut self.tree, &mut self.text);
            self.tree.dispatch(event, &mut self.text);
            let mut actions = self.handle_messages();
            actions.extend(self.lay_out());
            actions
        }

        fn handle_messages(&mut self) -> Vec<Action> {
            let mut actions = Vec::new();
            for message in self.tree.take_messages() {
                let next = self.toolbar.handle(&message, &mut self.tree, &self.state);
                self.ask(&next);
                actions.extend(next);
                self.sync();
            }
            let left = self.toolbar.ask_for_what_was_left(&mut self.tree);
            self.ask(&left);
            actions.extend(left);
            self.sync();
            actions
        }

        fn click(&mut self, target: WidgetId) -> Vec<Action> {
            let rect = self.tree.window_rect(target).unwrap();
            self.click_at(Point::new(
                rect.x + rect.width / 2.0,
                rect.y + rect.height / 2.0,
            ))
        }

        fn click_at(&mut self, pos: Point) -> Vec<Action> {
            let button = PointerButton::Primary;
            let mut actions = self.send(Event::PointerDown { pos, button });
            actions.extend(self.send(Event::PointerUp { pos, button }));
            actions
        }

        fn step_up(&mut self, side: WidgetId) -> Vec<Action> {
            let rect = self.tree.window_rect(side).unwrap();
            self.click_at(Point::new(rect.right() - 10.0, rect.y + rect.height / 4.0))
        }

        fn write(&mut self, side: WidgetId, text: &str) {
            self.click(side);
            self.send(Event::KeyDown {
                key: Key::Char('a'),
                modifiers: Modifiers {
                    meta: true,
                    command: true,
                    ..Modifiers::on_apple()
                },
            });
            assert_eq!(self.send(Event::Text(text.into())), []);
        }

        fn sides(&self) -> [WidgetId; 2] {
            [self.toolbar.width.field, self.toolbar.height.field]
        }

        fn shown_size(&self) -> [&str; 2] {
            self.sides()
                .map(|side| self.tree.get::<NumberInput>(side).unwrap().text())
        }

        fn choose(&mut self, segment: usize) -> Vec<Action> {
            let rect = self.tree.window_rect(self.toolbar.viewports).unwrap();
            let share = (segment as f32 + 0.5) / (PRESETS.len() + 1) as f32;
            self.click_at(Point::new(
                rect.x + rect.width * share,
                rect.y + rect.height / 2.0,
            ))
        }

        fn act_by_technology(
            &mut self,
            action: accesskit::Action,
            target_node: accesskit::NodeId,
        ) -> Vec<Action> {
            let request = accesskit::ActionRequest {
                action,
                target_tree: accesskit::TreeId::ROOT,
                target_node,
                data: None,
            };
            self.tree.accessibility_action(&request, &mut self.text);
            let mut actions = self.handle_messages();
            actions.extend(self.lay_out());
            actions
        }

        fn choose_by_technology(&mut self, segment: usize) -> Vec<Action> {
            let target = access_item_id(self.toolbar.viewports, segment);
            self.act_by_technology(accesskit::Action::Click, target)
        }

        fn chord(&mut self, key: char) -> Vec<Action> {
            self.send(Event::KeyDown {
                key: Key::Char(key),
                modifiers: Modifiers {
                    meta: true,
                    command: true,
                    ..Modifiers::on_apple()
                },
            })
        }

        fn press(&mut self, key: Key) -> Vec<Action> {
            self.send(Event::KeyDown {
                key,
                modifiers: Modifiers::on_apple(),
            })
        }

        fn address(&self) -> &str {
            self.tree
                .get::<TextField>(self.toolbar.address)
                .unwrap()
                .text()
        }

        fn segment(&self) -> usize {
            self.tree
                .get::<SegmentedControl>(self.toolbar.viewports)
                .unwrap()
                .selected()
                .iter()
                .position(|selected| *selected)
                .unwrap()
        }
    }

    fn view() -> SessionView {
        SessionView {
            revision: 1,
            identity: "/repo".into(),
            phase: Phase::Ready,
            browser: None,
            url: "http://localhost:3000/".into(),
            title: String::new(),
            load: Load::Loaded,
            can_go_back: true,
            can_go_forward: true,
            viewport: Viewport::DESKTOP,
            frozen: None,
            console_seq: 0,
            network_seq: 0,
            feedback_revision: 0,
        }
    }

    fn frozen() -> FrozenFrame {
        FrozenFrame {
            id: 1,
            url: String::new(),
            title: String::new(),
            viewport: Viewport::DESKTOP,
            css_width: 1280.0,
            css_height: 800.0,
            path: "/shots/1.png".into(),
        }
    }

    fn history(step: HistoryStep) -> Vec<Action> {
        vec![Action::Request(Request::History { step })]
    }

    fn open(url: &str) -> Vec<Action> {
        vec![Action::Request(Request::Open {
            url: url.into(),
            viewport: None,
        })]
    }

    fn size(width: u32, height: u32) -> Viewport {
        Viewport::custom(width, height).unwrap()
    }

    fn digits(viewport: Viewport) -> [String; 2] {
        [viewport.width, viewport.height].map(|side| side.to_string())
    }

    fn preset(viewport: Viewport) -> Vec<Action> {
        vec![Action::Request(Request::SetViewport { viewport })]
    }

    fn width(side: u32) -> Vec<Action> {
        vec![resize(Some(side), None)]
    }

    fn height(side: u32) -> Vec<Action> {
        vec![resize(None, Some(side))]
    }

    #[test]
    fn the_buttons_walk_the_history_and_reload() {
        let mut bench = Bench::new();
        let (back, forward, reload) = (
            bench.toolbar.back,
            bench.toolbar.forward,
            bench.toolbar.reload,
        );
        assert_eq!(bench.click(back), history(HistoryStep::Back));
        assert_eq!(bench.click(forward), history(HistoryStep::Forward));
        assert_eq!(bench.click(reload), history(HistoryStep::Reload));
        bench.change(|view| view.can_go_back = false);
        assert_eq!(bench.click(back), []);
        assert_eq!(bench.chord('['), []);
    }

    #[test]
    fn a_loading_page_can_be_stopped() {
        let mut bench = Bench::new();
        bench.change(|view| view.load = Load::Loading);
        let reload = bench.toolbar.reload;
        assert_eq!(bench.tree.get::<Button>(reload).unwrap().label(), STOP);
        assert_eq!(bench.click(reload), history(HistoryStep::Stop));
        bench.change(|view| view.load = Load::Loaded);
        assert_eq!(bench.tree.get::<Button>(reload).unwrap().label(), RELOAD);
    }

    #[test]
    fn reloading_a_failed_or_crashed_page_opens_its_address_again() {
        let mut bench = Bench::new();
        let reload = bench.toolbar.reload;
        bench.change(|view| {
            view.load = Load::Failed {
                reason: "net::ERR".into(),
            }
        });
        assert_eq!(bench.click(reload), open("http://localhost:3000/"));
        bench.change(|view| {
            view.phase = Phase::Crashed {
                reason: "crash".into(),
            }
        });
        assert_eq!(bench.click(reload), open("http://localhost:3000/"));
        bench.change(|view| view.url.clear());
        assert_eq!(bench.click(reload), []);
    }

    #[test]
    fn the_shortcuts_reach_the_address_and_the_history() {
        let mut bench = Bench::new();
        assert_eq!(bench.chord('r'), history(HistoryStep::Reload));
        assert_eq!(bench.chord('['), history(HistoryStep::Back));
        assert_eq!(bench.chord(']'), history(HistoryStep::Forward));
        assert_eq!(bench.chord('l'), []);
        assert_eq!(bench.tree.focused(), Some(bench.toolbar.address));
        bench.send(Event::Text("example.com".into()));
        assert_eq!(bench.address(), "example.com");
        assert_eq!(bench.press(Key::Enter), open("example.com"));
    }

    #[test]
    fn a_refused_address_stays_in_the_field_and_an_accepted_one_becomes_the_url() {
        let mut bench = Bench::new();
        assert_eq!(bench.address(), "http://localhost:3000/");
        bench.chord('l');
        bench.send(Event::Text("file:///etc/hosts".into()));
        assert_eq!(bench.press(Key::Enter), open("file:///etc/hosts"));
        bench.change(|view| view.revision = 2);
        assert_eq!(bench.address(), "file:///etc/hosts");
        bench.change(|view| view.url = "http://localhost:4000/".into());
        assert_eq!(bench.address(), "http://localhost:4000/");
    }

    #[test]
    fn a_page_that_moves_on_does_not_replace_what_is_being_typed() {
        let mut bench = Bench::new();
        bench.chord('l');
        bench.send(Event::Text("exam".into()));
        bench.change(|view| view.url = "http://localhost:3000/next".into());
        assert_eq!(bench.address(), "exam");
        bench.tree.set_focus(None);
        bench.change(|view| view.url = "http://localhost:3000/last".into());
        assert_eq!(bench.address(), "http://localhost:3000/last");
    }

    #[test]
    fn a_viewport_is_chosen_by_name() {
        let mut bench = Bench::new();
        assert_eq!(bench.segment(), 2);
        assert_eq!(bench.choose(0), preset(Viewport::MOBILE));
        assert_eq!(bench.segment(), 2, "the host has not answered");
        bench.change(|view| view.viewport = Viewport::MOBILE);
        assert_eq!(bench.segment(), 0);
        assert_eq!(bench.choose(1), preset(Viewport::TABLET));
        assert!(bench.tree.is_hidden(bench.toolbar.sides));
    }

    #[test]
    fn a_custom_size_is_typed_into_two_fields() {
        let mut bench = Bench::new();
        assert_eq!(bench.choose(CUSTOM_SEGMENT), [resize(None, None)]);
        assert_eq!(bench.segment(), 2, "the host has not answered");
        assert!(bench.tree.is_hidden(bench.toolbar.sides));
        bench.answer(size(1280, 800));
        assert_eq!(bench.segment(), CUSTOM_SEGMENT);
        assert!(!bench.tree.is_hidden(bench.toolbar.sides));
        assert_eq!(bench.shown_size(), ["1280", "800"]);

        let [side, _] = bench.sides();
        bench.write(side, "600");
        assert_eq!(bench.press(Key::Enter), width(600));
        bench.answer(size(600, 800));
        assert_eq!(bench.segment(), CUSTOM_SEGMENT);
        assert_eq!(bench.shown_size(), ["600", "800"]);

        bench.change(|view| view.viewport = Viewport::TABLET);
        assert_eq!(bench.segment(), 1);
        assert!(bench.tree.is_hidden(bench.toolbar.sides));
    }

    #[test]
    fn a_side_that_was_not_changed_follows_another_window_once_it_is_left() {
        let ways_to_leave: [fn(&mut Bench, WidgetId) -> Vec<Action>; 3] = [
            |bench, other| bench.click(other),
            |bench, _| bench.press(Key::Tab),
            |bench, _| bench.click(bench.toolbar.address),
        ];
        for (left, elsewhere, asked) in [
            (0, size(900, 800), height(801)),
            (1, size(600, 900), width(601)),
        ] {
            for leave in ways_to_leave {
                let mut bench = Bench::custom(600, 800);
                let (side, other) = (bench.sides()[left], bench.sides()[1 - left]);
                bench.click(side);
                bench.change(|view| view.viewport = elsewhere);
                assert_eq!(bench.shown_size(), ["600", "800"]);
                assert_eq!(leave(&mut bench, other), []);
                assert_eq!(bench.shown_size(), digits(elsewhere));
                bench.click(other);
                assert_eq!(bench.press(Key::ArrowUp), asked);
            }
        }
    }

    #[test]
    fn a_step_of_one_side_keeps_the_other_as_another_window_set_it() {
        for (left, elsewhere, asked, merged) in [
            (0, size(900, 800), height(801), size(900, 801)),
            (1, size(600, 900), width(601), size(601, 900)),
        ] {
            let mut bench = Bench::custom(600, 800);
            let (side, other) = (bench.sides()[left], bench.sides()[1 - left]);
            bench.click(side);
            bench.change(|view| view.viewport = elsewhere);
            assert_eq!(bench.step_up(other), asked);
            bench.answer(merged);
            assert_eq!(bench.shown_size(), digits(merged));
        }
    }

    #[test]
    fn a_side_that_was_typed_is_sent_although_another_window_set_it() {
        for leave_by_a_step in [false, true] {
            let mut bench = Bench::custom(600, 800);
            let [wide, high] = bench.sides();
            bench.write(wide, "700");
            bench.change(|view| view.viewport = size(900, 800));
            let (sent, asked, merged) = if leave_by_a_step {
                let asked = [height(801), width(700)].concat();
                (bench.step_up(high), asked, size(700, 801))
            } else {
                (bench.click(high), width(700), size(700, 800))
            };
            assert_eq!(sent, asked);
            assert_eq!(bench.shown_size()[0], "700");
            bench.answer(merged);
            assert_eq!(bench.shown_size(), digits(merged));
            assert_eq!(bench.press(Key::ArrowUp), height(merged.height + 1));
        }
    }

    #[test]
    fn an_answer_to_an_earlier_step_does_not_undo_the_later_ones() {
        let mut bench = Bench::custom(600, 800);
        let [wide, high] = bench.sides();
        bench.click(wide);
        for stepped in 601..=603 {
            assert_eq!(bench.press(Key::ArrowUp), width(stepped));
        }
        bench.change(|view| view.viewport = size(601, 800));
        assert_eq!(bench.step_up(high), height(801));
        bench.change(|view| view.viewport = size(602, 800));
        assert_eq!(bench.shown_size(), ["603", "801"]);
        assert_eq!(bench.press(Key::ArrowUp), height(802));
        for viewport in [size(603, 800), size(603, 801)] {
            bench.change(|view| view.viewport = viewport);
            assert_eq!(bench.shown_size(), ["603", "802"]);
        }
        bench.answer(size(603, 802));
        assert_eq!(bench.shown_size(), ["603", "802"]);
        bench.change(|view| view.viewport = size(900, 700));
        bench.click(wide);
        assert_eq!(bench.shown_size(), ["900", "700"]);
    }

    #[test]
    fn a_side_that_another_window_takes_away_while_it_is_typed_sends_nothing() {
        let taken_away: [fn(&mut SessionView); 2] = [
            |view| view.viewport = Viewport::MOBILE,
            |view| view.frozen = Some(frozen()),
        ];
        for (way, take_away) in taken_away.into_iter().enumerate() {
            for moves_meanwhile in [false, true] {
                let mut bench = Bench::custom(600, 800);
                let [wide, high] = bench.sides();
                bench.write(wide, "70");
                bench.change(take_away);
                if moves_meanwhile {
                    assert_eq!(bench.send(Event::PointerLeave), [], "{way}");
                }
                bench.change(|view| {
                    view.frozen = None;
                    view.viewport = size(600, 800);
                });
                assert_eq!(bench.send(Event::PointerLeave), [], "{way}");
                assert_eq!(bench.shown_size(), ["600", "800"], "{way}");
                assert_eq!(bench.step_up(high), height(801), "{way}");
            }
        }
    }

    #[test]
    fn a_preset_that_assistive_technology_chooses_ends_the_editing_of_both_sides() {
        for (segment, (_, viewport)) in PRESETS.into_iter().enumerate() {
            for typed in [0, 1] {
                let mut bench = Bench::custom(600, 800);
                let side = bench.sides()[typed];
                bench.write(side, "700");
                assert_eq!(bench.choose_by_technology(segment), preset(viewport));
                assert_eq!(bench.shown_size(), ["600", "800"]);
                assert_eq!(bench.send(Event::PointerLeave), []);
                bench.answer(viewport);
                assert_eq!(bench.send(Event::PointerLeave), []);
                assert_eq!(bench.segment(), segment);
            }
        }
    }

    #[test]
    fn a_side_that_is_typed_when_the_connection_is_lost_is_not_sent() {
        let mut bench = Bench::custom(600, 800);
        let [wide, _] = bench.sides();
        bench.write(wide, "700");
        let view = bench.state.view.take();
        bench.state.lost = Some("終了しました".into());
        bench.sync();
        bench.settle();
        (bench.state.view, bench.state.lost) = (view, None);
        bench.sync();
        bench.settle();
        assert_eq!(bench.send(Event::PointerLeave), []);
        assert_eq!(bench.shown_size(), ["600", "800"]);
    }

    #[test]
    fn a_size_that_was_refused_during_a_freeze_does_not_stay_in_the_fields() {
        let mut bench = Bench::custom(600, 800);
        let [wide, _] = bench.sides();
        bench.write(wide, "700");
        assert_eq!(bench.press(Key::Enter), width(700));
        bench.change(|view| view.frozen = Some(frozen()));
        assert_eq!(bench.shown_size(), ["600", "800"]);
        bench.refuse();
        bench.change(|view| view.frozen = None);
        bench.change(|view| view.viewport = size(700, 800));
        assert_eq!(bench.shown_size(), ["700", "800"]);
    }

    #[test]
    fn a_width_stepped_up_and_down_leaves_the_width_that_another_window_set() {
        let mut bench = Bench::custom(600, 800);
        let [wide, high] = bench.sides();
        bench.click(wide);
        assert_eq!(bench.press(Key::ArrowUp), width(601));
        assert_eq!(bench.press(Key::ArrowDown), width(600));
        bench.change(|view| view.viewport = size(601, 800));
        bench.answer(size(600, 800));
        bench.change(|view| view.viewport = size(900, 800));
        assert_eq!(bench.step_up(high), height(801));
        bench.answer(size(900, 801));
        assert_eq!(bench.shown_size(), ["900", "801"]);
    }

    #[test]
    fn a_width_and_a_height_changed_before_any_view_arrives_both_count() {
        let mut bench = Bench::custom(600, 800);
        let [wide, high] = bench.sides();
        assert_eq!(bench.step_up(wide), width(601));
        assert_eq!(bench.step_up(high), height(801));
        assert_eq!(bench.shown_size(), ["601", "801"]);
        bench.change(|view| view.viewport = size(601, 800));
        assert_eq!(bench.shown_size(), ["601", "801"]);
        bench.answer(size(601, 801));
        assert_eq!(bench.shown_size(), ["601", "801"]);
    }

    #[test]
    fn a_refusal_brings_the_size_of_the_session_back_and_leaves_what_is_typed_after_it() {
        let mut bench = Bench::custom(600, 800);
        let [wide, _] = bench.sides();
        bench.click(wide);
        for stepped in 601..=602 {
            assert_eq!(bench.press(Key::ArrowUp), width(stepped));
        }
        bench.refuse();
        assert_eq!(bench.shown_size(), ["600", "800"]);
        bench.write(wide, "700");
        bench.change(|view| view.revision += 1);
        assert_eq!(bench.shown_size(), ["700", "800"]);
        assert_eq!(bench.press(Key::Enter), width(700));
        bench.refuse();
        assert_eq!(bench.shown_size(), ["600", "800"]);
    }

    enum Delivery {
        View(u64, Viewport),
        Answer(u64, u64, Viewport),
    }

    struct Host {
        asked: Viewport,
        viewport: Viewport,
        revision: u64,
        unanswered: VecDeque<(usize, u64, Viewport)>,
        on_their_way: [VecDeque<Delivery>; 2],
    }

    impl Host {
        fn new() -> Self {
            Self {
                asked: Viewport::DESKTOP,
                viewport: Viewport::DESKTOP,
                revision: 1,
                unanswered: VecDeque::new(),
                on_their_way: Default::default(),
            }
        }

        fn take(&mut self, window: usize, id: u64, action: &Action) {
            self.asked = match action {
                Action::Request(Request::SetViewport { viewport }) => *viewport,
                Action::Request(Request::Resize { width, height }) => size(
                    width.unwrap_or(self.asked.width),
                    height.unwrap_or(self.asked.height),
                ),
                other => panic!("{other:?}"),
            };
            self.unanswered.push_back((window, id, self.asked));
        }

        fn answer_one(&mut self) {
            let Some((window, id, viewport)) = self.unanswered.pop_front() else {
                return;
            };
            self.viewport = viewport;
            self.revision += 1;
            for way in &mut self.on_their_way {
                way.push_back(Delivery::View(self.revision, viewport));
            }
            let answer = Delivery::Answer(id, self.revision, viewport);
            self.on_their_way[window].push_back(answer);
        }

        fn deliver_one(&mut self, window: usize, bench: &mut Bench, leaves_views_out: bool) {
            let way = &mut self.on_their_way[window];
            let (revision, viewport) = match way.pop_front() {
                None => return,
                Some(Delivery::View(revision, viewport)) => {
                    let is_a_view = |next: &Delivery| matches!(next, Delivery::View(..));
                    if leaves_views_out && way.iter().any(is_a_view) {
                        return;
                    }
                    (revision, viewport)
                }
                Some(Delivery::Answer(id, revision, viewport)) => {
                    if bench.state.resized == Asked::Open(id) {
                        bench.state.resized = Asked::Done(id);
                    }
                    (revision, viewport)
                }
            };
            bench.change(|view| {
                if view.revision < revision {
                    (view.revision, view.viewport) = (revision, viewport);
                }
            });
        }
    }

    #[derive(Clone, Copy, Debug)]
    enum Step {
        Raise(usize),
        Lower(usize),
        Type(usize, u32),
        Commit,
        Leave,
        EditTheAddress,
        EditTheAddressByAssistiveTechnology,
        Choose(usize),
        ChooseByAssistiveTechnology(usize),
        Deliver { leaves_views_out: bool },
        AnswerOne,
    }

    impl Step {
        fn thrown(dice: &mut Dice) -> Step {
            match dice.below(20) {
                0..3 => Step::Raise(dice.below(2)),
                3 => Step::Lower(dice.below(2)),
                4..6 => Step::Type(dice.below(2), 100 + dice.below(2_000) as u32),
                6 => Step::Commit,
                7 => Step::Leave,
                8 => Step::Choose(dice.below(PRESETS.len())),
                9 => Step::Choose(CUSTOM_SEGMENT),
                10..13 => Step::Deliver {
                    leaves_views_out: dice.below(2) == 0,
                },
                13 => Step::EditTheAddress,
                14 => Step::EditTheAddressByAssistiveTechnology,
                15..17 => Step::ChooseByAssistiveTechnology(dice.below(CUSTOM_SEGMENT + 1)),
                _ => Step::AnswerOne,
            }
        }
    }

    impl Bench {
        fn what_the_person_changes(&self, step: Step) -> [Option<u32>; 2] {
            let sides = self
                .sides()
                .map(|side| self.tree.get::<NumberInput>(side).unwrap());
            let written = sides.map(|side| side.text().parse::<f64>().unwrap());
            let mut entered = sides.map(|side| side.is_editing());
            let mut next = written;
            let has_sides = !self.tree.is_hidden(self.toolbar.sides);
            match step {
                Step::Raise(side) if has_sides => {
                    entered[side] = true;
                    next[side] += 1.0;
                }
                Step::Lower(side) if has_sides => {
                    entered[side] = true;
                    next[side] -= 1.0;
                }
                Step::Type(side, _) if has_sides => entered[side] = false,
                Step::Choose(segment) | Step::ChooseByAssistiveTechnology(segment)
                    if segment < PRESETS.len() =>
                {
                    let chosen = PRESETS[segment].1;
                    if self.segment() != segment {
                        return [Some(chosen.width), Some(chosen.height)];
                    }
                }
                Step::Choose(_)
                | Step::ChooseByAssistiveTechnology(_)
                | Step::Commit
                | Step::Leave
                | Step::EditTheAddress
                | Step::EditTheAddressByAssistiveTechnology => {}
                _ => return [None, None],
            }
            let longest = [3840.0, 2160.0];
            [0, 1].map(|side| {
                let value = next[side].clamp(200.0, longest[side]);
                (entered[side] && value != sides[side].value()).then_some(value as u32)
            })
        }

        fn take(&mut self, step: Step) -> Vec<Action> {
            let has_sides = !self.tree.is_hidden(self.toolbar.sides);
            match step {
                Step::Raise(side) if has_sides => self.step_up(self.sides()[side]),
                Step::Lower(side) if has_sides => {
                    let mut actions = self.click(self.sides()[side]);
                    actions.extend(self.press(Key::ArrowDown));
                    actions
                }
                Step::Type(side, value) if has_sides => {
                    let mut actions = self.click(self.sides()[side]);
                    actions.extend(self.chord('a'));
                    actions.extend(self.send(Event::Text(value.to_string())));
                    actions
                }
                Step::Commit if has_sides => self.press(Key::Enter),
                Step::Leave => {
                    self.tree.set_focus(None);
                    self.send(Event::PointerLeave)
                }
                Step::EditTheAddress => {
                    let actions = self.chord('l');
                    self.tree.set_focus(None);
                    actions
                }
                Step::EditTheAddressByAssistiveTechnology => {
                    let address = access_id(self.toolbar.address);
                    let actions = self.act_by_technology(accesskit::Action::Focus, address);
                    self.tree.set_focus(None);
                    actions
                }
                Step::Choose(segment) => self.choose(segment),
                Step::ChooseByAssistiveTechnology(segment) => self.choose_by_technology(segment),
                _ => Vec::new(),
            }
        }
    }

    #[test]
    fn each_side_is_the_one_that_reached_the_host_last_in_both_windows() {
        let mut texts = [(); 2].map(|()| TextStore::new(Default::default()));
        for seed in 0..600 {
            let mut dice = Dice::new(seed);
            let mut windows = texts.map(Bench::with);
            let mut host = Host::new();
            let mut steps = Vec::new();
            let mut reached_last = [1280, 800];
            let mut act = |host: &mut Host, windows: &mut [Bench; 2], window: usize, step: Step| {
                let bench = &mut windows[window];
                for (reached, changed) in reached_last
                    .iter_mut()
                    .zip(bench.what_the_person_changes(step))
                {
                    *reached = changed.unwrap_or(*reached);
                }
                let first = bench.requests + 1;
                let actions = bench.take(step);
                for (id, action) in (first..).zip(&actions) {
                    host.take(window, id, action);
                }
                match step {
                    Step::AnswerOne => host.answer_one(),
                    Step::Deliver { leaves_views_out } => {
                        host.deliver_one(window, bench, leaves_views_out);
                    }
                    _ => {}
                }
            };
            for _ in 0..60 {
                let (window, step) = (dice.below(2), Step::thrown(&mut dice));
                steps.push((window, step));
                act(&mut host, &mut windows, window, step);
            }
            for window in [0, 1] {
                act(&mut host, &mut windows, window, Step::Leave);
            }
            while !host.unanswered.is_empty() {
                host.answer_one();
            }
            for window in [0, 1] {
                while !host.on_their_way[window].is_empty() {
                    host.deliver_one(window, &mut windows[window], false);
                }
            }
            let segment = preset_of(host.viewport).unwrap_or(CUSTOM_SEGMENT);
            let expected = (segment, reached_last.map(|side: u32| side.to_string()));
            let told = (segment, digits(host.viewport));
            assert_eq!(told, expected, "seed {seed} after {steps:#?}");
            for bench in &windows {
                let shown = (bench.segment(), bench.shown_size().map(Into::into));
                assert_eq!(shown, expected, "seed {seed} after {steps:#?}");
            }
            texts = windows.map(|bench| bench.text);
        }
    }

    #[test]
    fn annotating_is_switched_on_and_off_by_one_button() {
        let mut bench = Bench::new();
        let annotate = bench.toolbar.annotate;
        assert_eq!(bench.click(annotate), [Action::SetMode(Mode::Annotate)]);
        bench.state.mode = Mode::Annotate;
        bench.change(|view| view.frozen = Some(frozen()));
        assert!(bench.tree.get::<Button>(annotate).unwrap().is_selected());
        assert_eq!(bench.click(annotate), [Action::SetMode(Mode::Browse)]);
        bench.state.mode = Mode::Browse;
        bench.change(|view| {
            view.frozen = None;
            view.load = Load::Blank;
        });
        assert_eq!(bench.click(annotate), []);
    }

    #[test]
    fn a_frozen_page_is_neither_moved_nor_resized() {
        let mut bench = Bench::new();
        bench.state.mode = Mode::Annotate;
        bench.change(|view| view.frozen = Some(frozen()));
        let (back, reload) = (bench.toolbar.back, bench.toolbar.reload);
        assert_eq!(bench.click(back), []);
        assert_eq!(bench.click(reload), []);
        assert_eq!(bench.chord('r'), []);
        assert_eq!(bench.choose(0), []);
        bench.chord('l');
        bench.send(Event::Text("example.com".into()));
        assert_eq!(bench.press(Key::Enter), [Action::Notice(FROZEN.into())]);
        assert_eq!(bench.address(), "example.com");
    }

    #[test]
    fn the_controls_stay_inside_the_narrowest_window() {
        let mut bench = Bench::new();
        bench.choose(CUSTOM_SEGMENT);
        bench.answer(size(1280, 800));
        let narrow = Size::new(super::super::MIN_WINDOW.0 as f32, 480.0);
        bench.tree.prepare(narrow, &mut bench.text);
        let toolbar = &bench.toolbar;
        for id in [
            toolbar.back,
            toolbar.reload,
            toolbar.address,
            toolbar.annotate,
            toolbar.viewports,
            bench.sides()[1],
        ] {
            let rect = bench.tree.window_rect(id).unwrap();
            assert!(rect.x >= 0.0 && rect.right() <= narrow.width, "{rect:?}");
        }
    }
}
