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
}
impl Recover for MailRow {
    fn recovery(&self) -> Option<Next> {
        self.next.clone()
    }
    fn clipped(&self) -> bool {
        self.subject.was_cut() || self.from_name.was_cut()
    }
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
#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema)]
pub struct StatusData {
    pub counts: std::collections::BTreeMap<String, usize>,
    /// Group cursors for the rows still unshown; values are valid `status` cursor arguments.
    pub cursors: std::collections::BTreeMap<String, String>,
    pub folders: Vec<String>,
    /// Whether mail can become a to-do here (calendar configured, `[calendar] todo_list`
    /// set); the card's "add to to-dos" control is shown only then.
    pub todo_available: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_run: Option<Clipped>,
    pub open_intents: Page<MoveRow>,
    pub groups: std::collections::BTreeMap<String, Page<MailRow>>,
}

use crate::registry::{Envelope, MailOutput, SearchOutput, StatusOutput};
fn row(e: Envelope, raw_reason: Option<String>, _scope: &str) -> Result<MailRow, FunctionError> {
    let subject = Clipped::short(&e.subject);
    let from_name = Clipped::short(&e.from_name);
    let reason = raw_reason.as_ref().map(Clipped::short);
    let cut =
        subject.was_cut() || from_name.was_cut() || reason.as_ref().is_some_and(Clipped::was_cut);
    let next = if reason.as_ref().is_some_and(Clipped::was_cut) {
        Some(Next::call(
            "query",
            serde_json::json!({"source":format!("const s=await mail.status({{}});return [...s.todos,...s.waiting,...s.unsure,...s.unjudgeable].find(r=>r.envelope.key==={:?}).reason;",e.key.0)}),
        ))
    } else {
        cut.then(|| {
            Next::call(
                "read",
                serde_json::json!({"key":e.key,"folder":e.at.folder}),
            )
        })
    };
    Ok(MailRow {
        key: e.key.0,
        folder: e.at.folder,
        from_name,
        subject,
        next,
        reason,
        from_addr: e.from_addr,
        date: e.date,
        seen: e.seen,
        flagged: e.flagged,
        has_attachment: e.has_attachment,
        state: None,
    })
}
pub(super) fn status(args: &Value, d: StatusOutput, scope: &str) -> Result<Outcome, FunctionError> {
    let requested = args["cursor"]
        .as_str()
        .map(|s| {
            let (g, n) = s.split_once(':').ok_or(FunctionError::InvalidArguments)?;
            if !["todos", "waiting", "unsure", "unjudgeable"].contains(&g) {
                return Err(FunctionError::InvalidArguments);
            }
            Ok((
                g,
                n.parse::<usize>()
                    .map_err(|_| FunctionError::InvalidArguments)?,
            ))
        })
        .transpose()?;
    let mut groups = std::collections::BTreeMap::new();
    // The census is authoritative: one snapshot recovers every clipped row of every group,
    // including rows deferred by paging.
    let census = serde_json::to_string(&d).map_err(|_| FunctionError::OperationFailed)?;
    let mut meta = PageInfo::new(0, Some(d.total), None);
    for (name, items) in [
        ("todos", d.todos),
        ("waiting", d.waiting),
        ("unsure", d.unsure),
        ("unjudgeable", d.unjudgeable),
    ] {
        let start = match requested {
            Some((g, n)) if g == name => n,
            Some(_) => continue,
            None => 0,
        };
        let total = items.len();
        let rows = items
            .into_iter()
            .skip(start)
            .map(|i| row(i.envelope, Some(i.reason), scope))
            .collect::<Result<Vec<_>, _>>()?;
        // The census is authoritative: one shared snapshot recovers every clipped row,
        // including rows deferred by paging.
        let details = rows
            .iter()
            .any(Recover::clipped)
            .then(|| continuation::text(scope, "status", census.clone(), CODE, None))
            .transpose()?;
        let mut p = Page::build(rows, STATUS_ITEM / 4, None, scope, "status", details)?;
        p.page.total = Some(total);
        meta.shown += p.items.len();
        meta.recovery(p.page.next.clone());
        for r in &p.items {
            meta.recovery(r.next.clone());
        }
        groups.insert(name.into(), p);
    }
    let intents = d
        .open_intents
        .into_iter()
        .map(|r| changes::move_row(r, None, None))
        .collect();
    let open_intents = Page::build(intents, STATUS_ITEM / 4, None, scope, "status", None)?;
    meta.recovery(open_intents.page.next.clone());
    let last_run = d.last_run.as_ref().map(Clipped::short);
    if last_run.as_ref().is_some_and(Clipped::was_cut) {
        meta.recovery(Some(continuation::text(
            scope,
            "status",
            d.last_run.unwrap(),
            CODE,
            None,
        )?));
    }
    let data = StatusData {
        counts: d.counts,
        cursors: Default::default(),
        folders: d.folders,
        todo_available: d.todo_available,
        last_run,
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
    let rows = d
        .envelopes
        .into_iter()
        .map(|e| row(e, None, scope))
        .collect::<Result<Vec<_>, _>>()?;
    // `read` returns whole headers; paging-independent, so a deferred row can use it too.
    // The row's own `next` names its read call; the shared handle is for rows without one.
    let details = rows
        .iter()
        .find(|r| r.next.is_none() && r.clipped())
        .map(|r| Next::call("read", serde_json::json!({"key":r.key,"folder":r.folder})));
    let mut p = Page::build(rows, ITEM, after, scope, "search", details)?;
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
