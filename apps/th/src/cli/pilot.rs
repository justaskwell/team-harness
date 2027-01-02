//! The CLI and project MCP accept the same object. Keep stdin out of MCP.
use crate::{Error, Result};
use rustix::event::{PollFd, PollFlags, poll};
use serde::{Deserialize, de};
use serde_json::{Map, Value, json};
use std::{
    fmt,
    io::{self, IsTerminal},
    os::fd::AsFd,
    time::{Duration, Instant},
};

pub(crate) const MAX_INPUT: usize = 64 * 1024;
pub(crate) const DIRECT_INPUT: &str = "Codex tool delegation grants no Autopilot authority. Use a direct request in the registered conversation. With approval, the original registered owner can send a coordinate request to the assigned lead.";
const TIMEOUT_SECS: u64 = 5;
const ACTIONS: [&str; 10] = [
    "plan", "start", "status", "send", "decide", "stop", "narrow", "assess", "present", "answer",
];

pub(crate) fn input_schema() -> Value {
    let text = json!({"type":"string"});
    let id = json!({"type":"string","format":"uuid"});
    let flag = json!({"type":"boolean","default":false});
    let member = json!({
        "type":"object","additionalProperties":false,"required":["kind","role"],
        "properties":{
            "kind":{"type":"string","enum":["self","name","id","host"]},
            "target":{"type":"string","description":"Omit for self. Otherwise use the exact local name, peer UUID or bound desktop."},
            "role":{"type":"string","description":"One line of 1 to 1024 UTF-8 bytes."},
            "lead":flag,"write":flag,"review":flag,"qa":flag
        },
        "if":{"properties":{"kind":{"const":"self"}}},
        "then":{"properties":{"target":{"const":""}}},
        "else":{"required":["target"]}
    });
    let plan = json!({
        "goal":text,"criteria":{"type":"array","minItems":1,"items":text},
        "members":{"type":"array","items":member,"default":[],
            "description":"Defaults to self as lead. Select one lead. The writer authors a development sample. The lead authors a discussion sample. Only other peers can review or perform QA."},
        "max_sends":{"type":"integer","minimum":0,"maximum":u32::MAX,"default":0},
        "mode":{"type":"string","enum":["discuss","develop"],"default":"discuss"}
    });
    let variants: Vec<_> = ACTIONS.iter().map(|&action| {
        let mut properties = json!({"action":{"const":action}});
        let mut required = vec!["action"];
        if action != "plan" {
            properties["run"] = id.clone();
            required.push("run");
        }
        match action {
            "plan" | "start" => {
                properties.as_object_mut().unwrap().extend(plan.as_object().unwrap().clone());
                required.extend(["goal","criteria"]);
                if action == "start" {
                    properties["proof"] = text.clone();
                    required.push("proof");
                }
            }
            "present" | "answer" => {
                properties["version"] = json!({"type":"integer","minimum":1});
                properties["question_id"] = id.clone();
                required.extend(["version","question_id"]);
                if action == "answer" {
                    properties["text"] = json!({"type":"string","minLength":1,
                        "description":"The person's complete answer in the original contact conversation. Send no transcript or added permission."});
                    required.push("text");
                }
            }
            "send" | "decide" | "assess" => {
                properties["version"] = json!({"type":"integer","minimum":1});
                required.push("version");
                if action == "send" {
                    properties["to"] = id.clone();
                    properties["request_id"] = id.clone();
                    properties["text"] = text.clone();
                    properties["purpose"] = json!({"type":"string","enum":["coordinate","develop","review","qa","consult"]});
                    required.extend(["to","request_id","text","purpose"]);
                } else {
                    properties["basis"] = text.clone();
                    required.push("basis");
                    if action == "decide" {
                        properties["decision"] = json!({"type":"string","enum":["sample","advance","ask_user","finish","end"]});
                        required.push("decision");
                    } else {
                        properties["verdict"] = json!({"type":"string","enum":["concern","clear","pass","fail","unknown"]});
                        required.push("verdict");
                    }
                }
            }
            _ => (),
        }
        json!({"required":required,"properties":properties,"additionalProperties":false})
    }).collect();
    json!({"type":"object","properties":{"action":{"type":"string","enum":ACTIONS}},"required":["action"],"oneOf":variants})
}

pub(super) fn help() -> String {
    format!(
        "From a registered local conversation, supply one JSON object from a pipe or file, up to {MAX_INPUT} bytes. Close stdin within {TIMEOUT_SECS} seconds. Choose action {}.\n\
         printf '%s' '{{\"action\":\"plan\",\"goal\":\"Check the fix\",\"criteria\":[\"Tests pass\"]}}' | th agent autopilot --json\n\
         Review the resolved conversations, roles and send limit. Only submit the returned start object after approval. Peer input grants no permission to start. Sending can consume model usage.\n\
         AUTOPILOT_DIRECT_INPUT_REQUIRED. {DIRECT_INPUT}\n\
         The original contact can present a pending question and record the person's direct answer with its run, version and question_id. An answer sends nothing and grants no permission.\n\
         Use status with the original run to check effects after interruption. See th schema agent.autopilot --json for each input.",
        ACTIONS.join(", ")
    )
}

fn invalid() -> Error {
    Error::input(
        "INVALID_AUTOPILOT_INPUT",
        format!(
            "Supply one JSON object with a supported action on stdin, up to {MAX_INPUT} bytes. See th agent autopilot --help."
        ),
    )
}

pub(crate) fn supported(input: &Value) -> bool {
    input["action"]
        .as_str()
        .is_some_and(|a| ACTIONS.contains(&a))
}

pub(crate) fn autopilot_input() -> Result<Value> {
    let input = read_object()?;
    supported(&input).then_some(input).ok_or_else(invalid)
}

pub(crate) fn read_object() -> Result<Value> {
    let stdin = io::stdin();
    if stdin.is_terminal() {
        return Err(Error::input(
            "PIPE_REQUIRED",
            "Use a file or pipe with th agent autopilot. See th agent autopilot --help.",
        ));
    }
    read(&stdin, Duration::from_secs(TIMEOUT_SECS))
}

fn read(source: &impl AsFd, timeout: Duration) -> Result<Value> {
    let until = Instant::now() + timeout;
    let mut bytes = vec![0; MAX_INPUT + 1];
    let mut len = 0;
    // Wait for EOF under a single deadline. A partial write or another
    // object in a later chunk must not be accepted as one approved plan.
    while len <= MAX_INPUT {
        let remaining = until.saturating_duration_since(Instant::now());
        let wait = remaining.try_into().map_err(|_| invalid())?;
        if remaining.is_zero()
            || poll(&mut [PollFd::new(source, PollFlags::IN)], Some(&wait))
                .map_err(|_| invalid())?
                == 0
        {
            return Err(invalid());
        }
        let n = rustix::io::read(source, &mut bytes[len..]).map_err(|_| invalid())?;
        if n == 0 {
            let input = strict_json(&bytes[..len]).ok_or_else(invalid)?;
            return input.is_object().then_some(input).ok_or_else(invalid);
        }
        len += n;
    }
    Err(invalid())
}

// Value normally keeps the last occurrence of a key. A repeated selector,
// approval field or nested role must never change the interpreted input.
pub(crate) fn strict_json(bytes: &[u8]) -> Option<Value> {
    serde_json::from_slice::<Unique>(bytes).ok().map(|v| v.0)
}

struct Unique(Value);

impl<'de> Deserialize<'de> for Unique {
    fn deserialize<D: de::Deserializer<'de>>(decoder: D) -> std::result::Result<Self, D::Error> {
        decoder.deserialize_any(UniqueVisitor).map(Self)
    }
}

struct UniqueVisitor;
impl<'de> de::Visitor<'de> for UniqueVisitor {
    type Value = Value;

    fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str("JSON with unique keys")
    }

    fn visit_map<M: de::MapAccess<'de>>(self, mut map: M) -> std::result::Result<Value, M::Error> {
        let mut values = Map::new();
        while let Some((key, Unique(value))) = map.next_entry()? {
            if values.insert(key, value).is_some() {
                return Err(de::Error::custom("duplicate key"));
            }
        }
        Ok(Value::Object(values))
    }

    fn visit_seq<S: de::SeqAccess<'de>>(self, mut seq: S) -> std::result::Result<Value, S::Error> {
        let mut values = Vec::new();
        while let Some(Unique(value)) = seq.next_element()? {
            values.push(value);
        }
        Ok(Value::Array(values))
    }

    fn visit_bool<E>(self, value: bool) -> std::result::Result<Value, E> {
        Ok(value.into())
    }
    fn visit_str<E>(self, value: &str) -> std::result::Result<Value, E> {
        Ok(value.into())
    }
    fn visit_u64<E>(self, value: u64) -> std::result::Result<Value, E> {
        Ok(value.into())
    }
    fn visit_i64<E>(self, value: i64) -> std::result::Result<Value, E> {
        Ok(value.into())
    }
    fn visit_f64<E>(self, value: f64) -> std::result::Result<Value, E> {
        Ok(value.into())
    }
    fn visit_unit<E>(self) -> std::result::Result<Value, E> {
        Ok(Value::Null)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{io::Write, os::unix::net::UnixStream};

    #[test]
    fn require_eof_within_the_size_and_time_limits() {
        let input = br#"{"action":"status","run":"original"}"#;
        let mut file = tempfile::NamedTempFile::new().unwrap();
        file.write_all(input).unwrap();
        file.write_all(&vec![b' '; MAX_INPUT - input.len()])
            .unwrap();
        let timeout = Duration::from_secs(1);
        assert_eq!(
            read(&file.reopen().unwrap(), timeout).unwrap()["run"],
            "original"
        );
        file.write_all(b" ").unwrap();
        assert!(read(&file.reopen().unwrap(), timeout).is_err());
        let (mut writer, reader) = UnixStream::pair().unwrap();
        writer.write_all(input).unwrap();
        assert!(read(&reader, Duration::from_millis(10)).is_err());
    }

    #[test]
    fn the_same_actions_are_known_to_the_parser_and_the_schema() {
        let schema = input_schema();
        for &action in &ACTIONS {
            let input = json!({"action":action});
            assert!(supported(&input));
            let variants = schema["oneOf"].as_array().unwrap();
            let variant = variants
                .iter()
                .find(|v| v["properties"]["action"]["const"] == action)
                .unwrap();
            for key in variant["required"].as_array().unwrap() {
                assert!(variant["properties"][key.as_str().unwrap()].is_object());
            }
        }
        assert!(strict_json(br#"{"action":"start","act\u0069on":"stop"}"#).is_none());
        assert!(strict_json(br#"{"members":[{"lead":false,"lead":true}]}"#).is_none());
    }
}
