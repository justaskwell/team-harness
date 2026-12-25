//! Never ask to unlock during a launch. The shell and checkout cannot choose
//! a password helper. A loopback test uses an isolated, disposable vault.
use super::{Error, Result};
use zeroize::Zeroizing;

pub(super) fn locked() -> Error {
    Error::new(
        3,
        "SECRETS_KEYSTORE_LOCKED",
        "The OS key store did not grant access. Unlock it and retry. After a th upgrade on macOS, Keychain may deny the new binary access even when unlocked. Run th sync online in this workspace to refresh the key. On Linux check Secret Service and /usr/bin/secret-tool.",
    )
}

pub(super) struct Vault {
    #[cfg(debug_assertions)]
    pub dir: std::path::PathBuf,
    pub local: bool,
}

impl Vault {
    pub fn read(&self, id: &str) -> Result<Zeroizing<String>> {
        if self.local {
            #[cfg(debug_assertions)]
            if let Ok(key) = fixture_key() {
                let data = std::fs::read_to_string(self.dir.join(format!("{id}.test")))
                    .map_err(|_| locked())?;
                return th_secrets::unwrap_key(&data, &key, id.as_bytes()).map_err(|_| locked());
            }
            return Err(locked());
        }
        platform::read(id)
    }

    pub fn store(&self, id: &str, value: &str) -> Result<()> {
        if self.local {
            #[cfg(debug_assertions)]
            if let Ok(key) = fixture_key() {
                let data =
                    th_secrets::wrap_key(value, &key, id.as_bytes()).map_err(|_| locked())?;
                return crate::workspace::write(
                    &self.dir.join(format!("{id}.test")),
                    data.as_bytes(),
                );
            }
            return Err(locked());
        }
        platform::store(id, value)
    }

    pub fn remove(&self, id: &str) {
        if self.local {
            #[cfg(debug_assertions)]
            let _ = std::fs::remove_file(self.dir.join(format!("{id}.test")));
            return;
        }
        platform::remove(id);
    }
}

#[cfg(debug_assertions)]
fn fixture_key() -> Result<Zeroizing<String>> {
    std::env::var("TH_TEST_SECRETS_KEY")
        .map(Zeroizing::new)
        .map_err(|_| locked())
}

#[cfg(target_os = "macos")]
mod platform {
    use super::{Result, Zeroizing, locked};
    use security_framework::{os::macos::keychain::SecKeychain, passwords};
    const SERVICE: &str = "Team Harness Secrets";
    pub fn read(id: &str) -> Result<Zeroizing<String>> {
        let _guard = SecKeychain::disable_user_interaction().map_err(|_| locked())?;
        let key = passwords::get_generic_password(SERVICE, id).map_err(|_| locked())?;
        String::from_utf8(key)
            .map(Zeroizing::new)
            .map_err(|_| locked())
    }
    pub fn store(id: &str, key: &str) -> Result<()> {
        let _guard = SecKeychain::disable_user_interaction().map_err(|_| locked())?;
        passwords::set_generic_password(SERVICE, id, key.as_bytes()).map_err(|_| locked())
    }
    pub fn remove(id: &str) {
        if let Ok(_guard) = SecKeychain::disable_user_interaction() {
            let _ = passwords::delete_generic_password(SERVICE, id);
        }
    }
}

#[cfg(target_os = "linux")]
mod platform {
    use super::{Result, Zeroizing, locked};
    use std::{
        io::Write,
        process::{Command, Stdio},
        time::Duration,
    };
    use wait_timeout::ChildExt;
    fn command(action: &str, id: &str) -> Command {
        let mut cmd = Command::new("/usr/bin/secret-tool");
        cmd.env("LC_ALL", "C").arg(action);
        if action == "store" {
            cmd.arg("--label=Team Harness Secrets");
        }
        cmd.args(["application", "team-harness", "item", id])
            .stdin(Stdio::null())
            .stderr(Stdio::null());
        cmd
    }
    pub fn read(id: &str) -> Result<Zeroizing<String>> {
        // "lookup" may unlock interactively. "search" without --unlock will not.
        let output =
            crate::runtime::output(&mut command("search", id), 5, 8192).map_err(|_| locked())?;
        if !output.status.success() {
            return Err(locked());
        }
        let data = Zeroizing::new(output.stdout);
        std::str::from_utf8(&data)
            .ok()
            .and_then(|s| s.lines().find_map(|l| l.strip_prefix("secret = ")))
            .filter(|key| key.len() == 44)
            .map(|s| Zeroizing::new(s.to_owned()))
            .ok_or_else(locked)
    }
    pub fn store(id: &str, key: &str) -> Result<()> {
        let mut child = command("store", id)
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .spawn()
            .map_err(|_| locked())?;
        let sent = child
            .stdin
            .take()
            .is_some_and(|mut stream| stream.write_all(key.as_bytes()).is_ok());
        match child.wait_timeout(Duration::from_secs(8)) {
            Ok(Some(status)) if status.success() && sent => Ok(()),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                Err(locked())
            }
        }
    }
    pub fn remove(id: &str) {
        let _ = crate::runtime::output(&mut command("clear", id), 5, 8192);
    }
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
mod platform {
    use super::{Result, Zeroizing, locked};
    pub fn read(_: &str) -> Result<Zeroizing<String>> {
        Err(locked())
    }
    pub fn store(_: &str, _: &str) -> Result<()> {
        Err(locked())
    }
    pub fn remove(_: &str) {}
}

#[cfg(test)]
mod tests {
    use super::platform;

    #[test]
    #[ignore = "creates and removes one temporary item in an unlocked OS key store"]
    fn native_round_trip() {
        let id = format!("test.{}", uuid::Uuid::new_v4().simple());
        let dummy = "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=";
        platform::store(&id, dummy).expect("OS key store should accept a synthetic key");
        let read = platform::read(&id);
        platform::remove(&id);
        assert!(read.is_ok_and(|v| *v == dummy));
        assert!(platform::read(&id).is_err());
    }
}
