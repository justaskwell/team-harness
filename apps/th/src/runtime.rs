use clap::ArgMatches;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    io::{self, Read},
    path::Path,
    process::{Command, ExitStatus, Output, Stdio},
    time::{Duration, Instant},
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
    /// The HTTP client never obtained response headers. Preserve the
    /// operation's public code without logging URLs or replaying the request.
    pub fn before_response(mut self, error: &reqwest::Error) -> Self {
        if error.is_connect() || error.is_request() || error.is_timeout() {
            self.data["connection_failed"] = json!(true);
        }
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
/// Retry-After can be a number of seconds or an absolute HTTP date. Use
/// the response's clock when supplied, even if the client clock is ahead.
pub(crate) fn retry_after(headers: &reqwest::header::HeaderMap) -> Option<u64> {
    let value = headers.get("retry-after")?.to_str().ok()?.trim();
    if let Ok(seconds) = value.parse() {
        return Some(seconds);
    }
    let until = chrono::DateTime::parse_from_rfc2822(value)
        .ok()?
        .timestamp();
    let base = headers
        .get("date")
        .and_then(|date| chrono::DateTime::parse_from_rfc2822(date.to_str().ok()?).ok())
        .map_or_else(|| chrono::Utc::now().timestamp(), |date| date.timestamp());
    Some(u64::try_from(until.saturating_sub(base)).unwrap_or(0))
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
// A read-only agent can use pipes even when no temporary directory is writable.
// Drain both streams while waiting, retaining only the requested prefix.
pub(crate) fn drain(
    mut stream: impl Read + Send + 'static,
    limit: u64,
) -> std::sync::mpsc::Receiver<io::Result<Vec<u8>>> {
    let (send, receive) = std::sync::mpsc::sync_channel(1);
    std::thread::spawn(move || {
        let mut read = || {
            let mut bytes = Vec::new();
            stream.by_ref().take(limit).read_to_end(&mut bytes)?;
            io::copy(&mut stream, &mut io::sink())?;
            Ok(bytes)
        };
        let _ = send.send(read());
    });
    receive
}

pub fn output(cmd: &mut Command, seconds: u64, limit: u64) -> Result<Output> {
    use std::os::unix::process::CommandExt;
    let timeout = || {
        Error::new(
            1,
            "COMMAND_TIMEOUT",
            "Local command exceeded its time budget",
        )
    };
    let deadline = Instant::now() + Duration::from_secs(seconds);
    let remaining = || deadline.saturating_duration_since(Instant::now());
    let mut child = cmd
        .process_group(0)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    let out = drain(child.stdout.take().expect("piped stdout"), limit);
    let err = drain(child.stderr.take().expect("piped stderr"), 8192);
    let Some(status) = child.wait_timeout(remaining())? else {
        if let Some(group) = rustix::process::Pid::from_raw(child.id().cast_signed()) {
            let _ = rustix::process::kill_process_group(group, rustix::process::Signal::KILL);
        }
        let _ = child.kill();
        let _ = child.wait();
        return Err(timeout());
    };
    Ok(Output {
        status,
        stdout: out.recv_timeout(remaining()).map_err(|_| timeout())??,
        stderr: err.recv_timeout(remaining()).map_err(|_| timeout())??,
    })
}
pub fn capture(cmd: &mut Command, seconds: u64) -> Result<(ExitStatus, Vec<u8>)> {
    let result = output(cmd.stdin(Stdio::null()), seconds, 16 * 1024 * 1024 + 1)?;
    if result.stdout.len() > 16 * 1024 * 1024 {
        return Err(Error::new(
            1,
            "OUTPUT_LIMIT",
            "Narrow the query to fewer files",
        ));
    }
    Ok((result.status, result.stdout))
}
// Only allowlisted local diagnoses cross the process boundary. Stderr can
// contain credentials, remote messages and attacker-controlled filenames.
pub fn git_failure(result: &Output) -> Error {
    let stderr = String::from_utf8_lossy(&result.stderr).to_ascii_lowercase();
    let (cause, hint) = if stderr.contains("identity unknown")
        || stderr.contains("auto-detect email")
        || stderr.contains("empty ident name")
        || stderr.contains("user.useconfigonly")
    {
        (
            "MISSING_GIT_IDENTITY",
            "Configure Git user.name and user.email for this checkout.",
        )
    } else if (stderr.contains("unknown option") || stderr.contains("unrecognized option"))
        && (stderr.contains("write-tree") || stderr.contains("merge-base"))
        || stderr.contains("usage: git merge-tree ")
    {
        (
            "UNSUPPORTED_GIT_VERSION",
            "Use Git with merge-tree --write-tree and --merge-base support.",
        )
    } else if stderr.contains("read-only file system") {
        (
            "READ_ONLY_FILESYSTEM",
            "Use a writable checkout and Git directory.",
        )
    } else if stderr.contains("permission denied") || stderr.contains("insufficient permission") {
        (
            "PERMISSION_DENIED",
            "Check ownership and access to the checkout and Git directory.",
        )
    } else {
        (
            "COMMAND_FAILED",
            "Check Git, permissions and checkout state.",
        )
    };
    Error::new(1, "GIT_FAILED", hint)
        .data(json!({"cause":cause,"hint":hint,"exit":result.status.code()}))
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
    let limit = 16 * 1024 * 1024;
    let result = output(c.stdin(Stdio::null()).env("LC_ALL", "C"), 90, limit + 1)?;
    if !result.status.success() {
        return Err(git_failure(&result));
    }
    if result.stdout.len() as u64 > limit {
        return Err(Error::new(
            1,
            "OUTPUT_LIMIT",
            "Narrow the query to fewer files",
        ));
    }
    String::from_utf8(result.stdout)
        .map_err(|_| Error::new(1, "IO_ERROR", "Invalid Git output encoding"))
}

pub fn git_author(dir: &Path) -> Result<th_resources::GitAuthor> {
    let required = || {
        Error::input(
            "GIT_AUTHOR_REQUIRED",
            "Configure Git user.name and user.email for this checkout.",
        )
    };
    let ident = git(
        dir,
        &["-c", "user.useConfigOnly=true", "var", "GIT_AUTHOR_IDENT"],
    )
    .map_err(|error| {
        if error.data["cause"] == "MISSING_GIT_IDENTITY" {
            required()
        } else {
            error
        }
    })?;
    let (name, rest) = ident.split_once(" <").ok_or_else(required)?;
    let (email, _) = rest.split_once("> ").ok_or_else(required)?;
    let author = th_resources::GitAuthor {
        name: name.into(),
        email: email.into(),
    };
    if !author.valid() {
        return Err(required());
    }
    Ok(author)
}

/// Discard pasted lines before displaying a new decision. A fresh reader
/// prevents buffered input from one question answering the next.
pub fn prompt(question: &str) -> Result<String> {
    use rustix::termios::{self, QueueSelector};
    use std::io::{BufRead, BufReader, Write};
    let mut tty = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open("/dev/tty")?;
    termios::tcflush(&tty, QueueSelector::IFlush).map_err(io::Error::from)?;
    write!(tty, "{question} ")?;
    tty.flush()?;
    let mut answer = String::new();
    BufReader::new(tty).take(8194).read_line(&mut answer)?;
    if !answer.ends_with('\n') {
        return Err(Error::input("CANCELLED", "No complete terminal response."));
    }
    Ok(answer.trim().to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::process::ExitStatusExt;

    #[test]
    fn retry_after_obeys_delta_seconds_and_the_server_clock() {
        use reqwest::header::{DATE, HeaderMap, RETRY_AFTER};
        let mut headers = HeaderMap::new();
        assert_eq!(retry_after(&headers), None);
        headers.insert(RETRY_AFTER, "240".parse().unwrap());
        assert_eq!(retry_after(&headers), Some(240));
        headers.insert(DATE, "Wed, 21 Oct 2015 07:28:00 GMT".parse().unwrap());
        headers.insert(
            RETRY_AFTER,
            "Wed, 21 Oct 2015 07:28:09 GMT".parse().unwrap(),
        );
        assert_eq!(retry_after(&headers), Some(9));
        headers.insert(
            RETRY_AFTER,
            "Wed, 21 Oct 2015 07:27:59 GMT".parse().unwrap(),
        );
        assert_eq!(retry_after(&headers), Some(0));
        headers.insert(RETRY_AFTER, "later".parse().unwrap());
        assert_eq!(retry_after(&headers), None);
    }

    #[test]
    fn git_diagnostics_only_report_static_remedies() {
        for (line, cause) in [
            ("Author identity unknown", "MISSING_GIT_IDENTITY"),
            (
                "error: unknown option 'write-tree'",
                "UNSUPPORTED_GIT_VERSION",
            ),
            ("Read-only file system", "READ_ONLY_FILESYSTEM"),
            ("Permission denied", "PERMISSION_DENIED"),
            ("", "COMMAND_FAILED"),
        ] {
            let error=git_failure(&Output{
                stdout:vec![],
                stderr:format!("{line}\nAuthorization: Bearer secret\nBasic secret\nX-Cell-Session: secret\nhttps://user:secret@private/\x1b[2J").into_bytes(),
                status:ExitStatus::from_raw(256)
            });
            assert_eq!(error.data["cause"], cause);
            let result = error.response().to_string();
            for private in [
                "secret", "Bearer", "Basic", "X-Cell", "https", "private", "[2J",
            ] {
                assert!(!result.contains(private));
            }
        }
    }
}
