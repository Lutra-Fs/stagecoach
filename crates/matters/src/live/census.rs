use super::*;

impl<'a> Session<'a> {
    pub fn open(
        backend: &'a dyn CalendarBackend,
        store: &'a dyn Store,
        lists: ListScope<'_>,
        set: &str,
        dry: bool,
    ) -> Result<Self> {
        Self::census(backend, store, lists, set, dry, true)
    }

    pub(super) fn census(
        backend: &'a dyn CalendarBackend,
        store: &'a dyn Store,
        lists: ListScope<'_>,
        set: &str,
        dry: bool,
        confirm_absences: bool,
    ) -> Result<Self> {
        let ListScope {
            action,
            waiting,
            groups,
        } = lists;
        let lock = OpLockGuard::acquire(store).map_err(fail)?;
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
                    && !r.asks_about_deletion()
                    && !read.todos.contains_key(r.todo_uid())
            })
            .map(|r| r.matter.uid.clone())
            .collect();
        if confirm_absences && !first_absences.is_empty() {
            read = ListedTodos::read(backend, &roles).map_err(fail)?;
        }
        let outcome_receipts: Vec<i64> = records
            .iter()
            .flat_map(|r| r.cache.outcomes.iter().filter_map(|o| o.receipt))
            .collect();
        let mut history =
            History::read(&lock, &read, &roles, &outcome_receipts, dry).map_err(fail)?;
        let creates: Vec<CalendarChange> = history.creates().cloned().collect();
        let creates_index = CreatesIndex::build(&creates);
        let mut session = Self {
            backend,
            store: lock,
            set: set.into(),
            action,
            waiting,
            roles: roles.clone(),
            dry,
            records: BTreeMap::new(),
            matter_index: MatterIndex::default(),
            unlinked: Default::default(),
            plan: vec![],
            calendars: calendars.clone(),
            outside: None,
            census_complete: read.complete,
            absent: Default::default(),
            unresolved: Default::default(),
            creates,
            creates_index,
            duplicates: Default::default(),
        };
        let needs_lookup = records
            .iter()
            .any(|r| !roles.contains_key(&r.calendar) || !read.todos.contains_key(r.todo_uid()));
        let (outside, outside_complete) = if needs_lookup {
            outside_locations(backend, &calendars, &roles)
        } else {
            (BTreeMap::new(), true)
        };
        let bindings = binding::resolve(&records, &read, &outside, outside_complete);
        let ListedTodos {
            mut todos,
            complete,
            duplicates,
        } = read;
        let mut observed = Vec::with_capacity(records.len());
        for mut record in records {
            record.cache.outcomes.retain(|outcome| {
                outcome
                    .receipt
                    .is_none_or(|receipt| !history.reversed.contains(&receipt))
            });
            let uid = record.matter.uid.clone();
            let bound = match &bindings[&uid] {
                Ok(bound) => bound.as_str(),
                Err(reason) => {
                    session.plan.push(format!("Matter {uid}: {reason}"));
                    todos.remove(record.todo_uid());
                    record.question = None;
                    session.unresolved.insert(uid.clone());
                    observed.push(record);
                    continue;
                }
            };
            if bound != record.todo_uid() {
                session
                    .plan
                    .push(format!("Recovered matter {uid} by Stagecoach-ID"));
            }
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
                session.store_record(record);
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
                let role = roles[&todo.calendar];
                observe(&mut record, todo, role, &history, &mut session.plan);
            } else {
                session.absent.insert(uid.clone());
                session.unresolved.insert(uid.clone());
                if confirm_absences && complete && first_absences.contains(&uid) {
                    record.cache.version = id();
                    record.question =
                        Some(QuestionKind::DeletedTodo.question(id(), DELETED.into()));
                    session.plan.push(format!("Ask about deleted to-do {uid}"));
                }
            }
            observed.push(record);
        }
        if needs_lookup {
            session.outside = Some((outside, outside_complete));
        }
        session.duplicates = duplicates;
        session.unlinked = todos;
        if !dry {
            store
                .publish_matter_census(&observed, &roles.into_keys().collect())
                .map_err(fail)?;
        }
        for record in observed {
            session.store_record(record);
        }
        Ok(session)
    }
}

fn observe(
    record: &mut Record,
    todo: Event,
    role: MatterKind,
    history: &History,
    plan: &mut Vec<String>,
) {
    if let Some(old) = &record.cache.todo {
        let expected = history.expected_fields(old, &todo);
        record.cache.owner_due |= expected.due != todo.due;
        record.cache.owner_description |=
            stagecoach_types::matter::reference::body(expected.description.as_deref())
                != stagecoach_types::matter::reference::body(todo.description.as_deref());
        if !record.same_step(&todo, role) {
            record.question = None;
            plan.push(format!("Read phone changes to {}", todo.title));
            record.cache.version = id();
        }
    }
    if record.calendar != todo.calendar {
        record.question = None;
    }
    record.cache.source = todo.source.clone();
    record.matter.kind = role;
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
    if state != State::Open || record.asks_about_deletion() {
        record.question = None;
    }
    record.matter.state = state;
    record.calendar = todo.calendar.clone();
    record.matter.title = todo.title.clone();
    record.cache.todo = Some(todo);
}

/// Apply a single changed resource without claiming anything about other lists.
/// A removed resource may have moved, so only the complete census confirms deletion.
pub fn observe_delta(
    store: &dyn Store,
    mut todo: Event,
    prior: Option<&str>,
) -> Result<Vec<MailKey>> {
    let lock = OpLockGuard::acquire(store).map_err(fail)?;
    // One changed to-do: read its calendar scope and its own record, not the whole census.
    let calendars = lock.matter_calendars().map_err(fail)?;
    if !calendars.contains(&todo.calendar) {
        return Ok(vec![]);
    }
    let mut matches = lock
        .matters_for_todo(&todo.uid)
        .map_err(fail)?
        .into_iter()
        .filter(|r| r.calendar == todo.calendar);
    let Some(mut record) = matches.next() else {
        return Ok(vec![]);
    };
    if matches.next().is_some() {
        return Err("ambiguous to-do".into());
    }
    let Some(old) = &record.cache.todo else {
        return Ok(vec![]);
    };
    if old.revision.is_some() && old.revision == todo.revision {
        return Ok(vec![]);
    }
    if old.revision.as_deref() != prior {
        // A concurrent MCP write or census won. Leave the cursor unacknowledged
        // so the feeder will compare the latest remote version next time.
        return Err("local revision changed while fetching the delta".into());
    }
    // CalDavClient's object id need not be the DAV href.
    todo.id = old.id.clone();
    let role = record.matter.kind;
    let read = ListedTodos {
        todos: BTreeMap::from([(todo.uid.clone(), todo.clone())]),
        duplicates: Default::default(),
        complete: false,
    };
    let history = History::read(
        &lock,
        &read,
        &BTreeMap::from([(todo.calendar.clone(), role)]),
        &[],
        false,
    )
    .map_err(fail)?;
    let completed = record.matter.state == State::Open
        && todo.status.as_deref() == Some("COMPLETED")
        && history.closure_receipt(&todo).is_none();
    observe(&mut record, todo, role, &history, &mut vec![]);
    store
        .publish_matter_census(std::slice::from_ref(&record), &calendars)
        .map_err(fail)?;
    Ok(if completed {
        record.matter.mails.into_iter().map(|m| m.key).collect()
    } else {
        vec![]
    })
}
