//! Resolve local registrations once. A desktop preference selects a pin only
//! at admission. Later checks never retarget a task or grant host permissions.
use super::super::{
    Registry, denied,
    invite::{Pin, Slot},
    parse, stale,
};
use crate::{Error, Result};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::collections::BTreeSet;

#[derive(Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "Responsibilities can overlap"
)]
pub(super) struct Selection {
    pub kind: String,
    #[serde(default)]
    pub target: String,
    pub role: String,
    #[serde(default)]
    pub lead: bool,
    #[serde(default)]
    pub write: bool,
    #[serde(default)]
    pub review: bool,
    #[serde(default)]
    pub qa: bool,
}

#[derive(Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "Responsibilities can overlap"
)]
pub(super) struct Member {
    pub pin: Pin,
    pub role: String,
    pub lead: bool,
    pub write: bool,
    pub review: bool,
    pub qa: bool,
}

fn bound(owner: &Pin, target: &str) -> Result<Pin> {
    let desktop = match target {
        "codex" => "chatgpt",
        "chatgpt" | "gemini" | "claude" => target,
        _ => {
            return Err(Error::input(
                "INVALID_DESKTOP",
                "Choose codex, chatgpt, gemini or claude.",
            ));
        }
    };
    let Slot { chosen, pending } = owner.slot(desktop)?;
    if let Some(id) = pending {
        let id = parse(&id).map_err(|_| stale())?;
        return Err(Error::new(
            4,
            "INVITATION_PENDING",
            "Inspect the existing invitation with th agent status before continuing.",
        )
        .data(json!({"desktop": desktop, "pending_invitation": id})));
    }
    chosen.ok_or_else(|| {
        Error::new(
            4,
            "AGENT_BINDING_REQUIRED",
            format!("Preview th agent invite {desktop} --dry-run or supply a local peer ID."),
        )
        .data(json!({"desktop": desktop}))
    })
}

fn select(reg: &Registry, owner: &Pin, kind: &str, target: &str) -> Result<Pin> {
    match kind {
        "self" if target.is_empty() => return Ok(owner.clone()),
        "host" => return bound(owner, target),
        "name" if reg.retired.contains(target) => {
            return Err(Error::new(
                4,
                "AGENT_CHANGED",
                "This name was retired. Check th agent list and select the current peer ID.",
            ));
        }
        "name" if !target.trim().is_empty() => {}
        "id" if parse(target).is_ok() => {}
        _ => {
            return Err(Error::input(
                "INVALID_TARGET",
                "Use self without a target, an exact name, a host or a full local peer ID.",
            ));
        }
    }
    let mut matches = reg.peers.iter().filter(|p| match kind {
        "name" => p.profile.name == target,
        _ => p.profile.peer_id.eq_ignore_ascii_case(target),
    });
    let peer = matches.next().ok_or_else(|| {
        Error::new(
            4,
            "AGENT_REGISTRATION_REQUIRED",
            "Check th agent list. Register the intended local conversation in this checkout before selecting it.",
        )
    })?;
    if matches.next().is_some() {
        return Err(Error::input(
            "AGENT_TARGET_REQUIRED",
            "Multiple registrations match. Check th agent list and supply a unique local peer ID.",
        ));
    }
    Ok(Pin::of(peer))
}

pub(super) fn resolve(
    reg: &Registry,
    owner: &Pin,
    selections: Vec<Selection>,
) -> Result<Vec<Member>> {
    check_pin(reg, owner, owner)?;
    let mut members = Vec::new();
    if selections.is_empty() {
        members.push(Member {
            pin: owner.clone(),
            role: "lead".into(),
            lead: true,
            write: false,
            review: false,
            qa: false,
        });
    }
    for (index, s) in selections.into_iter().enumerate() {
        let pin = select(reg, owner, &s.kind, &s.target).map_err(|mut e| {
            e.data["selection_index"] = json!(index);
            e
        })?;
        members.push(Member {
            pin,
            role: s.role,
            lead: s.lead,
            write: s.write,
            review: s.review,
            qa: s.qa,
        });
    }
    validate(reg, owner, &members)?;
    Ok(members)
}

fn check_pin(reg: &Registry, owner: &Pin, pin: &Pin) -> Result<()> {
    let peer = pin.live(reg)?;
    if peer.profile.account_id != "local"
        || peer.profile.device_id != reg.device
        || pin.binding.project != owner.binding.project
    {
        return Err(denied());
    }
    // A second registration for the same native conversation cannot count
    // as an independent peer, even under a different name or project.
    if reg.peers.iter().any(|p| {
        !std::ptr::eq(peer, p)
            && (p.profile.peer_id == pin.id || p.binding.same_conversation(&pin.binding))
    }) {
        return Err(stale());
    }
    Ok(())
}

pub(super) fn validate(reg: &Registry, owner: &Pin, members: &[Member]) -> Result<()> {
    check_pin(reg, owner, owner)?;
    let writers = members.iter().filter(|m| m.write).count();
    let mut ids = BTreeSet::new();
    for member in members {
        check_pin(reg, owner, &member.pin)?;
        if !ids.insert(&member.pin.id) {
            return Err(Error::input(
                "DUPLICATE_AGENT",
                "Combine responsibilities in one entry or choose distinct local peer IDs.",
            ));
        }
        let role = &member.role;
        if role.trim().is_empty() || role.len() > 1024 || role.contains(char::is_control) {
            return Err(Error::input(
                "INVALID_ROSTER",
                "Describe each role in a single line of 1 to 1024 UTF-8 bytes.",
            ));
        }
        // In discussion mode the lead produces the sample.
        let author = member.write || (writers == 0 && member.lead);
        if author && (member.review || member.qa) {
            return Err(Error::input(
                "INVALID_ROSTER",
                "Assign independent review and acceptance to peers other than the sample author.",
            ));
        }
    }
    if members.iter().filter(|m| m.lead).count() != 1 || writers > 1 {
        return Err(Error::input(
            "INVALID_ROSTER",
            "Choose exactly one lead and at most one writer.",
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent::store::{FORMAT, uuid};
    use serde_json::Value;

    fn registry() -> (Registry, Pin) {
        let device = uuid();
        let peer = |name: &str, host: Value| {
            json!({
                "profile":{"account_id":"local","device_id":device,"peer_id":uuid(),
                    "revision":uuid(),"name":name,"charter":"Fixture","project":"repo"},
                "binding":{"host":host,"thread":uuid(),"account":"fixture",
                    "cwd":"/fixture/repo/src","project":"/fixture/repo"},
                "doing":null,"updated":0,"teams":[]
            })
        };
        let gemini =
            json!({"gemini":{"project":uuid(),"pid":11,"helper":12,"trajectory":vec![1u8;32]}});
        let claude = json!({"claude":{"code":21,"mcp":22,"desktop":23,"host_session":uuid(),
            "proc_start":"synthetic","processes":vec![2u8;32],"socket_dev":1,"socket_ino":2}});
        let reg: Registry = serde_json::from_value(json!({
            "format":FORMAT,"device":device,"retired":[],"removals":[],
            "peers":[peer("owner",json!("codex")),peer("author",json!("codex")),
                peer("engineer",gemini),peer("tester",claude)]
        }))
        .unwrap();
        let owner = Pin::of(&reg.peers[0]);
        (reg, owner)
    }

    fn selection(kind: &str, target: &str) -> Selection {
        serde_json::from_value(json!({"kind":kind, "target":target,"role":"test","lead":true}))
            .unwrap()
    }

    fn blocked(reg: &Registry, owner: &Pin, s: Selection) -> String {
        resolve(reg, owner, vec![s]).err().unwrap().code
    }

    #[test]
    fn solo_defaults_do_not_assign_work_or_infer_permissions_from_text() {
        let (reg, owner) = registry();
        let members = resolve(&reg, &owner, vec![]).unwrap();
        assert_eq!(members.len(), 1);
        let m = &members[0];
        assert!(m.pin == owner && m.lead && !m.write && !m.review && !m.qa);
        let mut s = json!({"kind":"self","role":"write, review and accept","lead":true});
        let members = resolve(
            &reg,
            &owner,
            vec![serde_json::from_value(s.clone()).unwrap()],
        )
        .unwrap();
        assert!(!members[0].write && !members[0].review && !members[0].qa);
        s["grant"] = json!(true);
        assert!(serde_json::from_value::<Selection>(s).is_err());
        let mut m = serde_json::to_value(m).unwrap();
        m["grant"] = json!(true);
        assert!(serde_json::from_value::<Member>(m).is_err());
    }

    #[test]
    fn independent_checks_require_someone_other_than_the_sample_author() {
        let (reg, owner) = registry();
        let mut peer = selection("name", "author");
        peer.lead = false;
        for (review, qa) in [(true, false), (false, true)] {
            let mut lead = selection("self", "");
            lead.review = review;
            lead.qa = qa;
            assert_eq!(blocked(&reg, &owner, lead.clone()), "INVALID_ROSTER");
            assert!(resolve(&reg, &owner, vec![lead.clone(), peer.clone()]).is_err());

            let mut writer = peer.clone();
            writer.write = true;
            let mut members = resolve(&reg, &owner, vec![lead, writer]).unwrap();
            members[1].write = false;
            assert_eq!(
                validate(&reg, &owner, &members).unwrap_err().code,
                "INVALID_ROSTER"
            );
        }
        peer.review = true;
        peer.qa = true;
        assert!(resolve(&reg, &owner, vec![selection("self", ""), peer]).is_ok());
        let mut solo = selection("self", "");
        solo.write = true;
        assert!(resolve(&reg, &owner, vec![solo]).is_ok());
    }

    #[test]
    fn exact_registrations_can_omit_the_owner_but_must_keep_every_original_pin() {
        let (reg, owner) = registry();
        let mut author = selection("name", "author");
        author.write = true;
        let mut reviewer = selection("id", &reg.peers[2].profile.peer_id);
        reviewer.lead = false;
        reviewer.review = true;
        reviewer.qa = true;
        let members = resolve(&reg, &owner, vec![author, reviewer]).unwrap();
        assert_eq!(members.len(), 2);
        assert!(members[0].pin == Pin::of(&reg.peers[1]) && members[0].write);
        assert!(members[1].pin == Pin::of(&reg.peers[2]) && members[1].review && members[1].qa);
        for i in 0..=2 {
            let mut changed = reg.clone();
            changed.peers[i].profile.revision = uuid();
            assert!(validate(&changed, &owner, &members).is_err());
            let mut changed = reg.clone();
            changed.peers[i].binding.account = uuid();
            assert!(validate(&changed, &owner, &members).is_err());
            let mut changed = reg.clone();
            changed.peers.remove(i);
            assert!(validate(&changed, &owner, &members).is_err());
        }
    }

    #[test]
    fn identity_is_local_unique_and_checkout_scoped() {
        let (mut reg, owner) = registry();
        let by_name = selection("name", "author");
        let by_id = selection("id", &reg.peers[1].profile.peer_id);
        assert_eq!(
            blocked(&reg, &owner, selection("name", "auth")),
            "AGENT_REGISTRATION_REQUIRED"
        );
        assert_eq!(
            blocked(&reg, &owner, selection("id", "author")),
            "INVALID_TARGET"
        );
        assert_eq!(
            blocked(&reg, &owner, selection("self", "author")),
            "INVALID_TARGET"
        );
        reg.peers[2].profile.name = "author".into();
        assert_eq!(
            blocked(&reg, &owner, by_name.clone()),
            "AGENT_TARGET_REQUIRED"
        );
        reg.retired.insert("author".into());
        assert_eq!(blocked(&reg, &owner, by_name), "AGENT_CHANGED");
        assert!(resolve(&reg, &owner, vec![by_id.clone()]).is_ok());
        let mut changed = reg.clone();
        changed.peers[1].binding.project = "/other/repo".into();
        changed.peers[1].binding.cwd = "/other/repo/src".into();
        assert_eq!(
            blocked(&changed, &owner, by_id.clone()),
            "AGENT_ACCESS_REQUIRED"
        );
        let mut changed = reg.clone();
        changed.peers[1].profile.device_id = uuid();
        assert_eq!(
            blocked(&changed, &owner, by_id.clone()),
            "AGENT_ACCESS_REQUIRED"
        );
        let mut changed = reg.clone();
        changed.peers[1].profile.account_id = "team".into();
        assert_eq!(
            blocked(&changed, &owner, by_id.clone()),
            "AGENT_ACCESS_REQUIRED"
        );
        reg.peers[1]
            .binding
            .thread
            .clone_from(&owner.binding.thread);
        assert_eq!(blocked(&reg, &owner, by_id), "AGENT_CHANGED");
    }

    #[test]
    fn role_checks_also_apply_after_deserialization() {
        let (reg, owner) = registry();
        let mut author = selection("name", "author");
        author.lead = false;
        author.write = true;
        let members = resolve(&reg, &owner, vec![selection("self", ""), author]).unwrap();
        assert!(validate(&reg, &owner, &[]).is_err());
        for (i, field, invalid) in [
            (0, "lead", json!(false)),
            (1, "lead", json!(true)),
            (0, "write", json!(true)),
            (1, "qa", json!(true)),
            (1, "review", json!(true)),
            (0, "role", json!("  ")),
            (0, "role", json!("role\nchange")),
            (0, "role", json!("x".repeat(1025))),
        ] {
            let mut data = serde_json::to_value(&members).unwrap();
            data[i][field] = invalid;
            let changed: Vec<Member> = serde_json::from_value(data).unwrap();
            assert_eq!(
                validate(&reg, &owner, &changed).unwrap_err().code,
                "INVALID_ROSTER"
            );
        }
        let mut duplicate = members;
        duplicate[1].pin = owner.clone();
        assert_eq!(
            validate(&reg, &owner, &duplicate).unwrap_err().code,
            "DUPLICATE_AGENT"
        );
    }

    #[test]
    fn host_selection_uses_only_the_owners_exact_slot() {
        // Save real slots in a private child. Never change the test process's HOME.
        if std::env::var_os("TH_TEST_ROSTER_HOME").is_none() {
            let home = tempfile::tempdir().unwrap();
            let name = std::thread::current().name().unwrap().to_owned();
            let out = std::process::Command::new(std::env::current_exe().unwrap())
                .env("HOME", home.path())
                .env("TH_TEST_ROSTER_HOME", home.path())
                .args(["--exact", &name])
                .output()
                .unwrap();
            assert!(
                out.status.success() && String::from_utf8_lossy(&out.stdout).contains("1 passed"),
                "{}",
                String::from_utf8_lossy(&out.stdout)
            );
            return;
        }
        assert_eq!(
            std::env::var_os("HOME"),
            std::env::var_os("TH_TEST_ROSTER_HOME")
        );
        let (mut reg, owner) = registry();
        for (i, desktop) in [(1, "chatgpt"), (2, "gemini"), (3, "claude")] {
            let host = selection("host", desktop);
            assert_eq!(
                blocked(&reg, &owner, host.clone()),
                "AGENT_BINDING_REQUIRED"
            );
            let mut slot = Slot {
                chosen: None,
                pending: Some(uuid()),
            };
            owner.save_slot(desktop, &slot).unwrap();
            assert_eq!(blocked(&reg, &owner, host.clone()), "INVITATION_PENDING");
            slot.pending = None;
            slot.chosen = Some(Pin::of(&reg.peers[i]));
            owner.save_slot(desktop, &slot).unwrap();
            let members = resolve(&reg, &owner, vec![host]).unwrap();
            assert!(members[0].pin == Pin::of(&reg.peers[i]));
        }
        let codex = selection("host", "codex");
        let mut alias = selection("host", "chatgpt");
        alias.lead = false;
        assert_eq!(
            resolve(&reg, &owner, vec![codex.clone(), alias])
                .err()
                .unwrap()
                .code,
            "DUPLICATE_AGENT"
        );
        let mut mixed = vec![
            selection("self", ""),
            codex,
            selection("name", "engineer"),
            selection("id", &reg.peers[3].profile.peer_id),
        ];
        for member in &mut mixed[1..] {
            member.lead = false;
        }
        let pinned = resolve(&reg, &owner, mixed).unwrap();
        assert_eq!(pinned.len(), 4);
        let gemini = selection("host", "gemini");
        reg.peers[2].profile.revision = uuid();
        assert_eq!(blocked(&reg, &owner, gemini.clone()), "AGENT_CHANGED");
        assert!(validate(&reg, &owner, &pinned).is_err());
        reg.peers[0].profile.revision = uuid();
        let replacement = Pin::of(&reg.peers[0]);
        assert_eq!(
            blocked(&reg, &replacement, gemini),
            "AGENT_BINDING_REQUIRED"
        );
    }
}
