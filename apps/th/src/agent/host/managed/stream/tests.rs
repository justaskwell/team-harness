use super::*;
use std::{process::Command, sync::Arc};

fn input() -> Value {
    json!([{"type":"text","text":"Check zero","text_elements":[]}])
}

fn item(body: &Value) -> Value {
    json!({"method":"item/completed","params":{"threadId":"t","turnId":"v","item":body}})
}

fn receipt() -> Value {
    item(&json!({"type":"userMessage","clientId":"c","content":input()}))
}

fn answer() -> Value {
    item(&json!({"type":"agentMessage","phase":"final_answer","text":"Zero is valid"}))
}

fn terminal(status: &str) -> Value {
    json!({"method":"turn/completed","params":{"threadId":"t","turn":{"id":"v","status":status,"completedAt":123}}})
}

fn read(e: &mut Evidence, event: &Value) -> Result<Option<Report>> {
    e.observe(event, "t", "v", "c", &input())
}

fn accepted() -> Evidence {
    let mut e = Evidence::default();
    assert!(read(&mut e, &receipt()).unwrap().is_none());
    e
}

#[test]
fn only_one_exact_user_message_and_one_final_answer() {
    let mut changed = receipt();
    changed["params"]["item"]["content"][0]["text"] = json!("Replacement");
    let mut spoofed = receipt();
    spoofed["params"]["item"]["clientId"] = json!("other");
    let mut different = receipt();
    different["params"]["turnId"] = json!("wrong");
    for bad in [changed, spoofed, different, answer()] {
        assert!(read(&mut Evidence::default(), &bad).is_err());
    }
    let mut foreign = receipt();
    foreign["params"]["threadId"] = json!("other");
    let mut e = Evidence::default();
    assert!(read(&mut e, &foreign).unwrap().is_none());
    assert!(!e.accepted);
    assert!(read(&mut accepted(), &receipt()).is_err());
    let mut e = accepted();
    read(&mut e, &answer()).unwrap();
    assert!(read(&mut e, &answer()).is_err());
}

#[test]
fn hidden_items_and_partial_messages_are_never_the_result() {
    for phase in [json!("final_answer"), Value::Null] {
        let mut e = accepted();
        let mut final_message = answer();
        final_message["params"]["item"]["phase"] = phase;
        for event in [
            item(&json!({"type":"reasoning","text":"hidden"})),
            item(&json!({"type":"agentMessage","phase":"commentary","text":"draft"})),
            final_message,
        ] {
            assert!(read(&mut e, &event).unwrap().is_none());
        }
        let r = read(&mut e, &terminal("completed")).unwrap().unwrap();
        assert_eq!(r.text, "Zero is valid");
        assert!(r.usage.is_none());
    }
    for bad in [" ".to_owned(), "x".repeat(65537)] {
        assert!(
            read(
                &mut accepted(),
                &item(&json!({"type":"agentMessage","text":bad}))
            )
            .is_err()
        );
    }
    assert!(read(&mut accepted(), &terminal("completed")).is_err());
}

#[test]
fn unexpected_tools_are_rejected_on_start_and_completion() {
    for method in ["item/started", "item/completed"] {
        for kind in ["mcpToolCall", "commandExecution", "fileChange", "unknown"] {
            let mut v = item(&json!({"type":kind}));
            v["method"] = json!(method);
            let failure = read(&mut accepted(), &v).err().unwrap();
            assert_eq!(failure.code, "JOB_UNEXPECTED_ITEM");
        }
    }
}

#[test]
fn use_last_matching_total_and_keep_cache_and_reasoning_separate() {
    let mut e = accepted();
    let mut usage = json!({"method":"thread/tokenUsage/updated","params":{
        "threadId":"t","turnId":"v","tokenUsage":{"last":{"inputTokens":1,"outputTokens":1},
        "total":{"inputTokens":121,"outputTokens":4,"totalTokens":125,"cachedInputTokens":10,
        "cacheWriteInputTokens":0,"reasoningOutputTokens":1,"extra":"private"}}}});
    read(&mut e, &usage).unwrap();
    read(&mut e, &usage).unwrap();
    usage["params"]["turnId"] = json!("other");
    usage["params"]["tokenUsage"]["total"]["inputTokens"] = json!(999);
    read(&mut e, &usage).unwrap();
    read(&mut e, &answer()).unwrap();
    let report = read(&mut e, &terminal("completed")).unwrap().unwrap();
    assert_eq!(
        report.usage,
        Some(
            json!({"input_tokens":121,"output_tokens":4,"total_tokens":125,
        "cached_input_tokens":10,"cache_write_input_tokens":0,"reasoning_output_tokens":1})
        )
    );
    let mut e = accepted();
    usage["params"]["turnId"] = json!("v");
    read(&mut e, &usage).unwrap();
    usage["params"]["tokenUsage"]["total"]["outputTokens"] = json!(-1);
    read(&mut e, &usage).unwrap();
    assert!(e.usage.is_none());
}

#[test]
fn interruption_and_completion_require_matching_terminal_evidence() {
    for status in ["completed", "interrupted"] {
        for end in [Value::Null, json!(-1), json!(1.2)] {
            let mut e = accepted();
            read(&mut e, &answer()).unwrap();
            let mut row = terminal(status);
            row["params"]["turn"]["completedAt"] = end;
            assert_eq!(read(&mut e, &row).err().unwrap().code, protocol().code);
        }
        let mut wrong = terminal(status);
        wrong["params"]["turn"]["id"] = json!("stale");
        assert_eq!(
            read(&mut accepted(), &wrong).err().unwrap().code,
            protocol().code
        );
    }
    assert_eq!(
        read(&mut accepted(), &terminal("interrupted"))
            .err()
            .unwrap()
            .code,
        "JOB_INTERRUPTED"
    );
}

// Replay a real stdio exchange around the RPC response boundary. An interrupt
// can fail because the same turn completed during the call.
fn fixture(mode: &str, cancelled: impl Fn() -> bool) -> Result<Report> {
    let mut cmd = Command::new("python3");
    let program = r#"
import json,sys
mode=sys.argv[1]
def send(**msg):print(json.dumps(msg),flush=True)
def item(**data):send(method="item/completed",params=dict(threadId="t",turnId="v",item=data))
def complete():
    item(type="agentMessage",phase=None,text="Zero is valid")
    send(method="turn/completed",params=dict(threadId="t",turn=dict(id="v",status="completed",completedAt=123)))
for line in sys.stdin:
    req=json.loads(line)
    op=req["method"]
    if op=="initialized":continue
    k=req["id"]
    if op=="initialize":
        send(id=k,result=dict(userAgent="th/0.180.0-alpha.5.1 test",platformFamily="unix",platformOs="macos"))
    elif op=="turn/start":
        assert k==2
        p=req["params"]
        item(type="userMessage",clientId=p["clientUserMessageId"],content=p["input"])
        if mode=="approval":
            send(id=91,method="item/commandExecution/requestApproval",params=dict(threadId="t",turnId="v"))
            complete()
        if mode=="tool":
            send(method="item/started",params=dict(threadId="t",turnId="v",item=dict(type="commandExecution")))
            complete()
        send(id=k,result=dict(turn=dict(id="v",status="inProgress")))
    elif op=="turn/interrupt":
        assert k==3 and req["params"]==dict(threadId="t",turnId="v")
        if mode in ("ack", "interrupted"):
            send(id=k,result={})
            if mode=="interrupted":
                send(method="turn/completed",params=dict(threadId="t",turn=dict(id="v",status="interrupted",completedAt=123)))
            break
        if mode=="early":complete()
        send(id=k,error=dict(code=-32600,message="turn already ended"))
        if mode=="late":complete()
        if mode=="unknown":break
    else:raise AssertionError(op)
"#;
    cmd.env_clear()
        .env("PATH", std::env::var_os("PATH").unwrap_or_default())
        .args(["-IB", "-c", program, mode]);
    let mut s = Server::open(
        &mut cmd,
        Duration::from_secs(5),
        Duration::from_secs(1),
        Arc::default(),
        true,
    )?;
    review(&mut s, "t", "c", &input(), cancelled)
}

#[test]
fn a_failed_interrupt_can_race_the_final_event_in_both_orders() {
    for mode in ["early", "late", "unknown"] {
        let r = fixture(mode, || true);
        if mode == "unknown" {
            assert_ne!(r.err().unwrap().code, "JOB_INTERRUPTED");
        } else {
            assert_eq!(r.unwrap().text, "Zero is valid");
        }
    }
}

#[test]
fn an_interrupt_receipt_alone_does_not_confirm_a_stop() {
    assert_eq!(
        fixture("ack", || true).err().unwrap().code,
        "AGENT_HOST_DISCONNECTED"
    );
    assert_eq!(
        fixture("interrupted", || true).err().unwrap().code,
        "JOB_INTERRUPTED"
    );
}

#[test]
fn tools_and_unanswered_approvals_block_even_with_a_final_message() {
    assert_eq!(
        fixture("tool", || false).err().unwrap().code,
        "JOB_UNEXPECTED_ITEM"
    );
    assert_eq!(
        fixture("approval", || false).err().unwrap().code,
        "JOB_INTERACTION_REQUIRED"
    );
}
