//! Only the service URL and verified official commits reach Git's network transport.
use super::{
    Error, Result, Team, conflict,
    git::{self, PUBLISHED, VERIFIED, ZERO, oid},
    invalid,
};
use reqwest::{blocking::Client, redirect::Policy};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use std::{fmt::Write as _, io::Read};

#[derive(Serialize, Deserialize, Clone)]
pub(super) struct Target {
    #[serde(alias = "sha")]
    pub head: String,
    pub tree: String,
    #[serde(default)]
    pub proof: Option<String>,
}
impl Target {
    fn validate(&self) -> Result<()> {
        oid(&self.head)?;
        oid(&self.tree)?;
        Ok(())
    }
}

fn failed() -> Error {
    Error::new(
        1,
        "TEAM_UNAVAILABLE",
        "Could not verify a response from the team service",
    )
}

pub(super) struct Session {
    token: String,
    client: Client,
    display_name: std::cell::OnceCell<String>,
}
impl Team<'_> {
    // One command, one immutable connection. A changed account creates a
    // fresh Team and cannot inherit another account's verification or pool.
    fn session(&self) -> Result<&Session> {
        if let Some(session) = self.session.get() {
            return Ok(session);
        }
        let (token, display_name) = crate::identity::session(&self.connection.record)?;
        let client = Client::builder()
            .redirect(Policy::none())
            .connect_timeout(Duration::from_secs(8))
            .timeout(Duration::from_secs(45))
            .build()
            .map_err(|_| failed())?;
        Ok(self.session.get_or_init(|| Session {
            token,
            client,
            display_name: display_name
                .map_or_else(std::cell::OnceCell::new, std::cell::OnceCell::from),
        }))
    }

    pub(super) fn session_token(&self) -> Result<&str> {
        Ok(&self.session()?.token)
    }

    pub(super) fn team_account_name(&self) -> Result<&str> {
        let session = self.session()?;
        Ok(session.display_name.get_or_init(|| {
            #[cfg(debug_assertions)]
            if let Some(name) =
                crate::identity::fixture_display_name(&self.connection.record, &session.token)
            {
                return name;
            }
            "Unnamed team member".into()
        }))
    }

    fn url(&self, path: &str) -> Result<String> {
        let url = &self.connection.server;
        let parsed = url::Url::parse(url).map_err(|_| failed())?;
        if !(parsed.scheme() == "https"
            || parsed.scheme() == "http"
                && matches!(parsed.host_str(), Some("127.0.0.1" | "[::1]")))
            || parsed.password().is_some()
            || !parsed.username().is_empty()
            || parsed.query().is_some()
            || parsed.fragment().is_some()
        {
            return Err(failed());
        }
        Ok(format!("{}/v1/{path}", url.trim_end_matches('/')))
    }
    pub(super) fn api(&self, path: &str, body: Option<&Value>) -> Result<(u16, Value)> {
        let Session { token, client, .. } = self.session()?;
        let url = self.url(path)?;
        let req = if let Some(v) = body {
            client.post(url).json(v)
        } else {
            client.get(url)
        };
        let read = path != "publishes";
        let dispatch = || {
            req.try_clone()
                .ok_or_else(failed)?
                .header("X-Cell-Session", token)
                .header("X-Cell-Workspace", self.workspace())
                .send()
                .map_err(|_| failed())
        };
        let mut response = dispatch()?;
        if read && matches!(response.status().as_u16(), 429 | 502 | 503 | 504) {
            let delay = response
                .headers()
                .get("retry-after")
                .map_or(Some(1), |s| s.to_str().ok()?.parse::<u64>().ok());
            if let Some(secs) = delay.filter(|v| *v <= 3) {
                std::thread::sleep(Duration::from_secs(secs));
                response = dispatch()?;
            }
        }
        let status = response.status().as_u16();
        let wait = response
            .headers()
            .get("retry-after")
            .and_then(|h| h.to_str().ok())
            .and_then(|v| v.parse::<u64>().ok());
        if matches!(status, 401 | 403) {
            if status == 401 {
                crate::secrets::disable(&self.connection.record, "suspended")?;
            } else if path == "head" {
                crate::secrets::disable(&self.connection.record, "denied")?;
            }
            return Err(Error::new(
                3,
                "TEAM_ACCESS_REQUIRED",
                "Verify your session and current membership with th whoami",
            ));
        }
        if status == 429 {
            return Err(Error::new(
                1,
                "TEAM_RATE_LIMITED",
                "Team capacity unavailable. Check quotas before retrying.",
            )
            .data(json!({"retry_after":wait})));
        }
        let mut bytes = Vec::new();
        response.take(1024 * 1024 + 1).read_to_end(&mut bytes)?;
        if bytes.len() > 1024 * 1024 {
            return Err(failed());
        }
        let value = serde_json::from_slice(&bytes).map_err(|_| failed())?;
        Ok((status, value))
    }
    pub(super) fn remote(&self) -> Result<Target> {
        let (status, v) = self.api("head", None)?;
        if status != 200 {
            return Err(failed());
        }
        let target: Target = serde_json::from_value(v)?;
        target.validate()?;
        Ok(target)
    }
    fn transfer(
        &self,
        target: &Target,
        previous: Option<&str>,
        proof: Option<&str>,
    ) -> Result<bool> {
        target.validate()?;
        let url = self.url("git/workspace")?;
        let token = &self.session()?.token;
        let workspace = self.workspace();
        let proofs = [target.proof.as_deref(), proof]
            .into_iter()
            .flatten()
            .collect::<Vec<_>>()
            .join(",");
        if [token.as_str(), &proofs, workspace]
            .iter()
            .any(|x| x.chars().any(char::is_control))
        {
            return Err(failed());
        }
        let mut command = self.command(&[
            "-c",
            "protocol.version=2",
            "-c",
            "http.postBuffer=16777216",
            "-c",
            "http.followRedirects=false",
            "-c",
            "http.lowSpeedLimit=1",
            "-c",
            "http.lowSpeedTime=15",
            "-c",
            "credential.helper=",
            "-c",
            "fetch.fsckObjects=true",
        ]);
        command
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_ALLOW_PROTOCOL", "https:http")
            .env("LC_ALL", "C")
            .env(
                "GIT_CONFIG_COUNT",
                if proofs.is_empty() { "2" } else { "3" },
            );
        for (n, s) in [
            format!("X-Cell-Session: {token}"),
            format!("X-Cell-Workspace: {workspace}"),
            format!("X-TH-History: {proofs}"),
        ]
        .iter()
        .enumerate()
        {
            command
                .env(
                    format!("GIT_CONFIG_KEY_{n}"),
                    format!("http.{url}.extraHeader"),
                )
                .env(format!("GIT_CONFIG_VALUE_{n}"), s);
        }
        if previous.is_none() {
            command.args(["-c", "fetch.negotiationAlgorithm=noop"]);
        }
        command.args([
            "fetch",
            "--no-tags",
            "--no-write-fetch-head",
            "--no-recurse-submodules",
            "--no-auto-maintenance",
            "--no-write-commit-graph",
        ]);
        if let Some(tip) = previous {
            command.arg(format!("--negotiation-tip={}", oid(tip)?));
        }
        let temp = format!("refs/team/download/{}", target.head);
        command.arg(url).arg(format!("{}:{temp}", target.head));
        let output = match git::run(&mut command) {
            Err(e) if e.code == "GIT_TIMEOUT" => return Ok(false),
            result => result?,
        };
        if !output.status.success() {
            return self.transfer_failure(&output.stderr);
        }
        if self.reference(&temp)?.as_deref() != Some(&target.head) {
            return Err(failed());
        }
        self.verify(target, previous)?;
        self.transaction(&format!("delete {temp} {}\n", target.head))?;
        Ok(true)
    }
    fn transfer_failure(&self, stderr: &[u8]) -> Result<bool> {
        let message = String::from_utf8_lossy(stderr);
        if message.contains("error: 401") || message.contains("error: 403") {
            crate::secrets::disable(
                &self.connection.record,
                if message.contains("error: 401") {
                    "suspended"
                } else {
                    "denied"
                },
            )?;
            return Err(Error::new(
                3,
                "TEAM_ACCESS_REQUIRED",
                "Verify membership and current session",
            ));
        }
        if message.contains("error: 429") {
            return Err(Error::new(
                1,
                "TEAM_RATE_LIMITED",
                "Fetch throttled. Check team limits before retrying.",
            ));
        }
        Ok(false)
    }
    pub(super) fn verify(&self, target: &Target, previous: Option<&str>) -> Result<()> {
        target.validate()?;
        let mut range = target.head.clone();
        if let Some(prev) = previous {
            if !self.ancestor(prev, &target.head)? {
                return Err(conflict(
                    "HISTORY_DIVERGED",
                    "Official history no longer extends the verified version",
                ));
            }
            range = format!("{prev}..{range}");
        }
        if self.git(&["rev-parse", &format!("{}^{{tree}}", target.head)])? != target.tree
            || !self
                .git(&["rev-list", "--max-count=1", "--min-parents=2", &range])?
                .is_empty()
        {
            return Err(conflict(
                "UNEXPECTED_HISTORY",
                "Check the official tree and single-parent history",
            ));
        }
        self.git(&[
            "rev-list",
            "--objects",
            "--missing=error",
            "--quiet",
            &range,
        ])?;
        Ok(())
    }

    fn chain(
        &self,
        target: &Target,
        previous: Option<&str>,
    ) -> Result<(Vec<Target>, Option<String>)> {
        let mut request = json!({"head":target.head});
        if let Some(proof) = &target.proof {
            request["proof"] = json!(proof);
        }
        let mut expected = target.head.clone();
        let mut list = Vec::new();
        let start = Instant::now();
        for _ in 0..256 {
            if start.elapsed() > Duration::from_secs(120) {
                break;
            }
            let (200, data) = self.api("checkpoints", Some(&request))? else {
                return Err(failed());
            };
            for item in data["commits"].as_array().ok_or_else(failed)? {
                let t: Target = serde_json::from_value(item.clone())?;
                t.validate()?;
                if t.head != expected || list.is_empty() && t.tree != target.tree {
                    return Err(failed());
                }
                if Some(t.head.as_str()) == previous {
                    return Ok((list, t.proof));
                }
                list.push(t);
                if item["parent"].is_null() {
                    if previous.is_some() {
                        return Err(conflict(
                            "HISTORY_DIVERGED",
                            "The verified version is missing from official history",
                        ));
                    }
                    return Ok((list, None));
                }
                expected = oid(item["parent"].as_str().ok_or_else(failed)?)?.to_string();
            }
            if data["continuation"].is_null() {
                break;
            }
            request = json!({"continuation":data["continuation"]});
        }
        Err(Error::new(
            1,
            "HISTORY_INCOMPLETE",
            "Checkpoint query exhausted its budget. Keep the current version.",
        ))
    }
    fn segmented(
        &self,
        target: &Target,
        previous: Option<&str>,
        mut verified: Option<String>,
    ) -> Result<()> {
        let (mut list, mut proof) = self.chain(target, previous)?;
        let mut checkpoint = previous.map(str::to_owned);
        let mut step = (list.len() / 2).clamp(1, 32);
        let start = Instant::now();
        while !list.is_empty() && start.elapsed() < Duration::from_secs(600) {
            step = step.min(list.len());
            let end = list.len() - step;
            let chunk = &list[end];
            if !self.transfer(chunk, checkpoint.as_deref(), proof.as_deref())? {
                if step == 1 {
                    return Err(Error::new(1,"FETCH_INTERRUPTED","One commit could not be fetched. Verify capacity, Git support and connectivity.").data(json!({"target":target.head,"verified":checkpoint})));
                }
                step /= 2;
                continue;
            }
            self.transaction(&format!(
                "update {VERIFIED} {} {}\n",
                chunk.head,
                verified.as_deref().unwrap_or(ZERO)
            ))?;
            verified = Some(chunk.head.clone());
            checkpoint.clone_from(&verified);
            proof.clone_from(&chunk.proof);
            list.truncate(end);
            step = (step * 2).min(64);
        }
        if list.is_empty() {
            Ok(())
        } else {
            Err(Error::new(
                1,
                "FETCH_INTERRUPTED",
                "Transfer budget exhausted. Run th sync to continue.",
            ))
        }
    }
    pub(super) fn download(&self, target: &Target) -> Result<()> {
        let mut verified = self.reference(VERIFIED)?;
        let published = self.reference(PUBLISHED)?;
        // Reject newer or unrelated state before changing any local progress.
        let saved = self.saved_target()?;
        if let Some(id) = &published
            && id == &target.head
        {
            return self.verify(target, Some(id));
        }
        if let (Some(from), Some(tip)) = (&published, &verified)
            && !self.ancestor(from, tip)?
        {
            return Err(failed());
        }
        let previous = verified.as_deref().or(published.as_deref());
        if verified.is_some() && saved.is_null() {
            return Err(invalid("Cannot verify the download checkpoint"));
        }
        let proof_file = self.state.join("history-proof.json");
        let old: Value = if proof_file.try_exists()? {
            super::record(&proof_file)?
        } else {
            Value::Null
        };
        let mut known_previous = false;
        let proof = if let Some(tip) = previous
            && old["commit"] == tip
            && old["binding"] == json!(self.binding()?)
        {
            known_previous = true;
            old["proof"].as_str()
        } else {
            None
        };
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs();
        self.save("target.json",&json!({"format":1,"head":target.head,"tree":target.tree,"verified_at":now,"binding":self.binding()?}))?;
        let need_segments = if previous == Some(target.head.as_str()) {
            false
        } else if verified.is_some() || previous.is_some() && !known_previous {
            true
        } else {
            match self.transfer(target, previous, proof) {
                Ok(success) => !success,
                // An older common ancestor can require a fresh chain proof.
                // Never retry a transfer after membership has been revoked.
                Err(e) if e.exit == 3 && previous.is_some() => {
                    self.remote()?;
                    true
                }
                Err(e) => return Err(e),
            }
        };
        if need_segments {
            self.segmented(target, previous, verified.clone())?;
            verified = self.reference(VERIFIED)?;
        }
        self.verify(target, published.as_deref())?;
        self.valid_tree(&self.entries(Some(&target.head))?)?;
        let mut txn = format!(
            "update {PUBLISHED} {} {}\n",
            target.head,
            published.as_deref().unwrap_or(ZERO)
        );
        if let Some(v) = verified {
            writeln!(txn, "delete {VERIFIED} {v}").expect("string");
        }
        self.transaction(&txn)?;
        self.save(
            "history-proof.json",
            &json!({"format":1,"commit":target.head,"proof":target.proof,"binding":self.binding()?}),
        )
    }
    pub(super) fn saved_target(&self) -> Result<Value> {
        let path = self.state.join("target.json");
        if !path.try_exists()? {
            return Ok(Value::Null);
        }
        let saved: Value = super::record(&path)?;
        if saved["binding"] != json!(self.binding()?) {
            return Err(invalid("Target belongs to another workspace"));
        }
        Ok(saved)
    }
}
