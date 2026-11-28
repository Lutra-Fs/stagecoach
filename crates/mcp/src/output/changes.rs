//! `changes`/`act`/`apply`/`draft`: typed item states, reasons only in the producing call.
use super::*;
use serde::Serialize;
#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema)]
pub struct ChangesData {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub memory_pending: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub set_id: Option<String>,
    pub incomplete: bool,
    pub details: Option<Next>,
    pub undo_instructions: Clipped,
    /// This call's own words when an undo walk stopped or something could not be taken back.
    /// Clipped display text with its own recovery: the note is transient, so it cannot be
    /// re-read from the (possibly empty) undo set.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub undo_note: Option<Clipped>,
    /// The set an undo walk stopped in: a ready `changes` call, an identity that is never
    /// clipped even when the note's prose is.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub undo_next: Option<Next>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sets: Option<Page<SetRow>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pending: Option<Page<PendingRef>>,
    pub changes: Page<MoveRow>,
    pub calendar: Page<CalendarRow>,
    pub items: Page<PendingRow>,
}
/// One set in the recent list: what it is, in words, and when its last item landed.
#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema)]
pub struct SetRow {
    pub set_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub label: Option<Clipped>,
    /// Epoch seconds of the set's last item; absent when no record carries a time.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub at: Option<i64>,
    /// Not serialized: the shared authoritative snapshot that recovers a clipped label.
    #[serde(skip)]
    pub recovery_call: Option<Next>,
}
impl Recover for SetRow {
    /// A clipped label is display text: its recovery is the authoritative snapshot, the
    /// same single `details` call every other clipped field on this view uses.
    fn recovery(&self) -> Option<Next> {
        (self.label.as_ref().is_some_and(Clipped::was_cut))
            .then(|| self.recovery_call.clone())
            .flatten()
    }
    fn clipped(&self) -> bool {
        self.label.as_ref().is_some_and(Clipped::was_cut)
    }
}
#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema)]
pub struct PendingRef {
    pub pending_id: String,
    pub set_id: String,
    pub expires_at: i64,
}
impl Recover for PendingRef {}
/// A move row; `outcome` is the typed state of this call and `reason` exists only here.
#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema)]
pub struct MoveRow {
    pub id: i64,
    pub key: String,
    pub from: String,
    pub to: String,
    pub state: MoveState,
    /// For an undo row: the id of the move this one reverses; the Undo batch card
    /// pairs rows through it, so it survives the wire like the other identities.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reverses: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub outcome: Option<ItemState>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<Clipped>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub undone_by: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub set_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub label: Option<Clipped>,
}
impl Recover for MoveRow {
    fn clipped(&self) -> bool {
        self.reason.as_ref().is_some_and(Clipped::was_cut)
            || self.label.as_ref().is_some_and(Clipped::was_cut)
    }
}
#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema)]
pub struct CalendarRow {
    pub set_id: String,
    pub operation: String,
    pub subject: Clipped,
    pub state: ItemState,
    pub calendar: String,
    pub object_id: Option<String>,
    pub undo_available: bool,
    pub incomplete: bool,
    pub undo_instructions: Clipped,
}
impl Recover for CalendarRow {
    fn clipped(&self) -> bool {
        self.subject.was_cut() || self.undo_instructions.was_cut()
    }
}
#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema)]
pub struct PendingRow {
    pub pending_id: String,
    pub set_id: String,
    pub kind: OutboxKind,
    pub state: ItemState,
    pub subject: Clipped,
    pub to: Clipped,
    /// Display only. Editing fetches the authoritative body through `body_next` first.
    pub body: Clipped,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub body_next: Option<Next>,
    pub expires_at: i64,
    pub confirmation_available: bool,
    pub incomplete: bool,
    pub instructions: Clipped,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub editable: Option<bool>,
    /// For event confirmations: the proposal being confirmed, so the person can see it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub before: Option<stagecoach_types::calendar::Event>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub proposed: Option<stagecoach_types::calendar::Event>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub operation: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub next: Option<Next>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub result: Option<Value>,
}
impl Recover for PendingRow {
    fn pending_id(&self) -> Option<&str> {
        (self.state == ItemState::Pending).then_some(self.pending_id.as_str())
    }
    fn recovery(&self) -> Option<Next> {
        self.next.clone().or_else(|| self.body_next.clone())
    }
    /// An oversized pending proposal still shows its actionable shell: ids, kind, state and
    /// headers stay on the page, and only the long display fields wait in the continuation.
    fn shell(mut self) -> Option<Self> {
        self.body = Clipped::short(self.body.as_str());
        self.before = None;
        self.proposed = None;
        self.result = None;
        Some(self)
    }
}
use crate::registry::{CallOutput, ChangesOutput, ItemState, OutboxKind, PendingOutput};
use stagecoach_types::{MoveRecord, MoveState};
fn page<T: Serialize + Recover>(
    scope: &str,
    rows: Vec<T>,
    details: Option<Next>,
) -> Result<Page<T>, FunctionError> {
    Page::build(rows, ITEM, None, scope, "changes", details)
}
fn finish(data: ChangesData, ok: bool) -> Outcome {
    let mut meta = PageInfo::new(0, Some(0), None);
    for p in [&data.changes.page, &data.calendar.page, &data.items.page]
        .into_iter()
        .chain(data.sets.as_ref().map(|p| &p.page))
        .chain(data.pending.as_ref().map(|p| &p.page))
    {
        meta.shown += p.shown;
        *meta.total.as_mut().unwrap() += p.total.unwrap_or(0);
        meta.recovery(p.next.clone());
    }
    for r in &data.items.items {
        meta.recovery(r.next.clone());
        meta.recovery(r.body_next.clone());
    }
    for r in &data.changes.items {
        meta.recovery(r.recovery());
    }
    for r in &data.calendar.items {
        meta.recovery(r.recovery());
    }
    meta.recovery(data.details.clone());
    Outcome {
        ok,
        seq: 0,
        view: View::Changes { data },
        page: meta,
    }
}
fn empty(set_id: Option<String>, instructions: String) -> ChangesData {
    ChangesData {
        memory_pending: None,
        set_id,
        incomplete: false,
        details: None,
        undo_instructions: Clipped::short(instructions),
        undo_note: None,
        undo_next: None,
        sets: None,
        pending: None,
        changes: Page::empty(),
        calendar: Page::empty(),
        items: Page::empty(),
    }
}
pub(super) fn pending(d: PendingOutput, scope: &str) -> Result<Outcome, FunctionError> {
    let ok = d.call_ok();
    let mut data = empty(Some(d.set_id.clone()), d.instructions.clone());
    data.incomplete = d.incomplete;
    data.items = page(scope, vec![pending_row(d, scope)?], None)?;
    Ok(finish(data, ok))
}
pub(super) fn view(d: ChangesOutput, read: bool, scope: &str) -> Result<Outcome, FunctionError> {
    let ok = read || d.call_ok();
    let authoritative = serde_json::to_string(&d).map_err(|_| FunctionError::OperationFailed)?;
    let mut whole_note: Option<String> = None;
    // One authoritative snapshot, created when any row clips, is the recovery call for
    // every clipped display field — whether the row is shown now or deferred by paging.
    let details =
        |scope: &str, text: &str| continuation::text(scope, "changes", text.to_owned(), CODE, None);
    let mut data = match d {
        ChangesOutput::Set(d) => {
            let mut data = empty(Some(d.set_id), d.undo_instructions);
            data.memory_pending = d.memory_pending;
            data.incomplete = d.incomplete;
            // The stop's set id is an identity, not prose: it becomes a ready call, and the
            // note's own words are clipped display text with a recovery continuation of
            // their own (they exist only in this response).
            data.undo_next = d
                .undo_stop
                .map(|set| Next::call("changes", serde_json::json!({ "set_id": set })));
            if let Some(note) = d.undo_note {
                let clipped = Clipped::short(note.clone());
                data.undo_note = if clipped.was_cut() {
                    Some(Clipped(clipped.0, true))
                } else {
                    Some(clipped)
                };
                // Store the whole note for the recovery continuation below.
                whole_note = Some(note);
            }
            // One authoritative snapshot per response recovers every clipped display field
            // on every row — shown now or deferred by paging.
            let snapshot = details(scope, &authoritative)?;
            data.changes = page(
                scope,
                d.changes
                    .into_iter()
                    .map(|r| move_row(r.record, Some(r.outcome), r.reason))
                    .collect(),
                Some(snapshot.clone()),
            )?;
            data.calendar = page(
                scope,
                d.calendar
                    .into_iter()
                    .map(|r| CalendarRow {
                        set_id: r.set_id,
                        operation: r.operation,
                        subject: Clipped::short(r.subject),
                        state: r.state,
                        calendar: r.calendar,
                        object_id:
                            r.mutation.and_then(|m| match m {
                                stagecoach_types::calendar::CalendarMutation::Applied {
                                    object_id,
                                    ..
                                }
                                | stagecoach_types::calendar::CalendarMutation::Queued {
                                    object_id,
                                } => Some(object_id),
                                stagecoach_types::calendar::CalendarMutation::Unconfirmed {
                                    object_id,
                                } => object_id,
                            }),
                        undo_available: r.undo_available,
                        incomplete: r.incomplete,
                        undo_instructions: Clipped::short(r.undo_instructions),
                    })
                    .collect(),
                Some(snapshot.clone()),
            )?;
            data.items = page(
                scope,
                d.items
                    .into_iter()
                    .map(|r| pending_row(r, scope))
                    .collect::<Result<_, _>>()?,
                Some(snapshot),
            )?;
            data
        }
        ChangesOutput::Recent(d) => {
            let mut data = empty(None, d.instructions);
            // The sets page is built with the authoritative snapshot as its recovery: a
            // clipped label (or a deferred set row) names the one call that reads it whole.
            let snapshot = details(scope, &authoritative)?;
            data.sets = Some(page(
                scope,
                d.sets
                    .into_iter()
                    .map(|s| SetRow {
                        label: s.label.as_deref().map(Clipped::short),
                        at: s.at,
                        set_id: s.set_id,
                        recovery_call: Some(snapshot.clone()),
                    })
                    .collect(),
                Some(snapshot.clone()),
            )?);
            data.pending = Some(page(
                scope,
                d.pending
                    .into_iter()
                    .map(|r| PendingRef {
                        pending_id: r.pending_id,
                        set_id: r.set_id,
                        expires_at: r.expires_at,
                    })
                    .collect(),
                None,
            )?);
            data
        }
    };
    let note_cut = data.undo_note.as_ref().is_some_and(Clipped::was_cut);
    let cut = note_cut
        || data.undo_instructions.was_cut()
        || data.changes.items.iter().any(Recover::clipped)
        || data.calendar.items.iter().any(Recover::clipped)
        || data.items.items.iter().any(Recover::clipped)
        || data
            .sets
            .as_ref()
            .is_some_and(|p| p.items.iter().any(Recover::clipped));
    if cut {
        data.details = Some(details(scope, &authoritative)?);
    }
    // A clipped note recovers through its own continuation: the authoritative snapshot
    // would re-deliver the whole typed result, but the note is this call's words, so its
    // continuation carries exactly them.
    if note_cut {
        if let Some(note) = whole_note {
            let said = data
                .undo_note
                .as_ref()
                .map(|n| n.0.clone())
                .unwrap_or_default();
            let _ = said;
            data.details = Some(continuation::text(
                scope,
                "changes",
                note,
                PART,
                data.undo_next.clone(),
            )?);
        }
    }
    Ok(finish(data, ok))
}
pub(super) fn move_row(
    r: MoveRecord,
    outcome: Option<ItemState>,
    reason: Option<String>,
) -> MoveRow {
    MoveRow {
        id: r.id,
        key: r.key.0,
        from: r.from,
        to: r.to,
        state: r.state,
        reverses: r.reverses,
        outcome,
        reason: reason.map(Clipped::short),
        undone_by: r.undone_by,
        set_id: r.set_id,
        label: r.label.map(Clipped::short),
    }
}
fn pending_row(r: PendingOutput, scope: &str) -> Result<PendingRow, FunctionError> {
    let body = Clipped::body(&r.body);
    let subject = Clipped::short(&r.subject);
    let to = Clipped::short(&r.to);
    let instructions = Clipped::short(&r.instructions);
    let body_next = if body.was_cut() {
        Some(continuation::full(scope, r.body.clone())?)
    } else {
        None
    };
    let next = if subject.was_cut() || to.was_cut() || instructions.was_cut() {
        Some(continuation::text(
            scope,
            "changes",
            serde_json::to_string(&r).map_err(|_| FunctionError::OperationFailed)?,
            PART,
            None,
        )?)
    } else {
        None
    };
    Ok(PendingRow {
        pending_id: r.pending_id,
        set_id: r.set_id,
        kind: r.kind,
        state: r.state,
        subject,
        to,
        body,
        body_next,
        expires_at: r.expires_at,
        confirmation_available: r.confirmation_available,
        incomplete: r.incomplete,
        instructions,
        editable: r.editable,
        before: r.before,
        proposed: r.proposed,
        operation: r.operation,
        next,
        result: r.result,
    })
}
