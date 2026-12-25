//! Team sign-in and Workspace access use Cell application identity.
//! The service and application API are separate trust boundaries.
mod bootstrap;
pub use bootstrap::bootstrap;
mod credentials;
mod login;
mod members;
mod transport;

use crate::{Error, Result};
use clap::ArgMatches;
use serde_json::{Value, json};
use transport::{Api, Target};
use uuid::Uuid;

pub fn cache_identity(c: &Value) -> Result<(String, bool)> {
    Ok((credentials::key(c)?, Target::pinned(c)?.local))
}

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

// The mailbox verifies the caller through the Cell gateway on each request.
// Idle checks can use the pinned session without a second identity round trip.
pub(crate) fn mailbox_session(connection: &Value) -> Result<(String, String)> {
    let target = Target::pinned(connection)?;
    Ok((target.server, credentials::read(connection)?))
}

// A member's mailbox registration can outlive their team access. Check the
// current Workspace directory before selecting or waking a remote endpoint.
pub(crate) fn mailbox_members(
    connection: &Value,
    token: &str,
    service: &reqwest::blocking::Client,
) -> Result<std::collections::HashSet<String>> {
    let api = Api::verify_via(connection, Some(service))?;
    let membership = api
        .membership(token)
        .map_err(stage("Workspace membership"))?;
    let rows = members::directory(&api, token, false, &membership["version"])
        .map_err(stage("Workspace directory"))?;
    let ids = rows
        .iter()
        .map(|row| field(row, "account_id").map(str::to_owned))
        .collect::<Result<std::collections::HashSet<_>>>()?;
    if !ids.contains(field(connection, "account_id")?) {
        return Err(login_required());
    }
    Ok(ids)
}

// One command may fetch several packs and query an earlier receipt. Verify the
// destination before the first authenticated request. The service independently
// checks the current session and role on every request, including after revocation.
pub fn session(connection: &Value) -> Result<(String, Option<String>)> {
    if Target::pinned(connection)?.local {
        return Ok((credentials::read(connection)?, None));
    }
    let account = Account::load(connection)?;
    Ok((account.token, account.display_name))
}

#[cfg(debug_assertions)]
pub fn fixture_display_name(connection: &Value, token: &str) -> Option<String> {
    if !Target::pinned(connection).ok()?.local {
        return None;
    }
    if let Ok(name) = std::env::var("TH_TEST_DISPLAY_NAME") {
        return th_resources::valid_team_account_name(&name).then_some(name);
    }
    let api = Api::verify(connection).ok()?;
    account_display_name(connection, &api.profile(token).ok()?).ok()?
}

fn account_display_name(connection: &Value, profile: &Value) -> Result<Option<String>> {
    let account = &profile["account"];
    if connection["account_id"] != field(account, "id")? {
        return Err(invalid());
    }
    Ok(account["display_name"]
        .as_str()
        .map(str::trim)
        .filter(|name| th_resources::valid_team_account_name(name))
        .map(str::to_owned))
}

#[derive(serde::Deserialize, serde::Serialize)]
struct Membership {
    role: String,
    version: u64,
}

struct Account {
    api: Api,
    token: String,
    workspace: Membership,
    display_name: Option<String>,
}

impl Account {
    fn load(c: &Value) -> Result<Self> {
        let token = credentials::read(c)?;
        let api = Api::verify(c)?;
        let profile = api.profile(&token);
        observe(c, &profile)?;
        let display_name = account_display_name(c, &profile?)?;
        let membership = api.membership(&token);
        observe(c, &membership)?;
        let workspace = serde_json::from_value(membership?)?;
        Ok(Self {
            api,
            token,
            workspace,
            display_name,
        })
    }
}

// A verified loss of access applies to every checkout even when the calling
// operation (for example a Git transfer) subsequently fails.
fn observe(c: &Value, reply: &Result<Value>) -> Result<()> {
    match reply {
        Ok(data) if data["role"] == "viewer" => crate::secrets::disable(c, "viewer"),
        Err(e) if e.code == "ACCESS_DENIED" => crate::secrets::disable(c, "denied"),
        Err(e) if e.code == "LOGIN_REQUIRED" => crate::secrets::disable(c, "suspended"),
        _ => Ok(()),
    }
}

fn summary(c: &Value, workspace: &Value) -> Value {
    json!({"team":c["alias"],"connection_id":c["connection_id"],"workspace_id":c["workspace_id"],
        "account_id":c["account_id"],"role":workspace["role"],"verified":true,"version":workspace["version"]})
}

pub fn verified(connection: &Value) -> Result<Value> {
    Account::load(connection).map(|a|summary(connection,&json!(a.workspace))).map_err(|mut e|{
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
        "whoami" => verified(c),
        _ => members::run(op, m, c, &Account::load(c)?, interactive),
    }
}

fn logout(c: &Value) -> Result<Value> {
    crate::secrets::disable(c, "signed_out")?;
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
    let local = credentials::clear(c, &token).is_ok();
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
        None if interactive => login::prompt_target()?,
        None => {
            return Err(Error::new(
                2,
                "TARGET_REQUIRED",
                "Pass a team URL or run th login in a terminal to enter an invitation link.",
            ));
        }
    };
    let target = if raw.is_empty() {
        Target::pinned(&crate::connection(None)?.record)?
    } else {
        Target::parse(&raw)?
    };
    let api = Api::discover(
        &target,
        m.get_one::<String>("application").map(String::as_str),
        None,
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
        let connection = crate::connection(Some(alias))?;
        let account = Account::load(&connection.record)?;
        let mut result = summary(&connection.record, &json!(account.workspace));
        result["secrets"] =
            crate::secrets::refresh(&connection.record, true, || Ok(&account.token));
        return Ok(result);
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
    let membership = api.membership(&token);
    if membership.is_err() || membership.as_ref().is_ok_and(|m| m["role"] == "viewer") {
        for (_, known) in crate::config()?["teams"].as_object().into_iter().flatten() {
            if known["server"] == target.server
                && api.matches(known)
                && known["account_id"] == account
            {
                observe(known, &membership)?;
            }
        }
    }
    let workspace = match membership.map_err(stage("Membership verification")) {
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
    let c = crate::connection(Some(field(&result, "team")?))?;
    if workspace["role"] == "viewer" {
        crate::secrets::disable(&c.record, "viewer")?;
    }
    if c.server != target.server || c.account_id != account || !api.matches(&c.record) {
        return Err(invalid());
    }
    result["secrets"] = crate::secrets::refresh(&c.record, true, || Ok(token));
    Ok(result)
}
