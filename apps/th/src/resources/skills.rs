use super::{filter, links, remote};
use crate::{Error, Result, Workspace, git, guidance, page, workspace};
use clap::ArgMatches;
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, HashSet},
    env, fs,
    io::Read,
    path::{Path, PathBuf},
};

pub(super) fn meta(path: &Path) -> Option<(String, String)> {
    valid_metadata(&read_skill(path)?)
}

pub(crate) fn read_skill(path: &Path) -> Option<String> {
    use rustix::fs::{Mode, OFlags, open};
    let file = fs::File::from(
        open(
            path,
            OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC,
            Mode::empty(),
        )
        .ok()?,
    );
    let target = file.metadata().ok()?;
    if !target.is_file() || target.len() > 1024 * 1024 {
        return None;
    }
    let mut text = String::new();
    file.take(1024 * 1024 + 1).read_to_string(&mut text).ok()?;
    (text.len() <= 1024 * 1024).then_some(text)
}

pub use th_resources::valid_metadata;

fn keywords(path: &Path) -> String {
    let Some(front) = read_skill(path).and_then(|raw| th_resources::frontmatter(&raw)) else {
        return String::new();
    };
    let mut terms = Vec::new();
    for group in [&front, &front["metadata"]] {
        for key in ["keywords", "tags"] {
            if let Some(list) = group[key].as_sequence() {
                terms.extend(list.iter().filter_map(|v| v.as_str()));
            } else if let Some(text) = group[key].as_str() {
                terms.push(text);
            }
        }
    }
    terms.join(" ")
}

fn inspect_source(
    root: &Path,
    w: Option<&Workspace>,
    diagnose: &impl Fn(&str) -> bool,
) -> Option<Value> {
    let guide = read_skill(&root.join("SKILL.md"))?;
    let (name, description) = valid_metadata(&guide)?;
    let mut row = json!({"name":name,"description":description,"source":root,"entries":[]});
    if diagnose(&name) {
        row["guide"] = json!(root.join("SKILL.md"));
        row["readiness"] =
            super::readiness::diagnose(&name, root, &guide, w.map(|ws| ws.root.as_path()));
    }
    Some(row)
}

struct Inventory {
    rows: Vec<Value>,
    instructions: Vec<Value>,
    project_entries: Vec<Value>,
    warnings: Vec<Value>,
}

fn instruction(dir: &Path, docs: &mut Vec<Value>) {
    for file in ["AGENTS.override.md", "AGENTS.md"] {
        let path = dir.join(file);
        if path.is_file() && !docs.contains(&json!(path)) {
            docs.push(json!(path));
            break;
        }
    }
}

fn sources(
    w: Option<&Workspace>,
    survey: bool,
    diagnose: impl Fn(&str) -> bool,
) -> Result<Inventory> {
    let home = workspace::home()?;
    let cwd = env::current_dir()?;
    let base = w.map_or(cwd.as_path(), |ws| ws.root.as_path());
    let mut dirs = vec![(home.join(".agents/skills"), "user")];
    let mut docs = Vec::new();
    let mut project_entries = Vec::new();
    let mut warnings = Vec::new();
    let codex = env::var_os("CODEX_HOME").map_or_else(|| home.join(".codex"), PathBuf::from);
    let profiles = [home.join(".claude"), guidance::claude_config(&home)]
        .map(|dir| dir.canonicalize().unwrap_or(dir));
    instruction(&codex, &mut docs);
    let start = if cwd.starts_with(base) { &cwd } else { base };
    // A task worktree may sit inside the main checkout. Include its own
    // instructions and the enclosing harness, never the other checkout's files.
    let project = start
        .ancestors()
        .take_while(|dir| *dir != home && (w.is_none() || *dir != base))
        .find(|dir| dir.join(".git").exists());
    for dir in start.ancestors() {
        if project.is_some_and(|root| !dir.starts_with(root) && dir != base) {
            continue;
        }
        instruction(dir, &mut docs);
        if dir == home {
            break;
        }
        let origin = if project.is_some_and(|root| dir.starts_with(root)) {
            "project"
        } else {
            "workspace"
        };
        dirs.push((dir.join(".agents/skills"), origin));
        if w.is_some() || project.is_some() || dir == start {
            let scope = if w.is_none() { "project" } else { origin };
            if survey {
                project_entries.extend(guidance::project_entries(dir, scope));
            }
            // Only project declarations participate. A user's Claude profile
            // remains metadata-only, even when explicitly kept in a checkout.
            let claude = dir.join(".claude");
            if !profiles.contains(&claude) && claude.symlink_metadata().is_ok_and(|m| m.is_dir()) {
                dirs.push((dir.join(guidance::CLAUDE_SKILLS), scope));
            }
        }
        if dir == base && w.is_some() || w.is_none() && Some(dir) == project {
            break;
        }
    }
    let mut skills = scan_sources(&dirs, &profiles, w, &diagnose, &mut warnings);
    installation_status(&mut skills, &home, w, &mut warnings);
    warnings.sort_by_key(Value::to_string);
    Ok(Inventory {
        rows: skills,
        instructions: docs,
        project_entries,
        warnings,
    })
}

fn scan_sources(
    dirs: &[(PathBuf, &str)],
    profiles: &[PathBuf],
    w: Option<&Workspace>,
    diagnose: &impl Fn(&str) -> bool,
    warnings: &mut Vec<Value>,
) -> Vec<Value> {
    let mut by_source = BTreeMap::new();
    // A Claude alias may name another in-scope package, never add a new
    // discovery root. Keep existing user-managed .agents links independent.
    let in_scope = |target: &Path| {
        dirs.iter()
            .any(|(d, origin)| *origin != "user" && d == target)
    };
    let private = |target: &Path| profiles.iter().any(|profile| target.starts_with(profile));
    for (dir, origin) in dirs {
        let claude = dir.ends_with(guidance::CLAUDE_SKILLS);
        // A project can redirect either .agents or skills. Reject private
        // directory aliases before even enumerating the user's package names.
        if *origin != "user"
            && (dir.is_symlink() || dir.parent().is_some_and(Path::is_symlink))
            && !dir
                .canonicalize()
                .is_ok_and(|p| !private(&p) && (!claude || in_scope(&p)))
        {
            warnings.push(json!({"path":dir,"code":"UNREADABLE_DIRECTORY"}));
            continue;
        }
        let entries = match fs::read_dir(dir) {
            Ok(it) => it,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound && !dir.is_symlink() => continue,
            Err(_) => {
                warnings.push(json!({"path":dir,"code":"UNREADABLE_DIRECTORY"}));
                continue;
            }
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.to_str().is_none() {
                warnings.push(json!({"path":dir,"code":"NON_UTF8_SKILL"}));
                continue;
            }
            if !(path.is_symlink() || path.is_dir()) {
                continue;
            }
            let Ok(real) = path.canonicalize() else {
                warnings.push(
                    json!({"path":path,"code":"BROKEN_LINK","points_to":fs::read_link(&path).ok().filter(|p|p.to_str().is_some())}),
                );
                continue;
            };
            if real.to_str().is_none() {
                warnings.push(json!({"path":path,"code":"NON_UTF8_SKILL"}));
                continue;
            }
            if (*origin != "user" && path != real && private(&real))
                || (claude && !real.parent().is_some_and(in_scope))
            {
                warnings.push(json!({"path":path,"code":"INVALID_SKILL"}));
                continue;
            }
            let row = match by_source.entry(real) {
                std::collections::btree_map::Entry::Occupied(found) => found.into_mut(),
                std::collections::btree_map::Entry::Vacant(slot) => {
                    let Some(row) = inspect_source(slot.key(), w, diagnose) else {
                        warnings.push(json!({"path":path,"code":"INVALID_SKILL"}));
                        continue;
                    };
                    slot.insert(row)
                }
            };
            if let Some(entries) = row["entries"].as_array_mut() {
                entries.push(json!({"path":path,"origin":origin}));
            }
        }
    }
    let mut skills = by_source.into_values().collect::<Vec<_>>();
    for row in &mut skills {
        row["entries"]
            .as_array_mut()
            .unwrap()
            .sort_by_key(Value::to_string);
    }
    skills.sort_by_key(|r| r["name"].to_string());
    skills
}

fn installation_status(
    skills: &mut [Value],
    home: &Path,
    w: Option<&Workspace>,
    warnings: &mut Vec<Value>,
) {
    for group in skills.chunk_by_mut(|a, b| a["name"] == b["name"]) {
        let name = group[0]["name"].as_str().unwrap().to_owned();
        let duplicate = group.len() > 1;
        if duplicate {
            warnings.push(json!({"code":"DUPLICATE_SKILL","name":name}));
        }
        // External metadata can contain arbitrary names. Never treat these as paths.
        let target = links::valid_name(&name).then(|| home.join(".agents/skills").join(&name));
        let occupied = target
            .as_ref()
            .is_some_and(|p| p.is_symlink() || p.exists());
        let current = target.as_ref().and_then(|p| p.canonicalize().ok());
        let direct = target.as_ref().and_then(|p| {
            fs::read_link(p)
                .ok()
                .map(|dest| links::destination(p, &dest))
        });
        let workspace_link = direct.as_ref().is_some_and(|dest| {
            w.is_some_and(|ws| ws.root.join(".agents/skills").join(&name) == *dest)
        });
        for row in group {
            let entries = row["entries"].as_array().unwrap();
            let user = entries.iter().find(|e| e["origin"] == "user");
            let installed = user.is_some();
            let in_workspace = w.is_some_and(|ws| {
                entries.iter().any(|e| {
                    e["path"].as_str().is_some_and(|p| {
                        Path::new(p).parent() == Some(ws.root.join(".agents/skills").as_path())
                    })
                })
            });
            let workspace_source = in_workspace
                && target.is_some()
                && name != "th"
                && w.is_some_and(|ws| {
                    let path = ws.root.join(".agents/skills").join(&name);
                    json!(path) == row["source"] && links::check_source(&path, &name).is_ok()
                });
            if in_workspace && !workspace_source {
                warnings
                    .push(json!({"code":"SKILL_NOT_LINKABLE","name":name,"source":row["source"]}));
            }
            let blocked = occupied && current.as_ref().is_none_or(|p| json!(p) != row["source"]);
            let installation = if let Some(entry) = user {
                if Path::new(entry["path"].as_str().unwrap()).is_symlink() {
                    "linked"
                } else {
                    "user"
                }
            } else if blocked {
                "conflict"
            } else if workspace_source {
                "available"
            } else {
                "local"
            };
            if blocked && !duplicate {
                warnings.push(json!({"code":"SKILL_TARGET_OCCUPIED","name":name,"path":target,"source":row["source"]}));
            }
            row["workspace_source"] = json!(workspace_source);
            row["workspace_link"] = json!(installed && !blocked && workspace_link);
            row["installed"] = json!(installed);
            row["installation"] = json!(installation);
            row["target"] = json!(target);
            row["conflict"] = json!(duplicate || blocked);
            if (duplicate || blocked)
                && let Some(report) = row.get_mut("readiness")
            {
                report["status"] = json!("blocked");
                report["issues"]
                    .as_array_mut()
                    .unwrap()
                    .push(json!("source_conflict"));
            }
        }
    }
}
fn resources(root: &Path, dir: &Path, all: &mut Vec<PathBuf>) -> Result<()> {
    for ent in fs::read_dir(dir)? {
        let ent = ent?;
        if ent.file_type()?.is_dir() {
            resources(root, &ent.path(), all)?;
        } else {
            all.push(ent.path().strip_prefix(root).unwrap().to_path_buf());
        }
    }
    Ok(())
}
fn focused(
    name: &str,
    w: Option<&Workspace>,
    mut rows: Vec<Value>,
    mut warnings: Vec<Value>,
) -> Result<Value> {
    if !links::valid_name(name) {
        return Err(Error::input("INVALID_SKILL", "Use an exact Skill name"));
    }
    rows.retain(|r| r["name"] == name);
    for row in &mut rows {
        row.as_object_mut().unwrap().remove("description");
    }
    warnings.retain(|v| {
        v["name"] == name
            || v["code"] == "UNREADABLE_DIRECTORY"
            || v["path"].as_str().and_then(|p| Path::new(p).file_name()) == Some(name.as_ref())
    });
    if rows.is_empty() {
        warnings.push(json!({
            "code": "SKILL_NOT_FOUND",
            "name": name,
            "message": "No matching Skill source found. Use th skill list to find its name. Check an executable separately on the target PATH."
        }));
    }
    Ok(json!({"name":name,"workspace":w.map(|ws| &ws.root),"skills":rows,"warnings":warnings}))
}

pub fn inspect(op: &str, m: &ArgMatches, w: Option<&Workspace>) -> Result<Value> {
    let skill = if op == "doctor" {
        m.get_one::<String>("skill")
    } else {
        None
    };
    let Inventory {
        mut rows,
        instructions,
        project_entries,
        warnings,
    } = sources(w, op == "doctor" && skill.is_none(), |n| {
        op == "doctor" && skill.is_none_or(|wanted| wanted == n)
    })?;
    if let Some(name) = skill {
        return focused(name, w, rows, warnings);
    }
    match op {
        "doctor" => {
            let tools = workspace::home()?.join(".th");
            let summary = json!({
                "sources":rows.len(),
                "blocked":rows.iter().filter(|r|r["readiness"]["status"]=="blocked").count(),
                "unverified":rows.iter().filter(|r|r["readiness"]["status"]=="unverified").count(),
                "workspace_links":rows.iter().filter(|r|r["workspace_link"]==true).count(),
                "installed":rows.iter().filter(|r|r["installed"]==true).count(),
                "conflicts":rows.iter().filter(|r|r["conflict"]==true).map(|r| r["name"].as_str()).collect::<HashSet<_>>().len(),
                "broken_links":warnings.iter().filter(|w| w["code"]=="BROKEN_LINK").count(),
            });
            let guidance = crate::guidance::inspect(crate::cli::VERSION)?;
            let mut warnings = warnings;
            if let Some(warning) = guidance.get("warning") {
                warnings.push(warning.clone());
            }
            let mut info = json!({"agent_entries":crate::guidance::entries(&workspace::home()?),"guidance":guidance,"cli_version":crate::cli::VERSION,"executable":env::current_exe()?,"managed":crate::update::managed(),
 "git":git(&env::current_dir()?,&["--version"]).ok().map(|v|v.trim().to_owned()),"instructions":instructions,"project_entries":project_entries,"workspace":w.map(|ws|&ws.root),
 "mode":w.map(|ws|&ws.binding.mode),"connections":workspace::config()?["teams"].as_object().map_or(0,serde_json::Map::len),
 "official_skill":rows.iter().filter(|r|r["name"]=="th").map(|v|json!({"source":v["source"],"managed":tools.join("current/skills/th").canonicalize().is_ok_and(|d|json!(d)==v["source"])})).collect::<Vec<_>>(),
 "skill_summary":summary,"skills":rows,"warnings":warnings});
            if let Some(name) = m.get_one::<String>("repo") {
                info["repository"] = json!(remote(name)?);
            }
            Ok(info)
        }
        "skill.show" => {
            let name = m.get_one::<String>("name").unwrap();
            let dir = m
                .get_one::<String>("source")
                .map(fs::canonicalize)
                .transpose()?;
            rows.retain(|r| {
                r["name"] == name.as_str() && dir.as_ref().is_none_or(|p| r["source"] == json!(p))
            });
            if rows.len() != 1 {
                return Err(Error::input(
                    "SKILL_SOURCE_REQUIRED",
                    "Choose exactly one available skill using --source",
                )
                .data(json!({"candidates":rows})));
            }
            let mut row = rows.remove(0);
            let root = Path::new(row["source"].as_str().unwrap());
            let mut all = Vec::new();
            resources(root, root, &mut all)?;
            all.sort();
            let content = read_skill(&root.join("SKILL.md"))
                .ok_or_else(|| Error::input("INVALID_SKILL", "Check the selected Skill source"))?;
            row["content"] = json!(content);
            row["resources"] = json!(all);
            Ok(row)
        }
        _ => {
            if op == "skill.search" {
                for row in &mut rows {
                    let path = Path::new(row["source"].as_str().unwrap()).join("SKILL.md");
                    row["keywords"] = json!(keywords(&path));
                }
                filter(&mut rows, m);
            }
            let mut result = page(m, rows)?;
            result["warnings"] = json!(warnings);
            Ok(result)
        }
    }
}

// Compare only real files in a bounded Skill tree. A skipped file must never
// result in an "identical" verdict. Report relative paths, never file contents.
fn manifest(root: &Path) -> Option<BTreeMap<PathBuf, (bool, Vec<u8>)>> {
    use std::io::Read;
    use std::os::unix::fs::PermissionsExt;
    if root.is_symlink()
        || !root.is_dir()
        || !root
            .join("SKILL.md")
            .symlink_metadata()
            .is_ok_and(|meta| meta.is_file())
    {
        return None;
    }
    let mut result = BTreeMap::new();
    let mut pending = vec![root.to_path_buf()];
    let mut budget = 16 * 1024 * 1024_u64;
    let mut entries = 0;
    while let Some(dir) = pending.pop() {
        for item in fs::read_dir(dir).ok()? {
            let item = item.ok()?;
            entries += 1;
            if entries > 1024 {
                return None;
            }
            let path = item.path();
            let kind = item.file_type().ok()?;
            if kind.is_dir() {
                pending.push(path);
                continue;
            }
            let relative = path.strip_prefix(root).ok()?;
            if !kind.is_file() || relative.to_str().is_none() {
                return None;
            }
            let file = fs::File::open(&path).ok()?;
            let exec = file.metadata().ok()?.permissions().mode() & 0o111 != 0;
            let mut bytes = Vec::new();
            file.take(budget + 1).read_to_end(&mut bytes).ok()?;
            budget = budget.checked_sub(bytes.len() as u64)?;
            result.insert(relative.to_owned(), (exec, bytes));
        }
    }
    result.contains_key(Path::new("SKILL.md")).then_some(result)
}

pub(super) fn compare_sources(old: &Path, new: &Path) -> Value {
    let Some((current, workspace)) = manifest(old).zip(manifest(new)) else {
        return json!({"identical":null,"reason":"Comparison needs readable, bounded Skill packages with regular files"});
    };
    let only_current = current
        .keys()
        .filter(|p| !workspace.contains_key(*p))
        .collect::<Vec<_>>();
    let only_workspace = workspace
        .keys()
        .filter(|p| !current.contains_key(*p))
        .collect::<Vec<_>>();
    let modified = current
        .keys()
        .filter(|p| workspace.get(*p).is_some_and(|v| v != &current[*p]))
        .collect::<Vec<_>>();
    json!({"identical":only_current.is_empty() && only_workspace.is_empty() && modified.is_empty(),
        "only_current":only_current,"only_workspace":only_workspace,"modified":modified})
}
