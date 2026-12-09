//! The `LLM_CONFIG` file: targets, tiers, and which tier each role uses.

use super::target::{Can, Price};
use super::Limits;
use anyhow::{bail, Context, Result};
use serde::Deserialize;
use std::collections::BTreeMap;
use std::time::Duration;

/// A target as the file describes it, its key already looked up.
#[derive(Debug, Clone, PartialEq)]
pub struct TargetSpec {
    pub name: String,
    pub base_url: String,
    pub api_key: String,
    pub model: String,
    pub can: Vec<Can>,
    pub price: Price,
}

/// The tier a role starts on, and the one it falls to.
#[derive(Debug, Clone, PartialEq)]
pub struct RoleSpec {
    pub default: String,
    pub fallback: Option<String>,
    /// The tiers the chooser may send this role to. Empty: never asked.
    pub choose_from: Vec<String>,
}

/// The chooser as the file describes it, its key already looked up. A
/// file whose chooser is `off` has none.
#[derive(Debug, Clone, PartialEq)]
pub struct ChooserSpec {
    /// Whether a run goes where the chooser says. Otherwise the answer is
    /// only written down: shadow.
    pub live: bool,
    /// Whether the short pages `fetch_page` reads are put to the chooser
    /// too, to be told what they are. Shadow only: the answer is written
    /// down and the page goes where `fetch_page`'s own rules send it.
    pub pages: bool,
    pub base_url: String,
    pub api_key: String,
    pub model: String,
    /// The least confidence an answer is followed at.
    pub confidence: f64,
    /// How long the one try may take.
    pub timeout: Duration,
    /// USD per million input tokens; output is free.
    pub price_input: f64,
    /// What each tier is for, in a sentence the chooser reads.
    pub describe: BTreeMap<String, String>,
}

/// The whole file, read. Plain data: `Routes::from_layout` is what builds
/// clients from it and checks that it hangs together.
#[derive(Debug, Clone, PartialEq)]
pub struct Layout {
    pub targets: Vec<TargetSpec>,
    pub tiers: BTreeMap<String, Vec<String>>,
    pub roles: BTreeMap<String, RoleSpec>,
    pub limits: Limits,
    pub chooser: Option<ChooserSpec>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct FileToml {
    #[serde(default)]
    limits: LimitsToml,
    chooser: Option<ChooserToml>,
    #[serde(default)]
    target: Vec<TargetToml>,
    #[serde(default)]
    tier: BTreeMap<String, Vec<String>>,
    #[serde(default)]
    role: BTreeMap<String, RoleToml>,
}

#[derive(Deserialize, Default)]
#[serde(deny_unknown_fields)]
struct LimitsToml {
    retries: Option<usize>,
    first_byte_secs: Option<u64>,
    answer_secs: Option<u64>,
    breaker_after: Option<u32>,
    breaker_open_secs: Option<u64>,
    breaker_max_secs: Option<u64>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct TargetToml {
    name: String,
    base_url: String,
    key_env: String,
    #[serde(default = "chat")]
    api: String,
    model: String,
    #[serde(default)]
    can: Vec<Can>,
    #[serde(default)]
    price: Price,
}

fn chat() -> String {
    "chat".to_string()
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RoleToml {
    default: String,
    fallback: Option<String>,
    #[serde(default)]
    choose_from: Vec<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ChooserToml {
    mode: String,
    pages: Option<String>,
    key_env: String,
    base_url: Option<String>,
    model: Option<String>,
    confidence: Option<f64>,
    timeout_ms: Option<u64>,
    price_input: Option<f64>,
    #[serde(default)]
    describe: BTreeMap<String, String>,
}

impl Layout {
    /// Reads the file at `path`; `get` is the environment its keys are in.
    pub fn read(path: &str, get: &dyn Fn(&str) -> Option<String>) -> Result<Self> {
        let text = std::fs::read_to_string(path).with_context(|| format!("LLM_CONFIG names {path}, which cannot be read"))?;
        Self::parse(&text, get).with_context(|| format!("in {path}"))
    }

    pub fn parse(text: &str, get: &dyn Fn(&str) -> Option<String>) -> Result<Self> {
        let file: FileToml = toml::from_str(text)?;
        let mut targets = Vec::new();
        for t in file.target {
            if t.api != "chat" {
                bail!("target {}: api = {:?} is not spoken yet; only \"chat\" is", t.name, t.api);
            }
            url::Url::parse(&t.base_url).with_context(|| format!("target {}: base_url {:?} is no address", t.name, t.base_url))?;
            let api_key = get(&t.key_env)
                .filter(|v| !v.trim().is_empty())
                .with_context(|| format!("target {}: {} is not set", t.name, t.key_env))?;
            targets.push(TargetSpec { name: t.name, base_url: t.base_url, api_key, model: t.model, can: t.can, price: t.price });
        }
        let d = Limits::default();
        let secs = |v: Option<u64>, or: Duration| v.map(Duration::from_secs).unwrap_or(or);
        let limits = Limits {
            retries: file.limits.retries.unwrap_or(d.retries),
            first_byte: secs(file.limits.first_byte_secs, d.first_byte),
            answer: secs(file.limits.answer_secs, d.answer),
            breaker_after: file.limits.breaker_after.unwrap_or(d.breaker_after),
            breaker_open: secs(file.limits.breaker_open_secs, d.breaker_open),
            breaker_max: secs(file.limits.breaker_max_secs, d.breaker_max),
        };
        for (name, value) in [("first_byte_secs", limits.first_byte), ("answer_secs", limits.answer), ("breaker_open_secs", limits.breaker_open)] {
            if value.is_zero() {
                bail!("[limits] {name} = 0 would fail every call at once; give it a second or more");
            }
        }
        if limits.breaker_max < limits.breaker_open {
            bail!("[limits] breaker_max_secs is less than breaker_open_secs");
        }
        let chooser = match file.chooser {
            None => None,
            Some(c) => {
                let live = match c.mode.as_str() {
                    "off" => None,
                    "shadow" => Some(false),
                    "on" => Some(true),
                    other => bail!("[chooser] mode = {other:?}; it is off, shadow or on"),
                };
                let pages = match c.pages.as_deref() {
                    None | Some("off") => false,
                    Some("shadow") => true,
                    Some("on") => bail!("[chooser] pages = \"on\": a page is only judged in shadow so far; it is off or shadow"),
                    Some(other) => bail!("[chooser] pages = {other:?}; it is off or shadow"),
                };
                if pages && live.is_none() {
                    bail!("[chooser] pages = \"shadow\" with mode = \"off\": there is no chooser to put a page to");
                }
                match live {
                    None => None,
                    Some(live) => {
                        let base_url = c.base_url.unwrap_or_else(|| "https://api.typesafe.ai".to_string());
                        url::Url::parse(&base_url).with_context(|| format!("[chooser] base_url {base_url:?} is no address"))?;
                        let api_key = get(&c.key_env).filter(|v| !v.trim().is_empty()).with_context(|| format!("[chooser] {} is not set", c.key_env))?;
                        let confidence = c.confidence.unwrap_or(0.6);
                        if !(0.0..=1.0).contains(&confidence) {
                            bail!("[chooser] confidence = {confidence}; it is a share, from 0 to 1");
                        }
                        let timeout = Duration::from_millis(c.timeout_ms.unwrap_or(1000));
                        if timeout.is_zero() {
                            bail!("[chooser] timeout_ms = 0 would fail every question at once");
                        }
                        if timeout > Duration::from_secs(5) {
                            bail!("[chooser] timeout_ms is more than 5000: a run waits this long before its first model call");
                        }
                        if !base_url.starts_with("https://") {
                            bail!("[chooser] base_url {base_url:?} is not https; the key goes with every question");
                        }
                        let price_input = c.price_input.unwrap_or(0.042);
                        if !price_input.is_finite() || price_input < 0.0 {
                            bail!("[chooser] price_input = {price_input}; it is a price, zero or more");
                        }
                        Some(ChooserSpec {
                            live,
                            pages,
                            base_url,
                            api_key,
                            model: c.model.unwrap_or_else(|| "jev-latest".to_string()),
                            confidence,
                            timeout,
                            price_input,
                            describe: c.describe,
                        })
                    }
                }
            }
        };
        let roles =
            file.role.into_iter().map(|(name, r)| (name, RoleSpec { default: r.default, fallback: r.fallback, choose_from: r.choose_from })).collect();
        Ok(Self { targets, tiers: file.tier, roles, limits, chooser })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::llm::route::{Role, Routes};

    const TWO: &str = r#"
[limits]
retries = 1
first_byte_secs = 5

[[target]]
name = "m3"
base_url = "https://api.minimax.io/v1"
key_env = "LLM_API_KEY"
model = "minimax-m3"
can = ["tools", "images"]
price = { input = 0.3, cached = 0.03, output = 1.2 }

[[target]]
name = "muse"
base_url = "https://api.meta.ai/v1"
key_env = "META_API_KEY"
model = "muse-spark-1.1"
can = ["tools"]
price = { input = 1.25, cached = 0.15, output = 4.25 }

[tier]
cheap = ["muse", "m3"]
standard = ["m3", "muse"]

[role.main]
default = "standard"

[role.title]
default = "cheap"
fallback = "standard"

[role.photo]
default = "cheap"
"#;

    fn keys(name: &str) -> Option<String> {
        match name {
            "LLM_API_KEY" => Some("mk".into()),
            "META_API_KEY" => Some("fk".into()),
            _ => None,
        }
    }

    #[test]
    fn a_file_is_read_into_targets_tiers_roles_and_limits() {
        let layout = Layout::parse(TWO, &keys).unwrap();

        assert_eq!(layout.targets.len(), 2);
        assert_eq!((layout.targets[1].name.as_str(), layout.targets[1].api_key.as_str(), layout.targets[1].can.clone()), ("muse", "fk", vec![Can::Tools]));
        assert!((layout.targets[1].price.output - 4.25).abs() < 1e-9);
        assert_eq!(layout.limits.retries, 1);
        assert_eq!(layout.limits.first_byte, Duration::from_secs(5));
        assert_eq!(layout.limits.answer, crate::llm::Limits::default().answer, "what the file leaves out keeps its default");
    }

    #[test]
    fn a_role_is_routed_through_its_tier_then_its_fallback_and_only_to_targets_that_can_serve_it() {
        let routes = Routes::from_layout(&Layout::parse(TWO, &keys).unwrap()).unwrap();
        let names = |role| routes.of(role).iter().map(|h| (h.target.name.clone(), h.tier.clone(), h.picked)).collect::<Vec<_>>();

        assert_eq!(names(Role::Main), vec![("m3".into(), "standard".into(), "default"), ("muse".into(), "standard".into(), "default")]);
        assert_eq!(
            names(Role::Title),
            vec![("muse".into(), "cheap".into(), "default"), ("m3".into(), "cheap".into(), "default")],
            "the fallback tier adds nothing the default tier already holds",
        );
        assert_eq!(names(Role::Flight), names(Role::Main), "a role the file does not name uses main's");
        assert_eq!(names(Role::Shop), names(Role::Main), "and so does the shop desk");
        assert_eq!(names(Role::Photo), vec![("m3".into(), "cheap".into(), "default")], "muse cannot take a picture, so photo skips it");
    }

    #[test]
    fn what_is_wrong_with_a_file_is_said_at_start_up() {
        let broken = |from: &str, to: &str| {
            let text = TWO.replace(from, to);
            let layout = match Layout::parse(&text, &keys) {
                Ok(layout) => layout,
                Err(e) => return e.to_string(),
            };
            Routes::from_layout(&layout).err().map(|e| e.to_string()).unwrap_or_default()
        };

        assert!(broken("key_env = \"META_API_KEY\"", "key_env = \"NO_SUCH_KEY\"").contains("NO_SUCH_KEY"));
        assert!(broken("standard = [\"m3\", \"muse\"]", "standard = [\"m3\", \"moose\"]").contains("moose"));
        assert!(broken("default = \"standard\"", "default = \"premium\"").contains("premium"));
        assert!(broken("[role.main]", "[role.mian]").contains("mian"));
        assert!(broken("model = \"muse-spark-1.1\"", "model = \"muse-spark-1.1\"\napi = \"responses\"").contains("responses"));
        assert!(broken("retries = 1", "retrys = 1").contains("retrys"), "a misspelt key is not silently ignored");
        assert!(broken("first_byte_secs = 5", "first_byte_secs = 0").contains("first_byte_secs"), "a limit of nothing fails every call");
        assert!(broken("https://api.meta.ai/v1", "api.meta.ai").contains("muse"), "an address that is not one is said at start-up, not at the first call");
        // photo needs images; a tier of muse alone cannot serve it.
        assert!(broken("cheap = [\"muse\", \"m3\"]", "cheap = [\"muse\"]").contains("photo"));
        assert!(broken("[role.main]\ndefault = \"standard\"", "").contains("main"), "main is the one role a file must name");
    }

    #[test]
    fn the_example_file_an_operator_copies_is_one_this_reads() {
        let text = include_str!("../../../../deploy/llm.example.toml");
        let layout = Layout::parse(text, &|_: &str| Some("k".to_string())).unwrap();
        Routes::from_layout(&layout).unwrap();
        assert_eq!(layout.limits, crate::llm::Limits::default(), "the example's limits are the defaults it says they are");
    }

    const CHOSEN: &str = r#"
[chooser]
mode = "shadow"
key_env = "JEV_API_KEY"
confidence = 0.7

[chooser.describe]
cheap = "A short or simple request."
standard = "Several tool calls, a comparison or a plan."

[role.main]
default = "standard"
choose_from = ["cheap", "standard"]
"#;

    fn chosen(extra: &str) -> String {
        TWO.replace("[role.main]\ndefault = \"standard\"\n", "") + CHOSEN + extra
    }

    fn keys_with_jev(name: &str) -> Option<String> {
        if name == "JEV_API_KEY" { Some("jk".into()) } else { keys(name) }
    }

    #[test]
    fn a_chooser_is_read_with_its_defaults_and_what_each_tier_is_for() {
        let layout = Layout::parse(&chosen(""), &keys_with_jev).unwrap();
        let chooser = layout.chooser.expect("the file names a chooser");

        assert!(!chooser.live, "shadow only records");
        assert!(!chooser.pages, "pages are put to it only where the file says so");
        assert_eq!((chooser.api_key.as_str(), chooser.base_url.as_str(), chooser.model.as_str()), ("jk", "https://api.typesafe.ai", "jev-latest"));
        assert!((chooser.confidence - 0.7).abs() < 1e-9);
        assert_eq!(chooser.timeout, Duration::from_millis(1000));
        assert!((chooser.price_input - 0.042).abs() < 1e-9);
        assert_eq!(chooser.describe["cheap"], "A short or simple request.");
        assert_eq!(layout.roles["main"].choose_from, vec!["cheap".to_string(), "standard".to_string()]);
        assert!(layout.roles["title"].choose_from.is_empty());
    }

    #[test]
    fn pages_are_put_to_the_chooser_where_the_file_says_shadow_and_nowhere_else() {
        let with = |pages: &str| Layout::parse(&chosen("").replace("mode = \"shadow\"", &format!("mode = \"shadow\"\npages = \"{pages}\"")), &keys_with_jev);
        assert!(with("shadow").unwrap().chooser.unwrap().pages);
        assert!(!with("off").unwrap().chooser.unwrap().pages);
        // Acting on the answer is not built: asking for it is a mistake
        // said at start-up, not a setting quietly taken for shadow.
        let on = format!("{:#}", with("on").unwrap_err());
        assert!(on.contains("only judged in shadow"), "{on}");
        assert!(format!("{:#}", with("yes").unwrap_err()).contains("off or shadow"));
        // And with the chooser off there is nobody to ask.
        let off = chosen("").replace("mode = \"shadow\"", "mode = \"off\"\npages = \"shadow\"");
        assert!(format!("{:#}", Layout::parse(&off, &keys_with_jev).unwrap_err()).contains("no chooser"));
    }

    #[test]
    fn a_chooser_that_is_off_is_no_chooser_and_needs_no_key() {
        let text = chosen("").replace("mode = \"shadow\"", "mode = \"off\"").replace("JEV_API_KEY", "NO_SUCH_KEY");
        assert!(Layout::parse(&text, &keys_with_jev).unwrap().chooser.is_none());
        assert!(Layout::parse(TWO, &keys).unwrap().chooser.is_none(), "nor is a file that never mentions one");
    }

    #[test]
    fn what_is_wrong_with_a_chooser_is_said_at_start_up() {
        let broken = |from: &str, to: &str| Layout::parse(&chosen("").replace(from, to), &keys_with_jev).err().map(|e| format!("{e:#}")).unwrap_or_default();

        assert!(broken("mode = \"shadow\"", "mode = \"maybe\"").contains("maybe"));
        assert!(broken("key_env = \"JEV_API_KEY\"", "key_env = \"NO_SUCH_KEY\"").contains("NO_SUCH_KEY"));
        assert!(broken("confidence = 0.7", "confidence = 1.7").contains("confidence"));
        assert!(broken("confidence = 0.7", "confidence = 0.7\ntimeout_ms = 0").contains("timeout_ms"));
        assert!(broken("confidence = 0.7", "confidence = 0.7\nbase_url = \"typesafe\"").contains("base_url"));
        assert!(broken("confidence = 0.7", "confidence = 0.7\ntimeout_ms = 60000").contains("timeout_ms"));
        assert!(broken("confidence = 0.7", "confidence = 0.7\nbase_url = \"http://jev.example\"").contains("https"));
        assert!(broken("confidence = 0.7", "confidence = 0.7\nprice_input = -1.0").contains("price_input"));
        assert!(broken("mode = \"shadow\"", "mode = \"on\"").is_empty(), "on is a mode");
    }

    #[test]
    fn a_chosen_tier_is_tried_first_then_the_default_then_the_fallback() {
        let text = chosen("").replace("choose_from = [\"cheap\", \"standard\"]", "choose_from = [\"cheap\", \"standard\"]\nfallback = \"standard\"");
        let routes = Routes::from_layout(&Layout::parse(&text, &keys_with_jev).unwrap()).unwrap();
        let names = |hops: &[crate::llm::route::Hop]| hops.iter().map(|h| (h.target.name.clone(), h.tier.clone(), h.picked)).collect::<Vec<_>>();

        assert_eq!(routes.choices(Role::Main), vec!["cheap".to_string(), "standard".to_string()]);
        assert_eq!(routes.choices(Role::Flight), routes.choices(Role::Main), "the flight desk uses main's when the file does not name it");
        assert!(routes.choices(Role::Title).is_empty() && routes.choices(Role::WrapUp).is_empty(), "nothing else is chosen for");
        assert!(routes.choices(Role::Shop).is_empty(), "the shop desk inherits main's tier and not its choice");
        assert_eq!(routes.default_tier(Role::Main), "standard");

        assert_eq!(
            names(routes.of_tier(Role::Main, "cheap").unwrap()),
            vec![("muse".into(), "cheap".into(), "jev"), ("m3".into(), "cheap".into(), "jev")],
            "the default tier adds nothing the chosen one already holds",
        );
        assert_eq!(names(routes.of_tier(Role::Main, "standard").unwrap())[0], ("m3".into(), "standard".into(), "jev"));
        assert!(routes.of_tier(Role::Main, "strong").is_none());
        assert!(routes.of_tier(Role::Title, "cheap").is_none());
    }

    #[test]
    fn what_is_wrong_with_a_choice_is_said_at_start_up() {
        let broken = |from: &str, to: &str| {
            let layout = Layout::parse(&chosen("").replace(from, to), &keys_with_jev).unwrap();
            Routes::from_layout(&layout).err().map(|e| format!("{e:#}")).unwrap_or_default()
        };

        assert!(broken("choose_from = [\"cheap\", \"standard\"]", "choose_from = [\"cheap\", \"strong\"]").contains("strong"));
        assert!(broken("choose_from = [\"cheap\", \"standard\"]", "choose_from = [\"cheap\"]").contains("two"));
        assert!(broken("choose_from = [\"cheap\", \"standard\"]", "choose_from = [\"cheap\", \"cheap\"]").contains("two"), "the same tier twice is one tier");
        assert!(broken("choose_from = [\"cheap\", \"standard\"]\n", "").contains("choose_from"), "a chooser with nothing to choose is a mistake");
        assert!(broken("cheap = \"A short or simple request.\"", "cheap = \"A short or simple request.\"\nstrong = \"Hard.\"").contains("strong"), "a sentence about no tier");
        assert!(broken("cheap = \"A short or simple request.\"\n", "").contains("cheap"), "a tier the chooser may pick must be described");
        assert!(
            broken("[role.title]\ndefault = \"cheap\"", "[role.title]\ndefault = \"cheap\"\nchoose_from = [\"cheap\", \"standard\"]").contains("title"),
            "only main and flight are chosen for",
        );
    }
}
