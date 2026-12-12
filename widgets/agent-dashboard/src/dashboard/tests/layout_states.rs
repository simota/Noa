use noa_gpui_core::Appearance;
use noa_gpui_core::widgets::Tone;

use crate::chrome::look::tone_ink;
use crate::fleet::Status;

use super::*;

fn shown_rows(dashboard: &Dashboard) -> Vec<(WidgetId, u64)> {
    dashboard
        .registry
        .rows
        .iter()
        .copied()
        .filter(|(row, _)| !dashboard.tree.is_hidden(*row))
        .collect()
}

/// The label or tag under `id` that says `wanted`.
fn label_under(tree: &UiTree, id: WidgetId, wanted: &str) -> Option<WidgetId> {
    if tree.get::<Label>(id).is_some_and(|l| l.text() == wanted)
        || tree.get::<Tag>(id).is_some_and(|t| t.text() == wanted)
    {
        return Some(id);
    }
    tree.children(id)
        .iter()
        .find_map(|child| label_under(tree, *child, wanted))
}

/// The colour of the text drawn inside `id` (a label, or a tag's word).
fn drawn_text_color(dashboard: &Dashboard, id: WidgetId) -> Color {
    let [x, y, w, h] = rect(&dashboard.tree, id);
    dashboard
        .display_list()
        .commands()
        .iter()
        .rev()
        .find_map(|command| match command {
            DrawCommand::Text { rect, color, .. }
                if rect.x >= x - 0.5 && rect.x <= x + w && rect.y >= y - 0.5 && rect.y <= y + h =>
            {
                Some(*color)
            }
            _ => None,
        })
        .expect("the label is drawn")
}

/// The narrowest window the drawer still lies beside the list in (at 720
/// px it takes the list's place: `details::a_narrow_window_shows_the_drawer_in_place_of_the_list`).
#[test]
fn a_narrow_window_with_the_drawer_keeps_each_rows_status_and_button_in_the_row() {
    let small = Size::new(1100.0, 700.0);
    let (mut dashboard, mut text) = laid_out(Grouping::Orchestrator);
    assert!(
        !dashboard.view.folded,
        "1440 px lays the rows out in columns"
    );
    dashboard.prepare(small, &mut text);
    let first = rows_of(&dashboard)[0];
    dashboard.select(Some(first), &mut text);
    let space = Event::KeyDown {
        key: Key::Space,
        modifiers: Modifiers::default(),
    };
    dashboard.dispatch(space, &mut text);
    dashboard.prepare(small, &mut text);
    assert!(dashboard.registry.drawer.is_some(), "the drawer is open");
    assert!(dashboard.view.folded, "beside the drawer the rows fold");

    let shown = shown_rows(&dashboard);
    assert!(!shown.is_empty());
    for (row, pane) in shown {
        let [rx, _, rw, _] = rect(&dashboard.tree, row);
        let [bx, _, bw, bh] = rect(&dashboard.tree, row_button(&dashboard, pane));
        assert!(bh > 0.0 && bw > 0.0, "pane {pane}: no button");
        assert!(
            bx >= rx && bx + bw <= rx + rw + 0.5,
            "pane {pane}: button {bx}+{bw} leaves the row {rx}+{rw}"
        );
        let worker = dashboard.feed.fleet.worker(pane).unwrap();
        let status = label_under(&dashboard.tree, row, worker.status().title())
            .unwrap_or_else(|| panic!("pane {pane}: no status"));
        let [sx, _, sw, _] = rect(&dashboard.tree, status);
        assert!(
            sw > 0.0 && sx + sw <= bx,
            "pane {pane}: status under the button"
        );
    }
}

#[test]
fn only_the_first_waiting_rows_button_is_filled() {
    let (dashboard, _text) = laid_out(Grouping::Orchestrator);
    let accent = dashboard.tree.theme().color(Role::Accent);
    let fleet = &dashboard.feed.fleet;
    let rows = rows_of(&dashboard);
    let head = rows
        .iter()
        .position(|pane| fleet.worker(*pane).unwrap().needs_attention())
        .unwrap();
    for (at, pane) in rows.iter().enumerate() {
        let button = rect(&dashboard.tree, row_button(&dashboard, *pane));
        let fill = quad_at(&dashboard, button).map(|(color, _)| color);
        assert_eq!(fill == Some(accent), at == head, "row {at} (pane {pane})");
    }
}

#[test]
fn a_filter_that_matches_nobody_offers_its_own_way_back() {
    let mut fleet = fleet::canned();
    fleet.workers.retain(|w| !w.needs_attention());
    let mut dashboard = Dashboard::of_snapshot(Grouping::Orchestrator, live(fleet, 0));
    let mut text = TextStore::new(Default::default());
    dashboard.prepare(window(), &mut text);
    let shown = rows_of(&dashboard).len();
    assert!(shown > 0);
    typed(&mut dashboard, &mut text, "/");
    typed(&mut dashboard, &mut text, "zzzz");
    key(&mut dashboard, &mut text, Key::Enter);
    assert!(rows_of(&dashboard).is_empty());
    assert!(dashboard.registry.outside_note.is_none());
    let texts = texts_under(&dashboard.tree, dashboard.body);
    assert!(
        texts.contains(&"「zzzz」に一致するワーカーはいません".to_owned()),
        "{texts:?}"
    );
    let clear = dashboard.registry.clear_filter.expect("絞り込みを解除");
    let pos = center(&dashboard.tree, clear);
    click(&mut dashboard, &mut text, pos);
    assert_eq!(dashboard.filter.query, "");
    assert_eq!(rows_of(&dashboard).len(), shown);
}

#[test]
fn a_changed_appearance_draws_the_status_in_its_own_ink() {
    let (mut dashboard, mut text) = laid_out(Grouping::Orchestrator);
    let pane = rows_of(&dashboard)[0];
    let title = Status::Approval.title();
    let status = |d: &Dashboard| label_under(&d.tree, row_of(d, pane), title).unwrap();
    let dark = drawn_text_color(&dashboard, status(&dashboard));
    assert_eq!(dark, tone_ink(dashboard.tree.theme(), Tone::Warning));

    dashboard.set_system_appearance(Appearance::Light);
    dashboard.prepare(window(), &mut text);
    let theme = dashboard.tree.theme().clone();
    assert_eq!(theme.appearance, Appearance::Light);
    let light = drawn_text_color(&dashboard, status(&dashboard));
    assert_eq!(light, tone_ink(&theme, Tone::Warning));
    assert_ne!(light, dark);
}

#[test]
fn a_rows_button_keeps_the_focus_when_the_rows_fold_and_unfold() {
    let (mut dashboard, mut text) = laid_out(Grouping::Orchestrator);
    let pane = rows_of(&dashboard)[2];
    let button = row_button(&dashboard, pane);
    dashboard.tree.set_focus(Some(button));
    let action = |d: &Dashboard| {
        let focused = d.tree.focused().expect("a widget has the focus");
        let found = d
            .registry
            .row_actions
            .iter()
            .find(|(id, ..)| *id == focused);
        found.map(|(_, pane, action)| (*pane, *action))
    };
    let before = action(&dashboard).expect("the focus is on a row's button");

    dashboard.prepare(Size::new(720.0, 640.0), &mut text);
    assert!(dashboard.view.folded);
    assert_ne!(
        row_button(&dashboard, pane),
        button,
        "the list was built again"
    );
    assert_eq!(action(&dashboard), Some(before));

    dashboard.prepare(window(), &mut text);
    assert!(!dashboard.view.folded);
    assert_eq!(action(&dashboard), Some(before));
}
