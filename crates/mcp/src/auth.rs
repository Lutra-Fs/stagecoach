use jsonwebtoken::{decode, decode_header, jwk::JwkSet, Algorithm, DecodingKey, Validation};
use std::{future::Future, pin::Pin, time::Duration};
use tokio::{sync::Mutex, time::Instant};

#[derive(Debug, thiserror::Error)]
#[error("access token rejected; obtain a fresh token from the configured authorization server")]
pub struct AuthError;

pub type Verification<'a> = Pin<Box<dyn Future<Output = Result<(), AuthError>> + Send + 'a>>;

pub type SubjectVerification<'a> =
    Pin<Box<dyn Future<Output = Result<String, AuthError>> + Send + 'a>>;

pub trait TokenVerifier: Send + Sync + 'static {
    fn verify<'a>(&'a self, token: &'a str) -> Verification<'a>;
    // Legacy custom verifiers permit reads but cannot authorize subject-bound mail writes.
    fn subject<'a>(&'a self, token: &'a str) -> SubjectVerification<'a> {
        Box::pin(async move {
            self.verify(token).await?;
            Ok(String::new())
        })
    }
}

struct Cache {
    keys: JwkSet,
    fetched: Instant,
}

/// Only the configured URL supplies keys; token-controlled jku/x5u URLs are never used.
pub struct JwtVerifier {
    client: reqwest::Client,
    jwks_url: String,
    issuer: String,
    audience: String,
    allowed_subjects: Vec<String>,
    cache: Mutex<Option<Cache>>,
    ttl: Duration,
    refresh: Mutex<Option<Instant>>,
    refresh_interval: Duration,
}

impl JwtVerifier {
    pub fn new(config: &crate::config::Config) -> Result<Self, String> {
        config.validate()?;
        Ok(Self {
            client: reqwest::Client::builder()
                .timeout(Duration::from_secs(10))
                .redirect(reqwest::redirect::Policy::none())
                .build()
                .map_err(|_| "could not create JWKS client")?,
            jwks_url: config.jwks_url.clone(),
            issuer: config.issuer.clone(),
            audience: config.resource.clone(),
            allowed_subjects: config.allowed_subjects.clone(),
            cache: Mutex::new(None),
            ttl: Duration::from_secs(300),
            refresh: Mutex::new(None),
            refresh_interval: Duration::from_secs(30),
        })
    }

    async fn cached_keys(&self, kid: &str) -> Option<JwkSet> {
        self.cache
            .lock()
            .await
            .as_ref()
            .filter(|c| c.fetched.elapsed() < self.ttl && c.keys.find(kid).is_some())
            .map(|c| c.keys.clone())
    }

    async fn keys_for(&self, kid: &str) -> Result<JwkSet, AuthError> {
        if let Some(keys) = self.cached_keys(kid).await {
            return Ok(keys);
        }
        // Coalesce fetches, but never hold the cache mutex over network I/O.
        let mut last_attempt = self.refresh.lock().await;
        if let Some(keys) = self.cached_keys(kid).await {
            return Ok(keys);
        }
        if last_attempt.is_some_and(|at| at.elapsed() < self.refresh_interval) {
            return Err(AuthError);
        }
        // Record before awaiting so failures and cancellation are rate limited too.
        *last_attempt = Some(Instant::now());
        let keys = self.fetch_keys().await?;
        *self.cache.lock().await = Some(Cache {
            keys: keys.clone(),
            fetched: Instant::now(),
        });
        Ok(keys)
    }

    async fn fetch_keys(&self) -> Result<JwkSet, AuthError> {
        let uri = if self.jwks_url.is_empty() {
            let discovery = format!(
                "{}/.well-known/openid-configuration",
                self.issuer.trim_end_matches('/')
            );
            let metadata: serde_json::Value = self.fetch_json(&discovery).await?;
            if metadata["issuer"].as_str() != Some(&self.issuer) {
                return Err(AuthError);
            }
            let uri = metadata["jwks_uri"].as_str().ok_or(AuthError)?;
            let url = url::Url::parse(uri).map_err(|_| AuthError)?;
            let loopback = url.host_str().is_some_and(|h| {
                h == "localhost"
                    || h.trim_matches(['[', ']'])
                        .parse::<std::net::IpAddr>()
                        .is_ok_and(|ip| ip.is_loopback())
            });
            if !(url.scheme() == "https" || url.scheme() == "http" && loopback)
                || !url.username().is_empty()
                || url.password().is_some()
                || url.fragment().is_some()
            {
                return Err(AuthError);
            }
            uri.to_owned()
        } else {
            self.jwks_url.clone()
        };
        self.fetch_json(&uri).await
    }

    async fn fetch_json<T: serde::de::DeserializeOwned>(&self, uri: &str) -> Result<T, AuthError> {
        let mut response = self
            .client
            .get(uri)
            .send()
            .await
            .map_err(|_| AuthError)?
            .error_for_status()
            .map_err(|_| AuthError)?;
        if response.content_length().is_some_and(|n| n > 1_048_576) {
            return Err(AuthError);
        }
        let mut bytes = Vec::new();
        while let Some(chunk) = response.chunk().await.map_err(|_| AuthError)? {
            if bytes.len() + chunk.len() > 1_048_576 {
                return Err(AuthError);
            }
            bytes.extend_from_slice(&chunk);
        }
        serde_json::from_slice(&bytes).map_err(|_| AuthError)
    }

    async fn verify_token(&self, token: &str) -> Result<String, AuthError> {
        if token.len() > 16_384 {
            return Err(AuthError);
        }
        let header = decode_header(token).map_err(|_| AuthError)?;
        if !matches!(header.alg, Algorithm::RS256 | Algorithm::ES256) {
            return Err(AuthError);
        }
        let kid = header
            .kid
            .as_deref()
            .filter(|s| !s.is_empty())
            .ok_or(AuthError)?;
        let keys = self.keys_for(kid).await?;
        if keys
            .keys
            .iter()
            .filter(|k| k.common.key_id.as_deref() == Some(kid))
            .count()
            != 1
        {
            return Err(AuthError);
        }
        let jwk = keys.find(kid).ok_or(AuthError)?;
        // Reject a JWK restricted to a different algorithm or purpose.
        let raw = serde_json::to_value(jwk).map_err(|_| AuthError)?;
        let algorithm = match header.alg {
            Algorithm::RS256 => "RS256",
            _ => "ES256",
        };
        if raw.get("alg").is_some_and(|v| v != algorithm)
            || raw.get("use").is_some_and(|v| v != "sig")
            || raw.get("key_ops").is_some_and(|v| {
                !v.as_array()
                    .is_some_and(|ops| ops.iter().any(|v| v == "verify"))
            })
        {
            return Err(AuthError);
        }
        let key = DecodingKey::from_jwk(jwk).map_err(|_| AuthError)?;
        let mut validation = Validation::new(header.alg);
        validation.set_issuer(&[&self.issuer]);
        validation.set_audience(&[&self.audience]);
        validation.set_required_spec_claims(&["exp", "iss", "aud", "sub"]);
        validation.validate_nbf = true;
        validation.leeway = 30;
        let verified =
            decode::<serde_json::Value>(token, &key, &validation).map_err(|_| AuthError)?;
        let subject = verified
            .claims
            .get("sub")
            .and_then(|v| v.as_str())
            .ok_or(AuthError)?;
        if !self
            .allowed_subjects
            .iter()
            .any(|allowed| allowed == subject)
        {
            return Err(AuthError);
        }
        Ok(subject.to_owned())
    }
}

impl TokenVerifier for JwtVerifier {
    fn subject<'a>(&'a self, token: &'a str) -> SubjectVerification<'a> {
        Box::pin(self.verify_token(token))
    }
    fn verify<'a>(&'a self, token: &'a str) -> Verification<'a> {
        Box::pin(async move { self.verify_token(token).await.map(|_| ()) })
    }
}
