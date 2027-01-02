//! Classify only the latest live user input. A matching string in an
//! assistant message, a tool output or an older turn carries no authority.
use super::{Reader, approval, busy, history, ongoing, protocol, text};
use crate::agent::{autopilot::Direct, endpoint::AutopilotOrigin};
use crate::{Error, Result, agent::store::denied, cli::pilot};
use serde_json::Value;
use sha2::{Digest, Sha256};

impl Reader {
    pub(in crate::agent) fn autopilot_input(&mut self, thread: &str) -> Result<AutopilotOrigin> {
        if self.info["id"] != thread {
            return Err(denied());
        }
        let (turns, _) = history(&mut self.server, thread, None)?;
        if self.server.pending.is_some() {
            return Err(approval());
        }
        classify(&self.info, &turns)
    }
}

fn classify(info: &Value, turns: &[Value]) -> Result<AutopilotOrigin> {
    let turn = turns.first().ok_or_else(denied)?;
    let id = turn["id"]
        .as_str()
        .filter(|v| !v.is_empty())
        .ok_or_else(protocol)?;
    if info["status"]["type"] == "idle"
        || !busy(info, turns)?
        || !ongoing(turn)
        || !turn["completedAt"].is_null()
    {
        return Err(denied());
    }
    let items = turn["items"].as_array().ok_or_else(protocol)?;
    // A delegation can be the initial input of a new thread or a follow-up
    // in an existing one. Neither the tool result nor a steer proves consent.
    if items.first().is_some_and(|item| {
        item["type"] == "functionCallOutput"
            && item["namespace"] == "codex_app"
            && item["kind"] == "delegation"
            && matches!(
                item["name"].as_str(),
                Some("create_thread" | "send_message_to_thread")
            )
    }) {
        return Err(Error::new(
            3,
            "AUTOPILOT_DIRECT_INPUT_REQUIRED",
            pilot::DIRECT_INPUT,
        ));
    }
    let mut messages = items.iter().filter(|item| item["type"] == "userMessage");
    let input = messages.next().ok_or_else(denied)?;
    // A steer must not turn a restricted peer call into an ordinary call.
    // Ambiguous multi-input turns need a fresh, unambiguous instruction.
    if messages.next().is_some() {
        return Err(denied());
    }
    let content = &input["content"];
    let parts = content.as_array().ok_or_else(protocol)?;
    let mut lines = parts
        .iter()
        .filter(|v| v["type"] == "text")
        .filter_map(|v| v["text"].as_str())
        .map(str::trim)
        .filter(|v| !v.is_empty());
    let first = lines.next().ok_or_else(denied)?;
    if !first.starts_with("[th]") && !lines.any(|s| s.starts_with("[th]")) {
        // Tool results and assistant progress may change during preflight.
        // Only the original user message and its enclosing turn must match.
        let fingerprint = |id: &str, message: &Value| -> Result<String> {
            Ok(format!(
                "{:x}",
                Sha256::digest(serde_json::to_vec(&(id, message))?)
            ))
        };
        let previous = turns.get(1).and_then(|prior| {
            if prior["status"] != "completed" || prior["id"] == id {
                return None;
            }
            let mut users = prior["items"]
                .as_array()?
                .iter()
                .filter(|item| item["type"] == "userMessage");
            let message = users.next()?;
            if users.next().is_some() {
                return None;
            }
            fingerprint(prior["id"].as_str()?, message).ok()
        });
        // An interrupted turn can remain observable until its completion
        // timestamp arrives. It cannot authorize a product decision.
        let body = text(content)
            .filter(|_| turn["status"] == "inProgress" && input["clientId"].is_null())
            .map(Direct::fingerprint);
        return Ok(AutopilotOrigin::Direct(Direct {
            turn: fingerprint(id, input)?,
            previous,
            body,
        }));
    }
    let body = text(content).ok_or_else(denied)?;
    let request = body
        .strip_prefix("[th] local Question ")
        .or_else(|| body.strip_prefix("[th] local Reply "))
        .and_then(|rest| rest.split_once(' '))
        .map(|(request, _)| request)
        .filter(|id| th_mailbox::valid_id(id))
        .ok_or_else(denied)?;
    let attempt = input["clientId"]
        .as_str()
        .filter(|id| th_mailbox::valid_id(id))
        .ok_or_else(denied)?;
    if turns.iter().skip(1).any(|older| {
        older["items"].as_array().is_some_and(|items| {
            items
                .iter()
                .any(|item| item["type"] == "userMessage" && item["clientId"] == attempt)
        })
    }) {
        return Err(denied());
    }
    Ok(AutopilotOrigin::Codex {
        request: request.to_owned(),
        attempt: attempt.to_owned(),
        turn: id.to_owned(),
        body: body.to_owned(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const REQUEST: &str = "ab8be2da-55cd-4613-a032-ae5a2d8a851d";
    const ATTEMPT: &str = "a714e8f6-07da-4d63-862d-79f576025a24";

    fn turn(body: &str) -> Value {
        json!({"id":"original","itemsView":"full","status":"inProgress","completedAt":null,
        "items":[{"type":"userMessage","clientId":ATTEMPT,"content":[
            {"type":"text","text":body,"text_elements":[]}
        ]}]})
    }

    #[test]
    fn only_active_local_references_can_select_the_pilot_request() {
        let info = json!({"status":{"type":"active","activeFlags":[]}});
        let check = |turn| classify(&info, &[turn]);
        let mut ordinary = turn("Coordinate this project");
        ordinary["items"][0]["clientId"] = Value::Null;
        assert!(check(ordinary.clone()).unwrap().request().is_none());
        for kind in ["Question", "Reply"] {
            let body = format!("[th] local {kind} {REQUEST} (attempt {ATTEMPT})");
            let incoming = turn(&body);
            let AutopilotOrigin::Codex {
                request,
                attempt,
                turn: id,
                body: saved,
            } = check(incoming.clone()).unwrap()
            else {
                panic!("expected a native peer")
            };
            assert_eq!(request, REQUEST);
            assert_eq!(attempt, ATTEMPT);
            assert_eq!(id, "original");
            assert_eq!(saved, body);
            let mut duplicate = incoming.clone();
            duplicate["id"] = json!("later");
            assert!(classify(&info, &[duplicate, incoming.clone()]).is_err());
            let mut pasted = incoming.clone();
            pasted["items"][0]["clientId"] = Value::Null;
            assert!(check(pasted).is_err());
            let mut steer = incoming;
            steer["items"]
                .as_array_mut()
                .unwrap()
                .push(ordinary["items"][0].clone());
            assert!(check(steer).is_err());
        }
        for prefix in [
            "team Question",
            "team Reply",
            "local Notice",
            "local Invalid",
        ] {
            assert!(check(turn(&format!("[th] {prefix} {REQUEST} text"))).is_err());
        }
        assert!(check(turn("[th] local Question invalid")).is_err());
        assert!(check(turn("")).is_err());
        assert!(classify(&info, &[]).is_err());
    }

    #[test]
    fn codex_thread_delegation_cannot_become_a_direct_or_peer_input() {
        let info = json!({"status":{"type":"active","activeFlags":[]}});
        let check = |turn| classify(&info, &[turn]);
        for name in ["create_thread", "send_message_to_thread"] {
            let item = json!({"type":"functionCallOutput","namespace":"codex_app",
                "kind":"delegation","name":name,"output":"private-marker"});
            let mut delegated = turn("");
            delegated["items"] = json!([item,{"type":"agentMessage"}]);
            let error = check(delegated.clone()).err().unwrap();
            assert_eq!(error.exit, 3);
            assert_eq!(error.code, "AUTOPILOT_DIRECT_INPUT_REQUIRED");
            assert!(error.message.contains("coordinate"));
            assert!(!error.response().to_string().contains("private-marker"));
            for key in ["namespace", "kind", "name", "type"] {
                let mut unrelated = delegated.clone();
                unrelated["items"][0][key] = json!("unrelated");
                assert_eq!(
                    check(unrelated).err().unwrap().code,
                    "AGENT_ACCESS_REQUIRED"
                );
            }
            let mut direct = turn("Coordinate a review");
            delegated["items"]
                .as_array_mut()
                .unwrap()
                .push(direct["items"][0].clone());
            assert!(check(delegated).is_err());
            direct["items"].as_array_mut().unwrap().push(item);
            assert!(check(direct).unwrap().request().is_none());
        }
    }

    #[test]
    fn missing_approval_or_stop_proof_never_falls_back_to_regular_input() {
        let mut t = turn("Coordinate this project");
        let live = json!({"type":"active","activeFlags":[]});
        let inspect =
            |status, turn: &Value| classify(&json!({"status":status}), std::slice::from_ref(turn));
        for status in [
            json!({"type":"active","activeFlags":["waitingOnApproval"]}),
            json!({"type":"active"}),
            json!({"type":"idle"}),
        ] {
            assert!(inspect(status, &t).is_err());
        }
        t["status"] = json!("interrupted");
        assert!(
            inspect(json!({"type":"notLoaded"}), &t)
                .unwrap()
                .request()
                .is_none()
        );
        t["completedAt"] = json!(123);
        assert!(inspect(live.clone(), &t).is_err());
        t["status"] = json!("completed");
        assert!(inspect(live, &t).is_err());
    }
}
