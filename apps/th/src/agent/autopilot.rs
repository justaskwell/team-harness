//! A one-task local contract. Host reasoning supplies the interpretation.
//! A plan fingerprint detects drift. It cannot substitute for user permission.
mod decisions;
mod dispatch;
mod roster;

use super::{Binding, Record, Registry, denied, directory, invite::Pin, parse, store, uuid};
use crate::{Error, Result};
use roster::{Member, Selection};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::path::PathBuf;

fn invalid() -> Error {
    Error::input(
        "INVALID_AUTOPILOT_INPUT",
        "Check the action, nonempty goal, confirmed criteria and fields in th schema agent.autopilot --json.",
    )
}
fn conflict() -> Error {
    Error::new(
        4,
        "AUTOPILOT_CHANGED",
        "Inspect the task and its current evidence before taking another action.",
    )
}
fn valid_text(s: &str) -> bool {
    !s.trim().is_empty()
        && !s
            .chars()
            .any(|c| c.is_control() && !matches!(c, '\n' | '\t' | '\r'))
}
fn digest(value: &impl Serialize) -> Result<String> {
    Ok(format!("{:x}", Sha256::digest(serde_json::to_vec(value)?)))
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
enum Mode {
    #[default]
    Discuss,
    Develop,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Plan {
    goal: String,
    criteria: Vec<String>,
    #[serde(default)]
    members: Vec<Selection>,
    #[serde(default)]
    mode: Mode,
    #[serde(default)]
    max_sends: u32,
}

#[derive(Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
enum Command {
    Status {},
    Stop {},
    Narrow {},
    Decide {
        version: u64,
        decision: decisions::Decision,
        basis: String,
    },
    Assess {
        version: u64,
        verdict: decisions::Verdict,
        basis: String,
    },
    Send {
        version: u64,
        to: String,
        purpose: dispatch::Purpose,
        text: String,
        request_id: String,
    },
}
#[derive(PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum State {
    Active,
    Stopped,
    DiscussionOnly,
    WaitingForUser,
    Finished,
    Ended,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Task {
    run: String,
    proof: String,
    owner: Pin,
    goal: String,
    criteria: Vec<String>,
    members: Vec<Member>,
    mode: Mode,
    remaining: u32,
    state: State,
    version: u64,
    events: Vec<decisions::Event>,
    review: Vec<decisions::Assessment>,
    requests: Vec<dispatch::Request>,
    // Only the verified return used to make the most recent decision may
    // carry the lead through that same native turn into the next stage.
    #[serde(skip_serializing_if = "Option::is_none")]
    deciding_reply: Option<String>,
}

fn path(id: &str, create: bool) -> Result<PathBuf> {
    Ok(store::child("autopilot", create)?.join(format!("{}.json", parse(id)?)))
}
fn get(id: &str) -> Result<Option<Task>> {
    let Some(task) = store::read::<Task>(&path(id, false)?)? else {
        return Ok(None);
    };
    if task.run != id || task.version == 0 {
        return Err(conflict());
    }
    Ok(Some(task))
}
fn load(id: &str) -> Result<Task> {
    get(id)?.ok_or_else(|| {
        Error::input(
            "UNKNOWN_AUTOPILOT",
            "Use the run ID of an existing local task.",
        )
    })
}
impl Task {
    fn save(&self) -> Result<()> {
        // Leave room for the MCP envelope and delivery stage changes.
        // An already large record must always remain stoppable.
        if self.state != State::Stopped
            && self.state != State::DiscussionOnly
            && serde_json::to_vec(self)?.len() > 48 * 1024
        {
            return Err(Error::input(
                "AUTOPILOT_CAPACITY",
                "Keep shared task evidence concise. Stop and reconcile this task before creating another.",
            ));
        }
        store::write(&path(&self.run, true)?, self)
    }
    fn member(&self, id: &str) -> Result<&Member> {
        self.members
            .iter()
            .find(|m| m.pin.id == id)
            .ok_or_else(denied)
    }
    fn lead(&self, id: &str) -> bool {
        self.members.iter().any(|m| m.lead && m.pin.id == id)
    }
    fn participant(&self, actor: &Pin) -> bool {
        &self.owner == actor || self.members.iter().any(|m| &m.pin == actor)
    }
    fn require(&self, reg: &Registry, version: u64) -> Result<()> {
        if self.state != State::Active || self.version != version {
            return Err(conflict());
        }
        roster::validate(reg, &self.owner, &self.members)
    }
    fn view(&self, reg: &Registry) -> Value {
        let members: Vec<_> = self
            .members
            .iter()
            .map(|m| {
                let live = m.pin.live(reg).ok();
                json!({"peer_id":m.pin.id,"revision":m.pin.revision,
                "name":live.map(|p|&p.profile.name),"desktop":directory::desktop(&m.pin.binding),
                "binding_current":live.is_some(),"role":m.role,"lead":m.lead,
                "write":m.write && self.mode==Mode::Develop && self.state==State::Active,"review":m.review,"qa":m.qa})
            })
            .collect();
        let requests: Vec<_> = self.requests.iter().map(|q| q.view(&self.run)).collect();
        json!({"run":self.run,"state":self.state,"version":self.version,"goal":self.goal,"mode":self.mode,
            "criteria":self.criteria,"members":members,"remaining":self.remaining,
            "events":self.events,"review":self.review,"requests":requests,
            "effects":"Check prior effects in the original hosts. Queued inputs and running processes can survive a stop."})
    }
}

fn make_plan(
    reg: &Registry,
    actor: Pin,
    mut input: Value,
    preview: bool,
    check: impl Fn() -> Result<()>,
) -> Result<Value> {
    let obj = input.as_object_mut().ok_or_else(invalid)?;
    obj.remove("action");
    let (id, expected) = if preview {
        (uuid(), None)
    } else {
        let proof = obj.remove("proof").ok_or_else(invalid)?;
        (
            parse(
                obj.remove("run")
                    .as_ref()
                    .and_then(Value::as_str)
                    .ok_or_else(invalid)?,
            )?,
            Some(proof),
        )
    };
    let plan: Plan = serde_json::from_value(input).map_err(|_| invalid())?;
    if !valid_text(&plan.goal)
        || plan.criteria.is_empty()
        || !plan.criteria.iter().all(|s| valid_text(s))
    {
        return Err(invalid());
    }
    let members = roster::resolve(reg, &actor, plan.members.clone())?;
    if members.iter().any(|m| m.write) != (plan.mode == Mode::Develop) {
        return Err(Error::input(
            "INVALID_ROSTER",
            "Develop requires one named writer. Discussion has none.",
        ));
    }
    let proof = digest(&(&id, &actor, &plan, &members))?;
    let mut start = serde_json::to_value(&plan)?;
    start["action"] = json!("start");
    start["run"] = json!(id);
    start["proof"] = json!(proof);
    let task = Task {
        run: id,
        proof,
        owner: actor,
        members,
        goal: plan.goal,
        criteria: plan.criteria,
        mode: plan.mode,
        remaining: plan.max_sends,
        state: State::Active,
        version: 1,
        events: vec![],
        review: vec![],
        requests: vec![],
        deciding_reply: None,
    };
    check()?;
    if let Some(hash) = expected {
        if hash != task.proof {
            return Err(conflict());
        }
        if let Some(saved) = get(&task.run)? {
            if saved.owner != task.owner || saved.proof != task.proof {
                return Err(conflict());
            }
            return Ok(saved.view(reg));
        }
        task.save()?;
        Ok(task.view(reg))
    } else {
        let mut result = task.view(reg);
        result["state"] = json!("planned");
        result["start"] = start;
        if serde_json::to_vec(&result)?.len() > 48 * 1024 {
            return Err(invalid());
        }
        Ok(result)
    }
}

pub(super) fn allows(reg: &Registry, id: &str, r: &Record) -> bool {
    load(id).is_ok_and(|task| task.permits(reg, r))
}

// Terminal success can race the last native completion. Only existing,
// answered attempts with an observable receipt qualify for inspection.
// Never use this predicate in a tool authorization or a send path.
pub(super) fn inspect_closed(reg: &Registry, r: &Record, reply: bool) -> bool {
    let Some(id) = &r.autopilot else { return false };
    if r.inactive()
        || r.answer.is_none()
        || r.shutdown().is_some()
        || !r
            .attempt(reply)
            .zip(r.endpoint(reply))
            .is_some_and(|(a, b)| a.observable_question(b) && !a.stopped() && !a.stalled())
    {
        return false;
    }
    load(id).is_ok_and(|task| {
        task.state == State::Finished
            && task.request(r).is_some()
            && roster::validate(reg, &task.owner, &task.members).is_ok()
    })
}

// The registry lock orders scope changes, membership and admission. Release it
// before using Send's registry -> request lock path. The worker rechecks the
// reservation, pins and version even after a successful save.
pub(super) fn run(
    b: &Binding,
    mut input: Value,
    origin: Option<&str>,
    check: impl Fn() -> Result<()>,
    refresh: impl Fn() -> Result<()>,
) -> Result<Value> {
    let guard = store::registry_after_proof(&refresh)?;
    let registry = Registry::load()?;
    let actor = Pin::of(registry.caller(b)?);
    let action = input["action"].as_str().ok_or_else(invalid)?;
    if matches!(action, "plan" | "start") {
        if origin.is_some() {
            return Err(denied());
        }
        return make_plan(&registry, actor, input.clone(), action == "plan", check);
    }
    let id = parse(
        input
            .as_object_mut()
            .and_then(|o| o.remove("run"))
            .as_ref()
            .and_then(Value::as_str)
            .ok_or_else(invalid)?,
    )?;
    let command: Command = serde_json::from_value(input).map_err(|_| invalid())?;
    let mut task = load(&id)?;
    if !task.participant(&actor) {
        return Err(denied());
    }
    let mut reply = None;
    if let Some(source) = origin {
        let r = Record::get(source)?;
        if r.answer.is_some() && r.sender.as_ref() == Some(b) {
            reply = Some(source.to_owned());
        }
        if r.autopilot.as_deref() != Some(id.as_str()) || !registry.authorized(&r) {
            return Err(denied());
        }
    }
    match command {
        Command::Status {} => {
            check()?;
            return Ok(task.view(&registry));
        }
        Command::Stop {} | Command::Narrow {} => {
            if actor != task.owner && !task.lead(&actor.id) {
                return Err(denied());
            }
            let next = if matches!(command, Command::Stop {}) {
                State::Stopped
            } else {
                State::DiscussionOnly
            };
            if task.state != next {
                if !(task.state == State::Active
                    || task.state == State::WaitingForUser
                    || task.state == State::DiscussionOnly && next == State::Stopped)
                {
                    return Err(conflict());
                }
                task.mode = Mode::Discuss;
                task.state = next;
                task.version += 1;
            }
        }
        Command::Decide {
            version,
            decision,
            basis,
        } => {
            task.require(&registry, version)?;
            task.decide(&actor.id, decision, basis)?;
            task.deciding_reply = reply;
        }
        Command::Assess {
            version,
            verdict,
            basis,
        } => {
            task.require(&registry, version)?;
            task.assess(&actor.id, verdict, basis)?;
        }
        Command::Send {
            version,
            to,
            purpose,
            text,
            request_id,
        } => {
            task.require(&registry, version)?;
            let send = task.reserve(&registry, &actor, &to, purpose, &text, &request_id)?;
            check()?;
            task.save()?;
            drop(guard);
            let r = send.save_scoped(Some(id.clone()), |_| check(), refresh)?;
            crate::daemon::notify_agent(r.id());
            return Ok(load(&id)?.view(&Registry::load()?));
        }
    }
    check()?;
    task.save()?;
    Ok(task.view(&registry))
}
