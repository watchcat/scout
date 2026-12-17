//! For tests: did somebody's words become markup?
//!
//! A page is rendered twice, once with harmless words and once with
//! hostile ones, and the two are compared tag by tag. Words that were
//! escaped change what is between the tags and nothing else. Words that
//! got out change a tag, add one, or add an attribute to one, and each of
//! those is caught here without a list of the attacks to look for.

/// Every `<…>` in a page, as written.
fn tags(html: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let mut rest = html;
    while let Some(at) = rest.find('<') {
        let end = rest[at..].find('>').map_or(rest.len(), |e| at + e + 1);
        out.push(&rest[at..end]);
        rest = &rest[end..];
    }
    out
}

/// A tag's name and its attributes, if it is written the one way this
/// crate writes them: `<name a="v" b="v">`. Anything looser is `None`,
/// and a tag that does not parse is never excused.
fn parts(tag: &str) -> Option<(&str, Vec<(&str, &str)>)> {
    let inner = tag.strip_prefix('<')?.strip_suffix('>')?;
    let name_end = inner.find(' ').unwrap_or(inner.len());
    let (name, mut rest) = inner.split_at(name_end);
    let closing = name.strip_prefix('/').unwrap_or(name);
    if closing.is_empty() || !closing.chars().all(|c| c.is_ascii_alphanumeric()) {
        return None;
    }
    let mut attrs = Vec::new();
    while !rest.is_empty() {
        rest = rest.strip_prefix(' ')?;
        let (key, after) = rest.split_once("=\"")?;
        if key.is_empty() || !key.chars().all(|c| c.is_ascii_alphanumeric() || c == '-') {
            return None;
        }
        let (value, after) = after.split_once('"')?;
        attrs.push((key, value));
        rest = after;
    }
    Some((name, attrs))
}

/// Attributes a browser follows or loads.
const ADDRESSES: &[&str] = &["href", "src", "action", "formaction", "poster", "data", "xlink:href", "srcset"];

/// An address this crate would write: on the web, or on this site. A
/// list of what is allowed rather than of what runs, because the ways to
/// spell `javascript:` so that a browser still reads it have no end.
fn goes_somewhere_plain(value: &str) -> bool {
    ["https://", "http://", "/"].iter().any(|s| value.starts_with(s)) && !value.starts_with("//")
}

/// The tags in `hostile` that `harmless` gives no excuse for. Empty when
/// the hostile words stayed words.
///
/// A tag is excused when the harmless page has it letter for letter, or
/// has one of the same name with the same attributes in the same order —
/// a link with another address, a label with another title — provided no
/// attribute handles an event and every address is a plain one.
pub(crate) fn foreign_tags(hostile: &str, harmless: &str) -> Vec<String> {
    let known: std::collections::HashSet<&str> = tags(harmless).into_iter().collect();
    let shapes: std::collections::HashSet<(&str, Vec<&str>)> = known
        .iter()
        .filter_map(|t| parts(t))
        .map(|(name, attrs)| (name, attrs.into_iter().map(|(k, _)| k).collect()))
        .collect();
    tags(hostile)
        .into_iter()
        .filter(|t| !known.contains(t))
        .filter(|t| match parts(t) {
            None => true,
            Some((name, attrs)) => {
                let keys: Vec<&str> = attrs.iter().map(|(k, _)| *k).collect();
                !shapes.contains(&(name, keys))
                    || attrs.iter().any(|(k, v)| {
                        let k = k.to_ascii_lowercase();
                        k.starts_with("on") || (ADDRESSES.contains(&k.as_str()) && !goes_somewhere_plain(v))
                    })
            }
        })
        .map(str::to_string)
        .collect()
}

/// Words that try, each in its own way, to stop being words. Used for a
/// title and for a turn alike.
pub(crate) const HOSTILE: &[&str] = &[
    "<script>alert(1)</script>",
    "<img src=x onerror=alert(1)>",
    "</div></li></ol></article><script>alert(1)</script>",
    "</title><script>alert(1)</script>",
    "</h1><h1 onclick=\"alert(1)\">",
    "\"><svg onload=alert(1)>",
    "\" onfocus=\"alert(1)\" autofocus=\"",
    "' onmouseover='alert(1)",
    "x\" style=\"position:fixed;inset:0\" onclick=\"alert(1)",
    "<a href=\"javascript:alert(1)\">press</a>",
    "javascript:alert(1)",
    "https://x.example/\"onmouseover=\"alert(1)",
    "https://x.example/\"><script>alert(1)</script>",
    "https://x.example/'onmouseover='alert(1)",
    "https://x.example/ onmouseover=alert(1)",
    "https://x.example/\tonmouseover=alert(1)",
    "https://x.example/</a><script>alert(1)</script>",
    "http://\"><img src=x onerror=alert(1)>",
    "&lt;script&gt;alert(1)&lt;/script&gt;",
    "&#60;script&#62;alert(1)&#60;/script&#62;",
    "<!-- <script>alert(1)</script>",
    "--><script>alert(1)</script>",
    "<scr<script>ipt>alert(1)</scr</script>ipt>",
    "<style>body{display:none}</style>",
    "<meta http-equiv=\"refresh\" content=\"0;url=https://x.example\">",
    "<base href=\"https://x.example/\">",
    "<iframe src=\"https://x.example\"></iframe>",
    "<form action=\"https://x.example\"><input name=\"password\">",
    "\u{0}<script>alert(1)</script>",
    "__BODY__ __HEAD__ __TITLE__ <script>alert(1)</script>",
    "{title} {csrf} {token} <script>alert(1)</script>",
];

#[cfg(test)]
mod tests {
    use super::*;

    const PAGE: &str = r#"<p class="a">x <a href="https://ok.example" rel="r">l</a></p>"#;

    #[test]
    fn escaped_words_and_another_address_are_not_foreign() {
        assert!(foreign_tags(r#"<p class="a">&lt;b&gt; <a href="https://other.example/?q=1" rel="r">l</a></p>"#, PAGE).is_empty());
    }

    #[test]
    fn each_way_out_of_the_text_is_foreign() {
        for (bad, why) in [
            (r#"<p class="a"><b>x</b></p>"#, "a new tag"),
            (r#"<p class="a" onclick="x">x</p>"#, "a new attribute"),
            (r#"<p class="a"><a href="javascript:alert(1)" rel="r">l</a></p>"#, "an address that runs"),
            (r#"<p class="a"><a href=" JaVa&#x09;Script:alert(1)" rel="r">l</a></p>"#, "the same, disguised"),
            (r#"<p class="a"><a href="https://ok.example" rel="r" >l</a></p>"#, "a tag written loosely"),
            (r#"<p class="a"><a href=https://ok.example rel="r">l</a></p>"#, "an unquoted value"),
            (r#"<p class="a">x <script"#, "a tag left open"),
        ] {
            assert!(!foreign_tags(bad, PAGE).is_empty(), "not caught: {why}");
        }
    }
}
