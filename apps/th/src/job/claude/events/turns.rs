use super::{Turn, check, field, invalid};
use crate::Result;
use serde_json::{Value, json};
use std::collections::{HashSet, VecDeque};
use th_mailbox::valid_id;

#[derive(Default)]
pub(super) struct Turns {
    pub(super) records: Vec<Turn>,
    active: Option<Active>,
    ids: HashSet<String>,
    next_user: Option<String>,
    last_request: Option<String>,
    queue: VecDeque<String>,
    dequeued: usize,
}

struct Active {
    prompt_id: String,
    model: Option<String>,
    fragment: Option<Fragment>,
}

struct Fragment {
    request: String,
    response: String,
    terminal: bool,
    aborted: bool,
}

impl Turns {
    // A dequeue can precede the terminal text of the previous turn. It is
    // still pending until the exact queued input appears on the main chain.
    pub(super) fn pending(&self) -> usize {
        self.queue.len().max(usize::from(self.next_user.is_some()))
    }

    pub(super) fn accept(&mut self, row: &Value, kind: &str) -> Result<()> {
        match kind {
            "queue-operation" => match field(&row["operation"])? {
                "enqueue" => self.queue.push_back(field(&row["content"])?.to_owned()),
                "dequeue" if self.dequeued < self.queue.len() && row.get("content").is_none() => {
                    self.dequeued += 1;
                }
                _ => return Err(invalid()),
            },
            "file-history-snapshot" => {
                let id = field(&row["messageId"])?;
                check(
                    valid_id(id)
                        && self.next_user.is_none()
                        && row["isSnapshotUpdate"] == false
                        && row["snapshot"]["messageId"] == id
                        && row["snapshot"]["trackedFileBackups"]
                            .as_object()
                            .is_some_and(serde_json::Map::is_empty),
                )?;
                self.next_user = Some(id.to_owned());
            }
            "user" if row.get("rowSource").is_some() => self.interrupt(row)?,
            "user" => self.prompt(row)?,
            "assistant" => self.assistant(row)?,
            "api-request" => {
                let active = self.active.as_mut().ok_or_else(invalid)?;
                let id = field(&row["id"])?;
                let params = &row["params"];
                check(
                    active.model.is_none()
                        && valid_id(id)
                        && self.ids.insert(id.to_owned())
                        && row.get("base").map_or(self.last_request.is_none(), |base| {
                            base.as_str() == self.last_request.as_deref()
                        })
                        && params
                            .get("tools")
                            .is_none_or(|v| v.as_array().is_some_and(Vec::is_empty)),
                )?;
                active.model = Some(field(&params["model"])?.to_owned());
                self.last_request = Some(id.to_owned());
            }
            // Wire copies are not additional prompts or answers.
            "api-request-shape" if self.active.is_some() => {
                check(row["shape"]["tools"].as_array().is_some_and(Vec::is_empty))?;
            }
            "api-request-blob" if self.active.is_some() => check(
                matches!(row["message"]["role"].as_str(), Some("user" | "system"))
                    && row["message"]["content"]
                        .as_array()
                        .is_some_and(|parts| parts.iter().all(|p| p["type"] == "text")),
            )?,
            _ => return Err(invalid()),
        }
        Ok(())
    }

    pub(super) fn system(&self, row: &Value) -> Result<()> {
        check(self.active.is_none() && self.records.last().is_some_and(|t| t.answer.is_some()))?;
        match field(&row["subtype"])? {
            "turn_duration" => check(
                row["level"].is_null()
                    && row["content"].is_null()
                    && row["durationMs"].as_u64().is_some(),
            ),
            // With slash commands disabled the native CLI can log this
            // rejected exit request. Other warnings invalidate the transcript.
            "informational" => {
                check(row["level"] == "warning" && row["content"] == "Unknown command: /exit")
            }
            _ => Err(invalid()),
        }
    }

    fn prompt(&mut self, row: &Value) -> Result<()> {
        let id = field(&row["promptId"])?;
        let text = field(&row["message"]["content"])?;
        let origin = field(&row["promptSource"])?;
        let index = self.records.len() + 1;
        check(
            self.active.is_none()
                && valid_id(id)
                && self.ids.insert(id.to_owned())
                && row["turnPromptId"] == id
                && self.next_user.as_deref() == row["uuid"].as_str()
                && row["origin"] == json!({"kind":"human"})
                && row["turnOrigin"] == "human"
                && row["permissionMode"] == "dontAsk"
                && row["message"]["role"] == "user"
                && row.get("interruptedMessageId").is_none()
                && row["turnPosition"]["promptIndex"] == index
                && row["turnPosition"]["turnIndex"] == index,
        )?;
        match origin {
            "typed" => check(self.queue.is_empty() && row.get("queueSkipSlashCommands").is_none())?,
            "queued" => {
                check(
                    self.dequeued > 0
                        && row["queueSkipSlashCommands"] == true
                        && self.queue.pop_front().as_deref() == Some(text),
                )?;
                self.dequeued -= 1;
            }
            _ => return Err(invalid()),
        }
        self.next_user = None;
        self.active = Some(Active {
            prompt_id: id.to_owned(),
            model: None,
            fragment: None,
        });
        self.records.push(Turn {
            prompt: text.to_owned(),
            origin: origin.to_owned(),
            answer: None,
            interrupted: false,
            usage: None,
        });
        Ok(())
    }

    fn interrupt(&mut self, row: &Value) -> Result<()> {
        let active = self.active.take().ok_or_else(invalid)?;
        let fragment = active.fragment.ok_or_else(invalid)?;
        check(
            fragment.aborted
                && row["rowSource"] == "harness"
                && row["interruptedMessageId"] == fragment.response
                && row["promptId"] == active.prompt_id
                && row
                    .get("turnPromptId")
                    .is_none_or(|v| v == active.prompt_id.as_str())
                && row.get("origin").is_none()
                && row.get("promptSource").is_none()
                && row.get("turnOrigin").is_none()
                && row["message"]
                    == json!({"role":"user","content":[{"type":"text","text":"[Request interrupted by user]"}]}),
        )?;
        self.records.last_mut().ok_or_else(invalid)?.interrupted = true;
        Ok(())
    }

    fn assistant(&mut self, row: &Value) -> Result<()> {
        let active = self.active.as_mut().ok_or_else(invalid)?;
        let msg = &row["message"];
        let model = active.model.as_deref().ok_or_else(invalid)?;
        let request = field(&row["requestId"])?;
        let response = field(&msg["id"])?;
        let terminal = msg["stop_reason"] == "end_turn";
        let aborted = row["isAbortedMidStream"] == true;
        check(
            model.starts_with("claude-")
                && msg["model"] == model
                && row["requestedModel"] == model
                && row["requestRef"].as_str() == self.last_request.as_deref()
                && msg["role"] == "assistant"
                && msg["type"] == "message"
                && (terminal || msg.get("stop_reason").is_some_and(Value::is_null))
                && row.get("isAbortedMidStream").is_none_or(Value::is_boolean)
                && !(aborted && terminal)
                && row["apiBlockIndex"] == usize::from(active.fragment.is_some())
                && ["promptId", "turnPromptId"]
                    .iter()
                    .all(|&k| row.get(k).is_none_or(|v| v == active.prompt_id.as_str())),
        )?;
        if let Some(first) = &active.fragment {
            check(
                !first.aborted
                    && first.request == request
                    && first.response == response
                    && first.terminal == terminal,
            )?;
        } else {
            check(self.ids.insert(request.to_owned()) && self.ids.insert(response.to_owned()))?;
        }
        let [part] = msg["content"].as_array().ok_or_else(invalid)?.as_slice() else {
            return Err(invalid());
        };
        let usage = usage(&msg["usage"])?;
        match field(&part["type"])? {
            "thinking" | "redacted_thinking" if active.fragment.is_none() => (),
            "text" if terminal => {
                let turn = self.records.last_mut().ok_or_else(invalid)?;
                turn.answer = Some(field(&part["text"])?.to_owned());
                turn.usage = usage;
                self.active = None;
                return Ok(());
            }
            "text" if aborted && part["text"].is_string() => (),
            _ => return Err(invalid()),
        }
        active.fragment = Some(Fragment {
            request: request.to_owned(),
            response: response.to_owned(),
            terminal,
            aborted,
        });
        Ok(())
    }
}

fn usage(value: &Value) -> Result<Option<Value>> {
    if let Some(tools) = value.get("server_tool_use") {
        check(
            tools
                .as_object()
                .is_some_and(|v| v.values().all(|n| n == 0)),
        )?;
    }
    let (Some(input), Some(output)) = (
        value["input_tokens"].as_u64(),
        value["output_tokens"].as_u64(),
    ) else {
        return Ok(None);
    };
    // The native client repeats cumulative counts on thinking and text.
    // Expose only numeric fields from the terminal text, never provider details.
    let mut counts = json!({"input_tokens":input,"output_tokens":output});
    for key in ["cache_creation_input_tokens", "cache_read_input_tokens"] {
        if let Some(n) = value[key].as_u64() {
            counts[key] = json!(n);
        }
    }
    Ok(Some(counts))
}
