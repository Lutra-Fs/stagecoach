use serde_json::json;
use stagecoach_judge::eval;
use stagecoach_types::{Correction, Judge, JudgeError, Kind, Message, VerdictBody};
use std::{cell::Cell, io::Write};
struct Fake {
    calls: Cell<usize>,
    service: bool,
}
impl Judge for Fake {
    fn judge(&self, message: &Message, _: &[Correction]) -> Result<VerdictBody, JudgeError> {
        self.calls.set(self.calls.get() + 1);
        if self.service {
            return Err(JudgeError::Service("offline".into()));
        }
        if message.body_text == "invalid" {
            return Err(JudgeError::Mail("invalid twice".into()));
        }
        Ok(VerdictBody::Judged {
            kind: Kind::Reference,
            folder: None,
            content_class: "general".into(),
            suggest_delete: false,
            next_step: String::new(),
            deadline: None,
            events: vec![],
            attachment_unread: false,
        })
    }
    fn model(&self) -> String {
        "fake".into()
    }
    fn policy_hash(&self) -> String {
        "policy-v1".into()
    }
}
fn case(id: &str, body: &str, gold: &str) -> serde_json::Value {
    json!({"id":id,"message":{"envelope":{"key":id,"at":{"folder":"Inbox","id":id},"from_name":"Sender","from_addr":"sender@example.test","subject":"Fixture","date":"","seen":false,"flagged":false,"has_attachment":false},"in_reply_to":[],"references":[],"body_text":body,"attachments":[]},"gold":{"kind":gold}})
}
fn input(path: &std::path::Path, cases: &[serde_json::Value]) {
    let mut file = std::fs::File::create(path).unwrap();
    for c in cases {
        writeln!(file, "{c}").unwrap();
    }
}
#[test]
fn evaluates_confusion_missed_actions_failures_and_resumes() {
    let dir = tempfile::tempdir().unwrap();
    let src = dir.path().join("cases.jsonl");
    let out = dir.path().join("out.jsonl");
    input(
        &src,
        &[
            case("missed", "text", "user_action"),
            case("right", "text", "reference"),
            case("failed", "invalid", "user_action"),
        ],
    );
    let judge = Fake {
        calls: Cell::new(0),
        service: false,
    };
    let s = eval::run(&judge, &src, &out).unwrap();
    assert_eq!(judge.calls.get(), 3);
    assert_eq!(s.confusion["user_action"]["reference"], 1);
    assert_eq!(s.confusion["reference"]["reference"], 1);
    assert_eq!(s.missed_user_action, vec!["missed", "failed"]);
    assert_eq!(s.failures.len(), 1);
    let s = eval::run(&judge, &src, &out).unwrap();
    assert_eq!(s.skipped, 3);
    assert_eq!(judge.calls.get(), 3);
    let mut printed = Vec::new();
    s.print(&mut printed).unwrap();
    let printed = String::from_utf8(printed).unwrap();
    assert!(printed.contains("user_action -> reference: 1"));
    assert!(printed.contains("failed"));
    assert_eq!(std::fs::read_to_string(out).unwrap().lines().count(), 3);
}
#[test]
fn service_outage_stops_and_is_retried_on_resume() {
    let dir = tempfile::tempdir().unwrap();
    let src = dir.path().join("cases.jsonl");
    let out = dir.path().join("out.jsonl");
    input(
        &src,
        &[
            case("a", "text", "reference"),
            case("b", "text", "reference"),
        ],
    );
    let failing = Fake {
        calls: Cell::new(0),
        service: true,
    };
    let summary = eval::run(&failing, &src, &out).unwrap();
    assert_eq!(failing.calls.get(), 1);
    assert_eq!(summary.failures.len(), 1);
    assert!(std::fs::read_to_string(&out).unwrap().is_empty());
    let recovered = Fake {
        calls: Cell::new(0),
        service: false,
    };
    assert!(eval::run(&recovered, &src, &out)
        .unwrap()
        .failures
        .is_empty());
    assert_eq!(recovered.calls.get(), 2);
}
#[test]
fn rejects_corrupt_resume_and_duplicate_input_before_calls() {
    let dir = tempfile::tempdir().unwrap();
    let src = dir.path().join("cases.jsonl");
    let out = dir.path().join("out.jsonl");
    input(
        &src,
        &[
            case("a", "text", "reference"),
            case("a", "text", "reference"),
        ],
    );
    let judge = Fake {
        calls: Cell::new(0),
        service: false,
    };
    assert!(eval::run(&judge, &src, &out).is_err());
    assert_eq!(judge.calls.get(), 0);
    input(&src, &[case("a", "text", "reference")]);
    std::fs::write(&out, "{truncated").unwrap();
    assert!(eval::run(&judge, &src, &out).is_err());
    assert_eq!(judge.calls.get(), 0);
}
#[test]
fn accepts_final_line_without_newline_then_appends_safely() {
    let dir = tempfile::tempdir().unwrap();
    let src = dir.path().join("cases.jsonl");
    let out = dir.path().join("out.jsonl");
    input(&src, &[case("a", "text", "reference")]);
    let judge = Fake {
        calls: Cell::new(0),
        service: false,
    };
    eval::run(&judge, &src, &out).unwrap();
    let saved = std::fs::read_to_string(&out).unwrap();
    std::fs::write(&out, saved.trim_end()).unwrap();
    input(
        &src,
        &[
            case("a", "text", "reference"),
            case("b", "text", "reference"),
        ],
    );
    let summary = eval::run(&judge, &src, &out).unwrap();
    assert_eq!(summary.skipped, 1);
    assert_eq!(judge.calls.get(), 2);
    for line in std::fs::read_to_string(&out).unwrap().lines() {
        serde_json::from_str::<eval::Prediction>(line).unwrap();
    }
}
#[test]
fn rejects_changed_policy_or_gold_for_resume() {
    let dir = tempfile::tempdir().unwrap();
    let src = dir.path().join("cases.jsonl");
    let out = dir.path().join("out.jsonl");
    input(&src, &[case("a", "text", "reference")]);
    let judge = Fake {
        calls: Cell::new(0),
        service: false,
    };
    eval::run(&judge, &src, &out).unwrap();
    input(&src, &[case("a", "text", "user_action")]);
    assert!(eval::run(&judge, &src, &out).is_err());
    input(&src, &[case("a", "text", "reference")]);
    let saved = std::fs::read_to_string(&out)
        .unwrap()
        .replace("policy-v1", "policy-v2");
    std::fs::write(&out, saved).unwrap();
    assert!(eval::run(&judge, &src, &out).is_err());
    assert_eq!(judge.calls.get(), 1);
}
