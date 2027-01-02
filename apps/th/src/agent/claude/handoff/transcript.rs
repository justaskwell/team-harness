//! Evidence of a completed text turn, never proof of who operated the desktop.
use super::invalid;
use crate::{Result, cli::pilot::strict_json};
use serde_json::Value;
use std::{collections::HashSet, path::Path};
use th_mailbox::valid_id;

struct Scope<'a> {
    cwd: &'a str,
    session: &'a str,
    account: &'a str,
    organization: &'a str,
}

// The caller pins the file and exact prefix. Recheck both sides of the boundary
// independently so a partial CLI turn can never be completed by Desktop.
pub(super) fn inspect(
    bytes: &[u8],
    project: &Path,
    session: &str,
    account: &str,
    organization: &str,
    prefix: Option<usize>,
) -> Result<bool> {
    if ![session, account, organization].into_iter().all(valid_id) || !project.is_absolute() {
        return Err(invalid());
    }
    let scope = Scope {
        cwd: project.to_str().ok_or_else(invalid)?,
        session,
        account,
        organization,
    };
    let (original, appended) = bytes
        .split_at_checked(prefix.unwrap_or(bytes.len()))
        .ok_or_else(invalid)?;
    let mut chain = Chain::default();
    if !chain.segment(original, &scope, false)? || !chain.owner {
        return Err(invalid());
    }
    chain.segment(appended, &scope, true)
}

impl Scope<'_> {
    fn matches_owner(&self, row: &Value) -> bool {
        row.get("accountUuid").is_none_or(|id| id == self.account)
            && row
                .get("organizationUuid")
                .is_none_or(|id| id == self.organization)
    }

    fn validate(&self, row: &Value) -> Result<()> {
        let session_matches = match row.get("sessionId") {
            Some(id) => id == self.session,
            None => row["type"] == "file-history-snapshot",
        };
        if !session_matches
            || !self.matches_owner(row)
            || row.get("cwd").is_some_and(|cwd| cwd != self.cwd)
            || [
                "isSidechain",
                "isApiErrorMessage",
                "interruptedByCancel",
                "isMeta",
                "turnCompanion",
                "queueSkipAttachments",
                "queueSkipSlashCommands",
            ]
            .iter()
            .any(|&key| row.get(key).is_some_and(|flag| flag != false))
            || !row["logicalParentUuid"].is_null()
            || !row["parentSessionId"].is_null()
        {
            return Err(invalid());
        }
        Ok(())
    }
}

#[derive(Default)]
struct Chain {
    owner: bool,
    leaf: Option<String>,
    nodes: HashSet<String>,
    prompts: HashSet<String>,
    requests: HashSet<String>,
    responses: HashSet<String>,
}

struct Turn {
    entrypoint: String,
    prompt: Option<String>,
    // A terminal thinking block is not an answer on its own.
    fragment: Option<(String, String)>,
}

impl Chain {
    fn segment(&mut self, bytes: &[u8], scope: &Scope<'_>, desktop: bool) -> Result<bool> {
        if bytes.is_empty() {
            return Ok(false);
        }
        let mut turn: Option<Turn> = None;
        let mut completed = false;
        let mut queued = false;
        let mut dequeued = false;
        for line in bytes
            .strip_suffix(b"\n")
            .ok_or_else(invalid)?
            .split(|c| *c == b'\n')
        {
            let row = strict_json(line).ok_or_else(invalid)?;
            scope.validate(&row)?;
            let kind = row["type"].as_str().ok_or_else(invalid)?;
            if matches!(kind, "user" | "assistant" | "attachment" | "system") {
                self.advance(&row, scope, desktop)?;
            } else if row.get("uuid").is_some()
                || row.get("parentUuid").is_some()
                || (row.get("message").is_some() && kind != "api-request-blob")
            {
                return Err(invalid());
            }
            match kind {
                "session-owner"
                    if row["accountUuid"] == scope.account
                        && row["organizationUuid"] == scope.organization =>
                {
                    self.owner = true;
                }
                "queue-operation" => match row["operation"].as_str() {
                    Some("enqueue") if !queued && !dequeued => queued = true,
                    Some("dequeue") if queued => {
                        queued = false;
                        dequeued = true;
                    }
                    _ => return Err(invalid()),
                },
                "user" if turn.is_none() && !queued => {
                    turn = Some(self.prompt(&row)?);
                    dequeued = false;
                }
                "assistant" => {
                    let active = turn.as_mut().ok_or_else(invalid)?;
                    if self.answer(&row, active)? {
                        turn = None;
                        completed = true;
                    }
                }
                "attachment" | "system" => {
                    if turn.as_ref().is_some_and(|t| t.fragment.is_some()) {
                        return Err(invalid());
                    }
                    check_bridge(&row, scope)?;
                }
                "last-prompt"
                    if row.get("leafUuid").is_none_or(|id| {
                        id.as_str().is_some() && id.as_str() == self.leaf.as_deref()
                    }) => {}
                // Wire snapshots can contain copies of messages. They never count as turns.
                "api-request-route"
                | "api-request-blob"
                | "api-request-shape"
                | "api-request"
                | "atis-latch"
                | "cost-state"
                | "mode"
                | "agent-name"
                | "custom-title"
                | "file-history-snapshot" => {}
                _ => return Err(invalid()),
            }
        }
        if turn.is_some() || queued || dequeued {
            return Err(invalid());
        }
        Ok(completed)
    }

    fn advance(&mut self, row: &Value, scope: &Scope<'_>, desktop: bool) -> Result<()> {
        let id = row["uuid"].as_str().ok_or_else(invalid)?;
        let parent = row.get("parentUuid").ok_or_else(invalid)?;
        let linked = match &self.leaf {
            Some(previous) => parent == previous.as_str(),
            None => parent.is_null(),
        };
        if !valid_id(id)
            || !self.nodes.insert(id.to_owned())
            || !linked
            || row["cwd"] != scope.cwd
            || row["isSidechain"] != false
            || !matches!(
                (desktop, row["entrypoint"].as_str()),
                (false, Some("cli" | "sdk-cli")) | (true, Some("claude-desktop"))
            )
        {
            return Err(invalid());
        }
        self.leaf = Some(id.to_owned());
        Ok(())
    }

    fn prompt(&mut self, row: &Value) -> Result<Turn> {
        let source = &row["promptSource"];
        let origin = &row["origin"];
        let entrypoint = row["entrypoint"].as_str().ok_or_else(invalid)?;
        let direct = if entrypoint == "sdk-cli" {
            row["turnOrigin"] == "sdk" && source == "sdk" && origin.is_null()
        } else {
            row["turnOrigin"] == "human"
                && origin["kind"] == "human"
                && origin["from"].is_null()
                && (source.is_null()
                    || source == "typed"
                    || (entrypoint == "claude-desktop" && source == "sdk"))
        };
        if !direct || row["message"]["role"] != "user" || !valid_prompt(&row["message"]["content"])
        {
            return Err(invalid());
        }
        let prompt = row
            .get("promptId")
            .map(|id| {
                let key = id.as_str().filter(|s| valid_id(s)).ok_or_else(invalid)?;
                self.prompts
                    .insert(key.to_owned())
                    .then(|| key.to_owned())
                    .ok_or_else(invalid)
            })
            .transpose()?;
        check_references(row, prompt.as_deref())?;
        Ok(Turn {
            entrypoint: entrypoint.to_owned(),
            prompt,
            fragment: None,
        })
    }

    fn answer(&mut self, row: &Value, turn: &mut Turn) -> Result<bool> {
        check_references(row, turn.prompt.as_deref())?;
        let msg = &row["message"];
        if row["entrypoint"] != turn.entrypoint.as_str()
            || msg["role"] != "assistant"
            || msg["stop_reason"] != "end_turn"
            || msg["model"] == "<synthetic>"
            || row
                .get("apiBlockIndex")
                .is_some_and(|i| i.as_u64() != Some(u64::from(turn.fragment.is_some())))
        {
            return Err(invalid());
        }
        let [part] = msg["content"].as_array().ok_or_else(invalid)?.as_slice() else {
            return Err(invalid());
        };
        let request = row.get("requestId").map(identifier).transpose()?;
        let response = msg.get("id").map(identifier).transpose()?;
        if let Some((req, res)) = &turn.fragment {
            if request != Some(req.as_str()) || response != Some(res.as_str()) {
                return Err(invalid());
            }
        } else if request.is_some_and(|id| !self.requests.insert(id.to_owned()))
            || response.is_some_and(|id| !self.responses.insert(id.to_owned()))
        {
            return Err(invalid());
        }
        match part["type"].as_str() {
            Some("thinking" | "redacted_thinking") if turn.fragment.is_none() => {
                turn.fragment = Some((
                    request.ok_or_else(invalid)?.to_owned(),
                    response.ok_or_else(invalid)?.to_owned(),
                ));
                Ok(false)
            }
            Some("text") if part["text"].as_str().is_some_and(|s| !s.trim().is_empty()) => Ok(true),
            _ => Err(invalid()),
        }
    }
}

fn check_bridge(row: &Value, scope: &Scope<'_>) -> Result<()> {
    if row.get("message").is_some() {
        return Err(invalid());
    }
    if row["type"] == "attachment" {
        let data = &row["attachment"];
        if !scope.matches_owner(data)
            || (identifier(&data["type"])? == "credential_org"
                && data["organizationUuid"] != scope.organization)
        {
            return Err(invalid());
        }
    } else if !matches!(
        row["subtype"].as_str(),
        Some("turn_duration" | "stop_hook_summary")
    ) || row["preventedContinuation"] == true
        || row["level"] == "error"
        || row
            .get("hookErrors")
            .is_some_and(|errors| !errors.as_array().is_some_and(Vec::is_empty))
    {
        return Err(invalid());
    }
    Ok(())
}

fn identifier(value: &Value) -> Result<&str> {
    value
        .as_str()
        .filter(|s| {
            !s.is_empty() && !s.contains(char::is_whitespace) && !s.contains(char::is_control)
        })
        .ok_or_else(invalid)
}

fn check_references(row: &Value, prompt: Option<&str>) -> Result<()> {
    for id in ["promptId", "turnPromptId"]
        .iter()
        .filter_map(|&key| row.get(key))
    {
        if prompt.is_none() || id.as_str() != prompt {
            return Err(invalid());
        }
    }
    Ok(())
}

fn text(part: &Value) -> Option<&str> {
    if part["type"] == "text" {
        part["text"].as_str()
    } else {
        None
    }
}

fn valid_prompt(content: &Value) -> bool {
    let body = if let Some(s) = content.as_str() {
        s
    } else if let Some((last, reminders)) = content.as_array().and_then(|parts| parts.split_last())
    {
        for part in reminders {
            let Some(inner) = text(part)
                .and_then(|s| s.trim().strip_prefix("<system-reminder>"))
                .and_then(|s| s.strip_suffix("</system-reminder>"))
            else {
                return false;
            };
            if inner.contains("<system-reminder>") || inner.contains("</system-reminder>") {
                return false;
            }
        }
        let Some(s) = text(last) else { return false };
        s
    } else {
        return false;
    }
    .trim_start();
    !body.is_empty()
        && !body.starts_with("[th]")
        && !body.starts_with("<system-reminder>")
        && !body.starts_with("Another Claude session sent a message:")
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const SESSION: &str = "11111111-1111-4111-8111-111111111111";
    const ACCOUNT: &str = "22222222-2222-4222-8222-222222222222";
    const ORG: &str = "33333333-3333-4333-8333-333333333333";

    fn id(n: u32) -> String {
        format!("00000000-0000-4000-8000-{n:012}")
    }

    fn owner() -> Value {
        json!({"type":"session-owner","sessionId":SESSION,"accountUuid":ACCOUNT,"organizationUuid":ORG})
    }

    fn node(n: u32, kind: &str, entry: &str) -> Value {
        json!({"type":kind, "entrypoint":entry, "sessionId":SESSION, "cwd":"/qa", "isSidechain":false,
            "uuid":id(n), "parentUuid":(n > 1).then(||id(n-1))})
    }

    fn pair(n: u32, entry: &str) -> [Value; 2] {
        let mut user = node(n, "user", entry);
        user["promptId"] = json!(id(n + 100));
        user["turnPromptId"] = json!(id(n + 100));
        user["message"] = json!({"role":"user","content":"Check the total."});
        if entry == "sdk-cli" {
            user["turnOrigin"] = json!("sdk");
            user["promptSource"] = json!("sdk");
        } else {
            user["turnOrigin"] = json!("human");
            user["origin"] = json!({"kind":"human"});
            user["promptSource"] = json!(if entry == "cli" { "typed" } else { "sdk" });
        }
        let mut assistant = node(n + 1, "assistant", entry);
        assistant["requestId"] = json!(format!("req-{n}"));
        assistant["message"] = json!({"id":format!("msg-{n}"),"role":"assistant",
            "stop_reason":"end_turn", "content":[{"type":"text","text":"Verified."}]});
        [user, assistant]
    }

    fn records() -> Vec<Value> {
        let mut rows = vec![owner()];
        rows.extend(pair(1, "sdk-cli"));
        rows.extend(pair(3, "claude-desktop"));
        rows
    }

    fn encode(rows: &[Value]) -> Vec<u8> {
        let mut out = vec![];
        for row in rows {
            serde_json::to_writer(&mut out, row).unwrap();
            out.push(b'\n');
        }
        out
    }

    fn check(bytes: &[u8], prefix: Option<usize>) -> Result<bool> {
        inspect(bytes, Path::new("/qa"), SESSION, ACCOUNT, ORG, prefix)
    }

    fn verify(rows: &[Value], first: usize) -> Result<bool> {
        check(&encode(rows), Some(encode(&rows[..first]).len()))
    }

    #[test]
    fn only_a_completed_append_proves_continuation() {
        let rows = records();
        let bytes = encode(&rows[..3]);
        assert!(!check(&bytes, None).unwrap());
        assert!(!verify(&rows[..3], 3).unwrap());
        assert!(verify(&rows, 3).unwrap());
        assert!(check(&encode(&rows), None).is_err());
        assert!(check(&bytes, Some(bytes.len() - 1)).is_err());
        assert!(check(&bytes, Some(bytes.len() + 1)).is_err());
        assert!(check(&bytes[..bytes.len() - 1], None).is_err());
        assert!(verify(&rows, 2).is_err());
        assert!(verify(&rows[..4], 3).is_err());
        assert!(verify(&rows[1..], 2).is_err());
        let mut multi = vec![owner()];
        multi.extend(pair(1, "cli"));
        multi.extend(pair(3, "cli"));
        multi.extend(pair(5, "claude-desktop"));
        multi.extend(pair(7, "claude-desktop"));
        assert!(verify(&multi, 5).unwrap());
        assert!(verify(&multi[..8], 5).is_err());
        assert!(verify(&multi, 3).is_err());
        let mut desktop = vec![owner()];
        desktop.extend(pair(1, "claude-desktop"));
        assert!(check(&encode(&desktop), None).is_err());
    }

    #[test]
    fn metadata_and_wire_copies_never_supply_a_turn() {
        let mut rows = records();
        rows.truncate(3);
        rows.push(owner());
        rows.push(json!({"type":"mode","sessionId":SESSION,"mode":"default"}));
        rows.push(
            json!({"type":"api-request-blob","sessionId":SESSION,"message":rows[2]["message"]}),
        );
        assert!(!verify(&rows, 3).unwrap());
        rows.push(json!({"type":"queue-operation","sessionId":SESSION,"operation":"enqueue"}));
        assert!(verify(&rows, 3).is_err());
        rows.push(json!({"type":"queue-operation","sessionId":SESSION,"operation":"dequeue"}));
        assert!(verify(&rows, 3).is_err());
        rows.extend(pair(3, "claude-desktop"));
        assert!(verify(&rows, 3).unwrap());
        rows[3]["organizationUuid"] = json!(ACCOUNT);
        assert!(verify(&rows, 3).is_err());
        rows[3] = json!({"type":"unexpected","sessionId":SESSION});
        assert!(verify(&rows, 3).is_err());
    }

    #[test]
    fn one_terminal_response_may_span_two_linked_records() {
        let mut rows = records();
        rows.truncate(3);
        let mut attachment = node(3, "attachment", "sdk-cli");
        attachment["attachment"] = json!({"type":"credential_org","organizationUuid":ORG});
        rows.push(attachment);
        let mut system = node(4, "system", "sdk-cli");
        system["subtype"] = json!("stop_hook_summary");
        rows.push(system);
        let [mut user, mut reply] = pair(5, "claude-desktop");
        user["message"]["content"] = json!([
            {"type":"text","text":"<system-reminder>context</system-reminder>"},
            {"type":"text","text":"Check again."}]);
        let mut thinking = reply.clone();
        thinking["message"]["content"] = json!([{"type":"thinking"}]);
        thinking["apiBlockIndex"] = json!(0);
        reply["apiBlockIndex"] = json!(1);
        reply["uuid"] = json!(id(7));
        reply["parentUuid"] = json!(id(6));
        rows.extend([user, thinking, reply]);
        assert!(verify(&rows, 5).unwrap());
        assert!(verify(&rows[..7], 5).is_err());
        for (i, path, value) in [
            (3, "/attachment/organizationUuid", json!(ACCOUNT)),
            (4, "/parentUuid", json!(id(1))),
            (5, "/message/content/0/text", json!("extra prompt")),
            (6, "/message/stop_reason", Value::Null),
            (6, "/message/id", json!("other")),
            (7, "/requestId", json!("other")),
            (7, "/apiBlockIndex", json!(0)),
            (7, "/parentUuid", json!(id(5))),
            (7, "/message/content/0/type", json!("tool_use")),
        ] {
            let mut bad = rows.clone();
            *bad[i].pointer_mut(path).unwrap() = value;
            assert!(verify(&bad, 5).is_err(), "{path}");
        }
    }

    #[test]
    fn reject_forks_replays_conflicting_sources_and_failures() {
        for (i, key, value) in [
            (0, "accountUuid", json!(ORG)),
            (1, "turnOrigin", json!("human")),
            (2, "entrypoint", json!("cli")),
            (3, "uuid", json!(id(1))),
            (3, "parentUuid", json!(id(1))),
            (3, "isSidechain", json!(true)),
            (3, "cwd", json!("/other")),
            (3, "sessionId", json!(ORG)),
            (3, "promptSource", json!("system")),
            (3, "turnPromptId", json!(id(101))),
            (3, "origin", json!({"kind":"human","from":"peer"})),
            (
                3,
                "message",
                json!({"role":"user","content":" [th] Question"}),
            ),
            (3, "interruptedByCancel", json!(true)),
            (4, "isApiErrorMessage", json!(true)),
            (4, "requestId", json!("req-1")),
            (
                4,
                "message",
                json!({"role":"assistant","content":[{"type":"text","text":"x"}],"stop_reason":"refusal"}),
            ),
        ] {
            let mut bad = records();
            bad[i][key] = value;
            assert!(verify(&bad, 3).is_err(), "{key}");
        }
        let rows = records();
        let mut bytes = encode(&rows[..3]);
        let prefix = bytes.len();
        bytes.extend_from_slice(b"{\"type\":\"unexpected\",");
        bytes.extend_from_slice(&encode(&rows[3..])[1..]);
        assert!(check(&bytes, Some(prefix)).is_err());
    }
}
