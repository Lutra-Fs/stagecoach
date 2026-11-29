use crate::config::{CalendarConfig, Config};
use serde_json::Value;
use stagecoach_calendula::{
    todo::lists::{outside_locations, ListedTodos},
    Calendula,
};
use stagecoach_himalaya::Himalaya;
use stagecoach_journal::calendar::matter::History;
use stagecoach_mcp::{
    core::{Core, Ctx},
    registry::{ActInput, ChangeSet},
};
use stagecoach_store::SqliteStore;
use stagecoach_types::{
    calendar::{CalendarBackend, Event},
    matter::Answer,
    Store,
};

pub enum Action {
    Complete(String),
    Answer {
        uid: String,
        question_id: String,
        answer: Answer,
    },
}

fn completion(
    uid: &str,
    backend: &Calendula,
    store: &SqliteStore,
    cfg: &Config,
    calendar: &CalendarConfig,
) -> Result<ActInput, String> {
    let guard = stagecoach_types::OpLockGuard::acquire(store).map_err(|e| e.to_string())?;
    let records = store.matters().map_err(|e| e.to_string())?;
    let record = records.iter().find(|r| r.matter.uid == uid);
    let bound = record.map_or(uid, |r| r.todo_uid());
    if records
        .iter()
        .any(|r| r.matter.uid != uid && r.todo_uid() == bound)
    {
        return Err("to-do belongs to another matter; check the UID in matters --json".into());
    }
    let calendars = backend.calendars().map_err(|e| e.to_string())?;
    let roles = cfg.matters.groups.resolve(
        &calendars,
        calendar
            .todo_list
            .as_deref()
            .ok_or("configure calendar.todo_list")?,
        calendar
            .waiting_list
            .as_deref()
            .ok_or("configure calendar.waiting_list")?,
    )?;
    let mut read = ListedTodos::read(backend, &roles).map_err(|e| e.to_string())?;
    if !read.complete {
        return Err("could not read every configured to-do; refresh the lists".into());
    }
    let history = History::read(&guard, &read, &roles, true).map_err(|e| e.to_string())?;
    let open = |todo: &Event| {
        !todo.status.as_deref().is_some_and(|s| {
            s.eq_ignore_ascii_case("COMPLETED") || s.eq_ignore_ascii_case("CANCELLED")
        })
    };
    if history.copies.get(uid).is_some_and(|copies| {
        copies.iter().any(|copy| {
            copy != bound
                && (read.duplicates.contains(copy) || read.todos.get(copy).is_none_or(open))
        })
    }) || history
        .copies
        .iter()
        .any(|(owner, copies)| owner != uid && copies.contains(bound))
    {
        return Err("ambiguous matter UID; inspect the to-do copies before completing".into());
    }
    let todo = if read.duplicates.contains(bound) {
        // The shared census indexes one object per UID, including retired copies.
        let mut selected = None;
        for list in roles.keys() {
            let page = backend.todos(list).map_err(|e| e.to_string())?;
            if !page.unreadable.is_empty() {
                return Err("could not read every configured to-do; refresh the lists".into());
            }
            for todo in page.todos.into_iter().filter(|e| e.uid == bound && open(e)) {
                if selected.replace(todo).is_some() {
                    return Err("ambiguous matter UID; more than one open to-do".into());
                }
            }
        }
        selected
    } else {
        read.todos.remove(bound).filter(open)
    };
    if todo.is_none() || record.is_some_and(|r| !roles.contains_key(&r.calendar)) {
        let (outside, complete) = outside_locations(backend, &calendars, &roles);
        if outside.contains_key(bound) {
            return Err("to-do is frozen outside the configured lists".into());
        }
        if !complete {
            return Err("could not locate the to-do; refresh the calendars".into());
        }
    }
    let todo = todo.ok_or("no open to-do for this UID")?;
    Ok(ActInput::CompleteTodo {
        calendar: todo.calendar,
        id: todo.id,
        expected_revision: todo.revision.ok_or("missing revision; refresh the to-do")?,
    })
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
        Action::Complete(uid) => completion(&uid, &backend, &store, cfg, calendar)?,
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
