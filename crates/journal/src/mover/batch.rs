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
        mark_hands_off: bool,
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
        if !self.folder_allowed(from) || !self.folder_allowed(to) {
            let at = now();
            let intents: Vec<_> = keys
                .iter()
                .map(|key| MoveIntent {
                    key,
                    from,
                    to,
                    via,
                    at,
                    set_id: self.set_id,
                    label: self.label,
                })
                .collect();
            let ids = guard.record_rejected_batch(&intents)?;
            let outcomes = ids
                .into_iter()
                .map(|id| MoveOutcome {
                    move_id: Some(id),
                    state: MoveState::Rejected,
                    reason: Some(NOT_ALLOWED.into()),
                })
                .collect();
            return Ok(BatchOutcome {
                outcomes,
                source_keys: None,
                destination_keys: None,
            });
        }
        if from == to {
            let at = now();
            let intents: Vec<_> = keys
                .iter()
                .map(|key| MoveIntent {
                    key,
                    from,
                    to,
                    via,
                    at,
                    set_id: self.set_id,
                    label: self.label,
                })
                .collect();
            let ids = guard.record_rejected_batch(&intents)?;
            let outcomes = ids
                .into_iter()
                .map(|id| MoveOutcome {
                    move_id: Some(id),
                    state: MoveState::Rejected,
                    reason: Some("source and destination are the same".into()),
                })
                .collect();
            return Ok(BatchOutcome {
                outcomes,
                source_keys: None,
                destination_keys: None,
            });
        }
        let source = snapshot(self.mail, from, &wanted)?;
        let destination = snapshot(self.mail, to, &wanted)?;
        let mut outcomes = HashMap::new();
        let mut rejected = Vec::new();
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
                Some(Some(e)) if from.eq_ignore_ascii_case(INBOX) && e.flagged && !self.flagged => {
                    FLAGGED.into()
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
            rejected.push((key, item_label, reason));
        }
        if !rejected.is_empty() {
            let at = now();
            let intents: Vec<_> = rejected
                .iter()
                .map(|(key, item_label, _)| MoveIntent {
                    key,
                    from,
                    to,
                    via,
                    at,
                    set_id: self.set_id,
                    label: item_label.as_deref().or(self.label),
                })
                .collect();
            let ids = guard.record_rejected_batch(&intents)?;
            for ((key, _, reason), id) in rejected.into_iter().zip(ids) {
                outcomes.insert(
                    key,
                    MoveOutcome {
                        move_id: Some(id),
                        state: MoveState::Rejected,
                        reason: Some(reason),
                    },
                );
            }
        }
        let (source_keys, destination_keys) = if !ready.is_empty() {
            let at = now();
            let batch_intents: Vec<_> = ready
                .iter()
                .map(|(key, _, item_label)| {
                    (
                        MoveIntent {
                            key,
                            from,
                            to,
                            via,
                            at,
                            set_id: self.set_id,
                            label: item_label.as_deref().or(self.label),
                        },
                        None,
                    )
                })
                .collect();
            let move_ids = guard.begin_moves(&batch_intents)?;
            let intents: Vec<_> = ready
                .iter()
                .zip(move_ids)
                .map(|((key, _, _), id)| (*key, id))
                .collect();
            let ids: Vec<_> = ready.into_iter().map(|(_, id, _)| id).collect();
            let reason = match self.mail.move_mails(from, &ids, to) {
                Err(e @ BackendError::Service(_)) => return Err(e.into()),
                result => result.err().map(|e| e.to_string()),
            };
            let post_source = snapshot(self.mail, from, &wanted)?;
            let post_dest = snapshot(self.mail, to, &wanted)?;
            let mut finishes = Vec::with_capacity(intents.len());
            let mut pending_outcomes = Vec::with_capacity(intents.len());
            for (key, id) in intents {
                let state = classify_state(post_source.wanted.get(key), post_dest.wanted.get(key));
                finishes.push((id, state));
                pending_outcomes.push((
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
                ));
            }
            guard.finish_moves(&finishes)?;
            for (key, outcome) in pending_outcomes {
                outcomes.insert(key, outcome);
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
    /// folder-level snapshots and batched `move_mails` calls. An invalid or preflight-failing
    /// move stops the walk after the runs before it; the remaining moves stay untouched.
    /// With [`Self::resilient_undo`], every independent move is reversed instead and each
    /// refusal is journaled in its place, so one outcome is returned per requested move, in
    /// request order. Contiguous `(from, to)` runs are processed sequentially. The folders of
    /// an executed move are never checked against the allowlist: they were real when it ran.
    pub fn undo_batch(&self, move_ids: &[i64], via: &str) -> Result<Vec<MoveOutcome>, MoveError> {
        let guard = OpLockGuard::acquire(self.store)?;
        Self::require_reconciled(&guard)?;
        if move_ids.is_empty() {
            return Ok(Vec::new());
        }
        let resilient = self.resilient_undo;
        // One slot per requested move in request order; a reversal fills its own slot.
        let mut settled: Vec<Option<MoveOutcome>> = vec![None; move_ids.len()];
        let mut candidates = Vec::new();
        let mut seen_keys = HashSet::new();
        let mut stop_rejection: Option<StopRejection> = None;
        let mut resilient_rejections: Vec<(usize, MoveRecord, &'static str, bool)> = Vec::new();

        for (at, &move_id) in move_ids.iter().enumerate() {
            let Some(original) = guard.get_move(move_id)? else {
                if !resilient {
                    stop_rejection = Some(StopRejection::Missing(move_id));
                    break;
                }
                settled[at] = Some(MoveOutcome {
                    move_id: None,
                    state: MoveState::Rejected,
                    reason: Some(format!("move {move_id} does not exist")),
                });
                continue;
            };
            let refusal = if original.state != MoveState::Executed || original.undone_by.is_some() {
                Some((
                    "only an executed move that has not been undone can be undone",
                    false,
                ))
            } else if original.to == original.from {
                Some((
                    "source and destination are the same",
                    original.from.eq_ignore_ascii_case(INBOX),
                ))
            } else {
                None
            };
            if let Some((reason, mark_hands_off)) = refusal {
                if !resilient {
                    stop_rejection = Some(StopRejection::Record {
                        key: original.key,
                        from: original.to,
                        to: original.from,
                        reason: reason.into(),
                        mark_hands_off,
                    });
                    break;
                }
                resilient_rejections.push((at, original, reason, mark_hands_off));
                continue;
            }
            if !seen_keys.insert(original.key.clone()) {
                return Err(BackendError::Other("duplicate move request".into()).into());
            }
            candidates.push((at, original));
        }

        let mut ready = Vec::new();
        if !candidates.is_empty() {
            let wanted: HashSet<&MailKey> = candidates.iter().map(|(_, m)| &m.key).collect();
            let mut pre_snapshots: HashMap<String, FolderSnapshot> = HashMap::new();
            for (_, candidate) in &candidates {
                for folder in [&candidate.to, &candidate.from] {
                    if !pre_snapshots.contains_key(folder) {
                        pre_snapshots.insert(folder.clone(), snapshot(self.mail, folder, &wanted)?);
                    }
                }
            }
            for (at, original) in candidates {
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
                    Some(Some(e))
                        if rev_from.eq_ignore_ascii_case(INBOX) && e.flagged && !self.flagged =>
                    {
                        FLAGGED
                    }
                    Some(Some(_)) if destination.wanted.contains_key(&original.key) => {
                        "mail key already exists in destination; resolve the duplicate first"
                    }
                    Some(Some(e)) => {
                        let backend_id = e.at.id.clone();
                        ready.push((at, original, backend_id));
                        continue;
                    }
                };
                // Returning to Inbox protects the mail even when the reversal is refused.
                let mark_hands_off = original.from.eq_ignore_ascii_case(INBOX);
                if !resilient {
                    stop_rejection = Some(StopRejection::Record {
                        key: original.key,
                        from: original.to,
                        to: original.from,
                        reason: reason.into(),
                        mark_hands_off,
                    });
                    break;
                }
                resilient_rejections.push((at, original, reason, mark_hands_off));
            }
        }

        if !resilient_rejections.is_empty() {
            let hands_off_at = now();
            let hands_off_keys: Vec<&MailKey> = resilient_rejections
                .iter()
                .filter(|(_, _, _, mark)| *mark)
                .map(|(_, original, _, _)| &original.key)
                .collect();
            guard.set_hands_off_batch(&hands_off_keys, hands_off_at)?;
            let reject_at = now();
            let intents: Vec<_> = resilient_rejections
                .iter()
                .map(|(_, original, _, _)| MoveIntent {
                    key: &original.key,
                    from: &original.to,
                    to: &original.from,
                    via,
                    at: reject_at,
                    set_id: self.set_id,
                    label: self.label,
                })
                .collect();
            let ids = guard.record_rejected_batch(&intents)?;
            for ((at, _, reason, _), id) in resilient_rejections.into_iter().zip(ids) {
                settled[at] = Some(MoveOutcome {
                    move_id: Some(id),
                    state: MoveState::Rejected,
                    reason: Some(reason.into()),
                });
            }
        }

        let mut start = 0;
        while start < ready.len() {
            let rev_from = ready[start].1.to.as_str();
            let rev_to = ready[start].1.from.as_str();
            let mut end = start + 1;
            while end < ready.len() && ready[end].1.to == rev_from && ready[end].1.from == rev_to {
                end += 1;
            }
            let run = &ready[start..end];

            // Persist the person's request before the reverse move, so a crash or backend
            // refusal cannot expose returned inbox mail to another automatic tidy-up.
            let hands_off_at = now();
            let hands_off_keys: Vec<&MailKey> = run
                .iter()
                .filter(|(_, original, _)| original.from.eq_ignore_ascii_case(INBOX))
                .map(|(_, original, _)| &original.key)
                .collect();
            guard.set_hands_off_batch(&hands_off_keys, hands_off_at)?;

            let intent_at = now();
            let batch_intents: Vec<_> = run
                .iter()
                .map(|(_, original, _)| {
                    (
                        MoveIntent {
                            key: &original.key,
                            from: rev_from,
                            to: rev_to,
                            via,
                            at: intent_at,
                            set_id: self.set_id,
                            label: self.label,
                        },
                        Some(original.id),
                    )
                })
                .collect();
            let move_ids = guard.begin_moves(&batch_intents)?;
            let intents: Vec<_> = run
                .iter()
                .zip(move_ids)
                .map(|((at, original, _), id)| (*at, &original.key, id))
                .collect();
            let ids: Vec<_> = run
                .iter()
                .map(|(_, _, backend_id)| backend_id.clone())
                .collect();

            let move_err = match self.mail.move_mails(rev_from, &ids, rev_to) {
                Err(e @ BackendError::Service(_)) => return Err(e.into()),
                result => result.err().map(|e| e.to_string()),
            };

            let run_keys: HashSet<&MailKey> = intents.iter().map(|(_, key, _)| *key).collect();
            let post_source = snapshot(self.mail, rev_from, &run_keys)?;
            let post_dest = snapshot(self.mail, rev_to, &run_keys)?;

            let mut finishes = Vec::with_capacity(intents.len());
            let mut run_all_executed = true;
            for (at, key, id) in intents {
                let state = classify_state(post_source.wanted.get(key), post_dest.wanted.get(key));
                finishes.push((id, state));
                if state != MoveState::Executed {
                    run_all_executed = false;
                }
                let reason = match state {
                    MoveState::Executed => None,
                    MoveState::Rejected => move_err.clone().or_else(|| {
                        Some("mail remains in source; refresh the plan before retrying".into())
                    }),
                    MoveState::Unverified => move_err.clone().or_else(|| {
                        Some("mail is in both folders or neither; inspect the mailbox".into())
                    }),
                    MoveState::Intent => None,
                };
                settled[at] = Some(MoveOutcome {
                    move_id: Some(id),
                    state,
                    reason,
                });
            }
            guard.finish_moves(&finishes)?;

            if !run_all_executed && !resilient {
                break;
            }
            start = end;
        }

        if resilient {
            return Ok(settled
                .into_iter()
                .map(|o| o.expect("every requested move has its outcome"))
                .collect());
        }
        let mut outcomes: Vec<MoveOutcome> = settled.into_iter().flatten().collect();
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
                        mark_hands_off,
                    } => {
                        if mark_hands_off {
                            guard.set_hands_off(&key, now())?;
                        }
                        self.reject(&guard, &key, &from, &to, via, &reason)?
                    }
                };
                outcomes.push(outcome);
            }
        }

        Ok(outcomes)
    }
}
