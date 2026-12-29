use crate::common;
use common::*;
use serde_json::json;
use stagecoach_mcp::auth::{JwtVerifier, TokenVerifier};
use std::sync::atomic::Ordering;

#[tokio::test]
async fn invalid_claims_are_rejected() {
    let (url, _, _) = jwks_server().await;
    let verifier = JwtVerifier::new(&config(url)).unwrap();
    for (field, value) in [
        ("iss", json!("https://wrong.example")),
        ("aud", json!(["wrong"])),
        ("exp", json!(1)),
        ("nbf", json!(9999999999u64)),
    ] {
        let mut claims = claims();
        claims[field] = value;
        assert!(
            verifier.verify(&token("old", &claims)).await.is_err(),
            "{field}"
        );
    }
    for field in ["iss", "aud", "exp"] {
        let mut claims = claims();
        claims.as_object_mut().unwrap().remove(field);
        assert!(
            verifier.verify(&token("old", &claims)).await.is_err(),
            "missing {field}"
        );
    }
    // subject is required exact and independent of issuer and audience.
    {
        let (url, _, _) = jwks_server().await;
        let mut config = config(url);
        config.allowed_subjects = vec!["owner".into(), "second-owner-id".into()];
        let verifier = JwtVerifier::new(&config).unwrap();
        for subject in [json!("owner"), json!("second-owner-id")] {
            let mut c = claims();
            c["sub"] = subject;
            verifier.verify(&token("old", &c)).await.unwrap();
        }
        for subject in [
            json!("other-user"),
            json!("Owner"),
            json!("owner "),
            json!(""),
            json!(null),
            json!(42),
            json!(["owner"]),
            json!({"id":"owner"}),
        ] {
            let mut c = claims();
            c["sub"] = subject;
            assert!(verifier.verify(&token("old", &c)).await.is_err());
        }
        let mut c = claims();
        c.as_object_mut().unwrap().remove("sub");
        assert!(verifier.verify(&token("old", &c)).await.is_err());
    }
}

#[tokio::test]
async fn unknown_kid_refreshes_then_rejects_if_still_absent() {
    let (url, keys, calls) = jwks_server().await;
    let verifier = JwtVerifier::new(&config(url)).unwrap();
    let cached = token("old", &claims());
    verifier.verify(&cached).await.unwrap();
    verifier.verify(&cached).await.unwrap();
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    tokio::time::pause();
    tokio::time::advance(std::time::Duration::from_secs(31)).await;
    tokio::time::resume();
    *keys.lock().unwrap() = json!({"keys":[jwk("new")]});
    verifier.verify(&token("new", &claims())).await.unwrap();
    assert_eq!(calls.load(Ordering::SeqCst), 2);
    assert!(verifier.verify(&token("absent", &claims())).await.is_err());
    assert_eq!(calls.load(Ordering::SeqCst), 2);
}

#[tokio::test]
async fn none_and_hs256_cannot_confuse_rsa_keys() {
    use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
    use jsonwebtoken::{Algorithm, EncodingKey, Header};
    let (url, _, calls) = jwks_server().await;
    let verifier = JwtVerifier::new(&config(url)).unwrap();
    let unsigned = format!(
        "{}.{}.",
        URL_SAFE_NO_PAD.encode(r#"{"alg":"none","kid":"old"}"#),
        URL_SAFE_NO_PAD.encode(claims().to_string())
    );
    assert!(verifier.verify(&unsigned).await.is_err());
    let mut header = Header::new(Algorithm::HS256);
    header.kid = Some("old".into());
    let confused = jsonwebtoken::encode(
        &header,
        &claims(),
        &EncodingKey::from_secret(jwk("old").to_string().as_bytes()).unwrap(),
    )
    .unwrap();
    assert!(verifier.verify(&confused).await.is_err());
    assert_eq!(calls.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn wrong_signature_duplicate_kid_and_key_restrictions_fail() {
    let (url, keys, _) = jwks_server().await;
    let original = token("old", &claims());
    let mut damaged = original.clone().into_bytes();
    let i = damaged.iter().rposition(|b| *b == b'.').unwrap() + 5;
    damaged[i] = if damaged[i] == b'A' { b'B' } else { b'A' };
    let verifier = JwtVerifier::new(&config(url.clone())).unwrap();
    assert!(verifier
        .verify(std::str::from_utf8(&damaged).unwrap())
        .await
        .is_err());
    for (field, value) in [
        ("use", json!("enc")),
        ("alg", json!("RS512")),
        ("key_ops", json!(["sign"])),
    ] {
        let mut key = jwk("old");
        key[field] = value;
        *keys.lock().unwrap() = json!({"keys":[key]});
        assert!(JwtVerifier::new(&config(url.clone()))
            .unwrap()
            .verify(&original)
            .await
            .is_err());
    }
    *keys.lock().unwrap() = json!({"keys":[jwk("old"),jwk("old")]});
    assert!(JwtVerifier::new(&config(url))
        .unwrap()
        .verify(&original)
        .await
        .is_err());
}

#[tokio::test]
async fn es256_is_supported_and_scalar_audience_is_valid() {
    use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
    use jsonwebtoken::{Algorithm, EncodingKey, Header};
    use p256::{
        elliptic_curve::sec1::ToEncodedPoint,
        pkcs8::{EncodePrivateKey, LineEnding},
        SecretKey,
    };
    let key = SecretKey::random(&mut rand::thread_rng());
    let point = key.public_key().to_encoded_point(false);
    let (url, keys, _) = jwks_server().await;
    *keys.lock().unwrap() = json!({"keys":[{"kty":"EC", "crv":"P-256", "kid":"ec", "alg":"ES256", "x":URL_SAFE_NO_PAD.encode(point.x().unwrap()), "y":URL_SAFE_NO_PAD.encode(point.y().unwrap())}]});
    let mut header = Header::new(Algorithm::ES256);
    header.kid = Some("ec".into());
    let pem = key.to_pkcs8_pem(LineEnding::LF).unwrap();
    let mut claims = claims();
    claims["aud"] = json!("https://mail.example/mcp");
    let token = jsonwebtoken::encode(
        &header,
        &claims,
        &EncodingKey::from_ec_pem(pem.as_bytes()).unwrap(),
    )
    .unwrap();
    JwtVerifier::new(&config(url))
        .unwrap()
        .verify(&token)
        .await
        .unwrap();
}

/// Every asymmetric algorithm an authorization server signs with is accepted, each with
/// the key checks kept: the JWK must match the token's algorithm, family and curve, and the
/// claims must still name this issuer, audience and an allowed subject.
#[tokio::test]
async fn every_asymmetric_algorithm_verifies_with_matching_keys_only() {
    use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
    use jsonwebtoken::{Algorithm, EncodingKey, Header};
    use p384::{
        elliptic_curve::{sec1::ToSec1Point, Generate},
        pkcs8::{EncodePrivateKey, LineEnding},
        SecretKey,
    };
    use rsa::traits::PublicKeyParts;
    use serde_json::Value;
    let (url, keys, _) = jwks_server().await;
    let verifier = JwtVerifier::new(&config(url)).unwrap();
    let pem = common::key().to_pkcs8_pem(LineEnding::LF).unwrap();
    let rsa = EncodingKey::from_rsa_pem(pem.as_bytes()).unwrap();
    let p384 = SecretKey::generate();
    let point = p384.public_key().to_sec1_point(false);
    let ec =
        EncodingKey::from_ec_pem(p384.to_pkcs8_pem(LineEnding::LF).unwrap().as_bytes()).unwrap();
    let mut seed = [0u8; 32];
    rand::RngCore::fill_bytes(&mut rand::thread_rng(), &mut seed);
    let ed = ed25519_dalek::SigningKey::from_bytes(&seed);
    let okp = EncodingKey::from_ed_der(ed.to_pkcs8_der().unwrap().as_bytes());
    let n = URL_SAFE_NO_PAD.encode(common::key().n().to_be_bytes_trimmed_vartime());
    let e = URL_SAFE_NO_PAD.encode(common::key().e().to_be_bytes_trimmed_vartime());
    let families: [(Algorithm, &str, Value, &EncodingKey); 3] = [
        (
            Algorithm::RS512,
            "rsa",
            json!({"kty":"RSA", "kid":"rsa", "use":"sig", "n":n, "e":e}),
            &rsa,
        ),
        (
            Algorithm::ES384,
            "p384",
            json!({"kty":"EC", "crv":"P-384", "kid":"p384", "use":"sig",
                   "x":URL_SAFE_NO_PAD.encode(point.x().unwrap()),
                   "y":URL_SAFE_NO_PAD.encode(point.y().unwrap())}),
            &ec,
        ),
        (
            Algorithm::EdDSA,
            "ed",
            json!({"kty":"OKP", "crv":"Ed25519", "kid":"ed", "use":"sig",
                   "x":URL_SAFE_NO_PAD.encode(ed.verifying_key().to_bytes())}),
            &okp,
        ),
    ];
    for (family, kid, jwk, key) in &families {
        *keys.lock().unwrap() = json!({"keys":[jwk.clone()]});
        for algorithm in [
            Algorithm::RS256,
            Algorithm::RS384,
            Algorithm::RS512,
            Algorithm::PS256,
            Algorithm::PS384,
            Algorithm::PS512,
        ] {
            if algorithm.family() != family.family() {
                continue;
            }
            let mut header = Header::new(algorithm);
            header.kid = Some(kid.to_string());
            let token = jsonwebtoken::encode(&header, &claims(), key).unwrap();
            assert_eq!(
                verifier.subject(&token).await.unwrap(),
                "owner",
                "{algorithm:?}"
            );
            // The claim checks are unchanged: a wrong audience is still refused.
            let mut wrong = claims();
            wrong["aud"] = json!("https://other.example/mcp");
            let token = jsonwebtoken::encode(&header, &wrong, key).unwrap();
            assert!(verifier.subject(&token).await.is_err(), "{algorithm:?}");
        }
    }
    // A JWK restricted to one algorithm refuses a token signed with another of the same
    // family, and a curve key refuses the algorithm of another curve.
    // (Fresh kids: the verifier caches the keys it fetched for the ones above.)
    *keys.lock().unwrap() = json!({"keys":[{
        "kty":"RSA", "kid":"rsa-restricted", "alg":"RS256", "use":"sig", "n":n, "e":e}]});
    let mut header = Header::new(Algorithm::RS512);
    header.kid = Some("rsa-restricted".into());
    let token = jsonwebtoken::encode(&header, &claims(), &rsa).unwrap();
    assert!(verifier.subject(&token).await.is_err());
    *keys.lock().unwrap() = json!({"keys":[{
        "kty":"EC", "crv":"P-384", "kid":"p384-restricted", "alg":"ES256", "use":"sig",
        "x":URL_SAFE_NO_PAD.encode(point.x().unwrap()),
        "y":URL_SAFE_NO_PAD.encode(point.y().unwrap())}]});
    let mut header = Header::new(Algorithm::ES384);
    header.kid = Some("p384-restricted".into());
    let token = jsonwebtoken::encode(&header, &claims(), &ec).unwrap();
    assert!(verifier.subject(&token).await.is_err());
    // A key of another family entirely cannot verify a token, whatever its JWK says.
    *keys.lock().unwrap() = json!({"keys":[{
        "kty":"OKP", "crv":"Ed25519", "kid":"ed-rsa-token", "use":"sig",
        "x":URL_SAFE_NO_PAD.encode(ed.verifying_key().to_bytes())}]});
    let token = common::token("ed-rsa-token", &claims());
    assert!(verifier.subject(&token).await.is_err());
}

#[tokio::test]
async fn absent_keys_are_coalesced_without_blocking_cached_tokens() {
    use std::sync::{atomic::AtomicUsize, Arc};
    use std::time::Duration;
    use tokio::sync::{Notify, Semaphore};
    let valid = token("old", &claims());
    let absent = token("absent", &claims());
    let keys = json!({"keys":[jwk("old")]});
    let calls = Arc::new(AtomicUsize::new(0));
    let entered = Arc::new(Notify::new());
    let release = Arc::new(Semaphore::new(0));
    let app = axum::Router::new().route(
        "/jwks",
        axum::routing::get({
            let calls = calls.clone();
            let entered = entered.clone();
            let release = release.clone();
            move || {
                let n = calls.fetch_add(1, Ordering::SeqCst);
                let entered = entered.clone();
                let release = release.clone();
                let keys = keys.clone();
                async move {
                    if n > 0 {
                        entered.notify_one();
                        release.acquire().await.unwrap().forget();
                    }
                    axum::Json(keys)
                }
            }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/jwks", listener.local_addr().unwrap());
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let verifier = Arc::new(JwtVerifier::new(&config(url)).unwrap());
    verifier.verify(&valid).await.unwrap();
    // Fresh successful fetches also suppress immediately repeated absent kids.
    for _ in 0..5 {
        assert!(verifier.verify(&absent).await.is_err());
    }
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    tokio::time::pause();
    tokio::time::advance(Duration::from_secs(31)).await;
    tokio::time::resume();
    let pending = tokio::spawn({
        let verifier = verifier.clone();
        let absent = absent.clone();
        async move { verifier.verify(&absent).await }
    });
    tokio::time::timeout(Duration::from_secs(2), entered.notified())
        .await
        .unwrap();
    // This must finish while the unrelated refresh is still blocked by the server.
    tokio::time::timeout(Duration::from_secs(1), verifier.verify(&valid))
        .await
        .unwrap()
        .unwrap();
    let mut waiters = vec![];
    for _ in 0..10 {
        let verifier = verifier.clone();
        let absent = absent.clone();
        waiters.push(tokio::spawn(async move { verifier.verify(&absent).await }));
    }
    release.add_permits(1);
    assert!(pending.await.unwrap().is_err());
    for waiter in waiters {
        assert!(waiter.await.unwrap().is_err());
    }
    assert_eq!(calls.load(Ordering::SeqCst), 2);
    server.abort();
}

#[tokio::test]
async fn failed_refresh_is_rate_limited_and_preserves_fresh_cached_keys() {
    use axum::response::IntoResponse;
    use std::{
        sync::{atomic::AtomicUsize, Arc},
        time::Duration,
    };
    let valid = token("old", &claims());
    let absent = token("absent", &claims());
    let calls = Arc::new(AtomicUsize::new(0));
    let app = axum::Router::new().route(
        "/jwks",
        axum::routing::get({
            let calls = calls.clone();
            move || {
                let n = calls.fetch_add(1, Ordering::SeqCst);
                async move {
                    if n == 0 {
                        axum::Json(json!({"keys":[jwk("old")]})).into_response()
                    } else {
                        axum::http::StatusCode::SERVICE_UNAVAILABLE.into_response()
                    }
                }
            }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/jwks", listener.local_addr().unwrap());
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let verifier = JwtVerifier::new(&config(url)).unwrap();
    verifier.verify(&valid).await.unwrap();
    tokio::time::pause();
    tokio::time::advance(Duration::from_secs(31)).await;
    tokio::time::resume();
    for _ in 0..10 {
        assert!(verifier.verify(&absent).await.is_err());
    }
    assert_eq!(calls.load(Ordering::SeqCst), 2);
    verifier.verify(&valid).await.unwrap();
    // Expired cache entries must not be served when refresh fails.
    tokio::time::pause();
    tokio::time::advance(Duration::from_secs(301)).await;
    tokio::time::resume();
    assert!(verifier.verify(&valid).await.is_err());
    assert!(verifier.verify(&valid).await.is_err());
    assert_eq!(calls.load(Ordering::SeqCst), 3);
    server.abort();
}

#[test]
fn resource_derives_host_and_public_origin_without_changing_subjects() {
    let config: stagecoach_mcp::config::Config = serde_json::from_value(json!({
        "listen":"127.0.0.1:8080", "issuer":"https://auth.example",
        "resource":"https://mail.example:8443/mcp", "allowed_subjects":["owner", "other"]
    }))
    .unwrap();
    config.validate().unwrap();
    let resolved = config.resolved().unwrap();
    assert_eq!(resolved.allowed_hosts, ["mail.example:8443"]);
    assert_eq!(resolved.public_base_url, "https://mail.example:8443");
    assert_eq!(resolved.allowed_subjects, ["owner", "other"]);
    assert!(resolved.jwks_url.is_empty());
}

#[tokio::test]
async fn discovers_keys_from_exact_issuer_metadata() {
    for matches in [true, false] {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let issuer = format!("http://{}", listener.local_addr().unwrap());
        let metadata_issuer = if matches {
            issuer.clone()
        } else {
            format!("{issuer}/different")
        };
        let metadata =
            json!({"issuer":metadata_issuer, "jwks_uri":format!("{issuer}/keys?version=fixture")});
        let keys = json!({"keys":[common::jwk("old")]});
        let app = axum::Router::new()
            .route(
                "/.well-known/openid-configuration",
                axum::routing::get(move || {
                    let metadata = metadata.clone();
                    async move { axum::Json(metadata) }
                }),
            )
            .route(
                "/keys",
                axum::routing::get(move || {
                    let keys = keys.clone();
                    async move { axum::Json(keys) }
                }),
            );
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let mut config = common::config(String::new());
        config.issuer = issuer.clone();
        let verifier = JwtVerifier::new(&config).unwrap();
        let mut claims = common::claims();
        claims["iss"] = json!(issuer);
        assert_eq!(
            verifier
                .verify(&common::token("old", &claims))
                .await
                .is_ok(),
            matches
        );
        server.abort();
    }
}
