use stagecoach_types::{AutoMove, Decision, Kind, Score, StayReason, VerdictBody, ARCHIVE, TRASH};

/// Ordered inclusive probability bounds used to authorize automatic moves.
pub fn valid_score_thresholds(policy: &AutoMove) -> bool {
    (0.0..=1.0).contains(&policy.score_low) && (policy.score_low..=1.0).contains(&policy.score_high)
}

pub struct Input<'a> {
    pub flagged: bool,
    pub hands_off: bool,
    pub seen: bool,
    /// An event candidate from this mail waits for the person's review.
    pub event_review: bool,
    pub verdict: Option<&'a VerdictBody>,
    pub score: Score,
    pub auto_move: &'a AutoMove,
}

pub fn decide(input: Input<'_>) -> Decision {
    use StayReason::*;
    let stay = |reason| Decision::Stay { reason };
    if input.flagged {
        return stay(Flagged);
    }
    if input.hands_off {
        return Decision::HandsOff;
    }
    let Some(VerdictBody::Judged {
        kind,
        folder,
        content_class,
        attachment_unread,
        events,
        suggest_delete,
        ..
    }) = input.verdict
    else {
        return stay(Unjudged);
    };
    // Filing the mail would file the question its event candidate asks with it.
    if input.event_review {
        return stay(EventReview);
    }
    if *kind == Kind::UserAction {
        return stay(Todo);
    }
    if *kind == Kind::Waiting {
        return stay(Waiting);
    }
    let destination = folder
        .as_ref()
        .filter(|f| input.auto_move.folders.contains(f))
        .map_or(ARCHIVE, String::as_str);
    if *attachment_unread
        && (destination.eq_ignore_ascii_case(TRASH)
            || !input
                .auto_move
                .allow_unread_attachments_for_folders
                .iter()
                .any(|f| f == destination))
    {
        return stay(AttachmentUnread);
    }
    match input.score {
        Score::Failing => return stay(Unsure),
        // An invalid second opinion cannot authorize a move.
        Score::Ok(s) if !s.is_finite() || !(0.0..=1.0).contains(&s) => return stay(Unsure),
        Score::Ok(s) if s >= input.auto_move.score_high => return stay(MaybeTodo),
        Score::Ok(s) if s >= input.auto_move.score_low => return stay(Unsure),
        _ => {}
    }
    let in_scope = input.auto_move.classes.contains(content_class)
        && (!input.auto_move.require_seen || input.seen);
    if !*attachment_unread
        && input.auto_move.allow_trash
        && *suggest_delete
        && folder.is_none()
        && events.is_empty()
        && in_scope
    {
        return Decision::Move { to: TRASH.into() };
    }
    // Unread optional reading stays put only while the standing authorization requires seen
    // mail: `require_seen = false` is the person's explicit say-so to file unread mail of the
    // configured classes too, promotions and newsletters included.
    if *kind == Kind::OptionalReading && !input.seen && input.auto_move.require_seen {
        return stay(UnreadOptional);
    }
    if !in_scope {
        return stay(OutOfScope);
    }
    Decision::Move {
        to: destination.into(),
    }
}
