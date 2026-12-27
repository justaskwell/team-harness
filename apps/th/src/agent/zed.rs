//! The signed Zed CLI can select a window, but cannot prove a caller or a
//! particular Agent Panel thread. A diagnostic never constructs a Binding.
use super::ancestry::run;
use crate::{Error, Result};
use serde_json::{Value, json};
use std::{
    os::unix::fs::MetadataExt,
    path::Path,
    process::Command,
    time::{Duration, Instant},
};

const APP: &str = r#"-R=anchor apple generic and identifier "dev.zed.Zed" and certificate leaf[subject.OU] = "MQ55VZLNZQ""#;
const CLI: &str = r#"-R=anchor apple generic and identifier "cli" and certificate leaf[subject.OU] = "MQ55VZLNZQ""#;

fn signed(path: &Path, rule: &str, until: Instant) -> bool {
    run(
        Command::new("/usr/bin/codesign")
            .env_clear()
            .current_dir("/")
            .args(["--verify", "--strict", rule])
            .arg(path),
        until,
        1024,
    )
    .is_ok()
}

fn exact(path: &Path) -> bool {
    path.canonicalize()
        .is_ok_and(|real| real.as_os_str() == path.as_os_str())
}

fn qualified_build(plist: &Path, until: Instant) -> bool {
    [
        ("CFBundleShortVersionString", "1.33.0"),
        ("CFBundleVersion", "20261216.153535"),
    ]
    .into_iter()
    .all(|(key, expected)| {
        run(
            Command::new("/usr/bin/plutil")
                .env_clear()
                .current_dir("/")
                .args(["-extract", key, "raw"])
                .arg(plist),
            until,
            128,
        )
        .is_ok_and(|out| out.stdout.trim_ascii() == expected.as_bytes())
    })
}

fn window_cli(help: &[u8]) -> bool {
    let Ok(text) = std::str::from_utf8(help) else {
        return false;
    };
    text.starts_with("The Zed CLI binary.\n")
        && [
            "Usage: cli [OPTIONS] [PATHS_WITH_POSITION]...",
            "-e, --existing",
            "-w, --wait",
        ]
        .iter()
        .all(|flag| text.lines().any(|line| line.trim() == *flag))
}

fn observe(bundle: &Path) -> &'static str {
    if !cfg!(target_os = "macos") {
        return "unsupported";
    }
    let helper = bundle.join("Contents/MacOS/cli");
    let plist = bundle.join("Contents/Info.plist");
    if !bundle.is_dir() || !exact(bundle) || !exact(&helper) || !exact(&plist) || !plist.is_file() {
        return "unavailable";
    }
    let Ok(meta) = helper.symlink_metadata() else {
        return "unavailable";
    };
    if !meta.is_file() || meta.mode() & 0o022 != 0 || meta.nlink() != 1 {
        return "unavailable";
    }
    let until = Instant::now() + Duration::from_secs(10);
    if !signed(bundle, APP, until) {
        return "signature";
    }
    if !qualified_build(&plist, until) {
        return "version";
    }
    let unchanged = || {
        exact(&helper)
            && helper.symlink_metadata().is_ok_and(|m| {
                m.dev() == meta.dev()
                    && m.ino() == meta.ino()
                    && m.ctime() == meta.ctime()
                    && m.ctime_nsec() == meta.ctime_nsec()
            })
    };
    if !signed(&helper, CLI, until) || !unchanged() {
        return "signature";
    }
    // No prompt, project, inherited connection or running-window inspection.
    let Ok(result) = run(
        Command::new(&helper)
            .current_dir("/")
            .env_clear()
            .arg("--help"),
        until,
        16 * 1024,
    ) else {
        return "cli";
    };
    if !unchanged() || !window_cli(&result.stdout) {
        return "cli";
    }
    "signed_cli"
}

fn report(state: &str) -> Value {
    let guidance = match state {
        "signed_cli" => {
            "The signed Zed 1.33.0 CLI selects windows and paths. An existing Agent Panel thread and its reply cannot be verified."
        }
        "signature" => "The Zed application or bundled CLI signature could not be verified.",
        "version" => "The selected build does not match the inspected Zed release.",
        "unsupported" => "The signed Zed installation check requires macOS.",
        "cli" => "The signed CLI did not provide the expected window command interface.",
        _ => "Select the original Zed application bundle on this Mac.",
    };
    json!({
        "desktop":"Zed", "mode":"Agent Panel", "observation":state,
        "verified_identity":false,"current_input":false, "authorized":false,
        "delivery":"blocked",
        "missing_proof":["account","project","caller","current_input","native_turn","return_route"],
        "guidance":guidance,
    })
}

pub(super) fn probe(bundle: &Path) -> Result<Value> {
    if !bundle.is_absolute() || !bundle.ends_with("Zed.app") {
        return Err(Error::input(
            "INVALID_TARGET",
            "Select an absolute path to Zed.app.",
        ));
    }
    Ok(report(observe(bundle)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        fs,
        os::unix::fs::{PermissionsExt, symlink},
    };

    #[test]
    fn cli_discovery_never_proves_a_thread_or_authorizes_a_send() {
        let help=b"The Zed CLI binary.\nUsage: cli [OPTIONS] [PATHS_WITH_POSITION]...\n  -w, --wait\n  -e, --existing\n";
        assert!(window_cli(help));
        assert!(!window_cli(b"--wait --existing"));
        assert!(!window_cli(b"private-marker\xff"));
        for state in [
            "signed_cli",
            "unavailable",
            "signature",
            "unsupported",
            "version",
            "cli",
        ] {
            let data = report(state);
            for key in ["verified_identity", "current_input", "authorized"] {
                assert_eq!(data[key], false);
            }
            assert_eq!(data["delivery"], "blocked");
            assert!(
                data["missing_proof"]
                    .as_array()
                    .unwrap()
                    .contains(&json!("native_turn"))
            );
        }
    }

    #[test]
    fn a_substituted_bundle_cannot_run_a_helper_or_leak_a_path() {
        for invalid in [
            "Zed.app",
            "/tmp/OtherZed.app",
            "/tmp/Zed.app/Contents/MacOS/cli",
        ] {
            assert_eq!(
                probe(Path::new(invalid)).unwrap_err().code,
                "INVALID_TARGET"
            );
        }
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        let bundle = root.join("Zed.app");
        let cli = bundle.join("Contents/MacOS/cli");
        let marker = root.join("unexpected");
        fs::create_dir_all(cli.parent().unwrap()).unwrap();
        fs::write(bundle.join("Contents/Info.plist"), b"private-marker").unwrap();
        fs::write(&cli, format!("#!/bin/sh\n: > '{}'\n", marker.display())).unwrap();
        fs::set_permissions(&cli, fs::Permissions::from_mode(0o700)).unwrap();
        let data = probe(&bundle).unwrap();
        assert_eq!(
            data["observation"],
            if cfg!(target_os = "macos") {
                "signature"
            } else {
                "unsupported"
            }
        );
        assert!(!data.to_string().contains("private-marker"));
        assert!(!data.to_string().contains(root.to_str().unwrap()));
        let alias = root.join("linked/Zed.app");
        fs::create_dir(alias.parent().unwrap()).unwrap();
        symlink(bundle, &alias).unwrap();
        assert!(!exact(&alias));
        assert_eq!(probe(&alias).unwrap()["delivery"], "blocked");
        assert!(!marker.exists());
    }
}
