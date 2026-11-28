use stagecoach_types::{Envelope, Verdict, VerdictBody};

/// Candidates are in the backend's newest-first census order. `verdict` may be
/// cleared by the caller when a policy change invalidates its retry deadline.
#[derive(Clone, Copy)]
pub struct Candidate<'a> {
    pub mail: &'a Envelope,
    pub verdict: Option<&'a Verdict>,
}

pub fn eligible(verdict: Option<&Verdict>, now: i64) -> bool {
    match verdict.map(|v| &v.body) {
        None => true,
        Some(VerdictBody::Unjudgeable { retry_after, .. }) => *retry_after <= now,
        Some(VerdictBody::Judged { .. }) => false,
    }
}

/// Reserve a quarter of the cap (at least one slot) for the oldest eligible
/// mail. A cap of one selects the oldest, so even tiny batches make progress.
pub fn pick<'a>(unjudged: &[Candidate<'a>], cap: usize, now: i64) -> Vec<Candidate<'a>> {
    let ready: Vec<_> = unjudged
        .iter()
        .copied()
        .filter(|c| eligible(c.verdict, now))
        .collect();
    let count = cap.min(ready.len());
    if count == 0 {
        return Vec::new();
    }
    let old = (count / 4).max(1);
    ready
        .iter()
        .take(count - old)
        .chain(ready.iter().rev().take(old))
        .copied()
        .collect()
}
