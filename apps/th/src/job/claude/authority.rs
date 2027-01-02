//! One signed CLI, a separate login and a project already trusted by the user.
//! Keep account details inside the probe. Desktop need not be installed or open.
use crate::{
    Error, Result,
    agent::claude_metadata as metadata,
    job::{Request, digest},
};
use nix::unistd::{Uid, User};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    fs,
    io::{self, ErrorKind},
    os::unix::fs::{MetadataExt, OpenOptionsExt},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    time::{Duration, Instant},
};
use th_mailbox::valid_id;

const VERSION: &str = "2.1.358";
const SIGNATURE: &str = r#"-R=anchor apple generic and identifier "com.anthropic.claude-code" and certificate leaf[subject.OU] = "Q6L2SF6YDW""#;

#[derive(Clone, Deserialize, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub(in crate::job) struct Authority {
    #[serde(deserialize_with = "read_digest")]
    pub account_key: String,
    #[serde(deserialize_with = "read_digest")]
    binding: String,
    #[serde(deserialize_with = "read_digest")]
    executable: String,
    #[serde(deserialize_with = "read_digest")]
    subscription: String,
}

fn read_digest<'de, D: serde::Deserializer<'de>>(
    input: D,
) -> std::result::Result<String, D::Error> {
    let value = String::deserialize(input)?;
    if value.len() == 64
        && value
            .bytes()
            .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase())
    {
        Ok(value)
    } else {
        Err(serde::de::Error::custom("Invalid Claude authority digest"))
    }
}

fn unavailable() -> Error {
    Error::new(
        4,
        "JOB_ROUTE_UNAVAILABLE",
        "Check the signed Claude Code 2.1.358 executable, private CLI profile and empty local Git project.",
    )
}

fn denied() -> Error {
    Error::new(
        3,
        "JOB_ACCOUNT_REQUIRED",
        "Verify the selected Claude CLI login, subscription and prior trust of this exact project.",
    )
}

fn unverified() -> Error {
    Error::new(
        4,
        "JOB_CLAUDE_UNVERIFIED",
        "The Claude CLI session could not be verified. Inspect the original process before continuing.",
    )
}

fn user(req: &Request) -> Result<User> {
    let uid = Uid::current();
    if !cfg!(target_os = "macos") || uid != Uid::effective() || uid.is_root() {
        return Err(unavailable());
    }
    let user = User::from_uid(uid).ok().flatten().ok_or_else(unavailable)?;
    // An isolated TH HOME cannot locate the user's login Keychain. Resolve
    // HOME independently and never select the everyday Claude profile.
    if req.profile.starts_with(user.dir.join(".claude"))
        || !metadata::owned(&user.dir).is_ok_and(|m| m.is_dir())
    {
        return Err(unavailable());
    }
    Ok(user)
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Login {
    account_uuid: String,
    organization_uuid: String,
    email_address: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Project {
    has_trust_dialog_accepted: Option<bool>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Config {
    oauth_account: Login,
    projects: BTreeMap<String, Project>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Status {
    logged_in: bool,
    auth_method: String,
    api_provider: String,
    email: String,
    account_uuid: Option<String>,
    org_id: String,
    subscription_type: String,
    config_directory: PathBuf,
    projects_directory: PathBuf,
}

struct Profile {
    login: Login,
    binding: String,
}

impl Profile {
    fn key(&self) -> String {
        metadata::account_key(
            &Path::new(&self.login.account_uuid).join(&self.login.organization_uuid),
        )
    }

    fn authority(&self, profile: &Path, status: &Status, executable: String) -> Result<Authority> {
        if !status.logged_in
            || status.auth_method != "claude.ai"
            || status.api_provider != "firstParty"
            || !matches!(status.subscription_type.as_str(), "max" | "pro")
            || status.email != self.login.email_address
            || status
                .account_uuid
                .as_ref()
                .is_some_and(|uuid| uuid != &self.login.account_uuid)
            || status.org_id != self.login.organization_uuid
            || status.config_directory.as_os_str() != profile.as_os_str()
            || status.projects_directory.as_os_str() != profile.join("projects").as_os_str()
        {
            return Err(denied());
        }
        Ok(Authority {
            account_key: self.key(),
            binding: self.binding.clone(),
            executable,
            subscription: digest(status.subscription_type.as_bytes()),
        })
    }
}

fn exists(path: &Path) -> Result<bool> {
    match path.symlink_metadata() {
        Ok(_) => Ok(true),
        Err(err) if err.kind() == ErrorKind::NotFound => Ok(false),
        Err(_) => Err(unavailable()),
    }
}

fn open(path: &Path, expected: &fs::Metadata) -> Result<fs::File> {
    let flags = rustix::fs::OFlags::NOFOLLOW | rustix::fs::OFlags::NONBLOCK;
    let file = fs::OpenOptions::new()
        .read(true)
        .custom_flags(flags.bits().cast_signed())
        .open(path)
        .map_err(|_| unavailable())?;
    let actual = file.metadata().map_err(|_| unavailable())?;
    if !actual.is_file() || actual.ino() != expected.ino() || actual.dev() != expected.dev() {
        return Err(unavailable());
    }
    Ok(file)
}

// Only the inert config created by git init is in scope. Reject remotes,
// includes and credential helpers before invoking even auth status.
fn git(project: &Path) -> Result<()> {
    use io::Read;
    let mut entries = project.read_dir().map_err(|_| unavailable())?;
    if entries
        .next()
        .and_then(io::Result::ok)
        .is_none_or(|e| e.file_name() != ".git")
        || entries.next().is_some()
    {
        return Err(unavailable());
    }
    let dir = project.join(".git");
    if !metadata::owned(&dir).is_ok_and(|m| m.is_dir())
        || exists(&dir.join("commondir"))?
        || exists(&dir.join("config.worktree"))?
        || exists(&dir.join("packed-refs"))?
        || exists(&dir.join("logs"))?
        || exists(&dir.join("index"))?
        || !metadata::owned(&dir.join("HEAD")).is_ok_and(|m| m.is_file() && m.nlink() == 1)
    {
        return Err(unavailable());
    }
    let path = dir.join("config");
    let stat = metadata::owned(&path).map_err(|_| unavailable())?;
    if !stat.is_file() || stat.nlink() != 1 || stat.len() > 4096 {
        return Err(unavailable());
    }
    let mut data = String::new();
    open(&path, &stat)?
        .take(4097)
        .read_to_string(&mut data)
        .map_err(|_| unavailable())?;
    let mut lines = data.lines().map(str::trim).filter(|l| !l.is_empty());
    if data.len() > 4096
        || lines.next() != Some("[core]")
        || !lines.all(|line| {
            line.split_once('=').is_some_and(|(k, v)| {
                matches!(
                    (k.trim(), v.trim()),
                    ("repositoryformatversion", "0")
                        | ("bare", "false")
                        | (
                            "filemode"
                                | "logallrefupdates"
                                | "ignorecase"
                                | "precomposeunicode"
                                | "symlinks",
                            "true" | "false"
                        )
                )
            })
        })
    {
        return Err(unavailable());
    }
    Ok(())
}

fn slug(project: &Path) -> Result<String> {
    let cwd = project.to_str().ok_or_else(unavailable)?;
    // Stay below Claude's hashed-name boundary. Avoid Unicode normalization
    // ambiguity and the colon separator in GIT_CEILING_DIRECTORIES.
    if !cwd.is_ascii() || cwd.len() > 200 || cwd.contains(char::is_control) || cwd.contains(':') {
        return Err(unavailable());
    }
    Ok(cwd
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect())
}

fn executable(path: &Path) -> Result<fs::Metadata> {
    let stat = path.symlink_metadata().map_err(|_| unavailable())?;
    if !stat.is_file()
        || !path.is_absolute()
        || path.canonicalize().map_err(|_| unavailable())?.as_os_str() != path.as_os_str()
        || ![0, Uid::effective().as_raw()].contains(&stat.uid())
        || stat.mode() & 0o6022 != 0
        || stat.mode() & 0o111 == 0
    {
        return Err(unavailable());
    }
    Ok(stat)
}

fn profile(req: &Request, project: &Path) -> Result<Profile> {
    let dir = &req.profile;
    if !req.remote_control.as_ref().is_some_and(|options| {
        options.project.as_os_str() == project.as_os_str() && options.valid(req)
    }) || project.starts_with(dir)
        || dir.starts_with(project)
    {
        return Err(unavailable());
    }
    let name = slug(project)?;
    let binary = executable(&req.binary)?;
    metadata::private_dir(dir).map_err(|_| unavailable())?;
    metadata::private_dir(project).map_err(|_| unavailable())?;
    git(project)?;
    let sessions = dir.join("sessions");
    if exists(&sessions)? {
        metadata::private_dir(&sessions).map_err(|_| unavailable())?;
    }
    history_folder(dir, &name)?;
    let settings = dir.join("settings.json");
    if exists(&settings)? {
        // First use can write a theme. Do not inherit credential, environment
        // or tool overrides from user settings during a metadata check.
        let settings: BTreeMap<String, String> =
            metadata::read(&settings, true).map_err(|_| unavailable())?;
        if settings.keys().any(|k| k != "theme") {
            return Err(unavailable());
        }
    }
    if exists(&dir.join("settings.local.json"))? {
        return Err(unavailable());
    }
    let config: Config = metadata::read(&dir.join(".claude.json"), false).map_err(|_| denied())?;
    let login = config.oauth_account;
    if !valid_id(&login.account_uuid)
        || !valid_id(&login.organization_uuid)
        || login.email_address.trim().is_empty()
        || config
            .projects
            .get(project.to_str().ok_or_else(unavailable)?)
            .is_none_or(|p| p.has_trust_dialog_accepted != Some(true))
        || config.projects.keys().any(|p| {
            Path::new(p).as_os_str() != project.as_os_str()
                && slug(Path::new(p)).is_ok_and(|other| other.eq_ignore_ascii_case(&name))
        })
    {
        return Err(denied());
    }
    let identity = |path: &Path| -> Result<_> {
        let m = metadata::owned(path).map_err(|_| unavailable())?;
        Ok((m.dev(), m.ino()))
    };
    let binding = digest(&serde_json::to_vec(&(
        &login.email_address,
        dir,
        identity(dir)?,
        project,
        identity(project)?,
        &req.binary,
        binary.dev(),
        binary.ino(),
        binary.len(),
        binary.ctime(),
        binary.ctime_nsec(),
    ))?);
    Ok(Profile { login, binding })
}

fn base(req: &Request, project: &Path, home: &Path, name: &str) -> Result<Command> {
    let mut cmd = Command::new(&req.binary);
    cmd.env_clear()
        .current_dir(project)
        .env("HOME", home)
        .env("USER", name)
        .env("LOGNAME", name)
        .env("CLAUDE_CONFIG_DIR", &req.profile)
        .env("TMPDIR", &req.profile)
        .env("CLAUDE_CODE_TMPDIR", &req.profile)
        .env("PATH", "/usr/bin:/bin:/usr/sbin:/sbin")
        .env("LANG", "en_US.UTF-8")
        .env("TERM", "xterm-256color")
        .env("BROWSER", "/usr/bin/false")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_COUNT", "1")
        .env("GIT_CONFIG_KEY_0", "core.hooksPath")
        .env("GIT_CONFIG_VALUE_0", "/dev/null")
        .env("GIT_OPTIONAL_LOCKS", "0")
        .env("GIT_TERMINAL_PROMPT", "0")
        .env(
            "GIT_CEILING_DIRECTORIES",
            project.parent().ok_or_else(unavailable)?,
        )
        .env("DISABLE_TELEMETRY", "1")
        .env("DISABLE_ERROR_REPORTING", "1")
        .env("DISABLE_AUTOUPDATER", "1")
        .env("CLAUDE_CODE_DISABLE_TERMINAL_TITLE", "1")
        .env("CLAUDE_CODE_DISABLE_AUTO_MEMORY", "1")
        .env("CLAUDE_CODE_DISABLE_BG_EXIT_HANDOFF", "1")
        .env("NO_COLOR", "1");
    Ok(cmd)
}

fn capture(cmd: &mut Command, until: Instant) -> Result<Vec<u8>> {
    const LIMIT: u64 = 64 * 1024;
    let seconds = until.saturating_duration_since(Instant::now()).as_secs();
    if seconds == 0 {
        return Err(unavailable());
    }
    let output = crate::runtime::output(cmd.stdin(Stdio::null()), seconds, LIMIT + 1)
        .map_err(|_| unavailable())?;
    if !output.status.success() || output.stdout.len() as u64 > LIMIT {
        return Err(unavailable());
    }
    Ok(output.stdout)
}

pub(in crate::job) fn probe(req: &Request, project: &Path) -> Result<Authority> {
    let user = user(req)?;
    let until = Instant::now() + Duration::from_secs(req.timeout.min(30));
    let before = profile(req, project)?;
    let mut file = open(&req.binary, &executable(&req.binary)?)?;
    capture(
        Command::new("/usr/bin/codesign")
            .env_clear()
            .args(["--verify", "--strict", SIGNATURE])
            .arg(&req.binary),
        until,
    )?;
    let mut hash = Sha256::new();
    io::copy(&mut file, &mut hash).map_err(|_| unavailable())?;
    let check = |args: &[&str]| {
        capture(
            base(req, project, &user.dir, &user.name)?
                .env("CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC", "1")
                .args(args),
            until,
        )
    };
    if check(&["--version"])?.trim_ascii() != b"2.1.358 (Claude Code)" {
        return Err(unavailable());
    }
    let bytes = check(&["auth", "status", "--json"]).map_err(|_| denied())?;
    let status: Status = serde_json::from_slice(&bytes).map_err(|_| denied())?;
    let after = profile(req, project)?;
    if before.key() != after.key() || before.binding != after.binding {
        return Err(denied());
    }
    after.authority(&req.profile, &status, format!("{:x}", hash.finalize()))
}

fn interactive(
    req: &Request,
    project: &Path,
    session: &str,
    title: &str,
    home: &Path,
    name: &str,
) -> Result<Command> {
    if !valid_id(session)
        || !title.strip_prefix("TH-RC-").is_some_and(|s| {
            s.len() == 12
                && s.bytes()
                    .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        })
    {
        return Err(unavailable());
    }
    // Only this interactive session opts in to synchronization. Disabling
    // nonessential traffic here would suppress the requested connection.
    let mut cmd = base(req, project, home, name)?;
    cmd.args([
        "--name",
        title,
        "--session-id",
        session,
        "--remote-control",
        title,
        "--restricted",
        "--safe-mode",
        "--tools",
        "",
        "--strict-mcp-config",
        "--disallowedTools",
        "mcp__*",
        "--disable-slash-commands",
        "--no-chrome",
        "--permission-mode",
        "dontAsk",
    ]);
    Ok(cmd)
}

pub(super) fn command(
    req: &Request,
    project: &Path,
    session: &str,
    title: &str,
) -> Result<Command> {
    let user = user(req)?;
    profile(req, project)?;
    interactive(req, project, session, title, &user.dir, &user.name)
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Descriptor {
    pid: u32,
    session_id: String,
    cwd: PathBuf,
    version: String,
    entrypoint: String,
    status: String,
    bridge_session_id: String,
    name: String,
    #[serde(default)]
    is_sidechain: bool,
}

// The supervisor retains the child handle. Do not scan other descriptors
// or launch another CLI to check a live process.
pub(super) fn verify_live(
    req: &Request,
    project: &Path,
    session: &str,
    pid: u32,
    expected: &Authority,
    remote_digest: &str,
) -> Result<String> {
    let current = profile(req, project)?;
    if !valid_id(session)
        || pid <= 1
        || current.key() != expected.account_key
        || current.binding != expected.binding
    {
        return Err(unverified());
    }
    let dir = req.profile.join("sessions");
    metadata::private_dir(&dir).map_err(|_| unverified())?;
    let desc: Descriptor =
        metadata::read(&dir.join(format!("{pid}.json")), true).map_err(|_| unverified())?;
    if desc.pid != pid
        || digest(desc.bridge_session_id.as_bytes()) != remote_digest
        || desc.name != super::title(session)
        || desc.session_id != session
        || desc.cwd.as_os_str() != project.as_os_str()
        || desc.is_sidechain
        || desc.version != VERSION
        || desc.entrypoint != "cli"
        || !matches!(
            desc.status.as_str(),
            "idle" | "busy" | "waiting" | "blocked"
        )
    {
        return Err(unverified());
    }
    Ok(desc.status)
}

fn history_folder(dir: &Path, slug: &str) -> Result<PathBuf> {
    let root = dir.join("projects");
    let folder = root.join(slug);
    // Before the first turn the native CLI may not have created the store.
    // Reject a dangling link just as strictly as an existing redirect.
    if exists(&root)? {
        metadata::private_dir(&root).map_err(|_| unverified())?;
    }
    if exists(&folder)? && !metadata::owned(&folder).is_ok_and(|m| m.is_dir()) {
        return Err(unverified());
    }
    Ok(folder)
}

pub(super) fn transcript(req: &Request, project: &Path, session: &str) -> Result<PathBuf> {
    if !valid_id(session) {
        return Err(unverified());
    }
    metadata::private_dir(project).map_err(|_| unverified())?;
    metadata::private_dir(&req.profile).map_err(|_| unverified())?;
    let folder = history_folder(&req.profile, &slug(project)?)?;
    let file = folder.join(format!("{session}.jsonl"));
    if exists(&file)?
        && !metadata::owned(&file)
            .is_ok_and(|m| m.is_file() && m.nlink() == 1 && m.mode() & 0o777 == 0o600)
    {
        return Err(unverified());
    }
    Ok(file)
}

#[cfg(test)]
mod tests;
