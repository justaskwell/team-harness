use super::*;
use serde_json::{Value, json};
use std::os::unix::fs::{PermissionsExt, symlink};

const ID: &str = "79ffeb5b-5f0d-422d-a912-acd27040b6f2";
const ACCOUNT: &str = "476253ec-f70e-44cb-b009-355601a7ceec";
const ORG: &str = "03ac1a06-e5c3-425d-b4e7-ce8e323d7610";
const TITLE: &str = "TH-RC-012345678abc";

fn write(path: &Path, contents: &Value) {
    fs::write(path, serde_json::to_vec(contents).unwrap()).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o600)).unwrap();
}

fn directory(path: &Path) {
    fs::create_dir(path).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o700)).unwrap();
}

struct Fixture {
    _temp: tempfile::TempDir,
    req: Request,
    project: PathBuf,
    config: Value,
    status: Value,
}

impl Fixture {
    fn new() -> Self {
        let temp = tempfile::tempdir().unwrap();
        let base = temp.path().canonicalize().unwrap();
        let profile = base.join("config");
        let project = base.join("sample.repo");
        let binary = base.join("claude");
        fs::write(&binary, b"synthetic").unwrap();
        fs::set_permissions(&binary, fs::Permissions::from_mode(0o700)).unwrap();
        for dir in [
            &profile,
            &profile.join("sessions"),
            &profile.join("projects"),
            &project,
            &project.join(".git"),
        ] {
            directory(dir);
        }
        fs::write(project.join(".git/HEAD"), "ref: refs/heads/main\n").unwrap();
        fs::write(
            project.join(".git/config"),
            "[core]\n\trepositoryformatversion = 0\n\tfilemode = true\n\tbare = false\n\tlogallrefupdates = true\n\tignorecase = true\n\tprecomposeunicode = true\n",
        )
        .unwrap();
        let req = serde_json::from_value(json!({
            "request_id":ID, "provider":"claude", "binary":binary, "profile":profile,
            "history":"native", "goal":"review", "material":"private material", "timeout":60,
            "remote_control":{"project":project, "sync":true, "max_turns":1}
        }))
        .unwrap();
        let config = json!({
            "oauthAccount":{"accountUuid":ACCOUNT, "organizationUuid":ORG, "emailAddress":"test@example.invalid"},
            "projects":{(project.to_str().unwrap()):{"hasTrustDialogAccepted":true}}
        });
        write(&profile.join(".claude.json"), &config);
        write(&profile.join("settings.json"), &json!({"theme":"dark"}));
        let status = json!({
            "loggedIn":true, "authMethod":"claude.ai", "apiProvider":"firstParty",
            "subscriptionType":"pro", "orgId":ORG, "email":"test@example.invalid",
            "configDirectory":profile, "projectsDirectory":profile.join("projects")
        });
        Self {
            _temp: temp,
            req,
            project,
            config,
            status,
        }
    }

    fn authority(&self) -> Result<Authority> {
        let config = profile(&self.req, &self.project)?;
        let status = serde_json::from_value(self.status.clone()).unwrap();
        config.authority(&self.req.profile, &status, crate::job::digest(b"synthetic"))
    }
}

#[test]
fn storage_contains_only_digests_and_binds_the_supported_plan() {
    let mut f = Fixture::new();
    let authority = f.authority().unwrap();
    assert_eq!(
        authority.account_key,
        crate::job::digest(format!("th/claude/account/1:{ACCOUNT}/{ORG}").as_bytes())
    );
    let mut record = serde_json::to_value(&authority).unwrap();
    assert!(serde_json::from_value::<Authority>(record.clone()).unwrap() == authority);
    for item in record.as_object().unwrap().values() {
        let value = item.as_str().unwrap();
        assert!(value.len() == 64 && value.bytes().all(|c| c.is_ascii_hexdigit()));
    }
    let mut exposed = record.clone();
    exposed["binding"] = f.status["email"].clone();
    assert!(serde_json::from_value::<Authority>(exposed).is_err());
    record["email"] = f.status["email"].clone();
    assert!(serde_json::from_value::<Authority>(record).is_err());
    f.status["subscriptionType"] = json!("max");
    assert!(f.authority().unwrap() != authority);
}

#[test]
fn authentication_needs_the_selected_profile_and_matching_first_party_login() {
    let mut f = Fixture::new();
    for (field, value) in [
        ("loggedIn", json!(false)),
        ("authMethod", json!("apiKey")),
        ("apiProvider", json!("other")),
        ("subscriptionType", json!("free")),
        ("orgId", json!(ID)),
        ("accountUuid", json!(ID)),
        ("email", json!("other@example.invalid")),
        ("configDirectory", json!("/other")),
        ("projectsDirectory", json!("/other/projects")),
    ] {
        let original = f.status[field].take();
        f.status[field] = value;
        assert!(f.authority().is_err(), "{field}");
        f.status[field] = original;
    }
    f.config["projects"][f.project.to_str().unwrap()]["hasTrustDialogAccepted"] = json!(false);
    write(&f.req.profile.join(".claude.json"), &f.config);
    assert!(f.authority().is_err());
}

#[test]
fn live_binding_excludes_other_writers_and_changed_accounts() {
    let mut f = Fixture::new();
    let expected = f.authority().unwrap();
    let verify = || verify_live(&f.req, &f.project, ID, 42, &expected, &digest(b"remote"));
    assert!(verify().is_err());
    let file = f.req.profile.join("sessions/42.json");
    let mut record = json!({"name":super::super::title(ID),"bridgeSessionId":"remote","entrypoint":"cli","sessionId":ID,"cwd":f.project,"version":"2.1.358","pid":42,"status":"idle"});
    write(&file, &record);
    assert_eq!(verify().unwrap(), "idle");
    for (field, value) in [
        ("entrypoint", json!("claude-desktop")),
        ("version", json!("2.1.359")),
        ("pid", json!(41)),
        ("sessionId", json!(ORG)),
        ("bridgeSessionId", json!("another")),
        ("name", json!("another")),
        ("isSidechain", json!(true)),
        ("status", json!("idle\nleak")),
        ("cwd", json!(format!("{}/.", f.project.display()))),
    ] {
        let mut other = record.clone();
        other[field] = value;
        write(&file, &other);
        assert!(verify().is_err(), "{field}");
    }
    record["status"] = json!("busy");
    write(&file, &record);
    assert_eq!(verify().unwrap(), "busy");
    f.config["oauthAccount"]["accountUuid"] = json!(ID);
    write(&f.req.profile.join(".claude.json"), &f.config);
    assert!(verify().is_err());
}

#[test]
fn a_new_transcript_may_be_absent_but_never_redirected() {
    let f = Fixture::new();
    assert!(transcript(&f.req, &f.project, "../private").is_err());
    let path = transcript(&f.req, &f.project, ID).unwrap();
    let folder = path.parent().unwrap();
    assert_eq!(
        path.file_name().unwrap().to_str().unwrap(),
        format!("{ID}.jsonl")
    );
    assert!(folder.to_str().unwrap().ends_with("-sample-repo"));
    symlink(&f.project, folder).unwrap();
    assert!(transcript(&f.req, &f.project, ID).is_err());
    let other = Fixture::new();
    let file = transcript(&other.req, &other.project, ID).unwrap();
    directory(file.parent().unwrap());
    write(&file, &json!({}));
    assert_eq!(transcript(&other.req, &other.project, ID).unwrap(), file);
    fs::hard_link(&file, other.req.profile.join("copy")).unwrap();
    assert!(transcript(&other.req, &other.project, ID).is_err());
}

#[test]
fn reject_added_project_contents_aliases_injected_settings_and_remote() {
    let f = Fixture::new();
    assert!(f.authority().is_ok());
    fs::write(
        f.project.join(".git/config"),
        "[remote \"origin\"]\nurl = example",
    )
    .unwrap();
    assert!(f.authority().is_err());
    let f = Fixture::new();
    assert!(profile(&f.req, &f.project.join(".")).is_err());
    fs::write(f.project.join(".mcp.json"), "{}").unwrap();
    assert!(f.authority().is_err());
    let f = Fixture::new();
    fs::write(f.project.join(".git/index"), b"existing").unwrap();
    assert!(f.authority().is_err());
    let f = Fixture::new();
    write(
        &f.req.profile.join("settings.json"),
        &json!({"env":{"ANTHROPIC_BASE_URL":"https://example.invalid"}}),
    );
    assert!(f.authority().is_err());
}

#[test]
fn links_and_colliding_native_names_block_admission_before_cli_startup() {
    let mut f = Fixture::new();
    f.req.remote_control.as_mut().unwrap().sync = false;
    assert!(f.authority().is_err());
    f.req.remote_control.as_mut().unwrap().sync = true;
    let other = f.project.with_file_name("sample-repo");
    f.config["projects"][other.to_str().unwrap()] = json!({"hasTrustDialogAccepted":true});
    write(&f.req.profile.join(".claude.json"), &f.config);
    assert!(f.authority().is_err());
    let f = Fixture::new();
    let folder = f
        .req
        .profile
        .join("projects")
        .join(slug(&f.project).unwrap());
    symlink(f.req.profile.join("missing"), folder).unwrap();
    assert!(f.authority().is_err());
    let f = Fixture::new();
    let login = f.req.profile.join(".claude.json");
    fs::hard_link(&login, f.req.profile.join("copy")).unwrap();
    assert!(f.authority().is_err());
}

#[test]
fn pin_the_binary_and_reject_public_or_replaced_profiles() {
    let mut f = Fixture::new();
    let before = f.authority().unwrap();
    let original = f.req.binary.clone();
    let alias = f.req.profile.join("linked-cli");
    symlink(&original, &alias).unwrap();
    f.req.binary = alias;
    assert!(f.authority().is_err());
    f.req.binary = original;
    fs::write(&f.req.binary, b"different cli bytes").unwrap();
    assert!(f.authority().unwrap() != before);
    let before = f.authority().unwrap();
    let path = f.req.profile.join(".claude.json");
    fs::rename(&f.req.profile, f.req.profile.with_file_name("former")).unwrap();
    directory(&f.req.profile);
    write(&path, &f.config);
    assert!(f.authority().unwrap() != before);
    fs::set_permissions(&f.req.profile, fs::Permissions::from_mode(0o755)).unwrap();
    assert!(f.authority().is_err());
}

#[test]
fn the_interactive_launch_is_scoped_without_prompt_or_inherited_credentials() {
    let f = Fixture::new();
    let cmd = interactive(&f.req, &f.project, ID, TITLE, Path::new("/login"), "tester").unwrap();
    assert_eq!(cmd.get_current_dir(), Some(f.project.as_path()));
    assert_eq!(cmd.get_program(), f.req.binary.as_os_str());
    assert_eq!(
        cmd.get_args().collect::<Vec<_>>(),
        [
            "--name",
            TITLE,
            "--session-id",
            ID,
            "--remote-control",
            TITLE,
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
            "dontAsk"
        ]
    );
    let vars: BTreeMap<_, _> = cmd
        .get_envs()
        .map(|(k, v)| (k.to_str().unwrap(), v.unwrap()))
        .collect();
    assert_eq!(vars["HOME"], "/login");
    assert_eq!(vars["CLAUDE_CONFIG_DIR"], f.req.profile.as_os_str());
    assert_eq!(vars["CLAUDE_CODE_DISABLE_AUTO_MEMORY"], "1");
    assert_eq!(vars["GIT_CONFIG_KEY_0"], "core.hooksPath");
    assert_eq!(vars["GIT_CONFIG_VALUE_0"], "/dev/null");
    for key in [
        "CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC",
        "ANTHROPIC_API_KEY",
        "CLAUDECODE",
        "ANTHROPIC_BASE_URL",
    ] {
        assert!(!vars.contains_key(key));
    }
    for title in ["--resume", "TH-RC-012345678abg", "TH-RC-012345678abc\r"] {
        assert!(interactive(&f.req, &f.project, ID, title, Path::new("/login"), "tester").is_err());
    }
}
