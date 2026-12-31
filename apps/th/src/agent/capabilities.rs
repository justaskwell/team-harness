//! Capabilities of this build. Never open a host, inspect a conversation,
//! infer a login from PATH or start a runner to populate this report.
use super::endpoint::Adapter;
use serde_json::{Value, json};

pub(crate) fn report() -> Value {
    let mac = cfg!(target_os = "macos");
    let desktop = |name, mode, adapter: Option<Adapter>, guidance| {
        let support = |enabled| {
            if mac && enabled {
                "experimental"
            } else {
                "unavailable"
            }
        };
        json!({
            "desktop": name, "mode": mode, "local": support(adapter.is_some()),
            "invitation":match adapter.filter(|_|mac) {
                Some(Adapter::NativeQueue) => "attended_desktop",
                Some(Adapter::ProjectWindow) => "verified_project_link_or_attended",
                Some(Adapter::ProjectInbox) => "attended_project_mcp",
                None => "unavailable",
            },
            "team": support(adapter.is_some_and(Adapter::team)), "guidance": guidance,
        })
    };
    let desktops = [
        desktop(
            "ChatGPT Desktop",
            "Codex",
            Some(Adapter::NativeQueue),
            "Use a supported macOS conversation. Team access needs separate registration.",
        ),
        desktop(
            "Gemini Desktop",
            "Project",
            Some(Adapter::ProjectWindow),
            "Use a supported macOS project window with Swift and Accessibility. Keep the root conversation available. Register separately per team and device.",
        ),
        desktop(
            "Claude Desktop",
            "Chat",
            None,
            "Check a visible address with th agent probe claude. Relay only approved text. Verify the result independently.",
        ),
        desktop(
            "Claude Desktop",
            "Cowork",
            None,
            "Check the files available inside the selected workspace before handing off.",
        ),
        desktop(
            "Claude Desktop",
            "Code",
            Some(Adapter::ProjectInbox),
            "For local Code 2.1.358 on macOS, configure th agent peer-stdio as th-peer in a trusted project. Register from that conversation. Requires its live inbox. Approve each team separately.",
        ),
        desktop(
            "Zed",
            "Agent Panel",
            None,
            "Use th agent probe zed --bundle /absolute/path/to/Zed.app. Opening a project provides no native conversation authority.",
        ),
    ];
    json!({
        "platform": std::env::consts::OS,
        "runtime": "not_checked",
        "desktops": desktops,
        "runners": [
            {"provider":"codex","independent_check":"separate_approval"},
            {"provider":"agy","independent_check":"blocked"},
            {"provider":"claude","independent_check":"separate_approval"}
        ],
        "handoff": "Any desktop can lead a review of approved material. Use th doctor for project and Skill sources. A relayed answer carries no verified identity or permission.",
    })
}
