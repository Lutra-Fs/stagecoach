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

pub(super) struct FolderSnapshot {
    /// Keep only requested keys. None denotes conflicting identities for a key.
    pub(super) wanted: HashMap<MailKey, Option<Envelope>>,
    pub(super) present: HashSet<MailKey>,
}

pub(super) fn snapshot(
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

pub(super) fn classify_state(
    source: Option<&Option<Envelope>>,
    destination: Option<&Option<Envelope>>,
) -> MoveState {
    match (source, destination) {
        (None, Some(Some(_))) => MoveState::Executed,
        (Some(Some(_)), None) => MoveState::Rejected,
        _ => MoveState::Unverified,
    }
}

enum StopRejection {
    Missing(i64),
    Record {
        key: MailKey,
        from: String,
        to: String,
        reason: String,
    },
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
                let state = classify_state(post_source.wanted.get(key), post_dest.wanted.get(key));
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

    /// Reverse an ordered slice of move IDs under one operation lock using shared
    /// folder-level snapshots and batched `move_mails` calls. Stops collecting at the
    /// first invalid or preflight-failing move so later moves remain untouched.
    pub fn undo_batch(&self, move_ids: &[i64], via: &str) -> Result<Vec<MoveOutcome>, MoveError> {
        let guard = OpLockGuard::acquire(self.store)?;
        Self::require_reconciled(&guard)?;
        if move_ids.is_empty() {
            return Ok(Vec::new());
        }
        let open_intents = guard.open_intents()?;
        let mut candidates = Vec::new();
        let mut seen_keys = HashSet::new();
        let mut stop_rejection: Option<StopRejection> = None;

        for &move_id in move_ids {
            let Some(original) = guard.get_move(move_id)? else {
                stop_rejection = Some(StopRejection::Missing(move_id));
                break;
            };
            if original.state != MoveState::Executed
                || original.undone_by.is_some()
                || open_intents.iter().any(|m| m.reverses == Some(move_id))
            {
                stop_rejection = Some(StopRejection::Record {
                    key: original.key,
                    from: original.to,
                    to: original.from,
                    reason: "only an executed move that has not been undone can be undone".into(),
                });
                break;
            }
            if !seen_keys.insert(original.key.clone()) {
                return Err(BackendError::Other("duplicate move request".into()).into());
            }
            if !self.allowed.contains(&original.to) || !self.allowed.contains(&original.from) {
                stop_rejection = Some(StopRejection::Record {
                    key: original.key,
                    from: original.to,
                    to: original.from,
                    reason: "folder is not allowed; configure it before moving mail".into(),
                });
                break;
            }
            if original.to == original.from {
                stop_rejection = Some(StopRejection::Record {
                    key: original.key,
                    from: original.to,
                    to: original.from,
                    reason: "source and destination are the same".into(),
                });
                break;
            }
            candidates.push(original);
        }

        let mut ready = Vec::new();
        if !candidates.is_empty() {
            let wanted: HashSet<&MailKey> = candidates.iter().map(|m| &m.key).collect();
            let mut pre_snapshots: HashMap<String, FolderSnapshot> = HashMap::new();
            for candidate in &candidates {
                for folder in [&candidate.to, &candidate.from] {
                    if !pre_snapshots.contains_key(folder) {
                        pre_snapshots.insert(folder.clone(), snapshot(self.mail, folder, &wanted)?);
                    }
                }
            }
            for original in candidates {
                let rev_from = &original.to;
                let rev_to = &original.from;
                let source = &pre_snapshots[rev_from];
                let destination = &pre_snapshots[rev_to];
                let reason = match source.wanted.get(&original.key) {
                    None => "mail is absent from the planned source; refresh the plan",
                    Some(None) => {
                        "multiple messages have this MailKey; inspect duplicates before moving"
                    }
                    Some(Some(e)) if e.at.folder != *rev_from || e.at.id.is_empty() => {
                        "mail location changed during authorization; refresh the plan"
                    }
                    Some(Some(e)) if rev_from.eq_ignore_ascii_case(INBOX) && e.flagged => {
                        "flagged mail must stay in Inbox"
                    }
                    Some(Some(_)) if destination.wanted.contains_key(&original.key) => {
                        "mail key already exists in destination; resolve the duplicate first"
                    }
                    Some(Some(e)) => {
                        let backend_id = e.at.id.clone();
                        ready.push((original, backend_id));
                        continue;
                    }
                };
                stop_rejection = Some(StopRejection::Record {
                    key: original.key,
                    from: original.to,
                    to: original.from,
                    reason: reason.into(),
                });
                break;
            }
        }

        let mut outcomes = Vec::with_capacity(ready.len() + usize::from(stop_rejection.is_some()));
        if !ready.is_empty() {
            // Persist the person's request before the reverse move, so a crash or backend
            // refusal cannot expose returned inbox mail to another automatic tidy-up.
            let hands_off_at = now();
            for (original, _) in &ready {
                if original.from == INBOX {
                    guard.set_hands_off(&original.key, hands_off_at)?;
                }
            }

            let mut intents = Vec::with_capacity(ready.len());
            let mut pair_order: Vec<(String, String)> = Vec::new();
            let mut pair_ids: HashMap<(String, String), Vec<String>> = HashMap::new();
            for (original, backend_id) in ready {
                let intent = MoveIntent {
                    key: &original.key,
                    from: &original.to,
                    to: &original.from,
                    via,
                    at: now(),
                    set_id: self.set_id,
                    label: self.label,
                };
                let id = guard.begin_move(intent, Some(original.id))?;
                let pair = (original.to.clone(), original.from.clone());
                pair_ids
                    .entry(pair.clone())
                    .or_insert_with(|| {
                        pair_order.push(pair);
                        Vec::new()
                    })
                    .push(backend_id);
                intents.push((original, id));
            }

            let mut pair_reasons: HashMap<(String, String), Option<String>> = HashMap::new();
            for pair in &pair_order {
                let ids = &pair_ids[pair];
                let reason = match self.mail.move_mails(&pair.0, ids, &pair.1) {
                    Err(e @ BackendError::Service(_)) => return Err(e.into()),
                    result => result.err().map(|e| e.to_string()),
                };
                pair_reasons.insert(pair.clone(), reason);
            }

            let ready_keys: HashSet<&MailKey> = intents.iter().map(|(o, _)| &o.key).collect();
            let mut post_snapshots: HashMap<String, FolderSnapshot> = HashMap::new();
            for pair in &pair_order {
                for folder in [&pair.0, &pair.1] {
                    if !post_snapshots.contains_key(folder) {
                        post_snapshots
                            .insert(folder.clone(), snapshot(self.mail, folder, &ready_keys)?);
                    }
                }
            }

            for (original, id) in intents {
                let pair = (original.to.clone(), original.from.clone());
                let post_source = &post_snapshots[&pair.0];
                let post_dest = &post_snapshots[&pair.1];
                let state = classify_state(
                    post_source.wanted.get(&original.key),
                    post_dest.wanted.get(&original.key),
                );
                guard.finish_move(id, state)?;
                let reason = pair_reasons
                    .get(&pair)
                    .and_then(Option::as_ref)
                    .cloned()
                    .or_else(|| match state {
                        MoveState::Rejected => {
                            Some("mail remains in source; refresh the plan before retrying".into())
                        }
                        MoveState::Unverified => {
                            Some("mail is in both folders or neither; inspect the mailbox".into())
                        }
                        _ => None,
                    });
                outcomes.push(MoveOutcome {
                    move_id: Some(id),
                    state,
                    reason,
                });
            }
        }

        if outcomes.iter().all(|o| o.state == MoveState::Executed) {
            if let Some(rejection) = stop_rejection {
                let outcome = match rejection {
                    StopRejection::Missing(move_id) => MoveOutcome {
                        move_id: None,
                        state: MoveState::Rejected,
                        reason: Some(format!("move {move_id} does not exist")),
                    },
                    StopRejection::Record {
                        key,
                        from,
                        to,
                        reason,
                    } => self.reject(&guard, &key, &from, &to, via, &reason)?,
                };
                outcomes.push(outcome);
            }
        }

        Ok(outcomes)
    }
}
