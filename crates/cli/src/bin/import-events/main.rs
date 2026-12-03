//! One-shot legacy event migration. Not linked into the Stagecoach service binary.
mod import;
use std::path::PathBuf;
const USAGE: &str = "stagecoach-import-events --events PATH [--dry-run] [--json] [--config PATH]";
fn main() {
    if let Err(error) = run() {
        eprintln!("{error}");
        std::process::exit(1);
    }
}
fn run() -> Result<(), String> {
    let mut args = std::env::args_os().skip(1);
    let (mut events, mut config, mut dry, mut json) = (None, None, false, false);
    while let Some(arg) = args.next() {
        if arg == "--events" && events.is_none() {
            events = Some(PathBuf::from(
                args.next().ok_or("--events requires a path")?,
            ));
        } else if arg == "--config" && config.is_none() {
            config = Some(PathBuf::from(
                args.next().ok_or("--config requires a path")?,
            ));
        } else if arg == "--dry-run" && !dry {
            dry = true;
        } else if arg == "--json" && !json {
            json = true;
        } else if arg == "--help" {
            println!("{USAGE}");
            return Ok(());
        } else {
            return Err(format!("unknown or repeated option; usage: {USAGE}"));
        }
    }
    let events = events.ok_or("import requires --events PATH")?;
    let cfg = stagecoach_cli::config::Config::load(config.as_deref())?;
    let report = import_matters(&cfg, &events, dry)?;
    println!(
        "{}",
        serde_json::to_string(&report).map_err(|e| e.to_string())?
    );
    Ok(())
}

fn import_matters(
    cfg: &stagecoach_cli::config::Config,
    path: &std::path::Path,
    dry: bool,
) -> Result<import::Report, String> {
    use std::os::unix::fs::MetadataExt;
    let source = import::EventStore::read(path)?;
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

#[cfg(test)]
#[path = "tests.rs"]
mod tests;
