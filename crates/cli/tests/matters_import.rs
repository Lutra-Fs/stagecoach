use serde_json::Value;
use std::{fs, os::unix::fs::PermissionsExt, path::Path, process::Command};

fn run(dir: &Path, args: &[&str]) -> std::process::Output {
    Command::new(env!("CARGO_BIN_EXE_stagecoach"))
        .current_dir(dir)
        .args(["matters", "import"])
        .args(args)
        .output()
        .unwrap()
}

fn fixture(dir: &Path) {
    let schema = include_str!("../../matters/tests/fixtures/events.sql");
    fs::write(dir.join("fixture.sql"), format!("{schema}
        INSERT INTO events(id,title,kind,created_at,updated_at,changed_at) VALUES('sample','Old','waiting','t','t','t');
        UPDATE events SET question='这一步做完了吗？做完了我就改成等对方回复。' WHERE id='sample';
        INSERT INTO event_reminders VALUES('sample','phone','old','old','{{}}','linked','t','t');
        INSERT INTO event_keys VALUES('sample','mid:sample@test');")).unwrap();
    assert!(Command::new("python3").current_dir(dir).args(["-c",
        "import sqlite3; sqlite3.connect('legacy.sqlite').executescript(open('fixture.sql').read())"]).status().unwrap().success());
    fs::write(
        dir.join("stagecoach.toml"),
        r#"database="stagecoach.sqlite"
[calendar]
binary="./calendar-fake"
timezone="UTC"
todo_list="action"
waiting_list="waiting"
"#,
    )
    .unwrap();
    let script = dir.join("calendar-fake");
    fs::write(&script,r#"#!/usr/bin/env python3
import json, sys
args = sys.argv[1:]
if 'caldav' in args and 'list' in args:
    print(json.dumps({'calendars':[{'id':s,'name':s} for s in ['action','waiting']]}))
elif 'item' in args and 'list' in args:
    ics = 'BEGIN:VCALENDAR\r\nVERSION:2.0\r\nBEGIN:VTODO\r\nUID:phone\r\nSUMMARY:Live\r\nEND:VTODO\r\nEND:VCALENDAR\r\n'
    print(json.dumps({'items':[{'id':'object','etag':'v1','contents':list(ics.encode())}] if '--calendar=action' in args else []}))
else:
    raise RuntimeError(args)
"#).unwrap();
    fs::set_permissions(script, fs::Permissions::from_mode(0o700)).unwrap();
}

#[test]
fn command_previews_without_creating_state_then_imports_the_same_record() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    fixture(dir);
    let preview = run(dir, &["--events", "legacy.sqlite", "--dry-run"]);
    assert!(
        preview.status.success(),
        "{}",
        String::from_utf8_lossy(&preview.stderr)
    );
    assert!(!dir.join("stagecoach.sqlite").exists());
    let value: Value = serde_json::from_slice(&preview.stdout).unwrap();
    assert_eq!(value["records"][0]["matter"]["uid"], "phone");
    assert_eq!(value["records"][0]["matter"]["kind"], "user_action");
    assert_eq!(
        value["records"][0]["question"],
        serde_json::json!({
            "text": "这一步做完了吗？做完了我就改成等对方回复。",
            "answers": ["wait", "keep_open"],
            "id": "import:sample"
        })
    );
    let apply = run(dir, &["--events", "legacy.sqlite", "--json"]);
    assert!(
        apply.status.success(),
        "{}",
        String::from_utf8_lossy(&apply.stderr)
    );
    assert_eq!(preview.stdout, apply.stdout);
    let again = run(dir, &["--events", "legacy.sqlite"]);
    assert!(again.status.success());
    assert!(
        serde_json::from_slice::<Value>(&again.stdout).unwrap()["records"]
            .as_array()
            .unwrap()
            .is_empty()
    );
}

#[test]
fn command_requires_an_existing_separate_source_and_refuses_aliased_paths() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    fixture(dir);
    for args in [&[][..], &["--events"][..], &["--events", "absent.db"][..]] {
        assert!(!run(dir, args).status.success());
    }
    assert!(!dir.join("absent.db").exists());
    assert!(!dir.join("stagecoach.sqlite").exists());
    fs::hard_link(dir.join("legacy.sqlite"), dir.join("stagecoach.sqlite")).unwrap();
    let bytes = fs::read(dir.join("legacy.sqlite")).unwrap();
    let result = run(dir, &["--events", "legacy.sqlite"]);
    assert!(!result.status.success());
    assert!(String::from_utf8_lossy(&result.stderr).contains("separate"));
    assert_eq!(bytes, fs::read(dir.join("legacy.sqlite")).unwrap());
}
