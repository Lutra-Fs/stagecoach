//! A bounded classifier pool accepts arrivals. The serial reducer acknowledges durable events.
mod dav;
mod imap;
use crate::config::Config;
use anyhow::{ensure, Context, Result};
use serde::{Deserialize, Serialize};
use stagecoach_caldav::CalDavClient;
use stagecoach_journal::{MoveError, Mover};
use stagecoach_mcp::core::Core;
use stagecoach_sync::{reviews, rules};
use stagecoach_types::{calendar::Event, *};
use std::{sync::Arc, time::Duration};
use tokio::{
    sync::{mpsc, oneshot},
    task::{spawn_blocking, JoinSet},
};

use stagecoach_types::secret::read_secret as secret;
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
    MailFlagsChanged(MailKey),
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
pub fn prepare(cfg: Arc<Config>) -> Result<Option<CalDavClient>> {
    if !cfg.watch.enabled {
        return Ok(None);
    }
    cfg.authorize_sync(false).map_err(anyhow::Error::msg)?;
    ensure!(
        cfg.watch.reconcile_seconds > 0
            && (1..=256).contains(&cfg.watch.classify_concurrency)
            && (cfg.mail.is_some() || (cfg.matters.enabled && cfg.calendar.is_some())),
        "invalid watch configuration"
    );
    if let Some(i) = &cfg.mail {
        secret(&i.secret_file)?;
        i.validate().map_err(anyhow::Error::msg)?;
    }
    if let Some(c) = &cfg.calendar {
        stagecoach_caldav::dav::read_secret(&c.secret_file).map_err(anyhow::Error::msg)?;
        let client = CalDavClient::new(c.backend()).map_err(anyhow::Error::msg)?;
        return Ok(Some(client));
    }
    Ok(None)
}
struct Reducer {
    core: Arc<Core>,
    cfg: Arc<Config>,
    mail_only: Option<stagecoach_mail::MailClient>,
    flush: mpsc::Sender<()>,
    reconcile: mpsc::Sender<()>,
}
fn archive(store: &dyn Store, mail: &dyn MailBackend, keys: Vec<MailKey>) -> Result<()> {
    let (id, label) = stagecoach_sync::change_set::new("Reminder completed", now());
    let mover = Mover::new(mail, store, Vec::<String>::new()).with_set(Some(&id), Some(&label));
    for key in keys {
        if store.is_hands_off(&key)?
            || reviews::pending(store)?.contains(&key)
            || mail.find_envelope(INBOX, &key)?.is_none_or(|e| e.flagged)
        {
            continue;
        }
        mover.move_authorized(&key, INBOX, ARCHIVE, "watch", &mut || {
            authorize_filing(store, mail, &key, false)
        })?;
    }
    Ok(())
}
// Called under the mover's operation lock, immediately before recording intent.
fn authorize_filing(
    store: &dyn Store,
    mail: &dyn MailBackend,
    key: &MailKey,
    require_seen: bool,
) -> Result<Location, MoveError> {
    let env = mail
        .find_envelope(INBOX, key)?
        .filter(|e| {
            !e.flagged && e.key == *key && e.at.folder == INBOX && (!require_seen || e.seen)
        })
        .ok_or_else(|| BackendError::Other("mail changed".into()))?;
    if store.is_hands_off(key)? || reviews::pending(store)?.contains(key) {
        return Err(BackendError::Other("protected mail".into()).into());
    }
    Ok(env.at)
}

fn auto_move(
    cfg: &Config,
    store: &dyn Store,
    mail: &dyn MailBackend,
    envelope: &Envelope,
    v: &Verdict,
    event_review: bool,
) -> Result<()> {
    let decision = rules::decide(rules::Input {
        flagged: envelope.flagged,
        hands_off: store.is_hands_off(&v.key)?,
        seen: envelope.seen,
        event_review,
        verdict: Some(&v.body),
        score: stagecoach_sync::run::stored_score(
            Some(v),
            cfg.scorer.is_some() || cfg.decider.is_some(),
        ),
        auto_move: &cfg.auto_move,
    });
    if let Decision::Move { to } = decision {
        let (id, label) = stagecoach_sync::change_set::new("Watch auto-move", now());
        let mover = Mover::new(mail, store, cfg.folders.clone()).with_set(Some(&id), Some(&label));
        let result = mover.move_authorized(&v.key, INBOX, &to, "watch", &mut || {
            if store.verdict(&v.key)?.as_ref() != Some(v) {
                return Err(BackendError::Other("judgment changed".into()).into());
            }
            authorize_filing(store, mail, &v.key, cfg.auto_move.require_seen)
        });
        match result {
            Ok(outcome) if outcome.state == MoveState::Executed => (),
            Ok(_) => eprintln!("watch: auto-move incomplete, check move receipts"),
            Err(err) => {
                let category = match err {
                    MoveError::Store(_) => "storage or lock",
                    MoveError::Backend(BackendError::Service(_)) => "mail service",
                    MoveError::Backend(_) => "mail conflict or protection",
                };
                eprintln!("watch: auto-move deferred for one message ({category})");
            }
        }
    }
    Ok(())
}

fn now() -> i64 {
    chrono::Utc::now().timestamp()
}
/// One judge and scorer for the whole watcher. The policy is read, hashed and validated a
/// single time and the HTTP connection pools stay open between mails; a policy edit on disk
/// takes effect at the next start, like every other setting.
struct Classifier {
    judge: Box<dyn Judge + Send + Sync>,
    scorer: Box<dyn Scorer + Send + Sync>,
}
impl Classifier {
    fn new(cfg: &Config) -> Result<Self> {
        let judge = cfg
            .judge()
            .map_err(anyhow::Error::msg)?
            .context("no judge")?;
        Ok(Self {
            judge,
            scorer: cfg.scorer(),
        })
    }
}
fn classify(c: &Classifier, store: &dyn Store, m: Message) -> Result<Option<DomainEvent>> {
    let judge = c.judge.as_ref();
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
            if let Score::Ok(s) = c.scorer.score(&m) {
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
/// Whether publishing this verdict must go through the calendar: a step the person owes or
/// waits for becomes a to-do, an event candidate may be written, a known matter claims the
/// mail by thread or business key, or Stagecoach created a to-do from this mail or one of its
/// parents that no record has adopted yet. Anything else — promotions, newsletters, notices
/// — is published and filed without one calendar call.
fn needs_calendar(
    store: &dyn Store,
    m: &Message,
    v: &Verdict,
    event_calendar: bool,
) -> Result<bool> {
    let VerdictBody::Judged { kind, events, .. } = &v.body else {
        return Ok(false);
    };
    if matches!(kind, Kind::UserAction | Kind::Waiting) || (event_calendar && !events.is_empty()) {
        return Ok(true);
    }
    if !store
        .matters_with_keys(&stagecoach_matters::keys(m, v))?
        .is_empty()
    {
        return Ok(true);
    }
    let identities: Vec<String> = std::iter::once(&m.envelope.key)
        .chain(&m.in_reply_to)
        .chain(&m.references)
        .flat_map(|key| {
            let mid = key.0.trim_matches(['<', '>']);
            [
                format!("stagecoach-mail-{mid}"),
                format!("stagecoach-matter-{mid}"),
            ]
        })
        .collect();
    Ok(store.has_verified_todo_create(&identities)?)
}
impl Reducer {
    fn reduce(&self, event: DomainEvent) -> Result<()> {
        match event {
            DomainEvent::ReconcileRequested => {
                let _ = self.reconcile.try_send(());
            }
            event if self.mail_only.is_some() => {
                self.apply(event, self.mail_only.as_ref().unwrap(), None)?
            }
            event => {
                self.core
                    .with_backends(|mail, cal| {
                        self.apply(event, mail, Some(cal))
                            .map_err(|e| e.to_string())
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
        cal: Option<&dyn calendar::CalendarBackend>,
    ) -> Result<()> {
        use stagecoach_matters::live::*;
        let store = self.core.store();
        let cfg = &self.cfg;
        let c = cfg.calendar.as_ref();
        let destination = c.and_then(|c| c.event_calendar.as_deref());
        let (set, _) = stagecoach_sync::change_set::new("Watch", now());
        let open = || {
            let c = c.context("missing matter calendar")?;
            let scope = ListScope {
                action: c.todo_list.as_deref().context("missing action list")?,
                waiting: c.waiting_list.as_deref().context("missing waiting list")?,
                groups: &cfg.matters.groups,
            };
            Session::open(cal.context("missing calendar")?, store, scope, &set, false)
                .map_err(anyhow::Error::msg)
        };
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
                if !store.matters_for_todo(&uid)?.is_empty() {
                    open()?;
                }
            }
            DomainEvent::MailFlagsChanged(key) => {
                if let Some(v) = store
                    .verdict(&key)?
                    .filter(|v| matches!(v.body, VerdictBody::Judged { .. }))
                {
                    if let Some(env) = mail.find_envelope(INBOX, &key)? {
                        auto_move(
                            cfg,
                            store,
                            mail,
                            &env,
                            &v,
                            reviews::pending(store)?.contains(&key),
                        )?;
                    }
                }
            }
            DomainEvent::MailMovedOrDeleted(key) => {
                if !cfg.matters.enabled {
                    return Ok(());
                }
                if store.matter_for_mail(&key)?.is_some() {
                    open()?
                        .reconcile_mail_locations_for(&key, |k| {
                            let checked: Vec<_> = [INBOX, ARCHIVE]
                                .into_iter()
                                .chain(
                                    cfg.folders
                                        .iter()
                                        .map(String::as_str)
                                        .filter(|s| !mail.is_trash(s)),
                                )
                                .collect();
                            for &folder in &checked {
                                if mail
                                    .find_envelope(folder, k)
                                    .map_err(|e| e.to_string())?
                                    .is_some()
                                {
                                    return Ok(Some(folder.into()));
                                }
                            }
                            other_folder(mail, k, &checked).map(|at| at.map(|l| l.folder))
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
                        .map(|parent| stagecoach_matters::MatterKey {
                            kind: stagecoach_matters::KeyKind::Mid,
                            value: parent.0.clone(),
                        })
                        .collect::<Vec<_>>();
                    if store
                        .matters_with_keys(&parents)?
                        .iter()
                        .any(|(_, state)| *state == matter::State::Open)
                    {
                        open()?.apply_sent(vec![*m]).map_err(anyhow::Error::msg)?;
                    }
                }
            }
            DomainEvent::MailJudged(data) => {
                let (m, v, old) = *data;
                // Another writer published this mail, or it left the Inbox: nothing to publish.
                let current = |store: &dyn Store| -> Result<bool> {
                    Ok(store.verdict(&v.key)? == old
                        && mail
                            .find_envelope(INBOX, &v.key)?
                            .is_some_and(|e| e.at == m.envelope.at))
                };
                let lock = OpLockGuard::acquire(store).map_err(anyhow::Error::msg)?;
                if !current(&*lock)? {
                    return Ok(());
                }
                if !cfg.matters.enabled || !needs_calendar(&*lock, &m, &v, destination.is_some())? {
                    // No pending matter input: nothing will read it. No calendar: no census.
                    let events = destination.filter(
                        |_| matches!(&v.body,VerdictBody::Judged{events,..} if !events.is_empty()),
                    );
                    store.publish_judgment(&v, events.map(|_| &m))?;
                    let fresh = reviews::of(&v, &m.envelope, events.is_some(), v.at);
                    let review = !fresh.is_empty();
                    reviews::replace(store, &v.key, fresh)?;
                    if let Some(destination) = events {
                        let mut intake = stagecoach_sync::events::EventIntake::new(
                            cal.context("missing calendar")?,
                            destination,
                            &c.context("missing event calendar")?.timezone,
                            false,
                        );
                        if intake
                            .apply(&lock, &set, &v, &mut vec![])
                            .map_err(anyhow::Error::msg)?
                            != IntakeOutcome::Applied
                        {
                            return Ok(());
                        }
                        store.finish_matter_mail(&v.key)?;
                    }
                    drop(lock);
                    return auto_move(cfg, store, mail, &m.envelope, &v, review);
                }
                drop(lock);
                let c = c.context("missing matter calendar")?;
                let cal = cal.context("missing calendar")?;
                let mut session = open()?;
                if !current(&**session.guard())? {
                    return Ok(());
                }
                store.publish_judgment(&v, Some(&m))?;
                let fresh = reviews::of(&v, &m.envelope, c.event_calendar.is_some(), v.at);
                let event_review = !fresh.is_empty();
                reviews::replace(store, &v.key, fresh)?;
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
                    // Mover acquires the same non-reentrant operation lock.
                    drop(session);
                    auto_move(cfg, store, mail, &m.envelope, &v, event_review)?;
                }
            }
            _ => unreachable!(),
        }
        Ok(())
    }
}

async fn classifier_pool(
    config: Arc<Config>,
    core: Arc<Core>,
    events: Sender,
    mut jobs: mpsc::Receiver<Box<Message>>,
    mut classifier: Option<Arc<Classifier>>,
) {
    let mut workers = JoinSet::new();

    while let Some(m) = jobs.recv().await {
        while workers.len() >= config.watch.classify_concurrency {
            workers.join_next().await;
        }
        if classifier.is_none() {
            let cfg = config.clone();
            match spawn_blocking(move || Classifier::new(&cfg)).await {
                Ok(Ok(ready)) => classifier = Some(Arc::new(ready)),
                _ => {
                    eprintln!("watch: judgment deferred to reconciliation (configuration)");
                    continue;
                }
            }
        }
        let (ready, core, tx) = (
            classifier.as_ref().unwrap().clone(),
            core.clone(),
            events.clone(),
        );
        workers.spawn(async move {
            let category = match spawn_blocking(move || classify(&ready, core.store(), *m)).await {
                Ok(Ok(Some(event))) => {
                    let _ = emit(&tx, event).await;
                    return;
                }
                Ok(Ok(None)) => return,
                Ok(Err(error)) => match error.downcast_ref::<JudgeError>() {
                    Some(JudgeError::Configuration(_)) => "configuration",
                    Some(JudgeError::Service(_)) => "classifier service",
                    Some(JudgeError::Mail(_)) => "model response or context limit",
                    None => "storage",
                },
                Err(_) => "worker stopped",
            };
            eprintln!("watch: judgment deferred to reconciliation ({category})");
        });
    }
    while workers.join_next().await.is_some() {}
}

pub fn start(cfg: Arc<Config>, core: Arc<Core>, dav: Option<CalDavClient>) -> JoinSet<()> {
    let mut tasks = JoinSet::new();
    if !cfg.watch.enabled {
        return tasks;
    }
    let (tx, mut rx): (Sender, _) = mpsc::channel(32);
    let (judge, jobs) = mpsc::channel::<Box<Message>>(32);
    let (flush, memories) = mpsc::channel(1);
    let (reconcile, passes) = mpsc::channel(1);
    let reducer = Arc::new(Reducer {
        core: core.clone(),
        cfg: cfg.clone(),
        mail_only: cfg
            .calendar
            .is_none()
            .then(|| stagecoach_mail::MailClient::new(cfg.backend())),
        flush,
        reconcile,
    });
    tasks.spawn(async move {
        while let Some((event, ack)) = rx.recv().await {
            let r = reducer.clone();
            let result = spawn_blocking(move || r.reduce(event)).await;
            match &result {
                Ok(Ok(())) => (),
                Ok(Err(_)) => eprintln!("watch: event deferred by reducer"),
                Err(_) => eprintln!("watch: event worker stopped before acknowledgement"),
            }
            let _ = ack.send(matches!(result, Ok(Ok(()))));
        }
    });
    tasks.spawn(classifier_pool(
        cfg.clone(),
        core.clone(),
        tx.clone(),
        jobs,
        None,
    ));
    for (mut queue, full) in [(memories, false), (passes, true)] {
        let (c, s, shared) = (cfg.clone(), core.clone(), dav.clone());
        tasks.spawn(async move {
            while queue.recv().await.is_some() {
                let (c, s, shared) = (c.clone(), s.clone(), shared.clone());
                if !matches!(
                    spawn_blocking(move || if full {
                        crate::sync::reconcile(&c, s.store(), false, false, shared.as_ref())
                            .exit_code()
                            == 0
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
    if cfg.mail.is_some() {
        for sent in [false, true]
            .into_iter()
            .filter(|sent| !*sent || cfg.matters.enabled)
        {
            tasks.spawn(
                imap::MailFeeder {
                    cfg: cfg.clone(),
                    core: core.clone(),
                    tx: tx.clone(),
                    judge: judge.clone(),
                    sent,
                }
                .run(),
            );
        }
    }
    if let Some(dav) = dav.filter(|_| cfg.matters.enabled) {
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
