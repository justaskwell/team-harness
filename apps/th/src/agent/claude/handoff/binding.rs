//! Attended Claude handoff. A descriptor can exclude another writer even
//! when stale. Only a signed live Desktop chain proves a positive binding.
use super::{super::metadata, route::slug};
use crate::{Error, Result, agent::ancestry::parent};
use nix::unistd::Uid;
use serde::Deserialize;
use std::{
    fs,
    io::ErrorKind,
    path::{Path, PathBuf},
    time::{Duration, Instant},
};
use th_mailbox::valid_id;

const CONVERSATIONS: &str = "Library/Application Support/Claude/claude-code-sessions";

pub(super) struct Target<'a> {
    pub home: &'a Path,
    pub profile: &'a Path,
    pub project: &'a Path,
    pub session: &'a str,
    pub account: &'a str,
    pub organization: &'a str,
}

fn unverified() -> Error {
    Error::new(
        4,
        "CLAUDE_HANDOFF_UNVERIFIED",
        "Could not verify the Claude writer and Desktop binding. Preserve the current history route and inspect both profiles.",
    )
}

fn writer() -> Error {
    Error::new(
        4,
        "CLAUDE_HANDOFF_WRITER",
        "A Claude session descriptor still claims the selected history or isolated profile. Verify the writer before continuing.",
    )
}

// Read just the routing fields from the process registry. Other CLI modes
// need not have Desktop's protocol, socket or host conversation.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Descriptor {
    pid: u32,
    session_id: String,
    cwd: PathBuf,
    #[serde(default)]
    is_sidechain: bool,
}

impl Descriptor {
    fn read(path: &Path) -> Result<Self> {
        let name = path
            .file_name()
            .and_then(|s| s.to_str())
            .ok_or_else(unverified)?;
        let pid = name
            .strip_suffix(".json")
            .and_then(|s| s.parse::<i32>().ok())
            .filter(|pid| *pid > 1)
            .ok_or_else(unverified)?;
        if name != format!("{pid}.json") {
            return Err(unverified());
        }
        let descriptor: Self = metadata::read(path, true).map_err(|_| unverified())?;
        if descriptor.pid != pid.cast_unsigned()
            || !valid_id(&descriptor.session_id)
            || !descriptor.cwd.is_absolute()
        {
            return Err(unverified());
        }
        Ok(descriptor)
    }
}

#[derive(PartialEq, Eq)]
struct Writer {
    root: PathBuf,
    pid: u32,
}

impl Target<'_> {
    pub(super) fn idle(&self) -> Result<()> {
        if self.selected()?.is_some() {
            return Err(writer());
        }
        Ok(())
    }

    pub(super) fn desktop(&self) -> Result<bool> {
        self.signed_binding().map_err(|_| unverified())
    }

    // Pin Code, helper and Desktop across both the signature check and the
    // final metadata read. No MCP child or tool authority is implied.
    fn signed_binding(&self) -> Result<bool> {
        let until = Instant::now() + Duration::from_secs(8);
        let mut proof = None;
        let found = self.observe(|pid| {
            if !cfg!(target_os = "macos") {
                return Err(unverified());
            }
            let chain = metadata::desktop_lineage(pid, |id| parent(id, until))?;
            let (fingerprint, start) = metadata::snapshot(chain, until)?;
            metadata::signed(chain[2], "com.anthropic.claudefordesktop", until)?;
            metadata::signed(pid, "com.anthropic.claude-code", until)?;
            proof = Some((chain, fingerprint));
            Ok(start)
        })?;
        if let Some((chain, fingerprint)) = proof
            && metadata::snapshot(chain, until)?.0 != fingerprint
        {
            return Err(unverified());
        }
        Ok(found)
    }

    // A cold launch may inherit CLAUDE_CONFIG_DIR. A warm launch can use
    // ~/.claude instead. Never infer writer absence from just one registry.
    fn selected(&self) -> Result<Option<Writer>> {
        if ![self.session, self.account, self.organization]
            .into_iter()
            .all(valid_id)
            || Uid::current() != Uid::effective()
            || !self.project.is_absolute()
        {
            return Err(unverified());
        }
        let normal = self.home.join(".claude");
        let separate = normal.as_os_str() != self.profile.as_os_str();
        let project_name = slug(self.project.to_str().ok_or_else(unverified)?);
        if !metadata::owned(&normal).map_err(|_| unverified())?.is_dir() {
            return Err(unverified());
        }
        if separate {
            metadata::private_dir(self.profile).map_err(|_| unverified())?;
        }
        let mut found = None;
        let mut remaining = 1024_usize;
        for root in [Some(normal.as_path()), separate.then_some(self.profile)]
            .into_iter()
            .flatten()
        {
            let sessions = root.join("sessions");
            match sessions.symlink_metadata() {
                Err(e) if e.kind() == ErrorKind::NotFound => continue,
                Err(_) => return Err(unverified()),
                Ok(_) => metadata::private_dir(&sessions).map_err(|_| unverified())?,
            }
            for entry in fs::read_dir(&sessions).map_err(|_| unverified())? {
                remaining = remaining.checked_sub(1).ok_or_else(unverified)?;
                let path = entry.map_err(|_| unverified())?.path();
                if path
                    .extension()
                    .and_then(|ext| ext.to_str())
                    .is_none_or(|ext| !ext.eq_ignore_ascii_case("json"))
                {
                    continue;
                }
                let d = Descriptor::read(&path)?;
                if d.session_id != self.session {
                    // Check collisions with the native history directory
                    // without resolving unrelated project paths.
                    if separate
                        && (root == self.profile
                            || slug(d.cwd.to_str().ok_or_else(unverified)?)
                                .eq_ignore_ascii_case(&project_name))
                    {
                        return Err(writer());
                    }
                    continue;
                }
                if found.is_some()
                    || d.is_sidechain
                    || d.cwd.as_os_str() != self.project.as_os_str()
                {
                    return Err(unverified());
                }
                found = Some(Writer {
                    root: root.to_owned(),
                    pid: d.pid,
                });
            }
        }
        Ok(found)
    }

    fn binding(&self, writer: &Writer) -> Result<metadata::CodeRecord> {
        let code = metadata::session_in(&writer.root, writer.pid)?;
        if code.session_id != self.session || code.cwd.as_os_str() != self.project.as_os_str() {
            return Err(unverified());
        }
        if code.host_session_id.strip_prefix("local_") != Some(self.session) || !self.recorded()? {
            return Err(unverified());
        }
        Ok(code)
    }

    // A transfer can create Desktop history before Code has a process.
    // The history alone never proves an active session or a reply.
    pub(super) fn recorded(&self) -> Result<bool> {
        let scope = Path::new(self.account).join(self.organization);
        let entry = metadata::conversation_at(
            &self.home.join(CONVERSATIONS),
            &format!("local_{}", self.session),
            self.session,
            self.project,
            Some(&scope),
        )
        .map_err(|_| unverified())?;
        match entry {
            None => Ok(false),
            Some((key, false)) if key == self.key() => Ok(true),
            _ => Err(unverified()),
        }
    }

    fn observe(&self, verify: impl FnOnce(u32) -> Result<String>) -> Result<bool> {
        let Some(writer) = self.selected()? else {
            return Ok(false);
        };
        let before = self.binding(&writer)?;
        let start = verify(before.pid)?;
        if !start
            .split_whitespace()
            .eq(before.proc_start.split_whitespace())
            || self.selected()?.as_ref() != Some(&writer)
        {
            return Err(unverified());
        }
        let after = self.binding(&writer)?;
        if before.host_session_id != after.host_session_id || before.proc_start != after.proc_start
        {
            return Err(unverified());
        }
        Ok(true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};
    use std::os::unix::fs::{PermissionsExt, symlink};

    const SESSION: &str = "73310d10-ad4d-4a18-a89b-03f58d02d26f";
    const HOST: &str = "local_73310d10-ad4d-4a18-a89b-03f58d02d26f";
    const ACCOUNT: &str = "626b02a4-79eb-481f-98b7-25084dc20bde";
    const ORG: &str = "5d84f64e-aeee-4ed3-9eff-a466625ee2a1";
    const START: &str = "Sun Dec  6 01:36:19 2026";

    struct Case {
        _tmp: tempfile::TempDir,
        home: PathBuf,
        project: PathBuf,
        normal: PathBuf,
        isolated: PathBuf,
        conversation: PathBuf,
    }

    fn dir(path: &Path) {
        fs::create_dir_all(path).unwrap();
        fs::set_permissions(path, fs::Permissions::from_mode(0o700)).unwrap();
    }

    fn write(path: &Path, data: &Value) {
        fs::write(path, data.to_string()).unwrap();
        fs::set_permissions(path, fs::Permissions::from_mode(0o600)).unwrap();
    }

    impl Case {
        fn new() -> Self {
            let tmp = tempfile::tempdir().unwrap();
            let home = tmp.path().canonicalize().unwrap();
            let project = home.join("work-tree");
            let normal = home.join(".claude");
            let isolated = home.join("cli");
            let base = home.join(CONVERSATIONS);
            let account = base.join(ACCOUNT);
            let scope = account.join(ORG);
            for path in [&project, &normal, &isolated, &base, &account, &scope] {
                dir(path);
            }
            fs::set_permissions(&normal, fs::Permissions::from_mode(0o755)).unwrap();
            let conversation = scope.join(format!("{HOST}.json"));
            Self {
                _tmp: tmp,
                home,
                project,
                normal,
                isolated,
                conversation,
            }
        }

        fn target(&self, separate: bool) -> Target<'_> {
            Target {
                home: &self.home,
                profile: if separate {
                    &self.isolated
                } else {
                    &self.normal
                },
                project: &self.project,
                session: SESSION,
                account: ACCOUNT,
                organization: ORG,
            }
        }

        fn descriptor(&self, cold: bool, data: &Value) {
            let root = if cold { &self.isolated } else { &self.normal };
            let sessions = root.join("sessions");
            dir(&sessions);
            write(&sessions.join("42.json"), data);
        }

        fn code(&self) -> Value {
            json!({"pid":42, "entrypoint":"claude-desktop", "kind":"interactive",
                "version":"2.1.358", "procStart":START, "peerProtocol":1,
                "sessionId":SESSION, "hostSessionId":HOST, "cwd":self.project,
                "messagingSocketPath":"/var/test.sock", "status":"idle"})
        }

        fn record(&self) -> Value {
            json!({"sessionId":HOST, "cliSessionId":SESSION, "cwd":self.project, "isArchived":false})
        }
    }

    #[test]
    fn both_warm_and_cold_writers_need_a_live_matching_process() {
        for (separate, cold) in [(false, false), (true, false), (true, true)] {
            let case = Case::new();
            let target = case.target(separate);
            write(&case.conversation, &case.record());
            target.idle().unwrap();
            assert!(!target.observe(|_| panic!("no process to check")).unwrap());
            case.descriptor(cold, &case.code());
            assert_eq!(target.idle().unwrap_err().code, "CLAUDE_HANDOFF_WRITER");
            assert!(target.observe(|_| Err(unverified())).is_err());
            assert!(
                target
                    .observe(|_| Ok("a different process start".to_owned()))
                    .is_err()
            );
            assert!(
                target
                    .observe(|pid| {
                        assert_eq!(pid, 42);
                        Ok("Sun Dec 6 01:36:19 2026".to_owned())
                    })
                    .unwrap()
            );
        }
    }

    #[test]
    fn isolated_mapping_protects_the_whole_project_and_its_private_cli() {
        let case = Case::new();
        let target = case.target(true);
        let mut other = case.code();
        other["sessionId"] = json!(ACCOUNT);
        case.descriptor(false, &other);
        case.target(false).idle().unwrap();
        assert!(target.idle().is_err());
        other["cwd"] = json!(case.home.join("work.tree"));
        case.descriptor(false, &other);
        assert!(target.idle().is_err());
        other["cwd"] = json!(case.home.join("other"));
        case.descriptor(false, &other);
        target.idle().unwrap();
        case.descriptor(true, &other);
        assert!(target.idle().is_err());
        assert!(target.observe(|_| panic!("unexpected writer")).is_err());
    }

    #[test]
    fn invalid_or_duplicate_writers_never_prove_a_transfer() {
        let case = Case::new();
        let target = case.target(true);
        write(&case.conversation, &case.record());
        for (field, value) in [
            ("pid", json!(99)),
            ("entrypoint", json!("cli")),
            ("kind", json!("task")),
            ("cwd", json!(case.home)),
            ("hostSessionId", json!("local_../fake")),
            ("isSidechain", json!(true)),
            ("sessionId", Value::Null),
        ] {
            let mut data = case.code();
            data[field] = value;
            case.descriptor(true, &data);
            assert!(target.idle().is_err(), "{field}");
            assert!(target.observe(|_| Ok(START.to_owned())).is_err(), "{field}");
        }
        case.descriptor(true, &case.code());
        assert!(
            target
                .observe(|_| {
                    case.descriptor(false, &case.code());
                    Ok(START.to_owned())
                })
                .is_err()
        );
        assert!(target.observe(|_| panic!("duplicate")).is_err());
        assert!(target.idle().is_err());
    }

    #[test]
    fn only_the_original_active_desktop_record_in_the_expected_scope_counts() {
        let case = Case::new();
        let target = case.target(true);
        case.descriptor(false, &case.code());
        let observed = |t: &Target<'_>| t.observe(|_| Ok(START.to_owned()));
        assert!(observed(&target).is_err());
        for (key, value) in [
            ("cliSessionId", json!(ORG)),
            ("sessionId", json!(SESSION)),
            ("isArchived", json!(true)),
            ("interruptedAwaitingPerson", json!(true)),
            ("cwd", json!(case.home)),
            ("cwd", json!(case.project.join("."))),
        ] {
            let mut data = case.record();
            data[key] = value;
            write(&case.conversation, &data);
            assert!(observed(&target).is_err(), "{key}");
        }
        write(&case.conversation, &case.record());
        assert!(
            observed(&Target {
                account: ORG,
                ..case.target(true)
            })
            .is_err()
        );
        assert!(
            observed(&Target {
                organization: ACCOUNT,
                ..case.target(true)
            })
            .is_err()
        );
        assert!(
            target
                .observe(|_| {
                    let mut changed = case.record();
                    changed["isArchived"] = json!(true);
                    write(&case.conversation, &changed);
                    Ok(START.to_owned())
                })
                .is_err()
        );
    }

    #[test]
    fn a_different_host_handle_during_signature_verification_is_not_the_same_binding() {
        let case = Case::new();
        let target = case.target(true);
        case.descriptor(true, &case.code());
        write(&case.conversation, &case.record());
        let changed = target.observe(|_| {
            let handle = format!("local_{ORG}");
            let mut code = case.code();
            code["hostSessionId"] = json!(handle);
            case.descriptor(true, &code);
            let mut conversation = case.record();
            conversation["sessionId"] = json!(handle);
            write(
                &case.conversation.with_file_name(format!("{handle}.json")),
                &conversation,
            );
            Ok(START.to_owned())
        });
        assert!(changed.is_err());
        // A Desktop-created peer with a different handle still isn't this transfer.
        assert!(target.observe(|_| Ok(START.to_owned())).is_err());
    }

    #[test]
    fn a_record_without_a_writer_only_proves_history() {
        let case = Case::new();
        let t = case.target(true);
        assert!(!t.recorded().unwrap());
        t.ensure_new().unwrap();
        write(&case.conversation, &case.record());
        assert!(t.recorded().unwrap());
        assert_eq!(t.ensure_new().unwrap_err().code, "CLAUDE_HANDOFF_RECORDED");
        assert!(!t.observe(|_| panic!("not running")).unwrap());
        let changed = Target {
            organization: ACCOUNT,
            ..case.target(true)
        };
        assert!(changed.recorded().is_err());
        assert!(changed.ensure_new().is_err());
        let mut archived = case.record();
        archived["isArchived"] = json!(true);
        write(&case.conversation, &archived);
        assert!(t.recorded().is_err());
    }

    #[test]
    fn no_descriptor_link_or_unsafe_directory_can_report_idle() {
        let case = Case::new();
        let target = case.target(true);
        let sessions = case.normal.join("sessions");
        dir(&sessions);
        symlink(&case.conversation, sessions.join("42.json")).unwrap();
        let error = target.idle().unwrap_err();
        assert_eq!(error.code, "CLAUDE_HANDOFF_UNVERIFIED");
        assert!(!error.response().to_string().contains(HOST));
        assert!(target.observe(|_| panic!("linked")).is_err());
        let unsafe_case = Case::new();
        let sessions = unsafe_case.isolated.join("sessions");
        dir(&sessions);
        fs::set_permissions(&sessions, fs::Permissions::from_mode(0o777)).unwrap();
        assert!(unsafe_case.target(true).idle().is_err());
    }
}
