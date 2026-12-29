use stagecoach_types::JudgeError;
use std::os::unix::{
    ffi::OsStrExt,
    fs::{MetadataExt, OpenOptionsExt},
};
use std::{
    fs::OpenOptions,
    io::Read,
    path::Path,
    sync::Mutex,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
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

const MAX_RETRIES: u32 = 4;
const MAX_BACKOFF: Duration = Duration::from_secs(60);
const MAX_COOLDOWN: Duration = Duration::from_secs(300);

#[derive(Default)]
pub(crate) struct RetryBudget {
    rotated: bool,
    retries: u32,
    slept: Duration,
}
impl RetryBudget {
    /// Reserve a sleep before the next retry. Explicit server hints (`Retry-After`,
    /// `Retry-After-Ms`, `X-RateLimit-Reset`) are respected strictly: if the required wait
    /// exceeds the remaining budget, return `None` rather than retrying early.
    fn take(&mut self, delay: Duration, explicit: bool) -> Option<Duration> {
        if self.retries >= MAX_RETRIES {
            return None;
        }
        let remaining = MAX_BACKOFF.saturating_sub(self.slept);
        let wait = if explicit {
            if delay > remaining {
                return None;
            }
            delay
        } else {
            if !delay.is_zero() && remaining.is_zero() {
                return None;
            }
            delay.min(remaining)
        };
        self.slept += wait;
        self.retries += 1;
        Some(wait)
    }
    /// Reserve a pre-request wait for an active shared rate-limit cooldown. Never trims the
    /// cooldown: if waiting it out exceeds the remaining budget, refuse the attempt so the
    /// server's `Retry-After` window is not violated.
    fn wait_cooldown(&mut self, wait: Duration) -> Option<Duration> {
        let remaining = MAX_BACKOFF.saturating_sub(self.slept);
        if wait > remaining {
            return None;
        }
        self.slept += wait;
        Some(wait)
    }
}

pub(crate) struct Client {
    agent: ureq::Agent,
    cooldown_until: Mutex<Option<Instant>>,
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
            cooldown_until: Mutex::new(None),
        }
    }
    fn active_cooldown(&self, now: Instant) -> Option<Duration> {
        let guard = self
            .cooldown_until
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        guard.and_then(|until| until.checked_duration_since(now).filter(|d| !d.is_zero()))
    }
    fn note_cooldown(&self, now: Instant, delay: Duration) {
        if delay.is_zero() {
            return;
        }
        let until = now + delay.min(MAX_COOLDOWN);
        let mut guard = self
            .cooldown_until
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        *guard = Some(guard.map_or(until, |current| current.max(until)));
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
            if let Some(wait) = self.active_cooldown(Instant::now()) {
                let Some(wait) = budget.wait_cooldown(wait) else {
                    return Err(status_error(
                        429,
                        "rate limit cooldown still active; retry later",
                    ));
                };
                std::thread::sleep(wait);
            }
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
                let retry_after_ms = response.header("Retry-After-Ms").map(str::to_owned);
                let ratelimit_reset = response.header("X-RateLimit-Reset").map(str::to_owned);
                if let Some(error) = rate_limit_configuration(response) {
                    return Err(error);
                }
                let (delay, explicit) = retry_delay(
                    retry_after.as_deref(),
                    retry_after_ms.as_deref(),
                    ratelimit_reset.as_deref(),
                    budget.retries,
                );
                self.note_cooldown(Instant::now(), delay);
                if let Some(wait) = budget.take(delay, explicit) {
                    std::thread::sleep(wait);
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
fn parse_retry_after(header: &str, now: SystemTime) -> Option<Duration> {
    let trimmed = header.trim();
    trimmed
        .parse::<u64>()
        .ok()
        .map(Duration::from_secs)
        .or_else(|| {
            httpdate::parse_http_date(trimmed)
                .ok()
                .map(|t| t.duration_since(now).unwrap_or_default())
        })
}
fn parse_ratelimit_reset(header: &str, now: SystemTime) -> Option<Duration> {
    let raw = header.trim().parse::<u64>().ok()?;
    let target = if raw >= 10_000_000_000 {
        UNIX_EPOCH + Duration::from_millis(raw)
    } else if raw >= 1_000_000_000 {
        UNIX_EPOCH + Duration::from_secs(raw)
    } else {
        return Some(Duration::from_secs(raw));
    };
    Some(target.duration_since(now).unwrap_or_default())
}
fn retry_delay(
    retry_after: Option<&str>,
    retry_after_ms: Option<&str>,
    ratelimit_reset: Option<&str>,
    retry: u32,
) -> (Duration, bool) {
    let now = SystemTime::now();
    if let Some(delay) = retry_after.and_then(|h| parse_retry_after(h, now)) {
        return (delay, true);
    }
    if let Some(delay) = retry_after_ms
        .and_then(|h| h.trim().parse::<u64>().ok())
        .map(Duration::from_millis)
    {
        return (delay, true);
    }
    if let Some(delay) = ratelimit_reset.and_then(|h| parse_ratelimit_reset(h, now)) {
        return (delay, true);
    }
    (Duration::from_secs(1u64 << retry.min(6)), false)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn explicit_retry_after_is_never_truncated_to_retry_early() {
        let mut budget = RetryBudget::default();
        assert_eq!(
            budget.take(Duration::from_secs(45), true),
            Some(Duration::from_secs(45))
        );
        // A second Retry-After of 30s would exceed the 60s budget: refuse instead of retrying
        // after only 15s and violating the server's Retry-After window.
        assert_eq!(budget.take(Duration::from_secs(30), true), None);
        assert_eq!(budget.slept, Duration::from_secs(45));
        assert_eq!(budget.retries, 1);
        // A wait that still fits the remaining 15s is honored in full.
        assert_eq!(
            budget.take(Duration::from_secs(15), true),
            Some(Duration::from_secs(15))
        );
        assert_eq!(budget.slept, Duration::from_secs(60));
        assert_eq!(budget.retries, 2);
    }
    #[test]
    fn rejects_foreign_owner_even_when_mode_is_private() {
        assert!(!private_owner(2000, 0o600, 1000));
        assert!(private_owner(1000, 0o600, 1000));
        assert!(!private_owner(1000, 0o604, 1000));
    }
    #[test]
    fn retry_after_seconds_date_ms_reset_and_default() {
        assert_eq!(
            retry_delay(Some("7"), None, None, 0),
            (Duration::from_secs(7), true)
        );
        assert_eq!(
            retry_delay(Some("bad"), Some("1500"), None, 1),
            (Duration::from_millis(1500), true)
        );
        assert_eq!(
            retry_delay(None, None, Some("12"), 1),
            (Duration::from_secs(12), true)
        );
        assert_eq!(
            retry_delay(Some("bad"), None, None, 2),
            (Duration::from_secs(4), false)
        );
        assert_eq!(
            retry_delay(Some("Sun, 06 Nov 1994 08:49:37 GMT"), None, None, 0),
            (Duration::ZERO, true)
        );
    }
    #[test]
    fn shared_cooldown_extends_monotonically_and_refuses_oversized_waits() {
        let client = Client::new(Duration::from_secs(5));
        let now = Instant::now();
        client.note_cooldown(now, Duration::from_secs(10));
        client.note_cooldown(now, Duration::from_secs(4));
        assert_eq!(client.active_cooldown(now), Some(Duration::from_secs(10)));
        let mut budget = RetryBudget::default();
        assert_eq!(
            budget.wait_cooldown(Duration::from_secs(10)),
            Some(Duration::from_secs(10))
        );
        // Oversized cooldown refuses instead of trimming.
        client.note_cooldown(now, Duration::from_secs(90));
        assert_eq!(budget.wait_cooldown(Duration::from_secs(90)), None);
    }
}
