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

const TAG_OPENINGS: &[&str] = &["<", "&lt;"];
const QUOTES: &[&str] = &["\"", "'", "&quot;", "\\\"", "\\'"];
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
                clip(
                    &if is_address { url(&value) } else { value },
                    MAX_TEXT_CHARS,
                )
                .0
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
    let Some(start) = address.find("//").map(|at| at + 2) else {
        return address.to_owned();
    };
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

struct Attribute<'a> {
    name: &'a str,
    value: Range<usize>,
}

fn attributes(html: &str, mut at: usize) -> (Vec<Attribute<'_>>, usize) {
    let bytes = html.as_bytes();
    let run = |from: usize, stop: &dyn Fn(u8) -> bool| {
        bytes[from..]
            .iter()
            .position(|&byte| stop(byte))
            .map_or(bytes.len(), |length| from + length)
    };
    let mut found = Vec::new();
    loop {
        at = run(at, &|byte| !(byte.is_ascii_whitespace() || byte == b'/'));
        if bytes.get(at).is_none_or(|&byte| byte == b'>') {
            return (found, at);
        }
        let name_end = run(at + 1, &|byte| {
            byte.is_ascii_whitespace() || matches!(byte, b'=' | b'>' | b'/')
        });
        let name = &html[at..name_end];
        let equals = run(name_end, &|byte| !byte.is_ascii_whitespace());
        if bytes.get(equals) != Some(&b'=') {
            found.push(Attribute {
                name,
                value: name_end..name_end,
            });
            at = name_end;
            continue;
        }
        let start = run(equals + 1, &|byte| !byte.is_ascii_whitespace());
        let quote = QUOTES
            .iter()
            .find(|quote| html[start..].starts_with(**quote));
        let (value, next) = match quote {
            Some(quote) => {
                let start = start + quote.len();
                match html[start..].find(quote) {
                    Some(length) => (start..start + length, start + length + quote.len()),
                    None => (start..html.len(), html.len()),
                }
            }
            None => {
                let end = run(start, &|byte| byte.is_ascii_whitespace() || byte == b'>');
                (start..end, end)
            }
        };
        found.push(Attribute { name, value });
        at = next;
    }
}

fn secret_values(html: &str) -> Vec<Range<usize>> {
    const NAME: &str = "input";
    let html = html.to_ascii_lowercase();
    let mut secret = Vec::new();
    let mut unread = html.len().saturating_mul(MAX_READS_PER_BYTE);
    for (name_start, _) in html.match_indices(NAME) {
        let name_end = name_start + NAME.len();
        let is_input = TAG_OPENINGS
            .iter()
            .any(|opening| html[..name_start].ends_with(opening))
            && html[name_end..]
                .bytes()
                .next()
                .is_none_or(|byte| byte.is_ascii_whitespace() || matches!(byte, b'/' | b'>'));
        if !is_input {
            continue;
        }
        let (attributes, end) = attributes(&html, name_end);
        if attributes.iter().any(|attribute| {
            attribute.name == "type"
                && matches!(&html[attribute.value.clone()], "password" | "hidden")
        }) {
            secret.extend(
                attributes
                    .into_iter()
                    .filter(|attribute| attribute.name == "value" && !attribute.value.is_empty())
                    .map(|attribute| attribute.value),
            );
        }
        unread = unread.saturating_sub(end - name_end);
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
}
