use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};

use crate::error::{Error, ErrorCode, Result};
use crate::limits::{
    MAX_ADJUSTMENTS, MAX_PROPOSAL_CSS_CHARS, MAX_PROPOSAL_NAME_CHARS, MAX_PROPOSALS,
};
use crate::model::FrozenFrame;

const MAX_UNIT_CHARS: usize = 5;
const STEPS_WITHOUT_ONE_GIVEN: f64 = 20.0;
const EQUAL_WITHIN: f64 = 0.5;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Adjustment {
    pub property: String,
    pub label: String,
    pub min: f64,
    pub max: f64,
    pub step: f64,
    pub unit: String,
    pub value: f64,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Proposal {
    pub name: String,
    pub css: String,
    pub adjust: Vec<Adjustment>,
}

/// A computed value of an element that a proposal sets.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Change {
    pub selector: String,
    pub pseudo: Option<String>,
    pub property: String,
    pub was: String,
    pub then: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Choice {
    /// Counted from 1; none keeps the page as it is.
    pub option: Option<usize>,
    pub values: Vec<f64>,
    pub css: String,
    pub changes: Vec<Change>,
    pub left_out: usize,
    pub frame: Option<FrozenFrame>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Difference {
    pub change: Change,
    pub now: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Comparison {
    pub same: usize,
    pub differing: Vec<Difference>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Trial {
    pub annotation: u64,
    pub option: usize,
    pub values: Vec<f64>,
}

/// What one proposal does to the page it was offered for.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Tried {
    pub picture: std::path::PathBuf,
    pub changes: Vec<Change>,
    pub only_in_states: usize,
    pub left_out: usize,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct WrittenAdjustment {
    property: String,
    label: Option<String>,
    min: f64,
    max: f64,
    step: Option<f64>,
    #[serde(default)]
    unit: String,
    value: f64,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct WrittenProposal {
    name: String,
    #[serde(default)]
    css: String,
    #[serde(default)]
    adjust: Vec<WrittenAdjustment>,
}

fn invalid(message: impl Into<String>) -> Error {
    Error::new(ErrorCode::InvalidRequest, message)
}

pub fn read(json: &str) -> Result<Vec<Proposal>> {
    let written: Vec<WrittenProposal> = serde_json::from_str(json)
        .map_err(|error| invalid(format!("案の JSON を読めません: {error}")))?;
    let proposals: Vec<Proposal> = written
        .into_iter()
        .map(|WrittenProposal { name, css, adjust }| Proposal {
            name: name.trim().to_owned(),
            css,
            adjust: adjust
                .into_iter()
                .map(|written| Adjustment {
                    label: written.label.unwrap_or_else(|| written.property.clone()),
                    step: written
                        .step
                        .unwrap_or((written.max - written.min) / STEPS_WITHOUT_ONE_GIVEN),
                    property: written.property,
                    min: written.min,
                    max: written.max,
                    unit: written.unit,
                    value: written.value,
                })
                .collect(),
        })
        .collect();
    check(&proposals)?;
    Ok(proposals)
}

fn is_short_line(text: &str) -> bool {
    let length = text.chars().count();
    !text.trim().is_empty()
        && length <= MAX_PROPOSAL_NAME_CHARS
        && !text.chars().any(char::is_control)
}

pub fn check(proposals: &[Proposal]) -> Result<()> {
    if !(1..=MAX_PROPOSALS).contains(&proposals.len()) {
        return Err(invalid(format!(
            "案は 1〜{MAX_PROPOSALS} 件で指定してください（{} 件）",
            proposals.len()
        )));
    }
    let mut names = BTreeSet::new();
    for (number, proposal) in (1..).zip(proposals) {
        proposal
            .check()
            .map_err(|error| invalid(format!("案 {number}: {}", error.message)))?;
        if !names.insert(&proposal.name) {
            return Err(invalid(format!(
                "案 {number}: 名前「{}」が重なっています",
                proposal.name
            )));
        }
    }
    Ok(())
}

impl Adjustment {
    fn check(&self) -> Result<()> {
        let property = &self.property;
        let is_named = property.strip_prefix("--").is_some_and(|name| {
            let is_plain = |c: char| c.is_ascii_alphanumeric() || "-_".contains(c);
            !name.is_empty() && name.len() <= MAX_PROPOSAL_NAME_CHARS && name.chars().all(is_plain)
        });
        if !is_named {
            return Err(invalid(format!(
                "adjust の property は --gap のような CSS カスタムプロパティで指定してください: {property}"
            )));
        }
        if !is_short_line(&self.label) {
            return Err(invalid(format!(
                "{property} の label は 1〜{MAX_PROPOSAL_NAME_CHARS} 文字の 1 行で指定してください"
            )));
        }
        let unit = &self.unit;
        let is_a_unit = unit == "%" || unit.chars().all(|c| c.is_ascii_alphabetic());
        if !is_a_unit || unit.len() > MAX_UNIT_CHARS {
            return Err(invalid(format!(
                "{property} の unit は px、rem、% などで指定してください: {unit}"
            )));
        }
        let numbers = [self.min, self.max, self.step, self.value];
        if !numbers.iter().all(|number| number.is_finite())
            || self.min >= self.max
            || self.step <= 0.0
            || !self.takes(self.value)
        {
            return Err(invalid(format!(
                "{property} は min < max、step > 0、min ≦ value ≦ max で指定してください"
            )));
        }
        Ok(())
    }

    pub fn takes(&self, value: f64) -> bool {
        (self.min..=self.max).contains(&value)
    }

    /// The step that lies nearest, counted from the least value.
    pub fn nearest(&self, value: f64) -> f64 {
        let steps = ((value - self.min) / self.step).round();
        let snapped = self.min + steps * self.step;
        plain(snapped.clamp(self.min, self.max))
    }

    pub fn told(&self, value: f64) -> String {
        format!("{}{}", plain(value), self.unit)
    }
}

/// Without the digits that only adding up binary fractions made.
fn plain(value: f64) -> f64 {
    (value * 10_000.0).round() / 10_000.0
}

impl Proposal {
    fn check(&self) -> Result<()> {
        if !is_short_line(&self.name) {
            return Err(invalid(format!(
                "name は 1〜{MAX_PROPOSAL_NAME_CHARS} 文字の 1 行で指定してください"
            )));
        }
        if self.css.trim().is_empty() && self.adjust.is_empty() {
            return Err(invalid("css か adjust が必要です"));
        }
        let length = self.css.chars().count();
        if length > MAX_PROPOSAL_CSS_CHARS {
            return Err(invalid(format!(
                "css が長すぎます（{length} 文字、上限 {MAX_PROPOSAL_CSS_CHARS} 文字）"
            )));
        }
        if self.css.to_ascii_lowercase().contains("@import") {
            return Err(invalid("css に @import は書けません"));
        }
        if self.adjust.len() > MAX_ADJUSTMENTS {
            return Err(invalid(format!("adjust は {MAX_ADJUSTMENTS} 件までです")));
        }
        let mut properties = BTreeSet::new();
        for adjustment in &self.adjust {
            adjustment.check()?;
            if !properties.insert(&adjustment.property) {
                return Err(invalid(format!("{} が 2 回あります", adjustment.property)));
            }
        }
        Ok(())
    }

    pub fn values(&self) -> Vec<f64> {
        self.adjust.iter().map(|adjust| adjust.value).collect()
    }

    /// The style sheet with the adjustable values set to `values`.
    pub fn sheet(&self, values: &[f64]) -> Result<String> {
        let fits = values.len() == self.adjust.len()
            && std::iter::zip(&self.adjust, values).all(|(adjust, value)| adjust.takes(*value));
        if !fits {
            return Err(invalid("調整の値が、案の範囲に合いません"));
        }
        if values.is_empty() {
            return Ok(self.css.clone());
        }
        let set: String = std::iter::zip(&self.adjust, values)
            .map(|(adjust, value)| {
                format!(
                    "  {}: {} !important;\n",
                    adjust.property,
                    adjust.told(*value)
                )
            })
            .collect();
        Ok(format!(":root {{\n{set}}}\n{}", self.css))
    }

    pub fn adjusted(&self, values: &[f64]) -> String {
        let told = std::iter::zip(&self.adjust, values)
            .map(|(adjust, value)| format!("{} {}", adjust.label, adjust.told(*value)));
        told.collect::<Vec<_>>().join("、")
    }

    /// An adjustment that neither the style sheet reads nor the page has.
    pub fn unused_adjustment(&self, changes: &[Change]) -> Option<&Adjustment> {
        self.adjust.iter().find(|adjust| {
            let is_known = changes.iter().any(|c| c.property == adjust.property);
            !is_known && !self.css.contains(adjust.property.as_str())
        })
    }
}

pub fn listed(proposals: &[Proposal]) -> String {
    let lines = (1..)
        .zip(proposals)
        .map(|(number, proposal)| format!("案 {number}: {}", proposal.name));
    lines.collect::<Vec<_>>().join("\n")
}

impl Choice {
    pub fn told(&self, proposals: &[Proposal]) -> String {
        let chosen = self
            .option
            .and_then(|number| Some((number, proposals.get(number.checked_sub(1)?)?)));
        let Some((number, proposal)) = chosen else {
            return "今のままにする".into();
        };
        let adjusted = proposal.adjusted(&self.values);
        let adjusted = match adjusted.is_empty() {
            true => adjusted,
            false => format!("（{adjusted}）"),
        };
        format!("案 {number}「{}」にする{adjusted}", proposal.name)
    }

    pub fn is_the_same_as(&self, option: Option<usize>, values: &[f64]) -> bool {
        self.option == option && (option.is_none() || self.values == values)
    }

    pub fn compare(&self, now: Vec<Option<String>>) -> Comparison {
        let mut comparison = Comparison::default();
        for (change, now) in std::iter::zip(&self.changes, now) {
            if now.as_ref().is_some_and(|now| is_alike(&change.then, now)) {
                comparison.same += 1;
            } else {
                comparison.differing.push(Difference {
                    change: change.clone(),
                    now,
                });
            }
        }
        comparison
    }
}

impl Difference {
    pub fn told(&self) -> String {
        let Change {
            selector,
            pseudo,
            property,
            then,
            ..
        } = &self.change;
        let pseudo = pseudo.as_deref().unwrap_or_default();
        match &self.now {
            Some(now) => format!("{selector}{pseudo} の {property}: 案 {then}、今 {now}"),
            None => format!("{selector}{pseudo} が見つからず、{property} を確かめられません"),
        }
    }
}

/// Lengths that differ by a fraction of a pixel are drawn alike.
fn is_alike(one: &str, other: &str) -> bool {
    if one == other {
        return true;
    }
    let (one, other) = (lengths(one), lengths(other));
    one.0 == other.0
        && one.1.len() == other.1.len()
        && std::iter::zip(one.1, other.1).all(|(one, other)| (one - other).abs() <= EQUAL_WITHIN)
}

/// The text without its lengths in px, and those lengths.
fn lengths(value: &str) -> (String, Vec<f64>) {
    let (mut frame, mut lengths) = (String::new(), Vec::new());
    let mut rest = value;
    while let Some(end) = rest.find("px") {
        let before = &rest[..end];
        let is_a_digit = |c: char| c.is_ascii_digit() || "+-.eE".contains(c);
        let digits = before.trim_end_matches(is_a_digit).len();
        match before[digits..].parse() {
            Ok(length) => {
                frame.push_str(&before[..digits]);
                frame.push('#');
                lengths.push(length);
            }
            Err(_) => frame.push_str(before),
        }
        frame.push_str("px");
        rest = &rest[end + "px".len()..];
    }
    frame.push_str(rest);
    (frame, lengths)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn wide() -> Proposal {
        let json = r##"[{"name": "広く", "css": "#a { padding: var(--p) }",
            "adjust": [{"property": "--p", "label": "余白", "min": 8, "max": 32,
                        "step": 0.1, "unit": "px", "value": 16}]}]"##;
        read(json).unwrap().remove(0)
    }

    #[test]
    fn a_proposal_is_read_with_its_adjustments_and_set_into_its_sheet() {
        let proposal = wide();
        assert_eq!(proposal.values(), [16.0]);
        assert_eq!(
            proposal.sheet(&[20.5]).unwrap(),
            ":root {\n  --p: 20.5px !important;\n}\n#a { padding: var(--p) }"
        );
        for values in [&[][..], &[7.0], &[33.0], &[f64::NAN], &[16.0, 16.0]] {
            assert!(proposal.sheet(values).is_err(), "{values:?}");
        }
        assert_eq!(proposal.adjust[0].nearest(8.0 + 0.1 * 3.0), 8.3);
        assert_eq!(proposal.adjust[0].nearest(99.0), 32.0);
        assert_eq!(proposal.adjusted(&[8.3]), "余白 8.3px");
    }

    #[test]
    fn what_no_page_could_show_is_refused_with_its_reason() {
        let adjust = |fields: &str| {
            format!(r#"[{{"name": "a", "css": "b{{}}", "adjust": [{{{fields}}}]}}]"#)
        };
        let cases = [
            ("{}".to_owned(), "JSON"),
            ("[]".to_owned(), "1〜4 件"),
            (r#"[{"name": "a"}]"#.to_owned(), "css か adjust"),
            (r#"[{"name": " ", "css": "b{}"}]"#.to_owned(), "name"),
            (r#"[{"name": "a", "style": "b{}"}]"#.to_owned(), "style"),
            (
                r#"[{"name": "a", "css": "b{}"}, {"name": "a", "css": "i{}"}]"#.to_owned(),
                "案 2: 名前",
            ),
            (
                r#"[{"name": "a", "css": "@IMPORT url(x)"}]"#.to_owned(),
                "@import",
            ),
            (
                adjust(r#""property": "gap", "min": 0, "max": 9, "value": 1"#),
                "カスタムプロパティ",
            ),
            (
                adjust(r#""property": "--g", "min": 9, "max": 9, "value": 9"#),
                "min < max",
            ),
            (
                adjust(r#""property": "--g", "min": 0, "max": 9, "value": 10"#),
                "min < max",
            ),
            (
                adjust(r#""property": "--g", "min": 0, "max": 9, "value": 1, "unit": "px;}""#),
                "unit",
            ),
        ];
        for (json, reason) in cases {
            let error = read(&json).unwrap_err();
            assert_eq!(error.code, ErrorCode::InvalidRequest);
            assert!(error.message.contains(reason), "{json}: {error}");
        }
    }

    #[test]
    fn a_page_is_compared_with_what_was_chosen() {
        let change = |property: &str, then: &str| Change {
            selector: "#a".into(),
            pseudo: None,
            property: property.into(),
            was: "0px".into(),
            then: then.into(),
        };
        let choice = Choice {
            option: Some(1),
            values: vec![20.0],
            css: String::new(),
            changes: vec![
                change("padding-top", "20px"),
                change("box-shadow", "rgb(1, 2, 3) 0px 2px 4px 0px"),
                change("color", "rgb(1, 2, 3)"),
                change("width", "99.6px"),
                change("height", "10px"),
            ],
            left_out: 0,
            frame: None,
        };
        let now = [
            Some("20.3px"),
            Some("rgb(1, 2, 3) 0px 2px 5px 0px"),
            Some("rgb(1, 2, 4)"),
            Some("100px"),
            None,
        ];
        let compared = choice.compare(now.map(|now| now.map(str::to_owned)).into());
        assert_eq!(compared.same, 2);
        let told: Vec<String> = compared.differing.iter().map(Difference::told).collect();
        assert_eq!(told.len(), 3);
        assert_eq!(told[1], "#a の color: 案 rgb(1, 2, 3)、今 rgb(1, 2, 4)");
        assert!(told[2].contains("見つからず"));
        assert_eq!(choice.told(&[wide()]), "案 1「広く」にする（余白 20px）");
    }
}
