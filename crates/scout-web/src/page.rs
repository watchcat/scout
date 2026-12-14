//! The page, and the one thing about it that changes.

use scout_core::core::Admission;

const TEMPLATE: &str = include_str!("index.html");
const TOKEN: &str = "<!--STATUS-->";

/// What the landing page knows about whoever is reading it.
///
/// One bit, and deliberately not two: whether an account is a *member* needs
/// the database, and this page is the one path built to avoid touching it.
/// A queued visitor pressing through is absorbed by `/chat`, which redirects
/// a non-member to `/account` and explains where they stand.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Visitor {
    /// A valid session cookie. Offer the chat.
    SignedIn,
    /// No session, but this deployment has somewhere to sign in.
    SignedOut,
    /// No keys, so no sign-in route exists and no link to it may be shown.
    NoAuth,
}

/// The page with its status strip filled in.
///
/// Substitution rather than a template engine: there are two variables on
/// this page, and a dependency to interpolate two strings would be a
/// dependency to keep patched forever.
///
/// `visitor` is a parameter rather than a link written into `index.html`
/// because the page is embedded with `include_str!` and served identically
/// everywhere: a hardcoded `/sign-in` or `/chat` would advertise a door that
/// 404s wherever `AuthConfig::from_env` came back `None`.
pub fn render(admission: &Admission, visitor: Visitor) -> String {
    TEMPLATE.replace(TOKEN, &status_strip(admission, visitor))
}

fn access_link(href: &str, label: &str, secondary: bool, icon: &str) -> String {
    let href = crate::pages::escape(href);
    let class = if secondary { "btn ghost" } else { "btn" };
    format!(r##"<a class="{class}" href="{href}">{label} <svg class="icon" aria-hidden="true"><use href="#{icon}"/></svg></a>"##)
}

fn status_strip(admission: &Admission, visitor: Visitor) -> String {
    if visitor == Visitor::SignedIn {
        // A session is not necessarily a seat. Chat sends a queued account
        // to the account page, so do not claim the visitor has been admitted.
        return format!(r#"<div class="gate"><div class="gate-actions">{}</div></div>"#,
            access_link("/chat", "Open Scout", false, "i-arrow"));
    }

    let has_browser = visitor == Visitor::SignedOut;
    let (actions, state, label, note) = match admission {
        Admission::Open { join_url } => {
            // Use the round's actual link. When getMe failed at startup,
            // the browser still works but there is no Telegram door to show.
            let mut actions = if has_browser {
                access_link("/sign-in", "Get early access", false, "i-arrow")
            } else {
                String::new()
            };
            if let Some(url) = join_url {
                actions.push_str(&access_link(url, "Try on Telegram", has_browser, "i-telegram"));
            }
            let note = if actions.is_empty() {
                "Sign-up is unavailable here right now."
            } else {
                "Scout opens access in rounds."
            };
            (actions, "open", "Invites open", note)
        }
        Admission::Full => {
            // Sign-in is not a new-round notification or an email waitlist.
            let actions = if has_browser {
                access_link("/sign-in", "Sign in", true, "i-arrow")
            } else {
                String::new()
            };
            (actions, "full", "Currently full", "Check back for the next invite round.")
        }
    };
    let actions = if actions.is_empty() { actions } else { format!(r#"<div class="gate-actions">{actions}</div>"#) };
    format!(r#"<div class="gate">
        {actions}
        <p class="caption gate-note"><span class="pill {state}"><span class="dot" aria-hidden="true"></span>{label}</span><span>{note}</span></p>
      </div>"#)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_open_round_offers_a_way_in_and_a_full_one_offers_none() {
        let open = render(
            &Admission::Open { join_url: Some("https://t.me/scoutbot?start=autumn".to_string()) },
            Visitor::NoAuth,
        );
        assert!(open.contains("https://t.me/scoutbot?start=autumn"));
        assert!(open.contains("Invites open"));
        assert!(!open.contains("<!--STATUS-->"), "the token survived into the page");

        let full = render(&Admission::Full, Visitor::NoAuth);
        assert!(full.contains("Currently full"));
        assert!(!full.contains("t.me"), "a full round must not hand out a join link");
    }

    #[test]
    fn a_round_with_no_known_join_link_still_says_it_is_open() {
        // return_url is None when getMe failed at start-up. Saying "open"
        // with no button is honest; inventing a link is not.
        let page = render(&Admission::Open { join_url: None }, Visitor::NoAuth);
        assert!(page.contains("Invites open"));
        assert!(!page.contains("t.me"));
        assert!(
            !page.contains("Message the bot"),
            "an instruction nobody can follow is worse than no instruction"
        );
    }

    #[test]
    fn the_page_offers_sign_in_only_where_there_is_a_sign_in() {
        // Nothing linked to `/sign-in` before this, so a visitor could only
        // reach it by knowing the path. The link cannot live in index.html:
        // that file is embedded and served identically everywhere, and on a
        // deployment with no keys the route does not exist — so the link
        // would be an invitation to a 404.
        let configured = render(&Admission::Full, Visitor::SignedOut);
        assert!(configured.contains(r#"href="/sign-in""#), "no way in from the front page");

        let bare = render(&Admission::Full, Visitor::NoAuth);
        assert!(!bare.contains("/sign-in"), "advertised a door that is not there");

        // The strip itself is otherwise untouched, so the two differ by the
        // link and nothing else.
        assert!(bare.contains("Currently full") && configured.contains("Currently full"));
    }

    #[test]
    fn the_template_still_has_somewhere_to_put_the_status() {
        // `replace` on a token that is not there does nothing and says
        // nothing. Both the hero and closing section need a way in.
        assert_eq!(TEMPLATE.matches(TOKEN).count(), 2);
        let page = render(&Admission::Open { join_url: None }, Visitor::SignedOut);
        assert_eq!(page.matches(r#"href="/sign-in""#).count(), 2);
    }

    #[test]
    fn every_class_the_strip_emits_is_one_the_page_can_style() {
        // The strip's markup lives in Rust and the CSS that styles it lives
        // in index.html, with nothing joining them. Renaming a class in the
        // stylesheet would leave the strip unstyled and every other test
        // passing, because they all assert on text and links.
        for class in ["gate", "gate-actions", "gate-note", "pill", "open", "full", "dot", "btn", "ghost", "caption"] {
            assert!(
                TEMPLATE.contains(&format!(".{class}")),
                "the strip emits class `{class}` and the page has no rule for it"
            );
        }
    }

    #[test]
    fn the_page_carries_the_mark_and_asks_for_the_icon_that_is_served() {
        // The header's glyph is a copy of icon.svg with the tile dropped and
        // the colour inherited, so the two can drift. These assert the parts
        // that must not: that the page still draws a mark at all, and that
        // the icon path it asks the browser for is the path lib.rs routes.
        let page = render(&Admission::Full, Visitor::NoAuth);
        assert!(page.contains(r#"href="/icon.svg""#), "the page asks for no icon");
        assert!(page.contains(r#"class="logo""#), "the header lost its mark");
        // The two lenses and the bridge between them. If a redraw changes
        // the geometry this fails, which is the point: someone should look.
        assert_eq!(page.matches("<circle").count(), 4, "the mark is not the mark");
    }

    #[test]
    fn the_landing_page_offers_four_themes_and_the_system_and_persists_the_choice() {
        let page = render(&Admission::Full, Visitor::NoAuth);
        assert!(page.contains(r#"<script src="/theme.js"></script>"#));
        assert!(page.contains(r#"<label class="theme-control" for="theme-select">"#));
        // System first: it is the default, and the list should open on it.
        let system = page.find(r#"<option value="system">System</option>"#).expect("no System option");
        for option in [
            r#"<option value="solarized-dark">Solarized dark</option>"#,
            r#"<option value="solarized-light">Solarized light</option>"#,
            r#"<option value="light">Light</option>"#,
            r#"<option value="black">Black</option>"#,
        ] {
            let at = page.find(option).unwrap_or_else(|| panic!("the theme picker is missing {option}"));
            assert!(system < at, "System is not first");
        }
        // What the script does with them is `theme.test.mjs`'s to say; it
        // runs the script the way the page does.
    }

    #[test]
    fn the_trip_feature_has_a_responsive_screenshot_and_useful_fallback_text() {
        let page = render(&Admission::Full, Visitor::NoAuth);
        assert!(page.contains(r#"src="/assets/trips-desktop.webp""#));
        assert!(page.contains(r#"srcset="/assets/trips-mobile.webp""#));
        assert!(page.contains(r#"width="1360" height="960""#));
        assert!(page.contains(r#"width="390" height="844""#));
        // The alt text says what the shot actually shows, and the shot is
        // re-rendered from the client whenever the client changes — so
        // this pins the shape of the sentence rather than its nouns: a
        // reader who cannot see the image is owed the day rows and the
        // two states, which are what the picture is of.
        assert!(page.contains("alt=\"Scout trip planner"), "the shot lost its description");
        assert!(page.contains("a row for each day"), "the alt text does not say what the shot shows");
        assert!(page.contains("still to book"), "the alt text does not say the two states apart");
        // The Mini App is the same page and the landing says so: a reader
        // on a phone should learn the trips are a button away in the chat.
        assert!(page.contains("opens as a Mini App"), "the landing lost the Mini App");
        assert!(page.contains("<strong>Trips</strong> button"), "the landing does not name the button");
    }

    #[test]
    fn the_page_tells_a_crawler_what_it_is() {
        // The head had a title and nothing else, so Google wrote its own
        // snippet from whatever prose it picked and a link pasted into a
        // chat unfurled to nothing. The description is bounded the way a
        // search result is: too short and the engine ignores it, too long
        // and it is cut mid-sentence.
        let attr = |tag_start: &str| -> String {
            let i = TEMPLATE.find(tag_start).unwrap_or_else(|| panic!("no `{tag_start}`"));
            let tag = &TEMPLATE[i..];
            let tag = &tag[..tag.find('>').expect("the tag closes")];
            let c = tag.find("content=\"").expect("no content attribute") + 9;
            tag[c..c + tag[c..].find('"').expect("content closes")].to_string()
        };
        let description = attr(r#"<meta name="description""#);
        assert!(
            (50..=160).contains(&description.chars().count()),
            "description is {} characters: {description}",
            description.chars().count()
        );

        // The title in the tab and the title on a shared link are the same
        // thing said in two places, and nothing but this test keeps them
        // from drifting apart.
        let t = TEMPLATE.find("<title>").expect("no title") + 7;
        let title = &TEMPLATE[t..t + TEMPLATE[t..].find("</title>").expect("title closes")];
        assert_eq!(attr(r#"<meta property="og:title""#), title);
        assert!(TEMPLATE.contains(r#"<meta property="og:description""#));
        assert!(TEMPLATE.contains(r#"<meta property="og:type" content="website""#));
        assert!(TEMPLATE.contains(r#"<meta name="twitter:card""#));
    }

    #[test]
    fn the_page_never_says_how_many_seats_are_left() {
        // The design says state, not numbers. This is the test that keeps
        // someone from "helpfully" adding a count later.
        for a in [Admission::Full, Admission::Open { join_url: None }] {
            let page = render(&a, Visitor::NoAuth);
            assert!(!page.contains("seats"), "{a:?} leaked capacity");
            assert!(!page.contains("remaining"), "{a:?} leaked capacity");
        }
    }

    #[test]
    fn someone_signed_in_is_offered_the_chat_rather_than_a_door_they_have_used() {
        let page = render(&Admission::Open { join_url: None }, Visitor::SignedIn);
        assert!(page.contains(r#"href="/chat""#), "no way through to the chat: {page}");
        assert!(
            !page.contains(r#"href="/sign-in""#),
            "offered a sign-in to somebody already signed in"
        );
    }

    #[test]
    fn an_open_round_offers_the_browser_as_well_as_telegram() {
        // The browser door has worked since W2 — `identity::sign_in` claims
        // a seat and the emailed link calls it — and the page has never
        // said so, sending every new visitor to Telegram instead.
        let page = render(
            &Admission::Open { join_url: Some("https://t.me/scoutbot?start=autumn".to_string()) },
            Visitor::SignedOut,
        );
        assert!(page.contains(r#"href="/sign-in""#), "no browser door: {page}");
        assert!(page.contains("https://t.me/scoutbot?start=autumn"), "the Telegram door went");
    }

    #[test]
    fn a_round_with_no_join_link_still_offers_the_browser() {
        // `join_url` is None when getMe failed at start-up, and that state
        // lasts until someone restarts the process. The browser door needs
        // no bot name, so there is no reason to offer nothing for hours.
        let page = render(&Admission::Open { join_url: None }, Visitor::SignedOut);
        assert!(page.contains(r#"href="/sign-in""#));
        assert!(!page.contains("t.me"), "invented a link it does not have");
    }

    #[test]
    fn a_deployment_with_no_keys_offers_no_door_it_cannot_open() {
        // The route does not exist there, so a link to it would be a 404.
        let page = render(&Admission::Full, Visitor::NoAuth);
        assert!(!page.contains(r#"href="/sign-in""#));
        assert!(!page.contains(r#"href="/chat""#));
    }

    #[test]
    fn motion_can_be_turned_off_and_cannot_hide_the_page() {
        let rules = css();
        let reduced = rules
            .find("prefers-reduced-motion")
            .expect("motion must be refusable");
        for property in ["scroll-behavior:auto", "transition:none", "transform:none"] {
            assert!(rules[reduced..].contains(property), "reduced motion must apply {property}");
        }
        assert!(!rules.contains("animation-fill-mode"), "an entrance should not hide content");
    }

    #[test]
    fn the_page_answers_a_press_and_shows_a_keyboard_where_it_is() {
        // The page had no `:active` and no focus styling at all, on a page
        // whose whole job is one button — and that button is a link with
        // `text-decoration:none` inside a `border:0` element, so a keyboard
        // visitor had nothing but the browser default to go on.
        let css = include_str!("index.html");
        let css = &css[css.find("<style>").expect("styles")..css.find("</style>").expect("styles")];
        assert!(css.contains(":active"), "nothing on this page answers a press");
        assert!(css.contains(":focus-visible"), "a keyboard visitor cannot see where they are");
        // Ungated, hover fires on tap on a touch device and then sticks:
        // the Telegram button stayed lit after being pressed.
        assert!(css.contains("hover:hover"), "hover is not gated to devices that have one");
    }

    use crate::tests::contrast;

    fn css() -> &'static str {
        TEMPLATE.split_once("<style>").unwrap().1.split_once("</style>").unwrap().0
    }

    /// The effective `#rrggbb` color tokens, including the root fallbacks.
    fn palette(theme: &str) -> std::collections::HashMap<String, String> {
        let mut tokens = crate::tests::theme_tokens(TEMPLATE, "solarized-dark");
        tokens.extend(crate::tests::theme_tokens(TEMPLATE, theme));
        tokens
            .into_iter()
            .filter(|(_, value)| value.len() == 7 && value.starts_with('#'))
            .collect()
    }

    #[test]
    fn no_token_is_used_without_being_defined() {
        // Nearly shipped: a string replace that added `--link` silently
        // matched nothing, so the stylesheet referenced `var(--link)` that
        // did not exist. Every link and the primary call to action would
        // have rendered with no colour, and no test would have said a word.
        let css = css();
        for theme in crate::tests::THEMES {
            let defined = palette(theme);
            for (i, _) in css.match_indices("var(--") {
                let rest = &css[i + 6..];
                let name = &rest[..rest.find(')').expect("a var() must close")];
                // Sizes and curves are not colours; only colours land in `palette`.
                if name.starts_with("t-") || name.starts_with("s-") || name.starts_with("ease") {
                    continue;
                }
                assert!(
                    defined.contains_key(name),
                    "{theme} uses var(--{name}) but does not define it"
                );
            }
        }
    }

    #[test]
    fn the_text_on_this_page_can_be_read() {
        // Every displayed theme is checked independently; a palette that is
        // readable only while dark must not silently ship with the light modes.
        for theme in crate::tests::THEMES {
            let p = palette(theme);
            for (fg, bg) in [
                ("ink", "paper"), ("ink", "surface"), ("ink", "panel"),
                ("muted", "paper"), ("muted", "surface"), ("muted", "panel"),
                ("rust", "paper"), ("rust", "surface"), ("rust", "panel"),
                ("good", "paper"), ("good", "surface"), ("warm", "paper"),
                ("on-accent", "accent"), ("on-accent", "accent-hover"),
                ("closing-ink", "closing"), ("closing-muted", "closing"),
                ("closing-on", "closing-accent"), ("closing-on", "closing-hover"),
            ] {
                let got = contrast(&p[fg], &p[bg]);
                assert!(
                    got >= 4.5,
                    "{theme}: --{fg} on --{bg} is {got:.2}:1, needs 4.5:1"
                );
            }
        }
    }

    #[test]
    fn every_size_on_the_page_comes_from_the_scale() {
        // Twelve font sizes and nineteen spacing values did not arrive at
        // once. They arrived one reasonable half-pixel at a time — 14px
        // beside 14.5px, which nobody can see and everybody can feel. The
        // tokens are the fix; this is what stops it happening again.
        //
        // Narrow on purpose: `border-radius`, `border-width`, `gap` and the
        // logo's own `96px` are not spacing, and a test that claimed they
        // were would be wrong in a way someone would eventually silence.
        let css = include_str!("index.html");
        let css = &css[css.find("<style>").expect("styles")..css.find("</style>").expect("styles")];

        // Split on `}` as well as `;`. A block whose last declaration has
        // no trailing semicolon would otherwise be glued to the next
        // selector — `margin-bottom:var(--s-4)}\n.mark .logo{width:66px` —
        // and reported as a spacing violation for a width. The first
        // version of this test did that, and the fix applied to it was to
        // add trailing semicolons to two rules: a convention nobody knows
        // about, enforced by a message that names the wrong line.
        for decl in css.split([';', '}']) {
            let decl = decl.trim();
            if let Some(value) = decl.strip_prefix("font-size:") {
                assert!(
                    !value.contains("px"),
                    "font-size outside the scale: {decl}\n\
                     every size is a var(--t-…); `em` is fine, a bare px is not"
                );
            }
            // `padding` and `margin` and every longhand of them:
            // `padding-right` and `margin-top` are both in use today, and
            // matching only the shorthand would let them keep drifting.
            let Some((property, value)) = decl.split_once(':') else { continue };
            if property.starts_with("padding") || property.starts_with("margin") {
                for token in value.split_whitespace() {
                    assert!(
                        !token.ends_with("px") || token == "1px",
                        "spacing outside the scale: {decl}\n\
                         every value is a var(--s-…), 0, or a 1px hairline"
                    );
                }
            }
        }
    }
}
