//! Synchronous native mail. Reuse authenticated connections. Never replay a write.
mod identity;
mod imap;
mod parse;
mod write;
pub use imap::encode_mailbox;
use imap::{uid, Session};
pub use parse::{mail_key, parse_message, MAX_MESSAGE};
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
    cached: std::sync::Mutex<Option<Session>>,
    config: Config,
}
impl MailClient {
    pub fn new(config: Config) -> Self {
        Self {
            config,
            cached: Default::default(),
        }
    }
    fn session<T>(
        &self,
        read_only: bool,
        mut run: impl FnMut(&mut Session) -> Result<T>,
    ) -> Result<T> {
        let mut cached = self.cached.lock().map_err(|_| service())?;
        let reused = cached.is_some();
        let mut s = match cached.take() {
            Some(s) => s,
            None => Session::connect(&self.config)?,
        };
        let mut result = run(&mut s);
        if reused && read_only && matches!(result, Err(BackendError::Service(_))) {
            drop(s);
            s = Session::connect(&self.config)?;
            result = run(&mut s);
        }
        if result.is_ok() || matches!(result, Err(BackendError::NotFound(_))) {
            *cached = Some(s);
        }
        result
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
        self.session(true, |s| {
            let count = s.open(folder, false)?;
            s.page(folder, criteria, limit, tolerant, count)
        })
    }
}
impl MailBackend for MailClient {
    fn is_trash(&self, folder: &str) -> bool {
        folder.eq_ignore_ascii_case(&self.config.trash)
    }
    fn folders(&self) -> Result<Vec<String>> {
        self.session(true, Session::folders)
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
    fn find_envelope(&self, folder: &str, key: &MailKey) -> Result<Option<Envelope>> {
        let rows = if key.0.starts_with("sha256:") {
            self.list(folder, usize::MAX)?
        } else {
            let criteria = imap::message_id_search(&key.0)?;
            match self.page(folder, &criteria, usize::MAX, false) {
                Ok((rows, _)) => rows,
                Err(BackendError::Service(_)) => self.list(folder, usize::MAX)?,
                Err(e) => return Err(e),
            }
        };
        let mut matches = rows.into_iter().filter(|e| e.key == *key);
        let first = matches.next();
        if matches.next().is_some() {
            return Err(BackendError::Other(
                "multiple messages have this MailKey".into(),
            ));
        }
        Ok(first)
    }
    fn read(&self, at: &Location) -> Result<Message> {
        self.read_batch(std::slice::from_ref(at)).pop().unwrap()
    }
    fn read_headers_batch(&self, folder: &str, locs: &[Location]) -> Result<Vec<Message>> {
        if locs.is_empty() {
            return Ok(vec![]);
        }
        if locs.iter().any(|at| at.folder != folder) {
            return Err(BackendError::Other("mixed header batch".into()));
        }
        let ids = locs
            .iter()
            .map(|at| uid(&at.id))
            .collect::<Result<Vec<_>>>()?;
        self.session(true, |s| {
            s.open(folder, false)?;
            let mut rows = Vec::new();
            for chunk in ids.chunks(64) {
                rows.extend(s.batch(folder, chunk, true)?);
            }
            Ok(rows)
        })
        .and_then(stagecoach_types::HeaderResults::collect)
    }
    fn read_batch(&self, locations: &[Location]) -> Vec<Result<Message>> {
        let mut results = vec![];
        for group in locations.chunk_by(|a, b| a.folder == b.folder) {
            let folder = &group[0].folder;
            for chunk in group.chunks(64) {
                let ids = chunk
                    .iter()
                    .filter_map(|a| uid(&a.id).ok())
                    .collect::<Vec<_>>();
                if ids.is_empty() {
                    results.extend(
                        chunk
                            .iter()
                            .map(|_| Err(BackendError::Other("invalid IMAP UID".into()))),
                    );
                    continue;
                }
                let batch = self.session(true, |s| {
                    s.open(folder, false)?;
                    s.batch(folder, &ids, false)
                });
                let mut rows = match batch {
                    Ok(rows) => rows.into_iter(),
                    Err(e) => {
                        results.extend(chunk.iter().map(|_| Err(e.clone())));
                        continue;
                    }
                };
                results.extend(
                    chunk
                        .iter()
                        .map(|a| uid(&a.id).and_then(|_| rows.next().unwrap())),
                );
            }
        }
        results
    }
    fn move_mail(&self, at: &Location, to: &str) -> Result<()> {
        self.move_mails(&at.folder, std::slice::from_ref(&at.id), to)
    }
    fn move_mails(&self, from: &str, ids: &[String], to: &str) -> Result<()> {
        if ids.is_empty() {
            return Ok(());
        }
        let ids = ids.iter().map(|s| uid(s)).collect::<Result<Vec<_>>>()?;
        self.session(false, |s| {
            s.open(from, true)?;
            s.move_ids(&ids, to)
        })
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
