//! Correlate a live Desktop Code process and its own MCP child. Environment
//! hints, tool arguments and the foreground window never select a session.
use crate::{
    Result,
    agent::{
        ancestry::{parent, run},
        directory::project,
        endpoint::Host,
        store::{Binding, denied},
    },
};
use nix::unistd::{Uid, User};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use sha2::{Digest, Sha256};
use std::{
    env,
    fs::{self, Metadata, OpenOptions},
    io::{ErrorKind, Read},
    os::unix::fs::{FileTypeExt, MetadataExt, OpenOptionsExt},
    path::{Path, PathBuf},
    process::{self, Command},
    time::{Duration, Instant},
};
use th_mailbox::valid_id;

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(in crate::agent) struct Desktop {
    pub code: u32,
    pub mcp: u32,
    #[serde(rename = "desktop")]
    pub app: u32,
    pub host_session: String,
    pub proc_start: String,
    pub processes: [u8; 32],
    pub socket_dev: u64,
    pub socket_ino: u64,
}

pub(in crate::agent) struct Live {
    pub socket: PathBuf,
    pub transcript: PathBuf,
    pub status: String,
    pub interrupted: bool,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct CodeRecord {
    pub(super) pid: u32,
    version: String,
    entrypoint: String,
    kind: String,
    pub(super) proc_start: String,
    peer_protocol: u32,
    pub(super) session_id: String,
    pub(super) host_session_id: String,
    pub(super) cwd: PathBuf,
    messaging_socket_path: PathBuf,
    status: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Conversation {
    session_id: String,
    cli_session_id: String,
    cwd: PathBuf,
    is_archived: bool,
    interrupted_awaiting_person: Option<bool>,
}

fn check(ok: bool) -> Result<()> {
    if !ok {
        return Err(denied());
    }
    Ok(())
}

fn lineage(
    mcp: u32,
    code: u32,
    mut lookup: impl FnMut(u32) -> Result<(u32, PathBuf)>,
) -> Result<[u32; 4]> {
    check(mcp > 1 && code > 1 && mcp != code)?;
    let (parent_pid, server) = lookup(mcp)?;
    check(parent_pid == code && server.is_absolute())?;
    let [_, helper, desktop] = desktop_lineage(code, lookup)?;
    check(helper != mcp && desktop != mcp)?;
    Ok([mcp, code, helper, desktop])
}

pub(super) fn desktop_lineage(
    code: u32,
    mut lookup: impl FnMut(u32) -> Result<(u32, PathBuf)>,
) -> Result<[u32; 3]> {
    check(code > 1)?;
    let (helper, cli) = lookup(code)?;
    check(
        helper > 1
            && helper != code
            && cli.is_absolute()
            && cli.ends_with("claude.app/Contents/MacOS/claude"),
    )?;
    let (desktop, disclaimer) = lookup(helper)?;
    check(
        desktop > 1
            && ![code, helper].contains(&desktop)
            && disclaimer.is_absolute()
            && disclaimer.ends_with("Claude.app/Contents/Helpers/disclaimer"),
    )?;
    let (_, app) = lookup(desktop)?;
    check(
        app == disclaimer
            .ancestors()
            .nth(2)
            .ok_or_else(denied)?
            .join("MacOS/Claude"),
    )?;
    Ok([code, helper, desktop])
}

pub(super) fn signed(pid: u32, identifier: &str, until: Instant) -> Result<()> {
    let requirement = format!(
        r#"-R=anchor apple generic and identifier "{identifier}" and certificate leaf[subject.OU] = "Q6L2SF6YDW""#
    );
    run(
        Command::new("/usr/bin/codesign").env_clear().args([
            "--verify",
            "--strict",
            &requirement,
            &pid.to_string(),
        ]),
        until,
        4096,
    )?;
    Ok(())
}

// Pin all start times across signature and file checks. The Code
// session records UTC even when the desktop runs in a different timezone.
pub(super) fn snapshot<const N: usize>(
    ids: [u32; N],
    until: Instant,
) -> Result<([u8; 32], String)> {
    let out = run(
        Command::new("/bin/ps")
            .env_clear()
            .env("TZ", "UTC")
            .env("LC_ALL", "C")
            .args([
                "-ww",
                "-p",
                &ids.map(|v| v.to_string()).join(","),
                "-o",
                "pid=,ppid=,uid=,lstart=,comm=",
            ]),
        until,
        16384,
    )?;
    let rows = std::str::from_utf8(&out.stdout).map_err(|_| denied())?;
    fingerprint(ids, rows, Uid::effective().as_raw())
}

fn fingerprint<const N: usize>(ids: [u32; N], rows: &str, uid: u32) -> Result<([u8; 32], String)> {
    check(rows.lines().count() == ids.len())?;
    let mut hash = Sha256::new();
    let mut code_start = String::new();
    for (i, pid) in ids.iter().enumerate() {
        let row = rows
            .lines()
            .find(|s| {
                s.split_whitespace()
                    .next()
                    .and_then(|p| p.parse::<u32>().ok())
                    == Some(*pid)
            })
            .ok_or_else(denied)?;
        let mut fields = row.split_whitespace().skip(1);
        let ppid: u32 = fields
            .next()
            .ok_or_else(denied)?
            .parse()
            .map_err(|_| denied())?;
        check(
            ids.get(i + 1).is_none_or(|p| ppid == *p)
                && fields.next().and_then(|u| u.parse::<u32>().ok()) == Some(uid),
        )?;
        let start = fields.by_ref().take(5).collect::<Vec<_>>();
        check(start.len() == 5 && fields.next().is_some_and(|exe| exe.starts_with('/')))?;
        if i + 3 == N {
            code_start = start.join(" ");
        }
        hash.update(row.as_bytes());
        hash.update([0]);
    }
    Ok((hash.finalize().into(), code_start))
}

pub(crate) fn owned(path: &Path) -> Result<Metadata> {
    let meta = path.symlink_metadata().map_err(|_| denied())?;
    check(
        meta.uid() == Uid::effective().as_raw()
            && meta.mode() & 0o022 == 0
            && path.is_absolute()
            && path
                .canonicalize()
                .is_ok_and(|p| p.as_os_str() == path.as_os_str()),
    )?;
    Ok(meta)
}
pub(crate) fn private_dir(path: &Path) -> Result<()> {
    let meta = owned(path)?;
    check(meta.is_dir() && meta.mode() & 0o777 == 0o700)
}

fn regular(meta: &Metadata, session: bool) -> Result<()> {
    check(
        meta.is_file()
            && meta.nlink() == 1
            && meta.uid() == Uid::effective().as_raw()
            && (meta.mode() & 0o777 == 0o600 || session && meta.mode() & 0o777 == 0o644),
    )
}

pub(crate) fn read<T: DeserializeOwned>(path: &Path, session: bool) -> Result<T> {
    const LIMIT: u64 = 1024 * 1024;
    let expected = owned(path)?;
    regular(&expected, session)?;
    let flags = rustix::fs::OFlags::NOFOLLOW | rustix::fs::OFlags::NONBLOCK;
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(flags.bits().cast_signed())
        .open(path)
        .map_err(|_| denied())?;
    let meta = file.metadata().map_err(|_| denied())?;
    regular(&meta, session)?;
    check(meta.dev() == expected.dev() && meta.ino() == expected.ino() && meta.len() <= LIMIT)?;
    let mut data = Vec::new();
    file.take(LIMIT + 1)
        .read_to_end(&mut data)
        .map_err(|_| denied())?;
    check(data.len() as u64 <= LIMIT)?;
    serde_json::from_slice(&data).map_err(|_| denied())
}

// Only stat the selected filename in each account scope. Never open other
// conversations, including when the selected ID occurs under multiple logins.
fn scopes(path: &Path, budget: &mut usize) -> Result<Vec<PathBuf>> {
    private_dir(path)?;
    let mut dirs = Vec::new();
    for entry in fs::read_dir(path).map_err(|_| denied())? {
        *budget = budget.checked_sub(1).ok_or_else(denied)?;
        let entry = entry.map_err(|_| denied())?;
        if entry.file_name().to_str().is_some_and(valid_id) {
            private_dir(&entry.path())?;
            dirs.push(entry.path());
        }
    }
    Ok(dirs)
}

pub(super) fn conversation(root: &Path, s: &CodeRecord) -> Result<(String, bool)> {
    conversation_at(root, &s.host_session_id, &s.session_id, &s.cwd, None)?.ok_or_else(denied)
}

pub(super) fn conversation_at(
    root: &Path,
    host: &str,
    session: &str,
    project: &Path,
    expected_scope: Option<&Path>,
) -> Result<Option<(String, bool)>> {
    check(host.strip_prefix("local_").is_some_and(valid_id) && valid_id(session))?;
    let mut found = None;
    let mut budget = 1024;
    for user in scopes(root, &mut budget)? {
        for org in scopes(&user, &mut budget)? {
            let path = org.join(format!("{host}.json"));
            match path.symlink_metadata() {
                Err(e) if e.kind() == ErrorKind::NotFound => {}
                Ok(_) if found.is_none() => found = Some(path),
                _ => return Err(denied()),
            }
        }
    }
    let Some(path) = found else {
        return Ok(None);
    };
    if let Some(expected) = expected_scope {
        check(path.parent() == Some(root.join(expected).as_path()))?;
    }
    let c: Conversation = read(&path, false)?;
    check(
        !c.is_archived
            && c.session_id == host
            && c.cli_session_id == session
            && c.cwd.as_os_str() == project.as_os_str(),
    )?;
    let scope = path
        .parent()
        .ok_or_else(denied)?
        .strip_prefix(root)
        .map_err(|_| denied())?;
    Ok(Some((
        account_key(scope),
        c.interrupted_awaiting_person.unwrap_or_default(),
    )))
}

pub(crate) fn account_key(scope: &Path) -> String {
    let key = Sha256::new()
        .chain_update(b"th/claude/account/1:")
        .chain_update(scope.as_os_str().as_encoded_bytes())
        .finalize();
    format!("{key:x}")
}

fn transcript(root: &Path, s: &CodeRecord) -> Result<PathBuf> {
    let slug: String = s
        .cwd
        .to_str()
        .ok_or_else(denied)?
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect();
    private_dir(root)?;
    let dir = root.join(slug);
    // Desktop creates project subdirectories with the user's umask.
    // The private root controls traversal. The child must be canonical,
    // owned by this user and never writable by group or others.
    let project = owned(&dir)?;
    check(project.is_dir() && project.mode() & 0o700 == 0o700)?;
    let path = dir.join(format!("{}.jsonl", s.session_id));
    regular(&owned(&path)?, false)?;
    Ok(path)
}

fn socket(path: &Path) -> Result<Metadata> {
    // Only the two system aliases may be links. Preserve the short native
    // spelling for connect(2), which limits the length of a socket address.
    let normalized = if path.starts_with("/var") || path.starts_with("/tmp") {
        let canonical = Path::new("/private").join(path.strip_prefix("/").map_err(|_| denied())?);
        check(path.canonicalize().is_ok_and(|p| p == canonical)).map_err(|_| at("socket_alias"))?;
        canonical
    } else {
        path.to_owned()
    };
    check(normalized.starts_with("/private/var") || normalized.starts_with("/private/tmp"))
        .map_err(|_| at("socket_root"))?;
    private_socket(&normalized)
}

fn private_socket(path: &Path) -> Result<Metadata> {
    private_dir(path.parent().ok_or_else(denied)?).map_err(|_| at("socket_parent"))?;
    let meta = owned(path).map_err(|_| at("socket_owner"))?;
    check(meta.file_type().is_socket()).map_err(|_| at("socket_type"))?;
    check(meta.nlink() == 1).map_err(|_| at("socket_link"))?;
    check(meta.mode() & 0o777 == 0o600).map_err(|_| at("socket_mode"))?;
    Ok(meta)
}

fn session(home: &Path, code: u32) -> Result<CodeRecord> {
    let s = session_in(&home.join(".claude"), code)?;
    // Only a Desktop-created Code session can register as a peer.
    check(s.host_session_id.strip_prefix("local_") != Some(s.session_id.as_str()))?;
    Ok(s)
}

pub(super) fn session_in(root: &Path, code: u32) -> Result<CodeRecord> {
    check(owned(root)?.is_dir())?;
    let dir = root.join("sessions");
    private_dir(&dir)?;
    let s: CodeRecord = read(&dir.join(format!("{code}.json")), true)?;
    check(
        s.pid == code
            && s.version == "2.1.358"
            && s.entrypoint == "claude-desktop"
            && s.kind == "interactive"
            && s.peer_protocol == 1
            && valid_id(&s.session_id)
            && s.host_session_id
                .strip_prefix("local_")
                .is_some_and(valid_id)
            && s.cwd.is_absolute()
            && s.cwd.parent().is_some()
            && s.cwd.is_dir()
            && s.cwd
                .canonicalize()
                .is_ok_and(|p| p.as_os_str() == s.cwd.as_os_str())
            && !s.status.is_empty()
            && s.status.len() <= 64
            && !s.status.contains(char::is_control),
    )?;
    Ok(s)
}

fn at(step: &'static str) -> crate::Error {
    denied().data(serde_json::json!({"step":step}))
}

fn inspect(mcp: u32, code: u32) -> Result<(Binding, Live)> {
    check(cfg!(target_os = "macos") && Uid::current() == Uid::effective())?;
    let until = Instant::now() + Duration::from_secs(8);
    let ids = lineage(mcp, code, |pid| parent(pid, until)).map_err(|_| at("lineage"))?;
    let (processes, code_start) = snapshot(ids, until).map_err(|_| at("process_snapshot"))?;
    let desktop = ids[3];
    signed(desktop, "com.anthropic.claudefordesktop", until)
        .map_err(|_| at("desktop_signature"))?;
    signed(code, "com.anthropic.claude-code", until).map_err(|_| at("code_signature"))?;

    let home = User::from_uid(Uid::current())
        .map_err(|_| denied())?
        .ok_or_else(denied)?
        .dir;
    let s = session(&home, code).map_err(|_| at("session"))?;
    check(
        code_start
            .split_whitespace()
            .eq(s.proc_start.split_whitespace()),
    )
    .map_err(|_| at("process_start"))?;
    let (account, interrupted) = conversation(
        &home.join("Library/Application Support/Claude/claude-code-sessions"),
        &s,
    )
    .map_err(|_| at("conversation"))?;
    let transcript =
        transcript(&home.join(".claude/projects"), &s).map_err(|_| at("transcript"))?;
    let meta = socket(&s.messaging_socket_path)?;
    check(snapshot(ids, until).map_err(|_| at("process_snapshot"))?.0 == processes)?;

    let host = Host::Claude(Desktop {
        mcp,
        code,
        app: desktop,
        host_session: s.host_session_id,
        proc_start: s.proc_start,
        processes,
        socket_dev: meta.dev(),
        socket_ino: meta.ino(),
    });
    let binding = Binding {
        host,
        thread: s.session_id,
        project: project(&s.cwd).unwrap_or_else(|| s.cwd.clone()),
        cwd: s.cwd,
        account,
    };
    Ok((
        binding,
        Live {
            socket: s.messaging_socket_path,
            transcript,
            status: s.status,
            interrupted,
        },
    ))
}

pub(in crate::agent) fn caller() -> Result<Binding> {
    let code = rustix::process::getppid()
        .ok_or_else(denied)?
        .as_raw_pid()
        .cast_unsigned();
    let (binding, _) = inspect(process::id(), code)?;
    let cwd = env::current_dir()
        .and_then(|p| p.canonicalize())
        .map_err(|_| denied())?;
    check(cwd.starts_with(&binding.project) && project(&cwd) == project(&binding.cwd))?;
    Ok(binding)
}

pub(in crate::agent) fn verify(b: &Binding) -> Result<Live> {
    let Host::Claude(host) = &b.host else {
        return Err(denied());
    };
    let (fresh, live) = inspect(host.mcp, host.code)?;
    check(&fresh == b)?;
    Ok(live)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};
    use std::os::unix::fs::{PermissionsExt, symlink};

    #[test]
    #[cfg(target_os = "macos")]
    #[ignore = "requires an explicitly selected live macOS Desktop Code diagnostic session"]
    fn selected_live_code() {
        let pid = |key: &str| {
            env::var(key)
                .ok()
                .and_then(|v| v.parse::<u32>().ok())
                .filter(|v| *v > 1)
                .expect("select a test process")
        };
        let code = pid("TH_QA_CODE_PID");
        let mcp = pid("TH_QA_MCP_PID");
        let cwd = PathBuf::from(env::var_os("TH_QA_CWD").expect("select a test project"));
        assert!(cwd.is_absolute() && cwd.is_dir() && cwd.parent().is_some());
        let home = User::from_uid(Uid::current()).unwrap().unwrap().dir;
        check(session(&home, code).unwrap().cwd == cwd).expect("test project mismatch");
        let (binding, _) = inspect(mcp, code).unwrap();
        assert!(binding.cwd == cwd && binding.project == project(&cwd).unwrap_or(cwd));
        assert!(verify(&binding).is_ok());
    }

    #[test]
    fn only_the_direct_desktop_code_chain_is_admitted() {
        let tree = |pid| match pid {
            5 => Ok((4, "/test/th".into())),
            4 => Ok((3, "/test/claude.app/Contents/MacOS/claude".into())),
            3 => Ok((2, "/test/Claude.app/Contents/Helpers/disclaimer".into())),
            2 => Ok((1, "/test/Claude.app/Contents/MacOS/Claude".into())),
            _ => Err(denied()),
        };
        assert_eq!(lineage(5, 4, tree).unwrap(), [5, 4, 3, 2]);
        assert!(lineage(5, 3, tree).is_err());
        for (id, exe) in [
            (4, "/tmp/claude"),
            (3, "/bin/sh"),
            (2, "/other/Claude.app/Contents/MacOS/Claude"),
        ] {
            assert!(
                lineage(5, 4, |pid| tree(pid)
                    .map(|(p, path)| (p, if pid == id { exe.into() } else { path })))
                .is_err()
            );
        }
    }

    #[test]
    fn process_ownership_parent_and_start_are_bound_together() {
        let rows = "2 1 42 Sun Dec  6 01:36:18 2026 /app\n3 2 42 Sun Dec  6 01:36:18 2026 /helper\n4 3 42 Sun Dec  6 01:36:19 2026 /Application Support/cli\n5 4 42 Sun Dec  6 01:36:20 2026 /th";
        let parse = |data: &str| fingerprint([5, 4, 3, 2], data, 42);
        let (key, start) = parse(rows).unwrap();
        assert_eq!(start, "Sun Dec 6 01:36:19 2026");
        assert_ne!(key, parse(&rows.replace(":20 ", ":21 ")).unwrap().0);
        for bad in ["5 3 42", "5 4 41", "7 4 42"] {
            assert!(parse(&rows.replace("5 4 42", bad)).is_err());
        }
    }

    const THREAD: &str = "73310d10-ad4d-4a18-a89b-03f58d02d26f";
    const HOST: &str = "local_01df550a-d0b1-4e17-a1de-aeebd2d630dd";
    const USER: &str = "626b02a4-79eb-481f-98b7-25084dc20bde";
    const ORG: &str = "5d84f64e-aeee-4ed3-9eff-a466625ee2a1";

    fn dir(parent: &Path, name: &str) -> PathBuf {
        let path = parent.join(name);
        fs::create_dir(&path).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o700)).unwrap();
        path
    }
    fn write(path: &Path, value: &Value, mode: u32) {
        fs::write(path, value.to_string()).unwrap();
        fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
    }
    fn data(cwd: &Path) -> Value {
        json!({"pid":4,"version":"2.1.358","entrypoint":"claude-desktop","kind":"interactive",
            "procStart":"Sun Dec 6 01:36:19 2026","peerProtocol":1,"sessionId":THREAD,
            "hostSessionId":HOST,"cwd":cwd,"messagingSocketPath":"/var/abc/test.sock","status":"idle"})
    }

    #[test]
    fn require_the_exact_interactive_session_in_a_private_directory() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        let sessions = dir(&dir(&root, ".claude"), "sessions");
        let path = sessions.join("4.json");
        let good = data(&root);
        write(&path, &good, 0o644);
        assert!(session(&root, 4).is_ok());
        for (k, v) in [
            ("pid", json!(5)),
            ("entrypoint", json!("cli")),
            ("kind", json!("task")),
            ("peerProtocol", json!(2)),
            ("hostSessionId", json!(format!("local_{THREAD}"))),
            ("sessionId", json!("../etc")),
            ("cwd", json!("relative")),
        ] {
            let mut bad = good.clone();
            bad[k] = v;
            write(&path, &bad, 0o644);
            assert!(session(&root, 4).is_err(), "{k}");
        }
        write(&path, &good, 0o666);
        assert!(session(&root, 4).is_err());
        write(&path, &good, 0o644);
        fs::set_permissions(&sessions, fs::Permissions::from_mode(0o755)).unwrap();
        assert!(session(&root, 4).is_err());
    }

    #[test]
    fn only_one_matching_unarchived_account_scope_is_accepted() {
        let temp = tempfile::tempdir().unwrap();
        let root = dir(&temp.path().canonicalize().unwrap(), "scopes");
        let user = dir(&root, USER);
        let name = format!("{HOST}.json");
        let path = dir(&user, ORG).join(&name);
        let s: CodeRecord = serde_json::from_value(data(&root)).unwrap();
        let mut good =
            json!({"sessionId":HOST,"cliSessionId":THREAD,"cwd":root,"isArchived":false});
        write(&path, &good, 0o600);
        let (key, interrupted) = conversation(&root, &s).unwrap();
        assert!(!interrupted && key.len() == 64 && !key.contains(USER) && !key.contains(ORG));
        good["interruptedAwaitingPerson"] = Value::Null;
        write(&path, &good, 0o600);
        assert_eq!(conversation(&root, &s).unwrap(), (key.clone(), false));
        good["interruptedAwaitingPerson"] = json!(true);
        write(&path, &good, 0o600);
        assert_eq!(conversation(&root, &s).unwrap(), (key.clone(), true));
        for (k, v) in [
            ("isArchived", json!(true)),
            ("sessionId", json!(USER)),
            ("cliSessionId", json!(ORG)),
            ("cwd", json!("/")),
        ] {
            let mut bad = good.clone();
            bad[k] = v;
            write(&path, &bad, 0o600);
            assert!(conversation(&root, &s).is_err(), "{k}");
        }
        write(&path, &good, 0o600);
        let other = dir(&user, THREAD).join(name);
        write(&other, &good, 0o600);
        assert!(conversation(&root, &s).is_err());
        fs::remove_file(&path).unwrap();
        assert_ne!(conversation(&root, &s).unwrap().0, key);
        symlink(other, path).unwrap();
        assert!(conversation(&root, &s).is_err());
    }

    #[test]
    fn socket_must_be_private_and_direct() {
        let temp = tempfile::tempdir().unwrap();
        let root = dir(&temp.path().canonicalize().unwrap(), "s");
        let path = root.join("p");
        let _listener = std::os::unix::net::UnixListener::bind(&path).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
        assert!(private_socket(&path).is_ok());
        #[cfg(target_os = "macos")]
        if path.starts_with("/private/tmp") || path.starts_with("/private/var") {
            let alias = Path::new("/").join(path.strip_prefix("/private").unwrap());
            assert!(socket(&alias).is_ok());
        }
        let link = root.join("link");
        symlink(&path, &link).unwrap();
        assert!(private_socket(&link).is_err());
        let file = root.join("file");
        write(&file, &json!({}), 0o600);
        assert!(private_socket(&file).is_err());
        fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
        assert!(private_socket(&path).is_err());
    }

    #[test]
    fn private_root_protects_umask_created_project_but_never_shared_writers() {
        let tmp = tempfile::tempdir().unwrap();
        let root = dir(&tmp.path().canonicalize().unwrap(), "projects");
        let project = dir(&root, "-Demo-a-b-c");
        let record: CodeRecord = serde_json::from_value(data(Path::new("/Demo/a.b_c"))).unwrap();
        let path = project.join(format!("{THREAD}.jsonl"));
        write(&path, &json!({}), 0o600);
        let mode = |path: &Path, mode| {
            fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
        };
        for permissions in [0o750, 0o755, 0o700] {
            mode(&project, permissions);
            assert_eq!(transcript(&root, &record).unwrap(), path);
        }
        for permissions in [0o775, 0o757, 0o777, 0o600] {
            mode(&project, permissions);
            assert!(transcript(&root, &record).is_err());
        }
        mode(&project, 0o755);
        mode(&root, 0o755);
        assert!(transcript(&root, &record).is_err());
        mode(&root, 0o700);
        mode(&path, 0o644);
        assert!(transcript(&root, &record).is_err());
        mode(&path, 0o600);
        let hidden = root.join("another");
        fs::rename(&project, &hidden).unwrap();
        symlink(hidden, &project).unwrap();
        assert!(transcript(&root, &record).is_err());
    }

    #[test]
    fn transcript_requires_the_native_project_and_a_single_private_file() {
        let temp = tempfile::tempdir().unwrap();
        let root = dir(&temp.path().canonicalize().unwrap(), "projects");
        let project = dir(&root, "-Demo-a-b-c");
        let s: CodeRecord = serde_json::from_value(data(Path::new("/Demo/a.b_c"))).unwrap();
        let path = project.join(format!("{THREAD}.jsonl"));
        write(&path, &json!({}), 0o600);
        assert_eq!(transcript(&root, &s).unwrap(), path);
        let other = project.join("other");
        fs::hard_link(&path, &other).unwrap();
        assert!(transcript(&root, &s).is_err());
        fs::remove_file(&path).unwrap();
        symlink(other, &path).unwrap();
        assert!(transcript(&root, &s).is_err());
    }
}
