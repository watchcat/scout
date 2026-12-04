//! How a target is reached.

use futures::future::BoxFuture;
use futures::StreamExt;
use rig::completion::{CompletionError, CompletionModel, CompletionRequest, CompletionResponse, GetTokenUsage, Usage};
use rig::streaming::{RawStreamingChoice, RawStreamingToolCall, StreamedAssistantContent, StreamingResult};
use serde::{Deserialize, Serialize};

/// What the gateway keeps of a provider's own response: the tokens. Each
/// provider's raw response is a different type, and an agent is built on
/// one model type, so the raw response stops here.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Final {
    pub usage: Usage,
}

impl GetTokenUsage for Final {
    fn token_usage(&self) -> Usage {
        self.usage
    }
}

/// A provider's stream, in the shape rig takes one back in.
pub type Chunks = StreamingResult<Final>;

/// One target's way of answering. Object-safe, so targets of different
/// providers sit in one list — and so a test can script one.
pub trait Backend: Send + Sync {
    fn completion(&self, request: CompletionRequest) -> BoxFuture<'_, Result<CompletionResponse<Final>, CompletionError>>;
    fn stream(&self, request: CompletionRequest) -> BoxFuture<'_, Result<Chunks, CompletionError>>;
}

/// Any rig model as a `Backend`.
pub struct Rig<M>(pub M);

impl<M> Backend for Rig<M>
where
    M: CompletionModel + Send + Sync + 'static,
    M::StreamingResponse: Send + 'static,
{
    fn completion(&self, request: CompletionRequest) -> BoxFuture<'_, Result<CompletionResponse<Final>, CompletionError>> {
        Box::pin(async move {
            let answer = self.0.completion(request).await?;
            Ok(CompletionResponse {
                choice: answer.choice,
                usage: answer.usage,
                raw_response: Final { usage: answer.usage },
                message_id: answer.message_id,
            })
        })
    }

    fn stream(&self, request: CompletionRequest) -> BoxFuture<'_, Result<Chunks, CompletionError>> {
        Box::pin(async move {
            let inner = self.0.stream(request).await?;
            let chunks = inner.flat_map(|item| {
                futures::stream::iter(match item {
                    Ok(item) => raw(item).into_iter().map(Ok).collect::<Vec<_>>(),
                    Err(e) => vec![Err(e)],
                })
            });
            Ok(Box::pin(chunks) as Chunks)
        })
    }
}

/// A consumer item turned back into the raw chunk rig aggregates from.
/// rig keeps a provider's raw stream to itself, so this is the only way
/// to hand one model's stream on as another's. A reasoning block of
/// several parts becomes several chunks, which is how rig received it.
fn raw<R: GetTokenUsage>(item: StreamedAssistantContent<R>) -> Vec<RawStreamingChoice<Final>> {
    match item {
        StreamedAssistantContent::Text(text) => vec![RawStreamingChoice::Message(text.text)],
        StreamedAssistantContent::ToolCall { tool_call, internal_call_id } => {
            vec![RawStreamingChoice::ToolCall(RawStreamingToolCall {
                id: tool_call.id,
                internal_call_id,
                call_id: tool_call.call_id,
                name: tool_call.function.name,
                arguments: tool_call.function.arguments,
                signature: tool_call.signature,
                additional_params: tool_call.additional_params,
            })]
        }
        StreamedAssistantContent::ToolCallDelta { id, internal_call_id, content } => {
            vec![RawStreamingChoice::ToolCallDelta { id, internal_call_id, content }]
        }
        StreamedAssistantContent::Reasoning(reasoning) => {
            let id = reasoning.id;
            reasoning.content.into_iter().map(|content| RawStreamingChoice::Reasoning { id: id.clone(), content }).collect()
        }
        StreamedAssistantContent::ReasoningDelta { id, reasoning } => vec![RawStreamingChoice::ReasoningDelta { id, reasoning }],
        StreamedAssistantContent::Final(response) => vec![RawStreamingChoice::FinalResponse(Final { usage: response.token_usage() })],
        StreamedAssistantContent::Unknown(value) => vec![RawStreamingChoice::Unknown(value)],
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use futures::StreamExt;
    use rig::completion::CompletionModel;
    use rig::streaming::{StreamedAssistantContent, StreamingCompletionResponse};
    use rig::test_utils::{MockCompletionModel, MockResponse, MockStreamEvent, MockTurn};

    fn request() -> rig::completion::CompletionRequest {
        MockCompletionModel::default().completion_request("hi").build()
    }

    fn used() -> rig::completion::Usage {
        let mut usage = rig::completion::Usage::new();
        usage.input_tokens = 40;
        usage.output_tokens = 4;
        usage
    }

    #[tokio::test]
    async fn a_streamed_turn_survives_the_rewrap_with_its_text_its_call_and_its_usage() {
        let model = MockCompletionModel::from_stream_turns([vec![
            MockStreamEvent::text("Looking. "),
            MockStreamEvent::tool_call("t1", "probe", serde_json::json!({"q": 7})),
            MockStreamEvent::FinalResponse(MockResponse::with_usage(used())),
        ]]);

        let chunks = Rig(model).stream(request()).await.unwrap();
        // Handed back to rig the way the gateway will hand it.
        let mut answer = StreamingCompletionResponse::stream(chunks);

        let (mut text, mut calls, mut usage) = (String::new(), Vec::new(), None);
        while let Some(item) = answer.next().await {
            match item.unwrap() {
                StreamedAssistantContent::Text(t) => text.push_str(&t.text),
                StreamedAssistantContent::ToolCall { tool_call, .. } => {
                    calls.push((tool_call.function.name, tool_call.function.arguments))
                }
                StreamedAssistantContent::Final(last) => usage = Some(last.usage),
                _ => {}
            }
        }
        assert_eq!(text, "Looking. ");
        assert_eq!(calls, vec![("probe".to_string(), serde_json::json!({"q": 7}))]);
        assert_eq!(usage, Some(used()), "the usage rides on the final chunk");
    }

    #[tokio::test]
    async fn a_whole_answer_keeps_its_text_and_its_usage() {
        let model = MockCompletionModel::from_turns([MockTurn::text("Cheapest beans").with_usage(used())]);

        let answer = Rig(model).completion(request()).await.unwrap();

        assert_eq!(answer.usage, used());
        assert_eq!(answer.raw_response, Final { usage: used() });
        let said: Vec<String> = answer
            .choice
            .iter()
            .filter_map(|c| match c {
                rig::completion::message::AssistantContent::Text(t) => Some(t.text.clone()),
                _ => None,
            })
            .collect();
        assert_eq!(said, vec!["Cheapest beans".to_string()]);
    }
}
