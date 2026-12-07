//! Who is asking, and which targets that role may be sent to.

use super::target::{Can, Price, Target};
use std::collections::HashMap;
use std::sync::Arc;

/// Who is asking the model. The side calls keep the names `/metrics` has
/// always counted them under.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Role {
    Main,
    Flight,
    /// The shop desk's nested runs, one a page: tools, on a page a shop
    /// wrote. Never chosen for; `main`'s tier where the file names none.
    Shop,
    WrapUp,
    Title,
    Continuation,
    Extract,
    Photo,
    Page,
    Delivery,
}

impl Role {
    pub const ALL: [Role; 10] =
        [Role::Main, Role::Flight, Role::Shop, Role::WrapUp, Role::Title, Role::Continuation, Role::Extract, Role::Photo, Role::Page, Role::Delivery];

    pub fn as_str(self) -> &'static str {
        match self {
            Role::Main => "main",
            Role::Flight => "flight",
            Role::Shop => "shop",
            Role::WrapUp => "wrap_up",
            Role::Title => "title",
            Role::Continuation => "continuation",
            Role::Extract => "extract",
            Role::Photo => "photo",
            Role::Page => "page",
            Role::Delivery => "delivery",
        }
    }

    pub fn named(name: &str) -> Option<Role> {
        Role::ALL.into_iter().find(|role| role.as_str() == name)
    }

    /// A tool-less, one-question call, as against an agent's turn.
    pub fn is_side(self) -> bool {
        !matches!(self, Role::Main | Role::Flight | Role::Shop | Role::WrapUp)
    }

    /// What a target must be able to do to serve this role. In the code
    /// and not the config file: the code is what calls tools and sends
    /// pictures.
    pub fn needs(self) -> &'static [Can] {
        match self {
            Role::Main | Role::Flight | Role::Shop => &[Can::Tools],
            Role::Photo | Role::Page => &[Can::Images],
            _ => &[],
        }
    }

    /// Whether a chooser may be asked which tier this role goes to: the
    /// two that run tools on a person's question. A side call's tier is
    /// fixed.
    pub fn chosen(self) -> bool {
        matches!(self, Role::Main | Role::Flight)
    }
}

/// One stop on a role's way: a target, the tier it came from, and how
/// that tier was picked — `default`, `fallback` or `fixed`.
#[derive(Clone)]
pub struct Hop {
    pub target: Arc<Target>,
    pub tier: String,
    pub picked: &'static str,
}

/// Every role's targets, in the order they are tried — and, for a role a
/// chooser may be asked about, the order under each tier it may pick.
pub struct Routes {
    by_role: HashMap<Role, Vec<Hop>>,
    chosen: HashMap<(Role, String), Vec<Hop>>,
}

impl Routes {
    pub fn new(by_role: HashMap<Role, Vec<Hop>>) -> Self {
        Self { by_role, chosen: HashMap::new() }
    }

    /// The same, with the hops of each tier a role may be chosen for.
    pub fn choosing(by_role: HashMap<Role, Vec<Hop>>, chosen: HashMap<(Role, String), Vec<Hop>>) -> Self {
        Self { by_role, chosen }
    }

    /// The tiers a chooser may send `role` to, by name. Empty for a role
    /// that is never chosen for.
    pub fn choices(&self, role: Role) -> Vec<String> {
        let mut tiers: Vec<String> = self.chosen.keys().filter(|(r, _)| *r == role).map(|(_, tier)| tier.clone()).collect();
        tiers.sort();
        tiers
    }

    /// `role`'s targets when `tier` was chosen for it.
    pub fn of_tier(&self, role: Role, tier: &str) -> Option<&[Hop]> {
        self.chosen.get(&(role, tier.to_string())).map(Vec::as_slice)
    }

    /// The tier `role` uses when nobody chooses.
    pub fn default_tier(&self, role: Role) -> &str {
        self.of(role).first().map(|hop| hop.tier.as_str()).unwrap_or("")
    }

    pub fn of(&self, role: Role) -> &[Hop] {
        self.by_role.get(&role).map(Vec::as_slice).unwrap_or(&[])
    }

    /// One target for every role: a tool run outside Scout, and the tests.
    pub fn single(base_url: &str, api_key: &str, model: &str) -> anyhow::Result<Self> {
        let target = Arc::new(Target::chat(model, base_url, api_key, model, &[Can::Tools, Can::Images], Price::default())?);
        Ok(Self::new(Role::ALL.into_iter().map(|role| (role, vec![fixed(&target)])).collect()))
    }

    /// The routes today's variables describe: `LLM_*` for the agents,
    /// `FLIGHT_MODEL` for the flight desk, `SIDE_LLM_*` for the side
    /// calls. No prices are known here, so every cost is zero.
    pub fn legacy(cfg: &crate::config::Config) -> anyhow::Result<Self> {
        let all = [Can::Tools, Can::Images];
        let main = Arc::new(Target::chat(&cfg.llm_model, &cfg.llm_base_url, &cfg.llm_api_key, &cfg.llm_model, &all, Price::default())?);
        let flight = if cfg.flight_model == cfg.llm_model {
            main.clone()
        } else {
            Arc::new(Target::chat(&cfg.flight_model, &cfg.llm_base_url, &cfg.llm_api_key, &cfg.flight_model, &all, Price::default())?)
        };
        let side = match &cfg.side_llm {
            Some(s) => Arc::new(Target::chat(&s.model, &s.base_url, &s.api_key, &s.model, &all, Price::default())?),
            None => main.clone(),
        };
        Ok(Self::new(
            Role::ALL
                .into_iter()
                .map(|role| {
                    let target = match role {
                        Role::Main | Role::WrapUp | Role::Shop => &main,
                        Role::Flight => &flight,
                        _ => &side,
                    };
                    (role, vec![fixed(target)])
                })
                .collect(),
        ))
    }

    /// The routes a file describes, or what is wrong with it. Everything a
    /// run could trip over later is refused here, at start-up: a name
    /// that points at nothing, and a tier that cannot serve a role that
    /// reaches it.
    pub fn from_layout(layout: &super::Layout) -> anyhow::Result<Self> {
        use anyhow::{bail, Context};
        let mut targets: HashMap<&str, Arc<Target>> = HashMap::new();
        for spec in &layout.targets {
            let target = Target::chat(&spec.name, &spec.base_url, &spec.api_key, &spec.model, &spec.can, spec.price)?;
            if targets.insert(spec.name.as_str(), Arc::new(target)).is_some() {
                bail!("two targets are named {}", spec.name);
            }
        }
        for (tier, names) in &layout.tiers {
            if names.is_empty() {
                bail!("tier {tier} names no target");
            }
            if let Some(unknown) = names.iter().find(|name| !targets.contains_key(name.as_str())) {
                bail!("tier {tier} names {unknown}, which is no target");
            }
        }
        if let Some(unknown) = layout.roles.keys().find(|name| Role::named(name).is_none()) {
            bail!("[role.{unknown}] is no role; the roles are {}", Role::ALL.map(Role::as_str).join(", "));
        }
        let main = layout.roles.get("main").context("the file has no [role.main], which every unnamed role uses")?;

        // One role's way through some tiers, in order: every target of
        // each that can serve the role, none of them twice.
        let through = |role: Role, tiers: &[(&String, &'static str)]| -> anyhow::Result<Vec<Hop>> {
            let mut hops: Vec<Hop> = Vec::new();
            for (tier, picked) in tiers {
                let names = layout.tiers.get(*tier).with_context(|| format!("role {} uses tier {tier}, which is no tier", role.as_str()))?;
                let able: Vec<&Arc<Target>> =
                    names.iter().map(|name| &targets[name.as_str()]).filter(|t| role.needs().iter().all(|need| t.can(*need))).collect();
                if able.is_empty() {
                    bail!("tier {tier} holds no target that can serve {} (it needs {:?})", role.as_str(), role.needs());
                }
                for target in able {
                    if !hops.iter().any(|hop| Arc::ptr_eq(&hop.target, target)) {
                        hops.push(Hop { target: target.clone(), tier: (*tier).clone(), picked });
                    }
                }
            }
            Ok(hops)
        };

        let mut by_role = HashMap::new();
        let mut chosen = HashMap::new();
        for role in Role::ALL {
            let named = layout.roles.get(role.as_str());
            let spec = named.unwrap_or(main);
            let mut usual: Vec<(&String, &'static str)> = vec![(&spec.default, "default")];
            usual.extend(spec.fallback.iter().map(|tier| (tier, "fallback")));
            by_role.insert(role, through(role, &usual)?);

            if !role.chosen() {
                // An unnamed side call inherits main's table, its
                // `choose_from` included, and is simply never asked about.
                if named.is_some_and(|spec| !spec.choose_from.is_empty()) {
                    bail!("[role.{}] has choose_from, and only main and flight are chosen for", role.as_str());
                }
                continue;
            }
            if spec.choose_from.is_empty() {
                continue;
            }
            let distinct: std::collections::BTreeSet<&String> = spec.choose_from.iter().collect();
            if distinct.len() < 2 {
                bail!("role {} may be chosen one tier; a choice takes two or more", role.as_str());
            }
            for tier in &spec.choose_from {
                if layout.chooser.as_ref().is_some_and(|chooser| !chooser.describe.contains_key(tier)) {
                    bail!("[chooser.describe] says nothing of tier {tier}, which {} may be sent to", role.as_str());
                }
                let mut way: Vec<(&String, &'static str)> = vec![(tier, "jev")];
                way.extend(usual.iter().copied());
                chosen.insert((role, tier.clone()), through(role, &way)?);
            }
        }
        if let Some(chooser) = &layout.chooser {
            if chosen.is_empty() {
                bail!("the file has a [chooser] and no role has a choose_from: nothing would ever be asked");
            }
            if let Some(unknown) = chooser.describe.keys().find(|tier| !layout.tiers.contains_key(*tier)) {
                bail!("[chooser.describe] describes {unknown}, which is no tier");
            }
        }
        Ok(Self::choosing(by_role, chosen))
    }
}

fn fixed(target: &Arc<Target>) -> Hop {
    Hop { target: target.clone(), tier: "legacy".to_string(), picked: "fixed" }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cfg() -> crate::config::Config {
        let dir = tempfile::tempdir().unwrap();
        crate::config::Config::for_test(dir.path().join("r.duckdb").to_str().unwrap())
    }

    #[test]
    fn every_side_call_name_is_a_role() {
        use crate::agent::*;
        for call in [SIDE_TITLE, SIDE_CONTINUATION, SIDE_EXTRACT, SIDE_PHOTO, SIDE_PAGE, SIDE_DELIVERY] {
            let role = Role::named(call).unwrap_or_else(|| panic!("{call} names no role"));
            assert!(role.is_side());
            assert_eq!(role.as_str(), call);
        }
        assert!(!Role::Main.is_side() && !Role::Flight.is_side() && !Role::WrapUp.is_side() && !Role::Shop.is_side());
        assert!(!Role::Shop.chosen(), "a page's run is not a person's question: nobody is asked which tier");
        assert_eq!(Role::Shop.needs(), &[Can::Tools]);
        assert_eq!(Role::named("shop"), Some(Role::Shop));
    }

    #[test]
    fn todays_variables_give_every_role_one_target() {
        let mut cfg = cfg();
        cfg.llm_model = "main-model".into();
        cfg.flight_model = "flight-model".into();
        cfg.side_llm = Some(crate::config::SideLlm { api_key: "sk".into(), base_url: "https://other.example/v1".into(), model: "side-model".into() });

        let routes = Routes::legacy(&cfg).unwrap();

        let model_of = |role| {
            let hops = routes.of(role);
            assert_eq!(hops.len(), 1, "{role:?}");
            assert_eq!((hops[0].tier.as_str(), hops[0].picked), ("legacy", "fixed"));
            (hops[0].target.model.clone(), hops[0].target.provider.clone())
        };
        assert_eq!(model_of(Role::Main).0, "main-model");
        assert_eq!(model_of(Role::WrapUp).0, "main-model");
        assert_eq!(model_of(Role::Flight).0, "flight-model");
        assert_eq!(model_of(Role::Shop).0, "main-model", "the shop desk has no variable of its own");
        assert_eq!(model_of(Role::Title), ("side-model".to_string(), "other.example".to_string()));
        assert_eq!(model_of(Role::Delivery).0, "side-model");
    }

    #[test]
    fn with_no_side_model_the_side_calls_share_the_main_target() {
        let routes = Routes::legacy(&cfg()).unwrap();
        assert!(std::sync::Arc::ptr_eq(&routes.of(Role::Main)[0].target, &routes.of(Role::Title)[0].target));
        assert!(std::sync::Arc::ptr_eq(&routes.of(Role::Main)[0].target, &routes.of(Role::Flight)[0].target));
    }
}
