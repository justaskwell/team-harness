//! Workspace-local task recipes and execution of a reviewed argument vector.
mod inputs;
mod process;
pub use process::launch;
pub(super) use process::{Launch, run};
#[cfg(test)]
mod tests;

use super::calendar;
use crate::{
    Error, Result,
    resources::{links::valid_name, valid_metadata},
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::BTreeSet,
    fs::{File, Permissions},
    io::{self, Read},
    os::unix::fs::PermissionsExt,
    path::Path,
};

const SKILLS: &str = ".agents/skills";
const RECIPE: &str = "schedules.yaml";

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Task {
    pub name: String,
    pub description: String,
    pub cron: String,
    #[serde(default = "default_timeout")]
    pub timeout: u64,
    pub run: Vec<String>,
}

fn default_timeout() -> u64 {
    300
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Recipe {
    version: u64,
    schedules: Vec<Task>,
}

fn invalid(field: &str) -> Error {
    Error::input(
        "SCHEDULE_INVALID_RECIPE",
        format!("Check {field} in the schedule definition"),
    )
    .data(json!({"field":field}))
}

fn read_error(field: &str, kind: io::ErrorKind) -> Error {
    let mut error = invalid(field);
    if kind == io::ErrorKind::PermissionDenied {
        error.data["reason"] = json!("PERMISSION_DENIED");
    }
    error
}

fn inline_secret(arg: &str) -> bool {
    let lower = arg.to_ascii_lowercase();
    lower.split(['?', '&', '#']).any(secret_option)
        || lower.contains("authorization:")
        || lower
            .split_once("://")
            .is_some_and(|(_, host)| host.split('/').next().is_some_and(|h| h.contains('@')))
}

fn secret_option(arg: &str) -> bool {
    if !arg.starts_with('-') && !arg.contains(['=', ':', ' ']) {
        return false;
    }
    let key = arg
        .split(['=', ':', ' '])
        .next()
        .unwrap_or_default()
        .trim_start_matches('-')
        .replace('-', "_");
    secret_key(&key, arg.contains('='))
}

fn secret_key(key: &str, include_suffixes: bool) -> bool {
    matches!(
        key,
        "password"
            | "passwd"
            | "authorization"
            | "proxy_authorization"
            | "secret"
            | "token"
            | "api_key"
            | "access_token"
            | "client_secret"
            | "bearer"
    ) || (include_suffixes
        && ["_password", "_key", "_token", "_secret"]
            .iter()
            .any(|s| key.ends_with(s)))
}

fn validate(task: &Task) -> Result<()> {
    if task.name.split('/').count() > 2 || !task.name.split('/').all(valid_name) {
        return Err(invalid("name"));
    }
    if !(1..=86400).contains(&task.timeout) {
        return Err(invalid("timeout"));
    }
    if task.run.first().is_none_or(|s| s.trim().is_empty())
        || task
            .run
            .iter()
            .any(|arg| arg.contains('\0') || inline_secret(arg))
    {
        return Err(Error::input(
            "SCHEDULE_INVALID_COMMAND",
            "Provide an executable and literal arguments without inline credentials",
        )
        .data(json!({"field":"run"})));
    }
    calendar::validate(&task.cron)
}

fn read_text(file: File, field: &str) -> Result<String> {
    let mut text = String::new();
    file.take(1024 * 1024 + 1)
        .read_to_string(&mut text)
        .map_err(|e| read_error(field, e.kind()))?;
    if text.len() > 1024 * 1024 {
        return Err(invalid(field));
    }
    Ok(text)
}

fn read_recipe(dir: &File, skill: &str) -> Result<Vec<Task>> {
    let recipe = match inputs::open(dir, Path::new(RECIPE)) {
        Ok(file) => read_text(file, RECIPE)?,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(read_error(RECIPE, e.kind())),
    };
    let header =
        inputs::open(dir, Path::new("SKILL.md")).map_err(|e| read_error("SKILL.md", e.kind()))?;
    if !valid_name(skill)
        || valid_metadata(&read_text(header, "SKILL.md")?).is_none_or(|(n, _)| n != skill)
    {
        return Err(invalid("SKILL.md"));
    }
    parse_recipe(skill, &recipe)
}

// Publication compares recipe blobs from two Git trees. Use the same field,
// version and command validation without consulting a recipient's machine.
pub(crate) fn parse_recipe(skill: &str, recipe: &str) -> Result<Vec<Task>> {
    if recipe.len() > 1024 * 1024 {
        return Err(invalid(RECIPE));
    }
    // Decode scalars according to their YAML types before requiring strings.
    let yaml: serde_yaml_ng::Value = serde_yaml_ng::from_str(recipe).map_err(|e| {
        let mut err = invalid(RECIPE);
        if let Some(loc) = e.location() {
            err.data["line"] = loc.line().into();
            err.data["column"] = loc.column().into();
        }
        err
    })?;
    let Recipe {
        version,
        mut schedules,
    } = serde_yaml_ng::from_value(yaml).map_err(|_| invalid("schedules"))?;
    if version != 1 {
        return Err(invalid("version"));
    }
    let mut names = BTreeSet::new();
    for task in &mut schedules {
        if !valid_name(&task.name) || !names.insert(task.name.clone()) {
            return Err(invalid("name"));
        }
        task.name = format!("{skill}/{}", task.name);
        if task.description.trim().is_empty() {
            return Err(invalid("description"));
        }
        validate(task).map_err(|e| {
            let field = e
                .data
                .get("field")
                .cloned()
                .unwrap_or_else(|| json!("cron"));
            e.data(json!({"task":task.name,"field":field}))
        })?;
    }
    Ok(schedules)
}

pub(super) fn package(root: &Path, skill: &str) -> Result<Vec<Task>> {
    let path = Path::new(SKILLS).join(skill);
    match inputs::open(&File::open(root)?, &path) {
        Ok(dir) => read_recipe(&dir, skill),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(Vec::new()),
        Err(e) => Err(read_error("directory", e.kind())),
    }
}

pub fn discover(root: &Path) -> Result<(Vec<Task>, Vec<Value>)> {
    let mut tasks = Vec::new();
    let mut warnings = Vec::new();
    let dir = match inputs::open(&File::open(root)?, Path::new(SKILLS)) {
        Ok(f) if f.metadata()?.is_dir() => f,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok((tasks, warnings)),
        _ => {
            return Ok((
                tasks,
                vec![json!({"path":SKILLS,"code":"SCHEDULE_INVALID_DIRECTORY"})],
            ));
        }
    };
    for name in inputs::names(&dir)? {
        if !valid_name(&name) {
            continue;
        }
        let result = inputs::open(&dir, Path::new(&name))
            .map_err(|e| read_error("directory", e.kind()))
            .and_then(|d| read_recipe(&d, &name));
        match result {
            Ok(package) => tasks.extend(package),
            Err(e) => warnings.push(json!({"path":format!("{SKILLS}/{name}/{RECIPE}"),
                "code":e.code,"message":e.message,"data":e.data})),
        }
    }
    tasks.sort_by(|a, b| a.name.cmp(&b.name));
    Ok((tasks, warnings))
}

pub fn inspect(root: &Path, task: &Task) -> Result<Value> {
    validate(task)?;
    inputs::plan(root, task, None)
}

pub(super) fn stage(root: &Path, task: &Task, reviewed: &Value) -> Result<tempfile::TempDir> {
    validate(task)?;
    let stage = tempfile::Builder::new()
        .prefix("th-schedule-")
        .permissions(Permissions::from_mode(0o700))
        .tempdir()?;
    // Hash exactly the bytes we stage. The child cannot accidentally pick up a
    // newer version of a script from the checkout after the approval check.
    let plan = inputs::plan(root, task, Some(stage.path()))?;
    if &plan != reviewed {
        return Err(Error::new(
            4,
            "SCHEDULE_REVIEW_REQUIRED",
            "Execution inputs changed. Review the new plan.",
        ));
    }
    Ok(stage)
}
