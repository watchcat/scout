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
}

/// The whole file, read. Plain data: `Routes::from_layout` is what builds
/// clients from it and checks that it hangs together.
#[derive(Debug, Clone, PartialEq)]
pub struct Layout {
    pub targets: Vec<TargetSpec>,
    pub tiers: BTreeMap<String, Vec<String>>,
    pub roles: BTreeMap<String, RoleSpec>,
    pub limits: Limits,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct FileToml {
    #[serde(default)]
    limits: LimitsToml,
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
        let roles = file.role.into_iter().map(|(name, r)| (name, RoleSpec { default: r.default, fallback: r.fallback })).collect();
        Ok(Self { targets, tiers: file.tier, roles, limits })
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
}
