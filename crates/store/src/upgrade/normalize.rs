//! Historical payload conversion belongs to the offline copy, never runtime reads.
use super::{decode, encode, err, Result};
use rusqlite::{params, Transaction};
use serde_json::Value;
use stagecoach_types::{
    calendar::CalendarChange,
    matter::{Cache, QuestionKind, StoredQuestion},
};
use std::collections::BTreeSet;

fn kind(text: &str) -> QuestionKind {
    if text == "The to-do was deleted: not doing it, or deleted by mistake?" {
        QuestionKind::DeletedTodo
    } else {
        QuestionKind::TurnChange
    }
}

fn question(uid: &str, raw: &str) -> Result<StoredQuestion> {
    if !raw.trim_start().starts_with('{') {
        return Ok(kind(raw).question(format!("{uid}:{raw}"), raw.into()));
    }
    let mut value: Value = decode(raw.into())?;
    if value.get("kind").is_none_or(Value::is_null) {
        let text = value["text"]
            .as_str()
            .ok_or_else(|| err("legacy question has no text"))?;
        value["kind"] = serde_json::to_value(kind(text)).map_err(err)?;
    }
    serde_json::from_value(value).map_err(err)
}

fn calendar(raw: String) -> Result<CalendarChange> {
    let mut value: Value = decode(raw)?;
    if let Some(matter) = value.get_mut("undo").and_then(|v| v.get_mut("Matter")) {
        if !matter.get("steps").is_some_and(Value::is_array) {
            return Err(err(
                "legacy matter undo has no step history; reconcile its receipt before upgrading",
            ));
        }
        if let Some(previous) = matter.get("previous").and_then(Value::as_str) {
            let mut record: Value = decode(previous.into())?;
            if !record["question"].is_null() {
                let uid = record["matter"]["uid"]
                    .as_str()
                    .ok_or_else(|| err("legacy undo snapshot has no matter identity"))?;
                let raw = match &record["question"] {
                    Value::String(raw) => raw.clone(),
                    other => encode(other)?,
                };
                record["question"] = serde_json::to_value(question(uid, &raw)?).map_err(err)?;
            }
            // Validate the entire snapshot before publishing a copy.
            let _: stagecoach_types::matter::Record =
                serde_json::from_value(record.clone()).map_err(err)?;
            matter["previous"] = Value::String(encode(&record)?);
        }
    }
    let mut change: CalendarChange = serde_json::from_value(value).map_err(err)?;
    if change.involves_attendees() {
        change.undo = None;
    }
    Ok(change)
}

pub(super) fn run(tx: &Transaction<'_>) -> Result<()> {
    let mut stmt = tx
        .prepare("SELECT uid,open_question FROM matters WHERE open_question IS NOT NULL")
        .map_err(err)?;
    let rows = stmt
        .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))
        .map_err(err)?;
    for row in rows {
        let (uid, raw) = row.map_err(err)?;
        tx.execute(
            "UPDATE matters SET open_question=? WHERE uid=?",
            params![encode(&question(&uid, &raw)?)?, uid],
        )
        .map_err(err)?;
    }
    let mut stmt = tx
        .prepare("SELECT id,body FROM calendar_changes")
        .map_err(err)?;
    let rows = stmt
        .query_map([], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?)))
        .map_err(err)?;
    for row in rows {
        let (id, raw) = row.map_err(err)?;
        let normalized = calendar(raw).map_err(|e| err(format!("calendar receipt {id}: {e}")))?;
        tx.execute(
            "UPDATE calendar_changes SET body=? WHERE id=?",
            params![encode(&normalized)?, id],
        )
        .map_err(err)?;
    }
    let has_scope: bool = tx
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM settings WHERE key='matters.list_scope')",
            [],
            |r| r.get(0),
        )
        .map_err(err)?;
    if !has_scope {
        let mut inside = BTreeSet::new();
        let mut outside = BTreeSet::new();
        let mut stmt = tx
            .prepare("SELECT calendar,cache FROM matters")
            .map_err(err)?;
        let rows = stmt
            .query_map([], |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, Option<String>>(1)?))
            })
            .map_err(err)?;
        for row in rows {
            let (calendar, raw) = row.map_err(err)?;
            let cache: Cache = raw.map(decode).transpose()?.unwrap_or_default();
            if cache.todo.is_some_and(|t| t.calendar != calendar) {
                outside.insert(calendar);
            } else {
                inside.insert(calendar);
            }
        }
        if !inside.is_disjoint(&outside) {
            return Err(err(
                "legacy matter scope is ambiguous; run a census before upgrading",
            ));
        }
        tx.execute(
            "INSERT INTO settings(key,value) VALUES('matters.list_scope',?)",
            [encode(&inside)?],
        )
        .map_err(err)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::matter_store::{read, save};
    use stagecoach_types::matter::Answer;
    #[test]
    fn stored_question_formats_preserve_occurrence_and_allowed_answers() {
        let deleted = "The to-do was deleted: not doing it, or deleted by mistake?";
        for (raw, id, kind, answers) in [
            (
                deleted.to_owned(),
                format!("m:{deleted}"),
                QuestionKind::DeletedTodo,
                vec![Answer::Cancel, Answer::Restore],
            ),
            (
                "Imported wording".into(),
                "m:Imported wording".into(),
                QuestionKind::TurnChange,
                vec![Answer::Wait, Answer::KeepOpen],
            ),
            (
                serde_json::json!({"id":"previous","text":deleted,"answers":["cancel"]})
                    .to_string(),
                "previous".into(),
                QuestionKind::DeletedTodo,
                vec![Answer::Cancel],
            ),
            (
                serde_json::json!({"id":"new","kind":"turn_change","text":deleted,"answers":["keep_open"]}).to_string(),
                "new".into(),
                QuestionKind::TurnChange,
                vec![Answer::KeepOpen],
            ),
        ] {
            let dir = tempfile::tempdir().unwrap();
            let old = dir.path().join("old.db");
            let new = dir.path().join("new.db");
            let db = super::super::fixture(&old);
            db.execute("INSERT OR REPLACE INTO matters(uid,calendar,kind,state,open_question) VALUES ('m','Tasks','user_action','open',?)", [&raw]).unwrap();
            drop(db);
            super::super::db_upgrade(&old, &new).unwrap();
            let mut db = rusqlite::Connection::open(&new).unwrap();
            let record = read(&db).unwrap().pop().unwrap();
            let question = record.question.as_ref().unwrap();
            assert_eq!(question.kind, kind);
            assert_eq!(question.prompt.id, id);
            assert_eq!(question.prompt.answers, answers);

            save(&mut db, &record).unwrap();
            let stored: String = db.query_row("SELECT open_question FROM matters WHERE uid='m'", [], |row| row.get(0)).unwrap();
            let stored: serde_json::Value = serde_json::from_str(&stored).unwrap();
            assert_eq!(stored["kind"], serde_json::to_value(kind).unwrap());
            assert_eq!(read(&db).unwrap()[0].question, record.question);
        }
    }
    #[test]
    fn normalizes_nested_question_without_inventing_undo_steps() {
        let previous = serde_json::json!({
            "matter": {"uid":"m","title":"Task","kind":"user_action","state":"open","keys":[],"mails":[]},
            "calendar":"Tasks", "question":{"id":"occurrence","text":"Reply?","answers":["wait"]},
            "mem_pointer":null, "cache":{"todo":null,"mails":[],"outcomes":[]}
        });
        let mut change = serde_json::json!({
            "set_id":"s","id":1,"calendar":"Tasks","operation":"matter",
            "before":null,"proposed":null,"mutation":null,
            "undo":{"Matter":{"uid":"m","version":"v","steps":[2,3],"previous":previous.to_string()}},
            "reverses":null,"undone_by":null,"rejected":false
        });
        assert!(serde_json::from_value::<stagecoach_types::matter::Record>(previous).is_err());
        let normalized = calendar(change.to_string()).unwrap();
        let stagecoach_types::calendar::CalendarUndo::Matter {
            steps, previous, ..
        } = normalized.undo.unwrap()
        else {
            panic!("wrong undo")
        };
        assert_eq!(steps, vec![2, 3]);
        let record: stagecoach_types::matter::Record = decode(previous.unwrap()).unwrap();
        let question = record.question.unwrap();
        assert_eq!(question.kind, QuestionKind::TurnChange);
        assert_eq!(question.prompt.id, "occurrence");
        assert_eq!(question.prompt.answers, vec![Answer::Wait]);
        change["undo"]["Matter"]
            .as_object_mut()
            .unwrap()
            .remove("steps");
        assert!(calendar(change.to_string())
            .unwrap_err()
            .to_string()
            .contains("no step history"));

        let dir = tempfile::tempdir().unwrap();
        let old = dir.path().join("old.db");
        let new = dir.path().join("new.db");
        let db = super::super::fixture(&old);
        db.execute(
            "INSERT INTO calendar_changes(id,body,seq) VALUES(1,?,1)",
            [change.to_string()],
        )
        .unwrap();
        db.execute("UPDATE change_seq SET next=2", []).unwrap();
        drop(db);
        let before = std::fs::read(&old).unwrap();
        assert!(super::super::db_upgrade(&old, &new)
            .unwrap_err()
            .to_string()
            .contains("receipt 1"));
        assert!(!new.exists());
        assert_eq!(std::fs::read(&old).unwrap(), before);
    }
    fn event(calendar: &str) -> Value {
        serde_json::json!({"id":"item","uid":"u","recurring":false,"component":"todo",
            "sequence":0,"calendar":calendar,"title":"Task","attendees":[],"busy":false})
    }

    #[test]
    fn migration_persists_attendee_protection_for_every_read_path() {
        use stagecoach_types::Store;
        let dir = tempfile::tempdir().unwrap();
        let old = dir.path().join("old.db");
        let new = dir.path().join("new.db");
        let db = super::super::fixture(&old);
        let mut invited = event("Tasks");
        invited["attendees"] =
            serde_json::json!([{"address":"mailto:guest@example.test","status":null}]);
        let change = serde_json::json!({
            "id":1,"set_id":"s","calendar":"Tasks","operation":"create",
            "before":null,"proposed":{"event":invited,"source":"synthetic invitation"},
            "mutation":{"state":"applied","object_id":"item","event":null},
            "undo":{"Created":{"calendar":"Tasks","id":"item","revision":"r"}},
            "reverses":null,"undone_by":null,"rejected":false
        });
        db.execute(
            "INSERT INTO calendar_changes(id,body,set_id,seq,finished) VALUES(1,?,'s',1,1)",
            [change.to_string()],
        )
        .unwrap();
        db.execute("UPDATE change_seq SET next=2", []).unwrap();
        drop(db);
        super::super::db_upgrade(&old, &new).unwrap();
        let store = crate::SqliteStore::open_read_only(&new).unwrap();
        let receipt = store.calendar_change(1).unwrap().unwrap();
        assert!(receipt.undo.is_none());
        assert_eq!(receipt.proposed.unwrap().source, "synthetic invitation");
        assert!(store.calendar_changes().unwrap()[0].undo.is_none());
        assert!(
            matches!(&store.changes(Some("s"), "owner").unwrap()[0], stagecoach_types::ChangeRecord::Calendar(c) if c.undo.is_none())
        );
        let original = rusqlite::Connection::open(&old).unwrap();
        let raw: String = original
            .query_row("SELECT body FROM calendar_changes", [], |r| r.get(0))
            .unwrap();
        assert!(serde_json::from_str::<Value>(&raw).unwrap()["undo"].is_object());
    }

    #[test]
    fn migration_preserves_scope_or_refuses_conflicting_legacy_observations() {
        use stagecoach_types::Store;
        for mode in ["missing", "existing", "conflicting"] {
            let dir = tempfile::tempdir().unwrap();
            let old = dir.path().join("old.db");
            let new = dir.path().join("new.db");
            let db = super::super::fixture(&old);
            db.execute("INSERT INTO matters(uid,calendar,kind,state) VALUES('a','Tasks','user_action','open')", []).unwrap();
            let outside = if mode == "conflicting" {
                "Tasks"
            } else {
                "Outside"
            };
            let observed = if mode == "conflicting" {
                "Former"
            } else {
                "Tasks"
            };
            let cache = serde_json::json!({"todo":event(observed),"mails":[],"outcomes":[]});
            db.execute("INSERT INTO matters(uid,calendar,kind,state,cache) VALUES('b',?,'waiting','open',?)", params![outside,cache.to_string()]).unwrap();
            if mode == "existing" {
                db.execute(
                    "INSERT INTO settings(key,value) VALUES('matters.list_scope',?)",
                    [r#"["Explicit"]"#],
                )
                .unwrap();
            }
            drop(db);
            let result = super::super::db_upgrade(&old, &new);
            if mode == "conflicting" {
                assert!(result
                    .unwrap_err()
                    .to_string()
                    .contains("scope is ambiguous"));
                assert!(!new.exists());
            } else {
                result.unwrap();
                let store = crate::SqliteStore::open_read_only(&new).unwrap();
                let expected = if mode == "existing" {
                    "Explicit"
                } else {
                    "Tasks"
                };
                assert_eq!(
                    store.matter_census().unwrap().calendars,
                    [expected.to_owned()].into_iter().collect()
                );
            }
        }
    }
}
