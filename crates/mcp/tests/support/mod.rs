#![allow(dead_code)]
use serde_json::{json, Value};
use stagecoach_journal::testing::FakeMail;
use stagecoach_mcp::{
    core::{Core, Ctx},
    registry::{self, FunctionError},
};
use stagecoach_types::calendar::{Calendar, Event};
use stagecoach_types::*;
use std::collections::HashSet;
use std::sync::{Arc, Mutex};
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
pub fn calendar() -> stagecoach_caldav::testing::FakeCalendar {
    stagecoach_caldav::testing::FakeCalendar::new(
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

/// Wire JSON exists only as test fixture input, never as a production result.
#[expect(
    clippy::large_enum_variant,
    reason = "The fixture adapter owns one response only for the duration of a test render."
)]
pub enum Fixture {
    Wire(Value),
    Typed(stagecoach_mcp::registry::CallResult),
}
impl From<Value> for Fixture {
    fn from(v: Value) -> Self {
        Self::Wire(v)
    }
}
impl From<stagecoach_mcp::registry::CallResult> for Fixture {
    fn from(v: stagecoach_mcp::registry::CallResult) -> Self {
        Self::Typed(v)
    }
}
impl From<stagecoach_mcp::registry::StatusOutput> for Fixture {
    fn from(v: stagecoach_mcp::registry::StatusOutput) -> Self {
        Self::Typed(v.into())
    }
}
impl From<stagecoach_mcp::registry::SearchOutput> for Fixture {
    fn from(v: stagecoach_mcp::registry::SearchOutput) -> Self {
        Self::Typed(v.into())
    }
}
impl From<stagecoach_mcp::registry::MailOutput> for Fixture {
    fn from(v: stagecoach_mcp::registry::MailOutput) -> Self {
        Self::Typed(v.into())
    }
}
/// Decode synthetic wire fixtures only; production rendering consumes typed results.
pub fn fixture_result(
    tool: &str,
    data: impl Into<Fixture>,
) -> Result<stagecoach_mcp::registry::CallResult, stagecoach_mcp::registry::FunctionError> {
    use stagecoach_mcp::registry::{FunctionError as E, ToolResult as R};
    let value = match data.into() {
        Fixture::Wire(value) => value,
        Fixture::Typed(typed) => return Ok(typed),
    };
    fn decode<T: serde::de::DeserializeOwned>(v: Value) -> Result<T, E> {
        serde_json::from_value(v).map_err(|_| E::OperationFailed)
    }
    Ok(stagecoach_mcp::registry::CallResult::Tool(match tool {
        "status" => R::Status(decode(value)?),
        "search" => R::Search(decode(value)?),
        "read" => R::Mail(decode(value)?),
        "agenda" => R::Agenda(decode(value)?),
        "draft" | "send" | "apply" => R::Pending(decode(value)?),
        "changes" | "act" => R::Changes(decode(value)?),
        "query" | "run" => R::Run(decode(value)?),
        _ => return Err(E::InvalidArguments),
    }))
}
pub fn render_scoped(
    tool: &str,
    args: &Value,
    data: impl Into<Fixture>,
    scope: &str,
) -> Result<stagecoach_mcp::output::Outcome, stagecoach_mcp::registry::FunctionError> {
    stagecoach_mcp::output::render_result(
        tool,
        args,
        fixture_result(tool, data)?.into_tool()?,
        scope,
    )
}
pub fn render(
    tool: &str,
    args: &Value,
    data: impl Into<Fixture>,
) -> Result<stagecoach_mcp::output::Outcome, stagecoach_mcp::registry::FunctionError> {
    render_scoped(tool, args, data, "")
}
/// The rows a continuation page delivers, whichever shape the server packed them in: one
/// `row`, or several packed into `rows` up to the item budget.
pub fn rows_of(page: &Value) -> Vec<Value> {
    match page["view"].as_str() {
        Some("row") => vec![page["value"].clone()],
        Some("rows") => page["values"].as_array().cloned().unwrap_or_default(),
        _ => Vec::new(),
    }
}

/// A calendar fixture the test keeps a handle on after the Core took the backend, so a
/// refusal can be scripted between writes and the server state read back afterwards.
pub struct SharedCalendar(pub Arc<Mutex<stagecoach_caldav::testing::FakeCalendar>>);
impl SharedCalendar {
    pub fn new(calendars: Vec<Calendar>) -> Self {
        Self(Arc::new(Mutex::new(
            stagecoach_caldav::testing::FakeCalendar::new(calendars, vec![]),
        )))
    }
    fn with<T>(&self, f: impl FnOnce(&stagecoach_caldav::testing::FakeCalendar) -> T) -> T {
        f(&self.0.lock().unwrap())
    }
}
impl stagecoach_types::calendar::CalendarBackend for SharedCalendar {
    fn calendars(&self) -> Result<Vec<Calendar>, stagecoach_types::calendar::CalendarError> {
        self.with(|b| b.calendars())
    }
    fn has_event_uid(
        &self,
        calendar: &str,
        uid: &str,
    ) -> Result<bool, stagecoach_types::calendar::CalendarError> {
        self.with(|b| b.has_event_uid(calendar, uid))
    }
    fn event_uids(
        &self,
        calendar: &str,
    ) -> Result<HashSet<String>, stagecoach_types::calendar::CalendarError> {
        self.with(|b| b.event_uids(calendar))
    }
    fn events(
        &self,
        calendar: &str,
        from: &str,
        to: &str,
    ) -> Result<Vec<Event>, stagecoach_types::calendar::CalendarError> {
        self.with(|b| b.events(calendar, from, to))
    }
    fn todos(
        &self,
        calendar: &str,
    ) -> Result<stagecoach_types::calendar::Census, stagecoach_types::calendar::CalendarError> {
        self.with(|b| b.todos(calendar))
    }
    fn get(
        &self,
        calendar: &str,
        id: &str,
    ) -> Result<Event, stagecoach_types::calendar::CalendarError> {
        self.with(|b| b.get(calendar, id))
    }
    fn get_object(
        &self,
        calendar: &str,
        id: &str,
    ) -> Result<stagecoach_types::calendar::CalendarObject, stagecoach_types::calendar::CalendarError>
    {
        self.with(|b| b.get_object(calendar, id))
    }
    fn create(
        &self,
        event: &Event,
        confirmed: bool,
    ) -> Result<
        stagecoach_types::calendar::CalendarMutation,
        stagecoach_types::calendar::CalendarError,
    > {
        self.with(|b| b.create(event, confirmed))
    }
    fn update(
        &self,
        event: &Event,
        expected_revision: &str,
        confirmed: bool,
    ) -> Result<
        stagecoach_types::calendar::CalendarMutation,
        stagecoach_types::calendar::CalendarError,
    > {
        self.with(|b| b.update(event, expected_revision, confirmed))
    }
    fn delete(
        &self,
        calendar: &str,
        id: &str,
        expected_revision: &str,
        confirmed: bool,
    ) -> Result<
        stagecoach_types::calendar::CalendarMutation,
        stagecoach_types::calendar::CalendarError,
    > {
        self.with(|b| b.delete(calendar, id, expected_revision, confirmed))
    }
    fn free_busy(
        &self,
        from: &str,
        to: &str,
    ) -> Result<
        Vec<stagecoach_types::calendar::BusyInterval>,
        stagecoach_types::calendar::CalendarError,
    > {
        self.with(|b| b.free_busy(from, to))
    }
}
