use std::sync::Arc;

use noa_gpui_core::style::{AlignItems, FlexDirection, FlexWrap, Size as LayoutSize, length};
use noa_gpui_core::widgets::{
    Button, ButtonClicked, Container, ControlSize, NumberInput, SegmentMode, SegmentedControl,
    SelectionChanged, TextChanged, TextField, TextSubmitted, ValueChanged,
};
use noa_gpui_core::{
    Length, Message, Shortcut, ShortcutPressed, Style, StylePatch, UiTree, WidgetId,
};
use noa_gpui_text::TextStore;
use web_preview::model::{Load, Phase, SessionView, Viewport};
use web_preview::wire::{HistoryStep, Request};

use super::panel::{Action, Mode, Panel, UiState};
use crate::chrome::controls::control_size;
use crate::chrome::text::Text;

const ADDRESS_MIN_WIDTH: f32 = 180.0;
const FIELD_MAX_WIDTH: f32 = 4_000.0;
const SIDE_FIELD_WIDTH: f32 = 84.0;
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

struct Side {
    field: WidgetId,
    of: fn(Viewport) -> u32,
    settled: f64,
    is_behind: bool,
}

impl Side {
    fn can_follow(&self, tree: &UiTree) -> bool {
        self.is_behind
            && tree
                .get::<NumberInput>(self.field)
                .is_some_and(|input| !input.is_editing() && input.value() == self.settled)
    }

    fn shows(&self, tree: &UiTree, viewport: Viewport) -> bool {
        let side = (self.of)(viewport);
        tree.get::<NumberInput>(self.field).is_some_and(|input| {
            input.value() == f64::from(side) && input.text() == side.to_string()
        })
    }

    fn follow(&mut self, tree: &mut UiTree, viewport: Viewport) {
        self.is_behind = false;
        tree.update::<NumberInput, _>(self.field, |input, cx| {
            input.set_value(cx, (self.of)(viewport).into());
            self.settled = input.value();
        });
    }

    fn wanted(&self, tree: &UiTree, viewport: Viewport) -> Option<u32> {
        let value = tree.get::<NumberInput>(self.field)?.value();
        let is_unchanged = value == self.settled;
        Some(if self.is_behind && is_unchanged {
            (self.of)(viewport)
        } else {
            value as u32
        })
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
    shown_url: String,
    edited: bool,
    shown_viewport: Option<Viewport>,
    is_custom: bool,
    asked: Vec<Viewport>,
    wake: Arc<dyn Fn() + Send + Sync>,
}

impl Toolbar {
    fn leave_custom(&mut self) {
        self.is_custom = false;
        self.asked.clear();
    }

    fn is_an_answer(&mut self, viewport: Viewport) -> bool {
        let answered = self.asked.iter().rposition(|asked| *asked == viewport);
        if let Some(last) = answered {
            self.asked.drain(..=last);
        }
        answered.is_some()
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

    fn follow_viewport(&mut self, tree: &mut UiTree, viewport: Viewport) {
        if self.shown_viewport != Some(viewport) {
            self.shown_viewport = Some(viewport);
            if !self.is_an_answer(viewport) {
                self.leave_custom();
                self.width.is_behind = true;
                self.height.is_behind = true;
            }
        }
        let custom = self.is_custom || preset_of(viewport).is_none();
        let segment = match preset_of(viewport) {
            Some(preset) if !custom => preset,
            _ => CUSTOM_SEGMENT,
        };
        tree.update::<SegmentedControl, _>(self.viewports, |choice, cx| {
            choice.set_selected(cx, &[segment]);
        });
        tree.set_hidden(self.sides, !custom);
    }

    fn wanted_size(&self, tree: &UiTree, state: &UiState) -> Option<(u32, u32)> {
        let viewport = state.view.as_ref()?.viewport;
        let side = |side: &Side| side.wanted(tree, viewport);
        Some((side(&self.width)?, side(&self.height)?))
    }

    fn side_in(&mut self, field: WidgetId) -> Option<&mut Side> {
        [&mut self.width, &mut self.height]
            .into_iter()
            .find(|side| side.field == field)
    }

    fn follow_sides(&mut self, tree: &mut UiTree, state: &UiState) {
        let Some(viewport) = self.shown_viewport else {
            return;
        };
        let are_taken_away = !is_live(state) || tree.is_hidden(self.sides);
        if are_taken_away {
            self.asked.clear();
        }
        for side in [&mut self.width, &mut self.height] {
            if side.can_follow(tree) || (are_taken_away && !side.shows(tree, viewport)) {
                side.follow(tree, viewport);
            }
        }
    }

    fn ask_custom(&mut self, tree: &UiTree, state: &UiState) -> Vec<Action> {
        let Some((width, height)) = self.wanted_size(tree, state) else {
            return Vec::new();
        };
        match Viewport::custom(width, height) {
            Ok(asked) => {
                self.is_custom = true;
                self.asked.push(asked);
                vec![Action::Request(Request::SetViewport { viewport: asked })]
            }
            Err(error) => vec![Action::Notice(error.message)],
        }
    }

    fn choose_viewport(&mut self, segment: usize, tree: &UiTree, state: &UiState) -> Vec<Action> {
        match PRESETS.get(segment) {
            Some(&(_, viewport)) => {
                self.leave_custom();
                vec![Action::Request(Request::SetViewport { viewport })]
            }
            None => self.ask_custom(tree, state),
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
                settled: SHORTEST_SIDE,
                is_behind: false,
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
            shown_viewport: None,
            is_custom: false,
            asked: Vec::new(),
            wake: state.wake.clone(),
        }
    }

    fn sync(&mut self, tree: &mut UiTree, _text: &mut TextStore, state: &UiState) {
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
            self.follow_viewport(tree, view.viewport);
        }
        self.follow_sides(tree, state);
    }

    fn handle(&mut self, message: &Message, tree: &mut UiTree, state: &UiState) -> Vec<Action> {
        let source = message.source;
        if let Some(TextSubmitted(address)) = message.downcast_ref()
            && source == self.address
        {
            return self.open(address, state);
        }
        if message.downcast_ref::<TextChanged>().is_some() && source == self.address {
            self.edited = true;
            return Vec::new();
        }
        if let Some(SelectionChanged(segment)) = message.downcast_ref()
            && source == self.viewports
        {
            return self.choose_viewport(*segment, tree, state);
        }
        if let Some(ValueChanged(value)) = message.downcast_ref()
            && let Some(side) = self.side_in(source)
        {
            side.settled = *value;
            side.is_behind = false;
            return self.ask_custom(tree, state);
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

    fn placed(&mut self, tree: &UiTree) {
        if self.width.can_follow(tree) || self.height.can_follow(tree) {
            (self.wake)();
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};

    use noa_gpui_core::widgets::Container;
    use noa_gpui_core::{Event, Key, Modifiers, PointerButton};
    use noa_gpui_scene::{Point, Size};
    use web_preview::model::{Feedback, FrozenFrame};

    use super::super::panel::Asked;
    use super::*;

    const WINDOW: Size = Size::new(900.0, 200.0);

    struct Bench {
        tree: UiTree,
        text: TextStore,
        toolbar: Toolbar,
        state: UiState,
        woken: Arc<AtomicBool>,
    }

    impl Bench {
        fn new() -> Self {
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
                wake: Arc::new(move || wake.store(true, Ordering::Relaxed)),
            };
            let toolbar = Toolbar::build(&mut tree, root, &state);
            let mut bench = Self {
                tree,
                text: TextStore::new(Default::default()),
                toolbar,
                state,
                woken,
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
            self.tree.prepare(WINDOW, &mut self.text);
            self.toolbar.placed(&self.tree);
            if self.woken.swap(false, Ordering::Relaxed) {
                self.sync();
                self.tree.prepare(WINDOW, &mut self.text);
                self.toolbar.placed(&self.tree);
                assert!(!self.woken.load(Ordering::Relaxed));
            }
        }

        fn view(&mut self) -> &mut SessionView {
            self.state.view.as_mut().unwrap()
        }

        fn change(&mut self, change: impl FnOnce(&mut SessionView)) {
            change(self.view());
            self.sync();
            self.settle();
        }

        fn send(&mut self, event: Event) -> Vec<Action> {
            self.tree.dispatch(event, &mut self.text);
            let mut actions = Vec::new();
            for message in self.tree.take_messages() {
                actions.extend(self.toolbar.handle(&message, &mut self.tree, &self.state));
                self.sync();
            }
            self.settle();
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

    fn resize(viewport: Viewport) -> Vec<Action> {
        vec![Action::Request(Request::SetViewport { viewport })]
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
        assert_eq!(bench.choose(0), resize(Viewport::MOBILE));
        assert_eq!(bench.segment(), 2, "the host has not answered");
        bench.change(|view| view.viewport = Viewport::MOBILE);
        assert_eq!(bench.segment(), 0);
        assert_eq!(bench.choose(1), resize(Viewport::TABLET));
        assert!(bench.tree.is_hidden(bench.toolbar.sides));
    }

    #[test]
    fn a_custom_size_is_typed_into_two_fields() {
        let mut bench = Bench::new();
        assert_eq!(bench.choose(CUSTOM_SEGMENT), resize(size(1280, 800)));
        assert_eq!(bench.segment(), CUSTOM_SEGMENT);
        assert!(!bench.tree.is_hidden(bench.toolbar.sides));

        let [width, _] = bench.sides();
        bench.write(width, "600");
        assert_eq!(bench.press(Key::Enter), resize(size(600, 800)));
        bench.change(|view| view.viewport = size(600, 800));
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
            (0, size(900, 800), size(900, 801)),
            (1, size(600, 900), size(601, 900)),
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
                assert_eq!(bench.press(Key::ArrowUp), resize(asked));
            }
        }
    }

    #[test]
    fn a_step_of_one_side_keeps_the_other_as_another_window_set_it() {
        for (left, elsewhere, asked) in [
            (0, size(900, 800), size(900, 801)),
            (1, size(600, 900), size(601, 900)),
        ] {
            let mut bench = Bench::custom(600, 800);
            let (side, other) = (bench.sides()[left], bench.sides()[1 - left]);
            bench.click(side);
            bench.change(|view| view.viewport = elsewhere);
            assert_eq!(bench.step_up(other), resize(asked));
            assert_eq!(bench.shown_size(), digits(asked));
        }
    }

    #[test]
    fn a_side_that_was_typed_is_sent_although_another_window_set_it() {
        for leave_by_a_step in [false, true] {
            let mut bench = Bench::custom(600, 800);
            let [width, height] = bench.sides();
            bench.write(width, "700");
            bench.change(|view| view.viewport = size(900, 800));
            let (actions, asked) = if leave_by_a_step {
                (bench.step_up(height), size(700, 801))
            } else {
                (bench.click(height), size(700, 800))
            };
            assert!(!actions.is_empty());
            for action in actions {
                assert_eq!([action], resize(asked)[..]);
            }
            assert_eq!(bench.shown_size()[0], "700");
            bench.change(|view| view.viewport = asked);
            assert_eq!(
                bench.press(Key::ArrowUp),
                resize(size(700, asked.height + 1))
            );
        }
    }

    #[test]
    fn an_answer_to_an_earlier_step_does_not_undo_the_later_ones() {
        let mut bench = Bench::custom(600, 800);
        let [width, height] = bench.sides();
        bench.click(width);
        for stepped in 601..=603 {
            assert_eq!(bench.press(Key::ArrowUp), resize(size(stepped, 800)));
        }
        bench.change(|view| view.viewport = size(601, 800));
        assert_eq!(bench.step_up(height), resize(size(603, 801)));
        bench.change(|view| view.viewport = size(602, 800));
        assert_eq!(bench.shown_size(), ["603", "801"]);
        assert_eq!(bench.press(Key::ArrowUp), resize(size(603, 802)));
        for answered in [size(603, 800), size(603, 801), size(603, 802)] {
            bench.change(|view| view.viewport = answered);
            assert_eq!(bench.shown_size(), ["603", "802"]);
        }
        bench.change(|view| view.viewport = size(900, 700));
        bench.click(width);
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
                let [width, height] = bench.sides();
                bench.write(width, "70");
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
                assert_eq!(bench.step_up(height), resize(size(600, 801)), "{way}");
            }
        }
    }

    #[test]
    fn a_size_that_was_refused_during_a_freeze_does_not_stay_in_the_fields() {
        let mut bench = Bench::custom(600, 800);
        let [width, _] = bench.sides();
        bench.write(width, "700");
        assert_eq!(bench.press(Key::Enter), resize(size(700, 800)));
        bench.change(|view| view.frozen = Some(frozen()));
        assert_eq!(bench.shown_size(), ["600", "800"]);
        bench.change(|view| view.frozen = None);
        bench.change(|view| view.viewport = size(700, 800));
        assert_eq!(bench.shown_size(), ["700", "800"]);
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
