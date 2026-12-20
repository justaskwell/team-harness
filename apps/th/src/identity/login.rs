//! Only the member's terminal handles invitations and the browser handoff.
use super::transport::{Api, CALLBACK, ORIGIN};
use super::{Error, Result, field, invalid};
use rustix::termios::{self, LocalModes, OptionalActions};
use serde_json::json;
use std::{
    fs::{File, OpenOptions},
    io::{BufRead, BufReader, Read, Write},
    net::{TcpListener, TcpStream},
    process::{Command, Stdio},
    time::{Duration, Instant},
};
use url::Url;
use wait_timeout::ChildExt;

fn private_required() -> Error {
    Error::new(
        2,
        "PRIVATE_TERMINAL_REQUIRED",
        "Continue in a private terminal. Never send a sign-in link in chat.",
    )
}

pub(super) fn terminal(interactive: bool) -> Result<File> {
    if !interactive {
        return Err(private_required());
    }
    OpenOptions::new()
        .read(true)
        .write(true)
        .open("/dev/tty")
        .map_err(|_| private_required())
}

fn cancelled() -> Error {
    Error::new(2, "CANCELLED", "The member cancelled this operation.")
}

pub(super) fn confirm(prompt: &str) -> Result<()> {
    let mut tty = terminal(true)?;
    write!(tty, "{prompt} [y/N] ")?;
    tty.flush()?;
    let mut input = String::new();
    BufReader::new(tty).read_line(&mut input)?;
    if matches!(input.trim(), "y" | "Y" | "yes") {
        Ok(())
    } else {
        Err(cancelled())
    }
}

pub(super) fn hidden_target() -> Result<String> {
    let mut tty = terminal(true)?;
    let original = termios::tcgetattr(&tty).map_err(|_| private_required())?;
    let mut hidden = original.clone();
    hidden
        .local_modes
        .remove(LocalModes::ECHO | LocalModes::ISIG | LocalModes::ICANON);
    termios::tcsetattr(&tty, OptionalActions::Flush, &hidden).map_err(|_| private_required())?;
    let result = read_secret(&mut tty);
    termios::tcsetattr(&tty, OptionalActions::Flush, &original).map_err(|_| private_required())?;
    writeln!(tty)?;
    result
}

fn read_secret(tty: &mut File) -> Result<String> {
    write!(
        tty,
        "Team URL or invitation (hidden, Enter for a known team): "
    )?;
    tty.flush()?;
    let mut bytes = Vec::new();
    let mut b = [0];
    loop {
        if tty.read(&mut b)? == 0 || bytes.len() > 4096 {
            return Err(cancelled());
        }
        match b[0] {
            b'\r' | b'\n' => break,
            8 | 127 => {
                bytes.pop();
            }
            3 | 4 | 27 => return Err(cancelled()),
            c => bytes.push(c),
        }
    }
    String::from_utf8(bytes).map_err(|_| cancelled())
}

fn parameter(url: &Url, key: &str) -> Option<String> {
    let mut values = url.query_pairs().filter(|(k, _)| k == key);
    let (_, value) = values.next()?;
    (!value.is_empty() && values.next().is_none()).then(|| value.into_owned())
}

fn callback_code(request: &str, state: &str) -> Option<Result<String>> {
    let mut lines = request.lines();
    let path = lines
        .next()?
        .strip_prefix("GET ")?
        .strip_suffix(" HTTP/1.1")?;
    if !path.starts_with("/callback?") || path.contains('#') {
        return None;
    }
    let mut hosts = lines
        .filter_map(|line| line.split_once(':'))
        .filter(|(name, _)| name.eq_ignore_ascii_case("host"));
    if hosts.next()?.1.trim() != "127.0.0.1:13315" || hosts.next().is_some() {
        return None;
    }
    let url = Url::parse(&format!("{ORIGIN}{path}")).ok()?;
    if parameter(&url, "state")? != state {
        return None;
    }
    if url.query_pairs().any(|(key, _)| key == "error") {
        return Some(Err(cancelled()));
    }
    parameter(&url, "code").map(Ok)
}

fn receive(stream: &mut TcpStream, state: &str) -> Option<Result<String>> {
    stream.set_read_timeout(Some(Duration::from_secs(2))).ok()?;
    stream
        .set_write_timeout(Some(Duration::from_secs(2)))
        .ok()?;
    let mut buf = Vec::new();
    let started = Instant::now();
    let mut reader = BufReader::new(stream.take(16384));
    loop {
        if started.elapsed() > Duration::from_secs(3) {
            return None;
        }
        let size = reader.read_until(b'\n', &mut buf).ok()?;
        if size == 0 {
            return None;
        }
        if buf.ends_with(b"\r\n\r\n") {
            break;
        }
    }
    callback_code(std::str::from_utf8(&buf).ok()?, state)
}

fn wait(listener: &TcpListener, state: &str) -> Result<String> {
    listener.set_nonblocking(true)?;
    let start = Instant::now();
    while start.elapsed() < Duration::from_secs(240) {
        match listener.accept() {
            Ok((mut stream, _)) => {
                let code = receive(&mut stream, state);
                let status = if code.is_some() {
                    "200 OK"
                } else {
                    "400 Bad Request"
                };
                let _ = write!(
                    stream,
                    "HTTP/1.1 {status}\r\nContent-Type: text/plain\r\nCache-Control: no-store\r\nReferrer-Policy: no-referrer\r\nConnection: close\r\n\r\nReturn to your terminal."
                );
                if let Some(code) = code {
                    return code;
                }
            }
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                std::thread::sleep(Duration::from_millis(60));
            }
            Err(error) => return Err(error.into()),
        }
    }
    Err(Error::new(
        3,
        "LOGIN_TIMEOUT",
        "Sign-in expired. Start a fresh login.",
    ))
}

fn validate_redirect(raw: &str, state: &str) -> Result<()> {
    let url = Url::parse(raw).map_err(|_| invalid())?;
    if url.origin().ascii_serialization() != "https://accounts.google.com"
        || !url.username().is_empty()
        || url.password().is_some()
        || url.fragment().is_some()
        || url.path() != "/o/oauth2/v2/auth"
        || parameter(&url, "response_type").as_deref() != Some("code")
        || parameter(&url, "code_challenge_method").as_deref() != Some("S256")
        || parameter(&url, "code_challenge").is_none()
        || parameter(&url, "state").as_deref() != Some(state)
        || parameter(&url, "redirect_uri").as_deref() != Some(CALLBACK)
    {
        return Err(invalid());
    }
    Ok(())
}

fn open(raw: &str) -> Result<()> {
    let program = if cfg!(target_os = "macos") {
        "/usr/bin/open"
    } else {
        "/usr/bin/xdg-open"
    };
    launch(program, raw)
}

fn launch(program: &str, raw: &str) -> Result<()> {
    let unavailable = || {
        Error::new(
            3,
            "BROWSER_UNAVAILABLE",
            format!("Check {program} and retry sign-in in a local session with a default browser."),
        )
    };
    let mut child = Command::new(program)
        .arg(raw)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|_| unavailable())?;
    if let Some(status) = child.wait_timeout(Duration::from_secs(10))? {
        if status.success() {
            return Ok(());
        }
    } else {
        let _ = child.kill();
        let _ = child.wait();
    }
    Err(unavailable())
}

pub(super) fn sign_in(api: &Api) -> Result<String> {
    let listener = TcpListener::bind("127.0.0.1:13315").map_err(|_| {
        Error::new(
            3,
            "CALLBACK_UNAVAILABLE",
            "Cannot bind the registered login callback at 127.0.0.1:13315.",
        )
    })?;
    exchange(
        &api.app,
        &api.binding,
        |action, request| api.call(action, request, None),
        |url, state| {
            open(url)?;
            wait(&listener, state)
        },
    )
}

fn exchange(
    application: &str,
    binding: &str,
    post: impl Fn(&str, &serde_json::Value) -> Result<serde_json::Value>,
    browser: impl FnOnce(&str, &str) -> Result<String>,
) -> Result<String> {
    let mut request =
        json!({"application_id":application,"binding_id":binding,"redirect_uri":CALLBACK});
    let start = post("start", &request).map_err(super::stage("Cell authorization start"))?;
    if start["binding_id"] != binding {
        return Err(invalid());
    }
    let state = field(&start, "state")?;
    request["binding"] = json!(field(&start, "binding")?);
    request["state"] = json!(state);
    let url = field(&start, "authorization_url")?;
    validate_redirect(url, state).map_err(super::stage("Google redirect validation"))?;
    request["code"] = json!(browser(url, state)?);
    let complete =
        post("complete", &request).map_err(super::stage("Cell authorization completion"))?;
    if complete["binding_id"] != binding
        || complete["session"]["application_id"] != application
        || field(&complete["account"], "id")? != field(&complete["session"], "account_id")?
    {
        return Err(super::stage("Issued session validation")(invalid()));
    }
    Ok(field(&complete, "session_token")
        .map_err(super::stage("Receiving the session"))?
        .to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_browser_requires_a_personal_handoff() {
        let home = tempfile::tempdir().unwrap();
        let program = home.path().join("missing-opener");
        let error = launch(program.to_str().unwrap(), "https://example.org/").unwrap_err();
        assert_eq!(error.code, "BROWSER_UNAVAILABLE");
        assert_eq!(error.exit, 3);
    }

    #[test]
    fn callback_checks_host_path_state_and_duplicates() {
        let good =
            "GET /callback?state=bound&code=returned HTTP/1.1\r\nHost: 127.0.0.1:13315\r\n\r\n";
        assert_eq!(callback_code(good, "bound").unwrap().unwrap(), "returned");
        let decline = good.replace("code=returned", "error=access_denied");
        assert_eq!(
            callback_code(&decline, "bound").unwrap().unwrap_err().code,
            "CANCELLED"
        );
        for bad in [
            good.replace("bound", "wrong"),
            good.replace("code=", "state=bound&code="),
            good.replace("code=", "code=first&code="),
            good.replace("/callback", "/other"),
            good.replace("127.0.0.1", "elsewhere.invalid"),
        ] {
            assert!(callback_code(&bad, "bound").is_none());
        }
    }

    #[test]
    fn google_exchange_uses_cell_application_and_attempt_binding() {
        let redirect = format!(
            "https://accounts.google.com/o/oauth2/v2/auth?state=original&redirect_uri={CALLBACK}&client_id=provider&response_type=code&code_challenge=opaque&code_challenge_method=S256"
        );
        for invalid in [
            redirect.replace("accounts.google.com", "example.org"),
            redirect.replace("S256", "plain"),
            redirect.replace("original", "unrelated"),
            redirect.replace("/callback", "/other"),
        ] {
            assert!(validate_redirect(&invalid, "original").is_err());
        }
        let token=exchange("application","public-binding", |action,request|{
            assert_eq!(request["application_id"],"application");
            assert_eq!(request["binding_id"],"public-binding");
            assert_eq!(request["redirect_uri"],CALLBACK);
            if action=="start"{
                return Ok(json!({"binding_id":"public-binding","binding":"attempt","state":"original","authorization_url":redirect}));
            }
            assert_eq!(action,"complete");
            assert_eq!(request["binding"],"attempt");
            assert_eq!(request["state"],"original");
            assert_eq!(request["code"],"returned");
            Ok(json!({"session_token":"public-binding.mock","binding_id":"public-binding","session":{"application_id":"application","account_id":"a"},"account":{"id":"a"}}))
        },|url,state| {
            assert_eq!(url,redirect);
            assert_eq!(state,"original");
            Ok("returned".into())
        }).unwrap();
        assert_eq!(token, "public-binding.mock");
        let mismatch = exchange(
            "application",
            "expected",
            |_, _| Ok(json!({"binding_id":"changed"})),
            |_, _| panic!("must not open a browser for a different binding"),
        );
        assert!(mismatch.is_err());
    }
}
