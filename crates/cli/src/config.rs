use serde::Deserialize;
use stagecoach_types::AutoMove;
use std::{
    path::{Path, PathBuf},
    time::Duration,
};

#[derive(Debug, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Config {
    pub database: PathBuf,
    pub watch: Watch,
    pub imap: Option<Imap>,
    pub caldav: Option<CalDav>,
    pub allow_writes: bool,
    pub classifier: Option<ClassifierConfig>,
    pub decider: Option<stagecoach_judge::DeciderConfig>,
    pub scorer: Option<ScorerConfig>,
    pub notify: stagecoach_notify::Config,
    pub folders: Vec<String>,
    pub auto_move: AutoMove,
    pub batch_cap: usize,
    pub himalaya: HimalayaConfig,
    pub mcp: Option<stagecoach_mcp::config::Config>,
    pub calendar: Option<CalendarConfig>,
    pub matters: MattersConfig,
    pub mem: stagecoach_matters::mem::Config,
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MattersConfig {
    #[serde(flatten)]
    pub groups: stagecoach_matters::live::ListGroups,
    #[serde(default)]
    pub enabled: bool,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ClassifierConfig {
    pub base_url: String,
    pub model: String,
    pub key_file: PathBuf,
    #[serde(default = "policy_file")]
    pub policy_file: PathBuf,
    pub reasoning_effort: Option<String>,
    #[serde(default = "classifier_timeout")]
    pub timeout_seconds: u64,
    #[serde(default = "body_chars")]
    pub body_chars: usize,
    /// Mailbox owner addresses, compared case-insensitively when deciding whose step a
    /// message names. Empty by default. Part of the policy hash; never printed in errors or logs.
    #[serde(default)]
    pub owner_addresses: Vec<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ScorerConfig {
    pub base_url: String,
    pub key_file: PathBuf,
    #[serde(default = "scorer_model")]
    pub model: String,
    #[serde(default = "scorer_timeout")]
    pub timeout_seconds: u64,
    #[serde(default = "body_chars")]
    pub body_chars: usize,
}

fn policy_file() -> PathBuf {
    "skill/policy.md".into()
}
fn classifier_timeout() -> u64 {
    60
}
fn scorer_timeout() -> u64 {
    10
}
fn scorer_model() -> String {
    "jev-latest".into()
}
fn body_chars() -> usize {
    8000
}

#[derive(Debug, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct HimalayaConfig {
    pub binary: PathBuf,
    pub account: Option<String>,
    pub timeout_seconds: u64,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CalendarConfig {
    #[serde(default = "calendar_binary")]
    pub binary: PathBuf,
    pub account: Option<String>,
    /// Required because Calendula does not return calendar timezone metadata.
    pub timezone: String,
    #[serde(default = "classifier_timeout")]
    pub timeout_seconds: u64,
    /// Private destination for mail-derived events.
    pub event_calendar: Option<String>,
    /// Calendar name where mail becomes a to-do (act action `todo`). None disables it.
    #[serde(default)]
    pub todo_list: Option<String>,
    /// Calendar name for waiting-mail to-dos; defaults to `todo_list`.
    #[serde(default)]
    pub waiting_list: Option<String>,
    /// Template with {key} and {folder} for a link back to the message, written into the
    /// to-do's description. Omit to leave the link out.
    #[serde(default)]
    pub mail_link: Option<String>,
}
fn calendar_binary() -> PathBuf {
    "/opt/stagecoach/tools/bin/calendula".into()
}
impl CalendarConfig {
    pub fn backend(&self) -> stagecoach_calendula::Config {
        stagecoach_calendula::Config {
            binary: self.binary.clone(),
            account: self.account.clone(),
            timezone: self.timezone.clone(),
            timeout: Duration::from_secs(self.timeout_seconds),
        }
    }
    pub fn lists(&self) -> stagecoach_mcp::calendar::Lists {
        stagecoach_mcp::calendar::Lists {
            groups: Default::default(),
            event_calendar: self.event_calendar.clone(),
            todo: self.todo_list.clone(),
            waiting: self.waiting_list.clone().or_else(|| self.todo_list.clone()),
            mail_link: self.mail_link.clone(),
        }
    }
}

impl Default for HimalayaConfig {
    fn default() -> Self {
        let backend = stagecoach_himalaya::Config::default();
        Self {
            binary: backend.binary,
            account: backend.account,
            timeout_seconds: backend.timeout.as_secs(),
        }
    }
}
impl Default for Config {
    fn default() -> Self {
        Self {
            database: "stagecoach.sqlite3".into(),
            allow_writes: false,
            watch: Default::default(),
            imap: None,
            caldav: None,
            classifier: None,
            decider: None,
            scorer: None,
            notify: stagecoach_notify::Config::default(),
            folders: vec![],
            auto_move: AutoMove::default(),
            batch_cap: stagecoach_sync::run::DEFAULT_BATCH_CAP,
            himalaya: HimalayaConfig::default(),
            mcp: None,
            calendar: None,
            matters: Default::default(),
            mem: Default::default(),
        }
    }
}

/// Where and what is wrong, without quoting the file: values are private (owner addresses), and the parser's own
/// report repeats both the source line and the offending value. Only faults about a key name keep their text.
fn parse_fault(text: &str, error: &toml::de::Error) -> String {
    let what = match error.message() {
        m if m.starts_with("unknown field") || m.starts_with("missing field") => m,
        _ => "invalid syntax or value type",
    };
    match error.span() {
        Some(span) => format!(
            "line {}: {what}",
            text[..span.start.min(text.len())].matches('\n').count() + 1
        ),
        None => what.into(),
    }
}

impl Config {
    pub fn load(path: Option<&Path>) -> Result<Self, String> {
        let file = path.unwrap_or_else(|| Path::new("stagecoach.toml"));
        let mut config = match std::fs::read_to_string(file) {
            Ok(text) => toml::from_str::<Self>(&text).map_err(|e| {
                format!(
                    "parse {}: {}; check the example configuration",
                    file.display(),
                    parse_fault(&text, &e)
                )
            })?,
            Err(e) if path.is_none() && e.kind() == std::io::ErrorKind::NotFound => Self::default(),
            Err(e) => {
                return Err(format!(
                    "read {}: {e}; provide a readable --config file",
                    file.display()
                ))
            }
        };
        config.validate()?;
        let base = file.parent().unwrap_or_else(|| Path::new("."));
        for file in [
            config.imap.as_mut().map(|i| &mut i.secret_file),
            config.caldav.as_mut().map(|d| &mut d.secret_file),
        ]
        .into_iter()
        .flatten()
        {
            resolve_path(base, file);
        }
        if config.database.is_relative() {
            config.database = base.join(&config.database);
        }
        if config.himalaya.binary.is_relative() && config.himalaya.binary.components().count() > 1 {
            config.himalaya.binary = base.join(&config.himalaya.binary);
        }
        if let Some(path) = config
            .mem
            .nmem
            .as_mut()
            .filter(|p| p.components().count() > 1)
        {
            resolve_path(base, path);
        }
        if let Some(calendar) = &mut config.calendar {
            if calendar.binary.is_relative() && calendar.binary.components().count() > 1 {
                calendar.binary = base.join(&calendar.binary);
            }
        }
        if config.notify.state_file.is_relative() {
            config.notify.state_file = base.join(&config.notify.state_file);
        }
        if let Some(classifier) = &mut config.classifier {
            resolve_path(base, &mut classifier.key_file);
            resolve_path(base, &mut classifier.policy_file);
        }
        if let Some(d) = &mut config.decider {
            resolve_path(base, &mut d.key_file);
        }
        if let Some(scorer) = &mut config.scorer {
            resolve_path(base, &mut scorer.key_file);
        }
        if let stagecoach_notify::Backend::Command { program } = &mut config.notify.backend {
            if program.is_relative() && program.components().count() > 1 {
                *program = base.join(&*program);
            }
        }
        Ok(config)
    }

    /// Assemble the same capabilities for hosted MCP and local commands.
    pub fn build_core(
        &self,
        store: stagecoach_store::SqliteStore,
    ) -> Result<stagecoach_mcp::core::Core, String> {
        self.build_watched_core(store, None)
    }
    pub(crate) fn build_watched_core(
        &self,
        store: stagecoach_store::SqliteStore,
        dav: Option<crate::watch::CalDavFeeder>,
    ) -> Result<stagecoach_mcp::core::Core, String> {
        self.validate()?;
        let mut core = stagecoach_mcp::core::Core::new(
            stagecoach_himalaya::Himalaya::new(self.backend()),
            store,
            self.folders.clone(),
        )
        .with_policy(
            self.auto_move.clone(),
            self.scorer.is_some() || self.decider.is_some(),
        );
        if self.matters.enabled {
            core = core
                .with_list_groups(self.matters.groups.clone())
                .with_matters(
                    self.mem.clone(),
                    self.classifier
                        .as_ref()
                        .map(|c| c.owner_addresses.clone())
                        .unwrap_or_default(),
                );
        }
        if let Some(calendar) = &self.calendar {
            let lists = calendar.lists();
            let backend = stagecoach_calendula::Calendula::new(calendar.backend())
                .map_err(|e| e.to_string())?;
            let backend = if let Some(d) = dav {
                backend.with_todo_put(d)
            } else {
                backend
            };
            core = core
                .with_calendar(Box::new(backend), calendar.timezone.clone())
                .with_event_calendar(lists.event_calendar)
                .with_todo_lists(lists.todo, lists.waiting, lists.mail_link);
        }
        Ok(core)
    }

    fn validate(&self) -> Result<(), String> {
        if self.mem.nmem.is_some() && self.mem.space.trim().is_empty() {
            return Err("configure an explicit [mem] space".into());
        }
        if self.matters.enabled {
            let c = self
                .calendar
                .as_ref()
                .ok_or("configure [calendar] for matters")?;
            if c.todo_list.as_ref().is_none_or(|s| s.trim().is_empty())
                || c.waiting_list.as_ref().is_none_or(|s| s.trim().is_empty())
                || c.todo_list == c.waiting_list
            {
                return Err(
                    "matters require distinct [calendar] todo_list and waiting_list".into(),
                );
            }
        }
        if let Some(calendar) = &self.calendar {
            calendar.backend().validate().map_err(|e| e.to_string())?;
        }
        if let Some(mcp) = &self.mcp {
            mcp.validate()?;
        }
        if self.database.as_os_str().is_empty() || self.database == Path::new(":memory:") {
            return Err("configure a persistent database path".into());
        }
        if self.himalaya.binary.as_os_str().is_empty() || self.himalaya.timeout_seconds == 0 {
            return Err("configure a himalaya binary and a positive timeout_seconds".into());
        }
        if self.batch_cap == 0 {
            return Err("configure a positive batch_cap".into());
        }
        if let Some(classifier) = &self.classifier {
            validate_service(
                "classifier",
                &classifier.base_url,
                &classifier.model,
                &classifier.key_file,
                classifier.timeout_seconds,
                classifier.body_chars,
            )?;
            if classifier.policy_file.as_os_str().is_empty() {
                return Err("configure a classifier policy_file".into());
            }
            if classifier
                .owner_addresses
                .iter()
                .any(|a| a.trim().is_empty() || !a.contains('@'))
            {
                return Err("classifier owner_addresses must be nonempty email addresses".into());
            }
        }
        if let Some(d) = &self.decider {
            if self.classifier.is_none() {
                return Err("decider requires [classifier]".into());
            }
            validate_service(
                "decider",
                &d.base_url,
                &d.model,
                &d.key_file,
                d.timeout_seconds,
                d.body_chars,
            )?;
            if d.folder_descriptions
                .iter()
                .any(|(folder, desc)| !self.folders.contains(folder) || desc.trim().is_empty())
            {
                return Err(
                    "decider folder_descriptions keys must appear in folders with nonempty text"
                        .into(),
                );
            }
        }
        if let Some(scorer) = &self.scorer {
            validate_service(
                "scorer",
                &scorer.base_url,
                &scorer.model,
                &scorer.key_file,
                scorer.timeout_seconds,
                scorer.body_chars,
            )?;
        }
        if self.notify.state_file.as_os_str().is_empty() {
            return Err("configure a notify state_file".into());
        }
        if self
            .auto_move
            .classes
            .iter()
            .any(|class| !stagecoach_judge::CLASSES.contains(&class.as_str()))
        {
            return Err("auto_move classes must use the classifier's supported class names".into());
        }
        if self.folders.iter().any(|folder| {
            [
                stagecoach_types::INBOX,
                stagecoach_types::ARCHIVE,
                stagecoach_types::TRASH,
            ]
            .iter()
            .any(|reserved| reserved.eq_ignore_ascii_case(folder))
        }) {
            return Err("folders must name business folders, not Inbox, Archive or Trash".into());
        }
        if self
            .folders
            .iter()
            .chain(&self.auto_move.folders)
            .chain(&self.auto_move.classes)
            .any(|s| s.trim().is_empty())
        {
            return Err("folders and auto_move classes must be nonempty names".into());
        }
        if self
            .auto_move
            .folders
            .iter()
            .any(|f| !self.folders.contains(f))
        {
            return Err("every auto_move folder must also appear in folders".into());
        }
        if !stagecoach_sync::rules::valid_score_thresholds(&self.auto_move) {
            return Err("configure 0 <= score_low <= score_high <= 1".into());
        }
        Ok(())
    }

    pub fn backend(&self) -> stagecoach_himalaya::Config {
        stagecoach_himalaya::Config {
            binary: self.himalaya.binary.clone(),
            account: self.himalaya.account.clone(),
            timeout: Duration::from_secs(self.himalaya.timeout_seconds),
        }
    }
    pub fn sync(&self) -> stagecoach_sync::run::Config {
        stagecoach_sync::run::Config {
            matters_enabled: self.matters.enabled,
            preview_owner_addresses: Some(
                self.classifier
                    .as_ref()
                    .map(|c| c.owner_addresses.clone())
                    .unwrap_or_default(),
            ),
            events_enabled: self
                .calendar
                .as_ref()
                .is_some_and(|c| c.event_calendar.is_some()),
            scorer_enabled: self.scorer.is_some() || self.decider.is_some(),
            batch_cap: self.batch_cap,
            auto_move: self.auto_move.clone(),
            ..stagecoach_sync::run::Config::default()
        }
    }

    /// Check before opening a writable store or contacting any service.
    pub fn authorize_sync(&self, dry_run: bool) -> Result<(), String> {
        if !dry_run && (self.classifier.is_none() || !self.allow_writes) {
            return Err("sync requires --dry-run unless [classifier] is configured AND allow_writes = true is set at the top level".into());
        }
        Ok(())
    }

    pub fn judge(&self) -> Result<Option<Box<dyn stagecoach_types::Judge>>, String> {
        let Some(c) = &self.classifier else {
            return Ok(None);
        };
        stagecoach_judge::LlmJudge::new(stagecoach_judge::JudgeConfig {
            base_url: c.base_url.clone(),
            model: c.model.clone(),
            key_file: c.key_file.clone(),
            policy_file: c.policy_file.clone(),
            folders: self.folders.clone(),
            reasoning_effort: c.reasoning_effort.clone(),
            timeout_secs: c.timeout_seconds,
            body_chars: c.body_chars,
            owner_addresses: c.owner_addresses.clone(),
        })
        .and_then(|judge| {
            judge.validate_credentials()?;
            if let Some(d) = &self.decider {
                let decider = stagecoach_judge::SystemOneDecider::new(
                    d.clone(),
                    self.folders.clone(),
                    c.owner_addresses.clone(),
                )?;
                return Ok(Some(
                    Box::new(stagecoach_judge::CascadeJudge::new(decider, judge))
                        as Box<dyn stagecoach_types::Judge>,
                ));
            }
            Ok(Some(Box::new(judge) as Box<dyn stagecoach_types::Judge>))
        })
        .map_err(|error| error.to_string())
    }

    pub fn scorer(&self) -> Box<dyn stagecoach_types::Scorer> {
        match &self.scorer {
            None => Box::new(crate::DisabledScorer),
            Some(c) => Box::new(stagecoach_judge::JevScorer::new(
                stagecoach_judge::JevConfig {
                    base_url: c.base_url.clone(),
                    model: c.model.clone(),
                    key_file: c.key_file.clone(),
                    timeout: Duration::from_secs(c.timeout_seconds),
                    body_chars: c.body_chars,
                },
            )),
        }
    }
}

fn resolve_path(base: &Path, path: &mut PathBuf) {
    if path.is_relative() {
        *path = base.join(&*path);
    }
}

fn validate_service(
    name: &str,
    url: &str,
    model: &str,
    key: &Path,
    timeout: u64,
    chars: usize,
) -> Result<(), String> {
    let parsed = url::Url::parse(url).ok();
    if !parsed.is_some_and(|u| matches!(u.scheme(), "http" | "https") && u.host().is_some())
        || model.trim().is_empty()
        || key.as_os_str().is_empty()
        || timeout == 0
        || chars == 0
    {
        return Err(format!("configure {name} with an HTTP(S) base_url, model, key_file, positive timeout_seconds and body_chars"));
    }
    Ok(())
}

#[derive(Debug, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Watch {
    pub enabled: bool,
    pub archive_mail_on_todo_done: bool,
    pub reconcile_seconds: u64,
}
impl Default for Watch {
    fn default() -> Self {
        Self {
            enabled: false,
            archive_mail_on_todo_done: false,
            reconcile_seconds: 3600,
        }
    }
}
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Imap {
    pub host: String,
    pub secret_file: PathBuf,
    #[serde(default = "imap_port")]
    pub port: u16,
    #[serde(default = "sent_folder")]
    pub sent: String,
}
fn imap_port() -> u16 {
    993
}
fn sent_folder() -> String {
    "Sent".into()
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CalDav {
    pub secret_file: PathBuf,
    pub collections: std::collections::BTreeMap<String, String>,
}
