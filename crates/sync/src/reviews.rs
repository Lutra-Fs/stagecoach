//! Event candidates that wait for the person. A review is recorded with the verdict that
//! proposed it, protects the mail from every automatic filing, and is resolved only by the
//! person: the event is created from the mail, the mail is filed, or it leaves Inbox.
use stagecoach_store::{event_reviews, save_event_reviews};
use stagecoach_types::mail_event::EventReview;
use stagecoach_types::{anyhow_free::Result, Envelope, MailKey, Store, Verdict};
use std::collections::HashSet;

/// What a freshly published verdict's event candidates need from the person: nothing when
/// mail-to-event writes are disabled, since its candidates are then never written.
pub fn of(
    verdict: &Verdict,
    envelope: &Envelope,
    events_enabled: bool,
    at: i64,
) -> Vec<EventReview> {
    if events_enabled {
        EventReview::of(verdict, envelope, at)
    } else {
        Vec::new()
    }
}

/// Mail whose event candidate waits for review.
pub fn pending(store: &dyn Store) -> Result<HashSet<MailKey>> {
    Ok(event_reviews(store)?.into_iter().map(|r| r.key).collect())
}

/// Replace the reviews of one mail with what its current verdict needs: a rejudged mail is
/// asked about its own candidates, never its predecessor's. The caller holds the operation
/// lock.
pub fn replace(store: &dyn Store, key: &MailKey, fresh: Vec<EventReview>) -> Result<()> {
    let mut reviews = event_reviews(store)?;
    let before = reviews.len();
    reviews.retain(|r| &r.key != key);
    if reviews.len() == before && fresh.is_empty() {
        return Ok(());
    }
    reviews.extend(fresh);
    reviews.sort_by_key(|r| (r.recorded_at, r.key.clone(), r.event_index));
    save_event_reviews(store, &reviews)
}

/// Forget the reviews of mail a complete Inbox census no longer lists: it was filed by hand
/// or is gone. The caller holds the operation lock. Returns how many reviews were dropped.
pub fn forget_absent(store: &dyn Store, present: impl Fn(&MailKey) -> bool) -> Result<usize> {
    let reviews = event_reviews(store)?;
    let kept: Vec<_> = reviews
        .iter()
        .filter(|r| present(&r.key))
        .cloned()
        .collect();
    let dropped = reviews.len() - kept.len();
    if dropped > 0 {
        save_event_reviews(store, &kept)?;
    }
    Ok(dropped)
}
