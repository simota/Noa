//! The one key router: every key and text event the dashboard sees goes
//! through `route` before the tree, so a focused filter field types digits
//! instead of switching the list's scope, and the help overlay keeps keys from the
//! screen below. `BINDINGS` is also what the help lists.

use noa_gpui_core::{Event, Key, Modifiers};

use crate::fleet::Scope;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Mode {
    /// Nothing typed into: keys move the selection and switch the scope.
    Browse,
    /// The filter field has the focus: keys not bound here edit it.
    Filter,
    /// The drawer's send field has the focus: Enter sends, Esc leaves it.
    Send,
    /// Enter edits a multi-line draft; Command+Enter explicitly sends it.
    Multiline,
    /// The help overlay is open: keys not bound here are swallowed.
    Help,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Trigger {
    /// A key with no modifier held (`Key::Char` is lowercase).
    Key(Key),
    /// Committed text, whatever the modifiers (`?` needs shift).
    Text(&'static str),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Action {
    Next,
    Prev,
    NextWaiting,
    Open,
    ToggleDetail,
    StartSend,
    SubmitSend,
    CancelSend,
    ClosePane,
    CloseEnded,
    ViewDiff,
    CycleGrouping,
    NextTab,
    StartFilter,
    Back,
    SetScope(Scope),
    OpenHelp,
    ClearFilter,
    CommitFilter,
    CloseHelp,
    /// Moves the help's list of keys (it scrolls when the window is too
    /// short for it).
    ScrollHelp(HelpScroll),
}

/// How far a key moves the help's list.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum HelpScroll {
    LineUp,
    LineDown,
    PageUp,
    PageDown,
    Start,
    End,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Binding {
    pub(super) mode: Mode,
    pub(super) trigger: Trigger,
    /// The keycaps the help shows for this trigger.
    pub(super) keys: &'static [&'static str],
    pub(super) action: Action,
    pub(super) title: &'static str,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Route {
    Act(Action),
    /// Nobody gets the event.
    Swallow,
    /// The tree gets the event as usual.
    Tree,
}

const fn bind(
    mode: Mode,
    trigger: Trigger,
    keys: &'static [&'static str],
    action: Action,
    title: &'static str,
) -> Binding {
    Binding {
        mode,
        trigger,
        keys,
        action,
        title,
    }
}

use Action::*;
use Mode::{Browse, Filter, Help};
use Trigger::{Key as K, Text as T};

const NEXT: &str = "次のワーカーを選ぶ";
const PREV: &str = "前のワーカーを選ぶ";
const MOVE: &str = "入力したまま選択を動かす";
const CLOSE_HELP: &str = "ヘルプを閉じる";
const HELP_LINE: &str = "ヘルプを 1 行ずつ送る";
const HELP_PAGE: &str = "ヘルプを 1 画面ずつ送る";
const HELP_ENDS: &str = "ヘルプの先頭・末尾へ";
/// The three scope keys share one help row (one keycap, 1–3), so every row
/// fits the smallest window. 4 and 5 are bound to nothing.
const SCOPES: &str = "表示の切替（現在・要対応・終了）";

/// `/`'s row: `state:要対応` is the list's 要対応 (approval, input,
/// failure); `need:any` also takes notices and quiet panes.
pub(super) const FILTER: &str = "絞り込む（state:要対応 = 承認・入力・失敗 / need:any = 通知・出力なしも含む / parent: / -否定）";

pub(super) const BINDINGS: &[Binding] = &[
    bind(Browse, K(Key::Char('j')), &["J"], Next, NEXT),
    bind(Browse, K(Key::ArrowDown), &["↓"], Next, NEXT),
    bind(Browse, K(Key::Char('k')), &["K"], Prev, PREV),
    bind(Browse, K(Key::ArrowUp), &["↑"], Prev, PREV),
    bind(
        Browse,
        K(Key::Char('n')),
        &["N"],
        NextWaiting,
        "次の要対応ワーカーを選ぶ（一覧の順）",
    ),
    bind(
        Browse,
        K(Key::Enter),
        &["↩"],
        Open,
        "選んだワーカーのペインへ移動",
    ),
    bind(
        Browse,
        K(Key::Space),
        &["Space"],
        ToggleDetail,
        "選んだワーカーの詳細を開く・閉じる",
    ),
    // On its text, as / is: the key's `Text("s")` is then taken here,
    // not typed into the field this focuses.
    bind(
        Browse,
        T("s"),
        &["S"],
        StartSend,
        "選んだワーカーへメッセージ送信",
    ),
    bind(
        Browse,
        K(Key::Char('x')),
        &["X"],
        ClosePane,
        "選んだワーカーのペインを終了（「本当にペインを終了」で確定）",
    ),
    // On its text, as S is: Shift+X is the key `x` with Shift held, which
    // no `Key` binding takes, then the text "X".
    bind(
        Browse,
        T("X"),
        &["⇧X"],
        CloseEnded,
        "「終了」一覧の完了したペインをまとめて終了（2 回で確認）",
    ),
    bind(
        Browse,
        K(Key::Char('d')),
        &["D"],
        ViewDiff,
        "選んだワーカーの作業ツリーを Repo Browser で開く（差分を見る）",
    ),
    bind(
        Browse,
        K(Key::Char('g')),
        &["G"],
        CycleGrouping,
        "グループを切り替え（タイムラインの並び）",
    ),
    bind(
        Browse,
        K(Key::Char('t')),
        &["T"],
        NextTab,
        "タブを切り替え（一覧 / 統計 / マップ / タイムライン）",
    ),
    bind(Browse, T("/"), &["/"], StartFilter, FILTER),
    bind(
        Browse,
        K(Key::Escape),
        &["Esc"],
        Back,
        "詳細を閉じる → 絞り込みを消す → 選択を外す",
    ),
    bind(
        Browse,
        K(Key::Char('1')),
        &["1–3"],
        SetScope(Scope::Current),
        SCOPES,
    ),
    bind(
        Browse,
        K(Key::Char('2')),
        &[],
        SetScope(Scope::Attention),
        SCOPES,
    ),
    bind(
        Browse,
        K(Key::Char('3')),
        &[],
        SetScope(Scope::Ended),
        SCOPES,
    ),
    bind(Browse, T("?"), &["?"], OpenHelp, "このヘルプ"),
    bind(
        Filter,
        K(Key::Escape),
        &["Esc"],
        ClearFilter,
        "絞り込みを消して入力を終える",
    ),
    bind(
        Filter,
        K(Key::Enter),
        &["↩"],
        CommitFilter,
        "絞り込みを残して入力を終える",
    ),
    bind(Filter, K(Key::ArrowDown), &["↓"], Next, MOVE),
    bind(Filter, K(Key::ArrowUp), &["↑"], Prev, MOVE),
    bind(Help, K(Key::Escape), &["Esc"], CloseHelp, CLOSE_HELP),
    bind(Help, T("?"), &["?"], CloseHelp, CLOSE_HELP),
    bind(
        Help,
        K(Key::ArrowUp),
        &["↑"],
        ScrollHelp(HelpScroll::LineUp),
        HELP_LINE,
    ),
    bind(
        Help,
        K(Key::ArrowDown),
        &["↓"],
        ScrollHelp(HelpScroll::LineDown),
        HELP_LINE,
    ),
    bind(
        Help,
        K(Key::PageUp),
        &["PgUp"],
        ScrollHelp(HelpScroll::PageUp),
        HELP_PAGE,
    ),
    bind(
        Help,
        K(Key::PageDown),
        &["PgDn"],
        ScrollHelp(HelpScroll::PageDown),
        HELP_PAGE,
    ),
    bind(
        Help,
        K(Key::Home),
        &["Home"],
        ScrollHelp(HelpScroll::Start),
        HELP_ENDS,
    ),
    bind(
        Help,
        K(Key::End),
        &["End"],
        ScrollHelp(HelpScroll::End),
        HELP_ENDS,
    ),
];

/// No modifier held: `Modifiers::default()` and `Modifiers::on_apple()` both
/// qualify (the latter only says which key is the command key).
fn plain(modifiers: &Modifiers) -> bool {
    !(modifiers.shift || modifiers.alt || modifiers.ctrl || modifiers.command || modifiers.meta)
}

fn matches(trigger: Trigger, event: &Event) -> bool {
    match (trigger, event) {
        (Trigger::Key(want), Event::KeyDown { key, modifiers }) => *key == want && plain(modifiers),
        (Trigger::Text(want), Event::Text(text)) => text == want,
        _ => false,
    }
}

/// Where `event` goes in `mode`. While an IME composition is in progress in
/// a text field (`Filter` or `Send`), every event goes to the field.
pub(super) fn route(mode: Mode, composing: bool, event: &Event) -> Route {
    if matches!(mode, Mode::Filter | Mode::Send | Mode::Multiline) && composing {
        return Route::Tree;
    }
    if mode == Mode::Multiline {
        if let Event::KeyDown {
            key: Key::Enter,
            modifiers,
        } = event
            && modifiers.command
            && !modifiers.alt
            && !modifiers.shift
        {
            return Route::Act(Action::SubmitSend);
        }
        if matches(Trigger::Key(Key::Escape), event) {
            return Route::Act(Action::CancelSend);
        }
        return Route::Tree;
    }
    if mode == Mode::Send {
        if matches(Trigger::Key(Key::Enter), event) {
            return Route::Act(Action::SubmitSend);
        }
        if matches(Trigger::Key(Key::Escape), event) {
            return Route::Act(Action::CancelSend);
        }
        return Route::Tree;
    }
    if let Some(binding) = BINDINGS
        .iter()
        .find(|b| b.mode == mode && matches(b.trigger, event))
    {
        return Route::Act(binding.action);
    }
    let typing = matches!(
        event,
        Event::KeyDown { .. } | Event::Text(_) | Event::Composition { .. } | Event::ImeSelect(_)
    );
    if mode == Mode::Help && typing {
        Route::Swallow
    } else {
        Route::Tree
    }
}
