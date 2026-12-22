//! Execute the selected program directly. execvp can silently start /bin/sh
//! on ENOEXEC, so both modes use the native non-searching system calls.
use super::supervise;
use crate::{Error, Result, secrets::Table};
use clap::ArgMatches;
use nix::{errno::Errno, unistd::execve};
use serde_json::{Value, json};
use std::{
    env,
    ffi::{CStr, CString, OsStr, OsString},
    os::unix::ffi::OsStrExt,
    process::Command,
    sync::{Arc, atomic::AtomicBool},
};
use zeroize::Zeroizing;

const CONTEXT: &str = "TH_SECRETS_CONTEXT";
const PRIVATE: [&str; 3] = ["TH_SECRETS_KEK", "TH_TEST_SECRETS_KEY", "TH_TEST_SESSION"];

// A marker protects against accidental inheritance. The caller controls its
// environment, so this cannot isolate a hostile program under the same user.
pub(super) fn check(table: &Table) -> Result<()> {
    if env::var_os(CONTEXT).is_some_and(|parent| parent != OsStr::new(&table.binding)) {
        return Err(Error::new(
            4,
            "SECRETS_CONTEXT_MISMATCH",
            "This shell inherited another team's or account's Secrets. Start in a fresh terminal.",
        ));
    }
    Ok(())
}

fn managed(table: &Table) -> impl Iterator<Item = (&str, &str)> {
    std::iter::once((CONTEXT, table.binding.as_str())).chain(
        table
            .entries
            .iter()
            .map(|(k, v)| (k.as_str(), v.value.as_str())),
    )
}

// Scheduled tasks have their own restricted base environment.
pub(crate) fn inject(command: &mut Command, table: &Table) -> Result<()> {
    check(table)?;
    for name in PRIVATE {
        command.env_remove(name);
    }
    for (name, value) in managed(table) {
        // env_clear removes inherited host variables. Only the scheduler's
        // explicit base values take precedence, including empty strings.
        if !command
            .get_envs()
            .any(|(key, v)| key == name && v.is_some())
        {
            command.env(name, value);
        }
    }
    Ok(())
}

fn environment(table: &Table) -> Result<Zeroizing<Vec<CString>>> {
    let mut lines = Zeroizing::new(Vec::new());
    let mut add = |key: &[u8], value: &[u8]| -> Result<()> {
        // Include room for '=' and the trailing NUL before copying plaintext.
        let mut line = Vec::with_capacity(key.len() + value.len() + 2);
        line.extend_from_slice(key);
        line.push(b'=');
        line.extend_from_slice(value);
        lines.push(CString::new(line).map_err(|_| launch_error(Errno::EINVAL))?);
        Ok(())
    };
    for (key, value) in env::vars_os() {
        if !key
            .to_str()
            .is_some_and(|k| k == CONTEXT || PRIVATE.contains(&k))
        {
            add(key.as_bytes(), value.as_bytes())?;
        }
    }
    for (key, value) in managed(table) {
        if key == CONTEXT || env::var_os(key).is_none() {
            add(key.as_bytes(), value.as_bytes())?;
        }
    }
    Ok(lines)
}

pub(super) fn report(table: &Table) -> Value {
    let names = table.entries.keys().collect::<Vec<_>>();
    let collisions = names
        .iter()
        .filter(|k| env::var_os(k).is_some())
        .collect::<Vec<_>>();
    json!({
        "team":table.team, "revision":table.revision, "checked_at":table.checked_at,
        "freshness":"unknown", "names":names, "collisions":collisions,
        "started":false, "stage":"preview",
    })
}

pub(super) fn launch_error(reason: Errno) -> Error {
    let (exit, code, message) = match reason {
        Errno::ENOENT | Errno::ENOTDIR => (
            127,
            "PROGRAM_NOT_FOUND",
            "Check the program path or interpreter.",
        ),
        Errno::EACCES | Errno::EPERM | Errno::ENOEXEC => (
            126,
            "PROGRAM_NOT_EXECUTABLE",
            "Check executable permissions. Give scripts a shebang or name the interpreter explicitly.",
        ),
        Errno::E2BIG => (
            126,
            "LAUNCH_TOO_LARGE",
            "Reduce the size of the arguments or environment.",
        ),
        _ => (
            1,
            "LAUNCH_FAILED",
            "Check the executable and the OS launch limits.",
        ),
    };
    Error::new(exit, code, message).data(json!({"started":false,"stage":"launch"}))
}

// Try the candidates themselves, including relative and empty PATH entries.
// A successful launch can only happen once. A malformed executable is final.
pub(super) fn search<T>(
    program: &CStr,
    mut start: impl FnMut(&CStr) -> nix::Result<T>,
) -> Result<T> {
    if program.to_bytes().is_empty() {
        return Err(launch_error(Errno::ENOENT));
    }
    if program.to_bytes().contains(&b'/') {
        return start(program).map_err(launch_error);
    }
    let path = env::var_os("PATH").unwrap_or_else(|| "/usr/bin:/bin".into());
    let mut failure = Errno::ENOENT;
    for dir in env::split_paths(&path) {
        let file = dir.join(OsStr::from_bytes(program.to_bytes()));
        let file =
            CString::new(file.as_os_str().as_bytes()).map_err(|_| launch_error(Errno::EINVAL))?;
        match start(&file) {
            Err(Errno::ENOENT | Errno::ENOTDIR) => {}
            Err(Errno::EACCES) => failure = Errno::EACCES,
            outcome => return outcome.map_err(launch_error),
        }
    }
    Err(launch_error(failure))
}

pub(super) fn run(m: &ArgMatches, table: Table) -> Result<Value> {
    check(&table)?;
    let argv = m
        .get_many::<OsString>("program")
        .unwrap()
        .map(|a| CString::new(a.as_bytes()).map_err(|_| launch_error(Errno::EINVAL)))
        .collect::<Result<Vec<_>>>()?;
    let vars = environment(&table)?;
    let result = m.get_flag("json").then(|| report(&table));
    drop(table);
    if let Some(result) = result {
        return supervise::run(&argv, vars, result);
    }
    // Rust starts with SIGPIPE ignored. A caught signal becomes default on
    // execve, as expected by programs writing to a closed pipeline.
    signal_hook::flag::register(
        signal_hook::consts::SIGPIPE,
        Arc::new(AtomicBool::default()),
    )?;
    match search(&argv[0], |file| execve(file, &argv, &vars))? {}
}

// A child exit in 2..=6 must not change the JSON envelope to a th category
// such as "access_required".
pub(crate) fn exit_code(error: &Error) -> u8 {
    if error.code == "PROGRAM_FAILED" {
        let code = error.data["exit_code"]
            .as_u64()
            .or_else(|| error.data["signal"].as_u64().map(|n| 128 + n));
        return code.and_then(|n| u8::try_from(n).ok()).unwrap_or(1);
    }
    error.exit
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn restricted_tasks_keep_explicit_values_and_fill_only_gaps() {
        let entries = ["EXISTING", "EMPTY", "ADDED"]
            .into_iter()
            .map(|name| {
                (
                    name.to_owned(),
                    th_secrets::Entry {
                        id: name.to_owned(),
                        value: "synthetic".into(),
                    },
                )
            })
            .collect();
        let table = Table {
            entries,
            revision: "1".into(),
            team: "demo".into(),
            binding: "test-grant".into(),
            checked_at: String::new(),
        };
        let mut cmd = Command::new("example");
        cmd.env_clear().env("EXISTING", "task").env("EMPTY", "");
        inject(&mut cmd, &table).unwrap();
        let get = |key: &str| {
            cmd.get_envs()
                .find(|(k, _)| *k == key)
                .and_then(|(_, v)| v)
                .and_then(OsStr::to_str)
        };
        assert_eq!(get("EXISTING"), Some("task"));
        assert_eq!(get("EMPTY"), Some(""));
        assert_eq!(get("ADDED"), Some("synthetic"));
        assert_eq!(get("HOME"), None);
    }
}
