use super::{
    host, mailbox,
    store::{
        Binding, Grant, Peer, Registry, Route, denied, lock, now, parse, records, stale, uuid,
    },
};
use crate::{Error, Result, daemon, page, runtime, workspace};
use clap::ArgMatches;
use serde_json::{Value, json};
use std::{
    env,
    path::{Path, PathBuf},
};
use th_mailbox::Profile;

pub(super) fn project(path: &Path) -> Option<PathBuf> {
    path.ancestors()
        .find(|p| p.join(".git").exists())
        .map(Path::to_owned)
}
pub(super) fn caller() -> Result<Binding> {
    caller_with_reader().map(|(binding, _)| binding)
}
pub(super) enum Reader {
    Chat(Box<host::Reader>),
    Gemini(Binding),
    Claude(Binding),
}
impl Reader {
    pub fn current(&mut self, attempt: &str, body: &str, turn: Option<&str>) -> Result<bool> {
        match self {
            Self::Chat(r) => r.current(attempt, body, turn),
            Self::Gemini(b) => super::gemini::current(b, body),
            Self::Claude(b) => super::claude::inbox::current(b, body, turn),
        }
    }
    pub fn can_reply(&mut self, d: &host::Delivery<'_>, turn: Option<&str>) -> Result<bool> {
        match self {
            Self::Chat(r) => r.can_reply(d, turn),
            Self::Gemini(b) => super::gemini::current(b, d.body),
            Self::Claude(b) => super::claude::inbox::current(b, d.body, turn),
        }
    }
}
pub(super) fn caller_with_reader() -> Result<(Binding, Reader)> {
    use super::ancestry::{Source, source};
    let thread = match source(false)? {
        Source::Gemini => {
            let binding = super::gemini::caller()?;
            return Ok((binding.clone(), Reader::Gemini(binding)));
        }
        Source::Codex(id) => parse(id.to_str().ok_or_else(denied)?).map_err(|_| denied())?,
        _ => return Err(denied()),
    };
    let current = env::current_dir()?.canonicalize()?;
    let (found, reader) = host::Reader::open(&thread)?;
    let root = project(&found.cwd).unwrap_or_else(|| found.cwd.clone());
    if !current.starts_with(&root) || project(&current) != project(&found.cwd) {
        return Err(denied());
    }
    Ok((
        Binding {
            host: super::endpoint::Host::Codex,
            thread,
            cwd: found.cwd,
            project: root,
            account: found.account,
        },
        Reader::Chat(Box::new(reader)),
    ))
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
fn enroll(reg: &mut Registry, m: &ArgMatches, b: Binding, name: &str) -> Result<Profile> {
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
            if replace.as_deref() != Some(&p.profile.revision) {
                return Err(Error::new(4,"AGENT_REPLACEMENT_REQUIRED","Review the current project and revision before using --replace REV with a charter.").data(json!({"name":name,"peer_id":p.profile.peer_id,"project":p.binding.project,"revision":p.profile.revision})));
            }
            if !p.binding.same_host(&b)
                || p.binding.project != b.project
                || p.binding.account != b.account
            {
                return Err(denied());
            }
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
    if doing.is_some() {
        peer.doing = doing;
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

pub(super) fn registration(m: &ArgMatches, add: bool, interactive: bool) -> Result<Value> {
    registration_with(m, add, interactive, caller)
}
pub(super) fn registration_with(
    m: &ArgMatches,
    add: bool,
    interactive: bool,
    resolve: impl FnOnce() -> Result<Binding>,
) -> Result<Value> {
    let name = m.get_one::<String>("name").unwrap();
    let team = value(m, "team");
    let connection = team
        .as_deref()
        .map(|s| workspace::connection(Some(s)))
        .transpose()?;
    let before = Registry::load()?;
    let previous = before.peers.iter().find(|p| p.profile.name == *name);
    // Fail before taking any write lock or mistaking a host access error for
    // a missing grant. Preserve the explicit owner path for retirement.
    let binding = match resolve() {
        Err(error) if add || !interactive => return Err(error),
        result => result,
    };
    let local_mcp = binding
        .as_ref()
        .is_ok_and(|b| matches!(b.host, super::endpoint::Host::Claude(_)));
    if !add && previous.is_some_and(|p| binding.as_ref().ok() != Some(&p.binding)) {
        let p = previous.unwrap();
        owner(
            interactive,
            &format!(
                "Retire {} in {} at revision {} for {}.",
                name,
                p.binding.project.display(),
                p.profile.revision,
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
    if previous != reg.peers.iter().find(|p| p.profile.name == *name) {
        return Err(stale());
    }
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

fn registration_receipt(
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
        "listener_ready":ready,"wake_up":if !add{"New contact in the withdrawn scope is blocked. Queued work may still run."}else if team.is_some(){"Agents registered for this team can wake this conversation and use your Codex allowance."}else{"Registered peers under this OS user can wake this conversation and use the receiving desktop's model allowance."},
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

pub(super) fn find(m: &ArgMatches) -> Result<Value> {
    let b = caller()?;
    let reg = Registry::load()?;
    let me = reg.caller(&b)?;
    let query = value(m, "text").unwrap_or_default().to_lowercase();
    let mut rows = if let Some(s) = value(m, "team") {
        let c = workspace::connection(Some(&s))?;
        selected(me, &Route::new(&c, &reg.device))?;
        mailbox::find(&c)?.iter().map(public).collect::<Vec<_>>()
    } else {
        reg.peers
            .iter()
            .map(|p| {
                let mut row = public(&p.profile);
                row["doing"] = json!(p.doing);
                row["updated_at"] = json!(p.updated);
                row
            })
            .collect()
    };
    rows.retain(|row| {
        let all = ["name", "charter", "project", "doing", "peer_id"]
            .map(|key| row[key].as_str().unwrap_or_default())
            .join(" ")
            .to_lowercase();
        query.split_whitespace().all(|word| all.contains(word))
    });
    rows.sort_by_key(|p| p["peer_id"].as_str().unwrap_or_default().to_owned());
    page(m, rows)
}
