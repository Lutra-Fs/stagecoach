//! Durable mail moves. All callers sharing a mailbox must share the same store lock.
mod mover;

pub use mover::{MoveError, MoveOutcome, Mover};

#[cfg(any(test, feature = "testing"))]
pub mod testing;

#[cfg(test)]
mod tests;
