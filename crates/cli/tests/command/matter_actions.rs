use super::*;
use stagecoach_types::matter::{Cache, Matter, MatterKind, QuestionKind, Record, State};

fn item(uid: &str, extra: &str) -> Value {
    let source = format!("BEGIN:VCALENDAR\r\nVERSION:2.0\r\nBEGIN:VTODO\r\nUID:{uid}\r\nSUMMARY:Review\r\nDESCRIPTION:Read terms\r\n{extra}END:VTODO\r\nEND:VCALENDAR\r\n");
    json!({"id":format!("{uid}.ics"),"etag":"r1","contents":source})
}

fn fixture(school: Vec<Value>, waiting: Vec<Value>, outside: Vec<Value>) -> tempfile::TempDir {
    let dir = setup(true);
    let path = dir.path();
    let config = path.join("stagecoach.toml");
    let mut raw = fs::read_to_string(&config).unwrap();
    raw.push_str("\n[calendar]\nbinary='./calendar-fake'\ntimezone='UTC'\ntodo_list='Tasks'\nwaiting_list='Waiting'\n[matters]\nenabled=true\naction_lists=['Tasks','School']\n");
    fs::write(config, raw).unwrap();
    fs::write(
        path.join("calendar.json"),
        json!({"Tasks":[],"School":school,"Waiting":waiting,"Other":outside}).to_string(),
    )
    .unwrap();
    let binary = path.join("calendar-fake");
    fs::write(&binary, include_str!("../fixtures/calendar.py")).unwrap();
    fs::set_permissions(binary, fs::Permissions::from_mode(0o700)).unwrap();
    dir
}

fn seed(path: &Path, uid: &str, calendar: &str, row: &Value) {
    let mut todo = stagecoach_calendula::todo::todo(
        row["contents"].as_str().unwrap(),
        calendar,
        row["id"].as_str().unwrap(),
        Some("UTC"),
    )
    .unwrap();
    todo.revision = Some("r1".into());
    let record = Record {
        matter: Matter {
            uid: uid.into(),
            title: todo.title.clone(),
            kind: MatterKind::UserAction,
            state: State::Open,
            keys: vec![],
            mails: vec![],
        },
        calendar: calendar.into(),
        question: Some(QuestionKind::TurnChange.question(
            "question-1".into(),
            stagecoach_matters::live::REPLIED.into(),
        )),
        mem_pointer: None,
        cache: Cache {
            todo: Some(todo),
            version: "v1".into(),
            ..Default::default()
        },
    };
    SqliteStore::open(path.join("state.db"))
        .unwrap()
        .publish_matter_census(
            &[record],
            &["School".to_owned(), "Waiting".to_owned()]
                .into_iter()
                .collect(),
        )
        .unwrap();
}

fn briefing(dir: &Path) -> Value {
    value(command(dir, &["matters", "--json"]), 0)
}

fn objects(dir: &Path) -> Value {
    serde_json::from_slice(&fs::read(dir.join("calendar.json")).unwrap()).unwrap()
}

#[test]
fn complete_resolves_current_step_and_undo_reopens_it() {
    let step = item("transferred", "");
    let dir = fixture(vec![item("stable", ""), step.clone()], vec![], vec![]);
    let path = dir.path();
    seed(path, "stable", "School", &step);
    let receipt = value(
        command(
            path,
            &[
                "matters",
                "complete",
                "stable",
                "--config",
                "stagecoach.toml",
                "--json",
            ],
        ),
        0,
    );
    assert_eq!(receipt["incomplete"], false);
    assert_eq!(receipt["calendar"][0]["operation"], "update");
    let set = receipt["set_id"].as_str().unwrap();
    let rows = objects(path);
    assert!(rows["School"][1]["contents"]
        .as_str()
        .unwrap()
        .contains("STATUS:COMPLETED"));
    assert_eq!(rows["School"][0], item("stable", ""));
    let undone = value(command(path, &["undo", set, "--json"]), 0);
    assert_eq!(undone["incomplete"], false);
    assert_eq!(objects(path)["School"][1]["contents"], step["contents"]);
}

#[test]
fn complete_refuses_absent_closed_ambiguous_frozen_and_changed_targets() {
    let dir = fixture(
        vec![
            item("closed", "STATUS:COMPLETED\r\n"),
            item("twice", ""),
            item("raced", ""),
        ],
        vec![item("twice", "")],
        vec![item("frozen", "")],
    );
    let path = dir.path();
    let original = objects(path);
    fs::write(path.join("simulate-conflict"), "").unwrap();
    for (uid, reason) in [
        ("absent", "no open"),
        ("closed", "no open"),
        ("twice", "ambiguous"),
        ("frozen", "outside"),
        ("raced", "revision conflict"),
    ] {
        let result = command(path, &["matters", "complete", uid]);
        assert_eq!(result.status.code(), Some(1));
        let error = String::from_utf8(result.stderr).unwrap();
        assert_eq!(error.lines().count(), 1);
        assert!(error.contains(reason), "{uid}: {error}");
    }
    assert_eq!(objects(path), original);
    assert!(SqliteStore::open(path.join("state.db"))
        .unwrap()
        .calendar_changes()
        .unwrap()
        .is_empty());
}

#[test]
fn briefing_answer_and_undo_use_the_offered_question() {
    let row = item("step", "");
    let dir = fixture(vec![row.clone()], vec![], vec![]);
    let path = dir.path();
    seed(path, "stable", "School", &row);
    let read = briefing(path);
    let matter = &read["user_action"][0];
    assert_eq!(read["waiting"], json!([]));
    assert!(read.get("frozen").is_none());
    assert_eq!(matter["title"], "Review");
    assert!(matter["due"].is_null() && matter.get("due").is_some());
    assert_eq!(matter["next_step"], "Read terms");
    assert_eq!(matter["mails"], json!([]));
    let q = &matter["question"];
    assert_eq!(q["answers"], json!(["wait", "keep_open"]));
    let result = command(
        path,
        &[
            "matters",
            "answer",
            matter["uid"].as_str().unwrap(),
            q["id"].as_str().unwrap(),
            q["answers"][1].as_str().unwrap(),
            "--config",
            "stagecoach.toml",
        ],
    );
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    assert!(briefing(path)["user_action"][0]["question"].is_null());
    let set = String::from_utf8(result.stdout).unwrap();
    let undo = value(command(path, &["undo", set.trim(), "--json"]), 0);
    assert_eq!(undo["incomplete"], false);
    let restored = briefing(path);
    let again = &restored["user_action"][0]["question"];
    assert_eq!(again["answers"], q["answers"]);
    assert_ne!(again["id"], q["id"]);
    let receipt = value(
        command(
            path,
            &[
                "matters",
                "answer",
                "stable",
                again["id"].as_str().unwrap(),
                "keep_open",
                "--json",
            ],
        ),
        0,
    );
    let typed: stagecoach_mcp::registry::ChangeSet = serde_json::from_value(receipt).unwrap();
    assert!(!typed.incomplete);
    assert_eq!(typed.calendar[0].operation, "matter");
    assert_eq!(typed.calendar[0].set_id, typed.set_id);
}

#[test]
fn answer_refuses_stale_question_and_unoffered_values_without_a_receipt() {
    let row = item("step", "");
    let dir = fixture(vec![row.clone()], vec![], vec![]);
    let path = dir.path();
    seed(path, "stable", "School", &row);
    for (id, answer) in [
        ("old", "keep_open"),
        ("question-1", "restore"),
        ("question-1", "bogus"),
    ] {
        let refused = value(
            command(path, &["matters", "answer", "stable", id, answer, "--json"]),
            1,
        );
        assert!(refused["error"].as_str().unwrap().contains("question"));
    }
    assert_eq!(
        briefing(path)["user_action"][0]["question"]["id"],
        "question-1"
    );
    assert!(SqliteStore::open(path.join("state.db"))
        .unwrap()
        .calendar_changes()
        .unwrap()
        .is_empty());
}

#[test]
fn pending_completion_can_be_discarded_by_set_id() {
    let row = item("shared", "ATTENDEE:mailto:guest@example.test\r\n");
    let dir = fixture(vec![row.clone()], vec![], vec![]);
    let path = dir.path();
    let receipt = value(
        command(path, &["matters", "complete", "shared", "--json"]),
        0,
    );
    let set: stagecoach_mcp::registry::ChangeSet = serde_json::from_value(receipt).unwrap();
    assert_eq!(set.items.len(), 1);
    assert!(set.calendar.is_empty());
    let undo = value(command(path, &["undo", &set.set_id, "--json"]), 0);
    assert_eq!(undo["incomplete"], false);
    let store = SqliteStore::open(path.join("state.db")).unwrap();
    let items = store.list_outbox(Some(&set.set_id), "cli").unwrap();
    assert_eq!(items[0].state, stagecoach_types::OutboxState::Discarded);
    assert_eq!(objects(path)["School"][0], row);
}

#[test]
fn complete_selects_the_only_open_copy_and_prints_its_set_id() {
    let open = item("invoice", "");
    let closed = item("invoice", "STATUS:CANCELLED\r\n");
    let dir = fixture(vec![closed.clone()], vec![open], vec![]);
    let path = dir.path();
    fs::write(path.join("check-completion-lock"), "").unwrap();
    let result = command(path, &["matters", "complete", "invoice"]);
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    assert!(
        !path.join("observed-lock-gap").exists(),
        "completion released the operation lock"
    );
    let set = String::from_utf8(result.stdout).unwrap();
    let store = SqliteStore::open(path.join("state.db")).unwrap();
    assert_eq!(
        store.calendar_changes().unwrap()[0].set_id.as_deref(),
        Some(set.trim())
    );
    assert_eq!(objects(path)["School"][0], closed);
    assert!(objects(path)["Waiting"][0]["contents"]
        .as_str()
        .unwrap()
        .contains("STATUS:COMPLETED"));
}

#[test]
fn answer_refuses_previously_offered_question_after_a_phone_edit() {
    let row = item("step", "");
    let dir = fixture(vec![row.clone()], vec![], vec![]);
    let path = dir.path();
    seed(path, "stable", "School", &row);
    let prior = briefing(path);
    let q = &prior["user_action"][0]["question"];
    let mut live = objects(path);
    live["School"][0]["etag"] = json!("edited");
    fs::write(path.join("calendar.json"), live.to_string()).unwrap();
    let result = value(
        command(
            path,
            &[
                "matters",
                "answer",
                "stable",
                q["id"].as_str().unwrap(),
                "keep_open",
                "--json",
            ],
        ),
        1,
    );
    assert!(result["error"]
        .as_str()
        .unwrap()
        .contains("question changed"));
    assert!(briefing(path)["user_action"][0]["question"].is_null());
    assert!(SqliteStore::open(path.join("state.db"))
        .unwrap()
        .calendar_changes()
        .unwrap()
        .is_empty());
}

#[test]
fn package_ships_the_linked_cli_guide_and_matter_rules() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let tmp = tempfile::tempdir().unwrap();
    let result = Command::new(root.join("tools/build-plugin.sh"))
        .arg("https://fixture.invalid/mcp")
        .arg(tmp.path())
        .output()
        .unwrap();
    assert!(result.status.success());
    let skill = tmp.path().join("skills/stagecoach");
    assert!(fs::read_to_string(skill.join("SKILL.md"))
        .unwrap()
        .contains("](references/cli.md)"));
    let guide = fs::read_to_string(skill.join("references/cli.md")).unwrap();
    assert!(guide.contains("](matters.md)") && skill.join("references/matters.md").is_file());
    for cmd in [
        "stagecoach matters --json",
        "stagecoach matters complete ",
        "stagecoach matters answer ",
        "stagecoach undo ",
    ] {
        assert!(guide.contains(cmd), "{cmd}");
    }
}

#[test]
fn frozen_binding_refuses_an_in_scope_copy_with_the_same_uid() {
    let row = item("step", "");
    let dir = fixture(vec![row.clone()], vec![], vec![row.clone()]);
    let path = dir.path();
    seed(path, "stable", "Other", &row);
    let original = objects(path);
    let error = value(
        command(path, &["matters", "complete", "stable", "--json"]),
        1,
    );
    assert!(error["error"].as_str().unwrap().contains("outside"));
    assert_eq!(objects(path), original);
}

#[test]
fn completion_checks_the_live_status_of_the_former_transfer_step() {
    use stagecoach_types::calendar::{CalendarChange, CalendarMutation, CalendarSnapshot};
    for (status, allowed) in [
        (Some("COMPLETED"), true),
        (Some("cancelled"), true),
        (Some("NEEDS-ACTION"), false),
        (None, false),
    ] {
        let bound = item("current", "");
        let former = status.map(|s| item("former", &format!("STATUS:{s}\r\n")));
        let dir = fixture(
            vec![bound.clone()],
            former.iter().cloned().collect(),
            vec![],
        );
        let path = dir.path();
        seed(path, "stable", "School", &bound);
        let proposal = item("former", "");
        let source = proposal["contents"].as_str().unwrap();
        let mut event =
            stagecoach_calendula::todo::todo(source, "Waiting", "former.ics", Some("UTC")).unwrap();
        event.source = None;
        let store = SqliteStore::open(path.join("state.db")).unwrap();
        let mut change = CalendarChange {
            matter_edit: true,
            matter_origin: None,
            transfer_matter: Some("stable".into()),
            restore_origin: None,
            set_id: Some("transfer".into()),
            id: 0,
            calendar: "Waiting".into(),
            operation: "create".into(),
            before: None,
            proposed: Some(CalendarSnapshot {
                event: event.clone(),
                source: source.into(),
            }),
            mutation: None,
            undo: None,
            reverses: None,
            undone_by: None,
            rejected: false,
        };
        change.id = store.begin_calendar(&change).unwrap();
        if former.is_some() {
            change.mutation = Some(CalendarMutation::Applied {
                object_id: event.id.clone(),
                event: Some(event),
            });
            store.finish_calendar(&change).unwrap();
        }
        let before = objects(path);
        let result = value(
            command(path, &["matters", "complete", "stable", "--json"]),
            i32::from(!allowed),
        );
        if allowed {
            assert_eq!(result["incomplete"], false);
            assert_eq!(objects(path)["Waiting"], before["Waiting"]);
            assert!(objects(path)["School"][0]["contents"]
                .as_str()
                .unwrap()
                .contains("STATUS:COMPLETED"));
        } else {
            assert!(result["error"].as_str().unwrap().contains("ambiguous"));
            assert_eq!(objects(path), before);
        }
    }
}
