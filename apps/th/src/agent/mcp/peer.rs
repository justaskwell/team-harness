//! Local Claude Code conversation tools. The parent verifies the caller on each operation.
use super::{Frame, Tool};
use serde::Deserialize;
use serde_json::{Value, json};

const REGISTER: &str = "th_peer_register";
const STATUS: &str = "th_peer_status";
const ASK: &str = "th_peer_ask";
const REPLY: &str = "th_peer_reply";
const UNREGISTER: &str = "th_peer_unregister";

pub(super) fn tools() -> Value {
    let id = json!({"type":"string","format":"uuid"});
    let name = json!({"type":"string","description":"Local peer name without whitespace, up to 128 UTF-8 bytes."});
    let charter = json!({"type":"string","description":"One line describing the responsibility, up to 1024 UTF-8 bytes."});
    let target = json!({"type":"string","description":"Unique local name or peer UUID."});
    let text = json!({"type":"string","description":"Message of 1 to 8192 UTF-8 bytes. A lone dash is invalid."});
    let schema = |properties: Value| {
        let fields = properties.as_object().unwrap().keys().collect::<Vec<_>>();
        json!({"type":"object","properties":properties,"required":fields,"additionalProperties":false})
    };
    let mut registration = schema(json!({"name":name,"charter":charter}));
    registration["properties"]["replace"] = json!({
        "type":"string", "format":"uuid",
        "description":"After reopening this same conversation, review the previous registration and supply its exact revision to reconnect. Existing requests keep their original endpoints."
    });
    json!([
        {"name":REGISTER,"description":"Only at the user's request, allow registered local peers to wake this conversation. Automatic turns can consume model usage.",
            "_meta":{"anthropic/requiresUserInteraction":true},
            "inputSchema":registration},
        {"name":STATUS,"description":"Inspect the request referenced by the current notification. Verify sender, destination, cancellation, current_input and authorized before acting.",
            "annotations":{"readOnlyHint":true},"inputSchema":schema(json!({"id":id}))},
        {"name":ASK,"description":"Save a question for a local peer. Keep the unique request UUID for the return. Do not repeat an uncertain submission.",
            "inputSchema":schema(json!({"target":target,"text":text,"request_id":id}))},
        {"name":REPLY,"description":"Return one finding, refusal or blocker to the verified original caller.",
            "inputSchema":schema(json!({"id":id,"text":text}))},
        {"name":UNREGISTER,"description":"Retire this local registration at its exact revision. Already queued work may still run.",
            "_meta":{"anthropic/requiresUserInteraction":true},
            "inputSchema":schema(json!({"name":name,"revision":id}))}
    ])
}

#[derive(Deserialize)]
#[serde(untagged, deny_unknown_fields)]
enum Arguments {
    Register {
        name: String,
        charter: String,
        #[serde(default, deserialize_with = "revision")]
        replace: Option<String>,
    },
    Status {
        id: String,
    },
    Ask {
        target: String,
        text: String,
        request_id: String,
    },
    Reply {
        id: String,
        text: String,
    },
    Unregister {
        name: String,
        revision: String,
    },
}

// Omission starts a normal registration. Explicit null must never do so.
fn revision<'de, D: serde::Deserializer<'de>>(value: D) -> Result<Option<String>, D::Error> {
    String::deserialize(value).map(Some)
}

fn valid_id(value: &str) -> bool {
    th_mailbox::valid_id(&value.to_ascii_lowercase())
}

fn valid_name(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 128
        && !value.starts_with('-')
        && !value.contains(char::is_whitespace)
        && !value.contains(char::is_control)
        && uuid::Uuid::parse_str(value).is_err()
}

fn valid_message(text: &str) -> bool {
    // A lone dash would make the CLI consume more frames from this transport.
    !matches!(text.trim(), "" | "-")
        && text.len() <= th_mailbox::MAX_TEXT
        && !text
            .chars()
            .any(|c| c.is_control() && !matches!(c, '\r' | '\n' | '\t'))
}

pub(super) fn call(
    raw: &[u8],
    dispatch: impl FnOnce(&str, &[&str], &Value) -> crate::Result<Value>,
) -> Option<crate::Result<Value>> {
    let tool = serde_json::from_slice::<Frame<Tool<Option<Arguments>>>>(raw)
        .ok()?
        .params;
    let message = serde_json::from_slice::<Value>(raw).ok()?;
    let run = |verb: &str, args: &[&str]| dispatch(verb, args, &message["params"]["arguments"]);
    // Only fixed switches enter clap. Preserve even option-like text as one literal argument.
    match (tool.name.as_str(), tool.arguments?) {
        (
            REGISTER,
            Arguments::Register {
                name,
                charter,
                replace,
            },
        ) if valid_name(&name)
            && replace.as_deref().is_none_or(valid_id)
            && !matches!(charter.trim(), "" | "-")
            && charter.len() <= 1024
            && !charter.contains(char::is_control) =>
        {
            let charter = format!("--charter={charter}");
            let mut args = vec![name.as_str(), &charter];
            if let Some(revision) = &replace {
                args.extend(["--replace", revision.as_str()]);
            }
            Some(run("register", &args))
        }
        (STATUS, Arguments::Status { id }) if valid_id(&id) => Some(run("status", &[&id])),
        (
            ASK,
            Arguments::Ask {
                target,
                text,
                request_id,
            },
        ) if (valid_name(&target) || valid_id(&target))
            && valid_id(&request_id)
            && valid_message(&text) =>
        {
            Some(run(
                "ask",
                &["--request-id", &request_id, "--", &target, &text],
            ))
        }
        (REPLY, Arguments::Reply { id, text }) if valid_id(&id) && valid_message(&text) => {
            Some(run("reply", &["--", &id, &text]))
        }
        (UNREGISTER, Arguments::Unregister { name, revision })
            if valid_name(&name) && valid_id(&revision) =>
        {
            Some(run("unregister", &[&name, "--revision", &revision]))
        }
        _ => None,
    }
}

pub(super) fn error_code(error: Option<&crate::Error>) -> &str {
    error
        .map(|e| e.code.as_str())
        .filter(|code| {
            code.len() <= 64
                && code.starts_with(|c: char| c.is_ascii_uppercase())
                && code
                    .bytes()
                    .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_')
        })
        .unwrap_or("PEER_RESULT_UNAVAILABLE")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent::mcp::{Endpoint, LIMIT, tool_result};

    const ID: &str = "eaaa1077-503a-49ec-882b-460b54110b92";

    fn frame(name: &str, args: &Value) -> String {
        json!({"jsonrpc":"2.0","id":1,"method":"tools/call",
            "params":{"name":name,"arguments":args,"_meta":{"progressToken":"private-marker"}}})
        .to_string()
    }

    fn reject(raw: &str) {
        assert!(call(raw.as_bytes(), |_, _, _| panic!("unexpected command")).is_none());
    }

    #[test]
    fn replacement_is_an_optional_nonnull_revision_on_registration_only() {
        let tools = tools();
        let register = tools
            .as_array()
            .unwrap()
            .iter()
            .find(|t| t["name"] == REGISTER)
            .unwrap();
        let schema = &register["inputSchema"];
        assert_eq!(schema["properties"]["replace"]["format"], "uuid");
        let required = schema["required"].as_array().unwrap();
        assert_eq!(required.len(), 2);
        assert!(required.contains(&json!("name")) && required.contains(&json!("charter")));
        let args = json!({"name":"reviewer","charter":"--team=other","replace":ID});
        let raw = frame(REGISTER, &args);
        call(raw.as_bytes(), |op, argv, native| {
            assert_eq!(op, "register");
            assert_eq!(&args, native);
            assert_eq!(
                argv,
                ["reviewer", "--charter=--team=other", "--replace", ID]
            );
            Ok(Value::Null)
        })
        .unwrap()
        .unwrap();
        for key in ["name", "charter"] {
            let mut invalid = args.clone();
            invalid.as_object_mut().unwrap().remove(key);
            reject(&frame(REGISTER, &invalid));
        }
        let field = format!(r#""replace":"{ID}""#);
        reject(&raw.replace(&field, &format!("{field},{field}")));
        for invalid in [
            Value::Null,
            json!(""),
            json!("--team"),
            json!(123),
            json!([]),
            json!("00000000-0000-0000-0000-000000000000"),
        ] {
            reject(&frame(
                REGISTER,
                &json!({"name":"reviewer","charter":"work","replace":invalid}),
            ));
        }
        reject(&frame(
            UNREGISTER,
            &json!({"name":"reviewer","revision":ID,"replace":ID}),
        ));
    }

    #[test]
    fn only_named_fields_reach_clap_and_option_like_content_stays_literal() {
        for (name, args) in [
            (
                REGISTER,
                json!({"name":"reviewer","charter":"--team=other"}),
            ),
            (STATUS, json!({"id":ID})),
            (
                ASK,
                json!({"target":"reviewer","text":"--workspace=other","request_id":ID}),
            ),
            (
                ASK,
                json!({"target":ID,"text":"check\nagain","request_id":ID}),
            ),
            (REPLY, json!({"id":ID,"text":"--committed-attempt=other"})),
            (UNREGISTER, json!({"name":"reviewer","revision":ID})),
        ] {
            let result = call(frame(name, &args).as_bytes(), |op, argv, native| {
                assert_eq!(&args, native);
                assert_eq!(name, format!("th_peer_{op}"));
                let input = ["th", "agent", op].into_iter().chain(argv.iter().copied());
                let parsed = crate::cli::cli().try_get_matches_from(input).unwrap();
                let (action, matches) = crate::cli::leaf(&parsed);
                assert_eq!(action, format!("agent.{op}"));
                for (key, expected) in args.as_object().unwrap() {
                    let key = key.replace('_', "-");
                    assert_eq!(
                        matches.get_one::<String>(&key).map(String::as_str),
                        expected.as_str()
                    );
                }
                for field in ["team", "workspace", "replace", "committed-attempt"] {
                    assert!(!matches.try_contains_id(field).unwrap_or(false));
                }
                Ok(json!({"saved":true}))
            })
            .unwrap();
            let output = tool_result(&Endpoint::Peer, &result);
            assert_eq!(output["isError"], false);
            assert_eq!(output["content"][0]["text"], r#"{"saved":true}"#);
            for key in args.as_object().unwrap().keys() {
                let mut missing = args.clone();
                missing.as_object_mut().unwrap().remove(key);
                reject(&frame(name, &missing));
            }
            for extra in [
                "account",
                "host",
                "workspace",
                "team",
                "grants",
                "approval",
                "argv",
            ] {
                let mut expanded = args.clone();
                expanded[extra] = json!("private-marker");
                reject(&frame(name, &expanded));
            }
        }
    }

    #[test]
    fn rejects_ambiguous_or_invalid_input_before_dispatch() {
        let status = frame(STATUS, &json!({"id":ID}));
        let id = format!(r#""id":"{ID}""#);
        reject(&status.replace(&id, &format!("{id},{id}")));
        reject(&status.replace(r#""name":"#, r#""name":"th_peer_reply","name":"#));
        reject(&status.replace(r#""arguments":"#, r#""arguments":{},"arguments":"#));
        for (name, args) in [
            (STATUS, json!({"id":"not-a-uuid"})),
            (STATUS, json!({"id":55})),
            (STATUS, json!({"id":ID,"text":"ignored"})),
            (REGISTER, json!({"name":"--replace","charter":"example"})),
            (REGISTER, json!({"name":"agent","charter":"two\nlines"})),
            (UNREGISTER, json!({"name":"agent","revision":"-"})),
            (ASK, json!({"target":"--team","text":"hi","request_id":ID})),
            ("th_peer_execute", json!({"id":ID})),
        ] {
            reject(&frame(name, &args));
        }
        for text in [
            json!("-"),
            json!(""),
            json!("\u{0000}"),
            json!("字".repeat(3000)),
            json!([1]),
        ] {
            reject(&frame(REPLY, &json!({"id":ID,"text":text})));
            reject(&frame(
                ASK,
                &json!({"target":"reviewer","text":text,"request_id":ID}),
            ));
        }
    }

    #[test]
    fn failures_expose_only_bounded_codes() {
        let denied = crate::Error::input("AGENT_ACCESS_REQUIRED", "private-marker")
            .data(json!({"account":"private-marker"}));
        let bad_code = crate::Error::input("private-marker", "private-marker");
        for (result, code) in [
            (Err(denied), "AGENT_ACCESS_REQUIRED"),
            (Err(bad_code), "PEER_RESULT_UNAVAILABLE"),
            (
                Ok(json!("private-marker".repeat(LIMIT))),
                "PEER_RESULT_UNAVAILABLE",
            ),
        ] {
            let output = tool_result(&Endpoint::Peer, &result);
            assert_eq!(output["isError"], true);
            assert_eq!(
                output["content"][0]["text"],
                json!({"code":code}).to_string()
            );
            assert!(!output.to_string().contains("private-marker"));
        }
    }
}
