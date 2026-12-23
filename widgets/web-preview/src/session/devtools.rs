use std::collections::{HashMap, VecDeque};
use std::ops::Range;
use std::time::{SystemTime, UNIX_EPOCH};

use serde::de::{IgnoredAny, Visitor};
use serde::{Deserialize, Deserializer, Serialize};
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
const MAX_JSON_DEPTH: usize = 64;
const LONGEST_ESCAPE: usize = "\\ud83d\\ude00".len();
// v8/src/inspector/value-mirror.cc, abbreviateString: the first 50 units, an ellipsis, the last 49.
const V8_ABBREVIATED_UNITS: usize = 100;
const V8_UNITS_BEFORE_ELLIPSIS: usize = 50;
const CUT: char = '…';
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

pub(super) fn shown_text(raw: &str) -> String {
    let (raw, is_cut) = redact::clip(raw, READ_AHEAD * MAX_TEXT_CHARS);
    short(&without_secrets(&raw, is_cut), MAX_TEXT_CHARS)
}

pub(super) fn shown_title(raw: &str) -> String {
    let (raw, is_cut) = redact::clip(raw, READ_AHEAD * MAX_TEXT_CHARS);
    short(&with_shown_urls(&raw, is_cut), MAX_TEXT_CHARS)
}

fn mark_of_a_secret() -> String {
    mark_if_secret("cookie").unwrap_or_default()
}

fn mark_if_secret(name: &str) -> Option<String> {
    let header = redact::headers(&json!({ name: "" })).pop()?;
    (!header.value.is_empty()).then_some(header.value)
}

fn without_secrets(text: &str, is_cut: bool) -> String {
    with_shown_urls(&without_named_secrets(text, is_cut), is_cut)
}

fn without_named_secrets(text: &str, is_cut: bool) -> String {
    let mut shown = String::with_capacity(text.len());
    let mut at = 0;
    while let Some(length) = text[at..].find([':', '"', '{', '[', '\\']) {
        let here = at + length;
        shown.push_str(&text[at..here]);
        let rest = &text[here..];
        let mut kept = 1;
        if rest.starts_with(':') {
            if let Some((secret, mark)) = secret_of_line(text, here) {
                shown.push_str(&text[here..secret.start]);
                shown.push_str(&mark);
                at = secret.end;
                continue;
            }
        } else if let Some(escaped) = rest.strip_prefix('\\') {
            kept += escaped.chars().next().map_or(0, char::len_utf8);
        } else if let Some((json, end)) = json_without_secrets(text, here, is_cut) {
            shown.push_str(&json);
            at = end;
            continue;
        }
        shown.push_str(&rest[..kept]);
        at = here + kept;
    }
    shown.push_str(&text[at..]);
    shown
}

fn secret_of_line(text: &str, colon: usize) -> Option<(Range<usize>, String)> {
    let name = text[..colon].trim_end();
    let mark =
        mark_if_secret(token_at_end(name)).or_else(|| mark_if_secret(quoted_at_end(name)))?;
    let value = text[colon + 1..].trim_start();
    let is_hidden_already = value
        .strip_prefix(&mark)
        .is_some_and(|rest| rest.is_empty() || rest.starts_with(['"', ',', '}', ']', '\n', '\r']));
    if value.is_empty() || is_hidden_already {
        return None;
    }
    let start = text.len() - value.len();
    let end = start + end_of_lines(value, 0, indent_at(text, colon));
    Some((start..end, mark))
}

fn token_at_end(text: &str) -> &str {
    let is_separator = |c: char| "()<>@,;:\\\"/[]?={}".contains(c);
    let before = text.trim_end_matches(|c: char| c.is_ascii_graphic() && !is_separator(c));
    if before.ends_with('/') {
        return "";
    }
    &text[before.len()..]
}

fn quoted_at_end(text: &str) -> &str {
    let Some(quote @ ('"' | '\'' | '`')) = text.chars().next_back() else {
        return "";
    };
    let without_slashes = |text: &str| text.trim_end_matches('\\').len();
    let text = &text[..text.len() - 1];
    let end = without_slashes(text);
    let slashes = text.len() - end;
    let start = text[..end]
        .rmatch_indices([quote, '\n', '\r'])
        .find(|&(at, found)| {
            !found.starts_with(quote) || at - without_slashes(&text[..at]) == slashes
        })
        .map_or(0, |(at, _)| at + 1);
    &text[start..end]
}

enum Unread {
    Cut,
    NotJson,
}

type Read<T> = std::result::Result<T, Unread>;

struct JsonCopy<'a> {
    rest: &'a str,
    is_cut: bool,
    shown: String,
    open_secret: Option<OpenSecret>,
}

struct Place {
    quote: &'static str,
    shown: usize,
    rest: usize,
}

struct OpenSecret {
    mark: String,
    shown: usize,
    rest: usize,
}

fn json_without_secrets(text: &str, start: usize, is_cut: bool) -> Option<(String, usize)> {
    let mut copy = JsonCopy {
        rest: &text[start..],
        is_cut: is_cut || !text[start..].starts_with('"'),
        shown: String::new(),
        open_secret: None,
    };
    let read = copy.value(0);
    if matches!(&read, Ok(Some(quoted)) if opens_more_than_it_closes(quoted)) {
        return None;
    }
    let mut shown = copy.shown;
    let mut end = text.len() - copy.rest.len();
    if let (Err(Unread::NotJson), Some(secret)) = (read, copy.open_secret) {
        shown.truncate(secret.shown);
        shown.push_str(&secret.mark);
        let from = text.len() - secret.rest;
        end = from + end_of_lines(&text[from..], 0, indent_at(text, from));
    }
    (end > start).then_some((shown, end))
}

fn depths(json: &str) -> impl Iterator<Item = (usize, usize)> {
    let (mut depth, mut is_quoted, mut is_escaped) = (0_usize, false, false);
    json.char_indices().map(move |(at, character)| {
        match character {
            _ if is_escaped => is_escaped = false,
            '\\' => is_escaped = is_quoted,
            '"' => is_quoted = !is_quoted,
            '{' | '[' if !is_quoted => depth += 1,
            '}' | ']' if !is_quoted => depth = depth.saturating_sub(1),
            _ => {}
        }
        (at, depth)
    })
}

fn opens_more_than_it_closes(text: &str) -> bool {
    depths(text).last().is_some_and(|(_, depth)| depth > 0)
}

impl JsonCopy<'_> {
    fn keep(&mut self, length: usize) {
        let (kept, rest) = self.rest.split_at(length);
        self.shown.push_str(kept);
        self.rest = rest;
    }

    fn next(&mut self) -> Read<char> {
        let token = self.rest.trim_start_matches([' ', '\t', '\n', '\r']);
        self.keep(self.rest.len() - token.len());
        self.rest.chars().next().ok_or(Unread::Cut)
    }

    fn value(&mut self, depth: usize) -> Read<Option<String>> {
        match self.next()? {
            '"' => self.string(depth > 0).map(Some),
            '{' | '[' if depth == MAX_JSON_DEPTH => self.leave_out().map(|()| None),
            '{' => self.object(depth + 1).map(|()| None),
            '[' => self.array(depth + 1).map(|()| None),
            _ => self.number_or_word().map(|()| None),
        }
    }

    fn number_or_word(&mut self) -> Read<()> {
        let in_token = |c: char| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.');
        let length = self.rest.len() - self.rest.trim_start_matches(in_token).len();
        let is_whole = serde_json::from_str::<IgnoredAny>(&self.rest[..length]).is_ok();
        let is_at_the_end = length == self.rest.len();
        if !is_whole && !is_at_the_end {
            return Err(Unread::NotJson);
        }
        self.keep(length);
        if is_whole { Ok(()) } else { Err(Unread::Cut) }
    }

    fn leave_out(&mut self) -> Read<()> {
        self.shown.push(CUT);
        let end = depths(self.rest).find_map(|(at, depth)| (depth == 0).then_some(at + 1));
        self.rest = &self.rest[end.unwrap_or(self.rest.len())..];
        end.map(|_| ()).ok_or(Unread::Cut)
    }

    fn string(&mut self, is_inside: bool) -> Read<String> {
        let mut is_escaped = false;
        for (at, character) in self.rest.char_indices().skip(1) {
            match character {
                _ if is_escaped => is_escaped = false,
                '\\' => is_escaped = true,
                '"' => {
                    let (raw, rest) = self.rest.split_at(at + 1);
                    let next = rest
                        .trim_start_matches([' ', '\t', '\n', '\r'])
                        .chars()
                        .next();
                    if is_inside && next.is_some_and(|next| !",:]}".contains(next)) {
                        return Err(Unread::NotJson);
                    }
                    let text = string_in(raw).ok_or(Unread::NotJson)?;
                    self.shown.push_str(&shown_string(raw, &text, false, "\""));
                    self.rest = rest;
                    return Ok(text);
                }
                '\0'..='\u{1f}' => return Err(Unread::NotJson),
                _ => {}
            }
        }
        let text = beginning_of_string(self.rest).ok_or(Unread::NotJson)?;
        let shown = shown_string(self.rest, &text, self.is_cut, "");
        self.shown.push_str(&shown);
        self.rest = "";
        Err(Unread::Cut)
    }

    fn hide(&mut self, mark: &str, depth: usize) -> Read<Option<String>> {
        let from = self.place()?;
        let read = self.value(depth);
        self.hide_since(&from, mark);
        let text = read?;
        self.shown.push_str(from.quote);
        Ok(text)
    }

    fn place(&mut self) -> Read<Place> {
        let quote = if self.next()? == '"' { "\"" } else { "" };
        Ok(Place {
            quote,
            shown: self.shown.len(),
            rest: self.rest.len(),
        })
    }

    fn hide_since(&mut self, from: &Place, mark: &str) {
        self.open_secret = Some(OpenSecret {
            mark: mark.to_owned(),
            shown: from.shown,
            rest: from.rest,
        });
        self.shown.truncate(from.shown);
        self.shown.push_str(from.quote);
        self.shown.push_str(mark);
    }

    fn hide_shown(&mut self, values: &mut Vec<Range<usize>>, mark: &str) {
        let hidden = format!("\"{mark}\"");
        for value in values.drain(..).rev() {
            if let Some(secret) = &mut self.open_secret {
                secret.shown = secret.shown - value.len() + hidden.len();
            }
            self.shown.replace_range(value, &hidden);
        }
    }

    fn opens_empty(&mut self, end: char) -> Read<bool> {
        self.keep(1);
        let is_empty = self.next()? == end;
        if is_empty {
            self.keep(1);
        }
        Ok(is_empty)
    }

    fn goes_on(&mut self, end: char) -> Read<bool> {
        let next = self.next()?;
        if next != ',' && next != end {
            return Err(Unread::NotJson);
        }
        self.open_secret = None;
        self.keep(1);
        Ok(next == ',')
    }

    fn array(&mut self, depth: usize) -> Read<()> {
        let mut has_items = !self.opens_empty(']')?;
        let mut is_after_a_name = false;
        while has_items {
            let text = if is_after_a_name {
                self.hide(&mark_of_a_secret(), depth)?
            } else {
                self.value(depth)?
            };
            is_after_a_name = text
                .filter(|text| !is_after_a_name || !text.contains('='))
                .is_some_and(|name| mark_if_secret(&name).is_some());
            has_items = self.goes_on(']')?;
        }
        Ok(())
    }

    fn object(&mut self, depth: usize) -> Read<()> {
        let mut shown_values = Vec::new();
        let read = self.members(depth, &mut shown_values);
        if read.is_err() {
            self.hide_shown(&mut shown_values, &mark_of_a_secret());
        }
        read
    }

    fn members(&mut self, depth: usize, shown_values: &mut Vec<Range<usize>>) -> Read<()> {
        let mut has_members = !self.opens_empty('}')?;
        let mut mark_of_value = None;
        while has_members {
            if self.next()? != '"' {
                return Err(Unread::NotJson);
            }
            let key = self.string(true)?;
            if self.next()? != ':' {
                return Err(Unread::NotJson);
            }
            self.keep(1);
            let is_value = key.eq_ignore_ascii_case("value");
            let mark_of_key = mark_if_secret(&key);
            if let Some(mark) = mark_of_key.or_else(|| mark_of_value.clone().filter(|_| is_value)) {
                self.hide(&mark, depth)?;
            } else if is_value {
                let from = self.place()?;
                if let Err(unread) = self.value(depth) {
                    self.hide_since(&from, &mark_of_a_secret());
                    return Err(unread);
                }
                shown_values.push(from.shown..self.shown.len());
            } else {
                let text = self.value(depth)?;
                if ["name", "key"].iter().any(|n| key.eq_ignore_ascii_case(n)) {
                    let mark = text.and_then(|name| mark_if_secret(&name));
                    mark_of_value = mark.or(mark_of_value);
                    if let Some(mark) = &mark_of_value {
                        self.hide_shown(shown_values, mark);
                    }
                }
            }
            has_members = self.goes_on('}')?;
        }
        Ok(())
    }
}

struct AnyString(String);

impl<'de> Deserialize<'de> for AnyString {
    fn deserialize<D: Deserializer<'de>>(json: D) -> std::result::Result<Self, D::Error> {
        struct Bytes;

        impl Visitor<'_> for Bytes {
            type Value = AnyString;

            fn expecting(&self, to: &mut std::fmt::Formatter) -> std::fmt::Result {
                to.write_str("a string")
            }

            fn visit_bytes<E>(self, bytes: &[u8]) -> std::result::Result<AnyString, E> {
                Ok(AnyString(String::from_utf8_lossy(bytes).into_owned()))
            }
        }

        json.deserialize_bytes(Bytes)
    }
}

fn string_in(json: &str) -> Option<String> {
    let AnyString(text) = serde_json::from_str(json).ok()?;
    Some(text)
}

fn beginning_of_string(cut: &str) -> Option<String> {
    (0..=LONGEST_ESCAPE).find_map(|left_out| {
        let kept = cut.get(..cut.len().checked_sub(left_out)?)?;
        string_in(&format!("{kept}\""))
    })
}

fn shown_string(raw: &str, text: &str, is_cut: bool, end: &str) -> String {
    let shown = without_secrets(text, is_cut);
    if shown == text {
        return raw.to_owned();
    }
    let json = Value::from(shown).to_string();
    format!("{}{end}", &json[..json.len() - 1])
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
    if let Some(mark) = mark_if_secret(text_of(property, "name")) {
        return mark;
    }
    let value = text_of(property, "value");
    match text_of(property, "type") {
        "string" => match before_abbreviation(value) {
            Some(start) => format!("{:?}", format!("{}{CUT}", without_secrets(start, true))),
            None => format!("{:?}", without_secrets(value, false)),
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
                "{ 'x-api-key': [非表示]",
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
                "{\n  authorization:\n    [非表示]\n  accept: '*/*'\n}",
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
            (r#"{"Cookie": "one"; id=dummy}"#, r#"{"Cookie": [非表示]"#),
            (r#"{"cookie": a=1, id=dummy}"#, r#"{"cookie": [非表示]"#),
            (
                r#"body: "{\"token\":\n \"a, dummy\"}""#,
                r#"body: "{\"token\":\n \"[非表示]\"}""#,
            ),
            ("{token: null, page: 2}", "{token: [非表示]"),
            (
                "Error: bad token: dummy\n    at load (http://h/a.js:1:2)",
                "Error: bad token: [非表示]\n    at load (http://h/a.js:1:2)",
            ),
        ] {
            assert_eq!(shown_text(raw), shown);
        }
    }

    #[test]
    fn the_whole_name_of_a_header_line_is_judged() {
        for (raw, shown) in [
            ("X-Token.Id: dummy", "X-Token.Id: [非表示]"),
            ("X-Secret!Key+1:dummy", "X-Secret!Key+1:[非表示]"),
            (
                "< x-session.a.b : dummy\n< Server: nginx/1.2",
                "< x-session.a.b : [非表示]\n< Server: nginx/1.2",
            ),
            (
                "'X Api-Key Id': 'dummy'\nHost: h",
                "'X Api-Key Id': [非表示]\nHost: h",
            ),
            (
                r#"sent "Cookie: a=dummy; b=dummy" to h"#,
                r#"sent "Cookie: [非表示]" to h"#,
            ),
            (
                "X-Trace.Id: 7\nContent-Type: text/html",
                "X-Trace.Id: 7\nContent-Type: text/html",
            ),
        ] {
            assert_eq!(shown_text(raw), shown);
        }
    }

    #[test]
    fn json_loses_its_secrets_by_key_and_by_pair_at_any_depth() {
        for (raw, shown) in [
            (
                r#"{"X-Secret.Key":"dummy","X-Trace.Key":"t"}"#,
                r#"{"X-Secret.Key":"[非表示]","X-Trace.Key":"t"}"#,
            ),
            (
                r#"[["authorization","Bearer dummy"],["accept","*/*"],["cookie","id=dummy"]]"#,
                r#"[["authorization","[非表示]"],["accept","*/*"],["cookie","[非表示]"]]"#,
            ),
            (
                r#"["Host","h","Set-Cookie",["a=dummy","b=dummy"],"Accept","*/*"]"#,
                r#"["Host","h","Set-Cookie",[非表示],"Accept","*/*"]"#,
            ),
            (
                r#"{"headers":[{"name":"Cookie","value":"a=dummy"},{"value":"dummy","name":"X-Token.Id"},{"name":"Accept","value":"*/*"}]}"#,
                r#"{"headers":[{"name":"Cookie","value":"[非表示]"},{"value":"[非表示]","name":"X-Token.Id"},{"name":"Accept","value":"*/*"}]}"#,
            ),
            (
                r#"sent {"a":[{"b":{"token" : {"c":["dummy"]}, "n": 1.50}}]} and {"password":"dummy"} now"#,
                r#"sent {"a":[{"b":{"token" : [非表示], "n": 1.50}}]} and {"password":"[非表示]"} now"#,
            ),
            (
                r#"{"\u0063ookie":"dummy","body":"{\"pairs\":[[\"x-csrf\",\"dummy\"]],\"n\":1}"}"#,
                r#"{"\u0063ookie":"[非表示]","body":"{\"pairs\":[[\"x-csrf\",\"[非表示]\"]],\"n\":1}"}"#,
            ),
            (
                r#"{"raw":"GET / HTTP/1.1\r\nCookie: a=dummy\r\nHost: h","next":"http://h/?a=1\u0026token=dummy"}"#,
                r#"{"raw":"GET / HTTP/1.1\r\nCookie: [非表示]\r\nHost: h","next":"http://h/?a=1&token=[非表示]"}"#,
            ),
        ] {
            assert_eq!(shown_text(raw), shown);
        }
    }

    #[test]
    fn a_value_is_hidden_wherever_its_name_stands_among_the_members() {
        let members = [
            r#""value":"dummy""#,
            r#""key":"row-1""#,
            r#""name":"Authorization""#,
            r#""n":{"value":"x","name":"y"}"#,
            r#""Value":["dummy"]"#,
        ];
        let mut tried = 0;
        for order in 0..members.len().pow(5) {
            let order: Vec<usize> = (0..5).map(|place| order / 5_usize.pow(place) % 5).collect();
            if (0..5).any(|member| !order.contains(&member)) {
                continue;
            }
            tried += 1;
            let object: Vec<&str> = order.iter().map(|&member| members[member]).collect();
            let shown = shown_text(&format!("{{{}}} ok", object.join(",")));
            assert!(!shown.contains("dummy"), "{shown}");
            for kept in [members[1], members[2], members[3], "} ok"] {
                assert!(shown.contains(kept), "{shown}");
            }
        }
        assert_eq!(tried, 120);
    }

    #[test]
    fn a_list_of_names_and_values_shows_no_value_of_a_secret() {
        for (raw, shown) in [
            (
                r#"["Vary","Cookie","Authorization","dummy"]"#,
                r#"["Vary","Cookie","[非表示]","[非表示]"]"#,
            ),
            (
                r#"["Accept","application/token","Cookie","dummy","Host","h"]"#,
                r#"["Accept","application/token","[非表示]","[非表示]","Host","h"]"#,
            ),
            (
                r#"["Cookie","session=dummy","Host","h","token",["dummy"],"n",1]"#,
                r#"["Cookie","[非表示]","Host","h","token",[非表示],"n",1]"#,
            ),
            (
                r#"["sent","Cookie","session id","dummy","end"]"#,
                r#"["sent","Cookie","[非表示]","[非表示]","end"]"#,
            ),
            (
                r#"["set-cookie","session","dummy"]"#,
                r#"["set-cookie","[非表示]","[非表示]"]"#,
            ),
            (
                r#"[["session id","dummy"],["Vary","Cookie"],["user id","u"]]"#,
                r#"[["session id","[非表示]"],["Vary","Cookie"],["user id","u"]]"#,
            ),
        ] {
            assert_eq!(shown_text(raw), shown);
        }
        let pairs = [
            r#""Vary","Cookie""#,
            r#""Accept","application/token""#,
            r#""Authorization","dummy""#,
            r#""Cookie","session=dummy""#,
            r#""Set-Cookie",["session","dummy"]"#,
            r#""Host","h""#,
        ];
        for order in 0..pairs.len().pow(4) {
            let list: Vec<&str> = (0..4)
                .map(|at| pairs[order / 6_usize.pow(at) % 6])
                .collect();
            let list = list.join(",");
            for text in [
                format!("[{list}] ok"),
                format!(r#"["sent",{list}] ok"#),
                format!(r#"["sent",{list},"end"] ok"#),
                format!(r#"["sent",{list},"ok""#),
            ] {
                let shown = shown_text(&text);
                assert!(!shown.contains("dummy"), "{text} became {shown}");
            }
        }
    }

    #[test]
    fn json_that_is_cut_off_or_broken_shows_no_secret() {
        for (raw, shown) in [
            (
                r#"[["accept","*/*"],["cookie","a=dummy; b=dum"#,
                r#"[["accept","*/*"],["cookie","[非表示]"#,
            ),
            (r#"{"token":{"a":["dummy","#, r#"{"token":[非表示]"#),
            (
                r#"{"n":1,"body":"{\"token\":\"dummy"#,
                r#"{"n":1,"body":"{\"token\":\"[非表示]"#,
            ),
            (r#"{"n":1,"body":"abc\u30"#, r#"{"n":1,"body":"abc\u30"#),
            (
                r#"{"a":"\"[[\\\"cookie\\\",\\\"dummy \\\\\\"#,
                r#"{"a":"\"[[\\\"cookie\\\",\\\"[非表示]"#,
            ),
            (
                r#"it is 5" wide at http://h.test"#,
                r#"it is 5" wide at http://h.test"#,
            ),
            (r#"say "Cookie: a=dummy; b"#, r#"say "Cookie: [非表示]"#),
            (
                r#"[["authorization","Bearer dummy"],["n","1"],]"#,
                r#"[["authorization","[非表示]"],["n","1"],]"#,
            ),
            (
                "{\"n\": 1, \"token\": \"dummy\", x}\nHost: h",
                "{\"n\": 1, \"token\": \"[非表示]\", x}\nHost: h",
            ),
            (
                "[1, [\"cookie\", \"a=dummy\"; dummy]\nHost: h",
                "[1, [\"cookie\", [非表示]\nHost: h",
            ),
            (
                "{\"token\": {\"a\": [\"dummy\" dummy]}}\nHost: h",
                "{\"token\": [非表示]\nHost: h",
            ),
        ] {
            assert_eq!(shown_text(raw), shown);
        }
        let deep_secret = format!(
            r#"["cookie",{}"dummy"{}]"#,
            "[".repeat(2 * MAX_JSON_DEPTH),
            "]".repeat(2 * MAX_JSON_DEPTH)
        );
        assert_eq!(shown_text(&deep_secret), r#"["cookie",[非表示]]"#);
        assert_eq!(
            shown_text(r#"body "{\"m\":\"[\",\"name\":\"cookie\",\"value\":\"dummy\"}" sent"#),
            r#"body "{\"m\":\"[\",\"name\":\"cookie\",\"value\":\"[非表示]\"}" sent"#
        );
        let nested = |depth: usize| {
            let (open, close) = ("[".repeat(depth), "]".repeat(depth));
            format!(r#"{open}["cookie","dummy"]{close}"#)
        };
        for depth in [MAX_JSON_DEPTH - 1, MAX_JSON_DEPTH, 5 * MAX_JSON_DEPTH] {
            let shown = shown_text(&nested(depth));
            assert!(!shown.contains("dummy"), "{shown}");
        }
        let long = format!(
            r#"[["n","{}"],["cookie","dummy"]]"#,
            "x".repeat(READ_AHEAD * MAX_TEXT_CHARS)
        );
        assert!(!shown_text(&long).contains("dummy"));
    }

    #[test]
    fn a_name_is_judged_with_every_character_a_header_may_have() {
        for symbol in "!#$%&'*+-.^_`|~".chars() {
            for name in [
                format!("X-Token{symbol}Id"),
                format!("X-Token{symbol}Id{symbol}"),
            ] {
                assert_eq!(
                    shown_text(&format!("{name}: dummy\nAccept: text/html")),
                    format!("{name}: [非表示]\nAccept: text/html")
                );
            }
        }
        for (raw, shown) in [
            (
                r"{ 'x-token\'id': 'dummy', accept: '*/*' }",
                r"{ 'x-token\'id': [非表示]",
            ),
            (r#"it's X-Trace'Id: 7"#, r#"it's X-Trace'Id: 7"#),
        ] {
            assert_eq!(shown_text(raw), shown);
        }
    }

    #[test]
    fn an_object_that_is_not_read_to_its_end_does_not_show_its_value() {
        let long = "a".repeat(READ_AHEAD * MAX_TEXT_CHARS);
        let shown = shown_text(&format!(
            r#"{{"headers":[{{"name":"Accept","value":"*/*"}},{{"value":"dummy","meta":"{long}","name":"Cookie"}}]}}"#
        ));
        let start =
            r#"{"headers":[{"name":"Accept","value":"*/*"},{"value":"[非表示]","meta":"aaa"#;
        assert!(shown.starts_with(start), "{shown}");
        for value in [
            format!("\"dummy{long}\""),
            format!("[\"dummy\",\"{long}\"]"),
        ] {
            let shown = shown_text(&format!(r#"{{"n":1,"value":{value},"name":"Cookie"}}"#));
            assert!(shown.starts_with(r#"{"n":1,"value":"#), "{shown}");
            assert!(!shown.contains("dummy"), "{shown}");
        }
    }

    #[test]
    fn no_text_cut_at_any_place_shows_what_the_whole_text_hides() {
        let texts = [
            r#"{"headers":[{"value":"ЖЖ","meta":[1,{"a":"b"}],"name":"Cookie"},{"key":"n","value":["ЖЖ"],"name":"X-Token'Id"}],"token":{"a":"ЖЖ"}}"#,
            r#"[["cookie","ЖЖ"],["n",{"value":{"value":"ЖЖ","name":"cookie"},"key":"n"}]]"#,
            r#"sent "{\"value\":\"ЖЖ\",\"n\":1,\"name\":\"Cookie\"}" to https://o'neil:ЖЖ@h.test/?token=ЖЖ'ЖЖ"#,
            "X-Token`Id: ЖЖ\n\tЖЖ\nHost: h",
        ];
        for text in texts {
            for (cut, _) in text.char_indices().chain([(text.len(), ' ')]) {
                let shown = without_secrets(&text[..cut], cut < text.len());
                assert!(!shown.contains('Ж'), "{} became {shown}", &text[..cut]);
            }
        }
    }

    #[test]
    fn what_stands_between_a_name_and_its_value_does_not_part_them() {
        let deep = format!(
            "{}1{}",
            "[".repeat(2 * MAX_JSON_DEPTH),
            "]".repeat(2 * MAX_JSON_DEPTH)
        );
        for between in [deep.as_str(), r#""\ud83d""#, "1e999", r#""5\" {\"""#] {
            for (first, last) in [
                (r#""name":"Cookie""#, r#""value":"dummy""#),
                (r#""value":"dummy""#, r#""name":"Cookie""#),
            ] {
                let shown = shown_text(&format!(
                    r#"{{"m":{between},{first},"n":{between},{last}}} ok"#
                ));
                assert!(!shown.contains("dummy"), "{shown}");
                assert!(shown.ends_with("} ok"), "{shown}");
            }
        }
    }

    #[test]
    fn a_quotation_mark_before_json_does_not_hide_it_from_its_reader() {
        let deep = format!("5\" [{}", "[".repeat(MAX_JSON_DEPTH));
        let deep = format!("{deep}{}, ", "]".repeat(MAX_JSON_DEPTH));
        for before in ["5\" ", "say \"hi ", "[\"a ", "{\"a\": \"b ", &deep] {
            for json in [
                r#"{"Cookie":"dummy","n":1}"#,
                r#"{"value":"dummy","name":"Cookie"}"#,
                r#"[["cookie","dummy"]]"#,
            ] {
                let shown = shown_text(&format!("{before}{json}"));
                assert!(!shown.contains("dummy"), "{shown}");
            }
        }
    }

    #[test]
    fn a_long_property_shows_nothing_after_the_part_the_browser_left_out() {
        let mut recorder = Recorder::new();
        let head = r#"{"user":"u","address":"a street of 50 characters"#;
        let head = format!("{head:x<50}");
        let tail = format!("{:x<49}", r#"word":"dummy","n":1}"#);
        let mut shown = |value: String| {
            let property = json!({"name": "body", "type": "string", "value": value});
            let preview = json!({"description": "Object", "properties": [property]});
            let object = json!({"type": "object", "description": "Object", "preview": preview});
            log(&mut recorder, "log", json!([object])).text
        };
        let long = shown(format!("{head}…{tail}"));
        assert!(!long.contains("dummy"), "{long}");
        assert!(
            long.contains("a street of 50") && long.ends_with("…\"}"),
            "{long}"
        );
        assert_eq!(shown("wait… done".into()), r#"{body: "wait… done"}"#);
        for (start, tail, last) in [
            (r#"{"title":"…"#, r#"d":"dummy","suffix":""#, "aaa…\"}"),
            ("… 😀 ", "dummy", "aaa…\"}"),
            (
                "…\nAuthorization: Bearer ",
                "dummy\nHost: h",
                "Authorization: [非表示]",
            ),
        ] {
            let kept = V8_UNITS_BEFORE_ELLIPSIS - start.encode_utf16().count();
            let head = format!("{start}{}", "a".repeat(kept));
            let long = shown(format!("{head}…{tail:x>49}"));
            assert!(!long.contains("dummy"), "{long}");
            assert!(long.starts_with(r#"{body: ""#), "{long}");
            assert!(long.contains(last) && !long.contains("Host"), "{long}");
        }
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
            (
                "//alice:dummy@h.test/?token=dummy&a=1",
                "//h.test/?token=[非表示]&a=1",
            ),
            (
                "/login?token=dummy&next=https://h.test/",
                "/login?token=[非表示]&next=https://h.test/",
            ),
            ("/login?next=//alice:dummy@h.test/", "/login?next=//h.test/"),
            (
                r#"{"next":"\/\/alice:dummy@h.test\/a"}"#,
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
    fn json_without_a_secret_is_kept_as_it_was_written() {
        for text in [
            "{ \"a\" : 1.0,\n\t\"big\": 123456789012345678901234567890, \"u\": \"\\u00e9\\/\" }",
            "[HMR] connected [1, 2] {} [] [object Object] \"it's\" { a: 1 }",
            r#"["GET","http://h/a","nothing to hide","x"]"#,
        ] {
            assert_eq!(shown_text(text), text);
        }
    }

    #[test]
    fn a_logged_secret_is_gone_from_the_answer_to_every_client() {
        let mut recorder = Recorder::new();
        for value in [
            "X-Token.Id: dummy",
            r#"{"X-Secret.Key":"dummy"}"#,
            r#"[["authorization","Bearer dummy"],["cookie","id=dummy"]]"#,
        ] {
            log(
                &mut recorder,
                "log",
                json!([{"type": "string", "value": value}]),
            );
        }
        let property = |value: &str| json!({"name": "sent", "type": "string", "value": value});
        log(
            &mut recorder,
            "log",
            json!([{"type": "object", "description": "Object", "preview": {"description": "Object",
            "properties": [property("[[\"cookie\",\"\u{a0}dummy\"]]"), property("X-Token.Id: dummy")]}}]),
        );
        log(
            &mut recorder,
            "log",
            json!([{"type": "string", "value": "Content-Type: text/html"}]),
        );
        let stored = serde_json::to_string(&recorder.console(&ConsoleFilter::default())).unwrap();
        assert!(!stored.contains("dummy"), "{stored}");
        assert!(stored.contains("X-Token.Id: [非表示]\\\"}"), "{stored}");
        assert!(stored.contains("Content-Type: text/html"), "{stored}");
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
            "[0,",
            "\":",
            "[\"token\",",
            "{\"token\":",
            "[{\"name\":\"token\",\"value\":[",
            "{\"value\":",
            "[{\"value\":1,\"n\":",
            "'token':",
            "\\':\"",
            "\"{",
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
                r#"{"next":"https:\/\/u:dummy@h\/?token=dummy","n":1}"#,
                r#"{"next":"https://h/?token=[非表示]","n":1}"#,
            ),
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
