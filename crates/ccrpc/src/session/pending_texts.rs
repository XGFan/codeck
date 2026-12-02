//! The main line's text as the terminal shows it, before the transcript has it. Claude Code writes an
//! assistant message to the transcript once the message is done, and in Code Mode only once its
//! code's call returned (which waits, for one, for a question the code asked): until then the
//! terminal shows text the transcript does not have. The plugin's MessageDisplay hook gives that text
//! as it is shown, a batch of new lines at a time; this yields it as `pending_text` events. Whether
//! the transcript has it is for the caller to tell (one message shown can be several text blocks of
//! the transcript, around tool calls); here a turn's messages are kept until the turn ends.

use std::collections::{BTreeMap, VecDeque};

use serde_json::{Value, json};

/// Messages kept, oldest first (a turn of Code Mode can show many).
const MAX_OPEN: usize = 20;
/// Messages of turns that ended kept, so that a batch coming after that is dropped.
const MAX_DONE: usize = 64;

/// A message being shown.
struct Pending {
    /// The hook's `message_id`: an id of Claude Code's own, neither the API's message id nor the
    /// transcript entry's uuid.
    id: String,
    /// The turn's (`prompt_id`, as UserPromptSubmit's).
    prompt_id: Option<String>,
    /// The batches given out, in order.
    text: String,
    /// The next batch to give out.
    next: u64,
    /// Batches come in out of order (Claude Code runs up to 3 hooks at once): kept until the ones
    /// before them came.
    early: BTreeMap<u64, String>,
}

#[derive(Default)]
pub(super) struct PendingTexts {
    open: VecDeque<Pending>,
    done: VecDeque<String>,
}

impl PendingTexts {
    /// A main-line MessageDisplay hook's input (`message_id`, `index`, `delta`, `prompt_id`); the
    /// `pending_text` event when it adds to the text given out, in order.
    pub(super) fn on_hook(&mut self, input: &Value) -> Option<Value> {
        let id = input["message_id"].as_str()?;
        let index = input["index"].as_u64()?;
        let delta = input["delta"].as_str()?;
        if self.done.iter().any(|d| d == id) {
            return None;
        }
        let at = match self.open.iter().position(|p| p.id == id) {
            Some(at) => at,
            None => {
                self.open.push_back(Pending {
                    id: id.to_owned(),
                    prompt_id: input["prompt_id"].as_str().map(str::to_owned),
                    text: String::new(),
                    next: 0,
                    early: BTreeMap::new(),
                });
                if self.open.len() > MAX_OPEN {
                    self.open.pop_front();
                }
                self.open.len() - 1
            }
        };
        let p = &mut self.open[at];
        if index < p.next {
            return None;
        }
        p.early.insert(index, delta.to_owned());
        let mut added = String::new();
        while let Some(d) = p.early.remove(&p.next) {
            added.push_str(&d);
            p.next += 1;
        }
        if added.is_empty() {
            return None;
        }
        p.text.push_str(&added);
        Some(
            json!({"type": "pending_text", "message_id": id, "prompt_id": p.prompt_id,
            "delta": added}),
        )
    }

    /// The turn `prompt_id` ended (the transcript has all of it): its messages are no longer
    /// pending. A turn that may have begun before it ended (a steer of its own) keeps its own; with
    /// no id to tell, none is kept.
    pub(super) fn end_turn(&mut self, prompt_id: Option<&str>) {
        let (ended, kept): (Vec<Pending>, Vec<Pending>) = self.open.drain(..).partition(|p| {
            prompt_id.is_none() || p.prompt_id.is_none() || p.prompt_id.as_deref() == prompt_id
        });
        self.open = kept.into();
        for p in ended {
            self.done.push_back(p.id);
            if self.done.len() > MAX_DONE {
                self.done.pop_front();
            }
        }
    }

    /// The messages shown in turns not ended, oldest first, as `{message_id, prompt_id, text}`
    /// (with some text given out).
    pub(super) fn open(&self) -> Vec<Value> {
        self.open
            .iter()
            .filter(|p| !p.text.is_empty())
            .map(|p| json!({"message_id": p.id, "prompt_id": p.prompt_id, "text": p.text}))
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn shown(id: &str, index: u64, delta: &str) -> Value {
        shown_in("p1", id, index, delta)
    }

    fn shown_in(prompt: &str, id: &str, index: u64, delta: &str) -> Value {
        json!({"hook_event_name": "MessageDisplay", "message_id": id, "index": index,
            "final": false, "delta": delta, "turn_id": "t1", "prompt_id": prompt})
    }

    fn ev(id: &str, delta: &str) -> Option<Value> {
        Some(json!({"type": "pending_text", "message_id": id, "prompt_id": "p1", "delta": delta}))
    }

    #[test]
    fn pending_text_batches_go_out_in_order() {
        let mut p = PendingTexts::default();
        assert_eq!(p.on_hook(&shown("m1", 0, "a\n")), ev("m1", "a\n"));
        // Batch 2 before batch 1: held until 1 came, then both go out at once.
        assert_eq!(p.on_hook(&shown("m1", 2, "c")), None);
        assert_eq!(p.on_hook(&shown("m1", 1, "b\n")), ev("m1", "b\nc"));
        // A batch given again says nothing.
        assert_eq!(p.on_hook(&shown("m1", 1, "b\n")), None);
        assert_eq!(
            p.open(),
            [json!({"message_id": "m1", "prompt_id": "p1", "text": "a\nb\nc"})]
        );
        // Another message alongside.
        assert_eq!(p.on_hook(&shown("m2", 0, "d")), ev("m2", "d"));
        assert_eq!(p.open().len(), 2);
        // Without an id, index or delta: not a batch.
        assert_eq!(p.on_hook(&json!({"message_id": "m3", "index": 0})), None);
    }

    #[test]
    fn pending_text_waiting_for_its_first_batch_is_not_in_the_snapshot() {
        let mut p = PendingTexts::default();
        assert_eq!(p.on_hook(&shown("m1", 1, "b")), None);
        assert!(p.open().is_empty());
        assert_eq!(p.on_hook(&shown("m1", 0, "a")), ev("m1", "ab"));
    }

    #[test]
    fn pending_text_ends_with_its_turn() {
        let mut p = PendingTexts::default();
        p.on_hook(&shown("m1", 0, "half a"));
        // The next turn (a steer of its own) began showing before this one ended.
        p.on_hook(&shown_in("p2", "m2", 0, "next"));
        p.end_turn(Some("p1"));
        assert_eq!(
            p.open(),
            [json!({"message_id": "m2", "prompt_id": "p2", "text": "next"})]
        );
        assert_eq!(p.on_hook(&shown("m1", 1, " line")), None);
        // No id to tell the turns apart: none kept.
        p.end_turn(None);
        assert!(p.open().is_empty());
        assert_eq!(p.on_hook(&shown_in("p2", "m2", 1, " more")), None);
    }

    #[test]
    fn pending_text_keeps_the_latest_messages() {
        let mut p = PendingTexts::default();
        for i in 0..=MAX_OPEN {
            p.on_hook(&shown(&format!("m{i}"), 0, "x"));
        }
        let open = p.open();
        assert_eq!(open.len(), MAX_OPEN);
        assert_eq!(open[0]["message_id"], "m1");
    }
}
