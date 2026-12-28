use noa_gpui_core::style::{AlignItems, FlexDirection, FlexWrap, Rect, Size as LayoutSize, length};
use noa_gpui_core::widgets::{Button, ButtonClicked, ButtonStyle, Container, ControlSize};
use noa_gpui_core::{Event, Message, Role, Shortcut, ShortcutPressed, Style, UiTree, WidgetId};
use noa_gpui_text::TextStore;
use web_preview::limits::MAX_TABS;
use web_preview::model::{Load, TabView};
use web_preview::wire::Request;

use super::panel::{Action, Offered, Panel, UiState};
use super::preview::take_the_input_that_waits;

const MOST_TITLE_CHARS: usize = 14;
const GAP: f32 = 6.0;
const TAB_RADIUS: f32 = 6.0;
const MARGIN: f32 = 12.0;
const BLANK: &str = "新しいタブ";
const SHORTCUT_DIGITS: &str = "123456789";

struct Slot {
    group: WidgetId,
    title: WidgetId,
    close: WidgetId,
    tab: Offered<u64>,
}

pub(crate) struct TabStrip {
    strip: WidgetId,
    slots: Vec<Slot>,
    add: WidgetId,
    close_the_active: Offered<u64>,
}

fn name_of(tab: &TabView) -> &str {
    let without_scheme = || {
        let address = tab.url.split_once("://").map(|(_, address)| address);
        address.unwrap_or(&tab.url).trim_end_matches('/')
    };
    match tab.title.trim() {
        "" if tab.url.is_empty() => BLANK,
        "" => without_scheme(),
        title => title,
    }
}

fn label_of(tab: &TabView) -> String {
    let name = name_of(tab);
    let mut label = String::new();
    if tab.is_down || matches!(tab.load, Load::Failed { .. }) {
        label.push_str("⚠ ");
    }
    label.extend(name.chars().take(MOST_TITLE_CHARS));
    if name.chars().count() > MOST_TITLE_CHARS {
        label.push('…');
    }
    label
}

impl TabStrip {
    fn tabs_offered(&mut self) -> impl Iterator<Item = &mut Offered<u64>> {
        let slots = self.slots.iter_mut().map(|slot| &mut slot.tab);
        slots.chain([&mut self.close_the_active])
    }

    fn asked_by(&self, source: WidgetId) -> Option<Request> {
        if source == self.add {
            return Some(Request::TabNew {
                url: None,
                viewport: None,
                background: false,
            });
        }
        self.slots.iter().find_map(|slot| {
            let tab = slot.tab.taken().copied();
            if source == slot.title {
                tab.map(|tab| Request::TabSelect { tab })
            } else if source == slot.close {
                tab.map(|tab| Request::TabClose { tab })
            } else {
                None
            }
        })
    }
}

impl Panel for TabStrip {
    fn build(tree: &mut UiTree, parent: WidgetId, _state: &UiState) -> Self {
        let gap = crate::appearance::space(GAP);
        let strip = tree.insert(
            Some(parent),
            Container::new(Style {
                flex_direction: FlexDirection::Row,
                flex_wrap: FlexWrap::Wrap,
                align_items: AlignItems::CENTER,
                gap: LayoutSize::length(gap),
                padding: Rect {
                    left: length(MARGIN),
                    right: length(MARGIN),
                    top: length(gap),
                    bottom: length(0.0),
                },
                ..Default::default()
            }),
        );
        tree.set_accessible_label(strip, "タブ");
        let button = |tree: &mut UiTree, parent, label: &str, style| {
            let button = Button::new(label)
                .style(style)
                .control_size(ControlSize::Small);
            tree.insert(Some(parent), button)
        };
        let slots: Vec<Slot> = (0..MAX_TABS)
            .map(|_| {
                let group = tree.insert(Some(strip), Container::row().radius(TAB_RADIUS));
                let title = button(tree, group, "", ButtonStyle::Recessed);
                let close = button(tree, group, "×", ButtonStyle::Recessed);
                tree.set_hidden(group, true);
                Slot {
                    group,
                    title,
                    close,
                    tab: Offered::new(),
                }
            })
            .collect();
        let add = button(tree, strip, "＋", ButtonStyle::Recessed);
        tree.set_accessible_label(add, BLANK);
        tree.set_hidden(strip, true);
        for (digit, slot) in SHORTCUT_DIGITS.chars().zip(&slots) {
            tree.add_shortcut(Shortcut::command(digit), slot.title);
        }
        tree.add_shortcut(Shortcut::command('t'), add);
        tree.add_shortcut(Shortcut::command('w'), strip);
        Self {
            strip,
            slots,
            add,
            close_the_active: Offered::new(),
        }
    }

    fn sync(&mut self, tree: &mut UiTree, _text: &mut TextStore, state: &UiState) {
        let view = state.view.as_ref().filter(|_| state.lost.is_none());
        let tabs = view.map_or(&[][..], |view| &view.tabs);
        let can_close = tabs.len() > 1;
        tree.set_hidden(self.strip, tabs.is_empty());
        tree.set_enabled(self.add, !tabs.is_empty() && tabs.len() < MAX_TABS);
        let mut shown = tabs.iter();
        for slot in &mut self.slots {
            let tab = shown.next();
            slot.tab.follow(tab.map(|tab| tab.id));
            tree.set_hidden(slot.group, tab.is_none());
            tree.set_hidden(slot.close, !can_close);
            let Some(tab) = tab else {
                continue;
            };
            tree.update::<Button, _>(slot.title, |button, cx| {
                button.set_label(cx, label_of(tab));
                button.set_selected(cx, tab.is_active);
            });
            let fill = tab.is_active.then_some(Role::SurfaceAlt.into());
            tree.update::<Container, _>(slot.group, |group, cx| group.set_background(cx, fill));
            let name = name_of(tab);
            tree.set_accessible_label(slot.title, name);
            tree.set_accessible_label(slot.close, format!("{name} を閉じる"));
        }
        let active = tabs.iter().find(|tab| tab.is_active);
        self.close_the_active
            .follow(active.filter(|_| can_close).map(|tab| tab.id));
    }

    fn placed(&mut self, _tree: &UiTree) {
        self.tabs_offered().for_each(Offered::is_drawn);
    }

    fn before_input(&mut self, event: &Event, _tree: &mut UiTree, _state: &UiState) -> Vec<Action> {
        self.tabs_offered().for_each(|tab| tab.hear(event));
        Vec::new()
    }

    fn handle(&mut self, message: &Message, tree: &mut UiTree, _state: &UiState) -> Vec<Action> {
        let is_a_shortcut = message.downcast_ref::<ShortcutPressed>().is_some();
        let is_a_click = message.downcast_ref::<ButtonClicked>().is_some();
        let request = if is_a_shortcut && message.source == self.strip {
            let active = self.close_the_active.taken().copied();
            active.map(|tab| Request::TabClose { tab })
        } else if is_a_shortcut || is_a_click {
            self.asked_by(message.source)
        } else {
            None
        };
        let Some(request) = request else {
            return Vec::new();
        };
        let mut in_order = take_the_input_that_waits(message, tree);
        in_order.push(Action::Request(request));
        in_order
    }
}
