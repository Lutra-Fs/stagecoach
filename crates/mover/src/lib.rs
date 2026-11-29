//! Durable mail moves. All callers sharing a mailbox must share the same store lock.
mod mover;
mod store;

pub use mover::{MoveError, MoveOutcome, Mover};
pub use store::{close_set, set_is_closed, MemStore, OutboxState, OutboxTransition, SqliteStore};

#[cfg(any(test, feature = "testing"))]
pub mod testing;

#[cfg(test)]
mod tests;
