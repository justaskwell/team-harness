//! The user manager owns process lifetime. Never install a calendar or spawn a fallback.
use super::{dir, private_file};
use crate::{Error, Result, runtime, update, workspace};
use std::{
    env, fs,
    os::unix::fs::DirBuilderExt,
    path::{Path, PathBuf},
    process::{Command, Output, Stdio},
    time::{Duration, Instant},
};

const LABEL: &str = "io.teamharness.daemon";
const UNIT: &str = "io.teamharness.daemon.service";
const PLIST: &str = "io.teamharness.daemon.plist";

#[derive(Default)]
pub(super) struct State {
    pub enabled: bool,
    pub loaded: bool,
    pub pid: Option<u32>,
    pub failed: bool,
}

pub(super) struct Manager {
    pub backend: &'static str,
    program: PathBuf,
    file: PathBuf,
    session: PathBuf,
    expected: String,
    deadline: Instant,
}

fn conflict() -> Error {
    Error::new(
        4,
        "DAEMON_CONFLICT",
        "Check the owner, contents and executable of the existing user service before changing it.",
    )
}
fn unavailable() -> Error {
    Error::new(
        1,
        "DAEMON_MANAGER_UNAVAILABLE",
        "Check the current login session and user service manager, then run th daemon status.",
    )
}
fn domain() -> String {
    format!("gui/{}", rustix::process::geteuid().as_raw())
}
fn text(path: &Path) -> Result<&str> {
    path.to_str()
        .filter(|s| !s.chars().any(char::is_control))
        .ok_or_else(conflict)
}

fn definition(mac: bool, exe: &str, home: &str) -> Result<String> {
    if home.contains(':') {
        return Err(conflict());
    }
    let path = format!(
        "{home}/.th/bin:{home}/.local/bin:/opt/homebrew/bin:/usr/local/bin:/usr/bin:/bin:/usr/sbin:/sbin:/Applications/Codex.app/Contents/Resources"
    );
    if mac {
        let escape = |s: &str| {
            s.replace('&', "&amp;")
                .replace('<', "&lt;")
                .replace('>', "&gt;")
        };
        let exe = escape(exe);
        let path = escape(&path);
        let home = escape(home);
        Ok(format!(
            r#"<?xml version="1.0" encoding="UTF-8"?>
<plist version="1.0"><dict>
<key>Label</key><string>{LABEL}</string>
<key>ProgramArguments</key><array><string>{exe}</string><string>__daemon</string></array>
<key>EnvironmentVariables</key><dict><key>HOME</key><string>{home}</string><key>PATH</key><string>{path}</string></dict>
<key>RunAtLoad</key><true/>
<key>KeepAlive</key><dict><key>SuccessfulExit</key><false/></dict>
<key>ThrottleInterval</key><integer>5</integer>
<key>ExitTimeOut</key><integer>10</integer>
</dict></plist>
"#
        ))
    } else {
        let quote = |s: &str| {
            s.replace('\\', "\\\\")
                .replace('"', "\\\"")
                .replace('%', "%%")
        };
        let exe = quote(exe).replace('$', "$$");
        let path = quote(&path);
        Ok(format!(
            "[Unit]\nDescription=Team Harness user service\n[Service]\nExecStart=\"{exe}\" __daemon\nEnvironment=\"PATH={path}\"\nRestart=on-failure\nRestartSec=5s\nTimeoutStopSec=10s\n[Install]\nWantedBy=default.target\n"
        ))
    }
}

impl Manager {
    pub fn new(budget: Duration) -> Result<Self> {
        let home = workspace::home()?;
        let mac = cfg!(target_os = "macos");
        #[cfg(debug_assertions)]
        let mac = match env::var("TH_TEST_BACKEND").as_deref() {
            Ok("systemd") => false,
            Ok("launchd") => true,
            _ => mac,
        };
        let (backend, program, file) = if mac {
            (
                "launchd",
                "/bin/launchctl",
                home.join("Library/LaunchAgents").join(PLIST),
            )
        } else {
            let config = env::var_os("XDG_CONFIG_HOME")
                .map(PathBuf::from)
                .filter(|p| p.is_absolute())
                .unwrap_or_else(|| home.join(".config"));
            (
                "systemd",
                "/usr/bin/systemctl",
                config.join("systemd/user").join(UNIT),
            )
        };
        let program = PathBuf::from(program);
        #[cfg(debug_assertions)]
        let program = env::var_os("TH_TEST_MANAGER")
            .map(PathBuf::from)
            .filter(|p| p.is_absolute())
            .unwrap_or(program);
        Ok(Self {
            backend,
            program,
            file,
            session: dir(false)?.join(PLIST),
            deadline: Instant::now() + budget,
            expected: definition(mac, text(&update::service_executable()?)?, text(&home)?)?,
        })
    }
    fn mac(&self) -> bool {
        self.backend == "launchd"
    }
    fn call(&self, args: &[&str]) -> Result<Output> {
        let time = self.deadline.saturating_duration_since(Instant::now());
        if time.is_zero() {
            return Err(unavailable());
        }
        let mut cmd = Command::new(&self.program);
        if !self.mac() {
            cmd.arg("--user");
        }
        runtime::output(
            cmd.args(args)
                .env("LC_ALL", "C")
                .env("SYSTEMD_COLORS", "0")
                .stdin(Stdio::null()),
            time.as_secs().clamp(
                1,
                if matches!(args.first(), Some(&"bootout" | &"stop")) {
                    10
                } else {
                    3
                },
            ),
            128 * 1024,
        )
        .map_err(|_| unavailable())
    }
    fn run(&self, args: &[&str]) -> Result<()> {
        if self.call(args)?.status.success() {
            Ok(())
        } else {
            Err(unavailable())
        }
    }
    fn managed(&self, path: &Path) -> Result<bool> {
        if !private_file(path)? {
            return Ok(false);
        }
        if fs::read_to_string(path)? != self.expected {
            return Err(conflict());
        }
        Ok(true)
    }
    pub fn observe(&self) -> Result<State> {
        if self.mac() {
            self.launchd()
        } else {
            self.systemd()
        }
    }
    fn launchd(&self) -> Result<State> {
        let mut state = State {
            enabled: self.managed(&self.file)?,
            ..State::default()
        };
        let overrides = self.call(&["print-disabled", &domain()])?;
        if !overrides.status.success() {
            return Err(unavailable());
        }
        if String::from_utf8_lossy(&overrides.stdout)
            .lines()
            .any(|line| {
                let Some((label, value)) = line.split_once("=>") else {
                    return false;
                };
                label.trim().trim_matches('"') == LABEL
                    && matches!(value.trim(), "disabled" | "true")
            })
        {
            state.enabled = false;
        }
        let service = format!("{}/{LABEL}", domain());
        let result = self.call(&["print", &service])?;
        if !result.status.success() {
            if result.status.code() != Some(113)
                && !String::from_utf8_lossy(&result.stderr).contains("Could not find service")
            {
                return Err(unavailable());
            }
            return Ok(state);
        }
        let raw = String::from_utf8_lossy(&result.stdout);
        let field = |key: &str| raw.lines().find_map(|s| s.trim().strip_prefix(key));
        let src = Path::new(field("path = ").ok_or_else(conflict)?);
        if !(src == self.file || src == self.session)
            || !self.managed(src)?
            || !raw.lines().any(|s| s.trim() == "__daemon")
        {
            return Err(conflict());
        }
        state.loaded = true;
        state.pid = field("pid = ").and_then(|s| s.parse().ok());
        state.failed = state.pid.is_none() && field("last exit code = ").is_some_and(|c| c != "0");
        Ok(state)
    }
    fn systemd(&self) -> Result<State> {
        let installed = self.managed(&self.file)?;
        let result = self.call(&[
            "show",
            UNIT,
            "--property=LoadState,UnitFileState,ActiveState,MainPID,FragmentPath,ExecStart",
        ])?;
        let raw = String::from_utf8_lossy(&result.stdout);
        let field = |key: &str| raw.lines().find_map(|s| s.strip_prefix(key));
        if field("LoadState=") == Some("not-found") {
            return Ok(State::default());
        }
        if !result.status.success() || field("LoadState=").is_none() {
            return Err(unavailable());
        }
        if !installed
            || field("FragmentPath=") != Some(text(&self.file)?)
            || !field("ExecStart=")
                .is_some_and(|s| s.contains(" __daemon ") || s.ends_with(" __daemon"))
        {
            return Err(conflict());
        }
        let pid = field("MainPID=")
            .and_then(|p| p.parse().ok())
            .filter(|p| *p > 0);
        let active = field("ActiveState=");
        Ok(State {
            enabled: field("UnitFileState=") == Some("enabled"),
            pid,
            loaded: !matches!(active, Some("inactive" | "failed")),
            failed: active == Some("failed"),
        })
    }
    fn install(&self, file: &Path) -> Result<()> {
        if !self.managed(file)? {
            let parent = file.parent().ok_or_else(conflict)?;
            fs::DirBuilder::new()
                .recursive(true)
                .mode(0o700)
                .create(parent)?;
            workspace::directory(parent, false)?;
            workspace::write(file, self.expected.as_bytes())?;
        }
        Ok(())
    }
    pub fn start(&self, before: &State, enable: bool) -> Result<()> {
        if self.mac() {
            let file = if enable || before.enabled {
                &self.file
            } else {
                &self.session
            };
            self.install(file)?;
            if enable {
                self.run(&["enable", &format!("{}/{LABEL}", domain())])?;
            }
            if !before.loaded {
                self.run(&["bootstrap", &domain(), text(file)?])?;
            } else if before.pid.is_none() {
                self.run(&["kickstart", &format!("{}/{LABEL}", domain())])?;
            }
        } else {
            self.install(&self.file)?;
            self.run(&["daemon-reload"])?;
            if enable && !before.enabled {
                self.run(&["enable", UNIT])?;
            }
            if before.pid.is_none() {
                self.run(&["start", UNIT])?;
            }
        }
        Ok(())
    }
    pub fn stop(&self, before: &State, disable: bool) -> Result<()> {
        if self.mac() {
            if before.loaded {
                self.run(&["bootout", &format!("{}/{LABEL}", domain())])?;
            }
            if disable && self.managed(&self.file)? {
                fs::remove_file(&self.file)?;
            }
        } else {
            if before.loaded || before.failed {
                self.run(&["stop", UNIT])?;
            }
            if disable && before.enabled {
                self.run(&["disable", UNIT])?;
            }
            if before.failed {
                let _ = self.run(&["reset-failed", UNIT]);
            }
        }
        Ok(())
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn service_has_no_task_inputs() {
        for mac in [true, false] {
            let def = definition(mac, "/path with % & dollars$/th", "/home/test").unwrap();
            assert!(def.contains("__daemon"));
            assert!(!def.contains("Calendar") && !def.contains("worker"));
            if mac {
                assert!(def.contains("SuccessfulExit") && def.contains("&amp;"));
            } else {
                assert!(
                    def.contains("Restart=on-failure") && def.contains("%%") && def.contains("$$")
                );
            }
        }
    }
}
