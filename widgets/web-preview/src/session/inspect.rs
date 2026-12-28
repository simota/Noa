use std::collections::HashMap;
use std::future::{Future, poll_fn};
use std::pin::Pin;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::task::{Context, Poll, Waker};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use super::devtools::{short, shown_exception, text_of};
use crate::browser::Cdp;
use crate::error::{Error, ErrorCode, Result};
use crate::limits::{MAX_HTML_CHARS, MAX_TEXT_CHARS};
use crate::model::{Cover, CssRect, ElementInfo, Hit, STYLE_PROPERTIES, Target};
use crate::redact;

const TIME_FOR_ONE_LOOK: Duration = Duration::from_millis(1_900);
const LOOKS_AT_A_MOVING_PAGE: usize = 5;
const WORLD: &str = "noa-web-preview";
const MAX_TAG_CHARS: usize = 64;
const MAX_STYLE_CHARS: usize = 512;
const MAX_COVER_CHARS: usize = 200;
const MAX_LISTED_CHARS: u64 = 16 * 1024 * 1024;
const NEAREST_DEPTH: f64 = 0.001;

// https://html.spec.whatwg.org/#the-form-element: a form and a document have [LegacyOverrideBuiltIns], so an
// element named "attributes" or "querySelectorAll" takes the place of that property.
macro_rules! function {
    ($($body:expr),+ $(,)?) => {
        concat!(
            r#"function () {
  const getter = (type, name) => {
    const get = Object.getOwnPropertyDescriptor(type.prototype, name)?.get;
    return (node) => get?.call(node);
  };
  const kindOf = getter(Node, 'nodeType');
  const isDocument = (root) => kindOf(root) === Node.DOCUMENT_NODE;
  const methodsOf = (root) => (isDocument(root) ? Document : ShadowRoot).prototype;
  const allIn = (root, selector) => methodsOf(root).querySelectorAll.call(root, selector);
  const shadowRootOf = getter(Element, 'shadowRoot');"#,
            $($body,)+
            "}"
        )
    };
}

macro_rules! naming {
    () => {
        r#"
  const parentOf = getter(Node, 'parentElement');
  const nameOf = getter(Element, 'localName');
  const childrenOf = getter(Element, 'children');
  const childrenOfDocument = getter(Document, 'children');
  const childrenOfFragment = getter(DocumentFragment, 'children');
  const outermost = (root) =>
    isDocument(root) ? childrenOfDocument(root) : childrenOfFragment(root);
  const rootOf = (element) => Node.prototype.getRootNode.call(element);
  const attribute = (element, name) => Element.prototype.getAttribute.call(element, name);
  const unique = (root, selector, element) => {
    const found = allIn(root, selector);
    return found.length === 1 && found[0] === element;
  };
  const shortest = (selectors) => selectors.sort((a, b) => a.length - b.length)[0];
  const named = (root, element) => {
    const id = attribute(element, 'id');
    const test = attribute(element, 'data-testid');
    const names = [];
    if (id) names.push('#' + CSS.escape(id));
    if (test) names.push('[data-testid="' + CSS.escape(test) + '"]');
    return names.filter((name) => unique(root, name, element));
  };
  const step = (element) => {
    const name = nameOf(element);
    const parent = parentOf(element);
    let place = 1;
    for (const child of parent ? childrenOf(parent) : outermost(rootOf(element))) {
      if (child === element) break;
      if (nameOf(child) === name) place += 1;
    }
    return CSS.escape(name) + ':nth-of-type(' + place + ')';
  };
  const path = (root, element) => {
    const steps = [step(element)];
    for (let at = parentOf(element); at; at = parentOf(at)) {
      const anchors = named(root, at);
      const name = CSS.escape(nameOf(at));
      if (unique(root, name, at)) anchors.push(name);
      if (anchors.length) {
        const anchored = [shortest(anchors), ...steps].join(' > ');
        if (unique(root, anchored, element)) return anchored;
      }
      steps.unshift(step(at));
    }
    return steps.join(' > ');
  };
  const windowOf = getter(Document, 'defaultView');
  const selectorOf = (element) => {
    const root = rootOf(element);
    const selector = shortest([...named(root, element), path(root, element)]);
    const outer = isDocument(root) ? windowOf(root)?.frameElement : root.host;
    return outer ? selectorOf(outer) + ' >>> ' + selector : selector;
  };
"#
    };
}

const DESCRIBE: &str = function!(
    naming!(),
    r#"
  const isHtml = this instanceof HTMLElement;
  const innerTextOf = getter(HTMLElement, 'innerText');
  const textContentOf = getter(Node, 'textContent');
  const style = getComputedStyle(this);
  const px = (name) => parseFloat(style.getPropertyValue(name)) || 0;
  const content = (size, ...sides) => {
    const edges = sides.flatMap((side) => ['padding-' + side, 'border-' + side + '-width']);
    const isWithEdges = style.boxSizing === 'border-box';
    return px(size) - (isWithEdges ? edges.reduce((sum, edge) => sum + px(edge), 0) : 0);
  };
  return {
    selector: selectorOf(this),
    tag: nameOf(this),
    text: String((isHtml ? innerTextOf(this) : textContentOf(this)) ?? '').trim().slice(0, 8192),
    contentWidth: content('width', 'left', 'right'),
    contentHeight: content('height', 'top', 'bottom'),
    zoom: getter(Element, 'currentCSSZoom')(this) ?? 1,
  };
"#
);

mod outline;
mod raise;
mod trial;

pub(super) use outline::{STEPS, field_to_replace, outline_of, sight_of};
pub(super) use raise::point_out;
pub(super) use trial::{Tried, put_on, try_each, values_now};

const WHAT_IS_HIT: &str = function!(
    r#"
  const [x, y] = arguments;
  const target = this;
  const contains = (outer, inner) => Node.prototype.contains.call(outer, inner);
  const closest = (element, selector) => Element.prototype.closest.call(element, selector);
  const controlOf = getter(HTMLLabelElement, 'control');
  const boxes = [...Element.prototype.getClientRects.call(target)];
  const isInTarget = boxes.some(({ left, right, top, bottom }) =>
    x >= left - 1 && x <= right + 1 && y >= top - 1 && y <= bottom + 1);
  const hit = Document.prototype.elementFromPoint.call(document, x, y);
  if (!isInTarget || !hit) return 'unknown';
  if (contains(target, hit)) return 'target';
  if (contains(hit, target)) return 'unknown';
  const labelOfHit = closest(hit, 'label');
  if (labelOfHit && controlOf(labelOfHit) === target) return 'target';
  const label = closest(target, 'label');
  if (label && (contains(label, hit) || controlOf(label) === hit)) return 'target';
  const acting = closest(target, 'a, button, summary, [role="button"], [role="link"]');
  if (acting && contains(acting, hit)) return 'target';
  const isTransparent = !Element.prototype.checkVisibility.call(hit, { opacityProperty: true });
  if (isTransparent && closest(hit, 'input, select, textarea')) return 'target';
  return 'covered';
"#
);

const ELEMENT_AT: &str =
    "function (x, y) { return Document.prototype.elementFromPoint.call(document, x, y); }";

const OWNER_OF_PSEUDO: &str =
    "function () { return this.element ?? this.parentElement ?? this.parentNode; }";

const HOLD: &str = function!(
    r#"
  const attributesOf = getter(Element, 'attributes');
  const { held, animations, closed } = (globalThis[Symbol.for('kept')] ??= {
    held: [], animations: [], closed: [],
  });
  const start = this.document ?? this;
  if (start !== document) closed.push(start);
  const roots = [start];
  let size = 0;
  for (const root of roots) {
    for (const element of allIn(root, '*')) {
      size += 500;
      for (const { value } of attributesOf(element)) size += value.length;
      if (shadowRootOf(element)) roots.push(shadowRootOf(element));
      if (element instanceof SVGSVGElement && !element.animationsPaused()) {
        element.pauseAnimations();
        held.push(() => element.unpauseAnimations());
      }
    }
    for (const animation of methodsOf(root).getAnimations.call(root)) {
      const rate = animation.playbackRate;
      const isMoving = animation.playState === 'running' && rate !== 0;
      if (isMoving && animation.timeline instanceof DocumentTimeline) {
        animation.playbackRate = 0;
        animations.push(animation);
        held.push(() => { animation.playbackRate = rate; });
      }
    }
  }
  return size;
"#
);

const SHOW_HELD_PLACES: &str = r#"function () {
  const { animations } = globalThis[Symbol.for('kept')];
  for (const animation of animations) animation.currentTime += 0.001;
  return animations.length > 0;
}"#;

const LET_GO: &str = r#"function () {
  const { held } = globalThis[Symbol.for('kept')] ?? { held: [] };
  delete globalThis[Symbol.for('kept')];
  for (const go of held) go();
}"#;

const SCROLLED_ELEMENTS: &str = function!(
    r#"
  const leftOf = getter(Element, 'scrollLeft');
  const topOf = getter(Element, 'scrollTop');
  const roots = [document, ...(globalThis[Symbol.for('kept')]?.closed ?? [])];
  const scrolled = [];
  for (const root of roots) {
    for (const element of allIn(root, '*')) {
      if (shadowRootOf(element)) roots.push(shadowRootOf(element));
      const [left, top] = [leftOf(element), topOf(element)];
      if (left || top) scrolled.push(left, top);
    }
  }
  return scrolled.join();
"#
);

pub(super) const SELECTED_TEXT: &str = "(() => {
  if (window !== top && !document.hasFocus()) return null;
  let within = document;
  let at = document.activeElement;
  for (;;) {
    const deeper = at?.shadowRoot?.activeElement;
    const framed = at?.contentDocument;
    if (deeper) at = deeper;
    else if (framed) [within, at] = [framed, framed.activeElement];
    else break;
  }
  if (/^i?frame$/i.test(at?.tagName ?? '')) return null;
  if (typeof at?.selectionStart === 'number' && at.selectionStart < at.selectionEnd) {
    return at.type === 'password' ? '' : at.value.slice(at.selectionStart, at.selectionEnd);
  }
  return String(within.getSelection() ?? '');
})()";

pub(super) const DROP_OBJECTS: &str = "noa-file-drop";
const WATCH_FILES: &str = "function () {
  const watch = { input: this, before: this.files, taken: false };
  watch.hear = (event) => {
    watch.taken = event.isTrusted && this.files.length > 0;
  };
  this.addEventListener('input', watch.hear, { capture: true, once: true });
  return watch;
}";
pub(super) const HAS_TAKEN_FILES: &str = "function (names) {
  this.input.removeEventListener('input', this.hear, { capture: true });
  const now = [...this.input.files].map((file) => file.name.normalize());
  const isFilled = this.input.files !== this.before && now.length === names.length;
  return this.taken || (isFilled && names.every((name, at) => name.normalize() === now[at]));
}";

pub(super) fn keeping_cause(error: Error, otherwise: ErrorCode, message: &str) -> Error {
    match error.code {
        ErrorCode::Timeout | ErrorCode::BrowserCrashed => error,
        _ => Error::new(
            otherwise,
            format!("{message}（{}）", short(&error.message, MAX_TEXT_CHARS)),
        ),
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(super) struct Scrolled {
    pub x: f64,
    pub y: f64,
}

impl Scrolled {
    pub(super) fn in_metrics(metrics: &Value) -> Self {
        let by = |side: &str| {
            metrics["cssVisualViewport"][side]
                .as_f64()
                .unwrap_or_default()
        };
        Self {
            x: by("pageX"),
            y: by("pageY"),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Screen {
    pub width: f64,
    pub height: f64,
}

impl Screen {
    pub(super) fn in_metrics(metrics: &Value) -> Self {
        let side = |name: &str| {
            metrics["cssVisualViewport"][name]
                .as_f64()
                .unwrap_or_default()
        };
        Self {
            width: side("clientWidth"),
            height: side("clientHeight"),
        }
    }

    pub(super) fn shows(self, (x, y): Point) -> bool {
        (0.0..self.width).contains(&x) && (0.0..self.height).contains(&y)
    }

    fn shown_part_of(self, whole: CssRect) -> Option<CssRect> {
        let along = |start: f64, length: f64, screen: f64| {
            let (from, to) = (start.max(0.0), (start + length).min(screen));
            (to > from || length == 0.0).then_some((from, to - from))
        };
        let (x, width) = along(whole.x, whole.width, self.width)?;
        let (y, height) = along(whole.y, whole.height, self.height)?;
        Some(CssRect {
            x,
            y,
            width,
            height,
        })
    }

    fn middle_of_the_largest(self, boxes: impl Iterator<Item = CssRect>) -> Option<Point> {
        let size = |part: &CssRect| part.width * part.height;
        boxes
            .filter_map(|whole| self.shown_part_of(whole))
            .max_by(|a, b| size(a).total_cmp(&size(b)))
            .map(|part| (part.x + part.width / 2.0, part.y + part.height / 2.0))
            .filter(|&middle| self.shows(middle))
    }
}

pub(super) type SessionsOfFrames = HashMap<String, String>;

pub(super) struct Command {
    pub session: Option<String>,
    pub method: &'static str,
    pub params: Value,
}

pub(super) enum Turn<T> {
    Asks(Command),
    Ends(Result<T>),
}

pub(super) struct Inquiry<T> {
    look: Look,
    course: Pin<Box<dyn Future<Output = Result<T>> + Send>>,
}

impl<T> Inquiry<T> {
    fn new<F>(course: impl FnOnce(Look) -> F) -> Self
    where
        F: Future<Output = Result<T>> + Send + 'static,
    {
        let look = Look::default();
        Self {
            course: Box::pin(course(look.clone())),
            look,
        }
    }

    pub(super) fn go_on(&mut self, answer: Option<Result<Value>>) -> Turn<T> {
        self.look.exchange().answer = answer;
        let mut context = Context::from_waker(Waker::noop());
        match self.course.as_mut().poll(&mut context) {
            Poll::Ready(result) => Turn::Ends(result),
            Poll::Pending => {
                let command = self.look.exchange().command.take();
                Turn::Asks(command.expect("a look waits only for the answer to a command"))
            }
        }
    }

    fn end_at_once(mut self, cdp: &mut dyn Cdp, session: &str) -> Result<T> {
        let until = Instant::now() + TIME_FOR_ONE_LOOK;
        let mut answer = None;
        loop {
            let Command {
                session: inner,
                method,
                params,
            } = match self.go_on(answer) {
                Turn::Asks(command) => command,
                Turn::Ends(result) => return result,
            };
            let left = until.saturating_duration_since(Instant::now());
            answer = Some(if left.is_zero() {
                Err(too_slow())
            } else {
                cdp.call(
                    Some(inner.as_deref().unwrap_or(session)),
                    method,
                    params,
                    left,
                )
                .map_err(|error| match error.code {
                    ErrorCode::Timeout => too_slow(),
                    _ => error,
                })
            });
        }
    }
}

#[derive(Default)]
struct Exchange {
    command: Option<Command>,
    answer: Option<Result<Value>>,
}

#[derive(Clone, Default)]
struct Look {
    exchange: Arc<Mutex<Exchange>>,
    session: Option<String>,
}

struct Found {
    node: i64,
    frame: Option<String>,
    shown_frame: Option<String>,
}

pub(super) type Point = (f64, f64);

type Projection = [[f64; 3]; 3];

fn project(by: &Projection, (x, y): Point) -> [f64; 3] {
    by.map(|[of_x, of_y, constant]| of_x * x + of_y * y + constant)
}

fn onto(corners: [Point; 4]) -> Projection {
    let [origin, right, far, down] = corners;
    let from_far = |corner: Point| (corner.0 - far.0, corner.1 - far.1);
    let (to_right, to_down) = (from_far(right), from_far(down));
    let bend = (
        origin.0 - right.0 + far.0 - down.0,
        origin.1 - right.1 + far.1 - down.1,
    );
    let area = to_right.0 * to_down.1 - to_down.0 * to_right.1;
    let along_x = (bend.0 * to_down.1 - to_down.0 * bend.1) / area;
    let along_y = (to_right.0 * bend.1 - bend.0 * to_right.1) / area;
    let row = |origin: f64, right: f64, down: f64| {
        [
            right - origin + along_x * right,
            down - origin + along_y * down,
            origin,
        ]
    };
    [
        row(origin.0, right.0, down.0),
        row(origin.1, right.1, down.1),
        [along_x, along_y, 1.0],
    ]
}

fn reversed([a, b, c]: Projection) -> Projection {
    let cross = |[x1, y1, z1]: [f64; 3], [x2, y2, z2]: [f64; 3]| {
        [y1 * z2 - z1 * y2, z1 * x2 - x1 * z2, x1 * y2 - y1 * x2]
    };
    let columns = [cross(b, c), cross(c, a), cross(a, b)];
    let size: f64 = std::iter::zip(a, columns[0]).map(|(a, b)| a * b).sum();
    std::array::from_fn(|row| columns.map(|column| column[row] / size))
}

#[derive(Clone, Copy)]
struct Placement {
    width: f64,
    height: f64,
    outwards: Projection,
    inwards: Projection,
}

impl Placement {
    fn of_frame(content: [Point; 4], described: &Value, zoom: f64) -> Option<Self> {
        let length = |name: &str| described[name].as_f64().filter(|&length| length > 0.0);
        let scale = zoom / length("zoom")?;
        let outwards = onto(content);
        Some(Self {
            width: length("contentWidth")? / scale,
            height: length("contentHeight")? / scale,
            outwards,
            inwards: reversed(outwards),
        })
    }

    fn outwards(&self, (x, y): Point) -> Point {
        let [x, y, depth] = project(&self.outwards, (x / self.width, y / self.height));
        let depth = depth.max(NEAREST_DEPTH);
        (x / depth, y / depth)
    }

    fn inwards(&self, point: Point) -> Option<Point> {
        let [x, y, depth] = project(&self.inwards, point);
        let (x, y) = (x / depth, y / depth);
        let is_within = |along: f64| (0.0..=1.0).contains(&along);
        (is_within(x) && is_within(y)).then_some((x * self.width, y * self.height))
    }
}

struct Spot {
    look: Look,
    found: Found,
    described: Value,
    selector: String,
    placements: Vec<Placement>,
    zoom: f64,
}

enum On<'a> {
    Object(&'a Value),
    World(&'a Value),
}

struct HeldFrame {
    look: Look,
    frame: String,
    world: Value,
}

struct World {
    session: Option<String>,
    id: Value,
}

#[derive(Clone, Default)]
pub(super) struct Held(Arc<Mutex<Vec<World>>>);

impl Held {
    fn worlds(&self) -> MutexGuard<'_, Vec<World>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub(super) fn let_go(&self, session: Option<&str>) -> Vec<Command> {
        self.worlds()
            .extract_if(.., |world| world.session.as_deref() == session)
            .map(|World { session, id }| Command {
                session,
                method: "Runtime.callFunctionOn",
                params: json!({"executionContextId": id, "functionDeclaration": LET_GO, "silent": true}),
            })
            .collect()
    }
}

pub(super) struct Taken {
    pub metrics: Value,
    pub picture: Value,
    pub held_sessions: Vec<String>,
}

impl Look {
    async fn scroll(&self) -> Result<Scrolled> {
        let metrics = self.call("Page.getLayoutMetrics", json!({})).await?;
        Ok(Scrolled::in_metrics(&metrics))
    }

    fn exchange(&self) -> MutexGuard<'_, Exchange> {
        self.exchange.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn within(&self, session: &str) -> Self {
        Self {
            exchange: self.exchange.clone(),
            session: Some(session.to_owned()),
        }
    }

    async fn call(&self, method: &'static str, params: Value) -> Result<Value> {
        self.exchange().command = Some(Command {
            session: self.session.clone(),
            method,
            params,
        });
        poll_fn(|_| match self.exchange().answer.take() {
            Some(answer) => Poll::Ready(answer),
            None => Poll::Pending,
        })
        .await
    }

    async fn find(&self, target: &Target, scrolled: Option<Scrolled>) -> Result<Found> {
        let document = self.call("DOM.getDocument", json!({"depth": 0})).await?;
        match target {
            Target::Selector(selector) | Target::Spot { selector, .. } => {
                let root = &document["root"]["nodeId"];
                let found = self
                    .call(
                        "DOM.querySelector",
                        json!({"nodeId": root, "selector": selector}),
                    )
                    .await
                    .map_err(|error| {
                        keeping_cause(error, ErrorCode::InvalidRequest, "セレクタを解釈できません")
                    })?;
                let node = found["nodeId"]
                    .as_i64()
                    .filter(|&node| node != 0)
                    .ok_or_else(|| {
                        Error::new(
                            ErrorCode::NotFound,
                            format!(
                                "セレクタに一致する要素がありません: {}",
                                short(selector, MAX_TEXT_CHARS)
                            ),
                        )
                    })?;
                Ok(Found {
                    node,
                    frame: None,
                    shown_frame: None,
                })
            }
            Target::Point { x, y } => self.find_at((*x, *y), scrolled).await,
        }
    }

    async fn find_at(&self, (x, y): Point, scrolled: Option<Scrolled>) -> Result<Found> {
        let nothing_there = "この位置に要素はありません";
        let scrolled = match scrolled {
            Some(known) => known,
            None => Scrolled::in_metrics(&self.call("Page.getLayoutMetrics", json!({})).await?),
        };
        let hit = self
            .call(
                "DOM.getNodeForLocation",
                json!({
                    "x": (x + scrolled.x).round() as i64,
                    "y": (y + scrolled.y).round() as i64,
                }),
            )
            .await
            .map_err(|error| keeping_cause(error, ErrorCode::NotFound, nothing_there))?;
        let backend = hit["backendNodeId"]
            .as_i64()
            .ok_or_else(|| Error::new(ErrorCode::NotFound, nothing_there))?;
        let frame = hit["frameId"].as_str().map(str::to_owned);
        let node = match hit["nodeId"].as_i64().filter(|&node| node != 0) {
            Some(node) => node,
            None => self
                .call(
                    "DOM.pushNodesByBackendIdsToFrontend",
                    json!({"backendNodeIds": [backend]}),
                )
                .await?["nodeIds"][0]
                .as_i64()
                .ok_or_else(|| Error::new(ErrorCode::NotFound, nothing_there))?,
        };
        let described = self
            .call("DOM.describeNode", json!({"nodeId": node}))
            .await?;
        let node = if described["node"]["pseudoType"].is_string() {
            self.owner_of_pseudo(node).await?
        } else {
            node
        };
        Ok(Found {
            node,
            frame,
            shown_frame: described["node"]["frameId"].as_str().map(str::to_owned),
        })
    }

    async fn owner_of_pseudo(&self, node: i64) -> Result<i64> {
        let pseudo = self
            .call(
                "DOM.resolveNode",
                json!({"nodeId": node, "objectGroup": WORLD}),
            )
            .await?;
        let owner = self
            .call(
                "Runtime.callFunctionOn",
                json!({
                    "objectId": pseudo["object"]["objectId"],
                    "functionDeclaration": OWNER_OF_PSEUDO,
                    "objectGroup": WORLD,
                }),
            )
            .await?;
        self.call(
            "DOM.requestNode",
            json!({"objectId": owner["result"]["objectId"]}),
        )
        .await?["nodeId"]
            .as_i64()
            .filter(|&node| node != 0)
            .ok_or_else(|| Error::new(ErrorCode::NotFound, "擬似要素の親を特定できません"))
    }

    async fn quad(&self, node: i64, part: &str) -> Result<Option<[Point; 4]>> {
        match self.call("DOM.getBoxModel", json!({"nodeId": node})).await {
            Ok(result) => Ok(corners(&result["model"][part])),
            Err(error) if matches!(error.code, ErrorCode::Timeout | ErrorCode::BrowserCrashed) => {
                Err(error)
            }
            Err(_) => Ok(None),
        }
    }

    async fn screen(&self) -> Result<Screen> {
        let metrics = self.call("Page.getLayoutMetrics", json!({})).await?;
        Ok(Screen::in_metrics(&metrics))
    }

    async fn place_to_click(&self, node: i64, spot: Option<Point>) -> Result<Option<Point>> {
        let answer = match self
            .call("DOM.getContentQuads", json!({"nodeId": node}))
            .await
        {
            Err(error) if !is_an_end(&error) => return Ok(None),
            answer => answer?,
        };
        let quads = answer["quads"].as_array().map_or(&[][..], Vec::as_slice);
        let boxes = quads.iter().filter_map(corners).map(bounds);
        let screen = self.screen().await?;
        let Some((x, y)) = spot else {
            return Ok(screen.middle_of_the_largest(boxes));
        };
        let whole = boxes.reduce(around);
        let point = whole.map(|all| (all.x + all.width * x, all.y + all.height * y));
        Ok(point.filter(|&point| screen.shows(point)))
    }

    async fn aim_at(&self, node: i64, spot: Option<Point>, frame: &str) -> Result<Aim> {
        let Some(point) = self.place_to_click(node, spot).await? else {
            return Ok(Aim::NotShown);
        };
        let aimed = self.what_is_hit(node, frame, point).await;
        self.forget_objects().await;
        match aimed {
            Ok(Some(cover)) => Ok(Aim::Covered(cover)),
            Ok(None) => Ok(Aim::At(point, Hit::Target)),
            Err(error) if is_an_end(&error) => Err(error),
            Err(_) => Ok(Aim::At(point, Hit::Unknown)),
        }
    }

    async fn what_is_hit(&self, node: i64, frame: &str, (x, y): Point) -> Result<Option<Cover>> {
        let world = self.world_in(&json!(frame)).await?;
        let target = self.object_in(&world, json!({"nodeId": node})).await?;
        let at = json!([{"value": x}, {"value": y}]);
        let hit = self.run_with(WHAT_IS_HIT, On::Object(&target), at.clone());
        match hit.await?.as_str() {
            Some("target") => return Ok(None),
            Some("covered") => {}
            _ => return Err(unknown_hit()),
        }
        let cover = json!({
            "executionContextId": world,
            "functionDeclaration": ELEMENT_AT,
            "arguments": at,
            "objectGroup": WORLD,
        });
        let cover = self.call("Runtime.callFunctionOn", cover).await?["result"]["objectId"].take();
        if cover.is_null() {
            return Err(unknown_hit());
        }
        let described = self.run(DESCRIBE, On::Object(&cover)).await?;
        Ok(Some(Cover {
            selector: short(text_of(&described, "selector"), MAX_TEXT_CHARS),
            tag: short(text_of(&described, "tag"), MAX_TAG_CHARS),
            text: short(text_of(&described, "text"), MAX_COVER_CHARS),
        }))
    }

    async fn describe(&self, found: &Found) -> Result<Value> {
        let frame = self.frame_of(found).await?;
        let world = self.world_in(&frame).await?;
        let element = self
            .object_in(&world, json!({"nodeId": found.node}))
            .await?;
        let described = self.run(DESCRIBE, On::Object(&element)).await;
        self.forget_objects().await;
        described
            .map_err(|error| keeping_cause(error, ErrorCode::Unavailable, "要素を特定できません"))
    }

    async fn run(&self, function: &str, on: On<'_>) -> Result<Value> {
        self.run_with(function, on, json!([])).await
    }

    async fn run_with(&self, function: &str, on: On<'_>, arguments: Value) -> Result<Value> {
        let mut params = json!({
            "functionDeclaration": function,
            "arguments": arguments,
            "returnByValue": true,
            "silent": true,
        });
        match on {
            On::Object(id) => params["objectId"] = id.clone(),
            On::World(id) => params["executionContextId"] = id.clone(),
        }
        let answer = self.call("Runtime.callFunctionOn", params).await?;
        let thrown = &answer["exceptionDetails"];
        if thrown.is_object() {
            return Err(Error::new(ErrorCode::Unavailable, shown_exception(thrown)));
        }
        Ok(answer["result"]["value"].clone())
    }

    async fn forget_objects(&self) {
        let _ = self
            .call("Runtime.releaseObjectGroup", json!({"objectGroup": WORLD}))
            .await;
    }

    async fn world_in(&self, frame: &Value) -> Result<Value> {
        let world = self
            .call(
                "Page.createIsolatedWorld",
                json!({"frameId": frame, "worldName": WORLD}),
            )
            .await?;
        Ok(world["executionContextId"].clone())
    }

    async fn object_in(&self, world: &Value, mut node: Value) -> Result<Value> {
        node["executionContextId"] = world.clone();
        node["objectGroup"] = json!(WORLD);
        Ok(self.call("DOM.resolveNode", node).await?["object"]["objectId"].clone())
    }

    async fn frame_of(&self, found: &Found) -> Result<Value> {
        match &found.frame {
            Some(frame) => Ok(json!(frame)),
            None => {
                let tree = self.call("Page.getFrameTree", json!({})).await?;
                Ok(tree["frameTree"]["frame"]["id"].clone())
            }
        }
    }

    async fn watch_files_of(&self, input: &OpenInput) -> Result<Value> {
        let world = self.world_in(&json!(input.frame)).await?;
        let input = json!({
            "backendNodeId": input.node,
            "executionContextId": world,
            "objectGroup": DROP_OBJECTS,
        });
        let input = self.call("DOM.resolveNode", input).await?["object"]["objectId"].clone();
        let watch = json!({
            "objectId": input,
            "functionDeclaration": WATCH_FILES,
            "objectGroup": DROP_OBJECTS,
        });
        Ok(self.call("Runtime.callFunctionOn", watch).await?["result"]["objectId"].clone())
    }

    async fn hold_frame(&self, frame: &str, held: &Held) -> Result<(HeldFrame, u64)> {
        let world = self.world_in(&json!(frame)).await?;
        held.worlds().push(World {
            session: self.session.clone(),
            id: world.clone(),
        });
        let size = self.run(HOLD, On::World(&world)).await?;
        let frame = HeldFrame {
            look: self.clone(),
            frame: frame.to_owned(),
            world,
        };
        Ok((frame, size.as_u64().unwrap_or_default()))
    }

    async fn frames(&self) -> Result<Vec<String>> {
        let tree = self.call("Page.getFrameTree", json!({})).await?;
        let mut names = Vec::new();
        add_frames(&tree["frameTree"], &mut names);
        Ok(names)
    }

    async fn hold_frames(&self, held: &Held) -> Result<Vec<HeldFrame>> {
        let mut frames = Vec::new();
        let mut size = 0;
        for name in self.frames().await? {
            match self.hold_frame(&name, held).await {
                Ok((frame, its_size)) => {
                    frames.push(frame);
                    size += its_size;
                }
                Err(error) if self.frames().await?.contains(&name) => return Err(error),
                Err(_) => {}
            }
        }
        if size <= MAX_LISTED_CHARS {
            self.hold_closed_roots(&frames).await?;
        }
        Ok(frames)
    }

    async fn hold_closed_roots(&self, frames: &[HeldFrame]) -> Result<()> {
        let listed = self
            .call(
                "DOM.getFlattenedDocument",
                json!({"depth": -1, "pierce": true}),
            )
            .await
            .unwrap_or_default();
        let _ = self.call("DOM.getDocument", json!({"depth": 0})).await;
        for (frame, root) in closed_roots(&listed) {
            if let Some(HeldFrame { world, .. }) = frames.iter().find(|held| held.frame == frame)
                && let Ok(root) = self.object_in(world, json!({"backendNodeId": root})).await
            {
                self.run(HOLD, On::Object(&root)).await?;
            }
        }
        self.forget_objects().await;
        Ok(())
    }

    async fn styles(&self, node: i64) -> Result<Vec<(String, String)>> {
        let answer = self
            .call("CSS.getComputedStyleForNode", json!({"nodeId": node}))
            .await?;
        let computed = answer["computedStyle"].as_array();
        Ok(STYLE_PROPERTIES
            .iter()
            .filter_map(|&name| {
                let property = computed?.iter().find(|property| property["name"] == name)?;
                Some((
                    name.to_owned(),
                    short(text_of(property, "value"), MAX_STYLE_CHARS),
                ))
            })
            .collect())
    }
}

impl Spot {
    async fn on_page(look: Look, target: &Target, scrolled: Option<Scrolled>) -> Result<Self> {
        let found = look.find(target, scrolled).await?;
        let described = look.describe(&found).await?;
        Ok(Self {
            selector: text_of(&described, "selector").to_owned(),
            look,
            found,
            described,
            placements: Vec::new(),
            zoom: 1.0,
        })
    }

    async fn deeper(
        &self,
        point: Point,
        sessions: &SessionsOfFrames,
    ) -> Result<Option<(Self, Point)>> {
        let Some(session) = self
            .found
            .shown_frame
            .as_ref()
            .and_then(|frame| sessions.get(frame))
        else {
            return Ok(None);
        };
        match self.enter(self.look.within(session), point).await {
            Err(error) if !matches!(error.code, ErrorCode::Timeout | ErrorCode::BrowserCrashed) => {
                Ok(None)
            }
            entered => entered,
        }
    }

    async fn shows_its_frame_at(&self, point: Point) -> Result<bool> {
        let content = self.look.quad(self.found.node, "content").await?;
        let placement = content
            .and_then(|content| Placement::of_frame(content, &self.described, 1.0))
            .ok_or_else(unknown_place_of_a_frame)?;
        Ok(placement.inwards(point).is_some())
    }

    async fn enter(&self, look: Look, point: Point) -> Result<Option<(Self, Point)>> {
        let metrics = look.call("Page.getLayoutMetrics", json!({})).await?;
        let zoom = metrics["cssVisualViewport"]["zoom"].as_f64().unwrap_or(1.0);
        let content = self.look.quad(self.found.node, "content").await?;
        let placement = content
            .and_then(|content| Placement::of_frame(content, &self.described, zoom / self.zoom))
            .ok_or_else(unknown_place_of_a_frame)?;
        let Some((x, y)) = placement.inwards(point) else {
            return Ok(None);
        };
        let target = Target::Point { x, y };
        let found = look
            .find(&target, Some(Scrolled::in_metrics(&metrics)))
            .await?;
        let described = look.describe(&found).await?;
        let mut placements = self.placements.clone();
        placements.push(placement);
        let inner = Self {
            selector: format!("{} >>> {}", self.selector, text_of(&described, "selector")),
            look,
            found,
            described,
            placements,
            zoom,
        };
        Ok(Some((inner, (x, y))))
    }

    async fn rect(&self) -> Result<Option<CssRect>> {
        let outwards = |corner: Point| {
            let placements = self.placements.iter().rev();
            placements.fold(corner, |corner, placement| placement.outwards(corner))
        };
        let quad = self.look.quad(self.found.node, "border").await?;
        Ok(quad.map(|quad| bounds(quad.map(outwards))))
    }
}

async fn show_held_places(frames: &[HeldFrame]) -> Result<bool> {
    let mut is_any_held = false;
    for HeldFrame { look, world, .. } in frames {
        is_any_held |= look.run(SHOW_HELD_PLACES, On::World(world)).await? == true;
    }
    Ok(is_any_held)
}

async fn scrolled_elements(frames: &[HeldFrame]) -> Result<Vec<Value>> {
    let mut scrolled = Vec::new();
    for HeldFrame { look, world, .. } in frames {
        scrolled.push(look.run(SCROLLED_ELEMENTS, On::World(world)).await?);
    }
    Ok(scrolled)
}

fn is_an_end(error: &Error) -> bool {
    matches!(error.code, ErrorCode::Timeout | ErrorCode::BrowserCrashed)
}

fn unknown_hit() -> Error {
    Error::new(
        ErrorCode::Unavailable,
        "クリックする位置にある要素を特定できません",
    )
}

fn unknown_place_of_a_frame() -> Error {
    Error::new(ErrorCode::Unavailable, "フレームの位置を特定できません")
}

pub(super) fn too_slow() -> Error {
    Error::new(
        ErrorCode::Timeout,
        "ページが時間内に応答しませんでした。もう一度試してください",
    )
}

fn add_frames(tree: &Value, frames: &mut Vec<String>) {
    frames.push(text_of(&tree["frame"], "id").to_owned());
    for child in tree["childFrames"].as_array().into_iter().flatten() {
        add_frames(child, frames);
    }
}

fn shadow_roots(host: &Value) -> impl Iterator<Item = &Value> {
    host["shadowRoots"].as_array().into_iter().flatten()
}

fn closed_roots(listed: &Value) -> Vec<(&str, i64)> {
    let nodes = listed["nodes"].as_array().map_or(&[][..], Vec::as_slice);
    let mut by_id: HashMap<Option<i64>, &Value> = HashMap::new();
    for node in nodes {
        by_id.insert(node["nodeId"].as_i64(), node);
        by_id.extend(shadow_roots(node).map(|root| (root["nodeId"].as_i64(), node)));
    }
    let mut roots = Vec::new();
    for host in nodes {
        for root in shadow_roots(host) {
            let is_out_of_reach = match text_of(root, "shadowRootType") {
                "closed" => true,
                "user-agent" => host["nodeName"] == "MARQUEE",
                _ => false,
            };
            if is_out_of_reach
                && let Some(frame) = frame_around(host, &by_id)
                && let Some(root) = root["backendNodeId"].as_i64()
            {
                roots.push((frame, root));
            }
        }
    }
    roots
}

fn frame_around<'a>(
    mut node: &'a Value,
    by_id: &HashMap<Option<i64>, &'a Value>,
) -> Option<&'a str> {
    while node["frameId"].is_null() {
        node = by_id.get(&Some(node["parentId"].as_i64()?))?;
    }
    node["frameId"].as_str()
}

fn corners(quad: &Value) -> Option<[Point; 4]> {
    let numbers: Vec<f64> = quad.as_array()?.iter().filter_map(Value::as_f64).collect();
    let [x1, y1, x2, y2, x3, y3, x4, y4] = numbers[..] else {
        return None;
    };
    Some([(x1, y1), (x2, y2), (x3, y3), (x4, y4)])
}

fn bounds(corners: [Point; 4]) -> CssRect {
    let least = |values: [f64; 4]| values.into_iter().fold(f64::INFINITY, f64::min);
    let most = |values: [f64; 4]| values.into_iter().fold(f64::NEG_INFINITY, f64::max);
    let (xs, ys) = (corners.map(|(x, _)| x), corners.map(|(_, y)| y));
    CssRect {
        x: least(xs),
        y: least(ys),
        width: most(xs) - least(xs),
        height: most(ys) - least(ys),
    }
}

fn around(one: CssRect, other: CssRect) -> CssRect {
    let (x, y) = (one.x.min(other.x), one.y.min(other.y));
    CssRect {
        x,
        y,
        width: (one.x + one.width).max(other.x + other.width) - x,
        height: (one.y + one.height).max(other.y + other.height) - y,
    }
}

pub(super) fn node_of(target: Target) -> Inquiry<i64> {
    Inquiry::new(|look| async move { Ok(look.find(&target, None).await?.node) })
}

pub(super) enum Aim {
    At(Point, Hit),
    Covered(Cover),
    NotShown,
}

pub(super) fn aim_at(node: i64, spot: Option<Point>, frame: String) -> Inquiry<Aim> {
    Inquiry::new(move |look| async move { look.aim_at(node, spot, &frame).await })
}

pub(super) struct Looked {
    pub element: ElementInfo,
    pub place: Option<Place>,
    pub taken: Option<Picture>,
}

pub(super) struct Picture {
    pub metrics: Value,
    pub picture: Value,
}

pub(super) struct Place {
    pub rect: CssRect,
    pub scroll: (f64, f64),
    pub node: Option<i64>,
}

pub(super) fn border_in(model: &Value) -> Option<CssRect> {
    corners(&model["model"]["border"]).map(bounds)
}

pub(super) fn inquire_with_the_scroll(
    target: Target,
    sessions: SessionsOfFrames,
) -> Inquiry<Looked> {
    Inquiry::new(|look| async move {
        let mut before = look.scroll().await?;
        for _ in 0..LOOKS_AT_A_MOVING_PAGE {
            let (element, node) =
                describe_element(look.clone(), target.clone(), None, sessions.clone()).await?;
            let after = look.scroll().await?;
            if after == before {
                let described = look
                    .call("DOM.describeNode", json!({"nodeId": node}))
                    .await?;
                let place = Some(Place {
                    rect: element.rect,
                    scroll: (after.x, after.y),
                    node: described["node"]["backendNodeId"].as_i64(),
                });
                return Ok(Looked {
                    element,
                    place,
                    taken: None,
                });
            }
            before = after;
        }
        let (element, _) = describe_element(look, target, None, sessions).await?;
        Ok(Looked {
            element,
            place: None,
            taken: None,
        })
    })
}

pub(super) fn inquire(
    target: Target,
    scrolled: Option<Scrolled>,
    sessions: SessionsOfFrames,
) -> Inquiry<Looked> {
    Inquiry::new(|look| async move {
        let (element, _) = describe_element(look, target, scrolled, sessions).await?;
        Ok(Looked {
            element,
            place: None,
            taken: None,
        })
    })
}

pub(super) struct Landing {
    pub session: Option<String>,
    pub node: Value,
    pub frames: Vec<String>,
    pub watch: Option<Value>,
}

pub(super) struct OpenInput {
    pub session: Option<String>,
    pub frame: String,
    pub node: i64,
}

pub(super) struct Surroundings {
    pub sessions: SessionsOfFrames,
    pub open_input: Option<OpenInput>,
}

pub(super) fn landing_at((x, y): Point, around: Surroundings) -> Inquiry<Landing> {
    Inquiry::new(|look| async move {
        let mut spot = Spot::on_page(look, &Target::Point { x, y }, None).await?;
        let mut point = (x, y);
        let mut frames = Vec::new();
        loop {
            frames.extend(spot.found.frame.clone());
            let Some(shown) = spot.found.shown_frame.clone() else {
                break;
            };
            if spot.found.frame.as_ref() == Some(&shown) {
                break;
            }
            let session = around.sessions.get(&shown);
            frames.push(shown);
            let Some(session) = session else {
                if spot.shows_its_frame_at(point).await? {
                    return Err(Error::new(
                        ErrorCode::Unavailable,
                        "フレームの中をまだ調べられません",
                    ));
                }
                break;
            };
            let Some(deeper) = spot.enter(spot.look.within(session), point).await? else {
                break;
            };
            (spot, point) = deeper;
        }
        let Spot { look, found, .. } = spot;
        let node = json!({"nodeId": found.node});
        let node = look.call("DOM.describeNode", node).await?["node"].take();
        let watch = match around.open_input {
            Some(input) if input.session == look.session => {
                match look.watch_files_of(&input).await {
                    Err(error) if !is_an_end(&error) => None,
                    watch => Some(watch?),
                }
            }
            _ => None,
        };
        Ok(Landing {
            session: look.session,
            node,
            frames,
            watch,
        })
    })
}

pub(super) fn hold_and_take_a_picture(held: Held, children: Vec<String>) -> Inquiry<Taken> {
    Inquiry::new(|page| async move {
        let mut frames = page.hold_frames(&held).await?;
        let mut held_sessions = Vec::new();
        for session in children {
            if let Ok(inner) = page.within(&session).hold_frames(&held).await {
                frames.extend(inner);
                held_sessions.push(session);
            }
        }
        if show_held_places(&frames).await? {
            page.call("Page.captureScreenshot", json!({"format": "png"}))
                .await?;
            show_held_places(&frames).await?;
        }
        let mut scrolled = scrolled_elements(&frames).await?;
        loop {
            let metrics = page.call("Page.getLayoutMetrics", json!({})).await?;
            let picture = page
                .call("Page.captureScreenshot", json!({"format": "png"}))
                .await?;
            let before = std::mem::replace(&mut scrolled, scrolled_elements(&frames).await?);
            if scrolled == before {
                return Ok(Taken {
                    metrics,
                    picture,
                    held_sessions,
                });
            }
        }
    })
}

pub fn inspect(cdp: &mut dyn Cdp, session: &str, target: &Target) -> Result<ElementInfo> {
    inquire(target.clone(), None, SessionsOfFrames::new())
        .end_at_once(cdp, session)
        .map(|looked| looked.element)
}

async fn describe_element(
    look: Look,
    target: Target,
    scrolled: Option<Scrolled>,
    sessions: SessionsOfFrames,
) -> Result<(ElementInfo, i64)> {
    let described =
        describe_what_is_there(look.clone(), target.clone(), scrolled, sessions.clone()).await;
    match (described, &target) {
        (Err(error), Target::Selector(_) | Target::Spot { .. })
            if error.code == ErrorCode::Unavailable =>
        {
            look.find(&target, scrolled).await?;
            describe_what_is_there(look, target, scrolled, sessions).await
        }
        (described, _) => described,
    }
}

async fn describe_what_is_there(
    look: Look,
    target: Target,
    scrolled: Option<Scrolled>,
    sessions: SessionsOfFrames,
) -> Result<(ElementInfo, i64)> {
    let mut spot = Spot::on_page(look, &target, scrolled).await?;
    if let Target::Point { x, y } = target {
        let mut point = (x, y);
        while let Some(deeper) = spot.deeper(point, &sessions).await? {
            (spot, point) = deeper;
        }
    }
    let rect = spot.rect().await?.unwrap_or(CssRect {
        x: 0.0,
        y: 0.0,
        width: 0.0,
        height: 0.0,
    });
    let Spot {
        look,
        found,
        described,
        selector,
        ..
    } = spot;
    let styles = look.styles(found.node).await?;
    let html = look
        .call("DOM.getOuterHTML", json!({"nodeId": found.node}))
        .await?;
    let element = ElementInfo {
        selector: short(&selector, MAX_TEXT_CHARS),
        tag: short(text_of(&described, "tag"), MAX_TAG_CHARS),
        text: short(text_of(&described, "text"), MAX_TEXT_CHARS),
        html: short(&redact::html(text_of(&html, "outerHTML")), MAX_HTML_CHARS),
        rect,
        styles,
    };
    Ok((element, found.node))
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;
    use crate::testkit::FakeCdp;

    pub(in crate::session) fn show_a_button(cdp: &FakeCdp) {
        cdp.answer("DOM.getDocument", Ok(json!({"root": {"nodeId": 1}})));
        cdp.answer("DOM.querySelector", Ok(json!({"nodeId": 7})));
        cdp.answer(
            "DOM.getNodeForLocation",
            Ok(json!({"backendNodeId": 70, "nodeId": 7, "frameId": "inner"})),
        );
        cdp.answer(
            "DOM.describeNode",
            Ok(json!({"node": {"nodeName": "BUTTON"}})),
        );
        cdp.answer(
            "Page.getFrameTree",
            Ok(json!({"frameTree": {"frame": {"id": "main"}}})),
        );
        cdp.answer(
            "Page.createIsolatedWorld",
            Ok(json!({"executionContextId": 3})),
        );
        cdp.answer("DOM.resolveNode", Ok(json!({"object": {"objectId": "o1"}})));
        cdp.answer(
            "Runtime.callFunctionOn",
            Ok(json!({"result": {"value": {"selector": "#save", "tag": "button", "text": "保存"}}})),
        );
        cdp.answer(
            "DOM.getBoxModel",
            Ok(json!({"model": {"border": [10, 20, 110, 20, 110, 60, 10, 60]}})),
        );
        cdp.answer(
            "DOM.getContentQuads",
            Ok(json!({"quads": [[10, 20, 110, 20, 110, 60, 10, 60]]})),
        );
        cdp.answer(
            "Page.getLayoutMetrics",
            Ok(json!({"cssVisualViewport": {"clientWidth": 1280, "clientHeight": 800}})),
        );
        cdp.answer(
            "CSS.getComputedStyleForNode",
            Ok(json!({"computedStyle": [
                {"name": "zoom", "value": "1"},
                {"name": "color", "value": "rgb(0, 0, 0)"},
                {"name": "display", "value": "block"}
            ]})),
        );
        cdp.answer(
            "DOM.getOuterHTML",
            Ok(json!({"outerHTML": "<button id=\"save\">保存</button>"})),
        );
    }

    fn look_at(cdp: &FakeCdp, target: Target) -> Result<ElementInfo> {
        inspect(&mut cdp.clone(), "page", &target)
    }

    #[test]
    fn an_element_is_described_with_its_box_and_the_chosen_styles_in_order() {
        let cdp = FakeCdp::new();
        show_a_button(&cdp);
        let element = look_at(&cdp, Target::Selector("button".into())).unwrap();
        assert_eq!(element.selector, "#save");
        assert_eq!(
            (element.tag.as_str(), element.text.as_str()),
            ("button", "保存")
        );
        assert_eq!(element.html, "<button id=\"save\">保存</button>");
        assert_eq!(
            element.rect,
            CssRect {
                x: 10.0,
                y: 20.0,
                width: 100.0,
                height: 40.0
            }
        );
        assert_eq!(
            element.styles,
            [
                ("display".to_owned(), "block".to_owned()),
                ("color".to_owned(), "rgb(0, 0, 0)".to_owned())
            ]
        );
        assert_eq!(
            cdp.calls_of("Page.createIsolatedWorld")[0].params["frameId"],
            "main"
        );
        assert!(
            cdp.calls()
                .iter()
                .all(|c| c.session.as_deref() == Some("page"))
        );
    }

    #[test]
    fn a_click_goes_to_the_middle_of_the_largest_part_on_the_screen() {
        let whole = |x, y, width, height| CssRect {
            x,
            y,
            width,
            height,
        };
        let screen = Screen {
            width: 400.0,
            height: 800.0,
        };
        for (boxes, middle) in [
            (vec![whole(10.0, 20.0, 100.0, 40.0)], Some((60.0, 40.0))),
            (
                vec![whole(0.0, -100.0, 400.0, 4000.0)],
                Some((200.0, 400.0)),
            ),
            (vec![whole(300.0, 0.0, 3000.0, 20.0)], Some((350.0, 10.0))),
            (
                vec![whole(260.0, 0.0, 40.0, 16.0), whole(0.0, 40.0, 8.0, 16.0)],
                Some((280.0, 8.0)),
            ),
            (vec![whole(5.0, 6.0, 0.0, 0.0)], Some((5.0, 6.0))),
            (vec![whole(-50.0, 0.0, 50.0, 20.0)], None),
            (vec![whole(400.0, 0.0, 50.0, 20.0)], None),
            (vec![whole(-9.0, -9.0, 0.0, 0.0)], None),
            (vec![], None),
        ] {
            let found = screen.middle_of_the_largest(boxes.clone().into_iter());
            assert_eq!(found, middle, "{boxes:?}");
        }
    }

    #[test]
    fn a_point_of_the_viewport_is_rounded_and_moved_by_the_scroll_position() {
        let cdp = FakeCdp::new();
        show_a_button(&cdp);
        cdp.answer(
            "Page.getLayoutMetrics",
            Ok(json!({"cssVisualViewport": {"pageX": 5.0, "pageY": 1200.25}})),
        );
        look_at(&cdp, Target::Point { x: 10.4, y: 20.5 }).unwrap();
        assert_eq!(
            cdp.calls_of("DOM.getNodeForLocation")[0].params,
            json!({"x": 15, "y": 1221})
        );
        assert_eq!(
            cdp.calls_of("Page.createIsolatedWorld")[0].params["frameId"],
            "inner"
        );
    }

    pub(in crate::session) fn show_a_frame_of_another_process(cdp: &FakeCdp) {
        show_a_button(cdp);
        cdp.answer_with("DOM.describeNode", |call| {
            let shown = match call.session.as_deref() {
                Some("page") => json!({"nodeName": "IFRAME", "frameId": "frame-1"}),
                Some("outer") => json!({"nodeName": "IFRAME", "frameId": "frame-2"}),
                _ => json!({"nodeName": "BUTTON"}),
            };
            Ok(json!({"node": shown}))
        });
        cdp.answer_with("Runtime.callFunctionOn", |call| {
            let described = match call.session.as_deref() {
                Some("page") => json!({"selector": "#f", "tag": "iframe",
                    "contentWidth": 200, "contentHeight": 100, "zoom": 1.5}),
                Some("outer") => json!({"selector": "#g", "tag": "iframe",
                    "contentWidth": 50, "contentHeight": 50, "zoom": 1}),
                _ => json!({"selector": "#save", "tag": "button"}),
            };
            Ok(json!({"result": {"value": described}}))
        });
        cdp.answer_with("DOM.getBoxModel", |call| {
            Ok(match call.session.as_deref() {
                Some("page") => json!({"model": {"border": [10, 20, 330, 20, 330, 190, 10, 190],
                    "content": [20, 30, 320, 30, 320, 180, 20, 180]}}),
                Some("outer") => json!({"model": {"border": [38, 38, 92, 38, 92, 92, 38, 92],
                    "content": [90, 40, 40, 40, 40, 90, 90, 90]}}),
                _ => json!({"model": {"border": [10, 5, 30, 5, 30, 15, 10, 15]}}),
            })
        });
        cdp.answer_with("Page.getLayoutMetrics", |call| {
            Ok(match call.session.as_deref() {
                Some("page") => json!({"cssVisualViewport": {"pageY": 100, "zoom": 1}}),
                _ => json!({"cssVisualViewport": {"pageY": 500, "zoom": 1.5}}),
            })
        });
    }

    fn pick(cdp: &FakeCdp, x: f64, y: f64, sessions: &[(&str, &str)]) -> Result<ElementInfo> {
        let sessions = sessions.iter();
        let sessions = sessions.map(|&(frame, session)| (frame.to_owned(), session.to_owned()));
        inquire(Target::Point { x, y }, None, sessions.collect())
            .end_at_once(&mut cdp.clone(), "page")
            .map(|looked| looked.element)
    }

    fn hits(cdp: &FakeCdp) -> Vec<(String, Value)> {
        let hits = cdp.calls_of("DOM.getNodeForLocation").into_iter();
        hits.map(|call| (call.session.unwrap(), call.params))
            .collect()
    }

    #[test]
    fn an_element_in_a_frame_of_another_process_is_found_there_and_placed_on_the_page() {
        let cdp = FakeCdp::new();
        show_a_frame_of_another_process(&cdp);
        let element = pick(&cdp, 50.0, 45.0, &[("frame-1", "inner")]).unwrap();
        assert_eq!(
            hits(&cdp),
            [
                ("page".to_owned(), json!({"x": 50, "y": 145})),
                ("inner".to_owned(), json!({"x": 20, "y": 510}))
            ]
        );
        assert_eq!(element.selector, "#f >>> #save");
        assert_eq!(element.tag, "button");
        let rect = CssRect {
            x: 35.0,
            y: 37.5,
            width: 30.0,
            height: 15.0,
        };
        assert_eq!(element.rect, rect);
        for method in ["DOM.getOuterHTML", "CSS.getComputedStyleForNode"] {
            assert_eq!(cdp.calls_of(method)[0].session.as_deref(), Some("inner"));
        }
    }

    #[test]
    fn an_element_in_a_mirrored_frame_within_a_frame_is_placed_through_both() {
        let cdp = FakeCdp::new();
        show_a_frame_of_another_process(&cdp);
        let sessions = [("frame-1", "outer"), ("frame-2", "inner")];
        let element = pick(&cdp, 125.0, 105.0, &sessions).unwrap();
        let last = hits(&cdp).pop().unwrap();
        assert_eq!(last, ("inner".to_owned(), json!({"x": 20, "y": 510})));
        assert_eq!(element.selector, "#f >>> #g >>> #save");
        let rect = CssRect {
            x: 110.0,
            y: 97.5,
            width: 30.0,
            height: 15.0,
        };
        assert_eq!(element.rect, rect);
    }

    fn show_a_frame_in_perspective(cdp: &FakeCdp) {
        show_a_frame_of_another_process(cdp);
        cdp.answer_with("DOM.getBoxModel", |call| {
            let quad = match call.session.as_deref() {
                Some("page") => json!([0, 0, 160, 40, 160, 160, 0, 200]),
                _ => json!([100, 50, 200, 50, 200, 100, 100, 100]),
            };
            Ok(json!({"model": {"border": quad, "content": quad}}))
        });
        cdp.answer("Page.getLayoutMetrics", Ok(json!({})));
        cdp.answer_with("Runtime.callFunctionOn", |call| {
            Ok(match call.session.as_deref() {
                Some("page") => json!({"result": {"value": {"selector": "#f", "tag": "iframe",
                    "contentWidth": 200, "contentHeight": 100, "zoom": 1}}}),
                _ => json!({"result": {"value": {"selector": "#save", "tag": "button"}}}),
            })
        });
    }

    #[test]
    fn a_frame_in_perspective_is_entered_and_left_through_all_four_corners() {
        let cdp = FakeCdp::new();
        show_a_frame_in_perspective(&cdp);
        let inner = [("frame-1", "inner")];
        let element = pick(&cdp, 100.0, 100.0, &inner).unwrap();
        let last = hits(&cdp).pop().unwrap();
        assert_eq!(last, ("inner".to_owned(), json!({"x": 100, "y": 50})));
        assert_eq!(element.selector, "#f >>> #save");
        let CssRect {
            x,
            y,
            width,
            height,
        } = element.rect;
        let near = |a: f64, b: f64| (a - b).abs() < 1e-9;
        assert!(near(x, 100.0) && near(y, 100.0), "{:?}", element.rect);
        assert!(
            near(width, 60.0) && near(height, 75.0),
            "{:?}",
            element.rect
        );
        for outside in [(161.0, 100.0), (80.0, 10.0), (-1.0, 100.0), (900.0, 100.0)] {
            let whole = pick(&cdp, outside.0, outside.1, &inner).unwrap();
            assert_eq!(whole.selector, "#f", "{outside:?}");
        }
    }

    #[test]
    fn a_box_that_reaches_behind_the_viewer_stays_finite() {
        let placement = Placement::of_frame(
            [(0.0, 0.0), (160.0, 40.0), (160.0, 160.0), (0.0, 200.0)],
            &json!({"contentWidth": 200, "contentHeight": 100, "zoom": 1}),
            1.0,
        )
        .unwrap();
        for x in [-400.0, -300.0, 1e6] {
            let (x, y) = placement.outwards((x, 50.0));
            assert!(x.is_finite() && y.is_finite());
        }
        let flat = [(0.0, 0.0), (10.0, 0.0), (10.0, 0.0), (0.0, 0.0)];
        let described = json!({"contentWidth": 200, "contentHeight": 100, "zoom": 1});
        let edge_on = Placement::of_frame(flat, &described, 1.0).unwrap();
        assert_eq!(edge_on.inwards((5.0, 0.0)), None);
    }

    #[test]
    fn a_frame_stands_for_itself_where_nothing_inside_it_can_be_picked() {
        let inner = [("frame-1", "inner")];
        let cdp = FakeCdp::new();
        show_a_frame_of_another_process(&cdp);
        for (x, y, sessions) in [
            (12.0, 45.0, &inner[..]),
            (50.0, 25.0, &inner[..]),
            (50.0, 45.0, &[]),
        ] {
            assert_eq!(pick(&cdp, x, y, sessions).unwrap().selector, "#f");
        }
        assert!(hits(&cdp).iter().all(|(session, _)| session == "page"));

        cdp.answer_with("DOM.getNodeForLocation", |call| {
            if call.session.as_deref() == Some("page") {
                return Ok(json!({"backendNodeId": 70, "nodeId": 7, "frameId": "main"}));
            }
            Err(Error::new(ErrorCode::Unavailable, "No node found"))
        });
        let element = pick(&cdp, 50.0, 45.0, &inner).unwrap();
        assert_eq!(element.selector, "#f");
        assert_eq!((element.rect.x, element.rect.width), (10.0, 320.0));

        cdp.answer_with("Page.getLayoutMetrics", |call| {
            if call.session.as_deref() == Some("page") {
                return Ok(json!({}));
            }
            Err(Error::new(ErrorCode::Timeout, "too slow"))
        });
        let error = pick(&cdp, 50.0, 45.0, &inner).unwrap_err();
        assert_eq!(error.code, ErrorCode::Timeout);
    }

    #[test]
    fn an_element_that_goes_while_it_is_described_is_not_found() {
        for method in [
            "DOM.resolveNode",
            "DOM.getOuterHTML",
            "CSS.getComputedStyleForNode",
        ] {
            let cdp = FakeCdp::new();
            show_a_button(&cdp);
            let gone = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
            let is_gone = gone.clone();
            cdp.answer_with(method, move |_| {
                is_gone.store(true, std::sync::atomic::Ordering::Relaxed);
                Err(Error::new(
                    ErrorCode::Unavailable,
                    "Could not find node with given id",
                ))
            });
            cdp.answer_with("DOM.querySelector", move |_| {
                let is_gone = gone.load(std::sync::atomic::Ordering::Relaxed);
                Ok(json!({"nodeId": if is_gone { 0 } else { 7 }}))
            });
            let target = Target::Selector("#save".into());
            let error = look_at(&cdp, target).unwrap_err();
            assert_eq!(error.code, ErrorCode::NotFound, "{method}: {error}");
        }
    }

    #[test]
    fn a_selector_that_names_a_frame_describes_the_frame() {
        let cdp = FakeCdp::new();
        show_a_frame_of_another_process(&cdp);
        let sessions = [("frame-1".to_owned(), "inner".to_owned())];
        let element = inquire(Target::Selector("#f".into()), None, sessions.into())
            .end_at_once(&mut cdp.clone(), "page")
            .map(|looked| looked.element)
            .unwrap();
        assert_eq!(element.selector, "#f");
    }

    #[test]
    fn a_pseudo_element_stands_for_its_owner() {
        let cdp = FakeCdp::new();
        show_a_button(&cdp);
        cdp.answer(
            "DOM.describeNode",
            Ok(json!({"node": {"nodeName": "::before", "pseudoType": "before"}})),
        );
        cdp.answer_once(
            "Runtime.callFunctionOn",
            Ok(json!({"result": {"objectId": "owner"}})),
        );
        cdp.answer("DOM.requestNode", Ok(json!({"nodeId": 9})));
        look_at(&cdp, Target::Point { x: 1.0, y: 1.0 }).unwrap();
        assert_eq!(
            cdp.calls_of("DOM.requestNode")[0].params["objectId"],
            "owner"
        );
        assert_eq!(cdp.calls_of("DOM.getOuterHTML")[0].params["nodeId"], 9);
    }

    #[test]
    fn a_missing_element_a_bad_selector_and_an_empty_place_are_told_apart() {
        let cdp = FakeCdp::new();
        show_a_button(&cdp);
        let code = |target| look_at(&cdp, target).unwrap_err().code;
        cdp.answer_once("DOM.querySelector", Ok(json!({"nodeId": 0})));
        assert_eq!(code(Target::Selector("#none".into())), ErrorCode::NotFound);
        let refusal = || Err(Error::new(ErrorCode::Unavailable, "DOM Error"));
        cdp.answer_once("DOM.querySelector", refusal());
        assert_eq!(
            code(Target::Selector("%%".into())),
            ErrorCode::InvalidRequest
        );
        cdp.answer_once("DOM.getNodeForLocation", refusal());
        assert_eq!(code(Target::Point { x: -5.0, y: 0.0 }), ErrorCode::NotFound);
    }

    #[test]
    fn an_element_without_a_box_has_an_empty_one() {
        let cdp = FakeCdp::new();
        show_a_button(&cdp);
        cdp.answer(
            "DOM.getBoxModel",
            Err(Error::new(
                ErrorCode::Unavailable,
                "Could not compute box model.",
            )),
        );
        let element = look_at(&cdp, Target::Selector("head".into())).unwrap();
        assert_eq!((element.rect.width, element.rect.height), (0.0, 0.0));
    }

    #[test]
    fn an_excerpt_hides_secret_inputs_before_it_is_cut() {
        let cdp = FakeCdp::new();
        show_a_button(&cdp);
        let html = format!(
            "<form><input type=\"password\" value=\"hunter2\">{}</form>",
            "あ".repeat(MAX_HTML_CHARS)
        );
        cdp.answer("DOM.getOuterHTML", Ok(json!({"outerHTML": html})));
        let element = look_at(&cdp, Target::Selector("form".into())).unwrap();
        assert!(!element.html.contains("hunter2"));
        assert_eq!(element.html.chars().count(), MAX_HTML_CHARS);
        assert!(element.html.ends_with('…'));
    }

    #[test]
    fn a_page_that_does_not_answer_holds_a_look_for_less_than_two_seconds() {
        let cdp = FakeCdp::new();
        show_a_button(&cdp);
        cdp.hold("Page.createIsolatedWorld");
        let started = Instant::now();
        assert_eq!(
            look_at(&cdp, Target::Selector("a".into()))
                .unwrap_err()
                .code,
            ErrorCode::Timeout
        );
        assert!(started.elapsed() >= TIME_FOR_ONE_LOOK);
        assert_eq!(cdp.calls_of("DOM.getOuterHTML"), []);
    }

    fn try_to_hold(cdp: &FakeCdp) -> (Held, Result<()>) {
        let held = Held::default();
        let holding = held.clone();
        let done = Inquiry::new(|look| async move { look.hold_frames(&holding).await.map(drop) })
            .end_at_once(&mut cdp.clone(), "page");
        (held, done)
    }

    fn held_by(cdp: &FakeCdp) -> Held {
        let (held, done) = try_to_hold(cdp);
        done.unwrap();
        held
    }

    #[test]
    fn a_frame_that_is_still_there_and_cannot_be_held_is_an_error() {
        let thrown = json!({"exceptionDetails": {"text": "Uncaught TypeError"}});
        for (is_root, is_gone) in [(false, false), (false, true), (true, false)] {
            let cdp = FakeCdp::new();
            let mut asked = 0;
            cdp.answer_with("Page.getFrameTree", move |_| {
                asked += 1;
                let children = if is_gone && asked > 1 {
                    json!([])
                } else {
                    json!([{"frame": {"id": "inner"}}])
                };
                Ok(json!({"frameTree": {"frame": {"id": "main"}, "childFrames": children}}))
            });
            cdp.answer_with("Page.createIsolatedWorld", |call| {
                let is_main = call.params["frameId"] == "main";
                Ok(json!({"executionContextId": if is_main { 1 } else { 2 }}))
            });
            let root = json!({"nodeId": 5, "backendNodeId": 105, "shadowRootType": "closed"});
            cdp.answer(
                "DOM.getFlattenedDocument",
                Ok(
                    json!({"nodes": [{"nodeId": 4, "nodeName": "DIV", "frameId": "main",
                    "shadowRoots": [root]}]}),
                ),
            );
            cdp.answer(
                "DOM.resolveNode",
                Ok(json!({"object": {"objectId": "root"}})),
            );
            let thrown = thrown.clone();
            cdp.answer_with("Runtime.callFunctionOn", move |call| {
                let fails = if is_root {
                    call.params["objectId"] == "root"
                } else {
                    call.params["executionContextId"] == 2
                };
                Ok(if fails { thrown.clone() } else { json!({}) })
            });
            let (held, done) = try_to_hold(&cdp);
            assert_eq!(done.is_ok(), is_gone, "{done:?}");
            assert_eq!(held.let_go(None).len(), 2, "what was held is given back");
        }
    }

    #[test]
    fn no_property_that_a_page_can_name_away_is_read_from_a_form_or_a_document() {
        let names = [
            "attributes",
            "shadowRoot",
            "scrollLeft",
            "scrollTop",
            "querySelectorAll",
            "getAnimations",
            "children",
            "innerText",
            "textContent",
            "defaultView",
            "currentCSSZoom",
            "parentElement",
            "localName",
            "getAttribute",
            "getRootNode",
        ];
        for function in [HOLD, SCROLLED_ELEMENTS, DESCRIBE] {
            for name in names {
                for node in [
                    "element", "root", "this", "document", "parent", "at", "start",
                ] {
                    let read = format!("{node}.{name}");
                    assert!(!function.contains(&read), "{read}");
                }
            }
        }
    }

    #[test]
    fn every_frame_is_held_in_a_world_of_its_own_and_let_go_there() {
        let cdp = FakeCdp::new();
        let left = json!({"frame": {"id": "left"}, "childFrames": [{"frame": {"id": "inner"}}]});
        let tree = |children: Value| {
            Ok(json!({"frameTree": {"frame": {"id": "main"}, "childFrames": children}}))
        };
        cdp.answer("Page.getFrameTree", tree(json!([left])));
        cdp.answer_once(
            "Page.getFrameTree",
            tree(json!([{"frame": {"id": "gone"}}, left])),
        );
        cdp.answer_with(
            "Page.createIsolatedWorld",
            |call| match call.params["frameId"].as_str().unwrap() {
                "main" => Ok(json!({"executionContextId": 1})),
                "left" => Ok(json!({"executionContextId": 2})),
                "inner" => Ok(json!({"executionContextId": 3})),
                _ => Err(Error::new(ErrorCode::Unavailable, "No frame")),
            },
        );
        let held = held_by(&cdp);
        let worlds = |calls: Vec<Value>| -> Vec<Value> {
            let world = |params: Value| params["executionContextId"].clone();
            calls.into_iter().map(world).collect()
        };
        let holding = cdp.calls_of("Runtime.callFunctionOn");
        assert!(
            holding
                .iter()
                .all(|c| c.params["functionDeclaration"] == HOLD)
        );
        let holding = holding.into_iter().map(|call| call.params).collect();
        assert_eq!(worlds(holding), [1, 2, 3]);
        let letting_go: Vec<Value> = held.let_go(None).into_iter().map(|c| c.params).collect();
        assert!(
            letting_go
                .iter()
                .all(|p| p["functionDeclaration"] == LET_GO)
        );
        assert_eq!(worlds(letting_go), [1, 2, 3]);
        assert!(held.let_go(None).is_empty());
    }

    #[test]
    fn roots_a_script_cannot_reach_are_held_in_the_world_of_their_frame() {
        let cdp = FakeCdp::new();
        cdp.answer(
            "Page.getFrameTree",
            Ok(json!({"frameTree": {"frame": {"id": "main"},
                "childFrames": [{"frame": {"id": "inner"}}]}})),
        );
        cdp.answer_with("Page.createIsolatedWorld", |call| {
            let is_main = call.params["frameId"] == "main";
            Ok(json!({"executionContextId": if is_main { 1 } else { 2 }}))
        });
        let host = |id: u64, parent: u64, name: &str, kind: &str| {
            json!({"nodeId": id, "parentId": parent, "nodeName": name, "shadowRoots": [
                {"nodeId": id + 1, "backendNodeId": 100 + id, "shadowRootType": kind}]})
        };
        cdp.answer(
            "DOM.getFlattenedDocument",
            Ok(json!({"nodes": [
                host(30, 21, "X-INNER", "closed"),
                host(20, 11, "X-OPEN", "open"),
                host(22, 21, "X-DEEP", "closed"),
                host(10, 3, "DIV", "open"),
                host(12, 3, "INPUT", "user-agent"),
                host(14, 3, "MARQUEE", "user-agent"),
                host(50, 43, "DIV", "closed"),
                {"nodeId": 43, "parentId": 42, "nodeName": "BODY"},
                {"nodeId": 42, "parentId": 41, "nodeName": "HTML", "frameId": "inner"},
                {"nodeId": 40, "parentId": 3, "nodeName": "IFRAME", "frameId": "inner"},
                {"nodeId": 3, "parentId": 2, "nodeName": "BODY"},
                {"nodeId": 2, "parentId": 1, "nodeName": "HTML", "frameId": "main"},
                {"nodeId": 1, "nodeName": "#document"}
            ]})),
        );
        cdp.answer_with("DOM.resolveNode", |call| {
            Ok(json!({"object": {"objectId": call.params["backendNodeId"].to_string()}}))
        });
        held_by(&cdp);
        let resolved: Vec<(Value, Value)> = cdp
            .calls_of("DOM.resolveNode")
            .into_iter()
            .map(|call| {
                let part = |name: &str| call.params[name].clone();
                (part("backendNodeId"), part("executionContextId"))
            })
            .collect();
        let expected = [(130, 1), (122, 1), (114, 1), (150, 2)];
        assert_eq!(
            resolved,
            expected.map(|(node, world)| (json!(node), json!(world)))
        );
        let mut held = cdp.calls_of("Runtime.callFunctionOn");
        held.retain(|call| call.params["objectId"].is_string());
        let held: Vec<&Value> = held.iter().map(|call| &call.params["objectId"]).collect();
        assert_eq!(held, ["130", "122", "114", "150"]);
        assert_eq!(cdp.calls_of("DOM.getDocument").len(), 1);
    }

    #[test]
    fn a_page_too_large_to_list_and_one_that_cannot_be_listed_are_held_all_the_same() {
        for (size, listed) in [(MAX_LISTED_CHARS, 1), (MAX_LISTED_CHARS + 1, 0)] {
            let cdp = FakeCdp::new();
            cdp.answer(
                "Runtime.callFunctionOn",
                Ok(json!({"result": {"value": size}})),
            );
            cdp.answer(
                "DOM.getFlattenedDocument",
                Err(Error::new(ErrorCode::Unavailable, "not supported")),
            );
            assert_eq!(held_by(&cdp).let_go(None).len(), 1);
            assert_eq!(cdp.calls_of("DOM.getFlattenedDocument").len(), listed);
        }
    }
}
