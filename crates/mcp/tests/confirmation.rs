mod support;
use serde_json::json;
use stagecoach_journal::testing::FakeMail;
use stagecoach_mcp::{
    core::{Core, Ctx},
    registry::ChangesInput,
};
use stagecoach_store::SqliteStore;
use std::sync::{Arc, Barrier};
use support::*;
fn prepare(c: &Core, x: &Ctx) -> (String, String) {
    let p = c.send(draft(), x).unwrap();
    let id = p["pending_id"].as_str().unwrap().to_owned();
    let token = c.confirmation_preview(&x.subject, &id).unwrap().1;
    (id, token)
}
#[test]
fn edit_replaces_row_tokens_are_stable_and_exact_content_is_sent_once() {
    let dir = tempfile::tempdir().unwrap();
    let mail = Arc::new(FakeMail::default());
    let c = Core::new(
        Mail(mail.clone()),
        SqliteStore::open(dir.path().join("db")).unwrap(),
        vec![],
    );
    let x = ctx();
    let (id, token) = prepare(&c, &x);
    assert_eq!(c.confirmation_preview("owner", &id).unwrap().1, token);
    let a = json!({"pending_id":id,"card_token":token,"action":"confirm"});
    assert!(c.apply(a.clone(), &Ctx::new("other")).is_err());
    assert!(mail.sent().is_empty());
    let edited = c
        .apply(
            json!({"pending_id":id,"card_token":token,"action":"edit","body":"Edited exactly"}),
            &x,
        )
        .unwrap();
    let next = edited["pending_id"].as_str().unwrap();
    assert_ne!(next, id);
    assert!(c.apply(a, &x).is_err());
    let token = c.confirmation_preview("owner", next).unwrap().1;
    let a = json!({"pending_id":next,"card_token":token,"action":"confirm"});
    assert_eq!(c.apply(a.clone(), &x).unwrap()["state"], "confirmed");
    assert!(c.apply(a, &x).is_err());
    assert_eq!(mail.sent().len(), 1);
    assert_eq!(mail.sent()[0].body, "Edited exactly");
    let shown = c
        .changes(
            ChangesInput {
                pending_id: None,
                set_id: Some(x.set_id),
            },
            &ctx(),
        )
        .unwrap()
        .to_string();
    assert!(!shown.contains(&token));
    assert!(!shown.contains("token_hash"));
}
#[test]
fn expiry_discard_wrong_token_and_uncertain_submission_never_replay() {
    for mode in ["expire", "discard", "wrong", "uncertain"] {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("db");
        let mail = Arc::new(FakeMail::default());
        let x = ctx();
        let c = Core::new(
            Mail(mail.clone()),
            SqliteStore::open(&path).unwrap(),
            vec![],
        );
        let (id, token) = prepare(&c, &x);
        if mode == "expire" {
            rusqlite::Connection::open(&path)
                .unwrap()
                .execute("UPDATE outbox SET expires=0", [])
                .unwrap();
        }
        if mode == "uncertain" {
            mail.fail_send();
        }
        let a = json!({"pending_id":id,"card_token":if mode=="wrong" {"wrong"} else {&token},"action":if mode=="discard" {"discard"} else {"confirm"}});
        let result = c.apply(a.clone(), &x);
        if ["expire", "wrong"].contains(&mode) {
            assert!(result.is_err());
        } else {
            assert_eq!(
                result.unwrap()["state"],
                if mode == "uncertain" {
                    "unverified"
                } else {
                    "discarded"
                }
            );
        }
        drop(c);
        let c = Core::new(
            Mail(mail.clone()),
            SqliteStore::open(&path).unwrap(),
            vec![],
        );
        assert!(c.apply(a, &x).is_err());
        assert_eq!(mail.sent().len(), usize::from(mode == "uncertain"));
    }
}
#[test]
fn closing_a_set_blocks_existing_send_tokens_but_allows_discard() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("db");
    let mail = Arc::new(FakeMail::default());
    let owner = ctx();
    let client = Core::new(
        Mail(mail.clone()),
        SqliteStore::open(&path).unwrap(),
        vec![],
    );
    let store = SqliteStore::open(&path).unwrap();
    let (first, first_token) = prepare(&client, &owner);
    let (second, second_token) = prepare(&client, &owner);
    assert!(stagecoach_store::close_set(&store, &owner.set_id, "other", 1).is_err());
    let confirm = |id: &str, token: &str| {
        client.apply(
            json!({"pending_id":id,"card_token":token,"action":"confirm"}),
            &owner,
        )
    };
    assert_eq!(confirm(&first, &first_token).unwrap()["state"], "confirmed");
    stagecoach_store::close_set(&store, &owner.set_id, &owner.subject, 2).unwrap();
    assert!(client.apply(
        json!({"pending_id":second,"card_token":second_token,"action":"edit","body":"replacement"}),
        &owner,
    ).is_err());
    let (preview, token) = client
        .confirmation_preview(&owner.subject, &second)
        .unwrap();
    assert_eq!(token, second_token);
    assert_eq!(preview["confirmation_available"], false);
    assert_eq!(preview["editable"], false);
    let recent = client.changes(ChangesInput::default(), &owner).unwrap();
    assert!(recent["pending"].as_array().unwrap().is_empty());
    assert!(recent["sets"][0]["label"]
        .as_str()
        .unwrap()
        .contains("closed for confirmation"));
    assert!(confirm(&second, &second_token).is_err());
    assert_eq!(mail.sent().len(), 1);
    assert_eq!(
        client
            .apply(
                json!({"pending_id":second,"card_token":second_token,"action":"discard"}),
                &owner
            )
            .unwrap()["state"],
        "discarded"
    );
}

#[test]
fn concurrent_connections_claim_before_send_once() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("db");
    let mail = Arc::new(FakeMail::default());
    let x = ctx();
    let c = Core::new(
        Mail(mail.clone()),
        SqliteStore::open(&path).unwrap(),
        vec![],
    );
    let (id, token) = prepare(&c, &x);
    drop(c);
    let barrier = Arc::new(Barrier::new(2));
    let threads: Vec<_> = (0..2)
        .map(|_| {
            let c = Core::new(
                Mail(mail.clone()),
                SqliteStore::open(&path).unwrap(),
                vec![],
            );
            let b = barrier.clone();
            let x = x.clone();
            let a = json!({"pending_id":id,"card_token":token,"action":"confirm"});
            std::thread::spawn(move || {
                b.wait();
                c.apply(a, &x).is_ok()
            })
        })
        .collect();
    assert_eq!(
        threads
            .into_iter()
            .map(|t| usize::from(t.join().unwrap()))
            .sum::<usize>(),
        1
    );
    assert_eq!(mail.sent().len(), 1);
}
#[test]
fn crash_after_claim_stays_sending_without_replay() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("db");
    let mail = Arc::new(FakeMail::default());
    let x = ctx();
    let c = Core::new(
        Mail(mail.clone()),
        SqliteStore::open(&path).unwrap(),
        vec![],
    );
    let (id, token) = prepare(&c, &x);
    drop(c);
    rusqlite::Connection::open(&path)
        .unwrap()
        .execute(
            "UPDATE outbox SET state='sending',token_hash=NULL WHERE id=?",
            [&id],
        )
        .unwrap();
    let c = Core::new(
        Mail(mail.clone()),
        SqliteStore::open(&path).unwrap(),
        vec![],
    );
    assert!(c
        .apply(
            json!({"pending_id":id,"card_token":token,"action":"confirm"}),
            &x
        )
        .is_err());
    assert!(mail.sent().is_empty());
}

#[test]
fn confirmation_reason_is_returned_once_and_never_written_to_storage() {
    use stagecoach_mcp::{
        calendar::Backend,
        confirmation::{ApplyAction, ApplyInput, CalendarConfirmation, MailWorkflow},
    };
    use stagecoach_types::Store;
    let store = stagecoach_store::SqliteStore::in_memory().unwrap();
    let mail = FakeMail::default();
    let workflow = MailWorkflow {
        store: &store,
        writer: &mail,
    };
    let pending = workflow
        .pending_calendar(
            "owner",
            "set",
            CalendarConfirmation {
                calendar_write: stagecoach_journal::calendar::Write::Create(event()),
                before: None,
                proposed: Some(event()),
                operation: "create".into(),
            },
            100,
        )
        .unwrap();
    let id = pending.pending_id.as_str();
    let (_, token) = workflow.confirmation_preview("owner", id, 101).unwrap();
    let fake = calendar();
    *fake.next_mutation.borrow_mut() = Some(Err(
        stagecoach_types::calendar::CalendarError::Conflict("changed".into()),
    ));
    let backend: Backend = std::sync::Mutex::new(Box::new(fake));
    let result = workflow
        .apply(
            "owner",
            ApplyInput {
                pending_id: id.into(),
                action: ApplyAction::Confirm,
                card_token: token,
                body: None,
            },
            || 102,
            Some(&backend),
        )
        .unwrap();
    let result = serde_json::to_value(result).unwrap();
    assert!(result["result"]["error"]
        .as_str()
        .unwrap()
        .contains("revision conflict"));
    assert!(store.outbox(id).unwrap().unwrap().result.is_none());
    let later = workflow.show("owner", id, 103).unwrap();
    let later = serde_json::to_value(later).unwrap();
    assert_eq!(later["state"], "rejected");
    assert!(later["result"].is_null());
}
