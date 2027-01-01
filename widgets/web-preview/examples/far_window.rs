use std::io::{BufRead, BufReader, Write};
use std::net::Shutdown;
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::mpsc::{self, Receiver, Sender};
use std::thread;

use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use web_preview::client::Link;
use web_preview::error::Result;
use web_preview::frame::decode;
use web_preview::host_noa::{self, Cargo, Errand, HostNoa, name_the_paths_of_the_host};
use web_preview::link::{HostLink, LinkEvent};
use web_preview::model::FrameMeta;
use web_preview::wire::{InputEvent, Request};

const USAGE: &str = "usage: NOA_WEB_PREVIEW_HOST_NOA=FILE far_window ORDERS --far=SOCKET --host=NAME\n\
                     The far window of the Web Preview without a screen: it takes lines of JSON from \
                     the unix socket ORDERS and tells there what happens.";

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum Order {
    LookAt(Vec<(f64, f64)>),
    Ask(Request),
    Input(InputEvent),
    Picture(PathBuf),
    Reconnect,
}

enum News {
    Ordered(Order),
    Woken,
    Left,
}

struct Window {
    link: Link,
    noa: HostNoa,
    wake: Arc<dyn Fn() + Send + Sync>,
    told: UnixStream,
    points: Vec<(f64, f64)>,
    live: u64,
    under_way: Vec<(Request, Errand)>,
}

fn main() {
    let arguments: Vec<String> = std::env::args().skip(1).collect();
    let [orders, far, host] = &arguments[..] else {
        panic!("{USAGE}");
    };
    let far = far.strip_prefix("--far=").expect(USAGE);
    let host = host.strip_prefix("--host=").expect(USAGE);
    let host_noa = std::env::var_os(host_noa::VARIABLE).expect(USAGE);
    let told = UnixStream::connect(orders).expect("the socket of the orders is open");
    let (news, heard) = mpsc::channel();
    hear_orders(told.try_clone().expect("a second descriptor"), news.clone());
    let wake: Arc<dyn Fn() + Send + Sync> = Arc::new(move || {
        let _ = news.send(News::Woken);
    });
    Window {
        link: Link::far(far.into(), wake.clone()),
        noa: HostNoa::new(host.to_owned(), host_noa.into()),
        wake,
        told,
        points: Vec::new(),
        live: 0,
        under_way: Vec::new(),
    }
    .run(&heard);
}

fn hear_orders(orders: UnixStream, news: Sender<News>) {
    thread::spawn(move || {
        for line in BufReader::new(orders)
            .lines()
            .map_while(std::io::Result::ok)
        {
            let order = serde_json::from_str(&line).expect("an order of this window");
            let _ = news.send(News::Ordered(order));
        }
        let _ = news.send(News::Left);
    });
}

impl Window {
    fn run(mut self, heard: &Receiver<News>) {
        for news in heard {
            match news {
                News::Ordered(order) => self.follow(order),
                News::Woken => self.look(),
                News::Left => break,
            }
        }
        let _ = self.told.shutdown(Shutdown::Both);
    }

    fn tell(&mut self, event: &Value) {
        let _ = writeln!(self.told, "{event}");
    }

    fn follow(&mut self, order: Order) {
        match order {
            Order::LookAt(points) => self.points = points,
            Order::Ask(request) => match Cargo::of(&request) {
                Some(cargo) => {
                    let errand = Errand::start(self.noa.clone(), cargo, self.wake.clone());
                    self.under_way.push((request, errand));
                }
                None => self.ask(request),
            },
            Order::Input(event) => {
                let live = self.live;
                self.ask(Request::Input { live, event });
            }
            Order::Picture(path) => {
                let picture = self.noa.picture(&path).map(|bytes| {
                    let digest = Sha256::digest(&bytes);
                    let digest: String = digest.iter().map(|byte| format!("{byte:02x}")).collect();
                    json!({ "bytes": bytes.len(), "sha256": digest })
                });
                self.tell(&json!({ "event": "picture", "path": path, "result": picture }));
            }
            Order::Reconnect => self.link.reconnect(),
        }
    }

    fn ask(&mut self, request: Request) {
        let id = self.link.request(request);
        self.tell(&json!({ "event": "asked", "id": id }));
    }

    fn look(&mut self) {
        for event in self.link.poll() {
            let told = match event {
                LinkEvent::Connected => json!({ "event": "connected" }),
                LinkEvent::Lost { reason } => json!({ "event": "lost", "reason": reason }),
                LinkEvent::Session(view) => json!({ "event": "session", "view": view }),
                LinkEvent::Reply { id, result } => {
                    json!({ "event": "reply", "id": id, "result": result })
                }
                LinkEvent::Frame(meta, bytes) => {
                    self.live = meta.live;
                    let colours = self.colours(&meta, &bytes);
                    self.link.frame_taken(meta.seq);
                    json!({
                        "event": "frame",
                        "meta": meta,
                        "bytes": bytes.len(),
                        "colours": colours,
                    })
                }
            };
            self.tell(&told);
        }
        for (mut request, errand) in std::mem::take(&mut self.under_way) {
            match errand.poll() {
                Some(Ok(paths)) => {
                    name_the_paths_of_the_host(&mut request, paths);
                    self.ask(request);
                }
                Some(Err(error)) => self.tell(&json!({ "event": "not_carried", "error": error })),
                None => self.under_way.push((request, errand)),
            }
        }
    }

    fn colours(&self, meta: &FrameMeta, bytes: &[u8]) -> Result<Vec<Option<[u8; 3]>>> {
        let picture = decode(meta.format, bytes)?;
        let scale = f64::from(picture.width) / meta.css_width;
        let colour = |(x, y): &(f64, f64)| {
            let (x, y) = ((x * scale) as u32, (y * scale) as u32);
            let is_in_the_picture = x < picture.width && y < picture.height;
            let at = 4 * (y as usize * picture.width as usize + x as usize);
            is_in_the_picture.then(|| [0, 1, 2].map(|channel| picture.pixels[at + channel]))
        };
        Ok(self.points.iter().map(colour).collect())
    }
}
