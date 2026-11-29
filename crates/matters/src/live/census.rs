use super::*;

impl<'a> Session<'a> {
    pub fn open(
        backend: &'a dyn CalendarBackend,
        store: &'a dyn Store,
        action: &str,
        waiting: &str,
        set: &str,
        dry: bool,
    ) -> Result<Self> {
        Self::open_groups(
            backend,
            store,
            action,
            waiting,
            &Default::default(),
            set,
            dry,
        )
    }

    pub fn open_groups(
        backend: &'a dyn CalendarBackend,
        store: &'a dyn Store,
        action: &str,
        waiting: &str,
        groups: &ListGroups,
        set: &str,
        dry: bool,
    ) -> Result<Self> {
        Self::census(backend, store, action, waiting, groups, set, dry, true)
    }

    pub(super) fn census(
        backend: &'a dyn CalendarBackend,
        store: &'a dyn Store,
        action: &str,
        waiting: &str,
        groups: &ListGroups,
        set: &str,
        dry: bool,
        confirm_absences: bool,
    ) -> Result<Self> {
        let lock = store.lock().map_err(fail)?;
        let calendars = backend.calendars().map_err(fail)?;
        let roles = groups.resolve(&calendars, action, waiting)?;
        let action = resolve_list(&calendars, action)?;
        let waiting = resolve_list(&calendars, waiting)?;
        let records = store.matters().map_err(fail)?;
        let mut read = ListedTodos::read(backend, &roles).map_err(fail)?;
        let first_absences: std::collections::BTreeSet<_> = records
            .iter()
            .filter(|r| {
                read.complete
                    && roles.contains_key(&r.calendar)
                    && r.matter.state == State::Open
                    && !r.question.as_ref().is_some_and(is_deletion_question)
                    && !read.todos.contains_key(r.todo_uid())
            })
            .map(|r| r.matter.uid.clone())
            .collect();
        if confirm_absences && !first_absences.is_empty() {
            read = ListedTodos::read(backend, &roles).map_err(fail)?;
        }
        let mut history = History::read(store, &read, &roles, dry).map_err(fail)?;
        let ListedTodos {
            mut todos,
            complete,
            duplicates,
        } = read;
        let used = store.changes(Some(set), "cli").map_err(fail)?.len();
        let mut session = Self {
            backend,
            store,
            set: set.into(),
            capacity_deferred: false,
            action,
            waiting,
            roles: roles.clone(),
            dry,
            records: BTreeMap::new(),
            unlinked: Default::default(),
            plan: vec![],
            writes: 0,
            limit: stagecoach_types::SET_CAPACITY.saturating_sub(used),
            calendars: calendars.clone(),
            outside: None,
            census_complete: complete,
            absent: Default::default(),
            unresolved: Default::default(),
            creates: history.creates().cloned().collect(),
            duplicates: Default::default(),
            _lock: Some(lock),
        };
        let needs_lookup = records
            .iter()
            .any(|r| !roles.contains_key(&r.calendar) || !todos.contains_key(r.todo_uid()));
        let (outside, outside_complete) = if needs_lookup {
            outside_locations(backend, &calendars, &roles)
        } else {
            (BTreeMap::new(), true)
        };
        for mut record in records {
            record.cache.outcomes.retain(|outcome| {
                outcome
                    .receipt
                    .is_none_or(|receipt| !history.reversed.contains(&receipt))
            });
            let uid = record.matter.uid.clone();
            let bound = record.todo_uid();
            let mut copies = history.copies.remove(&uid).unwrap_or_default();
            copies.remove(bound);
            if !copies.is_empty() || duplicates.contains(bound) {
                copies.insert(bound.to_owned());
                session.plan.push(format!(
                    "Which copy should Stagecoach follow for {uid}? Inspect {}.",
                    copies.into_iter().collect::<Vec<_>>().join(", ")
                ));
                todos.remove(bound);
                record.question = None;
                session.unresolved.insert(uid.clone());
                session.records.insert(uid, record);
                continue;
            }
            let listed = todos.remove(bound);
            let needs_lookup = !session.in_scope(&record) || listed.is_none();
            let unlisted = outside.get(bound).filter(|_| needs_lookup);
            let frozen = unlisted.is_some()
                || (outside_complete && !session.in_scope(&record) && listed.is_none());
            let unknown = (!outside_complete && needs_lookup) || (!complete && listed.is_none());
            if frozen || unknown {
                if frozen {
                    let list = unlisted.unwrap_or(&record.calendar);
                    session.plan.push(format!(
                        "Matter {uid} is outside the configured lists ({list})"
                    ));
                    if list != &record.calendar || record.question.is_some() {
                        record.cache.version = id();
                    }
                    record.calendar = list.clone();
                } else {
                    session.plan.push(format!(
                        "Location unresolved for matter {uid}; refresh the calendars"
                    ));
                }
                record.question = None;
                session.unresolved.insert(uid);
            } else if let Some(todo) = listed {
                if let Some(old) = &record.cache.todo {
                    let expected = history.expected_fields(old, &todo);
                    record.cache.owner_due |= expected.due != todo.due;
                    record.cache.owner_description |= expected.description != todo.description;
                    if !record.same_step(&todo, roles[&todo.calendar]) {
                        record.question = None;
                        session
                            .plan
                            .push(format!("Read phone changes to {}", todo.title));
                        record.cache.version = id();
                    }
                }
                if record.calendar != todo.calendar {
                    record.question = None;
                }
                record.cache.source = todo.source.clone();
                record.matter.kind = roles[&todo.calendar];
                let state = match todo.status.as_deref() {
                    Some("COMPLETED") => State::Done,
                    Some("CANCELLED") => State::Cancelled,
                    _ => State::Open,
                };
                if state != State::Open && record.matter.state == State::Open {
                    record.cache.outcomes.push(Outcome {
                        receipt: history.closure_receipt(&todo),
                        id: id(),
                        description: format!(
                            "{} was {} on the calendar",
                            todo.title,
                            todo.status.as_deref().unwrap()
                        ),
                        decision: false,
                        status_changed: true,
                    });
                }
                if state != State::Open
                    || record.question.as_ref().is_some_and(is_deletion_question)
                {
                    record.question = None;
                }
                record.matter.state = state;
                record.calendar = todo.calendar.clone();
                record.matter.title = todo.title.clone();
                record.cache.todo = Some(todo);
            } else {
                session.absent.insert(uid.clone());
                session.unresolved.insert(uid.clone());
                if confirm_absences && complete && first_absences.contains(&uid) {
                    record.cache.version = id();
                    record.question = Some(Question {
                        id: id(),
                        text: DELETED.into(),
                        answers: vec![Answer::Cancel, Answer::Restore],
                    });
                    session.plan.push(format!("Ask about deleted to-do {uid}"));
                }
            }
            session.save(record)?;
        }
        if needs_lookup {
            session.outside = Some((outside, outside_complete));
        }
        session.duplicates = duplicates;
        session.unlinked = todos;
        if !dry {
            let scope = serde_json::to_string(&roles.keys().collect::<Vec<_>>()).map_err(fail)?;
            if store.get_setting(crate::LIST_SCOPE).map_err(fail)?.as_ref() != Some(&scope) {
                store.put_setting(crate::LIST_SCOPE, &scope).map_err(fail)?;
            }
        }
        Ok(session)
    }
}
