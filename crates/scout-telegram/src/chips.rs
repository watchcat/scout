//! The priority chips under a flight answer: Cheaper, Faster, Fewer stops,
//! Better hours, and Balanced once one of them is in force.
//!
//! A tap re-ranks the offers the run already found — no new search, no model
//! call — so a button only has to name the run and the choice. That fits in
//! a few bytes of callback data, far inside Telegram's 64-byte limit.

use scout_core::rerank::{Chips, Priority};
use teloxide::types::{InlineKeyboardButton, InlineKeyboardMarkup};

/// What a press asks for. `choice` is `None` for Balanced.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Press {
    pub run_id: i64,
    pub choice: Option<Priority>,
}

/// The callback data a chip carries: `pr:<run_id>:<code>`, where the code is
/// the priority's one letter, or `b` for Balanced. Its own `pr:` family, so
/// it can never be mistaken for an arrival decision.
pub fn callback_data(press: Press) -> String {
    let code = press.choice.map_or('b', Priority::code);
    format!("pr:{}:{code}", press.run_id)
}

/// The press some callback data asks for. `None` for every other family and
/// every malformed value, which the handler answers by doing nothing.
pub fn parse_callback(data: &str) -> Option<Press> {
    let (run, code) = data.strip_prefix("pr:")?.split_once(':')?;
    let run_id: i64 = run.parse().ok()?;
    let code: char = code.parse().ok()?;
    if code == 'b' {
        return Some(Press { run_id, choice: None });
    }
    Priority::from_code(code).map(|choice| Press {
        run_id,
        choice: Some(choice),
    })
}

/// Two chips a row — Cheaper, Faster / Fewer stops, Better hours — with
/// Balanced on a third row only while a priority is in force, since with
/// nothing active there is nothing to clear. The active chip carries a tick,
/// so the row reads as the current choice rather than four fresh offers.
pub fn markup(chips: Chips) -> InlineKeyboardMarkup {
    let mut rows: Vec<Vec<InlineKeyboardButton>> = Vec::new();
    for pair in Priority::ALL.chunks(2) {
        rows.push(
            pair.iter()
                .map(|&priority| {
                    let label = if chips.active == Some(priority) {
                        format!("✓ {}", priority.label())
                    } else {
                        priority.label().to_string()
                    };
                    let data = callback_data(Press {
                        run_id: chips.run_id,
                        choice: Some(priority),
                    });
                    InlineKeyboardButton::callback(label, data)
                })
                .collect(),
        );
    }
    if chips.active.is_some() {
        let data = callback_data(Press {
            run_id: chips.run_id,
            choice: None,
        });
        rows.push(vec![InlineKeyboardButton::callback("Balanced", data)]);
    }
    InlineKeyboardMarkup::new(rows)
}

/// Everything that goes under a finished answer: the chips when the run
/// offers them, then the open-trip button on a row of its own.
pub fn under_answer(chips: Option<Chips>, open: Option<InlineKeyboardMarkup>) -> Option<InlineKeyboardMarkup> {
    let mut rows = chips.map(|c| markup(c).inline_keyboard).unwrap_or_default();
    rows.extend(open.map(|o| o.inline_keyboard).unwrap_or_default());
    (!rows.is_empty()).then(|| InlineKeyboardMarkup::new(rows))
}

/// Whether a press landed on a message this module wrote. A press there
/// replaces that message; a press under the model's own answer leaves the
/// answer standing and sends the ranking below it.
pub fn is_reranked(text: &str) -> bool {
    text.starts_with("Ranked for ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_chips_and_the_open_trip_button_share_a_keyboard_and_neither_is_needed() {
        let open = || InlineKeyboardMarkup::new(vec![vec![InlineKeyboardButton::callback("Open Lisbon", "x")]]);
        assert!(under_answer(None, None).is_none());
        assert_eq!(under_answer(None, Some(open())), Some(open()));
        let both = under_answer(Some(Chips { run_id: 12, active: None }), Some(open())).unwrap();
        assert_eq!(both.inline_keyboard.len(), 3, "two rows of chips, then the trip");
        assert_eq!(both.inline_keyboard[2][0].text, "Open Lisbon");
        assert_eq!(under_answer(Some(Chips { run_id: 12, active: None }), None).unwrap().inline_keyboard.len(), 2);
    }

    #[test]
    fn a_press_on_a_reranked_message_edits_it_and_one_on_an_answer_sends_a_new_one() {
        assert!(is_reranked("Ranked for fewer stops\n\nBest for you"));
        assert!(is_reranked("Ranked for balance\n\nCheapest"));
        assert!(!is_reranked("Flights Amsterdam to Milan, ranked for you"));
        assert!(!is_reranked(""));
    }

    use teloxide::types::InlineKeyboardButtonKind;

    fn labels(markup: &InlineKeyboardMarkup) -> Vec<Vec<(String, String)>> {
        markup
            .inline_keyboard
            .iter()
            .map(|row| {
                row.iter()
                    .map(|button| {
                        let data = match &button.kind {
                            InlineKeyboardButtonKind::CallbackData(data) => data.clone(),
                            other => format!("{other:?}"),
                        };
                        (button.text.clone(), data)
                    })
                    .collect()
            })
            .collect()
    }

    #[test]
    fn a_press_round_trips() {
        for priority in Priority::ALL {
            let press = Press {
                run_id: 12,
                choice: Some(priority),
            };
            assert_eq!(parse_callback(&callback_data(press)), Some(press));
        }
        let balanced = Press {
            run_id: 12,
            choice: None,
        };
        assert_eq!(parse_callback(&callback_data(balanced)), Some(balanced));
        assert_eq!(
            callback_data(Press {
                run_id: 12,
                choice: Some(Priority::FewerStops),
            }),
            "pr:12:s"
        );
        assert_eq!(callback_data(balanced), "pr:12:b");
    }

    #[test]
    fn data_for_the_largest_run_id_fits_in_64_bytes() {
        for priority in Priority::ALL {
            let data = callback_data(Press {
                run_id: i64::MAX,
                choice: Some(priority),
            });
            assert!(data.len() <= 64, "Telegram's limit on callback data: {data}");
        }
        let balanced = callback_data(Press {
            run_id: i64::MAX,
            choice: None,
        });
        assert!(balanced.len() <= 64, "Telegram's limit on callback data: {balanced}");
    }

    #[test]
    fn another_family_and_nonsense_are_not_a_press() {
        assert_eq!(parse_callback("arr:add:3"), None);
        assert_eq!(parse_callback("pr:x:s"), None);
        assert_eq!(parse_callback("pr:12:z"), None);
        assert_eq!(parse_callback("pr:12"), None);
    }

    #[test]
    fn with_no_priority_there_are_four_buttons_and_no_balanced() {
        assert_eq!(
            labels(&markup(Chips { run_id: 12, active: None })),
            vec![
                vec![
                    ("Cheaper".to_string(), "pr:12:c".to_string()),
                    ("Faster".to_string(), "pr:12:f".to_string()),
                ],
                vec![
                    ("Fewer stops".to_string(), "pr:12:s".to_string()),
                    ("Better hours".to_string(), "pr:12:h".to_string()),
                ],
            ]
        );
    }

    #[test]
    fn the_active_priority_is_ticked_and_balanced_appears() {
        let rows = labels(&markup(Chips {
            run_id: 12,
            active: Some(Priority::FewerStops),
        }));
        assert_eq!(rows.len(), 3);
        assert_eq!(rows[2], vec![("Balanced".to_string(), "pr:12:b".to_string())]);
        let texts: Vec<&str> = rows[..2].iter().flatten().map(|(text, _)| text.as_str()).collect();
        assert_eq!(texts, vec!["Cheaper", "Faster", "✓ Fewer stops", "Better hours"]);

        // Every other activation ticks exactly its own chip.
        for priority in Priority::ALL {
            let rows = labels(&markup(Chips {
                run_id: 7,
                active: Some(priority),
            }));
            let ticked: Vec<&str> = rows
                .iter()
                .flatten()
                .filter_map(|(text, _)| text.strip_prefix("✓ "))
                .collect();
            assert_eq!(ticked, vec![priority.label()]);
            assert_eq!(rows.len(), 3, "Balanced is offered whenever a priority is active");
        }
    }
}
