use crate::{Error, Result, Workspace, git, page, runtime::capture, workspace};
use clap::ArgMatches;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, HashSet},
    env, fs,
    path::{Component, Path, PathBuf},
    process::Command,
};

fn meta(path: &Path) -> Option<(String, String)> {
    let target = path.metadata().ok()?;
    if !target.is_file() || target.len() > 1024 * 1024 {
        return None;
    }
    let raw = fs::read_to_string(path).ok()?;
    let text = raw.replace("\r\n", "\n");
    let (header, _) = text.strip_prefix("---\n")?.split_once("\n---")?;
    let value: Value = serde_yaml_ng::from_str(header).ok()?;
    let name = value["name"].as_str()?.trim();
    let purpose = value["description"].as_str()?.trim();
    if name.is_empty() || purpose.is_empty() {
        return None;
    }
    Some((name.to_owned(), purpose.to_owned()))
}
fn sources(w: Option<&Workspace>) -> Result<(Vec<Value>, Vec<Value>, Vec<Value>)> {
    let home = workspace::home()?;
    let cwd = env::current_dir()?;
    let base = w.map_or(cwd.as_path(), |ws| ws.root.as_path());
    let mut dirs = vec![(home.join(".agents/skills"), "user")];
    let mut docs = Vec::new();
    let mut warnings = Vec::new();
    let codex = env::var_os("CODEX_HOME").map_or_else(|| home.join(".codex"), PathBuf::from);
    for file in ["AGENTS.override.md", "AGENTS.md"] {
        let p = codex.join(file);
        if p.is_file() && !docs.contains(&json!(p)) {
            docs.push(json!(p));
            break;
        }
    }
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
        for file in ["AGENTS.override.md", "AGENTS.md"] {
            let p = dir.join(file);
            if p.is_file() && !docs.contains(&json!(p)) {
                docs.push(json!(p));
                break;
            }
        }
        if dir == home {
            break;
        }
        let origin = if project.is_some_and(|root| dir.starts_with(root)) {
            "project"
        } else {
            "workspace"
        };
        dirs.push((dir.join(".agents/skills"), origin));
        if dir == base && w.is_some() || w.is_none() && Some(dir) == project {
            break;
        }
    }
    let mut by_source = BTreeMap::new();
    for (dir, origin) in dirs {
        let entries = match fs::read_dir(&dir) {
            Ok(it) => it,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound && !dir.is_symlink() => continue,
            Err(_) => {
                warnings.push(json!({"path":dir,"code":"UNREADABLE_DIRECTORY"}));
                continue;
            }
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if !(path.is_dir() || path.is_symlink()) {
                continue;
            }
            let Ok(real) = path.canonicalize() else {
                warnings.push(json!({"path":path,"code":"BROKEN_LINK"}));
                continue;
            };
            let Some((name, desc)) = meta(&real.join("SKILL.md")) else {
                warnings.push(json!({"path":path,"code":"INVALID_SKILL"}));
                continue;
            };
            let row = by_source.entry(real.clone()).or_insert_with(
                || json!({"name":name,"description":desc,"source":real,"entries":[]}),
            );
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
    for group in skills.chunk_by(|a, b| a["name"] == b["name"]) {
        if group.len() > 1 {
            warnings.push(json!({"code":"DUPLICATE_SKILL","name":group[0]["name"]}));
        }
    }
    warnings.sort_by_key(Value::to_string);
    Ok((skills, docs, warnings))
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
pub fn inspect(op: &str, m: &ArgMatches, w: Option<&Workspace>) -> Result<Value> {
    let (mut rows, instructions, warnings) = sources(w)?;
    match op {
        "doctor" => {
            let tools = workspace::home()?.join(".th");
            let mut info = json!({"cli_version":crate::cli::VERSION,"executable":env::current_exe()?,"managed":crate::update::managed(),
 "git":git(&env::current_dir()?,&["--version"]).ok().map(|v|v.trim().to_owned()),"instructions":instructions,"workspace":w.map(|ws|&ws.root),
 "mode":w.map(|ws|&ws.binding["mode"]),"connections":workspace::config()?["teams"].as_object().map_or(0,serde_json::Map::len),
 "official_skill":rows.iter().filter(|r|r["name"]=="th").map(|v|json!({"source":v["source"],"managed":tools.join("current/skills/th").canonicalize().is_ok_and(|d|json!(d)==v["source"])})).collect::<Vec<_>>(),
 "skills":rows,"warnings":warnings});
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
            let content = fs::read_to_string(root.join("SKILL.md"))?;
            row["content"] = json!(content);
            row["resources"] = json!(all);
            Ok(row)
        }
        _ => {
            if op == "skill.search" {
                filter(&mut rows, m);
            }
            let mut result = page(m, rows)?;
            result["warnings"] = json!(warnings);
            Ok(result)
        }
    }
}
fn filter(items: &mut Vec<Value>, m: &ArgMatches) {
    let term = m.get_one::<String>("keyword").unwrap().to_lowercase();
    items.retain(|r| {
        ["name", "description"].iter().any(|k| {
            r[k].as_str()
                .is_some_and(|v| v.to_lowercase().contains(&term))
        })
    });
}
pub fn personal(op: &str, m: &ArgMatches, root: &Path) -> Result<Value> {
    if !matches!(op, "diff" | "status")
        || op == "diff" && m.get_flag("incoming")
        || op == "status" && (m.contains_id("preview") || m.contains_id("request"))
    {
        return Err(Error::new(
            3,
            "TEAM_REQUIRED",
            "Use an initialized team workspace",
        ));
    }
    let mut args = vec![
        "--literal-pathspecs",
        "status",
        "--porcelain=v1",
        "-z",
        "--no-renames",
        "-uall",
        "--",
    ];
    if op == "diff"
        && let Some(paths) = m.get_many::<String>("paths")
    {
        for p in paths {
            if Path::new(p)
                .components()
                .any(|c| !matches!(c, Component::Normal(_)))
            {
                return Err(Error::input("INVALID_PATH", "Use workspace-relative files"));
            }
            args.push(p);
        }
    }
    let changes = git(root, &args)?;
    let mut rows = Vec::new();
    for line in changes.split_terminator('\0') {
        let Some(path) = line.get(3..) else { continue };
        let mut row = json!({"path":path,"index":&line[..1],"working":&line[1..2]});
        if let Ok(metadata) = root.join(path).symlink_metadata() {
            row["bytes"] = json!(metadata.len());
            row["modified_ns"] = json!(
                metadata
                    .modified()?
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap_or_default()
                    .as_nanos()
                    .to_string()
            );
        }
        rows.push(row);
    }
    let mut result = page(m, rows)?;
    if op == "diff" {
        for row in result["items"].as_array_mut().into_iter().flatten() {
            let path = row["path"].as_str().unwrap_or_default().to_owned();
            if row["index"] == "?" {
                let file = root.join(&path);
                if file.symlink_metadata()?.is_file()
                    && row["bytes"].as_u64().is_some_and(|n| n <= 256 * 1024)
                {
                    let data = fs::read(file)?;
                    if !data.contains(&0) {
                        row["untracked"] = json!(String::from_utf8(data).ok());
                    }
                }
                if row["untracked"].is_null() {
                    row["omitted"] = json!("binary, link or over 256 KiB");
                }
                continue;
            }
            for (field, layer) in [("staged", "--cached"), ("unstaged", "--no-color")] {
                row[field] = json!(git(
                    root,
                    &[
                        "--literal-pathspecs",
                        "diff",
                        "--no-ext-diff",
                        "--no-textconv",
                        layer,
                        "--",
                        &path
                    ]
                )?);
            }
        }
    }
    result["mode"] = json!("personal");
    result["head"] = json!(git(root, &["rev-parse", "HEAD"])?.trim());
    Ok(result)
}

#[derive(Deserialize, Serialize, Debug)]
#[serde(deny_unknown_fields)]
struct Catalog {
    version: u32,
    repositories: Vec<Entry>,
}
#[derive(Deserialize, Serialize, Debug)]
#[serde(deny_unknown_fields)]
struct Entry {
    id: u64,
    name: String,
    description: String,
    url: String,
}
fn validate_name(name: &str) -> Result<()> {
    if name.split('/').count() != 2
        || name.split('/').any(|part| {
            part.is_empty()
                || part.starts_with('.')
                || part.starts_with('-')
                || part.to_ascii_lowercase().ends_with(".git")
                || !part
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
        })
    {
        return Err(Error::input(
            "INVALID_REPOSITORY",
            "Expected GitHub owner/name",
        ));
    }
    Ok(())
}
fn catalog(data: &[u8]) -> Result<Catalog> {
    let c: Catalog = serde_yaml_ng::from_slice(data).map_err(|_| {
        Error::input(
            "INVALID_CATALOG",
            "Check version, repositories and required catalog fields",
        )
    })?;
    if c.version != 1 {
        return Err(Error::input("CATALOG_VERSION", "Expected version 1"));
    }
    let (mut ids, mut names) = (HashSet::new(), HashSet::new());
    for e in &c.repositories {
        validate_name(&e.name)?;
        if e.id == 0
            || e.description.trim().is_empty()
            || e.url != format!("https://github.com/{}.git", e.name)
            || !ids.insert(e.id)
            || !names.insert(e.name.to_ascii_lowercase())
        {
            return Err(Error::input(
                "INVALID_CATALOG",
                "Check repository ID, name, description, URL and duplicates",
            )
            .data(json!({"name":e.name})));
        }
    }
    Ok(c)
}
pub fn validate_catalog(bytes: &[u8]) -> Result<()> {
    catalog(bytes).map(drop)
}

#[derive(Deserialize, Serialize)]
struct Remote {
    id: u64,
    full_name: String,
    description: Option<String>,
    default_branch: String,
    archived: bool,
}

// gh api --include writes the HTTP status and headers to stdout even on failure.
// Only the metadata of a successful response is decoded as JSON.
fn github_response(raw: &[u8]) -> (Option<u16>, &str, &[u8]) {
    let mut end = 0;
    for line in raw.split_inclusive(|&b| b == b'\n') {
        if matches!(line, b"\n" | b"\r\n") {
            let headers = str::from_utf8(&raw[..end]).unwrap_or_default();
            let mut fields = headers
                .lines()
                .next()
                .unwrap_or_default()
                .split_ascii_whitespace();
            let status = match (fields.next(), fields.next()) {
                (
                    Some("HTTP/1.0" | "HTTP/1.1" | "HTTP/2" | "HTTP/2.0" | "HTTP/3" | "HTTP/3.0"),
                    Some(s),
                ) if s.len() == 3 => s.parse().ok().filter(|s| (100..600).contains(s)),
                _ => None,
            };
            return (status, headers, &raw[end + line.len()..]);
        }
        end += line.len();
    }
    (None, "", &[])
}

fn remote(name: &str) -> Result<Remote> {
    validate_name(name)?;
    let response = capture(
        Command::new("gh")
            .args([
                "api",
                "--include",
                "--hostname",
                "github.com",
                &format!("repos/{name}"),
            ])
            .env("GH_PROMPT_DISABLED", "1"),
        25,
    );
    project_response(name, response)
}

fn project_response(
    name: &str,
    response: Result<(std::process::ExitStatus, Vec<u8>)>,
) -> Result<Remote> {
    let failure = |exit, code: &str, message: &str, mut data: Value| {
        data["stage"] = json!("github");
        data["repository"] = json!(name);
        data["blockers"] = json!([{"code":code,"requires_user":exit == 3}]);
        Error::new(exit, code, message).data(data)
    };
    let client_error = "Check that the GitHub CLI (gh) is installed and can run within 25 seconds.";
    let (exit, raw) = response.map_err(|e| {
        failure(
            1,
            "PROJECT_CLIENT_FAILED",
            client_error,
            json!({"reason":e.code}),
        )
    })?;
    let (status, headers, body) = github_response(&raw);
    let header = |key: &str| {
        headers
            .lines()
            .filter_map(|s| s.split_once(':'))
            .find(|(k, _)| k.eq_ignore_ascii_case(key))
            .map(|(_, v)| v.trim())
    };
    if status == Some(200)
        && exit.success()
        && let Ok(r) = serde_json::from_slice::<Remote>(body)
        && r.id != 0
        && !r.default_branch.is_empty()
    {
        if r.full_name != name || r.archived {
            return Err(Error::new(
                4,
                "PROJECT_CHANGED",
                "Verify the current name, owner and archive state",
            ));
        }
        return Ok(r);
    }
    let mut data = json!({"http_status":status,"gh_exit":exit.code()});
    let (kind, code, message) = match (status, exit.code()) {
        // Some launchers report an unavailable executable via the child's exit status.
        (None, Some(126 | 127)) => {
            data["reason"] = json!("IO_ERROR");
            (1, "PROJECT_CLIENT_FAILED", client_error)
        }
        (Some(401), _) | (None, Some(4)) => (
            3,
            "PROJECT_AUTH_REQUIRED",
            "Sign in to github.com with gh in a private terminal.",
        ),
        (Some(403), _)
            if header("retry-after").is_none() && header("x-ratelimit-remaining") != Some("0") =>
        {
            (
                3,
                "PROJECT_ACCESS_REQUIRED",
                "GitHub denied this request. Verify the account's project access.",
            )
        }
        (Some(403 | 429), _) => {
            data["retry_after"] = json!(header("retry-after").and_then(|v| v.parse::<u64>().ok()));
            (
                1,
                "PROJECT_RATE_LIMITED",
                "Wait for the GitHub rate limit to reset before retrying.",
            )
        }
        (Some(404), _) => (
            1,
            "PROJECT_NOT_VISIBLE",
            "The repository may be missing or hidden. Check the name and GitHub account.",
        ),
        (Some(500..=599), _) => (
            1,
            "PROJECT_SERVICE_UNAVAILABLE",
            "GitHub could not serve the request. Retry later.",
        ),
        (Some(200) | None, Some(0)) => (
            1,
            "PROJECT_RESPONSE_INVALID",
            "Could not verify the repository metadata. Check gh and retry.",
        ),
        _ => (
            1,
            "PROJECT_LOOKUP_FAILED",
            "Check gh and connectivity to GitHub. Project access is unknown.",
        ),
    };
    Err(failure(kind, code, message, data))
}
fn checkout(root: &Path, e: &Entry) -> Result<PathBuf> {
    let mut dir = root.join("repositories");
    for part in std::iter::once("").chain(e.name.split('/')) {
        dir.push(part);
        if dir.is_symlink() || dir.try_exists()? && !dir.is_dir() {
            return Err(Error::new(4, "PATH_OCCUPIED", "Unsafe checkout path"));
        }
    }
    Ok(dir)
}
fn branch(dir: &Path, e: &Entry) -> Result<String> {
    if !dir.join(".git").is_dir()
        || dir.join(".git").is_symlink()
        || git(dir, &["remote", "get-url", "origin"])?.trim() != e.url
    {
        return Err(Error::new(
            4,
            "CHECKOUT_MISMATCH",
            "Directory is occupied by another checkout",
        ));
    }
    Ok(git(dir, &["branch", "--show-current"])?.trim().to_string())
}
fn describe(root: &Path, e: &Entry) -> Result<Value> {
    let path = checkout(root, e)?;
    let mut v = json!(e);
    v["path"] = json!(path);
    v["present"] = json!(path.is_dir());
    if path.is_dir() {
        match branch(&path, e) {
            Ok(name) => {
                v["branch"] = json!(name);
                v["head"] = json!(git(&path, &["rev-parse", "HEAD"])?.trim());
                v["dirty"] = json!(!git(&path, &["status", "--porcelain"])?.is_empty());
            }
            Err(err) => v["problem"] = json!(err.code),
        }
    }
    Ok(v)
}
fn ensure(root: &Path, e: &Entry, sync: bool) -> Result<Value> {
    let r = remote(&e.name)?;
    if r.id != e.id {
        return Err(Error::new(
            4,
            "IDENTITY_CHANGED",
            "GitHub repository ID changed",
        ));
    }
    let path = checkout(root, e)?;
    if !path.try_exists()? {
        if sync {
            return Err(Error::input(
                "CHECKOUT_REQUIRED",
                "Run th repo ensure first",
            ));
        }
        let parent = path.parent().unwrap();
        fs::create_dir_all(parent)?;
        let temp = tempfile::tempdir_in(parent)?;
        git(temp.path(), &["clone", "--quiet", "--", &e.url, "source"])?;
        let staged = temp.path().join("source");
        branch(&staged, e)?;
        if path.try_exists()? || path.is_symlink() {
            return Err(Error::new(
                4,
                "PATH_OCCUPIED",
                "Checkout appeared during clone",
            ));
        }
        fs::rename(staged, &path)?;
    }
    let name = branch(&path, e)?;
    if sync {
        if name != r.default_branch
            || name.is_empty()
            || !git(&path, &["status", "--porcelain"])?.is_empty()
        {
            return Err(Error::new(
                4,
                "LOCAL_CHANGES",
                "Check the default branch and local modifications",
            ));
        }
        let before = git(&path, &["rev-parse", "HEAD"])?;
        git(
            &path,
            &[
                "fetch",
                "--no-tags",
                "origin",
                &format!("refs/heads/{name}"),
            ],
        )?;
        let target = git(&path, &["rev-parse", "FETCH_HEAD"])?;
        if git(
            &path,
            &["merge-base", "--is-ancestor", before.trim(), target.trim()],
        )
        .is_err()
            || branch(&path, e)? != name
            || git(&path, &["rev-parse", "HEAD"])? != before
            || !git(&path, &["status", "--porcelain"])?.is_empty()
        {
            return Err(Error::new(
                4,
                "UNSAFE_FAST_FORWARD",
                "Preserve the branch and inspect local commits",
            ));
        }
        git(&path, &["merge", "--ff-only", target.trim()])?;
    }
    describe(root, e)
}
pub fn repo(op: &str, m: &ArgMatches, root: &Path) -> Result<Value> {
    let path = root.join("repositories.yaml");
    if path.is_symlink() {
        return Err(Error::input(
            "UNSAFE_CATALOG",
            "Catalog must be a regular file",
        ));
    }
    let mut c = if path.try_exists()? {
        catalog(&fs::read(&path)?)?
    } else {
        Catalog {
            version: 1,
            repositories: vec![],
        }
    };
    if matches!(op, "repo.list" | "repo.status" | "repo.search") {
        let mut items = c
            .repositories
            .iter()
            .map(|e| describe(root, e))
            .collect::<Result<Vec<_>>>()?;
        if op == "repo.search" {
            filter(&mut items, m);
        }
        return page(m, items);
    }
    let name = m.get_one::<String>("repository").unwrap();
    validate_name(name)?;
    let index = c.repositories.iter().position(|e| e.name == *name);
    if op == "repo.add" {
        if index.is_some() {
            return Err(Error::new(
                4,
                "ALREADY_REGISTERED",
                "Repository already registered",
            ));
        }
        let r = remote(name)?;
        c.repositories.push(Entry {
            id: r.id,
            name: r.full_name,
            description: r
                .description
                .filter(|s| !s.trim().is_empty())
                .ok_or_else(|| {
                    Error::input(
                        "DESCRIPTION_REQUIRED",
                        "Register a purpose in repositories.yaml before sharing",
                    )
                })?,
            url: format!("https://github.com/{name}.git"),
        });
    } else {
        let i = index.ok_or_else(|| {
            Error::input("UNKNOWN_REPOSITORY", "Check the catalog with th repo list")
        })?;
        let e = &c.repositories[i];
        match op {
            "repo.show" => return describe(root, e),
            "repo.remove" => {
                c.repositories.remove(i);
            }
            _ => return ensure(root, e, op == "repo.sync"),
        }
    }
    let text = serde_yaml_ng::to_string(&c)
        .map_err(|_| Error::new(1, "CATALOG_WRITE", "Could not encode catalog"))?;
    validate_catalog(text.as_bytes())?;
    workspace::write(&path, text.as_bytes())?;
    Ok(json!({"repository":name,"catalog":path,"operation":op,"published":false}))
}
