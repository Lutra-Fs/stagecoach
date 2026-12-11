//! In-memory mailbox and deterministic failure scripts. No network or subprocesses.
use stagecoach_types::*;
use std::{
    collections::{BTreeMap, VecDeque},
    sync::Mutex,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MoveFault {
    Refuse,
    Lose,
    /// Panics after the mover committed its intent but before changing the mailbox.
    CrashBefore,
    /// Panics after changing the mailbox, before returning to the mover.
    CrashAfter,
    /// The mailbox changes, then the caller loses its connection.
    ServiceAfter,
    ServiceBefore,
    /// A buggy backend reports success without moving anything.
    Noop,
    /// A buggy backend copies rather than moves.
    Copy,
}
#[derive(Default)]
struct State {
    messages: BTreeMap<(String, String), Message>,
    faults: VecDeque<MoveFault>,
    find_failure: Option<usize>,
    crash_after_verification: bool,
    verification_reads: Option<usize>,
    next_id: u64,
    read_calls: Vec<Location>,
    unreadable: Vec<Location>,
    fail_list: Option<String>,
    sent: Vec<MailComposition>,
    saved: Vec<MailComposition>,
    deleted: Vec<String>,
    fail_send: bool,
}

#[derive(Clone, Default)]
pub struct FakeMail {
    state: std::sync::Arc<Mutex<State>>,
}
impl FakeMail {
    pub fn fail_list(&self, folder: &str) {
        self.state.lock().unwrap().fail_list = Some(folder.into());
    }
    pub fn unreadable(&self, at: Location) {
        self.state.lock().unwrap().unreadable.push(at);
    }
    pub fn read_calls(&self) -> Vec<Location> {
        self.state.lock().unwrap().read_calls.clone()
    }
    pub fn sent(&self) -> Vec<MailComposition> {
        self.state.lock().unwrap().sent.clone()
    }
    pub fn saved(&self) -> Vec<MailComposition> {
        self.state.lock().unwrap().saved.clone()
    }
    pub fn deleted(&self) -> Vec<String> {
        self.state.lock().unwrap().deleted.clone()
    }
    pub fn fail_send(&self) {
        self.state.lock().unwrap().fail_send = true;
    }
    pub fn new(messages: impl IntoIterator<Item = Message>) -> Self {
        let mail = Self::default();
        for message in messages {
            mail.insert(message);
        }
        mail
    }
    pub fn insert(&self, message: Message) {
        let at = &message.envelope.at;
        self.state
            .lock()
            .unwrap()
            .messages
            .insert((at.folder.clone(), at.id.clone()), message);
    }
    pub fn remove(&self, at: &Location) -> Option<Message> {
        self.state
            .lock()
            .unwrap()
            .messages
            .remove(&(at.folder.clone(), at.id.clone()))
    }
    pub fn script(&self, fault: MoveFault) {
        self.state.lock().unwrap().faults.push_back(fault);
    }
    /// Fail after this many successful `find` calls; zero fails the next call.
    pub fn fail_find_after(&self, calls: usize) {
        self.state.lock().unwrap().find_failure = Some(calls);
    }
    /// Panic on the second verification read, just before the mover can finish.
    pub fn crash_before_finish(&self) {
        self.state.lock().unwrap().crash_after_verification = true;
    }
}
fn verification_crash(state: &mut State) -> bool {
    if let Some(left) = state.verification_reads.as_mut() {
        *left -= 1;
        if *left == 0 {
            state.verification_reads = None;
            return true;
        }
    }
    false
}
impl MailBackend for FakeMail {
    fn search(
        &self,
        folder: &str,
        query: &str,
        limit: usize,
    ) -> Result<Vec<Envelope>, BackendError> {
        let mut rows = self.list(folder, usize::MAX)?;
        rows.retain(|e| e.subject.contains(query) || e.from_addr.contains(query));
        rows.truncate(limit);
        Ok(rows)
    }

    fn send(&self, mail: &MailComposition) -> Result<(), BackendError> {
        let mut state = self.state.lock().unwrap();
        state.sent.push(mail.clone());
        if state.fail_send {
            Err(BackendError::Service("fixture uncertain submission".into()))
        } else {
            Ok(())
        }
    }
    fn save_draft(&self, mail: &MailComposition) -> Result<SavedDraft, BackendError> {
        let mut state = self.state.lock().unwrap();
        state.next_id += 1;
        let id = state.next_id.to_string();
        let key = MailKey(format!("draft-{id}@fixture"));
        let folder = "Drafts".to_string();
        let message = Message {
            envelope: Envelope {
                key: key.clone(),
                at: Location {
                    folder: folder.clone(),
                    id: id.clone(),
                },
                from_name: String::new(),
                from_addr: String::new(),
                subject: mail.subject.clone(),
                date: String::new(),
                seen: true,
                flagged: false,
                has_attachment: false,
            },
            list_id: None,
            in_reply_to: Vec::new(),
            references: Vec::new(),
            body_text: mail.body.clone(),
            attachments: vec![],
        };
        state.messages.insert((folder.clone(), id), message);
        state.saved.push(mail.clone());
        Ok(SavedDraft { key, folder })
    }
    fn delete_draft(&self, draft: &SavedDraft) -> Result<(), BackendError> {
        if let Some(at) = self.find(&draft.folder, &draft.key)? {
            self.move_mail(&at, TRASH)?;
        }
        self.state.lock().unwrap().deleted.push(draft.key.0.clone());
        Ok(())
    }

    fn list(&self, folder: &str, limit: usize) -> Result<Vec<Envelope>, BackendError> {
        let mut state = self.state.lock().unwrap();
        if verification_crash(&mut state) {
            drop(state);
            panic!("scripted crash before finish");
        }
        if state.fail_list.as_deref() == Some(folder) {
            return Err(BackendError::Service("fixture list outage".into()));
        }
        let mut envelopes: Vec<_> = state
            .messages
            .values()
            .filter(|m| m.envelope.at.folder == folder)
            .map(|m| {
                let envelope = &m.envelope;
                let instant = if envelope.date.is_empty() {
                    None
                } else {
                    Some(
                        chrono::DateTime::parse_from_rfc3339(&envelope.date).map_err(|e| {
                            BackendError::Other(format!(
                            "invalid fake mail date for {}:{}: {e}; use an RFC 3339 fixture date",
                            envelope.at.folder, envelope.at.id
                        ))
                        })?,
                    )
                };
                Ok((instant, envelope.clone()))
            })
            .collect::<Result<_, BackendError>>()?;
        envelopes.sort_by(|(a_time, a), (b_time, b)| {
            b_time.cmp(a_time).then_with(|| b.at.id.cmp(&a.at.id))
        });
        envelopes.truncate(limit);
        Ok(envelopes
            .into_iter()
            .map(|(_, envelope)| envelope)
            .collect())
    }
    fn read(&self, at: &Location) -> Result<Message, BackendError> {
        let mut state = self.state.lock().unwrap();
        state.read_calls.push(at.clone());
        if state.unreadable.contains(at) {
            return Err(BackendError::Other("malformed fixture".into()));
        }
        state
            .messages
            .get(&(at.folder.clone(), at.id.clone()))
            .cloned()
            .ok_or_else(|| BackendError::NotFound(format!("{}:{}", at.folder, at.id)))
    }
    fn find(&self, folder: &str, key: &MailKey) -> Result<Option<Location>, BackendError> {
        self.find_envelope(folder, key).map(|e| e.map(|e| e.at))
    }
    fn find_envelope(&self, folder: &str, key: &MailKey) -> Result<Option<Envelope>, BackendError> {
        let mut state = self.state.lock().unwrap();
        if verification_crash(&mut state) {
            drop(state);
            panic!("scripted crash before finish");
        }
        if let Some(left) = state.find_failure.as_mut() {
            if *left == 0 {
                state.find_failure = None;
                return Err(BackendError::Service("scripted find failure".into()));
            }
            *left -= 1;
        }
        let mut matches = state
            .messages
            .values()
            .filter(|m| m.envelope.key == *key && m.envelope.at.folder == folder);
        let found = matches.next().map(|m| m.envelope.clone());
        if matches.next().is_some() {
            return Err(BackendError::Other(
                "multiple messages have this MailKey; inspect duplicates before moving".into(),
            ));
        }
        Ok(found)
    }
    fn move_mail(&self, at: &Location, to_folder: &str) -> Result<(), BackendError> {
        let mut state = self.state.lock().unwrap();
        let fault = state.faults.pop_front();
        if fault == Some(MoveFault::CrashBefore) {
            drop(state);
            panic!("scripted crash after intent");
        }
        if fault == Some(MoveFault::Refuse) {
            return Err(BackendError::Other("scripted move refusal".into()));
        }
        if fault == Some(MoveFault::ServiceBefore) {
            return Err(BackendError::Service("scripted service failure".into()));
        }
        if fault == Some(MoveFault::Noop) {
            return Ok(());
        }
        let source = (at.folder.clone(), at.id.clone());
        let mut message = state
            .messages
            .get(&source)
            .cloned()
            .ok_or_else(|| BackendError::NotFound(at.id.clone()))?;
        if fault != Some(MoveFault::Copy) {
            state.messages.remove(&source);
        }
        if fault == Some(MoveFault::Lose) {
            return Ok(());
        }
        // Destination UIDs deliberately differ from the original UID.
        loop {
            state.next_id += 1;
            let id = format!("moved-{}", state.next_id);
            if !state.messages.contains_key(&(to_folder.into(), id.clone())) {
                message.envelope.at = Location {
                    folder: to_folder.into(),
                    id,
                };
                break;
            }
        }
        state
            .messages
            .insert((to_folder.into(), message.envelope.at.id.clone()), message);
        if state.crash_after_verification {
            state.crash_after_verification = false;
            state.verification_reads = Some(2);
        }
        drop(state);
        if fault == Some(MoveFault::CrashAfter) {
            panic!("scripted crash after backend move");
        }
        if fault == Some(MoveFault::ServiceAfter) {
            return Err(BackendError::Service(
                "scripted connection loss after move".into(),
            ));
        }
        Ok(())
    }
    fn folders(&self) -> Result<Vec<String>, BackendError> {
        let mut folders: Vec<String> = vec![INBOX.into(), ARCHIVE.into(), TRASH.into()];
        folders.extend(
            self.state
                .lock()
                .unwrap()
                .messages
                .keys()
                .map(|(folder, _)| folder.clone()),
        );
        folders.sort();
        folders.dedup();
        Ok(folders)
    }
}
