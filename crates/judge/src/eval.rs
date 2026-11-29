//! Offline-file evaluation; only the supplied Judge may perform requests.
use serde::{Deserialize, Serialize};
use stagecoach_types::{Judge, JudgeError, Kind, Message, VerdictBody};
use std::{
    collections::{BTreeMap, HashSet},
    fs::OpenOptions,
    io::{self, BufRead, BufReader, Write},
    path::Path,
};

#[derive(Serialize, Deserialize)]
pub struct Case {
    pub id: String,
    pub message: Message,
    pub gold: Gold,
}
#[derive(Serialize, Deserialize)]
pub struct Gold {
    pub kind: Kind,
}
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Prediction {
    pub id: String,
    pub gold: Kind,
    pub model: String,
    pub policy: String,
    pub verdict: Option<VerdictBody>,
    pub failure: Option<String>,
}
#[derive(Default, Debug)]
pub struct Summary {
    /// Gold kind -> predicted kind -> count; includes resumed predictions.
    pub confusion: BTreeMap<String, BTreeMap<String, usize>>,
    pub missed_user_action: Vec<String>,
    pub failures: Vec<(String, String)>,
    pub skipped: usize,
}
fn name(kind: Kind) -> String {
    serde_json::to_value(kind).unwrap().as_str().unwrap().into()
}
fn invalid(message: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message.into())
}
impl Summary {
    fn record(&mut self, p: &Prediction) {
        let predicted = match &p.verdict {
            Some(VerdictBody::Judged { kind, .. }) => Some(*kind),
            _ => None,
        };
        if p.gold == Kind::UserAction && predicted != Some(Kind::UserAction) {
            self.missed_user_action.push(p.id.clone());
        }
        if let Some(kind) = predicted {
            *self
                .confusion
                .entry(name(p.gold))
                .or_default()
                .entry(name(kind))
                .or_default() += 1;
        } else {
            self.failures.push((
                p.id.clone(),
                p.failure.clone().unwrap_or_else(|| "unjudgeable".into()),
            ));
        }
    }
    pub fn print(&self, mut out: impl Write) -> io::Result<()> {
        writeln!(out, "Confusion counts (gold -> prediction):")?;
        for gold in [
            Kind::UserAction,
            Kind::Waiting,
            Kind::OptionalReading,
            Kind::Reference,
        ] {
            for predicted in [
                Kind::UserAction,
                Kind::Waiting,
                Kind::OptionalReading,
                Kind::Reference,
            ] {
                let count = self
                    .confusion
                    .get(&name(gold))
                    .and_then(|r| r.get(&name(predicted)))
                    .copied()
                    .unwrap_or(0);
                writeln!(out, "{} -> {}: {count}", name(gold), name(predicted))?;
            }
        }
        writeln!(
            out,
            "Missed user_action ids: {}",
            serde_json::to_string(&self.missed_user_action)?
        )?;
        writeln!(
            out,
            "Failures ({}): {}",
            self.failures.len(),
            serde_json::to_string(&self.failures)?
        )?;
        writeln!(out, "Resumed/skipped: {}", self.skipped)
    }
}

/// Existing predictions must match this model, policy and case gold labels. Invalid/truncated
/// output is rejected rather than silently appending to a corrupt resume file.
pub fn run(
    judge: &dyn Judge,
    input: impl AsRef<Path>,
    output: impl AsRef<Path>,
) -> io::Result<Summary> {
    let mut cases = Vec::new();
    let mut ids = HashSet::new();
    for (index, line) in BufReader::new(std::fs::File::open(input)?)
        .lines()
        .enumerate()
    {
        let case: Case = serde_json::from_str(&line?)
            .map_err(|_| invalid(format!("invalid case JSON at line {}", index + 1)))?;
        if !ids.insert(case.id.clone()) {
            return Err(invalid("duplicate case id; make ids unique"));
        }
        cases.push(case);
    }
    let mut file = OpenOptions::new()
        .read(true)
        .append(true)
        .create(true)
        .open(output)?;
    let mut done = BTreeMap::new();
    let model = judge.model();
    let policy = judge.policy_hash();
    let mut ends_in_newline = true;
    let mut reader = BufReader::new(&file);
    loop {
        let mut line = String::new();
        if reader.read_line(&mut line)? == 0 {
            break;
        }
        ends_in_newline = line.ends_with('\n');
        let p: Prediction = serde_json::from_str(&line).map_err(|_| {
            invalid("invalid prediction JSON; repair the incomplete output line before resuming")
        })?;
        if p.model != model || p.policy != policy {
            return Err(invalid(
                "prediction model/policy differs; use a new output file",
            ));
        }
        if p.verdict.is_some() == p.failure.is_some() {
            return Err(invalid("prediction needs exactly one verdict or failure"));
        }
        let id = p.id.clone();
        if done.insert(id, p).is_some() {
            return Err(invalid(
                "duplicate prediction id; repair output before resuming",
            ));
        }
    }
    for case in &cases {
        if done.get(&case.id).is_some_and(|p| p.gold != case.gold.kind) {
            return Err(invalid("case gold changed; use a new output file"));
        }
    }
    if !ends_in_newline {
        writeln!(file)?;
    }
    let mut summary = Summary::default();
    for case in cases {
        if let Some(p) = done.get(&case.id) {
            summary.record(p);
            summary.skipped += 1;
            continue;
        }
        let (verdict, failure, service_failed) = match judge.judge(&case.message, &[]) {
            Ok(v) => (Some(v), None, false),
            Err(JudgeError::Mail(error)) => (None, Some(format!("mail: {error}")), false),
            Err(JudgeError::Service(error) | JudgeError::Configuration(error)) => {
                (None, Some(format!("service: {error}")), true)
            }
        };
        let p = Prediction {
            id: case.id,
            gold: case.gold.kind,
            model: model.clone(),
            policy: policy.clone(),
            verdict,
            failure,
        };
        summary.record(&p);
        // A service outage is not a property of this case. Leave it eligible for the next run.
        if service_failed {
            break;
        }
        serde_json::to_writer(&mut file, &p)?;
        writeln!(file)?;
        file.flush()?;
        file.sync_data()?;
    }
    Ok(summary)
}
