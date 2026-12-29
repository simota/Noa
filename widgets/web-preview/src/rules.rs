//! What each request means to the session: one row for every request, and no
//! default. A request that is added does not compile until it has its row, so
//! that nobody has to know who asks these questions: the client, the service,
//! the tabs, a tab and its page.

use crate::wire::{InputEvent, Request, UploadTo};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum About {
    /// The tabs themselves. A window does not say which tab it shows.
    TheTabs,
    /// The marks of the session, which every tab shares. Any tab answers, also for one that is gone.
    TheMarks,
    /// One tab: the named one, or the one on show.
    ATab,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Effect {
    /// Changes nothing. When its answer is lost it can be asked again.
    Reads,
    /// Changes something, and is still meant when its window has gone to another tab.
    Settles,
    /// Changes something, and is meant for what its window shows. From a tab that was left it is refused.
    Acts,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum Page {
    /// Is answered whatever the page does.
    MayStandStill,
    /// Is refused while a person annotates this page, but not while they annotate one that it stands still with.
    IsNotHeld,
    /// Is refused while the page stands still for either reason.
    Runs,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Replay {
    GoesOn,
    /// Would change what the steps find on the page: it is refused to an agent, and from a person it ends the replay.
    IsDisturbed,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Rules {
    pub about: About,
    pub effect: Effect,
    pub page: Page,
    pub replay: Replay,
}

impl Rules {
    pub fn may_change_the_session(self) -> bool {
        self.effect != Effect::Reads
    }

    pub fn is_answered_while_held(self) -> bool {
        self.page == Page::MayStandStill
    }

    pub fn needs_a_running_page(self) -> bool {
        self.page == Page::Runs
    }
}

impl Request {
    pub(crate) fn rules(&self) -> Rules {
        use About::{ATab, TheMarks, TheTabs};
        use Effect::{Acts, Reads, Settles};
        use Page::{IsNotHeld, MayStandStill, Runs};
        use Replay::{GoesOn, IsDisturbed};

        let (about, effect, page, replay) = match self {
            Request::At { request, .. } | Request::InTab { request, .. } => return request.rules(),

            Request::Attach => (TheTabs, Reads, MayStandStill, GoesOn),
            Request::Close => (TheTabs, Settles, MayStandStill, GoesOn),
            Request::TabNew { .. } | Request::TabSelect { .. } | Request::TabClose { .. } => {
                (TheTabs, Acts, Runs, GoesOn)
            }

            Request::Status
            | Request::Console { .. }
            | Request::Network { .. }
            | Request::ResponseBody { .. }
            | Request::Inspect { .. }
            | Request::Observe { .. }
            | Request::PageWidth
            | Request::Steps
            | Request::Notes => (ATab, Reads, MayStandStill, GoesOn),
            Request::Probe { .. } | Request::Outline { .. } => (ATab, Reads, Runs, GoesOn),
            Request::Screenshot { full_page: false } => (ATab, Reads, MayStandStill, GoesOn),
            Request::Screenshot { full_page: true } => (ATab, Reads, IsNotHeld, GoesOn),
            Request::Evaluate { .. } => (ATab, Acts, IsNotHeld, GoesOn),

            Request::Open { .. }
            | Request::History { .. }
            | Request::SetViewport { .. }
            | Request::Resize { .. }
            | Request::SetConnection { .. }
            | Request::SetAppearance { .. }
            | Request::Click { .. }
            | Request::Type { .. }
            | Request::Press { .. } => (ATab, Acts, Runs, IsDisturbed),
            Request::Input { event, .. } => match event {
                InputEvent::Move { .. } | InputEvent::Wheel { .. } => (ATab, Acts, Runs, GoesOn),
                InputEvent::Press { .. }
                | InputEvent::Release { .. }
                | InputEvent::Key { .. }
                | InputEvent::Insert { .. }
                | InputEvent::Drop { .. } => (ATab, Acts, Runs, IsDisturbed),
            },
            Request::Upload { to, .. } => match to {
                UploadTo::Chooser(_) => (ATab, Settles, Runs, IsDisturbed),
                UploadTo::OpenChooser | UploadTo::Element(_) => (ATab, Acts, Runs, IsDisturbed),
            },
            Request::DismissChooser { .. } => (ATab, Settles, MayStandStill, GoesOn),
            Request::Restart { .. } => (ATab, Acts, MayStandStill, GoesOn),

            Request::StepsReplay { .. } => (ATab, Acts, Runs, GoesOn),
            Request::StepsStop => (ATab, Settles, MayStandStill, GoesOn),
            Request::StepsClear => (ATab, Settles, MayStandStill, IsDisturbed),

            Request::NoteAdd { .. } | Request::RecordStart => (ATab, Acts, Runs, GoesOn),
            Request::NotesClear | Request::RecordStop { .. } => (ATab, Acts, MayStandStill, GoesOn),

            Request::Freeze => (ATab, Acts, Runs, IsDisturbed),
            Request::Unfreeze | Request::FeedbackAdd { .. } => {
                (ATab, Settles, MayStandStill, GoesOn)
            }

            Request::FeedbackList | Request::FeedbackPrompt | Request::FeedbackAwait => {
                (TheMarks, Reads, MayStandStill, GoesOn)
            }
            Request::FeedbackEdit { .. }
            | Request::FeedbackDelete { .. }
            | Request::FeedbackClear
            | Request::FeedbackStart { .. }
            | Request::FeedbackAsk { .. }
            | Request::FeedbackReport { picture: false, .. }
            | Request::FeedbackHand { .. }
            | Request::FeedbackReply { .. }
            | Request::FeedbackAccept { .. }
            | Request::FeedbackDecide { .. }
            | Request::FeedbackWithdraw { .. }
            | Request::FeedbackPutAway { .. } => (TheMarks, Settles, MayStandStill, GoesOn),
            Request::FeedbackReport { picture: true, .. }
            | Request::FeedbackOffer { .. }
            | Request::FeedbackRaise { .. }
            | Request::FeedbackTry { trial: Some(_) }
            | Request::FeedbackChoose {
                option: Some(_), ..
            } => (ATab, Acts, Runs, IsDisturbed),
            Request::FeedbackTry { trial: None } | Request::FeedbackChoose { option: None, .. } => {
                (ATab, Acts, Runs, GoesOn)
            }
        };
        Rules {
            about,
            effect,
            page,
            replay,
        }
    }
}
