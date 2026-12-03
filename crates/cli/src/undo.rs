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

pub fn configured(
    cfg: &crate::config::Config,
    store: stagecoach_store::SqliteStore,
    target: &Target,
) -> Result<(Value, i32), String> {
    match target {
        Target::Set(set) => execute_set(&cfg.build_core(store)?, set),
        Target::Move(id) => execute(
            &stagecoach_himalaya::Himalaya::new(cfg.backend()),
            &store,
            &cfg.folders,
            *id,
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use stagecoach_journal::testing::{FakeMail, MoveFault};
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
        assert!(
            matches!("local-abc".parse::<Target>().unwrap(), Target::Set(id) if id == "local-abc")
        );
        for value in ["", "0", "-1", "--json", " 42", "9223372036854775808"] {
            assert!(value.parse::<Target>().is_err(), "{value}");
        }
    }

    #[test]
    fn set_restores_both_messages_and_replay_writes_nothing() {
        let (_dir, mail, store, core) = fixture(vec![message(1), message(2)]);
        let mover = Mover::new(&mail, &store, Vec::<String>::new()).with_set(Some("source"), None);
        for id in 1..=2 {
            mover
                .move_mail(&message(id).envelope.key, INBOX, ARCHIVE, "sync")
                .unwrap();
        }
        let (result, code) = execute_set(&core, "source").unwrap();
        assert_eq!(code, 0);
        assert_eq!(result["changes"].as_array().unwrap().len(), 2);
        assert_eq!(
            store
                .changes(result["set_id"].as_str(), "cli")
                .unwrap()
                .len(),
            2
        );
        assert!(store
            .changes(result["set_id"].as_str(), "cli")
            .unwrap()
            .iter()
            .all(|r| matches!(r, ChangeRecord::Move(m) if m.via == "cli")));
        let text = crate::output::human("undo", &result);
        assert!(!text.contains("move null"));
        for id in 1..=2 {
            assert!(mail
                .find(INBOX, &message(id).envelope.key)
                .unwrap()
                .is_some());
        }
        let (replay, code) = execute_set(&core, "source").unwrap();
        assert_eq!(code, 0);
        assert!(replay["changes"].as_array().unwrap().is_empty());
        assert_eq!(store.recent_moves(10).unwrap().len(), 4);
    }

    #[test]
    fn dependent_undo_stops_on_failure_and_can_be_retried() {
        let (_dir, mail, store, core) = fixture(vec![message(1)]);
        let folders = vec!["Work".to_owned()];
        let mover = Mover::new(&mail, &store, folders.clone()).with_set(Some("chain"), None);
        let key = message(1).envelope.key;
        let first = mover
            .move_mail(&key, INBOX, ARCHIVE, "sync")
            .unwrap()
            .move_id
            .unwrap();
        mover.move_mail(&key, ARCHIVE, "Work", "sync").unwrap();
        mail.script(MoveFault::Noop);
        let (failed, code) = execute_set(&core, "chain").unwrap();
        assert_eq!(code, 1);
        assert_eq!(failed["changes"].as_array().unwrap().len(), 1);
        assert!(store.get_move(first).unwrap().unwrap().undone_by.is_none());
        let (done, code) = execute_set(&core, "chain").unwrap();
        assert_eq!(code, 0);
        assert_eq!(done["changes"].as_array().unwrap().len(), 2);
        assert!(mail.find(INBOX, &key).unwrap().is_some());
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
    fn cli_and_mcp_reject_the_same_oversized_set_before_reversing_anything() {
        let (_dir, _mail, store, core) = fixture(vec![]);
        for i in 0..=SET_CAPACITY {
            let id = store
                .begin_move(
                    stagecoach_types::MoveIntent {
                        key: &message(i).envelope.key,
                        from: INBOX,
                        to: ARCHIVE,
                        via: "sync",
                        at: 1,
                        set_id: Some("oversized"),
                        label: None,
                    },
                    None,
                )
                .unwrap();
            store.finish_move(id, MoveState::Executed).unwrap();
        }
        assert!(execute_set(&core, "oversized").is_err());
        assert!(core
            .act_receipt(
                stagecoach_mcp::registry::ActInput::Undo {
                    set_id: "oversized".into()
                },
                &stagecoach_mcp::core::Ctx::new("cli")
            )
            .is_err());
        assert_eq!(store.recent_moves(100).unwrap().len(), SET_CAPACITY + 1);
        assert!(store
            .recent_moves(100)
            .unwrap()
            .iter()
            .all(|m| m.undone_by.is_none()));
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
}
