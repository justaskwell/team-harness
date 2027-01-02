//! One local, frozen review. The request ID names the receipt in the
//! registered checkout. The approval is a separate unpredictable reference.
mod claude;
mod dispatch;
#[cfg(test)]
mod reader_tests;
mod store;

use crate::{Error, Result, Workspace, agent::managed, cli, page};
use clap::ArgMatches;
pub(crate) use dispatch::Lane;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::path::PathBuf;

fn now() -> i64 {
    chrono::Utc::now().timestamp()
}
fn digest(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}
fn invalid() -> Error {
    Error::input(
        "INVALID_JOB_INPUT",
        "Check the input object with th schema job.submit or th schema job.correct --json.",
    )
}
fn conflict() -> Error {
    Error::new(
        4,
        "JOB_CONFLICT",
        "The original request, workspace or authority changed. Inspect the existing job.",
    )
}
fn missing() -> Error {
    Error::new(
        4,
        "JOB_NOT_FOUND",
        "Check the ID and original registered checkout.",
    )
}
fn valid(id: &str) -> bool {
    th_mailbox::valid_id(id)
}
fn check_text(s: &str, n: usize) -> bool {
    !s.trim().is_empty()
        && s.len() <= n
        && !s
            .chars()
            .any(|c| c.is_control() && !matches!(c, '\r' | '\n' | '\t'))
}

#[derive(Serialize, Deserialize, PartialEq, Debug, Clone, Copy, Default)]
#[serde(rename_all = "snake_case")]
pub(crate) enum History {
    #[default]
    Temporary,
    Native,
}

#[derive(Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Request {
    #[serde(rename = "request_id")]
    pub id: String,
    pub provider: String,
    pub binary: PathBuf,
    pub profile: PathBuf,
    pub goal: String,
    pub material: String,
    pub timeout: u64,
    #[serde(default)]
    pub history: History,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    reader_revision: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    remote_control: Option<claude::Options>,
}

impl Request {
    fn check(&self) -> Result<()> {
        if !valid(&self.id)
            || self.reader_revision.as_deref().is_some_and(|id| !valid(id))
            || !matches!(self.provider.as_str(), "codex" | "claude" | "agy")
            || !self.binary.is_absolute()
            || !self.profile.is_absolute()
            || !check_text(&self.goal, 2048)
            || !check_text(&self.material, 16384)
            || match &self.remote_control {
                Some(o) => !o.valid(self),
                None => !(15..=180).contains(&self.timeout),
            }
        {
            return Err(invalid());
        }
        Ok(())
    }
    fn check_reader(&self, w: &Workspace) -> Result<()> {
        if let Some(rev) = &self.reader_revision {
            crate::agent::validate_reader(w, rev)?;
        }
        Ok(())
    }
    fn hash(&self) -> Result<String> {
        Ok(digest(&serde_json::to_vec(self)?))
    }
}

#[derive(Serialize, Deserialize, PartialEq, Debug, Clone, Copy)]
#[serde(rename_all = "snake_case")]
enum State {
    Reviewed,
    Queued,
    Running,
    Cancelling,
    Cancelled,
    Blocked,
    Uncertain,
    Completed,
}
#[derive(Serialize, Deserialize, PartialEq)]
#[serde(untagged)]
enum Authority {
    Codex(managed::Authority),
    Claude(claude::authority::Authority),
}
impl Authority {
    fn codex(&self) -> Result<&managed::Authority> {
        match self {
            Self::Codex(a) => Ok(a),
            Self::Claude(_) => Err(conflict()),
        }
    }
}
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Job {
    input: Request,
    root: PathBuf,
    local_id: String,
    review_nonce: String,
    review_id: String,
    input_digest: String,
    authority: Option<Authority>,
    #[serde(skip_serializing_if = "Option::is_none")]
    live: Option<claude::Live>,
    expires_at: i64,
    observed_at: i64,
    state: State,
    session: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    codex_directory: Option<[u8; 32]>,
    reason: Option<String>,
    result: Option<String>,
    output_digest: Option<String>,
    usage: Option<Value>,
    // The request names a proposed reader. Only confirmation grants access.
    #[serde(skip_serializing_if = "Option::is_none")]
    reader_grant: Option<String>,
    receipt_digest: String,
}
fn supported(provider: &str) -> bool {
    matches!(provider, "codex" | "claude") && cfg!(target_os = "macos")
}

fn capabilities(provider: &str, history: History) -> Value {
    if !supported(provider) {
        return json!({
            "route":"blocked", "verification":"unavailable", "interaction":"unavailable",
            "execution":"none", "control":"none", "continuation":"none",
            "steer":false, "live_takeover":false
        });
    }
    if provider == "claude" {
        return claude::capabilities();
    }
    json!({
        "route":"experimental", "verification":"per_review", "surface":"local_registered_checkout",
        "interaction":"no_desktop_actions", "view":"status_and_result", "control":"request_cancel",
        "steer":false, "live_takeover":false,
        "continuation":if history == History::Native {"native_id_unverified"} else {"result_only"},
        "cost":"one_turn_no_hard_spend_cap", "execution":"frozen_text",
        "approval":"explicit", "history":history
    })
}

pub(crate) fn routes() -> Value {
    let rows = [
        ("codex", "ChatGPT Desktop", "Codex", "registered_conversation",
            if cfg!(target_os="macos") {
                "Check the signed client, account and input before one turn. A ChatGPT Desktop conversation needs separate registration."
            } else {
                "No qualified Codex job on this platform. Desktop support requires a separate check."
            }),
        ("claude", "Claude Desktop", "Local Code", "personal_approval",
            if cfg!(target_os="macos") {
            "Use a separate trusted project and explicit approval for a single Remote Control session. Check Desktop access separately."
            } else {"Claude jobs unavailable. Local Code registration requires personal approval."}),
        ("agy", "Gemini Desktop", "Project", "may_affect_foreground",
            "Antigravity jobs are blocked. Gemini Desktop project navigation can affect the foreground and needs separate authorization."),
    ].map(|(provider, name, mode, interaction, next)| json!({
        "provider":provider,
        "execution_owner":if supported(provider) && provider=="claude" {"claude_cli"} else if supported(provider) {"th_daemon"} else {"none"},
        "capabilities":capabilities(provider,History::Temporary),
        "desktop":{
            "name":name, "mode":mode, "interaction":interaction,
            "availability":"unchecked", "automatic_fallback":false
        },
        "next_action":next
    }));
    json!({"routes":rows})
}

impl Job {
    fn new(w: &Workspace, input: Request) -> Result<Self> {
        let input_digest = input.hash()?;
        Ok(Self {
            input,
            root: w.root.clone(),
            local_id: w.binding.local_id.clone(),
            review_nonce: uuid::Uuid::new_v4().to_string(),
            review_id: String::new(),
            input_digest,
            authority: None,
            live: None,
            expires_at: now() + 3600,
            observed_at: now(),
            state: State::Reviewed,
            session: None,
            codex_directory: None,
            reason: None,
            result: None,
            output_digest: None,
            usage: None,
            reader_grant: None,
            receipt_digest: String::new(),
        })
    }
    // A confirmation must still name the same frozen review even if someone
    // repairs the input checksum after changing the request on disk.
    fn review_token(&self) -> Result<String> {
        let bytes = serde_json::to_vec(&(
            "th.job.review",
            &self.review_nonce,
            &self.root,
            &self.local_id,
            &self.input_digest,
            &self.authority,
            self.expires_at,
        ))?;
        let mut id = [0; 16];
        id.copy_from_slice(&Sha256::digest(bytes)[..16]);
        Ok(uuid::Builder::from_custom_bytes(id).into_uuid().to_string())
    }

    // Detect damage to mutable evidence. Private files remain within the
    // OS user's trust boundary. A checksum alone cannot establish ownership.
    fn receipt_hash(&self) -> Result<String> {
        let mut bytes = serde_json::to_vec(&(
            &self.review_id,
            self.observed_at,
            self.state,
            &self.session,
            &self.reason,
            &self.output_digest,
            &self.usage,
        ))?;
        if let Some(revision) = &self.reader_grant {
            bytes.extend_from_slice(revision.as_bytes());
        }
        if let Some(live) = &self.live {
            bytes.extend(serde_json::to_vec(live)?);
        }
        if let Some(directory) = self.codex_directory {
            bytes.extend(directory);
        }
        Ok(digest(&bytes))
    }

    fn validate(&self) -> Result<()> {
        self.input.check().map_err(|_| conflict())?;
        if !valid(&self.local_id)
            || !valid(&self.review_nonce)
            || self.input.hash()? != self.input_digest
            || self.review_token()? != self.review_id
            || self.receipt_hash()? != self.receipt_digest
            || self.codex_directory.is_some()
                && (self.input.provider != "codex" || self.session.is_none())
            || (self.reader_grant.is_some()
                && (self.state == State::Reviewed
                    || self.reader_grant != self.input.reader_revision))
            || !self.root.is_absolute()
            || !match (
                self.input.provider.as_str(),
                &self.input.remote_control,
                &self.authority,
            ) {
                ("codex", None, Some(Authority::Codex(_))) => self.live.is_none(),
                ("claude", Some(o), Some(Authority::Claude(_))) => {
                    self.live.is_some() == self.session.is_some()
                        && self.live.as_ref().is_none_or(|l| l.valid(o))
                }
                _ => false,
            }
            || self
                .session
                .as_deref()
                .is_some_and(|id| !valid(id) || self.input.history != History::Native)
            || self.output_digest != self.result.as_ref().map(|text| digest(text.as_bytes()))
            || self.result.is_some() != (self.state == State::Completed)
            || (self.state == State::Completed
                && self.input.history == History::Native
                && self.session.is_none())
            || (self.state != State::Completed && self.usage.is_some())
        {
            return Err(conflict());
        }
        Ok(())
    }

    fn queue_confirmed(&mut self) -> Result<()> {
        // A retry can wake the same queue entry, never expand its audience.
        if self.state == State::Reviewed {
            self.reader_grant.clone_from(&self.input.reader_revision);
            self.change(State::Queued, None)?;
        }
        Ok(())
    }

    fn in_workspace(&self, w: &Workspace) -> bool {
        self.local_id == w.binding.local_id && self.root == w.root
    }
    fn view(&self, op: &str) -> Value {
        let req = &self.input;
        let next = match self.state {
            State::Reviewed if self.expires_at <= now() => {
                "Approval expired. Review a fresh request."
            }
            State::Reviewed => "Check the selected input and authority before confirming.",
            State::Queued => {
                "Check service availability. Confirm the same review to retry admission only."
            }
            State::Running => "Inspect status or cancel. No live transfer.",
            State::Cancelling => "Waiting for the original attempt to stop.",
            State::Cancelled => "No further launch. Check any earlier effects.",
            State::Blocked => "Resolve the prerequisite before reviewing another request.",
            State::Uncertain => "Reconcile the original attempt. Do not submit another turn.",
            State::Completed => {
                "Inspect the result against the original input. Verify changed material separately."
            }
        };
        let mut v = json!({
            "job_id":req.id, "request_id":req.id, "state":self.state, "provider":req.provider,
            "input_digest":self.input_digest, "history":req.history, "acceptance":"pending",
            "execution_owner":"th_daemon", "next_action":next,
            "observed_at":chrono::DateTime::from_timestamp(self.observed_at,0).unwrap_or_default().to_rfc3339(),
            "expires_at":self.expires_at, "capabilities":capabilities(&req.provider,req.history)
        });
        if let Some(code) = &self.reason {
            v["reason"] = json!(code);
        }
        if let Some(usage) = &self.usage {
            v["usage"] = usage.clone();
        }
        if let Some(hash) = &self.output_digest {
            v["output_digest"] = json!(hash);
            if op == "job.result" {
                v["result"] = json!(self.result);
            }
        }
        if op == "job.open" {
            v["native"] = json!({"opened":false,"control_transferred":false});
            if req.provider == "codex"
                && self.state == State::Completed
                && req.history == History::Native
                && let Some(session) = &self.session
            {
                v["session_id"] = json!(session);
                v["native"]["link"] = json!(format!("codex://threads/{session}"));
                v["next_action"] = json!(
                    "Use the original profile and check the session ID in Desktop. Access and control remain unverified."
                );
            }
        }
        if let Some(o) = &req.remote_control {
            o.view(self, op, &mut v);
        }
        v
    }
    fn preview(&self, dry: bool) -> Value {
        let mut v = self.view("job.submit");
        v["dry_run"] = json!(dry);
        v["plan"] = json!({
            "input":self.input, "workspace":self.root,
            "audience":"Same OS user in this registered workspace",
            "provider_check":self.authority, "turns":1,
            "retention":"Private local receipt includes the submitted text and result. Native history also keeps the provider session and its scratch directory.",
            "effects":"Disclose the submitted text to the selected provider. No project commands or team delivery. Quota is an observation, not a reservation.",
            "checked_at":self.authority.as_ref().map(|_|self.expires_at-3600),
            "strict_tool_isolation":self.input.history==History::Temporary
        });
        if self.input.history == History::Native {
            v["plan"]["host_context"] = json!(
                "Native session metadata and the host question tool can be present. A prompt blocks the job. No interactive response is granted."
            );
        }
        if let Some(o) = &self.input.remote_control {
            o.preview(&mut v["plan"]);
        }
        if let Some(reader) = &self.input.reader_revision {
            v["plan"]["additional_reader"] = json!({
                "registration_revision":reader, "control":false,
                "granted_on":"confirmation",
                "scope":"Local Claude Code status and result, including source quoted by the model",
                "expires_at":self.expires_at
            });
        }
        if dry {
            v["state"] = json!("preview");
            v["next_action"] =
                json!("Preview only. A review checks this account without starting a model.");
        } else if matches!(self.state, State::Reviewed | State::Queued) && self.expires_at > now() {
            v["review_id"] = json!(self.review_id);
            v["confirm_command"] = json!([
                "th",
                "--workspace",
                self.root,
                "job",
                "submit",
                "--confirm",
                self.review_id,
                "--json"
            ]);
        }
        v
    }
}

pub(crate) fn run(op: &str, m: &ArgMatches, w: &Workspace) -> Result<Value> {
    if op == "job.list" {
        let items = store::list(w)?.into_iter().map(|j| j.view(op)).collect();
        return page(m, items);
    }
    if op == "job.submit" {
        if let Some(token) = m.get_one::<String>("confirm") {
            return dispatch::submit(w, token);
        }
        let req: Request =
            serde_json::from_value(cli::pilot::read_object().map_err(|_| invalid())?)
                .map_err(|_| invalid())?;
        req.check()?;
        if !(supported(&req.provider) && (req.provider != "claude" || req.remote_control.is_some())
            || req.provider == "codex" && managed::fixture(&req))
        {
            return Err(Error::new(
                4,
                "JOB_ROUTE_UNAVAILABLE",
                "No qualified route for this request. Check th job routes.",
            ));
        }
        let mut j = Job::new(w, req)?;
        if m.get_flag("dry-run") {
            return Ok(j.preview(true));
        }
        if !m.get_flag("review") {
            return Err(invalid());
        }
        if let Some(same) = store::existing(&j, None)? {
            return Ok(same.preview(false));
        }
        j.input.check_reader(w)?;
        j.authority = Some(match &j.input.remote_control {
            Some(o) => Authority::Claude(claude::authority::probe(&j.input, &o.project)?),
            None => Authority::Codex(managed::probe(&j.input)?),
        });
        j.input.check_reader(w)?;
        j.expires_at = now() + 3600;
        j.observed_at = now();
        j.review_id = j.review_token()?;
        let _checkout = w.read_locked()?;
        let lock = store::lock()?;
        if let Some(same) = store::existing(&j, Some(&lock))? {
            return Ok(same.preview(false));
        }
        j.save()?;
        return Ok(j.preview(false));
    }
    let id = m.get_one::<String>("job_id").ok_or_else(invalid)?;
    if matches!(op, "job.stop" | "job.correct" | "job.start") {
        return claude::control(op, m, w, id);
    }
    let lock = (op == "job.cancel").then(store::lock).transpose()?;
    let mut j = store::get(id, lock.as_ref())?
        .filter(|j| j.in_workspace(w))
        .ok_or_else(missing)?;
    if op == "job.cancel" {
        match j.state {
            State::Reviewed | State::Queued => {
                let _claim = store::claim(id)?;
                j.change(State::Cancelled, None)?;
            }
            State::Running => j.change(State::Cancelling, None)?,
            _ => (),
        }
    }
    let mut view = j.view(op);
    if op == "job.open" && m.get_flag("verify") {
        if j.input.remote_control.is_some() {
            return claude::verify_open(&j, view);
        }
        if j.state != State::Completed || j.input.history != History::Native {
            return Err(Error::new(
                4,
                "JOB_NO_NATIVE_RESULT",
                "Verification needs a completed native job. Check the private result.",
            ));
        }
        let session = j.session.as_deref().ok_or_else(conflict)?;
        let proof = managed::handoff::verify(
            &j.input,
            j.authority.as_ref().ok_or_else(conflict)?.codex()?,
            session,
            j.codex_directory.as_ref(),
            j.result.as_deref().ok_or_else(conflict)?,
        )?;
        let _guard = w.read_locked()?;
        if store::get(id, None)?
            .is_none_or(|live| live.receipt_digest != j.receipt_digest || !live.in_workspace(w))
        {
            return Err(conflict());
        }
        view["native"] = proof;
        view["native"]["checked_at"] = json!(now());
        view["native"]["link"] = json!(format!("codex://threads/{session}"));
        view["next_action"] = json!(
            "The saved turn matched. Open the exact session in the original profile and check current activity before continuing. No control transferred."
        );
    }
    Ok(view)
}

/// The project MCP sees only one disclosed receipt. It cannot enumerate jobs,
/// discover other readers, inspect the saved authority or operate a provider.
pub(crate) fn peer_read(op: &str, id: &str, w: &Workspace, revision: &str) -> Result<Value> {
    if !matches!(op, "job.status" | "job.result") || !valid(id) || !valid(revision) {
        return Err(missing());
    }
    let j = store::get(id, None)
        .map_err(|_| missing())?
        .filter(|j| {
            j.in_workspace(w) && j.expires_at > now() && j.reader_grant.as_deref() == Some(revision)
        })
        .ok_or_else(missing)?;
    Ok(j.view(op))
}
