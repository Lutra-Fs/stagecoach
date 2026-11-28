//! Identity and display labels for automatic and command-line changes.
use chrono::{DateTime, Utc};

/// Allocate in memory only: a set becomes durable with its first intent.
pub fn new(label: &str, at: i64) -> (String, String) {
    let id = format!("local-{:032x}", rand::random::<u128>());
    let date = DateTime::<Utc>::from_timestamp(at, 0)
        .map(|date| date.format("%Y-%m-%d %H:%M UTC").to_string())
        .unwrap_or_else(|| format!("{at} epoch seconds"));
    (id, format!("{label}, {date}"))
}
