use super::*;
use stagecoach_types::matter::{Cache, Matter, MatterKind, QuestionKind, Record, State};

fn item(uid: &str, extra: &str) -> Value {
    let source = format!("BEGIN:VCALENDAR\r\nVERSION:2.0\r\nBEGIN:VTODO\r\nUID:{uid}\r\nSUMMARY:Review\r\nDESCRIPTION:Read terms\r\n{extra}END:VTODO\r\nEND:VCALENDAR\r\n");
    json!({"id":format!("{uid}.ics"),"etag":"r1","contents":source})
}

struct Fixture {
    dir: crate::mail_server::Imap,
    _dav: CalDavServer,
}

impl Fixture {
    fn path(&self) -> &Path {
        self.dir.path()
    }
}

fn fixture(school: Vec<Value>, waiting: Vec<Value>, outside: Vec<Value>) -> Fixture {
    let dir = setup(true);
    let path = dir.path();
    let dav = CalDavServer::start(path);
    let config = path.join("stagecoach.toml");
    let mut raw = fs::read_to_string(&config).unwrap();
    raw.push_str(&format!(
        "\n[calendar]\nhome='{}'\nsecret_file='{}'\ntimezone='UTC'\ntodo_list='Tasks'\nwaiting_list='Waiting'\n[matters]\nenabled=true\naction_lists=['Tasks','School']\n",
        dav.home,
        dav.secret_file.display()
    ));
    fs::write(config, raw).unwrap();
    fs::write(
        path.join("calendar.json"),
        json!({"Tasks":[],"School":school,"Waiting":waiting,"Other":outside}).to_string(),
    )
    .unwrap();
    Fixture { dir, _dav: dav }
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

/// `complete` acts on the one open copy of the bound to-do — the copy the record points at, or
/// the only one left — prints the set it created while holding the operation lock, and undo
/// reopens exactly that copy.
#[test]
fn complete_selects_the_only_open_copy_and_undo_reopens_it() {
    type Case<'a> = (
        &'a str,
        Vec<Value>,
        Vec<Value>,
        Option<(&'a str, &'a str, Value)>,
        &'a str,
        &'a str,
        usize,
    );
    let cases: Vec<Case> = vec![
        (
            "bound copy",
            vec![item("stable", ""), item("transferred", "")],
            vec![],
            Some(("stable", "School", item("transferred", ""))),
            "stable",
            "School",
            1,
        ),
        (
            "only open copy",
            vec![item("invoice", "STATUS:CANCELLED\r\n")],
            vec![item("invoice", "")],
            None,
            "invoice",
            "Waiting",
            0,
        ),
    ];
    for (name, school, waiting, bound, target, calendar, index) in cases {
        let dir = fixture(school, waiting, vec![]);
        let path = dir.path();
        if let Some((uid, list, row)) = &bound {
            seed(path, uid, list, row);
        }
        let before = objects(path);
        fs::write(path.join("check-completion-lock"), "").unwrap();
        let result = command(
            path,
            &["matters", "complete", target, "--config", "stagecoach.toml"],
        );
        assert!(
            result.status.success(),
            "{name}: {}",
            String::from_utf8_lossy(&result.stderr)
        );
        assert!(
            !path.join("observed-lock-gap").exists(),
            "{name}: completion released the operation lock"
        );
        let set = String::from_utf8(result.stdout).unwrap();
        let store = SqliteStore::open(path.join("state.db")).unwrap();
        let change = &store.calendar_changes().unwrap()[0];
        assert_eq!(change.set_id.as_deref(), Some(set.trim()), "{name}");
        assert_eq!(change.operation, "update", "{name}");
        assert_eq!(change.calendar, calendar, "{name}");
        let mut after = objects(path);
        assert!(
            after[calendar][index]["contents"]
                .as_str()
                .unwrap()
                .contains("STATUS:COMPLETED"),
            "{name}"
        );
        after[calendar][index] = before[calendar][index].clone();
        assert_eq!(after, before, "{name}: only the completed copy changed");
        let undone = value(command(path, &["undo", set.trim(), "--json"]), 0);
        assert_eq!(undone["incomplete"], false, "{name}");
        let mut reopened = objects(path);
        assert_eq!(
            reopened[calendar][index]["contents"], before[calendar][index]["contents"],
            "{name}"
        );
        reopened[calendar][index] = before[calendar][index].clone();
        assert_eq!(reopened, before, "{name}");
    }
}

/// `complete` refuses a missing, closed, ambiguous, frozen or concurrently edited target with a
/// one-line reason and changes nothing: neither the objects nor a receipt, in text or JSON, also
/// when an in-scope copy carries the uid of a matter bound outside the lists.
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
    let row = item("step", "");
    let dir = fixture(vec![row.clone()], vec![], vec![row.clone()]);
    let path = dir.path();
    seed(path, "stable", "Other", &row);
    let snapshot = objects(path);
    let error = value(
        command(path, &["matters", "complete", "stable", "--json"]),
        1,
    );
    assert!(error["error"].as_str().unwrap().contains("outside"));
    assert_eq!(objects(path), snapshot);
    assert!(SqliteStore::open(path.join("state.db"))
        .unwrap()
        .calendar_changes()
        .unwrap()
        .is_empty());
}

/// `answer` accepts only the question currently offered: a stale id, a value the question does
/// not offer and a value that is no answer at all are each refused with their own reason and no
/// receipt while the question stays; the offered answer clears the question and its undo offers
/// it again; and once a phone edit changed the to-do the offered id is refused and withdrawn.
#[test]
fn answer_uses_only_the_offered_question_until_a_phone_edit() {
    let row = item("step", "");
    let dir = fixture(vec![row.clone()], vec![], vec![]);
    let path = dir.path();
    seed(path, "stable", "School", &row);
    let no_receipt = || {
        assert!(SqliteStore::open(path.join("state.db"))
            .unwrap()
            .calendar_changes()
            .unwrap()
            .is_empty())
    };
    for (id, answer, reason) in [
        (
            "old",
            "keep_open",
            "calendar write refused: the question changed; refresh the agenda",
        ),
        (
            "question-1",
            "restore",
            "calendar write refused: the question changed; refresh the agenda",
        ),
        (
            "question-1",
            "bogus",
            "choose a value from question.answers in matters --json",
        ),
    ] {
        let refused = value(
            command(path, &["matters", "answer", "stable", id, answer, "--json"]),
            1,
        );
        assert_eq!(refused["error"], reason, "{id} {answer}");
        no_receipt();
    }
    assert_eq!(
        briefing(path)["user_action"][0]["question"]["id"],
        "question-1"
    );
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
    assert!(briefing(path)["user_action"][0]["question"].is_null());
    let undo = value(command(path, &["undo", &typed.set_id, "--json"]), 0);
    assert_eq!(undo["incomplete"], false);
    let offered = briefing(path)["user_action"][0]["question"]["id"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_ne!(offered, again["id"].as_str().unwrap());
    let receipts = SqliteStore::open(path.join("state.db"))
        .unwrap()
        .calendar_changes()
        .unwrap()
        .len();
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
                &offered,
                "keep_open",
                "--json",
            ],
        ),
        1,
    );
    assert_eq!(
        result["error"],
        "calendar write refused: the question changed; refresh the agenda"
    );
    assert!(briefing(path)["user_action"][0]["question"].is_null());
    assert_eq!(
        SqliteStore::open(path.join("state.db"))
            .unwrap()
            .calendar_changes()
            .unwrap()
            .len(),
        receipts
    );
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
            at: None,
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
