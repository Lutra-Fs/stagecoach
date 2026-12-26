use serde_json::json;
use stagecoach_himalaya::{Config, Himalaya};
use stagecoach_mcp::core::{Core, Ctx};
use stagecoach_store::SqliteStore;
#[path = "../../himalaya/tests/smtp.rs"]
mod smtp;
#[test]
fn configured_backend_sends_exact_edited_content_once_after_confirmation() {
    let secret = tempfile::NamedTempFile::new().unwrap();
    std::fs::write(secret.path(), "owner@example.test\nfixture\n").unwrap();
    let (smtp_port, calls) = smtp::smtp(false);
    let backend = Himalaya::new(Config {
        imap_host: "127.0.0.1".into(),
        smtp_host: Some("127.0.0.1".into()),
        smtp_port,
        secret_file: secret.path().into(),
        ..Default::default()
    });
    let core = Core::new(backend, SqliteStore::in_memory().unwrap(), vec![]);
    let ctx = Ctx::new("owner");
    let p = core
        .send(
            json!({"to":"a@example.test","subject":"Hello","body":"First"}),
            &ctx,
        )
        .unwrap();
    assert!(calls.lock().unwrap().is_empty());
    let id = p["pending_id"].as_str().unwrap();
    let token = core.confirmation_preview("owner", id).unwrap().1;
    let p = core
        .apply(
            json!({"pending_id":id,"card_token":token,"action":"edit","body":"Edited"}),
            &ctx,
        )
        .unwrap();
    let id = p["pending_id"].as_str().unwrap();
    let token = core.confirmation_preview("owner", id).unwrap().1;
    let a = json!({"pending_id":id,"card_token":token,"action":"confirm"});
    assert_eq!(core.apply(a.clone(), &ctx).unwrap()["state"], "confirmed");
    assert!(core.apply(a, &ctx).is_err());
    let calls = calls.lock().unwrap();
    assert_eq!(calls.len(), 1);
    assert!(calls[0].ends_with("\r\n\r\nEdited\r\n.\r\n"));
}
