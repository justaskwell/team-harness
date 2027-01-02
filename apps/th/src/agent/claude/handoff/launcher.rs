//! A supported local installation and the source login are independent checks.
//! No login material, project overrides or injected shell variables cross the launch.
use super::{account_required, invalid};
use crate::{
    Error, Result,
    agent::{ancestry::run, claude::metadata},
};
use nix::unistd::{Uid, User};
use serde::Deserialize;
use std::{
    env,
    io::ErrorKind,
    path::{Path, PathBuf},
    process::Command,
    time::{Duration, Instant},
};
use th_mailbox::valid_id;
use wait_timeout::ChildExt;

fn unavailable() -> Error {
    Error::new(
        4,
        "CLAUDE_INSTALLATION_REQUIRED",
        "Check the signed macOS Claude Code executable and the single Claude.app in /Applications or ~/Applications. A user link to the same signed app is supported.",
    )
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Settings {
    oauth_account: Login,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Login {
    pub account_uuid: String,
    pub organization_uuid: String,
    email_address: String,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Status {
    logged_in: bool,
    auth_method: String,
    api_provider: String,
    org_id: String,
    email: String,
    config_directory: PathBuf,
    projects_directory: PathBuf,
}

fn matches(owner: &Login, login: &Login, status: &Status, profile: &Path) -> bool {
    status.logged_in
        && status.auth_method == "claude.ai"
        && status.api_provider == "firstParty"
        && status.config_directory == profile
        && status.projects_directory == profile.join("projects")
        && !status.email.is_empty()
        && status.email == login.email_address
        && owner.email_address == login.email_address
        && owner.account_uuid == login.account_uuid
        && owner.organization_uuid == login.organization_uuid
        && status.org_id == owner.organization_uuid
}

pub(super) fn account(file: &Path) -> Result<Login> {
    let s: Settings = metadata::read(file, false).map_err(|_| account_required())?;
    let login = s.oauth_account;
    if !valid_id(&login.account_uuid)
        || !valid_id(&login.organization_uuid)
        || login.email_address.is_empty()
    {
        return Err(account_required());
    }
    Ok(login)
}

fn installation(standard: &Path, user: &Path) -> Result<PathBuf> {
    let mut selected = None;
    for location in [standard, user] {
        match location.symlink_metadata() {
            Err(e) if e.kind() == ErrorKind::NotFound => continue,
            Err(_) => return Err(unavailable()),
            Ok(_) => {}
        }
        let path = location.canonicalize().map_err(|_| unavailable())?;
        if !path.ends_with("Claude.app")
            || !path.is_dir()
            || selected.as_ref().is_some_and(|p| p != &path)
        {
            return Err(unavailable());
        }
        selected = Some(path);
    }
    selected.ok_or_else(unavailable)
}

fn signature(path: &Path, id: &str, until: Instant) -> Result<()> {
    let requirement = format!(
        r#"-R=anchor apple generic and identifier "{id}" and certificate leaf[subject.OU] = "Q6L2SF6YDW""#
    );
    run(
        Command::new("/usr/bin/codesign")
            .env_clear()
            .args(["--verify", "--strict", &requirement])
            .arg(path),
        until,
        4096,
    )
    .map_err(|_| unavailable())?;
    Ok(())
}

pub(super) fn os_user() -> Result<User> {
    if !cfg!(target_os = "macos") || Uid::current() != Uid::effective() || Uid::current().is_root()
    {
        return Err(unavailable());
    }
    let u = User::from_uid(Uid::current())
        .ok()
        .flatten()
        .ok_or_else(invalid)?;
    if crate::workspace::home()?.as_os_str() != u.dir.as_os_str()
        || !metadata::owned(&u.dir)?.is_dir()
    {
        return Err(invalid());
    }
    Ok(u)
}
pub(super) struct Launcher {
    binary: PathBuf,
    app: PathBuf,
    user: User,
    profile: PathBuf,
}

impl Launcher {
    pub(super) fn checked(
        user: User,
        binary: Option<&String>,
        profile: &Path,
        owner: &Login,
    ) -> Result<Self> {
        if env::var_os("CLAUDE_CODE_PROJECT_DIR_NAME").is_some()
            || env::var_os("CLAUDE_CONFIG_DIR").is_some_and(|dir| dir != profile.as_os_str())
            || !metadata::owned(profile).map_err(|_| invalid())?.is_dir()
        {
            return Err(invalid());
        }
        let default_cli = "Library/Application Support/Claude/claude-code-fixed/a/claude.app/Contents/MacOS/claude";
        let path = binary.map_or_else(|| user.dir.join(default_cli), PathBuf::from);
        if !path.is_absolute() || !path.is_file() {
            return Err(unavailable());
        }
        let app = installation(
            Path::new("/Applications/Claude.app"),
            &user.dir.join("Applications/Claude.app"),
        )?;
        let this = Self {
            binary: path.canonicalize().map_err(|_| unavailable())?,
            app,
            user,
            profile: profile.to_owned(),
        };
        let until = Instant::now() + Duration::from_secs(30);
        signature(&this.binary, "com.anthropic.claude-code", until)?;
        signature(&this.app, "com.anthropic.claudefordesktop", until)?;
        let status = run(
            this.command()
                .current_dir(profile)
                .args(["auth", "status", "--json"]),
            until,
            64 * 1024,
        )
        .map_err(|_| account_required())?;
        let value: Status =
            serde_json::from_slice(&status.stdout).map_err(|_| account_required())?;
        let login = if profile == this.user.dir.join(".claude") {
            account(&this.user.dir.join(".claude.json"))?
        } else {
            account(&profile.join(".claude.json"))?
        };
        if !matches(owner, &login, &value, profile) {
            return Err(account_required());
        }
        Ok(this)
    }

    fn command(&self) -> Command {
        let mut cmd = Command::new(&self.binary);
        cmd.env_clear()
            .env("HOME", &self.user.dir)
            .env("USER", &self.user.name)
            .env("LOGNAME", &self.user.name)
            .env("LANG", "en_US.UTF-8")
            .env("PATH", "/usr/bin:/bin:/usr/sbin:/sbin")
            .env("BROWSER", "/usr/bin/false")
            .env("DISABLE_AUTOUPDATER", "1")
            .env("CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC", "1")
            .env("CLAUDE_CODE_DISABLE_BG_EXIT_HANDOFF", "1");
        if self.profile != self.user.dir.join(".claude") {
            cmd.env("CLAUDE_CONFIG_DIR", &self.profile);
        }
        cmd
    }

    pub(super) fn open(&self, project: &Path, id: &str) -> Result<()> {
        let until = Instant::now() + Duration::from_secs(25);
        let current = installation(
            Path::new("/Applications/Claude.app"),
            &self.user.dir.join("Applications/Claude.app"),
        )?;
        if current != self.app || !valid_id(id) {
            return Err(unavailable());
        }
        signature(&self.binary, "com.anthropic.claude-code", until)?;
        // Claude rejects redirected stdout, including the ordinary bounded
        // capture helper. Inherit the operator's own terminal, never synthesize one.
        let uncertain = || {
            Error::new(
                4,
                "CLAUDE_HANDOFF_UNCERTAIN",
                "Inspect Desktop and use --verify. Retry only after confirming the launcher did not open the session.",
            )
        };
        let mut child = self
            .command()
            .current_dir(project)
            .args(["--desktop", "--resume", id])
            .spawn()
            .map_err(|_| uncertain())?;
        match child.wait_timeout(until.saturating_duration_since(Instant::now())) {
            Ok(Some(status)) if status.success() => {}
            Ok(Some(_)) => return Err(uncertain()),
            _ => {
                // Reap only our launcher. Desktop owns any session already opened.
                let _ = child.kill();
                let _ = child.wait();
                return Err(uncertain());
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn a_link_is_valid_only_when_all_discovery_entries_agree() {
        use std::{fs, os::unix::fs::symlink};
        let tmp = tempfile::tempdir().unwrap();
        let base = tmp.path().canonicalize().unwrap();
        let real = base.join("Claude.app");
        fs::create_dir(&real).unwrap();
        let user = base.join("user");
        let system = base.join("system");
        assert!(installation(&system, &user).is_err());
        symlink(&real, &user).unwrap();
        assert_eq!(installation(&system, &user).unwrap(), real);
        symlink(&real, &system).unwrap();
        assert_eq!(installation(&system, &user).unwrap(), real);
        fs::remove_file(&system).unwrap();
        let other = base.join("other/Claude.app");
        symlink(&other, &system).unwrap();
        assert!(installation(&system, &user).is_err());
        fs::create_dir_all(&other).unwrap();
        assert!(installation(&system, &user).is_err());
    }
    #[test]
    fn subscription_is_not_account_or_profile_proof() {
        let login = || Login {
            account_uuid: "a".into(),
            organization_uuid: "o".into(),
            email_address: "user@example.invalid".into(),
        };
        let mut other = login();
        let p = Path::new("/profile");
        let mut s = Status {
            logged_in: true,
            auth_method: "claude.ai".into(),
            api_provider: "firstParty".into(),
            org_id: "o".into(),
            email: other.email_address.clone(),
            config_directory: p.into(),
            projects_directory: p.join("projects"),
        };
        assert!(matches(&login(), &other, &s, p));
        other.account_uuid = "b".into();
        assert!(!matches(&login(), &other, &s, p));
        other = login();
        s.org_id = "y".into();
        assert!(!matches(&login(), &other, &s, p));
        s.org_id = "o".into();
        s.projects_directory = p.join("other");
        assert!(!matches(&login(), &other, &s, p));
        s.projects_directory = p.join("projects");
        s.logged_in = false;
        assert!(!matches(&login(), &other, &s, p));
    }
}
