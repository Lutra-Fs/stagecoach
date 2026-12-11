use stagecoach_himalaya::{CommandRunner, Config, Himalaya, ProcessRunner, SessionRunner};
use stagecoach_types::MailBackend;
use std::{
    fs,
    os::unix::fs::PermissionsExt,
    path::PathBuf,
    sync::{
        atomic::{AtomicU64, Ordering},
        Arc,
    },
    time::{Duration, Instant},
};

struct FakeChild(PathBuf);
impl FakeChild {
    fn new(body: &str) -> Self {
        Self::script(&format!("if sys.argv[-1] != 'repl':\n print(json.dumps({{'fallback':True}}));sys.exit(0)\n{body}"))
    }
    fn script(body: &str) -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let path = std::env::temp_dir().join(format!(
            "stagecoach-repl-{}-{}.py",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::write(
            &path,
            format!("#!/usr/bin/python3 -u\nimport sys,json,shlex,time,os\n{body}\n"),
        )
        .unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o700)).unwrap();
        Self(path)
    }
}
impl Drop for FakeChild {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}
fn args(extra: &str) -> Vec<String> {
    vec![
        "--json".into(),
        "--log-level=off".into(),
        "--backend=imap".into(),
        "envelope".into(),
        extra.into(),
    ]
}
const ECHO: &str = "n=0\nfor line in sys.stdin:\n n+=1\n a=shlex.split(line)\n sys.stderr.write('x'*100000);sys.stderr.flush()\n print(json.dumps({'n':n,'args':a}),flush=True)";

#[test]
fn session_reuses_child_and_quotes_literal_arguments() {
    let fake = FakeChild::new(ECHO);
    let runner = SessionRunner::default();
    for n in 1..=3 {
        let literal = "folder 'quotes' $(never) ; \\ \" space";
        let out = runner
            .run(&fake.0, &args(literal), Duration::from_secs(2))
            .unwrap();
        let v: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
        assert_eq!(v["n"], n);
        assert_eq!(v["args"][1], literal);
    }
}
#[test]
fn concurrent_callers_receive_their_own_serialized_response() {
    let fake = FakeChild::new(ECHO);
    let runner = Arc::new(SessionRunner::default());
    let handles: Vec<_> = (0..4)
        .map(|i| {
            let runner = runner.clone();
            let path = fake.0.clone();
            std::thread::spawn(move || {
                let s = i.to_string();
                let o = runner
                    .run(&path, &args(&s), Duration::from_secs(2))
                    .unwrap();
                let v: serde_json::Value = serde_json::from_slice(&o.stdout).unwrap();
                assert_eq!(v["args"][1], s);
                v["n"].as_u64().unwrap()
            })
        })
        .collect();
    let mut numbers: Vec<_> = handles.into_iter().map(|h| h.join().unwrap()).collect();
    numbers.sort();
    assert_eq!(numbers, [1, 2, 3, 4]);
}
#[test]
fn death_hang_noise_and_unterminated_frames_fail_without_replay_then_fall_back() {
    // (child script, timeout for the failing call). Whatever breaks the frame — the
    // child dying, hanging, logging between frames, or leaving a frame unterminated —
    // fails that call within its deadline without replaying it; the next call falls
    // back to a one-shot run.
    for (script, timeout) in [
        ("sys.exit(7)", Duration::from_millis(100)),
        ("time.sleep(30)", Duration::from_millis(100)),
        (
            "for line in sys.stdin:\n print('interleaved log',flush=True)\n print('{}',flush=True)",
            Duration::from_millis(100),
        ),
        (
            "sys.stdin.readline()\nsys.stdout.write('{}');sys.stdout.flush()\nsys.exit(0)",
            Duration::from_millis(200),
        ),
        (
            "sys.stdin.readline()\nsys.stdout.write('{}');sys.stdout.flush()\ntime.sleep(30)",
            Duration::from_millis(200),
        ),
    ] {
        let fake = FakeChild::new(script);
        let runner = SessionRunner::default();
        let start = Instant::now();
        assert!(runner.run(&fake.0, &args("list"), timeout).is_err());
        assert!(start.elapsed() < Duration::from_secs(2), "{script}");
        let out = runner
            .run(&fake.0, &args("list"), Duration::from_secs(2))
            .unwrap();
        let v: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
        assert_eq!(v["fallback"], true, "{script}");
    }
}
#[test]
fn command_errors_keep_session_alive() {
    let fake=FakeChild::new("n=0\nfor line in sys.stdin:\n n+=1\n print(json.dumps({'error':'refused','code':'search-invalid','n':n}),flush=True)");
    let runner = SessionRunner::default();
    for n in 1..=2 {
        let out = runner
            .run(&fake.0, &args("list"), Duration::from_secs(2))
            .unwrap();
        assert_eq!(out.exit_code, Some(1));
        let v: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
        assert_eq!(v["n"], n);
    }
}
#[test]
fn newline_arguments_use_one_shot_without_injecting_commands() {
    let fake = FakeChild::new(ECHO);
    let runner = SessionRunner::default();
    let out = runner
        .run(
            &fake.0,
            &args("folder\nmessage move"),
            Duration::from_secs(2),
        )
        .unwrap();
    let v: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(v["fallback"], true);
    let out = runner
        .run(&fake.0, &args("list"), Duration::from_secs(2))
        .unwrap();
    let v: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(v["n"], 1);
}

#[test]
fn drop_kills_session_and_inherited_helpers() {
    let fake=FakeChild::new("import subprocess\nhelper=subprocess.Popen(['sleep','30'])\nfor line in sys.stdin:\n print(json.dumps({'pids':[os.getpid(),helper.pid]}),flush=True)");
    let runner = SessionRunner::default();
    let out = runner
        .run(&fake.0, &args("list"), Duration::from_secs(2))
        .unwrap();
    let v: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    drop(runner);
    for pid in v["pids"].as_array().unwrap() {
        let deadline = Instant::now() + Duration::from_secs(2);
        loop {
            let stat = fs::read_to_string(format!("/proc/{}/stat", pid.as_u64().unwrap()));
            if stat
                .as_ref()
                .is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound)
                || stat.as_ref().is_ok_and(|s| {
                    s.rsplit_once(')')
                        .is_some_and(|(_, tail)| tail.trim_start().starts_with('Z'))
                })
            {
                break;
            }
            assert!(Instant::now() < deadline, "session process survived drop");
            std::thread::sleep(Duration::from_millis(10));
        }
    }
}

#[test]
fn frame_limit_accepts_exact_boundary_and_rejects_one_byte_over() {
    const LIMIT: usize = 64 * 1024 * 1024;
    for size in [LIMIT, LIMIT + 1] {
        // JSON whitespace keeps the decoded object small; the newline counts
        // toward the wire-size bound just like every other byte.
        let fake = FakeChild::new(&format!(
            "for line in sys.stdin:\n sys.stdout.write('{{}}' + ' '*({size}-3) + '\\n');sys.stdout.flush()"
        ));
        let runner = SessionRunner::default();
        let result = runner.run(&fake.0, &args("list"), Duration::from_secs(10));
        if size == LIMIT {
            let out = result.unwrap();
            assert_eq!(out.stdout.len(), LIMIT);
            assert_eq!(out.exit_code, Some(0));
        } else {
            assert!(result.is_err());
            let out = runner
                .run(&fake.0, &args("list"), Duration::from_secs(2))
                .unwrap();
            let v: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
            assert_eq!(v["fallback"], true);
        }
    }
}

#[test]
fn repl_and_one_shot_keep_partial_sent_envelopes_and_reject_partial_censuses() {
    let mut page: serde_json::Value =
        serde_json::from_str(include_str!("fixtures/envelopes.json")).unwrap();
    page["errors"] = serde_json::json!([{"id":"unreadable"}]);
    for status in [0, 1] {
        let fake = FakeChild::script(&format!(
            "page = {page:?}\nif sys.argv[-1] == 'repl':\n for line in sys.stdin: print(page, flush=True)\nelse:\n print(page); sys.exit({status})",
            page = page.to_string()
        ));
        let config = || Config {
            binary: fake.0.clone(),
            timeout: Duration::from_secs(3),
            account: None,
        };
        let one_shot = Himalaya::with_runner(config(), ProcessRunner);
        let repl = Himalaya::with_runner(config(), SessionRunner::default());
        for reader in [&one_shot as &dyn MailBackend, &repl] {
            let (rows, unreadable) = reader.recent_sent(60).unwrap();
            assert_eq!(
                rows.iter().map(|e| e.at.id.as_str()).collect::<Vec<_>>(),
                ["101", "100"]
            );
            assert_eq!(unreadable, 1);
            assert!(reader.list("Sent", usize::MAX).is_err());
        }
    }
}

#[test]
fn parallel_reads_keep_identity_and_reuse_four_sessions_across_waves() {
    let fake = FakeChild::new(
        r#"
workers=set()
for line in sys.stdin:
 args=shlex.split(line)
 if args[:2]==['envelope','list']:
  rows=[{'id':str(i),'messageId':'m%d@example.test'%i} for i in range(8)]
  print(json.dumps({'envelopes':rows,'total':8,'nextPage':None,'errors':[]}))
 else:
  assert args[:2]==['message','read'] and '--seen' not in args
  print(json.dumps({'text':args[-1]+':'+str(os.getpid()),'html':None,'parts':[]}))
"#,
    );
    let mail = Himalaya::new(Config {
        binary: fake.0.clone(),
        account: None,
        timeout: Duration::from_secs(3),
    });
    let locations: Vec<_> = mail
        .list("Inbox", usize::MAX)
        .unwrap()
        .into_iter()
        .map(|e| e.at)
        .collect();
    let mut previous = None;
    for _ in 0..2 {
        let mut workers = std::collections::BTreeSet::new();
        let results = mail.read_batch(&locations);
        assert_eq!(results.len(), locations.len());
        for (result, at) in results.into_iter().zip(&locations) {
            let m = result.unwrap();
            assert_eq!(&m.envelope.at, at);
            let (id, pid) = m.body_text.split_once(':').unwrap();
            assert_eq!(id, at.id);
            workers.insert(pid.to_owned());
        }
        assert_eq!(workers.len(), 4);
        if let Some(prior) = previous.replace(workers.clone()) {
            assert_eq!(workers, prior);
        }
    }
}
