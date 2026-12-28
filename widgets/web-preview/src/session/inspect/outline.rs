use serde::Deserialize;
use serde_json::{Value, json};

use super::super::devtools::{short, shown_title};
use super::{Inquiry, Look, On, is_an_end};
use crate::error::{Error, ErrorCode, Result};
use crate::limits::{MAX_NAME_CHARS, MAX_OUTLINED, MAX_TEXT_CHARS};
use crate::model::{Outline, Sight};

macro_rules! seeing {
    () => {
        r#"
  const isDrawn = (element, checks) =>
    Element.prototype.checkVisibility.call(element, { visibilityProperty: true, ...checks });
  const boxOf = (element) => Element.prototype.getBoundingClientRect.call(element);
  const hasSize = ({ width, height }) => width > 0 && height > 0;
"#
    };
}

macro_rules! describing {
    () => {
        r#"
  const matches = (element, selector) => Element.prototype.matches.call(element, selector);
  const entered =
    'textarea, select, script, style, template, noscript, [contenteditable]:not([contenteditable="false" i])';
  const wordsIn = (element) => {
    if (matches(element, entered)) return '';
    const walker = Document.prototype.createTreeWalker.call(document, element,
      NodeFilter.SHOW_ELEMENT | NodeFilter.SHOW_TEXT, (node) => {
        if (kindOf(node) === Node.TEXT_NODE) return NodeFilter.FILTER_ACCEPT;
        const isLeftOut = matches(node, entered) || !isDrawn(node);
        return isLeftOut ? NodeFilter.FILTER_REJECT : NodeFilter.FILTER_ACCEPT;
      });
    let words = '';
    while (words.length < 4 * longest && walker.nextNode()) {
      const node = walker.currentNode;
      if (kindOf(node) === Node.TEXT_NODE) words += ' ' + getter(Node, 'textContent')(node);
      else words += ' ' + (attribute(node, 'aria-label') ?? attribute(node, 'alt') ?? '');
    }
    return tidy(words);
  };
  const tidy = (text) => String(text ?? '').replace(/\s+/g, ' ').trim().slice(0, 4 * longest);
  const typeOf = (element) =>
    nameOf(element) === 'input' ? getter(HTMLInputElement, 'type')(element) : '';
  const labelsOf = (element) => {
    const type = { input: HTMLInputElement, select: HTMLSelectElement,
      textarea: HTMLTextAreaElement, button: HTMLButtonElement }[nameOf(element)];
    return type ? [...(getter(type, 'labels')(element) ?? [])] : [];
  };
  const nameFor = (element) => {
    const ids = (attribute(element, 'aria-labelledby') ?? '').split(/\s+/).filter(Boolean);
    const referred = ids.map((id) => Document.prototype.getElementById.call(document, id));
    const type = typeOf(element);
    const isPressed = ['button', 'submit', 'reset'].includes(type);
    return tidy(referred.filter(Boolean).map(wordsIn).join(' ')) ||
      tidy(attribute(element, 'aria-label')) ||
      tidy(labelsOf(element).map(wordsIn).join(' ')) ||
      (isPressed ? tidy(getter(HTMLInputElement, 'value')(element)) : '') ||
      (type === 'image' ? tidy(attribute(element, 'alt')) : '') ||
      wordsIn(element) ||
      tidy(attribute(element, 'title')) ||
      tidy(attribute(element, 'placeholder'));
  };
  const roleOf = (element) => {
    const given = (attribute(element, 'role') ?? '').trim().split(/\s+/)[0];
    if (given) return given;
    const name = nameOf(element);
    if (/^h[1-6]$/.test(name)) return 'heading';
    if (name === 'a') return 'link';
    if (name === 'select') return 'combobox';
    if (name === 'textarea' || attribute(element, 'contenteditable') !== null) return 'textbox';
    if (name === 'input') {
      const byType = { button: 'button', submit: 'button', reset: 'button', image: 'button',
        checkbox: 'checkbox', radio: 'radio', range: 'slider', number: 'spinbutton',
        search: 'searchbox', file: 'file' };
      return byType[typeOf(element)] ?? 'textbox';
    }
    return ['button', 'summary', 'dialog'].includes(name) ? name : 'generic';
  };
"#
    };
}

const SIGHT: &str = function!(
    seeing!(),
    r#"
  const [selector] = arguments;
  let found;
  try { found = [...allIn(document, selector)]; } catch { return 'invalid'; }
  if (!found.length) return 'absent';
  const isVisible = (element) =>
    isDrawn(element, { opacityProperty: true }) && hasSize(boxOf(element));
  return found.some(isVisible) ? 'visible' : 'hidden';
"#
);

pub(in crate::session) const STEPS: &str = concat!(
    "(",
    function!(
        naming!(),
        seeing!(),
        describing!(),
        include_str!("../steps.js"),
    ),
    ")();"
);

const SELECT_THE_FIELD: &str = function!(
    r#"
  const nameOf = getter(Element, 'localName');
  const activeIn = getter(Document, 'activeElement');
  const activeInShadow = getter(ShadowRoot, 'activeElement');
  const documentIn = getter(HTMLIFrameElement, 'contentDocument');
  let within = document;
  let at = activeIn(within);
  while (at) {
    const root = shadowRootOf(at);
    const deeper = root && activeInShadow(root);
    const framed = nameOf(at) === 'iframe' && documentIn(at);
    if (deeper) at = deeper;
    else if (framed) [within, at] = [framed, activeIn(framed)];
    else break;
  }
  if (!at) return false;
  const kind = nameOf(at);
  if (kind === 'input' || kind === 'textarea') {
    const type = kind === 'input' ? HTMLInputElement : HTMLTextAreaElement;
    const texts = ['text', 'search', 'url', 'tel', 'email', 'password', 'number', 'textarea'];
    if (!texts.includes(getter(type, 'type')(at)) || getter(type, 'readOnly')(at)) return false;
    type.prototype.select.call(at);
    return true;
  }
  if (!getter(HTMLElement, 'isContentEditable')(at)) return false;
  Document.prototype.getSelection.call(within).selectAllChildren(at);
  return true;
"#
);

const OUTLINE: &str = function!(
    naming!(),
    seeing!(),
    describing!(),
    r#"
  const [within, limit, longest] = arguments;
  const closest = (element, selector) => Element.prototype.closest.call(element, selector);
  const roles = ['button', 'link', 'checkbox', 'radio', 'switch', 'tab', 'menuitem',
    'menuitemcheckbox', 'menuitemradio', 'option', 'combobox', 'textbox', 'searchbox', 'slider',
    'spinbutton', 'treeitem', 'heading'];
  const notices = ['alert', 'status', 'alertdialog', 'dialog'];
  const byRole = (names) => names.map((name) => `[role="${name}"]`);
  const notice = [...byRole(notices), 'dialog[open]', '[aria-live]:not([aria-live="off"])'].join();
  const wanted = ['a[href]', 'button', 'input:not([type="hidden" i])', 'select', 'textarea',
    'summary', '[contenteditable]:not([contenteditable="false" i])', '[onclick]',
    '[tabindex]:not([tabindex^="-"])', 'h1', 'h2', 'h3', 'h4', 'h5', 'h6', ...byRole(roles),
    notice].join();
  let scopes;
  try { scopes = within === null ? [document] : [...allIn(document, within)].slice(0, 1); }
  catch { return 'invalid'; }
  if (!scopes.length) return 'absent';
  const inScope = (selector) => [...allIn(document, selector)].filter((element) =>
    within === null || Node.prototype.contains.call(scopes[0], element));

  const flag = (text) => (text === 'true' ? true : text === 'false' ? false : undefined);
  const describe = (element) => {
    const role = roleOf(element);
    const name = nameOf(element);
    const type = typeOf(element);
    const { x, y, width, height } = boxOf(element);
    const isShown = isDrawn(element) && hasSize({ width, height });
    const hasState = ['checkbox', 'radio'].includes(type);
    const isField = name === 'textarea' || (name === 'input' && ['textbox', 'searchbox',
      'spinbutton', 'file'].includes(role));
    const valueOf = getter(name === 'textarea' ? HTMLTextAreaElement : HTMLInputElement, 'value');
    return {
      role, name: nameFor(element), tag: name, selector: selectorOf(element),
      rect: { x: Math.round(x), y: Math.round(y), width: Math.round(width),
        height: Math.round(height) },
      disabled: matches(element, ':disabled') || attribute(element, 'aria-disabled') === 'true',
      visible: isShown ? undefined : false,
      level: /^h[1-6]$/.test(name) ? Number(name[1]) : undefined,
      checked: hasState ? getter(HTMLInputElement, 'checked')(element)
        : flag(attribute(element, 'aria-checked')),
      expanded: flag(attribute(element, 'aria-expanded')),
      filled: isField ? valueOf(element) !== '' : undefined,
    };
  };
  const isListed = (element) => {
    if (typeOf(element) === 'file') return true;
    if (!isDrawn(element) || !hasSize(boxOf(element))) return false;
    return !matches(element, notice) || wordsIn(element) !== '';
  };
  const listed = inScope(wanted).filter(isListed);
  return {
    total: listed.length,
    frames: inScope('iframe, frame').length,
    shadow_roots: inScope('*').filter((element) => shadowRootOf(element)).length,
    elements: listed.slice(0, limit).map(describe),
  };
"#
);

fn invalid_selector() -> Error {
    Error::new(ErrorCode::InvalidRequest, "セレクタを解釈できません")
}

impl Look {
    pub(super) async fn run_in(
        &self,
        frame: &str,
        function: &str,
        arguments: Value,
    ) -> Result<Value> {
        let world = self.world_in(&json!(frame)).await?;
        self.run_with(function, On::World(&world), arguments).await
    }
}

pub(in crate::session) fn sight_of(selector: String, frame: String) -> Inquiry<Sight> {
    Inquiry::new(|look| async move {
        let sought = json!([{"value": selector}]);
        let seen = match look.run_in(&frame, SIGHT, sought).await {
            Err(error) if !is_an_end(&error) => return Ok(Sight::Unknown),
            seen => seen?,
        };
        match seen.as_str() {
            Some("invalid") => Err(invalid_selector()),
            Some("absent") => Ok(Sight::Absent),
            Some("hidden") => Ok(Sight::Hidden),
            Some("visible") => Ok(Sight::Visible),
            _ => Ok(Sight::Unknown),
        }
    })
}

pub(in crate::session) fn field_to_replace(frame: String) -> Inquiry<bool> {
    Inquiry::new(|look| async move {
        let selected = look.run_in(&frame, SELECT_THE_FIELD, json!([])).await?;
        Ok(selected == true)
    })
}

pub(in crate::session) fn outline_of(
    within: Option<String>,
    limit: usize,
    frame: String,
) -> Inquiry<Outline> {
    Inquiry::new(|look| async move {
        let asked = json!([
            {"value": within},
            {"value": limit.min(MAX_OUTLINED)},
            {"value": MAX_NAME_CHARS},
        ]);
        let listed = look.run_in(&frame, OUTLINE, asked).await?;
        match listed.as_str() {
            Some("invalid") => return Err(invalid_selector()),
            Some(_) => {
                return Err(Error::new(
                    ErrorCode::NotFound,
                    "--within のセレクタに一致する要素がありません",
                ));
            }
            None => {}
        }
        let mut outline = Outline::deserialize(&listed).map_err(|error| {
            Error::new(
                ErrorCode::Unavailable,
                format!("要素の一覧を読めません: {error}"),
            )
        })?;
        for element in &mut outline.elements {
            element.role = short(&element.role, MAX_NAME_CHARS);
            element.name = short(&shown_title(&element.name), MAX_NAME_CHARS);
            element.tag = short(&element.tag, MAX_NAME_CHARS);
            element.selector = short(&element.selector, MAX_TEXT_CHARS);
        }
        Ok(outline)
    })
}
