//! Diagnostic endpoints and a standalone MCP process acquire no peer identity.
use serde_json::{Value, json};
use std::{
    io::Write,
    process::{Command, Stdio},
};

#[test]
fn stdio_compares_build_support_without_a_host_or_authority() {
    compare_offline(&[]);
    compare_offline(&["--quiet"]);
}

fn compare_offline(flags: &[&str]) {
    let temp = tempfile::tempdir().unwrap();
    let client = || {
        let mut c = Command::new(env!("CARGO_BIN_EXE_th"));
        c.env_clear()
            .env("HOME", temp.path())
            .env("PATH", temp.path())
            .env("CLAUDECODE", "1")
            .env("CODEX_THREAD_ID", "sensitive-thread")
            .current_dir(temp.path())
            .args(["agent", "capabilities"])
            .args(flags);
        c
    };
    let one = client().arg("--json").output().unwrap();
    assert!(one.status.success());
    let reference = serde_json::from_slice::<Value>(&one.stdout).unwrap()["data"].clone();
    let mut child = client()
        .arg("--mcp-stdio")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let init = json!({"protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":"offline","version":"1.0"}});
    let messages = [
        json!({"id":1,"method":"initialize","params":init}),
        json!({"method":"notifications/initialized"}),
        json!({"id":2,"method":"tools/list"}),
        json!({"id":3,"method":"tools/call","params":{"name":"th_capabilities","arguments":{}}}),
        json!({"id":4,"method":"tools/call","params":{"name":"th_ask","arguments":{"text":"sensitive-text"}}}),
        json!({"id":5,"method":"tools/call","params":{"name":"th_capabilities","arguments":{"thread":"sensitive-thread"}}}),
    ];
    let mut input = child.stdin.take().unwrap();
    for mut message in messages {
        message["jsonrpc"] = json!("2.0");
        writeln!(input, "{message}").unwrap();
    }
    drop(input);
    let out = child.wait_with_output().unwrap();
    assert!(out.status.success(), "{:?}", out.stderr);
    assert_eq!(out.stderr, [] as [u8; 0]);
    let wire = String::from_utf8(out.stdout).unwrap();
    assert!(!wire.contains("sensitive-"));
    let responses: Vec<Value> = wire
        .lines()
        .map(|s| serde_json::from_str(s).unwrap())
        .collect();
    assert_eq!(responses.len(), 5);
    assert_eq!(
        responses[0]["result"]["capabilities"]
            .as_object()
            .unwrap()
            .len(),
        1
    );
    assert!(responses[0]["result"]["capabilities"]["tools"].is_object());
    let tools = responses[1]["result"]["tools"].as_array().unwrap();
    assert_eq!(tools.len(), 1);
    assert_eq!(tools[0]["name"], "th_capabilities");
    let text = responses[2]["result"]["content"][0]["text"]
        .as_str()
        .unwrap();
    assert_eq!(serde_json::from_str::<Value>(text).unwrap(), reference);
    assert!(
        responses[3..]
            .iter()
            .all(|reply| reply["error"].is_object())
    );
    for flags in [["--mcp-stdio", "--json"], ["--json", "--mcp-stdio"]] {
        let denied = client().args(flags).stdin(Stdio::null()).output().unwrap();
        assert_eq!(denied.status.code(), Some(2));
    }
    assert!(temp.path().read_dir().unwrap().next().is_none());
}

fn channel_client(temp: &tempfile::TempDir) -> Command {
    let mut c = Command::new(env!("CARGO_BIN_EXE_th"));
    c.env_clear()
        .env("HOME", temp.path())
        .env("PATH", temp.path())
        .env("CLAUDECODE", "1")
        .env("CLAUDE_CODE_SESSION_ID", "private-session")
        .current_dir(temp.path())
        .args(["agent", "probe", "claude", "--channel-stdio"]);
    c
}

#[test]
fn channel_probe_rejects_address_and_output_options() {
    let temp = tempfile::tempdir().unwrap();
    for flags in [
        &["--conversation", "private-chat"][..],
        &["--json"],
        &["--workspace", "."],
    ] {
        let denied = channel_client(&temp)
            .args(flags)
            .stdin(Stdio::null())
            .output()
            .unwrap();
        assert_eq!(denied.status.code(), Some(2));
    }
}

fn channel_frames(stdout: std::process::ChildStdout) -> std::sync::mpsc::Receiver<Value> {
    use std::io::{BufRead, BufReader};
    let (sender, receiver) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        for line in BufReader::new(stdout).lines() {
            let line = line.unwrap();
            assert!(!line.contains("private-"));
            if sender.send(serde_json::from_str(&line).unwrap()).is_err() {
                break;
            }
        }
    });
    receiver
}

#[test]
fn channel_probe_is_separate_single_use_and_never_authorizes_a_peer() {
    use wait_timeout::ChildExt as _;
    let timeout = std::time::Duration::from_secs(5);
    let temp = tempfile::tempdir().unwrap();
    let mut child = channel_client(&temp)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut input = child.stdin.take().unwrap();
    let lines = channel_frames(child.stdout.take().unwrap());
    let read = || lines.recv_timeout(timeout).expect("MCP response");
    let mut send = |mut v: Value| {
        v["jsonrpc"] = json!("2.0");
        writeln!(input, "{v}").unwrap();
    };
    send(
        json!({"id":1,"method":"initialize","params":{"protocolVersion":"2025-11-25","clientInfo":{"name":"lab","version":"1"},"capabilities":{}}}),
    );
    assert_eq!(
        read()["result"]["capabilities"],
        json!({"tools":{},"experimental":{"claude/channel":{}}})
    );
    send(json!({"method":"notifications/initialized"}));
    send(json!({"id":2,"method":"tools/list"}));
    let list = read();
    assert_eq!(
        list["result"]["tools"][0]["_meta"]["anthropic/requiresUserInteraction"],
        true
    );
    let names: Vec<_> = list["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["name"].as_str().unwrap())
        .collect();
    assert_eq!(
        names,
        [
            "th_channel_check",
            "th_channel_receipt",
            "th_channel_status"
        ]
    );
    let call = |id: i32, name: &str, arguments: Value| json!({"id":id,"method":"tools/call","params":{"name":name,"arguments":arguments}});
    let report = |v: Value| {
        assert_eq!(v["result"]["isError"], false);
        let r: Value =
            serde_json::from_str(v["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
        assert_eq!(
            r["peer"],
            json!({"delivery":"blocked","authorized":false,"verified_identity":false})
        );
        assert!(r.get("delivery").is_none());
        assert!(r["guidance"].is_string());
        r["state"].clone()
    };
    send(call(3, "th_channel_status", json!({})));
    assert_eq!(report(read()), "idle");
    send(call(4, "th_channel_check", json!({"text":"private-text"})));
    assert_eq!(read()["error"]["code"], -32602);
    send(call(5, "th_channel_check", json!({})));
    let response = read();
    assert_eq!(report(response.clone()), "pending");
    let notice = read();
    assert!(notice.get("id").is_none());
    assert_eq!(notice["method"], "notifications/claude/channel");
    let token = notice["params"]["meta"]["challenge"].as_str().unwrap();
    assert!(uuid::Uuid::parse_str(token).is_ok());
    assert!(!response.to_string().contains(token));
    send(call(6, "th_channel_check", json!({})));
    assert_eq!(read()["error"]["code"], -32602);
    send(call(7, "th_reply", json!({"challenge":token})));
    assert_eq!(read()["error"]["code"], -32602);
    send(call(
        8,
        "th_channel_receipt",
        json!({"challenge":"private-guess"}),
    ));
    assert_eq!(read()["error"]["code"], -32602);
    send(call(9, "th_channel_receipt", json!({"challenge":token})));
    assert_eq!(report(read()), "receipt_observed");
    send(call(10, "th_channel_receipt", json!({"challenge":token})));
    assert_eq!(read()["error"]["code"], -32602);
    send(call(11, "th_channel_status", json!({})));
    assert_eq!(report(read()), "receipt_observed");
    drop(input);
    if child.wait_timeout(timeout).unwrap().is_none() {
        child.kill().unwrap();
        child.wait().unwrap();
        panic!("MCP service did not stop after EOF");
    }
    let output = child.wait_with_output().unwrap();
    assert!(output.status.success());
    assert_eq!(output.stderr, [] as [u8; 0]);
    assert_eq!(
        lines.recv_timeout(timeout),
        Err(std::sync::mpsc::RecvTimeoutError::Disconnected)
    );
    assert!(temp.path().read_dir().unwrap().next().is_none());
}

fn check_peer_schema(list: &[Value], home: &std::path::Path) {
    assert_eq!(list.len(), 11);
    let job = list.iter().find(|t| t["name"] == "th_peer_job").unwrap();
    assert_eq!(job["annotations"]["readOnlyHint"], true);
    assert_eq!(job["inputSchema"]["additionalProperties"], false);
    assert_eq!(job["inputSchema"]["required"], json!(["action", "job_id"]));
    assert_eq!(
        job["inputSchema"]["properties"]["action"]["enum"],
        json!(["status", "result"])
    );
    let schema = Command::new(env!("CARGO_BIN_EXE_th"))
        .env_clear()
        .env("HOME", home)
        .current_dir(home)
        .args(["schema", "agent.autopilot", "--json"])
        .output()
        .unwrap();
    let op = &serde_json::from_slice::<Value>(&schema.stdout).unwrap()["data"]["operations"][0];
    let autopilot = list
        .iter()
        .find(|v| v["name"] == "th_peer_autopilot")
        .unwrap();
    assert_eq!(autopilot["inputSchema"]["required"], json!(["input"]));
    assert_eq!(
        autopilot["inputSchema"]["properties"]["input"],
        op["stdin"]["schema"]
    );
    for tool in ["th_peer_register", "th_peer_unregister"] {
        assert!(
            list.iter()
                .any(|v| v["name"] == tool
                    && v["_meta"]["anthropic/requiresUserInteraction"] == true)
        );
    }
}

#[test]
fn peer_transport_requires_a_native_root_even_with_session_hints() {
    use wait_timeout::ChildExt as _;
    let temp = tempfile::tempdir().unwrap();
    let client = || {
        let mut c = Command::new(env!("CARGO_BIN_EXE_th"));
        c.env_clear()
            .env("HOME", temp.path())
            .env("PATH", temp.path())
            .env("CLAUDECODE", "1")
            .env("CLAUDE_CODE_SESSION_ID", "private-session")
            .env(
                "CLAUDE_CODE_MESSAGING_SOCKET",
                temp.path().join("private-socket"),
            )
            .current_dir(temp.path())
            .args(["agent", "peer-stdio"]);
        c
    };
    let mut child = client()
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut input = child.stdin.take().unwrap();
    let frames = channel_frames(child.stdout.take().unwrap());
    let timeout = std::time::Duration::from_secs(6);
    let read = || frames.recv_timeout(timeout).expect("peer frame");
    let id = "34ba7254-efe5-41b7-8aa9-d5ce286a27a9";
    for frame in [
        json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-11-25","clientInfo":{"name":"claude-code","version":"2.1.358"},"capabilities":{}}}),
        json!({"jsonrpc":"2.0","method":"notifications/initialized"}),
        json!({"jsonrpc":"2.0","id":2,"method":"tools/list"}),
        json!({"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"th_peer_register","arguments":{"name":"private-marker","charter":"private-text"}}}),
        json!({"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"th_peer_register","arguments":{"name":"private-marker","team":"private-team"}}}),
        json!({"jsonrpc":"2.0","id":5,"method":"tools/call","params":{"name":"th_peer_find","arguments":{"team":"private-team"}}}),
        json!({"jsonrpc":"2.0","id":6,"method":"tools/call","params":{"name":"th_peer_ask","arguments":{"target":"private-marker","text":"private-text","team":"private-team","request_id":"34ba7254-efe5-41b7-8aa9-d5ce286a27a9"}}}),
        json!({"jsonrpc":"2.0","id":7,"method":"tools/call","params":{"name":"th_peer_unregister","arguments":{"name":"private-marker","revision":"34ba7254-efe5-41b7-8aa9-d5ce286a27a9","team":"private-team"}}}),
        json!({"jsonrpc":"2.0","id":8,"method":"tools/call","params":{"name":"th_peer_register","arguments":{"invitation":id}}}),
        json!({"jsonrpc":"2.0","id":9,"method":"tools/call","params":{"name":"th_peer_invite","arguments":{"desktop":"gemini","request_id":id,"task":"private-task"}}}),
        json!({"jsonrpc":"2.0","id":10,"method":"tools/call","params":{"name":"th_peer_ask","arguments":{"desktop":"chatgpt","request_id":id,"text":"private-question"}}}),
        json!({"jsonrpc":"2.0","id":11,"method":"tools/call","params":{"name":"th_peer_recover","arguments":{"id":id}}}),
        json!({"jsonrpc":"2.0","id":12,"method":"tools/call","params":{"name":"th_peer_cancel","arguments":{"id":id}}}),
        json!({"jsonrpc":"2.0","id":13,"method":"tools/call","params":{"name":"th_peer_register","arguments":{"name":"private-marker","team":"private-team","approved":true,"account":"private-user"}}}),
        json!({"jsonrpc":"2.0","id":14,"method":"tools/call","params":{"name":"th_peer_find","arguments":{"team":["private-team","other"]}}}),
        json!({"jsonrpc":"2.0","id":15,"method":"tools/call","params":{"name":"th_peer_register","arguments":{"invitation":id,"team":"private-team"}}}),
        json!({"jsonrpc":"2.0","id":16,"method":"tools/call","params":{"name":"th_peer_ask","arguments":{"desktop":"chatgpt","request_id":id,"text":"private-text","target":"private-marker","team":"private-team"}}}),
        json!({"jsonrpc":"2.0","id":17,"method":"tools/call","params":{"name":"th_peer_autopilot","arguments":{"input":{"action":"status","run":id},"team":"private-team"}}}),
        json!({"jsonrpc":"2.0","id":18,"method":"tools/call","params":{"name":"th_peer_autopilot","arguments":{"input":null}}}),
        json!({"jsonrpc":"2.0","id":19,"method":"tools/call","params":{"name":"th_peer_autopilot","arguments":{"input":{"action":"status","run":id}}}}),
        json!({"jsonrpc":"2.0","id":20,"method":"tools/call","params":{"name":"th_peer_autopilot","arguments":{"input":{"action":"start","goal":"private-goal","criteria":["private-test"],"run":id,"proof":"private-input"}}}}),
        json!({"jsonrpc":"2.0","id":21,"method":"tools/call","params":{"name":"th_peer_job","arguments":{"action":"status","job_id":id}}}),
        json!({"jsonrpc":"2.0","id":22,"method":"tools/call","params":{"name":"th_peer_job","arguments":{"action":"result","job_id":id}}}),
    ] {
        writeln!(input, "{frame}").unwrap();
    }
    drop(input);
    assert_eq!(read()["result"]["capabilities"], json!({"tools":{}}));
    let tools = read();
    let list = tools["result"]["tools"].as_array().unwrap();
    check_peer_schema(list, temp.path());
    for id in 3..=12 {
        let denied = read();
        assert_eq!(denied["id"], id);
        assert_eq!(denied["result"]["isError"], true);
        assert_eq!(
            denied["result"]["content"][0]["text"],
            r#"{"code":"AGENT_ACCESS_REQUIRED"}"#
        );
    }
    for id in 13..=18 {
        let invalid = read();
        assert_eq!(invalid["id"], id);
        assert_eq!(invalid["error"]["code"], -32602);
    }
    for id in 19..=22 {
        let denied = read();
        assert_eq!(denied["id"], id);
        assert_eq!(denied["result"]["isError"], true);
        assert_eq!(
            denied["result"]["content"][0]["text"],
            r#"{"code":"AGENT_ACCESS_REQUIRED"}"#
        );
    }
    assert!(child.wait_timeout(timeout).unwrap().unwrap().success());
    for flags in [&["--json"][..], &["--workspace", "."], &["--team", "x"]] {
        let output = client().args(flags).stdin(Stdio::null()).output().unwrap();
        assert_eq!(output.status.code(), Some(2), "{flags:?}");
    }
    assert!(temp.path().read_dir().unwrap().next().is_none());
}
