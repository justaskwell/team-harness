//! This endpoint returns a data key. Never forward its raw response, headers,
//! or an error body to the normal JSON formatter, logs, or diagnostics.
use super::{Error, Result, Value, denied, disable, invalid, sign_in};
use reqwest::{blocking::Client, header::HeaderValue, redirect::Policy};
use serde::{Deserialize, Serialize};
use std::{io::Read, time::Duration};
use zeroize::{Zeroize, Zeroizing};

#[derive(Deserialize)]
pub(super) struct Delivery {
    account_id: String,
    workspace_id: String,
    pub role: String,
    pub revision: String,
    pub snapshot: Option<String>,
    pub key: Option<String>,
    pub last_request_id: Option<String>,
    pub declarations: Vec<String>,
    pub missing: Vec<String>,
}
impl Drop for Delivery {
    fn drop(&mut self) {
        self.key.zeroize();
    }
}

impl Delivery {
    fn verify(&self, c: &Value) -> Result<()> {
        if c["account_id"] != self.account_id
            || c["workspace_id"] != self.workspace_id
            || !self
                .revision
                .parse::<u64>()
                .is_ok_and(|n| n.to_string() == self.revision)
        {
            return Err(invalid());
        }
        if self.role == "viewer" {
            disable(c, "viewer")?;
            if self.snapshot.is_some() || self.key.is_some() {
                return Err(invalid());
            }
        } else if matches!(self.role.as_str(), "owner" | "editor") {
            th_secrets::open(
                &self.workspace_id,
                &self.revision,
                self.snapshot.as_deref().ok_or_else(invalid)?,
                self.key.as_deref().ok_or_else(invalid)?,
            )
            .map_err(|_| invalid())?;
        } else {
            return Err(invalid());
        }
        if self.declarations.len() > th_secrets::MAX_ENTRIES
            || !self.declarations.iter().all(|s| th_secrets::valid_name(s))
            || !self.missing.iter().all(|s| self.declarations.contains(s))
        {
            return Err(invalid());
        }
        Ok(())
    }
}

#[derive(Serialize)]
pub(super) struct Edit<'a> {
    pub operation_id: &'a str,
    pub expected_revision: &'a str,
    pub action: &'a str,
    pub name: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub value: Option<&'a str>,
    pub declarations: Vec<String>,
}

fn unavailable() -> Error {
    Error::new(
        1,
        "SECRETS_UNAVAILABLE",
        "Check the team service and its Secrets configuration. Run th sync when online.",
    )
}

pub(super) fn request(c: &Value, token: &str, edit: Option<&Edit<'_>>) -> Result<Delivery> {
    // The identity adapter pinned this exact server before obtaining the token.
    let url = format!("{}v1/secrets", c["server"].as_str().ok_or_else(invalid)?);
    let client = Client::builder()
        .redirect(Policy::none())
        .connect_timeout(Duration::from_secs(5))
        .timeout(Duration::from_secs(15))
        .build()
        .map_err(|_| unavailable())?;
    let mut session = HeaderValue::from_str(token).map_err(|_| sign_in())?;
    session.set_sensitive(true);
    let req = if let Some(edit) = edit {
        client.post(url).json(edit)
    } else {
        client.get(url)
    };
    let response = req
        .header("X-Cell-Session", session)
        .header(
            "X-Cell-Workspace",
            c["workspace_id"].as_str().ok_or_else(invalid)?,
        )
        .send()
        .map_err(|_| unavailable())?;
    match response.status().as_u16() {
        200 | 201 => {}
        401 => {
            disable(c, "suspended")?;
            return Err(sign_in());
        }
        403 => {
            disable(c, "denied")?;
            return Err(denied());
        }
        409 | 412 => {
            return Err(Error::new(
                4,
                "SECRETS_CONFLICT",
                "The team table changed. Run th sync and review the new revision before retrying.",
            ));
        }
        413 => {
            return Err(Error::input(
                "SECRETS_SIZE_LIMIT",
                "The team table exceeds the service size limit.",
            ));
        }
        400 | 422 => {
            return Err(Error::input(
                "SECRETS_INVALID_EDIT",
                "Check the variable name, size and approved declarations.",
            ));
        }
        404 if edit.is_none() => {
            return Err(Error::new(
                1,
                "SECRETS_UNSUPPORTED",
                "The team service does not offer Secrets.",
            ));
        }
        404 => {
            return Err(Error::input(
                "SECRET_NOT_FOUND",
                "Check the name with th secret list.",
            ));
        }
        _ => return Err(unavailable()),
    }
    let mut bytes = Zeroizing::new(Vec::new());
    response
        .take(1024 * 1024 + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| unavailable())?;
    if bytes.len() > 1024 * 1024 {
        return Err(invalid());
    }
    let delivery: Delivery = serde_json::from_slice(&bytes).map_err(|_| invalid())?;
    delivery.verify(c)?;
    Ok(delivery)
}
