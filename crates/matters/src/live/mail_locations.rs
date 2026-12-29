use super::*;

/// A filing outside the configured destinations is still a live link. Failure
/// to enumerate or search any folder defers cancellation.
pub fn other_folder(
    mail: &dyn MailBackend,
    key: &MailKey,
    checked: &[&str],
) -> Result<Option<stagecoach_types::Location>> {
    for folder in mail.folders().map_err(fail)? {
        if !mail.is_trash(&folder) && !checked.contains(&folder.as_str()) {
            if let Some(at) = mail.find(&folder, key).map_err(fail)? {
                return Ok(Some(at));
            }
        }
    }
    Ok(None)
}

impl Session<'_> {
    pub fn reconcile_mail_locations(
        &mut self,
        mut locate: impl FnMut(&stagecoach_types::MailKey) -> Result<Option<String>>,
    ) -> Result<()> {
        self.reconcile_locations(None, &mut locate)
    }
    pub fn reconcile_mail_locations_for(
        &mut self,
        key: &MailKey,
        mut locate: impl FnMut(&MailKey) -> Result<Option<String>>,
    ) -> Result<()> {
        self.reconcile_locations(Some(key), &mut locate)
    }
    fn reconcile_locations(
        &mut self,
        key: Option<&MailKey>,
        locate: &mut impl FnMut(&MailKey) -> Result<Option<String>>,
    ) -> Result<()> {
        let candidates: Vec<_> = self
            .records
            .values()
            .filter(|r| {
                key.is_none_or(|k| r.matter.mails.iter().any(|m| &m.key == k))
                    && r.matter.state == State::Open
                    && self.in_scope(r)
                    && !self.unresolved.contains(&r.matter.uid)
                    && !r.matter.mails.is_empty()
            })
            .map(|r| r.matter.uid.clone())
            .collect();
        if candidates.is_empty() {
            return Ok(());
        }
        let linked_keys: Vec<MailKey> = candidates
            .iter()
            .flat_map(|uid| self.records[uid].matter.mails.iter().map(|m| m.key.clone()))
            .collect();
        let mail_locations = self
            .store
            .matter_mail_locations(&linked_keys)
            .map_err(fail)?;
        let mut changed_present = Vec::new();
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
                    Err(error) if key.is_some() => return Err(error),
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
                    if let Some(last) = mail_locations.get(&linked.key) {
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
                    changed_present.push((uid, record));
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
            self.journal(record, edit).map_err(fail)?;
            self.plan.push(format!(
                "Cancel matter {uid}: all linked mail is absent outside Trash"
            ));
        }
        if !changed_present.is_empty() {
            if !self.dry {
                let records: Vec<Record> = changed_present.iter().map(|(_, r)| r.clone()).collect();
                let calendars: BTreeSet<String> = self.roles.keys().cloned().collect();
                self.store
                    .publish_matter_census(&records, &calendars)
                    .map_err(fail)?;
            }
            for (uid, record) in changed_present {
                self.store_record(record);
                self.plan
                    .push(format!("Refresh linked mail folders for {uid}"));
            }
        }
        Ok(())
    }
}
