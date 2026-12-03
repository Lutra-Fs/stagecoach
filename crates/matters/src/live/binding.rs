//! Resolve phone-side identity changes once, for census, reads and explicit actions.
use super::{ListedTodos, Record};
use stagecoach_types::matter::reference;
use std::collections::BTreeMap;

/// A replacement is accepted only after the old UID is absent everywhere we can read.
/// Footer identity never authorizes a write or settles a pending receipt.
pub(super) fn resolve(
    records: &[Record],
    live: &ListedTodos,
    outside: &BTreeMap<String, String>,
    outside_complete: bool,
) -> BTreeMap<String, Result<String, String>> {
    let mut refs: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
    for todo in live
        .todos
        .values()
        .filter(|e| e.status.as_deref() != Some("CANCELLED"))
    {
        if let Some(reference) = reference::read(todo.description.as_deref()) {
            refs.entry(reference).or_default().push(&todo.uid);
        }
    }
    records.iter().map(|record| {
        let token = reference::token(&record.matter.uid);
        let bound = record.todo_uid();
        let candidates = refs.get(token.as_str()).map(Vec::as_slice).unwrap_or_default();
        let ambiguous = records.iter().any(|other| other.matter.uid != record.matter.uid
            && (other.todo_uid() == bound || reference::token(&other.matter.uid) == token));
        let result = if ambiguous || candidates.len() > 1 || live.duplicates.contains(bound) {
            Err("ambiguous Stagecoach-ID or to-do binding; inspect the copies")
        } else if let Some(todo) = live.todos.get(bound) {
            if reference::read(todo.description.as_deref()).is_some_and(|r| r != token)
                || candidates.first().is_some_and(|candidate| *candidate != bound) {
                Err("conflicting Stagecoach-ID; inspect the original and copied to-do")
            } else { Ok(bound.to_owned()) }
        } else if let Some(candidate) = candidates.first() {
            if !live.complete || !outside_complete {
                Err("cannot recover Stagecoach-ID until all to-do lists are readable")
            } else if outside.contains_key(bound)
                || live.duplicates.contains(*candidate)
                || records.iter().any(|r| r.matter.uid != record.matter.uid && r.todo_uid() == *candidate) {
                Err("Stagecoach-ID candidate conflicts with an existing binding; inspect both objects")
            } else { Ok((*candidate).to_owned()) }
        } else { Ok(bound.to_owned()) };
        (record.matter.uid.clone(), result.map_err(|reason| format!(
            "{reason}; bound={bound}; candidates={}", candidates.join(", ")
        )))
    }).collect()
}
