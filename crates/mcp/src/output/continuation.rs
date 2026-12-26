//! Immutable response snapshots. Offsets share one bounded cache entry; retries never consume it.
use super::*;
use std::{
    collections::VecDeque,
    sync::{LazyLock, Mutex},
    time::{Duration, Instant},
};
const CAPACITY: usize = 64 * 1024 * 1024;
const TTL: Duration = Duration::from_secs(600);
enum Payload {
    Rows(Vec<Deferred>),
    Text(String),
    Call(Value),
}
/// A deferred row plus its own recovery call for clipped display fields.
pub(super) struct Deferred {
    pub value: Value,
    pub recovery: Option<Next>,
    pub pending_id: Option<String>,
}
struct Entry {
    id: String,
    scope: String,
    tool: String,
    payload: Payload,
    after: Option<Next>,
    expires: Instant,
    bytes: usize,
    seqs: Mutex<std::collections::HashMap<usize, u64>>,
}
static CACHE: LazyLock<Mutex<VecDeque<Entry>>> = LazyLock::new(|| Mutex::new(VecDeque::new()));
fn next(tool: &str, id: &str, offset: usize) -> Next {
    Next::call(tool, serde_json::json!({"_page":format!("{id}:{offset}")}))
}
fn save(
    scope: &str,
    tool: &str,
    payload: Payload,
    after: Option<Next>,
) -> Result<Next, FunctionError> {
    let bytes = match &payload {
        Payload::Rows(r) => r
            .iter()
            .map(|d| {
                serde_json::to_vec(&d.value)
                    .map_err(|_| FunctionError::OperationFailed)
                    .map(|b| b.len() + 2)
            })
            .sum::<Result<usize, _>>()?,
        Payload::Text(t) => t.len(),
        Payload::Call(args) => args.to_string().len(),
    } + after.as_ref().map_or(0, |n| n.args.to_string().len());
    if bytes > CAPACITY {
        return Err(FunctionError::ContinuationUnavailable);
    }
    let mut cache = CACHE.lock().map_err(|_| FunctionError::OperationFailed)?;
    cache.retain(|e| e.expires > Instant::now());
    let mut used: usize = cache.iter().map(|e| e.bytes).sum();
    while cache.len() >= 64 || used + bytes > CAPACITY {
        if let Some(e) = cache.pop_front() {
            used -= e.bytes;
        } else {
            break;
        }
    }
    let id = crate::confirmation::new_id();
    let call = next(tool, &id, 0);
    cache.push_back(Entry {
        id,
        scope: scope.into(),
        tool: tool.into(),
        payload,
        after,
        expires: Instant::now() + TTL,
        bytes,
        seqs: Mutex::new(Default::default()),
    });
    Ok(call)
}
pub(super) fn queue(
    scope: &str,
    tool: &str,
    rows: Vec<Deferred>,
    after: Option<Next>,
) -> Result<Next, FunctionError> {
    save(scope, tool, Payload::Rows(rows), after)
}
pub(super) fn text(
    scope: &str,
    tool: &str,
    text: String,
    after: Option<Next>,
) -> Result<Next, FunctionError> {
    save(scope, tool, Payload::Text(text), after)
}
pub(super) fn full(scope: &str, text: String) -> Result<Next, FunctionError> {
    self::text(scope, "changes", text, None)
}
pub(super) fn call(scope: &str, next: Next) -> Result<Next, FunctionError> {
    save(scope, &next.tool, Payload::Call(next.args), None)
}
#[expect(
    clippy::large_enum_variant,
    reason = "One continuation is resolved per call; avoid boxing the common output variant."
)]
pub enum Resolution {
    Output(Outcome),
    Arguments(Value),
}
pub fn resolve(tool: &str, args: &Value, scope: &str) -> Result<Option<Resolution>, FunctionError> {
    let Some(handle) = args.get("_page").and_then(Value::as_str) else {
        return Ok(None);
    };
    let (id, at) = handle
        .rsplit_once(':')
        .ok_or(FunctionError::ContinuationUnavailable)?;
    let at = at
        .parse::<usize>()
        .map_err(|_| FunctionError::ContinuationUnavailable)?;
    let result = {
        let cache = CACHE.lock().map_err(|_| FunctionError::OperationFailed)?;
        let e = cache
            .iter()
            .find(|e| {
                e.id == id && e.scope == scope && e.tool == tool && e.expires > Instant::now()
            })
            .ok_or(FunctionError::ContinuationUnavailable)?;
        let (view, end, total) = match &e.payload {
            Payload::Call(args) => return Ok(Some(Resolution::Arguments(args.clone()))),
            // Each row keeps its own recovery call for clipped display fields, so a row
            // delivered after its page still reports truncation and how to read it whole.
            // Rows are packed to the item budget, always at least one: a row larger than the
            // budget still advances instead of looping.
            Payload::Rows(rows) => {
                let rest = rows
                    .get(at..)
                    .ok_or(FunctionError::ContinuationUnavailable)?;
                let count = packed_rows(rest);
                let page = &rest[..count];
                let view = match page {
                    [row] => View::Row {
                        value: row.value.clone(),
                        pending_id: row.pending_id.clone(),
                    },
                    _ => View::Rows {
                        values: page.iter().map(|r| r.value.clone()).collect(),
                        pending_ids: page.iter().map(|r| r.pending_id.clone()).collect(),
                    },
                };
                (view, at + count, rows.len())
            }
            Payload::Text(text) => {
                let rest = text
                    .get(at..)
                    .ok_or(FunctionError::ContinuationUnavailable)?;
                // A fragment is authoritative text, so remove only clip's added ellipsis.
                let part = Clipped::make(rest, CODE);
                let count = part.0.len() - if part.1 { '…'.len_utf8() } else { 0 };
                (
                    View::Fragment {
                        value: rest[..count].into(),
                    },
                    at + count,
                    text.len(),
                )
            }
        };
        let next = if end < total {
            Some(next(tool, id, end))
        } else {
            e.after.clone()
        };
        let row_recovery = match (&e.payload, &view) {
            (Payload::Rows(rows), _) => rows
                .get(at..end)
                .into_iter()
                .flatten()
                .rev()
                .find_map(|r| r.recovery.clone()),
            _ => None,
        };
        let page = PageInfo::new(end - at, Some(total), next).recovered(row_recovery);
        // One sequence number per cached page, stamped on first delivery: a retry re-delivers
        // this page with the seq it was made with (a retry is not a newer result), while a
        // later page of the same continuation still grows past every earlier one.
        let seq = {
            let mut seqs = e.seqs.lock().map_err(|_| FunctionError::OperationFailed)?;
            *seqs.entry(at).or_insert_with(super::next_seq)
        };
        Outcome {
            ok: true,
            seq,
            view,
            page,
        }
    };
    Ok(Some(Resolution::Output(super::check(result, tool, scope)?)))
}
/// How many rows from the start of `rows` share one continuation page: as many as fit the
/// item budget, and one row even when it alone exceeds it.
fn packed_rows(rows: &[Deferred]) -> usize {
    let mut used = 0;
    let mut count = 0;
    for row in rows {
        let size = serde_json::to_vec(&row.value).map_or(0, |b| b.len() + 1);
        if count > 0 && used + size > ITEM {
            break;
        }
        used += size;
        count += 1;
    }
    count
}
