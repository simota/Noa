use std::borrow::Cow;

use noa_gpui_core::widgets::{
    Container, ControlSize, RowSelectionChanged, TableColumn, Tone, Truncation,
};
use noa_gpui_core::{Message, UiTree, WidgetId};
use noa_gpui_text::TextStore;
use web_preview::review::Speaker;
use web_preview::steps::{Replay, ReplayState, Replayed, Step, StepOutcome, Steps};
use web_preview::wire::Request;

use super::debug::{Entry, Log, typed, wanted};
use super::feedback::{actions, group, pressed, set_label};
use super::panel::{Action, Mode, Panel, UiState};
use crate::appearance::{font, space};
use crate::chrome::emphasis::{Emphasis, button};
use crate::chrome::text::Text;

const NAME: &str = "操作の手順";
const FEWEST_TO_FILTER: usize = 10;
const FINE: &str = "問題なし";

#[derive(Clone, Debug, PartialEq)]
struct Row {
    step: Step,
    replayed: Option<Replayed>,
    is_where_it_stopped: bool,
}

fn rows_of(steps: &Steps) -> Vec<Row> {
    let replay = steps.replay.as_ref();
    let stopped_at = replay.and_then(|replay| match replay.state {
        ReplayState::Stopped { at, .. } => Some(at),
        _ => None,
    });
    let row = |step: &Step| Row {
        replayed: replay
            .and_then(|replay| replay.steps.iter().find(|done| done.seq == step.seq))
            .cloned(),
        is_where_it_stopped: stopped_at == Some(step.seq),
        step: step.clone(),
    };
    steps.steps.iter().map(row).collect()
}

fn named(by: Speaker) -> &'static str {
    match by {
        Speaker::Person => "人",
        Speaker::Agent => "エージェント",
    }
}

fn told(outcome: &StepOutcome) -> String {
    match outcome.has_failures() {
        true => outcome.told(),
        false => FINE.into(),
    }
}

fn compared(before: &StepOutcome, now: &StepOutcome) -> String {
    match (told(before), told(now)) {
        (before, now) if before == now => format!("前と同じ（{now}）"),
        (before, now) => format!("{before} → {now}"),
    }
}

impl Row {
    fn latest(&self) -> &StepOutcome {
        let replayed = self.replayed.as_ref().map(|done| &done.now);
        replayed.unwrap_or(&self.step.outcome)
    }
}

impl Entry for Row {
    type Filter = Option<String>;

    const EMPTY: &'static str =
        "ページをクリックしたり入力したりすると、人とエージェントの操作がここに並びます";
    const DETAIL_HEIGHT: f32 = 130.0;

    fn columns() -> Vec<TableColumn> {
        vec![
            TableColumn::new("番号", font(58.0)),
            TableColumn::new("操作", font(150.0))
                .flex(1.0)
                .truncation(Truncation::Tail),
        ]
    }

    fn seq(&self) -> u64 {
        self.step.seq
    }

    fn passes(&self, filter: &Option<String>) -> bool {
        filter.as_ref().is_none_or(|text| {
            let text = text.to_lowercase();
            self.detail().to_lowercase().contains(&text)
        })
    }

    fn cell(&self, column: usize) -> Cow<'_, str> {
        match column {
            0 => self.step.seq.to_string().into(),
            _ => match self.step.target() {
                target if target.is_empty() => self.step.deed.told().into(),
                target => format!("{} — {target}", self.step.deed.told()).into(),
            },
        }
    }

    fn beneath(&self, column: usize) -> Option<String> {
        let by = named(self.step.by);
        let what = match &self.replayed {
            _ if self.is_where_it_stopped => "ここで止まりました".into(),
            Some(done) if done.before.told() != done.now.told() => {
                compared(&done.before, &done.now)
            }
            _ if self.latest().has_failures() => self.latest().told(),
            _ if self.step.obstacle.is_some() => "たどれません".into(),
            _ => return (column == 1).then(|| by.to_owned()),
        };
        (column == 1).then(|| format!("{by} · {what}"))
    }

    fn tone(&self) -> Option<Tone> {
        if self.latest().has_failures() {
            Some(Tone::Critical)
        } else if self.is_where_it_stopped || self.step.obstacle.is_some() {
            Some(Tone::Warning)
        } else {
            self.replayed.as_ref().map(|_| Tone::Success)
        }
    }

    fn detail(&self) -> String {
        let step = &self.step;
        let mut detail = format!(
            "{}. {}\n\nした人: {}",
            step.seq,
            step.deed.told(),
            named(step.by)
        );
        let mut line = |what: &str, value: &str| {
            if !value.is_empty() {
                detail.push_str(&format!("\n{what}: {value}"));
            }
        };
        if let Some(element) = &step.element {
            line("相手", &format!("{} {}", element.role, element.name));
            line("セレクター", &element.selector);
        }
        line("ページ", &step.url);
        line("移動先", step.outcome.led_to.as_deref().unwrap_or_default());
        line("そのときの結果", &told(&step.outcome));
        if let Some(done) = &self.replayed {
            line("たどった結果", &compared(&done.before, &done.now));
        }
        line(
            "たどれない理由",
            step.obstacle.map_or("", |obstacle| obstacle.told()),
        );
        detail
    }
}

fn summary(replay: &Replay) -> String {
    match &replay.state {
        ReplayState::Running => format!(
            "{}が手順 {}〜{} をたどっています",
            named(replay.by),
            replay.span.from,
            replay.span.to
        ),
        ReplayState::Done => {
            let [before, now] = replay.totals();
            format!(
                "手順 {}〜{} をたどりました: {}",
                replay.span.from,
                replay.span.to,
                compared(&before, &now)
            )
        }
        ReplayState::Stopped {
            at,
            go_on_from,
            reason,
        } => {
            let next = match go_on_from {
                Some(_) => "。済ませてから「続きから」を押してください",
                None => "",
            };
            format!("手順 {at} で止まりました: {}{next}", reason.message)
        }
    }
}

fn go_on_from(steps: &Steps) -> Option<u64> {
    match steps.replay.as_ref()?.state {
        ReplayState::Stopped { go_on_from, .. } => go_on_from,
        _ => None,
    }
}

fn is_running(steps: &Steps) -> bool {
    let replay = steps.replay.as_ref();
    replay.is_some_and(|replay| replay.state == ReplayState::Running)
}

pub(crate) struct StepsPanel {
    summary: WidgetId,
    replay: WidgetId,
    go_on: WidgetId,
    stop: WidgetId,
    clear: WidgetId,
    log: Log<Row>,
    is_filtered: bool,
    shown: Option<(Steps, bool)>,
}

impl Panel for StepsPanel {
    fn build(tree: &mut UiTree, parent: WidgetId, _state: &UiState) -> Self {
        let root = tree.insert(
            Some(parent),
            Container::column()
                .padding(space(12.0))
                .gap(space(10.0))
                .grow(1.0)
                .clip(true),
        );
        let section = tree.insert(Some(root), group());
        let summary = tree.insert(Some(section), Text::Body.label("").wrap(true));
        let row = tree.insert(Some(section), actions());
        let mut small = |label: &str, emphasis| {
            let button = button(label, emphasis).control_size(ControlSize::Small);
            tree.insert(Some(row), button)
        };
        let go_on = small("続きから", Emphasis::Primary);
        let replay = small("もう一度たどる", Emphasis::Normal);
        let stop = small("止める", Emphasis::Normal);
        let clear = small("消去", Emphasis::Quiet);
        tree.set_accessible_label(clear, "操作の手順を消去");
        let log = Log::build(tree, root, NAME);
        Self {
            summary,
            replay,
            go_on,
            stop,
            clear,
            log,
            is_filtered: false,
            shown: None,
        }
    }

    fn sync(&mut self, tree: &mut UiTree, _text: &mut TextStore, state: &UiState) {
        let steps = &state.steps;
        self.log.sync(tree, &rows_of(steps));
        let is_short = steps.steps.len() < FEWEST_TO_FILTER && !self.is_filtered;
        tree.set_hidden(self.log.controls, is_short);
        let can_act = state.lost.is_none() && state.mode == Mode::Browse;
        let shown = (steps.clone(), can_act);
        if self.shown.as_ref() == Some(&shown) {
            return;
        }
        self.shown = Some(shown);
        let runs = is_running(steps);
        let told = steps.replay.as_ref().map(summary).unwrap_or_default();
        tree.set_hidden(self.summary, told.is_empty());
        set_label(tree, self.summary, told);
        tree.set_hidden(self.go_on, go_on_from(steps).is_none());
        tree.set_hidden(self.replay, runs);
        tree.set_hidden(self.stop, !runs);
        tree.set_enabled(self.go_on, can_act);
        tree.set_enabled(self.replay, can_act && steps.run.is_some());
        tree.set_enabled(self.stop, state.lost.is_none());
        tree.set_enabled(self.clear, can_act && !runs && !steps.steps.is_empty());
    }

    fn handle(&mut self, message: &Message, tree: &mut UiTree, state: &UiState) -> Vec<Action> {
        let replay = |from| Request::StepsReplay { from, to: None };
        let request = if pressed(message, self.replay) {
            replay(None)
        } else if pressed(message, self.go_on) {
            replay(go_on_from(&state.steps))
        } else if pressed(message, self.stop) {
            Request::StepsStop
        } else if pressed(message, self.clear) {
            Request::StepsClear
        } else if pressed(message, self.log.unfilter) {
            self.is_filtered = false;
            self.log.unfilter(tree);
            return Vec::new();
        } else {
            if message.source == self.log.table
                && message.downcast_ref::<RowSelectionChanged>().is_some()
            {
                self.log.on_selection(tree);
            } else if message.source == self.log.search
                && let Some(text) = typed(message)
            {
                let text = wanted(text);
                self.is_filtered = text.is_some();
                self.log.filter_by(|filter| *filter = text);
            }
            return Vec::new();
        };
        vec![Action::Request(request)]
    }
}

#[cfg(test)]
mod tests {
    use noa_gpui_core::widgets::{Label, TableView};
    use noa_gpui_core::{Event, Key};
    use noa_gpui_platform::Screen;
    use noa_gpui_scene::Size;

    use super::super::{Demo, WebPreview};
    use super::*;

    struct Bench {
        screen: WebPreview,
        text: TextStore,
    }

    impl Bench {
        fn with(change: impl FnOnce(&mut Steps)) -> Self {
            let mut screen = WebPreview::demo(Demo::Steps);
            change(&mut screen.state.steps);
            let mut bench = Self {
                screen,
                text: TextStore::new(Default::default()),
            };
            bench.draw();
            bench
        }

        fn draw(&mut self) {
            self.screen.sync(&mut self.text);
            let size = Size::new(1280.0, 860.0);
            self.screen.prepare(size, &mut self.text);
        }

        fn panel(&self) -> &StepsPanel {
            &self.screen.panels.steps
        }

        fn shown(&self) -> [bool; 3] {
            let panel = self.panel();
            [panel.go_on, panel.replay, panel.stop].map(|id| !self.screen.tree.is_hidden(id))
        }

        fn press(&mut self, button: WidgetId) -> Vec<Request> {
            self.screen.tree.set_focus(Some(button));
            let event = Event::KeyDown {
                key: Key::Space,
                modifiers: Default::default(),
            };
            self.screen.tree.dispatch(event, &mut self.text);
            let mut requests = Vec::new();
            for message in self.screen.tree.take_messages() {
                let WebPreview {
                    panels,
                    tree,
                    state,
                    ..
                } = &mut self.screen;
                for action in panels.steps.handle(&message, tree, state) {
                    requests.extend(action.asked().cloned());
                }
            }
            requests
        }

        fn told(&self) -> &str {
            let summary = self.panel().summary;
            self.screen.tree.get::<Label>(summary).unwrap().text()
        }
    }

    fn replay_as(state: ReplayState) -> impl FnOnce(&mut Steps) {
        move |steps| steps.replay.as_mut().unwrap().state = state
    }

    #[test]
    fn a_replay_that_stopped_is_told_and_goes_on_from_the_next_step() {
        let mut bench = Bench::with(|_| {});
        assert_eq!(bench.shown(), [true, true, false]);
        assert!(bench.told().starts_with("手順 5 で止まりました"));
        let (go_on, replay) = (bench.panel().go_on, bench.panel().replay);
        let from = |from| Request::StepsReplay { from, to: None };
        assert_eq!(bench.press(go_on), [from(Some(6))]);
        assert_eq!(bench.press(replay), [from(None)]);
    }

    #[test]
    fn a_running_replay_can_only_be_stopped() {
        let mut bench = Bench::with(replay_as(ReplayState::Running));
        assert_eq!(bench.shown(), [false, false, true]);
        let (stop, clear) = (bench.panel().stop, bench.panel().clear);
        assert_eq!(bench.press(clear), []);
        assert_eq!(bench.press(stop), [Request::StepsStop]);
    }

    #[test]
    fn a_whole_replay_compares_before_with_now() {
        let bench = Bench::with(replay_as(ReplayState::Done));
        let told = "手順 1〜6 をたどりました: エラー 1 件、失敗した通信 1 件 → 問題なし";
        assert_eq!(bench.told(), told);
        assert_eq!(bench.shown(), [false, true, false]);
    }

    #[test]
    fn a_failure_that_came_with_a_replay_is_marked_as_one() {
        let bench = Bench::with(|steps| {
            steps.replay.as_mut().unwrap().steps[1].now.errors = 2;
        });
        let row = &rows_of(&bench.screen.state.steps)[1];
        assert_eq!(row.tone(), Some(Tone::Critical));
        assert_eq!(row.beneath(1).unwrap(), "人 · 問題なし → エラー 2 件");
    }

    #[test]
    fn nothing_can_be_replayed_or_cleared_before_the_first_step_or_while_annotating() {
        let mut bench = Bench::with(|steps| *steps = Steps::default());
        let (replay, clear) = (bench.panel().replay, bench.panel().clear);
        assert_eq!(bench.press(replay), []);
        assert_eq!(bench.press(clear), []);
        let mut bench = Bench::with(|_| {});
        bench.screen.state.mode = Mode::Annotate;
        bench.draw();
        assert_eq!(bench.press(bench.panel().go_on), []);
    }

    #[test]
    fn a_step_tells_everything_known_about_it() {
        let bench = Bench::with(|_| {});
        let rows = rows_of(&bench.screen.state.steps);
        let detail = rows[4].detail();
        for told in [
            "した人: 人",
            "セレクター: #pass",
            "たどれない理由: パスワード",
        ] {
            assert!(detail.contains(told), "{told} in {detail}");
        }
        assert!(rows[4].passes(&Some("#PASS".into())));
        assert!(!rows[3].passes(&Some("#pass".into())));
        let table = bench.panel().log.table;
        let table = bench.screen.tree.get::<TableView>(table).unwrap();
        assert_eq!(table.row_count(), 6);
    }
}
