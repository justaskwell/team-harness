//! Read only the guide. The caller supplies the file view (one source or the proposed tree).
use percent_encoding::percent_decode_str;
use pulldown_cmark::{Event, Options, Parser, Tag};
use rustix::fs::{Access, AtFlags, FileType, Mode, OFlags, access, open, openat, statat};
use serde::Serialize;
use serde_json::{Value, json};
use std::{
    collections::BTreeSet,
    env,
    path::{Component, Path},
};

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum State {
    Present,
    Missing,
    Unverified,
}

const LIMIT: usize = 128;
const CHECKS: [&str; 2] = ["scripts/check.py", "check.py"];

// Resolve in the logical tree, including sibling packages, before consulting either
// source. A path outside shared scope must never cause a filesystem probe.
fn target(package: &str, path: &str) -> Option<String> {
    if path.starts_with(['/', '~', '$']) || path.contains([':', '\\', '?']) {
        return None;
    }
    let mut parts: Vec<_> = package.split('/').collect();
    let mut descending = false;
    for part in path.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                // Resolving a/../x needs knowledge of whether a is a link.
                if descending {
                    return None;
                }
                parts.pop()?;
            }
            s if [".git", ".local", "repositories"]
                .iter()
                .any(|p| p.eq_ignore_ascii_case(s)) =>
            {
                return None;
            }
            s => {
                descending = true;
                parts.push(s);
            }
        }
    }
    let joined = parts.join("/");
    th_resources::allowed(&joined).then_some(joined)
}

fn inline_file(text: &str) -> bool {
    let path = text.strip_prefix("./").unwrap_or(text);
    !path.contains(char::is_whitespace)
        && !path.contains(['<', '>', '*', '$', '{', '}'])
        && !path.ends_with('/')
        && ["scripts/", "references/", "assets/"]
            .iter()
            .any(|prefix| path.starts_with(prefix))
}

fn tool(name: &str) -> State {
    let Some(path) = env::var_os("PATH") else {
        return State::Unverified;
    };
    for dir in env::split_paths(&path).filter(|d| d.is_absolute()) {
        let exe = dir.join(name);
        if exe.is_file() && access(&exe, Access::EXEC_OK).is_ok() {
            return State::Present;
        }
    }
    State::Missing
}

// th-tools and th-files are optional strings in the standard Skill metadata map.
fn declarations<'a>(
    meta: &'a serde_yaml_ng::Value,
    key: &str,
    issues: &mut Vec<&'static str>,
) -> &'a str {
    match meta.get(key) {
        None => "",
        Some(v) => v.as_str().unwrap_or_else(|| {
            issues.push("invalid_declaration");
            ""
        }),
    }
}

fn references(package: &str, markdown: &str, declared: &str) -> BTreeSet<Option<String>> {
    let mut refs = BTreeSet::new();
    for path in declared.split_whitespace() {
        refs.insert(target(package, path));
        if refs.len() > LIMIT {
            return refs;
        }
    }
    for event in Parser::new_ext(markdown, Options::ENABLE_YAML_STYLE_METADATA_BLOCKS) {
        if refs.len() > LIMIT {
            break;
        }
        match event {
            Event::Start(Tag::Link { dest_url, .. } | Tag::Image { dest_url, .. }) => {
                let raw = dest_url.split(['#', '?']).next().unwrap_or_default();
                if raw.is_empty()
                    || raw.ends_with('/')
                    || raw.contains("://")
                    || raw.starts_with("mailto:")
                {
                    continue;
                }
                refs.insert(
                    percent_decode_str(raw)
                        .decode_utf8()
                        .ok()
                        .and_then(|s| target(package, &s)),
                );
            }
            Event::Code(path) if inline_file(&path) => {
                refs.insert(target(package, &path));
            }
            _ => {}
        }
    }
    refs
}

pub(crate) fn inspect(
    name: &str,
    markdown: &str,
    file: impl FnMut(&str) -> State,
    local: bool,
) -> Value {
    inspect_package(&format!(".agents/skills/{name}"), markdown, file, local)
}

fn inspect_package(
    package: &str,
    markdown: &str,
    mut file: impl FnMut(&str) -> State,
    local: bool,
) -> Value {
    let mut issues = Vec::new();
    let front = th_resources::frontmatter(markdown).unwrap_or_default();
    let meta = &front["metadata"];
    let mut names = BTreeSet::new();
    for item in declarations(meta, "th-tools", &mut issues).split_whitespace() {
        if names.len() == LIMIT {
            issues.push("limit_reached");
            break;
        }
        if item.len() <= 80
            && item.starts_with(|c: char| c.is_ascii_alphanumeric())
            && item
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || b"._+-".contains(&c))
        {
            names.insert(item);
        } else if !issues.contains(&"invalid_tool") {
            issues.push("invalid_tool");
        }
    }
    let mut blocked = false;
    let tools: Vec<_> = names
        .into_iter()
        .map(|program| {
            let status = if local {
                tool(program)
            } else {
                State::Unverified
            };
            blocked |= status == State::Missing;
            json!({"name":program,"status":status})
        })
        .collect();
    let refs = references(
        package,
        markdown,
        declarations(meta, "th-files", &mut issues),
    );
    if refs.len() > LIMIT {
        issues.push("limit_reached");
    }
    let references: Vec<_> = refs
        .into_iter()
        .take(LIMIT)
        .map(|path| {
            let (scope, status) = match path.as_deref() {
                Some(p) => (
                    if Path::new(p).starts_with(package) {
                        "package"
                    } else {
                        "workspace"
                    },
                    file(p),
                ),
                None => ("external", State::Unverified),
            };
            blocked |= status == State::Missing;
            json!({"path":path,"scope":scope,"status":status})
        })
        .collect();
    let mut check = json!({"executed":false,"status":"not_found","path":null});
    for path in CHECKS {
        let status = match file(&format!("{package}/{path}")) {
            State::Present => "available",
            State::Unverified => "unverified",
            State::Missing => continue,
        };
        check = json!({"executed":false,"status":status,"path":path});
        if status == "available" {
            break;
        }
    }
    json!({"status":if blocked {"blocked"} else {"unverified"},
           "check":check,"references":references,"tools":tools,"issues":issues})
}

// Probe metadata from the verified root down. Never open a referenced file,
// cross a link or inspect a checkout nested under an otherwise shared path.
pub(crate) fn disk(root: &Path, path: &Path) -> State {
    let dir_flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC | OFlags::NOFOLLOW;
    let Ok(mut dir) = open(root, dir_flags, Mode::empty()) else {
        return State::Unverified;
    };
    let mut parts = path.components().peekable();
    while let Some(component) = parts.next() {
        let Component::Normal(part) = component else {
            return State::Unverified;
        };
        if parts.peek().is_none() {
            return match statat(&dir, part, AtFlags::SYMLINK_NOFOLLOW) {
                Ok(s) if FileType::from_raw_mode(s.st_mode) == FileType::RegularFile => {
                    State::Present
                }
                Err(rustix::io::Errno::NOENT) => State::Missing,
                _ => State::Unverified,
            };
        }
        dir = match openat(&dir, part, dir_flags, Mode::empty()) {
            Ok(child) => child,
            Err(rustix::io::Errno::NOENT) => return State::Missing,
            Err(_) => return State::Unverified,
        };
        if !matches!(
            statat(&dir, ".git", AtFlags::SYMLINK_NOFOLLOW),
            Err(rustix::io::Errno::NOENT)
        ) {
            return State::Unverified;
        }
    }
    State::Unverified
}

pub(super) fn diagnose(name: &str, root: &Path, markdown: &str, workspace: Option<&Path>) -> Value {
    let shared = format!(".agents/skills/{name}");
    let work = workspace.filter(|w| w.join(&shared) == root);
    let package = match root.parent() {
        Some(p) if p.ends_with(crate::guidance::CLAUDE_SKILLS) => {
            format!("{}/{name}", crate::guidance::CLAUDE_SKILLS)
        }
        _ => shared,
    };
    inspect_package(
        &package,
        markdown,
        |path| {
            if let Ok(rel) = Path::new(path).strip_prefix(&package) {
                disk(root, rel)
            } else {
                work.map_or(State::Unverified, |w| disk(w, Path::new(path)))
            }
        },
        true,
    )
}
