//! What a provider's error means for the next move.

use rig::completion::CompletionError;

/// A failed try, read for what to do about it. Every fault moves the call
/// on to the next target; these say what else it does.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Fault {
    /// The `error_kind` a row is written with.
    pub kind: &'static str,
    /// Worth the same target again, after a wait.
    pub retry: bool,
    /// One failure towards the target's breaker.
    pub counts: bool,
    /// Opens the breaker at once.
    pub opens: bool,
}

/// No first chunk, or no whole answer, inside the limit.
pub const SLOW: Fault = Fault { kind: "first_byte", retry: false, counts: true, opens: false };
/// The stream ended in an error after it had begun.
pub const MID_STREAM: Fault = Fault { kind: "stream", retry: false, counts: true, opens: false };

/// No whole answer inside the limit, on a call that does not stream.
pub const LATE: Fault = Fault { kind: "answer", retry: false, counts: true, opens: false };

/// `of`, for an error that came before a stream's first chunk. rig opens
/// a stream lazily and reports a connection that was refused or reset
/// there as a bare provider error, with no status; nothing has been said
/// yet, so it is worth the same target again like any other connection
/// that failed.
pub fn before_any_chunk(error: &CompletionError) -> Fault {
    match of(error) {
        Fault { kind: "provider", .. } => Fault { kind: "connect", retry: true, counts: true, opens: false },
        fault => fault,
    }
}

pub fn of(error: &CompletionError) -> Fault {
    let fault = |kind, retry, counts, opens| Fault { kind, retry, counts, opens };
    match status_of(error) {
        Some(429) => fault("429", true, true, false),
        Some(500..=599) => fault("5xx", true, true, false),
        // A key that is refused will be refused again, and so will an
        // account out of credit or a model id the provider does not have.
        Some(401) => fault("auth", false, false, true),
        Some(402 | 404) => fault("refused", false, false, true),
        // A 403 may be the key, or one prompt a provider would not take:
        // it counts, and three in a row say which.
        Some(403) => fault("auth", false, true, false),
        Some(400..=499) => fault("bad_request", false, false, false),
        // A status that is no error, around a body that was one.
        Some(_) => fault("provider", false, true, false),
        None => match error {
            // No status: the request never got an answer. A refused or
            // dropped connection is the provider's, and may not last.
            CompletionError::HttpError(_) => fault("connect", true, true, false),
            CompletionError::JsonError(_) | CompletionError::ResponseError(_) => fault("bad_response", false, true, false),
            CompletionError::UrlError(_) | CompletionError::RequestError(_) => fault("bad_request", false, false, false),
            _ => fault("provider", false, true, false),
        },
    }
}

fn status_of(error: &CompletionError) -> Option<u16> {
    use rig::http_client::Error as Http;
    match error {
        CompletionError::HttpError(Http::InvalidStatusCode(status)) => Some(status.as_u16()),
        CompletionError::HttpError(Http::InvalidStatusCodeWithMessage(status, _)) => Some(status.as_u16()),
        CompletionError::ProviderResponse(response) => response.status.map(|s| s.as_u16()),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rig::completion::CompletionError;

    fn status(code: u16) -> CompletionError {
        CompletionError::from_http_response(reqwest::StatusCode::from_u16(code).unwrap(), "no")
    }

    #[test]
    fn a_rate_limit_and_a_server_error_are_worth_another_try() {
        for (code, kind) in [(429, "429"), (500, "5xx"), (503, "5xx")] {
            let fault = of(&status(code));
            assert_eq!((fault.kind, fault.retry, fault.counts, fault.opens), (kind, true, true, false), "{code}");
        }
    }

    #[test]
    fn a_refused_key_opens_the_breaker_and_is_not_tried_again() {
        let fault = of(&status(401));
        assert_eq!((fault.kind, fault.retry, fault.opens), ("auth", false, true));
        for code in [402, 404] {
            let fault = of(&status(code));
            assert_eq!((fault.kind, fault.retry, fault.opens), ("refused", false, true), "{code}: no credit, or no such model");
        }
        let fault = of(&status(403));
        assert_eq!((fault.kind, fault.counts, fault.opens), ("auth", true, false), "a 403 may be one prompt and not the key");
    }

    #[test]
    fn a_bad_request_is_ours_and_does_not_count_against_the_target() {
        let fault = of(&status(400));
        assert_eq!((fault.kind, fault.retry, fault.counts, fault.opens), ("bad_request", false, false, false));
    }

    #[test]
    fn an_answer_that_would_not_parse_counts_but_is_not_repeated() {
        let fault = of(&CompletionError::ResponseError("not json".into()));
        assert_eq!((fault.kind, fault.retry, fault.counts), ("bad_response", false, true));
        let fault = of(&CompletionError::ProviderError("overloaded".into()));
        assert_eq!((fault.kind, fault.retry, fault.counts), ("provider", false, true));
        let fault = before_any_chunk(&CompletionError::ProviderError("connection reset".into()));
        assert_eq!((fault.kind, fault.retry, fault.counts), ("connect", true, true), "before a stream has said anything, it is a connection that failed");
        assert_eq!(before_any_chunk(&status(400)).kind, "bad_request", "a status is still read as what it is");
    }
}
