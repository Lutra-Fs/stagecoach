//! Durable mail and calendar mutations. Writers sharing a store use its operation lock.
pub mod calendar;
mod mover;

pub use mover::{BatchOutcome, MoveError, MoveOutcome, Mover};

/// Seal before reading the reverse walk. Preparations committed before closure are
/// visible to the actor; later preparations and sends are rejected by the store.
/// The guard ends here so each external reversal can acquire its own operation lock.
pub fn undo_snapshot(
    store: &dyn stagecoach_types::Store,
    set_id: &str,
    subject: &str,
    at: i64,
) -> stagecoach_types::anyhow_free::Result<Vec<stagecoach_types::ChangeRecord>> {
    let _lock = store.lock()?;
    store.close_set(set_id, subject, at)?;
    store.changes(Some(set_id), subject)
}

#[cfg(any(test, feature = "testing"))]
pub mod testing;

#[cfg(test)]
mod tests;
