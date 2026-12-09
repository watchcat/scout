//! Every model call Scout makes goes through here.
//!
//! An agent is built on `GatewayModel`, which walks the targets of the
//! caller's role, and writes down each one it tried. Nothing outside this
//! module knows which provider answered.

mod answers;
mod backend;
mod breaker;
mod chooser;
mod config;
mod failure;
mod gateway;
mod record;
mod route;
mod target;

pub(crate) use config::Layout;
#[cfg(test)]
pub(crate) use chooser::PAGE_KINDS;
pub(crate) use gateway::{Ctx, Gateway, GatewayModel};
pub(crate) use route::{Role, Routes};

use std::time::Duration;

/// The gateway's numbers. Starting values, none of them measured.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Limits {
    /// More tries on one target after its first, for a failure worth one.
    pub retries: usize,
    /// How long a stream may take to say its first chunk.
    pub first_byte: Duration,
    /// How long a whole, non-streamed answer may take.
    pub answer: Duration,
    /// Failures in a row that open a target's breaker.
    pub breaker_after: u32,
    /// How long a breaker stays open the first time.
    pub breaker_open: Duration,
    /// The most a breaker's wait doubles to.
    pub breaker_max: Duration,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            retries: 2,
            first_byte: Duration::from_secs(20),
            answer: Duration::from_secs(120),
            breaker_after: 3,
            breaker_open: Duration::from_secs(30),
            breaker_max: Duration::from_secs(300),
        }
    }
}

impl Limits {
    /// For the routes today's variables describe, where a role has one
    /// target and a call that gives up on it has nowhere to go. The wait
    /// for a stream's first chunk is set past the run's own 90 s stall
    /// guard, so a slow first answer ends as it always has — the guard,
    /// then the write-up from what was gathered — and not as an error.
    pub fn legacy() -> Self {
        Self { first_byte: Duration::from_secs(120), ..Self::default() }
    }
}

#[cfg(test)]
impl Limits {
    /// The same policy, with waits a test can sit through.
    pub fn for_tests() -> Self {
        Self { first_byte: Duration::from_millis(200), answer: Duration::from_millis(200), ..Self::default() }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn nothing_outside_this_module_builds_a_provider_client() {
        // A client built elsewhere is a model call the gateway never sees:
        // no row, no retry, no second target.
        for (name, src) in [
            ("agent.rs", include_str!("../agent.rs")),
            ("core.rs", include_str!("../core.rs")),
            ("run.rs", include_str!("../run.rs")),
            ("flights.rs", include_str!("../flights.rs")),
            ("specialist.rs", include_str!("../specialist.rs")),
            ("vision.rs", include_str!("../vision.rs")),
            ("inbox.rs", include_str!("../inbox.rs")),
            ("measure.rs", include_str!("../measure.rs")),
            ("watch.rs", include_str!("../watch.rs")),
            ("tools/delivery.rs", include_str!("../tools/delivery.rs")),
        ] {
            let src = &src[..src.find("#[cfg(test)]").unwrap_or(src.len())];
            for forbidden in ["CompletionsClient", "providers::openai", "llm_client("] {
                assert!(!src.contains(forbidden), "{name} reaches a provider past the gateway: {forbidden}");
            }
        }
    }
}
