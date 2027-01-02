//! A single live connection to one interactive CLI. The daemon supervises
//! the terminal. Desktop belongs to the operator and is never automated here.
pub(super) mod authority;
mod events;
mod terminal;
#[cfg(test)]
mod tests;
mod worker;

use super::{
    Authority, Error, History, Job, Request, Result, State, Workspace, conflict, digest, invalid,
    missing, now, store, valid,
};
use clap::ArgMatches;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::path::PathBuf;
pub(in crate::job) use worker::{perform, verify_open};

#[derive(Deserialize, Serialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub(super) struct Options {
    pub(super) project: PathBuf,
    sync: bool,
    max_turns: usize,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    wait_for_start: bool,
}

pub(super) fn capabilities() -> Value {
    json!({
        "route":"experimental","verification":"per_review","execution":"remote_control",
        "interaction":"no_desktop_actions","view":"native_desktop_if_authenticated",
        "control":"request_interrupt_or_cancel","continuation":"next_turn_after_idle",
        "approval":"per_session_sync","history":"native","cost":"observed_turns_no_hard_spend_cap",
        "desktop_activation":false,"steer":false,"resumable_pause":false,"live_takeover":false
    })
}
fn prompt(req: &Request) -> String {
    format!("{} {}", req.goal, req.material)
}
fn line(s: &str) -> bool {
    s.trim() == s && terminal::valid_prompt(s)
}
impl Options {
    pub(super) fn valid(&self, req: &Request) -> bool {
        self.sync
            && req.provider == "claude"
            && req.history == History::Native
            && req.reader_revision.is_none()
            && self.project.is_absolute()
            && (1..=8).contains(&self.max_turns)
            && (30..=900).contains(&req.timeout)
            && line(&prompt(req))
    }
    pub(super) fn preview(&self, plan: &mut Value) {
        plan["first_input"] = json!(if self.wait_for_start {
            "await_explicit_start"
        } else {
            "automatic_after_connection"
        });
        plan["turns"] = json!(self.max_turns);
        plan["audience"] =
            json!("The local OS user and authorized devices on the selected Claude account.");
        plan["effects"] = json!(
            "Starts one interactive Claude CLI with Remote Control. Anthropic receives project metadata, prompts and replies. Connected devices can send input. The turn threshold includes native follow-ups and cannot cap provider usage or billing."
        );
        plan["host_context"] = json!(
            "Use a separate authenticated profile and a trusted empty Git project. No model tools. Complete account, workspace and device verification separately. The CLI remains the executor."
        );
        plan["retention"] = json!(
            "Private local job receipt and native history. Provider retention is independent of closing this session."
        );
    }
    pub(super) fn view(&self, j: &Job, op: &str, v: &mut Value) {
        v["execution_owner"] = json!("claude_cli");
        let Some(l) = &j.live else { return };
        let active = j.state == State::Running && now() < l.deadline && j.expires_at > now();
        v["remote_control"] = json!({
            "phase":l.phase,"turn":l.turn,"queued":l.queued,"max_turns":self.max_turns,
            "deadline":l.deadline,"stop_requested_for":l.stop,"interrupted":l.interrupted,
            "correction_pending":l.pending.is_some(),"last_origin":l.origin,"viewer_verified":false,"wait_for_start":self.wait_for_start,"start_requested":l.start_requested,
            "effects":"text_only","last_answer_digest":l.answer_digest,
            "observed_at":j.observed_at
        });
        if active {
            v["next_action"] = json!(match l.phase {
                Phase::Ready =>
                    "Use job open --verify to check the matching session. Select it in Desktop, then use job start with this job ID.",
                Phase::Interrupted =>
                    "Interruption observed. Check partial effects before sending one new instruction.",
                Phase::Answered =>
                    "Check the answer. Send one follow-up or cancel the remaining session.",
                Phase::Generating if l.queued == 0 =>
                    "Use job stop for this turn to request interruption. Desktop input can queue behind this answer.",
                _ => "Wait for fresh status. Do not resend pending input.",
            });
            if op == "job.open"
                && let Some(key) = &l.remote_digest
                && let Some(id) = &j.session
            {
                v["native"]["title"] = json!(title(id));
                v["native"]["remote_digest"] = json!(key);
                v["native"]["verified"] = json!(false);
                v["next_action"] = json!(
                    "In Claude Desktop Code, locate the matching session on this account. Check its address digest. Device verification may be required. Viewing does not transfer execution."
                );
            }
        }
    }
}
fn title(id: &str) -> String {
    format!("TH-RC-{}", &digest(id.as_bytes())[..12])
}

#[derive(Clone, Copy, PartialEq, Eq, Deserialize, Serialize, Debug)]
#[serde(rename_all = "snake_case")]
enum Phase {
    Connecting,
    Ready,
    Sending,
    Generating,
    Stopping,
    Interrupted,
    Answered,
    Settling,
    Closed,
}

#[derive(PartialEq, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Correction {
    id: String,
    turn: usize,
    hash: String,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Instruction {
    text: String,
}

#[derive(PartialEq, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Live {
    pid: u32,
    start_requested: bool,
    deadline: i64,
    remote_digest: Option<String>,
    phase: Phase,
    turn: usize,
    queued: usize,
    origin: Option<String>,
    stop: Option<usize>,
    interrupted: Vec<usize>,
    corrections: Vec<Correction>,
    pending: Option<String>,
    answer_digest: Option<String>,
}
fn not_ready() -> Error {
    Error::new(
        4,
        "JOB_CONTROL_UNAVAILABLE",
        "Check the current turn and pending inputs. Stop targets a running turn. A correction requires verified idle after the current turn.",
    )
}
impl Live {
    fn new(pid: u32, deadline: i64) -> Self {
        Self {
            pid,
            start_requested: false,
            deadline,
            remote_digest: None,
            phase: Phase::Connecting,
            turn: 0,
            queued: 0,
            origin: None,
            stop: None,
            interrupted: vec![],
            corrections: vec![],
            pending: None,
            answer_digest: None,
        }
    }
    pub(super) fn valid(&self, o: &Options) -> bool {
        self.pid > 1
            && (!self.start_requested || o.wait_for_start)
            && (self.phase != Phase::Ready
                || o.wait_for_start
                    && !self.start_requested
                    && self.turn == 0
                    && self.remote_digest.is_some())
            && self.deadline > 0
            && self.turn <= o.max_turns
            && self.corrections.len() < o.max_turns
            && self
                .remote_digest
                .as_ref()
                .is_none_or(|s| s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit()))
            && self
                .corrections
                .iter()
                .all(|c| valid(&c.id) && c.turn >= 1 && c.turn <= self.turn && c.turn < o.max_turns)
            && self.pending.as_ref().is_none_or(|text| {
                line(text)
                    && self
                        .corrections
                        .last()
                        .is_some_and(|c| c.hash == digest(text.as_bytes()) && c.turn == self.turn)
            })
    }
    fn start(&mut self) -> Result<bool> {
        if self.start_requested {
            return Ok(false);
        }
        if self.turn != 0
            || self.phase != Phase::Ready
            || self.remote_digest.is_none()
            || self.queued != 0
        {
            return Err(not_ready());
        }
        self.start_requested = true;
        self.phase = Phase::Sending;
        Ok(true)
    }
    fn request(
        &mut self,
        target: usize,
        limit: usize,
        correction: Option<(String, String)>,
    ) -> Result<bool> {
        let Some((id, text)) = correction else {
            if self.stop == Some(target) {
                return Ok(false);
            }
            if self.phase != Phase::Generating
                || self.turn != target
                || self.queued != 0
                || self.pending.is_some()
            {
                return Err(not_ready());
            }
            self.stop = Some(target);
            self.phase = Phase::Stopping;
            return Ok(true);
        };
        if !valid(&id) || !line(&text) {
            return Err(invalid());
        }
        let proposal = Correction {
            id,
            turn: target,
            hash: digest(text.as_bytes()),
        };
        if let Some(old) = self.corrections.iter().find(|x| x.id == proposal.id) {
            return if *old == proposal {
                Ok(false)
            } else {
                Err(conflict())
            };
        }
        if !matches!(self.phase, Phase::Interrupted | Phase::Answered)
            || self.queued != 0
            || self.pending.is_some()
            || self.turn != target
            || target >= limit
            || self.corrections.iter().any(|c| c.turn == target)
        {
            return Err(not_ready());
        }
        self.corrections.push(proposal);
        self.pending = Some(text);
        self.phase = Phase::Sending;
        Ok(true)
    }
}
pub(super) fn control(op: &str, m: &ArgMatches, w: &Workspace, id: &str) -> Result<Value> {
    let correction = if op == "job.correct" {
        let v = crate::cli::pilot::read_object().map_err(|_| invalid())?;
        let instr: Instruction = serde_json::from_value(v).map_err(|_| invalid())?;
        Some((
            m.get_one::<String>("request-id")
                .ok_or_else(invalid)?
                .clone(),
            instr.text,
        ))
    } else {
        None
    };
    let _guard = w.read_locked()?;
    let lock = store::lock()?;
    let mut j = store::get(id, Some(&lock))?
        .filter(|j| j.in_workspace(w))
        .ok_or_else(missing)?;
    let config = j.input.remote_control.as_ref().ok_or_else(not_ready)?;
    let live = j.live.as_mut().ok_or_else(not_ready)?;
    let changed = if op == "job.start" {
        if !config.wait_for_start {
            return Err(not_ready());
        }
        live.start()?
    } else {
        let target = usize::try_from(*m.get_one::<u64>("turn").ok_or_else(invalid)?)
            .map_err(|_| invalid())?;
        live.request(target, config.max_turns, correction)?
    };
    if changed {
        if j.state != State::Running || now() >= live.deadline || now() >= j.expires_at {
            return Err(not_ready());
        }
        j.change(State::Running, None)?;
    }
    Ok(j.view(op))
}
impl Job {
    fn claude(&self) -> Result<(&Options, &authority::Authority)> {
        match (&self.input.remote_control, &self.authority) {
            (Some(o), Some(Authority::Claude(a))) => Ok((o, a)),
            _ => Err(conflict()),
        }
    }
}
