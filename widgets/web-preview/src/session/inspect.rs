use std::time::{Duration, Instant};

use serde_json::{Value, json};

use super::devtools::{short, text_of};
use crate::browser::Cdp;
use crate::error::{Error, ErrorCode, Result};
use crate::limits::{MAX_HTML_CHARS, MAX_TEXT_CHARS};
use crate::model::{CssRect, ElementInfo, STYLE_PROPERTIES, Target};
use crate::redact;

const TIME_FOR_ONE_LOOK: Duration = Duration::from_millis(1_900);
const WORLD: &str = "noa-web-preview";
const MAX_TAG_CHARS: usize = 64;
const MAX_STYLE_CHARS: usize = 512;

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

pub(super) fn keeping_cause(error: Error, otherwise: ErrorCode, message: &str) -> Error {
    match error.code {
        ErrorCode::Timeout | ErrorCode::BrowserCrashed => error,
        _ => Error::new(
            otherwise,
            format!("{message}（{}）", short(&error.message, MAX_TEXT_CHARS)),
        ),
    }
}

pub(super) struct Look<'a> {
    cdp: &'a mut dyn Cdp,
    session: &'a str,
    until: Instant,
}

pub(super) struct Found {
    pub node: i64,
    frame: Option<String>,
}

impl<'a> Look<'a> {
    pub(super) fn new(cdp: &'a mut dyn Cdp, session: &'a str) -> Self {
        Self {
            cdp,
            session,
            until: Instant::now() + TIME_FOR_ONE_LOOK,
        }
    }

    fn call(&mut self, method: &str, params: Value) -> Result<Value> {
        let left = self.until.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Err(too_slow());
        }
        self.cdp
            .call(Some(self.session), method, params, left)
            .map_err(|error| match error.code {
                ErrorCode::Timeout => too_slow(),
                _ => error,
            })
    }

    pub(super) fn find(&mut self, target: &Target) -> Result<Found> {
        let document = self.call("DOM.getDocument", json!({"depth": 0}))?;
        match target {
            Target::Selector(selector) => {
                let root = &document["root"]["nodeId"];
                let found = self
                    .call(
                        "DOM.querySelector",
                        json!({"nodeId": root, "selector": selector}),
                    )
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
            Target::Point { x, y } => self.find_at(*x, *y),
        }
    }

    fn find_at(&mut self, x: f64, y: f64) -> Result<Found> {
        let nothing_there = "この位置に要素はありません";
        let metrics = self.call("Page.getLayoutMetrics", json!({}))?;
        let scrolled = &metrics["cssVisualViewport"];
        let in_document =
            |at: f64, by: &Value| (at + by.as_f64().unwrap_or_default()).round() as i64;
        let hit = self
            .call(
                "DOM.getNodeForLocation",
                json!({
                    "x": in_document(x, &scrolled["pageX"]),
                    "y": in_document(y, &scrolled["pageY"]),
                }),
            )
            .map_err(|error| keeping_cause(error, ErrorCode::NotFound, nothing_there))?;
        let backend = hit["backendNodeId"]
            .as_i64()
            .ok_or_else(|| Error::new(ErrorCode::NotFound, nothing_there))?;
        let frame = hit["frameId"].as_str().map(str::to_owned);
        let node = match hit["nodeId"].as_i64().filter(|&node| node != 0) {
            Some(node) => node,
            None => self.call(
                "DOM.pushNodesByBackendIdsToFrontend",
                json!({"backendNodeIds": [backend]}),
            )?["nodeIds"][0]
                .as_i64()
                .ok_or_else(|| Error::new(ErrorCode::NotFound, nothing_there))?,
        };
        let described = self.call("DOM.describeNode", json!({"nodeId": node}))?;
        let node = if described["node"]["pseudoType"].is_string() {
            self.owner_of_pseudo(node)?
        } else {
            node
        };
        Ok(Found { node, frame })
    }

    fn owner_of_pseudo(&mut self, node: i64) -> Result<i64> {
        let pseudo = self.call(
            "DOM.resolveNode",
            json!({"nodeId": node, "objectGroup": WORLD}),
        )?;
        let owner = self.call(
            "Runtime.callFunctionOn",
            json!({
                "objectId": pseudo["object"]["objectId"],
                "functionDeclaration": OWNER_OF_PSEUDO,
                "objectGroup": WORLD,
            }),
        )?;
        self.call(
            "DOM.requestNode",
            json!({"objectId": owner["result"]["objectId"]}),
        )?["nodeId"]
            .as_i64()
            .filter(|&node| node != 0)
            .ok_or_else(|| Error::new(ErrorCode::NotFound, "擬似要素の親を特定できません"))
    }

    pub(super) fn rect(&mut self, node: i64) -> Result<Option<CssRect>> {
        match self.call("DOM.getBoxModel", json!({"nodeId": node})) {
            Ok(result) => Ok(bounds(&result["model"]["border"])),
            Err(error) if matches!(error.code, ErrorCode::Timeout | ErrorCode::BrowserCrashed) => {
                Err(error)
            }
            Err(_) => Ok(None),
        }
    }

    fn describe(&mut self, found: &Found) -> Result<Value> {
        let frame = match &found.frame {
            Some(frame) => json!(frame),
            None => self.call("Page.getFrameTree", json!({}))?["frameTree"]["frame"]["id"].clone(),
        };
        let world = self.call(
            "Page.createIsolatedWorld",
            json!({"frameId": frame, "worldName": WORLD}),
        )?;
        let element = self.call(
            "DOM.resolveNode",
            json!({
                "nodeId": found.node,
                "executionContextId": world["executionContextId"],
                "objectGroup": WORLD,
            }),
        )?;
        let answer = self.call(
            "Runtime.callFunctionOn",
            json!({
                "objectId": element["object"]["objectId"],
                "functionDeclaration": DESCRIBE,
                "returnByValue": true,
                "silent": true,
            }),
        )?;
        if answer["exceptionDetails"].is_object() {
            return Err(Error::new(
                ErrorCode::Unavailable,
                format!(
                    "要素を特定できません: {}",
                    super::devtools::shown_exception(&answer["exceptionDetails"])
                ),
            ));
        }
        self.cdp.send(
            Some(self.session),
            "Runtime.releaseObjectGroup",
            json!({"objectGroup": WORLD}),
        )?;
        Ok(answer["result"]["value"].clone())
    }

    fn styles(&mut self, node: i64) -> Result<Vec<(String, String)>> {
        let answer = self.call("CSS.getComputedStyleForNode", json!({"nodeId": node}))?;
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

pub fn inspect(cdp: &mut dyn Cdp, session: &str, target: &Target) -> Result<ElementInfo> {
    let mut look = Look::new(cdp, session);
    let found = look.find(target)?;
    let described = look.describe(&found)?;
    let rect = look.rect(found.node)?.unwrap_or(CssRect {
        x: 0.0,
        y: 0.0,
        width: 0.0,
        height: 0.0,
    });
    let styles = look.styles(found.node)?;
    let html = look.call("DOM.getOuterHTML", json!({"nodeId": found.node}))?;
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
}
