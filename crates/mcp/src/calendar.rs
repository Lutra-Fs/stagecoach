//! Calendar registry handlers and agenda presentation share the same read path.
use crate::registry::FunctionError;
use chrono::{Days, Utc};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use stagecoach_calendula::time;
use stagecoach_journal::calendar::{self as writes, Write};
use stagecoach_types::{self as core_types, calendar::*, Store};
use std::sync::Mutex;

pub type Backend = Mutex<Box<dyn CalendarBackend + Send>>;

/// The configured to-do lists from [calendar]: where mail becomes a to-do, and how the
/// message is linked. Resolved from calendar names to ids at write time.
#[derive(Clone, Default)]
pub struct Lists {
    pub groups: stagecoach_matters::live::ListGroups,
    pub event_calendar: Option<String>,
    pub todo: Option<String>,
    pub waiting: Option<String>,
    pub mail_link: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct MailEvent {
    pub key: String,
    pub folder: String,
    pub title: Option<String>,
    /// YYYY-MM-DD or RFC 3339 with an explicit offset.
    pub start: String,
    /// Exclusive end. Required for timed events.
    pub end: Option<String>,
    pub location: Option<String>,
    pub description: Option<String>,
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
#[expect(
    clippy::large_enum_variant,
    reason = "One owned result per call; keep write and confirmation payloads directly serializable."
)]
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
    let undo_available = !incomplete
        && !change.rejected
        && change.undone_by.is_none()
        && change.reverses.is_none()
        && change.undo.is_some();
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
pub(crate) struct TodoRevision {
    pub calendar: String,
    pub id: String,
    pub expected_revision: String,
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
    /// Matter bindings requiring inspection; other items remain readable.
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub binding_conflicts: std::collections::BTreeMap<String, String>,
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
/// An event candidate from mail that waits for the person's review, oldest first.
#[derive(Serialize, Deserialize, JsonSchema)]
pub struct AgendaReview {
    /// The mail's durable key and folder, as `read` needs them.
    pub key: String,
    pub folder: String,
    pub subject: String,
    pub sender: String,
    pub title: String,
    pub start: String,
    pub end: Option<String>,
    /// `unconfirmed`, `attendees`, `reschedule`, `cancellation` or `invalid_time`.
    pub reason: String,
    pub change: core_types::EventChangeKind,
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
    /// Event candidates from mail that wait for the person's review.
    #[serde(default)]
    pub event_reviews: Vec<AgendaReview>,
    /// Open to-dos: overdue first, then by due, then the undated ones (ties by title);
    /// never counted as busy.
    pub todos: Vec<AgendaTodo>,
    /// How many to-dos on the configured calendars could not be read at all (corrupt,
    /// or a form this reader does not understand). Zero in the ordinary case.
    pub unreadable: usize,
    pub week_available: bool,
}
pub(crate) fn calendar_error(error: CalendarError) -> FunctionError {
    match error {
        CalendarError::Conflict(_) => FunctionError::CalendarConflict,
        CalendarError::Other(message) => FunctionError::CalendarRefused(message),
        CalendarError::Unverified { .. } => FunctionError::CalendarRefused(error.to_string()),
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
    mut matters: stagecoach_matters::live::CalendarMatters,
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
    let calendars = matters.take_directory(backend).map_err(calendar_error)?;
    let event_ids: Vec<_> = calendars
        .iter()
        .filter(|calendar| calendar.accepts(Component::Event))
        .map(|calendar| calendar.id.as_str())
        .collect();
    let event_results = backend.events_batch(&event_ids, &from, &to);
    if event_results.len() != event_ids.len() {
        return Err(FunctionError::CalendarFailed);
    }
    let mut event_batches = event_results
        .into_iter()
        .collect::<Result<Vec<_>, _>>()
        .map_err(calendar_error)?
        .into_iter();
    let todo_ids: Vec<_> = calendars
        .iter()
        .filter(|calendar| calendar.accepts(Component::Todo))
        .map(|calendar| calendar.id.as_str())
        .collect();
    let todo_results = matters.take_todos_batch(backend, &todo_ids);
    if todo_results.len() != todo_ids.len() {
        return Err(FunctionError::CalendarFailed);
    }
    let mut todo_batches = todo_results
        .into_iter()
        .collect::<Result<Vec<_>, _>>()
        .map_err(calendar_error)?
        .into_iter();
    for calendar in calendars {
        let rows = if calendar.accepts(Component::Event) {
            event_batches.next().ok_or(FunctionError::CalendarFailed)?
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
            let census = todo_batches.next().ok_or(FunctionError::CalendarFailed)?;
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
                let matter = matters.records.remove(&identity);
                let frozen = matter.as_ref().is_some_and(|entry| entry.frozen);
                if !lists
                    && !frozen
                    && matter
                        .as_ref()
                        .is_none_or(|entry| entry.record.question.is_none())
                {
                    continue;
                }
                todos.push(AgendaTodo {
                    frozen,
                    matter: matter.map(|entry| entry.live_details(&todo)),
                    id: todo.id,
                    calendar: todo.calendar,
                    title: todo.title,
                    due: due.map(|d| d.to_rfc3339()),
                    status: todo.status,
                    priority: todo.priority,
                    overdue,
                    revision: todo.revision.clone(),
                    completable: !todo.recurring
                        && todo.recurrence_id.is_none()
                        && todo.revision.is_some(),
                    description: todo.description,
                });
            }
        }
    }
    for entry in matters.records.into_values() {
        let r = entry.record;
        if r.matter.state != core_types::matter::State::Open || !r.asks_about_deletion() {
            continue;
        }
        let frozen = entry.frozen;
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
        event_reviews: vec![],
        configured: true,
        message: (!matters.binding_conflicts.is_empty()).then(|| {
            matters
                .binding_conflicts
                .iter()
                .map(|(uid, reason)| format!("Matter {uid}: {reason}"))
                .collect::<Vec<_>>()
                .join("\n")
        }),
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
        week_available: true,
    })
}

/// Resolve a configured to-do list name to a calendar id. An exact id match wins over any
/// name; a name must name exactly one calendar, or the action refuses — a display name shared
/// by two calendars must never pick one by enumeration order, and a configured id must never
/// be shadowed by another calendar's display name. Fails closed when the name names nothing:
/// a to-do must never land in a calendar chosen by guesswork.
fn resolve_list(backend: &dyn CalendarBackend, name: &str) -> Result<String, FunctionError> {
    let calendars = backend.calendars().map_err(calendar_error)?;
    stagecoach_matters::live::resolve_list(&calendars, name).map_err(FunctionError::CalendarRefused)
}

fn read_source_mail(
    mail: &dyn core_types::MailBackend,
    folder: &str,
    key: &core_types::MailKey,
) -> Result<core_types::Message, FunctionError> {
    let at = mail
        .find(folder, key)
        .map_err(|_| FunctionError::OperationFailed)?
        .ok_or(FunctionError::OperationFailed)?;
    let message = mail.read(&at).map_err(|_| FunctionError::OperationFailed)?;
    if &message.envelope.key != key || at.folder != folder || message.envelope.at != at {
        return Err(FunctionError::OperationFailed);
    }
    Ok(message)
}

fn mail_source(envelope: &core_types::Envelope, lists: &Lists) -> String {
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
    description
}

pub(crate) struct MailServices<'a> {
    pub calendar: Option<&'a Backend>,
    pub mail: &'a Mutex<Box<dyn core_types::MailBackend + Send>>,
    pub store: &'a dyn Store,
}

pub(crate) fn mail_event(
    services: MailServices<'_>,
    input: MailEvent,
    lists: &Lists,
    zone: &str,
    ctx: &crate::core::Ctx,
) -> Result<bool, FunctionError> {
    let MailServices {
        calendar: backend,
        mail,
        store,
    } = services;
    let backend = backend.ok_or(FunctionError::CalendarUnavailable)?;
    let destination = lists.event_calendar.as_deref().ok_or_else(|| {
        FunctionError::CalendarRefused("configure [calendar] event_calendar".into())
    })?;
    let key = core_types::MailKey(input.key);
    let message = {
        let mail = mail.lock().map_err(|_| FunctionError::OperationFailed)?;
        read_source_mail(&**mail, &input.folder, &key)?
    };
    let (start, end) = core_types::mail_event::event_times(&input.start, input.end.as_deref())
        .ok_or(FunctionError::InvalidArguments)?;
    let b = backend.lock().map_err(|_| FunctionError::CalendarFailed)?;
    let calendars = b.calendars().map_err(calendar_error)?;
    let calendar = stagecoach_matters::live::resolve_list(&calendars, destination)
        .map_err(FunctionError::CalendarRefused)?;
    if !calendars
        .iter()
        .any(|c| c.id == calendar && c.accepts(Component::Event))
    {
        return Err(FunctionError::CalendarRefused(
            "configured calendar does not accept events".into(),
        ));
    }
    let uid = format!("stagecoach-mail-event-{}", key.0);
    let source = mail_source(&message.envelope, lists);
    let description = match input.description {
        Some(details) => format!("{details}\n\n{source}"),
        None => source,
    };
    let event = Event {
        uid,
        id: String::new(),
        calendar,
        component: Component::Event,
        title: input.title.unwrap_or(message.envelope.subject),
        start: Some(start),
        end: Some(end),
        timezone: Some(zone.into()),
        location: input.location,
        description: Some(description),
        busy: true,
        attendees: vec![],
        organizer: None,
        recurring: false,
        recurrence: None,
        recurrence_id: None,
        sequence: 0,
        status: None,
        transparency: None,
        due: None,
        completed: None,
        priority: None,
        revision: None,
        source: None,
    };
    let guard =
        core_types::OpLockGuard::acquire(store).map_err(|_| FunctionError::CalendarFailed)?;
    if b.has_event_uid(&event.calendar, &event.uid)
        .map_err(calendar_error)?
    {
        return Ok(false);
    }
    Ok(write_locked(&**b, &guard, Write::Create(event), ctx)?.incomplete())
}

/// Mail → to-do: one `act` action that reads the mail by durable key and creates a to-do in
/// the configured list. A calendar change in the call's set, so undo_walk reverses it with
/// every other calendar change.
pub(crate) fn mail_todo(
    services: MailServices<'_>,
    input: MailTodo,
    lists: &Lists,
    matter_owners: Option<&[String]>,
    zone: &str,
    ctx: &crate::core::Ctx,
) -> Result<bool, FunctionError> {
    let MailServices {
        calendar: backend,
        mail,
        store,
    } = services;
    let Some(backend) = backend else {
        return Err(FunctionError::CalendarUnavailable);
    };
    let key = stagecoach_types::MailKey(input.key);
    let message = {
        let mail = mail.lock().map_err(|_| FunctionError::OperationFailed)?;
        read_source_mail(&**mail, &input.folder, &key)?
    };
    let b = backend.lock().map_err(|_| FunctionError::CalendarFailed)?;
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
    let description = mail_source(envelope, lists);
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
                events: vec![],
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
        let mut session = stagecoach_matters::live::Session::open(
            &**b,
            store,
            stagecoach_matters::live::ListScope {
                action: lists.todo.as_deref().unwrap_or_default(),
                waiting: lists.waiting.as_deref().unwrap_or_default(),
                groups: &lists.groups,
            },
            &ctx.set_id,
            false,
        )
        .map_err(FunctionError::CalendarRefused)?;
        let outcome = session
            .intake_with_due(
                &message,
                &verdict,
                stagecoach_matters::local_day(now, zone).map_err(FunctionError::CalendarRefused)?,
                owners,
                due,
            )
            .map_err(|error| FunctionError::CalendarRefused(error.to_string()))?;
        use stagecoach_matters::live::IntakeOutcome;
        return match outcome {
            IntakeOutcome::Applied => Ok(false),
            IntakeOutcome::Deferred | IntakeOutcome::Refused(_) => Ok(true),
        };
    }
    let calendar = resolve_list(&**b, list)?;
    let todo = stagecoach_matters::live::mail_todo(
        format!("stagecoach-mail-{}", envelope.key.0),
        calendar,
        envelope.subject.clone(),
        description,
        due,
    );
    let result = write(&**b, Write::Create(todo), store, ctx)?;
    Ok(result.incomplete())
}

/// Parsed calendar requests share locking and one authoritative matter projection.
pub enum ReadRequest {
    Agenda(AgendaInput),
    Calendars,
    Items(ItemsInput),
    Events(EventsInput),
    Get(GetInput),
    FreeBusy(RangeInput),
}

// The wire DTOs convert to the journal's one canonical mutation command.
impl From<EventInput> for Write {
    fn from(input: EventInput) -> Self {
        Self::Create(input.event)
    }
}
impl From<UpdateInput> for Write {
    fn from(input: UpdateInput) -> Self {
        Self::Update {
            event: input.event,
            revision: input.expected_revision,
        }
    }
}
impl From<DeleteInput> for Write {
    fn from(input: DeleteInput) -> Self {
        Self::Delete {
            calendar: input.calendar,
            id: input.id,
            revision: input.expected_revision,
        }
    }
}

pub(crate) fn read(
    backend: Option<&Backend>,
    zone: &str,
    store: &dyn Store,
    request: ReadRequest,
    matters_enabled: bool,
    lists: &Lists,
) -> Result<crate::registry::CallResult, FunctionError> {
    use crate::registry::{CallResult, ToolResult};
    let Some(backend) = backend else {
        return if matches!(request, ReadRequest::Agenda(_)) {
            Ok(CallResult::Tool(ToolResult::Agenda(AgendaOutput {
                configured: false,
                message: Some("Calendar not configured".into()),
                date: None,
                time_zone: zone.into(),
                day_start: None,
                day_end: None,
                events: vec![],
                free_gaps: vec![],
                event_reviews: vec![],
                todos: vec![],
                unreadable: 0,
                week_available: false,
            })))
        } else {
            Err(FunctionError::CalendarUnavailable)
        };
    };
    let b = backend.lock().map_err(|_| FunctionError::CalendarFailed)?;
    let records = || {
        if !matters_enabled {
            return Ok(Default::default());
        }
        stagecoach_matters::live::calendar_projection(
            &**b,
            store,
            &lists.groups,
            lists.todo.as_deref().zip(lists.waiting.as_deref()),
        )
        .map_err(calendar_error)
    };
    match request {
        ReadRequest::Agenda(i) => {
            if let (Some(a), Some(b)) = (&i.from, &i.to) {
                valid_range(a, b)?;
            }
            let mut output = agenda(&**b, zone, i, records()?)?;
            // Reviews are the store's own record: they need no calendar write, only the person.
            output.event_reviews = stagecoach_store::event_reviews(store)
                .map_err(|_| FunctionError::OperationFailed)?
                .into_iter()
                .map(|r| AgendaReview {
                    key: r.key.0,
                    folder: r.folder,
                    subject: r.subject,
                    sender: r.sender,
                    title: r.title,
                    start: r.start,
                    end: r.end,
                    reason: r.reason,
                    change: r.change_kind,
                })
                .collect();
            Ok(CallResult::Tool(ToolResult::Agenda(output)))
        }
        ReadRequest::Calendars => Ok(CallResult::Calendars(CalendarsOutput {
            calendars: b.calendars().map_err(calendar_error)?,
        })),
        ReadRequest::Items(i) => {
            // The to-do census (code mode). Events keep their own bounded read,
            // `calendar.events`; there is no kind parameter to accept and then refuse.
            if let Some(list) = &i.calendar {
                valid_name(list)?;
            }
            let mut snapshot = records()?;
            let lists = match i.calendar {
                Some(id) => vec![id],
                None => snapshot
                    .take_directory(&**b)
                    .map_err(calendar_error)?
                    .into_iter()
                    .filter(|c| c.accepts(Component::Todo))
                    .map(|c| c.id)
                    .collect(),
            };
            let list_ids: Vec<_> = lists.iter().map(String::as_str).collect();
            let mut rows = Vec::new();
            let mut unreadable = Vec::new();
            let pages = snapshot.take_todos_batch(&**b, &list_ids);
            if pages.len() != list_ids.len() {
                return Err(FunctionError::CalendarFailed);
            }
            for page in pages {
                let page = page.map_err(calendar_error)?;
                rows.extend(page.todos);
                unreadable.extend(page.unreadable);
            }
            Ok(CallResult::Items(ItemsOutput {
                binding_conflicts: snapshot.binding_conflicts.clone(),
                items: rows
                    .into_iter()
                    .map(|event| {
                        let matched = snapshot
                            .records
                            .get(&(event.calendar.clone(), event.uid.clone()));
                        let frozen = matched.is_some_and(|entry| entry.frozen);
                        let matter = matched.map(|entry| entry.live_details(&event));
                        MatterItem {
                            event,
                            matter,
                            frozen,
                        }
                    })
                    .collect(),
                unreadable,
            }))
        }
        ReadRequest::Events(i) => {
            valid_range(&i.from, &i.to)?;
            valid_name(&i.calendar)?;
            Ok(CallResult::Events(EventsOutput {
                events: b
                    .events(&i.calendar, &i.from, &i.to)
                    .map_err(calendar_error)?,
            }))
        }
        ReadRequest::Get(i) => {
            valid_name(&i.calendar)?;
            valid_name(&i.id)?;
            Ok(CallResult::Object(ObjectOutput {
                object: b.get_object(&i.calendar, &i.id).map_err(calendar_error)?,
            }))
        }
        ReadRequest::FreeBusy(i) => {
            valid_range(&i.from, &i.to)?;
            Ok(CallResult::Busy(BusyOutput {
                busy: b.free_busy(&i.from, &i.to).map_err(calendar_error)?,
            }))
        }
    }
}
pub(crate) fn mutate(
    backend: Option<&Backend>,
    request: Write,
    store: &dyn Store,
    ctx: &crate::core::Ctx,
) -> Result<CalendarWriteOutput, FunctionError> {
    let b = backend
        .ok_or(FunctionError::CalendarUnavailable)?
        .lock()
        .map_err(|_| FunctionError::CalendarFailed)?;
    write(&**b, request, store, ctx)
}
/// Complete a to-do: the `act` action the card issues. Reads the object at
/// the revision the card's row carries — the same strong ETag the update path demands —
/// and refuses on mismatch, so a stale card conflicts instead of overwriting a newer
/// write. The change lands in the call's set, so the one undo walk reverses it.
pub(crate) fn complete_locked(
    backend: &dyn CalendarBackend,
    guard: &core_types::OpLockGuard<'_>,
    input: TodoRevision,
    ctx: &crate::core::Ctx,
) -> Result<CalendarWriteOutput, FunctionError> {
    valid_name(&input.calendar)?;
    valid_name(&input.id)?;
    if input.expected_revision.trim().is_empty() {
        return Err(FunctionError::InvalidArguments);
    }
    let object = backend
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
    todo.status = Some("COMPLETED".into());
    todo.completed = Some(Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true));
    write_locked(
        backend,
        guard,
        Write::Update {
            event: todo,
            revision: input.expected_revision,
        },
        ctx,
    )
}

pub(crate) fn undo(
    backend: Option<&Backend>,
    id: i64,
    store: &dyn Store,
    ctx: &crate::core::Ctx,
) -> Result<CalendarWriteOutput, FunctionError> {
    let b = backend
        .ok_or(FunctionError::CalendarUnavailable)?
        .lock()
        .map_err(|_| FunctionError::CalendarFailed)?;
    write(&**b, Write::Undo(id), store, ctx)
}
fn write(
    backend: &dyn CalendarBackend,
    write: Write,
    store: &dyn Store,
    ctx: &crate::core::Ctx,
) -> Result<CalendarWriteOutput, FunctionError> {
    let guard =
        core_types::OpLockGuard::acquire(store).map_err(|_| FunctionError::CalendarFailed)?;
    write_locked(backend, &guard, write, ctx)
}

fn write_locked(
    backend: &dyn CalendarBackend,
    guard: &core_types::OpLockGuard<'_>,
    write: Write,
    ctx: &crate::core::Ctx,
) -> Result<CalendarWriteOutput, FunctionError> {
    let preview = writes::preview_locked(backend, guard, write.clone()).map_err(calendar_error)?;
    if preview.involves_attendees() {
        return crate::confirmation::pending_calendar(
            &**guard,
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
    crate::confirmation::write_direct(backend, guard, write, &ctx.set_id)
        .map(CalendarWriteOutput::Applied)
}

#[cfg(test)]
mod tests {
    use super::*;

    struct ShortEventsBatchBackend;

    impl CalendarBackend for ShortEventsBatchBackend {
        fn calendars(&self) -> Result<Vec<Calendar>, CalendarError> {
            Ok(vec![Calendar {
                id: "work".into(),
                name: "Work".into(),
                timezone: Some("UTC".into()),
                components: Some(vec!["VEVENT".into(), "VTODO".into()]),
            }])
        }
        fn event_uids(&self, _: &str) -> Result<std::collections::HashSet<String>, CalendarError> {
            Ok(Default::default())
        }
        fn has_event_uid(&self, _: &str, _: &str) -> Result<bool, CalendarError> {
            Ok(false)
        }
        fn events(&self, _: &str, _: &str, _: &str) -> Result<Vec<Event>, CalendarError> {
            Ok(vec![])
        }
        fn events_batch(
            &self,
            _: &[&str],
            _: &str,
            _: &str,
        ) -> Vec<Result<Vec<Event>, CalendarError>> {
            vec![]
        }
        fn todos(&self, _: &str) -> Result<Census, CalendarError> {
            Ok(Census::default())
        }
        fn get(&self, _: &str, _: &str) -> Result<Event, CalendarError> {
            Err(CalendarError::NotFound("unused".into()))
        }
        fn get_object(&self, _: &str, _: &str) -> Result<CalendarObject, CalendarError> {
            Err(CalendarError::NotFound("unused".into()))
        }
        fn create(&self, _: &Event, _: bool) -> Result<CalendarMutation, CalendarError> {
            Err(CalendarError::Service("unused".into()))
        }
        fn update(&self, _: &Event, _: &str, _: bool) -> Result<CalendarMutation, CalendarError> {
            Err(CalendarError::Service("unused".into()))
        }
        fn delete(
            &self,
            _: &str,
            _: &str,
            _: &str,
            _: bool,
        ) -> Result<CalendarMutation, CalendarError> {
            Err(CalendarError::Service("unused".into()))
        }
        fn free_busy(&self, _: &str, _: &str) -> Result<Vec<BusyInterval>, CalendarError> {
            Ok(vec![])
        }
    }

    #[test]
    fn agenda_returns_calendar_failed_on_short_events_batch() {
        let input = AgendaInput {
            from: Some("2026-05-01T00:00:00Z".into()),
            to: Some("2026-05-02T00:00:00Z".into()),
            date: None,
            view: View::Day,
        };
        let err = agenda(
            &ShortEventsBatchBackend,
            "UTC",
            input,
            stagecoach_matters::live::CalendarMatters::default(),
        )
        .err()
        .expect("short events_batch must return error instead of panicking");
        assert!(matches!(err, FunctionError::CalendarFailed));
    }
}
