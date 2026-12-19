use cell_sdk::{Method, Request, Response};
use serde_json::json;

fn error(status: u16, name: &str, message: &str) -> Response {
    Response::json(
        status,
        &json!({"name": name, "message": message, "data": null}),
    )
}

async fn handle(request: Request) -> Response {
    match (request.method(), request.path()) {
        (Method::Get, "/health") => Response::json(
            200,
            &json!({
                "status": "ok",
                "version": env!("CARGO_PKG_VERSION"),
            }),
        ),
        (_, "/health") => {
            error(405, "method_not_allowed", "Use GET /health.").with_header("allow", "GET")
        }
        _ => error(404, "not_found", "Unknown endpoint."),
    }
}

cell_sdk::export!(handle);

#[cfg(test)]
mod tests {
    use super::*;
    use cell_sdk::Headers;
    use serde_json::Value;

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
}
