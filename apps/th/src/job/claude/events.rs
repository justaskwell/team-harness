//! Evidence from one interactive, restricted Claude Code session. The caller
//! pins the file and its prefix. A connection record cannot attest that a
//! viewer is still present, authenticated or authorized to control the CLI.
#[cfg(test)]
mod tests;
mod turns;

use crate::{Error, Result, cli::pilot::strict_json, job::digest};
use serde_json::Value;
use std::{collections::HashSet, path::Path};
use th_mailbox::valid_id;
use turns::Turns;

pub(super) struct Snapshot {
    pub remote_digest: String,
    pub turns: Vec<Turn>,
    pub queued: usize,
}

pub(super) struct Turn {
    pub prompt: String,
    pub origin: String,
    pub answer: Option<String>,
    pub interrupted: bool,
    pub usage: Option<Value>,
}

// Never include a provider URL, transcript fragment or JSON parser diagnostic.
fn invalid() -> Error {
    Error::new(
        4,
        "JOB_CLAUDE_TRANSCRIPT_UNVERIFIED",
        "Reconcile the original Claude session before taking further action.",
    )
}

fn check(ok: bool) -> Result<()> {
    ok.then_some(()).ok_or_else(invalid)
}

fn field(value: &Value) -> Result<&str> {
    value
        .as_str()
        .filter(|s| !s.trim().is_empty())
        .ok_or_else(invalid)
}

fn account_key(account: &str, organization: &str) -> String {
    crate::agent::claude_metadata::account_key(&Path::new(account).join(organization))
}

pub(super) fn inspect(
    bytes: &[u8],
    session: &str,
    project: &Path,
    account_key: &str,
) -> Result<Option<Snapshot>> {
    check(valid_id(session) && project.is_absolute() && project.parent().is_some())?;
    let cwd = project.to_str().ok_or_else(invalid)?;
    let mut log = Log::default();
    if !bytes.is_empty() {
        for line in bytes
            .strip_suffix(b"\n")
            .ok_or_else(invalid)?
            .split(|c| *c == b'\n')
        {
            let row = strict_json(line).ok_or_else(invalid)?;
            log.accept(&row, session, cwd, account_key)?;
        }
    }
    if !log.connected {
        return Ok(None);
    }
    Ok(Some(Snapshot {
        remote_digest: digest(log.remote.as_bytes()),
        queued: log.turns.pending(),
        turns: log.turns.records,
    }))
}

#[derive(Default)]
struct Log {
    normal: bool,
    restricted: bool,
    owner: Option<(String, String)>,
    remote: String,
    sequence: u64,
    connected: bool,
    route: Option<String>,
    leaf: Option<String>,
    nodes: HashSet<String>,
    turns: Turns,
}

impl Log {
    fn accept(&mut self, row: &Value, session: &str, cwd: &str, account: &str) -> Result<()> {
        let kind = field(&row["type"])?;
        check(
            row.get("sessionId")
                .map_or(kind == "file-history-snapshot", |id| id == session)
                && row.get("session_id").is_none_or(|id| id == session)
                && row.get("cwd").is_none_or(|dir| dir == cwd)
                && row.get("permissionMode").is_none_or(|m| m == "dontAsk")
                && (kind == "bridge-session" || row.get("bridgeSessionId").is_none())
                && (kind == "system" && row["subtype"] == "bridge_status"
                    || row.get("url").is_none())
                && row["parentSessionId"].is_null()
                && row["logicalParentUuid"].is_null()
                && [
                    "isSidechain",
                    "isMeta",
                    "isApiErrorMessage",
                    "interruptedByCancel",
                    "turnCompanion",
                    "queueSkipAttachments",
                    "preventedContinuation",
                ]
                .iter()
                .all(|&k| row.get(k).is_none_or(|v| v == false))
                && (kind == "user" || row.get("queueSkipSlashCommands").is_none())
                && (kind == "assistant" || row.get("isAbortedMidStream").is_none())
                && (matches!(kind, "user" | "assistant" | "api-request-blob")
                    || row.get("message").is_none()),
        )?;
        if matches!(kind, "user" | "assistant" | "attachment" | "system") {
            self.advance(row, cwd)?;
        } else {
            check(row.get("uuid").is_none() && row.get("parentUuid").is_none())?;
        }
        if kind == "session-owner" {
            let user = field(&row["accountUuid"])?;
            let org = field(&row["organizationUuid"])?;
            check(
                row["via"] == "login"
                    && valid_id(user)
                    && valid_id(org)
                    && account_key(user, org) == account,
            )?;
            self.owner
                .get_or_insert_with(|| (user.to_owned(), org.to_owned()));
        }
        self.check_owner(row)?;
        match kind {
            "mode" if row["mode"] == "normal" => self.normal = true,
            "permission-mode" if row["permissionMode"] == "dontAsk" => self.restricted = true,
            "custom-title" | "agent-name" | "session-owner" | "atis-latch" => (),
            "bridge-session" => self.bridge(row)?,
            "system" if row["subtype"] == "bridge_status" => self.connect(row)?,
            _ if !self.connected => return Err(invalid()),
            "api-request-route" => {
                let credential = digest(field(&row["credential"])?.as_bytes());
                check(
                    row["provider"] == "anthropic"
                        && self.route.as_ref().is_none_or(|prior| prior == &credential),
                )?;
                self.route = Some(credential);
            }
            "last-prompt" => check(row["leafUuid"].as_str() == self.leaf.as_deref())?,
            "cost-state" => check(
                ["totalToolDuration", "totalLinesAdded", "totalLinesRemoved"]
                    .iter()
                    .all(|&k| row[k] == 0),
            )?,
            "attachment" => self.attachment(row, session, cwd)?,
            "system" => self.turns.system(row)?,
            "user" | "assistant" | "queue-operation" | "file-history-snapshot" => {
                self.turns.accept(row, kind)?;
            }
            "api-request" | "api-request-shape" | "api-request-blob" if self.route.is_some() => {
                self.turns.accept(row, kind)?;
            }
            _ => return Err(invalid()),
        }
        Ok(())
    }

    fn check_owner(&self, row: &Value) -> Result<()> {
        for (account, organization) in [
            ("accountUuid", "organizationUuid"),
            ("ownerAccountUuid", "ownerOrganizationUuid"),
        ] {
            if row.get(account).is_some() || row.get(organization).is_some() {
                let (user, org) = self.owner.as_ref().ok_or_else(invalid)?;
                check(
                    row.get(account).is_none_or(|v| v == user.as_str())
                        && row.get(organization).is_none_or(|v| v == org.as_str()),
                )?;
            }
        }
        Ok(())
    }

    fn advance(&mut self, row: &Value, cwd: &str) -> Result<()> {
        let id = field(&row["uuid"])?;
        let parent = row.get("parentUuid").ok_or_else(invalid)?;
        check(
            valid_id(id)
                && self.nodes.insert(id.to_owned())
                && self
                    .leaf
                    .as_ref()
                    .map_or(parent.is_null(), |s| parent == s.as_str())
                && row["cwd"] == cwd
                && row["isSidechain"] == false
                && row["entrypoint"] == "cli"
                && row["userType"] == "external"
                && row["version"] == "2.1.358",
        )?;
        self.leaf = Some(id.to_owned());
        Ok(())
    }

    fn bridge(&mut self, row: &Value) -> Result<()> {
        let suffix = field(&row["bridgeSessionId"])?
            .strip_prefix("cse_")
            .ok_or_else(invalid)?;
        let sequence = row["lastSequenceNum"].as_u64().ok_or_else(invalid)?;
        let remote = format!("session_{suffix}");
        check(
            self.owner.is_some()
                && row.as_object().is_some_and(|r| r.len() == 6)
                && row.get("ownerAccountUuid").is_some()
                && row.get("ownerOrganizationUuid").is_some()
                && suffix.len() == 24
                && suffix.bytes().all(|b| b.is_ascii_alphanumeric())
                && (self.remote.is_empty() && sequence == 0
                    || self.remote == remote && self.sequence <= sequence),
        )?;
        self.remote = remote;
        self.sequence = sequence;
        Ok(())
    }

    fn connect(&mut self, row: &Value) -> Result<()> {
        let url = format!("https://claude.ai/code/{}", self.remote);
        check(
            self.normal
                && self.restricted
                && !self.connected
                && !self.remote.is_empty()
                && row["url"] == url
                && row["level"].is_null()
                && row.as_object().is_some_and(|r| {
                    r.keys().all(|key| {
                        matches!(
                            key.as_str(),
                            "type"
                                | "subtype"
                                | "content"
                                | "url"
                                | "sessionId"
                                | "session_id"
                                | "uuid"
                                | "parentUuid"
                                | "entrypoint"
                                | "userType"
                                | "version"
                                | "cwd"
                                | "gitBranch"
                                | "timestamp"
                                | "isMeta"
                                | "isSidechain"
                        )
                    })
                })
                && row["content"]
                    == format!(
                        "/remote-control is active · Continue here, on your phone, or at {url}"
                    ),
        )?;
        self.connected = true;
        Ok(())
    }

    fn attachment(&self, row: &Value, session: &str, cwd: &str) -> Result<()> {
        let data = &row["attachment"];
        self.check_owner(data)?;
        let turn = self.turns.records.last().ok_or_else(invalid)?;
        check(
            data.get("cwd").is_none_or(|v| v == cwd)
                && data.get("sessionId").is_none_or(|v| v == session)
                && data.get("session_id").is_none_or(|v| v == session)
                && (data["type"] == "remote_session_change" || data.get("url").is_none()),
        )?;
        match field(&data["type"])? {
            "environment" => {
                let env = &data["snapshot"];
                check(
                    env["workingDirectory"] == cwd
                        && env["hasNoTools"] == true
                        && env["additionalWorkingDirectories"]
                            .as_array()
                            .is_some_and(Vec::is_empty),
                )
            }
            "credential_org" => check(data.get("organizationUuid").is_some()),
            "remote_session_change" => {
                check(data["url"] == format!("https://claude.ai/code/{}", self.remote))
            }
            "prompt_snapshot" => check(
                data.get("tools")
                    .is_none_or(|v| v.as_array().is_some_and(Vec::is_empty)),
            ),
            "hook_additional_context" => check(
                turn.origin == "queued"
                    && data["hookEvent"] == "UserPromptSubmit"
                    && data["isOwnText"] == true
                    && data["answersRow"] == row["parentUuid"],
            ),
            "date" | "model" | "session_context" => Ok(()),
            _ => Err(invalid()),
        }
    }
}
