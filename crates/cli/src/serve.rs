use crate::config::Config;
use stagecoach_himalaya::Himalaya;
use stagecoach_mcp::{auth::JwtVerifier, core::Core, server};
use stagecoach_mover::SqliteStore;
use std::sync::Arc;

/// Explicit authenticated MCP actions share sync's persistent store and move lock.
pub fn run(config: Config) -> Result<(), String> {
    let mcp = config
        .mcp
        .clone()
        .ok_or("serve requires an [mcp] section; see stagecoach.example.toml")?;
    mcp.validate()?;
    let verifier = Arc::new(JwtVerifier::new(&mcp)?);
    let store = SqliteStore::open(&config.database).map_err(|e| e.to_string())?;
    let mut dispatcher = Core::new(Himalaya::new(config.backend()), store, config.folders)
        .with_policy(config.auto_move, config.scorer.is_some());
    if config.matters.enabled {
        dispatcher = dispatcher
            .with_list_groups(config.matters.groups)
            .with_matters(
                config.mem,
                config
                    .classifier
                    .map(|c| c.owner_addresses)
                    .unwrap_or_default(),
            );
    }
    if let Some(calendar) = config.calendar {
        let lists = calendar.lists();
        let backend =
            stagecoach_calendula::Calendula::new(calendar.backend()).map_err(|e| e.to_string())?;
        dispatcher = dispatcher
            .with_calendar(Box::new(backend), calendar.timezone)
            .with_todo_lists(lists.todo, lists.waiting, lists.mail_link);
    }
    let dispatcher = Arc::new(dispatcher);
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .map_err(|_| "cannot create MCP runtime; check available system resources")?;
    runtime.block_on(async move {
        let mut terminate =
            tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
                .map_err(|_| "cannot install MCP shutdown handler")?;
        server::serve(mcp, dispatcher, verifier, async move {
            tokio::select! {
                _ = tokio::signal::ctrl_c() => {},
                _ = terminate.recv() => {},
            }
        })
        .await
    })
}
