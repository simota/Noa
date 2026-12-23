use std::collections::{HashMap, VecDeque};
use std::ops::Range;
use std::time::{SystemTime, UNIX_EPOCH};

use serde::Serialize;
use serde_json::{Value, json};

use crate::browser::CdpEvent;
use crate::limits::{MAX_CONSOLE, MAX_HOST_JSON, MAX_NETWORK, MAX_TEXT_CHARS, MAX_URL_CHARS};
use crate::model::{
    ConsoleEntry, ConsoleFilter, ConsoleSource, Level, NetworkEntry, NetworkFilter,
};
use crate::redact;

const MAX_RING_BYTES: usize = 3 * 1024 * 1024;
const MAX_ENTRY_BYTES: usize = 256 * 1024;
const MAX_NAME_CHARS: usize = 128;
const READ_AHEAD: usize = 4;
const CUT: char = '…';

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
    let head = &address[..address.find(['?', '#']).unwrap_or(address.len())];
    let after_scheme = head.find(':').map_or(0, |colon| colon + 1);
    let start = head.len() - head[after_scheme..].trim_start_matches(['/', '\\']).len();
    let end = head[start..]
        .find(['/', '\\'])
        .map_or(head.len(), |length| start + length);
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

pub(super) fn shown_text(raw: &str) -> String {
    let (raw, is_cut) = redact::clip(raw, READ_AHEAD * MAX_TEXT_CHARS);
    short(
        &with_shown_urls(&without_named_secrets(&raw), is_cut),
        MAX_TEXT_CHARS,
    )
}

pub(super) fn shown_title(raw: &str) -> String {
    let (raw, is_cut) = redact::clip(raw, READ_AHEAD * MAX_TEXT_CHARS);
    short(&with_shown_urls(&raw, is_cut), MAX_TEXT_CHARS)
}

fn mark_if_secret(name: &str) -> Option<String> {
    let header = redact::headers(&json!({ name: "" })).pop()?;
    (!header.value.is_empty()).then_some(header.value)
}

fn without_named_secrets(text: &str) -> String {
    let in_name = |c: char| c.is_ascii_alphanumeric() || matches!(c, '-' | '_');
    let mut shown = String::with_capacity(text.len());
    let mut at = 0;
    let mut open_braces = 0_usize;
    while let Some(length) = text[at..].find(':') {
        let start = at;
        let before = &text[start..start + length];
        at += length + 1;
        shown.push_str(&text[start..at]);
        for character in before.chars() {
            match character {
                '{' => open_braces += 1,
                '}' => open_braces = open_braces.saturating_sub(1),
                _ => {}
            }
        }
        let quoted = before.trim_end();
        let named = quoted.trim_end_matches(['"', '\'', '`', '\\']);
        let ahead = named.trim_end_matches(in_name);
        let Some(mark) = mark_if_secret(&named[ahead.len()..]).filter(|_| !ahead.ends_with('/'))
        else {
            continue;
        };
        let value = text[at..].trim_start();
        let quote_of_name = &quoted[named.len()..];
        let is_key = !quote_of_name.is_empty() || ahead.trim_end().ends_with(['{', ',']);
        let secret = if is_key && open_braces > 0 {
            secret_member(
                value,
                quote_of_name.contains('\\'),
                indent_at(text, start + ahead.len()),
            )
        } else {
            0..end_of_lines(value, 0, indent_at(text, start + ahead.len()))
        };
        if secret.is_empty() || value.starts_with(&mark) {
            continue;
        }
        let value_start = text.len() - value.len();
        shown.push_str(&text[at..value_start + secret.start]);
        shown.push_str(&mark);
        at = value_start + secret.end;
    }
    shown.push_str(&text[at..]);
    shown
}

fn secret_member(value: &str, is_escaped: bool, indent: usize) -> Range<usize> {
    let slashes = value.len() - value.trim_start_matches('\\').len();
    let (secret, after) = match value[slashes..].chars().next() {
        Some(quote @ ('"' | '\'' | '`')) => {
            let start = slashes + 1;
            let end = closing_quote(value, start, quote, slashes);
            (start..end, value.len().min(end + slashes + 1))
        }
        Some('[' | '{') if is_escaped => (0..value.len(), value.len()),
        Some('[' | '{') => {
            let end = end_of_group(value);
            (0..end, end)
        }
        _ => {
            let end = value
                .find([',', '}', ']', '\n', '\r'])
                .unwrap_or(value.len());
            if !is_scalar(value[..end].trim_end()) {
                return 0..end_of_lines(value, 0, indent);
            }
            (0..end, end)
        }
    };
    if ends_a_member(&value[after..]) {
        secret
    } else {
        secret.start..end_of_lines(value, after, indent)
    }
}

fn is_scalar(value: &str) -> bool {
    matches!(value, "true" | "false" | "null" | "undefined") || value.parse::<f64>().is_ok()
}

fn ends_a_member(rest: &str) -> bool {
    let rest = rest.trim_start_matches([' ', '\t']);
    rest.is_empty() || rest.starts_with([',', '}', ']', ')', '\n', '\r']) || rest.starts_with("\\n")
}

fn indent_of(line: &str) -> usize {
    line.len() - line.trim_start_matches([' ', '\t']).len()
}

fn indent_at(text: &str, at: usize) -> usize {
    let line = text[..at].rfind(['\n', '\r']).map_or(0, |end| end + 1);
    indent_of(&text[line..])
}

fn end_of_lines(text: &str, from: usize, indent: usize) -> usize {
    let line_end = |start: usize| {
        text[start..]
            .find(['\n', '\r'])
            .map_or(text.len(), |length| start + length)
    };
    let mut end = line_end(from);
    loop {
        let rest = &text[end..];
        let line = rest.strip_prefix('\r').unwrap_or(rest);
        let line = line.strip_prefix('\n').unwrap_or(line);
        let depth = indent_of(line);
        let content = &line[depth..];
        let is_stack_frame = content.starts_with("at ");
        if depth <= indent || content.is_empty() || is_stack_frame {
            return end;
        }
        end = line_end(text.len() - content.len());
    }
}

fn closing_quote(value: &str, start: usize, quote: char, slashes: usize) -> usize {
    let content = &value[start..];
    content
        .match_indices(quote)
        .find_map(|(at, _)| {
            let before = content[..at].trim_end_matches('\\').len();
            ((at - before) % (2 * (slashes + 1)) == slashes).then_some(start + at - slashes)
        })
        .unwrap_or(value.len())
}

fn end_of_group(value: &str) -> usize {
    let mut depth = 0;
    let mut quote = None;
    let mut characters = value.char_indices();
    while let Some((at, character)) = characters.next() {
        match (quote, character) {
            (_, '\\') => {
                characters.next();
            }
            (Some(open), _) if open == character => quote = None,
            (Some(_), _) => {}
            (None, '"' | '\'' | '`') => quote = Some(character),
            (None, '[' | '{') => depth += 1,
            (None, ']' | '}') => {
                depth -= 1;
                if depth == 0 {
                    return at + 1;
                }
            }
            (None, _) => {}
        }
    }
    value.len()
}

fn scheme_start(word: &str) -> Option<usize> {
    let in_scheme = |c: char| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.');
    word.match_indices(':').find_map(|(colon, _)| {
        let (before, after) = (&word[..colon], &word[colon + 1..]);
        let slashes = after.len() - after.trim_start_matches(['/', '\\']).len();
        let run = &before[before.trim_end_matches(in_scheme).len()..];
        let scheme = run.trim_start_matches(|c: char| !c.is_ascii_alphabetic());
        (slashes >= 2 && !scheme.is_empty()).then_some(colon - scheme.len())
    })
}

fn with_shown_urls(text: &str, is_cut: bool) -> String {
    let ends_an_address = |c: char| c.is_whitespace() || matches!(c, '"' | '\'' | '`' | '<' | '>');
    let mut shown = String::with_capacity(text.len());
    for word in text.split_inclusive(ends_an_address) {
        let (word, after) = word.split_at(word.find(ends_an_address).unwrap_or(word.len()));
        let start = scheme_start(word)
            .or_else(|| word.contains(['?', '#']).then_some(0))
            .unwrap_or(word.len());
        let (before, address) = word.split_at(start);
        shown.push_str(before);
        let authority = authority(address);
        if is_cut && after.is_empty() && authority.end == address.len() {
            shown.push_str(&address[..authority.start]);
        } else {
            shown.push_str(&redact::url(address));
        }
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

fn shown_property(property: &Value) -> String {
    if let Some(mark) = mark_if_secret(text_of(property, "name")) {
        return mark;
    }
    let value = text_of(property, "value");
    match text_of(property, "type") {
        "string" => format!("{value:?}"),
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

pub(super) fn shown_value(object: &Value) -> String {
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

pub(super) fn shown_exception(details: &Value) -> String {
    let exception = &details["exception"];
    if exception.is_null() {
        return shown_text(text_of(details, "text"));
    }
    match exception["description"].as_str() {
        Some(description) => shown_text(description),
        None => shown_text(&format!(
            "{} {}",
            text_of(details, "text"),
            shown_value(exception)
        )),
    }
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
}

impl<T: Numbered + Serialize + Clone> Ring<T> {
    fn new(most: usize) -> Self {
        Self {
            entries: VecDeque::new(),
            bytes: 0,
            most,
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
            let Some((_, bytes)) = self.entries.pop_front() else {
                return;
            };
            self.bytes -= bytes;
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

pub struct Recorder {
    console: Ring<ConsoleEntry>,
    network: Ring<NetworkEntry>,
    console_seq: u64,
    network_seq: u64,
    unfinished: HashMap<String, Unfinished>,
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
        }
    }

    pub fn on_event(&mut self, event: &CdpEvent) -> bool {
        let params = &event.params;
        match event.method.as_str() {
            "Runtime.consoleAPICalled" => self.on_console_call(params),
            "Runtime.exceptionThrown" => self.on_exception(params),
            "Log.entryAdded" => self.on_log(&params["entry"]),
            "Network.requestWillBeSent" => self.on_request(params),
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
            shown_text(text),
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

    pub(super) fn abandon_requests(&mut self, reason: &str) {
        for (_, unfinished) in std::mem::take(&mut self.unfinished) {
            self.change_request(unfinished.seq, |entry| {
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
        let parts: Vec<String> = params["args"]
            .as_array()
            .into_iter()
            .flatten()
            .map(shown_value)
            .collect();
        self.log(
            level,
            ConsoleSource::Console,
            shown_text(&parts.join(" ")),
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

    fn change_request(&mut self, seq: u64, change: impl FnOnce(&mut NetworkEntry)) -> bool {
        let changed = self.network.change(seq, |entry| {
            change(entry);
            bound_headers(entry);
        });
        if changed {
            self.network_seq += 1;
        }
        changed
    }

    fn on_request(&mut self, params: &Value) -> bool {
        let id = text_of(params, "requestId");
        let since = params["timestamp"].as_f64().unwrap_or_default();
        let redirect = &params["redirectResponse"];
        if let Some(earlier) = self.unfinished.remove(id) {
            if redirect.is_null() {
                self.unfinished.insert(id.to_owned(), earlier);
                return false;
            }
            self.change_request(earlier.seq, |entry| {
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
        let oldest = self.network.oldest();
        self.unfinished.retain(|_, open| open.seq >= oldest);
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
        self.change_request(open.seq, |entry| {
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
        self.change_request(open.seq, |entry| {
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
        let named: Vec<&str> = causes.into_iter().filter(|c| !c.is_empty()).collect();
        self.change_request(open.seq, |entry| {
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
            json!({"entry": {"level": "error", "text": "Failed to load https://user:pw@h/a?api_key=k1#x now",
                "url": "http://localhost/a?password=hunter2"}}),
        )));
        recorder.note(Level::Warning, "ポップアップを閉じました");
        let entries = recorder.console(&ConsoleFilter::default());
        assert_eq!(entries[0].source, ConsoleSource::Browser);
        let stored = serde_json::to_string(&entries).unwrap();
        for secret in ["pw@", "k1", "hunter2"] {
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

    #[test]
    fn a_logged_header_object_loses_its_secrets_and_keeps_the_rest() {
        let property =
            |name: &str, value: &str| json!({"name": name, "type": "string", "value": value});
        let preview = |description: &str| {
            json!({"type": "object", "description": description, "preview": {"description": description,
            "properties": [
                property("Authorization", "Bearer dummy"),
                property("cookie", "a=dummy; b=\"dummy\""),
                property("X-Shop-Token", "dummy"),
                {"name": "sessionId", "type": "number", "value": "31337"},
                property("Referer", "http://h/?token=dummy"),
                property("Accept", "text/html")
            ]}})
        };
        let mut recorder = Recorder::new();
        for description in ["Object", "AxiosHeaders"] {
            let entry = log(&mut recorder, "log", json!([preview(description)]));
            assert!(!entry.text.contains("dummy"), "{}", entry.text);
            assert!(!entry.text.contains("31337"), "{}", entry.text);
            assert!(entry.text.ends_with("Accept: \"text/html\"}"));
        }
        recorder.on_event(&event(
            "Runtime.exceptionThrown",
            json!({"exceptionDetails": {"text": "Uncaught", "exception": preview("Object")}}),
        ));
        let stored = serde_json::to_string(&recorder.console(&ConsoleFilter::default())).unwrap();
        assert!(!stored.contains("dummy"), "{stored}");
    }

    #[test]
    fn a_logged_header_line_or_json_loses_its_secrets() {
        for (raw, shown) in [
            ("Authorization: Bearer dummy", "Authorization: [非表示]"),
            (
                "> Host: h\n> set-cookie:a=dummy; Path=/\n> Accept: */*",
                "> Host: h\n> set-cookie:[非表示]\n> Accept: */*",
            ),
            (
                r#"{"Authorization":"Bearer \"dummy\" dummy","Accept":"*/*"}"#,
                r#"{"Authorization":"[非表示]","Accept":"*/*"}"#,
            ),
            (
                "{\n  \"set-cookie\": [\n    \"a=dummy]\",\n    \"b=dummy\"\n  ],\n  \"age\": 5\n}",
                "{\n  \"set-cookie\": [非表示],\n  \"age\": 5\n}",
            ),
            (
                r#"{"token":12345,"page":2}"#,
                r#"{"token":[非表示],"page":2}"#,
            ),
            (
                "{ 'x-api-key': 'dummy', accept: 'text/html' }",
                "{ 'x-api-key': '[非表示]', accept: 'text/html' }",
            ),
            (
                r#"body: "{\"csrf_token\":\"dummy\",\"page\":2}""#,
                r#"body: "{\"csrf_token\":\"[非表示]\",\"page\":2}""#,
            ),
            (r#"{"cookie":"a=dummy"#, r#"{"cookie":"[非表示]"#),
        ] {
            assert_eq!(shown_text(raw), shown);
        }
        let mut recorder = Recorder::new();
        let parts = json!([{"type": "string", "value": "Authorization:"}, {"type": "string", "value": "Bearer dummy"}]);
        let entry = log(&mut recorder, "log", parts);
        assert_eq!(entry.text, "Authorization: [非表示]");
    }

    #[test]
    fn a_secret_is_hidden_as_far_as_its_value_reaches() {
        for (raw, shown) in [
            (
                "{\"Authorization\":\n  \"Bearer dummy\", \"Accept\":\r\n\t\"*/*\"}",
                "{\"Authorization\":\n  \"[非表示]\", \"Accept\":\r\n\t\"*/*\"}",
            ),
            (
                "{\n  authorization:\n    'Bearer dummy' +\n    'dummy',\n  accept: '*/*'\n}",
                "{\n  authorization:\n    '[非表示]\n  accept: '*/*'\n}",
            ),
            (
                "Cookie: 'one'; id=dummy\nHost: h",
                "Cookie: [非表示]\nHost: h",
            ),
            (
                "Cookie: \"one\", id=dummy\nHost: h",
                "Cookie: [非表示]\nHost: h",
            ),
            (
                "GET {id}\nCookie: [a] id=dummy\r\n\tid2=dummy\r\nHost: h",
                "GET {id}\nCookie: [非表示]\r\nHost: h",
            ),
            (r#"{"Cookie": "one"; id=dummy}"#, r#"{"Cookie": "[非表示]"#),
            (r#"{"cookie": a=1, id=dummy}"#, r#"{"cookie": [非表示]"#),
            (
                r#"body: "{\"token\":\n \"a, dummy\"}""#,
                r#"body: "{\"token\":[非表示]"#,
            ),
            ("{token: null, page: 2}", "{token: [非表示], page: 2}"),
            (
                "Error: bad token: dummy\n    at load (http://h/a.js:1:2)",
                "Error: bad token: [非表示]\n    at load (http://h/a.js:1:2)",
            ),
        ] {
            assert_eq!(shown_text(raw), shown);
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
                r#"{"next":"https:\/\/u:dummy@h\/?token=dummy","n":1}"#,
                r#"{"next":"https:\/\/h\/?token=[非表示]","n":1}"#,
            ),
            (
                "GET /api?access_token=dummy&page=2 500",
                "GET /api?access_token=[非表示]&page=2 500",
            ),
            (
                "what? a#b 1:2 C:\\\\dir\\\\x",
                "what? a#b 1:2 C:\\\\dir\\\\x",
            ),
        ] {
            assert_eq!(shown_text(raw), shown);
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
    fn a_text_without_a_named_secret_is_kept() {
        for text in [
            "SyntaxError: Unexpected token '<', \"<!DOCTYPE \"... is not valid JSON",
            "Refused to set unsafe header \"Cookie\"",
            "GET http://token-service:8080/session:1 now",
            "at load (http://localhost/src/session:12:5)",
            "authorization:",
            "ダイアログを閉じました（confirm）: ok?",
        ] {
            assert_eq!(shown_text(text), text);
        }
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
