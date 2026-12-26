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

#[derive(Clone)]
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
    readers: Vec<SessionRunner>,
    envelopes: RefCell<HashMap<(String, String), Envelope>>,
}

impl Himalaya {
    pub fn new(config: Config) -> Self {
        let runner = SessionRunner::default();
        let readers = std::iter::once(runner.clone())
            .chain((1..4).map(|_| SessionRunner::default()))
            .collect();
        Self {
            readers,
            ..Self::with_runner(config, runner)
        }
    }
}

impl<R: CommandRunner> Himalaya<R> {
    pub fn with_runner(config: Config, runner: R) -> Self {
        Self {
            config,
            runner,
            readers: Vec::new(),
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
        let reading = args.starts_with(&["message", "read"]);
        let out = self.output(args)?;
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

    fn output(&self, args: &[&str]) -> Result<CommandOutput, BackendError> {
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
        self.runner
            .run(&self.config.binary, &argv, self.config.timeout)
            .map_err(|error| match error {
                BackendError::Other(reason) if reading => BackendError::Service(reason),
                error => error,
            })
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
        self.decode_page(&args, folder, size, allow_unreadable, true)
    }

    fn decode_page(
        &self,
        args: &[&str],
        folder: &str,
        size: usize,
        allow_unreadable: bool,
        listing: bool,
    ) -> Result<Page, BackendError> {
        use serde_json::value::RawValue;
        #[derive(serde::Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct Wire<'a> {
            #[serde(borrow)]
            envelopes: Vec<&'a RawValue>,
            errors: Vec<serde::de::IgnoredAny>,
            #[serde(default, borrow, deserialize_with = "raw_field")]
            next_page: Option<&'a RawValue>,
            #[serde(default, borrow, deserialize_with = "raw_field")]
            total: Option<&'a RawValue>,
            #[serde(default, borrow, deserialize_with = "raw_field")]
            error: Option<&'a RawValue>,
        }
        fn raw_field<'de, D: serde::Deserializer<'de>>(
            d: D,
        ) -> Result<Option<&'de RawValue>, D::Error> {
            serde::Deserialize::deserialize(d).map(Some)
        }
        let out = self.output(args)?;
        let partial = out.exit_code == Some(1) && allow_unreadable;
        if out.exit_code != Some(0) && !partial {
            return Err(command_error(&out, false));
        }
        let wire: Wire = serde_json::from_slice(&out.stdout).map_err(|_| {
            if partial || serde_json::from_slice::<ErrorMarker>(&out.stdout).is_ok() {
                command_error(&out, false)
            } else {
                parse::invalid("envelopes")
            }
        })?;
        if wire.error.is_some() || (partial && wire.errors.is_empty()) {
            return Err(command_error(&out, false));
        }
        let mut unreadable = wire.errors.len();
        if unreadable > 0 && !allow_unreadable {
            return Err(BackendError::Service(
                "himalaya returned partial results; retry before using a census".into(),
            ));
        }
        if wire.envelopes.len() > size {
            return Err(parse::invalid("oversized envelope page"));
        }
        let (next, total) = if listing {
            let next: Option<String> = serde_json::from_str(
                wire.next_page
                    .ok_or_else(|| parse::invalid("nextPage"))?
                    .get(),
            )
            .map_err(|_| parse::invalid("nextPage"))?;
            if next.as_deref() == Some("") {
                return Err(parse::invalid("nextPage"));
            }
            (
                next,
                serde_json::from_str(wire.total.ok_or_else(|| parse::invalid("total"))?.get())
                    .map_err(|_| parse::invalid("total"))?,
            )
        } else {
            (None, None)
        };
        let mut envelopes = Vec::with_capacity(wire.envelopes.len());
        for row in wire.envelopes {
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
        let mut page = self.page(folder, 5000.min(maximum))?;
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
            drop(page);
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
        // The caller's limit is respected as given (capped like `list` inside the page request).
        let page = self.envelope_page("Sent", limit, true)?;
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
        self.decode_page(
            &[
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
            ],
            folder,
            size,
            false,
            false,
        )
        .map(|page| page.rows)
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

    fn read_batch(&self, locations: &[Location]) -> Vec<Result<Message, BackendError>> {
        let readers = &self.readers;
        if locations.len() < 2 || readers.is_empty() {
            return locations.iter().map(|at| self.read(at)).collect();
        }
        let cache = self.envelopes.borrow();
        let chunk_size = locations.len().div_ceil(readers.len());
        std::thread::scope(|scope| {
            let mut workers = Vec::new();
            for (runner, chunk) in readers.iter().zip(locations.chunks(chunk_size)) {
                let mut reader = Himalaya::with_runner(self.config.clone(), runner.clone());
                let local = reader.envelopes.get_mut();
                for at in chunk {
                    let key = (at.folder.clone(), at.id.clone());
                    if let Some(e) = cache.get(&key) {
                        local.insert(key, e.clone());
                    }
                }
                workers.push(
                    scope.spawn(move || chunk.iter().map(|at| reader.read(at)).collect::<Vec<_>>()),
                );
            }
            workers
                .into_iter()
                .flat_map(|worker| worker.join().expect("mail worker panicked"))
                .collect()
        })
    }

    fn find(&self, folder: &str, key: &MailKey) -> Result<Option<Location>, BackendError> {
        self.find_envelope(folder, key).map(|e| e.map(|e| e.at))
    }

    fn find_envelope(&self, folder: &str, key: &MailKey) -> Result<Option<Envelope>, BackendError> {
        let mut found = None;
        self.scan(folder, |e| {
            if &e.key == key && found.replace(e).is_some() {
                return Err(BackendError::Other(
                    "multiple messages have this MailKey; inspect duplicates before moving".into(),
                ));
            }
            Ok(())
        })?;
        self.remember(folder, found.as_slice());
        Ok(found)
    }

    fn move_mail(&self, at: &Location, to_folder: &str) -> Result<(), BackendError> {
        self.move_mails(&at.folder, std::slice::from_ref(&at.id), to_folder)
    }

    fn move_mails(&self, from: &str, ids: &[String], to_folder: &str) -> Result<(), BackendError> {
        if ids.is_empty() {
            return Ok(());
        }
        if ids.iter().any(String::is_empty) {
            return Err(BackendError::Other(
                "cannot move an empty message id; resolve its location first".into(),
            ));
        }
        self.envelopes
            .borrow_mut()
            .retain(|(f, _), _| f != from && f != to_folder);
        let source = format!("--from={from}");
        let destination = format!("--to={to_folder}");
        let mut args = vec!["message", "move", &source, &destination, "--"];
        args.extend(ids.iter().map(String::as_str));
        let result = self.response(&args, true)?;
        if !parse::rows(&result, "errors")?.is_empty()
            || result.get("count").and_then(Value::as_u64) != Some(ids.len() as u64)
            || result.get("queued").and_then(Value::as_bool) != Some(false)
        {
            return Err(parse::invalid(
                "move acknowledgement; reconcile before retrying",
            ));
        }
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

#[derive(serde::Deserialize)]
struct ErrorMarker {
    #[serde(rename = "error")]
    _error: serde::de::IgnoredAny,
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
    #[derive(serde::Deserialize)]
    struct Diagnostic {
        code: Option<String>,
    }
    let diagnostic = serde_json::from_slice::<Diagnostic>(&out.stdout)
        .or_else(|_| serde_json::from_slice(&out.stderr))
        .ok();
    match diagnostic.as_ref().and_then(|d|d.code.as_deref()) {
        Some("message-not-found" | "mailbox-not-found") => BackendError::NotFound(
            "himalaya could not find the message or folder; refresh its location".into()),
        Some("usage-invalid" | "capability-missing") if reading => BackendError::Service(
            "himalaya cannot read messages; check CLI version and mailbox capabilities".into()),
        Some("message-too-complex" | "message-unreadable") if reading => BackendError::Unreadable(
            "himalaya could not read this message; it exceeds supported size or structure limits".into()),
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
