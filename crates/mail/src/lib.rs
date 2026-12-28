//! Synchronous native mail. Each operation owns its session and writes never reconnect.
mod identity;
mod imap;
mod parse;
mod write;
pub use imap::encode_mailbox;
use imap::{uid, Session};
pub use parse::{mail_key, parse_message};
use rustls::pki_types::ServerName;
use serde::Deserialize;
use stagecoach_types::{
    BackendError, Envelope, Location, MailBackend, MailComposition, MailKey, Message, SavedDraft,
    INBOX,
};
use std::{path::PathBuf, time::Duration};

type Result<T> = std::result::Result<T, BackendError>;
fn service() -> BackendError {
    BackendError::Service("IMAP request failed or incomplete".into())
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    pub imap_host: String,
    #[serde(default = "imap_port")]
    pub imap_port: u16,
    pub smtp_host: Option<String>,
    #[serde(default = "smtp_port")]
    pub smtp_port: u16,
    pub secret_file: PathBuf,
    #[serde(default = "sent")]
    pub sent: String,
    #[serde(default = "drafts")]
    pub drafts: String,
    #[serde(default = "trash")]
    pub trash: String,
    #[serde(default = "timeout")]
    pub timeout_seconds: u64,
}
fn imap_port() -> u16 {
    993
}
fn smtp_port() -> u16 {
    465
}
fn sent() -> String {
    "Sent".into()
}
fn drafts() -> String {
    "Drafts".into()
}
fn trash() -> String {
    "Trash".into()
}
fn timeout() -> u64 {
    60
}
impl Default for Config {
    fn default() -> Self {
        Self {
            imap_host: String::new(),
            imap_port: imap_port(),
            smtp_host: None,
            smtp_port: smtp_port(),
            secret_file: PathBuf::new(),
            sent: sent(),
            drafts: drafts(),
            trash: trash(),
            timeout_seconds: timeout(),
        }
    }
}
impl Config {
    pub fn validate(&self) -> std::result::Result<(), String> {
        if ServerName::try_from(self.imap_host.as_str()).is_err()
            || self
                .smtp_host
                .as_deref()
                .is_some_and(|h| ServerName::try_from(h).is_err())
            || self.imap_port == 0
            || self.smtp_port == 0
            || self.timeout_seconds == 0
            || self.secret_file.as_os_str().is_empty()
            || [&self.sent, &self.drafts, &self.trash].iter().any(|f| {
                f.trim().is_empty() || f.eq_ignore_ascii_case(INBOX) || f.contains(char::is_control)
            })
            || self.drafts == self.trash
            || self.sent == self.drafts
            || self.sent == self.trash
        {
            return Err(
                "invalid [mail] hosts, ports, folders, secret_file or timeout_seconds".into(),
            );
        }
        Ok(())
    }
    fn timeout(&self) -> Duration {
        Duration::from_secs(self.timeout_seconds)
    }
    fn credentials(&self) -> Result<(String, String)> {
        self.validate().map_err(BackendError::Service)?;
        stagecoach_types::secret::read_secret(&self.secret_file)
            .map_err(|_| BackendError::Service("invalid mail secret file".into()))
    }
}

pub struct MailClient {
    config: Config,
}
impl MailClient {
    pub fn new(config: Config) -> Self {
        Self { config }
    }
    fn session(&self) -> Result<Session> {
        Session::connect(&self.config)
    }
    fn page(
        &self,
        folder: &str,
        criteria: &str,
        limit: usize,
        tolerant: bool,
    ) -> Result<(Vec<Envelope>, usize)> {
        if limit == 0 {
            return Ok((vec![], 0));
        }
        let mut s = self.session()?;
        let count = s.open(folder, false)?;
        s.page(folder, criteria, limit, tolerant, count)
    }
}
impl MailBackend for MailClient {
    fn folders(&self) -> Result<Vec<String>> {
        self.session()?.folders()
    }
    fn list(&self, folder: &str, limit: usize) -> Result<Vec<Envelope>> {
        Ok(self.page(folder, "ALL", limit, false)?.0)
    }
    fn recent_sent(&self, limit: usize) -> Result<(Vec<Envelope>, usize)> {
        self.page(&self.config.sent, "ALL", limit, true)
    }
    fn search(&self, folder: &str, query: &str, limit: usize) -> Result<Vec<Envelope>> {
        Ok(self.page(folder, &imap::criteria(query)?, limit, false)?.0)
    }
    fn find(&self, folder: &str, key: &MailKey) -> Result<Option<Location>> {
        Ok(self.find_envelope(folder, key)?.map(|e| e.at))
    }
    fn read(&self, at: &Location) -> Result<Message> {
        let id = uid(&at.id)?;
        let mut s = self.session()?;
        s.open(&at.folder, false)?;
        s.read(&at.folder, id)
    }
    fn read_batch(&self, locations: &[Location]) -> Vec<Result<Message>> {
        let mut active = None;
        locations
            .iter()
            .map(|at| {
                let id = uid(&at.id)?;
                let mut session = match active.take() {
                    Some((folder, s)) if folder == &at.folder => s,
                    _ => {
                        let mut s = self.session()?;
                        s.open(&at.folder, false)?;
                        s
                    }
                };
                let result = session.read(&at.folder, id);
                if result.is_ok() || matches!(result, Err(BackendError::NotFound(_))) {
                    active = Some((&at.folder, session))
                }
                result
            })
            .collect()
    }
    fn move_mail(&self, at: &Location, to: &str) -> Result<()> {
        self.move_mails(&at.folder, std::slice::from_ref(&at.id), to)
    }
    fn move_mails(&self, from: &str, ids: &[String], to: &str) -> Result<()> {
        if ids.is_empty() {
            return Ok(());
        }
        let ids = ids.iter().map(|s| uid(s)).collect::<Result<Vec<_>>>()?;
        let mut s = self.session()?;
        s.open(from, true)?;
        s.move_ids(&ids, to)
    }
    fn save_draft(&self, mail: &MailComposition) -> Result<SavedDraft> {
        self.save(mail)
    }
    fn delete_draft(&self, draft: &SavedDraft) -> Result<()> {
        self.remove(draft)
    }
    fn send(&self, mail: &MailComposition) -> Result<()> {
        self.submit(mail)
    }
}
