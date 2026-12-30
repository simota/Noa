use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use noa_gpui_core::{Event, Key as WindowKey, Modifiers, PointerButton};
use noa_gpui_scene::Point;
use web_preview::mobile::{Handle, Phone};

use super::*;

const VIEWPORT: Size = Size {
    width: 1280.0,
    height: 860.0,
};

type Given = Arc<Mutex<Vec<String>>>;

type Shape = Arc<Mutex<(f64, f64)>>;

struct FakePhone {
    given: Given,
    size: Shape,
    drawn: (f64, f64),
}

impl FakePhone {
    fn note(&self, what: String) -> Result<()> {
        self.given.lock().unwrap().push(what);
        Ok(())
    }
}

impl Phone for FakePhone {
    fn size(&self) -> (f64, f64) {
        *self.size.lock().unwrap()
    }
    fn picture(&mut self) -> Result<Rgba> {
        Ok(canned::picture())
    }
    fn new_picture(&mut self) -> Result<Option<Rgba>> {
        let is_new = self.drawn != self.size();
        self.drawn = self.size();
        Ok(is_new.then(canned::picture))
    }
    fn pause(&self) -> Duration {
        Duration::from_secs(60)
    }
    fn touch(&mut self, touch: Touch, (x, y): (f64, f64)) -> Result<()> {
        self.note(format!("{touch:?} {x:.0},{y:.0}"))
    }
    fn press(&mut self, button: Press) -> Result<()> {
        self.note(format!("{button:?}"))
    }
    fn key(&mut self, key: Key) -> Result<()> {
        self.note(format!("{key:?}"))
    }
    fn type_keys(&mut self, text: &str) -> Result<()> {
        self.note(format!("keys {text}"))
    }
    fn insert(&mut self, text: &str) -> Result<()> {
        self.note(format!("insert {text}"))
    }
    fn elements(&mut self) -> Result<Vec<Element>> {
        Ok(canned::elements())
    }
}

struct Window {
    screen: MobilePreview,
    text: TextStore,
    given: Given,
    size: Shape,
}

impl Window {
    fn open() -> Window {
        let mut text = TextStore::new(Default::default());
        let mut screen = MobilePreview::demo(Demo::Preview, &mut text);
        let given = Given::default();
        let size = Shape::new(Mutex::new(canned::SIZE));
        let phone = FakePhone {
            given: given.clone(),
            size: size.clone(),
            drawn: canned::SIZE,
        };
        screen.shown = Some(Shown {
            device: screen.chosen.clone().unwrap(),
            viewer: Viewer::over(move || Ok(Box::new(phone)), Arc::new(|| {})),
            size: None,
            trouble: None,
        });
        let mut window = Window {
            screen,
            text,
            given,
            size,
        };
        window.until(|screen| screen.is_connected());
        window
    }

    fn until(&mut self, is_met: impl Fn(&MobilePreview) -> bool) {
        let deadline = Instant::now() + Duration::from_secs(20);
        while !is_met(&self.screen) {
            assert!(Instant::now() < deadline, "it never came");
            self.screen.woken(&mut self.text);
            std::thread::sleep(Duration::from_millis(2));
        }
        self.screen.prepare(VIEWPORT, &mut self.text);
    }

    fn send(&mut self, event: Event) {
        self.screen.dispatch(event, &mut self.text);
        self.screen.prepare(VIEWPORT, &mut self.text);
    }

    fn on_the_screen(&self, (x, y): (f64, f64)) -> Point {
        let page = self.screen.map().unwrap().rect();
        let scale = f64::from(page.width) / self.screen.size.0;
        Point::new(page.x + (x * scale) as f32, page.y + (y * scale) as f32)
    }

    fn drag(&mut self, from: (f64, f64), to: (f64, f64)) {
        let button = PointerButton::Primary;
        let (from, to) = (self.on_the_screen(from), self.on_the_screen(to));
        self.send(Event::PointerDown { pos: from, button });
        self.send(Event::PointerMove { pos: to });
        self.send(Event::PointerUp { pos: to, button });
    }

    fn click(&mut self, id: WidgetId) {
        let rect = self.screen.tree.window_rect(id).unwrap();
        let pos = Point::new(rect.x + rect.width / 2.0, rect.y + rect.height / 2.0);
        let button = PointerButton::Primary;
        self.send(Event::PointerDown { pos, button });
        self.send(Event::PointerUp { pos, button });
    }

    fn press(&mut self, key: WindowKey) {
        let modifiers = Modifiers::default();
        self.send(Event::KeyDown { key, modifiers });
    }

    fn annotate(&mut self) {
        self.click(self.screen.ids.annotate);
        self.until(|screen| screen.mode == Mode::Annotate);
    }

    fn note(&mut self, at: (f64, f64), comment: &str) {
        self.drag(at, at);
        self.send(Event::Text(comment.into()));
        self.click(self.screen.ids.add);
    }

    fn comments(&self) -> Vec<&str> {
        let notes = self.screen.notes.iter();
        notes.map(|note| note.comment.as_str()).collect()
    }

    fn sent(&mut self) {
        let sent = CourierEvent::Sent {
            pane: 1,
            result: Ok(()),
        };
        self.screen.on_courier(sent, &mut self.text);
        self.screen.sync();
        self.screen.prepare(VIEWPORT, &mut self.text);
    }

    fn logged(&self) -> Vec<&str> {
        let view = self
            .screen
            .tree
            .get::<LogView>(self.screen.ids.logs)
            .unwrap();
        (0..view.line_count())
            .filter_map(|at| view.line(at))
            .map(LogLine::text)
            .collect()
    }

    fn was_given(&self, wanted: &[&str]) {
        let deadline = Instant::now() + Duration::from_secs(20);
        while *self.given.lock().unwrap() != wanted {
            assert!(
                Instant::now() < deadline,
                "{:?} is not {wanted:?}",
                self.given.lock().unwrap()
            );
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    fn card(&self) -> Card {
        self.screen.card().expect("a card is shown")
    }

    fn label(&self, id: WidgetId) -> &str {
        self.screen.tree.get::<Label>(id).unwrap().text()
    }
}

#[test]
fn a_click_and_the_keyboard_reach_the_device_in_its_points() {
    let mut window = Window::open();
    window.drag((200.0, 490.0), (200.0, 490.0));
    window.send(Event::Text("a".into()));
    window.press(WindowKey::Enter);
    window.send(Event::Text("あ".into()));
    window.click(window.screen.ids.home);
    window.was_given(&[
        "Down 200,490",
        "Move 200,490",
        "Up 200,490",
        "keys a",
        "Enter",
        "insert あ",
        "Home",
    ]);
}

#[test]
fn a_press_beside_the_screen_reaches_nothing() {
    let mut window = Window::open();
    let area = window
        .screen
        .tree
        .window_rect(window.screen.ids.area)
        .unwrap();
    let pos = Point::new(area.x + 4.0, area.y + 4.0);
    let button = PointerButton::Primary;
    window.send(Event::PointerDown { pos, button });
    window.send(Event::PointerUp { pos, button });
    window.press(WindowKey::Enter);
    window.was_given(&["Enter"]);
}

#[test]
fn a_wheel_pulls_the_content_and_lets_go_once_it_rests() {
    let mut window = Window::open();
    let pos = window.on_the_screen((200.0, 600.0));
    let lower = window.on_the_screen((200.0, 700.0));
    let delta = Point::new(0.0, pos.y - lower.y);
    window.screen.tree.set_now(1.0);
    window.send(Event::Wheel {
        pos,
        delta,
        glide: false,
    });
    window.was_given(&["Down 200,600", "Move 200,500"]);
    window.screen.animate(2.0, &mut window.text);
    window.was_given(&["Down 200,600", "Move 200,500", "Up 200,500"]);
}

#[test]
fn an_element_is_picked_on_the_still_and_noted_with_a_comment() {
    let mut window = Window::open();
    window.annotate();
    let focused = window.screen.tree.focused();
    assert_eq!(focused, Some(window.screen.ids.annotate));
    let add = window.screen.ids.add;
    assert!(!window.screen.tree.is_enabled(add));
    window.drag((200.0, 490.0), (200.0, 490.0));
    assert_eq!(
        window.label(window.screen.ids.target),
        "Button 「カートに入れる」 #add-to-cart"
    );
    window.send(Event::Text("青くして".into()));
    assert!(window.screen.tree.is_enabled(add));
    window.click(add);
    assert_eq!(window.screen.notes.len(), 1);
    assert_eq!(window.screen.notes[0].comment, "青くして");
    assert_eq!(window.screen.comment(), "");

    window.drag((20.0, 600.0), (120.0, 700.0));
    window.send(Event::Text("余白".into()));
    window.click(add);
    let Place::Region(rect) = window.screen.notes[1].place else {
        panic!("a drag marks a region");
    };
    assert!((rect.width - 100.0).abs() < 1.0 && (rect.height - 100.0).abs() < 1.0);
    window.was_given(&[]);

    window.click(window.screen.deletes[0]);
    assert_eq!(window.screen.notes[0].comment, "余白");
}

#[test]
fn notes_outlast_a_look_at_the_live_screen_and_go_with_their_device() {
    let mut window = Window::open();
    window.annotate();
    window.drag((200.0, 490.0), (200.0, 490.0));
    window.send(Event::Text("青くして".into()));
    window.click(window.screen.ids.add);
    window.click(window.screen.ids.annotate);
    assert_eq!(window.screen.mode, Mode::Use);
    window.click(window.screen.ids.annotate);
    assert_eq!(window.screen.mode, Mode::Annotate);
    assert_eq!(window.screen.notes.len(), 1);

    let mut found = canned::found(Demo::Preview);
    found.devices[0].power = Power::Off;
    window.screen.listed(found, &mut window.text);
    assert!(window.screen.shown.is_none());
    assert!(window.screen.notes.is_empty());
    assert_eq!(window.screen.mode, Mode::Use);
    assert!(window.screen.picture().is_none());
}

#[test]
fn a_device_that_runs_is_offered_first_and_the_choice_is_kept() {
    let mut window = Window::open();
    let device = |id: &str, os: &str, power| Device {
        id: id.into(),
        os: os.into(),
        power,
        ..canned::found(Demo::Preview).devices.remove(0)
    };
    let found = || Found {
        devices: vec![
            device("old", "iOS 18.3", Power::Off),
            device("new", "iOS 26.5", Power::Off),
            device("on", "iOS 18.6", Power::On),
        ],
        ..Found::default()
    };
    window.screen.listed(found(), &mut window.text);
    let ids = |screen: &MobilePreview| {
        let devices = &screen.found.as_ref().unwrap().devices;
        devices.iter().map(|d| d.id.clone()).collect::<Vec<_>>()
    };
    assert_eq!(ids(&window.screen), ["on", "new", "old"]);
    assert_eq!(window.screen.chosen.as_deref(), Some("on"));
    window.screen.chosen = Some("old".into());
    window.screen.listed(found(), &mut window.text);
    assert_eq!(window.screen.chosen.as_deref(), Some("old"));
    assert!(window.card().title.contains("起動していません"));
}

#[test]
fn a_device_that_is_lost_says_why_and_takes_no_input() {
    let mut window = Window::open();
    let refuse = || {
        Err(Error::new(
            ErrorCode::Conflict,
            "シミュレーターが終了しました",
        ))
    };
    let shown = window.screen.shown.as_mut().unwrap();
    shown.viewer = Viewer::over(refuse, Arc::new(|| {}));
    window.until(|screen| !screen.is_connected());
    assert_eq!(window.card().cause, "シミュレーターが終了しました");
    window.press(WindowKey::Enter);
    window.was_given(&[]);
}

#[test]
fn nothing_leaves_the_window_at_its_smallest_size() {
    let mut text = TextStore::new(Default::default());
    let mut screen = MobilePreview::demo(Demo::Feedback, &mut text);
    let (width, height) = crate::ui::MIN_WINDOW;
    let size = Size::new(width as f32, height as f32);
    screen.prepare(size, &mut text);
    let ids = &screen.ids;
    for id in [
        ids.devices,
        ids.power,
        ids.annotate,
        ids.reload,
        ids.area,
        ids.comment,
        ids.add,
    ] {
        let rect = screen.tree.window_rect(id).unwrap();
        assert!(
            rect.x >= 0.0 && rect.right() <= size.width + 0.5,
            "{rect:?}"
        );
    }
}

#[test]
fn the_log_shows_its_newest_lines_and_why_there_are_none() {
    let mut window = Window::open();
    window.screen.show_page(LOG_PAGE);
    window.screen.sync();
    window.screen.prepare(VIEWPORT, &mut window.text);
    let ids = &window.screen.ids;
    let (logs, state) = (ids.logs, ids.logs_state);
    assert!(window.screen.tree.is_hidden(ids.notes_page));
    assert!(window.screen.tree.window_rect(logs).unwrap().height > 300.0);

    let entry = |number: usize| LogEntry {
        at: "13:00:00".into(),
        level: Level::Error,
        process: "Shop".into(),
        text: format!("line {number}\nmore"),
    };
    let entries = (0..MOST_LINES + 5).map(entry).collect();
    window.screen.show_logs(Ok(entries));
    let view = window.screen.tree.get::<LogView>(logs).unwrap();
    assert_eq!(view.line_count(), MOST_LINES);
    assert_eq!(
        view.line(0).unwrap().text(),
        "13:00:00 [エラー] Shop: line 5 ⏎ more"
    );
    assert!(window.label(state).starts_with("2005 件"));

    let error = Error::new(ErrorCode::NotFound, "アプリがデバイスにありません");
    window.screen.show_logs(Err(error));
    assert_eq!(window.label(state), "アプリがデバイスにありません");
    let view = window.screen.tree.get::<LogView>(logs).unwrap();
    assert_eq!(view.line_count(), 0);
}

const CART: (f64, f64) = (200.0, 490.0);
const LATER: (f64, f64) = (200.0, 560.0);

#[test]
fn a_note_made_while_others_are_sent_is_kept() {
    let mut window = Window::open();
    window.annotate();
    window.note(CART, "青くして");
    window.screen.sent_off();
    window.note(LATER, "消して");
    window.sent();
    assert_eq!(window.comments(), ["消して"]);
    assert_eq!(window.screen.mode, Mode::Annotate);

    window.screen.sent_off();
    window.sent();
    assert!(window.screen.notes.is_empty());
    assert_eq!(window.screen.mode, Mode::Use);
}

#[test]
fn a_comment_being_written_outlasts_the_end_of_a_sending() {
    let mut window = Window::open();
    window.annotate();
    window.note(CART, "青くして");
    window.screen.sent_off();
    window.drag(LATER, LATER);
    window.send(Event::Text("途中".into()));
    window.sent();
    assert_eq!(window.screen.comment(), "途中");
    assert!(window.screen.can_add());
}

fn entry(text: &str) -> LogEntry {
    LogEntry {
        at: "13:00:00".into(),
        level: Level::Info,
        process: "Shop".into(),
        text: text.into(),
    }
}

#[test]
fn a_late_answer_does_not_replace_the_log_asked_for_last() {
    let mut window = Window::open();
    let everything = window.screen.expect_logs();
    let errors = window.screen.expect_logs();
    window.screen.logs_came(errors, Ok(vec![entry("new")]));
    window.screen.logs_came(everything, Ok(vec![entry("old")]));
    assert_eq!(window.logged(), ["13:00:00 Shop: new"]);
}

#[test]
fn the_log_goes_with_the_device_it_is_of() {
    let mut window = Window::open();
    let mut found = canned::found(Demo::Preview);
    let mut other = found.devices[0].clone();
    other.id = "other".into();
    found.devices.push(other);
    window.screen.listed(found, &mut window.text);
    let first = window.screen.expect_logs();
    window.screen.logs_came(first, Ok(vec![entry("first")]));
    let late = window.screen.expect_logs();
    window
        .screen
        .on_choice(window.screen.ids.devices, 1, &mut window.text);
    assert_eq!(window.screen.chosen.as_deref(), Some("other"));
    assert!(window.logged().is_empty());
    window.screen.logs_came(late, Ok(vec![entry("late")]));
    assert!(window.logged().is_empty());
}

#[test]
fn a_press_while_the_screen_is_being_stopped_reaches_no_app() {
    let mut window = Window::open();
    window.click(window.screen.ids.annotate);
    assert_eq!(window.screen.mode, Mode::Freezing);
    window.drag(CART, LATER);
    window.until(|screen| screen.mode == Mode::Annotate);
    window.click(window.screen.ids.annotate);
    window.click(window.screen.ids.home);
    window.was_given(&["Home"]);
}

#[test]
fn a_finger_put_down_before_the_screen_stops_is_lifted() {
    let mut window = Window::open();
    let pos = window.on_the_screen((200.0, 600.0));
    let lower = window.on_the_screen((200.0, 700.0));
    window.screen.tree.set_now(1.0);
    window.send(Event::Wheel {
        pos,
        delta: Point::new(0.0, pos.y - lower.y),
        glide: false,
    });
    window.annotate();
    window.screen.animate(2.0, &mut window.text);
    window.was_given(&["Down 200,600", "Move 200,500", "Up 200,500"]);
}

#[test]
fn the_window_follows_a_screen_that_changes_its_size() {
    let mut window = Window::open();
    *window.size.lock().unwrap() = (874.0, 402.0);
    window.screen.tree.set_focus(Some(window.screen.ids.area));
    window.press(WindowKey::Enter);
    window.until(|screen| screen.size == (874.0, 402.0));
    window.drag((800.0, 100.0), (800.0, 100.0));
    window.was_given(&["Enter", "Down 800,100", "Move 800,100", "Up 800,100"]);
}

#[test]
fn a_device_lost_while_the_screen_is_being_stopped_says_why() {
    let mut window = Window::open();
    window.screen.mode = Mode::Freezing;
    let refuse = || Err(Error::new(ErrorCode::Unavailable, "adb が失敗しました"));
    window.screen.shown.as_mut().unwrap().viewer = Viewer::over(refuse, Arc::new(|| {}));
    window.until(|screen| !screen.is_connected());
    assert_eq!(window.card().cause, "adb が失敗しました");
}

#[test]
fn a_place_picked_on_one_still_is_not_noted_on_the_next() {
    let mut window = Window::open();
    window.annotate();
    window.drag(CART, CART);
    window.send(Event::Text("青くして".into()));
    window.click(window.screen.ids.annotate);
    window.annotate();
    assert_eq!(window.screen.picked, None);
    assert!(!window.screen.can_add());
}

#[test]
fn notes_outlast_an_end_of_the_device_that_fails() {
    let mut window = Window::open();
    window.annotate();
    window.note(CART, "青くして");
    let id = window.screen.chosen.clone().unwrap();
    window.screen.tasks.push((id.clone(), Task::ShutDown));
    window.screen.follow_the_choice(&mut window.text);
    let failed = Err(Error::new(ErrorCode::Unavailable, "simctl が失敗しました"));
    window.screen.finished(&id, Task::ShutDown, failed);
    window
        .screen
        .listed(canned::found(Demo::Preview), &mut window.text);
    assert_eq!(window.comments(), ["青くして"]);
    assert!(window.screen.still.is_some());
}

#[test]
fn notes_outlast_a_new_connection_to_the_same_device() {
    let mut window = Window::open();
    window.annotate();
    window.note(CART, "青くして");
    window.screen.shown.as_mut().unwrap().trouble = Some("切れました".into());
    window.click(window.screen.ids.reload);
    window
        .screen
        .listed(canned::found(Demo::Preview), &mut window.text);
    assert_eq!(window.comments(), ["青くして"]);
    assert!(window.screen.still.is_some());
}

#[test]
fn the_same_note_made_again_while_the_first_is_sent_is_kept() {
    let mut window = Window::open();
    window.annotate();
    window.note(CART, "青くして");
    window.screen.sent_off();
    window.note(CART, "青くして");
    window.sent();
    assert_eq!(window.comments(), ["青くして"]);
}

fn emulator(id: &str, serial: &str) -> Device {
    Device {
        id: id.into(),
        name: "Pixel_9".into(),
        os: "Android".into(),
        platform: Platform::Android,
        power: Power::On,
        handle: Handle::Emulator {
            serial: Some(serial.into()),
        },
    }
}

fn found(devices: Vec<Device>) -> Found {
    Found {
        devices,
        ..Found::default()
    }
}

impl Window {
    fn noted_on(device: Device) -> Window {
        let mut window = Window::open();
        window.screen.listed(found(vec![device]), &mut window.text);
        window.watch_again();
        window.annotate();
        window.note(CART, "青くして");
        window
    }

    fn watch_again(&mut self) -> Given {
        let given = Given::default();
        let phone = FakePhone {
            given: given.clone(),
            size: self.size.clone(),
            drawn: (0.0, 0.0),
        };
        self.screen.shown = Some(Shown {
            device: self.screen.of.clone().unwrap(),
            viewer: Viewer::over(move || Ok(Box::new(phone)), Arc::new(|| {})),
            size: None,
            trouble: None,
        });
        self.until(|screen| screen.is_connected() && screen.picture.is_some());
        given
    }
}

#[test]
fn notes_outlast_a_list_that_could_not_be_read() {
    let mut window = Window::noted_on(emulator("Pixel_9", "emulator-5554"));
    let unread = Found {
        missing: vec!["adb が失敗しました".into()],
        unlisted: vec![Platform::Android],
        ..canned::found(Demo::Preview)
    };
    window.screen.listed(unread, &mut window.text);
    assert_eq!(window.screen.chosen.as_deref(), Some("Pixel_9"));
    assert_eq!(window.comments(), ["青くして"]);
}

#[test]
fn notes_outlast_a_second_emulator_of_the_same_avd() {
    let mut window = Window::noted_on(emulator("Pixel_9", "emulator-5556"));
    let two = vec![
        emulator("emulator-5554", "emulator-5554"),
        emulator("emulator-5556", "emulator-5556"),
    ];
    window.screen.listed(found(two), &mut window.text);
    assert_eq!(window.screen.chosen.as_deref(), Some("emulator-5556"));
    assert_eq!(window.comments(), ["青くして"]);
    let one = vec![emulator("Pixel_9", "emulator-5556")];
    window.screen.listed(found(one), &mut window.text);
    assert_eq!(window.screen.chosen.as_deref(), Some("Pixel_9"));
    assert_eq!(window.comments(), ["青くして"]);
    assert!(window.screen.is_connected());
}

#[test]
fn an_avd_that_runs_under_another_serial_is_connected_anew() {
    let mut window = Window::noted_on(emulator("Pixel_9", "emulator-5554"));
    let moved = vec![emulator("Pixel_9", "emulator-5556")];
    window.screen.listed(found(moved), &mut window.text);
    assert!(window.screen.shown.is_none());
    assert!(window.comments().is_empty());
}

#[test]
fn a_late_list_does_not_replace_a_newer_one() {
    let mut window = Window::noted_on(emulator("Pixel_9", "emulator-5554"));
    let early = window.screen.expect_the_devices();
    let late = window.screen.expect_the_devices();
    let mut off = emulator("Pixel_9", "");
    off.power = Power::Off;
    let on = found(vec![emulator("Pixel_9", "emulator-5554")]);
    window.screen.devices_came(late, on, &mut window.text);
    window
        .screen
        .devices_came(early, found(vec![off]), &mut window.text);
    assert_eq!(window.screen.device().unwrap().power, Power::On);
    assert_eq!(window.comments(), ["青くして"]);
}

#[test]
fn a_finger_is_lifted_from_the_device_that_is_left() {
    let mut window = Window::open();
    let mut two = canned::found(Demo::Preview).devices;
    two.push(Device {
        id: "other".into(),
        ..two[0].clone()
    });
    window.screen.listed(found(two), &mut window.text);
    let pos = window.on_the_screen((200.0, 600.0));
    let lower = window.on_the_screen((200.0, 700.0));
    window.screen.tree.set_now(1.0);
    window.send(Event::Wheel {
        pos,
        delta: Point::new(0.0, pos.y - lower.y),
        glide: false,
    });
    window
        .screen
        .on_choice(window.screen.ids.devices, 1, &mut window.text);
    let on_the_other = window.watch_again();
    window.screen.animate(2.0, &mut window.text);
    window.click(window.screen.ids.home);
    window.was_given(&["Down 200,600", "Move 200,500", "Up 200,500"]);
    window.given = on_the_other;
    window.was_given(&["Home"]);
}

#[test]
fn a_place_of_the_last_still_is_not_noted_while_the_next_is_taken() {
    let mut window = Window::open();
    window.annotate();
    window.drag(CART, CART);
    window.send(Event::Text("青くして".into()));
    window.click(window.screen.ids.annotate);
    window.click(window.screen.ids.annotate);
    assert_eq!(window.screen.mode, Mode::Freezing);
    window.click(window.screen.ids.add);
    assert!(window.screen.notes.is_empty());
}

#[test]
fn the_log_of_an_emulator_goes_when_its_avd_runs_anew() {
    let mut window = Window::open();
    let first = found(vec![emulator("Pixel_9", "emulator-5554")]);
    window.screen.listed(first, &mut window.text);
    let asked = window.screen.expect_logs();
    window.screen.logs_came(asked, Ok(vec![entry("old")]));
    let late = window.screen.expect_logs();
    let anew = found(vec![emulator("Pixel_9", "emulator-5556")]);
    window.screen.listed(anew, &mut window.text);
    assert!(window.logged().is_empty());
    window.screen.logs_came(late, Ok(vec![entry("late")]));
    assert!(window.logged().is_empty());
}

#[test]
fn the_log_of_an_emulator_outlasts_its_end() {
    let mut window = Window::open();
    let on = found(vec![emulator("Pixel_9", "emulator-5554")]);
    window.screen.listed(on, &mut window.text);
    let asked = window.screen.expect_logs();
    window.screen.logs_came(asked, Ok(vec![entry("last")]));
    let off = found(vec![Device {
        power: Power::Off,
        handle: Handle::Emulator { serial: None },
        ..emulator("Pixel_9", "")
    }]);
    window.screen.listed(off, &mut window.text);
    assert_eq!(window.logged(), ["13:00:00 Shop: last"]);
}

#[test]
fn a_wheel_moves_nothing_more_once_the_screen_is_being_stopped() {
    let mut window = Window::open();
    let pos = window.on_the_screen((200.0, 600.0));
    let lower = window.on_the_screen((200.0, 700.0));
    let wheel = Event::Wheel {
        pos,
        delta: Point::new(0.0, pos.y - lower.y),
        glide: false,
    };
    window.screen.tree.set_now(1.0);
    window.send(wheel.clone());
    window.screen.mode = Mode::Freezing;
    window.send(wheel);
    window.screen.animate(2.0, &mut window.text);
    window.was_given(&["Down 200,600", "Move 200,500", "Up 200,500"]);
}

#[test]
fn two_emulators_of_one_avd_are_told_apart_in_the_choice() {
    let names = ["emulator-5554", "emulator-5556"].map(|serial| name_of(&emulator(serial, serial)));
    assert!(names[0].contains("emulator-5554"), "{names:?}");
    assert!(names[1].contains("emulator-5556"), "{names:?}");
    let alone = name_of(&emulator("Pixel_9", "emulator-5554"));
    assert_eq!(alone, "● Pixel_9（Android）");
}

#[test]
fn a_finger_is_lifted_before_the_screen_is_stopped() {
    let mut window = Window::open();
    let pos = window.on_the_screen((200.0, 600.0));
    let lower = window.on_the_screen((200.0, 700.0));
    window.screen.tree.set_now(1.0);
    window.send(Event::Wheel {
        pos,
        delta: Point::new(0.0, pos.y - lower.y),
        glide: false,
    });
    window.annotate();
    assert_eq!(
        *window.given.lock().unwrap(),
        ["Down 200,600", "Move 200,500", "Up 200,500"]
    );
}

#[test]
fn asking_a_device_that_has_ended_for_its_log_keeps_what_is_there() {
    let mut window = Window::open();
    let on = found(vec![emulator("Pixel_9", "emulator-5554")]);
    window.screen.listed(on, &mut window.text);
    let asked = window.screen.expect_logs();
    window.screen.logs_came(asked, Ok(vec![entry("last")]));
    let off = found(vec![Device {
        power: Power::Off,
        handle: Handle::Emulator { serial: None },
        ..emulator("Pixel_9", "")
    }]);
    window.screen.listed(off, &mut window.text);
    let wake: Wake = Arc::new(|| {});
    window.screen.live = Some(Live {
        desk: Desk::new(wake.clone()),
        courier: Courier::start(wake.clone()),
        wake,
        identity: "/nowhere".into(),
    });
    window.screen.show_page(LOG_PAGE);
    window.screen.sync();
    window.screen.prepare(VIEWPORT, &mut window.text);
    window.screen.tree.set_focus(Some(window.screen.ids.app));
    window.press(WindowKey::Enter);
    let deadline = Instant::now() + Duration::from_millis(500);
    while Instant::now() < deadline {
        window.screen.woken(&mut window.text);
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(window.logged(), ["13:00:00 Shop: last"]);
}

#[test]
fn an_emulator_that_is_being_ended_still_is_when_its_id_changes() {
    let mut window = Window::open();
    let one = found(vec![emulator("Pixel_9", "emulator-5556")]);
    window.screen.listed(one, &mut window.text);
    window.screen.begun(Task::ShutDown);
    let two = vec![
        emulator("emulator-5554", "emulator-5554"),
        emulator("emulator-5556", "emulator-5556"),
    ];
    window.screen.listed(found(two), &mut window.text);
    assert_eq!(window.screen.task(), Some(Task::ShutDown));
    window
        .screen
        .on_choice(window.screen.ids.devices, 0, &mut window.text);
    assert_eq!(window.screen.task(), None);
}

#[test]
fn the_way_to_the_agent_stays_in_sight_however_many_notes_there_are() {
    let mut window = Window::open();
    window.annotate();
    for _ in 0..12 {
        window.note(CART, "ボタンの角を丸くして、文字を太くしてください");
    }
    let (width, height) = crate::ui::MIN_WINDOW;
    let least = Size::new(width as f32, height as f32);
    for size in [least, Size::new(720.0, 640.0), VIEWPORT] {
        window.screen.prepare(size, &mut window.text);
        for id in [window.screen.ids.send, window.screen.ids.copy] {
            let rect = window.screen.tree.window_rect(id).unwrap();
            assert!(
                rect.bottom() <= size.height && rect.right() <= size.width,
                "{size:?} {rect:?}"
            );
        }
        let status = window.screen.ids.status.badge;
        let status = window.screen.tree.window_rect(status).unwrap();
        let send = window.screen.tree.window_rect(window.screen.ids.send);
        assert!(send.unwrap().bottom() <= status.y, "{size:?}");
    }
}

#[test]
fn the_screen_keeps_its_size_when_it_is_stopped() {
    let mut window = Window::open();
    let live = window.screen.map().unwrap().rect();
    window.annotate();
    assert_eq!(window.screen.map().unwrap().rect(), live);
    window.send(Event::PointerMove {
        pos: window.on_the_screen(CART),
    });
    let under = window.screen.ids.under;
    assert_eq!(
        window.label(under),
        "Button 「カートに入れる」 #add-to-cart"
    );
    assert_eq!(window.screen.map().unwrap().rect(), live);
}

#[test]
fn a_short_window_shows_the_pointed_element_in_place_of_the_hint() {
    let mut window = Window::open();
    window.annotate();
    window.note(CART, "青くして");
    let (width, height) = crate::ui::MIN_WINDOW;
    let least = Size::new(width as f32, height as f32);
    window.screen.prepare(least, &mut window.text);
    let live = window.screen.map().unwrap().rect();
    let pos = window.on_the_screen(LATER);
    let point = Event::PointerMove { pos };
    window.screen.dispatch(point, &mut window.text);
    window.screen.prepare(least, &mut window.text);
    let ids = &window.screen.ids;
    let tree = &window.screen.tree;
    assert!(tree.is_hidden(ids.hint) && tree.is_hidden(ids.under));
    assert!(!tree.is_hidden(ids.pointed));
    assert_eq!(window.label(ids.pointed), window.screen.under_the_hint());
    assert_eq!(window.screen.map().unwrap().rect(), live);
    let first = tree.visible_rect(window.screen.edits[0]).unwrap();
    assert!(first.bottom() <= tree.window_rect(ids.handing).unwrap().y);
}

#[test]
fn the_focus_goes_to_the_devices_when_the_device_is_ended() {
    let mut window = Window::open();
    window.click(window.screen.ids.power);
    window.press(WindowKey::Tab);
    window.press(WindowKey::Space);
    let focused = window.screen.tree.focused();
    assert_eq!(focused, Some(window.screen.ids.devices));
}

#[test]
fn return_ends_no_device_and_the_question_names_the_notes() {
    let mut window = Window::open();
    window.annotate();
    window.note(CART, "青くして");
    window.click(window.screen.ids.power);
    let (alert, _) = window.screen.question.clone().unwrap();
    assert_eq!(window.screen.tasks, []);
    let told = window.screen.what_goes_with_the_device();
    assert_eq!(told.as_deref(), Some("注釈 1 件"));
    assert!(window.screen.tree.get::<Alert>(alert).is_some());
    window.press(WindowKey::Enter);
    assert!(window.screen.question.is_none());
    assert_eq!(window.screen.tasks, []);
    assert_eq!(window.comments(), ["青くして"]);
    let focused = window.screen.tree.focused();
    assert_eq!(focused, Some(window.screen.ids.power));
}

#[test]
fn notes_go_with_another_choice_only_after_a_yes() {
    for (keys, chosen, left) in [
        (&[WindowKey::Escape][..], "one", 1),
        (&[WindowKey::Tab, WindowKey::Space][..], "two", 0),
    ] {
        let mut window = Window::open();
        let mut devices = canned::found(Demo::Preview).devices;
        devices[0].id = "one".into();
        devices.push(Device {
            id: "two".into(),
            ..devices[0].clone()
        });
        window.screen.listed(found(devices), &mut window.text);
        window.watch_again();
        window.annotate();
        window.note(CART, "青くして");
        let choice = window.screen.ids.devices;
        window.screen.on_choice(choice, 1, &mut window.text);
        assert_eq!(window.screen.chosen.as_deref(), Some("one"));
        let popup = window.screen.tree.get::<PopUpButton>(choice).unwrap();
        assert_eq!(popup.selected(), 0);
        for key in keys {
            window.press(*key);
        }
        assert_eq!(window.screen.chosen.as_deref(), Some(chosen));
        assert_eq!(window.comments().len(), left);
    }
}

#[test]
fn a_note_is_edited_where_it_is_and_what_was_removed_comes_back() {
    let mut window = Window::open();
    window.annotate();
    window.note(CART, "青くして");
    window.note(LATER, "消して");
    window.click(window.screen.edits[0]);
    assert_eq!(window.screen.comment(), "青くして");
    window.send(Event::Text("ください".into()));
    assert!(window.screen.can_add());
    window.click(window.screen.ids.add);
    assert_eq!(window.comments().len(), 2);
    assert!(window.comments()[0].contains("ください"));
    assert_eq!(window.comments()[1], "消して");

    let before: Vec<String> = window.comments().iter().map(|c| c.to_string()).collect();
    window.click(window.screen.deletes[0]);
    assert_eq!(window.comments(), ["消して"]);
    window.press(WindowKey::Space);
    assert_eq!(window.comments(), before);
    let first = window.screen.edits.first().copied();
    assert_eq!(window.screen.tree.focused(), first);
    window.click(window.screen.ids.clear);
    assert!(window.comments().is_empty());
    window.click(window.screen.ids.undo);
    assert_eq!(window.comments(), before);
}

#[test]
fn removed_notes_wait_until_there_is_room_for_them() {
    let mut window = Window::open();
    window.annotate();
    for number in 1..=MAX_ANNOTATIONS {
        window.note(CART, &format!("消す {number}"));
    }
    window.click(window.screen.ids.clear);
    window.note(LATER, "新しい");
    window.click(window.screen.ids.undo);
    assert_eq!(window.comments().len(), MAX_ANNOTATIONS);
    let undo = window.screen.ids.undo;
    assert!(!window.screen.tree.is_hidden(window.screen.ids.undo_row));
    assert!(!window.screen.tree.is_enabled(undo));
    let last = format!("消す {MAX_ANNOTATIONS}");
    assert!(!window.comments().contains(&last.as_str()));

    let new = window.comments().iter().position(|c| *c == "新しい");
    let new = new.unwrap();
    window.screen.remove_notes(new..new + 1, &mut window.text);
    window.screen.sync();
    window.screen.prepare(VIEWPORT, &mut window.text);
    assert!(window.screen.tree.is_enabled(undo));
    window.click(undo);
    assert!(window.comments().contains(&last.as_str()));
    assert_eq!(window.screen.removed.len(), 1);
}

#[test]
fn an_element_is_picked_and_noted_without_a_pointer() {
    let mut window = Window::open();
    window.annotate();
    window.press(WindowKey::Tab);
    assert_eq!(
        window.screen.tree.focused(),
        Some(window.screen.ids.area),
        "the screen follows the button that stops it"
    );
    for _ in 0..4 {
        window.press(WindowKey::ArrowDown);
    }
    window.press(WindowKey::Enter);
    window.send(Event::Text("青くして".into()));
    let modifiers = Modifiers {
        command: true,
        ..Default::default()
    };
    window.send(Event::KeyDown {
        key: WindowKey::Enter,
        modifiers,
    });
    assert_eq!(window.comments(), ["青くして"]);
    let place = window.screen.notes[0].place.summary();
    assert_eq!(place, "Button 「カートに入れる」 #add-to-cart");
    assert_eq!(window.screen.tree.focused(), Some(window.screen.ids.area));
    window.was_given(&[]);
}

fn pane(id: u64, here: bool, refusal: Option<&str>) -> AgentPane {
    AgentPane {
        id,
        instance: "first".into(),
        kind: "claude".into(),
        name: format!("pane {id}"),
        cwd: "/elsewhere".into(),
        here,
        refusal: refusal.map(str::to_owned),
    }
}

#[test]
fn a_failed_sending_says_why_beside_the_button_and_keeps_the_notes() {
    let mut window = Window::open();
    window.annotate();
    window.note(CART, "青くして");
    let panes = vec![
        pane(1, true, Some("エージェントが作業中です")),
        pane(2, true, None),
        pane(3, false, None),
    ];
    let listed = CourierEvent::Panes(Ok(panes));
    window.screen.on_courier(listed, &mut window.text);
    window.screen.sync();
    assert_eq!(window.screen.pane().map(|pane| pane.id), Some(2));
    window.screen.sent_off();
    let result = Err(Error::new(ErrorCode::Conflict, "下書きがあります"));
    let sent = CourierEvent::Sent { pane: 2, result };
    window.screen.on_courier(sent, &mut window.text);
    window.screen.sync();
    let outcome = window.screen.ids.outcome;
    assert_eq!(window.label(outcome), "pane 2（claude）: 下書きがあります");
    assert!(!window.screen.tree.is_hidden(outcome));
    assert!(window.screen.tree.is_enabled(window.screen.ids.send));
    assert_eq!(window.comments(), ["青くして"]);

    let busy = vec![pane(2, true, Some("エージェントが作業中です"))];
    let listed = CourierEvent::Panes(Ok(busy));
    window.screen.on_courier(listed, &mut window.text);
    window.screen.sync();
    assert!(!window.screen.tree.is_enabled(window.screen.ids.send));
    let lost = Err(Error::new(ErrorCode::Unavailable, "サーバーが無効です"));
    window
        .screen
        .on_courier(CourierEvent::Panes(lost), &mut window.text);
    window.screen.sync();
    let state = window.label(window.screen.ids.pane_state);
    assert!(state.contains("サーバーが無効です"), "{state}");
}

#[test]
fn a_device_that_did_not_boot_says_why_until_it_is_tried_again() {
    let mut window = Window::open();
    let off = || Device {
        power: Power::Off,
        ..canned::found(Demo::Preview).devices.remove(0)
    };
    window.screen.listed(found(vec![off()]), &mut window.text);
    window.screen.begun(Task::Boot);
    assert_eq!(window.card().way, None);
    let failed = Err(Error::new(ErrorCode::Unavailable, "空き容量がありません"));
    window
        .screen
        .finished(&off().instance(), Task::Boot, failed);
    window.screen.listed(found(vec![off()]), &mut window.text);
    assert_eq!(window.card().cause, "空き容量がありません");
    assert_eq!(window.card().way, Some(Way::BootAgain));
}
