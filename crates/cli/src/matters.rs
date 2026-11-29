use crate::config::{CalendarConfig, Config};
use serde_json::Value;
use stagecoach_calendula::Calendula;
use stagecoach_himalaya::Himalaya;
use stagecoach_mcp::{
    core::{Core, Ctx},
    registry::{ActInput, ChangeSet},
};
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

pub(crate) fn act(
    cfg: &Config,
    calendar: &CalendarConfig,
    backend: Calendula,
    store: SqliteStore,
    action: ActInput,
) -> Result<ChangeSet, String> {
    let mut core = Core::new(Himalaya::new(cfg.backend()), store, cfg.folders.clone())
        .with_list_groups(cfg.matters.groups.clone())
        .with_calendar(Box::new(backend), calendar.timezone.clone())
        .with_todo_lists(
            calendar.todo_list.clone(),
            calendar.waiting_list.clone(),
            calendar.mail_link.clone(),
        );
    if cfg.matters.enabled {
        core = core.with_matters(
            cfg.mem.clone(),
            cfg.classifier
                .as_ref()
                .map(|c| c.owner_addresses.clone())
                .unwrap_or_default(),
        );
    }
    core.act_receipt(action, &Ctx::new("cli"))
        .map_err(|e| e.to_string())
}

pub fn execute(cfg: &Config, action: Action) -> Result<(Value, i32), String> {
    let calendar = cfg
        .calendar
        .as_ref()
        .ok_or("configure [calendar] for matters")?;
    let backend = Calendula::new(calendar.backend()).map_err(|e| e.to_string())?;
    let store = SqliteStore::open(&cfg.database).map_err(|e| e.to_string())?;
    let action = match action {
        Action::Complete(uid) => {
            let todo = stagecoach_matters::live::completion_target(
                &uid,
                &backend,
                &store,
                &cfg.matters.groups,
                calendar.todo_list.as_deref(),
                calendar.waiting_list.as_deref(),
            )?;
            ActInput::CompleteTodo {
                calendar: todo.calendar,
                id: todo.id,
                expected_revision: todo.revision.ok_or("missing revision; refresh the to-do")?,
            }
        }
        Action::Answer {
            uid,
            question_id,
            answer,
        } => {
            if !cfg.matters.enabled {
                return Err("enable [matters] to answer a matter question".into());
            }
            ActInput::AnswerMatter {
                uid,
                question_id,
                answer,
            }
        }
    };
    let receipt = act(cfg, calendar, backend, store, action)?;
    let code = i32::from(receipt.incomplete);
    Ok((receipt.into_value().map_err(|e| e.to_string())?, code))
}
