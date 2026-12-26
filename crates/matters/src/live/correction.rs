use super::*;

/// Correct one matter receipt by id without unwinding unrelated items in its set.
pub fn correct_single(
    backend: &dyn CalendarBackend,
    store: &dyn Store,
    action: &str,
    waiting: &str,
    groups: &ListGroups,
    correction_set: &str,
    receipt_id: i64,
) -> Result<()> {
    let mut session = Session::census(
        backend,
        store,
        crate::live::ListScope {
            action,
            waiting,
            groups,
        },
        correction_set,
        true,
        false,
    )?;
    let receipt = store
        .calendar_change(receipt_id)
        .map_err(fail)?
        .ok_or("missing matter receipt")?;
    if receipt.undone_by.is_some() {
        return Ok(());
    }
    let Some(CalendarUndo::Matter { uid, .. }) = &receipt.undo else {
        return Err("receipt is not a reversible matter change".into());
    };
    let uid = uid.clone();
    session.correct(&uid, &[receipt])
}

/// Correct consecutive matter actions at this point in an ordered undo walk.
/// Linked calendar writes belong to their metadata receipt. An unrelated row is a barrier.
pub fn correct_run(
    backend: &dyn CalendarBackend,
    store: &dyn Store,
    action: &str,
    waiting: &str,
    groups: &ListGroups,
    correction_set: &str,
    remaining: &[stagecoach_types::ChangeRecord],
) -> Result<()> {
    use stagecoach_types::ChangeRecord;
    let mut session = Session::census(
        backend,
        store,
        crate::live::ListScope {
            action,
            waiting,
            groups,
        },
        correction_set,
        true,
        false,
    )?;
    let mut remaining = remaining;
    let mut corrected = std::collections::HashSet::new();
    while let Some(ChangeRecord::Calendar(first)) = remaining.first() {
        let Some(CalendarUndo::Matter { uid, .. }) = &first.undo else {
            break;
        };
        // A non-adjacent repeat needs a fresh census after its previous correction.
        if !corrected.insert(uid) {
            break;
        }
        let mut receipts = Vec::new();
        while let Some(ChangeRecord::Calendar(entry)) = remaining.first() {
            if entry.set_id != first.set_id {
                break;
            }
            let receipt = store
                .calendar_change(entry.id)
                .map_err(fail)?
                .ok_or("missing matter receipt")?;
            let Some(CalendarUndo::Matter {
                uid: owner, steps, ..
            }) = &receipt.undo
            else {
                break;
            };
            if owner != uid || receipt.undone_by.is_some() {
                break;
            }
            // Consume a receipt only when all its steps immediately follow it in reverse order.
            let linked = steps;
            let contiguous = remaining.get(1..1 + linked.len()).is_some_and(|rows| {
                rows.iter().zip(linked.iter().rev()).all(|(row, id)| {
                    matches!(row, ChangeRecord::Calendar(c) if c.set_id == first.set_id && c.id == *id)
                })
            });
            if !contiguous {
                if receipts.is_empty() {
                    return Err("another change intervened between the to-do write and its matter receipt; review the set".into());
                }
                break;
            }
            let consumed = 1 + linked.len();
            receipts.push(receipt);
            remaining = &remaining[consumed..];
        }
        if receipts.is_empty() {
            break;
        }
        receipts.reverse();
        session.correct(uid, &receipts)?;
    }
    Ok(())
}

impl Session<'_> {
    fn correct(&mut self, uid: &str, rows: &[CalendarChange]) -> Result<()> {
        if rows.iter().any(|r| !self.roles.contains_key(&r.calendar)) {
            return Err("matter set contains a to-do outside the configured lists".into());
        }
        let first = &rows[0];
        let Some(CalendarUndo::Matter { previous, .. }) = &first.undo else {
            unreachable!()
        };
        let Some(CalendarUndo::Matter { version, .. }) = &rows.last().unwrap().undo else {
            unreachable!()
        };
        let current = self
            .records
            .get(uid)
            .cloned()
            .ok_or("matter binding is missing")?;
        let mut previous: Option<Record> = previous
            .as_deref()
            .map(serde_json::from_str)
            .transpose()
            .map_err(fail)?;
        let restoring_absence = previous.as_ref().is_some_and(|r| r.asks_about_deletion());
        let missing = restoring_absence
            && self.absent.contains(uid)
            && current.matter.state == State::Cancelled;
        if current.cache.version != *version
            || !self.in_scope(&current)
            || (self.unresolved.contains(uid) && !missing)
            || !self.census_complete
        {
            return Err(
                "the to-do changed or its location is unresolved; refresh the lists".into(),
            );
        }

        let steps = calendar_steps(rows, &*self.store)?;
        let live = current
            .cache
            .todo
            .as_ref()
            .ok_or("missing to-do snapshot")?;
        // A cancelled source can have been reopened or moved on the phone too.
        let mut expected = BTreeMap::new();
        for step in &steps {
            let after = history::applied(step).ok_or("calendar change is unverified")?;
            expected.insert(&after.uid, after);
        }
        for after in expected.values() {
            // Restoring a later set may have moved the active binding to a fresh UID.
            // Its version still identifies this state. Only retired copies need an extra check.
            if after.uid == live.uid || after.status.as_deref() != Some("CANCELLED") {
                continue;
            }
            let found = self.unlinked.get(&after.uid);
            if self.duplicates.contains(&after.uid)
                || !found.is_some_and(|e| {
                    e.calendar == after.calendar
                        && e.revision == after.revision
                        && e.status == after.status
                })
            {
                return Err("a previous to-do copy changed; inspect the calendars".into());
            }
        }
        let mut settled: Vec<_> = rows
            .iter()
            .skip(1)
            .map(|r| r.id)
            .chain(steps.iter().map(|c| c.id))
            .collect();
        let mut observed = current.cache.todo.clone();
        if !steps.is_empty() {
            let before = previous
                .as_ref()
                .and_then(|r| r.cache.todo.as_ref())
                .or_else(|| {
                    // Adopting an existing card to-do may transfer it before its first metadata row.
                    let step = steps.first()?;
                    if step.transfer_matter.is_some() {
                        steps
                            .iter()
                            .find_map(|c| c.before.as_ref().map(|s| &s.event))
                    } else {
                        step.before.as_ref().map(|s| &s.event)
                    }
                });
            if restoring_absence {
                let old = before.ok_or("missing deleted occurrence")?;
                let (outside, complete) = self.outside.get_or_insert_with(|| {
                    outside_locations(self.backend, &self.calendars, &self.roles)
                });
                if !*complete
                    || outside.contains_key(&old.uid)
                    || self.unlinked.contains_key(&old.uid)
                {
                    return Err("deleted occurrence may have returned; refresh the lists".into());
                }
            }
            let mut wanted = live.clone();
            if let Some(target) = before.filter(|_| !restoring_absence) {
                if !self.roles.contains_key(&target.calendar)
                    || previous.as_ref().is_some_and(|old| {
                        self.roles.get(&target.calendar) != Some(&old.matter.kind)
                    })
                {
                    return Err("original list is outside the configured groups".into());
                }
                wanted.calendar = target.calendar.clone();
                wanted.title = target.title.clone();
                wanted.description = target.description.clone();
                wanted.due = target.due.clone();
                wanted.status = target.status.clone();
                wanted.completed = target.completed.clone();
            } else {
                wanted.status = Some("CANCELLED".into());
                wanted.completed = None;
            }
            // Before its first adoption the card's create receipt was the parent binding.
            // A return transfer changes the UID, so materialize that binding without the undone mail.
            if previous.is_none() && wanted.calendar != live.calendar {
                let parent = before.ok_or("missing original card to-do")?;
                let receipt = self
                    .verified_create(&parent.uid)
                    .ok_or("missing verified parent create; inspect the calendars")?;
                previous = Some(self.parent_record(parent, receipt)?);
            }
            let mut corrected = current.clone();
            corrected.cache.todo = Some(proposed_update(live, wanted, false)?);
            settled.extend(
                self.apply_edit(&mut corrected, Some(live.clone()))
                    .map_err(fail)?,
            );
            observed = corrected.cache.todo.clone();
            if let Some(old) = previous.as_mut().filter(|_| !restoring_absence) {
                old.cache.todo = corrected.cache.todo;
                old.cache.source = corrected.cache.source;
            }
        } else if let Some(old) = &mut previous {
            old.cache.todo = current.cache.todo.clone();
            old.cache.source = current.cache.source.clone();
        }
        if let Some(old) = &mut previous {
            // Undo restores the phone step. The same mailbox absence must not
            // cancel it again before a linked message reappears.
            old.cache.mail_absent = current.cache.mail_absent;
            old.mem_pointer = current.mem_pointer;
            old.cache.mem_space = current.cache.mem_space;
            old.cache
                .outcomes
                .retain(|o| current.cache.outcomes.iter().any(|n| n.id == o.id));
            if let Some(q) = &mut old.question {
                q.prompt.id = id();
            }
        }
        let mut correction = first.clone();
        correction.calendar = observed
            .as_ref()
            .map(|e| e.calendar.clone())
            .unwrap_or(current.calendar);
        correction.mutation = Some(CalendarMutation::Applied {
            object_id: uid.to_owned(),
            event: observed,
        });
        correction.id = 0;
        correction.operation = "undo_matter".into();
        correction.set_id = Some(self.set.clone());
        correction.undo = None;
        correction.reverses = Some(first.id);
        self.store
            .commit_matter_changes(uid, previous.as_ref(), &correction, &settled)
            .map_err(fail)?;
        Ok(())
    }
}

fn calendar_steps(rows: &[CalendarChange], store: &dyn Store) -> Result<Vec<CalendarChange>> {
    let mut step_ids = Vec::new();
    for row in rows {
        if let Some(CalendarUndo::Matter { steps: ids, .. }) = &row.undo {
            step_ids.extend_from_slice(ids);
        }
    }
    let by_id: std::collections::HashMap<i64, CalendarChange> = store
        .calendar_changes_by_ids(&step_ids)
        .map_err(fail)?
        .into_iter()
        .map(|c| (c.id, c))
        .collect();
    let mut prior_version = None;
    let mut steps = Vec::new();
    for row in rows {
        let Some(CalendarUndo::Matter {
            version,
            previous,
            steps: ids,
            ..
        }) = &row.undo
        else {
            return Err("missing matter step history; inspect the calendar".into());
        };
        if let Some(expected) = prior_version {
            let snapshot: Record = serde_json::from_str(
                previous
                    .as_deref()
                    .ok_or("missing intermediate matter snapshot")?,
            )
            .map_err(fail)?;
            if &snapshot.cache.version != expected {
                return Err(
                    "another change intervened in this matter set; review its history".into(),
                );
            }
        }
        prior_version = Some(version);
        for id in ids {
            steps.push(by_id.get(id).cloned().ok_or("missing calendar step")?);
        }
    }
    Ok(steps)
}
