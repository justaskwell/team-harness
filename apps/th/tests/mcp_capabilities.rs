//! The first-party host may inspect build support. It acquires no th identity.
use serde_json::{Value, json};
use std::{
    io::Write,
    process::{Command, Stdio},
};

#[test]
fn stdio_compares_build_support_without_a_host_or_authority() {
    let temp = tempfile::tempdir().unwrap();
    let client = || {
        let mut c = Command::new(env!("CARGO_BIN_EXE_th"));
        c.env_clear()
            .env("HOME", temp.path())
            .env("PATH", temp.path())
            .env("CLAUDECODE", "1")
            .env("CODEX_THREAD_ID", "sensitive-thread")
            .current_dir(temp.path())
            .args(["agent", "capabilities"]);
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
