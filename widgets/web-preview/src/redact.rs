use std::ops::Range;

use crate::limits::MAX_TEXT_CHARS;
use crate::model::Header;

const HIDDEN: &str = "[非表示]";
const MAX_HEADERS: usize = 100;
const MAX_NAME_CHARS: usize = 256;

const SENSITIVE: &[&str] = &[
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

const ADDRESS_HEADERS: &[&str] = &[":path", "content-location", "location", "referer"];

const VISIBLE_TYPES: &[&str] = &[
    "",
    "button",
    "checkbox",
    "color",
    "date",
    "datetime-local",
    "email",
    "file",
    "image",
    "month",
    "number",
    "radio",
    "range",
    "reset",
    "search",
    "submit",
    "tel",
    "text",
    "time",
    "url",
    "week",
];

const NAMED_CHARACTERS: &[(&str, u8)] = &[
    ("lt", b'<'),
    ("gt", b'>'),
    ("quot", b'"'),
    ("apos", b'\''),
    ("equals", b'='),
    ("sol", b'/'),
    ("tab", b'\t'),
    ("newline", b'\n'),
];

const MAX_READS_PER_BYTE: usize = 16;

fn is_sensitive(name: &str) -> bool {
    let name = name.to_ascii_lowercase().replace('_', "-");
    SENSITIVE.iter().any(|word| name.contains(word))
}

pub fn headers(raw: &serde_json::Value) -> Vec<Header> {
    let Some(raw) = raw.as_object() else {
        return Vec::new();
    };
    raw.iter()
        .take(MAX_HEADERS)
        .map(|(name, value)| {
            let value = if is_sensitive(name) {
                HIDDEN.to_owned()
            } else {
                let value = match value {
                    serde_json::Value::String(text) => text.clone(),
                    other => other.to_string(),
                };
                let is_address = ADDRESS_HEADERS
                    .iter()
                    .any(|header| header.eq_ignore_ascii_case(name));
                let shown = if is_address {
                    value.split('\n').map(url).collect::<Vec<_>>().join("\n")
                } else {
                    value
                };
                clip(&shown, MAX_TEXT_CHARS).0
            };
            Header {
                name: clip(name, MAX_NAME_CHARS).0,
                value,
            }
        })
        .collect()
}

pub fn url(raw: &str) -> String {
    let (before_fragment, fragment) = match raw.split_once('#') {
        Some((before, fragment)) => (before, Some(fragment)),
        None => (raw, None),
    };
    let (address, query) = match before_fragment.split_once('?') {
        Some((address, query)) => (address, Some(query)),
        None => (before_fragment, None),
    };
    let mut shown = without_user_info(address);
    if let Some(query) = query {
        shown.push('?');
        shown.push_str(&without_secrets(query));
    }
    if let Some(fragment) = fragment {
        shown.push('#');
        match fragment.split_once('?') {
            Some((route, query)) if !route.contains('=') => {
                shown.push_str(route);
                shown.push('?');
                shown.push_str(&without_secrets(query));
            }
            _ => shown.push_str(&without_secrets(fragment)),
        }
    }
    shown
}

fn without_user_info(address: &str) -> String {
    let rest = if let Some((scheme, rest)) = address.split_once(':')
        && (scheme.eq_ignore_ascii_case("http") || scheme.eq_ignore_ascii_case("https"))
    {
        rest
    } else if let Some((_, rest)) = address.split_once("//") {
        rest
    } else if address.starts_with(r"\\") {
        address
    } else {
        return address.to_owned();
    };
    let start = address.len() - rest.trim_start_matches(['/', '\\']).len();
    let end = address[start..]
        .find(['/', '\\'])
        .map_or(address.len(), |at| start + at);
    match address[start..end].rfind('@') {
        Some(at) => format!("{}{}", &address[..start], &address[start + at + 1..]),
        None => address.to_owned(),
    }
}

fn without_secrets(parameters: &str) -> String {
    parameters
        .split('&')
        .map(without_secret)
        .collect::<Vec<_>>()
        .join("&")
}

fn without_secret(parameter: &str) -> String {
    let mut value_start = None;
    for (name_end, _) in parameter.match_indices('=') {
        let name = match value_start {
            None => &parameter[..name_end],
            Some(start) => {
                let value = &parameter[start..name_end];
                let nested = value.rfind(['?', ';']).map_or(0, |at| at + 1);
                &value[nested..]
            }
        };
        if is_sensitive(&percent_decoded(name)) {
            return format!("{}={HIDDEN}", &parameter[..name_end]);
        }
        value_start = Some(name_end + 1);
    }
    parameter.to_owned()
}

fn percent_decoded(name: &str) -> String {
    let mut decoded = Vec::with_capacity(name.len());
    let mut rest = name.as_bytes();
    while let Some((&byte, after)) = rest.split_first() {
        let escaped = (byte == b'%')
            .then(|| after.first_chunk::<2>())
            .flatten()
            .and_then(|digits| std::str::from_utf8(digits).ok())
            .and_then(|digits| u8::from_str_radix(digits, 16).ok());
        match escaped {
            Some(byte) => {
                decoded.push(byte);
                rest = &after[2..];
            }
            None => {
                decoded.push(byte);
                rest = after;
            }
        }
    }
    String::from_utf8_lossy(&decoded).into_owned()
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
struct Escapes {
    slashes: u32,
    percents: u32,
    references: u32,
}

impl Escapes {
    const ANY: Escapes = Escapes {
        slashes: u32::MAX,
        percents: u32::MAX,
        references: u32::MAX,
    };

    fn within(self, most: Escapes) -> bool {
        self.slashes <= most.slashes
            && self.percents <= most.percents
            && self.references <= most.references
    }
}

struct Character {
    symbol: u8,
    escapes: Escapes,
    end: usize,
}

impl Character {
    fn is_space(&self) -> bool {
        self.symbol.is_ascii_whitespace()
    }

    fn is_quote(&self) -> bool {
        matches!(self.symbol, b'"' | b'\'')
    }
}

fn character(html: &str, at: usize) -> Character {
    let bytes = html.as_bytes();
    let slashes = bytes[at..]
        .iter()
        .take_while(|&&byte| byte == b'\\')
        .count();
    let after = at + slashes;
    let coded = |digits: usize| {
        let end = after + 1 + digits;
        Some((byte_of(html.get(after + 1..end)?, 16)?, end))
    };
    let escaped = match (slashes, bytes.get(after)) {
        (0, Some(b'%')) | (1.., Some(b'x')) => coded(2),
        (1.., Some(b'u')) => coded(4),
        (1.., Some(b'n' | b'r' | b't' | b'f')) => Some((b' ', after + 1)),
        (1.., Some(&symbol @ (b'"' | b'\'' | b'/'))) => Some((symbol, after + 1)),
        (1.., Some(b'&')) if reference(html, after + 1).is_some_and(|named| named.is_quote()) => {
            Some((b'&', after + 1))
        }
        _ => None,
    };
    let read = match escaped {
        Some((symbol, end)) => Character {
            symbol,
            escapes: Escapes {
                slashes: usize::BITS - slashes.leading_zeros(),
                percents: u32::from(slashes == 0),
                references: 0,
            },
            end,
        },
        None if slashes > 0 => Character {
            symbol: b'\\',
            escapes: Escapes::default(),
            end: after,
        },
        None => Character {
            symbol: bytes.get(at).copied().unwrap_or_default(),
            escapes: Escapes::default(),
            end: bytes.len().min(at + 1),
        },
    };
    match (read.symbol == b'&')
        .then(|| reference(html, read.end))
        .flatten()
    {
        Some(named) => Character {
            escapes: Escapes {
                references: named.escapes.references,
                ..read.escapes
            },
            ..named
        },
        None => read,
    }
}

fn reference(html: &str, start: usize) -> Option<Character> {
    let mut name = &html[start..];
    let mut references = 1;
    while let Some(inner) = name.strip_prefix("amp;") {
        name = inner;
        references += 1;
    }
    let length = name
        .bytes()
        .position(|byte| !(byte.is_ascii_alphanumeric() || byte == b'#'))?;
    let end = html.len() - name.len() + length + 1;
    let name = name[length..].starts_with(';').then(|| &name[..length])?;
    let symbol = match name.strip_prefix('#') {
        Some(number) => match number.strip_prefix('x') {
            Some(digits) => byte_of(digits, 16)?,
            None => byte_of(number, 10)?,
        },
        None => NAMED_CHARACTERS
            .iter()
            .find_map(|&(known, symbol)| (known == name).then_some(symbol))?,
    };
    Some(Character {
        symbol,
        escapes: Escapes {
            references,
            ..Default::default()
        },
        end,
    })
}

fn byte_of(digits: &str, radix: u32) -> Option<u8> {
    let code = u32::from_str_radix(digits, radix).ok()?;
    u8::try_from(code).ok()
}

fn name_end(html: &str, mut at: usize, expected: &str) -> Option<usize> {
    for byte in expected.bytes() {
        let next = character(html, at);
        if next.symbol.to_ascii_lowercase() != byte {
            return None;
        }
        at = next.end;
    }
    Some(at)
}

struct Attribute<'a> {
    name: &'a str,
    first_word: Range<usize>,
    value: Range<usize>,
}

impl Attribute<'_> {
    fn named(&self, expected: &str) -> bool {
        name_end(self.name, 0, expected) == Some(self.name.len())
    }
}

fn attributes(
    html: &str,
    mut at: usize,
    tag_escapes: Escapes,
    quote_escapes: Escapes,
    least_end: usize,
) -> (Vec<Attribute<'_>>, usize) {
    let skip = |mut at: usize, stops: &dyn Fn(&Character) -> bool| {
        while at < html.len() {
            let next = character(html, at);
            if stops(&next) {
                break;
            }
            at = next.end;
        }
        at
    };
    let ends_word = |next: &Character| next.is_space() || next.symbol == b'>';
    let ends_tag = |next: &Character| {
        next.symbol == b'>' && next.escapes.within(tag_escapes) && next.end > least_end
    };
    let mut found = Vec::new();
    let mut value_end = 0;
    loop {
        at = skip(at, &|next| {
            ends_tag(next) || !(ends_word(next) || next.symbol == b'/')
        });
        let first = character(html, at);
        if at == html.len() || ends_tag(&first) {
            return (found, at);
        }
        let name_end = skip(first.end, &|next| {
            ends_word(next) || matches!(next.symbol, b'=' | b'/')
        });
        let name = &html[at..name_end];
        let equals = character(html, skip(name_end, &|next| !next.is_space()));
        if equals.symbol != b'=' {
            found.push(Attribute {
                name,
                first_word: name_end..name_end,
                value: name_end..name_end,
            });
            at = name_end;
            continue;
        }
        let mut start = skip(equals.end, &|next| !next.is_space());
        let quote = character(html, start);
        let mark = quote.is_quote().then(|| &html[start..quote.end]);
        if let Some(mark) = mark
            && quote.escapes.within(quote_escapes)
        {
            start = quote.end;
            let end = if mark.len() == 1 {
                html[start..]
                    .find(mark)
                    .map_or(html.len(), |length| start + length)
            } else {
                skip(start, &|next| {
                    next.symbol == quote.symbol && next.escapes == quote.escapes
                })
            };
            found.push(Attribute {
                name,
                first_word: start..end,
                value: start..end,
            });
            at = character(html, end).end;
            continue;
        }
        at = skip(start, &ends_word);
        if value_end < start {
            value_end = skip(start, &|next| {
                ends_word(next) && next.escapes.within(tag_escapes)
            });
        }
        let without_quotes = |end: usize| match mark {
            Some(mark) if end > start => {
                let value = &html[quote.end..end];
                let length = value.strip_suffix(mark).unwrap_or(value).len();
                quote.end..quote.end + length
            }
            _ => start..end,
        };
        found.push(Attribute {
            name,
            first_word: without_quotes(at),
            value: without_quotes(value_end),
        });
    }
}

fn secret_values(html: &str) -> Vec<Range<usize>> {
    const NAME: &str = "input";
    let html = html.to_ascii_lowercase();
    let mut secret = Vec::new();
    let mut unread = html.len().saturating_mul(MAX_READS_PER_BYTE);
    let mut at = 0;
    while let Some(length) = html[at..].find(['<', '&', '\\', '%']) {
        let opening = character(&html, at + length);
        at = opening.end;
        if opening.symbol != b'<' {
            continue;
        }
        let Some(name_end) = name_end(&html, at, NAME) else {
            continue;
        };
        let after = character(&html, name_end);
        if name_end < html.len() && !after.is_space() && !matches!(after.symbol, b'/' | b'>') {
            continue;
        }
        let mut tag_end = name_end;
        for quote_escapes in [Escapes::ANY, opening.escapes] {
            let (attributes, end) =
                attributes(&html, name_end, opening.escapes, quote_escapes, tag_end);
            tag_end = end;
            if attributes.iter().any(|attribute| {
                attribute.named("type")
                    && !VISIBLE_TYPES.contains(&&html[attribute.first_word.clone()])
            }) {
                secret.extend(
                    attributes
                        .into_iter()
                        .filter(|attribute| attribute.named("value") && !attribute.value.is_empty())
                        .map(|attribute| attribute.value),
                );
            }
            unread = unread.saturating_sub(end - name_end);
        }
        if unread == 0 {
            secret.push(name_end..html.len());
            break;
        }
    }
    secret.sort_by_key(|value| value.start);
    secret
}

pub fn html(raw: &str) -> String {
    let mut shown = String::with_capacity(raw.len());
    let mut copied = 0;
    for value in secret_values(raw) {
        if value.start >= copied {
            shown.push_str(&raw[copied..value.start]);
            shown.push_str(HIDDEN);
        }
        copied = copied.max(value.end);
    }
    shown.push_str(&raw[copied..]);
    shown
}

const HIDDEN_VALUE: &str = "\"[非表示]\"";
const SCRIPTS: &[&str] = &["javascript", "ecmascript", "css", "html", "xml", "svg"];
const LEAST_BEARER: usize = 20;

/// Whether a body of this type is written in a language where a bare word after
/// `token =` is a name and no value.
pub fn is_code(mime: &str) -> bool {
    let mime = mime.to_ascii_lowercase();
    SCRIPTS.iter().any(|kind| mime.contains(kind))
}

/// The body of a response without the values that its names call secret, and
/// without what looks like a bearer or a JSON Web Token under any name. It works
/// on the text as it stands, so that a body that is cut or no valid JSON is
/// covered too, and all else keeps its order and its spelling.
pub fn body(raw: &str, mime: &str) -> String {
    let markup = is_code(mime) && !mime.to_ascii_lowercase().contains("script");
    let text = if markup { html(raw) } else { raw.to_owned() };
    let is_code = is_code(mime);
    let is_json =
        mime.to_ascii_lowercase().contains("json") || text.trim_start().starts_with(['{', '[']);
    let mut found = tokens(&text);
    let bytes = text.as_bytes();
    let mut at = 0;
    while at < bytes.len() {
        if !in_a_name(bytes[at]) {
            at += 1;
            continue;
        }
        let end = skip(bytes, at, in_a_name);
        if is_sensitive(&text[at..end]) {
            found.extend(value_after(bytes, at, end, is_code, is_json));
        }
        at = end;
    }
    found.retain(|(place, _)| !place.is_empty());
    found.sort_by_key(|(place, _)| place.start);
    let mut shown = String::with_capacity(text.len());
    let mut copied = 0;
    for (place, instead) in found {
        if place.start >= copied {
            shown.push_str(&text[copied..place.start]);
            shown.push_str(instead);
        }
        copied = copied.max(place.end);
    }
    shown.push_str(&text[copied..]);
    shown
}

type Hiding = (Range<usize>, &'static str);

fn in_a_name(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-' | b'.' | b'$')
}

fn skip(bytes: &[u8], from: usize, goes_on: impl Fn(u8) -> bool) -> usize {
    let rest = &bytes[from.min(bytes.len())..];
    let length = rest.iter().position(|&byte| !goes_on(byte));
    from + length.unwrap_or(rest.len())
}

fn skip_space(bytes: &[u8], from: usize) -> usize {
    skip(bytes, from, |byte| byte.is_ascii_whitespace())
}

/// A quote, how many backslashes stand before it, and where it ends: a JSON text
/// within a JSON string writes its own quotes as `\"`.
fn quote(bytes: &[u8], at: usize) -> Option<(u8, usize, usize)> {
    let mark = skip(bytes, at, |byte| byte == b'\\');
    let &byte = bytes.get(mark)?;
    matches!(byte, b'"' | b'\'' | b'`').then_some((byte, mark - at, mark + 1))
}

/// Where the text after an opening quote ends, before the backslashes of the closing one.
fn end_of_quoted(bytes: &[u8], from: usize, mark: u8, slashes: usize) -> usize {
    let mut before = 0;
    for (at, &byte) in bytes.iter().enumerate().skip(from) {
        if byte == b'\\' {
            before += 1;
            continue;
        }
        let closes = match slashes {
            0 => before % 2 == 0,
            _ => before <= slashes,
        };
        if byte == mark && closes {
            return at - before.min(slashes);
        }
        before = 0;
    }
    bytes.len()
}

fn end_of_brackets(bytes: &[u8], from: usize, slashes: usize) -> usize {
    let (mut depth, mut at) = (0_usize, from);
    while at < bytes.len() {
        match bytes[at] {
            b'{' | b'[' => depth += 1,
            b'}' | b']' => {
                depth -= 1;
                if depth == 0 {
                    return at + 1;
                }
            }
            b'"' => at = end_of_quoted(bytes, at + 1, b'"', slashes) + slashes,
            _ => {}
        }
        at += 1;
    }
    bytes.len()
}

fn value_after(
    bytes: &[u8],
    start: usize,
    end: usize,
    is_code: bool,
    is_json: bool,
) -> Option<Hiding> {
    // A key such as "Session ID" goes on after its first word.
    let name_end = skip(bytes, end, |byte| in_a_name(byte) || byte == b' ');
    if let Some((_, slashes, after)) = quote(bytes, name_end) {
        let next = skip_space(bytes, after);
        return match bytes.get(next)? {
            b':' => value_of_a_key(bytes, skip_space(bytes, next + 1), slashes),
            _ if after > next || !is_code => None,
            _ => value_of_an_attribute(bytes, next),
        };
    }
    let sign = skip_space(bytes, end);
    let &separator = bytes.get(sign)?;
    if !matches!(separator, b'=' | b':') || matches!(bytes.get(sign + 1), Some(b'=' | b'>' | b':'))
    {
        return None;
    }
    let value = skip_space(bytes, sign + 1);
    if let Some((mark, slashes, from)) = quote(bytes, value) {
        // In JSON a quote after `token:` ends the text that says so.
        let is_the_end_of_a_text = is_json && (separator, mark, value) == (b':', b'"', sign + 1);
        return (!is_the_end_of_a_text)
            .then(|| (from..end_of_quoted(bytes, from, mark, slashes), HIDDEN));
    }
    if is_code {
        return None;
    }
    let ends_a_word = |byte: u8| {
        byte.is_ascii_whitespace()
            || matches!(byte, b'&' | b';' | b',' | b'<' | b'"' | b'\'' | b'\\')
    };
    if separator == b'=' {
        return Some((value..skip(bytes, value, |byte| !ends_a_word(byte)), HIDDEN));
    }
    let line = bytes[..start].iter().rposition(|&byte| byte == b'\n');
    let before = &bytes[line.map_or(0, |at| at + 1)..start];
    let begins_the_line = before.iter().all(|&b| b.is_ascii_whitespace() || b == b'-');
    (begins_the_line && !is_json).then(|| (value..skip(bytes, value, |byte| byte != b'\n'), HIDDEN))
}

fn value_of_a_key(bytes: &[u8], at: usize, slashes: usize) -> Option<Hiding> {
    if let Some((mark, slashes, from)) = quote(bytes, at) {
        return Some((from..end_of_quoted(bytes, from, mark, slashes), HIDDEN));
    }
    match bytes.get(at)? {
        b'{' | b'[' => Some((at..end_of_brackets(bytes, at, slashes), HIDDEN_VALUE)),
        b'0'..=b'9' | b'-' => Some((at..skip(bytes, at, in_a_name), HIDDEN_VALUE)),
        // null, true and false tell no secret.
        _ => None,
    }
}

/// As in `<meta name="csrf-token" content="…">`.
fn value_of_an_attribute(bytes: &[u8], at: usize) -> Option<Hiding> {
    let name = ["content", "value"]
        .into_iter()
        .find(|name| bytes[at..].starts_with(name.as_bytes()))?;
    let sign = skip_space(bytes, at + name.len());
    let value = skip_space(bytes, sign + 1);
    let (mark, slashes, from) = quote(bytes, value).filter(|_| bytes.get(sign) == Some(&b'='))?;
    Some((from..end_of_quoted(bytes, from, mark, slashes), HIDDEN))
}

fn tokens(text: &str) -> Vec<Hiding> {
    const JWT: &str = "eyJ";
    const BEARER: &str = "bearer ";
    let bytes = text.as_bytes();
    let in_a_token = |byte: u8| in_a_name(byte) || matches!(byte, b'~' | b'+' | b'/' | b'=');
    let web_tokens = text.match_indices(JWT).filter_map(|(at, _)| {
        let end = skip(bytes, at, in_a_name);
        let is_one = text[at..end].bytes().filter(|&byte| byte == b'.').count() >= 2;
        is_one.then_some((at..end, HIDDEN))
    });
    let lower = text.to_ascii_lowercase();
    let bearers = lower.match_indices(BEARER).filter_map(|(at, _)| {
        let start = at + BEARER.len();
        let end = skip(bytes, start, in_a_token);
        (end - start >= LEAST_BEARER).then_some((start..end, HIDDEN))
    });
    web_tokens.chain(bearers).collect()
}

pub fn clip(text: &str, max_chars: usize) -> (String, bool) {
    match text.char_indices().nth(max_chars) {
        Some((end, _)) => (text[..end].to_owned(), true),
        None => (text.to_owned(), false),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn value_of(name: &str) -> String {
        let raw = serde_json::json!({ name: "s3cret" });
        let [header] = headers(&raw).try_into().unwrap();
        assert_eq!(header.name, name);
        header.value
    }

    #[test]
    fn a_header_that_carries_a_secret_loses_its_value() {
        for name in [
            "Authorization",
            "Proxy-Authorization",
            "Cookie",
            "Set-Cookie",
            "X-Auth-Token",
            "X-Client-Secret",
            "X-Api-Key",
            "X_API_KEY",
            "ApiKey",
            "X-Password",
            "X-Session-Id",
            "X-CSRF-Protection",
        ] {
            assert_eq!(value_of(name), HIDDEN, "{name}");
        }
    }

    #[test]
    fn header_names_are_matched_without_regard_to_case() {
        for name in [
            "authorization",
            "AUTHORIZATION",
            "aUtHoRiZaTiOn",
            "SET-COOKIE",
            "x-ToKeN",
        ] {
            assert_eq!(value_of(name), HIDDEN, "{name}");
        }
    }

    #[test]
    fn other_headers_keep_their_value() {
        for name in ["Content-Type", "Accept", "X-Request-Id"] {
            assert_eq!(value_of(name), "s3cret", "{name}");
        }
        assert_eq!(
            headers(&serde_json::json!({"Age": 5})),
            [Header {
                name: "Age".into(),
                value: "5".into()
            }]
        );
        assert_eq!(headers(&serde_json::Value::Null), []);
    }

    #[test]
    fn a_header_that_names_an_address_loses_the_secrets_in_it() {
        let raw = serde_json::json!({
            "Referer": "https://me:pw@example.com/?access_token=abc",
            ":path": "/items?api_key=abc&page=2",
        });
        let shown: Vec<String> = headers(&raw).into_iter().map(|h| h.value).collect();
        assert_eq!(
            shown,
            [
                "/items?api_key=[非表示]&page=2",
                "https://example.com/?access_token=[非表示]"
            ]
        );
    }

    #[test]
    fn headers_are_bounded_in_number_and_length() {
        let many: serde_json::Map<_, _> = (0..MAX_HEADERS + 5)
            .map(|n| (format!("h{n}"), "あ".repeat(MAX_TEXT_CHARS + 1).into()))
            .collect();
        let shown = headers(&many.into());
        assert_eq!(shown.len(), MAX_HEADERS);
        assert!(
            shown
                .iter()
                .all(|header| header.value.chars().count() == MAX_TEXT_CHARS)
        );
    }

    #[test]
    fn an_address_loses_its_user_info() {
        for (raw, shown) in [
            ("https:///me:pw@example.com/a", "https:///example.com/a"),
            (r"https:\\me:pw@example.com/a", r"https:\\example.com/a"),
            ("https://me:pw@example.com/a", "https://example.com/a"),
            ("https://me@example.com", "https://example.com"),
            ("https://a@b:c@example.com?x=1", "https://example.com?x=1"),
            ("//me:pw@example.com/a", "//example.com/a"),
            ("https://example.com/@me", "https://example.com/@me"),
            ("https://example.com/?to=a@b", "https://example.com/?to=a@b"),
        ] {
            assert_eq!(url(raw), shown);
        }
    }

    #[test]
    fn every_address_in_a_repeated_header_is_redacted() {
        let raw = serde_json::json!({
            "Location": "https://one.example/a#top\nhttps://me:pw@two.example/b?token=dummy"
        });
        assert_eq!(
            headers(&raw)[0].value,
            "https://one.example/a#top\nhttps://two.example/b?token=[非表示]"
        );
    }

    #[test]
    fn an_address_loses_the_values_of_secret_parameters() {
        for (raw, shown) in [
            (
                "http://h/?access_token=a.b&page=2",
                "http://h/?access_token=[非表示]&page=2",
            ),
            ("http://h/?a=1&API_KEY=x", "http://h/?a=1&API_KEY=[非表示]"),
            ("http://h/?%74oken=x", "http://h/?%74oken=[非表示]"),
            ("http://h/?token=a=b", "http://h/?token=[非表示]"),
            (
                "http://h/cb#id_token=x&state=1",
                "http://h/cb#id_token=[非表示]&state=1",
            ),
            ("http://h/#/r?session=x", "http://h/#/r?session=[非表示]"),
            ("http://h/?token", "http://h/?token"),
            ("http://h/token/x?", "http://h/token/x?"),
        ] {
            assert_eq!(url(raw), shown);
        }
    }

    #[test]
    fn a_secret_parameter_loses_its_whole_value_up_to_the_next_ampersand() {
        for (raw, shown) in [
            (
                "http://h/?token=prefix?tail&x=1",
                "http://h/?token=[非表示]&x=1",
            ),
            (
                "http://h/?password=prefix;tail&x=1",
                "http://h/?password=[非表示]&x=1",
            ),
            (
                "http://h/?token=prefix;b=tail&x=1",
                "http://h/?token=[非表示]&x=1",
            ),
            (
                "http://h/cb#id_token=prefix?tail&x=1",
                "http://h/cb#id_token=[非表示]&x=1",
            ),
            (
                "http://h/#/r?session=prefix?tail;tail&x=1",
                "http://h/#/r?session=[非表示]&x=1",
            ),
        ] {
            assert_eq!(url(raw), shown);
            let header = headers(&serde_json::json!({ "Referer": raw }));
            assert_eq!(header[0].value, shown);
        }
    }

    #[test]
    fn a_secret_parameter_inside_the_value_of_another_loses_its_value() {
        for (raw, shown) in [
            (
                "http://h/?a=1;token=x;y&b=2",
                "http://h/?a=1;token=[非表示]&b=2",
            ),
            (
                "http://h/?next=/cb?token=x&b=2",
                "http://h/?next=/cb?token=[非表示]&b=2",
            ),
            ("http://h/?a;token=x", "http://h/?a;token=[非表示]"),
            ("http://h/?token?a=x", "http://h/?token?a=[非表示]"),
        ] {
            assert_eq!(url(raw), shown);
        }
    }

    #[test]
    fn a_route_named_like_a_secret_keeps_its_parameters() {
        for raw in [
            "http://h/#/session/list?page=2",
            "http://h/#/r?page=2&next=/token/list?page=3",
            "http://h/?next=/session/list?page=2",
        ] {
            assert_eq!(url(raw), raw);
        }
    }

    #[test]
    fn password_and_hidden_inputs_lose_their_value() {
        for (raw, shown) in [
            (
                r#"<input type="password" value="s3cret">"#,
                r#"<input type="password" value="[非表示]">"#,
            ),
            (
                r#"<form><INPUT VALUE='s3 > cret' name=csrf TYPE=Hidden /></form>"#,
                r#"<form><INPUT VALUE='[非表示]' name=csrf TYPE=Hidden /></form>"#,
            ),
            (
                "<input\n type = hidden\n value = s3cret>日本語",
                "<input\n type = hidden\n value = [非表示]>日本語",
            ),
            (
                r#"<input type="hidden" value="s3cret"#,
                r#"<input type="hidden" value="[非表示]"#,
            ),
        ] {
            assert_eq!(html(raw), shown);
        }
    }

    #[test]
    fn escaped_names_in_embedded_inputs_still_hide_their_values() {
        for raw in [
            r#"<iframe srcdoc="&lt;&#105;nput type=hidden value=dummy&gt;"></iframe>"#,
            r#"<iframe srcdoc="&lt;input t&#121;pe=password valu&#101;=dummy&gt;"></iframe>"#,
            r#"<iframe src="data:text/html,%3C%69nput%20type=hidden%20%76alue=dummy%3E"></iframe>"#,
            r#"<script>const t = "\u003cinput \u0074ype=hidden \u0076alue=dummy>";</script>"#,
        ] {
            assert_eq!(html(raw), raw.replace("dummy", HIDDEN));
        }
    }

    #[test]
    fn equivalent_quote_references_delimit_the_same_attribute() {
        for raw in [
            r#"<iframe srcdoc="&lt;input type=&quot;hidden&#34; value=&#x22;dummy&quot;&gt;"></iframe>"#,
            r#"<iframe srcdoc="&lt;input value=&quot;dummy&#34; type=password&gt;"></iframe>"#,
            r#"<input type="hidden" value="a&quot;dummy">"#,
        ] {
            assert!(!html(raw).contains("dummy"), "{raw}");
        }
    }

    #[test]
    fn an_input_loses_its_value_whatever_text_stands_before_it() {
        for kind in ["hidden", "password"] {
            let input = format!(r#"<input type="{kind}" value="dummy">"#);
            for before in [
                r#"<script>const template = '<input value="';</script>"#,
                r#"<script>const template = "<input value='";</script>"#,
                r#"<script>const template = '<input type="text" value="';</script>"#,
                r#"<script><!-- <script> </script> <input value=" --></script>"#,
                r#"<!-- <input value=" -->"#,
                r#"<style>/* <input value=" */</style>"#,
                r#"<p title='<input value="'>"#,
                r#"<input value="a" placeholder='<input value="'>"#,
                "<input <input value='",
            ] {
                assert_eq!(
                    html(&format!("<div>{before}{input}</div>")),
                    format!("<div>{before}{}</div>", input.replace("dummy", HIDDEN)),
                );
            }
        }
    }

    #[test]
    fn a_tag_cut_off_inside_a_script_hides_too_much_rather_than_too_little() {
        for kind in ["hidden", "password"] {
            let shown = html(&format!(
                r#"<script>const t = '<input type="{kind}" value="';</script><input type="{kind}" value="dummy"><p>text</p>"#
            ));
            assert!(!shown.contains("dummy"), "{shown}");
            assert!(shown.starts_with("<script>const t = '<input"), "{shown}");
            assert!(shown.ends_with("<p>text</p>"), "{shown}");
        }
    }

    #[test]
    fn an_input_written_inside_an_attribute_or_a_script_loses_its_value() {
        for raw in [
            r#"<iframe srcdoc="<input type=&quot;hidden&quot; value=&quot;dummy&quot;>"></iframe>"#,
            r#"<iframe srcdoc="&lt;input type=&quot;password&quot; value=&quot;dummy&quot;&gt;"></iframe>"#,
            r#"<iframe srcdoc="&lt;input type=hidden value=dummy&gt;"></iframe>"#,
            r#"<script>const t = "<input type=\"hidden\" value=\"dummy\">";</script>"#,
            r#"<script>const t = '<input type="hidden" value="dummy">';</script>"#,
            r#"<!-- <input type="hidden" value="dummy"> -->"#,
        ] {
            let shown = html(raw);
            assert!(!shown.contains("dummy"), "{shown}");
            assert!(shown.contains(HIDDEN), "{shown}");
        }
    }

    #[test]
    fn an_escaped_input_ends_at_its_own_escaped_bracket() {
        for kind in ["hidden", "password"] {
            for value in ["value=dummy", "value=&quot;dummy&quot;"] {
                for attributes in [
                    format!("{value} type={kind}"),
                    format!("type={kind} {value}"),
                    format!("{value} type={kind} disabled"),
                ] {
                    let page = |attributes: &str| {
                        format!(
                            r#"<iframe srcdoc="&lt;input {attributes}&gt;&lt;p title=x&gt;value=shown&lt;/p&gt;"></iframe><p>text</p>"#
                        )
                    };
                    assert_eq!(
                        html(&page(&attributes)),
                        page(&attributes.replace("dummy", HIDDEN))
                    );
                }
            }
        }
    }

    #[test]
    fn an_input_loses_its_value_however_its_tag_is_escaped() {
        for (raw, shown) in [
            (
                r#"<iframe srcdoc="&lt;iframe srcdoc=&quot;&amp;lt;input value=dummy type=hidden&amp;gt;&amp;lt;p&amp;gt;&quot;&gt;"></iframe>"#,
                r#"<iframe srcdoc="&lt;iframe srcdoc=&quot;&amp;lt;input value=[非表示] type=hidden&amp;gt;&amp;lt;p&amp;gt;&quot;&gt;"></iframe>"#,
            ),
            (
                r#"<iframe srcdoc="&#60;input value=&#x22;my dummy&#x22;&#10;type=hidden&#62;text"></iframe>"#,
                r#"<iframe srcdoc="&#60;input value=&#x22;[非表示]&#x22;&#10;type=hidden&#62;text"></iframe>"#,
            ),
            (
                r#"<div data-props="{&quot;html&quot;:&quot;&lt;input value=\&quot;my dummy\&quot; type=\&quot;hidden\&quot;&gt;text&quot;}"></div>"#,
                r#"<div data-props="{&quot;html&quot;:&quot;&lt;input value=\&quot;[非表示]\&quot; type=\&quot;hidden\&quot;&gt;text&quot;}"></div>"#,
            ),
            (
                r#"<script>{"html":"\u003cinput\n value\u003d\"my dummy\"\n type\u003d\"hidden\"\u003etext"}</script>"#,
                r#"<script>{"html":"\u003cinput\n value\u003d\"[非表示]\"\n type\u003d\"hidden\"\u003etext"}</script>"#,
            ),
            (
                r#"<script>const t = "<input\n value=dummy\n type=hidden\n>text";</script>"#,
                r#"<script>const t = "<input\n value=[非表示] type=hidden\n>text";</script>"#,
            ),
            (
                r#"<iframe src="data:text/html,%3Cinput%20value=%22my%20dummy%22%20type=hidden%3Etext"></iframe>"#,
                r#"<iframe src="data:text/html,%3Cinput%20value=%22[非表示]%22%20type=hidden%3Etext"></iframe>"#,
            ),
        ] {
            assert_eq!(html(raw), shown);
        }
    }

    #[test]
    fn an_escape_inside_a_value_neither_ends_the_tag_nor_the_value() {
        for (raw, shown) in [
            (
                r#"<iframe srcdoc="&lt;input value=a&amp;gt;dummy type=hidden&gt;"></iframe>"#,
                r#"<iframe srcdoc="&lt;input value=[非表示] type=hidden&gt;"></iframe>"#,
            ),
            (
                r#"<iframe srcdoc="&lt;input value=&amp;quot;dummy type=hidden&gt;text"></iframe>"#,
                r#"<iframe srcdoc="&lt;input value=&amp;quot;[非表示] type=hidden&gt;text"></iframe>"#,
            ),
            (
                r#"<iframe srcdoc="&lt;input value=C:\new%20dummy type=hidden&gt;text"></iframe>"#,
                r#"<iframe srcdoc="&lt;input value=[非表示] type=hidden&gt;text"></iframe>"#,
            ),
            (
                r#"<input value=C:\new%20dummy type=hidden>text"#,
                r#"<input value=[非表示] type=hidden>text"#,
            ),
            (
                r#"<script>const t = "<input title=\"a > b\" value=&quot;dummy type=hidden>";</script>"#,
                r#"<script>const t = "<input title=\"a > b\" value=&quot;[非表示] type=hidden>";</script>"#,
            ),
            (
                r#"<input value=%22dummy type=hidden>text"#,
                r#"<input value=%22[非表示] type=hidden>text"#,
            ),
        ] {
            assert_eq!(html(raw), shown);
        }
    }

    #[test]
    fn a_type_that_is_not_known_to_be_visible_hides_the_value() {
        for kind in ["${kind}", "hid&#100;en", "'hidden", "hidden/"] {
            let shown = html(&format!("<input value=dummy type={kind}>"));
            assert!(!shown.contains("dummy"), "{shown}");
        }
    }

    #[test]
    fn tags_inside_one_another_without_an_end_are_read_a_bounded_number_of_times() {
        let shown = html(&format!(
            r#"{}type="hidden" value="dummy">"#,
            "<input ".repeat(200_000)
        ));
        assert!(!shown.contains("dummy"));
        assert!(shown.starts_with("<input <input "));
    }

    #[test]
    fn other_elements_keep_their_attributes() {
        for raw in [
            r#"<input type="text" value="hidden">"#,
            r#"<input data-value="x" type="hidden">"#,
            r#"<input type="hidden" value="">"#,
            r#"<button type="hidden" value="x">送信</button>"#,
            r#"<input-field type="hidden" value="x"></input-field>"#,
            r#"<iframe srcdoc="&lt;input value=x type=text&gt;&lt;input type=&quot;email&quot; value=&quot;x&quot;&gt;"></iframe>"#,
            r#"<iframe srcdoc="<input type=&quot;text&quot; value=&quot;a b&quot;>"></iframe>"#,
            r#"<script>const t = "<input type=\"text\" value=\"a b\">";</script>"#,
            "a < b <",
            "",
        ] {
            assert_eq!(html(raw), raw);
        }
    }

    #[test]
    fn a_text_is_cut_between_characters_and_says_so() {
        assert_eq!(clip("日本語", 2), ("日本".into(), true));
        assert_eq!(clip("日本語", 3), ("日本語".into(), false));
        assert_eq!(clip("", 0), (String::new(), false));
    }

    #[test]
    fn a_body_hides_the_values_that_its_names_call_secret_and_keeps_the_rest_as_written() {
        const JSON: &str = "application/json";
        let long = "abcdefghij0123456789";
        let jwt = "eyJhbGciOiJ.eyJzdWIi.c2ln";
        for (mime, raw, shown) in [
            (
                JSON,
                r#"{"z":1.50,"token":"a\"b","a":"日本"}"#,
                r#"{"z":1.50,"token":"[非表示]","a":"日本"}"#,
            ),
            (
                JSON,
                r#"{"Session ID" : 42, "ok": true}"#,
                r#"{"Session ID" : "[非表示]", "ok": true}"#,
            ),
            (
                JSON,
                r#"{"session":{"id":"}","x":[1]},"n":2}"#,
                r#"{"session":"[非表示]","n":2}"#,
            ),
            (
                JSON,
                r#"{"password":null,"has_token":false,"secret":""}"#,
                r#"{"password":null,"has_token":false,"secret":""}"#,
            ),
            (
                JSON,
                r#"{"message":"Invalid token: expired","code":"session"}"#,
                r#"{"message":"Invalid token: expired","code":"session"}"#,
            ),
            (
                JSON,
                r#"{"message":"Missing token:","a":1}"#,
                r#"{"message":"Missing token:","a":1}"#,
            ),
            (
                JSON,
                r#"{"inner":"{\"api_key\":\"k\",\"b\":1}"}"#,
                r#"{"inner":"{\"api_key\":\"[非表示]\",\"b\":1}"}"#,
            ),
            (JSON, r#"{"token":"cut he"#, r#"{"token":"[非表示]"#),
            ("", r#"[{"csrf":"x"}]"#, r#"[{"csrf":"[非表示]"}]"#),
            (
                "application/x-www-form-urlencoded",
                "a=1&access_token=x&b=2",
                "a=1&access_token=[非表示]&b=2",
            ),
            (
                "text/plain",
                "Cookie: a=1; b=2\nHost: x",
                "Cookie: [非表示]\nHost: x",
            ),
            (
                "text/html",
                r#"<meta name="csrf-token" content="x"><input type=hidden name=a value=y>"#,
                r#"<meta name="csrf-token" content="[非表示]"><input type=hidden name=a value=[非表示]>"#,
            ),
            (
                "text/html",
                "<p>Your session = over</p>",
                "<p>Your session = over</p>",
            ),
            (
                "text/javascript",
                "const token = read(); let secret = 'x';",
                "const token = read(); let secret = '[非表示]';",
            ),
        ] {
            assert_eq!(body(raw, mime), shown, "{mime}: {raw}");
        }
        let shown = body(
            &format!(r#"{{"access":"{jwt}","h":"Bearer {long}","p":"bearer of news"}}"#),
            JSON,
        );
        assert_eq!(
            shown,
            r#"{"access":"[非表示]","h":"Bearer [非表示]","p":"bearer of news"}"#
        );
    }

    #[test]
    fn a_body_of_any_shape_is_read_to_its_end() {
        let parts = [
            "\"", "'", "\\", "{", "}", "[", "]", ":", "=", "token", " ", "日", "eyJ", ".",
            "bearer ", "content",
        ];
        for first in parts {
            for second in parts {
                for third in parts {
                    for fourth in parts {
                        for mime in ["application/json", "text/html", "text/plain"] {
                            body(
                                &[first, second, third, fourth, "token", second].concat(),
                                mime,
                            );
                        }
                    }
                }
            }
        }
    }
}
