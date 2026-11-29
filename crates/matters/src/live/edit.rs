use super::*;

type WriteResult<T> = std::result::Result<T, CalendarError>;

impl Session<'_> {
    pub(super) fn apply_edit(
        &mut self,
        record: &mut Record,
        before: Option<Event>,
    ) -> WriteResult<Vec<i64>> {
        let wanted = record
            .cache
            .todo
            .clone()
            .ok_or_else(|| CalendarError::Other("missing proposed to-do".into()))?;
        let transfer = before
            .as_ref()
            .is_some_and(|e| e.calendar != wanted.calendar);
        let origin = if before.is_none() && !self.records.contains_key(&record.matter.uid) {
            record.matter.mails.first().map(|mail| MatterOrigin {
                mail: mail.key.clone(),
                keys: record.matter.keys.clone(),
            })
        } else {
            None
        };
        if transfer {
            self.unresolved.insert(record.matter.uid.clone());
        }
        let (steps, event) = writes::matter::edit(
            self.backend,
            &self.store,
            &self.set,
            &record.matter.uid,
            before.as_ref(),
            wanted,
            origin,
        )?;
        record.cache.source = event.source.clone();
        record.cache.todo = Some(event);
        if transfer {
            self.unresolved.remove(&record.matter.uid);
        }
        Ok(steps)
    }
}
