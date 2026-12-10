use super::*;

impl Session<'_> {
    pub fn reconcile_mail_locations(
        &mut self,
        mut locate: impl FnMut(&stagecoach_types::MailKey) -> Result<Option<String>>,
    ) -> Result<()> {
        let candidates: Vec<_> = self
            .records
            .values()
            .filter(|r| {
                r.matter.state == State::Open
                    && self.in_scope(r)
                    && !self.unresolved.contains(&r.matter.uid)
                    && !r.matter.mails.is_empty()
            })
            .map(|r| r.matter.uid.clone())
            .collect();
        'matter: for uid in candidates {
            let mut record = self.records[&uid].clone();
            let mut present = false;
            let mut changed = false;
            for linked in &record.matter.mails {
                let cached = record
                    .cache
                    .mails
                    .iter_mut()
                    .find(|m| m.key == linked.key.0);
                let folder = match locate(&linked.key) {
                    Ok(folder) => folder,
                    Err(error) => {
                        self.plan.push(format!(
                            "Defer matter {uid}: mailbox lookup failed: {error}"
                        ));
                        continue 'matter;
                    }
                };
                present |= folder.is_some();
                if let Some(cached) = cached {
                    if cached.folder != folder {
                        cached.folder = folder;
                        changed = true;
                    }
                    if let Some(last) =
                        self.store.matter_mail_location(&linked.key).map_err(fail)?
                    {
                        changed |= record
                            .cache
                            .observed_moves
                            .insert(cached.key.clone(), last.id)
                            != Some(last.id);
                    }
                }
            }
            if present {
                changed |= record.cache.mail_absent;
                record.cache.mail_absent = false;
                if changed {
                    if !self.dry {
                        self.store
                            .publish_matter_census(
                                std::slice::from_ref(&record),
                                &self.roles.keys().cloned().collect(),
                            )
                            .map_err(fail)?;
                    }
                    self.records.insert(uid.clone(), record);
                    self.plan
                        .push(format!("Refresh linked mail folders for {uid}"));
                }
                continue;
            }
            if record.cache.mail_absent {
                continue;
            }
            record.cache.mail_absent = true;
            let Some(todo) = &mut record.cache.todo else {
                continue;
            };
            let edit = CalendarEdit::Change(todo.clone());
            todo.status = Some("CANCELLED".into());
            todo.completed = None;
            record.matter.state = State::Cancelled;
            record.question = None;
            if self.writes + edit.cost(&record) > self.limit {
                self.plan.push(format!(
                    "Defer mailbox reconciliation for {uid} until the next change set"
                ));
                continue;
            }
            self.journal(record, edit).map_err(fail)?;
            self.plan.push(format!(
                "Cancel matter {uid}: all linked mail is absent from monitored folders"
            ));
        }
        Ok(())
    }
}
