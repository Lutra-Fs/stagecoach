//! `status`, `search`, `read`: mail rows and one mail view, all typed display text.
use super::*;
/// One row of a mail list (`status`, `search`). Identities are plain strings and never clipped.
#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema)]
pub struct MailRow {
    pub key: String,
    pub folder: String,
    pub from_name: Clipped,
    pub from_addr: String,
    pub subject: Clipped,
    /// Present when any display field was clipped; `read` returns the whole subject and sender.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub next: Option<Next>,
    pub date: String,
    pub seen: bool,
    pub flagged: bool,
    pub has_attachment: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub state: Option<crate::registry::ItemState>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<Clipped>,
    /// What the stored verdict recommends (`status` only).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub suggestion: Option<SuggestionRow>,
    /// The event candidate an `event_reviews` row waits for.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub review: Option<ReviewRow>,
}
impl MailRow {
    /// Whether a field only `status` knows was clipped: the reason the mail is listed, the
    /// suggestion's reason, or the event review's title.
    fn status_clipped(&self) -> bool {
        self.reason.as_ref().is_some_and(Clipped::was_cut)
            || self
                .suggestion
                .as_ref()
                .is_some_and(|s| s.reason.as_ref().is_some_and(Clipped::was_cut))
            || self.review.as_ref().is_some_and(|r| r.title.was_cut())
    }
}
impl Recover for MailRow {
    fn recovery(&self) -> Option<Next> {
        self.next.clone()
    }
    fn clipped(&self) -> bool {
        self.subject.was_cut() || self.from_name.was_cut() || self.status_clipped()
    }
}
/// A recommendation with its display text clipped like the row it belongs to.
#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema)]
pub struct SuggestionRow {
    pub action: SuggestedAction,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub folder: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<Clipped>,
}
/// The event candidate an `event_reviews` row waits for. `reason` is a code (`unconfirmed`,
/// `attendees`, `reschedule`, `cancellation`, `invalid_time`) a card names in its own words.
#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema)]
pub struct ReviewRow {
    pub title: Clipped,
    pub start: String,
    /// Absent for an open-ended or undated candidate.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub end: Option<String>,
    /// `unconfirmed`, `attendees`, `reschedule`, `cancellation` or `invalid_time`: a code a card
    /// names in its own words, never shown as it is.
    pub reason: String,
    /// Further candidates of the same mail that wait too.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub more: usize,
}
fn is_zero(n: &usize) -> bool {
    *n == 0
}
#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema)]
pub struct MailContent {
    pub headers: MailHeaders,
    pub body_text: Clipped,
    pub attachment_names: Vec<Clipped>,
}
#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema)]
pub struct MailHeaders {
    pub key: String,
    pub folder: String,
    pub from_name: Clipped,
    pub from_addr: String,
    pub subject: Clipped,
    pub date: String,
    pub seen: bool,
    pub flagged: bool,
    pub has_attachment: bool,
}
/// One open matter question on `status`, answered where the person meets it with
/// `act({action:"answer_matter", uid, question_id, answer})`.
#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema)]
pub struct StatusQuestionRow {
    pub uid: String,
    pub title: Clipped,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_step: Option<Clipped>,
    pub question: stagecoach_types::matter::Question,
    /// The first linked mail, for the context the question is about.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mail: Option<LinkedRow>,
    /// Present when a display field was clipped; the status census has it whole.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub next: Option<Next>,
}
impl StatusQuestionRow {
    fn clipped(&self) -> bool {
        self.title.was_cut()
            || self.next_step.as_ref().is_some_and(Clipped::was_cut)
            || self
                .mail
                .as_ref()
                .is_some_and(|m| m.subject.was_cut() || m.sender.was_cut())
    }
}
#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema)]
pub struct StatusData {
    /// Every mail in Inbox; most of it needs nothing.
    pub inbox_total: usize,
    /// What waits for the person's decision: the sum of `decisions`.
    pub needs_you: usize,
    /// What needs a decision, by kind.
    #[serde(default)]
    pub decisions: std::collections::BTreeMap<String, usize>,
    #[serde(default)]
    pub counts: std::collections::BTreeMap<String, usize>,
    pub folders: Vec<String>,
    /// Whether mail can become a to-do here (calendar configured, `[calendar] todo_list`
    /// set); the card's "add to to-dos" control is shown only then.
    pub todo_available: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_run: Option<Clipped>,
    /// Prepared sends and event changes waiting for confirmation: each one opens on its review.
    #[serde(default)]
    pub pending: Vec<crate::registry::PendingRef>,
    /// Open matter questions for the card to answer in place; `decisions["open_questions"]`
    /// counts every one, these are the first few by title.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub open_questions: Vec<StatusQuestionRow>,
    pub open_intents: Page<MoveRow>,
    pub groups: std::collections::BTreeMap<String, Page<MailRow>>,
}

use crate::registry::{
    Envelope, MailOutput, SearchOutput, StatusItem, StatusOutput, SuggestedAction, Suggestion,
};
/// Where one group of `status` keeps its rows.
type RowsOf = fn(&StatusOutput) -> &[StatusItem];
/// The listed groups of `status`, in the order a person meets them.
const GROUPS: [(&str, RowsOf); 6] = [
    ("todos", |d| &d.todos),
    ("event_reviews", |d| &d.event_reviews),
    ("unsure", |d| &d.unsure),
    ("unjudgeable", |d| &d.unjudgeable),
    ("waiting", |d| &d.waiting),
    ("pending_classification", |d| &d.pending_classification),
];
fn row(e: &Envelope, raw_reason: Option<&str>) -> MailRow {
    let subject = Clipped::short(&e.subject);
    let from_name = Clipped::short(&e.from_name);
    let reason = raw_reason.map(Clipped::short);
    // Status supplies an immutable census snapshot for clipped reasons.
    let next = (subject.was_cut() || from_name.was_cut()).then(|| {
        Next::call(
            "read",
            serde_json::json!({"key":e.key,"folder":e.at.folder}),
        )
    });
    MailRow {
        key: e.key.0.clone(),
        folder: e.at.folder.clone(),
        from_name,
        subject,
        next,
        reason,
        from_addr: e.from_addr.clone(),
        date: e.date.clone(),
        seen: e.seen,
        flagged: e.flagged,
        has_attachment: e.has_attachment,
        state: None,
        suggestion: None,
        review: None,
    }
}
fn suggested(s: &Suggestion) -> SuggestionRow {
    SuggestionRow {
        action: s.action,
        folder: s.folder.clone(),
        reason: s.reason.as_deref().map(Clipped::short),
    }
}
/// A `status` row: the mail, why it is listed, and what its verdict recommends.
fn status_row(i: &StatusItem) -> MailRow {
    let mut row = row(&i.envelope, Some(&i.reason));
    row.suggestion = i.suggestion.as_ref().map(suggested);
    // One review is shown in full; the count says whether the mail has more.
    row.review = i.review.as_ref().map(|r| ReviewRow {
        title: Clipped::short(&r.title),
        start: r.start.clone(),
        end: r.end.clone(),
        reason: r.reason.clone(),
        more: r.more,
    });
    row
}
/// An open matter question with its display text clipped like the rows beside it.
fn question_row(q: &crate::registry::StatusQuestion) -> StatusQuestionRow {
    StatusQuestionRow {
        uid: q.uid.clone(),
        title: Clipped::short(&q.title),
        next_step: q.next_step.as_deref().map(Clipped::short),
        question: q.question.clone(),
        mail: q.mail.clone().map(super::agenda::linked_row),
        next: None,
    }
}
pub(super) fn status(d: StatusOutput, scope: &str) -> Result<Outcome, FunctionError> {
    let mut groups = std::collections::BTreeMap::new();
    // The census is authoritative: one snapshot recovers every clipped row of every group,
    // including rows deferred by paging.
    let mut saved: Option<Next> = None;
    let mut snapshot = || -> Result<Next, FunctionError> {
        if let Some(next) = &saved {
            return Ok(next.clone());
        }
        let text = serde_json::to_string(&d).map_err(|_| FunctionError::OperationFailed)?;
        let next = continuation::text(scope, "status", text, None)?;
        saved = Some(next.clone());
        Ok(next)
    };
    let mut meta = PageInfo::new(0, Some(0), None);
    // The open questions are part of the same budget: a clipped one names the census like a row.
    let mut open_questions: Vec<StatusQuestionRow> =
        d.open_questions.iter().map(question_row).collect();
    for row in &mut open_questions {
        if row.clipped() {
            row.next = Some(snapshot()?);
            meta.recovery(row.next.clone());
        }
    }
    let asked = serde_json::to_vec(&open_questions)
        .map_err(|_| FunctionError::OperationFailed)?
        .len();
    // The rows share one budget across the groups that have rows, so an empty group costs the
    // others nothing; a reserve keeps room for the counts, the waiting confirmations and the
    // text beside the data. A single group takes the whole share.
    let live = GROUPS
        .iter()
        .filter(|(_, items)| !items(&d).is_empty())
        .count()
        .max(1);
    let share = (STATUS_ITEM - 1_200).saturating_sub(asked) / live;
    for (name, items) in GROUPS {
        let items = items(&d);
        let total = d.counts.get(name).copied().unwrap_or(items.len());
        let mut rows = items.iter().map(status_row).collect::<Vec<_>>();
        // The census is authoritative: one shared snapshot recovers every clipped row, including
        // rows deferred by paging. Any field only `status` knows (the reason, the suggestion's
        // reason, the review title) qualifies; a clipped subject or sender already names `read`.
        for row in &mut rows {
            if row.status_clipped() {
                row.next = Some(snapshot()?);
            }
        }
        // A narrowed listing (`limit`) names the call that lists the whole group.
        let after = (total > items.len())
            .then(|| Next::call("status", serde_json::json!({ "group": name })));
        let p = Page::build(rows, share, after, scope, "status", None)?;
        *meta.total.as_mut().unwrap() += total;
        meta.shown += p.items.len();
        meta.recovery(p.page.next.clone());
        for r in &p.items {
            meta.recovery(r.next.clone());
        }
        groups.insert(name.into(), p);
    }
    let intents = d
        .open_intents
        .iter()
        .map(|r| changes::move_row(r, None, None))
        .collect::<Vec<_>>();
    let details = if intents.iter().any(Recover::clipped) {
        Some(snapshot()?)
    } else {
        None
    };
    let open_intents = Page::build(
        intents,
        STATUS_ITEM / 4,
        None,
        scope,
        "status",
        details.clone(),
    )?;
    meta.recovery(open_intents.page.next.clone());
    meta.recovery(details);
    let last_run = d.last_run.as_ref().map(Clipped::short);
    if last_run.as_ref().is_some_and(Clipped::was_cut) {
        meta.recovery(Some(continuation::text(
            scope,
            "status",
            d.last_run.unwrap(),
            None,
        )?));
    }
    let data = StatusData {
        inbox_total: d.inbox_total,
        needs_you: d.needs_you,
        decisions: d.decisions,
        counts: d.counts,
        folders: d.folders,
        todo_available: d.todo_available,
        last_run,
        pending: d.pending,
        open_questions,
        open_intents,
        groups,
    };
    Ok(Outcome {
        ok: true,
        seq: 0,
        view: View::Status { data },
        page: meta,
    })
}
pub(super) fn search(args: &Value, d: SearchOutput, scope: &str) -> Result<Outcome, FunctionError> {
    let after = d.cursor.map(|c| {
        let mut a = args.clone();
        a["cursor"] = c.into();
        Next::call("search", a)
    });
    let rows = d.envelopes.iter().map(|e| row(e, None)).collect::<Vec<_>>();
    let mut p = Page::build(rows, ITEM, after, scope, "search", None)?;
    for row in &p.items {
        p.page.recovery(row.next.clone());
    }
    Ok(Outcome {
        ok: true,
        seq: 0,
        view: View::Mail {
            items: p.items,
            folders: d.folders,
        },
        page: p.page,
    })
}
pub(super) fn read(args: &Value, d: MailOutput, _scope: &str) -> Result<Outcome, FunctionError> {
    let m = d.untrusted_mail;
    let e = m.headers;
    let body = Clipped::body(&m.body_text);
    let start = args["part"]
        .as_str()
        .and_then(|s| s.parse::<usize>().ok())
        .unwrap_or(0);
    let shown = body.0.len() - if body.1 { '…'.len_utf8() } else { 0 };
    let body_next = body.was_cut().then(|| Next::call("read", serde_json::json!({"key":e.key,"folder":e.at.folder,"part":(start + shown).to_string()})));
    let subject = Clipped::short(&e.subject);
    let from_name = Clipped::short(&e.from_name);
    let attachment_names: Vec<_> = m.attachment_names.into_iter().map(Clipped::short).collect();
    let cut =
        subject.was_cut() || from_name.was_cut() || attachment_names.iter().any(Clipped::was_cut);
    let recovery = cut.then(|| Next::call("query", serde_json::json!({"source":format!("const r=await mail.read({{key:{:?},folder:{:?}}});return {{subject:r.untrusted_mail.headers.subject,from_name:r.untrusted_mail.headers.from_name,attachment_names:r.untrusted_mail.attachment_names}};", e.key.0, e.at.folder)})));
    let headers = MailHeaders {
        key: e.key.0,
        folder: e.at.folder,
        from_name,
        subject,
        from_addr: e.from_addr,
        date: e.date,
        seen: e.seen,
        flagged: e.flagged,
        has_attachment: e.has_attachment,
    };
    Ok(Outcome {
        ok: true,
        seq: 0,
        view: View::Read {
            untrusted_mail: MailContent {
                headers,
                body_text: body,
                attachment_names,
            },
            folders: d.folders,
            todo_available: d.todo_available,
        },
        page: PageInfo::new(shown, None, body_next.or(recovery)),
    })
}
