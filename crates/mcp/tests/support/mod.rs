#![allow(dead_code)]
use serde_json::{json, Value};
use stagecoach_journal::testing::FakeMail;
use stagecoach_mcp::{
    core::{Core, Ctx},
    registry::{self, FunctionError},
};
use stagecoach_types::*;
use std::sync::Arc;
pub struct Mail(pub Arc<FakeMail>);
impl MailBackend for Mail {
    fn send(&self, m: &MailComposition) -> Result<(), BackendError> {
        self.0.send(m)
    }
    fn save_draft(&self, m: &MailComposition) -> Result<SavedDraft, BackendError> {
        self.0.save_draft(m)
    }
    fn delete_draft(&self, m: &SavedDraft) -> Result<(), BackendError> {
        self.0.delete_draft(m)
    }
    fn list(&self, f: &str, n: usize) -> Result<Vec<Envelope>, BackendError> {
        self.0.list(f, n)
    }
    fn read(&self, a: &Location) -> Result<Message, BackendError> {
        self.0.read(a)
    }
    fn find(&self, f: &str, k: &MailKey) -> Result<Option<Location>, BackendError> {
        self.0.find(f, k)
    }
    fn move_mail(&self, a: &Location, f: &str) -> Result<(), BackendError> {
        self.0.move_mail(a, f)
    }
    fn folders(&self) -> Result<Vec<String>, BackendError> {
        self.0.folders()
    }
    fn search(&self, f: &str, q: &str, n: usize) -> Result<Vec<Envelope>, BackendError> {
        self.0.search(f, q, n)
    }
}
pub fn message(n: usize) -> Message {
    serde_json::from_value(json!({"envelope":{"key":format!("{n}@fixture"),"at":{"folder":"Inbox","id":n.to_string()},"from_name":"Sender","from_addr":"sender@example.test","subject":"Subject","date":"","seen":true,"flagged":false,"has_attachment":false},"in_reply_to":[],"references":[],"body_text":"Body","attachments":[]})).unwrap()
}
pub fn draft() -> Value {
    json!({"to":"person@example.test","subject":"Hello","body":"Exact body"})
}
pub fn ctx() -> Ctx {
    Ctx::new("owner")
}
pub fn call(core: &Arc<Core>, name: &str, args: Value, ctx: &Ctx) -> Result<Value, FunctionError> {
    let f = registry::registry()
        .into_iter()
        .find(|f| f.name == name)
        .unwrap();
    let scope = core.output_scope(&ctx.subject);
    let args = match stagecoach_mcp::output::resolve(name, &args, &scope)? {
        Some(stagecoach_mcp::output::Resolution::Output(output)) => {
            // Continuations pass the same wire check as first pages.
            let output = stagecoach_mcp::output::check(output, name, &scope)?;
            return Ok(serde_json::to_value(output).unwrap());
        }
        Some(stagecoach_mcp::output::Resolution::Arguments(args)) => args,
        None => args,
    };
    let original = args.clone();
    let mut args = args;
    args.as_object_mut().unwrap().remove("_page");
    let data = (f.handler)(core, args, ctx)?;
    Ok(serde_json::to_value(f.outcome_scoped(&original, data, &scope)?).unwrap())
}
pub fn event() -> stagecoach_types::calendar::Event {
    serde_json::from_value(json!({"id":"","uid":"fixture","recurring":false,"sequence":0,"calendar":"personal","title":"Event","start":{"kind":"date_time","value":"2026-11-15T10:00:00Z"},"end":{"kind":"date_time","value":"2026-11-15T11:00:00Z"},"attendees":[],"busy":true})).unwrap()
}
pub fn calendar() -> stagecoach_calendula::testing::FakeCalendar {
    stagecoach_calendula::testing::FakeCalendar::new(
        vec![stagecoach_types::calendar::Calendar {
            id: "personal".into(),
            name: "Personal".into(),
            timezone: Some("UTC".into()),
            components: None,
        }],
        vec![],
    )
}
/// A fixture to-do as `calendar.items` reports it.
pub fn todo(
    uid: &str,
    due: Option<&str>,
    status: Option<&str>,
) -> stagecoach_types::calendar::Event {
    serde_json::from_value(json!({
        "id": format!("{uid}.ics"),
        "uid": uid,
        "recurring": false,
        "component": "todo",
        "sequence": 0,
        "calendar": "personal",
        "title": format!("To-do {uid}"),
        "due": due.map(|d| json!({"kind": "date", "value": d})),
        "completed": null,
        "priority": 3,
        "attendees": [],
        "busy": false,
        "status": status,
    }))
    .unwrap()
}
