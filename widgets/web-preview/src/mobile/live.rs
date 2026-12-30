use std::sync::mpsc::{self, RecvTimeoutError};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread;
use std::time::Duration;

use super::camera::Studio;
use super::{Button, Device, Element, Found, Key, LogEntry, LogQuery, Phone, Touch};
use crate::error::Result;
use crate::frame::Rgba;

const MOST_FREEZES: usize = 3;
const LOOK_AT_THE_STUDIO: Duration = Duration::from_millis(100);

pub type Wake = Arc<dyn Fn() + Send + Sync>;

#[derive(Clone, Debug, PartialEq)]
pub enum Input {
    Touch(Touch, (f64, f64)),
    Press(Button),
    Key(Key),
    Text(String),
}

enum Order {
    Input(Input),
    Freeze,
}

#[derive(Debug)]
pub struct Frozen {
    pub image: Arc<Rgba>,
    pub size: (f64, f64),
    pub elements: Result<Vec<Element>>,
}

impl Frozen {
    fn shot(&self) -> Shot {
        Shot {
            image: self.image.clone(),
            size: self.size,
        }
    }
}

#[derive(Debug)]
pub enum ViewerNews {
    Connected { size: (f64, f64) },
    Frozen(Result<Frozen>),
    Refused(crate::error::Error),
    Lost(crate::error::Error),
}

#[derive(Clone, Debug, PartialEq)]
pub struct Shot {
    pub image: Arc<Rgba>,
    pub size: (f64, f64),
}

pub struct Viewer {
    orders: mpsc::Sender<Order>,
    news: mpsc::Receiver<ViewerNews>,
    newest: Arc<Mutex<Option<Shot>>>,
}

impl Viewer {
    pub fn start(device: Device, wake: Wake) -> Viewer {
        Self::over(move || device.connect(), wake)
    }

    pub fn over(
        connect: impl FnOnce() -> Result<Box<dyn Phone>> + Send + 'static,
        wake: Wake,
    ) -> Viewer {
        let (orders, ordered) = mpsc::channel();
        let (teller, news) = mpsc::channel();
        let newest = Arc::new(Mutex::new(None));
        let shown = newest.clone();
        thread::spawn(move || {
            let tell = |news| {
                if teller.send(news).is_ok() {
                    wake();
                }
            };
            let show = |shot| {
                *shown.lock().unwrap_or_else(PoisonError::into_inner) = Some(shot);
                wake();
            };
            let ended = connect().and_then(|mut phone| {
                tell(ViewerNews::Connected { size: phone.size() });
                watch(&mut *phone, &ordered, &tell, &show)
            });
            if let Err(error) = ended {
                tell(ViewerNews::Lost(error));
            }
        });
        Viewer {
            orders,
            news,
            newest,
        }
    }

    pub fn input(&self, input: Input) {
        self.order(Order::Input(input));
    }

    pub fn freeze(&self) {
        self.order(Order::Freeze);
    }

    fn order(&self, order: Order) {
        let _ = self.orders.send(order);
    }

    pub fn poll(&self) -> Vec<ViewerNews> {
        self.news.try_iter().collect()
    }

    pub fn take_picture(&self) -> Option<Shot> {
        let mut newest = self.newest.lock().unwrap_or_else(PoisonError::into_inner);
        newest.take()
    }
}

fn watch(
    phone: &mut dyn Phone,
    ordered: &mpsc::Receiver<Order>,
    tell: &impl Fn(ViewerNews),
    show: &(impl Fn(Shot) + Sync),
) -> Result<()> {
    let mut finger = None;
    let ended = match phone.camera() {
        Some(camera) => {
            let studio = Studio::new(camera, show);
            thread::scope(|scope| {
                studio.open(scope);
                let ended = operate(phone, ordered, tell, &studio, &mut finger);
                studio.close();
                ended
            })
        }
        None => follow(phone, ordered, tell, show, &mut finger),
    };
    let lifted = finger.map_or(Ok(()), |at| phone.touch(Touch::Up, at));
    ended.and(lifted)
}

fn follow(
    phone: &mut dyn Phone,
    ordered: &mpsc::Receiver<Order>,
    tell: &impl Fn(ViewerNews),
    show: &impl Fn(Shot),
    finger: &mut Option<(f64, f64)>,
) -> Result<()> {
    loop {
        if let Some(image) = phone.new_picture()? {
            show(Shot {
                image: Arc::new(image),
                size: phone.size(),
            });
        }
        let first = match ordered.recv_timeout(phone.pause()) {
            Ok(order) => order,
            Err(RecvTimeoutError::Timeout) => continue,
            Err(RecvTimeoutError::Disconnected) => return Ok(()),
        };
        for order in joined([first].into_iter().chain(ordered.try_iter())) {
            match order {
                Order::Input(input) => hand_in(phone, input, tell, finger),
                Order::Freeze => {
                    let frozen = freeze(phone);
                    if let Ok(frozen) = &frozen {
                        show(frozen.shot());
                    }
                    tell(ViewerNews::Frozen(frozen));
                }
            }
        }
    }
}

/// Follows the orders while the studio takes the pictures.
fn operate(
    phone: &mut dyn Phone,
    ordered: &mpsc::Receiver<Order>,
    tell: &impl Fn(ViewerNews),
    studio: &Studio<impl Fn(Shot) + Sync>,
    finger: &mut Option<(f64, f64)>,
) -> Result<()> {
    loop {
        let first = ordered.recv_timeout(LOOK_AT_THE_STUDIO);
        if let Some(failure) = studio.failure() {
            return Err(failure);
        }
        let first = match first {
            Ok(order) => order,
            Err(RecvTimeoutError::Timeout) => continue,
            Err(RecvTimeoutError::Disconnected) => return Ok(()),
        };
        for order in joined([first].into_iter().chain(ordered.try_iter())) {
            match order {
                Order::Input(input @ Input::Touch(Touch::Down, _)) => {
                    studio.hold();
                    hand_in(phone, input, tell, finger);
                }
                Order::Input(input) => {
                    hand_in(phone, input, tell, finger);
                    studio.stir();
                }
                Order::Freeze => {
                    let frozen = studio.still(|| freeze(phone), Frozen::shot);
                    tell(ViewerNews::Frozen(frozen));
                }
            }
        }
    }
}

fn hand_in(
    phone: &mut dyn Phone,
    input: Input,
    tell: &impl Fn(ViewerNews),
    finger: &mut Option<(f64, f64)>,
) {
    match input {
        Input::Touch(Touch::Down, at) => *finger = Some(at),
        Input::Touch(Touch::Move, at) if finger.is_some() => *finger = Some(at),
        Input::Touch(Touch::Up, _) => *finger = None,
        _ => {}
    }
    if let Err(error) = give(phone, input) {
        tell(ViewerNews::Refused(error));
    }
}

fn freeze(phone: &mut dyn Phone) -> Result<Frozen> {
    let is_wide = |(width, height): (f64, f64)| width > height;
    let mut tries = 1..=MOST_FREEZES;
    loop {
        let is_the_last = tries.next() == Some(MOST_FREEZES);
        let image = phone.picture()?;
        let size = phone.size();
        let elements = phone.elements();
        let has_turned = is_wide(size) != is_wide(phone.size());
        if has_turned && !is_the_last {
            continue;
        }
        let elements = match has_turned {
            true => Err(super::unavailable(
                "画面が回転しているため、要素を読めません",
            )),
            false => elements,
        };
        return Ok(Frozen {
            image: Arc::new(image),
            size,
            elements,
        });
    }
}

fn joined(orders: impl Iterator<Item = Order>) -> Vec<Order> {
    let mut joined: Vec<Order> = Vec::new();
    for order in orders {
        match (joined.last_mut(), order) {
            (
                Some(Order::Input(Input::Touch(Touch::Move, last))),
                Order::Input(Input::Touch(Touch::Move, at)),
            ) => *last = at,
            (Some(Order::Input(Input::Text(text))), Order::Input(Input::Text(more)))
                if has_keys(text) == has_keys(&more) =>
            {
                text.push_str(&more);
            }
            (_, order) => joined.push(order),
        }
    }
    joined
}

fn has_keys(text: &str) -> bool {
    let has_a_key = |c: char| matches!(c, ' '..='~' | '\n' | '\t');
    text.replace("\r\n", "\n").chars().all(has_a_key)
}

fn give(phone: &mut dyn Phone, input: Input) -> Result<()> {
    match input {
        Input::Touch(touch, at) => phone.touch(touch, at),
        Input::Press(button) => phone.press(button),
        Input::Key(key) => phone.key(key),
        Input::Text(text) => {
            let text = text.replace("\r\n", "\n");
            match has_keys(&text) {
                true => phone.type_keys(&text),
                false => phone.insert(&text),
            }
        }
    }
}

pub enum Errand {
    List(u64, Duration),
    Boot(Device),
    ShutDown(Device),
    Logs(u64, Device, LogQuery),
}

pub enum Done {
    Listed(u64, Found),
    Booted(String, Result<()>),
    ShutDown(String, Result<()>),
    Logs(u64, Result<Vec<LogEntry>>),
}

pub struct Desk {
    done: mpsc::Receiver<Done>,
    teller: mpsc::Sender<Done>,
    wake: Wake,
}

impl Desk {
    pub fn new(wake: Wake) -> Desk {
        let (teller, done) = mpsc::channel();
        Desk { done, teller, wake }
    }

    pub fn run(&self, errand: Errand) {
        let (teller, wake) = (self.teller.clone(), self.wake.clone());
        thread::spawn(move || {
            let done = match errand {
                Errand::List(asked, pause) => {
                    thread::sleep(pause);
                    Done::Listed(asked, super::devices())
                }
                Errand::Boot(device) => Done::Booted(device.instance(), device.boot()),
                Errand::ShutDown(device) => Done::ShutDown(device.instance(), device.shut_down()),
                Errand::Logs(asked, device, query) => Done::Logs(asked, device.logs(&query)),
            };
            if teller.send(done).is_ok() {
                wake();
            }
        });
    }

    pub fn poll(&self) -> Vec<Done> {
        self.done.try_iter().collect()
    }
}

#[cfg(test)]
mod tests {
    use std::time::Instant;

    use super::super::camera::Camera;
    use super::super::testkit::FakePhone;
    use super::*;
    use crate::error::{Error, ErrorCode};

    #[derive(Default)]
    struct Fake {
        given: Arc<Mutex<Vec<String>>>,
        pictures: u8,
    }

    impl Fake {
        fn note(&self, what: impl std::fmt::Debug) -> Result<()> {
            self.given.lock().unwrap().push(format!("{what:?}"));
            Ok(())
        }
    }

    impl Phone for Fake {
        fn size(&self) -> (f64, f64) {
            (400.0, 800.0)
        }
        fn picture(&mut self) -> Result<Rgba> {
            Ok(Rgba {
                width: 1,
                height: 1,
                pixels: vec![self.pictures; 4],
            })
        }
        fn new_picture(&mut self) -> Result<Option<Rgba>> {
            self.pictures += 1;
            match self.pictures {
                1 => self.picture().map(Some),
                _ => Ok(None),
            }
        }
        fn pause(&self) -> Duration {
            Duration::from_secs(10)
        }
        fn touch(&mut self, touch: Touch, at: (f64, f64)) -> Result<()> {
            self.note((touch, at))
        }
        fn press(&mut self, button: Button) -> Result<()> {
            match button {
                Button::Back => Err(Error::new(ErrorCode::InvalidRequest, "none")),
                _ => self.note(button),
            }
        }
        fn key(&mut self, key: Key) -> Result<()> {
            self.note(key)
        }
        fn type_keys(&mut self, text: &str) -> Result<()> {
            self.note(("keys", text))
        }
        fn insert(&mut self, text: &str) -> Result<()> {
            self.note(("insert", text))
        }
        fn elements(&mut self) -> Result<Vec<Element>> {
            Ok(Vec::new())
        }
    }

    fn next(viewer: &Viewer) -> ViewerNews {
        viewer.news.recv_timeout(Duration::from_secs(20)).unwrap()
    }

    #[test]
    fn a_viewer_shows_takes_input_in_order_and_freezes() {
        let given = Arc::new(Mutex::new(Vec::new()));
        let phone = Fake {
            given: given.clone(),
            pictures: 0,
        };
        let viewer = Viewer::over(move || Ok(Box::new(phone)), Arc::new(|| {}));
        assert!(matches!(
            next(&viewer),
            ViewerNews::Connected {
                size: (400.0, 800.0)
            }
        ));
        viewer.input(Input::Press(Button::Home));
        viewer.input(Input::Press(Button::Back));
        viewer.input(Input::Text("a".into()));
        viewer.input(Input::Key(Key::Enter));
        viewer.input(Input::Text("あ".into()));
        viewer.freeze();
        assert!(matches!(next(&viewer), ViewerNews::Refused(_)));
        assert!(matches!(next(&viewer), ViewerNews::Frozen(Ok(_))));
        assert!(viewer.take_picture().is_some());
        assert!(viewer.take_picture().is_none());
        let given = given.lock().unwrap();
        assert_eq!(
            *given,
            ["Home", "(\"keys\", \"a\")", "Enter", "(\"insert\", \"あ\")"]
        );
    }

    #[test]
    fn moves_in_a_row_become_one_and_never_pass_a_press() {
        let touch = |touch, x| Order::Input(Input::Touch(touch, (x, 0.0)));
        let orders = [
            touch(Touch::Down, 0.0),
            touch(Touch::Move, 1.0),
            touch(Touch::Move, 2.0),
            touch(Touch::Up, 2.0),
            touch(Touch::Move, 3.0),
            Order::Input(Input::Text("a".into())),
            Order::Input(Input::Text("b".into())),
        ];
        let joined: Vec<Input> = joined(orders.into_iter())
            .into_iter()
            .filter_map(|order| match order {
                Order::Input(input) => Some(input),
                Order::Freeze => None,
            })
            .collect();
        assert_eq!(
            joined,
            [
                Input::Touch(Touch::Down, (0.0, 0.0)),
                Input::Touch(Touch::Move, (2.0, 0.0)),
                Input::Touch(Touch::Up, (2.0, 0.0)),
                Input::Touch(Touch::Move, (3.0, 0.0)),
                Input::Text("ab".into()),
            ]
        );
    }

    #[test]
    fn a_viewer_says_why_it_could_not_connect_and_ends_when_dropped() {
        let refused = || Err(Error::new(ErrorCode::Unavailable, "no Xcode"));
        let viewer = Viewer::over(refused, Arc::new(|| {}));
        assert!(matches!(next(&viewer), ViewerNews::Lost(error) if error.message == "no Xcode"));

        let given = Arc::new(Mutex::new(Vec::new()));
        let phone = Fake {
            given: given.clone(),
            pictures: 0,
        };
        let viewer = Viewer::over(move || Ok(Box::new(phone)), Arc::new(|| {}));
        next(&viewer);
        drop(viewer);
        let deadline = Instant::now() + Duration::from_secs(20);
        while Arc::strong_count(&given) > 1 {
            assert!(Instant::now() < deadline, "the thread goes on");
            thread::sleep(Duration::from_millis(5));
        }
    }

    struct Changing {
        newest: u8,
        seen: Option<u8>,
    }

    impl Changing {
        fn look(&mut self) -> Rgba {
            self.seen = Some(self.newest);
            Rgba {
                width: 1,
                height: 1,
                pixels: vec![self.newest; 4],
            }
        }
    }

    impl Phone for Changing {
        fn size(&self) -> (f64, f64) {
            (400.0, 800.0)
        }
        fn picture(&mut self) -> Result<Rgba> {
            Ok(self.look())
        }
        fn new_picture(&mut self) -> Result<Option<Rgba>> {
            Ok((self.seen != Some(self.newest)).then(|| self.look()))
        }
        fn pause(&self) -> Duration {
            Duration::from_secs(60)
        }
        fn touch(&mut self, _: Touch, _: (f64, f64)) -> Result<()> {
            self.newest += 1;
            Ok(())
        }
        fn press(&mut self, _: Button) -> Result<()> {
            Ok(())
        }
        fn key(&mut self, _: Key) -> Result<()> {
            Ok(())
        }
        fn type_keys(&mut self, _: &str) -> Result<()> {
            Ok(())
        }
        fn insert(&mut self, _: &str) -> Result<()> {
            Ok(())
        }
        fn elements(&mut self) -> Result<Vec<Element>> {
            Ok(Vec::new())
        }
    }

    #[test]
    fn the_live_screen_is_no_older_than_the_still_taken_of_it() {
        let phone = Changing {
            newest: 1,
            seen: None,
        };
        let (order, orders) = mpsc::channel();
        order
            .send(Order::Input(Input::Touch(Touch::Up, (1.0, 1.0))))
            .unwrap();
        order.send(Order::Freeze).unwrap();
        drop(order);
        let shown = Mutex::new(Vec::new());
        let show = |shot: Shot| shown.lock().unwrap().push(shot.image.pixels[0]);
        watch(&mut { phone }, &orders, &|_| {}, &show).unwrap();
        assert_eq!(shown.lock().unwrap().last(), Some(&2));
    }

    #[test]
    fn pasted_lines_go_in_whole_whatever_ends_them() {
        let mut phone = FakePhone::default();
        for text in ["a\r\nb", "a\rb", "a\u{1b}b"] {
            give(&mut phone, Input::Text(text.into())).unwrap();
        }
        let given = phone.given.lock().unwrap();
        assert_eq!(
            *given,
            ["keys \"a\\nb\"", "insert \"a\\rb\"", "insert \"a\\u{1b}b\""]
        );
    }

    #[test]
    fn letters_with_a_key_are_not_joined_to_those_without() {
        let text = |text: &str| Order::Input(Input::Text(text.into()));
        let orders = [text("a"), text("b"), text("あ"), text("い"), text("c")];
        let joined: Vec<_> = joined(orders.into_iter())
            .into_iter()
            .filter_map(|order| match order {
                Order::Input(Input::Text(text)) => Some(text),
                _ => None,
            })
            .collect();
        assert_eq!(joined, ["ab", "あい", "c"]);
    }

    #[test]
    fn a_finger_is_lifted_when_the_screen_can_no_longer_be_read() {
        let mut phone = FakePhone {
            pictures_that_succeed: Some(1),
            ..FakePhone::default()
        };
        let (order, orders) = mpsc::channel();
        order
            .send(Order::Input(Input::Touch(Touch::Down, (1.0, 2.0))))
            .unwrap();
        let ended = watch(&mut phone, &orders, &|_| {}, &|_| {});
        assert_eq!(ended.unwrap_err().message, "no picture");
        assert_eq!(*phone.given.lock().unwrap(), ["Down 1,2", "Up 1,2"]);
    }

    struct Slow {
        waited_for: Mutex<mpsc::Receiver<Result<Shot>>>,
    }

    impl Camera for Slow {
        fn take(&self) -> Result<Shot> {
            let gone = |_| Error::new(ErrorCode::Unavailable, "gone");
            self.waited_for.lock().unwrap().recv().map_err(gone)?
        }
        fn is_newest(&self, _: &Shot) {}
    }

    #[test]
    fn an_input_waits_for_no_picture_and_the_finger_is_lifted_when_they_end() {
        let (end, waited_for) = mpsc::channel();
        let waited_for = Mutex::new(waited_for);
        let mut phone = FakePhone {
            camera: Some(Arc::new(Slow { waited_for })),
            ..FakePhone::default()
        };
        let given = phone.given.clone();
        let (order, orders) = mpsc::channel();
        let watching = thread::spawn(move || watch(&mut phone, &orders, &|_| {}, &|_| {}));
        for touch in [Touch::Down, Touch::Move] {
            order
                .send(Order::Input(Input::Touch(touch, (1.0, 2.0))))
                .unwrap();
        }
        let deadline = Instant::now() + Duration::from_secs(20);
        while given.lock().unwrap().len() < 2 {
            assert!(Instant::now() < deadline, "the input waits for the picture");
            thread::sleep(Duration::from_millis(5));
        }
        for _ in 0..2 {
            let _ = end.send(Err(Error::new(ErrorCode::Unavailable, "no picture")));
        }
        let ended = watching.join().unwrap();
        assert_eq!(ended.unwrap_err().message, "no picture");
        assert_eq!(*given.lock().unwrap(), ["Down 1,2", "Move 1,2", "Up 1,2"]);
    }

    struct Turning {
        is_wide: bool,
        turns: usize,
    }

    impl Phone for Turning {
        fn size(&self) -> (f64, f64) {
            match self.is_wide {
                true => (800.0, 400.0),
                false => (400.0, 800.0),
            }
        }
        fn picture(&mut self) -> Result<Rgba> {
            let (width, height) = if self.is_wide { (2, 1) } else { (1, 2) };
            Ok(Rgba {
                width,
                height,
                pixels: vec![0; 8],
            })
        }
        fn new_picture(&mut self) -> Result<Option<Rgba>> {
            Ok(None)
        }
        fn pause(&self) -> Duration {
            Duration::ZERO
        }
        fn touch(&mut self, _: Touch, _: (f64, f64)) -> Result<()> {
            Ok(())
        }
        fn press(&mut self, _: Button) -> Result<()> {
            Ok(())
        }
        fn key(&mut self, _: Key) -> Result<()> {
            Ok(())
        }
        fn type_keys(&mut self, _: &str) -> Result<()> {
            Ok(())
        }
        fn insert(&mut self, _: &str) -> Result<()> {
            Ok(())
        }
        fn elements(&mut self) -> Result<Vec<Element>> {
            if self.turns > 0 {
                self.turns -= 1;
                self.is_wide = !self.is_wide;
            }
            Ok(Vec::new())
        }
    }

    #[test]
    fn a_still_and_its_elements_are_of_the_same_turn() {
        let turning = |turns| Turning {
            is_wide: false,
            turns,
        };
        let frozen = freeze(&mut turning(1)).unwrap();
        assert_eq!((frozen.image.width, frozen.size), (2, (800.0, 400.0)));
        assert!(frozen.elements.is_ok());
        assert!(freeze(&mut turning(99)).unwrap().elements.is_err());
    }
}
