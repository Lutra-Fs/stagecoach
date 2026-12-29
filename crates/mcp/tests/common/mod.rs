#![allow(dead_code)]
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use jsonwebtoken::{Algorithm, EncodingKey, Header};
use rsa::{
    pkcs8::{EncodePrivateKey, LineEnding},
    traits::PublicKeyParts,
    PrivateKey,
};
use serde_json::{json, Value};
use stagecoach_mcp::config::Config;
use std::sync::{
    atomic::{AtomicUsize, Ordering},
    Arc, Mutex, OnceLock,
};

struct TestRng;
impl rsa::rand_core::TryRng for TestRng {
    type Error = std::convert::Infallible;
    fn try_next_u32(&mut self) -> Result<u32, Self::Error> {
        Ok(rand::RngCore::next_u32(&mut rand::thread_rng()))
    }
    fn try_next_u64(&mut self) -> Result<u64, Self::Error> {
        Ok(rand::RngCore::next_u64(&mut rand::thread_rng()))
    }
    fn try_fill_bytes(&mut self, dst: &mut [u8]) -> Result<(), Self::Error> {
        rand::RngCore::fill_bytes(&mut rand::thread_rng(), dst);
        Ok(())
    }
}
impl rsa::rand_core::TryCryptoRng for TestRng {}

pub fn key() -> &'static PrivateKey {
    static KEY: OnceLock<PrivateKey> = OnceLock::new();
    KEY.get_or_init(|| PrivateKey::new(&mut TestRng, 2048).unwrap())
}
pub fn jwk(kid: &str) -> Value {
    json!({"kty":"RSA", "kid":kid, "alg":"RS256", "use":"sig", "n":URL_SAFE_NO_PAD.encode(key().n().to_be_bytes_trimmed_vartime()), "e":URL_SAFE_NO_PAD.encode(key().e().to_be_bytes_trimmed_vartime())})
}
pub fn claims() -> Value {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs();
    json!({"iss":"https://auth.example", "aud":["https://mail.example/mcp"], "exp":now+3600, "nbf":now-10, "sub":"owner"})
}
pub fn token(kid: &str, claims: &Value) -> String {
    let pem = key().to_pkcs8_pem(LineEnding::LF).unwrap();
    let mut header = Header::new(Algorithm::RS256);
    header.kid = Some(kid.into());
    jsonwebtoken::encode(
        &header,
        claims,
        &EncodingKey::from_rsa_pem(pem.as_bytes()).unwrap(),
    )
    .unwrap()
}
pub fn config(jwks_url: String) -> Config {
    Config {
        listen: "127.0.0.1:0".parse().unwrap(),
        public_base_url: "https://mail.example".into(),
        issuer: "https://auth.example".into(),
        jwks_url,
        resource: "https://mail.example/mcp".into(),
        allowed_hosts: vec!["mail.example".into()],
        allowed_subjects: vec!["owner".into()],
        confirmation_ttl_seconds: stagecoach_mcp::config::DEFAULT_CONFIRMATION_TTL,
    }
}
pub async fn jwks_server() -> (String, Arc<Mutex<Value>>, Arc<AtomicUsize>) {
    let keys = Arc::new(Mutex::new(json!({"keys":[jwk("old")]})));
    let calls = Arc::new(AtomicUsize::new(0));
    let keys_copy = keys.clone();
    let calls_copy = calls.clone();
    let app = axum::Router::new().route(
        "/jwks",
        axum::routing::get(move || {
            calls_copy.fetch_add(1, Ordering::SeqCst);
            let value = keys_copy.lock().unwrap().clone();
            async move { axum::Json(value) }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (format!("http://{address}/jwks"), keys, calls)
}
pub fn core() -> stagecoach_mcp::core::Core {
    stagecoach_mcp::core::Core::new(
        stagecoach_journal::testing::FakeMail::default(),
        stagecoach_store::SqliteStore::in_memory().unwrap(),
        vec![],
    )
}
