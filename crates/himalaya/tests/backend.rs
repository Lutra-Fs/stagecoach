use serde_json::{json, Value};
use stagecoach_himalaya::{
    mail_key, CommandOutput, CommandRunner, Config, Himalaya, ProcessRunner,
};
use stagecoach_types::{BackendError, Location, MailBackend, MailKey};
use std::{
    cell::RefCell,
    collections::VecDeque,
    path::Path,
    time::{Duration, Instant},
};

const ENVELOPES: &str = include_str!("fixtures/envelopes.json");
const MESSAGE: &str = include_str!("fixtures/message.json");
const FOLDERS: &str = include_str!("fixtures/folders.json");

struct Fake {
    responses: RefCell<VecDeque<(Vec<String>, CommandOutput)>>,
}
impl CommandRunner for Fake {
    fn run(
        &self,
        binary: &Path,
        args: &[String],
        timeout: Duration,
    ) -> Result<CommandOutput, BackendError> {
        assert_eq!(binary, Path::new("/invented/himalaya"));
        assert_eq!(timeout, Duration::from_secs(3));
        let (expected, output) = self
            .responses
            .borrow_mut()
            .pop_front()
            .expect("unexpected command");
        let mut full = vec![
            "--json",
            "--log-level=off",
            "--backend=imap",
            "--account=test account",
        ]
        .into_iter()
        .map(String::from)
        .collect::<Vec<_>>();
        full.extend(expected);
        assert_eq!(args, full);
        Ok(output)
    }
}
impl Drop for Fake {
    fn drop(&mut self) {
        if !std::thread::panicking() {
            assert!(
                self.responses.get_mut().is_empty(),
                "unused expected commands"
            );
        }
    }
}
fn output(s: &str) -> CommandOutput {
    let mut value = serde_json::from_str::<Value>(s).ok();
    if let Some(v) = &mut value {
        if v.get("envelopes").is_some() {
            let n = v["envelopes"].as_array().map_or(0, Vec::len);
            let map = v.as_object_mut().unwrap();
            map.entry("errors").or_insert(json!([]));
            map.entry("nextPage").or_insert(Value::Null);
            map.entry("total").or_insert(json!(n));
        }
    }
    CommandOutput {
        exit_code: Some(0),
        stdout: value.map_or_else(|| s.as_bytes().to_vec(), |v| v.to_string().into_bytes()),
        stderr: vec![],
    }
}
fn backend(calls: Vec<(Vec<String>, CommandOutput)>) -> Himalaya<Fake> {
    Himalaya::with_runner(
        Config {
            binary: "/invented/himalaya".into(),
            account: Some("test account".into()),
            timeout: Duration::from_secs(3),
        },
        Fake {
            responses: RefCell::new(calls.into()),
        },
    )
}
fn args(a: &[&str]) -> Vec<String> {
    a.iter().map(|s| s.to_string()).collect()
}
fn page(size: usize, n: usize) -> Vec<String> {
    args(&[
        "envelope",
        "list",
        "--mailbox=Inbox",
        "--has-attachment",
        "--page-size",
        &size.to_string(),
        "--page",
        &n.to_string(),
    ])
}
fn read_args() -> Vec<String> {
    args(&["message", "read", "--mailbox=Inbox", "--", "101"])
}
fn at() -> Location {
    Location {
        folder: "Inbox".into(),
        id: "101".into(),
    }
}

fn full_page() -> String {
    let template: Value = serde_json::from_str(ENVELOPES).unwrap();
    json!({"total":502,"nextPage":"2","errors":[],"envelopes":(0..500).map(|i| { let mut e=template["envelopes"][0].clone();e["id"]=json!(format!("uid-{i}"));e["messageId"]=json!(format!("mail-{i}@example.org"));e }).collect::<Vec<_>>()}).to_string()
}
fn last_page() -> CommandOutput {
    let mut v: Value = serde_json::from_str(&full_page()).unwrap();
    let extra: Value = serde_json::from_str(ENVELOPES).unwrap();
    v["envelopes"]
        .as_array_mut()
        .unwrap()
        .extend(extra["envelopes"].as_array().unwrap().clone());
    v["nextPage"] = Value::Null;
    output(&v.to_string())
}
/// A command that failed, as the himalaya CLI reports it: an error envelope on stdout
/// with an optional machine code, or the diagnostic on stderr.
fn failed(exit: i32, stdout: Value, stderr: &str) -> CommandOutput {
    CommandOutput {
        exit_code: Some(exit),
        stdout: stdout.to_string().into_bytes(),
        stderr: stderr.as_bytes().to_vec(),
    }
}
fn mailbox_list(output: CommandOutput) -> Himalaya<Fake> {
    backend(vec![(args(&["mailbox", "list"]), output)])
}

#[test]
fn mail_key_normalizes_parseable_ids_to_the_exact_identity() {
    // Brackets and surrounding space go; case, quoting, comments and domain literals
    // are read exactly, so two quoted local parts stay two identities.
    for literal in ["127.0.0.1", "IPv6:2001:db8::1"] {
        let id = format!("a@[{literal}]");
        assert_eq!(mail_key(Some(&format!("<{id}>")), "", "", ""), MailKey(id));
    }
    for (raw, expected) in [
        ("<Ab.c+1@example.org>", "Ab.c+1@example.org"),
        (" Ab.c+1@example.org ", "Ab.c+1@example.org"),
        (r#"<"a"@example.org>"#, r#""a"@example.org"#),
        (r#"<"b"@example.org>"#, r#""b"@example.org"#),
        (r#"<"a@b"@example.org>"#, r#""a@b"@example.org"#),
        (r#"<"a\"b".c@example.org>"#, r#""a\"b".c@example.org"#),
        (
            "(outside) <a(nested (comment)) . b @ example (domain) . org> (end)",
            "a.b@example.org",
        ),
        ("<a\r\n \t(comment)@example.org>", "a@example.org"),
        ("<a@[]>", "a@[]"),
    ] {
        assert_eq!(mail_key(Some(raw), "", "", "").0, expected, "{raw}");
    }
    assert_ne!(
        mail_key(Some(r#"<"a"@example.org>"#), "same", "same", "same"),
        mail_key(Some(r#"<"b"@example.org>"#), "same", "same", "same")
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
        r#"<"unterminated@example.org>"#,
        "<a(unclosed@example.org>",
        "<a)@example.org>",
        "<a(comment)b@example.org>",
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

#[test]
fn recorded_read_renders_plain_html_and_attachments_with_the_census_metadata() {
    // One wire fixture per MIME branch; the envelope always comes from the census.
    let plain: Value = serde_json::from_str(MESSAGE).unwrap();
    let mut html = plain.clone();
    html["text"] = Value::Null;
    let mut attached = plain.clone();
    attached["parts"].as_array_mut().unwrap().push(json!({
        "id":"attachment-3", "role":"attachment", "mime":"application/pdf",
        "filename":"garden.pdf", "size":2, "contentId":null, "charset":null, "method":null
    }));
    for (wire, body, attachments) in [
        (&plain, "The community garden opens on Saturday.\n", 0),
        (&html, "garden opens", 0),
        (&attached, "The community garden opens on Saturday.\n", 1),
    ] {
        let h = backend(vec![
            (page(5000, 1), output(ENVELOPES)),
            (read_args(), output(&wire.to_string())),
        ]);
        let m = h.read(&at()).unwrap();
        assert!(m.body_text.contains(body), "{body}");
        assert!(!m.body_text.contains("<p>"));
        assert_eq!(m.envelope.at, at());
        assert_eq!(m.attachments.len(), attachments);
        if attachments == 1 {
            assert!(m.envelope.has_attachment);
            assert_eq!(m.attachments[0].filename, "garden.pdf");
            assert_eq!(m.attachments[0].content_type, "application/pdf");
            assert_eq!(m.attachments[0].text, None);
        }
    }
}
#[test]
fn inline_images_are_not_attachments_but_image_files_and_inline_documents_are() {
    // The same image is part of the page when inline and a file to open when attached; an
    // inline document is still something the person must be able to read, so it stays an
    // attachment and protects the mail like any other unreadable part.
    let plain: Value = serde_json::from_str(MESSAGE).unwrap();
    let part = |id: usize, role: &str, mime: &str, filename: &str| {
        json!({
            "id":format!("part-{id}"), "role":role, "mime":mime,
            "filename":filename, "size":2, "contentId":null, "charset":null, "method":null
        })
    };
    for (parts, kept) in [
        (vec![part(1, "inline", "image/png", "logo.png")], vec![]),
        (
            vec![part(
                1,
                "inline",
                "IMAGE/SVG+xml; name=logo.svg",
                "logo.svg",
            )],
            vec![],
        ),
        (
            vec![part(1, "attachment", "image/png", "photo.png")],
            vec!["image/png"],
        ),
        (
            vec![part(1, "attachment", "application/pdf", "garden.pdf")],
            vec!["application/pdf"],
        ),
        (
            vec![part(1, "inline", "application/pdf", "notes.pdf")],
            vec!["application/pdf"],
        ),
        (
            vec![
                part(1, "inline", "image/png", "logo.png"),
                part(2, "attachment", "application/pdf", "garden.pdf"),
            ],
            vec!["application/pdf"],
        ),
    ] {
        let mut wire = plain.clone();
        wire["parts"].as_array_mut().unwrap().extend(parts);
        let h = backend(vec![
            (page(5000, 1), output(ENVELOPES)),
            (read_args(), output(&wire.to_string())),
        ]);
        let m = h.read(&at()).unwrap();
        let types: Vec<&str> = m
            .attachments
            .iter()
            .map(|a| a.content_type.as_str())
            .collect();
        assert_eq!(types, kept, "{wire}");
        assert_eq!(m.envelope.has_attachment, !kept.is_empty(), "{wire}");
        assert_eq!(m.has_unread_attachments(), !kept.is_empty(), "{wire}");
    }
}
#[test]
fn find_matches_exact_or_fallback_key_and_handles_absence() {
    for (key, expected) in [("garden-0@example.org", Some(at())), ("garden", None)] {
        let h = backend(vec![(page(5000, 1), output(ENVELOPES))]);
        assert_eq!(h.find("Inbox", &MailKey(key.into())).unwrap(), expected);
    }
    // A message without a Message-ID is found through its fallback digest.
    let mut v: Value = serde_json::from_str(ENVELOPES).unwrap();
    v["envelopes"][0]["messageId"] = Value::Null;
    let e = &v["envelopes"][0];
    let key = mail_key(
        None,
        e["date"].as_str().unwrap(),
        "alex@example.org",
        e["subject"].as_str().unwrap(),
    );
    let h = backend(vec![(page(5000, 1), output(&v.to_string()))]);
    assert_eq!(h.find("Inbox", &key).unwrap(), Some(at()));
}
#[test]
fn complete_census_follows_the_total_and_stops_at_a_matching_full_page() {
    // 500 of 502: the total asks for the rest; exactly 500 of 500 needs no offset page.
    let h = backend(vec![
        (page(5000, 1), output(&full_page())),
        (page(503, 1), last_page()),
    ]);
    assert_eq!(
        h.find("Inbox", &MailKey("garden-0@example.org".into()))
            .unwrap(),
        Some(at())
    );
    let mut v: Value = serde_json::from_str(&full_page()).unwrap();
    v["total"] = json!(500);
    let h = backend(vec![(page(5000, 1), output(&v.to_string()))]);
    assert_eq!(h.list("Inbox", usize::MAX).unwrap().len(), 500);
}
#[test]
fn find_rejects_duplicate_uids_or_identities_in_a_complete_census() {
    for (field, key) in [
        ("id", "absent@example.org"),
        ("messageId", "garden-0@example.org"),
    ] {
        let mut v: Value = serde_json::from_str(ENVELOPES).unwrap();
        v["envelopes"][1][field] = v["envelopes"][0][field].clone();
        let h = backend(vec![(page(5000, 1), output(&v.to_string()))]);
        assert!(
            matches!(
                h.find("Inbox", &MailKey(key.into())),
                Err(BackendError::Other(_))
            ),
            "duplicate {field}"
        );
    }
}
#[test]
fn errors_classify_without_implying_missing_mail_or_disclosing_diagnostics() {
    // (exit code, stdout envelope, stderr, classification, text that must not leak).
    for diagnostic in [
        "authentication failed",
        "connection refused",
        "rate limit 429",
        "timeout",
        "server 500",
    ] {
        let h = mailbox_list(failed(
            1,
            json!({"error":diagnostic,"code":null,"sources":[],"backtrace":null}),
            "",
        ));
        assert!(
            matches!(h.folders().unwrap_err(), BackendError::Service(_)),
            "{diagnostic}"
        );
    }
    for (diagnostic, code) in [
        ("mailbox not found", "mailbox-not-found"),
        ("message does not exist", "message-not-found"),
    ] {
        let h = mailbox_list(failed(
            1,
            json!({"error":diagnostic,"code":code,"sources":[],"backtrace":null}),
            "",
        ));
        assert!(
            matches!(h.folders().unwrap_err(), BackendError::NotFound(_)),
            "{diagnostic}"
        );
    }
    // A nested "not found" inside a service diagnostic is still an outage, and no
    // sentinel from either stream or the diagnostic itself reaches the error text.
    for diagnostic in [
        "TLS certificate file not found",
        "cannot list mailbox: caused by: no such file or directory",
        "cannot read message: configuration file not found",
        "mailbox not found: caused by: credential helper executable missing",
        "message not found: TLS handshake: certificate verification failed",
        "backend failed: object not found",
    ] {
        let secret = format!("{diagnostic}: PRIVATE_DIAGNOSTIC_SENTINEL");
        let h = mailbox_list(failed(
            1,
            json!({"error":{"cause": secret}}),
            "PRIVATE_STDERR_SENTINEL",
        ));
        let error = h.folders().unwrap_err();
        assert!(matches!(error, BackendError::Service(_)), "{diagnostic}");
        assert!(!error.to_string().contains("SENTINEL"));
        assert!(!error.to_string().contains(diagnostic));
    }
    for diagnostic in [
        "IMAP SELECT failed: NO [NONEXISTENT] Mailbox does not exist",
        "cannot fetch UID: no such message",
        "backend: folder not found",
    ] {
        let h = mailbox_list(failed(1, json!(null), diagnostic));
        assert!(
            matches!(h.folders().unwrap_err(), BackendError::Service(_)),
            "{diagnostic}"
        );
    }
    // Stable usage and limit codes are the caller's problem, not an outage.
    for code in [
        "usage-invalid",
        "search-invalid",
        "search-unsupported",
        "message-too-complex",
    ] {
        let h = mailbox_list(output(
            &json!({"error":"PRIVATE","code":code,"sources":[],"backtrace":null}).to_string(),
        ));
        assert!(
            matches!(h.folders().unwrap_err(), BackendError::Other(_)),
            "{code}"
        );
    }
    // An error object on a successful exit is never an answer either.
    let h = mailbox_list(output(r#"{"error":"authentication failed"}"#));
    assert!(matches!(h.folders().unwrap_err(), BackendError::Service(_)));
}
#[test]
fn invalid_success_output_is_not_an_empty_mailbox() {
    for s in [
        "not json",
        "{}",
        "{\"envelopes\":[{\"id\":12}]}",
        "{\"envelopes\":[{\"id\":\"1\",\"flags\":false}]}",
    ] {
        let h = backend(vec![(page(1, 1), output(s))]);
        assert!(
            matches!(h.list("Inbox", 1), Err(BackendError::Other(_))),
            "{s}"
        );
    }
}
#[test]
fn unknown_total_or_a_missing_pagination_contract_never_establishes_a_census() {
    // find and list alike: a null total (with or without a cursor) or a missing
    // nextPage/total/errors key is refused before anything is concluded from it.
    for cursor in [Value::Null, json!("opaque cursor")] {
        let mut first: Value = serde_json::from_str(ENVELOPES).unwrap();
        first["total"] = Value::Null;
        first["nextPage"] = cursor.clone();
        for find in [false, true] {
            let h = backend(vec![(page(5000, 1), output(&first.to_string()))]);
            let result = if find {
                h.find("Inbox", &MailKey("absent@example.org".into()))
                    .map(|_| ())
            } else {
                h.list("Inbox", usize::MAX).map(|_| ())
            };
            assert!(
                matches!(result, Err(BackendError::Other(_))),
                "cursor {cursor}"
            );
        }
    }
    // Bypassing output(), which would fill the defaults in: a key must be present.
    for field in ["nextPage", "total", "errors"] {
        let mut v: Value = serde_json::from_str(ENVELOPES).unwrap();
        v.as_object_mut().unwrap().remove(field);
        let raw = serde_json::to_vec(&v).unwrap();
        for find in [false, true] {
            let h = backend(vec![(
                page(5000, 1),
                CommandOutput {
                    exit_code: Some(0),
                    stdout: raw.clone(),
                    stderr: vec![],
                },
            )]);
            let result = if find {
                h.find("Inbox", &MailKey("absent@example.org".into()))
                    .map(|_| ())
            } else {
                h.list("Inbox", usize::MAX).map(|_| ())
            };
            assert!(
                matches!(result, Err(BackendError::Other(_))),
                "missing {field}"
            );
        }
    }
}
#[test]
fn malformed_wire_shapes_report_a_read_error() {
    let plain: Value = serde_json::from_str(MESSAGE).unwrap();
    let read = |wire: &Value| {
        let h = backend(vec![
            (page(5000, 1), output(ENVELOPES)),
            (read_args(), output(&wire.to_string())),
        ]);
        h.read(&at())
    };
    // One broken path at a time: a message part role, a thread header value, a
    // List-ID, then the headers container itself.
    let mut wire = plain.clone();
    wire["parts"][0]["role"] = json!("invalid");
    assert!(matches!(read(&wire), Err(BackendError::Other(_))));
    for value in [json!("<parent@example.org>"), json!([42])] {
        let mut wire = plain.clone();
        wire["headers"]["references"] = value;
        assert!(matches!(read(&wire), Err(BackendError::Other(_))));
    }
    for field in [json!(42), json!("First line\r\nAnother: header")] {
        let mut wire = plain.clone();
        wire["headers"]["listId"] = field;
        assert!(read(&wire).is_err());
    }
    for value in [
        json!([]),
        json!("invalid"),
        Value::Null,
        json!(false),
        json!(42),
    ] {
        let mut wire = plain.clone();
        wire["headers"] = value.clone();
        assert!(
            matches!(read(&wire), Err(BackendError::Other(reason)) if reason.contains("invalid himalaya headers JSON")),
            "{value}"
        );
    }
}
#[test]
fn later_page_failures_never_mean_absence_or_a_complete_census() {
    // The second census response: a service failure, a changed total, a short or
    // repeated page, a duplicate uid. find and list both refuse to conclude.
    let mut short: Value = serde_json::from_str(ENVELOPES).unwrap();
    short["total"] = json!(502);
    short["envelopes"] = json!([]);
    let mut repeated: Value = serde_json::from_str(ENVELOPES).unwrap();
    repeated["total"] = json!(502);
    repeated["nextPage"] = json!("2");
    let mut duplicate: Value = serde_json::from_slice(&last_page().stdout).unwrap();
    duplicate["total"] = json!(502);
    duplicate["envelopes"][500]["id"] = json!("uid-0");
    for (second, find, expected_service) in [
        (
            CommandOutput {
                exit_code: Some(1),
                stdout: vec![],
                stderr: b"connection lost".to_vec(),
            },
            true,
            true,
        ),
        (output(ENVELOPES), true, false),
        (output(&short.to_string()), false, false),
        (output(&repeated.to_string()), false, false),
        (output(&duplicate.to_string()), false, false),
    ] {
        let h = backend(vec![
            (page(5000, 1), output(&full_page())),
            (page(503, 1), second),
        ]);
        let result = if find {
            h.find("Inbox", &MailKey("garden-0@example.org".into()))
                .map(|_| ())
        } else {
            h.list("Inbox", usize::MAX).map(|_| ())
        };
        if expected_service {
            assert!(matches!(result, Err(BackendError::Service(_))));
        } else {
            assert!(matches!(result, Err(BackendError::Other(_))));
        }
    }
}
#[test]
fn move_requires_one_immediate_success() {
    // Empty, count 0, queued, or any item error: only `count 1, queued false, no
    // errors` acknowledges the move. The empty receipt keeps its own error class.
    for (response, empty) in [
        ("", true),
        (r#"{"count":0,"queued":false,"errors":[]}"#, false),
        (r#"{"count":1,"queued":true,"errors":[]}"#, false),
        (
            r#"{"count":1,"queued":false,"errors":[{"code":"permission-denied"}]}"#,
            false,
        ),
    ] {
        let h = backend(vec![(
            args(&[
                "message",
                "move",
                "--from=Inbox",
                "--to=Archive",
                "--",
                "101",
            ]),
            output(response),
        )]);
        let result = h.move_mail(&at(), "Archive");
        if empty {
            assert!(matches!(result, Err(BackendError::Other(_))));
        } else {
            assert!(result.is_err(), "{response}");
        }
    }
}
#[test]
fn census_supplies_read_metadata_and_a_fresh_find_replaces_cached_flags() {
    let b = backend(vec![
        (page(5000, 1), output(ENVELOPES)),
        (read_args(), output(MESSAGE)),
    ]);
    let listed = b.list("Inbox", usize::MAX).unwrap();
    let message = b.read(&listed[0].at).unwrap();
    assert_eq!(message.envelope.key, listed[0].key);
    // The mover reads through a fresh find: a flag changed since the listing is seen.
    let mut updated: Value = serde_json::from_str(ENVELOPES).unwrap();
    updated["envelopes"][0]["flags"] = json!([{"raw": "\\Flagged", "iana": "flagged"}]);
    let b = backend(vec![
        (page(5000, 1), output(ENVELOPES)),
        (page(5000, 1), output(&updated.to_string())),
        (read_args(), output(MESSAGE)),
    ]);
    let listed = b.list("Inbox", usize::MAX).unwrap();
    let at = b.find("Inbox", &listed[0].key).unwrap().unwrap();
    assert!(b.read(&at).unwrap().envelope.flagged);
}
#[test]
fn threading_headers_normalize_through_mail_key_and_default_to_empty_lists() {
    let mut wire: Value = serde_json::from_str(MESSAGE).unwrap();
    wire["headers"]["inReplyTo"] = json!(["<Parent@Example.org>", "second@example.org"]);
    wire["headers"]["references"] = json!([
        "(first) <root@example.org>",
        "malformed",
        "<Parent@Example.org>"
    ]);
    let h = backend(vec![
        (page(5000, 1), output(ENVELOPES)),
        (read_args(), output(&wire.to_string())),
    ]);
    let message = h.read(&at()).unwrap();
    assert_eq!(
        message.in_reply_to,
        [
            MailKey("Parent@Example.org".into()),
            MailKey("second@example.org".into())
        ]
    );
    assert_eq!(
        message.references,
        [
            MailKey("root@example.org".into()),
            MailKey("Parent@Example.org".into())
        ]
    );
    // A message whose wire shape carries no headers at all reads as empty lists, and
    // so does a stored message that predates the fields.
    wire.as_object_mut().unwrap().remove("headers");
    let h = backend(vec![
        (page(5000, 1), output(ENVELOPES)),
        (read_args(), output(&wire.to_string())),
    ]);
    let message = h.read(&at()).unwrap();
    assert!(message.in_reply_to.is_empty() && message.references.is_empty());
    let mut old = serde_json::to_value(message).unwrap();
    old.as_object_mut().unwrap().remove("references");
    old.as_object_mut().unwrap().remove("in_reply_to");
    old.as_object_mut().unwrap().remove("list_id");
    let message: stagecoach_types::Message = serde_json::from_value(old).unwrap();
    assert_eq!(message.list_id, None);
    assert!(message.in_reply_to.is_empty() && message.references.is_empty());
}

#[test]
fn recorded_list_maps_identity_flags_and_order() {
    let h = backend(vec![(page(2, 1), output(ENVELOPES))]);
    let rows = h.list("Inbox", 2).unwrap();
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0].at, at());
    assert_eq!(rows[0].key.0, "garden-0@example.org");
    assert_eq!(rows[0].from_addr, "alex@example.org");
    assert!(rows[0].seen && !rows[0].flagged);
    assert!(rows[1].flagged && !rows[1].seen);
}

#[test]
fn zero_limit_does_not_spawn() {
    assert!(backend(vec![]).list("Inbox", 0).unwrap().is_empty());
}

#[test]
fn missing_read_returns_not_found_without_reading_body() {
    let h = backend(vec![(page(5000, 1), output("{\"envelopes\":[]}"))]);
    assert!(matches!(h.read(&at()), Err(BackendError::NotFound(_))));
}

#[test]
fn folders_use_backend_ids() {
    let h = backend(vec![(args(&["mailbox", "list"]), output(FOLDERS))]);
    assert_eq!(h.folders().unwrap(), ["Inbox", "Archive", "Garden"]);
}

#[test]
fn move_keeps_untrusted_arguments_literal() {
    let h = backend(vec![(
        args(&[
            "message",
            "move",
            "--from=Inbox",
            "--to=-Garden; $(false)",
            "--",
            "--seen",
        ]),
        output(r#"{"count":1,"queued":false,"errors":[]}"#),
    )]);
    h.move_mail(
        &Location {
            folder: "Inbox".into(),
            id: "--seen".into(),
        },
        "-Garden; $(false)",
    )
    .unwrap();
}

#[test]
fn zero_timeout_is_rejected_before_spawning() {
    let h = Himalaya::with_runner(
        Config {
            timeout: Duration::ZERO,
            ..Config::default()
        },
        Fake {
            responses: RefCell::new(VecDeque::new()),
        },
    );
    assert!(matches!(h.folders(), Err(BackendError::Other(_))));
}

#[test]
#[ignore = "manual read-only real Inbox smoke test"]
fn live_inbox() {
    let h = Himalaya::new(Config {
        binary: std::env::var_os("HIMALAYA_BIN")
            .unwrap_or_else(|| "/opt/stagecoach/tools/bin/himalaya".into())
            .into(),
        account: std::env::var("HIMALAYA_ACCOUNT").ok(),
        ..Config::default()
    });
    assert!(h.list("Inbox", 5).unwrap().len() <= 5);
}

#[test]
fn nullable_metadata_and_raw_flags_are_supported_conservatively() {
    let h = backend(vec![(
        page(1, 1),
        output(
            r#"{"envelopes":[{"id":"1","date":null,"messageId":null,"from":[],"flags":[{"iana":null,"raw":"\\Flagged"}],"hasAttachment":null}]}"#,
        ),
    )]);
    let rows = h.list("Inbox", 1).unwrap();
    assert!(rows[0].flagged && rows[0].has_attachment);
    assert_eq!(rows[0].date, "");
    assert_eq!(rows[0].key, mail_key(None, "", "", ""));
}

#[test]
fn empty_id_cannot_move() {
    assert!(matches!(
        backend(vec![]).move_mail(
            &Location {
                folder: "Inbox".into(),
                id: String::new()
            },
            "Archive"
        ),
        Err(BackendError::Other(_))
    ));
}

#[test]
fn oversized_page_is_rejected() {
    assert!(matches!(
        backend(vec![(page(1, 1), output(ENVELOPES))]).list("Inbox", 1),
        Err(BackendError::Other(_))
    ));
}

#[test]
fn timeout_kills_parent_and_helper_processes() {
    let path = std::env::temp_dir().join(format!(
        "stagecoach-himalaya-timeout-{}.pids",
        std::process::id()
    ));
    let result = ProcessRunner.run(
        Path::new("/bin/sh"),
        &args(&[
            "-c",
            "sleep 30 & printf '%s %s' \"$$\" \"$!\" > \"$1\"; wait",
            "test",
            path.to_str().unwrap(),
        ]),
        Duration::from_millis(500),
    );
    assert!(matches!(result, Err(BackendError::Service(_))));
    let pids = std::fs::read_to_string(&path).unwrap();
    std::fs::remove_file(path).unwrap();
    for pid in pids.split_whitespace() {
        let deadline = Instant::now() + Duration::from_secs(2);
        loop {
            // Orphaned helpers may remain zombies until container PID 1 reaps them.
            let stat = std::fs::read_to_string(format!("/proc/{pid}/stat"));
            if stat
                .as_ref()
                .is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound)
                || stat.as_ref().is_ok_and(|s| {
                    s.rsplit_once(')')
                        .is_some_and(|(_, fields)| fields.trim_start().starts_with('Z'))
                })
            {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "process {pid} survived timeout cleanup"
            );
            std::thread::sleep(Duration::from_millis(10));
        }
    }
}

#[test]
fn search_uses_dsl_as_one_argument_and_scrubbed_response() {
    let query = "not flag draft order by date desc";
    let b = backend(vec![(
        args(&[
            "envelope",
            "search",
            "--mailbox=Inbox",
            "--has-attachment",
            "--page-size",
            "2",
            "--page",
            "1",
            "--",
            query,
        ]),
        output(include_str!("fixtures/search.json")),
    )]);
    let found = b.search("Inbox", query, 2).unwrap();
    assert_eq!(found.len(), 2);
    assert_eq!(found[0].at.folder, "Inbox");
    assert!(b.search("Inbox", "anything", 0).unwrap().is_empty());
}

#[test]
fn partial_results_are_never_accepted() {
    for success in [true, false] {
        let mut v: Value = serde_json::from_str(ENVELOPES).unwrap();
        v["errors"] = json!([{"id":"missing","code":"message-unreadable","error":"PRIVATE"}]);
        let mut out = output(&v.to_string());
        out.exit_code = Some(i32::from(!success));
        let h = backend(vec![(page(5000, 1), out)]);
        let e = h.list("Inbox", usize::MAX).unwrap_err();
        assert!(matches!(e, BackendError::Service(_)));
        assert!(!e.to_string().contains("PRIVATE"));
    }
}

#[test]
fn equal_count_replacement_cannot_certify_false_uniqueness_or_absence() {
    for duplicate in [true, false] {
        let template: Value = serde_json::from_str(ENVELOPES).unwrap();
        let row = |uid: usize| {
            let mut e = template["envelopes"][0].clone();
            e["id"] = json!(uid.to_string());
            e["messageId"] = json!(format!("mail-{uid}@example.org"));
            e
        };
        let probe = json!({"envelopes":(2..=501).rev().map(&row).collect::<Vec<_>>(),"total":501,"nextPage":"2","errors":[]});
        // Another client expunges 501 and appends 502 between requests.
        let mut replacement = row(502);
        replacement["messageId"] = json!(if duplicate {
            "mail-1@example.org"
        } else {
            "new@example.org"
        });
        let mut current = vec![replacement];
        current.extend((1..=500).rev().map(row));
        let census = json!({"envelopes":current,"total":501,"nextPage":null,"errors":[]});
        let key = MailKey(
            if duplicate {
                "mail-1@example.org"
            } else {
                "new@example.org"
            }
            .into(),
        );
        let h = backend(vec![
            (page(5000, 1), output(&probe.to_string())),
            (page(502, 1), output(&census.to_string())),
        ]);
        let result = h.find("Inbox", &key);
        if duplicate {
            assert!(matches!(result, Err(BackendError::Other(_))));
        } else {
            assert_eq!(result.unwrap().unwrap().id, "502");
        }
        // A backend returning only the old offset page must not be accepted.
        let truncated =
            json!({"envelopes":[current_row(&template)],"total":501,"nextPage":null,"errors":[]});
        let h = backend(vec![
            (page(5000, 1), output(&probe.to_string())),
            (page(502, 1), output(&truncated.to_string())),
        ]);
        assert!(h.find("Inbox", &key).is_err());
    }
    fn current_row(template: &Value) -> Value {
        let mut e = template["envelopes"][0].clone();
        e["id"] = json!("1");
        e["messageId"] = json!("mail-1@example.org");
        e
    }
}

#[test]
fn list_id_uses_the_recorded_read_shape_and_unfolds_continuations() {
    let mut wire: Value = serde_json::from_str(MESSAGE).unwrap();
    for (field, expected) in [
        (
            Some(wire["headers"]["listId"].clone()),
            Some("Garden project <garden.example.org>"),
        ),
        (Some(json!("<repo.github.com>")), Some("<repo.github.com>")),
        (Some(Value::Null), None),
        (None, None),
    ] {
        let headers = wire["headers"].as_object_mut().unwrap();
        if let Some(value) = field {
            headers.insert("listId".into(), value);
        } else {
            headers.remove("listId");
        }
        let h = backend(vec![
            (page(5000, 1), output(ENVELOPES)),
            (read_args(), output(&wire.to_string())),
        ]);
        assert_eq!(h.read(&at()).unwrap().list_id.as_deref(), expected);
    }
}

#[test]
fn bounded_sent_counts_item_errors_and_census_rejects_the_same_page() {
    let mut value: Value = serde_json::from_str(ENVELOPES).unwrap();
    let good = value["envelopes"].as_array().unwrap().len();
    value["envelopes"].as_array_mut().unwrap().push(json!({}));
    value["errors"] = json!([{"id":"failed"}, {"id":"another"}]);
    let raw = value.to_string();
    let sent_args = |size| {
        let mut args = page(size, 1);
        args[2] = "--mailbox=Sent".into();
        args
    };
    for exit_code in [Some(0), Some(1), Some(7), None] {
        let reply = || CommandOutput {
            exit_code,
            ..output(&raw)
        };
        let h = backend(vec![(sent_args(60), reply()), (sent_args(5000), reply())]);
        let sent = h.recent_sent(60);
        if matches!(exit_code, Some(0 | 1)) {
            let (rows, unreadable) = sent.unwrap();
            assert_eq!(rows.len(), good);
            assert_eq!(unreadable, 3);
        } else {
            assert!(sent.is_err());
        }
        assert!(matches!(
            h.list("Sent", usize::MAX),
            Err(BackendError::Service(_))
        ));
    }
    // The caller's limit reaches the page request as given: no hidden cap below it.
    let h = backend(vec![(sent_args(500), output(ENVELOPES))]);
    let (rows, unreadable) = h.recent_sent(500).unwrap();
    assert_eq!((rows.len(), unreadable), (2, 0));

    for (exit_code, response) in [
        (Some(1), ENVELOPES.to_owned()),
        (Some(1), json!({"errors":[{}]}).to_string()),
        (
            Some(0),
            json!({"error":"failed", "errors":[{}]}).to_string(),
        ),
        (
            Some(1),
            json!({"error":"failed", "errors":[{}]}).to_string(),
        ),
    ] {
        let h = backend(vec![(
            sent_args(60),
            CommandOutput {
                exit_code,
                ..output(&response)
            },
        )]);
        assert!(h.recent_sent(60).is_err());
    }
}

#[test]
fn batch_move_submits_all_ids_once_and_requires_complete_acknowledgement() {
    let ids = vec!["101".into(), "102".into()];
    for (count, queued, errors, ok) in [
        (2, false, json!([]), true),
        (1, false, json!([]), false),
        (2, true, json!([]), false),
        (2, false, json!([{}]), false),
    ] {
        let h = backend(vec![(
            args(&[
                "message",
                "move",
                "--from=Inbox",
                "--to=Archive",
                "--",
                "101",
                "102",
            ]),
            output(&json!({ "count":count,"queued":queued,"errors":errors }).to_string()),
        )]);
        assert_eq!(h.move_mails("Inbox", &ids, "Archive").is_ok(), ok);
    }
}
#[test]
fn unreadable_message_codes_name_only_that_message_and_usage_codes_stay_outages() {
    for (code, unreadable) in [
        ("message-too-complex", true),
        ("message-unreadable", true),
        ("usage-invalid", false),
        ("capability-missing", false),
    ] {
        let h = backend(vec![
            (page(5000, 1), output(ENVELOPES)),
            (
                read_args(),
                failed(
                    1,
                    json!({"error":"PRIVATE_DIAGNOSTIC","code":code,"sources":[],"backtrace":null}),
                    "PRIVATE_STDERR",
                ),
            ),
        ]);
        let error = h.read(&at()).unwrap_err();
        if unreadable {
            assert!(matches!(error, BackendError::Unreadable(_)), "{code}");
        } else {
            assert!(matches!(error, BackendError::Service(_)), "{code}");
        }
        assert!(!error.to_string().contains("PRIVATE"), "{code}");
    }
}
