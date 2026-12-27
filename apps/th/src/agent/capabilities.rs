//! Capabilities of this build. Never open a host, inspect a conversation,
//! infer a login from PATH or start a runner to populate this report.
use serde_json::{Value, json};

pub(crate) fn report() -> Value {
    let mac = cfg!(target_os = "macos");
    let desktop = |name, mode, local, team, guidance| {
        let support = |enabled| {
            if mac && enabled {
                "experimental"
            } else {
                "unavailable"
            }
        };
        json!({
            "desktop": name, "mode": mode, "local": support(local),
            "team": support(team), "guidance": guidance,
        })
    };
    let desktops = [
        desktop(
            "ChatGPT Desktop",
            "Codex",
            true,
            true,
            "Use a supported macOS conversation. Team access needs separate registration.",
        ),
        desktop(
            "Gemini Desktop",
            "Project",
            true,
            false,
            "Use a supported macOS project window with Swift and Accessibility. Keep the root conversation available.",
        ),
        desktop(
            "Claude Desktop",
            "Chat",
            false,
            false,
            "Check a visible address with th agent probe claude. Relay only approved text. Verify the result independently.",
        ),
        desktop(
            "Claude Desktop",
            "Cowork",
            false,
            false,
            "Check the files available inside the selected workspace before handing off.",
        ),
        desktop(
            "Claude Desktop",
            "Code",
            true,
            false,
            "For local Code 2.1.358 on macOS, configure th agent peer-stdio as th-peer in a trusted project. Register from that conversation. Requires its live inbox.",
        ),
    ];
    json!({
        "platform": std::env::consts::OS,
        "runtime": "not_checked",
        "desktops": desktops,
        "runners": [
            {"provider":"codex","independent_check":"separate_approval"},
            {"provider":"agy","independent_check":"blocked"},
            {"provider":"claude","independent_check":"blocked"}
        ],
        "handoff": "Any desktop can lead a review of approved material. Use th doctor for project and Skill sources. A relayed answer carries no verified identity or permission.",
    })
}
