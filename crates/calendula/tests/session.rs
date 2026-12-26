use stagecoach_calendula::{Calendula, CommandRunner, Config, SessionRunner};
use stagecoach_types::calendar::{CalendarBackend, Component};
use std::{
    collections::BTreeSet,
    fs,
    os::unix::fs::PermissionsExt,
    path::PathBuf,
    sync::atomic::{AtomicU64, Ordering},
    time::{Duration, Instant},
};

struct FakeCalendula {
    path: PathBuf,
    log: PathBuf,
}

impl FakeCalendula {
    fn new(body: &str) -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let id = format!(
            "stagecoach-calendula-session-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        );
        let path = std::env::temp_dir().join(format!("{id}.py"));
        let log = std::env::temp_dir().join(format!("{id}.log"));
        fs::write(
            &path,
            format!(
                "#!/usr/bin/python3 -u\nimport json, os, shlex, sys, time\nLOG = {log:?}\n{body}\n"
            ),
        )
        .unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o700)).unwrap();
        Self { path, log }
    }

    fn log_lines(&self) -> Vec<String> {
        fs::read_to_string(&self.log)
            .map(|s| s.lines().map(String::from).collect())
            .unwrap_or_default()
    }

    fn config(&self) -> Config {
        Config {
            binary: self.path.clone(),
            account: None,
            timezone: "UTC".into(),
            timeout: Duration::from_secs(5),
        }
    }
}

impl Drop for FakeCalendula {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
        let _ = fs::remove_file(&self.log);
    }
}

#[test]
fn unified_commands_share_session_and_submitted_write_is_never_replayed() {
    let dir = tempfile::tempdir().unwrap();
    let binary = dir.path().join("fixture");
    fs::write(
        &binary,
        r#"#!/bin/sh
case "$*" in
  *repl) n=0
    while read -r line; do
      case "$line" in
        *delete*) echo write >> "$0.calls"; exit 1 ;;
      esac
      n=$((n+1)); echo "{\"n\":$n}"
    done ;;
  *) echo "$*" >> "$0.calls"; echo '{"fallback":true}' ;;
esac
"#,
    )
    .unwrap();
    fs::set_permissions(&binary, fs::Permissions::from_mode(0o700)).unwrap();
    let runner = SessionRunner::default();
    let call = |s: &str| {
        runner
            .run(
                &binary,
                &s.split_whitespace().map(String::from).collect::<Vec<_>>(),
                Duration::from_secs(3),
            )
            .map(|r| serde_json::from_slice::<serde_json::Value>(&r.stdout).unwrap())
    };
    assert_eq!(call("calendar list").unwrap()["n"], 1);
    assert_eq!(call("caldav list").unwrap()["n"], 2);
    assert_eq!(call("caldav sync").unwrap()["fallback"], true);
    assert_eq!(call("item list").unwrap()["n"], 3);
    assert!(call("event delete").is_err());
    assert_eq!(call("item read").unwrap()["fallback"], true);
    assert_eq!(
        fs::read_to_string(binary.with_extension("calls")).unwrap(),
        "caldav sync\nwrite\nitem read\n"
    );
}

#[test]
fn caldav_list_reuses_warm_session_and_falls_back_on_repl_error_or_failure() {
    // Case 1: REPL supports `caldav list` -> zero fallback spawns, preserves RFC 4791 components.
    let supported = FakeCalendula::new(
        r#"
if sys.argv[-1] != 'repl':
    with open(LOG, 'a') as f:
        f.write('fallback\n')
    print(json.dumps({'calendars': []}))
    sys.exit(0)
with open(LOG, 'a') as f:
    f.write(f'repl:{os.getpid()}\n')
for line in sys.stdin:
    args = shlex.split(line)
    assert args == ['caldav', 'list'], args
    print(json.dumps({
        'calendars': [
            {'id': 'work', 'displayName': 'Work', 'components': ['VEVENT']},
            {'id': 'tasks', 'displayName': 'Tasks', 'components': ['VTODO']},
        ]
    }), flush=True)
"#,
    );
    let backend = Calendula::new(supported.config()).unwrap();
    let first = backend.calendars().unwrap();
    let second = backend.calendars().unwrap();
    assert_eq!(first.len(), 2);
    assert_eq!(
        first[0].components.as_deref(),
        Some(&["VEVENT".to_string()][..])
    );
    assert_eq!(
        first[1].components.as_deref(),
        Some(&["VTODO".to_string()][..])
    );
    assert_eq!(second.len(), 2);
    let lines = supported.log_lines();
    assert_eq!(
        lines.len(),
        1,
        "expected exactly one warm REPL spawn, got {lines:?}"
    );
    assert!(lines[0].starts_with("repl:"));

    // Case 2: REPL rejects `caldav list` with JSON command error -> falls back to ProcessRunner
    // so RFC 4791 component metadata is preserved.
    let rejected = FakeCalendula::new(
        r#"
if sys.argv[-1] != 'repl':
    with open(LOG, 'a') as f:
        f.write('fallback:' + ' '.join(sys.argv[1:]) + '\n')
    print(json.dumps({
        'calendars': [
            {'id': 'tasks', 'displayName': 'Tasks', 'components': ['VTODO']},
        ]
    }))
    sys.exit(0)
for line in sys.stdin:
    args = shlex.split(line)
    if args == ['caldav', 'list']:
        print(json.dumps({'error': 'unknown subcommand caldav'}), flush=True)
    else:
        print(json.dumps({'calendars': [{'id': 'tasks', 'name': 'Tasks'}]}), flush=True)
"#,
    );
    let backend = Calendula::new(rejected.config()).unwrap();
    let calendars = backend.calendars().unwrap();
    assert_eq!(calendars.len(), 1);
    assert_eq!(
        calendars[0].components.as_deref(),
        Some(&["VTODO".to_string()][..])
    );
    let lines = rejected.log_lines();
    assert_eq!(lines.len(), 1);
    assert!(lines[0].contains("caldav list"), "{lines:?}");

    // Case 3: REPL crashes on `caldav list` -> falls back to ProcessRunner and preserves metadata.
    let crashed = FakeCalendula::new(
        r#"
if sys.argv[-1] != 'repl':
    with open(LOG, 'a') as f:
        f.write('fallback\n')
    print(json.dumps({
        'calendars': [
            {'id': 'work', 'displayName': 'Work', 'components': ['VEVENT']},
        ]
    }))
    sys.exit(0)
for line in sys.stdin:
    sys.exit(1)
"#,
    );
    let backend = Calendula::new(crashed.config()).unwrap();
    let calendars = backend.calendars().unwrap();
    assert_eq!(calendars.len(), 1);
    assert_eq!(
        calendars[0].components.as_deref(),
        Some(&["VEVENT".to_string()][..])
    );
    assert_eq!(crashed.log_lines(), vec!["fallback"]);
}

#[test]
fn parallel_batch_reads_reuse_four_sessions_and_preserve_order() {
    let fake = FakeCalendula::new(
        r#"
if sys.argv[-1] != 'repl':
    print(json.dumps({'error': 'unexpected one-shot fallback'}))
    sys.exit(1)
for line in sys.stdin:
    args = shlex.split(line)
    if args[:2] == ['caldav', 'list']:
        cals = [
            {'id': f'cal-{i}', 'displayName': f'Cal {i}', 'components': ['VEVENT', 'VTODO']}
            for i in range(8)
        ]
        print(json.dumps({'calendars': cals}), flush=True)
    elif args[:2] == ['event', 'list']:
        cal = next(a.split('=', 1)[1] for a in args if a.startswith('--calendar='))
        if cal == 'cal-bad':
            print(json.dumps({'error': 'calendar unavailable'}), flush=True)
            continue
        idx = int(cal.split('-')[1])
        hour = 9 + idx
        print(json.dumps({
            'events': [{
                'id': f'ev-{cal}',
                'uid': f'uid-{cal}',
                'summary': f'{cal}:{os.getpid()}',
                'description': '',
                'location': '',
                'allDay': False,
                'startsAt': f'2026-05-01T{hour:02d}:00:00Z',
                'endsAt': f'2026-05-01T{hour:02d}:30:00Z',
                'timeZone': 'UTC',
                'zoneAssumed': False,
                'recurring': False,
                'recurrenceId': None,
                'etag': 'rev-1',
                'status': 'CONFIRMED',
                'transparency': 'OPAQUE',
                'attendees': [],
                'organizer': None,
                'sequence': 0,
            }],
            'nextPage': None,
        }), flush=True)
    elif args[:2] == ['item', 'list']:
        cal = next(a.split('=', 1)[1] for a in args if a.startswith('--calendar='))
        if cal == 'cal-bad':
            print(json.dumps({'error': 'calendar unavailable'}), flush=True)
            continue
        ics = (
            'BEGIN:VCALENDAR\r\nVERSION:2.0\r\nBEGIN:VTODO\r\n'
            f'UID:todo-{cal}\r\nSUMMARY:{cal}:{os.getpid()}\r\nSTATUS:NEEDS-ACTION\r\n'
            'END:VTODO\r\nEND:VCALENDAR\r\n'
        )
        print(json.dumps({
            'items': [{
                'id': f'item-{cal}',
                'etag': 'rev-1',
                'contents': list(ics.encode('utf-8')),
            }],
            'nextPage': None,
        }), flush=True)
    else:
        print(json.dumps({'error': f'unexpected {args}'}), flush=True)
"#,
    );
    let backend = Calendula::new(fake.config()).unwrap();
    let cal_names: Vec<String> = (0..8).map(|i| format!("cal-{i}")).collect();
    let cal_refs: Vec<&str> = cal_names.iter().map(String::as_str).collect();

    // Two waves of events_batch must use 4 distinct warm sessions and reuse the exact same PIDs.
    let mut previous_pids = None;
    for _ in 0..2 {
        let mut pids = BTreeSet::new();
        let results =
            backend.events_batch(&cal_refs, "2026-05-01T00:00:00Z", "2026-05-02T00:00:00Z");
        assert_eq!(results.len(), cal_refs.len());
        for (result, expected_cal) in results.into_iter().zip(&cal_refs) {
            let events = result.unwrap();
            assert_eq!(events.len(), 1);
            assert_eq!(events[0].calendar, *expected_cal);
            let (cal, pid) = events[0].title.split_once(':').unwrap();
            assert_eq!(cal, *expected_cal);
            pids.insert(pid.to_owned());
        }
        assert_eq!(pids.len(), 4);
        if let Some(prior) = previous_pids.replace(pids.clone()) {
            assert_eq!(pids, prior);
        }
    }

    // todos_batch reuses the same 4 warm sessions and preserves input order.
    let mut todo_pids = BTreeSet::new();
    let todo_results = backend.todos_batch(&cal_refs);
    assert_eq!(todo_results.len(), cal_refs.len());
    for (result, expected_cal) in todo_results.into_iter().zip(&cal_refs) {
        let census = result.unwrap();
        assert!(census.unreadable.is_empty());
        assert_eq!(census.todos.len(), 1);
        assert_eq!(census.todos[0].calendar, *expected_cal);
        assert_eq!(census.todos[0].component, Component::Todo);
        let (cal, pid) = census.todos[0].title.split_once(':').unwrap();
        assert_eq!(cal, *expected_cal);
        todo_pids.insert(pid.to_owned());
    }
    assert_eq!(todo_pids, previous_pids.unwrap());

    // Per-calendar errors stay positioned at their input index without losing other results.
    let mixed = ["cal-0", "cal-bad", "cal-3", "cal-7"];
    let mixed_events = backend.events_batch(&mixed, "2026-05-01T00:00:00Z", "2026-05-02T00:00:00Z");
    assert!(mixed_events[0].is_ok());
    assert!(mixed_events[1].is_err());
    assert!(mixed_events[2].is_ok());
    assert!(mixed_events[3].is_ok());
    assert_eq!(mixed_events[2].as_ref().unwrap()[0].calendar, "cal-3");

    let mixed_todos = backend.todos_batch(&mixed);
    assert!(mixed_todos[0].is_ok());
    assert!(mixed_todos[1].is_err());
    assert!(mixed_todos[2].is_ok());
    assert!(mixed_todos[3].is_ok());
    assert_eq!(mixed_todos[3].as_ref().unwrap().todos[0].calendar, "cal-7");

    // free_busy uses events_batch across all 8 event-capable calendars.
    let busy = backend
        .free_busy("2026-05-01T00:00:00Z", "2026-05-02T00:00:00Z")
        .unwrap();
    assert_eq!(busy.len(), 8);
}

#[test]
fn multi_calendar_batch_reads_reduce_wall_clock_latency_vs_single_session() {
    let fake = FakeCalendula::new(
        r#"
if sys.argv[-1] != 'repl':
    print(json.dumps({'error': 'unexpected one-shot fallback'}))
    sys.exit(1)
for line in sys.stdin:
    args = shlex.split(line)
    if args[:2] == ['caldav', 'list']:
        cals = [
            {'id': f'cal-{i}', 'displayName': f'Cal {i}', 'components': ['VEVENT', 'VTODO']}
            for i in range(8)
        ]
        print(json.dumps({'calendars': cals}), flush=True)
    elif args[:2] == ['event', 'list']:
        time.sleep(0.06)
        cal = next(a.split('=', 1)[1] for a in args if a.startswith('--calendar='))
        idx = int(cal.split('-')[1])
        hour = 8 + idx
        print(json.dumps({
            'events': [{
                'id': f'ev-{cal}',
                'uid': f'uid-{cal}',
                'summary': cal,
                'description': '',
                'location': '',
                'allDay': False,
                'startsAt': f'2026-05-01T{hour:02d}:00:00Z',
                'endsAt': f'2026-05-01T{hour:02d}:30:00Z',
                'timeZone': 'UTC',
                'zoneAssumed': False,
                'recurring': False,
                'recurrenceId': None,
                'etag': 'rev-1',
                'status': 'CONFIRMED',
                'transparency': 'OPAQUE',
                'attendees': [],
                'organizer': None,
                'sequence': 0,
            }],
            'nextPage': None,
        }), flush=True)
    elif args[:2] == ['item', 'list']:
        time.sleep(0.06)
        cal = next(a.split('=', 1)[1] for a in args if a.startswith('--calendar='))
        ics = (
            'BEGIN:VCALENDAR\r\nVERSION:2.0\r\nBEGIN:VTODO\r\n'
            f'UID:todo-{cal}\r\nSUMMARY:{cal}\r\nSTATUS:NEEDS-ACTION\r\n'
            'END:VTODO\r\nEND:VCALENDAR\r\n'
        )
        print(json.dumps({
            'items': [{
                'id': f'item-{cal}',
                'etag': 'rev-1',
                'contents': list(ics.encode('utf-8')),
            }],
            'nextPage': None,
        }), flush=True)
"#,
    );
    let cal_names: Vec<String> = (0..8).map(|i| format!("cal-{i}")).collect();
    let cal_refs: Vec<&str> = cal_names.iter().map(String::as_str).collect();

    let single = Calendula::with_runner(fake.config(), SessionRunner::default()).unwrap();
    let pooled = Calendula::new(fake.config()).unwrap();

    // Warm up REPLs before timing.
    let _ = single.calendars().unwrap();
    let _ = pooled.events_batch(&cal_refs, "2026-05-01T00:00:00Z", "2026-05-02T00:00:00Z");

    let t0 = Instant::now();
    let single_busy = single
        .free_busy("2026-05-01T00:00:00Z", "2026-05-02T00:00:00Z")
        .unwrap();
    let single_events_elapsed = t0.elapsed();

    let t1 = Instant::now();
    let pooled_busy = pooled
        .free_busy("2026-05-01T00:00:00Z", "2026-05-02T00:00:00Z")
        .unwrap();
    let pooled_events_elapsed = t1.elapsed();

    assert_eq!(single_busy, pooled_busy);
    eprintln!(
        "free_busy (8 calendars): single={single_events_elapsed:?}, pooled={pooled_events_elapsed:?}"
    );
    assert!(
        pooled_events_elapsed * 2 < single_events_elapsed,
        "expected >=2x speedup for free_busy: pooled={pooled_events_elapsed:?}, single={single_events_elapsed:?}"
    );

    let t2 = Instant::now();
    let single_todos = single.todos_batch(&cal_refs);
    let single_todos_elapsed = t2.elapsed();

    let t3 = Instant::now();
    let pooled_todos = pooled.todos_batch(&cal_refs);
    let pooled_todos_elapsed = t3.elapsed();

    assert_eq!(single_todos.len(), pooled_todos.len());
    eprintln!(
        "todos_batch (8 calendars): single={single_todos_elapsed:?}, pooled={pooled_todos_elapsed:?}"
    );
    assert!(
        pooled_todos_elapsed * 2 < single_todos_elapsed,
        "expected >=2x speedup for todos_batch: pooled={pooled_todos_elapsed:?}, single={single_todos_elapsed:?}"
    );
}
