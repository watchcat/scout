//! The browser pod's sessions, as Scout asks for them.
//!
//! Open a session on one page of one shop, act in it, close it: `POST
//! /sessions`, `POST /sessions/{id}/act`, `DELETE /sessions/{id}`.
//! Everything the pod answers is untrusted, as a rendered page is: its
//! length is capped, the sentence of a failed call is kept short and on
//! one line, and a session name is only used in a path when it is a name.
//! A step's own text is as long as the cap lets it be: whoever shows a
//! step to a model cuts it (`shops::held`).

use std::time::Duration;

/// The most of the pod's answer that is read. An outline is 6,000
/// characters, so this is roomy; without a cap a page that took its Chrome
/// over could make the answer as long as Scout has memory.
const MAX_SESSION_ANSWER: usize = 1024 * 1024;

/// How long Scout waits for the browser pod to take a connection. It is on
/// the same node, a hop away; one that takes longer is not there.
const REACH_THE_POD: Duration = Duration::from_secs(5);

/// How long one call to the pod may take. Opening may wait for a place for
/// as long as a session lasts, 180 seconds, so this is roomier than that.
const WHOLE_CALL: Duration = Duration::from_secs(200);

/// How long a close may take. A close says nothing and fails nothing, so it
/// does not hold its caller for the whole of a call.
const CLOSE_CALL: Duration = Duration::from_secs(10);

/// The most of the pod's sentence for a failed call that is kept, and the
/// characters it may have: it ends up in Scout's own log, and a pod a page
/// has taken over could otherwise write whatever it liked there.
const MAX_POD_SENTENCE: usize = 300;

/// A page as a session shows it.
#[derive(Debug, Clone, PartialEq, serde::Deserialize)]
pub struct Outline {
    pub title: String,
    pub url: String,
    pub text: String,
    #[serde(default)]
    pub more: bool,
}

/// What opening a session, or one action in it, came to.
#[derive(Debug, Clone, PartialEq, serde::Deserialize)]
pub struct Step {
    pub page: Outline,
    #[serde(default)]
    pub refused: Vec<String>,
    #[serde(default)]
    pub notes: Vec<String>,
    pub actions_left: u32,
    pub seconds_left: u64,
    #[serde(default)]
    pub ended: Option<String>,
}

/// What a session does to the page it has open. Serialises to exactly the
/// JSON `scout_browser::drive::Action` reads.
#[derive(Debug, Clone, PartialEq, serde::Serialize)]
#[serde(tag = "do", rename_all = "lowercase")]
pub enum Action {
    Read { more: bool },
    Click { n: u32 },
    Type { n: u32, text: String, enter: bool },
    Select { n: u32, option: String },
    Back,
}

#[derive(Debug, Clone, PartialEq, thiserror::Error)]
pub enum SessionError {
    /// 422: a rule stands in the way of opening that address at all.
    #[error("{0}")]
    Refused(String),
    /// 503: every place stayed taken.
    #[error("{0}")]
    Full(String),
    /// 410 or 404: the session is over (or was never there). The String is
    /// the body's "ended" when present, else its "error".
    #[error("the session has ended: {0}")]
    Ended(String),
    /// 502, any other status, a transport error, an answer that cannot be
    /// read, an answer over the cap, a session name that is not a name.
    #[error("the browser pod failed: {0}")]
    Failed(String),
}

/// The browser pod's sessions. Cheap to clone.
#[derive(Clone)]
pub struct Sessions {
    base: url::Url,
    client: reqwest::Client,
    cap: usize,
}

impl Sessions {
    /// `pod` is an address like `http://scout-browser:8091/`.
    pub fn at(pod: &url::Url) -> Result<Self, SessionError> {
        // `Url::join` replaces the last part when the base does not end in
        // a slash, so the base is made to end in one. A bare host already
        // does: parsing one gives a path of `/`.
        let mut base = pod.clone();
        if !base.path().ends_with('/') {
            let path = format!("{}/", base.path());
            base.set_path(&path);
        }
        // The pod is on the cluster's private addresses and no guard holds
        // this client, so it follows no redirect and goes through no proxy
        // from the environment: a redirect it followed would take Scout's
        // own requests wherever a taken-over pod pointed them.
        let client = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .no_proxy()
            .connect_timeout(REACH_THE_POD)
            .timeout(WHOLE_CALL)
            .build()
            .map_err(|e| SessionError::Failed(e.to_string()))?;
        Ok(Self { base, client, cap: MAX_SESSION_ANSWER })
    }

    /// POST {pod}/sessions {"url": url}. Returns the session's name and its first step.
    pub async fn open(&self, url: &str) -> Result<(String, Step), SessionError> {
        let sessions = self.base.join("sessions").map_err(|e| SessionError::Failed(format!("the browser pod's address: {e}")))?;
        let asked = self.client.post(sessions).json(&serde_json::json!({ "url": url }));
        let mut answer = asked.send().await.map_err(|e| SessionError::Failed(format!("the browser pod could not be asked: {e}")))?;
        let status = answer.status();
        let body = self.body(&mut answer).await?;
        if status == reqwest::StatusCode::OK {
            let opened: Opened = serde_json::from_slice(&body).map_err(|e| unreadable(&e))?;
            // The name is used in a path afterwards, so only a name is one.
            if !is_name(&opened.session) {
                return Err(SessionError::Failed("the browser pod named a session that is not a name".to_string()));
            }
            return Ok((opened.session, opened.step));
        }
        Err(failed(status, &body))
    }

    /// POST {pod}/sessions/{session}/act with the action as JSON.
    pub async fn act(&self, session: &str, action: &Action) -> Result<Step, SessionError> {
        // Never sent: a name that is not one would make the path not the
        // session's, and there is no session it could be.
        if !is_name(session) {
            return Err(SessionError::Failed(format!("there is no session named {session:?}")));
        }
        let act = self.base.join(&format!("sessions/{session}/act")).map_err(|e| SessionError::Failed(format!("the browser pod's address: {e}")))?;
        let asked = self.client.post(act).json(action);
        let mut answer = asked.send().await.map_err(|e| SessionError::Failed(format!("the browser pod could not be asked: {e}")))?;
        let status = answer.status();
        let body = self.body(&mut answer).await?;
        if status == reqwest::StatusCode::OK {
            let step: Step = serde_json::from_slice(&body).map_err(|e| unreadable(&e))?;
            return Ok(step);
        }
        Err(failed(status, &body))
    }

    /// DELETE {pod}/sessions/{session}. Best effort: says nothing, fails
    /// nothing; a short timeout of its own (10 s).
    pub async fn close(&self, session: &str) {
        if !is_name(session) {
            return;
        }
        let Ok(close) = self.base.join(&format!("sessions/{session}")) else { return };
        // The session is over whether this arrives or not. Whatever the pod
        // answers, or does not, is left unread.
        let _ = tokio::time::timeout(CLOSE_CALL, self.client.delete(close).send()).await;
    }

    /// The answer's body, up to the cap and no further.
    async fn body(&self, answer: &mut reqwest::Response) -> Result<Vec<u8>, SessionError> {
        match read_capped(answer, self.cap).await {
            Ok(body) => Ok(body),
            Err(Some(e)) => Err(SessionError::Failed(format!("the browser pod's answer could not be read: {e}"))),
            Err(None) => Err(SessionError::Failed(format!("the browser pod's answer was longer than {} bytes", self.cap))),
        }
    }
}

/// What opening answers with: the session's name, and its first step beside
/// it. Anything else the pod says beside them is its own future, and ignored.
#[derive(serde::Deserialize)]
struct Opened {
    session: String,
    #[serde(flatten)]
    step: Step,
}

/// An answer that is not the shape it should be. What the parser says of
/// it quotes the answer, at the answer's own length, so it is kept to a
/// sentence as the pod's own sentences are.
fn unreadable(e: &serde_json::Error) -> SessionError {
    SessionError::Failed(format!("the browser pod's answer could not be read: {}", pods_sentence(&e.to_string())))
}

/// Whether `name` may be used in a path: 1 to 64 characters of ASCII
/// letters, digits, `-` or `_`. Nothing else the pod answers, or is asked
/// with, goes into a path.
fn is_name(name: &str) -> bool {
    !name.is_empty() && name.len() <= 64 && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
}

/// The pod's sentence, kept short and on one line for Scout's own log.
fn pods_sentence(said: &str) -> String {
    let unwritten = |c: &char| {
        c.is_control() || matches!(c, '\u{2028}' | '\u{2029}' | '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
    };
    said.chars().filter(|c| !unwritten(c)).take(MAX_POD_SENTENCE).collect()
}

/// A body read in pieces until it ends or passes `cap`: `Err(None)` when it
/// would have, without reading what was beyond. Counted as it arrives: what
/// the pod says its length is, it can also lie about.
async fn read_capped(answer: &mut reqwest::Response, cap: usize) -> Result<Vec<u8>, Option<reqwest::Error>> {
    let mut body = Vec::new();
    while let Some(piece) = answer.chunk().await.map_err(Some)? {
        if body.len() + piece.len() > cap {
            return Err(None);
        }
        body.extend_from_slice(&piece);
    }
    Ok(body)
}

/// A call with no step to show, turned back into the error it was at the pod.
fn failed(status: reqwest::StatusCode, body: &[u8]) -> SessionError {
    // The pod's error is `{"error": "…"}`, and for an ended session also
    // `{"ended": "…"}`, either of them the pod's to write.
    let said = serde_json::from_slice::<serde_json::Value>(body).ok();
    let sentence = |key: &str| said.as_ref().and_then(|body| body[key].as_str()).map(pods_sentence);
    let error = sentence("error");
    let status_only = format!("the browser pod answered {status}");
    match status.as_u16() {
        422 => SessionError::Refused(error.unwrap_or(status_only)),
        503 => SessionError::Full(error.unwrap_or(status_only)),
        404 | 410 => SessionError::Ended(sentence("ended").or(error).unwrap_or(status_only)),
        _ => SessionError::Failed(match error {
            Some(why) => format!("the browser pod answered {status}: {why}"),
            None => status_only,
        }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;
    use wiremock::matchers::{any, body_json, method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    /// Sessions that ask the pod standing at `pod`.
    fn asking(pod: &MockServer) -> Sessions {
        Sessions::at(&url::Url::parse(&pod.uri()).unwrap()).unwrap()
    }

    /// One step as the pod answers it.
    fn step() -> serde_json::Value {
        serde_json::json!({
            "page": { "title": "Widget", "url": "https://www.shop.example/p/widget", "text": "# Widget", "more": false },
            "refused": [],
            "notes": [],
            "actions_left": 25,
            "seconds_left": 180,
            "ended": null,
        })
    }

    /// `step` as an opening's answer, named `session` with one unknown key.
    fn opened(session: &str) -> serde_json::Value {
        let mut opened = step().as_object().unwrap().clone();
        opened.insert("session".to_string(), serde_json::json!(session));
        opened.insert("something_new".to_string(), serde_json::json!({ "far": "away" }));
        serde_json::Value::Object(opened)
    }

    #[tokio::test]
    async fn an_opened_session_is_its_name_and_its_first_step() {
        let pod = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/sessions"))
            .and(body_json(serde_json::json!({ "url": "https://www.shop.example/p/widget" })))
            .respond_with(ResponseTemplate::new(200).set_body_json(opened("abc123")))
            .expect(1)
            .mount(&pod)
            .await;
        let (session, first) = asking(&pod).open("https://www.shop.example/p/widget").await.unwrap();
        assert_eq!(session, "abc123");
        assert_eq!(first.page, Outline { title: "Widget".into(), url: "https://www.shop.example/p/widget".into(), text: "# Widget".into(), more: false });
        assert_eq!((first.actions_left, first.seconds_left), (25, 180));
        assert!(first.ended.is_none() && first.refused.is_empty() && first.notes.is_empty());
    }

    #[test]
    fn each_action_serialises_as_the_pod_reads_it() {
        // Exactly what `scout_browser::drive::Action` reads, which denies
        // unknown fields: no more and no less than these.
        for (action, json) in [
            (Action::Read { more: false }, serde_json::json!({ "do": "read", "more": false })),
            (Action::Click { n: 3 }, serde_json::json!({ "do": "click", "n": 3 })),
            (Action::Type { n: 4, text: "1011 PN".into(), enter: false }, serde_json::json!({ "do": "type", "n": 4, "text": "1011 PN", "enter": false })),
            (Action::Select { n: 5, option: "XL".into() }, serde_json::json!({ "do": "select", "n": 5, "option": "XL" })),
            (Action::Back, serde_json::json!({ "do": "back" })),
        ] {
            assert_eq!(serde_json::to_value(&action).unwrap(), json, "{action:?}");
        }
    }

    #[tokio::test]
    async fn a_pod_that_answers_with_a_redirect_is_not_followed() {
        // Were the pod taken over, a redirect would point Scout's own
        // client, which no guard holds, anywhere in the cluster.
        let (pod, elsewhere) = (MockServer::start().await, MockServer::start().await);
        Mock::given(any()).respond_with(ResponseTemplate::new(200).set_body_string("followed")).expect(0).mount(&elsewhere).await;
        Mock::given(path("/sessions"))
            .respond_with(ResponseTemplate::new(307).insert_header("location", format!("{}/sessions", elsewhere.uri())))
            .mount(&pod)
            .await;
        let err = asking(&pod).open("https://www.shop.example/p/widget").await.unwrap_err();
        assert!(matches!(&err, SessionError::Failed(why) if why.contains("307")), "{err:?}");
    }

    #[tokio::test]
    async fn an_answer_longer_than_the_cap_is_failed() {
        let pod = MockServer::start().await;
        let body = serde_json::to_string(&opened("abc123")).unwrap();
        Mock::given(path("/sessions")).respond_with(ResponseTemplate::new(200).set_body_raw(body.clone(), "application/json")).mount(&pod).await;
        let capped = |cap| {
            let mut sessions = asking(&pod);
            sessions.cap = cap;
            sessions
        };
        assert_eq!(capped(body.len()).open("https://www.shop.example/p/widget").await.unwrap().0, "abc123");
        let err = capped(body.len() - 1).open("https://www.shop.example/p/widget").await.unwrap_err();
        assert!(matches!(&err, SessionError::Failed(why) if why.contains("bytes")), "{err:?}");
        // The cap, and the waits: opening may wait for a place for 180 s.
        assert_eq!(MAX_SESSION_ANSWER, 1024 * 1024);
        assert_eq!((REACH_THE_POD, WHOLE_CALL, CLOSE_CALL), (Duration::from_secs(5), Duration::from_secs(200), Duration::from_secs(10)));
    }

    #[tokio::test]
    async fn a_session_name_that_is_not_a_name_is_never_asked_of_the_pod() {
        let pod = MockServer::start().await;
        Mock::given(any()).respond_with(ResponseTemplate::new(200)).expect(0).mount(&pod).await;
        let sessions = asking(&pod);
        let long = "a".repeat(65);
        for name in ["", "a b", "a/b", "../x", "x!", "é", long.as_str()] {
            assert!(matches!(sessions.act(name, &Action::Back).await, Err(SessionError::Failed(_))), "{name:?}");
            sessions.close(name).await;
        }
        assert!(is_name("abc-123_XYZ") && is_name("a") && !is_name("") && !is_name("a/b"));
    }

    #[tokio::test]
    async fn a_session_opened_with_a_name_that_is_not_a_name_is_failed() {
        // The name is used in a path afterwards, so only a name is one.
        let long = "x".repeat(65);
        for bad in ["", "a/b", long.as_str()] {
            let pod = MockServer::start().await;
            Mock::given(path("/sessions")).respond_with(ResponseTemplate::new(200).set_body_json(opened(bad))).mount(&pod).await;
            assert!(matches!(asking(&pod).open("https://www.shop.example/p/widget").await, Err(SessionError::Failed(_))), "{bad:?}");
        }
    }

    #[tokio::test]
    async fn each_status_is_the_error_it_was() {
        let said = |status: u16, body: serde_json::Value| ResponseTemplate::new(status).set_body_json(body);
        for (answer, expected) in [
            (said(422, serde_json::json!({ "error": "that address is a checkout" })), "refused"),
            (said(503, serde_json::json!({ "error": "3 sessions are open" })), "full"),
            (said(404, serde_json::json!({ "error": "there is no such session" })), "unknown"),
            (said(410, serde_json::json!({ "error": "the session has ended: spent", "ended": "spent" })), "ended"),
            (said(502, serde_json::json!({ "error": "the browser failed" })), "502"),
            (ResponseTemplate::new(500), "500"),
        ] {
            let pod = MockServer::start().await;
            Mock::given(path("/sessions")).respond_with(answer).mount(&pod).await;
            let err = asking(&pod).open("https://www.shop.example/p/widget").await.unwrap_err();
            match (expected, &err) {
                ("refused", SessionError::Refused(why)) => assert_eq!(why, "that address is a checkout"),
                ("full", SessionError::Full(why)) => assert_eq!(why, "3 sessions are open"),
                ("unknown", SessionError::Ended(why)) => assert_eq!(why, "there is no such session"),
                ("ended", SessionError::Ended(why)) => assert_eq!(why, "spent"),
                (status, SessionError::Failed(why)) if why.contains(status) => {}
                _ => panic!("{expected}: {err:?}"),
            }
        }
    }

    #[tokio::test]
    async fn the_pods_sentence_is_kept_short_and_on_one_line() {
        // It goes into Scout's log; a pod a page took over does not get to
        // write lines of its own there.
        let pod = MockServer::start().await;
        let said = format!("first\nERROR a line\u{2028} of the pod's\u{202e} own\u{1b}[31m{}", "x".repeat(1000));
        Mock::given(path("/sessions")).respond_with(ResponseTemplate::new(422).set_body_json(serde_json::json!({ "error": said }))).mount(&pod).await;
        let Err(SessionError::Refused(kept)) = asking(&pod).open("https://www.shop.example/p/widget").await else { panic!("not a refusal") };
        assert_eq!(kept.chars().count(), MAX_POD_SENTENCE);
        assert!(kept.starts_with("firstERROR a line of the pod's own[31m") && !kept.chars().any(char::is_control), "{kept}");
    }

    #[tokio::test]
    async fn an_error_without_the_pods_json_names_only_the_status() {
        let pod = MockServer::start().await;
        Mock::given(path("/sessions")).respond_with(ResponseTemplate::new(502).set_body_string("Bad Gateway")).mount(&pod).await;
        let err = asking(&pod).open("https://www.shop.example/p/widget").await.unwrap_err();
        assert!(matches!(&err, SessionError::Failed(why) if why.contains("502")), "{err:?}");
        let pod = MockServer::start().await;
        Mock::given(path("/sessions")).respond_with(ResponseTemplate::new(422)).mount(&pod).await;
        let err = asking(&pod).open("https://www.shop.example/p/widget").await.unwrap_err();
        assert!(matches!(&err, SessionError::Refused(why) if why.contains("422")), "{err:?}");
    }

    #[tokio::test]
    async fn a_pod_address_without_a_trailing_slash_still_opens_sessions() {
        let pod = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/sessions"))
            .respond_with(ResponseTemplate::new(200).set_body_json(opened("abc")))
            .expect(2)
            .mount(&pod)
            .await;
        // wiremock's uri has no trailing slash; with one works too.
        for uri in [pod.uri(), format!("{}/", pod.uri())] {
            let sessions = Sessions::at(&url::Url::parse(&uri).unwrap()).unwrap();
            assert_eq!(sessions.open("https://www.shop.example/p/widget").await.unwrap().0, "abc");
        }
    }

    #[tokio::test]
    async fn a_pod_that_is_not_there_is_failed() {
        // A port that is closed: connecting fails at once.
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let at = listener.local_addr().unwrap();
        drop(listener);
        let sessions = Sessions::at(&url::Url::parse(&format!("http://{at}")).unwrap()).unwrap();
        assert!(matches!(sessions.open("https://www.shop.example/p/widget").await, Err(SessionError::Failed(_))));
        assert!(matches!(sessions.act("abc123", &Action::Back).await, Err(SessionError::Failed(_))));
    }

    #[tokio::test]
    async fn closing_a_session_sends_one_delete_to_the_right_path() {
        let pod = MockServer::start().await;
        Mock::given(method("DELETE")).and(path("/sessions/abc123")).respond_with(ResponseTemplate::new(204)).expect(1).mount(&pod).await;
        asking(&pod).close("abc123").await;
    }

    #[tokio::test]
    async fn a_session_whose_time_is_up_says_so() {
        let pod = MockServer::start().await;
        Mock::given(path("/sessions/abc123/act"))
            .respond_with(ResponseTemplate::new(410).set_body_json(serde_json::json!({ "error": "the session has ended: its time is up", "ended": "its time is up" })))
            .mount(&pod)
            .await;
        let err = asking(&pod).act("abc123", &Action::Back).await.unwrap_err();
        assert_eq!(err, SessionError::Ended("its time is up".to_string()));
    }

    #[tokio::test]
    async fn an_answer_of_the_wrong_shape_is_told_in_a_sentence_and_not_at_its_own_length() {
        // What the parser says of a wrong value quotes it. A pod a page has
        // taken over would otherwise write a megabyte into a tool's result
        // and a log line, by answering a number with a text.
        let pod = MockServer::start().await;
        let long = "x".repeat(100_000);
        Mock::given(method("POST"))
            .and(path("/sessions/s1/act"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({ "page": { "title": "t", "url": "u", "text": "x" }, "actions_left": long, "seconds_left": 1 })))
            .mount(&pod)
            .await;
        let failed = asking(&pod).act("s1", &Action::Back).await.unwrap_err();
        let SessionError::Failed(why) = &failed else { panic!("{failed:?}") };
        assert!(why.starts_with("the browser pod's answer could not be read: "), "{why}");
        assert!(why.chars().count() <= 400, "{} characters", why.chars().count());
    }
}
