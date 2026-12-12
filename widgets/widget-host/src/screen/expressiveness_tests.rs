//! Conditional controls must preserve drafts without submitting hidden or
//! disabled values. Layout preferences must remain usable at narrow widths.

use super::*;
use crate::chrome::tag::Tag;
use noa_gpui_core::Modifiers;
use noa_gpui_core::widgets::{TextArea, TextField};
use noa_gpui_scene::{Rect, Size};
use serde_json::json;

fn binding(pointer: &str) -> Value {
    json!({"source":"data","pointer":pointer})
}

fn manifest(view: Value) -> Manifest {
    Manifest::from_slice(
        &serde_json::to_vec(&json!({
            "apiVersion":"noa.widget/v1",
            "id":"expressiveness-test",
            "version":"1.0.0",
            "title":"Repository controls",
            "description":"Synthetic interaction and layout fixture.",
            "dataSchema":{
                "type":"object",
                "additionalProperties":false,
                "required":["disabled","showButton","showInput","showCard","showMiddle","status"],
                "properties":{
                    "disabled":{"type":"boolean"},
                    "showButton":{"type":"boolean"},
                    "showInput":{"type":"boolean"},
                    "showCard":{"type":"boolean"},
                    "showMiddle":{"type":"boolean"},
                    "status":{"type":"string","maxLength":100}
                }
            },
            "initialData":{
                "disabled":false,"showButton":true,"showInput":true,
                "showCard":true,"showMiddle":false,"status":"Ready"
            },
            "view":view,
            "actions":[
                {"id":"run","kind":"agent-event","payloadSchema":{
                    "type":"object","properties":{},"additionalProperties":false
                }},
                {"id":"request","kind":"agent-event","payloadSchema":{
                    "type":"object","additionalProperties":false,
                    "required":["subject","details"],
                    "properties":{
                        "subject":{"type":"string","maxLength":120},
                        "details":{"type":"string","maxLength":4000}
                    }
                }}
            ]
        }))
        .unwrap(),
    )
    .unwrap()
}

fn plain_button() -> Value {
    json!({
        "type":"button","id":"run","label":"Run","action":"run",
        "variant":"primary","disabled":binding("/disabled"),
        "visible":binding("/showButton")
    })
}

fn form() -> Value {
    json!({"type":"column","id":"root","children":[
        {"type":"card","id":"draft-card","title":"Draft",
            "visible":binding("/showCard"),"children":[
                {"type":"text","id":"status","text":binding("/status")},
                {"type":"text-input","id":"subject","label":"Subject",
                    "maxLength":120,"submit":"send","visible":binding("/showInput")},
                {"type":"text-input","id":"details","label":"Details",
                    "maxLength":4000,"multiline":true,"submit":"send"}
            ]},
        {"type":"button","id":"send","label":"Send","action":"request",
            "variant":"primary","disabled":binding("/disabled"),
            "visible":binding("/showButton"),
            "inputs":{"subject":"subject","details":"details"}}
    ]})
}

fn preview(manifest: &Manifest, data: Value) -> WidgetScreen {
    WidgetScreen::preview(manifest.clone(), data).unwrap()
}

fn snapshot(manifest: &Manifest, revision: u64, data: Value) -> HostMessage {
    HostMessage::Snapshot {
        instance_id: "wi_0123456789abcdef0123456789abcdef".into(),
        definition_digest: manifest.digest(),
        data_revision: revision,
        manifest: serde_json::to_value(manifest).unwrap(),
        data,
    }
}

fn control(screen: &WidgetScreen, id: &str) -> WidgetId {
    screen
        .inputs
        .focus_nodes
        .iter()
        .find(|(node, _)| node == id)
        .unwrap()
        .1
}

fn field(screen: &WidgetScreen, id: &str) -> render::InputField {
    screen
        .inputs
        .fields
        .iter()
        .find(|field| field.id == id)
        .unwrap()
        .clone()
}

fn type_into(screen: &mut WidgetScreen, id: &str, value: &str, text: &mut TextStore) {
    screen.tree.set_focus(Some(control(screen, id)));
    screen.dispatch(Event::Text(value.into()), text);
}

fn enter(screen: &mut WidgetScreen, command: bool, text: &mut TextStore) {
    screen.dispatch(
        Event::KeyDown {
            key: Key::Enter,
            modifiers: Modifiers {
                command,
                meta: command,
                command_is_meta: command,
                ..Modifiers::default()
            },
        },
        text,
    );
}

fn synthetic_click(screen: &mut WidgetScreen, target: WidgetId, text: &mut TextStore) {
    // Message's constructor is private. Generate a real toolkit event and
    // address it to the target to reproduce an already queued activation.
    let mut source = UiTree::new();
    let button = source.insert(None, Button::new("Queued activation"));
    source.set_focus(Some(button));
    source.dispatch(
        Event::KeyDown {
            key: Key::Space,
            modifiers: Modifiers::default(),
        },
        text,
    );
    let mut message = source
        .take_messages()
        .into_iter()
        .find(|message| message.downcast_ref::<ButtonClicked>().is_some())
        .expect("Space activates a focused button");
    message.source = target;
    screen.handle(message, text);
}

#[test]
fn disabled_preview_buttons_follow_fixture_changes_and_reject_queued_clicks() {
    let manifest = manifest(plain_button());
    let enabled = manifest.initial_data.clone();
    let mut disabled = enabled.clone();
    disabled["disabled"] = json!(true);
    let fixtures = noa_widget::discovery::Fixtures {
        values: vec![noa_widget::discovery::Fixture {
            name: "enabled.json".into(),
            data: enabled,
        }],
        diagnostics: Vec::new(),
    };
    let mut screen = preview(&manifest, disabled).with_fixtures(fixtures);
    let mut text = TextStore::new(Default::default());
    let button = control(&screen, "run");
    assert!(!screen.tree.is_enabled(button));
    synthetic_click(&mut screen, button, &mut text);
    assert!(screen.preview_events().is_empty());

    screen.switch_fixture(true, &mut text);
    let button = control(&screen, "run");
    assert!(screen.tree.is_enabled(button));
    synthetic_click(&mut screen, button, &mut text);
    assert_eq!(screen.preview_events().len(), 1);

    screen.switch_fixture(false, &mut text);
    let button = control(&screen, "run");
    assert!(!screen.tree.is_enabled(button));
    synthetic_click(&mut screen, button, &mut text);
    assert_eq!(screen.preview_events().len(), 1);
}

#[test]
fn a_hidden_plain_button_rejects_a_queued_activation() {
    let manifest = manifest(plain_button());
    let mut data = manifest.initial_data.clone();
    data["showButton"] = json!(false);
    let mut screen = preview(&manifest, data);
    let mut text = TextStore::new(Default::default());
    let button = control(&screen, "run");
    assert!(screen.tree.is_hidden(button));
    assert!(!screen.tree.is_enabled(button));
    synthetic_click(&mut screen, button, &mut text);
    assert!(screen.preview_events().is_empty());
}

#[test]
fn primary_is_visual_emphasis_without_an_unfocused_return_shortcut() {
    let manifest = manifest(plain_button());
    let mut screen = preview(&manifest, manifest.initial_data.clone());
    let mut text = TextStore::new(Default::default());
    screen.prepare(Size::new(640.0, 480.0), &mut text);
    screen.tree.set_focus(None);
    enter(&mut screen, false, &mut text);
    assert!(screen.preview_events().is_empty());
    let button = control(&screen, "run");
    screen.tree.set_focus(Some(button));
    screen.dispatch(
        Event::KeyDown {
            key: Key::Space,
            modifiers: Modifiers::default(),
        },
        &mut text,
    );
    assert_eq!(screen.preview_events().len(), 1);
}

#[test]
fn disabled_or_hidden_form_buttons_reject_enter_command_enter_and_queued_clicks() {
    let manifest = manifest(form());
    for (property, value) in [("disabled", true), ("showButton", false)] {
        let mut data = manifest.initial_data.clone();
        data[property] = json!(value);
        let mut screen = preview(&manifest, data);
        let mut text = TextStore::new(Default::default());
        type_into(&mut screen, "subject", "Keep this subject", &mut text);
        enter(&mut screen, false, &mut text);
        type_into(&mut screen, "details", "Keep these details", &mut text);
        enter(&mut screen, true, &mut text);
        let button = control(&screen, "send");
        synthetic_click(&mut screen, button, &mut text);
        assert!(screen.preview_events().is_empty(), "{property}");
        assert!(!screen.tree.is_enabled(button), "{property}");
        assert_eq!(
            field(&screen, "subject").text(&screen.tree),
            "Keep this subject"
        );
        assert_eq!(
            field(&screen, "details").text(&screen.tree),
            "Keep these details"
        );
    }
}

#[test]
fn a_visible_form_cannot_submit_a_hidden_input_draft() {
    let manifest = manifest(form());
    let mut screen =
        WidgetScreen::from_snapshot(snapshot(&manifest, 1, manifest.initial_data.clone())).unwrap();
    let (bridge, requests) = Bridge::recording();
    screen.attach_bridge(bridge);
    let mut text = TextStore::new(Default::default());
    type_into(
        &mut screen,
        "subject",
        "A private unfinished draft",
        &mut text,
    );
    type_into(&mut screen, "details", "Visible details", &mut text);
    let mut data = manifest.initial_data.clone();
    data["showInput"] = json!(false);
    screen
        .apply_snapshot(snapshot(&manifest, 2, data), &mut text)
        .unwrap();
    let button = control(&screen, "send");
    assert!(!screen.tree.is_hidden(button));
    assert!(!screen.tree.is_enabled(button));
    screen.tree.set_focus(Some(control(&screen, "details")));
    enter(&mut screen, true, &mut text);
    synthetic_click(&mut screen, button, &mut text);
    assert!(requests.try_recv().is_err());
    assert_eq!(
        field(&screen, "subject").text(&screen.tree),
        "A private unfinished draft"
    );
}

#[test]
fn hiding_an_input_or_its_card_preserves_the_draft_and_selection_without_focus() {
    let manifest = manifest(form());
    for property in ["showInput", "showCard"] {
        let mut screen =
            WidgetScreen::from_snapshot(snapshot(&manifest, 1, manifest.initial_data.clone()))
                .unwrap();
        let mut text = TextStore::new(Default::default());
        screen.prepare(Size::new(800.0, 800.0), &mut text);
        type_into(&mut screen, "subject", "Draft 日本語", &mut text);
        let input = control(&screen, "subject");
        screen
            .tree
            .update::<TextField, _>(input, |field, cx| field.select(cx, 0..5));

        let mut hidden = manifest.initial_data.clone();
        hidden[property] = json!(false);
        screen
            .apply_snapshot(snapshot(&manifest, 2, hidden), &mut text)
            .unwrap();
        let input = control(&screen, "subject");
        assert!(screen.tree.is_hidden(input), "{property}");
        assert_ne!(screen.tree.focused(), Some(input), "{property}");
        screen.tree.set_focus(Some(input));
        assert_ne!(
            screen.tree.focused(),
            Some(input),
            "hidden input took focus"
        );
        screen.dispatch(Event::Text("Unaddressed text".into()), &mut text);
        assert_eq!(field(&screen, "subject").text(&screen.tree), "Draft 日本語");
        assert_eq!(
            screen.tree.get::<TextField>(input).unwrap().selection(),
            0..5
        );

        screen
            .apply_snapshot(
                snapshot(&manifest, 3, manifest.initial_data.clone()),
                &mut text,
            )
            .unwrap();
        let input = control(&screen, "subject");
        assert!(!screen.tree.is_hidden(input), "{property}");
        assert_ne!(
            screen.tree.focused(),
            Some(input),
            "showing must not steal focus"
        );
        let field = screen.tree.get::<TextField>(input).unwrap();
        assert_eq!(field.text(), "Draft 日本語");
        assert_eq!(field.selection(), 0..5);
        assert!(screen.tree.is_enabled(control(&screen, "send")));
    }
}

#[test]
fn hiding_a_card_preserves_multiline_selection_and_blocks_submission() {
    let manifest = manifest(form());
    let mut screen =
        WidgetScreen::from_snapshot(snapshot(&manifest, 1, manifest.initial_data.clone())).unwrap();
    let (bridge, requests) = Bridge::recording();
    screen.attach_bridge(bridge);
    let mut text = TextStore::new(Default::default());
    type_into(&mut screen, "details", "first\nsecond", &mut text);
    let input = control(&screen, "details");
    screen
        .tree
        .update::<TextArea, _>(input, |field, cx| field.select(cx, 6..12));
    let mut hidden = manifest.initial_data.clone();
    hidden["showCard"] = json!(false);
    screen
        .apply_snapshot(snapshot(&manifest, 2, hidden), &mut text)
        .unwrap();
    enter(&mut screen, true, &mut text);
    let button = control(&screen, "send");
    synthetic_click(&mut screen, button, &mut text);
    assert!(requests.try_recv().is_err());
    screen
        .apply_snapshot(
            snapshot(&manifest, 3, manifest.initial_data.clone()),
            &mut text,
        )
        .unwrap();
    let input = control(&screen, "details");
    let area = screen.tree.get::<TextArea>(input).unwrap();
    assert_eq!(area.text(), "first\nsecond");
    assert_eq!(area.selection(), 6..12);
    assert_ne!(screen.tree.focused(), Some(input));
}

#[test]
fn snapshots_and_receipts_cannot_override_pending_or_producer_disabled_state() {
    let mut button = plain_button();
    button["label"] = binding("/status");
    let manifest = manifest(button);
    let mut screen =
        WidgetScreen::from_snapshot(snapshot(&manifest, 1, manifest.initial_data.clone())).unwrap();
    let (bridge, requests) = Bridge::recording();
    screen.attach_bridge(bridge);
    let mut text = TextStore::new(Default::default());
    let button = control(&screen, "run");
    synthetic_click(&mut screen, button, &mut text);
    let HostRequest::Action { request_id, .. } = requests.try_recv().unwrap() else {
        panic!("expected a live action");
    };
    let mut data = manifest.initial_data.clone();
    data["status"] = json!("An unrelated update while sending");
    screen
        .apply_snapshot(snapshot(&manifest, 2, data.clone()), &mut text)
        .unwrap();
    let button = control(&screen, "run");
    assert!(!screen.tree.is_enabled(button));
    synthetic_click(&mut screen, button, &mut text);
    assert!(requests.try_recv().is_err());

    data["disabled"] = json!(true);
    screen
        .apply_snapshot(snapshot(&manifest, 3, data), &mut text)
        .unwrap();
    screen.receive(
        Update::Message(HostMessage::ActionResult {
            request_id,
            ok: true,
            error: None,
            error_kind: None,
        }),
        &mut text,
    );
    assert!(screen.instance.as_ref().unwrap().pending.is_none());
    assert!(!screen.tree.is_enabled(control(&screen, "run")));
    screen
        .apply_snapshot(
            snapshot(&manifest, 4, manifest.initial_data.clone()),
            &mut text,
        )
        .unwrap();
    assert!(screen.tree.is_enabled(control(&screen, "run")));

    screen.receive(Update::Failed("connection lost".into()), &mut text);
    let button = control(&screen, "run");
    assert!(!screen.tree.is_enabled(button));
    synthetic_click(&mut screen, button, &mut text);
    assert!(requests.try_recv().is_err());
}

fn row(include_middle: bool, min_width: u32) -> Value {
    let mut children = vec![json!({"type":"text-input","id":"first","label":"First"})];
    if include_middle {
        children.push(json!({"type":"text-input","id":"middle","label":"Middle",
            "visible":binding("/showMiddle")}));
    }
    children.push(json!({"type":"text-input","id":"last","label":"Last"}));
    json!({"type":"row","id":"root","gap":"md","minItemWidth":min_width,
        "align":"stretch","children":children})
}

fn input_rect(screen: &WidgetScreen, id: &str) -> Rect {
    screen.tree.window_rect(control(screen, id)).unwrap()
}

#[test]
fn hidden_row_children_leave_neither_an_empty_slot_nor_an_extra_gap() {
    let with_hidden = manifest(row(true, 180));
    let without_middle = manifest(row(false, 180));
    let mut hidden = preview(&with_hidden, with_hidden.initial_data.clone());
    let mut absent = preview(&without_middle, without_middle.initial_data.clone());
    let mut text = TextStore::new(Default::default());
    for width in [960.0, 480.0, 320.0] {
        hidden.prepare(Size::new(width, 700.0), &mut text);
        absent.prepare(Size::new(width, 700.0), &mut text);
        for id in ["first", "last"] {
            let actual = input_rect(&hidden, id);
            let expected = input_rect(&absent, id);
            assert!(
                (actual.x - expected.x).abs() < 0.1,
                "{width}: {actual:?} {expected:?}"
            );
            assert!(
                (actual.y - expected.y).abs() < 0.1,
                "{width}: {actual:?} {expected:?}"
            );
            assert!(
                (actual.width - expected.width).abs() < 0.1,
                "a hidden row slot consumed width: {width}: {actual:?} {expected:?}"
            );
        }
    }
}

#[test]
fn preferred_row_width_controls_wrapping_and_still_shrinks_to_the_viewport() {
    let manifest = manifest(row(false, 420));
    let mut screen = preview(&manifest, manifest.initial_data.clone());
    let mut text = TextStore::new(Default::default());
    screen.prepare(Size::new(1000.0, 700.0), &mut text);
    let first = input_rect(&screen, "first");
    let last = input_rect(&screen, "last");
    assert!((first.y - last.y).abs() < 0.1, "{first:?} {last:?}");
    assert!(last.x > first.x + first.width, "{first:?} {last:?}");
    for width in [800.0, 320.0] {
        screen.prepare(Size::new(width, 700.0), &mut text);
        let first = input_rect(&screen, "first");
        let last = input_rect(&screen, "last");
        assert!(
            last.y >= first.y + first.height,
            "{width}: {first:?} {last:?}"
        );
        for rect in [first, last] {
            assert!(
                rect.x >= 0.0 && rect.x + rect.width <= width + 0.1,
                "preferred width must yield to the viewport: {width}: {rect:?}"
            );
        }
    }
}

fn card_rect_for_input(screen: &WidgetScreen, id: &str) -> Rect {
    let mut current = control(screen, id);
    loop {
        current = screen.tree.parent(current).expect("input is inside a card");
        if screen
            .inputs
            .card_tones
            .iter()
            .any(|(card, _)| *card == current)
        {
            return screen.tree.window_rect(current).unwrap();
        }
    }
}

#[test]
fn row_alignment_reaches_card_surfaces_and_stretch_is_local_to_each_wrapped_line() {
    let mut text = TextStore::new(Default::default());
    for align in ["start", "center", "end", "stretch"] {
        let manifest = manifest(json!({
            "type":"row","id":"root","minItemWidth":300,"align":align,
            "children":[
                {"type":"card","id":"short-card","title":"Short","children":[
                    {"type":"text-input","id":"short-field","label":"First"}
                ]},
                {"type":"card","id":"tall-card","title":"Tall","children":[
                    {"type":"text-input","id":"tall-field","label":"Second"},
                    {"type":"text-input","id":"extra-field","label":"Notes","multiline":true}
                ]}
            ]
        }));
        let mut screen = preview(&manifest, manifest.initial_data.clone());
        screen.prepare(Size::new(960.0, 900.0), &mut text);
        let short = card_rect_for_input(&screen, "short-field");
        let tall = card_rect_for_input(&screen, "tall-field");
        assert!(
            tall.x > short.x + short.width,
            "{align}: {short:?} {tall:?}"
        );
        let (short_edge, tall_edge) = match align {
            "start" | "stretch" => (short.y, tall.y),
            "center" => (short.y + short.height / 2.0, tall.y + tall.height / 2.0),
            "end" => (short.y + short.height, tall.y + tall.height),
            _ => unreachable!(),
        };
        assert!(
            (short_edge - tall_edge).abs() < 1.0,
            "card surfaces must follow row alignment: {align}: {short:?} {tall:?}"
        );
        if align == "stretch" {
            assert!(
                (short.height - tall.height).abs() < 1.0,
                "stretch must reach the card surface, not only its slot: {short:?} {tall:?}"
            );
        } else {
            assert!(
                short.height + 20.0 < tall.height,
                "{align}: {short:?} {tall:?}"
            );
        }

        screen.prepare(Size::new(480.0, 900.0), &mut text);
        let short = card_rect_for_input(&screen, "short-field");
        let tall = card_rect_for_input(&screen, "tall-field");
        assert!(
            tall.y >= short.y + short.height,
            "narrow cards must wrap: {align}: {short:?} {tall:?}"
        );
        assert!(
            short.height + 20.0 < tall.height,
            "a wrapped line must keep its own natural height: {align}: {short:?} {tall:?}"
        );
    }
}

#[test]
fn hiding_and_reshowing_a_card_preserves_ime_composition_without_submitting_it() {
    let manifest = manifest(form());
    let mut screen =
        WidgetScreen::from_snapshot(snapshot(&manifest, 1, manifest.initial_data.clone())).unwrap();
    let (bridge, requests) = Bridge::recording();
    screen.attach_bridge(bridge);
    let mut text = TextStore::new(Default::default());
    type_into(&mut screen, "subject", "書き", &mut text);
    screen.dispatch(
        Event::Composition {
            text: "かけ".into(),
            cursor: Some((6, 6)),
        },
        &mut text,
    );
    let mut hidden = manifest.initial_data.clone();
    hidden["showCard"] = json!(false);
    screen
        .apply_snapshot(snapshot(&manifest, 2, hidden), &mut text)
        .unwrap();
    screen.prepare(Size::new(800.0, 900.0), &mut text);
    let input = control(&screen, "subject");
    assert!(screen.tree.is_hidden(input));
    assert_ne!(screen.tree.focused(), Some(input));
    assert_eq!(
        screen.tree.get::<TextField>(input).unwrap().composition(),
        "かけ"
    );
    enter(&mut screen, false, &mut text);
    assert!(requests.try_recv().is_err());

    screen
        .apply_snapshot(
            snapshot(&manifest, 3, manifest.initial_data.clone()),
            &mut text,
        )
        .unwrap();
    screen.prepare(Size::new(800.0, 900.0), &mut text);
    let input = control(&screen, "subject");
    screen.tree.set_focus(Some(input));
    assert_eq!(
        screen.tree.get::<TextField>(input).unwrap().composition(),
        "かけ"
    );
    enter(&mut screen, false, &mut text);
    assert!(
        requests.try_recv().is_err(),
        "Return still belongs to the IME"
    );
    screen.dispatch(Event::Text("掛け".into()), &mut text);
    enter(&mut screen, false, &mut text);
    let HostRequest::Action { payload, .. } = requests.try_recv().unwrap() else {
        panic!("expected the action after committing the conversion");
    };
    assert_eq!(payload, json!({"subject":"書き掛け","details":""}));
}

#[test]
fn a_lost_connection_replaces_the_live_footer_with_the_link_state() {
    let manifest = manifest(plain_button());
    let mut screen =
        WidgetScreen::from_snapshot(snapshot(&manifest, 1, manifest.initial_data.clone())).unwrap();
    let mut text = TextStore::new(Default::default());
    let footer = |screen: &WidgetScreen| {
        let tree = &screen.tree;
        (
            tree.get::<Tag>(screen.bar.badge).unwrap().text().to_owned(),
            tree.get::<Label>(screen.bar.sentence)
                .unwrap()
                .text()
                .to_owned(),
        )
    };
    assert_eq!(footer(&screen).0, "ライブ");

    screen.receive(Update::Failed("connection lost".into()), &mut text);

    let (badge, sentence) = footer(&screen);
    assert_eq!(
        (badge.as_str(), screen.presence.tone),
        ("Noa 未接続", Tone::Critical)
    );
    assert!(!sentence.contains("送信されます"), "{sentence}");
    assert!(sentence.contains("送信できません"), "{sentence}");
    let body = screen.tree.get::<Label>(screen.alert.body).unwrap().text();
    assert!(body.contains("connection lost"), "{body}");
}
