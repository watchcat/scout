//! What `/share` answers with. The link itself is made in core; this is
//! the address it has on the site and the sentence around it.

use scout_core::shared_threads::Shared;
use url::Url;

/// The site's own address, from where the Mini App starts: scheme, host
/// and port, nothing after.
fn site(launch: &Url) -> String {
    launch.origin().ascii_serialization()
}

/// Where a shared conversation is read.
pub fn shared_url(launch: &Url, token: &str) -> String {
    format!("{}/s/{token}", site(launch))
}

/// What the person is told. The warning comes with the link, in the same
/// message, because on this channel there is no question before it.
pub fn reply(outcome: &Shared, launch: &Url) -> String {
    let account = format!("{}/account", site(launch));
    match outcome {
        // Which conversation, by name and size: "the current one" is the
        // one last used anywhere, the browser included, and may not be
        // the one above this message.
        Shared::Made(made) => format!(
            "I made a public link to {} ({}). Anyone with it can read everything said there so far, \
             including what you wrote:\n{}\n\nWhat is said later is not added. \
             Not the conversation you meant? Turn the link off at {account}",
            match made.title.as_deref() {
                Some(title) => format!("\u{201c}{title}\u{201d}"),
                None => "a conversation with no name yet".to_string(),
            },
            if made.turns == 1 { "1 message".to_string() } else { format!("{} messages", made.turns) },
            shared_url(launch, &made.token)
        ),
        Shared::Empty | Shared::NotFound => "There is nothing to share yet.".to_string(),
        Shared::Full => format!("You have 50 shared links. Turn one off at {account} first."),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use scout_core::shared_threads::Shared;

    fn launch() -> url::Url {
        crate::mini_app::launch_url("https://goodscout.fyi").unwrap()
    }

    fn made(token: &str) -> Shared {
        Shared::Made(scout_api::SharedThread {
            token: token.to_string(),
            title: None,
            created_at: "2026-12-17T10:00:00Z".to_string(),
            turns: 2,
        })
    }

    #[test]
    fn the_address_is_the_one_the_site_gives_for_the_same_token() {
        // `routes/chat.rs` builds `{base}/s/{token}` from `SCOUT_BASE_URL`;
        // the bot has only the Mini App's launch address, made from the
        // same variable.
        assert_eq!(shared_url(&launch(), "AAAAAAAAAAAAAAAAAAAAAA"), "https://goodscout.fyi/s/AAAAAAAAAAAAAAAAAAAAAA");
        let with_port = crate::mini_app::launch_url("https://scout.example:8443/").unwrap();
        assert_eq!(shared_url(&with_port, "t"), "https://scout.example:8443/s/t");
    }

    #[test]
    fn a_link_comes_with_who_can_read_it_and_where_to_turn_it_off() {
        let text = reply(&made("AAAAAAAAAAAAAAAAAAAAAA"), &launch());
        assert!(text.contains("https://goodscout.fyi/s/AAAAAAAAAAAAAAAAAAAAAA"));
        assert!(text.contains("Anyone with it can read everything said there so far, including what you wrote"));
        assert!(text.contains("a conversation with no name yet (2 messages)"), "it does not say what was shared: {text}");
        let Shared::Made(mut named) = made("AAAAAAAAAAAAAAAAAAAAAA") else { unreachable!() };
        named.title = Some("Lisbon in May".to_string());
        named.turns = 1;
        let text = reply(&Shared::Made(named), &launch());
        assert!(text.contains("\u{201c}Lisbon in May\u{201d} (1 message)"), "{text}");
        assert!(text.contains("https://goodscout.fyi/account"));
    }

    #[test]
    fn nothing_to_share_and_too_many_are_said_plainly_and_carry_no_link() {
        for outcome in [Shared::Empty, Shared::NotFound] {
            assert_eq!(reply(&outcome, &launch()), "There is nothing to share yet.");
        }
        let full = reply(&Shared::Full, &launch());
        assert!(full.contains("50 shared links") && full.contains("https://goodscout.fyi/account"));
        assert!(!full.contains("/s/"));
    }
}
