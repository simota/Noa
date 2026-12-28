use std::collections::HashMap;

use noa_gpui_core::widgets::{
    Button, ControlSize, SegmentMode, SegmentStyle, SegmentedControl, SelectionChanged, Slider,
    ValueChanged,
};
use noa_gpui_core::{Message, UiTree, WidgetId};
use noa_gpui_text::TextStore;
use web_preview::limits::MAX_COMMENT_CHARS;
use web_preview::model::Annotation;
use web_preview::proposal::{Adjustment, Trial};
use web_preview::wire::Request;

use super::feedback::{actions, group, pressed, select_segment, set_label};
use super::panel::{Action, Mode, UiState};
use crate::appearance::space;
use crate::chrome::controls::control_size;
use crate::chrome::emphasis::{Emphasis, button};
use crate::chrome::text::Text;

const SLIDER_LENGTH: f32 = 190.0;
const AS_IT_IS: &str = "今のまま";

struct Knob {
    slider: WidgetId,
    told: WidgetId,
    adjustment: Adjustment,
}

struct Shown {
    /// The annotation, its change and the proposal whose knobs are shown.
    of: (u64, u64, Option<usize>),
    options: WidgetId,
    knobs: Vec<Knob>,
}

/// The proposals of an agent, which the person tries on the live page and chooses from.
pub(super) struct Ways {
    section: WidgetId,
    choices: WidgetId,
    name: WidgetId,
    knobs: WidgetId,
    choose: WidgetId,
    keep: WidgetId,
    note: WidgetId,
    shown: Option<Shown>,
    tuned: HashMap<(u64, u64, usize), Vec<f64>>,
}

fn on_trial(state: &UiState, annotation: &Annotation) -> Option<Trial> {
    let trial = state.trial().cloned();
    trial.filter(|trial| trial.annotation == annotation.id)
}

impl Ways {
    #[cfg(test)]
    pub fn section(&self) -> WidgetId {
        self.section
    }

    #[cfg(test)]
    pub fn options(&self) -> WidgetId {
        self.shown.as_ref().unwrap().options
    }

    #[cfg(test)]
    pub fn sliders(&self) -> Vec<WidgetId> {
        let knobs = self.shown.iter().flat_map(|shown| &shown.knobs);
        knobs.map(|knob| knob.slider).collect()
    }

    #[cfg(test)]
    pub fn buttons(&self) -> [WidgetId; 2] {
        [self.choose, self.keep]
    }

    /// The proposals in `parent`, and the buttons that settle them at the start of `buttons`.
    pub fn build(tree: &mut UiTree, parent: WidgetId, buttons: WidgetId) -> Self {
        let section = tree.insert(Some(parent), group());
        let choices = tree.insert(Some(section), actions());
        let name = tree.insert(Some(section), Text::Body.label("").wrap(true));
        let knobs = tree.insert(Some(section), group());
        let choose = tree.insert(Some(buttons), button("", Emphasis::Primary));
        let keep = format!("{AS_IT_IS}にする");
        let keep = tree.insert(Some(buttons), button(keep, Emphasis::Normal));
        let note = tree.insert(Some(section), Text::Note.label("").wrap(true));
        Self {
            section,
            choices,
            name,
            knobs,
            choose,
            keep,
            note,
            shown: None,
            tuned: HashMap::new(),
        }
    }

    fn forget_what_is_settled(&mut self, state: &UiState) {
        self.tuned.retain(|(id, changed, _), _| {
            let mut annotations = state.feedback.annotations.iter();
            annotations.any(|a| (a.id, a.review.changed) == (*id, *changed))
        });
    }

    pub fn sync(
        &mut self,
        tree: &mut UiTree,
        text: &mut TextStore,
        state: &UiState,
        annotation: &Annotation,
        words: usize,
    ) {
        self.forget_what_is_settled(state);
        let offered = annotation.review.offered();
        tree.set_hidden(self.section, offered.is_empty());
        if offered.is_empty() {
            tree.set_hidden(self.choose, true);
            tree.set_hidden(self.keep, true);
            return;
        }
        let trial = on_trial(state, annotation);
        let option = trial.as_ref().map(|trial| trial.option);
        let of = (annotation.id, annotation.review.changed, option);
        if self.shown.as_ref().is_none_or(|shown| shown.of != of) {
            self.show(tree, text, annotation, of);
        }
        let browses = state.mode == Mode::Browse;
        let proposal = option.and_then(|option| offered.get(option.checked_sub(1)?));
        let name = match proposal {
            Some(proposal) => proposal.name.clone(),
            None => format!(
                "{} 件の案があります。選ぶと、このページにその場で当てます",
                offered.len()
            ),
        };
        set_label(tree, self.name, name);
        if let Some(shown) = &self.shown {
            tree.set_enabled(shown.options, browses);
            select_segment(tree, shown.options, option.unwrap_or(0));
            let values = trial.map(|trial| trial.values).unwrap_or_default();
            for (knob, value) in shown.knobs.iter().zip(values) {
                tree.set_enabled(knob.slider, browses);
                tree.update::<Slider, _>(knob.slider, |slider, cx| slider.set_value(cx, value));
                let Adjustment { label, .. } = &knob.adjustment;
                let told = format!("{label}: {}", knob.adjustment.told(value));
                set_label(tree, knob.told, told);
            }
        }
        let may_choose = browses && words <= MAX_COMMENT_CHARS;
        for (button, is_shown) in [
            (self.choose, option.is_some()),
            (self.keep, option.is_none()),
        ] {
            tree.set_hidden(button, !is_shown);
            tree.set_enabled(button, may_choose);
        }
        if let Some(option) = option {
            tree.update::<Button, _>(self.choose, |button, cx| {
                button.set_label(cx, format!("案 {option} にする"));
            });
        }
        let note = match (browses, option) {
            (false, _) => "注釈モードを終えると、案を試せます",
            (true, Some(_)) => {
                "ソースはまだ変わっていません。決めると、この見た目をエージェントが実装します"
            }
            (true, None) => "",
        };
        tree.set_hidden(self.note, note.is_empty());
        set_label(tree, self.note, note);
    }

    fn show(
        &mut self,
        tree: &mut UiTree,
        text: &mut TextStore,
        annotation: &Annotation,
        of: (u64, u64, Option<usize>),
    ) {
        let offered = annotation.review.offered();
        let is_of = |shown: &Shown| (shown.of.0, shown.of.1) == (of.0, of.1);
        let kept = self.shown.take().filter(is_of);
        let options = match kept {
            Some(shown) => shown.options,
            None => {
                for child in tree.children(self.choices).to_vec() {
                    tree.remove(child, text);
                }
                let numbered = (1..=offered.len()).map(|number| format!("案 {number}"));
                let labels = [AS_IT_IS.to_owned()].into_iter().chain(numbered);
                let control = SegmentedControl::new(labels, SegmentMode::SelectOne)
                    .style(SegmentStyle::Underline)
                    .control_size(control_size(ControlSize::Small))
                    .with_selected(&[0]);
                let control = tree.insert(Some(self.choices), control);
                tree.set_accessible_label(control, "ページで試す案");
                control
            }
        };
        for child in tree.children(self.knobs).to_vec() {
            tree.remove(child, text);
        }
        let proposal = of.2.and_then(|option| offered.get(option.checked_sub(1)?));
        let adjust = proposal.map_or(&[][..], |proposal| &proposal.adjust);
        let knobs: Vec<Knob> = adjust
            .iter()
            .map(|adjustment| {
                let row = tree.insert(Some(self.knobs), group());
                let told = tree.insert(Some(row), Text::Note.label("").wrap(true));
                let Adjustment { min, max, step, .. } = *adjustment;
                let slider = Slider::new(min, max, adjustment.value)
                    .step(step)
                    .length(space(SLIDER_LENGTH))
                    .control_size(control_size(ControlSize::Small));
                let slider = tree.insert(Some(row), slider);
                tree.set_accessible_label(slider, &adjustment.label);
                Knob {
                    slider,
                    told,
                    adjustment: adjustment.clone(),
                }
            })
            .collect();
        tree.set_hidden(self.knobs, knobs.is_empty());
        self.shown = Some(Shown { of, options, knobs });
    }

    fn values(&self, annotation: &Annotation, option: usize) -> Option<Vec<f64>> {
        let key = (annotation.id, annotation.review.changed, option);
        let proposal = annotation.review.offered().get(option.checked_sub(1)?)?;
        let tuned = self.tuned.get(&key).cloned();
        Some(tuned.unwrap_or_else(|| proposal.values()))
    }

    pub fn handle(
        &mut self,
        message: &Message,
        state: &UiState,
        annotation: &Annotation,
        words: &str,
    ) -> Vec<Action> {
        let Some(shown) = &self.shown else {
            return Vec::new();
        };
        let id = annotation.id;
        if message.source == shown.options
            && let Some(SelectionChanged(chosen)) = message.downcast_ref::<SelectionChanged>()
        {
            let values = self.values(annotation, *chosen);
            let trial = values.map(|values| Trial {
                annotation: id,
                option: *chosen,
                values,
            });
            return vec![Action::Show(None), Action::Try(trial)];
        }
        let trial = on_trial(state, annotation);
        if let Some(ValueChanged(value)) = message.downcast_ref::<ValueChanged>()
            && let Some(place) = shown.knobs.iter().position(|k| k.slider == message.source)
            && let Some(mut trial) = trial
        {
            if let Some(tuned) = trial.values.get_mut(place) {
                *tuned = shown.knobs[place].adjustment.nearest(*value);
            }
            let key = (id, annotation.review.changed, trial.option);
            self.tuned.insert(key, trial.values.clone());
            return vec![Action::Show(None), Action::Try(Some(trial))];
        }
        if pressed(message, self.choose) || pressed(message, self.keep) {
            let (option, values) = match trial {
                Some(trial) => (Some(trial.option), trial.values),
                None => (None, Vec::new()),
            };
            return vec![Action::Request(Request::FeedbackChoose {
                seen: annotation.seen(),
                option,
                values,
                words: words.to_owned(),
            })];
        }
        Vec::new()
    }
}
