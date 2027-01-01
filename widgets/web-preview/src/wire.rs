use std::io::{self, Read, Write};
use std::path::PathBuf;

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

use crate::error::{Error, ErrorCode};
use crate::limits::{MAX_BLOB, MAX_HOST_JSON};
use crate::model::{
    Acted, Annotation, Colors, Connection, ConsoleEntry, ConsoleFilter, Cover, CssRect,
    ElementInfo, Feedback, FrameMeta, FrozenFrame, Moment, Motion, NetworkEntry, NetworkFilter,
    Note, Observed, Outline, PromptDraft, Recording, ResponseBody, SessionView, Sight, Sought,
    Target, Viewport,
};
use crate::proposal::{Proposal, Trial, Tried};
use crate::review::{Decision, Seen};
use crate::steps::Steps;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HistoryStep {
    Back,
    Forward,
    Reload,
    Stop,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Button {
    Left,
    Middle,
    Right,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Mods {
    pub shift: bool,
    pub ctrl: bool,
    pub alt: bool,
    pub meta: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InputEvent {
    Move {
        x: f64,
        y: f64,
        held: Vec<Button>,
        mods: Mods,
    },
    Press {
        x: f64,
        y: f64,
        button: Button,
        count: u32,
        held: Vec<Button>,
        mods: Mods,
    },
    Release {
        x: f64,
        y: f64,
        button: Button,
        count: u32,
        held: Vec<Button>,
        mods: Mods,
    },
    Wheel {
        x: f64,
        y: f64,
        dx: f64,
        dy: f64,
        held: Vec<Button>,
        mods: Mods,
    },
    Key {
        key: String,
        code: String,
        key_code: u32,
        text: Option<String>,
        command: Option<String>,
        mods: Mods,
    },
    Insert {
        text: String,
    },
    Drop {
        x: f64,
        y: f64,
        files: Vec<PathBuf>,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct KeyPress {
    pub key: String,
    pub code: String,
    pub key_code: u32,
    pub text: Option<String>,
    pub command: Option<String>,
    pub mods: Mods,
}

impl From<KeyPress> for InputEvent {
    fn from(press: KeyPress) -> Self {
        let KeyPress {
            key,
            code,
            key_code,
            text,
            command,
            mods,
        } = press;
        InputEvent::Key {
            key,
            code,
            key_code,
            text,
            command,
            mods,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UploadTo {
    Chooser(u64),
    OpenChooser,
    Element(String),
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Request {
    Attach,
    Status,
    Open {
        url: String,
        viewport: Option<Viewport>,
    },
    History {
        step: HistoryStep,
    },
    SetViewport {
        viewport: Viewport,
    },
    Resize {
        width: Option<u32>,
        height: Option<u32>,
    },
    SetConnection {
        connection: Connection,
    },
    /// What is not given stays as it is.
    SetAppearance {
        colors: Option<Colors>,
        motion: Option<Motion>,
    },
    Restart {
        browser: Option<PathBuf>,
    },
    Close,
    Input {
        live: u64,
        event: InputEvent,
    },
    Click {
        target: Target,
        button: Button,
        count: u32,
        #[serde(default)]
        accept_dialog: Option<String>,
    },
    Type {
        text: String,
        target: Option<Target>,
        submit: bool,
        #[serde(default)]
        clear: bool,
    },
    Press {
        key: KeyPress,
    },
    Probe {
        sought: Sought,
    },
    Observe {
        since: Moment,
        with_entries: bool,
    },
    Outline {
        within: Option<String>,
        limit: usize,
    },
    Console {
        filter: ConsoleFilter,
    },
    Network {
        filter: NetworkFilter,
    },
    ResponseBody {
        seq: u64,
    },
    Inspect {
        target: Target,
    },
    Upload {
        to: UploadTo,
        files: Vec<PathBuf>,
    },
    DismissChooser {
        id: u64,
    },
    Evaluate {
        expression: String,
    },
    Screenshot {
        full_page: bool,
    },
    PageWidth,
    Steps,
    StepsReplay {
        from: Option<u64>,
        to: Option<u64>,
    },
    StepsStop,
    StepsClear,
    Notes,
    NoteAdd {
        text: String,
        selector: Option<String>,
    },
    NotesClear,
    RecordStart,
    RecordStop {
        stills: u32,
        annotated: bool,
    },
    Freeze,
    Unfreeze,
    FeedbackList,
    FeedbackAdd {
        frame: u64,
        mark: MarkRequest,
        comment: String,
    },
    FeedbackRaise {
        target: Target,
        comment: String,
    },
    FeedbackWithdraw {
        id: u64,
    },
    FeedbackEdit {
        id: u64,
        comment: String,
    },
    FeedbackDelete {
        id: u64,
    },
    FeedbackClear,
    FeedbackPrompt,
    FeedbackAwait,
    FeedbackStart {
        id: u64,
    },
    FeedbackAsk {
        id: u64,
        text: String,
    },
    FeedbackOffer {
        id: u64,
        text: String,
        proposals: Vec<Proposal>,
    },
    FeedbackTry {
        trial: Option<Trial>,
    },
    FeedbackChoose {
        seen: Seen,
        option: Option<usize>,
        values: Vec<f64>,
        words: String,
    },
    FeedbackReport {
        id: u64,
        text: String,
        picture: bool,
    },
    FeedbackHand {
        seen: Vec<Seen>,
    },
    FeedbackReply {
        id: u64,
        text: String,
    },
    FeedbackAccept {
        seen: Seen,
    },
    FeedbackDecide {
        seen: Seen,
        decision: Decision,
        words: String,
    },
    FeedbackPutAway {
        seen: Vec<Seen>,
    },
    At {
        target: u64,
        request: Box<Request>,
    },
    InTab {
        tab: u64,
        request: Box<Request>,
    },
    TabNew {
        url: Option<String>,
        viewport: Option<Viewport>,
        background: bool,
    },
    TabSelect {
        tab: u64,
    },
    TabClose {
        tab: u64,
    },
}

impl Request {
    pub fn at(self, target: u64) -> Request {
        let request = Box::new(self);
        Request::At { target, request }
    }

    pub fn inside(&self) -> &Request {
        match self {
            Request::At { request, .. } | Request::InTab { request, .. } => request.inside(),
            request => request,
        }
    }

    pub fn in_tab(self, tab: u64) -> Request {
        let request = Box::new(self);
        Request::InTab { tab, request }
    }
}

pub fn replaced_by_another_open() -> Error {
    Error::new(
        ErrorCode::Conflict,
        "別のアドレスが開かれたため、この読み込みは中止されました",
    )
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MarkRequest {
    Element(Target),
    Region(CssRect),
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Shot {
    pub path: PathBuf,
    pub width: u32,
    pub height: u32,
    #[serde(default)]
    pub trial: Option<Trial>,
}

/// An annotation of an agent, the picture it was made on, and whether a window is open to show it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Raised {
    pub annotation: Annotation,
    pub frame: FrozenFrame,
    pub is_shown: bool,
    pub was_there: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Offered {
    pub annotation: Annotation,
    pub tried: Vec<Tried>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", content = "data", rename_all = "snake_case")]
pub enum Reply {
    Done,
    Acted(Acted),
    Covered(Cover),
    Sight(Sight),
    Observed(Box<Observed>),
    Outline(Outline),
    Session(Box<SessionView>),
    Console(Vec<ConsoleEntry>),
    Network(Vec<NetworkEntry>),
    ResponseBody(Box<ResponseBody>),
    Element(Box<ElementInfo>),
    Value(serde_json::Value),
    Copied(String),
    Shot(Shot),
    Steps(Box<Steps>),
    Notes(Vec<Note>),
    Recording(Recording),
    Feedback(Feedback),
    Annotation(Box<Annotation>),
    Offered(Box<Offered>),
    Raised(Box<Raised>),
    Prompt(PromptDraft),
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", content = "data", rename_all = "snake_case")]
pub enum Event {
    Session(Box<SessionView>),
    Frame(FrameMeta),
    Ended { reason: String },
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ClientMessage {
    Request {
        id: u64,
        protocol_version: u32,
        request: Request,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        comes_back_after_a_cut: bool,
    },
    FrameTaken {
        seq: u64,
    },
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ServerMessage {
    Reply {
        id: u64,
        result: std::result::Result<Reply, Error>,
    },
    Event(Event),
}

const LENGTHS: usize = 2 * size_of::<u32>();

fn invalid(message: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message.into())
}

fn length_within(length: usize, limit: usize, part: &str) -> io::Result<u32> {
    match u32::try_from(length) {
        Ok(length_on_wire) if length <= limit => Ok(length_on_wire),
        _ => Err(invalid(format!(
            "the {part} of a message has {length} bytes; the limit is {limit}"
        ))),
    }
}

pub fn write_message<T: Serialize>(
    out: &mut impl Write,
    message: &T,
    blob: &[u8],
) -> io::Result<()> {
    let json = serde_json::to_vec(message)?;
    let json_length = length_within(json.len(), MAX_HOST_JSON, "JSON")?;
    let blob_length = length_within(blob.len(), MAX_BLOB, "blob")?;
    let mut head = Vec::with_capacity(LENGTHS + json.len());
    head.extend_from_slice(&json_length.to_be_bytes());
    head.extend_from_slice(&blob_length.to_be_bytes());
    head.extend_from_slice(&json);
    out.write_all(&head)?;
    out.write_all(blob)?;
    out.flush()
}

fn read_lengths(input: &mut impl Read) -> io::Result<Option<(usize, usize)>> {
    let mut lengths = Vec::with_capacity(LENGTHS);
    input.take(LENGTHS as u64).read_to_end(&mut lengths)?;
    if lengths.is_empty() {
        return Ok(None);
    }
    let (Some(json), Some(blob)) = (lengths.first_chunk::<4>(), lengths.last_chunk::<4>()) else {
        return Err(io::ErrorKind::UnexpectedEof.into());
    };
    if lengths.len() < LENGTHS {
        return Err(io::ErrorKind::UnexpectedEof.into());
    }
    Ok(Some((
        u32::from_be_bytes(*json) as usize,
        u32::from_be_bytes(*blob) as usize,
    )))
}

fn read_part(input: &mut impl Read, length: usize) -> io::Result<Vec<u8>> {
    let mut part = Vec::with_capacity(length);
    input.take(length as u64).read_to_end(&mut part)?;
    if part.len() < length {
        return Err(io::ErrorKind::UnexpectedEof.into());
    }
    Ok(part)
}

pub fn read_message<T: DeserializeOwned>(
    input: &mut impl Read,
    max_json: usize,
) -> io::Result<Option<(T, Vec<u8>)>> {
    let Some((json_length, blob_length)) = read_lengths(input)? else {
        return Ok(None);
    };
    length_within(json_length, max_json, "JSON")?;
    length_within(blob_length, MAX_BLOB, "blob")?;
    let json = read_part(input, json_length)?;
    let blob = read_part(input, blob_length)?;
    Ok(Some((serde_json::from_slice(&json)?, blob)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::limits::{MAX_CLIENT_JSON, PROTOCOL_VERSION};
    use crate::model::ImageFormat;

    struct OnlyLengths {
        lengths: io::Cursor<[u8; LENGTHS]>,
    }

    impl OnlyLengths {
        fn new(json: u32, blob: u32) -> Self {
            let mut lengths = [0; LENGTHS];
            lengths[..4].copy_from_slice(&json.to_be_bytes());
            lengths[4..].copy_from_slice(&blob.to_be_bytes());
            Self {
                lengths: io::Cursor::new(lengths),
            }
        }
    }

    impl Read for OnlyLengths {
        fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
            let read = self.lengths.read(buffer)?;
            assert!(
                read > 0 || buffer.is_empty(),
                "the body was read although its length is over the limit"
            );
            Ok(read)
        }
    }

    fn round_trip<T: Serialize + DeserializeOwned>(message: &T, blob: &[u8]) -> (T, Vec<u8>) {
        let mut bytes = Vec::new();
        write_message(&mut bytes, message, blob).unwrap();
        read_message(&mut bytes.as_slice(), MAX_HOST_JSON)
            .unwrap()
            .unwrap()
    }

    #[test]
    fn a_length_over_the_limit_is_refused_before_the_body_is_read() {
        for (json, blob) in [
            (MAX_CLIENT_JSON as u32 + 1, 0),
            (u32::MAX, 0),
            (2, MAX_BLOB as u32 + 1),
            (2, u32::MAX),
        ] {
            let error =
                read_message::<ClientMessage>(&mut OnlyLengths::new(json, blob), MAX_CLIENT_JSON)
                    .unwrap_err();
            assert_eq!(error.kind(), io::ErrorKind::InvalidData, "{json} {blob}");
        }
    }

    #[test]
    fn a_truncated_message_is_an_error_at_every_length() {
        let mut bytes = Vec::new();
        write_message(&mut bytes, &ClientMessage::FrameTaken { seq: 7 }, b"blob").unwrap();
        for length in 1..bytes.len() {
            let error =
                read_message::<ClientMessage>(&mut &bytes[..length], MAX_CLIENT_JSON).unwrap_err();
            assert_eq!(error.kind(), io::ErrorKind::UnexpectedEof, "{length}");
        }
    }

    #[test]
    fn a_clean_end_between_messages_is_not_an_error() {
        let mut bytes = Vec::new();
        write_message(&mut bytes, &ClientMessage::FrameTaken { seq: 7 }, b"").unwrap();
        let mut input = bytes.as_slice();
        assert!(
            read_message::<ClientMessage>(&mut input, MAX_CLIENT_JSON)
                .unwrap()
                .is_some()
        );
        assert_eq!(
            read_message::<ClientMessage>(&mut input, MAX_CLIENT_JSON).unwrap(),
            None
        );
    }

    #[test]
    fn a_message_starts_with_its_two_lengths_in_big_endian() {
        let mut bytes = Vec::new();
        write_message(&mut bytes, &"ab", &[9, 8, 7]).unwrap();
        assert_eq!(
            bytes,
            [0, 0, 0, 4, 0, 0, 0, 3, b'"', b'a', b'b', b'"', 9, 8, 7]
        );
    }

    #[test]
    fn messages_follow_each_other_with_their_blobs() {
        let frame = ServerMessage::Event(Event::Frame(FrameMeta {
            seq: 3,
            format: ImageFormat::Jpeg,
            css_width: 1200.0,
            css_height: 2596.5,
            frozen: Some(4),
            live: 6,
        }));
        let refused = ServerMessage::Reply {
            id: 2,
            result: Err(Error::new(ErrorCode::Conflict, "注釈中です")),
        };
        let mut bytes = Vec::new();
        write_message(&mut bytes, &frame, &[1, 2, 3]).unwrap();
        write_message(&mut bytes, &refused, b"").unwrap();
        let mut input = bytes.as_slice();
        assert_eq!(
            read_message(&mut input, MAX_HOST_JSON).unwrap(),
            Some((frame, vec![1, 2, 3]))
        );
        assert_eq!(
            read_message(&mut input, MAX_HOST_JSON).unwrap(),
            Some((refused, Vec::new()))
        );
    }

    #[test]
    fn every_reply_survives_the_wire() {
        for reply in [
            Reply::Done,
            Reply::Console(Vec::new()),
            Reply::Network(Vec::new()),
            Reply::Value(serde_json::json!([1, {"kind": "done"}, null])),
            Reply::Shot(Shot {
                path: "/tmp/a.png".into(),
                width: 780,
                height: 1688,
                trial: None,
            }),
            Reply::Feedback(Feedback::default()),
            Reply::Prompt(PromptDraft {
                revision: 4,
                text: "本文".into(),
                screenshots: vec!["/tmp/a.png".into()],
                shortened: true,
            }),
        ] {
            let message = ServerMessage::Reply {
                id: 1,
                result: Ok(reply),
            };
            assert_eq!(round_trip(&message, b""), (message, Vec::new()));
        }
    }

    #[test]
    fn a_request_carries_its_protocol_version() {
        let message = ClientMessage::Request {
            id: 9,
            protocol_version: PROTOCOL_VERSION,
            request: Request::FeedbackAdd {
                frame: 5,
                mark: MarkRequest::Element(Target::Point { x: 1.5, y: 2.5 }),
                comment: "余白を広げる".into(),
            },
            comes_back_after_a_cut: false,
        };
        assert_eq!(round_trip(&message, b"").0, message);
        assert_eq!(
            serde_json::to_value(&message).unwrap()["request"]["protocol_version"],
            1
        );
    }

    #[test]
    fn a_resize_carries_only_the_side_that_was_changed() {
        for (sent, width, height) in [
            (serde_json::json!({"width": 500}), Some(500), None),
            (serde_json::json!({"height": 600}), None, Some(600)),
            (serde_json::json!({}), None, None),
        ] {
            let resize = Request::Resize { width, height };
            let read: Request =
                serde_json::from_value(serde_json::json!({ "resize": sent })).unwrap();
            assert_eq!(read, resize);
            assert_eq!(round_trip(&resize, b"").0, resize);
        }
    }

    #[test]
    fn an_input_names_its_stretch_and_every_other_button_held() {
        let input = Request::Input {
            live: 7,
            event: InputEvent::Press {
                x: 1.0,
                y: 2.0,
                button: Button::Right,
                count: 1,
                held: vec![Button::Left, Button::Middle],
                mods: Mods::default(),
            },
        };
        assert_eq!(round_trip(&input, b"").0, input);
        let sent = serde_json::to_value(&input).unwrap();
        assert_eq!(sent["input"]["live"], 7);
        let held = &sent["input"]["event"]["press"]["held"];
        assert_eq!(*held, serde_json::json!(["left", "middle"]));
    }

    #[test]
    fn an_aimed_request_carries_its_target_and_the_request_in_both_directions() {
        let url = "http://localhost:3000/?token=[非表示]";
        let (step, viewport) = (HistoryStep::Reload, None);
        for (request, on_the_wire) in [
            (Request::Unfreeze, serde_json::json!("unfreeze")),
            (
                Request::History { step },
                serde_json::json!({"history": {"step": "reload"}}),
            ),
            (
                Request::Restart { browser: None },
                serde_json::json!({"restart": {"browser": null}}),
            ),
            (
                Request::Open {
                    url: url.into(),
                    viewport,
                },
                serde_json::json!({"open": {"url": url, "viewport": null}}),
            ),
        ] {
            let aimed = request.clone().at(7);
            assert_eq!(aimed.inside(), &request);
            assert_eq!(request.inside(), &request);
            assert_eq!(serde_json::to_value(&request).unwrap(), on_the_wire);
            let on_the_wire = serde_json::json!({"at": {"target": 7, "request": on_the_wire}});
            assert_eq!(serde_json::to_value(&aimed).unwrap(), on_the_wire);
            assert_eq!(
                serde_json::from_value::<Request>(on_the_wire).unwrap(),
                aimed
            );
            let message = ClientMessage::Request {
                id: 9,
                protocol_version: PROTOCOL_VERSION,
                request: aimed,
                comes_back_after_a_cut: false,
            };
            assert_eq!(round_trip(&message, b"").0, message);
        }
    }

    #[test]
    fn a_view_tells_the_number_of_its_target() {
        let view = SessionView {
            target: 12,
            ..crate::testkit::session_view()
        };
        let message = ServerMessage::Event(Event::Session(Box::new(view)));
        assert_eq!(round_trip(&message, b"").0, message);
        let sent = serde_json::to_value(&message).unwrap();
        assert_eq!(sent["event"]["data"]["target"], 12);
    }

    #[test]
    fn a_blob_over_the_limit_is_not_written() {
        let mut out = Vec::new();
        let error = write_message(&mut out, &"x", &vec![0; MAX_BLOB + 1]).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::InvalidData);
        assert!(out.is_empty());
    }
}
