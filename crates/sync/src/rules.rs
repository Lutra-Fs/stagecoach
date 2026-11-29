use stagecoach_types::{AutoMove, Decision, Kind, Score, StayReason, VerdictBody, ARCHIVE};

/// Ordered inclusive probability bounds used to authorize automatic moves.
pub fn valid_score_thresholds(policy: &AutoMove) -> bool {
    (0.0..=1.0).contains(&policy.score_low) && (policy.score_low..=1.0).contains(&policy.score_high)
}

pub struct Input<'a> {
    pub flagged: bool,
    pub hands_off: bool,
    pub seen: bool,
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
        ..
    }) = input.verdict
    else {
        return stay(Unjudged);
    };
    if *kind == Kind::UserAction {
        return stay(Todo);
    }
    if *kind == Kind::Waiting {
        return stay(Waiting);
    }
    if *attachment_unread {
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
    if *kind == Kind::OptionalReading && !input.seen {
        return stay(UnreadOptional);
    }
    if !input.auto_move.classes.contains(content_class)
        || (input.auto_move.require_seen && !input.seen)
    {
        return stay(OutOfScope);
    }
    Decision::Move {
        to: folder
            .as_ref()
            .filter(|f| input.auto_move.folders.contains(f))
            .cloned()
            .unwrap_or_else(|| ARCHIVE.into()),
    }
}
