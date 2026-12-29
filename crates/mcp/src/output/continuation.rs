//! Immutable response snapshots. Offsets share one bounded cache entry; retries never consume it.
use super::*;
use std::{
    collections::VecDeque,
    sync::{LazyLock, Mutex},
    time::{Duration, Instant},
};
const CAPACITY: usize = 64 * 1024 * 1024;
const TTL: Duration = Duration::from_secs(600);
/// A ceiling on entries, far above what one walk through the surfaces creates, so a cache
/// of tiny entries cannot grow without bound either. Bytes evict first; this only catches
/// the pathological case of millions of one-byte continuations.
const MAX_ENTRIES: usize = 1024;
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
/// Newest and most recently used entries sit at the back; eviction takes the front.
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
    // Expired entries go first; then the least recently used ones, and only as many as the
    // new entry needs. A busy surface (a `status` walk stores several entries per call)
    // never evicts a cursor a person is still following just by being busy.
    cache.retain(|e| e.expires > Instant::now());
    let mut used: usize = cache.iter().map(|e| e.bytes).sum();
    while cache.len() >= MAX_ENTRIES || used + bytes > CAPACITY {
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
        let mut cache = CACHE.lock().map_err(|_| FunctionError::OperationFailed)?;
        let index = cache
            .iter()
            .position(|e| {
                e.id == id && e.scope == scope && e.tool == tool && e.expires > Instant::now()
            })
            .ok_or(FunctionError::ContinuationUnavailable)?;
        let outcome = {
            let e = &cache[index];
            let (view, end, total) = match &e.payload {
                Payload::Call(args) => {
                    let args = args.clone();
                    if let Some(entry) = cache.remove(index) {
                        cache.push_back(entry);
                    }
                    return Ok(Some(Resolution::Arguments(args)));
                }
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
        // A followed cursor becomes the most recently used entry: it outlives cursors nobody
        // is reading when the cache fills. Release `cache` before `super::check`, which may
        // call `save` and lock `CACHE` again.
        if let Some(entry) = cache.remove(index) {
            cache.push_back(entry);
        }
        outcome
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
#[cfg(test)]
mod tests {
    use super::*;
    /// The cache is one static: the tests that shape it take turns.
    static TURN: Mutex<()> = Mutex::new(());

    fn entry(id: &str, bytes: usize) -> Entry {
        Entry {
            id: id.into(),
            scope: "test".into(),
            tool: "query".into(),
            payload: Payload::Text("x".into()),
            after: None,
            expires: Instant::now() + TTL,
            bytes,
            seqs: Mutex::new(Default::default()),
        }
    }
    fn ids() -> Vec<String> {
        CACHE.lock().unwrap().iter().map(|e| e.id.clone()).collect()
    }
    fn clear() {
        CACHE.lock().unwrap().clear();
    }
    fn gone(id: &str) -> bool {
        matches!(
            resolve("query", &next("query", id, 0).args, "test"),
            Err(FunctionError::ContinuationUnavailable)
        )
    }

    #[test]
    fn bytes_evict_the_least_recently_used_first_and_only_when_full() {
        let _turn = TURN.lock().unwrap_or_else(|e| e.into_inner());
        clear();
        let big = CAPACITY / 4;
        let mut cache = CACHE.lock().unwrap();
        cache.extend([entry("old-read", big), entry("old", big), entry("mid", big)]);
        drop(cache);
        // The person follows the oldest cursor: it becomes the most recently used.
        resolve("query", &next("query", "old-read", 0).args, "test").unwrap();
        // An entry that still fits evicts nothing.
        save("test", "query", Payload::Text("y".repeat(big)), None).unwrap();
        let left = ids();
        assert_eq!(
            &left[..3],
            &["old".to_owned(), "mid".to_owned(), "old-read".to_owned()]
        );
        assert_eq!(left.len(), 4);
        // One that does not fit evicts the least recently used — `old`, not the cursor the
        // person just read — and only as many entries as it needs.
        save("test", "query", Payload::Text("z".repeat(big)), None).unwrap();
        let left = ids();
        assert_eq!(&left[..2], &["mid".to_owned(), "old-read".to_owned()]);
        assert_eq!(left.len(), 4);
        assert!(gone("old"));
        assert!(!gone("old-read"));
        assert!(!gone("mid"));
        clear();
    }

    #[test]
    fn expired_entries_and_the_entry_ceiling_drop_the_oldest() {
        let _turn = TURN.lock().unwrap_or_else(|e| e.into_inner());
        clear();
        let mut expired = entry("expired", 10);
        expired.expires = Instant::now() - Duration::from_secs(1);
        CACHE.lock().unwrap().extend([expired, entry("fresh", 10)]);
        save("test", "query", Payload::Text("n".into()), None).unwrap();
        let left = ids();
        assert_eq!(left.first().map(String::as_str), Some("fresh"));
        assert_eq!(left.len(), 2);
        clear();
        CACHE
            .lock()
            .unwrap()
            .extend((0..MAX_ENTRIES).map(|i| entry(&format!("e{i}"), 1)));
        save("test", "query", Payload::Text("over".into()), None).unwrap();
        let left = ids();
        assert_eq!(left.len(), MAX_ENTRIES);
        assert_eq!(
            left.first().map(String::as_str),
            Some("e1"),
            "the oldest went"
        );
        assert_eq!(left.len(), MAX_ENTRIES, "the ceiling holds");
        assert!(gone("e0"));
        clear();
    }
}
