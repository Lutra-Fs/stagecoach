use serde_json::{json, Value};
use stagecoach_journal::{MoveOutcome, Mover};
use stagecoach_types::*;
use std::str::FromStr;

pub enum Target {
    Move(i64),
    Change(i64),
    Set(String),
}

impl FromStr for Target {
    type Err = String;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        let invalid = || "undo requires a positive move id, change:<id>, or set id".to_owned();
        if value.is_empty() || value.starts_with('-') || value.chars().any(char::is_whitespace) {
            return Err(invalid());
        }
        if let Some(rest) = value.strip_prefix("move:") {
            return rest
                .parse::<i64>()
                .ok()
                .filter(|&id| id > 0)
                .map(Self::Move)
                .ok_or_else(invalid);
        }
        if let Some(rest) = value.strip_prefix("change:") {
            return rest
                .parse::<i64>()
                .ok()
                .filter(|&id| id > 0)
                .map(Self::Change)
                .ok_or_else(invalid);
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
    id: i64,
) -> Result<(Value, i32), String> {
    let at = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs() as i64;
    let (set_id, label) = stagecoach_sync::change_set::new("Undo", at);
    let mover =
        Mover::new(mail, store, folders.iter().cloned()).with_set(Some(&set_id), Some(&label));
    let result = mover.undo(id, "cli").map_err(|error| error.to_string())?;
    let mut value = outcome(&result);
    value["set_id"] = json!(result.move_id.map(|_| &set_id));
    Ok((value, i32::from(result.state != MoveState::Executed)))
}

/// Every set uses Core's single reverse walk and the same receipt representation.
pub fn execute_set(core: &stagecoach_mcp::core::Core, set: &str) -> Result<(Value, i32), String> {
    let receipt = core
        .act_receipt(
            stagecoach_mcp::registry::ActInput::Undo { set_id: set.into() },
            &stagecoach_mcp::core::Ctx::for_cli(),
        )
        .map_err(|e| e.to_string())?;
    let code = i32::from(receipt.incomplete);
    let mut result = receipt.into_value().map_err(|e| e.to_string())?;
    result["undo_of"] = json!(set);
    Ok((result, code))
}

/// Single calendar or matter change uses Core's single-item undo and receipt format.
pub fn execute_change(
    core: &stagecoach_mcp::core::Core,
    change_id: i64,
) -> Result<(Value, i32), String> {
    let receipt = core
        .act_receipt(
            stagecoach_mcp::registry::ActInput::UndoItem {
                move_id: None,
                change_id: Some(change_id),
                pending_id: None,
            },
            &stagecoach_mcp::core::Ctx::for_cli(),
        )
        .map_err(|e| e.to_string())?;
    let code = i32::from(receipt.incomplete);
    let mut result = receipt.into_value().map_err(|e| e.to_string())?;
    result["undo_of"] = json!(format!("change:{change_id}"));
    Ok((result, code))
}

pub fn configured(
    cfg: &crate::config::Config,
    store: stagecoach_store::SqliteStore,
    target: &Target,
) -> Result<(Value, i32), String> {
    match target {
        Target::Set(set) => execute_set(&cfg.build_core(store)?, set),
        Target::Change(id) => execute_change(&cfg.build_core(store)?, *id),
        Target::Move(id) => execute(
            &stagecoach_mail::MailClient::new(cfg.backend()),
            &store,
            &cfg.folders,
            *id,
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use stagecoach_journal::testing::FakeMail;
    use stagecoach_store::SqliteStore;

    fn fixture(
        messages: Vec<Message>,
    ) -> (
        tempfile::TempDir,
        FakeMail,
        SqliteStore,
        stagecoach_mcp::core::Core,
    ) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("state.db");
        let mail = FakeMail::new(messages);
        let store = SqliteStore::open(&path).unwrap();
        let core = stagecoach_mcp::core::Core::new(
            mail.clone(),
            SqliteStore::open(&path).unwrap(),
            vec!["Work".into()],
        );
        (dir, mail, store, core)
    }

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
        assert!(matches!(
            "move:42".parse::<Target>().unwrap(),
            Target::Move(42)
        ));
        assert!(matches!(
            "change:7".parse::<Target>().unwrap(),
            Target::Change(7)
        ));
        assert!(
            matches!("local-abc".parse::<Target>().unwrap(), Target::Set(id) if id == "local-abc")
        );
        for value in [
            "",
            "0",
            "-1",
            "--json",
            " 42",
            "9223372036854775808",
            "change:0",
            "change:-1",
            "change:abc",
            "move:0",
        ] {
            assert!(value.parse::<Target>().is_err(), "{value}");
        }
    }

    #[test]
    fn an_unverified_reversal_stops_the_cli_before_an_older_move() {
        let (_dir, mail, store, core) = fixture(vec![message(1), message(2)]);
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
                stagecoach_types::MoveIntent {
                    key: &message(1).envelope.key,
                    from: ARCHIVE,
                    to: INBOX,
                    via: "cli",
                    at: 1,
                    set_id: Some("mixed"),
                    label: None,
                },
                Some(original),
            )
            .unwrap();
        store.finish_move(reverse, MoveState::Unverified).unwrap();
        let (report, code) = execute_set(&core, "mixed").unwrap();
        assert_eq!(code, 1);
        assert_eq!(report["changes"], json!([]));
        assert!(report["undo_note"].is_string());
        assert_eq!(
            store.get_move(reverse).unwrap().unwrap().state,
            MoveState::Unverified
        );
        assert_eq!(mail.list(ARCHIVE, 10).unwrap().len(), 2);
    }

    #[test]
    fn private_outbox_rows_stop_cli_set_undo_before_it_reverses_mail() {
        for (kind, state) in [("send", "unverified"), ("draft", "saved")] {
            let (_dir, mail, store, core) = fixture(vec![message(1)]);
            let key = message(1).envelope.key;
            let mover =
                Mover::new(&mail, &store, Vec::<String>::new()).with_set(Some("mixed"), None);
            mover.move_mail(&key, INBOX, ARCHIVE, "sync").unwrap();
            store
                .insert_outbox(&OutboxRecord {
                    id: "private-item".into(),
                    set_id: "mixed".into(),
                    subject: "owner".into(),
                    kind: stagecoach_types::OutboxKind::parse(kind).unwrap(),
                    state: stagecoach_types::OutboxState::parse(state).unwrap(),
                    payload: "{}".into(),
                    backend_id: None,
                    token_hash: None,
                    expires: 0,
                    result: None,
                    at: 2,
                })
                .unwrap();
            assert!(execute_set(&core, "mixed").is_err(), "{state}");
            assert!(!store.set_is_closed("mixed").unwrap());
            assert!(mail.find(ARCHIVE, &key).unwrap().is_some());
            assert_eq!(store.recent_moves(10).unwrap().len(), 1);
        }
    }

    #[test]
    fn mail_set_undo_seals_the_source_before_another_writer_can_append() {
        let (_dir, mail, store, core) = fixture(vec![message(1)]);
        let key = message(1).envelope.key;
        let mover = Mover::new(&mail, &store, Vec::<String>::new()).with_set(Some("source"), None);
        mover.move_mail(&key, INBOX, ARCHIVE, "sync").unwrap();
        let (_, code) = execute_set(&core, "source").unwrap();
        assert_eq!(code, 0);
        assert!(store.set_is_closed("source").unwrap());
        assert!(store
            .begin_move(
                stagecoach_types::MoveIntent {
                    key: &key,
                    from: INBOX,
                    to: ARCHIVE,
                    via: "sync",
                    at: 7,
                    set_id: Some("source"),
                    label: None
                },
                None
            )
            .is_err());
        assert!(store
            .record_rejected(stagecoach_types::MoveIntent {
                key: &key,
                from: INBOX,
                to: ARCHIVE,
                via: "cli",
                at: 8,
                set_id: Some("source"),
                label: None
            })
            .is_err());
        assert_eq!(execute_set(&core, "never-created").unwrap().1, 0);
        assert!(store.set_is_closed("never-created").unwrap());
    }

    #[test]
    fn cli_and_mcp_undo_sets_larger_than_twenty_items() {
        let (_dir, mail, store, core) = fixture((0..25).map(message).collect());
        let mover = stagecoach_journal::Mover::new(&mail, &store, [ARCHIVE.to_owned()])
            .with_set(Some("large"), None);
        let keys: Vec<_> = (0..25).map(|i| message(i).envelope.key).collect();
        let moved = mover
            .move_batch(&keys, INBOX, ARCHIVE, "sync", |_| Ok(()))
            .unwrap();
        assert_eq!(moved.len(), 25);
        let (value, exit) = execute_set(&core, "large").unwrap();
        assert_eq!(exit, 0, "{value}");
        assert_eq!(mail.list(INBOX, usize::MAX).unwrap().len(), 25);
        assert!(mail.list(ARCHIVE, usize::MAX).unwrap().is_empty());
    }

    #[test]
    fn rejected_and_unknown_sets_are_noops_like_mcp() {
        let (_dir, _mail, store, core) = fixture(vec![]);
        store
            .record_rejected(stagecoach_types::MoveIntent {
                key: &message(1).envelope.key,
                from: INBOX,
                to: ARCHIVE,
                via: "sync",
                at: 1,
                set_id: Some("rejected"),
                label: None,
            })
            .unwrap();
        let (result, code) = execute_set(&core, "rejected").unwrap();
        assert_eq!(code, 0);
        assert!(result["changes"].as_array().unwrap().is_empty());
        assert_eq!(execute_set(&core, "missing").unwrap().1, 0);
        assert_eq!(store.recent_moves(10).unwrap().len(), 1);
    }

    #[test]
    fn large_mixed_set_undo_stops_at_first_missing_move_and_preserves_interleaved_order() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("state.db");
        let mail = FakeMail::new((0..25).map(message));
        let store = SqliteStore::open(&path).unwrap();

        let cal_backend = stagecoach_caldav::testing::FakeCalendar::new(
            vec![stagecoach_types::calendar::Calendar {
                id: "personal".into(),
                name: "Personal".into(),
                components: None,
                timezone: Some("UTC".into()),
            }],
            vec![],
        );
        let core = stagecoach_mcp::core::Core::new(
            mail.clone(),
            SqliteStore::open(&path).unwrap(),
            vec!["Work".into()],
        )
        .with_calendar(Box::new(cal_backend), "UTC".into());

        // 1. Oldest record: pending outbox item.
        store
            .insert_outbox(&OutboxRecord {
                id: "outbox-old".into(),
                set_id: "mixed-large".into(),
                subject: "cli".into(),
                kind: stagecoach_types::OutboxKind::Send,
                state: stagecoach_types::OutboxState::Pending,
                payload: "{}".into(),
                backend_id: None,
                token_hash: None,
                expires: 0,
                result: None,
                at: 1,
            })
            .unwrap();

        // 2. Older move batch: 10 moves (0..10) Inbox -> Archive.
        let mover = Mover::new(&mail, &store, ["Work"]).with_set(Some("mixed-large"), None);
        let keys: Vec<_> = (0..25).map(|i| message(i).envelope.key).collect();
        let older_moved = mover
            .move_batch(&keys[..10], INBOX, ARCHIVE, "sync", |_| Ok(()))
            .unwrap();
        assert_eq!(older_moved.len(), 10);

        // 3. Middle calendar create (reversible via Delete).
        let mut cal_ctx = stagecoach_mcp::core::Ctx::for_cli();
        cal_ctx.set_id = "mixed-large".into();
        let cal_event: stagecoach_types::calendar::Event = serde_json::from_value(json!({
            "id": "",
            "uid": "ev-mid",
            "recurring": false,
            "sequence": 0,
            "calendar": "personal",
            "title": "Midpoint meeting",
            "start": {"kind": "date_time", "value": "2026-11-20T10:00:00Z"},
            "end": {"kind": "date_time", "value": "2026-11-20T11:00:00Z"},
            "attendees": [],
            "busy": true
        }))
        .unwrap();
        core.calendar_write(
            serde_json::from_value::<stagecoach_mcp::calendar::EventInput>(
                json!({"event": cal_event}),
            )
            .unwrap()
            .into(),
            &cal_ctx,
        )
        .unwrap();
        let cal_change_id = store.calendar_changes().unwrap()[0].id;

        // 4. Newer move batch: 15 moves (10..25) Inbox -> Archive.
        let newer_moved = mover
            .move_batch(&keys[10..25], INBOX, ARCHIVE, "sync", |_| Ok(()))
            .unwrap();
        assert_eq!(newer_moved.len(), 15);

        // 5. Newest record: pending outbox item.
        store
            .insert_outbox(&OutboxRecord {
                id: "outbox-new".into(),
                set_id: "mixed-large".into(),
                subject: "cli".into(),
                kind: stagecoach_types::OutboxKind::Send,
                state: stagecoach_types::OutboxState::Pending,
                payload: "{}".into(),
                backend_id: None,
                token_hash: None,
                expires: 0,
                result: None,
                at: 5,
            })
            .unwrap();

        // Remove message #5 from Archive so the older batch stops mid-run.
        let missing = mail.find(ARCHIVE, &keys[5]).unwrap().unwrap();
        mail.remove(&missing);

        let (report, code) = execute_set(&core, "mixed-large").unwrap();
        assert_eq!(code, 1, "{report}");
        assert!(
            report["undo_note"]
                .as_str()
                .unwrap_or_default()
                .contains("mail 5@fixture.test could not be moved back"),
            "{report}"
        );

        // Newest outbox item was discarded.
        assert_eq!(
            store.outbox("outbox-new").unwrap().unwrap().state,
            stagecoach_types::OutboxState::Discarded
        );
        // Newer 15 moves (10..25) were all undone.
        for key in &keys[10..25] {
            assert!(mail.find(INBOX, key).unwrap().is_some(), "{}", key.0);
            assert!(store.is_hands_off(key).unwrap(), "{}", key.0);
        }
        // Middle calendar change was undone.
        assert!(store
            .calendar_change(cal_change_id)
            .unwrap()
            .unwrap()
            .undone_by
            .is_some());
        // Older batch's valid newest-first prefix (9, 8, 7, 6) was undone.
        for key in &keys[6..10] {
            assert!(mail.find(INBOX, key).unwrap().is_some(), "{}", key.0);
            assert!(store.is_hands_off(key).unwrap(), "{}", key.0);
        }
        // Moves older than the missing message #5 (0..5) remained untouched.
        for key in &keys[0..5] {
            assert!(mail.find(ARCHIVE, key).unwrap().is_some(), "{}", key.0);
            assert!(!store.is_hands_off(key).unwrap(), "{}", key.0);
        }
        // Oldest outbox item remained untouched.
        assert_eq!(
            store.outbox("outbox-old").unwrap().unwrap().state,
            stagecoach_types::OutboxState::Pending
        );
    }
}
