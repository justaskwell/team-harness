//! Observe one explicitly selected Claude Chat address without navigating,
//! enrolling a peer or releasing any exchange. A match never proves a caller.
use crate::{Error, Result, runtime, workspace};
use serde_json::{Value, json};
use std::process::{Command, Stdio};

const SCRIPT: &str = include_str!("claude/desktop.swift");

fn observation(success: bool, bytes: &[u8]) -> &'static str {
    if !success {
        return "unavailable";
    }
    match bytes {
        b"matched\n" => "matched",
        b"other\n" => "other",
        b"unsupported\n" => "unsupported",
        b"signature\n" => "signature",
        b"permission\n" => "permission",
        b"window\n" => "window",
        b"locked\n" => "locked",
        b"changed\n" => "changed",
        _ => "unavailable",
    }
}

fn report(state: &str) -> Value {
    let guidance = match state {
        "matched" => {
            "The signed app displays the selected chat. No verified conversation tool is available."
        }
        "other" => "The visible address does not match the selected Claude Chat.",
        "unsupported" => "This check needs the qualified macOS Claude Desktop build.",
        "signature" => "The running Claude Desktop signature could not be verified.",
        "permission" => "The invoking process lacks macOS Accessibility access.",
        "window" => "One unambiguous Claude window and page are required.",
        "locked" => "This check needs an unlocked local user session.",
        "changed" => "The target changed during inspection.",
        _ => "The running app or the Swift check was unavailable.",
    };
    json!({
        "desktop":"Claude Desktop", "mode":"Chat", "observation":state,
        "address_matched":state=="matched", "verified_identity":false,
        "current_input":false, "authorized":false, "delivery":"blocked",
        "missing_proof":["account","project","caller","current_input","native_turn"],
        "guidance":guidance,
    })
}

pub(super) fn probe(thread: &str) -> Result<Value> {
    if !th_mailbox::valid_id(thread) {
        return Err(Error::input(
            "INVALID_TARGET",
            "Supply the exact lowercase Claude Chat conversation UUID.",
        ));
    }
    if !cfg!(target_os = "macos") {
        return Ok(report("unsupported"));
    }
    let mut swift = Command::new("/usr/bin/swift");
    swift
        .env_clear()
        .current_dir("/")
        .stdin(Stdio::null())
        .env("HOME", workspace::home()?)
        .env("PATH", "/usr/bin:/bin:/usr/sbin:/sbin")
        .env("TH_CLAUDE_THREAD", thread)
        .env("TH_PARENT_PID", std::process::id().to_string())
        .arg("-e")
        .arg(SCRIPT);
    let state = match runtime::output(&mut swift, 14, 64) {
        Ok(output) => observation(output.status.success(), &output.stdout),
        Err(_) => "unavailable",
    };
    Ok(report(state))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn no_address_or_probe_output_grants_access() {
        for word in [
            "matched",
            "other",
            "unsupported",
            "signature",
            "permission",
            "window",
            "locked",
            "changed",
            "unavailable",
        ] {
            let bytes = format!("{word}\n");
            assert_eq!(observation(true, bytes.as_bytes()), word);
            assert_eq!(observation(false, bytes.as_bytes()), "unavailable");
            let data = report(word);
            assert_eq!(data["address_matched"], word == "matched");
            for key in ["current_input", "authorized", "verified_identity"] {
                assert_eq!(data[key], false);
            }
            assert_eq!(data["delivery"], "blocked");
        }
        for raw in [
            "matched",
            "matched\nmatched\n",
            "matched\nprivate\n",
            "approved\n",
        ] {
            assert_eq!(observation(true, raw.as_bytes()), "unavailable");
        }
    }

    #[test]
    #[cfg(target_os = "macos")]
    #[ignore = "requires Swift, exercises URL validation without contacting any application"]
    fn only_the_exact_selected_chat_matches() {
        let (functions, _) = SCRIPT.split_once("// MARK: - Live probe").unwrap();
        let checks = r##"
        let document = classify("AXStandardWindow", main:true, focused:false, modal:false, children:["AXGroup"])
        let button = classify("AXDialog", main:false, focused:false, modal:false, children:["AXButton"])
        precondition(documentIndex([button,document])==1)
        precondition(documentIndex([document,document])==nil)
        precondition(documentIndex([button])==nil)
        for unsafe in [
            classify("AXDialog", main:false, focused:false, modal:true, children:["AXButton"]),
            classify("AXDialog", main:false, focused:true, modal:false, children:["AXButton"]),
            classify("AXDialog", main:false, focused:false, modal:false, children:["AXGroup"]),
            classify("AXDialog", main:false, focused:false, modal:nil, children:["AXButton"]),
            classify("AXStandardWindow", main:false, focused:false, modal:false, children:["AXButton"])] {
            precondition(documentIndex([document,unsafe])==nil)
        }
        let expected = "13c7411d-10fd-4541-9941-5b24eaf5bd2a"
        let base = "https://claude.ai/chat/" + expected
        precondition(matches(URL(string:base)!,expected))
        for other in [base + "/", base + "?x=1", base + "#other", base + "/edit",
          "https://claude.ai/chat/23c7411d-10fd-4541-9941-5b24eaf5bd2a",
          "https://claude.ai/project/"+expected, "https://claude.ai/code/"+expected,
          "https://claude.ai.invalid/chat/"+expected, "http://claude.ai/chat/"+expected,
          "https://claude.ai:443/chat/"+expected, "https://x@claude.ai/chat/"+expected,
          "https://claude.ai/%63hat/"+expected] {
            precondition(!matches(URL(string:other)!,expected))
        }
        for bad in ["00000000-0000-0000-0000-000000000000","x",expected.uppercased()] {
            precondition(!matches(URL(string:"https://claude.ai/chat/"+bad)!,bad))
        }
        "##;
        let out = runtime::output(
            Command::new("/usr/bin/swift")
                .arg("-e")
                .arg(format!("{functions}\n{checks}")),
            16,
            64,
        )
        .unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
    }
}
