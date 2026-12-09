//! Asks Jev, TypeSafe's decision model, which tier a run should go to.
//!
//! One question, one try, a short limit. Whatever goes wrong, the answer
//! is "the role's own tier", with the reason written down.

use super::config::ChooserSpec;
use super::route::Role;
use rig::completion::CompletionRequest;
use serde::Deserialize;
use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

/// The most of the message itself that is sent.
const MESSAGE_CHARS: usize = 4000;
/// How many earlier turns go with it, and how much of each.
const EARLIER_TURNS: usize = 4;
const EARLIER_CHARS: usize = 400;

pub struct Chooser {
    http: reqwest::Client,
    url: String,
    key: String,
    model: String,
    /// Whether a run goes where this says, or the answer is only kept.
    pub live: bool,
    /// Whether pages are put to it as well; see `ChooserSpec::pages`.
    pub pages: bool,
    confidence: f64,
    timeout: Duration,
    price_input: f64,
    describe: BTreeMap<String, String>,
}

/// What came of one question.
#[derive(Debug, Clone, PartialEq)]
pub struct Asked {
    /// The tier picked, when one of those offered was.
    pub tier: Option<String>,
    pub confidence: Option<f64>,
    /// Every tier's probability, as JSON.
    pub scores: Option<String>,
    /// Why the answer is not to be followed: `unsure`, `timeout`, `error`.
    pub reason: Option<&'static str>,
    pub took: Duration,
    pub input_tokens: u64,
    pub cost_usd: f64,
}

#[derive(Deserialize)]
struct Reply {
    answers: BTreeMap<String, Answer>,
    usage: Option<Used>,
}

#[derive(Deserialize)]
struct Answer {
    choice: Option<String>,
    confidence: Option<f64>,
    probabilities: Option<BTreeMap<String, f64>>,
}

#[derive(Deserialize)]
struct Used {
    #[serde(default)]
    input_tokens: u64,
}

impl Chooser {
    pub fn new(spec: &ChooserSpec) -> Arc<Self> {
        Arc::new(Self {
            http: reqwest::Client::new(),
            url: format!("{}/v1/systemone", spec.base_url.trim_end_matches('/')),
            key: spec.api_key.clone(),
            model: spec.model.clone(),
            live: spec.live,
            pages: spec.pages,
            confidence: spec.confidence,
            timeout: spec.timeout,
            price_input: spec.price_input,
            describe: spec.describe.clone(),
        })
    }

    /// A chooser at `base_url` that knows `cheap` and `standard`, wants
    /// 0.6, waits half a second, and is put pages too.
    #[cfg(test)]
    pub fn for_tests(base_url: &str, live: bool) -> Arc<Self> {
        Self::new(&Self::spec_for_tests(base_url, live))
    }

    #[cfg(test)]
    pub fn spec_for_tests(base_url: &str, live: bool) -> ChooserSpec {
        ChooserSpec {
            live,
            pages: true,
            base_url: base_url.to_string(),
            api_key: "jk".to_string(),
            model: "jev-latest".to_string(),
            confidence: 0.6,
            timeout: Duration::from_millis(500),
            price_input: 0.042,
            describe: [("cheap", "A short or simple request."), ("standard", "Several tool calls, a comparison or a plan.")]
                .into_iter()
                .map(|(tier, what)| (tier.to_string(), what.to_string()))
                .collect(),
        }
    }

    /// Asks which of `options` should serve `role`, given `state`. Never
    /// fails: what went wrong is the answer's `reason`.
    pub async fn ask(&self, role: Role, options: &[String], state: serde_json::Value) -> Asked {
        let criteria: serde_json::Map<String, serde_json::Value> =
            options.iter().map(|tier| (tier.clone(), serde_json::json!(self.describe.get(tier)))).collect();
        self.put("tier", instructions(role), criteria, state).await
    }

    /// Asks what kind of page `text` is: one of `PAGE_KINDS`. The text is
    /// all that is sent — not the address it was read at, which says what
    /// somebody was looking for. Never fails, as `ask` never does.
    pub async fn ask_page(&self, text: &str) -> Asked {
        let criteria: serde_json::Map<String, serde_json::Value> = PAGE_KINDS.iter().map(|(kind, what)| (kind.to_string(), serde_json::json!(what))).collect();
        self.put("page", PAGE_INSTRUCTIONS, criteria, serde_json::json!({ "text": cut(text, MESSAGE_CHARS) })).await
    }

    /// One question, `named`, whose answer is to be one of `criteria`'s
    /// keys.
    async fn put(&self, named: &str, instructions: &str, criteria: serde_json::Map<String, serde_json::Value>, state: serde_json::Value) -> Asked {
        let options: Vec<String> = criteria.keys().cloned().collect();
        let body = serde_json::json!({
            "model": self.model,
            "state": state,
            "questions": { named: { "type": "choice", "instructions": instructions, "criteria": criteria } },
        });
        let started = Instant::now();
        let sent = tokio::time::timeout(self.timeout, async {
            let response = self.http.post(&self.url).bearer_auth(&self.key).json(&body).send().await?.error_for_status()?;
            response.json::<Reply>().await
        })
        .await;
        let took = started.elapsed();
        let nothing = |reason| Asked { tier: None, confidence: None, scores: None, reason: Some(reason), took, input_tokens: 0, cost_usd: 0.0 };

        let reply = match sent {
            Err(_) => return nothing("timeout"),
            Ok(Err(e)) => {
                // `without_url`: the address is ours, but the habit of
                // keeping addresses out of logs is worth keeping.
                tracing::warn!(error = %e.without_url(), "the chooser could not be asked");
                return nothing("error");
            }
            Ok(Ok(reply)) => reply,
        };
        let input_tokens = reply.usage.map(|used| used.input_tokens).unwrap_or(0);
        let cost_usd = input_tokens as f64 * self.price_input / 1_000_000.0;
        let Some(answer) = reply.answers.get(named) else {
            return Asked { input_tokens, cost_usd, ..nothing("error") };
        };
        let tier = answer.choice.clone().filter(|tier| options.contains(tier));
        let reason = match (&tier, answer.confidence) {
            (None, _) => Some("error"),
            (Some(_), Some(confidence)) if confidence >= self.confidence => None,
            (Some(_), _) => Some("unsure"),
        };
        Asked {
            tier,
            confidence: answer.confidence,
            scores: answer.probabilities.as_ref().and_then(|scores| serde_json::to_string(scores).ok()),
            reason,
            took,
            input_tokens,
            cost_usd,
        }
    }
}

/// What a page can be, each with the sentence the chooser reads. `page`
/// is what `fetch_page` takes every page for that its own rules do not
/// know, and the other three are what such a page may be instead.
pub const PAGE_KINDS: [(&str, &str); 4] = [
    ("page", "The page that was asked for, however little of it there is: a product, a listing, an article, a shop's own information."),
    ("bot_check", "A check put in front of the page to see that its visitor is a person or a browser: a challenge, a captcha, a request to enable JavaScript or to wait while the browser is verified."),
    ("blocked", "The site's notice that it will not serve this visitor: access denied or blocked, an address or a country refused, too many requests."),
    ("gone", "A page saying that what was asked for is not there: not found, removed, or no longer sold."),
];

const PAGE_INSTRUCTIONS: &str =
    "This is the text a shopping assistant read from a web address it opened, title first. What was it given?";

fn instructions(role: Role) -> &'static str {
    match role {
        Role::Flight => "Scout's flight and trip desk is about to work on this brief, using tools. Which kind of model should do it?",
        _ => "Scout is a shopping and travel assistant that answers with tools. Which kind of model should answer this message?",
    }
}

/// What the chooser is shown of a request: who is asking, the prompt the
/// run was given, and a little of what came before. Never the preamble —
/// the profile is in it — and never a tool's result.
///
/// The prompt is not always the person's own words: a channel may have
/// put a note of Scout's around them, and the flight desk's is the brief
/// the main model wrote, which can repeat what it knows of the person.
pub fn state_of(role: Role, request: &CompletionRequest) -> serde_json::Value {
    use rig::completion::message::{AssistantContent, Message, UserContent};
    let mut said: Vec<(&'static str, String)> = Vec::new();
    for message in request.chat_history.iter() {
        let (from, text) = match message {
            Message::User { content } => {
                let parts: Vec<&str> = content.iter().filter_map(|part| if let UserContent::Text(t) = part { Some(t.text.as_str()) } else { None }).collect();
                ("user", parts.join("\n"))
            }
            Message::Assistant { content, .. } => {
                let parts: Vec<&str> = content.iter().filter_map(|part| if let AssistantContent::Text(t) = part { Some(t.text.as_str()) } else { None }).collect();
                ("scout", crate::text::strip_thinking(&parts.join("\n")).to_string())
            }
            Message::System { .. } => continue,
        };
        if !text.trim().is_empty() {
            said.push((from, text));
        }
    }
    let (earlier, message) = match said.iter().rposition(|(from, _)| *from == "user") {
        Some(at) => (&said[..at], said[at].1.as_str()),
        None => (&said[..], ""),
    };
    let from = earlier.len().saturating_sub(EARLIER_TURNS);
    let earlier: Vec<serde_json::Value> =
        earlier[from..].iter().map(|(from, text)| serde_json::json!({ "from": from, "text": cut(text, EARLIER_CHARS) })).collect();
    serde_json::json!({ "asked_of": role.as_str(), "message": cut(message, MESSAGE_CHARS), "earlier": earlier })
}

fn cut(text: &str, chars: usize) -> String {
    text.chars().take(chars).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use rig::completion::message::Message;
    use rig::completion::CompletionModel;
    use rig::OneOrMany;
    use wiremock::matchers::{header, method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    fn options() -> Vec<String> {
        vec!["cheap".to_string(), "standard".to_string()]
    }

    async fn jev(reply: ResponseTemplate) -> MockServer {
        let server = MockServer::start().await;
        Mock::given(method("POST")).and(path("/v1/systemone")).and(header("authorization", "Bearer jk")).respond_with(reply).mount(&server).await;
        server
    }

    fn picked(tier: &str, confidence: f64) -> ResponseTemplate {
        ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "model": "jev-1.14.0",
            "answers": { "tier": { "type": "choice", "choice": tier, "confidence": confidence, "probabilities": { tier: confidence } } },
            "usage": { "input_tokens": 400, "output_tokens": 30 },
        }))
    }

    #[tokio::test]
    async fn a_sure_answer_is_the_tier_with_its_score_and_its_cost() {
        let server = jev(picked("cheap", 0.9)).await;

        let asked = Chooser::for_tests(&server.uri(), true).ask(Role::Main, &options(), serde_json::json!({ "message": "hi" })).await;

        assert_eq!((asked.tier.as_deref(), asked.confidence, asked.reason), (Some("cheap"), Some(0.9), None));
        assert_eq!(asked.scores.as_deref(), Some(r#"{"cheap":0.9}"#));
        assert_eq!(asked.input_tokens, 400);
        assert!((asked.cost_usd - 0.0000168).abs() < 1e-9, "400 tokens at $0.042 a million");

        let sent: serde_json::Value = server.received_requests().await.unwrap()[0].body_json().unwrap();
        assert_eq!(sent["model"], "jev-latest");
        assert_eq!(sent["state"]["message"], "hi");
        assert_eq!(sent["questions"]["tier"]["type"], "choice");
        assert_eq!(sent["questions"]["tier"]["criteria"]["cheap"], "A short or simple request.");
        assert_eq!(sent["questions"]["tier"]["criteria"]["standard"], "Several tool calls, a comparison or a plan.");
    }

    fn said(question: &str, choice: &str, confidence: f64) -> ResponseTemplate {
        ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "model": "jev-1.14.0",
            "answers": { question: { "type": "choice", "choice": choice, "confidence": confidence, "probabilities": { choice: confidence } } },
            "usage": { "input_tokens": 120, "output_tokens": 30 },
        }))
    }

    #[tokio::test]
    async fn a_page_is_put_as_its_text_alone_and_answered_as_what_it_is() {
        // hornbach.nl's answer to a product page on 2026-12-08, as
        // fetch_page read it.
        let text = "Client Challenge JavaScript is disabled in your browser. Please enable JavaScript to proceed.";
        let server = jev(said("page", "bot_check", 0.93)).await;

        let asked = Chooser::for_tests(&server.uri(), false).ask_page(text).await;

        assert_eq!((asked.tier.as_deref(), asked.confidence, asked.reason), (Some("bot_check"), Some(0.93), None));
        let sent: serde_json::Value = server.received_requests().await.unwrap()[0].body_json().unwrap();
        // The text and nothing else: not where it was read, nor for whom.
        assert_eq!(sent["state"], serde_json::json!({ "text": text }));
        assert_eq!(sent["questions"]["page"]["type"], "choice");
        let criteria = sent["questions"]["page"]["criteria"].as_object().unwrap();
        assert_eq!(criteria.keys().map(String::as_str).collect::<Vec<_>>(), ["blocked", "bot_check", "gone", "page"]);
        assert!(criteria.values().all(|what| what.as_str().is_some_and(|what| !what.is_empty())));
        assert!(sent["questions"].get("tier").is_none(), "one question, and not the one about tiers");
    }

    #[tokio::test]
    async fn a_long_page_is_put_cut_and_an_answer_that_is_no_kind_of_page_is_an_error() {
        let server = jev(said("page", "cheap", 0.9)).await;
        let asked = Chooser::for_tests(&server.uri(), false).ask_page(&"é".repeat(MESSAGE_CHARS + 50)).await;
        assert_eq!((asked.tier, asked.reason), (None, Some("error")));
        let sent: serde_json::Value = server.received_requests().await.unwrap()[0].body_json().unwrap();
        assert_eq!(sent["state"]["text"].as_str().unwrap().chars().count(), MESSAGE_CHARS);
    }

    #[tokio::test]
    async fn an_answer_under_the_confidence_asked_for_is_unsure_and_still_says_what_it_was() {
        let server = jev(picked("cheap", 0.4)).await;
        let asked = Chooser::for_tests(&server.uri(), true).ask(Role::Main, &options(), serde_json::json!({})).await;
        assert_eq!((asked.tier.as_deref(), asked.reason), (Some("cheap"), Some("unsure")));
    }

    #[tokio::test]
    async fn a_slow_answer_a_refusal_and_a_tier_nobody_offered_each_say_why() {
        let slow = jev(picked("cheap", 0.9).set_delay(Duration::from_secs(2))).await;
        let asked = Chooser::for_tests(&slow.uri(), true).ask(Role::Main, &options(), serde_json::json!({})).await;
        assert_eq!((asked.tier, asked.reason), (None, Some("timeout")));
        assert!(asked.took < Duration::from_secs(1), "it did not wait the two seconds out");

        let down = jev(ResponseTemplate::new(529)).await;
        assert_eq!(Chooser::for_tests(&down.uri(), true).ask(Role::Main, &options(), serde_json::json!({})).await.reason, Some("error"));

        let odd = jev(picked("strong", 0.9)).await;
        let asked = Chooser::for_tests(&odd.uri(), true).ask(Role::Main, &options(), serde_json::json!({})).await;
        assert_eq!((asked.tier, asked.reason, asked.input_tokens), (None, Some("error"), 400));
    }

    #[test]
    fn the_chooser_is_shown_the_message_and_a_little_before_it_and_never_the_preamble() {
        let mut request = rig::test_utils::MockCompletionModel::default().completion_request("unused").build();
        request.preamble = Some("PROFILE: lives at 1 Secret Street".to_string());
        let long = "x".repeat(900);
        request.chat_history = OneOrMany::many(vec![
            Message::user("one"),
            Message::assistant("two"),
            Message::user("three"),
            Message::assistant("four"),
            Message::user(long.as_str()),
            Message::assistant("<think>hidden</think>six"),
            Message::user("the cheapest flight to Lisbon?"),
        ])
        .unwrap();

        let state = state_of(Role::Flight, &request);

        assert_eq!(state["asked_of"], "flight");
        assert_eq!(state["message"], "the cheapest flight to Lisbon?");
        let earlier = state["earlier"].as_array().unwrap();
        assert_eq!(earlier.len(), 4, "the four turns before it, and no more");
        assert_eq!((earlier[0]["from"].as_str(), earlier[0]["text"].as_str()), (Some("user"), Some("three")));
        assert_eq!(earlier[2]["text"].as_str().unwrap().len(), 400, "a long turn is cut");
        assert_eq!((earlier[3]["from"].as_str(), earlier[3]["text"].as_str().map(str::trim)), (Some("scout"), Some("six")));
        assert!(!state.to_string().contains("Secret"), "the preamble holds the profile and is not sent");
    }
}
