//! The small pages the signed-in half renders.
//!
//! Strings and `replace`, like `page.rs`, and for the same reason: a
//! template engine to interpolate three values is a dependency to keep
//! patched forever. The cost is that escaping is a thing this file has to
//! remember rather than a thing the engine does, so anything that came in
//! over HTTP goes through `escape` on its way out — see `confirm`.

const SHELL: &str = r#"<!DOCTYPE html>
<html lang="en">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1">
<title>__TITLE__ — Scout</title>
<link rel="icon" href="/icon.svg" type="image/svg+xml">
<script src="/theme.js"></script>
__HEAD__
<style>
  /* The four themes, in the chat page's colours: `theme.js` picks one
     before the first paint - the reader's choice on the landing page or
     in the chat, or the device's light or dark. Solarized dark is the
     bare rule and the others override every colour it declares. */
  :root{color-scheme:dark;
    --base03:#002b36; --base02:#073642; --base01:#586e75; --base0:#839496;
    --base1:#93a1a1; --base2:#eee8d5; --blue:#268bd2; --blue-hover:#3196d8;
    --cyan:#2aa198; --line:#0d4a5a}
  :root[data-theme="solarized-light"]{color-scheme:light;
    --base03:#fdf6e3; --base02:#eee8d5; --base01:#586e75; --base0:#526773;
    --base1:#526773; --base2:#073642; --blue:#006da8; --blue-hover:#005985;
    --cyan:#08716b; --line:#d9d0b9}
  :root[data-theme="light"]{color-scheme:light;
    --base03:#ffffff; --base02:#f2f4f7; --base01:#667085; --base0:#475467;
    --base1:#344054; --base2:#101828; --blue:#175cd3; --blue-hover:#1849a9;
    --cyan:#087681; --line:#e4e7ec}
  :root[data-theme="black"]{color-scheme:dark;
    --base03:#000000; --base02:#111315; --base01:#a4aab2; --base0:#c1c7d0;
    --base1:#e6e8eb; --base2:#f4f5f6; --blue:#63b3ff; --blue-hover:#8cc9ff;
    --cyan:#55d6c2; --line:#2a2f35}
  *{box-sizing:border-box}
  body{margin:0; background:var(--base03); color:var(--base0);
    font:16px/1.65 -apple-system,BlinkMacSystemFont,"Segoe UI",Inter,system-ui,sans-serif;
    -webkit-font-smoothing:antialiased}
  .wrap{max-width:520px; margin:0 auto; padding:70px 24px}
  a{color:var(--blue); text-decoration:none}
  a:hover{text-decoration:underline}
  .mark{display:flex; align-items:center; gap:12px; margin-bottom:30px; color:var(--cyan)}
  .mark .logo{width:44px; height:44px; flex:none}
  .mark .word{font-size:22px; font-weight:700; color:var(--base2)}
  h1{font-size:26px; line-height:1.2; margin:0 0 14px; color:var(--base2);
    font-weight:700; letter-spacing:-.02em}
  p{margin:0 0 18px}
  .card{background:var(--base02); border:1px solid var(--line); border-radius:6px;
    padding:24px}
  label{display:block; font-size:12px; letter-spacing:.1em; text-transform:uppercase;
    color:var(--base01); margin:0 0 8px; font-weight:600}
  input[type=email],input[type=text]{width:100%; padding:11px 12px; border-radius:5px;
    border:1px solid var(--base01); background:var(--base03); color:var(--base2);
    font:inherit; margin:0 0 18px}
  .btn{background:var(--blue); color:var(--base03); font:inherit; font-weight:650;
    padding:11px 22px; border-radius:5px; border:0; cursor:pointer}
  .btn:hover{background:var(--blue-hover)}
  .btn.ghost{background:transparent; color:var(--base1); border:1px solid var(--base01)}
  .btn.ghost:hover{background:transparent; color:var(--base2)}
  .muted{font-size:14px; color:var(--base01); margin:18px 0 0}
  .shared-row{display:flex; align-items:flex-start; gap:12px; margin:0 0 18px}
  .shared-row:last-child{margin-bottom:0}
  .shared-row .what{flex:1; min-width:0; overflow-wrap:anywhere}
  /* Two presses and no script: the cross opens, and what it opens is
     the button that turns the link off. A link turned off cannot be
     turned back on, and a cross alone is easy to hit by accident. */
  .shared-row .off{flex:none; display:flex; flex-direction:row-reverse; align-items:center; gap:8px}
  .shared-row .off summary{list-style:none; display:grid; place-items:center; width:32px; height:32px;
    border:1px solid transparent; border-radius:6px; color:var(--base01); cursor:pointer}
  .shared-row .off summary::-webkit-details-marker{display:none}
  .shared-row .off summary:hover,.shared-row .off[open] summary{color:var(--base2); border-color:var(--base01)}
  .shared-row .off summary:focus-visible,.shared-row .off button:focus-visible{outline:2px solid var(--blue); outline-offset:1px}
  .shared-row .off button{font:inherit; font-size:13px; font-weight:650; padding:5px 12px; border-radius:6px;
    border:1px solid var(--base01); background:transparent; color:var(--base2); cursor:pointer; white-space:nowrap}
  .shared-row .off button:hover{border-color:var(--base2)}
</style>
</head>
<body>
<div class="wrap">
  <a class="mark" href="/">
    <svg class="logo" viewBox="0 0 72 72" aria-hidden="true">
      <g fill="none" stroke="currentColor">
        <circle cx="23.5" cy="36" r="11.5" stroke-width="3.2"/>
        <circle cx="48.5" cy="36" r="11.5" stroke-width="3.2"/>
        <circle cx="23.5" cy="36" r="4" stroke-width="2.6"/>
        <circle cx="48.5" cy="36" r="4" stroke-width="2.6"/>
      </g>
      <rect x="34" y="33.4" width="4" height="5.2" fill="currentColor"/>
    </svg>
    <span class="word">Scout</span>
  </a>
__BODY__
</div>
</body>
</html>
"#;

/// Wraps a page's markup in the site's shell.
///
/// `title` is substituted unescaped: a literal from this module, or a
/// value the caller has already put through `escape`.
fn shell(title: &str, body: &str) -> String {
    shell_with(title, "", body)
}

/// The same, with markup of the caller's own in `<head>`.
///
/// One pass, in the order the slots appear, and nothing substituted is
/// read again: a shared conversation's title is somebody's words, and one
/// renamed to `__BODY__` must stay a title rather than become the page.
fn shell_with(title: &str, head: &str, body: &str) -> String {
    let (before_title, rest) = SHELL.split_once("__TITLE__").expect("the shell has a title");
    let (before_head, rest) = rest.split_once("__HEAD__").expect("the shell has a head slot after its title");
    let (before_body, after) = rest.split_once("__BODY__").expect("the shell has a body after its head");
    [before_title, title, before_head, head, before_body, body, after].concat()
}

/// The five characters that can turn text into markup.
///
/// Only ever applied to values that arrived over HTTP. The `t` parameter is
/// the one that matters: anyone can put anything in it and mail the link to
/// somebody else, and it is rendered back into an attribute.
pub fn escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            _ => out.push(c),
        }
    }
    out
}

/// The three characters that turn text into markup inside an element.
///
/// For a conversation's turns only, and not `escape`: that one also turns
/// a quote into `&quot;`, which `linkify` would then read as part of an
/// address. `chat.js` escapes exactly these three for the same text, and
/// the two pages must read alike. Never for an attribute value.
pub fn escape_text(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;")
}

/// One turn of a shared conversation.
pub struct SharedTurn<'a> {
    /// Scout's turn; otherwise the person's.
    pub scout: bool,
    pub text: &'a str,
}

/// In `<head>` of a shared page and of the page for a link that is off.
/// The Open Graph lines are the site's own on purpose: a messenger that
/// unfurls the address must not quote the conversation into a chat.
const SHARED_HEAD: &str = r#"<meta name="robots" content="noindex, nofollow">
<meta property="og:title" content="A conversation with Scout">
<meta property="og:description" content="Scout researches products and plans trips. Someone shared a conversation with it.">
<style>
  /* `body .wrap`, not `.wrap`: this sheet is in the head slot, ahead of
     the shell's own, and a bare `.wrap` here loses to the shell's 520px. */
  body .wrap{max-width:720px}
  .shared h1{margin:0 0 8px}
  .shared .when{font-size:14px; color:var(--base01); margin:0 0 30px}
  .turns{list-style:none; margin:0 0 30px; padding:0; display:flex; flex-direction:column; gap:22px}
  .turns li{min-width:0}
  .turns .who{display:block; font-size:12px; letter-spacing:.1em; text-transform:uppercase;
    color:var(--base01); font-weight:600; margin:0 0 6px}
  .turns .said{white-space:pre-wrap; overflow-wrap:anywhere; line-height:1.6}
  .turns .you .said{background:var(--base02); border:1px solid var(--line); border-radius:6px;
    padding:12px 14px; color:var(--base2)}
  .turns .scout .said{color:var(--base1)}
  .about{background:var(--base02); border:1px solid var(--line); border-radius:8px; padding:22px}
  .about .kicker{font-size:12px; letter-spacing:.1em; text-transform:uppercase;
    color:var(--cyan); font-weight:600; margin:0 0 10px}
  .about h2{font-size:19px; line-height:1.25; margin:0 0 10px; color:var(--base2);
    font-weight:700; letter-spacing:-.01em}
  .about p{font-size:14.5px; line-height:1.55; margin:0 0 16px}
  .about ul{list-style:none; margin:0 0 18px; padding:0; font-size:14px; line-height:1.5}
  .about li{position:relative; padding-left:18px; margin:0 0 6px}
  .about li::before{content:""; position:absolute; left:2px; top:.6em; width:6px; height:6px;
    border-radius:50%; background:var(--cyan)}
  .about .btn{display:block; text-align:center}
  .about .btn:hover{text-decoration:none}
  .about .more{display:block; text-align:center; font-size:14px; margin:12px 0 0}
  /* A wide window: the conversation keeps its reading width and what
     Scout is stands beside it, in view the whole way down, instead of one
     narrow column adrift in the middle of the screen. */
  @media (min-width:1040px){
    body .wrap{max-width:1120px; padding:48px 40px 80px}
    .shared{display:grid; grid-template-columns:minmax(0,1fr) 300px; column-gap:64px; align-items:start}
    .shared h1{font-size:30px}
    .about{position:sticky; top:32px}
    .turns{gap:26px; margin:0}
    .turns .you{align-self:flex-end; max-width:78%}
    .turns .you .who{text-align:right}
    .turns .you .said{border-radius:14px 14px 4px 14px; padding:12px 16px}
    .turns .scout .said{background:var(--base02); border:1px solid var(--line);
      border-radius:14px 14px 14px 4px; padding:18px 22px; font-size:16.5px; line-height:1.65}
  }
</style>"#;

/// A conversation someone shared, as it stood when they did.
///
/// No script, no form, nobody's name. `shared_on` is a date this crate
/// formatted, or empty when it could not; `title` and every turn are
/// somebody's words and are escaped here.
pub fn shared_thread(title: Option<&str>, shared_on: &str, turns: &[SharedTurn]) -> String {
    let title = escape(title.unwrap_or("A conversation with Scout"));
    let when = if shared_on.is_empty() {
        String::new()
    } else {
        format!("      <p class=\"when\">Shared on {}</p>\n", escape(shared_on))
    };
    let turns: String = turns
        .iter()
        .map(|t| {
            let (class, who) = if t.scout { ("scout", "Scout") } else { ("you", "You") };
            format!(
                "    <li class=\"{class}\"><span class=\"who\">{who}</span><div class=\"said\">{}</div></li>\n",
                crate::linkify::linkify(&escape_text(t.text))
            )
        })
        .collect();
    shell_with(
        &title,
        SHARED_HEAD,
        &format!(
            r#"  <div class="shared">
    <article>
      <h1>{title}</h1>
{when}  <ol class="turns">
{turns}  </ol>
    </article>
{ABOUT}  </div>"#
        ),
    )
}

/// What Scout is, for a reader who came by a link and has never seen it.
///
/// The one place a shared page speaks for the site. It points at the
/// landing page's own way in rather than at `/sign-in`: whether a round is
/// open is the landing page's to say, and a button here that promised a
/// seat would lie whenever it is full.
const ABOUT: &str = r##"    <aside class="about" aria-label="About Scout">
      <p class="kicker">Made with Scout</p>
      <h2>Ask it something of your own</h2>
      <p>Scout is a research assistant in a chat. It reads the listings so you do not have to.</p>
      <ul>
        <li>Real prices, delivery included</li>
        <li>Flights, and a trip plan you can share</li>
        <li>In your browser or on Telegram</li>
      </ul>
      <a class="btn" href="/#get-started">Try Scout</a>
      <a class="more" href="/">See what it does</a>
    </aside>
"##;

/// A token that names nothing: never made, turned off, or mistyped. One
/// page for all three, so nobody learns which.
pub fn shared_dead() -> String {
    shell_with(
        "This link is not on",
        SHARED_HEAD,
        r#"  <h1>This link is not on</h1>
  <p>Whoever shared it may have turned it off. Check that you copied all of it.</p>
  <p><a class="btn" href="/">What is Scout?</a></p>"#,
    )
}

/// Ask for an address, and say what will happen to it.
///
/// `csrf` is not escaped, here or in `confirm`: it is `session::mint`'s
/// output, which is decimal digits, base64url and dots, and none of those
/// can close an attribute. A value from the request would be a different
/// matter, which is why `t` is escaped and this is not.
pub fn sign_in(csrf: &str, widget: Option<&str>) -> String {
    // No widget when we could not read our own Telegram name at start-up.
    // The same choice `page.rs` makes about the join link: a login button
    // naming the wrong bot, or no bot, is worse than one way in.
    let telegram = match widget {
        Some(w) => format!(
            r#"
  <p class="muted">Or, if you already talk to Scout on Telegram:</p>
  <div class="card">{w}</div>"#
        ),
        None => String::new(),
    };
    shell(
        "Sign in",
        &format!(
            r#"  <h1>Sign in to Scout</h1>
  <p>We'll email you a link. There is no password to forget.</p>
  <div class="card">
    <form method="post" action="/sign-in/email">
      <input type="hidden" name="csrf" value="{csrf}">
      <label for="email">Email address</label>
      <input type="email" id="email" name="email" autocomplete="email"
             autofocus required placeholder="you@example.com">
      <button class="btn" type="submit">Email me a link</button>
    </form>
  </div>{telegram}"#
        ),
    )
}

/// What a share link opens before the visitor is known: the trip's name,
/// its dates and its people, then the two ways in. The trip's name and the
/// people's names came from people, so they are escaped.
pub fn join_signed_out(trip: &str, dates: &str, people: &[String], csrf: &str, widget: Option<&str>) -> String {
    let telegram = widget
        .map(|w| format!(r#"
  <p class="muted">Or, if you use Telegram:</p>
  <div class="card">{w}</div>"#))
        .unwrap_or_default();
    let dates = if dates.is_empty() { String::new() } else { format!("{} ", escape(dates)) };
    shell(
        "Join a trip",
        &format!(
            r#"  <h1>Join {trip}</h1>
  <p>{dates}With {people}.</p>
  <p>Sign in to see the plan and add to it. New to Scout? This signs you up.</p>
  <div class="card">
    <form method="post" action="/sign-in/email">
      <input type="hidden" name="csrf" value="{csrf}">
      <label for="email">Email address</label>
      <input type="email" id="email" name="email" autocomplete="email" required placeholder="you@example.com">
      <button class="btn" type="submit">Email me a link</button>
    </form>
  </div>{telegram}"#,
            trip = escape(trip),
            people = escape(&people.join(", ")),
        ),
    )
}

/// The signed-in visitor's form: what to be called on the trip, and, when
/// they already have a trip of this name, a new name for theirs.
pub fn join_form(
    trip: &str,
    token: &str,
    csrf: &str,
    name: &str,
    clash: Option<&str>,
    problem: Option<&str>,
    in_telegram: bool,
) -> String {
    let rename = clash
        .map(|c| {
            format!(
                r#"
      <p>You already have a trip called {c}. Give yours another name to join this one.</p>
      <label for="rename">New name for your trip</label>
      <input type="text" id="rename" name="rename" required maxlength="80">"#,
                c = escape(c)
            )
        })
        .unwrap_or_default();
    let problem = problem.map(|p| format!(r#"<p class="muted">{}</p>"#, escape(p))).unwrap_or_default();
    let surface = if in_telegram { r#"<input type="hidden" name="in" value="telegram">"# } else { "" };
    shell(
        "Join a trip",
        &format!(
            r#"  <h1>Join {trip}</h1>
  <div class="card">
    <form method="post" action="/join/{token}">
      <input type="hidden" name="csrf" value="{csrf}">{surface}
      <label for="name">Your name on this trip</label>
      <input type="text" id="name" name="name" value="{name}" required maxlength="40">{rename}{problem}
      <button class="btn" type="submit">Join trip</button>
    </form>
  </div>"#,
            trip = escape(trip),
            token = escape(token),
            name = escape(name),
        ),
    )
}

/// A link that cannot be used, and what to do about it.
pub fn join_dead(headline: &str, sentence: &str) -> String {
    shell("Join a trip", &format!("  <h1>{}</h1>\n  <p>{}</p>", escape(headline), escape(sentence)))
}

/// Telegram's login button, as Telegram's own script draws it.
///
/// The one thing this site loads from anywhere but itself, which is why
/// `lib.rs` names `telegram.org` in the Content-Security-Policy and
/// nothing else. `data-auth-url` has to be an absolute URL on a domain
/// that has been given to BotFather; Telegram refuses the login otherwise,
/// and it refuses it in its own popup where our logs never see it.
pub fn telegram_widget(bot_username: &str, auth_url: &str) -> String {
    format!(
        r#"<script async src="https://telegram.org/js/telegram-widget.js?22"
        data-telegram-login="{bot}" data-size="large"
        data-auth-url="{auth}" data-radius="5"></script>"#,
        bot = escape(bot_username),
        auth = escape(auth_url),
    )
}

/// One shared conversation on the account page.
pub struct SharedRow<'a> {
    pub token: &'a str,
    /// Somebody's words; escaped where it is rendered.
    pub title: Option<&'a str>,
    /// A date this crate formatted, or empty.
    pub shared_on: &'a str,
    pub turns: usize,
}

/// Everything the account page shows.
///
/// A struct rather than six positional arguments, because five of them are
/// `Option<&str>` and `bool` and a caller that swapped two would compile.
pub struct Account<'a> {
    /// In a round, as opposed to waiting for one.
    pub member: bool,
    /// `'email'`, `'telegram'` — the ways in that already exist.
    pub kinds: &'a [String],
    /// Scout's own Telegram chat, when the bot could name itself.
    pub chat_url: Option<&'a str>,
    /// Telegram's login button, for an account that has no Telegram
    /// identity yet. `None` also when we cannot name the bot.
    pub widget: Option<&'a str>,
    /// Bound to this account — see `session::csrf_for`.
    pub csrf: &'a str,
    /// How the last attempt to attach an identity went. One of this
    /// module's own sentences, chosen by the handler from a fixed set:
    /// nothing a visitor sent ever reaches this field, which is why it is
    /// not escaped.
    pub note: Option<&'a str>,
    /// The site's own address, with no trailing slash, for the links.
    pub base_url: &'a str,
    /// The account's public links, newest first.
    pub shared: &'a [SharedRow<'a>],
    /// What this account's flight answers are ranked for, as a phrase
    /// ("fewer stops"), or `None` when they are balanced.
    pub flight_priority: Option<&'a str>,
}

/// Where you stand, what proves it, and how to leave.
pub fn account(a: &Account) -> String {
    let note = match a.note {
        Some(n) => format!("  <p class=\"muted\">{n}</p>\n"),
        None => String::new(),
    };

    // Membership is the whole of the standing shown. No queue position:
    // `identity::Standing` cannot produce one — a revoked account has no
    // waitlist row either — and a number that is sometimes a lie is worse
    // than no number. See `SignIn::Queued`.
    let standing = if a.member {
        let chat = match a.chat_url {
            Some(url) => format!(
                "\n      <a class=\"btn quiet\" href=\"{url}\">Open Scout on Telegram</a>",
                url = escape(url)
            ),
            None => String::new(),
        };
        // This used to say Scout lives in Telegram, which stopped being
        // true the day `/chat` shipped. The link and the sentence are one
        // edit: an invitation to chat here, under a line saying the chat is
        // somewhere else, would read as a mistake.
        format!(
            r#"    <p>You're in. Ask Scout here or in Telegram — it is one conversation
       either way, so a question from a laptop carries on from a phone.</p>
    <p>
      <a class="btn" href="/chat">Open the chat</a>{chat}
    </p>"#
        )
    } else {
        r#"    <p>You're on the list. When a round opens with room in it, you're in —
       there is nothing else to do.</p>"#
            .to_string()
    };

    let has = |kind: &str| a.kinds.iter().any(|k| k == kind);
    let linked: String = a
        .kinds
        .iter()
        .map(|k| match k.as_str() {
            "email" => "email".to_string(),
            "telegram" => "Telegram".to_string(),
            // Never rendered today, and escaped anyway: the day a third
            // kind exists this must not be the line that has to be found.
            other => escape(other),
        })
        .collect::<Vec<_>>()
        .join(", ");

    // Only the missing one is offered. Offering both would invite somebody
    // to "link" the identity they are already signed in with, and be told
    // it is already theirs — a control whose only outcome is a shrug.
    let mut add = String::new();
    if !has("email") {
        add.push_str(&format!(
            r#"  <div class="card">
    <form method="post" action="/account/link/email">
      <input type="hidden" name="csrf" value="{csrf}">
      <label for="email">Add an email address</label>
      <input type="email" id="email" name="email" autocomplete="email"
             required placeholder="you@example.com">
      <button class="btn" type="submit">Email me a link</button>
    </form>
  </div>
"#,
            csrf = a.csrf
        ));
    }
    if !has("telegram") {
        if let Some(widget) = a.widget {
            add.push_str(&format!(
                r#"  <div class="card">
    <p>Add Telegram, and you can sign in either way.</p>
    {widget}
  </div>
"#
            ));
        }
    }

    // Here rather than in the chat: a link outlives its thread, and this
    // is the one place that still lists it when the thread is gone.
    let shared = if a.shared.is_empty() {
        "    <p class=\"muted\" style=\"margin:0\">Nothing is shared. A conversation is shared from its row in the chat.</p>\n".to_string()
    } else {
        a.shared
            .iter()
            .map(|s| {
                let turns = if s.turns == 1 { "1 turn".to_string() } else { format!("{} turns", s.turns) };
                let on = if s.shared_on.is_empty() { String::new() } else { format!(" shared on {}", escape(s.shared_on)) };
                format!(
                    r#"    <form class="shared-row" method="post" action="/account/shared/off">
      <input type="hidden" name="csrf" value="{csrf}">
      <input type="hidden" name="token" value="{token}">
      <div class="what">
        <p style="margin:0 0 4px; color:var(--base2)">{title}</p>
        <p class="muted" style="margin:0">{turns},{on}.
          <a href="{base}/s/{token}">{base}/s/{token}</a></p>
      </div>
      <details class="off">
        <summary title="Turn off this link" aria-label="Turn off the link to {title}">
          <svg viewBox="0 0 16 16" width="14" height="14" aria-hidden="true"><path d="M3.5 3.5l9 9M12.5 3.5l-9 9" fill="none" stroke="currentColor" stroke-width="1.6" stroke-linecap="round"/></svg>
        </summary>
        <button type="submit">Turn off</button>
      </details>
    </form>
"#,
                    csrf = a.csrf,
                    token = escape(s.token),
                    title = escape(s.title.unwrap_or("A conversation with Scout")),
                    base = escape(a.base_url),
                )
            })
            .collect()
    };

    // Only when one is set: balanced is how everyone starts, and a card
    // saying so would be a setting with nothing to do.
    let flights = match a.flight_priority {
        Some(phrase) => format!(
            r#"  <div class="card" style="margin:18px 0">
    <label>Flights</label>
    <form method="post" action="/account/flight-priority/clear">
      <input type="hidden" name="csrf" value="{csrf}">
      <p style="margin:0 0 10px">Flight answers are ranked for {phrase} first. You chose that from the buttons under an answer.</p>
      <button class="btn quiet" type="submit">Back to balanced</button>
    </form>
  </div>
"#,
            csrf = a.csrf,
            phrase = escape(phrase),
        ),
        None => String::new(),
    };

    shell(
        "Your account",
        &format!(
            r#"  <h1>Your account</h1>
{note}  <div class="card">
{standing}
    <p class="muted">Signed in with {linked}.</p>
  </div>
{add}  <div class="card" style="margin:18px 0">
    <label>Shared conversations</label>
{shared}  </div>
{flights}  <form method="post" action="/sign-out">
    <input type="hidden" name="csrf" value="{csrf}">
    <button class="btn ghost" type="submit">Sign out</button>
  </form>"#,
            csrf = a.csrf
        ),
    )
}

/// The answer to every request for a link, whoever asked.
///
/// One page, one wording, no branch. Saying "we don't know that address"
/// would answer a question the form is not supposed to answer: whether
/// somebody has an account here.
pub fn check_your_inbox() -> String {
    shell(
        "Check your inbox",
        r#"  <h1>Check your inbox</h1>
  <div class="card">
    <p>If that address can sign in, a link is on its way. It works once and
       expires in 15 minutes.</p>
    <p class="muted">Nothing arrived? Check spam, then
       <a href="/sign-in">try again</a>.</p>
  </div>"#,
    )
}

/// The page the emailed link lands on.
///
/// A button rather than an automatic sign-in, because a `GET` here is not
/// necessarily a human: corporate mail scanners open every link in a
/// message before it is delivered. Signing in on `GET` would let the
/// scanner spend the token and leave the recipient reading "that link has
/// expired" — a failure that happens only to people at organisations that
/// scan, which is to say never on our own machines.
pub fn confirm(token: &str, csrf: &str) -> String {
    shell(
        "Confirm sign-in",
        &format!(
            r#"  <h1>Confirm sign-in</h1>
  <div class="card">
    <p>You asked to sign in to Scout. Confirm it was you.</p>
    <form method="post" action="/auth/email">
      <input type="hidden" name="csrf" value="{csrf}">
      <input type="hidden" name="t" value="{token}">
      <button class="btn" type="submit">Confirm sign-in</button>
    </form>
    <p class="muted">If you did not ask for this, close the page — nothing
       has happened to any account.</p>
  </div>"#,
            token = escape(token)
        ),
    )
}

/// Expired, unknown, or nonsense — all the same page.
///
/// Telling an unknown token apart from an expired one would confirm which
/// tokens have existed, which is a slow way of asking who has signed in.
pub fn link_dead() -> String {
    shell(
        "That link has expired",
        r#"  <h1>That link has expired</h1>
  <div class="card">
    <p>Sign-in links last 15 minutes and work once.</p>
    <p><a class="btn" href="/sign-in">Get a new link</a></p>
  </div>"#,
    )
}

/// Spent already — which usually means it worked.
pub fn link_already_used() -> String {
    shell(
        "That link has been used",
        r#"  <h1>That link has already been used</h1>
  <div class="card">
    <p>You may already be signed in.</p>
    <p><a class="btn" href="/account">Go to your account</a></p>
  </div>"#,
    )
}

/// A widget payload that did not verify.
///
/// A bad HMAC, a missing field and a replay of an hour-old sign-in all
/// render this. Naming which would tell somebody assembling a payload how
/// far they had got, and there is nothing an honest visitor could do with
/// the distinction anyway.
pub fn telegram_refused() -> String {
    shell(
        "That sign-in did not check out",
        r#"  <h1>That sign-in did not check out</h1>
  <div class="card">
    <p>Telegram sign-ins are only good for a minute. Try again.</p>
    <p><a class="btn" href="/sign-in">Back to sign in</a></p>
  </div>"#,
    )
}

/// A form whose token we did not mint, or minted too long ago.
///
/// One page for a forged `POST` and for a sign-in tab left open over
/// lunch, because they arrive identically and the honest instruction is
/// the same: start again.
pub fn stale_form() -> String {
    shell(
        "Start again",
        r#"  <h1>That form is out of date</h1>
  <div class="card">
    <p>Forms expire after 15 minutes.</p>
    <p><a class="btn" href="/sign-in">Start again</a></p>
  </div>"#,
    )
}

/// Something on our side broke. Says so, and says nothing else: what
/// failed is in the log, and the log is not a page.
pub fn sorry() -> String {
    shell(
        "Something went wrong",
        r#"  <h1>Something went wrong</h1>
  <div class="card">
    <p>That is on us, and it has been logged.</p>
    <p><a class="btn" href="/sign-in">Try again</a></p>
  </div>"#,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_token_that_is_markup_cannot_close_the_attribute_it_sits_in() {
        // The attack: mail somebody a link whose `t` is
        // `"><script>…</script>`, and the confirm page runs it.
        let page = confirm(r#""><script>alert(1)</script>"#, "c");
        assert!(!page.contains("<script>"), "a token escaped its attribute");
        assert!(page.contains("&quot;&gt;&lt;script&gt;"));
    }

    /// Every stylesheet a shell page can carry: the shell's own and the
    /// shared conversation's, which rides in the head slot.
    fn shell_css() -> String {
        [SHELL, SHARED_HEAD].concat()
    }

    #[test]
    fn a_shell_page_takes_its_theme_before_it_paints() {
        // The account page stayed dark for a reader whose landing page and
        // chat were light: the shell never asked what they had chosen.
        let script = SHELL.find(r#"<script src="/theme.js"></script>"#).expect("the shell does not load theme.js");
        assert!(script < SHELL.find("__HEAD__").unwrap(), "a page's own styles must not paint first");
        assert!(script < SHELL.find("<style>").unwrap(), "theme.js must run before the first paint");
        assert!(sorry().contains(r#"<script src="/theme.js"></script>"#));
    }

    #[test]
    fn every_theme_gives_a_shell_page_every_colour_it_uses() {
        let css = shell_css();
        let mut used = std::collections::BTreeSet::new();
        for (i, _) in css.match_indices("var(--") {
            let rest = &css[i + 6..];
            used.insert(rest[..rest.find([')', ',']).expect("a var() closes")].to_string());
        }
        assert!(used.contains("line") && used.contains("cyan"));
        for theme in crate::tests::THEMES {
            let tokens = crate::tests::theme_tokens(SHELL, theme);
            for name in &used {
                assert!(tokens.contains_key(name), "{theme} leaves --{name} to the dark theme");
            }
        }
    }

    #[test]
    fn a_shell_page_has_no_colour_a_theme_cannot_reach() {
        let mut css = shell_css();
        while let Some(start) = css.find(":root") {
            let end = start + css[start..].find('}').unwrap() + 1;
            css.replace_range(start..end, "");
        }
        let styles: String = css.split("<style>").skip(1).map(|s| s.split("</style>").next().unwrap()).collect();
        for (i, _) in styles.match_indices('#') {
            let hex: String = styles[i + 1..].chars().take_while(|c| c.is_ascii_hexdigit()).collect();
            assert!(hex.len() < 3, "a colour written in, not a token: #{hex}");
        }
        assert!(!styles.contains("rgb(") && !styles.contains("rgba("), "an rgb colour written in, not a token");
    }

    #[test]
    fn a_shell_page_can_be_read_in_every_theme() {
        for theme in crate::tests::THEMES {
            let t = crate::tests::theme_tokens(SHELL, theme);
            let c = |name: &str| t.get(name).unwrap_or_else(|| panic!("{theme} has no --{name}")).clone();
            let mut pairs = vec![
                ("body text", c("base0"), c("base03")),
                ("headings", c("base2"), c("base03")),
                ("a card's heading", c("base2"), c("base02")),
            ];
            // As on the chat page: the dark theme's muted grey, its blue
            // (a link is 4.08:1, a button's label the same) and its body
            // grey on a card (4.11:1) have always been under the bar, and
            // are held to it only in the themes that came after.
            if theme != "solarized-dark" {
                pairs.push(("a link", c("blue"), c("base03")));
                pairs.push(("a card's text", c("base0"), c("base02")));
                pairs.push(("muted text", c("base01"), c("base03")));
                pairs.push(("a button's label", c("base03"), c("blue")));
                pairs.push(("a button's label, hovered", c("base03"), c("blue-hover")));
            }
            for (what, fg, back) in pairs {
                let got = crate::tests::contrast(&fg, &back);
                assert!(got >= 4.5, "{theme} {what}: {fg} on {back} is {got:.2}:1, needs 4.5:1");
            }
        }
    }

    #[test]
    fn every_page_is_whole() {
        // `replace` on a token that is not there does nothing and says
        // nothing, so a shell that lost `__BODY__` would ship as an empty
        // page with no error anywhere.
        let kinds = ["email".to_string()];
        for page in [sign_in("c", None), sign_in("c", Some("<i>w</i>")), check_your_inbox(),
                     confirm("t", "c"), link_dead(), link_already_used(), stale_form(),
                     telegram_refused(), sorry(),
                     account(&Account { member: true, kinds: &kinds, chat_url: None,
                                        widget: None, csrf: "c", note: None,
                                        base_url: "https://example.com", shared: &[], flight_priority: None })] {
            assert!(!page.contains("__BODY__"), "a page rendered with no body");
            assert!(!page.contains("__TITLE__"), "a page rendered with no title");
            assert!(page.contains("</html>"));
        }
    }

    const WIDGET: &str = r#"<script src="https://telegram.org/js/telegram-widget.js?22"></script>"#;

    fn kinds(of: &[&str]) -> Vec<String> {
        of.iter().map(|k| k.to_string()).collect()
    }

    /// A member who is in, with the bot's name known.
    fn member(kinds: &[String]) -> Account<'_> {
        Account {
            member: true,
            kinds,
            chat_url: Some("https://t.me/scoutbot"),
            widget: Some(WIDGET),
            csrf: "c",
            note: None,
            base_url: "https://example.com",
            shared: &[],
            flight_priority: None,
        }
    }

    #[test]
    fn the_account_page_offers_only_the_way_in_that_is_missing() {
        // Offering both would invite somebody to attach the identity they
        // are signed in with and be told it is already theirs — a control
        // whose only outcome is a shrug.
        let email = kinds(&["email"]);
        let page = account(&member(&email));
        assert!(page.contains("telegram-widget.js"), "no way to add Telegram");
        assert!(
            !page.contains("/account/link/email"),
            "offered to add the address they signed in with"
        );

        let both = kinds(&["email", "telegram"]);
        let page = account(&member(&both));
        assert!(!page.contains("telegram-widget.js"));
        assert!(!page.contains("/account/link/email"));

        let telegram = kinds(&["telegram"]);
        let page = account(&member(&telegram));
        assert!(page.contains(r#"action="/account/link/email""#), "no way to add an address");
        assert!(!page.contains("telegram-widget.js"));

        // And no widget at all when the bot could not name itself, rather
        // than a button that signs people into nothing.
        let page = account(&Account { widget: None, ..member(&email) });
        assert!(!page.contains("telegram-widget.js"));
    }

    #[test]
    fn a_member_is_shown_the_chat_and_someone_queued_is_not() {
        // Telegram is where Scout is actually used until there is a web
        // chat, so a member who is not told that has been signed in to
        // nothing they can see.
        let email = kinds(&["email"]);
        let page = account(&member(&email));
        assert!(page.contains("https://t.me/scoutbot"), "a member was not shown the chat");

        // Queued: no link, because there is nothing behind it for them
        // yet. And no queue position, which `Standing` cannot produce.
        let waiting = account(&Account { member: false, ..member(&email) });
        assert!(!waiting.contains("t.me"), "someone still queued was pointed at the bot");
        for leak in ["position", "ahead of you", "seats"] {
            assert!(!waiting.contains(leak), "the page invented `{leak}`");
        }

        // And with no bot name — `getMe` failed at start-up — a member is
        // told where they stand and offered no link at all, rather than a
        // link to nowhere.
        let nameless = account(&Account { chat_url: None, ..member(&email) });
        assert!(!nameless.contains("t.me"));
        assert!(nameless.contains("You're in"));
    }

    #[test]
    fn both_forms_on_the_account_page_carry_the_session_bound_token() {
        // The token is minted by `session::csrf_for` for this account.
        // A form that shipped without one would be refused, which someone
        // would notice; a form that shipped with the *anonymous* token
        // would work, and that is the hole binding closes.
        let telegram = kinds(&["telegram"]);
        let page = account(&Account { csrf: "TOKEN", ..member(&telegram) });
        assert_eq!(
            page.matches(r#"name="csrf" value="TOKEN""#).count(),
            2,
            "sign out and add-an-address must both carry the form token"
        );
    }

    #[test]
    fn a_link_outcome_is_a_sentence_of_ours_and_the_bot_name_cannot_escape() {
        // `note` is chosen by the handler from a fixed set, never echoed
        // from the query string — but the widget's bot name comes from
        // `getMe`, which is a value someone else controls.
        let email = kinds(&["email"]);
        let page = account(&Account { note: Some("Telegram is linked."), ..member(&email) });
        assert!(page.contains("Telegram is linked."));

        let widget = telegram_widget(r#""><script>alert(1)</script>"#, "https://example.com/a");
        assert!(!widget.contains("<script>alert"), "a bot name escaped its attribute");
        assert!(widget.contains("&quot;&gt;&lt;script&gt;"));
    }

    #[test]
    fn the_dead_link_page_names_neither_expiry_nor_ignorance() {
        // Both an expired token and one that never existed render this, so
        // the wording must not commit to either. If someone "improves" it
        // to say "we have no record of that link", they have built the
        // oracle this page exists to avoid.
        let page = link_dead();
        assert!(!page.to_lowercase().contains("no record"));
        assert!(!page.to_lowercase().contains("unknown"));
    }

    #[test]
    fn a_member_is_offered_the_web_chat() {
        // Without a link the feature is unreachable — `/chat` is not
        // advertised anywhere else.
        let page = account(&member(&kinds(&["telegram"])));
        assert!(page.contains(r#"href="/chat""#), "no way in: {page}");
    }

    fn turns() -> Vec<SharedTurn<'static>> {
        vec![
            SharedTurn { scout: false, text: "cheapest <b>beans</b> & \"rice\"?" },
            SharedTurn { scout: true, text: "EUR 3 at https://example.com/beans." },
        ]
    }

    #[test]
    fn a_shared_page_shows_the_turns_in_order_with_markup_made_harmless() {
        let html = shared_thread(Some("Beans <script>"), "17 December 2026", &turns());
        assert!(html.contains("<h1>Beans &lt;script&gt;</h1>"), "the title was not escaped");
        assert!(html.contains("<title>Beans &lt;script&gt; — Scout</title>"));
        assert!(html.contains("cheapest &lt;b&gt;beans&lt;/b&gt; &amp; \"rice\"?"));
        assert!(html.contains(
            "<a href=\"https://example.com/beans\" rel=\"noopener noreferrer\" target=\"_blank\">https://example.com/beans</a>."
        ));
        let (you, scout) = (html.find("class=\"you\"").unwrap(), html.find("class=\"scout\"").unwrap());
        assert!(you < scout, "the turns are out of order");
        assert!(html.contains("Shared on 17 December 2026"));
        // One script, and it is the site's own: the theme, from a file.
        assert_eq!(html.matches("<script").count(), 1, "a shared page runs a script that is not the theme's");
        assert!(html.contains(r#"<script src="/theme.js"></script>"#));
    }

    #[test]
    fn a_shared_page_says_what_scout_is_once_and_points_at_the_way_in() {
        let html = shared_thread(Some("Beans"), "17 December 2026", &turns());
        assert_eq!(html.matches("class=\"about\"").count(), 1);
        assert!(html.contains(r##"<a class="btn" href="/#get-started">Try Scout</a>"##));
        let (said, about) = (html.find("<ol class=\"turns\">").unwrap(), html.find("class=\"about\"").unwrap());
        assert!(said < about, "on a phone the conversation comes first");
        assert!(!shared_dead().contains("class=\"about\""));
    }

    // What follows renders each page with hostile words and with harmless
    // ones and holds the two against each other; see `markup_check`.

    #[test]
    fn no_title_and_no_turn_of_a_shared_page_becomes_markup() {
        use crate::markup_check::{foreign_tags, HOSTILE};
        let harmless = shared_thread(
            Some("beans"),
            "17 December 2026",
            &[SharedTurn { scout: false, text: "beans?" }, SharedTurn { scout: true, text: "at https://example.com/beans" }],
        );
        for words in HOSTILE {
            for (what, html) in [
                ("title", shared_thread(Some(words), "17 December 2026", &turns())),
                ("your turn", shared_thread(None, "", &[SharedTurn { scout: false, text: words }])),
                ("Scout's turn", shared_thread(None, "", &[SharedTurn { scout: true, text: words }])),
                // A date is ours, but it is escaped as if it were not.
                ("date", shared_thread(None, words, &turns())),
            ] {
                let foreign = foreign_tags(&html, &harmless);
                assert!(foreign.is_empty(), "{words:?} as the {what} wrote {foreign:?}");
                assert_eq!(html.matches("<ol class=\"turns\">").count(), 1, "{words:?} as the {what} repeated the page");
            }
        }
    }

    #[test]
    fn words_that_were_already_escaped_are_shown_as_they_were_typed() {
        // Escaped once more, not taken for markup that is already safe:
        // whoever wrote `&lt;` meant those four characters.
        let html = shared_thread(Some("&lt;b&gt;"), "", &[SharedTurn { scout: true, text: "&lt;script&gt; &amp; &#60;" }]);
        assert!(html.contains("<h1>&amp;lt;b&amp;gt;</h1>"));
        assert!(html.contains("&amp;lt;script&amp;gt; &amp;amp; &amp;#60;"));
    }

    #[test]
    fn nothing_on_the_account_page_about_a_shared_link_becomes_markup() {
        use crate::markup_check::{foreign_tags, HOSTILE};
        let page = |title: &'static str, token: &'static str, on: &'static str, base: &'static str| {
            let shared = [SharedRow { token, title: Some(title), shared_on: on, turns: 2 }];
            account(&Account {
                member: true,
                kinds: &["email".to_string()],
                chat_url: None,
                widget: None,
                csrf: "t",
                note: None,
                base_url: base,
                shared: &shared,
                flight_priority: None,
            })
        };
        let harmless = page("beans", "AAAAAAAAAAAAAAAAAAAAAA", "17 December 2026", "https://example.com");
        for words in HOSTILE {
            // The title is somebody's words, and goes into an attribute as
            // well as into text. The token and the address are ours and are
            // checked before they get here; the page escapes them anyway,
            // and that is what is held to here.
            for (what, html) in [
                ("title", page(words, "AAAAAAAAAAAAAAAAAAAAAA", "17 December 2026", "https://example.com")),
                ("token", page("beans", words, "17 December 2026", "https://example.com")),
                ("date", page("beans", "AAAAAAAAAAAAAAAAAAAAAA", words, "https://example.com")),
            ] {
                let foreign = foreign_tags(&html, &harmless);
                assert!(foreign.is_empty(), "{words:?} as the {what} wrote {foreign:?}");
                assert_eq!(html.matches("action=\"/account/shared/off\"").count(), 1, "{words:?} as the {what} added a form");
            }
        }
    }

    #[test]
    fn a_shared_page_keeps_crawlers_out_and_an_unfurl_says_nothing_of_what_was_said() {
        let html = shared_thread(Some("my private question"), "17 December 2026", &turns());
        assert!(html.contains(r#"<meta name="robots" content="noindex, nofollow">"#));
        assert!(html.contains(r#"<meta property="og:title" content="A conversation with Scout">"#));
        let og: Vec<&str> = html.lines().filter(|l| l.contains("og:")).collect();
        assert!(og.iter().all(|l| !l.contains("private") && !l.contains("beans")), "an unfurl would show: {og:?}");
    }

    #[test]
    fn a_shared_page_with_no_title_has_one_of_ours_and_no_date_says_none() {
        let html = shared_thread(None, "", &turns());
        assert!(html.contains("<h1>A conversation with Scout</h1>"));
        assert!(!html.contains("Shared on"));
    }

    #[test]
    fn a_title_that_spells_a_slot_of_the_shell_stays_a_title() {
        let html = shared_thread(Some("__BODY__ __HEAD__ __TITLE__"), "", &turns());
        assert!(html.contains("<title>__BODY__ __HEAD__ __TITLE__ — Scout</title>"), "the title was read as a slot");
        assert_eq!(html.matches("<ol class=\"turns\">").count(), 1, "the body was pasted twice");
        let said = shared_thread(None, "", &[SharedTurn { scout: false, text: "__TITLE__ __HEAD__ __BODY__" }]);
        assert!(said.contains("<div class=\"said\">__TITLE__ __HEAD__ __BODY__</div>"));
    }

    #[test]
    fn a_link_that_is_not_on_says_so_and_is_not_indexed_either() {
        let html = shared_dead();
        assert!(html.contains("This link is not on"));
        assert!(html.contains(r#"<meta name="robots" content="noindex, nofollow">"#));
    }

    #[test]
    fn the_other_small_pages_are_as_they_were() {
        assert!(!sorry().contains("__HEAD__"));
        assert!(!sorry().contains("noindex"));
    }

    #[test]
    fn a_saved_flight_priority_is_shown_with_a_way_back_and_balanced_shows_nothing() {
        let email = kinds(&["email"]);
        let balanced = account(&member(&email));
        assert!(!balanced.contains("/account/flight-priority/clear"));
        assert!(!balanced.contains("ranked for"));

        let set = account(&Account { flight_priority: Some("fewer stops"), csrf: "TOKEN", ..member(&email) });
        assert!(set.contains("Flight answers are ranked for fewer stops first."), "{set}");
        let form = &set[set.find("/account/flight-priority/clear").unwrap()..];
        assert!(form[..form.find("</form>").unwrap()].contains(r#"name="csrf" value="TOKEN""#), "the form carries its token");
        assert!(form.contains("Back to balanced"));
    }

    #[test]
    fn a_shared_title_on_the_account_page_cannot_become_markup() {
        let shared = [SharedRow { token: "AAAAAAAAAAAAAAAAAAAAAA", title: Some("<img src=x>"), shared_on: "17 December 2026", turns: 1 }];
        let html = account(&Account {
            member: true,
            kinds: &["email".to_string()],
            chat_url: None,
            widget: None,
            csrf: "t",
            note: None,
            base_url: "https://example.com",
            shared: &shared,
            flight_priority: None,
        });
        assert!(html.contains("&lt;img src=x&gt;"));
        assert!(!html.contains("<img"));
        assert!(html.contains("1 turn,"), "one turn is not 'turns'");
    }

}
