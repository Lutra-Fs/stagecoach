use serde_json::json;
use stagecoach_himalaya::{CommandOutput, CommandRunner, Config, Himalaya};
use stagecoach_mcp::core::{Core, Ctx};
use stagecoach_store::SqliteStore;
use stagecoach_types::BackendError;
use std::{
    collections::VecDeque,
    path::Path,
    sync::{Arc, Mutex},
    time::Duration,
};

struct FakeRunner {
    calls: Arc<Mutex<Vec<Vec<String>>>>,
    outputs: Mutex<VecDeque<&'static str>>,
}
impl CommandRunner for FakeRunner {
    fn run(&self, _: &Path, args: &[String], _: Duration) -> Result<CommandOutput, BackendError> {
        self.calls.lock().unwrap().push(args.to_vec());
        Ok(CommandOutput {
            exit_code: Some(0),
            stdout: self
                .outputs
                .lock()
                .unwrap()
                .pop_front()
                .expect("unexpected CLI call")
                .as_bytes()
                .to_vec(),
            stderr: vec![],
        })
    }
}
#[test]
fn configured_backend_sends_exact_edited_content_once_after_confirmation() {
    let calls = Arc::new(Mutex::new(vec![]));
    let backend=Himalaya::with_runner(Config::default(),FakeRunner {calls:calls.clone(),outputs:Mutex::new([r#"{"capabilities":[{"name":"message.read","backend":"imap","level":"full"},{"name":"message.add","backend":"imap","level":"full"},{"name":"submit","backend":"smtp","level":"full"}]}"#,r#"{"sent":true,"queued":false}"#].into())});
    let core = Core::new(backend, SqliteStore::in_memory().unwrap(), vec![]);
    let ctx = Ctx::new("owner");
    let p = core
        .send(
            json!({"to":"a@example.org","subject":"Hello","body":"First"}),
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
    assert_eq!(calls.len(), 2);
    assert!(calls[1].contains(&"--body=Edited".into()));
}
