//! Feeders checkpoint only after the serial consumer acknowledges each observation.
mod dav;
mod imap;
use crate::config::Config;
use anyhow::{ensure, Context, Result};
use serde::{Deserialize, Serialize};
use stagecoach_calendula::Calendula;
use stagecoach_mcp::core::Core;
use stagecoach_types::{calendar::Event, *};
use std::{
    io::Read,
    os::unix::fs::{MetadataExt, OpenOptionsExt},
    path::Path,
    sync::Arc,
    time::Duration,
};
use tokio::{
    sync::{mpsc, oneshot},
    task::{spawn_blocking, JoinSet},
};

fn secret(path: &Path) -> Result<(String, String)> {
    let f = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)?;
    let meta = f.metadata()?;
    ensure!(
        meta.is_file() && meta.mode() & 0o7777 == 0o600 && meta.len() <= 8192,
        "expected private regular file"
    );
    let mut text = String::new();
    f.take(8193).read_to_string(&mut text)?;
    let mut lines = text.lines();
    let user = lines.next().context("missing login")?;
    let pass = lines.next().context("missing secret")?;
    ensure!(
        !user.is_empty()
            && !pass.is_empty()
            && lines.next().is_none()
            && !user.contains(':')
            && !text.contains(['\0', '\r']),
        "invalid secret"
    );
    Ok((user.into(), pass.into()))
}
fn load<T: serde::de::DeserializeOwned + Default>(store: &dyn Store, key: &str) -> Result<T> {
    Ok(store
        .get_setting(key)?
        .map(|s| serde_json::from_str(&s))
        .transpose()?
        .unwrap_or_default())
}
fn save<T: Serialize>(store: &dyn Store, key: &str, data: &T) -> Result<()> {
    Ok(store.put_setting(key, &serde_json::to_string(data)?)?)
}
enum DomainEvent {
    MailArrived(Box<Message>),
    MailMovedOrDeleted(MailKey),
    SentMailObserved(Box<Message>),
    TodoCompletedOnPhone(Box<Event>, Option<String>),
    TodoEditedOnPhone(Box<Event>, Option<String>),
    TodoDeletedOnPhone(String),
    MailJudged(Box<(Message, Verdict, Option<Verdict>)>),
    ReconcileRequested,
}
type Sender = mpsc::Sender<(DomainEvent, oneshot::Sender<bool>)>;
async fn emit(tx: &Sender, event: DomainEvent) -> Result<()> {
    let (ack, rx) = oneshot::channel();
    ensure!(
        tx.send((event, ack)).await.is_ok() && rx.await?,
        "event deferred"
    );
    Ok(())
}
pub fn prepare(cfg: Arc<Config>) -> Result<Option<Calendula>> {
    if !cfg.watch.enabled {
        return Ok(None);
    }
    cfg.authorize_sync(false).map_err(anyhow::Error::msg)?;
    ensure!(
        cfg.matters.enabled
            && cfg.watch.reconcile_seconds > 0
            && (cfg.imap.is_some() || cfg.calendar.is_some()),
        "invalid watch configuration"
    );
    if let Some(i) = &cfg.imap {
        secret(&i.secret_file)?;
        ensure!(
            tokio_rustls::rustls::pki_types::ServerName::try_from(i.host.as_str()).is_ok()
                && i.port != 0
                && !i.sent.eq_ignore_ascii_case(INBOX)
                && !i.sent.is_empty(),
            "invalid IMAP configuration"
        );
    }
    if let Some(c) = &cfg.calendar {
        stagecoach_calendula::dav::read_secret(&c.secret_file).map_err(anyhow::Error::msg)?;
        let client = Calendula::new(c.backend()).map_err(anyhow::Error::msg)?;
        return Ok(Some(client));
    }
    Ok(None)
}
struct Reducer {
    core: Arc<Core>,
    cfg: Arc<Config>,
    judge: mpsc::Sender<Box<Message>>,
    flush: mpsc::Sender<()>,
    reconcile: mpsc::Sender<()>,
}
fn archive(store: &dyn Store, mail: &dyn MailBackend, keys: Vec<MailKey>) -> Result<()> {
    use stagecoach_journal::{MoveError, Mover};
    let (id, label) = stagecoach_sync::change_set::new("Reminder completed", now());
    let mover = Mover::new(mail, store, Vec::<String>::new()).with_set(Some(&id), Some(&label));
    for key in keys {
        if store.is_hands_off(&key)?
            || stagecoach_sync::reviews::pending(store)?.contains(&key)
            || mail.find_envelope(INBOX, &key)?.is_none_or(|e| e.flagged)
        {
            continue;
        }
        mover.move_authorized(
            &key,
            INBOX,
            ARCHIVE,
            "watch",
            &mut || -> Result<Location, MoveError> {
                let env = mail
                    .find_envelope(INBOX, &key)?
                    .filter(|e| !e.flagged && e.key == key && e.at.folder == INBOX);
                if store.is_hands_off(&key)?
                    || stagecoach_sync::reviews::pending(store)?.contains(&key)
                {
                    return Err(BackendError::Other("protected mail".into()).into());
                }
                Ok(env
                    .ok_or_else(|| BackendError::Other("mail changed".into()))?
                    .at)
            },
        )?;
    }
    Ok(())
}
fn now() -> i64 {
    chrono::Utc::now().timestamp()
}
fn classify(cfg: &Config, store: &dyn Store, m: Message) -> Result<Option<DomainEvent>> {
    let judge = cfg
        .judge()
        .map_err(anyhow::Error::msg)?
        .context("no judge")?;
    let key = m.envelope.key.clone();
    let old = store.verdict(&key)?;
    let policy = judge.policy_hash();
    if old
        .as_ref()
        .is_some_and(|v| matches!(v.body, VerdictBody::Judged { .. }))
    {
        return Ok(None);
    }
    let (mut body, mut score) =
        judge.judge_with_score(&m, &store.recent_corrections(CORRECTION_EXAMPLE_LIMIT)?)?;
    if let VerdictBody::Judged {
        attachment_unread, ..
    } = &mut body
    {
        *attachment_unread |= m.has_unread_attachments();
        if score.is_none() {
            if let Score::Ok(s) = cfg.scorer().score(&m) {
                score = Some(s)
            }
        }
    }
    let v = Verdict {
        key,
        body,
        score,
        policy,
        model: judge.model(),
        at: now(),
    };
    Ok(Some(DomainEvent::MailJudged(Box::new((m, v, old)))))
}
impl Reducer {
    fn reduce(&self, event: DomainEvent) -> Result<()> {
        match event {
            DomainEvent::ReconcileRequested => {
                let _ = self.reconcile.try_send(());
            }
            DomainEvent::MailArrived(m) => {
                ensure!(self.judge.try_send(m).is_ok(), "queue full");
            }
            event => {
                self.core
                    .with_backends(|mail, cal| {
                        self.apply(event, mail, cal).map_err(|e| e.to_string())
                    })
                    .map_err(anyhow::Error::msg)?;
                if self.cfg.mem.nmem.is_some() {
                    let _ = self.flush.try_send(());
                }
            }
        }
        Ok(())
    }
    fn apply(
        &self,
        event: DomainEvent,
        mail: &dyn MailBackend,
        cal: &dyn calendar::CalendarBackend,
    ) -> Result<()> {
        use stagecoach_matters::live::*;
        let store = self.core.store();
        let cfg = &self.cfg;
        let c = cfg.calendar.as_ref().unwrap();
        let scope = ListScope {
            action: c.todo_list.as_deref().unwrap(),
            waiting: c.waiting_list.as_deref().unwrap(),
            groups: &cfg.matters.groups,
        };
        let (set, _) = stagecoach_sync::change_set::new("Watch", now());
        let open = || Session::open(cal, store, scope, &set, false).map_err(anyhow::Error::msg);
        match event {
            DomainEvent::TodoCompletedOnPhone(todo, prior)
            | DomainEvent::TodoEditedOnPhone(todo, prior) => {
                let keys =
                    observe_delta(store, *todo, prior.as_deref()).map_err(anyhow::Error::msg)?;
                if cfg.watch.archive_mail_on_todo_done
                    && !keys.is_empty()
                    && archive(store, mail, keys).is_err()
                {
                    // The calendar observation is durable even when moving mail fails.
                    eprintln!("watch: linked mail archive incomplete, check move receipts");
                }
            }
            DomainEvent::TodoDeletedOnPhone(uid) => {
                if store.matters()?.iter().any(|r| r.todo_uid() == uid) {
                    open()?;
                }
            }
            DomainEvent::MailMovedOrDeleted(key) => {
                if store
                    .matters()?
                    .iter()
                    .any(|r| r.matter.mails.iter().any(|m| m.key == key))
                {
                    open()?
                        .reconcile_mail_locations_for(&key, |k| {
                            for folder in [INBOX, ARCHIVE].into_iter().chain(
                                cfg.folders
                                    .iter()
                                    .map(String::as_str)
                                    .filter(|s| !s.eq_ignore_ascii_case(TRASH)),
                            ) {
                                if mail
                                    .find_envelope(folder, k)
                                    .map_err(|e| e.to_string())?
                                    .is_some()
                                {
                                    return Ok(Some(folder.into()));
                                }
                            }
                            Ok(None)
                        })
                        .map_err(anyhow::Error::msg)?;
                }
            }
            DomainEvent::SentMailObserved(mut m) => {
                m.body_text.clear();
                m.attachments.clear();
                let already_cached = store.sent_header(&m.envelope.key)?.is_some();
                store.cache_sent_header(&m)?;
                if !already_cached && (!m.references.is_empty() || !m.in_reply_to.is_empty()) {
                    let parents = m
                        .in_reply_to
                        .iter()
                        .chain(&m.references)
                        .collect::<Vec<_>>();
                    if store.matters()?.iter().any(|r| {
                        r.matter.state == matter::State::Open
                            && r.matter.keys.iter().any(|k| {
                                k.kind == matter::KeyKind::Mid
                                    && parents.iter().any(|p| p.0 == k.value)
                            })
                    }) {
                        open()?.apply_sent(vec![*m]).map_err(anyhow::Error::msg)?;
                    }
                }
            }
            DomainEvent::MailJudged(data) => {
                let (m, v, old) = *data;
                let mut session = open()?;
                if store.verdict(&v.key)? != old
                    || mail
                        .find_envelope(INBOX, &v.key)?
                        .is_none_or(|e| e.at != m.envelope.at)
                {
                    return Ok(());
                }
                store.publish_judgment(&v, Some(&m))?;
                stagecoach_sync::reviews::replace(
                    store,
                    &v.key,
                    stagecoach_sync::reviews::of(&v, &m.envelope, c.event_calendar.is_some(), v.at),
                )?;
                let today =
                    stagecoach_matters::local_day(v.at, &c.timezone).map_err(anyhow::Error::msg)?;
                let owners = &cfg.classifier.as_ref().unwrap().owner_addresses;
                let outcome = session.intake(&m, &v, today, owners)?;
                let events = if let Some(destination) = &c.event_calendar {
                    stagecoach_sync::events::EventIntake::new(cal, destination, &c.timezone, false)
                        .apply(session.guard(), &set, &v, &mut Vec::new())
                        .map_err(anyhow::Error::msg)?
                } else {
                    IntakeOutcome::Applied
                };
                if outcome == IntakeOutcome::Applied && events == IntakeOutcome::Applied {
                    store.finish_matter_mail(&v.key)?;
                }
            }
            _ => unreachable!(),
        }
        Ok(())
    }
}

pub fn start(cfg: Arc<Config>, core: Arc<Core>, dav: Option<Calendula>) -> JoinSet<()> {
    let mut tasks = JoinSet::new();
    if !cfg.watch.enabled {
        return tasks;
    }
    let (tx, mut rx): (Sender, _) = mpsc::channel(32);
    let (judge, mut jobs) = mpsc::channel(32);
    let (flush, memories) = mpsc::channel(1);
    let (reconcile, passes) = mpsc::channel(1);
    let reducer = Arc::new(Reducer {
        core: core.clone(),
        cfg: cfg.clone(),
        judge,
        flush,
        reconcile,
    });
    tasks.spawn(async move {
        while let Some((event, ack)) = rx.recv().await {
            let r = reducer.clone();
            let ok = matches!(spawn_blocking(move || r.reduce(event)).await, Ok(Ok(())));
            if !ok {
                eprintln!("watch: event deferred")
            }
            let _ = ack.send(ok);
        }
    });
    let (c, s, t) = (cfg.clone(), core.clone(), tx.clone());
    tasks.spawn(async move {
        while let Some(m) = jobs.recv().await {
            let (c, s) = (c.clone(), s.clone());
            match spawn_blocking(move || classify(&c, s.store(), *m)).await {
                Ok(Ok(Some(event))) => {
                    let _ = emit(&t, event).await;
                }
                Ok(Ok(None)) => {}
                _ => eprintln!("watch: judgment deferred to reconciliation"),
            }
        }
    });
    for (mut queue, full) in [(memories, false), (passes, true)] {
        let (c, s) = (cfg.clone(), core.clone());
        tasks.spawn(async move {
            while queue.recv().await.is_some() {
                let (c, s) = (c.clone(), s.clone());
                if !matches!(
                    spawn_blocking(move || if full {
                        crate::configured_sync(&c, s.store(), false).exit_code() == 0
                    } else {
                        stagecoach_matters::live::flush_memories(s.store(), &c.mem).is_ok()
                    })
                    .await,
                    Ok(true)
                ) {
                    eprintln!("watch: background work failed")
                }
            }
        });
    }
    if cfg.imap.is_some() {
        for sent in [false, true] {
            tasks.spawn(
                imap::MailFeeder {
                    cfg: cfg.clone(),
                    core: core.clone(),
                    tx: tx.clone(),
                    sent,
                }
                .run(),
            );
        }
    }
    if let Some(dav) = dav {
        for list in dav::watched_lists(&cfg) {
            tasks.spawn(dav::run(dav.clone(), list, core.clone(), tx.clone()));
        }
    }
    tasks.spawn(async move {
        loop {
            tokio::time::sleep(Duration::from_secs(cfg.watch.reconcile_seconds)).await;
            if emit(&tx, DomainEvent::ReconcileRequested).await.is_err() {
                break;
            }
        }
    });
    tasks
}

#[cfg(test)]
mod tests;
