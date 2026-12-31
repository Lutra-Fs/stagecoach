//! Typed tool results: display text is `Clipped`, identities are plain strings, lists are `Page<T>`.
//! Budgets apply only at this edge; `query`/`run` callers keep authoritative data.
mod agenda;
mod changes;
mod code;
mod continuation;
mod mail;
use crate::registry::{FunctionError, ItemState};
use agenda::AgendaData;
pub use agenda::{AgendaRow, LinkedRow, ReviewRow, TodoRow};
pub use changes::SetRow;
use changes::{ChangesData, MoveRow};
use continuation::Deferred;
pub use continuation::{resolve, Resolution};
pub use mail::StatusQuestionRow;
use mail::{MailContent, MailRow, StatusData};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Edge budgets: bytes of serialized JSON for one tool result, both channels included.
pub(crate) const WIRE: usize = 48_000;
pub(crate) const STATUS_WIRE: usize = 36_000;
/// Total bytes for list rows in one result; rows share it and deferred rows continue later.
/// Above `PART`, so one whole body part always fits a row page.
pub(crate) const ITEM: usize = 20_000;
pub(crate) const STATUS_ITEM: usize = 20_000;
/// Display text kept inside list rows.
pub(crate) const DISPLAY: usize = 360;
/// One body part; `read` continues with a byte `part` cursor.
pub(crate) const PART: usize = 16_000;
/// `query`/`run` return value kept on the first page.
pub(crate) const CODE: usize = 16_000;

/// A ready-to-use continuation call. Args are always valid under the target tool's input schema.
#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema)]
pub struct Next {
    pub tool: String,
    pub args: Value,
}
impl Next {
    pub fn call(tool: &str, args: Value) -> Self {
        Self {
            tool: tool.into(),
            args,
        }
    }
}

/// Cut display text to a byte budget at a UTF-8 boundary; the result ends with an ellipsis.
/// The budget includes JSON quoting and escaping.
pub fn clip(text: &str, bytes: usize) -> String {
    if serde_json::to_string(text).unwrap_or_default().len() <= bytes {
        return text.into();
    }
    // JSON-escaped size of one character: control chars cost 6, quote/backslash 2, else UTF-8.
    let cost = |c: char| match c {
        '"' | '\\' => 2,
        c if (c as u32) < 0x20 => 6,
        c => c.len_utf8(),
    };
    let mut used = 6; // two quotes plus the ellipsis
    let mut end = 0;
    for (at, ch) in text.char_indices() {
        let width = ch.len_utf8();
        let c = cost(ch);
        if used + c > bytes {
            break;
        }
        used += c;
        end = at + width;
    }
    format!("{}…", &text[..end])
}

/// Display text with its truncation recorded, so a clipped field always carries a recovery path.
/// On the wire it is a plain string; what it holds is presentation and can never become write data.
#[derive(Clone, Debug, Default, Serialize, Deserialize, JsonSchema)]
#[serde(transparent)]
pub struct Clipped(pub String, #[serde(skip)] pub bool);
impl Clipped {
    fn make(text: &str, budget: usize) -> Self {
        let cut = serde_json::to_string(text).unwrap_or_default().len() > budget;
        Self(clip(text, budget), cut)
    }
    /// Short display text inside a list row.
    pub fn short(text: impl AsRef<str>) -> Self {
        Self::make(text.as_ref(), DISPLAY)
    }
    /// One body part (`read`) or a long body preview.
    pub fn body(text: impl AsRef<str>) -> Self {
        Self::make(text.as_ref(), PART)
    }
    pub fn as_str(&self) -> &str {
        &self.0
    }
    pub fn was_cut(&self) -> bool {
        self.1
    }
}
/// Whole rows with one authoritative metadata value.
#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema)]
pub struct Page<T> {
    pub items: Vec<T>,
    #[serde(flatten)]
    pub page: PageInfo,
}
/// A row's own way to name its recovery: either a call of its own, or the shared
/// authoritative-snapshot handle of its page when any display field was clipped.
/// The page builder carries it through deferral, so a row delivered later than its
/// page still reports truncation and how to read it whole.
///
/// `shell` names rows the caller must be able to act on even when they are too large to
/// show whole (a pending confirmation): such a row stays on its page with only its long
/// display field deferred to the continuation, instead of vanishing behind a cursor.
pub trait Recover {
    fn pending_id(&self) -> Option<&str> {
        None
    }
    fn recovery(&self) -> Option<Next> {
        None
    }
    fn clipped(&self) -> bool {
        false
    }
    fn shell(self) -> Option<Self>
    where
        Self: Sized,
    {
        None
    }
}
impl Recover for String {}
impl<T: Serialize + Recover> Page<T> {
    pub fn empty() -> Self {
        Self {
            items: vec![],
            page: PageInfo::new(0, Some(0), None),
        }
    }
    pub fn build(
        rows: Vec<T>,
        budget: usize,
        after: Option<Next>,
        scope: &str,
        tool: &str,
        details: Option<Next>,
    ) -> Result<Self, FunctionError> {
        let stash = |row: &T| {
            row.recovery()
                .or_else(|| row.clipped().then(|| details.clone()).flatten())
        };
        let mut deferred = Vec::new();
        let mut items = Vec::new();
        let mut used = 0;
        let total = rows.len();
        for row in rows {
            let serialized = serde_json::to_vec(&row).map_or(budget + 1, |b| b.len());
            if used + serialized <= budget {
                used += serialized + 1;
                items.push(row);
                continue;
            }
            let stash_call = stash(&row);
            let pending_id = row.pending_id().map(str::to_owned);
            // The deferred copy is the row exactly as built (long fields included); the inline
            // copy is the actionable shell when one exists.
            let value = serde_json::to_value(&row).map_err(|_| FunctionError::OperationFailed)?;
            if let Some(shell) = row.shell() {
                if used + serde_json::to_vec(&shell).map_or(budget + 1, |b| b.len()) <= budget {
                    used += serde_json::to_vec(&shell).map_or(0, |b| b.len()) + 1;
                    deferred.push(Deferred {
                        value,
                        recovery: stash_call,
                        pending_id,
                    });
                    items.push(shell);
                    continue;
                }
            }
            deferred.push(Deferred {
                value,
                recovery: stash_call,
                pending_id,
            });
        }
        let next = if deferred.is_empty() {
            after
        } else {
            Some(continuation::queue(scope, tool, deferred, after)?)
        };
        Ok(Self {
            page: PageInfo::new(items.len(), Some(total), next),
            items,
        })
    }
}

/// One call's result: `ok` describes only this call, item states describe each item.
/// `seq` is the card sequence: epoch milliseconds, strictly increasing in the process, stamped
/// once at the edge (`check`); every card result and continuation carries it.
#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema)]
pub struct Outcome<T = View> {
    pub ok: bool,
    #[serde(default)]
    pub seq: u64,
    #[serde(flatten)]
    pub view: T,
    #[serde(flatten)]
    pub page: PageInfo,
}
#[derive(Clone, Debug, Default, Serialize, Deserialize, JsonSchema)]
pub struct PageInfo {
    pub truncated: bool,
    #[serde(default)]
    pub shown: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub total: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next: Option<Next>,
}

#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "view", rename_all = "snake_case")]
#[expect(
    clippy::large_enum_variant,
    reason = "One bounded card view per response; retain a transparent serde representation."
)]
pub enum View {
    Mail {
        items: Vec<MailRow>,
        /// The configured move targets, exactly as `status` reports them.
        folders: Vec<String>,
    },
    Status {
        #[serde(flatten)]
        data: StatusData,
    },
    Read {
        untrusted_mail: MailContent,
        /// The configured move targets, exactly as `status` reports them.
        folders: Vec<String>,
        /// Whether this mail can become a to-do (calendar configured, `[calendar]
        /// todo_list` set): the card's "add to to-dos" control is shown only then.
        todo_available: bool,
    },
    Agenda {
        #[serde(flatten)]
        data: AgendaData,
    },
    Changes {
        #[serde(flatten)]
        data: ChangesData,
    },
    Code {
        set_id: String,
        error: Option<code::Error>,
        result: Value,
        /// A ready call to confirm or discard the first item this run left waiting.
        #[serde(skip_serializing_if = "Option::is_none")]
        pending_next: Option<Next>,
    },
    Fragment {
        value: String,
    },
    Row {
        value: Value,
        #[serde(skip)]
        pending_id: Option<String>,
    },
    /// Several deferred rows delivered by one continuation page, packed to the item budget.
    Rows {
        values: Vec<Value>,
        #[serde(skip)]
        pending_ids: Vec<Option<String>>,
    },
}
impl PageInfo {
    pub fn new(shown: usize, total: Option<usize>, next: Option<Next>) -> Self {
        Self {
            shown,
            total,
            truncated: next.is_some(),
            next,
        }
    }
    pub fn recovery(&mut self, next: Option<Next>) {
        self.truncated |= next.is_some();
        self.next = self.next.take().or(next);
    }
    /// Consume the outcome of `recovery` on a value not yet bound to a page.
    fn recovered(mut self, next: Option<Next>) -> Self {
        self.recovery(next);
        self
    }
}

impl Outcome {
    pub fn new(ok: bool, view: View) -> Self {
        Self {
            ok,
            seq: 0,
            view,
            page: PageInfo::default(),
        }
    }
    pub fn content(&self, tool: &str) -> String {
        let mut text = format!(
            "{tool}: {}. {} shown",
            if self.ok {
                "completed"
            } else {
                "Incomplete outcome. Inspect changes before retrying"
            },
            self.page.shown
        );
        if let Some(total) = self.page.total {
            text.push_str(&format!(" of {total}"));
        }
        if self.page.truncated {
            text.push_str("; output clipped");
        }
        if let Some(next) = &self.page.next {
            text.push_str(&format!(". Continue with {}({})", next.tool, next.args));
        }
        match &self.view {
            View::Status { data } => {
                for (name, p) in &data.groups {
                    if let Some(n) = &p.page.next {
                        text.push_str(&format!(". Group {name}: {}({})", n.tool, n.args));
                    }
                }
                text.push_str(&format!(
                    "; {} need{} you",
                    data.needs_you,
                    if data.needs_you == 1 { "s" } else { "" }
                ));
                for p in &data.pending {
                    text.push_str(&format!(
                        "; waiting for your confirmation: changes({{set_id:{:?},pending_id:{:?}}})",
                        p.set_id, p.pending_id
                    ));
                }
            }
            View::Agenda { data } if data.unreadable > 0 => {
                text.push_str(&format!(
                    "; {} to-do{} could not be read; check the calendar",
                    data.unreadable,
                    if data.unreadable == 1 { "" } else { "s" }
                ));
            }
            View::Read { untrusted_mail, .. }
                if untrusted_mail.attachment_names.iter().any(Clipped::was_cut) =>
            {
                text.push_str("; an attachment name is clipped")
            }
            View::Changes { data } => {
                if let Some(note) = &data.undo_note {
                    text.push_str(&format!("; {}", clip(note.as_str(), 300)));
                }
                // The stopped set is an identity, said as the call that reads it.
                if let Some(next) = &data.undo_next {
                    text.push_str(&format!(
                        ". Undo stopped in another set; inspect with {}({})",
                        next.tool, next.args
                    ));
                }
                for r in &data.changes.items {
                    if let Some(reason) = &r.reason {
                        text.push_str(&format!("; {}", reason.as_str()));
                    }
                }
                for r in &data.items.items {
                    if let Some(error) = r
                        .result
                        .as_ref()
                        .and_then(|v| v.get("error"))
                        .and_then(Value::as_str)
                    {
                        text.push_str(&format!("; {}", clip(error, 300)));
                    }
                }
                if let Some(next) = &data.pending_next {
                    let waiting = data
                        .items
                        .items
                        .iter()
                        .filter(|r| r.state == ItemState::Pending)
                        .count();
                    let items = if waiting == 1 { "item" } else { "items" };
                    text.push_str(&format!(
                        "; {waiting} {items} wait{} for the user's confirmation (it cannot be given here): open it with changes({{set_id:{},pending_id:{}}})",
                        if waiting == 1 { "s" } else { "" },
                        next.args["set_id"], next.args["pending_id"]
                    ));
                }
            }
            View::Code {
                set_id,
                error,
                pending_next,
                ..
            } => {
                text.push_str(&format!("; inspect changes({{set_id:{set_id:?}}}); aggregate inside the script, do not replay writes"));
                if let Some(n) = pending_next {
                    text.push_str(&format!(
                        "; a prepared send or event change waits for the user's confirmation, never yours: open it with changes({{set_id:{},pending_id:{}}})",
                        n.args["set_id"], n.args["pending_id"]
                    ));
                }
                if let Some(e) = error {
                    text.push_str(&format!("; {}: {}", e.kind, e.message.as_str()));
                }
            }
            _ => (),
        }
        text
    }
    /// Measure both channels together, including JSON escaping and continuation metadata.
    pub fn wire_bytes(&self, tool: &str) -> usize {
        serde_json::to_string(&serde_json::json!({
            "content":[{"type":"text","text":self.content(tool)}],
            "structuredContent":self,
            "isError":!self.ok}))
        .unwrap_or_default()
        .len()
    }
}

pub fn render_result(
    tool: &str,
    args: &Value,
    result: crate::registry::ToolResult,
    scope: &str,
) -> Result<Outcome, FunctionError> {
    use crate::registry::ToolResult;
    let view = match result {
        ToolResult::Changes(receipt) => changes::view(receipt, tool == "changes", scope)?,
        ToolResult::Pending(receipt) => changes::pending(receipt, scope)?,
        ToolResult::Run(receipt) => code::view(receipt, scope)?,
        ToolResult::Status(data) => mail::status(data, scope)?,
        ToolResult::Search(data) => mail::search(args, data, scope)?,
        ToolResult::Mail(data) => mail::read(args, data, scope)?,
        ToolResult::Agenda(data) => agenda::view(data, scope)?,
    };
    check(view, tool, scope)
}
/// The card sequence: epoch milliseconds made strictly increasing within the process, so a
/// card can tell which of two results of the same kind is the newer one. A restart re-seeds
/// from the clock, which keeps the numbers growing unless the clock itself goes backwards.
pub(crate) fn next_seq() -> u64 {
    use std::sync::atomic::{AtomicU64, Ordering};
    static LAST: AtomicU64 = AtomicU64::new(0);
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as u64);
    let mut last = LAST.load(Ordering::Relaxed);
    loop {
        let next = now.max(last.saturating_add(1));
        match LAST.compare_exchange_weak(last, next, Ordering::SeqCst, Ordering::Relaxed) {
            Ok(_) => return next,
            Err(current) => last = current,
        }
    }
}

/// First responses and continuations share this complete wire-envelope budget.
pub fn check(mut outcome: Outcome, tool: &str, scope: &str) -> Result<Outcome, FunctionError> {
    // `seq` is stamped once per result: here for a first page, at creation for a cached
    // continuation (a retry re-delivers the same result and must not look newer than it was).
    if outcome.seq == 0 {
        outcome.seq = next_seq();
    }
    if outcome
        .page
        .next
        .as_ref()
        .is_some_and(|n| n.args.to_string().len() > DISPLAY * 4)
    {
        outcome.page.next = Some(continuation::call(
            scope,
            outcome.page.next.take().unwrap(),
        )?);
    }
    let budget = if tool == "status" && matches!(outcome.view, View::Status { .. }) {
        STATUS_WIRE
    } else {
        WIRE
    };
    if outcome.wire_bytes(tool) > budget {
        let after = outcome.page.next.take();
        let whole = match &outcome.view {
            View::Code { result, .. } => serde_json::to_string(result),
            _ => serde_json::to_string(&outcome.view),
        }
        .map_err(|_| FunctionError::OperationFailed)?;
        let next = match (matches!(outcome.view, View::Code { .. }), after) {
            (true, Some(next)) => next,
            (_, after) => continuation::text(scope, tool_for_fragments(tool), whole, after)?,
        };
        match &mut outcome.view {
            View::Code { result, .. } => *result = Value::Null,
            _ => {
                outcome.view = View::Fragment {
                    value: String::new(),
                }
            }
        }
        outcome.page = PageInfo::new(0, None, Some(next));
    }
    Ok(outcome)
}
fn tool_for_fragments(tool: &str) -> &str {
    match tool {
        "run" | "query" => "query",
        "act" | "apply" | "draft" | "send" => "changes",
        t => t,
    }
}
