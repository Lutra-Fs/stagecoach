//! Resolve phone-side identity changes once, for census, reads and explicit actions.
use super::{ListedTodos, Record};
use stagecoach_types::matter::reference;
use std::collections::{BTreeMap, HashMap};

enum Owner<'a> {
    One(&'a str),
    Multiple,
}

impl<'a> Owner<'a> {
    fn record(map: &mut HashMap<&'a str, Self>, key: &'a str, owner: &'a str) {
        map.entry(key)
            .and_modify(|existing| match existing {
                Self::One(first) if *first != owner => *existing = Self::Multiple,
                _ => {}
            })
            .or_insert(Self::One(owner));
    }

    fn has_other(map: &HashMap<&'a str, Self>, key: &str, owner: &str) -> bool {
        match map.get(key) {
            Some(Self::One(first)) => *first != owner,
            Some(Self::Multiple) => true,
            None => false,
        }
    }
}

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
    let tokens: Vec<String> = records
        .iter()
        .map(|record| reference::token(&record.matter.uid))
        .collect();
    let mut todo_owners: HashMap<&str, Owner<'_>> = HashMap::with_capacity(records.len());
    let mut token_owners: HashMap<&str, Owner<'_>> = HashMap::with_capacity(records.len());
    for (record, token) in records.iter().zip(&tokens) {
        Owner::record(&mut todo_owners, record.todo_uid(), &record.matter.uid);
        Owner::record(&mut token_owners, token.as_str(), &record.matter.uid);
    }
    records
        .iter()
        .zip(&tokens)
        .map(|(record, token)| {
            let bound = record.todo_uid();
            let candidates = refs
                .get(token.as_str())
                .map(Vec::as_slice)
                .unwrap_or_default();
            let ambiguous = Owner::has_other(&todo_owners, bound, &record.matter.uid)
                || Owner::has_other(&token_owners, token.as_str(), &record.matter.uid);
            let result = if ambiguous || candidates.len() > 1 || live.duplicates.contains(bound) {
                Err("ambiguous Stagecoach-ID or to-do binding; inspect the copies")
            } else if let Some(todo) = live.todos.get(bound) {
                if reference::read(todo.description.as_deref()).is_some_and(|r| r != token)
                    || candidates
                        .first()
                        .is_some_and(|candidate| *candidate != bound)
                {
                    Err("conflicting Stagecoach-ID; inspect the original and copied to-do")
                } else {
                    Ok(bound.to_owned())
                }
            } else if let Some(candidate) = candidates.first() {
                if !live.complete || !outside_complete {
                    Err("cannot recover Stagecoach-ID until all to-do lists are readable")
                } else if outside.contains_key(bound)
                    || live.duplicates.contains(*candidate)
                    || Owner::has_other(&todo_owners, candidate, &record.matter.uid)
                {
                    Err(
                        "Stagecoach-ID candidate conflicts with an existing binding; inspect both objects",
                    )
                } else {
                    Ok((*candidate).to_owned())
                }
            } else {
                Ok(bound.to_owned())
            };
            (
                record.matter.uid.clone(),
                result.map_err(|reason| {
                    format!(
                        "{reason}; bound={bound}; candidates={}",
                        candidates.join(", ")
                    )
                }),
            )
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::live::mail_todo;
    use stagecoach_types::matter::{Cache, Matter, MatterKind, State};
    use std::collections::BTreeSet;
    use std::time::Instant;

    fn make_record(matter_uid: &str, todo_uid: Option<&str>) -> Record {
        let todo = todo_uid.map(|uid| {
            let desc = reference::attach(None, matter_uid).unwrap();
            mail_todo(uid.into(), "Tasks".into(), "Title".into(), desc, None)
        });
        Record {
            matter: Matter {
                uid: matter_uid.into(),
                title: "Title".into(),
                kind: MatterKind::UserAction,
                state: State::Open,
                keys: vec![],
                mails: vec![],
            },
            calendar: "Tasks".into(),
            question: None,
            mem_pointer: None,
            cache: Cache {
                todo,
                ..Cache::default()
            },
        }
    }

    fn make_live(todos: Vec<stagecoach_types::calendar::Event>) -> ListedTodos {
        ListedTodos {
            todos: todos.into_iter().map(|t| (t.uid.clone(), t)).collect(),
            duplicates: BTreeSet::new(),
            complete: true,
        }
    }

    #[test]
    fn resolves_unique_bindings_and_candidate_recovery() {
        let r1 = make_record("matter-1", Some("todo-1"));
        let r2 = make_record("matter-2", Some("todo-2-old"));
        let live = make_live(vec![
            mail_todo(
                "todo-1".into(),
                "Tasks".into(),
                "One".into(),
                reference::attach(None, "matter-1").unwrap(),
                None,
            ),
            mail_todo(
                "todo-2-new".into(),
                "Tasks".into(),
                "Two".into(),
                reference::attach(None, "matter-2").unwrap(),
                None,
            ),
        ]);
        let resolved = resolve(&[r1, r2], &live, &BTreeMap::new(), true);
        assert_eq!(resolved["matter-1"], Ok("todo-1".into()));
        assert_eq!(resolved["matter-2"], Ok("todo-2-new".into()));
    }

    #[test]
    fn detects_shared_todo_uid_ambiguity() {
        let r1 = make_record("matter-1", Some("shared-todo"));
        let r2 = make_record("matter-2", Some("shared-todo"));
        let live = make_live(vec![mail_todo(
            "shared-todo".into(),
            "Tasks".into(),
            "Shared".into(),
            reference::attach(None, "matter-1").unwrap(),
            None,
        )]);
        let resolved = resolve(&[r1, r2], &live, &BTreeMap::new(), true);
        assert!(resolved["matter-1"]
            .as_ref()
            .unwrap_err()
            .starts_with("ambiguous Stagecoach-ID or to-do binding"));
        assert!(resolved["matter-2"]
            .as_ref()
            .unwrap_err()
            .starts_with("ambiguous Stagecoach-ID or to-do binding"));
    }

    #[test]
    fn detects_candidate_conflict_with_other_matter_todo_uid() {
        // matter-1 lost its original todo-1-old, and its Stagecoach-ID appears on todo-2
        // which is already bound to matter-2.
        let r1 = make_record("matter-1", Some("todo-1-old"));
        let r2 = make_record("matter-2", Some("todo-2"));
        let live = make_live(vec![mail_todo(
            "todo-2".into(),
            "Tasks".into(),
            "Two".into(),
            reference::attach(None, "matter-1").unwrap(),
            None,
        )]);
        let resolved = resolve(&[r1, r2], &live, &BTreeMap::new(), true);
        assert!(resolved["matter-1"]
            .as_ref()
            .unwrap_err()
            .starts_with("Stagecoach-ID candidate conflicts with an existing binding"));
        assert!(resolved["matter-2"]
            .as_ref()
            .unwrap_err()
            .starts_with("conflicting Stagecoach-ID"));
    }

    #[test]
    fn duplicate_matter_uid_entries_do_not_trigger_false_ambiguity_or_conflict() {
        let r1a = make_record("matter-1", Some("todo-1"));
        let r1b = make_record("matter-1", Some("todo-1"));
        let live = make_live(vec![mail_todo(
            "todo-1".into(),
            "Tasks".into(),
            "One".into(),
            reference::attach(None, "matter-1").unwrap(),
            None,
        )]);
        let resolved = resolve(&[r1a, r1b], &live, &BTreeMap::new(), true);
        assert_eq!(resolved["matter-1"], Ok("todo-1".into()));

        // Duplicate matter.uid where one entry holds the recovery candidate's todo_uid
        let r2a = make_record("matter-2", Some("todo-2-new"));
        let r2b = make_record("matter-2", Some("todo-2-old"));
        let live_recovery = make_live(vec![mail_todo(
            "todo-2-new".into(),
            "Tasks".into(),
            "Two".into(),
            reference::attach(None, "matter-2").unwrap(),
            None,
        )]);
        let resolved_recovery = resolve(&[r2a, r2b], &live_recovery, &BTreeMap::new(), true);
        assert_eq!(resolved_recovery["matter-2"], Ok("todo-2-new".into()));
    }

    #[test]
    #[ignore = "manual binding::resolve micro-benchmark"]
    fn resolve_scales_for_2000_records() {
        let records: Vec<Record> = (0..2000)
            .map(|i| {
                let uid = format!("matter-{i:04}");
                let todo_uid = format!("todo-{i:04}");
                make_record(&uid, Some(&todo_uid))
            })
            .collect();
        let todos: Vec<_> = (0..2000)
            .map(|i| {
                let uid = format!("matter-{i:04}");
                let todo_uid = format!("todo-{i:04}");
                mail_todo(
                    todo_uid,
                    "Tasks".into(),
                    format!("Matter {i}"),
                    reference::attach(None, &uid).unwrap(),
                    None,
                )
            })
            .collect();
        let live = make_live(todos);
        let start = Instant::now();
        let resolved = resolve(&records, &live, &BTreeMap::new(), true);
        let elapsed = start.elapsed();
        eprintln!("binding::resolve(2000 records) took {elapsed:?}");
        assert_eq!(resolved.len(), 2000);
        for i in 0..2000 {
            assert_eq!(
                resolved[&format!("matter-{i:04}")],
                Ok(format!("todo-{i:04}"))
            );
        }
    }
}
