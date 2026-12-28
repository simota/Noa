use serde::Deserialize;
use serde_json::{Value, json};

use super::super::devtools::short;
use super::{Inquiry, Look};
use crate::error::{Error, ErrorCode, Result};
use crate::limits::{MAX_CHANGED_BY_A_RULE, MAX_CHANGES, MAX_TEXT_CHARS};
use crate::proposal::Change;

const MAX_VALUE_CHARS: usize = 300;

// A page with a transition shows the new value only after a while.
macro_rules! settling {
    () => {
        r#"
  const settle = () => {
    for (const animation of Document.prototype.getAnimations.call(document)) {
      if (animation instanceof CSSTransition) try { animation.finish(); } catch {}
    }
  };
  const valueOf = (element, pseudo, property) =>
    getComputedStyle(element, pseudo).getPropertyValue(property);
"#
    };
}

// What a style sheet declares, on the elements it now reaches. A rule that only a state such as
// :hover brings to bear is counted and not measured.
const PLAN: &str = function!(
    naming!(),
    settling!(),
    r#"
  const [css, mostByARule, most] = arguments;
  const sheet = new CSSStyleSheet();
  sheet.replaceSync(css);
  settle();
  const partsOf = (list) => {
    const parts = [''];
    let depth = 0;
    let quote = '';
    for (let at = 0; at < list.length; at += 1) {
      const letter = list[at];
      if (letter === '\\') { parts[parts.length - 1] += letter + (list[(at += 1)] ?? ''); continue; }
      if (quote) { if (letter === quote) quote = ''; }
      else if (letter === '"' || letter === "'") quote = letter;
      else if ('(['.includes(letter)) depth += 1;
      else if (')]'.includes(letter)) depth -= 1;
      else if (letter === ',' && depth === 0) { parts.push(''); continue; }
      parts[parts.length - 1] += letter;
    }
    return parts.map((part) => part.trim());
  };
  const reached = (selector) => {
    try { return [...allIn(document, selector || '*')]; } catch { return []; }
  };
  const states = /:(hover|active|focus-visible|focus-within|focus)(?![\w-])/g;
  const planned = new Map();
  const plan = { rules: 0, matched: 0, only_in_states: 0, left_out: 0, changes: [] };
  const take = (selector, style) => {
    const properties = [...style];
    if (!properties.length) return;
    plan.rules += 1;
    for (const part of partsOf(selector)) {
      const [, base, pseudo = null] =
        part.match(/^([^]*?)(::[\w-]+(?:\([^)]*\))?|:(?:before|after|first-letter|first-line))$/) ??
        [null, part];
      const elements = reached(base);
      if (!elements.length) {
        const always = base.replace(states, '');
        if (always !== base && reached(always).length) plan.only_in_states += 1;
        continue;
      }
      plan.matched += elements.length;
      plan.left_out += Math.max(0, elements.length - mostByARule) * properties.length;
      for (const element of elements.slice(0, mostByARule)) {
        const name = selectorOf(element);
        for (const property of properties) {
          const key = JSON.stringify([name, pseudo, property]);
          if (planned.has(key)) continue;
          const was = valueOf(element, pseudo, property);
          if (property.startsWith('--') && was === '') continue;
          planned.set(key, true);
          if (plan.changes.length < most) {
            plan.changes.push({ selector: name, pseudo, property, was, then: was });
          } else plan.left_out += 1;
        }
      }
    }
  };
  const visit = (rules, outer) => {
    for (const rule of rules) {
      if (rule instanceof CSSStyleRule) {
        const own = rule.selectorText;
        const around = `:is(${outer})`;
        const selector = outer === null ? own
          : own.includes('&') ? own.replaceAll('&', around) : `${around} ${own}`;
        take(selector, rule.style);
        visit(rule.cssRules, selector);
      } else if (rule instanceof CSSMediaRule) {
        if (matchMedia(rule.media.mediaText).matches) visit(rule.cssRules, outer);
      } else if (rule instanceof CSSSupportsRule) {
        if (CSS.supports(rule.conditionText)) visit(rule.cssRules, outer);
      } else if (rule instanceof CSSKeyframesRule) {
        plan.rules += 1;
      } else if (rule.cssRules) {
        visit(rule.cssRules, outer);
      } else if (outer !== null && rule.style) {
        take(outer, rule.style);
      }
    }
  };
  visit(sheet.cssRules, null);
  return plan;
"#
);

const READ: &str = function!(
    settling!(),
    r#"
  settle();
  return arguments[0].map(({ selector, pseudo, property }) => {
    let element;
    try { [element] = allIn(document, selector); } catch {}
    return element ? valueOf(element, pseudo, property) : null;
  });
"#
);

pub(super) const SCROLL: &str = "function (to) {
  const from = [scrollX, scrollY];
  const isThere = Math.abs(from[0] - to[0]) < 1 && Math.abs(from[1] - to[1]) < 1;
  if (!isThere) scrollTo({ left: to[0], top: to[1], behavior: 'instant' });
  return { from, to: [scrollX, scrollY] };
}";

#[derive(Deserialize)]
struct Plan {
    rules: usize,
    matched: usize,
    only_in_states: usize,
    left_out: usize,
    changes: Vec<Change>,
}

pub(in crate::session) struct Tried {
    pub rules: usize,
    pub matched: usize,
    pub only_in_states: usize,
    pub left_out: usize,
    /// Also of what the proposal sets to the value it had.
    pub changes: Vec<Change>,
    pub picture: Value,
    pub scroll: (f64, f64),
}

/// The style sheet a proposal is put into. The inspector owns it: the page sees it in none of its
/// lists, its content security policy does not hold it back, and it ends with the document.
struct Sheet {
    look: Look,
    frame: String,
    id: Option<String>,
}

fn unreadable(error: serde_json::Error) -> Error {
    Error::new(
        ErrorCode::Unavailable,
        format!("案の結果を読めません: {error}"),
    )
}

impl Sheet {
    async fn put(&mut self, css: &str) -> Result<()> {
        let id = match &self.id {
            Some(id) => id.clone(),
            None if css.is_empty() => return Ok(()),
            None => {
                let frame = json!({"frameId": self.frame});
                let made = self.look.call("CSS.createStyleSheet", frame).await?;
                let id = made["styleSheetId"].as_str().unwrap_or_default();
                self.id.insert(id.to_owned()).clone()
            }
        };
        let text = json!({"styleSheetId": id, "text": css});
        self.look.call("CSS.setStyleSheetText", text).await?;
        Ok(())
    }

    async fn read(&self, changes: &[Change]) -> Result<Vec<Option<String>>> {
        let asked = json!([{"value": changes}]);
        let read = self.look.run_in(&self.frame, READ, asked).await?;
        let read: Vec<Option<String>> = serde_json::from_value(read).map_err(unreadable)?;
        let shorten = |value: Option<String>| value.map(|v| short(&v, MAX_VALUE_CHARS));
        Ok(read.into_iter().map(shorten).collect())
    }

    async fn scroll(&self, (x, y): (f64, f64)) -> Result<[(f64, f64); 2]> {
        let to = json!([{"value": [x, y]}]);
        let scrolled = self.look.run_in(&self.frame, SCROLL, to).await?;
        let place = |name: &str| {
            let axis = |axis: usize| scrolled[name][axis].as_f64().unwrap_or_default();
            (axis(0), axis(1))
        };
        Ok([place("from"), place("to")])
    }

    async fn measure(&mut self, css: &str, scroll: (f64, f64)) -> Result<Tried> {
        self.put("").await?;
        let asked = json!([
            {"value": css},
            {"value": MAX_CHANGED_BY_A_RULE},
            {"value": MAX_CHANGES},
        ]);
        let plan = self.look.run_in(&self.frame, PLAN, asked).await?;
        let mut plan: Plan = serde_json::from_value(plan).map_err(unreadable)?;
        self.put(css).await?;
        let then = self.read(&plan.changes).await?;
        for (change, then) in std::iter::zip(&mut plan.changes, then) {
            change.selector = short(&change.selector, MAX_TEXT_CHARS);
            change.was = short(&change.was, MAX_VALUE_CHARS);
            change.then = then.unwrap_or_default();
        }
        let format = json!({"format": "png"});
        let picture = self.look.call("Page.captureScreenshot", format).await?;
        Ok(Tried {
            rules: plan.rules,
            matched: plan.matched,
            only_in_states: plan.only_in_states,
            left_out: plan.left_out,
            changes: plan.changes,
            picture,
            scroll,
        })
    }

    async fn measure_each(&mut self, sheets: &[String], scroll: (f64, f64)) -> Result<Vec<Tried>> {
        let [from, there] = self.scroll(scroll).await?;
        let mut tried = Ok(Vec::new());
        for css in sheets {
            match (self.measure(css, there).await, &mut tried) {
                (Ok(one), Ok(all)) => all.push(one),
                (Err(error), _) => {
                    tried = Err(error);
                    break;
                }
                (Ok(_), Err(_)) => {}
            }
        }
        let is_off = self.put("").await;
        let is_back = self.scroll(from).await;
        let tried = tried?;
        is_off.and(is_back.map(drop))?;
        Ok(tried)
    }
}

fn sheet_in(look: Look, frame: String, id: Option<String>) -> Sheet {
    Sheet { look, frame, id }
}

/// Puts each style sheet on by itself, measures and photographs it, and takes all of it off again.
pub(in crate::session) fn try_each(
    frame: String,
    id: Option<String>,
    sheets: Vec<String>,
    scroll: (f64, f64),
) -> Inquiry<Vec<Tried>> {
    Inquiry::new(move |look| async move {
        let mut sheet = sheet_in(look, frame, id);
        sheet.measure_each(&sheets, scroll).await
    })
}

pub(in crate::session) fn put_on(frame: String, id: Option<String>, css: String) -> Inquiry<()> {
    Inquiry::new(move |look| async move { sheet_in(look, frame, id).put(&css).await })
}

/// The present values of what was chosen, once nothing is tried on any more.
pub(in crate::session) fn values_now(
    frame: String,
    id: Option<String>,
    changes: Vec<Change>,
) -> Inquiry<Vec<Option<String>>> {
    Inquiry::new(move |look| async move {
        let mut sheet = sheet_in(look, frame, id);
        sheet.put("").await?;
        sheet.read(&changes).await
    })
}
