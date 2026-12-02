use serde_json::{json, Value};
use stagecoach_journal::{MoveOutcome, Mover};
use stagecoach_types::*;
use std::str::FromStr;

pub enum Target {
    Move(i64),
    Set(String),
}

impl FromStr for Target {
    type Err = String;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        let invalid = || "undo requires a positive move id or set id".to_owned();
        if value.is_empty() || value.starts_with('-') || value.chars().any(char::is_whitespace) {
            return Err(invalid());
        }
        if let Ok(id) = value.parse::<i64>() {
            return (id > 0).then_some(Self::Move(id)).ok_or_else(invalid);
        }
        if value.bytes().all(|c| c.is_ascii_digit()) {
            return Err(invalid());
        }
        Ok(Self::Set(value.into()))
    }
}

fn outcome(value: &MoveOutcome) -> Value {
    json!({"move_id": value.move_id, "state": value.state, "reason": value.reason})
}

pub fn execute(
    mail: &dyn MailBackend,
    store: &dyn Store,
    folders: &[String],
    target: &Target,
) -> Result<(Value, i32), String> {
    let at = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs() as i64;
    let (set_id, label) = stagecoach_sync::change_set::new("Undo", at);
    let mover =
        Mover::new(mail, store, folders.iter().cloned()).with_set(Some(&set_id), Some(&label));
    let source_set = match target {
        Target::Move(id) => {
            let result = mover.undo(*id, "cli").map_err(|error| error.to_string())?;
            let mut value = outcome(&result);
            value["set_id"] = json!(result.move_id.map(|_| &set_id));
            return Ok((value, i32::from(result.state != MoveState::Executed)));
        }
        Target::Set(id) => id,
    };
    let rows = store
        .changes(Some(source_set), "cli")
        .map_err(|error| error.to_string())?;
    if rows.is_empty() {
        return Err(format!(
            "change set {source_set} was not found; inspect status for move set IDs"
        ));
    }
    // A caller of the mail-only API can retry a mixed set through the full walk.
    if rows.iter().any(|r| !matches!(r, ChangeRecord::Move(_))) {
        return Err(
            "this set contains non-mail changes; use MCP act with its set_id to undo it".into(),
        );
    }
    let rows = stagecoach_journal::undo_snapshot(store, source_set, "cli", at)
        .map_err(|e| e.to_string())?;
    let mut moves = Vec::new();
    for row in rows {
        match row {
            ChangeRecord::Move(row) => moves.push(row),
            _ => {
                return Err(
                    "this set contains non-mail changes; use MCP act with its set_id to undo it"
                        .into(),
                )
            }
        }
    }
    let mut changes = Vec::new();
    let mut incomplete = false;
    let mut error = None;
    for row in moves {
        match row.undo_slot() {
            UndoSlot::Free | UndoSlot::Spent => continue,
            UndoSlot::Reserved => {
                incomplete = true;
                error = Some(
                    "set has an unresolved move; reconcile it before retrying undo".to_owned(),
                );
                break;
            }
            UndoSlot::Reversible => {}
        }
        match mover.undo(row.id, "cli") {
            Ok(result) => {
                incomplete = result.state != MoveState::Executed;
                changes.push(result);
                // Earlier moves may depend on this reversal; never walk past a failed undo.
                if incomplete {
                    break;
                }
            }
            Err(problem) => {
                incomplete = true;
                error = Some(problem.to_string());
                break;
            }
        }
    }
    // Even an uncertain failure may have persisted an intent before returning an error.
    let durable = !store
        .changes(Some(&set_id), "cli")
        .map_err(|error| error.to_string())?
        .is_empty();
    let changes: Vec<_> = changes.iter().map(outcome).collect();
    Ok((
        json!({"set_id": durable.then_some(set_id), "undo_of": source_set,
        "changes": changes, "incomplete": incomplete, "error": error}),
        i32::from(incomplete),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use stagecoach_journal::testing::{FakeMail, MoveFault};
    use stagecoach_store::SqliteStore;

    fn message(id: usize) -> Message {
        Message {
            envelope: Envelope {
                key: MailKey(format!("{id}@fixture.test")),
                at: Location {
                    folder: INBOX.into(),
                    id: id.to_string(),
                },
                from_name: String::new(),
                from_addr: "sender@fixture.test".into(),
                subject: "fixture".into(),
                date: "2026-11-16T00:00:00Z".into(),
                seen: true,
                flagged: false,
                has_attachment: false,
            },
            list_id: None,
            in_reply_to: Vec::new(),
            references: Vec::new(),
            body_text: String::new(),
            attachments: vec![],
        }
    }

    #[test]
    fn parses_existing_move_ids_and_set_ids() {
        assert!(matches!("42".parse::<Target>().unwrap(), Target::Move(42)));
        assert!(
            matches!("local-abc".parse::<Target>().unwrap(), Target::Set(id) if id == "local-abc")
        );
        for value in ["", "0", "-1", "--json", " 42", "9223372036854775808"] {
            assert!(value.parse::<Target>().is_err(), "{value}");
        }
    }

    #[test]
    fn set_restores_both_messages_and_replay_writes_nothing() {
        let mail = FakeMail::new([message(1), message(2)]);
        let store = SqliteStore::in_memory().unwrap();
        let mover = Mover::new(&mail, &store, Vec::<String>::new()).with_set(Some("source"), None);
        for id in 1..=2 {
            mover
                .move_mail(&message(id).envelope.key, INBOX, ARCHIVE, "sync")
                .unwrap();
        }
        let target = "source".parse::<Target>().unwrap();
        let (result, code) = execute(&mail, &store, &[], &target).unwrap();
        assert_eq!(code, 0);
        assert_eq!(result["changes"].as_array().unwrap().len(), 2);
        assert_eq!(
            store
                .changes(result["set_id"].as_str(), "cli")
                .unwrap()
                .len(),
            2
        );
        for id in 1..=2 {
            assert!(mail
                .find(INBOX, &message(id).envelope.key)
                .unwrap()
                .is_some());
        }
        let (replay, code) = execute(&mail, &store, &[], &target).unwrap();
        assert_eq!(code, 0);
        assert!(replay["set_id"].is_null());
        assert_eq!(store.recent_moves(10).unwrap().len(), 4);
    }

    #[test]
    fn dependent_undo_stops_on_failure_and_can_be_retried() {
        let mail = FakeMail::new([message(1)]);
        let store = SqliteStore::in_memory().unwrap();
        let folders = vec!["Work".into()];
        let mover = Mover::new(&mail, &store, folders.clone()).with_set(Some("chain"), None);
        let key = message(1).envelope.key;
        let first = mover
            .move_mail(&key, INBOX, ARCHIVE, "sync")
            .unwrap()
            .move_id
            .unwrap();
        mover.move_mail(&key, ARCHIVE, "Work", "sync").unwrap();
        mail.script(MoveFault::Noop);
        let target = Target::Set("chain".into());
        let (failed, code) = execute(&mail, &store, &folders, &target).unwrap();
        assert_eq!(code, 1);
        assert_eq!(failed["changes"].as_array().unwrap().len(), 1);
        assert!(store.get_move(first).unwrap().unwrap().undone_by.is_none());
        let (done, code) = execute(&mail, &store, &folders, &target).unwrap();
        assert_eq!(code, 0);
        assert_eq!(done["changes"].as_array().unwrap().len(), 2);
        assert!(mail.find(INBOX, &key).unwrap().is_some());
    }

    #[test]
    fn an_unverified_reversal_stops_the_cli_before_an_older_move() {
        let mail = FakeMail::new([message(1), message(2)]);
        let store = SqliteStore::in_memory().unwrap();
        let mover = Mover::new(&mail, &store, Vec::<String>::new());
        let original = mover
            .move_mail(&message(1).envelope.key, INBOX, ARCHIVE, "cli")
            .unwrap()
            .move_id
            .unwrap();
        mover
            .with_set(Some("mixed"), None)
            .move_mail(&message(2).envelope.key, INBOX, ARCHIVE, "cli")
            .unwrap();
        let reverse = store
            .begin_move(
                &message(1).envelope.key,
                ARCHIVE,
                INBOX,
                "cli",
                1,
                Some(original),
                Some("mixed"),
                None,
            )
            .unwrap();
        store.finish_move(reverse, MoveState::Unverified).unwrap();
        let (report, code) = execute(&mail, &store, &[], &Target::Set("mixed".into())).unwrap();
        assert_eq!(code, 1);
        assert_eq!(report["changes"], json!([]));
        assert!(report["set_id"].is_null());
        assert_eq!(mail.list(ARCHIVE, 10).unwrap().len(), 2);
    }

    #[test]
    fn private_outbox_rows_stop_cli_set_undo_before_it_reverses_mail() {
        for (kind, state) in [("mail", "unverified"), ("draft", "saved")] {
            let mail = FakeMail::new([message(1)]);
            let store = SqliteStore::in_memory().unwrap();
            let key = message(1).envelope.key;
            let mover =
                Mover::new(&mail, &store, Vec::<String>::new()).with_set(Some("mixed"), None);
            mover.move_mail(&key, INBOX, ARCHIVE, "sync").unwrap();
            store
                .insert_outbox(&OutboxRecord {
                    id: "private-item".into(),
                    set_id: "mixed".into(),
                    subject: "owner".into(),
                    kind: kind.into(),
                    state: state.into(),
                    payload: "{}".into(),
                    backend_id: None,
                    token_hash: None,
                    expires: 0,
                    result: None,
                    at: 2,
                })
                .unwrap();
            assert!(
                execute(&mail, &store, &[], &Target::Set("mixed".into())).is_err(),
                "{state}"
            );
            assert!(!store.set_is_closed("mixed").unwrap());
            assert!(mail.find(ARCHIVE, &key).unwrap().is_some());
            assert_eq!(store.recent_moves(10).unwrap().len(), 1);
        }
    }

    #[test]
    fn mail_set_undo_seals_the_source_before_another_writer_can_append() {
        let store = SqliteStore::in_memory().unwrap();
        let mail = FakeMail::new([message(1)]);
        let key = message(1).envelope.key;
        let mover = Mover::new(&mail, &store, Vec::<String>::new()).with_set(Some("source"), None);
        mover.move_mail(&key, INBOX, ARCHIVE, "sync").unwrap();
        let (_, code) = execute(&mail, &store, &[], &Target::Set("source".into())).unwrap();
        assert_eq!(code, 0);
        assert!(store.set_is_closed("source").unwrap());
        assert!(store
            .begin_move(&key, INBOX, ARCHIVE, "sync", 7, None, Some("source"), None)
            .is_err());
        assert!(store
            .record_rejected(&key, INBOX, ARCHIVE, "cli", 8, Some("source"), None)
            .is_err());
        assert!(execute(&mail, &store, &[], &Target::Set("never-created".into())).is_err());
        assert!(!store.set_is_closed("never-created").unwrap());
    }

    #[test]
    fn rejected_sets_are_noops_and_unknown_sets_report_an_error() {
        let mail = FakeMail::new([]);
        let store = SqliteStore::in_memory().unwrap();
        store
            .record_rejected(
                &message(1).envelope.key,
                INBOX,
                ARCHIVE,
                "sync",
                1,
                Some("rejected"),
                None,
            )
            .unwrap();
        let (result, code) = execute(&mail, &store, &[], &Target::Set("rejected".into())).unwrap();
        assert_eq!(code, 0);
        assert!(result["set_id"].is_null());
        assert!(execute(&mail, &store, &[], &Target::Set("missing".into())).is_err());
        assert_eq!(store.recent_moves(10).unwrap().len(), 1);
    }
}

/// Matter sets can interleave calendar changes and moves. Use the same reverse walk as act.
pub fn configured(
    cfg: &crate::config::Config,
    store: stagecoach_store::SqliteStore,
    target: &Target,
) -> Result<(Value, i32), String> {
    if let Target::Set(set) = target {
        let rows = store.changes(Some(set), "cli").map_err(|e| e.to_string())?;
        if set.starts_with("matters-local-")
            || rows.iter().any(|r| {
                matches!(r, ChangeRecord::Calendar(_))
                    || matches!(r, ChangeRecord::Outbox(row) if row.kind == "event")
            })
        {
            let calendar = cfg
                .calendar
                .as_ref()
                .ok_or("configure the original calendar before undoing this matter set")?;
            let backend = stagecoach_calendula::Calendula::new(calendar.backend())
                .map_err(|e| e.to_string())?;
            let receipt = crate::matters::configured_core(cfg, calendar, backend, store)
                .act_receipt(
                    stagecoach_mcp::registry::ActInput::Undo {
                        set_id: set.clone(),
                    },
                    &stagecoach_mcp::core::Ctx::new("cli"),
                )
                .map_err(|e| e.to_string())?;
            let code = i32::from(receipt.incomplete);
            let mut result = receipt.into_value().map_err(|e| e.to_string())?;
            result["undo_of"] = json!(set);
            return Ok((result, code));
        }
    }
    execute(
        &stagecoach_himalaya::Himalaya::new(cfg.backend()),
        &store,
        &cfg.folders,
        target,
    )
}
