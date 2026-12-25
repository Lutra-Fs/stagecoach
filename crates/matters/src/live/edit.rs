use super::*;
use stagecoach_journal::calendar::{execute_locked, Write, WriteIntent};

type WriteResult<T> = std::result::Result<T, CalendarError>;

impl Session<'_> {
    pub(super) fn apply_edit(
        &mut self,
        record: &mut Record,
        before: Option<Event>,
    ) -> WriteResult<Vec<i64>> {
        let mut wanted = record
            .cache
            .todo
            .clone()
            .ok_or_else(|| CalendarError::Other("missing proposed to-do".into()))?;
        wanted.description = Some(
            stagecoach_types::matter::reference::attach(
                wanted.description.as_deref(),
                &record.matter.uid,
            )
            .map_err(|e| CalendarError::Other(e.into()))?,
        );
        if wanted.source.is_some() {
            wanted.source = Some(stagecoach_calendula::source::render(
                &wanted,
                wanted.source.as_deref(),
            )?);
        }
        let transfer = before.as_ref().filter(|e| e.calendar != wanted.calendar);
        let origin = if before.is_none() && !self.records.contains_key(&record.matter.uid) {
            record.matter.mails.first().map(|mail| MatterOrigin {
                mail: mail.key.clone(),
                keys: record.matter.keys.clone(),
            })
        } else {
            None
        };
        if transfer.is_some() {
            self.unresolved.insert(record.matter.uid.clone());
        }
        let mut steps = Vec::new();
        let update = |event: Event, old: &Event| -> WriteResult<Write> {
            Ok(Write::Update {
                event,
                revision: old
                    .revision
                    .clone()
                    .ok_or_else(|| CalendarError::Other("missing to-do revision".into()))?,
            })
        };
        if let Some(old) = transfer {
            if self.backend.get_object(&old.calendar, &old.id)?.revision != old.revision {
                return Err(CalendarError::Conflict(
                    "source to-do changed; refresh both lists".into(),
                ));
            }
        }
        let write = match before.as_ref() {
            Some(old) if transfer.is_none() => update(wanted, old)?,
            _ if wanted.source.is_some() => Write::CopyTodo(wanted),
            _ => Write::Create(wanted),
        };
        let owner = transfer.map(|_| record.matter.uid.as_str());
        let submit = |write, origin| {
            let receipt = execute_locked(
                self.backend,
                &self.store,
                write,
                WriteIntent::Matter {
                    set_id: &self.set,
                    transfer: owner,
                    origin,
                },
            )?;
            match receipt.mutation {
                Some(CalendarMutation::Applied {
                    event: Some(mut event),
                    ..
                }) => {
                    event.source = receipt.proposed.map(|s| s.source);
                    Ok((receipt.id, event))
                }
                _ => Err(receipt.unverified_error()),
            }
        };
        let (receipt, event) = submit(write, origin)?;
        steps.push(receipt);
        if let Some(old) = transfer {
            let mut cancelled = old.clone();
            cancelled.status = Some("CANCELLED".into());
            cancelled.completed = None;
            steps.push(submit(update(cancelled, old)?, None)?.0);
        }
        record.cache.source = event.source.clone();
        record.cache.todo = Some(event);
        if transfer.is_some() {
            self.unresolved.remove(&record.matter.uid);
        }
        Ok(steps)
    }
}

pub(super) fn record_matter_locked(
    store: &OpLockGuard<'_>,
    set: &str,
    record: &Record,
    previous: Option<&Record>,
    steps: Vec<i64>,
) -> WriteResult<CalendarChange> {
    let uid = &record.matter.uid;
    let previous = previous
        .map(serde_json::to_string)
        .transpose()
        .map_err(|_| CalendarError::Other("invalid matter snapshot".into()))?;
    let change = CalendarChange {
        matter_edit: false,
        matter_origin: None,
        transfer_matter: None,
        restore_origin: None,
        at: None,
        id: 0,
        set_id: Some(set.into()),
        calendar: record.calendar.clone(),
        operation: "matter".into(),
        before: None,
        proposed: None,
        mutation: Some(CalendarMutation::Applied {
            object_id: uid.clone(),
            event: record.cache.todo.clone(),
        }),
        undo: Some(CalendarUndo::Matter {
            uid: uid.clone(),
            version: record.cache.version.clone(),
            steps,
            previous,
        }),
        rejected: false,
        undone_by: None,
        reverses: None,
    };
    store
        .commit_matter(uid, Some(record), &change)
        .map_err(Into::into)
}
