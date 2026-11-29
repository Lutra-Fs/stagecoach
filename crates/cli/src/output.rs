use serde_json::{json, Value};
use stagecoach_sync::run::{ClassifierObservation, Report};
use stagecoach_types::*;

pub fn status(store: &dyn Store) -> Result<Value, String> {
    let mut last_run: Option<Value> = store
        .get_setting("last_run")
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
    Ok(json!({
        "classifier": "not configured",
        "last_run": last_run,
        "unjudgeable": store.unjudgeable().map_err(|e| e.to_string())?,
        "open_intents": store.open_intents().map_err(|e| e.to_string())?,
        "recent_moves": store.recent_moves(100).map_err(|e| e.to_string())?,
    }))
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
        .get_setting("last_run")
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
    let mut value = summary(report);
    value["completed_at"] = json!(std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs());
    value["classifier_recovery_pending"] = json!(pending);
    store
        .put_setting("last_run", &value.to_string())
        .map_err(|e| e.to_string())?;
    // Deliver outside the store lock: a slow notifier must not block moves or undo.
    drop(_guard);
    if let Some((title, body)) = notice {
        notify.notify(&title, &body);
    }
    Ok(())
}
pub fn undo(
    mail: &dyn MailBackend,
    store: &dyn Store,
    folders: &[String],
    id: i64,
) -> Result<(Value, i32), String> {
    crate::undo::execute(mail, store, folders, &crate::undo::Target::Move(id))
}

pub fn sync(report: &Report) -> Value {
    sync_verbose(report, false)
}
pub fn sync_verbose(report: &Report, verbose: bool) -> Value {
    let mut value = summary(report);
    if report.matter_set.is_some() {
        value["set_id"] = json!(report.matter_set);
        value["matters"] = json!(report.matter_plan);
        if report.executed > 0 {
            value["mail_set_id"] = json!(report.mail_set);
        }
    }
    value["timings"] = json!(report.timings);
    let mut counts = std::collections::BTreeMap::<String, usize>::new();
    for p in report.plan.iter().filter(|p| p.verdict.is_none()) {
        *counts
            .entry(serde_json::to_string(&p.decision).expect("serialize decision"))
            .or_default() += 1;
    }
    value["unchanged"] = json!(counts);
    value["service_failure"] = json!(report.service_failure);
    value["errors"] = json!(report.errors);
    value["alerts"] = json!(report.alerts);
    value["plan"] = report
        .plan
        .iter()
        .filter(|p| verbose || p.verdict.is_some())
        .map(|p| {
            json!({"key": p.key, "from": p.from, "sender": p.sender, "subject": p.subject,
            "decision": p.decision, "verdict": p.verdict, "score": p.score.map(|score| match score {
                Score::Disabled => json!({"state": "disabled"}),
                Score::Failing => json!({"state": "failing"}),
                Score::Ok(value) => json!({"state": "ok", "value": value}),
            })})
        })
        .collect();
    value
}
fn summary(report: &Report) -> Value {
    json!({"seen": report.seen, "attempts": report.attempts, "judged": report.judged,
    "unjudgeable": report.unjudgeable, "service_failed": report.service_failure.is_some(),
    "planned_moves": report.planned_moves, "executed": report.executed, "deferred_moves": report.deferred_moves,
    "failed": report.failed, "failures": report.failures, "error_count": report.errors.len(),
    "warnings": report.warnings(), "consecutive_service_failures": report.consecutive_service_failures,
    "alert_count": report.alerts.len(), "exit_code": report.exit_code(),
    "timings": {
        "total_ms": report.timings.total_ms,
        "census": totals(&report.timings.census), "reconcile": totals(&report.timings.reconcile),
        "read": totals(&report.timings.read), "judge": totals(&report.timings.judge),
        "score": totals(&report.timings.score), "planning": totals(&report.timings.planning),
        "act": totals(&report.timings.act)
    }})
}
fn totals(t: &stagecoach_sync::run::Timing) -> Value {
    json!({"count": t.count, "total_ms": t.total_ms})
}
pub fn human(command: &str, value: &Value) -> String {
    match command {
        "matters" => format!("{value}\n"),
        "status" => {
            let mut text = format!(
                "Classifier: {}\nAutomatic writes allowed: {}\nScorer: {}\nUnjudgeable mails:\n",
                value["classifier"].as_str().unwrap_or("unknown"),
                value["allow_writes"],
                value["scorer"].as_str().unwrap_or("disabled")
            );
            if let Some(rows) = value["unjudgeable"].as_array() {
                for row in rows {
                    text.push_str(&format!(
                        "  {}: {}; retry at {} (epoch seconds)\n",
                        row["key"].as_str().unwrap_or(""),
                        row["body"]["error"].as_str().unwrap_or(""),
                        row["body"]["retry_after"]
                    ));
                }
            }
            text.push_str("Open intents:\n");
            text.push_str(&move_lines(&value["open_intents"]));
            text.push_str("Recent moves:\n");
            text.push_str(&move_lines(&value["recent_moves"]));
            if value["last_run"].is_object() {
                text.push_str(&format!(
                    "Last run at {} (epoch seconds):\n{}",
                    value["last_run"]["completed_at"],
                    human("sync", &value["last_run"])
                ));
                text.push_str(&format!(
                    "  exit_code={} service_failed={} alerts={} errors={}\n",
                    value["last_run"]["exit_code"],
                    value["last_run"]["service_failed"],
                    value["last_run"]["alert_count"],
                    value["last_run"]["error_count"]
                ));
            } else {
                text.push_str("Last run: none\n");
            }
            text
        }
        "undo" if value["changes"].is_array() => {
            let mut text = format!(
                "undo set {}: incomplete={}\n",
                value["undo_of"], value["incomplete"]
            );
            for change in value["changes"].as_array().unwrap() {
                text.push_str(&human("undo", change));
            }
            for change in value["calendar"].as_array().into_iter().flatten() {
                text.push_str(&format!(
                    "  {} — {} in {} ({})\n",
                    change["subject"].as_str().unwrap_or("Calendar item"),
                    change["operation"].as_str().unwrap_or("change"),
                    change["calendar"].as_str().unwrap_or("unknown calendar"),
                    change["state"].as_str().unwrap_or("unknown")
                ));
            }
            for note in ["undo_note", "error"]
                .iter()
                .filter_map(|field| value[field].as_str())
            {
                text.push_str(&format!("{note}\n"));
            }
            text
        }
        "undo" => format!(
            "move {}: {}{}\n",
            value["move_id"],
            value["state"].as_str().unwrap_or("unknown"),
            value["reason"]
                .as_str()
                .map(|r| format!(" — {r}"))
                .unwrap_or_default()
        ),
        _ => {
            let mut text = format!(
                "seen={} judged={} unjudgeable={} planned_moves={} executed={} failed={} deferred_moves={}\n",
                value["seen"],
                value["judged"],
                value["unjudgeable"],
                value["planned_moves"],
                value["executed"],
                value["failed"],
                value["deferred_moves"]
            );
            for warning in value["warnings"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
            {
                text.push_str(&format!("Warning: {warning}\n"));
            }
            if let Some(set) = value["set_id"].as_str() {
                text.push_str(&format!("Matter change set {set}\n"));
            }
            if let Some(set) = value["mail_set_id"].as_str() {
                text.push_str(&format!("Mail change set {set}\n"));
            }
            if let Some(lines) = value["matters"].as_array() {
                for line in lines.iter().filter_map(Value::as_str) {
                    text.push_str(&format!("{line}\n"));
                }
            }
            if let Some(plan) = value["plan"].as_array() {
                for p in plan {
                    text.push_str(&format!(
                        "{}: {} -> {}\n",
                        p["key"].as_str().unwrap_or(""),
                        p["from"].as_str().unwrap_or(""),
                        p["decision"]
                    ));
                    text.push_str(&format!(
                        "  {} — {}\n  verdict={} score={}\n",
                        p["sender"].as_str().unwrap_or(""),
                        p["subject"].as_str().unwrap_or(""),
                        p["verdict"],
                        p["score"]
                    ));
                }
            }
            if let Some(counts) = value["unchanged"].as_object() {
                for (reason, count) in counts {
                    text.push_str(&format!("{count} not judged this run: {reason}\n"));
                }
            }
            if let Some(timings) = value["timings"].as_object() {
                text.push_str(&format!(
                    "Total: {} ms (reads/judging/scoring measured separately; act includes revalidation)\n",
                    value["timings"]["total_ms"]
                ));
                for (phase, timing) in timings {
                    if timing.is_object() {
                        text.push_str(&format!(
                            "  {phase}: {} calls, {} ms\n",
                            timing["count"], timing["total_ms"]
                        ));
                    }
                }
            }
            text
        }
    }
}
fn move_lines(value: &Value) -> String {
    let mut text = String::new();
    if let Some(rows) = value.as_array() {
        for row in rows {
            text.push_str(&format!(
                "  #{} {}: {} -> {} ({})\n",
                row["id"],
                row["key"].as_str().unwrap_or(""),
                row["from"].as_str().unwrap_or(""),
                row["to"].as_str().unwrap_or(""),
                row["state"].as_str().unwrap_or("")
            ));
        }
    }
    if text.is_empty() {
        text.push_str("  none\n");
    }
    text
}

#[cfg(test)]
mod matter_undo_tests {
    #[test]
    fn mixed_matter_undo_prints_calendar_result_and_refusal() {
        let result = serde_json::json!({"undo_of":"run","incomplete":true,"changes":[],
            "calendar":[{"operation":"undo_matter","subject":"Invoice","calendar":"Waiting","state":"executed"}],
            "undo_note":"Permit: the to-do changed"});
        let text = super::human("undo", &result);
        for detail in [
            "Invoice",
            "Waiting",
            "executed",
            "Permit: the to-do changed",
        ] {
            assert!(text.contains(detail), "{text}");
        }
    }
}
