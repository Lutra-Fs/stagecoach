//! Classifier outage cadence and the bounded summary published after a real run.
use crate::run::{ClassifierObservation, Report};
use serde_json::{json, Value};
use stagecoach_types::{Notify, Store};

pub const LAST_RUN: &str = "last_run";

pub fn last_summary(store: &dyn Store) -> Result<Option<Value>, String> {
    let mut last_run: Option<Value> = store
        .get_setting(LAST_RUN)
        .map_err(|e| e.to_string())?
        .map(|raw| {
            serde_json::from_str(&raw)
                .map_err(|_| "invalid last_run metadata; inspect the database settings".to_owned())
        })
        .transpose()?;
    if let Some(summary) = last_run.as_mut().and_then(Value::as_object_mut) {
        summary
            .entry("consecutive_service_failures")
            .or_insert(json!(0));
    }
    Ok(last_run)
}

/// Store a bounded operational summary, without message contents or per-mail plans.
pub fn record_run(
    store: &dyn Store,
    report: &mut Report,
    notify: &dyn Notify,
) -> Result<(), String> {
    #[derive(Default, serde::Deserialize)]
    #[serde(default)]
    struct Previous {
        consecutive_service_failures: u64,
        classifier_recovery_pending: bool,
    }

    let _guard = store.lock().map_err(|e| e.to_string())?;
    let previous: Previous = store
        .get_setting(LAST_RUN)
        .map_err(|e| e.to_string())?
        .map(|raw| serde_json::from_str(&raw))
        .transpose()
        .map_err(|_| "invalid last_run metadata; inspect the database settings")?
        .unwrap_or_default();
    let mut pending = previous.classifier_recovery_pending;
    let mut notice = None;
    if report.classifier == ClassifierObservation::Outage {
        let count = previous
            .consecutive_service_failures
            .checked_add(1)
            .ok_or("classifier outage counter overflow; inspect last_run")?;
        report.consecutive_service_failures = count;
        if !report.classifier_warning() {
            let message = format!(
                "Classifier unavailable for {count} consecutive runs: {}",
                report.service_failure.as_deref().unwrap_or_default()
            );
            notice = Some(("Sync service failure".to_owned(), message));
            pending = true;
        }
    } else if matches!(
        report.classifier,
        ClassifierObservation::Skipped | ClassifierObservation::ConfigurationError
    ) {
        report.consecutive_service_failures = previous.consecutive_service_failures;
    } else if pending && report.exit_code() == 0 {
        notice = Some((
            "Sync classifier recovered".to_owned(),
            "Sync completed successfully.".to_owned(),
        ));
        pending = false;
    }
    if let Some(alert) = &notice {
        report.alerts.push(alert.clone());
    }
    let mut value = report.summary();
    value["completed_at"] = json!(std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs());
    value["classifier_recovery_pending"] = json!(pending);
    store
        .put_setting(LAST_RUN, &value.to_string())
        .map_err(|e| e.to_string())?;
    // Deliver outside the store lock: a slow notifier must not block moves or undo.
    drop(_guard);
    if let Some((title, body)) = notice {
        notify.notify(&title, &body);
    }
    Ok(())
}
impl Report {
    /// Bounded operational fields shared by the persisted and public sync summaries.
    pub fn summary(&self) -> Value {
        json!({"seen": self.seen, "attempts": self.attempts, "judged": self.judged,
    "unjudgeable": self.unjudgeable, "service_failed": self.service_failure.is_some(),
    "planned_moves": self.planned_moves, "executed": self.executed, "deferred_moves": self.deferred_moves,
    "failed": self.failed, "failures": self.failures, "error_count": self.errors.len(),
    "warnings": self.warnings(), "consecutive_service_failures": self.consecutive_service_failures,
    "alert_count": self.alerts.len(), "exit_code": self.exit_code(),
    "timings": self.timings})
    }
}
