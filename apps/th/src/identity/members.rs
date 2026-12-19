use super::{Account, Error, Result, field, invalid, login, pending, transport::valid_secret};
use clap::ArgMatches;
use serde_json::{Value, json};
use std::{
    collections::HashSet,
    io::Write,
    time::{Duration, Instant},
};
use uuid::Uuid;

fn arg<'a>(m: &'a ArgMatches, name: &str) -> Result<&'a str> {
    m.get_one::<String>(name)
        .map(String::as_str)
        .ok_or_else(|| Error::input("TARGET_REQUIRED", "Select an explicit target."))
}

fn conflict() -> Error {
    Error::new(
        4,
        "MEMBERSHIP_CHANGED",
        "Membership or invitation details changed. Review the current list.",
    )
}

fn projection(item: &Value, invitations: bool) -> Result<Value> {
    let id = field(item, if invitations { "id" } else { "account_id" })?;
    let role = field(item, "role")?;
    if !matches!(role, "owner" | "editor" | "viewer") {
        return Err(invalid());
    }
    if invitations {
        Ok(
            json!({"id":id,"invitation_id":id,"role":role,"status":field(item,"status")?,
            "expires_at":field(item,"expires_at")?}),
        )
    } else {
        let name = item["display_name"]
            .as_str()
            .filter(|v| !v.chars().any(char::is_control));
        Ok(
            json!({"member_id":id,"account_id":id,"role":role,"joined_at":field(item,"joined_at")?,"display_name":name}),
        )
    }
}

// Read Cell's versioned, zero-based pages. Keep upstream credentials and
// account profiles out of the CLI's cursor, projections and diagnostics.
fn rows(a: &Account, invitations: bool) -> Result<Vec<Value>> {
    rows_at(a, invitations, &a.workspace["version"])
}

fn rows_at(a: &Account, invitations: bool, version: &Value) -> Result<Vec<Value>> {
    let started = Instant::now();
    let mut out = vec![];
    let mut index = 0u64;
    let mut total = None;
    let mut seen = HashSet::new();
    let (action, order) = if invitations {
        ("invite_history", "id.asc")
    } else {
        ("members", "account_id.asc")
    };
    loop {
        if started.elapsed() > Duration::from_secs(30) {
            return Err(Error::new(
                1,
                "DIRECTORY_TIMEOUT",
                "Member listing exceeded its time budget.",
            ));
        }
        let page = a.api.team(
            &a.token,
            &json!({"action":action,"workspace_id":a.api.workspace,
            "page_index":index,"page_size":100,"order_by":[order]}),
        )?;
        let count = page["total_items"].as_u64().ok_or_else(invalid)?;
        let items = page["items"].as_array().ok_or_else(invalid)?;
        if page["page_index"] != index
            || page["page_size"] != 100
            || page["total_pages"] != count.div_ceil(100)
            || total.replace(count).is_some_and(|n| n != count)
            || items.len() as u64 != count.saturating_sub(index * 100).min(100)
        {
            return Err(conflict());
        }
        for item in items {
            let id = field(item, if invitations { "id" } else { "account_id" })?;
            if item["workspace_id"] != a.api.workspace || !seen.insert(id.to_string()) {
                return Err(conflict());
            }
            out.push(projection(item, invitations)?);
        }
        index += 1;
        if index >= count.div_ceil(100) {
            break;
        }
    }
    if index > 1 && a.api.membership(&a.token)?["version"] != *version {
        return Err(conflict());
    }
    Ok(out)
}

fn target<'a>(items: &'a [Value], query: &str) -> Result<&'a Value> {
    if let Some(item) = items.iter().find(|v| v["account_id"] == query) {
        return Ok(item);
    }
    let matches: Vec<_> = items
        .iter()
        .filter(|v| v["display_name"] == query)
        .collect();
    if let [one] = matches.as_slice() {
        Ok(one)
    } else {
        Err(
            Error::input("MEMBER_REQUIRED", "Select a unique member by ID.")
                .data(json!({"choices":matches})),
        )
    }
}

fn confirm(m: &ArgMatches, id: &str, action: &str, team: &str, interactive: bool) -> Result<()> {
    match m.get_one::<String>("confirm") {
        Some(value) if value == id => Ok(()),
        None if interactive => login::confirm(&format!("{action} {id} in Workspace {team}?")),
        _ => Err(Error::input(
            "CONFIRMATION_REQUIRED",
            "Confirm with the verified target ID.",
        )
        .data(json!({"target":id,"workspace_id":team}))),
    }
}

pub(super) fn run(
    op: &str,
    m: &ArgMatches,
    c: &Value,
    a: &Account,
    interactive: bool,
) -> Result<Value> {
    let owner = a.workspace["role"] == "owner";
    if op == "member.list" {
        return crate::page(m, rows(a, false)?);
    }
    if (op == "member.leave" && owner) || (op != "member.leave" && !owner) {
        return Err(Error::new(
            3,
            "ROLE_REQUIRED",
            "Only the Owner manages other members. The Owner cannot leave.",
        ));
    }
    match op {
        "member.invitations" => crate::page(
            m,
            rows(a, true)?
                .into_iter()
                .filter(|item| item["status"] == "pending")
                .collect(),
        ),
        "member.invite" => invite(a, c, arg(m, "role")?, interactive),
        "member.leave" => {
            let id = field(c, "account_id")?;
            confirm(m, id, "Leave as", &a.api.workspace, interactive)?;
            change(a, "leave", id, None)
        }
        "member.revoke" => {
            let id = arg(m, "invitation")?;
            if !rows(a, true)?
                .iter()
                .any(|item| item["id"] == id && item["status"] == "pending")
            {
                return Err(Error::input(
                    "INVITATION_REQUIRED",
                    "Select an active invitation ID.",
                ));
            }
            confirm(m, id, "Revoke invitation", &a.api.workspace, interactive)?;
            change(a, "revoke", id, None)
        }
        "member.remove" | "member.role" => {
            let members = rows(a, false)?;
            let member = target(&members, arg(m, "member")?)?;
            let id = field(member, "account_id")?;
            if member["role"] == "owner" || c["account_id"] == id {
                return Err(Error::new(
                    3,
                    "OWNER_PROTECTED",
                    "The Owner cannot be removed or demoted.",
                ));
            }
            if op == "member.role" {
                let role = arg(m, "role")?;
                if member["role"] == role {
                    return Ok(json!({"target":id,"role":role,"changed":false}));
                }
                change(a, "change", id, Some(role))
            } else {
                confirm(m, id, "Remove", &a.api.workspace, interactive)?;
                change(a, "remove", id, None)
            }
        }
        _ => Err(invalid()),
    }
}

fn change(a: &Account, action: &str, target: &str, role: Option<&str>) -> Result<Value> {
    let id = Uuid::new_v4().to_string();
    let mut body = json!({"action":action,"operation_id":id,"workspace_id":a.api.workspace,
        "expected_version":a.workspace["version"]});
    match action {
        "revoke" => body["invite_id"] = json!(target),
        "change" | "remove" => {
            body["account_id"] = json!(target);
            body["role"] = json!(role);
        }
        _ => (),
    }
    if let Err(e) = a.api.team(&a.token, &body)
        && !matches!(e.exit, 1 | 5)
    {
        return Err(e);
    }
    // A lost response can still mean the change took effect.
    // Successful writes advance the Workspace version. Pin the readback
    // independently so a second page cannot mix pre-write and current rows.
    let current = |invitations| {
        let workspace = a.api.membership(&a.token)?;
        rows_at(a, invitations, &workspace["version"])
    };
    let confirmed = match action {
        "leave" => a
            .api
            .membership(&a.token)
            .is_err_and(|e| e.code == "ACCESS_DENIED"),
        "revoke" => current(true).is_ok_and(|items| {
            items
                .iter()
                .any(|v| v["id"] == target && v["status"] == "revoked")
        }),
        _ => current(false).is_ok_and(|items| {
            let item = items.iter().find(|v| v["account_id"] == target);
            if let Some(role) = role {
                item.is_some_and(|v| v["role"] == role)
            } else {
                item.is_none()
            }
        }),
    };
    if !confirmed {
        return Err(pending(&id, action));
    }
    Ok(
        json!({"operation_id":id,"workspace_id":a.api.workspace,"target":target,"role":role,"verified":true}),
    )
}

// An invitation secret is returned exactly once. Preserve only the safe
// operation metadata so a subsequent process never silently duplicates it.
fn mark(c: &Value, expected: &Value, next: &Value) -> Result<()> {
    crate::modify_config(|root| {
        let saved = &mut root["teams"][field(c, "alias")?];
        if saved["connection_id"] != c["connection_id"] || saved["pending_invite"] != *expected {
            return Err(conflict());
        }
        saved["pending_invite"] = next.clone();
        Ok(())
    })
}

fn invite(a: &Account, c: &Value, role: &str, interactive: bool) -> Result<Value> {
    let mut tty = login::terminal(interactive)?;
    let open: Vec<_> = rows(a, true)?
        .into_iter()
        .filter(|v| v["status"] == "pending")
        .map(|v| v["id"].clone())
        .collect();
    let previous = &c["pending_invite"];
    let mut id = Uuid::new_v4().to_string();
    if !previous.is_null() {
        let old = field(previous, "operation_id")?;
        let known = previous["existing"].as_array().ok_or_else(invalid)?;
        if open.iter().any(|item| !known.contains(item)) {
            return Err(pending(old, "invite"));
        }
        if previous["version"] == a.workspace["version"] {
            if previous["role"] != role {
                return Err(pending(old, "invite"));
            }
            old.clone_into(&mut id);
        }
    }
    let record =
        json!({"operation_id":id,"existing":open,"version":a.workspace["version"],"role":role});
    mark(c, previous, &record)?;
    let result = a.api.team(
        &a.token,
        &json!({"action":"invite","operation_id":id,
        "workspace_id":a.api.workspace,"expected_version":a.workspace["version"],"role":role}),
    );
    let reply = match result {
        Ok(v) => v,
        Err(e) if !matches!(e.exit, 1 | 5) => {
            mark(c, &record, &Value::Null)?;
            return Err(e);
        }
        _ => return Err(pending(&id, "invite")),
    };
    let invite = &reply["invite"];
    let secret = reply["secret"]
        .as_str()
        .filter(|s| valid_secret(s))
        .ok_or_else(|| pending(&id, "invite"))?;
    if invite["workspace_id"] != a.api.workspace || invite["role"] != role {
        return Err(pending(&id, "invite"));
    }
    let invitation_id = field(invite, "id")?;
    let expires = field(invite, "expires_at")?;
    writeln!(
        tty,
        "Private invitation (share only with the intended member):\n{}join#{secret}",
        field(c, "server")?
    )?;
    tty.flush()?;
    mark(c, &record, &Value::Null)?;
    Ok(
        json!({"operation_id":id,"workspace_id":a.api.workspace,"invitation_id":invitation_id,"role":role,"expires_at":expires}),
    )
}
