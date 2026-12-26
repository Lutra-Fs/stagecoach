//! Event candidates a verdict proposes wait for the person: recorded with the verdict, and
//! the mail stays put until the review is resolved.
use crate::common::*;
use stagecoach_store::event_reviews;
use stagecoach_types::mail_event::EventReview;
use stagecoach_types::*;

fn candidate(confirmed: bool, change_kind: EventChangeKind) -> MailEventCandidate {
    MailEventCandidate {
        title: format!("{change_kind:?} visit"),
        start: "2026-12-11T10:00:00+11:00".into(),
        end: Some("2026-12-11T10:30:00+11:00".into()),
        location: None,
        confirmed,
        has_attendees: false,
        change_kind,
    }
}
/// A promotion that proposes an event: unconfirmed for the first mail, a settled private
/// creation for the second.
struct Proposes {
    policy: String,
    first: Vec<MailEventCandidate>,
}
impl Judge for Proposes {
    fn judge(&self, m: &Message, _: &[Correction]) -> Result<VerdictBody, JudgeError> {
        Ok(VerdictBody::Judged {
            kind: Kind::Reference,
            folder: None,
            content_class: "merchant_promotion".into(),
            suggest_delete: false,
            next_step: String::new(),
            deadline: None,
            events: if m.envelope.key.0 == "0" {
                self.first.clone()
            } else {
                vec![candidate(true, EventChangeKind::Create)]
            },
            attachment_unread: false,
        })
    }
    fn model(&self) -> String {
        "fake".into()
    }
    fn policy_hash(&self) -> String {
        self.policy.clone()
    }
}
fn proposes(policy: &str, first: Vec<MailEventCandidate>) -> Proposes {
    Proposes {
        policy: policy.into(),
        first,
    }
}
fn fixture() -> Fixture {
    let mut f = Fixture::new(2);
    f.cfg.events_enabled = true;
    f
}
const STAY: Decision = Decision::Stay {
    reason: StayReason::EventReview,
};
/// The census is newest first, so a plan line is found by its mail, never by position.
fn decision_of(r: &stagecoach_sync::run::Report, id: usize) -> Decision {
    r.plan
        .iter()
        .find(|line| line.key == envelope(id).key)
        .unwrap()
        .decision
        .clone()
}
fn archived() -> Decision {
    Decision::Move { to: ARCHIVE.into() }
}

#[test]
fn an_unconfirmed_candidate_is_recorded_with_its_verdict_and_the_mail_is_never_filed() {
    let f = fixture();
    f.store.require_write_lock.set(true);
    let judge = proposes("p1", vec![candidate(false, EventChangeKind::Create)]);
    // A dry run plans the same protection and writes nothing.
    let preview = f.run_with(&judge, true);
    assert_eq!((preview.judged, preview.executed), (2, 0));
    assert_eq!(decision_of(&preview, 0), STAY);
    assert_eq!(decision_of(&preview, 1), archived());
    assert!(event_reviews(&f.store).unwrap().is_empty());
    assert_eq!(f.store.writes.get(), 0);
    let r = f.run_with(&judge, false);
    assert_eq!(
        (r.judged, r.planned_moves, r.executed, r.exit_code()),
        (2, 1, 1, 0)
    );
    assert_eq!(decision_of(&r, 0), decision_of(&preview, 0));
    assert_eq!(decision_of(&r, 1), decision_of(&preview, 1));
    // Only the mail without a review was filed.
    assert_eq!(f.mail.moves.calls.borrow().len(), 1);
    assert_eq!(f.mail.moves.calls.borrow()[0].0, envelope(1).key);
    assert!(f
        .mail
        .inner
        .find(INBOX, &envelope(0).key)
        .unwrap()
        .is_some());
    assert_eq!(
        event_reviews(&f.store).unwrap(),
        vec![EventReview {
            key: envelope(0).key,
            event_index: 1,
            title: "Create visit".into(),
            reason: "unconfirmed".into(),
            change_kind: EventChangeKind::Create,
            start: "2026-12-11T10:00:00+11:00".into(),
            end: Some("2026-12-11T10:30:00+11:00".into()),
            has_attendees: false,
            confirmed: false,
            subject: "0".into(),
            sender: "sender@example.test".into(),
            folder: INBOX.into(),
            recorded_at: f.cfg.now,
        }]
    );
    // The next run reads the recorded review and still keeps the mail.
    let again = f.run(false);
    assert_eq!(again.judged, 0);
    assert_eq!(decision_of(&again, 0), STAY);
    assert_eq!(again.executed, 0);
    assert_eq!(event_reviews(&f.store).unwrap().len(), 1);
    assert!(!f.store.write_lock.load(std::sync::atomic::Ordering::SeqCst));
}

#[test]
fn every_reason_for_review_is_recorded_and_a_settled_creation_is_not() {
    let mut f = Fixture::new(1);
    f.cfg.events_enabled = true;
    let mut missing = candidate(true, EventChangeKind::Create);
    missing.start = "next Tuesday".into();
    missing.end = None;
    let judge = proposes(
        "p1",
        vec![
            candidate(false, EventChangeKind::Create),
            candidate(true, EventChangeKind::Reschedule),
            candidate(true, EventChangeKind::Cancel),
            missing,
        ],
    );
    // Four candidates: three named reasons and one unusable time range. A second candidate
    // with attendees is added through the verdict below.
    let mut attendees = candidate(true, EventChangeKind::Create);
    attendees.has_attendees = true;
    let judge = Proposes {
        first: [judge.first, vec![attendees]].concat(),
        ..judge
    };
    let r = f.run_with(&judge, false);
    assert_eq!(decision_of(&r, 0), STAY);
    let reviews = event_reviews(&f.store).unwrap();
    let said: Vec<_> = reviews
        .iter()
        .map(|r| (r.event_index, r.reason.as_str()))
        .collect();
    assert_eq!(
        said,
        vec![
            (1, "unconfirmed"),
            (2, "reschedule"),
            (3, "cancellation"),
            (4, "invalid_time"),
            (5, "attendees"),
        ]
    );
    assert!(reviews.iter().all(|r| r.key == envelope(0).key));
}

#[test]
fn a_rejudged_mail_is_asked_only_about_its_current_candidates() {
    let mut f = fixture();
    let r = f.run_with(
        &proposes("p1", vec![candidate(false, EventChangeKind::Create)]),
        false,
    );
    assert_eq!(decision_of(&r, 0), STAY);
    assert_eq!(event_reviews(&f.store).unwrap().len(), 1);
    // An explicit rejudge under a new policy needs no review, so the old one is gone
    // and the mail may be filed again.
    f.cfg.rejudge = true;
    let judge = proposes("p2", vec![candidate(true, EventChangeKind::Create)]);
    let r = f.run_with(&judge, false);
    // Only the reviewed mail is still in Inbox to rejudge.
    assert_eq!(r.judged, 1);
    assert!(event_reviews(&f.store).unwrap().is_empty());
    assert_eq!(decision_of(&r, 0), archived());
    assert_eq!(r.executed, 1);
}

#[test]
fn reviews_are_forgotten_once_a_complete_census_no_longer_lists_the_mail() {
    let mut f = fixture();
    f.run_with(
        &proposes("p1", vec![candidate(false, EventChangeKind::Create)]),
        false,
    );
    assert_eq!(event_reviews(&f.store).unwrap().len(), 1);
    // Filed by hand in the mailbox.
    let at = f.mail.inner.find(INBOX, &envelope(0).key).unwrap().unwrap();
    f.mail.inner.move_mail(&at, ARCHIVE).unwrap();
    // A bounded census cannot know the mail left: the review stays.
    f.cfg.inbox_limit = 1;
    f.run(false);
    assert_eq!(event_reviews(&f.store).unwrap().len(), 1);
    // The complete census settles it.
    f.cfg.inbox_limit = usize::MAX;
    let r = f.run(false);
    assert!(event_reviews(&f.store).unwrap().is_empty());
    assert_eq!(r.exit_code(), 0);
}

#[test]
fn disabled_mail_to_event_writes_record_nothing_and_keep_filing() {
    let f = Fixture::new(1);
    // The feature off: candidates are ignored, so there is nothing to review.
    let r = f.run_with(
        &proposes("p1", vec![candidate(false, EventChangeKind::Create)]),
        false,
    );
    assert!(event_reviews(&f.store).unwrap().is_empty());
    assert_eq!(decision_of(&r, 0), archived());
    // Turning it off later clears what an earlier verdict asked.
    let mut f = fixture();
    f.run_with(
        &proposes("p1", vec![candidate(false, EventChangeKind::Create)]),
        false,
    );
    assert_eq!(event_reviews(&f.store).unwrap().len(), 1);
    f.cfg.events_enabled = false;
    f.cfg.rejudge = true;
    *f.judge.policy.borrow_mut() = "p2".into();
    f.run(false);
    assert!(event_reviews(&f.store).unwrap().is_empty());
}
