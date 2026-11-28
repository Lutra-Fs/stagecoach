use stagecoach_mover::{MoveError, Mover};
use stagecoach_sync::run::{self, Config, Deps, Report};
use stagecoach_types::*;

/// Reconcile before the inbox census. A dry run previews recovery without writing
/// protective state. Ambiguous recovery prevents further work and remains loud.
pub fn run_sync(
    mail: &dyn MailBackend,
    store: &dyn Store,
    judge: &dyn Judge,
    scorer: &dyn Scorer,
    notify: &dyn Notify,
    cfg: &Config,
    dry_run: bool,
    folders: &[String],
) -> Report {
    let start = std::time::Instant::now();
    let mover = Mover::new(mail, store, folders.iter().cloned());
    let recovery = if dry_run {
        mover.preview_reconcile()
    } else {
        mover.reconcile()
    };
    let mut timing = run::Timing::default();
    timing.record(start);
    let mut service_failure = None;
    let problem = match recovery {
        Err(error) => {
            let message = format!("unreconciled intent: {error}");
            if matches!(
                error,
                MoveError::Backend(BackendError::Service(_)) | MoveError::Store(_)
            ) {
                service_failure = Some(message.clone());
            }
            Some(message)
        }
        Ok(outcomes) => {
            if outcomes.iter().any(|o| o.state == MoveState::Unverified) {
                Some(
                    "unverified move during reconciliation; inspect both folders and the move log"
                        .into(),
                )
            } else {
                None
            }
        }
    };
    if let Some(error) = problem {
        let title = "Sync reconciliation failed";
        if !dry_run {
            notify.notify(title, &error);
        }
        let mut report = Report {
            service_failure,
            errors: vec![error.clone()],
            alerts: vec![(title.into(), error)],
            ..Report::default()
        };
        report.timings.reconcile = timing;
        report.timings.total_ms = start.elapsed().as_secs_f64() * 1000.0;
        return report;
    }
    let mut report = run::sync(
        Deps {
            mail,
            store,
            judge,
            scorer,
            notify,
            mover,
        },
        cfg,
        dry_run,
    );
    report.timings.reconcile = timing;
    report.timings.total_ms = start.elapsed().as_secs_f64() * 1000.0;
    report
}

pub struct UnconfiguredJudge;
impl Judge for UnconfiguredJudge {
    fn judge(&self, _: &Message, _: &[Correction]) -> Result<VerdictBody, JudgeError> {
        Err(JudgeError::Service("no classifier configured".into()))
    }
    fn model(&self) -> String {
        "unconfigured".into()
    }
    fn policy_hash(&self) -> String {
        "unconfigured".into()
    }
}

pub struct DisabledScorer;
impl Scorer for DisabledScorer {
    fn score(&self, _: &Message) -> Score {
        Score::Disabled
    }
}

pub fn sync_matters(
    cfg: &crate::config::Config,
    store: &dyn Store,
    mail: &dyn MailBackend,
    dry: bool,
    report: &mut Report,
) -> Result<(), String> {
    let c = cfg
        .calendar
        .as_ref()
        .ok_or("configure the matter calendars")?;
    let calendar = stagecoach_calendula::Calendula::new(c.backend()).map_err(|e| e.to_string())?;
    let owners = cfg
        .classifier
        .as_ref()
        .map(|c| c.owner_addresses.as_slice())
        .unwrap_or_default();
    stagecoach_sync::matters::apply_groups(
        &calendar,
        store,
        mail,
        c.todo_list
            .as_deref()
            .ok_or("configure calendar.todo_list")?,
        c.waiting_list
            .as_deref()
            .ok_or("configure calendar.waiting_list")?,
        &cfg.matters.groups,
        &c.timezone,
        owners,
        &cfg.mem,
        dry,
        report,
    )
}
