//! Team sign-in and Workspace access use Cell application identity.
//! The service and application API are separate trust boundaries.
mod credentials;
mod login;
mod members;
mod transport;

use crate::{Error, Result};
use clap::ArgMatches;
use serde_json::{Value, json};
use transport::{Api, Target};
use uuid::Uuid;

fn field<'a>(v: &'a Value, key: &str) -> Result<&'a str> {
    v[key]
        .as_str()
        .filter(|s| !s.is_empty() && !s.chars().any(char::is_control))
        .ok_or_else(invalid)
}

fn stage(name: &'static str) -> impl FnOnce(Error) -> Error {
    move |mut err| {
        err.message = format!("{name} failed. {}", err.message);
        if err.data.is_null() || err.data.is_object() {
            err.data["stage"] = json!(name);
        }
        err
    }
}

fn invalid() -> Error {
    Error::new(
        1,
        "INVALID_IDENTITY_DATA",
        "Identity data is missing or inconsistent. Verify the team and application.",
    )
}

fn login_required() -> Error {
    Error::new(3,"LOGIN_REQUIRED","Sign in with th login in a private terminal.").data(json!({"verified":false,"next_action":"login","blockers":[{"code":"LOGIN_REQUIRED","requires_user":true}]}))
}

fn pending(id: &str, op: &str) -> Error {
    Error::new(5,"MEMBERSHIP_PENDING","Check the current membership or invitation history before repeating the original operation.")
     .data(json!({"operation_id":id,"operation":op,"verified":false,
        "next_action":match op{"invite"|"revoke"=>"member.invitations","accept"|"leave"=>"whoami",_=>"member.list"}}))
}

// One command may fetch several packs and query an earlier receipt. Verify the
// destination before the first authenticated request. The service independently
// checks the current session and role on every request, including after revocation.
pub fn session(connection: &Value) -> Result<String> {
    static VERIFIED: std::sync::OnceLock<(Value, String)> = std::sync::OnceLock::new();
    if let Some((original, token)) = VERIFIED.get() {
        return if original == connection {
            Ok(token.clone())
        } else {
            Err(invalid())
        };
    }
    if Target::pinned(connection)?.local {
        return credentials::read(connection);
    }
    let account = Account::load(connection)?;
    let _ = VERIFIED.set((connection.clone(), account.token.clone()));
    Ok(account.token)
}

struct Account {
    api: Api,
    token: String,
    workspace: Value,
}

impl Account {
    fn load(c: &Value) -> Result<Self> {
        Self::with_store(c, false)
    }
    fn with_store(c: &Value, interactive: bool) -> Result<Self> {
        let token = credentials::read_session(c, interactive)?;
        let api = Api::verify(c)?;
        if c["account_id"] != api.account(&token)? {
            return Err(invalid());
        }
        let workspace = api.membership(&token)?;
        Ok(Self {
            api,
            token,
            workspace,
        })
    }
}

fn summary(c: &Value, workspace: &Value) -> Value {
    json!({"team":c["alias"],"connection_id":c["connection_id"],"workspace_id":c["workspace_id"],
        "account_id":c["account_id"],"role":workspace["role"],"verified":true,"version":workspace["version"]})
}

pub fn verified(connection: &Value) -> Result<Value> {
    Account::load(connection).map(|a|summary(connection,&a.workspace)).map_err(|mut e|{
        if e.code=="IDENTITY_UNAVAILABLE" {
            e.data=json!({"verified":false, "cached":{"team":connection["alias"],"account_id":connection["account_id"],"role":connection["role"]}});
        }
        e
    })
}

pub fn run(
    op: &str,
    m: &ArgMatches,
    connection: Option<&Value>,
    interactive: bool,
) -> Result<Value> {
    if op == "login" {
        return login(m, interactive);
    }
    let c = connection.ok_or_else(login_required)?;
    match op {
        "logout" => logout(c),
        "whoami" if interactive => Account::with_store(c, true).map(|a| summary(c, &a.workspace)),
        "whoami" => verified(c),
        _ => members::run(op, m, c, &Account::load(c)?, interactive),
    }
}

fn logout(c: &Value) -> Result<Value> {
    let token = match credentials::read(c) {
        Err(e) if e.code == "LOGIN_REQUIRED" => {
            return Ok(json!({"signed_out":true,"remote_confirmed":null}));
        }
        other => other?,
    };
    let id = Uuid::new_v4().to_string();
    let remote = Api::verify(c)
        .and_then(|api| api.call("revoke", &json!({"operation_id":id}), Some(&token)));
    let verified = remote.is_ok_and(|data| {
        data["status"] == "confirmed" && data["revoked"] == true && data["operation_id"] == id
    });
    let local = credentials::clear(c).is_ok();
    let result = json!({"signed_out":local,"remote_confirmed":verified,"operation_id":id,"connection_id":c["connection_id"]});
    if local && verified {
        Ok(result)
    } else {
        Err(Error::new(
            6,
            "LOGOUT_INCOMPLETE",
            "Check local sign-out and remote session revocation separately.",
        )
        .data(result))
    }
}

fn login(m: &ArgMatches, interactive: bool) -> Result<Value> {
    let raw = match m.get_one::<String>("target") {
        Some(url) => url.clone(),
        None if interactive => login::hidden_target()?,
        None => {
            return Err(Error::new(
                2,
                "TARGET_REQUIRED",
                "Use a fixed team URL or enter your invitation privately with th login.",
            ));
        }
    };
    let target = if raw.is_empty() {
        Target::pinned(&crate::connection(None)?)?
    } else {
        Target::parse(&raw)?
    };
    let api = Api::discover(
        &target,
        m.get_one::<String>("application").map(String::as_str),
    )?;
    if !interactive {
        if target.invitation.is_some() {
            return Err(login_required());
        }
        let config = crate::config()?;
        let mut matching = config["teams"]
            .as_object()
            .into_iter()
            .flatten()
            .filter(|(_, v)| v["server"] == target.server && api.matches(v));
        let Some((alias, _)) = matching.next() else {
            return Err(login_required());
        };
        if matching.next().is_some() {
            return Err(Error::new(
                2,
                "TEAM_REQUIRED",
                "Choose an account with th whoami --team.",
            ));
        }
        return verified(&crate::connection(Some(alias))?);
    }
    login::confirm(&format!(
        "Sign in to {} (Space {}, Workspace {}, application {})?",
        target.server, api.space, api.workspace, api.app
    ))?;
    let token = if target.local {
        credentials::fixture()?
    } else {
        login::sign_in(&api).map_err(stage("Google sign-in"))?
    };
    let profile = api.profile(&token).map_err(stage("Account verification"))?;
    let account = field(&profile["account"], "id")?;
    let workspace = match api
        .membership(&token)
        .map_err(stage("Membership verification"))
    {
        Ok(existing) => existing,
        Err(e) if e.code == "ACCESS_DENIED" && target.invitation.is_some() => accept(
            &api,
            &token,
            target.invitation.as_deref().ok_or_else(invalid)?,
            google_email(&profile)?,
        )?,
        Err(e) => return Err(e),
    };
    register(&target, &api, &token, account, &workspace).map_err(stage("Saving the connection"))
}

// The member should see which Google identity will gain access before
// consuming a one-use invitation. Keep the address out of logs and JSON.
fn google_email(profile: &Value) -> Result<&str> {
    let id = field(&profile["session"], "identity_id")?;
    let identity = profile["identities"]
        .as_array()
        .and_then(|all| {
            all.iter().find(|item| {
                item["id"] == id && item["provider"] == "google" && item["verified_at"].is_string()
            })
        })
        .ok_or_else(invalid)?;
    field(identity, "email")
}
fn accept(api: &Api, token: &str, secret: &str, email: &str) -> Result<Value> {
    // Cell requires an application session even for the invitation preview.
    let preview = api.team(
        token,
        &json!({"action":"preview","secret":secret,"workspace_id":api.workspace}),
    )?;
    if preview["workspace_id"] != api.workspace
        || preview["status"] != "active"
        || !matches!(preview["role"].as_str(), Some("editor" | "viewer"))
    {
        return Err(Error::new(
            3,
            "INVITATION_INVALID",
            "Check that the invitation is active and belongs to this team.",
        ));
    }
    let invite = field(&preview, "invite_id")?;
    login::confirm(&format!(
        "Join {} ({}) as {} with {email}? Invitation expires {}.",
        field(&preview, "workspace_name")?,
        api.workspace,
        field(&preview, "role")?,
        field(&preview, "expires_at")?
    ))?;
    let id = Uuid::new_v4().to_string();
    let result = api.team(
        token,
        &json!({"action":"accept","operation_id":id,"secret":secret,
        "invite_id":invite,"workspace_id":api.workspace}),
    );
    if let Err(err) = result
        && !matches!(err.exit, 1 | 5)
    {
        return Err(err);
    }
    api.membership(token).map_err(|_| pending(&id, "accept"))
}

fn register(
    target: &Target,
    api: &Api,
    token: &str,
    account: &str,
    workspace: &Value,
) -> Result<Value> {
    let mut result = Value::Null;
    crate::modify_config(|config| {
        if config.get("teams").is_none() {
            config["teams"] = json!({});
        }
        let teams = config["teams"].as_object_mut().ok_or_else(invalid)?;
        let existing = teams.iter().find(|(_, team)| {
            team["server"] == target.server
                && team["space"] == api.space
                && team["workspace_id"] == api.workspace
                && team["account_id"] == account
        });
        let (alias, mut connection) = if let Some((alias, team)) = existing {
            (alias.clone(), team.clone())
        } else {
            let id = Uuid::new_v4().to_string();
            let mut alias = api.space.clone();
            if teams.contains_key(&alias) {
                alias = format!("{alias}-{}", &id[..8]);
            }
            if teams.contains_key(&alias) {
                return Err(Error::new(
                    4,
                    "ALIAS_CONFLICT",
                    "Retry to allocate a unique connection alias.",
                ));
            }
            (
                alias,
                json!({"connection_id":id,"server":target.server,"space":api.space,"workspace_id":api.workspace,
                   "account_id":account,"workspaces":{}}),
            )
        };
        connection["binding_id"] = json!(api.binding);
        connection["application_id"] = json!(api.app);
        connection["role"] = workspace["role"].clone();
        credentials::store(&connection, token)?;
        result = summary(&connection, workspace);
        result["team"] = json!(alias);
        teams.insert(alias, connection);
        Ok(())
    })?;
    Ok(result)
}
