use super::*;
use std::collections::HashMap;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BatchOutcome {
    pub outcomes: Vec<MoveOutcome>,
    /// All keys present in `from` from the final folder snapshot, when `from` was scanned.
    pub source_keys: Option<HashSet<MailKey>>,
    /// All keys present in `to` from the final folder snapshot, when `to` was scanned.
    pub destination_keys: Option<HashSet<MailKey>>,
}

struct FolderSnapshot {
    /// Keep only requested keys. None denotes conflicting identities for a key.
    wanted: HashMap<MailKey, Option<Envelope>>,
    present: HashSet<MailKey>,
}

fn snapshot(
    mail: &dyn MailBackend,
    folder: &str,
    keys: &HashSet<&MailKey>,
) -> Result<FolderSnapshot, BackendError> {
    let mut wanted = HashMap::new();
    let mut present = HashSet::new();
    for e in mail.list(folder, usize::MAX)? {
        if keys.contains(&e.key) {
            wanted
                .entry(e.key.clone())
                .and_modify(|prior: &mut Option<Envelope>| {
                    if prior.as_ref() != Some(&e) {
                        *prior = None;
                    }
                })
                .or_insert(Some(e.clone()));
        }
        present.insert(e.key);
    }
    Ok(FolderSnapshot { wanted, present })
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
        authorize: impl FnMut(&Envelope) -> Result<(), MoveError>,
    ) -> Result<Vec<MoveOutcome>, MoveError> {
        self.move_batch_labeled(keys, from, to, via, |_| None, authorize)
            .map(|batch| batch.outcomes)
    }

    /// Like [`Self::move_batch`], but derives an optional per-item journal label from the
    /// pre-move source snapshot (falling back to `self.label`) and returns the final folder
    /// key snapshots for receipt classification without extra scans.
    pub fn move_batch_labeled(
        &self,
        keys: &[MailKey],
        from: &str,
        to: &str,
        via: &str,
        mut label_for: impl FnMut(&Envelope) -> Option<String>,
        mut authorize: impl FnMut(&Envelope) -> Result<(), MoveError>,
    ) -> Result<BatchOutcome, MoveError> {
        let guard = OpLockGuard::acquire(self.store)?;
        Self::require_reconciled(&guard)?;
        let wanted: HashSet<_> = keys.iter().collect();
        if wanted.len() != keys.len() {
            return Err(BackendError::Other("duplicate move request".into()).into());
        }
        if !self.allowed.contains(from) || !self.allowed.contains(to) {
            let outcomes = keys
                .iter()
                .map(|key| {
                    self.reject(
                        &guard,
                        key,
                        from,
                        to,
                        via,
                        "folder is not allowed; configure it before moving mail",
                    )
                })
                .collect::<Result<Vec<_>, _>>()?;
            return Ok(BatchOutcome {
                outcomes,
                source_keys: None,
                destination_keys: None,
            });
        }
        if from == to {
            let outcomes = keys
                .iter()
                .map(|key| {
                    self.reject(
                        &guard,
                        key,
                        from,
                        to,
                        via,
                        "source and destination are the same",
                    )
                })
                .collect::<Result<Vec<_>, _>>()?;
            return Ok(BatchOutcome {
                outcomes,
                source_keys: None,
                destination_keys: None,
            });
        }
        let source = snapshot(self.mail, from, &wanted)?;
        let destination = snapshot(self.mail, to, &wanted)?;
        let mut outcomes = HashMap::new();
        let mut ready = Vec::new();
        for key in keys {
            let item_label = source
                .wanted
                .get(key)
                .and_then(Option::as_ref)
                .and_then(&mut label_for);
            let reason = match source.wanted.get(key) {
                None => "mail is absent from the planned source; refresh the plan".into(),
                Some(None) => {
                    "multiple messages have this MailKey; inspect duplicates before moving".into()
                }
                Some(Some(e)) if e.at.folder != from || e.at.id.is_empty() => {
                    "mail location changed during authorization; refresh the plan".into()
                }
                Some(Some(e)) if from.eq_ignore_ascii_case(INBOX) && e.flagged => {
                    "flagged mail must stay in Inbox".into()
                }
                Some(Some(_)) if destination.wanted.contains_key(key) => {
                    "mail key already exists in destination; resolve the duplicate first".into()
                }
                Some(Some(e)) => match authorize(e) {
                    Ok(()) => {
                        ready.push((key, e.at.id.clone(), item_label));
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
            outcomes.insert(
                key,
                Self::reject_intent(
                    &guard,
                    MoveIntent {
                        key,
                        from,
                        to,
                        via,
                        at: now(),
                        set_id: self.set_id,
                        label: item_label.as_deref().or(self.label),
                    },
                    &reason,
                )?,
            );
        }
        let (source_keys, destination_keys) = if !ready.is_empty() {
            let mut intents = Vec::new();
            let mut ids = Vec::new();
            for (key, id, item_label) in ready {
                let intent = MoveIntent {
                    key,
                    from,
                    to,
                    via,
                    at: now(),
                    set_id: self.set_id,
                    label: item_label.as_deref().or(self.label),
                };
                intents.push((key, guard.begin_move(intent, None)?));
                ids.push(id);
            }
            let reason = match self.mail.move_mails(from, &ids, to) {
                Err(e @ BackendError::Service(_)) => return Err(e.into()),
                result => result.err().map(|e| e.to_string()),
            };
            let post_source = snapshot(self.mail, from, &wanted)?;
            let post_dest = snapshot(self.mail, to, &wanted)?;
            for (key, id) in intents {
                let state = match (post_source.wanted.get(key), post_dest.wanted.get(key)) {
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
                        reason: reason.clone().or_else(|| match state {
                            MoveState::Rejected => Some(
                                "mail remains in source; refresh the plan before retrying".into(),
                            ),
                            MoveState::Unverified => Some(
                                "mail is in both folders or neither; inspect the mailbox".into(),
                            ),
                            _ => None,
                        }),
                    },
                );
            }
            (Some(post_source.present), Some(post_dest.present))
        } else {
            (Some(source.present), Some(destination.present))
        };
        Ok(BatchOutcome {
            outcomes: keys
                .iter()
                .map(|key| outcomes.remove(key).expect("each key was journaled"))
                .collect(),
            source_keys,
            destination_keys,
        })
    }
}
