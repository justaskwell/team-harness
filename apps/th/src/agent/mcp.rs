//! Local stdio discovery only. A handshake proves no host or conversation.
use serde::Deserialize;
use serde_json::{Map, Value, json};
use std::collections::HashSet;
use std::io::{self, BufRead, Read, Write};

const LIMIT: usize = 64 * 1024;
const TOOL: &str = "th_capabilities";

// Derive directly on the wire to reject duplicate envelope fields.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Frame<P> {
    jsonrpc: String,
    method: String,
    id: Option<Value>,
    #[serde(default)]
    params: P,
}

fn diagnostic(raw: &[u8]) -> bool {
    // A Value map alone would silently overwrite duplicate names or arguments.
    #[derive(Deserialize, Default)]
    #[serde(deny_unknown_fields)]
    struct Tool {
        name: String,
        #[serde(default, rename = "_meta")]
        _meta: Map<String, Value>,
        #[serde(default)]
        arguments: Map<String, Value>,
    }
    serde_json::from_slice::<Frame<Tool>>(raw)
        .is_ok_and(|i| i.params.name == TOOL && i.params.arguments.is_empty())
}

fn error(id: &Value, code: i32, message: &str) -> Value {
    json!({"jsonrpc":"2.0","id":id,"error":{"code":code,"message":message}})
}

fn tool_result(value: crate::Result<Value>) -> Value {
    let mut bytes = vec![0; LIMIT];
    let mut out = &mut bytes[..];
    let (failed, text) = match value {
        Ok(v) if serde_json::to_writer(&mut out, &v).is_ok() => {
            let size = LIMIT - out.len();
            (false, std::str::from_utf8(&bytes[..size]).unwrap())
        }
        _ => (true, r#"{"code":"CAPABILITIES_UNAVAILABLE"}"#),
    };
    json!({"isError":failed,"content":[{"type":"text","text":text}]})
}

enum Phase {
    New,
    Waiting,
    Ready,
}

fn respond(
    raw: &[u8],
    phase: &mut Phase,
    ids: &mut HashSet<Value>,
    call: &mut impl FnMut(&str, &Value) -> crate::Result<Value>,
) -> Option<Value> {
    let invalid = || Some(error(&Value::Null, -32600, "INVALID_REQUEST"));
    let frame = match serde_json::from_slice::<Frame<Map<String, Value>>>(raw) {
        Ok(f) if f.jsonrpc == "2.0" && raw.trim_ascii_start().starts_with(b"{") => f,
        Err(e) if e.is_syntax() || e.is_eof() => {
            return Some(error(&Value::Null, -32700, "PARSE_ERROR"));
        }
        _ => return invalid(),
    };
    let method = frame.method.as_str();
    let mut p = frame.params;
    let valid = p.remove("_meta").is_none_or(|m| m.is_object());
    let Some(id) = frame.id else {
        let initialized = valid && method == "notifications/initialized" && p.is_empty();
        if initialized && matches!(phase, Phase::Waiting) {
            *phase = Phase::Ready;
        }
        return None;
    };
    let text_id = id
        .as_str()
        .is_some_and(|s| s.len() <= 128 && !s.contains(char::is_control));
    if !(id.is_i64() || text_id) || !ids.insert(id.clone()) {
        return invalid();
    }
    if !valid {
        return Some(error(&id, -32602, "INVALID_PARAMS"));
    }
    let params = Value::Object(p);
    let result = match method {
        "ping" if params == json!({}) => json!({}),
        "initialize"
            if matches!(phase, Phase::New)
                && params.as_object()?.len() == 3
                && params["clientInfo"]["name"].is_string()
                && params["clientInfo"]["version"].is_string()
                && params["capabilities"].is_object()
                && params["protocolVersion"].is_string() =>
        {
            *phase = Phase::Waiting;
            let version = match params["protocolVersion"].as_str()? {
                "2025-06-18" => "2025-06-18",
                _ => "2025-11-25",
            };
            json!({"protocolVersion":version,"capabilities":{"tools":{}},
                "serverInfo":{"name":"th","version":env!("CARGO_PKG_VERSION")}})
        }
        "tools/list" | "tools/call" if !matches!(phase, Phase::Ready) => {
            return Some(error(&id, -32002, "NOT_INITIALIZED"));
        }
        "tools/list" if params == json!({}) => json!({"tools":[{
            "name":TOOL,"description":"Inspect this build's capabilities. No identity or runtime verification.",
            "inputSchema":{"type":"object","properties":{},"additionalProperties":false},
            "annotations":{"readOnlyHint":true}
        }]}),
        "tools/call" if diagnostic(raw) => tool_result(call(TOOL, &json!({}))),
        "initialize" | "ping" | "tools/list" | "tools/call" => {
            return Some(error(&id, -32602, "INVALID_PARAMS"));
        }
        _ => return Some(error(&id, -32601, "METHOD_NOT_FOUND")),
    };
    Some(json!({"jsonrpc":"2.0","id":id,"result":result}))
}

pub(crate) fn serve(
    mut input: impl BufRead,
    mut output: impl Write,
    mut call: impl FnMut(&str, &Value) -> crate::Result<Value>,
) -> io::Result<()> {
    let (mut phase, mut ids) = (Phase::New, HashSet::new());
    loop {
        let mut line = Vec::new();
        let mut reader = input.by_ref().take(LIMIT as u64 + 1);
        let n = reader.read_until(b'\n', &mut line)?;
        if n == 0 {
            return Ok(());
        }
        // Close on truncation. Never treat a long frame's tail as a new request.
        if n > LIMIT || !line.ends_with(b"\n") || ids.len() >= 4096 {
            return Err(io::Error::other("MCP_SESSION_LIMIT"));
        }
        if let Some(value) = respond(&line, &mut phase, &mut ids, &mut call) {
            writeln!(output, "{value}")?;
            output.flush()?;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn init(version: &str) -> Value {
        json!({"jsonrpc":"2.0","id":0,"method":"initialize","params":{
            "protocolVersion":version,"clientInfo":{"name":"example","version":"1"},
            "capabilities":{},"_meta":{"private":"private-marker"}
        }})
    }

    fn ready() -> Value {
        json!({"jsonrpc":"2.0","method":"notifications/initialized"})
    }

    fn request(id: i64, params: &Value) -> Value {
        json!({"jsonrpc":"2.0","id":id,"method":"tools/call","params":params})
    }

    fn exchange(frames: &[Value], expected_calls: usize) -> Vec<Value> {
        let mut input = Vec::new();
        for frame in frames {
            writeln!(input, "{frame}").unwrap();
        }
        let mut output = Vec::new();
        let mut calls = 0;
        serve(input.as_slice(), &mut output, |name, args| {
            calls += 1;
            assert_eq!(name, "th_capabilities");
            assert_eq!(args, &json!({}));
            Ok(json!({"runtime_access":"unchecked"}))
        })
        .unwrap();
        assert_eq!(calls, expected_calls);
        let text = String::from_utf8(output).unwrap();
        assert!(!text.contains("private-marker"));
        text.lines()
            .map(|s| serde_json::from_str(s).unwrap())
            .collect()
    }

    #[test]
    fn negotiates_discovery_without_channels_and_discards_metadata() {
        for version in ["2025-06-18", "2025-11-25"] {
            let results = exchange(
                &[
                    init(version),
                    ready(),
                    json!({"jsonrpc":"2.0","id":"p","method":"ping"}),
                    json!({"jsonrpc":"2.0","id":1,"method":"tools/list","params":{"_meta":{}}}),
                    request(
                        2,
                        &json!({"name":TOOL,"arguments":{},"_meta":{"progressToken":"private-marker"}}),
                    ),
                    request(3, &json!({"name":TOOL})),
                ],
                2,
            );
            assert_eq!(results.len(), 5);
            assert_eq!(results[0]["result"]["protocolVersion"], version);
            assert_eq!(results[0]["result"]["capabilities"], json!({"tools":{}}));
            assert_eq!(results[1], json!({"jsonrpc":"2.0","id":"p","result":{}}));
            let tools = results[2]["result"]["tools"].as_array().unwrap();
            assert_eq!(tools.len(), 1);
            assert_eq!(tools[0]["name"], TOOL);
            assert_eq!(tools[0]["inputSchema"]["additionalProperties"], false);
            for r in &results[3..] {
                let text = r["result"]["content"][0]["text"].as_str().unwrap();
                assert_eq!(
                    serde_json::from_str::<Value>(text).unwrap(),
                    json!({"runtime_access":"unchecked"})
                );
            }
        }
    }

    #[test]
    fn rejects_actions_and_parameters_even_after_handshake() {
        let mut frames = vec![init("2025-11-25"), ready()];
        for (id, name) in (1..).zip([
            "th_register",
            "th_ask",
            "th_status",
            "th_reply",
            "th_execute",
        ]) {
            frames.push(request(id, &json!({"name":name,"arguments":{}})));
        }
        for (id, params) in (10..).zip([
            json!({"name":TOOL,"arguments":{"project":"private-marker"}}),
            json!({"name":TOOL,"arguments":null}),
            json!({"name":TOOL,"arguments":[]}),
            json!({"name":TOOL,"team":"private-marker"}),
            json!({"name":TOOL,"_meta":"private-marker"}),
            json!({"name":TOOL,"_meta":null}),
        ]) {
            frames.push(request(id, &params));
        }
        frames.push(
            json!({"jsonrpc":"2.0","id":20,"method":"notifications/claude/channel","params":{}}),
        );
        let results = exchange(&frames, 0);
        assert_eq!(results.len(), frames.len() - 1);
        assert!(results[1..].iter().all(|v| v["error"]["code"].is_number()));
    }

    #[test]
    fn no_notification_batch_or_replay_executes_a_tool() {
        let tool = json!({"name":TOOL});
        let results = exchange(
            &[
                ready(),
                request(1, &tool),
                init("2025-06-18"),
                request(2, &tool),
                ready(),
                json!({"jsonrpc":"2.0","method":"tools/call","params":tool}),
                json!([request(3, &tool)]),
                request(4, &tool),
                request(4, &tool),
            ],
            1,
        );
        assert_eq!(results.len(), 6);
        for i in [0, 2, 3, 5] {
            assert!(results[i]["error"]["code"].is_number());
        }
        assert_eq!(results[4]["id"], 4);
        assert_eq!(results[4]["result"]["isError"], false);
    }

    #[test]
    fn ambiguous_frames_and_partial_input_fail_closed() {
        let start = init("2025-11-25");
        let done = ready();
        let dup = r#"{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"th_ask","name":"th_capabilities"}}"#;
        let wire = format!("{start}\n{done}\n{dup}\n");
        serve(wire.as_bytes(), io::sink(), |_, _| panic!()).unwrap();
        let invoke = request(2, &json!({"name":TOOL}));
        for tail in [
            invoke.to_string(),
            format!("{}\n{invoke}\n", " ".repeat(LIMIT)),
        ] {
            let raw = format!("{wire}{tail}");
            assert!(serve(raw.as_bytes(), io::sink(), |_, _| panic!()).is_err());
        }
    }

    #[test]
    fn oversized_results_and_internal_errors_do_not_echo_details() {
        let err = crate::Error::input("PRIVATE_ERROR", "private-marker")
            .data(json!({"detail":"private-marker"}));
        for result in [
            Err(err),
            Ok(json!({"payload":"private-marker".repeat(LIMIT)})),
        ] {
            let response = tool_result(result);
            assert_eq!(response["isError"], true);
            assert_eq!(
                response["content"][0]["text"],
                r#"{"code":"CAPABILITIES_UNAVAILABLE"}"#
            );
        }
    }
}
