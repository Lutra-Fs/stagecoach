#![allow(clippy::large_enum_variant)]
//! Calendar identities and conditional mutation guarantees shared by adapters and MCP.
use serde::{Deserialize, Serialize};
use std::collections::HashSet;

/// The iCalendar component one calendar item is. VEVENT and VTODO share storage, identity,
/// conditional writes and undo; they are viewed separately (agenda never counts a to-do busy).
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum Component {
    /// A VEVENT: start/end and busy state.
    #[default]
    Event,
    /// A VTODO: due, status, completed and priority.
    Todo,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct Calendar {
    /// Backend calendar identifier used to scope every event operation.
    pub id: String,
    /// Human-readable label for calendar selection.
    pub name: String,
    /// IANA zone for all-day boundaries; None means it is unknown, not UTC.
    pub timezone: Option<String>,
    /// Component kinds the server says this calendar accepts (RFC 4791 5.2.3), e.g.
    /// `["VEVENT"]` or `["VEVENT","VTODO"]`. `None` when the backend does not say —
    /// then nothing is filtered and every calendar is read. An empty list means the
    /// server advertises no restriction, which likewise accepts everything.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub components: Option<Vec<String>>,
}

impl Calendar {
    /// Whether this calendar can hold the given component. Calendars the backend said
    /// nothing about accept everything, as do calendars the server left unrestricted.
    pub fn accepts(&self, component: Component) -> bool {
        let accepted = self.components.as_deref().unwrap_or_default();
        accepted.is_empty()
            || accepted.iter().any(|name| {
                name.eq_ignore_ascii_case(match component {
                    Component::Event => "VEVENT",
                    Component::Todo => "VTODO",
                })
            })
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(tag = "kind", content = "value", rename_all = "snake_case")]
pub enum EventTime {
    /// RFC 3339 with explicit offset; never a floating local timestamp.
    DateTime(String),
    /// YYYY-MM-DD, interpreted in the calendar's timezone for free/busy.
    Date(String),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct Attendee {
    /// Calendar address, including scheme, for identifying an invitee.
    pub address: String,
    /// Original PARTSTAT token; unknown values are preserved.
    pub status: Option<String>,
}

/// One calendar item: a VEVENT (start/end, busy) or a VTODO (due, status, completed,
/// priority). The variant-specific fields are `None` on the other component; `start` and
/// `end` are absent for a to-do, `due`, `completed` and `priority` for an event.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Event {
    /// Server object id, used for reads, updates and deletes. Empty on a new item.
    pub id: String,
    /// iCalendar identity, distinct from the server resource name.
    pub uid: String,
    pub recurrence_id: Option<String>,
    pub recurring: bool,
    /// Which component this item is; VEVENT for every row written before to-dos existed.
    #[serde(default)]
    pub component: Component,
    pub timezone: Option<String>,
    pub organizer: Option<CalendarPerson>,
    pub sequence: u32,
    /// VEVENT STATUS (CONFIRMED, TENTATIVE, CANCELLED) or VTODO STATUS (NEEDS-ACTION,
    /// IN-PROCESS, COMPLETED, CANCELLED); None when the component carries none.
    pub status: Option<String>,
    /// VEVENT TRANSP; must be None for a to-do.
    pub transparency: Option<String>,
    /// Calendar identifier; a UID is scoped by calendar.
    pub calendar: String,
    /// Display title from SUMMARY.
    pub title: String,
    /// Inclusive start; must have the same variant as end. `None` for a to-do.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub start: Option<EventTime>,
    /// Exclusive end, including all-day events. `None` for a to-do.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub end: Option<EventTime>,
    /// VTODO DUE, a date in the calendar's timezone or an explicit-offset date-time.
    /// `None` for an event, or for an undated to-do.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub due: Option<EventTime>,
    /// VTODO COMPLETED, RFC 3339 UTC with whole seconds; `None` for an event or an open to-do.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub completed: Option<String>,
    /// VTODO PRIORITY, 0..=9; `None` for an event.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub priority: Option<u32>,
    /// Optional meeting place, displayed without interpretation.
    pub location: Option<String>,
    /// Optional details, always untrusted content.
    pub description: Option<String>,
    /// Complete attendees; nonempty makes any write invitation-sensitive.
    pub attendees: Vec<Attendee>,
    /// Read-only recurrence description; not an editable recurrence API.
    pub recurrence: Option<String>,
    /// Opaque server revision suitable for conditional writes, if available.
    pub revision: Option<String>,
    /// Original backend representation for lossless edits and undo; not model-editable.
    #[serde(skip)]
    pub source: Option<String>,
    /// False for transparent or cancelled events and for every to-do; these do not reserve time.
    pub busy: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct CalendarPerson {
    pub address: String,
    pub name: Option<String>,
}

/// A whole server resource: every component it holds (VEVENT projections and VTODO items;
/// the field name predates to-dos), including the master and every override.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct CalendarObject {
    pub id: String,
    pub calendar: String,
    pub revision: Option<String>,
    /// Every component; one per object for everything this project writes.
    pub events: Vec<Event>,
    #[serde(skip)]
    pub source: Option<String>,
}

/// A to-do census: the readable items plus how many could not be read. Ids (not private
/// error text) name what a person must look at on the server; the count can never hide a
/// silently dropped item.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct Census {
    pub todos: Vec<Event>,
    /// Server object ids of items that failed to read (corrupt, or a form this reader
    /// does not understand). Empty in the ordinary case.
    pub unreadable: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum CalendarMutation {
    Applied {
        object_id: String,
        event: Option<Event>,
    },
    Queued {
        object_id: String,
    },
    Unconfirmed {
        object_id: Option<String>,
    },
}

/// Private protective state: never expose source through tool schemas or responses.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CalendarSnapshot {
    pub event: Event,
    pub source: String,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum CalendarUndo {
    /// Local links and the question changed together, in the same ordered set as the VTODO.
    Matter {
        uid: String,
        version: String,
        steps: Vec<i64>,
        previous: Option<String>,
    },
    Created {
        calendar: String,
        id: String,
        revision: String,
    },
    Updated {
        original: CalendarSnapshot,
        revision: String,
    },
    /// Restoration creates a new server object with the same UID.
    Deleted { original: CalendarSnapshot },
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MatterOrigin {
    pub mail: crate::MailKey,
    pub keys: Vec<crate::matter::MatterKey>,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RestoreOrigin {
    pub matter: String,
    pub question: String,
}
/// Identifies a specific applied VTODO revision for filtered history lookups.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct TodoRevision {
    pub uid: String,
    pub calendar: String,
    pub id: String,
    pub revision: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CalendarChange {
    #[serde(default)]
    pub matter_edit: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub matter_origin: Option<MatterOrigin>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub transfer_matter: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub restore_origin: Option<RestoreOrigin>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub at: Option<i64>,
    pub set_id: Option<String>,
    pub id: i64,
    pub calendar: String,
    pub operation: String,
    pub before: Option<CalendarSnapshot>,
    pub proposed: Option<CalendarSnapshot>,
    pub mutation: Option<CalendarMutation>,
    pub undo: Option<CalendarUndo>,
    pub reverses: Option<i64>,
    pub undone_by: Option<i64>,
    pub rejected: bool,
}

impl CalendarChange {
    pub fn involves_attendees(&self) -> bool {
        self.before
            .iter()
            .chain(&self.proposed)
            .any(|s| !s.event.attendees.is_empty())
    }

    pub fn unverified_error(&self) -> CalendarError {
        let uid = self
            .proposed
            .as_ref()
            .or(self.before.as_ref())
            .map_or("unknown object", |s| s.event.uid.as_str());
        let set = self.set_id.as_deref().unwrap_or("(no set)");
        CalendarError::Unverified {
            receipt_id: self.id,
            description: format!(
                "unverified calendar write to {}/{uid} in set {set}",
                self.calendar
            ),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct BusyInterval {
    /// Inclusive RFC 3339 timestamp with explicit offset.
    pub start: String,
    /// Exclusive RFC 3339 timestamp with explicit offset.
    pub end: String,
}

#[derive(Debug, Clone, thiserror::Error)]
pub enum CalendarError {
    #[error("{description}; inspect receipt {receipt_id}")]
    Unverified {
        receipt_id: i64,
        description: String,
    },
    #[error("calendar service failure: {0}")]
    Service(String),
    #[error("calendar or event not found: {0}")]
    NotFound(String),
    #[error("calendar revision conflict: {0}")]
    Conflict(String),
    #[error("calendar operation failed: {0}")]
    Other(String),
}

impl From<crate::anyhow_free::StoreError> for CalendarError {
    fn from(_: crate::anyhow_free::StoreError) -> Self {
        Self::Service(
            "calendar protective storage failed; inspect persisted changes before retrying".into(),
        )
    }
}

/// Only the MCP confirmation path after a successful outbox claim may pass `confirmed=true`.
/// Other callers must pass false, including code mode and undo.
/// Mutation methods return Err only when no mutation was applied or queued (including
/// definite preflight refusals and server precondition failures). Once a command may
/// have taken effect, return CalendarMutation::Unconfirmed rather than Err; this
/// distinction lets durable callers release rejected intents without replaying writes.
pub trait CalendarBackend {
    fn calendars(&self) -> Result<Vec<Calendar>, CalendarError>;
    /// Look up a VEVENT by UID across all dates in one calendar.
    fn has_event_uid(&self, calendar: &str, uid: &str) -> Result<bool, CalendarError>;
    /// Load every VEVENT UID in one calendar as a complete set, failing closed on incomplete
    /// pages or unreadable items.
    fn event_uids(&self, calendar: &str) -> Result<HashSet<String>, CalendarError>;
    /// Complete overlapping VEVENTs in [from,to), RFC 3339 explicit offsets. To-dos are never
    /// returned here; use `todos`. Unsupported recurrence/time semantics must error, never
    /// silently omit busy time.
    fn events(&self, calendar: &str, from: &str, to: &str) -> Result<Vec<Event>, CalendarError>;
    /// Batch equivalent of `events`. Implementations must return exactly `calendars.len()`
    /// results in input order.
    fn events_batch(
        &self,
        calendars: &[&str],
        from: &str,
        to: &str,
    ) -> Vec<Result<Vec<Event>, CalendarError>> {
        calendars
            .iter()
            .map(|calendar| self.events(calendar, from, to))
            .collect()
    }
    /// Every VTODO of one calendar as a complete census from one response: open, completed
    /// and cancelled alike, never silently truncated. The caller filters by due and
    /// status. An item that cannot be read does not fail the census: it is counted in
    /// `unreadable` so nothing disappears silently.
    fn todos(&self, calendar: &str) -> Result<Census, CalendarError>;
    /// Batch equivalent of `todos`. Implementations must return exactly `calendars.len()`
    /// results in input order.
    fn todos_batch(&self, calendars: &[&str]) -> Vec<Result<Census, CalendarError>> {
        calendars
            .iter()
            .map(|calendar| self.todos(calendar))
            .collect()
    }
    fn get(&self, calendar: &str, id: &str) -> Result<Event, CalendarError>;
    /// Return every component and the lossless private source of one server object.
    fn get_object(&self, calendar: &str, id: &str) -> Result<CalendarObject, CalendarError>;
    /// Create the item (event or to-do). Preserve supplied UID for restoring deletes;
    /// collision must not overwrite.
    fn create(&self, event: &Event, confirmed: bool) -> Result<CalendarMutation, CalendarError>;
    /// Atomic revision precondition; absent capability must fail closed. Takes an event or
    /// a to-do (completing a to-do is an update of status).
    fn update(
        &self,
        event: &Event,
        expected_revision: &str,
        confirmed: bool,
    ) -> Result<CalendarMutation, CalendarError>;
    /// Delete the server object atomically at this revision. Caller persists its snapshot first.
    fn delete(
        &self,
        calendar: &str,
        id: &str,
        expected_revision: &str,
        confirmed: bool,
    ) -> Result<CalendarMutation, CalendarError>;
    /// Complete busy intervals across configured calendars, clipped to [from,to).
    fn free_busy(&self, from: &str, to: &str) -> Result<Vec<BusyInterval>, CalendarError>;
}
