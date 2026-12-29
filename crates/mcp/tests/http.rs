use crate::common;
use axum::{
    body::Body,
    http::{Request, StatusCode},
};
use common::*;
use http_body_util::BodyExt;
use serde_json::{json, Value};
use stagecoach_mcp::{
    auth::{AuthError, JwtVerifier, TokenVerifier, Verification},
    server::router,
};
use std::sync::Arc;
use tower::ServiceExt;

struct FakeVerifier;
impl TokenVerifier for FakeVerifier {
    fn verify<'a>(&'a self, token: &'a str) -> Verification<'a> {
        Box::pin(async move {
            if token == "good" {
                Ok(())
            } else {
                Err(AuthError)
            }
        })
    }
}
fn app() -> axum::Router {
    router(
        config("https://auth.example/jwks".into()),
        Arc::new(core()),
        Arc::new(FakeVerifier),
    )
    .unwrap()
}

#[tokio::test]
async fn every_mcp_method_requires_bearer_authentication() {
    for method in ["GET", "POST", "DELETE", "OPTIONS"] {
        let response = app()
            .oneshot(
                Request::builder()
                    .method(method)
                    .uri("/mcp")
                    .header("host", "mail.example")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
        assert_eq!(response.headers()["www-authenticate"], "Bearer resource_metadata=\"https://mail.example/.well-known/oauth-protected-resource/mcp\"");
    }
    let response = app()
        .oneshot(
            Request::builder()
                .uri("/mcp?access_token=good")
                .header("host", "mail.example")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
    let response = app()
        .oneshot(
            Request::builder()
                .uri("/mcp")
                .header("host", "mail.example")
                .header("authorization", "Bearer good")
                .header("authorization", "Bearer good")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
    for authorization in ["Bearer bad", "Basic good", "Bearer ", "Bearer good extra"] {
        let response = app()
            .oneshot(
                Request::builder()
                    .uri("/mcp")
                    .header("host", "mail.example")
                    .header("authorization", authorization)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
    }
}

#[tokio::test]
async fn host_allowlist_is_exact_and_cannot_be_spoofed_with_forwarded_header() {
    for host in ["evil.example", "mail.example.evil", "mail.example:99"] {
        let response = app()
            .oneshot(
                Request::builder()
                    .uri("/mcp")
                    .header("host", host)
                    .header("x-forwarded-host", "mail.example")
                    .header("authorization", "Bearer good")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::MISDIRECTED_REQUEST);
    }
    let response = app()
        .oneshot(
            Request::builder()
                .uri("/mcp")
                .header("authorization", "Bearer good")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::MISDIRECTED_REQUEST);
    let response = app()
        .oneshot(
            Request::builder()
                .uri("/mcp")
                .header("host", "mail.example")
                .header("host", "evil.example")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::MISDIRECTED_REQUEST);
}

#[tokio::test]
async fn metadata_is_public_on_both_paths() {
    for path in [
        "/.well-known/oauth-protected-resource",
        "/.well-known/oauth-protected-resource/mcp",
    ] {
        let response = app()
            .oneshot(
                Request::builder()
                    .uri(path)
                    .header("host", "mail.example")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let value: Value =
            serde_json::from_slice(&response.into_body().collect().await.unwrap().to_bytes())
                .unwrap();
        assert_eq!(
            value["authorization_servers"],
            json!(["https://auth.example"])
        );
        assert_eq!(value["resource"], "https://mail.example/mcp");
        assert_eq!(value["bearer_methods_supported"], json!(["header"]));
    }
}

#[test]
fn configuration_rejects_unsafe_urls_and_bounds_the_confirmation_window() {
    let valid = config("https://auth.example/jwks".into());
    valid.validate().unwrap();
    // A wildcard listener is the operator's choice behind a TLS proxy and a host firewall:
    // the Host gate and the token gate hold either way.
    for addr in ["0.0.0.0:8080", "[::]:8080", "127.0.0.1:8080"] {
        let mut config = valid.clone();
        config.listen = addr.parse().unwrap();
        config.validate().unwrap();
    }
    // A public base URL may carry the path prefix a reverse proxy exposes the server under;
    // its origin is what the browser sees, and the metadata URL follows the prefix.
    let mut prefixed = valid.clone();
    prefixed.public_base_url = "https://mail.example/stagecoach/".into();
    prefixed.validate().unwrap();
    assert_eq!(
        prefixed.metadata_url(),
        "https://mail.example/stagecoach/.well-known/oauth-protected-resource/mcp"
    );
    for url in [
        "http://auth.example/jwks",
        "https://user:pass@auth.example.test/jwks",
        "file:///keys",
        "https://auth.example/jwks#fragment",
        "https://auth.example/jwks?version=1",
    ] {
        let mut config = valid.clone();
        config.jwks_url = url.into();
        let said = config.validate().unwrap_err();
        assert!(said.contains("mcp.jwks_url"), "{said}");
    }
    let mut invalid = valid.clone();
    invalid.allowed_hosts = vec!["*.example".into()];
    assert!(invalid.validate().is_err());
    let mut invalid = valid.clone();
    invalid.issuer = "http://auth.example".into();
    assert!(invalid
        .validate()
        .unwrap_err()
        .contains("mcp.issuer requires HTTPS"));
    // The confirmation window is one hour by default and bounded to a minute .. a day.
    for ttl in [0, 59, 86_401, u64::MAX] {
        let mut config = valid.clone();
        config.confirmation_ttl_seconds = ttl;
        assert!(config
            .validate()
            .unwrap_err()
            .contains("mcp.confirmation_ttl_seconds"));
    }
    for ttl in [60, 900, 3600, 86_400] {
        let mut config = valid.clone();
        config.confirmation_ttl_seconds = ttl;
        config.validate().unwrap();
    }
    let omitted: stagecoach_mcp::config::Config = serde_json::from_value(json!({
        "listen":"127.0.0.1:8080", "issuer":"https://auth.example",
        "resource":"https://mail.example/mcp", "allowed_subjects":["owner"]
    }))
    .unwrap();
    assert_eq!(omitted.confirmation_ttl_seconds, 3600);
    // subject allowlist is required and nonempty in configuration.
    {
        let good = serde_json::json!({"listen":"127.0.0.1:8080","public_base_url":"https://mail.example","issuer":"https://auth.example","jwks_url":"https://auth.example/keys","resource":"https://mail.example/mcp","allowed_hosts":["mail.example"],"allowed_subjects":["owner"]});
        let mut missing = good.clone();
        missing.as_object_mut().unwrap().remove("allowed_subjects");
        assert!(serde_json::from_value::<stagecoach_mcp::config::Config>(missing).is_err());
        for subjects in [
            json!([]),
            json!([""]),
            json!(["  "]),
            json!(["owner", "\n"]),
        ] {
            let mut c = good.clone();
            c["allowed_subjects"] = subjects;
            assert!(serde_json::from_value::<stagecoach_mcp::config::Config>(c)
                .unwrap()
                .validate()
                .is_err());
        }
    }
}

#[tokio::test]
async fn valid_tokens_for_other_subjects_cannot_call_any_mcp_method() {
    let (url, _, _) = jwks_server().await;
    let cfg = config(url);
    let verifier = Arc::new(JwtVerifier::new(&cfg).unwrap());
    let app = router(cfg, Arc::new(core()), verifier).unwrap();
    let request = Request::post("/mcp").header("host","mail.example")
        .header("authorization",format!("Bearer {}", token("old",&claims())))
        .header("accept","application/json, text/event-stream")
        .header("content-type","application/json")
        .header("mcp-protocol-version","2026-07-28")
        .header("Mcp-Method","tools/list")
        .body(Body::from(json!({"jsonrpc":"2.0","id":1,"method":"tools/list","params":{"_meta":{"io.modelcontextprotocol/protocolVersion":"2026-07-28","io.modelcontextprotocol/clientCapabilities":{}}}}).to_string())).unwrap();
    let response = app.clone().oneshot(request).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    assert!(serde_json::from_slice::<Value>(&bytes).unwrap()["result"]["tools"].is_array());
    let mut other = claims();
    other["sub"] = json!("someone-else");
    let bearer = token("old", &other);
    for method in ["GET", "POST", "DELETE", "OPTIONS"] {
        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .method(method)
                    .uri("/mcp")
                    .header("host", "mail.example")
                    .header("authorization", format!("Bearer {bearer}"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
    }
}
