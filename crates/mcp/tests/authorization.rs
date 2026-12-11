use crate::support;
use stagecoach_journal::testing::FakeMail;
use stagecoach_mcp::{core::Core, registry::ActInput, run};
use stagecoach_store::SqliteStore;
use stagecoach_types::Store;
use std::sync::Arc;
use support::{ctx, message};

#[test]
fn marked_mail_moves_through_act_and_run_and_keeps_its_mark() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("state.db");
    let store = SqliteStore::open(&path).unwrap();
    let mail = message(1);
    let key = mail.envelope.key.clone();
    store.set_hands_off(&key, 1).unwrap();
    let core = Arc::new(Core::new(FakeMail::new([mail]), store, vec![]));
    let archive = core
        .act(
            ActInput::Archive {
                keys: vec![key.0.clone()],
                folder: "Inbox".into(),
            },
            &ctx(),
        )
        .unwrap();
    assert_eq!(archive["changes"][0]["state"], "executed");
    let result = run::execute(
        core,
        "return await mail.act({action:'move',keys:['1@fixture'],folder:'Archive',to:'Inbox'});",
        &ctx(),
        false,
    );
    assert!(result.error.is_none(), "{:?}", result.error);
    let store = SqliteStore::open(path).unwrap();
    let last = store.last_move(&key).unwrap().unwrap();
    assert_eq!(last.state, stagecoach_types::MoveState::Executed);
    assert_eq!(last.to, "Inbox");
    assert!(store.is_hands_off(&key).unwrap());
}
