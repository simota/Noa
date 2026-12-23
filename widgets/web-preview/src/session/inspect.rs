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
use crate::model::{CssRect, ElementInfo, STYLE_PROPERTIES, Target};
use crate::redact;

const TIME_FOR_ONE_LOOK: Duration = Duration::from_millis(1_900);
const WORLD: &str = "noa-web-preview";
const MAX_TAG_CHARS: usize = 64;
const MAX_STYLE_CHARS: usize = 512;
const MAX_LISTED_CHARS: u64 = 16 * 1024 * 1024;

const DESCRIBE: &str = r#"function () {
  const getter = (type, name) => {
    const get = Object.getOwnPropertyDescriptor(type.prototype, name).get;
    return (node) => get.call(node);
  };
  const parentOf = getter(Node, 'parentElement');
  const nameOf = getter(Element, 'localName');
  const childrenOf = getter(Element, 'children');
  const rootOf = (element) => Node.prototype.getRootNode.call(element);
  const attribute = (element, name) => Element.prototype.getAttribute.call(element, name);
  const unique = (root, selector, element) => {
    const found = root.querySelectorAll(selector);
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
    for (const child of parent ? childrenOf(parent) : rootOf(element).children) {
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
  const selectorOf = (element) => {
    const root = rootOf(element);
    const selector = shortest([...named(root, element), path(root, element)]);
    const outer = root.host ?? root.defaultView?.frameElement;
    return outer ? selectorOf(outer) + ' >>> ' + selector : selector;
  };
  return {
    selector: selectorOf(this),
    tag: nameOf(this),
    text: String(this.innerText ?? this.textContent ?? '').trim().slice(0, 8192),
  };
}"#;

const OWNER_OF_PSEUDO: &str =
    "function () { return this.element ?? this.parentElement ?? this.parentNode; }";

const HOLD: &str = r#"function () {
  const { held, closed } = (globalThis[Symbol.for('kept')] ??= { held: [], closed: [] });
  const start = this.document ?? this;
  if (start !== document) closed.push(start);
  const roots = [start];
  let size = 0;
  for (const root of roots) {
    for (const element of root.querySelectorAll('*')) {
      size += 500;
      for (const { value } of element.attributes) size += value.length;
      if (element.shadowRoot) roots.push(element.shadowRoot);
      if (element instanceof SVGSVGElement && !element.animationsPaused()) {
        element.pauseAnimations();
        held.push(() => element.unpauseAnimations());
      }
    }
    for (const animation of root.getAnimations()) {
      const rate = animation.playbackRate;
      const isMoving = animation.playState === 'running' && rate !== 0;
      if (isMoving && animation.timeline instanceof DocumentTimeline) {
        animation.playbackRate = 0;
        held.push(() => { animation.playbackRate = rate; });
      }
    }
  }
  return size;
}"#;

const LET_GO: &str = r#"function () {
  const { held } = globalThis[Symbol.for('kept')] ?? { held: [] };
  delete globalThis[Symbol.for('kept')];
  for (const go of held) go();
}"#;

const SCROLLED_ELEMENTS: &str = r#"function () {
  const roots = [document, ...(globalThis[Symbol.for('kept')]?.closed ?? [])];
  const scrolled = [];
  for (const root of roots) {
    for (const element of root.querySelectorAll('*')) {
      if (element.shadowRoot) roots.push(element.shadowRoot);
      const { scrollLeft, scrollTop } = element;
      if (scrollLeft || scrollTop) scrolled.push(scrollLeft, scrollTop);
    }
  }
  return scrolled.join();
}"#;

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
    x: f64,
    y: f64,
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

pub(super) struct Command {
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
            let Command { method, params } = match self.go_on(answer) {
                Turn::Asks(command) => command,
                Turn::Ends(result) => return result,
            };
            let left = until.saturating_duration_since(Instant::now());
            answer = Some(if left.is_zero() {
                Err(too_slow())
            } else {
                cdp.call(Some(session), method, params, left)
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
struct Look(Arc<Mutex<Exchange>>);

struct Found {
    node: i64,
    frame: Option<String>,
}

enum On<'a> {
    Object(&'a Value),
    World(&'a Value),
}

struct HeldFrame {
    frame: String,
    world: Value,
}

#[derive(Clone, Default)]
pub(super) struct Held(Arc<Mutex<Vec<Value>>>);

impl Held {
    fn worlds(&self) -> MutexGuard<'_, Vec<Value>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub(super) fn let_go(&self) -> Vec<Command> {
        std::mem::take(&mut *self.worlds())
            .into_iter()
            .map(|world| Command {
                method: "Runtime.callFunctionOn",
                params: json!({"executionContextId": world, "functionDeclaration": LET_GO, "silent": true}),
            })
            .collect()
    }
}

pub(super) struct Taken {
    pub metrics: Value,
    pub picture: Value,
}

impl Look {
    fn exchange(&self) -> MutexGuard<'_, Exchange> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    async fn call(&self, method: &'static str, params: Value) -> Result<Value> {
        self.exchange().command = Some(Command { method, params });
        poll_fn(|_| match self.exchange().answer.take() {
            Some(answer) => Poll::Ready(answer),
            None => Poll::Pending,
        })
        .await
    }

    async fn find(&self, target: &Target, scrolled: Option<Scrolled>) -> Result<Found> {
        let document = self.call("DOM.getDocument", json!({"depth": 0})).await?;
        match target {
            Target::Selector(selector) => {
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
                Ok(Found { node, frame: None })
            }
            Target::Point { x, y } => self.find_at((*x, *y), scrolled).await,
        }
    }

    async fn find_at(&self, (x, y): (f64, f64), scrolled: Option<Scrolled>) -> Result<Found> {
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
        Ok(Found { node, frame })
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

    async fn rect(&self, node: i64) -> Result<Option<CssRect>> {
        match self.call("DOM.getBoxModel", json!({"nodeId": node})).await {
            Ok(result) => Ok(bounds(&result["model"]["border"])),
            Err(error) if matches!(error.code, ErrorCode::Timeout | ErrorCode::BrowserCrashed) => {
                Err(error)
            }
            Err(_) => Ok(None),
        }
    }

    async fn describe(&self, found: &Found) -> Result<Value> {
        let frame = match &found.frame {
            Some(frame) => json!(frame),
            None => {
                self.call("Page.getFrameTree", json!({})).await?["frameTree"]["frame"]["id"].clone()
            }
        };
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
        let mut params = json!({
            "functionDeclaration": function,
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

    async fn hold_frame(&self, frame: &str, held: &Held) -> Result<(HeldFrame, u64)> {
        let world = self.world_in(&json!(frame)).await?;
        held.worlds().push(world.clone());
        let size = self.run(HOLD, On::World(&world)).await?;
        let frame = HeldFrame {
            frame: frame.to_owned(),
            world,
        };
        Ok((frame, size.as_u64().unwrap_or_default()))
    }

    async fn hold_frames(&self, held: &Held) -> Result<Vec<HeldFrame>> {
        let tree = self.call("Page.getFrameTree", json!({})).await?;
        let mut names = Vec::new();
        add_frames(&tree["frameTree"], &mut names);
        let mut frames = Vec::new();
        let mut size = 0;
        for name in names {
            match self.hold_frame(name, held).await {
                Ok((frame, its_size)) => {
                    frames.push(frame);
                    size += its_size;
                }
                Err(error) if frames.is_empty() => return Err(error),
                Err(_) => {}
            }
        }
        if size <= MAX_LISTED_CHARS {
            self.hold_closed_roots(&frames).await;
        }
        Ok(frames)
    }

    async fn hold_closed_roots(&self, frames: &[HeldFrame]) {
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
                let _ = self.run(HOLD, On::Object(&root)).await;
            }
        }
        self.forget_objects().await;
    }

    async fn scrolled_elements(&self, frames: &[HeldFrame]) -> Result<Vec<Value>> {
        let mut scrolled = Vec::new();
        for HeldFrame { world, .. } in frames {
            scrolled.push(self.run(SCROLLED_ELEMENTS, On::World(world)).await?);
        }
        Ok(scrolled)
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

fn too_slow() -> Error {
    Error::new(
        ErrorCode::Timeout,
        "ページが時間内に応答しませんでした。もう一度試してください",
    )
}

fn add_frames<'a>(tree: &'a Value, frames: &mut Vec<&'a str>) {
    frames.push(text_of(&tree["frame"], "id"));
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

fn bounds(quad: &Value) -> Option<CssRect> {
    let corners: Vec<f64> = quad.as_array()?.iter().filter_map(Value::as_f64).collect();
    let [x1, y1, x2, y2, x3, y3, x4, y4] = corners[..] else {
        return None;
    };
    let least = |values: [f64; 4]| values.into_iter().fold(f64::INFINITY, f64::min);
    let most = |values: [f64; 4]| values.into_iter().fold(f64::NEG_INFINITY, f64::max);
    let (xs, ys) = ([x1, x2, x3, x4], [y1, y2, y3, y4]);
    Some(CssRect {
        x: least(xs),
        y: least(ys),
        width: most(xs) - least(xs),
        height: most(ys) - least(ys),
    })
}

pub(super) fn node_of(cdp: &mut dyn Cdp, session: &str, target: Target) -> Result<i64> {
    Inquiry::new(|look| async move { Ok(look.find(&target, None).await?.node) })
        .end_at_once(cdp, session)
}

pub(super) fn rect_of(cdp: &mut dyn Cdp, session: &str, node: i64) -> Result<Option<CssRect>> {
    Inquiry::new(|look| async move { look.rect(node).await }).end_at_once(cdp, session)
}

pub(super) fn inquire(target: Target, scrolled: Option<Scrolled>) -> Inquiry<ElementInfo> {
    Inquiry::new(|look| describe_element(look, target, scrolled))
}

pub(super) fn hold(held: Held) -> Inquiry<Option<Taken>> {
    Inquiry::new(|look| async move { look.hold_frames(&held).await.map(|_| None) })
}

pub(super) fn hold_and_take_a_picture(held: Held) -> Inquiry<Option<Taken>> {
    Inquiry::new(|look| async move {
        let frames = look.hold_frames(&held).await?;
        let mut scrolled = look.scrolled_elements(&frames).await?;
        loop {
            let metrics = look.call("Page.getLayoutMetrics", json!({})).await?;
            let picture = look
                .call("Page.captureScreenshot", json!({"format": "png"}))
                .await?;
            let before = std::mem::replace(&mut scrolled, look.scrolled_elements(&frames).await?);
            if scrolled == before {
                return Ok(Some(Taken { metrics, picture }));
            }
        }
    })
}

pub fn inspect(cdp: &mut dyn Cdp, session: &str, target: &Target) -> Result<ElementInfo> {
    inquire(target.clone(), None).end_at_once(cdp, session)
}

async fn describe_element(
    look: Look,
    target: Target,
    scrolled: Option<Scrolled>,
) -> Result<ElementInfo> {
    let found = look.find(&target, scrolled).await?;
    let described = look.describe(&found).await?;
    let rect = look.rect(found.node).await?.unwrap_or(CssRect {
        x: 0.0,
        y: 0.0,
        width: 0.0,
        height: 0.0,
    });
    let styles = look.styles(found.node).await?;
    let html = look
        .call("DOM.getOuterHTML", json!({"nodeId": found.node}))
        .await?;
    Ok(ElementInfo {
        selector: short(text_of(&described, "selector"), MAX_TEXT_CHARS),
        tag: short(text_of(&described, "tag"), MAX_TAG_CHARS),
        text: short(text_of(&described, "text"), MAX_TEXT_CHARS),
        html: short(&redact::html(text_of(&html, "outerHTML")), MAX_HTML_CHARS),
        rect,
        styles,
    })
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

    fn held_by(cdp: &FakeCdp) -> Held {
        let held = Held::default();
        let taken = hold(held.clone()).end_at_once(&mut cdp.clone(), "page");
        assert!(taken.unwrap().is_none());
        held
    }

    #[test]
    fn every_frame_is_held_in_a_world_of_its_own_and_let_go_there() {
        let cdp = FakeCdp::new();
        cdp.answer(
            "Page.getFrameTree",
            Ok(
                json!({"frameTree": {"frame": {"id": "main"}, "childFrames": [
                    {"frame": {"id": "gone"}},
                    {"frame": {"id": "left"}, "childFrames": [{"frame": {"id": "inner"}}]}
                ]}}),
            ),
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
        let letting_go: Vec<Value> = held.let_go().into_iter().map(|c| c.params).collect();
        assert!(
            letting_go
                .iter()
                .all(|p| p["functionDeclaration"] == LET_GO)
        );
        assert_eq!(worlds(letting_go), [1, 2, 3]);
        assert!(held.let_go().is_empty());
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
            assert_eq!(held_by(&cdp).let_go().len(), 1);
            assert_eq!(cdp.calls_of("DOM.getFlattenedDocument").len(), listed);
        }
    }
}
