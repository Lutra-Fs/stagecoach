pub mod config;
pub mod matters;
pub mod serve;
mod sync;

pub use stagecoach_sync::pass::UnconfiguredJudge;
pub use stagecoach_sync::run_sync;
pub use sync::{configured_sync, sync_matters, DisabledScorer};

pub mod output;
pub mod undo;

pub fn import_matters(
    cfg: &config::Config,
    path: &std::path::Path,
    dry: bool,
) -> Result<stagecoach_matters::import::Report, String> {
    use std::os::unix::fs::MetadataExt;
    let source = stagecoach_matters::import::EventStore::read(path)?;
    let meta = path.metadata().map_err(|e| e.to_string())?;
    if cfg
        .database
        .metadata()
        .is_ok_and(|target| target.dev() == meta.dev() && target.ino() == meta.ino())
    {
        return Err("configure a Stagecoach database separate from the legacy event store".into());
    }
    let config = cfg
        .calendar
        .as_ref()
        .ok_or("configure the matter calendars")?;
    let action = config
        .todo_list
        .as_deref()
        .ok_or("configure calendar.todo_list")?;
    let waiting = config
        .waiting_list
        .as_deref()
        .ok_or("configure calendar.waiting_list")?;
    let calendar =
        stagecoach_calendula::Calendula::new(config.backend()).map_err(|e| e.to_string())?;
    let store = if dry {
        stagecoach_store::SqliteStore::open_read_only(&cfg.database)
    } else {
        stagecoach_store::SqliteStore::open(&cfg.database)
    }
    .map_err(|e| e.to_string())?;
    source.import(&calendar, &store, action, waiting, &cfg.matters.groups, dry)
}
