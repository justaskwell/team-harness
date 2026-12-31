use super::{
    endpoint::{Adapter, caller, rebind},
    mailbox,
    store::{
        Binding, Grant, Peer, Registry, Route, denied, lock, now, parse, records, stale, uuid,
    },
};
use crate::{Error, Result, daemon, page, runtime, workspace};
use clap::ArgMatches;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use th_mailbox::Profile;

pub(super) fn project(path: &Path) -> Option<PathBuf> {
    path.ancestors()
        .find(|p| p.join(".git").exists())
        .map(Path::to_owned)
}
pub(super) fn owner(interactive: bool, description: &str) -> Result<()> {
    if !interactive {
        return Err(denied());
    }
    let prompt = crate::output::human(json!({"owner_action":description}));
    if runtime::prompt(&format!("{prompt}Allow this operation once? [y/N]"))?
        .eq_ignore_ascii_case("y")
    {
        Ok(())
    } else {
        Err(Error::input("CANCELLED", "No owner action taken."))
    }
}
pub(super) fn value(m: &ArgMatches, k: &str) -> Option<String> {
    m.get_one::<String>(k).cloned()
}
fn field(s: &str, max: usize) -> bool {
    !s.trim().is_empty() && s.len() <= max && !s.contains(char::is_control)
}
fn label(project: &Path) -> String {
    project
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("project")
        .to_owned()
}

pub(super) fn enroll(
    reg: &mut Registry,
    m: &ArgMatches,
    b: Binding,
    name: &str,
) -> Result<Profile> {
    let charter = value(m, "charter");
    let doing = value(m, "doing");
    let replace = value(m, "replace").map(|id| id.to_ascii_lowercase());
    if !field(name, 128)
        || name.chars().any(char::is_whitespace)
        || name.starts_with('-')
        || parse(name).is_ok()
        || doing.as_deref().is_some_and(|s| !field(s, 1024))
    {
        return Err(Error::input(
            "INVALID_PROFILE",
            "Use a short name without spaces and a single-line activity.",
        ));
    }
    let index = reg.peers.iter().position(|p| p.profile.name == name);
    let prior = index.map(|i| reg.peers[i].clone());
    if reg
        .peers
        .iter()
        .any(|p| p.binding.same_conversation(&b) && p.profile.name != name)
    {
        return Err(Error::new(
            4,
            "AGENT_THREAD_REGISTERED",
            "Retire the current name before registering another.",
        ));
    }
    let mut peer = if let Some(mut p) = prior {
        if p.binding != b {
            rebind(&p, &b, replace.as_deref())?;
            p.profile.revision = uuid();
            p.binding = b;
            p.doing = None;
            reg.removals.append(&mut p.teams);
        } else if replace.is_some() {
            return Err(stale());
        }
        p
    } else {
        if replace.is_some() {
            return Err(stale());
        }
        Peer {
            profile: Profile {
                account_id: "local".into(),
                device_id: reg.device.clone(),
                peer_id: uuid(),
                revision: uuid(),
                name: name.into(),
                charter: String::new(),
                project: label(&b.project),
            },
            binding: b,
            doing: None,
            updated: now(),
            teams: Vec::new(),
        }
    };
    if let Some(charter) = charter {
        peer.profile.charter = charter;
    }
    if !peer.profile.valid() {
        return Err(Error::input(
            "CHARTER_REQUIRED",
            "Provide a single-line --charter of 1 to 1024 UTF-8 bytes.",
        ));
    }
    if let Some(activity) = doing {
        peer.doing = Some(activity);
        peer.updated = now();
    } else if index.is_some_and(|i| reg.peers[i].profile != peer.profile) {
        peer.updated = now();
    }
    let info = peer.profile.clone();
    if let Some(i) = index {
        reg.peers[i] = peer;
    } else {
        reg.peers.push(peer);
    }
    Ok(info)
}

pub(super) fn public(p: &Profile) -> Value {
    json!({"name":p.name,"peer_id":p.peer_id,"revision":p.revision,"charter":p.charter,"project":p.project,"account_id":p.account_id,"device_id":p.device_id,"host_status":"unknown"})
}

pub(super) fn selected<'a>(peer: &'a Peer, r: &Route) -> Result<&'a Grant> {
    peer.teams
        .iter()
        .find(|t| &t.route == r && t.published)
        .ok_or_else(|| {
            Error::new(
                3,
                "TEAM_AGENT_REQUIRED",
                "Register this local conversation for the selected team first.",
            )
        })
}

fn scope_change(
    reg: &mut Registry,
    idx: usize,
    c: &workspace::TeamConnection,
    add: bool,
    revision: Option<&str>,
) -> Result<Profile> {
    let r = Route::new(c, &reg.device);
    let peer = &mut reg.peers[idx];
    if add && !peer.binding.accepts_team() {
        return Err(denied());
    }
    if let Some(i) = peer.teams.iter().position(|g| g.route == r) {
        let profile = peer.teams[i].profile.clone();
        if !add {
            if revision.is_some_and(|v| v != profile.revision) {
                return Err(stale());
            }
            reg.removals.push(peer.teams.remove(i));
        }
        return Ok(profile);
    }
    if !add {
        return Err(stale());
    }
    let profile = Profile {
        account_id: r.account.clone(),
        peer_id: uuid(),
        revision: uuid(),
        ..peer.profile.clone()
    };
    peer.teams.push(Grant {
        route: r,
        profile: profile.clone(),
        published: false,
        verified: None,
    });
    Ok(profile)
}

fn publish_grant(
    c: &workspace::TeamConnection,
    profile: &Profile,
    before: &Registry,
) -> Result<()> {
    let _publishing = lock(&format!("enroll-{}", profile.peer_id))?;
    let current = Registry::load()?;
    if !current
        .peers
        .iter()
        .flat_map(|p| &p.teams)
        .any(|g| &g.profile == profile)
    {
        return Err(stale());
    }
    if let Err(e) = mailbox::register(c, profile) {
        // Only a definitive rejection of the first attempt can be
        // forgotten. A lost reply still needs remote retirement.
        let initial = !before
            .peers
            .iter()
            .flat_map(|p| &p.teams)
            .any(|g| &g.profile == profile);
        if initial
            && matches!(
                e.code.as_str(),
                "MAILBOX_ACCESS_DENIED"
                    | "MAILBOX_UNSUPPORTED"
                    | "MAILBOX_INPUT"
                    | "MAILBOX_RETIRED"
                    | "LOGIN_REQUIRED"
            )
        {
            let _guard = lock("registry")?;
            let mut fresh = Registry::load()?;
            for p in &mut fresh.peers {
                p.teams.retain(|g| g.published || &g.profile != profile);
            }
            fresh.save()?;
        }
        return Err(e);
    }
    let _guard = lock("registry")?;
    let mut fresh = Registry::load()?;
    let grant = fresh
        .peers
        .iter_mut()
        .flat_map(|p| &mut p.teams)
        .find(|g| &g.profile == profile)
        .ok_or_else(stale)?;
    grant.route.revalidated()?;
    grant.published = true;
    grant.verified = Some(uuid());
    fresh.save()?;
    Ok(())
}

pub(super) fn named_connection(alias: &str) -> Result<workspace::TeamConnection> {
    let c = workspace::connection(Some(alias))?;
    if c.record["alias"].as_str() != Some(alias) {
        return Err(denied());
    }
    Ok(c)
}
fn connection(name: &str, b: Option<&Binding>) -> Result<workspace::TeamConnection> {
    if b.is_some_and(Binding::project_mcp) {
        named_connection(name)
    } else {
        workspace::connection(Some(name))
    }
}
fn retiring_profile<'a>(peer: &'a Peer, route: Option<&Route>) -> Result<&'a Profile> {
    match route {
        None => Ok(&peer.profile),
        Some(scope) => peer
            .teams
            .iter()
            .find(|g| &g.route == scope)
            .map(|g| &g.profile)
            .ok_or_else(stale),
    }
}

fn admit_scope(b: &Binding, previous: Option<&Peer>, team: bool, add: bool) -> Result<()> {
    if team && !b.accepts_team() {
        return Err(denied());
    }
    // A native consent names one scope. Retiring or rebinding a local
    // registration must never also retire undisclosed team enrollments.
    if b.project_mcp()
        && !team
        && previous.is_some_and(|p| !p.teams.is_empty() && (!add || p.binding != *b))
    {
        return Err(Error::new(
            4,
            "AGENT_TEAM_ENROLLED",
            "Withdraw each team enrollment before retiring or replacing this local registration.",
        ));
    }
    Ok(())
}

pub(super) fn registration(m: &ArgMatches, add: bool, interactive: bool) -> Result<Value> {
    registration_with(m, add, interactive, caller, || Ok(()))
}
pub(super) fn registration_with(
    m: &ArgMatches,
    add: bool,
    interactive: bool,
    resolve: impl FnOnce() -> Result<Binding>,
    recheck: impl FnOnce() -> Result<()>,
) -> Result<Value> {
    let name = m.get_one::<String>("name").unwrap();
    let team = value(m, "team");
    let before = Registry::load()?;
    let previous = before.peers.iter().find(|p| p.profile.name == *name);
    // Fail before taking any write lock or mistaking a host access error for
    // a missing grant. Preserve the explicit owner path for retirement.
    let binding = match resolve() {
        Err(error) if add || !interactive => return Err(error),
        result => result,
    };
    let connection = team
        .as_deref()
        .map(|s| connection(s, binding.as_ref().ok()))
        .transpose()?;
    let local_mcp = binding.as_ref().is_ok_and(Binding::project_mcp);
    if let Ok(b) = &binding {
        admit_scope(b, previous, connection.is_some(), add)?;
    }
    if !add && previous.is_some_and(|p| binding.as_ref().ok() != Some(&p.binding)) {
        let p = previous.unwrap();
        let scope = connection.as_ref().map(|c| Route::new(c, &before.device));
        let selected = retiring_profile(p, scope.as_ref())?;
        if value(m, "revision").is_some_and(|v| !v.eq_ignore_ascii_case(&selected.revision)) {
            return Err(stale());
        }
        owner(
            interactive,
            &format!(
                "Retire {} in {} at revision {} for {}.",
                name,
                p.binding.project.display(),
                selected.revision,
                team.as_deref().unwrap_or("local and all teams")
            ),
        )?;
    }
    if add && let Some(c) = &connection {
        if previous.map(|p| &p.binding) != binding.as_ref().ok() || previous.is_none() {
            return Err(denied());
        }
        // A failed capability check never creates a pending remote removal.
        mailbox::probe(c)?;
    }
    let guard = lock("registry")?;
    let mut reg = Registry::load()?;
    if previous.is_some() && before.device != reg.device
        || previous != reg.peers.iter().find(|p| p.profile.name == *name)
    {
        return Err(stale());
    }
    // A pending tool call may have stopped while waiting for the lock. Also
    // check before disclosing the previous revision to a reopened root.
    recheck()?;
    let revision = if add {
        None
    } else {
        value(m, "revision").map(|id| id.to_ascii_lowercase())
    };
    let profile = if add && connection.is_none() {
        enroll(&mut reg, m, binding?, name)?
    } else {
        let idx = reg
            .peers
            .iter()
            .position(|p| p.profile.name == *name)
            .ok_or_else(denied)?;
        if add && binding? != reg.peers[idx].binding {
            return Err(denied());
        }
        if let Some(c) = &connection {
            scope_change(&mut reg, idx, c, add, revision.as_deref())?
        } else {
            let mut p = reg.peers.remove(idx);
            if revision.is_some_and(|v| v != p.profile.revision) {
                return Err(stale());
            }
            reg.retired.insert(name.clone());
            reg.removals.append(&mut p.teams);
            p.profile
        }
    };
    reg.save()?;
    drop(guard);
    if let Some(c) = &connection
        && add
    {
        publish_grant(c, &profile, &before)?;
    }
    // Old team removals with a reused name belong to the daemon.
    if !local_mcp {
        for g in reg.removals.iter().filter(|g| g.profile.name == *name) {
            let _ = remove_grant(g);
        }
    }
    let ready = daemon::notify_agent("registry");
    registration_receipt(&reg.device, &profile, add, team.as_deref(), ready)
}

pub(super) fn registration_receipt(
    device: &str,
    profile: &Profile,
    add: bool,
    team: Option<&str>,
    ready: bool,
) -> Result<Value> {
    let name = profile.name.as_str();
    let pending = Registry::load()?
        .removals
        .iter()
        .filter(|g| g.profile.name == name)
        .count();
    let active = records()?
        .into_iter()
        .flatten()
        .filter(|r| {
            [&r.exchange.sender, &r.exchange.recipient]
                .iter()
                .any(|p| p.name == name && p.device_id == device)
                && [&r.question, &r.response]
                    .into_iter()
                    .flatten()
                    .any(|a| a.submitted && a.stage != "completed")
        })
        .count();
    Ok(
        json!({"peer":public(profile),"registered":add,"scope":if team.is_some(){"team"}else{"local"},"team":team,
        "listener_ready":ready,"wake_up":if !add{"New contact in the withdrawn scope is blocked. Queued work may still run."}else if team.is_some(){"Agents registered for this team can wake this conversation and use the receiving desktop's model allowance."}else{"Registered peers under this OS user can wake this conversation and use the receiving desktop's model allowance."},
        "pending_removals":pending,"in_flight":active}),
    )
}
pub(super) fn remove_grant(g: &Grant) -> Result<()> {
    mailbox::unregister(&g.route.resolve()?, &g.profile)?;
    let _lock = lock("registry")?;
    let mut reg = Registry::load()?;
    reg.removals.retain(|p| p != g);
    reg.save()
}

pub(super) fn desktop(binding: &Binding) -> &'static str {
    match binding.adapter() {
        Adapter::NativeQueue => "chatgpt",
        Adapter::ProjectWindow => "gemini",
        Adapter::ProjectInbox => "claude",
    }
}

// Local discovery discloses the declared profile and the revision needed to
// identify a replacement. A registration update is never a host observation.
fn local_row(peer: &Peer) -> Value {
    let p = &peer.profile;
    json!({
        "peer_id":p.peer_id, "name":p.name, "revision":p.revision,
        "desktop":desktop(&peer.binding), "project":p.project, "charter":p.charter,
        "doing":peer.doing, "registration_updated_at":peer.updated,
        "title":null, "last_activity_at":null, "host_status":"unknown",
    })
}

pub(super) fn find(m: &ArgMatches) -> Result<Value> {
    search(m, caller)
}

pub(super) fn find_with(m: &ArgMatches, b: &Binding) -> Result<Value> {
    search(m, || Ok(b.clone()))
}

fn search(m: &ArgMatches, resolve: impl FnOnce() -> Result<Binding>) -> Result<Value> {
    // Only find accepts search text and a team. An ordinary local read
    // deliberately skips caller detection, including when there are host hints.
    let team = m.try_get_one::<String>("team").ok().flatten();
    let bound = m.get_flag("bound");
    let binding = (bound || team.is_some()).then(resolve).transpose()?;
    let reg = Registry::load()?;
    let mut rows = if let Some(s) = team {
        let b = binding.as_ref().ok_or_else(denied)?;
        let me = reg.caller(b)?;
        let c = connection(s, Some(b))?;
        let route = Route::new(&c, &reg.device);
        let enrolled = selected(me, &route)?;
        let rows = mailbox::find(&c)?;
        let fresh = Registry::load()?;
        if !rows.contains(&enrolled.profile)
            || fresh.device != reg.device
            || selected(fresh.caller(b)?, &route)? != enrolled
        {
            return Err(denied());
        }
        route.access()?;
        rows.iter().map(public).collect::<Vec<_>>()
    } else {
        let ids = if bound {
            let me = reg.caller(binding.as_ref().ok_or_else(denied)?)?;
            Some(super::invite::bound_ids(&reg, me)?)
        } else {
            None
        };
        let host = m.get_one::<String>("desktop");
        let project = m.get_one::<String>("project");
        reg.peers
            .iter()
            .filter(|p| {
                host.is_none_or(|h| h == desktop(&p.binding))
                    && project.is_none_or(|label| label == &p.profile.project)
                    && ids
                        .as_ref()
                        .is_none_or(|set| set.contains(&p.profile.peer_id))
            })
            .map(local_row)
            .collect()
    };
    if let Ok(Some(text)) = m.try_get_one::<String>("text") {
        let query = text.to_lowercase();
        rows.retain(|row| {
            let all = ["name", "charter", "project", "doing", "peer_id", "desktop"]
                .map(|key| row[key].as_str().unwrap_or_default())
                .join(" ")
                .to_lowercase();
            query.split_whitespace().all(|word| all.contains(word))
        });
    }
    rows.sort_by(|a, b| a["peer_id"].as_str().cmp(&b["peer_id"].as_str()));
    page(m, rows)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent::{claude::metadata::Desktop, endpoint::Host};

    fn registry() -> Registry {
        serde_json::from_value(json!({
            "format":crate::agent::store::FORMAT, "device":uuid(), "peers":[], "retired":[], "removals":[]
        }))
        .unwrap()
    }

    fn desktop() -> Binding {
        Binding {
            host: Host::Claude(Desktop {
                code: 400,
                mcp: 401,
                app: 398,
                host_session: format!("local_{}", uuid()),
                proc_start: "first".into(),
                processes: [1; 32],
                socket_dev: 3,
                socket_ino: 8,
            }),
            thread: uuid(),
            project: "/private/checkout".into(),
            cwd: "/private/checkout/src".into(),
            account: "private-account".into(),
        }
    }

    fn register(
        reg: &mut Registry,
        binding: &Binding,
        name: &str,
        replace: Option<&str>,
    ) -> Result<Profile> {
        let mut args = vec![
            "th",
            "agent",
            "register",
            name,
            "--charter",
            "Review changes",
        ];
        if let Some(id) = replace {
            args.extend(["--replace", id]);
        }
        let parsed = crate::cli::cli().try_get_matches_from(args).unwrap();
        enroll(reg, crate::cli::leaf(&parsed).1, binding.clone(), name)
    }

    #[test]
    fn reopened_claude_root_gets_a_scoped_hint_and_must_replace_the_exact_revision() {
        let mut reg = registry();
        let first = desktop();
        let original = register(&mut reg, &first, "review", None).unwrap();
        let mut reopened = first.clone();
        let Host::Claude(host) = &mut reopened.host else {
            unreachable!()
        };
        host.app += 100;
        host.code += 100;
        host.mcp += 100;
        host.proc_start = "next".into();
        host.processes = [2; 32];
        host.socket_ino += 1;

        let error = register(&mut reg, &reopened, "review", None).unwrap_err();
        assert_eq!(error.code, "AGENT_REPLACEMENT_REQUIRED");
        assert_eq!(
            error.data,
            json!({
                "name":"review", "revision":original.revision,
                "project":"checkout", "peer_id":original.peer_id
            })
        );
        assert_eq!(reg.caller(&first).unwrap().profile, original);
        assert!(reg.caller(&reopened).is_err());

        let fresh = register(&mut reg, &reopened, "review", Some(&original.revision)).unwrap();
        assert_eq!(fresh.peer_id, original.peer_id);
        assert_ne!(fresh.revision, original.revision);
        assert_eq!(reg.caller(&reopened).unwrap().profile, fresh);
        assert!(reg.caller(&first).is_err());
        assert!(reg.retired.is_empty());
        for binding in [&first, &reopened] {
            let stale =
                register(&mut reg, binding, "review", Some(&original.revision)).unwrap_err();
            assert_eq!(stale.code, "AGENT_CHANGED");
            assert!(stale.data.is_null());
        }
        assert_eq!(
            register(&mut reg, &reopened, "review", None).unwrap(),
            fresh
        );
    }

    #[test]
    fn a_revision_cannot_create_a_peer_or_reveal_or_replace_another_claude_root() {
        let mut reg = registry();
        let first = desktop();
        let error = register(&mut reg, &first, "review", Some(&uuid())).unwrap_err();
        assert_eq!(error.code, "AGENT_CHANGED");
        assert_eq!(reg.peers.len(), 0);
        let original = register(&mut reg, &first, "review", None).unwrap();
        let mut mcp = first.clone();
        let Host::Claude(host) = &mut mcp.host else {
            unreachable!()
        };
        host.mcp += 1;
        let mut changed = mcp.clone();
        let Host::Claude(host) = &mut changed.host else {
            unreachable!()
        };
        host.host_session = format!("local_{}", uuid());
        for other in [
            changed,
            Binding {
                thread: uuid(),
                ..mcp.clone()
            },
            Binding {
                account: "other".into(),
                ..mcp.clone()
            },
            Binding {
                project: "/other".into(),
                ..mcp.clone()
            },
            Binding {
                cwd: "/private/checkout/other".into(),
                ..mcp.clone()
            },
            Binding {
                host: Host::Codex,
                ..mcp.clone()
            },
        ] {
            for replace in [None, Some(original.revision.as_str())] {
                let error = register(&mut reg, &other, "review", replace).unwrap_err();
                assert_eq!(error.code, "AGENT_ACCESS_REQUIRED");
                assert!(error.data.is_null());
            }
        }
        assert!(register(&mut reg, &mcp, "other", Some(&original.revision)).is_err());
        assert_eq!(reg.peers.len(), 1);
        assert_eq!(reg.caller(&first).unwrap().profile, original);
        let next = register(&mut reg, &mcp, "review", Some(&original.revision)).unwrap();
        assert_eq!(original.peer_id, next.peer_id);
    }

    #[test]
    fn separate_team_grant_and_retirement_review_pin_the_same_revision() {
        let mut reg = registry();
        let b = desktop();
        let local = register(&mut reg, &b, "review", None).unwrap();
        let c: workspace::TeamConnection = serde_json::from_value(json!({
            "connection_id":uuid(),"account_id":uuid(),"server":"https://qa.invalid",
            "workspace_id":uuid(),"application_id":uuid(),"space":"fixture",
            "role":"viewer","binding_id":uuid()
        }))
        .unwrap();
        let route = Route::new(&c, &reg.device);
        assert!(retiring_profile(&reg.peers[0], Some(&route)).is_err());
        let team = scope_change(&mut reg, 0, &c, true, None).unwrap();
        assert_ne!(local.revision, team.revision);
        let previous = Some(&reg.peers[0]);
        assert!(admit_scope(&b, previous, false, false).is_err());
        assert!(admit_scope(&b, previous, true, false).is_ok());
        assert!(admit_scope(&b, previous, false, true).is_ok());
        let mut reopened = b.clone();
        if let Host::Claude(h) = &mut reopened.host {
            h.mcp += 1;
        }
        assert!(admit_scope(&reopened, previous, false, true).is_err());
        assert!(selected(&reg.peers[0], &route).is_err());
        assert_eq!(
            retiring_profile(&reg.peers[0], Some(&route)).unwrap(),
            &team
        );
        assert_eq!(retiring_profile(&reg.peers[0], None).unwrap(), &local);
        assert!(scope_change(&mut reg, 0, &c, false, Some(&local.revision)).is_err());
        assert_eq!(
            scope_change(&mut reg, 0, &c, false, Some(&team.revision)).unwrap(),
            team
        );
        assert_eq!(reg.removals.len(), 1);
        assert_eq!(reg.caller(&b).unwrap().profile, local);
    }
}
