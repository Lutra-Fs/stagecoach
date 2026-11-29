use stagecoach_types::JudgeError;
use std::os::unix::{
    ffi::OsStrExt,
    fs::{MetadataExt, OpenOptionsExt},
};
use std::{
    fs::OpenOptions,
    io::Read,
    path::Path,
    time::{Duration, SystemTime},
};

pub(crate) fn key(path: &Path) -> Result<String, JudgeError> {
    let fail = || {
        JudgeError::Configuration(
            "cannot read API key: use an owned regular file with mode 0600".into(),
        )
    };
    if path.as_os_str().as_bytes().is_empty() {
        return Err(fail());
    }
    let mut file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
        .map_err(|_| fail())?;
    let meta = file.metadata().map_err(|_| fail())?;
    // geteuid has no preconditions; check the opened descriptor to avoid a path replacement race.
    if !meta.is_file() || !private_owner(meta.uid(), meta.mode(), unsafe { libc::geteuid() }) {
        return Err(fail());
    }
    let mut value = String::new();
    file.by_ref()
        .take(16_385)
        .read_to_string(&mut value)
        .map_err(|_| fail())?;
    let value = value.trim();
    if value.is_empty() || value.len() > 16_384 || !value.bytes().all(|b| b.is_ascii_graphic()) {
        return Err(fail());
    }
    Ok(value.into())
}

fn private_owner(owner: u32, mode: u32, current_user: u32) -> bool {
    owner == current_user && mode & 0o077 == 0
}

#[derive(Default)]
pub(crate) struct RetryBudget {
    rotated: bool,
    retries: u32,
    slept: Duration,
}
impl RetryBudget {
    fn delay(&mut self, header: Option<&str>) -> Duration {
        let delay = retry_delay(header, self.retries)
            .min(Duration::from_secs(20).saturating_sub(self.slept));
        self.slept += delay;
        self.retries += 1;
        delay
    }
}

pub(crate) struct Client {
    agent: ureq::Agent,
}
pub(crate) struct Reply {
    pub status: u16,
    pub body: String,
}
impl Client {
    pub fn new(timeout: Duration) -> Self {
        Self {
            agent: ureq::AgentBuilder::new()
                .timeout(timeout)
                .redirects(0)
                .build(),
        }
    }
    pub fn post(
        &self,
        url: &str,
        key_path: &Path,
        payload: &serde_json::Value,
        budget: &mut RetryBudget,
    ) -> Result<Reply, JudgeError> {
        let mut token = key(key_path)?;
        loop {
            let response = match self
                .agent
                .post(url)
                .set("Authorization", &format!("Bearer {token}"))
                .send_json(payload.clone())
            {
                Ok(r) | Err(ureq::Error::Status(_, r)) => r,
                Err(_) => {
                    return Err(JudgeError::Service(
                        "HTTP request failed or timed out; check endpoint connectivity".into(),
                    ))
                }
            };
            let status = response.status();
            if status == 401 && !budget.rotated {
                budget.rotated = true;
                token = key(key_path)?;
                continue;
            }
            if status == 429 {
                let retry_after = response.header("Retry-After").map(str::to_owned);
                if let Some(error) = rate_limit_configuration(response) {
                    return Err(error);
                }
                if budget.retries < 2 {
                    std::thread::sleep(budget.delay(retry_after.as_deref()));
                    continue;
                }
                return Err(status_error(
                    status,
                    "check credentials, quota or service health",
                ));
            }
            if status == 401 || status == 403 || status >= 500 {
                return Err(status_error(
                    status,
                    "check credentials, quota or service health",
                ));
            }
            let mut body = String::new();
            response
                .into_reader()
                .take(2_097_153)
                .read_to_string(&mut body)
                .map_err(|_| {
                    JudgeError::Service(
                        "could not read endpoint response; check service connectivity".into(),
                    )
                })?;
            if body.len() > 2_097_152 {
                return Err(JudgeError::Configuration(
                    "endpoint response exceeds 2 MiB; check endpoint configuration".into(),
                ));
            }
            return Ok(Reply { status, body });
        }
    }
}
fn rate_limit_configuration(response: ureq::Response) -> Option<JudgeError> {
    // Parse only a complete error envelope. Malformed or oversized responses keep the
    // retry policy for ordinary throttling.
    const LIMIT: usize = 65_536;
    let mut bytes = Vec::new();
    response
        .into_reader()
        .take((LIMIT + 1) as u64)
        .read_to_end(&mut bytes)
        .ok()?;
    if bytes.len() > LIMIT {
        return None;
    }
    let envelope: serde_json::Value = serde_json::from_slice(&bytes).ok()?;
    configuration_error(envelope.get("error")?)
}

/// Classify explicit provider codes without guessing from human-readable messages.
pub(crate) fn configuration_error(error: &serde_json::Value) -> Option<JudgeError> {
    for field in ["code", "type"] {
        let message = match error[field].as_str() {
            Some("insufficient_quota") => {
                "endpoint quota exhausted; check billing or quota before retrying"
            }
            Some("invalid_api_key") => {
                "endpoint rejected the API key; check the configured key file"
            }
            Some("model_not_found") => {
                "endpoint could not find the requested model; check model configuration"
            }
            _ => continue,
        };
        return Some(JudgeError::Configuration(message.into()));
    }
    None
}

pub(crate) fn status_error(status: u16, advice: &str) -> JudgeError {
    let message = format!("endpoint returned HTTP {status}; {advice}");
    if status < 500 && !matches!(status, 408 | 429) {
        JudgeError::Configuration(message)
    } else {
        JudgeError::Service(message)
    }
}
fn retry_delay(header: Option<&str>, retry: u32) -> Duration {
    header
        .and_then(|h| {
            h.parse::<u64>().ok().map(Duration::from_secs).or_else(|| {
                httpdate::parse_http_date(h)
                    .ok()
                    .map(|t| t.duration_since(SystemTime::now()).unwrap_or_default())
            })
        })
        .unwrap_or_else(|| Duration::from_secs(1 << retry))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn total_backoff_never_exceeds_twenty_seconds() {
        let mut budget = RetryBudget::default();
        assert_eq!(budget.delay(Some("15")), Duration::from_secs(15));
        assert_eq!(budget.delay(Some("200")), Duration::from_secs(5));
        assert_eq!(budget.slept, Duration::from_secs(20));
        assert_eq!(budget.retries, 2);
    }
    #[test]
    fn rejects_foreign_owner_even_when_mode_is_private() {
        assert!(!private_owner(2000, 0o600, 1000));
        assert!(private_owner(1000, 0o600, 1000));
        assert!(!private_owner(1000, 0o604, 1000));
    }
    #[test]
    fn retry_after_seconds_date_and_default() {
        assert_eq!(retry_delay(Some("7"), 0), Duration::from_secs(7));
        assert_eq!(retry_delay(Some("bad"), 1), Duration::from_secs(2));
        assert_eq!(
            retry_delay(Some("Sun, 06 Nov 1994 08:49:37 GMT"), 0),
            Duration::ZERO
        );
    }
}
