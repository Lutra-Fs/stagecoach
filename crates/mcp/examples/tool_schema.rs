fn main() {
    let mut result = rmcp::model::ListToolsResult::default();
    result.tools = stagecoach_mcp::registry::registry()
        .iter()
        .map(|f| f.tool())
        .collect();
    result.ttl_ms = Some(3_600_000);
    result.cache_scope = Some(rmcp::model::CacheScope::Public);
    println!("{}", serde_json::to_string_pretty(&result).unwrap());
}
