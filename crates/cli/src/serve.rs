use crate::config::Config;
use stagecoach_mcp::{auth::JwtVerifier, server};
use stagecoach_store::SqliteStore;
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
    let dispatcher = Arc::new(config.build_core(store)?);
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
