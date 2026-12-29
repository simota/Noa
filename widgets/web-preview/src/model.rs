use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::error::{Error, ErrorCode, Result};
use crate::proposal::Trial;
use crate::review::Review;
use crate::steps::{StepsGlance, Trail};

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct Viewport {
    pub width: u32,
    pub height: u32,
    pub mobile: bool,
    pub custom: bool,
}

const WIDTHS: std::ops::RangeInclusive<u32> = 200..=3840;
const HEIGHTS: std::ops::RangeInclusive<u32> = 200..=2160;

impl Viewport {
    pub const SCALE: u32 = 2;
    pub const MOBILE: Viewport = Viewport {
        width: 390,
        height: 844,
        mobile: true,
        custom: false,
    };
    pub const TABLET: Viewport = Viewport {
        width: 820,
        height: 1180,
        mobile: true,
        custom: false,
    };
    pub const DESKTOP: Viewport = Viewport {
        width: 1280,
        height: 800,
        mobile: false,
        custom: false,
    };

    pub fn custom(width: u32, height: u32) -> Result<Viewport> {
        if !WIDTHS.contains(&width) || !HEIGHTS.contains(&height) {
            return Err(Error::new(
                ErrorCode::InvalidRequest,
                format!(
                    "画面サイズは幅 {}〜{}、高さ {}〜{} で指定してください: {width}x{height}",
                    WIDTHS.start(),
                    WIDTHS.end(),
                    HEIGHTS.start(),
                    HEIGHTS.end()
                ),
            ));
        }
        Ok(Viewport {
            width,
            height,
            mobile: false,
            custom: true,
        })
    }

    pub fn is_filled_by(self, (width, height): (u16, u16)) -> bool {
        (self.width, self.height) == (width.into(), height.into())
    }

    pub fn name(self) -> String {
        match self {
            Viewport::MOBILE => "mobile".into(),
            Viewport::TABLET => "tablet".into(),
            Viewport::DESKTOP => "desktop".into(),
            Viewport { width, height, .. } => format!("{width}x{height}"),
        }
    }

    pub fn parse(text: &str) -> Result<Viewport> {
        match text {
            "mobile" => return Ok(Viewport::MOBILE),
            "tablet" => return Ok(Viewport::TABLET),
            "desktop" => return Ok(Viewport::DESKTOP),
            _ => {}
        }
        let size = text
            .split_once('x')
            .and_then(|(width, height)| Some((width.parse().ok()?, height.parse().ok()?)));
        match size {
            Some((width, height)) => Viewport::custom(width, height),
            None => Err(Error::new(
                ErrorCode::InvalidRequest,
                "画面サイズは mobile、tablet、desktop または 幅x高さ で指定してください",
            )),
        }
    }
}

/// The connection a tab has to the network, or that the browser imitates for it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum Connection {
    #[default]
    #[serde(rename = "online")]
    Online,
    #[serde(rename = "slow-4g")]
    Slow4g,
    #[serde(rename = "3g")]
    Slow3g,
    #[serde(rename = "offline")]
    Offline,
}

impl Connection {
    pub const ALL: [Connection; 4] = [
        Connection::Online,
        Connection::Slow4g,
        Connection::Slow3g,
        Connection::Offline,
    ];

    pub fn name(self) -> &'static str {
        match self {
            Connection::Online => "online",
            Connection::Slow4g => "slow-4g",
            Connection::Slow3g => "3g",
            Connection::Offline => "offline",
        }
    }

    pub fn parse(text: &str) -> Result<Connection> {
        let mut all = Connection::ALL.into_iter();
        all.find(|connection| connection.name() == text)
            .ok_or_else(|| {
                Error::new(
                    ErrorCode::InvalidRequest,
                    "回線は online、slow-4g、3g、offline のどれかで指定してください",
                )
            })
    }
}

/// The system settings that a tab tells its pages, in place of those of the browser.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Appearance {
    pub colors: Colors,
    pub motion: Motion,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Colors {
    /// As the browser has it, which may follow the system.
    #[default]
    Auto,
    Light,
    Dark,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Motion {
    /// As the browser has it, which may follow the system.
    #[default]
    Auto,
    Full,
    Reduced,
}

impl Colors {
    pub const ALL: [Colors; 3] = [Colors::Auto, Colors::Light, Colors::Dark];
}

impl Motion {
    pub const ALL: [Motion; 3] = [Motion::Auto, Motion::Full, Motion::Reduced];
}

impl Appearance {
    /// This one with what is given changed, and the rest as it is.
    pub fn with(self, colors: Option<Colors>, motion: Option<Motion>) -> Appearance {
        Appearance {
            colors: colors.unwrap_or(self.colors),
            motion: motion.unwrap_or(self.motion),
        }
    }

    /// The settings that are not the browser's own, for a person.
    pub fn told(self) -> Vec<&'static str> {
        let colors = match self.colors {
            Colors::Auto => None,
            Colors::Light => Some("ライト配色"),
            Colors::Dark => Some("ダーク配色"),
        };
        let motion = match self.motion {
            Motion::Auto => None,
            Motion::Full => Some("動きを減らさない設定"),
            Motion::Reduced => Some("動きを減らす設定"),
        };
        colors.into_iter().chain(motion).collect()
    }

    /// The command that gives a tab this appearance.
    pub fn command(self) -> String {
        let colors = match self.colors {
            Colors::Auto => "auto",
            Colors::Light => "light",
            Colors::Dark => "dark",
        };
        let motion = match self.motion {
            Motion::Auto => "auto",
            Motion::Full => "full",
            Motion::Reduced => "reduced",
        };
        format!("appearance --colors {colors} --motion {motion}")
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum Phase {
    Starting,
    Ready,
    NoBrowser { searched: Vec<String> },
    Crashed { reason: String },
    Closed { reason: String },
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum Load {
    Blank,
    Loading,
    Loaded,
    Failed { reason: String },
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct CssRect {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Level {
    Debug,
    Info,
    Warning,
    Error,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ConsoleSource {
    Console,
    Exception,
    Browser,
    Preview,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ConsoleEntry {
    pub seq: u64,
    pub level: Level,
    pub source: ConsoleSource,
    pub text: String,
    pub url: Option<String>,
    pub line: Option<u32>,
    pub column: Option<u32>,
    pub at_ms: u64,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Header {
    pub name: String,
    pub value: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct NetworkEntry {
    pub seq: u64,
    pub method: String,
    pub url: String,
    pub kind: String,
    pub status: Option<u16>,
    pub mime: Option<String>,
    pub started_ms: u64,
    pub duration_ms: Option<f64>,
    pub size: Option<u64>,
    pub failure: Option<String>,
    pub request_headers: Vec<Header>,
    pub response_headers: Vec<Header>,
}

/// The body of one response, read when it is asked for and kept by nobody.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ResponseBody {
    pub seq: u64,
    pub method: String,
    pub url: String,
    pub status: Option<u16>,
    pub mime: Option<String>,
    /// None when the body is not text.
    pub text: Option<String>,
    pub bytes: u64,
    /// Whether the page has taken all of it. If not, this is what has arrived.
    pub is_finished: bool,
    pub is_cut: bool,
    pub is_redacted: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct ConsoleFilter {
    pub after: Option<u64>,
    pub min_level: Option<Level>,
    pub text: Option<String>,
    pub limit: Option<usize>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct NetworkFilter {
    pub after: Option<u64>,
    pub failed_only: bool,
    pub text: Option<String>,
    pub limit: Option<usize>,
}

const FIRST_ERROR_STATUS: u16 = 400;

fn follows(after: Option<u64>, seq: u64) -> bool {
    after.is_none_or(|after| seq > after)
}

fn any_holds<'a>(wanted: Option<&str>, fields: impl IntoIterator<Item = &'a str>) -> bool {
    let Some(wanted) = wanted.map(str::to_lowercase) else {
        return true;
    };
    fields
        .into_iter()
        .any(|field| field.to_lowercase().contains(&wanted))
}

impl ConsoleFilter {
    pub fn matches(&self, entry: &ConsoleEntry) -> bool {
        follows(self.after, entry.seq)
            && self.min_level.is_none_or(|level| entry.level >= level)
            && any_holds(
                self.text.as_deref(),
                [entry.text.as_str()]
                    .into_iter()
                    .chain(entry.url.as_deref()),
            )
    }
}

impl NetworkEntry {
    pub fn is_finished(&self) -> bool {
        self.duration_ms.is_some() || self.failure.is_some()
    }

    /// Whether a body can be there. A page that never reads the body of an answer, as
    /// that of an error, leaves its request unfinished.
    pub fn has_an_answer(&self) -> bool {
        self.status.is_some() || self.is_finished()
    }

    pub fn has_failed(&self) -> bool {
        self.failure.is_some()
            || self
                .status
                .is_some_and(|status| status >= FIRST_ERROR_STATUS)
    }
}

impl NetworkFilter {
    pub fn matches(&self, entry: &NetworkEntry) -> bool {
        follows(self.after, entry.seq)
            && (entry.has_failed() || !self.failed_only)
            && any_holds(
                self.text.as_deref(),
                [
                    entry.url.as_str(),
                    entry.method.as_str(),
                    entry.kind.as_str(),
                ]
                .into_iter()
                .chain(entry.mime.as_deref())
                .chain(entry.failure.as_deref()),
            )
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Target {
    Selector(String),
    Point { x: f64, y: f64 },
    Spot { selector: String, x: f64, y: f64 },
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Moment {
    pub console: u64,
    pub network: u64,
    pub documents: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Hit {
    Target,
    Unknown,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Acted {
    pub tab: u64,
    pub since: Moment,
    pub hit: Option<Hit>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Cover {
    pub selector: String,
    pub tag: String,
    pub text: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Sought {
    Selector(String),
    UrlPath(String),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Sight {
    Unknown,
    Absent,
    Hidden,
    Visible,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Dialog {
    pub kind: String,
    pub message: String,
    pub accepted: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Observed {
    pub errors: usize,
    pub failed_requests: usize,
    pub aborted_requests: usize,
    pub pending_requests: usize,
    pub history_gap: bool,
    pub console_dropped_before: u64,
    pub network_dropped_before: u64,
    pub dialogs: Vec<Dialog>,
    pub console: Vec<ConsoleEntry>,
    pub network: Vec<NetworkEntry>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct OutlinedElement {
    pub role: String,
    pub name: String,
    pub tag: String,
    pub selector: String,
    pub rect: CssRect,
    pub disabled: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub visible: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub level: Option<u8>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub checked: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expanded: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub filled: Option<bool>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Outline {
    pub total: usize,
    pub frames: usize,
    pub shadow_roots: usize,
    pub elements: Vec<OutlinedElement>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ElementInfo {
    pub selector: String,
    pub tag: String,
    pub text: String,
    pub html: String,
    pub rect: CssRect,
    pub styles: Vec<(String, String)>,
}

pub const STYLE_PROPERTIES: &[&str] = &[
    "display",
    "position",
    "width",
    "height",
    "margin-top",
    "margin-right",
    "margin-bottom",
    "margin-left",
    "padding-top",
    "padding-right",
    "padding-bottom",
    "padding-left",
    "border-top-width",
    "border-right-width",
    "border-bottom-width",
    "border-left-width",
    "border-top-color",
    "border-top-style",
    "border-top-left-radius",
    "box-shadow",
    "color",
    "background-color",
    "opacity",
    "font-family",
    "font-size",
    "font-weight",
    "line-height",
    "letter-spacing",
    "text-align",
    "flex-direction",
    "justify-content",
    "align-items",
    "row-gap",
    "column-gap",
    "grid-template-columns",
    "overflow-x",
    "overflow-y",
    "z-index",
];

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct FrozenFrame {
    pub id: u64,
    pub url: String,
    pub title: String,
    pub viewport: Viewport,
    #[serde(default)]
    pub appearance: Appearance,
    pub css_width: f64,
    pub css_height: f64,
    pub path: PathBuf,
    #[serde(default)]
    pub scroll: Option<(f64, f64)>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trail: Option<Trail>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Mark {
    Element(Box<ElementInfo>),
    Region(CssRect),
}

impl Mark {
    pub fn rect(&self) -> CssRect {
        match self {
            Mark::Element(element) => element.rect,
            Mark::Region(rect) => *rect,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Annotation {
    pub id: u64,
    pub frame: u64,
    pub mark: Mark,
    pub comment: String,
    #[serde(default)]
    pub review: Review,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Feedback {
    pub revision: u64,
    pub frames: Vec<FrozenFrame>,
    pub annotations: Vec<Annotation>,
}

impl Feedback {
    pub fn frame_of(&self, id: u64) -> Option<&FrozenFrame> {
        let annotation = self.annotations.iter().find(|a| a.id == id)?;
        self.frames
            .iter()
            .find(|frame| frame.id == annotation.frame)
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PromptDraft {
    pub revision: u64,
    pub text: String,
    pub screenshots: Vec<PathBuf>,
    pub shortened: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SessionView {
    pub revision: u64,
    pub identity: PathBuf,
    pub phase: Phase,
    pub browser: Option<String>,
    pub url: String,
    pub title: String,
    pub load: Load,
    pub can_go_back: bool,
    pub can_go_forward: bool,
    pub viewport: Viewport,
    pub frozen: Option<FrozenFrame>,
    pub console_seq: u64,
    pub network_seq: u64,
    pub feedback_revision: u64,
    pub live: u64,
    pub target: u64,
    pub file_chooser: Option<FileChooser>,
    #[serde(default)]
    pub recording: Option<RecordingState>,
    #[serde(default)]
    pub tab: u64,
    #[serde(default)]
    pub turn: u64,
    #[serde(default)]
    pub tabs: Vec<TabView>,
    #[serde(default)]
    pub now: Option<Moment>,
    #[serde(default)]
    pub load_since: Option<Moment>,
    #[serde(default)]
    pub agent_waits: Option<bool>,
    #[serde(default)]
    pub steps: Option<StepsGlance>,
    #[serde(default)]
    pub trial: Option<Trial>,
    #[serde(default)]
    pub connection: Connection,
    #[serde(default)]
    pub appearance: Appearance,
}

impl SessionView {
    pub fn order(&self) -> (u64, u64) {
        (self.turn, self.revision)
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct TabView {
    pub id: u64,
    pub opener: Option<u64>,
    pub is_active: bool,
    pub is_frozen: bool,
    pub is_down: bool,
    pub url: String,
    pub title: String,
    pub load: Load,
    pub viewport: Viewport,
    #[serde(default)]
    pub connection: Connection,
    #[serde(default)]
    pub appearance: Appearance,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RecordingState {
    Running,
    Ended,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RecordingEnd {
    Stopped,
    Resized,
    TimeLimit,
    SizeLimit,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Still {
    pub path: PathBuf,
    pub at_ms: u32,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Note {
    pub text: String,
    pub selector: Option<String>,
    pub wants_a_box: bool,
    pub rect: Option<CssRect>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Scene {
    pub at_ms: u32,
    pub css_width: f64,
    pub notes: Vec<Note>,
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct Click {
    pub at_ms: u32,
    pub css_width: f64,
    pub x: f64,
    pub y: f64,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Recording {
    pub path: PathBuf,
    pub width: u32,
    pub height: u32,
    pub duration_ms: u32,
    pub frames: usize,
    pub ended: RecordingEnd,
    pub stills: Vec<Still>,
    pub story: PathBuf,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Story {
    #[serde(default)]
    pub tab: u64,
    pub scenes: Vec<Scene>,
    pub clicks: Vec<Click>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileChooser {
    pub id: u64,
    pub multiple: bool,
    pub is_for_the_window: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ImageFormat {
    Jpeg,
    Png,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct FrameMeta {
    pub seq: u64,
    pub format: ImageFormat,
    pub css_width: f64,
    pub css_height: f64,
    pub frozen: Option<u64>,
    pub live: u64,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn console(seq: u64, level: Level, text: &str) -> ConsoleEntry {
        ConsoleEntry {
            seq,
            level,
            source: ConsoleSource::Console,
            text: text.into(),
            url: Some("http://localhost:3000/App.js".into()),
            line: Some(1),
            column: Some(1),
            at_ms: 0,
        }
    }

    fn network(seq: u64, status: Option<u16>, failure: Option<&str>) -> NetworkEntry {
        NetworkEntry {
            seq,
            method: "GET".into(),
            url: "http://localhost:3000/api/items".into(),
            kind: "Fetch".into(),
            status,
            mime: Some("application/json".into()),
            started_ms: 0,
            duration_ms: None,
            size: None,
            failure: failure.map(Into::into),
            request_headers: Vec::new(),
            response_headers: Vec::new(),
        }
    }

    #[test]
    fn a_viewport_is_read_by_name_or_size() {
        assert_eq!(Viewport::parse("mobile"), Ok(Viewport::MOBILE));
        assert_eq!(Viewport::parse("tablet"), Ok(Viewport::TABLET));
        assert_eq!(Viewport::parse("desktop"), Ok(Viewport::DESKTOP));
        let custom = Viewport::parse("1024x768").unwrap();
        assert_eq!((custom.width, custom.height), (1024, 768));
        assert!(!custom.mobile && custom.custom);
        for bad in ["", "phone", "1024", "x", "1024x", "-1x600", "1024x768x2"] {
            assert_eq!(
                Viewport::parse(bad).unwrap_err().code,
                ErrorCode::InvalidRequest,
                "{bad}"
            );
        }
    }

    #[test]
    fn a_custom_viewport_stays_within_its_limits() {
        for (width, height) in [(200, 200), (3840, 2160)] {
            assert!(Viewport::custom(width, height).is_ok());
        }
        for (width, height) in [(199, 200), (200, 199), (3841, 2160), (3840, 2161)] {
            assert_eq!(
                Viewport::custom(width, height).unwrap_err().code,
                ErrorCode::InvalidRequest
            );
        }
    }

    #[test]
    fn a_custom_viewport_with_the_size_of_a_preset_is_still_custom() {
        for preset in [Viewport::MOBILE, Viewport::TABLET, Viewport::DESKTOP] {
            let custom = Viewport::custom(preset.width, preset.height).unwrap();
            assert_ne!(custom, preset);
            assert_eq!((custom.width, custom.height), (preset.width, preset.height));
            let sent = serde_json::json!({
                "width": preset.width, "height": preset.height,
                "mobile": false, "custom": true,
            });
            assert_eq!(serde_json::to_value(custom).unwrap(), sent);
        }
    }

    #[test]
    fn a_scale_sent_with_a_viewport_is_not_read() {
        let sent = serde_json::json!({
            "width": 390, "height": 844, "scale": 3.0, "mobile": true, "custom": false,
        });
        assert_eq!(
            serde_json::from_value::<Viewport>(sent).unwrap(),
            Viewport::MOBILE
        );
    }

    #[test]
    fn a_console_filter_joins_its_conditions() {
        let entry = console(5, Level::Warning, "Deprecated API");
        assert!(ConsoleFilter::default().matches(&entry));
        let filter = ConsoleFilter {
            after: Some(4),
            min_level: Some(Level::Warning),
            text: Some("deprecated".into()),
            limit: None,
        };
        assert!(filter.matches(&entry));
        assert!(!filter.matches(&console(4, Level::Warning, "Deprecated API")));
        assert!(!filter.matches(&console(5, Level::Info, "Deprecated API")));
        assert!(!filter.matches(&console(5, Level::Error, "other")));
        let by_url = ConsoleFilter {
            text: Some("app.js".into()),
            ..Default::default()
        };
        assert!(by_url.matches(&entry));
    }

    #[test]
    fn a_failed_request_is_one_with_a_cause_or_an_error_status() {
        let failed = NetworkFilter {
            failed_only: true,
            ..Default::default()
        };
        assert!(failed.matches(&network(1, Some(404), None)));
        assert!(failed.matches(&network(1, Some(500), None)));
        assert!(failed.matches(&network(1, None, Some("net::ERR_CONNECTION_REFUSED"))));
        assert!(!failed.matches(&network(1, Some(304), None)));
        assert!(!failed.matches(&network(1, None, None)));
    }

    #[test]
    fn a_network_filter_looks_at_the_address_type_and_cause() {
        let entry = network(3, None, Some("net::ERR_FAILED"));
        for text in ["API/items", "get", "fetch", "json", "err_failed"] {
            let filter = NetworkFilter {
                text: Some(text.into()),
                ..Default::default()
            };
            assert!(filter.matches(&entry), "{text}");
        }
        let after = NetworkFilter {
            after: Some(3),
            ..Default::default()
        };
        assert!(!after.matches(&entry));
    }

    #[test]
    fn a_mark_knows_its_rectangle() {
        let rect = CssRect {
            x: 1.0,
            y: 2.0,
            width: 3.0,
            height: 4.0,
        };
        let element = ElementInfo {
            selector: "#a".into(),
            tag: "div".into(),
            text: String::new(),
            html: String::new(),
            rect,
            styles: Vec::new(),
        };
        assert_eq!(Mark::Region(rect).rect(), rect);
        assert_eq!(Mark::Element(Box::new(element)).rect(), rect);
    }

    #[test]
    fn a_phase_and_a_load_name_their_state_beside_their_cause() {
        assert_eq!(
            serde_json::to_value(Phase::NoBrowser {
                searched: vec!["/Applications".into()]
            })
            .unwrap(),
            serde_json::json!({"state": "no_browser", "searched": ["/Applications"]})
        );
        assert_eq!(
            serde_json::to_value(Load::Loaded).unwrap(),
            serde_json::json!({"state": "loaded"})
        );
    }

    #[test]
    fn the_chosen_styles_are_longhands_as_the_browser_reports_them_each_once() {
        for shorthand in ["margin", "padding", "border", "overflow", "gap", "font"] {
            assert!(!STYLE_PROPERTIES.contains(&shorthand), "{shorthand}");
        }
        let mut names = STYLE_PROPERTIES.to_vec();
        names.sort_unstable();
        names.dedup();
        assert_eq!(names.len(), STYLE_PROPERTIES.len());
    }
}
