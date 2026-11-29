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
        if self.listen.ip().is_unspecified() {
            return Err(
                "mcp.listen must name a specific interface; wildcard addresses are refused".into(),
            );
        }
        for value in [
            &self.public_base_url,
            &self.issuer,
            &self.jwks_url,
            &self.resource,
        ]
        .into_iter()
        .filter(|value| !value.is_empty())
        {
            if value
                .chars()
                .any(|c| c.is_control() || c == '\"' || c == '\\')
            {
                return Err(
                    "MCP URLs must not contain control characters, quotes or backslashes".into(),
                );
            }
            let url = Url::parse(value).map_err(|_| "configure absolute MCP URLs")?;
            if !trusted_endpoint(&url) || url.query().is_some() {
                return Err("MCP URLs require HTTPS (HTTP is allowed for loopback), without credentials, query or fragment".into());
            }
        }
        let base = Url::parse(&self.public_base_url).map_err(|_| "invalid public_base_url")?;
        if base.path() != "/" {
            return Err("mcp.public_base_url must be an origin without a path".into());
        }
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
