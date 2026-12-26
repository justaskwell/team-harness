//! Select one verification path per CLI invocation. A source hint never
//! proves a conversation, an account or permission to act.
use super::store::denied;
use crate::{Error, Result, runtime};
use std::{
    ffi::OsString,
    path::{Path, PathBuf},
    process::{Command, Output, Stdio},
    sync::OnceLock,
    time::{Duration, Instant},
};

pub(super) const GEMINI_CLI: &str = "Gemini.app/Contents/Helpers/agy";

pub(super) fn run(cmd: &mut Command, until: Instant, limit: u64) -> Result<Output> {
    let seconds = until.saturating_duration_since(Instant::now()).as_secs();
    if seconds == 0 {
        return Err(denied());
    }
    let out =
        runtime::output(cmd.stdin(Stdio::null()), seconds, limit + 1).map_err(|_| denied())?;
    if !out.status.success() || out.stdout.len() as u64 > limit {
        return Err(denied());
    }
    Ok(out)
}

pub(super) fn parent(pid: u32, until: Instant) -> Result<(u32, PathBuf)> {
    let out = run(
        Command::new("/bin/ps").env_clear().args([
            "-ww",
            "-p",
            &pid.to_string(),
            "-o",
            "ppid=,comm=",
        ]),
        until,
        4096,
    )?;
    let row = std::str::from_utf8(&out.stdout)
        .map_err(|_| denied())?
        .trim();
    let (ancestor, exe) = row.split_once(char::is_whitespace).ok_or_else(denied)?;
    Ok((
        ancestor.parse().map_err(|_| denied())?,
        PathBuf::from(exe.trim_start()),
    ))
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Ancestor {
    Claude,
    Gemini,
}

fn claude(exe: &Path) -> bool {
    exe.ends_with("Claude.app/Contents/MacOS/Claude")
        || exe.ends_with("claude")
        || exe.ends_with("claude-code")
        || exe.parent().is_some_and(|p| p.ends_with("claude/versions"))
            && exe
                .file_name()
                .and_then(|v| v.to_str())
                .and_then(crate::update::parts)
                .is_some()
}

fn scan(mut pid: u32, mut process: impl FnMut(u32) -> Result<(u32, PathBuf)>) -> Option<Ancestor> {
    let mut hint = None;
    for _ in 0..6 {
        if pid <= 1 {
            break;
        }
        let Ok((next, exe)) = process(pid) else {
            break;
        };
        // A conflicting Claude ancestor must also block inherited Gemini hints.
        if claude(&exe) {
            return Some(Ancestor::Claude);
        }
        if exe.ends_with(GEMINI_CLI) || exe.ends_with("Gemini.app/Contents/MacOS/Gemini") {
            hint = Some(Ancestor::Gemini);
        }
        pid = next;
    }
    hint
}

fn ancestor() -> Option<Ancestor> {
    if !cfg!(target_os = "macos") {
        return None;
    }
    let until = Instant::now() + Duration::from_secs(2);
    let pid = rustix::process::getppid()?.as_raw_pid().cast_unsigned();
    scan(pid, |p| parent(p, until))
}

pub(super) enum Source {
    Terminal,
    Codex(OsString),
    Gemini,
    Claude,
    Mixed,
}

impl Source {
    fn detect(
        var: impl Fn(&str) -> Option<OsString>,
        parent: impl FnOnce() -> Option<Ancestor>,
    ) -> Self {
        if var("CLAUDECODE").is_some_and(|v| v == "1")
            || ["CLAUDE_CODE_SESSION_ID", "CLAUDE_CODE_ENTRYPOINT"]
                .iter()
                .any(|key| var(key).is_some_and(|v| !v.is_empty()))
        {
            return Self::Claude;
        }
        let tree = parent();
        if tree == Some(Ancestor::Claude) {
            return Self::Claude;
        }
        let gemini = tree == Some(Ancestor::Gemini)
            || [
                "ANTIGRAVITY_CONVERSATION_ID",
                "ANTIGRAVITY_AGENTAPI_EXE",
                "ANTIGRAVITY_SOURCE_METADATA",
                "ANTIGRAVITY_PROJECT_ID",
                "ANTIGRAVITY_TRAJECTORY_ID",
            ]
            .iter()
            .any(|key| var(key).is_some());
        match (var("CODEX_THREAD_ID"), gemini) {
            (Some(_), true) => Self::Mixed,
            (None, true) => Self::Gemini,
            (Some(thread), false) => Self::Codex(thread),
            (None, false) => Self::Terminal,
        }
    }

    fn admit(&self, team: bool) -> Result<&Self> {
        match self {
            Self::Claude => Err(Error::new(
                4,
                "AGENT_HOST_UNSUPPORTED",
                "Claude conversation identity cannot be verified. Check th agent capabilities. Return to the original verified conversation for messages.",
            )),
            Self::Gemini | Self::Mixed if team => Err(Error::input(
                "AGENT_LOCAL_ONLY",
                "Gemini Desktop participation is local only.",
            )),
            Self::Mixed => Err(denied()),
            _ => Ok(self),
        }
    }

    // A failed host proof never falls through to an owner prompt. The only
    // in-conversation confirmation is a verified recipient's committed reply.
    pub(super) fn allow_prompt(&self, op: &str, interactive: bool) -> bool {
        interactive
            && match self {
                Self::Terminal => op != "agent.reply",
                Self::Codex(_) | Self::Gemini => op == "agent.reply",
                Self::Claude | Self::Mixed => false,
            }
    }
}

pub(super) fn source(team: bool) -> Result<&'static Source> {
    // The CLI runs a single command. Share detection, never the live proof.
    static SOURCE: OnceLock<Source> = OnceLock::new();
    SOURCE
        .get_or_init(|| Source::detect(|key| std::env::var_os(key), ancestor))
        .admit(team)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn detect(vars: &[(&str, &str)], tree: Option<Ancestor>) -> Source {
        Source::detect(
            |name| {
                vars.iter()
                    .find(|(key, _)| *key == name)
                    .map(|(_, v)| OsString::from(v))
            },
            || tree,
        )
    }

    #[test]
    fn claude_blocks_local_and_team_access_before_any_other_host_check() {
        let inherited = [("CODEX_THREAD_ID", "id"), ("ANTIGRAVITY_PROJECT_ID", "id")];
        for marker in [
            ("CLAUDECODE", "1"),
            ("CLAUDE_CODE_SESSION_ID", "id"),
            ("CLAUDE_CODE_ENTRYPOINT", "cli"),
        ] {
            let src = Source::detect(
                |key| (key == marker.0).then(|| marker.1.into()),
                || panic!("an explicit Claude marker needs no process lookup"),
            );
            assert!(matches!(src, Source::Claude));
            let mut vars = inherited.to_vec();
            vars.push(marker);
            for origin in [
                detect(&vars, Some(Ancestor::Gemini)),
                detect(&inherited, Some(Ancestor::Claude)),
            ] {
                for team in [false, true] {
                    let error = origin.admit(team).err().expect("unsupported");
                    assert_eq!(error.code, "AGENT_HOST_UNSUPPORTED");
                }
                assert!(!origin.allow_prompt("agent.status", true));
            }
        }
    }

    #[test]
    fn gemini_is_local_and_never_falls_through_to_an_inherited_codex_thread() {
        for (marker, tree) in [
            (Some("ANTIGRAVITY_CONVERSATION_ID"), None),
            (Some("ANTIGRAVITY_AGENTAPI_EXE"), None),
            (Some("ANTIGRAVITY_SOURCE_METADATA"), None),
            (Some("ANTIGRAVITY_PROJECT_ID"), None),
            (Some("ANTIGRAVITY_TRAJECTORY_ID"), None),
            (None, Some(Ancestor::Gemini)),
        ] {
            let mut vars = marker.map(|key| (key, "")).into_iter().collect::<Vec<_>>();
            let src = detect(&vars, tree);
            assert!(matches!(src.admit(false), Ok(Source::Gemini)));
            assert_eq!(src.admit(true).err().unwrap().code, "AGENT_LOCAL_ONLY");
            vars.push(("CODEX_THREAD_ID", "thread"));
            let mixed = detect(&vars, tree);
            assert_eq!(
                mixed.admit(false).err().unwrap().code,
                "AGENT_ACCESS_REQUIRED"
            );
            assert_eq!(mixed.admit(true).err().unwrap().code, "AGENT_LOCAL_ONLY");
            assert!(!mixed.allow_prompt("agent.unregister", true));
        }
    }

    #[test]
    fn only_an_attended_terminal_can_offer_owner_fallback() {
        let mut vars = vec![("CLAUDECODE", "0"), ("CLAUDE_CONFIG_DIR", "/tmp/config")];
        let terminal = detect(&vars, None);
        assert!(matches!(terminal, Source::Terminal));
        assert!(terminal.allow_prompt("agent.status", true));
        assert!(!terminal.allow_prompt("agent.reply", true));
        vars.push(("CODEX_THREAD_ID", "thread"));
        let codex = detect(&vars, None);
        assert!(matches!(codex.admit(true), Ok(Source::Codex(id)) if id == "thread"));
        for src in [codex, Source::Gemini] {
            for op in [
                "agent.status",
                "agent.recover",
                "agent.unregister",
                "agent.cancel",
            ] {
                assert!(!src.allow_prompt(op, true));
                assert!(!terminal.allow_prompt(op, false));
            }
            assert!(src.allow_prompt("agent.reply", true));
            assert!(!src.allow_prompt("agent.reply", false));
        }
    }

    #[test]
    fn a_stripped_environment_cannot_disguise_the_gemini_parent_as_codex() {
        let tree = |pid| match pid {
            5 => Ok((4, "/tmp/other-wrapper".into())),
            4 => Ok((3, "/Applications/Gemini.app/Contents/Helpers/agy".into())),
            3 => Ok((1, "/Applications/Gemini.app/Contents/MacOS/Gemini".into())),
            2 => Ok((1, "/Applications/ChatGPT.app/Contents/MacOS/ChatGPT".into())),
            _ => Err(denied()),
        };
        assert_eq!(scan(5, tree), Some(Ancestor::Gemini));
        assert_eq!(scan(3, tree), Some(Ancestor::Gemini));
        assert_eq!(scan(2, tree), None);
    }

    #[test]
    fn stripped_claude_callers_are_excluded_even_behind_other_host_hints() {
        for caller in [
            "/Applications/Claude.app/Contents/MacOS/Claude",
            "/Volumes/External Apps/Claude.app/Contents/MacOS/Claude",
            "/opt/homebrew/bin/claude",
            "/tmp/bin/claude-code",
            "/example/.local/share/claude/versions/2.1.3",
        ] {
            let tree = |pid| match pid {
                6 => Ok((5, "/bin/zsh".into())),
                5 => Ok((4, "/Applications/Gemini.app/Contents/Helpers/agy".into())),
                4 => Ok((3, "/Applications/ChatGPT.app/Contents/MacOS/ChatGPT".into())),
                3 => Ok((1, caller.into())),
                _ => panic!("unexpected parent lookup"),
            };
            assert_eq!(scan(6, tree), Some(Ancestor::Claude), "{caller}");
            assert_eq!(scan(3, tree), Some(Ancestor::Claude), "{caller}");
        }
    }

    #[test]
    fn hints_are_bounded_and_never_inferred_from_similar_paths() {
        for other in [
            "/tmp/NotClaude.app/Contents/MacOS/Claude",
            "/tmp/Claude.app/Contents/MacOS/Other",
            "/tmp/claude-code-wrapper",
            "/tmp/claude/versions/runner",
            "/tmp/versions/2.1.3",
            "/tmp/.claude/bin/node",
        ] {
            assert_eq!(scan(2, |_| Ok((1, other.into()))), None, "{other}");
        }
        assert_eq!(scan(1, |_| panic!("launchd")), None);
        assert_eq!(scan(2, |_| Err(denied())), None);
        let mut seen = 0;
        assert_eq!(
            scan(20, |pid| {
                seen += 1;
                Ok((pid - 1, "/bin/sh".into()))
            }),
            None
        );
        assert_eq!(seen, 6);
    }
}
