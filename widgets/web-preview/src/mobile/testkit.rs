use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use super::camera::Camera;
use super::{Button, Device, Element, Handle, Key, Phone, Platform, Power, Touch};
use crate::error::{Error, ErrorCode, Result};
use crate::frame::Rgba;
use crate::model::CssRect;

pub fn device(id: &str, name: &str, power: Power) -> Device {
    Device {
        id: id.into(),
        name: name.into(),
        os: "iOS 26.5".into(),
        platform: Platform::Ios,
        power,
        handle: Handle::Simulator {
            data: "/nowhere".into(),
        },
    }
}

pub fn element(id: &str, (x, y, width, height): (f64, f64, f64, f64)) -> Element {
    Element {
        role: "Button".into(),
        label: None,
        value: None,
        id: Some(id.into()),
        rect: CssRect {
            x,
            y,
            width,
            height,
        },
        enabled: true,
        depth: 1,
    }
}

#[derive(Default)]
pub struct FakePhone {
    pub given: Arc<Mutex<Vec<String>>>,
    pub looks: VecDeque<Vec<Element>>,
    pub refused: Option<usize>,
    pub looks_that_succeed: Option<usize>,
    pub pictures_that_succeed: Option<usize>,
    pub camera: Option<Arc<dyn Camera>>,
}

impl FakePhone {
    fn note(&self, what: String) -> Result<()> {
        let mut given = self.given.lock().unwrap();
        given.push(what);
        match self.refused == Some(given.len()) {
            true => Err(Error::new(ErrorCode::Unavailable, "refused")),
            false => Ok(()),
        }
    }
}

impl Phone for FakePhone {
    fn size(&self) -> (f64, f64) {
        (400.0, 800.0)
    }
    fn picture(&mut self) -> Result<Rgba> {
        Ok(Rgba {
            width: 1,
            height: 1,
            pixels: vec![0; 4],
        })
    }
    fn new_picture(&mut self) -> Result<Option<Rgba>> {
        match &mut self.pictures_that_succeed {
            Some(0) => return Err(Error::new(ErrorCode::Unavailable, "no picture")),
            Some(left) => *left -= 1,
            None => {}
        }
        Ok(None)
    }
    fn pause(&self) -> Duration {
        Duration::from_secs(60)
    }
    fn touch(&mut self, touch: Touch, (x, y): (f64, f64)) -> Result<()> {
        self.note(format!("{touch:?} {x},{y}"))
    }
    fn press(&mut self, button: Button) -> Result<()> {
        self.note(format!("{button:?}"))
    }
    fn key(&mut self, key: Key) -> Result<()> {
        self.note(format!("{key:?}"))
    }
    fn type_keys(&mut self, text: &str) -> Result<()> {
        self.note(format!("keys {text:?}"))
    }
    fn insert(&mut self, text: &str) -> Result<()> {
        self.note(format!("insert {text:?}"))
    }
    fn camera(&self) -> Option<Arc<dyn Camera>> {
        self.camera.clone()
    }
    fn elements(&mut self) -> Result<Vec<Element>> {
        match &mut self.looks_that_succeed {
            Some(0) => return Err(Error::new(ErrorCode::Unavailable, "unread")),
            Some(left) => *left -= 1,
            None => {}
        }
        let next = self.looks.pop_front().unwrap_or_default();
        if self.looks.is_empty() {
            self.looks.push_back(next.clone());
        }
        Ok(next)
    }
}
