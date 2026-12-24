use super::*;
use cell_sdk::Headers;
use serde_json::Value;

#[test]
fn only_a_missing_kv_key_is_an_empty_record() {
    for (status, name, absent) in [
        (404, "not_found", true),
        (404, "NOT_FOUND", true),
        (404, "WORKSPACE_NOT_FOUND", false),
        (404, "OUTCOME_UNKNOWN", false),
        (403, "NOT_FOUND", false),
        (503, "not_found", false),
    ] {
        let error = cell_sdk::resources::Error {
            status,
            name: name.into(),
            message: String::new(),
            data: Value::Null,
            request_id: String::new(),
        };
        assert_eq!(missing_key(&error), absent, "{status} {name}");
    }
}

fn call(method: Method, path: &str) -> Response {
    futures::executor::block_on(handle(Request::new(
        method,
        path,
        None,
        None,
        Headers::new(),
        Vec::new(),
    )))
}

#[test]
fn health_reports_the_running_version() {
    let response = call(Method::Get, "/health");
    assert_eq!(response.status(), 200);
    assert_eq!(
        serde_json::from_slice::<Value>(response.body()).unwrap(),
        json!({"status": "ok", "version": env!("CARGO_PKG_VERSION")})
    );
}

#[test]
fn distinguishes_unsupported_methods_from_unknown_paths() {
    let response = call(Method::Post, "/health");
    assert_eq!(response.status(), 405);
    assert_eq!(response.headers().get("allow"), Some("GET"));
    assert_eq!(call(Method::Get, "/unknown").status(), 404);
}

mod github;
mod mailbox;
mod secrets;

use cell_sdk::http::{OutboundRequest, OutboundResponse};
use futures::executor::block_on;

struct Offline;
impl Transport for Offline {
    fn send(&self, _: OutboundRequest) -> impl Future<Output = Result<OutboundResponse>> {
        std::future::poll_fn(|_| panic!("unexpected outbound call"))
    }
    fn pack(&self, _: OutboundRequest) -> impl Future<Output = Result<Response>> {
        std::future::poll_fn(|_| panic!("unexpected outbound pack request"))
    }
}

fn setting(key: &str) -> Result<String> {
    match key {
        "TH_WORKSPACE_ID" => Ok("team".into()),
        "TH_REALM_ID" => Ok("realm".into()),
        "TH_GITHUB_REPOSITORY" => Ok("example/test".into()),
        "TH_GITHUB_BRANCH" => Ok("main".into()),
        "TH_SECRETS_KEK" => {
            static KEY: std::sync::LazyLock<String> = std::sync::LazyLock::new(|| {
                th_secrets::seal("fixture", "0", &th_secrets::Entries::new())
                    .unwrap()
                    .1
            });
            Ok(KEY.clone())
        }
        "TH_GITHUB_TOKEN" => Ok("synthetic".into()),
        _ => Err(CONFIG),
    }
}

fn member(role: &str) -> Headers {
    let mut headers = Headers::new();
    for (k, v) in [
        ("x-cell-user-id", "alex"),
        ("x-cell-application-id", "app"),
        ("x-cell-realm-id", "realm"),
        ("x-cell-workspace-id", "team"),
        ("x-cell-workspace-role", role),
    ] {
        headers.set(k, v.as_bytes().to_vec());
    }
    headers
}

fn query<T: Transport>(
    transport: T,
    headers: Headers,
    path: &str,
    body: Option<&Value>,
) -> (u16, Value) {
    let method = if body.is_some() {
        Method::Post
    } else {
        Method::Get
    };
    let req = Request::new(
        method,
        path,
        None,
        None,
        headers,
        body.map_or_else(Vec::new, |b| b.to_string().into_bytes()),
    );
    let response = block_on(route(req, setting, transport)).unwrap_or_else(error);
    (
        response.status(),
        serde_json::from_slice(response.body()).unwrap(),
    )
}

#[test]
fn discovery_is_limited_to_public_fields() {
    let mut headers = Headers::new();
    headers.set("x-cell-space", b"example".to_vec());
    assert_eq!(
        query(Offline, headers, "/v1/info", None),
        (200, json!({"space":"example","workspace_id":"team"}))
    );
    assert_eq!(query(Offline, Headers::new(), "/v1/info", None).0, 503);
    assert_eq!(
        query(Offline, member("owner"), "/v1/head?repo=other", None).0,
        400
    );
    assert_eq!(
        query(
            Offline,
            member("owner"),
            "/v1/git/workspace/git-receive-pack",
            Some(&json!({}))
        )
        .0,
        404
    );
}

#[test]
fn all_protected_routes_require_active_membership_before_contacting_storage() {
    let empty = json!({});
    for (path, body) in [
        ("/v1/head", None),
        ("/v1/mailbox", Some(&empty)),
        ("/v1/secrets", None),
        ("/v1/secrets", Some(&empty)),
        ("/v1/git/workspace/info/refs?service=git-upload-pack", None),
        ("/v1/git/workspace/git-upload-pack", Some(&empty)),
        ("/v1/checkpoints", Some(&empty)),
        ("/v1/publishes", Some(&empty)),
        ("/v1/publishes/lookup", Some(&empty)),
    ] {
        assert_eq!(query(Offline, Headers::new(), path, body).0, 401);
        for name in [
            "x-cell-workspace-id",
            "x-cell-workspace-role",
            "x-cell-realm-id",
        ] {
            let mut rejected = member("owner");
            rejected.set(name, b"other".to_vec());
            assert_eq!(query(Offline, rejected, path, body).0, 403);
        }
    }
    assert_eq!(
        query(Offline, member("viewer"), "/v1/publishes", Some(&empty)).0,
        403
    );
    assert_eq!(
        query(Offline, member("editor"), "/v1/publishes", Some(&empty)).0,
        400
    );
}

#[test]
fn pack_and_schema_describe_the_handler() {
    let manifest: Value = serde_json::from_str(include_str!("../cell.json")).unwrap();
    let spec: Value = serde_json::from_str(include_str!("../_cell/openapi.json")).unwrap();
    assert_eq!(manifest["auth"], "public");
    assert_eq!(manifest["limits"]["max_stream_bytes"], 32 * 1024 * 1024);
    assert_eq!(spec["info"]["version"], env!("CARGO_PKG_VERSION"));
    // Cell maps each supported OpenAPI operation to an agent-callable tool.
    assert!(spec["paths"].get("/v1/secrets").is_none());
    assert!(spec["paths"].get("/v1/mailbox").is_none());
    for (path, resource) in spec["paths"].as_object().unwrap() {
        for (method, operation) in resource.as_object().unwrap() {
            let verb = match method.as_str() {
                "get" => Method::Get,
                "post" => Method::Post,
                _ => panic!("unsupported method"),
            };
            let public = matches!(path.as_str(), "/health" | "/v1/info");
            assert_eq!(operation["security"] == json!([]), public);
            assert_eq!(call(Method::Delete, path).status(), 405);
            if !public {
                assert_eq!(call(verb, path).status(), 401);
            }
        }
    }
}
