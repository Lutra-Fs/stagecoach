mod common;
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
fn configuration_rejects_unsafe_bindings_and_urls() {
    let valid = config("https://auth.example/jwks".into());
    valid.validate().unwrap();
    for addr in ["0.0.0.0:8080", "[::]:8080"] {
        let mut config = valid.clone();
        config.listen = addr.parse().unwrap();
        assert!(config.validate().is_err());
    }
    for url in [
        "http://auth.example/jwks",
        "https://user:pass@auth.example.test/jwks",
        "file:///keys",
        "https://auth.example/jwks#fragment",
    ] {
        let mut config = valid.clone();
        config.jwks_url = url.into();
        assert!(config.validate().is_err());
    }
    let mut invalid = valid.clone();
    invalid.allowed_hosts = vec!["*.example".into()];
    assert!(invalid.validate().is_err());
    let mut invalid = valid;
    invalid.public_base_url = "https://mail.example/path".into();
    assert!(invalid.validate().is_err());
}

#[tokio::test]
async fn valid_tokens_for_other_subjects_cannot_call_any_mcp_method() {
    let (url, _, _) = jwks_server().await;
    let cfg = config(url);
    let verifier = Arc::new(JwtVerifier::new(&cfg).unwrap());
    let app = router(cfg, Arc::new(core()), verifier).unwrap();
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
