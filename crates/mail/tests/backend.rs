use crate::{server::Imap, smtp::smtp};
use stagecoach_mail::{mail_key, parse_message};
use stagecoach_types::*;
#[test]
fn mail_key_normalizes_parseable_ids_to_the_exact_identity() {
    // Brackets and surrounding space go; case, quoting, comments and domain literals
    // are read exactly, so two quoted local parts stay two identities.
    for literal in ["127.0.0.1", "IPv6:2001:db8::1"] {
        let id = format!("a@[{literal}]");
        assert_eq!(mail_key(Some(&format!("<{id}>")), "", "", ""), MailKey(id));
    }
    for (raw, expected) in [
        ("<Ab.c+1@example.test>", "Ab.c+1@example.test"),
        (" Ab.c+1@example.test ", "Ab.c+1@example.test"),
        (r#"<"a"@example.test>"#, r#""a"@example.test"#),
        (r#"<"b"@example.test>"#, r#""b"@example.test"#),
        (r#"<"a@b"@example.test>"#, r#""a@b"@example.test"#),
        (r#"<"a\"b".c@example.test>"#, r#""a\"b".c@example.test"#),
        (
            "(outside) <a(nested (comment)) . b @ example (domain) . test> (end)",
            "a.b@example.test",
        ),
        ("<a\r\n \t(comment)@example.test>", "a@example.test"),
        ("<a@[]>", "a@[]"),
    ] {
        assert_eq!(mail_key(Some(raw), "", "", "").0, expected, "{raw}");
    }
    assert_ne!(
        mail_key(Some(r#"<"a"@example.test>"#), "same", "same", "same"),
        mail_key(Some(r#"<"b"@example.test>"#), "same", "same", "same")
    );
}
#[test]
fn mail_key_falls_back_to_a_digest_for_malformed_or_injected_ids() {
    // The fallback is a digest of the envelope's other fields with exact separators.
    assert_eq!(
        mail_key(None, "date", "from", "subject").0,
        "sha256:54caba2b00b033ad4a447f29447c21f5c95349004b7bfeab68f2a1f48ac090f9"
    );
    let fallback = mail_key(None, "date", "from", "subject");
    for id in [
        "",
        "<>",
        "a",
        "a@",
        "@b",
        "<a@b",
        "a@b>",
        "<<a@b>>",
        "a@@b",
        "a b@c",
        "a\n@b",
        ".a@b",
        "a..b@c",
        "a@b.",
        "<a@b> <c@d>",
        r#"<"unterminated@example.test>"#,
        "<a(unclosed@example.test>",
        "<a)@example.test>",
        "<a(comment)b@example.test>",
        "<a@b> trailing",
        "<a\r\n@b>",
        "<a@b>\r\nSubject: injected",
        "<a@[nested[domain]]>",
    ] {
        assert_eq!(
            mail_key(Some(id), "date", "from", "subject"),
            fallback,
            "{id:?}"
        );
    }
}

fn at(id: &str) -> Location {
    Location {
        folder: INBOX.into(),
        id: id.into(),
    }
}
#[test]
fn read_only_census_batch_and_search() {
    let server = Imap::new();
    server.add(1, INBOX, "one");
    server.add(2, INBOX, "two");
    server.add(3, INBOX, "three");
    server.state().mail.get_mut(&3).unwrap().1 = "Subject: unknown\r\n\r\nbody".into();
    let mail = server.backend();
    assert_eq!(
        mail.folders().unwrap(),
        [INBOX, ARCHIVE, "Trash", "Sent", "Drafts", "Finance", "A&B"]
    );
    let rows = mail.list(INBOX, usize::MAX).unwrap();
    assert_eq!(
        rows.iter().map(|e| e.at.id.as_str()).collect::<Vec<_>>(),
        ["2", "1", "3"]
    );
    assert!(rows[0].seen && !rows[0].flagged);
    assert_eq!(rows[0].from_name, "Sender");
    let key = MailKey("one@example.test".into());
    assert_eq!(mail.find(INBOX, &key).unwrap(), Some(at("1")));
    assert!(server
        .state()
        .calls
        .last()
        .unwrap()
        .starts_with("UID FETCH 1 ("));
    assert!(mail
        .find(INBOX, &MailKey("ONE@example.test".into()))
        .unwrap()
        .is_none());
    assert_eq!(mail.find(INBOX, &rows[2].key).unwrap(), Some(at("3")));
    assert_eq!(
        server
            .state()
            .calls
            .iter()
            .filter(|s| *s == "UID SEARCH ALL")
            .count(),
        2
    );
    assert_eq!(mail.find("Sent", &key).unwrap(), None);
    let batch = mail.read_batch(&[at("2"), at("404"), at("1")]);
    assert_eq!(batch[0].as_ref().unwrap().body_text, "body");
    assert!(matches!(batch[1], Err(BackendError::NotFound(_))));
    assert_eq!(batch[2].as_ref().unwrap().envelope.key, key);
    let query = "from Alice and to Bob and subject a\"b and before 2026-01-01 \
        and after 2025-01-01 and body test and words";
    assert_eq!(mail.search(INBOX, query, 2).unwrap().len(), 2);
    assert!(mail.search(INBOX, "subject x\r\nA LOGOUT", 1).is_err());
    assert!(mail.read(&at("1:*")).is_err());
    let calls = server.state().calls.join("\n");
    assert!(calls.contains("UID SEARCH FROM \"Alice\" TO \"Bob\" SUBJECT \"a\\\"b\" BEFORE 01-Jan-2026 SINCE 01-Jan-2025 BODY \"test\" TEXT \"words\""),"{calls}");
    assert_eq!(calls.matches("LOGIN ").count(), 1);
    assert!(calls.contains("UID SEARCH HEADER Message-ID \"one@example.test\""));
    assert!(calls.contains("UID FETCH 1,2 (UID FLAGS BODY.PEEK[])"));
    assert!(!calls.contains("SELECT") && !calls.contains("STORE") && !calls.contains("BODY["));
    server.add(4, INBOX, "one");
    assert!(mail.find_envelope(INBOX, &key).is_err());
    server.state().omit = true;
    assert!(matches!(
        mail.list(INBOX, usize::MAX),
        Err(BackendError::Service(_))
    ));
    server.state().omit = false;
    server.state().oversized = true;
    assert!(matches!(
        mail.read(&at("1")),
        Err(BackendError::Unreadable(_))
    ));
}
#[test]
fn malformed_sent_headers_are_counted_only_for_recent_sent() {
    let s = Imap::new();
    s.add(1, "Sent", "one");
    s.state().mail.insert(2, ("Sent".into(), String::new()));
    assert!(s.backend().list("Sent", usize::MAX).is_err());
    let (rows, n) = s.backend().recent_sent(20).unwrap();
    assert_eq!((rows.len(), n), (1, 1));
}
#[test]
fn mime_html_threading_inline_images_and_files() {
    let raw=concat!("From: A <a@example.test>\r\nList-Id: Friends\r\n <friends.example.test>\r\nIn-Reply-To: <parent@example.test>\r\nReferences: <first@example.test> <parent@example.test>\r\nContent-Type: multipart/mixed; boundary=b\r\n\r\n",
        "--b\r\nContent-Type: text/html\r\n\r\n<b>Hello</b>\r\n",
        "--b\r\nContent-Type: image/png\r\nContent-Disposition: inline; filename=logo.png\r\n\r\na\r\n",
        "--b\r\nContent-Type: image/png\r\nContent-Disposition: attachment; filename=file.png\r\n\r\nb\r\n",
        "--b\r\nContent-Type: application/pdf\r\nContent-Disposition: inline; filename=doc.pdf\r\n\r\nc\r\n",
        "--b\r\nContent-Type: text/plain\r\nContent-Disposition: attachment; filename=note.txt\r\n\r\nnote\r\n--b--\r\n");
    let msg = parse_message(raw.as_bytes(), INBOX, 1, false, true).unwrap();
    assert!(msg.body_text.contains("Hello") && !msg.body_text.contains("<b>"));
    assert!(msg.envelope.flagged && msg.envelope.has_attachment);
    assert_eq!(msg.list_id.unwrap(), "Friends <friends.example.test>");
    assert_eq!(msg.references.len(), 2);
    assert_eq!(msg.in_reply_to[0].0, "parent@example.test");
    assert_eq!(
        msg.attachments
            .iter()
            .map(|a| a.filename.as_str())
            .collect::<Vec<_>>(),
        ["file.png", "doc.pdf", "note.txt"]
    );
    assert_eq!(msg.attachments[2].text.as_deref(), Some("note"));
}
#[test]
fn move_only_selected_uids_and_require_a_target() {
    let s = Imap::new();
    for id in 1..=3 {
        s.add(id, INBOX, &id.to_string())
    }
    let m = s.backend();
    assert!(m.move_mail(&at("1"), "Missing").is_err());
    m.move_mails(INBOX, &["1".into(), "2".into()], ARCHIVE)
        .unwrap();
    drop(m);
    let m = s.backend();
    s.state().no_move = true;
    m.move_mail(&at("3"), ARCHIVE).unwrap();
    let calls = s.state().calls.join("\n");
    for cmd in [
        "UID MOVE 1,2 \"Archive\"",
        "UID COPY 3 \"Archive\"",
        "UID STORE 3 +FLAGS.SILENT (\\Deleted)",
        "UID EXPUNGE 3",
    ] {
        assert!(calls.contains(cmd), "{calls}")
    }
}
fn reply() -> MailComposition {
    MailComposition {
        to: "reader@example.test".into(),
        subject: "Hello".into(),
        body: "Approved body".into(),
        reply_key: Some("parent@example.test".into()),
        reply_folder: Some(INBOX.into()),
    }
}
#[test]
fn drafts_are_threaded_and_deleted_by_unique_identity() {
    let s = Imap::new();
    s.add(1, INBOX, "parent");
    s.state()
        .mail
        .get_mut(&1)
        .unwrap()
        .1
        .insert_str(0, "References: <first@example.test>\r\n");
    let m = s.backend();
    let draft = m.save_draft(&reply()).unwrap();
    let raw = s.state().mail[&2].1.clone();
    assert!(
        raw.contains("References: <first@example.test> <parent@example.test>"),
        "{raw}"
    );
    assert!(raw.contains(&format!("Message-ID: <{}>", draft.key.0)));
    assert!(s
        .state()
        .calls
        .iter()
        .any(|c| c.starts_with("APPEND \"Drafts\" (\\Draft \\Seen)")));
    s.state().mail.insert(3, ("Drafts".into(), raw));
    assert!(m.delete_draft(&draft).is_err());
    assert_eq!(s.state().mail[&2].0, "Drafts");
    s.state().mail.remove(&3);
    m.delete_draft(&draft).unwrap();
    m.delete_draft(&draft).unwrap();
    assert_eq!(s.state().mail[&2].0, "Trash");
    s.state().disconnect_append = true;
    assert!(matches!(
        m.save_draft(&reply()),
        Err(BackendError::Service(_))
    ));
    assert_eq!(
        s.state()
            .calls
            .iter()
            .filter(|c| c.starts_with("APPEND"))
            .count(),
        2
    );
}
#[test]
fn smtp_submits_once_even_on_lost_ack() {
    for lost in [false, true] {
        let mut s = Imap::new();
        s.add(1, INBOX, "parent");
        assert!(s.backend().send(&reply()).is_err());
        let (port, captured) = smtp(lost);
        s.config.smtp_host = Some("127.0.0.1".into());
        s.config.smtp_port = port;
        let m = s.backend();
        assert!(m
            .send(&MailComposition {
                subject: "x\r\nBcc: injected".into(),
                ..reply()
            })
            .is_err());
        let result = m.send(&reply());
        if lost {
            assert!(matches!(result, Err(BackendError::Service(_))))
        } else {
            result.unwrap()
        }
        let data = captured.lock().unwrap();
        assert_eq!(data.len(), 1);
        assert!(data[0].contains("In-Reply-To: <parent@example.test>"));
        assert!(data[0].ends_with("\r\n\r\nApproved body\r\n.\r\n"));
    }
}
#[test]
fn rejects_unsafe_credentials() {
    use std::os::unix::fs::{symlink, PermissionsExt};
    let mut s = Imap::new();
    let file = s.config.secret_file.clone();
    let dir = s.path().to_path_buf();
    let link = dir.join("link");
    symlink(&file, &link).unwrap();
    // A symlink into a group-writable directory is rejected regardless of host umask.
    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o775)).unwrap();
    s.config.secret_file = link.clone();
    assert!(s.backend().folders().is_err());
    assert!(s.state().calls.is_empty());
    // A symlink into an owner-only-writable directory is accepted.
    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).unwrap();
    assert!(s.backend().folders().is_ok());
    let calls_after_allowed = s.state().calls.len();
    assert!(calls_after_allowed > 0);
    // Any group/other permission on the secret file itself is rejected before connecting.
    s.config.secret_file = file.clone();
    std::fs::set_permissions(file, std::fs::Permissions::from_mode(0o644)).unwrap();
    assert!(s.backend().folders().is_err());
    assert_eq!(s.state().calls.len(), calls_after_allowed);
}

#[test]
fn defaults_custom_sent_and_non_ascii_mailbox_names() {
    let mut server = Imap::new();
    server.config.sent = "Outbox".into();
    server.add(1, "Outbox", "sent");
    let mail = server.backend();
    assert_eq!(mail.recent_sent(1).unwrap().0[0].at.folder, "Outbox");
    assert_eq!(
        stagecoach_mail::encode_mailbox("A&B/台北").unwrap(),
        "A&-B/&U,BTFw-"
    );
    assert!(stagecoach_mail::encode_mailbox("x\r\ny").is_err());
    assert!(mail.list(INBOX, 0).unwrap().is_empty());
    assert_eq!(
        server
            .state()
            .calls
            .iter()
            .filter(|s| s.starts_with("EXAMINE"))
            .count(),
        1
    );
}

#[test]
fn read_rejects_excessive_structure_and_unfolds_html_alternative() {
    let mut raw = "Content-Type: multipart/alternative; boundary=b\r\n\r\n".to_owned();
    raw.push_str("--b\r\nContent-Type: text/plain\r\n\r\n\r\n--b\r\nContent-Type: text/html\r\n\r\n<p>Alternative</p>\r\n--b--\r\n");
    let msg = parse_message(raw.as_bytes(), INBOX, 7, false, false).unwrap();
    assert_eq!(msg.body_text.trim(), "Alternative");
    let parts = "--b\r\nContent-Type: text/plain\r\n\r\ntext\r\n".repeat(513);
    let large = format!("Content-Type: multipart/mixed; boundary=b\r\n\r\n{parts}--b--\r\n");
    assert!(matches!(
        parse_message(large.as_bytes(), INBOX, 8, false, false),
        Err(BackendError::Unreadable(_))
    ));
}
#[test]
fn large_mail_fetches_only_text_and_headers_preserve_threading() {
    let s = Imap::new();
    s.add(1, INBOX, "big");
    s.state().large = true;
    s.state()
        .mail
        .get_mut(&1)
        .unwrap()
        .1
        .insert_str(0, "References: <prior@x>\r\n");
    let m = s.backend();
    let headers = m.read_headers_batch(INBOX, &[at("1")]).unwrap();
    assert_eq!(headers[0].references[0].0, "prior@x");
    assert!(headers[0].body_text.is_empty());
    let mail = m.read(&at("1")).unwrap();
    assert_eq!(mail.body_text, "body");
    assert!(mail.has_unread_attachments());
    assert_eq!(mail.attachments[0].filename, "invoice.pdf");
    assert_eq!(mail.attachments[0].content_type, "application/pdf");
    let calls = s.state().calls.join("\n");
    assert!(!calls.contains("BODY.PEEK[]") && !calls.contains("BODY.PEEK[2]"));
    assert_eq!(calls.matches("LOGIN ").count(), 1);
}
#[test]
fn reuse_capabilities_reconnect_reads_and_fall_back_on_rejected_search() {
    let server = Imap::new();
    server.add(1, INBOX, "first");
    server.add(2, INBOX, "second");
    let m = server.backend();
    m.move_mail(&at("1"), ARCHIVE).unwrap();
    m.move_mail(&at("2"), ARCHIVE).unwrap();
    let calls = server.state().calls.join("\n");
    for command in ["LOGIN ", "LIST ", "CAPABILITY"] {
        assert_eq!(calls.matches(command).count(), 1)
    }
    server.state().disconnect_once = true;
    assert_eq!(m.list(ARCHIVE, 2).unwrap().len(), 2);
    assert_eq!(server.state().calls.join("\n").matches("LOGIN ").count(), 2);
    server.state().reject_search = true;
    assert!(m
        .find(ARCHIVE, &MailKey("first@example.test".into()))
        .unwrap()
        .is_some());
    assert!(server
        .state()
        .calls
        .iter()
        .rev()
        .take(2)
        .any(|c| c == "UID SEARCH ALL"));
}
