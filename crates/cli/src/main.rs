use stagecoach_cli::{config::Config, configured_sync, matters, output, undo};
use stagecoach_notify::Notifier;
use stagecoach_store::SqliteStore;
use stagecoach_types::Notify;
use std::path::PathBuf;

const USAGE: &str = "stagecoach serve [--config PATH]
stagecoach sync [--dry-run] [--verbose] [--json] [--config PATH]
stagecoach matters --json [--config PATH]
stagecoach matters complete <uid> [--json] [--config PATH]
stagecoach matters answer <uid> <question-id> <answer> [--json] [--config PATH]
stagecoach matters import --events PATH [--dry-run] [--json] [--config PATH]
stagecoach status [--json] [--config PATH]
stagecoach undo <move-id|set-id> [--json] [--config PATH]
stagecoach db-upgrade <old.db> <new.db> [--json]";

fn execute() -> Result<i32, String> {
    let mut args = std::env::args_os().skip(1);
    let command = args.next().ok_or_else(|| USAGE.to_string())?;
    if command == "--help" || command == "-h" {
        println!("{USAGE}");
        return Ok(0);
    }
    let command = command.to_str().ok_or(USAGE)?;
    if command == "db-upgrade" {
        let mut paths = Vec::new();
        let mut json = false;
        for arg in args {
            if arg == "--json" && !json {
                json = true;
            } else if arg.to_string_lossy().starts_with('-') {
                return Err(format!(
                    "unknown option; prefix literal dash filenames with ./\n{USAGE}"
                ));
            } else {
                paths.push(PathBuf::from(arg));
            }
        }
        let [source, destination] = paths.as_slice() else {
            return Err(USAGE.into());
        };
        stagecoach_store::db_upgrade(source, destination).map_err(|e| e.to_string())?;
        if json {
            println!(
                "{}",
                serde_json::json!({"database": destination.to_string_lossy(), "schema_version": 2})
            );
        } else {
            println!("Created schema v2 database at {}", destination.display());
        }
        return Ok(0);
    }
    if !["sync", "matters", "status", "undo", "serve"].contains(&command) {
        return Err(USAGE.into());
    }
    let mut verbose = false;
    let (mut dry_run, mut json) = (false, false);
    let (mut path, mut id) = (None, None);
    let mut args = args.peekable();
    let subcommand = if command == "matters" {
        args.next_if(|a| a == "import" || a == "complete" || a == "answer")
    } else {
        None
    };
    let subcommand = subcommand.as_deref().and_then(|s| s.to_str());
    let import = subcommand == Some("import");
    let mut operand = |name: &str| {
        args.next_if(|a| !a.to_string_lossy().starts_with("--"))
            .and_then(|arg| arg.into_string().ok())
            .filter(|arg| !arg.is_empty())
            .ok_or_else(|| format!("matters requires {name}; see stagecoach --help"))
    };
    let action = match subcommand {
        Some("complete") => Some(matters::Action::Complete(operand("a matter UID")?)),
        Some("answer") => Some(matters::Action::Answer {
            uid: operand("a matter UID")?,
            question_id: operand("a question ID")?,
            answer: serde_json::from_value(operand("an answer")?.into())
                .map_err(|_| "choose a value from question.answers in matters --json")?,
        }),
        _ => None,
    };
    let mut events = None;
    while let Some(arg) = args.next() {
        if arg == "--dry-run" && (command == "sync" || import) && !dry_run {
            dry_run = true;
        } else if arg == "--events" && import && events.is_none() {
            events = Some(PathBuf::from(
                args.next().ok_or("--events requires a path")?,
            ));
        } else if arg == "--verbose" && command == "sync" && !verbose {
            verbose = true;
        } else if arg == "--json" && command != "serve" && !json {
            json = true;
        } else if arg == "--config" && path.is_none() {
            path = Some(PathBuf::from(
                args.next().ok_or("--config requires a path")?,
            ));
        } else if command == "undo" && id.is_none() {
            id = Some(
                arg.to_str()
                    .ok_or("undo requires a positive move id or set id")?
                    .parse::<undo::Target>()?,
            );
        } else {
            return Err(format!("unknown or repeated option; usage:\n{USAGE}"));
        }
    }
    if command == "undo" && id.is_none() {
        return Err("undo requires a positive move id or set id".into());
    }
    if import && events.is_none() {
        return Err("matters import requires --events PATH".into());
    }
    let cfg = Config::load(path.as_deref())?;
    if let Some(action) = action {
        let (receipt, code) = matters::execute(&cfg, action)?;
        if json {
            println!("{receipt}");
        } else {
            println!(
                "{}",
                receipt["set_id"].as_str().ok_or("missing change set ID")?
            );
            if code != 0 {
                eprintln!("change set incomplete; inspect the receipt before retrying");
            }
        }
        return Ok(code);
    }
    if let Some(events) = events {
        let report = stagecoach_cli::import_matters(&cfg, &events, dry_run)?;
        println!(
            "{}",
            serde_json::to_string(&report).map_err(|e| e.to_string())?
        );
        return Ok(0);
    }
    if command == "serve" {
        stagecoach_cli::serve::run(cfg)?;
        return Ok(0);
    }
    if command == "sync" {
        cfg.authorize_sync(dry_run)?;
    }
    let store = if command == "undo" || (command == "sync" && !dry_run) {
        SqliteStore::open(&cfg.database)
    } else {
        SqliteStore::open_read_only(&cfg.database)
    }
    .map_err(|e| {
        let error = e.to_string();
        if command == "sync" && !dry_run {
            Notifier::new(cfg.notify.clone()).notify("Sync service failure", &error);
        }
        error
    })?;
    let (value, code) = match command {
        "matters" => (stagecoach_matters::briefing(&store)?, 0),
        "status" => {
            let mut value = output::status(&store)?;
            value["classifier"] = serde_json::json!(if cfg.classifier.is_some() {
                "configured"
            } else {
                "not configured"
            });
            value["allow_writes"] = serde_json::json!(cfg.allow_writes);
            value["scorer"] = serde_json::json!(if cfg.scorer.is_some() {
                "configured"
            } else {
                "disabled"
            });
            value["database"] = serde_json::json!(cfg.database);
            value["database_exists"] = serde_json::json!(cfg.database.exists());
            (value, 0)
        }
        "undo" => undo::configured(&cfg, store, &id.unwrap())?,
        _ => {
            let report = configured_sync(&cfg, &store, dry_run);
            for error in &report.errors {
                eprintln!("{error}");
            }
            for (title, body) in &report.alerts {
                eprintln!("{title}: {body}");
            }
            (output::sync_verbose(&report, verbose), report.exit_code())
        }
    };
    if json {
        println!("{value}");
    } else {
        print!("{}", output::human(command, &value));
    }
    Ok(code)
}
fn main() {
    let json = std::env::args_os().any(|a| a == "--json");
    let code = execute().unwrap_or_else(|error| {
        if json {
            println!("{}", serde_json::json!({"error": error, "exit_code": 1}));
        }
        eprintln!("stagecoach: {error}");
        1
    });
    std::process::exit(code);
}
