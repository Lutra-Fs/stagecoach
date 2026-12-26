use regex::Regex;
use stagecoach_types::{MailKey, Message, Verdict, VerdictBody};
use std::{collections::HashSet, sync::LazyLock};

pub use stagecoach_types::matter::{KeyKind, MatterKey};

static BUSINESS_IDS: LazyLock<[(KeyKind, Regex); 4]> = LazyLock::new(|| {
    [
        (KeyKind::Order, r"\b[0-9]{3}-[0-9]{7}-[0-9]{7}\b"),
        (
            KeyKind::Ticket,
            r"\b(?:PTN [0-9]{5,}|(?:INC|CS)[0-9]{6,})\b",
        ),
        (KeyKind::Quote, r"\bQTEN[0-9]{6,}\b"),
        (KeyKind::Request, r"\bREQ[0-9]{4}-[0-9]{4,}\b"),
    ]
    .map(|(kind, pattern)| (kind, Regex::new(pattern).unwrap()))
});

pub(crate) fn message_id(key: &MailKey) -> Option<&str> {
    message_id_str(&key.0)
}
/// Normalize a Message-ID while rejecting fallback content hashes.
pub fn message_id_str(key: &str) -> Option<&str> {
    let value = key.trim().trim_start_matches('<').trim_end_matches('>');
    (!value.is_empty() && !value.starts_with("sha256:")).then_some(value)
}

/// Stable priority within a thread: the message itself, direct parents, references,
/// business identifiers, then the survey reminder.
pub fn keys(message: &Message, verdict: &Verdict) -> Vec<MatterKey> {
    let mut found = Vec::new();
    for id in std::iter::once(&message.envelope.key)
        .chain(&message.in_reply_to)
        .chain(&message.references)
        .filter_map(message_id)
    {
        found.push(MatterKey {
            kind: KeyKind::Mid,
            value: id.into(),
        });
    }
    let (step, deadline) = match &verdict.body {
        VerdictBody::Judged {
            next_step,
            deadline,
            ..
        } => (next_step.as_str(), deadline.as_deref()),
        _ => ("", None),
    };
    for (kind, pattern) in BUSINESS_IDS.iter() {
        for field in [message.envelope.subject.as_str(), step] {
            for id in pattern.find_iter(field) {
                found.push(MatterKey {
                    kind: *kind,
                    value: id.as_str().into(),
                });
            }
        }
    }
    let sender = message.envelope.from_addr.trim().to_ascii_lowercase();
    if !sender.is_empty() && step.starts_with("Decide whether to take part") {
        let date = deadline
            .filter(|value| super::due(value).is_some())
            .and_then(|value| value.get(..10))
            .unwrap_or("open");
        found.push(MatterKey {
            kind: KeyKind::Survey,
            value: format!("{sender}:{date}"),
        });
    }
    let mut seen = HashSet::new();
    found.retain(|key| seen.insert(key.clone()));
    found
}
