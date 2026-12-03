//! Synchronous inbox classification, conservative rules, and move planning.
pub mod change_set;
pub mod health;
pub mod pass;
pub mod rules;
pub mod run;
pub mod select;
mod time;

pub mod matters;

use run::{Config, Deps, Report};
use stagecoach_journal::{MoveError, Mover};
use stagecoach_types::{BackendError, Judge, MailBackend, MoveState, Notify, Scorer, Store};
use std::time::Instant;

/// Reconcile before the inbox census. A dry run previews recovery without writing
/// protective state. Ambiguous recovery prevents further work and remains loud.
#[expect(
    clippy::too_many_arguments,
    reason = "Composition boundary receives independent synchronous services explicitly."
)]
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
    let start = Instant::now();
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
