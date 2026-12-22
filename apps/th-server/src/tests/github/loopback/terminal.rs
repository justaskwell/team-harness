//! Give th a private controlling terminal, a real team and an isolated test vault.
use super::*;

#[test]
#[ignore = "requires the debug th binary, a pseudo-terminal and loopback access"]
fn cli_to_service_terminal() {
    let (origin, state, worker) = start_server();
    let editor = Profile::new("alex", &origin);
    editor.secret_json(0, &["init", "project", "--team", "demo"], None);
    let script = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../th/tests/secret_cli.py");
    let fixture = editor.secret_cli();
    let status = Command::new("python3")
        .arg("-B")
        .arg(script)
        .arg(&editor.cli)
        .env_clear()
        .envs(fixture.get_envs().filter_map(|(k, v)| v.map(|v| (k, v))))
        .current_dir(&editor.root)
        .status()
        .unwrap();
    stop_server(&origin, &state, worker);
    assert!(status.success());
}
