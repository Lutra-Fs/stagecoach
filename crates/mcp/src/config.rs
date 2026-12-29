use serde::Deserialize;
use std::net::SocketAddr;
use url::Url;

/// Deserialize this value from the application's `[mcp]` section.
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    pub listen: SocketAddr,
    #[serde(default)]
    pub public_base_url: String,
    pub issuer: String,
    #[serde(default)]
    pub jwks_url: String,
    pub resource: String,
    /// Exact authorities, including ports when present. No wildcards.
    #[serde(default)]
    pub allowed_hosts: Vec<String>,
    /// Exact, case-sensitive JWT subjects authorized to access this owner's data.
    pub allowed_subjects: Vec<String>,
    /// How long a prepared send or event change waits for the person's confirmation before
    /// it expires unconfirmed. One hour by default; one minute to one day.
    #[serde(default = "default_confirmation_ttl")]
    pub confirmation_ttl_seconds: u64,
}

pub const DEFAULT_CONFIRMATION_TTL: u64 = 3600;
const MIN_CONFIRMATION_TTL: u64 = 60;
const MAX_CONFIRMATION_TTL: u64 = 86_400;
fn default_confirmation_ttl() -> u64 {
    DEFAULT_CONFIRMATION_TTL
}

impl Config {
    pub fn resolved(&self) -> Result<Self, String> {
        let mut config = self.clone();
        let resource =
            Url::parse(&config.resource).map_err(|_| "configure an absolute resource URL")?;
        if config.public_base_url.is_empty() {
            config.public_base_url = resource.origin().ascii_serialization();
        }
        if config.allowed_hosts.is_empty() {
            config.allowed_hosts =
                vec![resource[url::Position::BeforeHost..url::Position::AfterPort].to_owned()];
        }
        Ok(config)
    }

    pub fn validate(&self) -> Result<(), String> {
        let resolved = self.resolved()?;
        resolved.validate_resolved()
    }

    fn validate_resolved(&self) -> Result<(), String> {
        if self.issuer.is_empty() {
            return Err("configure an absolute issuer URL".into());
        }
        if self.allowed_subjects.is_empty()
            || self
                .allowed_subjects
                .iter()
                .any(|s| s.trim().is_empty() || s.chars().any(char::is_control))
        {
            return Err(
                "configure a nonempty mcp.allowed_subjects list of exact token sub values".into(),
            );
        }
        // A wildcard listener is the operator's choice behind a TLS proxy and a host
        // firewall; the Host and token gates hold either way.
        if !(MIN_CONFIRMATION_TTL..=MAX_CONFIRMATION_TTL).contains(&self.confirmation_ttl_seconds) {
            return Err(format!(
                "mcp.confirmation_ttl_seconds must be {MIN_CONFIRMATION_TTL} to {MAX_CONFIRMATION_TTL}"
            ));
        }
        for (key, value) in [
            ("mcp.public_base_url", &self.public_base_url),
            ("mcp.issuer", &self.issuer),
            ("mcp.jwks_url", &self.jwks_url),
            ("mcp.resource", &self.resource),
        ] {
            if value.is_empty() {
                continue;
            }
            if value
                .chars()
                .any(|c| c.is_control() || c == '\"' || c == '\\')
            {
                return Err(format!(
                    "{key} must not contain control characters, quotes or backslashes"
                ));
            }
            let url =
                Url::parse(value).map_err(|_| format!("configure {key} as an absolute URL"))?;
            if !trusted_endpoint(&url) || url.query().is_some() {
                return Err(format!(
                    "{key} requires HTTPS (HTTP is allowed for loopback), without credentials, query or fragment"
                ));
            }
        }
        // A path prefix is allowed on the public base URL: a reverse proxy may expose the
        // server under one. Its origin is what the browser and the metadata advertises.
        if self.allowed_hosts.is_empty()
            || self.allowed_hosts.iter().any(|host| {
                host.contains('*')
                    || host.parse::<axum::http::uri::Authority>().is_err()
                    || host.contains('@')
            })
        {
            return Err(
                "configure nonempty exact mcp.allowed_hosts authorities, without wildcards".into(),
            );
        }
        Ok(())
    }

    pub fn metadata_url(&self) -> String {
        format!(
            "{}/.well-known/oauth-protected-resource/mcp",
            self.public_base_url.trim_end_matches('/')
        )
    }
}

/// Transport restrictions shared by configured MCP endpoints and discovered JWKS URLs.
pub(crate) fn trusted_endpoint(url: &Url) -> bool {
    let loopback = url.host_str().is_some_and(|host| {
        host == "localhost"
            || host
                .trim_matches(['[', ']'])
                .parse::<std::net::IpAddr>()
                .is_ok_and(|ip| ip.is_loopback())
    });
    (url.scheme() == "https" || url.scheme() == "http" && loopback)
        && url.username().is_empty()
        && url.password().is_none()
        && url.fragment().is_none()
}
