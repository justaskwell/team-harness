//! The service supplies a Space and Workspace, never a URL for the identity provider.
use super::{Error, Result, field, invalid, login_required};
use reqwest::blocking::{Client, RequestBuilder};
use reqwest::{header::HeaderValue, redirect};
use serde_json::{Value, json};
use std::io::Read;
use std::time::{Duration, Instant};
use url::Url;

pub(super) const ORIGIN: &str = "http://127.0.0.1:13315";
pub(super) const CALLBACK: &str = "http://127.0.0.1:13315/callback";
const CELL: &str = "https://api.cell.cool";

pub(super) struct Target {
    pub server: String,
    pub invitation: Option<String>,
    pub local: bool,
}

fn is_local(url: &Url) -> bool {
    url.scheme() == "http" && url.host_str() == Some("127.0.0.1") && url.port().is_some()
}

pub(super) fn local_api() -> Option<String> {
    if !cfg!(debug_assertions) {
        return None;
    }
    let url = Url::parse(&std::env::var("TH_TEST_CELL_API").ok()?).ok()?;
    (is_local(&url) && url.as_str() == format!("{}/", url.origin().ascii_serialization()))
        .then(|| url.origin().ascii_serialization())
}

pub(super) fn valid_secret(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 512
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"_-".contains(&b))
}

impl Target {
    pub fn parse(raw: &str) -> Result<Self> {
        let bad = || {
            Error::new(
                2,
                "INVALID_TEAM_URL",
                "Use the HTTPS team URL or an invitation link.",
            )
        };
        if raw.chars().any(char::is_control)
            || raw.contains(['\\', '?'])
            || raw.chars().any(char::is_whitespace)
        {
            return Err(bad());
        }
        let mut url = Url::parse(raw).map_err(|_| bad())?;
        let local = is_local(&url) && local_api().is_some();
        if (url.scheme() != "https" && !local)
            || !url.username().is_empty()
            || url.password().is_some()
            || url.host_str().is_none()
            || url.path().contains('%')
            || url.path().contains("//")
        {
            return Err(bad());
        }
        let invitation = if let Some(fragment) = url.fragment() {
            let secret = fragment.to_owned();
            if !valid_secret(&secret) || !url.path().ends_with("/join") {
                return Err(bad());
            }
            let base = url.path().strip_suffix("join").ok_or_else(bad)?.to_owned();
            url.set_path(&base);
            url.set_fragment(None);
            Some(secret)
        } else {
            None
        };
        if !url.path().ends_with('/') {
            url.set_path(&format!("{}/", url.path()));
        }
        Ok(Self {
            server: url.into(),
            invitation,
            local,
        })
    }

    pub fn pinned(c: &Value) -> Result<Self> {
        let server = field(c, "server")?;
        let target = Self::parse(server)?;
        if target.invitation.is_some() || target.server != server {
            return Err(invalid());
        }
        Ok(target)
    }
}

pub(super) struct Api {
    http: Client,
    base: String,
    pub space: String,
    pub workspace: String,
    pub binding: String,
    pub app: String,
}

fn network() -> Error {
    Error::new(
        1,
        "IDENTITY_UNAVAILABLE",
        "Cannot verify team access. Check connectivity and retry the inspection.",
    )
    .data(json!({"verified":false}))
}

const MAX: u64 = 1024 * 1024;
const REQUEST_TIMEOUT: Duration = Duration::from_secs(12);
const DISCOVERY_RETRY_MS: &[u64] = &[250, 500];

// Each read has a single deadline. Only discovery gets a third attempt,
// and only after two failures before headers. Respect every Retry-After.
fn read(builder: RequestBuilder, retry_ms: &[u64]) -> Result<Value> {
    let deadline = Instant::now() + REQUEST_TIMEOUT;
    let Some(first) = builder.try_clone() else {
        return response(builder);
    };
    let mut result = response(first);
    let mut attempts = 1;
    let mut disconnected = true;
    for &delay in retry_ms {
        let Err(error) = &result else { break };
        disconnected &= error.data["connection_failed"] == true;
        if error.code != "IDENTITY_UNAVAILABLE"
            || error.data["retry_after"].is_u64()
            || (attempts > 1 && !disconnected)
            || deadline.saturating_duration_since(Instant::now()) <= Duration::from_secs(1)
        {
            break;
        }
        let Some(next) = builder.try_clone() else {
            break;
        };
        std::thread::sleep(Duration::from_millis(delay));
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            break;
        }
        attempts += 1;
        result = response(next.timeout(remaining));
    }
    if let Err(error) = &mut result
        && error.code == "IDENTITY_UNAVAILABLE"
    {
        error.data["attempts"] = json!(attempts);
    }
    result
}

fn response(builder: RequestBuilder) -> Result<Value> {
    let response = builder
        .send()
        .map_err(|err| network().before_response(&err))?;
    match response.status().as_u16() {
        200 => (),
        401 => return Err(login_required()),
        429 => {
            return Err(Error::new(
                1,
                "IDENTITY_RATE_LIMITED",
                "Retry the identity check later.",
            )
            .data(json!({"retry_after":crate::runtime::retry_after(response.headers())})));
        }
        403 => {
            return Err(Error::new(
                3,
                "ACCESS_DENIED",
                "The account lacks access to this team or action.",
            ));
        }
        409 => {
            return Err(Error::new(
                4,
                "IDENTITY_CONFLICT",
                "Access or Workspace state has changed. Review before retrying.",
            ));
        }
        400 | 404 | 422 => {
            if response.status().as_u16() == 400 {
                let body: Value = serde_json::from_reader(response.take(8192)).unwrap_or_default();
                if body["name"] == "INVALID_WORKSPACE_COMMAND" {
                    return Err(Error::new(
                        1,
                        "WORKSPACE_API_UNAVAILABLE",
                        "The Cell gateway cannot process this Workspace operation. Check the deployed Workspace API version.",
                    ));
                }
            }
            return Err(Error::new(
                2,
                "IDENTITY_INPUT_REJECTED",
                "Check the service URL, application, invitation or operation inputs.",
            ));
        }
        202 => {
            return Err(Error::new(
                5,
                "IDENTITY_PENDING",
                "Inspect the original operation before continuing.",
            ));
        }
        500..=599 => {
            let mut error = network();
            if let Some(wait) = crate::runtime::retry_after(response.headers()) {
                error.data["retry_after"] = json!(wait);
            }
            return Err(error);
        }
        _ => return Err(network()),
    }
    let mut bytes = Vec::new();
    response
        .take(MAX + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| network())?;
    if bytes.len() as u64 > MAX {
        return Err(invalid());
    }
    serde_json::from_slice(&bytes).map_err(|_| invalid())
}

impl Api {
    pub fn discover(
        target: &Target,
        selected: Option<&str>,
        service: Option<&Client>,
    ) -> Result<Self> {
        let mut builder = Client::builder()
            .timeout(REQUEST_TIMEOUT)
            .redirect(redirect::Policy::none());
        if service.is_some() {
            // Leave room for reconnects during mailbox membership checks.
            builder = builder.connect_timeout(Duration::from_secs(3));
        }
        let origin = if target.local {
            builder = builder.no_proxy();
            local_api().ok_or_else(invalid)?
        } else {
            CELL.into()
        };
        let http = builder.build().map_err(|_| network())?;
        // Reuse the mailbox connection for this same-origin GET. Build a
        // fresh request without session headers and keep the identity API
        // on its own client. Always verify the current binding and members.
        let info = read(
            service
                .unwrap_or(&http)
                .get(format!("{}v1/info", target.server))
                .timeout(REQUEST_TIMEOUT),
            DISCOVERY_RETRY_MS,
        )
        .map_err(super::stage("Team service discovery"))?;
        if info.as_object().is_none_or(|o| o.len() != 2) {
            return Err(invalid());
        }
        Self::applications(
            http,
            &origin,
            field(&info, "space")?.into(),
            field(&info, "workspace_id")?.into(),
            selected,
        )
    }
    pub fn operator(space: &str, selected: Option<&str>) -> Result<Self> {
        let local = local_api();
        let mut builder = Client::builder()
            .timeout(REQUEST_TIMEOUT)
            .redirect(redirect::Policy::none());
        if local.is_some() {
            builder = builder.no_proxy();
        }
        Self::applications(
            builder.build().map_err(|_| network())?,
            local.as_deref().unwrap_or(CELL),
            space.into(),
            String::new(),
            selected,
        )
    }
    fn applications(
        http: Client,
        origin: &str,
        space: String,
        workspace: String,
        selected: Option<&str>,
    ) -> Result<Self> {
        if space.is_empty()
            || space.len() > 63
            || space.starts_with('-')
            || space.ends_with('-')
            || space.contains("--")
            || !space
                .bytes()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'-')
        {
            return Err(invalid());
        }
        let base = format!("{origin}/applications/{space}/auth/");
        let found = read(
            http.post(format!("{base}applications"))
                .header("Origin", ORIGIN)
                .json(&json!({})),
            DISCOVERY_RETRY_MS,
        )
        .map_err(super::stage("Cell application discovery"))?;
        let binding = field(&found, "binding_id")?.to_owned();
        let matches: Vec<&str> = found["items"]
            .as_array()
            .ok_or_else(invalid)?
            .iter()
            .filter(|app| app["provider"] == "google" && app["entry"] == "web")
            .map(|app| field(app, "id"))
            .collect::<Result<_>>()?;
        let app = match (selected, &matches[..]) {
            (Some(id), _) if matches.contains(&id) => id,
            (None, [only]) => only,
            _ => {
                return Err(Error::new(
                    2,
                    "APPLICATION_REQUIRED",
                    "Select a registered Google Web application with --application.",
                )
                .data(json!({"applications":matches})));
            }
        }
        .to_owned();
        Ok(Self {
            http,
            base,
            space,
            workspace,
            binding,
            app,
        })
    }

    pub fn verify(c: &Value) -> Result<Self> {
        Self::verify_via(c, None)
    }

    pub fn verify_via(c: &Value, service: Option<&Client>) -> Result<Self> {
        let api = Self::discover(
            &Target::pinned(c)?,
            Some(field(c, "application_id")?),
            service,
        )?;
        if !api.matches(c) {
            return Err(Error::new(
                3,
                "TEAM_BINDING_CHANGED",
                "Verify the team and sign in again before continuing.",
            ));
        }
        Ok(api)
    }

    pub fn matches(&self, c: &Value) -> bool {
        c["space"] == self.space
            && c["binding_id"] == self.binding
            && c["application_id"] == self.app
            && c["workspace_id"] == self.workspace
    }

    pub fn call(&self, path: &str, body: &Value, token: Option<&str>) -> Result<Value> {
        let mut request = self
            .http
            .post(format!("{}{path}", self.base))
            .header("Origin", ORIGIN)
            .json(body);
        if let Some(token) = token {
            if !token
                .split_once('.')
                .is_some_and(|(bid, t)| bid == self.binding && valid_secret(t))
            {
                return Err(login_required());
            }
            let mut value = HeaderValue::from_str(token).map_err(|_| invalid())?;
            value.set_sensitive(true);
            request = request.header("X-Cell-Session", value);
        }
        if path == "account"
            || (path == "workspace"
                && matches!(
                    body["action"].as_str(),
                    Some("list" | "get" | "members" | "invite_history" | "preview")
                ))
        {
            read(request, &[250])
        } else {
            response(request)
        }
    }

    pub fn profile(&self, token: &str) -> Result<Value> {
        let data = self.call("account", &json!({}), Some(token))?;
        let account = field(&data["account"], "id")?;
        if data["session"]["application_id"] != self.app || data["session"]["account_id"] != account
        {
            return Err(invalid());
        }
        Ok(data)
    }

    pub fn team(&self, token: &str, body: &Value) -> Result<Value> {
        self.call("workspace", body, Some(token))
    }

    fn listed_membership(&self, token: &str) -> Result<Value> {
        self.workspaces(token)?
            .into_iter()
            .find(|row| row["workspace_id"] == self.workspace)
            .ok_or_else(|| {
                Error::new(
                    3,
                    "ACCESS_DENIED",
                    "The account is not a member of this team.",
                )
            })
    }
    pub fn workspaces(&self, token: &str) -> Result<Vec<Value>> {
        let mut all = Vec::new();
        let start = std::time::Instant::now();
        let mut index = 0_u64;
        let mut total = None;
        let mut seen = std::collections::HashSet::new();
        loop {
            if start.elapsed() > Duration::from_secs(24) {
                return Err(network());
            }
            let page = self.team(
                token,
                &json!({"action":"list","page_index":index,"page_size":100}),
            )?;
            let count = page["total_items"].as_u64().ok_or_else(invalid)?;
            let rows = page["items"].as_array().ok_or_else(invalid)?;
            if page["page_index"] != index
                || page["page_size"] != 100
                || page["total_pages"] != count.div_ceil(100)
                || total.replace(count).is_some_and(|n| n != count)
                || rows.len() as u64 != count.saturating_sub(index * 100).min(100)
            {
                return Err(invalid());
            }
            for row in rows {
                let id = field(row, "workspace_id")?;
                if !seen.insert(id.to_owned()) {
                    return Err(invalid());
                }
            }
            all.extend_from_slice(rows);
            index += 1;
            if index >= count.div_ceil(100) {
                return Ok(all);
            }
        }
    }

    pub fn membership(&self, token: &str) -> Result<Value> {
        let data = match self.team(
            token,
            &json!({"action":"get","workspace_id":self.workspace}),
        ) {
            // During a gateway rollout a scoped get may be unsupported even though
            // the authoritative directory is available. Never retry a mutation.
            Err(e) if e.code == "WORKSPACE_API_UNAVAILABLE" => self.listed_membership(token)?,
            other => other?,
        };
        if data["workspace_id"] != self.workspace
            || data["status"] != "active"
            || !matches!(data["role"].as_str(), Some("owner" | "editor" | "viewer"))
            || data["version"].as_u64().is_none_or(|v| v == 0)
        {
            return Err(invalid());
        }
        Ok(data)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn custom_service_paths_preserve_the_base_and_strip_private_fragments() {
        let target = Target::parse("https://service.example/th/join#i_x").unwrap();
        assert_eq!(target.server, "https://service.example/th/");
        assert_eq!(target.invitation.as_deref(), Some("i_x"));
        for url in [
            "https://user@service.example/th/",
            "https://service.example/th/?redirect=other",
            "https://service.example/th/#i_x",
            "https://service.example/th/join#",
            "http://service.example/th/",
            "file:///private",
        ] {
            assert!(Target::parse(url).is_err());
        }
    }
}
