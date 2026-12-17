//! Bare addresses into links, on the server.
//!
//! A port of `linkify` in `chat.js`, for the one page that shows a
//! conversation without running a script. The two are held together by
//! `linkify_cases.json`, which both test suites read.

/// What ends a sentence rather than an address: `chat.js`'
/// `TRAILING_PUNCTUATION_RE`.
const TRAILING: &[char] = &['.', ',', ';', ':', '!', '?', ')', ']', '}', '\'', '"'];

/// Where an address stops: `chat.js`' `URL_RE` is `https?://[^\s<>"]+`.
fn ends_address(c: char) -> bool {
    c.is_whitespace() || matches!(c, '<' | '>' | '"')
}

/// Makes each bare `http://` or `https://` address in already-escaped text
/// a link. Must run after escaping, never before: escaping the markup this
/// writes would mangle it.
pub fn linkify(html: &str) -> String {
    let mut out = String::with_capacity(html.len() + 64);
    let mut rest = html;
    while let Some(at) = rest.find("http") {
        let after = &rest[at + 4..];
        let scheme = match after.strip_prefix("s://") {
            Some(_) => "https://".len(),
            None if after.starts_with("://") => "http://".len(),
            // "http" in a word. Nothing can start inside these four
            // letters, so the search carries on after them.
            None => {
                out.push_str(&rest[..at + 4]);
                rest = after;
                continue;
            }
        };
        let tail = &rest[at + scheme..];
        let body = tail.find(ends_address).unwrap_or(tail.len());
        if body == 0 {
            out.push_str(&rest[..at + scheme]);
            rest = tail;
            continue;
        }
        let url = &rest[at..at + scheme + body];
        let href = url.trim_end_matches(TRAILING);
        let trail = &url[href.len()..];
        out.push_str(&rest[..at]);
        out.push_str(&format!(
            "<a href=\"{href}\" rel=\"noopener noreferrer\" target=\"_blank\">{href}</a>{trail}"
        ));
        rest = &rest[at + scheme + body..];
    }
    out.push_str(rest);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(serde::Deserialize)]
    struct Case {
        name: String,
        #[serde(rename = "in")]
        input: String,
        out: String,
    }

    #[test]
    fn linkify_does_what_the_shared_cases_say_as_the_browsers_does() {
        let cases: Vec<Case> = serde_json::from_str(include_str!("linkify_cases.json")).unwrap();
        assert!(cases.len() >= 10);
        for c in cases {
            assert_eq!(linkify(&c.input), c.out, "{}", c.name);
        }
    }

    #[test]
    fn text_in_other_scripts_is_cut_on_character_boundaries() {
        let out = linkify("смотри https://example.com/кофе, это дёшево");
        assert_eq!(
            out,
            "смотри <a href=\"https://example.com/кофе\" rel=\"noopener noreferrer\" target=\"_blank\">https://example.com/кофе</a>, это дёшево"
        );
    }
}
