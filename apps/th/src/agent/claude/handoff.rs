//! Attended, local transfer of a stopped CLI text session. The only input
//! sent to the Desktop launcher is its original session UUID.
mod binding;
mod launcher;
mod route;
mod transcript;

use super::metadata;
use crate::{Error, Result, daemon, workspace};
use binding::Target;
use clap::ArgMatches;
use route::Route;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    fs::OpenOptions,
    io::Read,
    os::unix::fs::{MetadataExt, OpenOptionsExt},
    path::{Path, PathBuf},
    process::{Command, Stdio},
};

fn invalid() -> Error {
    Error::new(
        4,
        "CLAUDE_HISTORY_UNVERIFIED",
        "Check the exact original project, completed text history, session UUID and private history location. Keep both profiles intact.",
    )
}
fn account_required() -> Error {
    Error::new(
        3,
        "CLAUDE_HANDOFF_ACCOUNT_REQUIRED",
        "Check the signed-in CLI profile and Desktop account and organization. Use the original login.",
    )
}
fn unprepared() -> Error {
    Error::new(
        4,
        "CLAUDE_HANDOFF_REQUIRED",
        "No matching local receipt. Use --open for an existing shared history or --prepare before the first turn in a new isolated project. No history is imported.",
    )
}

const MAX_HISTORY: u64 = 16 * 1024 * 1024;

#[derive(Serialize, Deserialize, Debug, PartialEq)]
#[serde(deny_unknown_fields)]
struct Prefix {
    device: u64,
    inode: u64,
    length: usize,
    sha256: [u8; 32],
}

impl Prefix {
    fn read(path: &Path, pin: Option<&Self>) -> Result<(Self, Vec<u8>)> {
        let flags = rustix::fs::OFlags::NOFOLLOW | rustix::fs::OFlags::NONBLOCK;
        let file = OpenOptions::new()
            .read(true)
            .custom_flags(flags.bits().cast_signed())
            .open(path)
            .map_err(|_| invalid())?;
        let meta = file.metadata().map_err(|_| invalid())?;
        if !meta.is_file()
            || meta.nlink() != 1
            || meta.uid() != rustix::process::geteuid().as_raw()
            || meta.mode() & 0o777 != 0o600
            || meta.len() == 0
            || meta.len() > MAX_HISTORY
        {
            return Err(invalid());
        }
        let mut bytes = vec![];
        file.take(MAX_HISTORY + 1)
            .read_to_end(&mut bytes)
            .map_err(|_| invalid())?;
        let after = metadata::owned(path).map_err(|_| invalid())?;
        let length = pin.map_or(bytes.len(), |p| p.length);
        let observed = Self {
            device: meta.dev(),
            inode: meta.ino(),
            length,
            sha256: Sha256::digest(bytes.get(..length).ok_or_else(invalid)?).into(),
        };
        if length == 0
            || bytes.len() as u64 != meta.len()
            || meta.dev() != after.dev()
            || meta.ino() != after.ino()
            || meta.len() != after.len()
            || meta.ctime() != after.ctime()
            || meta.ctime_nsec() != after.ctime_nsec()
            || pin.is_some_and(|prior| prior != &observed)
        {
            return Err(invalid());
        }
        Ok((observed, bytes))
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Receipt {
    session: String,
    account_key: String,
    route: Route,
    // Durable before starting the launcher. Even an ambiguous exit consumes
    // that attempt. A later --open reconciles instead of starting it again.
    original: Option<Prefix>,
    released: bool,
}

fn report(state: &str, scoped: bool, original: bool, next: &str) -> Value {
    json!({"desktop":"Claude Desktop Code","state":state,
        "history":if scoped {"dedicated_project"}else{"native"},
        "original_verified":original,"desktop_bound":matches!(state,"desktop_bound"|"continued"),
        "continuation_verified":state=="continued","next_action":next})
}

fn observation(scoped: bool, bound: bool, continued: bool) -> Value {
    let (state, next) = match (bound, continued) {
        (true, true) => (
            "continued",
            "The original has a completed Desktop reply. The input does not identify a human operator.",
        ),
        (true, false) => (
            "desktop_bound",
            "Check the original in Desktop Code. Continue there and run --verify again after a reply.",
        ),
        (false, _) => (
            "unconfirmed",
            "Check the original in Desktop Code and any pending approvals. Run --verify without relaunching.",
        ),
    };
    report(state, scoped, true, next)
}

fn no_open_file(path: &Path) -> Result<()> {
    let mut command = Command::new("/usr/sbin/lsof");
    command
        .env_clear()
        .stdin(Stdio::null())
        .args(["-nP", "-t", "--"])
        .arg(path);
    let r = crate::runtime::output(&mut command, 5, 4096).map_err(|_| invalid())?;
    if r.status.code() != Some(1) || !r.stdout.is_empty() || !r.stderr.is_empty() {
        return Err(Error::new(
            4,
            "CLAUDE_HANDOFF_WRITER",
            "Close the original writer and verify that the history file is idle.",
        ));
    }
    Ok(())
}

impl Target<'_> {
    fn verify(&self, route: &Route, file: &Path, pin: &Prefix) -> Result<Value> {
        let desktop = self.home.join(".claude");
        let scoped = self.profile != desktop;
        let (_, continued) = self.inspect(file, Some(pin))?;
        let bound = self.desktop()?;
        route.check(self.profile, &desktop, self.project, self.session)?;
        if !bound && self.recorded()? {
            return Ok(report(
                "history_found",
                scoped,
                true,
                "Desktop has the original history. No live Code process was verified. Check existing inputs and replies there before continuing.",
            ));
        }
        Ok(observation(scoped, bound, continued))
    }
    fn key(&self) -> String {
        metadata::account_key(&Path::new(self.account).join(self.organization))
    }
    fn inspect(&self, file: &Path, pin: Option<&Prefix>) -> Result<(Prefix, bool)> {
        let (p, bytes) = Prefix::read(file, pin)?;
        let continued = transcript::inspect(
            &bytes,
            self.project,
            self.session,
            self.account,
            self.organization,
            pin.map(|p| p.length),
        )?;
        Ok((p, continued))
    }
}

pub(in crate::agent) fn readiness() -> Result<()> {
    launcher::os_user()?;
    Err(Error::new(
        4,
        "CLAUDE_HANDOFF_TARGET_REQUIRED",
        "Select the original project and session to verify readiness.",
    ))
}

impl Receipt {
    fn save(&self, path: &Path) -> Result<()> {
        workspace::write(path, &serde_json::to_vec(self)?)
    }
}
impl Target<'_> {
    pub(super) fn ensure_new(&self) -> Result<()> {
        if self.recorded()? {
            return Err(Error::new(
                4,
                "CLAUDE_HANDOFF_RECORDED",
                "Desktop already has this session. Check the original in Desktop before continuing.",
            ));
        }
        Ok(())
    }
}

fn load_or_prepare(
    m: &ArgMatches,
    target: &Target<'_>,
    desktop: &Path,
    owner: &launcher::Login,
    path: &Path,
) -> Result<Receipt> {
    let prior = if daemon::private_file(path)? {
        let r: Receipt = metadata::read(path, false).map_err(|_| invalid())?;
        if r.session != target.session || r.account_key != target.key() {
            return Err(invalid());
        }
        if !r.route.pending() {
            return Ok(r);
        }
        if !m.get_flag("prepare") {
            return Err(route::incomplete());
        }
        Some(r)
    } else {
        None
    };
    let profile = target.profile;
    let project = target.project;
    let initialize = |route| Receipt {
        session: target.session.to_owned(),
        account_key: target.key(),
        route,
        original: None,
        released: false,
    };
    if !m.get_flag("prepare") {
        if profile != desktop || !m.get_flag("open") || m.get_flag("retry") {
            return Err(unprepared());
        }
        return Ok(initialize(route::direct(desktop, project)?));
    }
    target.ensure_new()?;
    launcher::Launcher::checked(launcher::os_user()?, m.get_one("binary"), profile, owner)?;
    target.idle()?;
    let mut r = if let Some(r) = prior {
        r
    } else {
        let r = initialize(route::reserve(profile, desktop, project)?);
        r.save(path)?;
        r
    };
    target.idle()?;
    r.route.connect(profile, desktop, project)?;
    r.save(path).map_err(|_| route::incomplete())?;
    Ok(r)
}

fn retry_check(pin: &Prefix, file: &Path) -> Result<()> {
    if &Prefix::read(file, None)?.0 != pin {
        return Err(invalid());
    }
    Ok(())
}

fn release(target: &Target<'_>, file: &Path, receipt: &Receipt, desktop: &Path) -> Result<()> {
    target.idle()?;
    if file.try_exists()? {
        no_open_file(file)?;
        if let Some(pin) = &receipt.original {
            Prefix::read(file, Some(pin))?;
        }
    } else if receipt.original.is_some() {
        return Err(invalid());
    }
    target.idle()?;
    receipt
        .route
        .release(target.profile, desktop, target.project, target.session)
}

pub(in crate::agent) fn execute(m: &ArgMatches) -> Result<Value> {
    let user = launcher::os_user()?;
    let home = user.dir.clone();
    let desktop = home.join(".claude");
    let profile = m
        .get_one::<String>("profile")
        .map_or_else(|| desktop.clone(), PathBuf::from);
    let project = match m.get_one::<String>("project") {
        Some(dir) => PathBuf::from(dir),
        None => std::env::current_dir()?,
    };
    let session = m.get_one::<String>("session").ok_or_else(invalid)?;
    let scoped = profile.as_os_str() != desktop.as_os_str();
    if !th_mailbox::valid_id(session)
        || !project.is_absolute()
        || !profile.is_absolute()
        || !scoped && (m.get_flag("prepare") || m.get_flag("release"))
    {
        return Err(invalid());
    }
    let owner = launcher::account(&home.join(".claude.json"))?;
    let target = Target {
        home: &home,
        profile: &profile,
        project: &project,
        session,
        account: &owner.account_uuid,
        organization: &owner.organization_uuid,
    };
    let create = m.get_flag("prepare") || m.get_flag("open");
    let dir = daemon::private_dir("handoffs", create)?;
    if !dir.exists() {
        return Err(unprepared());
    }
    let _lock = daemon::guard(&dir.join("handoff.lock"))?;
    let path = dir.join(format!("{session}.json"));
    let mut receipt = load_or_prepare(m, &target, &desktop, &owner, &path)?;
    if receipt.released {
        return Err(Error::new(
            4,
            "CLAUDE_HANDOFF_RELEASED",
            "This handoff has ended. The native history was kept. Check Desktop Code.",
        ));
    }
    let check = |r: &Route| r.check(&profile, &desktop, &project, session);
    let file = check(&receipt.route)?;
    if m.get_flag("release") {
        release(&target, &file, &receipt, &desktop)?;
        receipt.released = true;
        receipt.save(&path)?;
        return Ok(report(
            "released",
            true,
            receipt.original.is_some(),
            "Only the private CLI link was removed. Desktop history remains in place.",
        ));
    }
    if m.get_flag("retry") {
        let pin = receipt.original.as_ref().ok_or_else(unprepared)?;
        retry_check(pin, &file)?;
    } else if let Some(pin) = &receipt.original {
        return target.verify(&receipt.route, &file, pin);
    }
    if !m.get_flag("open") {
        return Ok(prepared());
    }
    target.ensure_new()?;
    let launcher = launcher::Launcher::checked(user, m.get_one("binary"), &profile, &owner)?;
    target.idle()?;
    let (pin, _) = target.inspect(&file, None)?;
    no_open_file(&file)?;
    target.idle()?;
    check(&receipt.route)?;
    let (current, _) = Prefix::read(&file, None)?;
    if pin != current || receipt.original.as_ref().is_some_and(|v| v != &pin) {
        return Err(invalid());
    }
    target.ensure_new()?;
    receipt.original = Some(pin);
    receipt.save(&path)?;
    launcher.open(&project, session)?;
    Ok(report(
        "requested",
        scoped,
        true,
        "Check Desktop Code and run --verify with the same project and UUID. This request alone does not prove a transfer.",
    ))
}
fn prepared() -> Value {
    report(
        "prepared",
        true,
        false,
        "The project route is prepared. Check any existing CLI work first. Use this profile and --session-id UUID only for the first launch. Stop the writer before --open.",
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{fs, os::unix::fs::PermissionsExt};
    #[test]
    fn only_appends_to_the_same_private_file_keep_the_proof() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().canonicalize().unwrap().join("chosen.jsonl");
        let original = b"first\n";
        let write = |data: &[u8]| {
            fs::write(&file, data).unwrap();
            fs::set_permissions(&file, fs::Permissions::from_mode(0o600)).unwrap();
        };
        write(original);
        let (pin, _) = Prefix::read(&file, None).unwrap();
        assert!(retry_check(&pin, &file).is_ok());
        write(b"first\nsecond\n");
        assert!(retry_check(&pin, &file).is_err());
        assert_eq!(Prefix::read(&file, Some(&pin)).unwrap().0, pin);
        for bytes in [b"other\n".as_slice(), b"first", b""] {
            write(bytes);
            assert!(Prefix::read(&file, Some(&pin)).is_err());
        }
        fs::rename(&file, dir.path().join("prior")).unwrap();
        write(original);
        assert!(Prefix::read(&file, Some(&pin)).is_err());
    }
    #[test]
    fn continuation_needs_a_live_matching_session() {
        for (bound, continued, state) in [
            (false, false, "unconfirmed"),
            (false, true, "unconfirmed"),
            (true, false, "desktop_bound"),
            (true, true, "continued"),
        ] {
            let v = observation(false, bound, continued);
            assert_eq!(v["state"], state);
            assert_eq!(v["continuation_verified"], bound && continued);
        }
    }
}
