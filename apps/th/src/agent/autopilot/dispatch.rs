//! Reserve the exact message before waking anyone. A failed save can only
//! resume under the original request ID and fingerprint.
use super::super::{Send, message_text, stage};
use super::{
    Error, Pin, Record, Registry, Result, Task, conflict, denied, digest, invalid, parse,
    valid_text,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

#[derive(Clone, Copy, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "snake_case")]
pub(super) enum Purpose {
    Coordinate,
    Develop,
    Review,
    Qa,
    Consult,
}

#[derive(PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Request {
    id: String,
    from: String,
    to: String,
    version: u64,
    purpose: Purpose,
    fingerprint: String,
}
impl Request {
    fn corresponds(&self, r: &Record, run: &str) -> bool {
        r.autopilot.as_deref() == Some(run)
            && r.exchange.sender.peer_id == self.from
            && r.exchange.recipient.peer_id == self.to
            && r.id() == self.id
    }
    fn settled(&self, task: &Task) -> bool {
        Record::get(&self.id).is_ok_and(|r| {
            r.autopilot.as_ref() == Some(&task.run)
                && task.request(&r) == Some(self)
                && r.shutdown().is_none()
                && r.answer.as_ref().is_some_and(|a| a.outcome == "answered")
                && (!r.inactive() || self.expired_after_decision(task, &r))
        })
    }

    // Expiry closes delivery. It cannot reopen a writer obligation already
    // checked by the decision that ended this exact stage.
    fn expired_after_decision(&self, task: &Task, r: &Record) -> bool {
        self.version < task.version
            && task.events.iter().any(|e| e.cleared_writer(self.version))
            && r.expired()
            && !r.withdrawn
            && !r.exchange.cancelled
            && !r.exchange.retired
            && [&r.question, &r.response]
                .into_iter()
                .flatten()
                .all(|a| !matches!(a.stage.as_str(), "pending_approval" | "stopped"))
    }

    pub(super) fn view(&self, run: &str) -> Value {
        let stage = match Record::load(&self.id) {
            Ok(Some(r))
                if self.corresponds(&r, run)
                    && digest(&r.exchange.text).is_ok_and(|s| s == self.fingerprint) =>
            {
                stage(&r).to_owned()
            }
            Ok(None) => "unconfirmed".into(),
            _ => "inspect".into(),
        };
        json!({"request_id":self.id,"from":self.from,"to":self.to,"purpose":self.purpose,
            "version":self.version,"delivery":stage})
    }
}

impl Task {
    // A lead cannot present someone else's work without their current receipt.
    pub(super) fn author_ready(&self, lead: &str) -> bool {
        !self.members.iter().any(|m| m.write && m.pin.id != lead)
            || self.requests.iter().any(|q| {
                q.purpose == Purpose::Develop && q.version == self.version && q.settled(self)
            })
    }

    pub(super) fn pending_writer(&self) -> bool {
        self.requests
            .iter()
            .any(|q| q.purpose == Purpose::Develop && !q.settled(self))
    }

    fn route(&self, from: &str, to: &str, purpose: Purpose) -> Result<()> {
        let m = self.member(to)?;
        let allowed = match purpose {
            Purpose::Coordinate => self.owner.id == from && m.lead,
            _ if !self.lead(from) => false,
            Purpose::Develop => m.write && self.mode == super::Mode::Develop && !self.sample(),
            Purpose::Review => m.review,
            Purpose::Qa => m.qa && self.sample(),
            Purpose::Consult => true,
        };
        if !allowed || from == to {
            return Err(denied());
        }
        Ok(())
    }

    pub(super) fn permits(&self, reg: &Registry, r: &Record) -> bool {
        self.require(reg, self.version).is_ok()
            && self.request(r).is_some_and(|q| {
                if self.deciding_reply.as_deref() == Some(r.id())
                    && q.version.checked_add(1) == Some(self.version)
                    && r.answer.is_some()
                    && self.lead(&q.from)
                {
                    // The native reply is already running on the lead. An older
                    // attempt or another participant cannot use this continuation.
                    return r.response.as_ref().is_some_and(|a| a.submitted);
                }
                // Leadership is a task assignment. Other questions concern a single sample.
                (q.version == self.version
                    || q.purpose == Purpose::Coordinate
                        && !self.events.iter().any(|e| e.pauses(q.version)))
                    && self.route(&q.from, &q.to, q.purpose).is_ok()
            })
    }

    pub(super) fn request(&self, r: &Record) -> Option<&Request> {
        if r.route.is_some() || r.invitation.is_some() || r.exchange.kind != "ask" {
            return None;
        }
        let q = self.requests.iter().find(|q| q.id == r.id())?;
        let matches = |id: &str, profile: &th_mailbox::Profile, b: &Option<super::Binding>| {
            let pin = if self.owner.id == id {
                &self.owner
            } else if let Ok(member) = self.member(id) {
                &member.pin
            } else {
                return false;
            };
            profile.peer_id == pin.id
                && profile.revision == pin.revision
                && b.as_ref() == Some(&pin.binding)
        };
        (matches(&q.from, &r.exchange.sender, &r.sender)
            && matches(&q.to, &r.exchange.recipient, &r.recipient)
            && digest(&r.exchange.text).is_ok_and(|s| s == q.fingerprint))
        .then_some(q)
    }

    pub(super) fn reserve(
        &mut self,
        reg: &Registry,
        actor: &Pin,
        to: &str,
        purpose: Purpose,
        text: &str,
        id: &str,
    ) -> Result<Send> {
        let id = parse(id)?;
        self.route(&actor.id, to, purpose)?;
        if !valid_text(text) {
            return Err(invalid());
        }
        let recipient = self.member(to)?;
        recipient.pin.live(reg)?;
        let purpose_label = serde_json::to_value(purpose)?;
        let text = message_text(format!(
            "Autopilot {} v{} {} {:?}. Verify the current task and this request. No new authority.\n{}",
            self.run,
            self.version,
            purpose_label.as_str().ok_or_else(invalid)?,
            self.mode,
            text
        ))?;
        let request = Request {
            id: id.clone(),
            from: actor.id.clone(),
            to: to.into(),
            version: self.version,
            purpose,
            fingerprint: digest(&text)?,
        };
        if let Some(prior) = self.requests.iter().find(|q| q.id == id) {
            if prior != &request {
                return Err(conflict());
            }
        } else {
            if (purpose == Purpose::Develop && self.pending_writer())
                || (purpose == Purpose::Coordinate
                    && self
                        .requests
                        .iter()
                        .any(|q| q.purpose == Purpose::Coordinate))
            {
                return Err(conflict());
            }
            if self.remaining == 0 {
                return Err(Error::new(
                    4,
                    "AUTOPILOT_LIMIT",
                    "Stop at the agreed dispatch limit.",
                ));
            }
            if Record::load(&id)?.is_some()
                || Record::compacted(&id)?
                || super::super::invite::reserved(&id)?
            {
                return Err(conflict());
            }
            self.remaining -= 1;
            self.requests.push(request);
        }
        Ok(Send {
            invitation: None,
            id,
            kind: "ask".into(),
            text,
            target: to.into(),
            team: None,
            binding: actor.binding.clone(),
        })
    }
}
