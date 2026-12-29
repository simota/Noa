use std::borrow::Cow;
use std::collections::{BTreeMap, HashMap, VecDeque};
use std::ops::Range;
use std::time::{SystemTime, UNIX_EPOCH};

use serde::Serialize;
use serde_json::Value;

use crate::browser::CdpEvent;
use crate::error::{Error, ErrorCode, Result};
use crate::limits::{
    MAX_BODY_CHARS, MAX_CONSOLE, MAX_DIALOGS, MAX_HOST_JSON, MAX_NETWORK, MAX_REPORTED,
    MAX_TEXT_CHARS, MAX_URL_CHARS,
};
use crate::model::{
    ConsoleEntry, ConsoleFilter, ConsoleSource, Dialog, Level, Moment, NetworkEntry, NetworkFilter,
    Observed,
};
use crate::redact;

const MAX_RING_BYTES: usize = 3 * 1024 * 1024;
const MAX_ENTRY_BYTES: usize = 256 * 1024;
const MAX_NAME_CHARS: usize = 128;
const READ_AHEAD: usize = 4;
pub(super) const ABORTED: &str = "net::ERR_ABORTED";
// v8/src/inspector/value-mirror.cc, abbreviateString: the first 50 units, an ellipsis, the last 49.
const V8_ABBREVIATED_UNITS: usize = 100;
const V8_UNITS_BEFORE_ELLIPSIS: usize = 50;
pub(super) const BODY_IS_ON_ITS_WAY: &str =
    "まだ受信しています。終わってからもう一度実行してください";
pub(super) const BODY_IS_GONE: &str = "応答の本文は残っていません。ページを移動すると消え、大きすぎる本文は残りません。読むにはもう一度通信してください";
const CUT: char = '…';
const NAMES_OF_SECRETS: [&str; 9] = [
    "authorization",
    "cookie",
    "token",
    "secret",
    "api-key",
    "apikey",
    "password",
    "session",
    "csrf",
];
const NAMES_THAT_HIDE_THE_NEXT: [&str; 4] = [
    "Authorization",
    "Proxy-Authorization",
    "Cookie",
    "Set-Cookie",
];
const WORDED_BY_THE_PROTOCOL: [&str; 4] = ["type", "subtype", "objectId", "overflow"];
// https://www.unicode.org/reports/tr14/#Table1: the classes BK, CR, LF and NL always break a line.
const LINE_BREAKS: [char; 7] = [
    '\n', '\u{b}', '\u{c}', '\r', '\u{85}', '\u{2028}', '\u{2029}',
];
const WELL_KNOWN_PHRASES: [&str; 7] = [
    "Invalid or unexpected token",
    "Unexpected token",
    "on 'DOMTokenList': The token provided",
    "which are not valid in tokens",
    "Refused to set unsafe header \"Cookie\"",
    "the 'cookie' property from",
    "the 'sessionStorage' property from",
];
// https://url.spec.whatwg.org/#special-scheme: these need no slashes before their host.
const SPECIAL_SCHEMES: [&str; 5] = ["http", "https", "ws", "wss", "ftp"];

const _: () = assert!(MAX_RING_BYTES + MAX_ENTRY_BYTES < MAX_HOST_JSON);

pub(super) fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |since| since.as_millis() as u64)
}

pub(super) fn text_of<'a>(value: &'a Value, key: &str) -> &'a str {
    value[key].as_str().unwrap_or_default()
}

pub(super) fn short(text: &str, most: usize) -> String {
    match redact::clip(text, most.saturating_sub(1)) {
        (mut cut, true) if text.chars().nth(most).is_some() => {
            cut.push(CUT);
            cut
        }
        _ => text.to_owned(),
    }
}

fn authority(address: &str) -> Range<usize> {
    let after_scheme = address
        .find([':', '/', '\\', '?', '#'])
        .filter(|&at| address[at..].starts_with(':'))
        .map_or(0, |colon| colon + 1);
    let host = address[after_scheme..].trim_start_matches(['/', '\\']);
    let start = address.len() - host.len();
    let end = host
        .find(['/', '\\', '?', '#'])
        .map_or(address.len(), |length| start + length);
    start..end
}

pub(super) fn shown_url(raw: &str) -> String {
    let (head, rest) = raw.split_at(authority(raw).end);
    let (rest, _) = redact::clip(rest, READ_AHEAD * MAX_URL_CHARS);
    let without_user_info = redact::url(head);
    short(
        &redact::url(&format!("{without_user_info}{rest}")),
        MAX_URL_CHARS,
    )
}

pub(super) fn path_in(address: &str) -> &str {
    let rest = &address[authority(address).end..];
    let end = rest.find(['?', '#']).unwrap_or(rest.len());
    &rest[..end]
}

pub(super) fn shown_text(raw: &str) -> String {
    match name_of_a_secret(raw) {
        Some(name) => hidden_as(name),
        None => shown_title(raw),
    }
}

pub(super) fn shown_title(raw: &str) -> String {
    let (raw, is_cut) = redact::clip(raw, READ_AHEAD * MAX_TEXT_CHARS);
    short(&with_shown_urls(&raw, is_cut), MAX_TEXT_CHARS)
}

/// A body as it may be shown, and whether it was cut and whether something in it is hidden.
pub(super) fn shown_body(raw: &str, mime: &str) -> (String, bool, bool) {
    let (ahead, is_cut_ahead) = redact::clip(raw, READ_AHEAD * MAX_BODY_CHARS);
    let body = redact::body(&ahead, mime);
    let shown = if redact::is_code(mime) {
        let is_an_address = |part: &str| part.contains("://") || part.starts_with(['/', '?', '.']);
        let parts = body.split_inclusive(['"', '\'', '`']);
        parts
            .map(|part| match is_an_address(part) {
                true => Cow::Owned(with_shown_urls(part, false)),
                false => Cow::Borrowed(part),
            })
            .collect()
    } else {
        with_shown_urls(&body, is_cut_ahead)
    };
    let is_redacted = shown != ahead;
    let (text, is_cut) = redact::clip(&shown, MAX_BODY_CHARS);
    (text, is_cut || is_cut_ahead, is_redacted)
}

fn hidden_as(name: &str) -> String {
    format!("（機密の可能性があるため非表示: {name}）")
}

fn name_of_a_secret(text: &str) -> Option<&'static str> {
    is_structured(text).then(|| name_held_by(text)).flatten()
}

fn is_structured(text: &str) -> bool {
    text.contains([':', '=', '[', '{', '"', '\'']) || text.contains(LINE_BREAKS)
}

fn name_held_by(text: &str) -> Option<&'static str> {
    name_within(text)?;
    let judged = WELL_KNOWN_PHRASES
        .iter()
        .fold(text.to_owned(), |text, phrase| {
            without_phrase(&text, phrase)
        });
    name_within(&judged)
}

fn add_strings<'a>(sent: &'a Value, strings: &mut Vec<Cow<'a, str>>) {
    match sent {
        Value::String(text) => strings.push(Cow::Borrowed(text)),
        Value::Array(parts) => parts.iter().for_each(|part| add_strings(part, strings)),
        Value::Object(fields) => fields
            .iter()
            .filter(|(field, _)| !WORDED_BY_THE_PROTOCOL.contains(&field.as_str()))
            .for_each(|(_, part)| add_strings(part, strings)),
        _ => {}
    }
}

fn strings_in(argument: &Value) -> Vec<Cow<'_, str>> {
    let mut strings = Vec::new();
    for (field, part) in argument.as_object().into_iter().flatten() {
        let is_a_value_of_the_page = field == "value" && !part.is_string();
        if is_a_value_of_the_page {
            strings.push(Cow::Owned(part.to_string()));
        } else if !WORDED_BY_THE_PROTOCOL.contains(&field.as_str()) {
            add_strings(part, &mut strings);
        }
    }
    let description = text_of(argument, "description");
    strings.retain(|text| text == description || !is_shortened_from(description, text));
    strings
}

fn is_shortened_from(whole: &str, text: &str) -> bool {
    before_abbreviation(text).is_some_and(|start| {
        let end = &text[start.len() + CUT.len_utf8()..];
        whole
            .split_once(start)
            .is_some_and(|(_, after)| after.contains(end))
    })
}

fn name_in_argument(argument: &Value, name_before: Option<&'static str>) -> Option<&'static str> {
    let strings = strings_in(argument);
    let is_judged = name_before.is_some()
        || matches!(text_of(argument, "type"), "object" | "function")
        || strings.iter().any(|text| is_structured(text));
    if !is_judged {
        return None;
    }
    let held: Vec<&str> = strings.iter().filter_map(|s| name_held_by(s)).collect();
    NAMES_OF_SECRETS
        .into_iter()
        .find(|name| held.contains(name))
        .or(name_before)
}

fn name_on_its_own(argument: &Value) -> Option<&'static str> {
    let text = argument["value"].as_str()?.trim();
    let name = text.strip_suffix([':', '=']).unwrap_or(text);
    NAMES_THAT_HIDE_THE_NEXT
        .iter()
        .any(|hiding| hiding.eq_ignore_ascii_case(name))
        .then(|| name_within(name))
        .flatten()
}

fn name_within(text: &str) -> Option<&'static str> {
    let text = as_header_name(text);
    NAMES_OF_SECRETS
        .into_iter()
        .find(|name| text.contains(name))
}

fn as_header_name(text: &str) -> String {
    text.to_ascii_lowercase().replace(['_', ' '], "-")
}

fn without_phrase(text: &str, phrase: &str) -> String {
    let mut kept = String::with_capacity(text.len());
    let mut rest = text;
    while let Some((before, after)) = rest.split_once(phrase) {
        kept.push_str(before);
        let is_part_of_a_word =
            after.starts_with(|next: char| next.is_alphanumeric() || matches!(next, '_' | '-'));
        let is_a_label = after.trim_start().starts_with([':', '=']);
        if is_part_of_a_word || is_a_label {
            kept.push_str(phrase);
        }
        rest = after;
    }
    kept.push_str(rest);
    kept
}

fn address_start(text: &str) -> Option<usize> {
    let is_slash = |c: char| matches!(c, '/' | '\\');
    let in_scheme = |c: char| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.');
    let in_path = |c: char| in_scheme(c) || is_slash(c) || matches!(c, '_' | '~' | '%');
    text.match_indices([':', '/', '\\'])
        .find_map(|(at, found)| {
            let before = &text[..at];
            let has_two_slashes =
                |text: &str| text.chars().take(2).filter(|&c| is_slash(c)).count() == 2;
            if found != ":" {
                let is_start = !before.ends_with(in_path) && has_two_slashes(&text[at..]);
                return is_start.then_some(at);
            }
            let run = &before[before.trim_end_matches(in_scheme).len()..];
            let scheme = run.trim_start_matches(|c: char| !c.is_ascii_alphabetic());
            let needs_no_slashes = SPECIAL_SCHEMES
                .iter()
                .any(|special| special.eq_ignore_ascii_case(scheme));
            let is_start =
                !scheme.is_empty() && (needs_no_slashes || has_two_slashes(&text[at + 1..]));
            is_start.then_some(at - scheme.len())
        })
}

fn without_user_info(text: &str, is_cut: bool) -> String {
    let mut shown = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(start) = address_start(rest) {
        let Range { start: from, end } = authority(&rest[start..]);
        let (from, end) = (start + from, start + end);
        shown.push_str(&rest[..from]);
        if is_cut && end == rest.len() {
            return shown;
        }
        let host = match rest[from..end].rfind('@') {
            Some(at) if at > 0 => from + at + 1,
            _ => from,
        };
        rest = &rest[host..];
    }
    shown.push_str(rest);
    shown
}

fn with_shown_urls(text: &str, is_cut: bool) -> String {
    let ends_an_address = |c: char| c.is_whitespace() || matches!(c, '"' | '<' | '>');
    let mut shown = String::with_capacity(text.len());
    for word in text.split_inclusive(ends_an_address) {
        let (word, after) = word.split_at(word.find(ends_an_address).unwrap_or(word.len()));
        let has_parameters = word.contains(['?', '#']);
        let word = if has_parameters {
            redact::url(word)
        } else {
            word.to_owned()
        };
        shown.push_str(&without_user_info(&word, is_cut && after.is_empty()));
        shown.push_str(after);
    }
    shown
}

fn one_based(value: &Value) -> Option<u32> {
    u32::try_from(value.as_u64()?).ok()?.checked_add(1)
}

#[derive(Default)]
struct Source {
    url: Option<String>,
    line: Option<u32>,
    column: Option<u32>,
}

impl Source {
    fn at(place: &Value) -> Self {
        let url = text_of(place, "url");
        Self {
            url: (!url.is_empty()).then(|| shown_url(url)),
            line: one_based(&place["lineNumber"]),
            column: one_based(&place["columnNumber"]),
        }
    }

    fn of(details: &Value) -> Self {
        match details["stackTrace"]["callFrames"].get(0) {
            Some(top) => Self::at(top),
            None => Self::at(details),
        }
    }
}

fn before_abbreviation(value: &str) -> Option<&str> {
    let mut units = 0;
    let (middle, _) = value.char_indices().find(|&(_, character)| {
        let is_middle = units == V8_UNITS_BEFORE_ELLIPSIS;
        units += character.len_utf16();
        is_middle
    })?;
    let (start, rest) = value.split_at(middle);
    let is_abbreviated =
        rest.starts_with(CUT) && value.encode_utf16().count() == V8_ABBREVIATED_UNITS;
    is_abbreviated.then_some(start)
}

fn shown_property(property: &Value) -> String {
    let value = text_of(property, "value");
    match text_of(property, "type") {
        "string" => match before_abbreviation(value) {
            Some(start) => format!("{:?}", format!("{start}{CUT}")),
            None => format!("{value:?}"),
        },
        "function" => "ƒ".to_owned(),
        _ => value.to_owned(),
    }
}

fn shown_preview(preview: &Value) -> Option<String> {
    let properties = preview["properties"].as_array()?;
    let array = text_of(preview, "subtype") == "array";
    let mut parts: Vec<String> = properties
        .iter()
        .map(|property| {
            let value = shown_property(property);
            if array {
                value
            } else {
                format!("{}: {value}", text_of(property, "name"))
            }
        })
        .collect();
    if preview["overflow"] == true {
        parts.push(CUT.to_string());
    }
    let parts = parts.join(", ");
    Some(match (array, text_of(preview, "description")) {
        (true, _) => format!("[{parts}]"),
        (false, "" | "Object") => format!("{{{parts}}}"),
        (false, class) => format!("{class} {{{parts}}}"),
    })
}

fn written(object: &Value) -> String {
    if let Some(value) = object.get("value") {
        return match value {
            Value::String(text) => text.clone(),
            other => other.to_string(),
        };
    }
    if let Some(text) = object["unserializableValue"].as_str() {
        return text.to_owned();
    }
    let plain = matches!(text_of(object, "subtype"), "" | "array") && object["type"] == "object";
    if plain && let Some(shown) = shown_preview(&object["preview"]) {
        return shown;
    }
    match object["description"].as_str() {
        Some(description) => description.to_owned(),
        None => text_of(object, "type").to_owned(),
    }
}

fn shown_arguments(arguments: &[Value]) -> String {
    let mut name_before = None;
    let mut shown = Vec::with_capacity(arguments.len());
    for argument in arguments {
        shown.push(match name_in_argument(argument, name_before) {
            Some(name) => hidden_as(name),
            None => shown_title(&written(argument)),
        });
        name_before = name_on_its_own(argument);
    }
    short(&shown.join(" "), MAX_TEXT_CHARS)
}

pub(super) fn shown_exception(details: &Value) -> String {
    let exception = &details["exception"];
    if exception.is_null() {
        return shown_text(text_of(details, "text"));
    }
    if let Some(description) = exception["description"].as_str() {
        return match name_in_argument(exception, None) {
            Some(name) => hidden_as(name),
            None => shown_title(description),
        };
    }
    let text = shown_text(text_of(details, "text"));
    let thrown = shown_arguments(std::slice::from_ref(exception));
    short(&format!("{text} {thrown}"), MAX_TEXT_CHARS)
}

trait Numbered {
    fn seq(&self) -> u64;
}

impl Numbered for ConsoleEntry {
    fn seq(&self) -> u64 {
        self.seq
    }
}

impl Numbered for NetworkEntry {
    fn seq(&self) -> u64 {
        self.seq
    }
}

fn json_bytes(entry: &impl Serialize) -> usize {
    serde_json::to_vec(entry).map_or(MAX_ENTRY_BYTES, |json| json.len() + 1)
}

struct Ring<T> {
    entries: VecDeque<(T, usize)>,
    bytes: usize,
    most: usize,
    dropped_before: u64,
}

impl<T: Numbered + Serialize + Clone> Ring<T> {
    fn new(most: usize) -> Self {
        Self {
            entries: VecDeque::new(),
            bytes: 0,
            most,
            dropped_before: 0,
        }
    }

    fn push(&mut self, entry: T) {
        let bytes = json_bytes(&entry);
        self.bytes += bytes;
        self.entries.push_back((entry, bytes));
        self.drop_oldest();
    }

    fn change(&mut self, seq: u64, change: impl FnOnce(&mut T)) -> bool {
        let Ok(at) = self.entries.binary_search_by_key(&seq, |(e, _)| e.seq()) else {
            return false;
        };
        let (entry, bytes) = &mut self.entries[at];
        change(entry);
        self.bytes -= *bytes;
        *bytes = json_bytes(entry);
        self.bytes += *bytes;
        self.drop_oldest();
        true
    }

    fn drop_oldest(&mut self) {
        while self.entries.len() > self.most || self.bytes > MAX_RING_BYTES {
            let Some((entry, bytes)) = self.entries.pop_front() else {
                return;
            };
            self.bytes -= bytes;
            self.dropped_before = entry.seq();
        }
    }

    fn oldest(&self) -> u64 {
        self.entries.front().map_or(0, |(entry, _)| entry.seq())
    }

    fn newest_matching(&self, limit: Option<usize>, matches: impl Fn(&T) -> bool) -> Vec<T> {
        let mut found: Vec<T> = self
            .entries
            .iter()
            .rev()
            .map(|(entry, _)| entry)
            .filter(|entry| matches(entry))
            .take(limit.unwrap_or(self.most))
            .cloned()
            .collect();
        found.reverse();
        found
    }
}

fn bound_headers(entry: &mut NetworkEntry) {
    let mut bytes = json_bytes(entry);
    while bytes > MAX_ENTRY_BYTES {
        let headers = [&mut entry.response_headers, &mut entry.request_headers];
        match headers.into_iter().find_map(Vec::pop) {
            Some(header) => bytes = bytes.saturating_sub(json_bytes(&header)),
            None => return,
        }
    }
}

struct Unfinished {
    seq: u64,
    since: f64,
}

/// Where the browser keeps the body of a request. Another session, as that of a
/// frame of another site, does not know it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct BodyPlace {
    pub session: Option<String>,
    pub request: String,
}

struct Failure {
    at: u64,
    is_abort: bool,
}

#[derive(Default)]
struct Course {
    changed_at: u64,
    failure: Option<Failure>,
}

pub struct Recorder {
    console: Ring<ConsoleEntry>,
    network: Ring<NetworkEntry>,
    console_seq: u64,
    network_seq: u64,
    unfinished: HashMap<String, Unfinished>,
    bodies: BTreeMap<u64, BodyPlace>,
    courses: BTreeMap<u64, Course>,
    lost_changes_until: u64,
    dialogs: VecDeque<(u64, Dialog)>,
}

impl Default for Recorder {
    fn default() -> Self {
        Self::new()
    }
}

impl Recorder {
    pub fn new() -> Self {
        Self {
            console: Ring::new(MAX_CONSOLE),
            network: Ring::new(MAX_NETWORK),
            console_seq: 0,
            network_seq: 0,
            unfinished: HashMap::new(),
            bodies: BTreeMap::new(),
            courses: BTreeMap::new(),
            lost_changes_until: 0,
            dialogs: VecDeque::new(),
        }
    }

    pub fn on_event(&mut self, event: &CdpEvent) -> bool {
        let params = &event.params;
        match event.method.as_str() {
            "Runtime.consoleAPICalled" => self.on_console_call(params),
            "Runtime.exceptionThrown" => self.on_exception(params),
            "Log.entryAdded" => self.on_log(&params["entry"]),
            "Network.requestWillBeSent" => self.on_request(event.session.as_deref(), params),
            "Network.responseReceived" => self.on_response(params),
            "Network.loadingFinished" => self.on_finished(params),
            "Network.loadingFailed" => self.on_failed(params),
            _ => false,
        }
    }

    pub fn note(&mut self, level: Level, text: &str) {
        self.log(
            level,
            ConsoleSource::Preview,
            shown_title(text),
            Source::default(),
            None,
        );
    }

    pub fn console(&self, filter: &ConsoleFilter) -> Vec<ConsoleEntry> {
        self.console
            .newest_matching(filter.limit, |entry| filter.matches(entry))
    }

    pub fn network(&self, filter: &NetworkFilter) -> Vec<NetworkEntry> {
        self.network
            .newest_matching(filter.limit, |entry| filter.matches(entry))
    }

    pub fn seqs(&self) -> (u64, u64) {
        (self.console_seq, self.network_seq)
    }

    pub(super) fn unfinished(&self) -> usize {
        self.unfinished.len()
    }

    pub(super) fn failures_since(&self, since: Moment) -> (usize, usize) {
        // The browser asks for an icon that no page names only once, so that its
        // failure would look like one that a second time no longer has.
        let is_the_icon = |url: &str| {
            let path = url.split(['?', '#']).next().unwrap_or_default();
            path.ends_with("/favicon.ico")
        };
        let observed = self.observe(since, true);
        let errors = observed.console.iter().filter_map(|e| e.url.as_deref());
        let failures = observed.network.iter().map(|entry| entry.url.as_str());
        (
            observed.errors - errors.filter(|url| is_the_icon(url)).count(),
            observed.failed_requests - failures.filter(|url| is_the_icon(url)).count(),
        )
    }

    pub(super) fn on_dialog(&mut self, kind: &str, raw_message: &str, accepted: bool) {
        let message = shown_text(raw_message);
        let done = if accepted && kind != "beforeunload" {
            "ダイアログを受け入れました"
        } else {
            "ダイアログを閉じました"
        };
        self.note(Level::Warning, &format!("{done}（{kind}）: {message}"));
        if self.dialogs.len() == MAX_DIALOGS {
            self.dialogs.pop_front();
        }
        let dialog = Dialog {
            kind: short(kind, MAX_NAME_CHARS),
            message,
            accepted,
        };
        self.dialogs.push_back((self.console_seq, dialog));
    }

    pub(super) fn observe(&self, since: Moment, with_entries: bool) -> Observed {
        let errors = ConsoleFilter {
            after: Some(since.console),
            min_level: Some(Level::Error),
            ..Default::default()
        };
        let failures = |is_abort: bool| {
            self.courses.iter().filter(move |(_, course)| {
                let failure = course.failure.as_ref();
                failure.is_some_and(|f| f.is_abort == is_abort && f.at > since.network)
            })
        };
        let errors = self.console(&errors);
        let mut observed = Observed {
            errors: errors.len(),
            failed_requests: failures(false).count(),
            aborted_requests: failures(true).count(),
            pending_requests: self.unfinished.len(),
            history_gap: self.console.dropped_before > since.console
                || self.lost_changes_until > since.network,
            console_dropped_before: self.console.dropped_before,
            network_dropped_before: self.network.dropped_before,
            dialogs: self
                .dialogs
                .iter()
                .filter(|(at, _)| *at > since.console)
                .map(|(_, dialog)| dialog.clone())
                .collect(),
            ..Default::default()
        };
        if with_entries {
            let failed: Vec<u64> = failures(false).map(|(&seq, _)| seq).collect();
            observed.console = errors.into_iter().take(MAX_REPORTED).collect();
            observed.network = self.network.newest_matching(None, |entry| {
                let place = failed.binary_search(&entry.seq);
                place.is_ok_and(|place| place < MAX_REPORTED)
            });
        }
        observed
    }

    fn forget_the_dropped(&mut self) {
        let kept = self.courses.split_off(&self.network.oldest());
        let dropped = std::mem::replace(&mut self.courses, kept);
        for (seq, course) in dropped {
            let was_unfinished = self.unfinished.values().any(|open| open.seq == seq);
            let lost = if was_unfinished {
                self.network_seq
            } else {
                course.changed_at
            };
            self.lost_changes_until = self.lost_changes_until.max(lost);
        }
        let oldest = self.network.oldest();
        self.unfinished.retain(|_, open| open.seq >= oldest);
        self.bodies = self.bodies.split_off(&oldest);
    }

    /// The entry a body is asked for, and where the browser keeps the body.
    pub(super) fn body_of(&self, seq: u64) -> Result<(NetworkEntry, BodyPlace)> {
        let not_found = |message: String| Err(Error::new(ErrorCode::NotFound, message));
        let mut entries = self.network.entries.iter().map(|(entry, _)| entry);
        let Some(entry) = entries.find(|entry| entry.seq == seq) else {
            return not_found(format!(
                "番号 {seq} の通信はありません。network で番号を確かめてください"
            ));
        };
        if !entry.has_an_answer() {
            return Err(Error::new(ErrorCode::Conflict, BODY_IS_ON_ITS_WAY));
        }
        if let (None, Some(failure)) = (entry.status, &entry.failure) {
            return not_found(format!("応答を受け取っていません: {failure}"));
        }
        if matches!(entry.status, Some(300..=399)) && !self.bodies.contains_key(&seq) {
            return not_found("別のアドレスへ転送する応答の本文は読めません".into());
        }
        match self.bodies.get(&seq) {
            Some(place) => Ok((entry.clone(), place.clone())),
            None => not_found(BODY_IS_GONE.into()),
        }
    }

    pub(super) fn forget_the_bodies(&mut self) {
        self.bodies.clear();
    }

    pub(super) fn abandon_requests(&mut self, reason: &str) {
        for (_, unfinished) in std::mem::take(&mut self.unfinished) {
            self.change_request(unfinished.seq, true, |entry| {
                entry.failure = Some(shown_text(reason));
            });
        }
    }

    fn log(
        &mut self,
        level: Level,
        source: ConsoleSource,
        text: String,
        place: Source,
        at_ms: Option<f64>,
    ) {
        self.console_seq += 1;
        self.console.push(ConsoleEntry {
            seq: self.console_seq,
            level,
            source,
            text,
            url: place.url,
            line: place.line,
            column: place.column,
            at_ms: at_ms.map_or_else(now_ms, |at| at as u64),
        });
    }

    fn on_console_call(&mut self, params: &Value) -> bool {
        let level = match text_of(params, "type") {
            "clear" | "endGroup" => return false,
            "error" | "assert" => Level::Error,
            "warning" => Level::Warning,
            "debug" => Level::Debug,
            _ => Level::Info,
        };
        let arguments = params["args"].as_array().map_or(&[][..], Vec::as_slice);
        self.log(
            level,
            ConsoleSource::Console,
            shown_arguments(arguments),
            Source::of(params),
            params["timestamp"].as_f64(),
        );
        true
    }

    fn on_exception(&mut self, params: &Value) -> bool {
        let details = &params["exceptionDetails"];
        self.log(
            Level::Error,
            ConsoleSource::Exception,
            shown_exception(details),
            Source::of(details),
            params["timestamp"].as_f64(),
        );
        true
    }

    fn on_log(&mut self, entry: &Value) -> bool {
        let level = match text_of(entry, "level") {
            "error" => Level::Error,
            "warning" => Level::Warning,
            "verbose" => Level::Debug,
            _ => Level::Info,
        };
        self.log(
            level,
            ConsoleSource::Browser,
            shown_text(text_of(entry, "text")),
            Source::of(entry),
            entry["timestamp"].as_f64(),
        );
        true
    }

    fn change_request(
        &mut self,
        seq: u64,
        is_abort: bool,
        change: impl FnOnce(&mut NetworkEntry),
    ) -> bool {
        let mut has_failed = false;
        let changed = self.network.change(seq, |entry| {
            change(entry);
            bound_headers(entry);
            has_failed = entry.has_failed();
        });
        if changed {
            self.network_seq += 1;
            let at = self.network_seq;
            let course = self.courses.entry(seq).or_default();
            course.changed_at = at;
            if has_failed {
                course.failure.get_or_insert(Failure { at, is_abort });
            }
            self.forget_the_dropped();
        }
        changed
    }

    fn on_request(&mut self, session: Option<&str>, params: &Value) -> bool {
        let id = text_of(params, "requestId");
        let since = params["timestamp"].as_f64().unwrap_or_default();
        let redirect = &params["redirectResponse"];
        if let Some(earlier) = self.unfinished.remove(id) {
            if redirect.is_null() {
                self.unfinished.insert(id.to_owned(), earlier);
                return false;
            }
            self.bodies.remove(&earlier.seq);
            self.change_request(earlier.seq, false, |entry| {
                add_response(entry, redirect);
                finish(entry, earlier.since, since, &redirect["encodedDataLength"]);
            });
        }
        let request = &params["request"];
        self.network_seq += 1;
        let mut entry = NetworkEntry {
            seq: self.network_seq,
            method: short(text_of(request, "method"), MAX_NAME_CHARS),
            url: shown_url(text_of(request, "url")),
            kind: short(text_of(params, "type"), MAX_NAME_CHARS),
            status: None,
            mime: None,
            started_ms: params["wallTime"]
                .as_f64()
                .map_or_else(now_ms, |seconds| (seconds * 1_000.0) as u64),
            duration_ms: None,
            size: None,
            failure: None,
            request_headers: redact::headers(&request["headers"]),
            response_headers: Vec::new(),
        };
        bound_headers(&mut entry);
        self.network.push(entry);
        let changed_at = self.network_seq;
        let course = Course {
            changed_at,
            failure: None,
        };
        self.courses.insert(self.network_seq, course);
        let place = BodyPlace {
            session: session.map(str::to_owned),
            request: id.to_owned(),
        };
        self.bodies.insert(self.network_seq, place);
        self.forget_the_dropped();
        self.unfinished.insert(
            id.to_owned(),
            Unfinished {
                seq: self.network_seq,
                since,
            },
        );
        true
    }

    fn on_response(&mut self, params: &Value) -> bool {
        let Some(open) = self.unfinished.get(text_of(params, "requestId")) else {
            return false;
        };
        self.change_request(open.seq, false, |entry| {
            add_response(entry, &params["response"]);
            if let Some(kind) = params["type"].as_str() {
                entry.kind = short(kind, MAX_NAME_CHARS);
            }
        })
    }

    fn on_finished(&mut self, params: &Value) -> bool {
        let Some(open) = self.unfinished.remove(text_of(params, "requestId")) else {
            return false;
        };
        let until = params["timestamp"].as_f64().unwrap_or(open.since);
        self.change_request(open.seq, false, |entry| {
            finish(entry, open.since, until, &params["encodedDataLength"]);
        })
    }

    fn on_failed(&mut self, params: &Value) -> bool {
        let Some(open) = self.unfinished.remove(text_of(params, "requestId")) else {
            return false;
        };
        let until = params["timestamp"].as_f64().unwrap_or(open.since);
        let causes = [
            text_of(params, "errorText"),
            text_of(params, "blockedReason"),
            text_of(&params["corsErrorStatus"], "corsError"),
        ];
        let is_abort = params["canceled"] == true || causes[0] == ABORTED;
        let named: Vec<&str> = causes.into_iter().filter(|c| !c.is_empty()).collect();
        self.change_request(open.seq, is_abort, |entry| {
            finish(entry, open.since, until, &Value::Null);
            entry.failure = Some(if named.is_empty() {
                "読み込みに失敗しました".to_owned()
            } else {
                short(&named.join(" / "), MAX_TEXT_CHARS)
            });
        })
    }
}

fn add_response(entry: &mut NetworkEntry, response: &Value) {
    entry.status = response["status"]
        .as_u64()
        .and_then(|status| u16::try_from(status).ok())
        .filter(|&status| status > 0);
    let mime = text_of(response, "mimeType");
    entry.mime = (!mime.is_empty()).then(|| short(mime, MAX_NAME_CHARS));
    entry.response_headers = redact::headers(&response["headers"]);
}

fn finish(entry: &mut NetworkEntry, since: f64, until: f64, size: &Value) {
    entry.duration_ms = Some(((until - since) * 1_000.0).max(0.0));
    entry.size = size.as_f64().map(|bytes| bytes as u64);
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn event(method: &str, params: Value) -> CdpEvent {
        CdpEvent {
            session: Some("page".into()),
            method: method.into(),
            params,
        }
    }

    #[test]
    fn an_icon_that_only_the_browser_asked_for_is_no_failure_of_a_step() {
        let mut recorder = Recorder::new();
        let since = Moment {
            console: 0,
            network: 0,
            documents: 0,
        };
        for (id, url) in [("1", "http://h/favicon.ico"), ("2", "http://h/api")] {
            let request = json!({
                "requestId": id, "type": "Other", "timestamp": 1.0, "wallTime": 1.0,
                "request": {"url": url, "method": "GET", "headers": {}},
            });
            recorder.on_event(&event("Network.requestWillBeSent", request));
            let failure =
                json!({"requestId": id, "timestamp": 2.0, "errorText": "net::ERR_FAILED"});
            recorder.on_event(&event("Network.loadingFailed", failure));
            let entry = json!({"entry": {"level": "error", "source": "network", "text": "failed", "url": url, "timestamp": 1.0}});
            recorder.on_event(&event("Log.entryAdded", entry));
        }
        assert_eq!(recorder.observe(since, false).failed_requests, 2);
        assert_eq!(recorder.failures_since(since), (1, 1));
    }

    fn log(recorder: &mut Recorder, kind: &str, args: Value) -> ConsoleEntry {
        assert!(recorder.on_event(&event(
            "Runtime.consoleAPICalled",
            json!({"type": kind, "args": args, "timestamp": 1_700_000_000_123.4,
            "stackTrace": {"callFrames": [
                {"url": "http://localhost/app.js?token=s3cret", "lineNumber": 9, "columnNumber": 4},
                {"url": "http://localhost/other.js", "lineNumber": 0, "columnNumber": 0}
            ]}}),
        )));
        recorder
            .console(&ConsoleFilter::default())
            .pop()
            .expect("an entry was recorded")
    }

    fn request(id: &str, url: &str, at: f64) -> CdpEvent {
        event(
            "Network.requestWillBeSent",
            json!({"requestId": id, "timestamp": at, "wallTime": 1_700_000_000.5, "type": "Fetch",
                "request": {"url": url, "method": "GET", "headers": {"Accept": "*/*"}}}),
        )
    }

    fn requests(recorder: &Recorder) -> Vec<NetworkEntry> {
        recorder.network(&NetworkFilter::default())
    }

    fn failed(id: &str, error: &str, is_canceled: bool) -> CdpEvent {
        event(
            "Network.loadingFailed",
            json!({"requestId": id, "timestamp": 9.0, "errorText": error, "canceled": is_canceled}),
        )
    }

    fn answered(id: &str, status: u16) -> CdpEvent {
        event(
            "Network.responseReceived",
            json!({"requestId": id, "response": {"status": status}}),
        )
    }

    fn moment(recorder: &Recorder) -> Moment {
        let (console, network) = recorder.seqs();
        Moment {
            console,
            network,
            documents: 0,
        }
    }

    #[test]
    fn a_request_that_fails_late_counts_once_and_an_earlier_failure_does_not() {
        let mut recorder = Recorder::new();
        for id in ["early", "late", "left", "open"] {
            recorder.on_event(&request(id, "http://localhost/api", 1.0));
        }
        recorder.on_event(&answered("early", 500));
        let since = moment(&recorder);
        let finished = json!({"requestId": "early", "timestamp": 2.0, "encodedDataLength": 1});
        recorder.on_event(&event("Network.loadingFinished", finished));
        recorder.on_event(&answered("late", 503));
        recorder.on_event(&failed("late", "net::ERR_FAILED", false));
        recorder.on_event(&failed("left", ABORTED, true));
        let observed = recorder.observe(since, true);
        assert_eq!(observed.failed_requests, 1);
        assert_eq!(observed.aborted_requests, 1);
        assert_eq!(observed.pending_requests, 1);
        assert!(!observed.history_gap);
        assert_eq!(observed.network.len(), 1);
        assert_eq!(observed.network[0].status, Some(503));
        let later = recorder.observe(moment(&recorder), true);
        assert_eq!((later.failed_requests, later.aborted_requests), (0, 0));
        assert_eq!(later.network, []);
    }

    #[test]
    fn a_gap_is_told_when_something_after_the_moment_is_no_longer_kept() {
        let mut recorder = Recorder::new();
        let start = moment(&recorder);
        for number in 0..=MAX_NETWORK {
            let id = number.to_string();
            recorder.on_event(&request(&id, "http://localhost/api", 1.0));
        }
        let observed = recorder.observe(start, false);
        assert!(observed.history_gap);
        assert_eq!(observed.network_dropped_before, 1);
        assert!(!recorder.observe(moment(&recorder), false).history_gap);

        for _ in 0..=MAX_CONSOLE {
            recorder.note(Level::Error, "broken");
        }
        let observed = recorder.observe(start, true);
        assert_eq!(observed.console_dropped_before, 1);
        assert_eq!(observed.errors, MAX_CONSOLE);
        assert_eq!(observed.console.len(), MAX_REPORTED);
    }

    #[test]
    fn a_console_call_keeps_its_text_level_and_one_based_source() {
        let mut recorder = Recorder::new();
        let entry = log(
            &mut recorder,
            "warning",
            json!([{"type": "string", "value": "count"}, {"type": "number", "value": 3},
                {"type": "undefined"}, {"type": "number", "unserializableValue": "NaN"}]),
        );
        assert_eq!(entry.text, "count 3 undefined NaN");
        assert_eq!(entry.level, Level::Warning);
        assert_eq!(entry.source, ConsoleSource::Console);
        assert_eq!((entry.line, entry.column), (Some(10), Some(5)));
        assert_eq!(entry.at_ms, 1_700_000_000_123);
        let url = entry.url.unwrap();
        assert!(url.starts_with("http://localhost/app.js"), "{url}");
        assert!(!url.contains("s3cret"), "{url}");
    }

    #[test]
    fn a_logged_object_shows_its_preview() {
        let mut recorder = Recorder::new();
        let entry = log(
            &mut recorder,
            "log",
            json!([
                {"type": "object", "description": "Object", "preview": {"description": "Object", "overflow": true,
                    "properties": [{"name": "a", "type": "number", "value": "1"}, {"name": "b", "type": "string", "value": "x"}]}},
                {"type": "object", "subtype": "array", "description": "Array(2)", "preview": {"subtype": "array",
                    "description": "Array(2)", "overflow": false,
                    "properties": [{"name": "0", "type": "number", "value": "1"}, {"name": "1", "type": "number", "value": "2"}]}},
                {"type": "object", "subtype": "error", "description": "Error: no\n    at f", "preview": {"properties": []}}
            ]),
        );
        assert_eq!(entry.text, "{a: 1, b: \"x\", …} [1, 2] Error: no\n    at f");
        assert_eq!(entry.level, Level::Info);
    }

    #[test]
    fn an_uncaught_exception_keeps_its_stack_and_its_place() {
        let mut recorder = Recorder::new();
        assert!(recorder.on_event(&event(
            "Runtime.exceptionThrown",
            json!({"timestamp": 5.0, "exceptionDetails": {"text": "Uncaught", "url": "http://localhost/a.js",
                "lineNumber": 2, "columnNumber": 0,
                "exception": {"type": "object", "subtype": "error", "description": "TypeError: x is not a function"}}}),
        )));
        assert!(recorder.on_event(&event(
            "Runtime.exceptionThrown",
            json!({"exceptionDetails": {"text": "Uncaught (in promise)", "exception": {"type": "string", "value": "no"}}}),
        )));
        let entries = recorder.console(&ConsoleFilter::default());
        assert_eq!(entries[0].text, "TypeError: x is not a function");
        assert_eq!(entries[0].source, ConsoleSource::Exception);
        assert_eq!(entries[0].level, Level::Error);
        assert_eq!((entries[0].line, entries[0].column), (Some(3), Some(1)));
        assert_eq!(entries[1].text, "Uncaught (in promise) no");
    }

    #[test]
    fn a_browser_log_entry_and_a_notice_name_their_sources() {
        let mut recorder = Recorder::new();
        assert!(recorder.on_event(&event(
            "Log.entryAdded",
            json!({"entry": {"level": "error", "text": "Failed to load https://user:pw@h/a?page=1#x now",
                "url": "http://localhost/a?password=hunter2"}}),
        )));
        recorder.note(Level::Warning, "ポップアップを閉じました");
        let entries = recorder.console(&ConsoleFilter::default());
        assert_eq!(entries[0].source, ConsoleSource::Browser);
        let stored = serde_json::to_string(&entries).unwrap();
        for secret in ["pw@", "hunter2"] {
            assert!(!stored.contains(secret), "{secret} in {stored}");
        }
        assert!(entries[0].text.ends_with(" now"));
        assert_eq!(entries[1].source, ConsoleSource::Preview);
        assert_eq!(entries[1].level, Level::Warning);
    }

    #[test]
    fn a_request_is_joined_from_its_events_and_changes_in_place() {
        let mut recorder = Recorder::new();
        assert!(recorder.on_event(&request("1", "http://localhost/api", 10.0)));
        let first = recorder.seqs().1;
        assert!(recorder.on_event(&event(
            "Network.responseReceived",
            json!({"requestId": "1", "type": "XHR", "response": {"status": 201, "mimeType": "application/json",
                "headers": {"Server": "test"}}}),
        )));
        let second = recorder.seqs().1;
        assert!(recorder.on_event(&event(
            "Network.loadingFinished",
            json!({"requestId": "1", "timestamp": 10.25, "encodedDataLength": 512.0}),
        )));
        assert!(first < second && second < recorder.seqs().1);
        let [entry] = &requests(&recorder)[..] else {
            panic!("one entry")
        };
        assert_eq!(entry.seq, first);
        assert_eq!(entry.status, Some(201));
        assert_eq!(entry.kind, "XHR");
        assert_eq!(entry.mime.as_deref(), Some("application/json"));
        assert_eq!(entry.duration_ms, Some(250.0));
        assert_eq!(entry.size, Some(512));
        assert_eq!(entry.started_ms, 1_700_000_000_500);
        assert_eq!(entry.response_headers[0].value, "test");
    }

    #[test]
    fn a_failed_request_names_its_cause() {
        let mut recorder = Recorder::new();
        recorder.on_event(&request("1", "http://localhost/api", 1.0));
        assert!(recorder.on_event(&event(
            "Network.loadingFailed",
            json!({"requestId": "1", "timestamp": 1.5, "errorText": "net::ERR_FAILED",
                "corsErrorStatus": {"corsError": "MissingAllowOriginHeader"}}),
        )));
        let entry = &requests(&recorder)[0];
        assert_eq!(
            entry.failure.as_deref(),
            Some("net::ERR_FAILED / MissingAllowOriginHeader")
        );
        assert_eq!(entry.duration_ms, Some(500.0));
    }

    #[test]
    fn a_redirect_makes_two_entries() {
        let mut recorder = Recorder::new();
        recorder.on_event(&request("1", "http://localhost/old", 1.0));
        let mut second = request("1", "http://localhost/new", 1.5);
        second.params["redirectResponse"] = json!({"status": 302, "mimeType": "", "encodedDataLength": 90,
            "headers": {"Location": "/new", "Set-Cookie": "sid=s3cret"}});
        assert!(recorder.on_event(&second));
        recorder.on_event(&event(
            "Network.loadingFinished",
            json!({"requestId": "1", "timestamp": 2.0, "encodedDataLength": 10}),
        ));
        let entries = requests(&recorder);
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[0].url, "http://localhost/old");
        assert_eq!(entries[0].status, Some(302));
        assert_eq!(entries[0].duration_ms, Some(500.0));
        assert_eq!(entries[0].size, Some(90));
        assert_eq!(entries[1].url, "http://localhost/new");
        assert_eq!(entries[1].size, Some(10));
        assert!(entries[1].seq > entries[0].seq);
        assert!(!serde_json::to_string(&entries).unwrap().contains("s3cret"));
    }

    #[test]
    fn a_request_two_sessions_report_is_one_entry() {
        let mut recorder = Recorder::new();
        assert!(recorder.on_event(&request("1", "http://localhost/", 1.0)));
        assert!(!recorder.on_event(&request("1", "http://localhost/", 1.0)));
        assert_eq!(requests(&recorder).len(), 1);
    }

    #[test]
    fn no_stored_entry_contains_the_value_of_a_sensitive_header() {
        let secret = "s3cret-value";
        let headers = json!({"Authorization": secret, "Proxy-Authorization": secret, "cookie": secret,
            "Set-Cookie": secret, "X-Api-Key": secret, "X-CSRF-Token": secret, "X-Session-Id": secret, "Accept": "text/html"});
        let mut recorder = Recorder::new();
        let mut sent = request(
            "1",
            &format!("http://u:{secret}@h/?access_token={secret}"),
            1.0,
        );
        sent.params["request"]["headers"] = headers.clone();
        recorder.on_event(&sent);
        recorder.on_event(&event(
            "Network.responseReceived",
            json!({"requestId": "1", "response": {"status": 200, "headers": headers}}),
        ));
        for method in [
            "Network.requestWillBeSentExtraInfo",
            "Network.responseReceivedExtraInfo",
        ] {
            assert!(!recorder.on_event(&event(
                method,
                json!({"requestId": "1", "headers": {"Cookie": secret}, "headersText": secret})
            )));
        }
        let entries = requests(&recorder);
        assert_eq!(entries[0].request_headers.len(), 8);
        let stored = serde_json::to_string(&entries).unwrap();
        assert!(!stored.contains(secret), "{stored}");
        assert!(stored.contains("text/html"));
    }

    fn string(value: &str) -> Value {
        json!({"type": "string", "value": value})
    }

    fn object(description: &str, properties: Value) -> Value {
        json!({"type": "object", "description": description,
            "preview": {"description": description, "properties": properties}})
    }

    #[test]
    fn an_argument_with_the_name_of_a_secret_is_hidden_and_the_others_stay() {
        let property =
            |name: &str, value: &str| json!({"name": name, "type": "string", "value": value});
        let headers = json!([
            property("Accept", "text/html"),
            property("cookie", "a=dummy; b=\"dummy\""),
            {"name": "sessionId", "type": "number", "value": "31337"}
        ]);
        let pair = json!([property("name", "Cookie"), property("value", "dummy")]);
        let mut recorder = Recorder::new();
        for (hidden, name) in [
            (object("Object", headers.clone()), "cookie"),
            (object("AxiosHeaders", headers), "cookie"),
            (object("Object", pair), "cookie"),
            (string("Authorization: Bearer dummy"), "authorization"),
            (string("{\"X-Shop-Token\":\"dummy\"}"), "token"),
        ] {
            let arguments = json!([
                string("sent: 1"),
                hidden,
                {"type": "number", "value": 42},
                string("Accept: text/html")
            ]);
            let entry = log(&mut recorder, "warning", arguments);
            assert_eq!(
                entry.text,
                format!("sent: 1 （機密の可能性があるため非表示: {name}） 42 Accept: text/html")
            );
            assert_eq!(entry.level, Level::Warning);
            assert_eq!(entry.source, ConsoleSource::Console);
            assert_eq!((entry.line, entry.column), (Some(10), Some(5)));
        }
    }

    #[test]
    fn what_follows_a_hidden_argument_is_judged_by_itself() {
        let mut recorder = Recorder::new();
        let number = |value: u64| json!({"type": "number", "value": value});
        for (label, second, name, shown) in [
            ("sessionCount:", number(42), "session", "42"),
            ("tokenCount=", number(128), "token", "128"),
            ("Session expired:", number(401), "session", "401"),
            ("sessionState:", string("active"), "session", "active"),
            (
                "Authorization: Basic Zg==",
                string("HTTP 401"),
                "authorization",
                "HTTP 401",
            ),
        ] {
            let arguments = json!([string(label), second, string("retry")]);
            let entry = log(&mut recorder, "warning", arguments);
            let hidden = hidden_as(name);
            assert_eq!(entry.text, format!("{hidden} {shown} retry"), "{label}");
        }
        let both = json!([string("Cookie:"), string("token=dummy")]);
        let entry = log(&mut recorder, "warning", both);
        let expected = format!("{} {}", hidden_as("cookie"), hidden_as("token"));
        assert_eq!(entry.text, expected);
        let plain = json!([string("Accept:"), string("text/html")]);
        let entry = log(&mut recorder, "warning", plain);
        assert_eq!(entry.text, "Accept: text/html");
    }

    fn part(name: &str, value: &str) -> Value {
        json!({"name": name, "type": "string", "value": value})
    }

    fn word(text: &str) -> Value {
        json!({"type": "string", "description": text, "overflow": false, "properties": []})
    }

    fn logged_as(subtype: &str, class: &str, properties: Value, entries: Value) -> Value {
        json!({"type": "object", "subtype": subtype, "className": class, "description": class,
            "objectId": "1.token.1", "preview": {"type": "object", "subtype": subtype,
                "description": class, "overflow": false, "properties": properties, "entries": entries}})
    }

    fn with(mut argument: Value, place: &str, value: Value) -> Value {
        *argument.pointer_mut(place).unwrap() = value;
        argument
    }

    fn arguments_with_a_name() -> Vec<(&'static str, Value, &'static str)> {
        let dummy = || json!([part("0", "dummy")]);
        let entry = |key: &str, value: &str| json!([{"key": word(key), "value": word(value)}]);
        let nested = |preview: Value| {
            let inner =
                json!({"name": "a", "type": "object", "value": "Object", "valuePreview": preview});
            logged_as("", "Object", json!([inner]), json!([]))
        };
        let array = |properties| logged_as("array", "Array", properties, json!([]));
        let bytes = |properties| logged_as("typedarray", "Uint8Array", properties, json!([]));
        let map = |properties, entries| logged_as("map", "Map", properties, entries);
        let set = |properties, entries| logged_as("set", "Set", properties, entries);
        let object = |properties| logged_as("", "Object", properties, json!([]));
        let error = |properties| logged_as("error", "Error", properties, json!([]));
        let mut rows = vec![
            (
                "Object.assign([1], {Authorization: 'x'})",
                array(
                    json!([{"name": "0", "type": "number", "value": "1"}, part("Authorization", "dummy")]),
                ),
                "authorization",
            ),
            (
                "Object.assign([], {sessionId: 'x'})",
                array(json!([part("sessionId", "dummy")])),
                "session",
            ),
            (
                "a value of an array",
                array(json!([part("0", "Cookie"), part("1", "dummy")])),
                "cookie",
            ),
            (
                "a property of a typed array",
                bytes(
                    json!([{"name": "0", "type": "number", "value": "1"}, part("api_key", "dummy")]),
                ),
                "api-key",
            ),
            (
                "a value on a typed array",
                bytes(json!([part("note", "password dummy")])),
                "password",
            ),
            (
                "a property of a map",
                map(json!([part("csrf", "dummy")]), json!([])),
                "csrf",
            ),
            (
                "a value on a map",
                map(json!([part("a", "secret dummy")]), json!([])),
                "secret",
            ),
            (
                "a key of a map",
                map(json!([]), entry("Authorization", "dummy")),
                "authorization",
            ),
            (
                "a value of a map",
                map(json!([]), entry("a", "Cookie dummy")),
                "cookie",
            ),
            (
                "a property of a set",
                set(json!([part("apiKey", "dummy")]), json!([])),
                "apikey",
            ),
            (
                "a value on a set",
                set(json!([part("a", "token dummy")]), json!([])),
                "token",
            ),
            (
                "a value of a set",
                set(
                    json!([]),
                    json!([{"value": word("Cookie")}, {"value": word("dummy")}]),
                ),
                "cookie",
            ),
            (
                "a property of an object",
                object(json!([part("Authorization", "dummy")])),
                "authorization",
            ),
            (
                "a value of an object",
                object(json!([part("name", "Cookie"), part("value", "dummy")])),
                "cookie",
            ),
            (
                "a property of an error",
                error(json!([part("token", "dummy")])),
                "token",
            ),
            (
                "a value of an error",
                error(json!([part("header", "Cookie dummy")])),
                "cookie",
            ),
            (
                "a nested property",
                nested(
                    json!({"type": "object", "overflow": false, "properties": [part("Cookie", "dummy")]}),
                ),
                "cookie",
            ),
            (
                "a nested value",
                nested(
                    json!({"type": "object", "overflow": false, "properties": [part("a", "token dummy")]}),
                ),
                "token",
            ),
            (
                "a nested key",
                nested(
                    json!({"type": "object", "subtype": "map", "properties": [], "entries": entry("Cookie", "dummy")}),
                ),
                "cookie",
            ),
            (
                "a nested value of an entry",
                nested(
                    json!({"type": "object", "subtype": "map", "properties": [], "entries": entry("a", "secret dummy")}),
                ),
                "secret",
            ),
            (
                "a nested description",
                nested(
                    json!({"type": "object", "description": "SessionStore", "properties": dummy()}),
                ),
                "session",
            ),
            (
                "a property before what is left out",
                with(
                    array(json!([part("0", "a"), part("Cookie", "dummy")])),
                    "/preview/overflow",
                    json!(true),
                ),
                "cookie",
            ),
            (
                "a value before what is left out",
                with(
                    array(json!([part("0", "token"), part("1", "dummy")])),
                    "/preview/overflow",
                    json!(true),
                ),
                "token",
            ),
            (
                "a description without a preview",
                json!({"type": "object", "className": "Object", "description": "SessionStore dummy"}),
                "session",
            ),
            (
                "a class name without a preview",
                json!({"type": "object", "className": "SessionStore", "description": "dummy"}),
                "session",
            ),
            (
                "a function without a preview",
                json!({"type": "function", "className": "Function", "description": "token => dummy"}),
                "token",
            ),
            (
                "a name in an object given by its value",
                json!({"type": "object", "value": {"type": "dummy", "a": [{"Authorization": "dummy"}]}}),
                "authorization",
            ),
            (
                "a value in an object given by its value",
                json!({"type": "object", "value": {"type": "Cookie", "value": "dummy"}}),
                "cookie",
            ),
            (
                "a text",
                json!({"type": "string", "value": "Cookie: dummy"}),
                "cookie",
            ),
            (
                "a symbol",
                json!({"type": "symbol", "description": "Symbol(token=dummy)"}),
                "token",
            ),
        ];
        for (subtype, class) in [
            ("array", "TokenList"),
            ("typedarray", "TokenBytes"),
            ("map", "TokenMap"),
            ("set", "TokenSet"),
            ("", "TokenStore"),
            ("error", "TokenError"),
        ] {
            let plain = logged_as(subtype, "Plain", dummy(), json!([]));
            for place in ["/className", "/description", "/preview/description"] {
                rows.push((class, with(plain.clone(), place, json!(class)), "token"));
            }
        }
        rows
    }

    #[test]
    fn a_name_anywhere_in_what_the_browser_sent_hides_the_whole_argument() {
        for (case, argument, name) in arguments_with_a_name() {
            let mut recorder = Recorder::new();
            let arguments = json!([string("before"), argument, string("after")]);
            let entry = log(&mut recorder, "log", arguments);
            let hidden = hidden_as(name);
            assert_eq!(entry.text, format!("before {hidden} after"), "{case}");
            recorder.on_event(&event(
                "Runtime.exceptionThrown",
                json!({"exceptionDetails": {"text": "Uncaught", "exception": argument}}),
            ));
            let entries = recorder.console(&ConsoleFilter::default());
            assert!(entries[1].text.ends_with(&hidden), "{case}: {entries:?}");
            let stored = serde_json::to_string(&entries).unwrap();
            assert!(!stored.contains("dummy"), "{case}: {stored}");
        }
    }

    #[test]
    fn an_argument_without_a_name_is_shown_as_before() {
        let number =
            |name: &str, value: &str| json!({"name": name, "type": "number", "value": value});
        let two = || json!([number("0", "1"), number("1", "2")]);
        let words = json!([{"key": word("a"), "value": word("b")}]);
        let array = logged_as("array", "Array", two(), json!([]));
        let message = "Unexpected token '<', \"<!DOCTYPE \"... is not valid JSON";
        let stack = format!("SyntaxError: {message}\n    at JSON.parse (<anonymous>)");
        let abbreviated: String = stack.chars().take(50).chain(['…']).collect();
        let error = json!([part("stack", &abbreviated), part("message", message)]);
        for (argument, shown) in [
            (array.clone(), "[1, 2]"),
            (with(array, "/preview/overflow", json!(true)), "[1, 2, …]"),
            (
                logged_as("typedarray", "Uint8Array(2)", two(), json!([])),
                "Uint8Array(2)",
            ),
            (logged_as("map", "Map(1)", json!([]), words), "Map(1)"),
            (
                logged_as("", "Object", json!([number("a", "1")]), json!([])),
                "{a: 1}",
            ),
            (
                with(
                    logged_as("error", "SyntaxError", error, json!([])),
                    "/description",
                    json!(stack),
                ),
                &stack,
            ),
        ] {
            let mut recorder = Recorder::new();
            assert_eq!(log(&mut recorder, "log", json!([argument])).text, shown);
        }
    }

    #[test]
    fn a_shortened_copy_of_the_description_adds_no_name_to_it() {
        let message = "Failed to execute 'add' on 'DOMTokenList': The token provided ('a b') contains HTML space characters, which are not valid in tokens.";
        let stack = format!("InvalidCharacterError: {message}\n    at <anonymous>:1:89");
        let error = |message: &str| {
            let copies = json!([
                part(
                    "stack",
                    "InvalidCharacterError: Failed to execute 'add' on … are not valid in tokens.\n    at <anonymous>:1:89"
                ),
                part("message", message),
            ]);
            let plain = logged_as("error", "DOMException", copies, json!([]));
            let described = with(plain, "/description", json!(stack));
            with(described, "/preview/description", json!(stack))
        };
        let copy = "Failed to execute 'add' on 'DOMTokenList': The tok… space characters, which are not valid in tokens.";
        let other = "Failed to execute 'add' on 'DOMTokenList': The tok… space characters, which are not valid in token=x";
        for (message, shown) in [(copy, stack.clone()), (other, hidden_as("token"))] {
            assert_eq!(before_abbreviation(message).map(str::len), Some(50));
            let mut recorder = Recorder::new();
            let logged = log(&mut recorder, "log", json!([error(message)]));
            assert_eq!(logged.text, shown);
            let thrown =
                json!({"exceptionDetails": {"text": "Uncaught", "exception": error(message)}});
            recorder.on_event(&event("Runtime.exceptionThrown", thrown));
            assert_eq!(recorder.console(&ConsoleFilter::default())[1].text, shown);
        }
    }

    #[test]
    fn a_description_that_looks_shortened_is_still_judged() {
        let description = format!("{:x<50}…{:x<49}", "token=dummy ", "");
        assert!(before_abbreviation(&description).is_some());
        for kind in ["object", "function", "symbol"] {
            let argument = json!({"type": kind, "description": description});
            let mut recorder = Recorder::new();
            let logged = log(&mut recorder, "log", json!([argument]));
            assert_eq!(logged.text, hidden_as("token"), "{kind}");
        }
    }

    #[test]
    fn a_name_on_its_own_hides_the_next_argument_and_only_that_one() {
        let mut recorder = Recorder::new();
        let mut shown = |arguments: Value| log(&mut recorder, "log", arguments).text;
        for (name, word) in [
            ("Authorization", "authorization"),
            ("Proxy-Authorization", "authorization"),
            ("Cookie", "cookie"),
            ("Set-Cookie", "cookie"),
        ] {
            let hidden = hidden_as(word);
            for name in [name.to_owned(), name.to_lowercase(), name.to_uppercase()] {
                for (label, before) in [
                    (name.clone(), name.clone()),
                    (format!("  {name} "), format!("  {name} ")),
                    (format!("{name}:"), hidden.clone()),
                    (format!("{name}="), hidden.clone()),
                    (format!(" {name}: "), hidden.clone()),
                ] {
                    for next in [
                        string("dummy"),
                        json!({"type": "number", "value": 42}),
                        object("Object", json!([part("a", "dummy")])),
                    ] {
                        let arguments = json!([string(&label), next, string("kept")]);
                        assert_eq!(
                            shown(arguments),
                            format!("{before} {hidden} kept"),
                            "{label:?}"
                        );
                    }
                    let last = json!([string("sent"), string(&label)]);
                    assert_eq!(shown(last), format!("sent {before}"), "{label:?}");
                }
            }
        }
        let cookie = hidden_as("cookie");
        let labelled = json!([
            string("Cookie:"),
            string("Accept: text/html"),
            string("retry")
        ]);
        assert_eq!(shown(labelled), format!("{cookie} {cookie} retry"));
        let with_a_word = json!([string("Cookie"), string("my token"), string("kept")]);
        let token = hidden_as("token");
        assert_eq!(shown(with_a_word), format!("Cookie {token} kept"));
        let chained = json!([
            string("Authorization"),
            string("Cookie"),
            string("dummy"),
            string("kept")
        ]);
        assert_eq!(
            shown(chained),
            format!("Authorization {cookie} {cookie} kept")
        );
        for label in ["Cookies", "X-Authorization", "the cookie", "Cookie dummy"] {
            let arguments = json!([string(label), string("kept")]);
            assert_eq!(shown(arguments), format!("{label} kept"));
        }
    }

    #[test]
    fn each_kind_of_secret_header_hides_a_logged_text() {
        for header in [
            "Authorization",
            "Proxy-Authorization",
            "Cookie",
            "Set-Cookie",
            "X-Token",
            "Client-Secret",
            "X-Api-Key",
            "ApiKey",
            "Password",
            "Session-Id",
            "X-Csrf",
        ] {
            let shown = shown_text(&format!("{header}: dummy"));
            assert!(!shown.contains("dummy"), "{shown}");
        }
    }

    #[test]
    fn every_name_of_a_secret_header_hides_a_text_and_no_other_name_does() {
        for name in NAMES_OF_SECRETS {
            for name in [
                name.to_owned(),
                name.to_uppercase(),
                name.replace('-', "_"),
                format!("X-Shop.{name}'Id"),
            ] {
                let header = redact::headers(&json!({ name.as_str(): "dummy" }));
                assert_ne!(header[0].value, "dummy", "{name}");
                let shown = shown_text(&format!("{name}: dummy"));
                assert!(shown.starts_with("（機密の可能性がある"), "{shown}");
            }
        }
        for name in ["Accept", "X-Trace.Id", "ETag", "Key", "Host"] {
            let header = redact::headers(&json!({ name: "kept" }));
            assert_eq!(header[0].value, "kept");
            assert_eq!(
                shown_text(&format!("{name}: kept")),
                format!("{name}: kept")
            );
        }
    }

    #[test]
    fn a_name_before_any_line_break_hides_what_is_logged_and_thrown() {
        for line_break in [
            "\n", "\r", "\r\n", "\u{b}", "\u{c}", "\u{85}", "\u{2028}", "\u{2029}",
        ] {
            for name in NAMES_OF_SECRETS {
                let raw = format!("{name}{line_break}dummy");
                let mut recorder = Recorder::new();
                let arguments = json!([string("before"), string(&raw), string("after")]);
                let logged = log(&mut recorder, "log", arguments).text;
                assert_eq!(
                    logged,
                    format!("before {} after", hidden_as(name)),
                    "{raw:?}"
                );
                for details in [
                    json!({"text": "Uncaught", "exception": string(&raw)}),
                    json!({"text": "Uncaught", "exception": {"type": "symbol", "description": raw}}),
                    json!({"text": raw}),
                ] {
                    let thrown = json!({ "exceptionDetails": details });
                    recorder.on_event(&event("Runtime.exceptionThrown", thrown));
                }
                let entry = json!({"entry": {"level": "error", "text": raw}});
                recorder.on_event(&event("Log.entryAdded", entry));
                let entries = recorder.console(&ConsoleFilter::default());
                assert_eq!(entries.len(), 5);
                for entry in entries {
                    assert!(entry.text.contains(&hidden_as(name)), "{raw:?}: {entry:?}");
                    assert!(!entry.text.contains("dummy"), "{raw:?}: {entry:?}");
                }
            }
            let plain = format!("Accept{line_break}kept");
            let mut recorder = Recorder::new();
            assert_eq!(
                log(&mut recorder, "log", json!([string(&plain)])).text,
                plain
            );
        }
    }

    #[test]
    fn a_text_with_a_name_and_any_structure_is_hidden_as_a_whole() {
        for raw in [
            "Authorization: Bearer dummy",
            "Cookie: [非表示], id=dummy",
            "> Host: h\n> set-cookie:a=dummy; Path=/\n> Accept: */*",
            "Cookie\n\tdummy",
            "Cookie\rdummy",
            "token=dummy",
            "'X Api-Key Id' 'dummy'",
            "API Key: dummy",
            "the password is \"dummy\"",
            "cookie [dummy]",
            "session {dummy}",
            r#"{"Authorization":"Bearer \"dummy\" dummy","Accept":"*/*"}"#,
            r#"{"value":"dummy","name":"X-Token.Id"}"#,
            r#"["Vary","Cookie","Authorization","dummy"]"#,
            r#"["Vary","Cookie","session=id","dummy"]"#,
            r#"[["accept","*/*"],["cookie","a=dummy; b=dum"#,
            r#"body: "{\"csrf_token\":\"dummy\",\"page\":2}""#,
            r#"{"a":"\"[[\\\"cookie\\\",\\\"dummy \\\\\\"#,
            r"{ 'x-token\'id': 'dummy', accept: '*/*' }",
            "Error: bad token: dummy\n    at load (http://h/a.js:1:2)",
            "to HTTPS://h.test/?token=dummy now",
            "Unexpected token: dummy",
            "Unexpected token = dummy",
            "Unexpected tokenValue=dummy",
            "SyntaxError: Unexpected token 'o', \"token=dummy\" is not valid JSON",
            "Refused to set unsafe header \"Cookie\": id=dummy",
        ] {
            let shown = shown_text(raw);
            assert!(shown.starts_with("（機密の可能性がある"), "{shown}");
            assert!(!shown.contains("dummy"), "{shown}");
        }
    }

    #[test]
    fn a_name_far_behind_the_part_that_is_shown_still_hides_the_text() {
        let long = "a".repeat(READ_AHEAD * MAX_TEXT_CHARS);
        let raw = format!(r#"{{"value":"dummy","meta":"{long}","name":"Cookie"}}"#);
        assert_eq!(shown_text(&raw), hidden_as("cookie"));
        let raw = format!("x: {long}");
        assert_eq!(shown_text(&raw).chars().count(), MAX_TEXT_CHARS);
    }

    #[test]
    fn a_thrown_value_is_judged_like_a_logged_one() {
        let mut recorder = Recorder::new();
        let property = json!({"name": "cookie", "type": "string", "value": "dummy"});
        for (thrown, shown) in [
            (
                json!({"type": "object", "subtype": "error", "description": "Error: token=dummy\n    at f"}),
                hidden_as("token"),
            ),
            (
                string("password: dummy"),
                format!("Uncaught {}", hidden_as("password")),
            ),
            (
                json!({"type": "object", "preview": {"properties": [property]}}),
                format!("Uncaught {}", hidden_as("cookie")),
            ),
            (string("no: 1"), "Uncaught no: 1".to_owned()),
        ] {
            recorder.on_event(&event(
                "Runtime.exceptionThrown",
                json!({"exceptionDetails": {"text": "Uncaught", "exception": thrown}}),
            ));
            let entry = recorder.console(&ConsoleFilter::default()).pop().unwrap();
            assert_eq!(entry.text, shown);
        }
    }

    #[test]
    fn a_shortened_property_is_judged_with_both_parts_and_shows_the_first() {
        let mut recorder = Recorder::new();
        let mut shown = |value: String| {
            let property = json!({"name": "body", "type": "string", "value": value});
            log(
                &mut recorder,
                "log",
                json!([object("Object", json!([property]))]),
            )
            .text
        };
        let half = |text: &str, units: usize| {
            format!("{text}{}", "x".repeat(units - text.encode_utf16().count()))
        };
        let (head, tail) = (half("… 😀 a street", 50), half("the end", 49));
        assert_eq!(
            shown(format!("{head}…{tail}")),
            format!("{{body: \"{head}…\"}}")
        );
        for (head, tail) in [
            (r#"{"Cookie":"dummy"#, r#"","n":1}"#),
            (r#"{"value":"dummy"#, r#"","name":"Cookie"}"#),
        ] {
            let value = format!("{}…{}", half(head, 50), half(tail, 49));
            assert_eq!(shown(value), hidden_as("cookie"));
        }
        assert_eq!(shown("wait… done".into()), r#"{body: "wait… done"}"#);
    }

    #[test]
    fn an_address_in_a_text_loses_its_user_however_it_begins() {
        for (raw, shown) in [
            ("//alice:dummy@h.test/a", "//h.test/a"),
            ("see //dummy@h.test now", "see //h.test now"),
            ("'//alice:dummy@h.test/a'", "'//h.test/a'"),
            ("url(//alice:dummy@h.test/a.png)", "url(//h.test/a.png)"),
            ("接続先//alice:dummy@h.test/", "接続先//h.test/"),
            ("//a.test/,//alice:dummy@h.test/", "//a.test/,//h.test/"),
            (r"\\alice:dummy@h.test\a", r"\\h.test\a"),
            (r"/\alice:dummy@h.test/a", r"/\h.test/a"),
            ("https:/alice:dummy@h.test/a", "https:/h.test/a"),
            ("(HTTP:alice:dummy@h.test/a)", "(HTTP:h.test/a)"),
            ("ftp:alice:dummy@h.test", "ftp:h.test"),
            ("//alice:dummy@h.test/?b=2&a=1", "//h.test/?b=2&a=1"),
            ("/login?next=//alice:dummy@h.test/", "/login?next=//h.test/"),
            (
                r#"{"next":"//alice:dummy@h.test/a"}"#,
                r#"{"next":"//h.test/a"}"#,
            ),
        ] {
            assert_eq!(shown_text(raw), shown);
            assert!(!shown_title(raw).contains("dummy"), "{raw}");
        }
        for text in [
            "//@ts-ignore //# sourceMappingURL=a.js.map",
            "node_modules//pkg@1.2/x //cdn.test/pkg@1.2/x.js src/a@2x.png",
            "mail alice@h.test or mailto:alice@h.test; ssh git@h.test:a/b",
            "at 12:30:01 a::b http: https:",
        ] {
            assert_eq!(shown_text(text), text);
        }
    }

    #[test]
    fn a_text_made_to_be_slow_to_read_is_read_in_a_bounded_time() {
        let time = |text: &str| {
            let started = std::time::Instant::now();
            shown_text(text);
            started.elapsed()
        };
        for part in [
            "[",
            "{\"a\":",
            "\"\\\"",
            "'toke':",
            "Unexpected token ",
            "Unexpected token:",
            "https://a@",
            "a://",
        ] {
            let text = part.repeat(READ_AHEAD * MAX_TEXT_CHARS / part.len());
            for text in [text.clone(), Value::from(text).to_string()] {
                let taken = time(&text);
                assert!(
                    taken < std::time::Duration::from_secs(1),
                    "{part}: {taken:?}"
                );
            }
        }
    }

    #[test]
    fn an_address_in_a_text_loses_its_secrets_in_every_spelling() {
        for (raw, shown) in [
            (
                "to HTTPS://u:dummy@h.test/?token=dummy now",
                "to HTTPS://h.test/?token=[非表示] now",
            ),
            ("(Wss://h/s?api_key=dummy)", "(Wss://h/s?api_key=[非表示]"),
            (
                "GET /api?access_token=dummy&page=2 500",
                "GET /api?access_token=[非表示]&page=2 500",
            ),
            ("https://o'neil:dummy@h.test/ x", "https://h.test/ x"),
            ("'https://o`neil:dummy@h.test/a'", "'https://h.test/a'"),
            (
                "https://h.test/?token=dummy'dummy`dummy x",
                "https://h.test/?token=[非表示] x",
            ),
            (
                "https://a.test/,https://u:dummy@b.test/,https://v:dummy@c.test/d",
                "https://a.test/,https://b.test/,https://c.test/d",
            ),
            (
                "['https://a.test','https://u:dummy@b.test']",
                "['https://a.test','https://b.test']",
            ),
            (
                "https://a.test/?next=https://u:dummy@b.test/&token=dummy",
                "https://a.test/?next=https://b.test/&token=[非表示]",
            ),
            (
                "what? a#b 1:2 C:\\\\dir\\\\x",
                "what? a#b 1:2 C:\\\\dir\\\\x",
            ),
        ] {
            assert_eq!(shown_title(raw), shown);
            let names = [("token", "token"), ("api_key", "api-key")];
            let named = names.iter().find(|(written, _)| raw.contains(written));
            let expected = named.map_or(shown.to_owned(), |(_, name)| hidden_as(name));
            assert_eq!(shown_text(raw), expected);
        }
    }

    #[test]
    fn a_user_info_longer_than_what_is_read_is_not_shown() {
        let long = "x".repeat(READ_AHEAD * MAX_TEXT_CHARS);
        assert_eq!(
            shown_text(&format!("at https://dummy:{long}@h.test/")),
            "at https://"
        );
        assert_eq!(
            shown_url(&format!("https://dummy:{long}@h.test/a?token=dummy")),
            "https://h.test/a?token=[非表示]"
        );
        let shown = shown_url(&format!("https://h.test/{long}"));
        assert_eq!(shown.chars().count(), MAX_URL_CHARS);
        assert!(shown.starts_with("https://h.test/x") && shown.ends_with(CUT));
    }

    #[test]
    fn a_text_without_a_name_or_without_structure_is_kept() {
        for text in [
            "SyntaxError: Unexpected token '<', \"<!DOCTYPE \"... is not valid JSON",
            "SyntaxError: Unexpected token < in JSON at position 0",
            "SyntaxError: Invalid or unexpected token",
            "Uncaught SyntaxError: Unexpected token",
            "Refused to set unsafe header \"Cookie\"",
            "SecurityError: Failed to read the 'cookie' property from 'Document': Access is denied.",
            "SecurityError: Failed to read the 'sessionStorage' property from 'Window': Access is denied.",
            "Failed to execute 'add' on 'DOMTokenList': The token provided ('a b') contains HTML space characters, which are not valid in tokens.",
            "the session has ended, no token was sent",
            "[HMR] connected [1, 2] {} [] [object Object] \"it's\" { a: 1 }",
            "{ \"a\" : 1.0,\n\t\"big\": 123456789012345678901234567890, \"u\": \"\\u00e9\\/\" }",
            "ダイアログを閉じました（confirm）: ok?",
        ] {
            assert_eq!(shown_text(text), text);
        }
    }

    #[test]
    fn a_notice_of_the_preview_is_not_judged_by_its_own_words() {
        let mut recorder = Recorder::new();
        let notice = "ポップアップを閉じました: http://h.test/session/new";
        recorder.note(Level::Warning, notice);
        assert_eq!(recorder.console(&ConsoleFilter::default())[0].text, notice);
    }

    #[test]
    fn the_rings_stay_at_their_limits_and_seq_keeps_rising() {
        let mut recorder = Recorder::new();
        for number in 0..MAX_CONSOLE as u64 + 10 {
            recorder.note(Level::Info, &number.to_string());
        }
        let entries = recorder.console(&ConsoleFilter::default());
        assert_eq!(entries.len(), MAX_CONSOLE);
        assert_eq!(entries[0].seq, 11);
        assert!(entries.windows(2).all(|pair| pair[1].seq > pair[0].seq));
        assert_eq!(recorder.seqs().0, MAX_CONSOLE as u64 + 10);

        for number in 0..MAX_NETWORK + 10 {
            recorder.on_event(&request(&number.to_string(), "http://localhost/", 1.0));
        }
        let entries = requests(&recorder);
        assert_eq!(entries.len(), MAX_NETWORK);
        assert!(entries.windows(2).all(|pair| pair[1].seq > pair[0].seq));
        assert_eq!(recorder.unfinished.len(), MAX_NETWORK);
        assert!(!recorder.on_event(&event(
            "Network.loadingFinished",
            json!({"requestId": "0", "timestamp": 2.0})
        )));
    }

    #[test]
    fn a_full_list_fits_into_one_message() {
        let mut recorder = Recorder::new();
        let long = "\u{1}漢".repeat(MAX_TEXT_CHARS);
        let headers: serde_json::Map<String, Value> = (0..200)
            .map(|number| (format!("X-{number}"), Value::from(long.clone())))
            .collect();
        for number in 0..60 {
            recorder.note(Level::Info, &long);
            let mut sent = request(&number.to_string(), "http://localhost/", 1.0);
            sent.params["request"]["headers"] = Value::Object(headers.clone());
            recorder.on_event(&sent);
        }
        for number in 0..MAX_CONSOLE {
            recorder.note(Level::Info, &format!("{number}{long}"));
        }
        let console = recorder.console(&ConsoleFilter::default());
        let network = requests(&recorder);
        assert!(console.len() > 50 && network.len() > 5);
        assert!(
            console
                .iter()
                .all(|e| e.text.chars().count() <= MAX_TEXT_CHARS)
        );
        assert!(serde_json::to_vec(&console).unwrap().len() <= MAX_RING_BYTES + 2);
        assert!(serde_json::to_vec(&network).unwrap().len() <= MAX_RING_BYTES + 2);
    }

    #[test]
    fn a_limit_keeps_the_newest_matches_in_their_order() {
        let mut recorder = Recorder::new();
        for level in [Level::Error, Level::Info, Level::Error, Level::Error] {
            recorder.note(level, "x");
        }
        let filter = ConsoleFilter {
            min_level: Some(Level::Error),
            limit: Some(2),
            ..Default::default()
        };
        let seqs: Vec<u64> = recorder.console(&filter).iter().map(|e| e.seq).collect();
        assert_eq!(seqs, [3, 4]);
    }

    #[test]
    fn requests_that_can_no_longer_end_are_closed_with_the_reason() {
        let mut recorder = Recorder::new();
        recorder.on_event(&request("1", "http://localhost/", 1.0));
        let before = recorder.seqs().1;
        recorder.abandon_requests("ブラウザが終了しました");
        assert_eq!(
            requests(&recorder)[0].failure.as_deref(),
            Some("ブラウザが終了しました")
        );
        assert!(recorder.seqs().1 > before);
        assert!(recorder.unfinished.is_empty());
    }
}
