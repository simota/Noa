//! Connection health at the left of the status bar (AC6): a badge and a
//! status text that say whether the link is up, how long ago the server last
//! answered, and when what is shown is old. What the last action said (a
//! notice) has its own slot after it, so it never hides the link state.

use std::time::{Duration, Instant};

use noa_gpui_core::UiTree;
use noa_gpui_core::widgets::{Tag, Tone};

use crate::chrome::alert::{Alert, show_alert};
use crate::chrome::link;
use crate::chrome::look::Look;
use crate::chrome::status::{self, Presence, StatusBar};
use crate::fleet::{Fleet, minutes_text, one_line};
use crate::live::{Link, Snapshot};

use super::{Feed, NOTICE_FOR};

pub(super) const DEMO_TEXT: &str = "実際のペインには接続していません";

/// What a live link Noa grants only `read` cannot do.
pub(super) const READ_ONLY: &str =
    "ペインへの移動と送信には server-scopes の control と input が必要です";

/// A live link whose last answer is this old marks the data stale.
pub(super) const STALE_AFTER: Duration = Duration::from_secs(10);

/// How far the header can trust what it shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Health {
    /// No link: the canned fleet.
    Demo,
    Connecting,
    Live,
    /// Live, but the server has not answered for `STALE_AFTER`.
    Stale,
    /// The link is lost. `had_data`: the screen still shows the last fleet.
    Down {
        had_data: bool,
    },
}

/// The health of a link whose server last answered `age` ago; `had_data`
/// is whether workers were ever shown (only a `Down` link asks).
pub(super) fn of(link: Option<&Link>, age: Duration, had_data: bool) -> Health {
    match link {
        None => Health::Demo,
        Some(Link::Connecting) => Health::Connecting,
        Some(Link::Live) if age >= STALE_AFTER => Health::Stale,
        Some(Link::Live) => Health::Live,
        Some(Link::Down(_)) => Health::Down { had_data },
    }
}

impl Health {
    /// The status bar's badge and line: `sentence` after the word of the
    /// link (`chrome::link`), or of the demo, of a read-only link, of stale
    /// data.
    pub(super) fn presence(self, sentence: String, read_only: bool) -> Presence {
        match self {
            Health::Demo => Presence::demo(sentence),
            Health::Connecting => link::connecting(sentence),
            Health::Live if read_only => {
                crate::chrome::readonly::read_only(format!("{sentence} · {READ_ONLY}"))
            }
            Health::Live => link::connected(sentence),
            Health::Stale => Presence::new("遅延", Tone::Warning, sentence),
            Health::Down { .. } => link::disconnected(sentence),
        }
    }
}

/// What the header's health reads: the feed's link state, or the one a
/// snapshot held back while an IME composes would give it (`Seen::held`).
#[derive(Clone, Copy)]
struct Seen<'a> {
    link: Option<&'a Link>,
    synced_at: Option<Instant>,
    synced_secs: u64,
    had_data: bool,
    notice: Option<&'a (String, Instant)>,
    /// Noa granted neither `control` nor `input`: nothing can be moved to
    /// or sent from here.
    read_only: bool,
}

impl<'a> Seen<'a> {
    fn of(feed: &'a Feed) -> Self {
        Seen {
            link: feed.link.as_ref(),
            synced_at: feed.synced_at,
            synced_secs: feed.synced_secs,
            had_data: feed.had_data,
            notice: feed.notice.as_ref(),
            read_only: !feed.can_focus && !feed.can_input,
        }
    }

    /// The feed as it will be once it takes in `held`, which came at
    /// `received` (`Feed::accept`, with the fleet `keep_on_down` keeps).
    /// The body waits for the composition to end, as a rebuild would end
    /// it; the header does not: a lost link shows at once (AC6).
    fn held(feed: &'a Feed, held: &'a Snapshot, received: Instant) -> Self {
        let kept = if matches!(held.link, Link::Down(_)) && held.fleet.workers.is_empty() {
            feed.fleet.workers.len()
        } else {
            held.fleet.workers.len()
        };
        Seen {
            link: Some(&held.link),
            synced_at: feed.synced_at_after(held, received),
            synced_secs: held.synced_secs,
            had_data: feed.had_data || kept > 0,
            notice: feed.notice.as_ref(),
            read_only: !held.can_focus && !held.can_input,
        }
    }
}

/// The header's status text at `now`: the link state.
#[cfg(test)]
pub(super) fn status(feed: &Feed, now: Instant) -> String {
    link_text(Seen::of(feed), Some(now))
}

fn notice_text(seen: Seen, now: Option<Instant>) -> String {
    now.and_then(|now| notice_at(seen, now))
        .map(one_line)
        .unwrap_or_default()
}

/// The notice the header shows at `now`, if one is still fresh.
fn notice_at<'a>(seen: Seen<'a>, now: Instant) -> Option<&'a str> {
    let (notice, at) = seen.notice?;
    (now.saturating_duration_since(*at) < NOTICE_FOR).then_some(notice.as_str())
}

/// How long the notice the header shows at `now` stays, if one is shown.
fn notice_left(seen: Seen, now: Instant) -> Option<Duration> {
    notice_at(seen, now)?;
    let (_, at) = seen.notice?;
    Some(NOTICE_FOR.saturating_sub(now.saturating_duration_since(*at)))
}

/// The status text for a screen that is just being built: what `status`
/// says at `built_at`.
#[cfg(test)]
pub(super) fn initial_status(feed: &Feed) -> String {
    let seen = Seen::of(feed);
    link_text(seen, built_at(seen))
}

/// The moment a screen that is just being built shows the health of.
/// Building has no time of its own to read: a frame runs `tick` with the
/// frame's one `now` before anything is drawn. So this is the latest moment
/// the feed itself knows (the snapshot's arrival, or the notice), and reads
/// no clock. `None` when nothing has come (the canned fleet, or a link still
/// connecting): there is no age to count and no notice to expire.
fn built_at(seen: Seen) -> Option<Instant> {
    let received = seen
        .synced_at
        .map(|at| at + Duration::from_secs(seen.synced_secs));
    let noticed = seen.notice.map(|(_, at)| *at);
    received.max(noticed)
}

/// The link state in words. `now` is `None` only when the feed has never
/// been synced, which leaves nothing to count from.
fn link_text(seen: Seen, now: Option<Instant>) -> String {
    let age = age(seen, now);
    let ago = minutes_text(age.as_secs_f64() / 60.0);
    let reason = match seen.link {
        Some(Link::Down(reason)) => one_line(reason),
        _ => String::new(),
    };
    match health(seen, now) {
        Health::Demo => DEMO_TEXT.to_owned(),
        Health::Connecting => "Noa に接続しています…".to_owned(),
        Health::Live => "同期済み".to_owned(),
        // The label cuts its tail, so the age comes first: a cut keeps it.
        Health::Stale => format!("最後の受信から {ago}（古いデータ）"),
        Health::Down { had_data: false } => reason,
        // The reason can be any length: the age comes before it.
        Health::Down { had_data: true } => format!("最後の受信から {ago} · {reason}"),
    }
}

/// The health at `now`.
fn health(seen: Seen, now: Option<Instant>) -> Health {
    of(seen.link, age(seen, now), seen.had_data)
}

/// How long ago the server last answered, as of `now`; the last
/// snapshot's own count when there is no `now` or no arrival time.
fn age(seen: Seen, now: Option<Instant>) -> Duration {
    match seen.synced_at.zip(now) {
        Some((at, now)) => now.saturating_duration_since(at),
        None => Duration::from_secs(seen.synced_secs),
    }
}

/// Brings the badge and the status label up to `now`. The setters change
/// nothing when the value is the same, so this runs on every frame.
/// A rebuild ticks again at the last tick's `now`, so a header rebuilt
/// between frames shows what the last frame drew.
///
/// `held` is a snapshot the body waits with while an IME composes, and
/// when it came: the header already shows the link state it brings.
///
/// While a notice is shown, the badge asks for a timer at the moment the
/// notice ends: the app draws a frame when a widget's timer is due, and
/// that frame's `tick` puts the link state back. Without it nothing would
/// redraw a screen no feed wakes (the demo, or a feed that has stopped),
/// and the notice would stay. A frame that comes a little early asks again
/// for what is left.
pub(super) fn tick(
    tree: &mut UiTree,
    parts: &StatusBar,
    alert: &Alert,
    feed: &Feed,
    held: Option<(&Snapshot, Instant)>,
    now: Instant,
) {
    let seen = match held {
        Some((snapshot, received)) => Seen::held(feed, snapshot, received),
        None => Seen::of(feed),
    };
    show(tree, parts, alert, seen, Some(now));
    if let Some(left) = notice_left(seen, now) {
        tree.update::<Tag, _>(parts.badge, |_, cx| {
            cx.request_timer(left.as_secs_f64());
        });
    }
}

/// Gives a status bar that is just being built the badge, text and notice
/// of `built_at`, all from that one moment.
pub(super) fn show_built(tree: &mut UiTree, parts: &StatusBar, alert: &Alert, feed: &Feed) {
    let seen = Seen::of(feed);
    let at = built_at(seen);
    show(tree, parts, alert, seen, at);
}

/// Sets the badge, the status text and its colour, and the notice, as of
/// `now`.
fn show(tree: &mut UiTree, parts: &StatusBar, alert: &Alert, seen: Seen, now: Option<Instant>) {
    let health = health(seen, now);
    let presence = health.presence(link_text(seen, now), seen.read_only);
    status::show_status(tree, parts, Some(&presence), &notice_text(seen, now));
    let lost = match (health, seen.link) {
        (Health::Down { had_data: true }, Some(Link::Down(reason))) => Some(lost_text(reason)),
        _ => None,
    };
    let content = lost
        .as_deref()
        .map(|text| (Look::new(Tone::Critical, "切断"), text));
    show_alert(tree, alert, content);
}

/// What the band under the header says while a lost link leaves the last
/// workers on screen: why, whole.
pub(super) fn lost_text(reason: &str) -> String {
    format!(
        "Noa に接続できません: {}。最後に受け取った一覧を表示しています",
        one_line(reason)
    )
}

/// The fleet to show after a snapshot: a `Down` link brings an empty fleet,
/// and when workers were on screen those stay (marked stale by the status),
/// so a lost link does not blank the screen. With nothing shown before, the
/// empty state says why.
pub(super) fn keep_on_down(old: &Fleet, new: Fleet, link: &Link) -> Fleet {
    if matches!(link, Link::Down(_)) && new.workers.is_empty() && !old.workers.is_empty() {
        old.clone()
    } else {
        new
    }
}
