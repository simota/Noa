use noa_gpui_core::style::{AlignItems, FlexDirection, FlexWrap, Size as LayoutSize, length};
use noa_gpui_core::widgets::{
    Button, ButtonClicked, Container, ControlSize, SegmentMode, SegmentStyle, SegmentedControl,
    SelectionChanged, TextChanged, TextField, TextSubmitted, parse_number,
};
use noa_gpui_core::{
    Event, Key, Length, Message, Shortcut, ShortcutPressed, Style, StylePatch, UiTree, WidgetId,
};
use noa_gpui_text::TextStore;
use web_preview::browser::is_blank;
use web_preview::model::{Load, Phase, SessionView, Viewport};
use web_preview::wire::{HistoryStep, Request};

use super::panel::{Action, Asked, Mode, Offered, Panel, UiState};
use super::preview::take_the_input_that_waits;
use crate::chrome::controls::control_size;
use crate::chrome::text::Text;

const ADDRESS_MIN_WIDTH: f32 = 180.0;
const FIELD_MAX_WIDTH: f32 = 4_000.0;
const SIDE_FIELD_WIDTH: f32 = 64.0;
const SHORTEST_SIDE: f64 = 200.0;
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
const APPLY: &str = "適用";
const ANNOTATE: &str = "注釈";
const RESUME: &str = "再開";
const END: &str = "注釈を終える";
const FROZEN: &str = "ページは注釈のために止まっています。注釈を終えてから操作してください";

pub(super) fn is_live(state: &UiState) -> bool {
    state.mode == Mode::Browse
        && state.lost.is_none()
        && state
            .view
            .as_ref()
            .is_some_and(|view| view.phase == Phase::Ready && view.frozen.is_none())
}

pub(super) fn has_a_page(state: &UiState) -> bool {
    let is_there = |view: &SessionView| matches!(view.load, Load::Loaded | Load::Loading);
    is_live(state) && state.view.as_ref().is_some_and(is_there)
}

fn is_frozen(state: &UiState) -> bool {
    let is_there = |view: &SessionView| view.phase == Phase::Ready && view.frozen.is_some();
    state.lost.is_none() && state.view.as_ref().is_some_and(is_there)
}

#[derive(Clone, Copy, PartialEq)]
enum Offer {
    Annotate { target: u64 },
    GiveUpTheFreeze,
    EndAnnotating { target: u64 },
    Resume { target: u64 },
}

impl Offer {
    fn of(state: &UiState) -> Option<Self> {
        let is_awaited = matches!(state.frozen, Asked::Open(_));
        if state.mode == Mode::Annotate && is_awaited {
            return Some(Offer::GiveUpTheFreeze);
        }
        let target = state.view.as_ref()?.target;
        match state.mode {
            Mode::Annotate => Some(Offer::EndAnnotating { target }),
            Mode::Browse if is_frozen(state) => Some(Offer::Resume { target }),
            Mode::Browse => has_a_page(state).then_some(Offer::Annotate { target }),
        }
    }

    fn label(self) -> &'static str {
        match self {
            Offer::Annotate { .. } => ANNOTATE,
            Offer::GiveUpTheFreeze | Offer::EndAnnotating { .. } => END,
            Offer::Resume { .. } => RESUME,
        }
    }

    fn action(self) -> Action {
        match self {
            Offer::Annotate { .. } => Action::SetMode(Mode::Annotate),
            Offer::GiveUpTheFreeze | Offer::EndAnnotating { .. } => Action::SetMode(Mode::Browse),
            Offer::Resume { target } => Action::Request(Request::Unfreeze.at(target)),
        }
    }

    fn is_granted_as(self, next: Option<Self>) -> bool {
        self == Offer::GiveUpTheFreeze && matches!(next, Some(Offer::EndAnnotating { .. }))
    }
}

pub(super) fn reopen(view: &SessionView) -> Option<Request> {
    let open = || Request::Open {
        url: view.url.clone(),
        viewport: None,
    };
    has_an_address(view).then(|| open().at(view.target))
}

pub(super) fn has_an_address(view: &SessionView) -> bool {
    !view.url.is_empty() && !is_blank(&view.url)
}

fn reload(state: &UiState) -> Option<Request> {
    let view = state.view.as_ref()?;
    match (&view.phase, &view.load) {
        (Phase::Crashed { .. }, _) => reopen(view),
        (Phase::Ready, _) if !is_live(state) => None,
        (Phase::Ready, Load::Failed { .. }) => reopen(view),
        (Phase::Ready, Load::Loaded | Load::Loading) => {
            let step = HistoryStep::Reload;
            Some(Request::History { step }.at(view.target))
        }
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

#[derive(Clone, Copy, PartialEq)]
enum Shows {
    TheSession,
    WhatIsTyped,
    WhatWasApplied,
}

#[derive(Clone, Copy, PartialEq)]
enum Address {
    OfTheSession,
    Edited,
    Sent { target: Option<u64> },
}

struct Side {
    field: WidgetId,
    of: fn(Viewport) -> u32,
    longest: f64,
    shows: Shows,
}

impl Side {
    fn composition<'a>(&self, tree: &'a UiTree) -> &'a str {
        tree.get::<TextField>(self.field)
            .map_or("", TextField::composition)
    }

    fn is_composed(&self, tree: &UiTree) -> bool {
        !self.composition(tree).is_empty()
    }

    fn keep_a_composition_without_the_focus(&self, tree: &mut UiTree) {
        let is_left = tree.focused() != Some(self.field);
        if !is_left || self.shows != Shows::WhatIsTyped || !self.is_composed(tree) {
            return;
        }
        tree.update::<TextField, _>(self.field, |field, cx| {
            let mut shown = field.text().to_owned();
            shown.replace_range(field.selection(), field.composition());
            field.set_text(cx, shown);
        });
    }

    fn show(&self, tree: &mut UiTree, length: u32) {
        let length = length.to_string();
        tree.update::<TextField, _>(self.field, |field, cx| {
            if field.text() == length {
                return;
            }
            let was_selected_as_a_whole = field.selection() == (0..field.text().len());
            let whole = 0..length.len();
            field.set_text(cx, length);
            if was_selected_as_a_whole {
                field.select(cx, whole);
            }
        });
    }

    fn follow(&mut self, tree: &mut UiTree, session: Viewport, is_unanswered: bool) {
        if self.shows == Shows::WhatWasApplied && !is_unanswered {
            self.shows = Shows::TheSession;
        }
        if self.shows == Shows::TheSession {
            self.show(tree, (self.of)(session));
        }
    }

    fn apply(&mut self, tree: &mut UiTree) -> Option<u32> {
        if self.shows != Shows::WhatIsTyped {
            return None;
        }
        self.shows = Shows::TheSession;
        let typed = parse_number(tree.get::<TextField>(self.field)?.text(), "")?;
        let length = typed.clamp(SHORTEST_SIDE, self.longest).round() as u32;
        self.shows = Shows::WhatWasApplied;
        self.show(tree, length);
        Some(length)
    }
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
    apply: WidgetId,
    session: Option<Viewport>,
    shown_url: String,
    shown_tab: Option<(u64, u64)>,
    address_is_of_another_tab: bool,
    entered: Address,
    annotating: Offered<Offer>,
    reload_button: Offered<Action>,
    reload_key: Offered<Action>,
    address_on_show: Offered<Action>,
}

impl Toolbar {
    fn requests_offered(&mut self) -> [&mut Offered<Action>; 3] {
        [
            &mut self.reload_button,
            &mut self.reload_key,
            &mut self.address_on_show,
        ]
    }

    fn follow_the_offers(&mut self, state: &UiState) {
        let view = state.view.as_ref();
        let stop_or_reload = step(state, HistoryStep::Stop).or_else(|| reload(state));
        let offers = [stop_or_reload, reload(state), view.and_then(reopen)];
        for (offered, request) in self.requests_offered().into_iter().zip(offers) {
            offered.follow(request.map(Action::Request));
        }

        let (last, next) = (self.annotating.newest().copied(), Offer::of(state));
        if last.is_some_and(|last| last.is_granted_as(next)) {
            self.annotating.go_on_as(next);
        } else {
            self.annotating.follow(next);
        }
    }

    fn follow_the_tab(&mut self, tree: &mut UiTree, state: &UiState) {
        let tab = state.view.as_ref().map(|view| (view.tab, view.turn));
        let last = std::mem::replace(&mut self.shown_tab, tab);
        if last.is_some() && tab.is_some() && last != tab {
            self.address_is_of_another_tab = true;
            self.end_the_typing();
            for side in [&self.width, &self.height] {
                if side.is_composed(tree) {
                    drop_the_composition(tree, side.field);
                }
            }
        }
    }

    pub fn composes(&self, tree: &UiTree) -> bool {
        let sides = [&self.width, &self.height];
        self.composes_an_address(tree) || sides.iter().any(|side| side.is_composed(tree))
    }

    fn composes_an_address(&self, tree: &UiTree) -> bool {
        let field = tree.get::<TextField>(self.address);
        field.is_some_and(|field| !field.composition().is_empty())
    }

    fn follow_url(&mut self, tree: &mut UiTree, view: &SessionView, opened: Asked) {
        let is_composed = self.composes_an_address(tree);
        if is_composed && !self.address_is_of_another_tab {
            return;
        }
        let is_refused = matches!(opened, Asked::Refused(_));
        if is_refused && matches!(self.entered, Address::Sent { .. }) {
            self.entered = Address::Edited;
        }
        let is_another_tab = std::mem::take(&mut self.address_is_of_another_tab);
        let is_another_url = self.shown_url != view.url;
        self.shown_url.clone_from(&view.url);
        let gives_its_place = match self.entered {
            Address::OfTheSession => is_another_url,
            Address::Edited => is_another_url && tree.focused() != Some(self.address),
            Address::Sent { target } => {
                is_another_url || target.is_some_and(|target| target != view.target)
            }
        };
        if gives_its_place || is_another_tab {
            self.entered = Address::OfTheSession;
            if is_composed {
                drop_the_composition(tree, self.address);
            }
            tree.update::<TextField, _>(self.address, |field, cx| {
                let was = field.text();
                let was_selected_as_a_whole =
                    !was.is_empty() && field.selection() == (0..was.len());
                field.set_text(cx, &view.url);
                if was_selected_as_a_whole {
                    field.select(cx, 0..view.url.len());
                }
            });
        }
    }

    /// The sizes are the page's: where only the panel shows, they leave the header's line to
    /// its name, unless a size is being typed there.
    pub fn offer_sizes(&self, tree: &mut UiTree, shows_the_page: bool) {
        let offers = shows_the_page || !tree.is_hidden(self.sides);
        tree.set_hidden(self.viewports, !offers);
    }

    fn both_sides(&mut self) -> [&mut Side; 2] {
        [&mut self.width, &mut self.height]
    }

    fn follow_viewport(&mut self, tree: &mut UiTree, state: &UiState) {
        let viewport = state.view.as_ref().map(|view| view.viewport);
        self.session = viewport.or(self.session);
        let Some(session) = self.session else {
            return;
        };
        let preset = preset_of(session);
        let segment = preset.unwrap_or(CUSTOM_SEGMENT);
        tree.update::<SegmentedControl, _>(self.viewports, |choice, cx| {
            if !choice.selected()[segment] {
                choice.set_selected(cx, &[segment]);
            }
        });
        tree.set_hidden(self.sides, preset.is_some());

        if preset.is_some() || !has_a_page(state) {
            self.end_the_typing();
        }
        let is_unanswered = matches!(state.resized, Asked::Open(_));
        let mut is_any_typed = false;
        for side in self.both_sides() {
            side.follow(tree, session, is_unanswered);
            is_any_typed |= side.shows == Shows::WhatIsTyped;
        }
        tree.set_enabled(self.apply, is_any_typed);
    }

    fn end_the_typing(&mut self) {
        for side in self.both_sides() {
            side.shows = Shows::TheSession;
        }
    }

    pub fn keep_a_composition_without_the_focus(&self, tree: &mut UiTree) {
        for side in [&self.width, &self.height] {
            side.keep_a_composition_without_the_focus(tree);
        }
    }

    fn apply_what_is_typed(&mut self, tree: &mut UiTree) -> Vec<Action> {
        self.keep_a_composition_without_the_focus(tree);
        let [width, height] = self.both_sides().map(|side| side.apply(tree));
        let has_a_side = width.or(height).is_some();
        let resized = has_a_side.then(|| resize(width, height));
        resized.into_iter().collect()
    }

    fn choose_viewport(&mut self, segment: usize) -> Action {
        self.end_the_typing();
        match PRESETS.get(segment) {
            Some(&(_, viewport)) => Action::Request(Request::SetViewport { viewport }),
            None => resize(None, None),
        }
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
        if self.entered != Address::Edited && address == self.shown_url {
            return self.address_on_show.taken().cloned().into_iter().collect();
        }
        self.entered = Address::Sent {
            target: state.view.as_ref().map(|view| view.target),
        };
        vec![Action::Request(Request::Open {
            url: address.to_owned(),
            viewport: None,
        })]
    }

    pub fn edit_address(&self, tree: &mut UiTree) {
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
        let is_a_click = message.downcast_ref::<ButtonClicked>().is_some();
        let is_a_return = message.downcast_ref::<TextSubmitted>().is_some();
        let ways_to_apply = [self.apply, self.width.field, self.height.field];
        if (is_a_click || is_a_return) && ways_to_apply.contains(&source) {
            return self.apply_what_is_typed(tree);
        }
        if message.downcast_ref::<TextChanged>().is_some() {
            if source == self.address {
                self.entered = Address::Edited;
            }
            for side in self.both_sides() {
                if source == side.field {
                    side.shows = Shows::WhatIsTyped;
                }
            }
            return Vec::new();
        }
        if let Some(SelectionChanged(segment)) = message.downcast_ref()
            && source == self.viewports
        {
            return vec![self.choose_viewport(*segment)];
        }
        if message.downcast_ref::<ShortcutPressed>().is_some() {
            if source == self.address {
                self.edit_address(tree);
                return Vec::new();
            }
            let action = if source == self.reload {
                self.reload_key.taken().cloned()
            } else {
                self.press(source, state)
            };
            return action.into_iter().collect();
        }
        if is_a_click {
            return self.press(source, state).into_iter().collect();
        }
        Vec::new()
    }

    fn press(&self, source: WidgetId, state: &UiState) -> Option<Action> {
        if source == self.annotate {
            return self.annotating.taken().copied().map(Offer::action);
        }
        if source == self.reload {
            return self.reload_button.taken().cloned();
        }
        let request = if source == self.back {
            step(state, HistoryStep::Back)
        } else if source == self.forward {
            step(state, HistoryStep::Forward)
        } else {
            None
        };
        request.map(Action::Request)
    }
}

fn drop_the_composition(tree: &mut UiTree, field: WidgetId) {
    tree.update::<TextField, _>(field, |field, cx| {
        field.set_read_only(cx, true);
        field.set_read_only(cx, false);
    });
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

impl Toolbar {
    /// The bar in `parent`, with the choice of a page size at the end of the row `sizes`.
    pub fn build_with_sizes_in(tree: &mut UiTree, parent: WidgetId, sizes: WidgetId) -> Self {
        let bar = Self::bar(tree, parent);
        Self::fill(tree, bar, sizes)
    }

    fn bar(tree: &mut UiTree, parent: WidgetId) -> WidgetId {
        tree.insert(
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
        )
    }

    fn fill(tree: &mut UiTree, bar: WidgetId, sizes: WidgetId) -> Self {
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
        let annotate = button(tree, bar, ANNOTATE);

        let viewports = tree.insert(
            Some(sizes),
            SegmentedControl::new(
                PRESETS.map(|(label, _)| label).into_iter().chain([CUSTOM]),
                SegmentMode::SelectOne,
            )
            .style(SegmentStyle::Underline)
            .control_size(control_size(ControlSize::Small)),
        );
        tree.set_accessible_label(viewports, "画面サイズ");
        let sides = tree.insert(Some(sizes), group());
        let side = |tree: &mut UiTree, longest: f64, label: &str, of| {
            let field = tree.insert(
                Some(sides),
                TextField::new("", crate::appearance::font(SIDE_FIELD_WIDTH)),
            );
            tree.set_accessible_label(field, label);
            Side {
                field,
                of,
                longest,
                shows: Shows::TheSession,
            }
        };
        let width = side(tree, 3840.0, "幅", |viewport| viewport.width);
        tree.insert(Some(sides), Text::Note.label("×"));
        let height = side(tree, 2160.0, "高さ", |viewport| viewport.height);
        let apply = button(tree, sides, APPLY);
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
            apply,
            session: None,
            shown_url: String::new(),
            shown_tab: None,
            address_is_of_another_tab: false,
            entered: Address::OfTheSession,
            annotating: Offered::new(),
            reload_button: Offered::new(),
            reload_key: Offered::new(),
            address_on_show: Offered::new(),
        }
    }
}

impl Panel for Toolbar {
    fn build(tree: &mut UiTree, parent: WidgetId, _state: &UiState) -> Self {
        let bar = Self::bar(tree, parent);
        let sizes = tree.insert(Some(parent), group().wrap(true));
        Self::fill(tree, bar, sizes)
    }

    fn sync(&mut self, tree: &mut UiTree, _text: &mut TextStore, state: &UiState) {
        let loading = step(state, HistoryStep::Stop).is_some();
        tree.update::<Button, _>(self.reload, |button, cx| {
            button.set_label(cx, if loading { STOP } else { RELOAD });
        });
        let offer = Offer::of(state);
        self.follow_the_offers(state);
        for (button, enabled) in [
            (self.back, step(state, HistoryStep::Back).is_some()),
            (self.forward, step(state, HistoryStep::Forward).is_some()),
            (self.reload, loading || reload(state).is_some()),
            (self.annotate, offer.is_some()),
            (self.viewports, is_live(state)),
            (self.sides, has_a_page(state)),
        ] {
            tree.set_enabled(button, enabled);
        }
        tree.update::<Button, _>(self.annotate, |button, cx| {
            button.set_label(cx, offer.map_or(ANNOTATE, Offer::label));
            button.set_selected(cx, state.mode == Mode::Annotate);
        });
        self.follow_the_tab(tree, state);
        if let Some(view) = &state.view {
            self.follow_url(tree, view, state.opened);
        }
        self.follow_viewport(tree, state);
    }

    fn placed(&mut self, _tree: &UiTree) {
        self.annotating.is_drawn();
        for offered in self.requests_offered() {
            offered.is_drawn();
        }
    }

    fn before_input(&mut self, event: &Event, tree: &mut UiTree, _state: &UiState) -> Vec<Action> {
        self.annotating.hear(event);
        for offered in self.requests_offered() {
            offered.hear(event);
        }
        let focused = tree.focused();
        let is_focused = |side: &&mut Side| Some(side.field) == focused;
        let Some(side) = self.both_sides().into_iter().find(is_focused) else {
            return Vec::new();
        };
        match event {
            Event::Composition { text, .. } if !text.is_empty() => side.shows = Shows::WhatIsTyped,
            Event::KeyDown {
                key: Key::Escape, ..
            } if !side.is_composed(tree) => self.end_the_typing(),
            _ => {}
        }
        Vec::new()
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
}

#[cfg(test)]
pub(super) mod story {
    use super::*;

    #[derive(Clone, Debug, PartialEq)]
    pub(in crate::ui) enum What {
        Typed(usize, String),
        Applied,
        GivenUp,
        Chosen(usize),
        Heard(u64, Viewport),
        Answered(u64),
    }

    #[derive(Default)]
    pub(in crate::ui) struct Story(pub Vec<(usize, What)>);

    impl Story {
        fn backwards(
            &self,
            window: usize,
            until: usize,
        ) -> impl Iterator<Item = (usize, &What)> + '_ {
            let is_of_the_window = move |(_, (of, _)): &(usize, &(usize, What))| *of == window;
            let earlier = self.0[..until].iter().enumerate();
            let of_the_window = earlier.filter(is_of_the_window);
            of_the_window.map(|(place, (_, what))| (place, what)).rev()
        }

        fn session(&self, window: usize, until: usize) -> Viewport {
            let heard = self.backwards(window, until).filter_map(|(_, what)| {
                let What::Heard(revision, viewport) = what else {
                    return None;
                };
                Some((*revision, *viewport))
            });
            let newest = heard.max_by_key(|(revision, _)| *revision);
            newest.map_or(Viewport::DESKTOP, |(_, viewport)| viewport)
        }

        pub fn has_sides(&self, window: usize) -> bool {
            self.session(window, self.0.len()).custom
        }

        fn ends_the_typing(&self, window: usize, place: usize) -> bool {
            match self.0[place].1 {
                What::GivenUp | What::Chosen(_) => true,
                What::Heard(..) => !self.session(window, place + 1).custom,
                What::Typed(..) | What::Applied | What::Answered(_) => false,
            }
        }

        fn typed(&self, window: usize, side: usize, until: usize) -> Option<&str> {
            for (place, what) in self.backwards(window, until) {
                match what {
                    What::Typed(of, text) if *of == side => return Some(text),
                    What::Applied => return None,
                    _ if self.ends_the_typing(window, place) => return None,
                    _ => {}
                }
            }
            None
        }

        fn applied(&self, window: usize, until: usize) -> [Option<u32>; 2] {
            [(0, 3840), (1, 2160)].map(|(side, longest)| {
                let written = self.typed(window, side, until)?.parse::<u32>().ok()?;
                Some(written.clamp(200, longest))
            })
        }

        pub fn requests(&self, window: usize, until: usize) -> usize {
            let asks = |(place, what): &(usize, &What)| match what {
                What::Applied => self.applied(window, *place) != [None, None],
                What::Chosen(_) => true,
                _ => false,
            };
            self.backwards(window, until).filter(asks).count()
        }

        fn kept_until_the_answer(&self, window: usize, side: usize) -> Option<u32> {
            let (mut later_answers, end) = (Vec::new(), self.0.len());
            for (place, what) in self.backwards(window, end) {
                match what {
                    What::Answered(id) => later_answers.push((place, *id)),
                    What::Applied if self.typed(window, side, place).is_some() => {
                        let settles_the_newest = |(place, id): &(usize, u64)| {
                            self.requests(window, *place) as u64 == *id
                        };
                        let is_settled = later_answers.iter().any(settles_the_newest);
                        return self.applied(window, place)[side].filter(|_| !is_settled);
                    }
                    _ if self.ends_the_typing(window, place) => return None,
                    _ => {}
                }
            }
            None
        }

        pub fn shown(&self, window: usize) -> [String; 2] {
            let end = self.0.len();
            let session = self.session(window, end);
            [(0, session.width), (1, session.height)].map(|(side, length)| {
                let typed = self.typed(window, side, end).map(str::to_owned);
                let kept = || self.kept_until_the_answer(window, side);
                typed.unwrap_or_else(|| kept().unwrap_or(length).to_string())
            })
        }

        pub fn can_apply(&self, window: usize) -> bool {
            let is_typed = |side| self.typed(window, side, self.0.len()).is_some();
            [0, 1].into_iter().any(is_typed)
        }

        pub fn reached_last(&self) -> [u32; 2] {
            let mut reached = [1280, 800];
            for (place, (window, what)) in self.0.iter().enumerate() {
                let asked = match what {
                    What::Applied => self.applied(*window, place),
                    What::Chosen(segment) => match PRESETS.get(*segment) {
                        Some((_, preset)) => [Some(preset.width), Some(preset.height)],
                        None => [None, None],
                    },
                    _ => continue,
                };
                for (side, length) in reached.iter_mut().zip(asked) {
                    *side = length.unwrap_or(*side);
                }
            }
            reached
        }

        pub fn chosen(&self, window: usize, segment: usize) -> Option<What> {
            let session = self.session(window, self.0.len());
            let shown = preset_of(session).unwrap_or(CUSTOM_SEGMENT);
            (segment != shown).then_some(What::Chosen(segment))
        }

        pub fn asked_by(&self, window: usize, done: Option<&What>) -> Option<Request> {
            let [width, height] = match done? {
                What::Applied => {
                    let applied = self.applied(window, self.0.len());
                    applied.iter().flatten().next()?;
                    applied
                }
                What::Chosen(segment) => match PRESETS.get(*segment) {
                    Some(&(_, viewport)) => return Some(Request::SetViewport { viewport }),
                    None => [None, None],
                },
                _ => return None,
            };
            Some(Request::Resize { width, height })
        }
    }
}

#[cfg(test)]
mod tests {
    use std::collections::VecDeque;
    use std::sync::Arc;

    use noa_gpui_core::widgets::Container;
    use noa_gpui_core::{
        Event, Key, Modifiers, PointerButton, access_id, access_item_id, accesskit,
    };
    use noa_gpui_scene::{Point, Size};
    use web_preview::model::{Feedback, FrozenFrame};

    use super::super::panel::reaches_the_panels_first;
    use super::super::preview::dice::Dice;
    use super::story::{Story, What};
    use super::*;

    const WINDOW: Size = Size::new(900.0, 200.0);

    struct Bench {
        tree: UiTree,
        text: TextStore,
        toolbar: Toolbar,
        state: UiState,
        requests: u64,
    }

    impl Bench {
        fn new() -> Self {
            Self::with(TextStore::new(Default::default()))
        }

        fn with(text: TextStore) -> Self {
            let mut tree = UiTree::new();
            let root = tree.insert(None, Container::column());
            let state = UiState {
                far_host: None,
                carried: None,
                view: Some(view()),
                lost: None,
                mode: Mode::Browse,
                demo: false,
                can_show_pages: true,
                console: Vec::new(),
                network: Vec::new(),
                element: None,
                steps: Default::default(),
                feedback: Feedback::default(),
                prompt: None,
                selected: None,
                still: None,
                body: None,
                connecting: None,
                appearing: None,
                wish: None,
                resized: Asked::Never,
                added: Asked::Never,
                inspected: Asked::Never,
                frozen: Asked::Never,
                opened: Asked::Never,
                wake: Arc::new(|| {}),
            };
            let toolbar = Toolbar::build(&mut tree, root, &state);
            let mut bench = Self {
                tree,
                text,
                toolbar,
                state,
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
            if reaches_the_panels_first(&event) {
                let toolbar = &mut self.toolbar;
                assert_eq!(
                    toolbar.before_input(&event, &mut self.tree, &self.state),
                    []
                );
                self.sync();
            }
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

        fn click_at_the_right_edge_of(&mut self, side: WidgetId) -> Vec<Action> {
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

        fn write_and_return(&mut self, side: WidgetId, length: u32) -> Vec<Action> {
            self.write(side, &length.to_string());
            self.press(Key::Enter)
        }

        fn click_apply(&mut self) -> Vec<Action> {
            self.click(self.toolbar.apply)
        }

        fn can_apply(&self) -> bool {
            self.tree.is_enabled(self.toolbar.apply)
        }

        fn sides(&self) -> [WidgetId; 2] {
            [self.toolbar.width.field, self.toolbar.height.field]
        }

        fn shown_size(&self) -> [&str; 2] {
            self.sides()
                .map(|side| self.tree.get::<TextField>(side).unwrap().text())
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
            appearance: Default::default(),
            now: None,
            load_since: None,
            connection: Default::default(),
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
            live: 1,
            target: 1,
            file_chooser: None,
            recording: None,
            tab: 0,
            turn: 0,
            tabs: Vec::new(),
            agent_waits: None,
            steps: None,
            trial: None,
        }
    }

    fn frozen() -> FrozenFrame {
        FrozenFrame {
            appearance: Default::default(),
            id: 1,
            url: String::new(),
            title: String::new(),
            viewport: Viewport::DESKTOP,
            css_width: 1280.0,
            css_height: 800.0,
            path: "/shots/1.png".into(),
            scroll: None,
            trail: None,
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

    fn aimed(actions: Vec<Action>) -> Vec<Action> {
        let aim = |action| match action {
            Action::Request(request) => Action::Request(request.at(1)),
            other => other,
        };
        actions.into_iter().map(aim).collect()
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
        assert_eq!(bench.click(reload), aimed(history(HistoryStep::Reload)));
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
        assert_eq!(bench.click(reload), aimed(open("http://localhost:3000/")));
        bench.change(|view| {
            view.phase = Phase::Crashed {
                reason: "crash".into(),
            }
        });
        assert_eq!(bench.click(reload), aimed(open("http://localhost:3000/")));
        bench.change(|view| view.url.clear());
        assert_eq!(bench.click(reload), []);
    }

    #[test]
    fn a_blank_popup_without_a_picture_has_no_address_to_open_again() {
        let mut bench = Bench::new();
        let reload = bench.toolbar.reload;
        bench.change(|view| {
            view.url = "about:blank".into();
            view.load = Load::Failed {
                reason: "no picture".into(),
            };
        });
        assert_eq!(bench.click(reload), []);
    }

    #[test]
    fn the_shortcuts_reach_the_address_and_the_history() {
        let mut bench = Bench::new();
        assert_eq!(bench.chord('r'), aimed(history(HistoryStep::Reload)));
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
    fn a_side_that_was_not_changed_follows_another_window_also_while_it_has_the_focus() {
        let ways_to_leave: [fn(&mut Bench, WidgetId) -> Vec<Action>; 3] = [
            |bench, other| bench.click(other),
            |bench, _| bench.press(Key::Tab),
            |bench, _| bench.click(bench.toolbar.address),
        ];
        for (left, elsewhere) in [(0, size(900, 800)), (1, size(600, 900))] {
            for leave in ways_to_leave {
                let mut bench = Bench::custom(600, 800);
                let (side, other) = (bench.sides()[left], bench.sides()[1 - left]);
                bench.click(side);
                bench.change(|view| view.viewport = elsewhere);
                assert_eq!(bench.shown_size(), digits(elsewhere));
                assert_eq!(leave(&mut bench, other), []);
                assert_eq!(bench.shown_size(), digits(elsewhere));
                bench.click(other);
                assert_eq!(bench.press(Key::ArrowUp), []);
                assert_eq!(bench.shown_size(), digits(elsewhere));
                assert!(!bench.can_apply());
            }
        }
    }

    #[test]
    fn no_key_steps_a_side() {
        for at in [0, 1] {
            let mut bench = Bench::custom(600, 800);
            let side = bench.sides()[at];
            for (is_typed, shown) in [(false, ["600", "800"][at]), (true, "700")] {
                if is_typed {
                    bench.write(side, shown);
                }
                for key in [Key::ArrowUp, Key::ArrowDown, Key::PageUp, Key::PageDown] {
                    assert_eq!(bench.press(key), [], "{key:?}");
                    assert_eq!(bench.shown_size()[at], shown, "{key:?}");
                    assert_eq!(bench.can_apply(), is_typed, "{key:?}");
                }
            }
        }
    }

    #[test]
    fn a_change_of_one_side_keeps_the_other_as_another_window_set_it() {
        for (left, elsewhere, length, asked, merged) in [
            (0, size(900, 800), 801, height(801), size(900, 801)),
            (1, size(600, 900), 601, width(601), size(601, 900)),
        ] {
            let mut bench = Bench::custom(600, 800);
            let (side, other) = (bench.sides()[left], bench.sides()[1 - left]);
            bench.click(side);
            bench.change(|view| view.viewport = elsewhere);
            assert_eq!(bench.write_and_return(other, length), asked);
            bench.answer(merged);
            assert_eq!(bench.shown_size(), digits(merged));
        }
    }

    #[test]
    fn a_side_that_was_typed_is_applied_although_another_window_set_it() {
        for leave_at_the_edge in [false, true] {
            let mut bench = Bench::custom(600, 800);
            let [wide, high] = bench.sides();
            bench.write(wide, "700");
            bench.change(|view| view.viewport = size(900, 800));
            let sent = if leave_at_the_edge {
                bench.click_at_the_right_edge_of(high)
            } else {
                bench.click(high)
            };
            assert_eq!(sent, []);
            assert_eq!(bench.shown_size(), ["700", "800"]);
            assert_eq!(bench.click_apply(), width(700));
            assert_eq!(bench.shown_size()[0], "700");
            bench.answer(size(700, 800));
            assert_eq!(bench.shown_size(), ["700", "800"]);
            bench.click(high);
            assert_eq!(bench.press(Key::ArrowUp), []);
        }
    }

    #[test]
    fn an_answer_to_an_earlier_size_does_not_undo_the_later_ones() {
        let mut bench = Bench::custom(600, 800);
        let [wide, high] = bench.sides();
        for length in 601..=603 {
            assert_eq!(bench.write_and_return(wide, length), width(length));
        }
        bench.change(|view| view.viewport = size(601, 800));
        assert_eq!(bench.write_and_return(high, 801), height(801));
        bench.change(|view| view.viewport = size(602, 800));
        assert_eq!(bench.shown_size(), ["603", "801"]);
        assert_eq!(bench.write_and_return(high, 802), height(802));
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
                assert!(!bench.can_apply(), "{way}");
                assert_eq!(bench.write_and_return(high, 801), height(801), "{way}");
            }
        }
    }

    #[test]
    fn a_side_typed_before_the_page_was_gone_is_neither_kept_nor_applied_after_it() {
        let failed = Load::Failed {
            reason: "net::ERR".into(),
        };
        for gone in [failed, Load::Blank] {
            for (typed, elsewhere, asked) in [
                (0, size(950, 800), height(900)),
                (1, size(600, 950), width(900)),
            ] {
                let mut bench = Bench::custom(600, 800);
                let (side, other) = (bench.sides()[typed], bench.sides()[1 - typed]);
                bench.write(side, "700");
                bench.change(|view| view.load = Load::Loading);
                assert_eq!(bench.shown_size()[typed], "700", "{gone:?}");
                assert!(bench.can_apply(), "{gone:?}");
                bench.change(|view| view.load = gone.clone());
                for _ in 0..2 {
                    assert_eq!(bench.shown_size(), ["600", "800"], "{gone:?}");
                    assert!(!bench.can_apply(), "{gone:?}");
                    assert_eq!(bench.click_apply(), [], "{gone:?}");
                    bench.write(side, "700");
                }
                for load in [Load::Loading, Load::Loaded] {
                    bench.change(|view| view.load = load);
                }
                bench.change(|view| view.viewport = elsewhere);
                assert_eq!(bench.shown_size(), digits(elsewhere), "{gone:?}");
                assert_eq!(bench.write_and_return(other, 900), asked, "{gone:?}");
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
        assert_eq!(bench.shown_size(), ["600", "800"]);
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
    fn a_width_applied_up_and_down_leaves_the_width_that_another_window_set() {
        let mut bench = Bench::custom(600, 800);
        let [wide, high] = bench.sides();
        assert_eq!(bench.write_and_return(wide, 601), width(601));
        assert_eq!(bench.write_and_return(wide, 600), width(600));
        bench.change(|view| view.viewport = size(601, 800));
        bench.answer(size(600, 800));
        bench.change(|view| view.viewport = size(900, 800));
        assert_eq!(bench.write_and_return(high, 801), height(801));
        bench.answer(size(900, 801));
        assert_eq!(bench.shown_size(), ["900", "801"]);
    }

    #[test]
    fn a_width_and_a_height_changed_before_any_view_arrives_both_count() {
        let mut bench = Bench::custom(600, 800);
        let [wide, high] = bench.sides();
        assert_eq!(bench.write_and_return(wide, 601), width(601));
        assert_eq!(bench.write_and_return(high, 801), height(801));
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
        for length in 601..=602 {
            assert_eq!(bench.write_and_return(wide, length), width(length));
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

    #[test]
    fn what_a_side_holds_is_applied_within_the_range_of_the_browser() {
        for (typed, lengths) in [
            ("1", [Some(200); 2]),
            ("9999", [Some(3840), Some(2160)]),
            (" 700.4 ", [Some(700); 2]),
            ("", [None; 2]),
            ("幅", [None; 2]),
        ] {
            for at in [0, 1] {
                let mut bench = Bench::custom(600, 800);
                let side = bench.sides()[at];
                bench.write(side, "1");
                bench.chord('a');
                match typed {
                    "" => bench.press(Key::Backspace),
                    _ => bench.send(Event::Text(typed.into())),
                };
                assert!(bench.can_apply(), "{typed:?}");
                let asked = lengths[at].map(|length| [width(length), height(length)][at].clone());
                assert_eq!(bench.click_apply(), asked.unwrap_or_default(), "{typed:?}");
                let shown = lengths[at].unwrap_or([600, 800][at]).to_string();
                assert_eq!(bench.shown_size()[at], shown, "{typed:?}");
                assert!(!bench.can_apply(), "{typed:?}");
            }
        }
    }

    #[test]
    fn a_side_without_a_number_is_left_out_of_what_is_applied() {
        for (at, asked) in [(0, height(700)), (1, width(700))] {
            let mut bench = Bench::custom(600, 800);
            let (side, other) = (bench.sides()[at], bench.sides()[1 - at]);
            bench.write(side, "?");
            bench.write(other, "700");
            assert_eq!(bench.press(Key::Enter), asked);
            assert_eq!(bench.shown_size()[at], ["600", "800"][at]);
            assert_eq!(bench.shown_size()[1 - at], "700");
        }
    }

    #[test]
    fn a_side_that_is_selected_as_a_whole_stays_so_when_another_window_sets_it() {
        for (at, elsewhere) in [(0, size(1000, 800)), (1, size(600, 1000))] {
            let mut bench = Bench::custom(600, 800);
            let side = bench.sides()[at];
            bench.click(side);
            bench.chord('a');
            bench.change(|view| view.viewport = elsewhere);
            assert_eq!(bench.shown_size(), digits(elsewhere));
            bench.send(Event::Text("7".into()));
            assert_eq!(bench.shown_size()[at], "7");
        }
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

        fn deliver_one(
            &mut self,
            window: usize,
            bench: &mut Bench,
            leaves_views_out: bool,
        ) -> Vec<What> {
            let way = &mut self.on_their_way[window];
            let mut told = Vec::new();
            let (revision, viewport) = match way.pop_front() {
                None => return told,
                Some(Delivery::View(revision, viewport)) => {
                    let is_a_view = |next: &Delivery| matches!(next, Delivery::View(..));
                    if leaves_views_out && way.iter().any(is_a_view) {
                        return told;
                    }
                    (revision, viewport)
                }
                Some(Delivery::Answer(id, revision, viewport)) => {
                    if bench.state.resized == Asked::Open(id) {
                        bench.state.resized = Asked::Done(id);
                    }
                    told.push(What::Answered(id));
                    (revision, viewport)
                }
            };
            told.push(What::Heard(revision, viewport));
            bench.change(|view| {
                if view.revision < revision {
                    (view.revision, view.viewport) = (revision, viewport);
                }
            });
            told
        }
    }

    const TEXTS: [&str; 10] = [
        "", "?", "1", "199", "200", "600", "700", "2160", "2161", "3841",
    ];

    #[derive(Clone, Copy, Debug)]
    enum Step {
        Type(usize, &'static str),
        GoInto(usize),
        Return(usize),
        Escape(usize),
        ClickApply,
        ApplyByAssistiveTechnology,
        PressAnArrow(usize, Key),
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
            let side = dice.below(2);
            match dice.below(32) {
                0..8 => Step::Type(side, dice.one_of(&TEXTS)),
                8..10 => Step::Return(side),
                10..13 => Step::ClickApply,
                13 => Step::ApplyByAssistiveTechnology,
                14 => Step::Escape(side),
                15 => Step::GoInto(side),
                16 => Step::PressAnArrow(side, dice.one_of(&[Key::ArrowUp, Key::ArrowDown])),
                17 => Step::Leave,
                18 => Step::EditTheAddress,
                19 => Step::EditTheAddressByAssistiveTechnology,
                20 => Step::Choose(dice.below(PRESETS.len())),
                21..23 => Step::Choose(CUSTOM_SEGMENT),
                23..25 => Step::ChooseByAssistiveTechnology(dice.below(CUSTOM_SEGMENT + 1)),
                25..29 => Step::Deliver {
                    leaves_views_out: dice.below(2) == 0,
                },
                _ => Step::AnswerOne,
            }
        }
    }

    impl Bench {
        fn take(&mut self, step: Step) -> Vec<Action> {
            let has_sides = !self.tree.is_hidden(self.toolbar.sides);
            match step {
                Step::Type(at, text) if has_sides => {
                    self.write(self.sides()[at], "0");
                    self.chord('a');
                    match text {
                        "" => self.press(Key::Backspace),
                        _ => self.send(Event::Text(text.into())),
                    }
                }
                Step::GoInto(at) if has_sides => self.click(self.sides()[at]),
                Step::Return(at) if has_sides => self.go_into_and_press(at, Key::Enter),
                Step::Escape(at) if has_sides => self.go_into_and_press(at, Key::Escape),
                Step::PressAnArrow(at, key) if has_sides => self.go_into_and_press(at, key),
                Step::ClickApply if has_sides => self.click_apply(),
                Step::ApplyByAssistiveTechnology if has_sides => {
                    let apply = access_id(self.toolbar.apply);
                    self.act_by_technology(accesskit::Action::Click, apply)
                }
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

        fn go_into_and_press(&mut self, at: usize, key: Key) -> Vec<Action> {
            let mut actions = self.click(self.sides()[at]);
            actions.extend(self.press(key));
            actions
        }
    }

    impl Step {
        fn does(self, story: &Story, window: usize) -> Option<What> {
            let has_sides = story.has_sides(window);
            match self {
                Step::Type(side, text) if has_sides => Some(What::Typed(side, text.into())),
                Step::Return(_) | Step::ClickApply | Step::ApplyByAssistiveTechnology
                    if has_sides =>
                {
                    Some(What::Applied)
                }
                Step::Escape(_) if has_sides => Some(What::GivenUp),
                Step::Choose(segment) | Step::ChooseByAssistiveTechnology(segment) => {
                    story.chosen(window, segment)
                }
                _ => None,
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
            let mut story = Story::default();
            let mut steps = Vec::new();
            let act = |host: &mut Host,
                       windows: &mut [Bench; 2],
                       story: &mut Story,
                       steps: &mut Vec<(usize, Step)>,
                       window: usize,
                       step: Step| {
                steps.push((window, step));
                let done = step.does(story, window);
                let expected = story.asked_by(window, done.as_ref());
                let bench = &mut windows[window];
                let first = bench.requests + 1;
                let actions = bench.take(step);
                let expected = Vec::from_iter(expected.map(Action::Request));
                assert_eq!(actions, expected, "seed {seed} after {steps:#?}");
                for (id, action) in (first..).zip(&actions) {
                    host.take(window, id, action);
                }
                story.0.extend(done.map(|what| (window, what)));
                match step {
                    Step::AnswerOne => host.answer_one(),
                    Step::Deliver { leaves_views_out } => {
                        let told = host.deliver_one(window, bench, leaves_views_out);
                        story.0.extend(told.into_iter().map(|what| (window, what)));
                    }
                    _ => {}
                }
                let shown = bench.shown_size().map(str::to_owned);
                assert_eq!(shown, story.shown(window), "seed {seed} after {steps:#?}");
                let can_apply = story.can_apply(window);
                assert_eq!(bench.can_apply(), can_apply, "seed {seed} after {steps:#?}");
            };
            for _ in 0..60 {
                let (window, step) = (dice.below(2), Step::thrown(&mut dice));
                act(
                    &mut host,
                    &mut windows,
                    &mut story,
                    &mut steps,
                    window,
                    step,
                );
            }
            for window in [0, 1] {
                let last = dice.one_of(&[Step::ClickApply, Step::Escape(0), Step::Return(1)]);
                act(
                    &mut host,
                    &mut windows,
                    &mut story,
                    &mut steps,
                    window,
                    last,
                );
            }
            while !host.unanswered.is_empty() {
                host.answer_one();
            }
            for window in [0, 1] {
                while !host.on_their_way[window].is_empty() {
                    let leaves_views_out = false;
                    let step = Step::Deliver { leaves_views_out };
                    act(
                        &mut host,
                        &mut windows,
                        &mut story,
                        &mut steps,
                        window,
                        step,
                    );
                }
            }
            let segment = preset_of(host.viewport).unwrap_or(CUSTOM_SEGMENT);
            let expected = (segment, story.reached_last().map(|side| side.to_string()));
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

    fn hear_of_a_freeze(view: &mut SessionView) {
        (view.frozen, view.target) = (Some(frozen()), view.target + 1);
    }

    fn hear_that_it_goes_on(view: &mut SessionView) {
        (view.frozen, view.live, view.target) = (None, view.live + 1, view.target + 1);
    }

    fn resume(bench: &mut Bench) -> Action {
        Action::Request(Request::Unfreeze.at(bench.view().target))
    }

    #[test]
    fn a_page_that_another_window_froze_is_resumed_by_the_button_that_annotates() {
        for load in [Load::Loaded, Load::Loading, Load::Blank] {
            let mut bench = Bench::new();
            let button = bench.toolbar.annotate;
            let label = |bench: &Bench| {
                let button = bench.tree.get::<Button>(button).unwrap();
                button.label().to_owned()
            };
            assert_eq!(label(&bench), "注釈");
            bench.change(|view| view.load = load);
            bench.change(hear_of_a_freeze);
            assert_eq!(label(&bench), "再開");
            assert!(bench.tree.is_enabled(button));
            assert!(!bench.tree.get::<Button>(button).unwrap().is_selected());
            let resumed = [resume(&mut bench)];
            assert_eq!(bench.click(button), resumed);
            bench.change(|view| {
                hear_that_it_goes_on(view);
                view.load = Load::Loaded;
            });
            assert_eq!(label(&bench), "注釈");
            assert_eq!(bench.click(button), [Action::SetMode(Mode::Annotate)]);

            bench.change(hear_of_a_freeze);
            let resumed = [resume(&mut bench)];
            let click = accesskit::Action::Click;
            assert_eq!(bench.act_by_technology(click, access_id(button)), resumed);
            bench.tree.set_focus(Some(button));
            assert_eq!(bench.press(Key::Space), resumed);
        }
    }

    #[test]
    fn a_page_that_is_gone_or_annotated_here_is_not_resumed() {
        let mut bench = Bench::new();
        let button = bench.toolbar.annotate;
        bench.change(hear_of_a_freeze);
        bench.change(|view| {
            let reason = "ページがクラッシュしました".into();
            view.phase = Phase::Crashed { reason };
        });
        assert_eq!(bench.click(button), []);
        bench.change(|view| view.phase = Phase::Ready);
        bench.state.lost = Some("終了しました".into());
        bench.sync();
        bench.settle();
        assert_eq!(bench.click(button), []);
        bench.state.lost = None;
        bench.state.mode = Mode::Annotate;
        bench.sync();
        bench.settle();
        assert_eq!(bench.click(button), [Action::SetMode(Mode::Browse)]);
    }

    #[test]
    fn a_click_that_began_on_the_other_word_neither_freezes_nor_resumes() {
        let hears: [fn(&mut SessionView); 2] = [hear_of_a_freeze, hear_that_it_goes_on];
        for begins_frozen in [false, true] {
            for is_drawn_in_between in [false, true] {
                let mut bench = Bench::new();
                if begins_frozen {
                    bench.change(hear_of_a_freeze);
                }
                let rect = bench.tree.window_rect(bench.toolbar.annotate).unwrap();
                let pos = Point::new(rect.x + 5.0, rect.y + 5.0);
                let button = PointerButton::Primary;
                let hear = hears[usize::from(begins_frozen)];
                if is_drawn_in_between {
                    bench.send(Event::PointerDown { pos, button });
                    bench.change(hear);
                    assert_eq!(bench.send(Event::PointerUp { pos, button }), []);
                } else {
                    hear(bench.view());
                    bench.sync();
                    assert_eq!(bench.click_at(pos), []);
                }
                let expected = if begins_frozen {
                    Action::SetMode(Mode::Annotate)
                } else {
                    resume(&mut bench)
                };
                assert_eq!(bench.click_at(pos), [expected]);
            }
        }
    }

    #[test]
    fn nothing_done_while_the_button_is_held_makes_its_click_count_for_another_word() {
        type Act = fn(&mut Bench);
        let key: Act = |bench| drop(bench.press(Key::ArrowLeft));
        let another_button: Act = |bench| {
            let (pos, button) = (Point::new(1.0, 1.0), PointerButton::Secondary);
            bench.send(Event::PointerDown { pos, button });
        };
        let text: Act = |bench| drop(bench.send(Event::Text("a".into())));
        let hears: [fn(&mut SessionView); 2] = [hear_of_a_freeze, hear_that_it_goes_on];
        for begins_frozen in [false, true] {
            for (place, act) in [key, another_button, text].into_iter().enumerate() {
                for acts_before_the_view in [false, true] {
                    let mut bench = Bench::new();
                    if begins_frozen {
                        bench.change(hear_of_a_freeze);
                    }
                    let rect = bench.tree.window_rect(bench.toolbar.annotate).unwrap();
                    let pos = Point::new(rect.x + 5.0, rect.y + 5.0);
                    let button = PointerButton::Primary;
                    bench.send(Event::PointerDown { pos, button });
                    if acts_before_the_view {
                        act(&mut bench);
                    }
                    bench.change(hears[usize::from(begins_frozen)]);
                    if !acts_before_the_view {
                        act(&mut bench);
                    }
                    let sent = bench.send(Event::PointerUp { pos, button });
                    assert_eq!(sent, [], "{begins_frozen}, {place}, {acts_before_the_view}");
                    assert_eq!(bench.click_at(pos).len(), 1);
                }
            }
        }
    }

    fn hear_of_another_freeze(view: &mut SessionView) {
        hear_that_it_goes_on(view);
        hear_of_a_freeze(view);
        let id = frozen().id + 1;
        view.frozen = Some(FrozenFrame { id, ..frozen() });
    }

    #[test]
    fn a_click_does_not_count_once_its_word_was_replaced_even_if_the_word_is_back() {
        type Views = &'static [fn(&mut SessionView)];
        let resumed = Action::Request(Request::Unfreeze);
        let annotated = Action::SetMode(Mode::Annotate);
        let ended = Action::SetMode(Mode::Browse);
        let (browse, annotate) = (Mode::Browse, Mode::Annotate);
        let stories: [(Mode, bool, Views, Action); 6] = [
            (browse, false, &[hear_that_it_goes_on], annotated.clone()),
            (annotate, false, &[hear_that_it_goes_on], ended.clone()),
            (
                browse,
                true,
                &[hear_that_it_goes_on, hear_of_another_freeze],
                resumed.clone(),
            ),
            (browse, true, &[hear_of_another_freeze], resumed),
            (annotate, true, &[hear_of_another_freeze], ended),
            (
                browse,
                false,
                &[hear_of_a_freeze, hear_that_it_goes_on],
                annotated,
            ),
        ];
        for (mode, begins_frozen, views, expected) in stories {
            for is_drawn_in_between in [false, true] {
                let mut bench = Bench::new();
                bench.state.mode = mode;
                bench.change(|_| {});
                if begins_frozen {
                    bench.change(hear_of_a_freeze);
                }
                let rect = bench.tree.window_rect(bench.toolbar.annotate).unwrap();
                let pos = Point::new(rect.x + 5.0, rect.y + 5.0);
                let button = PointerButton::Primary;
                bench.send(Event::PointerDown { pos, button });
                for hear in views {
                    hear(bench.view());
                    bench.sync();
                    if is_drawn_in_between {
                        bench.settle();
                    }
                }
                let released = bench.send(Event::PointerUp { pos, button });
                assert_eq!(released, [], "{expected:?}, {is_drawn_in_between}");
                let expected = match expected.asked() {
                    Some(_) => resume(&mut bench),
                    None => expected.clone(),
                };
                assert_eq!(bench.click_at(pos), [expected]);
            }
        }
    }

    #[test]
    fn a_view_that_leaves_the_word_alone_leaves_its_click_alone() {
        type Change = fn(&mut SessionView);
        let new_title: Change = |view| view.title.push('題');
        let ended = Action::SetMode(Mode::Browse);
        let stories: [(Mode, Change, Change, Action); 3] = [
            (
                Mode::Browse,
                |_| {},
                new_title,
                Action::SetMode(Mode::Annotate),
            ),
            (
                Mode::Browse,
                hear_of_a_freeze,
                new_title,
                Action::Request(Request::Unfreeze.at(2)),
            ),
            (Mode::Annotate, hear_of_a_freeze, new_title, ended),
        ];
        for (mode, before, meanwhile, expected) in stories {
            let mut bench = Bench::new();
            bench.state.mode = mode;
            bench.change(before);
            let rect = bench.tree.window_rect(bench.toolbar.annotate).unwrap();
            let pos = Point::new(rect.x + 5.0, rect.y + 5.0);
            let button = PointerButton::Primary;
            bench.send(Event::PointerDown { pos, button });
            bench.change(meanwhile);
            assert_eq!(bench.send(Event::PointerUp { pos, button }), [expected]);
        }
    }

    #[test]
    fn a_click_that_gives_the_awaited_freeze_up_goes_on_until_that_freeze_has_ended() {
        type News = fn(&mut Bench);
        let picture: News = |bench| hear_of_a_freeze(bench.view());
        let other_picture: News = |bench| hear_of_another_freeze(bench.view());
        let granted: News = |bench| bench.state.frozen = Asked::Done(1);
        let refused: News = |bench| {
            bench.state.frozen = Asked::Refused(1);
            bench.state.mode = Mode::Browse;
        };
        let stories: [(&[News], bool); 6] = [
            (&[], true),
            (&[picture], true),
            (&[picture, granted], true),
            (&[picture, other_picture], true),
            (&[picture, granted, other_picture], false),
            (&[picture, refused], false),
        ];
        for (place, (news, counts)) in stories.into_iter().enumerate() {
            for is_drawn_in_between in [false, true] {
                let mut bench = Bench::new();
                bench.state.mode = Mode::Annotate;
                bench.state.frozen = Asked::Open(1);
                bench.change(|_| {});
                let rect = bench.tree.window_rect(bench.toolbar.annotate).unwrap();
                let pos = Point::new(rect.x + 5.0, rect.y + 5.0);
                let button = PointerButton::Primary;
                bench.send(Event::PointerDown { pos, button });
                for hear in news {
                    hear(&mut bench);
                    bench.sync();
                    if is_drawn_in_between {
                        bench.settle();
                    }
                }
                let ended = [Action::SetMode(Mode::Browse)];
                let released = bench.send(Event::PointerUp { pos, button });
                let story = format!("{place}, {is_drawn_in_between}");
                assert_eq!(released, ended[..usize::from(counts)], "{story}");
            }
        }
    }

    #[test]
    fn a_key_counts_for_the_word_it_was_pressed_on_also_while_the_button_is_held() {
        let mut bench = Bench::new();
        let button = bench.toolbar.annotate;
        let rect = bench.tree.window_rect(button).unwrap();
        let pos = Point::new(rect.x + 5.0, rect.y + 5.0);
        let primary = PointerButton::Primary;
        bench.send(Event::PointerDown {
            pos,
            button: primary,
        });
        bench.change(hear_of_a_freeze);
        bench.tree.set_focus(Some(button));
        let resumed = [resume(&mut bench)];
        assert_eq!(bench.press(Key::Space), resumed);
        let released = Event::PointerUp {
            pos,
            button: primary,
        };
        assert_eq!(bench.send(released), []);

        hear_that_it_goes_on(bench.view());
        bench.sync();
        assert_eq!(bench.press(Key::Space), []);
        assert_eq!(bench.press(Key::Space), [Action::SetMode(Mode::Annotate)]);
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
            toolbar.apply,
        ] {
            let rect = bench.tree.window_rect(id).unwrap();
            assert!(rect.x >= 0.0 && rect.right() <= narrow.width, "{rect:?}");
        }
    }

    #[test]
    fn an_address_typed_before_the_first_view_or_during_a_reconnect_stays() {
        let mut bench = Bench::new();
        for tab in [3, 1] {
            bench.state.view = None;
            bench.sync();
            bench.settle();
            bench.chord('l');
            bench.send(Event::Text("exam".into()));
            let mut next = view();
            next.tab = tab;
            bench.state.view = Some(next);
            bench.sync();
            bench.settle();
            assert_eq!(bench.address(), "exam", "{tab}");
        }
    }

    #[test]
    fn another_tab_shows_its_own_address_and_size_whatever_was_being_typed() {
        let mut bench = Bench::custom(600, 800);
        bench.change(|view| view.tab = 1);
        let [side, _] = bench.sides();
        bench.write(side, "700");
        bench.chord('l');
        bench.send(Event::Text("exam".into()));
        bench.change(|view| {
            view.tab = 2;
            view.viewport = size(500, 400);
            view.url = "http://localhost:3000/other".into();
        });
        assert_eq!(bench.address(), "http://localhost:3000/other");
        assert_eq!(bench.shown_size(), ["500", "400"]);
        assert!(!bench.tree.is_enabled(bench.toolbar.apply));
    }

    #[test]
    fn a_composed_address_does_not_stay_over_the_page_of_another_tab() {
        for url in ["http://localhost:3000/other", ""] {
            let mut bench = Bench::new();
            bench.change(|view| (view.tab, view.url) = (1, String::new()));
            bench.chord('l');
            bench.send(Event::Composition {
                text: "へんかん".into(),
                cursor: None,
            });
            bench.change(|view| (view.tab, view.url) = (2, url.into()));
            assert_eq!(bench.address(), url);
            let field = bench.tree.get::<TextField>(bench.toolbar.address).unwrap();
            assert_eq!(field.composition(), "");
        }
    }

    #[test]
    fn a_composed_side_does_not_stay_over_the_size_of_another_tab() {
        for width in [600, 500] {
            let mut bench = Bench::custom(600, 800);
            bench.change(|view| view.tab = 1);
            let [side, _] = bench.sides();
            bench.tree.set_focus(Some(side));
            bench.send(Event::Composition {
                text: "７".into(),
                cursor: None,
            });
            bench.change(|view| (view.tab, view.viewport) = (2, size(width, 800)));
            let field = bench.tree.get::<TextField>(side).unwrap();
            assert_eq!(
                (field.text(), field.composition()),
                (&*width.to_string(), "")
            );
        }
    }

    #[test]
    fn a_tab_that_was_left_and_is_back_shows_its_own_address() {
        let mut bench = Bench::new();
        bench.change(|view| (view.tab, view.turn) = (4, 1));
        bench.chord('l');
        bench.send(Event::Text("exam".into()));
        bench.change(|view| view.turn = 3);
        assert_eq!(bench.address(), "http://localhost:3000/");
    }
}
