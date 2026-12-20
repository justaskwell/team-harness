//! One-time operator setup. Never register this temporary application session.
use super::{
    Api, ArgMatches, Error, Result, Uuid, Value, credentials, field, google_email, invalid, json,
    login, members, transport,
};
use crate::{runtime, team, workspace};
use std::{fs, path::Path, process::Command};

fn arg<'a>(m: &'a ArgMatches, k: &str) -> Result<&'a str> {
    m.get_one::<String>(k)
        .map(String::as_str)
        .ok_or_else(invalid)
}

fn github(path: &str) -> Result<Value> {
    let bad = || {
        Error::input(
            "SEED_UNAVAILABLE",
            "Check gh authentication, private repository access and the pushed branch.",
        )
    };
    let (status, bytes) = runtime::capture(
        Command::new("gh").env("GH_PROMPT_DISABLED", "1").args([
            "api",
            "--hostname",
            "github.com",
            path,
        ]),
        15,
    )
    .map_err(|_| bad())?;
    if !status.success() {
        return Err(bad());
    }
    serde_json::from_slice(&bytes).map_err(|_| bad())
}

fn seed(m: &ArgMatches) -> Result<String> {
    let repo = arg(m, "repository")?;
    let branch = arg(m, "branch")?;
    let safe = |s: &str| {
        !s.is_empty()
            && !s.starts_with(['-', '.'])
            && !s.contains("..")
            && !s.ends_with('.')
            && !s.to_ascii_lowercase().ends_with(".lock")
            && s.bytes()
                .all(|c| c.is_ascii_alphanumeric() || b"._-".contains(&c))
    };
    if !safe(arg(m, "space")?)
        || !safe(arg(m, "cell")?)
        || Uuid::parse_str(arg(m, "realm")?).is_err()
        || !th_resources::valid_repository(repo)
        || !repo.split('/').all(safe)
        || !branch.split('/').all(safe)
    {
        return Err(Error::input(
            "INVALID_SETUP",
            "Check Space, Cell, Realm UUID, OWNER/REPO and branch.",
        ));
    }
    let info = github(&format!("repos/{repo}"))?;
    if info["private"] != true || info["full_name"] != repo {
        return Err(Error::input(
            "PRIVATE_REPOSITORY_REQUIRED",
            "Use the exact name of a private GitHub repository.",
        ));
    }
    let reference = github(&format!("repos/{repo}/git/ref/heads/{branch}"))?;
    if reference["ref"] != format!("refs/heads/{branch}") || reference["object"]["type"] != "commit"
    {
        return Err(invalid());
    }
    let head = field(&reference["object"], "sha")?;
    team::check_seed(Path::new(arg(m, "seed")?), head)?;
    Ok(head.into())
}

pub fn bootstrap(m: &ArgMatches, interactive: bool) -> Result<Value> {
    login::terminal(interactive)?;
    let head = seed(m)?;
    let mut api = Api::operator(
        arg(m, "space")?,
        m.get_one::<String>("application").map(String::as_str),
    )?;
    login::confirm(&format!(
        "Seed {head}. Sign in as the lead for {} using application {}?",
        api.space, api.app
    ))?;
    let token = if transport::local_api().is_some() {
        credentials::fixture()?
    } else {
        login::sign_in(&api)?
    };
    let result = establish(m, &mut api, &token, &head);
    let operation = Uuid::new_v4().to_string();
    if !api
        .call("revoke", &json!({"operation_id":operation}), Some(&token))
        .is_ok_and(|v| {
            v["operation_id"] == operation && v["status"] == "confirmed" && v["revoked"] == true
        })
    {
        return Err(Error::new(
            6,
            "LOGOUT_INCOMPLETE",
            "Check temporary session revocation and the original Workspace before resuming.",
        )
        .data(json!({"operation_id":operation,"bootstrap_error":result.err().map(|e|e.code)})));
    }
    result
}

fn establish(m: &ArgMatches, api: &mut Api, token: &str, head: &str) -> Result<Value> {
    let profile = api.profile(token)?;
    let lead = field(&profile["account"], "id")?;
    let email = google_email(&profile)?;
    let rows = api.workspaces(token)?;
    for row in &rows {
        eprintln!("{}  {}", field(row, "workspace_id")?, field(row, "name")?);
    }
    let new = m.contains_id("create");
    if new {
        create(m, api, token, lead, email, &rows)?;
    } else {
        let id = if let Some(id) = m.get_one::<String>("reuse") {
            id.clone()
        } else {
            runtime::prompt(
                "Enter an existing Workspace ID, or cancel and rerun with --create <name>:",
            )?
            .trim()
            .to_owned()
        };
        if !rows.iter().any(|r| r["workspace_id"] == id) {
            return Err(Error::input(
                "WORKSPACE_REQUIRED",
                "Reuse a listed ID or explicitly choose --create.",
            ));
        }
        login::confirm(&format!("Verify {email} as the sole Owner of {id}?"))?;
        api.workspace = id;
    }
    let w = api.membership(token)?;
    let members = members::directory(api, token, false, &w["version"])?;
    let owners: Vec<_> = members.iter().filter(|r| r["role"] == "owner").collect();
    if w["role"] != "owner"
        || w["owner_account_id"] != lead
        || owners.len() != 1
        || owners[0]["account_id"] != lead
        || (new && members.len() != 1)
    {
        return Err(Error::new(
            4,
            "OWNER_MISMATCH",
            "Check the active Workspace, sole Owner and initial membership before deployment.",
        ));
    }
    let space = &api.space;
    let cell = arg(m, "cell")?;
    let id = Uuid::parse_str(&api.workspace)
        .map_err(|_| invalid())?
        .to_string();
    let commands: Vec<_> = [
        ("TH_REALM_ID", arg(m, "realm")?),
        ("TH_WORKSPACE_ID", &id),
        ("TH_GITHUB_REPOSITORY", arg(m, "repository")?),
        ("TH_GITHUB_BRANCH", arg(m, "branch")?),
    ]
    .into_iter()
    .map(|(key, val)| {
        format!(
            "cell env set --space {space} --cell {cell} --public --expected-version 0 {key} {val}"
        )
    })
    .collect();
    let verify = format!(
        "After separate deployment verify /health version, /v1/info space {space} and workspace_id {id}, and anonymous /v1/head HTTP 401. Then run th login."
    );
    Ok(json!({"workspace_id":id,"seed":head,"commands":commands,"verify":verify}))
}

fn create(
    m: &ArgMatches,
    api: &mut Api,
    token: &str,
    lead: &str,
    email: &str,
    rows: &[Value],
) -> Result<()> {
    let name = arg(m, "create")?.trim();
    if name.is_empty() || name.chars().any(char::is_control) {
        return Err(Error::input(
            "INVALID_NAME",
            "Choose a nonempty name without control characters.",
        ));
    }
    let dir = workspace::home()?.join(".th");
    workspace::directory(&dir, true)?;
    let _guard = workspace::lock(&dir.join("bootstrap.lock"))?;
    let cell = arg(m, "cell")?;
    let file = dir.join(format!("bootstrap-{}_{cell}.json", api.space));
    let scope = json!({"space":api.space,"application":api.app,"binding":api.binding,"lead":lead,"cell":cell,"repository":arg(m,"repository")?,"branch":arg(m,"branch")?,"realm":arg(m,"realm")?});
    let saved = file.try_exists()?;
    let request = if saved {
        let meta = file.symlink_metadata()?;
        if !meta.is_file() || meta.len() > 16384 {
            return Err(invalid());
        }
        let record: Value = serde_json::from_slice(&fs::read(&file)?)?;
        let r = &record["request"];
        if record["scope"] != scope
            || r["action"] != "create"
            || r["name"] != name
            || r.as_object().is_none_or(|o| o.len() != 4)
            || Uuid::parse_str(field(r, "operation_id")?).is_err()
            || Uuid::parse_str(field(r, "workspace_id")?).is_err()
        {
            return Err(Error::new(
                4,
                "BOOTSTRAP_CONFLICT",
                "Check the saved setup request and resume with the original account and inputs.",
            ));
        }
        r.clone()
    } else {
        json!({"action":"create","name":name,"workspace_id":Uuid::new_v4().to_string(),"operation_id":Uuid::new_v4().to_string()})
    };
    api.workspace = field(&request, "workspace_id")?.into();
    if rows.iter().any(|r| r["workspace_id"] == api.workspace) {
        return Ok(());
    }
    if saved {
        match api.membership(token) {
            Ok(_) => return Ok(()),
            Err(e) if matches!(e.code.as_str(), "ACCESS_DENIED" | "IDENTITY_INPUT_REJECTED") => (),
            Err(e) => return Err(e),
        }
    }
    login::confirm(&format!(
        "Create {name} ({}) for {email} as sole Owner?",
        api.workspace
    ))?;
    if !saved {
        let bytes = serde_json::to_vec(&json!({"scope":scope,"request":request}))?;
        if bytes.len() > 16384 {
            return Err(Error::input(
                "INVALID_SETUP",
                "Shorten the Workspace name and setup arguments.",
            ));
        }
        workspace::write(&file, &bytes)?;
    }
    if api.team(token, &request).is_err() && api.membership(token).is_err() {
        return Err(Error::new(
            5,
            "BOOTSTRAP_PENDING",
            "Repeat the same command from the same home to inspect the saved ID before retrying.",
        )
        .data(json!({"workspace_id":api.workspace})));
    }
    Ok(())
}
