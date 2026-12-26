use crate::common::{completion, Server};
use serde_json::{json, Value};
use stagecoach_cli::config::Config;
use stagecoach_store::SqliteStore;
use stagecoach_types::*;
use std::{
    fs,
    os::unix::fs::PermissionsExt,
    path::Path,
    process::{Command, Output},
};

mod matter_actions;

pub(crate) fn command(dir: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_stagecoach"))
        .current_dir(dir)
        .args(args)
        .output()
        .unwrap()
}

fn setup(empty: bool) -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    fs::write(
        dir.path().join("stagecoach.toml"),
        r#"
database = "state.db"
folders = ["Finance"]
batch_cap = 3
[himalaya]
binary = "./himalaya-fake"
account = "fixture"
timeout_seconds = 5
[auto_move]
folders = ["Finance"]
"#,
    )
    .unwrap();
    fs::write(dir.path().join("envelopes.json"), if empty { r#"{"envelopes":[],"errors":[],"nextPage":null,"total":0}"# } else {
        r#"{"envelopes":[{"id":"1","messageId":"<one@example.test>","date":"2026-11-15T00:00:00Z","from":[{"email":"sender@example.test"}],"subject":"promotion","flags":[{"iana":"seen"}],"hasAttachment":false}],"errors":[],"nextPage":null,"total":1}"#
    }).unwrap();
    fs::write(
        dir.path().join("message.json"),
        r#"{"text":"body","html":null,"parts":[]}"#,
    )
    .unwrap();
    let script = dir.path().join("himalaya-fake");
    fs::write(&script, include_str!("../fixtures/himalaya.py")).unwrap();
    fs::set_permissions(&script, fs::Permissions::from_mode(0o700)).unwrap();
    dir
}
/// An Inbox-to-Archive intent as the sync and the tests record it.
fn intent<'a>(key: &'a MailKey, via: &'a str, at: i64) -> MoveIntent<'a> {
    MoveIntent {
        key,
        from: INBOX,
        to: ARCHIVE,
        via,
        at,
        set_id: None,
        label: None,
    }
}
fn configure_classifier(dir: &Path, url: &str, allow: bool) {
    let file = dir.join("stagecoach.toml");
    let old = fs::read_to_string(&file).unwrap();
    fs::write(file, format!("allow_writes = {allow}\n{old}\n[classifier]\nbase_url={url:?}\nmodel='fixture-model'\nkey_file='dummy.key'\npolicy_file='policy.md'\ntimeout_seconds=2\n")).unwrap();
    fs::write(
        dir.join("policy.md"),
        "Classify this synthetic test message.",
    )
    .unwrap();
    fs::write(dir.join("dummy.key"), "dummy-token").unwrap();
    fs::set_permissions(dir.join("dummy.key"), fs::Permissions::from_mode(0o600)).unwrap();
}
fn append_config(dir: &Path, text: &str) {
    use std::io::Write;
    fs::OpenOptions::new()
        .append(true)
        .open(dir.join("stagecoach.toml"))
        .unwrap()
        .write_all(text.as_bytes())
        .unwrap();
}
fn value(output: Output, expected_code: i32) -> Value {
    assert_eq!(
        output.status.code(),
        Some(expected_code),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    serde_json::from_slice(&output.stdout).unwrap()
}

/// Without a classifier a dry run still lists the inbox and reports the gap: through the
/// configured account and backend without marking or moving anything or opening a database;
/// on an empty inbox without hiding behind `seen=0`; and as one JSON object carrying the
/// exit code, with a configured webhook that is never called and nothing cached.
#[test]
fn dry_run_uses_configured_local_backend_and_reports_missing_classifier() {
    let dir = setup(false);
    let output = command(
        dir.path(),
        &["sync", "--dry-run", "--config", "stagecoach.toml"],
    );
    assert_eq!(output.status.code(), Some(1));
    let stdout = String::from_utf8(output.stdout).unwrap();
    assert!(stdout.contains("seen=1"), "{stdout}");
    assert!(stdout.contains("executed=0"));
    assert!(String::from_utf8_lossy(&output.stderr).contains("no classifier configured"));
    let calls = fs::read_to_string(dir.path().join("calls")).unwrap();
    assert!(calls.contains("--account=fixture"));
    assert!(calls.contains("message read"));
    assert!(!calls.contains("--seen") && !calls.contains("message move"));
    assert!(!dir.path().join("state.db").exists());
    let dir = setup(true);
    let output = command(dir.path(), &["sync", "--dry-run"]);
    assert_eq!(output.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&output.stdout).contains("seen=0"));
    assert!(String::from_utf8_lossy(&output.stderr).contains("no classifier configured"));
    append_config(dir.path(), "\n[notify]\nbackend='webhook'\nurl='http://127.0.0.1:1'\nstate_file='alerts.json'\nwindow_seconds=30\ntimeout_seconds=1\n");
    let reply = value(command(dir.path(), &["sync", "--dry-run", "--json"]), 1);
    assert_eq!(reply["seen"], 0, "{reply}");
    assert_eq!(reply["exit_code"], 1);
    assert_eq!(reply["service_failure"], "no classifier configured");
    assert!(!dir.path().join("alerts.json").exists());
    // With existing state the same failure is reported in JSON and poisons nothing.
    let dir = setup(false);
    let path = dir.path().join("state.db");
    drop(SqliteStore::open(&path).unwrap());
    let reply = value(command(dir.path(), &["sync", "--dry-run", "--json"]), 1);
    assert_eq!(reply["service_failure"], "no classifier configured");
    assert_eq!(
        (reply["seen"].as_u64(), reply["executed"].as_u64()),
        (Some(1), Some(0))
    );
    assert_eq!(reply["exit_code"], 1);
    let store = SqliteStore::open_read_only(&path).unwrap();
    assert!(store
        .verdict(&MailKey("one@example.test".into()))
        .unwrap()
        .is_none());
    assert!(store.recent_moves(10).unwrap().is_empty());
}

/// `status` reports the protective state — the open intent, the unjudgeable verdict with its
/// retry time, the recent moves newest-first with the ids undo takes — in JSON and in text,
/// without touching the mailbox; the retired `moves` command and malformed undo arguments fail.
#[test]
fn status_reports_protective_state_and_recent_move_ids_without_mailbox_access() {
    let dir = setup(false);
    let store = SqliteStore::open(dir.path().join("state.db")).unwrap();
    let key = MailKey("one@example.test".into());
    let id = store.begin_move(intent(&key, "sync", 0), None).unwrap();
    store
        .put_verdict(&Verdict {
            score: None,
            key,
            body: VerdictBody::Unjudgeable {
                error: "invalid twice".into(),
                fail_count: 2,
                retry_after: 1234,
            },
            model: "fixture".into(),
            policy: "p1".into(),
            at: 0,
        })
        .unwrap();
    let output = command(dir.path(), &["status", "--json"]);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let state: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(state["unjudgeable"][0]["body"]["retry_after"], 1234);
    assert_eq!(state["open_intents"][0]["id"], id);
    assert_eq!(state["recent_moves"][0]["state"], "intent");
    assert_eq!(
        store.get_move(id).unwrap().unwrap().state,
        MoveState::Intent
    );
    assert_eq!(state["recent_moves"].as_array().unwrap().len(), 1);
    assert!(!dir.path().join("calls").exists());
    let dir = setup(true);
    let store = SqliteStore::open(dir.path().join("state.db")).unwrap();
    let first = store
        .begin_move(intent(&MailKey("first".into()), "test", 1), None)
        .unwrap();
    let second = store
        .begin_move(intent(&MailKey("second".into()), "test", 2), None)
        .unwrap();
    store.finish_move(first, MoveState::Executed).unwrap();
    store.finish_move(second, MoveState::Executed).unwrap();
    let result = value(command(dir.path(), &["status", "--json"]), 0);
    assert_eq!(result["recent_moves"][0]["id"], second);
    assert_eq!(result["recent_moves"][1]["id"], first);
    assert!(!command(dir.path(), &["moves"]).status.success());
    let output = command(dir.path(), &["status"]);
    assert!(output.status.success());
    let text = String::from_utf8(output.stdout).unwrap();
    assert!(text.contains("Open intents:\n  none\n"));
    let recent = text.split_once("Recent moves:\n").unwrap().1;
    assert!(recent.contains(&format!("#{second} second: Inbox -> Archive (executed)")));
    assert!(
        recent.find(&format!("#{second} ")).unwrap() < recent.find(&format!("#{first} ")).unwrap()
    );
    let rejected = value(command(dir.path(), &["undo", "999", "--json"]), 1);
    assert_eq!(rejected["state"], "rejected");
    assert!(!dir.path().join("calls").exists());
    for args in [
        vec!["moves", "--limit", "-1"],
        vec!["undo"],
        vec!["undo", "0"],
    ] {
        assert!(!command(dir.path(), &args).status.success());
    }
}

/// Configuration is explicit: defaults, relative paths, the folder allowlist and every
/// validation reject a misspelled key, an unsafe destination or a malformed URL, with or
/// without a classifier; and the shipped example loads.
#[test]
fn config_defaults_paths_validation_and_example_are_explicit() {
    let dir = setup(false);
    let file = dir.path().join("stagecoach.toml");
    let config = Config::load(Some(&file)).unwrap();
    assert_eq!(config.database, dir.path().join("state.db"));
    assert_eq!(config.batch_cap, 3);
    assert_eq!(config.auto_move.classes, ["merchant_promotion"]);
    assert!(config.auto_move.require_seen);
    assert_eq!(config.backend().account.as_deref(), Some("fixture"));
    for invalid in [
        "batch_cap = 0",
        "batch_cp = 3",
        "[classifier]\nmodel='x'",
        "[himalaya]\ntimeout_seconds=0",
        "[auto_move]\nscore_low=0.9\nscore_high=0.2",
        "[auto_move]\nfolders=['Unknown']",
        "[auto_move]\nrequire_seem=false",
    ] {
        fs::write(&file, invalid).unwrap();
        assert!(Config::load(Some(&file)).is_err(), "{invalid}");
    }
    fs::write(&file, "[auto_move]\nrequire_seen=false\nclasses=[]").unwrap();
    let config = Config::load(Some(&file)).unwrap();
    assert!(!config.auto_move.require_seen);
    assert!(config.auto_move.classes.is_empty());
    let dir = setup(false);
    configure_classifier(dir.path(), "http://127.0.0.1:1", false);
    let file = dir.path().join("stagecoach.toml");
    let original = fs::read_to_string(&file).unwrap();
    for text in [
        original.replace("allow_writes = false", "allow_write = true"),
        original.replace("timeout_seconds=2", "timeout_seconds=0"),
        original.replace("timeout_seconds=2", "timeout_seconds=2\nbody_chars=0"),
        original.replace("timeout_seconds=2", "timeout_seconds=2\nfolders=['Trash']"),
        original.replace("[auto_move]", "[auto_move]\nclasses=['typo']"),
        original.replace("folders = [\"Finance\"]", "folders = [\"Trash\"]"),
        original.replace("folders = [\"Finance\"]", "folders = [\"INBOX\"]"),
        original.replace("http://127.0.0.1:1", "http://[invalid"),
    ] {
        fs::write(&file, &text).unwrap();
        assert!(
            Config::load(Some(&file)).is_err(),
            "{}",
            text.lines().last().unwrap()
        );
    }
    let dir = setup(true);
    configure_classifier(dir.path(), "http://127.0.0.1:1", false);
    append_config(dir.path(), "[scorer]\nbase_url='http://127.0.0.1:1'\nkey_file='score.key'\n[notify]\nbackend='command'\nprogram='./scripts/notify'\n");
    let config = Config::load(Some(&dir.path().join("stagecoach.toml"))).unwrap();
    let c = config.classifier.as_ref().unwrap();
    assert_eq!(c.key_file, dir.path().join("dummy.key"));
    assert_eq!(c.policy_file, dir.path().join("policy.md"));
    assert_eq!(c.body_chars, 8000);
    assert_eq!(
        config.scorer.as_ref().unwrap().key_file,
        dir.path().join("score.key")
    );
    assert_eq!(config.scorer.as_ref().unwrap().model, "jev-latest");
    assert_eq!(
        config.notify.state_file,
        dir.path().join("notify-state.json")
    );
    let stagecoach_notify::Backend::Command { program } = &config.notify.backend else {
        panic!("command backend expected")
    };
    assert_eq!(program, &dir.path().join("./scripts/notify"));
    let example = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../stagecoach.example.toml");
    let config = Config::load(Some(&example)).unwrap();
    assert!(!config.allow_writes);
    assert!(config.classifier.is_some());
    assert!(config.scorer.is_none());
}

#[test]
fn bad_arguments_and_missing_config_fail_before_any_backend_call() {
    let dir = setup(false);
    for args in [
        vec!["sync", "--dry-run", "--config"],
        vec!["status", "--dry-run"],
        vec!["sync", "--dry-run", "--config", "missing.toml"],
        vec!["sync", "--dry-run", "--dry-run"],
    ] {
        assert!(!command(dir.path(), &args).status.success());
    }
    assert!(!dir.path().join("calls").exists());
    assert!(command(dir.path(), &["--help"]).status.success());
}

/// A writable sync needs both the classifier and `allow_writes`: any other combination is
/// refused before the backend, the database, its lock or the notifier is touched, in JSON and
/// in text.
#[test]
fn write_gate_requires_both_settings_before_any_io() {
    for (classifier, allow, json) in [
        (false, false, true),
        (false, true, true),
        (true, false, true),
        (false, false, false),
    ] {
        let dir = setup(false);
        if classifier {
            configure_classifier(dir.path(), "http://127.0.0.1:1", allow);
            fs::remove_file(dir.path().join("policy.md")).unwrap();
            fs::remove_file(dir.path().join("dummy.key")).unwrap();
        } else {
            let file = dir.path().join("stagecoach.toml");
            let old = fs::read_to_string(&file).unwrap();
            fs::write(file, format!("allow_writes = {allow}\n{old}")).unwrap();
        }
        let output = command(
            dir.path(),
            if json {
                &["sync", "--json"][..]
            } else {
                &["sync"][..]
            },
        );
        assert_eq!(output.status.code(), Some(1));
        let said = format!(
            "{}{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(said.contains("requires --dry-run"), "{said}");
        if json {
            let reply: Value = serde_json::from_slice(&output.stdout).unwrap();
            assert!(reply["error"].as_str().unwrap().contains("[classifier]"));
            assert!(reply["error"]
                .as_str()
                .unwrap()
                .contains("allow_writes = true"));
        }
        for name in ["calls", "state.db", "state.db.lock", "notify-state.json"] {
            assert!(!dir.path().join(name).exists(), "{name}");
        }
    }
}

/// A configured dry run judges and plans through the classifier's documented request, and
/// changes nothing: not one byte of the database, not the pending intent already recorded,
/// not the notifier.
#[test]
fn configured_dry_run_judges_and_plans_without_persisting_or_notifying() {
    let dir = setup(false);
    let server = Server::new(vec![completion(Some("Finance"))]);
    configure_classifier(dir.path(), &server.url, false);
    let notifier = Server::new(vec![]);
    append_config(
        dir.path(),
        &format!(
            "\n[notify]\nbackend='webhook'\nurl={:?}\nstate_file='alerts.json'\n",
            notifier.url
        ),
    );
    let store = SqliteStore::open(dir.path().join("state.db")).unwrap();
    store
        .put_setting("last_run", "{\"marker\":\"earlier\"}")
        .unwrap();
    let pending = store
        .begin_move(intent(&MailKey("one@example.test".into()), "sync", 0), None)
        .unwrap();
    drop(store);
    let before = fs::read(dir.path().join("state.db")).unwrap();
    let reply = value(
        command(dir.path(), &["sync", "--dry-run", "--verbose", "--json"]),
        0,
    );
    assert_eq!(reply["judged"], 1);
    assert_eq!(reply["planned_moves"], 1);
    assert_eq!(reply["executed"], 0);
    assert_eq!(reply["plan"][0]["decision"]["to"], "Finance");
    assert_eq!(before, fs::read(dir.path().join("state.db")).unwrap());
    let store = SqliteStore::open_read_only(dir.path().join("state.db")).unwrap();
    assert!(store
        .verdict(&MailKey("one@example.test".into()))
        .unwrap()
        .is_none());
    assert_eq!(
        store.get_setting("last_run").unwrap().as_deref(),
        Some("{\"marker\":\"earlier\"}")
    );
    assert_eq!(store.recent_moves(10).unwrap().len(), 1);
    assert_eq!(
        store.get_move(pending).unwrap().unwrap().state,
        MoveState::Intent
    );
    assert!(!fs::read_to_string(dir.path().join("calls"))
        .unwrap()
        .contains("message move"));
    assert!(!dir.path().join("alerts.json").exists());
    let requests = server.finish();
    assert!(requests[0].0.starts_with("POST /chat/completions "));
    assert_eq!(requests[0].1["model"], "fixture-model");
    assert_eq!(
        requests[0].1["response_format"]["json_schema"]["schema"]["properties"]["folder"]["enum"],
        json!(["Finance", null])
    );
    assert!(notifier.finish().is_empty());
}

/// A writable sync moves the mail; undo then records a distinct, durable reversal set that
/// names the original move, restores the Inbox and lets the next sync leave the mail alone.
#[test]
fn writable_cli_moves_then_undo_protects_against_next_sync() {
    let dir = setup(false);
    let server = Server::new(vec![completion(None)]);
    configure_classifier(dir.path(), &server.url, true);
    let reply = value(command(dir.path(), &["sync", "--json"]), 0);
    assert_eq!(reply["judged"], 1);
    assert_eq!(reply["executed"], 1);
    assert_eq!(
        fs::read_to_string(dir.path().join("location")).unwrap(),
        ARCHIVE
    );
    server.finish();
    let status = value(command(dir.path(), &["status", "--json"]), 0);
    assert_eq!(status["classifier"], "configured");
    assert_eq!(status["last_run"]["executed"], 1);
    assert_eq!(status["last_run"]["exit_code"], 0);
    assert!(status["last_run"]["completed_at"].as_u64().unwrap() > 0);
    assert!(status["last_run"].get("plan").is_none());
    let id = status["recent_moves"][0]["id"].as_i64().unwrap();
    let source = status["recent_moves"][0]["set_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let config_path = dir.path().join("stagecoach.toml");
    let original = fs::read_to_string(&config_path).unwrap();
    fs::write(
        &config_path,
        original
            .replace("allow_writes = true", "allow_writes = false")
            .split("[classifier]")
            .next()
            .unwrap(),
    )
    .unwrap();
    // Undo is an explicit recovery action, available even if automatic sync is disabled.
    let undone = value(command(dir.path(), &["undo", &id.to_string(), "--json"]), 0);
    assert_eq!(undone["state"], "executed");
    assert_eq!(
        fs::read_to_string(dir.path().join("location")).unwrap(),
        INBOX
    );
    let store = SqliteStore::open_read_only(dir.path().join("state.db")).unwrap();
    let reverse = undone["set_id"].as_str().unwrap();
    assert_ne!(Some(reverse), Some(source.as_str()));
    let rows = store.changes(Some(reverse), "owner").unwrap();
    let [ChangeRecord::Move(row)] = rows.as_slice() else {
        panic!("one reversal move expected")
    };
    assert_eq!(row.reverses, Some(id));
    assert!(row.label.as_deref().unwrap().starts_with("Undo, "));
    assert_eq!(undone["move_id"], row.id);
    assert_eq!(
        store.get_move(id).unwrap().unwrap().undone_by,
        undone["move_id"].as_i64()
    );
    fs::write(&config_path, original).unwrap();
    let next = value(command(dir.path(), &["sync", "--verbose", "--json"]), 0);
    assert_eq!(next["judged"], 0);
    assert_eq!(next["executed"], 0);
    assert_eq!(next["plan"][0]["decision"]["verdict"], "hands_off");
    assert!(store
        .is_hands_off(&MailKey("one@example.test".into()))
        .unwrap());
}

#[test]
fn classifier_http_status_controls_immediate_failure_or_outage_counting() {
    for (status, exit, streak) in [(403, 1, 0), (404, 1, 0), (408, 0, 1), (503, 0, 1)] {
        let dir = setup(false);
        let server = Server::new(vec![(status, json!({"error":"fixture"}))]);
        configure_classifier(dir.path(), &server.url, true);
        let report = value(command(dir.path(), &["sync", "--json"]), exit);
        assert_eq!(
            report["consecutive_service_failures"], streak,
            "HTTP {status}"
        );
        assert!(report["service_failure"].is_string());
        assert_eq!(report["unjudgeable"], 0);
        assert_eq!(report["executed"], 0);
        assert_eq!(server.finish().len(), 1);
    }
}

#[test]
fn classifier_alerts_every_third_run_and_recovers_once() {
    let dir = setup(false);
    let mut replies = vec![(503, json!({"error":"outage"})); 6];
    replies.push(completion(None));
    let classifier = Server::new(replies);
    let notifier = Server::new(vec![(200, json!({})); 3]);
    configure_classifier(dir.path(), &classifier.url, true);
    append_config(
        dir.path(),
        &format!(
            "\n[notify]\nbackend='webhook'\nurl={:?}\nstate_file='alerts.json'\n",
            notifier.url
        ),
    );
    for count in 1..=6 {
        let report = value(
            command(dir.path(), &["sync", "--json"]),
            i32::from(count % 3 == 0),
        );
        assert_eq!(report["consecutive_service_failures"], count);
        assert_eq!(
            report["warnings"].as_array().unwrap().len(),
            usize::from(count % 3 != 0)
        );
        assert!(report["service_failure"].is_string());
        assert_eq!(report["judged"], 0);
        assert_eq!(report["executed"], 0);
        assert_eq!(report["unjudgeable"], 0);
    }
    let store = SqliteStore::open_read_only(dir.path().join("state.db")).unwrap();
    assert!(store
        .verdict(&MailKey("one@example.test".into()))
        .unwrap()
        .is_none());
    assert!(store.recent_moves(10).unwrap().is_empty());
    let status = value(command(dir.path(), &["status", "--json"]), 0);
    assert_eq!(status["last_run"]["service_failed"], true);
    assert_eq!(status["last_run"]["exit_code"], 1);
    assert_eq!(status["last_run"]["consecutive_service_failures"], 6);
    for _ in 0..2 {
        let report = value(command(dir.path(), &["sync", "--json"]), 0);
        assert_eq!(report["consecutive_service_failures"], 0);
    }
    assert_eq!(classifier.finish().len(), 7);
    let titles: Vec<_> = notifier
        .finish()
        .into_iter()
        .map(|(_, v)| v["title"].clone())
        .collect();
    assert_eq!(
        titles,
        vec![
            "Sync service failure",
            "Sync service failure",
            "Sync classifier recovered"
        ]
    );
}

#[test]
fn scorer_is_called_for_cached_verdict_and_fails_closed() {
    for (response, reason, planned) in [
        (
            (200, json!({"answers":{"owes_step":{"noul":0.1}}})),
            None,
            1,
        ),
        (
            (200, json!({"answers":{"owes_step":{"noul":0.9}}})),
            Some("maybe_todo"),
            0,
        ),
        ((503, json!({"error":"outage"})), Some("unsure"), 0),
    ] {
        let dir = setup(false);
        configure_classifier(dir.path(), "http://127.0.0.1:1", true);
        let scorer = Server::new(vec![response]);
        append_config(
            dir.path(),
            &format!(
                "\n[scorer]\nbase_url={:?}\nkey_file='dummy.key'\ntimeout_seconds=2\n",
                scorer.url
            ),
        );
        let config = Config::load(Some(&dir.path().join("stagecoach.toml"))).unwrap();
        let judge = config.judge().unwrap().expect("fixture has a classifier");
        let store = SqliteStore::open(&config.database).unwrap();
        store
            .put_verdict(&Verdict {
                score: None,
                key: MailKey("one@example.test".into()),
                body: VerdictBody::Judged {
                    kind: Kind::Reference,
                    folder: None,
                    content_class: "merchant_promotion".into(),
                    suggest_delete: true,
                    next_step: String::new(),
                    deadline: None,
                    events: vec![],
                    attachment_unread: false,
                },
                model: judge.model(),
                policy: judge.policy_hash(),
                at: 0,
            })
            .unwrap();
        let reply = value(
            command(dir.path(), &["sync", "--dry-run", "--verbose", "--json"]),
            0,
        );
        assert_eq!(reply["judged"], 0);
        assert_eq!(reply["planned_moves"], planned);
        if let Some(reason) = reason {
            assert_eq!(reply["plan"][0]["decision"]["reason"], reason);
        }
        if reason == Some("unsure") {
            assert!(reply["alerts"]
                .as_array()
                .unwrap()
                .iter()
                .any(|a| a[0] == "Scorer unavailable"));
        }
        let requests = scorer.finish();
        assert!(requests[0].0.starts_with("POST /systemone "));
        assert_eq!(requests[0].1["model"], "jev-latest");
        assert!(store.recent_moves(10).unwrap().is_empty());
        assert!(!dir.path().join("notify-state.json").exists());
    }
}

#[test]
fn classifier_startup_and_key_failures_are_loud_without_caching() {
    for missing in ["policy.md", "dummy.key"] {
        let dir = setup(false);
        configure_classifier(dir.path(), "http://127.0.0.1:1", true);
        fs::remove_file(dir.path().join(missing)).unwrap();
        let report = value(command(dir.path(), &["sync", "--json"]), 1);
        assert!(report["service_failure"].is_string());
        assert_eq!(report["executed"], 0);
        assert!(dir.path().join("notify-state.json").exists());
        let store = SqliteStore::open_read_only(dir.path().join("state.db")).unwrap();
        assert!(store
            .verdict(&MailKey("one@example.test".into()))
            .unwrap()
            .is_none());
        assert!(store.get_setting("last_run").unwrap().is_some());
    }
}

#[test]
fn empty_configured_inbox_succeeds_without_contacting_classifier() {
    let dir = setup(true);
    configure_classifier(dir.path(), "http://127.0.0.1:1", false);
    let reply = value(
        command(dir.path(), &["sync", "--dry-run", "--verbose", "--json"]),
        0,
    );
    assert!(reply["service_failure"].is_null());
    assert_eq!(reply["seen"], 0);
    assert_eq!(reply["judged"], 0);
    assert!(!dir.path().join("state.db").exists());
    fs::remove_file(dir.path().join("dummy.key")).unwrap();
    let unavailable = value(command(dir.path(), &["sync", "--dry-run", "--json"]), 1);
    assert!(unavailable["service_failure"]
        .as_str()
        .unwrap()
        .contains("API key"));
    fs::remove_file(dir.path().join("policy.md")).unwrap();
    let status = value(command(dir.path(), &["status", "--json"]), 0);
    assert_eq!(status["classifier"], "configured");
    assert!(status["last_run"].is_null());
    assert!(!dir.path().join("state.db").exists());
}

#[test]
fn invalid_model_content_is_cached_with_backoff_and_reported_by_status() {
    let dir = setup(false);
    let reply = (
        200,
        json!({"choices":[{"message":{"content":"invalid output"}}]}),
    );
    let classifier = Server::new(vec![reply.clone(), reply]);
    configure_classifier(dir.path(), &classifier.url, true);
    let report = value(command(dir.path(), &["sync", "--json"]), 1);
    assert_eq!(report["unjudgeable"], 1);
    assert!(report["service_failure"].is_null());
    assert_eq!(report["executed"], 0);
    assert_eq!(classifier.finish().len(), 2);
    let status = value(command(dir.path(), &["status", "--json"]), 0);
    assert_eq!(status["unjudgeable"][0]["body"]["fail_count"], 1);
    assert!(status["unjudgeable"][0]["body"]["error"]
        .as_str()
        .unwrap()
        .contains("invalid model output twice"));
    assert!(
        status["unjudgeable"][0]["body"]["retry_after"]
            .as_i64()
            .unwrap()
            > status["unjudgeable"][0]["at"].as_i64().unwrap()
    );
    let next = value(command(dir.path(), &["sync", "--verbose", "--json"]), 0);
    assert_eq!(next["attempts"], 0);
    assert_eq!(next["executed"], 0);
}

/// An automatic set id goes through the CLI: every message returns to the Inbox under the
/// CLI's name in one durable reversal set, a replay writes nothing, and an unknown set is a
/// harmless no-op.
#[test]
fn cli_undo_accepts_automatic_set_id_and_restores_both_messages() {
    let dir = setup(false);
    let path = dir.path().join("envelopes.json");
    let mut envelopes: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    let mut second = envelopes["envelopes"][0].clone();
    second["id"] = json!("2");
    second["messageId"] = json!("<two@example.test>");
    envelopes["envelopes"].as_array_mut().unwrap().push(second);
    envelopes["total"] = json!(2);
    fs::write(path, envelopes.to_string()).unwrap();
    fs::write(
        dir.path().join("locations.json"),
        json!({"1": INBOX, "2": INBOX}).to_string(),
    )
    .unwrap();
    let server = Server::new(vec![completion(None), completion(None)]);
    configure_classifier(dir.path(), &server.url, true);
    assert_eq!(
        value(command(dir.path(), &["sync", "--json"]), 0)["executed"],
        2
    );
    server.finish();
    let store = SqliteStore::open_read_only(dir.path().join("state.db")).unwrap();
    let originals = store.recent_moves(10).unwrap();
    assert_eq!(originals.len(), 2);
    let set = originals[0].set_id.as_deref().unwrap();
    assert_eq!(originals[1].set_id.as_deref(), Some(set));
    let result = value(command(dir.path(), &["undo", set, "--json"]), 0);
    assert_eq!(result["incomplete"], false);
    assert_eq!(result["changes"].as_array().unwrap().len(), 2);
    let reverse_set = result["set_id"].as_str().unwrap();
    assert_ne!(reverse_set, set);
    let positions: Value =
        serde_json::from_slice(&fs::read(dir.path().join("locations.json")).unwrap()).unwrap();
    assert_eq!(positions, json!({"1": INBOX, "2": INBOX}));
    for original in &originals {
        assert!(store
            .get_move(original.id)
            .unwrap()
            .unwrap()
            .undone_by
            .is_some());
    }
    let reversals = store.changes(Some(reverse_set), "cli").unwrap();
    assert_eq!(reversals.len(), 2);
    assert!(reversals
        .iter()
        .all(|r| matches!(r, ChangeRecord::Move(m) if m.via == "cli")));
    let text = stagecoach_cli::output::human("undo", &result);
    assert!(!text.contains("move null"));
    let replay = value(command(dir.path(), &["undo", set, "--json"]), 0);
    assert!(replay["changes"].as_array().unwrap().is_empty());
    assert_eq!(store.recent_moves(10).unwrap().len(), 4);
    assert!(command(dir.path(), &["undo", "missing-set", "--json"])
        .status
        .success());
}

#[test]
fn config_faults_never_quote_values() {
    let dir = tempfile::tempdir().unwrap();
    for (text, wants) in [
        (
            "[classifier]\nowner_addresses = \"private-owner@example.test\"\n",
            "line 2: invalid",
        ),
        (
            "[classifier]\nowner_addresses = [\"private-owner@example.test\"\nx = 1\n",
            "invalid",
        ),
        (
            "# private-owner@example.test\nnot_a_key = 1\n",
            "unknown field `not_a_key`",
        ),
    ] {
        fs::write(dir.path().join("stagecoach.toml"), text).unwrap();
        let out = command(dir.path(), &["status"]);
        let said = format!(
            "{}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        assert!(!out.status.success() && said.contains(wants), "{said}");
        assert!(!said.contains("private-owner"), "{said}");
    }
}

/// `matters --json` opens the state read-only and never contacts the mailbox: with no
/// database it lists nothing, and matters stay off until enabled with their prerequisites; a
/// record last seen outside every configured calendar is reported frozen from the stored record.
#[test]
fn briefing_opens_read_only_reports_frozen_records_and_defaults_matters_off() {
    let dir = setup(true);
    let cfg = Config::load(Some(&dir.path().join("stagecoach.toml"))).unwrap();
    assert!(!cfg.matters.enabled);
    let result = command(dir.path(), &["matters", "--json"]);
    assert!(result.status.success());
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(&result.stdout).unwrap(),
        serde_json::json!({"user_action":[],"waiting":[]})
    );
    assert!(!dir.path().join("state.db").exists());
    fs::write(
        dir.path().join("stagecoach.toml"),
        "[matters]\nenabled=true\n",
    )
    .unwrap();
    assert!(Config::load(Some(&dir.path().join("stagecoach.toml"))).is_err());
    let dir = setup(true);
    let store = SqliteStore::open(dir.path().join("state.db")).unwrap();
    let record = serde_json::from_value(json!({
        "matter": {"uid":"thread","title":"Sign","kind":"waiting","state":"open","keys":[],"mails":[]},
        "calendar":"personal","question":null,"mem_pointer":null,
        "cache":{"todo":{"id":"item.ics","uid":"thread","calendar":"waiting","title":"Sign",
                        "component":"todo","sequence":0,"recurring":false,"attendees":[],"busy":false},
                 "mails":[],"outcomes":[]}
    })).unwrap();
    store.save_matter(&record).unwrap();
    let result = value(command(dir.path(), &["matters", "--json"]), 0);
    assert_eq!(result["frozen"][0]["uid"], "thread");
    assert_eq!(result["frozen"][0]["calendar"], "personal");
    assert_eq!(result["frozen"][0]["frozen"], true);
    assert_eq!(result["waiting"], json!([]));
    assert!(!dir.path().join("calls").exists());
}

pub(super) struct CalDavServer {
    pub home: String,
    pub secret_file: std::path::PathBuf,
    stop: std::sync::Arc<std::sync::atomic::AtomicBool>,
    addr: std::net::SocketAddr,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl CalDavServer {
    pub(super) fn start(dir: &Path) -> Self {
        use std::sync::{
            atomic::{AtomicBool, Ordering},
            Arc,
        };
        let secret_file = dir.join("caldav.secret");
        fs::write(&secret_file, "synthetic\nexample\n").unwrap();
        fs::set_permissions(&secret_file, fs::Permissions::from_mode(0o600)).unwrap();
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let stop = Arc::new(AtomicBool::new(false));
        let flag = stop.clone();
        let root = dir.to_path_buf();
        let thread = std::thread::spawn(move || {
            for stream in listener.incoming() {
                if flag.load(Ordering::SeqCst) {
                    break;
                }
                let Ok(mut stream) = stream else { break };
                handle_caldav(&mut stream, &root);
            }
        });
        Self {
            home: format!("http://{addr}/dav/"),
            secret_file,
            stop,
            addr,
            thread: Some(thread),
        }
    }
}

impl Drop for CalDavServer {
    fn drop(&mut self) {
        self.stop.store(true, std::sync::atomic::Ordering::SeqCst);
        let _ = std::net::TcpStream::connect(self.addr);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

fn handle_caldav(stream: &mut std::net::TcpStream, dir: &Path) {
    use std::io::{BufRead, BufReader, Read, Write};
    let mut reader = BufReader::new(stream.try_clone().unwrap());
    let mut request_line = String::new();
    if reader.read_line(&mut request_line).unwrap_or(0) == 0 {
        return;
    }
    let parts: Vec<&str> = request_line.split_whitespace().collect();
    if parts.len() < 2 {
        return;
    }
    let (method, path) = (parts[0], parts[1]);
    let mut headers = std::collections::HashMap::new();
    loop {
        let mut line = String::new();
        if reader.read_line(&mut line).unwrap_or(0) == 0 || line == "\r\n" || line == "\n" {
            break;
        }
        if let Some((k, v)) = line.split_once(':') {
            headers.insert(k.trim().to_ascii_lowercase(), v.trim().to_owned());
        }
    }
    let len: usize = headers
        .get("content-length")
        .and_then(|v| v.parse().ok())
        .unwrap_or(0);
    let mut body_bytes = vec![0u8; len];
    if len > 0 {
        let _ = reader.read_exact(&mut body_bytes);
    }
    let body = String::from_utf8_lossy(&body_bytes).to_string();

    if dir.join("check-completion-lock").exists() {
        let lock_file = fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(dir.join("state.db.lock"))
            .unwrap();
        use std::os::unix::io::AsRawFd;
        if unsafe { libc::flock(lock_file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } == 0 {
            let _ = fs::write(dir.join("observed-lock-gap"), format!("{method} {path}"));
            unsafe { libc::flock(lock_file.as_raw_fd(), libc::LOCK_UN) };
        }
    }

    let db_path = dir.join("calendar.json");
    let mut items: Value = serde_json::from_slice(&fs::read(&db_path).unwrap()).unwrap();
    let rel = path.strip_prefix("/dav/").unwrap_or("");
    let segments: Vec<&str> = rel.split('/').filter(|s| !s.is_empty()).collect();

    let (status, etag, resp_body) = match (method, segments.as_slice()) {
        ("PROPFIND", []) => {
            let mut xml = String::from(
                r#"<d:multistatus xmlns:d="DAV:" xmlns:c="urn:ietf:params:xml:ns:caldav">"#,
            );
            for name in items.as_object().unwrap().keys() {
                xml.push_str(&format!(
                    r#"<d:response><d:href>/dav/{name}/</d:href><d:propstat><d:prop><d:displayname>{name}</d:displayname><d:resourcetype><d:collection/><c:calendar/></d:resourcetype><c:supported-calendar-component-set><c:comp name="VTODO"/></c:supported-calendar-component-set></d:prop></d:propstat></d:response>"#
                ));
            }
            xml.push_str("</d:multistatus>");
            (207, None, xml)
        }
        ("REPORT", [cal]) => {
            let mut xml = String::from(
                r#"<d:multistatus xmlns:d="DAV:" xmlns:c="urn:ietf:params:xml:ns:caldav">"#,
            );
            if let Some(arr) = items.get(*cal).and_then(|v| v.as_array()) {
                for row in arr {
                    let id = row["id"].as_str().unwrap();
                    let tag = row["etag"].as_str().unwrap();
                    let raw =
                        stagecoach_calendula::dav::xml_escape(row["contents"].as_str().unwrap());
                    xml.push_str(&format!(
                        r#"<d:response><d:href>/dav/{cal}/{id}</d:href><d:propstat><d:prop><d:getetag>"{tag}"</d:getetag><c:calendar-data>{raw}</c:calendar-data></d:prop><d:status>HTTP/1.1 200 OK</d:status></d:propstat></d:response>"#
                    ));
                }
            }
            xml.push_str("</d:multistatus>");
            (207, None, xml)
        }
        ("GET", [cal, id]) => {
            if let Some(row) = items
                .get(*cal)
                .and_then(|v| v.as_array())
                .and_then(|a| a.iter().find(|r| r["id"].as_str() == Some(*id)))
            {
                let tag = if dir.join("simulate-conflict").exists() {
                    "changed-on-phone".to_owned()
                } else {
                    row["etag"].as_str().unwrap().to_owned()
                };
                (200, Some(tag), row["contents"].as_str().unwrap().to_owned())
            } else {
                (404, None, String::new())
            }
        }
        ("PUT", [cal, id]) => {
            let arr = items.get_mut(*cal).and_then(|v| v.as_array_mut()).unwrap();
            if let Some(row) = arr.iter_mut().find(|r| r["id"].as_str() == Some(*id)) {
                let expected = format!("\"{}\"", row["etag"].as_str().unwrap());
                if headers.get("if-match").map(String::as_str) != Some(expected.as_str()) {
                    (412, None, String::new())
                } else {
                    let next_tag = format!("{}x", row["etag"].as_str().unwrap());
                    row["contents"] = json!(body);
                    row["etag"] = json!(next_tag);
                    fs::write(&db_path, serde_json::to_string(&items).unwrap()).unwrap();
                    (204, Some(next_tag), String::new())
                }
            } else {
                arr.push(json!({"id": id, "etag": "r1", "contents": body}));
                fs::write(&db_path, serde_json::to_string(&items).unwrap()).unwrap();
                (201, Some("r1".into()), String::new())
            }
        }
        _ => (404, None, String::new()),
    };

    let etag_hdr = etag
        .map(|t| format!("ETag: \"{t}\"\r\n"))
        .unwrap_or_default();
    let _ = write!(
        stream,
        "HTTP/1.1 {status} Test\r\n{etag_hdr}Connection: close\r\nContent-Length: {}\r\n\r\n{resp_body}",
        resp_body.len()
    );
}

#[test]
fn public_undo_walks_calendar_receipt_and_mail_before_metadata_commit() {
    use stagecoach_calendula::testing::FakeCalendar;
    use stagecoach_journal::calendar::{execute_in_set, Write};
    let dir = setup(false);
    let path = dir.path();
    let dav = CalDavServer::start(path);
    let config = path.join("stagecoach.toml");
    fs::write(
        &config,
        format!(
            "{}\n[calendar]\nhome='{}'\nsecret_file='{}'\ntimezone='UTC'\ntodo_list='Tasks'\nwaiting_list='Waiting'\n",
            fs::read_to_string(&config).unwrap(),
            dav.home,
            dav.secret_file.display()
        ),
    )
    .unwrap();
    fs::write(path.join("location"), "Archive").unwrap();
    let store = SqliteStore::open(path.join("state.db")).unwrap();
    let key = MailKey("one@example.test".into());
    let move_id = store
        .begin_move(
            MoveIntent {
                set_id: Some("partial"),
                ..intent(&key, "sync", 0)
            },
            None,
        )
        .unwrap();
    store.finish_move(move_id, MoveState::Executed).unwrap();
    let backend = FakeCalendar::new(vec![], vec![]);
    let todo:calendar::Event=serde_json::from_value(json!({"id":"","uid":"stagecoach-matter-first","recurring":false,"sequence":0,"calendar":"Tasks","title":"Sign","attendees":[],"busy":false,"component":"todo"})).unwrap();
    execute_in_set(&backend, &store, Write::Create(todo), Some("partial")).unwrap();
    let made = backend.events.borrow()[0].clone();
    fs::write(
        path.join("calendar.json"),
        json!({
            "Tasks": [{"id": made.id, "etag": stagecoach_calendula::dav::normalize_etag(made.revision.as_deref().unwrap()), "contents": made.source.unwrap()}],
            "Waiting": []
        })
        .to_string(),
    )
    .unwrap();
    let result = value(command(path, &["undo", "partial", "--json"]), 0);
    assert_eq!(result["incomplete"], false);
    assert_eq!(fs::read_to_string(path.join("location")).unwrap(), "Inbox");
    assert!(fs::read_to_string(path.join("calendar.json"))
        .unwrap()
        .contains("STATUS:CANCELLED"));
    assert!(store
        .get_move(move_id)
        .unwrap()
        .unwrap()
        .undone_by
        .is_some());
}

#[test]
fn public_undo_closes_published_matter_set_before_first_receipt() {
    let dir = setup(true);
    let config = dir.path().join("stagecoach.toml");
    let mut raw = fs::read_to_string(&config).unwrap();
    raw.push_str(
        "\n[calendar]\nhome='http://127.0.0.1:9/dav/'\nsecret_file='unused'\ntimezone='UTC'\n",
    );
    fs::write(config, raw).unwrap();
    let store = SqliteStore::open(dir.path().join("state.db")).unwrap();
    let mail:Message=serde_json::from_value(json!({"envelope":{"key":"one","at":{"id":"1","folder":"Inbox"},"from_name":"A","from_addr":"a@x","subject":"Sign","date":"","seen":false,"flagged":false,"has_attachment":false},"body_text":"","attachments":[]})).unwrap();
    let verdict = Verdict {
        key: mail.envelope.key.clone(),
        at: 0,
        model: "fake".into(),
        policy: "test".into(),
        score: None,
        body: VerdictBody::Judged {
            kind: Kind::UserAction,
            next_step: "sign".into(),
            folder: None,
            deadline: None,
            suggest_delete: false,
            events: vec![],
            attachment_unread: false,
            content_class: "action".into(),
        },
    };
    let set = "matters-local-fixture";
    store.publish_matter_mail(&mail, &verdict).unwrap();
    value(command(dir.path(), &["undo", set, "--json"]), 0);
    assert!(store.set_is_closed(set).unwrap());
    // Pending matter inputs are decoupled from historical set_ids, so closing an empty set
    // does not drop or block queued mail.
    assert_eq!(store.matter_inputs().unwrap().len(), 1);
    assert!(store.calendar_changes().unwrap().is_empty());
}

#[test]
fn matter_list_groups_load_from_config_and_validate_resolved_roles() {
    use stagecoach_types::calendar::Calendar;
    let dir = setup(false);
    let path = dir.path().join("stagecoach.toml");
    let mut text = fs::read_to_string(&path).unwrap();
    text.push_str(
        r#"
[calendar]
home = "http://127.0.0.1:9/dav/"
secret_file = "unused"
timezone = "UTC"
todo_list = "Tasks"
waiting_list = "Waiting"
[matters]
enabled = true
action_lists = ["Tasks", "School"]
waiting_lists = ["Waiting"]
"#,
    );
    fs::write(&path, text).unwrap();
    let mut groups = Config::load(Some(&path)).unwrap().matters.groups;
    let calendars = ["Tasks", "School", "Waiting"].map(|name| Calendar {
        id: name.to_lowercase(),
        name: name.into(),
        timezone: None,
        components: None,
    });
    let roles = groups.resolve(&calendars, "Tasks", "Waiting").unwrap();
    assert_eq!(roles.len(), 3);
    assert_eq!(
        roles["school"],
        stagecoach_types::matter::MatterKind::UserAction
    );
    groups.waiting_lists.as_mut().unwrap().push("school".into());
    assert!(groups.resolve(&calendars, "Tasks", "Waiting").is_err());
    groups.waiting_lists = Some(vec![]);
    assert!(groups.resolve(&calendars, "Tasks", "Waiting").is_err());
}

#[test]
fn configured_cascade_persists_decider_score_without_calling_classifier_or_scorer() {
    let dir = setup(false);
    let server = Server::new(vec![(
        200,
        json!({"answers":{
            "owes_action":{"noul":0.12},"waiting_on_other":{"noul":0.0},"confirmed_event":{"noul":0.0},
            "merchant_promo":{"noul":1.0},"is_disposable_noise":{"noul":0.9},
            "has_retainable_personal_value":{"noul":0.01},"content_class":{"choice":"merchant_promotion"},
            "has_business_folder":{"noul":0.01},"business_folder":{"choice":"Finance"}
        }}),
    )]);
    configure_classifier(dir.path(), "http://127.0.0.1:1", true);
    append_config(dir.path(),&format!("\n[decider]\nbase_url='{}/v1'\nmodel='openrouter/~perplexity/pplx-decider-latest:free'\nkey_file='dummy.key'\ntimeout_seconds=2\nbody_chars=8000\n[scorer]\nbase_url='http://127.0.0.1:1'\nkey_file='dummy.key'\n",server.url));
    let report = value(command(dir.path(), &["sync", "--json"]), 0);
    assert_eq!(report["executed"], 1);
    let store = SqliteStore::open_read_only(dir.path().join("state.db")).unwrap();
    let cached = store
        .verdict(&MailKey("one@example.test".into()))
        .unwrap()
        .unwrap();
    assert_eq!(cached.score, Some(0.12));
    let requests = server.finish();
    assert_eq!(requests.len(), 1);
    assert!(requests[0].0.starts_with("POST /v1/systemone "));
}
