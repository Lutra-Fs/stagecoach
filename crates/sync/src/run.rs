use serde::Serialize;
use std::collections::HashMap;
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use crate::{rules, select, time};
use stagecoach_types::*;

/// Failures during automatic-move authorization or execution.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ActError {
    Service(String),
    Rejected(String),
}

impl From<BackendError> for ActError {
    fn from(error: BackendError) -> Self {
        match error {
            BackendError::Service(message) => Self::Service(message),
            other => Self::Rejected(other.to_string()),
        }
    }
}

impl From<anyhow_free::StoreError> for ActError {
    fn from(error: anyhow_free::StoreError) -> Self {
        Self::Service(error.to_string())
    }
}

impl From<stagecoach_journal::MoveError> for ActError {
    fn from(error: stagecoach_journal::MoveError) -> Self {
        match error {
            stagecoach_journal::MoveError::Backend(error) => error.into(),
            stagecoach_journal::MoveError::Store(error) => error.into(),
        }
    }
}

pub struct Deps<'a> {
    pub mail: &'a dyn MailBackend,
    pub store: &'a dyn Store,
    pub judge: &'a dyn Judge,
    pub scorer: &'a dyn Scorer,
    pub notify: &'a dyn Notify,
    pub mover: stagecoach_journal::Mover<'a>,
}

pub struct Config {
    pub matters_enabled: bool,
    /// When known at classification time, reduce dry-run mail to its threading
    /// headers and quotation evidence for the subsequent matter pass.
    pub preview_owner_addresses: Option<Vec<String>>,
    pub events_enabled: bool,
    pub now: i64,
    pub batch_cap: usize,
    /// Must match scorer configuration; defaults to enabled to fail closed.
    /// Planning uses this flag without invoking the scorer.
    pub scorer_enabled: bool,
    pub inbox_limit: usize,
    pub auto_move: AutoMove,
    pub failure_ratio: f64,
    pub failure_min_attempts: usize,
    pub oldest_unjudged_hours: u64,
    /// When false (default), already-judged mail keeps its verdict across policy
    /// changes instead of re-entering the classification queue automatically.
    pub rejudge: bool,
}

pub const DEFAULT_BATCH_CAP: usize = 100;

impl Default for Config {
    fn default() -> Self {
        Self {
            matters_enabled: false,
            preview_owner_addresses: None,
            events_enabled: false,
            now: SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_secs() as i64,
            batch_cap: DEFAULT_BATCH_CAP,
            scorer_enabled: true,
            inbox_limit: usize::MAX,
            auto_move: AutoMove::default(),
            failure_ratio: 0.5,
            failure_min_attempts: 4,
            oldest_unjudged_hours: 48,
            rejudge: false,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct PlanLine {
    pub key: MailKey,
    pub from: String,
    pub decision: Decision,
    pub sender: String,
    pub subject: String,
    pub verdict: Option<VerdictBody>,
    pub score: Option<Score>,
}

#[derive(Debug, Default, Serialize)]
pub struct Timing {
    pub count: usize,
    pub total_ms: f64,
}
impl Timing {
    pub fn record(&mut self, start: Instant) {
        let elapsed_ms = start.elapsed().as_secs_f64() * 1000.0;
        self.count += 1;
        self.total_ms += elapsed_ms;
    }
}
#[derive(Debug, Default, Serialize)]
pub struct Timings {
    pub census: Timing,
    pub reconcile: Timing,
    pub read: Timing,
    pub judge: Timing,
    pub score: Timing,
    pub planning: Timing,
    pub act: Timing,
    pub total_ms: f64,
}

/// Last classification outcome observed during this run.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub enum ClassifierObservation {
    #[default]
    Skipped,
    Responded,
    ConfigurationError,
    Outage,
}

#[derive(Debug, Default)]
pub struct Report {
    /// Present only after a complete Inbox census in a matter-enabled run.
    pub matter_inbox: Option<std::collections::HashSet<MailKey>>,
    pub matter_folders: Vec<String>,
    pub matter_plan: Vec<String>,
    pub matter_set: Option<String>,
    pub event_set: Option<String>,
    pub mail_set: Option<String>,
    pub preview_mails: Vec<(Message, Verdict)>,
    pub preview_quotes_owner: HashMap<MailKey, bool>,
    pub timings: Timings,
    /// Number of envelopes in this run's census (not the seen flag).
    pub seen: usize,
    pub attempts: usize,
    pub judged: usize,
    /// Mail failures encountered in this run, including a Judge-returned Unjudgeable.
    pub unjudgeable: usize,
    pub service_failure: Option<String>,
    pub classifier: ClassifierObservation,
    pub consecutive_service_failures: u64,
    pub deferred_todo_creates: usize,
    pub planned_moves: usize,
    pub executed: usize,
    /// Kept for report schema stability; automatic moves are no longer deferred for set capacity.
    pub deferred_moves: usize,
    /// Failed or unverified moves.
    pub failed: usize,
    pub failures: usize,
    pub plan: Vec<PlanLine>,
    pub errors: Vec<String>,
    pub alerts: Vec<(String, String)>,
}

impl Report {
    pub fn classifier_warning(&self) -> bool {
        self.classifier == ClassifierObservation::Outage
            && !self.consecutive_service_failures.is_multiple_of(3)
    }

    pub fn warnings(&self) -> Vec<String> {
        let mut warnings = Vec::new();
        if self.deferred_todo_creates > 0 {
            warnings.push(format!(
                "To-do creations deferred until the next calendar census: {}",
                self.deferred_todo_creates
            ));
        }
        if self.classifier_warning() {
            warnings.push(format!(
                "Classifier unavailable for {} consecutive runs. Sync will retry.",
                self.consecutive_service_failures
            ));
        }
        warnings
    }

    pub fn exit_code(&self) -> i32 {
        let warning_only = self.classifier_warning();
        i32::from(
            (self.service_failure.is_some() && !warning_only)
                || (self.judged == 0 && self.failures > usize::from(warning_only))
                || self.failed > 0
                || !self.errors.is_empty(),
        )
    }
    fn alert(&mut self, title: &str, body: String) {
        self.alerts.push((title.into(), body));
    }
    fn service(&mut self, error: String) {
        self.failures += 1;
        self.service_failure = Some(error.clone());
        self.alert("Sync service failure", error);
    }
}

/// Dry runs may call read-only services but never persist verdicts, move mail,
/// or send notifications. Their verdicts and alerts live only in the report.
pub fn sync(deps: Deps<'_>, cfg: &Config, dry_run: bool) -> Report {
    let start = Instant::now();
    let (set_id, label) = crate::change_set::new("Automatic sorting", cfg.now);
    let deps = Deps {
        mover: deps.mover.with_set(Some(&set_id), Some(&label)),
        ..deps
    };
    let mut report = Report::default();
    if cfg.matters_enabled {
        report.matter_set = Some(format!("matters-{set_id}"));
    }
    if cfg.events_enabled {
        report.event_set = Some(format!("events-{set_id}"));
    }
    if cfg.matters_enabled || cfg.events_enabled {
        report.mail_set = Some(set_id.clone());
    }
    if let Err(error) = pass(&deps, cfg, dry_run, &mut report) {
        report.alert("Sync failed", error.clone());
        report.errors.push(error);
    }
    if !dry_run {
        for (title, body) in &report.alerts {
            deps.notify.notify(title, body);
        }
    }
    report.timings.total_ms = start.elapsed().as_secs_f64() * 1000.0;
    report
}

enum StepScore {
    None,
    Pending,
    Ready(Score),
}

enum PersistOutcome {
    Retry(VerdictBody),
    Unjudgeable(String),
    Judged(VerdictBody),
}

struct WavePersist<'a> {
    mail: &'a Envelope,
    message: Message,
    outcome: PersistOutcome,
    score: StepScore,
}

enum WaveStep<'a> {
    ReadServiceFailure(String),
    Unreadable { mail: &'a Envelope, error: String },
    ReadFailure(String),
    JudgeConfigError(String),
    JudgeServiceError(String),
    IncompleteJudgeBatch,
    Persist(Box<WavePersist<'a>>),
}

fn verdict_applies(
    verdict: &Verdict,
    policy: &str,
    model: &str,
    rejudge: bool,
    settled: bool,
) -> bool {
    match verdict.body {
        VerdictBody::Judged { .. } => !rejudge || settled || verdict.policy == policy,
        VerdictBody::Unjudgeable { .. } => verdict.policy == policy && verdict.model == model,
    }
}

fn pass(deps: &Deps<'_>, cfg: &Config, dry_run: bool, report: &mut Report) -> Result<(), String> {
    if !cfg.failure_ratio.is_finite()
        || !(0.0..=1.0).contains(&cfg.failure_ratio)
        || !rules::valid_score_thresholds(&cfg.auto_move)
    {
        return Err(
            "invalid thresholds: use 0 <= score_low <= score_high <= 1 and failure_ratio in 0..=1"
                .into(),
        );
    }
    let start = Instant::now();
    let census = deps.mail.list(INBOX, cfg.inbox_limit);
    report.timings.census.record(start);
    let inbox = match census {
        Ok(mails) => mails,
        Err(e) => {
            report.service(e.to_string());
            return Ok(());
        }
    };
    // A duplicate durable key must not cause duplicate classification or moves.
    let mut keys = std::collections::HashSet::new();
    let inbox: Vec<_> = inbox
        .into_iter()
        .filter(|m| keys.insert(m.key.clone()))
        .collect();
    // Mail with an event candidate waiting for review is never filed automatically.
    let mut reviewed = crate::reviews::pending(deps.store).map_err(|e| e.to_string())?;
    // Only a complete census may settle a review: mail it no longer lists left Inbox.
    if !dry_run && cfg.inbox_limit == usize::MAX && !reviewed.is_empty() {
        let guard = OpLockGuard::acquire(deps.store).map_err(|e| e.to_string())?;
        if crate::reviews::forget_absent(&*guard, |key| keys.contains(key))
            .map_err(|e| e.to_string())?
            > 0
        {
            reviewed = crate::reviews::pending(&*guard).map_err(|e| e.to_string())?;
        }
    }
    if (report.matter_set.is_some() || report.event_set.is_some()) && cfg.inbox_limit == usize::MAX
    {
        report.matter_inbox = Some(keys);
    }
    report.seen = inbox.len();
    let policy = deps.judge.policy_hash();
    let model = deps.judge.model();
    let inbox_keys: Vec<MailKey> = inbox.iter().map(|m| m.key.clone()).collect();
    let mut verdicts = deps
        .store
        .verdicts(&inbox_keys)
        .map_err(|e| e.to_string())?;
    let mut hands_off_set: Option<std::collections::HashSet<MailKey>> = None;
    let mut settled_keys = std::collections::HashSet::new();
    if cfg.rejudge {
        for record in deps.store.matters().map_err(|e| e.to_string())? {
            if record.matter.state != stagecoach_types::matter::State::Open {
                for linked in record.matter.mails {
                    settled_keys.insert(linked.key);
                }
            }
        }
        let loaded = deps
            .store
            .hands_off_keys(&inbox_keys)
            .map_err(|e| e.to_string())?;
        settled_keys.extend(loaded.iter().cloned());
        hands_off_set = Some(loaded);
    }
    let candidates: Vec<_> = inbox
        .iter()
        .map(|mail| {
            let verdict = verdicts.get(&mail.key).filter(|v| {
                verdict_applies(
                    v,
                    &policy,
                    &model,
                    cfg.rejudge,
                    settled_keys.contains(&mail.key),
                )
            });
            select::Candidate { mail, verdict }
        })
        .collect();
    let mut picked: Vec<_> = select::pick(&candidates, cfg.batch_cap, cfg.now)
        .iter()
        .map(|c| c.mail.clone())
        .collect();
    // Classification retains its fairness reservation. Score-only retries use
    // remaining slots, in newest-first census order, without reclassifying.
    let mut score_retries = Vec::new();
    for candidate in candidates.iter().filter(|c| {
        cfg.scorer_enabled
            && c.verdict
                .is_some_and(|v| v.score.is_none() && matches!(v.body, VerdictBody::Judged { .. }))
    }) {
        if score_retries.len() == cfg.batch_cap.saturating_sub(picked.len()) {
            break;
        }
        let hands_off = match hands_off_set.as_ref() {
            Some(set) => set.contains(&candidate.mail.key),
            None => {
                let loaded = deps
                    .store
                    .hands_off_keys(&inbox_keys)
                    .map_err(|e| e.to_string())?;
                let is_set = loaded.contains(&candidate.mail.key);
                hands_off_set = Some(loaded);
                is_set
            }
        };
        if matches!(
            rules::decide(rules::Input {
                flagged: candidate.mail.flagged,
                hands_off,
                event_review: reviewed.contains(&candidate.mail.key),
                seen: candidate.mail.seen,
                verdict: candidate.verdict.map(|v| &v.body),
                score: Score::Disabled,
                auto_move: &cfg.auto_move,
            }),
            Decision::Move { .. }
        ) {
            score_retries.push(candidate.mail.clone());
        }
    }
    let retry_keys: std::collections::HashSet<_> =
        score_retries.iter().map(|m| m.key.clone()).collect();
    picked.extend(score_retries);
    let mut facts = HashMap::new();
    for wave in picked.chunks(16) {
        let locations: Vec<_> = wave.iter().map(|e| e.at.clone()).collect();
        let start = Instant::now();
        let reads = deps.mail.read_batch(&locations);
        report.timings.read.total_ms += start.elapsed().as_secs_f64() * 1000.;
        report.timings.read.count += reads.len();
        if reads.len() != wave.len() {
            return Err("incomplete mail read batch".into());
        }
        let reads: Vec<_> = wave
            .iter()
            .zip(reads)
            .map(|(e, r)| r.and_then(|m| verify_identity(e, m)))
            .collect();
        let messages: Vec<_> = wave
            .iter()
            .zip(&reads)
            .take_while(|(_, r)| !matches!(r, Err(BackendError::Service(_))))
            .filter(|(e, _)| !retry_keys.contains(&e.key))
            .filter_map(|(_, r)| r.as_ref().ok())
            .collect();
        let results = if messages.is_empty() {
            Vec::new()
        } else {
            let examples = deps
                .store
                .recent_corrections(CORRECTION_EXAMPLE_LIMIT)
                .map_err(|e| e.to_string())?;
            let items: Vec<_> = messages.iter().map(|m| (*m, examples.as_slice())).collect();
            let start = Instant::now();
            let results = deps.judge.judge_batch(&items);
            report.timings.judge.total_ms += start.elapsed().as_secs_f64() * 1000.;
            results
        };
        let mut results = results.into_iter();
        let mut steps = Vec::with_capacity(wave.len());
        for (mail, read) in wave.iter().zip(reads) {
            let message = match read {
                Ok(message) => message,
                Err(BackendError::Service(e)) => {
                    steps.push(WaveStep::ReadServiceFailure(e));
                    break;
                }
                // Mail the backend cannot read is unjudgeable, like mail the classifier
                // rejects: recorded with the same backoff, never an error retried every run.
                // A score retry keeps its judged verdict and stays loud.
                Err(BackendError::Unreadable(error)) if !retry_keys.contains(&mail.key) => {
                    steps.push(WaveStep::Unreadable { mail, error });
                    continue;
                }
                Err(e) => {
                    steps.push(WaveStep::ReadFailure(e.to_string()));
                    continue;
                }
            };
            let (outcome, score) = if retry_keys.contains(&mail.key) {
                let body = verdicts[&mail.key].body.clone();
                let score = if cfg.scorer_enabled && matches!(body, VerdictBody::Judged { .. }) {
                    StepScore::Pending
                } else {
                    StepScore::None
                };
                (PersistOutcome::Retry(body), score)
            } else {
                match results.next() {
                    None => {
                        steps.push(WaveStep::IncompleteJudgeBatch);
                        break;
                    }
                    Some(Err(JudgeError::Configuration(e))) => {
                        steps.push(WaveStep::JudgeConfigError(e));
                        break;
                    }
                    Some(Err(JudgeError::Service(e))) => {
                        steps.push(WaveStep::JudgeServiceError(e));
                        break;
                    }
                    Some(Err(JudgeError::Mail(error)))
                    | Some(Ok((VerdictBody::Unjudgeable { error, .. }, _))) => {
                        (PersistOutcome::Unjudgeable(error), StepScore::None)
                    }
                    Some(Ok((body, calibration))) => {
                        let score = if cfg.scorer_enabled {
                            match calibration {
                                Some(value) => StepScore::Ready(Score::Ok(value)),
                                None => StepScore::Pending,
                            }
                        } else {
                            StepScore::None
                        };
                        (PersistOutcome::Judged(body), score)
                    }
                }
            };
            steps.push(WaveStep::Persist(Box::new(WavePersist {
                mail,
                message,
                outcome,
                score,
            })));
        }
        let to_score: Vec<_> = steps
            .iter()
            .filter_map(|step| match step {
                WaveStep::Persist(persist) if matches!(persist.score, StepScore::Pending) => {
                    Some(&persist.message)
                }
                _ => None,
            })
            .collect();
        if !to_score.is_empty() {
            let start = Instant::now();
            let scores = deps.scorer.score_batch(&to_score);
            report.timings.score.total_ms += start.elapsed().as_secs_f64() * 1000.;
            if scores.len() != to_score.len() {
                return Err("incomplete score batch".into());
            }
            let mut scores = scores.into_iter();
            for step in &mut steps {
                if let WaveStep::Persist(persist) = step {
                    if matches!(persist.score, StepScore::Pending) {
                        persist.score =
                            StepScore::Ready(scores.next().ok_or("incomplete score batch")?);
                    }
                }
            }
        }
        struct PreparedWaveItem<'a> {
            mail: &'a Envelope,
            envelope: Envelope,
            unread: bool,
            expected_verdict: Option<Verdict>,
            verdict: Verdict,
            retry: bool,
            message: Option<Message>,
            enqueue: bool,
            fresh: Vec<stagecoach_types::mail_event::EventReview>,
        }
        enum WaveStop {
            ReadServiceFailure(String),
            IncompleteJudgeBatch,
            JudgeConfigError(String),
            JudgeServiceError(String),
        }
        let mut prepared = Vec::with_capacity(steps.len());
        let mut wave_stop = None;
        for step in steps {
            let (mail, message, outcome, step_score) = match step {
                WaveStep::ReadServiceFailure(e) => {
                    wave_stop = Some(WaveStop::ReadServiceFailure(e));
                    break;
                }
                WaveStep::Unreadable { mail, error } => {
                    report.attempts += 1;
                    report.failures += 1;
                    report.unjudgeable += 1;
                    let previous = verdicts
                        .get(&mail.key)
                        .filter(|v| v.policy == policy && v.model == model);
                    let verdict = Verdict {
                        score: None,
                        key: mail.key.clone(),
                        body: unjudgeable(error, previous.map(|v| &v.body), cfg.now, true),
                        model: model.clone(),
                        policy: policy.clone(),
                        at: cfg.now,
                    };
                    prepared.push(PreparedWaveItem {
                        mail,
                        envelope: mail.clone(),
                        // Attachments were never seen: treat them as unread.
                        unread: true,
                        expected_verdict: verdicts.get(&mail.key).cloned(),
                        verdict,
                        retry: false,
                        message: None,
                        enqueue: false,
                        fresh: Vec::new(),
                    });
                    continue;
                }
                WaveStep::ReadFailure(e) => {
                    report.failures += 1;
                    report.errors.push(e);
                    continue;
                }
                WaveStep::IncompleteJudgeBatch => {
                    wave_stop = Some(WaveStop::IncompleteJudgeBatch);
                    break;
                }
                WaveStep::JudgeConfigError(e) => {
                    wave_stop = Some(WaveStop::JudgeConfigError(e));
                    break;
                }
                WaveStep::JudgeServiceError(e) => {
                    wave_stop = Some(WaveStop::JudgeServiceError(e));
                    break;
                }
                WaveStep::Persist(persist) => (
                    persist.mail,
                    persist.message,
                    persist.outcome,
                    persist.score,
                ),
            };
            let (retry, mut body) = match outcome {
                PersistOutcome::Retry(body) => (true, body),
                PersistOutcome::Unjudgeable(error) => {
                    report.attempts += 1;
                    report.timings.judge.count += 1;
                    report.failures += 1;
                    report.classifier = ClassifierObservation::Responded;
                    report.unjudgeable += 1;
                    let previous = verdicts
                        .get(&mail.key)
                        .filter(|v| v.policy == policy && v.model == model);
                    (
                        false,
                        unjudgeable(error, previous.map(|v| &v.body), cfg.now, false),
                    )
                }
                PersistOutcome::Judged(body) => {
                    report.attempts += 1;
                    report.timings.judge.count += 1;
                    report.classifier = ClassifierObservation::Responded;
                    report.judged += 1;
                    (false, body)
                }
            };
            if let VerdictBody::Judged {
                attachment_unread, ..
            } = &mut body
            {
                *attachment_unread |= message.has_unread_attachments();
            }
            let score = match step_score {
                StepScore::Ready(result) => {
                    report.timings.score.count += 1;
                    match result {
                        Score::Ok(value) if value.is_finite() && (0.0..=1.0).contains(&value) => {
                            Some(value)
                        }
                        Score::Disabled => None,
                        _ => {
                            if !report
                                .alerts
                                .iter()
                                .any(|(title, _)| title == "Scorer unavailable")
                            {
                                report.alert("Scorer unavailable", "The configured scorer could not score mail; affected messages stay in Inbox. Check scorer configuration and service health.".into());
                            }
                            None
                        }
                    }
                }
                StepScore::None => None,
                StepScore::Pending => return Err("incomplete score batch".into()),
            };
            let verdict = Verdict {
                score,
                key: mail.key.clone(),
                body,
                model: if retry {
                    verdicts[&mail.key].model.clone()
                } else {
                    model.clone()
                },
                policy: policy.clone(),
                at: if retry {
                    verdicts[&mail.key].at
                } else {
                    cfg.now
                },
            };
            let enqueue = cfg.matters_enabled
                || (cfg.events_enabled
                    && matches!(&verdict.body, VerdictBody::Judged{events,..} if !events.is_empty()));
            let unread = message.has_unread_attachments();
            let envelope = message.envelope.clone();
            // A fresh verdict is asked about its own event candidates only: its predecessor's
            // questions go with it. Recorded before planning, so this run already protects the mail.
            let fresh = if retry {
                Vec::new()
            } else {
                crate::reviews::of(&verdict, mail, cfg.events_enabled, cfg.now)
            };
            prepared.push(PreparedWaveItem {
                mail,
                envelope,
                unread,
                expected_verdict: verdicts.get(&mail.key).cloned(),
                verdict,
                retry,
                message: Some(message),
                enqueue,
                fresh,
            });
        }
        if !dry_run && !prepared.is_empty() {
            // Publication must not race an authorized move or overwrite a
            // verdict published while this run was classifying the wave.
            let _guard = deps.store.lock().map_err(|e| e.to_string())?;
            let queue_inputs = report.matter_set.is_some() || report.event_set.is_some();
            let wave_items: Vec<_> = prepared
                .iter()
                .map(|item| JudgmentWaveItem {
                    expected_verdict: item.expected_verdict.as_ref(),
                    verdict: &item.verdict,
                    retry: item.retry,
                    input: (!item.retry && queue_inputs && item.enqueue)
                        .then_some(item.message.as_ref())
                        .flatten(),
                    reviews: &item.fresh,
                })
                .collect();
            let conflicts = deps
                .store
                .publish_judgment_wave(&wave_items)
                .map_err(|e| e.to_string())?;
            if !conflicts.is_empty() {
                let mut conflict_map: HashMap<usize, Option<Verdict>> =
                    conflicts.into_iter().map(|c| (c.index, c.winner)).collect();
                let mut retained = Vec::with_capacity(prepared.len() - conflict_map.len());
                for (idx, item) in prepared.into_iter().enumerate() {
                    if let Some(winner) = conflict_map.remove(&idx) {
                        if matches!(item.verdict.body, VerdictBody::Unjudgeable { .. }) {
                            report.failures -= 1;
                            report.unjudgeable -= 1;
                        }
                        // Adopt the winner and its review protection for the final plan.
                        if let Some(winner) = winner {
                            verdicts.insert(item.mail.key.clone(), winner);
                        } else {
                            verdicts.remove(&item.mail.key);
                        }
                    } else {
                        retained.push(item);
                    }
                }
                reviewed = crate::reviews::pending(deps.store).map_err(|e| e.to_string())?;
                prepared = retained;
            }
        }
        for item in prepared {
            let PreparedWaveItem {
                mail,
                envelope,
                unread,
                verdict,
                retry,
                message,
                enqueue,
                fresh,
                ..
            } = item;
            if !retry {
                if fresh.is_empty() {
                    reviewed.remove(&mail.key);
                } else {
                    reviewed.insert(mail.key.clone());
                }
            }
            if dry_run && enqueue && !retry {
                if let Some(mut preview) = message {
                    preview.attachments = Vec::new();
                    if let Some(owners) = &cfg.preview_owner_addresses {
                        let quoted = cfg.matters_enabled
                            && stagecoach_matters::quotes_owner(&preview.body_text, owners);
                        report.preview_quotes_owner.insert(mail.key.clone(), quoted);
                        preview.body_text = String::new();
                    } else if !cfg.matters_enabled {
                        preview.body_text = String::new();
                    }
                    report.preview_mails.push((preview, verdict.clone()));
                }
            }
            // Preserve a truthful review row even if a later read or judge call fails.
            let planning_start = Instant::now();
            let hands_off = deps.store.is_hands_off(&mail.key).map_err(|e| {
                report.timings.planning.record(planning_start);
                e.to_string()
            })?;
            let score = stored_score(Some(&verdict), cfg.scorer_enabled);
            let decision = decide_current(
                &envelope,
                unread,
                Some(&verdict.body),
                hands_off,
                score,
                reviewed.contains(&mail.key),
                &cfg.auto_move,
            );
            report.timings.planning.record(planning_start);
            report.planned_moves += usize::from(matches!(decision, Decision::Move { .. }));
            report.plan.push(PlanLine {
                key: mail.key.clone(),
                from: INBOX.into(),
                decision,
                sender: mail.from_addr.clone(),
                subject: mail.subject.clone(),
                verdict: Some(verdict.body.clone()),
                score: Some(score),
            });

            facts.insert(mail.key.clone(), (envelope, unread));
            verdicts.insert(mail.key.clone(), verdict);
        }
        if let Some(stop) = wave_stop {
            match stop {
                WaveStop::ReadServiceFailure(e) => {
                    report.service(e);
                    return Ok(());
                }
                WaveStop::IncompleteJudgeBatch => {
                    report.attempts += 1;
                    report.timings.judge.count += 1;
                    return Err("incomplete judgment batch".into());
                }
                WaveStop::JudgeConfigError(e) => {
                    report.attempts += 1;
                    report.timings.judge.count += 1;
                    report.classifier = ClassifierObservation::ConfigurationError;
                    report.service(e);
                    return Ok(());
                }
                WaveStop::JudgeServiceError(e) => {
                    report.attempts += 1;
                    report.timings.judge.count += 1;
                    report.classifier = ClassifierObservation::Outage;
                    if dry_run {
                        report.service(e);
                    } else {
                        report.service_failure = Some(e);
                        report.failures += 1;
                    }
                    return Ok(());
                }
            }
        }
    }
    if report.attempts >= cfg.failure_min_attempts
        && report.attempts > 0
        && report.unjudgeable as f64 / report.attempts as f64 > cfg.failure_ratio
    {
        report.alert(
            "High classification failure ratio",
            format!(
                "{} of {} attempts failed",
                report.unjudgeable, report.attempts
            ),
        );
    }
    let oldest = inbox
        .iter()
        .filter(|m| {
            !verdicts.get(&m.key).is_some_and(|v| {
                verdict_applies(
                    v,
                    &policy,
                    &model,
                    cfg.rejudge,
                    settled_keys.contains(&m.key),
                ) && match v.body {
                    VerdictBody::Judged { .. } => true,
                    // Backed-off unjudgeable mail is already tracked in `status`
                    // and should not fire the unjudged backlog alert every hour.
                    VerdictBody::Unjudgeable { retry_after, .. } => retry_after > cfg.now,
                }
            })
        })
        .filter_map(|m| time::epoch(&m.date))
        .min();
    let age_limit = cfg
        .oldest_unjudged_hours
        .saturating_mul(3600)
        .min(i64::MAX as u64) as i64;
    if let Some(oldest) = oldest.filter(|t| cfg.now.saturating_sub(*t) > age_limit) {
        report.alert(
            "Old unjudged mail",
            format!(
                "Oldest unjudged mail is {} hours old",
                cfg.now.saturating_sub(oldest) / 3600
            ),
        );
    }
    // Finish planning from envelopes and cached verdicts before mailbox mutations.
    let planning_start = Instant::now();
    let hands_off_set = match hands_off_set {
        Some(set) => set,
        None => deps.store.hands_off_keys(&inbox_keys).map_err(|e| {
            report.timings.planning.record(planning_start);
            e.to_string()
        })?,
    };
    let mut plan = Vec::with_capacity(inbox.len());
    let mut planned_moves = 0;
    let mut scores = HashMap::new();
    for mail in &inbox {
        let hands_off = hands_off_set.contains(&mail.key);
        let verdict = verdicts
            .get(&mail.key)
            .filter(|v| {
                verdict_applies(
                    v,
                    &policy,
                    &model,
                    cfg.rejudge,
                    settled_keys.contains(&mail.key),
                )
            })
            .map(|v| &v.body);
        let input = |score| rules::Input {
            flagged: mail.flagged,
            hands_off,
            event_review: reviewed.contains(&mail.key),
            seen: mail.seen,
            verdict,
            score,
            auto_move: &cfg.auto_move,
        };
        let score = stored_score(verdicts.get(&mail.key), cfg.scorer_enabled);
        let decision = if let Some((envelope, unread)) = facts.get(&mail.key) {
            decide_current(
                envelope,
                *unread,
                verdict,
                hands_off,
                score,
                reviewed.contains(&mail.key),
                &cfg.auto_move,
            )
        } else {
            rules::decide(input(score))
        };
        scores.insert(mail.key.clone(), score);
        planned_moves += usize::from(matches!(decision, Decision::Move { .. }));
        let line = PlanLine {
            key: mail.key.clone(),
            from: INBOX.into(),
            decision,
            sender: mail.from_addr.clone(),
            subject: mail.subject.clone(),
            verdict: facts
                .contains_key(&mail.key)
                .then(|| verdict.cloned())
                .flatten(),
            score: facts.contains_key(&mail.key).then_some(score),
        };
        plan.push(line);
    }
    report.plan = plan;
    report.planned_moves = planned_moves;
    report.timings.planning.record(planning_start);
    if !dry_run {
        let act_start = Instant::now();
        let mut groups: Vec<(&str, Vec<MailKey>)> = Vec::new();
        for line in &report.plan {
            let Decision::Move { to } = &line.decision else {
                continue;
            };
            if let Some((_, keys)) = groups.iter_mut().find(|(dest, _)| *dest == to.as_str()) {
                keys.push(line.key.clone());
            } else {
                groups.push((to.as_str(), vec![line.key.clone()]));
            }
        }
        for (to, keys) in groups {
            let outcomes = deps.mover.move_batch(&keys, INBOX, to, "sync", |envelope| {
                let key = &envelope.key;
                let unread = if let Some((prior, unread)) = facts.get(key) {
                    if prior.at != envelope.at {
                        return Err(BackendError::Other(
                            "mail location changed; rerun sync".into(),
                        )
                        .into());
                    }
                    *unread
                } else {
                    match verdicts.get(key) {
                        Some(Verdict {
                            key: stored,
                            body:
                                VerdictBody::Judged {
                                    attachment_unread, ..
                                },
                            ..
                        }) if stored == key => *attachment_unread,
                        _ => {
                            return Err(
                                BackendError::Other("missing matching judgment".into()).into()
                            )
                        }
                    }
                };
                let current = deps.store.verdict(key)?;
                if current.as_ref() != verdicts.get(key) {
                    return Err(BackendError::Other(
                        "verdict changed since planning; rerun sync".into(),
                    )
                    .into());
                }
                let decision = decide_current(
                    envelope,
                    unread,
                    current.as_ref().map(|v| &v.body),
                    deps.store.is_hands_off(key)?,
                    scores[key],
                    reviewed.contains(key),
                    &cfg.auto_move,
                );
                if !matches!(decision,Decision::Move{to:ref dest} if dest==to) {
                    return Err(BackendError::Other(
                        "automatic move no longer authorized; rerun sync".into(),
                    )
                    .into());
                }
                Ok(())
            });
            match outcomes {
                Ok(rows) => {
                    for (key, row) in keys.iter().zip(rows) {
                        if row.state == MoveState::Executed {
                            report.executed += 1;
                            if let Some(keys) = &mut report.matter_inbox {
                                keys.remove(key);
                            }
                        } else {
                            report.failed += 1;
                        }
                    }
                }
                Err(error) => {
                    report.failed += 1;
                    match ActError::from(error) {
                        ActError::Rejected(e) => report.errors.push(e),
                        ActError::Service(e) => {
                            report.service(e);
                            report.timings.act.record(act_start);
                            return Ok(());
                        }
                    }
                }
            }
        }
        report.timings.act.record(act_start);
        if report.failed > 0 {
            report.alert(
                "Move failed or unverified",
                format!(
                    "{} planned moves were not verified; inspect the move log",
                    report.failed
                ),
            );
        }
    }
    Ok(())
}

fn verify_identity(envelope: &Envelope, message: Message) -> Result<Message, BackendError> {
    if message.envelope.key != envelope.key || message.envelope.at != envelope.at {
        return Err(BackendError::Other(format!(
            "message identity changed while reading {}; rerun sync",
            envelope.key.0
        )));
    }
    Ok(message)
}

fn unjudgeable(
    error: String,
    previous: Option<&VerdictBody>,
    now: i64,
    unreadable: bool,
) -> VerdictBody {
    let deterministic = unreadable || error.contains("model context limit");
    let count = match previous {
        Some(VerdictBody::Unjudgeable { fail_count, .. }) => fail_count.saturating_add(1),
        _ => 1,
    };
    VerdictBody::Unjudgeable {
        error,
        fail_count: count,
        retry_after: now.saturating_add(if deterministic {
            86400 * (1_i64 << count.saturating_sub(1).min(4))
        } else {
            (1800 * (1_i64 << count.saturating_sub(1).min(6))).min(86400)
        }),
    }
}

fn decide_current(
    envelope: &Envelope,
    unread: bool,
    verdict: Option<&VerdictBody>,
    hands_off: bool,
    score: Score,
    event_review: bool,
    scope: &AutoMove,
) -> Decision {
    let mut body = verdict.cloned();
    if let Some(VerdictBody::Judged {
        attachment_unread, ..
    }) = &mut body
    {
        *attachment_unread |= unread;
    }
    rules::decide(rules::Input {
        flagged: envelope.flagged,
        hands_off,
        event_review,
        seen: envelope.seen,
        verdict: body.as_ref(),
        score,
        auto_move: scope,
    })
}

/// A configured second opinion must supply a score before mail can move.
pub fn stored_score(verdict: Option<&Verdict>, enabled: bool) -> Score {
    if !enabled {
        Score::Disabled
    } else {
        verdict
            .and_then(|v| v.score)
            .map_or(Score::Failing, Score::Ok)
    }
}
