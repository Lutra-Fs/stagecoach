use crate::support;
use serde_json::json;
use stagecoach_journal::testing::FakeMail;
use stagecoach_mcp::{
    core::{Core, Ctx},
    registry::ChangesInput,
};
use stagecoach_store::SqliteStore;
use stagecoach_types::Store;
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
    assert!(store.close_set(&owner.set_id, "other", 1).is_err());
    let confirm = |id: &str, token: &str| {
        client.apply(
            json!({"pending_id":id,"card_token":token,"action":"confirm"}),
            &owner,
        )
    };
    assert_eq!(confirm(&first, &first_token).unwrap()["state"], "confirmed");
    store.close_set(&owner.set_id, &owner.subject, 2).unwrap();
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
                to: None,
                subject: None,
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

/// A reply takes its recipient and subject from the mail it answers, but only where the
/// caller left them empty: a recipient or subject the caller named is theirs to keep.
#[test]
fn a_reply_takes_recipient_and_subject_from_the_mail_only_where_they_are_empty() {
    let mut original = message(7);
    original.envelope.from_addr = "sender@example.test".into();
    original.envelope.subject = "Kitchen bench quote".into();
    let mail = Arc::new(FakeMail::new([original]));
    let c = Core::new(
        Mail(mail.clone()),
        SqliteStore::in_memory().unwrap(),
        vec![],
    );
    let x = ctx();
    let reply = |to: &str, subject: &str| {
        c.send(
            json!({"to":to,"subject":subject,"body":"Thanks","reply_key":"7@fixture","reply_folder":"Inbox"}),
            &x,
        )
        .unwrap()
    };
    let derived = reply("", "");
    assert_eq!(derived["to"], json!("sender@example.test"));
    assert_eq!(derived["subject"], json!("Re: Kitchen bench quote"));
    let named = reply("builder@example.test", "Bench: the measurements");
    assert_eq!(named["to"], json!("builder@example.test"));
    assert_eq!(named["subject"], json!("Bench: the measurements"));
    // A subject that already is a reply is kept as it is.
    let mut thread = message(8);
    thread.envelope.from_addr = "sender@example.test".into();
    thread.envelope.subject = "Re: Bench".into();
    mail.insert(thread);
    let again = c
        .send(
            json!({"to":"","subject":"","body":"Thanks","reply_key":"8@fixture","reply_folder":"Inbox"}),
            &x,
        )
        .unwrap();
    assert_eq!(again["subject"], json!("Re: Bench"));
    // Confirming the named reply sends exactly what the caller chose.
    let id = named["pending_id"].as_str().unwrap();
    let token = c.confirmation_preview("owner", id).unwrap().1;
    c.apply(
        json!({"pending_id":id,"card_token":token,"action":"confirm"}),
        &x,
    )
    .unwrap();
    assert_eq!(mail.sent().last().unwrap().to, "builder@example.test");
    assert_eq!(
        mail.sent().last().unwrap().subject,
        "Bench: the measurements"
    );
}

/// An edit may change the recipient and the subject as well as the body, naming only what
/// changes; the edited item is a fresh confirmation with a fresh token, and the old one is spent.
#[test]
fn edit_changes_recipient_subject_or_body_by_name_and_mints_a_fresh_confirmation() {
    let mail = Arc::new(FakeMail::default());
    let c = Core::new(
        Mail(mail.clone()),
        SqliteStore::in_memory().unwrap(),
        vec![],
    );
    let x = ctx();
    let (id, token) = prepare(&c, &x);
    assert!(matches!(
        c.apply(
            json!({"pending_id":id,"card_token":token,"action":"edit"}),
            &x,
        ),
        Err(stagecoach_mcp::registry::FunctionError::InvalidArguments)
    ));
    // The old token still works: nothing was consumed by the refused edit.
    let edited = c
        .apply(
            json!({"pending_id":id,"card_token":token,"action":"edit","to":"other@example.test"}),
            &x,
        )
        .unwrap();
    let next = edited["pending_id"].as_str().unwrap();
    assert_ne!(next, id);
    assert_eq!(edited["to"], json!("other@example.test"));
    assert_eq!(edited["subject"], json!("Hello"));
    assert_eq!(edited["body"], json!("Exact body"));
    assert!(c
        .apply(
            json!({"pending_id":id,"card_token":token,"action":"confirm"}),
            &x,
        )
        .is_err());
    // A second edit renames the subject and keeps the rest.
    let token2 = c.confirmation_preview("owner", next).unwrap().1;
    let edited = c
        .apply(
            json!({"pending_id":next,"card_token":token2,"action":"edit","subject":"Renamed"}),
            &x,
        )
        .unwrap();
    let last = edited["pending_id"].as_str().unwrap();
    assert_eq!(edited["subject"], json!("Renamed"));
    assert_eq!(edited["to"], json!("other@example.test"));
    assert_eq!(edited["body"], json!("Exact body"));
    // Recipient and subject are edit-only: they refuse confirm and discard outright.
    let token3 = c.confirmation_preview("owner", last).unwrap().1;
    for action in ["confirm", "discard"] {
        assert!(matches!(
            c.apply(
                json!({"pending_id":last,"card_token":token3,"action":action,"to":"x@example.test"}),
                &x,
            ),
            Err(stagecoach_mcp::registry::FunctionError::InvalidArguments)
        ));
    }
    // An edit that names no field, or an empty recipient, changes nothing.
    assert!(matches!(
        c.apply(
            json!({"pending_id":last,"card_token":token3,"action":"edit","to":"  "}),
            &x,
        ),
        Err(stagecoach_mcp::registry::FunctionError::InvalidArguments)
    ));
    let token3 = c.confirmation_preview("owner", last).unwrap().1;
    c.apply(
        json!({"pending_id":last,"card_token":token3,"action":"confirm"}),
        &x,
    )
    .unwrap();
    let sent = mail.sent().last().cloned().unwrap();
    assert_eq!(
        (sent.to.as_str(), sent.subject.as_str(), sent.body.as_str()),
        ("other@example.test", "Renamed", "Exact body")
    );
    // Only one of the three rows ever waited: each edit replaced its predecessor.
    let waiting = c
        .store()
        .pending_outbox(None, "owner", i64::MAX)
        .unwrap()
        .len();
    assert_eq!(waiting, 0);
}
