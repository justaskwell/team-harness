//! Self-test, advisory challenge and independent acceptance have different
//! authors. The host evaluates evidence. A verdict never authorizes execution.
use super::{Error, Result, State, Task, conflict, denied, invalid, valid_text};
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "snake_case")]
pub(super) enum Decision {
    Sample,
    Advance,
    AskUser,
    Finish,
    End,
}
#[derive(Clone, Copy, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "snake_case")]
pub(super) enum Verdict {
    Concern,
    Clear,
    Pass,
    Fail,
    Unknown,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Event {
    version: u64,
    decision: Decision,
    basis: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    question_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    contact: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    sample_version: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) answer: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) answer_version: Option<u64>,
}

impl Event {
    pub(super) fn matches_question(&self, version: u64, id: &str) -> bool {
        self.decision == Decision::AskUser
            && self.version == version
            && self.question_id.as_deref() == Some(id)
            && th_mailbox::valid_id(id)
    }

    pub(super) fn pauses(&self, version: u64) -> bool {
        self.decision == Decision::AskUser && self.version > version
    }

    pub(super) fn cleared_writer(&self, version: u64) -> bool {
        version.checked_add(1) == Some(self.version)
            && matches!(self.decision, Decision::Sample | Decision::Advance)
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Assessment {
    version: u64,
    by: String,
    verdict: Verdict,
    basis: String,
}

impl Task {
    pub(super) fn question_id(&self) -> Option<&str> {
        let e = self.events.last()?;
        let id = e.question_id.as_deref()?;
        (self.state == State::WaitingForUser
            && e.matches_question(self.version, id)
            && e.contact.as_ref() == Some(&self.owner.id)
            && e.answer.is_none())
        .then_some(id)
    }

    pub(super) fn sample(&self) -> bool {
        self.events
            .last()
            .is_some_and(|e| e.decision == Decision::Sample && e.version == self.version)
    }

    pub(super) fn assess(&mut self, by: &str, verdict: Verdict, basis: String) -> Result<()> {
        if !valid_text(&basis) {
            return Err(invalid());
        }
        let m = self.member(by)?;
        let advice = matches!(verdict, Verdict::Concern | Verdict::Clear);
        if (advice && !m.review) || (!advice && (!m.qa || !self.sample())) {
            return Err(denied());
        }
        if let Some(old) = self.review.iter().find(|r| {
            r.version == self.version
                && r.by == by
                && matches!(r.verdict, Verdict::Concern | Verdict::Clear) == advice
        }) {
            return if old.verdict == verdict && old.basis == basis {
                Ok(())
            } else {
                Err(conflict())
            };
        }
        self.review.push(Assessment {
            by: by.into(),
            version: self.version,
            verdict,
            basis,
        });
        Ok(())
    }

    fn verified(&self) -> bool {
        self.sample()
            && self.members.iter().all(|member| {
                let mut challenged = !member.review;
                let mut accepted = !member.qa;
                for check in self
                    .review
                    .iter()
                    .filter(|a| a.version == self.version && a.by == member.pin.id)
                {
                    match check.verdict {
                        Verdict::Clear | Verdict::Concern => challenged = true,
                        Verdict::Pass => accepted = true,
                        Verdict::Unknown | Verdict::Fail => return false,
                    }
                }
                challenged && accepted
            })
    }

    pub(super) fn decide(&mut self, by: &str, decision: Decision, basis: String) -> Result<()> {
        if !self.lead(by) {
            return Err(denied());
        }
        if !valid_text(&basis) {
            return Err(invalid());
        }
        if matches!(
            decision,
            Decision::Advance | Decision::Finish | Decision::Sample
        ) && self.pending_writer()
        {
            return Err(Error::new(
                4,
                "AUTOPILOT_WRITER_PENDING",
                "Check the original writer's receipt and effects before changing the sample.",
            ));
        }
        if decision == Decision::Sample && !self.author_ready(by) {
            return Err(Error::new(
                4,
                "AUTOPILOT_WRITER_REQUIRED",
                "Obtain this stage's result from the assigned writer before presenting a sample.",
            ));
        }
        self.state = match decision {
            Decision::Finish if !self.verified() => {
                return Err(Error::new(
                    4,
                    "AUTOPILOT_EVIDENCE_REQUIRED",
                    "Present the current sample, collect assigned reviews and pass every assigned QA check on this version.",
                ));
            }
            Decision::Finish => State::Finished,
            Decision::AskUser => State::WaitingForUser,
            Decision::End => State::Ended,
            Decision::Advance | Decision::Sample => State::Active,
        };
        let asking = decision == Decision::AskUser;
        let sample_version = (asking && self.sample()).then_some(self.version);
        self.version += 1;
        self.events.push(Event {
            version: self.version,
            decision,
            basis,
            question_id: asking.then(super::uuid),
            contact: asking.then(|| self.owner.id.clone()),
            sample_version,
            answer: None,
            answer_version: None,
        });
        Ok(())
    }
}
