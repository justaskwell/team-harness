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
    rows_at(a, invitations, &json!(a.workspace.version))
}

fn rows_at(a: &Account, invitations: bool, version: &Value) -> Result<Vec<Value>> {
    directory(&a.api, &a.token, invitations, version)
}
pub(super) fn directory(
    api: &super::Api,
    token: &str,
    invitations: bool,
    version: &Value,
) -> Result<Vec<Value>> {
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
        let page = api.team(
            token,
            &json!({"action":action,"workspace_id":api.workspace,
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
            if item["workspace_id"] != api.workspace || !seen.insert(id.to_string()) {
                return Err(conflict());
            }
            out.push(projection(item, invitations)?);
        }
        index += 1;
        if index >= count.div_ceil(100) {
            break;
        }
    }
    if index > 1 && api.membership(token)?["version"] != *version {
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

fn effect(op: &str, c: &Value, a: &Account, query: &str) -> Result<Value> {
    let subject = match op {
        "member.leave" => json!({"account_id":field(c,"account_id")?,"role":a.workspace.role}),
        "member.revoke" => rows(a, true)?
            .into_iter()
            .find(|v| v["id"] == query && v["status"] == "pending")
            .ok_or_else(|| {
                Error::input("INVITATION_REQUIRED", "Select an active invitation ID.")
            })?,
        "member.remove" => {
            let members = rows(a, false)?;
            let item = target(&members, query)?;
            if item["role"] == "owner" || item["account_id"] == c["account_id"] {
                return Err(Error::new(
                    3,
                    "OWNER_PROTECTED",
                    "The Owner cannot be removed.",
                ));
            }
            item.clone()
        }
        _ => return Err(invalid()),
    };
    let target = field(
        &subject,
        if op == "member.revoke" {
            "id"
        } else {
            "account_id"
        },
    )?;
    Ok(
        json!({"operation":op,"target":target,"subject":subject,"role":a.workspace.role,"version":a.workspace.version,
        "connection_id":c["connection_id"],"account_id":c["account_id"],"server":c["server"],"workspace_id":c["workspace_id"],
        "space":c["space"],"binding_id":c["binding_id"],"application_id":c["application_id"]}),
    )
}

fn reviewed(op: &str, m: &ArgMatches, c: &Value, a: &Account, interactive: bool) -> Result<Value> {
    let confirm = m.get_one::<String>("confirm");
    if confirm.is_none() && !interactive && !m.get_flag("review") {
        return Err(Error::input(
            "REVIEW_REQUIRED",
            "Use --review first, then --confirm <review-id> without a target.",
        ));
    }
    let connection = field(c, "connection_id")?;
    let store = crate::review::Store::connection(connection, confirm.is_none())?;
    let id = if let Some(id) = confirm {
        id.clone()
    } else {
        let query = match op {
            "member.revoke" => arg(m, "invitation")?,
            "member.remove" => arg(m, "member")?,
            _ => field(c, "account_id")?,
        };
        let plan = effect(op, c, a, query)?;
        let id = store.save(op, &plan)?;
        let data = json!({"mode":"review","review_id":id,"plan":plan,
            "confirm_command":["th","member",op.trim_start_matches("member."),"--team",connection,"--confirm",id,"--json"]});
        if m.get_flag("review") {
            return Ok(data);
        }
        eprint!("{}", crate::output::human(data));
        if let Err(e) = login::confirm("Apply this membership change?") {
            store.consume(op, &id)?;
            return Err(e);
        }
        id
    };
    let review = store.load(op, &id)?;
    let subject = field(&review.data, "target")?;
    let selected = crate::connection(Some(
        m.get_one::<String>("team")
            .map_or(connection, String::as_str),
    ))?;
    if selected.connection_id != connection {
        return Err(conflict());
    }
    let current = Account::load(&selected.record)?;
    if effect(op, &selected.record, &current, subject)? != review.data {
        return Err(conflict());
    }
    let pending = store.submit(op, &id)?;
    let mut result = change(
        &current,
        op.trim_start_matches("member."),
        subject,
        None,
        &review.operation_id,
    );
    if let Ok(data) = &mut result {
        if op == "member.leave" {
            crate::secrets::disable(c, "denied")?;
        }
        if op == "member.remove" && review.data["subject"]["role"] == "editor" {
            crate::secrets::rotation(c, data);
        }
    }
    if !matches!(&result, Err(e) if matches!(e.exit,1|5)) {
        std::fs::remove_file(pending)?;
    }
    result
}

pub(super) fn run(
    op: &str,
    m: &ArgMatches,
    c: &Value,
    a: &Account,
    interactive: bool,
) -> Result<Value> {
    let owner = a.workspace.role == "owner";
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
        "member.leave" | "member.revoke" | "member.remove" => reviewed(op, m, c, a, interactive),
        "member.role" => {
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
            let role = arg(m, "role")?;
            if member["role"] == role {
                return Ok(json!({"target":id,"role":role,"changed":false}));
            }
            let mut result = change(a, "change", id, Some(role), &Uuid::new_v4().to_string())?;
            if role == "viewer" {
                crate::secrets::rotation(c, &mut result);
            }
            Ok(result)
        }
        _ => Err(invalid()),
    }
}

fn change(a: &Account, action: &str, target: &str, role: Option<&str>, id: &str) -> Result<Value> {
    let mut body = json!({"action":action,"operation_id":id,"workspace_id":a.api.workspace,
        "expected_version":a.workspace.version});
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
        return Err(pending(id, action));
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
        if previous["version"] == a.workspace.version {
            if previous["role"] != role {
                return Err(pending(old, "invite"));
            }
            old.clone_into(&mut id);
        }
    }
    let record =
        json!({"operation_id":id,"existing":open,"version":a.workspace.version,"role":role});
    mark(c, previous, &record)?;
    let result = a.api.team(
        &a.token,
        &json!({"action":"invite","operation_id":id,
        "workspace_id":a.api.workspace,"expected_version":a.workspace.version,"role":role}),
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
        "One-use invitation link for the intended member:\n{}join#{secret}",
        field(c, "server")?
    )?;
    tty.flush()?;
    mark(c, &record, &Value::Null)?;
    Ok(
        json!({"operation_id":id,"workspace_id":a.api.workspace,"invitation_id":invitation_id,"role":role,"expires_at":expires}),
    )
}
