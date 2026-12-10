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
}

pub const DEFAULT_BATCH_CAP: usize = 100;

impl Default for Config {
    fn default() -> Self {
        Self {
            matters_enabled: false,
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
    pub mail_set: Option<String>,
    pub preview_mails: Vec<(Message, Verdict)>,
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
    /// Planned moves left for the next run so this set fits the undo limit.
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
    if cfg.matters_enabled || cfg.events_enabled {
        let role = if cfg.matters_enabled {
            "matters"
        } else {
            "events"
        };
        report.matter_set = Some(format!("{role}-{set_id}"));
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
    if report.matter_set.is_some() && cfg.inbox_limit == usize::MAX {
        report.matter_inbox = Some(keys);
    }
    report.seen = inbox.len();
    let policy = deps.judge.policy_hash();
    let model = deps.judge.model();
    let mut verdicts = HashMap::new();
    for mail in &inbox {
        if let Some(v) = deps.store.verdict(&mail.key).map_err(|e| e.to_string())? {
            verdicts.insert(mail.key.clone(), v);
        }
    }
    let candidates: Vec<_> = inbox
        .iter()
        .map(|mail| {
            let verdict = verdicts.get(&mail.key).filter(|v| {
                v.policy == policy
                    && (!matches!(v.body, VerdictBody::Unjudgeable { .. }) || v.model == model)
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
        let hands_off = deps
            .store
            .is_hands_off(&candidate.mail.key)
            .map_err(|e| e.to_string())?;
        if matches!(
            rules::decide(rules::Input {
                flagged: candidate.mail.flagged,
                hands_off,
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
    let mut messages = HashMap::new();
    let mut judged_keys = std::collections::HashSet::new();
    for mail in picked {
        let message = match read_at(deps.mail, &mail, &mut report.timings.read) {
            Ok(message) => message,
            Err(BackendError::Service(e)) => {
                report.service(e);
                return Ok(());
            }
            Err(e) => {
                report.failures += 1;
                report.errors.push(e.to_string());
                continue;
            }
        };
        let retry = retry_keys.contains(&mail.key);
        let mut calibration = None;
        let mut body = if retry {
            verdicts[&mail.key].body.clone()
        } else {
            let examples = deps
                .store
                .recent_corrections(CORRECTION_EXAMPLE_LIMIT)
                .map_err(|e| e.to_string())?;
            report.attempts += 1;
            let start = Instant::now();
            let result = deps
                .judge
                .judge_with_score(&message, &examples)
                .map(|(body, score)| {
                    calibration = score;
                    body
                });
            report.timings.judge.record(start);
            match result {
                Err(JudgeError::Configuration(e)) => {
                    report.classifier = ClassifierObservation::ConfigurationError;
                    report.service(e);
                    return Ok(());
                }
                Err(JudgeError::Service(e)) => {
                    report.classifier = ClassifierObservation::Outage;
                    if dry_run {
                        report.service(e);
                    } else {
                        report.service_failure = Some(e);
                        report.failures += 1;
                    }
                    return Ok(());
                }
                Err(JudgeError::Mail(error)) | Ok(VerdictBody::Unjudgeable { error, .. }) => {
                    report.failures += 1;
                    report.classifier = ClassifierObservation::Responded;
                    report.unjudgeable += 1;
                    let previous = verdicts
                        .get(&mail.key)
                        .filter(|v| v.policy == policy && v.model == model);
                    let count = match previous.map(|v| &v.body) {
                        Some(VerdictBody::Unjudgeable { fail_count, .. }) => {
                            fail_count.saturating_add(1)
                        }
                        _ => 1,
                    };
                    VerdictBody::Unjudgeable {
                        error,
                        fail_count: count,
                        retry_after: cfg
                            .now
                            .saturating_add(86400 * (1_i64 << count.saturating_sub(1).min(4))),
                    }
                }
                Ok(body) => {
                    report.classifier = ClassifierObservation::Responded;
                    report.judged += 1;
                    body
                }
            }
        };
        if let VerdictBody::Judged {
            attachment_unread, ..
        } = &mut body
        {
            *attachment_unread |= message.has_unread_attachments();
        }
        let score = if cfg.scorer_enabled && matches!(body, VerdictBody::Judged { .. }) {
            let start = Instant::now();
            let result = calibration
                .map(Score::Ok)
                .unwrap_or_else(|| deps.scorer.score(&message));
            report.timings.score.record(start);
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
        } else {
            None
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
        if !dry_run {
            // Publication must not race an authorized move or overwrite a
            // verdict published while this run was classifying the message.
            let _guard = deps.store.lock().map_err(|e| e.to_string())?;
            let current = deps.store.verdict(&mail.key).map_err(|e| e.to_string())?;
            if current.as_ref() != verdicts.get(&mail.key) {
                return Err(format!(
                    "verdict changed while classifying {}; result discarded; rerun sync",
                    mail.key.0
                ));
            }
            if retry {
                deps.store.put_verdict(&verdict)
            } else {
                let input = report
                    .matter_set
                    .as_deref()
                    .filter(|_| enqueue)
                    .map(|set| (&message, set));
                deps.store.publish_judgment(&verdict, input)
            }
            .map_err(|e| e.to_string())?;
        } else if enqueue && !retry {
            report
                .preview_mails
                .push((message.clone(), verdict.clone()));
        }
        // Preserve a truthful review row even if a later read or judge call fails.
        let planning_start = Instant::now();
        let hands_off = deps.store.is_hands_off(&mail.key).map_err(|e| {
            report.timings.planning.record(planning_start);
            e.to_string()
        })?;
        let score = stored_score(Some(&verdict), cfg.scorer_enabled);
        let decision = decide_current(
            &message,
            Some(&verdict.body),
            hands_off,
            score,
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
        judged_keys.insert(mail.key.clone());
        verdicts.insert(mail.key.clone(), verdict);
        messages.insert(mail.key.clone(), message);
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
            !verdicts
                .get(&m.key)
                .is_some_and(|v| v.policy == policy && matches!(v.body, VerdictBody::Judged { .. }))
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
    let mut plan = Vec::with_capacity(inbox.len());
    let mut planned_moves = 0;
    let mut scores = HashMap::new();
    for mail in &inbox {
        let hands_off = deps.store.is_hands_off(&mail.key).map_err(|e| {
            report.timings.planning.record(planning_start);
            e.to_string()
        })?;
        let verdict = verdicts
            .get(&mail.key)
            .filter(|v| v.policy == policy)
            .map(|v| &v.body);
        let input = |score| rules::Input {
            flagged: mail.flagged,
            hands_off,
            seen: mail.seen,
            verdict,
            score,
            auto_move: &cfg.auto_move,
        };
        let score = stored_score(verdicts.get(&mail.key), cfg.scorer_enabled);
        let decision = if let Some(message) = messages.get(&mail.key) {
            decide_current(message, verdict, hands_off, score, &cfg.auto_move)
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
            verdict: judged_keys
                .contains(&mail.key)
                .then(|| verdict.cloned())
                .flatten(),
            score: judged_keys.contains(&mail.key).then_some(score),
        };
        plan.push(line);
    }
    report.plan = plan;
    report.planned_moves = planned_moves;
    report.timings.planning.record(planning_start);
    if !dry_run {
        let act_start = Instant::now();
        // MCP accepts at most SET_CAPACITY changes in one undo. Keep each automatic set undoable.
        let mut mutations = 0;
        for line in report
            .plan
            .iter()
            .filter(|line| matches!(line.decision, Decision::Move { .. }))
        {
            if let Decision::Move { to } = &line.decision {
                if mutations == stagecoach_types::SET_CAPACITY {
                    report.deferred_moves += 1;
                    continue;
                }
                let mut authorize = || {
                    // Refresh flags and location under the operation lock without reading the body twice.
                    let mut current_envelope = deps
                        .mail
                        .list(&line.from, usize::MAX)
                        .map_err(ActError::from)?
                        .into_iter()
                        .filter(|e| e.key == line.key)
                        .collect::<Vec<_>>();
                    current_envelope.dedup();
                    if current_envelope.len() != 1 {
                        return Err(ActError::Rejected(
                            "mail missing or duplicated; rerun sync".into(),
                        ));
                    }
                    let mut message = match messages.get(&line.key) {
                        Some(message) => message.clone(),
                        None => read_at(deps.mail, &current_envelope[0], &mut report.timings.read)
                            .map_err(ActError::from)?,
                    };
                    if current_envelope[0].at != message.envelope.at {
                        return Err(ActError::Rejected(
                            "mail location changed; rerun sync".into(),
                        ));
                    }
                    message.envelope = current_envelope[0].clone();
                    let hands_off = deps.store.is_hands_off(&line.key).map_err(ActError::from)?;
                    let current = deps.store.verdict(&line.key).map_err(ActError::from)?;
                    if current.as_ref() != verdicts.get(&line.key) {
                        return Err(ActError::Rejected(
                            "verdict changed since planning; rerun sync".into(),
                        ));
                    }
                    let decision = decide_current(
                        &message,
                        current.as_ref().map(|v| &v.body),
                        hands_off,
                        scores[&line.key],
                        &cfg.auto_move,
                    );
                    if decision != line.decision {
                        return Err(ActError::Rejected(
                            "automatic move no longer authorized; rerun sync".into(),
                        ));
                    }
                    Ok(message.envelope.at)
                };
                match deps
                    .mover
                    .move_authorized(&line.key, &line.from, to, "sync", &mut authorize)
                {
                    Ok(outcome) if outcome.state == MoveState::Executed => {
                        mutations += 1;
                        if let Some(keys) = &mut report.matter_inbox {
                            keys.remove(&line.key);
                        }
                        report.executed += 1;
                    }
                    Ok(outcome) => {
                        // An uncertain mutation may later reconcile as executed.
                        mutations += usize::from(outcome.state != MoveState::Rejected);
                        report.failed += 1;
                    }
                    Err(ActError::Rejected(error)) => {
                        report.failed += 1;
                        report.errors.push(error);
                    }
                    Err(ActError::Service(error)) => {
                        report.failed += 1;
                        report.service(error);
                        report.timings.act.record(act_start);
                        return Ok(());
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

fn read_at(
    mail: &dyn MailBackend,
    envelope: &Envelope,
    timing: &mut Timing,
) -> Result<Message, BackendError> {
    let start = Instant::now();
    let result = mail.read(&envelope.at);
    timing.record(start);
    let message = result?;
    if message.envelope.key != envelope.key || message.envelope.at != envelope.at {
        return Err(BackendError::Other(format!(
            "message identity changed while reading {}; rerun sync",
            envelope.key.0
        )));
    }
    Ok(message)
}

fn decide_current(
    message: &Message,
    verdict: Option<&VerdictBody>,
    hands_off: bool,
    score: Score,
    scope: &AutoMove,
) -> Decision {
    let mut body = verdict.cloned();
    if let Some(VerdictBody::Judged {
        attachment_unread, ..
    }) = &mut body
    {
        *attachment_unread |= message.has_unread_attachments();
    }
    rules::decide(rules::Input {
        flagged: message.envelope.flagged,
        hands_off,
        seen: message.envelope.seen,
        verdict: body.as_ref(),
        score,
        auto_move: scope,
    })
}

fn stored_score(verdict: Option<&Verdict>, enabled: bool) -> Score {
    if !enabled {
        Score::Disabled
    } else {
        verdict
            .and_then(|v| v.score)
            .map_or(Score::Failing, Score::Ok)
    }
}
