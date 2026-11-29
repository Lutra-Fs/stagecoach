//! Calendar registry handlers and agenda presentation share the same read path.
use crate::registry::{parse, FunctionError};
use chrono::{Days, Utc};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use stagecoach_calendula::time;
use stagecoach_calendula::writes::{self, Write};
use stagecoach_types::{self as core_types, calendar::*, Store};
use std::sync::Mutex;

pub type Backend = Mutex<Box<dyn CalendarBackend + Send>>;

/// The configured to-do lists from [calendar]: where mail becomes a to-do, and how the
/// message is linked. Resolved from calendar names to ids at write time.
#[derive(Clone, Default)]
pub struct Lists {
    pub groups: stagecoach_matters::live::ListGroups,
    pub todo: Option<String>,
    pub waiting: Option<String>,
    pub mail_link: Option<String>,
}

/// One mail to turn into a to-do (the `act` action `todo`).
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct MailTodo {
    /// Durable mail identity, as `status`/`read` report it.
    pub key: String,
    /// Folder the mail is in now; the to-do's description links back to it.
    pub folder: String,
    /// YYYY-MM-DD in the configured calendar timezone, or an RFC 3339 date-time.
    pub due: Option<String>,
}
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct EventInput {
    pub event: Event,
}
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct UpdateInput {
    pub event: Event,
    pub expected_revision: String,
}
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct DeleteInput {
    pub calendar: String,
    pub id: String,
    pub expected_revision: String,
}
#[derive(Serialize, Deserialize, JsonSchema)]
pub struct ObjectOutput {
    pub object: CalendarObject,
}
#[derive(Serialize, Deserialize, JsonSchema)]
pub struct CalendarChangeOutput {
    pub set_id: String,
    pub kind: String,
    pub subject: String,
    pub change_id: i64,
    pub calendar: String,
    pub operation: String,
    pub mutation: Option<CalendarMutation>,
    pub rejected: bool,
    pub state: crate::registry::ItemState,
    pub undone_by: Option<i64>,
    pub undo_available: bool,
    pub incomplete: bool,
    pub undo_instructions: String,
}
#[derive(Serialize, Deserialize, JsonSchema)]
#[serde(untagged)]
pub enum CalendarWriteOutput {
    Applied(CalendarChangeOutput),
    Pending(crate::registry::PendingOutput),
}
impl CalendarWriteOutput {
    pub(crate) fn incomplete(&self) -> bool {
        match self {
            Self::Applied(change) => change.incomplete,
            Self::Pending(item) => item.incomplete,
        }
    }
}
pub(crate) fn public_change(change: CalendarChange) -> CalendarChangeOutput {
    let incomplete =
        !change.rejected && !matches!(change.mutation, Some(CalendarMutation::Applied { .. }));
    let undo_available = !incomplete && change.undo.is_some() && change.undone_by.is_none();
    let mut instructions = if undo_available {
        format!(
            "Call act({{action:'undo',set_id:{:?}}}).",
            change.set_id.as_deref().unwrap_or_default()
        )
    } else {
        "No safe undo is available. Inspect changes and the server; do not replay uncertain writes."
            .into()
    };
    if change.operation == "restore_delete" {
        instructions.push_str(" Restored deletion as a new server object with the same UID.");
    }
    CalendarChangeOutput {
        set_id: change.set_id.clone().unwrap_or_default(),
        kind: "calendar_change".into(),
        subject: change
            .proposed
            .as_ref()
            .or(change.before.as_ref())
            .map(|s| s.event.title.clone())
            .or_else(|| match &change.mutation {
                Some(CalendarMutation::Applied { event: Some(e), .. }) => Some(e.title.clone()),
                _ => None,
            })
            .unwrap_or_default(),
        change_id: change.id,
        calendar: change.calendar,
        operation: change.operation,
        mutation: change.mutation,
        state: if change.rejected {
            crate::registry::ItemState::Rejected
        } else if incomplete {
            crate::registry::ItemState::Unverified
        } else {
            crate::registry::ItemState::Executed
        },
        rejected: change.rejected,
        undone_by: change.undone_by,
        undo_available,
        incomplete,
        undo_instructions: instructions,
    }
}
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RangeInput {
    pub from: String,
    pub to: String,
}
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct EventsInput {
    pub calendar: String,
    pub from: String,
    pub to: String,
}
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct GetInput {
    pub calendar: String,
    pub id: String,
}
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AgendaInput {
    pub from: Option<String>,
    pub to: Option<String>,
    /// YYYY-MM-DD in the configured calendar timezone. Defaults to today.
    pub date: Option<String>,
    #[serde(default)]
    pub view: View,
}
#[derive(Debug, Default, Deserialize, JsonSchema, PartialEq)]
#[serde(rename_all = "snake_case")]
pub enum View {
    #[default]
    Day,
    Week,
}
#[derive(Serialize, Deserialize, JsonSchema)]
pub struct CalendarsOutput {
    pub calendars: Vec<Calendar>,
}
#[derive(Serialize, Deserialize, JsonSchema)]
pub struct EventsOutput {
    pub events: Vec<Event>,
}
#[derive(Serialize, Deserialize, JsonSchema)]
pub struct BusyOutput {
    pub busy: Vec<BusyInterval>,
}
#[derive(Serialize, Deserialize, JsonSchema)]
pub struct AgendaEvent {
    pub id: String,
    pub calendar: String,
    pub title: String,
    pub start: String,
    pub end: String,
    pub place: Option<String>,
    pub description: Option<String>,
    pub attendees: Vec<String>,
    pub busy: bool,
}
/// The status a to-do write may set. `COMPLETED` stamps the completed time server-agnostically
/// (the adapter requires it).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum TodoStatus {
    NeedsAction,
    InProcess,
    Completed,
    Cancelled,
}
impl TodoStatus {
    fn as_status(self) -> &'static str {
        match self {
            Self::NeedsAction => "NEEDS-ACTION",
            Self::InProcess => "IN-PROCESS",
            Self::Completed => "COMPLETED",
            Self::Cancelled => "CANCELLED",
        }
    }
}
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CompleteInput {
    /// Calendar holding the to-do.
    pub calendar: String,
    /// Server object id of the to-do.
    pub id: String,
    pub expected_revision: String,
    pub status: TodoStatus,
    /// For `completed`: RFC 3339 UTC with whole seconds. Defaults to now.
    pub completed_at: Option<String>,
}
/// The to-do census read (code mode). Events keep their own bounded read,
/// `calendar.events`; there is no kind parameter to accept and then refuse.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ItemsInput {
    /// Calendar name or id; defaults to every calendar.
    pub calendar: Option<String>,
}
#[derive(Serialize, Deserialize, JsonSchema)]
pub struct ItemsOutput {
    pub items: Vec<MatterItem>,
    /// Server object ids of to-dos the census could not read (corrupt, or a form this
    /// reader does not understand). Empty in the ordinary case; never silent — an empty
    /// `items` beside these ids is a partial list, not a complete empty one.
    pub unreadable: Vec<String>,
}
#[derive(Serialize, Deserialize, JsonSchema)]
pub struct MatterItem {
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub frozen: bool,
    #[serde(flatten)]
    pub event: Event,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub matter: Option<core_types::matter::Details>,
}
#[derive(Serialize, Deserialize, JsonSchema)]
pub struct AgendaTodo {
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub frozen: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub matter: Option<core_types::matter::Details>,
    pub id: String,
    pub calendar: String,
    pub title: String,
    /// The to-do's due instant, RFC 3339; absent for an undated to-do, which lists
    /// after every dated one. Undated to-dos of a recurring series are not listed
    /// (a daily routine is not a task list).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub due: Option<String>,
    /// NEEDS-ACTION | IN-PROCESS when the server carries one; every row here is open.
    pub status: Option<String>,
    pub priority: Option<u32>,
    /// True when the to-do has a due date before the window's start.
    pub overdue: bool,
    /// The server revision the row was read at: what a completion must name as its
    /// expected_revision, so a stale card conflicts instead of overwriting.
    pub revision: Option<String>,
    /// False for recurring to-dos or rows without a revision: the completion action
    /// cannot be issued from this row.
    pub completable: bool,
    pub description: Option<String>,
}
#[derive(Serialize, Deserialize, JsonSchema)]
pub struct AgendaOutput {
    pub configured: bool,
    pub message: Option<String>,
    pub date: Option<String>,
    pub time_zone: String,
    pub day_start: Option<String>,
    pub day_end: Option<String>,
    pub events: Vec<AgendaEvent>,
    pub free_gaps: Vec<BusyInterval>,
    /// Open to-dos: overdue first, then by due, then the undated ones (ties by title);
    /// never counted as busy.
    pub todos: Vec<AgendaTodo>,
    /// How many to-dos on the configured calendars could not be read at all (corrupt,
    /// or a form this reader does not understand). Zero in the ordinary case.
    pub unreadable: usize,
    pub editing_available: bool,
    pub week_available: bool,
}
fn encode(value: impl Serialize) -> Result<Value, FunctionError> {
    serde_json::to_value(value).map_err(|_| FunctionError::OperationFailed)
}
pub(crate) fn calendar_error(error: CalendarError) -> FunctionError {
    match error {
        CalendarError::Conflict(_) => FunctionError::CalendarConflict,
        CalendarError::Other(message) | CalendarError::Unverified(message) => {
            FunctionError::CalendarRefused(message)
        }
        _ => FunctionError::CalendarFailed,
    }
}
fn valid_range(from: &str, to: &str) -> Result<(), FunctionError> {
    time::range(from, to)
        .map(|_| ())
        .map_err(|_| FunctionError::InvalidArguments)
}
fn valid_name(name: &str) -> Result<(), FunctionError> {
    if name.trim().is_empty() {
        Err(FunctionError::InvalidArguments)
    } else {
        Ok(())
    }
}
fn agenda(
    backend: &dyn CalendarBackend,
    zone: &str,
    input: AgendaInput,
    mut matters: std::collections::BTreeMap<(String, String), (core_types::matter::Record, bool)>,
) -> Result<AgendaOutput, FunctionError> {
    let zone = time::timezone(zone).map_err(calendar_error)?;
    let (from, to) = match (input.from, input.to) {
        (Some(from), Some(to)) => {
            time::range(&from, &to).map_err(|_| FunctionError::InvalidArguments)?
        }
        (None, None) => {
            let date = input
                .date
                .map(|d| time::date(&d))
                .transpose()
                .map_err(|_| FunctionError::InvalidArguments)?
                .unwrap_or_else(|| Utc::now().with_timezone(&zone).date_naive());
            let end = date
                .checked_add_days(Days::new(if input.view == View::Week { 7 } else { 1 }))
                .ok_or(FunctionError::InvalidArguments)?;
            (
                time::midnight(date, zone).map_err(calendar_error)?,
                time::midnight(end, zone).map_err(calendar_error)?,
            )
        }
        _ => return Err(FunctionError::InvalidArguments),
    };
    let (from, to) = (from.to_rfc3339(), to.to_rfc3339());
    let mut events = Vec::new();
    let mut busy = Vec::new();
    let mut todos = Vec::new();
    let mut unreadable = 0usize;
    // Compute gaps from this same snapshot; no second backend query can disagree with the card.
    // Calendars the server says accept no VEVENT are not read for events, and the to-do
    // census runs only where a VTODO can live: when the backend says nothing about a
    // calendar's components, everything is read (never a silent loss).
    for calendar in backend.calendars().map_err(calendar_error)? {
        let rows = if calendar.accepts(Component::Event) {
            backend
                .events(&calendar.id, &from, &to)
                .map_err(calendar_error)?
        } else {
            Vec::new()
        };
        busy.extend(
            time::busy_events(&rows, calendar.timezone.as_deref(), &from, &to)
                .map_err(calendar_error)?,
        );
        for event in rows {
            let (start, end) =
                time::event_bounds(&event, calendar.timezone.as_deref()).map_err(calendar_error)?;
            events.push(AgendaEvent {
                id: event.id,
                calendar: event.calendar,
                title: event.title,
                start: start.to_rfc3339(),
                end: end.to_rfc3339(),
                place: event.location,
                description: event.description,
                attendees: event.attendees.into_iter().map(|a| a.address).collect(),
                busy: event.busy,
            });
        }
        // Open to-dos: overdue, due in the window, then the undated ones — a separate
        // list, never busy. Undated rows of a recurring series stay out (a daily
        // routine is not a task list). An item that cannot be read is counted, never
        // dropped silently.
        if calendar.accepts(Component::Todo) {
            let census = backend.todos(&calendar.id).map_err(calendar_error)?;
            unreadable += census.unreadable.len();
            for todo in census.todos {
                let open = todo
                    .status
                    .as_deref()
                    .is_none_or(|s| s != "COMPLETED" && s != "CANCELLED");
                if !open {
                    continue;
                }
                let due =
                    time::due_at(&todo, calendar.timezone.as_deref()).map_err(calendar_error)?;
                let window_start = time::timestamp(&from).map_err(calendar_error)?;
                let window_end = time::timestamp(&to).map_err(calendar_error)?;
                let overdue = due.is_some_and(|d| d < window_start);
                // A dated to-do lists when overdue or due inside the window; an undated
                // one lists unless it belongs to a recurring series.
                let lists = if due.is_some() {
                    overdue || due.is_some_and(|d| d < window_end)
                } else {
                    !todo.recurring && todo.recurrence_id.is_none()
                };
                let identity = (todo.calendar.clone(), todo.uid.clone());
                let matter = matters.remove(&identity);
                let frozen = matter.as_ref().is_some_and(|(_, frozen)| *frozen);
                if !lists && !frozen && !matter.as_ref().is_some_and(|(r, _)| r.question.is_some())
                {
                    continue;
                }
                todos.push(AgendaTodo {
                    frozen,
                    matter: matter.map(|(r, _)| {
                        let mut d = r.details();
                        d.next_step = todo.description.clone();
                        d
                    }),
                    id: todo.id,
                    calendar: todo.calendar,
                    title: todo.title,
                    due: due.map(|d| d.to_rfc3339()),
                    status: todo.status,
                    priority: todo.priority,
                    overdue,
                    revision: todo.revision.clone(),
                    completable: !todo.recurring
                        && !todo.recurrence_id.is_some()
                        && todo.revision.is_some(),
                    description: todo.description,
                });
            }
        }
    }
    for (r, frozen) in matters.into_values().filter(|(r, _)| {
        r.matter.state == core_types::matter::State::Open
            && r.question
                .as_ref()
                .is_some_and(|q| q.text == stagecoach_matters::live::DELETED)
    }) {
        if let Some(e) = &r.cache.todo {
            todos.push(AgendaTodo {
                frozen,
                matter: Some(r.details()),
                id: e.id.clone(),
                calendar: e.calendar.clone(),
                title: e.title.clone(),
                due: None,
                status: None,
                priority: None,
                overdue: false,
                revision: None,
                completable: false,
                description: e.description.clone(),
            });
        }
    }
    events.sort_by_key(|e| time::timestamp(&e.start).unwrap());
    // Overdue first, then by due, then the undated ones (`None` would otherwise sort
    // before every date); ties by title.
    todos.sort_by(|a, b| {
        b.overdue
            .cmp(&a.overdue)
            .then_with(|| b.due.is_some().cmp(&a.due.is_some()))
            .then_with(|| a.due.cmp(&b.due))
            .then_with(|| a.title.cmp(&b.title))
    });
    let gaps = time::free_gaps(&busy, &from, &to).map_err(calendar_error)?;
    Ok(AgendaOutput {
        configured: true,
        message: None,
        date: Some(
            time::timestamp(&from)
                .map_err(calendar_error)?
                .with_timezone(&zone)
                .date_naive()
                .to_string(),
        ),
        time_zone: zone.to_string(),
        day_start: Some(from),
        day_end: Some(to),
        events,
        free_gaps: gaps,
        todos,
        unreadable,
        editing_available: false,
        week_available: true,
    })
}

/// Resolve a configured to-do list name to a calendar id. Fails closed when the name names
/// nothing: a to-do must never land in a calendar chosen by guesswork.
/// Resolve a configured to-do list name to a calendar id. An exact id match wins over
/// any name; a name must name exactly one calendar, or the action refuses — a display
/// name shared by two calendars must never pick one by enumeration order, and a
/// configured id must never be shadowed by another calendar's display name.
fn resolve_list(backend: &dyn CalendarBackend, name: &str) -> Result<String, FunctionError> {
    let calendars = backend.calendars().map_err(calendar_error)?;
    stagecoach_matters::live::resolve_list(&calendars, name).map_err(FunctionError::CalendarRefused)
}

/// Mail → to-do: one `act` action that reads the mail by durable key and creates a to-do in
/// the configured list. A calendar change in the call's set, so undo_walk reverses it with
/// every other calendar change.
pub(crate) fn mail_todo(
    backend: Option<&Backend>,
    workflow: &crate::confirmation::MailWorkflow<'_>,
    input: MailTodo,
    lists: &Lists,
    matter_owners: Option<&[String]>,
    zone: &str,
    ctx: &crate::core::Ctx,
) -> Result<bool, FunctionError> {
    let Some(backend) = backend else {
        return Err(FunctionError::CalendarUnavailable);
    };
    let (mail, store) = (workflow.writer, workflow.store);
    let b = backend.lock().map_err(|_| FunctionError::CalendarFailed)?;
    let key = stagecoach_types::MailKey(input.key);
    let at = mail
        .find(&input.folder, &key)
        .map_err(|_| FunctionError::OperationFailed)?
        .ok_or(FunctionError::OperationFailed)?;
    let message = mail.read(&at).map_err(|_| FunctionError::OperationFailed)?;
    if message.envelope.key != key || message.envelope.at != at {
        return Err(FunctionError::OperationFailed);
    }
    // Waiting mail goes to the waiting list when one is configured and the mail's own
    // verdict says someone else owes the person something; everything else uses todo_list.
    let waiting = store
        .verdict(&key)
        .map_err(|_| FunctionError::OperationFailed)?
        .is_some_and(|v| {
            matches!(
                v.body,
                core_types::VerdictBody::Judged {
                    kind: core_types::Kind::Waiting,
                    ..
                }
            )
        });
    let configured = if waiting {
        lists.waiting.as_ref().or(lists.todo.as_ref())
    } else {
        lists.todo.as_ref()
    };
    let list = configured.ok_or_else(|| {
        FunctionError::CalendarRefused("set [calendar] todo_list to turn mail into to-dos".into())
    })?;
    // The authoritative subject, sender and a link back to the message. Mail text is
    // untrusted: it lands in the to-do's description, never in instructions.
    let envelope = &message.envelope;
    let mut description = format!(
        "From: {} <{}>\nFolder: {}",
        envelope.from_name, envelope.from_addr, envelope.at.folder
    );
    if let Some(template) = &lists.mail_link {
        let link = template
            .replace("{key}", &envelope.key.0)
            .replace("{folder}", &envelope.at.folder);
        description.push_str(&format!("\n{}", link));
    }
    // A date (YYYY-MM-DD) lands as a date-valued DUE in the calendar's configured zone;
    // anything else must be an RFC 3339 date-time with an explicit offset.
    let due = match input.due.as_deref() {
        None => None,
        Some(d) if d.len() == 10 => {
            time::date(d).map_err(|_| FunctionError::InvalidArguments)?;
            Some(EventTime::Date(d.to_owned()))
        }
        Some(d) => {
            time::timestamp(d).map_err(|_| FunctionError::InvalidArguments)?;
            Some(EventTime::DateTime(d.to_owned()))
        }
    };
    if let Some(owners) = matter_owners {
        use core_types::{Kind, Verdict, VerdictBody};
        let now = Utc::now().timestamp();
        let existing = store
            .verdict(&key)
            .map_err(|_| FunctionError::OperationFailed)?;
        let mut body = existing
            .map(|v| v.body)
            .unwrap_or(VerdictBody::Unjudgeable {
                error: String::new(),
                fail_count: 0,
                retry_after: 0,
            });
        if let VerdictBody::Judged {
            kind,
            next_step,
            deadline,
            ..
        } = &mut body
        {
            if *kind != Kind::Waiting {
                *kind = Kind::UserAction;
            }
            if next_step.is_empty() {
                *next_step = description;
            }
            if input.due.is_some() {
                *deadline = input.due;
            }
        } else {
            body = VerdictBody::Judged {
                kind: Kind::UserAction,
                folder: None,
                content_class: String::new(),
                suggest_delete: false,
                next_step: description,
                deadline: input.due,
                attachment_unread: false,
            };
        }
        let verdict = Verdict {
            key,
            body,
            model: "card".into(),
            policy: String::new(),
            score: None,
            at: now,
        };
        let mut session = stagecoach_matters::live::Session::open_groups(
            &**b,
            store,
            lists.todo.as_deref().unwrap_or_default(),
            lists.waiting.as_deref().unwrap_or_default(),
            &lists.groups,
            &ctx.set_id,
            false,
        )
        .map_err(FunctionError::CalendarRefused)?;
        // Intake already budgets moves and calendar records. Its CLI view omits this
        // subject's outbox, whose pending confirmations and saved drafts also need undo.
        if ctx.subject != "cli" {
            let rows = store
                .changes(Some(&ctx.set_id), &ctx.subject)
                .map_err(|_| FunctionError::OperationFailed)?;
            let outbox = rows
                .iter()
                .filter(|row| {
                    matches!(row, core_types::ChangeRecord::Outbox(_))
                        && crate::core::undo::undoable(row)
                })
                .count();
            if outbox > 0 {
                session
                    .select_set(&ctx.set_id, outbox)
                    .map_err(FunctionError::CalendarRefused)?;
            }
        }
        let applied = session
            .intake_with_due(
                &message,
                &verdict,
                stagecoach_matters::local_day(now, zone).map_err(FunctionError::CalendarRefused)?,
                owners,
                due,
            )
            .map_err(FunctionError::CalendarRefused)?;
        if session.capacity_deferred() {
            return Err(FunctionError::RunCapacity);
        }
        return Ok(!applied);
    }
    let calendar = resolve_list(&**b, list)?;
    let todo = stagecoach_calendula::todo::mail_todo(
        format!("stagecoach-mail-{}", envelope.key.0),
        calendar,
        envelope.subject.clone(),
        description,
        due,
    );
    let result = write(&**b, store, Write::Create(todo), workflow, ctx)?;
    Ok(result.incomplete())
}

pub(crate) fn call(
    backend: Option<&Backend>,
    zone: &str,
    store: &dyn Store,
    name: &str,
    args: Value,
    matters_enabled: bool,
    lists: &Lists,
) -> Result<Value, FunctionError> {
    let Some(backend) = backend else {
        return if name == "agenda" {
            encode(AgendaOutput {
                configured: false,
                message: Some("Calendar not configured".into()),
                date: None,
                time_zone: zone.into(),
                day_start: None,
                day_end: None,
                events: vec![],
                free_gaps: vec![],
                todos: vec![],
                unreadable: 0,
                editing_available: false,
                week_available: false,
            })
        } else {
            Err(FunctionError::CalendarUnavailable)
        };
    };
    let b = backend.lock().map_err(|_| FunctionError::CalendarFailed)?;
    let records = || -> Result<std::collections::BTreeMap<_, _>, FunctionError> {
        let mut joined = std::collections::BTreeMap::new();
        if !matters_enabled {
            return Ok(joined);
        }
        let mut records =
            stagecoach_matters::read_records(store).map_err(FunctionError::CalendarRefused)?;
        let mut scope = None;
        if !records.is_empty() {
            if let (Some(action), Some(waiting)) = (&lists.todo, &lists.waiting) {
                let calendars = b.calendars().map_err(calendar_error)?;
                let roles = lists
                    .groups
                    .resolve(&calendars, action, waiting)
                    .map_err(FunctionError::CalendarRefused)?;
                let live = stagecoach_calendula::todo::lists::ListedTodos::read(&**b, &roles)
                    .map_err(calendar_error)?;
                let missing = records
                    .iter()
                    .any(|r| !live.todos.contains_key(r.todo_uid()));
                let (outside, readable) = if missing {
                    stagecoach_matters::live::outside_locations(&**b, &calendars, &roles)
                } else {
                    Default::default()
                };
                records.retain_mut(|r| match live.todos.get(r.todo_uid()) {
                    Some(todo) if !live.duplicates.contains(r.todo_uid()) => {
                        if !r.same_step(todo, roles[&todo.calendar])
                            || r.question
                                .as_ref()
                                .is_some_and(|q| q.text == stagecoach_matters::live::DELETED)
                        {
                            r.question = None;
                        }
                        r.calendar = todo.calendar.clone();
                        true
                    }
                    None if outside.contains_key(r.todo_uid()) => {
                        r.calendar = outside[r.todo_uid()].clone();
                        r.question = None;
                        true
                    }
                    None => live.complete && readable && roles.contains_key(&r.calendar),
                    _ => false,
                });
                scope = Some(roles);
            }
        }
        for record in records {
            let is_frozen = scope
                .as_ref()
                .is_some_and(|roles| !roles.contains_key(&record.calendar));
            joined.insert(
                (record.calendar.clone(), record.todo_uid().to_owned()),
                (record, is_frozen),
            );
        }
        Ok(joined)
    };
    match name {
        "agenda" => {
            let i: AgendaInput = parse(args)?;
            if let (Some(a), Some(b)) = (&i.from, &i.to) {
                valid_range(a, b)?;
            }
            agenda(&**b, zone, i, records()?).and_then(encode)
        }
        "calendar.calendars" => encode(CalendarsOutput {
            calendars: b.calendars().map_err(calendar_error)?,
        }),
        "calendar.items" => {
            // The to-do census (code mode). Events keep their own bounded read,
            // `calendar.events`; there is no kind parameter to accept and then refuse.
            let i: ItemsInput = parse(args)?;
            let mut rows = Vec::new();
            let mut unreadable = Vec::new();
            match &i.calendar {
                Some(calendar) => {
                    valid_name(calendar)?;
                    let census = b.todos(calendar).map_err(calendar_error)?;
                    rows = census.todos;
                    unreadable = census.unreadable;
                }
                None => {
                    for calendar in b.calendars().map_err(calendar_error)? {
                        let census = b.todos(&calendar.id).map_err(calendar_error)?;
                        rows.extend(census.todos);
                        unreadable.extend(census.unreadable);
                    }
                }
            }
            let records = records()?;
            encode(ItemsOutput {
                items: rows
                    .into_iter()
                    .map(|event| {
                        let matched = records.get(&(event.calendar.clone(), event.uid.clone()));
                        let frozen = matched.is_some_and(|(_, frozen)| *frozen);
                        let matter = matched.map(|(r, _)| {
                            let mut d = r.details();
                            d.next_step = event.description.clone();
                            d
                        });
                        MatterItem {
                            event,
                            matter,
                            frozen,
                        }
                    })
                    .collect(),
                unreadable,
            })
        }
        "calendar.events" => {
            let i: EventsInput = parse(args)?;
            valid_range(&i.from, &i.to)?;
            valid_name(&i.calendar)?;
            encode(EventsOutput {
                events: b
                    .events(&i.calendar, &i.from, &i.to)
                    .map_err(calendar_error)?,
            })
        }
        "calendar.get" => {
            let i: GetInput = parse(args)?;
            valid_name(&i.calendar)?;
            valid_name(&i.id)?;
            encode(ObjectOutput {
                object: b.get_object(&i.calendar, &i.id).map_err(calendar_error)?,
            })
        }
        "calendar.freeBusy" => {
            let i: RangeInput = parse(args)?;
            valid_range(&i.from, &i.to)?;
            encode(BusyOutput {
                busy: b.free_busy(&i.from, &i.to).map_err(calendar_error)?,
            })
        }
        _ => Err(FunctionError::InvalidArguments),
    }
}
pub(crate) fn call_write(
    backend: Option<&Backend>,
    store: &dyn Store,
    name: &str,
    args: Value,
    workflow: &crate::confirmation::MailWorkflow<'_>,
    ctx: &crate::core::Ctx,
) -> Result<CalendarWriteOutput, FunctionError> {
    let b = backend
        .ok_or(FunctionError::CalendarUnavailable)?
        .lock()
        .map_err(|_| FunctionError::CalendarFailed)?;
    match name {
        "calendar.create" => {
            let i: EventInput = parse(args)?;
            write(&**b, store, Write::Create(i.event), workflow, ctx)
        }
        "calendar.update" => {
            let i: UpdateInput = parse(args)?;
            write(
                &**b,
                store,
                Write::Update {
                    event: i.event,
                    revision: i.expected_revision,
                },
                workflow,
                ctx,
            )
        }
        "calendar.delete" => {
            let i: DeleteInput = parse(args)?;
            write(
                &**b,
                store,
                Write::Delete {
                    calendar: i.calendar,
                    id: i.id,
                    revision: i.expected_revision,
                },
                workflow,
                ctx,
            )
        }
        _ => Err(FunctionError::InvalidArguments),
    }
}
/// Complete (or reopen) a to-do: the `act` action the card issues. Reads the object at
/// the revision the card's row carries — the same strong ETag the update path demands —
/// and refuses on mismatch, so a stale card conflicts instead of overwriting a newer
/// write. The change lands in the call's set, so the one undo walk reverses it.
pub(crate) fn complete_todo(
    backend: Option<&Backend>,
    store: &dyn Store,
    input: CompleteInput,
    workflow: &crate::confirmation::MailWorkflow<'_>,
    ctx: &crate::core::Ctx,
) -> Result<CalendarWriteOutput, FunctionError> {
    let Some(backend) = backend else {
        return Err(FunctionError::CalendarUnavailable);
    };
    let b = backend.lock().map_err(|_| FunctionError::CalendarFailed)?;
    valid_name(&input.calendar)?;
    valid_name(&input.id)?;
    if input.expected_revision.trim().is_empty() {
        return Err(FunctionError::InvalidArguments);
    }
    let object = b
        .get_object(&input.calendar, &input.id)
        .map_err(calendar_error)?;
    if object.revision.as_deref() != Some(input.expected_revision.as_str()) {
        return Err(FunctionError::CalendarConflict);
    }
    let mut todo = match object.events.into_iter().next() {
        Some(todo) if todo.component == Component::Todo => todo,
        _ => {
            return Err(FunctionError::CalendarRefused(
                "the object is not a to-do; use calendar.update for events".into(),
            ))
        }
    };
    if todo.recurring || todo.recurrence_id.is_some() {
        return Err(FunctionError::CalendarRefused(
            "recurring to-dos are read-only; use the calendar client".into(),
        ));
    }
    let completed_at = match input.status {
        TodoStatus::Completed => Some(
            input
                .completed_at
                .unwrap_or_else(|| Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true)),
        ),
        _ => None,
    };
    if let Some(at) = &completed_at {
        let stamp = time::timestamp(at).map_err(|_| FunctionError::InvalidArguments)?;
        if stamp.timestamp_subsec_nanos() != 0 || stamp != stamp.with_timezone(&chrono::Utc) {
            return Err(FunctionError::InvalidArguments);
        }
    }
    todo.status = Some(input.status.as_status().to_owned());
    todo.completed = completed_at;
    write(
        &**b,
        store,
        Write::Update {
            event: todo,
            revision: input.expected_revision,
        },
        workflow,
        ctx,
    )
}

pub(crate) fn undo(
    backend: Option<&Backend>,
    store: &dyn Store,
    id: i64,
    workflow: &crate::confirmation::MailWorkflow<'_>,
    ctx: &crate::core::Ctx,
) -> Result<CalendarWriteOutput, FunctionError> {
    let b = backend
        .ok_or(FunctionError::CalendarUnavailable)?
        .lock()
        .map_err(|_| FunctionError::CalendarFailed)?;
    write(&**b, store, Write::Undo(id), workflow, ctx)
}
fn write(
    backend: &dyn CalendarBackend,
    store: &dyn Store,
    write: Write,
    workflow: &crate::confirmation::MailWorkflow<'_>,
    ctx: &crate::core::Ctx,
) -> Result<CalendarWriteOutput, FunctionError> {
    let preview = writes::preview(backend, store, write.clone()).map_err(calendar_error)?;
    if preview
        .before
        .iter()
        .chain(preview.proposed.iter())
        .any(|s| !s.event.attendees.is_empty())
    {
        return workflow
            .pending_calendar(
                &ctx.subject,
                &ctx.set_id,
                crate::confirmation::CalendarConfirmation {
                    calendar_write: write,
                    before: preview.before.map(|s| s.event),
                    proposed: preview.proposed.map(|s| s.event),
                    operation: preview.operation,
                },
                Utc::now().timestamp(),
            )
            .map(CalendarWriteOutput::Pending);
    }
    writes::execute_in_set(backend, store, write, false, Some(&ctx.set_id))
        .map_err(calendar_error)
        .map(public_change)
        .map(CalendarWriteOutput::Applied)
}
pub(crate) fn confirm(
    backend: Option<&Backend>,
    store: &dyn Store,
    write: Write,
    set_id: &str,
) -> Result<CalendarChangeOutput, FunctionError> {
    let b = backend
        .ok_or(FunctionError::CalendarUnavailable)?
        .lock()
        .map_err(|_| FunctionError::CalendarFailed)?;
    writes::execute_in_set(&**b, store, write, true, Some(set_id))
        .map_err(calendar_error)
        .map(public_change)
}
