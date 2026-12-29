pub mod bol;
pub mod browser;
pub mod budget;
pub mod calendar;
pub mod consent;
pub mod delivery;
pub mod duffel;
pub mod ebay;
pub mod esim;
pub mod fare_watch;
pub mod fetch;
pub mod ignav;
pub mod nuitee;
pub mod kagi;
pub mod marktplaats;
pub mod memory;
pub mod perplexity;
pub mod prices;
pub mod priority;
pub mod priority_text;
pub mod purchases;
pub mod rankable;
pub mod refusal;
pub mod reminders;
pub mod secondhand;
pub mod sessions;
pub mod shown;
pub mod trips;
pub mod watch;

/// What a tool answers when all it has to say is a sentence: that a fact
/// was saved, that a reminder is gone. An object and not the bare sentence.
/// rig hands a `String` to the model as it is, and a result that is not
/// JSON is how the trace and `/metrics` know a tool failed (see
/// `Observer::tool_finished`): a tool that answered in plain words was
/// counted as failed every time it worked.
#[derive(Debug, Clone, PartialEq, serde::Serialize)]
pub struct Said {
    pub say: String,
}

impl Said {
    pub fn new(say: impl Into<String>) -> Self {
        Self { say: say.into() }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_sentence_is_handed_over_as_an_object_and_so_counts_as_a_tool_that_worked() {
        let handed = serde_json::to_string(&Said::new("saved: dev_stack = Python, Rust")).unwrap();
        assert_eq!(handed, r#"{"say":"saved: dev_stack = Python, Rust"}"#);

        let (events, _seen) = tokio::sync::mpsc::unbounded_channel();
        let observer = crate::observer::Observer::new(events, 42);
        observer.tool_started("c1", "remember_fact", serde_json::json!({}), false);
        observer.tool_finished("c1", &handed);
        observer.tool_started("c2", "remember_fact", serde_json::json!({}), false);
        observer.tool_finished("c2", "saved: dev_stack = Python, Rust");
        let rows = observer.take_rows();
        assert_eq!(rows[0].status.as_deref(), Some("ok"));
        assert_eq!(rows[1].status.as_deref(), Some("failed"), "the bare sentence is what was miscounted");
    }

    /// The rule `Said` exists for, held for every tool there is and any
    /// added later: none answers with a bare `String`.
    #[test]
    fn no_tool_answers_with_a_bare_string() {
        fn walk(dir: &std::path::Path, found: &mut Vec<String>) {
            for entry in std::fs::read_dir(dir).unwrap() {
                let path = entry.unwrap().path();
                if path.is_dir() {
                    walk(&path, found);
                } else if path.extension().is_some_and(|e| e == "rs") {
                    let text = std::fs::read_to_string(&path).unwrap();
                    // Split so this file does not find itself.
                    let bare = ["type Output = ", "String;"].concat();
                    for (n, line) in text.lines().enumerate() {
                        if line.trim() == bare {
                            found.push(format!("{}:{}", path.display(), n + 1));
                        }
                    }
                }
            }
        }
        let mut found = Vec::new();
        walk(&std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src"), &mut found);
        assert!(found.is_empty(), "these tools answer in plain words, which is counted as a failure: {found:?}");
    }
}
