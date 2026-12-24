//! Cell supplies trusted identity headers. The application binds every protected
//! request to the deployment's realm, business workspace and current role.
use cell_sdk::{Method, Request, Response};
use history::{CONFIG, Cell, Error, INPUT, Repository, Result, Transport};
use serde_json::json;

mod mailbox;
mod secrets;

// SDK 0.13 converts a lowercase key-not-found response to None. The hosted
// runtime uses NOT_FOUND. Normalize only the result of an individual KV get,
// never a failed Workspace lookup or an arbitrary 404.
async fn workspace_entry<T: serde::de::DeserializeOwned>(
    key: &str,
) -> cell_sdk::resources::Result<Option<cell_sdk::resources::Entry<T>>> {
    let kv = cell_sdk::resources::workspace()?.kv();
    match kv.get_entry(key).await {
        Err(e) if missing_key(&e) => Ok(None),
        other => other,
    }
}

fn missing_key(e: &cell_sdk::resources::Error) -> bool {
    e.status == 404 && matches!(e.name.as_str(), "NOT_FOUND" | "not_found")
}

const SIGN_IN: Error = Error::new(401, "login_required", "Sign in to this team.");
const DENIED: Error = Error::new(403, "access_denied", "Verify the team membership and role.");

fn error(problem: Error) -> Response {
    Response::json(
        problem.status,
        &json!({
            "name":problem.name, "message":problem.message, "data":null
        }),
    )
}

fn authorize<'a>(
    request: &'a Request,
    realm: &str,
    workspace: &str,
    write: bool,
) -> Result<&'a str> {
    let user = request.user().ok_or(SIGN_IN)?;
    let (id, role) = user.workspace.ok_or(DENIED)?;
    if user.id.is_empty()
        || user.application_id.is_empty()
        || user.realm_id != realm
        || id != workspace
        || !(matches!(role, "owner" | "editor") || !write && role == "viewer")
    {
        return Err(DENIED);
    }
    Ok(user.id)
}

fn variable(key: &str) -> Result<String> {
    cell_sdk::config::require(key)
        .ok()
        .filter(|v| !v.is_empty() && v.trim() == v && !v.chars().any(char::is_control))
        .ok_or(CONFIG)
}

async fn route<T: Transport>(
    request: Request,
    read: impl Fn(&str) -> Result<String>,
    transport: T,
) -> Result<Response> {
    route_with_store(request, read, transport, &secrets::WorkspaceKv).await
}

async fn route_with_store<T: Transport>(
    request: Request,
    read: impl Fn(&str) -> Result<String>,
    transport: T,
    tables: &impl secrets::Store,
) -> Result<Response> {
    if request.path() == "/v1/mailbox" {
        return mailbox::handle(request, &read, &mailbox::store::WorkspaceKv).await;
    }
    if request.path() == "/v1/secrets" {
        return secrets::handle(request, &read, tables).await;
    }
    let method = match request.path() {
        "/health" | "/v1/info" | "/v1/head" | "/v1/git/workspace/info/refs" => Method::Get,
        "/v1/git/workspace/git-upload-pack"
        | "/v1/checkpoints"
        | "/v1/publishes"
        | "/v1/publishes/lookup" => Method::Post,
        _ => return Err(Error::new(404, "not_found", "Unknown endpoint.")),
    };
    if request.method() != &method {
        return Ok(error(Error::new(
            405,
            "method_not_allowed",
            "Check the HTTP method.",
        ))
        .with_header("allow", method.as_str()));
    }
    if request.query().is_some() && request.path() != "/v1/git/workspace/info/refs" {
        return Err(INPUT);
    }
    match request.path() {
        "/health" => {
            return Ok(Response::json(
                200,
                &json!({"status":"ok","version":env!("CARGO_PKG_VERSION")}),
            ));
        }
        "/v1/info" => {
            let space = request.space().filter(|v| !v.is_empty()).ok_or(CONFIG)?;
            return Ok(Response::json(
                200,
                &json!({"space":space,"workspace_id":read("TH_WORKSPACE_ID")?}),
            ));
        }
        _ => {}
    }
    request.user().ok_or(SIGN_IN)?;
    let workspace = read("TH_WORKSPACE_ID")?;
    let write = request.path() == "/v1/publishes";
    let user = authorize(&request, &read("TH_REALM_ID")?, &workspace, write)?;
    let repo = Repository::new(
        read("TH_GITHUB_REPOSITORY")?,
        read("TH_GITHUB_BRANCH")?,
        read("TH_GITHUB_TOKEN")?,
        workspace,
        user.to_owned(),
        transport,
    )?;
    match request.path() {
        "/v1/head" => Ok(Response::json(200, &repo.describe().await?)),
        "/v1/checkpoints" => history::checkpoints(&repo, request.body()).await,
        "/v1/git/workspace/info/refs" => history::advertise(&request),
        "/v1/git/workspace/git-upload-pack" => history::upload(&repo, &request).await,
        "/v1/publishes" | "/v1/publishes/lookup" => {
            publish::handle(&repo, request.into_body(), !write).await
        }
        _ => Err(INPUT),
    }
}

async fn handle(request: Request) -> Response {
    route(request, variable, Cell)
        .await
        .unwrap_or_else(error)
        .with_header("cache-control", "no-store")
}

cell_sdk::export!(handle);

#[cfg(test)]
mod tests;
