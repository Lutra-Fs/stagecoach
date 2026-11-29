//! Durable mail and calendar mutations. Writers sharing a store use its operation lock.
pub mod calendar;
mod mover;

pub use mover::{MoveError, MoveOutcome, Mover};

#[cfg(any(test, feature = "testing"))]
pub mod testing;

#[cfg(test)]
mod tests;
