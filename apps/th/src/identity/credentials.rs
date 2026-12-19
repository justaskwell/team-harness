//! Store only the opaque session in the OS vault. Destination and identity
//! changes produce a different key, even with a copied connection identifier.
use super::{Error, Result, field, invalid, login_required, transport::Target};
use serde_json::Value;
use sha2::{Digest, Sha256};

const SERVICE: &str = "org.team-harness.th.cell-session";

fn key(c: &Value) -> Result<String> {
    let mut hash = Sha256::new();
    for name in [
        "connection_id",
        "server",
        "space",
        "binding_id",
        "application_id",
        "account_id",
        "workspace_id",
    ] {
        hash.update(field(c, name)?);
        hash.update([0]);
    }
    Ok(format!("{:x}", hash.finalize()))
}

fn unavailable() -> Error {
    Error::new(
        3,
        "CREDENTIAL_STORE_UNAVAILABLE",
        "On macOS, run th whoami in a private terminal to review Keychain access. On Linux, check secret-tool and a running Secret Service.",
    )
}

// Loopback fixtures must never look up, persist or overwrite real credentials.
pub(super) fn fixture() -> Result<String> {
    if !cfg!(debug_assertions) {
        return Err(login_required());
    }
    std::env::var("TH_TEST_SESSION")
        .ok()
        .filter(|v| !v.is_empty())
        .ok_or_else(login_required)
}

pub(super) fn read(c: &Value) -> Result<String> {
    read_session(c, false)
}
pub(super) fn read_session(c: &Value, interactive: bool) -> Result<String> {
    if Target::pinned(c)?.local {
        return fixture();
    }
    let token = vault::read(&key(c)?, interactive)?;
    if token
        .split_once('.')
        .is_some_and(|(bid, t)| c["binding_id"] == bid && super::transport::valid_secret(t))
    {
        Ok(token)
    } else {
        Err(invalid())
    }
}

pub(super) fn store(c: &Value, token: &str) -> Result<()> {
    if Target::pinned(c)?.local {
        return Ok(());
    }
    vault::store(&key(c)?, token)
}

pub(super) fn clear(c: &Value) -> Result<()> {
    if Target::pinned(c)?.local {
        return Ok(());
    }
    vault::clear(&key(c)?)
}

#[cfg(target_os = "macos")]
mod vault {
    use super::{Result, SERVICE, login_required, unavailable};
    use security_framework::{os::macos::keychain::SecKeychain, passwords};

    const NOT_FOUND: i32 = -25300;

    pub(super) fn read(id: &str, interactive: bool) -> Result<String> {
        let _lock = if interactive {
            None
        } else {
            Some(SecKeychain::disable_user_interaction().map_err(|_| unavailable())?)
        };
        let bytes = passwords::get_generic_password(SERVICE, id).map_err(|err| {
            if err.code() == NOT_FOUND {
                login_required()
            } else {
                unavailable()
            }
        })?;
        String::from_utf8(bytes).map_err(|_| unavailable())
    }

    pub(super) fn store(id: &str, token: &str) -> Result<()> {
        passwords::set_generic_password(SERVICE, id, token.as_bytes()).map_err(|_| unavailable())
    }

    pub(super) fn clear(id: &str) -> Result<()> {
        let _lock = SecKeychain::disable_user_interaction().map_err(|_| unavailable())?;
        match passwords::delete_generic_password(SERVICE, id) {
            Ok(()) => Ok(()),
            Err(e) if e.code() == NOT_FOUND => Ok(()),
            Err(_) => Err(unavailable()),
        }
    }
}

#[cfg(not(target_os = "macos"))]
mod vault {
    use super::{Result, SERVICE, login_required, unavailable};
    use std::{
        io::{Read, Write},
        process::{Command, Stdio},
        time::Duration,
    };
    use wait_timeout::ChildExt;
    fn execute(op: &str, id: &str, token: Option<&str>) -> Result<Option<String>> {
        let mut command = Command::new("/usr/bin/secret-tool");
        command.arg(op);
        if token.is_some() {
            command.arg("--label=Team Harness");
        }
        let mut child = command
            .args(["service", SERVICE, "connection", id])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|_| unavailable())?;
        let mut input = child.stdin.take().ok_or_else(unavailable)?;
        if let Some(value) = token {
            input.write_all(value.as_bytes())?;
        }
        drop(input);
        let Some(status) = child.wait_timeout(Duration::from_secs(8))? else {
            let _ = child.kill();
            let _ = child.wait();
            return Err(unavailable());
        };
        if !status.success() {
            if status.code() == Some(1)
                && token.is_none()
                && child
                    .stderr
                    .take()
                    .ok_or_else(unavailable)?
                    .read(&mut [0; 1])?
                    == 0
            {
                return Ok(None);
            }
            return Err(unavailable());
        }
        let mut out = String::new();
        child
            .stdout
            .take()
            .ok_or_else(unavailable)?
            .take(1024)
            .read_to_string(&mut out)?;
        Ok(Some(out.trim().to_owned()))
    }
    pub(super) fn read(id: &str, _interactive: bool) -> Result<String> {
        execute("lookup", id, None)?.ok_or_else(login_required)
    }
    pub(super) fn store(id: &str, token: &str) -> Result<()> {
        execute("store", id, Some(token))?;
        Ok(())
    }
    pub(super) fn clear(id: &str) -> Result<()> {
        execute("clear", id, None)?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn credential_key_requires_every_identity_component() {
        let mut saved = json!({"server":"https://example.test/","connection_id":"c1","account_id":"a",
            "workspace_id":"w","application_id":"app","binding_id":"b","space":"s"});
        let expected = key(&saved).unwrap();
        for name in [
            "server",
            "connection_id",
            "workspace_id",
            "account_id",
            "application_id",
            "binding_id",
            "space",
        ] {
            let mut changed = saved.clone();
            changed[name] = json!("changed");
            assert_ne!(key(&changed).unwrap(), expected);
        }
        saved["role"] = json!("viewer");
        assert_eq!(key(&saved).unwrap(), expected);
    }
}
