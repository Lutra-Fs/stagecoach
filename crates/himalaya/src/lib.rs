//! Synchronous adapter for Himalaya 2.2.1+d70fb8d1's JSON CLI. Reads never pass `--seen`.
mod identity;
mod parse;
mod runner;
mod session;
mod write;
pub use session::SessionRunner;

pub use parse::mail_key;
pub use runner::{CommandOutput, CommandRunner, ProcessRunner};
use serde_json::Value;
use stagecoach_types::{BackendError, Envelope, Location, MailBackend, MailKey, Message};
use std::{
    cell::RefCell,
    collections::{HashMap, HashSet},
    path::PathBuf,
    time::Duration,
};

pub struct Config {
    pub binary: PathBuf,
    pub account: Option<String>,
    pub timeout: Duration,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            binary: "/opt/stagecoach/tools/bin/himalaya".into(),
            account: None,
            timeout: Duration::from_secs(90),
        }
    }
}

pub struct Himalaya<R = SessionRunner> {
    config: Config,
    runner: R,
    envelopes: RefCell<HashMap<(String, String), Envelope>>,
}

impl Himalaya {
    pub fn new(config: Config) -> Self {
        Self::with_runner(config, SessionRunner::default())
    }
}

impl<R: CommandRunner> Himalaya<R> {
    pub fn with_runner(config: Config, runner: R) -> Self {
        Self {
            config,
            runner,
            envelopes: RefCell::new(HashMap::new()),
        }
    }

    fn remember(&self, folder: &str, rows: &[Envelope]) {
        let mut cache = self.envelopes.borrow_mut();
        cache.retain(|(f, _), _| f != folder);
        for row in rows {
            cache.insert((folder.into(), row.at.id.clone()), row.clone());
        }
    }

    fn call(&self, args: &[&str]) -> Result<Value, BackendError> {
        self.response(args, false)
    }

    fn response(&self, args: &[&str], allow_item_errors: bool) -> Result<Value, BackendError> {
        if self.config.timeout.is_zero() {
            return Err(BackendError::Other(
                "configure a positive himalaya timeout".into(),
            ));
        }
        let mut argv = vec![
            "--json".into(),
            "--log-level=off".into(),
            "--backend=imap".into(),
        ];
        if let Some(account) = &self.config.account {
            argv.push(format!("--account={account}"));
        }
        argv.extend(args.iter().map(|s| s.to_string()));
        let reading = args.starts_with(&["message", "read"]);
        let out = self
            .runner
            .run(&self.config.binary, &argv, self.config.timeout)
            .map_err(|error| match error {
                BackendError::Other(reason) if reading => BackendError::Service(reason),
                error => error,
            })?;
        let partial_exit = out.exit_code == Some(1) && allow_item_errors;
        if out.exit_code != Some(0) && !partial_exit {
            return Err(command_error(&out, reading));
        }
        let value: Value = serde_json::from_slice(&out.stdout).map_err(|_| {
            if partial_exit {
                command_error(&out, reading)
            } else {
                parse::invalid("output")
            }
        })?;
        let item_errors = value
            .get("errors")
            .map(|v| v.as_array().ok_or_else(|| parse::invalid("item errors")));
        if value.get("error").is_some() {
            return Err(command_error(&out, reading));
        }
        let partial = item_errors
            .transpose()?
            .is_some_and(|items| !items.is_empty());
        if partial_exit && !partial {
            return Err(command_error(&out, reading));
        }
        if partial && !allow_item_errors {
            return Err(BackendError::Service("himalaya returned partial results; resolve item errors and retry before using a census or move".into()));
        }
        Ok(value)
    }

    fn page(&self, folder: &str, size: usize) -> Result<Page, BackendError> {
        self.envelope_page(folder, size, false)
    }

    fn envelope_page(
        &self,
        folder: &str,
        size: usize,
        allow_unreadable: bool,
    ) -> Result<Page, BackendError> {
        let size = size.min(5_000_000);
        let size_arg = size.to_string();
        let mailbox = format!("--mailbox={folder}");
        let args = vec![
            "envelope",
            "list",
            &mailbox,
            "--has-attachment",
            "--page-size",
            &size_arg,
            "--page",
            "1",
        ];
        let v = self.response(&args, allow_unreadable)?;
        let rows = parse::rows(&v, "envelopes")?;
        if rows.len() > size {
            return Err(parse::invalid("oversized envelope page"));
        }
        let next = match v.get("nextPage") {
            Some(Value::Null) => None,
            Some(Value::String(s)) if !s.is_empty() => Some(s.clone()),
            _ => return Err(parse::invalid("nextPage")),
        };
        let total = match v.get("total") {
            Some(Value::Null) => None,
            Some(v) => Some(v.as_u64().ok_or_else(|| parse::invalid("total"))?),
            None => return Err(parse::invalid("total")),
        };
        let mut unreadable = parse::rows(&v, "errors")?.len();
        let mut envelopes = Vec::new();
        for row in rows {
            match parse::envelope(row, folder) {
                Ok(env) => envelopes.push(env),
                Err(_) if allow_unreadable => unreadable += 1,
                Err(error) => return Err(error),
            }
        }
        Ok(Page {
            rows: envelopes,
            unreadable,
            next,
            total,
        })
    }

    fn scan(
        &self,
        folder: &str,
        visit: impl FnMut(Envelope) -> Result<(), BackendError>,
    ) -> Result<(), BackendError> {
        self.scan_with_limit(folder, 5_000_000, visit)
    }

    fn scan_with_limit(
        &self,
        folder: &str,
        maximum: usize,
        mut visit: impl FnMut(Envelope) -> Result<(), BackendError>,
    ) -> Result<(), BackendError> {
        let mut page = self.page(folder, 500.min(maximum))?;
        let complete = |page: &Page| match page.total {
            Some(total) => total == page.rows.len() as u64,
            None => false,
        };
        if page.total.is_some_and(|n| n > maximum as u64) {
            return Err(census_error());
        }
        if !complete(&page) {
            let total = page.total.ok_or_else(census_error)?;
            if page.next.is_none() || total <= page.rows.len() as u64 {
                return Err(census_error());
            }
            // Offset cursors cannot certify a census. Discard the probe and
            // request one complete response sized from its reported total.
            let size = (total as usize).saturating_add(1).min(maximum);
            page = self.page(folder, size)?;
            if page.total != Some(total) || !complete(&page) {
                return Err(census_error());
            }
        }
        if page.rows.len() > maximum {
            return Err(census_error());
        }
        let mut ids = HashSet::new();
        if page.rows.iter().any(|row| !ids.insert(&row.at.id)) {
            return Err(census_error());
        }
        for row in page.rows {
            visit(row)?;
        }
        Ok(())
    }
}

impl<R: CommandRunner> MailBackend for Himalaya<R> {
    fn save_draft(
        &self,
        mail: &stagecoach_types::MailComposition,
    ) -> Result<stagecoach_types::SavedDraft, BackendError> {
        self.write_save_draft(mail)
    }
    fn delete_draft(&self, draft: &stagecoach_types::SavedDraft) -> Result<(), BackendError> {
        self.write_delete_draft(draft)
    }
    fn send(&self, mail: &stagecoach_types::MailComposition) -> Result<(), BackendError> {
        self.write_send(mail)
    }

    fn recent_sent(&self, limit: usize) -> Result<(Vec<Envelope>, usize), BackendError> {
        if limit == 0 {
            return Ok((vec![], 0));
        }
        let page = self.envelope_page("Sent", limit.min(60), true)?;
        self.remember("Sent", &page.rows);
        Ok((page.rows, page.unreadable))
    }

    fn list(&self, folder: &str, limit: usize) -> Result<Vec<Envelope>, BackendError> {
        if limit == 0 {
            return Ok(Vec::new());
        }
        if limit == usize::MAX {
            let mut rows = Vec::new();
            self.scan(folder, |e| {
                rows.push(e);
                Ok(())
            })?;
            self.remember(folder, &rows);
            return Ok(rows);
        }
        let rows = self.page(folder, limit)?.rows;
        self.remember(folder, &rows);
        Ok(rows)
    }

    fn search(
        &self,
        folder: &str,
        query: &str,
        limit: usize,
    ) -> Result<Vec<Envelope>, BackendError> {
        if limit == 0 {
            return Ok(vec![]);
        }
        // Pass the DSL as one positional argument, never through a shell.
        let size = limit.min(5_000_000);
        let v = self.call(&[
            "envelope",
            "search",
            &format!("--mailbox={folder}"),
            "--has-attachment",
            "--page-size",
            &size.to_string(),
            "--page",
            "1",
            "--",
            query,
        ])?;
        parse::rows(&v, "errors")?;
        let rows = parse::rows(&v, "envelopes")?;
        if rows.len() > size {
            return Err(parse::invalid("oversized search page"));
        }
        rows.iter().map(|v| parse::envelope(v, folder)).collect()
    }

    fn read(&self, at: &Location) -> Result<Message, BackendError> {
        let cached = self
            .envelopes
            .borrow()
            .get(&(at.folder.clone(), at.id.clone()))
            .cloned();
        let mut envelope = if let Some(envelope) = cached {
            envelope
        } else {
            let rows = self.list(&at.folder, usize::MAX)?;
            rows.into_iter().find(|e| e.at.id == at.id).ok_or_else(|| {
                BackendError::NotFound("message no longer in folder; refresh its location".into())
            })?
        };
        let v = self.call(&[
            "message",
            "read",
            &format!("--mailbox={}", at.folder),
            "--",
            &at.id,
        ])?;
        let (body_text, attachments) = parse::message_parts(&v)?;
        let (in_reply_to, references) = parse::threading_headers(&v)?;
        envelope.has_attachment = !attachments.is_empty();
        Ok(Message {
            list_id: parse::list_id(&v)?,
            in_reply_to,
            references,
            envelope,
            body_text,
            attachments,
        })
    }

    fn find(&self, folder: &str, key: &MailKey) -> Result<Option<Location>, BackendError> {
        let mut found = None;
        let mut rows = Vec::new();
        self.scan(folder, |e| {
            rows.push(e.clone());
            if &e.key == key && found.replace(e.at).is_some() {
                return Err(BackendError::Other(
                    "multiple messages have this MailKey; inspect duplicates before moving".into(),
                ));
            }
            Ok(())
        })?;
        self.remember(folder, &rows);
        Ok(found)
    }

    fn move_mail(&self, at: &Location, to_folder: &str) -> Result<(), BackendError> {
        if at.id.is_empty() {
            return Err(BackendError::Other(
                "cannot move an empty message id; resolve its location first".into(),
            ));
        }
        self.envelopes
            .borrow_mut()
            .retain(|(f, _), _| f != &at.folder && f != to_folder);
        let result = self.call(&[
            "message",
            "move",
            &format!("--from={}", at.folder),
            &format!("--to={to_folder}"),
            "--",
            &at.id,
        ])?;
        if result.get("count").and_then(Value::as_u64) != Some(1)
            || result.get("queued").and_then(Value::as_bool) != Some(false)
        {
            return Err(parse::invalid(
                "move acknowledgement; reconcile before retrying",
            ));
        }
        parse::rows(&result, "errors")?;
        Ok(())
    }

    fn folders(&self) -> Result<Vec<String>, BackendError> {
        let v = self.call(&["mailbox", "list"])?;
        parse::rows(&v, "errors")?;
        parse::rows(&v, "mailboxes")?
            .iter()
            .map(|v| {
                v.get("id")
                    .and_then(Value::as_str)
                    .map(str::to_owned)
                    .ok_or_else(|| parse::invalid("mailbox id"))
            })
            .collect()
    }
}

struct Page {
    unreadable: usize,
    rows: Vec<Envelope>,
    next: Option<String>,
    total: Option<u64>,
}

fn census_error() -> BackendError {
    BackendError::Other("cannot establish a complete mailbox census: a single complete response was unavailable, totals changed, rows repeated or the 5 million limit was exceeded; retry with a stable mailbox".into())
}

fn command_error(out: &CommandOutput, reading: bool) -> BackendError {
    // Only stable codes determine classification. Never echo private diagnostics.
    let v = serde_json::from_slice::<Value>(&out.stdout)
        .ok()
        .or_else(|| serde_json::from_slice::<Value>(&out.stderr).ok());
    match v.as_ref().and_then(|v| v.get("code")).and_then(Value::as_str) {
        Some("message-not-found" | "mailbox-not-found") => BackendError::NotFound(
            "himalaya could not find the message or folder; refresh its location".into()),
        Some("usage-invalid" | "capability-missing") if reading => BackendError::Service(
            "himalaya cannot read messages; check CLI version and mailbox capabilities".into()),
        Some("usage-invalid" | "search-invalid" | "search-unsupported" | "capability-missing" | "message-too-complex" | "message-unreadable") => BackendError::Other(
            "himalaya refused the command or message; check CLI version, query and supported message limits".into()),
        _ => BackendError::Service(
            "himalaya command failed; check service health, credentials and CLI configuration".into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    struct Fixture;
    impl CommandRunner for Fixture {
        fn run(
            &self,
            _: &std::path::Path,
            _: &[String],
            _: Duration,
        ) -> Result<CommandOutput, BackendError> {
            Ok(CommandOutput {
                exit_code: Some(0),
                stdout: include_bytes!("../tests/fixtures/envelopes.json").to_vec(),
                stderr: vec![],
            })
        }
    }
    #[test]
    fn census_limit_accepts_exact_total_and_rejects_overflow_before_visiting() {
        let backend = Himalaya::with_runner(Config::default(), Fixture);
        let mut visited = 0;
        assert!(backend
            .scan_with_limit("Inbox", 1, |_| {
                visited += 1;
                Ok(())
            })
            .is_err());
        assert_eq!(visited, 0);
        backend
            .scan_with_limit("Inbox", 2, |_| {
                visited += 1;
                Ok(())
            })
            .unwrap();
        assert_eq!(visited, 2);
    }
}
