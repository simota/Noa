use serde::{Deserialize, Serialize};

use crate::error::{Error, ErrorCode};
use crate::model::Viewport;
use crate::review::Speaker;
use crate::wire::Button;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Deed {
    Open,
    Reload,
    Back,
    Forward,
    Click { button: Button, count: u32 },
    Enter,
    Choose { option: String },
    Press { key: String, times: u32 },
    Upload { files: usize },
    Drag,
    Drop,
}

impl Deed {
    pub fn begins_a_run(&self) -> bool {
        matches!(self, Deed::Open | Deed::Reload)
    }

    pub fn told(&self) -> String {
        let told = match self {
            Deed::Open => "開く",
            Deed::Reload => "再読み込み",
            Deed::Back => "戻る",
            Deed::Forward => "進む",
            Deed::Click { button, count } => match (button, count) {
                (Button::Left, 0 | 1) => "クリック",
                (Button::Left, 2) => "ダブルクリック",
                (Button::Left, count) => return format!("{count} 回クリック"),
                (Button::Middle, _) => "中クリック",
                (Button::Right, _) => "右クリック",
            },
            Deed::Enter => "入力",
            Deed::Choose { option } => return format!("「{option}」を選ぶ"),
            Deed::Press { key, times: 1 } => return format!("{key} キー"),
            Deed::Press { key, times } => return format!("{key} キー ×{times}"),
            Deed::Upload { files } => return format!("ファイル {files} 件を渡す"),
            Deed::Drag => "ドラッグ",
            Deed::Drop => "ドロップ",
        };
        told.to_owned()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Obstacle {
    Secret,
    Frame,
    ShadowRoot,
    Gesture,
    Value,
    Key,
    Modifiers,
    TooLong,
    Files,
}

impl Obstacle {
    pub fn told(self) -> &'static str {
        match self {
            Obstacle::Secret => "パスワードなどの入力は記録しないため、人が入力してください",
            Obstacle::Frame => "フレームの中の操作は、たどれません",
            Obstacle::ShadowRoot => "Shadow DOM の中の操作は、たどれません",
            Obstacle::Gesture => "ドラッグやドロップは、たどれません",
            Obstacle::Value => "日付、色、スライダー、複数選択などの値は、たどれません",
            Obstacle::Key => "このキーは、たどれません",
            Obstacle::Modifiers => "修飾キーを押しながらのクリックは、たどれません",
            Obstacle::TooLong => "入力が長すぎるため、たどれません",
            Obstacle::Files => "渡したファイルが分からないため、たどれません",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct StepElement {
    pub role: String,
    pub name: String,
    pub tag: String,
    pub selector: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct StepOutcome {
    pub errors: usize,
    pub failed_requests: usize,
    pub led_to: Option<String>,
}

impl StepOutcome {
    pub fn has_failures(&self) -> bool {
        self.errors > 0 || self.failed_requests > 0
    }

    pub fn told(&self) -> String {
        let counts = [
            ("エラー", self.errors),
            ("失敗した通信", self.failed_requests),
        ];
        let told: Vec<String> = counts
            .iter()
            .filter(|(_, count)| *count > 0)
            .map(|(what, count)| format!("{what} {count} 件"))
            .collect();
        told.join("、")
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Step {
    pub seq: u64,
    pub by: Speaker,
    pub deed: Deed,
    pub element: Option<StepElement>,
    pub url: String,
    pub viewport: Viewport,
    pub outcome: StepOutcome,
    pub obstacle: Option<Obstacle>,
}

impl Step {
    pub fn target(&self) -> String {
        match &self.element {
            None if self.deed.begins_a_run() => self.url.clone(),
            None => String::new(),
            Some(element) if element.name.is_empty() => element.selector.clone(),
            Some(element) => element.name.clone(),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Span {
    pub from: u64,
    pub to: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReplayState {
    Running,
    Done,
    Stopped {
        at: u64,
        go_on_from: Option<u64>,
        reason: Error,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Replayed {
    pub seq: u64,
    pub before: StepOutcome,
    pub now: StepOutcome,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Replay {
    pub number: u64,
    pub by: Speaker,
    pub span: Span,
    pub state: ReplayState,
    pub steps: Vec<Replayed>,
}

impl Replay {
    pub fn totals(&self) -> [StepOutcome; 2] {
        let sum = |of: fn(&Replayed) -> &StepOutcome| StepOutcome {
            errors: self.steps.iter().map(|step| of(step).errors).sum(),
            failed_requests: self.steps.iter().map(|step| of(step).failed_requests).sum(),
            led_to: None,
        };
        [sum(|step| &step.before), sum(|step| &step.now)]
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Steps {
    pub steps: Vec<Step>,
    pub run: Option<Span>,
    pub replay: Option<Replay>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct StepsGlance {
    pub revision: u64,
    pub replaying: Option<Progress>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Progress {
    pub done: usize,
    pub of: usize,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Trail {
    pub tab: u64,
    pub span: Span,
    pub steps: Vec<Step>,
}

pub fn run_of(steps: &[Step]) -> Option<Span> {
    let last = steps.iter().rposition(|step| !step.deed.begins_a_run())?;
    let first = steps[..last]
        .iter()
        .rposition(|step| step.deed.begins_a_run())?;
    Some(Span {
        from: steps[first].seq,
        to: steps[last].seq,
    })
}

pub fn chosen(steps: &[Step], from: Option<u64>, to: Option<u64>) -> Result<Span, Error> {
    let refused = |code, message: String| Err(Error::new(code, message));
    let Some(from) = from else {
        let Some(run) = run_of(steps) else {
            let message = if steps.is_empty() {
                "たどれる手順がまだありません"
            } else {
                "ページを開いたところからの手順が残っていません。from で始まりを指定してください"
            };
            return refused(ErrorCode::NotFound, message.into());
        };
        return chosen(steps, Some(run.from), Some(to.unwrap_or(run.to)));
    };
    let place = |seq: u64| steps.iter().position(|step| step.seq == seq);
    let missing = |seq| {
        refused(
            ErrorCode::NotFound,
            format!("手順 {seq} はありません。一覧で番号を確認してください"),
        )
    };
    let Some(first) = place(from) else {
        return missing(from);
    };
    let to = to.unwrap_or_else(|| {
        let rest = steps[first + 1..].iter();
        let run = rest.take_while(|step| !step.deed.begins_a_run());
        run.last().map_or(from, |step| step.seq)
    });
    match place(to) {
        None => missing(to),
        Some(last) if last < first => refused(
            ErrorCode::InvalidRequest,
            format!("終わりの手順 {to} が、始まりの手順 {from} より前です"),
        ),
        Some(_) => Ok(Span { from, to }),
    }
}
