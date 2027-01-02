//! Ephemeral threads have no pageable history. Prove the exact input and
//! terminal turn from one connection. A queue acknowledgement proves neither.
use super::{Report, Server, protocol};
use crate::{Error, Result};
use serde_json::{Value, json};
use std::time::{Duration, Instant};

// The provider reports cumulative counters. Cache and reasoning counts
// describe subsets of the totals and must never be added to them.
fn usage(total: &Value) -> Option<Value> {
    let mut counts = json!({
        "input_tokens": total["inputTokens"].as_u64()?,
        "output_tokens": total["outputTokens"].as_u64()?,
    });
    for (source, field) in [
        ("cachedInputTokens", "cached_input_tokens"),
        ("cacheWriteInputTokens", "cache_write_input_tokens"),
        ("reasoningOutputTokens", "reasoning_output_tokens"),
        ("totalTokens", "total_tokens"),
    ] {
        if let Some(n) = total[source].as_u64() {
            counts[field] = json!(n);
        }
    }
    Some(counts)
}

fn unexpected_item() -> Error {
    Error::new(
        4,
        "JOB_UNEXPECTED_ITEM",
        "Review the original turn and tool effects.",
    )
}

#[derive(Default)]
struct Evidence {
    accepted: bool,
    answer: Option<String>,
    usage: Option<Value>,
}
impl Evidence {
    fn observe(
        &mut self,
        m: &Value,
        thread: &str,
        turn: &str,
        client: &str,
        input: &Value,
    ) -> Result<Option<Report>> {
        let p = &m["params"];
        if p["threadId"].as_str().ok_or_else(protocol)? != thread {
            return Ok(None);
        }
        match m["method"].as_str() {
            Some("turn/completed") => {
                if p["turn"]["id"] != turn || p["turn"]["completedAt"].as_u64().is_none() {
                    return Err(protocol());
                }
                if p["turn"]["status"] == "interrupted" {
                    return Err(Error::new(
                        4,
                        "JOB_INTERRUPTED",
                        "Codex confirmed the turn stopped.",
                    ));
                }
                if p["turn"]["status"] != "completed"
                    || !self.accepted
                    || !p["turn"]["error"].is_null()
                {
                    return Err(protocol());
                }
                Ok(Some(Report {
                    text: self.answer.take().ok_or_else(protocol)?,
                    usage: self.usage.take(),
                }))
            }
            Some("thread/tokenUsage/updated") if p["turnId"] == turn => {
                self.usage = usage(&p["tokenUsage"]["total"]);
                Ok(None)
            }
            Some(method @ ("item/started" | "item/completed")) => {
                if p["turnId"] != turn {
                    return Err(protocol());
                }
                let it = &p["item"];
                // A started item may be incomplete. Reject tools immediately,
                // but require its completed counterpart for any text evidence.
                if method == "item/started" {
                    return match it["type"].as_str() {
                        Some("userMessage") if !self.accepted => Ok(None),
                        Some("reasoning" | "agentMessage") => Ok(None),
                        _ => Err(unexpected_item()),
                    };
                }
                match it["type"].as_str() {
                    Some("userMessage")
                        if !self.accepted
                            && it["clientId"] == client
                            && it["content"] == *input =>
                    {
                        self.accepted = true;
                    }
                    Some("reasoning") => (),
                    Some("agentMessage") if self.accepted && it["phase"] == "commentary" => (),
                    Some("agentMessage")
                        if self.accepted
                            && self.answer.is_none()
                            && (it["phase"] == "final_answer" || it["phase"].is_null()) =>
                    {
                        let text = it["text"]
                            .as_str()
                            .filter(|s| !s.trim().is_empty() && s.len() <= 64 * 1024)
                            .ok_or_else(protocol)?;
                        self.answer = Some(text.into());
                    }
                    _ => return Err(unexpected_item()),
                }
                Ok(None)
            }
            _ => Ok(None),
        }
    }
}
pub(super) fn review(
    s: &mut Server,
    thread: &str,
    client: &str,
    input: &Value,
    cancelled: impl Fn() -> bool,
) -> Result<Report> {
    s.capture = Some(Vec::new());
    let r = s.call(
        "turn/start",
        json!({"threadId":thread,"clientUserMessageId":client,"input":input}),
    )?;
    let tid = r["turn"]["id"]
        .as_str()
        .filter(|id| !id.is_empty())
        .ok_or_else(protocol)?;
    let mut evidence = Evidence::default();
    let mut interrupt = false;
    loop {
        if s.pending.is_some() {
            return Err(Error::new(
                4,
                "JOB_INTERACTION_REQUIRED",
                "This review cannot authorize native prompts.",
            ));
        }
        for event in s.capture.as_mut().ok_or_else(protocol)?.drain(..) {
            if let Some(result) = evidence.observe(&event, thread, tid, client, input)? {
                return Ok(result);
            }
        }
        if Instant::now() >= s.deadline {
            return Err(Error::new(4, "JOB_TIMEOUT", "No confirmed terminal turn."));
        }
        if !interrupt && cancelled() {
            interrupt = true;
            s.deadline = s.deadline.min(Instant::now() + Duration::from_secs(3));
            // A matching RPC rejection may race turn/completed on either
            // side of the reply. Keep listening once, within the stop budget.
            // Transport, identity and protocol failures remain uncertain.
            if let Err(e) = s.call("turn/interrupt", json!({"threadId":thread,"turnId":tid}))
                && !(e.code == "AGENT_HOST_RPC_FAILED" && e.data["method"] == "turn/interrupt")
            {
                return Err(e);
            }
        } else {
            s.poll_review(Duration::from_millis(120))?;
        }
    }
}

#[cfg(test)]
mod tests;
