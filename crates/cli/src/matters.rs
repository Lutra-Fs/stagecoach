use crate::config::Config;
use serde_json::Value;
use stagecoach_mcp::{core::Ctx, registry::ActInput};
use stagecoach_store::SqliteStore;
use stagecoach_types::matter::Answer;

pub enum Action {
    Complete(String),
    Answer {
        uid: String,
        question_id: String,
        answer: Answer,
    },
}

pub fn execute(cfg: &Config, action: Action) -> Result<(Value, i32), String> {
    cfg.calendar
        .as_ref()
        .ok_or("configure [calendar] for matters")?;
    let store = SqliteStore::open(&cfg.database).map_err(|e| e.to_string())?;
    let core = cfg.build_core(store)?;
    let ctx = Ctx::new("cli");
    let receipt = match action {
        Action::Complete(uid) => core.complete_matter_uid(&uid, &ctx)?,
        Action::Answer {
            uid,
            question_id,
            answer,
        } => {
            if !cfg.matters.enabled {
                return Err("enable [matters] to answer a matter question".into());
            }
            core.act_receipt(
                ActInput::AnswerMatter {
                    uid,
                    question_id,
                    answer,
                },
                &ctx,
            )
            .map_err(|e| e.to_string())?
        }
    };
    let code = i32::from(receipt.incomplete);
    Ok((receipt.into_value().map_err(|e| e.to_string())?, code))
}
