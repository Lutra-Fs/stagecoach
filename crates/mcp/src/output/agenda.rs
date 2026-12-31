//! `agenda`: events and free gaps, clipped display text with `calendar.get` continuations.
use super::*;
#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema)]
pub struct AgendaData {
    pub configured: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub message: Option<Clipped>,
    pub date: Option<String>,
    pub time_zone: String,
    pub day_start: Option<String>,
    pub day_end: Option<String>,
    pub events: Page<AgendaRow>,
    pub free_gaps: Page<GapRow>,
    /// Event candidates from mail that wait for the person's review, oldest first.
    pub event_reviews: Page<ReviewRow>,
    /// Open to-dos and pending questions, ordered by due date.
    pub todos: Page<TodoRow>,
    /// Calendar objects that could not be read.
    pub unreadable: usize,
    pub week_available: bool,
}
#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema)]
pub struct AgendaRow {
    pub id: String,
    pub calendar: String,
    pub title: Clipped,
    pub start: String,
    pub end: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub place: Option<Clipped>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<Clipped>,
    /// Present when any display field was clipped; `calendar.get` returns the whole event.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub next: Option<Next>,
    pub attendees: Vec<Clipped>,
    pub busy: bool,
}
impl Recover for AgendaRow {
    fn recovery(&self) -> Option<Next> {
        self.next.clone()
    }
    fn clipped(&self) -> bool {
        self.title.was_cut()
            || self.place.as_ref().is_some_and(Clipped::was_cut)
            || self.description.as_ref().is_some_and(Clipped::was_cut)
            || self.attendees.iter().any(Clipped::was_cut)
    }
}
#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema)]
pub struct GapRow {
    pub start: String,
    pub end: String,
}
impl Recover for GapRow {}
/// One event candidate from mail that waits for review, with the mail it came from.
/// `reason` and `change` are codes a card names in its own words, never shown as they are.
#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema)]
pub struct ReviewRow {
    pub key: String,
    pub folder: String,
    pub subject: Clipped,
    pub sender: Clipped,
    pub title: Clipped,
    pub start: String,
    /// Absent for an open-ended or undated candidate.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub end: Option<String>,
    pub reason: String,
    pub change: stagecoach_types::EventChangeKind,
}
impl Recover for ReviewRow {
    fn recovery(&self) -> Option<Next> {
        self.clipped().then(|| {
            Next::call(
                "read",
                serde_json::json!({"key":self.key,"folder":self.folder}),
            )
        })
    }
    fn clipped(&self) -> bool {
        self.subject.was_cut() || self.sender.was_cut() || self.title.was_cut()
    }
}

/// One to-do row: identities plain, display text clipped with its own `calendar.get` call.
/// Every row is an open to-do, so there is no completed timestamp here.
#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema)]
pub struct TodoRow {
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub frozen: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub matter: Option<MatterRow>,
    pub id: String,
    pub calendar: String,
    pub title: Clipped,
    /// The to-do's due instant, RFC 3339; absent for an undated to-do, which lists after
    /// every dated one. A recurring series without a due date is not listed at all.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub due: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub status: Option<String>,
    pub overdue: bool,
    /// The revision this row was read at: what a completion must name. Never clipped —
    /// an identity, like id and calendar.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub revision: Option<String>,
    /// False for recurring to-dos or rows without a revision: the completion action
    /// cannot be issued from this row.
    pub completable: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<Clipped>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub next: Option<Next>,
}
#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema)]
pub struct MatterRow {
    pub uid: String,
    pub next_step: Option<Clipped>,
    pub question: Option<stagecoach_types::matter::Question>,
    pub mails: Page<LinkedRow>,
}
#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema)]
pub struct LinkedRow {
    pub subject: Clipped,
    pub sender: Clipped,
    pub key: String,
    /// Present when the current mail location is established.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(with = "String")]
    pub folder: Option<String>,
}
impl Recover for LinkedRow {
    fn recovery(&self) -> Option<Next> {
        (self.folder.is_some() && (self.subject.was_cut() || self.sender.was_cut())).then(|| {
            Next::call(
                "read",
                serde_json::json!({"key":self.key,"folder":self.folder}),
            )
        })
    }
}
/// A linked mail as a row: identities plain, display text clipped.
pub(super) fn linked_row(m: stagecoach_types::matter::MailRef) -> LinkedRow {
    LinkedRow {
        subject: Clipped::short(m.subject),
        sender: Clipped::short(m.sender),
        key: m.key,
        folder: m.folder,
    }
}
impl Recover for TodoRow {
    fn recovery(&self) -> Option<Next> {
        self.next.clone()
    }
    fn clipped(&self) -> bool {
        self.title.was_cut() || self.description.as_ref().is_some_and(Clipped::was_cut)
    }
}

pub(super) fn view(
    d: crate::calendar::AgendaOutput,
    scope: &str,
) -> Result<Outcome, FunctionError> {
    let event_rows: Vec<AgendaRow> = d.events.into_iter().map(event_row).collect();
    // `calendar.get` serves the whole item; every clipped row names its own query call,
    // so the agenda list needs no shared snapshot.
    let events = Page::build(event_rows, ITEM, None, scope, "agenda", None)?;
    let free_gaps = Page::build(
        d.free_gaps
            .into_iter()
            .map(|g| GapRow {
                start: g.start,
                end: g.end,
            })
            .collect(),
        ITEM,
        None,
        scope,
        "agenda",
        None,
    )?;
    let todo_rows: Vec<TodoRow> = d
        .todos
        .into_iter()
        .map(|t| todo_row(t, scope))
        .collect::<Result<_, _>>()?;
    let todos = Page::build(todo_rows, ITEM, None, scope, "agenda", None)?;
    let reviews = Page::build(
        d.event_reviews
            .into_iter()
            .map(|r| ReviewRow {
                key: r.key,
                folder: r.folder,
                subject: Clipped::short(&r.subject),
                sender: Clipped::short(&r.sender),
                title: Clipped::short(&r.title),
                start: r.start,
                end: r.end,
                reason: r.reason,
                change: r.change,
            })
            .collect(),
        ITEM,
        None,
        scope,
        "agenda",
        None,
    )?;
    // The outcome's page describes the whole view: every list's shown rows add up (free
    // gaps included, so `total` is the view's row count), and any list's continuation
    // continues the agenda.
    let mut meta = events.page.clone();
    meta.shown += todos.page.shown + free_gaps.page.shown + reviews.page.shown;
    *meta.total.get_or_insert(0) += todos.page.total.unwrap_or(0)
        + free_gaps.page.total.unwrap_or(0)
        + reviews.page.total.unwrap_or(0);
    meta.recovery(free_gaps.page.next.clone());
    meta.recovery(todos.page.next.clone());
    meta.recovery(reviews.page.next.clone());
    for r in &reviews.items {
        meta.recovery(r.recovery());
    }
    for e in &events.items {
        meta.recovery(e.next.clone());
    }
    for t in &todos.items {
        meta.recovery(t.next.clone());
        if let Some(m) = &t.matter {
            meta.recovery(m.mails.page.next.clone());
        }
    }
    let data = AgendaData {
        configured: d.configured,
        message: d.message.map(Clipped::short),
        date: d.date,
        time_zone: d.time_zone,
        day_start: d.day_start,
        day_end: d.day_end,
        events,
        free_gaps,
        event_reviews: reviews,
        todos,
        unreadable: d.unreadable,
        week_available: d.week_available,
    };
    Ok(Outcome {
        ok: true,
        seq: 0,
        view: View::Agenda { data },
        page: meta,
    })
}
fn todo_row(t: crate::calendar::AgendaTodo, scope: &str) -> Result<TodoRow, FunctionError> {
    let title = Clipped::short(t.title);
    let description = t.description.map(Clipped::short);
    let cut = title.was_cut() || description.as_ref().is_some_and(Clipped::was_cut);
    let next = cut.then(|| Next::call("query", serde_json::json!({"source":format!("const r=await calendar.get({{calendar:{:?},id:{:?}}});return r.object.events[0];", t.calendar, t.id)})));
    let matter = t
        .matter
        .map(|d| -> Result<_, FunctionError> {
            let rows = d.mails.into_iter().map(linked_row).collect();
            Ok(MatterRow {
                uid: d.uid,
                next_step: d.next_step.map(Clipped::short),
                question: d.question,
                mails: Page::build(rows, ITEM / 3, None, scope, "agenda", None)?,
            })
        })
        .transpose()?;
    Ok(TodoRow {
        frozen: t.frozen,
        matter,
        id: t.id,
        calendar: t.calendar,
        title,
        due: t.due,
        status: t.status,
        overdue: t.overdue,
        revision: t.revision,
        completable: t.completable,
        description,
        next,
    })
}
fn event_row(e: crate::calendar::AgendaEvent) -> AgendaRow {
    let title = Clipped::short(e.title);
    let place = e.place.map(Clipped::short);
    let description = e.description.map(Clipped::short);
    let attendees: Vec<_> = e.attendees.into_iter().map(Clipped::short).collect();
    let cut = title.was_cut()
        || place.as_ref().is_some_and(Clipped::was_cut)
        || description.as_ref().is_some_and(Clipped::was_cut)
        || attendees.iter().any(Clipped::was_cut);
    let next = cut.then(|| Next::call("query", serde_json::json!({"source":format!("const r=await calendar.get({{calendar:{:?},id:{:?}}});return r.object.events[0];", e.calendar, e.id)})));
    AgendaRow {
        id: e.id,
        calendar: e.calendar,
        title,
        start: e.start,
        end: e.end,
        place,
        description,
        next,
        attendees,
        busy: e.busy,
    }
}
