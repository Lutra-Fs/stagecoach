mod common;
use common::*;
use stagecoach_sync::select::{pick, Candidate};
use stagecoach_types::*;

#[test]
fn reserves_oldest_quarter_and_keeps_newest_majority() {
    let mails: Vec<_> = (0..20).map(envelope).collect();
    let candidates: Vec<_> = mails
        .iter()
        .map(|mail| Candidate {
            mail,
            verdict: None,
        })
        .collect();
    let keys: Vec<_> = pick(&candidates, 8, 0)
        .iter()
        .map(|c| c.mail.key.0.clone())
        .collect();
    assert_eq!(keys, ["0", "1", "2", "3", "4", "5", "19", "18"]);
}
#[test]
fn caps_and_uniqueness() {
    for size in 0..30 {
        let mails: Vec<_> = (0..size).map(envelope).collect();
        let candidates: Vec<_> = mails
            .iter()
            .map(|mail| Candidate {
                mail,
                verdict: None,
            })
            .collect();
        for cap in 0..40 {
            let chosen = pick(&candidates, cap, 0);
            assert_eq!(chosen.len(), cap.min(size));
            let unique: std::collections::HashSet<_> = chosen.iter().map(|c| &c.mail.key).collect();
            assert_eq!(unique.len(), chosen.len());
            if cap > 0 && size > 0 {
                assert!(unique.contains(&mails[size - 1].key));
            }
        }
    }
}
#[test]
fn retry_boundary_and_judged_filter() {
    let mails: Vec<_> = (0..4).map(envelope).collect();
    let verdicts = [
        stored(0, good()),
        stored(
            1,
            VerdictBody::Unjudgeable {
                error: "bad".into(),
                fail_count: 1,
                retry_after: 10,
            },
        ),
        stored(
            2,
            VerdictBody::Unjudgeable {
                error: "bad".into(),
                fail_count: 1,
                retry_after: 11,
            },
        ),
    ];
    let candidates: Vec<_> = mails
        .iter()
        .enumerate()
        .map(|(i, mail)| Candidate {
            mail,
            verdict: verdicts.get(i),
        })
        .collect();
    let selected = pick(&candidates, 10, 10);
    assert_eq!(
        selected
            .iter()
            .map(|c| c.mail.key.0.as_str())
            .collect::<Vec<_>>(),
        ["1", "3"]
    );
}
#[test]
fn endless_bad_new_mail_does_not_starve_backlog() {
    for cap in 1..9 {
        let mut backlog: Vec<_> = (0..15).map(envelope).collect();
        for run in 0..15 {
            // The burst is always larger than the batch and every new mail fails.
            let mut burst: Vec<_> = (1000 + run * 100..1100 + run * 100).map(envelope).collect();
            burst.extend(backlog.clone());
            let candidates: Vec<_> = burst
                .iter()
                .map(|mail| Candidate {
                    mail,
                    verdict: None,
                })
                .collect();
            let selected = pick(&candidates, cap, 0);
            backlog.retain(|m| !selected.iter().any(|c| c.mail.key == m.key));
        }
        assert!(backlog.is_empty(), "cap {cap}");
    }
}
