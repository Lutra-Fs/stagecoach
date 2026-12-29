use crate::http::{Client, RetryBudget};
use serde_json::{json, Value};
use stagecoach_types::{Message, Score, Scorer};
use std::{path::PathBuf, time::Duration};

pub const QUESTION: &str = "Does `email` leave the recipient with an unfinished step he personally owes: a request addressed to him, or a step required by something he already committed to (application, purchase, enrolment, signature)? Offers, marketing, newsletters, platform notification mirrors and steps that only apply 'if this wasn't you' are no.";

#[derive(Clone)]
pub struct JevConfig {
    /// API prefix; /systemone is appended.
    pub base_url: String,
    pub key_file: PathBuf,
    pub model: String,
    pub timeout: Duration,
    pub max_workers: Option<std::num::NonZeroUsize>,
    pub body_chars: usize,
}
pub struct JevScorer {
    config: JevConfig,
    client: Client,
}
impl JevScorer {
    pub fn new(config: JevConfig) -> Self {
        let client = Client::new(config.timeout);
        Self { config, client }
    }
}
impl Scorer for JevScorer {
    fn score_batch(&self, items: &[&Message]) -> Vec<Score> {
        // Align /systemone burst concurrency with CascadeJudge to avoid upstream 429s.
        crate::parallel_scores_with(self, items, self.config.max_workers.map_or(3, usize::from))
    }

    fn score(&self, mail: &Message) -> Score {
        let mut body = mail.body_text.trim();
        if body.is_empty() {
            body = mail
                .attachments
                .iter()
                .filter_map(|a| a.text.as_deref())
                .map(str::trim)
                .find(|t| !t.is_empty())
                .unwrap_or_default();
        }
        if (body.is_empty()
            && mail.envelope.subject.trim().is_empty()
            && mail.envelope.from_addr.trim().is_empty())
            || self.config.body_chars == 0
            || self.config.timeout.is_zero()
        {
            return Score::Failing;
        }
        let envelope = &mail.envelope;
        let payload = json!({"state":{"email":{"from":envelope.from_addr,"subject":envelope.subject,
            "date":envelope.date,"body":body.chars().take(self.config.body_chars).collect::<String>()}},
            "model":self.config.model,"questions":{"owes_step":{"type":"noul","instructions":QUESTION}}});
        let Ok(reply) = self.client.post(
            &format!("{}/systemone", self.config.base_url.trim_end_matches('/')),
            &self.config.key_file,
            &payload,
            &mut RetryBudget::default(),
        ) else {
            return Score::Failing;
        };
        if !(200..300).contains(&reply.status) {
            return Score::Failing;
        }
        let Ok(value) = serde_json::from_str::<Value>(&reply.body) else {
            return Score::Failing;
        };
        let score = value.pointer("/answers/owes_step/noul").and_then(|v| {
            v.as_f64()
                .or_else(|| v.as_str().and_then(|s| s.parse().ok()))
        });
        match score {
            Some(s) if s.is_finite() && (0.0..=1.0).contains(&s) => Score::Ok(s as f32),
            _ => Score::Failing,
        }
    }
}
