use std::sync::Arc;
use std::thread;
use std::time::Duration;

use serde::Serialize;

use super::camera::Camera;
use crate::error::{Error, ErrorCode, Result};
use crate::frame::Rgba;
use crate::model::CssRect;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Touch {
    Down,
    Move,
    Up,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Button {
    Home,
    Back,
    Lock,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Key {
    Enter,
    Backspace,
    Tab,
    Escape,
    Left,
    Right,
    Up,
    Down,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Element {
    pub role: String,
    pub label: Option<String>,
    pub value: Option<String>,
    pub id: Option<String>,
    pub rect: CssRect,
    pub enabled: bool,
    pub depth: usize,
}

const TAP: Duration = Duration::from_millis(60);
const SWIPE_STEPS: u32 = 16;

pub(crate) fn outcome_unknown(error: Error) -> Error {
    Error::new(ErrorCode::OutcomeUnknown, error.message)
}

pub trait Phone {
    fn size(&self) -> (f64, f64);

    fn picture(&mut self) -> Result<Rgba>;

    fn new_picture(&mut self) -> Result<Option<Rgba>>;

    fn pause(&self) -> Duration;

    fn touch(&mut self, touch: Touch, at: (f64, f64)) -> Result<()>;

    fn press(&mut self, button: Button) -> Result<()>;

    fn key(&mut self, key: Key) -> Result<()>;

    fn type_keys(&mut self, text: &str) -> Result<()>;

    fn insert(&mut self, text: &str) -> Result<()>;

    fn elements(&mut self) -> Result<Vec<Element>>;

    /// For a phone whose pictures take so long that the input must not wait for them.
    fn camera(&self) -> Option<Arc<dyn Camera>> {
        None
    }

    fn tap(&mut self, at: (f64, f64)) -> Result<()> {
        let down = self.touch(Touch::Down, at);
        thread::sleep(TAP);
        down.and(self.touch(Touch::Up, at).map_err(outcome_unknown))
    }

    fn swipe(&mut self, from: (f64, f64), to: (f64, f64), time: Duration) -> Result<()> {
        let mut moved = self.touch(Touch::Down, from);
        let mut at = from;
        for step in 1..=SWIPE_STEPS {
            if moved.is_err() {
                break;
            }
            thread::sleep(time / SWIPE_STEPS);
            let part = f64::from(step) / f64::from(SWIPE_STEPS);
            let along = |from: f64, to: f64| from + (to - from) * part;
            at = (along(from.0, to.0), along(from.1, to.1));
            moved = self.touch(Touch::Move, at).map_err(outcome_unknown);
        }
        moved.and(self.touch(Touch::Up, at).map_err(outcome_unknown))
    }

    fn check_on_screen(&self, (x, y): (f64, f64)) -> Result<()> {
        let (width, height) = self.size();
        if (0.0..width).contains(&x) && (0.0..height).contains(&y) {
            return Ok(());
        }
        Err(Error::new(
            ErrorCode::InvalidRequest,
            format!("{x},{y} は画面（{width}x{height}）の外です"),
        ))
    }
}

#[cfg(any(test, all(target_os = "macos", feature = "native")))]
pub(crate) fn check_upright(root: Option<&Element>, (width, height): (f64, f64)) -> Result<()> {
    let is_wide = |width: f64, height: f64| width > height;
    match root {
        Some(root) if is_wide(root.rect.width, root.rect.height) != is_wide(width, height) => {
            Err(Error::new(
                ErrorCode::Unavailable,
                "横向きの画面の要素は読み取れません。デバイスを縦向きにしてください",
            ))
        }
        _ => Ok(()),
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Sought {
    Id(String),
    Label(String),
}

impl Element {
    pub fn is(&self, sought: &Sought) -> bool {
        match sought {
            Sought::Id(id) => self.id.as_ref() == Some(id),
            Sought::Label(label) => self.label.as_ref() == Some(label),
        }
    }

    pub fn center_on(&self, (width, height): (f64, f64)) -> (f64, f64) {
        let middle = |start: f64, length: f64, side: f64| {
            (start.clamp(0.0, side) + (start + length).clamp(0.0, side)) / 2.0
        };
        let rect = &self.rect;
        (
            middle(rect.x, rect.width, width),
            middle(rect.y, rect.height, height),
        )
    }

    pub fn holds(&self, (x, y): (f64, f64)) -> bool {
        let rect = &self.rect;
        (rect.x..rect.x + rect.width).contains(&x) && (rect.y..rect.y + rect.height).contains(&y)
    }

    fn area(&self) -> f64 {
        self.rect.width * self.rect.height
    }

    /// For a person: an Android identifier goes without the package it repeats.
    pub fn summary(&self) -> String {
        let mut parts = vec![self.role.clone()];
        parts.extend(self.label.as_ref().map(|label| format!("「{label}」")));
        let own_part = |id: &str| id.rsplit(":id/").next().unwrap_or(id).to_owned();
        parts.extend(self.id.as_ref().map(|id| format!("#{}", own_part(id))));
        parts.join(" ")
    }
}

pub fn element_at(elements: &[Element], at: (f64, f64)) -> Option<&Element> {
    elements
        .iter()
        .rev()
        .filter(|element| element.holds(at))
        .min_by(|a, b| a.area().total_cmp(&b.area()))
}

pub(crate) fn on_screen(mut elements: Vec<Element>, (width, height): (f64, f64)) -> Vec<Element> {
    elements.retain(|Element { rect, .. }| {
        let has_an_area = rect.width > 0.0 && rect.height > 0.0;
        has_an_area
            && rect.x < width
            && rect.y < height
            && rect.x + rect.width > 0.0
            && rect.y + rect.height > 0.0
    });
    elements
}

pub fn find<'a>(elements: &'a [Element], sought: &Sought) -> Result<&'a Element> {
    let mut found: Vec<&Element> = elements.iter().filter(|e| e.is(sought)).collect();
    found.dedup_by_key(|element| element.rect);
    match found[..] {
        [only] => Ok(only),
        [] => Err(Error::new(
            ErrorCode::NotFound,
            "その要素は画面にありません。elements で確かめてください",
        )),
        _ => Err(Error::new(
            ErrorCode::Conflict,
            format!(
                "{} 個の要素に当てはまります。--at で場所を指定してください",
                found.len()
            ),
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::super::testkit::FakePhone;
    use super::*;

    fn element(role: &str, label: &str, rect: (f64, f64, f64, f64)) -> Element {
        let (x, y, width, height) = rect;
        Element {
            role: role.into(),
            label: Some(label.into()),
            value: None,
            id: None,
            rect: CssRect {
                x,
                y,
                width,
                height,
            },
            enabled: true,
            depth: 0,
        }
    }

    #[test]
    fn the_smallest_element_under_a_point_is_the_one_meant() {
        let elements = [
            element("Application", "app", (0.0, 0.0, 400.0, 800.0)),
            element("Button", "save", (10.0, 10.0, 100.0, 40.0)),
            element("Image", "icon", (10.0, 10.0, 100.0, 40.0)),
        ];
        let at = |at| element_at(&elements, at).map(|e| e.role.as_str());
        assert_eq!(at((50.0, 30.0)), Some("Image"));
        assert_eq!(at((300.0, 700.0)), Some("Application"));
        assert_eq!(at((500.0, 30.0)), None);
    }

    #[test]
    fn an_element_is_found_only_when_one_place_fits() {
        let mut elements = vec![
            element("Button", "save", (0.0, 0.0, 10.0, 10.0)),
            element("StaticText", "save", (0.0, 0.0, 10.0, 10.0)),
        ];
        let save = Sought::Label("save".into());
        assert_eq!(find(&elements, &save).unwrap().role, "Button");
        elements.push(element("Button", "save", (0.0, 50.0, 10.0, 10.0)));
        assert_eq!(
            find(&elements, &save).unwrap_err().code,
            ErrorCode::Conflict
        );
        let none = Sought::Id("save".into());
        assert_eq!(
            find(&elements, &none).unwrap_err().code,
            ErrorCode::NotFound
        );
    }

    #[test]
    fn an_app_on_its_side_is_refused_rather_than_misplaced() {
        let screen = (402.0, 874.0);
        let app = |width, height| element("Application", "", (0.0, 0.0, width, height));
        assert!(check_upright(Some(&app(402.0, 874.0)), screen).is_ok());
        assert!(check_upright(Some(&app(874.0, 402.0)), screen).is_err());
        assert!(check_upright(None, screen).is_ok());
    }

    #[test]
    fn the_screen_ends_before_its_width_and_height() {
        let phone = FakePhone::default();
        for on in [(0.0, 0.0), (399.0, 799.0), (399.9, 799.9)] {
            assert!(phone.check_on_screen(on).is_ok(), "{on:?}");
        }
        for off in [(400.0, 10.0), (10.0, 800.0), (400.0, 800.0), (-0.1, 10.0)] {
            assert!(phone.check_on_screen(off).is_err(), "{off:?}");
        }
    }

    #[test]
    fn elements_scrolled_out_of_sight_are_not_on_the_screen() {
        let elements = vec![
            element("Application", "app", (0.0, 0.0, 400.0, 800.0)),
            element("Button", "above", (0.0, -90.0, 400.0, 90.0)),
            element("Button", "in", (0.0, 100.0, 400.0, 90.0)),
            element("Button", "half in", (0.0, 780.0, 400.0, 90.0)),
            element("Button", "below", (0.0, 800.0, 400.0, 90.0)),
            element("Button", "beside", (400.0, 100.0, 400.0, 90.0)),
        ];
        let shown = on_screen(elements, (400.0, 800.0));
        let labels: Vec<_> = shown.iter().filter_map(|e| e.label.as_deref()).collect();
        assert_eq!(labels, ["app", "in", "half in"]);
    }

    #[test]
    fn an_element_without_an_area_is_not_on_the_screen() {
        let elements = vec![
            element("Button", "thin", (100.0, 100.0, 0.0, 20.0)),
            element("Button", "flat", (100.0, 100.0, 20.0, 0.0)),
            element("Button", "small", (100.0, 100.0, 1.0, 1.0)),
        ];
        let shown = on_screen(elements, (400.0, 800.0));
        assert_eq!(shown.len(), 1);
        assert_eq!(shown[0].label.as_deref(), Some("small"));
    }

    #[test]
    fn a_summary_leaves_out_the_package_of_an_android_identifier() {
        let summary = |id: &str| {
            let id = Some(id.to_owned());
            let button = element("Button", "Buy", (0.0, 0.0, 10.0, 10.0));
            Element { id, ..button }.summary()
        };
        assert_eq!(summary("com.example.shop:id/buy"), "Button 「Buy」 #buy");
        assert_eq!(summary("add-to-cart"), "Button 「Buy」 #add-to-cart");
    }

    fn refusing(nth: usize) -> FakePhone {
        FakePhone {
            refused: Some(nth),
            ..FakePhone::default()
        }
    }

    #[test]
    fn a_finger_is_lifted_even_when_putting_it_down_failed() {
        let mut phone = refusing(1);
        assert!(phone.tap((1.0, 2.0)).is_err());
        assert_eq!(*phone.given.lock().unwrap(), ["Down 1,2", "Up 1,2"]);
    }

    #[test]
    fn a_swipe_that_breaks_off_lifts_the_finger_where_it_was() {
        let mut phone = refusing(3);
        let time = Duration::from_millis(16);
        let error = phone.swipe((0.0, 0.0), (16.0, 32.0), time).unwrap_err();
        assert_eq!(error.code, ErrorCode::OutcomeUnknown);
        assert_eq!(
            *phone.given.lock().unwrap(),
            ["Down 0,0", "Move 1,2", "Move 2,4", "Up 2,4"]
        );
    }
}
