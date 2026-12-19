use clap::ArgMatches;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    io::{Read, Seek},
    path::Path,
    process::{Command, ExitStatus, Stdio},
    time::Duration,
};
use wait_timeout::ChildExt;

pub type Result<T> = std::result::Result<T, Error>;

#[derive(Debug)]
pub struct Error {
    pub exit: u8,
    pub code: String,
    pub message: String,
    pub data: Value,
}
impl Error {
    pub fn new(exit: u8, code: &str, msg: impl Into<String>) -> Self {
        Self {
            exit,
            code: code.to_string(),
            message: msg.into(),
            data: Value::Null,
        }
    }
    pub fn input(code: &str, msg: impl Into<String>) -> Self {
        Self::new(2, code, msg)
    }
    pub fn data(mut self, data: Value) -> Self {
        self.data = data;
        self
    }
    pub fn response(&self) -> Value {
        let status = match self.exit {
            2 if self.code.ends_with("_REQUIRED") => "input_required",
            2 => "invalid_input",
            3 => "access_required",
            4 => "conflict",
            5 => "pending",
            6 => "partial",
            _ => "error",
        };
        json!({"status":status,"code":self.code,"message":self.message,"data":self.data})
    }
}
impl From<std::io::Error> for Error {
    fn from(e: std::io::Error) -> Self {
        Self::new(1, "IO_ERROR", e.to_string())
    }
}
impl From<serde_json::Error> for Error {
    fn from(e: serde_json::Error) -> Self {
        Self::new(
            1,
            "INVALID_RECORD",
            format!(
                "Could not read JSON at line {}, column {}",
                e.line(),
                e.column()
            ),
        )
    }
}
fn query_hash(items: &[Value]) -> String {
    let mut sha = Sha256::new();
    let mut args = std::env::args_os().skip(1);
    while let Some(a) = args.next() {
        if a == "--cursor" || a == "--limit" {
            args.next();
            continue;
        }
        if a == "--json"
            || a == "--non-interactive"
            || a.as_encoded_bytes().starts_with(b"--cursor=")
            || a.as_encoded_bytes().starts_with(b"--limit=")
        {
            continue;
        }
        sha.update(a.as_encoded_bytes());
        sha.update([0]);
    }
    if let Ok(cwd) = std::env::current_dir() {
        sha.update(cwd.as_os_str().as_encoded_bytes());
    }
    sha.update(serde_json::to_vec(items).unwrap_or_default());
    format!("{:x}", sha.finalize())
}
pub fn page(m: &ArgMatches, mut items: Vec<Value>) -> Result<Value> {
    let total = items.len();
    let limit = m
        .get_one::<String>("limit")
        .map_or(Some(50), |v| v.parse::<usize>().ok().filter(|&n| n > 0))
        .ok_or_else(|| Error::input("INVALID_LIMIT", "Use a positive --limit"))?;
    let hash = query_hash(&items);
    let start = if let Some(cursor) = m.get_one::<String>("cursor") {
        cursor
            .split_once('.')
            .filter(|(_, h)| *h == hash)
            .and_then(|(n, _)| n.parse().ok())
            .filter(|n| *n < total)
            .ok_or_else(|| {
                Error::input(
                    "CURSOR_EXPIRED",
                    "Restart from the first page of this query",
                )
            })?
    } else {
        0
    };
    let end = start.saturating_add(limit).min(total);
    let next = (end < total).then(|| format!("{end}.{hash}"));
    let slice = items.drain(start..end).collect::<Vec<_>>();
    Ok(json!({"items":slice,"total_items":total,"next_cursor":next}))
}
pub fn capture(cmd: &mut Command, seconds: u64) -> Result<(ExitStatus, Vec<u8>)> {
    use std::os::unix::process::CommandExt;
    let mut out = tempfile::tempfile()?;
    let mut child = cmd
        .process_group(0)
        .stdin(Stdio::null())
        .stdout(out.try_clone()?)
        .stderr(Stdio::null())
        .spawn()?;
    let Some(status) = child.wait_timeout(Duration::from_secs(seconds))? else {
        if let Some(group) = rustix::process::Pid::from_raw(child.id().cast_signed()) {
            let _ = rustix::process::kill_process_group(group, rustix::process::Signal::KILL);
        }
        let _ = child.kill();
        let _ = child.wait();
        return Err(Error::new(
            1,
            "COMMAND_TIMEOUT",
            "Local command exceeded its time budget",
        ));
    };
    out.rewind()?;
    let mut data = Vec::new();
    out.take(16 * 1024 * 1024 + 1).read_to_end(&mut data)?;
    if data.len() > 16 * 1024 * 1024 {
        return Err(Error::new(
            1,
            "OUTPUT_LIMIT",
            "Narrow the query to fewer files",
        ));
    }
    Ok((status, data))
}
fn git_output(cmd: &mut Command) -> Result<String> {
    let (status, data) = capture(cmd, 90)?;
    if !status.success() {
        return Err(Error::new(
            1,
            "COMMAND_FAILED",
            "Check the local command, permissions and target",
        ));
    }
    String::from_utf8(data).map_err(|_| Error::new(1, "IO_ERROR", "Invalid Git output encoding"))
}
pub fn git(dir: &Path, args: &[&str]) -> Result<String> {
    let mut c = Command::new("git");
    for (key, _) in std::env::vars_os() {
        if key.as_encoded_bytes().starts_with(b"GIT_") {
            c.env_remove(key);
        }
    }
    c.env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_OPTIONAL_LOCKS", "0")
        .env("GIT_ASKPASS", "/usr/bin/false")
        .env("GIT_SSH_COMMAND", "ssh -oBatchMode=yes")
        .current_dir(dir)
        .args([
            "-c",
            "core.hooksPath=/dev/null",
            "-c",
            "core.fsmonitor=false",
            "-c",
            "credential.interactive=false",
            "-c",
            "http.followRedirects=false",
            "-c",
            "protocol.ext.allow=never",
        ])
        .args(args);
    git_output(&mut c).map_err(|e| {
        Error::new(
            1,
            "GIT_FAILED",
            format!(
                "git {} failed. Check Git, permissions and checkout state.",
                args[0]
            ),
        )
        .data(json!({"reason":e.code}))
    })
}
