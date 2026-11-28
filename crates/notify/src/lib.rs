//! Best-effort notifications with persistent, per-title attempt throttling.
use fs2::FileExt;
use serde::Deserialize;
use stagecoach_types::Notify;
use std::{
    collections::BTreeMap,
    fs::{self, OpenOptions},
    io::{self, Read, Write},
    path::PathBuf,
    process::{Command, Stdio},
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

#[derive(Debug, Clone, Deserialize, Default)]
#[serde(tag = "backend", rename_all = "snake_case", deny_unknown_fields)]
pub enum Backend {
    #[default]
    Stderr,
    Command {
        program: PathBuf,
    },
    Webhook {
        url: String,
    },
    DiscordLocal {
        base: String,
        channel_id: String,
    },
}

#[derive(Debug, Clone)]
pub struct Config {
    pub backend: Backend,
    pub state_file: PathBuf,
    pub window_seconds: u64,
    pub timeout_seconds: u64,
}
impl<'de> Deserialize<'de> for Config {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        struct Fields {
            state_file: Option<PathBuf>,
            window_seconds: Option<u64>,
            timeout_seconds: Option<u64>,
            #[serde(flatten)]
            backend: serde_json::Map<String, serde_json::Value>,
        }
        let mut fields = Fields::deserialize(deserializer)?;
        fields
            .backend
            .entry("backend")
            .or_insert_with(|| serde_json::json!("stderr"));
        // Serde's internally tagged unit variant ignores extra fields even with
        // deny_unknown_fields. Reject them here so a typo cannot disable throttling.
        if fields.backend.get("backend").and_then(|v| v.as_str()) == Some("stderr")
            && fields.backend.len() != 1
        {
            return Err(serde::de::Error::custom(
                "unknown field in stderr notification configuration; check the example",
            ));
        }
        let backend = serde_json::from_value(serde_json::Value::Object(fields.backend))
            .map_err(serde::de::Error::custom)?;
        let defaults = Self::default();
        Ok(Self {
            backend,
            state_file: fields.state_file.unwrap_or(defaults.state_file),
            window_seconds: fields.window_seconds.unwrap_or(defaults.window_seconds),
            timeout_seconds: fields.timeout_seconds.unwrap_or(defaults.timeout_seconds),
        })
    }
}
impl Default for Config {
    fn default() -> Self {
        Self {
            backend: Backend::Stderr,
            state_file: "notify-state.json".into(),
            window_seconds: 21600,
            timeout_seconds: 5,
        }
    }
}

pub struct Notifier {
    config: Config,
}
impl Notifier {
    pub fn new(config: Config) -> Self {
        Self { config }
    }

    fn claim(&self, title: &str) -> io::Result<bool> {
        let path = &self.config.state_file;
        let parent = path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or_else(|| std::path::Path::new("."));
        fs::create_dir_all(parent)?;
        let mut lock_name = path.as_os_str().to_owned();
        lock_name.push(".lock");
        let lock = OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(PathBuf::from(lock_name))?;
        // Another process already handling notifications must not delay sync.
        match lock.try_lock_exclusive() {
            Ok(()) => {}
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => return Ok(false),
            Err(e) => return Err(e),
        }
        let mut state: BTreeMap<String, u64> = match fs::File::open(path) {
            Ok(file) => {
                let mut bytes = Vec::new();
                file.take(1024 * 1024 + 1).read_to_end(&mut bytes)?;
                if bytes.len() > 1024 * 1024 {
                    return Err(io::Error::other(
                        "notification state exceeds 1 MiB; inspect the state file",
                    ));
                }
                serde_json::from_slice(&bytes).map_err(io::Error::other)?
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => BTreeMap::new(),
            Err(e) => return Err(e),
        };
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs();
        state.retain(|_, at| now.saturating_sub(*at) < self.config.window_seconds);
        if state.contains_key(title) {
            return Ok(false);
        }
        if state.len() >= 4096 || title.len() > 4096 {
            return Err(io::Error::other(
                "notification state capacity exceeded; inspect alert titles",
            ));
        }
        state.insert(title.to_owned(), now);
        let mut temp = tempfile::NamedTempFile::new_in(parent)?;
        let bytes = serde_json::to_vec(&state)?;
        if bytes.len() > 1024 * 1024 {
            return Err(io::Error::other(
                "notification state capacity exceeded; inspect alert titles",
            ));
        }
        temp.write_all(&bytes)?;
        temp.flush()?;
        temp.as_file().sync_all()?;
        temp.persist(path).map_err(|e| e.error)?;
        Ok(true)
    }

    fn send(&self, title: &str, body: &str) -> Result<(), String> {
        let timeout = Duration::from_secs(self.config.timeout_seconds.clamp(1, 30));
        match &self.config.backend {
            Backend::Stderr => {
                writeln!(io::stderr().lock(), "{title}: {body}").map_err(|e| e.to_string())
            }
            Backend::Command { program } => {
                let mut child = Command::new(program)
                    .args([title, body])
                    .stdin(Stdio::null())
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .spawn()
                    .map_err(|e| format!("start notification command: {e}; check program path"))?;
                let start = Instant::now();
                loop {
                    match child.try_wait() {
                        Ok(Some(status)) => {
                            return if status.success() {
                                Ok(())
                            } else {
                                Err(format!("notification command exited {status}"))
                            }
                        }
                        Ok(None) if start.elapsed() < timeout => {
                            thread::sleep(Duration::from_millis(10))
                        }
                        result => {
                            let _ = child.kill();
                            let _ = child.wait();
                            return Err(match result {
                                Err(e) => format!("wait for notification command: {e}"),
                                _ => "notification command timed out; check the program".into(),
                            });
                        }
                    }
                }
            }
            backend => {
                let (url, payload) = match backend {
                    Backend::Webhook { url } => (
                        url.clone(),
                        serde_json::json!({"title": title, "body": body}),
                    ),
                    Backend::DiscordLocal { base, channel_id } => {
                        if channel_id.is_empty()
                            || !channel_id
                                .bytes()
                                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
                        {
                            return Err(
                                "invalid Discord channel_id; configure a channel identifier".into(),
                            );
                        }
                        (
                            format!(
                                "{}/api/discord/channels/{channel_id}/send",
                                base.trim_end_matches('/')
                            ),
                            serde_json::json!({"message": format!("{title}\n{body}")}),
                        )
                    }
                    _ => unreachable!(),
                };
                let agent = ureq::AgentBuilder::new()
                    .timeout(timeout)
                    .redirects(0)
                    .build();
                // Do not include URLs or response bodies in diagnostics (webhooks may contain credentials).
                let response = agent.post(&url).send_json(payload).map_err(|_| {
                    "notification HTTP request failed; check endpoint and service".to_owned()
                })?;
                if !(200..300).contains(&response.status()) {
                    return Err("notification endpoint returned a non-success status".into());
                }
                Ok(())
            }
        }
    }
}
impl Notify for Notifier {
    fn notify(&self, title: &str, body: &str) {
        let result = match self.claim(title) {
            Ok(true) => self.send(title, body),
            Ok(false) => return,
            Err(e) => Err(format!(
                "read or save notification state: {e}; check state_file"
            )),
        };
        if let Err(error) = result {
            let _ = writeln!(io::stderr().lock(), "stagecoach notification: {error}");
        }
    }
}
