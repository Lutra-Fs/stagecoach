//! `changes`/`act`/`apply`/`draft`/`send`: typed item states, reasons only in the producing call.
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
    /// A ready call to review what this call left waiting for the person's confirmation:
    /// `changes({set_id, pending_id})` for the first item that waits.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pending_next: Option<Next>,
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
}
impl Recover for SetRow {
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
    pub change_id: i64,
    pub set_id: String,
    pub operation: String,
    pub subject: Clipped,
    pub state: ItemState,
    pub calendar: String,
    pub object_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub undone_by: Option<i64>,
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
    /// True only when everything the person must see to confirm is on this row, whole and
    /// short: the body unclipped and within the inline budget, every header and instruction
    /// shown, no continuation, few recipients, and the snapshots the operation changes.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub inline_ok: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub next: Option<Next>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub result: Option<Value>,
}
/// The largest body an inline card shows whole: bytes, and lines.
pub(crate) const INLINE_BODY: usize = 2_400;
pub(crate) const INLINE_LINES: usize = 24;
/// The most recipients an inline confirmation may overlook.
pub(crate) const INLINE_RECIPIENTS: usize = 8;
/// Addresses separated by top-level commas: a comma inside a display name or `<...>` is part of it.
fn recipients(to: &str) -> usize {
    let (mut depth, mut quoted, mut commas) = (0usize, false, 0usize);
    for c in to.chars() {
        match c {
            '"' => quoted = !quoted,
            '<' if !quoted => depth += 1,
            '>' if !quoted => depth = depth.saturating_sub(1),
            ',' if !quoted && depth == 0 => commas += 1,
            _ => (),
        }
    }
    commas + usize::from(!to.trim().is_empty())
}
/// The snapshots an event confirmation must show for its operation (the card's own table).
fn snapshots_present(operation: Option<&str>, before: bool, proposed: bool) -> bool {
    match operation {
        Some("create") => proposed,
        Some("update") => before && proposed,
        Some("delete") | Some("rsvp") => before,
        _ => before && proposed,
    }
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
        // A shell waits for what it left out; it can never be confirmed as it is.
        self.inline_ok = false;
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
fn snapshot_page<T: Serialize + Recover>(
    scope: &str,
    rows: Vec<T>,
    snapshot: &mut impl FnMut() -> Result<Next, FunctionError>,
) -> Result<Page<T>, FunctionError> {
    let details = if rows.iter().any(Recover::clipped) {
        Some(snapshot()?)
    } else {
        None
    };
    page(scope, rows, details)
}
fn finish(mut data: ChangesData, ok: bool) -> Outcome {
    // Whatever this call left waiting is one call away: the first pending item, as `changes` reads it.
    data.pending_next = data
        .items
        .items
        .iter()
        .find(|r| r.state == ItemState::Pending)
        .map(|r| {
            Next::call(
                "changes",
                serde_json::json!({"set_id": r.set_id, "pending_id": r.pending_id}),
            )
        });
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
fn empty(set_id: Option<String>, instructions: &str) -> ChangesData {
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
        pending_next: None,
        changes: Page::empty(),
        calendar: Page::empty(),
        items: Page::empty(),
    }
}
pub(super) fn pending(d: PendingOutput, scope: &str) -> Result<Outcome, FunctionError> {
    let ok = d.call_ok();
    let mut data = empty(Some(d.set_id.clone()), &d.instructions);
    data.incomplete = d.incomplete;
    data.items = page(scope, vec![pending_row(&d, scope)?], None)?;
    Ok(finish(data, ok))
}
pub(super) fn view(d: ChangesOutput, read: bool, scope: &str) -> Result<Outcome, FunctionError> {
    let ok = read || d.call_ok();
    let mut saved: Option<Next> = None;
    let mut snapshot = || -> Result<Next, FunctionError> {
        if let Some(next) = &saved {
            return Ok(next.clone());
        }
        let text = serde_json::to_string(&d).map_err(|_| FunctionError::OperationFailed)?;
        let next = continuation::text(scope, "changes", text, None)?;
        saved = Some(next.clone());
        Ok(next)
    };
    let mut whole_note: Option<&str> = None;
    // One authoritative snapshot, created when any row clips, is the recovery call for
    // every clipped display field — whether the row is shown now or deferred by paging.
    let mut data = match &d {
        ChangesOutput::Set(d) => {
            let mut data = empty(Some(d.set_id.clone()), &d.undo_instructions);
            data.memory_pending = d.memory_pending;
            data.incomplete = d.incomplete;
            // The stop's set id is an identity, not prose: it becomes a ready call, and the
            // note's own words are clipped display text with a recovery continuation of
            // their own (they exist only in this response).
            data.undo_next = d
                .undo_stop
                .clone()
                .map(|set| Next::call("changes", serde_json::json!({ "set_id": set })));
            if let Some(note) = &d.undo_note {
                let clipped = Clipped::short(note);
                data.undo_note = Some(clipped);
                // Store the whole note for the recovery continuation below.
                whole_note = Some(note);
            }
            // One authoritative snapshot per response recovers every clipped display field
            // on every row — shown now or deferred by paging.
            data.changes = snapshot_page(
                scope,
                d.changes
                    .iter()
                    .map(|r| move_row(&r.record, Some(r.outcome), r.reason.as_deref()))
                    .collect(),
                &mut snapshot,
            )?;
            data.calendar = snapshot_page(
                scope,
                d.calendar
                    .iter()
                    .map(|r| CalendarRow {
                        change_id: r.change_id,
                        set_id: r.set_id.clone(),
                        operation: r.operation.clone(),
                        subject: Clipped::short(&r.subject),
                        state: r.state,
                        calendar: r.calendar.clone(),
                        object_id:
                            r.mutation.as_ref().and_then(|m| match m {
                                stagecoach_types::calendar::CalendarMutation::Applied {
                                    object_id,
                                    ..
                                }
                                | stagecoach_types::calendar::CalendarMutation::Queued {
                                    object_id,
                                } => Some(object_id.clone()),
                                stagecoach_types::calendar::CalendarMutation::Unconfirmed {
                                    object_id,
                                } => object_id.clone(),
                            }),
                        undone_by: r.undone_by,
                        undo_available: r.undo_available,
                        incomplete: r.incomplete,
                        undo_instructions: Clipped::short(&r.undo_instructions),
                    })
                    .collect(),
                &mut snapshot,
            )?;
            data.items = snapshot_page(
                scope,
                d.items
                    .iter()
                    .map(|r| pending_row(r, scope))
                    .collect::<Result<_, _>>()?,
                &mut snapshot,
            )?;
            data
        }
        ChangesOutput::Recent(d) => {
            let mut data = empty(None, &d.instructions);
            // The sets page is built with the authoritative snapshot as its recovery: a
            // clipped label (or a deferred set row) names the one call that reads it whole.
            data.sets = Some(snapshot_page(
                scope,
                d.sets
                    .iter()
                    .map(|s| SetRow {
                        label: s.label.as_deref().map(Clipped::short),
                        at: s.at,
                        set_id: s.set_id.clone(),
                    })
                    .collect(),
                &mut snapshot,
            )?);
            data.pending = Some(page(
                scope,
                d.pending
                    .iter()
                    .map(|r| PendingRef {
                        pending_id: r.pending_id.clone(),
                        set_id: r.set_id.clone(),
                        expires_at: r.expires_at,
                    })
                    .collect(),
                None,
            )?);
            data
        }
    };
    let note_cut = data.undo_note.as_ref().is_some_and(Clipped::was_cut);
    let cut = data.undo_instructions.was_cut()
        || data.changes.items.iter().any(Recover::clipped)
        || data.calendar.items.iter().any(Recover::clipped)
        || data.items.items.iter().any(Recover::clipped)
        || data
            .sets
            .as_ref()
            .is_some_and(|p| p.items.iter().any(Recover::clipped));
    if cut {
        data.details = Some(snapshot()?);
    }
    // A clipped note recovers through its own continuation: the authoritative snapshot
    // would re-deliver the whole typed result, but the note is this call's words, so its
    // continuation carries exactly them.
    if note_cut {
        if let Some(note) = whole_note {
            data.details = Some(continuation::text(
                scope,
                "changes",
                note.to_owned(),
                data.details.clone().or_else(|| data.undo_next.clone()),
            )?);
        }
    }
    Ok(finish(data, ok))
}
pub(super) fn move_row(
    r: &MoveRecord,
    outcome: Option<ItemState>,
    reason: Option<&str>,
) -> MoveRow {
    MoveRow {
        id: r.id,
        key: r.key.0.clone(),
        from: r.from.clone(),
        to: r.to.clone(),
        state: r.state,
        reverses: r.reverses,
        outcome,
        reason: reason.map(Clipped::short),
        undone_by: r.undone_by,
        set_id: r.set_id.clone(),
        label: r.label.as_deref().map(Clipped::short),
    }
}
fn pending_row(r: &PendingOutput, scope: &str) -> Result<PendingRow, FunctionError> {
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
            None,
        )?)
    } else {
        None
    };
    // Deterministic on the server, from the row alone: the card never decides for itself
    // whether a part of the message is missing.
    let whole = !body.was_cut()
        && !subject.was_cut()
        && !to.was_cut()
        && !instructions.was_cut()
        && body_next.is_none()
        && next.is_none();
    let short = r.body.len() <= INLINE_BODY
        && r.body.split('\n').count() <= INLINE_LINES
        && (r.kind != OutboxKind::Mail || recipients(&r.to) <= INLINE_RECIPIENTS);
    let snapshots = r.kind != OutboxKind::Event
        || snapshots_present(
            r.operation.as_deref(),
            r.before.is_some(),
            r.proposed.is_some(),
        );
    let inline_ok = r.state == ItemState::Pending && whole && short && snapshots;
    Ok(PendingRow {
        pending_id: r.pending_id.clone(),
        set_id: r.set_id.clone(),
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
        before: r.before.clone(),
        proposed: r.proposed.clone(),
        operation: r.operation.clone(),
        inline_ok,
        next,
        result: r.result.clone(),
    })
}
