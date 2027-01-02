//! One private App Server per operation. Never log raw host responses or answer
//! permission prompts. Both directions are bounded even if the peer stops reading.
use super::{blocked, protocol};
use crate::{Error, Result};
use serde_json::{Value, json};
use std::{
    io::{BufRead, BufReader, Read, Write},
    os::unix::process::CommandExt,
    process::{Child, ChildStdout, Command, Stdio},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc::{Receiver, SyncSender, sync_channel},
    },
    thread,
    time::{Duration, Instant},
};
use wait_timeout::ChildExt;

const MAX_FRAME: u64 = 16 * 1024 * 1024;

// Only a managed job supplies a stop check during fresh thread creation.
type StartupCheck<'a> = Option<&'a dyn Fn() -> Result<()>>;

fn state_access(stage: &str) -> Error {
    Error::new(
        3,
        "AGENT_HOST_PERMISSION_REQUIRED",
        "Codex needs writable host state to verify the conversation. If sandboxed, request normal Codex approval for this exact th command. Otherwise check the Codex profile's permissions.",
    )
    .data(json!({"stage":stage,"verified":false}))
}

// Even a read-only thread lookup launches App Server, which opens its
// installation ID for writing. Test effective access, including Seatbelt,
// without opening, creating, copying or changing any Codex state.
pub(super) fn check_host_access() -> Result<()> {
    use rustix::{
        fs::{Access, access},
        io::Errno,
    };
    use std::{env::var_os, path::PathBuf};
    let home = var_os("CODEX_HOME")
        .filter(|p| !p.is_empty())
        .map(PathBuf::from)
        .or_else(|| var_os("HOME").map(|p| PathBuf::from(p).join(".codex")));
    if let Some(home) = home {
        for path in [&home, &home.join("installation_id")] {
            if matches!(
                access(path, Access::WRITE_OK),
                Err(Errno::ACCESS | Errno::PERM | Errno::ROFS)
            ) {
                return Err(state_access("host_preflight"));
            }
        }
    }
    Ok(())
}

fn startup_error(bytes: &[u8]) -> Option<Error> {
    // Ignore advisory PATH warnings and never expose host stderr. A database
    // open error by itself cannot tell us whether permissions caused it.
    for line in bytes.split(|&b| b == b'\n') {
        let sqlite = line.starts_with(b"Error: failed to initialize sqlite state runtime ");
        if matches!(
            line,
            b"Error: Operation not permitted (os error 1)"
                | b"Error: Permission denied (os error 13)"
                | b"Error: Read-only file system (os error 30)"
        ) || sqlite
            && [
                b"readonly database".as_slice(),
                b"Permission denied",
                b"Operation not permitted",
            ]
            .iter()
            .any(|s| line.windows(s.len()).any(|part| part == *s))
        {
            return Some(state_access("host_initialize"));
        }
        if sqlite {
            return Some(blocked(
                "AGENT_HOST_STATE_UNAVAILABLE",
                "Codex could not open its state database. Check the original profile and its storage before continuing.",
            ).data(json!({"stage":"host_initialize","verified":false})));
        }
    }
    None
}

fn disconnected() -> Error {
    blocked(
        "AGENT_HOST_DISCONNECTED",
        "Inspect the original delivery before retrying",
    )
}

fn timeout() -> Error {
    blocked(
        "AGENT_HOST_TIMEOUT",
        "Codex did not respond within the delivery budget",
    )
}

fn receive(stdout: ChildStdout, sender: &SyncSender<Value>) {
    let mut reader = BufReader::new(stdout);
    loop {
        let mut line = Vec::new();
        if reader
            .by_ref()
            .take(MAX_FRAME)
            .read_until(b'\n', &mut line)
            .is_err()
            || line.last() != Some(&b'\n')
        {
            break;
        }
        let Ok(value) = serde_json::from_slice(&line) else {
            break;
        };
        if sender.send(value).is_err() {
            break;
        }
    }
}

pub(super) struct Server {
    process: Child,
    stop: Arc<AtomicBool>,
    input: Option<SyncSender<Value>>,
    output: Option<Receiver<Value>>,
    sequence: u64,
    pub(super) deadline: Instant,
    work: Duration,
    cleanup: Duration,
    own_group: bool,
    watching: Option<(String, String)>,
    last_progress: Instant,
    pub(super) pending: Option<(String, String)>,
    pub(super) reaped: bool,
    pub(super) account: Option<String>,
    pub(super) runtime: String,
    pub(super) capture: Option<Vec<Value>>,
    routing_ready: bool,
}

fn verified_runtime(hello: &Value) -> Result<String> {
    // Queue ownership and interruption semantics are experimental. Qualify
    // each host build before allowing it to write or resume a conversation.
    let version = hello["userAgent"]
        .as_str()
        .and_then(|s| s.split_whitespace().next());
    if hello["platformFamily"] != "unix"
        || hello["platformOs"] != "macos"
        || !matches!(
            version,
            Some("th/0.179.0-alpha.5.1" | "th/0.180.0-alpha.5" | "th/0.180.0-alpha.5.1")
        )
    {
        return Err(protocol());
    }
    Ok(version.ok_or_else(protocol)?.to_owned())
}
impl Server {
    pub(super) fn open(
        command: &mut Command,
        work: Duration,
        cleanup: Duration,
        stop: Arc<AtomicBool>,
        own_group: bool,
    ) -> Result<Self> {
        let deadline = Instant::now() + work;
        // Delivery workers already own a process group. Their supervisors
        // must be able to clean up Codex too after an uncatchable exit.
        if own_group {
            command.process_group(0);
        }
        // Keep the destination's explicitly configured Codex profile. The
        // caller's account settings and tool markers stay in the parent.
        for (key, _) in std::env::vars_os() {
            if key == "CLAUDECODE"
                || [
                    "CLAUDE_",
                    "CLAUDECODE_",
                    "ANTHROPIC_",
                    "ANTIGRAVITY_",
                    "AGY_",
                ]
                .iter()
                .any(|prefix| key.as_encoded_bytes().starts_with(prefix.as_bytes()))
            {
                command.env_remove(key);
            }
        }
        let mut process = command
            .args(["app-server", "--stdio"])
            .env_remove("CODEX_THREAD_ID")
            .env_remove("CODEX_SESSION_ID")
            .env_remove("CODEX_INTERNAL_ORIGINATOR_OVERRIDE")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|_| {
                blocked(
                    "AGENT_HOST_UNAVAILABLE",
                    "Could not start the selected codex executable. Check its launcher and permissions.",
                )
            })?;
        let diagnostic = crate::runtime::drain(process.stderr.take().expect("piped stderr"), 8192);
        let mut stdin = process.stdin.take().expect("piped stdin");
        let stdout = process.stdout.take().expect("piped stdout");
        let (input, writer) = sync_channel(4);
        let (reader, output) = sync_channel(4);
        thread::spawn(move || {
            for message in writer {
                if serde_json::to_writer(&mut stdin, &message).is_err()
                    || stdin.write_all(b"\n").is_err()
                    || stdin.flush().is_err()
                {
                    break;
                }
            }
        });
        thread::spawn(move || receive(stdout, &reader));
        let mut server = Self {
            process,
            stop,
            input: Some(input),
            output: Some(output),
            sequence: 0,
            deadline,
            work,
            cleanup,
            own_group,
            watching: None,
            last_progress: Instant::now(),
            pending: None,
            reaped: false,
            account: None,
            runtime: String::new(),
            capture: None,
            routing_ready: false,
        };
        let hello = server.call("initialize", json!({
            "clientInfo":{"name":"th","title":"Team Harness","version":env!("CARGO_PKG_VERSION")},
            "capabilities":{"experimentalApi":true}
        })).map_err(|err| {
            // Only classify a failure before the first RPC response. Once
            // initialized, a lost queue receipt must remain uncertain.
            if err.code == "AGENT_HOST_DISCONNECTED" {
                server.close();
                let wait = (deadline + cleanup)
                    .saturating_duration_since(Instant::now())
                    .min(Duration::from_millis(100));
                if let Ok(Ok(bytes)) = diagnostic.recv_timeout(wait)
                    && let Some(cause) = startup_error(&bytes)
                {
                    return cause;
                }
            }
            err
        })?;
        server.runtime = verified_runtime(&hello)?;
        server.send(json!({"method":"initialized"}))?;
        Ok(server)
    }

    // A verified, active turn can continue across observation windows.
    // Stop extending a frozen snapshot if the matching turn emits no
    // item or token progress for thirty minutes. Individual RPCs retain
    // their own shorter deadline, including while the turn is healthy.
    pub(super) fn extend(&mut self, thread: &str, turn: &str, now: Instant) -> Result<()> {
        if self.watching.is_none() {
            self.watching = Some((thread.into(), turn.into()));
            self.last_progress = now;
        }
        let stall = self.last_progress + super::STALL;
        if now >= stall {
            return Err(timeout());
        }
        self.deadline = now + self.work;
        Ok(())
    }

    fn active(&self) -> Result<()> {
        if self.stop.load(Ordering::Acquire) {
            return Err(blocked(
                "AGENT_HOST_PAUSED",
                "Delivery paused while the daemon is stopping",
            ));
        }
        Ok(())
    }

    fn send(&self, message: Value) -> Result<()> {
        self.active()?;
        self.input
            .as_ref()
            .ok_or_else(disconnected)?
            .try_send(message)
            .map_err(|_| disconnected())
    }

    fn read(&self, until: Instant, check: StartupCheck<'_>) -> Result<Option<Value>> {
        loop {
            self.active()?;
            if let Some(check) = check {
                check()?;
            }
            let Some(remaining) = until.checked_duration_since(Instant::now()) else {
                return Ok(None);
            };
            match self
                .output
                .as_ref()
                .ok_or_else(disconnected)?
                .recv_timeout(remaining.min(Duration::from_millis(100)))
            {
                Ok(v) => return Ok(Some(v)),
                Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => return Err(disconnected()),
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
            }
        }
    }

    pub(super) fn poll_review(&mut self, interval: Duration) -> Result<()> {
        if let Some(event) = self.read(self.deadline.min(Instant::now() + interval), None)?
            && !self.event(&event)?
        {
            return Err(protocol());
        }
        self.check_routing(None)
    }
    fn event(&mut self, message: &Value) -> Result<bool> {
        let Some(method) = message["method"].as_str() else {
            return Ok(false);
        };
        if let Some(q) = self.capture.as_mut()
            && matches!(
                method,
                "item/started" | "item/completed" | "turn/completed" | "thread/tokenUsage/updated"
            )
        {
            if q.len() >= 32 || message.to_string().len() > 256 * 1024 {
                return Err(protocol());
            }
            q.push(message.clone());
        }
        if self.account.is_some() && method == "account/updated" {
            // Initial route discovery can finish after account/read. It is
            // the only same-owner notification defined by this protocol.
            let params = &message["params"];
            if self.routing_ready
                || message.get("id").is_some()
                || params["authMode"] != "chatgpt"
                || params["reason"] != "workspaceRoutingReady"
            {
                return Err(super::mismatch());
            }
            self.routing_ready = true;
        }
        if let Some((thread, turn)) = &self.watching
            && (method.starts_with("item/") || method == "thread/tokenUsage/updated")
            && message["params"]["threadId"] == *thread
            && message["params"]["turnId"] == *turn
        {
            self.last_progress = Instant::now();
        }
        // Server requests can arrive before the response to resume.
        if message.get("id").is_some() && self.pending.is_none() {
            if !matches!(
                method,
                "item/commandExecution/requestApproval"
                    | "item/fileChange/requestApproval"
                    | "item/permissions/requestApproval"
                    | "item/tool/requestUserInput"
                    | "mcpServer/elicitation/request"
            ) {
                return Err(protocol());
            }
            let args = &message["params"];
            self.pending = Some((
                args["threadId"].as_str().unwrap_or_default().into(),
                args["turnId"].as_str().unwrap_or_default().into(),
            ));
        }
        Ok(true)
    }

    /// Use notifications as wake-ups only. Match actual turn items before
    /// recording progress, including when a host withholds an event.
    pub(super) fn wait_for_turn(&mut self, thread: &str) -> Result<()> {
        let until = self
            .deadline
            .min(Instant::now() + Duration::from_millis(600));
        while let Some(message) = self.read(until, None)? {
            if !self.event(&message)? {
                return Err(protocol());
            }
            if self.pending.is_some()
                || message["params"]["threadId"] == thread
                    && matches!(
                        message["method"].as_str(),
                        Some("turn/started" | "turn/completed" | "thread/status/changed")
                    )
            {
                break;
            }
        }
        self.check_routing(None)
    }

    // Finish the outstanding RPC before reading again on the same stream.
    // Keep the flag set until verified so a second update fails closed.
    fn check_routing(&mut self, check: StartupCheck<'_>) -> Result<()> {
        if self.routing_ready {
            let current = self.exchange("account/read", json!({"refreshToken":false}), check)?;
            if self.account.as_ref() != Some(&super::account_key(&current)?) {
                return Err(super::mismatch());
            }
            self.routing_ready = false;
        }
        Ok(())
    }

    pub(super) fn call(&mut self, method: &str, params: Value) -> Result<Value> {
        self.call_checked(method, params, None)
    }

    pub(super) fn start_review_thread(
        &mut self,
        params: Value,
        check: &dyn Fn() -> Result<()>,
    ) -> Result<Value> {
        self.call_checked("thread/start", params, Some(check))
    }

    fn call_checked(
        &mut self,
        method: &str,
        params: Value,
        check: StartupCheck<'_>,
    ) -> Result<Value> {
        let result = self.exchange(method, params, check);
        // An exact writer error is a successful handoff to the caller. Finish
        // route verification for matched RPC replies, including errors, but
        // never send another request on a failed or unresolved exchange.
        if result.is_ok()
            || result.as_ref().is_err_and(|e| {
                matches!(
                    e.code.as_str(),
                    "AGENT_HOST_ACTIVE_WRITER" | "AGENT_HOST_RPC_FAILED"
                )
            })
        {
            self.check_routing(check)?;
        }
        result
    }

    fn exchange(&mut self, method: &str, params: Value, check: StartupCheck<'_>) -> Result<Value> {
        if let Some(check) = check {
            check()?;
        }
        let now = Instant::now();
        if now >= self.deadline {
            return Err(timeout());
        }
        // Cold startup can outlast a metadata RPC. Spend only the remaining
        // setup budget on this one submission. Events never renew the wait.
        let until = match method {
            "thread/start" if check.is_some() => self.deadline,
            "account/read" => self.deadline.min(now + Duration::from_secs(15)),
            _ => self.deadline.min(now + Duration::from_secs(5)),
        };
        self.sequence += 1;
        let writer = (method == "thread/resume")
            .then(|| params["threadId"].as_str())
            .flatten()
            .map(|id| format!("thread {id} already has an active writer"));
        let mut request = json!({"id":self.sequence,"method":method});
        request["params"] = params;
        self.send(request)?;
        loop {
            let mut message = self.read(until, check)?.ok_or_else(timeout)?;
            if self.event(&message)? {
                continue;
            }
            if message["id"] != self.sequence {
                return Err(protocol());
            }
            if let Some(error) = message.get("error") {
                if message.get("result").is_some() || !error["message"].is_string() {
                    return Err(protocol());
                }
                let code = error["code"].as_i64().ok_or_else(protocol)?;
                if code == -32600
                    && writer
                        .as_ref()
                        .is_some_and(|expected| error["message"] == *expected)
                {
                    return Err(blocked(
                        "AGENT_HOST_ACTIVE_WRITER",
                        "Wait for the current Codex owner",
                    ));
                }
                return Err(blocked(
                    "AGENT_HOST_RPC_FAILED",
                    "Check this conversation in Codex before recovery",
                )
                .data(json!({"method":method, "rpc_code":code})));
            }
            return message
                .get_mut("result")
                .filter(|value| value.is_object())
                .map(Value::take)
                .ok_or_else(protocol);
        }
    }

    pub(super) fn close(&mut self) -> bool {
        if self.reaped {
            return true;
        }
        self.input.take();
        self.output.take();
        let until = (self.deadline + self.cleanup).min(Instant::now() + Duration::from_secs(2));
        let grace = until
            .saturating_duration_since(Instant::now())
            .min(Duration::from_millis(500));
        self.reaped = matches!(self.process.wait_timeout(grace), Ok(Some(_)));
        if !self.reaped {
            if self.own_group
                && let Some(pid) = rustix::process::Pid::from_raw(self.process.id().cast_signed())
            {
                let _ = rustix::process::kill_process_group(pid, rustix::process::Signal::KILL);
            }
            let _ = self.process.kill();
            self.reaped = matches!(
                self.process
                    .wait_timeout(until.saturating_duration_since(Instant::now())),
                Ok(Some(_))
            );
        }
        self.reaped
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        self.close();
    }
}
