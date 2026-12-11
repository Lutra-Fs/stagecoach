use crate::support;
use serde_json::json;
use stagecoach_journal::testing::FakeMail;
use stagecoach_mcp::core::Core;
use stagecoach_store::SqliteStore;
use std::sync::Arc;
use support::*;

#[test]
fn small_change_responses_do_not_evict_an_unread_continuation() {
    let c = Arc::new(Core::new(
        FakeMail::new([]),
        SqliteStore::in_memory().unwrap(),
        vec![],
    ));
    let first = call(
        &c,
        "query",
        json!({"source":"return 'x'.repeat(60000);"}),
        &ctx(),
    )
    .unwrap();
    let next = &first["next"];
    assert!(next["args"]["_page"].is_string());
    for _ in 0..65 {
        let response = call(&c, "changes", json!({}), &ctx()).unwrap();
        assert_eq!(response["truncated"], false);
        let response = call(&c, "status", json!({}), &ctx()).unwrap();
        assert_eq!(response["truncated"], false);
    }
    let page = call(
        &c,
        next["tool"].as_str().unwrap(),
        next["args"].clone(),
        &ctx(),
    )
    .unwrap();
    assert_eq!(page["view"], "fragment");
    assert!(page["value"].as_str().unwrap().contains('x'));
}
