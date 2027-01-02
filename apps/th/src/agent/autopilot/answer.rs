//! A presentation binds one question to the contact's live turn. It conveys
//! no authority. The decision and its revision always live in the task.
use super::{
    Error, Pin, Result, State, Task, conflict, denied, digest, invalid, store, valid_text,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

#[derive(PartialEq, Eq)]
pub(in crate::agent) struct Direct {
    pub turn: String,
    pub previous: Option<String>,
    pub body: Option<String>,
}

impl Direct {
    pub fn fingerprint(text: &str) -> String {
        format!("{:x}", Sha256::digest(text.as_bytes()))
    }

    fn matches(&self, text: &str) -> bool {
        self.body.as_ref() == Some(&Self::fingerprint(text))
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Presentation {
    turn: String,
    question: Option<String>,
}

fn ambiguous() -> Error {
    Error::new(
        3,
        "AUTOPILOT_ANSWER_REQUIRED",
        "Present one open question in the original contact conversation. Use the complete next direct answer, or have the person specify answer <question_id> <choice> there.",
    )
}

impl Task {
    fn presentation(&self, create: bool) -> Result<std::path::PathBuf> {
        Ok(store::child("autopilot-prompts", create)?
            .join(format!("{}.json", digest(&self.owner)?)))
    }

    // One marker per contact, shared across its runs under the registry lock.
    // If two questions were presented in the same turn, neither owns the next
    // free-form reply. Losing the marker also requires explicit disambiguation.
    pub(super) fn present(&self, input: &Direct, question: &str) -> Result<()> {
        let path = self.presentation(true)?;
        let current: Option<Presentation> = store::read(&path)?;
        let ambiguous = current
            .is_some_and(|p| p.turn == input.turn && p.question.as_deref() != Some(question));
        store::write(
            &path,
            &Presentation {
                turn: input.turn.clone(),
                question: (!ambiguous).then(|| question.to_owned()),
            },
        )
    }

    pub(super) fn contact<'a>(&self, actor: &Pin, input: Option<&'a Direct>) -> Result<&'a Direct> {
        if actor != &self.owner {
            return Err(denied());
        }
        input.ok_or_else(ambiguous)
    }

    pub(super) fn answer(
        &mut self,
        input: &Direct,
        version: u64,
        question: &str,
        text: String,
    ) -> Result<bool> {
        if !valid_text(&text) {
            return Err(invalid());
        }
        let explicit = input.matches(&format!("answer {question} {text}"));
        if !explicit {
            let last: Presentation =
                store::read(&self.presentation(false)?)?.ok_or_else(ambiguous)?;
            if input.previous.as_ref() != Some(&last.turn)
                || input.turn == last.turn
                || last.question.as_deref() != Some(question)
                || !input.matches(&text)
                || ["answer ", "[th]", ">", "```"]
                    .iter()
                    .any(|prefix| text.trim_start().starts_with(prefix))
            {
                return Err(ambiguous());
            }
        }
        if self.state == State::WaitingForUser && self.question_id() != Some(question) {
            return Err(conflict());
        }
        let next = version.checked_add(1).ok_or_else(conflict)?;
        let event = self.events.last_mut().ok_or_else(conflict)?;
        if !event.matches_question(version, question) {
            return Err(conflict());
        }
        if let Some(old) = &event.answer {
            return if self.version == next && old == &text {
                Ok(false)
            } else {
                Err(conflict())
            };
        }
        if self.state != State::WaitingForUser || self.version != version {
            return Err(conflict());
        }
        event.answer = Some(text);
        event.answer_version = Some(next);
        self.version = next;
        self.deciding_reply = None;
        self.state = if self.pending_writer() {
            State::ReconcileWriter
        } else {
            State::Active
        };
        Ok(true)
    }

    pub(super) fn effects(&self, reg: &super::Registry) -> &'static str {
        match self.state {
            State::WaitingForUser if self.question_id().is_none() => {
                "This older wait has no verifiable question. Inspect previous effects and request a fresh decision in a new authorized plan."
            }
            State::WaitingForUser if self.members.iter().any(|m| m.pin.live(reg).is_err()) => {
                "A pinned participant is unavailable. Check the original registrations and previous effects. No replacement has authority."
            }
            State::WaitingForUser => {
                "Have the original contact present this question and record the person's next direct answer. Check any earlier writer effects."
            }
            State::ReconcileWriter => {
                "Answer recorded. Reconcile the outstanding writer and its prior effects before starting a new authorized plan."
            }
            State::Active
                if self.remaining == 0
                    && self.members.iter().any(|m| m.pin != self.owner)
                    && self.events.last().is_some_and(|e| e.answer.is_some()) =>
            {
                "No sends remain. Inspect previous effects in the original hosts. Continue only within existing authority."
            }
            _ => {
                "Check prior effects in the original hosts. Queued inputs and running processes can survive a stop."
            }
        }
    }
}
