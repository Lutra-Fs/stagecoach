use super::*;
use std::collections::HashMap;

/// Keep only requested keys. None denotes conflicting identities for a key.
fn snapshot(
    mail: &dyn MailBackend,
    folder: &str,
    keys: &HashSet<&MailKey>,
) -> Result<HashMap<MailKey, Option<Envelope>>, BackendError> {
    let mut rows = HashMap::new();
    for e in mail.list(folder, usize::MAX)? {
        if keys.contains(&e.key) {
            rows.entry(e.key.clone())
                .and_modify(|prior: &mut Option<Envelope>| {
                    if prior.as_ref() != Some(&e) {
                        *prior = None;
                    }
                })
                .or_insert(Some(e));
        }
    }
    Ok(rows)
}

impl Mover<'_> {
    /// Authorize against a fresh snapshot under the operation lock. Journal every
    /// authorized intent before submitting IDs; never retry the submitted command.
    pub fn move_batch(
        &self,
        keys: &[MailKey],
        from: &str,
        to: &str,
        via: &str,
        mut authorize: impl FnMut(&Envelope) -> Result<(), MoveError>,
    ) -> Result<Vec<MoveOutcome>, MoveError> {
        let guard = OpLockGuard::acquire(self.store)?;
        Self::require_reconciled(&guard)?;
        let wanted: HashSet<_> = keys.iter().collect();
        if wanted.len() != keys.len() || keys.len() > SET_CAPACITY {
            return Err(
                BackendError::Other("invalid batch size or duplicate move request".into()).into(),
            );
        }
        if !self.allowed.contains(from) || !self.allowed.contains(to) || from == to {
            return keys
                .iter()
                .map(|key| self.reject(&guard, key, from, to, via, "invalid move folders"))
                .collect();
        }
        let source = snapshot(self.mail, from, &wanted)?;
        let destination = snapshot(self.mail, to, &wanted)?;
        let mut outcomes = HashMap::new();
        let mut ready = Vec::new();
        for key in keys {
            let reason = match source.get(key).and_then(Option::as_ref) {
                None => "mail missing or duplicated; rerun sync".into(),
                Some(e) if e.at.folder != from || e.at.id.is_empty() => {
                    "invalid source identity".into()
                }
                Some(e) if from == INBOX && e.flagged => "flagged mail must stay in Inbox".into(),
                Some(_) if destination.contains_key(key) => {
                    "mail key already exists in destination".into()
                }
                Some(e) => match authorize(e) {
                    Ok(()) => {
                        ready.push((key, e.at.id.clone()));
                        continue;
                    }
                    Err(MoveError::Backend(
                        error @ (BackendError::Other(_)
                        | BackendError::NotFound(_)
                        | BackendError::Unreadable(_)),
                    )) => error.to_string(),
                    Err(error) => return Err(error),
                },
            };
            outcomes.insert(key, self.reject(&guard, key, from, to, via, &reason)?);
        }
        if !ready.is_empty() {
            let mut intents = Vec::new();
            let mut ids = Vec::new();
            for (key, id) in ready {
                let intent = MoveIntent {
                    key,
                    from,
                    to,
                    via,
                    at: now(),
                    set_id: self.set_id,
                    label: self.label,
                };
                intents.push((key, guard.begin_move(intent, None)?));
                ids.push(id);
            }
            let reason = match self.mail.move_mails(from, &ids, to) {
                Err(e @ BackendError::Service(_)) => return Err(e.into()),
                result => result.err().map(|e| e.to_string()),
            };
            let source = snapshot(self.mail, from, &wanted)?;
            let dest = snapshot(self.mail, to, &wanted)?;
            for (key, id) in intents {
                let state = match (source.get(key), dest.get(key)) {
                    (None, Some(Some(_))) => MoveState::Executed,
                    (Some(Some(_)), None) => MoveState::Rejected,
                    _ => MoveState::Unverified,
                };
                guard.finish_move(id, state)?;
                outcomes.insert(
                    key,
                    MoveOutcome {
                        move_id: Some(id),
                        state,
                        reason: reason.clone(),
                    },
                );
            }
        }
        Ok(keys
            .iter()
            .map(|key| outcomes.remove(key).expect("each key was journaled"))
            .collect())
    }
}
